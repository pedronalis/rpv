#!/usr/bin/env python3
"""Unbiased automated evaluator for the unified RIFE-Canvas camera flow engine.

Covers 6 unbiased metrics independent of CamFlow v1 pixel masks:
  1. skipped_frame_gt:   (f0, f2)->f1 and (f0, f3)->f1,f2 L1, edge-L1, SSIM, PSNR
  2. pan_confusion:      6-DOF pan detector confusion matrix split into calib vs blind tiers
  3. credit_mask_clean:  temporal-stability stroke/ring/background metrics (no CamFlow mask)
  4. char_coherence:     2s/3s foreground edge continuity and cadence checks
  5. grain_ratio:        high-pass std ratio on homogeneous regions (target [0.90, 1.08])
  6. pacing_165hz:       display refresh intervals > 9 ms, p99, late_pair after 0.5 s

Can be imported as a library or invoked from CLI on a run/report JSON.
"""
from __future__ import annotations

import argparse
import csv
import json
import math
from pathlib import Path
from typing import Iterable, Sequence

import numpy as np
from scipy.ndimage import gaussian_filter, maximum_filter


def to_luma_255(rgb: np.ndarray) -> np.ndarray:
    """Convert (H, W, 3) uint8 or float [0,1]/[0,255] RGB to float32 luma in [0, 255]."""
    arr = np.asarray(rgb, dtype=np.float32)
    if arr.ndim == 2:
        return arr * 255.0 if arr.max(initial=0.0) <= 1.0 else arr
    if arr.max(initial=0.0) <= 1.0 and rgb.dtype != np.uint8:
        arr = arr * 255.0
    return 0.299 * arr[..., 0] + 0.587 * arr[..., 1] + 0.114 * arr[..., 2]


def _ensure_255(rgb: np.ndarray) -> np.ndarray:
    arr = np.asarray(rgb, dtype=np.float32)
    if rgb.dtype != np.uint8 and arr.max(initial=0.0) <= 1.0:
        arr = arr * 255.0
    return arr


def ssim_luma(a: np.ndarray, b: np.ndarray) -> float:
    """Compute SSIM on luma in [0, 255]."""
    ga = to_luma_255(a)
    gb = to_luma_255(b)
    c1 = (0.01 * 255.0) ** 2
    c2 = (0.03 * 255.0) ** 2
    ma = gaussian_filter(ga, 1.5)
    mb = gaussian_filter(gb, 1.5)
    sa = np.maximum(gaussian_filter(ga * ga, 1.5) - ma * ma, 0.0)
    sb = np.maximum(gaussian_filter(gb * gb, 1.5) - mb * mb, 0.0)
    sab = gaussian_filter(ga * gb, 1.5) - ma * mb
    num = (2.0 * ma * mb + c1) * (2.0 * sab + c2)
    den = (ma * ma + mb * mb + c1) * (sa + sb + c2)
    return float(np.mean(num / np.maximum(den, 1e-9)))


def edge_l1(a: np.ndarray, b: np.ndarray) -> float:
    """Mean absolute central-difference gradient magnitude error on luma."""
    ga = to_luma_255(a)
    gb = to_luma_255(b)
    if ga.shape[0] < 3 or ga.shape[1] < 3:
        return 0.0
    ea = np.hypot(ga[1:-1, 2:] - ga[1:-1, :-2], ga[2:, 1:-1] - ga[:-2, 1:-1])
    eb = np.hypot(gb[1:-1, 2:] - gb[1:-1, :-2], gb[2:, 1:-1] - gb[:-2, 1:-1])
    return float(np.mean(np.abs(ea - eb)))


# ---------------------------------------------------------------------------
# Metric 1: Skipped-frame ground truth
# ---------------------------------------------------------------------------
def skipped_frame_gt(pred: np.ndarray, gt: np.ndarray) -> dict[str, float]:
    """Compare predicted intermediate frame against real ground-truth frame."""
    p = _ensure_255(pred)
    g = _ensure_255(gt)
    if p.shape != g.shape:
        raise ValueError(f"shape mismatch: {p.shape} vs {g.shape}")
    diff = np.abs(p - g)
    mse = float(np.mean(diff * diff))
    psnr = 99.0 if mse < 1e-8 else float(10.0 * math.log10((255.0 ** 2) / mse))
    return {
        "l1": round(float(diff.mean()), 4),
        "edge_l1": round(edge_l1(p, g), 4),
        "ssim": round(ssim_luma(p, g), 5),
        "psnr": round(psnr, 3),
    }


