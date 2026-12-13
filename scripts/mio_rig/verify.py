"""Validate all authored switches, part files, reachable layers, assembly and web atlas pixels."""
import hashlib
import json
import csv
from functools import lru_cache
from itertools import product

import cv2
import numpy as np
from PIL import Image

from artwork import WORK,QA,OUT,W,H,DX,DY,active,rgba,DEFAULT,Rig
from preview import board
from options import outfit


def state_for(p):
    state=DEFAULT.copy()
    state.update({k:(v[0] if isinstance(v,list) else v) for k,v in p["when"].items()})
    if "heart" in (state["armR"],state["armL"]):
        state.update(armR="heart",armL="heart")
    return state


def load():
    spec=json.loads((WORK/"rig.json").read_text())
    r=Rig()
    r.parts=spec["parts"]
    r.images={p["id"]:rgba(WORK/"parts"/(p["id"]+".png")) for p in r.parts}
    return r,spec


def validate(r,spec):
    assert len(r.images)==len(r.parts)
    assert set(p.stem for p in (WORK/"parts").glob("*.png"))==set(r.images)
    assert all(p["bone"] in spec["joints"] and p["group"] in spec["groups"] for p in r.parts)
    assert set(DEFAULT)==set(spec["options"])
    assert W==spec["width"] and H==spec["height"]
    seen=set()
    alpha=[]
    for p in r.parts:
        im=r.images[p["id"]]
        assert im.mode=="RGBA" and im.size==(p["w"],p["h"])
        assert 0<=p["x"]<=W-im.width and 0<=p["y"]<=H-im.height
        assert im.getbbox()==(0,0,*im.size),p["id"]
        assert active(p,DEFAULT)==p["visible"]
        for key,choices in p["when"].items():
            allowed=set(choices if isinstance(choices,list) else [choices])
            assert allowed<=spec["options"][key].keys(),(p["id"],key)
        state=state_for(p)
        assert active(p,state),p["id"]
        seen.update(p["id"] for p in r.parts if active(p,state))
        hist=im.getchannel("A").histogram()
        n=im.width*im.height
        assert hist[0]<n
        if p["id"]=="stage_lake":
            assert hist[255]==n
        else:
            assert hist[0]>0,p["id"]
        alpha.append(dict(id=p["id"],group=p["group"],title=p["label"],format=im.mode,
                          width=im.width,height=im.height,x=p["x"],y=p["y"],bone=p["bone"],
                          pivot_x=p["pivot"][0],pivot_y=p["pivot"][1],
                          transparent=round(hist[0]/n,6),opaque=round(hist[255]/n,6),
                          visible=p["visible"],file="parts/"+p["id"]+".png",source=p["source"],
                          group_label=spec["groups"][p["group"]],motion=p.get("motion",""),
                          when=json.dumps(p["when"],separators=(",",":"))))
    assert len(seen)==len(r.parts)
    with (WORK/"parts.tsv").open("w",encoding="utf-8-sig",newline="") as f:
        w=csv.DictWriter(f,fieldnames=alpha[0].keys(),delimiter="\t")
        w.writeheader()
        w.writerows(alpha)
    assert r.compose().tobytes()==rgba(WORK/"output/Mio.png").tobytes()
    records=json.loads((WORK/"source/catalog.json").read_text())
    for entry in records:
        raw=WORK/"source"/entry["path"]
        assert hashlib.sha256(raw.read_bytes()).hexdigest()==entry["sha256"],raw
        trial=entry["preview"]
        assert trial["camera"] in ("face","bust","full")
        assert trial["tab"] in ("expression","pose","outfit","style","stage")
        for k,v in trial["choice"].items():
            assert v in spec["options"][k],entry["id"]
        for family in ("expressions","outfits"):
            if family in trial:
                assert trial[family] in spec[family],entry["id"]
    return dict(layers=len(seen),default_layers=sum(p["visible"] for p in r.parts),
                transparent_layers=len(seen)-1,groups=len(spec["groups"]),
                joints=len(spec["joints"]),source_files=len(records),
                choices=sum(map(len,spec["options"].values())))


