//! Packet-loss concealment for the CELT stage.
//!
//! The reference decoder (libopus, `celt_decode_lost`) hides a lost frame in one of two ways,
//! chosen by how long the loss has lasted:
//!
//! * The first few lost frames are extrapolated from the pitch period of the last decoded
//!   signal: the last 21.3 ms of history are whitened with a 24th-order LPC filter, the
//!   excitation of the last pitch period is repeated with a decaying gain, and the signal is
//!   filtered again through the same LPC synthesis filter.
//! * After 100 ms of loss (or when the decoder lost the pitch state, or in a hybrid frame) the
//!   frame becomes noise: the band energies decay towards the background level and a random
//!   normalized spectrum is synthesized, so the concealment does not hold a tonal pitch for
//!   ever.
//!
//! The code follows the float path of the reference implementation. The filter recursions keep
//! the reference order of operations so the concealment stays stable and close to libopus.

use super::CeltDecoder;
use super::tables::{DECODE_BUFFER_SIZE, EBANDS, NB_EBANDS, OVERLAP};

/// Longest pitch period the concealment searches for, in 48 kHz samples (15 ms).
pub(super) const PLC_PITCH_LAG_MAX: usize = 720;
/// Shortest pitch period (about 2.08 ms), in 48 kHz samples.
pub(super) const PLC_PITCH_LAG_MIN: usize = 100;
/// History used by the LPC analysis and by the pitch extrapolation.
pub(super) const MAX_PERIOD: usize = 1024;
/// Order of the LPC analysis filter used by the concealment.
pub(super) const CELT_LPC_ORDER: usize = 24;

fn frac_div32(a: f32, b: f32) -> f32 {
    a / b
}

fn celt_sqrt(x: f32) -> f32 {
    x.sqrt()
}

fn inner_prod(a: &[f32], b: &[f32], len: usize) -> f32 {
    let mut sum = 0.0f32;
    for index in 0..len {
        sum += a[index] * b[index];
    }
    sum
}

/// `_celt_autocorr` of `celt_lpc.c` in the float domain.
pub(super) fn autocorr(
    x: &[f32],
    ac: &mut [f32],
    window: Option<&[f32]>,
    overlap: usize,
    lag: usize,
    n: usize,
) {
    let mut xx = x[..n].to_vec();
    let xptr: &[f32] = if let Some(window) = window {
        if overlap > 0 {
            for index in 0..overlap {
                xx[index] *= window[index];
                xx[n - index - 1] *= window[index];
            }
            &xx
        } else {
            &x[..n]
        }
    } else {
        &x[..n]
    };
    let fast_n = n - lag;
    for k in 0..=lag {
        let mut sum = inner_prod(xptr, &xptr[k..], fast_n);
        let mut d = 0.0f32;
        for i in k + fast_n..n {
            d += xptr[i] * xptr[i - k];
        }
        sum += d;
        ac[k] = sum;
    }
}

/// Levinson-Durbin recursion (`_celt_lpc` of `celt_lpc.c`, float path).
pub(super) fn celt_lpc(lpc: &mut [f32], ac: &[f32], order: usize) {
    for value in lpc[..order].iter_mut() {
        *value = 0.0;
    }
    let mut error = ac[0];
    if ac[0] > 1e-10 {
        for i in 0..order {
            let mut rr = 0.0f32;
            for j in 0..i {
                rr += lpc[j] * ac[i - j];
            }
            rr += ac[i + 1];
            let r = -frac_div32(rr, error);
            lpc[i] = r;
            for j in 0..(i + 1) >> 1 {
                let tmp1 = lpc[j];
                let tmp2 = lpc[i - 1 - j];
                lpc[j] = tmp1 + r * tmp2;
                lpc[i - 1 - j] = tmp2 + r * tmp1;
            }
            error -= r * r * error;
            if error <= 0.001 * ac[0] {
                break;
            }
        }
    }
}

/// 5-tap FIR with unit leading coefficient (`celt_fir5` of `pitch.c`).
fn fir5(x: &mut [f32], num: &[f32; 5], n: usize) {
    let (n0, n1, n2, n3, n4) = (num[0], num[1], num[2], num[3], num[4]);
    let mut mem = [0.0f32; 5];
    for value in x[..n].iter_mut() {
        let input = *value;
        let mut sum = input;
        sum += n0 * mem[0];
        sum += n1 * mem[1];
        sum += n2 * mem[2];
        sum += n3 * mem[3];
        sum += n4 * mem[4];
        mem[4] = mem[3];
        mem[3] = mem[2];
        mem[2] = mem[1];
        mem[1] = mem[0];
        mem[0] = input;
        *value = sum;
    }
}

