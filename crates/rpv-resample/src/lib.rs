//! Streaming sample-rate conversion and channel remixing for the player, in `f32`.
//!
//! # Resampler
//!
//! [`Resampler`] converts any pair of integer sample rates from [`MIN_RATE`] (8 kHz) to
//! [`MAX_RATE`] (384 kHz), including 44.1 kHz to 48 kHz and the reverse. It is a polyphase
//! windowed-sinc interpolator:
//!
//! * Kaiser window with 120 dB stop-band attenuation (`beta = 0.1102 * (120 - 8.7)`);
//! * pass-band edge at 0.92 of the lower Nyquist frequency;
//! * stop-band edge at the first image (upsampling) or the output Nyquist (downsampling);
//! * tap count from the Kaiser transition-width estimate, rounded up to a multiple of eight,
//!   between 64 and 1536 taps. 44.1 -> 48 uses 104 taps, 48 -> 44.1 uses 216;
//! * 2048 fractional phases plus linear interpolation, each phase normalized to unity DC gain.
//!
//! The 1536-tap cap only matters for very large downsampling ratios (for example 384 kHz to
//! 8 kHz): the stop-band edge stays at the output Nyquist, so aliasing is still held below the
//! 120 dB target, while the pass-band edge moves below 0.92 of the lower Nyquist. Documented and
//! measured, rather than silently degrading the stop band.
//!
//! The same kernel runs for equal rates too; keeping one path means a rate-scale change never
//! switches algorithms and never clicks. A 1:1 conversion therefore has the same 0.92-Nyquist
//! pass band as any other pair.
//!
//! The kernel is symmetric, so the interpolation has no phase distortion. Streaming needs
//! `radius = taps / 2` frames of lookahead; that is the constant algorithmic delay reported by
//! [`Resampler::group_delay_seconds`]. 44.1 -> 48 delays by 52 input frames (1.179 ms) and
//! 48 -> 44.1 by 108 input frames (2.250 ms). Output sample `n` represents media time
//! `n / output_rate`; the delay is processing latency, not a timestamp shift.
//!
//! [`Resampler::set_rate_scale`] changes the output rate by a small continuous factor without
//! resetting the fractional position, so a clock can correct drift without a discontinuity.
//! The scale is clamped to [`MIN_RATE_SCALE`]..=[`MAX_RATE_SCALE`]; this is drift correction,
//! not a general pitch shift.
//!
//! At the nominal scale the position is kept as exact rational arithmetic (`n * in / out`), so
//! hours of continuous conversion never drift; [`Resampler::reset`] returns to a fresh stream
//! without redesigning the filter table.
//!
//! Samples are interleaved `f32` frames. [`Resampler::process`] buffers its input, appends all
//! complete output frames to the caller's vector, and returns how many frames it appended.
//! [`Resampler::finish`] zero-pads the filter tail and emits the remaining frames; call it once
//! at end of stream.
//!
//! # Channel remix
//!
//! [`Remix`] downmixes 5.1 and 7.1 to stereo with the ITU/FFmpeg coefficients (front left/right
//! at unity, center and surrounds at `1/sqrt(2)`, LFE dropped) and upmixes stereo to 5.1/7.1 by
//! copying the two channels into front left/right and leaving the rest silent. Channel order is
//! the WAVE/FFmpeg order: FL, FR, FC, LFE, BL, BR, SL, SR. No normalization is applied, matching
//! FFmpeg's float path; a full-scale correlated 5.1 mix can therefore exceed unity, and the
//! caller is responsible for any headroom it wants.
//!
//! # Measured quality
//!
//! The integration tests print the measured numbers. On this machine, 44.1 -> 48 measured a
//! pass-band deviation of 0.0001 dB up to 20 kHz, image rejection of 125 dB or better, THD+N of
//! -139 dB for a 1 kHz tone, and a difference of -87.4 dB against
//! `ffmpeg -af aresample=resampler=soxr:precision=28`. Stereo 44.1 -> 48 runs at about 245x
//! real time in release on one core.

