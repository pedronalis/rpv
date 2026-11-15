"""Build the pilot dataset under /media/SSD/IA/rpv-nn and its manifest.json.

  prep.py                 select sources, cut clips, write tiles (resumable per clip)
  prep.py --verify-manifest   re-check sources, files, counts and the disk ceiling

Run it through: python3 scripts/cpu-proof-guard.py --heavy -- uv run --project lab/nn lab/nn/prep.py
The library is read-only: nothing is written, renamed or deleted there.
"""
import argparse
import csv
import glob
import io
import json
import os
import random
import subprocess
import sys
from pathlib import Path

import cv2

sys.path.insert(0, str(Path(__file__).resolve().parent))
import degrade  # noqa: E402

OUT = Path("/media/SSD/IA/rpv-nn")
SET = OUT / "anime"
CEILING = 25 * 10 ** 9
MAX_STEP = 3.0
CLIP_SECONDS = 4
ANIMES = "/media/SSD/Animes/"
FFPROBE = "/home/linuxbrew/.linuxbrew/bin/ffprobe"

# (label, file glob, number of files to use, clips per file)
TRAIN = [
    ("Captain Harlock TV (BD)", ANIMES + "Captain Harlock - TV/*.mkv", 12, 3),
    ("Demon Slayer Infinity Castle (BD)", ANIMES + "Demon Slayer.Kimetsu no Yaiba Castelo Infinito*/*.mkv", 1, 22),
    ("The Boy and the Heron (BD)", ANIMES + "The.Boy.and.the.Heron.2023.1080p.BluRay*.mkv", 1, 22),
]
# Series that contribute nothing to training. No other anime in the library is a
# Blu-ray with step <= 3, so these are the cleanest streaming masters (step <= 3).
HELD_OUT_EPISODES = [
    ANIMES + "[[]Erai-raws[]] Ashita no Joe - 01 ~ 79*/*Ashita no Joe - 40 *.mkv",
    ANIMES + "TO.BE.HERO.X.S01.1080p*/*S01E13*.mkv",
    ANIMES + "GNOSIA.S01.1080p*/*S01E11*.mkv",
]
HELD_OUT_FILM = glob.glob("/media/SSD/Filmes/Double.Indemnity.1944*/*.mkv")[0]


def probe_step(path):
    binary = Path(os.environ["CARGO_TARGET_DIR"]) / "release/rpv-compression-probe"
    result = subprocess.run([str(binary), str(path), "9", "24"], capture_output=True, text=True, check=True)
    steps = [float(r["step"]) for r in csv.DictReader(io.StringIO(result.stdout)) if r["step"] != "unknown"]
    assert steps, f"no quantizer step for {path}"
    return sum(steps) / len(steps)


def stream_info(path):
    out = subprocess.run([FFPROBE, "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "stream=width,height,r_frame_rate,pix_fmt:format=duration", "-of", "json", str(path)],
                         capture_output=True, text=True, check=True).stdout
    data = json.loads(out)
    s = data["streams"][0]
    return dict(width=s["width"], height=s["height"], fps=s["r_frame_rate"], pix_fmt=s["pix_fmt"],
                duration=float(data["format"]["duration"]))


def file_id(path):
    st = Path(path).stat()
    return {"path": str(path), "size": st.st_size, "mtime_ns": st.st_mtime_ns}


def one(pattern):
    found = sorted(glob.glob(pattern))
    assert found, f"no match: {pattern}"
    return found


def select_sources():
    sources = []
    for label, pattern, count, clips in TRAIN:
        files = one(pattern)
        # Probe everything that matches, keep those at or under the step limit, spread the choice.
        steps = {f: probe_step(f) for f in files}
        good = [f for f in files if steps[f] <= MAX_STEP]
        assert len(good) >= count, f"{label}: only {len(good)} files with step <= {MAX_STEP}"
        picked = [good[round(i * (len(good) - 1) / max(1, count - 1))] for i in range(count)] if count > 1 else good[:1]
        for f in picked:
            sources.append(dict(file_id(f), label=label, role="train", step=round(steps[f], 3), clips=clips,
                                **stream_info(f)))
    return sources


def held_out():
    items = []
    for pattern in HELD_OUT_EPISODES:
        f = one(pattern)[0]
        items.append(dict(file_id(f), label="held-out anime episode", role="heldout-anime",
                          step=round(probe_step(f), 3), **stream_info(f)))
    if HELD_OUT_FILM:
        items.append(dict(file_id(HELD_OUT_FILM), label="held-out film", role="heldout-film",
                          step=round(probe_step(HELD_OUT_FILM), 3), **stream_info(HELD_OUT_FILM)))
    return items


def clip_starts(source, index):
    """Stratified positions inside the source, away from the first and last 8%."""
    lo, hi = source["duration"] * 0.08, source["duration"] * 0.92 - CLIP_SECONDS
    n = source["clips"]
    rng = random.Random(degrade.clip_seed("starts", source["path"], index))
    return [lo + (hi - lo) * (k + rng.random() * 0.8) / n for k in range(n)]


def build():
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "clips").mkdir(exist_ok=True)
    sources = select_sources()
    heldout = held_out()
    jobs = []
    for si, source in enumerate(sources):
        fps = source["fps"]
        num, den = (int(v) for v in fps.split("/"))
        frames = int(CLIP_SECONDS * num / den)
        w, h = source["width"] // 4 * 4, source["height"] // 4 * 4
        for ci, start in enumerate(clip_starts(source, si)):
            jobs.append((f"s{si:02d}c{ci:02d}", source, start, frames, w, h, fps))
    for clip_id, source, start, frames, w, h, fps in jobs:
        record_path = OUT / "clips" / f"{clip_id}.json"
        if record_path.exists():
            continue
        for attempt in range(3):
            record = degrade.process_clip(clip_id, source["path"], start + attempt * 7.0, frames, w, h, fps, SET,
                                          degrade.clip_seed(clip_id, attempt))
            record["attempt"] = attempt
            if record["tiles"]:
                break
        record_path.write_text(json.dumps(record))
        print(clip_id, len(record["tiles"]), record.get("rejected", ""), flush=True)
    write_manifest(sources, heldout, jobs)


