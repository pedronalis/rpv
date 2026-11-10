//! AMR-WB speech frame decoding (3GPP TS 26.190), following FFmpeg's float decoder.

use crate::celp::{self};
use crate::nb::unpack;
use crate::wb_tables::*;

#[path = "wb_dtx.rs"]
mod dtx;

pub const SUBFRAME: usize = 64;
pub const SUBFRAME_16K: usize = 80;
pub const FRAME: usize = 4 * SUBFRAME_16K;
const ORDER: usize = 16;
const ORDER_16K: usize = 20;
const HB_FIR_SIZE: usize = 30;
const UPS_FIR_SIZE: usize = 12;
const UPS_MEM_SIZE: usize = 2 * UPS_FIR_SIZE;
const P_DELAY_MIN: i32 = 34;
const P_DELAY_MAX: i32 = 231;
/// Corrupt relative lags reach 233; the history keeps that much plus the filter span.
const HISTORY: usize = 256;

pub const MODE_6K60: u8 = 0;
pub const MODE_8K85: u8 = 1;
pub const MODE_12K65: u8 = 2;
pub const MODE_14K25: u8 = 3;
pub const MODE_15K85: u8 = 4;
pub const MODE_18K25: u8 = 5;
pub const MODE_19K85: u8 = 6;
pub const MODE_23K05: u8 = 7;
pub const MODE_23K85: u8 = 8;
pub const MODE_SID: u8 = 9;

const MIN_ISF_SPACING: f64 = 128.0 / 32768.0;
const PRED_FACTOR: f64 = 1.0 / 3.0;
const MIN_ENERGY: f32 = -14.0;
const ENERGY_MEAN: f32 = 30.0;
const PREEMPH_FAC: f32 = 0.68_f64 as f32;
const HPF_31_GAIN: f32 = 0.989_501_953_f64 as f32;
const HPF_400_GAIN: f32 = 0.893_554_687_f64 as f32;

/// Payload bits per frame type (the header octet excluded).
pub fn payload_bits(mode: u8) -> usize {
    usize::from(CF_SIZES_WB[usize::from(mode & 15)])
}

fn order(mode: u8) -> &'static [u16] {
    match mode {
        MODE_6K60 => &ORDER_MODE_6K60,
        MODE_8K85 => &ORDER_MODE_8K85,
        MODE_12K65 => &ORDER_MODE_12K65,
        MODE_14K25 => &ORDER_MODE_14K25,
        MODE_15K85 => &ORDER_MODE_15K85,
        MODE_18K25 => &ORDER_MODE_18K25,
        MODE_19K85 => &ORDER_MODE_19K85,
        MODE_23K05 => &ORDER_MODE_23K05,
        _ => &ORDER_MODE_23K85,
    }
}

/// Initial state of FFmpeg's lagged Fibonacci generator seeded with 1.
const LFG_SEED_1: [u32; 64] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0x9b52c78c, 0x769717a6, 0x7210fe98, 0x30e8499c, 0x405c216a, 0xa361a851,
    0x48a945b2, 0x9a7827b6, 0xfdd55c02, 0x78e7339d, 0x10216e36, 0x481b4450, 0x9a15ac5b, 0x4cc3cc3e,
    0x21a67c60, 0xb4761aec, 0x1963ed24, 0x27308ade, 0x8e602c65, 0xa21145b0, 0xc1f43100, 0xbdd0138a,
    0x9ebb9990, 0x4fcc3b15, 0x76d67110, 0x10cfed53, 0xbf6c273c, 0x97ac729a, 0x0e687b3a, 0x7fc41f86,
    0x65b13dee, 0xa071e7ae, 0x9f4ca96c, 0x80321afd, 0x65774ceb, 0x92c380e5, 0xb2d27c43, 0x215d9740,
    0x989f039e, 0x15fdf5cb, 0xc791c180, 0x841b01f2, 0xa8fd21ef, 0xa1e4a8eb, 0x64ab3959, 0x9f9cdf19,
    0xe89a5244, 0x428ba68e, 0x40157736, 0xaa10cffe, 0xd1ee016f, 0x745b571b, 0x594f9768, 0xc7911a10,
    0xfb23f4cf, 0x2dfa40ec,
];

/// The white noise source of the high band.
#[derive(Clone)]
struct Lfg {
    state: [u32; 64],
    index: u32,
}

impl Lfg {
    fn next(&mut self) -> u32 {
        let i = self.index;
        let a = self.state[(i.wrapping_sub(24) & 63) as usize]
            .wrapping_add(self.state[(i.wrapping_sub(55) & 63) as usize]);
        self.state[(i & 63) as usize] = a;
        self.index = i.wrapping_add(1);
        a
    }
}

/// Unpacked frame parameters: VAD flag, seven ISF indices, then twelve per subframe.
struct Params([u16; 56]);

impl Params {
    fn vad(&self) -> u16 {
        self.0[0]
    }
    fn isp(&self, i: usize) -> usize {
        usize::from(self.0[1 + i])
    }
    fn sub(&self, sub: usize, field: usize) -> u16 {
        self.0[8 + 12 * sub + field]
    }
    fn adap(&self, sub: usize) -> i32 {
        i32::from(self.sub(sub, 0))
    }
    fn ltp(&self, sub: usize) -> bool {
        self.sub(sub, 1) != 0
    }
    fn vq_gain(&self, sub: usize) -> usize {
        usize::from(self.sub(sub, 2) as u8)
    }
    fn hb_gain(&self, sub: usize) -> usize {
        usize::from(self.sub(sub, 3))
    }
    fn pul_ih(&self, sub: usize, i: usize) -> i32 {
        i32::from(self.sub(sub, 4 + i))
    }
    fn pul_il(&self, sub: usize, i: usize) -> i32 {
        i32::from(self.sub(sub, 8 + i))
    }
}

