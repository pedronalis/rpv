#!/usr/bin/env python3
"""Regenerate the tiny x265 cleanup oracle through cpu.sh (no library media)."""
from pathlib import Path
import re
import subprocess


def main():
    folder = Path("crates/rpv-image/tests/fixtures/clean")
    folder.mkdir(parents=True, exist_ok=True)
    width, height = 192, 96
    source = bytearray()
    for y in range(height):
        for x in range(width):
            if x < 64:
                # A one-pixel diagonal and vertical stroke on a smooth field.
                value = 32 if x == 24 or x == 8 + y // 2 else 160
            elif x < 128:
                value = 160
            else:
                # Resolvable high-contrast woven texture, not added white noise.
                value = 64 if (x // 2 + y // 2) % 2 else 208
            source.append(value)
    (folder / "source.y8").write_bytes(source)
    raw = folder / "source.yuv"
    raw.write_bytes(source + bytes([128]) * (width * height // 2))
    encoded = folder / "qp40.hevc"
    command = ["/home/linuxbrew/.linuxbrew/bin/ffmpeg", "-v", "error", "-y"]
    subprocess.run(command + ["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "192x96",
                   "-i", str(raw), "-frames:v", "1", "-c:v", "libx265", "-preset", "medium",
                   "-x265-params", "qp=40:ipratio=1:pbratio=1:aq-mode=0:pools=none:frame-threads=1:log-level=error",
                   str(encoded)], check=True)
    trace = subprocess.run(command + ["-v", "verbose", "-i", str(encoded), "-c:v", "copy",
                           "-bsf:v", "trace_headers", "-f", "null", "-"],
                           check=True, capture_output=True, text=True).stderr
    initial = re.findall(r"init_qp_minus26.*?=\s*(-?\d+)", trace)
    delta = re.findall(r"slice_qp_delta.*?=\s*(-?\d+)", trace)
    assert initial and len(delta) == 1 and 26 + int(initial[-1]) + int(delta[0]) == 40
    subprocess.run(command + ["-threads", "1", "-i", str(encoded), "-frames:v", "1",
                   "-pix_fmt", "yuv420p", "-f", "rawvideo", str(folder / "decoded.yuv")], check=True)
    decoded = (folder / "decoded.yuv").read_bytes()
    assert len(decoded) == width * height * 3 // 2
    (folder / "decoded.y8").write_bytes(decoded[:width * height])
    raw.unlink()
    (folder / "decoded.yuv").unlink()
    assert encoded.stat().st_size < 2_000_000
    print(f"x265 QP40: {encoded.stat().st_size} encoded bytes, {len(source)} luma pixels")


if __name__ == "__main__":
    main()
