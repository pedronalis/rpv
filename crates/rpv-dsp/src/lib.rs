//! Mixed-radix FFT and inverse MDCT plans shared by the audio decoders.
//!
//! Every plan allocates its tables and scratch buffers once, at construction, so decoding a
//! frame never allocates. The FFT uses an iterative mixed-radix Cooley-Tukey plan over the
//! factors 4, 2, 3 and 5, which covers every transform length the project needs: AAC long/short
//! (2048/256), AAC 960 (1920/240), Vorbis blocks (64 to 8192), CELT (120 to 1920) and AC-3
//! (512/256).
//!
//! The inverse MDCT plans reproduce the exact layouts the decoders and FFmpeg use:
//! [`Imdct`] is the standard Vorbis form (a block's `N/2` coefficients produce `N`
//! samples), and [`HalfImdct`] is the folded AAC form (`N` coefficients produce the `N`
//! samples the filterbank consumes), matching FFmpeg's folded `mdct_inv` with an `N/2` FFT.

#![forbid(unsafe_code)]
#![allow(clippy::needless_range_loop)]

use rpv_core::{Error, Result};

/// Smallest prime factor used by the mixed-radix plan.
fn smallest_factor(n: usize) -> Option<usize> {
    if n.is_multiple_of(2) {
        return Some(2);
    }
    let mut factor = 3usize;
    while factor.checked_mul(factor)? <= n {
        if n.is_multiple_of(factor) {
            return Some(factor);
        }
        factor += 2;
    }
    if n > 1 { Some(n) } else { None }
}

/// A complex FFT plan of a fixed, 2/3/5-smooth length.
pub struct Fft {
    n: usize,
    twiddle_re: Vec<f32>,
    twiddle_im: Vec<f32>,
    out_re: Vec<f32>,
    out_im: Vec<f32>,
    /// Mixed digit-reversal permutation and radix sequence (over 4, 2, 3, 5).
    permutation: Vec<usize>,
    factors: Vec<u8>,
}

