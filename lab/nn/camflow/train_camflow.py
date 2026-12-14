"""Train CamFlow v1 in bf16 + QAT INT8 using multi-plane synthetic ground truth and offline RIFE 4.26 distillation.

Safety & guardrails built into the loop (checked every 200 steps):
- Aborts immediately on any kernel/guard GPU Xid latch.
- Saves checkpoint and pauses if ~/.local/bin/rpv (Pedro's desktop player) or hypr-isolado GPU lock is active.
"""
from __future__ import annotations

import importlib.util
import json
import os
import random
import subprocess
import sys
import time
from pathlib import Path

os.environ.setdefault("OMP_NUM_THREADS", "4")
os.environ.setdefault("MKL_NUM_THREADS", "4")

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE.parent))

from camflow.arch import CamFlowNet, synthesize_at_t, warp_pixel  # noqa: E402
from camflow.camflow_export import calibrate, export_bundle  # noqa: E402
from camflow.dataset import RealTripletDataset, extract_sequences, load_quartets, synth_multiplane_batch  # noqa: E402

VSRIFE_DIR = Path("/home/pedro/.local/lib/python3.14/site-packages/vsrife")
TEACHER_PKL = VSRIFE_DIR / "models/flownet_v4.26.pkl"
CKPT_DIR = Path("/tmp/rpv-camflow-data/ckpts")
BUNDLE_DIR = HERE / "bundle"


def check_xid_or_abort() -> None:
    latches = [
        Path("/home/pedro/dev/active/rpv/target/GPU-XID-STOP"),
        Path.home() / ".local/share/hypr-isolado/run/XID-ALERT",
    ]
    for p in latches:
        if p.exists():
            raise RuntimeError(f"Xid latch present at {p}; aborting GPU training immediately")
    res = subprocess.run(["journalctl", "-k", "-n", "25", "--no-pager"], capture_output=True, text=True)
    for line in res.stdout.splitlines():
        if "NVRM: Xid" in line or "GPU has fallen off" in line:
            raise RuntimeError(f"Kernel Xid detected: {line}")


def desktop_player_busy() -> bool:
    """True when Pedro's ~/.local/bin/rpv or hypr-isolado GPU lock is held."""
    rpv_bin = str(Path.home() / ".local/bin/rpv")
    res = subprocess.run(["ps", "-eo", "args"], capture_output=True, text=True)
    for line in res.stdout.splitlines():
        if line.strip().startswith(rpv_bin):
            return True
    hi_run = Path.home() / ".local/share/hypr-isolado/run"
    if hi_run.exists() and any(hi_run.glob("*.pid")):
        return True
    return False


def load_teacher(device: torch.device):
    """Load offline RIFE 4.26 teacher from vsrife (never shipped in rpv)."""
    import types
    pkg = types.ModuleType("vsrife_teacher")
    pkg.__path__ = [str(VSRIFE_DIR)]
    sys.modules["vsrife_teacher"] = pkg

    spec_w = importlib.util.spec_from_file_location("vsrife_teacher.warplayer", VSRIFE_DIR / "warplayer.py")
    mod_w = importlib.util.module_from_spec(spec_w)
    sys.modules["vsrife_teacher.warplayer"] = mod_w
    spec_w.loader.exec_module(mod_w)

    spec_m = importlib.util.spec_from_file_location("vsrife_teacher.IFNet_HDv3_v4_26", VSRIFE_DIR / "IFNet_HDv3_v4_26.py")
    mod_m = importlib.util.module_from_spec(spec_m)
    sys.modules["vsrife_teacher.IFNet_HDv3_v4_26"] = mod_m
    spec_m.loader.exec_module(mod_m)

    teacher = mod_m.IFNet(scale=1, ensemble=False).to(device)
    sd = torch.load(TEACHER_PKL, map_location="cpu", weights_only=True)
    sd = {
        k.replace("module.", "", 1): v
        for k, v in sd.items()
        if k.startswith("module.") and not k.startswith(("module.teacher.", "module.caltime."))
    }
    teacher.load_state_dict(sd, strict=True)
    teacher.eval()
    for p in teacher.parameters():
        p.requires_grad_(False)
    return teacher