#![forbid(unsafe_code)]

use rpv_core::{Error, Result};
use std::sync::Arc;

mod kernel;
pub mod remix;
pub mod wsola;

pub use remix::{Layout, MAX_CHANNEL_MASK, Remix, default_channel_mask};
pub use wsola::{MAX_TEMPO, MIN_TEMPO, Wsola};

use kernel::{Kernel, MAX_TAPS, STOPBAND_DB};

/// Lowest supported sample rate, in Hz.
pub const MIN_RATE: u32 = 8_000;
/// Highest supported sample rate, in Hz.
pub const MAX_RATE: u32 = 384_000;
/// Lowest accepted rate scale: output rate may be reduced by 2%.
pub const MIN_RATE_SCALE: f64 = 0.98;
/// Highest accepted rate scale: output rate may be raised by 2%.
pub const MAX_RATE_SCALE: f64 = 1.02;
/// Largest supported channel count.
pub const MAX_CHANNELS: usize = 32;

/// A streaming, interleaved `f32` sample-rate converter.
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    channels: usize,
    kernel: Arc<Kernel>,
    history: Vec<Vec<f32>>,
    /// Absolute input frame index of `history[channel][0]`; negative for the initial silence.
    base: i64,
    /// Whole input frame of the next output frame's position.
    whole: i64,
    /// Exact fractional position in units of `1 / out_rate`, while the scale is nominal.
    numerator: u64,
    /// Rational step/phase in the exact table when `nominal()` and aligned to `1 / exact_len`.
    exact_gcd: u64,
    exact_step: usize,
    exact_len: usize,
    exact_phase: usize,
    exact_aligned: bool,
    /// Fractional position in `[0, 1)`, while a rate scale other than 1.0 is active.
    fraction: f64,
    step: f64,
    scale: f64,
    emitted: u64,
    finished: bool,
    interp_scratch: Vec<f32>,
}

