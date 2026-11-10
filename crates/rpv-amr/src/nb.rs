//! AMR-NB speech frame decoding (3GPP TS 26.090), following FFmpeg's float decoder.

use crate::acelp_tables::{B60_SINC, POW_0_7, POW_0_55, POW_0_75};
use crate::celp::{self, Fixed};
use crate::nb_tables::*;

#[path = "nb_dtx.rs"]
mod dtx;

pub const SUBFRAME: usize = 40;
pub const FRAME: usize = 160;
const ORDER: usize = 10;
const PITCH_DELAY_MIN: i32 = 20;
const PITCH_DELAY_MAX: i32 = 143;
/// Corrupt relative lags reach 155; the history keeps that much plus the filter span.
const HISTORY: usize = 168;

pub const MODE_4K75: u8 = 0;
pub const MODE_5K15: u8 = 1;
pub const MODE_5K9: u8 = 2;
pub const MODE_6K7: u8 = 3;
pub const MODE_7K4: u8 = 4;
pub const MODE_7K95: u8 = 5;
pub const MODE_10K2: u8 = 6;
pub const MODE_12K2: u8 = 7;
pub const MODE_SID: u8 = 8;
pub const MODE_NO_DATA: u8 = 15;

const SAMPLE_BOUND: f32 = 32768.0;
const SAMPLE_SCALE: f64 = 2.0 / 32768.0;
const PRED_FAC_12K2: f64 = 0.65;
const LSF_R_FAC: f64 = 8000.0 / 32768.0;
const MIN_LSF_SPACING: f64 = 50.0488 / 8000.0;
const PITCH_LAG_MIN_12K2: i32 = 18;
const MIN_ENERGY: f32 = -14.0;
/// 13017 / 16384, exact in single precision.
const SHARP_MAX: f32 = 13017.0 / 16384.0;
const TILT_RESPONSE: usize = 22;
const TILT_GAMMA_T: f64 = 0.8;
const AGC_ALPHA: f32 = 0.9_f64 as f32;
const HIGHPASS_GAIN: f32 = 0.939_819_335_f64 as f32;

/// Speech payload size in bytes, without the header octet, for modes 0 to 8.
pub const FRAME_BYTES: [usize; 9] = [12, 13, 15, 17, 19, 20, 26, 31, 5];

/// Bit unpacking order per speech mode (field count, field index, bit positions).
fn order(mode: u8) -> &'static [u16] {
    match mode {
        MODE_4K75 => &ORDER_MODE_4K75,
        MODE_5K15 => &ORDER_MODE_5K15,
        MODE_5K9 => &ORDER_MODE_5K9,
        MODE_6K7 => &ORDER_MODE_6K7,
        MODE_7K4 => &ORDER_MODE_7K4,
        MODE_7K95 => &ORDER_MODE_7K95,
        MODE_10K2 => &ORDER_MODE_10K2,
        _ => &ORDER_MODE_12K2,
    }
}

/// Reorders the payload bits into parameter fields (TS 26.101 bit ordering).
pub fn unpack(fields: &mut [u16], data: &[u8], order: &[u16]) {
    fields.fill(0);
    let mut at = 0;
    while order[at] != 0 {
        let size = usize::from(order[at]);
        let field = usize::from(order[at + 1]);
        let mut value = 0u16;
        for &bit in &order[at + 2..at + 2 + size] {
            let bit = usize::from(bit);
            value = (value << 1) | u16::from((data[bit >> 3] >> (bit & 7)) & 1);
        }
        fields[field] = value;
        at += 2 + size;
    }
}

/// Unpacked frame parameters: five LSF indices then thirteen per subframe.
struct Params([u16; 57]);

impl Params {
    fn lsf(&self, i: usize) -> usize {
        usize::from(self.0[i])
    }
    fn p_lag(&self, sub: usize) -> i32 {
        i32::from(self.0[5 + 13 * sub])
    }
    fn p_gain(&self, sub: usize) -> usize {
        usize::from(self.0[5 + 13 * sub + 1])
    }
    fn fixed_gain(&self, sub: usize) -> usize {
        usize::from(self.0[5 + 13 * sub + 2])
    }
    fn pulses(&self, sub: usize) -> &[u16] {
        &self.0[5 + 13 * sub + 3..5 + 13 * sub + 13]
    }
}

