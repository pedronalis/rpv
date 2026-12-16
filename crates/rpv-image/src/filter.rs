use crate::{Error, Filter, Result};
pub const MAX_DIMENSION: u32 = 32768;
pub const MAX_TAPS: usize = 1_048_576;
#[derive(Clone, Copy, Debug)]
pub enum Axis {
    Horizontal,
    Vertical,
}
pub fn chroma_weights(
    filter: Filter,
    luma_len: u32,
    subsampling: u8,
    location: crate::ChromaLocation,
    axis: Axis,
) -> Result<Weights> {
    if luma_len == 0 || luma_len > MAX_DIMENSION {
        return Err(Error::Limit("chroma dimensions"));
    }
    if subsampling > 1 {
        return Err(Error::Unsupported {
            field: "subsampling",
            code: subsampling.into(),
        });
    }
    let n = luma_len.div_ceil(1u32 << subsampling);
    let offsets = location.offset([subsampling; 2])?;
    let siting = match axis {
        Axis::Horizontal => offsets[0],
        Axis::Vertical => offsets[1],
    };
    // Reconstruct on the complete lattice first. For odd luma dimensions, the
    // virtual last output is cropped, never squeezed into the visible extent.
    let virtual_len = n
        .checked_mul(1u32 << subsampling)
        .ok_or(Error::Limit("chroma extent"))?;
    let mut w = weights(
        filter,
        n,
        virtual_len,
        0.5 - 0.5 / f64::from(1u32 << subsampling) - siting / f64::from(1u32 << subsampling),
    )?;
    w.rows.truncate(luma_len as usize);
    Ok(w)
}
#[derive(Clone, Copy, Debug)]
pub struct Tap {
    pub index: u32,
    pub weight: f64,
}
#[derive(Clone, Debug)]
pub struct Row {
    pub taps: Vec<Tap>,
    pub central: [u32; 2],
}
#[derive(Clone, Debug)]
pub struct Weights {
    pub source_len: u32,
    pub rows: Vec<Row>,
    antiring_enabled: bool,
}
/// Kernel scale and radius in source samples of a separable resampling.
fn reach(filter: Filter, source_len: u32, target_len: u32) -> Result<(f64, f64)> {
    let scale = (source_len as f64 / target_len as f64).max(1.0);
    let support = match filter {
        Filter::Bilinear => 1.0,
        Filter::CatmullRom => 2.0,
        Filter::Lanczos3 => 3.0,
        Filter::PolarCubic => return Err(Error::Invalid("polar filter is not separable")),
    };
    Ok((scale, scale * support))
}
/// Most taps a row of [`weights`] holds, whatever its offset.
pub fn taps_bound(filter: Filter, source_len: u32, target_len: u32) -> Result<usize> {
    Ok((2.0 * reach(filter, source_len.max(1), target_len.max(1))?.1).ceil() as usize + 2)
}
/// Streams each row's normalized taps into `emit`, reusing one tap buffer across rows.
/// Returns `antiring_enabled`.
pub fn for_each_row(
    filter: Filter,
    source_len: u32,
    target_len: u32,
    offset: f64,
    mut emit: impl FnMut(&[Tap], [u32; 2]),
) -> Result<bool> {
    if source_len == 0 || target_len == 0 || !offset.is_finite() {
        return Err(Error::Invalid("dimensions/offset"));
    }
    if source_len > MAX_DIMENSION
        || target_len > MAX_DIMENSION
        || offset.abs() > MAX_DIMENSION as f64
    {
        return Err(Error::Limit("filter dimensions/offset"));
    }
    let (scale, radius) = reach(filter, source_len, target_len)?;
    let work = (2.0 * radius).ceil() as usize + 2;
    if work
        .checked_mul(target_len as usize)
        .is_none_or(|n| n > MAX_TAPS)
    {
        return Err(Error::Limit("filter work"));
    }
    let clamp = |x: i64| x.clamp(0, i64::from(source_len) - 1) as u32;
    let mut taps: Vec<Tap> = Vec::with_capacity(work);
    for out in 0..target_len {
        let center = (out as f64 + 0.5) * source_len as f64 / target_len as f64 - 0.5 + offset;
        taps.clear();
        let mut sum = 0.0;
        for k in (center - radius).ceil() as i64..=(center + radius).floor() as i64 {
            let w = kernel(filter, (k as f64 - center) / scale);
            if w == 0.0 {
                continue;
            }
            let index = clamp(k);
            if let Some(last) = taps.last_mut().filter(|t| t.index == index) {
                last.weight += w;
            } else {
                taps.push(Tap { index, weight: w });
            }
            sum += w;
        }
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("filter normalization"));
        }
        for tap in &mut taps {
            tap.weight /= sum;
        }
        emit(
            &taps,
            [clamp(center.floor() as i64), clamp(center.ceil() as i64)],
        );
    }
    Ok(target_len > source_len && filter != Filter::Bilinear)
}