impl Resampler {
    /// Creates a converter for `channels` interleaved `f32` frames.
    ///
    /// Both rates must lie in [`MIN_RATE`]..=[`MAX_RATE`] and `channels` must be between 1 and
    /// [`MAX_CHANNELS`]. The stream starts as if the input had been silent before its first
    /// frame.
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Result<Self> {
        if !(MIN_RATE..=MAX_RATE).contains(&in_rate) {
            return Err(Error::Invalid(format!(
                "resampler input rate {in_rate} outside {MIN_RATE}..={MAX_RATE}"
            )));
        }
        if !(MIN_RATE..=MAX_RATE).contains(&out_rate) {
            return Err(Error::Invalid(format!(
                "resampler output rate {out_rate} outside {MIN_RATE}..={MAX_RATE}"
            )));
        }
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(Error::Invalid(format!(
                "resampler channel count {channels} outside 1..={MAX_CHANNELS}"
            )));
        }
        let kernel = Kernel::cached(in_rate, out_rate);
        let radius = kernel.radius();
        let taps = kernel.taps();
        let g = kernel.gcd();
        let exact_len = kernel.exact_phases();
        let exact_step = ((in_rate / g) as usize) % exact_len;
        Ok(Self {
            in_rate,
            out_rate,
            channels,
            history: vec![vec![0.0; radius]; channels],
            base: -(radius as i64),
            whole: 0,
            numerator: 0,
            exact_gcd: u64::from(g),
            exact_step,
            exact_len,
            exact_phase: 0,
            exact_aligned: true,
            fraction: 0.0,
            step: f64::from(in_rate) / f64::from(out_rate),
            scale: 1.0,
            emitted: 0,
            finished: false,
            kernel,
            interp_scratch: vec![0.0; taps],
        })
    }

    /// Converts a block of interleaved frames and appends the available output frames.
    ///
    /// The input length must be a multiple of [`Self::channels`]. All input frames are consumed
    /// into the internal lookahead buffer. Returns the number of output frames appended.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) -> Result<usize> {
        if self.finished {
            return Err(Error::Eof);
        }
        if !input.len().is_multiple_of(self.channels) {
            return Err(Error::Invalid(format!(
                "resampler input has {} samples, not a multiple of {} channels",
                input.len(),
                self.channels
            )));
        }
        let frames = input.len() / self.channels;
        if frames > 0 {
            if self.channels == 1 {
                self.history[0].extend_from_slice(input);
            } else if self.channels == 2 {
                let (h0, h1) = self.history.split_at_mut(1);
                h0[0].reserve(frames);
                h1[0].reserve(frames);
                for &[l, r] in input.as_chunks::<2>().0 {
                    h0[0].push(l);
                    h1[0].push(r);
                }
            } else {
                for (channel, buffer) in self.history.iter_mut().enumerate() {
                    buffer.reserve(frames);
                    for frame in 0..frames {
                        buffer.push(input[frame * self.channels + channel]);
                    }
                }
            }
        }
        let capacity = (frames as f64 / self.step + 2.0).max(0.0) as usize;
        output.reserve(capacity.saturating_mul(self.channels));
        let produced = self.pump(i64::MAX, output);
        self.discard_history();
        Ok(produced)
    }

    /// Flushes the filter tail: zero-pads the input by the lookahead and emits every output frame
    /// whose media time is before the end of the input. Returns the number of frames appended.
    ///
    /// Calling `finish` a second time returns zero. No input may be processed after it.
    pub fn finish(&mut self, output: &mut Vec<f32>) -> Result<usize> {
        if self.finished {
            return Ok(0);
        }
        let total = self.base + self.history[0].len() as i64;
        let padding = self.kernel.radius();
        for buffer in &mut self.history {
            buffer.resize(buffer.len() + padding, 0.0);
        }
        let capacity =
            ((total.max(0) as f64 - self.input_position()).max(0.0) / self.step + 2.0) as usize;
        output.reserve(capacity.saturating_mul(self.channels));
        let produced = self.pump(total, output);
        self.finished = true;
        self.discard_history();
        Ok(produced)
    }

    /// Sets the output-rate scale: 1.0 is nominal, 0.995 is 0.5% slower, 1.005 is 0.5% faster.
    ///
    /// The fractional position is left untouched, so the waveform stays continuous; only the
    /// step to the next output frame changes. Values outside [`MIN_RATE_SCALE`]..
    /// [`MAX_RATE_SCALE`] are clamped. Non-finite values are rejected.
    ///
    /// At the nominal scale the position is exact rational arithmetic and never drifts. Under
    /// another scale it advances in `f64`; returning to 1.0 rounds the fraction to the nearest
    /// `1 / out_rate` of an input frame, once.
    pub fn set_rate_scale(&mut self, scale: f64) -> Result<()> {
        if !scale.is_finite() {
            return Err(Error::Invalid("resampler rate scale is not finite".into()));
        }
        let fraction = self.current_fraction();
        self.scale = scale.clamp(MIN_RATE_SCALE, MAX_RATE_SCALE);
        self.step = (f64::from(self.in_rate) / f64::from(self.out_rate)) / self.scale;
        if self.nominal() {
            let out_rate = u64::from(self.out_rate);
            self.numerator = (fraction * out_rate as f64).round() as u64;
            if self.numerator >= out_rate {
                self.whole += 1;
                self.numerator = 0;
            }
            self.exact_aligned = self.numerator.is_multiple_of(self.exact_gcd);
            self.exact_phase = if self.exact_aligned {
                (self.numerator / self.exact_gcd) as usize
            } else {
                0
            };
        } else {
            self.fraction = fraction;
            self.exact_aligned = false;
        }
        Ok(())
    }

    /// Returns to the state [`Self::new`] creates, keeping the designed filter table: silent
    /// history, position zero, nominal rate scale and no output yet. Valid after
    /// [`Self::finish`] too, so one converter can serve a whole sequence of seeks.
    pub fn reset(&mut self) {
        let radius = self.kernel.radius();
        for buffer in &mut self.history {
            buffer.clear();
            buffer.resize(radius, 0.0);
        }
        self.base = -(radius as i64);
        self.whole = 0;
        self.numerator = 0;
        self.exact_phase = 0;
        self.exact_aligned = true;
        self.fraction = 0.0;
        self.scale = 1.0;
        self.step = self.nominal_step();
        self.emitted = 0;
        self.finished = false;
    }

    /// Input sample rate, in Hz.
    pub fn input_rate(&self) -> u32 {
        self.in_rate
    }

    /// Output sample rate, in Hz.
    pub fn output_rate(&self) -> u32 {
        self.out_rate
    }

    /// Channel count of both sides.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Current output-rate scale.
    pub fn rate_scale(&self) -> f64 {
        self.scale
    }

    /// Nominal input frames consumed per output frame (before the rate scale).
    pub fn nominal_step(&self) -> f64 {
        f64::from(self.in_rate) / f64::from(self.out_rate)
    }

    /// Current input frames consumed per output frame, including the rate scale.
    pub fn step(&self) -> f64 {
        self.step
    }

    /// Constant algorithmic delay of the streaming implementation, in input frames.
    pub fn group_delay_frames(&self) -> f64 {
        self.kernel.radius() as f64
    }

    /// Constant algorithmic delay of the streaming implementation, in seconds.
    pub fn group_delay_seconds(&self) -> f64 {
        self.kernel.radius() as f64 / f64::from(self.in_rate)
    }

    /// Constant algorithmic delay expressed in output frames at the current rate scale.
    pub fn group_delay_output_frames(&self) -> f64 {
        self.kernel.radius() as f64 / self.step
    }

    /// Number of taps in the interpolation kernel.
    pub fn taps(&self) -> usize {
        self.kernel.taps()
    }

    /// Largest tap count the design may use.
    pub fn max_taps(&self) -> usize {
        MAX_TAPS
    }

    /// Fixed stop-band attenuation target, in dB.
    pub fn stopband_db(&self) -> f64 {
        STOPBAND_DB
    }

    /// Designed cutoff frequency, in Hz.
    pub fn cutoff_hz(&self) -> f64 {
        self.kernel.cutoff_hz(self.in_rate)
    }

    /// Absolute input frame position of the next output frame.
    ///
    /// Useful for mapping audio timestamps; it advances by [`Self::step`] per output frame.
    pub fn input_position(&self) -> f64 {
        self.whole as f64 + self.current_fraction()
    }

    fn nominal(&self) -> bool {
        self.scale == 1.0
    }

    fn current_fraction(&self) -> f64 {
        if self.nominal() {
            self.numerator as f64 / f64::from(self.out_rate)
        } else {
            self.fraction
        }
    }

    /// Output frames produced so far.
    pub fn output_frames(&self) -> u64 {
        self.emitted
    }

    /// Frames currently held for lookahead. Stays near the filter radius plus one input block.
    pub fn buffered_frames(&self) -> usize {
        self.history[0].len()
    }

    /// Emits every output frame before `limit` whose whole tap window is buffered.
    fn pump(&mut self, limit: i64, output: &mut Vec<f32>) -> usize {
        let radius = self.kernel.radius() as i64;
        let taps = self.kernel.taps();
        let first_tap = -(radius - 1);
        let mut produced = 0;
        if self.nominal()
            && self.exact_aligned
            && let Some(table) = self.kernel.exact_table()
        {
            let out_rate = u64::from(self.out_rate);
            let in_rate = u64::from(self.in_rate);
            let last = self.base + self.history[0].len() as i64;
            if self.channels == 2 {
                let h0 = &self.history[0];
                let h1 = &self.history[1];
                while self.whole < limit {
                    let center = self.whole;
                    if center + radius >= last {
                        break;
                    }
                    let offset = (center + first_tap - self.base) as usize;
                    let row_start = self.exact_phase * taps;
                    let row = &table[row_start..row_start + taps];
                    output.push(dot_channel(&h0[offset..offset + taps], row));
                    output.push(dot_channel(&h1[offset..offset + taps], row));
                    self.numerator += in_rate;
                    self.whole += (self.numerator / out_rate) as i64;
                    self.numerator %= out_rate;
                    self.exact_phase += self.exact_step;
                    if self.exact_phase >= self.exact_len {
                        self.exact_phase -= self.exact_len;
                    }
                    self.emitted += 1;
                    produced += 1;
                }
            } else {
                while self.whole < limit {
                    let center = self.whole;
                    if center + radius >= last {
                        break;
                    }
                    let offset = (center + first_tap - self.base) as usize;
                    let row_start = self.exact_phase * taps;
                    let row = &table[row_start..row_start + taps];
                    for history in &self.history[..self.channels] {
                        let window = &history[offset..offset + taps];
                        output.push(dot_channel(window, row));
                    }
                    self.numerator += in_rate;
                    self.whole += (self.numerator / out_rate) as i64;
                    self.numerator %= out_rate;
                    self.exact_phase += self.exact_step;
                    if self.exact_phase >= self.exact_len {
                        self.exact_phase -= self.exact_len;
                    }
                    self.emitted += 1;
                    produced += 1;
                }
            }
            return produced;
        }
        while self.whole < limit {
            let center = self.whole;
            let last = self.base + self.history[0].len() as i64;
            if center + radius >= last {
                break;
            }
            let first = center + first_tap;
            let offset = (first - self.base) as usize;
            let fraction = self.current_fraction();
            let (low, high, delta) = self.kernel.phase_taps(fraction);
            if self.channels >= 2 {
                pre_interpolate(low, high, delta, &mut self.interp_scratch);
                for channel in 0..self.channels {
                    let window = &self.history[channel][offset..offset + taps];
                    output.push(dot_channel(window, &self.interp_scratch));
                }
            } else {
                let window = &self.history[0][offset..offset + taps];
                output.push(filter_channel(window, low, high, delta));
            }
            self.advance();
            self.emitted += 1;
            produced += 1;
        }
        produced
    }

    /// Moves to the input position of the next output frame: exactly `in_rate / out_rate`
    /// input frames at the nominal scale, `step` in `f64` otherwise.
    fn advance(&mut self) {
        if self.nominal() {
            let out_rate = u64::from(self.out_rate);
            self.numerator += u64::from(self.in_rate);
            self.whole += (self.numerator / out_rate) as i64;
            self.numerator %= out_rate;
            if self.exact_aligned {
                self.exact_phase += self.exact_step;
                if self.exact_phase >= self.exact_len {
                    self.exact_phase -= self.exact_len;
                }
            }
        } else {
            let next = self.fraction + self.step;
            let carry = next.floor();
            self.whole += carry as i64;
            self.fraction = next - carry;
        }
    }

    /// Drops history that no future output can reach.
    fn discard_history(&mut self) {
        let keep = self.whole - (self.kernel.radius() as i64 - 1);
        let drop = (keep - self.base).max(0) as usize;
        if drop == 0 {
            return;
        }
        let drop = drop.min(self.history[0].len());
        for buffer in &mut self.history {
            buffer.drain(..drop);
        }
        self.base += drop as i64;
    }
}

