//! Native Opus decoding for `rpv-core`'s [`AudioDecoder`].
//!
//! # What is implemented
//!
//! * `OpusHead` parsing for channel mapping families 0, 1 and 255, including the pre-skip,
//!   the Q7.8 output gain and the mapping from decoded streams to output channels
//!   (RFC 7845, Section 5.1).
//! * The packet framing of RFC 6716, Section 3: TOC byte, frame packing codes 0 to 3, VBR and
//!   CBR frame lengths, Opus padding, and the self-delimiting variant of Appendix B that
//!   carries the streams of a multichannel packet.
//! * The range decoder of RFC 6716, Section 4.1, with the `decode`/`update` pair and the
//!   `bit_logp`, `icdf`, `uint` and raw-bit shortcuts, including `tell` and `tell_frac`.
//! * The gapless timeline: pre-skip is discarded once at the head of the stream, the packet
//!   timestamp advances by exactly the samples actually emitted, and a packet is cut to its
//!   container duration (Ogg granule or Matroska `DiscardPadding` as forwarded by the demuxer).
//!
//! # Synthesis
//!
//! The CELT stage is implemented in [`celt`]: coarse and fine energy, bit allocation with
//! boost, trim, skip, intensity and dual stereo, PVQ with spreading and folding, transients and
//! short blocks, anti-collapse, the inverse MDCT with overlap, the comb post-filter, de-emphasis
//! and the `OpusHead` gain.
//!
//! The SILK stage is implemented in [`silk`]: narrow, medium and wide band, LBRR, stereo
//! prediction with mid-only frames, NLSF prediction and stabilization, pitch and LTP, LPC and
//! gains, shell-coded excitation, and the resampler that brings 8/12/16 kHz to the 48 kHz API
//! rate. Hybrid packets run SILK up to 8 kHz and add CELT from band 17, and the transition
//! redundancy frames of both directions are applied with the reference cross-fade.
//!
//! [`Decoder::plan_packet`] keeps reporting the exact frames a decoder would emit without
//! running synthesis, and [`AudioDecoder::send`] decodes every mode for real. The twelve
//! official conformance vectors pass the RFC 8251 `opus_compare` metric, and the decoder is
//! checked against FFmpeg's native Opus decoder on real and synthetic files.
//!
//! A lost packet is reported explicitly: an empty [`Packet`] (or a one-byte DTX packet) sent to
//! [`AudioDecoder::send`] runs the reference concealment, and [`Decoder::send_fec`] decodes the
//! SILK LBRR copy that the following packet may carry, like `opus_decode` with `decode_fec`.
//! CELT uses the pitch-based concealment of libopus and falls back to its noise-based one after
//! 100 ms of loss; SILK repeats the last LPC/LTP state with comfort noise. Neither path can
//! panic on a lost packet, and the output is clamped to the decoder's signal range.

#![forbid(unsafe_code)]

pub mod celt;
pub mod head;
pub mod packet;
pub mod range;
pub mod silk;

use head::{SAMPLE_RATE, SILENCE};
use packet::{check_streams, parse_streams};
use range::RangeDecoder;
use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

/// Absolute sample limit of the float output.
///
/// Any valid Opus stream stays well below this; the clamp only guards a player against a
/// corrupt packet whose range decoder still "succeeds" but whose synthesis is unbounded.
const MAX_SAMPLE: f32 = 8.0;

pub use celt::CeltDecoder;
pub use head::{MAGIC, OpusHead, VORBIS_ORDER};
pub use packet::{Bandwidth, MAX_FRAME_BYTES, MAX_FRAMES, Mode, Parsed, Toc};
pub use silk::SilkDecoder;

/// One output frame a decoder would emit, with no synthesis applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedFrame {
    /// Timestamp in the stream's time base.
    pub pts: i64,
    /// Samples per channel after pre-skip and container trimming.
    pub samples: usize,
}

/// Which decoded stream and channel each output channel comes from.
pub type ChannelSource = Option<(u8, u8)>;

/// Gapless plan of one packet, shared by the timeline query and the real decode.
struct Plan {
    start_skip: usize,
    keep: usize,
    first_pts: i64,
}

