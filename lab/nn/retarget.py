"""Corrected redraw targets: anime/hr-redraw brought back to the source's local level, with part of the source's own
fine texture given back in flat areas. CPU only.

    retarget.py write t1|t2 [--root R] [--workers N]   write what is missing in R/anime/hr-redraw-<variant>, then
                                                       record it in the manifest (key hr_redraw_<variant>)
    retarget.py measure [--k K ...] [--level-sigma S]  the target meter on the recipe computed in memory (rounded to
                                                       8 bits like the files), for calibrating k

Recipe per tile (s = anime/hr, t = anime/hr-redraw, float, coded Y'CbCr):
1. level, all three channels: t1 = t + L(s - t), L = flat-weighted Gaussian low-pass of width LEVEL_SIGMA
   (normalised convolution with the flat weight w, falling back to the plain low-pass where no flat pixel is near), so
   the local mean level equals the source's and the redrawn strokes stay.
2. texture, luma only: y = t1_y + k * w * ((s_y - t1_y) - G(s_y - t1_y, BAND_SIGMA)): the fraction k of the fine
   detail the target lost against the source, given back where the flat weight w is 1.
   w = 1 - smoothstep(dilate(|grad G(s_y, STRUCT_SIGMA)|, HALO), LO, HI), feathered by a Gaussian of FEATHER: the source
   structure measured on a lightly smoothed luma (the grain does not count as structure), 0 on and around strokes.
3. round, clip to 0..255 only (the source has luma below 16 and above 235; no clamp to the limited range).
Never touches anime/hr, anime/hr-redraw or the manifest's hr_redraw entry.
Exit 0 only when every tile is present and recorded; 75 when stopped by a signal (rerun resumes).
"""
import argparse
import multiprocessing
from concurrent.futures import ProcessPoolExecutor
from concurrent.futures.process import BrokenProcessPool
import json
import os
from pathlib import Path
import signal
import sys
import time

import cv2
import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import target_meter  # noqa: E402

ROOT = Path("/media/SSD/IA/rpv-nn")
EXIT_STOPPED = 75
PROGRESS_SECONDS = 30
CHUNK = 64
RECIPE_PARAMS = dict(level_sigma=16.0, struct_sigma=1.0, halo=3, lo=2.0, hi=6.0, feather=1.0, band_sigma=2.0,
                     weight_floor=0.02)
VARIANTS = dict(t1=0.6, t2=0.85)   # k per variant, calibrated with the meter: fine-detail ratio 0.844 and 0.946
RECIPE = ("t1 = t + L(s - t) on Y'CbCr (L: Gaussian low-pass of level_sigma, normalised by the flat weight w); "
          "luma + k * w * ((s - t1) - G(s - t1, band_sigma)); w = 1 - smoothstep(dilate(|grad G(s_y, struct_sigma)|, "
          "halo), lo, hi) feathered by G(feather); rint, clip 0..255. s = anime/hr, t = anime/hr-redraw")
STOP = []


def smoothstep(x, lo, hi):
    u = np.clip((x - lo) / (hi - lo), 0, 1)
    return u * u * (3 - 2 * u)


def blur(x, sigma):
    return cv2.GaussianBlur(x, (0, 0), sigma, borderType=cv2.BORDER_REFLECT)


def flat_weight(y, p):
    """1 in flat areas, 0 on and around the source's strokes; the grain is not structure."""
    s = blur(y, p["struct_sigma"])
    g = np.hypot(cv2.Sobel(s, cv2.CV_32F, 1, 0, ksize=3), cv2.Sobel(s, cv2.CV_32F, 0, 1, ksize=3)) / 8
    g = cv2.dilate(g, np.ones((2 * p["halo"] + 1,) * 2, np.uint8))
    return blur((1 - smoothstep(g, p["lo"], p["hi"])).astype(np.float32), p["feather"])


def retarget(source, target, k, p=RECIPE_PARAMS):
    """source, target: (h, w, 3) uint8 coded Y'CbCr. Returns the corrected target, uint8."""
    s, t = source.astype(np.float32), target.astype(np.float32)
    w = flat_weight(s[..., 0], p)
    d = s - t
    floor = p["weight_floor"]
    norm = blur(w, p["level_sigma"]) + floor
    level = np.stack([(blur(w * d[..., c], p["level_sigma"]) + floor * blur(d[..., c], p["level_sigma"])) / norm
                      for c in range(3)], -1)
    out = t + level
    if k:
        r = s[..., 0] - out[..., 0]
        out[..., 0] += k * w * (r - blur(r, p["band_sigma"]))
    return np.clip(np.rint(out), 0, 255).astype(np.uint8)


# ---- files -----------------------------------------------------------------------------------------------------

def read_tile(path):
    return cv2.imread(str(path), cv2.IMREAD_COLOR)[..., ::-1]   # file R=Y', G=Cb, B=Cr; cv2 gives BGR


def write_tile(path, ycc):
    """Same discipline as teacher.write_tile: temporary name, fsync, rename. Returns the bytes."""
    ok, data = cv2.imencode(".png", np.ascontiguousarray(ycc[..., ::-1]), [cv2.IMWRITE_PNG_COMPRESSION, 3])
    assert ok, path
    part = path.with_name(path.name + ".part")
    with open(part, "wb") as file:
        file.write(data.tobytes())
        file.flush()
        os.fsync(file.fileno())
    os.replace(part, path)
    return len(data)


def present(path):
    """A 0-byte file is what a reset can leave behind: it counts as missing and is rewritten."""
    return path.exists() and path.stat().st_size > 0


