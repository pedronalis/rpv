"""Deterministic fp32 CPU test vectors for the Rust engine: every allowed op, its edge cases, and one end-to-end
vector per pilot architecture (random weights, input 64x48).

    vectors.py <out_dir>        # e.g. target/phase9/vectors; generated, not committed

Each vector is a directory with `model.rpvnn`, `input.f32` and `output.f32` (raw little-endian float32, NCHW);
`index.json` lists them. The references come from torch directly (functional ops, or the trainer's own forward
for the networks), never from the interpreter in rpvnn.py, which only has to reproduce them.
"""
import hashlib
import json
import sys
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import export  # noqa: E402
import rpvnn  # noqa: E402

NO_MANIFEST = "0" * 64


def gen(name):
    return torch.Generator().manual_seed(int.from_bytes(hashlib.sha256(name.encode()).digest()[:4], "big"))


def rand(name, *shape, scale=1.0):
    return (torch.randn(*shape, generator=gen(name)) * scale).float()


def conv_op(i, o, cin, cout, k, stride=1, pad=0, dilation=1, groups=1, bias=True):
    return {"op": "Conv2d", "in": [i], "out": o, "cin": cin, "cout": cout, "k": k, "stride": stride, "pad": pad,
            "dilation": dilation, "groups": groups, "weight": o + ".w", "bias": o + ".b" if bias else None}