def check_web(r,spec):
    js=(OUT/"rig.js").read_text()
    browser=json.loads(js.removeprefix("window.MIO_DATA=").strip().removesuffix(";"))
    for k in spec.keys()-{"parts"}:
        assert browser[k]==spec[k],k
    atlases=browser["atlases"]
    assert set(f.name for f in OUT.glob("atlas-*.webp"))=={p["file"] for p in atlases}
    for p,b in zip(r.parts,browser["parts"],strict=True):
        assert {k:v for k,v in p.items() if k!="source"}=={k:v for k,v in b.items() if k!="tile"}
    for i,page in enumerate(atlases):
        canvas=Image.open(OUT/page["file"]).convert("RGBA")
        cover=np.zeros((canvas.height,canvas.width),np.uint8)
        for p in browser["parts"]:
            n,x,y=p["tile"]
            if n!=i:
                continue
            w,h=p["w"],p["h"]
            assert not np.any(cover[y:y+h,x:x+w]),p["id"]
            cover[y:y+h,x:x+w]=1
            tile=canvas.crop((x,y,x+w,y+h))
            assert r.images[p["id"]].tobytes()==tile.tobytes(),p["id"]
    return dict(atlases=len(atlases),identical_web_textures=len(r.images))


def connected(r,choice,groups,roi):
    # Use only the body pieces and arm or leg being measured. An unrelated
    # rear hair sheet could otherwise conceal a disconnected limb.
    x,y,x1,y1=roi
    alpha=np.zeros((y1-y,x1-x),np.uint8)
    for p in groups:
        if not active(p,choice): continue
        tile=r.images[p["id"]]
        u,v=p["x"]-x-DX,p["y"]-y-DY
        a,b=max(0,u),max(0,v)
        c,d=min(x1-x,u+tile.width),min(y1-y,v+tile.height)
        if c<=a or d<=b: continue
        src=np.asarray(tile.getchannel("A"))[b-v:d-v,a-u:c-u]
        np.maximum(alpha[b:d,a:c],src,out=alpha[b:d,a:c])
    _,labels,st,_=cv2.connectedComponentsWithStats((alpha>95).astype("uint8"))
    return [t.tolist() for t in st[1:] if t[4]>4200]


def topology(r,spec):
    report={"arm_cases":0,"leg_cases":0,"gaps":[]}
    base=[p for p in r.parts if p["group"] in ("skin","upperBase","top","waistSkin","obi")]
    for s in "RL":
        groups=base+[p for p in r.parts if p.get("arm")==s]
        for sleeve in spec["options"]["sleeve"]:
            for top in spec["options"]["top"]:
                for pose in spec["options"]["arm"+s]:
                    test=DEFAULT|dict(top=top,sleeve=sleeve,armR=pose,armL=pose)
                    islands=connected(r,test,groups,(-255,300,1350,1460))
                    if len(islands)!=1:
                        report["gaps"].append((top,s,sleeve,pose,islands))
                    report["arm_cases"]+=1
    groups=[p for p in r.parts if p["group"].startswith("Legs_") or p["group"]=="skirt"]
    for bottom in spec["options"]["bottom"]:
        for leg in spec["options"]["leg"]:
            for tights in spec["options"]["tights"]:
                test=DEFAULT|dict(bottom=bottom,leg=leg,tights=tights)
                islands=connected(r,test,groups,(10,815,1090,2475))
                if len(islands)!=1:
                    report["gaps"].append((bottom,leg,tights,islands))
                report["leg_cases"]+=1
    return report


