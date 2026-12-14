"""CamFlow v1 architecture (100% in-house, INT8 cooperative-matrix friendly).

Design summary:
- Scales: [16, 8, 4, 2], widths: [96, 64, 32, 32], 4 ResConv per block.
- Every block convolution has cin >= 20 and cout >= 32 (100% eligible for Vulkan coop_spv INT8).
- Block 0 (s=16) takes 20 channels (5 quads): img0+has_prev, img1+half, f0, f1, prev_flow/16.
- Blocks 1..3 (s=8,4,2) take 28 channels (7 quads): w_img0+r_up, w_img1+m_up, wf0, wf1, feat_up(7)+r_up, flow_up(4)/s.
- Block 3 (s=2) outputs 6 channels per sub-pixel (4 flow + 1 occ m_logit + 1 rigidity r_logit) -> 96 k2 channels.
- Midpoint domain p_{0.5} with quadratic Lagrange trajectory projection for arbitrary 165 Hz phase t in [0, 1].
"""
from __future__ import annotations

import math
import torch
import torch.nn as nn
import torch.nn.functional as F

SCALES = [16, 8, 4, 2]
WIDTHS = [96, 64, 32, 32]
SLOPE = 0.2
RES_BLOCKS = 4


def _ste_round(x: torch.Tensor) -> torch.Tensor:
    return x + (torch.round(x) - x).detach()


def fake_quant_sym(x: torch.Tensor, scale: torch.Tensor | float, bits_max: float = 127.0) -> torch.Tensor:
    q = torch.clamp(_ste_round(x / scale), -bits_max, bits_max)
    return q * scale


def warp_pixel(img: torch.Tensor, flow_xy: torch.Tensor) -> torch.Tensor:
    """Bilinear warp in pixel coordinates matching FORMAT.md / warplayer.py (align_corners=True, border)."""
    B, C, H, W = img.shape
    dtype = img.dtype
    img_f = img.float()
    flow_f = flow_xy.float()
    gx = torch.linspace(-1.0, 1.0, W, device=img.device, dtype=torch.float32).view(1, 1, 1, W)
    gy = torch.linspace(-1.0, 1.0, H, device=img.device, dtype=torch.float32).view(1, 1, H, 1)
    grid_x = gx.expand(B, 1, H, W) + flow_f[:, 0:1] * (2.0 / max(W - 1, 1))
    grid_y = gy.expand(B, 1, H, W) + flow_f[:, 1:2] * (2.0 / max(H - 1, 1))
    grid = torch.cat([grid_x, grid_y], dim=1).permute(0, 2, 3, 1)
    return F.grid_sample(img_f, grid, mode="bilinear", padding_mode="border", align_corners=True).to(dtype)


