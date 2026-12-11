//! Source-resolution restoration in encoded code units (before chroma reconstruction).
use crate::{Error, Result};
mod chroma;
pub use chroma::{chroma_guided, chroma_guided_at};
pub mod deblock;
pub use deblock::{deblock, deblock_chroma, deblock_luma};
mod denoise;
pub use denoise::denoise;
mod dering;
pub use dering::{dering, dering_chroma};
mod guard;
pub use guard::guard;
pub mod clean_qp;
pub mod grain;
pub mod level;
pub mod recon;

/// Radius-one bilateral, independent of codec block boundaries. `step` is in
/// eight-bit codes; both sigma (step/4) and the hard delta cap scale with depth.
/// The finite three-sigma support leaves unrelated edges completely untouched.
pub fn clean(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    step: f64,
    strength: f64,
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore clean plane"));
    }
    if !matches!(depth, 8 | 10)
        || !step.is_finite()
        || !(0.0..=65536.0).contains(&step)
        || !strength.is_finite()
        || !(0.0..=1.0).contains(&strength)
    {
        return Err(Error::Invalid("restore clean parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let mut out = input.to_vec();
    if strength == 0.0 || step == 0.0 {
        return Ok(out);
    }
    let sigma = step * 0.25 * f64::from(1_u32 << (depth - 8));
    let limit = sigma * strength;
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let at = (y as u32 * width + x as u32) as usize;
            let center = input[at];
            let mut sum = 0.0;
            let mut weights = 0.0;
            for dy in -1_i32..=1 {
                for dx in -1_i32..=1 {
                    let sx = (x + dx).clamp(0, width as i32 - 1) as u32;
                    let sy = (y + dy).clamp(0, height as i32 - 1) as u32;
                    let neighbor = input[(sy * width + sx) as usize];
                    let distance = (neighbor - center) / sigma;
                    if distance.abs() >= 3.0 {
                        continue;
                    }
                    let spatial = if dx == 0 { 1.0 } else { 0.5 } * if dy == 0 { 1.0 } else { 0.5 };
                    let weight = spatial * (-0.5 * distance * distance).exp();
                    sum += weight * (neighbor - center);
                    weights += weight;
                }
            }
            let delta = (strength * sum / weights).clamp(-limit, limit);
            out[at] = (center + delta).clamp(0.0, max);
        }
    }
    Ok(out)
}

/// Checked against libplacebo v7.360.0, src/shaders/sampling.c:172-255 and
/// /usr/include/libplacebo/shaders/sampling.h (PL_DEBAND_DEFAULTS).
/// https://github.com/haasn/libplacebo/blob/v7.360.0/src/shaders/sampling.c
/// Threshold and grain are thousandths of the full code range, not 8-bit codes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Deband {
    pub iterations: u32,
    pub threshold: f64,
    pub radius: f64,
    pub grain: f64,
}
impl Default for Deband {
    fn default() -> Self {
        Self {
            iterations: 1,
            threshold: 3.0,
            radius: 16.0,
            grain: 4.0,
        }
    }
}
impl Deband {
    pub fn for_transfer(transfer: u16) -> Self {
        Self {
            grain: if matches!(transfer, 16 | 18) {
                0.0
            } else {
                4.0
            },
            ..Self::default()
        }
    }
}

// Q14 directions at quadrant midpoints, mirrored by the four sample positions.
// Fixed directions and Q8 radii make nearest-texel selection integer-exact on GPU;
// there is no CPU/GPU sin/cos rounding discrepancy at a half-texel boundary.
const DIRECTIONS: [[u32; 2]; 16] = [
    [16364, 804],
    [16207, 2404],
    [15893, 3981],
    [15426, 5520],
    [14811, 7005],
    [14053, 8423],
    [13160, 9760],
    [12140, 11003],
    [11003, 12140],
    [9760, 13160],
    [8423, 14053],
    [7005, 14811],
    [5520, 15426],
    [3981, 15893],
    [2404, 16207],
    [804, 16364],
];
fn random(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(747796405).wrapping_add(2891336453);
    let word = ((*state >> ((*state >> 28) + 4)) ^ *state).wrapping_mul(277803737);
    (word >> 22) ^ word
}
fn seed(x: u32, y: u32, frame: u64) -> u32 {
    x ^ y.wrapping_mul(0x9e3779b9)
        ^ (frame as u32)
        ^ ((frame >> 32) as u32).wrapping_mul(0x85ebca6b)
}