impl Fft {
    /// Builds a plan for `n` points. Length 1 is accepted.
    pub fn new(n: usize) -> Result<Self> {
        if n == 0 {
            return Err(Error::Invalid("zero-length FFT".into()));
        }
        let mut factors = Vec::with_capacity(16);
        let mut remaining = n;
        while remaining.is_multiple_of(4) {
            factors.push(4);
            remaining /= 4;
        }
        if remaining.is_multiple_of(2) {
            factors.push(2);
            remaining /= 2;
        }
        while remaining.is_multiple_of(3) {
            factors.push(3);
            remaining /= 3;
        }
        while remaining.is_multiple_of(5) {
            factors.push(5);
            remaining /= 5;
        }
        if remaining > 1 {
            let factor = smallest_factor(remaining).unwrap_or(remaining);
            return Err(Error::Unsupported(format!(
                "FFT length {n} has prime factor {factor}"
            )));
        }
        // Place odd/small radices cleanly; putting a single factor 2 first ensures len == 2 is twiddle-free.
        if let Some(pos) = factors.iter().position(|&f| f == 2) {
            factors.swap(0, pos);
        }
        let mut twiddle_re = vec![0.0f32; n];
        let mut twiddle_im = vec![0.0f32; n];
        for (index, (re, im)) in twiddle_re.iter_mut().zip(twiddle_im.iter_mut()).enumerate() {
            let angle = -2.0 * std::f64::consts::PI * index as f64 / n as f64;
            *re = angle.cos() as f32;
            *im = angle.sin() as f32;
        }
        let mut permutation = vec![0usize; n];
        for (index, slot) in permutation.iter_mut().enumerate() {
            let mut value = index;
            let mut digits = [0u8; 32];
            for (stage, &factor) in factors.iter().enumerate() {
                digits[stage] = (value % factor as usize) as u8;
                value /= factor as usize;
            }
            let mut reversed = 0usize;
            let mut multiplier = 1usize;
            for stage in (0..factors.len()).rev() {
                reversed += digits[stage] as usize * multiplier;
                multiplier *= factors[stage] as usize;
            }
            *slot = reversed;
        }
        Ok(Self {
            n,
            twiddle_re,
            twiddle_im,
            out_re: vec![0.0; n],
            out_im: vec![0.0; n],
            permutation,
            factors,
        })
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// In-place forward transform, `exp(-2*pi*i*k*n/N)` convention.
    pub fn process(&mut self, re: &mut [f32], im: &mut [f32]) {
        const SIN60: f32 = 0.866_025_4;
        const COS72: f32 = 0.309_017;
        const COS144: f32 = -0.809_017;
        const SIN72: f32 = 0.951_056_54;
        const SIN144: f32 = 0.587_785_24;

        let n = self.n;
        assert_eq!(re.len(), n);
        assert_eq!(im.len(), n);
        if n == 1 {
            return;
        }
        for index in 0..n {
            let source = self.permutation[index];
            self.out_re[index] = re[source];
            self.out_im[index] = im[source];
        }
        re.copy_from_slice(&self.out_re);
        im.copy_from_slice(&self.out_im);

        let mut len = 1usize;
        for &factor in &self.factors {
            len *= factor as usize;
            match factor {
                2 => {
                    if len == 2 {
                        for start in (0..n).step_by(2) {
                            let even = start;
                            let odd = start + 1;
                            let (even_re, even_im) = (re[even], im[even]);
                            let (odd_re, odd_im) = (re[odd], im[odd]);
                            re[even] = even_re + odd_re;
                            im[even] = even_im + odd_im;
                            re[odd] = even_re - odd_re;
                            im[odd] = even_im - odd_im;
                        }
                    } else {
                        let half = len / 2;
                        let step = n / len;
                        for start in (0..n).step_by(len) {
                            for offset in 0..half {
                                let i0 = start + offset;
                                let i1 = i0 + half;
                                let t = offset * step;
                                let (wr, wi) = (self.twiddle_re[t], self.twiddle_im[t]);
                                let (a1r, a1i) = (re[i1], im[i1]);
                                let x1r = a1r * wr - a1i * wi;
                                let x1i = a1r * wi + a1i * wr;
                                let (x0r, x0i) = (re[i0], im[i0]);
                                re[i0] = x0r + x1r;
                                im[i0] = x0i + x1i;
                                re[i1] = x0r - x1r;
                                im[i1] = x0i - x1i;
                            }
                        }
                    }
                }
                4 => {
                    if len == 4 {
                        for start in (0..n).step_by(4) {
                            let (x0r, x0i) = (re[start], im[start]);
                            let (x1r, x1i) = (re[start + 1], im[start + 1]);
                            let (x2r, x2i) = (re[start + 2], im[start + 2]);
                            let (x3r, x3i) = (re[start + 3], im[start + 3]);
                            let t0r = x0r + x2r;
                            let t0i = x0i + x2i;
                            let t1r = x0r - x2r;
                            let t1i = x0i - x2i;
                            let t2r = x1r + x3r;
                            let t2i = x1i + x3i;
                            let t3r = x1r - x3r;
                            let t3i = x1i - x3i;
                            re[start] = t0r + t2r;
                            im[start] = t0i + t2i;
                            re[start + 2] = t0r - t2r;
                            im[start + 2] = t0i - t2i;
                            re[start + 1] = t1r + t3i;
                            im[start + 1] = t1i - t3r;
                            re[start + 3] = t1r - t3i;
                            im[start + 3] = t1i + t3r;
                        }
                    } else {
                        let quarter = len / 4;
                        let step = n / len;
                        for start in (0..n).step_by(len) {
                            for offset in 0..quarter {
                                let first = start + offset;
                                let second = first + quarter;
                                let third = second + quarter;
                                let fourth = third + quarter;
                                let t1 = offset * step;
                                let t2 = 2 * t1;
                                let t3 = 3 * t1;
                                let (w1r, w1i) = (self.twiddle_re[t1], self.twiddle_im[t1]);
                                let (w2r, w2i) = (self.twiddle_re[t2], self.twiddle_im[t2]);
                                let (w3r, w3i) = (self.twiddle_re[t3], self.twiddle_im[t3]);
                                let (x0r, x0i) = (re[first], im[first]);
                                let (a1r, a1i) = (re[second], im[second]);
                                let (a2r, a2i) = (re[third], im[third]);
                                let (a3r, a3i) = (re[fourth], im[fourth]);
                                let x1r = a1r * w1r - a1i * w1i;
                                let x1i = a1r * w1i + a1i * w1r;
                                let x2r = a2r * w2r - a2i * w2i;
                                let x2i = a2r * w2i + a2i * w2r;
                                let x3r = a3r * w3r - a3i * w3i;
                                let x3i = a3r * w3i + a3i * w3r;
                                let t0r = x0r + x2r;
                                let t0i = x0i + x2i;
                                let t1r = x0r - x2r;
                                let t1i = x0i - x2i;
                                let t2r = x1r + x3r;
                                let t2i = x1i + x3i;
                                let t3r = x1r - x3r;
                                let t3i = x1i - x3i;
                                re[first] = t0r + t2r;
                                im[first] = t0i + t2i;
                                re[third] = t0r - t2r;
                                im[third] = t0i - t2i;
                                re[second] = t1r + t3i;
                                im[second] = t1i - t3r;
                                re[fourth] = t1r - t3i;
                                im[fourth] = t1i + t3r;
                            }
                        }
                    }
                }
                3 => {
                    let third = len / 3;
                    let step = n / len;
                    for start in (0..n).step_by(len) {
                        for offset in 0..third {
                            let i0 = start + offset;
                            let i1 = i0 + third;
                            let i2 = i1 + third;
                            let t1 = offset * step;
                            let t2 = 2 * t1;
                            let (w1r, w1i) = (self.twiddle_re[t1], self.twiddle_im[t1]);
                            let (w2r, w2i) = (self.twiddle_re[t2], self.twiddle_im[t2]);
                            let (x0r, x0i) = (re[i0], im[i0]);
                            let (a1r, a1i) = (re[i1], im[i1]);
                            let (a2r, a2i) = (re[i2], im[i2]);
                            let x1r = a1r * w1r - a1i * w1i;
                            let x1i = a1r * w1i + a1i * w1r;
                            let x2r = a2r * w2r - a2i * w2i;
                            let x2i = a2r * w2i + a2i * w2r;
                            let sr = x1r + x2r;
                            let si = x1i + x2i;
                            let dr = x1r - x2r;
                            let di = x1i - x2i;
                            let mid_re = x0r - 0.5 * sr;
                            let mid_im = x0i - 0.5 * si;
                            re[i0] = x0r + sr;
                            im[i0] = x0i + si;
                            re[i1] = mid_re + SIN60 * di;
                            im[i1] = mid_im - SIN60 * dr;
                            re[i2] = mid_re - SIN60 * di;
                            im[i2] = mid_im + SIN60 * dr;
                        }
                    }
                }
                5 => {
                    let fifth = len / 5;
                    let step = n / len;
                    for start in (0..n).step_by(len) {
                        for offset in 0..fifth {
                            let i0 = start + offset;
                            let i1 = i0 + fifth;
                            let i2 = i1 + fifth;
                            let i3 = i2 + fifth;
                            let i4 = i3 + fifth;
                            let t1 = offset * step;
                            let t2 = 2 * t1;
                            let t3 = 3 * t1;
                            let t4 = 4 * t1;
                            let (w1r, w1i) = (self.twiddle_re[t1], self.twiddle_im[t1]);
                            let (w2r, w2i) = (self.twiddle_re[t2], self.twiddle_im[t2]);
                            let (w3r, w3i) = (self.twiddle_re[t3], self.twiddle_im[t3]);
                            let (w4r, w4i) = (self.twiddle_re[t4], self.twiddle_im[t4]);
                            let (x0r, x0i) = (re[i0], im[i0]);
                            let (a1r, a1i) = (re[i1], im[i1]);
                            let (a2r, a2i) = (re[i2], im[i2]);
                            let (a3r, a3i) = (re[i3], im[i3]);
                            let (a4r, a4i) = (re[i4], im[i4]);
                            let x1r = a1r * w1r - a1i * w1i;
                            let x1i = a1r * w1i + a1i * w1r;
                            let x2r = a2r * w2r - a2i * w2i;
                            let x2i = a2r * w2i + a2i * w2r;
                            let x3r = a3r * w3r - a3i * w3i;
                            let x3i = a3r * w3i + a3i * w3r;
                            let x4r = a4r * w4r - a4i * w4i;
                            let x4i = a4r * w4i + a4i * w4r;
                            let s14r = x1r + x4r;
                            let s14i = x1i + x4i;
                            let s23r = x2r + x3r;
                            let s23i = x2i + x3i;
                            let d14r = x1r - x4r;
                            let d14i = x1i - x4i;
                            let d23r = x2r - x3r;
                            let d23i = x2i - x3i;
                            let m1r = x0r + COS72 * s14r + COS144 * s23r;
                            let m1i = x0i + COS72 * s14i + COS144 * s23i;
                            let m2r = x0r + COS144 * s14r + COS72 * s23r;
                            let m2i = x0i + COS144 * s14i + COS72 * s23i;
                            let n1r = SIN72 * d14i + SIN144 * d23i;
                            let n1i = SIN72 * d14r + SIN144 * d23r;
                            let n2r = SIN144 * d14i - SIN72 * d23i;
                            let n2i = SIN144 * d14r - SIN72 * d23r;
                            re[i0] = x0r + s14r + s23r;
                            im[i0] = x0i + s14i + s23i;
                            re[i1] = m1r + n1r;
                            im[i1] = m1i - n1i;
                            re[i4] = m1r - n1r;
                            im[i4] = m1i + n1i;
                            re[i2] = m2r + n2r;
                            im[i2] = m2i - n2i;
                            re[i3] = m2r - n2r;
                            im[i3] = m2i + n2i;
                        }
                    }
                }
                _ => unreachable!("only factors 2, 3, 4, 5 exist"),
            }
        }
    }
}

/// Standard inverse MDCT: `block/2` coefficients in, `block` samples out.
///
/// Uses a `block/4`-point complex FFT via the folded even/odd symmetry decomposition when
/// `block` is a multiple of 4, falling back to `Fft(block)` when `block % 4 != 0`.
pub struct Imdct {
    block: usize,
    fast_quarter: bool,
    fft: Fft,
    pre_cos: Vec<f32>,
    pre_sin: Vec<f32>,
    post_cos: Vec<f32>,
    post_sin: Vec<f32>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
}

impl Imdct {
    pub fn new(block: usize) -> Result<Self> {
        if block < 2 || !block.is_multiple_of(2) {
            return Err(Error::Invalid("MDCT block must be even and >= 2".into()));
        }
        if block.is_multiple_of(4) {
            let n2 = block / 2;
            let n4 = block / 4;
            let mut pre_cos = vec![0.0f32; n4];
            let mut pre_sin = vec![0.0f32; n4];
            for idx in 0..n4 {
                let angle = -std::f64::consts::PI * (idx as f64 + 0.125) / n2 as f64;
                pre_cos[idx] = angle.cos() as f32;
                pre_sin[idx] = angle.sin() as f32;
            }
            return Ok(Self {
                block,
                fast_quarter: true,
                fft: Fft::new(n4)?,
                pre_cos,
                pre_sin,
                post_cos: Vec::new(),
                post_sin: Vec::new(),
                work_re: vec![0.0; n4],
                work_im: vec![0.0; n4],
            });
        }
        let half = block / 2;
        let mut pre_cos = vec![0.0f32; half];
        let mut pre_sin = vec![0.0f32; half];
        for k in 0..half {
            let angle =
                std::f64::consts::PI * (k as f64 + 0.5) * (half as f64 / 2.0 + 0.5) / half as f64;
            pre_cos[k] = angle.cos() as f32;
            pre_sin[k] = angle.sin() as f32;
        }
        let mut post_cos = vec![0.0f32; block];
        let mut post_sin = vec![0.0f32; block];
        for n in 0..block {
            let angle = std::f64::consts::PI * n as f64 / (2.0 * half as f64);
            post_cos[n] = angle.cos() as f32;
            post_sin[n] = angle.sin() as f32;
        }
        Ok(Self {
            block,
            fast_quarter: false,
            fft: Fft::new(block)?,
            pre_cos,
            pre_sin,
            post_cos,
            post_sin,
            work_re: vec![0.0; block],
            work_im: vec![0.0; block],
        })
    }

