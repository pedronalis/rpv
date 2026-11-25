"""Target meter: how a training target differs from the clean source tile it was made from.

    target_meter.py SOURCE TARGET [--reference REF] [--gate t1|t2] [--json OUT]

Folders hold PNG tiles with the same names, R=Y', G=Cb, B=Cr coded 8-bit (the anime/hr layout).
- level: 400 tiles drawn with seed 3; flat = 9x9 variance of the source luma < 2.0; mean target - source per channel
  in flat pixels of each source-luma band (a tile counts in a band with more than 2000 such pixels).
- fine detail: the first 150 of those tiles; flat = 9x9 variance < 9.0; detail = luma - its 3x3 mean; ratio = mean over
  tiles (more than 5000 flat pixels) of std(target detail) / std(source detail).
- edges (with --reference): stroke edges = source-luma gradient (3x3 Sobel / 8) >= 16 code levels per pixel; pooled
  gradient energy (sum of squared target-luma gradient on those pixels) of TARGET over REFERENCE, 400 tiles.
- clipping: share of target-luma pixels below 16, at 16, at 235 and above 235 in the 400 tiles.
- dark: mean target - source luma in level-flat pixels with source luma < 24 (tiles with more than 500 of them),
  the near-black slice the 0-48 band mean could hide.
- periodicity: in the 150 detail tiles, flat = 9x9 variance of the source luma < 9.0 at both ends of a horizontal or
  vertical step (tiles with at least 5000 such horizontal steps); per period p, the mean squared target-luma step
  in each phase (column mod p for horizontal steps, row mod p for vertical ones, pooled); per tile max/mean over the
  phases; reported as the mean over tiles. Period 8 is the codec block grid; 7 and 9 are the odd controls, 2, 4, 6,
  10 the even ones (a 2x output's own pixel-pair structure shows at every even period), 16 is the 8-pixel grid of a
  half-size input. The planning numbers at period 8: source 1.232, hr-redraw 1.064; controls 7 and 9 about 1.04.
The numbers of the planning session on hr-redraw: luma 0.51 / 0.99 / 2.21 / 3.12 / 2.67 per band, ratio 0.71.
"""
import argparse
import json
import os
import random
import sys

import cv2
import numpy as np
from PIL import Image
from scipy.ndimage import uniform_filter

SEED = 3
LEVEL_TILES = 400
DETAIL_TILES = 150
BANDS = [(0, 48), (48, 96), (96, 144), (144, 192), (192, 256)]
FLAT_LEVEL, MIN_LEVEL_PIXELS = 2.0, 2000
FLAT_DETAIL, MIN_DETAIL_PIXELS = 9.0, 5000
EDGE_GRADIENT = 16.0
DARK, MIN_DARK_PIXELS = 24, 500
PERIODS = (2, 4, 6, 7, 8, 9, 10, 16)
MIN_STEP_PIXELS = 5000
GATES = dict(level=0.3, edge=0.98, t1=(0.80, 0.88), t2=(0.90, None))


def tile_names(source):
    names = sorted(n for n in os.listdir(source) if n.endswith(".png"))
    return random.Random(SEED).sample(names, LEVEL_TILES)


def load(path):
    return np.asarray(Image.open(path), dtype=np.float32)


def gradient(y):
    return np.hypot(cv2.Sobel(y, cv2.CV_32F, 1, 0, ksize=3), cv2.Sobel(y, cv2.CV_32F, 0, 1, ksize=3)) / 8


def step_periodicity(source_y, target_y, periods=PERIODS):
    """{p: max/mean phase step energy} of one tile, or None with fewer than MIN_STEP_PIXELS flat horizontal steps."""
    m = uniform_filter(source_y, 9)
    flat = uniform_filter(source_y * source_y, 9) - m * m < FLAT_DETAIL
    fh, fv = flat[:, 1:] & flat[:, :-1], flat[1:, :] & flat[:-1, :]
    if fh.sum() < MIN_STEP_PIXELS:
        return None
    dh, dv = (target_y[:, 1:] - target_y[:, :-1]) ** 2, (target_y[1:, :] - target_y[:-1, :]) ** 2
    cols, rows = np.arange(dh.shape[1]), np.arange(dv.shape[0])
    out = {}
    for p in periods:
        e = []
        for ph in range(p):
            kh, kv = fh & (cols[None, :] % p == ph), fv & (rows[:, None] % p == ph)
            e.append((dh[kh].sum() + dv[kv].sum()) / max(kh.sum() + kv.sum(), 1))
        e = np.array(e)
        out[p] = float(e.max() / max(e.mean(), 1e-6))
    return out