def check_bands(r,spec):
    """At the midpoint of the cloth, the hem should wrap past the outer arm."""
    parts=[p for p in r.parts if p["id"].startswith(("restUpper_","bareUpper_","shoulderBand_"))]
    offsets=[]
    for side,sign in (("R",-1),("L",1)):
        for pose in spec["options"]["arm"+side]:
            line={"hip":592,"heart":606,"rest":620}.get(pose,616)
            for fit in spec["options"]["fit"]:
                state=DEFAULT|outfit("off")|dict(armR=pose,armL=pose,fit=fit)
                chosen=[p for p in parts if p["arm"]==side and active(p,state)]
                upper,band=chosen
                assert band["group"]=="shoulderBand" and upper["group"]=="armRoot"
                assert band["bone"]==upper["bone"]=="upper"+side
                def outside(p):
                    row=line+DY-p["y"]
                    a=np.asarray(r.images[p["id"]].getchannel("A"))[row]
                    return int(np.max(sign*(np.flatnonzero(a>127)+p["x"]-DX-552)))
                overhang=outside(band)-outside(upper)
                offsets.append(overhang)
                assert 2<=overhang<=20,(fit,pose,side,overhang)
    return dict(band_cases=len(offsets),band_margin_px=[min(offsets),max(offsets)])


def check_cuffs(r, spec):
    """The near lip crosses the arm, the far lip goes behind it.

    Work in the shared pivot frame. Strip away bangs, bodice and crossing
    forearms: none of these should be needed to plug a hole in the cuff.
    """
    editable = ("sleeveBack_", "sleeveShade_", "sleeveFront_")
    ids = {p["id"]:p for p in r.parts}
    order = {p["id"]:i for i,p in enumerate(r.parts)}
    count = switches = 0
    for side in "RL":
        upper = [p for p in r.parts if p["bone"]=="upper"+side
                 and p["id"].startswith(("restUpper_", "bareUpper_", "shoulderBand_", *editable))]
        for pose in spec["options"]["arm"+side]:
            case = DEFAULT|outfit("off")|dict(armR=pose, armL=pose)
            for fit in spec["options"]["fit"]:
                for skin in spec["options"]["skin"]:
                    state = case|dict(fit=fit, skin=skin)
                    back, arm, shade, front, fold = [p for p in upper if active(p, state)]
                    assert [p["group"] for p in (back, arm, shade, front, fold)] == [
                        "sleeveBack", "armRoot", "sleeveShade", "sleeveFront", "shoulderBand"]
                    assert all(p["pivot"] == arm["pivot"] for p in (back, shade, front))
                    def matte(p):
                        patch = Image.new("L", (360, 340))
                        ox = 248 if side=="R" else 112
                        patch.paste(r.images[p["id"]].getchannel("A"),
                                    (ox+p["x"]-arm["pivot"][0], 95+p["y"]-arm["pivot"][1]))
                        return np.asarray(patch)
                    b, a, shadow, f, c = map(matte, (back, arm, shade, front, fold))
                    assert np.count_nonzero((b>200)&(a>225)) > 300, back["id"]
                    assert np.count_nonzero((c>200)&(f>225)) > 900, fold["id"]
                    assert np.count_nonzero((shadow>14)&(a>215)&(f<30)&(c<30)) > 100, arm["id"]
                    assert not np.any((shadow>20)&(a<12)), shade["id"]
                    # Exposed arm inside the back ellipse and a visible turn at the sides.
                    under = np.count_nonzero((a>215)&(b>128)&(f<100))
                    turns = np.count_nonzero((a<100)&(b>105)&(f<120))
                    assert under>12 and turns>3, (back["id"],under,turns)
                    count += 1
            # Changing the extra sleeve keeps a single, correctly ordered cuff.
            for k in spec["options"]["sleeve"]:
                if k=="bare":
                    continue
                state = case|{"sleeve":k}
                assert not any(active(p,state) for p in upper if p["id"].startswith(editable))
                if k in ("school","street","summer"):
                    arm = next(p for p in upper if p["group"]=="armRoot" and active(p,state))
                    back = ids[f"lining_{k}_{side}_{pose}"]
                    front = ids[f"cap_{k}_{side}_{pose}"]
                    assert active(back,state) and active(front,state)
                    assert order[back["id"]]<order[arm["id"]]<order[front["id"]]
                    assert back["pivot"]==front["pivot"]==arm["pivot"]
                switches += 1
    return dict(off_cuff_cases=count, alternate_sleeve_cases=switches)