def skipped_frame_triplet_eval(
    pred_t13: np.ndarray,
    gt_f1: np.ndarray,
    pred_t23: np.ndarray | None = None,
    gt_f2: np.ndarray | None = None,
) -> dict[str, dict[str, float]]:
    """Evaluate (f0, f3)->f1 (t=1/3) and optionally f2 (t=2/3)."""
    out = {"t_1_3": skipped_frame_gt(pred_t13, gt_f1)}
    if pred_t23 is not None and gt_f2 is not None:
        out["t_2_3"] = skipped_frame_gt(pred_t23, gt_f2)
    return out


# ---------------------------------------------------------------------------
# Metric 2: Pan detector confusion matrix (strict calib vs blind split)
# ---------------------------------------------------------------------------
CALIB_TIERS = frozenset({"quick", "validation"})


def pan_confusion_matrix(
    records: Sequence[dict],
    *,
    calib_tiers: frozenset[str] = CALIB_TIERS,
) -> dict:
    """Compute TP/FP/TN/FN, recall, and FP rate separately for calib, blind, and all.

    Each record needs: {"tier": str, "expected_pan": bool, "pred_pan": bool}.
    """
    def _tally(items: Iterable[dict]) -> dict:
        tp = fp = tn = fn = 0
        for r in items:
            exp = bool(r["expected_pan"])
            prd = bool(r["pred_pan"])
            if exp and prd:
                tp += 1
            elif (not exp) and prd:
                fp += 1
            elif (not exp) and (not prd):
                tn += 1
            else:
                fn += 1
        pos = tp + fn
        neg = tn + fp
        recall = (tp / pos) if pos else 1.0
        fpr = (fp / neg) if neg else 0.0
        return {
            "n": tp + fp + tn + fn,
            "tp": tp,
            "fp": fp,
            "tn": tn,
            "fn": fn,
            "recall": round(recall, 4),
            "fp_rate": round(fpr, 4),
            "pass_gate": bool(recall >= 0.90 and fpr <= 0.01),
        }

    calib = [r for r in records if r.get("tier") in calib_tiers]
    blind = [r for r in records if r.get("tier") not in calib_tiers]
    return {
        "calib": _tally(calib),
        "blind": _tally(blind),
        "all": _tally(records),
    }


# ---------------------------------------------------------------------------
# Metric 3: Clean temporal credit masks (no CamFlow dependency)
# ---------------------------------------------------------------------------
def credit_mask_clean(
    f0: np.ndarray,
    f1: np.ndarray,
    mid: np.ndarray,
    roi: tuple[int, int, int, int] | None = None,
    *,
    bright_thr: float = 165.0,
    static_thr: float = 12.0,
    ring_px: int = 3,
    bg_change_thr: float = 10.0,
) -> dict[str, float | int]:
    """Measure credit stroke fidelity, 3px halo ring error, and background stepping.

    roi: (y0, y1, x0, x1) in pixel coordinates (inclusive start, exclusive end).
    """
    a = _ensure_255(f0)
    b = _ensure_255(f1)
    m = _ensure_255(mid)
    h, w = a.shape[:2]
    if roi is not None:
        y0, y1, x0, x1 = roi
        y0, y1 = max(0, int(y0)), min(h, int(y1))
        x0, x1 = max(0, int(x0)), min(w, int(x1))
        a, b, m = a[y0:y1, x0:x1], b[y0:y1, x0:x1], m[y0:y1, x0:x1]

    ga, gb = to_luma_255(a), to_luma_255(b)
    diff_ab = np.max(np.abs(a - b), axis=-1)
    stroke_mask = (ga > bright_thr) & (gb > bright_thr) & (diff_ab < static_thr)
    n_stroke = int(stroke_mask.sum())
    ref_mid = 0.5 * (a + b)
    err_mid = np.max(np.abs(m - ref_mid), axis=-1)

    if n_stroke == 0:
        return {
            "stroke_px": 0,
            "ring_px": 0,
            "bg_px": 0,
            "err_stroke": 0.0,
            "err_stroke_gt20_pct": 0.0,
            "err_ring_3px": 0.0,
            "bg_step_ratio": 1.0,
        }

    dil = maximum_filter(stroke_mask.astype(np.uint8), size=2 * ring_px + 1) > 0
    ring_mask = dil & (~stroke_mask)
    n_ring = int(ring_mask.sum())

    # Moving background pixels outside the credit ring.
    bg_mask = (~dil) & (diff_ab >= bg_change_thr)
    n_bg = int(bg_mask.sum())
    if n_bg > 0:
        dist_a = np.max(np.abs(m - a), axis=-1)[bg_mask]
        dist_b = np.max(np.abs(m - b), axis=-1)[bg_mask]
        # Fraction of moving background stuck near either endpoint (within 1.5 levels).
        stuck_frac = float(np.mean((dist_a < 1.5) | (dist_b < 1.5)))
        bg_step_ratio = 1.0 - stuck_frac
    else:
        bg_step_ratio = 1.0

    return {
        "stroke_px": n_stroke,
        "ring_px": n_ring,
        "bg_px": n_bg,
        "err_stroke": round(float(err_mid[stroke_mask].mean()), 4),
        "err_stroke_gt20_pct": round(float(np.mean(err_mid[stroke_mask] > 20.0) * 100.0), 4),
        "err_ring_3px": round(float(err_mid[ring_mask].mean()), 4) if n_ring else 0.0,
        "bg_step_ratio": round(bg_step_ratio, 4),
    }