/// A single plane, in native 8/10-bit code units; clamped nearest samples as in
/// pl_shader_deband. Each iteration reads the original plane, compares its mean
/// with the current result, and uses threshold / iteration. Grain neutral is 0.
/// The caller uses the same frame seed for Y and the two co-sited chroma planes.
pub fn deband(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore plane"));
    }
    if !matches!(depth, 8 | 10)
        || params.iterations > 8
        || !params.threshold.is_finite()
        || !(0.0..=1000.0).contains(&params.threshold)
        || !params.radius.is_finite()
        || !(0.0..=64.0).contains(&params.radius)
        || !params.grain.is_finite()
        || !(0.0..=1000.0).contains(&params.grain)
    {
        return Err(Error::Invalid("restore deband parameters"));
    }
    let max = ((1u32 << depth) - 1) as f64;
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let mut out = input.to_vec();
    let radius = (params.radius * 256.0).round() as u32;
    for y in 0..height {
        for x in 0..width {
            let mut state = seed(x, y, frame);
            let mut res = input[(y * width + x) as usize];
            for iteration in 1..=params.iterations {
                let distance = (((random(&mut state) >> 16) * radius) >> 16) * iteration;
                let direction = DIRECTIONS[(random(&mut state) & 15) as usize];
                let [dx, dy] = direction.map(|v| ((distance * v + (1 << 21)) >> 22) as i32);
                let mut sum = 0.0;
                for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
                    let sx = (x as i32 + ox).clamp(0, width as i32 - 1) as u32;
                    let sy = (y as i32 + oy).clamp(0, height as i32 - 1) as u32;
                    sum += input[(sy * width + sx) as usize];
                }
                let avg = sum * 0.25;
                if (res - avg).abs() <= params.threshold * max / (1000.0 * iteration as f64) {
                    res = avg;
                }
            }
            if params.grain > 0.0 {
                let noise = (random(&mut state) >> 8) as f64 / 16777216.0 - 0.5;
                res += res.abs().min(params.grain * max / 1000.0) * noise;
            }
            out[(y * width + x) as usize] = res.clamp(0.0, max);
        }
    }
    Ok(out)
}

fn deband_guard_level(floor: &[f64; 8], brightness: f64) -> f64 {
    let at = ((brightness - 16.0) / 32.0).clamp(0.0, 7.0);
    let low = (at.floor() as usize).min(6);
    let t = at - low as f64;
    1.5 * (floor[low] * (1.0 - t) + floor[low + 1] * t)
}

/// Guarded two-pass luma deband matching `production.wgsl::restore_deband` (`plane == 0`):
/// pass 1 is the libplacebo iteration (`threshold = 3/1000`, radius 16 px) with smooth
/// threshold and per-tap max-diff rolloffs so opposing high-contrast edges and strong film
/// grain never cancel out in the mean; pass 2 adds a 2x-radius iteration (`threshold2 =
/// 12/1000`, smooth per-tap rolloff, covering 1-3 code banding steps) modulated by 5x5 local
/// variance against `floor` (`guard_level`).
pub fn deband_guarded(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deband_guarded_plane(input, width, height, depth, frame, params, floor, false)
}

/// Guarded chroma deband matching `production.wgsl::restore_deband` (`plane > 0`):
/// runs pass 1 with the per-tap edge guard (16 chroma samples = 32 luma px already), skips
/// pass 2 (preventing 64-luma-px color bleed across anime regions), and never injects synthetic
/// chroma dither grain.
pub fn deband_guarded_chroma(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deband_guarded_plane(input, width, height, depth, frame, params, floor, true)
}

