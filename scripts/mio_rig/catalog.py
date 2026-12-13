"""Build the original-art reference archive. Never write to the supplied ZIP."""

import argparse
import csv
from hashlib import sha256
from html import escape
from io import BytesIO
import json
from pathlib import Path
from zipfile import ZipFile

from PIL import Image
from psd_tools import PSDImage

from bindings import TABS, binding

SOURCE = Path(__file__).resolve().parents[2] / "artifacts/mio-rig/source"
PREFIX = "mio_parts_set/"
PSD = "psd/Mio_Live2D_full.psd"


def extract(archive, root):
    """Join PNGs to PSD names and retain the exact alpha crop of PSD-only layers."""
    pngs = {}
    for path in archive.namelist():
        if not path.startswith(PREFIX) or not path.endswith(".png"):
            continue
        rel = path.removeprefix(PREFIX)
        parts = rel.split("/")
        if ".." in parts or not ((len(parts) == 2 and parts[0] == "parts_base")
                                 or (len(parts) == 3 and parts[0] == "parts_variants")):
            raise ValueError(path)
        key = (str(Path(rel).parent), Path(rel).stem.replace(" ", "_"))
        if key in pngs:
            raise ValueError(f"Duplicate PNG {path}")
        pngs[key] = rel
    if len(pngs) != 123:
        raise ValueError("Expected 123 original PNGs")
    document = PSDImage.open(BytesIO(archive.read(PREFIX + PSD)))
    for group in document:
        n = int(group.name[:2])
        folder = "parts_base" if n < 6 else f"parts_variants/{group.name}"
        for layer in group:
            name = layer.name.replace(" ", "_")
            location = dict(group=group.name, layer=layer.name)
            if n in (6, 7):
                image = layer.topil()
                bounds = image.getchannel("A").getbbox()
                location["alpha_crop"] = list(bounds)
                location["layer_offset"] = [layer.left, layer.top]
                buffer = BytesIO()
                image.crop(bounds).save(buffer, format="PNG")
                data = buffer.getvalue()
                origin = PSD
                rel = f"{folder}/{name}.png"
            else:
                rel = origin = pngs.pop((folder, name))
                data = archive.read(PREFIX + origin)
            target = root / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            if not target.exists() or target.read_bytes() != data:
                target.write_bytes(data)
            with Image.open(BytesIO(data)) as image:
                if image.mode != "RGBA":
                    raise ValueError(f"Expected RGBA for {rel}")
                histogram = image.getchannel("A").histogram()
                yield dict(id=f"{n:02}_{name}", path=rel, origin=PREFIX + origin,
                           psd=location, width=image.width, height=image.height, mode=image.mode,
                           clear_fraction=round(histogram[0] / sum(histogram), 7),
                           sha256=sha256(data).hexdigest())
    if pngs:
        raise ValueError(f"Unmatched files: {list(pngs.values())}")


# Each group is associated with one reference-sheet role. The part slot
# below is independent of the group so interchangeable artwork can be found.
GROUPS = [
    ("基本", "光輪", "頭の背後に置く装飾"),
    ("基本", "後ろ髪", "首・胴体の背後に置く左右の髪束"),
    ("基本", "胴体と衣装", "上衣・下衣・腕・袖の基準パーツ"),
    ("基本", "顔", "輪郭と眉・両目・口の基準パーツ"),
    ("基本", "前髪と耳", "顔に重ねる髪と左右の耳"),
    ("基本", "装飾", "眼鏡・首飾り・髪飾り・結晶"),
    ("表情・口形", "表情｜標準", "目と眉、口の形を確認できる顔全体の原画"),
    ("表情・口形", "口形", "閉口と母音5種。原画には鼻先・顎・首を含む"),
    ("肌", "冬色", "顔・腕・胴体の明るい肌色"),
    ("肌", "日焼け", "顔・腕・胴体の小麦色の肌"),
    ("肌", "褐色", "顔・腕・胴体の濃い肌色"),
    ("装飾", "アクセサリー", "耳・首・髪の装飾と結晶の色違い"),
    ("衣装・体型", "藍の巫女装束", "上衣・スカート・両袖のセット"),
    ("衣装・体型", "紅の巫女装束", "上衣・スカート・両袖のセット"),
    ("衣装・体型", "夏衣", "白と水色の夏装束とレッグウェア"),
    ("衣装・体型", "上衣のシルエット", "同じ衣装の体型差分"),
    ("表情・口形", "表情｜日焼け", "小麦色の肌に合わせた顔全体の原画"),
    ("表情・口形", "表情｜褐色", "褐色の肌に合わせた顔全体の原画"),
    ("ポーズ", "腕と手", "左右それぞれ5ポーズと両手ハート。袖を含む"),
    ("衣装・体型", "制服", "上衣・スカート・両袖のセット"),
    ("衣装・体型", "ストリート", "上衣・ボトム・両袖・レッグウェア"),
    ("衣装・体型", "襟と袖", "襟ぐりの形違いと袖なしの腕"),
    ("ポーズ", "脚", "腰から靴まで。下衣を含む5ポーズ"),
    ("背景・小物", "舞台と持ち物", "背景・演出素材と手に持つ小物"),
    ("髪型", "ヘアスタイル", "前髪と後ろ髪を対で収録した5種類"),
]

