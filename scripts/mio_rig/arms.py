"""Articulated arms. Keep the original hands (including the repaired fingers) at rest."""
from dataclasses import dataclass
from functools import lru_cache
import math

import cv2
import numpy as np
from PIL import Image, ImageChops, ImageFilter, ImageOps

from artwork import (F, MIRROR, artwork, clean, clip, cut, mask, overlap, polygon,
                     sheet, trimmed)
from body import dyed

POSITIONS = {"rest":"基本","down":"下ろす","wave":"手振り","peace":"ピース",
             "point":"指差し","hip":"腰に手","heart":"ハート"}
FORMAL = ["black","indigo","crimson"]
LIGHT = ["bare","summer","school","street","gothic"]
SIDES = [("R","右",-1),("L","左",1)]
# Shoulder socket, in portrait pixels. The pose sheets draw each arm as a closed
# limb with a complete round cap; seated a full radius outside the armhole it reads
# as a ball stuck on the torso and makes the shoulders wider than the portrait.
INSET = 16        # posed arms: move the root towards the spine
DROP = 4          # ...and down, to the height of the portrait shoulder
REST_INSET = 14   # resting bare arm: lean of the cap, zero at the elbow
# Contour of the cap that lies over the torso: distance past the root towards the
# body where it starts / is fully dissolved, rows relative to the root where the
# armpit crease takes over again, radius of the effect, line width and feather.
BLEND = dict(start=-4, full=16, above=5, below=33, reach=111, edge=8, soft=3.1)
# Registers on a 50% contact print, raster data taken from the full sources.
@dataclass
class Art:
    name: str
    bounds: tuple
    root: tuple
    elbow: tuple
    wrist: tuple
    scale: float
    upper: list
    hand: list


FORM = {
    "wave":Art("gestures",(8,0,317,300),(44,107),(111,237),(219,122),2.13,
        [(0,46),(98,61),(91,105),(73,114),(58,128),(38,156),(9,151)],
        [(189,3),(315,1),(317,121),(252,154),(225,157),(215,145),(207,124),(204,99)]),
    "peace":Art("gestures",(320,0,623,300),(352,105),(424,244),(515,132),2.09,
        [(319,68),(380,48),(394,97),(368,118),(350,153),(319,166)],
        [(486,4),(612,4),(619,136),(533,173),(511,151),(502,139),(498,116)]),
    "point":Art("gestures",(0,311,330,620),(42,371),(101,497),(218,416),2.12,
        [(0,309),(60,312),(71,365),(56,377),(38,392),(31,411),(7,401)],
        [(219,314),(325,314),(330,458),(228,453),(208,438),(204,420),(209,399)]),
    "down":Art("gestures",(340,300,600,627),(382,343),(430,485),(517,539),2.11,
        [(342,301),(396,295),(412,341),(393,354),(376,378),(347,378)],
        [(478,489),(489,475),(500,470),(518,467),(560,483),(576,629),(482,629),(491,536)]),
    "hip":Art("heart_hips",(518,246,759,512),(630,276),(707,393),(614,438),2.19,
        [(586,228),(654,230),(656,276),(638,289),(626,309),(590,329)],
        [(518,395),(594,394),(619,425),(629,435),(636,445),(622,469),(514,480)]),
    "heart":Art("heart_hips",(384,2,652,249),(513,40),(594,158),(475,101),1.54,
        [(474,0),(528,0),(538,47),(517,62),(500,90),(473,85)],
        [(382,14),(440,20),(474,66),(474,90),(472,103),(463,115),(382,113)])
}
BARE = {
    "wave": Art("arms_clean",(5,0,262,226),(46,89),(109,185),(185,104),2.23,
        [(0,15),(128,15),(129,151),(110,163),(101,180),(101,215),(74,239),(0,214)],
        [(138,5),(258,2),(252,126),(205,125),(166,98)]),
    "peace": Art("arms_clean",(264,1,495,226),(296,88),(352,192),(421,105),2.24,
        [(261,16),(362,11),(367,150),(353,169),(345,192),(345,224),(259,217)],
        [(395,1),(490,1),(495,113),(430,114),(400,101)]),
    "point": Art("arms_clean",(497,10,768,230),(534,87),(583,188),(663,115),2.25,
        [(499,4),(602,18),(600,153),(586,168),(578,181),(573,217),(491,220)],
        [(639,1),(760,2),(763,126),(675,127),(649,101)]),
    "down": Art("arms_clean",(10,230,251,512),(66,262),(116,365),(178,440),2.38,
        [(4,220),(112,226),(140,347),(98,371),(8,390)],
        [(202,422),(247,421),(250,513),(148,514),(155,449)]),
    "hip": Art("arms_clean",(265,227,446,470),(299,265),(398,350),(348,439),2.39,
        [(260,224),(444,224),(433,331),(380,355),(263,327)],
        [(269,386),(354,406),(344,467),(267,465)]),
    "heart": Art("arms_clean",(509,240,768,421),(652,274),(716,352),(599,337),1.54,
        [(603,242),(763,218),(753,353),(717,335),(673,333),(621,314)],
        [(509,242),(600,240),(595,370),(507,374)])
}


