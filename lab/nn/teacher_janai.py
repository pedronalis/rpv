"""AnimeJaNai target: every lightest-compression input tile redrawn 2x by the AnimeJaNai yardstick, as training target.

    teacher_janai.py [--root R] [--teacher T]   generate what is missing in R/anime/full-janai/tj-*, then record it
    teacher_janai.py --verify [N] [--seed S]    recompute N tiles drawn with seed S (default 10, 0), compare the bytes

Recipe per tile: anime/full-r1lchar/lq2x-light (256x256 coded Y'CbCr) -> BT.709 limited-range RGB (eval.py's
conversion, the one the yardstick is measured with), AnimeJaNai 2x in fp16 on the CPU, clip to [0, 1], back to coded
Y'CbCr at 512x512 (same PNG layout and file names as full-r1lchar/tin4-*). The target is the same at the three
compression levels: written once in tj-light, hard-linked into tj-medium and tj-current.
Variant: SD only for sources of at most 576 lines; every source of this set is taller, so the HD model draws all.
Lab only: the model stays in yardstick/, outside the repository; only its output becomes a target.
Exit 0 only when every tile is present and recorded; 75 when stopped by a signal (rerun resumes).
"""
import argparse
import json
import os
from pathlib import Path
import random
import signal
import sys
import time

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import eval as lab_eval  # noqa: E402
from teacher import EXIT_STOPPED, PROGRESS_SECONDS, present, read_tile, sha256, write_manifest, write_tile  # noqa: E402

ROOT = Path("/media/SSD/IA/rpv-nn")
TEACHER = "yardstick/2x_AnimeJaNai_HD_V3.1_Performance_SPANF3_b5f48_unshuffle_fp16.onnx"
SOURCE = "anime/full-r1lchar/lq2x-light"
FOLDER = "anime/full-janai"
LEVELS = ("light", "medium", "current")   # the first holds the files, the others are hard links to them
KEY = "janai_2x"
SD_MAX_HEIGHT = 576
THREADS = 4   # the CPU guard's share
RECIPE = ("full-r1lchar/lq2x-light coded Y'CbCr -> BT.709 limited RGB, AnimeJaNai 2x fp16 (onnxruntime, CPU), clip [0,1], "
          "-> coded Y'CbCr (R=Y', G=Cb, B=Cr) 512x512; one file per tile in tj-light, hard-linked into tj-medium and "
          "tj-current (bytes counts it once). HD model on every tile: SD is for sources of at most 576 lines and the "
          "sources of this set have {low} to {high}")
STOP = []  # signal numbers received


def load_teacher(path):
    """ycc tile (h, w, 3) uint8 -> its 2x redraw, same layout. The conversion is eval.py's yardstick_method."""
    import onnxruntime as ort
    options = ort.SessionOptions()
    options.intra_op_num_threads = THREADS
    session = ort.InferenceSession(str(path), options, providers=["CPUExecutionProvider"])
    name = session.get_inputs()[0].name

    def run(rgb):
        return session.run(None, {name: rgb.astype(np.float16)})[0].astype(np.float32)
    return lambda ycc: redraw(run, ycc)


def redraw(run, ycc):
    """run: float RGB (1, 3, h, w) in [0, 1] -> (1, 3, 2h, 2w)."""
    x = np.ascontiguousarray(lab_eval.ycc_to_rgb(ycc).transpose(2, 0, 1)[None])
    return lab_eval.rgb_to_ycc(np.clip(run(x)[0].transpose(1, 2, 0), 0, 1))


def heights(manifest):
    """(lowest, highest) source height; refuses a set that would need the SD model on some tiles."""
    lines = [s["height"] for s in manifest["sources"]]
    if min(lines) <= SD_MAX_HEIGHT:
        raise SystemExit(f"a source has {min(lines)} lines: the SD model per tile is not implemented")
    return min(lines), max(lines)


def repeat(out, name):
    """Hard-link the first level's tile into the others; a link that is already the same file is left alone."""
    first = out / f"tj-{LEVELS[0]}" / name
    for level in LEVELS[1:]:
        path = out / f"tj-{level}" / name
        if path.exists() and os.path.samefile(first, path):
            continue
        part = path.with_name(path.name + ".part")
        part.unlink(missing_ok=True)
        os.link(first, part)
        os.replace(part, path)


def tree_bytes(root):
    """Bytes under root, a hard-linked file counted once."""
    seen = {}
    for top, _, files in os.walk(root):
        for f in files:
            s = os.stat(os.path.join(top, f))
            seen[s.st_dev, s.st_ino] = s.st_size
    return sum(seen.values())


