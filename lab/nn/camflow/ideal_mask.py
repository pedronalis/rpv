#!/usr/bin/env python3
"""Ideal-mask experiment for CamFlow's fixed-stroke decision (docs/plans/2026-12-19-camflow-decisao.md,
etapa 2): before training, check that a perfect `.w` saves what the hand rule loses once it goes
through the real zone and synthesis, and what the same mask is worth capped by the rule's `ev_max`.

Cases: the Codex's 4 px stroke (changing.py) whose 225 pixels turn into 225+j over a checkerboard
moving 10 px a picture, and the .hack hand's six complaint pairs as the negative control (mask 0:
the fingers move, nothing on them is fixed).

  python3 lab/nn/camflow/ideal_mask.py build OUT     # frames and the probe's pair list
  <offscreen guard> camflow_mask_probe OUT/pairs.txt OUT/probe          # the rule alone
  python3 lab/nn/camflow/ideal_mask.py masks OUT     # ideal, ceiling and zero masks for the CamFlow pairs
  <offscreen guard> camflow_mask_probe OUT/pairs.txt OUT/probe OUT/masks/ideal OUT/masks/ceiling OUT/masks/zero
  python3 lab/nn/camflow/ideal_mask.py score OUT     # stroke values, zone, finger outlines, mirror parity
"""
import csv
import importlib.util
import json
import sys
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[3]
SRC = Path('/home/pedro/dev/worktrees/rpv-reproducao-1712/target/camproof-edges-1812/input/h')
W, H = 710, 480
STROKE_TS = (123415000000, 123457000000, 123498000000)
JS = (0, 1, 4, 5, 6, 7, 8, 9, 10)
ROW, X0 = 390, 510  # the stroke: row 390, columns 510-513
HAND_MUST = (123332000000, 123457000000, 123540000000, 123582000000, 123624000000, 123665000000)
HAND_ROI = (293, 463, 70, 395)
FRACTIONS = (1024, 2048, 3072)
SETS = ('rule', 'ideal', 'ceiling', 'zero', 'ones')
# The Codex's stroke (alternating 235/225, after a previous pair), the same stroke without a previous
# pair (the zone has no history: no changing-pose path) and a uniform 225 stroke after a previous pair
# (a run along it varies by j alone): the last two separate the zone's two conditions on a redraw.
CASES = (('vhshort', 'prevshort', 100, 'alternating 235/225 after a previous pair (changing.py)'),
         ('solo', None, 100, 'the same pictures with no previous pair'),
         ('even', 'evenprev', 1000, 'uniform 225 after a previous pair'))


def regression():
    spec = importlib.util.spec_from_file_location('camflow_regression', ROOT / 'scripts/camflow-regression.py')
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def planes(raw):
    cw, ch = (W + 1) // 2, (H + 1) // 2
    assert raw.size == W * H + 2 * cw * ch, raw.size
    return (raw[:W * H].reshape(H, W), raw[W * H:W * H + cw * ch].reshape(ch, cw),
            raw[W * H + cw * ch:].reshape(ch, cw))


