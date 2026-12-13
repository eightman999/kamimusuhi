"""Assemble the five Mio planes without extracting paths or running files from the ZIP."""

import argparse
import io
import json
from pathlib import Path
import shutil
import zipfile

import cv2
import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
ART = HERE / "art"
WORK = HERE.parents[1] / "artifacts/mio-parallax"
PROPS = "mio_parts_set/parts_variants/23_Background_Props/"


def patch(image, name, x, y, size, polygons, sigma):
    """Both patches are interior. Register to the unmodified crop and leave alpha untouched."""
    region = image[y:y + size, x:x + size, :3]
    with Image.open(ART / name) as im:
        rgb = cv2.resize(np.array(im.convert("RGB")), (size, size), interpolation=cv2.INTER_AREA)
    window = cv2.createHanningWindow((size, size), cv2.CV_32F)
    def gray(a):
        return cv2.cvtColor(a, cv2.COLOR_RGB2GRAY).astype(np.float32)
    (dx, dy), response = cv2.phaseCorrelate(gray(region), gray(rgb), window)
    if response < .35 or max(abs(dx), abs(dy)) > 4:
        raise ValueError(f"{name} failed to register, check crop")
    aligned = cv2.warpAffine(rgb, np.float32([[1, 0, -dx], [0, 1, -dy]]),
                             (size, size), flags=cv2.INTER_CUBIC)
    mask = np.zeros((size, size), np.uint8)
    cv2.fillPoly(mask, [np.int32(points) for points in polygons], 255)
    weight = cv2.GaussianBlur(mask, (0, 0), sigma).astype(np.float32)[:, :, None] / 255
    region[:] = np.rint(weight * aligned + (1 - weight) * region)
    return {"shift_px": [dx, dy], "response": response}


