//! SILK packet-loss concealment (libopus `silk_PLC`).
//!
//! A lost SILK frame is extrapolated from the last decoded frame: the previous LPC filter is
//! bandwidth-expanded, the LTP filter of the last voiced subframe is repeated with a decaying
//! gain, and the excitation that is not predicted by LTP is replaced by noise taken from the
//! lowest-energy part of the previous excitation. The hidden frame goes through the same LPC
//! synthesis and gains as a real one, and the next good frame is faded in when its residual
//! energy is larger than the concealed energy.
//!
//! Everything here runs in the integer domains of the reference implementation (`Q12` LPC,
//! `Q14` excitation, `Q16` gains), so a concealed frame matches libopus sample for sample.

use super::lpc::{
    MAX_LPC_ORDER, bwexpander, inverse32_varq, lpc_analysis_filter, rshift_round, smlawb, smulwb,
    smulww,
};
use super::{ChannelState, LTP_ORDER, MAX_FRAME_LENGTH};

const HARM_ATT_Q15: [i32; 2] = [32440, 31130];
const PLC_RAND_ATTENUATE_V_Q15: [i32; 2] = [31130, 26214];
const PLC_RAND_ATTENUATE_UV_Q15: [i32; 2] = [32440, 29491];
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15565;
const MAX_PITCH_LAG_MS: i32 = 18;
const RAND_BUF_SIZE: usize = 128;
const RAND_BUF_MASK: i32 = (RAND_BUF_SIZE - 1) as i32;
const LOG2_INV_LPC_GAIN_HIGH_THRES: i32 = 3;
const LOG2_INV_LPC_GAIN_LOW_THRES: i32 = 8;
const PITCH_DRIFT_FAC_Q16: i32 = 655;
const BWE_COEF_Q16: i32 = 64881;

/// Persistent state of the concealment for one SILK channel.
#[derive(Clone, Copy)]
pub(crate) struct PlcState {
    pub pitch_l_q8: i32,
    pub prev_gain_q16: [i32; 2],
    pub ltp_coef_q14: [i16; LTP_ORDER],
    pub prev_lpc_q12: [i16; MAX_LPC_ORDER],
    pub prev_ltp_scale_q14: i32,
    pub rand_scale_q14: i32,
    pub rand_seed: i32,
    pub conc_energy: i32,
    pub conc_energy_shift: i32,
    pub last_frame_lost: bool,
    pub fs_khz: usize,
    pub subfr_length: usize,
    pub nb_subfr: usize,
}

impl Default for PlcState {
    fn default() -> Self {
        Self {
            pitch_l_q8: 0,
            prev_gain_q16: [1 << 16, 1 << 16],
            ltp_coef_q14: [0; LTP_ORDER],
            prev_lpc_q12: [0; MAX_LPC_ORDER],
            prev_ltp_scale_q14: 0,
            rand_scale_q14: 0,
            rand_seed: 0,
            conc_energy: 0,
            conc_energy_shift: 0,
            last_frame_lost: false,
            fs_khz: 0,
            subfr_length: 20,
            nb_subfr: 2,
        }
    }
}

impl PlcState {
    pub(super) fn reset(&mut self) {
        self.pitch_l_q8 = 0;
        self.prev_gain_q16 = [1 << 16, 1 << 16];
        self.ltp_coef_q14 = [0; LTP_ORDER];
        self.prev_lpc_q12 = [0; MAX_LPC_ORDER];
        self.prev_ltp_scale_q14 = 0;
        self.rand_scale_q14 = 0;
        self.rand_seed = 0;
        self.conc_energy = 0;
        self.conc_energy_shift = 0;
        self.last_frame_lost = false;
        self.fs_khz = 0;
        self.subfr_length = 20;
        self.nb_subfr = 2;
    }
}