def block_sample_points(ph: int, pw: int, s: int, device: torch.device) -> list[tuple[torch.Tensor, torch.Tensor, float]]:
    """Matches FORMAT.md block input pass: s=1 uses pixel centers, s>=2 averages 4 full-size points."""
    h, w = ph // s, pw // s
    gx = torch.arange(w, device=device, dtype=torch.float32).view(1, -1).expand(h, w)
    gy = torch.arange(h, device=device, dtype=torch.float32).view(-1, 1).expand(h, w)
    if s == 1:
        return [(gx, gy, 1.0)]
    return [
        (gx * s + (s // 2 - 1) + ox, gy * s + (s // 2 - 1) + oy, 0.25)
        for oy in range(2)
        for ox in range(2)
    ]


def lagrange_delta(t: torch.Tensor | float, v0: torch.Tensor, v1: torch.Tensor) -> torch.Tensor:
    """Quadratic Lagrange trajectory offset Delta(t) relative to midpoint t=0.5:
    t=0 -> v0, t=0.5 -> 0, t=1 -> v1.
    """
    a = (2.0 * t - 1.0) * (t - 1.0)
    b = t * (2.0 * t - 1.0)
    return a * v0 + b * v1


def invert_midpoint_flow(flow_half: torch.Tensor, t: torch.Tensor | float, iters: int = 2) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    """Fixed-point inversion from output pixel p at phase t back to midpoint p_m (2 steps on half-res flow).
    flow_half: (B, 4, H/2, W/2) = (v0.x, v0.y, v1.x, v1.y).
    Returns: (v0_at_pm, v1_at_pm, p_m_offset_ignored) or (q0_delta, q1_delta, flow_pm).
    """
    B, _, Hh, Wh = flow_half.shape
    H, W = Hh * 2, Wh * 2
    # Full-res pixel grid
    gx = torch.arange(W, device=flow_half.device, dtype=torch.float32).view(1, 1, 1, W).expand(B, 1, H, W)
    gy = torch.arange(H, device=flow_half.device, dtype=torch.float32).view(1, 1, H, 1).expand(B, 1, H, W)
    px, py = gx, gy

    def sample_half(field: torch.Tensor, fx: torch.Tensor, fy: torch.Tensor) -> torch.Tensor:
        # align_corners=False relation: (p + 0.5) / 2 - 0.5
        ux = (fx + 0.5) * 0.5 - 0.5
        uy = (fy + 0.5) * 0.5 - 0.5
        nx = ux * (2.0 / max(Wh - 1, 1)) - 1.0
        ny = uy * (2.0 / max(Hh - 1, 1)) - 1.0
        grid = torch.cat([nx, ny], dim=1).permute(0, 2, 3, 1)
        return F.grid_sample(field.float(), grid, mode="bilinear", padding_mode="border", align_corners=True)

    cur_x, cur_y = px, py
    flow_pm = sample_half(flow_half, cur_x, cur_y)
    for _ in range(iters):
        delta = lagrange_delta(t, flow_pm[:, 0:2], flow_pm[:, 2:4])
        cur_x = px - delta[:, 0:1]
        cur_y = py - delta[:, 1:2]
        flow_pm = sample_half(flow_half, cur_x, cur_y)
    delta = lagrange_delta(t, flow_pm[:, 0:2], flow_pm[:, 2:4])
    d0 = flow_pm[:, 0:2] - delta
    d1 = flow_pm[:, 2:4] - delta
    return d0, d1, (cur_x, cur_y)


class QConv2d(nn.Conv2d):
    """Conv2d with optional exact rpvnn symmetric INT8 QAT (input + per-channel weight)."""

    def __init__(self, in_c: int, out_c: int, k: int, stride: int = 1, pad: int = 0, first_float: bool = False):
        super().__init__(in_c, out_c, k, stride=stride, padding=pad, bias=True)
        self.first_float = first_float
        self.qat_active = False
        self.qat_frozen = False
        self.register_buffer("act_max", torch.zeros(()), persistent=False)

    def quant_input_scale(self, x: torch.Tensor) -> tuple[torch.Tensor, torch.Tensor | None]:
        if not self.qat_active or self.first_float:
            return x, None
        xf = x.float()
        if not self.qat_frozen:
            peak = xf.detach().abs().max()
            self.act_max.copy_(torch.where(self.act_max > 0, 0.99 * self.act_max + 0.01 * peak, peak))
        scale = torch.where(self.act_max > 0, self.act_max / 127.0, torch.ones_like(self.act_max))
        return fake_quant_sym(xf, scale), scale

    def quant_weight(self) -> torch.Tensor:
        w = self.weight.float()
        s_c = w.detach().abs().amax(dim=(1, 2, 3)) / 127.0
        s_c = torch.where(s_c == 0, torch.ones_like(s_c), s_c)[:, None, None, None]
        return fake_quant_sym(w, s_c)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if not self.qat_active:
            return super().forward(x)
        with torch.autocast(x.device.type, enabled=False):
            xq, _ = self.quant_input_scale(x)
            wq = self.quant_weight()
            b = self.bias.float() if self.bias is not None else None
            return F.conv2d(xq, wq, b, self.stride, self.padding, self.dilation, self.groups)


class QConvTranspose2d(nn.ConvTranspose2d):
    """ConvTranspose2d(k=4, s=2, p=1) with QAT matched to k2 Conv2d(k=2, p=1) export."""

    def __init__(self, in_c: int, out_c: int, k: int = 4, stride: int = 2, pad: int = 1):
        super().__init__(in_c, out_c, k, stride=stride, padding=pad, bias=True)
        self.qat_active = False
        self.qat_frozen = False
        self.register_buffer("act_max", torch.zeros(()), persistent=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if not self.qat_active:
            return super().forward(x)
        with torch.autocast(x.device.type, enabled=False):
            xf = x.float()
            if not self.qat_frozen:
                peak = xf.detach().abs().max()
                self.act_max.copy_(torch.where(self.act_max > 0, 0.99 * self.act_max + 0.01 * peak, peak))
            s_a = torch.where(self.act_max > 0, self.act_max / 127.0, torch.ones_like(self.act_max))
            xq = fake_quant_sym(xf, s_a)
            # Rewritten k2 weight has cout_k2 = 4 * out_channels, each output phase c uses transposed slice
            # (P*n + c) where P = 2a + b reads tap (3-a-2ty, 3-b-2tx) -> exact per-(out_c, phase) scale!
            wt = self.weight.float()  # [in_c, out_c, 4, 4]
            # Compute exact per-(phase, out_c) scale matching k2_from_transposed
            w_phases = []
            for a in range(2):
                for b in range(2):
                    sub = wt[:, :, 1 - a :: 2, 1 - b :: 2]  # [in_c, out_c, 2, 2]
                    s_c = sub.detach().abs().amax(dim=(0, 2, 3)) / 127.0
                    s_c = torch.where(s_c == 0, torch.ones_like(s_c), s_c)[None, :, None, None]
                    w_phases.append((a, b, fake_quant_sym(sub, s_c)))
            wq = torch.empty_like(wt)
            for a, b, qsub in w_phases:
                wq[:, :, 1 - a :: 2, 1 - b :: 2] = qsub
            bias = self.bias.float() if self.bias is not None else None
            return F.conv_transpose2d(xq, wq, bias, self.stride, self.padding)


class CamHead(nn.Module):
    def __init__(self):
        super().__init__()
        self.cnn0 = QConv2d(3, 16, 3, stride=2, pad=1, first_float=True)
        self.cnn1 = QConv2d(16, 16, 3, stride=1, pad=1)
        self.cnn2 = QConv2d(16, 16, 3, stride=1, pad=1)
        self.cnn3 = QConvTranspose2d(16, 4, 4, stride=2, pad=1)
        self.relu = nn.LeakyReLU(SLOPE, inplace=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = x.clamp(0.0, 1.0)
        x = self.relu(self.cnn0(x))
        x = self.relu(self.cnn1(x))
        x = self.relu(self.cnn2(x))
        return self.cnn3(x)


class ResConv(nn.Module):
    def __init__(self, c: int):
        super().__init__()
        self.conv = QConv2d(c, c, 3, stride=1, pad=1)
        self.beta = nn.Parameter(torch.ones(1, c, 1, 1))
        self.relu = nn.LeakyReLU(SLOPE, inplace=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if not self.conv.qat_active:
            return self.relu(self.conv(x) * self.beta + x)
        # residual_skip = "int8": exported conv absorbs beta; Add adds quantized skip q_x * s_a!
        with torch.autocast(x.device.type, enabled=False):
            xq, s_a = self.conv.quant_input_scale(x)
            w = (self.conv.weight.float() * self.beta.float().reshape(-1, 1, 1, 1))
            s_c = w.detach().abs().amax(dim=(1, 2, 3)) / 127.0
            s_c = torch.where(s_c == 0, torch.ones_like(s_c), s_c)[:, None, None, None]
            wq = fake_quant_sym(w, s_c)
            b = self.conv.bias.float() * self.beta.float().reshape(-1)
            y = F.conv2d(xq, wq, b, 1, 1)
            return self.relu(y + xq)


class CamBlock(nn.Module):
    def __init__(self, in_planes: int, mid_c: int, c: int, out_ch: int = 13):
        super().__init__()
        self.conv0_0 = QConv2d(in_planes, mid_c, 3, stride=2, pad=1, first_float=True)
        self.conv0_1 = QConv2d(mid_c, c, 3, stride=2, pad=1)
        self.relu = nn.LeakyReLU(SLOPE, inplace=False)
        self.convblock = nn.ModuleList([ResConv(c) for _ in range(RES_BLOCKS)])
        self.lastconv = QConvTranspose2d(c, 4 * out_ch, 4, stride=2, pad=1)
        self.out_ch = out_ch

    def forward_raw(self, x: torch.Tensor) -> torch.Tensor:
        feat = self.relu(self.conv0_0(x))
        feat = self.relu(self.conv0_1(feat))
        for res in self.convblock:
            feat = res(feat)
        tmp = self.lastconv(feat)
        return F.pixel_shuffle(tmp, 2)


class CamFlowNet(nn.Module):
    def __init__(self):
        super().__init__()
        self.encode = CamHead()
        # Block 0: 20 ch -> mid 48 -> 96, out 13 (4 flow + 1 occ m + 1 rig r + 7 feat)
        # Block 1: 28 ch -> mid 32 -> 64, out 13
        # Block 2: 28 ch -> mid 32 -> 32, out 13
        # Block 3: 28 ch -> mid 32 -> 32, out 6 (4 flow + 1 occ m + 1 rig r)
        self.blocks = nn.ModuleList([
            CamBlock(20, 48, 96, out_ch=13),
            CamBlock(28, 32, 64, out_ch=13),
            CamBlock(28, 32, 32, out_ch=13),
            CamBlock(28, 32, 32, out_ch=6),
        ])
        self.qat_input_quad_max: list[list[float]] | None = None

    def set_qat(self, active: bool = True, frozen: bool = False) -> None:
        for m in self.modules():
            if isinstance(m, (QConv2d, QConvTranspose2d)):
                m.qat_active = active
                m.qat_frozen = frozen

    def _quant_block_input(self, idx: int, quads: list[torch.Tensor]) -> torch.Tensor:
        if self.qat_input_quad_max is None:
            return torch.cat(quads, dim=1)
        out = []
        scales = self.qat_input_quad_max[idx]
        for q_idx, q_tensor in enumerate(quads):
            s = max(scales[q_idx] / 127.0, 1e-6)
            out.append(fake_quant_sym(q_tensor.float(), s))
        return torch.cat(out, dim=1)

    def forward_pair(
        self,
        img0: torch.Tensor,
        img1: torch.Tensor,
        prev_flow: torch.Tensor | None = None,
        has_prev: torch.Tensor | None = None,
        feats: tuple[torch.Tensor, torch.Tensor] | None = None,
    ) -> dict[str, torch.Tensor]:
        """Runs one midpoint inference on padded (B, 3, ph, pw) tensors (ph, pw multiples of 64).
        Returns half-res flow_ab (B, 4, ph/2, pw/2) in full-res pixels, m_logit (B, 1, ph/2, pw/2),
        r_logit (B, 1, ph/2, pw/2), and f0, f1 head features.
        """
        img0 = img0.clamp(0.0, 1.0)
        img1 = img1.clamp(0.0, 1.0)
        B, _, ph, pw = img0.shape
        if feats is None:
            f0 = self.encode(img0)
            f1 = self.encode(img1)
        else:
            f0, f1 = feats

        if prev_flow is None:
            prev_flow_s16 = torch.zeros(B, 4, ph // 16, pw // 16, device=img0.device, dtype=img0.dtype)
            has_prev_s16 = torch.zeros(B, 1, ph // 16, pw // 16, device=img0.device, dtype=img0.dtype)
        else:
            # Advect prev_flow one frame forward at s=16 resolution
            pf = F.interpolate(prev_flow.float(), size=(ph // 16, pw // 16), mode="bilinear", align_corners=False) / 16.0
            step = pf[:, 2:4] - pf[:, 0:2]
            pf_adv = warp_pixel(pf, -step)
            if has_prev is not None:
                hp = has_prev.view(B, 1, 1, 1).to(img0.dtype)
                prev_flow_s16 = pf_adv.to(img0.dtype) * hp
                has_prev_s16 = hp.expand(B, 1, ph // 16, pw // 16)
            else:
                prev_flow_s16 = pf_adv.to(img0.dtype)
                has_prev_s16 = torch.ones(B, 1, ph // 16, pw // 16, device=img0.device, dtype=img0.dtype)

        # Block 0 at scale 16 (downsample x0 -> ph/16, pw/16)
        i0_16 = F.interpolate(img0, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        i1_16 = F.interpolate(img1, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        f0_16 = F.interpolate(f0, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        f1_16 = F.interpolate(f1, scale_factor=1.0 / 16.0, mode="bilinear", align_corners=False)
        half_16 = torch.full((B, 1, ph // 16, pw // 16), 0.5, device=img0.device, dtype=img0.dtype)

        x0 = self._quant_block_input(0, [
            torch.cat([i0_16, has_prev_s16], dim=1),
            torch.cat([i1_16, half_16], dim=1),
            f0_16,
            f1_16,
            prev_flow_s16,
        ])
        tmp = self.blocks[0].forward_raw(x0)  # (B, 13, ph/16, pw/16)
        flow_full = F.interpolate(tmp[:, 0:4], scale_factor=16.0, mode="bilinear", align_corners=False) * 16.0
        m_full = F.interpolate(tmp[:, 4:5], scale_factor=16.0, mode="bilinear", align_corners=False)
        r_full = F.interpolate(tmp[:, 5:6], scale_factor=16.0, mode="bilinear", align_corners=False)
        feat_full = F.interpolate(tmp[:, 6:13], scale_factor=16.0, mode="bilinear", align_corners=False)

        for bi in range(1, 4):
            s = SCALES[bi]
            w0 = warp_pixel(img0, flow_full[:, 0:2])
            w1 = warp_pixel(img1, flow_full[:, 2:4])
            wf0 = warp_pixel(f0, flow_full[:, 0:2])
            wf1 = warp_pixel(f1, flow_full[:, 2:4])
            if s > 1:
                inv_s = 1.0 / s
                w0_s = F.interpolate(w0, scale_factor=inv_s, mode="bilinear", align_corners=False)
                w1_s = F.interpolate(w1, scale_factor=inv_s, mode="bilinear", align_corners=False)
                wf0_s = F.interpolate(wf0, scale_factor=inv_s, mode="bilinear", align_corners=False)
                wf1_s = F.interpolate(wf1, scale_factor=inv_s, mode="bilinear", align_corners=False)
                m_s = F.interpolate(m_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
                r_s = F.interpolate(r_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
                feat_s = F.interpolate(feat_full, scale_factor=inv_s, mode="bilinear", align_corners=False)
                fl_s = F.interpolate(flow_full, scale_factor=inv_s, mode="bilinear", align_corners=False) * inv_s
            else:
                w0_s, w1_s, wf0_s, wf1_s = w0, w1, wf0, wf1
                m_s, r_s, feat_s, fl_s = m_full, r_full, feat_full, flow_full

            # Gain-scale m_s and r_s by 1/16 to match [0, 1] image range in quads 0 and 1
            m_q = m_s * 0.0625
            r_q = r_s * 0.0625
            xi = self._quant_block_input(bi, [
                torch.cat([w0_s, r_q], dim=1),
                torch.cat([w1_s, m_q], dim=1),
                wf0_s,
                wf1_s,
                feat_s[:, 0:4],
                torch.cat([feat_s[:, 4:7], r_q], dim=1),
                fl_s,
            ])
            dtmp = self.blocks[bi].forward_raw(xi)
            if bi < 3:
                flow_full = flow_full + F.interpolate(dtmp[:, 0:4], scale_factor=float(s), mode="bilinear", align_corners=False) * float(s)
                m_full = F.interpolate(dtmp[:, 4:5], scale_factor=float(s), mode="bilinear", align_corners=False)
                r_full = F.interpolate(dtmp[:, 5:6], scale_factor=float(s), mode="bilinear", align_corners=False)
                feat_full = F.interpolate(dtmp[:, 6:13], scale_factor=float(s), mode="bilinear", align_corners=False)
            else:
                # Block 3 is on grid s=2 (ph/2, pw/2): its output IS the native half-resolution grid!
                fl_half = F.interpolate(flow_full, size=(ph // 2, pw // 2), mode="bilinear", align_corners=False)
                flow_half = fl_half + dtmp[:, 0:4] * 2.0
                m_half = dtmp[:, 4:5]
                r_half = dtmp[:, 5:6]

        return {
            "flow_half": flow_half,
            "m_logit": m_half,
            "r_logit": r_half,
            "f0": f0,
            "f1": f1,
        }


def lanczos4_weights(frac: torch.Tensor) -> torch.Tensor:
    """Chebyshev-normalized Lanczos-4 weights (matches motion.wgsl). frac: (...) -> (..., 8)."""
    taps = torch.arange(-3, 5, device=frac.device, dtype=torch.float32).view(*([1] * frac.ndim), 8)
    x = taps - frac.unsqueeze(-1)
    # sinc(x) * sinc(x/4), clamp |x| < 4
    pix = math.pi * x
    qpix = pix * 0.25
    near0 = x.abs() < 1e-5
    w = torch.where(
        near0,
        torch.ones_like(x),
        (torch.sin(pix) / torch.where(near0, torch.ones_like(x), pix))
        * (torch.sin(qpix) / torch.where(near0, torch.ones_like(x), qpix)),
    )
    w = torch.where(x.abs() < 4.0, w, torch.zeros_like(w))
    return w / w.sum(dim=-1, keepdim=True).clamp(min=1e-6)


def sample_lanczos4_ar(img: torch.Tensor, qx: torch.Tensor, qy: torch.Tensor) -> torch.Tensor:
    """Anti-ringing Lanczos-4 sampling on (B, C, H, W) at pixel center coords (qx, qy) (B, 1, H, W)."""
    B, C, H, W = img.shape
    fx = torch.floor(qx)
    fy = torch.floor(qy)
    frac_x = qx - fx
    frac_y = qy - fy
    ix0 = fx.long()
    iy0 = fy.long()
    wx = lanczos4_weights(frac_x.squeeze(1))  # (B, H, W, 8)
    wy = lanczos4_weights(frac_y.squeeze(1))  # (B, H, W, 8)

    img_f = img.float()
    acc = torch.zeros(B, C, H, W, device=img.device, dtype=torch.float32)
    b_idx = torch.arange(B, device=img.device).view(B, 1, 1)
    lo = None
    hi = None
    for dy in range(-3, 5):
        sy = (iy0.squeeze(1) + dy).clamp(0, H - 1)
        row = torch.zeros(B, C, H, W, device=img.device, dtype=torch.float32)
        for dx in range(-3, 5):
            sx = (ix0.squeeze(1) + dx).clamp(0, W - 1)
            px = img_f[b_idx, :, sy, sx].permute(0, 3, 1, 2)  # (B, C, H, W)
            if 0 <= dy <= 1 and 0 <= dx <= 1:
                lo = px if lo is None else torch.minimum(lo, px)
                hi = px if hi is None else torch.maximum(hi, px)
            row = row + px * wx[..., dx + 3].unsqueeze(1)
        acc = acc + row * wy[..., dy + 3].unsqueeze(1)
    # Contrast-adaptive anti-ringing: allow +/-0.03 grain headroom on low-contrast regions, full [lo, hi] clamp on crisp ink edges
    span = (hi - lo).amax(dim=1, keepdim=True)
    pad = 0.03 * (1.0 - ((span - 0.08) / 0.12).clamp(0.0, 1.0))
    return torch.clamp(acc, (lo - pad).clamp(0.0, 1.0), (hi + pad).clamp(0.0, 1.0))


def synthesize_at_t(
    img0: torch.Tensor,
    img1: torch.Tensor,
    out_dict: dict[str, torch.Tensor],
    t: float,
    asymmetric_lanczos: bool = True,
) -> torch.Tensor:
    """Synthesize frame at phase t in [0, 1] from midpoint network outputs."""
    B, _, H, W = img0.shape
    flow_half = out_dict["flow_half"]
    m_logit = out_dict["m_logit"]
    r_logit = out_dict["r_logit"]

    d0, d1, (pm_x, pm_y) = invert_midpoint_flow(flow_half, t, iters=2)

    Hh, Wh = m_logit.shape[-2:]
    nx = ((pm_x + 0.5) * 0.5 - 0.5) * (2.0 / max(Wh - 1, 1)) - 1.0
    ny = ((pm_y + 0.5) * 0.5 - 0.5) * (2.0 / max(Hh - 1, 1)) - 1.0
    grid = torch.cat([nx, ny], dim=1).permute(0, 2, 3, 1)
    m_pm = torch.sigmoid(F.grid_sample(m_logit.float(), grid, mode="bilinear", padding_mode="border", align_corners=True))
    r_pm = torch.sigmoid(F.grid_sample(r_logit.float(), grid, mode="bilinear", padding_mode="border", align_corners=True))

    if not asymmetric_lanczos:
        # Differentiable bilinear synthesis for training
        w0 = warp_pixel(img0, d0)
        w1 = warp_pixel(img1, d1)
        # Rigidity gates continuous interpolation vs crisp source frame at t < 0.5 / t >= 0.5
        interp_rigid = w0 * m_pm + w1 * (1.0 - m_pm)
        src_near = img0 if t < 0.5 else img1
        return interp_rigid * r_pm + src_near * (1.0 - r_pm)

    # Inference: asymmetric winner-take-all + Chebyshev Lanczos-4 (zero blur, preserves 100% grain)
    gx = torch.arange(W, device=img0.device, dtype=torch.float32).view(1, 1, 1, W).expand(B, 1, H, W)
    gy = torch.arange(H, device=img0.device, dtype=torch.float32).view(1, 1, H, 1).expand(B, 1, H, W)
    w0 = sample_lanczos4_ar(img0, gx + d0[:, 0:1], gy + d0[:, 1:2])
    w1 = sample_lanczos4_ar(img1, gx + d1[:, 0:1], gy + d1[:, 1:2])
    # Asymmetric preference: prefer nearer frame unless disocclusion clearly favors the other
    if isinstance(t, (int, float)):
        u = ((m_pm - 0.12) / 0.20).clamp(0.0, 1.0) if t < 0.5 else ((m_pm - 0.68) / 0.20).clamp(0.0, 1.0)
    else:
        lo_t = torch.where(t < 0.5, torch.full_like(m_pm, 0.12), torch.full_like(m_pm, 0.68))
        u = ((m_pm - lo_t) / 0.20).clamp(0.0, 1.0)
    w_sharp = u * u * (3.0 - 2.0 * u)
    rigid_out = w0 * w_sharp + w1 * (1.0 - w_sharp)
    src_near = img0 if (t < 0.5 if isinstance(t, (int, float)) else True) else img1
    return rigid_out * r_pm + src_near * (1.0 - r_pm)
