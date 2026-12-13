"""Feature-level registration of the portrait and the PSD-only expressions / vowels."""

import math

import cv2
import numpy as np
from PIL import Image, ImageFilter, ImageOps

from artwork import (EYE_CENTERS, FACE_SLOPE, F, artwork, clean, clip, mask,
                     polygon, repaint, rgba, sheet, source, trimmed, VIDEO)

# Affine landmark fit between the high-res clean face and the frame under the glasses.
FACE_POS = (382, 165)
# This transform maps the source artwork to the skin. Eye socket registration
# is separate so moving a lid never changes the cheeks or the jaw.
FIT = np.float64([[.248, -.004, 14.2], [-.009, .235, 17]])
FACE_SIZE = (342, 303)
# Lower half of the face, in portrait pixels. The jaw sits slightly to the
# right of the bridge of the glasses in the original three-quarter portrait.
JAW = (340, 455)
JAW_AXIS = 557
JAW_NARROW = .026
EYE_OPEN = 1.10      # height of the lids; the affine fit flattens the eyes
EYE_WIDTH = 1.0      # keep natural eye width matching the original portrait
ROLL = math.degrees(math.atan(FACE_SLOPE))


def midline(y):
    """Point on the facial axis perpendicular to the eye line, in portrait pixels."""
    (rx,ry), (lx,ly) = EYE_CENTERS["R"], EYE_CENTERS["L"]
    x = (rx+lx)/2 + (y - (ry+ly)/2) * FACE_SLOPE
    return round(x), y


MOUTH = (559, 405)   # centre of the lips, matching the original portrait


def project(im, eye=None):
    matrix = FIT.copy()
    if eye is not None:
        # Apply the same map to the brow, eyelids, whites and both iris colours.
        # Register in the original sampling pass, before the iris is clipped.
        matrix[0] *= EYE_WIDTH
        center = matrix @ [*EYES[eye]["center"], 1]
        matrix[:,2] += np.subtract(EYE_CENTERS[eye], FACE_POS) - center
    matrix *= 3
    matrix[:,2] += 1
    full = cv2.warpAffine(np.array(im.convert("RGBa")), matrix, tuple(3*v for v in FACE_SIZE),
                          flags=cv2.INTER_LINEAR)
    sampled = cv2.resize(full, FACE_SIZE, interpolation=cv2.INTER_AREA)
    return Image.frombytes("RGBa", FACE_SIZE, sampled.tobytes()).convert("RGBA")


def taper(im):
    """Slim the cheeks and jaw of the projected skin; brows, eyes and nose stay."""
    yy, xx = np.indices((im.height, im.width), dtype="float32")
    t = np.clip((yy + FACE_POS[1] - JAW[0]) / (JAW[1] - JAW[0]), 0, 1)
    t = t * t * (3 - 2 * t)
    axis = JAW_AXIS - FACE_POS[0]
    # Measured left/right contour midpoints at y=389, 413 and 444 are
    # 556, 556 and 560.5. Tilt just the lower face, leaving the eyes registered.
    shift = 10.6 * (1 - (1 - t)**2)
    u = (axis + (xx - axis - shift) / (1 - JAW_NARROW * t)).astype("float32")
    v = yy - 2.3*t
    a = cv2.remap(np.asarray(im.convert("RGBa")), u, v, cv2.INTER_CUBIC)
    rgba = np.array(Image.frombytes("RGBa", im.size, a.tobytes()).convert("RGBA"))
    # Restore the fine contour lost to two sampling passes. Keep sub-pixel
    # coverage on the outside and the pale reflected edge just inside the chin.
    alpha = rgba[:,:,3].astype("float32")/255
    edge = cv2.GaussianBlur(alpha,(0,0),.85)
    ink = np.clip((.94-edge)*2.8,0,1)*np.clip((yy-155)/28,0,1)
    weight = ink[:,:,None]*.84
    rgba[:,:,:3] = rgba[:,:,:3]*(1-weight) + [88,34,40]*weight
    return Image.fromarray(rgba)


def dark_ink(im, light=205, spread=70):
    a = np.asarray(im)
    return mask(im, np.clip((light - a[:, :, 1].astype(float)) * (255/spread), 0, 255))