/// How a subframe's high band is generated.
struct Hb {
    /// The mode deciding the gain: `MODE_23K85` reads `index`, others follow the tilt.
    gain_mode: u8,
    index: usize,
    vad: u16,
    /// `MODE_6K60` extrapolates the ISFs to 16 kHz; others weight the core LPC.
    filter_mode: u8,
    lowpass: bool,
}

/// Decoder state of one channel.
#[derive(Clone)]
pub struct State {
    isf_cur: [f32; ORDER],
    isf_q_past: [f32; ORDER],
    isf_past_final: [f32; ORDER],
    isp: [[f64; ORDER]; 4],
    isp_sub4_past: [f64; ORDER],
    lp_coef: [[f32; ORDER]; 4],
    base_pitch_lag: u8,
    pitch_lag_int: u8,
    /// Past excitation, then the current subframe (plus one sample) at `HISTORY`.
    excitation: [f32; HISTORY + SUBFRAME + 1],
    pitch_vector: [f32; SUBFRAME],
    fixed_vector: [f32; SUBFRAME],
    prediction_error: [f32; 4],
    pitch_gain: [f32; 6],
    fixed_gain: [f32; 2],
    tilt_coef: f32,
    prev_ir_filter_nr: u8,
    prev_tr_gain: f32,
    samples_az: [f32; ORDER + SUBFRAME],
    samples_up: [f32; UPS_MEM_SIZE + SUBFRAME],
    samples_hb: [f32; ORDER_16K + SUBFRAME_16K],
    hpf_31_mem: [f32; 2],
    hpf_400_mem: [f32; 2],
    demph_mem: f32,
    bpf_6_7_mem: [f32; HB_FIR_SIZE],
    lpf_7_mem: [f32; HB_FIR_SIZE],
    prng: Lfg,
    first_frame: bool,
    /// Energy of the last frame's excitation and its VAD flag, for comfort noise.
    exc_energy: f64,
    vad: u16,
}

impl Default for State {
    fn default() -> Self {
        let mut isf_past_final = [0.0; ORDER];
        for (out, init) in isf_past_final.iter_mut().zip(ISF_INIT) {
            *out = f32::from(init) * (1.0 / 32768.0);
        }
        Self {
            isf_cur: [0.0; ORDER],
            isf_q_past: [0.0; ORDER],
            isf_past_final,
            isp: [[0.0; ORDER]; 4],
            isp_sub4_past: [0.0; ORDER],
            lp_coef: [[0.0; ORDER]; 4],
            base_pitch_lag: 0,
            pitch_lag_int: 0,
            excitation: [0.0; HISTORY + SUBFRAME + 1],
            pitch_vector: [0.0; SUBFRAME],
            fixed_vector: [0.0; SUBFRAME],
            prediction_error: [MIN_ENERGY; 4],
            pitch_gain: [0.0; 6],
            fixed_gain: [0.0; 2],
            tilt_coef: 0.0,
            prev_ir_filter_nr: 0,
            prev_tr_gain: 0.0,
            samples_az: [0.0; ORDER + SUBFRAME],
            samples_up: [0.0; UPS_MEM_SIZE + SUBFRAME],
            samples_hb: [0.0; ORDER_16K + SUBFRAME_16K],
            hpf_31_mem: [0.0; 2],
            hpf_400_mem: [0.0; 2],
            demph_mem: 0.0,
            bpf_6_7_mem: [0.0; HB_FIR_SIZE],
            lpf_7_mem: [0.0; HB_FIR_SIZE],
            prng: Lfg {
                state: LFG_SEED_1,
                index: 0,
            },
            first_frame: true,
            exc_energy: 0.0,
            vad: 1,
        }
    }
}

const Q15: f32 = 1.0 / 32768.0;

fn decode_isf_indices_36b(params: &Params, isf: &mut [f32; ORDER]) {
    for i in 0..9 {
        isf[i] = f32::from(DICO1_ISF[params.isp(0)][i]) * Q15;
    }
    for i in 0..7 {
        isf[i + 9] = f32::from(DICO2_ISF[params.isp(1)][i]) * Q15;
    }
    for i in 0..5 {
        isf[i] += f32::from(DICO21_ISF_36B[params.isp(2)][i]) * Q15;
    }
    for i in 0..4 {
        isf[i + 5] += f32::from(DICO22_ISF_36B[params.isp(3)][i]) * Q15;
    }
    for i in 0..7 {
        isf[i + 9] += f32::from(DICO23_ISF_36B[params.isp(4)][i]) * Q15;
    }
}

fn decode_isf_indices_46b(params: &Params, isf: &mut [f32; ORDER]) {
    for i in 0..9 {
        isf[i] = f32::from(DICO1_ISF[params.isp(0)][i]) * Q15;
    }
    for i in 0..7 {
        isf[i + 9] = f32::from(DICO2_ISF[params.isp(1)][i]) * Q15;
    }
    for i in 0..3 {
        isf[i] += f32::from(DICO21_ISF[params.isp(2)][i]) * Q15;
    }
    for i in 0..3 {
        isf[i + 3] += f32::from(DICO22_ISF[params.isp(3)][i]) * Q15;
    }
    for i in 0..3 {
        isf[i + 6] += f32::from(DICO23_ISF[params.isp(4)][i]) * Q15;
    }
    for i in 0..3 {
        isf[i + 9] += f32::from(DICO24_ISF[params.isp(5)][i]) * Q15;
    }
    for i in 0..4 {
        isf[i + 12] += f32::from(DICO25_ISF[params.isp(6)][i]) * Q15;
    }
}

