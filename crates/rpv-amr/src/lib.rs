//! AMR-NB and AMR-WB speech decoders (`amr_nb`, `amr_wb`), plus a `.amr` storage demuxer.
//!
//! Packets carry frames in the RFC 4867 storage format: a header octet (frame type in bits
//! 3 to 6, quality bit 2) and the class-ordered payload. A packet may hold several frames,
//! as MP4 samples often do; each decodes to 20 ms of mono audio, 160 samples at 8 kHz for
//! AMR-NB and 320 at 16 kHz for AMR-WB.
//!
//! Speech frames (all eight NB modes, 4.75 to 12.2 kbit/s, and all nine WB modes, 6.60 to
//! 23.85 kbit/s) follow FFmpeg's `amrnb`/`amrwb` float decoders, including their evaluation
//! order and single/double precision mix, so the output matches FFmpeg's to the last bits
//! (see `tests/oracle.rs`). Frame loss is handled as FFmpeg does: an NB frame with the
//! quality bit cleared is decoded normally, an NB `NO_DATA` frame or a reserved frame type
//! is an error that produces no samples, and a WB `NO_DATA` or bad-quality frame produces
//! 20 ms of silence. An error inside a packet drops the rest of that packet, again like
//! FFmpeg; the decoder state is kept.
//!
//! FFmpeg does not decode SID frames. Here they generate comfort noise as specified by
//! 3GPP TS 26.092 (NB) and TS 26.193 (WB): the noise spectrum and level come from the SID
//! parameters (or, for a first SID, from the last eight speech frames), are interpolated
//! between updates, and `NO_DATA` (and, for WB, lost or bad) frames inside a silence period
//! continue the noise. The speech decoder then resumes from the state the reference resets
//! it to. The noise uses the reference's pseudo-random generators but is evaluated in
//! floating point: its level stays within 0.5 dB of the fixed-point reference on every
//! frame (see `tests/dtx.rs`), the waveform is not bit exact. Outside a silence period,
//! `NO_DATA` keeps FFmpeg's behaviour above.

#![forbid(unsafe_code)]
// Index loops mirror the reference decoder's order of evaluation.
#![allow(clippy::needless_range_loop)]

#[doc(hidden)]
pub mod acelp_tables;
/// CELP filters and vector helpers, shared with the WMA Voice decoder in `rpv-wma`.
#[doc(hidden)]
pub mod celp;
mod demux;
mod nb;
#[doc(hidden)]
pub mod nb_tables;
mod wb;
#[doc(hidden)]
pub mod wb_tables;

pub use demux::{AmrDemuxer, is_amr};
use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

/// AMR narrowband or wideband.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    Narrow,
    Wide,
}

impl Band {
    /// The band of an `amr_nb` / `amr_wb` stream.
    pub fn of(codec: &Codec) -> Option<Self> {
        match codec {
            Codec::Other(name) if name == "amr_nb" => Some(Self::Narrow),
            Codec::Other(name) if name == "amr_wb" => Some(Self::Wide),
            _ => None,
        }
    }

    pub fn codec_name(self) -> &'static str {
        match self {
            Self::Narrow => "amr_nb",
            Self::Wide => "amr_wb",
        }
    }

    pub fn sample_rate(self) -> u32 {
        match self {
            Self::Narrow => 8000,
            Self::Wide => 16000,
        }
    }

    /// Samples in one 20 ms frame.
    pub fn frame_len(self) -> usize {
        match self {
            Self::Narrow => nb::FRAME,
            Self::Wide => wb::FRAME,
        }
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("AMR: {message}"))
}

enum Channel {
    Narrow(Box<nb::Channel>),
    Wide(Box<wb::Channel>),
}

/// The samples a packet produced, and the error that stopped it early, if any.
pub struct Decoded {
    pub samples: Vec<f32>,
    pub error: Option<Error>,
}

/// Streaming AMR decoder; one [`AudioFrame`] per packet.
pub struct Decoder {
    band: Band,
    channel: Channel,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder for a mono `amr_nb` or `amr_wb` stream. Other codecs, more than one
    /// channel and sample rates other than the band's are [`Error::Unsupported`].
    pub fn new(info: &StreamInfo) -> Result<Self> {
        let band = Band::of(&info.codec)
            .ok_or_else(|| Error::Unsupported(format!("codec {:?} is not AMR", info.codec)))?;
        if info.channels > 1 {
            return Err(Error::Unsupported("multichannel AMR".into()));
        }
        if info.sample_rate != 0 && info.sample_rate != band.sample_rate() {
            return Err(Error::Unsupported(format!(
                "AMR at {} Hz",
                info.sample_rate
            )));
        }
        if info.time_base.num <= 0 || info.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        Ok(Self {
            band,
            channel: Self::fresh(band),
            time_base: info.time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    fn fresh(band: Band) -> Channel {
        match band {
            Band::Narrow => Channel::Narrow(Box::default()),
            Band::Wide => Channel::Wide(Box::default()),
        }
    }

    pub fn band(&self) -> Band {
        self.band
    }

    pub fn sample_rate(&self) -> u32 {
        self.band.sample_rate()
    }

    /// Samples in one frame.
    pub fn frame_len(&self) -> usize {
        self.band.frame_len()
    }

    /// Decodes every frame of a packet in order. As in FFmpeg, the first frame that fails
    /// ends the packet: the samples before it are returned with the error.
    pub fn decode_packet(&mut self, data: &[u8]) -> Decoded {
        let mut samples = Vec::new();
        if data.is_empty() {
            return Decoded {
                samples,
                error: Some(invalid("empty packet")),
            };
        }
        let mut at = 0;
        while at < data.len() {
            let result = match &mut self.channel {
                Channel::Narrow(channel) => channel.decode_frame(&data[at..], &mut samples),
                Channel::Wide(channel) => channel.decode_frame(&data[at..], &mut samples),
            };
            match result {
                Ok(consumed) => at += consumed,
                Err(error) => {
                    return Decoded {
                        samples,
                        error: Some(error),
                    };
                }
            }
        }
        if samples.iter().any(|s| !s.is_finite()) {
            // A runaway filter: start over rather than emit or keep non-finite state.
            self.channel = Self::fresh(self.band);
            return Decoded {
                samples: Vec::new(),
                error: Some(invalid("non-finite output")),
            };
        }
        Decoded {
            samples,
            error: None,
        }
    }

    fn duration(&self, samples: usize) -> i64 {
        let ticks = samples as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.band.sample_rate()));
        ticks.clamp(0, i128::from(i64::MAX)) as i64
    }
}

impl AudioDecoder for Decoder {
    /// Decodes a packet; frames decoded before an error are queued before the error returns.
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let Decoded { samples, error } = self.decode_packet(&packet.data);
        if !samples.is_empty() {
            let pts = packet.pts.or(self.next_pts).unwrap_or(0);
            self.next_pts = Some(pts.saturating_add(self.duration(samples.len())));
            self.pending.push_back(AudioFrame {
                pts,
                sample_rate: self.band.sample_rate(),
                channels: 1,
                samples,
            });
        }
        error.map_or(Ok(()), Err)
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    /// Drops queued output. Like FFmpeg, whose AMR decoders have no flush, the codec
    /// state carries over.
    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}
