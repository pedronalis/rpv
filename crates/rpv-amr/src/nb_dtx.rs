//! AMR-NB comfort noise (3GPP TS 26.092 and the TS 26.073 reference decoder), evaluated in
//! floating point on top of the FFmpeg-style speech state.
//!
//! Units follow the reference with its fixed-point scaling removed: energies are log2 of the
//! mean sample energy, LSFs are normalised frequencies (0 to 0.5) and LSPs their cosines.

use super::{FRAME, ORDER, SUBFRAME, State};
use crate::celp;
use crate::nb_tables::{HIGHPASS_POLES, HIGHPASS_ZEROS, LSF_3_1, LSF_3_2, LSF_3_3, LSF_3_MEAN};

const HIST: usize = 8;
const HANG_CONST: i32 = 7;
const ELAPSED_FRAMES_THRESH: i32 = 30;
const MAX_EMPTY_THRESH: i32 = 50;
const PN_INITIAL_SEED: u32 = 0x7081_6958;
/// Minimum LSF distance of the reference's `Reorder_lsf` (205 in Q15).
const LSF_GAP: f64 = 205.0 / 32768.0;
/// LSP of a flat spectrum, the reference's reset value.
const LSP_INIT: [i16; ORDER] = [
    30000, 26000, 21000, 15000, 8000, 0, -8000, -15000, -21000, -26000,
];
const LSF_INIT: [i16; ORDER] = [
    1384, 2077, 3420, 5108, 6742, 8122, 9863, 11092, 12714, 13701,
];
/// Spread of the LSF variability per coefficient (Q15).
const LSF_HIST_MEAN_SCALE: [i16; ORDER] =
    [20000, 20000, 20000, 20000, 20000, 18000, 16384, 8192, 0, 0];