/// Accumulates a channel window against pre-selected or pre-interpolated taps.
fn dot_channel(samples: &[f32], taps: &[f32]) -> f32 {
    let mut accumulators = [0.0f32; 8];
    let (sample_chunks, _) = samples.as_chunks::<8>();
    let (tap_chunks, _) = taps.as_chunks::<8>();
    for (samples, taps) in sample_chunks.iter().zip(tap_chunks.iter()) {
        for index in 0..8 {
            accumulators[index] += taps[index] * samples[index];
        }
    }
    sum_accumulators(&accumulators)
}

/// Linearly interpolates two adjacent phase rows once per frame for multi-channel audio.
fn pre_interpolate(low: &[f32], high: &[f32], delta: f32, out: &mut [f32]) {
    let (low_chunks, _) = low.as_chunks::<8>();
    let (high_chunks, _) = high.as_chunks::<8>();
    let (out_chunks, _) = out.as_chunks_mut::<8>();
    for ((low, high), out) in low_chunks
        .iter()
        .zip(high_chunks.iter())
        .zip(out_chunks.iter_mut())
    {
        for index in 0..8 {
            out[index] = low[index] + (high[index] - low[index]) * delta;
        }
    }
}

/// Interpolates the two table rows and accumulates a window in one pass (mono path).
///
/// Eight independent accumulators let the compiler vectorize the loop and keep the rounding
/// error far below the filter's stop band. The tap count is always a multiple of eight.
fn filter_channel(samples: &[f32], low: &[f32], high: &[f32], delta: f32) -> f32 {
    let mut accumulators = [0.0f32; 8];
    let (sample_chunks, _rest) = samples.as_chunks::<8>();
    let (low_chunks, _) = low.as_chunks::<8>();
    let (high_chunks, _) = high.as_chunks::<8>();
    for ((samples, low), high) in sample_chunks
        .iter()
        .zip(low_chunks.iter())
        .zip(high_chunks.iter())
    {
        for index in 0..8 {
            let coefficient = low[index] + (high[index] - low[index]) * delta;
            accumulators[index] += coefficient * samples[index];
        }
    }
    sum_accumulators(&accumulators)
}

