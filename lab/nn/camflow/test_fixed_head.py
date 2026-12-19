#!/usr/bin/env python3
"""Tests of the cam_fixed mirror: python3 -m unittest lab/nn/camflow/test_fixed_head.py"""
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixed_head as fh  # noqa: E402
import ideal_mask as im  # noqa: E402

DATA = Path('/media/SSD/rpv-camflow-data/fixed-v1/data')  # the synthetic crops (fixed_head.py extract)
# An export rejected for the player is still tested in the lab.
MODEL, VECTORS = fh.MODEL, fh.VECTORS
if not MODEL.exists():
    MODEL, VECTORS = (DATA.parent / 'train' / path.name for path in (MODEL, VECTORS))


def pictures(rng, h=48, w=64, shift=3):
    """A textured picture with a held 2 px bright vertical stroke, and the next one panned right by
    `shift` px (a stroke along the pan fits the camera too, and the rule rightly leaves it)."""
    base = rng.integers(40, 200, (h + 8, w + 8 + shift)).astype(np.uint8)
    y0, y1 = base[4:4 + h, shift:shift + w].copy(), base[4:4 + h, :w].copy()
    for y in (y0, y1):
        y[10:40, 20:22] = 235
    u = np.full(((h + 1) // 2, (w + 1) // 2), 128, np.uint8)
    return fh.picture(y0, u, u), fh.picture(y1, u, u)


class Mirror(unittest.TestCase):
    def test_validation_ignores_unused_crop_capacity(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            (data / 'val-records.json').write_text('[{}]')
            for key in 'XYW':
                np.save(data / f'val-{key}.npy', np.array([1, 0]))
            for a in fh.crop_arrays(data, 'val'):
                np.testing.assert_array_equal(a, [1])
            (data / 'val-records.json').write_text('[{}, {}, {}]')
            with self.assertRaises(ValueError):
                fh.crop_arrays(data, 'val')

    def test_rule_from_inputs_is_the_base_rule(self):
        rng = np.random.default_rng(3)
        for cam in ((3.0, 0.0), (2.4, -1.3), (0.0, 0.0)):
            pa, pb = pictures(rng)
            meta = rng.integers(0, 256, pa[1].shape + (4,)).astype(np.uint8)
            f = fh.features(pa, pb, cam, meta)
            self.assertEqual(f.shape, pa[1].shape + (len(fh.INPUTS),))
            np.testing.assert_allclose(fh.rule(f), fh.pack(pa, pb, cam)['base'], atol=1e-6)  # float32 inputs

    def test_rejected_export_stays_in_the_lab(self):
        run = Path('/tmp/lab/train')
        good = dict(mlp_beats_rule=True, keep_mlp=True)
        for key in good:
            model, vectors = fh.export_paths(run, {**good, key: False})
            self.assertEqual((model.parent, vectors.parent), (run, run))
        self.assertEqual(fh.export_paths(run, good), (fh.MODEL, fh.VECTORS))

    def test_inputs_in_contract_order(self):
        rng = np.random.default_rng(5)
        pa, pb = pictures(rng)
        meta = np.zeros(pa[1].shape + (4,), np.uint8)
        meta[..., 0], meta[..., 1] = 51, 102
        f = fh.features(pa, pb, (3.0, 4.0), meta)
        np.testing.assert_allclose(f[..., fh.INPUTS.index('m')], .2)
        np.testing.assert_allclose(f[..., fh.INPUTS.index('r')], .4)
        np.testing.assert_allclose(f[..., fh.INPUTS.index('step_len')], 5.)
        np.testing.assert_array_equal(f[..., fh.INPUTS.index('luma1')], pb[1])

    def test_probe_uses_each_fractions_own_shift(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'pairs.txt').write_text('a 710 480 src 1 2\nb 710 480 src 2 3 .057 0 .082 0 .107 -.01\n')
            shifts = {}
            im.read_list(path, shifts)
            self.assertEqual(shifts['a'][1024], (0., 0.))
            self.assertEqual(shifts['b'], {1024: (.057, 0.), 2048: (.082, 0.), 3072: (.107, -.01)})

    def test_probe_requires_every_stroke_and_all_seven_clean_finger_pairs(self):
        self.assertIn(123290000000, im.HAND_MUST)
        report = {'stroke': {f'net/{case}{j}': {'kept': True}
                             for case in ('vhshort', 'even', 'solo') for j in im.JS},
                  'hand': {'net': {'bad': 0, 'pairs': 7}}}
        self.assertTrue(im.passed(report, 'net'))
        for bad, count in ((1, 7), (0, 6)):
            report['hand']['net'].update(bad=bad, pairs=count)
            self.assertFalse(im.passed(report, 'net'))
        report['hand']['net'].update(bad=0, pairs=7)
        report['stroke']['net/solo5']['kept'] = False
        self.assertFalse(im.passed(report, 'net'))
        report['stroke']['net/solo5']['kept'] = True
        del report['stroke']['net/even10']
        self.assertFalse(im.passed(report, 'net'))

    def test_stationary_run_needs_real_backdrop_on_both_sides(self):
        a = np.full((28, 48), 80, np.float32)
        b = a.copy()
        a[10, 18:22], b[10, 18:22] = [180, 190] * 2, [185, 190] * 2
        a[13, 1:5] = b[13, 1:5] = 190  # no backward projection
        a[19, 18:22] = b[19, 18:22] = 190
        b[16, 26:30] = 160  # the surrounding drawing changed
        want = np.zeros_like(a, dtype=bool)
        want[10, 18:22] = True
        net = np.ones_like(a)
        np.testing.assert_array_equal(fh.stationary_runs(a, b, (8, 0), net), want)
        self.assertFalse(fh.stationary_runs(a, b, (8, 0), net * 0).any())

    def test_pack_recovers_only_supported_runs(self):
        a = np.full((28, 48), 80, np.float32)
        b = a.copy()
        a[10, 18:22], b[10, 18:22] = 225, 235
        uv = np.full((14, 24), 128, np.uint8)

        def fixed(cam):
            pa, pb = (fh.picture(y, uv, uv) for y in (a, b))
            return fh.pack(pa, pb, cam)['fixed'][10, 18:22]

        np.testing.assert_array_equal(fixed((8, 0)), np.ones(4))
        self.assertFalse(fixed((0, 0)).any())
        b[7, 26:30] = 160  # one side disagrees with the camera
        self.assertFalse(fixed((8, 0))[1:3].any())

    def test_held_stroke_marked_fixed(self):
        pa, pb = pictures(np.random.default_rng(7))
        fixed = fh.pack(pa, pb, (3.0, 0.0))['fixed']
        self.assertGreater(fixed[14:36, 20:22].mean(), .5)
        self.assertLess(fixed[:, 30:].mean(), .05)


    def test_yuv420_is_the_inverse_of_picture(self):
        rng = np.random.default_rng(3)
        rgb = np.clip(rng.normal(128, 40, (9, 13, 3)), 0, 255).astype(np.uint8)
        rgb = np.repeat(np.repeat(rgb, 2, 0), 2, 1)[:17, :25]  # odd size; flat 2x2 blocks keep their chroma
        back, _ = fh.picture(*fh.planes(fh.yuv420(rgb), 25, 17))
        # 8-bit limited-range codes: half a code of Y plus half a code of chroma times up to 1.86, rounded
        self.assertLessEqual(np.abs(back * 255 - rgb).max(), 2.0)

    def test_window_features_are_the_whole_picture_cut(self):
        rng = np.random.default_rng(7)
        h, w = 80, 96
        base = np.clip(rng.normal(.5, .15, (h + 8, w + 8, 3)), 0, 1)
        base[:, 40:42] = .95  # a thin held stroke, so ev_max is not all zero
        pa = (np.round(base[:h, :w] * 255) / 255, None)
        pb = (np.round(base[2:h + 2, 3:w + 3] * 255) / 255, None)
        pb[0][:, 40:42] = .95
        pa, pb = ((q[0], np.round(q[0] @ np.array([.25, .5, .25]) * 255) / 255) for q in (pa, pb))
        meta = rng.integers(0, 256, (h, w, 4), dtype=np.uint8)
        whole = fh.features(pa, pb, (3.0, 2.0), meta)
        self.assertGreater(whole[..., 0].max(), 0)
        for y0, x0 in ((0, 0), (20, 30), (h - 32, w - 32), (0, w - 32)):
            cut = fh.features(pa, pb, (3.0, 2.0), meta, (y0, x0, 32))
            np.testing.assert_allclose(cut, whole[y0:y0 + 32, x0:x0 + 32], atol=1e-6, err_msg=f'{y0},{x0}')

    def test_pooled_inputs_are_window_statistics(self):
        rng = np.random.default_rng(11)
        f = rng.random((2, 20, 23, len(fh.INPUTS))).astype(np.float32)
        g = fh.with_pooled(f)
        self.assertEqual(g.shape, f.shape[:-1] + (len(fh.FEATURES),))
        np.testing.assert_array_equal(g[..., :len(fh.INPUTS)], f)
        for n, y, x in ((0, 0, 0), (1, 19, 22), (0, 7, 2), (1, 3, 15)):
            for name in fh.FEATURES[len(fh.INPUTS):]:
                k, c = name[3:].split('_', 1)
                r = int(k) // 2
                ys, xs = np.clip(np.arange(y - r, y + r + 1), 0, 19), np.clip(np.arange(x - r, x + r + 1), 0, 22)
                win = f[n][np.ix_(ys, xs)][..., fh.INPUTS.index(c)]
                want = {'avg': win.mean(), 'max': win.max(), 'min': win.min()}[name[:3]]
                self.assertAlmostEqual(float(g[n, y, x, fh.FEATURES.index(name)]), float(want), places=5, msg=name)

    @unittest.skipUnless(MODEL.exists() and VECTORS.exists(), 'cam_fixed.rpvnn not exported')
    def test_exported_head_reproduces_the_trained_network(self):
        header, tensors = fh.read_rpvnn(MODEL)
        v = np.load(VECTORS)
        self.assertEqual(header['input_channels'], len(fh.FEATURES))
        self.assertEqual(header['features'], list(fh.FEATURES))
        self.assertEqual(header['domain'], 'bundle-part')
        self.assertTrue(0 < header['dead_zone'] < 1)
        np.testing.assert_allclose(fh.run_head(header, tensors, v['x']), v['logits'], atol=1e-4)

    @unittest.skipUnless(MODEL.exists() and (DATA / 'val-X.npy').exists(), 'needs the export and the held-out crops')
    def test_exported_head_beats_the_rule_on_held_out_works(self):
        """Contract 5's step 3 proof: on the works training never saw, the exported file misses fewer
        fixed pixels (letters) than the hand rule and marks fewer moving outlines fixed, with no
        more false marks on the camera's background."""
        header, tensors = fh.read_rpvnn(MODEL)
        x, y, w = fh.crop_arrays(DATA, 'val')
        v = slice(fh.VIEW, -fh.VIEW)
        net, rule, lab = [], [], []
        for i in range(0, len(x), 128):
            z = fh.run_head(header, tensors, fh.with_pooled(np.asarray(x[i:i + 128]))[:, v, v])
            net.append(fh.fixed_w(1 / (1 + np.exp(-z)), header['dead_zone']))
            rule.append(np.asarray(w[i:i + 128, v, v]) / 255)
            lab.append(np.asarray(y[i:i + 128, v, v]))
        lab = np.concatenate(lab)
        got, ref = fh.metrics(np.concatenate(net), lab), fh.metrics(np.concatenate(rule), lab)
        self.assertLess(got['miss_fixed'], ref['miss_fixed'])
        self.assertLess(got['false_own'], ref['false_own'])
        self.assertLessEqual(got['false_cam'], ref['false_cam'])

if __name__ == '__main__':
    unittest.main()