def filled_mask(im,pts):
    return polygon(im.size,pts,.55,scale=2)


def socket(im,pivot,sign):
    """Dissolve the inked contour of the shoulder cap where it overlaps the torso.

    Only the original coverage is reduced: the outer deltoid line and the armpit
    crease are kept, so the trapezius line of the torso runs into the arm."""
    a=np.asarray(im.getchannel("A")).astype("float32")
    y,x=np.indices(a.shape,dtype="float32")
    m=-sign*(x-pivot[0])
    v=y-pivot[1]
    def ramp(t):
        t=np.clip(t,0,1)
        return t*t*(3-2*t)
    w=(ramp((m-BLEND["start"])/(BLEND["full"]-BLEND["start"]))
       *ramp((BLEND["below"]-v)/(BLEND["below"]-BLEND["above"]))
       *ramp((BLEND["reach"]-np.hypot(m,v))/20))
    k=2*BLEND["edge"]+1
    inner=cv2.erode(a,cv2.getStructuringElement(cv2.MORPH_ELLIPSE,(k,k)))
    # The fine outside line should stay sharp on the exposed shoulder.
    # Feather the inner join, then preserve the edge towards the outside.
    inner=np.minimum(cv2.GaussianBlur(inner,(0,0),BLEND["soft"]),a)
    w*=1-.92*ramp((-v-23)/18)*ramp((29-m)/23)
    out=im.copy()
    out.putalpha(Image.fromarray(np.uint8(np.clip(np.rint(a*(1-w)+inner*w),0,255))))
    return out


def seat(im,top,anchor,elbow,sign):
    """Lean the resting upper arm into the armhole. Nothing moves at the elbow."""
    y,x=np.indices((im.height,im.width),dtype="float32")
    t=np.clip((elbow[1]-top-y)/(elbow[1]-anchor[1]),0,1)
    a=cv2.remap(np.asarray(im.convert("RGBa")),x+sign*REST_INSET*t,y,cv2.INTER_CUBIC)
    return Image.frombytes("RGBa",im.size,a.tobytes()).convert("RGBA")


