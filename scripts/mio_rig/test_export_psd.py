"""Round-trip tests for the editable PSD and its embedded merged image."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from PIL import Image
from psd_tools import PSDImage

if __package__:
    from .export_psd import export_psd
else:
    from export_psd import export_psd


class ExportTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.spec = root / "rig.json"
        self.output = root / "output" / "Mio.psd"
        self.sprites = root / "parts"
        self.sprites.mkdir()
        parts = []
        for key, group, visible, x, y, color in [
            ("back", "hair", True, -1, -2, (30, 80, 129, 255)),
            ("face", "head", True, 2, 1, (255, 102, 93, 137)),
            ("eye", "head", False, 2, 2, (0, 0, 255, 255)),
            ("fringe", "hair", True, 5, 4, (29, 67, 225, 32)),
        ]:
            sprite = Image.new("RGBA", (6, 6), color)
            sprite.putpixel((2, 3), (34, 231, 125, 0))
            sprite.save(self.sprites / f"{key}.png")
            parts.append(dict(id=key, label="澪・試験", group=group, visible=visible,
                              x=x, y=y, w=6, h=6))
        self.spec.write_text(json.dumps(dict(width=10, height=8, parts=parts)))

    def test_groups_layers_and_alpha(self):
        info = export_psd(self.spec, self.output)
        self.assertEqual((info["layers"], info["visible"]), (4, 3))
        doc = PSDImage.open(self.output)
        self.assertEqual([g.name for g in doc], ["hair", "head", "hair__2"])
        self.assertEqual(doc[1][0].name, "face  澪・試験")
        self.assertFalse(doc[1][1].visible)
        self.assertEqual(doc[0][0].offset, (-1, -2))
        self.assertEqual(doc[1][0].topil().getpixel((2, 3)), (34, 231, 125, 0))
        merged = doc.topil()
        self.assertEqual(merged.getpixel((9, 0))[3], 0)
        self.assertEqual(merged.getpixel((9, 7))[3], 32)
        self.assertEqual(merged.getpixel((2, 2)), (151, 92, 110, 255))

    def test_visible_only(self):
        info = export_psd(self.spec, self.output, visible_only=True)
        self.assertEqual(info["layers"], 3)
        doc = PSDImage.open(self.output)
        self.assertEqual([layer.name.split()[0] for g in doc for layer in g],
                         ["back", "face", "fringe"])

    def test_bad_input_leaves_previous_output(self):
        self.output.parent.mkdir()
        self.output.write_bytes(b"previous")
        Image.new("RGB", (6, 6)).save(self.sprites / "face.png")
        with self.assertRaisesRegex(ValueError, "RGBA"):
            export_psd(self.spec, self.output)
        self.assertEqual(self.output.read_bytes(), b"previous")


if __name__ == "__main__":
    unittest.main()
