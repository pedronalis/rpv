"""Tests of the int8-simulating training forward (qat.py), CPU, random weights, small tiles.

    CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_qat.py
"""
import copy
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import torch
from safetensors.torch import load_file, save_file

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "trainer"))
import eval as lab_eval  # noqa: E402
import export  # noqa: E402
import qat  # noqa: E402
import rpvnn  # noqa: E402
import vectors  # noqa: E402

torch.set_num_threads(2)
SHAPES = ("D", "C", "E", "B")   # compact 2x, compact 1x, spanf3 2x and 1x (unshuffle)


def case(letter):
    name, net, config = next(c for c in vectors.net_cases() if c[0].startswith(f"net_{letter}_"))
    return net, config


def input_of(h, w, seed=4):
    return torch.rand(1, 3, h, w, generator=torch.Generator().manual_seed(seed))


class Equivalence(unittest.TestCase):
    def test_train_forward_equals_the_int8_interpreter_with_frozen_scales(self):
        for letter in SHAPES:
            net, config = case(letter)
            model = rpvnn.parse(export.pack_net(net, config))   # eval form; the QAT forward is the train form of `net`
            plan = rpvnn.int8_plan(model)
            graph_convs = [op["out"] for op in model.header["ops"] if op["op"] == "Conv2d" and plan[op["out"]] != (False, False)]
            qat.enable(net)
            modules = qat.quantised_convs(net)
            self.assertEqual(len(modules), len(graph_convs), letter)
            for h, w in ((24, 32), (21, 27)):
                x = input_of(h, w)
                record = {}
                rpvnn.run(model, x, record=record)
                # 0.6 of the real maximum: part of the activations is clipped, so the clamp is covered too
                scales = {name: 0.6 * record[name] / 127 for name in graph_convs}
                for module, name in zip(modules, graph_convs):
                    module.act_max.fill_(127 * scales[name])
                qat.freeze(net).train()
                got = net(x)
                want = rpvnn.run(model, x, act_scales=scales)
                self.assertEqual(got.shape, want.shape, letter)
                # float32 (train) and float64 (interpreter) sums can put a value on a rounding tie into the other
                # int8 code: at 21x27 one flipped code moves a few outputs by 1.3e-4; a quarter of an output code is 1e-3
                self.assertLessEqual(float((got - want).abs().max()), 1e-3, f"{letter} {h}x{w}")
                self.assertGreater(float((want - rpvnn.run(model, x)).abs().max()), 1e-4, letter)   # int8 is not a no-op

    def test_first_convolution_keeps_a_float_input(self):
        net, _ = case("D")
        qat.enable(net)
        first, second = qat.quantised_convs(net)[:2]
        self.assertTrue(first.qat_first)
        self.assertFalse(second.qat_first)
        net.train()(input_of(16, 16))
        self.assertEqual(float(first.act_max), 0.0)   # never measured: its input is not quantised
        self.assertGreater(float(second.act_max), 0.0)


class ActivationMax(unittest.TestCase):
    def test_first_batch_sets_it_then_a_moving_average_of_the_batch_maximum(self):
        net, _ = case("D")
        qat.enable(net)
        conv = qat.quantised_convs(net)[1]
        net.train()
        seen = []
        conv.register_forward_pre_hook(lambda module, args: seen.append(float(args[0].detach().abs().max())))
        net(input_of(16, 16, 1))
        self.assertAlmostEqual(float(conv.act_max), seen[0], places=6)
        net(input_of(16, 16, 2) * 0.5)
        self.assertAlmostEqual(float(conv.act_max), 0.99 * seen[0] + 0.01 * seen[1], places=6)
        before = float(conv.act_max)
        qat.freeze(net)
        net(input_of(16, 16, 3))
        self.assertEqual(float(conv.act_max), before)
        net.eval()(input_of(16, 16, 3))   # eval never updates either
        self.assertEqual(float(conv.act_max), before)


class Unchanged(unittest.TestCase):
    def test_state_dict_eval_forward_and_strict_loading_are_the_same_as_without_qat(self):
        for letter in ("D", "E"):
            net, config = case(letter)
            plain = copy.deepcopy(net)
            qat.enable(net)
            self.assertEqual(list(net.state_dict()), list(plain.state_dict()), letter)
            self.assertFalse(any(k.endswith("act_max") for k in net.state_dict()))
            x = input_of(24, 32)
            with torch.no_grad():
                self.assertTrue(torch.equal(net.eval()(x), plain.eval()(x)), letter)
            net.load_state_dict(plain.state_dict(), strict=True)
            plain.load_state_dict(net.state_dict(), strict=True)

    def test_a_plain_network_has_no_qat_state(self):
        net, _ = case("E")
        self.assertFalse(any("act_max" in k for k, _ in net.named_buffers()))
        self.assertFalse(any(isinstance(m, (qat.QConv2d, qat.QConv3XC)) for m in net.modules()))