LABELS = {
    "Halo_Ring": "光輪", "Torso": "上衣", "Skirt": "スカート", "Bottom": "ボトム",
    "Legwear": "レッグウェア", "Face_Base": "顔の土台", "Eyebrows": "眉",
    "Mouth": "口", "Front_Bangs": "前髪", "Choker": "チョーカー",
    "Hairpin": "髪飾り", "Crystal": "浮遊結晶", "Glasses": "眼鏡",
    "Cyan_Gem_Drop_Earrings": "雫のイヤリング", "Silver_Triple_Piercings": "銀の三連ピアス",
    "Sakura_Earrings": "桜のイヤリング", "Black_Ribbon_Earrings": "黒リボンのイヤリング",
    "Choker_White": "白のチョーカー", "Choker_Red": "赤のチョーカー",
    "Hairpin_Gold": "金の髪飾り", "Hairpin_Red": "赤の髪飾り",
    "Crystal_Cyan": "水色の結晶", "Crystal_Pink": "桜色の結晶", "Crystal_Purple": "紫の結晶",
    "Torso_Small": "上衣・小", "Torso_Standard": "上衣・標準", "Torso_Large": "上衣・大",
    "Torso_Off-Shoulder": "オフショルダー", "Torso_Swim": "水着",
    "Expr_Default": "通常", "Expr_Jito": "ジト目", "Expr_Smile": "笑顔",
    "Expr_Wink": "ウィンク", "Expr_Surprised": "驚き", "Expr_Sleepy": "眠そう",
    "Mouth_Closed": "閉じた口", "Mouth_A": "あ", "Mouth_I": "い",
    "Mouth_U": "う", "Mouth_E": "え", "Mouth_O": "お",
    "Heart_Hands": "両手ハート", "Standing": "直立", "Crossed": "脚を交差",
    "Walking": "歩行", "Leg_Up": "片脚を上げる", "Sitting": "座り",
    "Backdrop_Ring": "背面の光輪", "Crystal_Cluster": "結晶群",
    "Holo_Panels": "ホログラム", "Grid_Floor": "グリッド床", "Sakura_Petals": "桜の花びら",
    "Tablet": "タブレット", "Book": "本", "Teacup": "湯呑み",
    "Microphone": "マイク", "Folding_Fan": "扇子", "Smartphone": "スマートフォン",
}
SIDES = {"Back_Hair": "後ろ髪", "Arm": "腕", "Bare_Arm": "素腕", "Eye": "目",
         "Cat_Ear": "猫耳", "Sleeve": "袖", "Relaxed_Arm": "下ろした腕",
         "Hand_on_Hip_Arm": "腰に手", "Peace_Sign_Arm": "ピース", "Waving_Arm": "手を振る",
         "Pointing_Arm": "指差し"}
HAIR = {"Default_Long": "ロング", "Twin_Tails": "ツインテール", "Ponytail": "ポニーテール",
        "Short_Bob": "ショートボブ", "Hime_Cut": "姫カット"}


def describe(group, name):
    if name.endswith(("_L", "_R")):
        base, side = name[:-2], name[-1]
        # Some source sprites are mirrored. L/R always means the file suffix.
        label = SIDES[base] + " " + side
        slot = "Arm" if base.endswith("Arm") else base
        return label, f"{slot}_{side}"
    if group == 24:
        style, section = name.rsplit("_", 2)[0], "_".join(name.split("_")[-2:])
        return HAIR[style] + "・" + {"Back_Hair": "後ろ髪", "Front_Bangs": "前髪"}[section], section
    slot = name
    if group == 22:
        slot = "Legs"
    elif group == 23:
        if name == "Backdrop_Ring":
            slot = "Halo_Ring"
        elif name in ("Tablet", "Book", "Teacup", "Microphone", "Folding_Fan", "Smartphone"):
            slot = "Prop"
    elif group in (6, 16, 17):
        slot = "Expression"
    elif name.endswith(("Earrings", "Piercings")):
        slot = "Earrings"
    elif name == "Bottom":
        slot = "Skirt"
    elif name.startswith(("Hairpin_", "Choker_", "Torso_", "Crystal_", "Mouth_")):
        slot = name.split("_")[0]
    return LABELS[name], slot


