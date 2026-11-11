use crate::{
    Error, Result, Target, ToneMap,
    color::{pq_decode, pq_encode},
};
#[derive(Clone, Debug)]
pub struct Curve {
    map: ToneMap,
    source: f64,
    target: Target,
    knots: [f64; 3],
    values: [f64; 3],
    slopes: [f64; 3],
}
impl Curve {
    pub fn new(map: ToneMap, source_peak_nits: f64, target: Target) -> Result<Self> {
        target.validate()?;
        if !source_peak_nits.is_finite()
            || source_peak_nits < 0.001
            || source_peak_nits <= target.black_nits
            || source_peak_nits > 10000.0
            || target.peak_nits < 0.001
        {
            return Err(Error::Invalid("source/target peak"));
        }
        // BT.2390-8 section5.4.1 specifies the practical display domain down
        // to100nit white/up to0.1nit black. Do not extrapolate that proposal.
        if map == ToneMap::Bt2390 && (target.peak_nits < 100.0 || target.black_nits > 0.1) {
            return Err(Error::Invalid("BT.2390 practical domain"));
        }
        let white = source_peak_nits.min(target.peak_nits);
        let knots = [0.0, 0.75 * white, source_peak_nits];
        let values = [
            target.black_nits,
            target.black_nits + 0.75 * (white - target.black_nits),
            white,
        ];
        let h = [knots[1], knots[2] - knots[1]];
        let d = [
            (values[1] - values[0]) / h[0],
            (values[2] - values[1]) / h[1],
        ];
        let mid = (3.0 * (h[0] + h[1])) / ((2.0 * h[1] + h[0]) / d[0] + (h[1] + 2.0 * h[0]) / d[1]);
        let slopes = [
            endpoint(h[0], h[1], d[0], d[1]),
            mid,
            endpoint(h[1], h[0], d[1], d[0]),
        ];
        Ok(Self {
            map,
            source: source_peak_nits,
            target,
            knots,
            values,
            slopes,
        })
    }
    pub fn mapping(&self) -> ToneMap {
        self.map
    }
    pub fn source_peak_nits(&self) -> f64 {
        self.source
    }
    pub fn target(&self) -> Target {
        self.target
    }
    /// PCHIP knots, values and derivatives, generated once by the CPU.
    pub fn spline_nodes(&self) -> ([f64; 3], [f64; 3], [f64; 3]) {
        (self.knots, self.values, self.slopes)
    }
    /// An absent peak uses the explicit preset; malformed metadata is an error.
    pub fn from_hint(map: ToneMap, hint: Option<f64>, preset: f64, target: Target) -> Result<Self> {
        Self::new(map, hint.unwrap_or(preset), target)
    }
    pub fn map_nits(&self, nits: f64) -> f64 {
        if !nits.is_finite() || nits <= 0.0 {
            return self.target.black_nits;
        }
        let white = self.source.min(self.target.peak_nits);
        if nits >= self.source {
            return white;
        }
        let result = match self.map {
            ToneMap::Bt2390 => {
                let lo = pq_encode(0.0);
                let span = pq_encode(self.source) - lo;
                let min = (pq_encode(self.target.black_nits) - lo) / span;
                let max = (pq_encode(white) - lo) / span;
                let x = (pq_encode(nits) - lo) / span;
                let knee = 1.5 * max - 0.5;
                let y = if x < knee || knee >= 1.0 {
                    x
                } else {
                    let t = (x - knee) / (1.0 - knee);
                    hermite(knee, max, 1.0 - knee, 0.0, t)
                };
                // Normative p=4 in the practical domain. A very dark measured
                // source can put black above25% of normalized PQ; cap p then
                // to keep derivative1-min*p nonnegative, continuously.
                let power = if min > 0.0 {
                    4.0_f64.min(1.0 / min)
                } else {
                    4.0
                };
                pq_decode(lo + (y + min * (1.0 - y).powf(power)) * span)
            }
            ToneMap::Spline => {
                let i = usize::from(nits > self.knots[1]);
                let width = self.knots[i + 1] - self.knots[i];
                hermite(
                    self.values[i],
                    self.values[i + 1],
                    width * self.slopes[i],
                    width * self.slopes[i + 1],
                    (nits - self.knots[i]) / width,
                )
            }
        };
        result.clamp(self.target.black_nits, white)
    }
}
/// Distance from the neutral axis relative to the gamut boundary at constant
/// luminance: 0 is gray, 1 puts the lowest channel exactly at zero, above 1
/// is outside the target gamut. None for non-positive luminance.
pub fn saturation(rgb: [f64; 3], luma: [f64; 3]) -> Option<f64> {
    let y = rgb[0] * luma[0] + rgb[1] * luma[1] + rgb[2] * luma[2];
    if y.is_nan() || y <= 0.0 {
        return None;
    }
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    Some((y - low) / y)
}
/// Soft, hue-preserving gamut compression (the parametric curve of the ACES
/// reference gamut compression, applied to one saturation measure instead of
/// per-channel distances). Colors are moved toward gray of equal luminance;
/// saturation below the threshold is untouched and `limit` lands on the boundary.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Perceptual {
    pub threshold: f64,
    pub limit: f64,
    pub power: f64,
    pub scale: f64,
}
impl Perceptual {
    pub const POWER: f64 = 1.2;
    /// None when the source gamut already fits (nothing to compress).
    pub fn new(limit: f64) -> Option<Self> {
        if !limit.is_finite() || limit < 1.0005 {
            return None;
        }
        // Protect 80% of the gamut; a nearly contained source protects more.
        let threshold = (2.0 - limit).clamp(0.8, 0.999);
        let power = Self::POWER;
        let scale = (limit - threshold)
            / (((limit - threshold) / (1.0 - threshold)).powf(power) - 1.0).powf(1.0 / power);
        Some(Self {
            threshold,
            limit,
            power,
            scale,
        })
    }
    pub fn compress_saturation(&self, s: f64) -> f64 {
        if s <= self.threshold {
            return s;
        }
        let d = (s - self.threshold) / self.scale;
        self.threshold + self.scale * d / (1.0 + d.powf(self.power)).powf(1.0 / self.power)
    }
    pub fn apply(&self, rgb: [f64; 3], luma: [f64; 3]) -> [f64; 3] {
        let Some(s) = saturation(rgb, luma) else {
            return rgb;
        };
        if s <= self.threshold {
            return rgb;
        }
        let y = rgb[0] * luma[0] + rgb[1] * luma[1] + rgb[2] * luma[2];
        let k = self.compress_saturation(s) / s;
        rgb.map(|c| y + (c - y) * k)
    }
}
impl Curve {
    /// Tone-map luminance and keep channel ratios above target black, after an
    /// optional perceptual gamut compression. Result is clamped to [black, white].
    pub fn map_luminance(
        &self,
        rgb: [f64; 3],
        luma: [f64; 3],
        gamut: Option<Perceptual>,
    ) -> [f64; 3] {
        let black = self.target.black_nits;
        let white = self.source.min(self.target.peak_nits);
        let rgb = gamut.map_or(rgb, |g| g.apply(rgb, luma));
        let y = rgb[0] * luma[0] + rgb[1] * luma[1] + rgb[2] * luma[2];
        if y.is_nan() || y <= 0.0 || rgb.iter().any(|v| !v.is_finite()) {
            return [black; 3];
        }
        let k = (self.map_nits(y) - black) / y;
        rgb.map(|c| (black + c * k).clamp(black, white))
    }
}
fn endpoint(h0: f64, h1: f64, d0: f64, d1: f64) -> f64 {
    let m = ((2.0 * h0 + h1) * d0 - h0 * d1) / (h0 + h1);
    m.clamp(0.0, 3.0 * d0)
}
fn hermite(a: f64, b: f64, ma: f64, mb: f64, t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    (2.0 * t3 - 3.0 * t2 + 1.0) * a
        + (t3 - 2.0 * t2 + t) * ma
        + (-2.0 * t3 + 3.0 * t2) * b
        + (t3 - t2) * mb
}

