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


class ParseChecks(unittest.TestCase):
    """One invalid file per parse-time check (the same files go to vectors/reject/)."""
    EXPECTED = {
        "duplicate_output_name": "not unique", "output_name_is_tensor": "not unique",
        "output_consumed": "consumed by a later op", "constant_first_operand": "second operand",
        "constant_in_act": "second operand", "groups_not_dividing_cin": "divisible by groups",
        "groups_not_dividing_cout": "divisible by groups", "cin_is_not_the_input_channels": "input has",
        "two_inputs": "exactly one input", "two_outputs": "exactly one input", "scale_3": "scale",
        "scale_true": "scale", "scale_float": "scale", "trailing_bytes": "trailing bytes",
        "offset_not_aligned": "multiple of 256", "offset_beyond_file": "truncated",
        "int8_names_no_conv": "not the output of a Conv2d", "int8_missing_scale": "no scale for",
        "int8_scale_zero": "finite number above 0", "int8_scale_nan": "finite number above 0",
        "int8_scale_string": "finite number above 0"}

    def test_every_invalid_file_is_refused_for_its_reason(self):
        cases = vectors.reject_cases()
        self.assertEqual({c[0] for c in cases}, set(self.EXPECTED))
        for name, _, data in cases:
            with self.subTest(name), self.assertRaises(rpvnn.FormatError) as ctx:
                rpvnn.parse(data)
            self.assertIn(self.EXPECTED[name], str(ctx.exception), name)

    def test_the_base_model_those_files_come_from_is_valid(self):
        ops, tensors, head = vectors._valid_base()
        rpvnn.parse(vectors._pack(ops, tensors, head["inputs"], head["outputs"], head["scale"]))

    def test_valid_models_with_a_wider_input_declare_it(self):
        w = np.zeros((2, 5, 1, 1), np.float32)
        ops = [{"op": "Conv2d", "in": ["input"], "out": "output", "cin": 5, "cout": 2, "k": 1, "stride": 1, "pad": 0,
                "dilation": 1, "groups": 1, "weight": "w", "bias": None}]
        rpvnn.parse(rpvnn.pack(ops, {"w": w}, ["input"], ["output"], 1, "0" * 64, input_channels=5))
        with self.assertRaises(rpvnn.FormatError):
            rpvnn.parse(rpvnn.pack(ops, {"w": w}, ["input"], ["output"], 1, "0" * 64))   # default input has 3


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


class Int8Simulation(unittest.TestCase):
    def test_plan_keeps_first_input_and_the_residual_copy_in_fp32(self):
        for name, net, config in vectors.net_cases():
            model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
            plan = rpvnn.int8_plan(model)
            convs = [op for op in model.header["ops"] if op["op"] == "Conv2d"]
            copies = [op["out"] for op in convs if plan[op["out"]] == (False, False)]
            self.assertEqual(plan[convs[0]["out"]], (False, True), name)   # first input fp32, weights int8
            self.assertEqual(len(copies), 1 if config["scale"] == 2 and config["network_g"]["type"] == "compact" else 0, name)
            self.assertTrue(all(plan[op["out"]] == (True, True) for op in convs[1:] if op["out"] not in copies), name)

    def test_weight_scale_is_per_output_channel(self):
        w = torch.zeros(3, 2, 3, 3)
        w[0] = 1.0
        w[1] = 0.01
        scales = rpvnn.weight_scales(w)
        self.assertTrue(torch.allclose(scales, torch.tensor([1 / 127, 0.01 / 127, 1.0])))   # all-zero channel: 1.0
        q = rpvnn._fake_quant(w, scales[:, None, None, None])
        self.assertLessEqual(float((q - w).abs().max()), 1 / 127 / 2 + 1e-7)
        self.assertTrue(torch.allclose(q[1], w[1], atol=0.01 / 127 / 2 + 1e-9))   # the small channel keeps its precision

    def test_copy_convolution_is_exact_under_int8(self):
        name, net, config = next(c for c in vectors.net_cases() if c[2]["scale"] == 2 and c[2]["network_g"]["type"] == "compact")
        model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
        copy = next(o for o in model.header["ops"] if o["op"] == "Conv2d" and rpvnn.int8_plan(model)[o["out"]] == (False, False))
        x = torch.rand(1, 3, 16, 16, generator=torch.Generator().manual_seed(2))
        record = {}
        rpvnn.run(model, x, record=record)
        scales = {k: v / 127 or 1.0 for k, v in record.items()}
        scales[copy["out"]] = 1e9   # would destroy the copy if it were quantised
        self.assertTrue(bool(torch.isfinite(rpvnn.run(model, x, act_scales=scales)).all()))
        self.assertLessEqual(float((rpvnn.run(model, x, act_scales=scales) - rpvnn.run(model, x)).abs().max()), 0.5)


