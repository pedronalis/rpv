#!/usr/bin/env python3
"""Writes the audio-only and cover-art player fixtures into the given directory.

    nice -n 19 python3 generate.py OUTPUT_DIR

Every file comes from synthetic signals and one 32x32 PNG with four solid quadrants
(red, green / blue, white), so a decoded cover can be checked pixel by pixel.
"""
import base64
import struct
import subprocess
import sys
import zlib
from pathlib import Path

FFMPEG = ["/usr/bin/ffmpeg", "-v", "error", "-nostdin", "-y", "-threads", "1",
          "-filter_threads", "1"]
SINE = ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=0.3"]
VIDEO = ["-f", "lavfi", "-i", "testsrc2=size=64x48:rate=10:duration=0.5"]
QUADRANTS = [[(255, 0, 0), (0, 255, 0)], [(0, 0, 255), (255, 255, 255)]]


def png(size=32):
    rows = b""
    for y in range(size):
        row = b"\0"
        for x in range(size):
            row += bytes(QUADRANTS[y * 2 // size][x * 2 // size])
        rows += row

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def flac_picture(data, size=32):
    """A FLAC PICTURE block body, as Vorbis comments carry it (front cover)."""
    mime = b"image/png"
    return (struct.pack(">II", 3, len(mime)) + mime + struct.pack(">I", 0)
            + struct.pack(">IIIII", size, size, 24, 0, len(data)) + data)


def run(*args):
    subprocess.run([*FFMPEG, *args], check=True)


def main(out):
    out = Path(out)
    cover = out / "cover.png"
    cover.write_bytes(png())
    picture = ["-i", str(cover), "-map", "0:a", "-map", "1:v", "-c:v", "copy",
               "-disposition:v:0", "attached_pic"]
    run(*SINE, *picture, "-c:a", "libmp3lame", "-id3v2_version", "3", str(out / "cover.mp3"))
    run(*SINE, *picture, "-c:a", "flac", str(out / "cover.flac"))
    run(*SINE, *picture, "-c:a", "aac", str(out / "cover.m4a"))
    attach = ["-attach", str(cover), "-metadata:s:t", "mimetype=image/png",
              "-metadata:s:t", "filename=cover.png"]
    run(*SINE, "-c:a", "libopus", *attach, str(out / "cover.mka"))
    block = base64.b64encode(flac_picture(cover.read_bytes())).decode()
    run(*SINE, "-c:a", "libopus", "-metadata", f"METADATA_BLOCK_PICTURE={block}",
        str(out / "cover.opus"))
    run(*VIDEO, *SINE, "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "fast",
        "-pix_fmt", "yuv420p", "-c:a", "aac", *attach, str(out / "video-cover.mkv"))
    run(*VIDEO, *SINE, "-i", str(cover), "-map", "0:v", "-map", "1:a", "-map", "2:v",
        "-c:v:0", "libx264", "-preset", "fast", "-pix_fmt", "yuv420p", "-c:v:1", "copy",
        "-disposition:v:1", "attached_pic", "-c:a", "aac", str(out / "video-cover.mp4"))


if __name__ == "__main__":
    main(sys.argv[1])
