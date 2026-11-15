#!/usr/bin/env python3
"""Trial: does an edge-directed 2x luma upscaler (RAISR/RAVU-lite) beat the player's upscaler?

Sub-commands: selfcheck, frames, fit, eval, crops (no argument: all of them, in that order).
CPU only. The "current" baseline is the player's polar Catmull-Rom (rpv_image::filter::Polar,
antiring 1.0) for upscales and separable Lanczos3 for reductions, reproduced here in numpy.
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

os.environ.setdefault("CUDA_VISIBLE_DEVICES", "")
for _v in ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS"):
    os.environ.setdefault(_v, "1")  # many tiny matmuls: BLAS threads only spin under the guard's nice 19
import cv2
import numpy as np

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "target/restauro2/edi-trial"
DATA = Path("/media/SSD/IA/rpv-nn")
FRAMES = DATA / "edi-trial/frames"
FFMPEG = "/home/linuxbrew/.linuxbrew/bin/ffmpeg"
ANGLES, STRENGTHS, COHERENCES = 24, 3, 3
NB = ANGLES * STRENGTHS * COHERENCES
KS = (5, 7)
FIT_TILES, EVAL_TILES, SEED = 2000, 300, 20261115
RIDGE = 1e-3
cv2.setNumThreads(2)


# ---------------------------------------------------------------- the player's filters
def kernel(f, x):
    x = np.abs(np.asarray(x, dtype=np.float64))
    if f == "bilinear":
        return np.maximum(1.0 - x, 0.0)
    if f == "catmull":
        return np.where(x < 1, 1.5 * x**3 - 2.5 * x**2 + 1.0,
                        np.where(x < 2, -0.5 * x**3 + 2.5 * x**2 - 4.0 * x + 2.0, 0.0))
    if f == "lanczos3":
        p = np.pi * np.where(x < 1e-12, 1.0, x)
        v = np.sin(p) / p * (np.sin(p / 3.0) / (p / 3.0))
        return np.where(x >= 3.0, 0.0, np.where(x < 1e-12, 1.0, v))
    raise ValueError(f)


def weight_matrix(f, n_in, n_out, offset=0.0):
    """Dense (n_out, n_in) version of rpv_image::filter::weights (clamp taps folded in)."""
    scale = max(n_in / n_out, 1.0)
    radius = scale * {"bilinear": 1.0, "catmull": 2.0, "lanczos3": 3.0}[f]
    m = np.zeros((n_out, n_in))
    for o in range(n_out):
        c = (o + 0.5) * n_in / n_out - 0.5 + offset
        ks = np.arange(int(np.ceil(c - radius)), int(np.floor(c + radius)) + 1)
        w = kernel(f, (ks - c) / scale)
        keep = w != 0.0
        ks, w = ks[keep], w[keep]
        np.add.at(m[o], np.clip(ks, 0, n_in - 1), w / w.sum())
    return m


def resize_separable(img, f, out_h, out_w):
    return weight_matrix(f, img.shape[0], out_h) @ img @ weight_matrix(f, img.shape[1], out_w).T


POLAR_R2 = 4.0
POLAR_N = 1024
_KNOTS = np.array([float(np.float32(kernel_r)) for kernel_r in
                   [(lambda r: (1.5 * r - 2.5) * r * r + 1.0 if r < 1.0
                     else (((-0.5 * r + 2.5) * r - 4.0) * r + 2.0 if r < 2.0 else 0.0))(
                       np.sqrt(i * POLAR_R2 / POLAR_N)) for i in range(POLAR_N + 1)]])


def polar_weight(s):
    s = np.asarray(s, dtype=np.float64)
    u = np.maximum(s, 0.0) * POLAR_N / POLAR_R2
    i = np.minimum(np.floor(u), POLAR_N - 1).astype(int)
    t = u - i
    w = _KNOTS[i] + t * (_KNOTS[i + 1] - _KNOTS[i])
    return np.where(s >= POLAR_R2, 0.0, w)


def antiring_fade(s):
    t = np.clip((1.5 - np.sqrt(max(s, 0.0))) / 0.5, 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def _axis_groups(n_in, n_out):
    c = (np.arange(n_out) + 0.5) * n_in / n_out - 0.5
    base = np.floor(c).astype(int)
    frac = c - base
    groups = {}
    for i, fr in enumerate(np.round(frac, 9)):
        groups.setdefault(fr, []).append(i)
    return base, frac, {k: np.array(v) for k, v in groups.items()}


def polar_upscale(img, out_h, out_w, antiring=1.0):
    """rpv_image::filter::Polar::sample over a whole plane (clamped edges), grouped by phase."""
    pad = np.pad(img, 4, mode="edge")
    by, fy, gy = _axis_groups(img.shape[0], out_h)
    bx, fx, gx = _axis_groups(img.shape[1], out_w)
    out = np.empty((out_h, out_w))
    for ky, iy in gy.items():
        for kx, ix in gx.items():
            frac_y, frac_x = fy[iy[0]], fx[ix[0]]
            ys, xs = by[iy] + 4, bx[ix] + 4
            ref = pad[np.ix_(ys, xs)]
            ssum = np.zeros_like(ref)
            lobe = np.zeros_like(ref)
            total = lobe_total = 0.0
            taps = {}
            for j in range(8):
                dy = (j - 3) - frac_y
                for i in range(8):
                    dx = (i - 3) - frac_x
                    w = float(polar_weight(dx * dx + dy * dy))
                    if w == 0.0:
                        continue
                    v = pad[np.ix_(ys + j - 3, xs + i - 3)]
                    taps[(j, i)] = v
                    ssum += w * (v - ref)
                    total += w
                    if w > 0.0:
                        lobe += w * (v - ref)
                        lobe_total += w
            result = ref + ssum / total
            mean = ref + lobe / lobe_total
            below = np.zeros_like(ref)
            above = np.zeros_like(ref)
            for j in range(2, 6):
                dy = (j - 3) - frac_y
                for i in range(2, 6):
                    dx = (i - 3) - frac_x
                    fade = antiring_fade(dx * dx + dy * dy)
                    d = (taps[(j, i)] if (j, i) in taps else pad[np.ix_(ys + j - 3, xs + i - 3)]) - mean
                    below = np.maximum(below, -d * fade)
                    above = np.maximum(above, d * fade)
            clamped = np.clip(result, mean - below, mean + above)
            out[np.ix_(iy, ix)] = result * (1 - antiring) + clamped * antiring
    return out


def current_2x(img):
    return polar_upscale(img, img.shape[0] * 2, img.shape[1] * 2)


def current_to(img, out_h, out_w):
    """The player's luma path: polar upscale when both axes grow, Lanczos3 when they shrink."""
    if out_h >= img.shape[0] and out_w >= img.shape[1]:
        return polar_upscale(img, out_h, out_w)
    return resize_separable(img, "lanczos3", out_h, out_w)


