"""Tests of the corrected redraw targets (retarget.py), CPU, synthetic tiles and a temporary dataset root.

    python3 scripts/cpu-proof-guard.py --heavy -- lab/nn/.venv/bin/python -m unittest lab/nn/test_retarget.py
"""
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import retarget  # noqa: E402

SIZE = 128


def synthetic(seed=0):
    """Source: two flat tones with grain and a dark vertical stroke; target: grain gone, brighter by 3, stroke kept."""
    rng = np.random.default_rng(seed)
    base = np.full((SIZE, SIZE), 80.0)
    base[:, SIZE // 2 + 8:] = 160.0
    grain = rng.normal(0, 1.2, (SIZE, SIZE))
    stroke = np.zeros((SIZE, SIZE), bool)
    stroke[:, 30:33] = True
    y_source = np.where(stroke, 20.0, base + grain)
    y_target = np.where(stroke, 20.0, base + 3)
    chroma = np.full((SIZE, SIZE), 128.0)
    source = np.stack([y_source, chroma, chroma], -1)
    target = np.stack([y_target, chroma + 2, chroma - 1], -1)
    as8 = lambda x: np.clip(np.rint(x), 0, 255).astype(np.uint8)   # noqa: E731
    return as8(source), as8(target), stroke


def fine(y):
    y = y.astype(np.float32)
    return y - retarget.blur(y, 1.0)


class Recipe(unittest.TestCase):
    def setUp(self):
        self.source, self.target, self.stroke = synthetic()
        self.flat = np.zeros((SIZE, SIZE), bool)
        self.flat[8:-8, 44:56] = True        # left tone, far from the stroke and from the tone change
        self.flat[8:-8, SIZE // 2 + 24:-8] = True

    def test_level_is_restored_in_flat_areas_on_all_channels(self):
        out = retarget.retarget(self.source, self.target, 0.0).astype(np.float32)
        diff = out - self.source.astype(np.float32)
        for c in range(3):
            self.assertLess(abs(diff[..., c][self.flat].mean()), 0.3, c)
        self.assertGreater((self.target[..., 0].astype(np.float32) - self.source[..., 0])[self.flat].mean(), 2.5)

    def test_the_stroke_stays(self):
        """The level correction is smooth: across the stroke and its edges the output differs from the target by one
        slowly varying offset (the local level), so the redrawn stroke profile is kept; no texture lands on it."""
        target = self.target[..., 0].astype(int)
        for k in (0.0, 0.6, 1.0):
            out = retarget.retarget(self.source, self.target, k)[..., 0].astype(int)
            change = (out - target)[:, 27:36]
            self.assertLessEqual(np.ptp(change, axis=1).max(), 1, k)
            self.assertLessEqual(np.abs(change).max(), 3, k)
            profile, kept = out[:, 28:35] - out[:, 28:29], target[:, 28:35] - target[:, 28:29]
            self.assertLessEqual(np.abs(profile - kept).max(), 1, k)

    def test_k_gives_back_that_fraction_of_the_lost_texture(self):
        source_std = fine(self.source[..., 0])[self.flat].std()
        stds = [fine(retarget.retarget(self.source, self.target, k)[..., 0])[self.flat].std() / source_std
                for k in (0.0, 0.5, 1.0)]
        self.assertLess(stds[0], 0.3)
        self.assertTrue(stds[0] < stds[1] < stds[2], stds)
        self.assertGreater(stds[2], 0.75)
        out = retarget.retarget(self.source, self.target, 1.0)
        self.assertTrue((out[..., 1:] == retarget.retarget(self.source, self.target, 0.0)[..., 1:]).all())

    def test_the_weight_is_zero_on_strokes_and_one_on_grain(self):
        w = retarget.flat_weight(self.source[..., 0].astype(np.float32), retarget.RECIPE_PARAMS)
        self.assertLess(w[self.stroke].max(), 0.05)
        self.assertGreater(w[self.flat].mean(), 0.95)


class Files(unittest.TestCase):
    def test_write_resumes_records_and_refuses_to_mix(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for folder in ("anime/hr", "anime/hr-redraw"):
                (root / folder).mkdir(parents=True)
            for i in range(3):
                source, target, _ = synthetic(i)
                retarget.write_tile(root / f"anime/hr/{i:03}.png", source)
                retarget.write_tile(root / f"anime/hr-redraw/{i:03}.png", target)
            redraw_entry = dict(folder="anime/hr-redraw", tiles=3)
            (root / "manifest.json").write_text(json.dumps(dict(ceiling_bytes=10 ** 9, hr_redraw=redraw_entry)))
            before = {p: p.read_bytes() for p in (root / "anime").rglob("*.png")}
            with mock.patch.dict(retarget.VARIANTS, t1=0.6):
                self.assertEqual(retarget.generate(root, "t1", 1), 0)
                out = root / "anime/hr-redraw-t1"
                self.assertEqual(sorted(p.name for p in out.iterdir()), ["000.png", "001.png", "002.png"])
                manifest = json.loads((root / "manifest.json").read_text())
                self.assertEqual(manifest["hr_redraw"], redraw_entry)
                self.assertEqual(manifest["hr_redraw_t1"]["tiles"], 3)
                self.assertEqual(manifest["hr_redraw_t1"]["parameters"]["k"], 0.6)
                self.assertFalse((root / "anime/.hr-redraw-t1.params.json").exists())
                self.assertTrue(all(p.read_bytes() == b for p, b in before.items()))
                expected = retarget.retarget(retarget.read_tile(root / "anime/hr/001.png"),
                                             retarget.read_tile(root / "anime/hr-redraw/001.png"), 0.6)
                self.assertTrue((retarget.read_tile(out / "001.png") == expected).all())
                (out / "001.png").write_bytes(b"")   # a reset's 0-byte file is rewritten
                self.assertEqual(retarget.generate(root, "t1", 1), 0)
                self.assertTrue((retarget.read_tile(out / "001.png") == expected).all())
            with mock.patch.dict(retarget.VARIANTS, t1=0.7), self.assertRaises(SystemExit):
                retarget.generate(root, "t1", 1)


if __name__ == "__main__":
    unittest.main()