def arm_art(spec,mirror,side,pose):
    box=spec.bounds
    im=sheet(spec.name,tuple(v*2 for v in box))
    scale=spec.scale
    actual=(round(im.width*scale/2),round(im.height*scale/2))
    im=im.resize(actual,F)
    if mirror:
        im=im.transpose(MIRROR)
    def relative(point):
        x,y=(np.asarray(point)-box[:2])*scale
        return (im.width-x if mirror else x),y
    drop=DROP+(6 if spec.name=="arms_clean" else 0)
    origin=np.array([552+side*(189-INSET),581+drop])-relative(spec.root)
    if pose=="heart":
        # Registered by the meeting fingertips, not by the socket.
        join=384 if spec.name=="heart_hips" else 522.5
        origin[0]=552-relative((join,0))[0]
        origin[1]+=(0 if spec.name=="heart_hips" else 6)-drop
    def point(v):
        return tuple(np.rint(origin+relative(v)).astype(int))
    def region(path):
        return filled_mask(im,[relative(pos) for pos in path])
    wrist,elbow,root=point(spec.wrist),point(spec.elbow),point(spec.root)
    arm_mask,palm=region(spec.upper),region(spec.hand)
    if spec.name=="arms_clean" and pose=="heart":
        # The two index fingers meet, while the original half-heart thumb is
        # three source pixels shorter. Extend that tip without moving the wrist.
        y,x=np.indices((im.height,im.width),dtype="float32")
        d=x if side==1 else im.width-1-x
        shift=6.1*side*np.clip((y-108)/33,0,1)*np.clip((121-d)/89,0,1)
        a=cv2.remap(np.asarray(im.convert("RGBa")),x+shift,y,cv2.INTER_CUBIC)
        im=Image.frombytes("RGBa",im.size,a.tobytes()).convert("RGBA")
    if pose=="heart":
        # Both hands stay anchored on the midline. Only re-seat the shoulder.
        # Fade out the offset before the wrist and elbow.
        y,x=np.indices((im.height,im.width),dtype="float32")
        dy=y+float(origin[1]-root[1])
        radial=side*(x+float(origin[0]-552))
        blend=np.clip((radial-117)/42,0,1)*np.clip((69-dy)/57,0,1)
        blend=blend*blend*(3-2*blend)
        gx=x+side*blend*(18-.14*(radial-181))
        gy=y+blend*(7-.09*dy)
        def bend(tile):
            mode="RGBa" if tile.mode=="RGBA" else "L"
            data=cv2.remap(np.asarray(tile.convert(mode)),gx,gy,cv2.INTER_CUBIC)
            return Image.frombytes(mode,tile.size,data.tobytes()).convert(tile.mode)
        im,arm_mask,palm=map(bend,(im,arm_mask,palm))
        root=(root[0]-18*side,root[1]-7)
    if spec.name=="heart_hips" and pose=="hip":
        # Shift the elbows outward so the palms rest on opposite hips. The inset
        # of the socket is given back here, so the hands stay where they were.
        reach,pad=106+INSET,114+INSET
        if side < 0:
            origin[0]-=pad
        y,x=np.indices((im.height,im.width+pad),dtype='float32')
        def delta(v):
            return reach*side*np.clip((v-root[1])/257,0,1)
        grid=(x-delta(y+origin[1])-(pad if side<0 else 0)).astype('float32')
        def adjust(tile):
            m=tile.mode
            a=cv2.remap(np.array(tile.convert("RGBa") if m=="RGBA" else tile),grid,y,cv2.INTER_LINEAR)
            if m=="L":
                return Image.fromarray(a)
            return Image.frombytes("RGBa",(grid.shape[1],grid.shape[0]),a.tobytes()).convert("RGBA")
        im,arm_mask,palm=map(adjust,(im,arm_mask,palm))
        wrist=(int(wrist[0]+delta(wrist[1])),wrist[1])
        elbow=(int(elbow[0]+delta(elbow[1])),elbow[1])
    return im,tuple(origin),arm_mask,palm,root,elbow,wrist


def layer(r,key,title,image,xy,side,pose,kind,slot,pivot,material=False,**attrs):
    roles={"upper":"upper","fold":"elbow","fore":"elbow","hand":"hand","sleeve":"upper"}
    motion={"upper":"arm","fold":"fold","fore":"forearm","hand":"palm","sleeve":"arm"}
    when={"arm"+side:pose,"sleeve":kind}
    bone=roles[slot]+side
    r.add(key+"_"+side+"_"+pose,title+"・"+POSITIONS[pose],image,xy,bone,when,pivot,
          motion[slot] if pose!="heart" else "heart",skin=material,
          side=-1 if side=="R" else 1,arm=side,pose=pose,**attrs)