    pub fn block(&self) -> usize {
        self.block
    }

    /// Inverse MDCT of one channel. `input` is `block/2` coefficients, `output` is `block`
    /// time-domain samples.
    pub fn imdct(&mut self, input: &[f32], output: &mut [f32]) {
        let half = self.block / 2;
        assert_eq!(input.len(), half);
        assert_eq!(output.len(), self.block);
        if self.fast_quarter {
            let n2 = half;
            let n4 = self.block / 4;
            for idx in 0..n4 {
                let a = -input[n2 - 1 - 2 * idx];
                let b = input[2 * idx];
                let c = self.pre_cos[idx];
                let s = self.pre_sin[idx];
                self.work_re[idx] = a * c - b * s;
                self.work_im[idx] = a * s + b * c;
            }
            self.fft.process(&mut self.work_re, &mut self.work_im);
            let mut store_half = |idx: usize, v: f32| {
                if idx < n4 {
                    output[n4 - 1 - idx] = v;
                    output[n4 + idx] = -v;
                } else {
                    let u = idx - n4;
                    output[n2 + u] = -v;
                    output[self.block - 1 - u] = -v;
                }
            };
            for k in 0..n4 {
                let a = self.work_re[k];
                let b = self.work_im[k];
                let c = self.pre_cos[k];
                let s = self.pre_sin[k];
                store_half(2 * k, a * c - b * s);
                store_half(n2 - 1 - 2 * k, a * s + b * c);
            }
            return;
        }
        self.work_re.fill(0.0);
        self.work_im.fill(0.0);
        for k in 0..half {
            let value = input[k];
            self.work_re[k] = value * self.pre_cos[k];
            self.work_im[k] = -value * self.pre_sin[k];
        }
        self.fft.process(&mut self.work_re, &mut self.work_im);
        for n in 0..self.block {
            let real = self.work_re[n];
            let imaginary = -self.work_im[n];
            output[n] = self.post_cos[n] * real - self.post_sin[n] * imaginary;
        }
    }
}

/// Folded inverse MDCT used by the AAC filterbank: `n` coefficients produce `n` samples, the
/// non-redundant half of a `2*n`-point MDCT.
///
/// Evaluated via one `n/2`-point complex FFT (exact DST-IV folded decomposition), matching the
/// previous `1 / (n * 32768)` scale and every output sample.
pub struct HalfImdct {
    n: usize,
    fft: Fft,
    pre_rot: Vec<(f32, f32)>,
    post_rot: Vec<(f32, f32)>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
}

impl HalfImdct {
    pub fn new(n: usize) -> Result<Self> {
        if n < 2 || !n.is_multiple_of(2) {
            return Err(Error::Invalid(
                "folded MDCT size must be even and >= 2".into(),
            ));
        }
        Self::with_scale(n, 1.0 / (n as f64 * 32768.0))
    }