fn isf_add_mean_and_past(isf: &mut [f32; ORDER], past: &mut [f32; ORDER]) {
    for i in 0..ORDER {
        let tmp = isf[i];
        isf[i] += f32::from(ISF_MEAN[i]) * Q15;
        isf[i] = (f64::from(isf[i]) + PRED_FACTOR * f64::from(past[i])) as f32;
        past[i] = tmp;
    }
}

fn stability_factor(isf: &[f32; ORDER], past: &[f32; ORDER]) -> f32 {
    let mut acc = 0.0f32;
    for i in 0..ORDER - 1 {
        acc += (isf[i] - past[i]) * (isf[i] - past[i]);
    }
    let value = 1.25 - f64::from(acc) * 0.8 * 512.0;
    (if 0.0 > value { 0.0 } else { value }) as f32
}

/// Pitch lag (integer, quarter sample fraction) for the 12.65 kbit/s and higher modes.
fn decode_pitch_lag_high(index: i32, base: &mut u8, subframe: usize) -> (i32, i32) {
    if subframe == 0 || subframe == 2 {
        let (lag, frac) = if index < 376 {
            let lag = (index + 137) >> 2;
            (lag, index - (lag << 2) + 136)
        } else if index < 440 {
            let lag = (index + 257 - 376) >> 1;
            (lag, (index - (lag << 1) + 256 - 376) * 2)
        } else {
            (index - 280, 0)
        };
        *base = celp::clip(lag - 8 - i32::from(frac < 0), P_DELAY_MIN, P_DELAY_MAX - 15) as u8;
        (lag, frac)
    } else {
        let lag = (index + 1) >> 2;
        (lag + i32::from(*base), index - (lag << 2))
    }
}

/// Pitch lag for the 6.60 and 8.85 kbit/s modes (half sample resolution in quarters).
fn decode_pitch_lag_low(index: i32, base: &mut u8, subframe: usize, mode: u8) -> (i32, i32) {
    if subframe == 0 || (subframe == 2 && mode != MODE_6K60) {
        let (lag, frac) = if index < 116 {
            let lag = (index + 69) >> 1;
            (lag, (index - (lag << 1) + 68) * 2)
        } else {
            (index - 24, 0)
        };
        *base = celp::clip(lag - 8 - i32::from(frac < 0), P_DELAY_MIN, P_DELAY_MAX - 15) as u8;
        (lag, frac)
    } else {
        let lag = (index + 1) >> 1;
        (lag + i32::from(*base), (index - (lag << 1)) * 2)
    }
}

fn bit_str(x: i32, lsb: u32, len: u32) -> i32 {
    ((x as u32 >> lsb) & ((1u32 << len) - 1)) as i32
}

fn bit_pos(x: i32, p: u32) -> bool {
    (x >> p) & 1 != 0
}

fn decode_1p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let pos = bit_str(code, 0, m) + off;
    out[0] = if bit_pos(code, m) { -pos } else { pos };
}

fn decode_2p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let pos0 = bit_str(code, m, m) + off;
    let pos1 = bit_str(code, 0, m) + off;
    let negative = bit_pos(code, 2 * m);
    out[0] = if negative { -pos0 } else { pos0 };
    out[1] = if negative { -pos1 } else { pos1 };
    if pos0 > pos1 {
        out[1] = -out[1];
    }
}

fn decode_3p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let half_2p = i32::from(bit_pos(code, 2 * m - 1)) << (m - 1);
    decode_2p_track(out, bit_str(code, 0, 2 * m - 1), m - 1, off + half_2p);
    decode_1p_track(&mut out[2..], bit_str(code, 2 * m, m + 1), m, off);
}

fn decode_4p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let b_offset = 1 << (m - 1);
    match bit_str(code, 4 * m - 2, 2) {
        0 => {
            let half_4p = i32::from(bit_pos(code, 4 * m - 3)) << (m - 1);
            let subhalf_2p = i32::from(bit_pos(code, 2 * m - 3)) << (m - 2);
            decode_2p_track(
                out,
                bit_str(code, 0, 2 * m - 3),
                m - 2,
                off + half_4p + subhalf_2p,
            );
            decode_2p_track(
                &mut out[2..],
                bit_str(code, 2 * m - 2, 2 * m - 1),
                m - 1,
                off + half_4p,
            );
        }
        1 => {
            decode_1p_track(out, bit_str(code, 3 * m - 2, m), m - 1, off);
            decode_3p_track(
                &mut out[1..],
                bit_str(code, 0, 3 * m - 2),
                m - 1,
                off + b_offset,
            );
        }
        2 => {
            decode_2p_track(out, bit_str(code, 2 * m - 1, 2 * m - 1), m - 1, off);
            decode_2p_track(
                &mut out[2..],
                bit_str(code, 0, 2 * m - 1),
                m - 1,
                off + b_offset,
            );
        }
        _ => {
            decode_3p_track(out, bit_str(code, m, 3 * m - 2), m - 1, off);
            decode_1p_track(&mut out[3..], bit_str(code, 0, m), m - 1, off + b_offset);
        }
    }
}

fn decode_5p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let half_3p = i32::from(bit_pos(code, 5 * m - 1)) << (m - 1);
    decode_3p_track(
        out,
        bit_str(code, 2 * m + 1, 3 * m - 2),
        m - 1,
        off + half_3p,
    );
    decode_2p_track(&mut out[3..], bit_str(code, 0, 2 * m + 1), m, off);
}

