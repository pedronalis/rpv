#!/usr/bin/env python3
"""Reproduce the compression calibration, only via the dispatcher's cpu.sh."""
import csv
import hashlib
import io
import json
import math
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target/restauro/calibration"
FFMPEG = "/home/linuxbrew/.linuxbrew/bin/ffmpeg"
WIDTH, HEIGHT, FRAMES = 320, 180, 48


def run(args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    source = bytearray()
    state = 7
    for frame in range(FRAMES):
        for y in range(HEIGHT):
            for x in range(WIDTH):
                state = (1664525 * state + 1013904223) & 0xFFFFFFFF
                value = 32 + 160 * x / WIDTH + 12 * math.sin((y + frame) / 11)
                if x > WIDTH // 2:
                    value += ((state >> 28) - 7) * 2
                if (x - frame * 2) % WIDTH < 28 and 30 < y < 150:
                    value = 35
                source.append(round(max(16, min(235, value))))
        source.extend(bytes([100 + frame % 12]) * (WIDTH * HEIGHT // 4))
        source.extend(bytes([150 - frame % 12]) * (WIDTH * HEIGHT // 4))
    raw = OUT / "source.yuv"
    raw.write_bytes(source)
    probe = Path(os.environ["CARGO_TARGET_DIR"]) / "release/rpv-compression-probe"
    configs = [
        ("H264", "libx264", [12, 20, 28, 36, 44], ["-preset", "medium", "-x264-params", "threads=4:aq-mode=0:ipratio=1:pbratio=1"], "-qp"),
        ("Hevc", "libx265", [12, 20, 28, 36, 44], ["-preset", "medium", "-x265-params", "pools=4:frame-threads=1:aq-mode=0:ipratio=1:pbratio=1:log-level=error"], "-qp"),
        ("Av1", "libsvtav1", [12, 24, 36, 48, 60], ["-preset", "8", "-svtav1-params", "lp=4:aq-mode=0"], "-crf"),
        ("Vp9", "libvpx-vp9", [8, 20, 32, 44, 56], ["-deadline", "good", "-cpu-used", "4", "-b:v", "0", "-row-mt", "1"], "-crf"),
    ]
    rows = []
    frame_size = WIDTH * HEIGHT * 3 // 2
    for codec, encoder, qualities, options, quality_option in configs:
        for quality in qualities:
            name = f"{encoder}-{quality}"
            encoded = OUT / f"{name}.mkv"
            with (OUT / f"{name}.log").open("w") as log:
                run([FFMPEG, "-v", "warning", "-threads", "4", "-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", f"{WIDTH}x{HEIGHT}", "-framerate", "24", "-i", str(raw), "-frames:v", str(FRAMES), "-c:v", encoder, "-threads", "4", *options, quality_option, str(quality), "-y", str(encoded)], stdout=log, stderr=log)
            csv_text = subprocess.check_output([str(probe), str(encoded), "1", "10000"], text=True)
            (OUT / f"{name}.csv").write_text(csv_text)
            measured = list(csv.DictReader(io.StringIO(csv_text)))
            assert len(measured) == FRAMES and all(r["step"] != "unknown" for r in measured), name
            decoded = subprocess.check_output([FFMPEG, "-v", "error", "-threads", "4", "-i", str(encoded), "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"])
            assert len(decoded) == len(source), name
            squared_error = 0
            per_frame = []
            for f in range(FRAMES):
                begin = f * frame_size
                error = sum((int(a) - int(b)) ** 2 for a, b in zip(source[begin:begin + WIDTH * HEIGHT], decoded[begin:begin + WIDTH * HEIGHT])) / (WIDTH * HEIGHT)
                per_frame.append(math.sqrt(error))
                squared_error += error
            steps = [float(r["step"]) for r in measured]
            row = dict(codec=codec, encoder=encoder, quality=quality, step=sum(steps) / len(steps), step_min=min(steps), step_max=max(steps), rmse=math.sqrt(squared_error / FRAMES), frame_rmse=per_frame)
            rows.append(row)
            (OUT / "measurements.json").write_text(json.dumps(dict(source_sha256=hashlib.sha256(source).hexdigest(), width=WIDTH, height=HEIGHT, frames=FRAMES, rows=rows), indent=2) + "\n")
            print(f"{name}: step={row['step']:.6f}, RMSE={row['rmse']:.6f}", flush=True)


if __name__ == "__main__":
    main()
