#!/usr/bin/env python3
"""CamFlow's learned fixed-stroke decision `cam_fixed` (docs/plans/2026-12-19-camflow-decisao.md,
contract 5): the mirror of the pack pass's inputs and of its hand rule (`pack_meta_wgsl`, `.w`), at
cam_scale 1, BT.709 limited range as the mask probe tags every source.

  python3 lab/nn/camflow/fixed_head.py parity PAIRS_TXT PROBE_DIR   # mirror against the GPU .w

PAIRS_TXT and PROBE_DIR are camflow_mask_probe's input list and output folder (rule set).
"""
import csv
import sys
from pathlib import Path

import numpy as np

# The network's inputs, in this order (contract 5). m and r are CamFlow v1's outputs as the pack
# reads them (bilinear from half resolution); step_len is the camera step's length in internal px.
INPUTS = ('ev_max', 'still_c', 'still_rel', 'e_fwd', 'e_bwd', 'luma0', 'luma1', 'm', 'r', 'step_len')


def planes(raw, w, h):
    cw, ch = (w + 1) // 2, (h + 1) // 2
    assert raw.size == w * h + 2 * cw * ch, (raw.size, w, h)
    return (raw[:w * h].reshape(h, w), raw[w * h:w * h + cw * ch].reshape(ch, cw),
            raw[w * h + cw * ch:].reshape(ch, cw))


def picture(y, u, v):
    """colour_yuv_wgsl at cam_scale 1, BT.709 limited range: the rgba8unorm pic_out, rgb and its
    0.25/0.5/0.25 luma, in [0, 1]."""
    h, w = y.shape
    up = lambda c: np.repeat(np.repeat(c, 2, 0), 2, 1)[:h, :w].astype(np.float32)  # noqa: E731
    yy, cb, cr = (y.astype(np.float32) - 16) / 219, (up(u) - 128) / 224, (up(v) - 128) / 224
    rgb = np.clip(np.stack([yy + 1.5748 * cr, yy - .187324 * cb - .468124 * cr, yy + 1.8556 * cb], -1), 0, 1)
    luma = rgb @ np.array([.25, .5, .25], np.float32)
    return np.round(rgb * 255) / 255, np.round(luma * 255) / 255


def bilinear(img, x, y):
    h, w = img.shape[:2]
    x, y = np.clip(x, 0, w - 1), np.clip(y, 0, h - 1)
    x0, y0 = np.floor(x).astype(int), np.floor(y).astype(int)
    x1, y1 = np.minimum(x0 + 1, w - 1), np.minimum(y0 + 1, h - 1)
    fx, fy = (x - x0)[..., None], (y - y0)[..., None]
    return (img[y0, x0] * (1 - fx) + img[y0, x1] * fx) * (1 - fy) + (img[y1, x0] * (1 - fx) + img[y1, x1] * fx) * fy


def pack(pa, pb, cam=None):
    """pack_meta_wgsl's local inputs and its fixed stroke (`.w`) for pictures `pa`, `pb` (as `picture`
    gives them) and the camera step `cam` in internal px (None: no camera). The shader loads its tile
    with clamped coordinates and computes ev one pixel past the picture: the inputs are padded by 4."""
    h, w = pa[1].shape
    r = 4
    pad = lambda m: np.pad(m, [(r, r), (r, r)] + [(0, 0)] * (m.ndim - 2), mode='edge')  # noqa: E731
    ra, la, rb, lb = pad(pa[0]), pad(pa[1]), pad(pb[0]), pad(pb[1])
    still = np.clip((.028 - np.abs(ra - rb).max(-1)) / .014, 0, 1)
    win = lambda m, dy, dx: m[3 + dy:h + 5 + dy, 3 + dx:w + 5 + dx]  # noqa: E731  (picture rows -1..h)
    cnt = sum((win(still, dy, dx) > .2142857).astype(np.float32) for dy in (-1, 0, 1) for dx in (-1, 0, 1))
    conn = np.clip((cnt - 2.5) / 1.5, 0, 1)
    ridge = lambda m, dy, dx: win(m, 0, 0) - .5 * (win(m, -dy, -dx) + win(m, dy, dx))  # noqa: E731
    va, vb, ha, hb = ridge(la, 3, 0), ridge(lb, 3, 0), ridge(la, 0, 3), ridge(lb, 0, 3)
    sv = np.where(va * vb > 0, np.minimum(np.abs(va), np.abs(vb)), 0)
    sh = np.where(ha * hb > 0, np.minimum(np.abs(ha), np.abs(hb)), 0)
    ev = win(still, 0, 0) * conn * np.clip((np.maximum(sv, sh) - .08) / .05, 0, 1)
    ev_max = np.max([ev[1 + dy:h + 1 + dy, 1 + dx:w + 1 + dx] for dy in (-1, 0, 1) for dx in (-1, 0, 1)], 0)
    still_c = still[r:r + h, r:r + w]
    out = {'ev_max': ev_max, 'still_c': still_c, 'fixed': ev_max * still_c}
    if cam is None:
        return out
    a0, b0 = pa[0], pb[0]
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    inside = lambda x, y: (x >= 0) & (y >= 0) & (x <= w - 1) & (y <= h - 1)  # noqa: E731
    fx, fy, bx, by = xx + cam[0], yy + cam[1], xx - cam[0], yy - cam[1]
    e_fwd = np.where(inside(fx, fy), np.abs(a0 - bilinear(b0, fx, fy)).max(-1), 0)
    e_bwd = np.where(inside(bx, by), np.abs(b0 - bilinear(a0, bx, by)).max(-1), 0)
    e_move = np.maximum(e_fwd, e_bwd)
    still_rel = np.clip((.25 * e_move - np.abs(a0 - b0).max(-1)) / (.125 * e_move + 1e-6), 0, 1)
    moved = ev_max * np.maximum(still_c, still_rel) * np.clip((e_move - .030) / .030, 0, 1)
    out.update(e_fwd=e_fwd, e_bwd=e_bwd, still_rel=still_rel, fixed=np.where(ev_max > 1e-3, moved, out['fixed']))
    return out


