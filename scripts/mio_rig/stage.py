"""Mio's optional lake backdrop, halo, holograms and individually registered props."""

import cv2
import numpy as np
from PIL import Image, ImageFilter

from artwork import DX, DY, W, H, F, MIRROR, VIDEO, clean, rgba, source, trimmed

# Widths, anchors and rotations are in pre-expansion portrait coordinates.
PROPS = {
    "book": ("Book", "本", 146),
    "fan": ("Folding_Fan", "扇子", 182),
    "mic": ("Microphone", "マイク", 109),
    "phone": ("Smartphone", "スマートフォン", 101),
    "tablet": ("Tablet", "タブレット", 169),
    "tea": ("Teacup", "湯呑み", 106),
}
COLORS = {"cyan": ("Cyan", "水色"), "pink": ("Pink", "桜色"), "purple": ("Purple", "紫")}


def _lake():
    # Keep the twilight horizon behind the sash when cropping to a portrait.
    # Spread the near water and darken it gradually towards the feet. Both
    # the reflected lights and their buildings use the same horizontal map.
    with Image.open(VIDEO / "lake.png") as im:
        raw = np.asarray(im.convert("RGB"))
    height, width = raw.shape[:2]
    x = np.linspace(-1., 1., W)
    u = .5 * (width - 1) * (1 + np.tanh(1.73*x)/np.tanh(1.73))
    v = np.interp(np.arange(H), [0, DY+1040, DY+1160, DY+1470, H-1],
                  [0, .752*height, .823*height, .921*height, height-1])
    lake = cv2.remap(raw, *np.meshgrid(u.astype('f'), v.astype('f')),
                     cv2.INTER_CUBIC, borderMode=cv2.BORDER_REPLICATE)
    fade = np.linspace(0, 1, H)[:, None]
    gain = (1 - .35*np.maximum(0, (fade-.49)/.51)**1.4) * (1 - .35*x**4)
    return Image.fromarray(np.rint(lake * gain[:, :, None]).astype(np.uint8)).convert("RGBA")


def _sprite(r, key, title, image, xy, when, width=None, opacity=1, angle=0, motion=None,
            ref=None, size=None):
    if width:
        size = (width, round(width*image.height/image.width))
    if size:
        image = image.resize(size, F)
    if angle:
        image = image.rotate(angle, Image.Resampling.BICUBIC, expand=True)
    if opacity != 1:
        image = image.copy()
        image.putalpha(image.getchannel("A").point(lambda a: round(a*opacity)))
    pos = (xy[0] - image.width/2, xy[1] - image.height/2)
    r.add(key, title, image, pos, bone="stage", when=when, pivot=xy, motion=motion, ref=ref)