def complexion(r):
    """Compare diffuse skin on the collarbone and shoulder, preserving the same
    sample sites for all four palettes. Never average in hair, seams or trim.
    """
    from artwork import SKIN
    from arms import POSITIONS
    ids = {p["id"]:p for p in r.parts}
    def samples(key, body):
        p = ids[key]
        red,g,b,a = np.asarray(r.images[key]).astype("int16").transpose(2,0,1)
        y,x = np.indices(a.shape)
        d = np.abs(x+p["x"]-DX-552)
        y += p["y"]-DY
        area = ((d<150)&(y>=534)&(y<610) if body else
                (d>160)&(d<212)&(y>=537)&(y<586))
        patch = area&(a>215)&(red>g+6)&(red>210)&(g>152)&(b>140)&(b<=g+16)
        assert patch.sum()>=80, key
        colors=[]
        for skin in SKIN:
            uid = key if skin=="normal" else key+"_"+skin
            pixels = np.asarray(r.images[uid])
            assert np.array_equal(pixels[:,:,3],a)
            colors.append(np.median(pixels[patch,:3],axis=0))
        return np.array(colors)

    torso = np.stack([samples("shoulder_"+k,True) for k in ("miko","off","aqua")])
    shoulders = []
    for side in "RL":
        for pose in POSITIONS:
            for light in (False,True):
                k=("bareUpper" if light else "upper")+f"_{side}_{pose}"
                if pose=="rest":
                    k = f"restUpper_{side}_rest" if light else "underarm_"+side
                shoulders.append(samples(k,False))
    # Report the largest median RGB-channel difference for every pair.
    return np.max(np.abs(np.stack(shoulders)[:,None,:,:]-torso[None,:,:,:]),axis=3)


def check_tailoring(r,spec):
    ids = {p["id"]:p for p in r.parts}
    order = {p["id"]:i for i,p in enumerate(r.parts)}
    def alpha(p,roi):
        x,y=roi["x"]-p["x"],roi["y"]-p["y"]
        return np.asarray(r.images[p["id"]].getchannel("A").crop((x,y,x+roi["w"],y+roi["h"])))
    cases = wrists = 0
    for side in "RL":
        for pose in spec["options"]["arm"+side]:
            suffix = f"_{side}_{pose}"
            for style in ("black","indigo","crimson","summer","school","street","gothic"):
                state = DEFAULT|dict(armR=pose,armL=pose,sleeve=style)
                robe = style in ("black","indigo","crimson")
                arm = (("upper" if robe else "bareUpper")+suffix if pose!="rest" else
                       "underarm_"+side if robe else "restUpper"+suffix)
                back = ids["lining_"+style+suffix]
                front = ids[("cuff_" if robe and pose!="rest" else "cap_")+style+suffix]
                shade = ids["shade_"+("robe" if robe else style)+suffix]
                for p in (back,ids[arm],shade,front):
                    assert active(p,state) and p["bone"]=="upper"+side
                assert order[back["id"]]<order[arm]<order[front["id"]]
                b = alpha(back,back)>90
                a = alpha(ids[arm],back)>160
                assert np.count_nonzero(b&a)>50, (back["id"],"unseated")
                if robe:
                    edge=ids["piping_"+style+suffix]
                    assert active(edge,state) and edge["pivot"]==front["pivot"]==back["pivot"]
                    assert order[edge["id"]]>order[front["id"]]
                    assert np.count_nonzero(b&~a&(alpha(front,back)<100)&(alpha(edge,back)<100))>10
                    assert np.count_nonzero((alpha(edge,back)>150)&a)>50
                cases += 1
                if not robe or pose not in ("wave","point","peace","heart"):
                    continue
                # The skin window between bangle and sleeve must remain a
                # separate, visible patch and follow the forearm's rotation.
                lower = ids["sleeve_"+style+suffix]
                levels = []
                for skin in ("deep","tan","normal","winter"):
                    uid = "innerWrist"+suffix+("" if skin=="normal" else "_"+skin)
                    p=ids[uid]
                    assert active(p,state|{"skin":skin}) and p["pivot"]==lower["pivot"]
                    assert order[uid]<order[front["id"]]<order[lower["id"]]
                    visible = (alpha(p,p)>220)&(alpha(front,p)<35)&(alpha(lower,p)<35)
                    assert visible.sum()>480,uid
                    levels.append(float(np.median(np.asarray(r.images[uid])[visible,1])))
                    wrists+=1
                assert np.all(np.diff(levels)>3),(style,pose,levels)
    delta = complexion(r)
    assert delta.max()<=9,delta.max()
    return dict(other_cuff_cases=cases, inner_wrist_cases=wrists, skin_pairs=delta.size,
                skin_mean_max_channel=round(float(delta.mean()),2),
                skin_max_channel=float(delta.max()))