fn sat16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn smulbb(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

/// `silk_sum_sqr_shift` (sum_sqr_shift.c).
fn sum_sqr_shift(x: &[i16], len: usize) -> (i32, i32) {
    let mut shift = 31 - (len as u32).leading_zeros() as i32;
    let mut energy = len as i32;
    let mut i = 0usize;
    while i + 1 < len {
        let pair = i32::from(x[i])
            .wrapping_mul(i32::from(x[i]))
            .wrapping_add(i32::from(x[i + 1]).wrapping_mul(i32::from(x[i + 1])));
        energy = ((energy as u32) + ((pair as u32) >> shift)) as i32;
        i += 2;
    }
    if i < len {
        let pair = i32::from(x[i]).wrapping_mul(i32::from(x[i]));
        energy = ((energy as u32) + ((pair as u32) >> shift)) as i32;
    }
    shift = (shift + 3 - (energy as u32).leading_zeros() as i32).max(0);
    energy = 0;
    let mut i = 0usize;
    while i + 1 < len {
        let pair = i32::from(x[i])
            .wrapping_mul(i32::from(x[i]))
            .wrapping_add(i32::from(x[i + 1]).wrapping_mul(i32::from(x[i + 1])));
        energy = ((energy as u32) + ((pair as u32) >> shift)) as i32;
        i += 2;
    }
    if i < len {
        let pair = i32::from(x[i]).wrapping_mul(i32::from(x[i]));
        energy = ((energy as u32) + ((pair as u32) >> shift)) as i32;
    }
    (energy, shift)
}

/// `silk_SQRT_APPROX` (Inlines.h).
fn sqrt_approx(value: i32) -> i32 {
    if value <= 0 {
        return 0;
    }
    let lz = (value as u32).leading_zeros() as i32;
    let rotated = value.rotate_right((24 - lz) as u32);
    let frac_q7 = rotated & 0x7f;
    let mut y: i32 = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    y = y.wrapping_add(smulwb(y, smulbb(213, frac_q7) as i16));
    y
}

/// `silk_RAND`: `RAND_MULTIPLIER * seed + RAND_INCREMENT`, wrapping.
fn rand(seed: i32) -> i32 {
    seed.wrapping_mul(196_314_165).wrapping_add(907_633_515)
}

/// `silk_PLC_update`: stores the parameters that a later loss will extrapolate.
pub(super) fn update(state: &mut ChannelState) {
    let mut ltp_gain_q14 = 0i32;
    if state.indices.signal_type == 2 {
        let mut j = 0usize;
        let last_pitch = state.ctrl.pitch_l[state.nb_subfr - 1].max(0) as usize;
        while j * state.subfr_length < last_pitch {
            if j == state.nb_subfr {
                break;
            }
            let mut temp = 0i32;
            for i in 0..LTP_ORDER {
                temp +=
                    i32::from(state.ctrl.ltp_coef_q14[(state.nb_subfr - 1 - j) * LTP_ORDER + i]);
            }
            if temp > ltp_gain_q14 {
                ltp_gain_q14 = temp;
                for i in 0..LTP_ORDER {
                    state.plc.ltp_coef_q14[i] =
                        state.ctrl.ltp_coef_q14[(state.nb_subfr - 1 - j) * LTP_ORDER + i];
                }
                state.plc.pitch_l_q8 = state.ctrl.pitch_l[state.nb_subfr - 1 - j] << 8;
            }
            j += 1;
        }
        state.plc.ltp_coef_q14 = [0; LTP_ORDER];
        state.plc.ltp_coef_q14[LTP_ORDER / 2] = sat16(ltp_gain_q14);
        if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
            let scale_q10 = (V_PITCH_GAIN_START_MIN_Q14 << 10) / ltp_gain_q14.max(1);
            for value in state.plc.ltp_coef_q14.iter_mut() {
                *value = sat16(smulbb(i32::from(*value), scale_q10) >> 10);
            }
        } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
            let scale_q14 = (V_PITCH_GAIN_START_MAX_Q14 << 14) / ltp_gain_q14.max(1);
            for value in state.plc.ltp_coef_q14.iter_mut() {
                *value = sat16(smulbb(i32::from(*value), scale_q14) >> 14);
            }
        }
    } else {
        state.plc.pitch_l_q8 = (state.fs_khz as i32 * MAX_PITCH_LAG_MS) << 8;
        state.plc.ltp_coef_q14 = [0; LTP_ORDER];
    }
    state.plc.prev_lpc_q12[..state.lpc_order]
        .copy_from_slice(&state.ctrl.pred_coef_q12[1][..state.lpc_order]);
    state.plc.prev_ltp_scale_q14 = state.ctrl.ltp_scale_q14;
    state.plc.prev_gain_q16[0] = state.ctrl.gains_q16[state.nb_subfr - 2];
    state.plc.prev_gain_q16[1] = state.ctrl.gains_q16[state.nb_subfr - 1];
    state.plc.subfr_length = state.subfr_length;
    state.plc.nb_subfr = state.nb_subfr;
    state.plc.fs_khz = state.fs_khz;
    state.prev_signal_type = state.indices.signal_type;
}