def stroke_frame(j, i, even=False):
    """changing.py: the checkerboard moves 10 px a picture; the stroke appears at i = 1 and its 225
    pixels turn into 225 + j at i = 2. `even`: all four stroke pixels are 225, then 225 + j."""
    raw = np.fromfile(SRC / str(STROKE_TS[i]), 'u1')
    y = planes(raw)[0]
    y[309:409, 487:587] = 173 + 20 * (((np.arange(487, 587) - 10 * i) // 10) & 1)
    if i > 0:
        y[ROW, X0:X0 + 4:2] = 225 + (j if i > 1 else 0) if even else 235
        y[ROW, X0 + 1:X0 + 4:2] = 225 + (j if i > 1 else 0)
    return raw


def hand_frames():
    names = sorted(int(p.name) for p in SRC.iterdir() if p.name.isdigit())
    return [n for n in names if 123206000000 <= n <= 123790000000]


def build(out):
    frames = out / 'frames'
    frames.mkdir(parents=True, exist_ok=True)
    lines = []
    for j in JS:
        for i in range(3):
            stroke_frame(j, i).tofile(frames / str(100 + 10 * j + i))
            stroke_frame(j, i, even=True).tofile(frames / str(1000 + 10 * j + i))
        for tag, prev, base, _ in CASES:
            if prev:  # the probe chains a pair whose a is the previous pair's b
                lines += [f'{prev}{j} {W} {H} {frames} {base + 10 * j} {base + 10 * j + 1}',
                          f'{tag}{j} {W} {H} {frames} {base + 10 * j + 1} {base + 10 * j + 2}']
    hand = hand_frames()
    assert set(HAND_MUST) <= set(hand), 'hand frames missing'
    lines += [f'hand{a // 1_000_000} {W} {H} {SRC} {a} {b}' for a, b in zip(hand, hand[1:])]
    # After the hand chain and one apart from each other, so none follows its own previous pair.
    lines += [f'solo{j} {W} {H} {frames} {101 + 10 * j} {102 + 10 * j}' for j in JS]
    (out / 'pairs.txt').write_text('\n'.join(lines) + '\n')
    print(f'{len(lines)} pairs in {out / "pairs.txt"}')


def read_list(out):
    rows = {}
    for line in (out / 'pairs.txt').read_text().splitlines():
        tag, w, h, d, a, b = line.split()
        rows[tag] = (Path(d) / a, Path(d) / b)
    return rows


def picture(path):
    """colour_yuv_wgsl at cam_scale 1, BT.709 limited range as the probe tags every source: the
    rgba8unorm pic_out, rgb and its 0.25/0.5/0.25 luma, in [0, 1]."""
    y, u, v = planes(np.fromfile(path, 'u1'))
    up = lambda c: np.repeat(np.repeat(c, 2, 0), 2, 1)[:H, :W].astype(np.float32)  # noqa: E731
    yy, cb, cr = (y.astype(np.float32) - 16) / 219, (up(u) - 128) / 224, (up(v) - 128) / 224
    rgb = np.clip(np.stack([yy + 1.5748 * cr, yy - .187324 * cb - .468124 * cr, yy + 1.8556 * cb], -1), 0, 1)
    luma = rgb @ np.array([.25, .5, .25], np.float32)
    return np.round(rgb * 255) / 255, np.round(luma * 255) / 255


def bilinear(img, x, y):
    x, y = np.clip(x, 0, W - 1), np.clip(y, 0, H - 1)
    x0, y0 = np.floor(x).astype(int), np.floor(y).astype(int)
    x1, y1 = np.minimum(x0 + 1, W - 1), np.minimum(y0 + 1, H - 1)
    fx, fy = (x - x0)[..., None], (y - y0)[..., None]
    return (img[y0, x0] * (1 - fx) + img[y0, x1] * fx) * (1 - fy) + (img[y1, x0] * (1 - fx) + img[y1, x1] * fx) * fy


def pack_rule(pa, pb, cam=None):
    """pack_meta_wgsl's fixed stroke (`.w`) and its ev_max, at cam_scale 1. The shader loads its tile
    with clamped coordinates and computes ev one pixel past the picture: pad the inputs by 4."""
    r = 4
    pad = lambda m: np.pad(m, [(r, r), (r, r)] + [(0, 0)] * (m.ndim - 2), mode='edge')  # noqa: E731
    ra, la, rb, lb = pad(pa[0]), pad(pa[1]), pad(pb[0]), pad(pb[1])
    still = np.clip((.028 - np.abs(ra - rb).max(-1)) / .014, 0, 1)
    win = lambda m, dy, dx: m[3 + dy:H + 5 + dy, 3 + dx:W + 5 + dx]  # noqa: E731  (picture rows -1..H)
    cnt = sum((win(still, dy, dx) > .2142857).astype(np.float32) for dy in (-1, 0, 1) for dx in (-1, 0, 1))
    conn = np.clip((cnt - 2.5) / 1.5, 0, 1)
    ridge = lambda m, dy, dx: win(m, 0, 0) - .5 * (win(m, -dy, -dx) + win(m, dy, dx))  # noqa: E731
    va, vb, ha, hb = ridge(la, 3, 0), ridge(lb, 3, 0), ridge(la, 0, 3), ridge(lb, 0, 3)
    sv = np.where(va * vb > 0, np.minimum(np.abs(va), np.abs(vb)), 0)
    sh = np.where(ha * hb > 0, np.minimum(np.abs(ha), np.abs(hb)), 0)
    ev = win(still, 0, 0) * conn * np.clip((np.maximum(sv, sh) - .08) / .05, 0, 1)
    ev_max = np.max([ev[1 + dy:H + 1 + dy, 1 + dx:W + 1 + dx] for dy in (-1, 0, 1) for dx in (-1, 0, 1)], 0)
    still_c = still[r:r + H, r:r + W]
    fixed = ev_max * still_c
    if cam is not None:
        a0, b0 = pa[0], pb[0]
        yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
        inside = lambda x, y: (x >= 0) & (y >= 0) & (x <= W - 1) & (y <= H - 1)  # noqa: E731
        fx, fy, bx, by = xx + cam[0], yy + cam[1], xx - cam[0], yy - cam[1]
        e_fwd = np.where(inside(fx, fy), np.abs(a0 - bilinear(b0, fx, fy)).max(-1), 0)
        e_bwd = np.where(inside(bx, by), np.abs(b0 - bilinear(a0, bx, by)).max(-1), 0)
        e_move = np.maximum(e_fwd, e_bwd)
        still_rel = np.clip((.25 * e_move - np.abs(a0 - b0).max(-1)) / (.125 * e_move + 1e-6), 0, 1)
        moved = ev_max * np.maximum(still_c, still_rel) * np.clip((e_move - .030) / .030, 0, 1)
        fixed = np.where(ev_max > 1e-3, moved, fixed)
    return fixed, ev_max


def probe_rows(out, which='rule'):
    with open(out / 'probe' / which / 'pairs.csv') as f:
        return {r['tag']: r for r in csv.DictReader(f)}


def masks(out):
    rows, pairs = probe_rows(out), read_list(out)
    ran = [t for t, r in rows.items() if r['camflow'] == '1']
    for s in SETS[1:]:
        (out / 'masks' / s).mkdir(parents=True, exist_ok=True)
    skipped = sorted(set(pairs) - set(ran))
    for tag in ran:
        ideal = np.zeros((H, W), np.float32)
        if tag.rstrip('0123456789') in {c[0] for c in CASES}:
            ideal[ROW, X0:X0 + 4] = 1
        _, ev_max = pack_rule(picture(pairs[tag][0]), picture(pairs[tag][1]))
        sets = [('ideal', ideal), ('ceiling', np.minimum(ideal, ev_max)), ('zero', np.zeros_like(ideal))]
        if tag.startswith('hand'):  # sensitivity of the negative control: every finger marked fixed
            sets.append(('ones', np.ones_like(ideal)))
        for s, m in sets:
            np.round(m * 255).astype('u1').tofile(out / 'masks' / s / f'{tag}.w')
    print(f'masks for {len(ran)} CamFlow pairs; the rule decides alone on {skipped or "none"}')


def luma_file(path):
    return np.fromfile(path, 'u1').reshape(H, W).astype(np.float32)


def score(out):
    cr = regression()
    pairs, rows = read_list(out), probe_rows(out)
    report = {'stroke': {}, 'hand': {}, 'parity': {}}
    zw = (W + 1) // 2
    for case, _, _, what in CASES:
        print(f'\n{case}: {what}; row 390, columns 510-513')
        print('set      j  25%                  50%                  75%                  kept  .w on the stroke     zone (halo gate release rigid) at x 510 | 512')
        for s in SETS[:-1]:
            d = out / 'probe' / s
            for j in JS:
                tag = f'{case}{j}'
                if not (d / f'{tag}-2048.y').exists():
                    continue
                vals = [luma_file(d / f'{tag}-{q}.y')[ROW, X0:X0 + 4].astype(int).tolist() for q in FRACTIONS]
                kept = min(min(v) for v in vals) >= 210
                meta = np.fromfile(d / f'{tag}.meta', 'u1').reshape(H, W, 4)[ROW, X0:X0 + 4, 3].tolist()
                zone = np.fromfile(d / f'{tag}.zone', 'u1').reshape(-1, zw, 4)
                zt = [zone[ROW // 2, x // 2].tolist() for x in (X0, X0 + 2)]
                report['stroke'][f'{s}/{tag}'] = {'values': vals, 'kept': kept, 'w': meta, 'zone': zt}
                print(f'{s:8} {j:2} ' + ' '.join(f'{str(v):20}' for v in vals) + f' {"yes" if kept else "NO ":4}  {str(meta):20} {zt[0]} | {zt[1]}')
    print('\nhand, six complaint pairs, ROI rows 293-463 columns 70-395: outline pixels > 40 off (25+50+75%, 50% alone)')
    for s in SETS:
        d = out / 'probe' / s
        total = mid = 0
        found = 0
        for a in HAND_MUST:
            tag = f'hand{a // 1_000_000}'
            if not (d / f'{tag}-2048.y').exists():
                continue
            found += 1
            A, B = (planes(np.fromfile(f, 'u1'))[0].astype(np.float32) for f in pairs[tag])
            g = (float(rows[tag]['gx']), float(rows[tag]['gy']))
            for q in FRACTIONS:
                n = cr.outline_count(A, B, luma_file(d / f'{tag}-{q}.y'), q / 4096, g, (0., 0.), HAND_ROI)
                total += n
                mid += n if q == 2048 else 0
        report['hand'][s] = {'pairs': found, 'bad': total, 'bad_mid': mid}
        print(f'{s:8} pairs {found}  bad {total:6}  bad_mid {mid:6}')
    print('\nmirror of the hand rule against the GPU .w (rule set, 8-bit codes)')
    diffs, per_pair = [], []
    for tag, r in rows.items():
        if r['camflow'] != '1' or r['verdict'] != 'Motion':
            continue
        gpu = np.fromfile(out / 'probe' / 'rule' / f'{tag}.meta', 'u1').reshape(H, W, 4)[..., 3].astype(int)
        fixed, _ = pack_rule(picture(pairs[tag][0]), picture(pairs[tag][1]), (float(r['gx']), float(r['gy'])))
        d = np.abs(np.round(fixed * 255).astype(int) - gpu)[2:-2, 2:-2]
        diffs.append(d)
        y, x = np.unravel_index(d.argmax(), d.shape)
        per_pair.append((int((d > 5).sum()), tag, int(d.max()), (int(y) + 2, int(x) + 2)))
    if diffs:
        dd = np.concatenate([x.ravel() for x in diffs])
        report['parity'] = {'pairs': len(diffs), 'max': int(dd.max()), 'mean': float(dd.mean()),
                            'over_5_codes': float((dd > 5).mean()), 'worst': sorted(per_pair)[::-1][:8]}
        print(f"{len(diffs)} pairs: max {dd.max()} codes, mean {dd.mean():.3f}, over 5 codes (0.02) {100 * (dd > 5).mean():.4f}%")
        for n, tag, m, at in sorted(per_pair)[::-1][:8]:
            print(f'  {tag:14} {n:5} texels over 5 codes, max {m:3} at row {at[0]} column {at[1]}')
    (out / 'report.json').write_text(json.dumps(report, indent=1))
    ok = lambda s, tag: bool(report['stroke'].get(f'{s}/{tag}', {}).get('kept'))  # noqa: E731
    bad = lambda s: report['hand'].get(s, {}).get('bad')  # noqa: E731
    print(f"\nideal mask keeps 225->229 and 225->230: {ok('ideal', 'vhshort4')}, {ok('ideal', 'vhshort5')}; "
          f"ceiling (capped by ev_max): {ok('ceiling', 'vhshort4')}, {ok('ceiling', 'vhshort5')}")
    print(f"without a previous pair, ideal: {ok('ideal', 'solo4')}, {ok('ideal', 'solo5')}; "
          f"uniform stroke, ideal: " + ', '.join(f"j={j} {ok('ideal', f'even{j}')}" for j in JS))
    print(f"fingers: rule {bad('rule')}, ideal (mask 0) {bad('ideal')}, every finger fixed {bad('ones')}")


if __name__ == '__main__':
    if len(sys.argv) != 3 or sys.argv[1] not in ('build', 'masks', 'score'):
        sys.exit(__doc__)
    {'build': build, 'masks': masks, 'score': score}[sys.argv[1]](Path(sys.argv[2]))
