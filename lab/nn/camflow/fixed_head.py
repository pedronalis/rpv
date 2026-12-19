#!/usr/bin/env python3
"""CamFlow's learned fixed-stroke decision `cam_fixed` (docs/plans/2026-12-19-camflow-decisao.md,
contract 5): the mirror of the pack pass's inputs and of its hand rule (`pack_meta_wgsl`, `.w`), at
cam_scale 1, BT.709 limited range as the mask probe tags every source; its training data, its
training and its export.

  python3 lab/nn/camflow/fixed_head.py parity PAIRS_TXT PROBE_DIR   # mirror against the GPU .w
  python3 lab/nn/camflow/fixed_head.py build SYNTH OUT               # synthetic samples as probe input
  python3 lab/nn/camflow/fixed_head.py extract SYNTH OUT             # crops of the probed samples
  python3.14 lab/nn/camflow/fixed_head.py train OUT SECONDS          # torch; exit 10: run it again
  python3.14 lab/nn/camflow/fixed_head.py export OUT                 # rejected heads stay in OUT/train

PAIRS_TXT and PROBE_DIR are camflow_mask_probe's input list and output folder (rule set). `build`
writes OUT/frames/<split>/ and OUT/lists/<split>-NNN.txt, chunks of whole samples the probe runs one
at a time under the offscreen guard (its 60 s budget) into OUT/probe/<list>/. `extract` writes
OUT/data/; `train`, under the same guard, OUT/train/ a slice of SECONDS at a time.
"""
import collections
import csv
import hashlib
import json
import math
import multiprocessing as mp
import sys
import time
from pathlib import Path

import numpy as np

# The network's inputs, in this order (contract 5). m and r are CamFlow v1's outputs as the pack
# reads them (bilinear from half resolution); step_len is the camera step's length in internal px.
INPUTS = ('ev_max', 'still_c', 'still_rel', 'e_fwd', 'e_bwd', 'luma0', 'luma1', 'm', 'r', 'step_len')
# Neighbourhood inputs the pack computes from tiles it already holds (luma and still_w with a 4 px
# margin): mean, max and min over 5x5 and 9x9, edges replicated as the tile loads clamp.
POOLED = ('luma0', 'luma1', 'still_c')
POOL_SIZES, POOL_STATS = (5, 9), ('avg', 'max', 'min')
FEATURES = INPUTS + tuple(f'{s}{k}_{c}' for k in POOL_SIZES for s in POOL_STATS for c in POOLED)


