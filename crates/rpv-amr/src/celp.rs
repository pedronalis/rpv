//! CELP building blocks shared by the narrowband and wideband decoders.
//!
//! The arithmetic keeps the reference decoder's evaluation order and its mix of single and
//! double precision (C promotes a `float` operand to `double` whenever the other operand is a
//! `double` constant), so the output follows FFmpeg's float decoders to the last bits.

/// `log2(10)`, as the reference's `exp10` helper uses it.
const LOG2_10: f64 = std::f64::consts::LOG2_10;

/// `10^x` computed as `2^(x log2 10)`.
pub fn exp10(x: f64) -> f64 {
    (LOG2_10 * x).exp2()
}

/// Sequential single precision dot product.
pub fn dot(a: &[f32], b: &[f32], len: usize) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..len {
        sum += a[i] * b[i];
    }
    sum
}

/// `out[i] = wa * a[i] + wb * b[i]`.
pub fn weighted_sum(out: &mut [f32], a: &[f32], b: &[f32], wa: f32, wb: f32, len: usize) {
    for i in 0..len {
        out[i] = wa * a[i] + wb * b[i];
    }
}

/// Fractional delay interpolation of `buf[input..]` into `buf[out..]`, in place over the same
/// buffer and in sample order: once `out[n]` is written, later taps may read it.
#[allow(clippy::too_many_arguments)]
pub fn interpolate(
    buf: &mut [f32],
    out: usize,
    input: usize,
    filter: &[f32],
    precision: usize,
    frac_pos: usize,
    filter_length: usize,
    length: usize,
) {
    for n in 0..length {
        let mut idx = 0;
        let mut v = 0.0f32;
        let mut i = 0;
        while i < filter_length {
            v += buf[input + n + i] * filter[idx + frac_pos];
            idx += precision;
            i += 1;
            v += buf[input + n - i] * filter[idx - frac_pos];
        }
        buf[out + n] = v;
    }
}

/// All-pole synthesis `out[n] = in[n] - sum(c[i - 1] * out[n - i])`; `buf[start - order..start]`
/// holds the filter memory. Four outputs per step, with the reference's operation order.
pub fn lp_synthesis(buf: &mut [f32], start: usize, coeffs: &[f32], input: &[f32], len: usize) {
    let order = coeffs.len();
    let a = coeffs[0];
    let mut b = coeffs[1];
    let mut c = coeffs[2];
    b -= coeffs[0] * coeffs[0];
    c -= coeffs[1] * coeffs[0];
    c -= coeffs[0] * b;
    let mut old0 = buf[start - 4];
    let mut old1 = buf[start - 3];
    let mut old2 = buf[start - 2];
    let mut old3 = buf[start - 1];
    let mut n = 0;
    while n + 4 <= len {
        let at = start + n;
        let mut out0 = input[n];
        let mut out1 = input[n + 1];
        let mut out2 = input[n + 2];
        let mut out3 = input[n + 3];
        out0 -= coeffs[2] * old1;
        out1 -= coeffs[2] * old2;
        out2 -= coeffs[2] * old3;
        out0 -= coeffs[1] * old2;
        out1 -= coeffs[1] * old3;
        out0 -= coeffs[0] * old3;
        let mut val = coeffs[3];
        out0 -= val * old0;
        out1 -= val * old1;
        out2 -= val * old2;
        out3 -= val * old3;
        let mut i = 5;
        while i < order {
            old3 = buf[at - i];
            val = coeffs[i - 1];
            out0 -= val * old3;
            out1 -= val * old0;
            out2 -= val * old1;
            out3 -= val * old2;
            old2 = buf[at - i - 1];
            val = coeffs[i];
            out0 -= val * old2;
            out1 -= val * old3;
            out2 -= val * old0;
            out3 -= val * old1;
            std::mem::swap(&mut old0, &mut old2);
            old1 = old3;
            i += 2;
        }
        let (tmp0, tmp1, tmp2) = (out0, out1, out2);
        out3 -= a * tmp2;
        out2 -= a * tmp1;
        out1 -= a * tmp0;
        out3 -= b * tmp1;
        out2 -= b * tmp0;
        out3 -= c * tmp0;
        buf[at] = out0;
        buf[at + 1] = out1;
        buf[at + 2] = out2;
        buf[at + 3] = out3;
        old0 = out0;
        old1 = out1;
        old2 = out2;
        old3 = out3;
        n += 4;
    }
    while n < len {
        let at = start + n;
        let mut v = input[n];
        for i in 1..=order {
            v -= coeffs[i - 1] * buf[at - i];
        }
        buf[at] = v;
        n += 1;
    }
}

