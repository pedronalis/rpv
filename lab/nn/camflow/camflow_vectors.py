"""Generate and verify deterministic reference vectors for CamFlow v1 (used by rpv-nn-check camflow-equal)."""
from __future__ import annotations

import json
import sys
from pathlib import Path

import numpy as np
import torch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from camflow.camflow_ref import Bundle, run  # noqa: E402


def _make_cases(h: int = 64, w: int = 128) -> dict[str, tuple[torch.Tensor, torch.Tensor, torch.Tensor | None, bool]]:
    torch.manual_seed(42)
    yy, xx = torch.meshgrid(torch.linspace(0, 1, h), torch.linspace(0, 1, w), indexing="ij")
    # Case 1: horizontal pan with static border box (cold start, has_prev=False)
    y0 = 0.35 + 0.30 * torch.sin(6.0 * xx + 2.0 * yy)
    cb0 = 0.5 + 0.10 * torch.cos(4.0 * xx)
    cr0 = 0.5 - 0.10 * torch.sin(4.0 * yy)
    a = torch.stack([y0, cb0, cr0])

    shift_x = 4.0 / w
    xx_s = (xx - shift_x).clamp(0, 1)
    y1 = 0.35 + 0.30 * torch.sin(6.0 * xx_s + 2.0 * yy)
    cb1 = 0.5 + 0.10 * torch.cos(4.0 * xx_s)
    cr1 = 0.5 - 0.10 * torch.sin(4.0 * yy)
    b = torch.stack([y1, cb1, cr1])
    # Static box in top-left
    a[:, 12:28, 16:40] = torch.tensor([0.85, 0.5, 0.5]).view(3, 1, 1)
    b[:, 12:28, 16:40] = torch.tensor([0.85, 0.5, 0.5]).view(3, 1, 1)

    # Case 2: same pan with temporal warm-start prev_flow
    prev_flow = torch.zeros(4, h // 16, w // 16, dtype=torch.float32)
    prev_flow[0] = -2.0
    prev_flow[2] = 2.0

    # Case 3: non-64-multiple size (136 x 76) to exercise edge replicate padding
    h2, w2 = 76, 136
    yy2, xx2 = torch.meshgrid(torch.linspace(0, 1, h2), torch.linspace(0, 1, w2), indexing="ij")
    a2 = torch.stack([0.25 + 0.5 * xx2, 0.5 + 0.12 * yy2, 0.5 - 0.12 * xx2])
    b2 = torch.stack([0.25 + 0.5 * (xx2 - 0.03).clamp(0, 1), 0.5 + 0.12 * yy2, 0.5 - 0.12 * (xx2 - 0.03).clamp(0, 1)])

    return {
        "pan_cold": (a, b, None, False),
        "pan_warm": (a, b, prev_flow, True),
        "odd_pad": (a2, b2, None, False),
    }


def write_vectors(bundle_dir: Path, out_dir: Path) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    bun = Bundle(bundle_dir)
    cases = _make_cases()
    manifest = {}
    for name, (ycc0, ycc1, pf, has_prev) in cases.items():
        with torch.no_grad():
            res = run(bun, ycc0, ycc1, prev_flow_s16=pf, has_prev=has_prev)
        cdir = out_dir / name
        cdir.mkdir(parents=True, exist_ok=True)
        np.asarray(ycc0.numpy(), dtype="<f4").tofile(cdir / "ycc0.f32")
        np.asarray(ycc1.numpy(), dtype="<f4").tofile(cdir / "ycc1.f32")
        if pf is not None:
            np.asarray(pf.numpy(), dtype="<f4").tofile(cdir / "prev_flow.f32")
        np.asarray(res["flow_half"].numpy(), dtype="<f4").tofile(cdir / "flow_half.f32")
        np.asarray(res["m_logit"].numpy(), dtype="<f4").tofile(cdir / "m_logit.f32")
        np.asarray(res["r_logit"].numpy(), dtype="<f4").tofile(cdir / "r_logit.f32")
        manifest[name] = {
            "h": int(ycc0.shape[1]),
            "w": int(ycc0.shape[2]),
            "has_prev": bool(has_prev),
            "flow_shape": list(res["flow_half"].shape),
        }
    (out_dir / "index.json").write_text(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    bun_dir = Path(sys.argv[1]) if len(sys.argv) > 1 else HERE / "bundle"
    vec_dir = Path(sys.argv[2]) if len(sys.argv) > 2 else HERE / "vectors"
    write_vectors(bun_dir, vec_dir)
    print(f"Wrote CamFlow vectors to {vec_dir}")