def op_cases():
    """(name, ops, constants, input shape, reference function of x, scale, crop)."""
    cases = []

    def add(name, ops, consts, shape, ref, scale=1, crop=False):
        cases.append((name, ops, consts, shape, ref, scale, crop))

    def conv_case(name, shape, cout, k, bias=True, **kw):
        cin = shape[1]
        w, b = rand(name + "w", cout, cin // kw.get("groups", 1), k, k, scale=0.5), rand(name + "b", cout)
        consts = {"y.w": w} | ({"y.b": b} if bias else {})
        add(name, [conv_op("input", "y", cin, cout, k, bias=bias, **kw)], consts, shape,
            lambda x: F.conv2d(x, w, b if bias else None, kw.get("stride", 1), kw.get("pad", 0),
                               kw.get("dilation", 1), kw.get("groups", 1)))

    conv_case("conv1x1_bias_7x5", (1, 3, 7, 5), 4, 1)
    conv_case("conv1x1_nobias_1x1", (1, 3, 1, 1), 5, 1, bias=False)
    conv_case("conv3x3_bias_9x13", (1, 3, 9, 13), 6, 3, pad=1)
    conv_case("conv3x3_nobias_7x5", (1, 3, 7, 5), 4, 3, bias=False, pad=1)
    conv_case("conv3x3_bias_1x1", (1, 3, 1, 1), 4, 3, pad=1)
    conv_case("conv3x3_bias_1x6", (1, 3, 1, 6), 2, 3, pad=1)
    conv_case("conv3x3_stride2_9x7", (1, 3, 9, 7), 4, 3, stride=2, pad=1)
    conv_case("conv3x3_dilation2_8x11", (1, 3, 8, 11), 4, 3, pad=2, dilation=2)
    conv_case("conv3x3_groups2_6x5", (1, 4, 6, 5), 6, 3, pad=1, groups=2)
    conv_case("conv3x3_depthwise_5x9", (1, 4, 5, 9), 4, 3, pad=1, groups=4)
    for kind, fn in (("relu", torch.relu), ("tanh", torch.tanh)):
        add(f"act_{kind}_7x5", [{"op": "Act", "in": ["input"], "out": "y", "kind": kind}], {}, (1, 3, 7, 5),
            lambda x, fn=fn: fn(x))
    # element-wise with two activations: input and a 1x1 convolution of it
    w = rand("addw", 3, 3, 1, 1)
    c = conv_op("input", "c", 3, 3, 1, bias=False)
    for kind, fn in (("add", torch.add), ("mul", torch.mul)):
        add(f"{kind}_activations_7x5", [c, {"op": kind.capitalize(), "in": ["input", "c"], "out": "y"}],
            {"c.w": w}, (1, 3, 7, 5), lambda x, fn=fn: fn(x, F.conv2d(x, w)))
    for kind, fn in (("add", torch.add), ("mul", torch.mul)):
        for label, shape in (("C", (3,)), ("1", (1,))):
            k = rand(f"{kind}{label}", *shape)
            add(f"{kind}_const_{label}_7x5", [{"op": kind.capitalize(), "in": ["input", "k"], "out": "y"}],
                {"k": k}, (1, 3, 7, 5), lambda x, k=k, fn=fn: fn(x, k.reshape(1, -1, 1, 1)))
    ops = [{"op": "Act", "in": ["input"], "out": "a", "kind": "relu"},
           {"op": "Act", "in": ["input"], "out": "b", "kind": "tanh"}]
    add("concat2_7x5", ops[:1] + [{"op": "Concat", "in": ["input", "a"], "out": "y"}], {}, (1, 3, 7, 5),
        lambda x: torch.cat([x, torch.relu(x)], 1))
    add("concat3_1x1", ops + [{"op": "Concat", "in": ["input", "a", "b"], "out": "y"}], {}, (1, 3, 1, 1),
        lambda x: torch.cat([x, torch.relu(x), torch.tanh(x)], 1))
    for r, shape in ((2, (1, 8, 7, 5)), (4, (1, 16, 3, 5)), (1, (1, 3, 4, 4))):
        add(f"shuffle_r{r}", [{"op": "PixelShuffle", "in": ["input"], "out": "y", "r": r}], {}, shape,
            lambda x, r=r: F.pixel_shuffle(x, r))
    for r, shape in ((2, (1, 3, 7, 5)), (2, (1, 3, 8, 6)), (4, (1, 3, 9, 7)), (4, (1, 2, 4, 4)), (2, (1, 3, 2, 3))):
        h, w_ = shape[2:]

        def ref(x, r=r):
            p = F.pad(x, (0, -x.shape[3] % r, 0, -x.shape[2] % r), mode="reflect")
            return F.pixel_unshuffle(p, r)
        add(f"unshuffle_r{r}_{h}x{w_}_c{shape[1]}", [{"op": "PixelUnshuffle", "in": ["input"], "out": "y", "r": r}],
            {}, shape, ref)
    # padded unshuffle, shuffle back, cropped to the input size (the end of every trained 1x model)
    for r, shape in ((2, (1, 3, 7, 5)), (4, (1, 3, 9, 7))):
        add(f"unshuffle_shuffle_crop_r{r}_{shape[2]}x{shape[3]}",
            [{"op": "PixelUnshuffle", "in": ["input"], "out": "u", "r": r},
             {"op": "PixelShuffle", "in": ["u"], "out": "y", "r": r}], {}, shape, lambda x: x, 1, True)
    return cases


def net_cases():
    """One end-to-end vector per pilot architecture, random weights (attention and PReLU slopes randomised)."""
    cases = []
    for letter in "ABCDE":
        config = export.load_config(HERE / "configs" / f"{letter}.yml")
        torch.manual_seed(1024 + ord(letter))
        net = export.build_net(config).eval()
        with torch.no_grad():
            for key, m in net.named_modules():
                if isinstance(m, torch.nn.PReLU):
                    m.weight.copy_(rand(f"prelu{letter}{key}", *m.weight.shape).abs() * 0.5)
                if isinstance(m, torch.nn.Conv2d) and key.endswith("att_conv"):
                    m.weight.copy_(rand(f"att{letter}{key}", *m.weight.shape, scale=0.1))
        cases.append((f"net_{letter}_64x48", net, config))
    return cases


def write_case(root, name, data, x, y, extra):
    d = root / name
    d.mkdir(parents=True, exist_ok=True)
    (d / "model.rpvnn").write_bytes(data)
    (d / "input.f32").write_bytes(x.numpy().astype("<f4").tobytes())
    (d / "output.f32").write_bytes(y.numpy().astype("<f4").tobytes())
    return {"name": name, "dir": name, "model": f"{name}/model.rpvnn", "input": f"{name}/input.f32",
            "output": f"{name}/output.f32", "input_shape": list(x.shape), "output_shape": list(y.shape),
            "rel_tolerance": 1e-4, "model_sha256": hashlib.sha256(data).hexdigest(), **extra}


def generate(out):
    root = Path(out)
    root.mkdir(parents=True, exist_ok=True)
    torch.set_num_threads(1)
    index = []
    with torch.no_grad():
        for name, ops, consts, shape, ref, scale, crop in op_cases():
            x = rand(name + "x", *shape, scale=2.0 if name.startswith("act_") else 1.0)
            data = rpvnn.pack(ops, {k: v.numpy() for k, v in consts.items()}, ["input"], [ops[-1]["out"]], scale,
                              NO_MANIFEST, crop)
            index.append(write_case(root, name, data, x, ref(x), {"kind": "op"}))
        for name, net, config in net_cases():
            data = export.pack_net(net, config, NO_MANIFEST)
            x = torch.rand(1, 3, 48, 64, generator=gen(name))
            index.append(write_case(root, name, data, x, net(x), {"kind": "network"}))
    (root / "index.json").write_text(json.dumps({"format": "lab/nn/FORMAT.md", "vectors": index}, indent=1))
    return index


def check(out):
    """Reproduce every vector through the interpreter; returns {name: max relative error}."""
    root, result = Path(out), {}
    for v in json.loads((root / "index.json").read_text())["vectors"]:
        model = rpvnn.read(root / v["model"])
        x = torch.from_numpy(np.fromfile(root / v["input"], "<f4").reshape(v["input_shape"]).copy())
        want = torch.from_numpy(np.fromfile(root / v["output"], "<f4").reshape(v["output_shape"]).copy())
        got = rpvnn.run(model, x)
        assert got.shape == want.shape, (v["name"], got.shape, want.shape)
        result[v["name"]] = float((got - want).abs().max() / max(float(want.abs().max()), 1e-12))
    return result


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    index = generate(sys.argv[1])
    size = sum(f.stat().st_size for f in Path(sys.argv[1]).rglob("*") if f.is_file())
    worst = check(sys.argv[1])
    print(f"{len(index)} vectors, {size / 1e6:.2f} MB, worst relative error through the interpreter "
          f"{max(worst.values()):.2e} ({max(worst, key=worst.get)})")
    raise SystemExit(0 if max(worst.values()) <= 1e-5 else 1)