def catalog(archive, root):
    rows = list(extract(archive, root))
    if len(rows) != 135 or len({r["id"] for r in rows}) != len(rows):
        raise ValueError("Unexpected layer count or duplicate ID")
    for row in rows:
        group = int(row["id"][:2])
        category, title, role = GROUPS[group]
        label, slot = describe(group, row["id"][3:])
        row.update(category=category, title=title, role=role, label=label, slot=slot,
                   preview=binding(row["id"]))
    return rows


def write_metadata(rows, root):
    (root / "catalog.json").write_text(json.dumps(rows, ensure_ascii=False, indent=2) + "\n",
                                       encoding="utf-8")
    fields = ["id", "category", "title", "label", "slot", "role", "path", "origin",
              "width", "height", "mode", "clear_fraction", "sha256"]
    with (root / "catalog.tsv").open("w", encoding="utf-8-sig", newline="") as fp:
        writer = csv.writer(fp, delimiter="\t")
        writer.writerow(fields + ["psd_group", "psd_layer", "psd_alpha_crop", "psd_layer_offset",
                                  "studio_tab", "studio_preview"])
        for row in rows:
            info = row["psd"]
            writer.writerow([row[k] for k in fields] + [info["group"], info["layer"],
                                                        info.get("alpha_crop"), info.get("layer_offset"),
                                                        TABS[row["preview"]["tab"]],
                                                        json.dumps(row["preview"], ensure_ascii=False)])


