//! SILK synthesis: excitation reconstruction, long-term prediction, short-term
//! prediction and the gain scaling that produces the internal 8/12/16 kHz PCM.
//!
//! This stage runs in the same fixed-point domains as RFC 6716 (`Q14` for the
//! LPC signal, `Q15` for the LTP history). The filter recursions are feedback
//! loops with poles close to the unit circle, so keeping the exact integer
//! rounding of the specification is what makes the output match the reference;
//! an equivalent float recurrence drifts by percent after a few dozen samples.

use super::lpc::{
    MAX_LPC_ORDER, div32_varq, inverse32_varq, lpc_analysis_filter, lshift_sat32, smlawb, smulwb,
    smulww,
};
use super::tables::SILK_QUANTIZATION_OFFSETS_Q10;
use super::{ChannelState, LTP_ORDER, MAX_FRAME_LENGTH, QUANT_LEVEL_ADJUST_Q10};

fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

fn sat16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Reconstructs the excitation from the shell-coded pulses (RFC 6716, 4.2.7.8).
fn build_excitation(state: &mut ChannelState, pulses: &[i16]) {
    let offset_q10 = i32::from(
        SILK_QUANTIZATION_OFFSETS_Q10[state.indices.signal_type >> 1]
            [state.indices.quant_offset_type],
    );
    let mut seed = state.indices.seed;
    for (i, &pulse) in pulses.iter().take(state.frame_length).enumerate() {
        seed = 907_633_515i32.wrapping_add(seed.wrapping_mul(196_314_165));
        let mut value = i32::from(pulse) << 14;
        if value > 0 {
            value -= QUANT_LEVEL_ADJUST_Q10 << 4;
        } else if value < 0 {
            value += QUANT_LEVEL_ADJUST_Q10 << 4;
        }
        value += offset_q10 << 4;
        if seed < 0 {
            value = -value;
        }
        state.exc_q14[i] = value;
        seed = seed.wrapping_add(i32::from(pulse));
    }
}

pub(super) fn decode_core(state: &mut ChannelState, pulses: &[i16], out: &mut [i16]) {
    let subfr_length = state.subfr_length;
    let order = state.lpc_order;
    build_excitation(state, pulses);

    let interp = state.indices.nlsf_interp_q2 < 4;
    let signal_type = state.indices.signal_type;
    let mut s_ltp = [0i16; MAX_FRAME_LENGTH];
    let mut s_ltp_q15 = [0i32; MAX_FRAME_LENGTH + MAX_FRAME_LENGTH];
    let mut s_lpc = [0i32; MAX_LPC_ORDER + 80];
    s_lpc[..MAX_LPC_ORDER].copy_from_slice(&state.s_lpc_q14);

    let mut prev_gain_q16 = state.prev_gain_q16;
    let mut ltp_idx = state.ltp_mem_length;
    let mut exc_pos = 0usize;
    let mut out_pos = 0usize;

    for subframe in 0..state.nb_subfr {
        let a_q12 = state.ctrl.pred_coef_q12[subframe >> 1];
        let b_q14 =
            &state.ctrl.ltp_coef_q14[subframe * LTP_ORDER..subframe * LTP_ORDER + LTP_ORDER];
        let gain_q16 = state.ctrl.gains_q16[subframe];
        let gain_q10 = gain_q16 >> 6;
        let gain_adj = if gain_q16 != prev_gain_q16 {
            div32_varq(prev_gain_q16, gain_q16, 16)
        } else {
            1 << 16
        };
        if gain_adj != 1 << 16 {
            for value in &mut s_lpc[..MAX_LPC_ORDER] {
                *value = smulww(gain_adj, *value);
            }
        }
        prev_gain_q16 = gain_q16;

        let mut voiced = signal_type == 2;
        if voiced {
            let lag = state.ctrl.pitch_l[subframe];
            if lag <= 0 {
                voiced = false;
            } else {
                let lag = lag as usize;
                if subframe == 0 || (subframe == 2 && interp) {
                    let start = state.ltp_mem_length as i32
                        - lag as i32
                        - order as i32
                        - (LTP_ORDER as i32 / 2);
                    if start <= 0 {
                        voiced = false;
                    } else {
                        let start = start as usize;
                        if subframe == 2 {
                            let copy_len = 2 * subfr_length;
                            state.out_buf[state.ltp_mem_length..state.ltp_mem_length + copy_len]
                                .copy_from_slice(&out[..copy_len]);
                        }
                        let len = state.ltp_mem_length - start;
                        let mut whitened = vec![0i16; len];
                        lpc_analysis_filter(
                            &mut whitened,
                            &state.out_buf[start + subframe * subfr_length..],
                            &a_q12[..order],
                            len,
                            order,
                        );
                        s_ltp[start..start + len].copy_from_slice(&whitened);
                        let mut inv_gain_q31 = inverse32_varq(gain_q16, 47);
                        if subframe == 0 {
                            inv_gain_q31 =
                                smulwb(inv_gain_q31, state.ctrl.ltp_scale_q14 as i16) << 2;
                        }
                        for i in 0..lag + LTP_ORDER / 2 {
                            s_ltp_q15[ltp_idx - i - 1] =
                                smulwb(inv_gain_q31, s_ltp[state.ltp_mem_length - i - 1]);
                        }
                    }
                } else if gain_adj != 1 << 16 {
                    for i in 0..lag + LTP_ORDER / 2 {
                        s_ltp_q15[ltp_idx - i - 1] = smulww(gain_adj, s_ltp_q15[ltp_idx - i - 1]);
                    }
                }
            }

            if voiced {
                let lag = state.ctrl.pitch_l[subframe] as usize;
                let prediction_base = ltp_idx + 2 - lag;
                for i in 0..subfr_length {
                    let mut ltp_pred_q13 = 2i32;
                    for (j, &coefficient) in b_q14.iter().enumerate() {
                        ltp_pred_q13 = smlawb(
                            ltp_pred_q13,
                            s_ltp_q15[prediction_base + i - j],
                            coefficient,
                        );
                    }
                    let value =
                        state.exc_q14[exc_pos + i].wrapping_add(ltp_pred_q13.wrapping_shl(1));
                    s_ltp_q15[ltp_idx] = value.wrapping_shl(1);
                    ltp_idx += 1;
                    state.exc_q14[exc_pos + i] = value;
                }
            }
        }

        for i in 0..subfr_length {
            let mut pred_q10 = (order / 2) as i32;
            for j in 0..order {
                pred_q10 = smlawb(pred_q10, s_lpc[MAX_LPC_ORDER + i - 1 - j], a_q12[j]);
            }
            let residual = state.exc_q14[exc_pos + i];
            let value = residual.saturating_add(lshift_sat32(pred_q10, 4));
            s_lpc[MAX_LPC_ORDER + i] = value;
            let scaled = smulww(value, gain_q10);
            out[out_pos + i] = sat16(rshift_round(scaled, 8));
        }

        s_lpc.copy_within(subfr_length..subfr_length + MAX_LPC_ORDER, 0);
        exc_pos += subfr_length;
        out_pos += subfr_length;
    }

    state.s_lpc_q14.copy_from_slice(&s_lpc[..MAX_LPC_ORDER]);
    state.prev_gain_q16 = prev_gain_q16;
}
