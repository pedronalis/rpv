#![allow(
    clippy::approx_constant,
    clippy::excessive_precision,
    clippy::precedence,
    clippy::too_many_arguments
)]

//! CELT synthesis for the 48 kHz Opus mode.
//!
//! This module turns one CELT frame into float samples. It owns the state that survives
//! between frames: the overlap memory of the inverse MDCT, the post-filter pitch and gain,
//! the de-emphasis memory, and the band-energy prediction. Frames of a packet are decoded in
//! sequence, and the caller (the Opus packet decoder) is responsible for pre-skip, gain and
//! channel mapping.

pub mod allocation;
pub mod bands;
pub mod energy;
mod fft;
mod plc;
pub mod pvq;
mod tables;

use crate::packet::{Bandwidth, Toc};
use crate::range::RangeDecoder;
use fft::Imdct;
use rpv_core::{Error, Result};
use tables::{
    BITRES, COMBFILTER_MINPERIOD, DECODE_BUFFER_SIZE, EBANDS, NB_EBANDS, OVERLAP, PREEMPH,
    SHORT_MDCT_SIZE, SPREAD_ICDF, TAPSET_ICDF, TF_SELECT, TRIM_ICDF,
};

/// Samples of overlap and de-emphasis memory, in the same layout as the reference decoder.
const MEMORY: usize = DECODE_BUFFER_SIZE + OVERLAP;

/// A CELT decoder for one decoded stream (one or two channels).
/// Audio history only; transform plans and overwritten scratch stay in place.
#[derive(Clone)]
pub(crate) struct Checkpoint {
    channels: usize,
    start: usize,
    end: usize,
    rng: u32,
    postfilter_period: i32,
    postfilter_period_old: i32,
    postfilter_gain: f32,
    postfilter_gain_old: f32,
    postfilter_tapset: usize,
    postfilter_tapset_old: usize,
    preemph_mem: [f32; 2],
    old_band_e: [f32; 2 * NB_EBANDS],
    old_log_e: [f32; 2 * NB_EBANDS],
    old_log_e2: [f32; 2 * NB_EBANDS],
    background_log_e: [f32; 2 * NB_EBANDS],
    decode_mem: [Vec<f32>; 2],
    loss_duration: usize,
    skip_plc: bool,
    last_pitch_index: usize,
    plc_lpc: [[f32; plc::CELT_LPC_ORDER]; 2],
    prefilter_and_fold: bool,
}

pub struct CeltDecoder {
    channels: usize,
    start: usize,
    end: usize,
    window: [f32; OVERLAP],
    imdct: Imdct,
    rng: u32,
    postfilter_period: i32,
    postfilter_period_old: i32,
    postfilter_gain: f32,
    postfilter_gain_old: f32,
    postfilter_tapset: usize,
    postfilter_tapset_old: usize,
    preemph_mem: [f32; 2],
    old_band_e: [f32; 2 * NB_EBANDS],
    old_log_e: [f32; 2 * NB_EBANDS],
    old_log_e2: [f32; 2 * NB_EBANDS],
    background_log_e: [f32; 2 * NB_EBANDS],
    decode_mem: [Vec<f32>; 2],
    /// Samples of loss, in 2.5 ms units, as the reference `loss_duration`.
    loss_duration: usize,
    /// Set after a noise-based concealment; the pitch search waits for two good packets.
    skip_plc: bool,
    /// Last pitch period found by the concealment pitch search.
    last_pitch_index: usize,
    /// LPC filter coefficients of the last concealment analysis, one per channel.
    plc_lpc: [[f32; plc::CELT_LPC_ORDER]; 2],
    /// A concealed frame still needs the TDAC pre-filter before the next synthesis.
    prefilter_and_fold: bool,
}

