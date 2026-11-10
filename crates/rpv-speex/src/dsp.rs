//! Filters and vector helpers shared by the narrowband and sub-band decoders. Each keeps the
//! single-precision operation order of FFmpeg's `speexdec.c`, which is what makes the output
//! bit exact with it.

use crate::tables::SHIFT_FILT;

/// The decoder's linear congruential generator, turned into a uniform value in
/// `[-0.5, 0.5) * std` through the float mantissa.
pub(crate) fn rand(std: f32, seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let mut value = f32::from_bits(0x3f80_0000 | (0x007f_ffff & *seed));
    value -= 1.5;
    value * std
}

pub(crate) fn rms(x: &[f32]) -> f32 {
    let mut sum = 0f32;
    for v in x {
        sum += v * v;
    }
    (0.1 + sum / x.len() as f32).sqrt()
}

/// Bandwidth expansion: `out[i] = gamma^(i+1) * lpc[i]`.
pub(crate) fn bw_lpc(gamma: f32, lpc: &[f32], out: &mut [f32]) {
    let mut factor = gamma;
    for (o, a) in out.iter_mut().zip(lpc) {
        *o = factor * a;
        factor *= gamma;
    }
}

/// All-pole synthesis `1 / A(z)` in transposed direct form; `mem` holds `den.len()` values.
pub(crate) fn iir(x: &[f32], den: &[f32], y: &mut [f32], mem: &mut [f32]) {
    let order = den.len();
    for (yi, &xi) in y.iter_mut().zip(x) {
        let out = xi + mem[0];
        let negated = -out;
        for j in 0..order - 1 {
            mem[j] = mem[j + 1] + den[j] * negated;
        }
        mem[order - 1] = den[order - 1] * negated;
        *yi = out;
    }
}

/// [`iir`] in place.
pub(crate) fn iir_in_place(buf: &mut [f32], den: &[f32], mem: &mut [f32]) {
    let order = den.len();
    for v in buf.iter_mut() {
        let out = *v + mem[0];
        let negated = -out;
        for j in 0..order - 1 {
            mem[j] = mem[j + 1] + den[j] * negated;
        }
        mem[order - 1] = den[order - 1] * negated;
        *v = out;
    }
}

/// The narrowband output high-pass (second-order, about 100 Hz at 8 kHz).
pub(crate) fn highpass(buf: &mut [f32], mem: &mut [f32; 2]) {
    const DEN: [f32; 3] = [1.0, -1.92683, 0.93071];
    const NUM: [f32; 3] = [0.96446, -1.92879, 0.96446];
    for v in buf.iter_mut() {
        let x = *v;
        let y = NUM[0] * x + mem[0];
        mem[0] = mem[1] + NUM[1] * x + -DEN[1] * y;
        mem[1] = NUM[2] * x + -DEN[2] * y;
        *v = y;
    }
}

/// Zeroes non-normal and tiny values and clamps the rest.
pub(crate) fn sanitize(v: &mut [f32], min: f32, max: f32) {
    for x in v.iter_mut() {
        *x = if !x.is_normal() || x.abs() < 1e-8 {
            0.0
        } else {
            x.clamp(min, max)
        };
    }
}

/// Dot product summed in blocks of eight; `len` is a multiple of 8.
pub(crate) fn inner(x: &[f32], y: &[f32], len: usize) -> f32 {
    let mut sum = 0f32;
    for (a, b) in x[..len]
        .as_chunks::<8>()
        .0
        .iter()
        .zip(y[..len].as_chunks::<8>().0)
    {
        let mut part = 0f32;
        for k in 0..8 {
            part += a[k] * b[k];
        }
        sum += part;
    }
    sum
}

fn at(base: usize, offset: isize) -> usize {
    base.checked_add_signed(offset)
        .expect("excitation index inside the history buffer")
}

/// Fractional-delay copy of the excitation one (possibly negative) period away: picks the
/// best of 28 quarter-sample shifts around `pitch` by correlation and writes `len` samples.
fn interp_pitch(exc: &[f32], base: usize, interp: &mut [f32], pitch: isize, len: usize) {
    let mut corr = [[0f32; 7]; 4];
    let here = &exc[base..];
    for (i, c) in corr[0].iter_mut().enumerate() {
        *c = inner(here, &exc[at(base, -pitch - 3 + i as isize)..], len);
    }
    for i in 0..3 {
        for j in 0..7usize {
            let i1 = 3usize.saturating_sub(j);
            let i2 = (10 - j).min(7);
            let mut sum = 0f32;
            for k in i1..i2 {
                sum += SHIFT_FILT[i][k] * corr[0][j + k - 3];
            }
            corr[i + 1][j] = sum;
        }
    }
    let (mut best_i, mut best_j) = (0, 0);
    let mut best = corr[0][0];
    for (i, row) in corr.iter().enumerate() {
        for (j, &c) in row.iter().enumerate() {
            if c > best {
                best = c;
                best_i = i;
                best_j = j;
            }
        }
    }
    let lag = pitch - best_j as isize + 3;
    for (i, out) in interp[..len].iter_mut().enumerate() {
        let start = i as isize - lag;
        *out = if best_i > 0 {
            let mut sum = 0f32;
            for k in 0..7 {
                sum += exc[at(base, start + k as isize - 3)] * SHIFT_FILT[best_i - 1][k];
            }
            sum
        } else {
            exc[at(base, start)]
        };
    }
}