pub struct Decoder {
    head: OpusHead,
    celt: Vec<CeltDecoder>,
    silk: Vec<SilkDecoder>,
    stream_history: Vec<(Option<Mode>, bool)>,
    time_base: Rational,
    /// Pre-skip samples not discarded yet.
    pre_skip_left: u32,
    /// Linear output gain.
    gain: f32,
    /// Fallback timestamp for packets without one, in stream time base.
    next_pts: Option<i64>,
    /// Samples to cut from the end of the next packet (Matroska `DiscardPadding`).
    next_discard: Option<u32>,
    /// Output channel to decoded `(stream, channel)`, `None` for pure silence.
    channels: Vec<ChannelSource>,
    /// Duration of the last decoded frame, the cap `/usr/bin/ffmpeg`'s libopus applies to a
    /// concealed frame (`st->frame_size`).
    last_frame_samples: usize,
    pending: VecDeque<AudioFrame>,
}

struct Checkpoint {
    celt: Vec<celt::Checkpoint>,
    silk: Vec<SilkDecoder>,
    stream_history: Vec<(Option<Mode>, bool)>,
    pre_skip_left: u32,
    next_pts: Option<i64>,
    next_discard: Option<u32>,
    last_frame_samples: usize,
}

impl Decoder {
    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            celt: self.celt.iter().map(CeltDecoder::checkpoint).collect(),
            silk: self.silk.clone(),
            stream_history: self.stream_history.clone(),
            pre_skip_left: self.pre_skip_left,
            next_pts: self.next_pts,
            next_discard: self.next_discard,
            last_frame_samples: self.last_frame_samples,
        }
    }
    fn restore(&mut self, state: Checkpoint) {
        for (decoder, state) in self.celt.iter_mut().zip(state.celt) {
            decoder.restore(state);
        }
        self.silk = state.silk;
        self.stream_history = state.stream_history;
        self.pre_skip_left = state.pre_skip_left;
        self.next_pts = state.next_pts;
        self.next_discard = state.next_discard;
        self.last_frame_samples = state.last_frame_samples;
    }

    /// Player path: fill bounded timestamp gaps and conceal malformed packets using
    /// the last good synthesis history. Unsupported variants remain visible.
    pub fn send_or_conceal(&mut self, packet: &Packet) -> Result<()> {
        self.check_capacity()?;
        let before = self.checkpoint();
        let retained = self.pending.len();
        let result = (|| -> Result<()> {
            self.fill_packet_gap(packet)?;
            let clean = self.checkpoint();
            let queued = self.pending.len();
            let result = self.send(packet).and_then(|()| {
                if self
                    .pending
                    .iter()
                    .skip(queued)
                    .flat_map(|f| &f.samples)
                    .any(|s| !s.is_finite())
                {
                    Err(Error::Invalid("non-finite Opus packet output".into()))
                } else {
                    Ok(())
                }
            });
            if matches!(result, Err(Error::Invalid(_))) {
                self.restore(clean);
                self.pending.truncate(queued);
                self.check_capacity()?;
                let total = match parse_streams(&self.head, &packet.data).and_then(|parsed| {
                    check_streams(&self.head, &parsed)?;
                    let total = parsed[0].frames.len() * parsed[0].toc.samples;
                    if parsed
                        .iter()
                        .any(|p| p.frames.len() * p.toc.samples != total)
                    {
                        return Err(Error::Invalid(
                            "Opus streams last different durations".into(),
                        ));
                    }
                    Ok(total)
                }) {
                    Ok(total) => total,
                    Err(_) => match packet.duration {
                        Some(ticks) if ticks < 0 => {
                            return Err(Error::Invalid("negative Opus loss duration".into()));
                        }
                        Some(0) => 0,
                        Some(ticks) => {
                            let samples = self.ticks_to_samples(ticks as u64);
                            if samples > 5760 {
                                return Err(Error::Invalid("Opus loss exceeds 120 ms".into()));
                            }
                            // A container can round 2.5 ms to 3 ms or trim the final
                            // packet. Preserve the last coded duration for a short tail.
                            if samples < self.last_frame_samples as u64 {
                                self.last_frame_samples
                            } else {
                                ((samples + 60) / 120).max(1) as usize * 120
                            }
                        }
                        None => self.last_frame_samples,
                    },
                };
                self.conceal_samples(total, packet.pts, packet.duration)
            } else {
                result
            }
        })();
        if result.is_err() {
            self.restore(before);
            self.pending.truncate(retained);
        }
        result
    }

    fn fill_packet_gap(&mut self, packet: &Packet) -> Result<()> {
        let (Some(expected), Some(actual)) = (self.next_pts, packet.pts) else {
            return Ok(());
        };
        let ticks = i128::from(actual) - i128::from(expected);
        // One container tick is rounding uncertainty, not proof of a lost packet.
        if ticks <= 1 {
            return Ok(());
        }
        let samples = (ticks as u128)
            .checked_mul(u128::from(SAMPLE_RATE))
            .and_then(|n| n.checked_mul(self.time_base.num as u128))
            .ok_or_else(|| Error::Invalid("Opus timestamp gap overflow".into()))?
            / self.time_base.den as u128;
        let slots = 63usize.saturating_sub(self.pending.len());
        if samples > slots as u128 * 5760 {
            return Err(Error::Invalid(
                "Opus timestamp gap exceeds output budget".into(),
            ));
        }
        let mut samples = ((samples + 60) / 120) as usize * 120;
        // Container tail padding belongs to the received packet, not the gap.
        let padding = self.next_discard.take();
        let result = (|| -> Result<()> {
            while samples > 0 {
                let chunk = samples.min(5760);
                self.conceal_samples(chunk, None, None)?;
                samples -= chunk;
            }
            Ok(())
        })();
        self.next_discard = padding;
        result
    }

    pub fn new(stream: &rpv_core::StreamInfo) -> Result<Self> {
        Self::from_extradata(&stream.extradata, stream.time_base)
    }

    pub fn from_extradata(extradata: &[u8], time_base: Rational) -> Result<Self> {
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(Error::Invalid("invalid Opus time base".into()));
        }
        let head = OpusHead::parse(extradata)?;
        if head.channels > 8 {
            return Err(Error::Unsupported(format!(
                "{} output channels; this decoder handles at most eight",
                head.channels
            )));
        }
        let mut channels = Vec::with_capacity(head.mapping.len());
        for position in 0..head.mapping.len() {
            let index = head
                .output_index(position)
                .ok_or_else(|| Error::Invalid("channel mapping is too short".into()))?;
            if index == SILENCE {
                channels.push(None);
            } else {
                channels.push(Some(head.decoded_source(index)?));
            }
        }
        let mut celt = Vec::with_capacity(usize::from(head.stream_count));
        let mut silk = Vec::with_capacity(usize::from(head.stream_count));
        for stream in 0..head.stream_count {
            let channels = usize::from(head.stream_channels(stream));
            celt.push(CeltDecoder::new(channels));
            silk.push(SilkDecoder::new(channels));
        }
        let stream_history = vec![(None, false); celt.len()];
        Ok(Self {
            pre_skip_left: head.pre_skip,
            gain: head.gain(),
            head,
            celt,
            silk,
            stream_history,
            time_base,
            next_pts: None,
            next_discard: None,
            channels,
            last_frame_samples: 120,
            pending: VecDeque::new(),
        })
    }

    pub fn head(&self) -> &OpusHead {
        &self.head
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn channels(&self) -> &[ChannelSource] {
        &self.channels
    }

    /// Samples remaining to be discarded from the head of the stream.
    pub fn pre_skip_left(&self) -> u32 {
        self.pre_skip_left
    }

    /// Tells the decoder to cut the next packet at the sample count a Matroska
    /// `DiscardPadding` asks for.
    ///
    /// The value lives on the block, not on `rpv_core::Packet`, so a caller that demuxes
    /// Matroska must forward `rpv_mkv::MkvDemuxer::discard_padding_ns` before sending the
    /// packet. Containers with a sample-exact time base (Ogg, 1/48000) do not need it: their
    /// granule already arrives as the packet duration.
    pub fn set_discard_padding_ns(&mut self, nanoseconds: u64) {
        let samples =
            (u128::from(nanoseconds) * u128::from(SAMPLE_RATE) + 500_000_000) / 1_000_000_000;
        self.next_discard = Some(samples.min(u128::from(u32::MAX)) as u32);
    }

    /// Converts a count of 48 kHz samples into stream time-base ticks, rounding to nearest.
    fn samples_to_ticks(&self, samples: u64) -> i64 {
        let numerator = u128::from(samples) * self.time_base.den as u128;
        let denominator = u128::from(SAMPLE_RATE) * self.time_base.num as u128;
        ((numerator + denominator / 2) / denominator) as i64
    }

    /// Converts stream time-base ticks into 48 kHz samples, rounding down so a cut never adds
    /// samples that the container did not promise.
    fn ticks_to_samples(&self, ticks: u64) -> u64 {
        let numerator = u128::from(ticks)
            .checked_mul(u128::from(SAMPLE_RATE))
            .and_then(|n| n.checked_mul(self.time_base.num as u128))
            .unwrap_or(u128::MAX);
        (numerator / self.time_base.den as u128).min(u128::from(u64::MAX)) as u64
    }

    /// Plans the frames of one packet: the timestamps and sample counts a real decoder would
    /// return, without running SILK or CELT.
    ///
    /// This is the gapless logic the player needs and the part that the conformance tests can
    /// already check against FFmpeg's decoded frame list. Calling it advances the stream state
    /// (pre-skip and fallback timestamp), exactly as decoding would.
    pub fn plan_packet(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
        duration: Option<i64>,
    ) -> Result<Vec<PlannedFrame>> {
        let plan = self.plan_details(data, pts, duration)?;
        if plan.keep == 0 {
            return Ok(Vec::new());
        }
        Ok(vec![PlannedFrame {
            pts: plan.first_pts,
            samples: plan.keep,
        }])
    }

    /// Shared gapless plan for both the pure timeline query and the real decoder.
    fn plan_details(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
        duration: Option<i64>,
    ) -> Result<Plan> {
        let parsed = parse_streams(&self.head, data)?;
        check_streams(&self.head, &parsed)?;
        let total = parsed[0].frames.len() * parsed[0].toc.samples;
        for stream in &parsed {
            if stream.frames.len() * stream.toc.samples != total {
                return Err(Error::Invalid(
                    "Opus streams in one packet last different durations".into(),
                ));
            }
        }
        if total == 0 {
            return Err(Error::Invalid("Opus packet carries no samples".into()));
        }
        self.plan_samples(total, pts, duration)
    }

    fn plan_samples(
        &mut self,
        total: usize,
        pts: Option<i64>,
        duration: Option<i64>,
    ) -> Result<Plan> {
        let start_skip = (self.pre_skip_left as usize).min(total);
        let mut limit = total;
        if let Some(ticks) = duration {
            limit = if ticks >= 0 {
                limit.min(self.ticks_to_samples(ticks as u64).min(total as u64) as usize)
            } else {
                0
            };
        }
        if let Some(discard) = self.next_discard {
            limit = limit.min(total.saturating_sub(discard as usize));
        }
        let base = pts.or(self.next_pts).unwrap_or(0);
        let first_pts = base
            .checked_add(self.samples_to_ticks(start_skip as u64))
            .ok_or_else(|| Error::Invalid("Opus output timestamp overflow".into()))?;
        let next_pts = base
            .checked_add(self.samples_to_ticks(total as u64))
            .ok_or_else(|| Error::Invalid("Opus next timestamp overflow".into()))?;
        // Commit timeline state only after validating both timestamp additions.
        self.pre_skip_left -= start_skip as u32;
        self.next_discard = None;
        self.next_pts = Some(next_pts);
        Ok(Plan {
            start_skip,
            keep: limit.saturating_sub(start_skip),
            first_pts,
        })
    }

    /// Resets the stream state, as after a seek.
    pub fn reset(&mut self) {
        self.pre_skip_left = self.head.pre_skip;
        self.next_pts = None;
        self.next_discard = None;
        self.pending.clear();
        for decoder in &mut self.celt {
            decoder.reset();
        }
        for decoder in &mut self.silk {
            decoder.reset();
        }
        self.stream_history.fill((None, false));
        self.last_frame_samples = 120;
    }

    /// Conceals one lost packet and queues the frame, mirroring `opus_decode(NULL, ...)`.
    ///
    /// `duration` is the container duration of the lost packet in stream time-base ticks; when
    /// it is absent the last frame duration is used. The call is the explicit way to report a
    /// lost packet: a [`Packet`] with empty (or single-byte) data sent through
    /// [`AudioDecoder::send`] takes the same path, so a demuxer that drops a packet cannot turn
    /// a hole into a panic.
    pub fn send_lost(&mut self, duration: Option<i64>, pts: Option<i64>) -> Result<()> {
        self.check_capacity()?;
        let requested = self.loss_samples(duration)?;
        self.conceal_samples(requested, pts, None)
    }

    fn check_capacity(&self) -> Result<()> {
        if self.pending.len() >= 64 {
            return Err(Error::Invalid("Opus output queue limit".into()));
        }
        Ok(())
    }

    fn loss_samples(&self, duration: Option<i64>) -> Result<usize> {
        let requested = match duration {
            Some(ticks) if ticks < 0 => {
                return Err(Error::Invalid("negative Opus loss duration".into()));
            }
            Some(ticks) => {
                let samples = (ticks as u128)
                    .checked_mul(u128::from(SAMPLE_RATE))
                    .and_then(|n| n.checked_mul(self.time_base.num as u128))
                    .ok_or_else(|| Error::Invalid("Opus loss duration overflow".into()))?
                    / self.time_base.den as u128;
                if samples > 5760 {
                    return Err(Error::Invalid("Opus loss exceeds 120 ms".into()));
                }
                samples as usize
            }
            None => self.last_frame_samples,
        };
        if !requested.is_multiple_of(120) {
            return Err(Error::Invalid(
                "Opus packet loss duration is not a multiple of 2.5 ms".into(),
            ));
        }
        Ok(requested)
    }

    fn conceal_samples(
        &mut self,
        requested: usize,
        pts: Option<i64>,
        duration: Option<i64>,
    ) -> Result<()> {
        if requested == 0 {
            self.next_discard = None;
            return Ok(());
        }
        let plan = self.plan_samples(requested, pts, duration)?;
        let audio = self.conceal_audio(requested)?;
        self.queue(plan, &audio);
        Ok(())
    }

    /// Applies the output gain, trims the pre-skip and queues the frame.
    fn queue(&mut self, plan: Plan, audio: &[f32]) {
        let output_channels = usize::from(self.head.channels);
        if plan.keep == 0 {
            return;
        }
        let start = plan.start_skip * output_channels;
        let end = start + plan.keep * output_channels;
        let mut samples = Vec::with_capacity(end - start);
        if self.gain == 1.0 {
            samples.extend(
                audio[start..end]
                    .iter()
                    .map(|value| value.clamp(-MAX_SAMPLE, MAX_SAMPLE)),
            );
        } else {
            samples.extend(
                audio[start..end]
                    .iter()
                    .map(|value| (value * self.gain).clamp(-MAX_SAMPLE, MAX_SAMPLE)),
            );
        }
        self.pending.push_back(AudioFrame {
            pts: plan.first_pts,
            sample_rate: SAMPLE_RATE,
            channels: self.head.channels,
            samples,
        });
    }

    /// Builds the concealed audio of `total` 48 kHz samples, in the reference's chunk sizes.
    ///
    /// libopus caps one concealment call at 20 ms, snaps a remainder between 5 and 10 ms to
    /// 10 ms, and lets CELT produce a 5 ms frame on its own. SILK needs at least 10 ms
    /// internally; the extra samples are produced and the output is cut back, exactly as the
    /// reference does.
    fn conceal_audio(&mut self, total: usize) -> Result<Vec<f32>> {
        let mut decoded = Vec::with_capacity(self.celt.len());
        for stream in 0..self.celt.len() {
            decoded.push(self.conceal_stream(stream, total)?);
        }
        Ok(self.mix(&decoded, total))
    }

    fn conceal_stream(&mut self, stream: usize, total: usize) -> Result<Vec<f32>> {
        let Some(previous_mode) = self.stream_history[stream].0 else {
            return Ok(vec![0.0; total * self.celt[stream].channels()]);
        };
        let mode = if self.stream_history[stream].1 {
            Mode::Celt
        } else {
            previous_mode
        };
        let mut output = Vec::with_capacity(total * self.celt[stream].channels());
        let mut remaining = total;
        while remaining > 0 {
            let mut chunk = remaining.min(960);
            if chunk < 960 {
                if chunk > 480 {
                    chunk = 480;
                } else if mode != Mode::Silk && chunk > 240 && chunk < 480 {
                    chunk = 240;
                }
            }
            let audio = match mode {
                Mode::Celt => self.celt[stream].conceal_frame(chunk)?,
                Mode::Silk => self.silk[stream].conceal_frame(chunk)?,
                Mode::Hybrid => {
                    self.celt[stream].set_start_band(17);
                    let mut audio = self.celt[stream].conceal_frame(chunk)?;
                    let low = self.silk[stream].conceal_frame(chunk)?;
                    for (sample, &value) in audio.iter_mut().zip(&low) {
                        *sample += value;
                    }
                    audio
                }
            };
            output.extend(audio);
            remaining -= chunk;
        }
        Ok(output)
    }

    /// Maps `frames` decoded streams to the output channel order, sample by sample.
    fn mix(&self, decoded: &[Vec<f32>], samples: usize) -> Vec<f32> {
        let output_channels = usize::from(self.head.channels);
        let mut output = Vec::with_capacity(samples * output_channels);
        for sample in 0..samples {
            for source in &self.channels {
                let value = match *source {
                    None => 0.0,
                    Some((stream, channel)) => {
                        let channels = self.celt[usize::from(stream)].channels();
                        decoded[usize::from(stream)][sample * channels + usize::from(channel)]
                    }
                };
                output.push(value);
            }
        }
        output
    }

    /// Recover the preceding frame using its last known coded duration. Call
    /// `send_fec_for` when the lost interval has a different duration.
    pub fn send_fec(&mut self, packet: &Packet) -> Result<()> {
        self.send_fec_for(packet, self.last_frame_samples)
    }

    /// Recover exactly `missing_samples` (48 kHz samples per channel) immediately
    /// before `packet.pts`. Packet duration and tail padding describe the received
    /// packet, not the missing interval. Unsupported redundancy falls back to PLC.
    pub fn send_fec_for(&mut self, packet: &Packet, missing_samples: usize) -> Result<()> {
        self.check_capacity()?;
        if missing_samples > 5760 || !missing_samples.is_multiple_of(120) {
            return Err(Error::Invalid("invalid Opus FEC loss size".into()));
        }
        if missing_samples == 0 {
            return Ok(());
        }
        let state = self.checkpoint();
        let queued = self.pending.len();
        let result = self.fec_for_inner(packet, missing_samples);
        if result.is_err() {
            self.restore(state);
            self.pending.truncate(queued);
        }
        result
    }

    fn fec_for_inner(&mut self, packet: &Packet, missing_samples: usize) -> Result<()> {
        let parsed = if packet.data.len() > 1 {
            let parsed = parse_streams(&self.head, &packet.data)?;
            check_streams(&self.head, &parsed)?;
            let total = parsed[0].frames.len() * parsed[0].toc.samples;
            if parsed
                .iter()
                .any(|s| s.frames.len() * s.toc.samples != total)
            {
                return Err(Error::Invalid(
                    "Opus FEC streams last different durations".into(),
                ));
            }
            Some(parsed)
        } else {
            None
        };
        let pts = packet
            .pts
            .map(|value| {
                value
                    .checked_sub(self.samples_to_ticks(missing_samples as u64))
                    .ok_or_else(|| Error::Invalid("Opus FEC timestamp underflow".into()))
            })
            .transpose()?;
        let padding = self.next_discard.take();
        let plan = self.plan_samples(missing_samples, pts, None);
        self.next_discard = padding;
        let plan = plan?;
        let mut decoded = Vec::with_capacity(self.celt.len());
        for stream in 0..self.celt.len() {
            let parsed_stream = parsed.as_ref().map(|p| &p[stream]);
            let can_decode = parsed_stream.is_some_and(|p| {
                p.toc.mode != Mode::Celt
                    && missing_samples >= p.toc.samples
                    && p.frames[0].data.len() > 1
            }) && self.stream_history[stream].0 != Some(Mode::Celt);
            if !can_decode {
                decoded.push(self.conceal_stream(stream, missing_samples)?);
                continue;
            }
            let p = parsed_stream.unwrap();
            let toc = p.toc;
            let mut audio = self.conceal_stream(stream, missing_samples - toc.samples)?;
            let mut range = RangeDecoder::new(p.frames[0].data);
            let mut recovered = self.silk[stream].decode_fec(&mut range, toc.samples, &toc)?;
            if toc.mode == Mode::Hybrid {
                self.celt[stream].set_start_band(17);
                let high = self.celt[stream].conceal_frame(toc.samples)?;
                for (sample, &value) in recovered.iter_mut().zip(&high) {
                    *sample += value;
                }
            }
            audio.extend(recovered);
            decoded.push(audio);
            self.stream_history[stream] = (Some(toc.mode), false);
        }
        let audio = self.mix(&decoded, missing_samples);
        self.queue(plan, &audio);
        if let Some(parsed) = parsed {
            self.last_frame_samples = parsed[0].toc.samples;
        }
        Ok(())
    }

    /// Decodes one frame of one decoded stream, including its SILK part, the CELT
    /// part and the transition redundancy that either follows or precedes it.
    fn decode_stream_frame(&mut self, stream: usize, data: &[u8], toc: &Toc) -> Result<Vec<f32>> {
        let channels = self.celt[stream].channels();
        let frame_samples = toc.samples;
        if data.len() <= 1 {
            return self.conceal_stream(stream, frame_samples);
        }
        let mut range = RangeDecoder::new(data);
        let mut silk = Vec::new();
        if toc.mode != Mode::Celt {
            silk = self.silk[stream].decode(&mut range, frame_samples, toc)?;
        }

        let mut len = data.len();
        let mut redundancy = false;
        let mut celt_to_silk = false;
        if toc.mode != Mode::Celt
            && range.tell() as usize + 17 + 20 * usize::from(toc.mode == Mode::Hybrid) <= 8 * len
        {
            redundancy = if toc.mode == Mode::Hybrid {
                range.decode_bit_logp(12)
            } else {
                true
            };
            if redundancy {
                celt_to_silk = range.decode_bit_logp(1);
                let redundant_bytes = if toc.mode == Mode::Hybrid {
                    range.decode_uint(256) as usize + 2
                } else {
                    len - ((range.tell() as usize + 7) >> 3)
                };
                if redundant_bytes > len || len - redundant_bytes < (range.tell() as usize + 7) >> 3
                {
                    redundancy = false;
                } else {
                    len -= redundant_bytes;
                    range.set_storage(len);
                }
            }
        }
        let redundant_bytes = data.len() - len;
        let bandwidth = match toc.bandwidth {
            Bandwidth::Narrow => Bandwidth::Narrow,
            Bandwidth::Medium | Bandwidth::Wide => Bandwidth::Wide,
            Bandwidth::SuperWide => Bandwidth::SuperWide,
            Bandwidth::Full => Bandwidth::Full,
        };
        let redundant_toc = Toc {
            config: 0,
            stereo: toc.stereo,
            code: 0,
            mode: Mode::Celt,
            bandwidth,
            samples: 240,
        };

        let mut redundant_audio = None;
        if redundancy && celt_to_silk {
            redundant_audio = Some(
                self.celt[stream]
                    .decode_frame(&data[len..len + redundant_bytes], &redundant_toc)?,
            );
        }

        let mut output;
        if toc.mode == Mode::Silk {
            output = silk;
            if output.len() < frame_samples * channels {
                output.resize(frame_samples * channels, 0.0);
            }
        } else {
            let start = if toc.mode == Mode::Hybrid { 17 } else { 0 };
            if self.stream_history[stream].0.is_some()
                && self.stream_history[stream].0 != Some(toc.mode)
                && !self.stream_history[stream].1
            {
                self.celt[stream].reset();
            }
            output = self.celt[stream].decode_frame_with_range(&mut range, toc, start)?;
            if toc.mode == Mode::Hybrid {
                for (sample, low) in output.iter_mut().zip(&silk) {
                    *sample += *low;
                }
            }
        }

        if redundancy && !celt_to_silk {
            self.celt[stream].reset();
            redundant_audio = Some(
                self.celt[stream]
                    .decode_frame(&data[len..len + redundant_bytes], &redundant_toc)?,
            );
        }

        if let Some(redundant) = redundant_audio {
            let window = celt_window();
            let fade = 120 * channels;
            if celt_to_silk
                && (self.stream_history[stream].0 != Some(Mode::Silk)
                    || self.stream_history[stream].1)
                && output.len() >= 2 * fade
            {
                output[..fade].copy_from_slice(&redundant[..fade]);
                smooth_fade_from_first(
                    &redundant[fade..2 * fade],
                    &mut output[fade..2 * fade],
                    channels,
                    &window,
                );
            } else if output.len() >= fade && redundant.len() >= 2 * fade {
                let start = output.len() - fade;
                smooth_fade_to_second(
                    &redundant[fade..2 * fade],
                    &mut output[start..],
                    channels,
                    &window,
                );
            }
        }

        self.stream_history[stream].0 = Some(toc.mode);
        self.stream_history[stream].1 = redundancy && !celt_to_silk;
        Ok(output)
    }
}