# ---------------------------------------------------------------- edge-directed upscaler
def buckets_and_strength(s, thr=None):
    gx = cv2.filter2D(s, -1, np.array([[-0.5, 0.0, 0.5]]), borderType=cv2.BORDER_REPLICATE)
    gy = cv2.filter2D(s, -1, np.array([[-0.5], [0.0], [0.5]]), borderType=cv2.BORDER_REPLICATE)
    blur = lambda a: cv2.GaussianBlur(a, (5, 5), 1.0, borderType=cv2.BORDER_REPLICATE)
    a, b, c = blur(gx * gx), blur(gx * gy), blur(gy * gy)
    disc = np.sqrt(((a - c) / 2) ** 2 + b * b)
    l1 = (a + c) / 2 + disc
    l2 = np.maximum((a + c) / 2 - disc, 0.0)
    st = np.sqrt(l1)
    mu = (st - np.sqrt(l2)) / (st + np.sqrt(l2) + 1e-6)
    theta = 0.5 * np.arctan2(2 * b, a - c)
    q = np.minimum(np.floor((theta + np.pi / 2) / np.pi * ANGLES).astype(int), ANGLES - 1)
    if thr is None:
        return st, mu, q
    sb = (st > thr["s"][0]).astype(int) + (st > thr["s"][1]).astype(int)
    cb = (mu > thr["c"][0]).astype(int) + (mu > thr["c"][1]).astype(int)
    return (q * STRENGTHS + sb) * COHERENCES + cb, st, mu


def patches(s, k):
    h = k // 2
    p = np.pad(s, h, mode="edge").astype(np.float32)
    v = np.lib.stride_tricks.sliding_window_view(p, (k, k))
    return v.reshape(-1, k * k)


CLAMP = True  # clamp every output to the min/max of its 3x3 source neighbourhood (the player's filter also clamps)


def edi_2x(s, W, thr, k):
    """One pass: the four outputs of each source pixel from its kxk patch, bucket by bucket."""
    h, w = s.shape
    bid = buckets_and_strength(s, thr)[0].ravel()
    x = patches(s, k)
    m = x.mean(axis=1, keepdims=True)
    x = x - m
    y = np.empty((h * w, 4), dtype=np.float32)
    order = np.argsort(bid, kind="stable")
    cuts = np.searchsorted(bid[order], np.arange(NB + 1))
    for b in range(NB):
        idx = order[cuts[b]:cuts[b + 1]]
        if len(idx):
            y[idx] = x[idx] @ W[b].T.astype(np.float32)
    y += m
    out = y.reshape(h, w, 2, 2).transpose(0, 2, 1, 3).reshape(2 * h, 2 * w).astype(np.float64)
    if CLAMP:
        box = np.ones((3, 3), np.uint8)
        lo = cv2.erode(s, box, borderType=cv2.BORDER_REPLICATE)
        hi = cv2.dilate(s, box, borderType=cv2.BORDER_REPLICATE)
        out = np.clip(out, np.kron(lo, np.ones((2, 2))), np.kron(hi, np.ones((2, 2))))
    return out