def check_face(r,spec):
    """Check visible ink in the same portrait coordinate system as the PSD."""
    parts = {p["id"]:p for p in r.parts}
    options = spec["options"]
    # The face must not depend on a particular outfit, arm pose or backdrop.
    rules = {"face":{"skin","blush"}, "brows":{"brow"}, "mouth":{"mouth"},
             "eyeR":{"eyeR","iris"}, "eyeL":{"eyeL","iris"}, "glasses":{"glasses","chain"},
             "fringe":{"hair","fringe"}}
    for p in r.parts:
        group = p["group"]
        if group in rules:
            assert p["when"].keys() <= rules[group], p["id"]
            assert p["bone"] == (group if group in ("eyeR","eyeL") else "head"), p["id"]

    @lru_cache(None)
    def alpha(key):
        p = parts[key]
        x, y = p["x"]-DX, p["y"]-DY
        crop = (390-x,210-y,710-x,465-y)
        return np.asarray(r.images[key].getchannel("A").crop(crop))

    for skin in options["skin"]:
        suffix = "" if skin=="normal" else "_"+skin
        for key in ("face","nose"):
            assert np.array_equal(alpha(key),alpha(key+suffix)),(key,skin)
    skin = alpha("face")>200
    for mouth in options["mouth"]:
        key = "mouth_"+mouth
        lips = alpha(key)>127
        y,x = np.where(lips)
        assert not np.any(lips & ~skin), key
        assert abs(x.mean()+390-559)<2.5 and abs(y.mean()+210-405)<2.5, key
        assert y.min()+210>=386 and y.max()+210<=425, key
    for rim in ("rimR","rimL"):
        assert np.any((alpha(rim)>64)&(alpha("rimBridge")>64)), rim
    for frame in ("rimL","eyewear_gold","eyewear_visor"):
        assert np.any((alpha(frame)>64)&(alpha("chain")>64)), frame

    # Union of all fully open and partially open sclera masks. The opaque
    # frame must clear even the widest opening throughout the glasses gesture.
    whites = np.zeros_like(skin)
    min_gap = float("inf")
    eye_cy = {"R": {}, "L": {}}
    for side in "RL":
        unit = "eye"+side
        pivot = spec["joints"][unit]["pivot"]
        cx,cy = pivot[0]-DX, pivot[1]-DY
        assert all(p["pivot"]==pivot for p in r.parts if p["group"]==unit)
        brows = [alpha("brow"+side+"_"+b)>127 for b in options["brow"]]
        forelock = np.maximum.reduce([alpha("forelock"+s) for s in "RLC"]+[alpha("cheekHair"+side)])
        for b in brows:
            assert np.count_nonzero(b & (forelock<128)) > b.sum()/2, (unit,"forelock")
        straight = np.maximum.reduce([alpha("straight"+s) for s in "RLC"]+[alpha("cheekHair"+side)])
        assert np.count_nonzero((alpha("brow"+side+"_frown")>127) & (straight<128)) > 0, (unit,"straight")
        lashes = np.zeros_like(skin)
        for lid in options[unit]:
            key = unit+"_"+lid
            if key in parts:
                line = alpha(key)>127
                y,x = np.where(line)
                assert abs(x.mean()+390-cx)<9 and abs(y.mean()+210-cy)<6, key
                eye_cy[side][lid] = float(y.mean()+210)
                if lid in ("happy","wink"):
                    assert float(np.polyfit(x,y,1)[0]) < 0, key
            else:
                line = alpha(key+"_lash")>127
                white = alpha(key+"_white")
                whites |= white>127
                for suffix in ("iris","blue","shine"):
                    ink = alpha(key+"_"+suffix)
                    assert np.all(ink<=white), (key,suffix)
                    if suffix!="shine":
                        y,x = np.where(ink>127)
                        assert abs(x.mean()+390-cx)<2 and abs(y.mean()+210-cy)<8, key
                        if suffix=="iris":
                            eye_cy[side][lid] = float(y.mean()+210)
            lashes |= line
        # Natural winged lash tips reach a few pixels past the temple contour (as in face_clean/mio-neutral).
        lash_zone = cv2.dilate(skin.astype("uint8"), np.ones((3, 13), np.uint8)) > 0
        assert not np.any(lashes & ~lash_zone), unit
        for b in brows:
            dist = cv2.distanceTransform((~b).astype("uint8"),cv2.DIST_L2,cv2.DIST_MASK_PRECISE)
            min_gap = min(min_gap,float(dist[lashes].min()))
    for er, yr in eye_cy["R"].items():
        for el, yl in eye_cy["L"].items():
            assert 3.0 <= yr - yl <= 9.5, (er, el, round(yr - yl, 2))
    assert min_gap>=4, min_gap
    assert not np.any(whites & ~skin)
    for p in r.parts:
        if p["group"] in ("fringe","hairpins","earrings"):
            assert not np.any(whites & (alpha(p["id"])>127)), p["id"]
    frames = np.maximum.reduce([alpha(p["id"]) for p in r.parts if p["group"]=="glasses"])
    for dx,dy in product(range(-2,3),range(-5,2)):
        assert not np.any(whites & (np.roll(frames,(dy,dx),(0,1))>155)), (dx,dy)
    return dict(mouth_shapes=len(options["mouth"]),eye_pairs=len(options["eyeR"])*len(options["eyeL"]),
                min_brow_lash_gap_px=round(min_gap,2),eyewear_offsets=35)


