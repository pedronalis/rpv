"""Deterministic fp32 CPU test vectors for the Rust engine: every allowed op, its edge cases, and one end-to-end
vector per pilot architecture (random weights, input 64x48).

    vectors.py <out_dir>        # e.g. target/phase9/vectors; generated, not committed

Each vector is a directory with `model.rpvnn`, `input.f32` and `output.f32` (raw little-endian float32, NCHW);
`index.json` lists them. A vector whose model has the header key `int8` (FORMAT.md, "Int8 execution") also has
`output-int8.f32`, the output of `rpvnn.run(model, x, act_scales=header int8)`, and an `output_int8` entry. The references come from torch directly (functional ops, or the trainer's own forward
for the networks), never from the interpreter in rpvnn.py, which only has to reproduce them.
"""
import hashlib
import json
import struct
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
    conv_case("conv3x3_32to32_67x131", (1, 32, 67, 131), 32, 3, pad=1)   # H x W; wider than any SIMD block
    conv_case("conv5x5_bias_11x9", (1, 3, 11, 9), 4, 5, pad=2)
    conv_case("conv1x1_pad1_7x5", (1, 3, 7, 5), 4, 1, pad=1)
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
    # six inputs (more than the four binding slots) with odd, different channel counts: 1, 3, 5, 2, 7, 3
    cws = {f"c{n}": rand(f"concat6w{n}", n, 3, 1, 1) for n in (1, 5, 2, 7)}
    six_ops = [conv_op("input", n, 3, int(n[1:]), 1, bias=False) for n in cws] + [ops[0]]
    add("concat6_odd_9x7", six_ops + [{"op": "Concat", "in": ["c1", "input", "c5", "c2", "c7", "a"], "out": "y"}],
        {n + ".w": w for n, w in cws.items()}, (1, 3, 9, 7),
        lambda x: torch.cat([F.conv2d(x, cws["c1"]), x, F.conv2d(x, cws["c5"]), F.conv2d(x, cws["c2"]),
                             F.conv2d(x, cws["c7"]), torch.relu(x)], 1))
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
    # scale 2 as the trained SPANF3 does it: unshuffle r=2 (padded on odd sizes), a body, shuffle r=4, crop to 2H x 2W
    body = rand("u2body", 48, 12, 1, 1, scale=0.3)
    for shape in ((1, 3, 7, 5), (1, 3, 8, 6)):
        def ref(x, body=body):
            p = F.pad(x, (0, -x.shape[3] % 2, 0, -x.shape[2] % 2), mode="reflect")
            y = F.pixel_shuffle(F.conv2d(F.pixel_unshuffle(p, 2), body), 4)
            return y[..., :2 * x.shape[2], :2 * x.shape[3]]
        add(f"unshuffle2_conv_shuffle4_crop_scale2_{shape[2]}x{shape[3]}",
            [{"op": "PixelUnshuffle", "in": ["input"], "out": "u", "r": 2},
             conv_op("u", "v", 12, 48, 1, bias=False), {"op": "PixelShuffle", "in": ["v"], "out": "y", "r": 4}],
            {"v.w": body}, shape, ref, 2, True)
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


def _valid_base(**changes):
    """ops, tensors, header fields of a small valid model: Conv 3->4 3x3, relu, Conv 4->3 3x3."""
    ops = [conv_op("input", "c1", 3, 4, 3, pad=1), {"op": "Act", "in": ["c1"], "out": "a1", "kind": "relu"},
           conv_op("a1", "output", 4, 3, 3, pad=1)]
    tensors = {"c1.w": rand("rj1w", 4, 3, 3, 3), "c1.b": rand("rj1b", 4), "output.w": rand("rj2w", 3, 4, 3, 3),
               "output.b": rand("rj2b", 3), "k": rand("rjk", 3)}
    return ops, tensors, {"inputs": ["input"], "outputs": ["output"], "scale": 1} | changes


def _pack(ops, tensors, inputs, outputs, scale, int8=None):
    return rpvnn.pack(ops, {k: v.numpy() for k, v in tensors.items()}, inputs, outputs, scale, NO_MANIFEST, int8=int8)


def _rewrite_header(data, mutate):
    """Apply `mutate(header)` to the JSON header of a packed file, keeping its size (the header has slack)."""
    (hlen,) = struct.unpack_from("<I", data, 8)
    header = json.loads(data[12:12 + hlen])
    mutate(header)
    text = json.dumps(header, separators=(",", ":")).encode()
    assert len(text) <= hlen, "header grew"
    return data[:12] + text.ljust(hlen, b" ") + data[12 + hlen:]