/// Decoder state of one channel.
#[derive(Clone)]
pub struct State {
    prev_lsf_r: [i16; ORDER],
    lsp: [[f64; ORDER]; 4],
    prev_lsp_sub4: [f64; ORDER],
    lsf_q: [[f32; ORDER]; 4],
    lsf_avg: [f32; ORDER],
    lpc: [[f32; ORDER]; 4],
    pitch_lag_int: u8,
    /// Past excitation then the current subframe at `HISTORY`.
    excitation: [f32; HISTORY + SUBFRAME],
    pitch_vector: [f32; SUBFRAME],
    fixed_vector: [f32; SUBFRAME],
    prediction_error: [f32; 4],
    pitch_gain: [f32; 5],
    fixed_gain: [f32; 5],
    beta: f32,
    diff_count: u8,
    hang_count: u8,
    prev_sparse_fixed_gain: f32,
    prev_ir_filter_nr: u8,
    ir_filter_onset: u8,
    postfilter_mem: [f32; ORDER],
    tilt_mem: f32,
    postfilter_agc: f32,
    high_pass_mem: [f32; 2],
    samples_in: [f32; ORDER + SUBFRAME],
    /// Energy of the last frame's synthesis before the postfilter, for comfort noise.
    synth_energy: f64,
}

impl Default for State {
    fn default() -> Self {
        let mut prev_lsp_sub4 = [0.0; ORDER];
        let mut lsf_avg = [0.0; ORDER];
        for i in 0..ORDER {
            prev_lsp_sub4[i] = f64::from((i32::from(LSP_SUB4_INIT[i]) * 1000) as f32 / 32768.0);
            lsf_avg[i] = f32::from(LSP_AVG_INIT[i]) / 32768.0;
        }
        let mut lsf_q = [[0.0; ORDER]; 4];
        lsf_q[3] = lsf_avg;
        Self {
            prev_lsf_r: [0; ORDER],
            lsp: [[0.0; ORDER]; 4],
            prev_lsp_sub4,
            lsf_q,
            lsf_avg,
            lpc: [[0.0; ORDER]; 4],
            pitch_lag_int: 0,
            excitation: [0.0; HISTORY + SUBFRAME],
            pitch_vector: [0.0; SUBFRAME],
            fixed_vector: [0.0; SUBFRAME],
            prediction_error: [MIN_ENERGY; 4],
            pitch_gain: [0.0; 5],
            fixed_gain: [0.0; 5],
            beta: 0.0,
            diff_count: 0,
            hang_count: 0,
            prev_sparse_fixed_gain: 0.0,
            prev_ir_filter_nr: 0,
            ir_filter_onset: 0,
            postfilter_mem: [0.0; ORDER],
            tilt_mem: 0.0,
            postfilter_agc: 0.0,
            high_pass_mem: [0.0; 2],
            samples_in: [0.0; ORDER + SUBFRAME],
            synth_energy: 0.0,
        }
    }
}

/// `lsf_q[i] = (3 - i) / 4 * lsf_q[3] + (i + 1) / 4 * new`, the last one last.
fn interpolate_lsf(lsf_q: &mut [[f32; ORDER]; 4], new: &[f32; ORDER]) {
    let old = lsf_q[3];
    for (i, row) in lsf_q.iter_mut().enumerate() {
        let wa = (0.25 * (3 - i) as f64) as f32;
        let wb = (0.25 * (i + 1) as f64) as f32;
        celp::weighted_sum(row, &old, new, wa, wb, ORDER);
    }
}

fn decode_pitch_lag_1_6(pitch_index: i32, prev_lag_int: i32, subframe: usize) -> (i32, i32) {
    if subframe == 0 || subframe == 2 {
        if pitch_index < 463 {
            let lag = ((pitch_index + 107) * 10923) >> 16;
            (lag, pitch_index - lag * 6 + 105)
        } else {
            (pitch_index - 368, 0)
        }
    } else {
        let lag = (((pitch_index + 5) * 10923) >> 16) - 1;
        let frac = pitch_index - lag * 6 - 3;
        (
            lag + celp::clip(prev_lag_int - 5, PITCH_LAG_MIN_12K2, PITCH_DELAY_MAX - 9),
            frac,
        )
    }
}

/// Pitch lag with 1/3 resolution (G.729 style), as integer and fraction in {-1, 0, 1}.
pub fn decode_pitch_lag(
    mut pitch_index: i32,
    prev_lag_int: i32,
    subframe: usize,
    third_as_first: bool,
    resolution: u32,
) -> (i32, i32) {
    if subframe == 0 || (subframe == 2 && third_as_first) {
        if pitch_index < 197 {
            pitch_index += 59;
        } else {
            pitch_index = 3 * pitch_index - 335;
        }
    } else if resolution == 4 {
        let min = celp::clip(prev_lag_int - 5, PITCH_DELAY_MIN, PITCH_DELAY_MAX - 9);
        if pitch_index < 4 {
            pitch_index = 3 * (pitch_index + min) + 1;
        } else if pitch_index < 12 {
            pitch_index += 3 * min + 7;
        } else {
            pitch_index = 3 * (pitch_index + min - 6) + 1;
        }
    } else {
        pitch_index -= 1;
        if resolution == 5 {
            pitch_index += 3 * celp::clip(prev_lag_int - 10, PITCH_DELAY_MIN, PITCH_DELAY_MAX - 19);
        } else {
            pitch_index += 3 * celp::clip(prev_lag_int - 5, PITCH_DELAY_MIN, PITCH_DELAY_MAX - 9);
        }
    }
    let lag = (pitch_index * 10923) >> 15;
    (lag, pitch_index - 3 * lag - 1)
}

