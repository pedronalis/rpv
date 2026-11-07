//! Mixed-radix FFT and inverse MDCT plans shared by the audio decoders.
//!
//! Every plan allocates its tables and scratch buffers once, at construction, so decoding a
//! frame never allocates. The FFT uses a decimation-in-time Cooley-Tukey recursion over the
//! factors 2, 3 and 5, which covers every transform length the project needs: AAC long/short
//! (2048/256), AAC 960 (1920/240), Vorbis blocks (64 to 8192), CELT (120 to 1920) and AC-3
//! (512/256). Radix-2-only transforms are a subset of the same plan.
//!
//! The inverse MDCT plans reproduce the exact layouts the decoders and FFmpeg use:
//! [`Imdct`] is the standard Vorbis form (a block's `N/2` coefficients produce `N`
//! samples), and [`HalfImdct`] is the folded AAC form (1024 coefficients produce the 1024
//! samples the filterbank consumes), matching FFmpeg's `mdct1024` inverse.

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
    scratch_re: Vec<f32>,
    scratch_im: Vec<f32>,
    /// Mixed digit-reversal permutation and radix sequence for power-of-two lengths.
    permutation: Vec<usize>,
    factors: Vec<u8>,
}

impl Fft {
    /// Builds a plan for `n` points. Length 1 is accepted.
    pub fn new(n: usize) -> Result<Self> {
        if n == 0 {
            return Err(Error::Invalid("zero-length FFT".into()));
        }
        let mut remaining = n;
        while let Some(factor) = smallest_factor(remaining) {
            if !matches!(factor, 2 | 3 | 5) {
                return Err(Error::Unsupported(format!(
                    "FFT length {n} has prime factor {factor}"
                )));
            }
            remaining /= factor;
        }
        let mut twiddle_re = vec![0.0f32; n];
        let mut twiddle_im = vec![0.0f32; n];
        for (index, (re, im)) in twiddle_re.iter_mut().zip(twiddle_im.iter_mut()).enumerate() {
            let angle = -2.0 * std::f64::consts::PI * index as f64 / n as f64;
            *re = angle.cos() as f32;
            *im = angle.sin() as f32;
        }
        let (permutation, factors) = if n.is_power_of_two() {
            let log2 = n.trailing_zeros() as usize;
            let mut factors = Vec::with_capacity(log2.div_ceil(2));
            if log2 % 2 == 1 {
                factors.push(2u8);
            }
            factors.resize(factors.len() + log2 / 2, 4u8);
            let mut permutation = vec![0usize; n];
            for (index, slot) in permutation.iter_mut().enumerate() {
                let mut value = index;
                let mut digits = [0u8; 16];
                for (stage, factor) in factors.iter().enumerate() {
                    digits[stage] = (value % *factor as usize) as u8;
                    value /= *factor as usize;
                }
                let mut reversed = 0usize;
                let mut multiplier = 1usize;
                for stage in (0..factors.len()).rev() {
                    reversed += digits[stage] as usize * multiplier;
                    multiplier *= factors[stage] as usize;
                }
                *slot = reversed;
            }
            (permutation, factors)
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(Self {
            n,
            twiddle_re,
            twiddle_im,
            out_re: vec![0.0; n],
            out_im: vec![0.0; n],
            scratch_re: vec![0.0; n],
            scratch_im: vec![0.0; n],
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
        assert_eq!(re.len(), self.n);
        assert_eq!(im.len(), self.n);
        if self.n.is_power_of_two() {
            self.process_power_of_two(re, im);
            return;
        }
        fft_rec(
            re,
            im,
            0,
            1,
            &mut self.out_re,
            &mut self.out_im,
            &mut self.scratch_re,
            &mut self.scratch_im,
            self.n,
            self.n,
            &self.twiddle_re,
            &self.twiddle_im,
        );
        re.copy_from_slice(&self.out_re);
        im.copy_from_slice(&self.out_im);
    }

    /// Iterative mixed radix-2/radix-4 path for power-of-two lengths, which covers AAC and
    /// Vorbis. Radix-4 halves the number of stages and complex multiplies.
    fn process_power_of_two(&mut self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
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
            if factor == 2 {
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
                continue;
            }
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
                    let w1r = self.twiddle_re[t1];
                    let w1i = self.twiddle_im[t1];
                    let w2r = self.twiddle_re[t2];
                    let w2i = self.twiddle_im[t2];
                    let w3r = self.twiddle_re[t3];
                    let w3i = self.twiddle_im[t3];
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
}

#[allow(clippy::too_many_arguments)]
fn fft_rec(
    src_re: &[f32],
    src_im: &[f32],
    src_at: usize,
    src_stride: usize,
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    scratch_re: &mut [f32],
    scratch_im: &mut [f32],
    n: usize,
    global: usize,
    twiddle_re: &[f32],
    twiddle_im: &[f32],
) {
    if n == 1 {
        dst_re[0] = src_re[src_at];
        dst_im[0] = src_im[src_at];
        return;
    }
    let radix = smallest_factor(n).expect("n > 1 has a factor");
    let inner = n / radix;
    for slot in 0..radix {
        let start = slot * inner;
        fft_rec(
            src_re,
            src_im,
            src_at + slot * src_stride,
            src_stride * radix,
            &mut dst_re[start..start + inner],
            &mut dst_im[start..start + inner],
            scratch_re,
            scratch_im,
            inner,
            global,
            twiddle_re,
            twiddle_im,
        );
    }
    // The combine step overwrites the sub-transform outputs in place, so keep a copy.
    scratch_re[..n].copy_from_slice(&dst_re[..n]);
    scratch_im[..n].copy_from_slice(&dst_im[..n]);

    let stage_step = global / n;
    let radix_step = global / radix;
    let mut product_re = [0.0f32; 5];
    let mut product_im = [0.0f32; 5];
    for offset in 0..inner {
        for slot in 0..radix {
            let index = (slot * offset * stage_step) % global;
            let cosine = twiddle_re[index];
            let sine = twiddle_im[index];
            let real = scratch_re[slot * inner + offset];
            let imaginary = scratch_im[slot * inner + offset];
            product_re[slot] = real * cosine - imaginary * sine;
            product_im[slot] = real * sine + imaginary * cosine;
        }
        for output in 0..radix {
            let mut real = 0.0f32;
            let mut imaginary = 0.0f32;
            for slot in 0..radix {
                let index = (slot * output * radix_step) % global;
                let cosine = twiddle_re[index];
                let sine = twiddle_im[index];
                real += product_re[slot] * cosine - product_im[slot] * sine;
                imaginary += product_re[slot] * sine + product_im[slot] * cosine;
            }
            dst_re[offset + output * inner] = real;
            dst_im[offset + output * inner] = imaginary;
        }
    }
}

/// Standard inverse MDCT: `block/2` coefficients in, `block` samples out.
///
/// This is the transform Vorbis needs. It uses a `block`-point complex FFT (half the length of
/// the former zero-padded formulation), with the pre/post rotations of the classic even/odd
/// IMDCT decomposition.
pub struct Imdct {
    block: usize,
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
/// non-redundant half of an `n`-coefficient MDCT.
///
/// The two folded sums of the direct formula are evaluated with one `2*n` complex FFT each,
/// using the odd-bin decomposition of the kernel. This is the AAC equivalent of FFmpeg's
/// `mdct_*_inv` and replaces the previous `O(n^2)` cosine table.
pub struct HalfImdct {
    n: usize,
    half: usize,
    fft: Fft,
    phase_sin: Vec<f32>,
    phase_cos: Vec<f32>,
    first_re: Vec<f32>,
    first_im: Vec<f32>,
    second_re: Vec<f32>,
    second_im: Vec<f32>,
    bins: Vec<usize>,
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
        let half = n / 2;
        let scale = 1.0 / (n as f32 * 32768.0);
        let mut phase_sin = vec![0.0f32; half];
        let mut phase_cos = vec![0.0f32; half];
        for (index, (sine, cosine)) in phase_sin.iter_mut().zip(phase_cos.iter_mut()).enumerate() {
            let angle = std::f64::consts::PI * (2 * index + 1) as f64 / (4 * n) as f64;
            *sine = angle.sin() as f32 * scale;
            *cosine = angle.cos() as f32 * scale;
        }
        let mut first_re = vec![0.0f32; n];
        let mut first_im = vec![0.0f32; n];
        let mut second_re = vec![0.0f32; n];
        let mut second_im = vec![0.0f32; n];
        for index in 0..n {
            let modulate = 2.0 * std::f64::consts::PI * index as f64 / (4 * n) as f64;
            let (modulate_re, modulate_im) = (modulate.cos() as f32, modulate.sin() as f32);
            let sign = if index & 1 == 0 { 1.0 } else { -1.0 };
            first_re[index] = sign * modulate_re;
            first_im[index] = sign * modulate_im;
            let rotate = (2 * index + 1) as f64 * 3.0 * std::f64::consts::PI / 4.0;
            let (rotate_sin, rotate_cos) = (rotate.sin() as f32, rotate.cos() as f32);
            second_re[index] = rotate_sin * modulate_re + rotate_cos * modulate_im;
            second_im[index] = rotate_sin * modulate_im - rotate_cos * modulate_re;
        }
        let len = 2 * n;
        let bins = (0..half).map(|index| (len - index) % len).collect();
        Ok(Self {
            n,
            half,
            fft: Fft::new(len)?,
            phase_sin,
            phase_cos,
            first_re,
            first_im,
            second_re,
            second_im,
            bins,
            work_re: vec![0.0; len],
            work_im: vec![0.0; len],
        })
    }

    /// Inverse folded MDCT of `n` coefficients into `n` samples.
    pub fn imdct(&mut self, input: &[f32], output: &mut [f32]) {
        assert_eq!(input.len(), self.n);
        assert_eq!(output.len(), self.n);
        let n = self.n;
        let half = self.half;

        // First folded sum: A[i] = sum_j (-1)^j x[j] sin((2j+1) alpha_i). The odd-bin
        // decomposition turns it into a length-2n DFT of a pre-modulated sequence.
        self.work_re[n..].fill(0.0);
        self.work_im[n..].fill(0.0);
        for (index, value) in input.iter().enumerate() {
            self.work_re[index] = value * self.first_re[index];
            self.work_im[index] = value * self.first_im[index];
        }
        self.fft.process(&mut self.work_re, &mut self.work_im);
        for index in 0..half {
            let bin = self.bins[index];
            output[index] = self.phase_cos[index] * self.work_im[bin]
                + self.phase_sin[index] * self.work_re[bin];
        }

        // Second folded sum: B[i] = sum_j x[j] (sin(a_j) sin((2j+1) alpha_i)
        //                                        - cos(a_j) cos((2j+1) alpha_i)).
        self.work_re[n..].fill(0.0);
        self.work_im[n..].fill(0.0);
        for (index, value) in input.iter().enumerate() {
            self.work_re[index] = value * self.second_re[index];
            self.work_im[index] = value * self.second_im[index];
        }
        self.fft.process(&mut self.work_re, &mut self.work_im);
        for index in 0..half {
            let bin = self.bins[index];
            output[half + index] = self.phase_cos[index] * self.work_im[bin]
                + self.phase_sin[index] * self.work_re[bin];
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
        for block in [8usize, 64, 256, 2048] {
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
