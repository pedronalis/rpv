//! Source-resolution restoration in encoded code units (before chroma reconstruction).
use crate::{Error, Result};
mod chroma;
pub use chroma::{chroma_guided, chroma_guided_at};
mod denoise;
pub use denoise::denoise;
mod dering;
pub use dering::{dering, dering_chroma};
mod guard;
pub use guard::guard;
pub mod grain;
pub mod clean_qp;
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
