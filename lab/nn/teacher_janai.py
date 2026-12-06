"""AnimeJaNai target: every lightest-compression input tile redrawn 2x by the AnimeJaNai yardstick, as training target.

    teacher_janai.py [--variant hd|sd|b1x] [--root R] [--teacher T]   generate what is missing, then record it
    teacher_janai.py [--variant hd|sd|b1x] --verify [N] [--seed S]    recompute N tiles drawn with seed S (default 10,
                                                                      0), compare the bytes

Recipe per tile: anime/full-r1lchar/lq2x-light (256x256 coded Y'CbCr) -> BT.709 limited-range RGB (eval.py's
conversion, the one the yardstick is measured with), AnimeJaNai 2x in fp16 on the CPU, clip to [0, 1], back to coded
Y'CbCr at 512x512 (same PNG layout and file names as full-r1lchar/tin4-*). The target is the same at the three
compression levels: written once in <prefix>-light, hard-linked into <prefix>-medium and <prefix>-current.
Variants, both under R/anime/full-janai:
  hd  tj-*, manifest key janai_2x: the HD model, AnimeJaNai's own choice for sources taller than 576 lines (every
      source of this set); it refuses a set with a shorter source.
  sd  tjsd-*, manifest key janai_sd_2x: the SD Compact model on every tile, by choice: it draws a firmer line than
      the HD model and than the installed network (plan 2026-12-04, step 3d). Same input layout as the HD model.
  b1x t1b, manifest key janai_1x_b: the target of the 1x network (plan 2026-12-04, step 6a), paired with the inputs of
      anime/lq1x. Drawn from the clean tile of anime/hr (512x512, same names): the HD model 2x on it, then the mean of
      each 2x2 block in float RGB, a target of the input's size. Drawn from lq1x itself (x264 crf 32 then x265 crf 29)
      the target kept the block grid: period 8 at 1.210 against a limit of 1.167; from anime/hr 1.133 against 1.140
      (target_meter.py, 06/12). Target B of the 1080-line diagnosis of 06/12: reducing first and redrawing after (target
      A) wiped the grain; the SD model doubled the speckle.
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
SOURCE = "anime/full-r1lchar/lq2x-light"
FOLDER = "anime/full-janai"
LEVELS = ("light", "medium", "current")   # the first holds the files, the others are hard links to them
SD_MAX_HEIGHT = 576
THREADS = 4   # the CPU guard's share
RECIPE = ("full-r1lchar/lq2x-light coded Y'CbCr -> BT.709 limited RGB, AnimeJaNai 2x fp16 (onnxruntime, CPU), clip [0,1], "
          "-> coded Y'CbCr (R=Y', G=Cb, B=Cr) 512x512; one file per tile in {prefix}-light, hard-linked into "
          "{prefix}-medium and {prefix}-current (bytes counts it once). ")


class Variant:
    """levels: the folders <prefix>-<level> (None: the folder <prefix> alone). half: 2x2 mean after the redraw."""

    def __init__(self, teacher, prefix, key, choice, any_height, source=SOURCE, levels=LEVELS, half=False, recipe=RECIPE):
        self.teacher, self.prefix, self.key, self.any_height = teacher, prefix, key, any_height
        self.source, self.levels, self.half = source, levels, half
        self.recipe = recipe.replace("{prefix}", prefix) + choice

    def level(self, out, level):
        return out / (f"{self.prefix}-{level}" if level else self.prefix)

    def load(self, teacher):
        return load_teacher_half(teacher) if self.half else load_teacher(teacher)


VARIANTS = dict(
    hd=Variant("yardstick/2x_AnimeJaNai_HD_V3.1_Performance_SPANF3_b5f48_unshuffle_fp16.onnx", "tj", "janai_2x",
               "HD model on every tile: SD is for sources of at most 576 lines and the sources of this set have "
               "{low} to {high}", False),
    sd=Variant("yardstick/2x_AnimeJaNai_SD_V1beta34_Compact_1x3xHxW_dyn-HW_strong_fp16_op21_dynamo.onnx", "tjsd",
               "janai_sd_2x",
               "SD Compact model on every tile by choice (firmer line than the HD model), although the sources of "
               "this set have {low} to {high} lines", True),
    b1x=Variant("yardstick/2x_AnimeJaNai_HD_V3.1_Performance_SPANF3_b5f48_unshuffle_fp16.onnx", "t1b", "janai_1x_b",
                "HD model on every tile: the sources of this set have {low} to {high} lines", False,
                source="anime/hr", levels=(None,), half=True,
                recipe=("hr (the clean tile of each lq1x input) coded Y'CbCr 512x512 -> BT.709 limited RGB, AnimeJaNai "
                        "2x fp16 (onnxruntime, CPU), clip [0,1], mean of each 2x2 block in float RGB, -> coded Y'CbCr (R=Y', G=Cb, B=Cr) 512x512; one "
                        "file per tile in {prefix}. ")),
)
HD = VARIANTS["hd"]
TEACHER, KEY = HD.teacher, HD.key
STOP = []  # signal numbers received


def load_run(path):
    """The model: float RGB (1, 3, h, w) in [0, 1] -> (1, 3, 2h, 2w)."""
    import onnxruntime as ort
    options = ort.SessionOptions()
    options.intra_op_num_threads = THREADS
    session = ort.InferenceSession(str(path), options, providers=["CPUExecutionProvider"])
    name = session.get_inputs()[0].name

    def run(rgb):
        return session.run(None, {name: rgb.astype(np.float16)})[0].astype(np.float32)
    return run


def load_teacher(path):
    """ycc tile (h, w, 3) uint8 -> its 2x redraw, same layout. The conversion is eval.py's yardstick_method."""
    run = load_run(path)
    return lambda ycc: redraw(run, ycc)


