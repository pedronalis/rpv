//! SILK decoding for Opus (RFC 6716, Section 4.2).
//!
//! One Opus frame in SILK or hybrid mode carries one to three SILK frames of
//! 10 or 20 ms. The bitstream is decoded in the order the specification fixes:
//! VAD and LBRR flags, stereo predictors, per-frame type and gains, NLSFs, pitch
//! and LTP parameters, and finally the shell-coded excitation. Synthesis then
//! runs the LTP and LPC filters at the internal rate and the resampler brings
//! the result to 48 kHz.
//!
//! Integer arithmetic is used wherever the specification quantizes a parameter;
//! the synthesis itself runs in `f32` with the same Q-domain scaling so the
//! error stays far below one 16-bit step. A lost packet is concealed with the
//! reference LPC/LTP extrapolation and comfort noise ([`plc`]), and the LBRR
//! frame of the following packet can reconstruct it through
//! [`SilkDecoder::decode_fec`], as libopus does with `decode_fec`.

pub mod lpc;
mod plc;
mod resample;
mod synth;
mod tables;

use crate::packet::{Bandwidth, Toc};
use crate::range::RangeDecoder;
use lpc::{
    MAX_LPC_ORDER, NLSF_CB_NB_MB, NLSF_CB_WB, NlsfCodebook, gains_dequant, nlsf_decode, nlsf_to_lpc,
};
use resample::Resampler;
use rpv_core::{Error, Result};
use tables::*;

const MAX_FRAME_LENGTH: usize = 320;
const MAX_NB_SUBFR: usize = 4;
const LTP_ORDER: usize = 5;
const MAX_OUT_BUF: usize = MAX_FRAME_LENGTH + 2 * 80;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const SILK_MAX_PULSES: usize = 16;
const N_RATE_LEVELS: usize = 10;
const SHELL_CODEC_FRAME_LENGTH: usize = 16;
const MAX_NB_SHELL_BLOCKS: usize = 20;

/// The three conditional-coding modes of RFC 6716, Section 4.2.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cond {
    Independently,
    Conditionally,
    IndependentlyNoLtpScaling,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Indices {
    pub signal_type: usize,
    pub quant_offset_type: usize,
    pub gains: [i8; MAX_NB_SUBFR],
    pub nlsf: [i8; 17],
    pub nlsf_interp_q2: i32,
    pub lag_index: i32,
    pub contour_index: i32,
    pub per_index: usize,
    pub ltp_index: [i8; MAX_NB_SUBFR],
    pub ltp_scale_index: i32,
    pub seed: i32,
}

#[derive(Clone, Copy)]
pub(super) struct Control {
    pub gains_q16: [i32; MAX_NB_SUBFR],
    pub pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    pub pitch_l: [i32; MAX_NB_SUBFR],
    pub ltp_scale_q14: i32,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            gains_q16: [0; MAX_NB_SUBFR],
            pred_coef_q12: [[0; MAX_LPC_ORDER]; 2],
            ltp_coef_q14: [0; LTP_ORDER * MAX_NB_SUBFR],
            pitch_l: [0; MAX_NB_SUBFR],
            ltp_scale_q14: 0,
        }
    }
}

#[derive(Clone)]
pub(super) struct ChannelState {
    pub fs_khz: usize,
    pub frame_length: usize,
    pub subfr_length: usize,
    pub nb_subfr: usize,
    pub ltp_mem_length: usize,
    pub lpc_order: usize,
    pub cb: &'static NlsfCodebook,
    pub prev_gain_q16: i32,
    pub exc_q14: [i32; MAX_FRAME_LENGTH],
    pub s_lpc_q14: [i32; MAX_LPC_ORDER],
    pub out_buf: [i16; MAX_OUT_BUF],
    pub lag_prev: i32,
    pub last_gain_index: i32,
    pub prev_signal_type: usize,
    pub first_frame_after_reset: bool,
    pub prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub ec_prev_lag_index: i32,
    pub ec_prev_signal_type: usize,
    pub vad_flags: [bool; 3],
    pub lbrr_flag: bool,
    pub lbrr_flags: [bool; 3],
    pub n_frames_decoded: usize,
    pub loss_cnt: usize,
    pub plc: plc::PlcState,
    pub cng: plc::CngState,
    pub indices: Indices,
    pub ctrl: Control,
    pub resampler: Resampler,
}