    pub fn with_scale(n: usize, scale: f64) -> Result<Self> {
        if n < 2 || !n.is_multiple_of(2) {
            return Err(Error::Invalid(
                "folded MDCT size must be even and >= 2".into(),
            ));
        }
        let half = n / 2;
        let mut pre_rot = Vec::with_capacity(half);
        let mut post_rot = Vec::with_capacity(half);
        for index in 0..half {
            let angle = -std::f64::consts::PI * (index as f64 + 0.125) / n as f64;
            let (sin, cos) = angle.sin_cos();
            pre_rot.push((cos as f32, sin as f32));
            post_rot.push(((cos * scale) as f32, (sin * scale) as f32));
        }
        Ok(Self {
            n,
            fft: Fft::new(half)?,
            pre_rot,
            post_rot,
            work_re: vec![0.0; half],
            work_im: vec![0.0; half],
        })
    }

    /// Inverse folded MDCT of `n` coefficients into `n` samples.
    pub fn imdct(&mut self, input: &[f32], output: &mut [f32]) {
        let n = self.n;
        let half = n / 2;
        assert_eq!(input.len(), n);
        assert_eq!(output.len(), n);
        for index in 0..half {
            let a = -input[n - 1 - 2 * index];
            let b = input[2 * index];
            let (c, s) = self.pre_rot[index];
            self.work_re[index] = a * c - b * s;
            self.work_im[index] = a * s + b * c;
        }
        self.fft.process(&mut self.work_re, &mut self.work_im);
        for (k, (&(c, s), (&a, &b))) in self
            .post_rot
            .iter()
            .zip(self.work_re.iter().zip(&self.work_im))
            .enumerate()
        {
            output[2 * k] = a * c - b * s;
            output[n - 1 - 2 * k] = a * s + b * c;
        }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct_dft(re: &[f32], im: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let n = re.len();
        let mut out_re = vec![0.0f32; n];
        let mut out_im = vec![0.0f32; n];
        for k in 0..n {
            let mut real = 0.0f64;
            let mut imaginary = 0.0f64;
            for t in 0..n {
                let angle = -2.0 * std::f64::consts::PI * (t * k) as f64 / n as f64;
                let cosine = angle.cos();
                let sine = angle.sin();
                real += f64::from(re[t]) * cosine - f64::from(im[t]) * sine;
                imaginary += f64::from(re[t]) * sine + f64::from(im[t]) * cosine;
            }
            out_re[k] = real as f32;
            out_im[k] = imaginary as f32;
        }
        (out_re, out_im)
    }

    #[test]
    fn mixed_radix_fft_matches_direct_dft() {
        for n in [
            1usize, 2, 3, 4, 5, 6, 8, 10, 12, 15, 30, 60, 120, 240, 480, 512, 1920, 2048,
        ] {
            let mut plan = Fft::new(n).expect("smooth length");
            let re: Vec<f32> = (0..n)
                .map(|i| ((i as f32 + 1.0) * 0.37).sin() + 0.1)
                .collect();
            let im: Vec<f32> = (0..n)
                .map(|i| ((i as f32 + 2.0) * 0.21).cos() - 0.2)
                .collect();
            let (expected_re, expected_im) = direct_dft(&re, &im);
            let mut actual_re = re.clone();
            let mut actual_im = im.clone();
            plan.process(&mut actual_re, &mut actual_im);
            let peak = actual_re
                .iter()
                .zip(&expected_re)
                .chain(actual_im.iter().zip(&expected_im))
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak < 2e-4 * n as f32, "n={n} peak={peak}");
        }
    }

