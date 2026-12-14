"""Reference interpreter for the CamFlow v1 .rpvnn bundle (exact match to Rust/WGSL engine)."""
from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import rpvnn  # noqa: E402
from rife.rife_ref import bil, colour, decode_head, mix, padded, up, ycc2rgb  # noqa: E402

STAGES = ("head", "b0", "b1", "b2", "b3")
F32 = torch.float32


class Bundle:
    def __init__(self, d: Path | str):
        d = Path(d)
        self.dir = d
        self.man = json.loads((d / "camflow-v1.json").read_text())
        for f in [self.man["head"]] + self.man["blocks"]:
            got = hashlib.sha256((d / f["file"]).read_bytes()).hexdigest()
            assert got == f["sha256"], (f["file"], "sha256 differs from camflow-v1.json")
        self.head = rpvnn.read(d / self.man["head"]["file"])
        self.blocks = [rpvnn.read(d / b["file"]) for b in self.man["blocks"]]
        self.scales = [b["s"] for b in self.man["blocks"]]


def decode_block_cam(k2: torch.Tensor, out_ch: int) -> torch.Tensor:
    """Block output (16*out_ch, h/4 + 1, w/4 + 1) -> tmp (out_ch, h, w)."""
    _, h4, w4 = k2.shape
    h, w = 4 * (h4 - 1), 4 * (w4 - 1)
    Y = torch.arange(h, device=k2.device).view(-1, 1).expand(h, w)
    X = torch.arange(w, device=k2.device).view(1, -1).expand(h, w)
    a, b = (Y >> 1) & 1, (X >> 1) & 1
    r, c = (Y >> 2) + a, (X >> 2) + b
    P, sub = 2 * a + b, 2 * (Y & 1) + (X & 1)
    stride_p = out_ch * 4
    out = []
    for ch in range(out_ch):
        if ch < 4:
            d = 4 * sub + ch
        elif ch == 4:
            d = 16 + sub
        elif ch == 5:
            d = 20 + sub
        else:
            d = 24 + (out_ch - 6) * sub + (ch - 6)
        out.append(k2[stride_p * P + d, r, c])
    return torch.stack(out)