fn decode_6p_track(out: &mut [i32], code: i32, m: u32, off: i32) {
    let b_offset = 1 << (m - 1);
    let half_more = i32::from(bit_pos(code, 6 * m - 5)) << (m - 1);
    let half_other = b_offset - half_more;
    match bit_str(code, 6 * m - 4, 2) {
        0 => {
            decode_1p_track(out, bit_str(code, 0, m), m - 1, off + half_more);
            decode_5p_track(
                &mut out[1..],
                bit_str(code, m, 5 * m - 5),
                m - 1,
                off + half_more,
            );
        }
        1 => {
            decode_1p_track(out, bit_str(code, 0, m), m - 1, off + half_other);
            decode_5p_track(
                &mut out[1..],
                bit_str(code, m, 5 * m - 5),
                m - 1,
                off + half_more,
            );
        }
        2 => {
            decode_2p_track(out, bit_str(code, 0, 2 * m - 1), m - 1, off + half_other);
            decode_4p_track(
                &mut out[2..],
                bit_str(code, 2 * m - 1, 4 * m - 4),
                m - 1,
                off + half_more,
            );
        }
        _ => {
            decode_3p_track(out, bit_str(code, 3 * m - 2, 3 * m - 2), m - 1, off);
            decode_3p_track(
                &mut out[3..],
                bit_str(code, 0, 3 * m - 2),
                m - 1,
                off + b_offset,
            );
        }
    }
}

fn decode_fixed_vector(out: &mut [f32; SUBFRAME], params: &Params, sub: usize, mode: u8) {
    let mut sig_pos = [[0i32; 6]; 4];
    let spacing = if mode == MODE_6K60 { 2 } else { 4 };
    let lo = |i| params.pul_il(sub, i);
    let hi = |i| params.pul_ih(sub, i);
    match mode {
        MODE_6K60 => {
            for i in 0..2 {
                decode_1p_track(&mut sig_pos[i], lo(i), 5, 1);
            }
        }
        MODE_8K85 => {
            for i in 0..4 {
                decode_1p_track(&mut sig_pos[i], lo(i), 4, 1);
            }
        }
        MODE_12K65 => {
            for i in 0..4 {
                decode_2p_track(&mut sig_pos[i], lo(i), 4, 1);
            }
        }
        MODE_14K25 => {
            for i in 0..2 {
                decode_3p_track(&mut sig_pos[i], lo(i), 4, 1);
            }
            for i in 2..4 {
                decode_2p_track(&mut sig_pos[i], lo(i), 4, 1);
            }
        }
        MODE_15K85 => {
            for i in 0..4 {
                decode_3p_track(&mut sig_pos[i], lo(i), 4, 1);
            }
        }
        MODE_18K25 => {
            for i in 0..4 {
                decode_4p_track(&mut sig_pos[i], lo(i) + (hi(i) << 14), 4, 1);
            }
        }
        MODE_19K85 => {
            for i in 0..2 {
                decode_5p_track(&mut sig_pos[i], lo(i) + (hi(i) << 10), 4, 1);
            }
            for i in 2..4 {
                decode_4p_track(&mut sig_pos[i], lo(i) + (hi(i) << 14), 4, 1);
            }
        }
        _ => {
            for i in 0..4 {
                decode_6p_track(&mut sig_pos[i], lo(i) + (hi(i) << 11), 4, 1);
            }
        }
    }
    out.fill(0.0);
    for i in 0..4 {
        for j in 0..usize::from(PULSES_NB_PER_MODE_TR[usize::from(mode)][i]) {
            let pos = (sig_pos[i][j].unsigned_abs() as usize - 1) * spacing + i;
            out[pos] += if sig_pos[i][j] < 0 { -1.0 } else { 1.0 };
        }
    }
}

fn voice_factor(p_vector: &[f32], p_gain: f32, f_vector: &[f32], f_gain: f32) -> f32 {
    let p_ener =
        f64::from(celp::dot(p_vector, p_vector, SUBFRAME)) * f64::from(p_gain) * f64::from(p_gain);
    let f_ener =
        f64::from(celp::dot(f_vector, f_vector, SUBFRAME)) * f64::from(f_gain) * f64::from(f_gain);
    ((p_ener - f_ener) / (p_ener + f_ener + 0.01)) as f32
}

fn noise_enhancer(fixed_gain: f32, prev_tr_gain: &mut f32, voice_fac: f32, stab_fac: f32) -> f32 {
    let sm_fac = (0.5 * f64::from(1.0 - voice_fac) * f64::from(stab_fac)) as f32;
    let g0 = if fixed_gain < *prev_tr_gain {
        let up = fixed_gain + fixed_gain * (6226.0 * Q15);
        if *prev_tr_gain > up {
            up
        } else {
            *prev_tr_gain
        }
    } else {
        let down = fixed_gain * (27536.0 * Q15);
        if *prev_tr_gain > down {
            *prev_tr_gain
        } else {
            down
        }
    };
    *prev_tr_gain = g0;
    sm_fac * g0 + (1.0 - sm_fac) * fixed_gain
}

fn pitch_enhancer(v: &mut [f32; SUBFRAME], voice_fac: f32) {
    let cpe = (0.125 * f64::from(1.0 + voice_fac)) as f32;
    let mut last = v[0];
    v[0] -= cpe * v[1];
    for i in 1..SUBFRAME - 1 {
        let cur = v[i];
        v[i] -= cpe * (last + v[i + 1]);
        last = cur;
    }
    v[SUBFRAME - 1] -= cpe * last;
}

