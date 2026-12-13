"""Match Mio's exposed skin to the torso, then thread the arms through the sleeves.

All fitting is done in portrait pixels. Only the skin is retinted, and a
single fitted neutral layer supplies each set of four interchangeable tones.
"""
import cv2
import numpy as np
from PIL import Image

from artwork import DX, DY, SKIN, tone
from arms import SIDES, POSITIONS
from sleeves import ramp, colored, remap, replace_sprite


def skin_sample(r, p, torso=False):
    """Diffuse skin just below the collarbone or on the shoulder cap."""
    a = np.asarray(r.images[p["id"]])
    red, green, blue, alpha = a.astype("int16").transpose(2,0,1)
    y, x = np.indices(alpha.shape)
    y += p["y"]-DY
    d = np.abs(x+p["x"]-DX-552)
    patch = ((y>=534)&(y<610)&(d<150) if torso else
             (y>=537)&(y<586)&(d>160)&(d<212))
    # Exclude specular edges, undersides of folds, accessories and outline ink.
    sel = patch&(alpha>215)&(red>green+6)&(red>210)&(green>152)&(blue>140)&(blue<=green+16)
    if sel.sum()<80:
        raise ValueError("No diffuse skin sample at "+p["id"])
    return np.median(a[sel,:3],axis=0)


def tint_skin(im, correction):
    pixels = np.array(im)
    red, green, blue = pixels[:, :, :3].astype("float32").transpose(2,0,1)
    # Expose the midtones while protecting white highlights, dark lines and
    # pieces of non-skin art (a bracelet and the portrait's robe piping).
    weight = ramp((red-155)/70)*ramp((green-93)/82)*ramp((red-green-1)/14)
    weight *= ramp((green-blue+20)/18)*ramp((250-green)/19)*(pixels[:,:,3]>0)
    rgb = pixels[:, :, :3]+weight[:,:,None]*np.clip(correction,[-6,-9,-10],[10,16,19])
    pixels[:, :, :3] = np.rint(np.clip(rgb,0,255))
    return Image.fromarray(pixels)


def match_skin(r, index):
    # Use the two bare collarbone references. The small offset keeps them
    # consistent with the cheeks in the portrait under the same light.
    target = np.mean([skin_sample(r, index["shoulder_"+k], True)
                      for k in ("off","aqua")], axis=0) + [.5,-.5,-1.5]
    shifts = {}
    for side, _, _ in SIDES:
        for pose in POSITIONS:
            suffix = f"_{side}_{pose}"
            for light in (True,False):
                key = ("bareUpper" if light else "upper")+suffix
                if pose=="rest":
                    key = "restUpper"+suffix if light else "underarm_"+side
                shifts[side,pose,light] = target-skin_sample(r,index[key])
    for p in r.parts:
        if p["when"].get("skin")!="normal":
            continue
        key = p["id"]
        if key.startswith("shoulder_"):
            if key=="shoulder_miko":
                shift = target-skin_sample(r,p,True)
            elif key in ("shoulder_school","shoulder_street","shoulder_gothic","shoulder_summer"):
                # Here the exposed area is below the chin, in shadow.
                shift = np.array([3,4,6])
            else:
                continue
        elif p.get("arm"):
            if key.startswith(("restFore_","restPalm","finger")):
                # The split portrait hand keeps one correction on both sides
                # of each knuckle and at the independent wrist.
                shift = np.array([1,1,2])
            else:
                light = key.startswith(("bare","restUpper_","restBare_","restHidden_"))
                shift = shifts[p["arm"],p["pose"],light]
        else:
            continue
        base = tint_skin(r.images[key], shift)
        for name in SKIN:
            uid = key if name=="normal" else key+"_"+name
            assert uid in index
            r.images[uid] = tone(base,name)


