"""Hybrid real-video + multi-plane synthetic anime dataset for CamFlow v1.

Extracts compact 4-frame sequences (f_{k-1}, f_k, f_{k+1}, f_{k+2}) into /tmp/rpv-camflow-data/
using ffmpeg (threads<=4, nice 19) while keeping canonical benchmark scenes held out.
Generates exact analytical multi-plane ground truth (v0*, v1*, occ m*, rigidity r*, I_t*) on GPU.
"""
from __future__ import annotations

import os
import random
import subprocess
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from PIL import Image

DATA_DIR = Path("/tmp/rpv-camflow-data")

# Held-out benchmark windows (never sampled for training):
# - Bokurano 18: entire episode held out for real visual benchmark
# - Mushoku S01E03 / S01E04: held out around 0:50-1:10, 12:30-13:00, 22:15-23:30
SOURCES = [
    ("/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv", [90, 220, 410, 620, 880, 1100]),
    ("/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E05.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv", [120, 310, 520, 740, 960, 1200]),
    ("/media/SSD/Animes/Mushoku Tensei - Isekai Ittara Honki Dasu - S01 [BD - 1080p - x265] [DUAL] [BRF]/Mushoku Tensei - Isekai Ittara Honki Dasu - S01E01 [BD - 1080p - x265] [DUAL] [BRF].mkv", [110, 260, 480, 690, 930, 1180]),
    ("/media/SSD/Animes/Mushoku Tensei - Isekai Ittara Honki Dasu - S01 [BD - 1080p - x265] [DUAL] [BRF]/Mushoku Tensei - Isekai Ittara Honki Dasu - S01E02 [BD - 1080p - x265] [DUAL] [BRF].mkv", [140, 340, 560, 810, 1040, 1220]),
    ("/media/SSD/Animes/Bokurano/Bokurano 01 - O Jogo.mkv", [150, 380, 610, 860, 1120]),
    ("/media/SSD/Animes/Bokurano/Bokurano 05 - Fraqueza.mkv", [160, 400, 640, 890, 1140]),
    ("/media/SSD/Animes/Jin-Roh (1999)/[ASUF e Heijin] Jin-Roh - The Wolf Brigade - Movie [02F32886].mkv", [240, 620, 1180, 1850, 2600, 3400, 4200]),
    ("/media/SSD/Animes/Kino no Tabi (2003) - Ryuusei/{Ryuusei}-Kino_no_Tabi-{01}-[969F9E9A].mp4", [130, 350, 590, 850, 1080]),
    ("/media/Backup HD/Animes/Frieren e a Jornada para o Além/Frieren.e.a.Jornada.para.o.Além.S01E01.1080p.BD.AAC.2.HEVC.Dual.Audio-RC.mkv", [180, 430, 720, 980, 1250]),
    ("/media/Backup HD/Animes/[YusukeFLA] Samurai Champloo [BD] [1080p]/Samurai Champloo 02 V3 [YusukeFLA RMZ].mkv", [150, 390, 660, 940, 1180]),
    ("/media/SSD/Filmes/Coraline e o Mundo Secreto (2009)/Coraline e o Mundo Secreto (2009) - 1080p Dual Áudio.mkv", [300, 900, 1600, 2400, 3200]),
]


def extract_sequences(out_dir: Path = DATA_DIR, max_clips: int = 58) -> list[Path]:
    """Extract short 16-frame 960x540 RGB bursts via ffmpeg (<=4 threads, compact <1.5 GB total)."""
    out_dir.mkdir(parents=True, exist_ok=True)
    seq_dirs: list[Path] = []
    idx = 0
    for src, times in SOURCES:
        if not Path(src).is_file():
            continue
        for ts in times:
            if idx >= max_clips:
                break
            d = out_dir / f"seq_{idx:03d}"
            if (d / "f_016.png").is_file():
                seq_dirs.append(d)
                idx += 1
                continue
            d.mkdir(parents=True, exist_ok=True)
            cmd = [
                "nice", "-n", "19",
                "ffmpeg", "-y", "-loglevel", "error",
                "-threads", "4",
                "-ss", str(ts),
                "-i", src,
                "-frames:v", "16",
                "-vf", "scale=960:540:flags=bicubic",
                str(d / "f_%03d.png"),
            ]
            res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
            if res.returncode == 0 and (d / "f_016.png").is_file():
                seq_dirs.append(d)
                idx += 1
            else:
                for p in d.glob("*"):
                    p.unlink()
                d.rmdir()
    return seq_dirs