def measure(names, pair, reference=None):
    """pair(name) -> (source, target) float32 (h, w, 3); reference(name) -> float32 tile or None."""
    acc = {b: [[], [], []] for b in BANDS}
    whole = [[], [], []]
    dark = []
    detail = []
    period = []
    energy = [0.0, 0.0]
    clip = np.zeros(4)
    pixels = 0
    for i, name in enumerate(names):
        a, b = pair(name)
        y = a[..., 0]
        m = uniform_filter(y, 9)
        v = uniform_filter(y * y, 9) - m * m
        flat = v < FLAT_LEVEL
        for c in range(3):
            d = b[..., c] - a[..., c]
            whole[c].append(d.mean())
            for lo, hi in BANDS:
                k = flat & (y >= lo) & (y < hi)
                if k.sum() > MIN_LEVEL_PIXELS:
                    acc[(lo, hi)][c].append(d[k].mean())
        k = flat & (y < DARK)
        if k.sum() > MIN_DARK_PIXELS:
            dark.append((b[..., 0] - y)[k].mean())
        if i < DETAIL_TILES:
            ya, yb = a[..., 0], b[..., 0]
            fl = v < FLAT_DETAIL
            if fl.sum() > MIN_DETAIL_PIXELS:
                ha, hb = ya - uniform_filter(ya, 3), yb - uniform_filter(yb, 3)
                detail.append((ha[fl].std(), hb[fl].std()))
            per = step_periodicity(ya, yb)
            if per is not None:
                period.append(per)
        yb = b[..., 0]
        clip += [(yb < 16).sum(), (yb == 16).sum(), (yb == 235).sum(), (yb > 235).sum()]
        pixels += yb.size
        if reference is not None:
            edge = gradient(y) >= EDGE_GRADIENT
            energy[0] += float((gradient(yb)[edge] ** 2).sum())
            energy[1] += float((gradient(reference(name)[..., 0])[edge] ** 2).sum())
    r = np.array(detail)
    return dict(
        whole=[round(float(np.mean(x)), 3) for x in whole],
        bands={f"{lo}-{hi}": dict(n=len(acc[(lo, hi)][0]),
                                  diff=[round(float(np.mean(x)), 2) if x else None for x in acc[(lo, hi)]])
               for lo, hi in BANDS},
        detail=dict(source=round(float(r[:, 0].mean()), 3), target=round(float(r[:, 1].mean()), 3),
                    ratio=round(float((r[:, 1] / np.maximum(r[:, 0], 1e-3)).mean()), 3), tiles=len(r)),
        dark=dict(n=len(dark), diff=round(float(np.mean(dark)), 2) if dark else None),
        period=dict(tiles=len(period), **{str(p): round(float(np.mean([t[p] for t in period])), 3) if period else None
                                          for p in PERIODS}),
        edge_energy=round(energy[0] / energy[1], 4) if reference is not None else None,
        clipping=dict(zip(("below16", "at16", "at235", "above235"), (round(float(x) / pixels, 5) for x in clip))),
    )


def gate(result, variant):
    """Gate verdicts of a measured target; variant t1 or t2."""
    worst = max(abs(b["diff"][0]) for b in result["bands"].values() if b["diff"][0] is not None)
    lo, hi = GATES[variant]
    ratio = result["detail"]["ratio"]
    return dict(level=worst <= GATES["level"], level_worst=round(worst, 2),
                detail=ratio >= lo and (hi is None or ratio <= hi),
                edge=result["edge_energy"] is not None and result["edge_energy"] >= GATES["edge"])


def show(result):
    print("mean diff whole crop per channel:", result["whole"])
    for band, b in result["bands"].items():
        print(f"({band}) n={b['n']}", b["diff"])
    d = result["detail"]
    print(f"flat-area fine detail std: source {d['source']:.3f} target {d['target']:.3f} ratio {d['ratio']:.2f}"
          f" ({d['tiles']} tiles)")
    if result["edge_energy"] is not None:
        print(f"stroke-edge gradient energy vs reference: {result['edge_energy']:.4f}")
    per = result["period"]
    print(f"step-energy periodicity max/mean ({per['tiles']} tiles):",
          " ".join(f"{p} {per[str(p)]}" for p in PERIODS))
    print(f"dark flats (luma < {DARK}): n={result['dark']['n']} diff {result['dark']['diff']}")
    print("luma clipping share:", result["clipping"])


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("source")
    ap.add_argument("target")
    ap.add_argument("--reference", help="folder the edge energy is compared with (hr-redraw)")
    ap.add_argument("--gate", choices=("t1", "t2"))
    ap.add_argument("--json")
    a = ap.parse_args(argv)
    names = tile_names(a.source)
    result = measure(names, lambda n: (load(f"{a.source}/{n}"), load(f"{a.target}/{n}")),
                     (lambda n: load(f"{a.reference}/{n}")) if a.reference else None)
    show(result)
    if a.gate:
        result["gate"] = gate(result, a.gate)
        print("gate", a.gate, result["gate"])
    if a.json:
        with open(a.json, "w") as file:
            json.dump(result, file, indent=1)
    return 0 if not a.gate or all(v for k, v in result["gate"].items() if k != "level_worst") else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