def apply(r):
    index = {p["id"]:p for p in r.parts}
    match_skin(r,index)
    mark = len(r.parts)
    for side, title, _ in SIDES:
        for pose in POSITIONS:
            suffix = f"_{side}_{pose}"
            light = index[("restUpper" if pose=="rest" else "bareUpper")+suffix]
            elbow = index[("restBare" if pose=="rest" else "bareFore")+suffix]
            align_cuffs(r,index,side,pose,light,elbow)
            gothic(r,index,side,title,pose,light,elbow)
            robe(r,index,side,title,pose)
            if pose in ("heart","wave","peace","point"):
                separate_wrist(r,index,side,title,pose)
    extra,r.parts = r.parts[mark:],r.parts[:mark]
    # Keep the PSD groups contiguous. Wrist skin sits under both robe halves.
    behind = [p for p in extra if p["group"]=="sleeveBack"]
    pos = next(i for i,p in enumerate(r.parts) if p["group"]=="sleeveBack")
    r.parts[pos:pos] = behind
    for p in extra:
        if p["id"].startswith("innerWrist"):
            anchor = index[f'cuff_black_{p["arm"]}_{p["pose"]}']
            r.parts.insert(r.parts.index(anchor),p)
        elif p["id"].startswith("piping_"):
            key = ("cap_" if p["pose"]=="rest" else "cuff_")+p["id"][7:]
            r.parts.insert(r.parts.index(index[key])+1,p)


def add_attached(r, anchor, uid, label, im, xy, condition, *, behind=False, skin=False, ref=None):
    """Preserve the bone and pose of the fabric or skin the piece belongs to."""
    group = "sleeveBack" if behind else anchor["group"]
    r.unit(group,r.units[group],ref or anchor["source"])
    r.add(uid,label,im,(xy[0]-DX,xy[1]-DY),anchor["bone"],condition,
          np.array(anchor["pivot"])-(DX,DY),anchor.get("motion"),skin=skin,
          arm=anchor["arm"],pose=anchor["pose"],side=anchor["side"])


def separate_wrist(r, index, side, title, pose):
    """Recover the visible skin between bracelet and robe on the gesture sheet.

    The heart patch straddles two cloth layers. Extract it once from their
    registered union, then let each of the three sleeve colours frame it.
    """
    suffix = f"_{side}_{pose}"
    hand = index["hand"+suffix]
    pivot = np.array(hand["pivot"])
    x0,y0 = pivot-(72 if side=="L" else 45,39)
    size = (118,132)
    inset = Image.new("RGBA",size)
    for stem in ("cuff_black","sleeve_black"):
        p = index[stem+suffix]
        inset.alpha_composite(r.images[p["id"]],(p["x"]-x0,p["y"]-y0))
    red,g,b,a = np.asarray(inset).astype("int16").transpose(2,0,1)
    select = (red>166)&(g>101)&(g<red-7)&(red>b+6)&(red-g<85)&(a>87)
    _, labels, stats, _ = cv2.connectedComponentsWithStats(np.uint8(select))
    component = 1+np.argmax(stats[1:,4])
    if stats[component,4]<700:
        raise ValueError(("missing wrist",side,pose))
    keep = np.uint8(labels==component)
    # Move the boundary into the original dark outline and pad beneath it.
    # The bracelet itself stays on the cloth, outside the recolourable skin.
    shape = cv2.morphologyEx(keep,cv2.MORPH_CLOSE,np.ones((3,3),np.uint8))
    cut = cv2.GaussianBlur(np.float32(shape),(3,3),.62)
    pad = cv2.dilate(shape,np.ones((7,7),np.uint8))
    _, nearest = cv2.distanceTransformWithLabels(1-keep,cv2.DIST_L2,5,labelType=cv2.DIST_LABEL_PIXEL)
    rgb = np.asarray(inset)[keep>0,:3][nearest-1]
    skin = colored(rgb,pad)
    # Preserve the shading in the hollow of the cuff while balancing its hue.
    skin = tint_skin(skin, np.array([4,6,9]))
    sleeve = index["sleeve_black"+suffix]
    add_attached(r,sleeve,"innerWrist"+suffix,
                 title+"・振袖の内側の手首・"+POSITIONS[pose],skin,(x0,y0),
                 {"arm"+side:pose,"sleeve":["black","indigo","crimson"]},skin=True)
    for color in ("black","indigo","crimson"):
        for prefix in ("cuff_","sleeve_"):
            p = index[prefix+color+suffix]
            im = r.images[p["id"]]
            mask = Image.new("L",im.size,255)
            mask.paste(Image.fromarray(np.uint8(np.rint((1-cut)*255))),(x0-p["x"],y0-p["y"]))
            a = np.array(im)
            a[:,:,3] = cv2.multiply(a[:,:,3],np.asarray(mask),scale=1/255)
            a[a[:,:,3]==0] = 0
            replace_sprite(r,p,Image.fromarray(a),p["x"],p["y"])


