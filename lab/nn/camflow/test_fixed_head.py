#!/usr/bin/env python3
"""Tests of the cam_fixed mirror: python3 -m unittest lab/nn/camflow/test_fixed_head.py"""
import sys
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixed_head as fh  # noqa: E402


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
    def test_rule_from_inputs_is_the_pack_rule(self):
        rng = np.random.default_rng(3)
        for cam in ((3.0, 0.0), (2.4, -1.3), (0.0, 0.0)):
            pa, pb = pictures(rng)
            meta = rng.integers(0, 256, pa[1].shape + (4,)).astype(np.uint8)
            f = fh.features(pa, pb, cam, meta)
            self.assertEqual(f.shape, pa[1].shape + (len(fh.INPUTS),))
            np.testing.assert_allclose(fh.rule(f), fh.pack(pa, pb, cam)['fixed'], atol=1e-6)  # float32 inputs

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

    def test_held_stroke_marked_fixed(self):
        pa, pb = pictures(np.random.default_rng(7))
        fixed = fh.pack(pa, pb, (3.0, 0.0))['fixed']
        self.assertGreater(fixed[14:36, 20:22].mean(), .5)
        self.assertLess(fixed[:, 30:].mean(), .05)


if __name__ == '__main__':
    unittest.main()