fn upsample_5_4(out: &mut [f32], samples_up: &[f32]) {
    // `in` starts at UPS_FIR_SIZE, `in0` at 1.
    let mut i = 0;
    let mut int_part = 0;
    for _ in 0..SUBFRAME_16K / 5 {
        out[i] = samples_up[UPS_FIR_SIZE + int_part];
        i += 1;
        let mut frac = 4;
        for _ in 1..5 {
            out[i] = celp::dot(
                &samples_up[1 + int_part..],
                &UPSAMPLE_FIR[4 - frac],
                UPS_MEM_SIZE,
            );
            int_part += 1;
            frac -= 1;
            i += 1;
        }
    }
}

fn auto_correlation(diff_isf: &[f32], mean: f32, lag: usize) -> f32 {
    let mut sum = 0.0f32;
    for i in 7..ORDER - 2 {
        let prod = (diff_isf[i] - mean) * (diff_isf[i - lag] - mean);
        sum += prod * prod;
    }
    sum
}

/// Extends the 16 ISFs to the 20 of a 16 kHz LP filter (6.60 kbit/s high band).
fn extrapolate_isf(isf: &mut [f32; ORDER_16K]) {
    let mut diff_isf = [0.0f32; ORDER - 2];
    isf[ORDER_16K - 1] = isf[ORDER - 1];
    for i in 0..ORDER - 2 {
        diff_isf[i] = isf[i + 1] - isf[i];
    }
    let mut diff_mean = 0.0f32;
    for d in &diff_isf[2..ORDER - 2] {
        diff_mean += d * (1.0 / (ORDER - 4) as f32);
    }
    let mut corr_lag = [0.0f32; 3];
    let mut i_max_corr = 0;
    for i in 0..3 {
        corr_lag[i] = auto_correlation(&diff_isf, diff_mean, i + 2);
        if corr_lag[i] > corr_lag[i_max_corr] {
            i_max_corr = i;
        }
    }
    i_max_corr += 1;
    for i in ORDER - 1..ORDER_16K - 1 {
        isf[i] = isf[i - 1] + isf[i - 1 - i_max_corr] - isf[i - 2 - i_max_corr];
    }
    let est = (7965.0 + f64::from(isf[2] - isf[3] - isf[4]) / 6.0) as f32;
    // `FFMIN(est, 7600)` has the type of `est`: single precision.
    let capped = if est > 7600.0 { 7600.0 } else { est };
    let scale = (0.5 * f64::from(capped - isf[ORDER - 2])
        / f64::from(isf[ORDER_16K - 2] - isf[ORDER - 2])) as f32;
    for (j, i) in (ORDER - 1..ORDER_16K - 1).enumerate() {
        diff_isf[j] = scale * (isf[i] - isf[i - 1]);
    }
    for i in 1..ORDER_16K - ORDER {
        if f64::from(diff_isf[i] + diff_isf[i - 1]) < 5.0 {
            if diff_isf[i] > diff_isf[i - 1] {
                diff_isf[i - 1] = (5.0 - f64::from(diff_isf[i])) as f32;
            } else {
                diff_isf[i] = (5.0 - f64::from(diff_isf[i - 1])) as f32;
            }
        }
    }
    for (j, i) in (ORDER - 1..ORDER_16K - 1).enumerate() {
        isf[i] = isf[i - 1] + diff_isf[j] * Q15;
    }
    for value in &mut isf[..ORDER_16K - 1] {
        *value = (f64::from(*value) * 0.8) as f32;
    }
}

fn lpc_weighting(out: &mut [f32], lpc: &[f32], gamma: f32) {
    let mut fac = gamma;
    for (o, l) in out.iter_mut().zip(lpc) {
        *o = l * fac;
        fac *= gamma;
    }
}

fn hb_fir_filter(
    out: &mut [f32; SUBFRAME_16K],
    coef: &[f32; HB_FIR_SIZE + 1],
    mem: &mut [f32; HB_FIR_SIZE],
    input: &[f32],
) {
    let mut data = [0.0f32; SUBFRAME_16K + HB_FIR_SIZE];
    data[..HB_FIR_SIZE].copy_from_slice(mem);
    data[HB_FIR_SIZE..].copy_from_slice(&input[..SUBFRAME_16K]);
    for i in 0..SUBFRAME_16K {
        let mut v = 0.0f32;
        for j in 0..=HB_FIR_SIZE {
            v += data[i + j] * coef[j];
        }
        out[i] = v;
    }
    mem.copy_from_slice(&data[SUBFRAME_16K..]);
}

/// Error from a frame whose parameters cannot be decoded.
pub struct Corrupt;

impl State {
    fn decode_pitch_vector(
        &mut self,
        params: &Params,
        sub: usize,
        mode: u8,
    ) -> Result<(), Corrupt> {
        let (mut lag_int, lag_frac) = if mode <= MODE_8K85 {
            decode_pitch_lag_low(params.adap(sub), &mut self.base_pitch_lag, sub, mode)
        } else {
            decode_pitch_lag_high(params.adap(sub), &mut self.base_pitch_lag, sub)
        };
        self.pitch_lag_int = lag_int as u8;
        lag_int += i32::from(lag_frac > 0);
        let frac_pos = lag_frac + if lag_frac > 0 { 0 } else { 4 };
        let input = HISTORY as i32 + 1 - lag_int;
        if lag_int < 1 || input < ORDER as i32 || !(0..=4).contains(&frac_pos) {
            return Err(Corrupt);
        }
        celp::interpolate(
            &mut self.excitation,
            HISTORY,
            input as usize,
            &AC_INTER,
            4,
            frac_pos as usize,
            ORDER,
            SUBFRAME + 1,
        );
        let exc = &mut self.excitation;
        if params.ltp(sub) {
            self.pitch_vector
                .copy_from_slice(&exc[HISTORY..HISTORY + SUBFRAME]);
        } else {
            for i in 0..SUBFRAME {
                let at = HISTORY + i;
                self.pitch_vector[i] = (0.18 * f64::from(exc[at - 1])
                    + 0.64 * f64::from(exc[at])
                    + 0.18 * f64::from(exc[at + 1])) as f32;
            }
            exc[HISTORY..HISTORY + SUBFRAME].copy_from_slice(&self.pitch_vector);
        }
        Ok(())
    }