fn sum_accumulators(accumulators: &[f32; 8]) -> f32 {
    ((accumulators[0] + accumulators[1]) + (accumulators[2] + accumulators[3]))
        + ((accumulators[4] + accumulators[5]) + (accumulators[6] + accumulators[7]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_rates_and_channels_outside_the_contract() {
        assert!(Resampler::new(7_999, 48_000, 2).is_err());
        assert!(Resampler::new(48_000, 384_001, 2).is_err());
        assert!(Resampler::new(48_000, 48_000, 0).is_err());
        assert!(Resampler::new(48_000, 48_000, MAX_CHANNELS + 1).is_err());
        assert!(Resampler::new(MIN_RATE, MAX_RATE, 1).is_ok());
    }

    #[test]
    fn odd_input_length_is_rejected() {
        let mut resampler = Resampler::new(44_100, 48_000, 2).unwrap();
        let mut output = Vec::new();
        assert!(resampler.process(&[0.0; 3], &mut output).is_err());
    }

    #[test]
    fn position_and_scale_are_clamped() {
        let mut resampler = Resampler::new(44_100, 48_000, 1).unwrap();
        assert!(resampler.set_rate_scale(f64::NAN).is_err());
        assert!(resampler.set_rate_scale(f64::INFINITY).is_err());
        resampler.set_rate_scale(2.0).unwrap();
        assert_eq!(resampler.rate_scale(), MAX_RATE_SCALE);
        resampler.set_rate_scale(0.1).unwrap();
        assert_eq!(resampler.rate_scale(), MIN_RATE_SCALE);
        resampler.set_rate_scale(1.0).unwrap();
        assert!((resampler.step() - 0.91875).abs() < 1e-15);
    }

    #[test]
    fn nominal_position_stays_exact_over_hours() {
        // One hour of 44.1 -> 48 kHz output: 172.8 M frames map to exactly 158.76 M input
        // frames. Accumulating the step in f64 drifts by whole input frames over that span.
        let mut resampler = Resampler::new(44_100, 48_000, 1).unwrap();
        let frames: u64 = 48_000 * 3_600;
        for _ in 0..frames {
            resampler.advance();
        }
        assert_eq!(
            resampler.input_position(),
            (frames * 44_100 / 48_000) as f64,
            "position drifted after one hour"
        );
        // A fractional mapping stays exact too: 7 output frames of 48 -> 44.1 kHz.
        let mut resampler = Resampler::new(48_000, 44_100, 1).unwrap();
        for _ in 0..(44_100 * 3_600 + 7) {
            resampler.advance();
        }
        let exact = (48_000u64 * 3_600) as f64 + 7.0 * 48_000.0 / 44_100.0;
        assert!((resampler.input_position() - exact).abs() < 1e-9);
    }

    #[test]
    fn reset_matches_a_fresh_converter_without_redesigning() {
        let signal: Vec<f32> = (0..6_000)
            .map(|n| ((n as f32) * 0.37).sin() * 0.5)
            .collect();
        let mut fresh = Resampler::new(44_100, 48_000, 2).unwrap();
        let mut expected = Vec::new();
        fresh.process(&signal, &mut expected).unwrap();
        fresh.finish(&mut expected).unwrap();

        let mut reused = Resampler::new(44_100, 48_000, 2).unwrap();
        let mut scratch = Vec::new();
        reused.process(&signal[..2_000], &mut scratch).unwrap();
        reused.set_rate_scale(1.01).unwrap();
        reused.process(&signal[2_000..3_000], &mut scratch).unwrap();
        reused.finish(&mut scratch).unwrap();
        let table = reused.kernel.table_address();
        reused.reset();
        let mut output = Vec::new();
        reused.process(&signal, &mut output).unwrap();
        reused.finish(&mut output).unwrap();
        assert_eq!(
            reused.kernel.table_address(),
            table,
            "reset redesigned the kernel"
        );
        assert_eq!(reused.rate_scale(), 1.0);
        let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&output), bits(&expected));
    }

    #[test]
    fn finish_is_idempotent_and_process_ends() {
        let mut resampler = Resampler::new(48_000, 48_000, 1).unwrap();
        let mut output = Vec::new();
        resampler.process(&[0.0; 512], &mut output).unwrap();
        resampler.finish(&mut output).unwrap();
        assert_eq!(resampler.finish(&mut output).unwrap(), 0);
        assert!(resampler.process(&[0.0; 2], &mut output).is_err());
    }

    #[test]
    fn rate_scale_switch_across_nominal_is_click_free() {
        // Verify exact_table (at 1.0) vs interp_table parity across 1.0 -> 1.005 -> 1.0 -> 0.997 -> 1.0
        // switches so the exact nominal fast-path stays within -110 dB of the interpolated table.
        let in_rate = 44_100u32;
        let out_rate = 48_000u32;
        let freq = 1_000.0f64;
        let frames = 44_100usize * 2;
        let mut input = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let phase = std::f64::consts::TAU * freq * i as f64 / f64::from(in_rate);
            input.push(phase.sin() as f32);
            input.push(phase.cos() as f32);
        }
        let mut exact_path = Resampler::new(in_rate, out_rate, 2).unwrap();
        let mut interp_only = Resampler::new(in_rate, out_rate, 2).unwrap();
        interp_only.exact_aligned = false;
        let mut out_a = Vec::with_capacity(frames * 3);
        let mut out_b = Vec::with_capacity(frames * 3);
        let scales = [1.0, 1.005, 1.0, 0.997, 1.0];
        let block = (frames / scales.len()) * 2;
        for (idx, chunk) in input.chunks(block).enumerate() {
            let scale = scales[idx.min(scales.len() - 1)];
            exact_path.set_rate_scale(scale).unwrap();
            interp_only.set_rate_scale(scale).unwrap();
            interp_only.exact_aligned = false;
            exact_path.process(chunk, &mut out_a).unwrap();
            interp_only.process(chunk, &mut out_b).unwrap();
        }
        exact_path.finish(&mut out_a).unwrap();
        interp_only.finish(&mut out_b).unwrap();
        assert_eq!(out_a.len(), out_b.len());
        let max_diff = out_a
            .iter()
            .zip(&out_b)
            .map(|(a, b)| (f64::from(*a) - f64::from(*b)).abs())
            .fold(0.0f64, f64::max);
        assert!(
            max_diff < 3.16e-6,
            "exact nominal path diverged from interpolated table by {max_diff:.3e} (> -110 dB)"
        );
    }
}