/// All-zero filter `out[n] = in[n] + sum(c[i - 1] * in[n - i])`, where `input[start - order..]`
/// holds the past input.
pub fn lp_zero_synthesis(out: &mut [f32], coeffs: &[f32], input: &[f32], start: usize, len: usize) {
    for n in 0..len {
        let mut v = input[start + n];
        for i in 1..=coeffs.len() {
            v += coeffs[i - 1] * input[start + n - i];
        }
        out[n] = v;
    }
}

/// Second order pole-zero filter with gain.
pub fn order_2_transfer(
    samples: &mut [f32],
    zeros: &[f32; 2],
    poles: &[f32; 2],
    gain: f32,
    mem: &mut [f32; 2],
) {
    for sample in samples {
        let tmp = gain * *sample - poles[0] * mem[0] - poles[1] * mem[1];
        *sample = tmp + zeros[0] * mem[0] + zeros[1] * mem[1];
        mem[1] = mem[0];
        mem[0] = tmp;
    }
}

/// First order tilt compensation `s[i] -= tilt * s[i - 1]`.
pub fn tilt_compensation(mem: &mut f32, tilt: f32, samples: &mut [f32]) {
    let last = samples[samples.len() - 1];
    for i in (1..samples.len()).rev() {
        samples[i] -= tilt * samples[i - 1];
    }
    samples[0] -= tilt * *mem;
    *mem = last;
}

/// Adaptive gain control towards `speech_energy`, smoothed by `alpha`.
pub fn adaptive_gain_control(samples: &mut [f32], speech_energy: f32, alpha: f32, mem: &mut f32) {
    let energy = dot(samples, samples, samples.len());
    let mut scale = 1.0f32;
    if energy != 0.0 {
        scale = f64::from(speech_energy / energy).sqrt() as f32;
    }
    scale = (f64::from(scale) * (1.0 - f64::from(alpha))) as f32;
    let mut m = *mem;
    for sample in samples {
        m = alpha * m + scale;
        *sample *= m;
    }
    *mem = m;
}

/// Scales `v` so that its energy becomes `energy`.
pub fn scale_to_energy(v: &mut [f32], energy: f32) {
    let mut scale = dot(v, v, v.len());
    if scale != 0.0 {
        scale = f64::from(energy / scale).sqrt() as f32;
    }
    for x in v {
        *x *= scale;
    }
}

/// `out[k] = in[k] + fac * lagged[(k - lag) mod n]`, with `in` read from `out` itself.
pub fn circ_add_in_place(out: &mut [f32], lagged: &[f32], lag: usize, fac: f32, n: usize) {
    for k in 0..lag {
        out[k] += fac * lagged[n + k - lag];
    }
    for k in lag..n {
        out[k] += fac * lagged[k - lag];
    }
}

/// `out[k] = in[k] + fac * lagged[(k - lag) mod n]` into a separate output.
pub fn circ_add(out: &mut [f32], input: &[f32], lagged: &[f32], lag: usize, fac: f32, n: usize) {
    for k in 0..lag {
        out[k] = input[k] + fac * lagged[n + k - lag];
    }
    for k in lag..n {
        out[k] = input[k] + fac * lagged[k - lag];
    }
}

/// Raises each LSF to at least `spacing` above its predecessor (the first above zero).
pub fn set_min_dist_lsf(lsf: &mut [f32], spacing: f64) {
    let mut prev = 0.0f32;
    for value in lsf {
        let floor = f64::from(prev) + spacing;
        let v = f64::from(*value);
        *value = if v > floor { v } else { floor } as f32;
        prev = *value;
    }
}

/// LSF in [0, 0.5] (normalised frequency) to LSP: `cos(2 pi f)`.
pub fn lsf_to_lsp(lsp: &mut [f64], lsf: &[f32]) {
    for (p, f) in lsp.iter_mut().zip(lsf) {
        *p = (2.0 * std::f64::consts::PI * f64::from(*f)).cos();
    }
}

/// The sum or difference polynomial of an LSP vector, from every other coefficient.
fn lsp_to_poly(lsp: &[f64], offset: usize, f: &mut [f64], half: usize) {
    f[0] = 1.0;
    f[1] = -2.0 * lsp[offset];
    for i in 2..=half {
        let val = -2.0 * lsp[offset + 2 * i - 2];
        f[i] = val * f[i - 1] + 2.0 * f[i - 2];
        for j in (2..i).rev() {
            f[j] += f[j - 1] * val + f[j - 2];
        }
        f[1] += val;
    }
}