PAGE = """<!doctype html>
<html lang="ja">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>澪の原画帳</title>
<style>
* { box-sizing:border-box }
body { margin:0; background:#f3f6f9; color:#19263e; font:15px/1.6 -apple-system,"Hiragino Sans",sans-serif; --surface:#283750 }
body[data-bg="paper"] { --surface:#fff }
body[data-bg="grid"] { --surface:repeating-conic-gradient(#aeb8c8 0 25%,#d7dfea 25% 50%) 0 0/22px 22px }
button,input { font:inherit; color:inherit }
button { cursor:pointer; border:none; background:none }
a { color:#285790; text-underline-offset:4px }
:focus-visible { outline:3px solid #ef946b; outline-offset:2px }
header { background:#132744; color:white; overflow:hidden }
.wrap { max-width:1480px; margin:auto; padding-inline:clamp(18px,4vw,60px) }
header .wrap { position:relative; min-height:210px; padding-block:30px }
header img { position:absolute; width:246px; right:8%; top:6px; filter:drop-shadow(0 0 30px #60999550) }
header .ring { width:302px; right:calc(8% - 28px); top:-32px; opacity:.42 }
h1 { font-family:"Hiragino Mincho ProN",serif; font-size:clamp(30px,4vw,48px); margin:0; letter-spacing:.07em }
header p { color:#d5e3f4; margin:6px 0 19px; font-size:14px }
header a { color:#a0e8ed; font-size:14px; margin-right:16px }
main { display:grid; grid-template-columns:190px minmax(0,1fr); gap:36px; padding-block:28px }
nav { align-self:start; position:sticky; top:20px; display:grid; gap:3px }
nav button { text-align:left; display:flex; justify-content:space-between; gap:8px; align-items:center; padding:9px 12px; border-radius:6px; font-weight:600 }
nav button small { font-weight:400; font-variant-numeric:tabular-nums }
button[aria-pressed=true] { color:white; background:#214c70 }
button[aria-pressed=false]:hover { background:#e2eaf2 }
.toolbar, .switch, .summary { display:flex; align-items:center }
.toolbar,.summary { justify-content:space-between; gap:12px; flex-wrap:wrap }
input { border:1px solid #c5d1df; border-radius:7px; padding:8px 12px; width:min(100%,350px) }
.switch { font-size:13px; gap:5px; color:#465771 }
.switch button { padding:6px 10px; border-radius:6px }
.summary { font-size:13px; margin:14px 0; color:#465771 }
#results { font-weight:600 }
#gallery { display:grid; grid-template-columns:repeat(auto-fill,minmax(min(180px,100%),1fr)); gap:20px 14px }
figure { margin:0; min-width:0 }
figure a { text-decoration:none; display:block; color:inherit }
.preview { display:grid; place-items:center; aspect-ratio:1; border-radius:7px; background:var(--surface); border:1px solid #28375019; overflow:hidden }
.preview img { width:90%; height:90%; object-fit:contain; min-width:0; min-height:0 }
figure a:hover .preview { outline:2px solid #549aa3; outline-offset:2px }
.caption { margin-top:9px; font-size:12px; color:#506886 }
.label { font-size:15px; display:block }
.size { display:block; font-size:12px; color:#506886; font-variant-numeric:tabular-nums }
dialog { width:min(920px,94vw); background:#f3f6f9; color:inherit; border:none; border-radius:12px; padding:16px }
dialog::backdrop { background:#0e1c35bf }
dialog article { display:grid; grid-template-columns:1.5fr 1fr; align-items:center; gap:24px }
dialog .preview { aspect-ratio:auto; height:min(600px,72vh) }
dialog .preview img { max-height:67vh; max-width:100% }
dialog .details { min-width:0; overflow-wrap:anywhere; padding:0 10px 0 0; font-size:14px }
h2 { line-height:1.4; margin:.2em 0 }
#file { font-size:12px; color:#546478 }
#close { position:absolute; right:18px; top:16px; font-size:14px; padding:6px 10px }
#try { display:block; width:fit-content; background:#19566d; color:white; text-decoration:none; border-radius:7px; padding:8px 14px; margin-top:17px; font-weight:600 }
#try:hover { background:#103d5f }
#try + small { display:block; margin-top:7px; color:#52607a }
.controls { display:flex; justify-content:space-between; gap:10px; margin-top:22px }
.controls button { border:1px solid #acbfd0; padding:6px 16px; border-radius:6px }
[hidden] { display:none!important }
@media(max-width:920px){
 main { grid-template-columns:minmax(0,1fr); gap:16px; padding-top:16px }
 nav { position:static; display:flex; overflow-x:auto; padding-bottom:6px }
 nav button { white-space:nowrap; padding:7px 10px; font-size:14px }
 header img { right:2%; width:250px }
 header .ring { width:300px; right:calc(2% - 25px) }
}
@media(max-width:650px){
 header img { width:125px; right:0; top:auto; bottom:0 }
 header .ring { width:144px; right:-9px; top:auto; bottom:2px }
 header .wrap { min-height:0; padding-block:16px }
 header p { font-size:12px; margin-bottom:11px; max-width:calc(100% - 115px) }
 header a { font-size:12px; margin-right:10px; display:inline-block }
 @media(max-width:389px){ header a { display:block; width:fit-content } }
 #gallery { grid-template-columns:repeat(2,minmax(0,1fr)); gap:15px 10px }
 input { width:100% }
 dialog article { grid-template-columns:minmax(0,1fr); gap:12px }
 dialog .preview { height:34vh }
 dialog .preview img { max-height:32vh }
 dialog .details { padding:0 }
 #close { position:static; display:block; margin-left:auto }
}
</style>
<body data-bg="night">
<header><div class="wrap">
<img class="ring" alt="" src="parts_variants/23_Background_Props/Backdrop_Ring.png">
<img alt="" src="parts_variants/06_Expressions/Expr_Default.png">
<h1>澪の原画帳</h1>
<p>全25組の原画。PNG 123点と、PSDから取り出した表情・口形12点。</p>
<a href="catalog.tsv" download>一覧を保存（TSV）</a><a href="catalog.json" download>出典と寸法（JSON）</a>
</div></header>
<main class="wrap">
<nav aria-label="分類">@FILTERS@</nav>
<section aria-label="原画一覧">
<div class="toolbar">
<input type="search" aria-label="原画を検索" placeholder="名前・分類・ファイル名で検索">
<div class="switch" role="group" aria-label="透過の確認用背景">背景
<button data-bg="night" aria-pressed="true">紺</button>
<button data-bg="paper" aria-pressed="false">白</button>
<button data-bg="grid" aria-pressed="false">市松</button>
</div>
</div>
<div class="summary"><span id="results" aria-live="polite">135点</span><span>番号はPSDのグループ、L・Rは元のファイル表記です。</span></div>
<div id="gallery">@GALLERY@</div>
<p id="empty" hidden>一致する原画がありません。分類や検索語を変えてみてください。</p>
</section>
</main>
<dialog aria-labelledby="title">
<button id="close">閉じる ×</button>
<article><div class="preview"><img id="large" alt=""></div>
<div class="details"><span class="caption" id="group"></span>
<h2 id="title"></h2><p id="role"></p><p id="size"></p><p id="file"></p>
<a target="_blank" rel="noopener" id="original">原寸のPNGを開く ↗</a>
<a target="_blank" rel="noopener" id="try">対応する差分を試す ↗</a>
<small>動画版に合わせて組み直したパーツをスタジオで表示します。試着中は下書きを上書きしません。</small>
<div class="controls"><button id="prev">← 前へ</button><button id="next">次へ →</button></div></div>
</article></dialog>
<script>
const one = selector => document.querySelector(selector);
const cards = Array.from(document.querySelectorAll('figure'));
const dialog = one('dialog');
let shown = cards, category = '', current = 0;
function refresh() {
  const term = one('input').value.trim().toLowerCase();
  shown = cards.filter(card => {
    card.hidden = (category && category !== card.dataset.category) ||
                  !(card.textContent + ' ' + card.dataset.search).toLowerCase().includes(term);
    return !card.hidden;
  });
  one('#results').textContent = (category || 'すべて') + '　' + shown.length + '点';
  one('#empty').hidden = shown.length !== 0;
}
function choose(button) {
  button.parentElement.querySelectorAll('button').forEach(b => b.setAttribute('aria-pressed', b === button));
}
one('input').oninput = refresh;
document.querySelectorAll('nav button').forEach(b => b.onclick = () => {
  category = b.dataset.category;
  choose(b);
  refresh();
  if (scrollY > one('header').offsetHeight) one('main').scrollIntoView();
});
document.querySelectorAll('.switch button').forEach(b => b.onclick = () => {
  document.body.dataset.bg = b.dataset.bg;
  choose(b);
});
function display(i) {
  current = (i + shown.length) % shown.length;
  const card = shown[current], info = card.dataset;
  const link = card.querySelector('a').getAttribute('href');
  one('#large').src = link;
  one('#original').href = link;
  one('#try').href = '../output/Mio.html#try=' + encodeURIComponent(info.id);
  one('#try').textContent = 'スタジオの「' + info.tab + '」で試す ↗';
  one('#group').textContent = card.querySelector('.caption').textContent;
  one('#title').textContent = card.querySelector('.label').textContent;
  one('#role').textContent = info.role;
  one('#size').textContent = card.querySelector('.size').textContent + ' ／ 完全透明 ' + info.clear;
  one('#file').textContent = info.origin + '　' + link;
}
cards.forEach(card => card.querySelector('a').onclick = e => {
  if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || !dialog.showModal) return;
  e.preventDefault();
  display(shown.indexOf(card));
  dialog.showModal();
});
one('#close').onclick = () => dialog.close();
one('#prev').onclick = () => display(current - 1);
one('#next').onclick = () => display(current + 1);
dialog.onkeydown = e => {
  if (e.key === 'ArrowLeft') display(current - 1);
  if (e.key === 'ArrowRight') display(current + 1);
};
refresh();
</script>
</body></html>"""