class Int8Header(unittest.TestCase):
    def test_scales_are_the_input_max_over_127_for_the_quantised_inputs_only(self):
        name, net, config = vectors.net_cases()[0]
        model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
        self.assertNotIn("int8", model.header)   # absent key: no int8 form
        x = torch.rand(1, 3, 40, 48, generator=torch.Generator().manual_seed(5))
        record = {}
        rpvnn.run(model, x, record=record)
        scales = rpvnn.int8_scales(model, record)
        want = {k for k, (q_in, _) in rpvnn.int8_plan(model).items() if q_in}
        self.assertEqual(set(scales), want)
        self.assertNotIn(next(o["out"] for o in model.header["ops"] if o["op"] == "Conv2d"), scales)   # first conv
        for k, s in scales.items():
            self.assertEqual(s, float(np.float32(record[k] / 127)))
        packed = rpvnn.parse(export.pack_net(net, config, "0" * 64, scales))
        self.assertEqual(packed.header["int8"], scales)   # the stored decimals read back exactly
        with torch.no_grad():
            self.assertTrue(torch.equal(rpvnn.run(packed, x, act_scales=packed.header["int8"]),
                                        rpvnn.run(model, x, act_scales=scales)))

    def test_an_all_zero_input_gets_scale_one(self):
        name, net, config = vectors.net_cases()[0]
        model = rpvnn.parse(export.pack_net(net, config, "0" * 64))
        self.assertTrue(all(s == 1.0 for s in rpvnn.int8_scales(model, {k: 0.0 for k in rpvnn.int8_plan(model)}).values()))

    def test_a_scale_for_a_convolution_with_an_fp32_input_is_accepted_but_not_required(self):
        ops, tensors, head = vectors._valid_base()
        data = vectors._pack(ops, tensors, head["inputs"], head["outputs"], head["scale"], {"c1": 0.5, "output": 0.5})
        rpvnn.parse(data)


class Vectors(unittest.TestCase):
    def test_every_vector_reproduces_through_the_interpreter(self):
        with tempfile.TemporaryDirectory() as tmp:
            index = vectors.generate(tmp)
            names = {v["name"] for v in index}
            self.assertTrue({f"net_{c}_{s}" for c in "ABCDE" for s in ("64x48", "37x53")} <= names)
            self.assertTrue({"conv3x3_32to32_67x131", "conv5x5_bias_11x9", "conv1x1_pad1_7x5",
                             "unshuffle2_conv_shuffle4_crop_scale2_7x5"} <= names)
            self.assertTrue({"conv1x1_nobias_1x1", "conv3x3_bias_1x1", "concat3_1x1", "shuffle_r4", "add_const_1_7x5",
                             "unshuffle_r4_9x7_c3", "unshuffle_shuffle_crop_r2_7x5"} <= names)
            worst = vectors.check(tmp)
            self.assertEqual(set(worst), names)
            self.assertLessEqual(max(worst.values()), 1e-5)
            total = sum(f.stat().st_size for f in Path(tmp).rglob("*") if f.is_file())
            self.assertLess(total, 20_000_000)
            listing = json.loads((Path(tmp) / "index.json").read_text())
            self.assertEqual(len(listing["vectors"]), len(names))
            self.assertEqual(len(vectors.check_rejects(tmp)), len(listing["reject"]))
            self.assertTrue(all(r["reason"] for r in listing["reject"]))
            with_int8 = {v["name"] for v in listing["vectors"] if "output_int8" in v}
            self.assertTrue({f"net_{c}_{s}" for c in "ABCDE" for s in ("64x48", "37x53")} <= with_int8)
            self.assertTrue({"conv3x3_32to32_67x131", "conv1x1_bias_7x5", "conv5x5_bias_11x9"} <= with_int8)
            for v in listing["vectors"]:   # the file and the index agree on which vectors have int8
                model = rpvnn.read(Path(tmp) / v["model"])
                self.assertEqual("int8" in model.header, v["name"] in with_int8, v["name"])
                self.assertEqual((Path(tmp) / v["dir"] / "output-int8.f32").exists(), v["name"] in with_int8)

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