    fn pitch_sharpening(&mut self) {
        let v = &mut self.fixed_vector;
        for i in (1..SUBFRAME).rev() {
            v[i] -= v[i - 1] * self.tilt_coef;
        }
        let lag = usize::from(self.pitch_lag_int);
        for i in lag..SUBFRAME {
            v[i] = (f64::from(v[i]) + f64::from(v[i - lag]) * 0.85) as f32;
        }
    }

    /// Adaptive phase dispersion; returns whether `out` holds the filtered vector.
    fn anti_sparseness(&mut self, mode: u8, out: &mut [f32; SUBFRAME]) -> bool {
        if mode > MODE_8K85 {
            return false;
        }
        let g = f64::from(self.pitch_gain[0]);
        let mut nr: u8 = if g < 0.6 {
            0
        } else if g < 0.9 {
            1
        } else {
            2
        };
        if f64::from(self.fixed_gain[0]) > 3.0 * f64::from(self.fixed_gain[1]) {
            if nr < 2 {
                nr += 1;
            }
        } else {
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
        }
        self.prev_ir_filter_nr = nr;
        nr += u8::from(mode == MODE_8K85);
        if nr < 2 {
            let coef = if nr == 0 {
                &IR_FILTER_STR
            } else {
                &IR_FILTER_MID
            };
            out.fill(0.0);
            for i in 0..SUBFRAME {
                let v = self.fixed_vector[i];
                if v != 0.0 {
                    celp::circ_add_in_place(out, coef, i, v, SUBFRAME);
                }
            }
            return true;
        }
        false
    }

    fn synthesis(
        &mut self,
        sub: usize,
        excitation: &mut [f32; SUBFRAME],
        fixed_gain: f32,
        fixed_vector: &[f32; SUBFRAME],
        mode: u8,
    ) {
        let pitch_gain = self.pitch_gain[0];
        celp::weighted_sum(
            excitation,
            &self.pitch_vector,
            fixed_vector,
            pitch_gain,
            fixed_gain,
            SUBFRAME,
        );
        if f64::from(pitch_gain) > 0.5 && mode <= MODE_8K85 {
            let energy = celp::dot(excitation, excitation, SUBFRAME);
            let factor = (0.25 * f64::from(pitch_gain) * f64::from(pitch_gain)) as f32;
            for i in 0..SUBFRAME {
                excitation[i] += factor * self.pitch_vector[i];
            }
            celp::scale_to_energy(excitation, energy);
        }
        let lpc = self.lp_coef[sub];
        celp::lp_synthesis(&mut self.samples_az, ORDER, &lpc, excitation, SUBFRAME);
    }

    fn find_hb_gain(&self, synth: &[f32], hb_idx: usize, vad: u16, mode: u8) -> f32 {
        if mode == MODE_23K85 {
            return f32::from(QUA_HB_GAIN[hb_idx]) * (1.0 / 16384.0);
        }
        let wsp = i32::from(vad > 0);
        let tmp = celp::dot(synth, &synth[1..], SUBFRAME - 1);
        let tilt = if tmp > 0.0 {
            tmp / celp::dot(synth, synth, SUBFRAME)
        } else {
            0.0
        };
        celp::clipf(
            ((1.0 - f64::from(tilt)) * (1.25 - 0.25 * f64::from(wsp))) as f32,
            0.1_f64 as f32,
            1.0,
        )
    }

    fn scaled_hb_excitation(
        &mut self,
        hb_exc: &mut [f32; SUBFRAME_16K],
        synth_exc: &[f32],
        hb_gain: f32,
    ) {
        let energy = celp::dot(synth_exc, synth_exc, SUBFRAME);
        for v in hb_exc.iter_mut() {
            *v = (32768.0 - f64::from(self.prng.next() as u16)) as f32;
        }
        celp::scale_to_energy(hb_exc, energy * hb_gain * hb_gain);
    }

    fn hb_synthesis(&mut self, sub: usize, exc: &[f32; SUBFRAME_16K], mode: u8) {
        let mut hb_lpc = [0.0f32; ORDER_16K];
        let order = if mode == MODE_6K60 {
            let mut e_isf = [0.0f32; ORDER_16K];
            let c = ISFP_INTER[sub];
            celp::weighted_sum(
                &mut e_isf,
                &self.isf_past_final,
                &self.isf_cur,
                c,
                (1.0 - f64::from(c)) as f32,
                ORDER,
            );
            extrapolate_isf(&mut e_isf);
            e_isf[ORDER_16K - 1] = (f64::from(e_isf[ORDER_16K - 1]) * 2.0) as f32;
            let mut e_isp = [0.0f64; ORDER_16K];
            celp::lsf_to_lsp(&mut e_isp, &e_isf);
            celp::isp_to_lpc(&e_isp, &mut hb_lpc, ORDER_16K);
            let copy = hb_lpc;
            lpc_weighting(&mut hb_lpc, &copy, 0.9_f64 as f32);
            ORDER_16K
        } else {
            lpc_weighting(&mut hb_lpc, &self.lp_coef[sub], 0.6_f64 as f32);
            ORDER
        };
        celp::lp_synthesis(
            &mut self.samples_hb,
            ORDER_16K,
            &hb_lpc[..order],
            exc,
            SUBFRAME_16K,
        );
    }