def reject_cases():
    """(name, reason, file bytes): one invalid model per parse-time check; every one must be refused."""
    cases = []

    def graph(name, reason, edit, **changes):
        ops, tensors, head = _valid_base(**changes)
        edit(ops, tensors, head)
        cases.append((name, reason, _pack(ops, tensors, head["inputs"], head["outputs"], head["scale"])))

    graph("duplicate_output_name", "two ops produce the same output name", lambda o, t, h: o[1].update(out="c1"))
    graph("output_name_is_tensor", "an op output has the name of a constant tensor",
          lambda o, t, h: o[1].update(out="k"))
    graph("output_consumed", "the model output is read by a later op",
          lambda o, t, h: o.append({"op": "Act", "in": ["output"], "out": "after", "kind": "relu"}))
    graph("constant_first_operand", "Add with a constant as its first operand",
          lambda o, t, h: o.insert(2, {"op": "Add", "in": ["k", "a1"], "out": "bad"}))
    graph("constant_in_act", "a constant used as the input of Act",
          lambda o, t, h: o.insert(2, {"op": "Act", "in": ["k"], "out": "bad", "kind": "relu"}))
    graph("groups_not_dividing_cin", "cin % groups != 0",
          lambda o, t, h: (o[0].update(groups=2), t.update({"c1.w": rand("rjg", 4, 2, 3, 3)})))
    graph("groups_not_dividing_cout", "cout % groups != 0",
          lambda o, t, h: (o[0].update(groups=3, cout=4), t.update({"c1.w": rand("rjg", 4, 1, 3, 3)})))
    graph("cin_is_not_the_input_channels", "cin differs from the channel count of the input",
          lambda o, t, h: (o[2].update(cin=2), t.update({"output.w": rand("rjc", 3, 2, 3, 3)})))
    graph("two_inputs", "two model inputs", lambda o, t, h: h.update(inputs=["input", "second"]))
    graph("two_outputs", "two model outputs", lambda o, t, h: h.update(outputs=["output", "a1"]))
    graph("scale_3", "scale is neither 1 nor 2", lambda o, t, h: None, scale=3)
    graph("scale_true", "scale is the JSON boolean true, not the integer 1", lambda o, t, h: None, scale=True)
    graph("scale_float", "scale is the JSON number 1.0, not the integer 1", lambda o, t, h: None, scale=1.0)
    def int8(name, reason, scales):
        ops, tensors, head = _valid_base()
        cases.append((name, reason, _pack(ops, tensors, head["inputs"], head["outputs"], head["scale"], scales)))

    int8("int8_names_no_conv", "an int8 key that is not the output of a Conv2d", {"a1": 0.01, "output": 0.01})
    int8("int8_missing_scale", "a convolution with a quantised input has no int8 scale", {})
    int8("int8_scale_zero", "an int8 scale of 0", {"output": 0})
    int8("int8_scale_nan", "an int8 scale that is NaN", {"output": float("nan")})
    int8("int8_scale_string", "an int8 scale that is not a number", {"output": "0.01"})
    ops, tensors, head = _valid_base()
    good = _pack(ops, tensors, head["inputs"], head["outputs"], head["scale"])
    cases.append(("trailing_bytes", "bytes after the last tensor", good + b"\0"))

    def tensor_offset(h, value):
        h["tensors"][-1]["offset"] = value
    last = json.loads(good[12:12 + struct.unpack_from("<I", good, 8)[0]])["tensors"][-1]["offset"]
    cases.append(("offset_not_aligned", "a tensor offset that is not a multiple of 256",
                  _rewrite_header(good, lambda h: tensor_offset(h, last + 4))))
    cases.append(("offset_beyond_file", "a tensor that ends beyond the file",
                  _rewrite_header(good, lambda h: tensor_offset(h, (len(good) // 256 + 4) * 256))))
    return cases


def int8_form(pack, x):
    """(file bytes, int8 expectation) of a model whose header carries the scales calibrated on `x` alone
    (max |input of each quantised convolution| / 127, through `record`). `pack(int8)` serialises the model."""
    record = {}
    rpvnn.run(rpvnn.parse(pack(None)), x, record=record)
    data = pack(rpvnn.int8_scales(rpvnn.parse(pack(None)), record))
    model = rpvnn.parse(data)
    return data, rpvnn.run(model, x, act_scales=model.header["int8"])


def write_case(root, name, data, x, y, extra, y_int8=None):
    d = root / name
    d.mkdir(parents=True, exist_ok=True)
    if y_int8 is not None:
        (d / "output-int8.f32").write_bytes(y_int8.numpy().astype("<f4").tobytes())
        extra = extra | {"output_int8": f"{name}/output-int8.f32"}
    (d / "model.rpvnn").write_bytes(data)
    (d / "input.f32").write_bytes(x.numpy().astype("<f4").tobytes())
    (d / "output.f32").write_bytes(y.numpy().astype("<f4").tobytes())
    return {"name": name, "dir": name, "model": f"{name}/model.rpvnn", "input": f"{name}/input.f32",
            "output": f"{name}/output.f32", "input_shape": list(x.shape), "output_shape": list(y.shape),
            "rel_tolerance": 1e-4, "model_sha256": hashlib.sha256(data).hexdigest(), **extra}


# single-convolution vectors that also get an int8 form (3x3 32 to 32, 1x1, 5x5)
INT8_OPS = ("conv3x3_32to32_67x131", "conv1x1_bias_7x5", "conv5x5_bias_11x9")


def generate(out):
    root = Path(out)
    root.mkdir(parents=True, exist_ok=True)
    torch.set_num_threads(1)
    index = []
    with torch.no_grad():
        cases = op_cases()
        for name, ops, consts, shape, ref, scale, crop in cases:
            x = rand(name + "x", *shape, scale=2.0 if name.startswith("act_") else 1.0)
            pack = lambda int8, ops=ops, consts=consts, shape=shape, scale=scale, crop=crop: rpvnn.pack(  # noqa: E731
                ops, {k: v.numpy() for k, v in consts.items()}, ["input"], [ops[-1]["out"]], scale, NO_MANIFEST,
                crop, input_channels=shape[1], int8=int8)
            data, y8 = int8_form(pack, x) if name in INT8_OPS else (pack(None), None)
            index.append(write_case(root, name, data, x, ref(x), {"kind": "op"}, y8))
        for name in INT8_OPS:   # the same convolutions behind a first one, so the quantised input is exercised
            name, ops, consts, shape, ref, scale, crop = next(c for c in cases if c[0] == name)
            cin, first = shape[1], {"conv1x1_bias_7x5": 1}.get(name, 3)
            pw, pb = rand(name + "pw", cin, cin, first, first, scale=0.5), rand(name + "pb", cin)
            head = conv_op("input", "p", cin, cin, first, pad=first // 2)
            head |= {"weight": "p.w", "bias": "p.b"}
            ops2 = [head, {"op": "Act", "in": ["p"], "out": "pa", "kind": "relu"}, ops[0] | {"in": ["pa"]}]
            consts2 = {"p.w": pw, "p.b": pb} | consts
            x = rand("int8_" + name + "x", *shape)
            pack = lambda int8: rpvnn.pack(ops2, {k: v.numpy() for k, v in consts2.items()}, ["input"], ["y"], scale,  # noqa: E731
                                           NO_MANIFEST, crop, input_channels=cin, int8=int8)
            data, y8 = int8_form(pack, x)
            want = ref(torch.relu(F.conv2d(x, pw, pb, 1, first // 2)))
            index.append(write_case(root, "int8_" + name, data, x, want, {"kind": "op"}, y8))
        for name, net, config in net_cases():
            for w_, h_ in ((64, 48), (37, 53)):   # even, and odd sizes that run the reflection padding and the crop
                vname = name.replace("64x48", f"{w_}x{h_}")
                x = torch.rand(1, 3, h_, w_, generator=gen(vname))
                data, y8 = int8_form(lambda int8: export.pack_net(net, config, NO_MANIFEST, int8), x)
                index.append(write_case(root, vname, data, x, net(x), {"kind": "network"}, y8))
        rejects = []
        for name, reason, data in reject_cases():
            (root / "reject").mkdir(exist_ok=True)
            (root / "reject" / f"{name}.rpvnn").write_bytes(data)
            rejects.append({"name": name, "file": f"reject/{name}.rpvnn", "reason": reason,
                            "model_sha256": hashlib.sha256(data).hexdigest()})
    (root / "index.json").write_text(json.dumps({"format": "lab/nn/FORMAT.md", "vectors": index, "reject": rejects},
                                                indent=1))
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
        if "output_int8" in v:   # the int8 expectation is the simulation's own output: it must reproduce exactly
            want = torch.from_numpy(np.fromfile(root / v["output_int8"], "<f4").reshape(v["output_shape"]).copy())
            got = rpvnn.run(model, x, act_scales=model.header["int8"])
            assert torch.equal(got, want), (v["name"], "int8")
    return result


def check_rejects(out):
    """Every file in reject/ must be refused by the parser; returns {name: error text}."""
    root, result = Path(out), {}
    for r in json.loads((root / "index.json").read_text())["reject"]:
        try:
            rpvnn.read(root / r["file"])
        except rpvnn.FormatError as e:
            result[r["name"]] = str(e)
        else:
            raise AssertionError(f"{r['name']} was accepted")
    return result


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    index = generate(sys.argv[1])
    size = sum(f.stat().st_size for f in Path(sys.argv[1]).rglob("*") if f.is_file())
    worst = check(sys.argv[1])
    refused = check_rejects(sys.argv[1])
    print(f"{len(index)} vectors, {size / 1e6:.2f} MB, worst relative error through the interpreter "
          f"{max(worst.values()):.2e} ({max(worst, key=worst.get)}); {len(refused)} invalid files all refused")
    raise SystemExit(0 if max(worst.values()) <= 1e-5 else 1)