fn find_best_pitch(
    xcorr: &[f32],
    y: &[f32],
    len: usize,
    max_pitch: usize,
    best_pitch: &mut [usize; 2],
) {
    let mut syy = 1.0f32;
    let mut best_num = [-1.0f32; 2];
    let mut best_den = [0.0f32; 2];
    best_pitch[0] = 0;
    best_pitch[1] = 1;
    syy += y[..len].iter().map(|value| value * value).sum::<f32>();
    for i in 0..max_pitch {
        if xcorr[i] > 0.0 {
            let xcorr16 = xcorr[i] * 1e-12;
            let num = xcorr16 * xcorr16;
            if num * best_den[1] > best_num[1] * syy {
                if num * best_den[0] > best_num[0] * syy {
                    best_num[1] = best_num[0];
                    best_den[1] = best_den[0];
                    best_pitch[1] = best_pitch[0];
                    best_num[0] = num;
                    best_den[0] = syy;
                    best_pitch[0] = i;
                } else {
                    best_num[1] = num;
                    best_den[1] = syy;
                    best_pitch[1] = i;
                }
            }
        }
        syy += y[i + len] * y[i + len] - y[i] * y[i];
        syy = syy.max(1.0);
    }
}

/// `pitch_search` of `celt/pitch.c`, float path.
fn pitch_search(x_lp: &[f32], y: &[f32], len: usize, max_pitch: usize) -> usize {
    let lag = len + max_pitch;
    let mut x_lp4 = vec![0.0f32; len >> 2];
    let mut y_lp4 = vec![0.0f32; lag >> 2];
    for j in 0..len >> 2 {
        x_lp4[j] = x_lp[2 * j];
    }
    for j in 0..lag >> 2 {
        y_lp4[j] = y[2 * j];
    }
    let mut xcorr = vec![0.0f32; max_pitch >> 1];
    let coarse_len = len >> 2;
    let coarse_max = max_pitch >> 2;
    for i in 0..coarse_max {
        let mut sum = 0.0f32;
        for j in 0..coarse_len {
            sum += x_lp4[j] * y_lp4[i + j];
        }
        xcorr[i] = sum;
    }
    let mut best_pitch = [0usize; 2];
    find_best_pitch(&xcorr, &y_lp4, coarse_len, coarse_max, &mut best_pitch);

    let half_len = len >> 1;
    let half_max = max_pitch >> 1;
    for i in 0..half_max {
        xcorr[i] = 0.0;
        let d0 = i as i32 - 2 * best_pitch[0] as i32;
        let d1 = i as i32 - 2 * best_pitch[1] as i32;
        if d0.abs() > 2 && d1.abs() > 2 {
            continue;
        }
        let sum = inner_prod(x_lp, &y[i..], half_len);
        xcorr[i] = sum.max(-1.0);
    }
    find_best_pitch(&xcorr, y, half_len, half_max, &mut best_pitch);

    let offset = if best_pitch[0] > 0 && best_pitch[0] < half_max - 1 {
        let a = xcorr[best_pitch[0] - 1];
        let b = xcorr[best_pitch[0]];
        let c = xcorr[best_pitch[0] + 1];
        if c - a > 0.7 * (b - a) {
            1i32
        } else if a - c > 0.7 * (b - c) {
            -1i32
        } else {
            0
        }
    } else {
        0
    };
    (2 * best_pitch[0] as i32 - offset) as usize
}

/// `pitch_downsample` of `celt/pitch.c`, float path.
fn pitch_downsample(decode_mem: &[Vec<f32>; 2], channels: usize, x_lp: &mut [f32]) {
    let len = DECODE_BUFFER_SIZE;
    for i in 1..len >> 1 {
        x_lp[i] = 0.25 * decode_mem[0][2 * i - 1]
            + 0.25 * decode_mem[0][2 * i + 1]
            + 0.5 * decode_mem[0][2 * i];
    }
    x_lp[0] = 0.25 * decode_mem[0][1] + 0.5 * decode_mem[0][0];
    if channels == 2 {
        for i in 1..len >> 1 {
            x_lp[i] += 0.25 * decode_mem[1][2 * i - 1]
                + 0.25 * decode_mem[1][2 * i + 1]
                + 0.5 * decode_mem[1][2 * i];
        }
        x_lp[0] += 0.25 * decode_mem[1][1] + 0.5 * decode_mem[1][0];
    }
    let mut ac = [0.0f32; 5];
    autocorr(x_lp, &mut ac, None, 0, 4, len >> 1);
    ac[0] *= 1.0001;
    for (i, value) in ac.iter_mut().enumerate().take(5).skip(1) {
        *value -= *value * (0.008 * i as f32) * (0.008 * i as f32);
    }
    let mut lpc = [0.0f32; 4];
    celt_lpc(&mut lpc, &ac, 4);
    let mut tmp = 1.0f32;
    for value in lpc.iter_mut() {
        tmp *= 0.9;
        *value *= tmp;
    }
    let lpc2 = [
        lpc[0] + 0.8,
        lpc[1] + 0.8 * lpc[0],
        lpc[2] + 0.8 * lpc[1],
        lpc[3] + 0.8 * lpc[2],
        0.8 * lpc[3],
    ];
    fir5(x_lp, &lpc2, len >> 1);
}

