//! Upscaled-master measurement: how far the horizontal spectrum of a luma plane falls at the
//! top of the band. A picture enlarged before encoding has almost nothing between 0.9 and
//! 1.0 of Nyquist, while a native one keeps texture there. Same definition as the research
//! measurement (`docs/solutions/restauro2-pesquisa.md`): Hann-windowed row spectra after
//! removing the column mean, band means in dB, 0.9-1.0 of Nyquist against 0.3-0.4.
use crate::{Error, Result};

const BAND_REFERENCE: (f64, f64) = (0.3, 0.4);
const BAND_TOP: (f64, f64) = (0.9, 1.0);
const FREQUENCIES: usize = 16;
const ROWS: usize = 64;
/// Mean power of the reference band, in squared eight-bit codes per sample, under which the
/// frame carries no texture to judge (flat, near-black or a fade).
pub const MIN_REFERENCE_POWER: f64 = 0.5;

/// `luma` is row-major Y' in eight-bit code units. `None` when the frame has too little
/// texture in the reference band to measure.
pub fn high_band_db(luma: &[f64], width: usize, height: usize) -> Result<Option<f64>> {
    if width < 64 || height == 0 || width > 8192 || height > 8192 || luma.len() != width * height {
        return Err(Error::Limit("master plane"));
    }
    if luma.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("master code"));
    }
    let rows = height.min(ROWS);
    let row_at = |i: usize| i * height / rows;
    let mut mean = vec![0.0; width];
    for i in 0..rows {
        for (m, v) in mean.iter_mut().zip(&luma[row_at(i) * width..][..width]) {
            *m += v / rows as f64;
        }
    }
    let window: Vec<f64> = (0..width)
        .map(|x| 0.5 - 0.5 * (std::f64::consts::TAU * x as f64 / width as f64).cos())
        .collect();
    let norm: f64 = window.iter().map(|w| w * w).sum();
    // Frequencies at band midpoints, in cycles per sample (Nyquist is 0.5).
    let band = |(lo, hi): (f64, f64)| -> f64 {
        let mut total = 0.0;
        for k in 0..FREQUENCIES {
            let f = 0.5 * (lo + (hi - lo) * (k as f64 + 0.5) / FREQUENCIES as f64);
            let step = std::f64::consts::TAU * f;
            let mut power = 0.0;
            for i in 0..rows {
                let row = &luma[row_at(i) * width..][..width];
                let (mut re, mut im) = (0.0, 0.0);
                for x in 0..width {
                    let v = (row[x] - mean[x]) * window[x];
                    let (s, c) = (step * x as f64).sin_cos();
                    re += v * c;
                    im -= v * s;
                }
                power += (re * re + im * im) / norm;
            }
            total += power / rows as f64;
        }
        total / FREQUENCIES as f64
    };
    let reference = band(BAND_REFERENCE);
    if reference < MIN_REFERENCE_POWER {
        return Ok(None);
    }
    Ok(Some(10.0 * (band(BAND_TOP).max(1e-12) / reference).log10()))
}
