"""Test of the final pass's structure lock (rife_ref.py `final`, FORMAT.md "Final pass"), CPU, synthetic pictures.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python -m unittest lab/nn/rife/test_rife_final.py
"""
import sys
import types
import unittest
from pathlib import Path

import torch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rife_ref as R  # noqa: E402

H, W, SHIFT = 64, 96, 8


def flow_of(dx):
    """Block outputs that give every pixel the flow (-dx, 0) into picture k and (dx, 0) into k + 1, mask 0."""
    scales = [16, 8, 4, 2, 1]
    tmps = [torch.zeros(13, H // s, W // s) for s in scales]
    tmps[4][0], tmps[4][2] = -dx, dx
    return types.SimpleNamespace(scales=scales), tmps


def final(a, b, guard=True):
    bun, tmps = flow_of(SHIFT / 2)
    return R.final(bun, [a, b], [a, b], tmps, H, W, guard)


class StructureLock(unittest.TestCase):
    def setUp(self):
        torch.manual_seed(5)
        # A soft background that moves SHIFT pixels between the two pictures.
        coarse = torch.rand(1, 3, H // 8, (W + SHIFT) // 8) * 0.6
        wide = torch.nn.functional.interpolate(coarse, scale_factor=8, mode="bilinear", align_corners=False)[0]
        self.bg = [wide[:, :, SHIFT:SHIFT + W], wide[:, :, :W]]

    def test_a_static_translucent_stroke_over_a_moving_background_keeps_the_average(self):
        stroke = torch.zeros(H, W, dtype=torch.bool)
        stroke[20:44, 30:33] = stroke[20:44, 50:53] = stroke[30:33, 30:53] = True
        a, b = (torch.where(stroke, 0.3 * g + 0.7, g) for g in self.bg)
        self.assertGreater((a - b).abs().amax(0)[stroke].mean().item() * 255, 3, "the stroke's pixels do differ")
        out = final(a, b)
        self.assertTrue(torch.equal(out[:, stroke], (0.5 * (a + b))[:, stroke]))
        # Away from the stroke the lock is off: the warped blend, untouched.
        far = torch.zeros(H, W, dtype=torch.bool)
        far[:, 66:] = True
        self.assertTrue(torch.equal(out[:, far], final(a, b, guard=False)[:, far]))

    def test_a_thin_line_moving_across_a_flat_area_is_not_locked(self):
        a, b = torch.full((3, H, W), 0.8), torch.full((3, H, W), 0.8)
        a[:, :, 40:42], b[:, :, 40 + SHIFT:42 + SHIFT] = 0.1, 0.1
        self.assertTrue(torch.equal(final(a, b), final(a, b, guard=False)))


if __name__ == "__main__":
    unittest.main()
