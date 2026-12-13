"""Accessories registered against the portrait. All paths are in portrait pixels."""
import cv2
import numpy as np
from PIL import Image, ImageOps
from scipy.interpolate import CubicSpline

from artwork import F, clean, clip, cut, mask, old, original, polygon, source, trimmed


def stroke(paths, scale=5):
    lo=np.floor(np.vstack([p for _,p in paths]).min(axis=0)).astype(int)-10
    hi=np.ceil(np.vstack([p for _,p in paths]).max(axis=0)).astype(int)+10
    crop=original().crop((*lo,*hi))
    cover=np.zeros((crop.height*scale,crop.width*scale),np.uint8)
    for width,points in paths:
        p=np.array(points)-lo
        s=np.r_[0, np.linalg.norm(np.diff(p,axis=0),axis=1).cumsum()]
        fine=CubicSpline(s,p)(np.arange(0,s[-1],.3))
        cv2.polylines(cover,[np.rint(fine*scale).astype('int32')],False,255,round(width*scale),cv2.LINE_AA)
    matte=cv2.resize(cover,crop.size,interpolation=cv2.INTER_AREA)
    return mask(crop,matte),lo


def glasses(r):
    r.unit("glasses","眼鏡","mio-neutral")
    for tag,title,paths in [
        ("R","右",[(3.1,[(450,338),(459,348),(478,357),(500,357),(517,354),(531,347),(536,338),(534,327)]),
                 (2,[(452,334),(446,340),(452,344)]),(2,[(529,340),(530,337),(534,336)])]),
        ("L","左",[(3,[(570,324),(569,332),(575,342),(589,349),(612,351),(634,346),(648,337),(654,321)]),
                 (2.5,[(653,320),(657,325),(658,329),(652,332)]),(2,[(571,333),(574,335),(574,337)])]),
        ("Bridge","ブリッジ",[(3.7,[(536,335),(543,330),(552,328),(561,329),(569,334)])])
    ]:
        img,xy=stroke(paths)
        r.add("rim"+tag,"銀縁・"+title,img,xy,"head",{"glasses":"silver"})
    # Size the lenses independently of the bridge while preserving circular proportions,
    # so the inner rims stay clear of the sclera even when the glasses are pushed up.
    raw=trimmed(old(100))
    gold=Image.new("RGBA",(236,94))
    for x0,x1,left,right in [(0,72,0,106),(72,102,106,130),(102,174,130,236)]:
        box=(raw.width*x0/174,0,raw.width*x1/174,raw.height)
        gold.paste(raw.resize((right-left,gold.height),F,box=box),(left,0))
    r.add("eyewear_gold","丸眼鏡・金",gold,(435,278),"head",{"glasses":"gold"},ref="legacy_100")
    visor=trimmed(old(101)).resize((238,90),F)
    r.add("eyewear_visor","バイザー",visor,(434,276),"head",{"glasses":"visor"},ref="legacy_101")
    chain=clip(old(99),[(8,20),(29,23),(26,68),(40,109),(19,108),(6,49)])
    r.add("chain","チェーン",trimmed(chain).resize((29,118),F),(646,323),"head",
          {"chain":"yes","glasses":["silver","gold","visor"]},(654,328),"charm",ref="legacy_99")


def choker(r):
    r.unit("neck","チョーカー","mio-neutral")
    points=[(513,499),(517,484),(522,481),(524,482),(524,488),(544,492),(561,493),
            (574,493),(593,490),(608,485),(608,481),(612,480),(616,484),(620,499),
            (610,505),(586,511),(569,514),(547,514),(528,511),(513,506)]
    base,xy=cut(points,.6)
    for key,title,color in [("black","墨",None),("red","紅",[135,21,39]),("white","白",[216,222,233])]:
        im=np.array(base)
        if color:
            intensity = im[:,:,:3].mean(axis=2)
            tint = np.clip((intensity-9)/25,0,1)
            im[:,:,:3]=np.clip(im[:,:,:3]+tint[:,:,None]*(np.array(color)-[39,35,41]),0,255)
        r.add("neck_"+key,"革帯・"+title,Image.fromarray(im),xy,"body",{"choker":key},
              ref="mio-neutral" if not color else "11_Choker_"+key.title())
    for key,title,bounds in [
        ("clasp","留め石",[(551,505),(555,496),(564,493),(573,496),(575,505),(568,516),(556,514)]),
        ("drop","雫",[(562,513),(567,514),(566,519),(573,530),(573,542),(568,549),(563,551),
                       (557,548),(554,541),(556,529),(562,519)])]:
        part,at=cut(bounds,.3,True)
        r.add("neck_"+key,title,part,at,"body",{"choker":["black","red","white"]},
              (564,515),"charm" if key=="drop" else None)


