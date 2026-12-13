"""Build a self-contained Mio kit from an explicit allowlist of finished files."""

import argparse
import hashlib
from html.parser import HTMLParser
import json
from math import prod
from pathlib import Path
import posixpath
from tempfile import TemporaryDirectory
from urllib.parse import unquote, urlsplit
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile

import cv2
from PIL import Image

from artwork import HERE, WORK, QA, F, active


SAMPLES = {
    "wink": ("16_Expr_Wink", (585, 45, 1335, 645)),
    "heart": ("18_Heart_Hands", (390, 46, 1530, 958)),
    "school": ("19_Torso", (300, 47, 1620, 1103)),
    "twin": ("24_Twin_Tails_Back_Hair", (433, 41, 1488, 885)),
}
FINALS = ("Mio.html", "Mio-live.html", "Mio-demo.mp4", "Mio.psd", "Mio-base.psd", "Mio.png",
          "Mio-off.html", "Mio-off.psd", "Mio-off.png", "Mio-off.json", "Mio-sleeves.mp4", "Mio-wardrobe.mp4")
SHEETS = (
    "registration portrait looks expressions face-grid styles tones legs_poses poses vowels "
    "hands fingers handdetail combinations shoulder-grid face_detail bands showcase studio-offline studio-phone "
    "studio-layers studio-library studio-materials source-trial off-live sleeve-reel wardrobe-reel resident-off"
).split()


def load(name):
    return json.loads((WORK/name).read_text(encoding="utf-8"))


def guide():
    """Make preview crops from the same switch combinations as the trial links."""
    spec = load("rig.json")
    records = {r["id"]: r["preview"] for r in load("source/catalog.json")}
    for name, (uid, rect) in SAMPLES.items():
        preview = records[uid]
        choice = spec["defaults"] | spec["scene"]
        for group in ("expressions", "outfits"):
            if group in preview:
                choice.update(spec[group][preview[group]]["set"])
        choice.update(preview["choice"])
        canvas = Image.new("RGBA", (spec["width"], spec["height"]))
        for part in spec["parts"]:
            if active(part, choice):
                with Image.open(WORK/"parts"/(part["id"]+".png")) as layer:
                    canvas.alpha_composite(layer, (part["x"], part["y"]))
        canvas.crop(rect).convert("RGB").resize((700, 560), F).save(
            QA/(name+".webp"), quality=95, method=5)
    cap = cv2.VideoCapture(str(WORK/"output/Mio-demo.mp4"))
    cap.set(cv2.CAP_PROP_POS_FRAMES, 150)
    ok, frame = cap.read()
    cap.release()
    if not ok:
        raise ValueError("Missing demonstration frame")
    Image.fromarray(cv2.cvtColor(frame, cv2.COLOR_BGR2RGB)).resize((828, 1104), F).save(
        QA/"movie.webp", quality=94, method=5)
    for src, dst in (("guide.html", "index.html"), ("USAGE.md", "README.md")):
        (WORK/dst).write_bytes((HERE/src).read_bytes())


def inventory(comparisons=False):
    spec = load("rig.json")
    files = ["index.html", "README.md", "rig.json", "parts.tsv"]
    files.extend("output/"+f for f in FINALS)
    files.extend("parts/"+p["id"]+".png" for p in spec["parts"])
    files.extend(["source/index.html", "source/catalog.json", "source/catalog.tsv"])
    files.extend("source/"+r["path"] for r in load("source/catalog.json"))
    files.extend("qa/"+name+".png" for name in SHEETS)
    if comparisons:
        files.extend("qa/"+name+".png" for name in ("sleeve-fit","sleeve-detail","sleeve-other",
                                                   "tailoring","wrist-match","skin-match"))
        if (QA/"face-alignment.png").is_file():
            files.append("qa/face-alignment.png")
    files.extend("qa/"+name+".webp" for name in SAMPLES)
    files.extend(["qa/qa.json", "qa/face-checks.json", "qa/demo.json", "qa/sleeve-reel.json", "qa/wardrobe-reel.json", "qa/movie.webp"])
    if len(set(files)) != len(files):
        raise ValueError("Duplicate archive member")
    for name in files:
        path = WORK/name
        if not path.is_file() or not path.resolve().is_relative_to(WORK) or path.is_symlink():
            raise ValueError(name)
    return files