def _item(name):
    im = clean(source(23, name), area=80, level=140, fill=24)
    if name in {v[0] for v in PROPS.values()}:
        # The input has up to five pixels of nearly white sheet fringe around
        # the ink. Keep the enclosed paper and highlights behind the outline.
        a = np.array(im)
        ink = ((a[:, :, 3] > 130) & (a[:, :, :3].min(axis=2) < 220)).astype('uint8')
        ink = cv2.morphologyEx(ink, cv2.MORPH_CLOSE,
                               cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (5, 5)))
        contours, _ = cv2.findContours(ink, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
        support = cv2.drawContours(np.zeros_like(ink), [max(contours, key=cv2.contourArea)],
                                   -1, 255, cv2.FILLED)
        alpha = cv2.GaussianBlur(cv2.medianBlur(support, 3), (5, 5), .62)
        a[:, :, 3] = np.minimum(a[:, :, 3], alpha)
        im = Image.fromarray(a)
    return trimmed(im)


def background(r):
    r.unit("stage_back", "舞台と床", "23_Background_Props")
    r.add("stage_lake", "夕暮れの湖", _lake(), (-DX, -DY), bone="stage", when={"scene": "lake"},
          ref="mio-parallax/layers/lake.png")
    _sprite(r, "stage_grid", "投影床", _item("Grid_Floor").filter(ImageFilter.GaussianBlur(.7)),
            (543, 2265), {"grid": "yes"}, size=(1430, 368), opacity=.49, ref="23_Grid_Floor")

    r.unit("stage_halo", "光輪", "23_Backdrop_Ring")
    _sprite(r, "stage_ring", "水晶の光輪", rgba(VIDEO / "ring.png"), (543, 348),
            {"halo": "ring"}, 652, .59, motion="stageRing", ref="mio-parallax/layers/ring.png")
    tech = _item("Backdrop_Ring").filter(ImageFilter.GaussianBlur(.55))
    _sprite(r, "stage_tech_outer", "星環・外輪", tech, (543, 356),
            {"halo": "tech"}, 732, .55, 22.5, "stageRing")
    _sprite(r, "stage_tech_inner", "星環・内輪", tech.transpose(MIRROR), (543, 356),
            {"halo": "tech"}, 572, .9, -15, "stageRing")

    r.unit("stage_panels", "ホログラム", "23_Holo_Panels")
    panels = _item("Holo_Panels")
    for key, title, image, xy, angle in [
        ("left", "左", panels, (147, 417), 8),
        ("right", "右", panels.transpose(MIRROR), (937, 582), -12),
    ]:
        _sprite(r, "stage_panel_" + key, "情報パネル・" + title, image, xy,
                {"panels": "yes"}, 245, .4, angle, "stagePanel")


def _particles(group, name, limit):
    """Split by support islands, excluding dust and clipped or merged petals."""
    image = clean(source(group, name), area=80, level=140, fill=12)
    alpha = np.asarray(image.getchannel("A"))
    _, indices, stats, _ = cv2.connectedComponentsWithStats((alpha > 90).astype("uint8"))
    parts = []
    for i in np.argsort(-stats[:, 4]):
        x, y, w, h, area = stats[i]
        if i == 0 or not 100 < area <= limit or min(x, y, image.width-x-w, image.height-y-h) < 2:
            continue
        support = cv2.dilate((indices == i).astype("uint8"), np.ones((3, 3), np.uint8))
        patch = image.copy()
        patch.putalpha(Image.fromarray(alpha * support))
        parts.append(trimmed(patch))
    return parts


def foreground(r):
    r.unit("stage_items", "結晶群と小物", "23_Background_Props")
    _sprite(r, "stage_ore", "結晶群", _item("Crystal_Cluster"), (107, 1240),
            {"ore": "yes"}, 165, .91, 7, "stageOre", ref="23_Crystal_Cluster")
    for value, (file, label, width) in PROPS.items():
        _sprite(r, "stage_prop_" + value, label, _item(file), (964, 234),
                {"prop": value}, width, motion="stageProp", ref="23_" + file)

    r.unit("stage_fx", "浮遊結晶", "11_Accessories_Variants")
    for color, (file, label) in COLORS.items():
        pieces = _particles(11, "Crystal_" + file, 1750)
        for i, (x, y, angle) in enumerate([
            (119, 535, 45), (150, 582, 62), (915, 408, -4), (949, 365, 12),
            (937, 1043, -25), (138, 1130, 80)
        ]):
            sprite = pieces[(0, 2, 1, 3, 2, 1)[i]].filter(ImageFilter.GaussianBlur(.7))
            _sprite(r, f"stage_fx_{color}_{i+1}", f"{label}の結晶 {i+1}", sprite, (x, y),
                    {"fx": color}, opacity=.84, angle=angle, motion="stageCrystal",
                    ref="11_Crystal_" + file)

    r.unit("stage_sakura", "桜吹雪", "23_Sakura_Petals")
    petals = _particles(23, "Sakura_Petals", 3900)
    for i, (x, y, angle) in enumerate([
        (135, 98, 40), (846, 100, -12), (222, 245, 110), (1018, 488, 30),
        (190, 629, -20), (866, 1333, 160), (74, 961, -55), (991, 1194, 80), (276, 1334, -38)
    ]):
        sprite = petals[i].filter(ImageFilter.GaussianBlur(1))
        _sprite(r, f"stage_petal_{i+1}", f"桜の花びら {i+1}", sprite,
                (x, y), {"petals": "yes"}, round(sprite.width*.48),
                .71, angle, "stagePetal")