class Verdict(unittest.TestCase):
    @staticmethod
    def case(role, kind, crf, psnr, lpips):
        r = {m: {"psnr_y": p, "ssim_y": 0.9, "lpips": l, "flicker": 0.1} for m, (p, l) in {
            "classic": (30.0, 0.20), "B@1": (psnr, lpips), "C@1": (30.5, 0.19)}.items()}
        return {"id": 0, "role": role, "kind": kind, "crf": crf, "results": r}

    def test_summary_is_per_role_and_the_rule_only_reads_anime(self):
        cases = [self.case("heldout-anime", "1x", 28, 31.2, 0.15), self.case("heldout-anime", "1x", 32, 31.2, 0.15),
                 self.case("heldout-anime", "1x", 23, 20.0, 0.9),                    # CRF 23: outside the rule
                 self.case("heldout-film", "1x", 28, 40.0, 0.01)]                    # the film must not leak in
        summary = lab_eval.summarise(cases)
        self.assertEqual(set(summary), {"heldout-anime", "heldout-film"})
        rule = {m: (round(d, 2), round(p), ok) for m, d, p, ok in lab_eval.pass_rule(summary, ["B@1", "C@1"])}
        self.assertEqual(rule["B@1"], (1.2, -25, True))
        self.assertEqual(rule["C@1"], (0.5, -5, False))

    def test_rule_fails_when_only_one_of_the_two_conditions_holds(self):
        summary = lab_eval.summarise([self.case("heldout-anime", "1x", 28, 31.5, 0.19)])   # +1.5 dB, only -5% LPIPS
        self.assertFalse(lab_eval.pass_rule(summary, ["B@1"])[0][3])

    def test_report_states_the_rule_and_labels_the_film(self):
        cases = [self.case("heldout-anime", "1x", 28, 31.2, 0.15), self.case("heldout-film", "1x", 28, 29.0, 0.3)]
        for c in cases:
            c["classic"] = {"source": "probe", "unmeasured_frames": 0, "step_mean": 10.0, "step_min": 9.0,
                            "step_max": 11.0, "strength_mean": 0.5}
            c.update(episode="e", k=0, codec="x264")
        summary = lab_eval.summarise(cases)
        text = lab_eval.markdown({"name": "t", "frames": 1, "clips": 1, "size": "1x1", "cases": cases, "summary": summary,
                                  "pass_rule": [list(r) for r in lab_eval.pass_rule(summary, ["B@1", "C@1"])]})
        self.assertIn("| B@1 | +1.20 | -25% | PASS |", text)
        self.assertIn("B or C passes: YES (B@1)", text)
        self.assertIn("film (not part of the verdict)", text)
        self.assertNotIn("what the player does", text)

    def test_blind_panels_hide_target_input_and_int8(self):
        names = {"target": 0, "today": 0, "catmull-rom": 0, "classic": 0, "lanczos": 0, "yardstick": 0, "A@1": 0,
                 "A@1-int8": 0}
        self.assertEqual(lab_eval.blind_panels(names), ["A@1", "classic", "lanczos", "yardstick"])

    def test_crop_plan_is_ten_anime_crops_at_crf_28_32_spread_over_episodes(self):
        clips = [{"role": "heldout-anime", "episode": f"e{i // 2}"} for i in range(6)] + [{"role": "heldout-film", "episode": "f"}]
        plan = lab_eval.plan_crops(clips, ["x264", "x265"], [23, 28, 32], ("1x", "2x"), 10)
        self.assertEqual(sum(plan.values()), 10)
        self.assertTrue(all(clips[i]["role"] == "heldout-anime" and crf in (28, 32) for (i, _, _, crf) in plan))
        self.assertEqual({clips[i]["episode"] for (i, *_rest) in plan}, {"e0", "e1", "e2"})

    def test_crops_carry_only_letters_and_the_key_stays_out_of_the_folder(self):
        rng = np.random.default_rng(0)
        panels = {m: rng.integers(0, 255, (240, 320, 3), dtype=np.uint8) for m in
                  ("target", "classic", "B@1", "B@1-int8", "today", "lanczos")}
        key = {}
        with tempfile.TemporaryDirectory() as tmp:
            import random as pyrandom
            n = lab_eval.write_crops(Path(tmp), 0, panels, 2, pyrandom.Random(1), key, {"kind": "2x"})
            files = sorted(p.name for p in (Path(tmp) / "crops").iterdir())
            self.assertEqual(n, 2)
            self.assertEqual(files, ["crop01.png", "crop02.png"])   # neutral names, nothing but the folder's PNGs
            for entry in key.values():
                self.assertEqual(sorted(entry["panels"].values()), ["B@1", "classic", "lanczos"])
                self.assertEqual(list(entry["panels"]), ["A", "B", "C"])
            self.assertFalse(list(Path(tmp).rglob("key*.json")))

    def test_alignment_check_accepts_aligned_and_rejects_shifted_frames(self):
        w, h, n = 96, 64, 4
        rng = np.random.default_rng(3)
        luma = [cv2_smooth(rng.integers(0, 255, (h, w), dtype=np.uint8)) for _ in range(n + 1)]
        frame = lambda y: np.concatenate([y.ravel(), np.full(w * h // 2, 128, np.uint8)])  # noqa: E731
        target = [frame(y) for y in luma[:n]]
        ok = [frame(y) for y in luma[:n]]
        lab_eval.check_frame_alignment(target, ok, w, h, w, h, "1x", n, "ok")
        late = [target[min(t + 1, n - 1)] for t in range(n)]   # every degraded frame shows the next target
        with self.assertRaises(SystemExit):
            lab_eval.check_frame_alignment(target, late, w, h, w, h, "1x", n, "shifted")

    def test_alignment_check_ignores_a_neighbour_that_is_nearly_the_same_drawing(self):
        # A held drawing with a little source noise: the codec repeats the previous picture, so the degraded frame
        # sits closer to the previous target than to its own. That is not a shift.
        w, h = 96, 64
        rng = np.random.default_rng(5)
        base = cv2_smooth(rng.integers(0, 255, (h, w), dtype=np.uint8)).astype(np.int16)
        noisy = lambda s: np.clip(base + np.random.default_rng(s).integers(-2, 3, (h, w)), 0, 255).astype(np.uint8)  # noqa: E731
        frame = lambda y: np.concatenate([y.ravel(), np.full(w * h // 2, 128, np.uint8)])  # noqa: E731
        target = [frame(noisy(s)) for s in (1, 2, 3)]
        held = [target[0], target[0], target[0]]   # every degraded frame is the first picture again
        lab_eval.check_frame_alignment(target, held, w, h, w, h, "1x", 3, "held")


def cv2_smooth(a):
    import cv2
    return cv2.GaussianBlur(a, (0, 0), 2)


if __name__ == "__main__":
    unittest.main()
