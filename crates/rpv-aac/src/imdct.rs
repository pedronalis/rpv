//! Inverse MDCT and window overlap-add, following the AAC filterbank layout.
//!
//! FFmpeg's inverse MDCT (`av_tx`, float MDCT, scale 1/len) produces the
//! non-redundant half of the transform folded as two interleaved sums. The
//! decoder then combines it with the saved half of the previous frame using
//! the sine/KBD window. Replicating that layout keeps the time-domain output
//! bit-comparable with the oracle.

pub struct Transform {
    m: usize,
    half: usize,
    down: Vec<f32>,
    up: Vec<f32>,
}

impl Transform {
    pub fn new(m: usize) -> Self {
        let half = m / 2;
        let phase = std::f64::consts::PI / (4.0 * m as f64);
        let mut down = vec![0.0f32; half * m];
        let mut up = vec![0.0f32; half * m];
        for i in 0..half {
            let i_d = phase * (4 * half - 2 * i - 1) as f64;
            let i_u = phase * (3 * m + 2 * i + 1) as f64;
            for j in 0..m {
                let a = (2 * j + 1) as f64;
                down[i * m + j] = (a * i_d).cos() as f32;
                up[i * m + j] = (a * i_u).cos() as f32;
            }
        }
        Self {
            m,
            half,
            down,
            up,
        }
    }

    /// Inverse MDCT of `m` coefficients into `m` output samples.
    pub fn imdct(&self, input: &[f32], out: &mut [f32]) {
        let m = self.m;
        debug_assert_eq!(input.len(), m);
        debug_assert_eq!(out.len(), m);
        let scale = 1.0f32 / (m as f32 * 32768.0);
        for i in 0..self.half {
            let row_d = &self.down[i * m..(i + 1) * m];
            let row_u = &self.up[i * m..(i + 1) * m];
            let mut sum_d = 0.0f32;
            let mut sum_u = 0.0f32;
            for j in 0..m {
                sum_d += input[j] * row_d[j];
                sum_u += input[j] * row_u[j];
            }
            out[i] = sum_d * scale;
            out[i + self.half] = -sum_u * scale;
        }
    }
}

/// A rising half window of `n` samples.
#[derive(Clone)]
pub struct HalfWindow {
    pub sine: Vec<f32>,
    pub kbd: Vec<f32>,
}

impl HalfWindow {
    pub fn new(n: usize) -> Self {
        let mut sine = vec![0.0f32; n];
        for (i, value) in sine.iter_mut().enumerate() {
            *value = (((i as f64 + 0.5) * std::f64::consts::PI / (2.0 * n as f64)).sin()) as f32;
        }
        let mut kbd = vec![0.0f32; n];
        let alpha = if n >= 512 { 4.0 } else { 6.0 };
        kbd_window(&mut kbd, alpha);
        Self { sine, kbd }
    }

    pub fn get(&self, kbd_shape: bool) -> &[f32] {
        if kbd_shape { &self.kbd } else { &self.sine }
    }
}

fn kbd_window(window: &mut [f32], alpha: f64) {
    let n = window.len();
    let alpha2 = 4.0 * (alpha * std::f64::consts::PI / n as f64).powi(2);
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
        sum += if i <= n / 2 {
            temp[i]
        } else {
            temp[n - i]
        };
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

pub struct WindowSet {
    pub long: HalfWindow,
    pub short: HalfWindow,
}

impl WindowSet {
    pub fn new(m: usize) -> Self {
        Self {
            long: HalfWindow::new(m),
            short: HalfWindow::new(m / 8),
        }
    }
}

/// `vector_fmul_window` from FFmpeg's float DSP: windowed overlap with the
/// time-domain alias rotation of the MDCT.
pub fn fmul_window(
    dst: &mut [f32],
    dst_off: usize,
    src0: &[f32],
    src1: &[f32],
    win: &[f32],
    len: usize,
) {
    for a in 0..len {
        let j = len - 1 - a;
        let s0 = src0[a];
        let s1 = src1[j];
        let wi = win[a];
        let wj = win[2 * len - 1 - a];
        dst[dst_off + a] = s0 * wj - s1 * wi;
        dst[dst_off + 2 * len - 1 - a] = s0 * wi + s1 * wj;
    }
}
