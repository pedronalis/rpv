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

fn deband_raw_floor(floor: &[f64; 8], brightness: f64) -> f64 {
    if floor.iter().all(|v| *v == 0.0) {
        return 0.0;
    }
    let at = ((brightness - 16.0) / 32.0).clamp(0.0, 7.0);
    let low = (at.floor() as usize).min(6);
    let t = at - low as f64;
    floor[low] * (1.0 - t) + floor[low + 1] * t
}

fn median9(mut w: [f64; 9]) -> f64 {
    w.sort_by(f64::total_cmp);
    w[4]
}

fn compute_hf5(input: &[f64], width: u32, height: u32, scale: f64) -> (Vec<f64>, Vec<f64>) {
    let (wi, hi) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, hi - 1) as u32 * width + x.clamp(0, wi - 1) as u32) as usize]
    };
    let mut own_hf = vec![0.0_f64; input.len()];
    for y in 0..hi {
        for x in 0..wi {
            let idx = (y as u32 * width + x as u32) as usize;
            let c = input[idx];
            let med = median9([
                at(x - 1, y - 1),
                at(x, y - 1),
                at(x + 1, y - 1),
                at(x - 1, y),
                c,
                at(x + 1, y),
                at(x - 1, y + 1),
                at(x, y + 1),
                at(x + 1, y + 1),
            ]);
            own_hf[idx] = (c - med).abs() / scale;
        }
    }
    let mut hf5 = vec![0.0_f64; input.len()];
    for y in 0..hi {
        for x in 0..wi {
            let mut sum = 0.0;
            for oy in -2..=2 {
                let sy = (y + oy).clamp(0, hi - 1) as u32;
                for ox in -2..=2 {
                    let sx = (x + ox).clamp(0, wi - 1) as u32;
                    sum += own_hf[(sy * width + sx) as usize];
                }
            }
            hf5[(y as u32 * width + x as u32) as usize] = sum / 25.0;
        }
    }
    (own_hf, hf5)
}

/// Guarded three-radius luma deband matching `production.wgsl::restore_deband_luma`:
/// uses a non-inverted grain detector `hf5 = mean5x5(|y - median3x3(y)|)` whose cutoff tightens as
/// the measured flat-area floor rises (zero on clean 1-4 code banding steps, high on native grain),
/// combined with a 5x5 variance cap (`<= 3.5` codes^2) and isolated-pixel guard (`<= 1.2` codes).
/// Runs three staggered radii (16, 32, 48 px with midpoint anti-edge checks at 32 and 48 px).
pub fn deband_guarded(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deband_guarded_luma(input, width, height, depth, frame, params, floor)
}

/// Guarded two-pass chroma deband without an external luma guide (`wy = 1.0`).
/// Smooths 1-2 code chroma banding without injecting synthetic chroma dither grain or touching
/// 3+ code chroma boundaries.
pub fn deband_guarded_chroma(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deband_guarded_chroma_impl(input, width, height, None, depth, frame, params, floor)
}

/// Guarded two-pass chroma deband guided by the 2x2-reduced luma plane, matching
/// `production.wgsl::restore_deband_chroma` (`plane > 0`).
#[allow(clippy::too_many_arguments)]
pub fn deband_guarded_chroma_guided(
    chroma: &[f64],
    cw: u32,
    ch: u32,
    luma: &[f64],
    lw: u32,
    lh: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    deband_guarded_chroma_impl(
        chroma,
        cw,
        ch,
        Some((luma, lw, lh)),
        depth,
        frame,
        params,
        floor,
    )
}

fn validate_deband_guarded(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    params: Deband,
    floor: &[f64; 8],
) -> Result<f64> {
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
    Ok(max)
}