class Training(unittest.TestCase):
    def test_gradients_reach_every_trainable_weight(self):
        for letter in ("D", "E"):
            net, _ = case(letter)
            qat.enable(net).train()
            net(input_of(24, 32)).square().mean().backward()
            for name, p in net.named_parameters():
                if p.requires_grad:
                    self.assertIsNotNone(p.grad, f"{letter} {name}")
                    self.assertTrue(bool(torch.isfinite(p.grad).all()), f"{letter} {name}")

    def test_the_ema_copy_of_the_trainer_follows_the_buffers_and_exports(self):
        from ema_pytorch import EMA
        net, config = case("E")
        qat.enable(net).train()
        ema = EMA(net, beta=0.99, update_after_step=0, allow_different_devices=True)
        net(input_of(24, 32))
        ema.update()
        self.assertTrue(any(isinstance(m, qat.QConv3XC) for m in ema.ema_model.modules()))
        ema.ema_model.eval()
        export.pack_net(ema.ema_model, config)   # the EMA copy is the one exported

    def test_registered_types_build_qat_networks_and_a_qat_checkpoint_loads_strictly_in_the_export(self):
        from traiNNer.archs import build_network
        qat.register()
        qat.register()   # idempotent
        for letter, kind in (("D", "compact_qat"), ("E", "spanf3_qat")):
            _, config = case(letter)
            config = copy.deepcopy(config)
            config["network_g"]["type"] = kind
            net = build_network({**config["network_g"], "scale": config["scale"]})
            self.assertTrue(any(isinstance(m, (qat.QConv2d, qat.QConv3XC)) for m in net.modules()), kind)
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "net_g_ema_5.safetensors"
                save_file({k: v.contiguous() for k, v in net.state_dict().items()}, str(path))
                self.assertEqual(set(load_file(str(path))), set(export.build_net(config).state_dict()))
                exported = export.load_checkpoint(export.build_net(config), path)
                worst, ok = export.prove(exported, export.pack_net(exported, config))
                self.assertTrue(ok, worst)