def features(pa, pb, cam, meta):
    """The network's inputs, (h, w, 10) in `INPUTS` order. `meta` is the pack's rgba8 output for the
    pair (m and r in its first two channels). The network runs only with a camera step: without one
    the shader keeps the hand rule."""
    p = pack(pa, pb, cam)
    p.update(luma0=pa[1], luma1=pb[1], m=meta[..., 0] / 255, r=meta[..., 1] / 255,
             step_len=np.full_like(pa[1], float(np.hypot(*cam))))
    return np.stack([p[k] for k in INPUTS], -1).astype(np.float32)


def rule(f):
    """The hand rule from the network's inputs alone, with a camera step: what the network replaces."""
    g = dict(zip(INPUTS, np.moveaxis(f, -1, 0)))
    moved = g['ev_max'] * np.maximum(g['still_c'], g['still_rel']) * np.clip(
        (np.maximum(g['e_fwd'], g['e_bwd']) - .030) / .030, 0, 1)
    return np.where(g['ev_max'] > 1e-3, moved, g['ev_max'] * g['still_c'])


def parity(pairs_txt, probe):
    """The mirror against the GPU `.w` on the probe's CamFlow pairs: share of texels within 0.02
    (5 codes), two-texel border left out (the probe's tile edge)."""
    rows = {r['tag']: r for r in csv.DictReader(open(probe / 'pairs.csv'))}
    diffs, worst = [], []
    for line in pairs_txt.read_text().splitlines():
        tag, w, h, d, a, b = line.split()
        r = rows.get(tag)
        if not r or r['camflow'] != '1' or r['verdict'] != 'Motion':
            continue
        w, h = int(w), int(h)
        pa, pb = (picture(*planes(np.fromfile(Path(d) / n, 'u1'), w, h)) for n in (a, b))
        meta = np.fromfile(probe / f'{tag}.meta', 'u1').reshape(h, w, 4)
        cam = (float(r['gx']), float(r['gy']))
        f = features(pa, pb, cam, meta)
        mine = np.round(rule(f) * 255).astype(int)
        assert np.abs(rule(f) - pack(pa, pb, cam)['fixed']).max() < 1e-5, tag  # float32 inputs
        dd = np.abs(mine - meta[..., 3].astype(int))[2:-2, 2:-2]
        diffs.append(dd.ravel())
        worst.append((float((dd > 5).mean()), tag, int(dd.max())))
    if not diffs:
        sys.exit('no CamFlow pair in the probe output')
    dd = np.concatenate(diffs)
    share = float((dd <= 5).mean())
    print(f'{len(diffs)} pairs, {dd.size} texels: {100 * share:.4f}% within 0.02, max {dd.max()} codes, '
          f'mean {dd.mean():.3f}')
    for s, tag, m in sorted(worst)[::-1][:5]:
        print(f'  {tag:24} {100 * s:.4f}% over 0.02, max {m}')
    return share


if __name__ == '__main__':
    if len(sys.argv) != 4 or sys.argv[1] != 'parity':
        sys.exit(__doc__)
    sys.exit(0 if parity(Path(sys.argv[2]), Path(sys.argv[3])) >= .999 else 1)
