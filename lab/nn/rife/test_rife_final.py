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


def flow_of(dx, h, w, dy=0):
    """Block outputs that give every pixel the flow (-dx, -dy) into picture k and (dx, dy) into k + 1, mask 0."""
    scales = [16, 8, 4, 2, 1]
    tmps = [torch.zeros(13, h // s, w // s) for s in scales]
    tmps[4][0], tmps[4][2] = -dx, dx
    tmps[4][1], tmps[4][3] = -dy, dy
    return types.SimpleNamespace(scales=scales), tmps


def final(a, b, guard=True, dx=SHIFT / 2, dy=0):
    """The final pass on pictures of any size (padded as the colour pass does)."""
    h, w = a.shape[-2:]
    ph, pw = R.padded(h, w)
    bun, tmps = flow_of(dx, ph, pw, dy)
    pad = [torch.nn.functional.pad(x[None], (0, pw - w, 0, ph - h), mode="replicate")[0] for x in (a, b)]
    return R.final(bun, pad, pad, tmps, h, w, guard, hold_on=True)


def held(a, b, dx=SHIFT / 2, dy=0):
    """The largest hold weight over the picture."""
    h, w = a.shape[-2:]
    ph, pw = R.padded(h, w)
    bun, tmps = flow_of(dx, ph, pw, dy)
    pad = [torch.nn.functional.pad(x[None], (0, pw - w, 0, ph - h), mode="replicate")[0] for x in (a, b)]
    hs = R.spline(R.hold(R.fit(bun, pad, pad, tmps, h, w), h, w), 32, h, w)
    return torch.maximum(((hs[0] - 0.34) * 10).clamp(0, 1), ((hs[1] - 0.32) * 8).clamp(0, 1)).max().item()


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

    def test_with_the_hold_off_the_hold_map_is_never_read(self):
        a = soft(self.H, self.W)
        b = a.clone()
        b[:, :, :256] = torch.rand(3, self.H // 4, 64).repeat_interleave(4, 1).repeat_interleave(4, 2)
        bun, tmps = flow_of(0, self.H, self.W)
        fm = R.fit(bun, [a, b], [a, b], tmps, self.H, self.W)
        # No hold map at all: reading it raises.
        off = R.final(bun, [a, b], [a, b], tmps, self.H, self.W, maps=(fm, None), hold_on=False)
        on = final(a, b, dx=0)
        self.assertGreater((off - a)[:, :, :128].abs().mean().item() * 255, 20, "nothing is held")
        self.assertTrue(torch.equal(off[:, :, 416:], on[:, :, 416:]), "the rest of the pass is the same")

    # The colour score reads light that changes over part of the frame as misfit. Leaving out cells whose warps
    # share their texture passes this and releases the glowing grass of the bench's scene 5 (ghost ratio 0.06 to
    # 0.35): the cells carry nothing that tells the two apart.
    @unittest.expectedFailure
    def test_a_brightening_in_proportion_still_blends(self):
        # A fade from dark: every pixel gains in proportion to its own level, the bright areas far more than the
        # frame's mean.
        a = soft(self.H, self.W)
        a[:, :, :256] = a[:, :, :256] * 0.3 + 0.7
        b = a * 1.15
        self.assertEqual(held(a, b, dx=0), 0)
        self.assertLess((final(a, b, dx=0) - final(a, b, False, dx=0)).abs().max().item() * 255, 0.01)

    def test_a_dissolve_between_two_textured_pictures_still_blends(self):
        p, q = (torch.rand(3, self.H // 4, self.W // 4).repeat_interleave(4, 1).repeat_interleave(4, 2) for _ in "pq")
        a, b = p + (q - p) * 0.4, p + (q - p) * 0.5
        self.assertLess((final(a, b, dx=0) - final(a, b, False, dx=0)).abs().max().item() * 255, 0.01)

    def test_film_grain_over_flat_areas_is_not_held(self):
        # A pan over large flat areas, each picture with its own grain. One level of noise per pixel is about twice
        # the grainiest source measured; from about 1.5 levels of grain that shares nothing between the pictures the
        # structure score does read it as misfit.
        coarse = torch.rand(1, 3, self.H // 64, self.W // 64 + 1) * 0.6 + 0.2
        wide = coarse.repeat_interleave(64, 2).repeat_interleave(64, 3)[0]
        a, b = wide[:, :, SHIFT:SHIFT + self.W], wide[:, :, :self.W]
        a, b = (x + torch.randn(1, self.H, self.W) / 255 for x in (a, b))
        self.assertEqual(held(a, b), 0)

    def test_a_tilt_at_a_size_that_is_padded_holds_no_band_at_the_bottom(self):
        # 200 rows pad to 256: seven of the bottom window's eighteen rows of cells are padding, where the warps
        # of a tilt read two different repeated rows.
        h = 200
        tall = soft(h + 64, self.W)[:, :h + SHIFT]
        self.assertEqual(held(tall[:, SHIFT:], tall[:, :h], dx=0, dy=SHIFT / 2), 0)


if __name__ == "__main__":
    unittest.main()