fn decode_10bit_pulse(code: u16, positions: &mut [usize; 8], i1: usize, i2: usize, i3: usize) {
    let base = BASE_FIVE_TABLE[usize::from(code >> 3)];
    positions[i1] = (usize::from(base[2]) << 1) + usize::from(code & 1);
    positions[i2] = (usize::from(base[1]) << 1) + usize::from((code >> 1) & 1);
    positions[i3] = (usize::from(base[0]) << 1) + usize::from((code >> 2) & 1);
}

fn decode_8_pulses_31bits(index: &[u16], fixed: &mut Fixed) {
    let mut positions = [0usize; 8];
    decode_10bit_pulse(index[4], &mut positions, 0, 4, 1);
    decode_10bit_pulse(index[5], &mut positions, 2, 6, 5);
    let temp = ((usize::from(index[6]) >> 2) * 25 + 12) >> 5;
    positions[3] = temp % 5;
    positions[7] = temp / 5;
    if positions[7] & 1 != 0 {
        positions[3] = 4 - positions[3];
    }
    positions[3] = (positions[3] << 1) + usize::from(index[6] & 1);
    positions[7] = (positions[7] << 1) + usize::from((index[6] >> 1) & 1);
    fixed.n = 8;
    for i in 0..4 {
        let pos1 = (positions[i] << 2) + i;
        let pos2 = (positions[i + 4] << 2) + i;
        let sign = if index[i] != 0 { -1.0 } else { 1.0 };
        fixed.x[i] = pos1;
        fixed.x[i + 4] = pos2;
        fixed.y[i] = sign;
        fixed.y[i + 4] = if pos2 < pos1 { -sign } else { sign };
    }
}

/// Ten pulses from five pairs of gray coded track positions (12.2 kbit/s).
pub fn decode_10_pulses_35bits(
    index: &[u16],
    fixed: &mut Fixed,
    gray: &[u8],
    half: usize,
    bits: u32,
) {
    let mask = (1u16 << bits) - 1;
    fixed.no_repeat_mask = 0;
    fixed.n = 2 * half;
    for i in 0..half {
        let pos1 = usize::from(gray[usize::from(index[2 * i + 1] & mask)]) + i;
        let pos2 = usize::from(gray[usize::from(index[2 * i] & mask)]) + i;
        let sign = if index[2 * i + 1] & (1 << bits) != 0 {
            -1.0
        } else {
            1.0
        };
        fixed.x[2 * i + 1] = pos1;
        fixed.x[2 * i] = pos2;
        fixed.y[2 * i + 1] = sign;
        fixed.y[2 * i] = if pos2 < pos1 { -sign } else { sign };
    }
}

fn decode_fixed_sparse(fixed: &mut Fixed, pulses: &[u16], mode: u8, subframe: usize) {
    if mode == MODE_12K2 {
        decode_10_pulses_35bits(pulses, fixed, &GRAY_DECODE, 5, 3);
    } else if mode == MODE_10K2 {
        decode_8_pulses_31bits(pulses, fixed);
    } else {
        let index = usize::from(pulses[0]);
        let p = &mut fixed.x;
        if mode <= MODE_5K15 {
            let subset = ((index >> 3) & 8) + (subframe << 1);
            p[0] = (index & 7) * 5 + usize::from(TRACK_POSITION[subset]);
            p[1] = ((index >> 3) & 7) * 5 + usize::from(TRACK_POSITION[subset + 1]);
            fixed.n = 2;
        } else if mode == MODE_5K9 {
            let subset = ((index & 1) << 1) + 1;
            p[0] = ((index >> 1) & 7) * 5 + subset;
            let subset = (index >> 4) & 3;
            p[1] = ((index >> 6) & 7) * 5 + subset + usize::from(subset == 3);
            fixed.n = if p[0] == p[1] { 1 } else { 2 };
        } else if mode == MODE_6K7 {
            p[0] = (index & 7) * 5;
            let subset = (index >> 2) & 2;
            p[1] = ((index >> 4) & 7) * 5 + subset + 1;
            let subset = (index >> 6) & 2;
            p[2] = ((index >> 8) & 7) * 5 + subset + 2;
            fixed.n = 3;
        } else {
            p[0] = usize::from(GRAY_DECODE[index & 7]);
            p[1] = usize::from(GRAY_DECODE[(index >> 3) & 7]) + 1;
            p[2] = usize::from(GRAY_DECODE[(index >> 6) & 7]) + 2;
            let subset = (index >> 9) & 1;
            p[3] = usize::from(GRAY_DECODE[(index >> 10) & 7]) + subset + 3;
            fixed.n = 4;
        }
        for i in 0..fixed.n {
            fixed.y[i] = if (pulses[1] >> i) & 1 != 0 { 1.0 } else { -1.0 };
        }
    }
}