/// The perceptual enhancer's comb filter over 80 excitation samples at `exc[base..]`: adds
/// the excitation one pitch period back and one period ahead (or two back for long
/// periods), weighted by their correlation, then restores the original energy.
pub(crate) fn multicomb(
    exc: &[f32],
    base: usize,
    out: &mut [f32],
    pitch: usize,
    max_pitch: usize,
    comb_gain: f32,
) {
    const NSF: usize = 80;
    let mut iexc = [0f32; 2 * NSF];
    let pitch_i = pitch as isize;
    interp_pitch(exc, base, &mut iexc[..NSF], pitch_i, NSF);
    let second = if pitch > max_pitch {
        2 * pitch_i
    } else {
        -pitch_i
    };
    interp_pitch(exc, base, &mut iexc[NSF..], second, NSF);
    let x = &exc[base..base + NSF];
    let iexc0_mag = (1000.0 + inner(&iexc, &iexc, NSF)).sqrt();
    let iexc1_mag = (1000.0 + inner(&iexc[NSF..], &iexc[NSF..], NSF)).sqrt();
    let exc_mag = (1.0 + inner(x, x, NSF)).sqrt();
    let corr0 = inner(&iexc, x, NSF);
    let corr1 = inner(&iexc[NSF..], x, NSF);
    let pgain1 = if corr0 > iexc0_mag * exc_mag {
        1.0
    } else {
        (corr0 / exc_mag) / iexc0_mag
    };
    let pgain2 = if corr1 > iexc1_mag * exc_mag {
        1.0
    } else {
        (corr1 / exc_mag) / iexc1_mag
    };
    let gg1 = exc_mag / iexc0_mag;
    let gg2 = exc_mag / iexc1_mag;
    let (c1, c2) = if comb_gain > 0.0 {
        let c1 = 0.4 * comb_gain + 0.07;
        (c1, 0.5 + 1.72 * (c1 - 0.07))
    } else {
        (0.0, 0.0)
    };
    let g1 = c1 / (1.0 - c2 * pgain1 * pgain1).max(c1);
    let g2 = c1 / (1.0 - c2 * pgain2 * pgain2).max(c1);
    let (gain0, gain1) = if pitch > max_pitch {
        (0.7 * g1 * gg1, 0.3 * g2 * gg2)
    } else {
        (0.6 * g1 * gg1, 0.6 * g2 * gg2)
    };
    for i in 0..NSF {
        out[i] = x[i] + (gain0 * iexc[i]) + (gain1 * iexc[i + NSF]);
    }
    let new_ener = rms(&out[..NSF]).max(1.0);
    let old_ener = rms(x).max(1.0).min(new_ener);
    let gain = old_ener / new_ener;
    for v in &mut out[..NSF] {
        *v *= gain;
    }
}

/// Linear LSP interpolation for one sub-frame, then the stability margins.
pub(crate) fn lsp_interpolate(
    old: &[f32],
    new: &[f32],
    lsp: &mut [f32],
    subframe: usize,
    subframes: usize,
    margin: f32,
) {
    let len = lsp.len();
    let t = (1.0 + subframe as f32) / subframes as f32;
    // FFmpeg's M_PI - margin is a double narrowed to float.
    let top = (std::f64::consts::PI - f64::from(margin)) as f32;
    for i in 0..len {
        let v = (1.0 - t) * old[i] + t * new[i];
        lsp[i] = v.max(margin).min(top);
    }
    for i in 1..len - 1 {
        lsp[i] = lsp[i].max(lsp[i - 1] + margin);
        if lsp[i] > lsp[i + 1] - margin {
            lsp[i] = 0.5 * (lsp[i] + lsp[i + 1] - margin);
        }
    }
}