def forearm_axis(upper,elbow):
    shoulder = np.array(upper["pivot"])
    delta = np.array(elbow["pivot"])-shoulder
    v = delta/np.linalg.norm(delta)
    return v,upper["side"]*np.array((v[1],-v[0]))


def frame(upper, axis, along, across):
    """Grid in which s follows the humerus and u points outwards on either side."""
    v,n = axis
    p = np.array(upper["pivot"])
    corners = np.array([p+s*v+u*n for s in along for u in across])
    origin = np.floor(corners.min(axis=0)).astype(int)-3
    w,h = np.ceil(corners.max(axis=0)).astype(int)-origin+4
    y,x = np.indices((h,w),dtype="float32")
    x += origin[0]-p[0]
    y += origin[1]-p[1]
    return origin, x*v[0]+y*v[1], x*n[0]+y*n[1]


def gothic(r, index, side, title, pose, upper, elbow):
    """Fit the gather to the arm and fold the underside behind its silhouette."""
    from arms import caps
    from sleeves import cross_sections, cast_shadow
    from artwork import mask
    suffix = f"_{side}_{pose}"
    part = index["cap_gothic"+suffix]
    axis = forearm_axis(upper,elbow)
    low, high = cross_sections(r,upper,*axis)
    short = pose=="heart"
    start, length = (-57,199) if short else (-59,263)
    centre = (low+high)*.5
    t0 = 101 if short else 145
    c = float(np.median(centre[t0-4:t0+5]))
    radius = float(np.median(high[t0-4:t0+5]-low[t0-4:t0+5]))*.5
    width = max(158 if short else 181, (radius+9)/.294)
    src = caps("gothic")
    tex = np.asarray(src.convert("RGBa"))
    at,s,u = frame(upper,axis,(-80,237),(-148,148))
    t = (s-start)/length
    # Keep the cap in the bodice armhole. Slide the lower part into line
    # with the biceps instead of carrying the shoulder offset to the frill.
    offset = 20*(1-ramp(t/.52))+c*ramp(t/.52)
    scale = width*(1+.12*np.exp(-((t-.37)/.16)**2))
    x = (u-offset)/scale+.5
    # Let the lace curl up at the sides and around the back.
    fold = (2*x-1)**2*ramp((t-.67)/.30)
    y = t+fold*.055
    def sample(y):
        buf = remap(tex,x*src.width-.5,y*src.height-.5)
        return Image.frombytes("RGBa",s.shape[::-1],buf.tobytes()).convert("RGBA")
    front = sample(y)
    # Aperture at the shoulder. The back lace is cropped with the lining.
    return_edge = np.interp(x,[.2,.24,.29,.34,.4,.45,.5,.54,.57,.61],
                            [110,108,105,94,84,72,56,41,23,3])
    inside = ramp((return_edge-y*src.height)/2)*ramp((x-.19)/.02)
    back = mask(front,np.uint8(ramp(inside*2)*255))
    front = mask(front,np.uint8((1-inside)*255))
    # The return is made from the original scalloped lace. Shade its inside.
    reach = np.clip(1-((x-.5)/.48)**2,0,1)**.55
    frill = sample(y-.073*reach)
    cloth = np.array(frill)
    cloth[:,:,:3] = np.clip(cloth[:,:,:3]*[.55,.50,.59]+[12,8,16],0,255)
    cloth[:,:,3] = np.uint8(cloth[:,:,3]*ramp((y-.89)/.035))
    back.alpha_composite(Image.fromarray(cloth))
    replace_sprite(r,part,front,*at)
    add_attached(r,part,"lining_gothic"+suffix,title+"・ゴシック・袖裏・"+POSITIONS[pose],
                 back,at,part["when"],behind=True)
    shade = index["shade_gothic"+suffix]
    replace_sprite(r,shade,cast_shadow(r,upper,part,axis[0]),upper["x"],upper["y"])