/// Circular convolution of the sparse fixed vector with a phase dispersion filter.
fn apply_ir_filter(out: &mut [f32; SUBFRAME], fixed: &Fixed, filter: &[f32; SUBFRAME]) {
    let lag = fixed.pitch_lag;
    let fac = fixed.pitch_fac;
    let mut filter1 = [0.0f32; SUBFRAME];
    let mut filter2 = [0.0f32; SUBFRAME];
    if lag < SUBFRAME {
        celp::circ_add(&mut filter1, filter, filter, lag, fac, SUBFRAME);
        if lag < SUBFRAME >> 1 {
            celp::circ_add(&mut filter2, filter, &filter1, lag, fac, SUBFRAME);
        }
    }
    out.fill(0.0);
    for i in 0..fixed.n {
        let x = fixed.x[i];
        let y = fixed.y[i];
        let chosen = if x as isize >= SUBFRAME as isize - lag as isize {
            filter
        } else if x as isize >= SUBFRAME as isize - 2 * lag as isize {
            &filter1
        } else {
            &filter2
        };
        celp::circ_add_in_place(out, chosen, x, y, SUBFRAME);
    }
}

/// Error from a frame whose parameters cannot be decoded.
pub struct Corrupt;

impl State {
    fn lsf2lsp_12k2(
        &mut self,
        params: &Params,
        lsf_no_r: &[f32; ORDER],
        target: usize,
        offset: usize,
        update: bool,
    ) {
        let sign = params.lsf(2) & 1 != 0;
        let quantizer: [&[i16; 4]; 5] = [
            &LSF_5_1[params.lsf(0)],
            &LSF_5_2[params.lsf(1)],
            &LSF_5_3[params.lsf(2) >> 1],
            &LSF_5_4[params.lsf(3)],
            &LSF_5_5[params.lsf(4)],
        ];
        let mut lsf_r = [0i16; ORDER];
        for i in 0..ORDER >> 1 {
            lsf_r[i << 1] = quantizer[i][offset];
            lsf_r[(i << 1) + 1] = quantizer[i][offset + 1];
        }
        if sign {
            lsf_r[4] = lsf_r[4].wrapping_neg();
            lsf_r[5] = lsf_r[5].wrapping_neg();
        }
        if update {
            self.prev_lsf_r = lsf_r;
        }
        let mut lsf_q = [0.0f32; ORDER];
        for i in 0..ORDER {
            lsf_q[i] = (f64::from(lsf_r[i]) * (LSF_R_FAC / 8000.0)
                + f64::from(lsf_no_r[i]) * (1.0 / 8000.0)) as f32;
        }
        celp::set_min_dist_lsf(&mut lsf_q, MIN_LSF_SPACING);
        if update {
            interpolate_lsf(&mut self.lsf_q, &lsf_q);
        }
        celp::lsf_to_lsp(&mut self.lsp[target], &lsf_q);
    }

    fn lsf2lsp_5(&mut self, params: &Params) {
        let mut lsf_no_r = [0.0f32; ORDER];
        for i in 0..ORDER {
            lsf_no_r[i] = (f64::from(self.prev_lsf_r[i]) * LSF_R_FAC * PRED_FAC_12K2
                + f64::from(LSF_5_MEAN[i])) as f32;
        }
        self.lsf2lsp_12k2(params, &lsf_no_r, 1, 0, false);
        self.lsf2lsp_12k2(params, &lsf_no_r, 3, 2, true);
        for i in 0..ORDER {
            self.lsp[0][i] = 0.5 * self.prev_lsp_sub4[i] + 0.5 * self.lsp[1][i];
            self.lsp[2][i] = 0.5 * self.lsp[1][i] + 0.5 * self.lsp[3][i];
        }
    }

