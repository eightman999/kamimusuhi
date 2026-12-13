"""Small native-resolution QA sheets for the commissioned, registered parts."""
from PIL import Image, ImageDraw

from artwork import QA, DX, DY, Rig, joints


def board(r, name, choices, rect, cols, scale=1, background="#395070", hide=()):
    x0,y0,x1,y1 = rect
    w,h=round((x1-x0)*scale),round((y1-y0)*scale)
    sheet=Image.new("RGB",(w*cols,(h+23)*((len(choices)+cols-1)//cols)),background)
    d=ImageDraw.Draw(sheet)
    for i,(title,state) in enumerate(choices):
        im=r.compose(state,hide).crop((x0+DX,y0+DY,x1+DX,y1+DY))
        im=im.resize((w,h),Image.Resampling.LANCZOS)
        x=i%cols*w
        y=i//cols*(h+23)
        sheet.paste(im,(x,y+23),im)
        d.rectangle((x,y,x+w-1,y+22),fill="#13233d")
        d.text((x+9,y+5),title,fill="white")
    sheet.save(QA/(name+".png"))


def faces(r):
    from options import EYE, EXPRESSIONS, OPTIONS
    # Use the actual preset bindings, including asymmetric expressions.
    presets=[(key.title(),expr["set"]) for key,expr in EXPRESSIONS.items()]
    presets.extend([
        ("Gold / wink",EXPRESSIONS["wink"]["set"] | dict(glasses="gold",chain="yes",skin="tan")),
        ("Visor / thinking",EXPRESSIONS["thinking"]["set"] | dict(glasses="visor",skin="deep")),
        ("Straight / surprised",EXPRESSIONS["surprised"]["set"] | dict(glasses="none",fringe="straight",skin="winter"))])
    board(r,"expressions",presets,(352,62,759,495),4,.84)
    pairs=[]
    for row,right in enumerate(EYE):
        for col,left in enumerate(EYE):
            state=dict(eyeR=right,eyeL=left)
            for key,step in [("mouth",7),("brow",1),("skin",3),("iris",2),("fringe",1),("glasses",2)]:
                values=list(OPTIONS[key])
                state[key]=values[(row*step+col)%len(values)]
            pairs.append((right+" / "+left,state))
    board(r,"face-grid",pairs,(411,233,697,462),7,.85)
    board(r,"face_detail",[(e,dict(eyeR=e,eyeL=e,mouth=m,skin=s)) for e,m,s in [
        ("open","smile","normal"),("closed","closed","tan"),("happy","laugh","deep"),
        ("wide","surprised","winter"),("jito","jito","normal"),("sleepy","sleepy","tan"),
        ("wink","wink","normal"),("open","a","deep"),("open","i","tan")]],
        (410,241,710,466),3,1.5)
    board(r,"vowels",[(m,dict(mouth=m)) for m in ["closed","a","i","u","e","o"]],
          (510,371,610,437),3,3)


if __name__=="__main__":
    from face import face
    r=Rig()
    joints(r)
    face(r)
    faces(r)
