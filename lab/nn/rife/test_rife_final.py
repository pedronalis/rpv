"""Tests of the final pass's structure lock and bad-fit hold (rife_ref.py `fit`, `hold`, `final`; FORMAT.md "Fit
pass", "Hold pass", "Final pass"), CPU, synthetic pictures.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python -m unittest lab/nn/rife/test_rife_final.py
"""
import sys
import types
import unittest
from pathlib import Path

import torch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rife_ref as R  # noqa: E402

# Wide enough for the stroke's misfit to be a small share of the frame (the hold pass reads shares).
H, W, SHIFT = 128, 256, 8


def flow_of(dx, h, w):
    """Block outputs that give every pixel the flow (-dx, 0) into picture k and (dx, 0) into k + 1, mask 0."""
    scales = [16, 8, 4, 2, 1]
    tmps = [torch.zeros(13, h // s, w // s) for s in scales]
    tmps[4][0], tmps[4][2] = -dx, dx
    return types.SimpleNamespace(scales=scales), tmps


def final(a, b, guard=True, dx=SHIFT / 2):
    h, w = a.shape[-2:]
    bun, tmps = flow_of(dx, h, w)
    return R.final(bun, [a, b], [a, b], tmps, h, w, guard)


def soft(h, w):
    """A soft random picture."""
    coarse = torch.rand(1, 3, h // 8, w // 8) * 0.6
    return torch.nn.functional.interpolate(coarse, scale_factor=8, mode="bilinear", align_corners=False)[0]


class StructureLock(unittest.TestCase):
    def setUp(self):
        torch.manual_seed(5)
        # A soft background that moves SHIFT pixels between the two pictures.
        coarse = torch.rand(1, 3, H // 8, (W + SHIFT) // 8) * 0.6
        wide = torch.nn.functional.interpolate(coarse, scale_factor=8, mode="bilinear", align_corners=False)[0]
        self.bg = [wide[:, :, SHIFT:SHIFT + W], wide[:, :, :W]]

    def test_a_static_translucent_stroke_over_a_moving_background_shows_the_plain_blend(self):
        stroke = torch.zeros(H, W, dtype=torch.bool)
        stroke[20:44, 30:33] = stroke[20:44, 50:53] = stroke[30:33, 30:53] = True
        a, b = (torch.where(stroke, 0.3 * g + 0.7, g) for g in self.bg)
        self.assertGreater((a - b).abs().amax(0)[stroke].mean().item() * 255, 3, "the stroke's pixels do differ")
        out = final(a, b)
        # A corner of the stroke may keep a little of the warped blend.
        off = (out - 0.5 * (a + b)).abs().amax(0)[stroke] * 255
        self.assertGreater((off < 0.5).float().mean().item(), 0.99)
        # Away from the stroke the lock is off: the warped blend, untouched.
        far = torch.zeros(H, W, dtype=torch.bool)
        far[:, 66:] = True
        self.assertTrue(torch.equal(out[:, far], final(a, b, guard=False)[:, far]))
        # Between the strokes too: the background's light moves, so picture k there would be a halo.
        self.assertTrue(torch.equal(out[:, 39:44, 39:44], final(a, b, guard=False)[:, 39:44, 39:44]))

    def test_a_thin_line_moving_across_a_flat_area_is_not_locked(self):
        a, b = torch.full((3, H, W), 0.8), torch.full((3, H, W), 0.8)
        a[:, :, 40:42], b[:, :, 40 + SHIFT:42 + SHIFT] = 0.1, 0.1
        self.assertTrue(torch.equal(final(a, b), final(a, b, guard=False)))


class BadFitHold(unittest.TestCase):
    H, W = 256, 512

    def setUp(self):
        torch.manual_seed(7)

    def test_a_step_of_a_dissolve_between_two_pictures_still_blends(self):
        p, q = soft(self.H, self.W), soft(self.H, self.W)
        a, b = p, p + (q - p) / 12
        self.assertLess((final(a, b, dx=0) - final(a, b, False, dx=0)).abs().max().item() * 255, 0.01)

    def test_a_uniform_flash_still_blends(self):
        a = soft(self.H, self.W)
        b = a + 0.2
        self.assertLess((final(a, b, dx=0) - final(a, b, False, dx=0)).abs().max().item() * 255, 0.01)

    def test_a_region_whose_warps_disagree_shows_picture_k(self):
        a = soft(self.H, self.W)
        b = a.clone()
        b[:, :, :256] = torch.rand(3, self.H // 4, 64).repeat_interleave(4, 1).repeat_interleave(4, 2)
        out, blend = final(a, b, dx=0), final(a, b, False, dx=0)
        self.assertGreater((blend - a)[:, :, :128].abs().mean().item() * 255, 20, "the blend is a double exposure")
        self.assertTrue(torch.equal(out[:, :, :128], a[:, :, :128]))
        self.assertTrue(torch.equal(out[:, :, 416:], blend[:, :, 416:]))


if __name__ == "__main__":
    unittest.main()
