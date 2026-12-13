"""Cut, register and name Mio's sprites in the coordinate system of the portrait."""

from functools import lru_cache
import json
from pathlib import Path
import re

import cv2
import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter
from scipy.interpolate import CubicSpline

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WORK = ROOT / "artifacts/mio-rig"
QA = WORK / "qa"
DASH = ROOT / "deploy/resident/dashboard"
OUT = DASH / "assets/mio"
SOURCE = WORK / "source"
ART = HERE / "art"
VIDEO = ROOT / "artifacts/mio-parallax/layers"
# Portrait coordinates are retained when expanding the artboard to the feet and outstretched arms.
DX, DY = 417, 80
W, H = 1920, 2560
# The same portrait-space sockets anchor the painted layers and the blink transform.
# Right and left are Mio's, so R is on the viewer's left.
EYE_CENTERS = {"R": (494, 326), "L": (612, 320)}
FACE_SLOPE = ((EYE_CENTERS["R"][1] - EYE_CENTERS["L"][1]) /
              (EYE_CENTERS["L"][0] - EYE_CENTERS["R"][0]))
F = Image.Resampling.LANCZOS
MIRROR = Image.Transpose.FLIP_LEFT_RIGHT
SKIN = {"normal": "標準", "winter": "冬色", "tan": "日焼け", "deep": "褐色"}
GARMENT = {"miko": "白巫女", "indigo": "藍巫女", "crimson": "紅巫女", "summer": "夏衣",
           "school": "制服", "street": "ストリート", "gothic": "ゴシック",
           "off": "オフショルダー", "aqua": "アクア"}
DEFAULT = dict(skin="normal", hair="long", fringe="sweep", top="miko", bottom="miko",
               sleeve="black", fit="normal", leg="stand", tights="none",
               armR="rest", armL="rest", glasses="silver", pin="silver", clip="double",
               choker="black", ears="yes", earrings="none", cuff="no", chain="no",
               eyeR="open", eyeL="open", brow="natural", mouth="smile", blush="no",
               iris="mio", scene="none", halo="none", fx="none", petals="no", prop="none",
               grid="no", panels="no", ore="no", ofuda="no")
STAGE = dict(scene="lake", halo="ring", fx="cyan", petals="yes")


def active(part, state):
    return all(state[key] in (value if isinstance(value, list) else [value])
               for key, value in part["when"].items())


@lru_cache(maxsize=24)
def source(n, label):
    folder = SOURCE / "parts_base" if n < 6 else next((SOURCE / "parts_variants").glob(f"{n:02}_*"))
    return rgba(folder / (label + ".png"))


def rgba(path):
    with Image.open(path) as src:
        if src.mode != "RGBA":
            raise ValueError(f"Expected original alpha at {path}")
        return src.copy()


@lru_cache(maxsize=4)
def original():
    return rgba(DASH / "assets/mio-neutral.png")


def mask(im, shape):
    """Isolate using a coverage mask. Keep intrinsic coverage including translucent hair."""
    out = im.copy()
    if not isinstance(shape, Image.Image):
        shape = Image.fromarray(np.uint8(shape))
    out.putalpha(ImageChops.multiply(im.getchannel("A"), shape))
    return out


def polygon(size, points, feather=0, smooth=False, scale=3):
    """Subpixel matte. Smooth paths use chord-length parameterisation."""
    xy = np.asarray(points, np.float64)
    if smooth:
        xy = np.vstack((xy, xy[:1]))
        arc = np.r_[0, np.cumsum(np.linalg.norm(np.diff(xy, axis=0), axis=1))]
        xy = CubicSpline(arc, xy, bc_type="periodic")(np.arange(0, arc[-1], .6))
    out = Image.new("L", (size[0]*scale, size[1]*scale))
    ImageDraw.Draw(out).polygon([tuple(pt) for pt in np.rint(xy*scale).astype(int)], 255)
    out = out.resize(size, Image.Resampling.BOX)
    if feather:
        out = out.filter(ImageFilter.GaussianBlur(feather))
    return out


def clip(im, pts, feather=0, smooth=False):
    return mask(im, polygon(im.size, pts, feather, smooth))


def cut(points, blur=0, smooth=False, src=None):
    """Return the registered portrait cutout and its local origin."""
    xy = np.array(points)
    start = tuple(xy.min(0).astype(int) - 5)
    end = tuple(xy.max(0).astype(int) + 6)
    crop = (src if src is not None else original()).crop((*start, *end))
    return clip(crop, xy - start, blur, smooth), start