    #[test]
    fn plans_cover_every_length_the_audio_codecs_need() {
        for n in [
            60usize, 64, 120, 128, 240, 256, 480, 512, 960, 1024, 1920, 2048, 4096, 8192, 16384,
        ] {
            let plan = Fft::new(n).unwrap_or_else(|error| panic!("n={n}: {error}"));
            assert_eq!(plan.len(), n);
        }
        for block in [64usize, 256, 2048, 8192] {
            assert_eq!(Imdct::new(block).unwrap().block(), block);
        }
        for n in [120usize, 240, 960, 1024] {
            assert_eq!(HalfImdct::new(n).unwrap().len(), n);
        }
    }

    #[test]
    fn rejects_lengths_with_unsupported_prime_factors() {
        assert!(Fft::new(0).is_err());
        assert!(Fft::new(7).is_err());
        assert!(Fft::new(22).is_err());
        assert!(Fft::new(2 * 3 * 5 * 5).is_ok());
    }

    fn direct_imdct(input: &[f32], block: usize) -> Vec<f32> {
        let mut output = vec![0.0f64; block];
        for (sample, slot) in output.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            for (index, value) in input.iter().enumerate() {
                let angle = std::f64::consts::PI / (2.0 * block as f64)
                    * (2.0 * sample as f64 + 1.0 + block as f64 / 2.0)
                    * (2.0 * index as f64 + 1.0);
                sum += f64::from(*value) * angle.cos();
            }
            *slot = sum;
        }
        output.into_iter().map(|value| value as f32).collect()
    }