#[derive(Clone, Copy, Debug)]
pub struct PeakConfig {
    pub bins: usize,
    pub percentile: f64,
    pub rise_seconds: f64,
    pub fall_seconds: f64,
    pub scene_cut_ratio: f64,
}
impl Default for PeakConfig {
    fn default() -> Self {
        Self {
            bins: 256,
            percentile: 0.998,
            rise_seconds: 0.2,
            fall_seconds: 1.0,
            scene_cut_ratio: 4.0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peak {
    pub nits: f64,
    pub measured_nits: f64,
    pub reset: bool,
}
#[derive(Clone, Debug)]
pub struct PeakState {
    config: PeakConfig,
    last: Option<(i64, Peak)>,
}
impl PeakState {
    pub fn new(config: PeakConfig) -> Result<Self> {
        if !(2..=4096).contains(&config.bins)
            || !config.percentile.is_finite()
            || !(0.5..=1.0).contains(&config.percentile)
            || !config.rise_seconds.is_finite()
            || !(0.001..=60.0).contains(&config.rise_seconds)
            || !config.fall_seconds.is_finite()
            || !(0.001..=60.0).contains(&config.fall_seconds)
            || !config.scene_cut_ratio.is_finite()
            || !(1.01..=64.0).contains(&config.scene_cut_ratio)
        {
            return Err(Error::Invalid("peak config"));
        }
        Ok(Self { config, last: None })
    }
    /// Histogram bins are UNORM PQ luminance, not nonlinear RGB channel maxima.
    /// Bin upper edges prevent underestimating the selected percentile.
    pub fn update(&mut self, histogram: &[u32], pts_ns: i64, discontinuity: bool) -> Result<Peak> {
        if histogram.len() != self.config.bins {
            return Err(Error::Invalid("histogram bins"));
        }
        let total: u64 = histogram.iter().map(|&v| u64::from(v)).sum();
        if total == 0 || total > 268_435_456 {
            return Err(Error::Limit("histogram pixels"));
        }
        if !discontinuity
            && let Some((last, peak)) = self.last
            && pts_ns == last
        {
            return Ok(peak);
        }
        let rank = (total as f64 * self.config.percentile).ceil() as u64;
        let mut count = 0;
        let index = histogram
            .iter()
            .position(|&n| {
                count += u64::from(n);
                count >= rank
            })
            .ok_or(Error::Invalid("histogram percentile"))?;
        let measured = pq_decode((index + 1) as f64 / self.config.bins as f64).clamp(1.0, 10000.0);
        let mut peak = Peak {
            nits: measured,
            measured_nits: measured,
            reset: true,
        };
        if !discontinuity
            && let Some((last, previous)) = self.last
            && pts_ns > last
        {
            let ratio = (measured / previous.measured_nits).max(previous.measured_nits / measured);
            if ratio < self.config.scene_cut_ratio {
                let dt = ((i128::from(pts_ns) - i128::from(last)) as f64) / 1e9;
                let tau = if measured > previous.nits {
                    self.config.rise_seconds
                } else {
                    self.config.fall_seconds
                };
                peak.nits = measured + (previous.nits - measured) * (-dt / tau).exp();
                peak.reset = false;
            }
        }
        self.last = Some((pts_ns, peak));
        Ok(peak)
    }
}
