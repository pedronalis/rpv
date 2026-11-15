"""Tests of export, the .rpvnn container, the interpreter, the vectors and the metrics (CPU only).

    CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_partb.py
"""
import json
import math
import struct
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import eval as lab_eval  # noqa: E402
import export  # noqa: E402
import rpvnn  # noqa: E402
import vectors  # noqa: E402

torch.set_num_threads(2)


def tiny_model():
    w = np.arange(3 * 3 * 3 * 3, dtype=np.float32).reshape(3, 3, 3, 3) / 100
    ops = [{"op": "Conv2d", "in": ["input"], "out": "output", "cin": 3, "cout": 3, "k": 3, "stride": 1, "pad": 1,
            "dilation": 1, "groups": 1, "weight": "w", "bias": "b"}]
    return rpvnn.pack(ops, {"w": w, "b": np.ones(3, np.float32)}, ["input"], ["output"], 1, "0" * 64)


class Container(unittest.TestCase):
    def test_round_trip_and_alignment(self):
        data = tiny_model()
        model = rpvnn.parse(data)
        self.assertEqual(data[:8], b"RPVNN\0\x01\0")
        (hlen,) = struct.unpack_from("<I", data, 8)
        self.assertEqual((12 + hlen) % 256, 0)
        self.assertEqual(set(model.tensors), {"w", "b"})
        self.assertEqual(model.tensors["w"].shape, (3, 3, 3, 3))
        self.assertEqual(float(model.tensors["w"][2, 2, 2, 2]), float(np.float32(80 / 100)))
        for t in model.header["tensors"]:
            self.assertEqual(t["offset"] % 256, 0)
            self.assertEqual(t["dtype"], "f32")
        self.assertEqual(model.header["domain"], "ycbcr444-coded")
        self.assertEqual(model.header["scale"], 1)

    def test_truncation_and_corruption_are_errors(self):
        data = tiny_model()
        for cut in (0, 5, 11, 12, 100, len(data) - 1):
            with self.assertRaises(rpvnn.FormatError, msg=f"cut at {cut}"):
                rpvnn.parse(data[:cut])
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(b"RPVNN\0\x01\x01" + data[8:])
        bad = bytearray(data)
        bad[8:12] = struct.pack("<I", len(data))   # header length beyond the file
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(bytes(bad))
        text = data.replace(b'"Conv2d"', b'"Conv9d"')
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(text)

    def test_graph_checks(self):
        ops = [{"op": "Add", "in": ["input", "missing"], "out": "output"}]
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(rpvnn.pack(ops, {}, ["input"], ["output"], 1, "0" * 64))
        ops = [{"op": "Act", "in": ["input"], "out": "output", "kind": "sigmoid"}]
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(rpvnn.pack(ops, {}, ["input"], ["output"], 1, "0" * 64))


class Networks(unittest.TestCase):
    def test_interpreter_equals_torch_for_every_pilot_architecture(self):
        for name, net, config in vectors.net_cases():
            model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
            allowed = {"Conv2d", "PixelShuffle", "PixelUnshuffle", "Act", "Add", "Mul", "Concat"}
            self.assertLessEqual({op["op"] for op in model.header["ops"]}, allowed)
            for h, w in ((48, 64), (37, 53)):   # even and odd sizes (reflection padding and crop)
                x = torch.rand(1, 3, h, w, generator=torch.Generator().manual_seed(3))
                with torch.no_grad():
                    want = net(x)
                got = rpvnn.run(model, x)
                self.assertEqual(got.shape, want.shape, name)
                self.assertLessEqual(float((got - want).abs().max()), 1e-5, name)

    def test_int8_runs_and_differs_from_fp32(self):
        name, net, config = vectors.net_cases()[0]
        model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
        x = torch.rand(1, 3, 40, 48, generator=torch.Generator().manual_seed(5))
        record = {}
        fp32 = rpvnn.run(model, x, record=record)
        scales = {k: v / 127 for k, v in record.items()}
        int8 = rpvnn.run(model, x, act_scales=scales)
        self.assertTrue(bool(torch.isfinite(int8).all()))
        self.assertGreater(float((int8 - fp32).abs().max()), 0.0)


class Vectors(unittest.TestCase):
    def test_every_vector_reproduces_through_the_interpreter(self):
        with tempfile.TemporaryDirectory() as tmp:
            index = vectors.generate(tmp)
            names = {v["name"] for v in index}
            self.assertTrue({f"net_{c}_64x48" for c in "ABCDE"} <= names)
            self.assertTrue({"conv1x1_nobias_1x1", "conv3x3_bias_1x1", "concat3_1x1", "shuffle_r4", "add_const_1_7x5",
                             "unshuffle_r4_9x7_c3", "unshuffle_shuffle_crop_r2_7x5"} <= names)
            worst = vectors.check(tmp)
            self.assertEqual(set(worst), names)
            self.assertLessEqual(max(worst.values()), 1e-5)
            total = sum(f.stat().st_size for f in Path(tmp).rglob("*") if f.is_file())
            self.assertLess(total, 20_000_000)
            self.assertEqual(len(json.loads((Path(tmp) / "index.json").read_text())["vectors"]), len(names))

    def test_vectors_are_deterministic(self):
        with tempfile.TemporaryDirectory() as a, tempfile.TemporaryDirectory() as b:
            ia, ib = vectors.generate(a), vectors.generate(b)
            self.assertEqual([v["model_sha256"] for v in ia], [v["model_sha256"] for v in ib])


class Metrics(unittest.TestCase):
    def test_psnr(self):
        a = np.full((16, 16), 100, np.uint8)
        self.assertEqual(lab_eval.psnr_y(a, a), math.inf)
        self.assertAlmostEqual(lab_eval.psnr_y(a, a + 5), 20 * math.log10(255 / 5), places=9)

    def test_ssim(self):
        rng = np.random.default_rng(0)
        a = rng.integers(0, 256, (48, 48)).astype(np.uint8)
        self.assertAlmostEqual(lab_eval.ssim_y(a, a), 1.0, places=12)
        noisy = np.clip(a.astype(int) + rng.integers(-20, 20, a.shape), 0, 255).astype(np.uint8)
        self.assertLess(lab_eval.ssim_y(a, noisy), 0.99)

    def test_flicker(self):
        f = lab_eval.Flicker()
        for _ in range(5):
            f.add(np.full((4, 4), 3.0, np.float32))   # a constant error does not flicker
        self.assertEqual(f.value, 0.0)
        g = lab_eval.Flicker()
        for e in (0.0, 2.0, 0.0, 2.0):
            g.add(np.full((4, 4), e, np.float32))
        self.assertAlmostEqual(g.value, 2.0)

    def test_enlarge_keeps_flat_pictures_and_doubles_the_size(self):
        flat = np.full((7, 9, 3), 77, np.uint8)
        for kernel in ("catmull", "lanczos"):
            out = lab_eval.enlarge2x(flat, kernel)
            self.assertEqual(out.shape, (14, 18, 3))
            self.assertTrue((out == 77).all())

    def test_colour_round_trip(self):
        rgb = np.random.default_rng(1).random((64, 1, 3)).astype(np.float32)
        back = lab_eval.ycc_to_rgb(lab_eval.rgb_to_ycc(rgb))
        self.assertLessEqual(float(np.abs(back - rgb).max()), 0.015)   # one code of Cb/Cr is about 0.008
        white = lab_eval.ycc_to_rgb(np.array([[[235, 128, 128]]], np.uint8))
        self.assertTrue(np.allclose(white, 1.0, atol=1e-6))


if __name__ == "__main__":
    unittest.main()
