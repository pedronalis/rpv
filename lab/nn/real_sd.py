"""Real-source training pairs: tiles of decoded library frames and what an AnimeJaNai model draws on them.

    real_sd.py [--set sd] [--root R] [--teacher T] [--sd N] [--hd N]   select, cut, redraw what is missing, record it
    real_sd.py --set hd [--root R] [--teacher T] [--tiles N]           the same for the 1080-line set (see the end)
    real_sd.py [--set S] --verify [N] [--seed S]                       re-decode and redraw N tiles drawn with seed S
                                                                       (default 10, 0), compare the bytes

Why: on the 1080p-reduced inputs of the set the SD targets are as firm as the installed network; on real soft sources
(DVD 480p, 720p) the SD model is firmer. Training by imitation needs no clean source, only the real frame and the
teacher's drawing of it (plan 2026-12-04, step 3d2).

R/anime/real-sd/lq    256x256 tiles of real decoded frames, PNG with R=Y', G=Cb, B=Cr like every other set. The frame
                      is decoded the way gates.py's flicker gate decodes it (the picture the network sees in the
                      player): ffmpeg at the native size, 8-bit 4:4:4, chroma by swscale bicubic, no dither, nothing
                      cleaned before.
R/anime/real-sd/tjsd  the same names, 512x512: teacher_janai.py's SD Compact redraw of each tile.
R/anime/real-sd/records, selection.json   what was cut from where; the manifest's real_sd key sums them up.

Sources: every series folder of the library with files of at most 576 lines (class sd) or exactly 720 lines (class
720), minus EXCLUDED (the series of the vote and of the flicker gate). A file is used only when its stream and a
sample of its frames are flagged progressive; an interlaced file is listed in the manifest and not used. Frames are
drawn at seeded instants spread over up to EPISODES files per series; a frame that is near black, close to one
already kept from the same file, or combed (a telecined field pair inside a progressive stream) is skipped; tiles
follow degrade.py's rule (the best of 12 random positions, at most 4 per frame, Sobel score >= 6: no nearly flat tile).
The library is read-only. Lab only: the model stays in yardstick/, outside the repository.

--set hd (plan 2026-12-04, step 6a) writes R/anime/real-hd/{lq,t1b}, manifest key real_hd, for the 1x network: 512x512
tiles of frames of exactly 1080 lines and, under the same names and of the same size, teacher_janai.py's b1x target
(the HD model 2x, then the 2x2 mean). Out of it: the series of the votes, of the diagnosis of 06/12 and of the
held-out episodes, three known enlargements of SD masters, and every series whose frames lose almost nothing when
taken through 480 lines and back (through_sd(): an enlargement of an SD master, whatever the file says).
Exit 0 only when every tile is present and recorded; 75 when stopped by a signal (rerun resumes).
"""
import argparse
import json
import math
import os
from pathlib import Path
import random
import re
import signal
import subprocess
import sys
import time

import cv2
import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import degrade  # noqa: E402
import teacher_janai as tj  # noqa: E402
from teacher import EXIT_STOPPED, PROGRESS_SECONDS, present, read_tile, sha256, write_manifest, write_tile  # noqa: E402

