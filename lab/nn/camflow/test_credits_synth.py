#!/usr/bin/env python3
"""Fast checks for credits_synth (unittest, numpy + PIL only)."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import credits_synth as cs  # noqa: E402

W, H = 256, 160


def bilinear(img: np.ndarray, x: np.ndarray, y: np.ndarray) -> np.ndarray:
    h, w, _ = img.shape
    x0 = np.clip(np.floor(x).astype(int), 0, w - 2)
    y0 = np.clip(np.floor(y).astype(int), 0, h - 2)
    fx = np.clip(x - x0, 0, 1)[..., None]
    fy = np.clip(y - y0, 0, 1)[..., None]
    f = img.astype(np.float32)
    top = f[y0, x0] * (1 - fx) + f[y0, x0 + 1] * fx
    bot = f[y0 + 1, x0] * (1 - fx) + f[y0 + 1, x0 + 1] * fx
    return top * (1 - fy) + bot * fy


def steps(r: cs.Rendered):
    k = r.sample.kept
    for j, lab in enumerate(r.labels):
        t = k + j
        yield t, lab, r.clean[t].astype(np.float32), r.clean[t + 1], r.sample.cam[t]


class CreditsSynthTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fonts = cs.discover_fonts()
        cls.bg = staticmethod(cs.synthetic_background(W, H))

    def render(self, kind, seed, camera=None, codec="x264", do_codec=False):
        rng = cs.sample_rng(seed, "train", 0)
        return cs.render_sample(rng, self.bg, self.fonts, kind=kind, codec=codec,
                                camera=camera, do_codec=do_codec)

    # 1. fixed pixels stay still (fades excluded)
    def test_fixed_pixels_stay_still(self):
        total = 0
        for kind in ("static_text", "text_outlines"):
            for seed in range(6):
                r = self.render(kind, seed)
                for t, lab, a, b, cam in steps(r):
                    m = lab == cs.LABEL_FIXED
                    total += int(m.sum())
                    if m.any():
                        d = np.abs(a[m] - b[m].astype(np.float32)).max()
                        self.assertLessEqual(d, 2.0, f"{kind} seed {seed} step {t}")
        self.assertGreater(total, 200)

    def test_fading_text_is_fixed(self):
        n = 0
        for seed in range(6):
            r = self.render("fading_text", seed)
            self.assertTrue(any("fade" in L for L in r.meta["layers"]))
            n += sum(int((lab == cs.LABEL_FIXED).sum()) for lab in r.labels)
        self.assertGreater(n, 50)

    # 2. own-motion pixels move
    def test_own_motion_pixels_move(self):
        total = matched = 0
        for kind in ("outlines", "rolling_text", "text_outlines"):
            for seed in range(8):
                r = self.render(kind, seed)
                for t, lab, a, b, cam in steps(r):
                    m = lab == cs.LABEL_OWN
                    if not m.any():
                        continue
                    yy, xx = np.nonzero(m)
                    same = np.abs(a[m] - b[m].astype(np.float32)).max(-1) <= 2
                    shifted = bilinear(b, xx + cam[0], yy + cam[1])
                    camm = np.abs(a[m] - shifted).max(-1) <= 2
                    total += int(m.sum())
                    matched += int((same | camm).sum())
        self.assertGreater(total, 500)
        self.assertLess(matched / total, 0.05, f"{matched}/{total} own pixels look still or camera")

    # 3. camera pixels follow
    def test_camera_pixels_follow_integer_step(self):
        total = 0
        for kind in ("static_text", "outlines", "text_outlines"):
            for seed in range(4):
                r = self.render(kind, seed, camera=[(3.0, -2.0)] * 7)
                for t, lab, a, b, cam in steps(r):
                    m = lab == cs.LABEL_CAMERA
                    yy, xx = np.nonzero(m)
                    d = np.abs(a[m] - b[yy - 2, xx + 3].astype(np.float32)).max(-1)
                    total += int(m.sum())
                    self.assertLessEqual(float(np.percentile(d, 99.9)), 2.0, f"{kind} {seed}")
        self.assertGreater(total, 10000)

    def test_camera_pixels_follow_subpixel_step(self):
        for kind in ("static_text", "outlines", "rolling_text"):
            for seed in range(4):
                r = self.render(kind, seed)
                for t, lab, a, b, cam in steps(r):
                    mag = float(np.hypot(*cam))
                    self.assertTrue(cs.CAM_MIN <= mag <= cs.CAM_MAX + 1e-6)
                    m = lab == cs.LABEL_CAMERA
                    if m.sum() < 50:
                        continue
                    # Bilinear re-sampling of a bicubic render is only a fair ruler
                    # away from hard edges; edges are proven by the integer test.
                    m &= cs.luma_std3(a) < 20
                    if m.sum() < 50:
                        continue
                    yy, xx = np.nonzero(m)
                    d = np.abs(a[m] - bilinear(b, xx + cam[0], yy + cam[1])).max(-1)
                    still = np.abs(a[m] - b[m].astype(np.float32)).max(-1)
                    self.assertLess(float(np.median(d)), 2.5, f"{kind} {seed}")
                    self.assertLess(float((d > 10).mean()), 0.05, f"{kind} {seed}")
                    if mag >= 1.0:
                        self.assertGreater(float(np.mean(still)), float(np.mean(d)))

    def test_rolling_over_black_is_camera(self):
        found, exact = False, 0
        for seed in range(30):
            r = self.render("rolling_text", seed)
            if r.meta["render"]["background"] != "black":
                continue
            found = True
            self.assertEqual(r.meta["camera"][0][0], 0.0)
            for t, lab, a, b, cam in steps(r):
                self.assertEqual(int((lab == cs.LABEL_OWN).sum()), 0)
                m = lab == cs.LABEL_CAMERA
                self.assertGreater(int(m.sum()), 0)
                if float(cam[1]).is_integer():
                    exact += 1
                    yy, xx = np.nonzero(m)
                    d = np.abs(a[m] - b[yy + int(cam[1]), xx].astype(np.float32)).max(-1)
                    self.assertLessEqual(float(np.percentile(d, 99.9)), 2.0)
        self.assertTrue(found)
        self.assertGreater(exact, 0)

    # 4. codec round trip applied
    def test_round_trip_applied(self):
        for codec in ("x264", "mpeg2"):
            r = self.render("text_outlines", 3, codec=codec, do_codec=True)
            self.assertEqual(r.meta["codec"]["name"], codec)
            self.assertEqual(len(r.decoded), 4)
            w, h = r.meta["size"]
            for dec, ref in zip(r.decoded, r.stored_clean):
                self.assertEqual(dec.shape, (h, w, 3))
                mse = np.mean((dec.astype(np.float64) - ref.astype(np.float64)) ** 2)
                psnr = 10 * np.log10(255.0 ** 2 / max(mse, 1e-12))
                self.assertLess(psnr, 50.0, codec)
                self.assertGreater(psnr, 20.0, codec)
            for lab in r.stored_labels:
                self.assertEqual(lab.shape, (h, w))
                self.assertTrue(set(np.unique(lab)) <= {0, 1, 2, 255})
        self.assertEqual(r.meta["size"], [720, 480])

    # 5. resume + contract
    def test_resume_and_format(self):
        with tempfile.TemporaryDirectory() as td:
            out = Path(td)
            st = cs.generate(out, 2, 1, seed=5, workers=1, synthetic=(W, H), quiet=True)
            self.assertEqual(st["done"], 3, st)
            d = out / "train" / "00000"
            names = sorted(p.name for p in d.iterdir())
            self.assertEqual(names, ["frame_0.png", "frame_1.png", "frame_2.png", "frame_3.png",
                                     "label_0.png", "label_1.png", "label_2.png", "meta.json"])
            meta = json.loads((d / "meta.json").read_text())
            for key in ("size", "source", "camera", "layers", "fonts", "codec", "kind"):
                self.assertIn(key, meta)
            self.assertEqual(len(meta["camera"]), 3)
            mt = {p: p.stat().st_mtime_ns for p in out.rglob("*.png")}
            st2 = cs.generate(out, 2, 1, seed=5, workers=1, synthetic=(W, H), quiet=True)
            self.assertEqual(st2["skip"], 3, st2)
            self.assertEqual(st2["done"], 0, st2)
            self.assertEqual(mt, {p: p.stat().st_mtime_ns for p in out.rglob("*.png")})

    def test_deterministic(self):
        a = self.render(None, 11)
        b = self.render(None, 11)
        self.assertEqual(a.meta, b.meta)
        for x, y in zip(a.labels, b.labels):
            np.testing.assert_array_equal(x, y)


if __name__ == "__main__":
    unittest.main(verbosity=2)