# ---------------------------------------------------------------- metrics
def psnr(a, b):
    mse = np.mean((np.clip(a, 0, 255) - b) ** 2)
    return 99.0 if mse < 1e-12 else 10 * np.log10(255.0**2 / mse)


def ssim(a, b):
    a = np.clip(a, 0, 255)
    c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
    g = lambda x: cv2.GaussianBlur(x, (11, 11), 1.5, borderType=cv2.BORDER_REFLECT)
    ma, mb = g(a), g(b)
    saa, sbb, sab = g(a * a) - ma * ma, g(b * b) - mb * mb, g(a * b) - ma * mb
    m = ((2 * ma * mb + c1) * (2 * sab + c2)) / ((ma * ma + mb * mb + c1) * (saa + sbb + c2))
    return float(m[5:-5, 5:-5].mean())


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# ---------------------------------------------------------------- self-check
def bilinear_weights(k):
    h = k // 2
    out = np.zeros((4, k * k))
    for dy in range(2):
        for dx in range(2):
            wy, wx = np.zeros(k), np.zeros(k)
            for ax, d in ((wy, dy), (wx, dx)):
                ax[h] = 0.75
                ax[h + (1 if d else -1)] = 0.25
            out[2 * dy + dx] = np.outer(wy, wx).ravel()
    return out


def selfcheck():
    rng = np.random.default_rng(1)
    img = rng.uniform(0, 255, (37, 41))
    thr = {"s": (5.0, 20.0), "c": (0.3, 0.6)}
    for k in KS:
        W = np.broadcast_to(bilinear_weights(k), (NB, 4, k * k)).copy()
        got = edi_2x(img, W, thr, k)
        want = resize_separable(img, "bilinear", 74, 82)
        err = np.abs(got - want).max()
        assert err < 1e-3, f"bilinear geometry k={k}: {err}"
        flat = edi_2x(np.full((16, 16), 97.0), W, thr, k)
        assert np.abs(flat - 97.0).max() < 1e-3, "flat stays flat"
        print(f"selfcheck k={k}: bilinear max err {err:.2e}, flat ok")
    # baseline reproduction, part 1: all 3632 libplacebo reference coefficients of the Rust test
    names = {0: "bilinear", 1: "catmull"}
    cache, worst, n = {}, 0.0, 0
    csv = (ROOT / "crates/rpv-image/tests/fixtures/filter.csv").read_text().splitlines()[1:]
    for line in csv:
        v = [float(x) for x in line.split(",")]
        key = (int(v[0]), int(v[1]), int(v[2]), v[3])
        if key not in cache:
            cache[key] = weight_matrix(names.get(key[0], "lanczos3"), key[1], key[2], key[3])
        worst = max(worst, abs(cache[key][int(v[4]), int(v[5])] - v[6]))
        n += 1
    assert n >= 3632 and worst < 2e-12, f"filter.csv mismatch {worst}"
    print(f"selfcheck baseline: {n} reference coefficients match, worst {worst:.1e}")
    # part 2: the polar kernel values asserted in filter_reference.rs, flat, symmetry
    assert abs(polar_weight(0.0) - 1.0) < 1e-12 and abs(polar_weight(1.0)) < 1e-12
    assert abs(polar_weight(2.25) - (-0.0625)) < 1e-4 and polar_weight(4.0) == 0.0
    dot = np.zeros((9, 9))
    dot[4, 4] = 1.0
    up = polar_upscale(dot, 72, 72, 0.8)
    assert np.abs(up - up.T).max() < 1e-12
    assert np.abs(polar_upscale(np.full((9, 9), 0.25), 72, 72, 0.8) - 0.25).max() < 1e-12
    print("selfcheck baseline: polar kernel values, symmetry and flat field match the Rust asserts")


def polarcheck(binary):
    """Compare polar_upscale with the Rust Polar::sample on a random edge image (see lab/edi/README.md)."""
    rng = np.random.default_rng(7)
    img = np.round(rng.uniform(0, 255, (20, 24)))
    img[:, 12:] = np.where(rng.uniform(size=(20, 12)) > 0.5, 255.0, 10.0)
    txt = OUT / "polar-check-input.txt"
    OUT.mkdir(parents=True, exist_ok=True)
    txt.write_text("20 24\n" + " ".join(repr(float(v)) for v in img.ravel()))
    lines = subprocess.run([binary, str(txt)], capture_output=True, text=True, check=True).stdout.split("\n")
    pos, worst = 0, 0.0
    for _ in range(2):
        oh, ow = map(int, lines[pos].split())
        got = np.array([float(v) for v in lines[pos + 1:pos + 1 + oh * ow]]).reshape(oh, ow)
        worst = max(worst, np.abs(polar_upscale(img, oh, ow) - got).max())
        pos += 1 + oh * ow
    print(f"polarcheck: numpy polar vs Rust Polar::sample, max abs diff {worst:.2e} (code values 0..255)")
    assert worst < 1e-9