# ---------------------------------------------------------------------------
# Metric 4: 2s / 3s character motion coherence
# ---------------------------------------------------------------------------
def char_coherence(
    frames: Sequence[np.ndarray],
    *,
    is_dup_thr: float = 0.75,
    expected_cadence: int = 2,
) -> dict[str, float | int | bool]:
    """Check 2s/3s animation cadence stability and foreground edge continuity.

    frames: ordered sequence of frames (e.g. interpolated output at uniform display steps
    or source frames). Measures mean absolute luma diff sequence and detects edge flicker spikes.
    """
    if len(frames) < 3:
        raise ValueError("char_coherence needs at least 3 frames")
    lumas = [to_luma_255(f) for f in frames]
    diffs = [float(np.mean(np.abs(lumas[i + 1] - lumas[i]))) for i in range(len(lumas) - 1)]
    dup_flags = [d <= is_dup_thr for d in diffs]

    # Measure edge-magnitude continuity across consecutive transitions.
    edges = []
    for g in lumas:
        if g.shape[0] < 3 or g.shape[1] < 3:
            edges.append(np.zeros((1, 1), dtype=np.float32))
        else:
            edges.append(np.hypot(g[1:-1, 2:] - g[1:-1, :-2], g[2:, 1:-1] - g[:-2, 1:-1]))
    edge_diffs = [float(np.mean(np.abs(edges[i + 1] - edges[i]))) for i in range(len(edges) - 1)]
    med_ed = float(np.median(edge_diffs)) if edge_diffs else 0.0
    max_ed = float(max(edge_diffs)) if edge_diffs else 0.0
    # Spike ratio > 2.5 suggests tearing/ghosting on a held or advancing character frame.
    flicker_spikes = sum(1 for e in edge_diffs if med_ed > 0.2 and e > 2.5 * med_ed)

    # Measure run lengths between moving transitions to check 2s/3s regularity.
    run_lengths: list[int] = []
    cur = 1
    for is_dup in dup_flags:
        if is_dup:
            cur += 1
        else:
            run_lengths.append(cur)
            cur = 1
    run_lengths.append(cur)
    med_run = float(np.median(run_lengths)) if run_lengths else 1.0
    cadence_ok = abs(med_run - expected_cadence) <= 1.0 if expected_cadence > 0 else True

    return {
        "n_frames": len(frames),
        "dup_frac": round(float(np.mean(dup_flags)), 4),
        "median_edge_diff": round(med_ed, 4),
        "max_edge_diff": round(max_ed, 4),
        "flicker_spikes": int(flicker_spikes),
        "median_hold_run": round(med_run, 2),
        "cadence_ok": bool(cadence_ok),
    }


# ---------------------------------------------------------------------------
# Metric 5: High-pass grain preservation ratio
# ---------------------------------------------------------------------------
def grain_ratio(
    mid: np.ndarray,
    f0: np.ndarray,
    f1: np.ndarray,
    *,
    edge_thr: float = 12.0,
    lo_bound: float = 0.90,
    hi_bound: float = 1.08,
) -> dict[str, float | bool]:
    """Ratio of Laplacian high-pass std in flat-textured regions vs mean(std(f0), std(f1))."""
    ga = to_luma_255(f0)
    gb = to_luma_255(f1)
    gm = to_luma_255(mid)
    if ga.shape[0] < 3 or ga.shape[1] < 3:
        return {"ratio": 1.0, "std_src": 0.0, "std_mid": 0.0, "pass_gate": True}

    gx = np.abs(ga[:, 2:] - ga[:, :-2])
    gy = np.abs(ga[2:, :] - ga[:-2, :])
    flat = np.zeros_like(ga, dtype=bool)
    flat[1:-1, 1:-1] = (gx[1:-1, :] < edge_thr) & (gy[:, 1:-1] < edge_thr)
    if int(flat.sum()) < 256:
        flat[1:-1, 1:-1] = True
    inner = flat[1:-1, 1:-1]

    def _hp_std(im: np.ndarray) -> float:
        lap = (im[1:-1, 1:-1] * 4.0 - im[:-2, 1:-1] - im[2:, 1:-1] - im[1:-1, :-2] - im[1:-1, 2:]) * 0.25
        return float(np.std(lap[inner]))

    sa = _hp_std(ga)
    sb = _hp_std(gb)
    sm = _hp_std(gm)
    denom = max(1e-5, 0.5 * (sa + sb))
    ratio = sm / denom
    return {
        "ratio": round(ratio, 4),
        "std_src": round(0.5 * (sa + sb), 4),
        "std_mid": round(sm, 4),
        "pass_gate": bool(lo_bound <= ratio <= hi_bound),
    }


