"""Registered hair ribbons and ear silhouettes. R and L are Mio's own sides."""
import numpy as np
import cv2
from PIL import Image, ImageChops, ImageOps

from artwork import (FACE_SLOPE, F, clean, clip, cut, mask, morph, overlap,
                     polygon, sheet, source, trimmed)

STYLES = dict(long="ロング", twin="ツインテール", pony="ポニーテール", bob="ボブ", hime="姫カット")


def division(im, coords, margin=2):
    # Leave hidden overdraw at a joint, without expanding the external silhouette.
    pts = [(0, 0), *coords, (0, im.height)]
    left = polygon(im.size, pts, .4)
    return overlap(im, left, margin), mask(im, ImageOps.invert(left))


def rear(r):
    r.unit("rear", "後ろ髪", "back_clean,24")
    for key, raw, x, y, w, h, traces in [
        ("long", None, 57, 96, 977, 906,
            [[(430,0),(423,174),(352,335),(270,468),(175,583),(113,840),(130,906)],
             [(469,0),(471,222),(445,381),(350,522),(290,760),(335,906)],
             [(539,0),(554,225),(590,353),(675,547),(733,787),(714,906)],
             [(614,0),(645,198),(733,389),(815,565),(892,810),(859,906)]]),
        ("bob", "Short_Bob", 324, 95, 463, 441,
            [[(159,0),(136,173),(98,294),(146,441)],[(314,0),(330,156),(356,306),(319,441)]]),
        ("twin", "Twin_Tails", 154, 101, 803, 789,
            [[(219,0),(226,106),(208,186),(225,270),(289,444),(308,789)],
             [(598,0),(577,107),(592,194),(560,326),(507,434),(495,789)]]),
        ("pony", "Ponytail", 343, 76, 667, 883,
            [[(314,0),(118,64),(107,180),(167,287),(265,372),(205,471),(153,883)]]),
        ("hime", "Hime_Cut", 278, 92, 554, 861,
            [[(177,0),(150,242),(117,520),(79,861)],[(392,0),(415,275),(435,507),(486,861)]])
    ]:
        if raw:
            xq = 627 if key in ("twin","hime") else 0
            yq = 627 if key in ("pony","hime") else 0
            im = sheet("hair_set", (xq,yq,xq+627,yq+627))
            im = trimmed(im).resize((w,h), F)
        else:
            im = trimmed(sheet("back_clean")).resize((w,h),F)
        pieces = []
        for line in traces:
            left,im = division(im,line,4)
            pieces.append(left)
        pieces.append(im)
        for i, p in enumerate(pieces):
            d = i-(len(pieces)-1)/2
            u = -1 if d<0 else 1
            pivot = (550+u*(170 if key=="twin" else 78),193)
            if not d or (i==0 and key=="pony"):
                motion = "rearCenter"
            elif key=="twin":
                motion = "tail"
            elif key=="pony":
                motion = "pony"
            else:
                motion = "rear"
            tag = "中央" if d==0 else ("右" if d<0 else "左") + ("外" if abs(d)>1 else "内")
            r.add(f"back_{key}_{i}",STYLES[key]+"・"+tag,p,(x,y),"hair",{"hair":key},
                  pivot,motion,ref="hair_set,24_"+raw+"_Back_Hair" if raw else "back_clean",side=u)


def ears(r):
    r.unit("ears","耳","mio-neutral")
    for s,name,points,shade in [
        ("R","右",[(321,0),(367,0),(473,91),(482,111),(447,135),(407,188),
                   (386,241),(344,228)],
         [(350,35),(375,75),(445,151),(415,185),(392,211),(361,201)]),
        ("L","左",[(575,110),(605,78),(678,-5),(731,-5),(731,231),(708,221),
                   (688,182),(662,147),(636,129),(613,116)],
         [(695,21),(706,173),(692,186),(632,127),(648,101)])]:
        img,xy = cut(points,.44)
        m = polygon(img.size,np.array(shade)-xy,2)
        # A movable inner tuft, with the original underpainting kept on the shell.
        r.add("ear"+s,name+"耳・外",img,xy,"ear"+s,{"ears":"yes"})
        r.add("earFur"+s,name+"耳・内毛",mask(img,m),xy,"ear"+s,{"ears":"yes"},
              motion="fur",side=-1 if s=="R" else 1)


def fringe_shadow(img,origin):
    """Keep the soft cast shadow with its lock when the fringe moves."""
    left,top=origin
    alpha=np.asarray(img.getchannel("A")).astype("float32")
    y,x=np.indices(alpha.shape,dtype="float32")
    dx=(550-x-left)*.038
    cast=cv2.remap(cv2.GaussianBlur(alpha,(0,0),1.65),x-dx,y-6,cv2.INTER_LINEAR)
    cheek=np.clip((107-np.abs(x+left-552))/15,0,1)
    brow=np.clip((y+top-186)/60,0,1)*np.clip((386-y-top)/27,0,1)
    shade=Image.new("RGBA",img.size,(122,47,55,0))
    shade.putalpha(Image.fromarray(np.uint8(.245*cast*cheek*brow)))
    shade.alpha_composite(img)
    return shade


