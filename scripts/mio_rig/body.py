"""Registered torso, garment, belt and skirt art. Masks measured on contact prints."""

import cv2
import numpy as np
from PIL import Image, ImageChops, ImageFilter, ImageOps

from artwork import F, GARMENT, clip, mask, original, overlap, polygon, repaint, sheet, trimmed

BASES=("miko","indigo","crimson")
BODY_SIZE = (780,1000)
BODY_POS = (165,388)
# source origin within a half-resolution contact sheet. Sampling uses the full sprites.
SETS = {
    "summer": ("wardrobe", 138, (10,0,260,300), [34,65,166,202,265], [414,538,807,924,1050], [3.8,2.94,3.0,3.0,2.94]),
    "school": ("wardrobe", 382, (267,0,515,300), [34,66,179,215,256], [414,538,818,920,1024], [3.35,3.04,2.94,2.93,2.87]),
    "street": ("wardrobe", 634, (526,0,765,300), [34,65,182,230,260,290], [414,538,819,940,1004,1074], [3.5,3.16,2.7,2.64,2.76,2.8]),
    "gothic": ("other_tops", 140, (0,0,262,263), [14,58,187,220,252], [414,543,817,891,970], [3.0,2.59,2.47,2.58,2.57]),
    "off": ("other_tops", 383, (265,0,515,263), [14,60,186,221,251], [414,537,817,907,977], [3.0,2.5,2.28,2.44,2.45]),
    "aqua": ("other_tops", 626, (517,0,768,265), [14,58,180,211,249], [414,535,800,885,997], [3.0,2.53,2.44,2.55,2.65])
}
SKIRTS = {
    "summer": ("wardrobe",(0,302,255,508),604,464,903),
    "school": ("wardrobe",(258,302,511,509),652,470,911),
    "street": ("wardrobe",(515,302,766,506),555,454,902),
    "gothic": ("other_tops",(0,277,300,510),683,519,891),
    "aqua": ("other_tops",(479,277,768,508),608,469,903),
}
# The skin channel is a contour, independent of the white fabric, highlights and gems.
SKIN_PATH = {
    "miko":[[(186,0),(295,0),(266,36),(271,54),(267,73),(259,93),(234,126),
             (212,94),(203,74),(200,54),(204,32)],
            [(99,45),(157,53),(153,80),(145,107),(134,129),(129,146),(91,148)],
            [(315,52),(362,47),(384,131),(339,148),(329,117),(320,92)]],
    "summer":[[(119,21),(152,19),(150,47),(144,50),(134,50),(125,48)],
              [(44,60),(76,64),(56,88),(36,91)],[(200,61),(231,67),(223,90),(207,75)]],
    "school":[[(361,20),(402,21),(398,56),(401,65),(398,79),(382,76),(367,79),(362,63)],
              [(289,61),(317,62),(322,74),(324,95),(318,119),(290,122)],
              [(448,65),(478,68),(473,116),(448,123),(442,98),(444,82)]],
    "street":[[(614,24),(654,22),(658,51),(647,65),(634,85),(621,65),(610,53)],
              [(552,59),(571,65),(575,82),(572,100),(569,119),(540,115)],
              [(693,61),(723,65),(713,124),(699,120),(694,103),(691,83)]],
    "gothic":[[(111,3),(168,3),(167,37),(154,42),(142,37),(130,40),(113,36)],
              [(42,59),(69,55),(65,68),(69,81),(64,92),(66,106),(64,117),(32,112)],
              [(211,54),(239,55),(249,108),(217,119),(213,106),(217,93),(212,81),(217,73)]],
    "off":[[(269,0),(490,3),(480,85),(447,95),(431,97),(398,94),(382,91),(345,97),
             (326,99),(286,85)],[(327,102),(371,98),(364,108),(372,114),(371,118)],
             [(394,99),(434,102),(397,119),(402,109)],[(373,119),(382,101),(388,118),(383,123)],
             [(273,111),(305,122),(301,135),(268,128)],[(461,124),(486,114),(475,137),(466,137)]],
    "aqua":[[(524,31),(604,33),(571,96),(563,102),(564,111),(551,124),(519,118)],
             [(601,2),(651,2),(646,37),(681,99),(647,113),(626,123),(605,111),(578,99),(607,39)],
             [(649,34),(722,30),(731,115),(700,123),(689,99)],
             [(559,185),(607,188),(569,200)],[(647,188),(698,184),(684,200)],
             [(547,216),(590,204),(627,190),(675,207),(705,216),(700,257),(554,259)]]
}