def align_cuffs(r,index,side,pose,upper,elbow):
    """Register both lips of each existing short sleeve on the same arm."""
    from sleeves import cross_sections, cast_shadow
    suffix = f"_{side}_{pose}"
    v,n = forearm_axis(upper,elbow)
    inner,outer = cross_sections(r,upper,v,n)
    for style in ("summer","school","street"):
        front = index["cap_"+style+suffix]
        back = index["lining_"+style+suffix]
        # Keep the shoulder seam fixed on fitted tops, ease in towards the
        # measured arm centre at the cuff. Summer has a free upper opening.
        summer = style=="summer"
        short = pose=="heart"
        last = 101 if short else (185 if summer else 126)
        centre = .5*(inner[last]+outer[last])
        offset = (-8+(5*abs(v[0]) if pose=="hip" else 0)) if style=="street" else 0
        radius = .5*(outer[last]-inner[last])
        for piece in (front,back):
            im = r.images[piece["id"]]
            pad = 40
            x0,y0 = piece["x"]-pad,piece["y"]-pad
            y,x = np.indices((im.height+pad*2,im.width+pad*2),dtype="float32")
            dx,dy = x+x0-upper["pivot"][0], y+y0-upper["pivot"][1]
            s,u = dx*v[0]+dy*v[1], dx*n[0]+dy*n[1]
            if summer:
                t = s/(148 if short else 220)
                med = (inner[74]+outer[74])/2
                move = med+(centre-med)*ramp((t-.28)/.53)
                width = max(1.,(.5*(outer[72]-inner[72])+8)/(41 if short else 51))
                expand = 1+(width-1)*(1-ramp((t-.46)/.43))
                # Let the fabric gather at the inner armhole, where the
                # original accessory was narrower than the skin underneath.
                expand += .10*ramp(-u/45)*ramp((.65-t)/.3)
            else:
                ease = ramp((s-69)/55)
                move = ease*(centre-offset)
                expand = 1+ease*(np.clip((radius+15)/66,.86,1.06)-1)
            shift = (u-offset-move)/expand + offset-u
            buf = remap(np.asarray(im.convert("RGBa")),x-pad+n[0]*shift,y-pad+n[1]*shift)
            out = Image.frombytes("RGBa",s.shape[::-1],buf.tobytes()).convert("RGBA")
            replace_sprite(r,piece,out,x0,y0)
        shade = index["shade_"+style+suffix]
        replace_sprite(r,shade,cast_shadow(r,upper,front,v),upper["x"],upper["y"])


# Curves traced at each change of direction on the robe sheets. u runs from
# the armpit outwards. s is measured from the shoulder towards the elbow.
TURN = {
    "restL": ([-23,-20,-5,10,25,40,55,70,85,95],[104,99,81,72,67,64,60,59,60,62]),
    "restR": ([-33,-20,-5,10,25,40,55,70,85],[91,78,70,65,60,58,58,61,68]),
    "down": ([-51,-35,-20,-5,10,25,40,55,70,85],[84,67,50,39,30,23,18,15,16,21]),
    "wave": ([-71,-50,-35,-20,-5,10,25,40,55,70,85],[102,87,76,66,58,52,47,43,39,38,40]),
    "peace": ([-65,-50,-35,-20,-5,10,25,40,55,70,85],[107,90,83,75,68,61,56,52,48,46,47]),
    "point": ([-64,-50,-35,-20,-5,10,25,40,55,70,85],[77,67,57,49,43,37,33,30,27,26,29]),
    "hip": ([-34,-26,-20,-5,10,25,40,55,62],[74,66,61,52,47,45,46,52,59]),
    "heart": ([-48,-35,-20,-5,10,25,40,55,64],[65,58,48,40,38,39,42,47,56]),
}
# Satin lining, rolled seam, reflected highlight and edge piping.
FABRIC = {
    "black": ([80,27,44],[52,48,56],[100,94,105],[223,218,228]),
    "indigo": ([54,80,120],[24,37,68],[68,92,141],[210,232,255]),
    "crimson": ([116,44,42],[93,14,31],[158,38,54],[251,198,112]),
}