    fn lsf2lsp_3(&mut self, params: &Params, mode: u8) {
        let mut lsf_r = [0i16; ORDER];
        let q1 = if mode == MODE_7K95 {
            &LSF_3_1_MODE_7K95[params.lsf(0)]
        } else {
            &LSF_3_1[params.lsf(0)]
        };
        lsf_r[..3].copy_from_slice(q1);
        let q2 = &LSF_3_2[params.lsf(1) << usize::from(mode <= MODE_5K15)];
        lsf_r[3..6].copy_from_slice(q2);
        let q3 = if mode <= MODE_5K15 {
            &LSF_3_3_MODE_5K15[params.lsf(2)]
        } else {
            &LSF_3_3[params.lsf(2)]
        };
        lsf_r[6..].copy_from_slice(q3);
        let mut lsf_q = [0.0f32; ORDER];
        for i in 0..ORDER {
            let predicted = f32::from(lsf_r[i]) + f32::from(self.prev_lsf_r[i]) * PRED_FAC[i];
            lsf_q[i] = (f64::from(predicted) * (LSF_R_FAC / 8000.0)
                + f64::from(LSF_3_MEAN[i]) * (1.0 / 8000.0)) as f32;
        }
        celp::set_min_dist_lsf(&mut lsf_q, MIN_LSF_SPACING);
        interpolate_lsf(&mut self.lsf_q, &lsf_q);
        self.prev_lsf_r = lsf_r;
        celp::lsf_to_lsp(&mut self.lsp[3], &lsf_q);
        for i in 1..=3 {
            for j in 0..ORDER {
                self.lsp[i - 1][j] = self.prev_lsp_sub4[j]
                    + (self.lsp[3][j] - self.prev_lsp_sub4[j]) * 0.25 * i as f64;
            }
        }
    }

    fn decode_pitch_vector(
        &mut self,
        params: &Params,
        mode: u8,
        subframe: usize,
    ) -> Result<(), Corrupt> {
        let (mut lag_int, mut lag_frac) = if mode == MODE_12K2 {
            decode_pitch_lag_1_6(
                params.p_lag(subframe),
                i32::from(self.pitch_lag_int),
                subframe,
            )
        } else {
            let resolution = if mode <= MODE_6K7 {
                4
            } else if mode == MODE_7K95 {
                5
            } else {
                6
            };
            let (lag, frac) = decode_pitch_lag(
                params.p_lag(subframe),
                i32::from(self.pitch_lag_int),
                subframe,
                mode != MODE_4K75 && mode != MODE_5K15,
                resolution,
            );
            (lag, frac * 2)
        };
        self.pitch_lag_int = lag_int as u8;
        lag_int += i32::from(lag_frac > 0);
        if lag_frac > 0 {
            lag_frac -= 6;
        }
        let frac_pos = lag_frac + 6;
        let input = HISTORY as i32 + 1 - lag_int;
        if lag_int < 1 || input < ORDER as i32 || !(0..=6).contains(&frac_pos) {
            return Err(Corrupt);
        }
        let (frac_pos, input) = (frac_pos as usize, input as usize);
        celp::interpolate(
            &mut self.excitation,
            HISTORY,
            input,
            &B60_SINC,
            6,
            frac_pos,
            10,
            SUBFRAME,
        );
        self.pitch_vector
            .copy_from_slice(&self.excitation[HISTORY..HISTORY + SUBFRAME]);
        Ok(())
    }

    fn decode_gains(&mut self, params: &Params, mode: u8, subframe: usize) -> f32 {
        if mode == MODE_12K2 || mode == MODE_7K95 {
            self.pitch_gain[4] =
                (f64::from(QUA_GAIN_PIT[params.p_gain(subframe)]) * (1.0 / 16384.0)) as f32;
            (f64::from(QUA_GAIN_CODE[params.fixed_gain(subframe)]) * (1.0 / 2048.0)) as f32
        } else {
            let gains = if mode >= MODE_6K7 {
                GAINS_HIGH[params.p_gain(subframe)]
            } else if mode >= MODE_5K15 {
                GAINS_LOW[params.p_gain(subframe)]
            } else {
                GAINS_MODE_4K75[(params.p_gain(subframe & 2) << 1) + (subframe & 1)]
            };
            self.pitch_gain[4] = (f64::from(gains[0]) * (1.0 / 16384.0)) as f32;
            (f64::from(gains[1]) * (1.0 / 4096.0)) as f32
        }
    }

