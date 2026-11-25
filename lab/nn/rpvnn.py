"""Writer, reader and reference interpreter of the .rpvnn container (contract: lab/nn/FORMAT.md)."""
import hashlib
import json
import math
import struct
from dataclasses import dataclass, field

import numpy as np
import torch
import torch.nn.functional as F

MAGIC = b"RPVNN\0\x01\0"
ALIGN = 256
DOMAIN = "ycbcr444-coded"
# FORMAT.md, "RIFE bundle": a file that is one stage of a bundle; its input and output are defined by the manifest.
PART = "bundle-part"
# op -> (required keys, expected number of inputs: int, or None for "two or more")
OPS = {
    "Conv2d": ({"cin", "cout", "k", "stride", "pad", "dilation", "groups", "weight"}, 1),
    "PixelShuffle": ({"r"}, 1),
    "PixelUnshuffle": ({"r"}, 1),
    "Act": ({"kind"}, 1),
    "Add": (set(), 2),
    "Mul": (set(), 2),
    "Concat": (set(), None),
}


class FormatError(ValueError):
    pass


@dataclass
class Model:
    header: dict
    tensors: dict
    _cache: dict = field(default_factory=dict, repr=False)

    def on(self, device):
        """The constant tensors as torch float32 tensors on `device` (cached)."""
        if str(device) not in self._cache:
            self._cache[str(device)] = {k: torch.from_numpy(v).to(device) for k, v in self.tensors.items()}
        return self._cache[str(device)]