/// `celt_plc_pitch_search` of `celt_decoder.c`.
fn plc_pitch_search(decode_mem: &[Vec<f32>; 2], channels: usize) -> usize {
    let mut x_lp = vec![0.0f32; DECODE_BUFFER_SIZE >> 1];
    pitch_downsample(decode_mem, channels, &mut x_lp);
    let pitch = pitch_search(
        &x_lp[PLC_PITCH_LAG_MAX >> 1..],
        &x_lp,
        DECODE_BUFFER_SIZE - PLC_PITCH_LAG_MAX,
        PLC_PITCH_LAG_MAX - PLC_PITCH_LAG_MIN,
    );
    PLC_PITCH_LAG_MAX - pitch
}

/// All-pole synthesis filter (`celt_iir`), float path.
fn iir(x: &mut [f32], den: &[f32], mem: &mut [f32; CELT_LPC_ORDER], n: usize, order: usize) {
    for value in x[..n].iter_mut() {
        let mut sum = *value;
        for (den, memory) in den.iter().zip(mem.iter()).take(order) {
            sum -= den * memory;
        }
        for j in (1..order).rev() {
            mem[j] = mem[j - 1];
        }
        mem[0] = sum;
        *value = sum;
    }
}

/// FIR with reversed coefficients (`celt_fir`), float path.
///
/// `x[offset + i + j - order]` is the history of sample `i`, so the caller keeps the
/// `order` samples that precede `offset` in the same buffer.
fn fir(x: &[f32], offset: usize, num: &[f32], out: &mut [f32], n: usize, order: usize) {
    let mut reversed = [0.0f32; CELT_LPC_ORDER];
    for i in 0..order {
        reversed[i] = num[order - i - 1];
    }
    for i in 0..n {
        let mut sum = x[offset + i];
        for j in 0..order {
            sum += reversed[j] * x[offset + i + j - order];
        }
        out[i] = sum;
    }
}

/// Constant comb filter used by the TDAC pre-filter (`comb_filter_const`).
///
/// `start` is the first sample to filter inside `buffer`, so the filter can read the history
/// before it.
fn comb_filter_const(
    y: &mut [f32],
    buffer: &[f32],
    start: usize,
    t: usize,
    n: usize,
    g10: f32,
    g11: f32,
    g12: f32,
) {
    let t = t.max(super::tables::COMBFILTER_MINPERIOD as usize);
    for i in 0..n {
        y[i] = buffer[start + i]
            + g10 * buffer[start + i - t]
            + g11 * (buffer[start + i - t + 1] + buffer[start + i - t - 1])
            + g12 * (buffer[start + i - t + 2] + buffer[start + i - t - 2]);
    }
}

/// Pre-filter the MDCT overlap and simulate TDAC on the concealed audio, as
/// `prefilter_and_fold` does before the next good frame.
pub(super) fn prefilter_and_fold(decoder: &mut CeltDecoder, frame_size: usize) {
    const GAINS: [[f32; 3]; 3] = [
        [0.3066406250, 0.2170410156, 0.1296386719],
        [0.4638671875, 0.2680664062, 0.0],
        [0.7998046875, 0.1000976562, 0.0],
    ];
    let period = decoder
        .postfilter_period
        .max(super::tables::COMBFILTER_MINPERIOD) as usize;
    let gain = decoder.postfilter_gain;
    let tapset = decoder.postfilter_tapset;
    let mut etmp = vec![0.0f32; OVERLAP];
    for channel in 0..decoder.channels {
        let start = DECODE_BUFFER_SIZE - frame_size;
        let memory = &decoder.decode_mem[channel];
        let g10 = -gain * GAINS[tapset][0];
        let g11 = -gain * GAINS[tapset][1];
        let g12 = -gain * GAINS[tapset][2];
        comb_filter_const(&mut etmp, memory, start, period, OVERLAP, g10, g11, g12);
        let window = decoder.window;
        for i in 0..OVERLAP / 2 {
            decoder.decode_mem[channel][start + i] =
                window[i] * etmp[OVERLAP - 1 - i] + window[OVERLAP - i - 1] * etmp[i];
        }
    }
}