def front(r):
    r.unit("fringe","前髪","front_clean")
    orig = sheet("front_clean")
    left,top=290,56
    img = morph(orig,
        ([0,115,160,260,344,385,513,540,622,744,806,900,1027],
         [0,70,150,300,496,531,700,790,1100,1531]),
        (np.array([290,355,390,420,451,477,548,560,585,650,670,720,788])-left,
         np.array([56,92,130,208,288,310,391,435,605,777])-top),(498,721))
    # Map measured cuts in the portrait, including the curved cheek tips.
    def sel(points):
        return polygon(img.size,np.array(points)-(left,top),.46)
    crown = sel([(290,56),(788,56),(788,164),(672,155),(610,133),(557,122),
                 (488,135),(404,180),(290,211)])
    bottom = sel([(290,338),(358,348),(385,372),(413,397),(445,404),(519,398),
                  (612,394),(662,389),(701,365),(740,337),(788,328),(788,790),(290,790)])
    side_r = sel([(290,56),(539,56),(550,123),(501,150),(471,207),(469,292),
                  (470,450),(290,450)])
    side_l = sel([(565,56),(788,56),(788,450),(638,450),(651,304),(633,240),
                  (600,174),(562,128)])
    top_m = ImageOps.invert(bottom)
    bangs = ImageChops.subtract(top_m,ImageChops.lighter(side_r,side_l))
    r.add("hairCrown","つむじ", overlap(img,crown,2),(left,top),"head")
    for s,title,sign,side in [("R","右",-1,side_r),("L","左",1,side_l)]:
        region = ImageChops.multiply(top_m,side)
        region = ImageChops.subtract(region,crown)
        r.add("cheekHair"+s,"横髪・"+title,fringe_shadow(overlap(img,region,3),(left,top)),(left,top),"head",{},
              (552+sign*100,170),"cheekHair",side=sign)
        half = Image.new("L",img.size)
        half.paste(255,(0,0,250,img.height) if sign==-1 else (249,0,img.width,img.height))
        under = ImageChops.multiply(half,bottom)
        base = mask(img,under)
        origin = (left,top)
        r.add("sideHair"+s,"長い横髪・"+title,base,origin,"head",{"hair":["long","twin","pony","hime"]},
              (548+sign*133,370),"lock",side=sign)
    fringe = mask(img,ImageChops.subtract(bangs,crown))
    a,b = division(fringe, [(254,0),(244,84),(211,134),(200,197),(230,259),(239,721)],3)
    b,c = division(b,[(263,0),(271,101),(306,166),(313,221),(295,300),(275,721)],3)
    for s,title,part,sign in [("R","右",a,-1),("L","左",c,1),("C","中央",b,0)]:
        r.add("forelock"+s,"流し前髪・"+title,fringe_shadow(part,(left,top)),(left,top),"head",{"fringe":"sweep"},
              (552+sign*31,135),"bang",side=sign)
    raw = clean(source(24,"Hime_Cut_Front_Bangs"),150,210,224)
    data = np.array(raw)
    # Remove the white halo in the PSD cutout and fill transparent glints in the fringe.
    selected = (((data[:,:,3] < 250) | (data[:,:,:3].min(axis=2)>241)) &
                (np.indices(data.shape[:2])[0] < 185)).astype('uint8')
    sample = cv2.inpaint(data[:,:,:3], selected, 4, cv2.INPAINT_TELEA)
    sample[:,:,2] = np.minimum(sample[:,:,2].astype(int)+9,255)
    data[:,:,:3] = sample
    data[:185,:,3]=255
    data[180:204,78:161,:3] = cv2.inpaint(data[180:204,78:161,:3],(data[180:204,78:161,3]<230).astype("uint8"),3,cv2.INPAINT_TELEA)
    data[185:,:,3] = cv2.erode(data[185:,:,3],np.ones((3,3),'uint8'))
    data[185:200,75:166,3]=255
    raw = Image.fromarray(data)
    m = clip(raw,[(51,152),(69,114),(102,89),(124,89),(157,109),(173,140),(178,207),
                  (112,208),(51,209)],.6)
    # Follow the eye line at the tips while keeping the roots tucked under the
    # crown across all five rear styles.
    pad = 12
    height = 176 + pad
    strip = trimmed(m).resize((209,height), F)
    strip = strip.transform((209,height), Image.Transform.AFFINE,
                            (1,0,0,FACE_SLOPE,1,-104*FACE_SLOPE), Image.Resampling.BICUBIC)
    a,b=division(strip,[(91,0),(59,63),(47,143),(54,height)],2)
    b,c=division(b,[(112,0),(148,61),(150,135),(160,height)],2)
    for s,title,part,sign in [("R","右",a,-1),("L","左",c,1),("C","中央",b,0)]:
        r.add("straight"+s,"ぱっつん・"+title,fringe_shadow(part,(446,106-pad//2)),(446,106-pad//2),"head",{"fringe":"straight"},
              (552+sign*30,143),"bang",side=sign,ref="24_Hime_Cut_Front_Bangs")
