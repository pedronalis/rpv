"""Export a trained checkpoint to the player's .rpvnn model file and prove the file.

    export.py <checkpoint.safetensors> <config.yml> <out.rpvnn>

Inference form: re-parameterised convolutions merged into one (Conv3XC.eval_conv), weights as stored in the
checkpoint (pass the EMA one). Rewrites that keep every op inside the allowed list are exact; see FORMAT.md.
"""
import hashlib
import json
import random
import sys
from pathlib import Path

import numpy as np
import torch
import yaml

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "trainer"))
import rpvnn  # noqa: E402
from traiNNer.archs.spanf3_arch import spanf3  # noqa: E402
from traiNNer.archs.srvgg_arch import compact  # noqa: E402

MANIFEST = Path("/media/SSD/IA/rpv-nn/manifest.json")
DATASET = Path("/media/SSD/IA/rpv-nn/anime")
ARCHS = {"spanf3": spanf3, "compact": compact}


class Graph:
    """Ops and constant tensors under construction; every method returns the name it produced."""

    def __init__(self):
        self.ops, self.tensors, self.n = [], {}, 0

    def name(self, hint):
        self.n += 1
        return f"{hint}{self.n}"

    def const(self, name, value):
        self.tensors[name] = value.detach().cpu().numpy().astype(np.float32)
        return name

    def conv(self, conv, x, hint):
        out = self.name(hint)
        op = {"op": "Conv2d", "in": [x], "out": out, "cin": conv.in_channels, "cout": conv.out_channels,
              "k": conv.kernel_size[0], "stride": conv.stride[0], "pad": conv.padding[0],
              "dilation": conv.dilation[0], "groups": conv.groups, "weight": self.const(out + ".weight", conv.weight)}
        op["bias"] = self.const(out + ".bias", conv.bias) if conv.bias is not None else None
        self.ops.append(op)
        return out

    def simple(self, op, ins, hint, **params):
        out = self.name(hint)
        self.ops.append({"op": op, "in": ins, "out": out, **params})
        return out

    def act(self, kind, x):
        return self.simple("Act", [x], kind, kind=kind)

    def prelu(self, module, x):
        """prelu(x) = relu(x) + relu(-x) * (-a): exact, the slope a being a per-channel constant."""
        minus = self.const(self.name("minus_one"), torch.tensor([-1.0]))
        slope = self.const(self.name("neg_slope"), -module.weight)
        neg = self.act("relu", self.simple("Mul", [x, minus], "neg"))
        return self.simple("Add", [self.act("relu", x), self.simple("Mul", [neg, slope], "negscaled")], "prelu")


def build_spanf3(net, g):
    x = "input"
    if net.pad:   # unshuffle head: PixelUnshuffle, then the merged 3x3
        x = g.simple("PixelUnshuffle", [x], "unshuffle", r=net.pad)
        feature = g.conv(net.conv_1[1].eval_conv, x, "head")
    else:
        feature = g.conv(net.conv_1.eval_conv, x, "head")
    out, first, mid = feature, feature, feature
    for i in range(1, net.num_blocks + 1):
        b = getattr(net, f"block_{i}")
        # the trainer's ReLU is in place, so the "mid" feature it hands to the tail is the ReLU of the first conv
        mid = g.act("relu", g.conv(b.c1_r.eval_conv, out, f"b{i}c1_"))
        h = g.conv(b.c2_r.eval_conv, mid, f"b{i}c2_")
        o3 = g.conv(b.c3_r.eval_conv, g.act("relu", h), f"b{i}c3_")
        m = g.act("tanh", g.conv(b.att_conv, o3, f"b{i}att_"))
        out = g.simple("Mul", [g.simple("Add", [out, o3], f"b{i}sum_"), m], f"b{i}out_")
        if i == 1:
            first = out
    cat = g.simple("Concat", [feature, out, first, mid], "cat")
    y = g.conv(net.to_pixel.eval_conv, g.conv(net.conv_cat, cat, "mix"), "tail")
    return g.simple("PixelShuffle", [y], "shuffle", r=net.upsampler.upscale_factor)


def build_compact(net, g):
    """The body is conv/PReLU pairs. The residual is the nearest-upsampled input: for scale 2 a constant 1x1
    convolution that copies each channel into the r*r sub-pixel slots feeding PixelShuffle (exact)."""
    if net.act_type != "prelu" or not net.learn_residual:
        raise SystemExit("compact export covers act_type prelu with learn_residual only")
    x, mods = "input", list(net.body)
    for m in mods[:-1]:
        x = g.conv(m, x, "conv") if isinstance(m, torch.nn.Conv2d) else g.prelu(m, x)
    y = g.conv(mods[-1], x, "tail")
    r = net.upscale
    if r == 1:
        return g.simple("Add", [y, "input"], "out")
    copy = torch.zeros(3 * r * r, 3, 1, 1)
    for c in range(3):
        copy[c * r * r:(c + 1) * r * r, c] = 1.0
    base = g.name("nearest")
    g.ops.append({"op": "Conv2d", "in": ["input"], "out": base, "cin": 3, "cout": 3 * r * r, "k": 1, "stride": 1,
                  "pad": 0, "dilation": 1, "groups": 1, "weight": g.const(base + ".weight", copy), "bias": None})
    up = g.simple("PixelShuffle", [y], "shuffle", r=r)
    return g.simple("Add", [up, g.simple("PixelShuffle", [base], "nearest_up", r=r)], "out")


