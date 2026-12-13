"""Check the delivered loop (including the last-to-first transition) and record QA sheets."""

import argparse
import json
from pathlib import Path
import subprocess

import cv2
import numpy as np
from PIL import Image

from prepare import ART, WORK, contact
from render import Scene, transform


def check_geometry(scene, count):
    # The cover check is against the source, before any rasterization or blending.
    w, h = scene.width, scene.height
    corners = np.float32([[[0, 0], [w-1, 0], [w-1, h-1], [0, h-1]]])
    bg, _, size = scene.layers[0]
    mio, _, sprite_size = scene.layers[3]
    fx, _, fx_size = scene.layers[4]
    protected = np.float32([[[344, 180], [726, 180], [795, 804], [275, 804]]])
    alpha = np.array(Image.open(WORK / fx["file"]).getchannel("A"))
    points = np.argwhere(alpha > 0)[:, ::-1].astype(np.float32).reshape(1, -1, 2)
    margin = float("inf")
    for i in range(count):
        def matrix(layer, dims):
            return transform(scene.cfg, layer, dims, i / count)[0]
        xy = cv2.perspectiveTransform(corners, np.linalg.inv(matrix(bg, size)))
        margin = min(margin, float(xy.min()), float((np.array(size) - 1 - xy).min()))
        body = cv2.perspectiveTransform(protected, matrix(mio, sprite_size))[0]
        crystals = cv2.perspectiveTransform(points, matrix(fx, fx_size))[0]
        x, y = crystals.T
        inside = ((x >= body[:, 0].min()) & (x <= body[:, 0].max()) &
                  (y >= body[:, 1].min()) & (y <= body[:, 1].max()))
        if inside.any():
            raise ValueError(f"Crystal over face/chest at frame {i}")
    if margin < 1:
        raise ValueError(f"Background margin {margin}")
    return margin


def inspect_movie(movie, scene, count):
    probe = subprocess.check_output(["ffprobe", "-v", "error", "-show_entries",
        "stream=codec_name,pix_fmt,width,height,nb_frames,duration,avg_frame_rate", "-of", "json", movie])
    stream, = json.loads(probe)["streams"]
    assert (stream["codec_name"], stream["pix_fmt"]) == ("h264", "yuv420p")
    assert (stream["width"], stream["height"]) == (scene.width, scene.height)
    assert int(stream["nb_frames"]) == count and float(stream["duration"]) == scene.cfg["seconds"]
    steps = []
    selected = []
    sample_indices = {0, count // 4, round(.28 * count), count // 2, 3 * count // 4, count - 1}
    # Decode in order. Retain two frames and thumbnails, not the full movie.
    cmd = ["ffmpeg", "-nostdin", "-v", "error", "-i", movie, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
    with subprocess.Popen(cmd, stdout=subprocess.PIPE) as decoder:
        for i in range(count):
            frame = np.frombuffer(decoder.stdout.read(scene.width * scene.height * 3), np.uint8)
            frame = frame.reshape(scene.height, scene.width, 3)
            if i == 0:
                first = frame
            else:
                steps.append(float(cv2.absdiff(frame, previous).mean()))
            previous = frame
            if i in sample_indices:
                preview = cv2.resize(frame, (360, 480), interpolation=cv2.INTER_AREA)
                selected.append((f"Frame {i}   {i/scene.cfg['fps']:.2f} s", Image.fromarray(preview)))
        assert decoder.stdout.read(1) == b""
    assert decoder.returncode == 0
    seam = float(cv2.absdiff(first, previous).mean())
    assert seam <= np.percentile(steps, 99) and np.median(steps) > 0
    contact(WORK / "qa/loop.png", selected, 360, 480, 3)
    return {"stream": stream, "rgb_step_median": float(np.median(steps)), "rgb_last_to_first": seam}


def verify(movie):
    scene = Scene(WORK / "scene.json")
    count = round(scene.cfg["fps"] * scene.cfg["seconds"])
    margin = check_geometry(scene, count)
    start = scene.frame(0)
    near_end = scene.frame(1 - 1e-9)
    delta = float(cv2.absdiff(start, near_end).mean())
    assert delta < .01
    result = Image.fromarray(start)
    result.save(WORK / "output/preview.png")
    # Reproject the untouched character plate with exactly the same homography.
    layer, _, size = scene.layers[3]
    matrix = transform(scene.cfg, layer, size, 0)[0]
    raw = np.array(Image.open(ART / "mio.png"))
    projected = cv2.warpPerspective(raw, matrix, (scene.width, scene.height))
    source = Image.fromarray(projected)
    original = Image.new("RGB", result.size, "#24324a")
    original.paste(source, mask=source.getchannel("A"))
    overlay = result.copy()
    overlay.paste(source, mask=source.getchannel("A").point(lambda a: a // 2))
    contact(WORK / "qa/alignment.png", [("L3 / original", original), ("L3 overlay 50%", overlay),
                                       ("All planes", result)], 480, 640, 3)
    stats = inspect_movie(movie, scene, count)
    stats.update(background_margin_px=margin, crystal_overlaps=0, near_loop_rgb_error=delta)
    report = json.dumps(stats, indent=2)
    (WORK / "qa/movie.json").write_text(report + "\n")
    print(report)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("movie", nargs="?", type=Path, default=WORK / "output/mio-parallax.mp4")
    verify(parser.parse_args().movie)
