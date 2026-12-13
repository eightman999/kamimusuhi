"""Pack exact-size RGBA sprites into on-demand WebP pages and build a thumbnail strip."""
import argparse
import base64
from functools import lru_cache
import json
import math
from pathlib import Path
from tempfile import TemporaryDirectory

from PIL import Image, ImageChops, ImageOps

from artwork import DX, DY, F, OUT, WORK, active, rgba

SIZE=2048
PAD=3


def subtract(rect,placed):
    x,y,u,v=rect
    a,b,c,d=placed
    if x>=c or y>=d or u<=a or v<=b:
        return [rect]
    out=[]
    if x<a:
        out.append((x,y,a,v))
    if y<b:
        out.append((x,y,u,b))
    if u>c:
        out.append((c,y,u,v))
    if v>d:
        out.append((x,d,u,v))
    return out


class Page:
    def __init__(self,category):
        self.category=category
        self.slots=[(0,0,SIZE,SIZE)]
        self.parts=[]

    def place(self,p):
        w,h=p["w"]+PAD*2,p["h"]+PAD*2
        if w>SIZE or h>SIZE:
            if self.parts:
                return False
            self.slots=[]
            self.parts.append((p,0,0))
            return True
        fits=[(min(u-x-w,v-y-h),y+h,x,y) for x,y,u,v in self.slots if u-x>=w and v-y>=h]
        if not fits:
            return False
        _,_,x,y=min(fits)
        self.parts.append((p,x+PAD,y+PAD))
        free=set(r for slot in self.slots for r in subtract(slot,(x,y,x+w,y+h)))
        self.slots=sorted((a,b,c,d) for a,b,c,d in free if not any(
            x<=a and y<=b and u>=c and v>=d and (a,b,c,d)!=(x,y,u,v) for x,y,u,v in free))
        return True

    def emit(self,index,destination):
        width=max(p["w"]+x+(PAD if x else 0) for p,x,y in self.parts)
        height=max(p["h"]+y+(PAD if y else 0) for p,x,y in self.parts)
        atlas=Image.new("RGBA",(width,height))
        for p,x,y in self.parts:
            im=read(p["id"])
            assert im.size==(p["w"],p["h"])
            atlas.paste(im,(x,y))
            p["tile"]=[index,x,y]
        name=f"atlas-{index:02d}.webp"
        atlas.save(destination/name,lossless=True,method=4,exact=True)
        decoded=rgba(destination/name) if self.category!="backdrop" else Image.open(destination/name).convert("RGBA")
        error=ImageChops.difference(atlas,decoded)
        if error.getbbox(alpha_only=False):
            raise ValueError(f"Lossless page mismatch {name}")
        print(name,self.category,len(self.parts),width,height,(destination/name).stat().st_size,flush=True)
        return dict(file=name,width=width,height=height)


@lru_cache(maxsize=128)
def read(name):
    return rgba(WORK/"parts"/(name+".png"))


def group(p):
    if p["id"]=="stage_lake":
        return "backdrop"
    if p["visible"] or p["group"] in ("eyeR","eyeL","brows","mouth","face"):
        return "default"
    if p["bone"]=="stage":
        return "stage"
    if p["group"]=="rear":
        return "hair"
    if p["group"].startswith("Legs_"):
        return "legs"
    if p.get("arm"):
        return "arm"+p["arm"]
    if p["group"] in ("top","skirt","obi","skin","waistSkin"):
        return "clothes"
    return "accessories"


def layout(parts):
    groups={}
    for part in parts:
        groups.setdefault(group(part),[]).append(part)
    pages=[]
    for category in ("default","backdrop","stage","hair","accessories","legs","clothes","armR","armL"):
        active_pages=[]
        # Repeated arm materials/skin palettes usually land on the same pages.
        for part in sorted(groups[category],key=lambda p:-max(p["w"],p["h"])):
            if not any(page.place(part) for page in active_pages):
                page=Page(category)
                assert page.place(part)
                active_pages.append(page)
        pages.extend(active_pages)
    return pages


