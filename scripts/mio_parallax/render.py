#!/usr/bin/env python3
"""Render a periodic stack of full-resolution image planes to H.264."""

import argparse
import json
from math import cos, radians, sin, tau
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

import cv2
import numpy as np
from PIL import Image

PAD = 3
STRIP = 256


def translate(x, y):
    return np.array([[1., 0., x], [0., 1., y], [0., 0., 1.]])


def projection(cfg, t):
    """Camera looks down +Z. Rotate the translated world into camera space."""
    camera = cfg.get("camera", {})
    a = tau * t
    position = np.array([camera.get("cam_x", 0) * sin(a),
                         camera.get("cam_y", 0) * sin(2 * a),
                         camera.get("cam_z", 0) * cos(a)])
    y = radians(camera.get("yaw", 0)) * sin(a)
    p = radians(camera.get("pitch", 0)) * sin(2 * a)
    yaw = np.array([[cos(y), 0, -sin(y)], [0, 1, 0], [sin(y), 0, cos(y)]])
    pitch = np.array([[1, 0, 0], [0, cos(p), sin(p)], [0, -sin(p), cos(p)]])
    f = cfg.get("f", 1400) * cfg.get("base_zoom", 1.15)
    intrinsics = np.array([[f, 0, (cfg["width"] - 1) / 2],
                           [0, f, (cfg["height"] - 1) / 2], [0, 0, 1]])
    return intrinsics @ pitch @ yaw, position


def transform(cfg, layer, size, t):
    """Return source-to-screen homography and opacity. XY units are reference pixels."""
    w, h = size
    z = layer["z"]
    angle = tau * (t * layer.get("freq", 1) + layer.get("phase", 0))
    orbit = tau * (t * layer.get("orbit_freq", 1) + layer.get("phase", 0))
    screen = np.array([cfg["width"], cfg["height"]]) / 2
    x, y = layer.get("center", screen) - screen
    x += layer.get("bob_x", 0) * sin(angle) + layer.get("orbit_rx", 0) * cos(orbit)
    y += layer.get("bob_y", 0) * cos(angle) + layer.get("orbit_ry", 0) * sin(orbit)
    r = radians(layer.get("rot_deg", 0)) * sin(angle)
    rotate = np.array([[cos(r), -sin(r), 0], [sin(r), cos(r), 0], [0, 0, 1]])
    cx, cy = (w - 1) / 2, (h - 1) / 2
    px, py = layer.get("rot_pivot", (cx, cy))
    scale = layer.get("scale", 1)
    flip = np.diag([-scale if layer.get("flip_x") else scale,
                    -scale if layer.get("flip_y") else scale, 1])
    local = translate(x, y) @ flip @ translate(px - cx, py - cy) @ rotate @ translate(-px, -py)

    # A pixel spans z/f world units at rest, so aligned art stays registered at all depths.
    k_rotation, camera = projection(cfg, t)
    spacing = z / cfg.get("f", 1400)
    plane = np.diag([spacing, spacing, float(z)])
    plane[:, 2] -= camera
    matrix = k_rotation @ plane @ local
    if layer.get("wrap"):
        matrix = matrix @ translate(w * (layer.get("scroll_cycles_x", 0) * t % 1),
                                    h * (layer.get("scroll_cycles_y", 0) * t % 1))
    opacity = layer.get("opacity", 1) * (1 + layer.get("alpha_pulse", 0) * sin(angle))
    return matrix / matrix[2, 2], min(1., max(0., opacity))


