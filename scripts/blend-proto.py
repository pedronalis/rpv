#!/usr/bin/env python3
"""Five-picture blend with a per-pixel guard (plan 2026-11-14, step M1). CPU only.

Reference for the Rust/WGSL port (`kernel` in interp.rs, the `blend` pass in motion.wgsl).

Rule (the contract; what the engine has is the per-pair `global` and the cuts)
  centre j, neighbours j-2..j+2, base weights 1 2 3 2 1. A neighbour enters only if every pair between
  it and j exists with hypot(global) >= STILL; a shot of fewer than BRIEF pictures is not blended.
  Neighbour offset = sum of the globals between it and j (sign: onto j), resampled by the player's
  `sample` (Lanczos-4 clamped to the four nearest samples). Guard per neighbour pixel:
  d = |LP(neighbour - centre)|, then optionally a DIL x DIL maximum; weight *= 1 - smoothstep(T0, T1, d);
  weights renormalised per pixel. The blended picture j replaces source picture j and goes through
  today's per-tick rendering (nearest picture, path shift, Lanczos-4 clamped).
Measurements are those of the investigation clip (clip3.py check / sharp). Run through
`python3 scripts/cpu-proof-guard.py --heavy -- python3 scripts/blend-proto.py --gate`.
"""
import argparse
import importlib.util
import json
import sys
import time
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy import fft as sfft
from scipy.ndimage import convolve1d, gaussian_filter, gaussian_filter1d, maximum_filter1d

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target/blend-proto"
spec = importlib.util.spec_from_file_location("lp", ROOT / "scripts/layers-proto.py")
lp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lp)

W, H, RATE = lp.W, lp.H, 1e9 / lp.REFRESH
STILL, BRIEF, WEIGHTS = 0.3, 5, {-2: 1.0, -1: 2.0, 1: 2.0, 2: 1.0}  # centre weight 3
# Guard constants (final values go to constants.txt and the plan verbatim)
TAPS = {"box5": [0.2] * 5, "bin5": [1 / 16, 4 / 16, 6 / 16, 4 / 16, 1 / 16], "box3": [1 / 3] * 3}
FILTER, DIL, T0, T1 = "box3", 9, 16.0, 20.0
# Measurement geometry (clip3.py): panel columns, boxes in frame-60 coordinates (rows, cols)
CROP = (287, 712)
PW = CROP[1] - CROP[0]
WIN = (CROP[0] - 64, CROP[1] + 64)  # source columns held in memory
HANDS = (90, 480, 515, 709)
MOUTH = (55, 135, 585, 670)
T, MY, MXC, PADX = 256, 112, 4, 48
SEGS = (40, 360)
FIRST, LAST = lp.CLIP_PAIRS


# ---------------------------------------------------------------------------------------------
# Resampler (retina.py `lanczos_shift` = the player's `sample`) and the blend

def lanczos_w(frac):
    x = np.arange(8) - 3 - frac
    ax, px = np.abs(x), np.pi * x
    with np.errstate(divide="ignore", invalid="ignore"):
        w = np.where(ax < 1e-4, 1.0, 4.0 * np.sin(px) * np.sin(px / 4.0) / (px * px))
    w[ax >= 4.0] = 0.0
    return w / w.sum()


def take(img, off, axis):
    idx = np.clip(np.arange(img.shape[axis]) + off, 0, img.shape[axis] - 1)
    return np.take(img, idx, axis=axis)


def shift(img, t):
    """out(p) = in(p - t), t = (x, y); Lanczos-4 clamped to the four nearest samples."""
    bx, by = int(np.floor(-t[0])), int(np.floor(-t[1]))
    frx, fry = -t[0] - bx, -t[1] - by
    if abs(frx) < 1e-4 and abs(fry) < 1e-4:
        return take(take(img, bx, 1), by, 0)
    wx, wy = lanczos_w(frx), lanczos_w(fry)
    rows = sum(wx[i] * take(img, bx + i - 3, 1) for i in range(8))
    acc = sum(wy[j] * take(rows, by + j - 3, 0) for j in range(8))
    c = [take(take(img, bx + dx, 1), by + dy, 0) for dy in (0, 1) for dx in (0, 1)]
    return np.clip(acc, np.minimum.reduce(c), np.maximum.reduce(c))