impl ChannelState {
    fn new() -> Self {
        Self {
            fs_khz: 0,
            frame_length: 0,
            subfr_length: 0,
            nb_subfr: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            cb: &NLSF_CB_NB_MB,
            prev_gain_q16: 65536,
            exc_q14: [0; MAX_FRAME_LENGTH],
            s_lpc_q14: [0; MAX_LPC_ORDER],
            out_buf: [0; MAX_OUT_BUF],
            lag_prev: 0,
            last_gain_index: 10,
            prev_signal_type: 2,
            first_frame_after_reset: true,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            ec_prev_lag_index: 0,
            ec_prev_signal_type: 0,
            vad_flags: [false; 3],
            lbrr_flag: false,
            lbrr_flags: [false; 3],
            n_frames_decoded: 0,
            loss_cnt: 0,
            plc: plc::PlcState::default(),
            cng: plc::CngState::default(),
            indices: Indices::default(),
            ctrl: Control::default(),
            resampler: Resampler::new(),
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn set_fs(&mut self, fs_khz: usize, api_hz: usize, nb_subfr: usize) {
        self.nb_subfr = nb_subfr;
        self.subfr_length = 5 * fs_khz;
        let frame_length = self.subfr_length * nb_subfr;
        if self.fs_khz != fs_khz || self.resampler_rate() != api_hz {
            self.resampler.init(fs_khz * 1000, api_hz);
        }
        if self.fs_khz != fs_khz || frame_length != self.frame_length {
            if self.fs_khz != fs_khz {
                self.ltp_mem_length = 20 * fs_khz;
                if fs_khz == 8 || fs_khz == 12 {
                    self.lpc_order = lpc::MIN_LPC_ORDER;
                    self.cb = &NLSF_CB_NB_MB;
                } else {
                    self.lpc_order = MAX_LPC_ORDER;
                    self.cb = &NLSF_CB_WB;
                }
                self.first_frame_after_reset = true;
                self.lag_prev = 100;
                self.last_gain_index = 10;
                self.prev_signal_type = 2;
                self.out_buf.fill(0);
                self.s_lpc_q14.fill(0);
            }
            self.fs_khz = fs_khz;
            self.frame_length = frame_length;
        }
    }

    fn resampler_rate(&self) -> usize {
        // The resampler only holds three input rates; keep the API rate at 48 kHz.
        48_000
    }
}

#[derive(Clone, Copy, Default)]
struct StereoState {
    pred_prev_q13: [i32; 2],
    s_mid: [i16; 2],
    s_side: [i16; 2],
}

#[derive(Clone)]
pub struct SilkDecoder {
    channels: usize,
    api_channels: usize,
    prev_channels: usize,
    stereo: StereoState,
    prev_decode_only_middle: bool,
    state: [ChannelState; 2],
}

impl SilkDecoder {
    pub fn new(channels: usize) -> Self {
        assert!(channels == 1 || channels == 2);
        Self {
            channels,
            api_channels: channels,
            prev_channels: 0,
            stereo: StereoState::default(),
            prev_decode_only_middle: false,
            state: [ChannelState::new(), ChannelState::new()],
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn reset(&mut self) {
        self.stereo = StereoState::default();
        self.prev_decode_only_middle = false;
        self.prev_channels = 0;
        self.state[0].reset();
        self.state[1].reset();
    }

    /// Decodes one Opus frame in SILK or hybrid mode.
    ///
    /// `frame_samples` is the duration of the Opus frame at 48 kHz (480 to 2880).
    /// The result is interleaved `f32` at 48 kHz for `channels` streams.
    pub fn decode(
        &mut self,
        range: &mut RangeDecoder,
        frame_samples: usize,
        toc: &Toc,
    ) -> Result<Vec<f32>> {
        let channels = if toc.stereo { 2 } else { 1 };
        self.channels = channels;
        let fs_khz = match toc.bandwidth {
            Bandwidth::Narrow => 8,
            Bandwidth::Medium => 12,
            Bandwidth::Wide | Bandwidth::SuperWide | Bandwidth::Full => 16,
        };
        let payload_ms = frame_samples / 48;
        let n_frames = match payload_ms {
            10 | 20 => 1,
            40 => 2,
            60 => 3,
            _ => return Err(Error::Invalid("invalid SILK payload duration".into())),
        };
        let nb_subfr = if payload_ms == 10 { 2 } else { 4 };

        let increased = self.channels > self.prev_channels;
        let stereo_to_mono = self.channels == 1 && self.prev_channels == 2;
        if increased && self.channels == 2 {
            self.state[1].reset();
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
        }
        for channel in 0..self.channels {
            self.state[channel].n_frames_decoded = 0;
            self.state[channel].set_fs(fs_khz, 48_000, nb_subfr);
        }
        if increased && self.channels == 2 {
            // The reference decoder starts the new side channel from the mid channel's
            // resampler state so the first stereo frame is phase aligned.
            let resampler = self.state[0].resampler;
            self.state[1].resampler = resampler;
        }
        self.prev_channels = self.channels;

        // VAD and LBRR flags, one set per internal channel.
        for channel in 0..self.channels {
            for flag in self.state[channel].vad_flags.iter_mut().take(n_frames) {
                *flag = range.decode_bit_logp(1);
            }
            self.state[channel].lbrr_flag = range.decode_bit_logp(1);
        }
        for channel in 0..self.channels {
            self.state[channel].lbrr_flags = [false; 3];
            if self.state[channel].lbrr_flag {
                if n_frames == 1 {
                    self.state[channel].lbrr_flags[0] = true;
                } else {
                    let table: &[u8] = if n_frames == 2 {
                        &SILK_LBRR_FLAGS_2_ICDF
                    } else {
                        &SILK_LBRR_FLAGS_3_ICDF
                    };
                    let symbol = range.decode_icdf(table, 8) as u32 + 1;
                    for (frame, flag) in self.state[channel]
                        .lbrr_flags
                        .iter_mut()
                        .enumerate()
                        .take(n_frames)
                    {
                        *flag = (symbol >> frame) & 1 != 0;
                    }
                }
            }
        }

        // Low bit-rate redundancy is decoded only to advance the range coder.
        for frame in 0..n_frames {
            for channel in 0..self.channels {
                if !self.state[channel].lbrr_flags[frame] {
                    continue;
                }
                if self.channels == 2 && channel == 0 {
                    let _ = decode_stereo_pred(range);
                    if !self.state[1].lbrr_flags[frame] {
                        let _ = range.decode_icdf(&SILK_STEREO_ONLY_CODE_MID_ICDF, 8);
                    }
                }
                let cond = if frame > 0 && self.state[channel].lbrr_flags[frame - 1] {
                    Cond::Conditionally
                } else {
                    Cond::Independently
                };
                decode_indices(&mut self.state[channel], range, frame, true, cond);
                let mut pulses = [0i16; MAX_FRAME_LENGTH];
                decode_pulses(
                    &self.state[channel].indices,
                    range,
                    &mut pulses,
                    self.state[channel].frame_length,
                );
            }
        }

        let frame_length = self.state[0].frame_length;
        let mut output =
            Vec::with_capacity(n_frames * frame_length * 48 / fs_khz * self.api_channels);
        let mut first = vec![0i16; frame_length + 2];
        let mut second = vec![0i16; frame_length + 2];

        for frame in 0..n_frames {
            let (pred, mid_only) = if self.channels == 2 {
                let pred = decode_stereo_pred(range);
                let mid_only = if !self.state[1].vad_flags[frame] {
                    range.decode_icdf(&SILK_STEREO_ONLY_CODE_MID_ICDF, 8) != 0
                } else {
                    false
                };
                (pred, mid_only)
            } else {
                ([0i32; 2], false)
            };

            let frames_before = self.state[0].n_frames_decoded;
            let cond = if frames_before == 0 {
                Cond::Independently
            } else {
                Cond::Conditionally
            };
            decode_frame(
                &mut self.state[0],
                range,
                frame,
                false,
                cond,
                &mut first[2..],
            )?;
            if self.channels == 2 {
                if mid_only {
                    second[2..2 + frame_length].fill(0);
                } else {
                    let side_cond = if frames_before == 0 {
                        Cond::Independently
                    } else if self.prev_decode_only_middle {
                        Cond::IndependentlyNoLtpScaling
                    } else {
                        Cond::Conditionally
                    };
                    decode_frame(
                        &mut self.state[1],
                        range,
                        frame,
                        false,
                        side_cond,
                        &mut second[2..],
                    )?;
                }
            }

            self.push_output(
                &mut output,
                &mut first,
                &mut second,
                pred,
                fs_khz,
                frame_length,
                stereo_to_mono,
            );
            self.state[0].n_frames_decoded += 1;
            if self.channels == 2 {
                self.state[1].n_frames_decoded += 1;
            }
            self.prev_decode_only_middle = mid_only;
        }
        Ok(output)
    }

    /// Decodes the low-bit-rate redundancy of `range` to recover the previous lost frame.
    ///
    /// This is `opus_decode(..., decode_fec: 1)` from libopus: the VAD and LBRR flags of the
    /// *current* packet are read first, then the internal LBRR frames are decoded and run
    /// through the normal SILK synthesis. The decoder state advances as if the lost frame had
    /// been decoded, so the caller can decode the current packet normally afterwards.
    ///
    /// When the packet carries no LBRR frame the reference falls back to concealment; the same
    /// happens here. The returned vector has `frame_samples` samples per channel at 48 kHz.
    pub fn decode_fec(
        &mut self,
        range: &mut RangeDecoder,
        frame_samples: usize,
        toc: &Toc,
    ) -> Result<Vec<f32>> {
        let channels = if toc.stereo { 2 } else { 1 };
        self.channels = channels;
        let fs_khz = match toc.bandwidth {
            Bandwidth::Narrow => 8,
            Bandwidth::Medium => 12,
            Bandwidth::Wide | Bandwidth::SuperWide | Bandwidth::Full => 16,
        };
        let payload_ms = frame_samples / 48;
        let n_frames = match payload_ms {
            10 | 20 => 1,
            40 => 2,
            60 => 3,
            _ => return Err(Error::Invalid("invalid SILK payload duration".into())),
        };
        let nb_subfr = if payload_ms == 10 { 2 } else { 4 };
        let increased = self.channels > self.prev_channels;
        if increased && self.channels == 2 {
            self.state[1].reset();
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
        }
        for channel in 0..self.channels {
            self.state[channel].n_frames_decoded = 0;
            self.state[channel].set_fs(fs_khz, 48_000, nb_subfr);
        }
        if increased && self.channels == 2 {
            let resampler = self.state[0].resampler;
            self.state[1].resampler = resampler;
        }
        self.prev_channels = self.channels;

        for channel in 0..self.channels {
            for flag in self.state[channel].vad_flags.iter_mut().take(n_frames) {
                *flag = range.decode_bit_logp(1);
            }
            self.state[channel].lbrr_flag = range.decode_bit_logp(1);
        }
        for channel in 0..self.channels {
            self.state[channel].lbrr_flags = [false; 3];
            if self.state[channel].lbrr_flag {
                if n_frames == 1 {
                    self.state[channel].lbrr_flags[0] = true;
                } else {
                    let table: &[u8] = if n_frames == 2 {
                        &SILK_LBRR_FLAGS_2_ICDF
                    } else {
                        &SILK_LBRR_FLAGS_3_ICDF
                    };
                    let symbol = range.decode_icdf(table, 8) as u32 + 1;
                    for (frame, flag) in self.state[channel]
                        .lbrr_flags
                        .iter_mut()
                        .enumerate()
                        .take(n_frames)
                    {
                        *flag = (symbol >> frame) & 1 != 0;
                    }
                }
            }
        }

        let mut output = Vec::new();
        for frame in 0..n_frames {
            let mut decode_only_middle = false;
            let pred = if self.channels == 2 {
                if self.state[0].lbrr_flags[frame] {
                    let pred = decode_stereo_pred(range);
                    if !self.state[1].lbrr_flags[frame] {
                        decode_only_middle =
                            range.decode_icdf(&SILK_STEREO_ONLY_CODE_MID_ICDF, 8) != 0;
                    }
                    pred
                } else {
                    self.stereo.pred_prev_q13
                }
            } else {
                [0i32; 2]
            };
            let has_side = !self.prev_decode_only_middle
                || (self.channels == 2 && self.state[1].lbrr_flags[frame]);

            let frame_length = self.state[0].frame_length;
            let mut first = vec![0i16; frame_length + 2];
            let mut second = vec![0i16; frame_length + 2];
            for channel in 0..self.channels {
                if channel == 0 || has_side {
                    let (state, buffer) = if channel == 0 {
                        (&mut self.state[0], &mut first)
                    } else {
                        (&mut self.state[1], &mut second)
                    };
                    if state.lbrr_flags[frame] {
                        let cond = if frame > 0 && state.lbrr_flags[frame - 1] {
                            Cond::Conditionally
                        } else {
                            Cond::Independently
                        };
                        decode_frame(state, range, frame, true, cond, &mut buffer[2..])?;
                    } else {
                        plc::conceal(state, &mut buffer[2..]);
                        state.loss_cnt += 1;
                        let mv_len = state.ltp_mem_length - state.frame_length;
                        if mv_len > 0 {
                            state
                                .out_buf
                                .copy_within(state.frame_length..state.ltp_mem_length, 0);
                        }
                        let local = state.frame_length;
                        state.out_buf[mv_len..mv_len + local]
                            .copy_from_slice(&buffer[2..2 + local]);
                        plc::cng(state, &mut buffer[2..], local);
                        plc::glue_frames(state, &mut buffer[2..], local);
                        state.lag_prev = state.ctrl.pitch_l[state.nb_subfr - 1];
                    }
                    state.n_frames_decoded += 1;
                } else {
                    second[2..2 + frame_length].fill(0);
                }
            }
            self.prev_decode_only_middle = decode_only_middle;
            self.push_output(
                &mut output,
                &mut first,
                &mut second,
                pred,
                fs_khz,
                frame_length,
                false,
            );
        }
        Ok(output)
    }

    /// Converts one internal-frame pair to 48 kHz PCM and appends it to `output`.
    #[allow(clippy::too_many_arguments)]
    fn push_output(
        &mut self,
        output: &mut Vec<f32>,
        first: &mut [i16],
        second: &mut [i16],
        pred: [i32; 2],
        fs_khz: usize,
        frame_length: usize,
        stereo_to_mono: bool,
    ) {
        if self.channels == 2 {
            stereo_ms_to_lr(&mut self.stereo, first, second, pred, fs_khz, frame_length);
            let out_len = frame_length * 48 / fs_khz;
            let mut left = vec![0i16; out_len];
            let mut right = vec![0i16; out_len];
            self.state[0]
                .resampler
                .process(&mut left, &first[1..1 + frame_length]);
            self.state[1]
                .resampler
                .process(&mut right, &second[1..1 + frame_length]);
            if self.api_channels == 2 {
                for (&left, &right) in left.iter().zip(&right) {
                    output.push(f32::from(left) / 32768.0);
                    output.push(f32::from(right) / 32768.0);
                }
            } else {
                for &left in &left {
                    output.push(f32::from(left) / 32768.0);
                }
            }
        } else {
            first[0] = self.stereo.s_mid[0];
            first[1] = self.stereo.s_mid[1];
            self.stereo.s_mid[0] = first[frame_length];
            self.stereo.s_mid[1] = first[frame_length + 1];
            let out_len = frame_length * 48 / fs_khz;
            let mut mono = vec![0i16; out_len];
            self.state[0]
                .resampler
                .process(&mut mono, &first[1..1 + frame_length]);
            if self.api_channels == 2 {
                let mut right = vec![0i16; out_len];
                if stereo_to_mono {
                    self.state[1]
                        .resampler
                        .process(&mut right, &first[1..1 + frame_length]);
                } else {
                    right.copy_from_slice(&mono);
                }
                for sample in 0..out_len {
                    output.push(f32::from(mono[sample]) / 32768.0);
                    output.push(f32::from(right[sample]) / 32768.0);
                }
            } else {
                for sample in mono {
                    output.push(f32::from(sample) / 32768.0);
                }
            }
        }
    }

    /// Conceals one lost SILK frame, as libopus `silk_Decode` with `FLAG_PACKET_LOST`.
    ///
    /// `samples` is the 48 kHz duration the caller wants (at least one internal 10 ms frame;
    /// shorter requests are satisfied by truncating the concealed frame, exactly as the
    /// reference does).
    pub fn conceal_frame(&mut self, samples: usize) -> Result<Vec<f32>> {
        if !(120..=960).contains(&samples) || !samples.is_multiple_of(120) {
            return Err(Error::Invalid("invalid SILK concealment size".into()));
        }
        let channels = if self.prev_channels == 0 {
            0
        } else {
            self.channels
        };
        if channels == 0 || self.state[0].fs_khz == 0 {
            return Ok(vec![0.0; samples * self.api_channels]);
        }
        let fs_khz = self.state[0].fs_khz;
        // payloadSize_ms = max(10, 1000 * audiosize / 48000), snapped to 10 or 20 ms.
        let nb_subfr = if samples >= 960 { 4 } else { 2 };
        for state in self.state.iter_mut().take(channels) {
            state.set_fs(fs_khz, 48_000, nb_subfr);
        }
        let frame_length = self.state[0].frame_length;
        let has_side = !self.prev_decode_only_middle;
        let mut output = Vec::new();
        let mut first = vec![0i16; frame_length + 2];
        let mut second = vec![0i16; frame_length + 2];
        for channel in 0..channels {
            if channel == 0 || has_side {
                let (state, buffer) = if channel == 0 {
                    (&mut self.state[0], &mut first)
                } else {
                    (&mut self.state[1], &mut second)
                };
                plc::conceal(state, &mut buffer[2..]);
                state.loss_cnt += 1;
                let mv_len = state.ltp_mem_length - state.frame_length;
                if mv_len > 0 {
                    state
                        .out_buf
                        .copy_within(state.frame_length..state.ltp_mem_length, 0);
                }
                let frame_length_local = state.frame_length;
                state.out_buf[mv_len..mv_len + frame_length_local]
                    .copy_from_slice(&buffer[2..2 + frame_length_local]);
                plc::cng(state, &mut buffer[2..], frame_length_local);
                plc::glue_frames(state, &mut buffer[2..], frame_length_local);
                state.lag_prev = state.ctrl.pitch_l[state.nb_subfr - 1];
            } else {
                second[2..2 + frame_length].fill(0);
            }
        }
        let pred = self.stereo.pred_prev_q13;
        self.push_output(
            &mut output,
            &mut first,
            &mut second,
            pred,
            fs_khz,
            frame_length,
            false,
        );
        let wanted = (samples * self.api_channels).min(output.len());
        output.truncate(wanted);
        Ok(output)
    }
}

fn decode_frame(
    state: &mut ChannelState,
    range: &mut RangeDecoder,
    frame_index: usize,
    decode_lbrr: bool,
    cond: Cond,
    out: &mut [i16],
) -> Result<()> {
    decode_indices(state, range, frame_index, decode_lbrr, cond);
    let mut pulses = [0i16; MAX_FRAME_LENGTH];
    decode_pulses(&state.indices, range, &mut pulses, state.frame_length);
    decode_parameters(state, cond);
    synth::decode_core(state, &pulses, out);
    let mv_len = state.ltp_mem_length - state.frame_length;
    if mv_len > 0 {
        state
            .out_buf
            .copy_within(state.frame_length..state.ltp_mem_length, 0);
    }
    state.out_buf[mv_len..mv_len + state.frame_length].copy_from_slice(&out[..state.frame_length]);
    plc::update(state);
    state.loss_cnt = 0;
    state.first_frame_after_reset = false;
    plc::cng(state, out, state.frame_length);
    plc::glue_frames(state, out, state.frame_length);
    state.lag_prev = state.ctrl.pitch_l[state.nb_subfr - 1];
    Ok(())
}

fn decode_indices(
    state: &mut ChannelState,
    range: &mut RangeDecoder,
    frame_index: usize,
    decode_lbrr: bool,
    cond: Cond,
) {
    let signal_type;
    if decode_lbrr || state.vad_flags[frame_index] {
        let ix = range.decode_icdf(&SILK_TYPE_OFFSET_VAD_ICDF, 8) as i32 + 2;
        signal_type = (ix >> 1) as usize;
        state.indices.quant_offset_type = (ix & 1) as usize;
    } else {
        let ix = range.decode_icdf(&SILK_TYPE_OFFSET_NO_VAD_ICDF, 8) as i32;
        signal_type = (ix >> 1) as usize;
        state.indices.quant_offset_type = (ix & 1) as usize;
    }
    state.indices.signal_type = signal_type;

    if cond == Cond::Conditionally {
        state.indices.gains[0] = range.decode_icdf(&SILK_DELTA_GAIN_ICDF, 8) as i8;
    } else {
        let msb = range.decode_icdf(&SILK_GAIN_ICDF[signal_type], 8);
        let lsb = range.decode_icdf(&SILK_UNIFORM8_ICDF, 8);
        state.indices.gains[0] = ((msb << 3) + lsb) as i8;
    }
    for subframe in 1..state.nb_subfr {
        state.indices.gains[subframe] = range.decode_icdf(&SILK_DELTA_GAIN_ICDF, 8) as i8;
    }

    let cb = state.cb;
    let base = (signal_type >> 1) * cb.n_vectors;
    state.indices.nlsf[0] = range.decode_icdf(&cb.cb1_icdf[base..base + cb.n_vectors], 8) as i8;
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    lpc::nlsf_unpack(cb, state.indices.nlsf[0] as usize, &mut ec_ix, &mut pred_q8);
    for (i, &index) in ec_ix.iter().take(cb.order).enumerate() {
        let mut ix = range.decode_icdf(&cb.ec_icdf[index as usize..], 8) as i32;
        if ix == 0 {
            ix -= range.decode_icdf(&SILK_NLSF_EXT_ICDF, 8) as i32;
        } else if ix == 2 * NLSF_QUANT_MAX_AMPLITUDE {
            ix += range.decode_icdf(&SILK_NLSF_EXT_ICDF, 8) as i32;
        }
        state.indices.nlsf[i + 1] = (ix - NLSF_QUANT_MAX_AMPLITUDE) as i8;
    }

    state.indices.nlsf_interp_q2 = if state.nb_subfr == MAX_NB_SUBFR {
        range.decode_icdf(&SILK_NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i32
    } else {
        4
    };

    if signal_type == 2 {
        let mut absolute = true;
        if cond == Cond::Conditionally && state.ec_prev_signal_type == 2 {
            let delta = range.decode_icdf(&SILK_PITCH_DELTA_ICDF, 8) as i32;
            if delta > 0 {
                state.indices.lag_index = state.ec_prev_lag_index + delta - 9;
                absolute = false;
            }
        }
        if absolute {
            let high = range.decode_icdf(&SILK_PITCH_LAG_ICDF, 8) as i32;
            let low_table: &[u8] = match state.fs_khz {
                8 => &SILK_UNIFORM4_ICDF,
                12 => &SILK_UNIFORM6_ICDF,
                _ => &SILK_UNIFORM8_ICDF,
            };
            let low = range.decode_icdf(low_table, 8) as i32;
            state.indices.lag_index = high * (state.fs_khz as i32 >> 1) + low;
        }
        state.ec_prev_lag_index = state.indices.lag_index;
        let contour_table: &[u8] = match (state.fs_khz, state.nb_subfr) {
            (8, MAX_NB_SUBFR) => &SILK_PITCH_CONTOUR_NB_ICDF,
            (8, _) => &SILK_PITCH_CONTOUR_10_MS_NB_ICDF,
            (_, MAX_NB_SUBFR) => &SILK_PITCH_CONTOUR_ICDF,
            _ => &SILK_PITCH_CONTOUR_10_MS_ICDF,
        };
        state.indices.contour_index = range.decode_icdf(contour_table, 8) as i32;
        state.indices.per_index = range.decode_icdf(&SILK_LTP_PER_INDEX_ICDF, 8);
        let ltp_table: &[u8] = match state.indices.per_index {
            0 => &SILK_LTP_GAIN_ICDF_0,
            1 => &SILK_LTP_GAIN_ICDF_1,
            _ => &SILK_LTP_GAIN_ICDF_2,
        };
        for subframe in 0..state.nb_subfr {
            state.indices.ltp_index[subframe] = range.decode_icdf(ltp_table, 8) as i8;
        }
        state.indices.ltp_scale_index = if cond == Cond::Independently {
            range.decode_icdf(&SILK_LTPSCALE_ICDF, 8) as i32
        } else {
            0
        };
    }
    state.ec_prev_signal_type = signal_type;
    state.indices.seed = range.decode_icdf(&SILK_UNIFORM4_ICDF, 8) as i32;
}

fn decode_pulses(
    indices: &Indices,
    range: &mut RangeDecoder,
    pulses: &mut [i16],
    frame_length: usize,
) {
    let rate_level = range.decode_icdf(&SILK_RATE_LEVELS_ICDF[indices.signal_type >> 1], 8);
    let mut blocks = frame_length / SHELL_CODEC_FRAME_LENGTH;
    if blocks * SHELL_CODEC_FRAME_LENGTH < frame_length {
        blocks += 1;
    }
    let mut sum_pulses = [0i32; MAX_NB_SHELL_BLOCKS];
    let mut shifts = [0i32; MAX_NB_SHELL_BLOCKS];
    let table = &SILK_PULSES_PER_BLOCK_ICDF[rate_level];
    for block in 0..blocks {
        shifts[block] = 0;
        sum_pulses[block] = range.decode_icdf(table, 8) as i32;
        while sum_pulses[block] == SILK_MAX_PULSES as i32 + 1 {
            shifts[block] += 1;
            let offset = usize::from(shifts[block] == 10);
            sum_pulses[block] = range
                .decode_icdf(&SILK_PULSES_PER_BLOCK_ICDF[N_RATE_LEVELS - 1][offset..], 8)
                as i32;
        }
    }
    pulses[..blocks * SHELL_CODEC_FRAME_LENGTH].fill(0);
    for block in 0..blocks {
        if sum_pulses[block] > 0 {
            shell_decode(
                &mut pulses[block * SHELL_CODEC_FRAME_LENGTH..][..SHELL_CODEC_FRAME_LENGTH],
                range,
                sum_pulses[block] as usize,
            );
        }
    }
    for block in 0..blocks {
        if shifts[block] > 0 {
            for sample in 0..SHELL_CODEC_FRAME_LENGTH {
                let mut value = i32::from(pulses[block * SHELL_CODEC_FRAME_LENGTH + sample]);
                for _ in 0..shifts[block] {
                    value = (value << 1) + range.decode_icdf(&SILK_LSB_ICDF, 8) as i32;
                }
                pulses[block * SHELL_CODEC_FRAME_LENGTH + sample] = value as i16;
            }
            sum_pulses[block] |= shifts[block] << 5;
        }
    }
    decode_signs(range, pulses, frame_length, indices, &sum_pulses);
}

fn shell_decode(pulses: &mut [i16], range: &mut RangeDecoder, total: usize) {
    let split = |range: &mut RangeDecoder, p: i32, table: &[u8]| -> (i16, i16) {
        if p > 0 {
            let child1 = range.decode_icdf(
                &table[SILK_SHELL_CODE_TABLE_OFFSETS[p as usize] as usize..],
                8,
            ) as i16;
            (child1, p as i16 - child1)
        } else {
            (0, 0)
        }
    };
    let mut p3 = [0i16; 2];
    let mut p2 = [0i16; 4];
    let mut p1 = [0i16; 8];
    (p3[0], p3[1]) = split(range, total as i32, &SILK_SHELL_CODE_TABLE3);
    (p2[0], p2[1]) = split(range, i32::from(p3[0]), &SILK_SHELL_CODE_TABLE2);
    (p1[0], p1[1]) = split(range, i32::from(p2[0]), &SILK_SHELL_CODE_TABLE1);
    (pulses[0], pulses[1]) = split(range, i32::from(p1[0]), &SILK_SHELL_CODE_TABLE0);
    (pulses[2], pulses[3]) = split(range, i32::from(p1[1]), &SILK_SHELL_CODE_TABLE0);
    (p1[2], p1[3]) = split(range, i32::from(p2[1]), &SILK_SHELL_CODE_TABLE1);
    (pulses[4], pulses[5]) = split(range, i32::from(p1[2]), &SILK_SHELL_CODE_TABLE0);
    (pulses[6], pulses[7]) = split(range, i32::from(p1[3]), &SILK_SHELL_CODE_TABLE0);
    (p2[2], p2[3]) = split(range, i32::from(p3[1]), &SILK_SHELL_CODE_TABLE2);
    (p1[4], p1[5]) = split(range, i32::from(p2[2]), &SILK_SHELL_CODE_TABLE1);
    (pulses[8], pulses[9]) = split(range, i32::from(p1[4]), &SILK_SHELL_CODE_TABLE0);
    (pulses[10], pulses[11]) = split(range, i32::from(p1[5]), &SILK_SHELL_CODE_TABLE0);
    (p1[6], p1[7]) = split(range, i32::from(p2[3]), &SILK_SHELL_CODE_TABLE1);
    (pulses[12], pulses[13]) = split(range, i32::from(p1[6]), &SILK_SHELL_CODE_TABLE0);
    (pulses[14], pulses[15]) = split(range, i32::from(p1[7]), &SILK_SHELL_CODE_TABLE0);
}

fn decode_signs(
    range: &mut RangeDecoder,
    pulses: &mut [i16],
    frame_length: usize,
    indices: &Indices,
    sum_pulses: &[i32],
) {
    let offset = 7 * (indices.quant_offset_type + (indices.signal_type << 1));
    let blocks = (frame_length + SHELL_CODEC_FRAME_LENGTH / 2) >> 4;
    for (block, &p) in sum_pulses.iter().take(blocks).enumerate() {
        if p <= 0 {
            continue;
        }
        let icdf = [SILK_SIGN_ICDF[offset + (p as usize & 0x1F).min(6)], 0];
        for sample in 0..SHELL_CODEC_FRAME_LENGTH {
            let index = block * SHELL_CODEC_FRAME_LENGTH + sample;
            if pulses[index] > 0 {
                let sign = range.decode_icdf(&icdf, 8);
                pulses[index] *= 2 * sign as i16 - 1;
            }
        }
    }
}

fn decode_parameters(state: &mut ChannelState, cond: Cond) {
    let conditional = cond == Cond::Conditionally;
    let mut gains = [0i32; MAX_NB_SUBFR];
    gains_dequant(
        &mut gains,
        &state.indices.gains,
        &mut state.last_gain_index,
        conditional,
        state.nb_subfr,
    );
    state.ctrl.gains_q16 = gains;

    let mut nlsf = [0i16; MAX_LPC_ORDER];
    nlsf_decode(&mut nlsf, &state.indices.nlsf, state.cb);
    let mut pred1 = [0i16; MAX_LPC_ORDER];
    nlsf_to_lpc(&mut pred1, &nlsf, state.lpc_order);
    state.ctrl.pred_coef_q12[1] = pred1;

    if state.first_frame_after_reset {
        state.indices.nlsf_interp_q2 = 4;
    }
    if state.indices.nlsf_interp_q2 < 4 {
        let mut nlsf0 = [0i16; MAX_LPC_ORDER];
        for i in 0..state.lpc_order {
            nlsf0[i] = state.prev_nlsf_q15[i]
                + ((state.indices.nlsf_interp_q2
                    * (i32::from(nlsf[i]) - i32::from(state.prev_nlsf_q15[i])))
                    >> 2) as i16;
        }
        let mut pred0 = [0i16; MAX_LPC_ORDER];
        nlsf_to_lpc(&mut pred0, &nlsf0, state.lpc_order);
        state.ctrl.pred_coef_q12[0] = pred0;
    } else {
        state.ctrl.pred_coef_q12[0] = pred1;
    }
    state.prev_nlsf_q15[..state.lpc_order].copy_from_slice(&nlsf[..state.lpc_order]);

    if state.indices.signal_type == 2 {
        decode_pitch(state);
        let per = state.indices.per_index;
        let codebook: &[[i8; 5]] = match per {
            0 => &SILK_LTP_GAIN_VQ_0,
            1 => &SILK_LTP_GAIN_VQ_1,
            _ => &SILK_LTP_GAIN_VQ_2,
        };
        for subframe in 0..state.nb_subfr {
            let entry = &codebook[state.indices.ltp_index[subframe] as usize];
            for (i, &value) in entry.iter().enumerate() {
                state.ctrl.ltp_coef_q14[subframe * LTP_ORDER + i] = i16::from(value) << 7;
            }
        }
        state.ctrl.ltp_scale_q14 =
            i32::from(SILK_LTPSCALES_TABLE_Q14[state.indices.ltp_scale_index as usize]);
    } else {
        state.ctrl.pitch_l = [0; MAX_NB_SUBFR];
        state.ctrl.ltp_coef_q14 = [0; LTP_ORDER * MAX_NB_SUBFR];
        state.indices.per_index = 0;
        state.ctrl.ltp_scale_q14 = 0;
    }
}

#[allow(clippy::needless_range_loop)]
fn decode_pitch(state: &mut ChannelState) {
    let min_lag = 2 * state.fs_khz as i32;
    let max_lag = 18 * state.fs_khz as i32;
    let lag = min_lag + state.indices.lag_index;
    if state.fs_khz == 8 {
        if state.nb_subfr == MAX_NB_SUBFR {
            for subframe in 0..MAX_NB_SUBFR {
                let delta = SILK_CB_LAGS_STAGE2[subframe][state.indices.contour_index as usize];
                state.ctrl.pitch_l[subframe] = (lag + i32::from(delta)).clamp(min_lag, max_lag);
            }
        } else {
            for subframe in 0..state.nb_subfr {
                let delta =
                    SILK_CB_LAGS_STAGE2_10_MS[subframe][state.indices.contour_index as usize];
                state.ctrl.pitch_l[subframe] = (lag + i32::from(delta)).clamp(min_lag, max_lag);
            }
        }
    } else if state.nb_subfr == MAX_NB_SUBFR {
        for subframe in 0..MAX_NB_SUBFR {
            let delta = SILK_CB_LAGS_STAGE3[subframe][state.indices.contour_index as usize];
            state.ctrl.pitch_l[subframe] = (lag + i32::from(delta)).clamp(min_lag, max_lag);
        }
    } else {
        for subframe in 0..state.nb_subfr {
            let delta = SILK_CB_LAGS_STAGE3_10_MS[subframe][state.indices.contour_index as usize];
            state.ctrl.pitch_l[subframe] = (lag + i32::from(delta)).clamp(min_lag, max_lag);
        }
    }
}

fn decode_stereo_pred(range: &mut RangeDecoder) -> [i32; 2] {
    let joint = range.decode_icdf(&SILK_STEREO_PRED_JOINT_ICDF, 8) as i32;
    let mut ix = [[0i32; 3]; 2];
    ix[0][2] = joint / 5;
    ix[1][2] = joint - 5 * ix[0][2];
    for channel in &mut ix {
        channel[0] = range.decode_icdf(&SILK_UNIFORM3_ICDF, 8) as i32;
        channel[1] = range.decode_icdf(&SILK_UNIFORM5_ICDF, 8) as i32;
    }
    let mut pred = [0i32; 2];
    for n in 0..2 {
        ix[n][0] += 3 * ix[n][2];
        let low = i32::from(SILK_STEREO_PRED_QUANT_Q13[ix[n][0] as usize]);
        let step = {
            let delta = i32::from(SILK_STEREO_PRED_QUANT_Q13[ix[n][0] as usize + 1]) - low;
            ((delta as i64 * 6554) >> 16) as i32
        };
        pred[n] = low + step * (2 * ix[n][1] + 1);
    }
    pred[0] -= pred[1];
    pred
}

fn stereo_ms_to_lr(
    state: &mut StereoState,
    x1: &mut [i16],
    x2: &mut [i16],
    pred_q13: [i32; 2],
    fs_khz: usize,
    frame_length: usize,
) {
    x1[0] = state.s_mid[0];
    x1[1] = state.s_mid[1];
    x2[0] = state.s_side[0];
    x2[1] = state.s_side[1];
    state
        .s_mid
        .copy_from_slice(&x1[frame_length..frame_length + 2]);
    state
        .s_side
        .copy_from_slice(&x2[frame_length..frame_length + 2]);

    let mut pred0 = state.pred_prev_q13[0];
    let mut pred1 = state.pred_prev_q13[1];
    let denom_q16 = 65536 / (8 * fs_khz as i32);
    let delta0 = (((pred_q13[0] - state.pred_prev_q13[0]) as i64 * denom_q16 as i64) >> 16) as i32;
    let delta1 = (((pred_q13[1] - state.pred_prev_q13[1]) as i64 * denom_q16 as i64) >> 16) as i32;
    let interp = 8 * fs_khz;
    for n in 0..interp {
        pred0 += delta0;
        pred1 += delta1;
        x2[n + 1] = stereo_sample(x1, x2, n, pred0, pred1);
    }
    pred0 = pred_q13[0];
    pred1 = pred_q13[1];
    for n in interp..frame_length {
        x2[n + 1] = stereo_sample(x1, x2, n, pred0, pred1);
    }
    state.pred_prev_q13 = pred_q13;

    for n in 0..frame_length {
        let sum = i32::from(x1[n + 1]) + i32::from(x2[n + 1]);
        let diff = i32::from(x1[n + 1]) - i32::from(x2[n + 1]);
        x1[n + 1] = sum.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        x2[n + 1] = diff.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    }
}

fn stereo_sample(x1: &[i16], x2: &[i16], n: usize, pred0: i32, pred1: i32) -> i16 {
    let sum = (i32::from(x1[n]) + i32::from(x1[n + 2]) + (i32::from(x1[n + 1]) << 1)) << 9;
    let mut value = (i32::from(x2[n + 1]) << 8) + ((sum as i64 * pred0 as i64) >> 16) as i32;
    value += ((i32::from(x1[n + 1]) as i64 * 2048 * pred1 as i64) >> 16) as i32;
    let rounded = ((value >> 7) + 1) >> 1;
    rounded.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}