    fn pitch_sharpening(&mut self, subframe: usize, mode: u8, fixed: &mut Fixed) {
        if mode == MODE_12K2 {
            self.beta = if f64::from(self.pitch_gain[4]) > 1.0 {
                1.0
            } else {
                self.pitch_gain[4]
            };
        }
        fixed.pitch_lag = usize::from(self.pitch_lag_int);
        fixed.pitch_fac = self.beta;
        if mode != MODE_4K75 || subframe & 1 != 0 {
            self.beta = celp::clipf(self.pitch_gain[4], 0.0, SHARP_MAX);
        }
    }

    fn fixed_gain_smooth(&mut self, subframe: usize, mode: u8) -> f32 {
        let lsf = &self.lsf_q[subframe];
        let mut diff = 0.0f32;
        for i in 0..ORDER {
            diff = (f64::from(diff)
                + f64::from(self.lsf_avg[i] - lsf[i]).abs() / f64::from(self.lsf_avg[i]))
                as f32;
        }
        self.diff_count = self.diff_count.wrapping_add(1);
        if f64::from(diff) <= 0.65 {
            self.diff_count = 0;
        }
        if self.diff_count > 10 {
            self.hang_count = 0;
            self.diff_count -= 1;
        }
        if self.hang_count < 40 {
            self.hang_count += 1;
        } else if mode < MODE_7K4 || mode == MODE_10K2 {
            let factor = celp::clipf((4.0 * f64::from(diff) - 1.6) as f32, 0.0, 1.0);
            let g = &self.fixed_gain;
            let mean = (f64::from(g[0] + g[1] + g[2] + g[3] + g[4]) * 0.2) as f32;
            return (f64::from(factor * g[4]) + (1.0 - f64::from(factor)) * f64::from(mean)) as f32;
        }
        self.fixed_gain[4]
    }

    /// Adaptive phase dispersion; returns whether `out` holds the filtered vector.
    fn anti_sparseness(
        &mut self,
        fixed: &Fixed,
        fixed_gain: f32,
        mode: u8,
        out: &mut [f32; SUBFRAME],
    ) -> bool {
        let g = f64::from(self.pitch_gain[4]);
        let mut nr: u8 = if g < 0.6 {
            0
        } else if g < 0.9 {
            1
        } else {
            2
        };
        if f64::from(fixed_gain) > 2.0 * f64::from(self.prev_sparse_fixed_gain) {
            self.ir_filter_onset = 2;
        } else if self.ir_filter_onset != 0 {
            self.ir_filter_onset -= 1;
        }
        if self.ir_filter_onset == 0 {
            let count = self
                .pitch_gain
                .iter()
                .filter(|g| f64::from(**g) < 0.6)
                .count();
            if count > 2 {
                nr = 0;
            }
            if i32::from(nr) > i32::from(self.prev_ir_filter_nr) + 1 {
                nr -= 1;
            }
        } else if nr < 2 {
            nr += 1;
        }
        if f64::from(fixed_gain) < 5.0 {
            nr = 2;
        }
        let filtered = mode != MODE_7K4 && mode < MODE_10K2 && nr < 2;
        if filtered {
            let filter = match (mode == MODE_7K95, nr) {
                (true, 0) => &IR_FILTER_STRONG_MODE_7K95,
                (false, 0) => &IR_FILTER_STRONG,
                _ => &IR_FILTER_MEDIUM,
            };
            apply_ir_filter(out, fixed, filter);
        }
        self.prev_ir_filter_nr = nr;
        self.prev_sparse_fixed_gain = fixed_gain;
        filtered
    }

    /// LP synthesis of one subframe into `samples_in`; true when the output overflows.
    fn synthesis(
        &mut self,
        sub: usize,
        fixed_gain: f32,
        fixed_vector: &[f32; SUBFRAME],
        mode: u8,
        overflow: bool,
    ) -> bool {
        if overflow {
            for v in &mut self.pitch_vector {
                *v = (f64::from(*v) * 0.25) as f32;
            }
        }
        let mut excitation = [0.0f32; SUBFRAME];
        let pitch_gain = self.pitch_gain[4];
        celp::weighted_sum(
            &mut excitation,
            &self.pitch_vector,
            fixed_vector,
            pitch_gain,
            fixed_gain,
            SUBFRAME,
        );
        if f64::from(pitch_gain) > 0.5 && !overflow {
            let energy = celp::dot(&excitation, &excitation, SUBFRAME);
            let g = f64::from(pitch_gain);
            let factor = if mode == MODE_12K2 {
                g * (0.25 * if g > 1.0 { 1.0 } else { g })
            } else {
                let sharp = f64::from(SHARP_MAX);
                g * (0.5 * if g > sharp { sharp } else { g })
            } as f32;
            for i in 0..SUBFRAME {
                excitation[i] += factor * self.pitch_vector[i];
            }
            celp::scale_to_energy(&mut excitation, energy);
        }
        let lpc = self.lpc[sub];
        celp::lp_synthesis(&mut self.samples_in, ORDER, &lpc, &excitation, SUBFRAME);
        self.samples_in[ORDER..]
            .iter()
            .any(|s| s.abs() > SAMPLE_BOUND)
    }