def links_of(items):
    """pictures (frame numbers), links[i] = global between picture i and i+1 (None at a cut: a pair
    flagged as a cut, or a missing pair), pic_a[k] = picture index of pair k's a, and the file of each
    picture as a loader(dir) reading it."""
    pics, links, pic_a, src = [], [], [], []
    for k, it in enumerate(items):
        if not (k and items[k - 1]["fb"] == it["fa"]):
            if pics:
                links.append(None)
            pics.append(it["fa"])
            src.append((it["tag"], "a"))
        else:
            src[-1] = (it["tag"], "a")
        pic_a.append(len(pics) - 1)
        pics.append(it["fb"])
        src.append((it["tag"], "b"))
        links.append(None if it["cut"] else it["g"])
    cache = {}

    def loader(d):
        def load(p):
            if p not in cache:
                cache[p] = lp.pgm(d / f"{src[p][0]}.{src[p][1]}.pgm")[:, WIN[0]:WIN[1]]
            return cache[p]
        return load
    return pics, links, pic_a, loader


def kernel(links, j):
    """[(relative picture, offset in source px onto j, base weight)] of the neighbours that enter."""
    lo = j
    while lo > 0 and links[lo - 1] is not None:
        lo -= 1
    hi = j
    while hi < len(links) and links[hi] is not None:
        hi += 1
    if hi - lo + 1 < BRIEF:
        return []
    out = []
    for rel, w in WEIGHTS.items():
        a, b = sorted((j, j + rel))
        if a < lo or b > hi:
            continue
        ls = links[a:b]
        if any(np.hypot(*g) < STILL for g in ls):
            continue
        s = np.sum(ls, axis=0)
        out.append((rel, tuple(s if rel > 0 else -s), w))
    return out


def guard(diff, t0, t1, taps, dil):
    d = np.abs(convolve1d(convolve1d(diff, taps, axis=0, mode="nearest"), taps, axis=1, mode="nearest"))
    if dil > 1:
        d = maximum_filter1d(maximum_filter1d(d, dil, axis=0), dil, axis=1)
    x = np.clip((d - t0) / (t1 - t0), 0.0, 1.0)
    return 1.0 - x * x * (3.0 - 2.0 * x)


def q8(x):
    return np.clip(np.rint(x), 0, 255).astype(np.uint8)


def blend(pic, links, j, par, fine=None):
    """(unguarded, guarded, [(weight, guard factor)]) of picture j; pic(i) gives a float32 picture.
    fine(rel, offset, centre, neighbour_loader) may replace the offset (the one correction)."""
    c = pic(j)
    nb = kernel(links, j)
    if not nb:
        return c, c, []
    accu, accg, wg, wu, fs = 3 * c, 3 * c, 3.0, 3.0, []
    for rel, off, w in nb:
        if fine:
            off = fine(rel, off, c, pic(j + rel))
        n = shift(pic(j + rel), (-off[0], -off[1]))
        f = guard(n - c, *par)
        accu, wu, accg, wg = accu + w * n, wu + w, accg + w * f * n, wg + w * f
        fs.append((w, f))
    return q8(accu / wu).astype(np.float32), q8(accg / wg).astype(np.float32), fs


def refine_offset(rel, off, c, n, step=0.125, reach=0.25):
    """The one correction: search +-0.25 px around the summed global (grid 0.125, unclamped Lanczos on a
    central crop holding the character) for the offset that minimises the trimmed (best 60 %) low-passed
    difference to the centre."""
    cc = gaussian_filter(c[80:640, 190:440], 1.5)
    nc = n[:, 175:455]
    best = None
    for dy in np.arange(-reach, reach + 1e-9, step):
        for dx in np.arange(-reach, reach + 1e-9, step):
            v = np.abs(gaussian_filter(shift(nc, (-(off[0] + dx), -(off[1] + dy)))[80:640, 15:265], 1.5) - cc).ravel()
            e = np.partition(v, int(0.6 * v.size))[: int(0.6 * v.size)].mean()
            if best is None or e < best[0]:
                best = (e, (off[0] + dx, off[1] + dy))
    return best[1]