# ---------------------------------------------------------------- data
def load_manifest():
    return json.load(open(DATA / "manifest.json"))


def decode_frames():
    FRAMES.mkdir(parents=True, exist_ok=True)
    eps = [s for s in load_manifest()["sources"] if s["role"] == "heldout-anime"]
    eps += [s for s in load_manifest()["held_out"] if s["role"] == "heldout-anime"]
    seen, uniq = set(), []
    for e in eps:
        if e["path"] not in seen:
            seen.add(e["path"])
            uniq.append(e)
    assert len(uniq) == 3, len(uniq)
    for ei, e in enumerate(uniq):
        w, h = e["width"], e["height"]
        assert (w, h) == (1920, 1080)
        for j in range(15):
            dst = FRAMES / f"ep{ei}_{j:02d}.png"
            if dst.exists():
                continue
            t = e["duration"] * (0.04 + 0.92 * j / 14)
            for _try in range(8):
                raw = subprocess.run(
                    [FFMPEG, "-v", "error", "-threads", "2", "-ss", f"{t:.3f}", "-i", e["path"], "-frames:v", "1",
                     "-vf", "extractplanes=y", "-f", "rawvideo", "-pix_fmt", "gray", "-"],
                    capture_output=True, check=True).stdout
                y = np.frombuffer(raw, np.uint8).reshape(h, w)
                if y.mean() > 24 and y.std() > 10:
                    break
                t += 6.0
            else:
                print(f"warning: ep{ei} frame {j} stays dark", file=sys.stderr)
            cv2.imwrite(str(dst), y)
        print(f"episode {ei}: 15 frames in {FRAMES}")


def tile_y(path):
    return cv2.imread(str(path), cv2.IMREAD_COLOR)[:, :, 2].astype(np.float64)  # BGR: R is Y'