def teacher_infer(teacher, img0: torch.Tensor, img1: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """Run offline RIFE 4.26 teacher at t=0.5, returning (flow_full, mask_prob, conf_map)."""
    B, _, H, W = img0.shape
    tenFlow_div = [torch.tensor((W - 1) / 2.0, device=img0.device), torch.tensor((H - 1) / 2.0, device=img0.device)]
    gx = torch.linspace(-1.0, 1.0, W, device=img0.device).view(1, 1, 1, W).expand(B, -1, H, -1)
    gy = torch.linspace(-1.0, 1.0, H, device=img0.device).view(1, 1, H, 1).expand(B, -1, -1, W)
    backwarp_tenGrid = torch.cat([gx, gy], dim=1)
    t_plane = torch.full((B, 1, H, W), 0.5, device=img0.device, dtype=img0.dtype)

    # Replicate IFNet forward to access final flow, mask and warps
    with torch.no_grad(), torch.autocast("cuda", dtype=torch.bfloat16):
        f0 = teacher.encode(img0)
        f1 = teacher.encode(img1)
        blocks = [teacher.block0, teacher.block1, teacher.block2, teacher.block3, teacher.block4]
        warped0, warped1 = img0, img1
        flow = None
        mask = None
        from vsrife_teacher.warplayer import warp
        for i, blk in enumerate(blocks):
            if flow is None:
                flow, mask, feat = blk(torch.cat((img0, img1, f0, f1, t_plane), 1), None, scale=teacher.scale_list[i])
            else:
                wf0 = warp(f0, flow[:, :2], tenFlow_div, backwarp_tenGrid)
                wf1 = warp(f1, flow[:, 2:4], tenFlow_div, backwarp_tenGrid)
                fd, mask, feat = blk(torch.cat((warped0, warped1, wf0, wf1, t_plane, mask, feat), 1), flow, scale=teacher.scale_list[i])
                flow = flow + fd
            warped0 = warp(img0, flow[:, :2], tenFlow_div, backwarp_tenGrid)
            warped1 = warp(img1, flow[:, 2:4], tenFlow_div, backwarp_tenGrid)
        # Photometric consistency weight so we never distill RIFE ghosts
        err = (warped0.float() - warped1.float()).abs().mean(dim=1, keepdim=True)
        conf = torch.exp(-14.0 * err)
        return flow.float(), torch.sigmoid(mask.float()), conf


def charbonnier(x: torch.Tensor, y: torch.Tensor, eps: float = 1e-3) -> torch.Tensor:
    return torch.sqrt((x - y) ** 2 + eps * eps).mean()


def laplacian_loss(x: torch.Tensor, y: torch.Tensor) -> torch.Tensor:
    k = torch.tensor([[0.0, 1.0, 0.0], [1.0, -4.0, 1.0], [0.0, 1.0, 0.0]], device=x.device, dtype=torch.float32)
    k = k.view(1, 1, 3, 3).expand(x.shape[1], 1, 3, 3)
    lx = F.conv2d(x.float(), k, padding=1, groups=x.shape[1])
    ly = F.conv2d(y.float(), k, padding=1, groups=y.shape[1])
    return charbonnier(lx, ly, eps=1e-3)


def tv_edge_aware(flow_half: torch.Tensor, m_logit: torch.Tensor, img0: torch.Tensor) -> torch.Tensor:
    """Edge-aware smoothness on flow and mask logits to eliminate k2 transpose-conv checkerboards."""
    img_h = F.interpolate(img0.float(), size=flow_half.shape[-2:], mode="bilinear", align_corners=False)
    gx = (img_h[:, :, :, 1:] - img_h[:, :, :, :-1]).abs().mean(dim=1, keepdim=True)
    gy = (img_h[:, :, 1:, :] - img_h[:, :, :-1, :]).abs().mean(dim=1, keepdim=True)
    wx = torch.exp(-8.0 * gx)
    wy = torch.exp(-8.0 * gy)
    fx = (flow_half[:, :, :, 1:] - flow_half[:, :, :, :-1]).abs() * wx
    fy = (flow_half[:, :, 1:, :] - flow_half[:, :, :-1, :]).abs() * wy
    mx = (m_logit[:, :, :, 1:] - m_logit[:, :, :, :-1]).abs() * wx
    my = (m_logit[:, :, 1:, :] - m_logit[:, :, :-1, :]).abs() * wy
    return fx.mean() + fy.mean() + mx.mean() + my.mean()


def _seed_act_max(net: CamFlowNet, act_max: dict[str, float]) -> None:
    mapping = [
        ("head.cnn1", net.encode.cnn1),
        ("head.cnn2", net.encode.cnn2),
        ("head.cnn3", net.encode.cnn3),
    ]
    for bi in range(4):
        blk = net.blocks[bi]
        mapping.append((f"b{bi}.conv0.1", blk.conv0_1))
        for rj, res in enumerate(blk.convblock):
            mapping.append((f"b{bi}.res{rj}", res.conv))
        mapping.append((f"b{bi}.last", blk.lastconv))
    for name, mod in mapping:
        mod.act_max.fill_(float(act_max[name]))


def _extract_act_max(net: CamFlowNet) -> dict[str, float]:
    out = {
        "head.cnn1": float(net.encode.cnn1.act_max.item()),
        "head.cnn2": float(net.encode.cnn2.act_max.item()),
        "head.cnn3": float(net.encode.cnn3.act_max.item()),
    }
    for bi in range(4):
        blk = net.blocks[bi]
        out[f"b{bi}.conv0.1"] = float(blk.conv0_1.act_max.item())
        for rj, res in enumerate(blk.convblock):
            out[f"b{bi}.res{rj}"] = float(res.conv.act_max.item())
        out[f"b{bi}.last"] = float(blk.lastconv.act_max.item())
    return out


def train(steps_bf16: int = 22000, steps_qat: int = 5000, batch_size: int = 16, resume_bf16_ckpt: Path | None = None) -> Path:
    torch.set_num_threads(4)
    torch.backends.cudnn.benchmark = True
    device = torch.device("cuda")

    seqs = extract_sequences()
    quartets = load_quartets(seqs)
    if len(quartets) < 50:
        raise RuntimeError(f"Insufficient training quartets extracted: {len(quartets)}")
    ds = RealTripletDataset(quartets, crop=256)
    teacher = load_teacher(device)

    net = CamFlowNet().to(device)
    if resume_bf16_ckpt is not None and resume_bf16_ckpt.is_file():
        st = torch.load(resume_bf16_ckpt, map_location="cpu", weights_only=True)
        net.load_state_dict(st.get("model", st), strict=True)
        print(f"Resumed bf16 weights from {resume_bf16_ckpt}", flush=True)
    CKPT_DIR.mkdir(parents=True, exist_ok=True)
    ckpt_bf16 = CKPT_DIR / "camflow_bf16.pt"
    ckpt_qat = CKPT_DIR / "camflow_qat.pt"

    # Phase 1: bf16 training
    opt = torch.optim.AdamW(net.parameters(), lr=1.8e-4 if resume_bf16_ckpt else 3e-4, weight_decay=1e-4)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=steps_bf16, eta_min=2e-5)

    t0 = time.time()
    for step in range(1, steps_bf16 + 1):
        if step % 200 == 0 or step == 1:
            check_xid_or_abort()
            while desktop_player_busy():
                torch.save({"model": net.state_dict(), "step": step}, ckpt_bf16)
                time.sleep(5.0)

        use_synth = (step % 2 == 0)
        opt.zero_grad(set_to_none=True)

        with torch.autocast("cuda", dtype=torch.bfloat16):
            if use_synth:
                _, bg_pool, _ = ds.sample_batch(batch_size, device)
                _, fg_pool, _ = ds.sample_batch(batch_size, device)
                t_eval = random.uniform(0.1, 0.9)
                sb = synth_multiplane_batch(bg_pool, fg_pool, t_eval=t_eval, device=device)

                # 55% warm-start with previous flow, 45% cold start
                use_prev = (random.random() < 0.55)
                prev_f = sb["prev_flow_gt"] if use_prev else None
                has_prev = torch.ones(batch_size, device=device) if use_prev else torch.zeros(batch_size, device=device)
                out = net.forward_pair(sb["img0"], sb["img1"], prev_flow=prev_f, has_prev=has_prev)

                flow_up = F.interpolate(out["flow_half"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
                m_up = F.interpolate(out["m_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
                r_up = F.interpolate(out["r_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)

                v_gt = torch.cat([sb["v0_gt"], sb["v1_gt"]], dim=1)
                loss_flow = charbonnier(flow_up, v_gt, eps=0.1) * 0.25
                bce_occ = (F.binary_cross_entropy_with_logits(m_up, sb["m_gt"], reduction="none") * sb["m_valid"]).sum() / sb["m_valid"].sum().clamp(min=1.0)
                vis_mask = 1.0 - sb["m_valid"]
                bce_center = (F.binary_cross_entropy_with_logits(m_up, torch.full_like(m_up, 0.5), reduction="none") * vis_mask).sum() / vis_mask.sum().clamp(min=1.0)
                loss_occ = bce_occ + 0.15 * bce_center
                loss_rig = F.binary_cross_entropy_with_logits(r_up, sb["r_gt"])
                syn_mid = synthesize_at_t(sb["img0"], sb["img1"], out, t=0.5, asymmetric_lanczos=False)
                syn_t = synthesize_at_t(sb["img0"], sb["img1"], out, t=t_eval, asymmetric_lanczos=False)
                loss_photo = charbonnier(syn_mid, sb["img_mid"]) + 0.8 * charbonnier(syn_t, sb["img_t"]) + 0.35 * laplacian_loss(syn_t, sb["img_t"])
                loss_tv = 0.015 * tv_edge_aware(out["flow_half"].float(), out["m_logit"].float(), sb["img0"])
                loss = loss_flow + 0.6 * loss_occ + 0.4 * loss_rig + 1.5 * loss_photo + loss_tv
            else:
                f_prev, f_a, f_b = ds.sample_batch(batch_size, device)
                prev_f = None
                has_prev = torch.zeros(batch_size, device=device)
                if random.random() < 0.55:
                    with torch.no_grad():
                        out_prev = net.forward_pair(f_prev, f_a)
                        prev_f = out_prev["flow_half"].detach()
                    has_prev = torch.ones(batch_size, device=device)

                out = net.forward_pair(f_a, f_b, prev_flow=prev_f, has_prev=has_prev)
                flow_up = F.interpolate(out["flow_half"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
                m_up = F.interpolate(out["m_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
                t_flow, t_mask, t_conf = teacher_infer(teacher, f_a, f_b)

                loss_distill = (torch.sqrt((flow_up - t_flow) ** 2 + 0.01) * t_conf).mean() * 0.22
                loss_mask = 0.25 * F.binary_cross_entropy_with_logits(m_up, t_mask)
                w0 = warp_pixel(f_a.float(), flow_up[:, 0:2])
                w1 = warp_pixel(f_b.float(), flow_up[:, 2:4])
                # Real 3-frame midpoint supervision: (f_prev, f_b) -> f_a where both steps have clean motion (no 2s hold or cut)
                d_pa = (f_a - f_prev).abs().mean(dim=(1, 2, 3), keepdim=True)
                d_ab = (f_b - f_a).abs().mean(dim=(1, 2, 3), keepdim=True)
                d_pb = (f_b - f_prev).abs().mean(dim=(1, 2, 3), keepdim=True)
                valid_mid = ((d_pa > 0.004) & (d_ab > 0.004) & (d_pb < 0.18)).float()
                out_skip = net.forward_pair(f_prev, f_b)
                syn_real_mid = synthesize_at_t(f_prev, f_b, out_skip, t=0.5, asymmetric_lanczos=False)
                loss_real_mid = ((torch.sqrt((syn_real_mid - f_a.float()) ** 2 + 1e-6)) * valid_mid).mean() * 1.4
                loss_warp = (charbonnier(w0, w1, eps=1e-3) * 0.4 + laplacian_loss(w0, w1) * 0.15)
                loss_tv = 0.015 * tv_edge_aware(out["flow_half"].float(), out["m_logit"].float(), f_a)
                loss = loss_distill + loss_mask + loss_warp + loss_real_mid + loss_tv

        loss.backward()
        torch.nn.utils.clip_grad_norm_(net.parameters(), 2.0)
        opt.step()
        sched.step()

        if step % 1000 == 0 or step == steps_bf16:
            dt = time.time() - t0
            print(f"[bf16 {step:5d}/{steps_bf16}] loss={loss.item():.4f} elapsed={dt:.1f}s", flush=True)
            torch.save({"model": net.state_dict(), "step": step}, ckpt_bf16)

    # Calibrate quantile activation/quad maxima on 40 mixed pairs (24 real + 16 synth) and seed QAT buffers
    net.eval()
    calib_pairs: list[tuple[torch.Tensor, torch.Tensor, torch.Tensor | None]] = []
    for k in range(10):
        if k < 6:
            _, fa, fb = ds.sample_batch(4, device)
            pf0 = None
        else:
            _, bg_c, _ = ds.sample_batch(4, device)
            _, fg_c, _ = ds.sample_batch(4, device)
            sbc = synth_multiplane_batch(bg_c, fg_c, t_eval=0.5, device=device)
            fa, fb, pf0 = sbc["img0"], sbc["img1"], sbc["prev_flow_gt"]
        with torch.no_grad():
            pf = net.forward_pair(fa, fb, prev_flow=pf0)["flow_half"]
        calib_pairs.append((fa, fb, pf))
        calib_pairs.append((fa, fb, None))
    init_act_max, in_cmax = calibrate(net, calib_pairs)
    _seed_act_max(net, init_act_max)
    quad_max_all = []
    for bi in range(4):
        qmax = []
        gains = [1.0] * len(in_cmax[bi])
        if bi > 0:
            gains[3] = 0.0625
            gains[7] = 0.0625
            gains[23] = 0.0625
        for qd in range(len(in_cmax[bi]) // 4):
            qmax.append(max(in_cmax[bi][k] * gains[k] for k in range(4 * qd, 4 * qd + 4)))
        quad_max_all.append(qmax)
    net.qat_input_quad_max = quad_max_all

    # Phase 2: QAT INT8 fine-tuning (float32 exact simulation, keeping teacher mask & midpoint supervision)
    net.train()
    net.set_qat(active=True, frozen=False)
    opt_q = torch.optim.AdamW(net.parameters(), lr=6e-5, weight_decay=1e-4)
    sched_q = torch.optim.lr_scheduler.CosineAnnealingLR(opt_q, T_max=steps_qat, eta_min=1e-5)

    for step in range(1, steps_qat + 1):
        if step % 200 == 0:
            check_xid_or_abort()
            while desktop_player_busy():
                torch.save({"model": net.state_dict(), "step": step}, ckpt_qat)
                time.sleep(5.0)
        if step == int(steps_qat * 0.6):
            net.set_qat(active=True, frozen=True)

        opt_q.zero_grad(set_to_none=True)
        use_synth = (step % 2 == 0)
        if use_synth:
            _, bg_pool, _ = ds.sample_batch(batch_size, device)
            _, fg_pool, _ = ds.sample_batch(batch_size, device)
            t_eval = random.uniform(0.1, 0.9)
            sb = synth_multiplane_batch(bg_pool, fg_pool, t_eval=t_eval, device=device)
            use_prev = (random.random() < 0.55)
            prev_f = sb["prev_flow_gt"] if use_prev else None
            has_prev = torch.ones(batch_size, device=device) if use_prev else torch.zeros(batch_size, device=device)
            out = net.forward_pair(sb["img0"], sb["img1"], prev_flow=prev_f, has_prev=has_prev)
            flow_up = F.interpolate(out["flow_half"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
            m_up = F.interpolate(out["m_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
            r_up = F.interpolate(out["r_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
            v_gt = torch.cat([sb["v0_gt"], sb["v1_gt"]], dim=1)
            loss_flow = charbonnier(flow_up, v_gt, eps=0.1) * 0.25
            bce_occ = (F.binary_cross_entropy_with_logits(m_up, sb["m_gt"], reduction="none") * sb["m_valid"]).sum() / sb["m_valid"].sum().clamp(min=1.0)
            vis_mask = 1.0 - sb["m_valid"]
            bce_center = (F.binary_cross_entropy_with_logits(m_up, torch.full_like(m_up, 0.5), reduction="none") * vis_mask).sum() / vis_mask.sum().clamp(min=1.0)
            loss_occ = bce_occ + 0.15 * bce_center
            loss_rig = F.binary_cross_entropy_with_logits(r_up, sb["r_gt"])
            syn_t = synthesize_at_t(sb["img0"], sb["img1"], out, t=t_eval, asymmetric_lanczos=False)
            loss_tv = 0.015 * tv_edge_aware(out["flow_half"].float(), out["m_logit"].float(), sb["img0"])
            loss = loss_flow + 0.6 * loss_occ + 0.4 * loss_rig + 1.5 * charbonnier(syn_t, sb["img_t"]) + loss_tv
        else:
            f_prev, f_a, f_b = ds.sample_batch(batch_size, device)
            out = net.forward_pair(f_a, f_b)
            flow_up = F.interpolate(out["flow_half"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
            m_up = F.interpolate(out["m_logit"].float(), scale_factor=2.0, mode="bilinear", align_corners=False)
            t_flow, t_mask, t_conf = teacher_infer(teacher, f_a, f_b)
            loss_distill = (torch.sqrt((flow_up - t_flow) ** 2 + 0.01) * t_conf).mean() * 0.22
            loss_mask = 0.25 * F.binary_cross_entropy_with_logits(m_up, t_mask)
            w0 = warp_pixel(f_a, flow_up[:, 0:2])
            w1 = warp_pixel(f_b, flow_up[:, 2:4])
            d_pa = (f_a - f_prev).abs().mean(dim=(1, 2, 3), keepdim=True)
            d_ab = (f_b - f_a).abs().mean(dim=(1, 2, 3), keepdim=True)
            d_pb = (f_b - f_prev).abs().mean(dim=(1, 2, 3), keepdim=True)
            valid_mid = ((d_pa > 0.004) & (d_ab > 0.004) & (d_pb < 0.18)).float()
            out_skip = net.forward_pair(f_prev, f_b)
            syn_real_mid = synthesize_at_t(f_prev, f_b, out_skip, t=0.5, asymmetric_lanczos=False)
            loss_real_mid = ((torch.sqrt((syn_real_mid - f_a.float()) ** 2 + 1e-6)) * valid_mid).mean() * 1.4
            loss_tv = 0.015 * tv_edge_aware(out["flow_half"].float(), out["m_logit"].float(), f_a)
            loss = loss_distill + loss_mask + 0.4 * charbonnier(w0, w1) + loss_real_mid + loss_tv

        loss.backward()
        torch.nn.utils.clip_grad_norm_(net.parameters(), 1.5)
        opt_q.step()
        sched_q.step()

        if step % 1000 == 0 or step == steps_qat:
            print(f"[qat  {step:5d}/{steps_qat}] loss={loss.item():.4f}", flush=True)
            torch.save({"model": net.state_dict(), "step": step}, ckpt_qat)

    # Export final .rpvnn bundle using the exact frozen QAT act_max and calibrated in_cmax
    frozen_act_max = _extract_act_max(net)
    net.set_qat(active=False)
    net.eval()
    calib_cpu = [(fa.cpu(), fb.cpu(), pf.cpu() if pf is not None else None) for fa, fb, pf in calib_pairs]
    net_cpu = net.cpu()
    torch.save({"model": net_cpu.state_dict()}, ckpt_qat)
    man = export_bundle(ckpt_qat, BUNDLE_DIR, calib_cpu, calibrated=(frozen_act_max, in_cmax))
    print("Exported CamFlow v1 bundle:", json.dumps({
        "head": man["head"]["sha256"],
        **{b["file"]: b["sha256"] for b in man["blocks"]},
    }, indent=2))
    return BUNDLE_DIR


if __name__ == "__main__":
    train()