def sample(im, cx, sy, dy, sx, offset, size=BODY_SIZE, pos=BODY_POS, factor=2):
    # The seam line and neck are registered independently, so mixing tops and skirts
    # can preserve the neck width and the correct shoulder, obi and hip locations.
    py = np.arange(size[1])[:,None]+pos[1]
    px = np.arange(size[0])[None,:]+pos[0]
    center=np.interp(py,[433,556,822,951,1380],[561,556,544,542,542])
    x=(cx+(px-center)/np.interp(py,dy,sx)-offset[0])*factor
    y=(np.interp(py,dy,sy,left=-900,right=1900)-offset[1])*factor+np.zeros_like(px)
    data=cv2.remap(np.asarray(im.convert("RGBa") if im.mode=="RGBA" else im),x.astype('float32'),
                   y.astype('float32'),cv2.INTER_CUBIC)
    if im.mode=="L":
        return Image.fromarray(data)
    return Image.frombytes("RGBa",size,data.tobytes()).convert("RGBA")


def separation(key,im,off,factor):
    region=Image.new("L",im.size)
    for points in SKIN_PATH[key]:
        part=polygon(im.size, (np.array(points)-off)*factor,.85,scale=1)
        region=ImageChops.lighter(region,part)
    return region


def match(key):
    if key=="miko":
        im=sheet("body_clean")
        box=(0,0)
        factor=1367/560
        cx=234
        sy=[8,41,59,130,220,297,350,556]
        dy=[414,492,537,650,816,947,1038,1377]
        sx=[1.87,1.88,1.84,1.74,1.68,1.7,1.72,1.68]
    else:
        name,cx,box,sy,dy,sx=SETS[key]
        im=sheet(name,tuple(v*2 for v in box))
        box=box[:2]
        factor=2
        sy=[sy[0]-6,*sy,sy[-1]+6]
        dy=[dy[0]-17,*dy,dy[-1]+16]
        sx=[sx[0],*sx,sx[-1]]
    args=(cx,sy,dy,sx,box)
    region=separation(key,im,box,factor)
    return sample(im,*args,factor=factor),sample(region,*args,factor=factor)


def dyed(im,key,fabric):
    """Tone curves for the indigo and crimson robes from groups 12 and 13."""
    if key=="miko" or key=="black":
        return im
    arr=np.array(im)
    rgb=arr[:,:,:3].astype(float)
    v=cv2.cvtColor(arr[:,:,:3],cv2.COLOR_RGB2GRAY)
    red=(rgb[:,:,0]-rgb[:,:,1]>20)&(rgb[:,:,0]-rgb[:,:,2]>18)
    blue=key=="indigo"
    if fabric=="linen":
        lights = [9, 118, 176, 208, 231, 245, 255]
        colors=([[5,9,26],[13,22,48],[23,33,65],[31,46,87],[42,62,112],[66,93,159],[137,161,213]] if blue
                else [[23,8,19],[51,9,22],[86,18,35],[121,25,47],[155,32,53],[182,51,73],[245,133,128]])
    else:
        lights=[10,24,40,63,101,175,255]
        colors=([[9,10,31],[14,19,43],[25,34,71],[38,52,98],[69,87,128],[164,185,213],[246,248,251]] if blue
                else [[20,5,14],[38,7,16],[80,14,26],[126,22,40],[179,56,66],[222,132,119],[255,234,193]])
    lut=np.array([np.interp(np.arange(256),lights,c) for c in zip(*colors)]).T
    white=np.clip(v.astype(float)*1.58+54,0,255)
    trim=np.stack((white*.86,white*.94,white*1.07) if blue else
                  (white*1.25,white*.93,white*.53),axis=2)
    out=np.where(red[:,:,None],trim,lut[v])
    if fabric=="sleeve":
        bright=(np.clip((v.astype(float)-109)/44,0,1)*(~red))[:,:,None]
        out=out*(1-bright)+((rgb if blue else rgb*[.29,.21,.22])+5)*bright
    arr[:,:,:3]=np.clip(out,0,255)
    return Image.fromarray(arr)


def garment_fit(img,key):
    # The three portrait silhouettes share collar and waist anchors.
    if key=="normal":
        return img
    yy,xx=np.indices((img.height,img.width),dtype='float32')
    amount=-.073 if key=="slim" else .09
    delta=np.exp(-((yy+BODY_POS[1]-703)/98)**2)*amount
    u=(xx-387)/(1+delta)+387
    v=yy+(yy-289)*delta*.45
    a=cv2.remap(np.asarray(img.convert("RGBa")),u,v,cv2.INTER_CUBIC)
    return Image.frombytes("RGBa",img.size,a.tobytes()).convert("RGBA")