class Configs(unittest.TestCase):
    def test_eval_finds_the_config_of_a_two_letter_experiment(self):
        for name, scale in (("Dq", 2), ("Eq", 2), ("F", 1), ("G", 1), ("R2", 2), ("R1a", 1), ("R1b", 1), ("R2L", 2), ("R1L", 1), ("R1S", 1), ("R2K", 2)):
            config = export.load_config(HERE / "configs" / f"{name}.yml")
            self.assertEqual(config["name"], f"rpv-{name}")
            self.assertEqual(config["scale"], scale)
            with tempfile.TemporaryDirectory() as tmp:
                folder = Path(tmp) / f"rpv-{name}" / "models"
                folder.mkdir(parents=True)
                path = folder / "net_g_ema_5.safetensors"
                save_file({k: v.contiguous() for k, v in export.build_net(config).state_dict().items()}, str(path))
                label, model = lab_eval.load_net(str(path), Path(tmp) / "out")
                self.assertEqual(label, f"{name}@5")
                self.assertEqual(model.header["scale"], scale)

    def test_the_new_configs_differ_from_their_sources_only_where_the_brief_says(self):
        def flat(name):
            return export.load_config(HERE / "configs" / f"{name}.yml")
        for new, old in (("Dq", "D"), ("Eq", "E")):
            a, b = flat(new), flat(old)
            self.assertEqual(a["network_g"]["type"], b["network_g"]["type"] + "_qat")
            self.assertEqual(a["path"]["pretrain_network_g"], f"experiments/rpv-{old}/models/net_g_ema_100000.safetensors")
            self.assertEqual((a["train"]["total_iter"], a["train"]["optim_g"]["lr"]), (300000, 1e-4))
            self.assertEqual((a["train"]["scheduler"]["milestones"], a["train"]["scheduler"]["gamma"]), ([150000, 240000], 0.5))
            self.assertEqual({**a["network_g"], "type": ""}, {**b["network_g"], "type": ""})
        self.assertEqual((flat("F")["network_g"]["num_feat"], flat("F")["network_g"]["num_conv"]), (24, 6))
        self.assertEqual((flat("G")["network_g"]["num_feat"], flat("G")["network_g"]["num_conv"]), (16, 12))
        for name in ("F", "G"):
            self.assertEqual(flat(name)["train"]["total_iter"], 100000)
            self.assertNotIn("pretrain_network_g", flat(name)["path"])

    def test_eval_picks_the_newest_checkpoint_of_an_r_experiment(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "trainer/experiments/rpv-R1a/models"
            folder.mkdir(parents=True)
            for iteration in (5000, 20000, 9000):
                (folder / f"net_g_ema_{iteration}.safetensors").write_bytes(b"")
            with mock.patch.object(lab_eval, "HERE", Path(tmp)):
                self.assertEqual(lab_eval.newest_checkpoint("R1a"), str(folder / "net_g_ema_20000.safetensors"))

    def test_the_r_configs_differ_from_their_sources_only_in_the_pinned_keys(self):
        def flat(node, prefix=""):
            if isinstance(node, dict):
                return {k: v for key, sub in node.items() for k, v in flat(sub, f"{prefix}{key}.").items()}
            return {prefix[:-1]: node}
        common = {"name", "datasets.train.dataroot_gt", "path.pretrain_network_g"}
        for new, old, extra, pretrain in (
                ("R2", "Dq", {"train.total_iter", "train.scheduler.milestones"}, "rpv-Dq/models/net_g_ema_300000"),
                ("R1a", "C", {"network_g.type", "train.optim_g.lr"}, "rpv-C/models/net_g_ema_100000"),
                ("R1b", "F", {"network_g.type", "train.optim_g.lr"}, "rpv-F/models/net_g_ema_100000")):
            with self.subTest(new):
                a, b = (flat(export.load_config(HERE / "configs" / f"{n}.yml")) for n in (new, old))
                self.assertEqual({k for k in a.keys() | b.keys() if a.get(k, "absent") != b.get(k, "absent")},
                                 common | extra)
                self.assertEqual(a["name"], f"rpv-{new}")
                self.assertEqual(a["datasets.train.dataroot_gt"], ["/media/SSD/IA/rpv-nn/anime/hr-redraw"])
                self.assertEqual(a["path.pretrain_network_g"], f"experiments/{pretrain}.safetensors")
                self.assertEqual((a["network_g.type"], a["train.total_iter"], a["train.optim_g.lr"]),
                                 ("compact_qat", 100000, 1e-4))
                self.assertEqual(a["train.scheduler.milestones"], [60000, 85000])
                self.assertEqual([(x["type"], x["loss_weight"]) for x in a["train.losses"]],
                                 [("charbonnierloss", 1.0), ("mssimloss", 0.1)])

    def test_the_long_config_differs_from_its_pilot_only_in_length_and_start(self):
        for long, pilot in (("R2L", "R2"), ("R1L", "R1b"), ("R1S", "R1a")):
            with self.subTest(long):
                a, b = (export.load_config(HERE / "configs" / f"{n}.yml") for n in (long, pilot))
                self.assertEqual((a["name"], a["path"]["pretrain_network_g"], a["train"]["total_iter"]),
                                 (f"rpv-{long}", f"experiments/rpv-{pilot}/models/net_g_ema_100000.safetensors", 800000))
                self.assertEqual(a["train"]["scheduler"]["milestones"], [400000, 600000, 720000])
                a["name"], a["path"]["pretrain_network_g"] = b["name"], b["path"]["pretrain_network_g"]
                a["train"]["total_iter"], a["train"]["scheduler"]["milestones"] = 100000, [60000, 85000]
                self.assertEqual(a, b)

    def test_the_corrected_target_configs_differ_from_r2l_only_in_the_pinned_keys(self):
        def flat(node, prefix=""):
            if isinstance(node, dict):
                return {k: v for key, sub in node.items() for k, v in flat(sub, f"{prefix}{key}.").items()}
            return {prefix[:-1]: node}
        r2l = flat(export.load_config(HERE / "configs" / "R2L.yml"))
        for name, folder in (("R2T1", "hr-redraw-t1"), ("R2T2", "hr-redraw-t2")):
            with self.subTest(name):
                a = flat(export.load_config(HERE / "configs" / f"{name}.yml"))
                self.assertEqual({k for k in a.keys() | r2l.keys() if a.get(k, "absent") != r2l.get(k, "absent")},
                                 {"name", "datasets.train.dataroot_gt", "path.pretrain_network_g", "train.optim_g.lr",
                                  "train.scheduler.milestones", "train.total_iter"})
                self.assertEqual((a["name"], a["datasets.train.dataroot_gt"], a["path.pretrain_network_g"]),
                                 (f"rpv-{name}", [f"/media/SSD/IA/rpv-nn/anime/{folder}"],
                                  "experiments/rpv-R2L/models/net_g_ema_800000.safetensors"))
                self.assertEqual((a["train.optim_g.lr"], a["train.scheduler.milestones"], a["train.total_iter"]),
                                 (5e-5, [50000, 80000], 100000))

    def test_each_r_pretrain_checkpoint_exists_and_loads_strictly_into_compact_qat(self):
        from traiNNer.archs import build_network
        qat.register()
        for name in ("R2", "R1a", "R1b", "R2L", "R1L", "R1S", "R2T1", "R2T2"):
            with self.subTest(name):
                config = export.load_config(HERE / "configs" / f"{name}.yml")
                path = HERE / "trainer" / config["path"]["pretrain_network_g"]
                self.assertTrue(path.exists(), path)
                net = build_network({**config["network_g"], "scale": config["scale"]})
                self.assertTrue(any(isinstance(m, qat.QConv2d) for m in net.modules()))
                net.load_state_dict(load_file(str(path)), strict=True)


if __name__ == "__main__":
    unittest.main()
