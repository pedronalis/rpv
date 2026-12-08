use crate::{ColorSpec, Error, OutputTransfer, Range, Result, Target};

/// Absolute-light reference settings; source HLG is a 1000-nit display by default.
#[derive(Clone, Copy, Debug)]
pub struct Reference {
    pub sdr_white_nits: f64,
    pub hlg_peak_nits: f64,
}
impl Default for Reference {
    fn default() -> Self {
        Self {
            sdr_white_nits: 203.0,
            hlg_peak_nits: 1000.0,
        }
    }
}

pub(crate) fn validate_transfer(code: u16) -> Result<()> {
    if matches!(code, 1 | 4 | 5 | 6 | 7 | 8 | 13 | 14 | 15 | 16 | 18) {
        Ok(())
    } else {
        Err(Error::Unsupported {
            field: "transfer",
            code,
        })
    }
}
pub(crate) fn validate_primaries(code: u16) -> Result<()> {
    if matches!(code, 1 | 4 | 5 | 6 | 7 | 8 | 9 | 11 | 12 | 22) {
        Ok(())
    } else {
        Err(Error::Unsupported {
            field: "primaries",
            code,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Transform {
    source: ColorSpec,
    target: Target,
    reference: Reference,
    gamut: [[f64; 3]; 3],
    source_luma: [f64; 3],
    target_luma: [f64; 3],
}
impl Transform {
    pub fn new(source: ColorSpec, target: Target) -> Result<Self> {
        Self::with_reference(source, target, Reference::default())
    }
    pub fn with_reference(source: ColorSpec, target: Target, reference: Reference) -> Result<Self> {
        target.validate()?;
        validate_transfer(source.transfer)?;
        validate_primaries(source.primaries)?;
        if let Some(location) = source.chroma_location {
            location.offset([1, 1])?;
        }
        if !matches!(source.matrix, 0 | 1 | 4 | 5 | 6 | 7 | 8 | 9 | 10) {
            return Err(Error::Unsupported {
                field: "matrix",
                code: source.matrix,
            });
        }
        if !(8..=16).contains(&source.bit_depth)
            || !reference.sdr_white_nits.is_finite()
            || reference.sdr_white_nits <= 0.0
            || reference.sdr_white_nits > 10000.0
            || !reference.hlg_peak_nits.is_finite()
            || !(400.0..=2000.0).contains(&reference.hlg_peak_nits)
        {
            return Err(Error::Invalid("reference"));
        }
        let src = rgb_to_xyz(source.primaries);
        let dst = rgb_to_xyz(target.primaries);
        Ok(Self {
            source,
            target,
            reference,
            gamut: multiply(inverse(dst), src),
            source_luma: if source.primaries == 9 {
                [0.2627, 0.6780, 0.0593]
            } else {
                src[1]
            },
            target_luma: if target.primaries == 9 {
                [0.2627, 0.6780, 0.0593]
            } else {
                dst[1]
            },
        })
    }
    pub fn source_spec(&self) -> ColorSpec {
        self.source
    }
    pub fn target(&self) -> Target {
        self.target
    }
    pub fn reference(&self) -> Reference {
        self.reference
    }
    pub fn gamut_matrix(&self) -> [[f64; 3]; 3] {
        self.gamut
    }
    pub fn luma_coefficients(&self) -> ([f64; 3], [f64; 3]) {
        (self.source_luma, self.target_luma)
    }
    /// Decode nonlinear source RGB to absolute linear RGB in target primaries.
    /// Values outside the signal domain are clipped at transfer boundaries only.
    pub fn decode_rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        if rgb.iter().any(|v| !v.is_finite()) {
            return [0.0; 3];
        }
        let linear = if self.source.transfer == 18 {
            hlg_decode(rgb, self.reference.hlg_peak_nits, self.source_luma)
        } else if self.source.transfer == 13 && self.source.matrix != 0 {
            rgb.map(|v| srgb_decode(v) * self.reference.sdr_white_nits)
        } else {
            rgb.map(|v| decode(v, self.source.transfer, self.reference.sdr_white_nits))
        };
        let result = apply(self.gamut, linear);
        if result.iter().any(|v| !v.is_finite()) {
            [0.0; 3]
        } else {
            result
        }
    }
    /// Encode absolute target-linear RGB. No gamut mapping is implicit.
    pub fn encode_rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        if rgb.iter().any(|v| !v.is_finite()) {
            return [0.0; 3];
        }
        match self.target.transfer {
            OutputTransfer::Bt1886 => {
                let lo = self.target.black_nits.powf(1.0 / 2.4);
                let span = self.target.peak_nits.powf(1.0 / 2.4) - lo;
                rgb.map(|v| ((v.max(0.0).powf(1.0 / 2.4) - lo) / span).clamp(0.0, 1.0))
            }
            OutputTransfer::H273(18) => hlg_encode(rgb, self.target.peak_nits, self.target_luma),
            OutputTransfer::H273(code) => rgb.map(|v| encode(v, code, self.target.peak_nits)),
        }
    }
    /// Integer code values, not normalized UNORM samples.
    pub fn ycbcr_to_rgb(&self, codes: [f64; 3]) -> [f64; 3] {
        if codes.iter().any(|v| !v.is_finite()) {
            return [0.0; 3];
        }
        let shift = (1u32 << (self.source.bit_depth - 8)) as f64;
        let max = ((1u32 << self.source.bit_depth) - 1) as f64;
        let full = self.source.range == Range::Full;
        if self.source.matrix == 0 {
            // Matrix 0 uses RGB channel order; planar GBR must be reordered by its producer.
            return codes.map(|v| {
                if full {
                    v / max
                } else {
                    (v - 16.0 * shift) / (219.0 * shift)
                }
            });
        }
        let y = if full {
            codes[0] / max
        } else {
            (codes[0] - 16.0 * shift) / (219.0 * shift)
        };
        let cb = (codes[1] - 128.0 * shift) / if full { max } else { 224.0 * shift };
        let cr = (codes[2] - 128.0 * shift) / if full { max } else { 224.0 * shift };
        if self.source.matrix == 8 {
            let tmp = y - cb;
            return [tmp + cr, y + cb, tmp - cr];
        }
        if self.source.matrix == 10 {
            let b = y + if cb <= 0.0 { 1.9404 } else { 1.5816 } * cb;
            let r = y + if cr <= 0.0 { 1.7184 } else { 0.9936 } * cr;
            let g_lin =
                (bt2020_oetf_inv(y) - 0.2627 * bt2020_oetf_inv(r) - 0.0593 * bt2020_oetf_inv(b))
                    / 0.6780;
            return [r, bt2020_oetf(g_lin), b];
        }
        let (kr, kb) = match self.source.matrix {
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            9 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        [
            y + 2.0 * (1.0 - kr) * cr,
            y - 2.0 * (kb * (1.0 - kb) * cb + kr * (1.0 - kr) * cr) / (1.0 - kr - kb),
            y + 2.0 * (1.0 - kb) * cb,
        ]
    }
}

pub fn pq_decode(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let p = v.clamp(0.0, 1.0).powf(32.0 / 2523.0);
    10000.0
        * ((p - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p))
            .powf(16384.0 / 2610.0)
}
/// PQ EOTF of a decoded source signal. Above 1 it extends the curve, as
/// libplacebo does, so a super-white channel keeps its share of the hue; the
/// signal is capped below the curve's pole (~1.98).
pub fn pq_decode_signal(v: f64) -> f64 {
    if !v.is_finite() || v <= 1.0 {
        return pq_decode(v);
    }
    let p = v.min(PQ_SIGNAL_MAX).powf(32.0 / 2523.0);
    10000.0 * ((p - 3424.0 / 4096.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p)).powf(16384.0 / 2610.0)
}
/// PQ inverse EOTF without the 10000-nit ceiling (libplacebo's IPT and
/// linearize steps clamp only at zero), the inverse of `pq_decode_signal`.
pub fn pq_encode_signal(nits: f64) -> f64 {
    if !nits.is_finite() || nits <= 10000.0 {
        return pq_encode(nits);
    }
    let p = (nits / 10000.0).powf(2610.0 / 16384.0);
    ((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p)).powf(2523.0 / 32.0)
}
/// Largest PQ source signal decoded (the extended curve's pole is ~1.98).
pub const PQ_SIGNAL_MAX: f64 = 1.9;
pub fn pq_encode(nits: f64) -> f64 {
    if !nits.is_finite() {
        return 0.0;
    }
    let p = (nits.clamp(0.0, 10000.0) / 10000.0).powf(2610.0 / 16384.0);
    ((3424.0 / 4096.0 + 2413.0 / 128.0 * p) / (1.0 + 2392.0 / 128.0 * p)).powf(2523.0 / 32.0)
}
fn decode(v: f64, code: u16, white: f64) -> f64 {
    // Power curves, linear and PQ keep super-whites, as libplacebo's
    // pl_shader_linearize clamps only at zero; sRGB stays in [0, 1].
    let v = if matches!(code, 1 | 4 | 5 | 6 | 7 | 8 | 14 | 15 | 16) {
        v.max(0.0)
    } else {
        v.clamp(0.0, 1.0)
    };
    if code == 16 {
        return pq_decode_signal(v);
    }
    white
        * match code {
            // BT.709/601/2020 and SMPTE 240M signals are display-referred: BT.1886
            // EOTF with zero black (as libplacebo/mpv), never the inverse camera OETF.
            1 | 6 | 7 | 14 | 15 => v.powf(2.4),
            4 => v.powf(2.2),
            5 => v.powf(2.8),
            8 => v,
            13 => srgb_decode(v),
            _ => unreachable!(),
        }
}
fn encode(nits: f64, code: u16, white: f64) -> f64 {
    if code == 16 {
        return pq_encode(nits);
    }
    let v = (nits / white).clamp(0.0, 1.0);
    match code {
        1 | 6 | 7 | 14 | 15 => v.powf(1.0 / 2.4),
        4 => v.powf(1.0 / 2.2),
        5 => v.powf(1.0 / 2.8),
        8 => v,
        13 => {
            if v <= 0.0030412825601275183 {
                12.92 * v
            } else {
                1.0550107189475866 * v.powf(1.0 / 2.4) - 0.0550107189475866
            }
        }
        _ => unreachable!(),
    }
}
fn srgb_decode(v: f64) -> f64 {
    let a = 1.0550107189475866;
    v.signum()
        * if v.abs() <= 12.92 * 0.0030412825601275183 {
            v.abs() / 12.92
        } else {
            ((v.abs() + a - 1.0) / a).powf(2.4)
        }
}
fn hlg_gamma(peak: f64) -> f64 {
    1.2 + 0.42 * (peak / 1000.0).log10()
}
fn hlg_decode(rgb: [f64; 3], peak: f64, luma: [f64; 3]) -> [f64; 3] {
    let scene = rgb.map(|v| {
        // Super-whites continue the OETF^-1 (libplacebo clamps only at 0).
        let v = v.max(0.0);
        if v <= 0.5 {
            v * v / 3.0
        } else {
            (((v - 0.55991073) / 0.17883277).exp() + 0.28466892) / 12.0
        }
    });
    let y = dot(scene, luma);
    if y <= 0.0 {
        return [0.0; 3];
    }
    scene.map(|v| peak * y.powf(hlg_gamma(peak) - 1.0) * v)
}
fn hlg_encode(rgb: [f64; 3], peak: f64, luma: [f64; 3]) -> [f64; 3] {
    let display = rgb.map(|v| (v / peak).clamp(0.0, 1.0));
    let y = dot(display, luma);
    if y <= 0.0 {
        return [0.0; 3];
    }
    let factor = y.powf((1.0 - hlg_gamma(peak)) / hlg_gamma(peak));
    display.map(|v| {
        let e = v * factor;
        (if e <= 1.0 / 12.0 {
            (3.0 * e).sqrt()
        } else {
            0.17883277 * (12.0 * e - 0.28466892).ln() + 0.55991073
        })
        .clamp(0.0, 1.0)
    })
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}
pub fn apply(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|r| dot(r, v))
}
pub(crate) fn multiply(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    a.map(|r| std::array::from_fn(|j| (0..3).map(|k| r[k] * b[k][j]).sum()))
}
pub fn inverse(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut a = [[0.0; 6]; 3];
    for i in 0..3 {
        a[i][..3].copy_from_slice(&m[i]);
        a[i][i + 3] = 1.0;
    }
    for k in 0..3 {
        let p = (k..3)
            .max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))
            .unwrap();
        a.swap(k, p);
        let d = a[k][k];
        for x in &mut a[k] {
            *x /= d;
        }
        for i in 0..3 {
            if i != k {
                let d = a[i][k];
                let pivot = a[k];
                for (x, y) in a[i].iter_mut().zip(pivot) {
                    *x -= d * y;
                }
            }
        }
    }
    a.map(|r| [r[3], r[4], r[5]])
}
fn bt2020_oetf(e: f64) -> f64 {
    const ALPHA: f64 = 1.09929682680944;
    const BETA: f64 = 0.018053968510807;
    if e < BETA {
        4.5 * e
    } else {
        ALPHA * e.powf(0.45) - (ALPHA - 1.0)
    }
}
fn bt2020_oetf_inv(ep: f64) -> f64 {
    const ALPHA: f64 = 1.09929682680944;
    const BETA: f64 = 0.018053968510807;
    if ep < 4.5 * BETA {
        ep / 4.5
    } else {
        ((ep + (ALPHA - 1.0)) / ALPHA).powf(1.0 / 0.45)
    }
}
pub(crate) fn rgb_to_xyz(code: u16) -> [[f64; 3]; 3] {
    const D65: [f64; 2] = [0.3127, 0.329];
    const ILL_C: [f64; 2] = [0.310, 0.316];
    const DCI_WHITE: [f64; 2] = [0.314, 0.351];
    const BRADFORD: [[f64; 3]; 3] = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let (xy, white) = match code {
        1 => ([[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]], D65),
        4 => ([[0.670, 0.330], [0.210, 0.710], [0.140, 0.080]], ILL_C),
        5 => ([[0.640, 0.330], [0.290, 0.600], [0.150, 0.060]], D65),
        6 | 7 => ([[0.630, 0.340], [0.310, 0.595], [0.155, 0.070]], D65),
        8 => ([[0.681, 0.319], [0.243, 0.692], [0.145, 0.049]], ILL_C),
        9 => ([[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]], D65),
        11 => ([[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]], DCI_WHITE),
        12 => ([[0.680, 0.320], [0.265, 0.690], [0.150, 0.060]], D65),
        22 => ([[0.630, 0.340], [0.295, 0.605], [0.155, 0.077]], D65),
        _ => unreachable!(),
    };
    let m = std::array::from_fn(|i| {
        std::array::from_fn(|j| match i {
            0 => xy[j][0] / xy[j][1],
            1 => 1.0,
            _ => (1.0 - xy[j][0] - xy[j][1]) / xy[j][1],
        })
    });
    let white_xyz = |w: [f64; 2]| [w[0] / w[1], 1.0, (1.0 - w[0] - w[1]) / w[1]];
    let src_white = white_xyz(white);
    let s = apply(inverse(m), src_white);
    let raw = m.map(|r| std::array::from_fn(|j| r[j] * s[j]));
    if white == D65 {
        return raw;
    }
    let cone_src = apply(BRADFORD, src_white);
    let cone_dst = apply(BRADFORD, white_xyz(D65));
    let scale = [
        [cone_dst[0] / cone_src[0], 0.0, 0.0],
        [0.0, cone_dst[1] / cone_src[1], 0.0],
        [0.0, 0.0, cone_dst[2] / cone_src[2]],
    ];
    let adapt = multiply(inverse(BRADFORD), multiply(scale, BRADFORD));
    multiply(adapt, raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Container,
    Bitstream,
    Decoder,
    Preset,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tagged<T> {
    pub value: T,
    pub origin: Origin,
}
/// Integer units from ST 2086: xy / 50000, both luminances / 10000 nit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MasteringDisplay {
    pub primaries: Option<[[u16; 2]; 3]>,
    pub white: Option<[u16; 2]>,
    pub max_luminance: Option<u32>,
    pub min_luminance: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentLight {
    pub max_cll: Option<u16>,
    pub max_fall: Option<u16>,
}
/// Additive transport contract. No producer is migrated until its transport tests pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameMetadata {
    pub color: Tagged<ColorSpec>,
    pub presence: crate::metadata::ColorPresence,
    pub mastering: Option<Tagged<MasteringDisplay>>,
    pub light: Option<Tagged<ContentLight>>,
}