def fill_feature(im, shape, radius=12):
    arr = np.array(im)
    # RGB diffusion is only used inside the skin. The original alpha is not inpainted.
    a = cv2.inpaint(arr[:, :, :3], np.asarray(shape), radius, cv2.INPAINT_NS)
    softened = cv2.GaussianBlur(a, (0, 0), radius/2)
    arr[:, :, :3] = np.where((np.asarray(shape) > 0)[:, :, None], softened, arr[:, :, :3])
    return Image.fromarray(arr)


def face_base(r):
    r.unit("face", "顔・肌", "face_clean")
    face = sheet("face_clean")
    # Extend the cheek colour under the lash and cover the hidden eyelid. Sampling
    # each column from above and below avoids colour bleed from dark hair or glasses.
    a = np.array(face)
    for x0, x1, y0, y1 in ((165, 551, 414, 723), (686, 1092, 411, 704)):
        for y in range(y0, y1):
            t = (y - y0)/(y1 - y0)
            xs = np.clip(np.arange(x0, x1), 240, 1000)
            a[y, x0:x1, :3] = a[y0, xs, :3]*(1-t) + a[y1, xs, :3]*t
    holes = Image.new("L", face.size)
    for region in ((578, 710, 675, 859), (518, 914, 766, 1010)):
        holes.paste(255, region)
    face = fill_feature(Image.fromarray(a), holes, 10)
    r.add("face", "輪郭", taper(project(face)), FACE_POS, "head", skin=True)
    fg = mask(sheet("face_clean"), polygon(face.size,
              [(590,726),(677,726),(677,856),(590,856)], 8, scale=1))
    # The reference mark is the ink at the tip, local (168,207) after projection.
    r.add("nose", "鼻", project(fg), (554-168,375-207), "head", skin=True)
    for side, title, outward in [("R","右",-1),("L","左",1)]:
        x, y = EYE_CENTERS[side]
        cx, cy = x + outward*6, y + 30
        blush = source(6,"Expr_Smile").crop((136,204,163,221))
        yy, xx = np.indices((17,27))
        coverage = np.clip(1-((xx-13)/13)**2-((yy-8)/8)**2,0,1)
        tinted = np.array(blush)
        tinted[:, :, 0] = 247
        tinted[:, :, 1] = np.clip(tinted[:, :, 1].astype(int) - 90, 58, 144)
        tinted[:, :, 2] = 136
        tinted[:, :, 3] = coverage * 124
        r.add("cheek"+side, "頬紅・"+title,Image.fromarray(tinted).resize((58,28),F),
              (cx-29,cy-14),"head", {"blush":"yes"}, ref="06_Expr_Smile")


def brows(r):
    r.unit("brows", "眉", "face_clean")
    for s, title, bounds in [("R", "右", (193,431,540,524)), ("L","左",(694,417,1052,512))]:
        im = dark_ink(artwork("face_clean").crop(bounds), 211, 54)
        im = clean(im, 260, level=90, generated=True)
        img = Image.new("RGBA", (1254,1254))
        img.alpha_composite(im,bounds[:2])
        a = np.array(project(img,s))
        a[:,:,:3] = np.minimum(a[:,:,:3],[119,101,120])
        a[:,:,3] = np.minimum(a[:,:,3].astype(float)*1.23,255)
        brow = Image.fromarray(a)
        x,y,x1,y1 = brow.getbbox()
        at = (FACE_POS[0]+x, FACE_POS[1]+y-2)
        for variant, label, theta, dy in [("natural","通常",0,0),("up","驚き",0,-10),
                                         ("frown","怒り",13,-1),("sad","困り",-13,-2)]:
            piece = brow.crop((x,y,x1,y1))
            rotated = piece.rotate(theta * (1 if s=="L" else -1),Image.Resampling.BICUBIC,expand=True)
            delta = (rotated.width-piece.width)//2,(rotated.height-piece.height)//2
            r.add("brow"+s+"_"+variant, title+"眉・"+label, rotated, (at[0]-delta[0], at[1]-delta[1]+dy),
                  "head",{"brow":variant}, motion="brow")


