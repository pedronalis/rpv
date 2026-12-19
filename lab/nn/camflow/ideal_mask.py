#!/usr/bin/env python3
"""Ideal-mask experiment for CamFlow's fixed-stroke decision (docs/plans/2026-12-19-camflow-decisao.md,
etapa 2): before training, check that a perfect `.w` saves what the hand rule loses once it goes
through the real zone and synthesis, and what the same mask is worth capped by the rule's `ev_max`.

Cases: the Codex's 4 px stroke (changing.py) whose 225 pixels turn into 225+j over a checkerboard
moving 10 px a picture, and the .hack hand's seven complaint pairs as the negative control (mask 0:
the fingers move, nothing on them is fixed).

  python3 lab/nn/camflow/ideal_mask.py build OUT     # frames and the probe's pair list
  <offscreen guard> camflow_mask_probe OUT/pairs.txt OUT/probe          # the rule alone
  python3 lab/nn/camflow/ideal_mask.py masks OUT     # ideal, ceiling and zero masks for the CamFlow pairs
  <offscreen guard> camflow_mask_probe OUT/pairs.txt OUT/probe OUT/masks/ideal OUT/masks/ceiling OUT/masks/zero
  python3 lab/nn/camflow/ideal_mask.py score OUT     # stroke values, zone, finger outlines, mirror parity

Replay a checkpoint before any integration in the player (OUT already has the rule pass):
  python3.14 lab/nn/camflow/ideal_mask.py predict OUT TRAIN          # TRAIN has state.pt, report.json
  <offscreen guard> camflow_mask_probe OUT/pairs.txt OUT/probe --learned OUT/masks/ideal OUT/masks/zero OUT/masks/mlp OUT/masks/conv
  python3 lab/nn/camflow/ideal_mask.py runs OUT    # probe masks/runs and masks/runs-mlp the same way
  python3 lab/nn/camflow/ideal_mask.py check OUT ideal mlp conv      # nonzero on lost stroke or finger damage
"""
import csv
import importlib.util
import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixed_head  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]
SRC = Path('/home/pedro/dev/worktrees/rpv-reproducao-1712/target/camproof-edges-1812/input/h')
W, H = 710, 480
STROKE_TS = (123415000000, 123457000000, 123498000000)
JS = (0, 1, 4, 5, 6, 7, 8, 9, 10)
ROW, X0 = 390, 510  # the stroke: row 390, columns 510-513
HAND_MUST = (123290000000, 123332000000, 123457000000, 123540000000, 123582000000, 123624000000, 123665000000)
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
    return fixed_head.planes(raw, W, H)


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


def read_list(out, shifts=None):
    rows = {}
    for line in (out / 'pairs.txt').read_text().splitlines():
        tag, w, h, d, a, b, *offsets = line.split()
        if len(offsets) not in (0, 6):
            raise ValueError(f'{tag}: expected zero or three pairs of offsets')
        if shifts is not None:
            xy = list(map(float, offsets)) if offsets else [0.] * 6
            shifts[tag] = dict(zip(FRACTIONS, zip(xy[::2], xy[1::2])))
        rows[tag] = (Path(d) / a, Path(d) / b)
    return rows


def picture(path):
    return fixed_head.picture(*planes(np.fromfile(path, 'u1')))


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
        ev_max = fixed_head.pack(picture(pairs[tag][0]), picture(pairs[tag][1]))['ev_max']
        sets = [('ideal', ideal), ('ceiling', np.minimum(ideal, ev_max)), ('zero', np.zeros_like(ideal))]
        if tag.startswith('hand'):  # sensitivity of the negative control: every finger marked fixed
            sets.append(('ones', np.ones_like(ideal)))
        for s, m in sets:
            np.round(m * 255).astype('u1').tofile(out / 'masks' / s / f'{tag}.w')
    print(f'masks for {len(ran)} CamFlow pairs; the rule decides alone on {skipped or "none"}')


def luma_file(path):
    return np.fromfile(path, 'u1').reshape(H, W).astype(np.float32)


def stationary_runs(a, b, cam, confidence):
    """Diagnostic only: require a stationary run on a moving backdrop. Reuse the pack's
    ridge distance and the zone's luma contrasts. No sample may wrap across the picture."""
    dx, dy = np.rint(cam).astype(int)
    f = a - np.roll(b, (-dy, -dx), (0, 1))
    r = b - np.roll(a, (dy, dx), (0, 1))
    both = np.maximum(np.minimum(f, r), np.minimum(-f, -r))
    y, x = np.ogrid[:a.shape[0], :a.shape[1]]
    inside = ((np.minimum(x, a.shape[1] - 1 - x) >= abs(dx) + 3) &
              (np.minimum(y, a.shape[0] - 1 - y) >= abs(dy) + 3))
    candidate = inside & (np.abs(a - b) < 12) & (both > 20) & (confidence >= fixed_head.LOCK)
    out = np.zeros_like(candidate)
    for sy, sx in ((0, 1), (1, 0), (1, 1), (1, -1)):
        lo, hi = np.full_like(a, 255.), np.full_like(a, -255.)
        fits = candidate.copy()
        for side in (-3, 3):
            at = (side * sx, -side * sy)
            for image, error in ((a, f), (b, r)):
                diff = image - np.roll(image, at, (0, 1))
                lo, hi = np.minimum(lo, diff), np.maximum(hi, diff)
                fits &= np.abs(np.roll(error, at, (0, 1))) < 12
        fits &= (lo > 12) | (hi < -12)
        mid = fits & np.roll(fits, (sy, sx), (0, 1)) & np.roll(fits, (-sy, -sx), (0, 1))
        out |= mid | np.roll(mid, (sy, sx), (0, 1)) | np.roll(mid, (-sy, -sx), (0, 1))
    return out