fn celt_window() -> [f32; 120] {
    let mut window = [0.0f32; 120];
    for (index, value) in window.iter_mut().enumerate() {
        let phase = 0.5 * std::f32::consts::PI * (index as f32 + 0.5) / 120.0;
        let shaped = 0.5 * std::f32::consts::PI * phase.sin() * phase.sin();
        *value = shaped.sin();
    }
    window
}

/// `out = (1 - w) * first + w * out`, used when the redundant frame is the
/// "second" signal and the decoded frame is written in place.
fn smooth_fade_from_first(first: &[f32], output: &mut [f32], channels: usize, window: &[f32; 120]) {
    for (frame, &window_value) in window.iter().enumerate() {
        let weight = window_value * window_value;
        for channel in 0..channels {
            let index = frame * channels + channel;
            let a = first[index];
            let b = output[index];
            output[index] = (1.0 - weight) * a + weight * b;
        }
    }
}

/// `out = (1 - w) * out + w * second`, the redundant frame as the "second" signal.
fn smooth_fade_to_second(second: &[f32], output: &mut [f32], channels: usize, window: &[f32; 120]) {
    for (frame, &window_value) in window.iter().enumerate() {
        let weight = window_value * window_value;
        for channel in 0..channels {
            let index = frame * channels + channel;
            let a = output[index];
            let b = second[index];
            output[index] = (1.0 - weight) * a + weight * b;
        }
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        self.check_capacity()?;
        if packet.data.is_empty() {
            return self.send_lost(packet.duration, packet.pts);
        }
        let parsed = parse_streams(&self.head, &packet.data)?;
        check_streams(&self.head, &parsed)?;
        let frames = parsed[0].frames.len();
        let frame_samples = parsed[0].toc.samples;
        let total = frames * frame_samples;
        for stream in &parsed {
            if stream.frames.len() * stream.toc.samples != total {
                return Err(Error::Invalid(
                    "Opus streams in one packet last different durations".into(),
                ));
            }
            if stream.frames.len() != frames {
                return Err(Error::Invalid(
                    "Opus streams in one packet have different frame counts".into(),
                ));
            }
        }
        if packet.data.len() == 1 {
            let result = self.conceal_samples(total, packet.pts, packet.duration);
            if result.is_ok() {
                self.last_frame_samples = frame_samples;
            }
            return result;
        }
        let plan = self.plan_details(&packet.data, packet.pts, packet.duration)?;
        self.last_frame_samples = frame_samples;
        let output_channels = usize::from(self.head.channels);
        let mut audio = Vec::with_capacity(total * output_channels);
        let stream_count = self.celt.len();
        let mut decoded = Vec::with_capacity(stream_count);
        for frame in 0..frames {
            decoded.clear();
            for (stream, parsed_stream) in parsed.iter().enumerate() {
                decoded.push(self.decode_stream_frame(
                    stream,
                    parsed_stream.frames[frame].data,
                    &parsed_stream.toc,
                )?);
            }
            for sample in 0..frame_samples {
                for position in 0..output_channels {
                    let value = match self.channels[position] {
                        None => 0.0,
                        Some((stream, channel)) => {
                            let channels = self.celt[usize::from(stream)].channels();
                            decoded[usize::from(stream)][sample * channels + usize::from(channel)]
                        }
                    };
                    audio.push((value * self.gain).clamp(-MAX_SAMPLE, MAX_SAMPLE));
                }
            }
        }
        if plan.keep > 0 {
            let start = plan.start_skip * output_channels;
            let end = start + plan.keep * output_channels;
            self.pending.push_back(AudioFrame {
                pts: plan.first_pts,
                sample_rate: SAMPLE_RATE,
                channels: self.head.channels,
                samples: audio[start..end].to_vec(),
            });
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.reset();
    }
}