# ---------------------------------------------------------------------------
# Metric 6: 165 Hz pacing uniformity
# ---------------------------------------------------------------------------
def pacing_165hz(
    intervals_ms: Sequence[float],
    *,
    timestamps_s: Sequence[float] | None = None,
    late_pairs_after_s: Sequence[float] | None = None,
    warmup_s: float = 0.5,
    spike_ms: float = 9.0,
    p99_limit_ms: float = 6.2,
) -> dict[str, float | int | bool]:
    """Evaluate 165 Hz display refresh interval uniformity and late pairs after warmup."""
    if not intervals_ms:
        return {
            "n": 0,
            "p50_ms": 0.0,
            "p99_ms": 0.0,
            "max_ms": 0.0,
            "gt_9ms": 0,
            "late_pair_after_warmup": 0,
            "pass_gate": True,
        }
    vals = np.asarray(intervals_ms, dtype=np.float64)
    if timestamps_s is not None and len(timestamps_s) == len(vals):
        t0 = float(timestamps_s[0])
        keep = np.asarray([float(t) - t0 >= warmup_s for t in timestamps_s], dtype=bool)
        if keep.any():
            vals = vals[keep]
    p50 = float(np.percentile(vals, 50))
    p99 = float(np.percentile(vals, 99))
    mx = float(np.max(vals))
    gt_9 = int(np.sum(vals > spike_ms))
    late_after = int(sum(1 for t in (late_pairs_after_s or []) if float(t) >= warmup_s))
    return {
        "n": int(vals.size),
        "p50_ms": round(p50, 3),
        "p99_ms": round(p99, 3),
        "max_ms": round(mx, 3),
        "gt_9ms": gt_9,
        "late_pair_after_warmup": late_after,
        "pass_gate": bool(gt_9 == 0 and p99 <= p99_limit_ms and late_after == 0),
    }


def load_pacing_csv(path: Path) -> dict[str, float | int | bool]:
    """Parse a player timing/pacing CSV containing interval_ms (and optional time_s / late_pair)."""
    intervals: list[float] = []
    times: list[float] = []
    late_times: list[float] = []
    with open(path, newline="", encoding="utf-8") as f:
        reader = csv.DictReader(f)
        for row in reader:
            iv = row.get("interval_ms") or row.get("dt_ms")
            if iv is not None and iv != "":
                intervals.append(float(iv))
                ts = row.get("time_s") or row.get("t_s")
                if ts is not None and ts != "":
                    times.append(float(ts))
                if row.get("late_pair") in ("1", "true", "True") and ts is not None and ts != "":
                    late_times.append(float(ts))
    t0 = times[0] if times else 0.0
    rel_late = [t - t0 for t in late_times]
    return pacing_165hz(intervals, timestamps_s=times if len(times) == len(intervals) else None, late_pairs_after_s=rel_late)


def evaluate_pan_json(path: Path) -> dict:
    """Evaluate a Proof C style JSON with scenes[{tier, expected_pan, pred_pan}]."""
    data = json.loads(path.read_text(encoding="utf-8"))
    if "scenes" in data:
        recs = data["scenes"]
    elif "rows" in data:
        recs = data["rows"]
    else:
        raise ValueError(f"no 'scenes' or 'rows' key in {path}")
    return pan_confusion_matrix(recs)


def main(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Unbiased RIFE-Canvas evaluator")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_pan = sub.add_parser("pan-matrix", help="Compute calib/blind confusion matrix from JSON")
    p_pan.add_argument("input_json", type=Path)

    p_pace = sub.add_parser("pacing", help="Evaluate 165 Hz pacing CSV")
    p_pace.add_argument("input_csv", type=Path)

    args = ap.parse_args(argv)
    if args.cmd == "pan-matrix":
        res = evaluate_pan_json(args.input_json)
        print(json.dumps(res, indent=2))
        return 0 if res["blind"]["pass_gate"] else 1
    if args.cmd == "pacing":
        res = load_pacing_csv(args.input_csv)
        print(json.dumps(res, indent=2))
        return 0 if res["pass_gate"] else 1
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