ROOT = tj.ROOT
# EXCLUDED: the whole series stays out (the scenes of the vote, the shots of the flicker gate); matched against the
# lower-case path below the library root. ALIASES: folders of one series count as one series (substring of the
# lower-case folder name -> label). HEIGHTS: class -> (least, most) lines. TARGET: tiles wanted per class; the plan
# asked for 6000 + 3000 SD pairs and what was left under the 27 GB ceiling held about 5700, kept at 2 to 1.
# PAIR_BYTES: disk estimate of one pair (sd: 32 trial pairs measured 270 kB, lq 53 and target 217).
# SOFT_LIMIT: a series whose through_sd() median is above it is not used (None: no such test).
SETS = dict(
    sd=dict(
        FOLDER="anime/real-sd", KEY="real_sd", TEACHER=tj.VARIANTS["sd"].teacher, TARGET_DIR="tjsd", HALF=False,
        EXCLUDED={"Texhnolyze": "texhnolyze", "Kino no Tabi": "kino", "Geneshaft": "geneshaft",
                  "Gilgamesh": "gilgamesh", ".hack//Sign": "hack", "Bokurano": "bokurano", "Kurozuka": "kurozuka",
                  "Arslan Senki": "arslan"},
        ALIASES=(("gyakkyou burai kaiji", "Kaiji"), ("zatch bell", "Gash Bell"), ("gash bell", "Gash Bell"),
                 ("yu-gi-oh", "Yu-Gi-Oh"), ("x (1999)", "X"), ("[obscurerips] x", "X"), ("holic", "xxxHOLiC"),
                 ("[malkav animes] lupin iii", "Lupin III specials")),
        CLASSES=("sd", "720"), HEIGHTS={"sd": (0, tj.SD_MAX_HEIGHT), "720": (720, 720)},
        TARGET={"sd": 3800, "720": 1900}, FLAGS={"sd": "--sd", "720": "--hd"}, PREFIX={"sd": "sd", "720": "hd"},
        TILE=256, PAIR_BYTES=280_000, SEED="real-sd-v1", SOFT_LIMIT=None,
        RECIPE=("library frame decoded by ffmpeg at its own size, 8-bit 4:4:4 (scale flags=bicubic, sws_dither none: "
                "gates.py's flicker-gate road), nothing cleaned before; 256x256 tiles at even positions, "
                "degrade.py's detail rule (Sobel score >= {score}); target = teacher_janai.py's redraw by the SD "
                "Compact model on every tile, the 720-line ones included, 512x512; PNG R=Y', G=Cb, B=Cr")),
    hd=dict(
        FOLDER="anime/real-hd", KEY="real_hd", TEACHER=tj.VARIANTS["b1x"].teacher, TARGET_DIR="t1b", HALF=True,
        EXCLUDED={"Arslan Senki": "arslan", "Mushoku Tensei": "mushoku", "Sousou no Frieren": "frieren",
                  "Kill la Kill": "kill la kill", "Lazarus": "lazarus", "Samurai Champloo": "champloo",
                  "Texhnolyze": "texhnolyze", "Kino no Tabi": "kino no tabi", "Kino's Journey": "kino's journey",
                  "Geneshaft": "geneshaft", "Gilgamesh": "gilgamesh", ".hack//Sign": "hack sign",
                  "Bokurano": "bokurano", "Kurozuka": "kurozuka",
                  # the held-out episodes of the set
                  "Ashita no Joe": "ashita no joe", "To Be Hero X": "to.be.hero.x", "Gnosia": "gnosia",
                  # enlargements of SD masters known by name; the others fall to SOFT_LIMIT
                  "Gantz": "gantz", "Sailor Moon": "sailor moon", "InuYasha": "inuyasha",
                  # not a series: a making-of with live action, a folder of repaired files of several series
                  "The Leveling of Solo Leveling": "the.leveling.of", "_reparados": "_reparados"},
        ALIASES=(("ajin", "Ajin"), ("black clover", "Black Clover"), ("claymore", "Claymore"),
                 ("code geass", "Code Geass"), ("cowboy", "Cowboy Bebop"), ("dorohedoro", "Dorohedoro"),
                 ("golden kamuy", "Golden Kamuy"), ("great pretender", "Great Pretender"),
                 ("great.pretender", "Great Pretender"), ("kekkai sensen", "Kekkai Sensen"),
                 ("lupin iii", "Lupin III"), ("lupin.the.3rd", "Lupin III"), ("one punch man", "One Punch Man"),
                 ("shingeki no kyojin", "Shingeki no Kyojin"), ("shingeki_no_kyojin", "Shingeki no Kyojin"),
                 ("space dandy", "Space Dandy"), ("steins;gate", "Steins;Gate"), ("solo.leveling", "Solo Leveling"),
                 ("kimetsu", "Kimetsu no Yaiba"), ("demon slayer", "Kimetsu no Yaiba"),
                 ("mahoutsukai", "Mahoutsukai no Yome"), ("gurren lagann", "Tengen Toppa Gurren Lagann"),
                 ("shingeki no bahamut", "Shingeki no Bahamut"), ("fate", "Fate"),
                 ("jujutsu kaisen", "Jujutsu Kaisen"), ("evangelion", "Evangelion")),
        CLASSES=("1080",), HEIGHTS={"1080": (1080, 1080)}, TARGET={"1080": 6000}, FLAGS={"1080": "--tiles"},
        PREFIX={"1080": "fh"}, TILE=512, PAIR_BYTES=520_000, SEED="real-hd-v1", SOFT_LIMIT=0.83,
        RECIPE=("library frame of 1080 lines decoded by ffmpeg at its own size, 8-bit 4:4:4 (scale flags=bicubic, "
                "sws_dither none: gates.py's flicker-gate road), nothing cleaned before; 512x512 tiles at even "
                "positions, degrade.py's detail rule (Sobel score >= {score}); target = teacher_janai.py's b1x "
                "target of the tile (AnimeJaNai HD 2x, mean of each 2x2 block in float RGB), 512x512; PNG R=Y', "
                "G=Cb, B=Cr")),
)
VIDEO = (".mkv", ".mp4", ".avi", ".ogm", ".m2ts", ".m4v", ".mov", ".wmv")
LIBRARY = ("/media/Backup HD/Animes", "/media/SSD/Animes", "/run/media/pedro/LaCIE NTFS/Animes")
FFPROBE = "/home/linuxbrew/.linuxbrew/bin/ffprobe"
EPISODES = 8          # files per series and class
PROBE_LIMIT = 40      # files probed per series while looking for them
PROBE_MISSES = 8      # a series is left when this many files in a row, from the first, are of another height
FRAMES_PER_FILE = 24  # instants tried per file
PER_FRAME = 4
MIN_SCORE = 6.0       # degrade.py's flat-tile limit
MIN_SECONDS = 120
COMB_LIMIT = 0.2      # share of the vertical detail that alternates line by line; see combing()
SOFT_FILES, SOFT_FRAMES = 2, 3   # files per series and frames per file measured by through_sd()
STOP = []