# Upper edge, iris boundary and lower edge in the reconstructed face atlas.
EYES = {
    "R": dict(center=(410,629), iris=[(330,591),(394,589),(464,598),(482,626),
            (469,667),(434,684),(386,686),(353,665),(334,628)],
        white=[(270,615),(324,600),(383,596),(446,598),(486,609),(527,641),
               (497,671),(466,679),(411,688),(353,689),(312,670),(283,649)],
        lash=[(179,591),(244,580),(271,541),(299,560),(314,542),(358,553),
              (397,539),(500,549),(529,571),(515,585),(542,635),(535,645),
              (481,614),(454,603),(408,598),(350,598),(312,606),(276,618),(288,649),
              (329,675),(362,689),(403,688),(457,678),(506,675),(455,702),
              (374,714),(295,693),(260,670),(247,644)],
        brow_y=545),
    "L": dict(center=(872,614),iris=[(805,586),(848,577),(935,572),(955,591),
            (935,648),(902,668),(843,668),(814,647)],
        white=[(740,630),(774,602),(811,582),(871,577),(934,574),(991,588),
               (1000,597),(979,642),(937,667),(881,673),(815,668),(781,664)],
        lash=[(733,636),(750,556),(838,521),(891,525),(924,513),(918,537),
              (953,529),(987,514),(978,538),(1051,536),(1088,578),(1044,611),
              (997,655),(941,675),(852,691),(774,673),(799,663),(845,669),
              (914,669),(948,661),(981,635),(1000,596),(965,582),(909,577),
              (824,583),(789,598)],
        brow_y=529)
}


