#!/usr/bin/env python3
"""Two-layer split without a positional hint (plan round 3, step G1).

Reference for the Rust port (`crates/rpv/src/layers.rs`, step G2) and for the GPU block-sum pass
(step G3). Reads the pan pairs of `target/motion-f3` and the shake/clouds pairs of
`target/motion-f3-clouds`, computes the per-block sums, runs `Layers`, writes the outputs and, with
`--gate`, measures the result in the image by phase correlation (independent of the fit).

Block sums (what G3 implements in WGSL)
---------------------------------------
Luma in 8-bit code values (0..255, a texture read in 0..1 is multiplied by 255). Pixel p has its
centre at integer + 0.5. `g` is the pair's global motion (source px): b is a displaced by +g.

  bw(q)   = bilinear sample of b at q + g (texel centres at integer + 0.5)
  B3      = 3x3 binomial [1 2 1]^T [1 2 1] / 16
  sa(q)   = sum_{|i|,|j|<=1} B3[i,j] * a(q + (i,j))
  sb(q)   = sum_{|i|,|j|<=1} B3[i,j] * bw(q + (i,j))
  m(q)    = (sa(q) + sb(q)) / 2
  Ix(p)   = (m(p - (2,0)) - 8 m(p - (1,0)) + 8 m(p + (1,0)) - m(p + (2,0))) / 12
  Iy(p)   = (m(p - (0,2)) - 8 m(p - (0,1)) + 8 m(p + (0,1)) - m(p + (0,2))) / 12
            (5-tap derivative: the 3-tap one overstates the shift by ~5 %, this one by ~2 %)
  It(p)   = sb(p) - sa(p)
  pixel p is summed iff  Ix^2 + Iy^2 >= TEX2  and the 7x7 stencil around p lies inside a and the
  7x7 stencil around p + g lies inside b (all bilinear taps in range):
  3 <= p.x < w - 3, 3 <= p.y < h - 3, 3 <= p.x + g.x <= w - 5, 3 <= p.y + g.y <= h - 5 (integer p,
  i.e. the pixel's corner; the centre is p + 0.5).
  Block (c, r) = pixels x in [16c, 16c+16), y in [16r, 16r+16); f32 sums:
    xx += Ix*Ix   xy += Ix*Iy   yy += Iy*Iy   xt += Ix*It   yt += Iy*It
The residual motion r of a block (b at p + g + r matches a at p) solves
  [xx xy; xy yy] r = -[xt; yt].

Layers (port this; f32 inputs, every internal value float64, mask u8)
---------------------------------------------------------------------
See class `Layers` below; constants are the `L_*` names.

blocks.bin (little-endian)
--------------------------
  header: b"RPVL", u32 version=1, u32 cols=80, u32 rows=45, u32 block=16, u32 pairs
  per pair, fixed size:
    u8 set (0 = motion-f3 pan, 1 = motion-f3-clouds), u8 cut (1 = Layers.reset() before this
    pair), u16 zero, u32 pair index within the set, u32 frame a, u32 frame b,
    f32 global x, f32 global y,
    rows*cols*5 f32: blocks row by row, cols per row, each (xx, xy, yy, xt, yt).
delta.csv: one line per pair, see `CSV_COLUMNS`.
"""
import argparse
import re
import struct
import sys
import time
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target/layers-proto"
PAN = ROOT / "target/motion-f3"
CLOUDS = ROOT / "target/motion-f3-clouds"
W, H = 1280, 720
BLOCK = 16
COLS, ROWS = (W + BLOCK - 1) // BLOCK, (H + BLOCK - 1) // BLOCK
TEX2 = 4.0  # per-pixel |grad|^2 (8-bit units per px) below which a pixel is textureless
STEP = 41_708_333
REFRESH = 6_066_232
CLOUD_CUTS = (1, 2, 3, 74, 100)  # harness data: the verdict supplies cuts in the player
SHAKE = range(3, 74)

# ---------------------------------------------------------------------------------------------
# Layers constants (verbatim into layers.rs)
L_MIN_TEX = 400.0  # block is textured if xx + yy >= this
L_COND_MIN = 200.0  # cold start: block solution used if min eigenvalue >= this ...
L_COND_RATIO = 0.1  # ... and min/max eigenvalue >= this
L_DECAY = 0.85  # score kept per evidence pair (pairs below L_D_SMALL keep the score as it is)
L_GAIN = 1.0  # score gain per px of |d1 - d0|
L_SAT = 0.5  # spatial support at which a block is wholly in layer 1
L_NREF = 4000.0  # texture (d^T A d / |d|^2) at which a block's evidence is fully trusted
L_EV_CLIP = 1.5  # normalised evidence clipped to +-this
L_D_SMALL = 0.08  # px; a pair with |d1 - d0| below this neither changes nor decays the score
L_CONF = 0.75  # a block is confidently in layer 1 if m >= L_CONF
L_NEIGH = 4  # a block is in layer 1 only if this many of its 8 neighbours have score > 0
L_SHARE1 = 0.08  # layer 1 exists if this share of the textured blocks is confidently in it
L_SHARE0 = 0.5  # layer 0 (the rest) keeps at least this share of the textured blocks
L_D_MAX = 1.0  # px; |d1 - d0| above this switches the split off
L_HOLD = 6  # consecutive pairs meeting the conditions before the split is on
L_SWAP = 0.5  # a pair whose confident blocks agree with the previous mask below this share swapped
L_ROUNDS = 3  # cold start reassignment rounds
L_SEED = 0.25  # cold start: score given to each block of the compact group (minus to the rest)
L_OWN0 = False  # layer 0 moves by the global (False, variant i) or by its own fitted motion (True, ii)


def solve2(a, b, c, x, y):
    """[a b; b c] d = [x; y] in float64; zero if singular."""
    det = a * c - b * b
    if abs(det) < 1e-9 * max(1.0, (a + c) ** 2):
        return [0.0, 0.0]
    return [(c * x - b * y) / det, (a * y - b * x) / det]