/// Low-energy excitation window used as the random component of the concealment.
fn plc_energy(
    exc_q14: &[i32],
    prev_gain_q10: &[i32; 2],
    subfr_length: usize,
    nb_subfr: usize,
) -> (i32, i32, i32, i32) {
    let mut exc_buf = [0i16; 2 * MAX_FRAME_LENGTH];
    for k in 0..2 {
        for i in 0..subfr_length {
            let value = smulww(
                exc_q14[i + (k + nb_subfr - 2) * subfr_length],
                prev_gain_q10[k],
            );
            exc_buf[k * subfr_length + i] = sat16(value >> 8);
        }
    }
    let (e1, s1) = sum_sqr_shift(&exc_buf, subfr_length);
    let (e2, s2) = sum_sqr_shift(&exc_buf[subfr_length..], subfr_length);
    (e1, s1, e2, s2)
}

/// `silk_PLC_conceal`: writes one concealed frame of internal PCM.
pub(super) fn conceal(state: &mut ChannelState, out: &mut [i16]) {
    let frame_length = state.frame_length;
    let ltp_mem_length = state.ltp_mem_length;
    let lpc_order = state.lpc_order;
    let subfr_length = state.subfr_length;
    let nb_subfr = state.nb_subfr;
    let mut frame = [0i16; MAX_FRAME_LENGTH];

    if state.plc.fs_khz != state.fs_khz {
        state.plc.reset();
        state.plc.fs_khz = state.fs_khz;
    }
    let prev_gain_q10 = [
        state.plc.prev_gain_q16[0] >> 6,
        state.plc.prev_gain_q16[1] >> 6,
    ];
    if state.first_frame_after_reset {
        state.plc.prev_lpc_q12 = [0; MAX_LPC_ORDER];
    }
    let (energy1, shift1, energy2, shift2) =
        plc_energy(&state.exc_q14, &prev_gain_q10, subfr_length, nb_subfr);
    let first_lowest = (energy1 >> shift2.min(31)) < (energy2 >> shift1.min(31));
    let rand_start = if first_lowest {
        ((state.plc.nb_subfr - 1) * state.plc.subfr_length).saturating_sub(RAND_BUF_SIZE)
    } else {
        (state.plc.nb_subfr * state.plc.subfr_length).saturating_sub(RAND_BUF_SIZE)
    };
    let rand_ptr: Vec<i32> = state.exc_q14[rand_start..rand_start + RAND_BUF_SIZE].to_vec();

    let mut b_q14 = state.plc.ltp_coef_q14;
    let mut rand_scale_q14 = state.plc.rand_scale_q14;
    let harm_gain_q15 = HARM_ATT_Q15[state.loss_cnt.min(1)];
    let mut rand_gain_q15 = if state.prev_signal_type == 2 {
        PLC_RAND_ATTENUATE_V_Q15[state.loss_cnt.min(1)]
    } else {
        PLC_RAND_ATTENUATE_UV_Q15[state.loss_cnt.min(1)]
    };

    bwexpander(&mut state.plc.prev_lpc_q12, lpc_order, BWE_COEF_Q16);
    let mut a_q12 = [0i16; MAX_LPC_ORDER];
    a_q12[..lpc_order].copy_from_slice(&state.plc.prev_lpc_q12[..lpc_order]);

    if state.loss_cnt == 0 {
        rand_scale_q14 = 1 << 14;
        if state.prev_signal_type == 2 {
            for &coefficient in b_q14.iter() {
                rand_scale_q14 -= i32::from(coefficient);
            }
            rand_scale_q14 = rand_scale_q14.max(3277);
            rand_scale_q14 = smulbb(rand_scale_q14, state.plc.prev_ltp_scale_q14) >> 14;
        } else {
            let inv_gain_q30 =
                super::lpc::lpc_inverse_pred_gain_q12(&state.plc.prev_lpc_q12, lpc_order);
            let mut down_scale_q30 = (1i32 << 30 >> LOG2_INV_LPC_GAIN_HIGH_THRES).min(inv_gain_q30);
            down_scale_q30 = (1i32 << 30 >> LOG2_INV_LPC_GAIN_LOW_THRES).max(down_scale_q30);
            down_scale_q30 <<= LOG2_INV_LPC_GAIN_HIGH_THRES;
            rand_gain_q15 = smulwb(down_scale_q30, rand_gain_q15 as i16) >> 14;
        }
    }

    let mut rand_seed = state.plc.rand_seed;
    let mut lag = rshift_round(state.plc.pitch_l_q8, 8);
    let mut s_ltp_buf_idx = ltp_mem_length;
    let idx = ltp_mem_length as i32 - lag - lpc_order as i32 - (LTP_ORDER as i32 / 2);
    if idx <= 0 || lag <= 0 {
        out[..frame_length].fill(0);
        state.plc.rand_seed = rand_seed;
        return;
    }
    let idx = idx as usize;
    let mut s_ltp = vec![0i16; ltp_mem_length];
    {
        let mut whitened = vec![0i16; ltp_mem_length];
        lpc_analysis_filter(
            &mut whitened,
            &state.out_buf[idx..],
            &a_q12[..lpc_order],
            ltp_mem_length - idx,
            lpc_order,
        );
        s_ltp[idx..].copy_from_slice(&whitened[..ltp_mem_length - idx]);
    }
    let mut s_ltp_q14 = vec![0i32; ltp_mem_length + frame_length];
    let mut inv_gain_q30 = inverse32_varq(state.plc.prev_gain_q16[1], 46);
    inv_gain_q30 = inv_gain_q30.min(i32::MAX >> 1);
    for i in idx + lpc_order..ltp_mem_length {
        s_ltp_q14[i] = smulwb(inv_gain_q30, s_ltp[i]);
    }

    for _ in 0..nb_subfr {
        let mut pred_lag = s_ltp_buf_idx as i32 - lag + (LTP_ORDER as i32 / 2);
        #[allow(clippy::explicit_counter_loop)]
        for _ in 0..subfr_length {
            let mut ltp_pred_q12 = 2i32;
            for (j, &coefficient) in b_q14.iter().enumerate() {
                let index = pred_lag - j as i32;
                let sample = if index >= 0 {
                    s_ltp_q14[index as usize]
                } else {
                    0
                };
                ltp_pred_q12 = smlawb(ltp_pred_q12, sample, coefficient);
            }
            pred_lag += 1;
            rand_seed = rand(rand_seed);
            let index = ((rand_seed >> 25) & RAND_BUF_MASK) as usize;
            let value = smlawb(ltp_pred_q12, rand_ptr[index], rand_scale_q14 as i16);
            s_ltp_q14[s_ltp_buf_idx] = value.wrapping_shl(2);
            s_ltp_buf_idx += 1;
        }
        for coefficient in b_q14.iter_mut() {
            *coefficient = sat16(smulbb(harm_gain_q15, i32::from(*coefficient)) >> 15);
        }
        rand_scale_q14 = smulbb(rand_scale_q14, rand_gain_q15) >> 15;
        state.plc.pitch_l_q8 = smlawb(
            state.plc.pitch_l_q8,
            state.plc.pitch_l_q8,
            PITCH_DRIFT_FAC_Q16 as i16,
        );
        state.plc.pitch_l_q8 = state
            .plc
            .pitch_l_q8
            .min((MAX_PITCH_LAG_MS * state.fs_khz as i32) << 8);
        lag = rshift_round(state.plc.pitch_l_q8, 8);
    }

    let base = ltp_mem_length - MAX_LPC_ORDER;
    let mut s_lpc = vec![0i32; frame_length + MAX_LPC_ORDER];
    s_lpc[..MAX_LPC_ORDER].copy_from_slice(&state.s_lpc_q14);
    for i in 0..frame_length {
        let mut pred_q10 = (lpc_order as i32) >> 1;
        for j in 0..lpc_order {
            pred_q10 = smlawb(pred_q10, s_lpc[MAX_LPC_ORDER + i - 1 - j], a_q12[j]);
        }
        let excitation = s_ltp_q14[base + MAX_LPC_ORDER + i];
        let value = excitation.saturating_add(pred_q10.wrapping_shl(4));
        s_lpc[MAX_LPC_ORDER + i] = value;
        frame[i] = sat16(rshift_round(smulww(value, prev_gain_q10[1]), 8));
    }
    state
        .s_lpc_q14
        .copy_from_slice(&s_lpc[frame_length..frame_length + MAX_LPC_ORDER]);

    state.plc.rand_seed = rand_seed;
    state.plc.rand_scale_q14 = rand_scale_q14;
    for pitch in state.ctrl.pitch_l.iter_mut() {
        *pitch = lag;
    }
    out[..frame_length].copy_from_slice(&frame[..frame_length]);
}

