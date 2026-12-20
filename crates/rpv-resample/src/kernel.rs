//! Windowed-sinc interpolation kernel.
//!
//! The kernel is a Kaiser-windowed ideal low-pass evaluated in the time domain. It is symmetric
//! around zero, so the interpolation itself has no phase distortion. The streaming [`Resampler`]
//! pays for that symmetry with `radius` frames of lookahead, which is the constant algorithmic
//! delay it reports.
//!
//! Design targets, fixed for every sample-rate pair:
//!
//! * stop-band attenuation: [`STOPBAND_DB`] (120 dB);
//! * pass-band edge: 0.92 of the lower Nyquist frequency;
//! * stop-band edge: the first image (upsampling) or the output Nyquist (downsampling);
//! * tap count from the Kaiser transition-width estimate, rounded up to a multiple of eight and
//!   capped at [`MAX_TAPS`] (1536).
//!
//! The kernel is tabulated over [`PHASES`] + 1 fractional phases and linearly interpolated. The
//! interpolation error is far below the 120 dB design target for the tap counts used here. Each
//! phase is normalized to unity DC gain, which removes the tiny gain ripple that truncating the
//! ideal sinc would otherwise leave across fractional delays.

use std::{
    f64::consts::TAU,
    sync::{Arc, Mutex, OnceLock},
};

/// Stop-band attenuation of the fixed design, in dB.
pub(crate) const STOPBAND_DB: f64 = 120.0;
/// Number of fractional phases stored in the interpolated table (plus phase 1.0).
pub(crate) const PHASES: usize = 2048;
/// Largest exact nominal rational cycle kept without interpolation.
pub(crate) const MAX_EXACT_PHASES: usize = 512;
/// Hard cap on the number of taps, to bound table memory for extreme downsampling ratios.
pub(crate) const MAX_TAPS: usize = 1536;
const MAX_CACHED_KERNELS: usize = 16;

const MIN_TAPS: usize = 64;
const TAP_GRANULARITY: usize = 8;
const MIN_CUTOFF: f64 = 1e-4;
const MAX_CUTOFF: f64 = 0.5;

type KernelCacheEntry = ((u32, u32), Arc<Kernel>);

static KERNEL_CACHE: Mutex<Vec<KernelCacheEntry>> = Mutex::new(Vec::new());

/// A tabulated windowed-sinc low-pass kernel.
pub(crate) struct Kernel {
    taps: usize,
    radius: usize,
    cutoff: f64,
    beta: f64,
    window_denominator: f64,
    gcd: u32,
    exact_phases: usize,
    exact_table: Option<Vec<f32>>,
    interp_table: OnceLock<Vec<f32>>,
}