def load_teacher_half(path):
    """ycc tile (h, w, 3) uint8 -> its 2x redraw reduced by the 2x2 mean: the tile's own size."""
    run = load_run(path)
    return lambda ycc: redraw(run, ycc, half=True)


def redraw(run, ycc, half=False):
    """run: float RGB (1, 3, h, w) in [0, 1] -> (1, 3, 2h, 2w). half: mean of each 2x2 block, in RGB, before coding."""
    x = np.ascontiguousarray(lab_eval.ycc_to_rgb(ycc).transpose(2, 0, 1)[None])
    rgb = np.clip(run(x)[0].transpose(1, 2, 0), 0, 1)
    if half:
        h, w = rgb.shape[:2]
        rgb = rgb.reshape(h // 2, 2, w // 2, 2, 3).mean((1, 3))
    return lab_eval.rgb_to_ycc(rgb)


def heights(manifest, any_height=False):
    """(lowest, highest) source height; the HD variant refuses a set that would need the SD model on some tiles."""
    lines = [s["height"] for s in manifest["sources"]]
    if not any_height and min(lines) <= SD_MAX_HEIGHT:
        raise SystemExit(f"a source has {min(lines)} lines: the SD model per tile is not implemented")
    return min(lines), max(lines)


def repeat(out, name, variant=HD):
    """Hard-link the first level's tile into the others; a link that is already the same file is left alone."""
    first = variant.level(out, variant.levels[0]) / name
    for level in variant.levels[1:]:
        path = variant.level(out, level) / name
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


def tile_names(root, source=SOURCE):
    return sorted(p.name for p in (root / source).iterdir() if p.suffix == ".png")


def generate(root, teacher, variant=HD):
    source, out = root / variant.source, root / FOLDER
    for level in variant.levels:
        variant.level(out, level).mkdir(parents=True, exist_ok=True)
        for stale in variant.level(out, level).glob("*.part"):
            stale.unlink()
    manifest = json.loads((root / "manifest.json").read_text())
    low, high = heights(manifest, variant.any_height)
    names = tile_names(root, variant.source)
    first = variant.level(out, variant.levels[0])
    todo = [n for n in names if not present(first / n)]
    teacher_sha = sha256(teacher)
    recorded = manifest.get(variant.key, {}).get("teacher_sha256")
    if recorded not in (None, teacher_sha):
        raise SystemExit(f"{FOLDER}/{variant.prefix}* was made by teacher {recorded}, not {teacher_sha}; "
                         "refusing to mix")
    for name in names:
        if present(first / name):
            repeat(out, name, variant)
    used, started, shown = tree_bytes(root), time.monotonic(), None
    print(f"{len(names) - len(todo)}/{len(names)} present, {len(todo)} to do", flush=True)
    apply = variant.load(teacher) if todo else None
    for i, name in enumerate(todo):
        if STOP:
            print(f"stopped by signal {STOP[0]} after {i} tiles", flush=True)
            return EXIT_STOPPED
        estimate = 8 * (source / name).stat().st_size
        if used + estimate > manifest["ceiling_bytes"]:
            raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {estimate} would pass "
                             f"{manifest['ceiling_bytes']}")
        used += write_tile(first / name, apply(read_tile(source / name)))
        repeat(out, name, variant)
        now = time.monotonic()
        if shown is None or now - shown >= PROGRESS_SECONDS or i + 1 == len(todo):
            rate = (i + 1) / (now - started)
            print(f"{len(names) - len(todo) + i + 1}/{len(names)} tiles, {rate:.2f} tiles/s, "
                  f"{(len(todo) - i - 1) / rate / 60:.1f} min left", flush=True)
            shown = now
    for level in variant.levels:
        folder = variant.level(out, level)
        have = sorted(p.name for p in folder.iterdir())
        if have != names or not all(present(folder / n) for n in names):
            raise SystemExit(f"{folder.name} does not hold exactly the {len(names)} tiles of {variant.source}")
    manifest = json.loads((root / "manifest.json").read_text())
    manifest[variant.key] = dict(folder=FOLDER, tiles=len(names), teacher=Path(teacher).name,
                                 teacher_sha256=teacher_sha, recipe=variant.recipe.format(low=low, high=high),
                                 bytes=sum((first / n).stat().st_size for n in names))
    write_manifest(root, manifest)
    print("complete:", json.dumps(manifest[variant.key]), flush=True)
    return 0