/// LSP to LP coefficients for an even order `2 * half` (the leading 1 is implicit).
pub fn lsp_to_lpc(lsp: &[f64], lpc: &mut [f32], half: usize) {
    let mut pa = [0.0f64; 11];
    let mut qa = [0.0f64; 11];
    lsp_to_poly(lsp, 0, &mut pa, half);
    lsp_to_poly(lsp, 1, &mut qa, half);
    for h in (0..half).rev() {
        let paf = pa[h + 1] + pa[h];
        let qaf = qa[h + 1] - qa[h];
        lpc[h] = (0.5 * (paf + qaf)) as f32;
        lpc[2 * half - 1 - h] = (0.5 * (paf - qaf)) as f32;
    }
}

/// ISP to LP coefficients (AMR-WB), the last ISP being the last LP coefficient.
pub fn isp_to_lpc(isp: &[f64], lp: &mut [f32], order: usize) {
    let half = order >> 1;
    let mut pa = [0.0f64; 11];
    // `qa[-1]` is zero: index 0 here.
    let mut buf = [0.0f64; 12];
    lsp_to_poly(isp, 0, &mut pa, half);
    lsp_to_poly(isp, 1, &mut buf[1..], half - 1);
    let qa = |i: isize| buf[(i + 1) as usize];
    let last = isp[order - 1];
    let mut j = order - 1;
    for i in 1..half {
        let paf = pa[i] * (1.0 + last);
        let qaf = (qa(i as isize) - qa(i as isize - 2)) * (1.0 - last);
        lp[i - 1] = ((paf + qaf) * 0.5) as f32;
        lp[j - 1] = ((paf - qaf) * 0.5) as f32;
        j -= 1;
    }
    lp[half - 1] = ((1.0 + last) * pa[half] * 0.5) as f32;
    lp[order - 1] = last as f32;
}

/// Sparse algebraic codebook vector: pulse positions and signs, plus the pitch sharpening
/// that repeats each pulse at the pitch lag.
#[derive(Clone, Copy, Default)]
pub struct Fixed {
    pub n: usize,
    pub x: [usize; 10],
    pub y: [f32; 10],
    pub no_repeat_mask: u32,
    pub pitch_lag: usize,
    pub pitch_fac: f32,
}

impl Fixed {
    /// Adds the scaled pulses (and their pitch repetitions) to `out`.
    pub fn add_to(&self, out: &mut [f32], scale: f32) {
        let size = out.len();
        for i in 0..self.n {
            let mut x = self.x[i];
            let repeats = (self.no_repeat_mask >> i) & 1 == 0;
            let mut y = self.y[i] * scale;
            if self.pitch_lag > 0 {
                loop {
                    out[x] += y;
                    y *= self.pitch_fac;
                    x += self.pitch_lag;
                    if !(x < size && repeats) {
                        break;
                    }
                }
            }
        }
    }

    /// Zeroes every position [`Fixed::add_to`] touched.
    pub fn clear(&self, out: &mut [f32]) {
        let size = out.len();
        for i in 0..self.n {
            let mut x = self.x[i];
            let repeats = (self.no_repeat_mask >> i) & 1 == 0;
            if self.pitch_lag > 0 {
                loop {
                    out[x] = 0.0;
                    x += self.pitch_lag;
                    if !(x < size && repeats) {
                        break;
                    }
                }
            }
        }
    }
}

/// Fixed codebook gain from its quantised correction factor and the MA-predicted energy;
/// shifts the prediction error history.
pub fn amr_set_fixed_gain(
    factor: f32,
    mean_energy: f32,
    prediction_error: &mut [f32; 4],
    energy_mean: f32,
    pred_table: &[f32; 4],
) -> f32 {
    let predicted = dot(pred_table, prediction_error, 4) + energy_mean;
    let divisor = if mean_energy != 0.0 { mean_energy } else { 1.0 };
    let val = f64::from(factor) * exp10(0.05 * f64::from(predicted)) / f64::from(divisor.sqrt());
    prediction_error.copy_within(1..4, 0);
    prediction_error[3] = (20.0 * f64::from(factor.log10())) as f32;
    val as f32
}

/// Clips `value` into `[min, max]` like the reference's integer clip.
pub fn clip(value: i32, min: i32, max: i32) -> i32 {
    value.clamp(min, max)
}

/// Clips `value` into `[min, max]` like the reference's float clip (NaN becomes `min`).
pub fn clipf(value: f32, min: f32, max: f32) -> f32 {
    let low = if value > min { value } else { min };
    if low > max { max } else { low }
}