def use(name):
    """Make one of SETS the module's set: its entries become the module's constants."""
    globals().update(SETS[name], SET=name)


use("sd")


def class_of(height):
    return next((kind for kind, (least, most) in HEIGHTS.items() if least <= height <= most), None)


def excluded(relative):
    low = relative.lower()
    return next((name for name, mark in EXCLUDED.items() if mark in low), None)


def label_of(top):
    low = top.lower()
    for mark, label in ALIASES:
        if mark in low:
            return label
    return Path(top).stem if low.endswith(VIDEO) else top


def library_series(roots=LIBRARY):
    """label -> sorted video files; ({excluded series: file count})."""
    series, left_out = {}, {}
    for root in roots:
        for top in sorted(os.listdir(root)):
            path = os.path.join(root, top)
            files = ([os.path.join(t, f) for t, _, fs in os.walk(path) for f in fs if f.lower().endswith(VIDEO)]
                     if os.path.isdir(path) else [path] if top.lower().endswith(VIDEO) else [])
            for f in files:
                name = excluded(os.path.relpath(f, root))
                if name:
                    left_out[name] = left_out.get(name, 0) + 1
                else:
                    series.setdefault(label_of(top), []).append(f)
    return {k: sorted(v) for k, v in sorted(series.items())}, left_out


def probe(path):
    """Stream facts of a file, or None when it cannot be read."""
    try:
        out = subprocess.run([FFPROBE, "-v", "error", "-select_streams", "v:0", "-show_entries",
                              "stream=width,height,field_order,pix_fmt:format=duration", "-of", "json", path],
                             capture_output=True, text=True, check=True, timeout=120).stdout
        data = json.loads(out)
        s = data["streams"][0]
        return dict(width=s["width"], height=s["height"], pix_fmt=s["pix_fmt"],
                    duration=float(data["format"]["duration"]), field_order=s.get("field_order", "unknown"))
    except (subprocess.SubprocessError, KeyError, IndexError, ValueError):
        return None