def eyes(r):
    face = sheet("face_clean")
    for side, m in EYES.items():
        jp = "右" if side=="R" else "左"
        unit = "eye"+side
        r.unit(unit, jp+"目", "face_clean,06/16/17")
        target = EYE_CENTERS[side]
        # Patch over the iris with the nearby white of the eye at the same height.
        sclera = clip(face,m["white"],.7)
        ary = np.array(sclera)
        cx,cy = m["center"]
        samples = np.array(face)
        for y in range(cy-62,cy+75):
            ref_x = 310 if side=="R" else 969
            row = np.clip(y,620 if side=="R" else 602,655 if side=="R" else 642)
            value = samples[row,ref_x-3:ref_x+4,:3].mean(0)
            ary[y, cx-90:cx+89, :3] = value
        white = project(Image.fromarray(ary),side)
        pupil = clip(face,m["iris"],.55,True)
        rgb = np.array(pupil)
        light = ((rgb[:,:,1]>224) & (rgb[:,:,0]>231) & (rgb[:,:,2]>228)).astype(np.uint8)*255
        shine = project(mask(pupil,light),side)
        # Reconstruct the upper pole, normally under the lid. Clip the original circular
        # iris with the aperture for each eye shape instead of flattening the pupil.
        eye = np.array(repaint(pupil,light,4))
        for y in range(cy-78,cy-12):
            sample = cx + np.arange(-82,83)
            inside = ((sample-cx)**2 + (y-cy)**2 < 71**2) & (eye[y,sample,3]<130)
            xs = sample[inside]
            if len(xs):
                fade = 1.0 - .35 * np.clip((cy-12-y)/66.0, 0.0, 1.0)
                eye[y,xs,:3] = np.clip(eye[cy-10,xs,:3].astype(float) * fade, 0, 255)
                eye[y,xs,3] = 255
        pupil = project(Image.fromarray(eye),side)
        liner = project(dark_ink(clip(face,m["lash"],1),202,48),side)
        # Register the open eye at the portrait position, then scale wide/jito/sleepy
        # about the optical eyelid anchor so mixed left/right eye pairs stay aligned
        # without shifting the eyeballs vertically out of their sockets.
        def open_piece(part):
            x,y,x1,y1 = part.getbbox()
            img = part.crop((x,y,x1,y1))
            yy = FACE_POS[1] + y
            base = target[1] + 11
            img = img.resize((img.width, max(1, round(img.height*EYE_OPEN))), F)
            yy = round(base + (yy-base)*EYE_OPEN)
            return img, x, yy
        open_white = open_piece(white)
        open_lash = open_piece(liner)
        lid_anchor = target[1] + 4
        for variant, name, factor, gaze_y in [("open","通常",1.0,0),("wide","見開き",1.18,0),
                                              ("jito","ジト目",.64,0),("sleepy","眠い",.43,1)]:
            cond = {unit:variant}
            aperture = Image.new("L",FACE_SIZE)
            for role,part,title in [("white",open_white,"白目"),("iris",pupil,"虹彩"),
                                    ("shine",shine,"反射"),("lash",open_lash,"まつ毛")]:
                if role in ("iris","shine"):
                    tile = Image.new("RGBA",FACE_SIZE)
                    tile.alpha_composite(part,(0,gaze_y))
                    tile = mask(tile,aperture)
                    # In the narrowest poses the catchlight is covered by the lashes.
                    if not tile.getbbox():
                        continue
                    x,y,x1,y1 = tile.getbbox()
                    img = tile.crop((x,y,x1,y1))
                    yy = FACE_POS[1]+y
                else:
                    img, x, yy = part
                    if factor != 1.0:
                        img = img.resize((img.width,max(1,round(img.height*factor))), F)
                        yy = round(lid_anchor + (yy-lid_anchor)*factor)
                    if role=="white":
                        aperture.paste(img.getchannel("A"), (x, yy-FACE_POS[1]))
                if role=="lash":
                    # Avoid a pale matte around the lashes on darker complexions.
                    a=np.array(img)
                    a[:,:,:3]=np.minimum(a[:,:,:3], [121,60,56])
                    img=Image.fromarray(a)
                r.add(f"{unit}_{variant}_{role}", f"{jp}目・{name}・{title}", img,
                      (FACE_POS[0]+x,yy),unit,cond|({"iris":"mio"} if role=="iris" else {}),
                      pivot=target,detail=role)
                if role=="iris":
                    ref = trimmed(clean(source(3, "Eye_"+("L" if side=="R" else "R")),150,fill=60))
                    sample = ref.crop((int(.33*ref.width),int(.22*ref.height),
                                       int(.75*ref.width),int(.9*ref.height))).resize(img.size,F)
                    classic = Image.blend(ImageOps.grayscale(img).convert("RGBA"),sample,.48)
                    classic.putalpha(img.getchannel("A"))
                    r.add(f"{unit}_{variant}_blue",f"{jp}目・{name}・銀青",classic,
                          (FACE_POS[0]+x,yy),unit,cond|{"iris":"blue"},pivot=target,
                          detail=role,ref="03_Eye_L,03_Eye_R")
        # Keep the outer rim of the source spectacles out of the lash crops, and align
        # closed/happy/wink to the same optical height and head roll on both sides.
        for variant, name, raw, box, yoff, target_h in [
            ("closed","閉じ目",rgba(VIDEO/"mio-blink.png"),
             (448,320,526,345) if side=="R" else (576,312,646,342),2,14),
            ("happy","笑顔",source(6,"Expr_Smile"),(132,197,166,207),1,12),
            ("wink","ウィンク",source(6,"Expr_Wink"),(129,196,164,205),2,10)
        ]:
            img = dark_ink(raw.crop(box),154,85)
            img = clean(img,area=5,level=95,generated=True,keep=1)
            img = trimmed(img)
            if variant!="closed":
                # Level the raw PSD stroke before mirroring so both sides share the
                # same curve symmetry and follow the portrait head roll cleanly.
                ys, xs = np.where(np.asarray(img.getchannel("A")) > 127)
                raw_deg = math.degrees(math.atan(np.polyfit(xs, ys, 1)[0]))
                img = trimmed(img.rotate(raw_deg, Image.Resampling.BICUBIC, expand=True))
                if side=="L":
                    img = ImageOps.mirror(img)
                img = img.resize((74, target_h), F)
                img = trimmed(img.rotate(ROLL, Image.Resampling.BICUBIC, expand=True))
                a=np.array(img)
                a[:,:,:3]=[66,31,39]
                a[:,0,3]=a[:,-1,3]=0
                img=Image.fromarray(a).filter(ImageFilter.GaussianBlur(.52))
            else:
                img = img.resize((75, target_h), F)
            # Lashes extend further at the temple. Leave room at the bridge.
            x = target[0] + (-4 if side=="R" else 4) - img.width//2
            ys, _ = np.where(np.asarray(img.getchannel("A")) > 127)
            r.add(f"{unit}_{variant}",f"{jp}目・{name}",img,(x,round(target[1]+yoff-ys.mean())),
                  unit,{unit:variant},ref="mio-blink" if variant=="closed" else "06_Expr_"+("Wink" if variant=="wink" else "Smile"))