    fn update_sub_state(&mut self) {
        self.excitation.copy_within(SUBFRAME..HISTORY + SUBFRAME, 0);
        self.pitch_gain.copy_within(0..5, 1);
        self.fixed_gain[1] = self.fixed_gain[0];
        self.samples_az.copy_within(SUBFRAME.., 0);
        self.samples_up.copy_within(SUBFRAME.., 0);
        self.samples_hb.copy_within(SUBFRAME_16K.., 0);
    }

    /// Everything after the LP synthesis of one subframe: de-emphasis, high-pass filter and
    /// upsampling of the core band, then the 6.4 to 7 kHz band; adds 80 samples to `sub_out`.
    fn render_subframe(
        &mut self,
        sub: usize,
        sub_out: &mut [f32],
        synth_exc: &[f32; SUBFRAME],
        hb: &Hb,
    ) {
        // De-emphasis into the upsampling buffer.
        let up = &mut self.samples_up;
        let az = &self.samples_az[ORDER..];
        up[UPS_MEM_SIZE] = az[0] + PREEMPH_FAC * self.demph_mem;
        for i in 1..SUBFRAME {
            up[UPS_MEM_SIZE + i] = az[i] + up[UPS_MEM_SIZE + i - 1] * PREEMPH_FAC;
        }
        self.demph_mem = up[UPS_MEM_SIZE + SUBFRAME - 1];
        celp::order_2_transfer(
            &mut up[UPS_MEM_SIZE..],
            &HPF_ZEROS,
            &HPF_31_POLES,
            HPF_31_GAIN,
            &mut self.hpf_31_mem,
        );
        upsample_5_4(sub_out, &self.samples_up);

        // High band (6.4 to 7 kHz).
        let mut hb_samples = [0.0f32; SUBFRAME_16K];
        hb_samples[..SUBFRAME].copy_from_slice(&self.samples_up[UPS_MEM_SIZE..]);
        celp::order_2_transfer(
            &mut hb_samples[..SUBFRAME],
            &HPF_ZEROS,
            &HPF_400_POLES,
            HPF_400_GAIN,
            &mut self.hpf_400_mem,
        );
        let hb_gain = self.find_hb_gain(&hb_samples, hb.index, hb.vad, hb.gain_mode);
        let mut hb_exc = [0.0f32; SUBFRAME_16K];
        self.scaled_hb_excitation(&mut hb_exc, synth_exc, hb_gain);
        self.hb_synthesis(sub, &hb_exc, hb.filter_mode);
        let hb_in = self.samples_hb;
        hb_fir_filter(
            &mut hb_samples,
            &BPF_6_7_COEF,
            &mut self.bpf_6_7_mem,
            &hb_in[ORDER_16K..],
        );
        if hb.lowpass {
            let copy = hb_samples;
            hb_fir_filter(&mut hb_samples, &LPF_7_COEF, &mut self.lpf_7_mem, &copy);
        }
        for i in 0..SUBFRAME_16K {
            sub_out[i] = (sub_out[i] + hb_samples[i]) * Q15;
        }
        self.update_sub_state();
    }

