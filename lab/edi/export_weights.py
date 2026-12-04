#!/usr/bin/env python3
"""Export the fitted k=7 edge-directed weights and the Rust parity fixtures.

Writes crates/rpv-image/src/edi_weights.bin and crates/rpv-image/tests/fixtures/edi/*, prints the
weights file SHA-256 (it is pinned in crates/rpv-image/src/edi.rs).

edi_weights.bin, little-endian:
  0   8 bytes  magic "RPVEDI01"
  8   u32      kernel size k (7)
  12  u32      angle buckets (24)
  16  u32      strength buckets (3)
  20  u32      coherence buckets (3)
  24  f64 x2   strength thresholds (structure-tensor strength, 8-bit codes)
  40  f64 x2   coherence thresholds
  56  f32 x (angles*strengths*coherences) * 4 * k*k  weights, indexed
      [bucket][output][tap]: bucket = (angle * strengths + strength) * coherences + coherence,
      output = 2 * dy + dx (the 2x2 block of one source pixel, row-major), tap row-major over the
      k x k patch (patch mean removed, mean added back).
Fixtures: <name>.in (u8, w*h row-major) and <name>.out (f32 LE, 2w*2h) = edi_2x + 3x3 limit.
"""
import hashlib
import struct
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import trial  # noqa: E402

ROOT = trial.ROOT
K = 7
FIXTURES = ROOT / "crates/rpv-image/tests/fixtures/edi"
SIZES = {"lines": (61, 47), "curves": (59, 45), "ramp": (63, 49)}


def coverage(dist, half):
    return np.clip(half + 0.5 - dist, 0.0, 1.0)


def pic_lines(rng, w, h):
    img = np.full((h, w), 40.0)
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float64)
    for i in range(14):
        ang = np.pi * i / 14 + rng.uniform(-0.05, 0.05)
        cx, cy = rng.uniform(5, w - 5), rng.uniform(5, h - 5)
        half = [0.5, 1.0, 1.5, 2.0][i % 4]
        d = np.abs((xx - cx) * np.sin(ang) - (yy - cy) * np.cos(ang))
        t = (xx - cx) * np.cos(ang) + (yy - cy) * np.sin(ang)
        cov = coverage(d, half) * (np.abs(t) < rng.uniform(10, 24))
        img = img * (1 - cov) + rng.uniform(120, 250) * cov
    return img


def pic_curves(rng, w, h):
    img = np.full((h, w), 200.0)
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float64)
    for _ in range(4):
        cx, cy, r = rng.uniform(8, w - 8), rng.uniform(8, h - 8), rng.uniform(3, 9)
        cov = coverage(np.hypot(xx - cx, yy - cy), r)
        img = img * (1 - cov) + rng.uniform(10, 90) * cov
    for _ in range(3):
        cx, cy, r = rng.uniform(10, w - 10), rng.uniform(10, h - 10), rng.uniform(8, 18)
        a0 = rng.uniform(0, 2 * np.pi)
        arc = (np.mod(np.arctan2(yy - cy, xx - cx) - a0, 2 * np.pi) < rng.uniform(2.0, 4.5)).astype(float)
        cov = coverage(np.abs(np.hypot(xx - cx, yy - cy) - r), rng.choice([0.5, 1.0, 1.5])) * arc
        img = img * (1 - cov) + rng.uniform(10, 120) * cov
    return img


def pic_ramp(rng, w, h):
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float64)
    img = 30 + 190 * (0.7 * xx / (w - 1) + 0.3 * yy / (h - 1)) + rng.normal(0, 2.0, (h, w))
    img[:, :7] = 16.0
    img[:, w - 7:] = 16.0
    return img


def main():
    npz = trial.OUT / f"weights-k{K}.npz"
    z = np.load(npz)
    W = np.ascontiguousarray(z["W"], dtype="<f4")
    assert W.shape == (trial.NB, 4, K * K), W.shape
    s_thr, c_thr = [float(x) for x in z["s_thr"]], [float(x) for x in z["c_thr"]]
    blob = (b"RPVEDI01" + struct.pack("<IIII", K, trial.ANGLES, trial.STRENGTHS, trial.COHERENCES)
            + struct.pack("<4d", *s_thr, *c_thr) + W.tobytes())
    dest = ROOT / "crates/rpv-image/src/edi_weights.bin"
    dest.write_bytes(blob)
    print(f"{dest} {len(blob)} bytes sha256 {hashlib.sha256(blob).hexdigest()}")

    Wd, thr, _ = trial.load_weights(K)
    FIXTURES.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(20261115)
    for name, (w, h) in SIZES.items():
        img = {"lines": pic_lines, "curves": pic_curves, "ramp": pic_ramp}[name](rng, w, h)
        s = np.clip(np.round(img), 0, 255)
        out = trial.edi_2x(s, Wd, thr, K)
        assert out.shape == (2 * h, 2 * w)
        (FIXTURES / f"{name}.in").write_bytes(s.astype(np.uint8).tobytes())
        (FIXTURES / f"{name}.out").write_bytes(out.astype("<f4").tobytes())
        print(f"fixture {name} {w}x{h} out range {out.min():.2f}..{out.max():.2f}")


if __name__ == "__main__":
    main()
