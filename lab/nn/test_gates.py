"""Tests of the gate logic of gates.py (still flat mask, flicker mean, verdict limits), CPU, synthetic pictures.

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= lab/nn/.venv/bin/python -m unittest lab/nn/test_gates.py
"""
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gates  # noqa: E402


class StillFlat(unittest.TestCase):
    def test_texture_and_moving_areas_leave_the_mask(self):
        rng = np.random.default_rng(1)
        shot = np.full((6, 96, 96), 100, np.float32) + rng.normal(0, 0.5, (6, 96, 96))
        shot[:, :32, :] += rng.normal(0, 12, (6, 32, 96))        # texture: never flat
        shot[:, 64:, :] += 4 * np.arange(6)[:, None, None]        # flat but brightening: not still
        mask = gates.still_flat(shot)
        self.assertFalse(mask[:24].any())
        self.assertFalse(mask[72:].any())
        self.assertTrue(mask[40:56].all())


class FlickerMean(unittest.TestCase):
    def test_mean_step_inside_the_mask_only(self):
        mask = np.zeros((4, 4), bool)
        mask[:2] = True
        f = gates.Flicker(mask)
        self.assertIsNone(f.value)
        for level in (10, 12, 11):                                # steps of 2 and 1 inside the mask
            frame = np.full((4, 4), level, np.uint8)
            frame[2:] = 0 if level == 12 else 200                 # wild steps outside it
            f.add(frame)
        self.assertAlmostEqual(f.value, 1.5)


class Verdicts(unittest.TestCase):
    def result(self, ratio=0.95, worst=0.8, out=1.5, base=1.0, parameters=78681, same=True):
        tile = dict(ratio=ratio, worst_band=worst)
        return dict(tiles=dict(light=tile, medium=dict(ratio=0.95, worst_band=0.1)),
                    flicker=dict(shots=dict(a=dict(output=out), b=dict(output=0.1)),
                                 baseline=None if base is None else dict(a=dict(output=base), b=dict(output=0.1))),
                    cost=dict(parameters=parameters, installed_parameters=78681, same_structure=same))

    def test_limits(self):
        ok = dict(texture=True, level=True, flicker=True, cost=True)
        self.assertEqual(gates.verdicts(self.result()), ok)
        self.assertEqual(gates.verdicts(self.result(ratio=0.90, worst=1.0)), ok)
        self.assertEqual(gates.verdicts(self.result(ratio=1.05)), ok)
        for change, gate in ((dict(ratio=0.89), "texture"), (dict(ratio=1.06), "texture"), (dict(worst=1.01), "level"),
                             (dict(worst=None), "level"), (dict(out=1.51), "flicker"),
                             (dict(parameters=78682), "cost"), (dict(same=False), "cost")):
            self.assertEqual(gates.verdicts(self.result(**change)), {**ok, gate: False}, change)

    def test_no_baseline_gives_no_flicker_verdict(self):
        self.assertIsNone(gates.verdicts(self.result(base=None))["flicker"])


class Targets(unittest.TestCase):
    def measured(self, *extra):
        """The folders tiles() reads the target and the input from, the meter and the files replaced."""
        read = []
        fake = dict(bands={"0-48": dict(diff=[0.2, 0.0, 0.0])}, detail=dict(tiles=1, ratio=1.0),
                    period={"7": 1.0, "8": 1.0, "9": 1.0})

        def measure(names, pair):
            pair(names[0])
            return fake
        with mock.patch.object(gates.tm, "tile_names", lambda folder: read.append(folder) or ["a.png"]), \
                mock.patch.object(gates.tm, "load", lambda path: read.append(path) or np.zeros((4, 4, 3), np.float32)), \
                mock.patch.object(gates.tm, "measure", measure):
            out = gates.tiles(lambda ycc: ycc, "medium", *extra)
        self.assertEqual(out["worst_band"], 0.2)
        return read

    def test_the_default_is_the_hd_set_and_the_option_picks_the_sd_one(self):
        janai, lq = gates.DATA / "full-janai", gates.DATA / "full-r1lchar/lq2x-medium"
        self.assertEqual(self.measured(), [janai / "tj-medium", janai / "tj-medium/a.png", lq / "a.png"])
        self.assertEqual(self.measured("tjsd"), [janai / "tjsd-medium", janai / "tjsd-medium/a.png", lq / "a.png"])

    def test_an_unknown_set_is_refused(self):
        with self.assertRaises(SystemExit):
            gates.target_folder("light", "tin4")
        with self.assertRaises(SystemExit), mock.patch("sys.stderr"):
            gates.main(["model.rpvnn", "--targets", "tin4"])


class Structure(unittest.TestCase):
    def test_names_do_not_count_and_shapes_do(self):
        def model(name, cout):
            op = dict(op="Conv2d", out=name, weight=name + ".w", bias=None, k=3, cout=cout, **{"in": ["input"]})
            return SimpleNamespace(header=dict(ops=[op]), tensors={name + ".w": np.zeros((cout, 3, 3, 3), np.float32)})
        self.assertEqual(gates.structure(model("a", 8)), gates.structure(model("b", 8)))
        self.assertNotEqual(gates.structure(model("a", 8)), gates.structure(model("a", 16)))
        self.assertEqual(gates.structure(model("a", 8))["parameters"], 216)


if __name__ == "__main__":
    unittest.main()
