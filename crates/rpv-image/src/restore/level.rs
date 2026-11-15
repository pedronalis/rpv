//! Per-picture compression, in 8-bit luma code units, independent of output depth.
#[path = "quant_tables.rs"]
mod tables;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
}

/// Slice/header quantization only; adaptive block deltas are not observable here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quantizer {
    pub codec: Codec,
    pub step: f64,
}
impl Quantizer {
    /// Signed SliceQPY (without QpBdOffset): the depth offset and conversion to
    /// 8-bit code units cancel. Keep negative QPs in high-bit-depth streams.
    pub fn h26x(codec: Codec, qp: i32) -> Self {
        let scale = match codec {
            Codec::H264 => [10., 11., 13., 14., 16., 18.][qp.rem_euclid(6) as usize] / 16.,
            _ => [40., 45., 51., 57., 64., 72.][qp.rem_euclid(6) as usize] / 64.,
        };
        Self {
            codec,
            step: scale * 2_f64.powi(qp.div_euclid(6)),
        }
    }
    /// AC tables are Q3 transform units; divide by eight and by the depth scale.
    pub fn indexed(codec: Codec, index: u8, depth: u8) -> Option<Self> {
        if !matches!(codec, Codec::Av1 | Codec::Vp9) {
            return None;
        }
        let row = match depth {
            8 => 0,
            10 => 1,
            12 => 2,
            _ => return None,
        };
        Some(Self {
            codec,
            step: f64::from(tables::AC_QLOOKUP[row][usize::from(index)])
                / f64::from(8_u32 << (depth - 8)),
        })
    }
}

// Measured by scripts/restauro-calibrate.py; source and results are documented
// in docs/solutions/restauro-nivel-de-compressao.md (2026-11-14).
const CALIBRATION: [[(f64, f64); 5]; 4] = [
    [
        // H264
        (2.500000000000, 0.631103015066),
        (6.500000000000, 1.404268279583),
        (16.000000000000, 3.487869759620),
        (40.000000000000, 6.672120490540),
        (104.000000000000, 7.213537454872),
    ],
    [
        // Hevc
        (2.500000000000, 0.752803162369),
        (6.375000000000, 1.789413048909),
        (16.000000000000, 4.223898864152),
        (40.000000000000, 6.723086886252),
        (102.000000000000, 7.252876609435),
    ],
    [
        // Av1
        (6.059895833333, 1.362410536903),
        (11.463541666667, 2.599604684713),
        (25.447916666667, 5.798672571198),
        (60.664062500000, 6.586284390440),
        (150.945312500000, 6.739595435117),
    ],
    [
        // Vp9
        (4.130208333333, 1.009415848847),
        (9.132812500000, 2.146868092608),
        (18.468750000000, 4.237000945362),
        (42.890625000000, 6.596142930721),
        (106.036458333333, 6.863244395006),
    ],
];

/// Expected luma RMSE, interpolated in the measured codec-specific curve.
/// This is an error proxy for the calibration source, not a content quality score.
pub fn expected_error(q: Quantizer) -> f64 {
    if !q.step.is_finite() || q.step <= 0.0 {
        return 0.0;
    }
    let row = &CALIBRATION[match q.codec {
        Codec::H264 => 0,
        Codec::Hevc => 1,
        Codec::Av1 => 2,
        Codec::Vp9 => 3,
    }];
    let mut previous = (0.0, 0.0);
    for &(step, error) in row {
        if q.step <= step {
            return previous.1 + (error - previous.1) * (q.step - previous.0) / (step - previous.0);
        }
        previous = (step, error);
    }
    previous.1
}

/// Eight-bit luma RMSE thresholds. All sampled remux frames are below LOW;
/// HIGH precedes the synthetic source's texture-loss plateau (about 6.7 codes).
pub const LOW: f64 = 2.5;
pub const HIGH: f64 = 6.0;
fn ramp(error: f64) -> f64 {
    ((error - LOW) / (HIGH - LOW)).clamp(0.0, 1.0)
}
pub fn force(q: Option<Quantizer>) -> f64 {
    q.map_or(0.0, |q| ramp(expected_error(q)))
}

/// EMA over 350 ms, eight strength steps, with a 0.035 Schmitt margin.
/// Re-preparing a retained picture never advances the EMA. A seek/open can
/// reset it with a nonpositive/invalid delta. Unknown pictures bypass; smoothing
/// before the ramp prevents low-QP intra pictures from toggling the bypass.
#[derive(Default)]
pub struct State {
    last: Option<(u64, Option<Quantizer>)>,
    smooth: f64,
    step: u8,
    initialized: bool,
}
impl State {
    pub fn strength(&self) -> f64 {
        f64::from(self.step) / 8.0
    }

    pub fn update(
        &mut self,
        picture: u64,
        quantizer: Option<Quantizer>,
        delta_seconds: f64,
    ) -> f64 {
        if self.last == Some((picture, quantizer)) {
            return self.strength();
        }
        self.last = Some((picture, quantizer));
        let error = quantizer.map_or(0.0, expected_error);
        if error == 0.0 {
            self.smooth = 0.0;
            self.step = 0;
            self.initialized = false;
        } else if !self.initialized || !delta_seconds.is_finite() || delta_seconds <= 0.0 {
            self.smooth = error;
            self.step = (ramp(error) * 8.0).round() as u8;
            self.initialized = true;
        } else {
            let alpha = 1.0 - (-delta_seconds.min(1.0) / 0.35).exp();
            self.smooth += alpha * (error - self.smooth);
            let target = ramp(self.smooth);
            if target == 0.0 {
                self.step = 0;
            }
            while self.step < 8 && target > (f64::from(self.step) + 0.5) / 8.0 + 0.035 {
                self.step += 1;
            }
            while self.step > 0 && target < (f64::from(self.step) - 0.5) / 8.0 - 0.035 {
                self.step -= 1;
            }
        }
        self.strength()
    }
}