def remove_hair(r, cap):
    """Reconstruct the folded fabric under the blue lock baked into the portrait."""
    src = r.images[cap["id"]]
    y,x = np.indices((src.height,src.width),dtype="float32")
    xx,yy = x+cap["x"]-DX,y+cap["y"]-DY
    fade = ramp((743-xx)/8)*ramp((yy-663)/12)*ramp((777-yy)/19)
    # Continue the undisturbed crease at its measured slope under the lock.
    def band(d):
        return np.interp(d,[699,714,730,738,746,754,762,770,778,786],
                         [748,729,709,700.5,692.5,685,679.5,673.5,669,665])
    delta = band(xx+29)-band(xx)
    texture = remap(np.asarray(src), x+29, y+delta)
    a = np.array(src)
    mix = (fade*ramp(texture[:,:,3].astype(float)/170))[:,:,None]
    a[:,:,:3] = np.rint(a[:,:,:3]*(1-mix)+texture[:,:,:3]*mix*.85)
    a[a[:,:,3]==0] = 0
    r.images[cap["id"]] = Image.fromarray(a)


def robe(r,index,side,title,pose):
    """Form a turned, lined opening, registered against the painted near edge."""
    from scipy.interpolate import PchipInterpolator
    from sleeves import alpha_at
    suffix = f"_{side}_{pose}"
    resting = pose=="rest"
    upper = index["underarm_"+side if resting else "upper"+suffix]
    lower = index[("robe_black" if resting else "sleeve_black")+suffix]
    at,s,u = frame(upper,forearm_axis(upper,lower),(-24,141),(-90,112))
    knots, values = TURN[pose+side if resting else pose]
    f = PchipInterpolator(knots,values)
    station = np.clip(u,knots[0],knots[-1])
    q = 2*(station-knots[0])/(knots[-1]-knots[0])-1
    arch = np.sqrt(np.clip(1-q*q,0,1))
    # Distances measured normal to the curve keep the piping at constant
    # thickness while the arm tilts. Both lips meet at the two side turns.
    distance = (s-f(station))/np.hypot(1,f(station,1))
    spread = 22*arch
    ends = ramp((u-knots[0])/3)*ramp((knots[-1]-u)/3)
    back = ends*ramp((distance+spread+1)/1.6)*ramp((7-distance)/3)
    sheen = np.exp(-((distance+spread-2)/1.6)**2)
    around = ramp((distance+spread)/np.maximum(1,spread))
    glint = np.exp(-((q-.22)/.47)**2)
    w = 3+2*arch
    edge = ends*ramp((distance+w+.7)/1.45)*ramp((w+2-distance)/2)
    stripe = ramp((distance+3.4)/1.3)*ramp((-.4-distance)/1.1)
    bevel = ramp((distance+w-.5)/2.2)*ramp((w+1-distance)/2)
    shade = index["shade_robe"+suffix]
    y,x = np.indices(s.shape)
    orig = alpha_at(r,shade,x+at[0],y+at[1])
    skin = alpha_at(r,upper,x+at[0],y+at[1])
    cast = .32*ramp((distance+19)/15)*ramp((3-distance)/7)*ends*skin
    replace_sprite(r,shade,colored((119,42,52),np.maximum(orig,cast)),*at)
    for color, label in (("black","墨"),("indigo","藍"),("crimson","紅")):
        front = index[("cap_" if resting else "cuff_")+color+suffix]
        if side=="L" and resting:
            remove_hair(r,front)
        inner, base, high, trim = np.array(FABRIC[color],float)
        light = .46+.44*around+.22*glint
        rgb = inner*light[:,:,None]+(high*.78)*sheen[:,:,None]
        rgb *= (.54+.46*ramp((distance+spread)/1.6))[:,:,None]
        liner = colored(rgb,back)
        cloth = base+(high-base)*(.18+.73*glint)[:,:,None]
        cloth *= (.44+.56*bevel)[:,:,None]
        light = (.59+.41*arch)*(.85+.15*glint)
        cloth = cloth*(1-stripe[:,:,None])+trim*(stripe*light)[:,:,None]
        binding = colored(cloth,edge)
        desc = title+"・振袖・"+label+"・"+POSITIONS[pose]
        add_attached(r,front,"lining_"+color+suffix,desc+"・裏地",
                     liner,at,front["when"],behind=True)
        add_attached(r,front,"piping_"+color+suffix,desc+"・折り返し",
                     binding,at,front["when"])
