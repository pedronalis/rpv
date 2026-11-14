#!/usr/bin/env python3
"""Measure two read-only library pictures using stage-two native quantizer samples.

Run with cpu.sh after building rpv-image's restore-clean example. Library paths
and decoded media stay in ignored target/restauro; no remote calls are made.
"""
import csv
import json
import os
from pathlib import Path
import subprocess


def main():
    folder = Path("target/restauro")
    output = folder / "clean"
    output.mkdir(exist_ok=True)
    binary = Path(os.environ["CARGO_TARGET_DIR"]) / "release/examples/restore-clean"
    summary = []
    for item in json.loads((folder / "library/summary.json").read_text()):
        if item["label"] not in ["Arion", "Videodrome"]:
            continue
        rows = list(csv.DictReader((folder / "library" / item["csv"]).open()))
        # First picture of the middle seek window: the native parser's own PTS/QP.
        row = next(r for r in rows if r["window"] == "4")
        info = json.loads(subprocess.check_output([
            "/home/linuxbrew/.linuxbrew/bin/ffprobe", "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=width,height,pix_fmt,time_base", "-of", "json", item["path"]
        ], text=True))["streams"][0]
        num, den = map(int, info["time_base"].split("/"))
        seconds = int(row["pts"]) * num / den
        assert info["pix_fmt"] in ["yuv420p", "yuv420p10le"]
        depth = 10 if info["pix_fmt"] == "yuv420p10le" else 8
        before = output / (item["label"].lower() + "-before.yuv")
        after = output / (item["label"].lower() + "-after.yuv")
        # Seek just before the target PTS and select that exact timestamp, so the
        # measured image and the quantizer belong to the same displayed picture.
        seek = max(0.0, seconds - 2.0)
        timestamp = output / (item["label"].lower() + "-decode.log")
        result = subprocess.run([
            "/home/linuxbrew/.linuxbrew/bin/ffmpeg", "-v", "info", "-y", "-threads", "2",
            "-ss", str(seek), "-copyts", "-i", item["path"], "-map", "0:v:0",
            "-vf", f"select=gte(t\\,{seconds - 0.00001:.9f}),showinfo", "-frames:v", "1",
            "-pix_fmt", info["pix_fmt"], "-f", "rawvideo", str(before)
        ], capture_output=True, text=True)
        timestamp.write_text(result.stderr)
        result.check_returncode()
        import re
        shown = re.search(r"n:\s*0\s+pts:\s*(-?\d+)\s+pts_time:", result.stderr)
        assert shown and int(shown[1]) == int(row["pts"]), "frame PTS differs from quantizer PTS"
        command = [str(binary), str(info["width"]), str(info["height"]), str(depth), row["step"],
                   row["smoothed_force"], str(before), str(after)]
        result = subprocess.run(command, check=True, capture_output=True, text=True)
        record = dict(label=item["label"], pts=int(row["pts"]), seconds=seconds,
                      width=info["width"], height=info["height"], depth=depth,
                      planes=[json.loads(line) for line in result.stdout.splitlines()])
        summary.append(record)
        print(json.dumps(record), flush=True)
    assert len(summary) == 2
    (output / "measurement.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