class Layers:
    """Layer 1 = one spatially coherent region whose motion departs from the rest; layer 0 = the
    rest (the default: weak, undecided or isolated blocks stay in layer 0). Five block sums only.
    Port-friendly: plain loops over blocks.

    Per pair: move the score by the previous global; if no layer-1 region exists yet, cold start
    (two groups from the per-block solutions, the spatially more compact one seeds layer 1);
    otherwise fit d1 on the mask and d0 on its complement and add each block's evidence to its score
    (the score decays only on pairs that bring evidence). The mask is the 3x3 mean of the score,
    kept only where the block has L_NEIGH positive neighbours.
    """

    def __init__(self, cols=COLS, rows=ROWS):
        self.cols, self.rows = cols, rows
        self.reset()

    def reset(self):
        n = self.cols * self.rows
        self.score = [0.0] * n  # f64; > 0 leans to layer 1
        self.last_global = None  # f64 x, y of the previous pair
        self.age = 0  # consecutive pairs meeting the conditions
        self.on = False
        self._mask = bytes(n)
        self.prev_m = None  # f64 per block, previous pair's m (for the swap check)
        # diagnostics, not part of the contract
        self.info = {}
        self.colds = 0  # cold-start pairs since the last reset
        self.seeded = False  # the split has been on in this shot: no more cold starts

    def mask(self):
        return self._mask

    def _shift_score(self, g):
        """score(r, c) <- score(r - gy/16, c - gx/16), bilinear by hand, zero outside."""
        sx, sy = g[0] / BLOCK, g[1] / BLOCK
        cols, rows, old = self.cols, self.rows, self.score
        out = [0.0] * (cols * rows)
        for r in range(rows):
            fy = r - sy
            y0 = int(np.floor(fy))
            ty = fy - y0
            for c in range(cols):
                fx = c - sx
                x0 = int(np.floor(fx))
                tx = fx - x0
                acc = 0.0
                for yy, wy in ((y0, 1.0 - ty), (y0 + 1, ty)):
                    if wy == 0.0 or yy < 0 or yy >= rows:
                        continue
                    for xx, wx in ((x0, 1.0 - tx), (x0 + 1, tx)):
                        if wx == 0.0 or xx < 0 or xx >= cols:
                            continue
                        acc += wy * wx * old[yy * cols + xx]
                out[r * cols + c] = acc
        self.score = out

    def _support(self, score):
        """m per block: 3x3 mean of the score over L_SAT, clamped to 0..1, and 0 unless the block
        itself is positive with at least L_NEIGH positive neighbours (isolated blocks drop out)."""
        cols, rows = self.cols, self.rows
        m = [0.0] * (cols * rows)
        for r in range(rows):
            for c in range(cols):
                i = r * cols + c
                if score[i] <= 0.0:
                    continue
                acc, k, pos = 0.0, 0, 0
                for rr in range(max(r - 1, 0), min(r + 2, rows)):
                    for cc in range(max(c - 1, 0), min(c + 2, cols)):
                        j = rr * cols + cc
                        acc += score[j]
                        k += 1
                        if j != i and score[j] > 0.0:
                            pos += 1
                if pos < L_NEIGH:
                    continue
                v = acc / k / L_SAT
                m[i] = 0.0 if v < 0.0 else 1.0 if v > 1.0 else v
        return m

    def _solve(self, blocks, tex, weight):
        """Weighted sum of the normal equations of the textured blocks; residual motion."""
        a = b = c = x = y = 0.0
        for i in tex:
            w = weight[i]
            if w == 0.0:
                continue
            bl = blocks[i]
            a += w * bl[0]
            b += w * bl[1]
            c += w * bl[2]
            x -= w * bl[3]
            y -= w * bl[4]
        return solve2(a, b, c, x, y)

    @staticmethod
    def _evidence(bl, d0, d1):
        """E(d0) - E(d1) with E(d) = sum (It + grad.d)^2 up to a constant; > 0: d1 fits better.
        Also d^T A d for d = d1 - d0."""
        xx, xy, yy, xt, yt = (float(v) for v in bl)

        def e(d):
            return 2.0 * (d[0] * xt + d[1] * yt) + d[0] * d[0] * xx + 2.0 * d[0] * d[1] * xy + d[1] * d[1] * yy

        dx, dy = d1[0] - d0[0], d1[1] - d0[1]
        den = dx * dx * xx + 2.0 * dx * dy * xy + dy * dy * yy
        return e(d0) - e(d1), den

    def _spread(self, idx):
        """Spatial spread of a group of blocks: trace of the covariance of (col, row)."""
        if not idx:
            return float("inf")
        n = float(len(idx))
        mc = sum(i % self.cols for i in idx) / n
        mr = sum(i // self.cols for i in idx) / n
        return sum((i % self.cols - mc) ** 2 + (i // self.cols - mr) ** 2 for i in idx) / n

    def _cold(self, blocks, tex):
        """Split well-conditioned per-block solutions along their principal axis, reassign, and
        orient: layer 1 is the group with the smaller spatial spread (the compact one)."""
        pts = []
        for i in tex:
            xx, xy, yy, xt, yt = (float(v) for v in blocks[i])
            tr, det = xx + yy, xx * yy - xy * xy
            disc = max(tr * tr / 4.0 - det, 0.0) ** 0.5
            lmin, lmax = tr / 2.0 - disc, tr / 2.0 + disc
            if lmin >= L_COND_MIN and lmin >= L_COND_RATIO * lmax:
                pts.append((i, solve2(xx, xy, yy, -xt, -yt)))
        if len(pts) < 8:
            return None
        n = float(len(pts))
        mx = sum(p[1][0] for p in pts) / n
        my = sum(p[1][1] for p in pts) / n
        cxx = sum((p[1][0] - mx) ** 2 for p in pts) / n
        cyy = sum((p[1][1] - my) ** 2 for p in pts) / n
        cxy = sum((p[1][0] - mx) * (p[1][1] - my) for p in pts) / n
        # largest eigenvector of [cxx cxy; cxy cyy]
        lam = (cxx + cyy) / 2.0 + (max((cxx - cyy) ** 2 / 4.0 + cxy * cxy, 0.0)) ** 0.5
        ux, uy = (lam - cyy, cxy) if abs(lam - cyy) + abs(cxy) > 1e-12 else (1.0, 0.0)
        if abs(ux) + abs(uy) < 1e-12 or (cxx >= cyy and abs(cxy) < 1e-12):
            ux, uy = (1.0, 0.0) if cxx >= cyy else (0.0, 1.0)
        nu = (ux * ux + uy * uy) ** 0.5
        ux, uy = ux / nu, uy / nu
        s = sorted(((p[1][0] - mx) * ux + (p[1][1] - my) * uy, p[0]) for p in pts)
        c0, c1 = s[len(s) // 4][0], s[(3 * len(s)) // 4][0]
        for _ in range(8):  # 1-D two-means
            thr = (c0 + c1) / 2.0
            lo = [v for v, _ in s if v < thr]
            hi = [v for v, _ in s if v >= thr]
            if not lo or not hi:
                return None
            c0, c1 = sum(lo) / len(lo), sum(hi) / len(hi)
        thr = (c0 + c1) / 2.0
        side = [0.0] * (self.cols * self.rows)
        for v, i in s:
            side[i] = 1.0 if v >= thr else 0.0
        member = [i for _, i in s]
        for _ in range(L_ROUNDS):
            w0 = [0.0] * len(side)
            for i in member:
                w0[i] = 1.0 - side[i]
            d0 = self._solve(blocks, member, w0)
            d1 = self._solve(blocks, member, side)
            side = [0.0] * len(side)
            member = tex
            for i in tex:
                e, _ = self._evidence(blocks[i], d0, d1)
                side[i] = 1.0 if e > 0.0 else 0.0
        # Spatially coherent part of each group (>= L_NEIGH same-group textured neighbours).
        is_tex = [False] * len(side)
        for i in tex:
            is_tex[i] = True
        core = ([], [])
        for i in tex:
            r, c = divmod(i, self.cols)
            same = 0
            for rr in range(max(r - 1, 0), min(r + 2, self.rows)):
                for cc in range(max(c - 1, 0), min(c + 2, self.cols)):
                    j = rr * self.cols + cc
                    if j != i and is_tex[j] and side[j] == side[i]:
                        same += 1
            if same >= L_NEIGH:
                core[int(side[i])].append(i)
        flip = self._spread(core[0]) < self._spread(core[1])
        one = core[0] if flip else core[1]
        w1 = [0.0] * len(side)
        w0 = [0.0] * len(side)
        for i in tex:
            w0[i] = 1.0
        for i in one:
            w1[i], w0[i] = 1.0, 0.0
        d0 = self._solve(blocks, tex, w0)
        d1 = self._solve(blocks, tex, w1)
        return d0, d1, one

    def push(self, global_, blocks, cols):
        """Motion of each layer (source px); both = global while the split is off."""
        assert cols == self.cols
        g = [float(global_[0]), float(global_[1])]
        if self.last_global is not None:
            self._shift_score(self.last_global)
        self.last_global = g
        n = self.cols * self.rows
        tex = [i for i in range(n) if float(blocks[i][0]) + float(blocks[i][2]) >= L_MIN_TEX]
        nt = len(tex)
        is_tex = [False] * n
        for i in tex:
            is_tex[i] = True
        m = self._support(self.score)
        n1 = sum(1 for i in tex if m[i] >= L_CONF)
        # Cold start only until the split first goes on in this shot; afterwards the mask persists
        # and follows the motion (a weak pair switches the split off, it never reseeds).
        cold = nt > 0 and n1 < L_SHARE1 * nt and not self.seeded
        d0 = d1 = [0.0, 0.0]
        if cold:
            self.colds += 1
            r = self._cold(blocks, tex)
            if r is not None:
                d0, d1, one = r
                # Seed (added, so repeated cold pairs accumulate rather than erase): the compact
                # group leans to layer 1, every other textured block to layer 0.
                is_one = [False] * n
                for i in one:
                    is_one[i] = True
                for i in tex:
                    self.score[i] += L_SEED if is_one[i] else -L_SEED
        elif nt:
            d0 = self._solve(blocks, tex, [1.0 - v for v in m])
            d1 = self._solve(blocks, tex, m)
        dd = ((d1[0] - d0[0]) ** 2 + (d1[1] - d0[1]) ** 2) ** 0.5
        if nt and dd >= L_D_SMALL:
            for i in tex:
                e, den = self._evidence(blocks[i], d0, d1)
                if den <= 0.0:
                    continue
                ev = e / den
                ev = -L_EV_CLIP if ev < -L_EV_CLIP else L_EV_CLIP if ev > L_EV_CLIP else ev
                conf = den / (dd * dd * L_NREF)
                conf = 1.0 if conf > 1.0 else conf
                self.score[i] = L_DECAY * self.score[i] + L_GAIN * dd * conf * ev
        # Textureless blocks take the mean score of their 3x3 neighbourhood (floods flat areas).
        src = list(self.score)
        for r in range(self.rows):
            for c in range(self.cols):
                i = r * self.cols + c
                if is_tex[i]:
                    continue
                acc, k = 0.0, 0
                for rr in range(max(r - 1, 0), min(r + 2, self.rows)):
                    for cc in range(max(c - 1, 0), min(c + 2, self.cols)):
                        acc += src[rr * self.cols + cc]
                        k += 1
                self.score[i] = acc / k
        m = self._support(self.score)
        if nt:
            d0 = self._solve(blocks, tex, [1.0 - v for v in m])
            d1 = self._solve(blocks, tex, m)
        dd = ((d1[0] - d0[0]) ** 2 + (d1[1] - d0[1]) ** 2) ** 0.5
        conf1 = sum(1 for i in tex if m[i] >= L_CONF)
        conf0 = sum(1 for i in tex if m[i] <= 1.0 - L_CONF)
        # Swap check: confident blocks against the previous pair's mask (already moved with g).
        agree = tot = 0
        if self.prev_m is not None:
            for i in tex:
                if (m[i] >= L_CONF or m[i] <= 1.0 - L_CONF) and abs(self.prev_m[i] - 0.5) >= 0.25:
                    tot += 1
                    agree += int((m[i] > 0.5) == (self.prev_m[i] > 0.5))
        swapped = tot > 0 and agree < L_SWAP * tot
        ok = (nt > 0 and conf1 >= L_SHARE1 * nt and conf0 >= L_SHARE0 * nt and dd <= L_D_MAX
              and not swapped and not cold)
        self.age = self.age + 1 if ok else 0
        self.on = self.age >= L_HOLD
        self.seeded |= self.on
        # prev_m for the next pair is this mask moved by g.
        keep = self.score
        self._shift_score(g)
        self.prev_m = self._support(self.score)
        self.score = keep
        self.info = dict(tex=nt, conf0=conf0, conf1=conf1, cold=cold, dd=dd, swapped=swapped,
                         r0=d0, r1=d1, m=m, colds=self.colds)
        if self.on:
            self._mask = bytes(int(round(255.0 * v)) for v in m)
            b0 = [g[0] + d0[0], g[1] + d0[1]] if L_OWN0 else list(g)
            return [b0, [g[0] + d1[0], g[1] + d1[1]]]
        self._mask = bytes(n)
        return [g, list(g)]


# ---------------------------------------------------------------------------------------------
# Inputs and block sums


def pgm(p):
    b = open(p, "rb").read()
    h = b.split(b"\n", 3)
    w, hh = map(int, h[1].split())
    return np.frombuffer(h[3], np.uint8).reshape(hh, w).astype(np.float32)


def pairs(dirpath, logname, set_id, cuts):
    log = open(dirpath / logname).read()
    out = []
    for mt in re.finditer(r"(\d+)-(\d+)-(\d+): global (-?[\d.]+) (-?[\d.]+)", log):
        n, fa, fb = int(mt.group(1)), int(mt.group(2)), int(mt.group(3))
        tag = f"{mt.group(1)}-{mt.group(2)}-{mt.group(3)}"
        out.append(dict(set=set_id, n=n, fa=fa, fb=fb, tag=tag, g=(float(mt.group(4)), float(mt.group(5))),
                        cut=int(n == 0 or n in cuts), dir=dirpath))
    return out


def bilinear(img, x, y):
    """Sample img at continuous pixel coords (x, y) where texel centres sit at integer + 0.5."""
    h, w = img.shape
    u, v = x - 0.5, y - 0.5
    x0, y0 = np.floor(u).astype(np.int64), np.floor(v).astype(np.int64)
    tx, ty = (u - x0).astype(np.float32), (v - y0).astype(np.float32)
    x0c, x1c = np.clip(x0, 0, w - 1), np.clip(x0 + 1, 0, w - 1)
    y0c, y1c = np.clip(y0, 0, h - 1), np.clip(y0 + 1, 0, h - 1)
    return ((img[y0c, x0c] * (1 - tx) + img[y0c, x1c] * tx) * (1 - ty)
            + (img[y1c, x0c] * (1 - tx) + img[y1c, x1c] * tx) * ty)


def binom3(x):
    y = np.empty_like(x)
    y[:, 1:-1] = (x[:, :-2] + 2 * x[:, 1:-1] + x[:, 2:]) / 4
    y[:, 0], y[:, -1] = x[:, 0], x[:, -1]
    z = np.empty_like(y)
    z[1:-1] = (y[:-2] + 2 * y[1:-1] + y[2:]) / 4
    z[0], z[-1] = y[0], y[-1]
    return z


def block_sums(a, b, g):
    h, w = a.shape
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    bw = bilinear(b, xx + 0.5 + g[0], yy + 0.5 + g[1])
    sa, sb = binom3(a), binom3(bw)
    m = (sa + sb) / 2
    ix = np.zeros_like(m)
    iy = np.zeros_like(m)
    ix[:, 2:-2] = (m[:, :-4] - 8 * m[:, 1:-3] + 8 * m[:, 3:-1] - m[:, 4:]) / 12
    iy[2:-2] = (m[:-4] - 8 * m[1:-3] + 8 * m[3:-1] - m[4:]) / 12
    it = sb - sa
    valid = np.zeros((h, w), bool)
    valid[3:-3, 3:-3] = True
    # 7x7 stencil around p + g inside b: centre +-3 px plus the bilinear tap
    bx, by = xx + g[0], yy + g[1]
    valid &= (bx >= 3) & (bx <= w - 5) & (by >= 3) & (by <= h - 5)
    valid &= ix * ix + iy * iy >= TEX2
    v = valid.astype(np.float32)
    terms = np.stack([ix * ix, ix * iy, iy * iy, ix * it, iy * it]) * v
    pad = np.zeros((5, ROWS * BLOCK, COLS * BLOCK), np.float32)
    pad[:, :h, :w] = terms
    s = pad.reshape(5, ROWS, BLOCK, COLS, BLOCK).sum(axis=(2, 4), dtype=np.float64).astype(np.float32)
    return np.ascontiguousarray(s.transpose(1, 2, 0)).reshape(ROWS * COLS, 5), valid


# ---------------------------------------------------------------------------------------------
# Measurement (independent of the fit): phase correlation per region

REGIONS = {"bgL": (0, 720, 0, 300), "bgR": (0, 720, 980, 1280), "char": (60, 660, 420, 860)}


def highpass(x):
    from scipy.ndimage import gaussian_filter
    return x - gaussian_filter(x, 3)


def _win(shape):
    return np.hanning(shape[0])[:, None] * np.hanning(shape[1])[None, :]


def pc(a, b, parabolic=False, weight=None):
    """Shift d with b(p) ~ a(p - d), phase correlation of high-passed, windowed crops.
    Sub-pixel by an upsampled DFT of the cross-power spectrum (exact sinc peak), or parabolic.
    `weight` (same shape, 0..1) restricts the measure to a class of pixels (information only)."""
    wnd = _win(a.shape) if weight is None else _win(a.shape) * weight
    A = np.fft.fft2(highpass(a) * wnd)
    B = np.fft.fft2(highpass(b) * wnd)
    R = B * np.conj(A)
    R /= np.abs(R) + 1e-3 * np.abs(R).max()
    c = np.fft.ifft2(R).real
    ny, nx = c.shape
    y, x = np.unravel_index(c.argmax(), c.shape)
    if parabolic:
        def sub(v, i, n):
            l, m_, r = v[(i - 1) % n], v[i], v[(i + 1) % n]
            d = l - 2 * m_ + r
            return 0 if d == 0 else 0.5 * (l - r) / d
        dx, dy = x + sub(c[y], x, nx), y + sub(c[:, x], y, ny)
    else:
        fy, fx = np.fft.fftfreq(ny) * ny, np.fft.fftfreq(nx) * nx
        dy, dx = float(y), float(x)
        for span, up in ((1.5, 20), (0.1, 200)):
            oy = dy + np.arange(-span, span + 1e-9, 1 / up)
            ox = dx + np.arange(-span, span + 1e-9, 1 / up)
            Ey = np.exp(2j * np.pi * np.outer(oy, fy) / ny)
            Ex = np.exp(2j * np.pi * np.outer(fx, ox) / nx)
            s = (Ey @ R @ Ex).real
            j, k = np.unravel_index(s.argmax(), s.shape)
            dy, dx = oy[j], ox[k]
    if dx > nx / 2:
        dx -= nx
    if dy > ny / 2:
        dy -= ny
    return float(dx), float(dy)


def mask_field(mask, xs, ys):
    """Per-pixel m: block mask (u8) bilinear between block centres, clamped at the edges."""
    mk = np.frombuffer(mask, np.uint8).reshape(ROWS, COLS).astype(np.float32) / 255
    u = np.clip((xs - BLOCK / 2) / BLOCK, 0, COLS - 1)
    v = np.clip((ys - BLOCK / 2) / BLOCK, 0, ROWS - 1)
    x0, y0 = np.minimum(np.floor(u).astype(int), COLS - 2), np.minimum(np.floor(v).astype(int), ROWS - 2)
    tx, ty = u - x0, v - y0
    return ((mk[y0, x0] * (1 - tx) + mk[y0, x0 + 1] * tx) * (1 - ty)
            + (mk[y0 + 1, x0] * (1 - tx) + mk[y0 + 1, x0 + 1] * tx) * ty)


def halfway(a, b, region, base, delta, mask):
    """The two alpha = 0.5 images of the camera branch over a region: a carried forward and b back by
    half the per-pixel motion base + m * delta, m read at p - 0.5 * base. Cubic spline sampling keeps
    interpolation error out of the measure."""
    from scipy.ndimage import map_coordinates
    y0, y1, x0, x1 = region
    ys, xs = np.mgrid[y0:y1, x0:x1].astype(np.float64) + 0.5
    if mask is None:
        mx, my = np.full_like(xs, base[0]), np.full_like(ys, base[1])
    else:
        m = mask_field(mask, xs - 0.5 * base[0], ys - 0.5 * base[1])
        mx, my = base[0] + m * delta[0], base[1] + m * delta[1]
    ha = map_coordinates(a, [ys - 0.5 * my - 0.5, xs - 0.5 * mx - 0.5], order=3, mode="nearest")
    hb = map_coordinates(b, [ys + 0.5 * my - 0.5, xs + 0.5 * mx - 0.5], order=3, mode="nearest")
    return ha, hb


# ---------------------------------------------------------------------------------------------
# CameraPath, ported from crates/rpv/src/motion_path.rs

REACH_NS, KEEP, SHAKE_STEP = 210e6, 24, 0.25


class CameraPath:
    def __init__(self):
        self.points, self.shot = [], 0

    def push(self, pts, step):
        last = self.points[-1] if self.points else None
        if step is not None and last is not None and pts > last[0]:
            self.points.append((pts, (last[1][0] + step[0], last[1][1] + step[1]), last[2]))
        else:
            if last is not None and pts <= last[0]:
                self.points.clear()
            self.shot += 1
            self.points.append((pts, (0.0, 0.0), self.shot))
        while len(self.points) > KEEP:
            self.points.pop(0)

    def shift(self, a_pts, b_pts, t, keep_shake=True):
        idx = {p[0]: i for i, p in enumerate(self.points)}
        ia, ib = idx.get(a_pts), idx.get(b_pts)
        if ia is None or ib is None:
            return [0.0, 0.0]
        shot = self.points[ia][2]
        if ib != ia + 1 or self.points[ib][2] != shot:
            return [0.0, 0.0]
        pa, pb = self.points[ia][1], self.points[ib][1]
        before = 0.0
        if ia > 0 and self.points[ia - 1][2] == shot:
            p = self.points[ia - 1][1]
            before = np.hypot(pa[0] - p[0], pa[1] - p[1])
        alpha = min(max((t - a_pts) / (b_pts - a_pts), 0.0), 1.0)
        alpha = round(alpha * 4096.0) / 4096.0
        file = [pa[k] + alpha * (pb[k] - pa[k]) for k in range(2)]
        reach = max(REACH_NS, 1.5 * (b_pts - a_pts))

        def shakes(k):
            mid = (a_pts + b_pts) // 2
            near = [p[1][k] for p in self.points if p[2] == shot and abs(p[0] - mid) < reach]
            turns, last = 0, 0.0
            for i in range(1, len(near)):
                d = near[i] - near[i - 1]
                if abs(d) >= SHAKE_STEP:
                    turns += int(last * d < 0.0)
                    last = d
            return keep_shake and turns >= 2

        shake = [shakes(0), shakes(1)]
        sw = st = stt = 0.0
        sp, stp = [0.0, 0.0], [0.0, 0.0]
        for p, pos, s in self.points:
            if s != shot or abs(p - t) >= reach:
                continue
            d = (p - t) / reach
            w = (1.0 - abs(d) ** 3) ** 3
            sw += w
            st += w * d
            stt += w * d * d
            for k in range(2):
                sp[k] += w * pos[k]
                stp[k] += w * d * pos[k]
        det = sw * stt - st * st
        out = [0.0, 0.0]
        limit = min(np.hypot(pb[0] - pa[0], pb[1] - pa[1]), before)
        for k in range(2):
            if shake[k]:
                continue
            at = sp[k] / sw if abs(det) < 1e-12 else (stt * sp[k] - st * stp[k]) / det
            out[k] = at - file[k]
        ln = np.hypot(out[0], out[1])
        if ln > limit:
            kk = limit / ln if ln > 0 else 0.0
            out = [out[0] * kk, out[1] * kk]
        for k in range(2):
            if shake[k]:
                step = pb[k] - pa[k]
                out[k] = ((1.0 - alpha) if alpha > 0.5 else -alpha) * step
        return out


# ---------------------------------------------------------------------------------------------

CSV_COLUMNS = ("set,n,tag,cut,gx,gy,d0x,d0y,d1x,d1y,on,tex_blocks,conf0_blocks,conf1_blocks,"
               "mask_ge128_blocks,mask_sum,r0x,r0y,r1x,r1y,cold,colds_in_shot")


def run_layers(items):
    lay = Layers()
    rows = []
    for it in items:
        if it["cut"]:
            lay.reset()
        d = lay.push(it["g"], it["blocks"], COLS)
        mk = lay.mask()
        inf = lay.info
        arr = np.frombuffer(mk, np.uint8)
        g = [float(it["g"][0]), float(it["g"][1])]
        if lay.on:  # both variants of layer 0's motion, for the gate
            d_ii = [[g[0] + inf["r0"][0], g[1] + inf["r0"][1]], d[1]]
            d_i = [g, d[1]]
        else:
            d_i = d_ii = d
        rows.append(dict(d=d, d_i=d_i, d_ii=d_ii, on=lay.on, mask=mk, tex=inf["tex"], conf0=inf["conf0"],
                         conf1=inf["conf1"], ge=int((arr >= 128).sum()), msum=int(arr.sum(dtype=np.int64)),
                         r0=inf["r0"], r1=inf["r1"], cold=inf["cold"], colds=inf["colds"],
                         m=np.array(inf["m"]).reshape(ROWS, COLS), dd=inf["dd"]))
    return rows


def write_outputs(items, res, blocks_bin=True):
    OUT.mkdir(parents=True, exist_ok=True)
    if blocks_bin:
        with open(OUT / "blocks.bin", "wb") as f:
            f.write(b"RPVL" + struct.pack("<5I", 1, COLS, ROWS, BLOCK, len(items)))
            for it in items:
                f.write(struct.pack("<BBHIII2f", it["set"], it["cut"], 0, it["n"], it["fa"], it["fb"], *it["g"]))
                f.write(np.asarray(it["blocks"], "<f4").tobytes())
    with open(OUT / "delta.csv", "w") as f:
        f.write(CSV_COLUMNS + "\n")
        for it, r in zip(items, res):
            (d0x, d0y), (d1x, d1y) = r["d"]
            f.write(f"{'pan' if it['set'] == 0 else 'clouds'},{it['n']},{it['tag']},{it['cut']},"
                    f"{it['g'][0]:.6f},{it['g'][1]:.6f},{d0x:.6f},{d0y:.6f},{d1x:.6f},{d1y:.6f},"
                    f"{int(r['on'])},{r['tex']},{r['conf0']},{r['conf1']},{r['ge']},{r['msum']},"
                    f"{r['r0'][0]:.6f},{r['r0'][1]:.6f},{r['r1'][0]:.6f},{r['r1'][1]:.6f},{int(r['cold'])},{r['colds']}\n")


def contact_sheet(items, res, picks):
    from PIL import Image
    tiles = []
    for k in picks:
        it, r = items[k], res[k]
        a = pgm(it["dir"] / f"{it['tag']}.a.pgm")
        m = r["m"]  # live score mask, shown even before the split switches on
        mm = np.kron(m, np.ones((BLOCK, BLOCK)))[:H, :W]
        tex = np.kron((it["blocks"][:, 0] + it["blocks"][:, 2] >= L_MIN_TEX).reshape(ROWS, COLS),
                      np.ones((BLOCK, BLOCK)))[:H, :W]
        base = np.repeat(np.clip(a * 1.3, 0, 255)[..., None], 3, 2)
        col = np.stack([255 * mm, 40 + 0 * mm, 255 * (1 - mm)], -1)
        alpha = (0.25 + 0.3 * tex)[..., None]
        img = (base * (1 - alpha) + col * alpha).astype(np.uint8)
        im = Image.fromarray(img).resize((640, 360))
        from PIL import ImageDraw
        dr = ImageDraw.Draw(im)
        dr.text((8, 8), f"pan {it['n']}  {'on' if r['on'] else 'off'}  d1-d0 "
                f"{r['d'][1][1] - r['d'][0][1]:+.2f}", fill=(255, 255, 0))
        tiles.append(im)
    sheet = Image.new("RGB", (640 * 3, 360 * 2))
    for i, t in enumerate(tiles):
        sheet.paste(t, ((i % 3) * 640, (i // 3) * 360))
    sheet.save(OUT / "mask-sheet.png")


def load(heavy_log=True):
    pan = pairs(PAN, "sweep.log", 0, ())
    cl = pairs(CLOUDS, "gpu-tests9.log", 1, CLOUD_CUTS)
    items = pan + cl
    for it in items:
        a = pgm(it["dir"] / f"{it['tag']}.a.pgm")
        b = pgm(it["dir"] / f"{it['tag']}.b.pgm")
        it["blocks"], _ = block_sums(a, b, it["g"])
        it["bmax"] = block_max(a)
    return items


def load_bin():
    """Fast path: the pairs and block sums from blocks.bin (no recomputation)."""
    raw = open(OUT / "blocks.bin", "rb").read()
    assert raw[:4] == b"RPVL"
    ver, cols, rows, block, npairs = struct.unpack_from("<5I", raw, 4)
    assert (ver, cols, rows, block) == (1, COLS, ROWS, BLOCK)
    tags = {(it["set"], it["n"]): it["tag"] for it in pairs(PAN, "sweep.log", 0, ())
            + pairs(CLOUDS, "gpu-tests9.log", 1, CLOUD_CUTS)}
    off, items = 24, []
    for _ in range(npairs):
        st, cut, _z, n, fa, fb, gx, gy = struct.unpack_from("<BBHIII2f", raw, off)
        off += struct.calcsize("<BBHIII2f")
        blk = np.frombuffer(raw, "<f4", rows * cols * 5, off).reshape(rows * cols, 5)
        off += rows * cols * 5 * 4
        d = PAN if st == 0 else CLOUDS
        it = dict(set=st, n=n, fa=fa, fb=fb, tag=tags[(st, n)], g=(gx, gy), cut=cut, dir=d, blocks=blk)
        it["bmax"] = block_max(pgm(d / f"{it['tag']}.a.pgm"))
        items.append(it)
    return items


def block_max(a):
    pad = np.zeros((ROWS * BLOCK, COLS * BLOCK), np.float32)
    pad[:H, :W] = a
    return pad.reshape(ROWS, BLOCK, COLS, BLOCK).max(axis=(1, 3))


CLASS_COLS = (20, 60)  # character columns (blocks) for the information classes


def classes(it):
    """Information classes per pair from block luma: bright interior (block max >= 200) and the
    character's dark outline (textured, max < 150, no 8-neighbour with max >= 170), both in block
    columns 20..59; city strips = textured blocks in the bgL / bgR columns."""
    bm = it["bmax"]
    tex = ((it["blocks"][:, 0] + it["blocks"][:, 2]) >= L_MIN_TEX).reshape(ROWS, COLS)
    colsel = np.zeros((ROWS, COLS), bool)
    colsel[:, CLASS_COLS[0]:CLASS_COLS[1]] = True
    p = np.pad(bm, 1)
    nb = np.max([p[1 + dy:1 + dy + ROWS, 1 + dx:1 + dx + COLS] for dy in (-1, 0, 1) for dx in (-1, 0, 1)
                 if (dy, dx) != (0, 0)], axis=0)
    bright = (bm >= 200) & colsel
    outline = tex & colsel & (bm < 150) & (nb < 170)
    city = np.zeros((ROWS, COLS), bool)
    city[:, :300 // BLOCK] = True
    city[:, 980 // BLOCK:] = True
    return dict(bright=bright, outline=outline, city=city & tex)


def region_m(mask, region, a):
    """Texture-weighted mean of the per-pixel m over a region (what phase correlation sees)."""
    y0, y1, x0, x1 = region
    ys, xs = np.mgrid[y0:y1, x0:x1].astype(np.float64) + 0.5
    m = mask_field(mask, xs, ys)
    hp = highpass(a[y0:y1, x0:x1])
    w = hp * hp * _win(hp.shape)
    return float((m * w).sum() / w.sum())


CLS_REGION = (0, 720, CLASS_COLS[0] * BLOCK, CLASS_COLS[1] * BLOCK)


def measure(items, res, verbose, base=None):
    """Per pan pair: region steps, mid-pair jumps with the split off and on. `base` (a previous
    rec of the same pairs) supplies the split-off numbers so a second variant only redoes `on`."""
    pan = [k for k, it in enumerate(items) if it["set"] == 0]
    N = len(pan)
    rec = []
    for j, k in enumerate(pan):
        it, r = items[k], res[k]
        a = pgm(it["dir"] / f"{it['tag']}.a.pgm")
        b = pgm(it["dir"] / f"{it['tag']}.b.pgm")
        g = it["g"]
        row = dict(step={}, jump_off={}, jump_on={}, m={}, valid={}, cls_off={}, cls_on={})
        if base is not None:
            for key in ("step", "valid", "jump_off", "cls_off"):
                row[key] = base[j][key]
        (d0, d1) = r["d"]
        delta = (d1[0] - d0[0], d1[1] - d0[1])
        for name, (y0, y1, x0, x1) in REGIONS.items():
            if base is None:
                row["step"][name] = pc(a[y0:y1, x0:x1], b[y0:y1, x0:x1])
                # The strips lock onto still content (step ~ 0) early in the shot: no measure there.
                row["valid"][name] = (abs(row["step"][name][0] - g[0]) < 1.0
                                      and abs(row["step"][name][1] - g[1]) < 1.0)
                ha, hb = halfway(a, b, (y0, y1, x0, x1), g, None, None)
                row["jump_off"][name] = pc(ha, hb)
            if r["on"]:
                ha, hb = halfway(a, b, (y0, y1, x0, x1), d0, delta, r["mask"])
                row["jump_on"][name] = pc(ha, hb)
                row["m"][name] = region_m(r["mask"], (y0, y1, x0, x1), a)
        # Information classes (not gating): jump measured over the class pixels only.
        y0, y1, x0, x1 = CLS_REGION
        cl = classes(it)
        wts = {c: np.kron(cl[c].astype(np.float64), np.ones((BLOCK, BLOCK)))[y0:y1, x0:x1]
               for c in ("bright", "outline")}
        if base is None:
            ha, hb = halfway(a, b, CLS_REGION, g, None, None)
            for c, wt in wts.items():
                row["cls_off"][c] = pc(ha, hb, weight=wt) if wt.sum() >= 4 * BLOCK * BLOCK else None
        if r["on"]:
            ha, hb = halfway(a, b, CLS_REGION, d0, delta, r["mask"])
            for c, wt in wts.items():
                row["cls_on"][c] = pc(ha, hb, weight=wt) if wt.sum() >= 4 * BLOCK * BLOCK else None
        rec.append(row)
    return pan, rec


def shown_relative(items, res, pan, rec, use_layers, nearer, start=12):
    """Character minus background shown position (y, source px) at every refresh."""
    N = len(pan)
    fa = [items[k]["fa"] for k in pan]
    fb = [items[k]["fb"] for k in pan]
    true = {name: np.concatenate([[0.0], np.cumsum([rec[i]["step"][name][1] if rec[i]["valid"][name]
                                                     else items[pan[i]]["g"][1] for i in range(N)])])
            for name in REGIONS}
    paths = [CameraPath(), CameraPath()]
    for p in paths:
        p.push(fa[0] * STEP, None)
    motion = []  # per pair: (layer motions, m per region)
    for i, k in enumerate(pan):
        r = res[k]
        if use_layers and r["on"]:
            motion.append((r["d"], rec[i]["m"]))
        else:
            g = items[k]["g"]
            motion.append(([g, g], {n: 0.0 for n in REGIONS}))
    pushed = 0
    out_t, out = [], {n: [] for n in REGIONS}
    t = fa[0] * STEP
    while t < fb[-1] * STEP:
        i = min(int((t - fa[0] * STEP) // STEP), N - 1)
        while pushed < min(i + 5, N):
            for L in range(2):
                paths[L].push(fb[pushed] * STEP, motion[pushed][0][L])
            pushed += 1
        a_pts, b_pts = fa[i] * STEP, fb[i] * STEP
        alpha = (t - a_pts) / (b_pts - a_pts)
        sh = [paths[L].shift(a_pts, b_pts, t, True) for L in range(2)]
        (d0, d1), mreg = motion[i]
        for name in REGIONS:
            mm = mreg[name]
            mv = d0[1] + mm * (d1[1] - d0[1])
            s = sh[0][1] + mm * (sh[1][1] - sh[0][1])
            if nearer and alpha > 0.5:
                pos = true[name][i + 1] - (1 - alpha) * mv
            else:
                pos = true[name][i] + alpha * mv
            out[name].append(pos + s)
        out_t.append((t - fa[0] * STEP) / STEP)
        t += REFRESH
    T = np.array(out_t)
    bg = (np.array(out["bgL"]) + np.array(out["bgR"])) / 2
    rel = np.array(out["char"]) - bg
    sel = T >= start
    x, y = T[sel], rel[sel]
    y = y - np.polyval(np.polyfit(x, y, 3), x)
    return float(np.ptp(y)), float(y.std())


def label_check(items, res, pan, rec):
    """Layer each phase-correlation region follows (texture-weighted per-pixel m > 0.5), per on-pair."""
    return [tuple(int(rec[i]["m"][n] > 0.5) for n in ("char", "bgL", "bgR"))
            for i, k in enumerate(pan) if res[k]["on"]]


def shot_colds(items, res):
    """Cold-start pairs per shot (a shot starts at a cut), and those after the split first went on."""
    out, cur = [], None
    for it, r in zip(items, res):
        if it["cut"] or cur is None or it["set"] != cur["set"]:
            cur = dict(set=it["set"], first=it["n"], last=it["n"], colds=0, after_on=0, seen_on=False)
            out.append(cur)
        cur["last"] = it["n"]
        cur["colds"] += int(r["cold"])
        cur["after_on"] += int(r["cold"] and cur["seen_on"])
        cur["seen_on"] |= r["on"]
    return out


def layer_summary(items, res):
    pan = [k for k, it in enumerate(items) if it["set"] == 0]
    cl = [k for k, it in enumerate(items) if it["set"] == 1]
    on_pan = [res[k]["on"] for k in pan]
    print("pan d1-d0 (y) by phase, on-pairs:",
          [round(float(np.mean([res[k]["d_ii"][1][1] - res[k]["d_ii"][0][1] for k in pan[ph::4] if res[k]["on"]] or [0])), 3)
           for ph in range(4)])
    print("pan r0 / r1 (minus global, y) by phase, pairs 12+:",
          [round(float(np.mean([res[k]["r0"][1] for k in pan[12:] if pan.index(k) % 4 == ph])), 3) for ph in range(4)],
          [round(float(np.mean([res[k]["r1"][1] for k in pan[12:] if pan.index(k) % 4 == ph])), 3) for ph in range(4)])
    share = {c: [] for c in ("bright", "outline", "city")}
    n1 = []
    for k in pan[12:]:
        cls = classes(items[k])
        m = res[k]["m"]
        n1.append(int((m >= 0.5).sum()))
        for c in share:
            if cls[c].any():
                share[c].append(float((m[cls[c]] >= 0.5).mean()))
    print("pan 12+: share in layer 1 (m >= 0.5) of", {c: round(float(np.mean(v)), 3) for c, v in share.items()},
          f"; layer-1 blocks median {int(np.median(n1))}")
    print(f"pan on after 12: {np.mean(on_pan[12:]):.3f}; shake on {sum(res[cl[i]]['on'] for i in SHAKE)}/71; "
          f"clouds on {sum(res[cl[i]]['on'] for i in range(74, 100))}/26; "
          f"pairs 0-2 on {sum(res[cl[i]]['on'] for i in range(0, 3))}/3")
    for sh in shot_colds(items, res):
        print(f"shot {'pan' if sh['set'] == 0 else 'clouds'} {sh['first']}-{sh['last']}: cold-start pairs "
              f"{sh['colds']}, after first on {sh['after_on']}")


def gate_table(items, res, pan, rec):
    cl = [k for k, it in enumerate(items) if it["set"] == 1]
    on_pan = [res[k]["on"] for k in pan]
    on_after = float(np.mean(on_pan[12:]))
    shake_on = sum(res[cl[i]]["on"] for i in SHAKE)
    clouds_on = sum(res[cl[i]]["on"] for i in range(74, 100))
    first_on = sum(res[cl[i]]["on"] for i in range(0, 3))
    on_idx = [i for i, k in enumerate(pan) if res[k]["on"]]
    table = []
    for name in REGIONS:
        use = [i for i in on_idx if rec[i]["valid"][name]]
        on_v = np.array([np.hypot(*rec[i]["jump_on"][name]) for i in use])
        off_v = np.array([np.hypot(*rec[i]["jump_off"][name]) for i in use])
        p90, mx = float(np.percentile(on_v, 90)), float(on_v.max())
        table.append((f"jump {name} p90 (max), {len(use)} pairs", f"{p90:.3f} ({mx:.3f})", "<= 0.1",
                      f"{np.percentile(off_v, 90):.3f} ({off_v.max():.3f})", p90 <= 0.1))
    p2p_on_n, rms_on_n = shown_relative(items, res, pan, rec, True, True)
    p2p_on_f, rms_on_f = shown_relative(items, res, pan, rec, True, False)
    p2p_off_n, _ = shown_relative(items, res, pan, rec, False, True)
    p2p_off_f, _ = shown_relative(items, res, pan, rec, False, False)
    last_bad = max([i for i in range(len(pan)) if not all(rec[i]["valid"].values())] or [0])
    p2p_on_l, _ = shown_relative(items, res, pan, rec, True, True, last_bad + 1)
    p2p_off_l, _ = shown_relative(items, res, pan, rec, False, True, last_bad + 1)
    table.append(("relative shown p2p, nearer picture", f"{p2p_on_n:.3f}", "<= 0.2", f"{p2p_off_n:.3f}", p2p_on_n <= 0.2))
    table.append(("relative shown p2p, brief's formula", f"{p2p_on_f:.3f}", "<= 0.2", f"{p2p_off_f:.3f}", p2p_on_f <= 0.2))
    table.append((f"rel. p2p nearer, after pair {last_bad + 1}, info", f"{p2p_on_l:.3f}", "-", f"{p2p_off_l:.3f}", True))
    table.append(("on, pan pairs after 12", f"{on_after * 100:.1f}%", ">= 90%", "0%", on_after >= 0.9))
    labels = label_check(items, res, pan, rec)
    swaps = len(set(labels))
    lab_ok = bool(labels) and swaps == 1 and labels[0][0] != labels[0][1] and labels[0][1] == labels[0][2]
    table.append(("label (char, bgL, bgR) on-pairs", f"{sorted(set(labels))}", "one, char != bg", "-", lab_ok))
    table.append(("shake shot on (pairs 3-73)", f"{shake_on}/71", "0", "0", shake_on == 0))
    table.append(("clouds shot on (74-99), info", f"{clouds_on}/26", "-", "0", True))
    table.append(("pairs 0-2 on, info", f"{first_on}/3", "-", "0", True))
    for c in ("bright", "outline"):
        use = [i for i in on_idx if rec[i]["cls_on"].get(c) is not None and rec[i]["cls_off"].get(c) is not None]
        if use:
            on_v = np.array([np.hypot(*rec[i]["cls_on"][c]) for i in use])
            off_v = np.array([np.hypot(*rec[i]["cls_off"][c]) for i in use])
            table.append((f"jump class {c} p90 (max), {len(use)} pairs, info",
                          f"{np.percentile(on_v, 90):.3f} ({on_v.max():.3f})", "-",
                          f"{np.percentile(off_v, 90):.3f} ({off_v.max():.3f})", True))
    print(f"{'criterion':46s} {'split on':22s} {'threshold':16s} {'split off':18s} pass")
    for row in table:
        print(f"{row[0]:46s} {row[1]:22s} {row[2]:16s} {row[3]:18s} {'yes' if row[4] else 'NO'}")
    for name in REGIONS:
        print(f"jump {name} y by phase on/off:",
              [round(float(np.mean([rec[i]['jump_on'][name][1] for i in on_idx if i % 4 == ph and rec[i]['valid'][name]] or [0])), 3) for ph in range(4)],
              [round(float(np.mean([rec[i]['jump_off'][name][1] for i in on_idx if i % 4 == ph and rec[i]['valid'][name]] or [0])), 3) for ph in range(4)])
    return all(r[4] for r in table)


# ---------------------------------------------------------------------------------------------
# Comparison clip (--clip): today's camera mode next to the two-layer split, one frame per refresh

FFMPEG = "/home/linuxbrew/.linuxbrew/bin/ffmpeg"
MKVMERGE = "/usr/bin/mkvmerge"
CLIP_PAIRS = (12, 108)  # pan pairs rendered (inclusive)
CLIP_X = (320, 960)  # source columns shown of each variant (640 px)
CLIP_RATE = "1000000000/6066232"  # one frame per refresh tick
CLIP_TS_SCALE = REFRESH // 8  # 758279 ns: Matroska ticks, 8 per frame, so every timestamp is exact
CLIP_PAD = 12  # edge padding before the spline prefilter (what map_coordinates does for "nearest")
CLIP_BLACK, CLIP_GREY = 16, 128  # limited-range luma: divider, labels
HANDS_X = (432, 832)  # check: source columns holding the hands/collar X (weighted by the on-screen m)
CLIP_SIGMA = 1.0  # check: gaussian blur before the Lucas-Kanade step measure


def clip_ticks(items, res, pan, use_layers):
    """Every refresh tick as `shown_relative` walks it: time (source frames since pan pair 0), pair j,
    alpha, the layer motions (d0, d1), each layer's path shift (s0, s1) and the mask (None: m = 0).
    use_layers: the `Layers` output, layer 0 = the global (variant i); otherwise both layers = global."""
    N = len(pan)
    fa = [items[k]["fa"] for k in pan]
    fb = [items[k]["fb"] for k in pan]
    paths = [CameraPath(), CameraPath()]
    for p in paths:
        p.push(fa[0] * STEP, None)
    motion = []
    for k in pan:
        r, g = res[k], [float(items[k]["g"][0]), float(items[k]["g"][1])]
        if use_layers and r["on"]:
            motion.append(([[float(v) for v in r["d_i"][L]] for L in range(2)], r["mask"]))
        else:
            motion.append(([g, g], None))
    pushed, out = 0, []
    t = fa[0] * STEP
    while t < fb[-1] * STEP:
        i = min(int((t - fa[0] * STEP) // STEP), N - 1)
        while pushed < min(i + 5, N):
            for L in range(2):
                paths[L].push(fb[pushed] * STEP, motion[pushed][0][L])
            pushed += 1
        a_pts, b_pts = fa[i] * STEP, fb[i] * STEP
        alpha = (t - a_pts) / (b_pts - a_pts)
        sh = [paths[L].shift(a_pts, b_pts, t, True) for L in range(2)]
        out.append(dict(T=(t - fa[0] * STEP) / STEP, j=i, alpha=alpha, d=motion[i][0], s=sh, mask=motion[i][1]))
        t += REFRESH
    return out


def clip_coeffs(img):
    """Cubic spline coefficients of a frame, padded like map_coordinates pads for mode "nearest"."""
    from scipy.ndimage import spline_filter
    return spline_filter(np.pad(img.astype(np.float64), CLIP_PAD, mode="edge"), order=3, mode="nearest")


def clip_m(tk, xs, ys):
    """Per-pixel m on screen: the mask (frame a coordinates) read where layer 0 carries p from."""
    if tk["mask"] is None:
        return np.zeros_like(xs)
    alpha, d0, s0 = tk["alpha"], tk["d"][0], tk["s"][0]
    return mask_field(tk["mask"], xs - alpha * d0[0] - s0[0], ys - alpha * d0[1] - s0[1])


def clip_render(ca, cb, tk, xs, ys):
    """The picture at one tick over pixel centres (xs, ys): motion mv = d0 + m (d1 - d0), path shift
    s = s0 + m (s1 - s0); alpha <= 0.5 shows a carried forward by alpha mv + s, otherwise b carried back
    by (1 - alpha) mv and forward by s (hard switch, as the player). Same convention as `halfway`:
    b(p) = a(p - mv), content at q in a sits at q + alpha mv + s on screen."""
    from scipy.ndimage import map_coordinates
    alpha, (d0, d1), (s0, s1) = tk["alpha"], tk["d"], tk["s"]
    m = clip_m(tk, xs, ys)
    mvx, mvy = d0[0] + m * (d1[0] - d0[0]), d0[1] + m * (d1[1] - d0[1])
    sx, sy = s0[0] + m * (s1[0] - s0[0]), s0[1] + m * (s1[1] - s0[1])
    if alpha <= 0.5:
        src, qx, qy = ca, xs - alpha * mvx - sx, ys - alpha * mvy - sy
    else:
        src, qx, qy = cb, xs + (1 - alpha) * mvx - sx, ys + (1 - alpha) * mvy - sy
    v = map_coordinates(src, [qy - 0.5 + CLIP_PAD, qx - 0.5 + CLIP_PAD], order=3, mode="nearest",
                        prefilter=False)
    return np.clip(np.rint(v), 0, 255).astype(np.uint8)


def clip_labels():
    """Y plane overlay: "A" top left, "B" top right, 2 px divider; returns (mask, values)."""
    from PIL import Image, ImageDraw, ImageFont
    im = Image.new("L", (W, H), 0)
    dr = ImageDraw.Draw(im)
    font = ImageFont.load_default(size=14)
    dr.text((8, 6), "A", fill=255, font=font)
    bw = dr.textbbox((0, 0), "B", font=font)[2]
    dr.text((W - 8 - bw, 6), "B", fill=255, font=font)
    lab = np.asarray(im) >= 128
    div = np.zeros((H, W), bool)
    div[:, W // 2 - 1:W // 2 + 1] = True
    return lab, div


def lk_shift(a, b, w, iters=2):
    """Translation d with b(p) ~ a(p - d) over the weight w (Lucas-Kanade, frames already blurred),
    b warped back by the running estimate. Used instead of `pc` for the clip check: between two
    output frames the whitened cross-power locks onto the resampling's sub-pixel phase error
    (+-0.13 px alternating from one refresh to the next), larger than the jumps being measured."""
    from scipy.ndimage import map_coordinates
    d = np.zeros(2)
    ys, xs = np.mgrid[0:a.shape[0], 0:a.shape[1]].astype(np.float64)
    for n in range(iters):
        bw = b if n == 0 else map_coordinates(b, [ys + d[1], xs + d[0]], order=3, mode="nearest")
        iy, ix = np.gradient((a + bw) / 2)
        it = bw - a
        r = solve2((w * ix * ix).sum(), (w * ix * iy).sum(), (w * iy * iy).sum(),
                   (w * ix * it).sum(), (w * iy * it).sum())
        d = d - np.array(r)
    return d


def clip_check_steps(Y, m):
    """y step between two consecutive output frames of the hands/collar X (weight m, the on-screen
    mask) and of the rest (1 - m), per half (A, B); labels, divider and edges excluded."""
    from scipy.ndimage import gaussian_filter
    bl = [gaussian_filter(y.astype(np.float64), CLIP_SIGMA) for y in Y]
    edge = np.zeros((H, W // 2))
    edge[28:H - 8, 8:W // 2 - 8] = 1
    h0, h1 = HANDS_X[0] - CLIP_X[0], HANDS_X[1] - CLIP_X[0]
    out = []
    for half in range(2):
        a, b = (x[:, half * (W // 2):(half + 1) * (W // 2)] for x in bl)
        hands = lk_shift(a[:, h0:h1], b[:, h0:h1], (m * edge)[:, h0:h1])[1]
        rest = lk_shift(a, b, (1 - m) * edge)[1]
        out += [hands, rest]
    return out


def clip(items, res, out_path, reuse=False):
    import subprocess
    from PIL import Image
    t0, c0 = time.time(), time.process_time()
    pan = [k for k, it in enumerate(items) if it["set"] == 0]
    ticks = {v: clip_ticks(items, res, pan, v == "A") for v in ("A", "B")}  # A = split, B = today
    sel = [n for n, tk in enumerate(ticks["A"]) if CLIP_PAIRS[0] <= tk["j"] <= CLIP_PAIRS[1]]
    off_pairs = [j for j in range(CLIP_PAIRS[0], CLIP_PAIRS[1] + 1) if not res[pan[j]]["on"]]
    nf = len(sel)
    ys, xs = np.mgrid[0:H, CLIP_X[0]:CLIP_X[1]].astype(np.float64) + 0.5

    # Convention check: alpha = 0, s = 0 gives frame a; alpha = 1, s = 0 gives frame b.
    it = items[pan[CLIP_PAIRS[0]]]
    a = pgm(it["dir"] / f"{it['tag']}.a.pgm")
    b = pgm(it["dir"] / f"{it['tag']}.b.pgm")
    ca, cb = clip_coeffs(a), clip_coeffs(b)
    tk0 = dict(ticks["A"][sel[0]], alpha=0.0, s=[[0.0, 0.0], [0.0, 0.0]])
    tk1 = dict(tk0, alpha=1.0)
    e0 = np.abs(clip_render(ca, cb, tk0, xs, ys).astype(int) - a[:, CLIP_X[0]:CLIP_X[1]]).max()
    e1 = np.abs(clip_render(ca, cb, tk1, xs, ys).astype(int) - b[:, CLIP_X[0]:CLIP_X[1]]).max()
    print(f"convention check: alpha 0 vs frame a max |diff| {e0}, alpha 1 vs frame b {e1}")
    assert e0 == 0 and e1 == 0

    # Frames kept: 5 for the lossless check, the a-to-b switch of a phase-3 pair, one mid-shot frame.
    refs = set(np.linspace(0, nf - 1, 5).astype(int).tolist())
    jsw = next(j for j in range(60, CLIP_PAIRS[1]) if j % 4 == 3)
    before = max(n for n, s in enumerate(sel) if ticks["A"][s]["j"] == jsw and ticks["A"][s]["alpha"] <= 0.5)
    shots = {"switch-before": before, "switch-after": before + 1, "mid": nf // 2}
    lab, div = clip_labels()
    uv = np.full(2 * (H // 2) * (W // 2), 128, np.uint8).tobytes()
    cmd = [FFMPEG, "-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p",
           "-s", f"{W}x{H}", "-framerate", CLIP_RATE, "-color_range", "tv", "-i", "-", "-an",
           "-c:v", "libx264", "-qp", "0", "-preset", "veryfast", "-pix_fmt", "yuv420p",
           "-color_range", "tv", str(out_path.with_suffix(".ffmpeg.mkv"))]
    enc = None if reuse else subprocess.Popen(cmd, stdin=subprocess.PIPE)
    kept, cur = {}, None
    for n, s in enumerate(sel):
        if reuse and not (n in refs or n in shots.values()):
            continue
        j = ticks["A"][s]["j"]
        if cur != j:
            it = items[pan[j]]
            ca = clip_coeffs(pgm(it["dir"] / f"{it['tag']}.a.pgm"))
            cb = clip_coeffs(pgm(it["dir"] / f"{it['tag']}.b.pgm"))
            cur = j
        Y = np.empty((H, W), np.uint8)
        Y[:, :W // 2] = clip_render(ca, cb, ticks["A"][s], xs, ys)
        Y[:, W // 2:] = clip_render(ca, cb, ticks["B"][s], xs, ys)
        Y[div] = CLIP_BLACK
        Y[lab] = CLIP_GREY
        if n in refs or n in shots.values():
            kept[n] = Y.copy()
        if enc is not None:
            enc.stdin.write(Y.tobytes() + uv)
    if enc is not None:
        enc.stdin.close()
        assert enc.wait() == 0
        # ffmpeg's Matroska muxer rounds timestamps to 1 ms (+-0.5 ms against a 6.07 ms refresh);
        # remux (bitstream untouched) with a timestamp scale that makes every frame exactly 8 ticks.
        tmp = out_path.with_suffix(".ffmpeg.mkv")
        subprocess.run([MKVMERGE, "-q", "-o", str(out_path), "--timestamp-scale", str(CLIP_TS_SCALE),
                        "--default-duration", f"0:{CLIP_RATE}fps", str(tmp)], check=True)
        tmp.unlink()
    t_render = time.time() - t0
    print(f"rendered {len(kept) if reuse else nf} frames (pairs {CLIP_PAIRS[0]}-{CLIP_PAIRS[1]}, split off in {off_pairs or 'none'}) "
          f"in {t_render:.1f} s")

    # Decode the file back: lossless check on the kept frames, then the hands-vs-rest check.
    dec = subprocess.Popen([FFMPEG, "-hide_banner", "-loglevel", "error", "-i", str(out_path),
                            "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"], stdout=subprocess.PIPE)
    fsize = W * H * 3 // 2
    prev, rel, lossless, uv_ok, k = None, [], [], True, 0
    while True:
        buf = dec.stdout.read(fsize)
        if len(buf) < fsize:
            break
        Y = np.frombuffer(buf, np.uint8, W * H).reshape(H, W)
        uv_ok &= bool((np.frombuffer(buf, np.uint8, offset=W * H) == 128).all())
        if k in refs:
            lossless.append((k, int(np.abs(Y.astype(int) - kept[k]).max())))
        if prev is not None:
            rel.append(clip_check_steps((prev, Y), clip_m(ticks["A"][sel[k - 1]], xs, ys)))
        prev = Y.copy()
        k += 1
    dec.wait()
    print(f"decoded {k} frames; lossless (frame, max |Y diff|): {lossless}; U = V = 128: {uv_ok}")

    rel = np.array(rel)  # (nf - 1, 4): hands step, rest step for A, then for B
    T = np.array([ticks["A"][s]["T"] for s in sel])
    sw = np.array([ticks["A"][sel[n]]["j"] == ticks["A"][sel[n + 1]]["j"]
                   and ticks["A"][sel[n]]["alpha"] <= 0.5 < ticks["A"][sel[n + 1]]["alpha"] for n in range(nf - 1)])
    ph = np.array([ticks["A"][sel[n]]["j"] % 4 for n in range(nf - 1)])
    period = 4 * STEP / REFRESH  # ticks per 4-pair cycle
    half = int(period // 2)
    ker = np.ones(2 * half + 1)
    ker[0] = ker[-1] = (period - (2 * half - 1)) / 2  # boxcar of exactly one cycle
    ker /= ker.sum()
    print(f"hands/collar X minus the rest, y, source px, {k - 1} refresh-to-refresh steps "
          f"({sw.sum()} at an a-to-b switch):")
    for v, name in enumerate(("A", "B")):
        hs, rs = rel[:, 2 * v], rel[:, 2 * v + 1]
        st = hs - rs
        pos = np.concatenate([[0.0], np.cumsum(st)])
        det, Tv = pos[half:-half] - np.convolve(pos, ker, mode="valid"), T[half:-half]
        bins = round(period)
        phase = ((Tv % 4) / 4 * bins).astype(int) % bins
        prof = np.array([det[phase == q].mean() for q in range(bins)])
        cyc = Tv // 4
        per_cycle = [np.ptp(det[cyc == c]) for c in np.unique(cyc) if (cyc == c).sum() >= bins - 1]
        a = np.abs(st)
        print(f"  {name}: |rel step| p99 {np.percentile(a, 99):.3f} max {a.max():.3f}; at switches mean "
              f"{a[sw].mean():.3f}, elsewhere p99 {np.percentile(a[~sw], 99):.3f}; detrended relative position "
              f"p2p: cycle-folded {np.ptp(prof):.3f}, per cycle median {np.median(per_cycle):.3f} "
              f"(max {np.max(per_cycle):.3f})")
        # where a switch jump comes from: the hands or the rest (step minus the neighbouring steps' mean)
        nb = lambda x: x[1:-1] - 0.5 * (x[:-2] + x[2:])
        swi, phi = sw[1:-1], ph[1:-1]
        print(f"     switch jump by pair phase 0..3: rel "
              f"{[round(float(nb(st)[swi & (phi == q)].mean()), 3) for q in range(4)]}, hands "
              f"{[round(float(nb(hs)[swi & (phi == q)].mean()), 3) for q in range(4)]}, rest "
              f"{[round(float(nb(rs)[swi & (phi == q)].mean()), 3) for q in range(4)]}")

    # PNGs: switch frames whole and hands at 2x, mid-shot hands at 2x per half.
    pdir = OUT / "clip-frames"
    pdir.mkdir(parents=True, exist_ok=True)

    def hands_box(n):
        m = clip_m(ticks["A"][sel[n]], xs, ys)
        cy = int((m * ys).sum() / m.sum()) if m.sum() > 0 else H // 2
        cx = int((m * (xs - CLIP_X[0])).sum() / m.sum()) if m.sum() > 0 else W // 4
        y0 = min(max(cy - 120, 0), H - 240)
        x0 = min(max(cx - 160, 0), W // 2 - 320)
        return y0, x0

    def zoom(Y, half, y0, x0):
        c = Y[y0:y0 + 240, half * (W // 2) + x0:half * (W // 2) + x0 + 320]
        return np.kron(c, np.ones((2, 2), np.uint8))

    for name in ("switch-before", "switch-after"):
        n = shots[name]
        Image.fromarray(kept[n]).save(pdir / f"{name}.png")
        y0, x0 = hands_box(shots["switch-before"])
        za, zb = zoom(kept[n], 0, y0, x0), zoom(kept[n], 1, y0, x0)
        gap = np.full((za.shape[0], 4), CLIP_BLACK, np.uint8)
        Image.fromarray(np.concatenate([za, gap, zb], 1)).save(pdir / f"{name}-hands-x2.png")
    y0, x0 = hands_box(shots["mid"])
    for half, name in enumerate(("A", "B")):
        Image.fromarray(zoom(kept[shots["mid"]], half, y0, x0)).save(pdir / f"mid-{name}-hands-x2.png")
    tb, ta = ticks["A"][sel[shots["switch-before"]]], ticks["A"][sel[shots["switch-after"]]]
    print(f"PNGs in {pdir}: switch of pair {jsw} (frames {shots['switch-before']} alpha {tb['alpha']:.3f} -> "
          f"{shots['switch-after']} alpha {ta['alpha']:.3f}, d1 - g y {tb['d'][1][1] - tb['d'][0][1]:+.3f}), "
          f"mid frame {shots['mid']} (pair {ticks['A'][sel[shots['mid']]]['j']})")

    with open(out_path.with_suffix(".txt"), "w") as f:
        f.write(f"{out_path.name}\n"
                f"A (left) = split: two layers, layer 1 (mask) with its own motion and path, layer 0 = global\n"
                f"B (right) = today: every pixel by the global, one camera path\n"
                f"pan pairs {CLIP_PAIRS[0]}-{CLIP_PAIRS[1]} of target/motion-f3, source columns "
                f"{CLIP_X[0]}-{CLIP_X[1]} full height, one frame per refresh tick ({REFRESH} ns)\n"
                f"frames {nf}, frame rate {CLIP_RATE} = {1e9 / REFRESH:.6f} fps, {nf * REFRESH / 1e9:.3f} s\n"
                f"Y = luma unchanged (bicubic), U = V = 128, limited range, libx264 qp 0 (lossless), "
                f"Matroska timestamp scale {CLIP_TS_SCALE} ns (8 ticks per frame, exact)\n")
    print(f"clip wall {time.time() - t0:.1f} s, cpu {time.process_time() - c0:.1f} s")
    ok = all(d == 0 for _, d in lossless) and len(lossless) == len(refs) and uv_ok and k == nf
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gate", action="store_true")
    ap.add_argument("--quick", action="store_true", help="Layers only, no image measurement")
    ap.add_argument("--layers-only", action="store_true",
                    help="Layers only from the existing blocks.bin (no block sums, no image measurement)")
    ap.add_argument("--clip", type=Path, metavar="OUT.mkv",
                    help="render the A/B comparison clip (A = split, B = today) from blocks.bin and check it")
    ap.add_argument("--clip-reuse", action="store_true",
                    help="with --clip: keep the existing file, re-render only the checked frames")
    args = ap.parse_args()
    t0 = time.time()
    c0 = time.process_time()
    if args.clip:
        items = load_bin()
        res = run_layers(items)
        print(f"layers: {time.time() - t0:.1f} s")
        return clip(items, res, args.clip.resolve(), args.clip_reuse)
    items = load_bin() if args.layers_only else load()
    print(f"inputs: {len(items)} pairs, {time.time() - t0:.1f} s")
    res = run_layers(items)
    write_outputs(items, res, blocks_bin=not args.layers_only)
    pan = [k for k, it in enumerate(items) if it["set"] == 0]
    picks = [pan[i] for i in np.linspace(12, len(pan) - 1, 6).astype(int)]
    contact_sheet(items, res, picks)
    print(f"layers: {time.time() - t0:.1f} s")
    layer_summary(items, res)
    if args.quick or args.layers_only:
        print(f"wall {time.time() - t0:.1f} s, cpu {time.process_time() - c0:.1f} s")
        return 0
    verdict = {}
    base = None
    for var in ("i", "ii"):
        rv = [dict(r, d=r["d_" + var]) for r in res]
        pan, rec = measure(items, rv, True, base)
        base = base or rec
        print()
        print(f"variant ({var}): layer 0 moves by {'the global' if var == 'i' else 'its own fitted motion'}")
        verdict[var] = gate_table(items, rv, pan, rec)
    print("measure invalid (strip locked on still content), pan pairs:",
          {n: sum(not r["valid"][n] for r in base) for n in REGIONS})
    print(f"wall {time.time() - t0:.1f} s, cpu {time.process_time() - c0:.1f} s")
    print("GATE", "PASS" if any(verdict.values()) else "FAIL",
          {f"variant {v}": ("pass" if ok else "fail") for v, ok in verdict.items()})
    return 0 if (any(verdict.values()) or not args.gate) else 1


if __name__ == "__main__":
    sys.exit(main())