def check_balance(r,spec):
    """Measure the shoulder sockets without hiding seams behind hair or palms."""
    # The arc of the raised hand reaches x=550, but its upper arm stays
    # behind the shoulder. Catch any reintroduction of stray fingertips.
    raised=next(p for p in r.parts if p["id"]=="restUpper_R_rest")
    assert raised["x"]+raised["w"]-DX < 450
    points={}
    for name,target in [("face",(561,452)),("nose",(554,365)),("mouth_smile",(558,405)),
                        ("eyeR_open_iris",(494,327)),("eyeL_open_iris",(612,320))]:
        p=next(p for p in r.parts if p["id"]==name)
        v,u=np.where(np.asarray(r.images[name].getchannel("A"))>127)
        # The midpoint of the bottom three rows is stable to edge antialiasing.
        x,y=(u[v>=v.max()-2].mean(),v.max()) if name=="face" else (u.mean(),v.mean())
        pos=[round(float(x+p["x"]-DX),2),round(float(y+p["y"]-DY),2)]
        points["chin" if name=="face" else name]=pos
        assert max(abs(t-a) for t,a in zip(target,pos))<=3,(name,pos)
    result=dict(landmarks=points,socket_cases=0,sleeve_cases=0,open_sockets=[],sleeve_leaks=[])
    yy,xx=np.indices((156,156))
    for s,sign in [("R",-1),("L",1)]:
        cx=552+sign*189
        left,top=DX+cx-78,DY+580-78
        cap=(yy-78)**2+(xx-78)**2<68**2
        core=(yy-78)**2+(xx-78+sign*16)**2<22**2
        parts=[p for p in r.parts if p["group"] in ("skin","waistSkin","top") or p["bone"]=="upper"+s]
        def shoulder(state):
            patch=Image.new("RGBA",(156,156))
            for p in parts:
                if active(p,state):
                    patch.alpha_composite(r.images[p["id"]],(p["x"]-left,p["y"]-top))
            # Measure visible light, ignoring RGB stored in nearly transparent edges.
            return np.asarray(patch.convert("RGBa"))
        for pose in spec["options"]["arm"+s]:
            baseline=DEFAULT|dict(armR=pose,armL=pose)
            for garment in spec["options"]["top"]:
                for sleeve in spec["options"]["sleeve"]:
                    trial=baseline|dict(top=garment,sleeve=sleeve)
                    normal=shoulder(trial)
                    holes=int(np.count_nonzero((normal[:,:,3]<220)&core))
                    if holes:
                        result["open_sockets"].append([s,pose,garment,sleeve,holes])
                    result["socket_cases"]+=1
            # These two opaque sleeve heads must fully cover the shoulder for
            # every size. The raised hand itself is deliberately not in the crop.
            for garment in ("school","street"):
                for fit in spec["options"]["fit"]:
                    state=baseline|outfit(garment)|dict(fit=fit)
                    delta=np.abs(shoulder(state).astype("int16")-shoulder(state|{"skin":"deep"}))
                    leaks=int(np.count_nonzero((np.max(delta[:,:,:3],axis=2)>25)&cap))
                    if leaks:
                        result["sleeve_leaks"].append([s,pose,garment,fit,leaks])
                    result["sleeve_cases"]+=1
    return result


