"""Self-test of scripts/camflow-regression.py: metrics on synthetic pictures, decisions, gates,
manifest, validation, and whole analyses over fake engine passes. No player, no GPU."""
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('camflow_regression', HERE / 'camflow-regression.py')
assert spec and spec.loader
cr = importlib.util.module_from_spec(spec)
sys.modules['camflow_regression'] = cr  # pool workers find the module by name
spec.loader.exec_module(cr)

W, H = 160, 120
MS = 1_000_000
T = [1_000_000_000 + round(i * 1e9 / 24) for i in range(8)]  # eight pictures, seven pairs
GOOD_LOG = ('rpv: interp camera->camera\nrpv: stats interp camera off=None preparing=false | '
            'image mode=original active=false restore=false\nrpv exit 0\n')


def texture(seed=1):
    rng = np.random.default_rng(seed)
    return ((rng.random((H // 8, W // 8)) > .5).repeat(8, 0).repeat(8, 1) * 200 + 20).astype(np.float32)


def pan(a, gx, gy=0.0):
    """b of a camera pan: content moves by (gx, gy) from a to b."""
    return cr.shift(a, -gx, -gy)


def credits_over_pan(g=6, bg_range=(20, 50)):
    """Static bright bars over a panning dark background: a, b, the good middle and the bar mask."""
    rng = np.random.default_rng(2)
    bg = rng.uniform(bg_range[0], bg_range[1], (H, W + 16)).astype(np.float32)
    text = np.zeros((H, W), bool)
    for x in range(50, 110, 10):
        text[40:60, x:x + 2] = True

    def frame(dx):
        f = bg[:, 8 + dx:8 + dx + W].copy()
        f[text] = 230
        return f
    return frame(0), frame(-g), frame(-g // 2), text, bg


class Metrics(unittest.TestCase):
    def test_shift_whole_and_half_pixels(self):
        m = np.arange(48, dtype=np.float32).reshape(6, 8)
        self.assertEqual(cr.shift(m, 1, 0)[2, 3], m[2, 4])
        self.assertEqual(cr.shift(m, 0, 1)[2, 3], m[3, 3])
        self.assertEqual(cr.shift(m, .5, 0)[2, 3], (m[2, 3] + m[2, 4]) / 2)
        self.assertEqual(cr.shift(m, -1.5, 0)[2, 3], (m[2, 1] + m[2, 2]) / 2)

    def test_clamped_shift_matches_inside_and_clamps_at_the_edge(self):
        m = np.arange(48, dtype=np.float32).reshape(6, 8)
        np.testing.assert_allclose(cr.shift_clamped(m, .5, 0)[1:5, 1:6], cr.shift(m, .5, 0)[1:5, 1:6])
        self.assertEqual(cr.shift_clamped(m, 3, 0)[2, 7], m[2, 7])
        self.assertEqual(cr.shift_clamped(m, -2.5, 0)[2, 0], m[2, 0])

    def test_rust_rounding_and_dilation(self):
        self.assertEqual([cr.rust_round(v) for v in (2.5, -2.5, 2.4, -0.4)], [3, -3, 2, 0])
        dot = np.zeros((9, 9), bool)
        dot[0, 4] = True
        grown = cr.dilate(dot, 2)
        self.assertEqual(int(grown.sum()), 3 * 5)  # clamped at the top edge, no wrap
        self.assertFalse(grown[-1].any())

    def test_outline_zero_on_a_true_pan_and_counts_a_held_picture(self):
        a = texture()
        b = pan(a, 8)
        for q in (1024, 2048, 3072):
            s = q / 4096
            self.assertEqual(cr.outline_count(a, b, pan(a, 8 * s), s, (8, 0), (0, 0)), 0)
        self.assertGreater(cr.outline_count(a, b, a, .5, (8, 0), (0, 0)), 500)
        self.assertEqual(cr.outline_count(a, b, a, .5, (8, 0), (0, 0), roi=[0, 4, 0, 4]), 0)

    def test_invented_counts_only_pixels_far_from_every_guess(self):
        a = texture()
        b = pan(a, 8)
        self.assertEqual(cr.invented_count(a, b, pan(a, 4), .5, (8, 0), (0, 0)), 0)
        self.assertEqual(cr.invented_count(a, b, a, .5, (8, 0), (0, 0)), 0)
        self.assertGreater(cr.invented_count(a, b, np.full_like(a, 128), .5, (8, 0), (0, 0)), 10000)

    def test_credits_roll_lost_and_flash(self):
        a = np.full((H, 64), 20, np.float32)
        a[30:36, 10:50] = a[70:76, 10:50] = 230
        b = np.roll(a, -6, 0)
        good = np.roll(a, -3, 0)
        counts = cr.credits_roll_counts(a, b, good, .5, (0, -6))
        self.assertEqual((counts['roll_lost'], counts['roll_flash']), (0, 0))
        self.assertEqual(counts['on'], 2 * 6 * 40)
        dark = cr.credits_roll_counts(a, b, np.full_like(a, 20), .5, (0, -6))
        self.assertEqual(dark['roll_lost'], counts['on'])
        self.assertGreater(cr.credits_roll_counts(a, b, np.full_like(a, 230), .5, (0, -6))['roll_flash'], 0)
        self.assertEqual(cr.credits_roll_counts(a, a, a, .5, (0, 0))['roll_lost'], 0)
        for g in ((2, -6), (0, -5.5), (0, 3)):
            self.assertIsNone(cr.credits_roll_counts(a, b, good, .5, g))

    def test_credits_static_text_over_a_pan(self):
        a, b, kept, text, bg = credits_over_pan(bg_range=(20, 80))
        lost = bg[:, 5:5 + W]
        roi = [30, 70, 40, 120]
        counts = cr.credits_static_counts(a, b, kept, (6, 0), roi)
        self.assertEqual(counts['eligible'], int(text.sum()))
        self.assertEqual((counts['less'], counts['severe']), (0, 0))
        broken = cr.credits_static_counts(a, b, lost, (6, 0), roi)
        self.assertEqual((broken['less'], broken['severe']), (int(text.sum()), int(text.sum())))
        self.assertIsNone(cr.credits_static_counts(a, b, kept, (60, 0), roi))

    def test_motion_counts_flash_stuck_flicker(self):
        a = texture()
        b = pan(a, 8)
        fixed = cr.Fixed(a, b, (8, 0), 'Motion')
        zero = {q: (0, 0) for q in cr.FRACTIONS}
        good = {q: pan(a, 8 * q / 4096) for q in cr.FRACTIONS}
        self.assertEqual(cr.motion_counts(fixed, good, zero), {'flash': 0, 'stuck': 0, 'stroke_lost': 0, 'flicker': 0})
        held = cr.motion_counts(fixed, {q: a for q in cr.FRACTIONS}, zero)
        self.assertGreater(held['stuck'], 300)
        self.assertEqual(held['flicker'], 0)  # stays with a all along: judder, not flicker
        lit = dict(good)
        lit[2048] = np.where(good[2048] < 100, 255.0, good[2048])
        self.assertGreater(cr.motion_counts(fixed, lit, zero)['flash'], 0)
        blink = {1024: a, 2048: good[2048], 3072: a}
        self.assertGreater(cr.motion_counts(fixed, blink, zero)['flicker'], 0)

    def test_stroke_lost_follows_the_reference_credits(self):
        a, b, kept, text, bg = credits_over_pan()
        fixed = cr.Fixed(a, b, (6, 0), 'Motion')
        self.assertEqual(fixed.credit_n, int(text.sum()))
        zero = {q: (0, 0) for q in cr.FRACTIONS}
        self.assertEqual(cr.motion_counts(fixed, {q: kept for q in cr.FRACTIONS}, zero)['stroke_lost'], 0)
        gone = bg[:, 5:5 + W]
        self.assertEqual(cr.motion_counts(fixed, {q: gone for q in cr.FRACTIONS}, zero)['stroke_lost'],
                         3 * int(text.sum()))
        self.assertEqual(cr.Fixed(a, b, (1, 0), 'Motion').credit_n, 0)  # under 2 px: no credits judged
        self.assertEqual(cr.Fixed(a, b, (6, 0), 'Cut').credit_n, 0)

    def test_credits_frame_port(self):
        a, b, kept, text, bg = credits_over_pan()
        fixed = cr.Fixed(a, b, (6, 0), 'Motion', frame=True)
        self.assertIsNone(cr.credits_frame_counts(fixed, {q: kept for q in cr.FRACTIONS}))  # under 2,000 px
        mids = {q: np.where(text, 230, bg[:, 8 - round(6 * q / 4096):8 - round(6 * q / 4096) + W])
                for q in cr.FRACTIONS}
        good = cr.credits_frame_counts(fixed, mids, credit_min=100)
        self.assertEqual((good['err'], good['pieces']), (0.0, 0))
        self.assertLess(good['stuck'], .05)
        smear = {q: np.maximum(m, np.roll(np.where(text, 230.0, 0.0), 3, 1)) for q, m in mids.items()}
        self.assertGreater(cr.credits_frame_counts(fixed, smear, credit_min=100)['pieces'], 50)
        held = cr.credits_frame_counts(fixed, {q: a for q in cr.FRACTIONS}, credit_min=100)
        self.assertGreater(held['stuck'], .5)
        summary = cr.frame_summary([good, held])
        self.assertEqual(summary['pairs'], 2)
        self.assertEqual(summary['stuck_median'], max(good['stuck'], held['stuck']))
        gates = cr.frame_gates(cr.frame_summary([good] * 5), cr.frame_summary([held] * 5))
        self.assertFalse(gates['stuck_median']['ok'])
        self.assertTrue(gates['pieces_max']['ok'])

    def test_gates(self):
        with mock.patch.dict(cr.FLOORS, clear=True):
            self.assertTrue(cr.gate('bad', 0, 0))
            self.assertFalse(cr.gate('bad', 0, 1))
            self.assertTrue(cr.gate('interpolated', 10, 10))
            self.assertFalse(cr.gate('interpolated', 10, 9))
            self.assertFalse(cr.gate('changed', 0, 1))
        with mock.patch.dict(cr.FLOORS, {'invented': (100, .05), 'changed': (3, 0)}, clear=True):
            self.assertTrue(cr.gate('invented', 1000, 1100))
            self.assertFalse(cr.gate('invented', 1000, 1101))
            self.assertTrue(cr.gate('invented', 4000, 4200))
            self.assertTrue(cr.gate('changed', 0, 3))
            self.assertFalse(cr.gate('changed', 0, 4))

    def test_timing_counts_skip_the_first_second(self):
        with tempfile.TemporaryDirectory() as tmp:
            t, rows = 0.0, []
            for i in range(400):
                t += 20 if i in (50, 300) else 6.06
                rows.append(f'{i},{1000 + i},0,{int(t * 1e6)},6060606,0')
            Path(tmp, 'tim.csv').write_text('seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns\n'
                                            + '\n'.join(rows) + '\n')
            counts = cr.timing_counts(tmp)
        self.assertEqual((counts['over_9ms'], counts['over_15ms']), (1, 1))


def write_plain(folder, verdicts=None, g=(8.0, 0.0), held=(), late=(), camflow=1, drop=()):
    """A plain pass: pairs.csv over T (the first row is the start-up Cut), and the pictures shown:
    a source and an in-between inside each pair, a source and a hold for `held` pairs."""
    diag = Path(folder) / 'diag'
    diag.mkdir(parents=True)
    verdicts = verdicts or {}
    rows = ['b_ns,verdict,gx,gy,consistent,camera,diff_mean,diff_max,camflow']
    for i, b in enumerate(T):
        if b in drop:
            continue
        v = 'Cut' if i == 0 else verdicts.get(b, 'Motion')
        gx, gy = (0, 0) if v in ('Cut', 'Duplicate') else g
        rows.append(f'{b},{v},{gx},{gy},1,1,0,0,{camflow if v == "Motion" else 0}')
    (diag / 'pairs.csv').write_text('\n'.join(rows) + '\n')
    prof, tim, seq = ['seq,kind,alpha_q12,shift_x,shift_y,cpu_ns,taps'], \
        ['seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns'], 0
    for i, a in enumerate(T):
        shows = [(a, 'source')]
        if i + 1 < len(T):
            kind = 'hold_dup' if a in held else 'late_pair' if a in late else 'interp'
            shows.append((a + 10 * MS, kind))
        for t, kind in shows:
            prof.append(f'{seq},{kind},2048,0,0,1000,4')
            tim.append(f'{seq},{t // 1000},0,{t},6060606,0')
            seq += 1
    Path(folder, 'profile.csv').write_text('\n'.join(prof) + '\n')
    Path(folder, 'tim.csv').write_text('\n'.join(tim) + '\n')
    Path(folder, 'log').write_text(GOOD_LOG + 'camflow_stats: total=7 ran=7 skipped=0\n')
    Path(folder, 'collected.json').write_text('{}')


def picture(i):
    return pan(texture(10), 8 * i)


def write_dumps(folder, mids=None, pairs=None, camflow=1, sh=(0.0, 0.0), taps='4', bad_a=False):
    """A dumps pass of the pan: pictures a and b, the three in-betweens mids(i, s) and their rows."""
    diag = Path(folder) / 'diag'
    diag.mkdir(parents=True)
    mids = mids or (lambda i, s: pan(picture(i), 8 * s))
    pairs = range(len(T) - 1) if pairs is None else pairs
    chroma = np.full(2 * (W // 2) * (H // 2), 128, np.uint8)
    rows = ['a_ns,b_ns,q12,shift_x,shift_y,taps_a,taps_b,w,h,camflow']
    for i in pairs:
        a_ns, b_ns = T[i], T[i + 1]
        frames = {'a': picture(i) + (1 if bad_a else 0), 'b': picture(i + 1)}
        for q in cr.FRACTIONS:
            frames[str(q)] = mids(i, q / 4096)
            rows.append(f'{a_ns},{b_ns},{q},{sh[0]},{sh[1]},{taps},{taps},{W},{H},{camflow}')
        for name, y in frames.items():
            np.concatenate([np.clip(np.rint(y), 0, 255).astype(np.uint8).ravel(), chroma]).tofile(
                diag / f'{a_ns}-{name}.yuv')
    (diag / 'dumps.csv').write_text('\n'.join(rows) + '\n')
    lines = ['b_ns,verdict,gx,gy,consistent,camera,diff_mean,diff_max,camflow'] + \
        [f'{b},Motion,8.0,0.0,1,1,0,0,{camflow}' for b in T]
    (diag / 'pairs.csv').write_text('\n'.join(lines) + '\n')
    Path(folder, 'log').write_text(GOOD_LOG)
    Path(folder, 'collected.json').write_text('{}')


def entry(must=(2,), worst: int | None = 2):
    return {'spec': 'x', 'reference': 'r', 'window': [T[0], T[-1]], 'step': 1,
            'pairs': [[T[i], T[i + 1]] for i in range(len(T) - 1)], 'must': [T[i] for i in must],
            'worst': None if worst is None else T[worst]}


class Decisions(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_real_pairs_skip_duplicates_and_classes_follow_the_screen(self):
        write_plain(self.tmp / 'p', verdicts={T[3]: 'Duplicate'}, held=(T[4],), late=(T[5],))
        rows, marks = cr.read_rows(self.tmp / 'p')
        self.assertTrue(marks)
        pairs = cr.real_pairs(rows)
        self.assertEqual([(a, b) for a, b, _ in pairs][:3], [(T[0], T[1]), (T[1], T[2]), (T[2], T[4])])
        classes = cr.classify(pairs, cr.shown(self.tmp / 'p'))
        self.assertEqual(classes[T[0]], 'built')
        self.assertEqual(classes[T[4]], 'held')
        self.assertEqual(classes[T[5]], 'late')

    def test_last_refresh_before_a_hold_stays_in_the_previous_pair(self):
        # Hikaru at 1009.174343 s, 657 us before a held pair begins.
        a, b, c = (t * MS for t in (1009133, 1009175, 1009217))
        pairs = [(a, b, {}), (b, c, {})]
        shows = [(a, 'source'), (b - 657_000, 'interp'), (b, 'source')]
        self.assertEqual(cr.classify(pairs, shows), {a: 'built', b: 'held'})
        self.assertEqual(cr.pair_at(pairs, b - 1), (a, b))
        self.assertEqual(cr.pair_at(pairs, b), (b, c))
        # The player logs even non-integral source boundaries in whole microseconds.
        split = T[1] // 1000 * 1000
        pairs = [(T[0], T[1], {}), (T[1], T[2], {})]
        shows = [(T[0], 'source'), (split, 'interp')]
        self.assertEqual(cr.classify(pairs, shows), {T[0]: 'held', T[1]: 'built'})

    def test_quantized_interpolation_endpoints_keep_their_own_pair(self):
        a, b, c = T[:3]
        pairs = [(a, b, {}), (b, c, {})]
        for phase, expected in [(4096, ('built', 'held')), (0, ('held', 'built'))]:
            with self.subTest(phase=phase):
                (self.tmp / 'profile.csv').write_text(
                    f'seq,kind,alpha_q12\n1,source,0\n2,interp,{phase}\n3,source,0\n4,source,0\n')
                (self.tmp / 'tim.csv').write_text(
                    f'seq,source_pts_us\n1,{a // 1000}\n2,{b // 1000}\n3,{b // 1000}\n4,{c // 1000}\n')
                shows = cr.shown(self.tmp, (a, c))
                self.assertEqual(cr.classify(pairs, shows), dict(zip((a, b), expected)))

    def test_derive_list_freezes_built_pairs_by_step_plus_must(self):
        write_plain(self.tmp / 'p', verdicts={T[2]: 'Cut'}, held=(T[4],))
        scene = {'name': 's', 'video': 'v', 'start': 1.0, 'duration': 1.0, 'tracks': [1, 2], 'profile': 'pedro',
                 'step': 2, 'window': [T[0] / 1e9, T[7] / 1e9], 'must': [T[2] / 1e9 + .01], 'worst': T[5] / 1e9}
        found = cr.derive_list(scene, self.tmp / 'p', 'ref')
        # built non-Cut pairs: a = T0, T2, T3, T5, T6 (T1's pair ends in the Cut, T4 is held); every 2nd
        # gives T0, T3, T6; the must time adds T2's pair and the worst T5's
        self.assertEqual(found['must'], [T[2], T[5]])
        self.assertEqual(found['worst'], T[5])
        self.assertEqual([a for a, _ in found['pairs']], [T[0], T[2], T[3], T[5], T[6]])
        with self.assertRaisesRegex(cr.Harness, 'held'):  # Orb's card: a worst time inside a held run
            cr.derive_list(dict(scene, worst=T[4] / 1e9 + .01), self.tmp / 'p', 'ref')
        self.assertEqual(found['spec'], cr.list_spec(scene))
        self.assertEqual(found['window'], [T[0], T[7]])
        with self.assertRaises(cr.Harness):
            cr.derive_list(dict(scene, must=[5.0]), self.tmp / 'p', 'ref')
        default = cr.derive_list({k: v for k, v in scene.items() if k not in ('window', 'must', 'worst')},
                                 self.tmp / 'p', 'ref')
        self.assertEqual(default['window'], [T[0] + 300 * MS, T[7] - 500 * MS])

    def test_decisions_over_the_union(self):
        write_plain(self.tmp / 'r')
        write_plain(self.tmp / 'c', verdicts={T[3]: 'Still'}, held=(T[4],), drop=(T[6],))
        for name in ('r', 'c'):
            write_dumps(self.tmp / f'{name}d')
        ref = cr.Side({'plain': self.tmp / 'r', 'dumps': self.tmp / 'rd'})
        cand = cr.Side({'plain': self.tmp / 'c', 'dumps': self.tmp / 'cd'})
        base, mine, changed = cr.decisions([T[0], T[-1]], ref, cand)
        # the verdict at T3 and the row only the reference has at T6
        self.assertEqual(changed['analysis_changed'], 2)
        self.assertEqual(changed['display_changed'], 1)
        self.assertEqual(base['interpolated'], 7)
        self.assertLess(mine['interpolated'], 7)

    def test_roll_motion_checks_every_pair_to_the_end(self):
        rows = [{'b_ns': str(int(t * 1e9)), 'verdict': v, 'gx': str(gx), 'gy': str(gy)} for t, v, gx, gy in (
            (1.0, 'Cut', 0, 0), (1.1, 'Motion', 0, -6), (1.2, 'Motion', .3, -6), (1.3, 'Still', 0, -5.5),
            (2.1, 'Still', 0, 0), (2.2, 'Motion', 0, .5), (2.3, 'Duplicate', 9, 9))]
        self.assertEqual(cr.roll_motion(rows, -6, 2_000_000_000), {'motion_unexpected': 2, 'motion_late': 1})

    def test_built_after_the_roll_ends(self):
        shown_pairs = {1_000: 'built', 2_000: 'built', 3_000: 'held', 4_000: 'built', 9_000: 'built'}
        self.assertEqual(cr.built_after(shown_pairs, [0, 5_000], 2_000), 2)  # 2,000 and 4,000; 9,000 outside


class Harness(unittest.TestCase):
    def test_manifest_tiers(self):
        quick = cr.load_scenes('quick')
        self.assertEqual(len(quick), 16)
        full = cr.load_scenes('full')
        self.assertEqual(len(full), 26)
        self.assertEqual(len(cr.load_scenes('timing')), 2)
        self.assertTrue(all(s['video'].startswith('/') for s in quick))
        self.assertTrue(all(s['step'] >= 1 for s in quick))
        self.assertEqual(len(cr.load_scenes('general')), 9)
        prior = {s['video'] for tier in ('full', 'validation', 'general') for s in cr.load_scenes(tier)}
        for tier in ('general2', 'general3'):
            fresh = cr.load_scenes(tier)
            self.assertEqual(len(fresh), 10)
            self.assertFalse(prior & {s['video'] for s in fresh})
            self.assertEqual(sum(s['metric'] == 'credits_frame' for s in fresh), 2)
            self.assertEqual(sum(s['metric'] == 'outline' for s in fresh), 8)
            prior.update(s['video'] for s in fresh)
        self.assertEqual(len(cr.load_scenes('validation')), 6)
        with self.assertRaises(cr.Harness):
            cr.load_scenes(names='hack_hand,nope')
        hands = [s for s in full if s['name'].startswith('hack_hand')]
        self.assertEqual({s['profile'] for s in hands},
                         {'original', 'basic', 'debanded', 'restored', 'auto', 'film', 'pedro'})
        for hand in hands:
            self.assertEqual(hand['must'], [123.290, 123.332, 123.457, 123.540, 123.582, 123.624, 123.665])
            self.assertIn(hand['worst'], hand['must'])

    def test_keys(self):
        s = cr.load_scenes(names='hack_hand')[0]
        self.assertEqual(cr.spec_key(s), cr.spec_key(dict(s, complaint='other', tier='full', step=3)))
        self.assertNotEqual(cr.spec_key(s), cr.spec_key(dict(s, start=s['start'] + 1)))
        self.assertNotEqual(cr.list_spec(s), cr.list_spec(dict(s, step=3)))
        self.assertNotEqual(cr.list_spec(s), cr.list_spec(dict(s, must=s['must'][:2])))
        self.assertIsNone(cr.frozen({'hack_hand': {'spec': 'old'}}, s))
        self.assertEqual(cr.frozen({'hack_hand': {'spec': cr.list_spec(s), 'pairs': []}}, s)['pairs'], [])

    def test_cached_pass_only_matches_the_inputs_that_wrote_it(self):
        scene = cr.load_scenes(names='hack_hand_original')[0]
        who = dict(bin='test', sha256='b', models='models', models_sha256='m', pts=True)
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(cr, 'STORE', Path(tmp)):
            job = cr.job_for(scene, who, tmp, 'dumps', entry())
            cr.finish(job)
            self.assertFalse(cr.done(job))
            Path(tmp, 'log').write_text(GOOD_LOG)
            self.assertTrue(cr.done(job))
            for changed in (dict(sha256='other'), dict(models_sha256='other'), {'pass': 'plain'},
                            dict(playback=['--pacing', 'auto']),
                            dict(scene=dict(scene, start=0)), dict(list=dict(entry(), pairs=[])),
                            dict(list=entry(must=(3,))), dict(list=dict(entry(), window=[0, 1])),
                            dict(list=entry(worst=3))):
                self.assertFalse(cr.done({**job, **changed}), changed)
            plain = cr.job_for(scene, who, tmp, 'plain')
            write_plain(tmp, late=(T[3],))
            cr.finish(plain)
            self.assertTrue(cr.done(dict(plain, list=entry())))
            self.assertFalse(cr.done(dict(plain, list=entry(must=(3,)))))
            Path(tmp, 'log').write_text(GOOD_LOG + 'rpv: cadence-dedup provisional=yes after=3\n')
            self.assertFalse(cr.done(plain))
            Path(tmp, 'log').write_text(GOOD_LOG)
            Path(tmp, 'collected.json').write_text('{')
            self.assertFalse(cr.done(plain))

    def test_lists_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, 'pairs.json')
            lists = {'b': entry(), 'a': entry(worst=None)}
            cr.save_lists(lists, path)
            self.assertEqual(cr.load_lists(path), lists)
            self.assertEqual(cr.load_lists(Path(tmp, 'none.json')), {})

    def test_scene_script_per_pass(self):
        s = cr.load_scenes(names='hack_hand')[0]
        job = {'dir': '/x/hack_hand', 'scene': s, 'bin': '/s/bin/abc/candidate', 'models': '/m', 'pass': 'plain',
               'pts': True, 'list': entry()}
        plain = cr.scene_script(job)
        config = (HERE.parent / 'packaging/rpv.conf').read_text().splitlines()
        for key in ('pacing', 'cadence-dedup'):
            value = next(line.split('=', 1)[1] for line in config if line.startswith(key + '='))
            self.assertIn(f'--{key} {value}', plain)
        for needle in ('RPV_INTERP_DUMP_EVERY=0', 'RPV_TEST_AUDIO_CLOCK=1', 'RPV_MODELS_DIR=/m', 'RPV_INTERP_DEBUG=',
                       'RPV_INTERP_PROFILE=', '--interp camera', '--image-neural anime', 'echo "rpv exit 0"'):
            self.assertIn(needle, plain)
        self.assertNotIn('.local/bin/rpv', plain)
        by_time = cr.scene_script(dict(job, **{'pass': 'dumps'}))
        self.assertIn('RPV_INTERP_DUMP_PTS=1000.000000,1041.666667,', by_time)
        self.assertNotIn('export RPV_INTERP_DUMP_EVERY=', by_time)
        self.assertIn('unset RPV_INTERP_DUMP_PTS', plain)
        self.assertIn('RPV_INTERP_DUMP_EVERY=1', cr.scene_script(dict(job, pts=False, **{'pass': 'dumps'})))
        quiet = cr.scene_script(dict(job, scene=dict(s, profile='original'), **{'pass': 'timing'}))
        self.assertNotIn('export RPV_INTERP_DEBUG=', quiet)
        self.assertNotIn('--image-', quiet)

    def test_staged_binary_is_a_checked_copy_never_named_rpv(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(cr, 'STORE', Path(tmp)):
            src = Path(tmp, 'rpv')
            src.write_bytes(b'\x7fELF fake')
            staged = cr.stage_binary(src, 'candidate')
            self.assertEqual(Path(staged['bin']).name, 'candidate')
            self.assertEqual(cr.sha256(staged['bin']), staged['sha256'])
            self.assertFalse(staged['pts'])
            src.write_bytes(b'\x7fELF fake RPV_INTERP_DUMP_PTS more')
            self.assertTrue(cr.stage_binary(src, 'baseline')['pts'])
            info = Path(tmp, 'build-info.txt')
            info.write_text('c\nb\n' + '0' * 64 + '  x\n')
            with mock.patch.object(cr, 'BUILD_INFO', info), mock.patch.object(cr, 'INSTALLED', src):
                with self.assertRaises(cr.Harness):
                    cr.installed_baseline()

    def test_validate(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            job = {'dir': str(tmp / 'p'), 'scene': {}, 'pass': 'plain', 'pts': True, 'list': entry()}
            (tmp / 'p').mkdir()
            (tmp / 'p/log').write_text('rpv: stats interp camera->camera off=None preparing=true |\n')
            self.assertEqual(cr.validate(job), (['incomplete', 'cold', 'missing pairs.csv'], []))
            shutil.rmtree(tmp / 'p')
            write_plain(tmp / 'p')
            self.assertEqual(cr.validate(job), ([], []))
            self.assertIn('wrong image mode', cr.validate(dict(job, scene={'profile': 'basic', 'must': [1]}))[0])
            short = dict(job, list=dict(entry(), window=[T[0], T[-1] + 1]))
            self.assertIn('miss the window', cr.validate(short)[1][0])
            dumps = dict(job, dir=str(tmp / 'd'), **{'pass': 'dumps'})
            write_dumps(tmp / 'd', pairs=[0, 1, 3, 4, 5, 6])
            self.assertEqual(cr.validate(dumps), ([], ['must pairs missing: 1.083']))
            shutil.rmtree(tmp / 'd')
            write_dumps(tmp / 'd', pairs=[0, 2, 4, 5, 6])
            self.assertEqual(cr.validate(dumps), ([], ['2 of 7 listed pairs missing']))
            shutil.rmtree(tmp / 'd')
            write_dumps(tmp / 'd', pairs=[0, 1, 2, 4, 5, 6])  # Hikaru: one borderline pair held
            self.assertEqual(cr.validate(dumps), ([], []))
            self.assertEqual(cr.validate(dict(dumps, pts=False)), ([], []))  # old builds dump what they can

    def test_learned_cadence_requires_a_warm_replay(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(cr, 'STORE', Path(tmp)):
            d = Path(tmp, 'plain')
            job = {'dir': str(d), 'sha256': 'a' * 64, 'scene': {}, 'pass': 'plain', 'list': None}
            write_plain(d)
            cache = d / 'cache/rpv/grao'
            cache.mkdir(parents=True)
            (cache / 'key.cadence1').write_bytes(b'verdict')
            (cache / 'other').touch()
            (d / 'log').write_text(GOOD_LOG + 'rpv: cadence-dedup verdict=yes stretches=[]\n')
            self.assertEqual(cr.validate(job), ([], ['cadence changed during playback']))
            cr.seed_cadence(job)
            seed = cr.seed_dir(job['sha256']) / 'grao'
            self.assertEqual((seed / 'key.cadence1').read_bytes(), b'verdict')
            self.assertFalse((seed / 'other').exists())
            (d / 'log').write_text(GOOD_LOG + 'rpv: cadence-dedup cached=yes step=33.362ms\n')
            self.assertEqual(cr.validate(job), ([], []))

    def test_session_codes(self):
        job = {'pass': 'plain', 'dir': '/nonexistent/x', 'name': 'x', 'sha256': '0' * 64}
        with tempfile.TemporaryDirectory() as tmp:
            for code, error in ((7, cr.Invalid), (6, cr.Harness), (2, cr.Harness), (9, cr.Harness)):
                with mock.patch.object(cr.subprocess, 'run', return_value=subprocess.CompletedProcess([], code)):
                    with self.assertRaises(error):
                        cr.collect([job], Path(tmp), 0)
            with mock.patch.object(cr.subprocess, 'run', return_value=subprocess.CompletedProcess([], 75)):
                self.assertEqual(cr.collect([job], Path(tmp), 0), 75)

    def test_main_exit_codes(self):
        scene = dict(cr.load_scenes(names='hack_hand')[0], video=__file__)
        with mock.patch.object(cr, 'load_scenes', return_value=[scene]), \
                mock.patch.object(cr.shutil, 'which', return_value='/bin/true'):
            with mock.patch.object(cr, 'gather', side_effect=cr.Invalid('gone')):
                self.assertEqual(cr.main(['check', '--scenes', 'hack_hand']), 3)
            with mock.patch.object(cr, 'gather', side_effect=cr.Harness('broken')):
                self.assertEqual(cr.main(['check', '--scenes', 'hack_hand']), 2)
            with mock.patch.object(cr, 'gather', return_value=None):
                self.assertEqual(cr.main(['check', '--scenes', 'hack_hand']), 75)

    def test_gather_needs_a_baseline_that_dumps_by_time(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(cr, 'STORE', Path(tmp)):
            old = Path(tmp, 'old')
            old.write_bytes(b'\x7fELF old')
            models = Path(tmp, 'models')
            models.mkdir()
            args = mock.Mock(baseline=str(old), candidate=str(old), candidate_models=str(models), scenes='x',
                             tier='quick', out=None)
            with mock.patch.object(cr, 'MODELS', models), self.assertRaises(cr.Harness):
                cr.gather(args, [], 0)


class Analysis(unittest.TestCase):
    def test_outline_checks_the_end_time_of_every_fraction(self):
        with tempfile.TemporaryDirectory() as tmp:
            def side(name):
                folder = Path(tmp) / name
                write_plain(folder / 'plain')
                write_dumps(folder / 'dumps')
                return cr.Side({'plain': folder / 'plain', 'dumps': folder / 'dumps'})

            ref, cand = side('ref'), side('cand')
            item = {'scene': {'name': 'pan', 'metric': 'outline', 'profile': 'original'}, 'list': entry(), 'out': tmp}
            self.assertEqual(cr.analyze_pairs(item, {}, ref, cand)['verdict'], 'pass')
            for who in (ref, cand):
                for q in cr.FRACTIONS:
                    row = who.dumped[T[2], q]
                    row['b_ns'] = str(T[3] + 1)
                    self.assertEqual(cr.analyze_pairs(item, {}, ref, cand)['verdict'], 'invalid')
                    row['b_ns'] = str(T[3])

    def test_held_control_requires_all_source_pairs_and_no_interpolation(self):
        with tempfile.TemporaryDirectory() as tmp:
            def side(name, *, pairs=(), **kwargs):
                folder = Path(tmp) / name
                write_plain(folder / 'plain', camflow=0, **kwargs)
                write_dumps(folder / 'dumps', pairs=pairs, camflow=0)
                for trace in ('profile.csv', 'tim.csv'):
                    shutil.copy(folder / 'plain' / trace, folder / 'dumps')
                return cr.Side({'plain': folder / 'plain', 'dumps': folder / 'dumps'})

            ref = side('ref', held=T)
            item = {'scene': {'metric': 'control', 'held_pairs': 7},
                    'list': dict(entry((), None), pairs=[])}
            self.assertEqual(cr.analyze_pairs(item, {}, ref, ref)['verdict'], 'pass')
            for who, expected in [(side('built', held=T[1:]), 'regression'),
                                  (side('short', held=T, drop=(T[3],)), 'invalid'),
                                  (side('late', held=T[1:], late=T[:1]), 'invalid')]:
                self.assertEqual(cr.analyze_pairs(item, {}, ref, who)['verdict'], expected)
            last = side('last', held=T)
            last.dump_rows[T[-1]]['camflow'] = '1'
            self.assertEqual(cr.analyze_pairs(item, {}, ref, last)['verdict'], 'regression')
            last.dump_rows.pop(T[-1])
            self.assertEqual(cr.analyze_pairs(item, {}, ref, last)['verdict'], 'invalid')
            gap = side('end', held=T[:6])
            times = gap.plain / 'tim.csv'
            times.write_text(''.join(line for line in times.read_text().splitlines(True)
                                     if not line.startswith('13,')))
            self.assertEqual(cr.analyze_pairs(item, {}, ref, gap)['verdict'], 'invalid')
            for trace in ('plain', 'dumps'):
                for file in ('profile.csv', 'tim.csv'):
                    gap = side(trace + file, held=T[1:])
                    path = getattr(gap, trace) / file
                    path.write_text(''.join(line for line in path.read_text().splitlines(True)
                                            if not line.startswith('1,')))
                    self.assertEqual(cr.analyze_pairs(item, {}, ref, gap)['verdict'], 'invalid')
                    self.assertEqual(cr.analyze_pairs(item, {}, gap, ref)['verdict'], 'invalid')
            del item['scene']['held_pairs']
            self.assertEqual(cr.analyze_pairs(item, {}, ref, ref)['verdict'], 'invalid')
            item.update(scene={'name': 'mixed', 'metric': 'control', 'source_pairs': 7},
                        list=entry((), None), out=tmp)
            mixed = side('mixed', pairs=range(1, 7), held=T[:1])
            self.assertEqual(cr.analyze_pairs(item, {}, mixed, mixed)['verdict'], 'pass')
            incomplete = side('missing', pairs=range(1, 7))
            self.assertEqual(cr.analyze_pairs(item, {}, mixed, incomplete)['verdict'], 'invalid')
            self.assertEqual(cr.analyze_pairs(item, {}, incomplete, incomplete)['verdict'], 'invalid')
            for field, value in [('camflow', '1'), ('b_ns', str(T[4]))]:
                wrong = side(field, pairs=range(1, 7), held=T[:1])
                wrong.dumped[T[1], 3072][field] = value
                self.assertEqual(cr.analyze_pairs(item, {}, mixed, wrong)['verdict'], 'invalid')

    def run_analysis(self, cand_dumps, metric='outline', cand_plain=None, ref_dumps=None, must=(2,),
                     worst: int | None = 2, profile='original'):
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, tmp)
        marks = 0 if metric == 'control' else 1
        write_plain(tmp / 'ref/plain', camflow=marks)
        write_dumps(tmp / 'ref/dumps', camflow=marks, **(ref_dumps or {}))
        write_plain(tmp / 'cand/plain', **dict({'camflow': marks}, **(cand_plain or {})))
        write_dumps(tmp / 'cand/dumps', **dict({'camflow': marks}, **cand_dumps))
        scene = dict(name='pan', metric=metric, complaint='', video='v', start=1., duration=1.,
                     tracks=[0, 0], profile=profile)
        item = {'scene': scene, 'list': entry(must, worst),
                'baseline': {'plain': str(tmp / 'ref/plain'), 'dumps': str(tmp / 'ref/dumps')},
                'candidate': {'plain': str(tmp / 'cand/plain'), 'dumps': str(tmp / 'cand/dumps')}}
        (tmp / 'run.json').write_text(json.dumps({
            'tier': 'quick', 'scenes': [item], 'candidate': {'sha256': 'c', 'models_sha256': 'm', 'pts': True},
            'baseline': {'sha256': 'b', 'models_sha256': 'm', 'pts': True}}))
        run = json.loads((tmp / 'run.json').read_text())
        for role in ('baseline', 'candidate'):
            for kind, folder in item[role].items():
                job = cr.job_for(scene, dict(run[role], bin='test', models='models'), folder, kind, item['list'])
                cr.finish(job)
        code = cr.analyze(tmp)
        report = json.loads((tmp / 'report.json').read_text())
        return code, report['scenes'][0], tmp

    def test_same_passes_pass(self):
        code, scene, tmp = self.run_analysis({})
        self.assertEqual((code, scene['verdict']), (0, 'pass'), scene)
        self.assertEqual(scene['pairs']['both'], 7)
        self.assertEqual(scene['gates']['interpolated'],
                         {'baseline': 7, 'candidate': 7, 'floor': cr.floor_for('interpolated', 7), 'ok': True})
        self.assertEqual(scene['candidate']['bad_must'], 0)
        self.assertEqual(scene['decisions'], {'analysis_changed': 0, 'display_changed': 0})
        self.assertTrue((tmp / 'index.html').is_file())
        self.assertTrue((tmp / scene['worst'][0]['crop']).is_file())
        self.assertFalse(list((tmp / 'cand/dumps/diag').glob('*.yuv')))
        self.assertTrue((tmp / 'cand/dumps/pruned').is_file())
        self.assertTrue(list((tmp / 'ref/dumps/diag').glob('*.yuv')))

    def test_camera_cannot_silently_fall_back_on_required_outline_pairs(self):
        for plain, dumps in [({'camflow': 0}, {}), ({}, {'camflow': 0})]:
            code, scene, _ = self.run_analysis(dumps, cand_plain=plain)
            self.assertEqual((code, scene['verdict']), (1, 'regression'))
            self.assertEqual(scene['gates']['camflow_missing']['candidate'], 1)

    def test_cached_capture_in_another_picture_mode_is_invalid(self):
        code, scene, _ = self.run_analysis({}, profile='restored')
        self.assertEqual((code, scene['verdict']), (3, 'invalid'))

    def test_held_in_betweens_fail_with_the_fixed_counts(self):
        code, scene, _ = self.run_analysis({'mids': lambda i, _s: picture(i)})
        self.assertEqual((code, scene['verdict']), (1, 'regression'))
        self.assertGreater(scene['candidate']['bad'], 0)
        self.assertGreater(scene['candidate']['bad_must'], 0)
        self.assertGreater(scene['candidate']['bad_must_mid'], 0)
        self.assertEqual(scene['baseline']['bad'], 0)
        self.assertFalse(scene['gates']['stuck']['ok'])

    def test_improving_one_required_outline_cannot_hide_damage_to_another(self):
        def hold(target):
            return {'mids': lambda i, s: picture(i) if i == target else pan(picture(i), 8 * s)}

        code, scene, _ = self.run_analysis(hold(3), ref_dumps=hold(2), must=(2, 3))
        self.assertFalse(scene['gates']['bad_must_growth']['ok'])
        self.assertEqual((code, scene['verdict']), (1, 'regression'))

    def test_required_outline_must_be_shown_in_the_plain_pass_too(self):
        for kind, expected in [('held', (1, 'regression')), ('late', (3, 'invalid')), ('drop', (3, 'invalid'))]:
            with self.subTest(kind=kind):
                code, scene, _ = self.run_analysis({}, cand_plain={kind: [T[2]]})
                self.assertEqual((code, scene['verdict']), expected)

    def test_the_candidate_cannot_move_the_judge(self):
        # its own plain pass claims a still picture: the reference's camera still judges the pairs
        code, scene, _ = self.run_analysis({'mids': lambda i, _s: picture(i)}, cand_plain={'g': (0.0, 0.0)})
        self.assertEqual(code, 1)
        self.assertGreater(scene['candidate']['bad'], 0)
        self.assertGreater(scene['decisions']['analysis_changed'], 0)

    def test_missing_mandatory_pair_on_disk_invalidates_analysis(self):
        for role in ('ref', 'cand'):
            missing = {'pairs': [0, 1, 3, 4, 5, 6]}
            code, scene, _ = self.run_analysis(missing if role == 'cand' else {},
                                               ref_dumps=missing if role == 'ref' else {})
            self.assertEqual((code, scene['verdict']), (3, 'invalid'), scene)

    def test_losing_the_reference_worst_pair_is_invalid(self):
        def flawed(i, s):
            mid = pan(picture(i), 8 * s)
            if i == 3:
                mid[40:60, 40:60] = 255 - mid[40:60, 40:60]
            return mid
        code, scene, _ = self.run_analysis({'pairs': [0, 1, 2, 4, 5, 6]}, ref_dumps={'mids': flawed},
                                           must=(), worst=None)
        self.assertEqual((code, scene['verdict']), (3, 'invalid'), scene)
        self.assertIn('worst pair', scene['invalid'])

    def test_other_decoded_pictures_are_an_error(self):
        code, scene, _ = self.run_analysis({'bad_a': True})
        self.assertEqual((code, scene['verdict']), (2, 'error'))

    def test_control_identity_and_paths(self):
        code, scene, _ = self.run_analysis({}, metric='control')
        self.assertEqual((code, scene['verdict']), (0, 'pass'), scene)
        code, scene, _ = self.run_analysis({'mids': lambda i, s: pan(picture(i), 8 * s) + 3}, metric='control')
        self.assertEqual((code, scene['verdict']), (1, 'regression'))
        self.assertGreater(scene['gates']['changed']['candidate'], 0)
        code, scene, _ = self.run_analysis({'sh': (0.5, 0.0)}, metric='control')
        self.assertEqual(scene['gates']['path_differs']['candidate'], 21)
        self.assertEqual(scene['extra']['sh_differs'], 21)


if __name__ == '__main__':
    unittest.main()