def split_tiles():
    names = sorted(p.name for p in (DATA / "anime/hr").iterdir())
    clips = sorted({n.split("_f")[0] for n in names})
    rng = np.random.default_rng(SEED)
    rng.shuffle(clips)
    n_eval_clips = max(8, len(clips) // 8)
    eval_clips, fit_clips = set(clips[:n_eval_clips]), set(clips[n_eval_clips:])
    fit = [n for n in names if n.split("_f")[0] in fit_clips]
    ev = [n for n in names if n.split("_f")[0] in eval_clips]
    rng.shuffle(fit)
    rng.shuffle(ev)
    return fit[:FIT_TILES], ev[:EVAL_TILES]


REDUCTIONS = ("catmull", "bilinear", "lanczos3")


def reduce_to(img, f, h, w):
    return np.clip(np.round(resize_separable(img, f, h, w)), 0, 255)


# ---------------------------------------------------------------- fit
def prior_weights(k):
    h = k // 2
    out = np.zeros((4, k * k))
    for dy in range(2):
        for dx in range(2):
            axes = []
            for d in (dy, dx):
                p = 0.25 if d else -0.25
                t = np.arange(-h, h + 1)
                w = kernel("catmull", t - p)
                axes.append(w / w.sum())
            out[2 * dy + dx] = np.outer(*axes).ravel()
    return out


def fit():
    OUT.mkdir(parents=True, exist_ok=True)
    t0 = time.time()
    fit_tiles, _ = split_tiles()
    # thresholds from the source side of 200 tiles
    sts, mus = [], []
    for i, n in enumerate(fit_tiles[:200]):
        s = reduce_to(tile_y(DATA / "anime/hr" / n), REDUCTIONS[i % 3], 256, 256)
        st, mu, _ = buckets_and_strength(s)
        sts.append(st.ravel())
        mus.append(mu.ravel())
    st, mu = np.concatenate(sts), np.concatenate(mus)
    s_thr = np.quantile(st, [0.70, 0.92])
    c_thr = np.quantile(mu[st > s_thr[0]], [1 / 3, 2 / 3])
    thr = {"s": tuple(float(x) for x in s_thr), "c": tuple(float(x) for x in c_thr)}
    print("thresholds", thr, flush=True)
    A = {k: np.zeros((NB, k * k, k * k)) for k in KS}
    B = {k: np.zeros((NB, k * k, 4)) for k in KS}
    cnt = np.zeros(NB, np.int64)
    for i, n in enumerate(fit_tiles):
        hr = tile_y(DATA / "anime/hr" / n)
        s = reduce_to(hr, REDUCTIONS[i % 3], 256, 256)
        bid = buckets_and_strength(s, thr)[0].ravel()
        order = np.argsort(bid, kind="stable")
        cuts = np.searchsorted(bid[order], np.arange(NB + 1))
        cnt += np.diff(cuts)
        tgt = hr.reshape(256, 2, 256, 2).transpose(0, 2, 1, 3).reshape(-1, 4).astype(np.float32)
        for k in KS:
            x = patches(s, k)
            m = x.mean(axis=1, keepdims=True)
            x = x - m
            y = tgt - m
            for b in range(NB):
                idx = order[cuts[b]:cuts[b + 1]]
                if len(idx):
                    xb = x[idx]
                    A[k][b] += xb.T.astype(np.float64) @ xb
                    B[k][b] += xb.T.astype(np.float64) @ y[idx]
        if i % 200 == 0:
            print(f"fit tile {i}/{len(fit_tiles)} {time.time() - t0:.0f}s", flush=True)
            (OUT / "progress.txt").write_text(f"fit {i}/{len(fit_tiles)} {time.time() - t0:.0f}s\n")
    for k in KS:
        w0 = prior_weights(k)
        W = np.zeros((NB, 4, k * k))
        for b in range(NB):
            lam = RIDGE * np.trace(A[k][b]) / (k * k) + 1.0
            rhs = B[k][b] + lam * w0.T
            W[b] = np.linalg.solve(A[k][b] + lam * np.eye(k * k), rhs).T
        np.savez(OUT / f"weights-k{k}.npz", W=W, counts=cnt, s_thr=s_thr, c_thr=c_thr, k=k, seed=SEED,
                 ridge=RIDGE, tiles=len(fit_tiles))
    json.dump({"fit_seconds": time.time() - t0, "samples": int(cnt.sum())}, open(OUT / "fit-time.json", "w"))
    print(f"fit done in {time.time() - t0:.0f}s")


def load_weights(k):
    z = np.load(OUT / f"weights-k{k}.npz")
    return z["W"], {"s": tuple(z["s_thr"]), "c": tuple(z["c_thr"])}, z["counts"]


# ---------------------------------------------------------------- eval
def frame_list():
    return sorted(FRAMES.glob("ep*_*.png"))


def stats(gains):
    g = np.asarray(gains)
    return {"mean": float(g.mean()), "min": float(g.min()), "median": float(np.median(g)), "max": float(g.max())}


def evaluate():
    t0 = time.time()
    models = {k: load_weights(k) for k in KS}
    frames = frame_list()
    assert len(frames) >= 40, len(frames)
    res = {}

    def record(case, label, orig, cur, edis):
        r = res.setdefault(case, {}).setdefault(label, {"current": {"psnr": [], "ssim": []}})
        r["current"]["psnr"].append(psnr(cur, orig))
        r["current"]["ssim"].append(ssim(cur, orig))
        for k, e in edis.items():
            d = r.setdefault(f"k{k}", {"psnr": [], "ssim": []})
            d["psnr"].append(psnr(e, orig))
            d["ssim"].append(ssim(e, orig))

    for fi, p in enumerate(frames):
        full = cv2.imread(str(p), cv2.IMREAD_GRAYSCALE).astype(np.float64)
        for f in REDUCTIONS:
            s = reduce_to(full, f, 540, 960)
            cur = current_2x(s)
            record("1_clean_540_to_1080", f, full, cur, {k: edi_2x(s, *models[k][:2], k) for k in KS})
        s = reduce_to(full, "catmull", 810, 1440)
        cur = current_to(s, 1080, 1920)
        edis = {k: resize_separable(edi_2x(s, *models[k][:2], k), "lanczos3", 1080, 1920) for k in KS}
        record("3_810_to_1080", "catmull", full, cur, edis)
        print(f"eval frame {fi + 1}/{len(frames)} {time.time() - t0:.0f}s", flush=True)
        (OUT / "progress.txt").write_text(f"eval frame {fi + 1}/{len(frames)} {time.time() - t0:.0f}s\n")
    _, ev = split_tiles()
    for n in ev:
        hr = tile_y(DATA / "anime/hr" / n)
        s = tile_y(DATA / "anime/lq2x" / n)
        record("2_compressed_540_to_1080", "x264/x265", hr, current_2x(s),
               {k: edi_2x(s, *models[k][:2], k) for k in KS})
    report = {"cases": {}, "eval_seconds": time.time() - t0, "frames": len(frames), "tiles": len(ev)}
    for case, subs in res.items():
        rc = report["cases"][case] = {}
        for label, r in subs.items():
            cp, cs = np.array(r["current"]["psnr"]), np.array(r["current"]["ssim"])
            entry = {"current": {"psnr": float(cp.mean()), "ssim": float(cs.mean()), "n": len(cp)}}
            for k in KS:
                ep, es = np.array(r[f"k{k}"]["psnr"]), np.array(r[f"k{k}"]["ssim"])
                entry[f"k{k}"] = {"psnr": float(ep.mean()), "ssim": float(es.mean()),
                                  "gain_db": stats(ep - cp), "gain_ssim_mean": float((es - cs).mean()),
                                  "_gains": (ep - cp).tolist()}
            rc[label] = entry
    # pooled case 1 and decision
    pooled = {}
    for k in KS:
        g = np.concatenate([report["cases"]["1_clean_540_to_1080"][f][f"k{k}"]["_gains"] for f in REDUCTIONS])
        pooled[f"k{k}"] = stats(g)
    best = max(KS, key=lambda k: pooled[f"k{k}"]["mean"])
    report["case1_pooled_gain_db"] = pooled
    report["best_k"] = best
    report["decision"] = ("enters" if pooled[f"k{best}"]["mean"] >= 0.5 else "does not enter")
    for rc in report["cases"].values():
        for e in rc.values():
            for k in KS:
                e[f"k{k}"].pop("_gains")
    counts = load_weights(5)[2]
    srt = np.sort(counts)
    report["bucket_counts"] = {
        "buckets": NB, "samples": int(counts.sum()), "min": int(srt[0]), "median": int(np.median(srt)),
        "max": int(srt[-1]), "buckets_below_1000": int((counts < 1000).sum()),
        "buckets_empty": int((counts == 0).sum()),
        "share_of_5_largest": float(srt[-5:].sum() / counts.sum())}
    report["fit_seconds"] = json.load(open(OUT / "fit-time.json"))["fit_seconds"]
    report["weights_sha256"] = {f"k{k}": sha256(OUT / f"weights-k{k}.npz") for k in KS}
    json.dump(report, open(OUT / "report.json", "w"), indent=1)
    write_markdown(report)


def write_markdown(r):
    L = ["# Edge-directed 2x luma trial", "",
         f"Decision: **{r['decision']}** (case 1 pooled mean gain, best k={r['best_k']}: "
         f"{r['case1_pooled_gain_db'][f'k{r['best_k']}']['mean']:+.3f} dB; threshold +0.5 dB).", ""]
    p = r["case1_pooled_gain_db"]
    L.append("Case 1 pooled over the three reduction filters (dB gain over current, per frame): "
             + "; ".join(f"k={k[1:]} mean {v['mean']:+.3f} (min {v['min']:+.3f}, median {v['median']:+.3f}, "
                         f"max {v['max']:+.3f})" for k, v in p.items()))
    g3 = r["cases"]["3_810_to_1080"]["catmull"]
    L.append("")
    L.append("Case 3 (810p to 1080p) gain, stated separately: "
             + "; ".join(f"k={k} {g3[f'k{k}']['gain_db']['mean']:+.3f} dB" for k in KS))
    L += ["", "| case | variant | n | current PSNR | current SSIM | method | PSNR | SSIM | gain dB mean | min | median | max |",
          "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for case, subs in r["cases"].items():
        for label, e in subs.items():
            for k in KS:
                m = e[f"k{k}"]
                g = m["gain_db"]
                L.append(f"| {case} | {label} | {e['current']['n']} | {e['current']['psnr']:.3f} | "
                         f"{e['current']['ssim']:.4f} | edi k={k} | {m['psnr']:.3f} | {m['ssim']:.4f} | "
                         f"{g['mean']:+.3f} | {g['min']:+.3f} | {g['median']:+.3f} | {g['max']:+.3f} |")
    b = r["bucket_counts"]
    L += ["", f"Bucket samples ({b['buckets']} buckets, {b['samples']:,} source pixels): min {b['min']:,}, median "
          f"{b['median']:,}, max {b['max']:,}; empty {b['buckets_empty']}, below 1000: {b['buckets_below_1000']}; "
          f"5 largest buckets hold {b['share_of_5_largest']:.1%}.",
          f"Fit time {r['fit_seconds']:.0f} s; evaluation time {r['eval_seconds']:.0f} s "
          f"({r['frames']} frames, {r['tiles']} tiles).",
          "Weights SHA-256: " + ", ".join(f"{k} {v}" for k, v in r["weights_sha256"].items())]
    (OUT / "report.md").write_text("\n".join(L) + "\n")


# ---------------------------------------------------------------- per-frame diagnosis
def border_mse(a, b, m=8):
    e = (np.clip(a, 0, 255) - b) ** 2
    mask = np.zeros(e.shape, bool)
    mask[:m], mask[-m:], mask[:, :m], mask[:, -m:] = True, True, True, True
    return float(e[mask].mean()), float(e[~mask].mean())


def diagnose():
    """Per-frame rows for cases 1 and 3 plus loss hypotheses; merges into report.json (no re-fit)."""
    t0 = time.time()
    models = {k: load_weights(k) for k in KS}
    rows, diag = [], []
    for fi, p in enumerate(frame_list()):
        full = cv2.imread(str(p), cv2.IMREAD_GRAYSCALE).astype(np.float64)
        ep, idx = int(p.name[2]), int(p.stem.split("_")[1])
        cat = reduce_to(full, "catmull", 540, 960)
        st, mu, _ = buckets_and_strength(cat)
        thr = models[5][1]
        lap = cv2.Laplacian(full, cv2.CV_64F)
        flat = cv2.erode((cv2.GaussianBlur(np.abs(cv2.Sobel(full, cv2.CV_64F, 1, 0)), (9, 9), 0) < 2.0).astype(np.uint8), np.ones((5, 5)))
        noise = float(lap[flat > 0].std()) if flat.sum() > 5000 else float("nan")
        base = {"episode": ep, "frame": idx, "mean_luma": float(full.mean()),
                "strong_share": float((st > thr["s"][1]).mean()), "flat_share": float(flat.mean()),
                "flat_laplacian_std": noise}
        jobs = [("1_clean_540_to_1080", f, reduce_to(full, f, 540, 960)) for f in REDUCTIONS]
        jobs.append(("3_810_to_1080", "catmull", reduce_to(full, "catmull", 810, 1440)))
        for case, f, s_in in jobs:
            cur = current_2x(s_in) if case.startswith("1") else current_to(s_in, 1080, 1920)
            row = dict(base, case=case, variant=f, current_psnr=psnr(cur, full))
            for k in KS:
                e = edi_2x(s_in, *models[k][:2], k)
                if case.startswith("3"):
                    e = resize_separable(e, "lanczos3", 1080, 1920)
                row[f"k{k}_psnr"] = psnr(e, full)
                row[f"k{k}_gain"] = row[f"k{k}_psnr"] - row["current_psnr"]
                if k == 7:
                    bc, ic = border_mse(cur, full)
                    be, ie = border_mse(e, full)
                    row.update(border_mse_cur=bc, interior_mse_cur=ic, border_mse_edi=be, interior_mse_edi=ie,
                               out_of_range_share=float(((e < 0) | (e > 255)).mean()),
                               unclipped_gain=float(10 * np.log10(np.mean((np.clip(cur, 0, 255) - full) ** 2) /
                                                                  np.mean((e - full) ** 2))))
            rows.append(row)
        print(f"diagnose frame {fi + 1}/45 {time.time() - t0:.0f}s", flush=True)
        (OUT / "progress.txt").write_text(f"diagnose {fi + 1}/45 {time.time() - t0:.0f}s\n")
    sums = {}
    for k in KS:
        W = models[k][0]
        raw = W.sum(axis=2)
        # effective sum after the patch-mean form: weights act on (x - mean), so a constant stays constant
        flat = edi_2x(np.full((32, 32), 123.0), *models[k][:2], k)
        sums[f"k{k}"] = {"raw_min": float(raw.min()), "raw_max": float(raw.max()),
                         "flat_image_max_error": float(np.abs(flat - 123.0).max())}
    rep = json.load(open(OUT / "report.json"))
    rep["per_frame"] = rows
    rep["weight_sums"] = sums
    json.dump(rep, open(OUT / "report.json", "w"), indent=1)
    write_diagnosis(rep)


def write_diagnosis(rep):
    rows = rep["per_frame"]
    L = ["", "## Per-frame losses (cases 1 and 3; best k=%d)" % rep["best_k"], ""]
    for case in ("1_clean_540_to_1080", "3_810_to_1080"):
        rs = sorted((r for r in rows if r["case"] == case), key=lambda r: r[f"k{rep['best_k']}_gain"])[:8]
        L += [f"Worst 8, {case}:", "",
              "| ep | frame | variant | mean luma | current PSNR | k5 PSNR | k7 PSNR | k7 gain | strong share | flat noise |",
              "|---|---|---|---|---|---|---|---|---|---|"]
        for r in rs:
            L.append(f"| {r['episode']} | {r['frame']} | {r['variant']} | {r['mean_luma']:.1f} | {r['current_psnr']:.2f} | "
                     f"{r['k5_psnr']:.2f} | {r['k7_psnr']:.2f} | {r['k7_gain']:+.2f} | {r['strong_share']:.3f} | "
                     f"{r['flat_laplacian_std']:.2f} |")
        L.append("")
    (OUT / "report.md").write_text((OUT / "report.md").read_text().split("\n## Per-frame losses")[0].rstrip("\n") + "\n"
                                   + "\n".join(L) + "\n")


# ---------------------------------------------------------------- crops
def crops():
    rep = json.load(open(OUT / "report.json"))
    k = rep["best_k"]
    W, thr, _ = load_weights(k)
    d = OUT / "crops"
    d.mkdir(parents=True, exist_ok=True)
    picks = []
    for fi, p in enumerate(frame_list()):
        full = cv2.imread(str(p), cv2.IMREAD_GRAYSCALE).astype(np.float64)
        for case, (sh, sw, win) in {"c1": (540, 960, 128), "c3": (810, 1440, 192)}.items():
            s = reduce_to(full, "catmull", sh, sw)
            st, mu, _ = buckets_and_strength(s)
            score = cv2.boxFilter(np.minimum(st, 60.0) * mu, -1, (win, win), normalize=True)
            score[:win // 2] = score[-win // 2:] = 0
            score[:, :win // 2] = score[:, -win // 2:] = 0
            y, x = np.unravel_index(np.argmax(score), score.shape)
            picks.append((float(score[y, x]), case, fi, p, y - win // 2, x - win // 2, win))
    chosen, used = [], set()
    for want, n in (("c1", 5), ("c3", 3)):
        for sc, case, fi, p, y, x, win in sorted((q for q in picks if q[1] == want), reverse=True):
            if len(chosen) and sum(1 for c in chosen if c[1] == want) >= n:
                break
            if (want, fi) in used:
                continue
            used.add((want, fi))
            chosen.append((sc, case, fi, p, y, x, win))
    for sc, case, fi, p, y, x, win in chosen:
        full = cv2.imread(str(p), cv2.IMREAD_GRAYSCALE).astype(np.float64)
        if case == "c1":
            s = reduce_to(full, "catmull", 540, 960)
            cur, edi = current_2x(s), edi_2x(s, W, thr, k)
            oy, ox, size = 2 * y, 2 * x, 256
        else:
            s = reduce_to(full, "catmull", 810, 1440)
            cur = current_to(s, 1080, 1920)
            edi = resize_separable(edi_2x(s, W, thr, k), "lanczos3", 1080, 1920)
            oy, ox, size = round(y * 4 / 3), round(x * 4 / 3), 256
        tri = [np.clip(a[oy:oy + size, ox:ox + size], 0, 255) for a in (cur, edi, full)]
        cv2.imwrite(str(d / f"{case}_ep{fi // 15}_{fi % 15:02d}_y{oy}_x{ox}.png"),
                    np.hstack(tri).round().astype(np.uint8))
    print(f"{len(chosen)} triptychs in {d} (current | edge-directed k={k} | original)")


def crops_worst(name):
    """4 triptychs (current | edge-directed | original) of the worst-loss regions; regions are fixed on the first call."""
    rep = json.load(open(OUT / "report.json"))
    k = rep["best_k"]
    W, thr, _ = load_weights(k)
    d = OUT / name
    d.mkdir(parents=True, exist_ok=True)
    reg_file = OUT / "crops-worst-regions.json"
    if reg_file.exists():
        regions = json.load(open(reg_file))
    else:
        regions, seen = [], set()
        for case in ("3_810_to_1080", "1_clean_540_to_1080"):
            rows = sorted((r for r in rep["per_frame"] if r["case"] == case), key=lambda r: r[f"k{k}_gain"])
            n = 0
            for r in rows:
                if (case, r["episode"], r["frame"]) in seen:
                    continue
                seen.add((case, r["episode"], r["frame"]))
                regions.append({"case": case, "episode": r["episode"], "frame": r["frame"], "variant": r["variant"]})
                n += 1
                if n == 2:
                    break
    out_regions = []
    for g in regions:
        full = cv2.imread(str(FRAMES / f"ep{g['episode']}_{g['frame']:02d}.png"), cv2.IMREAD_GRAYSCALE).astype(np.float64)
        if g["case"].startswith("3"):
            s_in = reduce_to(full, g["variant"], 810, 1440)
            cur = current_to(s_in, 1080, 1920)
            edi = resize_separable(edi_2x(s_in, W, thr, k), "lanczos3", 1080, 1920)
        else:
            s_in = reduce_to(full, g["variant"], 540, 960)
            cur, edi = current_2x(s_in), edi_2x(s_in, W, thr, k)
        if "y" not in g:
            diff = (np.clip(edi, 0, 255) - full) ** 2 - (np.clip(cur, 0, 255) - full) ** 2
            sc = cv2.boxFilter(diff, -1, (256, 256), normalize=True)
            sc[:128] = sc[-128:] = -1e9
            sc[:, :128] = sc[:, -128:] = -1e9
            y, x = np.unravel_index(np.argmax(sc), sc.shape)
            g["y"], g["x"] = int(y - 128), int(x - 128)
        tri = [np.clip(a[g["y"]:g["y"] + 256, g["x"]:g["x"] + 256], 0, 255) for a in (cur, edi, full)]
        cv2.imwrite(str(d / f"{g['case'][:1]}_ep{g['episode']}_f{g['frame']:02d}_{g['variant']}.png"),
                    np.hstack(tri).round().astype(np.uint8))
        out_regions.append(g)
    json.dump(out_regions, open(reg_file, "w"))
    print(f"{len(out_regions)} worst-region triptychs in {d} (current | edge-directed k={k} | original)")


# ---------------------------------------------------------------- main
def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", nargs="?", default="all",
                    choices=["all", "selfcheck", "frames", "fit", "eval", "crops", "polarcheck", "diagnose", "crops-worst", "crops-worst-after"])
    ap.add_argument("--binary", help="polarcheck: built polar_ref binary")
    a = ap.parse_args()
    cmd = a.cmd
    if cmd.startswith("crops-worst"):
        return crops_worst(cmd)
    if cmd == "diagnose":
        return diagnose()
    if cmd == "polarcheck":
        return polarcheck(a.binary)
    steps = {"selfcheck": selfcheck, "frames": decode_frames, "fit": fit, "eval": evaluate, "crops": crops}
    for name in (steps if cmd == "all" else [cmd]):
        print(f"== {name}", flush=True)
        steps[name]()


if __name__ == "__main__":
    main()