    /// Decodes the payload of a speech frame (modes 0 to 8) into 320 samples in [-1, 1].
    pub fn decode(
        &mut self,
        mode: u8,
        payload: &[u8],
        out: &mut [f32; FRAME],
    ) -> Result<(), Corrupt> {
        let mut params = Params([0; 56]);
        unpack(&mut params.0, payload, order(mode));
        self.exc_energy = 0.0;
        self.vad = params.vad();
        if mode == MODE_6K60 {
            decode_isf_indices_36b(&params, &mut self.isf_cur);
        } else {
            decode_isf_indices_46b(&params, &mut self.isf_cur);
        }
        isf_add_mean_and_past(&mut self.isf_cur, &mut self.isf_q_past);
        celp::set_min_dist_lsf(&mut self.isf_cur[..ORDER - 1], MIN_ISF_SPACING);
        let stab_fac = stability_factor(&self.isf_cur, &self.isf_past_final);
        self.isf_cur[ORDER - 1] = (f64::from(self.isf_cur[ORDER - 1]) * 2.0) as f32;
        celp::lsf_to_lsp(&mut self.isp[3], &self.isf_cur);
        if self.first_frame {
            self.first_frame = false;
            self.isp_sub4_past = self.isp[3];
        }
        for k in 0..3 {
            let c = f64::from(ISFP_INTER[k]);
            for i in 0..ORDER {
                self.isp[k][i] = (1.0 - c) * self.isp_sub4_past[i] + c * self.isp[3][i];
            }
        }
        for sub in 0..4 {
            celp::isp_to_lpc(&self.isp[sub], &mut self.lp_coef[sub], ORDER);
        }
        for sub in 0..4 {
            let sub_out = &mut out[sub * SUBFRAME_16K..(sub + 1) * SUBFRAME_16K];
            self.decode_pitch_vector(&params, sub, mode)?;
            decode_fixed_vector(&mut self.fixed_vector, &params, sub, mode);
            self.pitch_sharpening();
            let gains = if mode <= MODE_8K85 {
                QUA_GAIN_6B[params.vq_gain(sub)]
            } else {
                QUA_GAIN_7B[params.vq_gain(sub)]
            };
            self.pitch_gain[0] = f32::from(gains[0]) * (1.0 / 16384.0);
            let factor = f32::from(gains[1]) * (1.0 / 2048.0);
            let energy =
                celp::dot(&self.fixed_vector, &self.fixed_vector, SUBFRAME) / SUBFRAME as f32;
            self.fixed_gain[0] = celp::amr_set_fixed_gain(
                factor,
                energy,
                &mut self.prediction_error,
                ENERGY_MEAN,
                &ENERGY_PRED_FAC,
            );
            let voice_fac = voice_factor(
                &self.pitch_vector,
                self.pitch_gain[0],
                &self.fixed_vector,
                self.fixed_gain[0],
            );
            self.tilt_coef = (f64::from(voice_fac) * 0.25 + 0.25) as f32;
            for i in 0..SUBFRAME {
                let e = &mut self.excitation[HISTORY + i];
                *e *= self.pitch_gain[0];
                *e += self.fixed_gain[0] * self.fixed_vector[i];
                *e = e.trunc();
            }
            self.exc_energy += self.excitation[HISTORY..HISTORY + SUBFRAME]
                .iter()
                .map(|e| f64::from(*e).powi(2))
                .sum::<f64>();
            let synth_gain = noise_enhancer(
                self.fixed_gain[0],
                &mut self.prev_tr_gain,
                voice_fac,
                stab_fac,
            );
            let mut spare = [0.0f32; SUBFRAME];
            let mut vector = if self.anti_sparseness(mode, &mut spare) {
                spare
            } else {
                self.fixed_vector
            };
            pitch_enhancer(&mut vector, voice_fac);
            let mut synth_exc = [0.0f32; SUBFRAME];
            self.synthesis(sub, &mut synth_exc, synth_gain, &vector, mode);

            let hb = Hb {
                gain_mode: mode,
                index: params.hb_gain(sub),
                vad: params.vad(),
                filter_mode: mode,
                lowpass: mode == MODE_23K85,
            };
            self.render_subframe(sub, sub_out, &synth_exc, &hb);
        }
        self.isp_sub4_past = self.isp[3];
        self.isf_past_final = self.isf_cur;
        Ok(())
    }
}

/// One WB channel: the speech decoder and, between talk spurts, comfort noise.
#[derive(Default)]
pub struct Channel {
    speech: State,
    dtx: dtx::Dtx,
    prev_mode: u8,
    /// Consecutive good speech frames flagged inactive.
    vad_hist: u32,
}

fn invalid(message: &str) -> rpv_core::Error {
    rpv_core::Error::Invalid(format!("AMR-WB: {message}"))
}

impl Channel {
    /// Decodes the frame at the start of `data` into `out`; returns the bytes it used, which
    /// for a lost frame may exceed `data`.
    pub fn decode_frame(&mut self, data: &[u8], out: &mut Vec<f32>) -> rpv_core::Result<usize> {
        let mode = (data[0] >> 3) & 15;
        let good = data[0] & 4 != 0;
        let size = payload_bits(mode).div_ceil(8) + 1;
        let rx = match (mode, good) {
            (0..=8, true) => dtx::Rx::Speech,
            (0..=8, false) => dtx::Rx::SpeechBad,
            (MODE_SID, true) if data.len() >= size && data[1 + 35 / 8] >> (7 - 35 % 8) & 1 != 0 => {
                dtx::Rx::SidUpdate
            }
            (MODE_SID, true) => dtx::Rx::SidFirst,
            (MODE_SID, false) => dtx::Rx::SidBad,
            (14, _) => dtx::Rx::SpeechLost,
            (15, _) => dtx::Rx::NoData,
            (_, true) => return Err(invalid(&format!("reserved frame type {mode}"))),
            // FFmpeg: a bad frame of any type is silence.
            (_, false) => dtx::Rx::NoData,
        };
        if matches!(rx, dtx::Rx::Speech | dtx::Rx::SidUpdate | dtx::Rx::SidFirst)
            && data.len() < size
        {
            return Err(invalid("truncated frame"));
        }
        let mut frame = [0.0f32; FRAME];
        let next = self.dtx.handle(rx);
        if next == dtx::Phase::Speech {
            match rx {
                dtx::Rx::Speech => {
                    self.speech
                        .decode(mode, &data[1..size], &mut frame)
                        .map_err(|Corrupt| invalid("corrupt frame"))?;
                    self.dtx.activity_update(&self.speech);
                    self.prev_mode = mode;
                    if self.speech.vad == 0 {
                        self.vad_hist += 1;
                    } else {
                        self.vad_hist = 0;
                    }
                }
                // Lost outside a pause: FFmpeg's silence, the state untouched.
                dtx::Rx::SpeechLost if good => {
                    return Err(invalid("frame type 14"));
                }
                _ => {}
            }
            self.dtx.phase = dtx::Phase::Speech;
        } else {
            let mut bits = [0u8; 35];
            if rx == dtx::Rx::SidUpdate {
                for (k, bit) in bits.iter_mut().enumerate() {
                    *bit = data[1 + k / 8] >> (7 - k % 8) & 1;
                }
            }
            let sid = (rx == dtx::Rx::SidUpdate).then_some(&bits);
            let bad = !matches!(rx, dtx::Rx::SidUpdate | dtx::Rx::SidFirst);
            self.dtx.decode(
                &mut self.speech,
                next,
                sid,
                self.prev_mode,
                self.vad_hist,
                bad,
                &mut frame,
            );
        }
        out.extend_from_slice(&frame);
        Ok(size)
    }
}