class LocalLinks(HTMLParser):
    def __init__(self, page, files):
        super().__init__()
        self.page = page
        self.files = set(files)
        self.anchors = set()
        self.requests = set()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key == "id":
                self.anchors.add(value)
            if key not in ("src", "href", "poster") or not value:
                continue
            url = urlsplit(value)
            if url.scheme or url.netloc:
                raise ValueError(f"External reference in {self.page}")
            if not url.path:
                self.requests.add(url.fragment)
                continue
            dest = posixpath.normpath(posixpath.join(posixpath.dirname(self.page), unquote(url.path)))
            if dest not in self.files:
                raise ValueError(f"Missing link {self.page} -> {dest}")

    def check(self):
        self.feed((WORK/self.page).read_text())
        self.close()
        if self.requests - self.anchors:
            raise ValueError(self.requests - self.anchors)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def build(comparisons=False):
    files = inventory(comparisons)
    report = load("qa/qa.json")
    if (report["gaps"] or report["open_sockets"] or report["sleeve_leaks"]
            or report["layers"] != 1191 or report["identical_web_textures"] != report["layers"]
            or report["mouth_shapes"] != 12 or report["eye_pairs"] != 49
            or report["min_brow_lash_gap_px"] < 4 or report["eyewear_offsets"] != 35
            or report["off_cuff_cases"] != 168 or report["alternate_sleeve_cases"] != 98
            or report["other_cuff_cases"] != 98 or report["inner_wrist_cases"] != 96
            or report["skin_pairs"] != 336 or report["skin_max_channel"] > 9):
        raise ValueError("Unexpected verification report")
    face = load("qa/face-checks.json")
    switches = ("eyeR","eyeL","iris","brow","mouth","blush","skin","glasses","chain","fringe")
    options = load("rig.json")["options"]
    counts = {key:len(options[key]) for key in switches}
    if face["switches"] != counts or face["frames"] != prod(counts.values()):
        raise ValueError("Incomplete face combination check")
    if load("qa/demo.json")["size"] != (WORK/"output/Mio-demo.mp4").stat().st_size:
        raise ValueError("Verify the current video before packing")
    reel = load("qa/sleeve-reel.json")
    if reel["size"] != (WORK/"output/Mio-sleeves.mp4").stat().st_size or reel["frames"] != 240:
        raise ValueError("Verify the sleeve video before packing")
    wardrobe = load("qa/wardrobe-reel.json")
    if wardrobe["size"] != (WORK/"output/Mio-wardrobe.mp4").stat().st_size or wardrobe["frames"] != 480:
        raise ValueError("Verify the wardrobe video before packing")
    checksums = {name: digest(WORK/name) for name in files}
    manifest = WORK/"SHA256SUMS"
    manifest.write_text("".join(f"{value}  {name}\n" for name, value in checksums.items()))
    checksums[manifest.name] = digest(manifest)
    for page in ("index.html", "source/index.html"):
        LocalLinks(page, checksums).check()
    destination = WORK/"Mio-Rig.zip"
    with TemporaryDirectory(dir=WORK) as directory:
        candidate = Path(directory)/destination.name
        with ZipFile(candidate, "w") as archive:
            for path in checksums:
                mode = ZIP_STORED if path.endswith((".png", ".webp", ".mp4")) else ZIP_DEFLATED
                archive.write(WORK/path, "Mio/"+path, compress_type=mode, compresslevel=5)
        with ZipFile(candidate) as archive:
            if archive.namelist() != ["Mio/"+name for name in checksums]:
                raise ValueError("Archive contents do not match the allowlist")
            # Reading to EOF also checks CRC-32. Verify SHA-256 on every member.
            for name, sha in checksums.items():
                with archive.open("Mio/"+name) as member:
                    if hashlib.file_digest(member, "sha256").hexdigest() != sha:
                        raise ValueError(f"Archive content changed: {name}")
        candidate.replace(destination)
    print(json.dumps(dict(files=len(checksums), bytes=destination.stat().st_size,
                          sha256=digest(destination), verified=True), indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--guide-only", action="store_true")
    parser.add_argument("--comparisons", action="store_true", help="Include the sleeve, complexion and available face comparison sheets")
    args = parser.parse_args()
    guide()
    if not args.guide_only:
        build(args.comparisons)