def load_quartets(seq_dirs: list[Path]) -> list[tuple[np.ndarray, np.ndarray, np.ndarray]]:
    """Build filtered (k-1, k, k+1) motion triplets skipping cuts & identical static holds."""
    quartets = []
    for d in seq_dirs:
        frames = sorted(d.glob("f_*.png"))
        imgs = [np.asarray(Image.open(p).convert("RGB"), dtype=np.uint8) for p in frames]
        for i in range(1, len(imgs) - 1):
            a = imgs[i - 1].astype(np.int16)
            b = imgs[i].astype(np.int16)
            c = imgs[i + 1].astype(np.int16)
            d_bc = float(np.abs(b - c).mean())
            if 0.6 < d_bc < 38.0:  # exclude static duplicates and hard scene cuts
                quartets.append((imgs[i - 1], imgs[i], imgs[i + 1]))
    return quartets


class RealTripletDataset:
    def __init__(self, quartets: list[tuple[np.ndarray, np.ndarray, np.ndarray]], crop: int = 256):
        self.quartets = quartets
        self.crop = crop

    def sample_batch(self, batch_size: int, device: torch.device) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        B, C = batch_size, self.crop
        f_prev = np.empty((B, C, C, 3), dtype=np.uint8)
        f_a = np.empty((B, C, C, 3), dtype=np.uint8)
        f_b = np.empty((B, C, C, 3), dtype=np.uint8)
        n = len(self.quartets)
        for i in range(B):
            p, a, b = self.quartets[random.randrange(n)]
            H, W, _ = a.shape
            y0 = random.randint(0, H - C)
            x0 = random.randint(0, W - C)
            fp, fa, fb = p[y0 : y0 + C, x0 : x0 + C], a[y0 : y0 + C, x0 : x0 + C], b[y0 : y0 + C, x0 : x0 + C]
            if random.random() < 0.5:
                fp, fa, fb = fp[:, ::-1], fa[:, ::-1], fb[:, ::-1]
            if random.random() < 0.3:
                fp, fa, fb = fp[::-1, :], fa[::-1, :], fb[::-1, :]
            if random.random() < 0.25:
                # reverse temporal direction
                fp, fa, fb = fb, fa, fp
            f_prev[i] = fp
            f_a[i] = fa
            f_b[i] = fb
        to_t = lambda arr: torch.from_numpy(arr).to(device=device, dtype=torch.float32).permute(0, 3, 1, 2) / 255.0
        return to_t(f_prev), to_t(f_a), to_t(f_b)


def _sample_layer_at(img: torch.Tensor, dx: torch.Tensor, dy: torch.Tensor, scale: torch.Tensor) -> torch.Tensor:
    """Backward sample layer `img` (B,3,H,W) moved forward by (dx, dy) and zoom `scale` around center."""
    B, _, H, W = img.shape
    cx = (W - 1) * 0.5
    cy = (H - 1) * 0.5
    gx = torch.arange(W, device=img.device, dtype=torch.float32).view(1, 1, 1, W).expand(B, 1, H, W)
    gy = torch.arange(H, device=img.device, dtype=torch.float32).view(1, 1, H, 1).expand(B, 1, H, W)
    sx = cx + (gx - dx - cx) / scale
    sy = cy + (gy - dy - cy) / scale
    nx = sx * (2.0 / max(W - 1, 1)) - 1.0
    ny = sy * (2.0 / max(H - 1, 1)) - 1.0
    grid = torch.cat([nx, ny], dim=1).permute(0, 2, 3, 1)
    return F.grid_sample(img, grid, mode="bilinear", padding_mode="border", align_corners=True)


def _layer_flow_to_source(B: int, H: int, W: int, device: torch.device,
                          dx_t: torch.Tensor, dy_t: torch.Tensor, s_t: torch.Tensor,
                          dx_s: torch.Tensor, dy_s: torch.Tensor, s_s: torch.Tensor) -> torch.Tensor:
    """Exact pixel displacement from target frame at t to source frame at s: q_s(p) - p."""
    cx = (W - 1) * 0.5
    cy = (H - 1) * 0.5
    gx = torch.arange(W, device=device, dtype=torch.float32).view(1, 1, 1, W).expand(B, 1, H, W)
    gy = torch.arange(H, device=device, dtype=torch.float32).view(1, 1, H, 1).expand(B, 1, H, W)
    # World point p_world = (p - dx_t - c) / s_t + c; at source s: q_s = c + (p_world - c) * s_s + dx_s
    rx = s_s / s_t
    qx = cx + (gx - dx_t - cx) * rx + dx_s
    qy = cy + (gy - dy_t - cy) * rx + dy_s
    return torch.cat([qx - gx, qy - gy], dim=1)


