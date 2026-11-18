"""Build the pilot dataset under /media/SSD/IA/rpv-nn and its manifest.json.

  prep.py                 select sources, cut clips, write tiles (resumable per clip)
  prep.py --verify-manifest   re-check sources, files, counts and the disk ceiling
  prep.py --only lq2x     re-cut only the 2x degraded tiles (same clips, seeds and recipes) into a folder beside the
                          set, then swap it in by rename; hr, lq1x and clips/ are only read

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
REDRAW = SET / "hr-redraw"  # teacher.py's target, recorded under the manifest's hr_redraw key, outside total_bytes
CEILING = 25 * 10 ** 9
MAX_STEP = 3.0
CLIP_SECONDS = 4
ANIMES = "/media/SSD/Animes/"
FFPROBE = "/home/linuxbrew/.linuxbrew/bin/ffprobe"

LACIE = "/run/media/pedro/LaCIE NTFS/Animes/"
# Training contract: any file whose own probed step is <= MAX_STEP (Blu-ray or streaming master).
# (label, path prefix; "*" is appended, files below it are searched, files to use, clips per file)
TRAIN = [
    ("Jujutsu Kaisen 0", LACIE + "Jujutsu Kaisen 0 - [[]Chrl[]]", 1, 12),
    ("Demon Slayer Infinity Castle", ANIMES + "Demon Slayer.Kimetsu no Yaiba Castelo Infinito", 1, 12),
    ("The Boy and the Heron", ANIMES + "The.Boy.and.the.Heron.2023.1080p.BluRay", 1, 12),
    ("Paprika", LACIE + "Paprika.2006.1080p.BluRay.x264.Dual - By Tontom", 1, 10),
    ("Promare", LACIE + "Promare-Puromea.2019", 1, 10),
    ("Yoru wa Mijikashi Arukeyo Otome", LACIE + "[[]FênixSub[]]_Yoru_wa_Mijikashi_Arukeyo_Otome_", 1, 8),
    ("Ninja Scroll", LACIE + "Ninja Scroll 1993 Remux", 1, 8),
    ("Captain Harlock TV", ANIMES + "Captain Harlock - TV", 4, 2),
    ("Ishuzoku Reviewers", LACIE + "Ishuzoku Reviewers - S01 [[]BD - 1080p[]] [[]BRF[]]", 4, 3),
    ("Houseki no Kuni", LACIE + "[[]Seicher[]] Houseki no Kuni [[]BD 1080p FLAC[]]", 3, 2),
    ("Kaguya-sama S02", LACIE + "Kaguya-sama wa Kokurasetai - S02 [[]WEB-DL - 1080p[]] [[]BRF[]]", 4, 3),
    ("Ousama Ranking", LACIE + "Ousama Ranking - [[]Chrl[]]", 4, 3),
    ("Lupin the 3rd Part 6", LACIE + "Lupin.the.3rd.Part.6.S01.1080p.HMAX.WEB-DL", 4, 3),
    ("Cowboy Bebop", LACIE + "Cowboy.Bebop.Completo.1080p.NF.WEB-DL", 4, 2),
    ("Mahoutsukai no Yome", LACIE + "Mahoutsukai.no.Yome.1080p.CR.WEB-DL", 4, 3),
]
# The first build gave 9.5k tiles; these titles get more clips per file (appended, so earlier clips keep their ids).
EXTRA_CLIPS = {"Mahoutsukai no Yome": 1, "Kaguya-sama S02": 1, "Cowboy Bebop": 1, "Captain Harlock TV": 1,
               "Houseki no Kuni": 1, "One Punch Man S1": 1, "Jujutsu Kaisen 0": 2, "Promare": 2, "Ninja Scroll": 2,
               "Yoru wa Mijikashi Arukeyo Otome": 2}
# Used only for the files short titles could not supply (and only files that probe <= MAX_STEP).
RESERVES = [
    ("Shingeki no Kyojin S2", LACIE + "Shingeki_no_Kyojin_S2_BDRip_1080p", 3),
    ("One Punch Man S1", LACIE + "One Punch Man - S01 [[]BD 1080p[]]", 3),
]
# Series that contribute nothing to training. No other anime in the library is a
# Blu-ray with step <= 3, so these are the cleanest streaming masters (step <= 3).
HELD_OUT_EPISODES = [
    ANIMES + "[[]Erai-raws[]] Ashita no Joe - 01 ~ 79*/*Ashita no Joe - 40 *.mkv",
    ANIMES + "TO.BE.HERO.X.S01.1080p*/*S01E13*.mkv",
    ANIMES + "GNOSIA.S01.1080p*/*S01E11*.mkv",
]
HELD_OUT_FILM = glob.glob("/media/SSD/Filmes/Double.Indemnity.1944*/*.mkv")[0]
VIDEO = (".mkv", ".mp4", ".m2ts")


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


def bit_info(path):
    info = stream_info(path)
    return dict(info, bit_depth=10 if "10" in info["pix_fmt"] else 8)


def one(pattern):
    found = sorted(glob.glob(pattern))
    assert found, f"no match: {pattern}"
    return found


def candidate_files(prefix):
    """Video files under every folder or file that starts with prefix, in name order."""
    files = []
    for hit in sorted(glob.glob(prefix + "*")):
        if os.path.isdir(hit):
            files += sorted(os.path.join(root, f) for root, _, names in os.walk(hit) for f in names
                            if f.lower().endswith(VIDEO) and os.path.getsize(os.path.join(root, f)) > 10 ** 8)
        elif hit.lower().endswith(VIDEO):
            files.append(hit)
    assert files, f"no files for {prefix}"
    return files


def spread(files):
    """Evenly spread order: first the picks spread over the whole list, then the rest."""
    order, step = [], max(1, len(files) // 8)
    for offset in range(step):
        order += files[offset::step]
    return order


def take(label, prefix, count, clips, steps, skipped):
    """Up to `count` files (spread over the title) whose own probed step is <= MAX_STEP."""
    picked = []
    for f in spread(candidate_files(prefix)):
        if len(picked) == count:
            break
        if f not in steps:
            steps[f] = probe_step(f)
        if steps[f] > MAX_STEP:
            skipped.append((label, f, round(steps[f], 3)))
            continue
        info = stream_info(f)
        bits = 10 if "10" in info["pix_fmt"] else 8
        if info["height"] < 720:
            skipped.append((label, f, "below 720 lines"))
            continue
        picked.append(dict(file_id(f), label=label, role="train", step=round(steps[f], 3), clips=clips,
                           bit_depth=bits, **info))
    return picked


def select_sources():
    sources, steps, skipped, missing = [], {}, [], 0
    for label, prefix, count, clips in TRAIN:
        got = take(label, prefix, count, clips, steps, skipped)
        sources += got
        if len(got) < count:
            missing += count - len(got)
            print(f"SHORT {label}: {len(got)} of {count} files", flush=True)
    for label, prefix, clips in RESERVES:
        if missing:
            got = take(label, prefix, missing, clips, steps, skipped)
            sources += got
            missing -= len(got)
    return sources, skipped


def held_out():
    items = []
    for pattern in HELD_OUT_EPISODES:
        f = one(pattern)[0]
        items.append(dict(file_id(f), label="held-out anime episode", role="heldout-anime",
                          step=round(probe_step(f), 3), **bit_info(f)))
    if HELD_OUT_FILM:
        items.append(dict(file_id(HELD_OUT_FILM), label="held-out film", role="heldout-film",
                          step=round(probe_step(HELD_OUT_FILM), 3), **bit_info(HELD_OUT_FILM)))
    return items


def clip_starts(source, index):
    """Stratified positions inside the source, away from the first and last 8%."""
    lo, hi = source["duration"] * 0.08, source["duration"] * 0.92 - CLIP_SECONDS
    n = source["clips"]
    rng = random.Random(degrade.clip_seed("starts", source["path"], index))
    starts = [lo + (hi - lo) * (k + rng.random() * 0.8) / n for k in range(n)]
    extra = random.Random(degrade.clip_seed("extra", source["path"], index))
    return starts + [lo + (hi - lo) * extra.random() for _ in range(EXTRA_CLIPS.get(source["label"], 0))]


def drop_orphans(records_dir):
    """Tiles of a clip that was killed before its record was written are not part of the set."""
    known = {n for f in records_dir.glob("*.json") for n in json.loads(f.read_text())["tiles"]}
    for kind in ("hr", "lq1x", "lq2x"):
        folder = SET / kind
        for f in (folder.iterdir() if folder.exists() else []):
            if f.name not in known:
                f.unlink()


def build():
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "clips").mkdir(exist_ok=True)
    drop_orphans(OUT / "clips")
    selection = OUT / "selection.json"
    if selection.exists():   # probing is slow and deterministic: a resumed build keeps its selection
        sources, skipped = json.loads(selection.read_text())
    else:
        sources, skipped = select_sources()
        selection.write_text(json.dumps([sources, skipped]))
    heldout = held_out()
    jobs = []
    for si, source in enumerate(sources):
        fps = source["fps"]
        num, den = (int(v) for v in fps.split("/"))
        frames = int(CLIP_SECONDS * num / den)
        w, h = source["width"] // 4 * 4, source["height"] // 4 * 4
        for ci, start in enumerate(clip_starts(source, si)):
            jobs.append((f"s{si:02d}c{ci:02d}", source, start, frames, w, h, fps))
    used = directory_bytes()
    for clip_id, source, start, frames, w, h, fps in jobs:
        record_path = OUT / "clips" / f"{clip_id}.json"
        if record_path.exists():
            continue
        for attempt in range(3):
            record = degrade.process_clip(clip_id, source["path"], start + attempt * 7.0, frames, w, h, fps, SET,
                                          degrade.clip_seed(clip_id, attempt), bit_depth=source["bit_depth"])
            record["attempt"] = attempt
            if record["tiles"]:
                break
        record.update(label=source["label"], bit_depth=source["bit_depth"])
        text = json.dumps(record)
        record_path.write_text(text)
        used += record.get("bytes", 0) + len(text)
        print(clip_id, len(record["tiles"]), record.get("rejected", ""), used, flush=True)
        if used > CEILING:   # checked after every clip, not only at the end
            raise SystemExit(f"disk ceiling exceeded after {clip_id}: {used} > {CEILING}")
    write_manifest(sources, heldout, jobs, skipped)


def shares(records):
    tiles = {}
    for r in records:
        tiles[r["label"]] = tiles.get(r["label"], 0) + len(r["tiles"])
    total = sum(tiles.values()) or 1
    return {k: dict(tiles=v, share=round(v / total, 4)) for k, v in sorted(tiles.items(), key=lambda kv: -kv[1])}


def write_manifest(sources, heldout, jobs, skipped):
    records = [json.loads((OUT / "clips" / f"{job[0]}.json").read_text()) for job in jobs]
    kept = [r for r in records if r["tiles"]]
    manifest = {
        "set": "anime",
        "tile": degrade.TILE,
        "channel_order": "R=Y', G=Cb, B=Cr; 8-bit coded values, 4:4:4, chroma bilinear left siting",
        "bit_depth_rule": "10-bit sources: code8 = (code10 + 2) >> 2 clipped to 255; no dither; limited range kept as coded",
        "sets": {"hr": "target tile 512x512", "lq1x": "degraded, same size", "lq2x": "degraded after 1080p -> 540p, 256x256"},
        "max_step": MAX_STEP,
        "ceiling_bytes": CEILING,
        "sources": sources,
        "skipped_files": skipped,
        "held_out": heldout,
        "clips": records,
        "per_title": shares(kept),
        "tiles": sum(len(r["tiles"]) for r in kept),
        "rejected_clips": [r["clip"] for r in records if not r["tiles"]],
        "total_bytes": directory_bytes(),
    }
    (OUT / "manifest.json").write_text(json.dumps(manifest, indent=1))
    print("tiles", manifest["tiles"], "bytes", manifest["total_bytes"])
    assert manifest["total_bytes"] <= CEILING, "disk ceiling exceeded"


def directory_bytes(tops=None):
    """Bytes of the dataset itself: tiles and clip records (not the manifest, selection, hr-redraw or other folders)."""
    total = 0
    for top in tops or (SET, OUT / "clips"):
        for root, dirs, files in os.walk(top):
            dirs[:] = [d for d in dirs if Path(root, d) != REDRAW]
            total += sum(os.stat(os.path.join(root, f)).st_size for f in files)
    return total


def jobs_from_selection():
    sources, _ = json.loads((OUT / "selection.json").read_text())
    jobs = []
    for si, source in enumerate(sources):
        num, den = (int(v) for v in source["fps"].split("/"))
        frames = int(CLIP_SECONDS * num / den)
        w, h = source["width"] // 4 * 4, source["height"] // 4 * 4
        for ci, start in enumerate(clip_starts(source, si)):
            jobs.append((f"s{si:02d}c{ci:02d}", source, start, frames, w, h, source["fps"]))
    return jobs


def rebuild_lq2x():
    """Re-cut the lq2x tiles of every kept clip into OUT/lq2x-new/lq2x, then swap and update the manifest.

    The old folder moves to OUT/old-v1-lq2x (never deleted) and the old manifest to manifest.v1.json. A clip whose
    tiles change or whose alignment fails is reported and nothing is swapped."""
    work = OUT / "lq2x-new"
    (work / "records").mkdir(parents=True, exist_ok=True)
    problems = []
    for clip_id, source, start, frames, w, h, fps in jobs_from_selection():
        old = json.loads((OUT / "clips" / f"{clip_id}.json").read_text())
        if not old["tiles"]:
            continue
        done = work / "records" / f"{clip_id}.json"
        if done.exists():
            record = json.loads(done.read_text())
        else:
            attempt = old["attempt"]
            record = degrade.process_clip(clip_id, source["path"], start + attempt * 7.0, frames, w, h, fps, work,
                                          degrade.clip_seed(clip_id, attempt), bit_depth=source["bit_depth"],
                                          only="lq2x")
            done.write_text(json.dumps(record))
        status = record.get("rejected") or ("tiles differ from the set" if record["tiles"] != old["tiles"] else "ok")
        print(clip_id, len(record["tiles"]), status, flush=True)
        if status != "ok":
            problems.append(f"{clip_id}: {status}")
    if problems:
        print("NOT SWAPPED:", *problems, sep="\n  ")
        return 1
    manifest = json.loads((OUT / "manifest.json").read_text())
    have, want = len(os.listdir(work / "lq2x")), len(os.listdir(SET / "hr"))
    if have != want:
        print(f"NOT SWAPPED: {have} lq2x tiles against {want} hr tiles")
        return 1
    old_dir = OUT / "old-v1-lq2x"
    assert not old_dir.exists(), "old-v1-lq2x already exists"
    os.rename(SET / "lq2x", old_dir)
    os.rename(work / "lq2x", SET / "lq2x")
    if not (OUT / "manifest.v1.json").exists():
        (OUT / "manifest.v1.json").write_text((OUT / "manifest.json").read_text())
    for rec in manifest["clips"]:
        if not rec["tiles"]:
            continue
        new = json.loads((work / "records" / f"{rec['clip']}.json").read_text())
        rec["align_psnr"]["2x"] = new["align_psnr"]["2x"]
        rec["bytes"] = sum((SET / k / t).stat().st_size for k in ("hr", "lq1x", "lq2x") for t in rec["tiles"])
        rec["sha256"] = degrade.clip_digest(SET, rec["tiles"])
    manifest["lq2x_chroma"] = "v2: every scale filter of the 2x recipe carries explicit left chroma siting"
    manifest["total_bytes"] = directory_bytes()
    (OUT / "manifest.json").write_text(json.dumps(manifest, indent=1))
    print("swapped; tiles", manifest["tiles"], "bytes", manifest["total_bytes"])
    return 0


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
    total, redraw = directory_bytes(), directory_bytes((REDRAW,))
    if total != manifest["total_bytes"] or total + redraw > manifest["ceiling_bytes"]:
        problems.append(f"bytes {total} (+ {redraw} hr-redraw) vs manifest {manifest['total_bytes']} / "
                        f"ceiling {manifest['ceiling_bytes']}")
    if "hr_redraw" in manifest:
        have = {f for f in os.listdir(REDRAW) if os.path.getsize(REDRAW / f)} if REDRAW.exists() else set()  # 0 bytes: a reset
        if len(have) != manifest["tiles"] or have != expected["hr"] or redraw != manifest["hr_redraw"]["bytes"]:
            problems.append(f"hr-redraw: {len(have)} files for {manifest['tiles']} tiles, {redraw} bytes vs "
                            f"{manifest['hr_redraw']['bytes']}")
    for record in manifest["clips"]:
        if record["tiles"] and all((SET / k / t).exists() for k in expected for t in record["tiles"]):
            if degrade.clip_digest(SET, record["tiles"]) != record["sha256"]:
                problems.append(f"sha256 mismatch for clip {record['clip']}")
    sample = random.Random(0).sample(sorted(expected["hr"]), min(60, len(expected["hr"]))) if expected["hr"] else []
    for name in sample:
        for k, size in (("hr", 512), ("lq1x", 512), ("lq2x", 256)) + ((("hr-redraw", 512),) if "hr_redraw" in manifest else ()):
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
    parser.add_argument("--only", choices=["lq2x"])
    args = parser.parse_args()
    if args.only:
        raise SystemExit(rebuild_lq2x())
    if args.verify_manifest:
        raise SystemExit(verify())
    build()
