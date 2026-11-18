"""Export RIFE 4.26 (flownet_v4.26.pkl) as an rpvnn bundle: head.rpvnn, block0..4.rpvnn and the manifest rife426.json
(contract: lab/nn/FORMAT.md, "RIFE bundle").

    rife_export.py <weights.pkl> <out_dir> [--mask-gain pow2|1]

Rewrites (all exact in real arithmetic; proof 2 measures them in float32):
- ConvTranspose2d(c, n, 4, 2, 1) -> Conv2d(c, 4n, k=2, pad=1) whose output channels are the four output phases (k2 form);
  the block files also permute the 52 channels of each phase so that flow, mask and features sit in their own quads.
- ResConv `lrelu(conv(h) * beta + h)` -> Conv2d with weight * beta and bias * beta, Add(., h), Act lrelu.
- The first convolution of each block reads the input pass's int8 codes: its input channels are reordered into quads
  and its weights carry the quad scale (and the channel gain) of each input channel; its int8 activation scale is 1.
"""
import hashlib
import json
import math
import sys
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import rpvnn  # noqa: E402

SCALES = [16, 8, 4, 2, 1]            # scale_list at scale 1.0
WIDTH = [192, 128, 96, 64, 32]       # c of each IFBlock
SLOPE = 0.2                          # nn.LeakyReLU(0.2) everywhere in IFNet_HDv3_v4_26
NO_MANIFEST = "0" * 64
F32 = lambda x: float(np.float32(x))  # noqa: E731


def load(pkl):
    sd = torch.load(pkl, map_location="cpu", weights_only=True)
    sd = {k.replace("module.", ""): v.float().numpy() for k, v in sd.items() if "module." in k}
    return sd


def k2_from_transposed(wt, bt):
    """ConvTranspose2d(k=4, s=2, p=1) weight [cin, n, 4, 4] -> Conv2d k=2 pad=1 weight [4n, cin, 2, 2], channel
    `P * n + c` for phase P = 2a + b (output row parity a, column parity b). Output pixel (2m + a, 2q + b) of the
    transposed convolution is k2 output (m + a, q + b), channel P * n + c. Tap t of phase a reads transposed tap 3 - a - 2t."""
    cin, n = wt.shape[:2]
    w = np.zeros((4 * n, cin, 2, 2), np.float32)
    for a in range(2):
        for b in range(2):
            P = 2 * a + b
            for ty in range(2):
                for tx in range(2):
                    w[P * n:(P + 1) * n, :, ty, tx] = wt[:, :, 3 - a - 2 * ty, 3 - b - 2 * tx].T
    return w, np.tile(bt, 4).astype(np.float32)


def block_out_order():
    """Block k2 output channel -> (phase P, sub = 2i + j, ch) where ch is the IFBlock's tmp channel (0-3 flow,
    4 mask, 5-12 feat) and (i, j) the PixelShuffle(2) sub-pixel. Per phase (52 channels, 13 quads): flow of sub s at
    4s..4s+3, mask of the four subs at 16..19, feat of sub s at 20 + 8s .. 27 + 8s."""
    order = []
    for P in range(4):
        per = [None] * 52
        for sub in range(4):
            for ch in range(13):
                if ch < 4:
                    d = 4 * sub + ch
                elif ch == 4:
                    d = 16 + sub
                else:
                    d = 20 + 8 * sub + (ch - 5)
                per[d] = (P, sub, ch)
        order += per
    return order