def _align(n):
    return -(-n // ALIGN) * ALIGN


def pack(ops, tensors, inputs, outputs, scale, manifest_sha, crop_to_scale=True, input_channels=3, int8=None,
         extra=None):
    """Serialise to bytes. `tensors`: name -> float32 array. Offsets are absolute from the file start. `int8`: the
    header's `int8` object (conv output name -> activation scale), or None for a file without an int8 form.
    `extra`: more header keys (a bundle part's `domain`, `input_form`, `residual_skip`), or None."""
    arrays = {k: np.ascontiguousarray(v, dtype="<f4") for k, v in tensors.items()}
    size = ALIGN  # 12 + header length is a multiple of ALIGN; grow until the JSON fits
    while True:
        offset, entries = size, []
        for name, a in arrays.items():
            entries.append({"name": name, "dtype": "f32", "shape": list(a.shape), "offset": offset, "len": a.nbytes})
            offset = _align(offset + a.nbytes)
        header = {"ops": ops, "tensors": entries, "inputs": inputs, "outputs": outputs,
                  "train_manifest_sha256": manifest_sha, "scale": scale, "domain": DOMAIN,
                  "crop_to_scale": crop_to_scale, "input_channels": input_channels}
        if int8 is not None:
            header["int8"] = int8
        if extra:
            header.update(extra)
        text = json.dumps(header, separators=(",", ":")).encode()
        if 12 + len(text) <= size:
            break
        size += ALIGN
    text = text.ljust(size - 12, b" ")
    out = bytearray(MAGIC + struct.pack("<I", len(text)) + text)
    for entry, a in zip(entries, arrays.values()):
        out += b"\0" * (entry["offset"] - len(out))
        out += a.tobytes()
    return bytes(out)


def write(path, *args, **kwargs):
    data = pack(*args, **kwargs)
    with open(path, "wb") as f:
        f.write(data)
    return hashlib.sha256(data).hexdigest()


def parse(data):
    if len(data) < 12 or data[:8] != MAGIC:
        raise FormatError("bad magic or truncated before the header length")
    (hlen,) = struct.unpack_from("<I", data, 8)
    if 12 + hlen > len(data):
        raise FormatError("truncated header")
    try:
        header = json.loads(data[12:12 + hlen].decode("utf-8"))
        keys = {"ops", "tensors", "inputs", "outputs", "train_manifest_sha256", "scale", "domain"}
        if not isinstance(header, dict) or not keys <= header.keys():
            raise FormatError("header keys missing")
    except (UnicodeDecodeError, json.JSONDecodeError) as e:
        raise FormatError(f"header is not UTF-8 JSON: {e}") from None
    scale = header["scale"]
    if header["domain"] not in (DOMAIN, PART) or type(scale) is not int or scale not in (1, 2):
        raise FormatError("unsupported domain or scale")
    if header["domain"] == PART:
        _check_part(header)
    if len(header["inputs"]) != 1 or len(header["outputs"]) != 1:
        raise FormatError("a model has exactly one input and one output")
    tensors, end = {}, 12 + hlen
    for t in sorted(header["tensors"], key=lambda t: t["offset"]):
        shape, count = t["shape"], 1
        for s in t["shape"]:
            count *= s
        if t["dtype"] != "f32" or t["len"] != 4 * count:
            raise FormatError(f"tensor {t['name']}: dtype or length")
        if t["offset"] % ALIGN:
            raise FormatError(f"tensor {t['name']}: offset not a multiple of {ALIGN}")
        if t["offset"] < end:
            raise FormatError(f"tensor {t['name']}: overlaps the header or the previous tensor")
        if t["offset"] + t["len"] > len(data):
            raise FormatError(f"tensor {t['name']}: file is truncated")
        if t["name"] in tensors:
            raise FormatError(f"tensor {t['name']}: duplicate")
        tensors[t["name"]] = np.frombuffer(data, "<f4", count, t["offset"]).reshape(shape).astype(np.float32)
        end = t["offset"] + t["len"]
    if end != len(data):
        raise FormatError("trailing bytes after the last tensor")
    model = Model(header, tensors)
    _check_graph(model)
    return model


def read(path):
    with open(path, "rb") as f:
        return parse(f.read())


def _check_graph(model):
    h, tensors = model.header, model.tensors
    (name_in,), (name_out,) = h["inputs"], h["outputs"]
    if name_in in tensors:
        raise FormatError("the input name is also a tensor name")
    channels, seen = {name_in: h.get("input_channels", 3)}, {name_in}   # activation -> channel count
    for i, op in enumerate(h["ops"]):
        if op.get("op") not in OPS:
            raise FormatError(f"unknown op {op.get('op')}")
        need, arity = OPS[op["op"]]
        if not need <= op.keys() or "in" not in op or "out" not in op:
            raise FormatError(f"{op['op']}: missing keys")
        if (len(op["in"]) != arity) if arity else (len(op["in"]) < 2):
            raise FormatError(f"{op['op']}: wrong number of inputs")
        for j, name in enumerate(op["in"]):
            if name in tensors and name not in channels:
                if op["op"] not in ("Add", "Mul") or j != 1:
                    raise FormatError(f"{op['op']}: a constant may only be the second operand of Add or Mul")
            elif name not in channels:
                raise FormatError(f"{op['op']}: input {name} is not defined")
            if name == name_out:
                raise FormatError(f"{op['op']}: the model output {name} is consumed by a later op")
        if op["out"] in seen or op["out"] in tensors:
            raise FormatError(f"{op['op']}: output name {op['out']} is not unique or is a tensor name")
        seen.add(op["out"])
        first = channels.get(op["in"][0])
        if op["op"] == "Conv2d":
            w = tensors.get(op["weight"])
            b = op.get("bias")
            g = op["groups"]
            if g < 1 or op["cin"] % g or op["cout"] % g:
                raise FormatError("Conv2d: cin and cout must be divisible by groups")
            if op["cin"] != first:
                raise FormatError(f"Conv2d: cin {op['cin']} but the input has {first} channels")
            if w is None or w.shape != (op["cout"], op["cin"] // g, op["k"], op["k"]):
                raise FormatError("Conv2d: weight shape")
            if b is not None and (b not in tensors or tensors[b].shape != (op["cout"],)):
                raise FormatError("Conv2d: bias shape")
            out_c = op["cout"]
        elif op["op"] == "Act":
            if op["kind"] not in ("relu", "tanh", "lrelu"):
                raise FormatError("Act: unknown kind")
            if op["kind"] == "lrelu":
                a = op.get("slope")
                if isinstance(a, bool) or not isinstance(a, (int, float)) or not math.isfinite(a) or not 0 < a < 1:
                    raise FormatError("Act lrelu: slope is not a number in (0, 1)")
            out_c = first
        elif op["op"] in ("PixelShuffle", "PixelUnshuffle"):
            r = op["r"]
            if type(r) is not int or r < 1:
                raise FormatError("pixel (un)shuffle: r")
            if op["op"] == "PixelShuffle":
                if first % (r * r):
                    raise FormatError("PixelShuffle: channels not divisible by r*r")
                out_c = first // (r * r)
            else:
                out_c = first * r * r
        elif op["op"] == "Concat":
            out_c = sum(channels[n] for n in op["in"])
        else:   # Add, Mul
            other = op["in"][1]
            if other in tensors and other not in channels:
                if tensors[other].shape not in ((1,), (first,)):
                    raise FormatError(f"{op['op']}: constant must be [1] or [C]")
            elif channels[other] != first:
                raise FormatError(f"{op['op']}: activations differ in channel count")
            out_c = first
        channels[op["out"]] = out_c
    if name_out not in channels or name_out == name_in:
        raise FormatError("output is not produced")
    if "int8" in h:
        _check_int8(model)


def _check_part(header):
    """The keys only a bundle part may carry (FORMAT.md, "RIFE bundle")."""
    if header["scale"] != 1 or header.get("crop_to_scale", True):
        raise FormatError("bundle part: scale must be 1 and crop_to_scale false")
    form = header.get("input_form", "float")
    if form not in ("float", "int8-codes"):
        raise FormatError("bundle part: unknown input_form")
    if form == "int8-codes" and ("int8" not in header or header.get("input_channels", 3) % 4):
        raise FormatError("bundle part: int8-codes input needs the int8 key and a multiple of 4 input channels")
    if header.get("residual_skip", "float") not in ("float", "int8"):
        raise FormatError("bundle part: unknown residual_skip")


def _check_int8(model):
    scales = model.header["int8"]
    convs = {op["out"] for op in model.header["ops"] if op["op"] == "Conv2d"}
    if not isinstance(scales, dict):
        raise FormatError("int8: not an object")
    for name, s in scales.items():
        if name not in convs:
            raise FormatError(f"int8: {name} is not the output of a Conv2d")
        if isinstance(s, bool) or not isinstance(s, (int, float)) or not math.isfinite(s) or s <= 0:
            raise FormatError(f"int8: the scale of {name} is not a finite number above 0")
    for name, (q_in, _) in int8_plan(model).items():
        if q_in and name not in scales:
            raise FormatError(f"int8: no scale for the quantised input of {name}")


def _codes(x, scale):
    return torch.clamp(torch.round(x / scale), -127, 127)


def _fake_quant(x, scale):
    return _codes(x, scale) * scale


def int8_plan(model):
    """Conv2d output name -> (quantise the input, quantise the weights) of the int8 simulation (FORMAT.md,
    "Int8 execution"). The first convolution keeps its input in fp32; a constant residual-copy
    convolution (1x1, no bias, every weight 0 or 1) stays entirely in fp32; all the others are fully int8."""
    # input_form "int8-codes" (bundle parts): the graph input already holds int8 codes, so no convolution reads float
    plan, first = {}, model.header.get("input_form", "float") != "int8-codes"
    for op in model.header["ops"]:
        if op["op"] != "Conv2d":
            continue
        w = model.tensors[op["weight"]]
        copy = op["k"] == 1 and not op.get("bias") and bool(np.isin(w, (0.0, 1.0)).all())
        plan[op["out"]] = (False, False) if copy else (not first, True)
        first = first and copy   # a copy convolution before the first real one does not count as "first"
    return plan


def int8_scales(model, record):
    """The header's `int8` object from a calibration `record` (conv output name -> max |conv input|, see `run`):
    `max / 127` (1.0 if the input was all zero), rounded to float32 so that the stored decimal is exactly the value
    both the simulation and the engine use; only the convolutions whose input is quantised."""
    return {name: float(np.float32(record[name] / 127 or 1.0))
            for name, (q_in, _) in int8_plan(model).items() if q_in}


def weight_scales(w):
    """One symmetric int8 scale per output channel: max |w| over (cin, kh, kw) / 127 (1.0 for an all-zero channel)."""
    s = w.abs().amax(dim=(1, 2, 3)) / 127
    return torch.where(s == 0, torch.ones_like(s), s)


def run(model, x, act_scales=None, record=None):
    """Interpret the graph on `x` (N, 3, H, W) float32 in [0, 1] and return the output tensor.

    act_scales: conv output name -> activation scale; when given, the Conv2d ops run as int8_plan says: input
    quantised with that scale and weights with one scale per output channel (max |w| / 127), the rest stays float.
    record: dict that receives conv output name -> max |conv input| (calibration)."""
    torch.backends.cudnn.allow_tf32 = False
    torch.backends.cuda.matmul.allow_tf32 = False
    h, consts = model.header, model.on(x.device)
    plan = int8_plan(model) if act_scales is not None else {}
    # residual_skip "int8" (FORMAT.md, "RIFE bundle"): Add(conv(h), h) with a quantised conv reads h as its int8 codes
    conv_in = {op["out"]: op["in"][0] for op in h["ops"] if op["op"] == "Conv2d"}
    skip_q = act_scales is not None and h.get("residual_skip", "float") == "int8"
    h0, w0 = x.shape[-2:]
    last = {}
    for i, op in enumerate(h["ops"]):
        for name in op["in"]:
            last[name] = i
    env = {h["inputs"][0]: x}
    for i, op in enumerate(h["ops"]):
        args = [env[n] if n in env else consts[n] for n in op["in"]]
        kind = op["op"]
        if kind == "Conv2d":
            w = consts[op["weight"]]
            b = consts[op["bias"]] if op.get("bias") else None
            if record is not None:
                record[op["out"]] = max(record.get(op["out"], 0.0), float(args[0].abs().max()))
            q_in, q_w = plan.get(op["out"], (False, False))
            if q_in:
                # FORMAT.md, "Quantised convolution": integer codes accumulated exactly (float64 holds the sum),
                # then float32(acc) * (s_a * s_c) and the float32 bias.
                s_a, s_c = act_scales[op["out"]], weight_scales(w)
                acc = F.conv2d(_codes(args[0], s_a).double(), _codes(w, s_c[:, None, None, None]).double(), None,
                               op["stride"], op["pad"], op["dilation"], op["groups"]).float()
                y = acc * (torch.tensor(s_a, dtype=torch.float32, device=acc.device) * s_c).reshape(1, -1, 1, 1)
                if b is not None:
                    y = y + b.reshape(1, -1, 1, 1)
            else:
                if q_w:
                    w = _fake_quant(w, weight_scales(w)[:, None, None, None])
                y = F.conv2d(args[0], w, b, op["stride"], op["pad"], op["dilation"], op["groups"])
        elif kind == "PixelShuffle":
            y = F.pixel_shuffle(args[0], op["r"])
        elif kind == "PixelUnshuffle":
            r, (ph, pw) = op["r"], args[0].shape[-2:]
            y = F.pad(args[0], (0, -pw % r, 0, -ph % r), mode="reflect") if (ph % r or pw % r) else args[0]
            y = F.pixel_unshuffle(y, r)
        elif kind == "Act":
            if op["kind"] == "lrelu":   # x if x > 0 else x * slope, slope in float32
                y = torch.where(args[0] > 0, args[0], args[0] * torch.tensor(op["slope"], dtype=torch.float32,
                                                                             device=args[0].device))
            else:
                y = torch.relu(args[0]) if op["kind"] == "relu" else torch.tanh(args[0])
        elif kind in ("Add", "Mul"):
            a, b = args
            if op["in"][1] in consts and op["in"][1] not in env:
                if b.shape not in ((1,), (a.shape[1],)):
                    raise FormatError(f"{kind}: constant must be [1] or [C]")
                b = b.reshape(1, -1, 1, 1)
            elif a.shape != b.shape:
                raise FormatError(f"{kind}: activations differ in shape")
            elif kind == "Add" and skip_q:
                n0, n1 = op["in"]
                for c_out, other, pos in ((n0, n1, 1), (n1, n0, 0)):
                    if conv_in.get(c_out) == other and plan.get(c_out, (False, False))[0]:
                        sk = _fake_quant(args[pos], torch.tensor(act_scales[c_out], dtype=torch.float32))
                        a, b = (a, sk) if pos == 1 else (sk, b)
                        break
            y = a + b if kind == "Add" else a * b
        else:
            y = torch.cat(args, dim=1)
        env[op["out"]] = y
        for name in op["in"]:
            if last[name] == i:
                env.pop(name, None)
    out = env[h["outputs"][0]]
    if h.get("crop_to_scale", True):
        out = out[..., :h0 * h["scale"], :w0 * h["scale"]]
    return out