def tile_names(root):
    return sorted(p.name for p in (root / SOURCE).iterdir() if p.suffix == ".png")


def generate(root, teacher):
    source, out = root / SOURCE, root / FOLDER
    for level in LEVELS:
        (out / f"tj-{level}").mkdir(parents=True, exist_ok=True)
        for stale in (out / f"tj-{level}").glob("*.part"):
            stale.unlink()
    manifest = json.loads((root / "manifest.json").read_text())
    low, high = heights(manifest)
    names = tile_names(root)
    first = out / f"tj-{LEVELS[0]}"
    todo = [n for n in names if not present(first / n)]
    teacher_sha = sha256(teacher)
    recorded = manifest.get(KEY, {}).get("teacher_sha256")
    if recorded not in (None, teacher_sha):
        raise SystemExit(f"{FOLDER} was made by teacher {recorded}, not {teacher_sha}; refusing to mix")
    for name in names:
        if present(first / name):
            repeat(out, name)
    used, started, shown = tree_bytes(root), time.monotonic(), None
    print(f"{len(names) - len(todo)}/{len(names)} present, {len(todo)} to do", flush=True)
    apply = load_teacher(teacher) if todo else None
    for i, name in enumerate(todo):
        if STOP:
            print(f"stopped by signal {STOP[0]} after {i} tiles", flush=True)
            return EXIT_STOPPED
        estimate = 8 * (source / name).stat().st_size
        if used + estimate > manifest["ceiling_bytes"]:
            raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {estimate} would pass "
                             f"{manifest['ceiling_bytes']}")
        used += write_tile(first / name, apply(read_tile(source / name)))
        repeat(out, name)
        now = time.monotonic()
        if shown is None or now - shown >= PROGRESS_SECONDS or i + 1 == len(todo):
            rate = (i + 1) / (now - started)
            print(f"{len(names) - len(todo) + i + 1}/{len(names)} tiles, {rate:.2f} tiles/s, "
                  f"{(len(todo) - i - 1) / rate / 60:.1f} min left", flush=True)
            shown = now
    for level in LEVELS:
        have = sorted(p.name for p in (out / f"tj-{level}").iterdir())
        if have != names or not all(present(out / f"tj-{level}" / n) for n in names):
            raise SystemExit(f"tj-{level} does not hold exactly the {len(names)} tiles of {SOURCE}")
    manifest = json.loads((root / "manifest.json").read_text())
    manifest[KEY] = dict(folder=FOLDER, tiles=len(names), teacher=Path(teacher).name, teacher_sha256=teacher_sha,
                         recipe=RECIPE.format(low=low, high=high), bytes=sum((first / n).stat().st_size for n in names))
    write_manifest(root, manifest)
    print("complete:", json.dumps(manifest[KEY]), flush=True)
    return 0


def verify(root, teacher, count, seed=0):
    entry = json.loads((root / "manifest.json").read_text()).get(KEY)
    if not entry:
        print(f"VERIFY FAIL: no {KEY} entry in the manifest")
        return 1
    if sha256(teacher) != entry["teacher_sha256"]:
        print(f"VERIFY FAIL: teacher {teacher} does not match the manifest's {entry['teacher_sha256']}")
        return 1
    source, out = root / SOURCE, root / entry["folder"]
    names = tile_names(root)
    apply = load_teacher(teacher)
    drawn = random.Random(seed).sample(names, min(count, len(names)))
    scratch = out / ".verify.png"   # same encoder road as the stored file, so the bytes can be compared
    differing = []
    try:
        for name in drawn:
            write_tile(scratch, apply(read_tile(source / name)))
            again = scratch.read_bytes()
            for level in LEVELS:
                path = out / f"tj-{level}" / name
                if not present(path) or path.read_bytes() != again:
                    differing.append(f"tj-{level}/{name}")
    finally:
        scratch.unlink(missing_ok=True)
    print(f"verify {'FAIL' if differing else 'ok'}: {len(drawn)} tiles x {len(LEVELS)} levels, "
          f"{len(differing)} files differ byte for byte" + (f", first {differing[0]}" if differing else ""))
    return 1 if differing else 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--teacher", type=Path)
    ap.add_argument("--verify", type=int, nargs="?", const=10)
    ap.add_argument("--seed", type=int, default=0, help="--verify's draw; another seed checks other tiles")
    a = ap.parse_args(argv)
    teacher = a.teacher or a.root / TEACHER
    if a.verify is not None:
        return verify(a.root, teacher, a.verify, a.seed)
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, lambda n, _frame: STOP.append(n))
    return generate(a.root, teacher)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
