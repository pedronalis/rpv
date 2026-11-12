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
/// libplacebo's IPT intensity space for one RGB gamut: HPE LMS with 4%
/// crosstalk (D65), PQ-encoded per cone, mixed by the Ebner-Fairchild matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ipt {
    pub rgb_to_lms: [[f64; 3]; 3],
    pub lms_to_rgb: [[f64; 3]; 3],
}
/// Ebner & Fairchild (1998), PQ-encoded LMS to IPT.
pub const LMS_TO_IPT: [[f64; 3]; 3] = [
    [0.4000, 0.4000, 0.2000],
    [4.4550, -4.8510, 0.3960],
    [0.8056, 0.3572, -1.1628],
];
impl Ipt {
    /// `primaries` is the H.273 code of the linear RGB the tone stage sees.
    pub fn new(primaries: u16) -> Result<Self> {
        crate::color::validate_primaries(primaries)?;
        const HPE: [[f64; 3]; 3] = [
            [0.40024, 0.70760, -0.08081],
            [-0.22630, 1.16532, 0.04570],
            [0.0, 0.0, 0.91822],
        ];
        let c = 0.04;
        let crosstalk = [
            [1.0 - 2.0 * c, c, c],
            [c, 1.0 - 2.0 * c, c],
            [c, c, 1.0 - 2.0 * c],
        ];
        let rgb_to_lms = crate::color::multiply(
            crate::color::multiply(crosstalk, HPE),
            crate::color::rgb_to_xyz(primaries),
        );
        Ok(Self {
            rgb_to_lms,
            lms_to_rgb: crate::color::inverse(rgb_to_lms),
        })
    }
    pub fn ipt_to_lms() -> [[f64; 3]; 3] {
        crate::color::inverse(LMS_TO_IPT)
    }
}
/// Chroma gain after the intensity moves from `from` to `to` (libplacebo's
/// hull rule): never raise saturation, desaturate as the gamut volume shrinks.
pub fn hull_gain(from: f64, to: f64) -> f64 {
    let hull = |x: f64| ((x - 6.0) * x + 9.0) * x;
    (from / to).min(hull(to) / hull(from))
}
impl Curve {
    /// Whether the curve is the identity on [0, source] (nothing to map).
    pub fn is_identity(&self) -> bool {
        self.target.black_nits == 0.0 && self.source.min(self.target.peak_nits) == self.source
    }
    /// Tone-map the IPT intensity (PQ of LMS) and scale chroma by the hull
    /// gain. Linear RGB in, linear RGB out, clamped to [black, white].
    pub fn map_ipt(&self, rgb: [f64; 3], ipt: &Ipt) -> [f64; 3] {
        let black = self.target.black_nits;
        let white = self.source.min(self.target.peak_nits);
        if rgb.iter().any(|v| !v.is_finite()) {
            return [black; 3];
        }
        if self.is_identity() {
            return rgb.map(|v| v.clamp(black, white));
        }
        // Super-white cones stay above 10000 nits, as libplacebo's IPT.
        let lms = crate::color::apply(ipt.rgb_to_lms, rgb).map(crate::color::pq_encode_signal);
        let [i0, p, t] = crate::color::apply(LMS_TO_IPT, lms);
        if i0 <= 0.0 {
            return [black; 3];
        }
        let i1 = pq_encode(self.map_nits(pq_decode(i0)));
        if i1 <= 0.0 {
            return [black; 3];
        }
        let k = hull_gain(i0, i1);
        let lms = crate::color::apply(Ipt::ipt_to_lms(), [i1, p * k, t * k])
            .map(crate::color::pq_decode_signal);
        crate::color::apply(ipt.lms_to_rgb, lms).map(|v| v.clamp(black, white))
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