def write_manifest(sources, heldout, jobs):
    records = [json.loads((OUT / "clips" / f"{job[0]}.json").read_text()) for job in jobs]
    kept = [r for r in records if r["tiles"]]
    manifest = {
        "set": "anime",
        "tile": degrade.TILE,
        "channel_order": "R=Y', G=Cb, B=Cr; 8-bit coded values, 4:4:4, chroma bilinear left siting",
        "sets": {"hr": "target tile 512x512", "lq1x": "degraded, same size", "lq2x": "degraded after 2x downscale, 256x256"},
        "max_step": MAX_STEP,
        "ceiling_bytes": CEILING,
        "sources": sources,
        "held_out": heldout,
        "clips": records,
        "tiles": sum(len(r["tiles"]) for r in kept),
        "rejected_clips": [r["clip"] for r in records if not r["tiles"]],
        "total_bytes": directory_bytes(),
    }
    (OUT / "manifest.json").write_text(json.dumps(manifest, indent=1))
    print("tiles", manifest["tiles"], "bytes", manifest["total_bytes"])
    assert manifest["total_bytes"] <= CEILING, "disk ceiling exceeded"


def directory_bytes():
    total = 0
    for root, _, files in os.walk(OUT):
        total += sum(os.stat(os.path.join(root, f)).st_size for f in files if f != "manifest.json")
    return total


def verify():
    problems = []
    manifest = json.loads((OUT / "manifest.json").read_text())
    for item in manifest["sources"] + manifest["held_out"]:
        try:
            st = os.stat(item["path"])
        except OSError:
            problems.append(f"missing source {item['path']}")
            continue
        if (st.st_size, st.st_mtime_ns) != (item["size"], item["mtime_ns"]):
            problems.append(f"source changed {item['path']}")
        if item["role"] != "heldout-film" and item["step"] > manifest["max_step"] and item["role"] == "train":
            problems.append(f"step above limit {item['path']}")
    expected = {k: set() for k in ("hr", "lq1x", "lq2x")}
    for record in manifest["clips"]:
        for name in record["tiles"]:
            for k in expected:
                expected[k].add(name)
    for k, names in expected.items():
        have = set(os.listdir(SET / k)) if (SET / k).exists() else set()
        if have != names:
            problems.append(f"{k}: {len(names - have)} missing, {len(have - names)} unexpected")
    if sum(len(r["tiles"]) for r in manifest["clips"]) != manifest["tiles"]:
        problems.append("tile count does not match the clip records")
    total = directory_bytes()
    if total != manifest["total_bytes"] or total > manifest["ceiling_bytes"]:
        problems.append(f"bytes {total} vs manifest {manifest['total_bytes']} / ceiling {manifest['ceiling_bytes']}")
    sample = random.Random(0).sample(sorted(expected["hr"]), min(60, len(expected["hr"]))) if expected["hr"] else []
    for name in sample:
        for k, size in (("hr", 512), ("lq1x", 512), ("lq2x", 256)):
            img = cv2.imread(str(SET / k / name), cv2.IMREAD_COLOR)
            if img is None or img.shape != (size, size, 3):
                problems.append(f"bad image {k}/{name}")
    for p in problems:
        print("VERIFY FAIL:", p)
    print("verify ok" if not problems else f"{len(problems)} problems", "tiles", manifest["tiles"], "bytes", total)
    return 1 if problems else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--verify-manifest", action="store_true")
    args = parser.parse_args()
    if args.verify_manifest:
        raise SystemExit(verify())
    build()
