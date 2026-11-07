//! Complex FFT and the inverse MDCT used by CELT.
//!
//! The transform lengths of the 48 kHz CELT mode are 60, 120, 240 and 480 complex points,
//! none of them a power of two. Bluestein's algorithm turns each one into a power-of-two
//! convolution, so a single radix-2 FFT core serves every frame size.
//!
//! The inverse MDCT is the same four-step scheme as the reference decoder: pre-rotate the
//! `N/2` coefficients into `N/4` complex values, transform, post-rotate back to `N/2` time
//! samples, then apply the window and the TDAC mirror against the tail of the previous frame.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, Default)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    const ZERO: Self = Self { re: 0.0, im: 0.0 };

    fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    fn mul(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.re + other.re, self.im + other.im)
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.re - other.re, self.im - other.im)
    }
}

/// A radix-2 FFT plan plus the Bluestein setup for one arbitrary transform length.
struct FftPlan {
    n: usize,
    size: usize,
    reverse: Vec<usize>,
    chirp: Vec<Complex>,
    kernel: Vec<Complex>,
}

impl FftPlan {
    fn new(n: usize) -> Self {
        let mut size = 1usize;
        while size < 2 * n - 1 {
            size <<= 1;
        }
        let bits = size.trailing_zeros();
        let mut reverse = vec![0usize; size];
        for (index, slot) in reverse.iter_mut().enumerate() {
            *slot = index.reverse_bits() >> (usize::BITS - bits);
        }
        let mut chirp = Vec::with_capacity(n);
        for j in 0..n {
            let phase = PI * ((j * j) % (2 * n)) as f64 / n as f64;
            chirp.push(Complex::new(phase.cos() as f32, -phase.sin() as f32));
        }
        let mut kernel = vec![Complex::ZERO; size];
        kernel[0] = Complex::new(1.0, 0.0);
        for j in 1..n {
            let value = Complex::new(chirp[j].re, -chirp[j].im);
            kernel[j] = value;
            kernel[size - j] = value;
        }
        let mut plan = Self {
            n,
            size,
            reverse,
            chirp,
            kernel,
        };
        let mut spectrum = plan.kernel.clone();
        plan.radix2(&mut spectrum, false);
        plan.kernel = spectrum;
        plan
    }

    /// In-place forward transform (`sign = -1`) or inverse transform (`sign = 1`).
    fn radix2(&self, data: &mut [Complex], inverse: bool) {
        let size = self.size;
        for index in 0..size {
            let target = self.reverse[index];
            if index < target {
                data.swap(index, target);
            }
        }
        let mut length = 2usize;
        while length <= size {
            let angle = 2.0 * PI / length as f64 * if inverse { 1.0 } else { -1.0 };
            let step = Complex::new(angle.cos() as f32, angle.sin() as f32);
            let half = length / 2;
            for start in (0..size).step_by(length) {
                let mut twiddle = Complex::new(1.0, 0.0);
                for offset in 0..half {
                    let even = data[start + offset];
                    let odd = data[start + offset + half].mul(twiddle);
                    data[start + offset] = even.add(odd);
                    data[start + offset + half] = even.sub(odd);
                    twiddle = twiddle.mul(step);
                }
            }
            length <<= 1;
        }
        if inverse {
            let scale = 1.0 / size as f32;
            for value in data {
                value.re *= scale;
                value.im *= scale;
            }
        }
    }

    /// Forward DFT of `data`, which must have `self.n` points.
    fn transform(&self, data: &mut [Complex]) {
        let n = self.n;
        let mut buffer = vec![Complex::ZERO; self.size];
        for index in 0..n {
            buffer[index] = data[index].mul(self.chirp[index]);
        }
        self.radix2(&mut buffer, false);
        for (value, kernel) in buffer.iter_mut().zip(&self.kernel) {
            *value = value.mul(*kernel);
        }
        self.radix2(&mut buffer, true);
        for index in 0..n {
            data[index] = buffer[index].mul(self.chirp[index]);
        }
    }
}

/// MDCT plans for the four CELT frame shifts, with their precomputed cosine tables.
pub struct Imdct {
    plans: [FftPlan; 4],
    trig: [Vec<f32>; 4],
}

impl Imdct {
    pub fn new() -> Self {
        let plans = [0, 1, 2, 3].map(|shift| {
            let n = 1920usize >> shift;
            FftPlan::new(n / 4)
        });
        let trig = [0, 1, 2, 3].map(|shift| {
            let n = 1920usize >> shift;
            (0..n / 2)
                .map(|i| (2.0 * PI * (i as f64 + 0.125) / n as f64).cos() as f32)
                .collect()
        });
        Self { plans, trig }
    }

    /// Inverse MDCT of `input` into `output`, matching the reference layout.
    ///
    /// `output[..out_start]` and `output[out_start..out_start + overlap]` hold the tail of the
    /// previous frame; the call adds the new windowed overlap to it in place. `stride` is the
    /// number of short blocks interleaved in `input` and in the output positions.
    pub fn backward(
        &self,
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
        let mut buffer = vec![Complex::ZERO; n4];
        for index in 0..n4 {
            let forward = input[2 * stride * index];
            let backward = input[stride * (n2 - 1 - 2 * index)];
            let cosine = trig[index];
            let sine = trig[n4 + index];
            buffer[index] = Complex::new(
                forward * cosine - backward * sine,
                backward * cosine + forward * sine,
            );
        }
        self.plans[shift].transform(&mut buffer);
        let base = out_start + overlap / 2;
        let mut first = base;
        let mut second = base + n2 - 2;
        for index in 0..n4.div_ceil(2) {
            let front = buffer[index];
            let back = buffer[n4 - 1 - index];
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
    use super::*;

    #[test]
    fn bluestein_matches_a_direct_dft_480() {
        let n = 480usize;
        let plan = FftPlan::new(n);
        let input: Vec<Complex> = (0..n)
            .map(|i| Complex::new((i as f32 * 0.7).sin(), (i as f32 * 0.3).cos()))
            .collect();
        let mut got = input.clone();
        plan.transform(&mut got);
        for k in [0usize, 1, 29, 30, 239, 240, 241, 449, 450, 479] {
            let mut expected = Complex::ZERO;
            for (j, value) in input.iter().enumerate() {
                let angle = -2.0 * PI * (j * k) as f64 / n as f64;
                let twiddle = Complex::new(angle.cos() as f32, angle.sin() as f32);
                expected = expected.add(value.mul(twiddle));
            }
            assert!((got[k].re - expected.re).abs() < 1e-3, "k={k} real");
            assert!((got[k].im - expected.im).abs() < 1e-3, "k={k} imaginary");
        }
    }

    #[test]
    fn bluestein_matches_a_direct_dft() {
        for n in [4usize, 5, 12, 60] {
            let plan = FftPlan::new(n);
            let input: Vec<Complex> = (0..n)
                .map(|i| Complex::new((i as f32 * 0.7).sin(), (i as f32 * 0.3).cos()))
                .collect();
            let mut got = input.clone();
            plan.transform(&mut got);
            for (k, value) in got.iter().enumerate().take(n) {
                let mut expected = Complex::ZERO;
                for (j, value) in input.iter().enumerate() {
                    let angle = -2.0 * PI * (j * k) as f64 / n as f64;
                    let twiddle = Complex::new(angle.cos() as f32, angle.sin() as f32);
                    expected = expected.add(value.mul(twiddle));
                }
                assert!((value.re - expected.re).abs() < 1e-4 * n as f32);
                assert!((value.im - expected.im).abs() < 1e-4 * n as f32);
            }
        }
    }
}