def texture(path, layer, background):
    with Image.open(path) as im:
        if im.format != "PNG" or (im.mode != "RGBA" and not (background and im.mode == "RGB")):
            raise ValueError(f"{path}: expected RGBA PNG (RGB allowed for background)")
        pixels = np.array(im.convert("RGBA"))
        size = im.size
    alpha = pixels[:, :, 3]
    if background and alpha.min() != 255:
        raise ValueError(f"{path}: background must be opaque")
    if layer.get("wrap"):
        n = layer.get("edge_feather", 10)
        if n > 0:
            for axis, length in enumerate(size):
                d = np.arange(length)
                ramp = .5 - .5 * np.cos(np.pi * np.minimum(np.minimum(d, length - 1 - d) / n, 1))
                alpha[:] = np.rint(alpha * (ramp if axis == 0 else ramp[:, None]))
    # Premultiply before interpolating, otherwise invisible RGB leaks into hair and FX edges.
    for channel in range(3):
        pixels[:, :, channel] = cv2.multiply(pixels[:, :, channel], alpha, scale=1 / 255)
    if layer.get("wrap"):
        pixels = cv2.copyMakeBorder(pixels, PAD, PAD, PAD, PAD, cv2.BORDER_WRAP)
    return pixels, size


def composite(dst, rgba, blend, opacity):
    if opacity < 1:
        rgba = cv2.convertScaleAbs(rgba, alpha=opacity)
    rgb = cv2.cvtColor(rgba, cv2.COLOR_RGBA2RGB)
    if blend == "alpha":
        transmission = cv2.cvtColor(255 - rgba[:, :, 3], cv2.COLOR_GRAY2RGB)
        cv2.multiply(dst, transmission, dst, scale=1 / 255)
    elif blend == "screen":
        cv2.multiply(dst, 255 - rgb, dst, scale=1 / 255)
    cv2.add(dst, rgb, dst)


