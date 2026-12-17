"""Reference of the RIFE bundle (lab/nn/FORMAT.md, "RIFE bundle"): runs the exported files through rpvnn.run and the
passes between them (colour conversion, block input passes, final pass) in the engine's order, with explicit int8
codes at every packed tensor. It is the definition of what the engine computes.

    rife_ref.py proof1 <bundle> <out.tsv>            # (env RIFE_PROOF1_RAW=1: file frames, no restoration) six clips of planes/q8b/pi.py against the float network (GPU)
    rife_ref.py proof2 <bundle> <out.txt>            # float bundle against the original PyTorch IFNet (GPU)
    rife_ref.py smoke  <bundle> [<bundle2>]          # two pairs, literal vs gain mask quad (GPU)
    rife_ref.py weights <bundle>                     # int8 code range of each block's first convolution per quad

All passes take tensors on any device; the vectors (rife_vectors.py) run them on the CPU.
"""
import hashlib
import json
import os
import sys
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import rpvnn  # noqa: E402

STAGES = ("head", "b0", "b1", "b2", "b3", "b4")
F32 = torch.float32


class Bundle:
    def __init__(self, d):
        d = Path(d)
        self.dir = d
        self.man = json.loads((d / "rife426.json").read_text())
        for f in [self.man["head"]] + self.man["blocks"]:
            got = hashlib.sha256((d / f["file"]).read_bytes()).hexdigest()
            assert got == f["sha256"], (f["file"], "sha256 differs from the manifest")
        self.head = rpvnn.read(d / self.man["head"]["file"])
        self.blocks = [rpvnn.read(d / b["file"]) for b in self.man["blocks"]]
        self.scales = [b["s"] for b in self.man["blocks"]]


# ---- colour (q8r.py's matrices; float32, in this order)
def ycc2rgb(x):
    """(3, H, W) Y'CbCr coded / 255, unclamped -> RGB clamped to [0, 1]."""
    y, cb, cr = (x[0] * 255 - 16) / 219, (x[1] * 255 - 128) / 224, (x[2] * 255 - 128) / 224
    return torch.stack([y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb]).clamp(0, 1)


def rgb2ycc(x):
    r, g, b = x[0], x[1], x[2]
    y = 0.2126 * r + 0.7152 * g + 0.0722 * b
    return torch.stack([16 + 219 * y, 128 + 224 * (b - y) / 1.8556, 128 + 224 * (r - y) / 1.5748]) / 255


