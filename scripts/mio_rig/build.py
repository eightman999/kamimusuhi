"""Build the registered sprite stack, preview sheets and portable rig manifest."""
import argparse
import time

from PIL import Image

import arms
import body
import face
import hair
import legs
import ornaments
import stage
import sleeves
import tailoring
from artwork import Rig, joints, STAGE, SKIN, DX, DY, F, QA, original
from preview import board, faces
from options import outfit


def build():
    r=Rig()
    joints(r)
    for fn in (stage.background,hair.rear,legs.legs,body.skirt,body.clothing,
               ornaments.choker,hair.ears,face.face,hair.front,ornaments.accessories,
               arms.arms,sleeves.fit,tailoring.apply,stage.foreground):
        start=time.monotonic()
        fn(r)
        print(f"{fn.__name__:<15} {len(r.parts)} parts {time.monotonic()-start:.1f} s",flush=True)
    # The exposed waist is behind any chosen waistband. A tucked top would otherwise
    # leave the side of the high-waisted skirt behind the skin.
    under=[p for p in r.parts if p["id"].startswith("shoulder_aqua")]
    r.units["waistSkin"]="アクア・首と腰"
    for p in under:
        p["group"]="waistSkin"
        r.parts.remove(p)
    loc=next(i for i,p in enumerate(r.parts) if p["group"]=="skirt")
    r.parts[loc:loc]=under
    holds=[p for p in r.parts if p['id'].startswith('restHidden')]
    for p in holds:
        r.parts.remove(p)
        p["group"]="upperBase"
    r.units["upperBase"]="上腕・振袖の奥"
    r.parts[loc:loc]=holds
    return r


def review(r):
    faces(r)
    wardrobe=[(k,outfit(k)|dict(armR=a,armL=b,skin=s,hair=h,leg=l,tights=t,glasses=g,**opts))
              for k,a,b,s,h,l,t,g,opts in [
        ("miko","rest","rest","normal","long","stand","none","silver",{}),
        ("indigo","peace","hip","winter","twin","up","white","none",{"eyeL":"wink","mouth":"laugh","pin":"gold"}),
        ("crimson","heart","heart","tan","hime","cross","black","gold",{"fringe":"straight","pin":"red"}),
        ("summer","wave","down","normal","bob","walk","white","none",{"clip":"moon","pin":"none","earrings":"sakura"}),
        ("school","hip","peace","normal","pony","stand","black","silver",{"blush":"yes","clip":"cross"}),
        ("street","point","hip","deep","twin","up","black","visor",{"cuff":"yes","pin":"none"}),
        ("gothic","down","down","winter","hime","sit","black","none",{"fringe":"straight","pin":"none","clip":"bow","earrings":"ribbon"}),
        ("off","rest","wave","tan","long","cross","none","gold",{"eyeR":"happy","eyeL":"happy","mouth":"laugh"}),
        ("aqua","heart","heart","normal","bob","walk","none","none",{"pin":"none","earrings":"gem"})]]
    board(r,"looks",wardrobe,(-218,-48,1326,2465),3,.298)
    board(r,"portrait", [("Mio",{}),("Mio / Twilight",STAGE)],(0,-18,1086,1450),2,.66)
    board(r,"styles",[(h,dict(hair=h,fringe="straight" if h=="hime" else "sweep"))
                      for h in hair.STYLES]+[("No ears",dict(ears="no",glasses="none",pin="none"))],
          (8,-23,1087,1076),3,.393)
    board(r,"tones",[(s,dict(skin=s)) for s in SKIN],(228,24,877,1034),4,.505)
    board(r,"poses",[(p,dict(armR=p,armL=p)) for p in arms.POSITIONS]+[("Mixed",dict(armR="peace",armL="down"))],
          (-199,-23,1304,1456),4,.245)
    board(r,"legs_poses",[(l,dict(leg=l)) for l in ("stand","cross","walk","up","sit")],
          (10,834,1061,2447),5,.26)
    for key,style in [("light","bare"),("formal","black")]:
        board(r,"hands_"+key,[(q,dict(sleeve=style,armR=q,armL=q,skin="tan")) for q in arms.POSITIONS],
              (-172,307,1260,1377),2,.45)
    # Detailed montage of the actual wrist/hand sprites, cut at native resolution.
    hands=Image.new("RGB",(6*205,4*274),"#35425d")
    i=0
    for pose in ("wave","peace","point","down","hip","heart"):
        for side in "RL":
            for layer in ("hand","bareHand"):
                im=r.images[f"{layer}_{side}_{pose}"].copy()
                im.thumbnail((199,266),F)
                x=i//4*205+(205-im.width)//2
                y=i%4*274+(274-im.height)//2
                hands.paste(im,(x,y),im)
                i+=1
    hands.save(QA/"hands.png")
    # Exact same-coordinate comparison against the original movie character.
    orig=original()
    composed=r.compose().crop((DX,DY,DX+1086,DY+1448))
    tile=Image.new("RGB",(3*543,724),"#344861")
    for i,img in enumerate((orig,composed,Image.blend(orig.convert("RGBa"),composed.convert("RGBa"),.5).convert("RGBA"))):
        im=img.resize((543,724),F)
        tile.paste(im,(i*543,0),im)
    tile.save(QA/"registration.png")
    tile=Image.new("RGB",(912,574),"#384c70")
    for i,bounds in enumerate([(320,490,548,633),(460,857,688,1000)]):
        for j,img in enumerate((orig,composed)):
            small=img.crop(bounds).resize((456,286),F)
            tile.paste(small,(456*j,286*i),small)
    tile.save(QA/"fingers.png")


if __name__=="__main__":
    args=argparse.ArgumentParser(description=__doc__)
    args.add_argument("--review",action="store_true")
    args.add_argument("--no-save",action="store_true")
    args=args.parse_args()
    model=build()
    if args.review:
        review(model)
    if not args.no_save:
        model.save()