def sheets(r):
    examples=[
        ("School / sleeveless",dict(armR="heart",armL="heart",sleeve="bare",top="school",hair="bob",choker="none")),
        ("Crimson / heart",dict(armR="heart",armL="heart",sleeve="crimson",top="crimson",skin="deep",hair="bob")),
        ("Off shoulder / neutral",dict(armR="rest",armL="rest",sleeve="bare",top="off",skin="tan",hair="bob")),
        ("Indigo / hips",dict(armR="hip",armL="hip",sleeve="indigo",top="indigo",hair="bob"))
    ]
    board(r,"handdetail",examples,(218,476,854,1024),2,background="#243247")
    board(r,"shoulder-grid",[(k+" "+p,outfit(k)|dict(hair="bob",skin="tan",armR=p,armL=p))
          for k in ("miko","school","off","aqua","street","summer","gothic","crimson")
          for p in ("down","wave","point","hip","heart")],(230,450,887,850),5,.4)
    board(r,"bands",[(fit+" / "+p,outfit("off")|dict(hair="bob",fit=fit,armR=p,armL=p))
          for fit in ("slim","normal","full") for p in ("rest","wave","hip","heart")],
          (208,475,896,752),4,.69)
    board(r,"combinations",[(name,change) for name,change in [
        ("White & indigo",dict(top="miko",bottom="indigo",sleeve="indigo",armL="hip")),
        ("Street & school",dict(top="street",bottom="school",sleeve="street",leg="cross",armR="wave",choker="none")),
        ("Summer & aqua",dict(top="summer",sleeve="summer",bottom="aqua",armR="point",armL="hip",hair="twin")),
        ("Indigo & gothic",dict(top="indigo",bottom="gothic",sleeve="gothic",armR="down",hair="bob")),
        ("Gothic & crimson",dict(top="gothic",bottom="crimson",sleeve="crimson",armL="peace",earrings="sakura",choker="none")),
        ("Off & street",dict(top="off",bottom="street",sleeve="bare",leg="up",armL="wave",earrings="gem"))
    ]],(-168,-50,1260,2460),3,.275)


if __name__=="__main__":
    model,spec=load()
    report=validate(model,spec)
    print(report,flush=True)
    sheets(model)
    report.update(topology(model,spec))
    print("Connectivity",report["arm_cases"],report["leg_cases"],len(report["gaps"]),report["gaps"][:6],flush=True)
    report.update(check_balance(model,spec))
    report.update(check_face(model,spec))
    report.update(check_bands(model,spec))
    report.update(check_cuffs(model,spec))
    report.update(check_tailoring(model,spec))
    report.update(check_web(model,spec))
    (QA/"qa.json").write_text(json.dumps(report,ensure_ascii=False,indent=2)+"\n")
    assert not report["gaps"]
    assert not report["open_sockets"],report["open_sockets"][:8]
    assert not report["sleeve_leaks"],report["sleeve_leaks"][:8]
    print(report)