    fn tilt_factor(lpc_n: &[f32; ORDER], lpc_d: &[f32; ORDER]) -> f32 {
        let mut buf = [0.0f32; ORDER + TILT_RESPONSE];
        let mut input = [0.0f32; TILT_RESPONSE];
        input[0] = 1.0;
        input[1..=ORDER].copy_from_slice(lpc_n);
        celp::lp_synthesis(&mut buf, ORDER, lpc_d, &input, TILT_RESPONSE);
        let hf = &buf[ORDER..];
        let rh0 = celp::dot(hf, hf, TILT_RESPONSE);
        let rh1 = celp::dot(hf, &hf[1..], TILT_RESPONSE - 1);
        if rh1 >= 0.0 {
            (f64::from(rh1 / rh0) * TILT_GAMMA_T) as f32
        } else {
            0.0
        }
    }

    fn postfilter(&mut self, sub: usize, mode: u8, out: &mut [f32]) {
        let lpc = &self.lpc[sub];
        let samples = &self.samples_in[ORDER..];
        let speech_gain = celp::dot(samples, samples, SUBFRAME);
        let (gamma_n, gamma_d) = if mode == MODE_12K2 || mode == MODE_10K2 {
            (&POW_0_7, &POW_0_75)
        } else {
            (&POW_0_55, &POW_0_7)
        };
        let mut lpc_n = [0.0f32; ORDER];
        let mut lpc_d = [0.0f32; ORDER];
        for i in 0..ORDER {
            lpc_n[i] = lpc[i] * gamma_n[i];
            lpc_d[i] = lpc[i] * gamma_d[i];
        }
        let mut pole_out = [0.0f32; SUBFRAME + ORDER];
        pole_out[..ORDER].copy_from_slice(&self.postfilter_mem);
        celp::lp_synthesis(&mut pole_out, ORDER, &lpc_d, samples, SUBFRAME);
        self.postfilter_mem.copy_from_slice(&pole_out[SUBFRAME..]);
        celp::lp_zero_synthesis(out, &lpc_n, &pole_out, ORDER, SUBFRAME);
        celp::tilt_compensation(&mut self.tilt_mem, Self::tilt_factor(&lpc_n, &lpc_d), out);
        celp::adaptive_gain_control(out, speech_gain, AGC_ALPHA, &mut self.postfilter_agc);
    }

    fn update_state(&mut self) {
        self.prev_lsp_sub4 = self.lsp[3];
        self.excitation.copy_within(SUBFRAME.., 0);
        self.pitch_gain.copy_within(1.., 0);
        self.fixed_gain.copy_within(1.., 0);
        self.samples_in.copy_within(SUBFRAME.., 0);
    }

    /// Decodes the speech payload of a mode 0 to 7 frame into 160 samples in [-1, 1].
    pub fn decode(
        &mut self,
        mode: u8,
        payload: &[u8],
        out: &mut [f32; FRAME],
    ) -> Result<(), Corrupt> {
        let mut params = Params([0; 57]);
        unpack(&mut params.0, payload, order(mode));
        if mode == MODE_12K2 {
            self.lsf2lsp_5(&params);
        } else {
            self.lsf2lsp_3(&params, mode);
        }
        for i in 0..4 {
            celp::lsp_to_lpc(&self.lsp[i], &mut self.lpc[i], 5);
        }
        let mut fixed = Fixed::default();
        self.synth_energy = 0.0;
        for sub in 0..4 {
            self.decode_pitch_vector(&params, mode, sub)?;
            decode_fixed_sparse(&mut fixed, params.pulses(sub), mode, sub);
            let factor = self.decode_gains(&params, mode, sub);
            self.pitch_sharpening(sub, mode, &mut fixed);
            if fixed.pitch_lag == 0 {
                return Err(Corrupt);
            }
            fixed.add_to(&mut self.fixed_vector, 1.0);
            let energy =
                celp::dot(&self.fixed_vector, &self.fixed_vector, SUBFRAME) / SUBFRAME as f32;
            self.fixed_gain[4] = celp::amr_set_fixed_gain(
                factor,
                energy,
                &mut self.prediction_error,
                ENERGY_MEAN[usize::from(mode)],
                &ENERGY_PRED_FAC,
            );
            let excitation = &mut self.excitation[HISTORY..];
            for v in excitation.iter_mut() {
                *v *= self.pitch_gain[4];
            }
            fixed.add_to(excitation, self.fixed_gain[4]);
            for v in excitation.iter_mut() {
                *v = v.trunc();
            }
            let synth_gain = self.fixed_gain_smooth(sub, mode);
            let mut spare = [0.0f32; SUBFRAME];
            let vector = if self.anti_sparseness(&fixed, synth_gain, mode, &mut spare) {
                spare
            } else {
                self.fixed_vector
            };
            if self.synthesis(sub, synth_gain, &vector, mode, false) {
                self.synthesis(sub, synth_gain, &vector, mode, true);
            }
            self.synth_energy += self.samples_in[ORDER..]
                .iter()
                .map(|s| f64::from(*s).powi(2))
                .sum::<f64>();
            self.postfilter(sub, mode, &mut out[sub * SUBFRAME..(sub + 1) * SUBFRAME]);
            fixed.clear(&mut self.fixed_vector);
            self.update_state();
        }
        let gain = (f64::from(HIGHPASS_GAIN) * SAMPLE_SCALE) as f32;
        celp::order_2_transfer(
            out,
            &HIGHPASS_ZEROS,
            &HIGHPASS_POLES,
            gain,
            &mut self.high_pass_mem,
        );
        let lsf_avg = self.lsf_avg;
        celp::weighted_sum(
            &mut self.lsf_avg,
            &lsf_avg,
            &self.lsf_q[3],
            0.84_f64 as f32,
            0.16_f64 as f32,
            ORDER,
        );
        Ok(())
    }
}