def hairpins(r):
    r.unit("hairpins","髪飾り","mio-neutral")
    for i,points in enumerate([[(618,221),(659,203),(663,210),(622,227)],
                               [(623,236),(666,219),(670,226),(627,243)]]):
        img,xy=cut(points,.3)
        r.add("barrette"+str(i+1),"ヘアピン・"+("上" if i==0 else "下"),img,xy,"head",{"clip":"double"})
    for i,tag,title,size,at in [(94,"moon","月",(54,56),(616,190)),(97,"bow","リボン",(72,98),(611,178))]:
        r.add("clip_"+tag,title,trimmed(old(i)).resize(size,F),at,"head",{"clip":tag},ref="legacy_"+str(i))
    # Clean rounded metal pin crossed over its companion.
    for i,theta in enumerate((39,-39)):
        img=trimmed(cut([(618,221),(659,203),(663,210),(622,227)],.26)[0])
        img=img.rotate(theta-21,Image.Resampling.BICUBIC,expand=True)
        r.add("cross"+str(i),"クロス・"+str(i+1),img,(645-img.width//2,222-img.height//2),
              "head",{"clip":"cross"})
    # The two cord loops are hollow and the two hanging tassels have different pivots.
    main=[(679,248),(685,244),(710,252),(757,269),(761,274),(741,292),(716,318),
          (709,315),(699,290)]
    loops=[(7,[(715,314),(720,337),(730,359),(741,364),(744,355),(733,329),(722,309)]),
           (6,[(722,306),(749,313),(769,325),(773,344),(766,356),(753,362),(742,358)])]
    bow,at=stroke(loops)
    r.add("pinLoops","飾り紐・輪",bow,at,"head",{"pin":"silver"})
    for n,points,tassel in [
        ("A",[(711,312),(719,354),(738,399),(762,436)],
         [(757,437),(764,436),(771,445),(771,452),(784,473),(793,509),(778,516),(763,517),
          (765,487),(762,461),(761,454),(756,446)]),
        ("B",[(735,356),(752,380),(770,399),(782,413)],
         [(777,414),(782,409),(791,415),(795,425),(808,436),(824,459),(826,473),
          (817,480),(800,486),(795,458),(787,435),(777,426)])]:
        cord,at=stroke([(4,points)])
        tuft,b=cut(tassel,.25,True)
        lower=Image.new("RGBA",(130,240))
        for tile,xy in [(cord,at),(tuft,b)]:
            lower.alpha_composite(tile,(xy[0]-700,xy[1]-296))
        r.add("pendant"+n,"房・"+n,lower,(700,296),"head",{"pin":"silver"},
              points[0],"tassel",side=1 if n=="A" else -1)
    r.add("pinCrystal","菱石・銀",*cut(main,.5),"head",{"pin":"silver"})
    for item,title in [("Gold","金"),("Red","紅")]:
        raw=clean(source(11,"Hairpin_"+item),100,161,52)
        raw=trimmed(raw).resize((139,260),F)
        div=polygon(raw.size,[(0,0),(139,0),(139,50),(53,85),(0,89)],.45)
        for i,m in enumerate([div,ImageOps.invert(div)]):
            r.add(f"pin{item}{i}",("飾り石・" if i==0 else "房・")+title,mask(raw,m),(672,234),
                  "head",{"pin":item.lower()},(715,313),"tassel" if i else None,
                  ref="11_Hairpin_"+item)


def earrings(r):
    r.unit("earrings","ピアス・耳飾り","11")
    for s,tag,sign in [("R","右",-1),("L","左",1)]:
        for key,name,title,size in [
            ("gem","Cyan_Gem_Drop_Earrings","雫",(35,94)),
            ("ribbon","Black_Ribbon_Earrings","リボン",(60,76)),
            ("sakura","Sakura_Earrings","桜",(49,103))]:
            raw=source(11,name)
            raw=raw.crop((0 if sign<0 else raw.width//2,0,raw.width//2 if sign<0 else raw.width,raw.height))
            im=trimmed(clean(raw,24,146,24,keep=3)).resize(size,F)
            anchor=(549+sign*135,336)
            r.add("earring"+s+key,tag+"・"+title,im,(anchor[0]-size[0]//2,anchor[1]),"head",
                  {"earrings":key},anchor,"charm",ref="11_"+name,side=sign)
        raw=clean(source(11,"Silver_Triple_Piercings"),25,159,17)
        for i,(x,w) in enumerate([(0,56),(57,59),(119,64)]):
            im=trimmed(raw.crop((x,0,x+w,53))).resize((19,18),F)
            at=(540+sign*(157-4*i)-10,89+21*i)
            r.add(f"cuff{s}{i}",tag+"・銀のピアス"+str(i+1),im,at,"ear"+s,
                  {"cuff":"yes","ears":"yes"},ref="11_Silver_Triple_Piercings")
        num=102 if s=="R" else 103
        at=(338 if sign<0 else 671,300)
        r.add("ofuda"+s,"光札・"+tag,trimmed(old(num)).resize((77,145),F),at,"head",
              {"ofuda":"yes"},(at[0]+40,at[1]),"charm",ref="legacy_"+str(num),side=sign)


def accessories(r):
    glasses(r)
    earrings(r)
    hairpins(r)