/// Energy correction per speech mode, log2 amplitude in Q11.
const LOG_EN_ADJUST: [i16; 9] = [-1023, -878, -732, -586, -440, -294, -148, 0, 0];
/// Predictor of the first LSF residual of a SID frame, `past_rq_init` (Q15 normalised).
const PAST_RQ_INIT: [[i16; ORDER]; 8] = [
    [-258, -318, -439, -634, -656, -773, -711, -502, -268, -193],
    [-2, 125, 122, -39, -9, 105, 129, 283, 372, 575],
    [-277, -324, -197, -487, -445, -362, -292, -27, 177, 543],
    [342, 517, 516, 130, 27, -104, -120, -140, -74, -56],
    [-564, -943, -1520, -965, -814, -526, -322, -2, 159, 657],
    [-312, -284, -386, -597, -493, -526, -418, -229, 105, 449],
    [-557, -870, -1075, -919, -950, -752, -709, -316, 62, 486],
    [-314, -191, -203, -330, -160, -103, -51, 131, 338, 515],
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Speech,
    Dtx,
    Mute,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rx {
    Speech,
    SidFirst,
    SidUpdate,
    SidBad,
    NoData,
}

fn q15(values: &[i16; ORDER]) -> [f64; ORDER] {
    values.map(|v| f64::from(v) / 32768.0)
}

fn lsf_to_lsp(lsf: &[f64; ORDER]) -> [f64; ORDER] {
    lsf.map(|f| (2.0 * std::f64::consts::PI * f).cos())
}

fn lsp_to_lsf(lsp: &[f64; ORDER]) -> [f64; ORDER] {
    lsp.map(|p| p.clamp(-1.0, 1.0).acos() / (2.0 * std::f64::consts::PI))
}

/// `Reorder_lsf`: each LSF at least `LSF_GAP` above the previous one (and above 0).
fn reorder(lsf: &mut [f64; ORDER]) {
    let mut min = LSF_GAP;
    for v in lsf {
        if *v < min {
            *v = min;
        }
        min = *v + LSF_GAP;
    }
}

/// The reference's 31-bit pseudo-noise register; returns `bits` bits, the first one highest.
fn pseudonoise(seed: &mut u32, bits: u32) -> u32 {
    let mut out = 0;
    for _ in 0..bits {
        let feedback = (*seed ^ (*seed >> 28)) & 1;
        out = (out << 1) | (*seed & 1);
        *seed >>= 1;
        if feedback != 0 {
            *seed |= 0x4000_0000;
        }
    }
    out
}

/// Prediction gain of `lpc` (`A(z) = 1 + sum lpc[i] z^-(i+1)`) through its reflection
/// coefficients. As in the reference's `A_Refl`, it is 1 when the filter is unstable or
/// when a step-down coefficient leaves the Q12 range (|a| >= 8), which the fixed-point
/// reference also treats as unstable.
fn prediction_error(lpc: &[f32; ORDER]) -> f64 {
    let mut a = lpc.map(f64::from);
    let mut error = 1.0;
    for i in (0..ORDER).rev() {
        let k = a[i];
        if k.abs() >= 1.0 {
            return 1.0;
        }
        let scale = 1.0 - k * k;
        error *= scale;
        let prev = a;
        for j in 0..i {
            a[j] = (prev[j] - k * prev[i - 1 - j]) / scale;
            if a[j].abs() * 4096.0 > 32767.0 {
                return 1.0;
            }
        }
    }
    error
}

pub struct Dtx {
    since_last_sid: i32,
    true_sid_period_inv: f64,
    log_en: f64,
    old_log_en: f64,
    seed: u32,
    lsp: [f64; ORDER],
    lsp_old: [f64; ORDER],
    lsf_hist: [[f64; ORDER]; HIST],
    lsf_hist_ptr: usize,
    lsf_hist_mean: [[f64; ORDER]; HIST],
    log_pg_mean: f64,
    log_en_hist: [f64; HIST],
    log_en_hist_ptr: usize,
    /// log2 amplitude.
    log_en_adjust: f64,
    hangover_count: i32,
    elapsed_count: i32,
    sid_frame: bool,
    valid_data: bool,
    hangover_added: bool,
    pub phase: Phase,
    data_updated: bool,
}

impl Default for Dtx {
    fn default() -> Self {
        let log_en = 3500.0 / 1024.0;
        Self {
            since_last_sid: 0,
            true_sid_period_inv: 0.25,
            log_en,
            old_log_en: log_en,
            seed: PN_INITIAL_SEED,
            lsp: q15(&LSP_INIT),
            lsp_old: q15(&LSP_INIT),
            lsf_hist: [q15(&LSF_INIT); HIST],
            lsf_hist_ptr: 0,
            lsf_hist_mean: [[0.0; ORDER]; HIST],
            log_pg_mean: 0.0,
            log_en_hist: [log_en; HIST],
            log_en_hist_ptr: 0,
            log_en_adjust: 0.0,
            hangover_count: HANG_CONST,
            elapsed_count: 32767,
            sid_frame: false,
            valid_data: false,
            hangover_added: false,
            phase: Phase::Dtx,
            data_updated: false,
        }
    }
}

impl Dtx {
    /// `rx_dtx_handler`: the state the frame is decoded in.
    pub fn handle(&mut self, rx: Rx) -> Phase {
        let sid = matches!(rx, Rx::SidFirst | Rx::SidUpdate | Rx::SidBad);
        let next = if sid || (self.phase != Phase::Speech && rx == Rx::NoData) {
            let mut next = Phase::Dtx;
            if self.phase == Phase::Mute && matches!(rx, Rx::SidBad | Rx::SidFirst | Rx::NoData) {
                next = Phase::Mute;
            }
            self.since_last_sid += 1;
            if rx != Rx::SidUpdate && self.since_last_sid > MAX_EMPTY_THRESH {
                next = Phase::Mute;
            }
            next
        } else {
            self.since_last_sid = 0;
            Phase::Speech
        };
        if !self.data_updated && rx == Rx::SidUpdate {
            self.elapsed_count = 0;
        }
        self.elapsed_count = self.elapsed_count.saturating_add(1).min(32767);
        self.hangover_added = false;
        let encoder_dtx = (sid || rx == Rx::NoData) && !(rx == Rx::NoData && next == Phase::Speech);
        if !encoder_dtx {
            self.hangover_count = HANG_CONST;
        } else if self.elapsed_count > ELAPSED_FRAMES_THRESH {
            self.hangover_added = true;
            self.elapsed_count = 0;
            self.hangover_count = 0;
        } else if self.hangover_count == 0 {
            self.elapsed_count = 0;
        } else {
            self.hangover_count -= 1;
        }
        if next != Phase::Speech {
            self.sid_frame = sid;
            self.valid_data = rx == Rx::SidUpdate;
            if rx == Rx::SidBad {
                self.hangover_added = false;
            }
        }
        next
    }

    /// `dtx_dec_activity_update` after a speech frame.
    pub fn activity_update(&mut self, speech: &State) {
        self.lsf_hist_ptr = (self.lsf_hist_ptr + 1) % HIST;
        self.lsf_hist[self.lsf_hist_ptr] = speech.lsf_q[3].map(f64::from);
        // The reference sums 2 x^2 in 32 bits and takes Log2, which is 0 for silence.
        let energy = (2.0 * speech.synth_energy).min(f64::from(i32::MAX));
        let log = if energy >= 1.0 { energy.log2() } else { 0.0 };
        self.log_en_hist_ptr = (self.log_en_hist_ptr + 1) % HIST;
        self.log_en_hist[self.log_en_hist_ptr] = log - (7497.0 + 1024.0) / 1024.0;
    }

    /// `dtx_dec` plus the decoder resets around it: 160 samples of comfort noise in `out`
    /// before the high-pass filter. `sid` holds the five SID parameters of a good SID frame.
    pub fn decode(
        &mut self,
        speech: &mut State,
        next: Phase,
        mode: u8,
        sid: Option<&[u16; 5]>,
        out: &mut [f32; FRAME],
    ) {
        let adjust = f64::from(LOG_EN_ADJUST[usize::from(mode.min(8))]) / 2048.0;
        // Decoder_amr_reset(MRDTX): excitation, pitch and gain histories and the LSF
        // predictor; the synthesis and postfilter memories and the gain predictor stay.
        speech.excitation.fill(0.0);
        speech.pitch_lag_int = 40;
        speech.beta = 0.0;
        speech.pitch_gain = [0.0; 5];
        speech.fixed_gain = [0.0; 5];
        speech.prev_lsf_r = [0; ORDER];
        speech.prev_sparse_fixed_gain = 0.0;
        speech.prev_ir_filter_nr = 0;
        speech.ir_filter_onset = 0;

        if self.hangover_added && self.sid_frame {
            // First SID after a hangover: the noise follows the last eight speech frames.
            self.log_en_adjust = adjust;
            let next_ptr = (self.lsf_hist_ptr + 1) % HIST;
            self.lsf_hist[next_ptr] = self.lsf_hist[self.lsf_hist_ptr];
            let next_ptr = (self.log_en_hist_ptr + 1) % HIST;
            self.log_en_hist[next_ptr] = self.log_en_hist[self.log_en_hist_ptr];
            self.log_en = self.log_en_hist.iter().sum::<f64>() / HIST as f64;
            let mut lsf = [0.0; ORDER];
            for i in 0..ORDER {
                lsf[i] = self.lsf_hist.iter().map(|h| h[i]).sum::<f64>() / HIST as f64;
            }
            self.lsp = lsf_to_lsp(&lsf);
            // The Q11 adjustment subtracts from the Q10 energy in the reference.
            self.log_en -= 2.0 * self.log_en_adjust;
            for i in 0..ORDER {
                let scale = f64::from(LSF_HIST_MEAN_SCALE[i]) / 32768.0;
                for j in 0..HIST {
                    let deviation = (self.lsf_hist[j][i] - lsf[i]) * scale;
                    let mut size = deviation.abs();
                    if size > 655.0 / 32768.0 {
                        size = 655.0 / 32768.0 + (size - 655.0 / 32768.0) / 4.0;
                    }
                    size = size.min(1310.0 / 32768.0);
                    self.lsf_hist_mean[j][i] = size.copysign(deviation);
                }
            }
        }
        if self.sid_frame {
            self.lsp_old = self.lsp;
            self.old_log_en = self.log_en;
            if let (true, Some(sid)) = (self.valid_data, sid) {
                let length = self.since_last_sid.min(32);
                self.since_last_sid = 0;
                self.true_sid_period_inv = if length >= 2 {
                    1.0 / f64::from(length)
                } else {
                    0.5
                };
                let mut residual = [0i16; ORDER];
                residual[..3].copy_from_slice(&LSF_3_1[usize::from(sid[1])]);
                residual[3..6].copy_from_slice(&LSF_3_2[usize::from(sid[2])]);
                residual[6..].copy_from_slice(&LSF_3_3[usize::from(sid[3])]);
                let predictor = &PAST_RQ_INIT[usize::from(sid[0])];
                let mut lsf = [0.0; ORDER];
                for i in 0..ORDER {
                    lsf[i] = f64::from(residual[i] + predictor[i]) / 32768.0
                        + f64::from(LSF_3_MEAN[i]) / 8000.0;
                }
                reorder(&mut lsf);
                self.lsp = lsf_to_lsp(&lsf);
                self.log_en = if sid[4] == 0 {
                    -32.0
                } else {
                    f64::from(sid[4]) / 2.0 - 5.0
                };
                if !self.data_updated || self.phase == Phase::Speech {
                    self.lsp_old = self.lsp;
                    self.old_log_en = self.log_en;
                }
            }
            // The fixed-codebook gain predictor restarts from the noise level (dB).
            let init = (self.log_en * 512.0 - 9000.0).clamp(-14436.0, 0.0) / 1024.0;
            speech.prediction_error = [init as f32; 4];
        }
        self.log_en_adjust = 0.9 * self.log_en_adjust + 0.1 * adjust;
        let fac = (f64::from(self.since_last_sid + 1) * self.true_sid_period_inv).min(1.0);
        let log_en = fac * self.log_en + (1.0 - fac) * self.old_log_en;
        let mut lsp = [0.0; ORDER];
        for i in 0..ORDER {
            lsp[i] = fac * self.lsp[i] + (1.0 - fac) * self.lsp_old[i];
        }
        let variability = (1.0 - 0.3 * (self.log_pg_mean - 0.6)).clamp(0.0, 1.0);
        let row = pseudonoise(&mut self.seed, 3) as usize;
        let mut lsf = lsp_to_lsf(&lsp);
        let mut lsf_variab = lsf;
        for i in 0..ORDER {
            lsf_variab[i] += variability * self.lsf_hist_mean[row][i];
        }
        reorder(&mut lsf);
        reorder(&mut lsf_variab);
        let lsp = lsf_to_lsp(&lsf);
        let mut lpc = [0.0f32; ORDER];
        let mut lpc_variab = [0.0f32; ORDER];
        celp::lsp_to_lpc(&lsp, &mut lpc, 5);
        celp::lsp_to_lpc(&lsf_to_lsp(&lsf_variab), &mut lpc_variab, 5);
        let log_pg = -0.5 * prediction_error(&lpc).log2();
        self.log_pg_mean = 0.9 * self.log_pg_mean + 0.1 * log_pg;
        let level = (0.5 * log_en + 4.0 - log_pg + self.log_en_adjust).exp2() / 8.0;
        for sub in 0..4 {
            // Ten unit pulses, one per track, with pseudo-random positions and signs.
            let mut excitation = [0.0f32; SUBFRAME];
            for k in 0..10 {
                let position = pseudonoise(&mut self.seed, 2) as usize * 10 + k;
                let sign = if pseudonoise(&mut self.seed, 1) > 0 {
                    1.0
                } else {
                    -1.0
                };
                excitation[position] = (sign * level) as f32;
            }
            celp::lp_synthesis(
                &mut speech.samples_in,
                ORDER,
                &lpc_variab,
                &excitation,
                SUBFRAME,
            );
            speech.lpc[sub] = lpc;
            speech.postfilter(sub, mode, &mut out[sub * SUBFRAME..(sub + 1) * SUBFRAME]);
            speech.samples_in.copy_within(SUBFRAME.., 0);
        }
        let gain = (f64::from(super::HIGHPASS_GAIN) * super::SAMPLE_SCALE) as f32;
        celp::order_2_transfer(
            out,
            &HIGHPASS_ZEROS,
            &HIGHPASS_POLES,
            gain,
            &mut speech.high_pass_mem,
        );
        // Cb_gain_average after the reset: smoothing off for the first speech frames.
        speech.diff_count = 20;
        speech.hang_count = 0;
        if next == Phase::Mute {
            let length = match self.since_last_sid {
                l if l > 32 => 32,
                l if l <= 0 => 8,
                l => l,
            };
            self.true_sid_period_inv = 1.0 / f64::from(length);
            self.since_last_sid = 0;
            self.lsp_old = self.lsp;
            self.old_log_en = self.log_en;
            self.log_en -= 0.25;
        }
        if self.sid_frame && (self.valid_data || self.hangover_added) {
            self.since_last_sid = 0;
            self.data_updated = true;
        }
        // The speech decoder resumes from the noise's spectrum (`past_lsf_q`, `lsp_old`).
        let lsf32 = lsf.map(|f| f as f32);
        speech.lsf_q = [lsf32; 4];
        speech.prev_lsp_sub4 = lsp;
        let lsf_avg = speech.lsf_avg;
        celp::weighted_sum(
            &mut speech.lsf_avg,
            &lsf_avg,
            &lsf32,
            0.84_f64 as f32,
            0.16_f64 as f32,
            ORDER,
        );
        self.phase = next;
    }
}