def write_html(rows, root):
    filters = []
    categories = list(dict.fromkeys(r["category"] for r in rows))
    for category in [""] + categories:
        count = sum(1 for row in rows if not category or row["category"] == category)
        pressed = "false" if category else "true"
        filters.append(f'<button data-category="{category}" aria-pressed="{pressed}">'
                       f'{category or "すべて"}<small>{count}</small></button>')
    cards = []
    for r in rows:
        path = escape(r["path"])
        origin = "PSDから抽出" if r["origin"].endswith(".psd") else "元のPNG"
        tab = TABS[r["preview"]["tab"]]
        search = escape(" ".join([r["id"], r["path"], r["category"], r["role"], r["slot"], origin, tab]))
        cards.append(f'''<figure data-id="{r["id"]}" data-tab="{tab}" data-category="{r["category"]}" data-search="{search}"
            data-role="{r["role"]}" data-origin="{origin}" data-clear="{r["clear_fraction"]:.2%}">
            <a href="{path}"><div class="preview"><img src="{path}" alt="" loading="lazy"></div>
            <div class="caption">{r["id"][:2]}　{r["title"]}</div>
            <strong class="label">{r["label"]}</strong>
            <span class="size">{r["width"]} × {r["height"]} px　RGBA</span></a></figure>''')
    html = PAGE.replace("@FILTERS@", "\n".join(filters)).replace("@GALLERY@", "\n".join(cards))
    (root / "index.html").write_text(html, encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("zip", type=Path)
    parser.add_argument("--out", type=Path, default=SOURCE)
    args = parser.parse_args()
    with ZipFile(args.zip) as archive:
        rows = catalog(archive, args.out)
    write_metadata(rows, args.out)
    write_html(rows, args.out)
    print(f"{len(rows)} images / {len(GROUPS)} groups in {args.out}")
