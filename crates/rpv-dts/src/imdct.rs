//! 32-point and 64-point inverse MDCTs used by the core QMF bank.
//!
//! The DTS synthesis bank uses the folded half transform (`N/2` subband
//! samples in, `N/2` time samples out, no extra scaling because the synthesis
//! window carries the scale). Each size evaluates the exact DST-IV folded
//! decomposition via one `M/2`-point complex FFT (16-pt for `Imdct32`, 32-pt
//! for `Imdct64`) using stack-allocated work arrays.

use std::f64::consts::PI;

#[inline]
fn fft16_forward(re: &mut [f32; 16], im: &mut [f32; 16], tw_re: &[f32; 16], tw_im: &[f32; 16]) {
    // 4x4 digit-reversal transpose.
    for d0 in 0..4usize {
        for d1 in (d0 + 1)..4usize {
            let a = d0 + 4 * d1;
            let b = d1 + 4 * d0;
            re.swap(a, b);
            im.swap(a, b);
        }
    }
    // Stage 1: radix-4 (len = 4), twiddle-free.
    for start in (0..16).step_by(4) {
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
    // Stage 2: radix-4 (len = 16, step = 1).
    for offset in 0..4 {
        let (w1r, w1i) = (tw_re[offset], tw_im[offset]);
        let (w2r, w2i) = (tw_re[2 * offset], tw_im[2 * offset]);
        let (w3r, w3i) = (tw_re[3 * offset], tw_im[3 * offset]);
        let (x0r, x0i) = (re[offset], im[offset]);
        let (a1r, a1i) = (re[offset + 4], im[offset + 4]);
        let (a2r, a2i) = (re[offset + 8], im[offset + 8]);
        let (a3r, a3i) = (re[offset + 12], im[offset + 12]);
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
        re[offset] = t0r + t2r;
        im[offset] = t0i + t2i;
        re[offset + 8] = t0r - t2r;
        im[offset + 8] = t0i - t2i;
        re[offset + 4] = t1r + t3i;
        im[offset + 4] = t1i - t3r;
        re[offset + 12] = t1r - t3i;
        im[offset + 12] = t1i + t3r;
    }
}

#[inline]
fn fft32_forward(re: &mut [f32; 32], im: &mut [f32; 32], tw_re: &[f32; 32], tw_im: &[f32; 32]) {
    const PERM32: [usize; 32] = [
        0, 16, 4, 20, 8, 24, 12, 28, 1, 17, 5, 21, 9, 25, 13, 29, 2, 18, 6, 22, 10, 26, 14, 30, 3,
        19, 7, 23, 11, 27, 15, 31,
    ];
    let mut pr = [0.0f32; 32];
    let mut pi = [0.0f32; 32];
    for (idx, &src) in PERM32.iter().enumerate() {
        pr[idx] = re[src];
        pi[idx] = im[src];
    }
    *re = pr;
    *im = pi;

    // Stage 1: radix-2 (len = 2), twiddle-free.
    for start in (0..32).step_by(2) {
        let (e_r, e_i) = (re[start], im[start]);
        let (o_r, o_i) = (re[start + 1], im[start + 1]);
        re[start] = e_r + o_r;
        im[start] = e_i + o_i;
        re[start + 1] = e_r - o_r;
        im[start + 1] = e_i - o_i;
    }

    // Stage 2: radix-4 (len = 8, quarter = 2, step = 4).
    for start in (0..32).step_by(8) {
        for offset in 0..2 {
            let i0 = start + offset;
            let i1 = i0 + 2;
            let i2 = i1 + 2;
            let i3 = i2 + 2;
            let t = offset * 4;
            let (w1r, w1i) = (tw_re[t], tw_im[t]);
            let (w2r, w2i) = (tw_re[2 * t], tw_im[2 * t]);
            let (w3r, w3i) = (tw_re[3 * t], tw_im[3 * t]);
            let (x0r, x0i) = (re[i0], im[i0]);
            let (a1r, a1i) = (re[i1], im[i1]);
            let (a2r, a2i) = (re[i2], im[i2]);
            let (a3r, a3i) = (re[i3], im[i3]);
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
            re[i0] = t0r + t2r;
            im[i0] = t0i + t2i;
            re[i2] = t0r - t2r;
            im[i2] = t0i - t2i;
            re[i1] = t1r + t3i;
            im[i1] = t1i - t3r;
            re[i3] = t1r - t3i;
            im[i3] = t1i + t3r;
        }
    }

    // Stage 3: radix-4 (len = 32, quarter = 8, step = 1).
    for offset in 0..8 {
        let (w1r, w1i) = (tw_re[offset], tw_im[offset]);
        let (w2r, w2i) = (tw_re[2 * offset], tw_im[2 * offset]);
        let (w3r, w3i) = (tw_re[3 * offset], tw_im[3 * offset]);
        let (x0r, x0i) = (re[offset], im[offset]);
        let (a1r, a1i) = (re[offset + 8], im[offset + 8]);
        let (a2r, a2i) = (re[offset + 16], im[offset + 16]);
        let (a3r, a3i) = (re[offset + 24], im[offset + 24]);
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
        re[offset] = t0r + t2r;
        im[offset] = t0i + t2i;
        re[offset + 16] = t0r - t2r;
        im[offset + 16] = t0i - t2i;
        re[offset + 8] = t1r + t3i;
        im[offset + 8] = t1i - t3r;
        re[offset + 24] = t1r - t3i;
        im[offset + 24] = t1i + t3r;
    }
}

pub struct Imdct32 {
    rot_cos: [f32; 16],
    rot_sin: [f32; 16],
    tw_re: [f32; 16],
    tw_im: [f32; 16],
}

impl Imdct32 {
    pub fn new() -> Self {
        let mut rot_cos = [0.0f32; 16];
        let mut rot_sin = [0.0f32; 16];
        for idx in 0..16 {
            let angle = -PI * (idx as f64 + 0.125) / 32.0;
            let (s, c) = angle.sin_cos();
            rot_cos[idx] = c as f32;
            rot_sin[idx] = s as f32;
        }
        let mut tw_re = [0.0f32; 16];
        let mut tw_im = [0.0f32; 16];
        for idx in 0..16 {
            let angle = -2.0 * PI * idx as f64 / 16.0;
            let (s, c) = angle.sin_cos();
            tw_re[idx] = c as f32;
            tw_im[idx] = s as f32;
        }
        Self {
            rot_cos,
            rot_sin,
            tw_re,
            tw_im,
        }
    }

    pub fn transform(&self, input: &[f32; 32], out: &mut [f32; 32]) {
        let mut re = [0.0f32; 16];
        let mut im = [0.0f32; 16];
        for idx in 0..16 {
            let a = -input[31 - 2 * idx];
            let b = input[2 * idx];
            let c = self.rot_cos[idx];
            let s = self.rot_sin[idx];
            re[idx] = a * c - b * s;
            im[idx] = a * s + b * c;
        }
        fft16_forward(&mut re, &mut im, &self.tw_re, &self.tw_im);
        for k in 0..16 {
            let a = re[k];
            let b = im[k];
            let c = self.rot_cos[k];
            let s = self.rot_sin[k];
            out[2 * k] = a * c - b * s;
            out[31 - 2 * k] = a * s + b * c;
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
    rot_cos: [f32; 32],
    rot_sin: [f32; 32],
    tw_re: [f32; 32],
    tw_im: [f32; 32],
}

impl Imdct64 {
    pub fn new() -> Self {
        let mut rot_cos = [0.0f32; 32];
        let mut rot_sin = [0.0f32; 32];
        for idx in 0..32 {
            let angle = -PI * (idx as f64 + 0.125) / 64.0;
            let (s, c) = angle.sin_cos();
            rot_cos[idx] = c as f32;
            rot_sin[idx] = s as f32;
        }
        let mut tw_re = [0.0f32; 32];
        let mut tw_im = [0.0f32; 32];
        for idx in 0..32 {
            let angle = -2.0 * PI * idx as f64 / 32.0;
            let (s, c) = angle.sin_cos();
            tw_re[idx] = c as f32;
            tw_im[idx] = s as f32;
        }
        Self {
            rot_cos,
            rot_sin,
            tw_re,
            tw_im,
        }
    }

    pub fn transform(&self, input: &[f32; 64], out: &mut [f32; 64]) {
        let mut re = [0.0f32; 32];
        let mut im = [0.0f32; 32];
        for idx in 0..32 {
            let a = -input[63 - 2 * idx];
            let b = input[2 * idx];
            let c = self.rot_cos[idx];
            let s = self.rot_sin[idx];
            re[idx] = a * c - b * s;
            im[idx] = a * s + b * c;
        }
        fft32_forward(&mut re, &mut im, &self.tw_re, &self.tw_im);
        for k in 0..32 {
            let a = re[k];
            let b = im[k];
            let c = self.rot_cos[k];
            let s = self.rot_sin[k];
            out[2 * k] = a * c - b * s;
            out[63 - 2 * k] = a * s + b * c;
        }
    }
}

impl Default for Imdct64 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imdct32_matches_direct_cosine_sum() {
        let plan = Imdct32::new();
        let mut input = [0.0f32; 32];
        for (i, v) in input.iter_mut().enumerate() {
            *v = ((i as f32 + 1.0) * 0.37).sin() * 10.0;
        }
        let mut actual = [0.0f32; 32];
        plan.transform(&input, &mut actual);
        for (n, &got) in actual.iter().enumerate() {
            let (factor, second) = if n < 16 {
                ((63 - 2 * n) as f64, false)
            } else {
                ((97 + 2 * (n - 16)) as f64, true)
            };
            let mut sum = 0.0f64;
            for (k, &x) in input.iter().enumerate() {
                let angle = PI * (2.0 * k as f64 + 1.0) * factor / 128.0;
                sum += f64::from(x) * angle.cos();
            }
            let expected = (if second { -sum } else { sum }) as f32;
            let diff = (got - expected).abs();
            assert!(
                diff < 1e-4,
                "n={n}: got={got}, expected={expected}, diff={diff}"
            );
        }
    }

    #[test]
    fn imdct64_matches_direct_cosine_sum() {
        let plan = Imdct64::new();
        let mut input = [0.0f32; 64];
        for (i, v) in input.iter_mut().enumerate() {
            *v = ((i as f32 + 1.0) * 0.23).cos() * 10.0;
        }
        let mut actual = [0.0f32; 64];
        plan.transform(&input, &mut actual);
        for (n, &got) in actual.iter().enumerate() {
            let (factor, second) = if n < 32 {
                ((127 - 2 * n) as f64, false)
            } else {
                ((193 + 2 * (n - 32)) as f64, true)
            };
            let mut sum = 0.0f64;
            for (k, &x) in input.iter().enumerate() {
                let angle = PI * (2.0 * k as f64 + 1.0) * factor / 256.0;
                sum += f64::from(x) * angle.cos();
            }
            let expected = (if second { -sum } else { sum }) as f32;
            let diff = (got - expected).abs();
            assert!(
                diff < 1e-4,
                "n={n}: got={got}, expected={expected}, diff={diff}"
            );
        }
    }
}
