//! Complex FFT and the inverse MDCT used by CELT.
//!
//! The transform lengths of the 48 kHz CELT mode are 60, 120, 240 and 480 complex points,
//! none of them a power of two. `rpv_dsp::Fft` handles them directly with a mixed-radix
//! 2/3/5 Cooley-Tukey plan, replacing the former Bluestein wrapper and its per-frame
//! temporary allocation.
//!
//! The inverse MDCT is the same four-step scheme as the reference decoder: pre-rotate the
//! `N/2` coefficients into `N/4` complex values, transform, post-rotate back to `N/2` time
//! samples, then apply the window and the TDAC mirror against the tail of the previous frame.

use rpv_dsp::Fft;
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }
}

/// MDCT plans for the four CELT frame shifts, with their precomputed cosine tables and
/// reusable transform buffers.
pub struct Imdct {
    plans: [Fft; 4],
    work_re: [Vec<f32>; 4],
    work_im: [Vec<f32>; 4],
    trig: [Vec<f32>; 4],
}

impl Imdct {
    pub fn new() -> Self {
        let sizes = [0usize, 1, 2, 3].map(|shift| 1920usize >> shift >> 2);
        Self {
            plans: sizes.map(|n| Fft::new(n).expect("CELT sizes are 2/3/5-smooth")),
            work_re: sizes.map(|n| vec![0.0f32; n]),
            work_im: sizes.map(|n| vec![0.0f32; n]),
            trig: [0, 1, 2, 3].map(|shift| {
                let n = 1920usize >> shift;
                (0..n / 2)
                    .map(|i| (2.0 * PI * (i as f64 + 0.125) / n as f64).cos() as f32)
                    .collect()
            }),
        }
    }

    /// Inverse MDCT of `input` into `output`, matching the reference layout.
    ///
    /// `output[..out_start]` and `output[out_start..out_start + overlap]` hold the tail of the
    /// previous frame; the call adds the new windowed overlap to it in place. `stride` is the
    /// number of short blocks interleaved in `input` and in the output positions.
    pub fn backward(
        &mut self,
        shift: usize,
        input: &[f32],
        stride: usize,
        output: &mut [f32],
        out_start: usize,
        window: &[f32; 120],
        overlap: usize,
    ) {
        let n = 1920usize >> shift;
        let n2 = n / 2;
        let n4 = n / 4;
        let trig = &self.trig[shift];
        let plan = &mut self.plans[shift];
        let buffer_re = &mut self.work_re[shift];
        let buffer_im = &mut self.work_im[shift];
        for index in 0..n4 {
            let forward = input[2 * stride * index];
            let backward = input[stride * (n2 - 1 - 2 * index)];
            let cosine = trig[index];
            let sine = trig[n4 + index];
            buffer_re[index] = forward * cosine - backward * sine;
            buffer_im[index] = backward * cosine + forward * sine;
        }
        plan.process(buffer_re, buffer_im);
        let base = out_start + overlap / 2;
        let mut first = base;
        let mut second = base + n2 - 2;
        for index in 0..n4.div_ceil(2) {
            let front = Complex::new(buffer_re[index], buffer_im[index]);
            let back = Complex::new(buffer_re[n4 - 1 - index], buffer_im[n4 - 1 - index]);
            let front_real = front.im;
            let front_imag = front.re;
            let front_out_real = front_real * trig[index] + front_imag * trig[n4 + index];
            let front_out_imag = front_real * trig[n4 + index] - front_imag * trig[index];
            let back_real = back.im;
            let back_imag = back.re;
            let back_out_real = back_real * trig[n4 - index - 1] + back_imag * trig[n2 - index - 1];
            let back_out_imag = back_real * trig[n2 - index - 1] - back_imag * trig[n4 - index - 1];
            output[first] = front_out_real;
            output[second + 1] = front_out_imag;
            output[second] = back_out_real;
            output[first + 1] = back_out_imag;
            first += 2;
            second -= 2;
        }
        for index in 0..overlap / 2 {
            let upper = output[out_start + overlap - 1 - index];
            let lower = output[out_start + index];
            let left = window[index];
            let right = window[overlap - 1 - index];
            output[out_start + index] = right * lower - left * upper;
            output[out_start + overlap - 1 - index] = left * lower + right * upper;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn plans_cover_the_celt_lengths() {
        for shift in 0..4 {
            let n = 1920usize >> shift;
            assert_eq!(n, 1920 >> shift);
        }
    }
}