def formal(r,s,title,sign,pose):
    spec=FORM[pose]
    im,xy,upper,hand,root,elbow,wrist=arm_art(spec,sign==-1,sign,pose)
    # Keep the cuffs behind the moving hands. Include the wrist skin inside
    # the sleeve without classifying the dark lining as skin.
    rgb=np.asarray(im)[:,:,:3].astype("int16")
    is_skin=((rgb[:,:,0]>153)&(rgb[:,:,1]>113)&(rgb[:,:,0]>rgb[:,:,2]+6)&(rgb[:,:,0]-rgb[:,:,1]<91)).astype("uint8")
    shape=cv2.morphologyEx(is_skin,cv2.MORPH_CLOSE,np.ones((7,7),"uint8"))
    shape=cv2.dilate(shape,np.ones((3,3),"uint8"))
    # Pick up the real curved shoulder against the sleeve instead of leaving a
    # triangular piece of skin to be recoloured with the sleeve trim.
    support=cv2.dilate(np.uint8(np.asarray(upper)>0),np.ones((65,65),np.uint8))
    _,regions,info,_=cv2.connectedComponentsWithStats(shape*support)
    shoulder=np.uint8(regions==1+np.argmax(info[1:,4]))*255
    contours,_=cv2.findContours(shoulder,cv2.RETR_EXTERNAL,cv2.CHAIN_APPROX_SIMPLE)
    cv2.drawContours(shoulder,contours,-1,255,-1)
    upper=Image.fromarray(cv2.GaussianBlur(shoulder,(3,3),.7))
    hand=ImageChops.multiply(hand.filter(ImageFilter.MaxFilter(11)),
                             Image.fromarray(cv2.GaussianBlur(shape*255,(3,3),.6)))
    _,components,stats,_=cv2.connectedComponentsWithStats(np.uint8(np.asarray(hand)>55))
    dominant=(components==1+np.argmax(stats[1:,4])).astype('uint8')
    hand=ImageChops.multiply(hand,Image.fromarray(cv2.dilate(dominant,np.ones((3,3),"uint8"))*255))
    whole=ImageChops.lighter(hand,upper)
    cloth=mask(im,ImageOps.invert(whole))
    skin=socket(overlap(im,upper,2),(root[0]-xy[0],root[1]-xy[1]),sign)
    palm=overlap(im,hand,1)
    layer(r,"upper",title+"・肩",skin,xy,s,pose,FORMAL,"upper",root,True)
    y,x=np.indices((im.height,im.width))
    ax,ay=root[0]-xy[0],root[1]-xy[1]
    ex,ey=elbow[0]-xy[0],elbow[1]-xy[1]
    line=(x-ax)*(ex-ax)+(y-ay)*(ey-ay)
    t=line/max((ex-ax)**2+(ey-ay)**2,1)
    # Place the lower sleeve in front of the shoulder seam in the direction of the hand.
    k=(x-ex)*sign
    line=(t+.0013*k if pose not in ("hip","heart") else t-.0017*k)
    fold=Image.fromarray(np.clip((line-.59)*3400,0,255).astype('uint8'))
    for key,style in zip(FORMAL,("墨","藍","紅")):
        tinted=dyed(cloth,key,"sleeve")
        layer(r,"cuff_"+key,title+"・袖山・"+style,overlap(tinted,ImageOps.invert(fold),4),xy,
              s,pose,key,"sleeve",root)
        layer(r,"sleeve_"+key,title+"・袖口・"+style,mask(tinted,fold),xy,s,pose,key,"fold",elbow)
    layer(r,"hand",title+"・手首と手",palm,xy,s,pose,FORMAL,"hand",wrist,True)


@lru_cache(maxsize=4)
def caps(style):
    if style=="gothic":
        im=sheet("other_tops",(623,530,943,1024))
    else:
        i=["summer","school","street"].index(style)
        im=sheet("sleeves",(724*i,0,724*(i+1),724))
    return trimmed(im)