def synth_multiplane_batch(
    bg_pool: torch.Tensor,
    fg_pool: torch.Tensor,
    t_eval: float,
    device: torch.device,
) -> dict[str, torch.Tensor]:
    """Synthesize a batch of multi-plane parallax + non-rigid character redraw + static HUD scenes
    with exact analytical ground truth at midpoint t=0.5 and target t_eval in (0, 1).
    bg_pool, fg_pool: (B, 3, H, W) float32 in [0, 1].
    """
    B, _, H, W = bg_pool.shape
    gx = torch.arange(W, device=device, dtype=torch.float32).view(1, 1, 1, W).expand(B, 1, H, W)
    gy = torch.arange(H, device=device, dtype=torch.float32).view(1, 1, H, 1).expand(B, 1, H, W)

    # Background pan + slight zoom + optional acceleration
    bg_vx = torch.empty(B, 1, 1, 1, device=device).uniform_(-16.0, 16.0)
    bg_vy = torch.empty(B, 1, 1, 1, device=device).uniform_(-10.0, 10.0)
    bg_ax = torch.empty(B, 1, 1, 1, device=device).uniform_(-2.0, 2.0)
    bg_ay = torch.empty(B, 1, 1, 1, device=device).uniform_(-1.5, 1.5)
    bg_zoom = 1.0 + torch.empty(B, 1, 1, 1, device=device).uniform_(-0.02, 0.02)

    # Overlay crisp vertical/horizontal architectural bars on 30% of synthetic backgrounds before warping
    has_bars = (torch.rand(B, 1, 1, 1, device=device) < 0.30).float()
    bar_x = ((gx % 28.0) < 2.0).float()
    bar_y = ((gy % 44.0) < 2.0).float() * 0.6
    bg_src = (bg_pool - 0.32 * has_bars * torch.maximum(bar_x, bar_y)).clamp(0.02, 0.98)

    # Foreground shape (rectangle/ellipse/soft-edge sprite or thin bars)
    has_fg = torch.rand(B, 1, 1, 1, device=device) < 0.85
    # 30% of foregrounds simulate non-rigid 2s/3s character redraw or static fixed HUD over pan
    is_nonrigid = (torch.rand(B, 1, 1, 1, device=device) < 0.30) & has_fg
    is_static_hud = (torch.rand(B, 1, 1, 1, device=device) < 0.25) & has_fg & (~is_nonrigid)

    par_scale = torch.empty(B, 1, 1, 1, device=device).uniform_(1.25, 1.80)
    fg_vx = torch.where(is_static_hud, torch.zeros_like(bg_vx), bg_vx * par_scale + torch.empty(B, 1, 1, 1, device=device).uniform_(-6.0, 6.0))
    fg_vy = torch.where(is_static_hud, torch.zeros_like(bg_vy), bg_vy * par_scale + torch.empty(B, 1, 1, 1, device=device).uniform_(-4.0, 4.0))

    # Build foreground mask in canonical midpoint frame (t=0.5)
    cx0 = torch.empty(B, 1, 1, 1, device=device).uniform_(0.22 * W, 0.78 * W)
    cy0 = torch.empty(B, 1, 1, 1, device=device).uniform_(0.22 * H, 0.78 * H)
    rw = torch.empty(B, 1, 1, 1, device=device).uniform_(28.0, 72.0)
    rh = torch.empty(B, 1, 1, 1, device=device).uniform_(28.0, 72.0)
    use_circle = torch.rand(B, 1, 1, 1, device=device) < 0.45
    dist_box = torch.maximum((gx - cx0).abs() / rw, (gy - cy0).abs() / rh)
    dist_ell = torch.sqrt(((gx - cx0) / rw) ** 2 + ((gy - cy0) / rh) ** 2)
    fg_base_mask = (torch.where(use_circle, dist_ell, dist_box) <= 1.0).float()

    # Optional thin static strokes (simulating subtitles/HUD 2-3 px thick)
    has_text = torch.rand(B, 1, 1, 1, device=device) < 0.35
    tx0 = torch.empty(B, 1, 1, 1, device=device).uniform_(0.15 * W, 0.55 * W)
    ty0 = torch.empty(B, 1, 1, 1, device=device).uniform_(0.70 * H, 0.88 * H)
    bar1 = ((gx >= tx0) & (gx <= tx0 + 70.0) & (gy >= ty0) & (gy <= ty0 + 3.0)).float()
    bar2 = ((gx >= tx0 + 10.0) & (gx <= tx0 + 13.0) & (gy >= ty0 - 12.0) & (gy <= ty0 + 14.0)).float()
    text_mask = torch.maximum(bar1, bar2) * has_text.float()
    text_color = torch.empty(B, 3, 1, 1, device=device).uniform_(0.85, 1.0)

    def render_at(tau: float) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
        # Position relative to t=0.5 (tau in {-1.0, 0.0, 0.5, t_eval, 1.0})
        u = tau - 0.5
        bg_dx = bg_vx * u + 0.5 * bg_ax * (tau * (tau - 1.0) + 0.25)
        bg_dy = bg_vy * u + 0.5 * bg_ay * (tau * (tau - 1.0) + 0.25)
        bg_s = 1.0 + (bg_zoom - 1.0) * u
        bg_img = _sample_layer_at(bg_src, bg_dx, bg_dy, bg_s)

        fg_dx = fg_vx * u
        fg_dy = fg_vy * u
        fg_s = torch.ones_like(bg_s)
        fg_img = _sample_layer_at(fg_pool, fg_dx, fg_dy, fg_s)
        # Non-rigid boil: frame >= 0.5 shifts internal texture slightly to simulate 2s cel redraw
        if tau >= 0.5:
            fg_img_nr = _sample_layer_at(fg_pool, fg_dx + 3.0, fg_dy - 2.0, fg_s)
            fg_img = torch.where(is_nonrigid.expand_as(fg_img), fg_img_nr, fg_img)

        # Sample canonical fg_base_mask at tau
        fg_m = _sample_layer_at(fg_base_mask, fg_dx, fg_dy, fg_s)
        fg_m = (fg_m > 0.5).float() * has_fg.float()
        comp = bg_img * (1.0 - fg_m) + fg_img * fg_m
        comp = comp * (1.0 - text_mask) + text_color * text_mask
        return comp.clamp(0.0, 1.0), fg_m, bg_img

    img_prev, _, _ = render_at(-1.0)
    img0, fg_m0, _ = render_at(0.0)
    img_mid, fg_mid, _ = render_at(0.5)
    img_t, _, _ = render_at(t_eval)
    img1, fg_m1, _ = render_at(1.0)

    # Exact midpoint displacement from t=0.5 to t=0.0 (v0*) and t=1.0 (v1*)
    def layer_vecs(tau_target: float) -> tuple[torch.Tensor, torch.Tensor]:
        u_t = tau_target - 0.5
        bg_dx_t = bg_vx * u_t + 0.5 * bg_ax * (tau_target * (tau_target - 1.0) + 0.25)
        bg_dy_t = bg_vy * u_t + 0.5 * bg_ay * (tau_target * (tau_target - 1.0) + 0.25)
        bg_s_t = 1.0 + (bg_zoom - 1.0) * u_t
        bg_dx_m = torch.zeros_like(bg_vx)
        bg_dy_m = torch.zeros_like(bg_vy)
        bg_s_m = torch.ones_like(bg_s_t)

        bg_f = _layer_flow_to_source(B, H, W, device, bg_dx_m, bg_dy_m, bg_s_m, bg_dx_t, bg_dy_t, bg_s_t)
        fg_f = _layer_flow_to_source(B, H, W, device, torch.zeros_like(bg_vx), torch.zeros_like(bg_vy), bg_s_m,
                                     fg_vx * u_t, fg_vy * u_t, bg_s_m)
        return bg_f, fg_f

    bg_v0, fg_v0 = layer_vecs(0.0)
    bg_v1, fg_v1 = layer_vecs(1.0)

    v0_gt = bg_v0 * (1.0 - fg_mid) + fg_v0 * fg_mid
    v1_gt = bg_v1 * (1.0 - fg_mid) + fg_v1 * fg_mid
    v0_gt = v0_gt * (1.0 - text_mask)
    v1_gt = v1_gt * (1.0 - text_mask)

    # Exact visibility/occlusion at midpoint (disoccluded bg pixels are visible in only 0 or 1)
    # Check whether bg point at midpoint is covered by fg in frame 0 or frame 1
    def sample_mask(m: torch.Tensor, f: torch.Tensor) -> torch.Tensor:
        nx = (gx + f[:, 0:1]) * (2.0 / max(W - 1, 1)) - 1.0
        ny = (gy + f[:, 1:2]) * (2.0 / max(H - 1, 1)) - 1.0
        grid = torch.cat([nx, ny], dim=1).permute(0, 2, 3, 1)
        return F.grid_sample(m, grid, mode="nearest", padding_mode="border", align_corners=True)

    bg_occ_in_0 = sample_mask(fg_m0, bg_v0) > 0.5
    bg_occ_in_1 = sample_mask(fg_m1, bg_v1) > 0.5
    is_bg = (fg_mid < 0.5) & (text_mask < 0.5)
    # m_gt = 1 -> use img0; m_gt = 0 -> use img1; 0.5 when both visible
    m_gt = torch.full((B, 1, H, W), 0.5, device=device)
    m_gt = torch.where(is_bg & bg_occ_in_0 & (~bg_occ_in_1), torch.zeros_like(m_gt), m_gt)
    m_gt = torch.where(is_bg & (~bg_occ_in_0) & bg_occ_in_1, torch.ones_like(m_gt), m_gt)
    m_valid = (is_bg & (bg_occ_in_0 ^ bg_occ_in_1)).float()

    # Rigidity ground truth: 1 everywhere except non-rigid foreground cel redraw
    r_gt = 1.0 - fg_mid * is_nonrigid.float()
    r_gt = torch.where(text_mask > 0.5, torch.ones_like(r_gt), r_gt)

    # Previous pair (-1 -> 0, midpoint tau=-0.5) exact midpoint flow for warm-start
    def prev_pair_vecs(tau_target: float) -> tuple[torch.Tensor, torch.Tensor]:
        u_m = -1.0
        bg_dx_m = bg_vx * u_m + 0.5 * bg_ax * (-0.5 * (-1.5) + 0.25)
        bg_dy_m = bg_vy * u_m + 0.5 * bg_ay * (-0.5 * (-1.5) + 0.25)
        bg_s_m = 1.0 + (bg_zoom - 1.0) * u_m
        u_t = tau_target - 0.5
        bg_dx_t = bg_vx * u_t + 0.5 * bg_ax * (tau_target * (tau_target - 1.0) + 0.25)
        bg_dy_t = bg_vy * u_t + 0.5 * bg_ay * (tau_target * (tau_target - 1.0) + 0.25)
        bg_s_t = 1.0 + (bg_zoom - 1.0) * u_t
        bg_f = _layer_flow_to_source(B, H, W, device, bg_dx_m, bg_dy_m, bg_s_m, bg_dx_t, bg_dy_t, bg_s_t)
        fg_f = _layer_flow_to_source(B, H, W, device, fg_vx * u_m, fg_vy * u_m, torch.ones_like(bg_s_m),
                                     fg_vx * u_t, fg_vy * u_t, torch.ones_like(bg_s_m))
        return bg_f, fg_f

    bg_p0, fg_p0 = prev_pair_vecs(-1.0)
    bg_p1, fg_p1 = prev_pair_vecs(0.0)
    fg_prev_mid = (_sample_layer_at(fg_base_mask, fg_vx * -1.0, fg_vy * -1.0, torch.ones_like(bg_zoom)) > 0.5).float() * has_fg.float()
    p0_gt = (bg_p0 * (1.0 - fg_prev_mid) + fg_p0 * fg_prev_mid) * (1.0 - text_mask)
    p1_gt = (bg_p1 * (1.0 - fg_prev_mid) + fg_p1 * fg_prev_mid) * (1.0 - text_mask)
    prev_mid_flow = torch.cat([p0_gt, p1_gt], dim=1)

    return {
        "img_prev": img_prev,
        "img0": img0,
        "img_mid": img_mid,
        "img_t": img_t,
        "img1": img1,
        "v0_gt": v0_gt,
        "v1_gt": v1_gt,
        "m_gt": m_gt,
        "m_valid": m_valid,
        "r_gt": r_gt,
        "prev_flow_gt": prev_mid_flow,
        "text_mask": text_mask,
    }