impl CeltDecoder {
    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            channels: self.channels,
            start: self.start,
            end: self.end,
            rng: self.rng,
            postfilter_period: self.postfilter_period,
            postfilter_period_old: self.postfilter_period_old,
            postfilter_gain: self.postfilter_gain,
            postfilter_gain_old: self.postfilter_gain_old,
            postfilter_tapset: self.postfilter_tapset,
            postfilter_tapset_old: self.postfilter_tapset_old,
            preemph_mem: self.preemph_mem,
            old_band_e: self.old_band_e,
            old_log_e: self.old_log_e,
            old_log_e2: self.old_log_e2,
            background_log_e: self.background_log_e,
            decode_mem: self.decode_mem.clone(),
            loss_duration: self.loss_duration,
            skip_plc: self.skip_plc,
            last_pitch_index: self.last_pitch_index,
            plc_lpc: self.plc_lpc,
            prefilter_and_fold: self.prefilter_and_fold,
        }
    }
    pub(crate) fn restore(&mut self, state: Checkpoint) {
        self.channels = state.channels;
        self.start = state.start;
        self.end = state.end;
        self.rng = state.rng;
        self.postfilter_period = state.postfilter_period;
        self.postfilter_period_old = state.postfilter_period_old;
        self.postfilter_gain = state.postfilter_gain;
        self.postfilter_gain_old = state.postfilter_gain_old;
        self.postfilter_tapset = state.postfilter_tapset;
        self.postfilter_tapset_old = state.postfilter_tapset_old;
        self.preemph_mem = state.preemph_mem;
        self.old_band_e = state.old_band_e;
        self.old_log_e = state.old_log_e;
        self.old_log_e2 = state.old_log_e2;
        self.background_log_e = state.background_log_e;
        self.decode_mem = state.decode_mem;
        self.loss_duration = state.loss_duration;
        self.skip_plc = state.skip_plc;
        self.last_pitch_index = state.last_pitch_index;
        self.plc_lpc = state.plc_lpc;
        self.prefilter_and_fold = state.prefilter_and_fold;
    }

    pub fn new(channels: usize) -> Self {
        assert!(channels == 1 || channels == 2);
        let mut window = [0.0f32; OVERLAP];
        for (index, value) in window.iter_mut().enumerate() {
            let phase = 0.5 * std::f32::consts::PI * (index as f32 + 0.5) / OVERLAP as f32;
            let shaped = 0.5 * std::f32::consts::PI * phase.sin() * phase.sin();
            *value = shaped.sin();
        }
        let mut decoder = Self {
            channels,
            start: 0,
            end: NB_EBANDS,
            window,
            imdct: Imdct::new(),
            rng: 0,
            postfilter_period: 0,
            postfilter_period_old: 0,
            postfilter_gain: 0.0,
            postfilter_gain_old: 0.0,
            postfilter_tapset: 0,
            postfilter_tapset_old: 0,
            preemph_mem: [0.0; 2],
            old_band_e: [0.0; 2 * NB_EBANDS],
            old_log_e: [-28.0; 2 * NB_EBANDS],
            old_log_e2: [-28.0; 2 * NB_EBANDS],
            background_log_e: [0.0; 2 * NB_EBANDS],
            decode_mem: [vec![0.0; MEMORY], vec![0.0; MEMORY]],
            loss_duration: 0,
            skip_plc: false,
            last_pitch_index: 0,
            plc_lpc: [[0.0; plc::CELT_LPC_ORDER]; 2],
            prefilter_and_fold: false,
        };
        decoder.reset();
        decoder
    }

    /// Clears all inter-frame state, as after a seek or a stream restart.
    pub fn reset(&mut self) {
        self.rng = 0;
        self.postfilter_period = 0;
        self.postfilter_period_old = 0;
        self.postfilter_gain = 0.0;
        self.postfilter_gain_old = 0.0;
        self.postfilter_tapset = 0;
        self.postfilter_tapset_old = 0;
        self.preemph_mem = [0.0; 2];
        self.old_band_e = [0.0; 2 * NB_EBANDS];
        self.old_log_e = [-28.0; 2 * NB_EBANDS];
        self.old_log_e2 = [-28.0; 2 * NB_EBANDS];
        self.background_log_e = [0.0; 2 * NB_EBANDS];
        for memory in &mut self.decode_mem {
            memory.fill(0.0);
        }
        self.loss_duration = 0;
        self.skip_plc = false;
        self.last_pitch_index = 0;
        self.plc_lpc = [[0.0; plc::CELT_LPC_ORDER]; 2];
        self.prefilter_and_fold = false;
    }

    /// Conceals one lost frame of `frame_samples` (2.5, 5, 10 or 20 ms) and returns
    /// interleaved floats, like [`Self::decode_frame`].
    pub fn conceal_frame(&mut self, frame_samples: usize) -> Result<Vec<f32>> {
        if !matches!(frame_samples, 120 | 240 | 480 | 960) {
            return Err(Error::Invalid("invalid CELT frame size".into()));
        }
        Ok(plc::conceal(self, frame_samples))
    }

    /// Consecutive samples lost, in 2.5 ms units (the reference `loss_duration`).
    pub fn loss_duration(&self) -> usize {
        self.loss_duration
    }

    /// Selects the first band synthesized, as the hybrid mode does (band 17).
    pub fn set_start_band(&mut self, start: usize) {
        self.start = start.min(NB_EBANDS);
    }

    /// Selects the last band synthesized, from the packet bandwidth.
    pub fn set_end_band(&mut self, end: usize) {
        self.end = end.min(NB_EBANDS);
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Final range state of the last decoded frame, for the conformance tests.
    pub fn range(&self) -> u32 {
        self.rng
    }

    /// Decodes one CELT frame and returns `samples * channels` interleaved floats.
    pub fn decode_frame(&mut self, data: &[u8], toc: &Toc) -> Result<Vec<f32>> {
        let mut decoder = RangeDecoder::new(data);
        self.decode_frame_with_range(&mut decoder, toc, 0)
    }

    /// Decodes one CELT frame continuing the range decoder of the caller.
    ///
    /// In hybrid mode SILK consumes the first part of the frame and CELT starts at band 17
    /// with the same coder state; `start` selects that first coded band.
    pub fn decode_frame_with_range(
        &mut self,
        decoder: &mut RangeDecoder,
        toc: &Toc,
        start: usize,
    ) -> Result<Vec<f32>> {
        if !(120..=960).contains(&toc.samples) || !toc.samples.is_multiple_of(120) {
            return Err(Error::Invalid("invalid CELT frame size".into()));
        }
        if toc.bandwidth == Bandwidth::Medium {
            return Err(Error::Invalid("medium band is not a CELT mode".into()));
        }
        let lm = match toc.samples {
            120 => 0usize,
            240 => 1,
            480 => 2,
            960 => 3,
            _ => unreachable!(),
        };
        let stream_channels = if toc.stereo { 2 } else { 1 };
        let output_channels = self.channels;
        let frame_size = toc.samples;
        self.start = start;
        self.end = match toc.bandwidth {
            Bandwidth::Narrow => 13,
            Bandwidth::Wide => 17,
            Bandwidth::SuperWide => 19,
            _ => 21,
        };
        if decoder.storage() <= 1 {
            // A DTX packet carries no frame data. Emitting silence keeps the timeline and the
            // overlap memory intact without pretending to reconstruct a lost packet.
            return Ok(vec![0.0; frame_size * output_channels]);
        }
        // Two consecutive good packets are needed before the pitch-based concealment is
        // trusted again.
        if self.loss_duration == 0 {
            self.skip_plc = false;
        }
        for channel in 0..output_channels {
            let memory = &mut self.decode_mem[channel];
            // The reference moves the overlap tail as well; the TDAC pre-filter of a frame
            // that follows a concealment reads that region before the MDCT overwrites it.
            memory.copy_within(frame_size..frame_size + MEMORY - frame_size, 0);
        }
        let total_bits = (decoder.storage() as i32) * 8;
        let mut tell = decoder.tell() as i32;
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            decoder.decode_bit_logp(15)
        } else {
            false
        };
        if silence {
            decoder.force_tell(total_bits as u32);
            tell = total_bits;
        }

        let mut postfilter_pitch = 0i32;
        let mut postfilter_gain = 0.0f32;
        let mut postfilter_tapset = 0usize;
        if self.start == 0 && tell + 16 <= total_bits && decoder.decode_bit_logp(1) {
            let octave = decoder.decode_uint(6);
            postfilter_pitch =
                ((16i32 << octave) + decoder.decode_bits(4 + octave) as i32 - 1).max(0);
            let gain = decoder.decode_bits(3) as i32;
            if decoder.tell() as i32 + 2 <= total_bits {
                postfilter_tapset = decoder.decode_icdf(&TAPSET_ICDF, 2);
            }
            postfilter_gain = 0.09375 * (gain + 1) as f32;
            tell = decoder.tell() as i32;
        }
        let transient = if lm > 0 && tell + 3 <= total_bits {
            decoder.decode_bit_logp(3)
        } else {
            false
        };
        tell = decoder.tell() as i32;
        let intra = if tell + 3 <= total_bits {
            decoder.decode_bit_logp(3)
        } else {
            false
        };
        if stream_channels == 1 {
            for band in 0..NB_EBANDS {
                self.old_band_e[band] =
                    self.old_band_e[band].max(self.old_band_e[NB_EBANDS + band]);
            }
        }
        // Coming out of a concealment the energy prediction can be far off the real signal.
        // The reference clamps it against the last two frames before decoding, so a loud
        // frame does not produce the "energy bounce" that the concealment was hiding.
        if !intra && self.loss_duration != 0 {
            let missing = (self.loss_duration >> lm).min(10) as f32;
            let safety = match lm {
                0 => 1.5f32,
                1 => 0.5f32,
                _ => 0.0f32,
            };
            for channel in 0..2 {
                for band in self.start..self.end {
                    let index = channel * NB_EBANDS + band;
                    let e0 = self.old_band_e[index];
                    let e1 = self.old_log_e[index];
                    let e2 = self.old_log_e2[index];
                    if e0 < e1.max(e2) {
                        let slope = (e1 - e0).max(0.5 * (e2 - e0));
                        let drop = ((1.0 + missing) * slope).max(0.0);
                        self.old_band_e[index] = (e0 - drop).max(-20.0);
                    } else {
                        self.old_band_e[index] = e0.min(e1).min(e2);
                    }
                    self.old_band_e[index] -= safety;
                }
            }
        }
        energy::unquant_coarse(
            decoder,
            &mut self.old_band_e,
            self.start,
            self.end,
            intra,
            stream_channels,
            lm,
        );
        let mut tf_res = vec![0i32; NB_EBANDS];
        tf_decode(decoder, self.start, self.end, transient, lm, &mut tf_res);
        tell = decoder.tell() as i32;
        let spread = if tell + 4 <= total_bits {
            decoder.decode_icdf(&SPREAD_ICDF, 5) as i32
        } else {
            2
        };
        let mut cap = vec![0i32; NB_EBANDS];
        allocation::init_caps(&mut cap, lm, stream_channels);
        let mut offsets = vec![0i32; NB_EBANDS];
        let mut dynalloc_logp = 6i32;
        let mut fraction_budget = total_bits << BITRES;
        let mut fraction_tell = decoder.tell_frac() as i32;
        for band in self.start..self.end {
            let width = (stream_channels as i32)
                * ((EBANDS[band + 1] - EBANDS[band]) as i32)
                * (1i32 << lm);
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut loop_logp = dynalloc_logp;
            let mut boost = 0i32;
            while fraction_tell + (loop_logp << BITRES) < fraction_budget && boost < cap[band] {
                let flag = decoder.decode_bit_logp(loop_logp as u32);
                fraction_tell = decoder.tell_frac() as i32;
                if !flag {
                    break;
                }
                boost += quanta;
                fraction_budget -= quanta;
                loop_logp = 1;
            }
            offsets[band] = boost;
            if boost > 0 {
                dynalloc_logp = (dynalloc_logp - 1).max(2);
            }
        }
        let alloc_trim = if fraction_tell + (6 << BITRES) <= fraction_budget {
            decoder.decode_icdf(&TRIM_ICDF, 7) as i32
        } else {
            5
        };
        let mut bits = (total_bits << BITRES) - decoder.tell_frac() as i32 - 1;
        let anti_rsv = if transient && lm >= 2 && bits >= (lm as i32 + 2) << BITRES {
            1 << BITRES
        } else {
            0
        };
        bits -= anti_rsv;
        let allocation = allocation::compute(
            decoder,
            self.start,
            self.end,
            &offsets,
            &cap,
            alloc_trim,
            bits,
            stream_channels,
            lm,
        );
        energy::unquant_fine(
            decoder,
            &mut self.old_band_e,
            &allocation.fine_quant,
            self.start,
            self.end,
            stream_channels,
        );
        let mut masks = vec![0u8; 2 * NB_EBANDS];
        let mut x = vec![0.0f32; frame_size];
        let mut y = if stream_channels == 2 {
            Some(vec![0.0f32; frame_size])
        } else {
            None
        };
        bands::quant_all_bands(
            decoder,
            self.start,
            self.end,
            &mut x,
            y.as_deref_mut(),
            &mut masks,
            &allocation.pulses,
            transient,
            spread,
            allocation.dual_stereo,
            allocation.intensity,
            &tf_res,
            (total_bits << BITRES) - anti_rsv,
            allocation.balance,
            lm,
            allocation.coded_bands,
            &mut self.rng,
        );
        let anti_collapse_on = if anti_rsv > 0 {
            decoder.decode_bits(1) != 0
        } else {
            false
        };
        let bits_left = total_bits - decoder.tell() as i32;
        energy::unquant_final(
            decoder,
            &mut self.old_band_e,
            &allocation.fine_quant,
            &allocation.fine_priority,
            bits_left,
            self.start,
            self.end,
            stream_channels,
        );
        let mut spectrum = vec![0.0f32; frame_size * stream_channels];
        spectrum[..frame_size].copy_from_slice(&x);
        if let Some(y) = y {
            spectrum[frame_size..].copy_from_slice(&y);
        }
        if anti_collapse_on {
            bands::anti_collapse(
                &mut spectrum,
                &masks,
                lm,
                stream_channels,
                frame_size,
                self.start,
                self.end,
                &self.old_band_e,
                &self.old_log_e,
                &self.old_log_e2,
                &allocation.pulses,
                self.rng,
            );
        }
        if silence {
            self.old_band_e.fill(-28.0);
        }
        if self.prefilter_and_fold {
            plc::prefilter_and_fold(self, frame_size);
        }
        let output = self.synthesis(
            &spectrum,
            stream_channels,
            transient,
            lm,
            silence,
            postfilter_pitch,
            postfilter_gain,
            postfilter_tapset,
            true,
        );
        if stream_channels == 1 {
            let mut mono = [0.0f32; NB_EBANDS];
            mono.copy_from_slice(&self.old_band_e[..NB_EBANDS]);
            self.old_band_e[NB_EBANDS..].copy_from_slice(&mono);
        }
        if !transient {
            self.old_log_e2.copy_from_slice(&self.old_log_e);
            self.old_log_e.copy_from_slice(&self.old_band_e);
        } else {
            for index in 0..2 * NB_EBANDS {
                self.old_log_e[index] = self.old_log_e[index].min(self.old_band_e[index]);
            }
        }
        let increase = (self.loss_duration + (1 << lm)).min(160) as f32 * 0.001;
        for index in 0..2 * NB_EBANDS {
            self.background_log_e[index] =
                (self.background_log_e[index] + increase).min(self.old_band_e[index]);
        }
        for channel in 0..2 {
            for band in 0..self.start {
                self.old_band_e[channel * NB_EBANDS + band] = 0.0;
                self.old_log_e[channel * NB_EBANDS + band] = -28.0;
                self.old_log_e2[channel * NB_EBANDS + band] = -28.0;
            }
            for band in self.end..NB_EBANDS {
                self.old_band_e[channel * NB_EBANDS + band] = 0.0;
                self.old_log_e[channel * NB_EBANDS + band] = -28.0;
                self.old_log_e2[channel * NB_EBANDS + band] = -28.0;
            }
        }
        self.rng = decoder.range();
        self.loss_duration = 0;
        self.prefilter_and_fold = false;
        if decoder.error() {
            return Err(Error::Invalid("CELT range decoder overflow".into()));
        }
        Ok(output)
    }

    #[allow(clippy::too_many_arguments)]
    fn synthesis(
        &mut self,
        spectrum: &[f32],
        stream_channels: usize,
        transient: bool,
        lm: usize,
        silence: bool,
        postfilter_pitch: i32,
        postfilter_gain: f32,
        postfilter_tapset: usize,
        apply_comb: bool,
    ) -> Vec<f32> {
        let frame_size = SHORT_MDCT_SIZE << lm;
        let m = 1usize << lm;
        let (blocks, block_size, shift) = if transient {
            (m, SHORT_MDCT_SIZE, tables::MAX_LM)
        } else {
            (1usize, frame_size, tables::MAX_LM - lm)
        };
        let mut freq = vec![0.0f32; frame_size];
        let mut freq2 = vec![0.0f32; frame_size];
        let mut output = vec![0.0f32; frame_size * self.channels];
        let out_start = DECODE_BUFFER_SIZE - frame_size;
        if self.channels == 2 && stream_channels == 1 {
            bands::denormalise(
                &spectrum[..frame_size],
                &mut freq,
                &self.old_band_e,
                self.start,
                self.end,
                m,
                silence,
            );
            freq2.copy_from_slice(&freq);
            for block in 0..blocks {
                self.imdct.backward(
                    shift,
                    &freq[block..],
                    blocks,
                    &mut self.decode_mem[0],
                    out_start + block_size * block,
                    &self.window,
                    OVERLAP,
                );
            }
            for block in 0..blocks {
                self.imdct.backward(
                    shift,
                    &freq2[block..],
                    blocks,
                    &mut self.decode_mem[1],
                    out_start + block_size * block,
                    &self.window,
                    OVERLAP,
                );
            }
        } else if self.channels == 1 && stream_channels == 2 {
            bands::denormalise(
                &spectrum[..frame_size],
                &mut freq,
                &self.old_band_e,
                self.start,
                self.end,
                m,
                silence,
            );
            bands::denormalise(
                &spectrum[frame_size..],
                &mut freq2,
                &self.old_band_e[NB_EBANDS..],
                self.start,
                self.end,
                m,
                silence,
            );
            for index in 0..frame_size {
                freq[index] = 0.5 * (freq[index] + freq2[index]);
            }
            for block in 0..blocks {
                self.imdct.backward(
                    shift,
                    &freq[block..],
                    blocks,
                    &mut self.decode_mem[0],
                    out_start + block_size * block,
                    &self.window,
                    OVERLAP,
                );
            }
        } else {
            for channel in 0..self.channels {
                bands::denormalise(
                    &spectrum[channel * frame_size..(channel + 1) * frame_size],
                    &mut freq,
                    &self.old_band_e[channel * NB_EBANDS..],
                    self.start,
                    self.end,
                    m,
                    silence,
                );
                for block in 0..blocks {
                    self.imdct.backward(
                        shift,
                        &freq[block..],
                        blocks,
                        &mut self.decode_mem[channel],
                        out_start + block_size * block,
                        &self.window,
                        OVERLAP,
                    );
                }
            }
        }
        for channel in 0..self.channels {
            let memory = &mut self.decode_mem[channel];
            if !apply_comb {
                continue;
            }
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MINPERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MINPERIOD);
            comb_filter(
                memory,
                out_start,
                SHORT_MDCT_SIZE,
                self.postfilter_period_old,
                self.postfilter_period,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
                &self.window,
                OVERLAP,
            );
            if lm != 0 {
                comb_filter(
                    memory,
                    out_start + SHORT_MDCT_SIZE,
                    frame_size - SHORT_MDCT_SIZE,
                    self.postfilter_period,
                    postfilter_pitch,
                    self.postfilter_gain,
                    postfilter_gain,
                    self.postfilter_tapset,
                    postfilter_tapset,
                    &self.window,
                    OVERLAP,
                );
            }
        }
        if apply_comb {
            self.postfilter_period_old = self.postfilter_period;
            self.postfilter_gain_old = self.postfilter_gain;
            self.postfilter_tapset_old = self.postfilter_tapset;
            self.postfilter_period = postfilter_pitch;
            self.postfilter_gain = postfilter_gain;
            self.postfilter_tapset = postfilter_tapset;
            if lm != 0 {
                self.postfilter_period_old = self.postfilter_period;
                self.postfilter_gain_old = self.postfilter_gain;
                self.postfilter_tapset_old = self.postfilter_tapset;
            }
        }
        let coefficient = PREEMPH;
        for channel in 0..self.channels {
            let mut memory = self.preemph_mem[channel];
            for index in 0..frame_size {
                let value = self.decode_mem[channel][out_start + index] + 1e-30 + memory;
                memory = coefficient * value;
                output[index * self.channels + channel] = value / 32768.0;
            }
            self.preemph_mem[channel] = memory;
        }
        output
    }

    /// Runs the de-emphasis filter over the last `frame_size` samples of `decode_mem`.
    ///
    /// The reference decoder uses this for a pitch-concealed frame, which is written straight
    /// into the signal buffer without the MDCT and the post-filter.
    fn deemphasis(&mut self, frame_size: usize) -> Vec<f32> {
        let out_start = DECODE_BUFFER_SIZE - frame_size;
        let mut output = vec![0.0f32; frame_size * self.channels];
        let coefficient = PREEMPH;
        for channel in 0..self.channels {
            let mut memory = self.preemph_mem[channel];
            for index in 0..frame_size {
                let value = self.decode_mem[channel][out_start + index] + 1e-30 + memory;
                memory = coefficient * value;
                output[index * self.channels + channel] = value / 32768.0;
            }
            self.preemph_mem[channel] = memory;
        }
        output
    }
}

