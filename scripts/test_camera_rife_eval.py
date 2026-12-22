#!/usr/bin/env python3
"""Deterministic unit tests for scripts/camera-rife-eval.py."""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np

EVAL_PATH = Path(__file__).resolve().parent / "camera-rife-eval.py"
spec = importlib.util.spec_from_file_location("camera_rife_eval", EVAL_PATH)
assert spec and spec.loader
EV = importlib.util.module_from_spec(spec)
sys.modules["camera_rife_eval"] = EV
spec.loader.exec_module(EV)


class TestCameraRifeEval(unittest.TestCase):
    def test_skipped_frame_gt_identical_and_shifted(self) -> None:
        rng = np.random.default_rng(1)
        img = rng.integers(0, 256, size=(64, 64, 3), dtype=np.uint8)
        m_same = EV.skipped_frame_gt(img, img)
        self.assertEqual(m_same["l1"], 0.0)
        self.assertEqual(m_same["edge_l1"], 0.0)
        self.assertGreater(m_same["ssim"], 0.999)
        self.assertEqual(m_same["psnr"], 99.0)

        shifted = np.clip(img.astype(np.int16) + 10, 0, 255).astype(np.uint8)
        m_shift = EV.skipped_frame_gt(shifted, img)
        self.assertGreater(m_shift["l1"], 5.0)
        self.assertLess(m_shift["psnr"], 35.0)

        trip = EV.skipped_frame_triplet_eval(img, img, shifted, img)
        self.assertIn("t_1_3", trip)
        self.assertIn("t_2_3", trip)
        self.assertEqual(trip["t_1_3"]["l1"], 0.0)
        self.assertGreater(trip["t_2_3"]["l1"], 5.0)

    def test_skipped_frame_shape_mismatch(self) -> None:
        a = np.zeros((16, 16, 3), dtype=np.uint8)
        b = np.zeros((16, 20, 3), dtype=np.uint8)
        with self.assertRaises(ValueError):
            EV.skipped_frame_gt(a, b)

    def test_pan_confusion_matrix_split_and_gate(self) -> None:
        records = [
            # calib
            {"tier": "quick", "expected_pan": True, "pred_pan": True},
            {"tier": "validation", "expected_pan": False, "pred_pan": False},
            # blind: 10 positives (9 hit = 0.90), 10 negatives (0 FP = 0.0) -> pass
            *[{"tier": "general", "expected_pan": True, "pred_pan": True} for _ in range(9)],
            {"tier": "general2", "expected_pan": True, "pred_pan": False},
            *[{"tier": "general3", "expected_pan": False, "pred_pan": False} for _ in range(10)],
        ]
        res = EV.pan_confusion_matrix(records)
        self.assertEqual(res["calib"]["n"], 2)
        self.assertEqual(res["blind"]["n"], 20)
        self.assertEqual(res["blind"]["recall"], 0.9)
        self.assertEqual(res["blind"]["fp_rate"], 0.0)
        self.assertTrue(res["blind"]["pass_gate"])

        # Add 1 FP -> fp_rate > 0.01 -> fail gate
        records.append({"tier": "extra", "expected_pan": False, "pred_pan": True})
        res_fail = EV.pan_confusion_matrix(records)
        self.assertFalse(res_fail["blind"]["pass_gate"])
        self.assertGreater(res_fail["blind"]["fp_rate"], 0.01)

    def test_credit_mask_clean_good_vs_corrupted(self) -> None:
        h, w = 64, 64
        f0 = np.full((h, w, 3), 20, dtype=np.uint8)
        f1 = np.full((h, w, 3), 80, dtype=np.uint8)
        # Static white credit rectangle in the middle
        f0[20:36, 20:44] = 240
        f1[20:36, 20:44] = 240

        good_mid = np.full((h, w, 3), 50, dtype=np.uint8)
        good_mid[20:36, 20:44] = 240
        mg = EV.credit_mask_clean(f0, f1, good_mid, roi=(10, 54, 10, 54))
        self.assertGreater(mg["stroke_px"], 100)
        self.assertEqual(mg["err_stroke"], 0.0)
        self.assertEqual(mg["err_ring_3px"], 0.0)
        self.assertEqual(mg["bg_step_ratio"], 1.0)

        # Stuck background + eroded credit
        bad_mid = f0.copy()
        bad_mid[20:36, 20:44] = 180
        mb = EV.credit_mask_clean(f0, f1, bad_mid, roi=(10, 54, 10, 54))
        self.assertGreater(mb["err_stroke"], 50.0)
        self.assertEqual(mb["err_stroke_gt20_pct"], 100.0)
        self.assertEqual(mb["bg_step_ratio"], 0.0)

        # Empty credit ROI
        blank = np.full((h, w, 3), 30, dtype=np.uint8)
        me = EV.credit_mask_clean(blank, blank, blank)
        self.assertEqual(me["stroke_px"], 0)

    def test_char_coherence_cadence_and_flicker(self) -> None:
        a = np.zeros((32, 32, 3), dtype=np.uint8)
        b = a.copy()
        a[8:24, 8:20] = 220
        b[8:24, 12:24] = 220
        seq_2s = [a, a, b, b, a, a, b, b]
        res = EV.char_coherence(seq_2s, expected_cadence=2)
        self.assertTrue(res["cadence_ok"])
        self.assertEqual(res["flicker_spikes"], 0)
        self.assertAlmostEqual(res["median_hold_run"], 2.0, places=1)

        with self.assertRaises(ValueError):
            EV.char_coherence([a, b])

    def test_grain_ratio_preserved_vs_smoothed(self) -> None:
        rng = np.random.default_rng(7)
        base = np.full((96, 96, 3), 128, dtype=np.float32)
        f0 = np.clip(base + rng.normal(0, 4.0, base.shape), 0, 255).astype(np.uint8)
        f1 = np.clip(base + rng.normal(0, 4.0, base.shape), 0, 255).astype(np.uint8)
        mid_ok = np.clip(base + rng.normal(0, 4.0, base.shape), 0, 255).astype(np.uint8)
        g_ok = EV.grain_ratio(mid_ok, f0, f1)
        self.assertTrue(g_ok["pass_gate"], f"expected grain pass, got {g_ok}")

        mid_smooth = np.clip(base, 0, 255).astype(np.uint8)
        g_bad = EV.grain_ratio(mid_smooth, f0, f1)
        self.assertFalse(g_bad["pass_gate"])
        self.assertLess(g_bad["ratio"], 0.1)

    def test_pacing_165hz_and_csv(self) -> None:
        good_iv = [6.06] * 100
        good_ts = [i * 0.00606 for i in range(100)]
        r_good = EV.pacing_165hz(good_iv, timestamps_s=good_ts, late_pairs_after_s=[0.1])
        self.assertTrue(r_good["pass_gate"])
        self.assertEqual(r_good["gt_9ms"], 0)
        self.assertEqual(r_good["late_pair_after_warmup"], 0)

        bad_iv = list(good_iv)
        bad_iv[90] = 12.1
        r_bad = EV.pacing_165hz(bad_iv, timestamps_s=good_ts, late_pairs_after_s=[0.55])
        self.assertFalse(r_bad["pass_gate"])
        self.assertEqual(r_bad["gt_9ms"], 1)
        self.assertEqual(r_bad["late_pair_after_warmup"], 1)

        with tempfile.TemporaryDirectory() as td:
            p_csv = Path(td) / "pace.csv"
            lines = ["time_s,interval_ms,late_pair"]
            for i in range(100):
                lines.append(f"{i*0.00606:.6f},6.06,0")
            p_csv.write_text("\n".join(lines), encoding="utf-8")
            self.assertTrue(EV.load_pacing_csv(p_csv)["pass_gate"])

            p_json = Path(td) / "pan.json"
            p_json.write_text(json.dumps({
                "scenes": [
                    {"tier": "general", "expected_pan": True, "pred_pan": True},
                    {"tier": "general", "expected_pan": False, "pred_pan": False},
                ]
            }), encoding="utf-8")
            self.assertTrue(EV.evaluate_pan_json(p_json)["blind"]["pass_gate"])


if __name__ == "__main__":
    unittest.main()