def clean(im, area=35, level=108, fill=0, generated=False, keep=None):
    """Preserve edge coverage on the selected components and suppress unrelated dust."""
    a = np.array(im)
    alpha = a[:, :, 3]
    _, ids, stats, _ = cv2.connectedComponentsWithStats((alpha > level).astype("uint8"))
    selected = np.flatnonzero(stats[:, 4] >= area)
    selected = selected[selected != 0]
    if keep is not None:
        selected = selected[np.argsort(-stats[selected, 4])[:keep]]
    large = np.isin(ids, selected).astype("uint8")
    if fill:
        # Only fill small holes *inside* an opaque island. Keep holes such as finger gaps.
        _, holes, sizes, _ = cv2.connectedComponentsWithStats(1 - large)
        small = np.flatnonzero((sizes[:, 4] <= fill) & (sizes[:, 0] > 0) & (sizes[:, 1] > 0))
        holes_mask = np.isin(holes, small[small != 0]).astype("uint8")
        if holes_mask.any():
            a[:, :, :3] = cv2.inpaint(a[:, :, :3], holes_mask, 3, cv2.INPAINT_TELEA)
            large |= holes_mask
            alpha[holes_mask > 0] = 255
    rim = cv2.dilate(large, np.ones((3, 3), np.uint8))
    lo, hi = (6, 248) if generated else (72, 235)
    alpha[:] = np.clip((alpha.astype("float32") - lo) * 255 / (hi-lo), 0, 255) * rim
    a[alpha == 0] = 0
    return Image.fromarray(a)


@lru_cache(maxsize=6)
def artwork(name):
    return rgba(ART / (name + ".png"))


def sheet(name, bounds=None):
    im = artwork(name)
    if bounds is not None:
        im = im.crop(bounds)
    return clean(im, area=250, generated=True, keep=1)


def trimmed(im):
    return im.crop(im.getbbox())


def old(prefix):
    return rgba(next((DASH / "assets/layers").glob(f"{prefix:03}_*.png")))


def overlap(im, region, gap=2):
    """Backpaint the hidden seam so that a moving joint does not uncover a transparent line."""
    return mask(im, region.filter(ImageFilter.MaxFilter(2 * gap + 1)))


def repaint(im, hole, radius=4):
    arr = np.array(im)
    arr[:, :, :3] = cv2.inpaint(arr[:, :, :3], np.uint8(hole), radius, cv2.INPAINT_TELEA)
    return Image.fromarray(arr)


def morph(im, source_xy, dest_xy, size):
    """Piecewise continuous inverse map through measured horizontal landmarks."""
    x, y = np.meshgrid(np.arange(size[0]), np.arange(size[1]))
    u = np.interp(x, dest_xy[0], source_xy[0])
    v = np.interp(y, dest_xy[1], source_xy[1])
    tex = cv2.GaussianBlur(np.asarray(im.convert("RGBa")), (5,5), .77)
    a = cv2.remap(tex, u.astype("float32"), v.astype("float32"),
                  cv2.INTER_CUBIC)
    return Image.fromarray(a, mode="RGBa").convert("RGBA")


def tone(im, palette):
    """Map only the isolated skin layer. Retain hand-drawn shadows and warm highlights."""
    if palette == "normal":
        return im
    anchors = {
        "winter": [[42, 25, 39], [142, 81, 104], [235, 174, 180], [255, 236, 234], [255, 252, 250]],
        "tan": [[41, 21, 36], [116, 51, 47], [194, 110, 86], [244, 177, 143], [255, 225, 201]],
        "deep": [[33, 17, 28], [78, 35, 40], [123, 60, 46], [172, 98, 73], [235, 170, 138]],
    }[palette]
    arr = np.array(im)
    rgb = arr[:, :, :3].astype(np.float32)
    light = cv2.cvtColor(arr[:, :, :3], cv2.COLOR_RGB2GRAY)
    lut = np.array([np.interp(np.arange(256), [40, 106, 169, 230, 255], p) for p in zip(*anchors)]).T
    typical = np.array([[52, 34, 45], [148, 83, 80], [212, 149, 141],
                        [253, 221, 215], [255, 255, 255]])
    ref = np.array([np.interp(np.arange(256), [40, 106, 169, 230, 255], p) for p in typical.T]).T
    arr[:, :, :3] = np.clip(lut[light] + (rgb - ref[light]) * .37, 0, 255)
    arr[arr[:, :, 3] == 0] = 0
    return Image.fromarray(arr)