fn tf_decode(
    decoder: &mut RangeDecoder<'_>,
    start: usize,
    end: usize,
    transient: bool,
    lm: usize,
    tf_res: &mut [i32],
) {
    let budget = decoder.storage() * 8;
    let mut tell = decoder.tell();
    let mut logp = if transient { 2 } else { 4 };
    let select_reserved = lm > 0 && tell + logp < budget;
    let budget = budget - u32::from(select_reserved);
    let mut changed = 0i32;
    let mut current = 0i32;
    for value in tf_res.iter_mut().take(end).skip(start) {
        if tell + logp <= budget {
            current ^= i32::from(decoder.decode_bit_logp(logp));
            tell = decoder.tell();
            changed |= current;
        }
        *value = current;
        logp = if transient { 4 } else { 5 };
    }
    let mut select = 0usize;
    let offset = usize::from(transient) * 4;
    if select_reserved
        && TF_SELECT[lm][offset + changed as usize] != TF_SELECT[lm][offset + 2 + changed as usize]
    {
        select = usize::from(decoder.decode_bit_logp(1));
    }
    for value in tf_res.iter_mut().take(end).skip(start) {
        *value = TF_SELECT[lm][offset + 2 * select + *value as usize] as i32;
    }
}

const COMB_GAINS: [[f32; 3]; 3] = [
    [0.3066406250, 0.2170410156, 0.1296386719],
    [0.4638671875, 0.2680664062, 0.0],
    [0.7998046875, 0.1000976562, 0.0],
];