def contact(path, items, w, h, cols):
    board = Image.new("RGB", (w * cols, (h + 24) * ((len(items) + cols - 1) // cols)), "#24324a")
    draw = ImageDraw.Draw(board)
    for i, (title, im) in enumerate(items):
        im = im.convert("RGBA")
        ratio = min(w / im.width, h / im.height)
        im = im.resize((round(im.width * ratio), round(im.height * ratio)), Image.Resampling.LANCZOS)
        x, y = (i % cols) * w, (i // cols) * (h + 24)
        draw.text((x + 8, y + 4), title, fill="white")
        board.paste(im, (x + (w - im.width) // 2, y + 24 + (h - im.height) // 2), im)
    board.save(path)


def character(root):
    original = Image.open(ART / "mio.png")
    if original.mode != "RGBA" or original.size != (1086, 1448):
        raise ValueError("Mio source or crop coordinates changed")
    rgba = np.array(original)
    hand = patch(rgba, "hand.png", 425, 780, 300, [
        [(83, 100), (125, 90), (174, 102), (172, 137), (110, 168),
         (65, 187), (36, 182), (63, 134), (82, 118)]], 3.0)
    # Remove the faint alpha haze outside the hair and make the solid interior opaque.
    alpha = rgba[:, :, 3]
    alpha[:] = np.clip((alpha.astype(np.float32) - 4) * (255 / 245), 0, 255)
    opened = Image.fromarray(rgba.copy())
    eyes = patch(rgba, "blink.png", 393, 166, 320, [
        [(45, 143), (73, 132), (111, 134), (136, 151), (137, 174),
         (87, 183), (68, 178), (53, 160)],
        [(176, 145), (201, 123), (247, 122), (271, 133),
         (249, 162), (220, 176), (183, 166)]], 2.0)
    closed = Image.fromarray(rgba)
    for frame, suffix in [(opened, ""), (closed, "-blink")]:
        frame.save(root / f"layers/mio{suffix}.png")
        frame.crop((287, 0, 799, 512)).save(root / f"output/mio-avatar{suffix}.png")
    contact(root / "qa/hands.png", [
        (side + label, img.crop((x, y, x + 300, y + 300)))
        for side, x, y in [("Right / collar", 278, 435), ("Left / obi", 425, 780)]
        for label, img in [(" - source", original), (" - final", opened)]], 520, 520, 2)
    contact(root / "qa/blink.png", [(label, im.crop((393, 166, 713, 486)))
            for label, im in [("Open", opened), ("Blink", closed)]], 540, 540, 2)
    return {"hand": hand, "blink": eyes}


def components(archive, path, min_area, max_area, border):
    """Select whole components, keeping a narrow antialiased rim but no disconnected dust."""
    with Image.open(io.BytesIO(archive.read(path))) as im:
        if im.mode != "RGBA":
            raise ValueError(f"Expected RGBA in {path}")
        src = np.array(im)
    a = src[:, :, 3]
    _, labels, stats, _ = cv2.connectedComponentsWithStats((a >= 140).astype(np.uint8))
    parts = []
    for i, (x, y, w, h, area) in enumerate(stats[1:], 1):
        if not min_area <= area <= max_area or min(x, y, a.shape[1]-x-w, a.shape[0]-y-h) < border:
            continue
        parts.append(i)
    parts.sort(key=lambda i: (-stats[i, cv2.CC_STAT_AREA], i))
    return src, labels, parts


def isolate(src, selected):
    pixels = src.copy()
    rim = cv2.dilate(selected.astype(np.uint8), np.ones((3, 3), np.uint8))
    pixels[:, :, 3] = np.where(selected, pixels[:, :, 3],
                               np.maximum(pixels[:, :, 3].astype(int) - 70, 0) * rim)
    pixels[pixels[:, :, 3] == 0] = 0
    return Image.fromarray(pixels)


def scatter(archive, path, limits, size, placements):
    src, labels, parts = components(archive, path, *limits)
    plane = Image.new("RGBA", size)
    for index, x, y, angle in placements:
        item = isolate(src, labels == parts[index])
        item = item.crop(item.getbbox()).rotate(angle, Image.Resampling.BICUBIC, expand=True)
        plane.alpha_composite(item, (x - item.width // 2, y - item.height // 2))
    return plane


def prepare(archive_path, root):
    for subdir in ("layers", "qa", "output"):
        (root / subdir).mkdir(parents=True, exist_ok=True)
    shutil.copyfile(HERE / "scene.json", root / "scene.json")
    shutil.copyfile(ART / "lake.png", root / "layers/lake.png")
    info = character(root)
    with zipfile.ZipFile(archive_path) as archive:
        src, labels, parts = components(archive, PROPS + "Backdrop_Ring.png", 80, 30000, 0)
        ring = isolate(src, np.isin(labels, parts)).filter(ImageFilter.MedianFilter(3))
        glow = Image.new("RGBA", ring.size, "#67f0ff")
        glow.putalpha(ring.getchannel("A").filter(ImageFilter.GaussianBlur(5)))
        Image.alpha_composite(glow, ring).filter(ImageFilter.GaussianBlur(.62)).save(root / "layers/ring.png")
        sakura = scatter(archive, PROPS + "Sakura_Petals.png", (500, 3900, 10), (2172, 2896),
                         [(3, 260, 180, 40), (5, 1780, 490, -12), (1, 576, 845, 110),
                          (2, 1920, 1050, 30), (6, 372, 1390, -20), (4, 1550, 1660, 160),
                          (0, 230, 2090, -55), (3, 1850, 2480, 80), (2, 654, 2720, -38)])
        sakura.filter(ImageFilter.GaussianBlur(1.1)).save(root / "layers/sakura.png")
        crystals = scatter(archive, "mio_parts_set/parts_variants/11_Accessories_Variants/Crystal_Cyan.png",
                           (150, 1500, 4), (1086, 1448),
                           [(0, 119, 570, 45), (2, 150, 619, 62), (1, 910, 427, -4),
                            (3, 947, 384, 12), (2, 939, 1046, -25), (1, 165, 1155, 80)])
        crystals.filter(ImageFilter.GaussianBlur(.8)).save(root / "layers/crystal.png")
    items = []
    info["planes"] = {}
    for name in ("lake", "ring", "sakura", "mio", "mio-blink", "crystal"):
        im = Image.open(root / f"layers/{name}.png")
        a = np.asarray(im.convert("RGBA").getchannel("A"))
        if name == "lake":
            assert a.min() == 255
        else:
            assert im.mode == "RGBA" and a.min() == 0 and a.max() > 200
        clear = float(np.mean(a == 0))
        info["planes"][name] = dict(mode=im.mode, size=im.size, transparent=clear)
        items.append((f"{name}   {im.mode}   {clear:.2%} clear", im))
    contact(root / "qa/layers.png", items, 360, 480, 3)
    (root / "qa/layers.json").write_text(json.dumps(info, indent=2) + "\n")
    print(json.dumps(info, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("zip", type=Path)
    parser.add_argument("--work", type=Path, default=WORK)
    args = parser.parse_args()
    prepare(args.zip, args.work)
