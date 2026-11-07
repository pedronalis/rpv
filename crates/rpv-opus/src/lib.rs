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
//! and the `OpusHead` gain. SILK and the hybrid mode that adds it are not implemented yet; a
//! packet that needs them returns [`Error::Unsupported`].
//!
//! [`Decoder::plan_packet`] keeps reporting the exact frames a decoder would emit without
//! running synthesis, and [`AudioDecoder::send`] now decodes CELT packets for real. The pure
//! CELT conformance vectors stay within one 16-bit step of the reference output, and the decoder
//! is checked against FFmpeg's native Opus decoder on real music files.

#![forbid(unsafe_code)]

pub mod celt;
pub mod head;
pub mod packet;
pub mod range;

use head::{SAMPLE_RATE, SILENCE};
use packet::{check_streams, parse_streams};
use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

pub use celt::CeltDecoder;
pub use head::{MAGIC, OpusHead, VORBIS_ORDER};
pub use packet::{Bandwidth, MAX_FRAME_BYTES, MAX_FRAMES, Mode, Parsed, Toc};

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
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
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
        for stream in 0..head.stream_count {
            celt.push(CeltDecoder::new(usize::from(head.stream_channels(stream))));
        }
        Ok(Self {
            pre_skip_left: head.pre_skip,
            gain: head.gain(),
            head,
            celt,
            time_base,
            next_pts: None,
            next_discard: None,
            channels,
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
        let numerator = u128::from(ticks) * u128::from(SAMPLE_RATE) * self.time_base.num as u128;
        (numerator / self.time_base.den as u128) as u64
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
        let start_skip = (self.pre_skip_left as usize).min(total);
        self.pre_skip_left -= start_skip as u32;
        // A packet can be cut at its end by the container (granule or DiscardPadding); a fully
        // skipped head cannot also be cut. `DiscardPadding` is exact samples and wins over the
        // coarse duration a Matroska time base can express.
        let mut limit = total;
        if let Some(ticks) = duration {
            limit = if ticks >= 0 {
                limit.min(self.ticks_to_samples(ticks as u64) as usize)
            } else {
                0
            };
        }
        if let Some(discard) = self.next_discard.take() {
            limit = limit.min(total.saturating_sub(discard as usize));
        }
        let keep = limit.saturating_sub(start_skip);
        let base = pts.or(self.next_pts).unwrap_or(0);
        let first_pts = base + self.samples_to_ticks(start_skip as u64);
        // The fallback timestamp advances by the whole packet, not by the emitted part.
        let packet_ticks = self.samples_to_ticks(total as u64);
        self.next_pts = Some(base.saturating_add(packet_ticks));
        Ok(Plan {
            start_skip,
            keep,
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
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let parsed = parse_streams(&self.head, &packet.data)?;
        check_streams(&self.head, &parsed)?;
        let frames = parsed[0].frames.len();
        let frame_samples = parsed[0].toc.samples;
        let total = frames * frame_samples;
        for stream in &parsed {
            if stream.toc.mode != Mode::Celt {
                return Err(Error::Unsupported(
                    "Opus SILK and hybrid modes are not implemented yet".into(),
                ));
            }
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
        let plan = self.plan_details(&packet.data, packet.pts, packet.duration)?;
        let output_channels = usize::from(self.head.channels);
        let mut audio = Vec::with_capacity(total * output_channels);
        let mut decoded = Vec::with_capacity(self.celt.len());
        for frame in 0..frames {
            decoded.clear();
            for (stream, decoder) in self.celt.iter_mut().enumerate() {
                decoded.push(
                    decoder.decode_frame(parsed[stream].frames[frame].data, &parsed[stream].toc)?,
                );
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
                    audio.push(value * self.gain);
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