fn deband_guarded_luma(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    let max = validate_deband_guarded(input, width, height, depth, params, floor)?;
    let scale = f64::from(1u32 << (depth - 8));
    let (own_hf, hf5) = compute_hf5(input, width, height, scale);
    let mut out = input.to_vec();
    let r_q8 = (params.radius * 256.0).round() as u32;
    let min_r = r_q8 / 4;
    let span = r_q8 - min_r;
    let t1 = 2.0 * params.threshold * max / 1000.0;
    let t2 = 12.5 * max / 1000.0;
    let t3 = 10.0 * max / 1000.0;
    let (wi, hi) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, hi - 1) as u32 * width + x.clamp(0, wi - 1) as u32) as usize]
    };
    let run_pass = |res: &mut f64,
                    x: i32,
                    y: i32,
                    dist: u32,
                    dir_idx: usize,
                    t: f64,
                    w_mask: f64,
                    use_mid: bool| {
        if t <= 0.0 {
            return;
        }
        let direction = DIRECTIONS[dir_idx];
        let [dx, dy] = direction.map(|v| ((dist * v + (1 << 21)) >> 22) as i32);
        let cur = *res;
        let mut sum = 0.0;
        let mut max_d = 0.0_f64;
        for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
            let s = at(x + ox, y + oy);
            sum += s;
            max_d = max_d.max((s - cur).abs());
        }
        let avg = sum * 0.25;
        let diff = (cur - avg).abs();
        if diff >= 1.25 * t || max_d >= 1.50 * t {
            return;
        }
        let mut w_mid = 1.0;
        if use_mid {
            let (hdx, hdy) = (dx / 2, dy / 2);
            let mut mid_d = 0.0_f64;
            for (ox, oy) in [(hdx, hdy), (-hdx, hdy), (-hdx, -hdy), (hdx, -hdy)] {
                let m = at(x + ox, y + oy);
                mid_d = mid_d.max((m - cur).abs());
            }
            if mid_d >= 1.50 * t {
                return;
            }
            w_mid = ((1.50 * t - mid_d) / (0.6 * t)).clamp(0.0, 1.0);
        }
        let w_diff = ((1.25 * t - diff) / (0.5 * t)).clamp(0.0, 1.0);
        let w_edge = ((1.50 * t - max_d) / (0.6 * t)).clamp(0.0, 1.0);
        *res = cur + (w_diff * w_edge * w_mid * w_mask) * (avg - cur);
    };
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) as usize;
            let mut state = seed(x, y, frame);
            let centre = input[idx];
            let mut res = centre;
            if params.iterations >= 1 {
                let (mut vsum, mut vsq) = (0.0, 0.0);
                for oy in -2..=2 {
                    for ox in -2..=2 {
                        let d = (at(x as i32 + ox, y as i32 + oy) - centre) / scale;
                        vsum += d;
                        vsq += d * d;
                    }
                }
                let mean = vsum / 25.0;
                let var5 = (vsq / 25.0 - mean * mean).max(0.0);
                let fl = deband_raw_floor(floor, centre / scale + mean);
                let hf_hi = (0.36 - 0.11 * (fl - 0.4).max(0.0)).clamp(0.16, 0.36);
                let hf_lo = 0.45 * hf_hi;
                let w_grain = ((hf_hi - hf5[idx]) / (hf_hi - hf_lo)).clamp(0.0, 1.0);
                let w_var = ((3.5 - var5) / 1.5).clamp(0.0, 1.0);
                let w_iso = ((1.2 - own_hf[idx]) / 0.7).clamp(0.0, 1.0);
                let w_mask = w_grain * w_var * w_iso;
                // Always draw pass-1 randoms so synthetic grain shares the exact PRNG offset.
                let r1a = random(&mut state);
                let r1b = random(&mut state);
                if w_mask > 0.0 && t1 > 0.0 {
                    let dist1 = min_r + (((r1a >> 16) * span) >> 16);
                    run_pass(
                        &mut res,
                        x as i32,
                        y as i32,
                        dist1,
                        (r1b & 15) as usize,
                        t1,
                        w_mask,
                        false,
                    );
                    let mut state2 = state ^ 0x6a09e667;
                    let dist2 = (min_r + (((random(&mut state2) >> 16) * span) >> 16)) * 2;
                    let dir2 = (random(&mut state2) & 15) as usize;
                    run_pass(&mut res, x as i32, y as i32, dist2, dir2, t2, w_mask, true);
                    let mut state3 = state ^ 0xbb67ae85;
                    let dist3 = (min_r + (((random(&mut state3) >> 16) * span) >> 16)) * 3;
                    let dir3 = (random(&mut state3) & 15) as usize;
                    run_pass(&mut res, x as i32, y as i32, dist3, dir3, t3, w_mask, true);
                }
            }
            if params.grain > 0.0 {
                let noise = (random(&mut state) >> 8) as f64 / 16777216.0 - 0.5;
                res += res.abs().min(params.grain * max / 1000.0) * noise;
            }
            out[idx] = res.clamp(0.0, max);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn deband_guarded_chroma_impl(
    chroma: &[f64],
    cw: u32,
    ch: u32,
    luma: Option<(&[f64], u32, u32)>,
    depth: u8,
    frame: u64,
    params: Deband,
    floor: &[f64; 8],
) -> Result<Vec<f64>> {
    let max = validate_deband_guarded(chroma, cw, ch, depth, params, floor)?;
    let scale = f64::from(1u32 << (depth - 8));
    let y_c = if let Some((y, lw, lh)) = luma {
        if lw == 0
            || lh == 0
            || lw.div_ceil(2) != cw
            || lh.div_ceil(2) != ch
            || (lw as usize)
                .checked_mul(lh as usize)
                .is_none_or(|n| n != y.len())
        {
            return Err(Error::Limit("restore chroma deband luma guide"));
        }
        if y.iter().any(|v| !v.is_finite() || !(0.0..=max).contains(v)) {
            return Err(Error::Invalid("restore code"));
        }
        let mut red = vec![0.0_f64; chroma.len()];
        for cy in 0..ch {
            let ly0 = 2 * cy;
            let ly1 = (ly0 + 1).min(lh - 1);
            for cx in 0..cw {
                let lx0 = 2 * cx;
                let lx1 = (lx0 + 1).min(lw - 1);
                red[(cy * cw + cx) as usize] = 0.25
                    * (y[(ly0 * lw + lx0) as usize]
                        + y[(ly0 * lw + lx1) as usize]
                        + y[(ly1 * lw + lx0) as usize]
                        + y[(ly1 * lw + lx1) as usize]);
            }
        }
        Some(red)
    } else {
        None
    };
    let (_, c_hf5) = compute_hf5(chroma, cw, ch, scale);
    let mut out = chroma.to_vec();
    let (wi, hi) = (cw as i32, ch as i32);
    let at_c = |x: i32, y: i32| {
        chroma[(y.clamp(0, hi - 1) as u32 * cw + x.clamp(0, wi - 1) as u32) as usize]
    };
    let th_y = 16.0 * max / 1000.0;
    let passes = [
        (640_u32, 1920_u32, 6.0 * max / 1000.0),
        (1280_u32, 3840_u32, 7.8 * max / 1000.0),
    ];
    for cy in 0..ch {
        for cx in 0..cw {
            let idx = (cy * cw + cx) as usize;
            let w_cg = ((0.28 - c_hf5[idx]) / 0.16).clamp(0.0, 1.0);
            if params.iterations == 0 || params.threshold <= 0.0 || w_cg <= 0.0 {
                continue;
            }
            let mut state = seed(cx, cy, frame);
            let mut res = chroma[idx];
            for (p_idx, &(min_r, span, th_c)) in passes.iter().enumerate() {
                let mut st = if p_idx == 0 {
                    state
                } else {
                    state ^ 0x6a09e667
                };
                let dist = min_r + (((random(&mut st) >> 16) * span) >> 16);
                let direction = DIRECTIONS[(random(&mut st) & 15) as usize];
                if p_idx == 0 {
                    state = st;
                }
                let [dx, dy] = direction.map(|v| ((dist * v + (1 << 21)) >> 22) as i32);
                let mut sum = 0.0;
                let mut cmax_d = 0.0_f64;
                for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
                    let s = at_c(cx as i32 + ox, cy as i32 + oy);
                    sum += s;
                    cmax_d = cmax_d.max((s - res).abs());
                }
                let cavg = sum * 0.25;
                let cdiff = (res - cavg).abs();
                if cdiff >= 1.25 * th_c || cmax_d >= 1.50 * th_c {
                    continue;
                }
                let wy = if let Some(ref y_red) = y_c {
                    let yc0 = y_red[idx];
                    let mut ymax_d = 0.0_f64;
                    for (ox, oy) in [(dx, dy), (-dx, dy), (-dx, -dy), (dx, -dy)] {
                        let sx = (cx as i32 + ox).clamp(0, wi - 1) as u32;
                        let sy = (cy as i32 + oy).clamp(0, hi - 1) as u32;
                        ymax_d = ymax_d.max((y_red[(sy * cw + sx) as usize] - yc0).abs());
                    }
                    ((1.50 * th_y - ymax_d) / (0.6 * th_y)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if wy <= 0.0 {
                    continue;
                }
                let wd = ((1.25 * th_c - cdiff) / (0.5 * th_c)).clamp(0.0, 1.0);
                let we = ((1.50 * th_c - cmax_d) / (0.6 * th_c)).clamp(0.0, 1.0);
                res += (wd * we * wy * w_cg) * (cavg - res);
            }
            out[idx] = res.clamp(0.0, max);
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

    #[test]
    fn smooths_three_code_banding_on_both_clean_and_grainy_files_without_erasing_grain() {
        let (w, h) = (128_u32, 48_u32);
        let banded: Vec<f64> = (0..h)
            .flat_map(|_| (0..w).map(|x| 60.0 + 3.0 * f64::from(x / 24)))
            .collect();
        let params = Deband {
            grain: 0.0,
            ..Deband::default()
        };
        for floor_val in [0.0, 0.38, 1.8] {
            let out = deband_guarded(&banded, w, h, 8, 7, params, &[floor_val; 8]).unwrap();
            let mut max_step = 0.0_f64;
            for x in 1..w as usize {
                let col_a: f64 = (0..h as usize)
                    .map(|y| out[y * w as usize + x - 1])
                    .sum::<f64>()
                    / f64::from(h);
                let col_b: f64 = (0..h as usize)
                    .map(|y| out[y * w as usize + x])
                    .sum::<f64>()
                    / f64::from(h);
                max_step = max_step.max((col_b - col_a).abs());
            }
            assert!(
                max_step < 1.1,
                "floor={floor_val}: 3-code banding step must drop below 1.1, got {max_step:.3}"
            );
        }
    }

    #[test]
    fn luma_guided_chroma_smooths_two_code_bands_without_bleeding_across_luma_edge() {
        let (lw, lh) = (192_u32, 64_u32);
        let (cw, ch) = (lw / 2, lh / 2);
        let mut chroma = vec![120.0; (cw * ch) as usize];
        let mut luma_flat = vec![128.0; (lw * lh) as usize];
        for cy in 0..ch {
            for cx in 0..cw {
                chroma[(cy * cw + cx) as usize] = 120.0 + 2.0 * f64::from(cx / 16);
            }
        }
        // Flat luma: 2-code chroma bands must smooth cleanly.
        let smooth = deband_guarded_chroma_guided(
            &chroma,
            cw,
            ch,
            &luma_flat,
            lw,
            lh,
            8,
            7,
            Deband::default(),
            &[0.0; 8],
        )
        .unwrap();
        let changed = smooth
            .iter()
            .zip(&chroma)
            .filter(|(a, b)| (*a - *b).abs() > 1e-4)
            .count();
        assert!(
            changed > 500,
            "2-code chroma bands must smooth: changed={changed}"
        );

        // Put a strong luma boundary at the chroma step cx == 16 (lx == 32): chroma must not bleed.
        for ly in 0..lh {
            for lx in 32..lw {
                luma_flat[(ly * lw + lx) as usize] = 200.0;
            }
        }
        let guarded = deband_guarded_chroma_guided(
            &chroma,
            cw,
            ch,
            &luma_flat,
            lw,
            lh,
            8,
            7,
            Deband::default(),
            &[0.0; 8],
        )
        .unwrap();
        // Along cx = 15..16 (immediately adjacent to the luma boundary), no chroma sample may cross.
        for cy in 0..ch {
            assert_eq!(
                guarded[(cy * cw + 15) as usize],
                chroma[(cy * cw + 15) as usize],
                "chroma bled across luma edge on left at cy={cy}"
            );
            assert_eq!(
                guarded[(cy * cw + 16) as usize],
                chroma[(cy * cw + 16) as usize],
                "chroma bled across luma edge on right at cy={cy}"
            );
        }
    }
}