def padded(H, W, m=64):
    return -(-H // m) * m, -(-W // m) * m


def colour(ycc, ph, pw):
    """Colour pass: the network's RGB picture at the padded size; outside the picture the last row and column of the
    W x H picture repeat (the corner from the corner pixel). Zeros there darkened the invented picture's bottom rows."""
    rgb = ycc2rgb(ycc)
    return F.pad(rgb[None], (0, pw - rgb.shape[-1], 0, ph - rgb.shape[-2]), mode="replicate")[0]


# ---- sampling in pixel coordinates (FORMAT.md, "RIFE bundle", Sampling)
def mix(a, b, t):
    return a * (1 - t) + b * t


def bil(T, x, y):
    """Bilinear sample of T (C, H, W) at pixel coordinates (x, y) (float32, same shape), border: the coordinate is
    clamped to [0, W-1] x [0, H-1]; horizontal mix first, then vertical."""
    C, H, W = T.shape
    x = x.clamp(0, W - 1)
    y = y.clamp(0, H - 1)
    xf, yf = torch.floor(x), torch.floor(y)
    fx, fy = x - xf, y - yf
    x0, y0 = xf.long(), yf.long()
    x1, y1 = (x0 + 1).clamp(max=W - 1), (y0 + 1).clamp(max=H - 1)
    flat = T.reshape(C, -1)

    def g(yy, xx):
        return flat[:, (yy * W + xx).reshape(-1)].reshape(C, *x.shape)
    return mix(mix(g(y0, x0), g(y0, x1), fx), mix(g(y1, x0), g(y1, x1), fx), fy)


# ---- k2 layouts
def decode_head(k2):
    """Head output (16, ph/2 + 1, pw/2 + 1), channel 4 P + c, P = 2a + b -> features (4, ph, pw):
    pixel (y, x) is k2 texel ((y >> 1) + (y & 1), (x >> 1) + (x & 1)), phase P = 2 (y & 1) + (x & 1)."""
    _, h2, w2 = k2.shape
    ph, pw = 2 * (h2 - 1), 2 * (w2 - 1)
    Y = torch.arange(ph, device=k2.device).view(-1, 1).expand(ph, pw)
    X = torch.arange(pw, device=k2.device).view(1, -1).expand(ph, pw)
    r, c, P = (Y >> 1) + (Y & 1), (X >> 1) + (X & 1), 2 * (Y & 1) + (X & 1)
    return torch.stack([k2[4 * P + ch, r, c] for ch in range(4)])


def block_channel(P, sub, ch):
    return 52 * P + (4 * sub + ch if ch < 4 else 16 + sub if ch == 4 else 20 + 8 * sub + ch - 5)


def decode_block(k2):
    """Block output (208, h/4 + 1, w/4 + 1) -> tmp (13, h, w) on the block grid (0-3 flow, 4 mask, 5-12 feat):
    block-grid pixel (y, x): i = y & 1, a = (y >> 1) & 1, texel row (y >> 2) + a (columns alike with j, b);
    P = 2a + b, sub = 2i + j; channel block_channel(P, sub, ch)."""
    _, h4, w4 = k2.shape
    h, w = 4 * (h4 - 1), 4 * (w4 - 1)
    Y = torch.arange(h, device=k2.device).view(-1, 1).expand(h, w)
    X = torch.arange(w, device=k2.device).view(1, -1).expand(h, w)
    a, b = (Y >> 1) & 1, (X >> 1) & 1
    r, c = (Y >> 2) + a, (X >> 2) + b
    P, sub = 2 * a + b, 2 * (Y & 1) + (X & 1)
    out = []
    for ch in range(13):
        idx = 52 * P + (4 * sub + ch if ch < 4 else 16 + sub if ch == 4 else 20 + 8 * sub + ch - 5)
        out.append(k2[idx, r, c])
    return torch.stack(out)


def up(tmp, s, x, y):
    """F.interpolate(tmp, scale_factor=s, bilinear, align_corners=False) at full-size pixel (x, y)."""
    return bil(tmp, (x + 0.5) / s - 0.5, (y + 0.5) / s - 0.5)


# ---- block input pass
def block_values(i, bun, pics, feats, tmps):
    """Float values of block i's input on its grid, by kind (FORMAT: average of the 4 full-size points, or 1 at s=1)."""
    s = bun.scales[i]
    ph, pw = pics[0].shape[-2:]
    h, w = ph // s, pw // s
    dev = pics[0].device
    gx = torch.arange(w, device=dev, dtype=F32).view(1, -1).expand(h, w)
    gy = torch.arange(h, device=dev, dtype=F32).view(-1, 1).expand(h, w)
    pts = [(gx, gy, 1.0)] if s == 1 else [(gx * s + (s // 2 - 1) + ox, gy * s + (s // 2 - 1) + oy, 0.25)
                                         for oy in range(2) for ox in range(2)]
    acc = None
    for px, py, wt in pts:
        if i == 0:
            v = {"img0": pics[0][:, py.long(), px.long()], "img1": pics[1][:, py.long(), px.long()],
                 "f0": feats[0][:, py.long(), px.long()], "f1": feats[1][:, py.long(), px.long()]}
        else:
            fl = 0
            for j in range(i):
                fl = fl + up(tmps[j][0:4], bun.scales[j], px, py) * bun.scales[j]
            mf = up(tmps[i - 1][4:13], bun.scales[i - 1], px, py)
            x0, y0, x1, y1 = px + fl[0], py + fl[1], px + fl[2], py + fl[3]
            v = {"img0": bil(pics[0], x0, y0), "img1": bil(pics[1], x1, y1), "wf0": bil(feats[0], x0, y0),
                 "wf1": bil(feats[1], x1, y1), "mask": mf[0:1], "feat": mf[1:9], "flow": fl / s}
        acc = {k: wt * t for k, t in v.items()} if acc is None else {k: acc[k] + wt * t for k, t in v.items()}
    return acc


def block_input(i, bun, vals, quantise=True):
    """Reordered channels (FORMAT: x * gain / quad scale), as int8 codes (quantise) or the unrounded float."""
    b = bun.man["blocks"][i]
    first = {}
    out = []
    ref = next(iter(vals.values()))
    for c in b["channels"]:
        k = c["kind"]
        sq = torch.tensor(b["quads"][c["n"] // 4]["scale"], dtype=F32)
        if k == "zero":
            x = torch.zeros_like(ref[0])
        elif k == "timestep":
            x = torch.full_like(ref[0], 0.5)
        else:
            j = first.setdefault(k, 0)
            first[k] = j + 1
            x = vals[k][j]
        x = (x * torch.tensor(c["gain"], dtype=F32)) / sq
        if quantise:
            x = torch.clamp(torch.round(x), -127, 127)
            if k == "timestep":
                assert bool((x == b["timestep_code"]).all()), "timestep code differs from the manifest"
        out.append(x)
    return torch.stack(out)


# ---- fit and hold passes, final pass
def structure(rgb, H, W):
    """Per pixel of the W x H pictures: 8-bit levels of the two, matched strong structure `e` and its balance `q`
    against unmatched structure (FORMAT, "Fit pass")."""
    a, b = rgb[0][:, :H, :W], rgb[1][:, :H, :W]
    la, lb = torch.round(a.clamp(0, 1) * 255), torch.round(b.clamp(0, 1) * 255)
    ones = torch.ones(1, 1, 5, 5, dtype=F32, device=a.device)
    hp = []
    for lv in (la, lb):
        g = (lv[0] + 2 * lv[1] + lv[2])[None, None]
        hp.append((25 * g - F.conv2d(F.pad(g, (2, 2, 2, 2), mode="replicate"), ones))[0, 0])
    s = torch.minimum(hp[0].abs(), hp[1].abs()) * (hp[0] * hp[1] > 0)
    ev = ((s - 400) / 512).clamp(0, 1) * (1 - (((hp[0] - hp[1]).abs() - 0.25 * s - 400) / 512).clamp(0, 1))
    ev = (256 * ev).floor() / 256
    bal = 2 * ev - ((torch.maximum(hp[0].abs(), hp[1].abs()) - 400) / 512).clamp(0, 1)
    return la, lb, ev, bal


STROKE = 2.0  # stroke weight per unit of `e`


def strokes(fm, H, W):
    """The fit pass's per-pixel stroke weights (0..3) at the W x H pixels."""
    _, ch, cw = fm.shape
    r = fm[8:16].permute(1, 0, 2).reshape(ch * 8, cw)[:H].long()
    x = torch.arange(W, device=fm.device)
    return ((r[:, x // 8] >> (2 * (x % 8))) & 3).to(F32)


def seq_sum(v):
    """Sum over the last axis in index order (the passes add one term at a time)."""
    acc = v[..., 0]
    for k in range(1, v.shape[-1]):
        acc = acc + v[..., k]
    return acc


def fit(bun, pics, rgb, tmps, H, W):
    """Fit pass: one cell per 8x8 pixels of the padded size, (16, ph / 8, pw / 8): the mean of w0 - w1 in levels
    per channel, the mean of 4 m (1 - m), the summed deviation of w0 - w1 from that mean, the summed deviation of
    the warps' gray from its mean (16 points, every second pixel), the cell's sums of `e` and `q`, then the cell's
    eight rows of per-pixel stroke weights (0..3, two bits a pixel, the left pixel lowest)."""
    dev = pics[0].device
    ph, pw = pics[0].shape[-2:]
    x = torch.arange(0, pw, 2, device=dev, dtype=F32).view(1, -1).expand(ph // 2, pw // 2)
    y = torch.arange(0, ph, 2, device=dev, dtype=F32).view(-1, 1).expand(ph // 2, pw // 2)
    fl = 0
    for j, t in enumerate(tmps):
        fl = fl + up(t[0:4], bun.scales[j], x, y) * bun.scales[j]
    mask = up(tmps[4][4:5], bun.scales[4], x, y)[0]
    w0 = bil(pics[0], x + fl[0], y + fl[1])
    w1 = bil(pics[1], x + fl[2], y + fl[3])
    m = 1 / (1 + torch.exp(-mask))
    s = w0 + w1

    def cells(v, k):
        return v.reshape(*v.shape[:-2], ph // 8, k, pw // 8, k).transpose(-2, -3).reshape(*v.shape[:-2], ph // 8, pw // 8, k * k)
    d = cells(torch.cat([(w0 - w1) * 255, ((4 * m) * (1 - m))[None]]), 4)
    g = cells(((s[0] + s[1]) + s[2]) * 255, 4)
    mean, gm = seq_sum(d) * 0.0625, seq_sum(g) * 0.0625
    e = (d[:3] - mean[:3, ..., None]).abs()
    _, _, ev, bal = structure(rgb, H, W)
    pad = lambda v: F.pad(v, (0, pw - W, 0, ph - H))
    # Which pixels of a locked region are the static structure itself: the lock replaces those, never the
    # background between them (its light may move).
    st = cells(pad(torch.floor(torch.clamp(STROKE * ev, max=1) * 3 + 0.5)), 8).reshape(ph // 8, pw // 8, 8, 8)
    rows = (st * (4.0 ** torch.arange(8, device=dev, dtype=F32))).sum(-1).permute(2, 0, 1)
    return torch.cat([mean, torch.stack([seq_sum((e[0] + e[1]) + e[2]), seq_sum((g - gm[..., None]).abs()),
                                         cells(pad(ev), 8).sum(-1), cells(pad(bal), 8).sum(-1)]), rows])


def hold(fm, H, W):
    """Hold pass: one texel per 4x4 cells, (2, ph / 32, pw / 32): the share of the 32x32 cells around it (a 256 px
    window; only cells that overlap the W x H picture) whose warps differ by much more than the frame does, and the
    share whose warps differ in structure."""
    _, ch, cw = fm.shape
    # Padded cells hold warps of the repeated edge rows and columns: they are no part of the picture.
    rh, rw = -(-H // 8), -(-W // 8)
    mu = seq_sum(seq_sum(fm[0:3, 2:rh:4, 2:rw:4])) / (((rh + 1) // 4) * ((rw + 1) // 4))
    e = (fm[0:3] - mu[:, None, None]).abs()
    sa = (((fm[3] * ((e[0] + e[1]) + e[2])) - 18) * 0.0625).clamp(0, 1)
    sr = (5 * fm[4] / (fm[5] + 192) - 1).clamp(0, 1)
    # A warp that leaves the picture misfits along that edge: cells outside the picture are left out, not repeated.
    st = torch.stack([sa, sr, torch.ones_like(sa)])[:, :rh, :rw]
    st = F.pad(st, (14, 17 + cw - rw, 14, 17 + ch - rh))
    rows = 0
    for dx in range(32):
        rows = rows + st[:, :, dx:dx + cw:4]
    acc = 0
    for dy in range(32):
        acc = acc + rows[:, dy:dy + ch:4]
    # A texel wholly in the padding has no cell: it is never read (the final pass stops at the picture's texels).
    return acc[:2] / acc[2].clamp(min=1)


CLOSE_R = 4


def close(hm, H, W, r=CLOSE_R):
    """Close pass: each channel of the hold texels closed over the picture's texels (ceil(W / 32) x ceil(H / 32)),
    the largest over the (2r+1)^2 around each (outside texels 0), then the smallest of those around it (outside 1).
    The padded texels are left as they are (the spline never reads them)."""
    th, tw = -(-H // 32), -(-W // 32)
    v = hm[None, :, :th, :tw]
    d = F.max_pool2d(F.pad(v, (r, r, r, r), value=0.0), 2 * r + 1, 1)
    e = -F.max_pool2d(F.pad(-d, (r, r, r, r), value=-1.0), 2 * r + 1, 1)
    out = hm.clone()
    out[:, :th, :tw] = e[0]
    return out


def spline(T, cell, H, W):
    """Quadratic B-spline of T (C, h, w), one value per `cell` pixels, at the W x H pixels; rows first; the last
    cells that overlap the picture are repeated (padded cells are not read)."""
    T = T[:, :-(-H // cell), :-(-W // cell)]

    def axis(n_px, n):
        u = (torch.arange(n_px, device=T.device, dtype=F32) + 0.5) * (1 / cell) - 0.5
        c = torch.floor(u + 0.5)
        t = u - c
        return ([(c.long() + o).clamp(0, n - 1) for o in (-1, 0, 1)],
                [(0.5 - t) * (0.5 - t) * 0.5, 0.75 - t * t, (0.5 + t) * (0.5 + t) * 0.5])
    (iy, wy), (ix, wx) = axis(H, T.shape[1]), axis(W, T.shape[2])
    r = (T[:, :, ix[0]] * wx[0] + T[:, :, ix[1]] * wx[1]) + T[:, :, ix[2]] * wx[2]
    return (r[:, iy[0]] * wy[0][:, None] + r[:, iy[1]] * wy[1][:, None]) + r[:, iy[2]] * wy[2][:, None]


def final(bun, pics, rgb, tmps, H, W, guard=True, maps=None, hold_on=False):
    """maps: the fit and hold passes' outputs (computed here when not given). hold_on False: the engine's
    RPV_RIFE_HOLD=0, the hold pass does not run and its map is never read."""
    dev = pics[0].device
    x = torch.arange(W, device=dev, dtype=F32).view(1, -1).expand(H, W)
    y = torch.arange(H, device=dev, dtype=F32).view(-1, 1).expand(H, W)
    fl = 0
    for j, t in enumerate(tmps):
        fl = fl + up(t[0:4], bun.scales[j], x, y) * bun.scales[j]
    mask = up(tmps[4][4:5], bun.scales[4], x, y)[0]
    w0 = bil(pics[0], x + fl[0], y + fl[1])
    w1 = bil(pics[1], x + fl[2], y + fl[3])
    m = 1 / (1 + torch.exp(-mask))
    out = w0 * m + w1 * (1 - m)
    if guard:
        fm = maps[0] if maps else fit(bun, pics, rgb, tmps, H, W)
        a, b = rgb[0][:, :H, :W], rgb[1][:, :H, :W]
        la, lb = torch.round(a.clamp(0, 1) * 255), torch.round(b.clamp(0, 1) * 255)
        d = (la - lb).abs().amax(0)
        d = F.max_pool2d(d[None, None], 3, 1, 1)[0, 0]
        t = ((d - 1) / 2).clamp(0, 1)
        # Released where the network's flow moves something through the pixel: the longer of the two flow
        # vectors, in pixels (thin lines crossing a flat area keep their pixels; static captions stay guarded).
        mv = torch.sqrt(torch.maximum(fl[0] * fl[0] + fl[1] * fl[1], fl[2] * fl[2] + fl[3] * fl[3]))
        u = ((mv - 1) / 2).clamp(0, 1)
        wg = (1 - t * t * (3 - 2 * t)) * (1 - u * u * (3 - 2 * u))
        out = out * (1 - wg) + 0.5 * (a + b) * wg
        # Static strokes (the network gives them the flow of the moving background behind them), in regions chosen
        # through a smooth weight: the plain blend on the strokes and the three pixels around them (picture k as it
        # is would carry its background, whose light may move, as a halo around every letter).
        eq = spline(fm[6:8], 8, H, W)
        # Where the flow is still the network's own blend is right, also through a fade.
        lock = ((eq[0] - 1) * 0.5).clamp(0, 1) * (eq[1] * 0.25).clamp(0, 1) * (8 * mv - 0.5).clamp(0, 1)
        sp = strokes(fm, H, W)
        n = F.conv2d(F.pad(sp[None, None], (3, 3, 3, 3)), torch.ones(1, 1, 7, 7, dtype=F32, device=sp.device))[0, 0]
        fr = ((n - 6) / 12).clamp(0, 1) * lock
        out = out * (1 - fr) + 0.5 * (a + b) * fr
        # Picture k as it is where the two warps do not fit each other.
        if hold_on:
            hs = spline(close(maps[1] if maps else hold(fm, H, W), H, W), 32, H, W)
            h = torch.maximum(((hs[0] - 0.34) * 10).clamp(0, 1), ((hs[1] - 0.32) * 8).clamp(0, 1))
            out = out * (1 - h) + a * h
    return out


def run(bun, ycc0, ycc1, int8=STAGES, guard=True, feats=None):
    """The whole chain on one pair (ycc (3, H, W) each). int8: the stages run in int8 (others float, the same files).
    feats: head outputs (k2) of the two pictures if already computed (the engine keeps the next pair's first one).
    Returns every intermediate the vectors store."""
    H, W = ycc0.shape[-2:]
    ph, pw = padded(H, W)
    rgb = [colour(ycc0, ph, pw), colour(ycc1, ph, pw)]
    hs = bun.head.header["int8"] if "head" in int8 else None
    hk = feats or [rpvnn.run(bun.head, r[None], act_scales=hs)[0] for r in rgb]
    fe = [decode_head(k) for k in hk]
    tmps, codes, xs, outs = [], [], [], []
    for i in range(5):
        q = f"b{i}" in int8
        vals = block_values(i, bun, rgb, fe, tmps)
        x = block_input(i, bun, vals, quantise=q)
        m = bun.blocks[i]
        o = rpvnn.run(m, x[None], act_scales=m.header["int8"] if q else None)[0]
        (codes if q else xs).append(x)
        if not q:
            codes.append(None)
        outs.append(o)
        tmps.append(decode_block(o))
    fm = fit(bun, rgb, rgb, tmps, H, W)
    hm = hold(fm, H, W)
    rgb_out = final(bun, rgb, rgb, tmps, H, W, guard, (fm, hm), hold_on=True)
    return {"rgb": rgb, "head": hk, "codes": codes, "blocks": outs, "tmps": tmps, "fit": fm, "hold": hm,
            "final_rgb": rgb_out,
            "final": rgb2ycc(rgb_out)}


# ---- proofs (GPU, clips of planes/q8b/pi.py)
Q8 = HERE.parents[2] / "target/completa-anime/planes/q8"
Q8B = HERE.parents[2] / "target/completa-anime/planes/q8b"
RESTORE = HERE.parents[2] / "target/restauro2/models-piloto/rpv-restore1x-anime-v1.rpvnn"
ORDER = ["estandarte", "multidao", "robo", "falcao", "bota", "quarto"]
TEXT = {"estandarte": [(1400, 830, 240, 100), (184, 824, 216, 86)]}


def _lab():
    sys.path.insert(0, str(Q8))
    import q8lib as L
    if os.environ.get("RIFE_REF_CPU"):   # q8lib and proto_lib default to the GPU
        L.dev = L.P.dev = torch.device("cpu")
    return L


def restore_input(L, img, W, H):
    """The restoration network's input tensor for an RGB frame: Y'CbCr coded / 255, 4:4:4, shape (1, 3, H, W)."""
    return rgb2ycc(L.to_tensor(img, W, H)[0])[None]


def restored(model, L, img, W, H):
    """The restoration network's output for an RGB frame: Y'CbCr coded / 255, unclamped (the engine's form)."""
    return rpvnn.run(model, restore_input(L, img, W, H))[0]


def raw_form(L, img, W, H):
    """The file frame itself in the engine's form (what restored() returns, without the network)."""
    return restore_input(L, img, W, H)[0]


def raw_selfcheck(model, L, img, W, H):
    """On one frame: the raw form equals the tensor restored() hands to the network (network not run)."""
    seen = []
    real = rpvnn.run

    def spy(m, x, *a, **k):
        seen.append(x.clone())
        raise StopIteration

    rpvnn.run = spy
    try:
        restored(model, L, img, W, H)
    except StopIteration:
        pass
    finally:
        rpvnn.run = real
    assert len(seen) == 1 and torch.equal(seen[0][0], raw_form(L, img, W, H)), "raw form differs from the network input"
    print("raw-form self-check ok", tuple(seen[0].shape), flush=True)


def stats(h):
    n = h.sum()
    lv = np.arange(len(h))
    return float((h * lv).sum() / n), float(h[3:].sum() / n * 100), float(h[5:].sum() / n * 100)


def pi_g(clip):
    for line in open(Q8B / "pi.tsv"):
        f = line.rstrip("\n").split("\t")
        if f[0] == clip and f[3] == "g" and f[4] == "float":
            yield f[5], float(f[6]), f[10]


def proof1(bdir, out, clips=ORDER, only=None, int8=STAGES, raw=None):
    """pi.py's statistics of the reference against the float network (both on the restored pair); progress per clip.
    raw (default: env RIFE_PROOF1_RAW=1): both sides get the file frame itself in the engine's form, no restoration."""
    L = _lab()
    raw = bool(os.environ.get("RIFE_PROOF1_RAW")) if raw is None else raw
    bun = Bundle(bdir)
    model = rpvnn.read(RESTORE)
    net, head, _ = L.P.load("426", 1.0, torch.float32)
    qf = L.Q(net, head)
    out = Path(out)
    for c in clips:
        part = out.with_name(out.name + f".{c}.part")
        if part.exists():
            continue
        fr, W, H = L.decode(c)
        ks = L.invented_pairs(c, fr)
        if only:
            ks = [k for k in ks if k in only]
        if raw and ks:
            raw_selfcheck(model, L, fr[ks[0]], W, H)
        ph, pw = padded(H, W)
        div, grid = L.P.grid_for(pw, ph)
        box = np.zeros((H, W), bool)
        for (x, y, w_, h_) in TEXT.get(c, []):
            box[y:y + h_, x:x + w_] = True
        hist = {"all": np.zeros(256), "outside": np.zeros(256)}
        bh = np.zeros(256)
        with torch.inference_mode():
            for k in ks:
                g0, g1 = L.gray(fr[k]), L.gray(fr[k + 1])
                d = torch.from_numpy(np.abs(g0 - g1))[None, None]
                st = (F.max_pool2d(d, 5, 1, 2) <= 1).float()
                m = (-F.max_pool2d(-st, 17, 1, 8))[0, 0].numpy() > 0.5
                ne = st[0, 0].numpy() > 0.5
                form = (lambda i: raw_form(L, fr[i], W, H)) if raw else (lambda i: restored(model, L, fr[i], W, H))
                y0, y1 = form(k), form(k + 1)
                r0, r1 = ycc2rgb(y0)[None], ycc2rgb(y1)[None]
                pad = lambda t: F.pad(t, (0, pw - W, 0, ph - H), mode="replicate")  # noqa: E731  (as colour())
                fl = L.gray(L.to_u8(L.rife(qf, net, head, pad(r0), pad(r1), 0.5, div, grid)[0][:, :, :H, :W], W, H))
                ref_u8 = L.to_u8(run(bun, y0, y1, int8=int8)["final_rgb"][None], W, H)
                rg = L.gray(ref_u8)
                dd = np.abs(rg - fl)
                hist["all"] += np.bincount(dd.ravel().astype(int), minlength=256)
                hist["outside"] += np.bincount(dd[~ne].astype(int), minlength=256)
                if m.mean() >= 0.02 and (m & box).any():
                    bh += np.bincount(np.abs(rg - L.gray(L.to_u8(r0, W, H)))[m & box].astype(int), minlength=256)
        rows = []
        g = {reg: (mean, b4) for reg, mean, b4 in pi_g(c)}
        for reg in ("all", "outside"):
            mean, o2, o4 = stats(hist[reg])
            gm = g[reg][0]
            b4 = f"{stats(bh)[2]:.3f}" if (bh.sum() and reg == "all") else ""
            rows.append(f"{c}\t{len(ks)}\t{reg}\t{mean:.3f}\t{gm:.3f}\t{(mean - gm) / gm * 100:+.1f}\t{o2:.3f}\t{o4:.3f}"
                        f"\t{b4}\t{g[reg][1]}\n")
        part.write_text("".join(rows))
        print(c, "done", len(ks), flush=True)
    hdr = "clip\tpairs\tregion\tref_mean\tg_mean\tdiff_pct\tref_over2_pct\tref_over4_pct\tref_box_over4_pct\tg_box_over4_pct\n"
    if all(out.with_name(out.name + f".{c}.part").exists() for c in clips):
        out.write_text(hdr + "".join(out.with_name(out.name + f".{c}.part").read_text() for c in clips))


def original(sd_net, img0, img1):
    """The original PyTorch IFNet (rifenet/IFNet_HDv3_v4_26.py) on padded RGB pictures (1, 3, ph, pw)."""
    L = _lab()
    ph, pw = img0.shape[-2:]
    div, grid = L.P.grid_for(pw, ph)
    t = torch.full_like(img0[:, :1], 0.5)
    return sd_net(img0, img1, t, div, grid, sd_net.encode(img0), sd_net.encode(img1))


def proof2(bdir, out, picks=(("estandarte", 86), ("falcao", 37), ("quarto", 48))):
    L = _lab()
    bun = Bundle(bdir)
    model = rpvnn.read(RESTORE)
    net, head, _ = L.P.load("426", 1.0, torch.float32)
    lines = []
    with torch.inference_mode():
        for c, k in picks:
            fr, W, H = L.decode(c)
            ph, pw = padded(H, W)
            y0, y1 = restored(model, L, fr[k], W, H), restored(model, L, fr[k + 1], W, H)
            ref = run(bun, y0, y1, int8=(), guard=False)
            rgb = ref["rgb"]
            o = original(net, rgb[0][None], rgb[1][None])[0, :, :H, :W]
            dmax = float((ref["final_rgb"] - o).abs().max())
            dmean = float((ref["final_rgb"] - o).abs().mean())
            lines.append(f"{c} k={k}: max |float bundle - original| {dmax:.3e}, mean {dmean:.3e} (RGB 0-1, guard off)")
            print(lines[-1], flush=True)
    Path(out).write_text("\n".join(lines) + "\n")


def weights(bdir):
    bun = Bundle(bdir)
    for i, m in enumerate(bun.blocks):
        w = torch.from_numpy(m.tensors[f"b{i}.conv0.0.w"])
        s = rpvnn.weight_scales(w)
        q = torch.clamp(torch.round(w / s[:, None, None, None]), -127, 127)
        per = [int(q[:, 4 * j:4 * j + 4].abs().max()) for j in range(w.shape[1] // 4)]
        kinds = ["/".join(dict.fromkeys(qd["kinds"])) for qd in bun.man["blocks"][i]["quads"]]
        print(f"block{i} conv0.0 largest |code| per input quad:", ", ".join(f"{k} {p}" for k, p in zip(kinds, per)))


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    if cmd == "proof1":
        proof1(sys.argv[2], sys.argv[3])
    elif cmd == "proof1-block":   # per-block figure: int8 on the head and one block only
        proof1(sys.argv[2], sys.argv[3], clips=sys.argv[5].split(","), int8=("head", sys.argv[4]))
    elif cmd == "proof2":
        proof2(sys.argv[2], sys.argv[3])
    elif cmd == "smoke":
        for b in sys.argv[2:]:
            for c, k in (("falcao", 37), ("estandarte", 86)):
                o = Path(f"{b}/smoke-{c}.tsv")
                proof1(b, o, clips=[c], only=[k])
                print(b, o.read_text(), flush=True)
    elif cmd == "weights":
        weights(sys.argv[2])
    else:
        raise SystemExit(__doc__)
