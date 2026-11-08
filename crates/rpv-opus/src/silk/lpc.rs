//! SILK line-spectral-frequency decoding and the fixed-point helpers it needs.
//!
//! The parameter path of SILK is defined on integers: NLSF prediction, the
//! stability check and the LPC fit all quantize exactly as RFC 6716 describes.
//! Doing that part with the same integer arithmetic as the specification keeps
//! the synthesized filter identical to the reference decoder, which matters far
//! more than the tiny rounding differences of the float synthesis that follows.

use super::tables::*;

pub const MAX_LPC_ORDER: usize = 16;
pub const MIN_LPC_ORDER: usize = 10;
pub const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
pub const NLSF_QUANT_LEVEL_ADJ_Q10: i32 = 102;

/// One first-stage NLSF codebook (RFC 6716, Section 4.2.7.5.3).
pub struct NlsfCodebook {
    pub n_vectors: usize,
    pub order: usize,
    pub quant_step_size_q16: i32,
    pub cb1_q8: &'static [u8],
    pub cb1_wght_q9: &'static [i16],
    pub cb1_icdf: &'static [u8],
    pub pred_q8: &'static [u8],
    pub ec_sel: &'static [u8],
    pub ec_icdf: &'static [u8],
    pub delta_min_q15: &'static [i16],
}

pub static NLSF_CB_NB_MB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 10,
    quant_step_size_q16: 11796,
    cb1_q8: &SILK_NLSF_CB1_NB_MB_Q8,
    cb1_wght_q9: &SILK_NLSF_CB1_WGHT_Q9,
    cb1_icdf: &SILK_NLSF_CB1_ICDF_NB_MB,
    pred_q8: &SILK_NLSF_PRED_NB_MB_Q8,
    ec_sel: &SILK_NLSF_CB2_SELECT_NB_MB,
    ec_icdf: &SILK_NLSF_CB2_ICDF_NB_MB,
    delta_min_q15: &SILK_NLSF_DELTA_MIN_NB_MB_Q15,
};

pub static NLSF_CB_WB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 16,
    quant_step_size_q16: 9830,
    cb1_q8: &SILK_NLSF_CB1_WB_Q8,
    cb1_wght_q9: &SILK_NLSF_CB1_WB_WGHT_Q9,
    cb1_icdf: &SILK_NLSF_CB1_ICDF_WB,
    pred_q8: &SILK_NLSF_PRED_WB_Q8,
    ec_sel: &SILK_NLSF_CB2_SELECT_WB,
    ec_icdf: &SILK_NLSF_CB2_ICDF_WB,
    delta_min_q15: &SILK_NLSF_DELTA_MIN_WB_Q15,
};

/// `(a + (1 << (shift - 1))) >> shift`, but exactly as the reference macro
/// rounds a signed value, including the `shift == 1` case.
pub fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

pub fn rshift_round64(a: i64, shift: u32) -> i64 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

/// `(a * b) >> 16`, with `b` interpreted as a signed 16-bit value.
pub fn smulwb(a: i32, b: i16) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

/// `a + ((b * c) >> 16)`.
pub fn smlawb(a: i32, b: i32, c: i16) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// Top word of a 64-bit signed product.
pub fn smmul(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 32) as i32
}