/// `silk_PLC_glue_frames`: fades a good frame in when the concealed energy was lower.
pub(super) fn glue_frames(state: &mut ChannelState, frame: &mut [i16], length: usize) {
    if state.loss_cnt != 0 {
        let (energy, shift) = sum_sqr_shift(frame, length);
        state.plc.conc_energy = energy;
        state.plc.conc_energy_shift = shift;
        state.plc.last_frame_lost = true;
    } else if state.plc.last_frame_lost {
        let (mut energy, energy_shift) = sum_sqr_shift(frame, length);
        if energy_shift > state.plc.conc_energy_shift {
            state.plc.conc_energy >>= energy_shift - state.plc.conc_energy_shift;
        } else if energy_shift < state.plc.conc_energy_shift {
            energy >>= state.plc.conc_energy_shift - energy_shift;
        }
        if energy > state.plc.conc_energy {
            let mut lz = (state.plc.conc_energy as u32).leading_zeros() as i32 - 1;
            if lz < 0 {
                lz = 0;
            }
            state.plc.conc_energy <<= lz.min(31);
            energy >>= (24 - lz).clamp(0, 31);
            let frac_q24 = state.plc.conc_energy / energy.max(1);
            let mut gain_q16 = sqrt_approx(frac_q24) << 4;
            let mut slope_q16 = ((1i32 << 16) - gain_q16) / length as i32;
            slope_q16 <<= 2;
            for sample in frame.iter_mut().take(length) {
                *sample = sat16(smulwb(gain_q16, *sample));
                gain_q16 += slope_q16;
                if gain_q16 > 1 << 16 {
                    break;
                }
            }
        }
        state.plc.last_frame_lost = false;
    }
}

