#!/usr/bin/env python3
"""Sample a local manifest with native parsers; run through cpu.sh."""
import csv
import io
import json
import os
from pathlib import Path
import subprocess
import sys


def main():
    manifest = Path(sys.argv[1])
    output = manifest.parent / "library"
    output.mkdir(exist_ok=True)
    binary = Path(os.environ["CARGO_TARGET_DIR"]) / "release/rpv-compression-probe"
    summary = []
    for index, item in enumerate(json.loads(manifest.read_text())):
        result = subprocess.run([str(binary), item["path"], "9", "24"], capture_output=True, text=True)
        (output / f"{index:02}.csv").write_text(result.stdout)
        (output / f"{index:02}.stderr").write_text(result.stderr)
        rows = list(csv.DictReader(io.StringIO(result.stdout)))
        known = [float(r["step"]) for r in rows if r["step"] != "unknown"]
        record = dict(**item, exit_code=result.returncode, frames=len(rows), known=len(known), csv=f"{index:02}.csv", codec=rows[0]["codec"] if rows else "unknown")
        metadata = json.loads(subprocess.check_output(["/home/linuxbrew/.linuxbrew/bin/ffprobe", "-v", "error", "-show_entries", "format=bit_rate,duration", "-of", "json", item["path"]], text=True))["format"]
        record.update(container_bps=int(metadata["bit_rate"]), duration_s=float(metadata["duration"]))
        if rows:
            for field in ["expected_error", "force", "smoothed_force"]:
                values = [float(r[field]) for r in rows]
                record[field + "_min"] = min(values)
                record[field + "_max"] = max(values)
            record["zero_frames"] = sum(float(r["smoothed_force"]) == 0.0 for r in rows)
            if "(remux)" in item["label"]:
                assert record["zero_frames"] == 216, record
            if item["label"] in ["Arion", "Videodrome"]:
                assert record["smoothed_force_min"] > 0.0, record
        if known:
            record.update(step_min=min(known), step_mean=sum(known) / len(known), step_max=max(known))
        summary.append(record)
        print(json.dumps(record, ensure_ascii=False), flush=True)
        (output / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    if any(r["exit_code"] != 0 or r["frames"] != 216 or (r["codec"] in ["H264", "Hevc", "Av1", "Vp9"] and r["known"] != 216) for r in summary):
        sys.exit(1)


if __name__ == "__main__":
    main()