/// Pixel-center coordinates: (out + .5) * source / target - .5 + offset.
/// Offset is in SOURCE sample units; crop and chroma siting must use that unit.
/// Clamp extension is folded into unique taps, including extreme reductions.
pub fn weights(filter: Filter, source_len: u32, target_len: u32, offset: f64) -> Result<Weights> {
    let mut rows = Vec::with_capacity(target_len as usize);
    let antiring_enabled =
        for_each_row(filter, source_len, target_len, offset, |taps, central| {
            rows.push(Row {
                taps: taps.to_vec(),
                central,
            });
        })?;
    Ok(Weights {
        source_len,
        rows,
        antiring_enabled,
    })
}
fn kernel(filter: Filter, x: f64) -> f64 {
    let x = x.abs();
    match filter {
        Filter::Bilinear => (1.0 - x).max(0.0),
        Filter::CatmullRom => {
            if x < 1.0 {
                1.5 * x * x * x - 2.5 * x * x + 1.0
            } else if x < 2.0 {
                -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
            } else {
                0.0
            }
        }
        Filter::Lanczos3 => {
            if x >= 3.0 {
                0.0
            } else if x < 1e-12 {
                1.0
            } else {
                let p = std::f64::consts::PI * x;
                (p.sin() / p) * ((p / 3.0).sin() / (p / 3.0))
            }
        }
        Filter::PolarCubic => unreachable!("rejected by weights"),
    }
}