def conv(name, x, out, w, b, stride=1, pad=None):
    co, ci, k, _ = w.shape
    return {"op": "Conv2d", "in": [x], "out": out, "cin": ci, "cout": co, "k": k, "stride": stride,
            "pad": k // 2 if pad is None else pad, "dilation": 1, "groups": 1, "weight": name + ".w", "bias": name + ".b"}


def lrelu(x, out):
    return {"op": "Act", "in": [x], "out": out, "kind": "lrelu", "slope": SLOPE}


def act_scale(act, name):
    v = act["max"][name]
    return F32(v / 127 if v > 0 else 1.0)


def head_file(sd, act):
    ops, t, q = [], {}, {}
    x = "input"
    for j in range(3):
        n = f"head.cnn{j}"
        t[n + ".w"], t[n + ".b"] = sd[f"encode.cnn{j}.weight"], sd[f"encode.cnn{j}.bias"]
        ops.append(conv(n, x, n, t[n + ".w"], t[n + ".b"], stride=2 if j == 0 else 1))
        if j > 0:
            q[n] = act_scale(act, n)
        ops.append(lrelu(n, n + ".a"))
        x = n + ".a"
    w, b = k2_from_transposed(sd["encode.cnn3.weight"], sd["encode.cnn3.bias"])
    t["head.cnn3.w"], t["head.cnn3.b"] = w, b
    ops.append(conv("head.cnn3", x, "head.cnn3", w, b, pad=1))
    q["head.cnn3"] = act_scale(act, "head.cnn3")
    return ops, t, q


def block_channels(i, cal, gain_mode):
    """The input pass's channel order of block i: list of (kind, source index in pi.py's concat order or None for the
    zero channel, gain), and the quads (scale, max)."""
    cm = cal[str(i)]["cmax"]
    if i == 0:   # concat order: img0 0-2, img1 3-5, f0 6-9, f1 10-13, timestep 14
        ch = [("img0", 0), ("img0", 1), ("img0", 2), ("timestep", 14), ("img1", 3), ("img1", 4), ("img1", 5),
              ("zero", None)] + [("f0", 6 + c) for c in range(4)] + [("f1", 10 + c) for c in range(4)]
    else:        # concat order: img0 0-2, img1 3-5, wf0 6-9, wf1 10-13, timestep 14, mask 15, feat 16-23, flow 24-27
        ch = [("img0", 0), ("img0", 1), ("img0", 2), ("timestep", 14), ("img1", 3), ("img1", 4), ("img1", 5),
              ("mask", 15)] + [("wf0", 6 + c) for c in range(4)] + [("wf1", 10 + c) for c in range(4)]
        ch += [("feat", 16 + c) for c in range(8)] + [("flow", 24 + c) for c in range(4)]
    gains = []
    for n, (kind, src) in enumerate(ch):
        g = 1.0
        if kind == "mask" and gain_mode == "pow2":
            others = max(cm[s] for k, s in ch[4 * (n // 4):4 * (n // 4) + 4] if k != "mask")
            g = 2.0 ** math.floor(math.log2(others / cm[src]))
        gains.append(min(g, 1.0))
    quads = []
    for qd in range(len(ch) // 4):
        m = max((cm[ch[n][1]] * gains[n]) if ch[n][1] is not None else 0.0 for n in range(4 * qd, 4 * qd + 4))
        quads.append({"kinds": [ch[n][0] for n in range(4 * qd, 4 * qd + 4)], "max": m, "scale": F32(m / 127 if m > 0 else 1.0)})
    return [{"n": n, "kind": k, "src": s, "gain": gains[n]} for n, (k, s) in enumerate(ch)], quads


def block_file(sd, act, i, channels, quads):
    p = f"block{i}."
    ops, t, q = [], {}, {}
    # conv0.0: reorder the input channels, fold quad scale / gain, the zero channel gets zero weights
    w0 = sd[p + "conv0.0.0.weight"]
    w = np.zeros((w0.shape[0], len(channels), 3, 3), np.float32)
    for c in channels:
        if c["src"] is not None:
            w[:, c["n"]] = (w0[:, c["src"]] * np.float32(quads[c["n"] // 4]["scale"])) / np.float32(c["gain"])
    n = f"b{i}.conv0.0"
    t[n + ".w"], t[n + ".b"] = w, sd[p + "conv0.0.0.bias"]
    ops.append(conv(n, "input", n, w, t[n + ".b"], stride=2))
    q[n] = 1.0
    ops.append(lrelu(n, n + ".a"))
    n = f"b{i}.conv0.1"
    t[n + ".w"], t[n + ".b"] = sd[p + "conv0.1.0.weight"], sd[p + "conv0.1.0.bias"]
    ops.append(conv(n, f"b{i}.conv0.0.a", n, t[n + ".w"], t[n + ".b"], stride=2))
    q[n] = act_scale(act, n)
    ops.append(lrelu(n, n + ".a"))
    x = n + ".a"
    for j in range(8):
        n = f"b{i}.res{j}"
        beta = sd[p + f"convblock.{j}.beta"].reshape(-1).astype(np.float32)
        t[n + ".w"] = (sd[p + f"convblock.{j}.conv.weight"] * beta[:, None, None, None]).astype(np.float32)
        t[n + ".b"] = (sd[p + f"convblock.{j}.conv.bias"] * beta).astype(np.float32)
        ops.append(conv(n, x, n, t[n + ".w"], t[n + ".b"]))
        q[n] = act_scale(act, n)
        ops.append({"op": "Add", "in": [n, x], "out": n + ".r"})
        ops.append(lrelu(n + ".r", n + ".a"))
        x = n + ".a"
    wk, bk = k2_from_transposed(sd[p + "lastconv.0.weight"], sd[p + "lastconv.0.bias"])
    order = block_out_order()
    src = [P * 52 + ch * 4 + sub for (P, sub, ch) in order]   # k2 channel P*52 + c, c = 4 ch + sub (PixelShuffle)
    n = f"b{i}.last"
    t[n + ".w"], t[n + ".b"] = wk[src], bk[src]
    ops.append(conv(n, x, n, t[n + ".w"], t[n + ".b"], pad=1))
    q[n] = act_scale(act, n)
    return ops, t, q


def timestep_code(scale):
    return int(np.clip(np.round(np.float32(0.5) / np.float32(scale)), -127, 127))


def export(pkl, out, gain_mode="pow2"):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    sd = load(pkl)
    act = json.load(open(HERE / "calib" / "act-s1.0.json"))
    cal = json.load(open(HERE / "calib" / "input-s1.0.json"))
    files = {}
    ops, t, q = head_file(sd, act)
    files["head"] = {"file": "head.rpvnn", "sha256": rpvnn.write(
        out / "head.rpvnn", ops, t, ["input"], ["head.cnn3"], 1, NO_MANIFEST, crop_to_scale=False, int8=q,
        input_channels=3, extra={"domain": rpvnn.PART}), "input": "rgb picture, float, padded size", "output": "k2 form, 16 channels"}
    blocks = []
    for i in range(5):
        channels, quads = block_channels(i, cal, gain_mode)
        ops, t, q = block_file(sd, act, i, channels, quads)
        name = f"block{i}.rpvnn"
        sha = rpvnn.write(out / name, ops, t, ["input"], [f"b{i}.last"], 1, NO_MANIFEST, crop_to_scale=False,
                          int8=q, input_channels=len(channels),
                          extra={"domain": rpvnn.PART, "input_form": "int8-codes", "residual_skip": "int8"})
        tq = [qd for qd in quads if "timestep" in qd["kinds"]][0]["scale"]
        blocks.append({"index": i, "file": name, "sha256": sha, "s": SCALES[i], "c": WIDTH[i], "cin": len(channels),
                       "channels": channels, "quads": quads, "timestep_code": timestep_code(tq),
                       "output_channels": 208})
    man = {"network": "RIFE 4.26 (IFNet_HDv3_v4_26), scale 1.0, t 0.5",
           "weights": {"file": Path(pkl).name, "sha256": hashlib.sha256(Path(pkl).read_bytes()).hexdigest()},
           "scale": 1.0, "timestep": 0.5, "pad_multiple": 64, "lines": [801, 1088], "lrelu_slope": SLOPE,
           "mask_gain": gain_mode, "head": files["head"], "blocks": blocks,
           "block_output_order": [{"phase": P, "sub": s, "ch": c} for (P, s, c) in block_out_order()],
           "calibration": {"act": "calib/act-s1.0.json", "input": "calib/input-s1.0.json",
                           "act_sha256": hashlib.sha256((HERE / "calib/act-s1.0.json").read_bytes()).hexdigest(),
                           "input_sha256": hashlib.sha256((HERE / "calib/input-s1.0.json").read_bytes()).hexdigest()}}
    (out / "rife426.json").write_text(json.dumps(man, indent=1))
    return man


if __name__ == "__main__":
    a = [x for x in sys.argv[1:] if not x.startswith("--")]
    mode = "1" if "--mask-gain" in sys.argv and sys.argv[sys.argv.index("--mask-gain") + 1] == "1" else "pow2"
    if len(a) < 2:
        raise SystemExit(__doc__)
    m = export(a[0], a[1], mode)
    print(json.dumps({"head": m["head"]["sha256"], **{b["file"]: b["sha256"] for b in m["blocks"]}}, indent=1))