def runs(out):
    """Ablation: compare the same spatial test with the MLP and without a classifier."""
    pairs = read_list(out)
    for name in ('runs', 'runs-mlp'):
        (out / 'masks' / name).mkdir(parents=True, exist_ok=True)
    for tag, row in probe_rows(out).items():
        if row['camflow'] != '1' or row['verdict'] != 'Motion':
            continue
        a, b = (planes(np.fromfile(file, 'u1'))[0].astype(np.float32) for file in pairs[tag])
        cam = float(row['gx']), float(row['gy'])
        net = np.fromfile(out / 'masks/mlp' / f'{tag}.w', 'u1').reshape(a.shape) / 255
        for name, weights in (('runs', 1.), ('runs-mlp', net)):
            keep = stationary_runs(a, b, cam, weights)
            (keep.astype('u1') * 255).tofile(out / 'masks' / name / f'{tag}.w')


def predict(out, train):
    """Replay the unmodified heads on full probe pictures, never on their labels."""
    import torch
    state = torch.load(train / 'state.pt', map_location='cpu', weights_only=True)
    eps = json.loads((train / 'report.json').read_text())['eps']
    nets = fixed_head._nets(torch)
    for name, net in nets.items():
        net.load_state_dict(state['nets'][name])
        net.eval()
        (out / 'masks' / name).mkdir(parents=True, exist_ok=True)
    pairs = read_list(out)
    with torch.no_grad():
        for tag, row in probe_rows(out).items():
            if row['camflow'] != '1' or row['verdict'] != 'Motion':
                continue
            cam = float(row['gx']), float(row['gy'])
            meta = np.fromfile(out / 'probe/rule' / f'{tag}.meta', 'u1').reshape(H, W, 4)
            x = torch.from_numpy(fixed_head.features(*(picture(p) for p in pairs[tag]), cam, meta))[None]
            for name, net in nets.items():
                p = net(fixed_head._net_in(torch, name, x, state))[0, 0].sigmoid().numpy()
                mask = fixed_head.fixed_w(p, eps[name]) if any(cam) else meta[..., 3] / 255
                np.round(mask * 255).astype('u1').tofile(out / 'masks' / name / f'{tag}.w')


def passed(report, name):
    """The same decision must keep a thin stroke and avoid pinning moving fingers."""
    hand = report['hand'][name]
    tags = ['vhshort4', 'vhshort5', *(f'even{j}' for j in JS)]
    return (hand['pairs'] == len(HAND_MUST) and hand['bad'] == 0 and
            all(report['stroke'].get(f'{name}/{tag}', {}).get('kept') for tag in tags))


def score(out, extra=()):
    cr = regression()
    shifts = {}
    pairs, rows = read_list(out, shifts), probe_rows(out)
    report = {'stroke': {}, 'hand': {}, 'parity': {}}
    for name in extra:
        actual = probe_rows(out, name)
        for tag, row in rows.items():
            if row['camflow'] == '1' and (actual.get(tag, {}).get('override') != '1' or
                                          actual[tag].get('learned') != '1'):
                raise ValueError(f'{name}/{tag}: missing learned override')
    zw = (W + 1) // 2
    for case, _, _, what in CASES:
        print(f'\n{case}: {what}; row 390, columns 510-513')
        print('set      j  25%                  50%                  75%                  kept  .w on the stroke     zone (halo gate release rigid) at x 510 | 512')
        for s in dict.fromkeys((*SETS[:-1], *extra)):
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
    print(f'\nhand, {len(HAND_MUST)} complaint pairs, ROI rows 293-463 columns 70-395: outline pixels > 40 off (25+50+75%, 50% alone)')
    for s in dict.fromkeys((*SETS, *extra)):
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
                n = cr.outline_count(A, B, luma_file(d / f'{tag}-{q}.y'), q / 4096, g, shifts[tag][q], HAND_ROI)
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
        fixed = fixed_head.pack(picture(pairs[tag][0]), picture(pairs[tag][1]), (float(r['gx']), float(r['gy'])))['fixed']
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
    return report


if __name__ == '__main__':
    if len(sys.argv) == 4 and sys.argv[1] == 'predict':
        predict(Path(sys.argv[2]), Path(sys.argv[3]))
        sys.exit(0)
    if len(sys.argv) >= 4 and sys.argv[1] == 'check':
        names = sys.argv[3:]
        result = score(Path(sys.argv[2]), names)
        failed = [name for name in names if not passed(result, name)]
        print(f'checked {names}, failed {failed}')
        sys.exit(int(bool(failed)))
    if len(sys.argv) != 3 or sys.argv[1] not in ('build', 'masks', 'runs', 'score'):
        sys.exit(__doc__)
    {'build': build, 'masks': masks, 'runs': runs, 'score': score}[sys.argv[1]](Path(sys.argv[2]))