def cap(r,s,title,sign,pose,root,elbow):
    dx,dy=np.array(elbow)-root
    angle=math.degrees(math.atan2(dx,dy))
    for style,jp,w,h,offset in [("summer","夏衣",148,220,-1),("school","制服",163,218,-72),
                                ("street","ストリート",186,232,-80),("gothic","ゴシック",184,270,-60)]:
        # Foreshorten the hanging cuffs with the elbow. In the heart pose
        # the lower arm crosses the body, well before a full-length cuff ends.
        if pose=="heart" and style=="summer":
            w,h=116,148
        if pose=="heart" and style=="gothic":
            w,h=154,202
        im=caps(style).resize((w,h),F)
        if sign==-1:
            im=im.transpose(MIRROR)
        im=im.rotate(angle,Image.Resampling.BICUBIC,expand=True)
        length=(h/2+offset)/max(math.hypot(dx,dy),1)
        xy=(root[0]+length*dx-im.width/2,root[1]+length*dy-im.height/2)
        if style=="gothic":
            # The frilled opening is drawn on the inner edge of a puffed sleeve.
            xy=(xy[0]+sign*23,xy[1]-5)
        if style=="street" and pose=="hip":
            xy=(xy[0],xy[1]-5)
        layer(r,"cap_"+style,title+"・袖・"+jp,im,xy,s,pose,style,"sleeve",root,
              ref="sleeves" if style!="gothic" else "other_tops")


def heart_crease(im,xy,sign):
    """Trace the actual ridge of the folded forearm over the short sleeve."""
    y,x=np.indices((im.height,im.width))
    radial=sign*(x+round(xy[0])-552)
    ridge=np.interp(radial,[214,225,236,248,261,272,280,291,301,313],
                    [671,680,681,679,677,676,676,677,677,672])
    keep=np.clip(y+round(xy[1])-ridge+1.4,0,1)
    return mask(im,np.uint8(255*np.where(radial>=214,keep,1)))


def light(r,s,title,sign,pose):
    spec=BARE[pose]
    im,xy,upper,hand,root,elbow,wrist=arm_art(spec,sign==-1,sign,pose)
    upper=ImageChops.subtract(upper,hand)
    lower=ImageOps.invert(ImageChops.lighter(upper,hand))
    cap_skin=socket(overlap(im,upper,6),(root[0]-xy[0],root[1]-xy[1]),sign)
    layer(r,"bareUpper",title+"・上腕",cap_skin,xy,s,pose,LIGHT,"upper",root,True)
    cap(r,s,title,sign,pose,root,elbow)
    fore=overlap(im,lower,4)
    if pose=="heart":
        fore=heart_crease(fore,xy,sign)
    layer(r,"bareFore",title+"・前腕",fore,xy,s,pose,LIGHT,"fore",elbow,True)
    layer(r,"bareHand",title+"・手首と手",mask(im,hand),xy,s,pose,LIGHT,"hand",wrist,True)


# Default arm tracings, in the same 1086 × 1448 art coordinates used by the movie.
SLEEVES = {
    "R":[(285,640),(282,620),(299,617),(320,620),(340,627),(374,650),(385,664),(370,696),
         (376,735),(391,805),(401,844),(396,926),(376,983),(345,1044),(305,1115),
         (289,1157),(268,1229),(242,1284),(214,1325),(185,1368),(176,1374),(164,1367),
         (138,1315),(121,1276),(100,1215),(93,1178),(97,1154),(119,1106),
         (153,1051),(182,1003),(195,979),(178,943),(166,903),(172,884),(205,843),
         (210,782),(231,761),(251,747),(242,722),(246,717),(262,707),(242,673),
         (243,669),(272,651),(277,650),(278,642)],
    "L":[(724,670),(751,645),(795,625),(818,621),(839,625),(840,632),(838,645),
         (845,650),(846,661),(865,674),(865,681),(850,715),(854,726),(847,737),(860,754),
         (875,778),(868,808),(884,852),(877,904),(880,922),(888,941),(870,980),
         (912,1039),(944,1093),(963,1139),(965,1161),(950,1218),(918,1290),(893,1338),
         (857,1394),(846,1404),(836,1403),(810,1354),(777,1294),(747,1230),(721,1178),
         (684,1102),(663,1041),(648,982),(637,933),(636,892),(639,873),(659,863),
         (700,860),(705,840),(699,803),(718,779),(723,750),(713,714),(724,689)]
}
HANDS = {
    "R":[(327,842),(313,788),(309,738),(312,708),(332,652),(350,594),(360,582),
         (387,560),(412,536),(420,526),(431,511),(434,510),(436,511),(439,519),(456,508),(490,509),(510,508),
         (508,516),(497,522),(463,522),(443,532),(474,526),(495,532),(526,542),
         (531,546),(526,551),(516,552),(478,543),(458,547),(479,543),(500,550),(529,562),
         (531,565),(523,569),(513,569),(480,556),(451,562),(480,565),(509,586),
         (513,592),(505,594),(477,580),(449,580),(421,601),(389,619),(382,636),
         (370,696),(361,745),(351,803),(340,826)],
    "L":[(671,938),(646,934),(635,940),(616,944),(586,945),(565,954),(546,964),(529,978),
         (521,980),(515,978),(537,952),(562,933),(533,948),(505,979),(497,982),
         (491,981),(493,976),(486,978),(480,977),(493,952),(511,925),(536,907),
         (512,923),(484,953),(474,955),(471,952),(487,928),(505,908),(537,893),
         (521,896),(517,891),(541,879),(556,879),(591,885),(637,885),(645,886),(654,896),(663,914)]
}
FINGERS = {
    "R":[[(412,535),(429,503),(443,505),(443,531),(418,545)],
         [(415,535),(435,516),(457,495),(522,496),(523,525),(454,530),(427,540)],
         [(427,539),(451,530),(480,522),(543,537),(535,559),(480,543),(441,549)],
         [(437,548),(478,540),(535,558),(536,575),(473,558),(439,565)],
         [(435,562),(466,558),(512,572),(523,599),(457,597),(441,582)]],
    "L":[[(574,894),(519,902),(507,881),(539,870),(570,876)],
         [(555,888),(517,892),(470,914),(453,962),(482,962),(517,921),(549,901)],
         [(556,899),(516,919),(463,978),(479,992),(493,979),(525,940),(562,915)],
         [(566,913),(533,930),(483,985),(495,994),(535,966),(575,929)],
         [(577,925),(556,931),(503,984),(525,994),(583,953)]]
}


