"""Chroma siting of the 2x degradation recipe (CPU only).

    CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_degrade.py
"""
import subprocess
import sys
import unittest
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import degrade  # noqa: E402

W, H = 256, 128
C0 = 64   # first high chroma column of the source


def old_filter(recipe, w, h):
    """The recipe's filter string before the chroma positions were added."""
    return degrade.downscale_filter(recipe, w, h).replace(":" + degrade.CHROMA_POS, "")


def edge_after(vf):
    """Sub-pixel x of a vertical chroma edge (in lq luma pixels) after filter + chroma upsampling."""
    y = np.full((H, W), 128, np.uint8)
    u = np.full((H // 2, W // 2), 60, np.uint8)
    u[:, C0:] = 200
    v = np.full((H // 2, W // 2), 128, np.uint8)
    raw = np.concatenate([y.ravel(), u.ravel(), v.ravel()]).tobytes()
    cmd = [degrade.FFMPEG, "-v", "error", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{W}x{H}", "-i", "-",
           "-vf", vf, "-pix_fmt", "yuv420p", "-f", "rawvideo", "-"]
    out = subprocess.run(cmd, input=raw, capture_output=True, check=True).stdout
    frame = np.frombuffer(out, np.uint8)
    _, lu, _ = degrade.planes(frame, W // 2, H // 2)
    up = degrade.upsample_chroma(lu)[H // 4]
    grad = np.diff(up)   # signed: filter ringing then cancels instead of pulling the centroid
    xs = np.arange(len(grad)) + 0.5
    return float((grad * xs).sum() / grad.sum())


# Source edge sits between chroma samples C0-1 and C0, i.e. at luma x = 2*C0 - 1; an exact reduction by 2 maps
# source x to (x + 0.5) / 2 - 0.5 in lq luma pixels.
EXPECTED = ((2 * C0 - 1) + 0.5) / 2 - 0.5


def recipe(**kw):
    base = {"fake_hd": False, "fake_hd_height": 540, "fake_hd_filter": "bicubic", "down_filter": "bicubic"}
    base.update(kw)
    return base


class ChromaSiting(unittest.TestCase):
    def test_plain_downscale_lands_on_the_exact_reduction(self):
        for f in ("bicubic", "bilinear", "lanczos", "area"):
            vf = degrade.downscale_filter(recipe(down_filter=f), W, H)
            self.assertLess(abs(edge_after(vf) - EXPECTED), 0.05, f)

    def test_fake_hd_path(self):
        vf = degrade.downscale_filter(recipe(fake_hd=True, fake_hd_height=240), W, H)
        self.assertIn(degrade.CHROMA_POS, vf.split(",")[0])
        self.assertLess(abs(edge_after(vf) - EXPECTED), 0.05)

    def test_old_filter_string_fails(self):
        vf = old_filter(recipe(), W, H)
        self.assertGreater(abs(edge_after(vf) - EXPECTED), 0.05)


if __name__ == "__main__":
    unittest.main()
