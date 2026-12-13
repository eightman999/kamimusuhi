"""Write the placed Mio sprite stack as an editable, transparent Photoshop file.

Usage: python scripts/mio_rig/export_psd.py artifacts/mio-rig/rig.json output/Mio.psd
Requires Pillow and psd-tools 1.28.0. The manifest lists parts from back to front.
"""

import argparse
from itertools import groupby
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from PIL import Image, ImageChops
from psd_tools import PSDImage
from psd_tools.api.layers import Group
from psd_tools.constants import Compression


def _groups(parts, visible_only):
    # A repeated group after another one must never move across the intervening layers.
    counts = {}
    selected = (p for p in parts if not visible_only or p["visible"])
    for name, run in groupby(selected, key=lambda p: p["group"]):
        counts[name] = counts.get(name, 0) + 1
        suffix = "" if counts[name] == 1 else f"__{counts[name]}"
        yield name + suffix, list(run)


def _name(part):
    return f'{part["id"]}  {part["label"]}' if part.get("label") else part["id"]


def _source(folder, part):
    path = folder / (part["id"] + ".png")
    image = Image.open(path, formats=["PNG"])
    if image.mode != "RGBA" or image.size != (part["w"], part["h"]):
        image.close()
        raise ValueError(f"{path}: expected original RGBA {part['w']}x{part['h']}")
    return image


def _white(image):
    rgb = Image.new("RGB", image.size, "white")
    rgb.paste(image, mask=image.getchannel("A"))
    return rgb


def _write(path, size, folder, groups):
    psd = PSDImage.new("RGBA", size, color=(0, 0, 0, 0), compression=Compression.RLE)
    preview = Image.new("RGBA", size)
    for name, parts in groups:
        group = Group.new(psd, name.split("  ")[0], open_folder=False)
        group.name = name
        group._record.name = name.split("  ")[0]
        for part in parts:
            with _source(folder, part) as sprite:
                layer = group.create_pixel_layer(
                    sprite, name=part["id"], left=part["x"], top=part["y"],
                    compression=Compression.RLE,
                )
                # Keep the ID accessible even to readers ignoring Unicode layer names.
                layer.name = _name(part)
                layer._record.name = part["id"]
                layer.visible = part["visible"]
                if layer.visible:
                    preview.alpha_composite(sprite, (part["x"], part["y"]))

    # PSDImage.save() in psd-tools 1.28 composites a newly created document on
    # an opaque backdrop. Store the merged RGB over white and the actual alpha
    # separately, per the PSD convention. Pixel layers retain straight RGBA.
    record = psd._record
    if record.layer_and_mask_information.layer_info.layer_count >= 0:
        raise ValueError("PSD header does not mark the merged transparency channel")
    planes = [band.tobytes() for band in _white(preview).split()]
    planes.append(preview.getchannel("A").tobytes())
    record.image_data.set_data(planes, record.header)
    with path.open("wb") as stream:
        record.write(stream)


def _verify(path, size, folder, groups):
    psd = PSDImage.open(path)
    if psd.size != size or psd.depth != 8 or psd.channels != 4:
        raise ValueError("Unexpected PSD dimensions, depth, or channel count")
    composed = Image.new("RGBA", size)
    for group, (name, parts) in zip(psd, groups, strict=True):
        if not group.is_group() or group.name != name or not group.visible:
            raise ValueError(f"Unexpected group at {name}")
        for layer, part in zip(group, parts, strict=True):
            if (layer.name != _name(part) or layer.offset != (part["x"], part["y"])
                    or layer.visible != part["visible"] or layer.opacity != 255
                    or layer.has_mask() or layer.is_group()):
                raise ValueError(f"Incorrect layer metadata for {part['id']}")
            restored = layer.topil(apply_icc=False)
            with _source(folder, part) as sprite:
                if (restored is None or restored.mode != "RGBA" or restored.size != sprite.size
                        or restored.tobytes() != sprite.tobytes()):
                    raise ValueError(f"RGBA channels changed for {part['id']}")
            if layer.visible:
                composed.alpha_composite(restored, layer.offset)

    merged = psd.topil(apply_icc=False)
    if merged is None or merged.mode != "RGBA" or merged.getchannel("A") != composed.getchannel("A"):
        raise ValueError("PSD preview transparency does not match the visible layers")
    # Unmatting the merged RGB on read loses at most one level over white.
    error = ImageChops.difference(_white(merged), _white(composed))
    if max(high for low, high in error.getextrema()) > 1:
        raise ValueError("PSD preview RGB does not match the visible layers")


def export_psd(manifest, output, visible_only=False):
    manifest, output = Path(manifest), Path(output)
    spec = json.loads(manifest.read_text(encoding="utf-8"))
    size = spec["width"], spec["height"]
    parts = spec["parts"]
    seen = set()
    for part in parts:
        key = part["id"]
        if (not key or not key.isascii() or "/" in key or "\\" in key or key in seen
                or not isinstance(part["visible"], bool)):
            raise ValueError(f"Invalid rig part: {key!r}")
        seen.add(key)
    labels = spec.get("groups", {})
    groups = [(name + ("  " + labels[name] if name in labels else ""), run)
              for name, run in _groups(parts, visible_only)]
    if not groups or output.suffix.lower() != ".psd":
        raise ValueError("Expected a nonempty layer selection and a .psd output")
    folder = manifest.parent / "parts"
    output.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=output.parent) as tmp:
        candidate = Path(tmp) / output.name
        _write(candidate, size, folder, groups)
        _verify(candidate, size, folder, groups)
        candidate.replace(output)
    return dict(path=str(output), size=size, groups=len(groups),
                layers=sum(len(run) for _, run in groups),
                visible=sum(p["visible"] for p in parts), verified=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--visible-only", action="store_true",
                        help="Exclude hidden variants from the PSD")
    args = parser.parse_args()
    print(json.dumps(export_psd(args.manifest, args.output, args.visible_only), ensure_ascii=False))