def tree_bytes(root):
    return sum(os.stat(os.path.join(top, f)).st_size for top, _, files in os.walk(root) for f in files)


def write_manifest(root, manifest):
    part = root / "manifest.json.part"
    part.write_text(json.dumps(manifest, indent=1))
    os.replace(part, root / "manifest.json")


def worker_init():
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    cv2.setNumThreads(1)


def one(job):
    hr, redraw, out, k, params = job
    return write_tile(out, retarget(read_tile(hr), read_tile(redraw), k, params))


def parameters(variant):
    return dict(RECIPE_PARAMS, k=VARIANTS[variant])


def generate(root, variant, workers):
    key, folder = f"hr_redraw_{variant}", f"anime/hr-redraw-{variant}"
    hr, redraw, out = root / "anime/hr", root / "anime/hr-redraw", root / folder
    params = parameters(variant)
    # the parameters of a partial folder live beside it (a file inside would be a stray dataset entry)
    sidecar = root / f"anime/.hr-redraw-{variant}.params.json"
    manifest = json.loads((root / "manifest.json").read_text())
    recorded = manifest.get(key, {}).get("parameters")
    if sidecar.exists():
        recorded = json.loads(sidecar.read_text())
    if out.exists() and any(out.iterdir()) and recorded != params:
        raise SystemExit(f"{folder} holds tiles made with {recorded}, not {params}; refusing to mix "
                         f"(delete the folder to remake it)")
    out.mkdir(exist_ok=True)
    sidecar.write_text(json.dumps(params))
    for stale in out.glob("*.part"):
        stale.unlink()
    names = sorted(p.name for p in hr.iterdir() if p.suffix == ".png")
    todo = [n for n in names if not present(out / n)]
    used, started, shown = tree_bytes(root), time.monotonic(), None
    print(f"{variant}: {len(names) - len(todo)}/{len(names)} present, {len(todo)} to do, {workers} workers, "
          f"parameters {params}", flush=True)
    chunks = [todo[i:i + CHUNK] for i in range(0, len(todo), CHUNK)]
    # spawn, not fork: a fork after OpenCV's thread pool started (any earlier cv2 call in the parent, e.g. another
    # test) leaves its lock held in the child, which then hangs in cv2.setNumThreads
    with ProcessPoolExecutor(workers, mp_context=multiprocessing.get_context("spawn"), initializer=worker_init) as pool:
        for i, chunk in enumerate(chunks):
            if STOP:
                print(f"stopped by signal {STOP[0]} after {sum(map(len, chunks[:i]))} tiles", flush=True)
                return EXIT_STOPPED
            estimate = sum((redraw / n).stat().st_size for n in chunk) * 2
            if used + estimate > manifest["ceiling_bytes"]:
                raise SystemExit(f"disk ceiling: {used} bytes under {root} + about {estimate} would pass "
                                 f"{manifest['ceiling_bytes']}")
            try:
                used += sum(pool.map(one, [(hr / n, redraw / n, out / n, params["k"], RECIPE_PARAMS) for n in chunk]))
            except BrokenProcessPool:
                print(f"workers stopped after {sum(map(len, chunks[:i]))} tiles", flush=True)
                return EXIT_STOPPED
            now = time.monotonic()
            if shown is None or now - shown >= PROGRESS_SECONDS or i + 1 == len(chunks):
                done = sum(map(len, chunks[:i + 1]))
                rate = done / (now - started)
                print(f"{len(names) - len(todo) + done}/{len(names)} tiles, {rate:.1f} tiles/s, "
                      f"{(len(todo) - done) / rate / 60:.1f} min left", flush=True)
                shown = now
    missing = [n for n in names if not present(out / n)]
    if missing:
        raise SystemExit(f"{len(missing)} tiles still missing, first {missing[0]}")
    manifest = json.loads((root / "manifest.json").read_text())   # re-read: never write back a stale manifest
    manifest[key] = dict(folder=folder, tiles=len(names), made_from=["anime/hr", "anime/hr-redraw"],
                         recipe=RECIPE, parameters=params, bytes=sum((out / n).stat().st_size for n in names))
    write_manifest(root, manifest)
    sidecar.unlink()
    print("complete:", json.dumps(manifest[key]), flush=True)
    return 0


def measure(root, ks, params):
    """The meter on the recipe in memory; ks: k values to try."""
    hr, redraw = root / "anime/hr", root / "anime/hr-redraw"
    names = target_meter.tile_names(hr)
    for k in ks:
        def pair(name):
            s, t = read_tile(hr / name), read_tile(redraw / name)
            return s.astype(np.float32), retarget(s, t, k, params).astype(np.float32)
        result = target_meter.measure(names, pair, lambda n: read_tile(redraw / n).astype(np.float32))
        print(f"--- k {k} parameters {params}")
        target_meter.show(result)
        print(json.dumps(dict(k=k, params=params, result=result)), flush=True)
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("command", choices=("write", "measure"))
    ap.add_argument("variant", nargs="?", choices=tuple(VARIANTS))
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--k", type=float, nargs="+", default=[0.0])
    for name, value in RECIPE_PARAMS.items():
        ap.add_argument("--" + name.replace("_", "-"), type=type(value), default=value)
    a = ap.parse_args(argv)
    if a.command == "measure":
        return measure(a.root, a.k, {name: getattr(a, name) for name in RECIPE_PARAMS})
    if not a.variant:
        ap.error("write needs a variant")
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, lambda n, _frame: STOP.append(n))
    return generate(a.root, a.variant, a.workers)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
