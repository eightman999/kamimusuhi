"""Register each attached leg pose at the same hip height and detach its footwear.

All tracing coordinates below refer to the original 22_Leg_Poses cutouts.  The
front leg is listed last.  Left and right refer to the character, not the viewer.
"""

from dataclasses import dataclass
from functools import lru_cache

import cv2
import numpy as np
from PIL import Image
from scipy.interpolate import PchipInterpolator
from scipy.ndimage import gaussian_filter1d, median_filter

from artwork import F, source


@dataclass(frozen=True)
class Leg:
    side: str
    knee: int
    ankle: int
    # Rows of the skin silhouette: y, left outline, right outline. The first
    # row is below the source skirt. Hidden edges continue behind the front leg.
    sides: list
    # Shoe opening followed by the outer bounds to exclude the opposite foot.
    shoe: list


POSES = {
    "stand": ("Standing", "直立", 224, 828, [
        Leg("R", 574, 929, [
            (381,84,212),(425,93,210),(500,111,206),(565,120,208),(596,118,205),
            (648,109,196),(703,104,194),(754,107,191),(840,123,184),
            (902,132,183),(930,133,185),(946,133,185)],
            [(91,920),(132,926),(134,943),(139,936),(153,933),(154,929),(168,929),
             (169,933),(179,934),(185,940),(185,925),(221,920),(223,1123),(91,1123)]),
        Leg("L", 574, 929, [
            (381,237,365),(425,239,356),(500,243,339),(565,242,330),(596,245,332),
            (648,253,339),(703,255,345),(754,258,341),(840,265,326),
            (902,266,317),(930,264,315),(946,264,315)],
            [(227,920),(264,925),(264,939),(269,934),(280,933),(281,929),(293,929),
             (294,933),(309,936),(315,943),(316,926),(350,920),(350,1123),(227,1123)]),
    ]),
    "cross": ("Crossed", "脚組み", 230, 821, [
        Leg("L", 573, 888, [
            (387,241,354),(450,231,335),(528,218,309),(572,214,299),(640,207,295),
            (694,199,286),(744,193,271),(789,187,254),(838,182,237),
            (870,175,225),(900,167,221)],
            [(120,863),(172,875),(170,897),(178,889),(192,889),(194,886),(208,888),
             (207,892),(219,897),(223,881),(230,901),(227,937),(228,969),
             (230,1012),(227,1074),(120,1074)]),
        Leg("R", 574, 935, [
            (387,107,240),(450,128,244),(525,155,249),(571,167,255),(628,169,253),
            (665,167,257),(718,172,265),(761,182,268),(804,198,271),
            (862,219,279),(898,230,285),(926,237,293),(957,242,298)],
            [(221,931),(238,932),(242,952),(251,942),(260,940),(259,935),(277,933),
             (279,938),(289,937),(295,943),(292,925),(342,922),(346,1125),(212,1125),
             (220,1072),(228,1050),(229,1010),(230,974),(227,956)]),
    ]),
    "walk": ("Walking", "歩き", 235, 826, [
        Leg("R", 567, 849, [
            (382,114,232),(448,132,243),(528,159,264),(571,170,278),(626,202,307),
            (676,232,327),(750,267,340),(817,303,356),(838,311,367),(848,314,369),(868,321,369)],
            [(262,830),(311,848),(316,854),(328,854),(331,857),(342,856),(349,858),
             (354,865),(363,856),(368,845),(362,824),(430,811),(430,1047),(262,1047)]),
        Leg("L", 570, 941, [
            (382,212,348),(448,208,327),(510,205,304),(576,198,286),(627,200,286),
            (684,197,289),(725,194,286),(781,190,271),(848,184,249),
            (925,171,230),(962,163,226)],
            [(50,922),(163,931),(167,939),(170,936),(181,937),(185,942),(201,948),
             (207,961),(223,957),(228,938),(258,928),(258,1124),(50,1124)]),
    ]),
    "up": ("Leg_Up", "膝上げ", 243, 826, [
        Leg("L", 575, 933, [
            (377,242,377),(445,245,360),(506,248,344),(570,243,332),(646,251,335),
            (697,247,339),(760,247,331),(849,249,310),(896,247,299),
            (936,241,295),(953,240,294)],
            [(191,916),(242,928),(242,946),(245,938),(259,934),(260,931),(274,932),
             (274,935),(286,938),(293,948),(296,930),(346,919),(346,1124),(191,1124)]),
        Leg("R", 440, 610, [
            (348,118,248),(385,138,253),(417,155,259),(435,160,261),(444,151,261),
            (462,133,256),(480,121,245),(503,113,222),(543,107,191),
            (563,104,175),(581,98,161),(605,92,152),(631,95,139)],
            [(43,560),(102,571),(93,596),(93,607),(99,623),(105,619),(120,623),
             (121,621),(134,621),(135,624),(141,621),(153,596),(174,596),
             (182,804),(43,804)]),
    ]),
    "sit": ("Sitting", "座り", 239, 973, [
        Leg("R", 326, 697, [
            (266,115,224),(280,104,230),(294,93,233),(305,90,235),
            (316,93,237),(338,110,238),(355,134,236),(360,138,235),
            (392,131,226),(445,116,216),(483,111,210),(531,113,199),
            (599,117,184),(642,119,176),(680,117,173),(710,115,172)],
            [(70,660),(117,673),(115,699),(120,707),(125,699),(142,698),(144,694),
             (158,694),(160,698),(171,699),(174,680),(211,669),(222,908),(70,908)]),
        Leg("L", 326, 697, [
            (266,254,359),(280,248,374),(294,245,385),(305,243,388),
            (316,241,385),(338,240,368),(355,242,344),(360,243,340),
            (392,252,347),(445,262,362),(483,268,367),(531,279,365),
            (599,294,361),(642,302,359),(680,305,361),(710,306,363)],
            [(258,669),(304,680),(306,699),(318,698),(319,694),(335,694),(336,698),
             (353,699),(358,707),(363,699),(361,673),(409,660),(409,908),(258,908)]),
    ]),
}