#[allow(clippy::too_many_arguments)]
fn deband_guarded_plane(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
    chroma: bool,
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore plane"));
    }
    if !matches!(depth, 8 | 10)
        || params.iterations > 8
        || !params.threshold.is_finite()
        || !(0.0..=1000.0).contains(&params.threshold)
        || !params.radius.is_finite()
        || !(0.0..=64.0).contains(&params.radius)
        || !params.grain.is_finite()
        || !(0.0..=1000.0).contains(&params.grain)
        || floor.iter().any(|v| !v.is_finite() || *v < 0.0)
    {
        return Err(Error::Invalid("restore deband parameters"));
    }
    let max = ((1u32 << depth) - 1) as f64;
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1u32 << (depth - 8));
    let mut out = input.to_vec();
    let radius = (params.radius * 256.0).round() as u32;
    let (wi, hi) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, hi - 1) as u32 * width + x.clamp(0, wi - 1) as u32) as usize]
    };
    for y in 0..height {
        for x in 0..width {
            let mut state = seed(x, y, frame);
            let centre = input[(y * width + x) as usize];
            let mut res = centre;
            for iteration in 1..=params.iterations {
                let distance = (((random(&mut state) >> 16) * radius) >> 16) * iteration;
                let direction = DIRECTIONS[(random(&mut state) & 15) as usize];
                let [dx, dy] = direction.map(|v| ((distance * v + (1 << 21)) >> 22) as i32);
                let mut sum = 0.0;
                let mut max_d1 = 0.0_f64;
                for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
                    let s = at(x as i32 + ox, y as i32 + oy);
                    sum += s;
                    max_d1 = max_d1.max((s - centre).abs());
                }
                let avg = sum * 0.25;
                let t1 = params.threshold * max / (1000.0 * iteration as f64);
                let diff1 = (res - avg).abs();
                if t1 > 0.0 && diff1 < 1.25 * t1 && max_d1 < 2.5 * t1 {
                    let w_diff1 = ((1.25 * t1 - diff1) / (0.5 * t1)).clamp(0.0, 1.0);
                    let w_edge1 = ((2.5 * t1 - max_d1) / t1).clamp(0.0, 1.0);
                    res += (w_diff1 * w_edge1) * (avg - res);
                }
            }
            if !chroma && params.iterations >= 1 {
                let mut state2 = state ^ 0x6a09e667;
                let distance2 = (((random(&mut state2) >> 16) * radius) >> 16) * 2;
                let direction2 = DIRECTIONS[(random(&mut state2) & 15) as usize];
                let [dx, dy] = direction2.map(|v| ((distance2 * v + (1 << 21)) >> 22) as i32);
                let mut sum2 = 0.0;
                let mut max_d2 = 0.0_f64;
                for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
                    let s = at(x as i32 + ox, y as i32 + oy);
                    sum2 += s;
                    max_d2 = max_d2.max((s - centre).abs());
                }
                let avg2 = sum2 * 0.25;
                let t2 = 12.0 * max / 1000.0;
                let diff2 = (res - avg2).abs();
                if diff2 < 1.25 * t2 && max_d2 < 1.25 * t2 {
                    let (mut vsum, mut vsq) = (0.0, 0.0);
                    for oy in -2..=2 {
                        for ox in -2..=2 {
                            let d = (at(x as i32 + ox, y as i32 + oy) - centre) / scale;
                            vsum += d;
                            vsq += d * d;
                        }
                    }
                    let mean = vsum / 25.0;
                    let energy = (vsq / 25.0 - mean * mean).max(0.0);
                    let level = deband_guard_level(floor, centre / scale + mean);
                    let (lo, hi_cap) = if level > 0.0 {
                        let gh = (0.35 * level) * (0.35 * level);
                        ((0.25 * gh).min(1.5), gh.min(3.0))
                    } else {
                        (1.5, 3.0)
                    };
                    let w_diff2 = ((1.25 * t2 - diff2) / (0.5 * t2)).clamp(0.0, 1.0);
                    let w_edge2 = ((1.25 * t2 - max_d2) / (0.5 * t2)).clamp(0.0, 1.0);
                    let w_var = ((hi_cap - energy) / (hi_cap - lo).max(1e-6)).clamp(0.0, 1.0);
                    let w2 = w_diff2 * w_edge2 * w_var;
                    res += w2 * (avg2 - res);
                }
            }
            if !chroma && params.grain > 0.0 {
                let noise = (random(&mut state) >> 8) as f64 / 16777216.0 - 0.5;
                res += res.abs().min(params.grain * max / 1000.0) * noise;
            }
            out[(y * width + x) as usize] = res.clamp(0.0, max);
        }
    }
    Ok(out)
}