def mouths(r):
    r.unit("mouth","口・母音","07_Mouth")
    def place(key, label, sprite, ref, extra=0):
        # Bake the head roll into the layer once for identical PNG, PSD and
        # canvas placement. Register the visible lips, excluding crop padding.
        tile = trimmed(sprite).rotate(ROLL+extra, Image.Resampling.BICUBIC, expand=True)
        origin = (MOUTH[0]-tile.width//2, MOUTH[1]-tile.height//2)
        r.add("mouth_"+key,label,tile,origin,"head",{"mouth":key},ref=ref)
    base = artwork("face_clean")
    smile = dark_ink(base.crop((531,914,755,991)),216,55).resize((56,18),F)
    # Recover the line and the small reflected glint of the movie smile.
    a = np.array(smile)
    # The lower lip has a much lighter fill than the two corners.
    color = a[:,:,:3].astype("float32")
    a[:,:,:3] = color*.68 + np.minimum(color,[125,37,44])*.32
    yy,xx = np.indices(a.shape[:2])
    lip = np.exp(-((xx-28)/12)**2-((yy-12)/2.5)**2)
    glint = np.exp(-((xx-26)/2.9)**2-((yy-14)/.88)**2)
    base = Image.new("RGBA",smile.size,(227,95,109,0))
    base.putalpha(Image.fromarray(np.uint8(57*lip)))
    base.alpha_composite(Image.fromarray(a))
    light = Image.new("RGBA",smile.size,"white")
    light.putalpha(Image.fromarray(np.uint8(243*glint)))
    smile = Image.alpha_composite(base,light)
    # The portrait smile already rises by about 1.4 degrees. Flipping it
    # vertically for the frown also reverses this small intrinsic angle.
    smile_roll = 1.4
    place("smile","微笑",smile,"face_clean",extra=-smile_roll)
    vowels = {}
    # A connected contour inside the mouth is filled, so teeth and tongue stay opaque
    # while the adjacent cheeks, nose and chin from the source patch are removed.
    for name, label, wh in [("Closed","閉じ口",(44,10)),("A","あ",(43,34)),("I","い",(52,16)),
                            ("U","う",(21,15)),("E","え",(48,21)),("O","お",(27,30))]:
        im = source(7,"Mouth_"+name).crop((16,68,172,170))
        a = np.array(im)
        binary = (a[:,:,1] < (200 if name=="Closed" else 194)).astype(np.uint8)
        contours,_ = cv2.findContours(binary,cv2.RETR_EXTERNAL,cv2.CHAIN_APPROX_SIMPLE)
        matte = np.zeros_like(binary)
        cv2.drawContours(matte,[max(contours,key=cv2.contourArea)],0,255,-1)
        if name=="Closed":
            matte = np.maximum(matte,np.array(dark_ink(im,199,45))[:,:,3])
        a[:,:,3] = cv2.GaussianBlur(matte,(3,3),.65)
        a[:,:,:3] = cv2.inpaint(a[:,:,:3], (np.array(im)[:,:,3]<128).astype(np.uint8),3,cv2.INPAINT_TELEA)
        sprite = trimmed(Image.fromarray(a)).resize(wh,F)
        vowels[name] = sprite
        place(name.lower(),label,sprite,"07_Mouth_"+name)
    for name, title, sprite, bounds, wh in [
        ("jito","ジト目","Jito",(196,237,218,249),(35,9)),
        ("sleepy","寝ぼけ","Sleepy",(176,231,201,247),(27,12)),
        ("surprised","驚き","Surprised",(197,230,218,250),(20,22)),
        ("laugh","笑顔","Smile",(171,233,207,253),(45,22)),
        ("wink","ウィンク","Wink",(171,232,202,247),(41,10))]:
        im = source(6, "Expr_"+sprite).crop(bounds)
        piece = trimmed(dark_ink(im,214,31)).resize(wh,F)
        if name == "jito":
            piece = ImageOps.flip(trimmed(smile)).resize(wh,F)
        elif name in ("laugh","surprised"):
            piece = vowels["E" if name=="laugh" else "O"].resize(wh,F)
        elif name=="wink":
            piece = trimmed(smile).resize(wh,F)
        extra = {"wink":3, "jito":smile_roll}.get(name,0)
        place(name,title,piece,"06_Expr_"+sprite,extra=extra)


def face(r):
    face_base(r)
    brows(r)
    eyes(r)
    mouths(r)