/// LSP to LPC by expanding P(z) and Q(z) as cascades of second-order sections.
pub(crate) fn lsp_to_lpc(freq: &[f32], ak: &mut [f32]) {
    let order = freq.len();
    let m = order / 2;
    let mut wp = [0f32; 42];
    let mut x = [0f32; 10];
    for (xi, f) in x.iter_mut().zip(freq) {
        *xi = -f.cos();
    }
    let (mut xin1, mut xin2) = (1f32, 1f32);
    for j in 0..=order {
        let mut n0 = 0;
        for i in 0..m {
            n0 = i * 4;
            let xout1 = xin1 + 2.0 * x[2 * i] * wp[n0] + wp[n0 + 1];
            let xout2 = xin2 + 2.0 * x[2 * i + 1] * wp[n0 + 2] + wp[n0 + 3];
            wp[n0 + 1] = wp[n0];
            wp[n0 + 3] = wp[n0 + 2];
            wp[n0] = xin1;
            wp[n0 + 2] = xin2;
            xin1 = xout1;
            xin2 = xout2;
        }
        let xout1 = xin1 + wp[n0 + 4];
        let xout2 = xin2 - wp[n0 + 5];
        if j > 0 {
            ak[j - 1] = (xout1 + xout2) * 0.5;
        }
        wp[n0 + 4] = xin1;
        wp[n0 + 5] = xin2;
        xin1 = 0.0;
        xin2 = 0.0;
    }
}

/// Split-codebook innovation: `count` sub-vectors of `size` samples, each an optional sign
/// bit and a `bits`-bit shape index, added to `exc` at 1/32 scale.
pub(crate) struct SplitCodebook {
    pub size: usize,
    pub count: usize,
    pub shapes: &'static [i8],
    pub bits: u32,
    pub signed: bool,
}

impl SplitCodebook {
    pub fn unquant(&self, exc: &mut [f32], bits: &mut crate::bits::Bits) {
        let mut signs = [false; 10];
        let mut index = [0usize; 10];
        for i in 0..self.count {
            signs[i] = self.signed && bits.read1();
            index[i] = bits.read(self.bits) as usize;
        }
        for i in 0..self.count {
            let s = if signs[i] { -1f32 } else { 1f32 };
            let shape = &self.shapes[index[i] * self.size..][..self.size];
            for (e, &c) in exc[self.size * i..][..self.size].iter_mut().zip(shape) {
                *e += s * 0.03125 * f32::from(c);
            }
        }
    }
}

/// The QMF synthesis that merges the low band `out[..n/2]` and the high band `out[n/2..n]`
/// into `n` samples at twice the rate, with the 64-tap prototype `h`.
pub(crate) fn qmf_synth(
    out: &mut [f32],
    n: usize,
    h: &[f32; 64],
    mem1: &mut [f32; 64],
    mem2: &mut [f32; 64],
) {
    const M2: usize = 32;
    let n2 = n / 2;
    let mut xx1 = [0f32; 352];
    let mut xx2 = [0f32; 352];
    for i in 0..n2 {
        xx1[i] = out[n2 - 1 - i];
        xx2[i] = out[n - 1 - i];
    }
    for i in 0..M2 {
        xx1[n2 + i] = mem1[2 * i + 1];
        xx2[n2 + i] = mem2[2 * i + 1];
    }
    for i in (0..n2).step_by(2) {
        let (mut y0, mut y1, mut y2, mut y3) = (0f32, 0f32, 0f32, 0f32);
        let mut x10 = xx1[n2 - 2 - i];
        let mut x20 = xx2[n2 - 2 - i];
        for j in (0..M2).step_by(2) {
            let (mut a0, mut a1) = (h[2 * j], h[2 * j + 1]);
            let x11 = xx1[n2 - 1 + j - i];
            let x21 = xx2[n2 - 1 + j - i];
            y0 += a0 * (x11 - x21);
            y1 += a1 * (x11 + x21);
            y2 += a0 * (x10 - x20);
            y3 += a1 * (x10 + x20);
            a0 = h[2 * j + 2];
            a1 = h[2 * j + 3];
            x10 = xx1[n2 + j - i];
            x20 = xx2[n2 + j - i];
            y0 += a0 * (x10 - x20);
            y1 += a1 * (x10 + x20);
            y2 += a0 * (x11 - x21);
            y3 += a1 * (x11 + x21);
        }
        out[2 * i] = 2.0 * y0;
        out[2 * i + 1] = 2.0 * y1;
        out[2 * i + 2] = 2.0 * y2;
        out[2 * i + 3] = 2.0 * y3;
    }
    for i in 0..M2 {
        mem1[2 * i + 1] = xx1[i];
        mem2[2 * i + 1] = xx2[i];
    }
}
