//! Content-adaptive block-boundary deblocking in native 8/10-bit code units.
//!
//! Targets coherent 8x8 luma and 4x4 chroma (8x8 luma-aligned) transform block
//! discontinuities regardless of bitstream slice QP (catching baked-in DVD and
//! transcode blocking on low-QP re-encodes). Smooth linear gradients, strong
//! contours and uncorrelated native film grain pass through untouched.
use crate::{Error, Result};

/// Maximum 8-bit jump across an 8x8 luma block seam before fading out to protect strokes.
pub const LUMA_MAX_JUMP: f64 = 12.0;
/// Maximum 8-bit jump across a 4x4 chroma block seam before fading out to protect color edges.
pub const CHROMA_MAX_JUMP: f64 = 10.0;

/// Content-adaptive 8x8 luma deblocking with brightness-local grain floor protection.
pub fn deblock_luma(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deblock(input, width, height, depth, 8, LUMA_MAX_JUMP, floor)
}

/// Content-adaptive 4x4 chroma deblocking (8x8 and 16x16 luma-aligned 4:2:0 boundaries).
pub fn deblock_chroma(input: &[f64], width: u32, height: u32, depth: u8) -> Result<Vec<f64>> {
    deblock(input, width, height, depth, 4, CHROMA_MAX_JUMP, &[0.0; 8])
}

/// Content-adaptive block-boundary deblocking on a single plane (`period` = 8 for luma,
/// 4 for 4:2:0 chroma). Applies horizontal and vertical seam corrections additively from
/// the input plane so corners are symmetric and each pixel's native grain residual survives.
pub fn deblock(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    period: u32,
    max_jump: f64,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    let n = (width as usize).checked_mul(height as usize);
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || n.is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore deblock plane"));
    }
    if !matches!(depth, 8 | 10)
        || !matches!(period, 4 | 8)
        || !max_jump.is_finite()
        || max_jump <= 0.0
        || floor.iter().any(|v| !v.is_finite() || *v < 0.0)
    {
        return Err(Error::Invalid("restore deblock parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let half = if period == 8 { 3_u32 } else { 2_u32 };
    let at = |x: u32, y: u32| input[(y * width + x) as usize] / scale;

    // Effective coherent block discontinuity across a seam at `boundary` (between `boundary-1`
    // and `boundary`) at orthogonal coordinate `ortho`, in 8-bit code units.
    let seam_eff = |boundary: u32, ortho: u32, vertical_seam: bool| -> f64 {
        let (along_len, perp_len) = if vertical_seam {
            (width, height)
        } else {
            (height, width)
        };
        if boundary < period || boundary + half - 1 >= perp_len {
            return 0.0;
        }
        let sample = |perp: u32, along: u32| {
            if vertical_seam {
                at(along, perp)
            } else {
                at(perp, along)
            }
        };
        let p0_c = sample(boundary - 1, ortho);
        let q0_c = sample(boundary, ortho);
        let d_raw = q0_c - p0_c;
        let araw = d_raw.abs();
        if araw >= 1.5 * max_jump {
            return 0.0;
        }
        let blk0 = (ortho / period) * period;
        let blk1 = (blk0 + period).min(along_len);
        let lo = ortho.saturating_sub(2).max(blk0);
        let hi = (ortho + 2).min(blk1 - 1);
        let mut count = 0.0;
        let mut d_sum = 0.0;
        let mut sp1_sum = 0.0;
        let mut sq1_sum = 0.0;
        let mut sp2_sum = 0.0;
        let mut sq2_sum = 0.0;
        for pos in lo..=hi {
            let p0 = sample(boundary - 1, pos);
            let q0 = sample(boundary, pos);
            if pos != ortho
                && ((p0 - p0_c).abs() > 0.75 * max_jump || (q0 - q0_c).abs() > 0.75 * max_jump)
            {
                continue;
            }
            let p1 = sample(boundary - 2, pos);
            let q1 = sample(boundary + 1, pos);
            d_sum += q0 - p0;
            sp1_sum += p0 - p1;
            sq1_sum += q1 - q0;
            if period == 8 {
                let p2 = sample(boundary - 3, pos);
                let q2 = sample(boundary + 2, pos);
                sp2_sum += p1 - p2;
                sq2_sum += q2 - q1;
            }
            count += 1.0;
        }
        let d = d_sum / count;
        let sp1 = sp1_sum / count;
        let sq1 = sq1_sum / count;
        let sp2 = sp2_sum / count;
        let sq2 = sq2_sum / count;
        let slope_in = 0.5 * (sp1 + sq1);
        let slope_eff = if slope_in * d > 0.0 {
            d.signum() * slope_in.abs().min(d.abs())
        } else {
            0.0
        };
        let jump = d - slope_eff;
        let aj = jump.abs();
        if aj <= 1e-6 {
            return 0.0;
        }
        let r_in = sp1.abs().max(sq1.abs()).max(sp2.abs()).max(sq2.abs());
        let ad = d.abs();
        let w_edge = ((max_jump - ad) / (0.4 * max_jump)).clamp(0.0, 1.0)
            * ((1.5 * max_jump - araw) / (0.5 * max_jump)).clamp(0.0, 1.0);
        let w_flat = ((aj - 0.75 * r_in) / aj).clamp(0.0, 1.0);
        let fl = interpolate(floor, 0.5 * (p0_c + q0_c));
        let noise_thresh = 0.25 + 0.20 * fl;
        let w_sig = ((aj - noise_thresh) / noise_thresh.max(0.35)).clamp(0.0, 1.0);
        (jump * w_edge * w_flat * w_sig).clamp(-0.5 * max_jump, 0.5 * max_jump)
    };

    let axis_delta = |coord: u32, ortho: u32, vertical_seam: bool| -> f64 {
        let m = coord % period;
        let (boundary, weight) = if period == 8 {
            match m {
                0 => (coord, -0.3750),
                1 => (coord - 1, -0.1875),
                2 => (coord - 2, -0.0625),
                5 => (coord + 3, 0.0625),
                6 => (coord + 2, 0.1875),
                7 => (coord + 1, 0.3750),
                _ => return 0.0,
            }
        } else {
            match m {
                0 => (coord, -0.375),
                1 => (coord - 1, -0.125),
                2 => (coord + 2, 0.125),
                3 => (coord + 1, 0.375),
                _ => return 0.0,
            }
        };
        weight * seam_eff(boundary, ortho, vertical_seam)
    };

    let mut out = vec![0.0; input.len()];
    for y in 0..height {
        for x in 0..width {
            let dh = axis_delta(x, y, false);
            let dv = axis_delta(y, x, true);
            let idx = (y * width + x) as usize;
            out[idx] = (input[idx] + (dh + dv) * scale).clamp(0.0, max);
        }
    }
    Ok(out)
}

fn interpolate(floor: &[f64; 8], brightness: f64) -> f64 {
    let at = ((brightness - 16.0) / 32.0).clamp(0.0, 7.0);
    let low = (at.floor() as usize).min(6);
    let t = at - low as f64;
    floor[low] * (1.0 - t) + floor[low + 1] * t
}