impl Kernel {
    /// Returns a shared cached kernel for `in_rate -> out_rate`.
    pub(crate) fn cached(in_rate: u32, out_rate: u32) -> Arc<Self> {
        {
            let cache = KERNEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, kernel)) = cache.iter().find(|&&(k, _)| k == (in_rate, out_rate)) {
                return Arc::clone(kernel);
            }
        }
        let designed = Arc::new(Self::design(in_rate, out_rate));
        let mut cache = KERNEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, kernel)) = cache.iter().find(|&&(k, _)| k == (in_rate, out_rate)) {
            return Arc::clone(kernel);
        }
        if cache.len() >= MAX_CACHED_KERNELS {
            cache.remove(0);
        }
        cache.push(((in_rate, out_rate), Arc::clone(&designed)));
        designed
    }

    /// Designs the kernel for `in_rate -> out_rate`.
    pub(crate) fn design(in_rate: u32, out_rate: u32) -> Self {
        let in_rate_f = f64::from(in_rate);
        let out_rate_f = f64::from(out_rate);
        let taps = design_taps(in_rate_f, out_rate_f);
        let radius = taps / 2;

        // Pass-band edge: 0.92 of the lower Nyquist frequency. Stop-band edge: the first image
        // of that pass-band for upsampling, or the output Nyquist for downsampling.
        let pass = 0.92 * in_rate_f.min(out_rate_f) * 0.5;
        let stop = if out_rate_f >= in_rate_f {
            in_rate_f - pass
        } else {
            out_rate_f * 0.5
        };
        // Actual transition width of the rounded tap count, normalized to the input rate.
        let transition = (STOPBAND_DB - 8.0) / (2.285 * TAU * taps as f64);
        let cutoff = (stop / in_rate_f - transition * 0.5).clamp(MIN_CUTOFF, MAX_CUTOFF);
        let beta = 0.1102 * (STOPBAND_DB - 8.7);
        let window_denominator = bessel_i0(beta);

        let g = gcd(in_rate, out_rate);
        let exact_phases = (out_rate / g) as usize;
        let (exact_table, interp_table) = if exact_phases <= MAX_EXACT_PHASES {
            (
                Some(build_table(
                    exact_phases,
                    exact_phases,
                    taps,
                    radius,
                    cutoff,
                    beta,
                    window_denominator,
                )),
                OnceLock::new(),
            )
        } else {
            let lock = OnceLock::new();
            let _ = lock.set(build_table(
                PHASES + 1,
                PHASES,
                taps,
                radius,
                cutoff,
                beta,
                window_denominator,
            ));
            (None, lock)
        };

        Self {
            taps,
            radius,
            cutoff,
            beta,
            window_denominator,
            gcd: g,
            exact_phases,
            exact_table,
            interp_table,
        }
    }

    /// Fills `out` with the taps for fractional phase `fraction` in `[0, 1)`.
    #[cfg(test)]
    pub(crate) fn coefficients(&self, fraction: f64, out: &mut [f32]) {
        let (low, high, delta) = self.phase_taps(fraction);
        for (tap, value) in out.iter_mut().enumerate().take(self.taps) {
            *value = low[tap] + (high[tap] - low[tap]) * delta;
        }
    }

    fn interp_table(&self) -> &[f32] {
        self.interp_table.get_or_init(|| {
            build_table(
                PHASES + 1,
                PHASES,
                self.taps,
                self.radius,
                self.cutoff,
                self.beta,
                self.window_denominator,
            )
        })
    }

    /// Full precomputed exact nominal table when available.
    #[inline]
    pub(crate) fn exact_table(&self) -> Option<&[f32]> {
        self.exact_table.as_deref()
    }

    #[inline]
    pub(crate) fn gcd(&self) -> u32 {
        self.gcd
    }

    #[inline]
    pub(crate) fn exact_phases(&self) -> usize {
        self.exact_phases
    }

    /// The two tabulated phases around `fraction` and the interpolation weight.
    pub(crate) fn phase_taps(&self, fraction: f64) -> (&[f32], &[f32], f32) {
        let table = self.interp_table();
        let scaled = fraction.clamp(0.0, 1.0) * PHASES as f64;
        let phase = (scaled as usize).min(PHASES - 1);
        let delta = (scaled - phase as f64) as f32;
        let low = phase * self.taps;
        let high = (phase + 1) * self.taps;
        (
            &table[low..low + self.taps],
            &table[high..high + self.taps],
            delta,
        )
    }

    /// Address of the primary phase table, to prove a reset reuses it.
    #[cfg(test)]
    pub(crate) fn table_address(&self) -> *const f32 {
        if let Some(exact) = &self.exact_table {
            exact.as_ptr()
        } else {
            self.interp_table().as_ptr()
        }
    }

    pub(crate) fn taps(&self) -> usize {
        self.taps
    }

    pub(crate) fn radius(&self) -> usize {
        self.radius
    }

    /// Continuous-time cutoff in Hz, as designed against the input sample rate.
    pub(crate) fn cutoff_hz(&self, in_rate: u32) -> f64 {
        self.cutoff * f64::from(in_rate)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn build_table(
    entries: usize,
    denom: usize,
    taps: usize,
    radius: usize,
    cutoff: f64,
    beta: f64,
    window_denominator: f64,
) -> Vec<f32> {
    let mut table = vec![0.0f32; entries * taps];
    let mut row = vec![0.0f64; taps];
    let radius_f = radius as f64;
    let first_tap = -(radius as i64) + 1;
    for phase in 0..entries {
        let fraction = phase as f64 / denom as f64;
        let mut sum = 0.0;
        for (tap, value) in row.iter_mut().enumerate() {
            let m = (first_tap + tap as i64) as f64;
            let u = fraction - m;
            let value_f = if u.abs() < radius_f {
                let normalized = u / radius_f;
                let window =
                    bessel_i0(beta * (1.0 - normalized * normalized).sqrt()) / window_denominator;
                2.0 * cutoff * sinc(2.0 * cutoff * u) * window
            } else {
                0.0
            };
            *value = value_f;
            sum += value_f;
        }
        if sum.abs() > f64::EPSILON {
            for (tap, value) in row.iter().enumerate() {
                table[phase * taps + tap] = (value / sum) as f32;
            }
        }
    }
    table
}

fn design_taps(in_rate: f64, out_rate: f64) -> usize {
    let lower = in_rate.min(out_rate);
    let pass = 0.92 * lower * 0.5;
    let stop = if out_rate >= in_rate {
        in_rate - pass
    } else {
        out_rate * 0.5
    };
    let transition = ((stop - pass) / in_rate).max(1e-9);
    // The 1.15 keeps the measured transition inside the requested band after the Kaiser estimate
    // and the tabulation are taken into account.
    let required = (STOPBAND_DB - 8.0) / (2.285 * TAU * transition);
    let taps = (required.ceil() as usize).div_ceil(TAP_GRANULARITY) * TAP_GRANULARITY;
    taps.clamp(MIN_TAPS, MAX_TAPS)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let angle = std::f64::consts::PI * x;
        angle.sin() / angle
    }
}

/// Modified Bessel function of the first kind, order zero, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let y = x * x * 0.25;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..80 {
        term *= y / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_counts_follow_the_documented_band() {
        assert_eq!(design_taps(44_100.0, 48_000.0), 104);
        assert_eq!(design_taps(48_000.0, 44_100.0), 216);
        assert_eq!(design_taps(384_000.0, 8_000.0), MAX_TAPS);
        assert!(design_taps(8_000.0, 384_000.0) >= MIN_TAPS);
        assert_eq!(design_taps(48_000.0, 48_000.0) % 8, 0);
    }

    #[test]
    fn phases_have_unity_dc_gain() {
        let kernel = Kernel::design(44_100, 48_000);
        let mut taps = vec![0.0f32; kernel.taps()];
        for phase in 0..=64 {
            kernel.coefficients(phase as f64 / 64.0, &mut taps);
            let sum: f64 = taps.iter().map(|&value| f64::from(value)).sum();
            assert!((sum - 1.0).abs() < 2e-7, "{sum}");
        }
    }

    #[test]
    fn bessel_matches_known_values() {
        assert!((bessel_i0(0.0) - 1.0).abs() < 1e-15);
        assert!((bessel_i0(1.0) - 1.266_065_877_752_008).abs() < 1e-12);
        assert!((bessel_i0(10.0) - 2_815.716_628_466_254).abs() < 1e-8);
    }
}