def resting_hand(r,s,title):
    img,xy=cut(HANDS[s],.34)
    # Leave an overlapping pad on the palm at each knuckle. The cut follows the ink
    # between digits, keeping just the visible portion of the partly folded thumb.
    available=Image.new("L",img.size,255)
    digits=[]
    for i,points in enumerate(FINGERS[s]):
        region=filled_mask(img,np.array(points)-xy)
        digit=mask(img,ImageChops.multiply(region,available.filter(ImageFilter.MaxFilter(3))))
        available=ImageChops.subtract(available,region)
        if digit.getbbox():
            digits.append((i,digit))
    fore=polygon(img.size,np.array([(215,609),(359,590),(400,623),(405,861),(203,865)]
             if s=="R" else [(627,856),(634,969),(729,969),(729,860)])-xy,1.3)
    wrist=(371,608) if s=="R" else (631,911)
    elbow=(329,809) if s=="R" else (789,904)
    layer(r,"restFore",title+"・前腕",overlap(img,fore,4),xy,s,"rest",FORMAL,
          "fore",elbow,True)
    palm=ImageChops.multiply(available,ImageOps.invert(fore))
    palm_img=overlap(img,palm,2)
    layer(r,"restPalm",title+"・掌",palm_img,xy,s,"rest",FORMAL if s=="L" else FORMAL+LIGHT,
          "hand",wrist,True)
    if s=="L":
        fade=np.clip((613-(np.indices((img.height,img.width))[1]+xy[0]))*255/26,0,255)
        layer(r,"restPalmBare",title+"・掌",mask(palm_img,fade),xy,s,"rest",LIGHT,
              "hand",wrist,True)
    for i,img in digits:
        pivot=[(424,533),(434,531),(444,539),(448,554),(449,572)] if s=="R" else [
            (553,889),(548,898),(552,908),(557,923),(567,939)]
        layer(r,"finger"+str(i),title+"・"+["親指","人差し指","中指","薬指","小指"][i],img,xy,s,
              "rest",FORMAL+LIGHT,"hand",pivot[i],True,detail="finger",finger=i)


