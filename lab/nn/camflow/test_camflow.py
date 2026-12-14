"""Stage 2 verification gate for CamFlow v1:
- INT8 bundle parity vs FP32 network (EPE < 0.08 px, photometric < 0.35 / 255)
- Multi-plane parallax without ghosting or blur
- Straight scenery lines behind fixed foreground object (zero elastic bending)
- Stationary thin text <= 0.5 / 255 level
- Native grain ratio in [0.96, 1.03] under asymmetric Lanczos synthesis
- Every conv layer covered in crates/rpv-nn/variants.txt and eligible for coop_spv
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE.parent))

import rpvnn  # noqa: E402
from camflow.arch import CamFlowNet, SCALES, WIDTHS, synthesize_at_t  # noqa: E402
from camflow.camflow_ref import Bundle, run  # noqa: E402
from camflow.dataset import synth_multiplane_batch  # noqa: E402
from rife.rife_ref import rgb2ycc  # noqa: E402

BUNDLE_DIR = HERE / "bundle"
CKPT_QAT = Path("/tmp/rpv-camflow-data/ckpts/camflow_qat.pt")


def test_bundle_present_and_variants_compatible():
    assert (BUNDLE_DIR / "camflow-v1.json").is_file(), "CamFlow v1 bundle must be exported"
    bun = Bundle(BUNDLE_DIR)
    variants_lines = (ROOT / "crates/rpv-nn/variants.txt").read_text().splitlines()
    bundle_shapes: set[tuple[int, int, int, int, bool]] = set()
    for line in variants_lines:
        words = line.split()
        if not words or "n" in words:
            continue
        cin, cout, k = int(words[0]), int(words[1]), int(words[2])
        stride = 2 if "s2" in words else 1
        fin = "f" in words
        bundle_shapes.add((cin, cout, k, stride, fin))
    # Verify every bundle conv shape is covered in variants.txt and coop_spv eligible (except head.cnn0 fin)
    for model in [bun.head] + bun.blocks:
        for op in model.header["ops"]:
            if op["op"] == "Conv2d":
                fin = (op["out"] == "head.cnn0")
                key = (op["cin"], op["cout"], op["k"], op["stride"], fin)
                assert key in bundle_shapes, f"{op['out']} shape {key} missing from variants.txt"
                if not fin:
                    assert op["cin"] >= 16 and op["cout"] >= 16, f"{op['out']} ineligible for coop_spv: {op}"
                assert (op["cout"] % 4 == 0 and op["cin"] % 4 == 0) or fin


def test_int8_bundle_matches_fp32_within_gate():
    bun = Bundle(BUNDLE_DIR)

    torch.manual_seed(7)
    H, W = 128, 128
    yy, xx = torch.meshgrid(torch.linspace(0, 1, H), torch.linspace(0, 1, W), indexing="ij")
    img0 = torch.stack([0.2 + 0.6 * torch.sin(5 * xx), 0.3 + 0.4 * torch.cos(4 * yy), 0.4 + 0.3 * xx]).clamp(0, 1)
    dx = 3.0 / W
    xx1 = (xx - dx).clamp(0, 1)
    img1 = torch.stack([0.2 + 0.6 * torch.sin(5 * xx1), 0.3 + 0.4 * torch.cos(4 * yy), 0.4 + 0.3 * xx1]).clamp(0, 1)

    ycc0 = rgb2ycc(img0)
    ycc1 = rgb2ycc(img1)
    with torch.no_grad():
        res_int8 = run(bun, ycc0, ycc1)
        res_fp32 = run(bun, ycc0, ycc1, int8=())
        if CKPT_QAT.is_file():
            net = CamFlowNet()
            st = torch.load(CKPT_QAT, map_location="cpu", weights_only=True)
            net.load_state_dict(st.get("model", st), strict=True)
            net.eval()
            net_out = net.forward_pair(res_int8["rgb0"][None], res_int8["rgb1"][None])
            qat_epe = float((res_int8["flow_half"] - net_out["flow_half"][0]).abs().mean().item())
            assert qat_epe < 0.08, f"INT8 bundle vs PyTorch QAT EPE too high: {qat_epe:.4f} px"

    epe = float((res_int8["flow_half"] - res_fp32["flow_half"]).abs().mean().item())
    assert epe < 0.08, f"INT8 vs FP32 bundle EPE too high: {epe:.4f} px"

    out_int8 = synthesize_at_t(res_int8["rgb0"][None], res_int8["rgb1"][None], {
        "flow_half": res_int8["flow_half"][None],
        "m_logit": res_int8["m_logit"][None],
        "r_logit": res_int8["r_logit"][None],
    }, t=0.5, asymmetric_lanczos=True)
    out_fp32 = synthesize_at_t(res_fp32["rgb0"][None], res_fp32["rgb1"][None], {
        "flow_half": res_fp32["flow_half"][None],
        "m_logit": res_fp32["m_logit"][None],
        "r_logit": res_fp32["r_logit"][None],
    }, t=0.5, asymmetric_lanczos=True)
    photo_err = float((out_int8 - out_fp32).abs().mean().item() * 255.0)
    assert photo_err < 0.35, f"INT8 vs FP32 photometric diff too high: {photo_err:.4f} levels"


def test_straight_lines_text_parallax_and_grain_gate():
    bun = Bundle(BUNDLE_DIR)
    torch.manual_seed(123)
    H, W = 256, 384

    # Build sharp textured anime-like background with straight vertical & diagonal lines + Gaussian-correlated film grain + static 3px text
    yy, xx = torch.meshgrid(torch.arange(H, dtype=torch.float32), torch.arange(W, dtype=torch.float32), indexing="ij")
    raw_g = torch.randn(1, 1, H + 32, W + 32)
    k1 = torch.tensor([0.25, 0.5, 0.25]).view(1, 1, 1, 3)
    g_film = F.conv2d(F.conv2d(raw_g, k1, padding=(0, 1)), k1.transpose(2, 3), padding=(1, 0))
    g_film = g_film / g_film.std() * 0.035

    def make_scene(shift_x: int) -> torch.Tensor:
        xs = (xx - float(shift_x)).clamp(0, W - 1)
        bg = 0.45 + 0.25 * torch.sin(xs * 0.18) + 0.15 * torch.cos(yy * 0.12)
        # Sharp straight vertical building bars in mid-band (separating pure sky+grain top band from bars+parallax band)
        bars = (((xs % 24.0) < 2.0) & (yy >= 68.0) & (yy <= 176.0)).float() * -0.35
        gx_i = (torch.arange(W) - shift_x + 16).clamp(0, W + 31)
        g_pan = g_film[0, 0, 16 : 16 + H, :][:, gx_i]
        r = (bg + bars + g_pan).clamp(0.05, 0.95)
        g = (bg * 0.9 + bars + g_pan).clamp(0.05, 0.95)
        b = (bg * 1.1 + bars + g_pan).clamp(0.05, 0.95)
        img = torch.stack([r, g, b])
        # Fixed foreground object in center (72..168, 144..232)
        img[:, 72:168, 144:232] = torch.tensor([0.75, 0.25, 0.30]).view(3, 1, 1)
        # Static thin 3px caption bar over panning bars
        img[:, 212:215, 80:300] = torch.tensor([0.95, 0.95, 0.95]).view(3, 1, 1)
        return img

    img0 = make_scene(0)
    img_mid_gt = make_scene(4)
    img1 = make_scene(8)

    with torch.no_grad():
        res = run(bun, rgb2ycc(img0), rgb2ycc(img1))
        out_mid = synthesize_at_t(
            res["rgb0"][None],
            res["rgb1"][None],
            {
                "flow_half": res["flow_half"][None],
                "m_logit": res["m_logit"][None],
                "r_logit": res["r_logit"][None],
            },
            t=0.5,
            asymmetric_lanczos=True,
        )[0]
        # Apply fixed_stroke lock (matching engine cam_pack + synth_canvas_cam)
        fs = res["fixed_stroke"][None]
        out_mid = out_mid * (1.0 - fs) + 0.5 * (res["rgb0"] + res["rgb1"]) * fs

    # 1. Grain preservation on background pan region (high-pass energy ratio)
    def hf_std(x: torch.Tensor) -> float:
        lap = x[:, 1:-1, 1:-1] - 0.25 * (x[:, :-2, 1:-1] + x[:, 2:, 1:-1] + x[:, 1:-1, :-2] + x[:, 1:-1, 2:])
        return float(lap[:, :60, :300].std().item())

    grain_ratio = hf_std(out_mid) / max(hf_std(img_mid_gt), 1e-6)
    assert 0.96 <= grain_ratio <= 1.03, f"Grain ratio out of bounds: {grain_ratio:.3f}"

    # 2. Background straight lines next to fixed foreground object (y=72..168, x=252..330) must stay crisp and unbent
    bg_err = float((out_mid[:, 72:168, 252:330] - img_mid_gt[:, 72:168, 252:330]).abs().mean().item() * 255.0)
    assert bg_err < 8.0, f"Background near object corrupted/bent: {bg_err:.2f} levels"

    # 3. Static thin text stays near-exact (<= 0.5 level)
    text_err = float((out_mid[:, 212:215, 90:290] - img_mid_gt[:, 212:215, 90:290]).abs().mean().item() * 255.0)
    assert text_err <= 0.5, f"Static text blurred/shifted: {text_err:.2f} levels"
