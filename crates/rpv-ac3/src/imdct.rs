//! Inverse MDCT, KBD window and overlap-add for AC-3 audio blocks.
//!
//! A long block uses a 512-point IMDCT (256 coefficients). A block-switched
//! block uses two 256-point IMDCTs, one for the even coefficients and one for
//! the odd coefficients. Both paths keep the folded half transform of the
//! previous block in `delay` and assemble 256 output samples with the same
//! butterfly FFmpeg's `vector_fmul_window` performs.
//!
//! The transform is the folded IMDCT, whose `M` outputs are the non-redundant
//! middle of the `2M` time samples: a DST-IV of the sign alternated
//! coefficients, taken with one complex FFT of `M / 2` points.

use rpv_dsp::Fft;
use std::f64::consts::PI;

/// IMDCT of `M` coefficients producing the middle `M` of its `2M` time samples.
struct Imdct {
    fft: Fft,
    /// Rotation before and after the FFT: exp(-i*pi*(n + 1/8) / M).
    rotation: Vec<(f32, f32)>,
}

impl Imdct {
    fn new(m: usize) -> Self {
        let rotation = (0..m / 2)
            .map(|n| {
                let angle = -PI * (n as f64 + 0.125) / m as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .collect();
        Self {
            fft: Fft::new(m / 2).expect("power of two length"),
            rotation,
        }
    }

    /// Writes the `M` samples into `out`.
    fn transform(&mut self, input: &[f32], out: &mut [f32]) {
        let m = 2 * self.rotation.len();
        let (input, out) = (&input[..m], &mut out[..m]);
        let (mut re, mut im) = ([0.0f32; 128], [0.0f32; 128]);
        let (re, im) = (&mut re[..m / 2], &mut im[..m / 2]);
        let pairs = input.as_chunks::<2>().0;
        let rotated = re.iter_mut().zip(im.iter_mut()).zip(&self.rotation);
        for (((re, im), &(c, s)), (even, odd)) in rotated.zip(pairs.iter().zip(pairs.iter().rev()))
        {
            let (a, b) = (-odd[1], even[0]);
            *re = a * c - b * s;
            *im = a * s + b * c;
        }
        self.fft.process(re, im);
        for (k, (&(c, s), (&a, &b))) in self.rotation.iter().zip(re.iter().zip(&*im)).enumerate() {
            out[2 * k] = a * c - b * s;
            out[m - 1 - 2 * k] = a * s + b * c;
        }
    }
}

pub struct Transform {
    long: Imdct,
    short: Imdct,
    window: Vec<f32>,
}

impl Transform {
    pub fn new() -> Self {
        let mut window = vec![0.0f32; 256];
        kbd_window(&mut window, 5.0);
        Self {
            long: Imdct::new(256),
            short: Imdct::new(128),
            window,
        }
    }

    /// Windowed overlap-add of one audio block.
    ///
    /// `delay` holds the folded half transform of the previous block (128
    /// samples); the other entries are never used, matching the reference
    /// decoder's `delay` buffer.
    pub fn block(
        &mut self,
        coeffs: &[f32],
        block_switch: bool,
        delay: &mut [f32],
        out: &mut [f32],
    ) {
        let mut half = [0.0f32; 256];
        if block_switch {
            let mut even = [0.0f32; 128];
            let mut odd = [0.0f32; 128];
            for i in 0..128 {
                even[i] = coeffs[2 * i];
                odd[i] = coeffs[2 * i + 1];
            }
            let (first, second) = half.split_at_mut(128);
            self.short.transform(&even, first);
            self.short.transform(&odd, second);
        } else {
            self.long.transform(coeffs, &mut half);
        }
        for t in 0..128 {
            out[t] = delay[t] * self.window[255 - t] - half[127 - t] * self.window[t];
            out[255 - t] = delay[t] * self.window[t] + half[127 - t] * self.window[255 - t];
        }
        delay[..128].copy_from_slice(&half[128..]);
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::new()
    }
}

/// Rising half of the 512-point Kaiser-Bessel-derived window (alpha 5),
/// exactly as `ff_kbd_window_init(window, 5.0, 256)` defines it.
fn kbd_window(window: &mut [f32], alpha: f64) {
    let n = window.len();
    let alpha2 = 4.0 * (alpha * PI / n as f64).powi(2);
    let mut temp = vec![0.0f64; n / 2 + 1];
    let mut scale = 0.0f64;
    for (i, slot) in temp.iter_mut().enumerate() {
        let tmp = i as f64 * (n - i) as f64 * alpha2;
        *slot = bessel_i0(tmp.sqrt());
        scale += *slot * if i != 0 && i < n / 2 { 2.0 } else { 1.0 };
    }
    scale = 1.0 / (scale + 1.0);
    let mut sum = 0.0f64;
    for (i, value) in window.iter_mut().enumerate() {
        sum += if i <= n / 2 { temp[i] } else { temp[n - i] };
        *value = (sum * scale).sqrt() as f32;
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let y = x * x / 4.0;
    for k in 1..64 {
        term *= y / (k * k) as f64;
        sum += term;
        if term < 1e-17 * sum {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(input: &[f32]) -> Vec<f32> {
        let m = input.len();
        let mut out = vec![0.0f32; 2 * m];
        for (n, sample) in out.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            for (k, &x) in input.iter().enumerate() {
                let angle = PI / (4.0 * m as f64) * (2 * n + 1 + m) as f64 * (2 * k + 1) as f64;
                sum += f64::from(x) * angle.cos();
            }
            *sample = -sum as f32;
        }
        out
    }

    #[test]
    fn folded_imdct_matches_the_middle_of_the_direct_sum() {
        let mut seed = 0x1234_5678u64;
        for m in [128usize, 256] {
            let mut input = vec![0.0f32; m];
            for x in &mut input {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                *x = ((seed >> 40) as f32 / 8_388_608.0) - 1.0;
            }
            let mut fast = vec![0.0f32; m];
            Imdct::new(m).transform(&input, &mut fast);
            let reference = &direct(&input)[m / 2..m / 2 + m];
            let peak = fast
                .iter()
                .zip(reference)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak < 2e-4, "m={m} peak={peak}");
        }
    }
}