def resting_sleeve(r,s,title,sign):
    sleeve,at=cut(SLEEVES[s],.35)
    # Underpaint the region behind the wrist so a small FK turn does not reveal a hole.
    holes=polygon(sleeve.size,np.array(HANDS[s])-at,1)
    a=np.array(sleeve)
    cover=np.asarray(holes)>55
    a[cover,:3]=[81,17,36]
    sleeve=Image.fromarray(a)
    if s=="R":
        segments=[(129,674),(323,666),(379,827),(378,954),(316,1100),(270,1280),
                  (185,1390),(50,1391),(54,695)]
        special=[(118,1330),(151,1330),(166,1364),(179,1378),(182,1406),(159,1406),(164,1442),
                 (117,1442),(108,1392)]
        sleeve_cap=(363,577)
        elbow=(301,861)
        tie=(157,1367)
    else:
        segments=[(603,872),(683,853),(730,872),(816,900),(918,954),(1032,1312),(876,1425),
                  (745,1370),(556,1014)]
        special=[(857,1392),(890,1352),(931,1342),(940,1364),(941,1450),(850,1450)]
        sleeve_cap=(741,579)
        elbow=(784,880)
        tie=(886,1372)
    fold=polygon(sleeve.size,np.array(segments)-at,.8)
    bow,origin=cut(special,.28)
    colors=np.asarray(bow).astype(int)
    bow=mask(bow,np.clip((colors[:,:,0]-colors[:,:,1]-5)*9,0,255))
    for key,style in zip(FORMAL,("墨","藍","紅")):
        tinted=dyed(sleeve,key,"sleeve")
        layer(r,"cap_"+key,title+"・袖山・"+style,overlap(tinted,ImageOps.invert(fold),5),at,
              s,"rest",key,"sleeve",sleeve_cap)
        layer(r,"robe_"+key,title+"・振袖・"+style,mask(tinted,fold),at,s,"rest",key,"fold",elbow)
        r.add("ribbon"+s+key,title+"・袖下の蝶結び・"+style,dyed(bow,key,"sleeve"),origin,"elbow"+s,
              {"arm"+s:"rest","sleeve":key},tie,"tassel",arm=s,pose="rest",side=sign)


def raised_upper(repaired,origin):
    """Backpaint the right upper arm without the hand crossing it in the source.

    Mirror the unobstructed left deltoid and register the outer edge and width
    at each shoulder, biceps and elbow landmark. The elbow overlaps the raised
    forearm so this layer can rotate independently underneath the hand.
    """
    y,x=np.indices((repaired.height,repaired.width),dtype="float32")
    v=y+origin[1]
    rows=[514,534,550,570,590,610,640,670,700,730,750,770,793,805]
    outer=[745,745,773,784,789,793,796,799,802,805,807,809,811,812]
    target=[366,366,345,335,329,326,324,318,310,301,295,289,287,289]
    gain=np.interp(v,[570,610,670,730,770,805],[1,1,.91,.91,.90,.76])
    u=np.interp(v,rows,outer)-(x+origin[0]-np.interp(v,rows,target))/gain
    tex=cv2.remap(np.asarray(repaired.convert("RGBa")),(u-origin[0]).astype("float32"),y,cv2.INTER_CUBIC)
    img=Image.frombytes("RGBa",repaired.size,tex.tobytes()).convert("RGBA")
    # The other arm on the source sheet is on the far side of the gutter.
    keep=np.clip((810-v)/17,0,1)*np.clip((u-602)/40,0,1)
    return mask(img,np.uint8(255*keep))