SCALE = 1.39
LEGWEAR = {
    "white": (14, "・白タイツ", "14_Outfit_Summer/Legwear.png"),
    "black": (20, "・黒タイツ", "20_Outfit_Street/Legwear.png"),
}


def _foot(src, points):
    poly = np.asarray(points, np.int32)
    x, y, w, h = cv2.boundingRect(poly)
    sprite = src[y:y+h, x:x+w].copy()
    # Close extraction holes from the source's white matte and remove its rim.
    solid = (sprite[:, :, 3] > 155).astype("uint8")
    contours, _ = cv2.findContours(solid, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    solid[:] = 0
    cv2.drawContours(solid, contours, -1, 255, cv2.FILLED)
    solid = cv2.erode(solid, np.ones((3, 3), np.uint8), iterations=2)
    opening = cv2.fillPoly(np.zeros_like(solid), [poly - np.int32([x,y])], 255)
    keep = cv2.bitwise_and(solid, opening)
    _, ids, stats, _ = cv2.connectedComponentsWithStats(keep)
    keep = 255 * (ids == 1 + np.argmax(stats[1:, 4])).astype("uint8")
    holes = (keep > 0) & (sprite[:, :, 3] < 80)
    if holes.any():
        sprite[:, :, :3] = cv2.inpaint(sprite[:, :, :3], holes.astype("uint8"), 3, cv2.INPAINT_TELEA)
    # The upper rim runs directly across the ankle. Remove any attached slivers
    # of skin from the shoe so changing the skin palette cannot leave pink edges.
    red, green, blue = sprite[:, :, :3].astype("float32").transpose(2, 0, 1)
    skin = (red > 159) & (red > blue + 17) & (red > green + 16)
    sprite[skin & (np.arange(h)[:, None] < 70), :3] = [50,42,50]
    # The rear sneaker in several poses is painted with the pale sheet colour.
    # Neutralise just that print fade, retaining the original sole and laces.
    interior=keep>192
    low=np.percentile(sprite[:,:,:3][interior],6)
    if low>55:
        sprite[:,:,:3]=np.clip((sprite[:,:,:3].astype(float)-low)*(202/(224-low))+27,0,255)
    sprite[:, :, 3] = cv2.GaussianBlur(keep, (5,5), .65)
    return Image.fromarray(sprite), x, y


def _profile(leg, rows):
    y, l, r = np.asarray(leg.sides).T
    sample = np.clip(rows, y[0], y[-1])
    return PchipInterpolator(y, np.stack((l,r), axis=1))(sample).T


def _limb(src, center, top, pose, leg, occluder):
    start = round((1150 - top) / SCALE)
    end = leg.sides[-1][0]
    rows = np.arange(start, end + 1)
    left, right = _profile(leg, rows)
    first = leg.sides[0][0]
    # The source sitting pose has a flared hem framing the knees. Reduce the
    # foreshortened width slightly for the lower, straight hems of the new rig.
    if pose == "sit":
        taper = np.exp(-((rows-307)/27)**2)*15
        if leg.side == "R":
            left += taper
        else:
            right -= taper
    # Continue the hidden thighs to the shared waist without copying the skirt.
    f = np.clip((first - rows) / (first - start), 0, 1)
    hip = center + (-77 if leg.side == "R" else 77)
    left += f * (hip - 70 - left)
    right += f * (hip + 70 - right)
    if pose == "sit":
        # The seated knees bulge outward below the hem. Smoothly continue that
        # curve into the covered section rather than joining it at a corner.
        if leg.side == "R":
            left = gaussian_filter1d(left, 7)
        else:
            right = gaussian_filter1d(right, 7)
    x = int(left.min()) - 4
    xx = np.arange(x, int(right.max())+5)[None, :]
    yy = rows[:, None]
    u = (xx - left[:, None]) / (right - left)[:, None]
    v = np.maximum(yy, first)
    natural_l, natural_r = _profile(leg, v[:, 0])
    sample_x = natural_l[:, None] + (natural_r - natural_l)[:, None] * u
    rgb = cv2.remap(src[:, :, :3], sample_x.astype("float32"),
                    np.broadcast_to(v, u.shape).astype("float32"), cv2.INTER_LINEAR).astype("float32")

    # Paint back the pieces occluded at the crossing. Keep the visible side's
    # natural shading intact and put the seam several pixels under the front leg.
    if occluder is not None:
        lo, hi = _profile(occluder, v[:, 0])
        behind = np.minimum(sample_x - lo[:, None], hi[:, None] - sample_x)
        bg = np.array([220,174,170]) if pose != "up" else np.array([240,199,192])
        weight = np.clip((behind + 4) / 4, 0, 1)[:, :, None]
        rgb = rgb * (1 - weight) + bg * weight
    cover = np.clip((first - yy + 6 - 37*u*(1-u)) / 33, 0, 1)[:, :, None]
    rgb = rgb * (1 - cover) + np.array([223,178,175]) * cover
    # Extend the calf just inside the ankle opening, behind the tongue.
    foot = np.clip((yy - leg.ankle + 4) / 4, 0, 1)[:, :, None]
    rgb = rgb * (1 - foot) + rgb[leg.ankle-start-5] * foot
    distance = np.minimum(xx-left[:,None], right[:,None]-xx)
    edge = np.clip(1.75 - distance, 0, 1)[:, :, None]
    rgb = rgb * (1 - edge) + np.array([103,59,60]) * edge
    a = np.uint8(255 * np.clip(distance + .85, 0, 1))
    return np.dstack((np.uint8(np.clip(rgb, 0, 255)), a)), x, start, u, yy


@lru_cache(maxsize=4)
def _hosiery(index, side):
    # Trace the garment's silhouette independently of left/right alignment.
    tex = np.array(source(index, "Legwear"))
    if side == "R":
        tex = tex[:, :tex.shape[1]//2]
    else:
        tex = tex[:, tex.shape[1]//2:]
    valid = tex[:, :, 3] > 176
    def edge(a):
        pos = np.argmax(a, axis=1).astype("float32")
        return gaussian_filter1d(median_filter(pos, 7), 3)
    l = edge(valid)
    r = tex.shape[1]-1-edge(valid[:, ::-1])
    # White tights have small extraction gaps on their embroidered garters.
    if index == 20:
        valid &= (tex[:,:,0] < 159) | (np.arange(tex.shape[0])[:,None] < 57)
    rgb = cv2.inpaint(tex[:,:,:3], np.uint8(~valid), 3, cv2.INPAINT_TELEA)
    return rgb, l, r


def _stocking(index, leg, limb, u, yy):
    tex, left, right = _hosiery(index, leg.side)
    band, knee, ankle = (42, 124, 275) if index == 14 else (50, 151, 337)
    start = max(leg.sides[0][0]-56, leg.knee - 149)
    curve = np.clip(4*u*(1-u), 0, 1)
    gap = yy-start-7*curve
    v = np.interp(yy, [start, leg.knee, leg.ankle, leg.sides[-1][0]],
                  [band, knee, ankle, ankle+12])
    v = np.maximum(v, band+6*curve).astype("float32")
    l = np.interp(v, np.arange(len(left)), left)
    width = np.interp(v, np.arange(len(left)), right-left)
    x = (l+2 + u * (width - 4)).astype("float32")
    rgb = cv2.remap(tex, x, v, cv2.INTER_CUBIC)
    dist = np.minimum(u,1-u) * np.sum(limb[:,:,3] > 0, axis=1)[:,None]
    rim = np.clip(2 - np.minimum(dist,gap), 0, 1)[:,:,None]
    edge = [91,98,127] if index == 14 else [31,30,40]
    rgb = np.uint8(rgb*(1-rim) + edge*rim)
    # Preserve the curved top seam of each cuff and leave exposed skin above it.
    alpha = np.uint8(limb[:,:,3] * np.clip(gap+0.5,0,1))
    if index == 14:
        # Reveal the selected leg palette through the side cutout.
        visible_skin = (rgb[:,:,0].astype(int) > rgb[:,:,2].astype(int)+15) & (v<76) & (v>55)
        cut = cv2.GaussianBlur(np.uint8(visible_skin)*255, (3,3), .55)
        alpha = cv2.multiply(alpha, 255-cut, scale=1/255)
    return np.dstack((rgb,alpha))


def legs(r):
    for key, (name, title, center, top, pair) in POSES.items():
        ref = f"22_Leg_Poses/{name}.png"
        src = np.array(source(22, name))

        def place(x, y):
            return round(543 + (x-center)*SCALE), round(top + y*SCALE)

        r.unit("Legs_"+key, "脚・"+title, ref)
        for i, leg in enumerate(pair):
            side = leg.side
            label = title + ("・右" if side == "R" else "・左")
            front = pair[-1] if i == 0 and key in ("walk", "cross", "up") else None
            limb, x, y, u, yy = _limb(src, center, top, key, leg, front)
            knee = leg.knee - y

            def joint(row):
                l, h = _profile(leg, [row])
                return place((l[0]+h[0])/2, row)

            # Warp each full stocking once, before the overlapping joint cuts.
            textures = {"none": (limb, "", ref)}
            for mode, (index, text, path) in LEGWEAR.items():
                textures[mode] = (_stocking(index, leg, limb, u, yy), text, ref + " + " + path)
            for part, bone, start, end, pivot in [
                ("太腿", "thigh", 0, knee+13, None),
                ("膝下", "shin", knee-14, limb.shape[0], joint(leg.knee)),
            ]:
                for mode, (arr, text, origin) in textures.items():
                    img = Image.fromarray(arr[start:end])
                    img = img.resize((round(img.width*SCALE),round(img.height*SCALE)),F)
                    cond = {"leg":key}
                    if mode != "none" or bone == "shin":
                        cond["tights"] = mode
                    r.add(f"{bone}{side}_{key}_{mode}", label+part+text, img, place(x,y+start),
                          bone+side, cond, pivot=pivot, skin=mode == "none", ref=origin)
            shoe, sx, sy = _foot(src, leg.shoe)
            shoe = shoe.resize((round(shoe.width*SCALE),round(shoe.height*SCALE)),F)
            r.add(f"foot{side}_{key}", label+"靴", shoe, place(sx,sy), "foot"+side,
                  {"leg":key}, pivot=joint(leg.ankle))
