"""Tests of the Y'CbCr -> RGB step in front of the anime perceptual loss (ycc_loss.py), CPU.

    CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_ycc_loss.py
"""
import sys
import unittest
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "trainer"))
import eval as lab_eval  # noqa: E402
import ycc_loss  # noqa: E402


class YccLoss(unittest.TestCase):
    def test_matches_the_lab_conversion_inside_the_gamut(self):
        rgb = np.random.default_rng(7).random((24, 32, 3), dtype=np.float32)
        ycc = lab_eval.rgb_to_ycc(rgb)
        got = ycc_loss.ycc_to_rgb(torch.from_numpy(ycc).permute(2, 0, 1)[None].float() / 255)[0].permute(1, 2, 0)
        want = lab_eval.ycc_to_rgb(ycc)
        inside = (want > 0) & (want < 1)   # the lab clips, the loss does not
        self.assertGreater(inside.mean(), 0.9)
        self.assertLess(float(np.abs(got.numpy() - want)[inside].max()), 1e-5)

    def test_registers_once_under_the_config_name(self):
        from traiNNer.utils.registry import LOSS_REGISTRY
        ycc_loss.register()
        ycc_loss.register()
        self.assertIn("yccperceptualanimeloss", LOSS_REGISTRY)


if __name__ == "__main__":
    unittest.main()