fn sat16(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

pub fn saturating_add(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

/// `(a * b) >> 16` without rounding.
pub fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

/// Saturating left shift used by the reference for state updates.
pub fn lshift_sat32(a: i32, shift: u32) -> i32 {
    let low = i32::MIN >> shift;
    let high = i32::MAX >> shift;
    a.clamp(low, high) << shift
}

/// Approximation of `(a << qres) / b` (Inlines.h, `silk_DIV32_varQ`).
pub fn div32_varq(a32: i32, b32: i32, qres: u32) -> i32 {
    let a_headrm = a32.unsigned_abs().leading_zeros() as i32 - 1;
    let a32_nrm = a32.wrapping_shl(a_headrm as u32);
    let b_headrm = b32.unsigned_abs().leading_zeros() as i32 - 1;
    let b32_nrm = b32.wrapping_shl(b_headrm as u32);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = smulwb(a32_nrm, b32_inv as i16);
    let a_norm = a32_nrm.wrapping_sub(((smmul(b32_nrm, result) as i64) << 3) as i32);
    result = smlawb(result, a_norm, b32_inv as i16);
    let lshift = 29 + a_headrm - b_headrm - qres as i32;
    if lshift < 0 {
        lshift_sat32(result, (-lshift) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

/// Inverse of a positive Q0 number in `qres` fractional bits (Inlines.h).
pub fn inverse32_varq(b32: i32, qres: u32) -> i32 {
    if b32 == 0 {
        return 0;
    }
    let b_headrm = b32.unsigned_abs().leading_zeros() as i32 - 1;
    let b32_nrm = b32.wrapping_shl(b_headrm as u32);
    let b32_inv = (i32::MAX >> 2) / (b32_nrm >> 16);
    let mut result = b32_inv.wrapping_shl(16);
    let err_q32 = ((1i32 << 29) - smulwb(b32_nrm, b32_inv as i16)) << 3;
    result = result.wrapping_add(((i64::from(err_q32) * i64::from(b32_inv)) >> 16) as i32);
    let lshift = 61 - b_headrm - qres as i32;
    if lshift <= 0 {
        lshift_sat32(result, (-lshift) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

/// Unpacks the entropy-table index and predictor of one first-stage vector.
pub fn nlsf_unpack(cb: &NlsfCodebook, cb1_index: usize, ec_ix: &mut [i16], pred_q8: &mut [u8]) {
    let order = cb.order;
    let base = cb1_index * order / 2;
    for i in (0..order).step_by(2) {
        let entry = cb.ec_sel[base + i / 2];
        ec_ix[i] = (((entry >> 1) & 7) as i16) * ((2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16);
        pred_q8[i] = cb.pred_q8[i + (entry as usize & 1) * (order - 1)];
        ec_ix[i + 1] = (((entry >> 5) & 7) as i16) * ((2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as i16);
        pred_q8[i + 1] = cb.pred_q8[i + (((entry >> 4) & 1) as usize) * (order - 1) + 1];
    }
}

fn nlsf_residual_dequant(
    x_q10: &mut [i16],
    indices: &[i8],
    pred_coef_q8: &[u8],
    quant_step_size_q16: i32,
    order: usize,
) {
    let mut out_q10: i32 = 0;
    for i in (0..order).rev() {
        let pred_q10 = (out_q10 * i32::from(pred_coef_q8[i])) >> 8;
        out_q10 = i32::from(indices[i]) << 10;
        if out_q10 > 0 {
            out_q10 -= NLSF_QUANT_LEVEL_ADJ_Q10;
        } else if out_q10 < 0 {
            out_q10 += NLSF_QUANT_LEVEL_ADJ_Q10;
        }
        out_q10 = pred_q10 + (((out_q10 as i64 * quant_step_size_q16 as i64) >> 16) as i32);
        x_q10[i] = out_q10 as i16;
    }
}

/// NLSF stabilizer of RFC 6716, Section 4.2.7.5.6.
pub fn nlsf_stabilize(nlsf_q15: &mut [i16], delta_min_q15: &[i16], order: usize) {
    const MAX_LOOPS: usize = 20;
    let mut loop_index = 0;
    while loop_index < MAX_LOOPS {
        let mut min_diff_q15 = i32::from(nlsf_q15[0]) - i32::from(delta_min_q15[0]);
        let mut index = 0usize;
        for i in 1..order {
            let diff =
                i32::from(nlsf_q15[i]) - (i32::from(nlsf_q15[i - 1]) + i32::from(delta_min_q15[i]));
            if diff < min_diff_q15 {
                min_diff_q15 = diff;
                index = i;
            }
        }
        let diff = (1 << 15) - (i32::from(nlsf_q15[order - 1]) + i32::from(delta_min_q15[order]));
        if diff < min_diff_q15 {
            min_diff_q15 = diff;
            index = order;
        }
        if min_diff_q15 >= 0 {
            return;
        }
        if index == 0 {
            nlsf_q15[0] = delta_min_q15[0];
        } else if index == order {
            nlsf_q15[order - 1] = ((1 << 15) - i32::from(delta_min_q15[order])) as i16;
        } else {
            let mut min_center_q15 = 0i32;
            for &delta in delta_min_q15.iter().take(index) {
                min_center_q15 += i32::from(delta);
            }
            min_center_q15 += i32::from(delta_min_q15[index]) >> 1;
            let mut max_center_q15 = 1 << 15;
            for k in (index + 1..=order).rev() {
                max_center_q15 -= i32::from(delta_min_q15[k]);
            }
            max_center_q15 -= i32::from(delta_min_q15[index]) >> 1;
            let center = ((i32::from(nlsf_q15[index - 1]) + i32::from(nlsf_q15[index])) >> 1)
                .clamp(min_center_q15, max_center_q15);
            nlsf_q15[index - 1] = (center - (i32::from(delta_min_q15[index]) >> 1)) as i16;
            nlsf_q15[index] = nlsf_q15[index - 1] + delta_min_q15[index];
        }
        loop_index += 1;
    }
    // Fall back to a sorted, spaced vector when the loop did not converge.
    for i in 1..order {
        let mut j = i;
        while j > 0 && nlsf_q15[j - 1] > nlsf_q15[j] {
            nlsf_q15.swap(j - 1, j);
            j -= 1;
        }
    }
    nlsf_q15[0] = nlsf_q15[0].max(delta_min_q15[0]);
    for i in 1..order {
        nlsf_q15[i] = nlsf_q15[i].max(nlsf_q15[i - 1].saturating_add(delta_min_q15[i]));
    }
    nlsf_q15[order - 1] =
        nlsf_q15[order - 1].min(((1 << 15) - i32::from(delta_min_q15[order])) as i16);
    for i in (0..order - 1).rev() {
        nlsf_q15[i] = nlsf_q15[i].min(nlsf_q15[i + 1] - delta_min_q15[i + 1]);
    }
}

/// Decodes a full NLSF vector from its first-stage index and residuals.
pub fn nlsf_decode(nlsf_q15: &mut [i16], indices: &[i8], cb: &NlsfCodebook) {
    let order = cb.order;
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    let mut res_q10 = [0i16; MAX_LPC_ORDER];
    nlsf_unpack(cb, indices[0] as usize, &mut ec_ix, &mut pred_q8);
    nlsf_residual_dequant(
        &mut res_q10,
        &indices[1..],
        &pred_q8,
        cb.quant_step_size_q16,
        order,
    );
    let base = indices[0] as usize * order;
    for i in 0..order {
        let value = ((i32::from(res_q10[i]) << 14) / i32::from(cb.cb1_wght_q9[base + i]))
            + (i32::from(cb.cb1_q8[base + i]) << 7);
        nlsf_q15[i] = value.clamp(0, 32767) as i16;
    }
    nlsf_stabilize(nlsf_q15, cb.delta_min_q15, order);
}

fn bwexpander_32(ar: &mut [i32], chirp_q16: i32) {
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    let mut chirp = chirp_q16;
    for i in 0..ar.len() - 1 {
        ar[i] = ((chirp as i64 * ar[i] as i64) >> 16) as i32;
        chirp += rshift_round(chirp.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[ar.len() - 1] = ((chirp as i64 * ar[ar.len() - 1] as i64) >> 16) as i32;
}

fn find_poly(out: &mut [i32], clsf: &[i32], dd: usize) {
    const QA: u32 = 16;
    out[0] = 1 << QA;
    out[1] = -clsf[0];
    for k in 1..dd {
        let ftmp = clsf[2 * k];
        out[k + 1] = (out[k - 1] << 1) - rshift_round64(ftmp as i64 * out[k] as i64, QA) as i32;
        for n in (2..=k).rev() {
            out[n] += out[n - 2] - rshift_round64(ftmp as i64 * out[n - 1] as i64, QA) as i32;
        }
        out[1] -= ftmp;
    }
}

fn lpc_fit(a_qout: &mut [i16], a_qin: &mut [i32], qout: u32, qin: u32) {
    const MAX_ITERATIONS: usize = 10;
    let mut iteration = 0;
    while iteration < MAX_ITERATIONS {
        let mut maxabs = 0i32;
        let mut idx = 0usize;
        for (k, &value) in a_qin.iter().enumerate() {
            if value.abs() > maxabs {
                maxabs = value.abs();
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, qin - qout);
        if maxabs > i32::from(i16::MAX) {
            let maxabs = maxabs.min(163838);
            let chirp_q16 = 65470
                - ((((maxabs - i32::from(i16::MAX)) as i64) << 14)
                    / ((maxabs as i64 * (idx + 1) as i64) >> 2)) as i32;
            bwexpander_32(a_qin, chirp_q16);
        } else {
            break;
        }
        iteration += 1;
    }
    if iteration == MAX_ITERATIONS {
        for k in 0..a_qin.len() {
            a_qout[k] = sat16(rshift_round(a_qin[k], qin - qout));
            a_qin[k] = i32::from(a_qout[k]) << (qin - qout);
        }
    } else {
        for k in 0..a_qin.len() {
            a_qout[k] = sat16(rshift_round(a_qin[k], qin - qout));
        }
    }
}

/// Inverse prediction gain, or zero when the filter is unstable.
fn lpc_inverse_pred_gain_qa(a_qa: &mut [i32], order: usize) -> i32 {
    const QA: u32 = 24;
    const A_LIMIT: i32 = 16_776_960; // 0.99975 in Q24
    let mut inv_gain_q30: i32 = 1 << 30;
    let mut k = order - 1;
    while k > 0 {
        if a_qa[k] > A_LIMIT || a_qa[k] < -A_LIMIT {
            return 0;
        }
        let rc_q31 = -(a_qa[k] << (31 - QA));
        let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
        inv_gain_q30 = smmul(inv_gain_q30, rc_mult1_q30) << 2;
        if inv_gain_q30 < ((1i32 << 30) / 10_000) {
            return 0;
        }
        let mult2q = 32 - rc_mult1_q30.unsigned_abs().leading_zeros() as i32;
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2q as u32 + 30);
        for n in 0..k.div_ceil(2) {
            let tmp1 = a_qa[n];
            let tmp2 = a_qa[k - n - 1];
            let first = rshift_round64(
                (tmp1.saturating_sub((rshift_round64(tmp2 as i64 * rc_q31 as i64, 31)) as i32)
                    as i64)
                    * rc_mult2 as i64,
                mult2q as u32,
            );
            if first > i64::from(i32::MAX) || first < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[n] = first as i32;
            let second = rshift_round64(
                (tmp2.saturating_sub((rshift_round64(tmp1 as i64 * rc_q31 as i64, 31)) as i32)
                    as i64)
                    * rc_mult2 as i64,
                mult2q as u32,
            );
            if second > i64::from(i32::MAX) || second < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[k - n - 1] = second as i32;
        }
        k -= 1;
    }
    if a_qa[0] > A_LIMIT || a_qa[0] < -A_LIMIT {
        return 0;
    }
    let rc_q31 = -(a_qa[0] << (31 - QA));
    let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
    inv_gain_q30 = smmul(inv_gain_q30, rc_mult1_q30) << 2;
    if inv_gain_q30 < ((1i32 << 30) / 10_000) {
        return 0;
    }
    inv_gain_q30
}

pub(super) fn lpc_inverse_pred_gain_q12(a_q12: &[i16], order: usize) -> i32 {
    let mut a_qa = [0i32; MAX_LPC_ORDER];
    let mut dc_resp = 0i32;
    for k in 0..order {
        dc_resp += i32::from(a_q12[k]);
        a_qa[k] = i32::from(a_q12[k]) << 12;
    }
    if dc_resp >= 4096 {
        return 0;
    }
    lpc_inverse_pred_gain_qa(&mut a_qa, order)
}

const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];

/// Converts NLSFs to the monic whitening filter in Q12 (RFC 6716, Section 4.2.7.5.7).
pub fn nlsf_to_lpc(a_q12: &mut [i16], nlsf: &[i16], order: usize) {
    const QA: u32 = 16;
    let ordering: &[usize] = if order == 16 {
        &ORDERING16
    } else {
        &ORDERING10
    };
    let mut cos_lsf_qa = [0i32; MAX_LPC_ORDER];
    for k in 0..order {
        let f_int = (nlsf[k] >> 8) as usize;
        let f_frac = i32::from(nlsf[k]) - ((f_int as i32) << 8);
        let cos_val = i32::from(SILK_LSFCOSTAB_FIX_Q12[f_int]);
        let delta = i32::from(SILK_LSFCOSTAB_FIX_Q12[f_int + 1]) - cos_val;
        let value = ((cos_val << 8) as i64 + delta as i64 * f_frac as i64) as i32;
        cos_lsf_qa[ordering[k]] = rshift_round(value, 20 - QA);
    }
    let dd = order / 2;
    let mut p = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q = [0i32; MAX_LPC_ORDER / 2 + 1];
    find_poly(&mut p, &cos_lsf_qa[..], dd);
    find_poly(&mut q, &cos_lsf_qa[1..], dd);
    let mut a32_qa1 = [0i32; MAX_LPC_ORDER];
    for k in 0..dd {
        let p_tmp = p[k + 1] + p[k];
        let q_tmp = q[k + 1] - q[k];
        a32_qa1[k] = -q_tmp - p_tmp;
        a32_qa1[order - k - 1] = q_tmp - p_tmp;
    }
    lpc_fit(a_q12, &mut a32_qa1, 12, QA + 1);
    let mut iteration = 0;
    while lpc_inverse_pred_gain_q12(a_q12, order) == 0 && iteration < 16 {
        bwexpander_32(&mut a32_qa1, 65536 - (2 << iteration));
        for k in 0..order {
            a_q12[k] = rshift_round(a32_qa1[k], QA + 1 - 12) as i16;
        }
        iteration += 1;
    }
}

pub fn bwexpander(a_q12: &mut [i16], order: usize, chirp_q16: i32) {
    let mut chirp = chirp_q16;
    let chirp_minus_one = chirp_q16 - 65536;
    for value in a_q12.iter_mut().take(order - 1) {
        *value = ((i64::from(*value) * i64::from(chirp)) >> 16) as i16;
        chirp += rshift_round(chirp.wrapping_mul(chirp_minus_one), 16);
    }
    a_q12[order - 1] = ((i64::from(a_q12[order - 1]) * i64::from(chirp)) >> 16) as i16;
}

/// Whitens a signal with the LPC filter, as used before LTP re-whitening.
pub fn lpc_analysis_filter(
    out: &mut [i16],
    input: &[i16],
    a_q12: &[i16],
    len: usize,
    order: usize,
) {
    for ix in order..len {
        let mut out32_q12 = 0i32;
        for j in 0..order {
            out32_q12 = out32_q12.wrapping_add(i32::from(input[ix - 1 - j]) * i32::from(a_q12[j]));
        }
        let value = (i32::from(input[ix]) << 12).wrapping_sub(out32_q12);
        out[ix] = sat16(rshift_round(value, 12));
    }
    out[..order].fill(0);
}

const OFFSET_QGAIN: i32 = (2 * 128) / 6 + 16 * 128;
const INV_SCALE_Q16: i32 = (65536 * (((88 - 2) * 128) / 6)) / 63;

pub fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    }
    if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let mut out = 1i32 << (in_log_q7 >> 7);
    let frac_q7 = in_log_q7 & 0x7f;
    let adjust = smlawb(frac_q7, frac_q7 * (128 - frac_q7), -174);
    if in_log_q7 < 2048 {
        out += ((out as i64 * adjust as i64) >> 7) as i32;
    } else {
        out += (out >> 7) * adjust;
    }
    out
}

/// Dequantizes the gain indices of one frame (RFC 6716, Section 4.2.7.4).
pub fn gains_dequant(
    gains_q16: &mut [i32],
    indices: &[i8],
    prev_index: &mut i32,
    conditional: bool,
    nb_subfr: usize,
) {
    for k in 0..nb_subfr {
        if k == 0 && !conditional {
            *prev_index = i32::from(indices[k]).max(*prev_index - 16);
        } else {
            let ind_tmp = i32::from(indices[k]) + (-4);
            let double_step = 2 * 36 - 64 + *prev_index;
            if ind_tmp > double_step {
                *prev_index += (ind_tmp << 1) - double_step;
            } else {
                *prev_index += ind_tmp;
            }
        }
        *prev_index = (*prev_index).clamp(0, 63);
        let log = smulwb(INV_SCALE_Q16, *prev_index as i16) + OFFSET_QGAIN;
        gains_q16[k] = log2lin(log.min(3967));
    }
}
