"""Test of the target meter's step-energy periodicity (target_meter.py), CPU, synthetic tiles.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python -m unittest lab/nn/test_target_meter.py
"""
import sys
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import target_meter as tm  # noqa: E402


class Periodicity(unittest.TestCase):
    def test_an_8_pixel_step_grid_shows_at_period_8_and_not_at_the_odd_controls(self):
        rng = np.random.default_rng(3)
        source = (100 + rng.normal(0, 0.6, (128, 128))).astype(np.float32)
        plain = (100 + rng.normal(0, 0.6, (128, 128))).astype(np.float32)
        r, c = np.indices((128, 128))
        grid = plain + 1.5 * (((r // 8) + (c // 8)) % 2)   # a step of 1.5 levels at every 8th column and row
        per_plain, per_grid = tm.step_periodicity(source, plain), tm.step_periodicity(source, grid)
        for p in tm.PERIODS:
            self.assertLess(per_plain[p], 1.6, f"plain noise, period {p}")
        self.assertGreater(per_grid[8], 2.0)
        self.assertGreater(per_grid[16], 2.0)   # every multiple of the grid shows it
        for p in (7, 9):
            self.assertLess(per_grid[p], 1.6, f"grid, odd control {p}")
        textured = (100 + rng.normal(0, 6, (128, 128))).astype(np.float32)
        self.assertIsNone(tm.step_periodicity(textured, grid), "a source with no flat area has no measure")


if __name__ == "__main__":
    unittest.main()