def skirt(r):
    r.unit("skirt","ボトムス","body_clean")
    body,_=match("miko")
    region=polygon(BODY_SIZE,[(48,534),(700,534),(759,994),(41,994)],.25)
    original=mask(body,region)
    for key in (*BASES,*SKIRTS):
        if key in BASES:
            im=trimmed(dyed(original,key,"skirt"))
            xy=(542-im.width//2,BODY_POS[1]+original.getbbox()[1])
            ref="body_clean"+(",12" if key=="indigo" else ",13" if key=="crimson" else "")
        else:
            source,box,w,h,y=SKIRTS[key]
            cut=trimmed(sheet(source,tuple(v*2 for v in box)))
            im=cut.resize((w,h),F)
            xy=(542-w//2,y)
            ref=source+","+dict(summer="14",school="19",street="20",gothic="legacy",aqua="21")[key]
        w,h=im.size
        for sign,s,pts in [(-1,"R",[(0,0),(.35,0),(.309,.48),(.29,1),(0,1)]),
                            (1,"L",[(.66,0),(1,0),(1,1),(.71,1),(.69,.51)])]:
            shape=polygon(im.size,[(x*w,y*h) for x,y in pts],.7)
            r.add("skirt_"+key+s,GARMENT[key]+("・右" if s=="R" else "・左"),overlap(im,shape,5),xy,
                  "waist",{"bottom":key},(542+sign*128,978),"hem",ref=ref,side=sign)
        center=polygon(im.size,[(w*.348,-1),(w*.661,-1),(w*.691,h*.51),(w*.711,h+1),
                                 (w*.288,h+1),(w*.308,h*.48)],.7)
        r.add("skirt_"+key,GARMENT[key]+"・正面",mask(im,center),xy,"waist",{"bottom":key},ref=ref)


def armholes(backing,cloth,key):
    """Retire the fixed rounded arm ends where the moving upper arms take over."""
    y,x=np.indices((backing.height,backing.width),dtype="float32")
    x+=BODY_POS[0]
    y+=BODY_POS[1]
    d=np.abs(x-552)
    # Overlap the smallest upper arm on both sides. Preserve the
    # shallow line from the clavicle to the shoulder and the fold at the axilla.
    edge=np.interp(y,[507,534,561,590,617,650,685,701],[208,174,186,190,186,173,165,279])
    if key=="miko":
        edge=np.minimum(edge, np.interp(y,[526,537,552,589,633,657,700],[161,173,186,189,167,163,180]))
    keep=np.clip(.5+(edge-d)/6,0,1)
    skin=mask(backing,np.rint(255*keep).astype("uint8"))
    if key=="off":
        # The old arm stubs reappear between the moving bands and the waist
        # in raised poses, especially on the narrow fit.
        skin=mask(skin,np.uint8((y<681)*255))
    if key=="summer":
        # The summer shirt came with two cap sleeves already painted in. Follow
        # their stitched seams to the armpits before fitting the loose sleeves.
        rows=[511,541,555,571,587,603,619,635,643,659,675,691,710]
        left=np.interp(y,rows,[380,386,386,387,388,390,392,395,395,389,381,374,340])
        right=np.interp(y,rows,[737,730,728,726,723,720,716,713,711,715,722,728,760])
        keep=np.clip(np.minimum(x-left,right-x)+.5,0,1)
        cloth=mask(cloth,np.rint(255*keep).astype("uint8"))
        skin=mask(skin,np.rint(255*keep).astype("uint8"))
    return skin,cloth


def neutral_shoulders(r):
    """Visible portions of the original upper arms above the formal cuffs.

    The near hand crosses the right shoulder. Continue its silhouette underneath
    the moving wrist with skin from the shoulder, never with the fingers.
    """
    for side,title,outline,exposed,pivot in (
        ("R","右",
         [(329,626),(332,606),(336,587),(341,570),(349,555),(360,544),(371,538),
          (384,535),(402,535),(407,545),(401,593),(393,627),(384,666),(350,655)],
         [(319,619),(319,518),(411,519),(405,535),(384,556),(363,575),
          (353,585),(346,595),(338,624)],
         (384,579)),
        ("L","左",
         [(684,539),(696,538),(718,543),(735,545),(750,550),(762,559),(772,573),
          (779,590),(784,610),(787,630),(776,652),(721,689),(705,654),(688,594)],
         [(696,531),(793,531),(796,622),(777,629),(754,640),(736,654),
          (725,664),(714,645),(706,617),(699,596)],
         (724,579))):
        x=min(p[0] for p in outline)-6
        y=min(p[1] for p in outline)-19
        size=(max(p[0] for p in outline)-x+7,max(p[1] for p in outline)-y+7)
        rgb=original().crop((x,y,x+size[0],y+size[1]))
        shape=polygon(size,np.array(outline)-(x,y),.45,True)
        visible=polygon(size,np.array(exposed)-(x,y),1.3)
        yy,xx=np.indices((size[1],size[0]),dtype="float32")
        dist=np.abs(xx+x-552)
        depth=np.clip((164-dist)/28,0,1)*.66+np.clip((yy+y-570)/134,0,1)*.45
        fill=[255,228,219]+depth[:,:,None]*np.array([-31,-67,-66])
        patch=Image.composite(rgb,Image.fromarray(np.uint8(fill)).convert("RGBA"),visible)
        # Suppress the inner edge on bare clavicles without softening the rim.
        alpha=np.asarray(shape)*np.clip((dist-132)/32,0,1)
        patch.putalpha(Image.fromarray(np.uint8(alpha)))
        if side=="L":
            # Meet the clavicle on its slope without rotating the sleeve.
            lean=np.clip((755-xx-x)/42,0,1)*np.clip((597-yy-y)/50,0,1)
            tex=cv2.remap(np.asarray(patch.convert("RGBa")),xx,yy+11*lean,cv2.INTER_CUBIC)
            patch=Image.frombytes("RGBa",size,tex.tobytes()).convert("RGBA")
        r.add("underarm_"+side,"振袖・肩"+title,patch,(x,y),"upper"+side,
              {"arm"+side:"rest","sleeve":["black","indigo","crimson"]},pivot,
              skin=True,ref="mio-neutral",arm=side,pose="rest",side=-1 if side=="R" else 1)


def close_seams(trunk,fit):
    """Extend the armhole from the fold into the existing side contour."""
    a=np.array(trunk)
    adj={"slim":-14,"normal":0,"full":17}[fit]
    for side in (-1,1):
        start=552-BODY_POS[0]
        last=706 if side<0 else 710
        # Distances measured on the normal fitted bodice from the centre out.
        line=[190,195,200,202] if side<0 else [190,193,196,198]
        for y in range(678,last):
            edge=np.interp(y,[678,688,699,last],line)+adj
            dx=np.arange(-13,12)
            d=round(edge)+dx
            section=a[y-BODY_POS[1],start+side*d].copy()
            dist=edge-d
            blend=np.clip((9-dist)/9,0,1)
            ink=np.clip(2.0-np.abs(dist-1.3),0,1)
            rgb=(1-blend[:,None])*section[:,:3]+blend[:,None]*section[1,:3]
            rgb=rgb*(1-.78*ink[:,None])+ink[:,None]*[37,32,48]
            section[:,:3]=np.uint8(rgb)
            section[:,3]=np.rint(255*np.clip(dist+.6,0,1))
            a[y-BODY_POS[1],start+side*d]=section
    return Image.fromarray(a)


def off_bands(part,fit):
    """Contour the two draped bands separately, leaving the laced bodice fixed.

    Each pair has its own coverage and belongs to the corresponding upper arm.
    The shoulder seam overlaps the bust and is stationary for the first few
    pixels. Only the far end lifts or lengthens with the deltoid.
    """
    # Distances from the portrait centre to the outside edge of the fitted
    # band, sampled every 10px from y=600 to y=650. Width varies with fit.
    outlines={
        "slim":  [[233,233,232,233,234,235],[239,238,235,235,235,235]],
        "normal":[[241,241,241,243,246,248],[243,245,244,245,247,249]],
        "full":  [[246,250,252,255,260,265],[249,254,255,258,262,265]],
    }
    # Measured outside of each animated arm from y=550 to 660 in 10px steps.
    poses=[
        ("rest","基本",["rest"],0,[209,216,220,223,225,228,230,232,233,235,236,238]),
        ("lift","下ろす・手振り・ピース・指差し",["down","wave","peace","point"],5,[207,215,222,228,232,235,239,241,245,248,252,258]),
        ("hip","腰に手",["hip"],32,[222,231,240,248,256,263,273,282,293,305,317,330]),
        ("heart","ハート",["heart"],21,[221,230,237,243,248,254,262,271,280,290,298,306]),
    ]
    mid=552-BODY_POS[0]
    seam={"slim":145,"normal":155,"full":165}[fit]
    cut=np.ones((part.height,part.width),"uint8")*255
    cut[540-BODY_POS[1]:678-BODY_POS[1],:mid-seam]=0
    cut[540-BODY_POS[1]:678-BODY_POS[1],mid+seam+1:]=0
    # The source sleeve cutout took a few pixels of the bodice seam with it.
    # Continue that seam up to the fold on both sides instead of leaving a step.
    trunk=close_seams(mask(part,cut),fit)
    source=np.asarray(part.convert("RGBa"))
    bands=[]
    for side,title,sign,outline in zip("RL",("右","左"),(-1,1),outlines[fit]):
        left=552-354 if side=="R" else 552+seam-9
        y,x=np.indices((144,364-seam),dtype="float32")
        y+=542
        d=sign*(x+left-552)
        start=seam+8+np.clip((y-621)*.58,0,35)
        for pose,label,choices,lift,curve in poses:
            edge=np.interp(y,np.arange(550,670,10),curve)+9
            progress=np.clip((d-start)/np.maximum(edge-start,1),0,1)
            blend=progress*progress*(3-2*progress)
            # Turn the upper and lower edges back around the outer arm.
            curl=np.clip((d-edge+20)/19,0,1)**2
            v=y+lift*blend-4*curl
            origin=np.interp(v,np.arange(600,660,10),outline)
            u=mid+sign*(d+(origin-edge)*progress+2*curl)
            data=cv2.remap(source,u.astype("float32"),(v-BODY_POS[1]).astype("float32"),cv2.INTER_CUBIC)
            img=Image.frombytes("RGBa",(x.shape[1],x.shape[0]),data.tobytes()).convert("RGBA")
            img=mask(img,np.uint8((v<678)*255))
            # Remove the patch of baked-in peach shadow under the outer fold.
            # Skin and its actual cast shadow now move on independent layers.
            a=np.array(img)
            red=a[:,:,0].astype(int)-a[:,:,1]
            tint=(v>645)&(d>seam+16)&(red>12)
            a[tint,3]=np.minimum(a[tint,3],np.clip(255-10*(red[tint]-12),0,255))
            # Roll the fabric away from the viewer at its two ends.
            shade=np.clip((d-edge+29)/30,0,1)**2
            a[:,:,:3]=np.clip(a[:,:,:3]*(1-.22*shade[:,:,None])+shade[:,:,None]*[18,12,22],0,255)
            img=Image.fromarray(a)
            bands.append((side,title,sign,pose,label,choices,img,(left,542)))
    return trunk,bands


def clothing(r):
    r.unit("skin","首・肩","body_clean")
    clothes={}
    for key in ("miko",*SETS):
        im,region=match(key)
        when={"top":list(BASES) if key=="miko" else key}
        ref="body_clean" if key=="miko" else SETS[key][0]
        # Retain the shared parting line without recolouring the clothing.
        backing=mask(im,region.filter(ImageFilter.MaxFilter(5)))
        if key=="miko":
            # Continue the outer shoulder contour to the sleeve seam. The source
            # dress tapers to a mannequin stub under the armhole.
            v,u=np.indices((backing.height,backing.width),dtype="float32")
            mul=np.interp(v+BODY_POS[1],[535,559,580,600,610,620,633,651,690,765],
                          [1,1,1.03,1.10,1.17,1.26,1.40,1.72,1.72,1])
            mid=555-BODY_POS[0]
            du=u-mid
            x=mid+np.where(np.abs(du)<137,du,np.sign(du)*(137+(abs(du)-137)/mul))
            sample=cv2.remap(np.array(backing.convert("RGBa")),x.astype("float32"),v,cv2.INTER_LINEAR)
            backing=Image.frombytes("RGBa",backing.size,sample.tobytes()).convert("RGBA")
        yy,xx=np.indices((backing.height,backing.width))
        # The collar is fixed to the torso. The short, diffuse shadow sits
        # below the registered jaw instead of tinting the whole neck evenly.
        v=yy+BODY_POS[1]
        u=xx+BODY_POS[0]
        depth=.19*np.clip((472-.51*np.abs(u-561)-v)/8,0,1)
        depth*=np.exp(-((v-445)/34)**2-((u-561)/64)**4)
        if key in ("miko","off","aqua","school"):
            # Preserve the neckline and shoulder span, fitting the upper neck
            # to the 82 px opening of the black ribbon in the portrait.
            gain={"miko":.15,"school":.076,"off":.105,"aqua":.11}[key]
            scale=gain*np.clip((497-v)/20,0,1)
            grid=(xx+(u-564)*scale).astype("float32")
            src=cv2.remap(np.array(backing.convert("RGBa")),grid,yy.astype("float32"),cv2.INTER_CUBIC)
            backing=Image.frombytes("RGBa",backing.size,src.tobytes()).convert("RGBA")
        a=np.array(backing)
        a[:,:,:3]=np.clip(a[:,:,:3]*(1-depth[:,:,None])+depth[:,:,None]*[129,33,26],0,255)
        # Extend the neck under the movable jaw. Copy from one clean row
        # below the cap so the head can still tilt without exposing a gap.
        a[0:45,:,:]=a[45:46,:,:]
        backing=Image.fromarray(a)
        backing,cloth=armholes(backing,mask(im,ImageOps.invert(region)),key)
        r.add("shoulder_"+key,"首・肩・"+("巫女" if key=="miko" else GARMENT[key]),
              backing,BODY_POS,"body",when,skin=True,ref=ref)
        clothes[key]=cloth
    r.unit("armRoot","肩・上腕の付け根","mio-neutral")
    neutral_shoulders(r)
    # Separate the belt from the overlap of the wrap and hide a few mm of art under it.
    beltshape=polygon(BODY_SIZE,[(145,434),(256,422),(352,419),(482,421),(601,426),(673,450),
                                  (637,590),(468,631),(350,653),(312,598),(264,640),(138,588)],.75)
    belt=mask(clothes["miko"],beltshape)
    bodice=clip(clothes["miko"],[(0,0),(780,0),(780,445),(0,445)])
    r.unit("top","上着","body_clean")
    bands=[]
    for key in GARMENT:
        if key in BASES:
            im=dyed(bodice,key,"linen")
            ref="body_clean"+{"indigo":",12","crimson":",13","miko":""}[key]
        else:
            im=clothes[key]
            ref=SETS[key][0]
        for fit,label in [("normal","標準"),("slim","小さめ"),("full","大きめ")]:
            part=garment_fit(im,fit)
            if key=="off":
                part,wings=off_bands(part,fit)
                bands.extend((fit,label,*wing) for wing in wings)
            r.add(f"top_{key}_{fit}",GARMENT[key]+"・"+label,part,BODY_POS,"body",
                  {"top":key,"fit":fit},ref=ref+",15")
    r.unit("shoulderBand","オフショルダー・袖帯","other_tops")
    for fit,size,side,title,sign,pose,label,choices,img,origin in bands:
        r.add(f"shoulderBand_{side}_{fit}_{pose}",f"{title}袖帯・{size}・{label}",
              img,origin,"upper"+side,{"top":"off","fit":fit,"arm"+side:choices},
              (552+sign*156,638),arm=side,side=sign)
    r.unit("obi","帯・飾り紐","body_clean")
    # Mask the red tie and paint the hidden belt. The knot can then move separately.
    y,x=np.indices((BODY_SIZE[1],BODY_SIZE[0]))
    pix=np.array(belt).astype(int)
    red=(pix[:,:,0]>pix[:,:,1]+25)&(y>453)&(y<503)&(pix[:,:,3]>0)
    tie_mask=cv2.dilate(red.astype(np.uint8)*255,np.ones((4,4),np.uint8))
    trimmed_belt=repaint(belt,tie_mask,5)
    rope=mask(belt,Image.fromarray(tie_mask).filter(ImageFilter.GaussianBlur(.65)))
    knot=polygon(BODY_SIZE,[(338,461),(399,462),(400,501),(341,502)],.8)
    for key in BASES:
        plain=dyed(trimmed_belt,key,"belt")
        tie=dyed(rope,key,"belt")
        when={"top":key}
        r.add("obi_"+key,GARMENT[key]+"・帯",plain,BODY_POS,"body",when)
        r.add("cord_"+key,GARMENT[key]+"・紐",mask(tie,ImageOps.invert(knot)),BODY_POS,"body",when)
        r.add("knot_"+key,GARMENT[key]+"・結び目",overlap(tie,knot,1),BODY_POS,"body",when,
              (532,862),"knot")