#[allow(clippy::too_many_arguments)]
fn comb_filter(
    buffer: &mut [f32],
    start: usize,
    length: usize,
    period0: i32,
    period1: i32,
    gain0: f32,
    gain1: f32,
    tapset0: usize,
    tapset1: usize,
    window: &[f32; OVERLAP],
    overlap: usize,
) {
    let period0 = period0.max(COMBFILTER_MINPERIOD) as usize;
    let period1 = period1.max(COMBFILTER_MINPERIOD) as usize;
    if gain0 == 0.0 && gain1 == 0.0 {
        return;
    }
    let g00 = gain0 * COMB_GAINS[tapset0][0];
    let g01 = gain0 * COMB_GAINS[tapset0][1];
    let g02 = gain0 * COMB_GAINS[tapset0][2];
    let g10 = gain1 * COMB_GAINS[tapset1][0];
    let g11 = gain1 * COMB_GAINS[tapset1][1];
    let g12 = gain1 * COMB_GAINS[tapset1][2];
    let mut x1 = buffer[start - period1 + 1];
    let mut x2 = buffer[start - period1];
    let mut x3 = buffer[start - period1 - 1];
    let mut x4 = buffer[start - period1 - 2];
    let overlap = if gain0 == gain1 && period0 == period1 && tapset0 == tapset1 {
        0
    } else {
        overlap
    };
    for index in 0..overlap {
        let x0 = buffer[start + index - period1 + 2];
        let blend = window[index] * window[index];
        let value = buffer[start + index]
            + (1.0 - blend) * g00 * buffer[start + index - period0]
            + (1.0 - blend)
                * g01
                * (buffer[start + index - period0 + 1] + buffer[start + index - period0 - 1])
            + (1.0 - blend)
                * g02
                * (buffer[start + index - period0 + 2] + buffer[start + index - period0 - 2])
            + blend * g10 * x2
            + blend * g11 * (x1 + x3)
            + blend * g12 * (x0 + x4);
        buffer[start + index] = value;
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
    if gain1 == 0.0 {
        return;
    }
    let mut x4 = buffer[start + overlap - period1 - 2];
    let mut x3 = buffer[start + overlap - period1 - 1];
    let mut x2 = buffer[start + overlap - period1];
    let mut x1 = buffer[start + overlap - period1 + 1];
    for index in overlap..length {
        let x0 = buffer[start + index - period1 + 2];
        let value = buffer[start + index] + g10 * x2 + g11 * (x1 + x3) + g12 * (x0 + x4);
        buffer[start + index] = value;
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
}