/// Local 3x3 range, in eight-bit codes, above which a luma pixel counts as detail.
pub const DETAIL_RANGE: f64 = 2.0;

/// Detail mask of a luma plane (native 8/10-bit codes): true where the 3x3 range
/// exceeds `DETAIL_RANGE` eight-bit codes (scaled by four at ten bits), then dilated
/// by one pixel so isolated flat spots inside texture stay with the texture.
/// Banding steps of one or two codes stay below the limit and remain debandable.
pub fn detail_mask(luma: &[f64], width: u32, height: u32, depth: u8) -> Result<Vec<bool>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != luma.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore detail plane"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("restore detail depth"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if luma
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let limit = DETAIL_RANGE * f64::from(1_u32 << (depth - 8));
    let (w, h) = (width as i32, height as i32);
    let index = |x: i32, y: i32| (y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize;
    let mut raw = vec![false; luma.len()];
    for y in 0..h {
        for x in 0..w {
            let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let v = luma[index(x + dx, y + dy)];
                    low = low.min(v);
                    high = high.max(v);
                }
            }
            raw[index(x, y)] = high - low > limit;
        }
    }
    let mut mask = vec![false; luma.len()];
    for y in 0..h {
        for x in 0..w {
            mask[index(x, y)] = (-1..=1).any(|dy| (-1..=1).any(|dx| raw[index(x + dx, y + dy)]));
        }
    }
    Ok(mask)
}

/// A luma-grid mask carried to the 4:2:0 chroma grid (`width`, `height` are the luma
/// extent): a chroma sample is detail when any of its 2x2 luma pixels is.
pub fn detail_mask_chroma(mask: &[bool], width: u32, height: u32) -> Result<Vec<bool>> {
    if width == 0
        || height == 0
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != mask.len())
    {
        return Err(Error::Limit("restore detail plane"));
    }
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = vec![false; cw as usize * ch as usize];
    for y in 0..height {
        for x in 0..width {
            if mask[(y * width + x) as usize] {
                out[((y / 2) * cw + x / 2) as usize] = true;
            }
        }
    }
    Ok(out)
}