def is_progressive(path, info):
    """The stream's field order and 12 frames decoded at 30% of the file both say progressive."""
    if info["field_order"] not in ("progressive", "unknown"):
        return False
    try:
        frames = subprocess.run([FFPROBE, "-v", "error", "-select_streams", "v:0", "-read_intervals",
                                 f"{info['duration'] * 0.3:.0f}%+#12", "-show_entries", "frame=interlaced_frame",
                                 "-of", "csv=p=0", path], capture_output=True, text=True, check=True, timeout=120).stdout
    except subprocess.SubprocessError:
        return False
    flags = [line.strip(", ") for line in frames.split()]
    return bool(flags) and "1" not in flags


def select(series):
    """(sources, interlaced): up to EPISODES progressive files per series and class, found in a seeded order. A series
    whose first PROBE_MISSES files are all of another height is left."""
    sources, interlaced = [], []
    for label, files in series.items():
        order = list(files)
        random.Random(degrade.clip_seed(SEED, "files", label)).shuffle(order)
        found, misses = {c: 0 for c in CLASSES}, 0
        for path in order[:PROBE_LIMIT]:
            if all(n == EPISODES for n in found.values()) or (misses == PROBE_MISSES and not any(found.values())):
                break
            info = probe(path)
            kind = info and class_of(info["height"])
            misses += not kind
            if not kind or found[kind] == EPISODES or info["duration"] < MIN_SECONDS \
                    or min(info["width"], info["height"]) < TILE:
                continue
            if not is_progressive(path, info):
                interlaced.append(path)
                continue
            st = os.stat(path)
            sources.append(dict(label=label, kind=kind, path=path, size=st.st_size, mtime_ns=st.st_mtime_ns,
                                **{k: info[k] for k in ("width", "height", "pix_fmt", "duration")}))
            found[kind] += 1
        print(f"select {label}: {found}", flush=True)
    return sources, interlaced


def decode_frame(path, at, width, height):
    """One frame as (h, w, 3) coded Y'CbCr: gates.py's read_frames command at the file's own size."""
    raw = subprocess.run([degrade.FFMPEG, "-v", "error", "-threads", "4", "-ss", f"{at:.3f}", "-i", path, "-map",
                          "0:v:0", "-frames:v", "1", "-an", "-sn", "-vf", f"scale={width}:{height}:flags=bicubic",
                          "-sws_dither", "none", "-pix_fmt", "yuv444p", "-f", "rawvideo", "-"],
                         capture_output=True, timeout=300).stdout
    if len(raw) != width * height * 3:
        return None
    return np.frombuffer(raw, np.uint8).reshape(3, height, width).transpose(1, 2, 0)


def combing(luma):
    """Share of the vertical detail that alternates line by line. A row lying outside its two neighbours, summed, over
    the summed row-to-row step. Measured on the library: 0.00 to 0.14 on progressive files (144 frames of 12 series),
    0.31 to 0.34 on a file flagged interlaced."""
    y = luma.astype(np.float32)
    a, b, c = y[:-2], y[1:-1], y[2:]
    outside = np.maximum(0, np.minimum(np.abs(b - a), np.abs(b - c)) - 2) * (((b - a) * (b - c)) > 0)
    steps = np.maximum(0, np.abs(b - a) - 2)
    return float(outside.sum() / max(steps.sum(), 1.0))