const CNG_BUF_MASK_MAX: i32 = 255;
const CNG_GAIN_SMTH_Q16: i32 = 4634;
const CNG_GAIN_SMTH_THRESHOLD_Q16: i32 = 46396;
const CNG_NLSF_SMTH_Q16: i32 = 16348;

/// Comfort-noise generator state (libopus `silk_CNG_struct`).
#[derive(Clone, Copy)]
pub(crate) struct CngState {
    exc_buf_q14: [i32; MAX_FRAME_LENGTH],
    smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    synth_state: [i32; MAX_LPC_ORDER],
    smth_gain_q16: i32,
    rand_seed: i32,
    fs_khz: usize,
}

impl Default for CngState {
    fn default() -> Self {
        Self {
            exc_buf_q14: [0; MAX_FRAME_LENGTH],
            smth_nlsf_q15: [0; MAX_LPC_ORDER],
            synth_state: [0; MAX_LPC_ORDER],
            smth_gain_q16: 0,
            rand_seed: 0,
            fs_khz: 0,
        }
    }
}

fn add_sat16(a: i16, b: i16) -> i16 {
    (i32::from(a) + i32::from(b)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn smultt(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

fn sub_lshift32(a: i32, b: i32, shift: u32) -> i32 {
    a.wrapping_sub(b.wrapping_shl(shift))
}

fn cng_reset(state: &mut ChannelState) {
    let step_q15 = i32::from(i16::MAX) / (state.lpc_order as i32 + 1);
    let mut acc_q15 = 0i32;
    for index in 0..state.lpc_order {
        acc_q15 += step_q15;
        state.cng.smth_nlsf_q15[index] = acc_q15 as i16;
    }
    state.cng.smth_gain_q16 = 0;
    state.cng.rand_seed = 3_176_576;
    state.cng.synth_state = [0; MAX_LPC_ORDER];
    state.cng.exc_buf_q14 = [0; MAX_FRAME_LENGTH];
    state.cng.fs_khz = state.fs_khz;
}

/// `silk_CNG`: updates the comfort-noise estimate and adds it to a lost frame.
pub(super) fn cng(state: &mut ChannelState, frame: &mut [i16], length: usize) {
    if state.cng.fs_khz != state.fs_khz {
        cng_reset(state);
    }
    if state.loss_cnt == 0 && state.prev_signal_type == 0 {
        for index in 0..state.lpc_order {
            let difference =
                i32::from(state.prev_nlsf_q15[index]) - i32::from(state.cng.smth_nlsf_q15[index]);
            state.cng.smth_nlsf_q15[index] = (i32::from(state.cng.smth_nlsf_q15[index])
                .wrapping_add(smulwb(difference, CNG_NLSF_SMTH_Q16 as i16)))
                as i16;
        }
        let mut max_gain = 0i32;
        let mut subframe = 0usize;
        for (index, &gain) in state.ctrl.gains_q16.iter().enumerate().take(state.nb_subfr) {
            if gain > max_gain {
                max_gain = gain;
                subframe = index;
            }
        }
        let subfr_length = state.subfr_length;
        let nb_subfr = state.nb_subfr;
        let shift = (nb_subfr - 1) * subfr_length;
        state.cng.exc_buf_q14.copy_within(0..shift, subfr_length);
        state.cng.exc_buf_q14[..subfr_length].copy_from_slice(
            &state.exc_q14[subframe * subfr_length..subframe * subfr_length + subfr_length],
        );
        for index in 0..nb_subfr {
            let difference = state.ctrl.gains_q16[index] - state.cng.smth_gain_q16;
            state.cng.smth_gain_q16 = state
                .cng
                .smth_gain_q16
                .wrapping_add(smulwb(difference, CNG_GAIN_SMTH_Q16 as i16));
            if smulww(state.cng.smth_gain_q16, CNG_GAIN_SMTH_THRESHOLD_Q16)
                > state.ctrl.gains_q16[index]
            {
                state.cng.smth_gain_q16 = state.ctrl.gains_q16[index];
            }
        }
    }
    if state.loss_cnt == 0 {
        state.cng.synth_state = [0; MAX_LPC_ORDER];
        return;
    }
    let mut gain_q16 = smulww(state.plc.rand_scale_q14, state.plc.prev_gain_q16[1]);
    if gain_q16 >= 1 << 21 || state.cng.smth_gain_q16 > 1 << 23 {
        gain_q16 = smultt(gain_q16, gain_q16);
        gain_q16 = sub_lshift32(
            smultt(state.cng.smth_gain_q16, state.cng.smth_gain_q16),
            gain_q16,
            5,
        );
        gain_q16 = sqrt_approx(gain_q16).wrapping_shl(16);
    } else {
        gain_q16 = smulww(gain_q16, gain_q16);
        gain_q16 = sub_lshift32(
            smulww(state.cng.smth_gain_q16, state.cng.smth_gain_q16),
            gain_q16,
            5,
        );
        gain_q16 = sqrt_approx(gain_q16).wrapping_shl(8);
    }
    let gain_q10 = gain_q16 >> 6;

    let mut exc_mask = CNG_BUF_MASK_MAX;
    while exc_mask > length as i32 {
        exc_mask >>= 1;
    }
    let mut seed = state.cng.rand_seed;
    let mut cng_sig = [0i32; MAX_FRAME_LENGTH + MAX_LPC_ORDER];
    for i in 0..length {
        seed = rand(seed);
        let index = ((seed >> 24) & exc_mask) as usize;
        cng_sig[MAX_LPC_ORDER + i] = state.cng.exc_buf_q14[index];
    }
    let mut a_q12 = [0i16; MAX_LPC_ORDER];
    super::lpc::nlsf_to_lpc(&mut a_q12, &state.cng.smth_nlsf_q15, state.lpc_order);
    cng_sig[..MAX_LPC_ORDER].copy_from_slice(&state.cng.synth_state);
    let order = state.lpc_order;
    for i in 0..length {
        let mut pred_q10 = (order as i32) >> 1;
        for j in 0..order {
            pred_q10 = smlawb(pred_q10, cng_sig[MAX_LPC_ORDER + i - 1 - j], a_q12[j]);
        }
        cng_sig[MAX_LPC_ORDER + i] =
            cng_sig[MAX_LPC_ORDER + i].saturating_add(pred_q10.wrapping_shl(4));
        let value = rshift_round(smulww(cng_sig[MAX_LPC_ORDER + i], gain_q10), 8);
        frame[i] = add_sat16(frame[i], sat16(value));
    }
    state
        .cng
        .synth_state
        .copy_from_slice(&cng_sig[length..length + MAX_LPC_ORDER]);
    state.cng.rand_seed = seed;
}