/// One NB channel: the speech decoder and, between talk spurts, comfort noise.
#[derive(Default)]
pub struct Channel {
    speech: State,
    dtx: dtx::Dtx,
    /// Whether a SID frame was seen: until then `NO_DATA` is an error, as in FFmpeg.
    discontinuous: bool,
    prev_mode: u8,
}

fn invalid(message: &str) -> rpv_core::Error {
    rpv_core::Error::Invalid(format!("AMR-NB: {message}"))
}

impl Channel {
    /// Decodes the frame at the start of `data` into `out`; returns the bytes it used.
    pub fn decode_frame(&mut self, data: &[u8], out: &mut Vec<f32>) -> rpv_core::Result<usize> {
        let mode = (data[0] >> 3) & 15;
        let good = data[0] & 4 != 0;
        if mode > MODE_SID && mode != MODE_NO_DATA {
            return Err(invalid(&format!("reserved frame type {mode}")));
        }
        let size = if mode == MODE_NO_DATA {
            1
        } else {
            FRAME_BYTES[usize::from(mode)] + 1
        };
        if data.len() < size {
            return Err(invalid("truncated frame"));
        }
        let mut frame = [0.0f32; FRAME];
        if mode < MODE_SID {
            // The quality bit is ignored for speech, as in FFmpeg.
            self.speech
                .decode(mode, &data[1..size], &mut frame)
                .map_err(|Corrupt| invalid("corrupt frame"))?;
            self.dtx.handle(dtx::Rx::Speech);
            self.dtx.activity_update(&self.speech);
            self.dtx.phase = dtx::Phase::Speech;
            self.prev_mode = mode;
        } else if mode == MODE_SID {
            let mut bits = [0u16; 39];
            for (k, bit) in bits.iter_mut().enumerate() {
                *bit = u16::from(data[1 + k / 8] >> (7 - k % 8) & 1);
            }
            let field = |from: usize, len: usize| {
                bits[from..from + len]
                    .iter()
                    .fold(0u16, |acc, bit| (acc << 1) | bit)
            };
            let params = [
                field(0, 3),
                field(3, 8),
                field(11, 9),
                field(20, 9),
                field(29, 6),
            ];
            let rx = match (good, bits[35]) {
                (false, _) => dtx::Rx::SidBad,
                (true, 0) => dtx::Rx::SidFirst,
                _ => dtx::Rx::SidUpdate,
            };
            self.prev_mode = (bits[36] | bits[37] << 1 | bits[38] << 2) as u8;
            self.discontinuous = true;
            let next = self.dtx.handle(rx);
            let sid = (rx == dtx::Rx::SidUpdate).then_some(&params);
            self.dtx
                .decode(&mut self.speech, next, self.prev_mode, sid, &mut frame);
        } else {
            if !self.discontinuous || self.dtx.phase == dtx::Phase::Speech {
                return Err(invalid("NO_DATA frame outside a silence period"));
            }
            let next = self.dtx.handle(dtx::Rx::NoData);
            self.dtx
                .decode(&mut self.speech, next, self.prev_mode, None, &mut frame);
        }
        out.extend_from_slice(&frame);
        Ok(size)
    }
}