class Rig:
    def __init__(self):
        self.parts = []
        self.ids = set()
        self.images = {}
        self.joints = {}
        self.units = {}
        self.group = ""
        self.ref = ""
        self.folder = WORK / "parts"
        for f in (self.folder, QA, WORK/"output", OUT):
            f.mkdir(exist_ok=True, parents=True)

    def unit(self, name, label, ref):
        self.units[name] = label
        self.group, self.ref = name, ref

    def joint(self, name, parent, xy):
        if parent and parent not in self.joints:
            raise KeyError(parent)
        self.joints[name] = dict(parent=parent, pivot=[int(xy[0]+DX), int(xy[1]+DY)])

    def add(self, key, label, im, origin, bone, when=None, pivot=None, motion=None,
            skin=False, ref=None, **properties):
        if bone not in self.joints:
            raise ValueError((bone, key))
        if im.mode != "RGBA":
            raise ValueError((key, im.mode))
        x, y = origin
        box = im.getbbox()
        if not box:
            raise ValueError(f"Empty sprite {key}")
        sprite = im.crop(box)
        x, y = int(round(x + DX + box[0])), int(round(y + DY + box[1]))
        if x < 0 or y < 0 or x + sprite.width > W or y + sprite.height > H:
            raise ValueError((key, x, y, sprite.size))
        center = ([int(round(pivot[0]+DX)), int(round(pivot[1]+DY))] if pivot is not None
                  else self.joints[bone]['pivot'])
        for color in SKIN if skin else ["normal"]:
            name = key if color == "normal" else key + "_" + color
            if name in self.ids or not re.fullmatch(r"[A-Za-z0-9_]+", name):
                raise ValueError(name)
            self.ids.add(name)
            cond = dict(when or {})
            if skin:
                cond["skin"] = color
            part = dict(id=name, label=label + ("・" + SKIN[color] if skin else ""),
                        group=self.group, x=x, y=y, w=sprite.width, h=sprite.height,
                        bone=bone, pivot=center, when=cond, source=ref or self.ref, **properties)
            if motion:
                part["motion"] = motion
            part["visible"] = active(part, DEFAULT)
            data = tone(sprite, color)
            self.parts.append(part)
            self.images[name] = data

    def compose(self, state=None, hide=()):
        state = DEFAULT | (state or {})
        im = Image.new("RGBA", (W, H))
        for part in self.parts:
            if part["group"] not in hide and active(part, state):
                im.alpha_composite(self.images[part["id"]], (part["x"], part["y"]))
        return im

    def save(self):
        for key, im in self.images.items():
            im.save(self.folder / (key + ".png"), compress_level=3)
        from options import controls
        spec = dict(version=1, width=W, height=H, origin=[DX, DY], defaults=DEFAULT, **controls(),
                    scene=STAGE, joints=self.joints, groups=self.units, parts=self.parts)
        (WORK / "rig.json").write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n")
        self.compose().save(WORK / "output/Mio.png")
        print(len(self.parts), "parts,", sum(p["visible"] for p in self.parts), "visible,",
              len(self.units), "groups,", len(self.joints), "joints")


def joints(r):
    r.joint("root", None, (543, 1010))
    r.joint("stage", None, (543, 800))
    r.joint("body", "root", (543, 932))
    r.joint("waist", "root", (543, 930))
    r.joint("head", "body", (558, 477))
    r.joint("hair", "head", (553, 186))
    for s, f in [("R", -1), ("L", 1)]:
        r.joint("ear"+s, "head", (548+131*f, 158))
        r.joint("eye"+s, "head", EYE_CENTERS[s])
        r.joint("upper"+s, "body", (552+177*f, 580))
        r.joint("elbow"+s, "upper"+s, (552+240*f, 847))
        r.joint("hand"+s, "elbow"+s, (375 if s == "R" else 660, 605 if s == "R" else 906))
        r.joint("thigh"+s, "waist", (543+106*f, 1140))
        r.joint("shin"+s, "thigh"+s, (543+109*f, 1725))
        r.joint("foot"+s, "shin"+s, (543+98*f, 2190))
