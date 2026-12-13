"""Machine-readable part switches and preset bindings shared by offline and embedded players."""
from artwork import DEFAULT, STAGE, SKIN, GARMENT
from hair import STYLES
from arms import POSITIONS


def expression(title,eye="open",mouth="smile",brow="natural",blush="no",other=None):
    return dict(label=title,set=dict(eyeR=eye,eyeL=other or eye,mouth=mouth,brow=brow,blush=blush))


EXPRESSIONS = dict(
    neutral=expression("通常"),
    happy=expression("笑顔","happy","laugh",blush="yes"),
    wink=expression("ウィンク","wink","wink",other="open"),
    jitome=expression("ジト目","jito","jito"),
    sleepy=expression("寝ぼけ","sleepy","sleepy","sad"),
    surprised=expression("驚き","wide","surprised","up"),
    smile=expression("微笑","open","i"),
    blush=expression("照れ","open","smile","sad","yes"),
    thinking=expression("思案","jito","closed","sad",other="open"),
    angry=expression("怒り","jito","jito","frown","yes"),
    sad=expression("悲しみ","open","jito","sad"),
    alert=expression("警戒","wide","closed","frown"),
    closed=expression("閉じ目","closed","closed"),
)

ON={"yes":"あり","no":"なし"}
EYE={"open":"通常","wide":"大きく","jito":"ジト目","sleepy":"眠い",
     "closed":"閉じる","happy":"笑う","wink":"ウィンク"}
OPTIONS=dict(
    skin=SKIN, hair=STYLES, fringe={"sweep":"流し前髪","straight":"ぱっつん"},
    top=GARMENT, bottom={k:v for k,v in GARMENT.items() if k!="off"},
    sleeve={"black":"墨の振袖","indigo":"藍の振袖","crimson":"紅の振袖","bare":"追加袖なし",
            "summer":"夏衣","school":"制服","street":"ストリート","gothic":"ゴシック"},
    fit={"slim":"小さめ","normal":"標準","full":"大きめ"},
    leg={"stand":"立つ","cross":"脚を交差","walk":"歩く","up":"片脚上げ","sit":"座る"},
    tights={"none":"なし","white":"白","black":"黒"},
    armR=POSITIONS,armL=POSITIONS,
    glasses={"none":"なし","silver":"銀縁","gold":"金縁","visor":"バイザー"},
    pin={"none":"なし","silver":"銀","gold":"金","red":"紅"},
    clip={"none":"なし","double":"二連","cross":"クロス","moon":"三日月","bow":"リボン"},
    choker={"none":"なし","black":"黒","red":"赤","white":"白"},
    ears=ON,earrings={"none":"なし","gem":"水晶","ribbon":"リボン","sakura":"桜"},
    cuff=ON,chain=ON,eyeR=EYE,eyeL=EYE,
    brow={"natural":"通常","up":"上げる","sad":"困り","frown":"怒り"},
    mouth={"smile":"微笑","closed":"閉じ口","a":"あ","i":"い","u":"う","e":"え","o":"お",
           "laugh":"笑顔","jito":"不満","sleepy":"寝ぼけ","surprised":"驚き","wink":"片笑い"},
    blush=ON,iris={"mio":"水色・紅","blue":"銀青"},
    scene={"none":"透明","lake":"夕暮れの湖"},halo={"none":"なし","ring":"水晶","tech":"星環"},
    fx={"none":"なし","cyan":"水色","pink":"桜色","purple":"紫"},petals=ON,
    prop={"none":"なし","book":"本","fan":"扇子","mic":"マイク","phone":"スマホ","tablet":"タブレット","tea":"湯呑み"},
    grid=ON,panels=ON,ore=ON,ofuda=ON,
)


def outfit(k):
    return dict(top=k,bottom="miko" if k=="off" else k,
        sleeve={"miko":"black","off":"bare","aqua":"bare"}.get(k,k),
        choker="none" if k in ("summer","gothic","aqua","street","school") else "black")


OUTFITS={k:dict(label=v,set=outfit(k)) for k,v in GARMENT.items()}
LOOKS={
    "mio":dict(label="夕暮れの澪",set=STAGE),
    "school":dict(label="放課後",set=outfit("school")|dict(armR="wave",armL="hip",hair="pony",
              tights="black",leg="cross",pin="none",clip="double",earrings="sakura",glasses="gold")|
              EXPRESSIONS["wink"]["set"]|STAGE),
    "lunar":dict(label="月夜",set=outfit("gothic")|dict(armR="heart",armL="heart",hair="hime",
              fringe="straight",skin="winter",tights="black",clip="moon",pin="none",earrings="ribbon",
              glasses="none",leg="stand",halo="tech",fx="purple",scene="lake")|EXPRESSIONS["happy"]["set"]),
    "neon":dict(label="街歩き",set=outfit("street")|dict(armR="hip",armL="peace",hair="twin",
              leg="up",tights="black",skin="deep",pin="none",clip="cross",glasses="visor",cuff="yes",
              grid="yes",halo="tech",panels="yes",fx="cyan",scene="lake")),
    "sea":dict(label="水辺",set=outfit("summer")|dict(armR="peace",armL="down",hair="bob",
              skin="tan",leg="walk",pin="none",clip="moon",earrings="gem",glasses="none",
              iris="blue",blush="yes",scene="lake",fx="pink",petals="yes")),
}


def controls():
    assert OPTIONS.keys()==DEFAULT.keys()
    for name,value in DEFAULT.items():
        assert value in OPTIONS[name]
    return dict(options=OPTIONS,expressions=EXPRESSIONS,outfits=OUTFITS,looks=LOOKS)
