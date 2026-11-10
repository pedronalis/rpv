#!/usr/bin/env python3
"""Writes the non-zero start fixtures into the given directory.

    nice -n 19 taskset -c 0-3 python3 generate.py OUTPUT_DIR

Needs `/usr/bin/ffmpeg` and `/usr/bin/mkvmerge` (MKVToolNix).

Synthetic video and audio; the PGS track is copied from the player's own `../subtitles.mkv`
and the ASS events are written here, so nothing comes from a media corpus.
"""
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FFMPEG = ["/usr/bin/ffmpeg", "-v", "error", "-nostdin", "-y", "-threads", "1",
          "-filter_threads", "1"]
SECONDS = "10"
VIDEO = ["-f", "lavfi", "-i", f"testsrc2=size=64x48:rate=24:duration={SECONDS}"]
SINE = ["-f", "lavfi", "-i", f"sine=frequency=440:sample_rate=48000:duration={SECONDS}"]
ASS = """[Script Info]
ScriptType: v4.00+
PlayResX: 64
PlayResY: 48

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Liberation Sans,12,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,2,2,2,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,um
Dialogue: 0,0:00:06.00,0:00:08.00,Default,,0,0,0,,dois
"""
H264 = ["-c:v", "libx264", "-preset", "fast", "-g", "24", "-bf", "2", "-pix_fmt", "yuv420p"]


def run(*args):
    subprocess.run([*FFMPEG, *args], check=True)


def mkvmerge(*args):
    # mkvmerge exits 1 on warnings; only 2 is an error.
    if subprocess.run(["/usr/bin/mkvmerge", "--quiet", *args]).returncode > 1:
        raise RuntimeError("mkvmerge failed")


def main(out):
    out = Path(out)
    # Blu-ray layout: 192-byte M2TS packets, every stream starting at 600 s, AC-3 and PGS.
    run(*VIDEO, *SINE, "-i", str(HERE.parent / "subtitles.mkv"), "-map", "0:v", "-map", "1:a",
        "-map", "2:2", *H264, "-c:a", "ac3", "-ac", "1", "-b:a", "32k", "-c:s", "copy",
        "-t", SECONDS, "-output_ts_offset", "600", "-f", "mpegts", "-mpegts_m2ts_mode", "1",
        str(out / "start-600.m2ts"))
    # Matroska whose clusters start at 10 s: ASS lines at 1-3 s and 6-8 s of the picture,
    # read through the player's separate Matroska subtitle reader.
    events = out / "events.ass"
    events.write_text(ASS)
    run(*VIDEO, *SINE, "-i", str(events), "-map", "0:v", "-map", "1:a", "-map", "2:s", *H264,
        "-c:a", "aac", "-b:a", "32k", "-c:s", "copy", "-t", SECONDS, "-output_ts_offset", "10",
        str(out / "start-10.mkv"))
    events.unlink()
    # MP4 whose edit list opens with a 10 s empty edit.
    short = ["-t", "4", "-output_ts_offset", "10"]
    run(*VIDEO, *SINE, "-map", "0:v", "-map", "1:a", *H264, "-c:a", "aac", "-b:a", "32k",
        *short, str(out / "start-10.mp4"))
    # mkvmerge writes Duration as a length, not an end time: a linked split part keeps the
    # clock of the whole (4-8 s of a 10 s file), and `--sync` delays the 10 s file by 10 s.
    source = out / "source.mkv"
    run(*VIDEO, *SINE, "-map", "0:v", "-map", "1:a", *H264, "-c:a", "aac", "-b:a", "32k",
        "-t", SECONDS, str(source))
    mkvmerge("-o", str(out / "part.mkv"), "--split", "parts:00:00:04-00:00:08", "--link",
             str(source))
    mkvmerge("-o", str(out / "sync-10.mkv"), "--sync", "-1:10000", str(source))
    source.unlink()


if __name__ == "__main__":
    main(sys.argv[1])