def verify(root, teacher, count, seed=0, variant=HD):
    entry = json.loads((root / "manifest.json").read_text()).get(variant.key)
    if not entry:
        print(f"VERIFY FAIL: no {variant.key} entry in the manifest")
        return 1
    if sha256(teacher) != entry["teacher_sha256"]:
        print(f"VERIFY FAIL: teacher {teacher} does not match the manifest's {entry['teacher_sha256']}")
        return 1
    source, out = root / variant.source, root / entry["folder"]
    names = tile_names(root, variant.source)
    apply = variant.load(teacher)
    drawn = random.Random(seed).sample(names, min(count, len(names)))
    scratch = out / f".verify-{variant.prefix}.png"   # same encoder road as the stored file, so the bytes can be compared
    differing = []
    try:
        for name in drawn:
            write_tile(scratch, apply(read_tile(source / name)))
            again = scratch.read_bytes()
            for level in variant.levels:
                path = variant.level(out, level) / name
                if not present(path) or path.read_bytes() != again:
                    differing.append(f"{path.parent.name}/{name}")
    finally:
        scratch.unlink(missing_ok=True)
    print(f"verify {'FAIL' if differing else 'ok'}: {len(drawn)} tiles x {len(variant.levels)} levels, "
          f"{len(differing)} files differ byte for byte" + (f", first {differing[0]}" if differing else ""))
    return 1 if differing else 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--variant", choices=sorted(VARIANTS), default="hd")
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--teacher", type=Path, help="default: the variant's model under ROOT/yardstick")
    ap.add_argument("--verify", type=int, nargs="?", const=10)
    ap.add_argument("--seed", type=int, default=0, help="--verify's draw; another seed checks other tiles")
    a = ap.parse_args(argv)
    variant = VARIANTS[a.variant]
    teacher = a.teacher or a.root / variant.teacher
    if a.verify is not None:
        return verify(a.root, teacher, a.verify, a.seed, variant)
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, lambda n, _frame: STOP.append(n))
    return generate(a.root, teacher, variant)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