/// `deband` that leaves detail alone: where `mask` is true the input is returned
/// bit-exact (no averaging, no grain); everywhere else the output is exactly
/// `deband(input, width, height, depth, frame, params)`. The mask comes from
/// `detail_mask` on the plane's luma (or `detail_mask_chroma` for U and V).
pub fn deband_masked(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    mask: &[bool],
) -> Result<Vec<f64>> {
    if mask.len() != input.len() {
        return Err(Error::Limit("restore deband mask"));
    }
    let mut out = deband(input, width, height, depth, frame, params)?;
    for ((o, &i), &detail) in out.iter_mut().zip(input).zip(mask) {
        if detail {
            *o = i;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod deband_guarded_tests {
    use super::*;

    #[test]
    fn second_pass_smooths_two_and_three_code_banding_steps() {
        let (w, h) = (96_u32, 32_u32);
        // Vertical 3-code banding staircase (24 px wide bands: 100, 103, 106, 109).
        let input: Vec<f64> = (0..h)
            .flat_map(|_| (0..w).map(|x| 100.0 + 3.0 * f64::from(x / 24)))
            .collect();
        let params = Deband {
            grain: 0.0,
            ..Deband::default()
        };
        let one_pass = deband(&input, w, h, 8, 7, params).unwrap();
        let two_pass = deband_guarded(&input, w, h, 8, 7, params, &[0.0; 8]).unwrap();
        let changed_1 = one_pass
            .iter()
            .zip(&input)
            .filter(|(a, b)| (*a - *b).abs() > 1e-6)
            .count();
        let changed_2 = two_pass
            .iter()
            .zip(&input)
            .filter(|(a, b)| (*a - *b).abs() > 1e-6)
            .count();
        // Pass 1 threshold is 0.765 codes, so 3-code bands mostly escape it; pass 2 catches them.
        assert!(
            changed_2 > changed_1 + 100,
            "expected pass 2 to smooth 3-code banding steps: pass1={changed_1}, pass2={changed_2}"
        );
    }

    #[test]
    fn second_pass_preserves_native_grain_when_floor_is_present() {
        let (w, h) = (64_u32, 64_u32);
        let mut s = 0x1234_5678_u32;
        let input: Vec<f64> = (0..w * h)
            .map(|_| {
                let r = random(&mut s) as f64 / u32::MAX as f64;
                // Deterministic native grain of ~+-3 codes around 128 (variance ~3 codes^2).
                (128.0 + (r - 0.5) * 6.0).round()
            })
            .collect();
        let params = Deband {
            grain: 0.0,
            ..Deband::default()
        };
        let floor = [1.5_f64; 8];
        let unguarded = deband(&input, w, h, 8, 9, params).unwrap();
        let guarded_pass1 = deband_guarded_chroma(&input, w, h, 8, 9, params, &floor).unwrap();
        let two_pass = deband_guarded(&input, w, h, 8, 9, params, &floor).unwrap();
        // Per-tap guard in pass 1 must preserve strictly more native grain than unguarded deband.
        let drift = |v: &[f64]| -> f64 {
            v.iter()
                .zip(&input)
                .map(|(a, b)| (a - b).abs())
                .sum::<f64>()
        };
        assert!(
            drift(&two_pass) < drift(&unguarded),
            "guarded deband must preserve more grain than unguarded pass 1"
        );
        // Pass 2 must leave grainy patches bit-exact vs guarded pass 1 when floor is present.
        let worst = guarded_pass1
            .iter()
            .zip(&two_pass)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            worst < 1e-9,
            "pass 2 must leave grainy patches bit-exact vs guarded pass 1 when floor is present (worst={worst})"
        );
    }

    #[test]
    fn per_tap_guard_rejects_canceling_high_contrast_edges() {
        // Three vertical stripes (80 | 100 | 120): the center stripe has opposing +20/-20
        // neighbors whose mean equals 100, which fooled an average-only check into speckling.
        let (w, h) = (48_u32, 32_u32);
        let input: Vec<f64> = (0..h)
            .flat_map(|_| {
                (0..w).map(|x| {
                    if x < 16 {
                        80.0
                    } else if x < 32 {
                        100.0
                    } else {
                        120.0
                    }
                })
            })
            .collect();
        let params = Deband {
            grain: 0.0,
            ..Deband::default()
        };
        let out = deband_guarded(&input, w, h, 8, 11, params, &[0.0; 8]).unwrap();
        assert_eq!(out, input);
    }

    #[test]
    fn chroma_deband_skips_pass2_and_adds_no_synthetic_chroma_grain() {
        let (w, h) = (96_u32, 32_u32);
        // 3-code chroma staircase: pass 1 threshold (0.765 codes) leaves 3-code steps intact,
        // and chroma must neither run pass 2 nor inject synthetic color noise.
        let input: Vec<f64> = (0..h)
            .flat_map(|_| (0..w).map(|x| 120.0 + 3.0 * f64::from(x / 24)))
            .collect();
        let out = deband_guarded_chroma(&input, w, h, 8, 7, Deband::default(), &[0.0; 8]).unwrap();
        assert_eq!(out, input);
    }
}