/// Conceals one lost CELT frame of `frame_size` samples (120 to 960, multiple of 120).
///
/// The result is interleaved `f32` in the same -1..1 domain as [`CeltDecoder::decode_frame`].
pub(super) fn conceal(decoder: &mut CeltDecoder, frame_size: usize) -> Vec<f32> {
    let lm = match frame_size {
        120 => 0usize,
        240 => 1,
        480 => 2,
        960 => 3,
        _ => {
            // The public entry point only passes valid CELT sizes; keep a safe fallback.
            return vec![0.0; frame_size * decoder.channels];
        }
    };
    let noise_based = decoder.loss_duration >= 40 || decoder.start != 0 || decoder.skip_plc;
    if noise_based {
        conceal_noise(decoder, frame_size, lm)
    } else {
        conceal_pitch(decoder, frame_size, lm)
    }
}

fn conceal_noise(decoder: &mut CeltDecoder, frame_size: usize, lm: usize) -> Vec<f32> {
    let nb_ebands = NB_EBANDS;
    let start = decoder.start;
    let end = decoder.end;
    let eff_end = start.max(end.min(NB_EBANDS));
    for channel in 0..decoder.channels {
        let memory = &mut decoder.decode_mem[channel];
        memory.copy_within(frame_size.., 0);
    }
    if decoder.prefilter_and_fold {
        prefilter_and_fold(decoder, frame_size);
    }
    let decay = if decoder.loss_duration == 0 {
        1.5f32
    } else {
        0.5f32
    };
    for channel in 0..decoder.channels {
        for band in start..end {
            let index = channel * nb_ebands + band;
            decoder.old_band_e[index] =
                decoder.background_log_e[index].max(decoder.old_band_e[index] - decay);
        }
    }
    let mut seed = decoder.rng;
    let mut spectrum = vec![0.0f32; decoder.channels * frame_size];
    for channel in 0..decoder.channels {
        for band in start..eff_end {
            let offset = frame_size * channel + (EBANDS[band] << lm);
            let length = (EBANDS[band + 1] - EBANDS[band]) << lm;
            if length == 0 || offset + length > spectrum.len() {
                continue;
            }
            for value in spectrum[offset..offset + length].iter_mut() {
                seed = 1_963_140_953u32.wrapping_add(seed.wrapping_mul(1_664_525));
                *value = ((seed as i32) >> 20) as f32;
            }
            renormalise(&mut spectrum[offset..offset + length]);
        }
    }
    decoder.rng = seed;
    let output = decoder.synthesis(
        &spectrum,
        decoder.channels,
        false,
        lm,
        false,
        0,
        0.0,
        0,
        false,
    );
    decoder.prefilter_and_fold = false;
    decoder.skip_plc = true;
    decoder.loss_duration = (decoder.loss_duration + (1 << lm)).min(10_000);
    output
}

fn renormalise(x: &mut [f32]) {
    let mut energy = 1e-15f32;
    for &value in x.iter() {
        energy += value * value;
    }
    let gain = 1.0 / energy.sqrt();
    for value in x.iter_mut() {
        *value *= gain;
    }
}