def through_sd(luma):
    """Share of the stroke firmness (mean of the highest 1% of the luma gradient) that is left after the frame goes
    through 480 lines and back (area mean down, bicubic up). A drawing with hard edges at 1080 lines keeps 0.71, the
    same drawing enlarged from 480 lines 0.85. On the library (06/12, 57 series): 0.69 to 0.80 for the series drawn
    for HD, 0.84 to 0.92 for the known enlargements (InuYasha 0.84, Gantz 0.92), hence SOFT_LIMIT 0.83."""
    y = luma.astype(np.float32)
    h, w = y.shape
    small = cv2.resize(y, (round(w * 480 / h / 2) * 2, 480), interpolation=cv2.INTER_AREA)
    back = cv2.resize(small, (w, h), interpolation=cv2.INTER_CUBIC)

    def firmness(picture):
        g = np.hypot(cv2.Sobel(picture, cv2.CV_32F, 1, 0, ksize=3), cv2.Sobel(picture, cv2.CV_32F, 0, 1, ksize=3)) / 8
        return float(np.sort(g, axis=None)[-max(1, g.size // 100):].mean())
    return firmness(back) / max(firmness(y), 1e-6)


def drop_soft(sources):
    """(sources of the series that pass, {label: median through_sd()}, labels left out). A series is measured on
    SOFT_FRAMES frames of its first SOFT_FILES files; near-black or flat frames do not count."""
    by_label, measured, soft = {}, {}, []
    for s in sources:
        by_label.setdefault(s["label"], []).append(s)
    for label, files in by_label.items():
        values = []
        for source in files[:SOFT_FILES]:
            got = 0
            for at in instants(source)[:SOFT_FRAMES * 2]:
                if STOP:
                    return sources, measured, soft
                frame = decode_frame(source["path"], at, source["width"], source["height"])
                if frame is None or frame[..., 0].mean() < 24 or frame[..., 0].std() < 6:
                    continue
                values.append(through_sd(frame[..., 0]))
                got += 1
                if got == SOFT_FRAMES:
                    break
        if values:
            measured[label] = round(float(np.median(values)), 3)
            if measured[label] > SOFT_LIMIT:
                soft.append(label)
        print(f"through 480 lines {label}: {measured.get(label)}{' (left out)' if label in soft else ''}", flush=True)
    return [s for s in sources if s["label"] not in soft], measured, soft


def instants(source):
    """FRAMES_PER_FILE seeded instants, one per slice of the file between 8% and 92%, in a seeded order."""
    rng = random.Random(degrade.clip_seed(SEED, "instants", os.path.basename(source["path"]), source["size"]))
    lo, hi = source["duration"] * 0.08, source["duration"] * 0.92
    out = [lo + (hi - lo) * (k + rng.random()) / FRAMES_PER_FILE for k in range(FRAMES_PER_FILE)]
    rng.shuffle(out)
    return out


def pick_tiles(luma, rng):
    """degrade.py's choice on a real frame: the best of 3 * PER_FRAME random even positions, apart, not nearly flat."""
    h, w = luma.shape
    candidates = []
    for _ in range(PER_FRAME * 3):
        x = rng.randrange(0, (w - TILE) // 2 + 1) * 2
        y = rng.randrange(0, (h - TILE) // 2 + 1) * 2
        candidates.append((degrade.tile_score(luma[y:y + TILE, x:x + TILE]), x, y))
    candidates.sort(reverse=True)
    chosen = []
    for score, x, y in candidates:
        if score < MIN_SCORE or len(chosen) == PER_FRAME:
            break
        if all(abs(x - cx) >= TILE // 2 or abs(y - cy) >= TILE // 2 for cx, cy in chosen):
            chosen.append((x, y))
    return chosen


def cut_series(out, index, files, quota):
    """Cut up to quota tiles from one series' files, one frame per file in turn. Returns the record."""
    turns = [dict(source=s, left=instants(s), smalls=[], number=n) for n, s in enumerate(files)]
    rng = random.Random(degrade.clip_seed(SEED, "tiles", files[0]["label"], files[0]["kind"]))
    record = dict(label=files[0]["label"], kind=files[0]["kind"], quota=quota, tiles=[], frames=[], skipped={})
    kind = PREFIX[files[0]["kind"]]

    def skip(why):
        record["skipped"][why] = record["skipped"].get(why, 0) + 1

    while len(record["tiles"]) < quota and any(t["left"] for t in turns) and not STOP:
        for turn in turns:
            if len(record["tiles"]) >= quota or STOP:
                break
            if not turn["left"]:
                continue
            source, at = turn["source"], turn["left"].pop(0)
            frame = decode_frame(source["path"], at, source["width"], source["height"])
            if frame is None:
                skip("no frame")
                continue
            luma = frame[..., 0]
            small = cv2.resize(luma, (luma.shape[1] // 8, luma.shape[0] // 8), interpolation=cv2.INTER_AREA)
            small = small.astype(np.float32)
            if small.mean() < 24 or small.std() < 6:
                skip("dark or flat frame")
                continue
            if any(np.abs(small - other).mean() < 2.0 for other in turn["smalls"]):
                skip("repeated frame")
                continue
            comb = combing(luma)
            if comb > COMB_LIMIT:
                skip("combed frame")
                continue
            turn["smalls"].append(small)
            spots = pick_tiles(luma, rng)[:quota - len(record["tiles"])]
            if not spots:
                skip("no tile with detail")
                continue
            record["frames"].append(dict(file=turn["number"], at=round(at, 3), combing=round(comb, 3)))
            for x, y in spots:
                name = f"{kind}{index:02d}f{turn['number']:02d}_t{round(at * 1000):08d}_{x:04d}_{y:04d}.png"
                write_tile(out / "lq" / name, np.ascontiguousarray(frame[y:y + TILE, x:x + TILE]))
                record["tiles"].append(name)
    return record


def series_of(sources):
    """[(kind, label, files)] in the order they are cut: within a class, the series with fewer files first, so that
    what a short series cannot give is shared among the longer ones."""
    groups = {}
    for s in sources:
        groups.setdefault((s["kind"], s["label"]), []).append(s)
    ordered = sorted(groups.items(), key=lambda g: (CLASSES.index(g[0][0]), len(g[1]), g[0][1]))
    return [(kind, label, files) for (kind, label), files in ordered]


def record_path(out, kind, index):
    return out / "records" / f"{kind}-{index:02d}.json"


def cut(root, targets, manifest):
    out = root / FOLDER
    for sub in ("lq", TARGET_DIR, "records"):
        (out / sub).mkdir(parents=True, exist_ok=True)
    selection = out / "selection.json"
    if selection.exists():   # probing is slow: a resumed run keeps its selection
        chosen = json.loads(selection.read_text())
    else:
        series, left_out = library_series()
        sources, interlaced = select(series)
        chosen = dict(sources=sources, interlaced=interlaced, left_out=left_out, targets=targets)
        if SOFT_LIMIT is not None:
            chosen["sources"], chosen["through_sd"], chosen["soft"] = drop_soft(sources)
            if STOP:   # a stop cuts the measure short: nothing is kept, the next run selects again
                print(f"stopped by signal {STOP[0]} during the selection", flush=True)
                return None
        selection.write_text(json.dumps(chosen, indent=1))
    if chosen["targets"] != targets:
        raise SystemExit(f"{selection} was made for {chosen['targets']}, not {targets}; refusing to mix")
    for s in chosen["sources"]:
        assert not excluded(s["path"]), s["path"]
    groups = series_of(chosen["sources"])
    known = {n for f in (out / "records").glob("*.json") for n in json.loads(f.read_text())["tiles"]}
    for sub in ("lq", TARGET_DIR):   # tiles of a series that was killed before its record are not part of the set
        for f in (out / sub).iterdir():
            if f.name not in known:
                f.unlink()
    used, missing = tj.tree_bytes(root), sum(targets.values()) - len(known)
    if used + missing * PAIR_BYTES > manifest["ceiling_bytes"]:
        raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {missing * PAIR_BYTES} for {missing} pairs "
                         f"would pass {manifest['ceiling_bytes']}; "
                         f"{max(0, (manifest['ceiling_bytes'] - used) // PAIR_BYTES)} more pairs fit")
    for kind in CLASSES:
        mine = [(i, g) for i, g in enumerate(groups) if g[0] == kind]
        done = 0
        for position, (index, (_, label, files)) in enumerate(mine):
            path = record_path(out, kind, index)
            if not path.exists():
                quota = math.ceil((targets[kind] - done) / (len(mine) - position))
                record = cut_series(out, index, files, quota)
                if STOP:
                    print(f"stopped by signal {STOP[0]} inside {label}", flush=True)
                    return None
                part = path.with_suffix(".part")
                part.write_text(json.dumps(record))
                os.replace(part, path)
                print(f"{kind} {label}: {len(record['tiles'])}/{quota} tiles, {len(record['frames'])} frames, "
                      f"skipped {record['skipped']}", flush=True)
            done += len(json.loads(path.read_text())["tiles"])
    return chosen, groups


def load_teacher(teacher):
    return tj.load_teacher_half(teacher) if HALF else tj.load_teacher(teacher)


def redraw_all(root, teacher, manifest):
    out = root / FOLDER
    for stale in list((out / TARGET_DIR).glob("*.part")) + list((out / "lq").glob("*.part")):
        stale.unlink()
    names = sorted(p.name for p in (out / "lq").iterdir())
    todo = [n for n in names if not present(out / TARGET_DIR / n)]
    used, started, shown = tj.tree_bytes(root), time.monotonic(), None
    print(f"{len(names) - len(todo)}/{len(names)} redrawn, {len(todo)} to do", flush=True)
    apply = load_teacher(teacher) if todo else None
    for i, name in enumerate(todo):
        if STOP:
            print(f"stopped by signal {STOP[0]} after {i} tiles", flush=True)
            return None
        estimate = 8 * (out / "lq" / name).stat().st_size
        if used + estimate > manifest["ceiling_bytes"]:
            raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {estimate} would pass "
                             f"{manifest['ceiling_bytes']}")
        used += write_tile(out / TARGET_DIR / name, apply(read_tile(out / "lq" / name)))
        now = time.monotonic()
        if shown is None or now - shown >= PROGRESS_SECONDS or i + 1 == len(todo):
            rate = (i + 1) / (now - started)
            print(f"{len(names) - len(todo) + i + 1}/{len(names)} tiles, {rate:.2f} tiles/s, "
                  f"{(len(todo) - i - 1) / rate / 60:.1f} min left", flush=True)
            shown = now
    return names


def entry_of(root, teacher, teacher_sha, chosen, groups, names):
    out = root / FOLDER
    per, sources, tiles_of = {k: {} for k in CLASSES}, [], {}
    for index, (kind, label, files) in enumerate(groups):
        record = json.loads(record_path(out, kind, index).read_text())
        per[kind][label] = len(record["tiles"])
        for number, s in enumerate(files):
            mark = f"f{number:02d}_"
            sources.append(dict(s, tiles=sum(mark in n for n in record["tiles"]),
                                instants=[f["at"] for f in record["frames"] if f["file"] == number]))
        for name in record["tiles"]:
            tiles_of[name] = kind
    assert sorted(tiles_of) == names, "records and lq/ disagree"
    soft = {} if SOFT_LIMIT is None else dict(
        soft_limit=SOFT_LIMIT, soft_series_not_used={k: chosen["through_sd"][k] for k in chosen["soft"]},
        through_sd=("share of the stroke firmness (mean of the highest 1% of the luma gradient) left after the frame "
                    f"goes through 480 lines and back; median of {SOFT_FILES} files x {SOFT_FRAMES} frames per "
                    "series; a series above soft_limit is an enlargement of an SD master and is not used"),
        through_sd_of_the_series_used={k: v for k, v in chosen["through_sd"].items() if k not in chosen["soft"]})
    return dict(
        folder=FOLDER, lq="lq", target=TARGET_DIR, tile=TILE, tiles=len(names), seed=SEED, targets=chosen["targets"],
        classes={k: dict(tiles=sum(per[k].values()), series=len(per[k]), per_series=per[k]) for k in CLASSES},
        teacher=Path(teacher).name, teacher_sha256=teacher_sha,
        recipe=RECIPE.format(score=MIN_SCORE),
        frames=("progressive files only (stream field order and 12 sampled frames); frames with combing above "
                f"{COMB_LIMIT} skipped"),
        excluded_series=sorted(EXCLUDED), excluded_files=chosen["left_out"], interlaced_not_used=chosen["interlaced"],
        sources=sources, **soft,
        bytes=sum((out / sub / n).stat().st_size for sub in ("lq", TARGET_DIR) for n in names))


def generate(root, teacher, targets):
    manifest = json.loads((root / "manifest.json").read_text())
    teacher_sha = sha256(teacher)
    recorded = manifest.get(KEY, {}).get("teacher_sha256")
    if recorded not in (None, teacher_sha):
        raise SystemExit(f"{FOLDER} was made by teacher {recorded}, not {teacher_sha}; refusing to mix")
    done = cut(root, targets, manifest)
    names = done and redraw_all(root, teacher, manifest)
    if not names:
        return EXIT_STOPPED
    chosen, groups = done
    out = root / FOLDER
    if sorted(p.name for p in (out / TARGET_DIR).iterdir()) != names \
            or not all(present(out / TARGET_DIR / n) for n in names):
        raise SystemExit(f"{FOLDER}/{TARGET_DIR} does not hold exactly the {len(names)} tiles of lq")
    manifest = json.loads((root / "manifest.json").read_text())
    manifest[KEY] = entry_of(root, teacher, teacher_sha, chosen, groups, names)
    write_manifest(root, manifest)
    brief = {k: v for k, v in manifest[KEY].items()
             if k not in ("sources", "interlaced_not_used", "through_sd_of_the_series_used")}
    print("complete:", json.dumps(brief), flush=True)
    return 0


def verify(root, teacher, count, seed=0):
    entry = json.loads((root / "manifest.json").read_text()).get(KEY)
    if not entry:
        print(f"VERIFY FAIL: no {KEY} entry in the manifest")
        return 1
    if sha256(teacher) != entry["teacher_sha256"]:
        print(f"VERIFY FAIL: teacher {teacher} does not match the manifest's {entry['teacher_sha256']}")
        return 1
    out = root / entry["folder"]
    groups = series_of(json.loads((out / "selection.json").read_text())["sources"])
    names = sorted(p.name for p in (out / "lq").iterdir())
    drawn = random.Random(seed).sample(names, min(count, len(names)))
    apply = load_teacher(teacher)
    scratch = out / ".verify.png"   # same encoder road as the stored file, so the bytes can be compared
    differing = []
    try:
        for name in drawn:
            head, at, x, y = name[:-4].split("_")
            index, number = re.fullmatch(r"[a-z]+(\d+)f(\d+)", head).groups()
            source = groups[int(index)][2][int(number)]
            frame = decode_frame(source["path"], int(at[1:]) / 1000, source["width"], source["height"])
            tile = np.ascontiguousarray(frame[int(y):int(y) + TILE, int(x):int(x) + TILE])
            for sub, picture in (("lq", tile), (TARGET_DIR, apply(tile))):
                write_tile(scratch, picture)
                if scratch.read_bytes() != (out / sub / name).read_bytes():
                    differing.append(f"{sub}/{name}")
    finally:
        scratch.unlink(missing_ok=True)
    print(f"verify {'FAIL' if differing else 'ok'}: {len(drawn)} tiles x (lq, {TARGET_DIR}), "
          f"{len(differing)} files differ byte for byte" + (f", first {differing[0]}" if differing else ""))
    return 1 if differing else 0


def main(argv):
    which = argparse.ArgumentParser(add_help=False)
    which.add_argument("--set", choices=sorted(SETS), default="sd")
    use(which.parse_known_args(argv)[0].set)
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter,
                                 parents=[which])
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--teacher", type=Path, help="default: the set's model under ROOT/yardstick")
    for kind in CLASSES:
        least, most = HEIGHTS[kind]
        ap.add_argument(FLAGS[kind], dest=f"want_{kind}", type=int, default=TARGET[kind],
                        help=f"tiles wanted from sources of {least} to {most} lines")
    ap.add_argument("--verify", type=int, nargs="?", const=10)
    ap.add_argument("--seed", type=int, default=0, help="--verify's draw; another seed checks other tiles")
    a = ap.parse_args(argv)
    teacher = a.teacher or a.root / TEACHER
    if a.verify is not None:
        return verify(a.root, teacher, a.verify, a.seed)
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, lambda n, _frame: STOP.append(n))
    return generate(a.root, teacher, {kind: getattr(a, f"want_{kind}") for kind in CLASSES})


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
