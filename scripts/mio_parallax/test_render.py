"""Run with python -m unittest discover -s scripts/mio_parallax."""

import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest

import numpy as np
from PIL import Image

if __package__:
    from .render import Scene, encode, transform
else:
    from render import Scene, encode, transform


class RenderTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        Image.new("RGB", (32, 24), (40, 80, 120)).save(self.root / "sky.png")
        Image.new("RGBA", (8, 8), (200, 40, 20, 128)).save(self.root / "mio.png")
        self.sky = {"file": "sky.png", "z": 2500}
        self.mio = {"file": "mio.png", "z": 1000}
        self.cfg = dict(width=32, height=24, fps=8, seconds=1, base_zoom=1.,
                        layers=[self.mio, self.sky])

    def scene(self):
        path = self.root / "scene.json"
        path.write_text(json.dumps(self.cfg))
        return Scene(path, cpu=True)

    def test_camera(self):
        # Reference pose preserves registration. A camera truck acts inversely with depth.
        for layer in (self.sky, self.mio):
            matrix, _ = transform(self.cfg, layer, (32, 24), .25)
            np.testing.assert_allclose(matrix, np.eye(3), atol=1e-10)
        self.cfg.update(camera=dict(cam_x=10))
        for layer in (self.sky, self.mio):
            matrix, _ = transform(self.cfg, layer, (32, 24), .25)
            self.assertAlmostEqual(matrix[0, 2], -14000 / layer["z"])
        self.cfg.update(camera=dict(yaw=4, pitch=-3, cam_z=10))
        matrix, _ = transform(self.cfg, self.mio, (32, 24), .125)
        self.assertNotEqual(matrix[2, 0], 0)
        self.assertNotEqual(matrix[2, 1], 0)

    def test_composite(self):
        for mode, expected in [("alpha", [120, 60, 70]), ("screen", [124, 94, 125]),
                               ("add", [140, 100, 130])]:
            self.mio.update(blend=mode)
            frame = self.scene().frame(0)
            np.testing.assert_array_equal(frame[12, 16], expected)
            np.testing.assert_array_equal(frame[0, 0], [40, 80, 120])

    def test_alpha_and_blink(self):
        # An invisible pixel with saturated RGB must not color a fractional edge.
        im = Image.new("RGBA", (8, 8), (255, 0, 0, 0))
        im.paste((0, 0, 255, 255), (4, 0, 8, 8))
        im.save(self.root / "blink.png")
        self.mio.update(blink_file="blink.png", center=[16.5, 12])
        scene = self.scene()
        np.testing.assert_array_equal(scene.frame(.28)[12, 16], [20, 40, 188])
        np.testing.assert_array_equal(scene.frame(0)[12, 16], [120, 60, 70])

    def test_scroll_padding_and_feather(self):
        im = Image.new("RGBA", (8, 8), (0, 0, 0, 255))
        im.putpixel((7, 7), (255, 0, 0, 255))
        im.save(self.root / "mio.png")
        self.mio.update(wrap=True, scroll_cycles_x=1, scroll_cycles_y=-1,
                        flip_x=True, flip_y=True, edge_feather=0)
        scene = self.scene()
        # A feature that crossed the corner must still repeat every eight pixels.
        y, x = np.nonzero(scene.frame(1 / 8)[:, :, 0])
        np.testing.assert_array_equal(x.reshape(3, 4)[0], [3, 11, 19, 27])
        np.testing.assert_array_equal(y.reshape(3, 4)[:, 0], [1, 9, 17])
        self.mio.update(edge_feather=2)
        np.testing.assert_array_equal(self.scene().frame(0)[8, 12], [40, 80, 120])

    def test_loop(self):
        self.cfg.update(camera=dict(cam_x=1, cam_z=2, cam_y=3, yaw=.1, pitch=.2),
                        vignette=.15, height=260)
        self.mio.update(orbit_freq=2, orbit_rx=3, orbit_ry=2, alpha_pulse=.2, opacity=.8,
                        wrap=True, edge_feather=1, scroll_cycles_x=-2, scroll_cycles_y=1,
                        bob_x=1, bob_y=2, rot_deg=3, rot_pivot=[1, 1], scale=1.2)
        scene = self.scene()
        np.testing.assert_array_equal(scene.frame(0), scene.frame(1))
        np.testing.assert_array_equal(scene.frame(.25), scene.frame(1.25))
        self.assertFalse(np.array_equal(scene.frame(0), scene.frame(.25)))
        self.mio.update(scroll_cycles_y=.5)
        with self.assertRaisesRegex(ValueError, "integral"):
            self.scene()

    def test_rgb_foreground_rejected(self):
        self.mio.update(file="sky.png")
        with self.assertRaisesRegex(ValueError, "RGBA"):
            self.scene()

    @unittest.skipUnless(shutil.which("ffprobe") and shutil.which("ffmpeg"), "ffmpeg required")
    def test_encode(self):
        movie = self.root / "output" / "scene.mp4"
        encode(self.scene(), movie)
        result = subprocess.check_output(["ffprobe", "-v", "error", "-show_entries",
                                          "stream=codec_name,nb_frames,pix_fmt", "-of", "json", movie])
        self.assertEqual(json.loads(result)["streams"], [
            {"codec_name": "h264", "nb_frames": "8", "pix_fmt": "yuv420p"}])


if __name__ == "__main__":
    unittest.main()