def arch_of(config):
    """`compact` or `spanf3`: a `_qat` type (qat.py) is the same network trained with the int8 simulation."""
    return config["network_g"]["type"].removesuffix("_qat")


def build_net(config):
    """The trainer's own module for a config dict, random weights."""
    cfg = dict(config["network_g"])
    del cfg["type"]
    return ARCHS[arch_of(config)](scale=config["scale"], **cfg)


def graph_of(net, config):
    """(ops, tensors) of the inference graph of `net`, the trainer's module in eval mode."""
    kind, g = arch_of(config), Graph()
    net.eval()
    {"spanf3": build_spanf3, "compact": build_compact}[kind](net, g)
    g.ops[-1]["out"] = "output"   # the last op is never read by another op
    return g.ops, g.tensors


def pack_net(net, config, manifest_sha=None, int8=None):
    ops, tensors = graph_of(net, config)
    return rpvnn.pack(ops, tensors, ["input"], ["output"], config["scale"], manifest_sha or manifest_hash(),
                      int8=int8)


def calibration_tiles(scale, count=32):
    """The 32 training tiles (seed 7) of the degraded side matching `scale`, as (3, H, W) tensors in [0, 1]."""
    import cv2
    names = sorted(t for c in json.loads(MANIFEST.read_text())["clips"] for t in c["tiles"])
    folder = DATASET / ("lq1x" if scale == 1 else "lq2x")
    tiles = []
    for name in random.Random(7).sample(names, count):
        img = cv2.imread(str(folder / name))[..., ::-1]
        tiles.append(torch.from_numpy(np.ascontiguousarray(img)).permute(2, 0, 1).float() / 255)
    return tiles


def calibrate(model, scale, device):
    """The `int8` header object of `model`: input scales calibrated on `calibration_tiles`."""
    record = {}
    with torch.no_grad():
        for tile in calibration_tiles(scale):
            rpvnn.run(model, tile[None].to(device), record=record)
    return rpvnn.int8_scales(model, record)


def pack_calibrated(net, config, device="cpu", manifest_sha=None):
    """`pack_net` with the calibrated `int8` object in the header."""
    model = rpvnn.parse(pack_net(net, config, manifest_sha))
    return pack_net(net, config, manifest_sha, calibrate(model, config["scale"], device))


def manifest_hash():
    return hashlib.sha256(MANIFEST.read_bytes()).hexdigest() if MANIFEST.exists() else "0" * 64


def load_config(path):
    return yaml.safe_load(Path(path).read_text())


def load_checkpoint(net, path):
    from safetensors.torch import load_file
    net.load_state_dict(load_file(str(path)), strict=True)
    return net.eval()


def real_tile(scale):
    """One real training tile (the degraded side matching `scale`) as a (1, 3, H, W) tensor in [0, 1]."""
    import cv2
    folder = DATASET / ("lq1x" if scale == 1 else "lq2x")
    name = sorted(p.name for p in folder.glob("*.png"))[0]
    img = cv2.imread(str(folder / name))[..., ::-1]
    return torch.from_numpy(np.ascontiguousarray(img)).permute(2, 0, 1)[None].float() / 255


def prove(net, data, tolerance=1e-5):
    """Interpreter output of the serialised bytes against the trainer's forward: max abs difference per input."""
    model = rpvnn.parse(data)
    scale = model.header["scale"]
    gen = torch.Generator().manual_seed(7)
    inputs = {"random 37x53": torch.rand(1, 3, 37, 53, generator=gen)}
    if DATASET.exists():
        inputs["real tile"] = real_tile(scale)
    worst = {}
    for label, x in inputs.items():
        with torch.no_grad():
            worst[label] = float((net(x) - rpvnn.run(model, x)).abs().max())
    return worst, all(v <= tolerance for v in worst.values())


def main(argv):
    if len(argv) != 3:
        raise SystemExit(__doc__)
    checkpoint, config_path, out = argv
    torch.set_num_threads(4)
    config = load_config(config_path)
    net = load_checkpoint(build_net(config), checkpoint)
    data = pack_calibrated(net, config)
    Path(out).write_bytes(data)
    worst, ok = prove(net, Path(out).read_bytes())
    print(f"max abs difference against the trainer: {worst}")
    print(f"sha256 {hashlib.sha256(data).hexdigest()}  {out}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