/// Support radius of the polar kernel, in source samples.
pub const POLAR_RADIUS: f64 = 2.0;
/// Antiringing bounds come from the taps around the positive-lobe mean, each
/// faded by a smoothstep from full inside `ANTIRING_FULL` to nothing at
/// `ANTIRING_RADIUS`. Every term is continuous in the output position, so the
/// clamp range never jumps as a tap crosses a circle (a hard disc drew
/// straight seams in fine texture and wavy colour edges at large upscales).
pub const ANTIRING_FULL: f64 = 1.0;
/// Outer edge of the antiringing fade; taps past it never bound the clamp.
pub const ANTIRING_RADIUS: f64 = 1.5;
/// Fade of a tap at squared distance `s` into the antiringing bounds.
pub fn antiring_fade(s: f64) -> f64 {
    let t =
        ((ANTIRING_RADIUS - s.max(0.0).sqrt()) / (ANTIRING_RADIUS - ANTIRING_FULL)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
/// Intervals of the radial table, sampled uniformly in squared radius.
pub const POLAR_INTERVALS: usize = 1024;

/// Catmull-Rom (B=0, C=1/2) applied to the radial distance: round like EWA,
/// with the thin strokes of the separable Catmull-Rom instead of jinc's blur.
pub fn polar_cubic(r: f64) -> f64 {
    if r < 1.0 {
        (1.5 * r - 2.5) * r * r + 1.0
    } else if r < POLAR_RADIUS {
        ((-0.5 * r + 2.5) * r - 4.0) * r + 2.0
    } else {
        0.0
    }
}

/// The polar kernel as it is evaluated everywhere: a table of FP32 knots over
/// squared radius, interpolated linearly. The GPU reads the same knots.
#[derive(Clone, Debug, PartialEq)]
pub struct Polar {
    knots: Vec<f32>,
}
impl Default for Polar {
    fn default() -> Self {
        let r2 = POLAR_RADIUS * POLAR_RADIUS;
        let knots = (0..=POLAR_INTERVALS)
            .map(|i| polar_cubic((i as f64 * r2 / POLAR_INTERVALS as f64).sqrt()) as f32)
            .collect();
        Self { knots }
    }
}
impl Polar {
    pub fn knots(&self) -> &[f32] {
        &self.knots
    }
    /// Weight for squared distance `s` (source samples squared).
    pub fn weight(&self, s: f64) -> f64 {
        let r2 = POLAR_RADIUS * POLAR_RADIUS;
        if s.is_nan() || s >= r2 {
            return 0.0;
        }
        let u = s.max(0.0) * POLAR_INTERVALS as f64 / r2;
        let i = (u.floor() as usize).min(POLAR_INTERVALS - 1);
        let t = u - i as f64;
        let a = f64::from(self.knots[i]);
        let b = f64::from(self.knots[i + 1]);
        a + t * (b - a)
    }
    /// One output sample from a `width`x`height` plane (row-major), centered at
    /// `center` in source sample coordinates. Taps outside the plane clamp to
    /// its edge. Antiringing mixes toward a range around the mean of the
    /// positive-lobe taps, widened by each nearby tap's deviation times its
    /// `antiring_fade`, so an isolated sample stays round instead of taking a
    /// 2x2 square and the range moves continuously with `center`.
    pub fn sample(
        &self,
        source: &[f64],
        size: [u32; 2],
        center: [f64; 2],
        antiring: f64,
    ) -> Result<f64> {
        let [w, h] = size;
        if w == 0
            || h == 0
            || source.len() != w as usize * h as usize
            || !center.iter().all(|c| c.is_finite())
            || !antiring.is_finite()
            || !(0.0..=1.0).contains(&antiring)
        {
            return Err(Error::Invalid("polar sample"));
        }
        let at = |x: i64, y: i64| {
            let x = x.clamp(0, i64::from(w) - 1) as usize;
            let y = y.clamp(0, i64::from(h) - 1) as usize;
            source[y * w as usize + x]
        };
        let base = center.map(|c| c.floor() as i64);
        let frac = [center[0] - base[0] as f64, center[1] - base[1] as f64];
        let reference = at(base[0], base[1]);
        let mut sum = 0.0;
        let mut total = 0.0;
        let mut lobe_sum = 0.0;
        let mut lobe_total = 0.0;
        for j in 0..8 {
            let dy = (j - 3) as f64 - frac[1];
            for i in 0..8 {
                let dx = (i - 3) as f64 - frac[0];
                let s = dx * dx + dy * dy;
                let weight = self.weight(s);
                if weight == 0.0 {
                    continue;
                }
                let v = at(base[0] + i - 3, base[1] + j - 3);
                if weight > 0.0 {
                    lobe_sum += weight * (v - reference);
                    lobe_total += weight;
                }
                sum += weight * (v - reference);
                total += weight;
            }
        }
        if total.is_nan() || total.abs() <= 1e-12 || lobe_total.is_nan() || lobe_total <= 1e-12 {
            return Err(Error::Invalid("polar normalization"));
        }
        let result = reference + sum / total;
        // Within ANTIRING_RADIUS (< 2) of the center only offsets -1..=2 lie.
        let mean = reference + lobe_sum / lobe_total;
        let (mut below, mut above) = (0f64, 0f64);
        for j in 2..6 {
            let dy = (j - 3) as f64 - frac[1];
            for i in 2..6 {
                let dx = (i - 3) as f64 - frac[0];
                let fade = antiring_fade(dx * dx + dy * dy);
                let d = at(base[0] + i - 3, base[1] + j - 3) - mean;
                below = below.max(-d * fade);
                above = above.max(d * fade);
            }
        }
        Ok(result * (1.0 - antiring) + result.clamp(mean - below, mean + above) * antiring)
    }
}
/// Light domain upscaling runs in. Linear light rings hard next to black
/// (the negative lobe and clipped undershoot leave flat black blobs); the
/// player encodes SDR with gamma 1/2.4 and HDR with PQ, as mpv scales the
/// source signal with --sigmoid-upscaling=no.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Domain {
    Linear,
    /// Linear light normalized to `white`, clamped to [0, 1] and sigmoidized
    /// (center 0.75, slope 6.5: libplacebo's and mpv's defaults).
    Sigmoid {
        white: f64,
    },
    /// Sign-preserving PQ of absolute nits (keeps out-of-gamut negatives).
    Pq,
    /// Sign-preserving BT.1886 gamma (1/2.4) of linear light normalized to
    /// `white`, unclamped: mpv's `--sigmoid-upscaling=no` scales the decoded
    /// signal, so super-whites and out-of-gamut colours keep their hue.
    Gamma {
        white: f64,
    },
}
pub const SIGMOID_CENTER: f64 = 0.75;
pub const SIGMOID_SLOPE: f64 = 6.5;
/// `(offset, scale)` that make the logistic pass through (0,0) and (1,1).
pub fn sigmoid_constants() -> (f64, f64) {
    let offset = 1.0 / (1.0 + (SIGMOID_SLOPE * SIGMOID_CENTER).exp());
    let scale = 1.0 / (1.0 + (SIGMOID_SLOPE * (SIGMOID_CENTER - 1.0)).exp()) - offset;
    (offset, scale)
}
impl Domain {
    pub fn forward(self, v: f64) -> f64 {
        match self {
            Domain::Linear => v,
            Domain::Sigmoid { white } => {
                let (offset, scale) = sigmoid_constants();
                let x = (v / white).clamp(0.0, 1.0);
                SIGMOID_CENTER - (1.0 / (x * scale + offset) - 1.0).ln() / SIGMOID_SLOPE
            }
            Domain::Pq => crate::color::pq_encode_signal(v.abs()).copysign(v),
            Domain::Gamma { white } => (v / white).abs().powf(1.0 / 2.4).copysign(v),
        }
    }
    pub fn inverse(self, v: f64) -> f64 {
        match self {
            Domain::Linear => v,
            Domain::Sigmoid { white } => {
                let (offset, scale) = sigmoid_constants();
                let y = v.clamp(0.0, 1.0);
                white * (1.0 / (1.0 + (SIGMOID_SLOPE * (SIGMOID_CENTER - y)).exp()) - offset)
                    / scale
            }
            Domain::Pq => crate::color::pq_decode_signal(v.abs()).copysign(v),
            Domain::Gamma { white } => white * v.abs().powf(2.4).copysign(v),
        }
    }
}
/// Center of output sample `out` in source coordinates for a `source`->`target` resize.
pub fn polar_center(out: u32, source: u32, target: u32) -> f64 {
    (f64::from(out) + 0.5) * f64::from(source) / f64::from(target) - 0.5
}
impl Weights {
    /// Whether the CPU-approved policy permits antiringing for this table.
    pub fn antiring_enabled(&self) -> bool {
        self.antiring_enabled
    }
    /// Upscale-only clamp to two adjacent input samples, mixed by strength.
    /// Never clamp a widened reduction kernel to just its central samples.
    /// The separable GPU consumer must apply the same policy in each axis.
    pub fn sample(&self, row: usize, source: &[f64], antiring: f64) -> Result<f64> {
        if source.len() != self.source_len as usize
            || !antiring.is_finite()
            || !(0.0..=1.0).contains(&antiring)
        {
            return Err(Error::Invalid("samples/antiring"));
        }
        let row = self.rows.get(row).ok_or(Error::Invalid("row"))?;
        let get = |i: u32| {
            source
                .get(i as usize)
                .copied()
                .filter(|v| v.is_finite())
                .ok_or(Error::Invalid("sample/index"))
        };
        let mut result = 0.0;
        for tap in &row.taps {
            if !tap.weight.is_finite() {
                return Err(Error::Invalid("weight"));
            }
            result += get(tap.index)? * tap.weight;
        }
        if !result.is_finite() {
            return Err(Error::Invalid("filtered value"));
        }
        if !self.antiring_enabled {
            return Ok(result);
        }
        let a = get(row.central[0])?;
        let b = get(row.central[1])?;
        Ok(result * (1.0 - antiring) + result.clamp(a.min(b), a.max(b)) * antiring)
    }
}

/// Radius of `ewa_lanczossharp` in source samples: the third zero of jinc.
#[allow(clippy::excessive_precision)]
pub const EWA_LANCZOS_RADIUS: f64 = 3.2383154841662362;
/// First zero of jinc, the window's own radius (it falls to zero at the filter radius).
pub const JINC_FIRST_ZERO: f64 = 1.2196698912665045;
/// libplacebo's `ewa_lanczossharp` blur: the jinc argument is divided by it.
pub const EWA_LANCZOS_BLUR: f64 = 0.9812505644269356;
/// Antiringing strength libplacebo gives `ewa_lanczossharp`.
pub const EWA_LANCZOS_ANTIRING: f64 = 0.6;
/// Intervals of the radial table of the EWA kernel, uniform in squared radius.
pub const EWA_INTERVALS: usize = 2048;

/// Bessel function of the first kind, order one, by the trapezoid rule on
/// `J1(x) = 1/pi * integral_0^pi cos(t - x sin t) dt`. The integrand is periodic and
/// analytic, so 192 nodes are exact to machine precision for the arguments used here (< 25).
pub fn bessel_j1(x: f64) -> f64 {
    const N: usize = 192;
    let mut sum = 0.0;
    for i in 0..=N {
        let t = std::f64::consts::PI * i as f64 / N as f64;
        let w = if i == 0 || i == N { 0.5 } else { 1.0 };
        sum += w * (t - x * t.sin()).cos();
    }
    sum / N as f64
}
/// `2 J1(pi x) / (pi x)`, one at the origin.
pub fn jinc(x: f64) -> f64 {
    let p = std::f64::consts::PI * x.abs();
    if p < 1e-8 {
        1.0
    } else {
        2.0 * bessel_j1(p) / p
    }
}
/// libplacebo's `ewa_lanczossharp` kernel at radial distance `r`: the jinc at `r / blur`
/// times a jinc window that reaches its first zero at the radius (`window(r / radius)`).
pub fn ewa_lanczossharp(r: f64) -> f64 {
    let r = r.abs();
    if r >= EWA_LANCZOS_RADIUS {
        return 0.0;
    }
    jinc(r / EWA_LANCZOS_BLUR) * jinc(r / EWA_LANCZOS_RADIUS * JINC_FIRST_ZERO)
}

/// The EWA Lanczos-sharp kernel as a table of FP32 knots over squared radius, linearly
/// interpolated, like [`Polar`]. Its own type: [`Polar`] and its results are untouched.
#[derive(Clone, Debug, PartialEq)]
pub struct EwaLanczosSharp {
    knots: Vec<f32>,
}
impl Default for EwaLanczosSharp {
    fn default() -> Self {
        let r2 = EWA_LANCZOS_RADIUS * EWA_LANCZOS_RADIUS;
        let knots = (0..=EWA_INTERVALS)
            .map(|i| ewa_lanczossharp((i as f64 * r2 / EWA_INTERVALS as f64).sqrt()) as f32)
            .collect();
        Self { knots }
    }
}
impl EwaLanczosSharp {
    pub fn knots(&self) -> &[f32] {
        &self.knots
    }
    /// Weight for squared distance `s` (source samples squared).
    pub fn weight(&self, s: f64) -> f64 {
        let r2 = EWA_LANCZOS_RADIUS * EWA_LANCZOS_RADIUS;
        if s.is_nan() || s >= r2 {
            return 0.0;
        }
        let u = s.max(0.0) * EWA_INTERVALS as f64 / r2;
        let i = (u.floor() as usize).min(EWA_INTERVALS - 1);
        let t = u - i as f64;
        let a = f64::from(self.knots[i]);
        let b = f64::from(self.knots[i + 1]);
        a + t * (b - a)
    }
    /// One output sample, as [`Polar::sample`]: normalized EWA sum over the 8x8 window
    /// around `center`, clamped edges. Antiringing mixes toward a range around the mean of
    /// the main-lobe taps (distance under the blurred first zero, where the weight is
    /// positive), widened by the faded deviation of the taps within `ANTIRING_RADIUS`,
    /// so the range moves continuously with `center` and the second positive ring never
    /// counts as the lobe.
    pub fn sample(
        &self,
        source: &[f64],
        size: [u32; 2],
        center: [f64; 2],
        antiring: f64,
    ) -> Result<f64> {
        let [w, h] = size;
        if w == 0
            || h == 0
            || source.len() != w as usize * h as usize
            || !center.iter().all(|c| c.is_finite())
            || !antiring.is_finite()
            || !(0.0..=1.0).contains(&antiring)
        {
            return Err(Error::Invalid("ewa sample"));
        }
        let at = |x: i64, y: i64| {
            let x = x.clamp(0, i64::from(w) - 1) as usize;
            let y = y.clamp(0, i64::from(h) - 1) as usize;
            source[y * w as usize + x]
        };
        let lobe = JINC_FIRST_ZERO * EWA_LANCZOS_BLUR;
        let lobe2 = lobe * lobe;
        let base = center.map(|c| c.floor() as i64);
        let frac = [center[0] - base[0] as f64, center[1] - base[1] as f64];
        let reference = at(base[0], base[1]);
        let mut sum = 0.0;
        let mut total = 0.0;
        let mut lobe_sum = 0.0;
        let mut lobe_total = 0.0;
        for j in 0..8 {
            let dy = (j - 3) as f64 - frac[1];
            for i in 0..8 {
                let dx = (i - 3) as f64 - frac[0];
                let s = dx * dx + dy * dy;
                let weight = self.weight(s);
                if weight == 0.0 {
                    continue;
                }
                let v = at(base[0] + i - 3, base[1] + j - 3);
                if s < lobe2 && weight > 0.0 {
                    lobe_sum += weight * (v - reference);
                    lobe_total += weight;
                }
                sum += weight * (v - reference);
                total += weight;
            }
        }
        if total.is_nan() || total.abs() <= 1e-12 || lobe_total.is_nan() || lobe_total <= 1e-12 {
            return Err(Error::Invalid("ewa normalization"));
        }
        let result = reference + sum / total;
        let mean = reference + lobe_sum / lobe_total;
        let (mut below, mut above) = (0f64, 0f64);
        for j in 2..6 {
            let dy = (j - 3) as f64 - frac[1];
            for i in 2..6 {
                let dx = (i - 3) as f64 - frac[0];
                let fade = antiring_fade(dx * dx + dy * dy);
                let d = at(base[0] + i - 3, base[1] + j - 3) - mean;
                below = below.max(-d * fade);
                above = above.max(d * fade);
            }
        }
        Ok(result * (1.0 - antiring) + result.clamp(mean - below, mean + above) * antiring)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_each_row_matches_weights_bit_for_bit() {
        for filter in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
            for (src, dst) in [(64, 96), (1920, 1440), (33, 65)] {
                for offset in [-1.75, 0.0, 0.375, 2.5] {
                    let expected = weights(filter, src, dst, offset).unwrap();
                    let mut streamed = Vec::with_capacity(dst as usize);
                    let ar = for_each_row(filter, src, dst, offset, |taps, central| {
                        streamed.push((taps.to_vec(), central));
                    })
                    .unwrap();
                    assert_eq!(ar, expected.antiring_enabled);
                    assert_eq!(streamed.len(), expected.rows.len());
                    for (got, want) in streamed.iter().zip(&expected.rows) {
                        assert_eq!(got.1, want.central);
                        assert_eq!(got.0.len(), want.taps.len());
                        for (a, b) in got.0.iter().zip(&want.taps) {
                            assert_eq!(a.index, b.index);
                            assert_eq!(a.weight.to_bits(), b.weight.to_bits());
                        }
                    }
                }
            }
        }
    }
}
