//! Inverse MDCT, KBD window and overlap-add for AC-3 audio blocks.
//!
//! A long block uses a 512-point IMDCT (256 coefficients). A block-switched
//! block uses two 256-point IMDCTs, one for the even coefficients and one for
//! the odd coefficients. Both paths keep the folded half transform of the
//! previous block in `delay` and assemble 256 output samples with the same
//! butterfly FFmpeg's `vector_fmul_window` performs.
//!
//! The transform itself is the standard 2N-point DFT form of the IMDCT: with
//! `M` coefficients, the pre-rotated coefficients are zero-padded to `2M`, one
//! complex FFT is taken, and each output sample is one post-rotation. That is
//! O(M log M) per block instead of the O(M^2) of the direct summation.

use std::f64::consts::PI;

/// In-place radix-2 complex FFT with precomputed twiddles.
struct Fft {
    n: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
}

impl Fft {
    fn new(n: usize) -> Self {
        let mut cos = vec![0.0f32; n / 2];
        let mut sin = vec![0.0f32; n / 2];
        for (k, (c, s)) in cos.iter_mut().zip(sin.iter_mut()).enumerate() {
            let angle = 2.0 * PI * k as f64 / n as f64;
            *c = angle.cos() as f32;
            *s = angle.sin() as f32;
        }
        Self { n, cos, sin }
    }

    /// Forward transform, `exp(-2*pi*i*k*n/N)` convention.
    fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        debug_assert_eq!(re.len(), n);
        debug_assert_eq!(im.len(), n);
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let half = len / 2;
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let wr = self.cos[k * step];
                    let wi = -self.sin[k * step];
                    let a = start + k;
                    let b = a + half;
                    let vr = re[b] * wr - im[b] * wi;
                    let vi = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - vr;
                    im[b] = im[a] - vi;
                    re[a] += vr;
                    im[a] += vi;
                }
            }
            len <<= 1;
        }
    }
}

/// IMDCT of `M` coefficients producing the first `2M` time samples.
struct Imdct {
    m: usize,
    fft: Fft,
    pre_cos: Vec<f32>,
    pre_sin: Vec<f32>,
    post_cos: Vec<f32>,
    post_sin: Vec<f32>,
}

impl Imdct {
    fn new(m: usize) -> Self {
        let mut pre_cos = vec![0.0f32; m];
        let mut pre_sin = vec![0.0f32; m];
        // Phase of the coefficient rotation: pi*(k+0.5)*(M/2+0.5)/M.
        for k in 0..m {
            let angle = PI * (k as f64 + 0.5) * (m as f64 / 2.0 + 0.5) / m as f64;
            pre_cos[k] = angle.cos() as f32;
            pre_sin[k] = angle.sin() as f32;
        }
        let mut post_cos = vec![0.0f32; 2 * m];
        let mut post_sin = vec![0.0f32; 2 * m];
        for n in 0..2 * m {
            let angle = PI * n as f64 / (2.0 * m as f64);
            post_cos[n] = angle.cos() as f32;
            post_sin[n] = angle.sin() as f32;
        }
        Self {
            m,
            fft: Fft::new(2 * m),
            pre_cos,
            pre_sin,
            post_cos,
            post_sin,
        }
    }

    /// Write the `2M` time samples into `out`.
    fn transform(&self, input: &[f32], out: &mut [f32]) {
        let m = self.m;
        let n = 2 * m;
        let mut re = [0.0f32; 512];
        let mut im = [0.0f32; 512];
        for k in 0..m {
            let x = input[k];
            re[k] = x * self.pre_cos[k];
            // Conjugate here; the positive-exponent DFT is conj(FFT(conj(x))).
            im[k] = -(x * self.pre_sin[k]);
        }
        self.fft.run(&mut re[..n], &mut im[..n]);
        for k in 0..n {
            // Z[k] = conj(FFT[k]), then y[k] = -Re(exp(i*pi*k/(2M)) * Z[k]).
            let zr = re[k];
            let zi = -im[k];
            out[k] = -(self.post_cos[k] * zr - self.post_sin[k] * zi);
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
    pub fn block(&self, coeffs: &[f32], block_switch: bool, delay: &mut [f32], out: &mut [f32]) {
        let mut half = [0.0f32; 256];
        if block_switch {
            let mut even = [0.0f32; 128];
            let mut odd = [0.0f32; 128];
            for i in 0..128 {
                even[i] = coeffs[2 * i];
                odd[i] = coeffs[2 * i + 1];
            }
            let mut te = [0.0f32; 256];
            let mut to = [0.0f32; 256];
            self.short.transform(&even, &mut te);
            self.short.transform(&odd, &mut to);
            for i in 0..64 {
                half[i] = -te[63 - i];
                half[64 + i] = te[128 + i];
            }
            for t in 0..128 {
                out[t] = delay[t] * self.window[255 - t] - half[127 - t] * self.window[t];
                out[255 - t] = delay[t] * self.window[t] + half[127 - t] * self.window[255 - t];
            }
            for i in 0..64 {
                half[i] = -to[63 - i];
                half[64 + i] = to[128 + i];
            }
            delay[..128].copy_from_slice(&half[..128]);
            return;
        }
        let mut time = [0.0f32; 512];
        self.long.transform(coeffs, &mut time);
        for i in 0..128 {
            half[i] = -time[127 - i];
            half[128 + i] = time[256 + i];
        }
        for t in 0..128 {
            out[t] = delay[t] * self.window[255 - t] - half[127 - t] * self.window[t];
            out[255 - t] = delay[t] * self.window[t] + half[127 - t] * self.window[255 - t];
            delay[t] = half[128 + t];
        }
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
    fn fft_imdct_matches_direct_sum() {
        let mut seed = 0x1234_5678u64;
        for m in [128usize, 256] {
            let mut input = vec![0.0f32; m];
            for x in &mut input {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                *x = ((seed >> 40) as f32 / 8_388_608.0) - 1.0;
            }
            let imdct = Imdct::new(m);
            let mut fast = vec![0.0f32; 2 * m];
            imdct.transform(&input, &mut fast);
            let reference = direct(&input);
            let peak = fast
                .iter()
                .zip(&reference)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak < 2e-4, "m={m} peak={peak}");
        }
    }
}