fn conceal_pitch(decoder: &mut CeltDecoder, frame_size: usize, lm: usize) -> Vec<f32> {
    // The reference points `exc` into a raw buffer shifted by `CELT_LPC_ORDER`, because the
    // FIR reads history before the analysed region.
    const RAW_LEN: usize = MAX_PERIOD + CELT_LPC_ORDER;
    const EXC: usize = CELT_LPC_ORDER;
    let mut fade = 1.0f32;
    let pitch_index = if decoder.loss_duration == 0 {
        decoder.last_pitch_index = plc_pitch_search(&decoder.decode_mem, decoder.channels);
        decoder.last_pitch_index
    } else {
        fade = 0.8;
        decoder.last_pitch_index
    };
    let exc_length = (2 * pitch_index).min(MAX_PERIOD);
    let mut raw = vec![0.0f32; RAW_LEN];
    let mut fir_tmp = vec![0.0f32; exc_length];
    for channel in 0..decoder.channels {
        let buf = &mut decoder.decode_mem[channel];
        for i in 0..RAW_LEN {
            raw[i] = buf[DECODE_BUFFER_SIZE - MAX_PERIOD - CELT_LPC_ORDER + i];
        }
        if decoder.loss_duration == 0 {
            let mut ac = [0.0f32; CELT_LPC_ORDER + 1];
            autocorr(
                &raw[EXC..EXC + MAX_PERIOD],
                &mut ac,
                Some(&decoder.window),
                OVERLAP,
                CELT_LPC_ORDER,
                MAX_PERIOD,
            );
            ac[0] *= 1.0001;
            for (i, value) in ac.iter_mut().enumerate().take(CELT_LPC_ORDER + 1).skip(1) {
                *value -= *value * (0.008 * i as f32) * (0.008 * i as f32);
            }
            let lpc = &mut decoder.plc_lpc[channel];
            celt_lpc(lpc, &ac, CELT_LPC_ORDER);
        }
        let lpc = decoder.plc_lpc[channel];
        let base = MAX_PERIOD - exc_length;
        fir(
            &raw,
            EXC + base,
            &lpc,
            &mut fir_tmp,
            exc_length,
            CELT_LPC_ORDER,
        );
        raw[EXC + base..EXC + base + exc_length].copy_from_slice(&fir_tmp);

        let decay_length = exc_length >> 1;
        let mut e1 = 1.0f32;
        let mut e2 = 1.0f32;
        for i in 0..decay_length {
            let e = raw[EXC + MAX_PERIOD - decay_length + i];
            e1 += e * e;
            let e = raw[EXC + MAX_PERIOD - 2 * decay_length + i];
            e2 += e * e;
        }
        e1 = e1.min(e2);
        let decay = celt_sqrt(frac_div32(e1, e2));

        // Room for the new frame; the overlap past the buffer end is not used.
        let buf = &mut decoder.decode_mem[channel];
        buf.copy_within(frame_size..DECODE_BUFFER_SIZE, 0);

        let extrapolation_offset = MAX_PERIOD - pitch_index;
        let extrapolation_len = frame_size + OVERLAP;
        let mut attenuation = fade * decay;
        let mut j = 0usize;
        let mut s1 = 0.0f32;
        for i in 0..extrapolation_len {
            if j >= pitch_index {
                j -= pitch_index;
                attenuation *= decay;
            }
            buf[DECODE_BUFFER_SIZE - frame_size + i] =
                attenuation * raw[EXC + extrapolation_offset + j];
            let tmp = buf[DECODE_BUFFER_SIZE - MAX_PERIOD - frame_size + extrapolation_offset + j];
            s1 += tmp * tmp;
            j += 1;
        }
        let mut lpc_mem = [0.0f32; CELT_LPC_ORDER];
        for i in 0..CELT_LPC_ORDER {
            lpc_mem[i] = buf[DECODE_BUFFER_SIZE - frame_size - 1 - i];
        }
        {
            let start = DECODE_BUFFER_SIZE - frame_size;
            let mut region = buf[start..start + extrapolation_len].to_vec();
            iir(
                &mut region,
                &lpc,
                &mut lpc_mem,
                extrapolation_len,
                CELT_LPC_ORDER,
            );
            buf[start..start + extrapolation_len].copy_from_slice(&region);
        }
        let mut s2 = 0.0f32;
        for i in 0..extrapolation_len {
            let tmp = buf[DECODE_BUFFER_SIZE - frame_size + i];
            s2 += tmp * tmp;
        }
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        let exploded = !(s1 > 0.2 * s2);
        if exploded {
            for i in 0..extrapolation_len {
                buf[DECODE_BUFFER_SIZE - frame_size + i] = 0.0;
            }
        } else if s1 < s2 {
            let ratio = celt_sqrt(frac_div32(s1 + 1.0, s2 + 1.0));
            let window = decoder.window;
            for i in 0..OVERLAP {
                let tmp_g = 1.0 - window[i] * (1.0 - ratio);
                buf[DECODE_BUFFER_SIZE - frame_size + i] *= tmp_g;
            }
            for i in OVERLAP..extrapolation_len {
                buf[DECODE_BUFFER_SIZE - frame_size + i] *= ratio;
            }
        }
    }
    decoder.prefilter_and_fold = true;
    decoder.loss_duration = (decoder.loss_duration + (1 << lm)).min(10_000);
    // libopus runs the de-emphasis filter on the concealed time-domain signal only.
    decoder.deemphasis(frame_size)
}