def block_values(
    i: int,
    bun: Bundle,
    pics: list[torch.Tensor],
    feats: list[torch.Tensor],
    tmps: list[torch.Tensor],
    prev_flow_s16: torch.Tensor | None,
    has_prev: bool,
) -> dict[str, torch.Tensor]:
    s = bun.scales[i]
    ph, pw = pics[0].shape[-2:]
    h, w = ph // s, pw // s
    dev = pics[0].device
    gx = torch.arange(w, device=dev, dtype=F32).view(1, -1).expand(h, w)
    gy = torch.arange(h, device=dev, dtype=F32).view(-1, 1).expand(h, w)
    pts = [
        (gx * s + (s // 2 - 1) + ox, gy * s + (s // 2 - 1) + oy, 0.25)
        for oy in range(2)
        for ox in range(2)
    ]
    acc: dict[str, torch.Tensor] | None = None
    for px, py, wt in pts:
        if i == 0:
            v = {
                "img0": pics[0][:, py.long(), px.long()],
                "img1": pics[1][:, py.long(), px.long()],
                "f0": feats[0][:, py.long(), px.long()],
                "f1": feats[1][:, py.long(), px.long()],
            }
        else:
            fl = 0
            for j in range(i):
                fl = fl + up(tmps[j][0:4], bun.scales[j], px, py) * bun.scales[j]
            mf = up(tmps[i - 1][4:13], bun.scales[i - 1], px, py)
            x0, y0, x1, y1 = px + fl[0], py + fl[1], px + fl[2], py + fl[3]
            v = {
                "img0": bil(pics[0], x0, y0),
                "img1": bil(pics[1], x1, y1),
                "wf0": bil(feats[0], x0, y0),
                "wf1": bil(feats[1], x1, y1),
                "mask": mf[0:1],
                "rig": mf[1:2],
                "rig_copy": mf[1:2],
                "feat": mf[2:9],
                "flow": fl / s,
            }
        acc = {k: wt * t for k, t in v.items()} if acc is None else {k: acc[k] + wt * t for k, t in v.items()}
    assert acc is not None
    if i == 0:
        if has_prev and prev_flow_s16 is not None:
            pf = prev_flow_s16 / 16.0
            step_x = pf[2] - pf[0]
            step_y = pf[3] - pf[1]
            acc["prev_flow"] = bil(pf, gx - step_x, gy - step_y)
        else:
            acc["prev_flow"] = torch.zeros(4, h, w, device=dev, dtype=F32)
    return acc


def block_input(i: int, bun: Bundle, vals: dict[str, torch.Tensor], has_prev: bool, quantise: bool = True) -> torch.Tensor:
    b = bun.man["blocks"][i]
    first: dict[str, int] = {}
    out = []
    ref = next(iter(vals.values()))
    for c in b["channels"]:
        k = c["kind"]
        sq = torch.tensor(b["quads"][c["n"] // 4]["scale"], dtype=F32)
        if k == "half":
            x = torch.full_like(ref[0], 0.5)
        elif k == "has_prev":
            x = torch.full_like(ref[0], 1.0 if has_prev else 0.0)
        else:
            j = first.setdefault(k, 0)
            first[k] = j + 1
            x = vals[k][j]
        x = (x * torch.tensor(c["gain"], dtype=F32)) / sq
        if quantise:
            x = torch.clamp(torch.round(x), -127, 127)
        out.append(x)
    return torch.stack(out)


def run(
    bun: Bundle,
    ycc0: torch.Tensor,
    ycc1: torch.Tensor,
    prev_flow_s16: torch.Tensor | None = None,
    has_prev: bool = False,
    int8: tuple[str, ...] = STAGES,
) -> dict[str, torch.Tensor]:
    """Run the CamFlow v1 bundle reference on (3, H, W) ycbcr444-coded tensors."""
    H, W = ycc0.shape[-2:]
    ph, pw = padded(H, W, m=64)
    rgb = [colour(ycc0, ph, pw), colour(ycc1, ph, pw)]
    hs = bun.head.header["int8"] if "head" in int8 else None
    hk = [rpvnn.run(bun.head, r[None], act_scales=hs)[0] for r in rgb]
    fe = [decode_head(k) for k in hk]
    tmps: list[torch.Tensor] = []
    for i in range(4):
        q = f"b{i}" in int8
        vals = block_values(i, bun, rgb, fe, tmps, prev_flow_s16, has_prev)
        x = block_input(i, bun, vals, has_prev, quantise=q)
        y = rpvnn.run(bun.blocks[i], x[None], act_scales=bun.blocks[i].header["int8"] if q else None)[0]
        out_ch = 6 if i == 3 else 13
        tmps.append(decode_block_cam(y, out_ch))

    # Pack onto half-res grid (ph/2, pw/2) using cell centers (2x + 0.5, 2y + 0.5) matching align_corners=False
    hh, wh = ph // 2, pw // 2
    dev = ycc0.device
    px = torch.arange(0, pw, 2, device=dev, dtype=F32).view(1, -1).expand(hh, wh) + 0.5
    py = torch.arange(0, ph, 2, device=dev, dtype=F32).view(-1, 1).expand(hh, wh) + 0.5
    flow_half = 0
    for j in range(4):
        flow_half = flow_half + up(tmps[j][0:4], bun.scales[j], px, py) * bun.scales[j]
    m_half = tmps[3][4:5]
    r_half = tmps[3][5:6]

    # Fixed structure / thin text lock (radius-3 4-tap contrast + 3x3 connected stillness, rejecting panning grain)
    rgb_a = rgb[0][:, :H, :W].clamp(0.0, 1.0)
    rgb_b = rgb[1][:, :H, :W].clamp(0.0, 1.0)
    diff = (rgb_a - rgb_b).abs().amax(dim=0)
    still = ((0.028 - diff) / 0.014).clamp(0.0, 1.0)
    ones3 = torch.ones(1, 1, 3, 3, dtype=F32, device=dev)
    still_nb = F.conv2d(F.pad((diff < 0.025).to(F32)[None, None], (1, 1, 1, 1), mode="replicate"), ones3)[0, 0]
    conn = ((still_nb - 2.5) / 1.5).clamp(0.0, 1.0)
    la = 0.25 * rgb_a[0] + 0.5 * rgb_a[1] + 0.25 * rgb_a[2]
    lb = 0.25 * rgb_b[0] + 0.5 * rgb_b[1] + 0.25 * rgb_b[2]
    pa = F.pad(la[None, None], (3, 3, 3, 3), mode="replicate")[0, 0]
    pb = F.pad(lb[None, None], (3, 3, 3, 3), mode="replicate")[0, 0]
    va = la - 0.5 * (pa[:-6, 3:-3] + pa[6:, 3:-3])
    vb = lb - 0.5 * (pb[:-6, 3:-3] + pb[6:, 3:-3])
    ha = la - 0.5 * (pa[3:-3, :-6] + pa[3:-3, 6:])
    hb = lb - 0.5 * (pb[3:-3, :-6] + pb[3:-3, 6:])
    sv = torch.minimum(va.abs(), vb.abs()) * ((va * vb) > 0).to(F32)
    sh = torch.minimum(ha.abs(), hb.abs()) * ((ha * hb) > 0).to(F32)
    hp_gate = ((torch.maximum(sv, sh) - 0.08) / 0.05).clamp(0.0, 1.0)
    ev = still * conn * hp_gate
    fixed_stroke = F.max_pool2d(ev[None, None], 3, 1, 1)[0, 0] * still

    return {
        "flow_half": flow_half,
        "m_logit": m_half,
        "r_logit": r_half,
        "fixed_stroke": fixed_stroke,
        "rgb0": rgb[0],
        "rgb1": rgb[1],
        "tmps": tmps,
    }