def _window(a, k, axis, how):
    """`how` (mean, max or min) over windows of k along `axis`, edges replicated."""
    pad = [(0, 0)] * a.ndim
    pad[axis] = (k // 2, k // 2)
    return getattr(np.lib.stride_tricks.sliding_window_view(np.pad(a, pad, mode='edge'), k, axis=axis), how)(-1)


def with_pooled(f):
    """INPUTS (..., h, w, 10) with the neighbourhood inputs appended: (..., h, w, 28), FEATURES order.
    Separable: a k x k mean, max or min is the column pass of the row pass, edges included."""
    sub = f[..., [INPUTS.index(c) for c in POOLED]].astype(np.float32)
    out = [f.astype(np.float32)]
    for k in POOL_SIZES:
        out += [_window(_window(sub, k, -3, how), k, -2, how) for how in ('mean', 'max', 'min')]
    return np.concatenate(out, -1).astype(np.float32)


def _pooled_torch(torch, x):
    """with_pooled for a batch (n, 10, h, w) in torch."""
    F = torch.nn.functional
    sub = x[:, [INPUTS.index(c) for c in POOLED]]
    out = [x]
    for k in POOL_SIZES:
        q = F.pad(sub, (k // 2,) * 4, mode='replicate')
        out += [F.avg_pool2d(q, k, 1), F.max_pool2d(q, k, 1), -F.max_pool2d(-q, k, 1)]
    return torch.cat(out, 1)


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


def yuv420(rgb):
    """`picture`'s inverse: the BT.709 limited-range 4:2:0 codes of an RGB uint8 picture, chroma as the
    mean of each 2x2 block (the synthetic samples are stored as RGB after their codec round trip)."""
    f = rgb.astype(np.float32) / 255
    yp = f @ np.array([.2126, .7152, .0722], np.float32)
    cb, cr = (f[..., 2] - yp) / 1.8556, (f[..., 0] - yp) / 1.5748
    h, w = yp.shape

    def half(c):
        c = np.pad(c, [(0, h % 2), (0, w % 2)], mode='edge')
        return c.reshape(c.shape[0] // 2, 2, c.shape[1] // 2, 2).mean((1, 3))
    code = lambda v: np.clip(np.round(v), 0, 255).astype(np.uint8).ravel()  # noqa: E731
    return np.concatenate([code(16 + 219 * yp), code(128 + 224 * half(cb)), code(128 + 224 * half(cr))])


def bilinear(img, x, y):
    h, w = img.shape[:2]
    x, y = np.clip(x, 0, w - 1), np.clip(y, 0, h - 1)
    x0, y0 = np.floor(x).astype(int), np.floor(y).astype(int)
    x1, y1 = np.minimum(x0 + 1, w - 1), np.minimum(y0 + 1, h - 1)
    fx, fy = (x - x0)[..., None], (y - y0)[..., None]
    return (img[y0, x0] * (1 - fx) + img[y0, x1] * fx) * (1 - fy) + (img[y1, x0] * (1 - fx) + img[y1, x1] * fx) * fy


def camera_terms(a0, b0, cam, yy, xx):
    """e_fwd, e_bwd and still_rel at the picture coordinates (yy, xx), from the whole pictures' rgb."""
    h, w = a0.shape[:2]
    inside = lambda x, y: (x >= 0) & (y >= 0) & (x <= w - 1) & (y <= h - 1)  # noqa: E731
    fx, fy, bx, by = xx + cam[0], yy + cam[1], xx - cam[0], yy - cam[1]
    a, b = a0[yy.astype(int), xx.astype(int)], b0[yy.astype(int), xx.astype(int)]
    e_fwd = np.where(inside(fx, fy), np.abs(a - bilinear(b0, fx, fy)).max(-1), 0)
    e_bwd = np.where(inside(bx, by), np.abs(b - bilinear(a0, bx, by)).max(-1), 0)
    e_move = np.maximum(e_fwd, e_bwd)
    return e_fwd, e_bwd, np.clip((.25 * e_move - np.abs(a - b).max(-1)) / (.125 * e_move + 1e-6), 0, 1)


def stationary_runs(a, b, cam, confidence=1.):
    """Directional locks on a moving backdrop, in limited-range luma codes."""
    dx, dy = np.rint(cam).astype(int)
    if not (dx or dy):
        return np.zeros(a.shape, dtype=bool)
    f = a - np.roll(b, (-dy, -dx), (0, 1))
    r = b - np.roll(a, (dy, dx), (0, 1))
    sign = np.sign(f)
    y, x = np.ogrid[:a.shape[0], :a.shape[1]]
    inside = ((np.minimum(x, a.shape[1] - 1 - x) >= abs(dx) + 3) &
              (np.minimum(y, a.shape[0] - 1 - y) >= abs(dy) + 3))
    candidate = inside & (np.abs(a - b) < 12) & (np.minimum(abs(f), sign * r) > 20) & (confidence >= LOCK)
    out = np.zeros_like(candidate)
    for axis in (0, 1):
        fits = candidate.copy()
        for side in (-3, 3):
            for image, error in ((a, f), (b, r)):
                fits &= sign * (image - np.roll(image, side, axis)) > 12
                fits &= np.abs(np.roll(error, side, axis)) < 12
        for step in ((axis, 1 - axis), (1, 1), (1, -1)):
            back = tuple(-v for v in step)
            mid = fits & np.roll(fits, step, (0, 1)) & np.roll(fits, back, (0, 1))
            out |= mid | np.roll(mid, step, (0, 1)) | np.roll(mid, back, (0, 1))
    return out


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
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    e_fwd, e_bwd, still_rel = camera_terms(pa[0], pb[0], cam, yy, xx)
    moved = ev_max * np.maximum(still_c, still_rel) * np.clip((np.maximum(e_fwd, e_bwd) - .030) / .030, 0, 1)
    base = np.where(ev_max > 1e-3, moved, out['fixed'])
    runs = stationary_runs(pa[1] * 219, pb[1] * 219, cam)
    out.update(e_fwd=e_fwd, e_bwd=e_bwd, still_rel=still_rel, base=base, fixed=np.maximum(base, runs))
    return out


LOCAL = 8  # window margin for the pack's local terms, whose reach is 4 px (3x3 still, ridge +-3, ev_max 3x3)


def features(pa, pb, cam, meta, win=None):
    """The network's inputs, (h, w, 10) in `INPUTS` order, or (n, n, 10) for the window `win` =
    (y0, x0, n). `meta` is the pack's rgba8 output for the pair (m and r in its first two channels).
    The network runs only with a camera step: without one the shader keeps the hand rule."""
    h, w = pa[1].shape
    if win is None:
        p, ys, xs = pack(pa, pb, cam), slice(0, h), slice(0, w)
    else:
        y0, x0, n = win
        ya, xa, yb, xb = max(y0 - LOCAL, 0), max(x0 - LOCAL, 0), min(y0 + n + LOCAL, h), min(x0 + n + LOCAL, w)
        loc = pack(*((q[0][ya:yb, xa:xb], q[1][ya:yb, xa:xb]) for q in (pa, pb)))
        ys, xs = slice(y0, y0 + n), slice(x0, x0 + n)
        p = {k: loc[k][y0 - ya:y0 - ya + n, x0 - xa:x0 - xa + n] for k in ('ev_max', 'still_c')}
        yy, xx = np.mgrid[ys, xs].astype(np.float32)
        p['e_fwd'], p['e_bwd'], p['still_rel'] = camera_terms(pa[0], pb[0], cam, yy, xx)
    p.update(luma0=pa[1][ys, xs], luma1=pb[1][ys, xs], m=meta[ys, xs, 0] / 255, r=meta[ys, xs, 1] / 255,
             step_len=np.full(p['ev_max'].shape, float(np.hypot(*cam)), np.float32))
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
        tag, w, h, d, a, b = line.split()[:6]
        r = rows.get(tag)
        if not r or r['camflow'] != '1' or r['verdict'] != 'Motion':
            continue
        w, h = int(w), int(h)
        pa, pb = (picture(*planes(np.fromfile(Path(d) / n, 'u1'), w, h)) for n in (a, b))
        meta = np.fromfile(probe / f'{tag}.meta', 'u1').reshape(h, w, 4)
        cam = (float(r['gx']), float(r['gy']))
        f = features(pa, pb, cam, meta)
        packed = pack(pa, pb, cam)
        mine = np.round(packed['fixed'] * 255).astype(int)
        assert np.abs(rule(f) - packed['base']).max() < 1e-5, tag  # float32 inputs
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


CHUNK = 24  # pairs per probe run (whole samples of three), well inside the guard's 60 s at 1080p


def _build_sample(job):
    from PIL import Image
    sample, frames = job
    n = int(sample.name)
    for t in range(4):
        f = frames / str(10 * n + t)
        img = Image.open(sample / f'frame_{t}.png').convert('RGB')
        if not f.exists():
            tmp = f.with_suffix('.tmp')
            yuv420(np.asarray(img)).tofile(tmp)
            tmp.replace(f)
    return [f'{frames.name[0]}{n:05d}-{t} {img.width} {img.height} {frames} {10 * n + t} {10 * n + t + 1}'
            for t in range(3)]


def build(synth, out):
    """credits_synth samples as the probe's raw pictures: frame t of sample n is picture 10n + t, each
    sample a chain of three pairs, the lists cut into chunks of whole samples."""
    (out / 'lists').mkdir(parents=True, exist_ok=True)
    for split in ('train', 'val'):
        frames = out / 'frames' / split
        frames.mkdir(parents=True, exist_ok=True)
        with mp.get_context('fork').Pool(4) as pool:
            lines = [x for ls in pool.map(_build_sample, [(s, frames) for s in sorted((synth / split).iterdir())])
                     for x in ls]
        for k in range(0, len(lines), CHUNK):
            (out / 'lists' / f'{split}-{k // CHUNK:03d}.txt').write_text('\n'.join(lines[k:k + CHUNK]) + '\n')
        print(f'{split}: {len(lines)} pairs in {-(-len(lines) // CHUNK)} lists')


# Validation works: the synthetic set draws both of its splits from the same ten backgrounds, so the
# held-out set is cut by work instead, and no sample of these is trained on.
HELD_OUT = ('Samurai Champloo', 'Kino_no_Tabi')
CROP = 64
KINDS = ('fixed', 'own', 'rule_false', 'camera', 'random')  # what a crop is centred on


def _work(info):
    path = (info.get('source') or {}).get('path') or ''
    return 'val' if any(k in Path(path).name for k in HELD_OUT) else 'train'


def _crops(job):
    from PIL import Image
    lst, probe, synth = job
    rows = {r['tag']: r for r in csv.DictReader(open(probe / 'pairs.csv'))}
    got, n = [], CROP
    for line in lst.read_text().splitlines():
        tag, w, h, d, a, b = line.split()
        r = rows[tag]
        if r['camflow'] != '1' or r['verdict'] != 'Motion':
            continue
        w, h = int(w), int(h)
        assert r['meta'] == f'{w}x{h}', (tag, r['meta'])  # cam_scale 1: internal size is the picture's
        idx, t = int(tag[1:6]), int(tag[7:])
        sample = synth / ('train' if tag[0] == 't' else 'val') / f'{idx:05d}'
        info = json.loads((sample / 'meta.json').read_text())
        label = np.asarray(Image.open(sample / f'label_{t}.png'))
        assert label.shape == (h, w), (tag, label.shape)
        pa, pb = (picture(*planes(np.fromfile(Path(d) / k, 'u1'), w, h)) for k in (a, b))
        meta = np.fromfile(probe / f'{tag}.meta', 'u1').reshape(h, w, 4)
        gw, cam = meta[..., 3], (float(r['gx']), float(r['gy']))
        rng = np.random.default_rng([idx, t, int(tag[0] == 'v')])

        def pick(mask):
            ys, xs = np.nonzero(mask)
            if not len(ys):
                return None
            i = rng.integers(len(ys))
            return ys[i], xs[i]
        false = pick((gw >= 16) & ((label == 0) | (label == 2)))  # the rule's .w at 1/16 or more
        plan = [(0, pick(label == 1)), (1, pick(label == 2)),
                (2, false) if false is not None else (3, pick(label == 0)), (4, None)]
        for kind, c in plan:
            if c is None:
                kind, c = 4, (rng.integers(h), rng.integers(w))
            y0, x0 = int(np.clip(c[0] - n // 2, 0, h - n)), int(np.clip(c[1] - n // 2, 0, w - n))
            got.append((features(pa, pb, cam, meta, (y0, x0, n)).astype(np.float16),
                        label[y0:y0 + n, x0:x0 + n], gw[y0:y0 + n, x0:x0 + n],
                        dict(tag=tag, kind=KINDS[kind], y0=y0, x0=x0, size=[w, h], cam=cam, work=_work(info),
                             sample=info['kind'], codec=info['codec'], true_cam=info['camera'][t])))
    return got


def extract(synth, out):
    """The training crops: four 64x64 windows per CamFlow pair of the probed synthetic set, centred on
    a fixed pixel, an own-motion pixel, a rule false positive (else a textured camera pixel) and
    anywhere, each with the network's inputs from the mirror, the label and the GPU `.w`."""
    jobs = [(lst, out / 'probe' / lst.stem / 'rule', synth) for lst in sorted((out / 'lists').glob('*.txt'))]
    for lst, probe, _ in jobs:
        rows = sum(1 for _ in open(probe / 'pairs.csv')) - 1 if (probe / 'pairs.csv').exists() else 0
        assert rows == len(lst.read_text().splitlines()), f'{lst.stem}: probed {rows} pairs'
    works = collections.Counter(_work(json.loads((d / 'meta.json').read_text()))
                                for split in ('train', 'val') for d in (synth / split).iterdir())
    from numpy.lib.format import open_memmap
    data = out / 'data'
    data.mkdir(exist_ok=True)
    shapes = {'X': ((CROP, CROP, len(INPUTS)), np.float16), 'Y': ((CROP, CROP), np.uint8), 'W': ((CROP, CROP), np.uint8)}
    arrays = {s: {k: open_memmap(data / f'{s}-{k}.npy', 'w+', dt, (12 * works[s],) + sh) for k, (sh, dt) in shapes.items()}
              for s in works}
    records = collections.defaultdict(list)
    with mp.get_context('fork').Pool(4) as pool:
        for got in pool.imap_unordered(_crops, jobs):
            for x, y, w, rec in got:
                s, i = rec['work'], len(records[rec['work']])
                arrays[s]['X'][i], arrays[s]['Y'][i], arrays[s]['W'][i] = x, y, w
                records[s].append(rec)
    for s in arrays:
        for a in arrays[s].values():
            a.flush()
        (data / f'{s}-records.json').write_text(json.dumps(records[s]))
        y = arrays[s]['Y'][:len(records[s]), VIEW:-VIEW, VIEW:-VIEW]
        print(f'{s}: {len(records[s])} crops', dict(collections.Counter(r['kind'] for r in records[s])),
              'pixels camera/fixed/own', [int((y == c).sum()) for c in range(3)])


EPOCHS = {'mlp': 40, 'conv': 40}
BATCH = 64
EDGE = 5   # crop margin the loss leaves out: the conv head's reach (five 3x3 layers)
VIEW = 8   # crop margin the evaluation leaves out
LOCK, EVIDENCE = .125, .0625  # the zone locks at 1/8 (with confirmation) and takes 1/16 as evidence
# Dead zone candidates. The class-weighted loss inflates the probability of every class but own
# motion, so the dead zone sits near 0.6, not at the 1/64-1/16 first planned (contract 5).
DEAD = tuple(round(.01 * k, 2) for k in range(99))


def fixed_w(p, eps):
    """The pack's `.w` from the head's probability: the dead zone, then the rgba8 store."""
    return np.round(np.clip((p - eps) / (1 - eps), 0, 1) * 255) / 255


def metrics(w, y):
    """Per-pixel errors of a `.w` against the labels (0 camera, 1 fixed, 2 own motion, 255 ignored), at
    the thresholds the consumers use: a fixed pixel under the lock threshold is missed; an own-motion
    or camera pixel at the evidence threshold or above is a false mark; `nonzero` is the share of
    non-fixed pixels that light the zone's evidence at all."""
    fixed, own, cam = y == 1, y == 2, y == 0
    rate = lambda m, c: float((m & c).sum()) / max(int(c.sum()), 1)  # noqa: E731
    out = dict(miss_fixed=rate(w < LOCK, fixed), false_own=rate(w >= EVIDENCE, own),
               false_cam=rate(w >= EVIDENCE, cam), nonzero=rate(w > 0, own | cam),
               miss_fixed_half=rate(w < .5, fixed))
    out['err'] = out['miss_fixed'] + out['false_own'] + out['false_cam']
    return out


def _nets(torch):
    """The MLP on FEATURES and the conv head it is judged against, on INPUTS (its own reach)."""
    nn = torch.nn
    mlp = nn.Sequential(nn.Conv2d(len(FEATURES), 16, 1), nn.ReLU(), nn.Conv2d(16, 16, 1), nn.ReLU(),
                        nn.Conv2d(16, 1, 1))
    layers = [nn.Conv2d(len(INPUTS), 16, 3, padding=1), nn.ReLU()]
    for _ in range(4):
        layers += [nn.Conv2d(16, 16, 3, padding=1), nn.ReLU()]
    return {'mlp': mlp, 'conv': nn.Sequential(*layers, nn.Conv2d(16, 1, 1))}


def _net_in(torch, name, x, st):
    """A batch of crops (n, h, w, 10) as the input of head `name`, normalised."""
    x = x.float().permute(0, 3, 1, 2)
    if name == 'mlp':
        return (_pooled_torch(torch, x) - st['mu'].view(1, -1, 1, 1)) / st['sd'].view(1, -1, 1, 1)
    n = len(INPUTS)
    return (x - st['mu'][:n].view(1, -1, 1, 1)) / st['sd'][:n].view(1, -1, 1, 1)


def _operating_point(torch, p, y, rule):
    """The smallest dead zone whose false marks on own motion and on camera stay within the hand
    rule's: the fewest missed fixed pixels at the rule's false-mark rates (DEAD[-1] if none)."""
    fixed, own, cam = y == 1, y == 2, y == 0
    for e in DEAD:
        w = torch.round(torch.clamp((p - e) / (1 - e), 0, 1) * 255) / 255
        if (((w >= EVIDENCE) & own).sum().item() <= rule['false_own'] * own.sum().item()
                and ((w >= EVIDENCE) & cam).sum().item() <= rule['false_cam'] * cam.sum().item()):
            return e
    return DEAD[-1]


def crop_arrays(data, split):
    """Extraction preallocates four crops per pair, including pairs CamFlow skipped."""
    n = len(json.loads((data / f'{split}-records.json').read_text()))
    arrays = tuple(np.load(data / f'{split}-{k}.npy', mmap_mode='r')[:n] for k in 'XYW')
    if not n or any(len(a) != n for a in arrays):
        raise ValueError(f'{split}: missing or incomplete crops for {n} records')
    return arrays


def _load(data, split, torch, dev):
    out = []
    for k, a in zip('XYW', crop_arrays(data, split)):
        t = torch.empty(a.shape, dtype=torch.float16 if k == 'X' else torch.uint8, device=dev)
        for i in range(0, len(a), 512):
            t[i:i + 512] = torch.from_numpy(np.array(a[i:i + 512])).to(dev)
        out.append(t)
    return out


def train(out, seconds):
    """Train the MLP and the conv head it is judged against, a slice of `seconds` at a time (the
    offscreen guard's budget): exit 10 while there is more to do, 0 once OUT/train/report.json holds
    the held-out comparison."""
    import torch
    import torch.nn.functional as F
    t_end = time.monotonic() + seconds
    run, dev = out / 'train', torch.device('cuda')
    run.mkdir(exist_ok=True)
    if (run / 'report.json').exists():
        return 0
    X, Y, _ = _load(out / 'data', 'train', torch, dev)
    path = run / 'state.pt'
    if path.exists():
        st = torch.load(path, map_location=dev)
    else:
        s = torch.cat([_pooled_torch(torch, X[i:i + 32].float().permute(0, 3, 1, 2))[:, :, ::2, ::2]
                       for i in range(0, len(X), 256)]).permute(0, 2, 3, 1).reshape(-1, len(FEATURES))
        lab = Y[:, EDGE:-EDGE, EDGE:-EDGE]
        freq = torch.stack([(lab == c).sum() for c in range(3)]).double()
        st = dict(mu=s.mean(0), sd=s.std(0).clamp_min(1e-3), cw=(freq.sum() / (3 * freq)).float(),
                  model=0, epoch=0, step=0, nets={}, opt=None)
    names, per = list(EPOCHS), len(X) // BATCH
    while st['model'] < len(names):
        name = names[st['model']]
        torch.manual_seed(st['model'])
        net = _nets(torch)[name].to(dev)
        if name in st['nets']:
            net.load_state_dict(st['nets'][name])
        opt = torch.optim.AdamW(net.parameters(), lr=3e-3, weight_decay=1e-4)
        if st['opt'] is not None:
            opt.load_state_dict(st['opt'])
        total = EPOCHS[name] * per
        while st['epoch'] < EPOCHS[name]:
            g = torch.Generator().manual_seed(1000 * st['model'] + st['epoch'])
            perm = torch.randperm(len(X), generator=g).to(dev)
            while st['step'] < per:
                i = st['epoch'] * per + st['step']
                for group in opt.param_groups:
                    group['lr'] = 3e-3 * (.01 + .99 * .5 * (1 + math.cos(math.pi * i / total)))
                idx = perm[st['step'] * BATCH:(st['step'] + 1) * BATCH]
                x = _net_in(torch, name, X[idx], st)
                y = Y[idx][:, EDGE:-EDGE, EDGE:-EDGE].long()
                z = net(x)[:, 0, EDGE:-EDGE, EDGE:-EDGE]
                keep = y != 255
                bce = F.binary_cross_entropy_with_logits(z, (y == 1).float(), reduction='none')
                loss = (bce * st['cw'][y.clamp_max(2)] * keep).sum() / keep.sum().clamp_min(1)
                opt.zero_grad(set_to_none=True)
                loss.backward()
                opt.step()
                st['step'] += 1
                if time.monotonic() > t_end:
                    st['nets'][name], st['opt'] = net.state_dict(), opt.state_dict()
                    torch.save(st, path)
                    print(f'{name} epoch {st["epoch"]} step {st["step"]}/{per} loss {loss.item():.4f}')
                    return 10
            st['step'], st['epoch'] = 0, st['epoch'] + 1
        st['nets'][name], st['opt'], st['epoch'], st['model'] = net.state_dict(), None, 0, st['model'] + 1
        torch.save(st, path)
    if time.monotonic() > t_end - 20:  # the evaluation gets a slice of its own
        return 10
    del X, Y
    Xv, Yv, Wv = _load(out / 'data', 'val', torch, dev)
    recs = json.loads((out / 'data' / 'val-records.json').read_text())
    inner = (slice(None), slice(VIEW, -VIEW), slice(VIEW, -VIEW))
    y = Yv[inner].cpu().numpy()
    rule_w = Wv[inner].cpu().numpy() / 255
    report = dict(val_crops=len(Xv), rule=metrics(rule_w, y), models={}, eps={})
    probs = {}
    with torch.no_grad():
        for name, net in _nets(torch).items():
            net.load_state_dict(st['nets'][name])
            net.to(dev).eval()
            p = torch.cat([torch.sigmoid(net(_net_in(torch, name, Xv[i:i + 128], st)))[:, 0]
                           for i in range(0, len(Xv), 128)])[inner]
            report['eps'][name] = _operating_point(torch, p, Yv[inner], report['rule'])
            probs[name] = p.cpu().numpy()
            report['models'][name] = metrics(fixed_w(probs[name], report['eps'][name]), y)
    mlp, conv, rule = report['models']['mlp'], report['models']['conv'], report['rule']
    report['keep_mlp'] = mlp['err'] <= 1.1 * conv['err']
    report['mlp_beats_rule'] = (mlp['miss_fixed'] < rule['miss_fixed'] and mlp['false_own'] <= rule['false_own']
                                and mlp['false_cam'] <= rule['false_cam'])
    by = collections.defaultdict(list)
    for i, r in enumerate(recs):
        by[r['sample']].append(i)
    report['by_sample'] = {k: dict(rule=metrics(rule_w[v], y[v]),
                                   mlp=metrics(fixed_w(probs['mlp'][v], report['eps']['mlp']), y[v]))
                           for k, v in sorted(by.items())}
    (run / 'report.json').write_text(json.dumps(report, indent=1))
    for k, m in (('rule', rule), ('mlp', mlp), ('conv', conv)):
        print(f'{k:5} miss_fixed {m["miss_fixed"]:.4f} false_own {m["false_own"]:.4f} false_cam {m["false_cam"]:.4f} '
              f'nonzero {m["nonzero"]:.4f} err {m["err"]:.4f}')
    print('eps', report['eps'], 'keep_mlp', report['keep_mlp'], 'mlp_beats_rule', report['mlp_beats_rule'])
    return 0


def read_rpvnn(path):
    """Header and tensors of a .rpvnn file with numpy alone (lab/nn/FORMAT.md)."""
    data = Path(path).read_bytes()
    assert data[:8] == b'RPVNN\0\x01\0', 'bad magic'
    size = int.from_bytes(data[8:12], 'little')
    header = json.loads(data[12:12 + size])
    return header, {t['name']: np.frombuffer(data, '<f4', t['len'] // 4, t['offset']).reshape(t['shape'])
                    for t in header['tensors']}


def run_head(header, tensors, x):
    """The exported head (1x1 convolutions and relu) on FEATURES (..., 28): its logits (...)."""
    acts = {header['inputs'][0]: x.astype(np.float32)}
    for op in header['ops']:
        a = acts[op['in'][0]]
        if op['op'] == 'Conv2d':
            assert op['k'] == 1 and op['groups'] == 1, op
            acts[op['out']] = a @ tensors[op['weight']][:, :, 0, 0].T + tensors[op['bias']]
        else:
            assert op['op'] == 'Act' and op['kind'] == 'relu', op
            acts[op['out']] = np.maximum(a, 0)
    return acts[header['outputs'][0]][..., 0]


HERE = Path(__file__).resolve().parent
MODEL, VECTORS = HERE / 'bundle' / 'cam_fixed.rpvnn', HERE / 'vectors' / 'cam_fixed.npz'


def export_paths(run, report):
    """A losing head can be replayed in the lab, but must not replace bundled weights."""
    if report['keep_mlp'] and report['mlp_beats_rule']:
        return MODEL, VECTORS
    return run / MODEL.name, run / VECTORS.name


def export(out):
    """bundle/cam_fixed.rpvnn from the trained MLP, its input normalisation folded into the first
    layer, and vectors/cam_fixed.npz: held-out inputs with the trained network's logits."""
    import torch
    sys.path.insert(0, str(HERE.parent))
    import rpvnn
    st = torch.load(out / 'train' / 'state.pt', map_location='cpu')
    sd = {k: v.double().numpy() for k, v in st['nets']['mlp'].items()}
    mu, dev = st['mu'].double().cpu().numpy(), st['sd'].double().cpu().numpy()
    tensors = {'l1.w': sd['0.weight'] / dev[None, :, None, None],
               'l1.b': sd['0.bias'] - sd['0.weight'][:, :, 0, 0] @ (mu / dev),
               'l2.w': sd['2.weight'], 'l2.b': sd['2.bias'], 'l3.w': sd['4.weight'], 'l3.b': sd['4.bias']}
    conv = lambda n, cin, cout, x: dict(op='Conv2d', cin=cin, cout=cout, k=1, stride=1, pad=0, dilation=1,  # noqa: E731
                                        groups=1, weight=n + '.w', bias=n + '.b', out=n, **{'in': [x]})
    report = json.loads((out / 'train' / 'report.json').read_text())
    model, vectors = export_paths(out / 'train', report)
    eps = report['eps']['mlp']
    ops = [conv('l1', len(FEATURES), 16, 'input'), {'op': 'Act', 'in': ['l1'], 'out': 'l1.a', 'kind': 'relu'},
           conv('l2', 16, 16, 'l1.a'), {'op': 'Act', 'in': ['l2'], 'out': 'l2.a', 'kind': 'relu'},
           conv('l3', 16, 1, 'l2.a')]
    manifest = hashlib.sha256((out / 'data' / 'train-records.json').read_bytes()).hexdigest()
    # dead_zone: the pack's `.w` is clamp((sigmoid(logit) - dead_zone) / (1 - dead_zone), 0, 1).
    sha = rpvnn.write(model, ops, tensors, ['input'], ['l3'], 1, manifest, crop_to_scale=False,
                      input_channels=len(FEATURES), extra={'domain': rpvnn.PART, 'input_form': 'float',
                                                           'dead_zone': eps, 'features': list(FEATURES)})
    # Vectors: held-out pixels of every class, the trained (unfolded) network's logits for them.
    vx, vy, _ = crop_arrays(out / 'data', 'val')
    x, y = with_pooled(vx[:300].astype(np.float32)), vy[:300]
    rng, rows = np.random.default_rng(5), []
    for c in (0, 1, 2):
        n, yy, xx = np.nonzero(np.asarray(y[:, VIEW:-VIEW, VIEW:-VIEW]) == c)
        k = rng.choice(len(n), min(128, len(n)), replace=False)
        rows.append(x[n[k], yy[k] + VIEW, xx[k] + VIEW])
    xs = np.concatenate(rows)
    net = _nets(torch)['mlp']
    net.load_state_dict(st['nets']['mlp'])
    with torch.no_grad():
        z = net(((torch.from_numpy(xs) - st['mu'].cpu()) / st['sd'].cpu())[:, :, None, None])[:, 0, 0, 0].numpy()
    header, t = read_rpvnn(model)
    assert np.abs(run_head(header, t, xs) - z).max() < 1e-4, 'folded file differs from the trained network'
    np.savez(vectors, x=xs, logits=z)
    print(f'{model} sha256 {sha}, {model.stat().st_size} bytes, dead zone {eps}; {len(xs)} vectors')


if __name__ == '__main__':
    cmds = {'parity': 4, 'build': 4, 'extract': 4, 'train': 4, 'export': 3}
    if len(sys.argv) < 2 or cmds.get(sys.argv[1]) != len(sys.argv):
        sys.exit(__doc__)
    cmd, args = sys.argv[1], [Path(a) for a in sys.argv[2:]]
    if cmd == 'parity':
        sys.exit(0 if parity(*args) >= .999 else 1)
    if cmd == 'build':
        build(*args)
    elif cmd == 'extract':
        extract(*args)
    elif cmd == 'train':
        sys.exit(train(args[0], float(sys.argv[3])))
    else:
        export(args[0])