    #[test]
    fn imdct_matches_the_direct_formula() {
        for block in [6usize, 8, 12, 18, 60, 64, 120, 256, 2048] {
            let input: Vec<f32> = (0..block / 2)
                .map(|i| ((i as f32 + 1.0) * 0.19).cos())
                .collect();
            let expected = direct_imdct(&input, block);
            let mut plan = Imdct::new(block).unwrap();
            let mut actual = vec![0.0f32; block];
            plan.imdct(&input, &mut actual);
            let peak = actual
                .iter()
                .zip(&expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak < 1e-4, "block={block} peak={peak}");
        }
    }

    fn direct_half_imdct(input: &[f32]) -> Vec<f32> {
        let m = input.len();
        let half = m / 2;
        let phase = std::f64::consts::PI / (4.0 * m as f64);
        let mut output = vec![0.0f64; m];
        for index in 0..half {
            let down = phase * (4 * half - 2 * index - 1) as f64;
            let up = phase * (3 * m + 2 * index + 1) as f64;
            let mut sum_down = 0.0f64;
            let mut sum_up = 0.0f64;
            for (j, value) in input.iter().enumerate() {
                let a = (2 * j + 1) as f64;
                sum_down += f64::from(*value) * (a * down).cos();
                sum_up += f64::from(*value) * (a * up).cos();
            }
            output[index] = sum_down;
            output[index + half] = -sum_up;
        }
        let scale = 1.0 / (m as f64 * 32768.0);
        output
            .into_iter()
            .map(|value| (value * scale) as f32)
            .collect()
    }

    #[test]
    fn folded_imdct_matches_the_aac_formula() {
        for n in [16usize, 128, 240, 960, 1024] {
            let input: Vec<f32> = (0..n).map(|i| ((i as f32 + 1.0) * 0.13).cos()).collect();
            let expected = direct_half_imdct(&input);
            let mut plan = HalfImdct::new(n).unwrap();
            let mut actual = vec![0.0f32; n];
            plan.imdct(&input, &mut actual);
            let peak = actual
                .iter()
                .zip(&expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak < 3e-6, "n={n} peak={peak}");
        }
    }
}
