"""Export CamFlowNet (.pt checkpoint) as an rpvnn bundle: cam_head.rpvnn, cam_block0..3.rpvnn,
and camflow-v1.json.

All weights are 100% trained in-house (zero third-party weights).
Rewrites match lab/nn/FORMAT.md:
- ConvTranspose2d(k=4, s=2, p=1) -> Conv2d(k=2, pad=1) in k2 phase order.
- ResConv lrelu(conv(h) * beta + h) -> Conv2d(weight * beta, bias * beta) + Add(., h) + Act lrelu(0.2).
- Block input passes quantize into int8-codes per quad; quad scales are folded into conv0.0 weights.
"""
from __future__ import annotations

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
from camflow.arch import SCALES, WIDTHS, SLOPE, RES_BLOCKS, CamFlowNet  # noqa: E402

NO_MANIFEST = "0" * 64
F32 = lambda x: float(np.float32(x))  # noqa: E731


def k2_from_transposed(wt: np.ndarray, bt: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """ConvTranspose2d(k=4, s=2, p=1) weight [cin, n, 4, 4] -> Conv2d k=2 pad=1 weight [4n, cin, 2, 2]."""
    cin, n = wt.shape[:2]
    w = np.zeros((4 * n, cin, 2, 2), np.float32)
    for a in range(2):
        for b in range(2):
            P = 2 * a + b
            for ty in range(2):
                for tx in range(2):
                    w[P * n : (P + 1) * n, :, ty, tx] = wt[:, :, 3 - a - 2 * ty, 3 - b - 2 * tx].T
    return w, np.tile(bt, 4).astype(np.float32)


def block_out_order(out_ch: int = 13) -> list[tuple[int, int, int]]:
    """Block k2 output channel -> (phase P, sub = 2i + j, ch) keeping flow, mask, rigidity, feat in aligned quads.
    - out_ch == 13 (blocks 0..2): 52 ch/phase = 4*sub+0..3 (flow, 16 ch), 16+sub (mask, 4 ch), 20+sub (rig, 4 ch), 24+7*sub.. (28 ch feat).
    - out_ch == 6 (block 3 pruned): 24 ch/phase = 4*sub+0..3 (flow, 16 ch), 16+sub (mask, 4 ch), 20+sub (rig, 4 ch).
    """
    stride_p = out_ch * 4
    order: list[tuple[int, int, int]] = []
    for P in range(4):
        per: list[tuple[int, int, int] | None] = [None] * stride_p
        for sub in range(4):
            for ch in range(out_ch):
                if ch < 4:
                    d = 4 * sub + ch
                elif ch == 4:
                    d = 16 + sub
                elif ch == 5:
                    d = 20 + sub
                else:
                    d = 24 + (out_ch - 6) * sub + (ch - 6)
                per[d] = (P, sub, ch)
        order.extend(per)  # type: ignore[arg-type]
    return order


def _conv_op(name: str, x: str, out: str, w: np.ndarray, stride: int = 1, pad: int | None = None) -> dict:
    co, ci, k, _ = w.shape
    return {
        "op": "Conv2d",
        "in": [x],
        "out": out,
        "cin": int(ci),
        "cout": int(co),
        "k": int(k),
        "stride": int(stride),
        "pad": int(k // 2 if pad is None else pad),
        "dilation": 1,
        "groups": 1,
        "weight": name + ".w",
        "bias": name + ".b",
    }


def _lrelu_op(x: str, out: str) -> dict:
    return {"op": "Act", "in": [x], "out": out, "kind": "lrelu", "slope": SLOPE}


def _act_scale(act_max: dict[str, float], name: str) -> float:
    v = act_max[name]
    return F32(v / 127.0 if v > 0 else 1.0)


def _head_file(sd: dict[str, np.ndarray], act_max: dict[str, float]):
    ops, t, q = [], {}, {}
    x = "input"
    for j in range(3):
        n = f"head.cnn{j}"
        t[n + ".w"] = sd[f"encode.cnn{j}.weight"]
        t[n + ".b"] = sd[f"encode.cnn{j}.bias"]
        ops.append(_conv_op(n, x, n, t[n + ".w"], stride=2 if j == 0 else 1))
        if j > 0:
            q[n] = _act_scale(act_max, n)
        ops.append(_lrelu_op(n, n + ".a"))
        x = n + ".a"
    w, b = k2_from_transposed(sd["encode.cnn3.weight"], sd["encode.cnn3.bias"])
    t["head.cnn3.w"], t["head.cnn3.b"] = w, b
    ops.append(_conv_op("head.cnn3", x, "head.cnn3", w, pad=1))
    q["head.cnn3"] = _act_scale(act_max, "head.cnn3")
    return ops, t, q


def _block_channels(i: int, cmax: list[float]):
    if i == 0:
        # 20 channels = 5 quads: img0(3)+has_prev(1), img1(3)+half(1), f0(4), f1(4), prev_flow(4)
        ch = [
            ("img0", 0), ("img0", 1), ("img0", 2), ("has_prev", 3),
            ("img1", 4), ("img1", 5), ("img1", 6), ("half", 7),
        ] + [("f0", 8 + c) for c in range(4)] + [("f1", 12 + c) for c in range(4)] + [("prev_flow", 16 + c) for c in range(4)]
    else:
        # 28 channels = 7 quads:
        # q0: img0(3)+rig(1), q1: img1(3)+mask(1), q2: wf0(4), q3: wf1(4),
        # q4: feat[0..4], q5: feat[4..7]+rig_copy(1), q6: flow(4)
        ch = [
            ("img0", 0), ("img0", 1), ("img0", 2), ("rig", 3),
            ("img1", 4), ("img1", 5), ("img1", 6), ("mask", 7),
        ] + [("wf0", 8 + c) for c in range(4)] + [("wf1", 12 + c) for c in range(4)] + [
            ("feat", 16 + c) for c in range(7)
        ] + [("rig_copy", 23)] + [("flow", 24 + c) for c in range(4)]

    gains = []
    for n, (kind, src) in enumerate(ch):
        g = 1.0
        if kind in ("mask", "rig", "rig_copy"):
            # Scaled by 1/16 in arch.py before quantising; bake exact 0.0625 gain into input pass
            g = 0.0625
        gains.append(g)

    quads = []
    for qd in range(len(ch) // 4):
        m = max(cmax[ch[n][1]] * gains[n] for n in range(4 * qd, 4 * qd + 4))
        quads.append({
            "kinds": [ch[n][0] for n in range(4 * qd, 4 * qd + 4)],
            "max": float(m),
            "scale": F32(m / 127.0 if m > 0 else 1.0),
        })
    return [{"n": n, "kind": k, "src": s, "gain": gains[n]} for n, (k, s) in enumerate(ch)], quads


def _block_file(sd: dict[str, np.ndarray], act_max: dict[str, float], i: int, channels: list[dict], quads: list[dict], out_ch: int):
    p = f"blocks.{i}."
    ops, t, q = [], {}, {}
    w0 = sd[p + "conv0_0.weight"]
    w = np.zeros((w0.shape[0], len(channels), 3, 3), np.float32)
    for c in channels:
        s_q = np.float32(quads[c["n"] // 4]["scale"])
        # Note: for mask/rig/rig_copy, arch.py multiplied by 0.0625 BEFORE feeding conv0_0,
        # while the input pass multiplies raw logits by gain=0.0625/s_q, so both match when weight skips extra /gain!
        # Specifically: x_q * s_q == x_raw * gain => weight_export = w0 * s_q / (1.0 if gain==1 else 0.0625/0.0625=1).
        # Wait: arch.py multiplies m_s and r_s by 0.0625 BEFORE conv0_0! So w0 expects x_raw * 0.0625!
        # And input pass writes q = round(x_raw * gain / s_q), so q * s_q == x_raw * gain == x_raw * 0.0625!
        # Therefore weight_export = w0 * s_q directly for ALL channels!
        w[:, c["n"]] = w0[:, c["src"]] * s_q

    n = f"b{i}.conv0.0"
    t[n + ".w"], t[n + ".b"] = w, sd[p + "conv0_0.bias"]
    ops.append(_conv_op(n, "input", n, w, stride=2))
    q[n] = 1.0
    ops.append(_lrelu_op(n, n + ".a"))

    n = f"b{i}.conv0.1"
    t[n + ".w"], t[n + ".b"] = sd[p + "conv0_1.weight"], sd[p + "conv0_1.bias"]
    ops.append(_conv_op(n, f"b{i}.conv0.0.a", n, t[n + ".w"], stride=2))
    q[n] = _act_scale(act_max, n)
    ops.append(_lrelu_op(n, n + ".a"))
    x = n + ".a"

    for j in range(RES_BLOCKS):
        n = f"b{i}.res{j}"
        beta = sd[p + f"convblock.{j}.beta"].reshape(-1).astype(np.float32)
        t[n + ".w"] = (sd[p + f"convblock.{j}.conv.weight"] * beta[:, None, None, None]).astype(np.float32)
        t[n + ".b"] = (sd[p + f"convblock.{j}.conv.bias"] * beta).astype(np.float32)
        ops.append(_conv_op(n, x, n, t[n + ".w"]))
        q[n] = _act_scale(act_max, n)
        ops.append({"op": "Add", "in": [n, x], "out": n + ".r"})
        ops.append(_lrelu_op(n + ".r", n + ".a"))
        x = n + ".a"

    wk, bk = k2_from_transposed(sd[p + "lastconv.weight"], sd[p + "lastconv.bias"])
    order = block_out_order(out_ch)
    src = [P * (out_ch * 4) + ch * 4 + sub for (P, sub, ch) in order]
    n = f"b{i}.last"
    t[n + ".w"], t[n + ".b"] = wk[src], bk[src]
    ops.append(_conv_op(n, x, n, t[n + ".w"], pad=1))
    q[n] = _act_scale(act_max, n)
    return ops, t, q


@torch.no_grad()
def calibrate(net: CamFlowNet, pairs: list[tuple[torch.Tensor, torch.Tensor, torch.Tensor | None]]) -> tuple[dict[str, float], list[list[float]]]:
    """Measure 0.9995-quantile per-conv activation scales and per-block input channel scales."""
    net.eval()
    act_samples: dict[str, list[float]] = {}
    in_samples: list[list[list[float]]] = [[[] for _ in range(20)], [[] for _ in range(28)], [[] for _ in range(28)], [[] for _ in range(28)]]

    def rec(name: str, tensor: torch.Tensor) -> None:
        flat = tensor.detach().float().abs().reshape(-1)
        q = float(torch.quantile(flat, 0.9995).item()) if flat.numel() > 0 else 0.0
        act_samples.setdefault(name, []).append(q)

    def rec_in(bi: int, raw: torch.Tensor) -> None:
        for ch in range(raw.shape[1]):
            flat = raw[:, ch].detach().float().abs().reshape(-1)
            q = float(torch.quantile(flat, 0.9995).item()) if flat.numel() > 0 else 0.0
            in_samples[bi][ch].append(q)

    for img0, img1, prev_flow in pairs:
        img0 = img0.clamp(0.0, 1.0)
        img1 = img1.clamp(0.0, 1.0)
        # Head
        x = img0
        for idx, im in enumerate((img0, img1)):
            h0 = net.encode.relu(net.encode.cnn0(im))
            rec("head.cnn1", h0)
            h1 = net.encode.relu(net.encode.cnn1(h0))
            rec("head.cnn2", h1)
            h2 = net.encode.relu(net.encode.cnn2(h1))
            rec("head.cnn3", h2)
            if idx == 0:
                f0 = net.encode.cnn3(h2)
            else:
                f1 = net.encode.cnn3(h2)

        B, _, ph, pw = img0.shape
        if prev_flow is None:
            pf_s16 = torch.zeros(B, 4, ph // 16, pw // 16, device=img0.device)
            hp_s16 = torch.zeros(B, 1, ph // 16, pw // 16, device=img0.device)
        else:
            from camflow.arch import warp_pixel
            pf = torch.nn.functional.interpolate(prev_flow.float(), size=(ph // 16, pw // 16), mode="bilinear", align_corners=False) / 16.0
            pf_s16 = warp_pixel(pf, -(pf[:, 2:4] - pf[:, 0:2]))
            hp_s16 = torch.ones(B, 1, ph // 16, pw // 16, device=img0.device)

        i0_16 = torch.nn.functional.interpolate(img0, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        i1_16 = torch.nn.functional.interpolate(img1, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        f0_16 = torch.nn.functional.interpolate(f0, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        f1_16 = torch.nn.functional.interpolate(f1, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        half_16 = torch.full((B, 1, ph // 16, pw // 16), 0.5, device=img0.device)

        raw0 = torch.cat([i0_16, hp_s16, i1_16, half_16, f0_16, f1_16, pf_s16], dim=1)
        rec_in(0, raw0)

        def trace_block(bi: int, x_in: torch.Tensor) -> torch.Tensor:
            blk = net.blocks[bi]
            h = blk.relu(blk.conv0_0(x_in))
            rec(f"b{bi}.conv0.1", h)
            h = blk.relu(blk.conv0_1(h))
            for rj, res in enumerate(blk.convblock):
                rec(f"b{bi}.res{rj}", h)
                h = res(h)
            rec(f"b{bi}.last", h)
            return torch.nn.functional.pixel_shuffle(blk.lastconv(h), 2)

        tmp = trace_block(0, raw0)
        flow_full = torch.nn.functional.interpolate(tmp[:, 0:4], scale_factor=16.0, mode="bilinear", align_corners=False) * 16.0
        m_full = torch.nn.functional.interpolate(tmp[:, 4:5], scale_factor=16.0, mode="bilinear", align_corners=False)
        r_full = torch.nn.functional.interpolate(tmp[:, 5:6], scale_factor=16.0, mode="bilinear", align_corners=False)
        feat_full = torch.nn.functional.interpolate(tmp[:, 6:13], scale_factor=16.0, mode="bilinear", align_corners=False)

        from camflow.arch import warp_pixel
        for bi in range(1, 4):
            s = SCALES[bi]
            inv_s = 1.0 / s
            w0_s = torch.nn.functional.interpolate(warp_pixel(img0, flow_full[:, 0:2]), scale_factor=inv_s, mode="bilinear", align_corners=False)
            w1_s = torch.nn.functional.interpolate(warp_pixel(img1, flow_full[:, 2:4]), scale_factor=inv_s, mode="bilinear", align_corners=False)
            wf0_s = torch.nn.functional.interpolate(warp_pixel(f0, flow_full[:, 0:2]), scale_factor=inv_s, mode="bilinear", align_corners=False)
            wf1_s = torch.nn.functional.interpolate(warp_pixel(f1, flow_full[:, 2:4]), scale_factor=inv_s, mode="bilinear", align_corners=False)
            m_s = torch.nn.functional.interpolate(m_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
            r_s = torch.nn.functional.interpolate(r_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
            feat_s = torch.nn.functional.interpolate(feat_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
            fl_s = torch.nn.functional.interpolate(flow_full, scale_factor=inv_s, mode="bilinear", align_corners=False) * inv_s

            # Record un-gained raw channel quantiles (because _block_channels applies gain=0.0625 to mask/rig/rig_copy)
            raw_ungained = torch.cat([w0_s, r_s, w1_s, m_s, wf0_s, wf1_s, feat_s, r_s, fl_s], dim=1)
            rec_in(bi, raw_ungained)
            x_in = torch.cat([w0_s, r_s * 0.0625, w1_s, m_s * 0.0625, wf0_s, wf1_s, feat_s, r_s * 0.0625, fl_s], dim=1)
            dtmp = trace_block(bi, x_in)
            if bi < 3:
                flow_full = flow_full + torch.nn.functional.interpolate(dtmp[:, 0:4], scale_factor=float(s), mode="bilinear", align_corners=False) * float(s)
                m_full = torch.nn.functional.interpolate(dtmp[:, 4:5], scale_factor=float(s), mode="bilinear", align_corners=False)
                r_full = torch.nn.functional.interpolate(dtmp[:, 5:6], scale_factor=float(s), mode="bilinear", align_corners=False)
                feat_full = torch.nn.functional.interpolate(dtmp[:, 6:13], scale_factor=float(s), mode="bilinear", align_corners=False)
    act_max = {k: float(np.percentile(v, 95)) if v else 1.0 for k, v in act_samples.items()}
    in_cmax = [
        [float(np.percentile(ch_v, 95)) if ch_v else 0.0 for ch_v in blk_v]
        for blk_v in in_samples
    ]
    return act_max, in_cmax


def export_bundle(
    ckpt_path: Path,
    out_dir: Path,
    calib_pairs: list[tuple[torch.Tensor, torch.Tensor, torch.Tensor | None]],
    calibrated: tuple[dict[str, float], list[list[float]]] | None = None,
) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    net = CamFlowNet()
    state = torch.load(ckpt_path, map_location="cpu", weights_only=True)
    if "model" in state:
        state = state["model"]
    net.load_state_dict(state, strict=True)
    net.eval()

    act_max, in_cmax = calibrate(net, calib_pairs) if calibrated is None else calibrated
    sd = {k: v.detach().float().cpu().numpy() for k, v in net.state_dict().items()}

    files = {}
    ops, t, q = _head_file(sd, act_max)
    head_sha = rpvnn.write(
        out_dir / "cam_head.rpvnn",
        ops,
        t,
        ["input"],
        ["head.cnn3"],
        1,
        NO_MANIFEST,
        crop_to_scale=False,
        int8=q,
        input_channels=3,
        extra={"domain": rpvnn.PART},
    )
    files["head"] = {
        "file": "cam_head.rpvnn",
        "sha256": head_sha,
        "input": "rgb picture, float, padded size",
        "output": "k2 form, 16 channels",
    }

    blocks = []
    for i in range(4):
        out_ch = 6 if i == 3 else 13
        channels, quads = _block_channels(i, in_cmax[i])
        ops, t, q = _block_file(sd, act_max, i, channels, quads, out_ch)
        name = f"cam_block{i}.rpvnn"
        sha = rpvnn.write(
            out_dir / name,
            ops,
            t,
            ["input"],
            [f"b{i}.last"],
            1,
            NO_MANIFEST,
            crop_to_scale=False,
            int8=q,
            input_channels=len(channels),
            extra={"domain": rpvnn.PART, "input_form": "int8-codes", "residual_skip": "int8"},
        )
        b_entry = {
            "index": i,
            "file": name,
            "sha256": sha,
            "s": SCALES[i],
            "c": WIDTHS[i],
            "cin": len(channels),
            "channels": channels,
            "quads": quads,
            "output_channels": out_ch * 16,
        }
        if i == 0:
            s_q0 = quads[0]["scale"]
            s_q1 = quads[1]["scale"]
            b_entry["one_code"] = int(np.clip(np.round(np.float32(1.0) / np.float32(s_q0)), -127, 127))
            b_entry["half_code"] = int(np.clip(np.round(np.float32(0.5) / np.float32(s_q1)), -127, 127))
        blocks.append(b_entry)

    man = {
        "network": "CamFlow v1 (in-house bidirectional midpoint flow + occlusion + cadence rigidity)",
        "pad_multiple": 64,
        "lrelu_slope": SLOPE,
        "head": files["head"],
        "blocks": blocks,
        "block_output_order_13": [{"phase": P, "sub": s, "ch": c} for (P, s, c) in block_out_order(13)],
        "block_output_order_6": [{"phase": P, "sub": s, "ch": c} for (P, s, c) in block_out_order(6)],
    }
    (out_dir / "camflow-v1.json").write_text(json.dumps(man, indent=1))
    return man
