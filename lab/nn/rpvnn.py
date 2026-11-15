"""Writer, reader and reference interpreter of the .rpvnn container (contract: lab/nn/FORMAT.md)."""
import hashlib
import json
import struct
from dataclasses import dataclass, field

import numpy as np
import torch
import torch.nn.functional as F

MAGIC = b"RPVNN\0\x01\0"
ALIGN = 256
DOMAIN = "ycbcr444-coded"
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


def pack(ops, tensors, inputs, outputs, scale, manifest_sha, crop_to_scale=True):
    """Serialise to bytes. `tensors`: name -> float32 array. Offsets are absolute from the file start."""
    arrays = {k: np.ascontiguousarray(v, dtype="<f4") for k, v in tensors.items()}
    size = ALIGN  # 12 + header length is a multiple of ALIGN; grow until the JSON fits
    while True:
        offset, entries = size, []
        for name, a in arrays.items():
            entries.append({"name": name, "dtype": "f32", "shape": list(a.shape), "offset": offset, "len": a.nbytes})
            offset = _align(offset + a.nbytes)
        header = {"ops": ops, "tensors": entries, "inputs": inputs, "outputs": outputs,
                  "train_manifest_sha256": manifest_sha, "scale": scale, "domain": DOMAIN,
                  "crop_to_scale": crop_to_scale}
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
    if header["domain"] != DOMAIN or header["scale"] not in (1, 2):
        raise FormatError("unsupported domain or scale")
    tensors, end = {}, 12 + hlen
    for t in sorted(header["tensors"], key=lambda t: t["offset"]):
        shape, count = t["shape"], 1
        for s in t["shape"]:
            count *= s
        if t["dtype"] != "f32" or t["len"] != 4 * count:
            raise FormatError(f"tensor {t['name']}: dtype or length")
        if t["offset"] % ALIGN or t["offset"] < end:
            raise FormatError(f"tensor {t['name']}: offset not aligned or overlapping")
        if t["offset"] + t["len"] > len(data):
            raise FormatError(f"tensor {t['name']}: file is truncated")
        if t["name"] in tensors:
            raise FormatError(f"tensor {t['name']}: duplicate")
        tensors[t["name"]] = np.frombuffer(data, "<f4", count, t["offset"]).reshape(shape).astype(np.float32)
        end = t["offset"] + t["len"]
    model = Model(header, tensors)
    _check_graph(model)
    return model


def read(path):
    with open(path, "rb") as f:
        return parse(f.read())


def _check_graph(model):
    h, known = model.header, set(model.header["inputs"])
    for op in h["ops"]:
        if op.get("op") not in OPS:
            raise FormatError(f"unknown op {op.get('op')}")
        need, arity = OPS[op["op"]]
        if not need <= op.keys() or "in" not in op or "out" not in op:
            raise FormatError(f"{op['op']}: missing keys")
        if (len(op["in"]) != arity) if arity else (len(op["in"]) < 2):
            raise FormatError(f"{op['op']}: wrong number of inputs")
        for name in op["in"]:
            if name not in known and name not in model.tensors:
                raise FormatError(f"{op['op']}: input {name} is not defined")
        if op["op"] == "Conv2d":
            w = model.tensors.get(op["weight"])
            b = op.get("bias")
            if w is None or w.shape != (op["cout"], op["cin"] // op["groups"], op["k"], op["k"]):
                raise FormatError("Conv2d: weight shape")
            if b is not None and (b not in model.tensors or model.tensors[b].shape != (op["cout"],)):
                raise FormatError("Conv2d: bias shape")
        if op["op"] == "Act" and op["kind"] not in ("relu", "tanh"):
            raise FormatError("Act: unknown kind")
        if op["op"] in ("PixelShuffle", "PixelUnshuffle") and op["r"] < 1:
            raise FormatError("pixel (un)shuffle: r")
        known.add(op["out"])
    if any(o not in known for o in h["outputs"]):
        raise FormatError("output is not produced")


def _fake_quant(x, scale):
    return torch.clamp(torch.round(x / scale), -127, 127) * scale


def run(model, x, act_scales=None, record=None):
    """Interpret the graph on `x` (N, 3, H, W) float32 in [0, 1] and return the output tensor.

    act_scales: conv output name -> activation scale; when given, every Conv2d runs with its input and its
    weights fake-quantised to symmetric int8 (weight scale per layer: max |w| / 127), the rest stays float.
    record: dict that receives conv output name -> max |conv input| (calibration)."""
    torch.backends.cudnn.allow_tf32 = False
    torch.backends.cuda.matmul.allow_tf32 = False
    h, consts = model.header, model.on(x.device)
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
            if act_scales is not None:
                ws = float(w.abs().max()) / 127 or 1.0
                args[0], w = _fake_quant(args[0], act_scales[op["out"]]), _fake_quant(w, ws)
            y = F.conv2d(args[0], w, b, op["stride"], op["pad"], op["dilation"], op["groups"])
        elif kind == "PixelShuffle":
            y = F.pixel_shuffle(args[0], op["r"])
        elif kind == "PixelUnshuffle":
            r, (ph, pw) = op["r"], args[0].shape[-2:]
            y = F.pad(args[0], (0, -pw % r, 0, -ph % r), mode="reflect") if (ph % r or pw % r) else args[0]
            y = F.pixel_unshuffle(y, r)
        elif kind == "Act":
            y = torch.relu(args[0]) if op["kind"] == "relu" else torch.tanh(args[0])
        elif kind in ("Add", "Mul"):
            a, b = args
            if op["in"][1] in consts and op["in"][1] not in env:
                if b.shape not in ((1,), (a.shape[1],)):
                    raise FormatError(f"{kind}: constant must be [1] or [C]")
                b = b.reshape(1, -1, 1, 1)
            elif a.shape != b.shape:
                raise FormatError(f"{kind}: activations differ in shape")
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