class Scene:
    def __init__(self, json_path, cpu=False):
        path = Path(json_path)
        self.cfg = cfg = json.loads(path.read_text(encoding="utf-8"))
        self.width, self.height = cfg["width"], cfg["height"]
        self.torch = None
        if not cpu and sys.platform != "darwin":
            try:
                import torch
            except ImportError:
                pass
            else:
                if torch.cuda.is_available():
                    self.torch = torch
        self.layers = []
        for layer in sorted(cfg["layers"], key=lambda item: -item["z"]):
            if layer["z"] <= abs(cfg.get("camera", {}).get("cam_z", 0)) or layer.get("scale", 1) <= 0:
                raise ValueError("Layer must remain in front of camera and scale must be positive")
            for key in ("freq", "orbit_freq", "scroll_cycles_x", "scroll_cycles_y"):
                if not float(layer.get(key, 0)).is_integer():
                    raise ValueError(f"{key} must be integral to loop")
            if layer.get("blend", "alpha") not in {"alpha", "screen", "add"}:
                raise ValueError("Unknown blend mode")
            images = []
            normal_size = None
            for key in ("file", "blink_file"):
                if key == "blink_file" and key not in layer:
                    break
                data, size = texture(path.parent / layer[key], layer, not self.layers)
                if normal_size is not None and size != normal_size:
                    raise ValueError("Blink and open textures must be the same size")
                normal_size = size
                if self.torch:
                    data = self.torch.from_numpy(data).to("cuda", self.torch.float32)
                    data = data.permute(2, 0, 1).unsqueeze(0).div_(255)
                images.append(data)
            self.layers.append((layer, images, normal_size))
        if not self.layers:
            raise ValueError("Missing background")
        self.vignette = None
        if cfg.get("vignette"):
            x = np.linspace(-1, 1, self.width, dtype=np.float32)
            y = np.linspace(-1, 1, self.height, dtype=np.float32)
            falloff = 1 - cfg["vignette"] * ((x**2 + y[:, None]**2) / 2)**2
            self.vignette = np.rint(255 * falloff).astype(np.uint8)
        if self.torch:
            torch = self.torch
            self.y, self.x = torch.meshgrid(torch.arange(self.height, device="cuda", dtype=torch.float32),
                                            torch.arange(self.width, device="cuda", dtype=torch.float32),
                                            indexing="ij")
        elif any(layer.get("wrap") for layer, _, _ in self.layers):
            self.grid = np.indices((min(STRIP, self.height), self.width), dtype=np.float32)[::-1]
            self.grid = np.ascontiguousarray(self.grid.transpose(1, 2, 0))

    def _cpu(self, dst, src, size, inv, wrap, blend, opacity):
        # Bound peak scratch memory independently of frame height.
        for top in range(0, self.height, STRIP):
            strip = dst[top:top + STRIP]
            mapping = inv @ translate(0, top)
            if wrap:
                xy = cv2.perspectiveTransform(self.grid[:len(strip)], mapping)
                for axis, length in enumerate(size):
                    coord = xy[:, :, axis]
                    coord -= np.floor(coord / length) * length
                xy += PAD
                rgba = cv2.remap(src, xy, None, cv2.INTER_LINEAR)
            else:
                rgba = cv2.warpPerspective(src, mapping, (self.width, len(strip)),
                                           flags=cv2.INTER_LINEAR | cv2.WARP_INVERSE_MAP)
            composite(strip, rgba, blend, opacity)

    def _gpu(self, dst, src, size, inv, wrap, blend, opacity):
        torch = self.torch
        x, y = self.x, self.y
        d = inv[2, 0] * x + inv[2, 1] * y + inv[2, 2]
        coords = []
        for axis, length in enumerate(size):
            v = (inv[axis, 0] * x + inv[axis, 1] * y + inv[axis, 2]) / d
            if wrap:
                v = v.remainder(length) + PAD
                length += 2 * PAD
            coords.append((v + .5) * (2 / length) - 1)
        grid = torch.stack(coords, -1).unsqueeze(0)
        rgba = torch.nn.functional.grid_sample(src, grid, align_corners=False)[0] * opacity
        rgb = rgba[:3]
        if blend == "alpha":
            dst.mul_(1 - rgba[3])
        elif blend == "screen":
            dst.mul_(1 - rgb)
        dst.add_(rgb).clamp_(0, 1)

    def frame(self, t):
        """RGB uint8 frame at normalized loop phase t, with 1 exactly equal to 0."""
        t %= 1
        if self.torch:
            dst = self.torch.zeros((3, self.height, self.width), device="cuda")
        else:
            dst = np.zeros((self.height, self.width, 3), np.uint8)
        for layer, images, size in self.layers:
            matrix, opacity = transform(self.cfg, layer, size, t)
            src = images[0]
            if len(images) > 1:
                phases = layer.get("blink_phases", [.28, .73])
                if any(abs((t - phase + .5) % 1 - .5) * self.cfg["seconds"] < .07 for phase in phases):
                    src = images[1]
            draw = self._gpu if self.torch else self._cpu
            draw(dst, src, size, np.linalg.inv(matrix), layer.get("wrap", False),
                 layer.get("blend", "alpha"), opacity)
        if self.torch:
            dst = dst.mul_(255).round_().byte().permute(1, 2, 0).contiguous().cpu().numpy()
        if self.vignette is not None:
            for c in range(3):
                dst[:, :, c] = cv2.multiply(dst[:, :, c], self.vignette, scale=1 / 255)
        return dst


def encode(scene, output):
    fps = scene.cfg["fps"]
    count = round(fps * scene.cfg["seconds"])
    if count < 1 or scene.width % 2 or scene.height % 2:
        raise ValueError("yuv420p needs even dimensions and a nonempty sequence")
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=output.parent) as work:
        movie = Path(work) / "mio.mp4"
        cmd = ["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "rawvideo",
               "-pixel_format", "rgb24", "-video_size", f"{scene.width}x{scene.height}",
               "-framerate", str(fps), "-i", "pipe:0", "-an", "-c:v", "libx264",
               "-crf", "16", "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(movie)]
        with subprocess.Popen(cmd, stdin=subprocess.PIPE) as proc:
            for i in range(count):
                proc.stdin.write(scene.frame(i / count).tobytes())
        if proc.returncode:
            raise subprocess.CalledProcessError(proc.returncode, cmd)
        movie.replace(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scene", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cpu", action="store_true")
    args = parser.parse_args()
    scene = Scene(args.scene, cpu=args.cpu)
    print("CUDA" if scene.torch else "CPU", scene.width, scene.height, flush=True)
    encode(scene, args.output)