def bare_rest(r,s,title,sign):
    # Only the exposed forearm and elbow were missing in the neutral robe.
    # Register the new sleeve-free anatomy from its wrist and preserve the hand
    # sprites used by the original portrait. No face or torso pixels are touched.
    template=artwork("rest_reference")
    origin=(180,401)
    repaired=clean(artwork("bare_rest"),250,generated=True,keep=2).resize(template.size,F)
    bounds=(145,85,370,233) if s=="R" else (243,456,440,618)
    a,b=[np.asarray(img.crop(bounds))[:,:,3].astype("float32") for img in (repaired,template)]
    window=cv2.createHanningWindow(a.shape[::-1],cv2.CV_32F)
    (dx,dy),score=cv2.phaseCorrelate(a,b,window)
    if min(score,1)<.64 or max(abs(dx),abs(dy))>5:
        raise ValueError("Unstable wrist alignment")
    print(f"Bare wrist {s}: {dx:.3f} {dy:.3f} score {score:.3f}",flush=True)
    mat=np.float32([[1,0,dx],[0,1,dy]])
    tex=cv2.warpAffine(np.asarray(repaired.convert("RGBa")),mat,template.size,flags=cv2.INTER_CUBIC)
    patched=Image.frombytes("RGBa",template.size,tex.tobytes()).convert("RGBA")
    if s=="R":
        target=[(5,50),(369,50),(370,263),(246,422),(233,463),(5,486)]
        elbow_path=[(69,407),(114,349),(140,293),(166,195),(218,164),(249,176),
                    (218,225),(201,280),(191,340),(221,455),(122,494)]
        bridge=[(77,501),(67,56),(189,58),(164,145),(163,171),(191,192),(219,211),(271,257),(218,496)]
        anchor,elbow=(370,579),(327,813)
    else:
        target=[(382,49),(750,54),(737,698),(235,696),(258,455),(353,369)]
        elbow_path=[(206,342),(535,403),(563,486),(594,478),(627,479),
                    (657,493),(698,667),(236,658)]
        bridge=[(456,50),(736,41),(735,644),(391,650),(391,499),(394,476),(426,436)]
        anchor,elbow=(738,579),(792,909)
    body=clip(patched,target)
    lower=polygon(body.size,elbow_path,1)
    base=overlap(body,ImageOps.invert(lower),5)
    fore=mask(body,ImageChops.multiply(lower,polygon(body.size,bridge,2)))
    # The wrists stay registered to the portrait hands; only the shoulder end of
    # the upper arm is seated in the armhole and blended into the torso.
    base=raised_upper(repaired,origin) if s=="R" else seat(base,origin[1],anchor,elbow,sign)
    seated=(anchor[0]-sign*REST_INSET,anchor[1])
    base=socket(base,(seated[0]-origin[0],seated[1]-origin[1]),sign)
    # Round off the new skin at the covered part of the wrist. The hand is on
    # top, with a 4 px overlap to accommodate the whole blinking/breathing loop.
    layer(r,"restUpper",title+"・上腕",base,origin,s,"rest",LIGHT,"upper",seated,True,ref="bare_rest")
    cap(r,s,title,sign,"rest",seated,elbow)
    layer(r,"restBare",title+"・前腕と肘",fore,origin,s,"rest",LIGHT,"fore",elbow,True,ref="bare_rest")
    # A short overlap below the curved portrait shoulder, inside the wide cuff.
    shadow=polygon(base.size,np.array([(341,635),(412,644),(380,702),(339,705)]
                if s=="R" else [(696,649),(779,635),(782,702),(735,695)])-origin,2)
    layer(r,"restHidden",title+"・袖の奥",mask(base,shadow),origin,s,"rest",FORMAL,
          "upper",anchor,True,ref="bare_rest")


def tuck(r):
    """Seat the shoulder caps behind the tops and in front of the torso skin.

    A sleeveless armhole, strap or off-shoulder band then overlaps the arm, while
    on a bare torso the blended cap continues the shoulder line. Forearms, hands,
    loose sleeves and cuffs stay in front. The gothic puff sits under its lace."""
    roots=[]
    rest=[]
    for p in r.parts:
        if p["id"].startswith(("upper_","bareUpper_","restUpper_","cap_gothic_")):
            p["group"]="armRoot"
            roots.append(p)
        else:
            rest.append(p)
    at=next(i for i,p in enumerate(rest) if p["group"]=="top")
    r.parts[:]=rest[:at]+roots+rest[at:]


def arms(r):
    for s,title,sign in SIDES:
        r.unit("arm"+s,title+"腕・基本","mio-neutral")
        bare_rest(r,s,title,sign)
        resting_sleeve(r,s,title,sign)
        resting_hand(r,s,title)
        for pose in FORM:
            r.unit("arm"+s+"_"+pose,title+"腕・"+POSITIONS[pose],"18,"+FORM[pose].name)
            formal(r,s,title,sign,pose)
            r.ref="18,21,arms_clean"
            light(r,s,title,sign,pose)
    tuck(r)