def thumbs(data,dest):
    entries=[]
    for k,v in data["expressions"].items():
        entries.append(("expr_"+k,v["set"],(344,116,758,496)))
    for k,v in data["outfits"].items():
        entries.append(("outfit_"+k,v["set"]|dict(armR="down",armL="down",hair="bob"),
                        (-25,399,1113,1405)))
    for k in data["options"]["hair"]:
        entries.append(("hair_"+k,dict(hair=k,pin="none",fringe="straight" if k=="hime" else "sweep"),
                        (11,-67,1088,960)))
    for k in data["options"]["armR"]:
        x0,y0,x1,y1={
            "heart":(111,397,991,1043),"wave":(-202,309,425,1015),
            "peace":(-194,308,418,975),"point":(-244,419,477,1113),
            "hip":(-7,490,507,1093),"rest":(179,433,585,902),"down":(-45,682,369,1169)
        }[k]
        entries.append(("arm_"+k,dict(armR=k,armL=k if k=="heart" else "down",hair="bob"),(x0,y0,x1,y1)))
    for k in data["options"]["leg"]:
        entries.append(("leg_"+k,dict(leg=k,armR="wave",armL="wave"),(-60,1190,1146,2420)))
    for k in data["options"]["prop"]:
        if k!="none":
            entries.append(("prop_"+k,dict(prop=k),(846,125,1083,354)))
    for k in data["options"]["skin"]:
        entries.append(("skin_"+k,dict(skin=k),(330,129,770,551)))
    for k,v in data["looks"].items():
        entries.append(("look_"+k,v["set"],(-29,-34,1117,1077)))
    ncolumns=8
    side=192
    nrows=math.ceil(len(entries)/ncolumns)
    atlas=Image.new("RGBA",(ncolumns*side,nrows*side))
    indexes={}
    for idx,(name,params,rect) in enumerate(entries):
        x0,y0,x1,y1=rect
        state=data["defaults"]|params
        tile=Image.new("RGBA",(x1-x0,y1-y0))
        for p in data["parts"]:
            if not active(p,state):
                continue
            if name.startswith("prop_") and not p["id"].startswith("stage_prop_"):
                continue
            x,y=p["x"]-x0-DX,p["y"]-y0-DY
            if x<tile.width and y<tile.height and x+p["w"]>0 and y+p["h"]>0:
                tile.alpha_composite(read(p["id"]),(x,y))
        tile=ImageOps.fit(tile,(side,side),F)
        pos=(idx%ncolumns,idx//ncolumns)
        indexes[name]=pos
        atlas.paste(tile,(pos[0]*side,pos[1]*side))
    atlas.save(dest/"thumbs.webp",quality=94,method=5)
    return dict(cols=ncolumns,rows=nrows,index=indexes)


def pack():
    data=json.loads((WORK/"rig.json").read_text())
    pages=layout(data["parts"])
    OUT.mkdir(exist_ok=True,parents=True)
    with TemporaryDirectory(dir=WORK) as folder:
        temp=Path(folder)
        data["atlases"]=[p.emit(i,temp) for i,p in enumerate(pages)]
        data["thumbs"]=thumbs(data,temp)
        for p in data["parts"]:
            p.pop("source")
        (temp/"rig.js").write_text("window.MIO_DATA="+json.dumps(data,separators=(",",":"),ensure_ascii=False)+";\n")
        for file in temp.iterdir():
            file.replace(OUT/file.name)


def standalone():
    # data: URLs keep downloads and canvas export usable directly from file://.
    page=(OUT/"studio.html").read_text()
    rows=json.loads((WORK/"source/catalog.json").read_text())
    trials={row["id"]:row["preview"] for row in rows}
    files={}
    for p in sorted(OUT.glob("*.webp")):
        files[p.name]="data:image/webp;base64,"+base64.b64encode(p.read_bytes()).decode()
    page=page.replace('<link rel="stylesheet" href="studio.css">',
                      "<style>"+(OUT/"studio.css").read_text()+"</style>")
    for script in ("rig.js","actor.js","psd.js","studio.js"):
        marker=f'<script src="{script}"></script>'
        assert marker in page
        chunk=(OUT/script).read_text()
        prefix=""
        if script=="rig.js":
            prefix="<!--MIO_ASSETS-->"
            chunk+="window.MIO_TRIALS="+json.dumps(trials,separators=(",",":"))+";\n"
            chunk+=Path(__file__).with_name("materials.js").read_text()
        page=page.replace(marker,prefix+"<script>"+chunk+"</script>")
    assert page.count("<!--MIO_ASSETS-->")==1
    shell=base64.b64encode(page.encode()).decode()
    bundle=json.dumps(dict(shell=shell,files=files),separators=(",",":"))
    page=page.replace("<!--MIO_ASSETS-->","<script>window.MIO_BUNDLE="+bundle+";</script>")
    (WORK/"output/Mio.html").write_text(page)
    print("Standalone player",len(page))


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--html",action="store_true")
    if parser.parse_args().html:
        standalone()
    else:
        pack()
