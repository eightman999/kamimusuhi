"""Fit the cloth around each deltoid in the upper-arm frame.

The cuff is an opening in front of the upper arm. Its back lip sits under the
skin and its front lip casts a short soft shadow onto that same arm. The three
drawables share the pivot of the arm; the elbow and fingers stay independent.
"""
from functools import lru_cache

import cv2
import numpy as np
from PIL import Image

from artwork import DX, DY, sheet
from arms import POSITIONS, SIDES


@lru_cache(maxsize=1)
def satin():
    # The source is front-lit ivory satin. Keep just the fabric component and
    # resample it in premultiplied space, including the single line of piping.
    a = np.asarray(sheet("off_sleeve").convert("RGBa"))
    row = a[:, :, 3] > 127
    assert a.shape == (1164, 1351, 4) and row[300:985].any(axis=1).all()
    return a


def remap(data, x, y):
    return cv2.remap(data, x.astype("float32"), y.astype("float32"), cv2.INTER_CUBIC)


def ramp(x):
    t = np.clip(x, 0, 1)
    return t*t*(3-2*t)


def colored(rgb, coverage):
    pixels = np.empty((*coverage.shape, 4), "uint8")
    pixels[:, :, :3] = np.clip(rgb, 0, 255)
    pixels[:, :, 3] = np.rint(255*np.clip(coverage, 0, 1))
    pixels[pixels[:, :, 3] == 0] = 0
    return Image.fromarray(pixels)


def alpha_at(r, part, x, y):
    a = np.asarray(r.images[part["id"]].getchannel("A"))
    return remap(a, x-part["x"], y-part["y"]).astype("float32")/255


def cross_sections(r, upper, v, n):
    """Measure the two sides separately; several elbows are foreshortened."""
    y, x = np.indices((200, 241), dtype="float32")
    x -= 120
    px, py = upper["pivot"]
    skin = alpha_at(r, upper, px+x*n[0]+y*v[0], py+x*n[1]+y*v[1]) > .5
    if not skin[15:125].any(axis=1).all():
        raise ValueError(upper["id"])
    inside = np.argmax(skin, axis=1)-120
    outside = 120-np.argmax(skin[:, ::-1], axis=1)
    # The heart arm goes out of sight behind the forearm. Continue the two
    # side contours through that occlusion, not through the diagonal cut.
    if upper["pose"] == "heart":
        inside[93:] = inside[92]
        outside[117:] = outside[116]
    return inside, outside


