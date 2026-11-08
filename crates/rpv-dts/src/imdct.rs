//! 32-point inverse MDCT used by the core QMF bank.
//!
//! The DTS synthesis bank uses the folded half transform: 32 subband samples
//! in, 32 time samples out, with the phase convention of the reference
//! decoder's float MDCT (`N/2` length, no extra normalisation because the
//! synthesis window carries the scale).

use std::f64::consts::PI;

pub struct Imdct32 {
    /// `cos[n][k]` without the sign of the folded second half.
    cos: [[f32; 32]; 32],
    second_half: [bool; 32],
}

impl Imdct32 {
    pub fn new() -> Self {
        let mut cos = [[0.0f32; 32]; 32];
        let mut second_half = [false; 32];
        for n in 0..32 {
            let (factor, second) = if n < 16 {
                ((63 - 2 * n) as f64, false)
            } else {
                ((97 + 2 * (n - 16)) as f64, true)
            };
            second_half[n] = second;
            for k in 0..32 {
                let angle = PI * (2.0 * k as f64 + 1.0) * factor / 128.0;
                cos[n][k] = angle.cos() as f32;
            }
        }
        Self { cos, second_half }
    }

    pub fn transform(&self, input: &[f32; 32], out: &mut [f32; 32]) {
        for n in 0..32 {
            let mut sum = 0.0f32;
            for k in 0..32 {
                sum += self.cos[n][k] * input[k];
            }
            out[n] = if self.second_half[n] { -sum } else { sum };
        }
    }
}

impl Default for Imdct32 {
    fn default() -> Self {
        Self::new()
    }
}

/// 64-point inverse MDCT used by the X96 synthesis bank.
///
/// Same folded half transform as [`Imdct32`], with twice the transform length
/// and therefore half the phase increment.
pub struct Imdct64 {
    cos: [[f32; 64]; 64],
    second_half: [bool; 64],
}

impl Imdct64 {
    pub fn new() -> Self {
        let mut cos = [[0.0f32; 64]; 64];
        let mut second_half = [false; 64];
        for n in 0..64 {
            let (factor, second) = if n < 32 {
                ((127 - 2 * n) as f64, false)
            } else {
                ((193 + 2 * (n - 32)) as f64, true)
            };
            second_half[n] = second;
            for k in 0..64 {
                let angle = PI * (2.0 * k as f64 + 1.0) * factor / 256.0;
                cos[n][k] = angle.cos() as f32;
            }
        }
        Self { cos, second_half }
    }

    pub fn transform(&self, input: &[f32; 64], out: &mut [f32; 64]) {
        for n in 0..64 {
            let mut sum = 0.0f32;
            for k in 0..64 {
                sum += self.cos[n][k] * input[k];
            }
            out[n] = if self.second_half[n] { -sum } else { sum };
        }
    }
}

impl Default for Imdct64 {
    fn default() -> Self {
        Self::new()
    }
}