# ---------------------------------------------------------------------------------------------
# The measurement of check.txt (clip3.py check, restricted to the hands/collar box without the mouth)

fy_ = sfft.fftfreq(H)[:, None]
fx_ = sfft.rfftfreq(PW + 2 * PADX)[None, :]
ty_ = np.minimum(np.arange(H), H - 1 - np.arange(H))
tx_ = np.minimum(np.arange(PW + 2 * PADX), PW + 2 * PADX - 1 - np.arange(PW + 2 * PADX))
taper = (0.5 - 0.5 * np.cos(np.pi * np.clip(ty_ / 32, 0, 1)))[:, None] * \
        (0.5 - 0.5 * np.cos(np.pi * np.clip(tx_ / 32, 0, 1)))[None, :]
freqs = np.fft.rfftfreq(T, 1 / RATE)
hann = np.hanning(T).astype(np.float32)[:, None, None]
c0_ = PADX + MXC


def seg_power(V, X, start, C60):
    """Mean 2-15 Hz power per pixel (levels^2) in the hands/collar box without the mouth, eye coordinates."""
    ref_x = X[start + T // 2]
    r0, r1 = (np.array(HANDS[:2]) + ref_x[1] - C60[1]).round().astype(int)
    r0, r1 = max(r0, MY) - MY, min(r1, H - MY) - MY
    hx = slice(HANDS[2] - CROP[0] + PADX - c0_, HANDS[3] - CROP[0] + PADX - c0_)
    nm = np.zeros((H - 2 * MY, PW + PADX - MXC - c0_), bool)
    nm[r0:r1, hx] = True
    m0, m1 = (np.array(MOUTH[:2]) + ref_x[1] - C60[1]).round().astype(int)
    nm[max(m0 - MY, 0):max(m1 - MY, 0), MOUTH[2] - CROP[0] + PADX - c0_:MOUTH[3] - CROP[0] + PADX - c0_] = False
    SP = []
    for v in V:
        img = np.pad(v.astype(np.float64), ((0, 0), (PADX, PADX)), mode="reflect")
        m = img.mean()
        SP.append((sfft.rfft2((img - m) * taper, workers=4).astype(np.complex64), m))
    P0 = X[start:start + T]
    lin = np.stack([np.polyval(np.polyfit(np.arange(T), P0[:, k], 1), np.arange(T)) for k in range(2)], axis=1)
    eye = lin + np.stack([gaussian_filter1d(P0[:, k] - lin[:, k], 16.0, mode="nearest") for k in range(2)], axis=1)
    for it in range(3):  # pursuit follows the picture itself: remove the slow slip left
        ref = eye[T // 2]
        S = np.stack([(sfft.irfft2(F * np.exp(-2j * np.pi * (fx_ * -(eye[q, 0] - ref[0]) + fy_ * -(eye[q, 1] - ref[1]))),
                                   s=(H, PW + 2 * PADX), workers=4) + m).astype(np.float32)[MY:H - MY, c0_:PADX + PW - MXC]
                      for q, (F, m) in enumerate(SP)])
        if it == 2:
            break
        M = S.mean(axis=0)
        My_, Mx_ = np.gradient(gaussian_filter(M, 1.0))
        a = np.stack([Mx_.ravel(), My_.ravel(), np.ones(M.size)], axis=1)[::7]
        sh = np.array([np.linalg.lstsq(a, gaussian_filter(S[q] - M, 1.0).ravel()[::7], rcond=None)[0][:2]
                       for q in range(T)])
        eye = eye - np.stack([gaussian_filter1d(sh[:, k], 16.0, mode="nearest") for k in range(2)], axis=1)
    S -= S.mean(axis=0, keepdims=True)
    band = (freqs >= 2) & (freqs < 15)
    F = sfft.rfft(S * hann, axis=0, workers=4)[band]
    return float(((F.real ** 2 + F.imag ** 2).sum(axis=0) * (2 / ((hann ** 2).sum() * T)))[nm].mean())


def grad_energy(img, r0, r1):
    gy, gx = np.gradient(img.astype(np.float64))
    e = gx ** 2 + gy ** 2
    return e[max(r0, 0):min(r1, H), HANDS[2] - CROP[0]:HANDS[3] - CROP[0]].mean()


# ---------------------------------------------------------------------------------------------

def synthetic(par, fine=None):
    """Static textured box over a textured background panning 3 px per frame; 5 pictures, globals = the pan."""
    rng = np.random.default_rng(7)

    def tex(h, w):  # roughly 1/f: octaves of smoothed noise, mean 110, sd 35
        z = sum(gaussian_filter(rng.standard_normal((h, w)), s) * s for s in (0.7, 1.5, 3.0, 6.0))
        return 110 + 35 * (z - z.mean()) / z.std()
    bg, box = tex(200, 340), tex(80, 100)
    pics = []
    for k in range(5):
        f = bg[:, 30 - 3 * k:30 - 3 * k + 300].copy()
        f[60:140, 100:200] = box
        pics.append(q8(f).astype(np.float32))
    links = [(3.0, 0.0)] * 4
    ung, grd, _ = blend(lambda i: pics[i], links, 2, par, fine)
    bad = np.abs(grd - pics[2])[60:140, 100:200] > 1
    rr, cc = np.nonzero(bad)
    dist = np.minimum.reduce([rr, 79 - rr, cc, 99 - cc]) if len(rr) else np.array([-1])
    return dict(fail=int(bad.sum()), n=bad.size, maxdiff=float(np.abs(grd - pics[2])[60:140, 100:200].max()),
                band=int(dist.max()) + 1, inside=int((dist >= 3).sum()),
                ung_fail=int((np.abs(ung - pics[2])[60:140, 100:200] > 1).sum()))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gate", action="store_true")
    ap.add_argument("--data", type=Path, default=Path("/home/pedro/dev/worktrees/rpv-ritmo/target"))
    ap.add_argument("--filter", default=FILTER, choices=TAPS)
    ap.add_argument("--dil", type=int, default=DIL)
    ap.add_argument("--t0", type=float, default=T0)
    ap.add_argument("--t1", type=float, default=T1)
    ap.add_argument("--refine", action="store_true", help="the one correction: +-0.25 px search per neighbour")
    ap.add_argument("--quick", action="store_true", help="gates b, c, d only")
    args = ap.parse_args()
    t_start, cpu0 = time.time(), time.process_time()
    OUT.mkdir(parents=True, exist_ok=True)
    par = (args.t0, args.t1, np.array(TAPS[args.filter]), args.dil)
    fine = refine_offset if args.refine else None
    log = []

    def say(s):
        print(s, flush=True)
        log.append(s)

    # ---- pan
    pan = args.data / "motion-f3"
    items = lp.pairs(pan, "sweep.log", 0, ())
    pics, links, pic_a, loader = links_of(items)
    assert pic_a == list(range(len(items)))
    g = np.array([it["g"] for it in items], np.float64)
    C0 = np.vstack([[0.0, 0.0], np.cumsum(g, axis=0)])
    load = loader(pan)

    ticks = lp.clip_ticks(items, [None] * len(items), list(range(len(items))), False)
    sel = [i for i, tk in enumerate(ticks) if FIRST <= tk["j"] <= LAST]
    nf = len(sel)
    X = np.array([C0[ticks[i]["j"]] + ticks[i]["alpha"] * g[ticks[i]["j"]] + np.array(ticks[i]["s"][0]) for i in sel])
    say(f"ticks {nf}; filter {args.filter} dilation {args.dil} T0 {args.t0} T1 {args.t1} refine {args.refine}")
    say(f"link check: a(j+1) == b(j) max |diff| over 3 pairs: " + " ".join(
        f"{np.abs(lp.pgm(pan / (items[j + 1]['tag'] + '.a.pgm')) - lp.pgm(pan / (items[j]['tag'] + '.b.pgm'))).max():.0f}"
        for j in (12, 60, 108)))

    # blended pictures j = FIRST .. LAST + 1 (the pictures the ticks show)
    mj = lambda j: (int(round(MOUTH[0] + C0[j][1] - C0[60][1])), int(round(MOUTH[1] + C0[j][1] - C0[60][1])),
                    int(round(MOUTH[2] + C0[j][0] - C0[60][0])), int(round(MOUTH[3] + C0[j][0] - C0[60][0])))
    ung, grd, mouth, hands_keep, pan_keep, mouth_keep = {}, {}, [], [], [], []
    t = time.time()
    for j in range(FIRST, LAST + 2):
        ung[j], grd[j], fs = blend(load, links, j, par, fine)
        if fs:
            pan_keep.append(np.mean([(f < 0.5).mean() for _, f in fs]))
        r0, r1, c0, c1 = mj(j)
        if r0 >= 8 and r1 <= H - 8:
            sl = (slice(r0, r1), slice(c0 - WIN[0], c1 - WIN[0]))
            mouth.append((((ung[j] - load(j))[sl]) ** 2, ((grd[j] - load(j))[sl]) ** 2))
            mouth_keep.append(np.mean([(f[sl] < 0.5).mean() for _, f in fs]) if fs else 0.0)
    say(f"blend {LAST + 2 - FIRST} pictures {time.time() - t:.0f} s; pan neighbours with the guard past half: "
        f"{100 * np.mean(pan_keep):.2f}% of pixels; in the mouth box {100 * np.mean(mouth_keep):.1f}%")
    today = {j: load(j) for j in range(FIRST, LAST + 2)}

    def render(P, i):
        tk = ticks[sel[i]]
        j, alpha, s = tk["j"], tk["alpha"], np.array(tk["s"][0])
        src, t1 = (P[j], alpha * g[j] + s) if alpha <= 0.5 else (P[j + 1], -(1 - alpha) * g[j] + s)
        return q8(shift(src, t1)[:, CROP[0] - WIN[0]:CROP[1] - WIN[0]])

    res = {"gates": {}}
    # (b) mouth
    ru, rg = (np.sqrt(np.mean(np.concatenate([m[k].ravel() for m in mouth]))) for k in (0, 1))
    res["b"] = (rg, ru, rg / ru, len(mouth))
    # (c) synthetic
    res["c"] = synthetic(par, fine)
    # (d) clouds
    cl = args.data / "motion-f3-clouds"
    citems = lp.pairs(cl, "gpu-tests9.log", 1, lp.CLOUD_CUTS)
    cpics, clinks, cpa, cloader = links_of(citems)
    inside = sorted({p for k in range(74, 100) for p in (cpa[k], cpa[k] + 1)})
    blended = [p for p in inside if kernel(clinks, p)]
    res["d"] = (len(inside) - len(blended), len(inside), [cpics[p] for p in blended])
    # ---- the three variants through today's tick rendering
    gates = {}
    if not args.quick:
        cf = OUT / "cache-today.json"
        key = f"{args.data}:{args.refine}"
        saved = json.loads(cf.read_text()) if cf.exists() else {}
        powers = {}
        for name, P in (("today", today), ("unguarded", ung), ("guarded", grd)):
            if name != "guarded" and key + name in saved:
                powers[name] = saved[key + name]
                continue
            t = time.time()
            vals = [seg_power([render(P, i) for i in range(s, s + T)], X, s, C0[60]) for s in SEGS]
            powers[name] = vals
            if name != "guarded":
                saved[key + name] = vals
            say(f"{name}: render + eye measure {time.time() - t:.0f} s, power by segment {vals[0]:.3f} {vals[1]:.3f}")
        cf.write_text(json.dumps(saved))
        mean = {k: float(np.mean(v)) for k, v in powers.items()}
        res["a"] = (mean, mean["guarded"] / mean["today"], mean["unguarded"] / mean["today"])
        # (e) sharpness of the hands/collar box on the shown picture, as sharp.txt (tick nf // 2) + 8 more ticks
        sharp = {}
        for i in [nf // 2] + list(np.linspace(30, nf - 30, 8).astype(int)):
            r0, r1 = (np.array(HANDS[:2]) + X[i][1] - C0[60][1]).round().astype(int)
            e = {n: grad_energy(render(P, i), r0, r1) for n, P in (("today", today), ("unguarded", ung), ("guarded", grd))}
            sharp[int(i)] = (e["guarded"] / e["today"], e["unguarded"] / e["today"])
        res["e"] = sharp

    # ---- shake (no gate): sharpness of blended against source pictures over the whole window, guard past half
    sload = cloader(cl)
    sj = [cpa[k] for k in range(3, 74)]
    sj = [p for p in sj if kernel(clinks, p)][2:-2:3]
    se, snum, sfr, shake = [0.0, 0.0, 0.0], 0, [], {}
    for p in sj:
        u, gd, fs = blend(sload, clinks, p, par, fine)
        shake[p] = (u, gd)
        for n, im in enumerate((sload(p), u, gd)):
            gy, gx = np.gradient(im[16:-16, 16:-16].astype(np.float64))
            se[n] += (gx ** 2 + gy ** 2).mean()
        sfr.append(np.mean([(f < 0.5).mean() for _, f in fs]))
        snum += 1
    res["shake"] = (se[2] / se[0], se[1] / se[0], float(np.mean(sfr)), snum)

    # ---- gate lines
    L = []
    if "a" in res:
        L.append(("a", f"hands/collar without mouth, 2-15 Hz power: guarded {res['a'][0]['guarded']:.3f} of today "
                       f"{res['a'][0]['today']:.3f} = {100 * res['a'][1]:.1f}% (unguarded {res['a'][0]['unguarded']:.3f} = "
                       f"{100 * res['a'][2]:.1f}%)", "<= 20%", res["a"][1] <= 0.20))
    rg, ru, ratio, nfr = res["b"]
    L.append(("b", f"mouth box rms vs centre over {nfr} pictures: guarded {rg:.3f}, unguarded {ru:.3f} levels, "
                   f"ratio {100 * ratio:.1f}%", "<= 25%", ratio <= 0.25))
    c = res["c"]
    L.append(("c", f"synthetic box: {c['fail']} of {c['n']} box pixels differ from the centre by > 1 level (max "
                   f"{c['maxdiff']:.0f}); failures reach {c['band']} px into the box, {c['inside']} deeper than 2 px; "
                   f"unguarded {c['ung_fail']}", "0 pixels", c["fail"] == 0))
    n_un, n_all, bl = res["d"]
    L.append(("d", f"clouds pairs 74-99: {n_un} of {n_all} pictures unblended = {100 * n_un / n_all:.1f}%"
                   + (f"; blended pictures {bl}" if bl else ""), "100%", n_un == n_all))
    if "e" in res:
        mid = res["e"][nf // 2]
        allr = [v[0] for v in res["e"].values()]
        L.append(("e", f"hands/collar gradient energy at tick {nf // 2}: guarded {100 * mid[0]:.1f}% of today "
                       f"(unguarded {100 * mid[1]:.1f}%); mean of 9 ticks {100 * np.mean(allr):.1f}%, min {100 * min(allr):.1f}%",
                  ">= 94%", mid[0] >= 0.94))
    ok = all(x[3] for x in L)
    lines = [f"({k}) {'PASS' if p else 'FAIL'}  {m}  [threshold {th}]" for k, m, th, p in L]
    lines += ["", "no gate:", f"shake shot (pairs 3-73, {res['shake'][3]} pictures): gradient energy guarded "
              f"{100 * res['shake'][0]:.1f}% of the source, unguarded {100 * res['shake'][1]:.1f}%; neighbour weight "
              f"removed past half on {100 * res['shake'][2]:.2f}% of pixel-neighbours",
              f"pan: same fraction {100 * np.mean(pan_keep):.2f}%; inside the mouth box {100 * np.mean(mouth_keep):.1f}%",
              f"settings: filter {args.filter} dilation {args.dil} T0 {args.t0} T1 {args.t1} refine {args.refine}",
              f"wall {time.time() - t_start:.0f} s, cpu {time.process_time() - cpu0:.0f} s (this process)",
              "ALL GATES PASS" if ok else "GATE FAILED"]
    for s in lines:
        say(s)
    (OUT / "gate.txt").write_text("\n".join(log) + "\n")
    (OUT / "constants.txt").write_text(
        f"T0 = {args.t0}\nT1 = {args.t1}\nfilter = {args.filter}: taps {[round(float(t), 5) for t in TAPS[args.filter]]} "
        f"(separable, applied to the aligned neighbour minus the centre, then abs)\n"
        f"dilation = {args.dil} (maximum filter, separable)\nrefine = {args.refine}\n")
    if not args.quick:
        sheet(OUT / "sheet.png", today, ung, grd, C0, load, shake, sload, mj)
    return 0 if ok else 1


def sheet(path, today, ung, grd, C0, load, shake, sload, mj):
    """Mouth and hands crops, 3 pictures over the pan, then one shake crop; today | unguarded | guarded, 3x."""
    font = ImageFont.load_default(size=16)
    rows = []
    for j in (52, 76, 100):
        dy, dx = C0[j][1] - C0[60][1], C0[j][0] - C0[60][0]
        cuts = [(45 + dy, 145 + dy, 575 + dx, 680 + dx), (200 + dy, 330 + dy, 530 + dx, 700 + dx)]
        row = []
        for r0, r1, c0, c1 in cuts:
            sl = (slice(int(round(r0)), int(round(r1))), slice(int(round(c0)) - WIN[0], int(round(c1)) - WIN[0]))
            row += [today[j][sl], ung[j][sl], grd[j][sl]]
        rows.append((f"picture {j}", row))
    p = sorted(shake)[len(shake) // 2]
    u, gd = shake[p]
    gy, gx = np.gradient(sload(p).astype(np.float64))  # the most detailed 150 x 200 block of the picture
    e = (gx ** 2 + gy ** 2)[:H - 150, :WIN[1] - WIN[0] - 200]
    r, c = max(((r, c) for r in range(16, e.shape[0] - 16, 25) for c in range(16, e.shape[1] - 16, 25)),
               key=lambda rc: e[rc[0]:rc[0] + 150, rc[1]:rc[1] + 200].mean())
    sl = (slice(r, r + 150), slice(c, c + 200))
    rows.append((f"shake picture {p}", [sload(p)[sl], u[sl], gd[sl]]))
    cell = lambda a: np.kron(np.clip(a, 0, 255), np.ones((3, 3))).astype(np.uint8)
    names = ("today", "unguarded", "guarded")
    ph = max(cell(c).shape[0] for _, r in rows for c in r) + 44
    pw = sum(cell(c).shape[1] + 6 for c in rows[0][1]) + 20
    im = Image.new("L", (pw, ph * len(rows) + 4), 24)
    dr = ImageDraw.Draw(im)
    for n, (label, row) in enumerate(rows):
        x = 4
        dr.text((4, n * ph + 2), label, fill=255, font=font)
        for k, c in enumerate(row):
            a = cell(c)
            if k == 3:
                x += 14
            im.paste(Image.fromarray(a), (x, n * ph + 42))
            dr.text((x + 2, n * ph + 22), names[k % 3], fill=200, font=font)
            x += a.shape[1] + 6
    im.save(path)


if __name__ == "__main__":
    sys.exit(main())