def fitted_sleeve(r, upper, elbow, band):
    sign, pose = upper["side"], upper["pose"]
    shoulder = np.array(upper["pivot"])
    v = elbow["pivot"] - shoulder
    v = v / np.linalg.norm(v)
    n = sign*np.array([v[1], -v[0]])
    inside, outside = cross_sections(r, upper, v, n)
    # Station distances are portrait pixels down the arm. Start inside the
    # draped neckline. Shorten in projection where the elbows point at us.
    start = 54 if pose == "rest" else 49
    hem = {"rest": 166, "hip": 171, "heart": 135}.get(pose, 159)
    # Four samples per axis keep the angled cuff clean on the native canvas.
    aa = 4
    x0 = 86 if sign==1 else 233
    left, top = shoulder-(x0, 100)
    w = h = 320
    y, x = np.indices((h*aa, w*aa), dtype="float32")
    x = (x+.5)/aa-.5-x0
    y = (y+.5)/aa-.5-100
    u = x*n[0]+y*n[1]
    s = x*v[0]+y*v[1]
    def span(at):
        i = np.arange(at-6, at+7)
        a, b = np.mean(inside[i]), np.mean(outside[i])
        return .5*(a+b), .5*(b-a)
    c0, r0 = span(start)
    cm, rm = span((start+hem)//2)
    c1, r1 = span(hem)
    t = (s-start)/(hem-start)
    mid = np.interp(t, [0, .5, 1], [c0, cm, c1])
    radius = r1 + 8
    width = np.interp(t, [0, .48, .8, 1], [r0+5, rm+9, r1+8, radius])
    if pose == "heart":
        # The crossed forearm hides the underarm. Leave a triangular gusset
        # underneath the neckline instead of ending the cloth above the wrist.
        width += 25*ramp((mid-u)/37)*ramp((.86-t)/.44)
    side = (u-mid)/width
    # Texture widths are measured at the top, middle, and straight bottom
    # of the hem. The billow and the pinched satin folds are in the artwork.
    sx = np.interp(t, [0, .46, 1], [425, 384, 353])
    sy = 310 + 676*(t + 5*np.minimum(side**2, 1)/(hem-start))
    tex = remap(satin(), 674+sx*side, sy)
    front = (tex[:, :, 3]/255.)*ramp((s-start)/1.4)
    colors = np.divide(tex[:, :, :3].astype("float32")*255,
                       np.maximum(tex[:, :, 3:], 1))
    # The folded top is in front of the sleeve. Its underside loses light at
    # the seam. Sample its actual contour so the shadow turns with the pose.
    xx, yy = shoulder[0]+x, shoulder[1]+y
    shade = alpha_at(r, band, xx-4*v[0], yy-4*v[1])
    soft = cv2.GaussianBlur(shade, (0,0), aa*4)
    dark = .18*shade+.22*soft+.21*ramp((-side+.25)/1.38)+.09*ramp((side-.6)/.64)
    colors = colors*(1-dark[:, :, None])+dark[:, :, None]*np.array([66,42,73])
    # Draw the lower inside as an ellipse in arm coordinates. Between its
    # two dark corners the actual skin obscures the entire back edge.
    du = (u-c1)/(radius+.2)
    dv = (s-hem+10)/11
    radial = np.hypot(du, dv)
    liner = ramp((1.022-radial)*21)
    wine = ramp((.99-radial)*9)[:, :, None]
    lining = [57,27,43]+wine*np.array([61,23,29])
    # Skin colour is not baked into the shadow. It can be changed after fitting.
    bare = alpha_at(r, upper, xx, yy)
    delta = s-hem+9.2*du**2
    shadow = (.22*ramp(1-delta/15)+.18*ramp(1-delta/5))*ramp((delta+7)/5)
    above = alpha_at(r, band, xx+v[0]*3, yy+v[1]*3)
    shadow += .16*cv2.GaussianBlur(above, (0,0), aa*2)
    pixels = [
        colored(lining, liner),
        colored((126,46,54), shadow*bare),
        colored(colors, front),
    ]
    def downsample(im):
        a = cv2.resize(np.array(im.convert("RGBa")), (w,h), interpolation=cv2.INTER_AREA)
        return Image.frombytes("RGBa", (w,h), a.tobytes()).convert("RGBA")
    return (left-DX, top-DY), [downsample(im) for im in pixels]


def replace_sprite(r, p, im, x, y):
    l, t, _, _ = im.getbbox()
    im = im.crop(im.getbbox())
    p.update(x=int(x+l), y=int(y+t), w=im.width, h=im.height)
    r.images[p["id"]] = im


def shoulders(r):
    """Meet the sloping collarbone without changing elbow or wrist sites.

    The reference poses use two different sets of shoulders. The crown of
    the deltoid wants almost the same height on both sheets, even when the
    arm lifts. Ease the corrections out before the sleeve starts.
    """
    for p in r.parts:
        if not p["id"].startswith(("bareUpper_", "restUpper_", "upper_", "underarm_")):
            continue
        pose = p["pose"]
        formal = p["id"].startswith(("upper_", "underarm_"))
        lift = ({"rest":0, "hip":2.2, "heart":1}.get(pose, 1.7) if formal else
                {"rest":-1, "hip":5.8, "down":5.1, "wave":-.8, "heart":-4.6,
                 "peace":-1.6, "point":-3.3}[pose])
        if not lift:
            continue
        src = r.images[p["id"]]
        y, x = np.indices((src.height+8, src.width), dtype="float32")
        d = p["side"]*(p["x"]+x-DX-552)
        row = y+p["y"]-DY-8
        weight = ramp((d-132)/28)*ramp((221-d)/40)*ramp((592-row)/53)
        raw = remap(np.asarray(src.convert("RGBa")), x, y-8-weight*lift)
        out = Image.frombytes("RGBa", (src.width, src.height+8), raw.tobytes()).convert("RGBA")
        # Leave the original below the socket, including its exact edge alpha.
        out.paste(src.crop((0, 592+DY-p["y"], src.width, src.height)),
                  (0, 600+DY-p["y"]))
        replace_sprite(r, p, out, p["x"], p["y"]-8)


def turn_under(r, cap, upper, axis, style):
    """Separate the painted interior ellipses on the loose sleeve sheet."""
    src = r.images[cap["id"]]
    y, x = np.indices((src.height, src.width), dtype="float32")
    x += cap["x"]-upper["pivot"][0]
    y += cap["y"]-upper["pivot"][1]
    u = upper["side"]*(axis[1]*x-axis[0]*y)
    v = axis[0]*x+axis[1]*y
    # Cuff opening centre, radius and near edge, in the unrotated art.
    cx, radius, rim, depth = {"school":(0, 62, 127, 8),
                              "summer":(0, 68, 200, 8),
                              "street":(-8, 59, 133, 9)}[style]
    if cap["pose"]=="heart" and style=="summer":
        u *= 148/116
        v *= 220/148
    if cap["pose"]=="hip" and style=="street":
        v += 5*axis[1]
        u -= 5*axis[0]*upper["side"]
    def bow(z):
        return 1-np.sqrt(np.clip(1-z*z, 0, 1))
    cut = v-rim-depth*bow((u-cx)/radius)
    if style == "summer":
        # The top aperture is tilted and the ribbon covers its front lip.
        inside = 36+.45*(u-7)-13*bow((u-7)/40)-v
        cut = np.maximum(cut, np.minimum(inside, 40-np.abs(u-7)))
    a = np.array(src)
    back = a.copy()
    back[:, :, 3] = np.rint(back[:, :, 3]*np.clip(cut+4, 0, 1))
    a[:, :, 3] = np.rint(a[:, :, 3]*np.clip(1.5-cut, 0, 1))
    origin = (cap["x"]-DX, cap["y"]-DY)
    replace_sprite(r, cap, Image.fromarray(a), cap["x"], cap["y"])
    return Image.fromarray(back), origin


def cast_shadow(r, upper, fabric, axis):
    """Confine the cloth contact to this pose's skin, up to the elbow."""
    y, x = np.indices((upper["h"], upper["w"]), dtype="float32")
    x += upper["x"]
    y += upper["y"]
    skin = np.asarray(r.images[upper["id"]].getchannel("A"))/255.
    cuff = alpha_at(r, fabric, x, y)
    # A short occlusion shadow sits directly under the piping. The softer
    # cast travels towards the elbow. A robe opens towards the shoulder.
    hem = alpha_at(r, fabric, x-5*axis[0], y-5*axis[1])
    a = (.20*cv2.GaussianBlur(hem,(0,0),3.8)+.22*cv2.GaussianBlur(cuff,(0,0),2.4))
    return colored((112,39,55), skin*a*(1-cuff))


def other_sleeves(r, index, side, title, pose, upper, elbow):
    suffix = f"_{side}_{pose}"
    axis = elbow["pivot"]-np.array(upper["pivot"])
    axis = axis/np.linalg.norm(axis)
    for style, label in (("summer", "夏衣"), ("school", "制服"), ("street", "ストリート"),
                         ("gothic","ゴシック"), ("black","振袖")):
        robe = style=="black"
        if robe:
            skin = index["underarm_"+side] if pose=="rest" else index["upper"+suffix]
            cap = index[("cap_black" if pose=="rest" else "cuff_black")+suffix]
        else:
            skin = upper
            cap = index["cap_"+style+suffix]
        label = title+"・"+label+"・"+POSITIONS[pose]
        props = dict(bone=skin["bone"], pivot=np.array(skin["pivot"])-(DX,DY),
                     arm=side, pose=pose, side=skin["side"], motion=cap.get("motion"))
        if style not in ("black", "gothic"):
            back, pos = turn_under(r, cap, skin, axis, style)
            r.unit("sleeveBack", "袖口の奥", cap["source"])
            r.add("lining_"+style+suffix, label+"・裏地", back, pos, when=cap["when"], **props)
        shade = cast_shadow(r, skin, cap, -axis if robe else axis)
        r.unit("sleeveShade", "袖の落ち影", cap["source"])
        when = {k:v for k,v in skin["when"].items() if k!="skin"} if robe else cap["when"]
        r.add("shade_"+("robe" if robe else style)+suffix, label+"・落ち影", shade,
              (skin["x"]-DX, skin["y"]-DY), when=when, **props)


def fit(r):
    shoulders(r)
    index = {p["id"]:p for p in r.parts}
    stacks = [
        ("sleeveBack", "袖口の奥", "armRoot"),
        ("sleeveShade", "袖の落ち影", "top"),
        ("sleeveFront", "オフショルダー・袖の前布", "top"),
    ]
    mark = len(r.parts)
    for side, title, sign in SIDES:
        for pose, name in POSITIONS.items():
            suffix = f"_{side}_{pose}"
            upper = index[("restUpper" if pose=="rest" else "bareUpper")+suffix]
            elbow = index[("restBare" if pose=="rest" else "bareFore")+suffix]
            other_sleeves(r, index, side, title, pose, upper, elbow)
            wing = pose if pose in ("rest", "hip", "heart") else "lift"
            band = index[f"shoulderBand_{side}_normal_{wing}"]
            origin, tiles = fitted_sleeve(r, upper, elbow, band)
            when = {"arm"+side:pose, "top":"off", "sleeve":"bare"}
            for (key, label, _), im in zip(stacks, tiles):
                r.unit(key, label, "off_sleeve")
                r.add(key+suffix, title+"・オフショルダー・"+label.split("・")[-1]+"・"+name, im, origin, upper["bone"], when,
                      np.array(upper["pivot"])-(DX,DY), upper["motion"], arm=side, pose=pose, side=sign)
    additions, r.parts = r.parts[mark:], r.parts[:mark]
    for key, _, before in stacks:
        at = next(i for i,p in enumerate(r.parts) if p["group"]==before)
        r.parts[at:at] = [p for p in additions if p["group"]==key]
