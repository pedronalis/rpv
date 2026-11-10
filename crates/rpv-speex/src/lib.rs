//! Speex speech decoder (`speex`): narrowband (8 kHz), wideband (16 kHz) and ultra-wideband
//! (32 kHz) frames, every sub-mode of each layer, in-band intensity stereo and the
//! perceptual enhancer, which FFmpeg turns on by default.
//!
//! The stream parameters come from the 80-byte Speex header, which Ogg carries as its first
//! packet and Matroska and AVI as `WAVEFORMATEX` extradata (format tag `0xA109`). Without it
//! (FLV), the rate picks the mode, as in FFmpeg. A packet holds up to `frames_per_packet`
//! frames of 20 ms; a terminator or the end of the packet stops it early, and whole bytes
//! left after that are decoded again as further frames, as FFmpeg's decode loop does.
//!
//! The arithmetic follows FFmpeg's float `speexdec.c` operation by operation, single
//! precision where it is single and double where it is double, with the same libm, so the
//! output is FFmpeg's to the bit (see `tests/oracle.rs`). One deliberate difference: FFmpeg
//! writes the stereo expansion of every frame at a mono frame's stride, so a stereo packet
//! of several frames comes out overwritten; here each frame keeps its own place, which is
//! what the bit-stream means. FFmpeg's decoder conceals no lost frames; neither does this
//! one, and a damaged packet is an error that keeps the decoder state, as in FFmpeg.

#![forbid(unsafe_code)]
// Index loops mirror the reference decoder's order of evaluation.
#![allow(clippy::needless_range_loop)]

mod bits;
mod dsp;
mod nb;
mod sb;
#[doc(hidden)]
pub mod tables;

use bits::Bits;
use nb::Narrowband;
use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use sb::{Band, SubBand};
use std::collections::VecDeque;

/// The first eight bytes of a Speex header packet.
pub const MAGIC: &[u8; 8] = b"Speex   ";

pub(crate) fn invalid(message: &str) -> Error {
    Error::Invalid(format!("Speex: {message}"))
}

/// Whether `codec` is Speex.
pub fn is_speex(codec: &Codec) -> bool {
    matches!(codec, Codec::Other(name) if name == "speex")
}

/// The coded bandwidth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 8 kHz, 160-sample frames.
    Narrow,
    /// 16 kHz, 320-sample frames.
    Wide,
    /// 32 kHz, 640-sample frames.
    Ultra,
}

impl Mode {
    /// Samples per channel in one frame.
    pub fn frame_len(self) -> usize {
        match self {
            Self::Narrow => 160,
            Self::Wide => 320,
            Self::Ultra => 640,
        }
    }

    fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Narrow),
            1 => Some(Self::Wide),
            2 => Some(Self::Ultra),
            _ => None,
        }
    }
}

/// The fields of a Speex header that decoding needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub sample_rate: u32,
    pub mode: Mode,
    pub channels: u16,
    pub frames_per_packet: usize,
    pub vbr: bool,
    /// Header packets after the comment packet (Ogg).
    pub extra_headers: u32,
}

impl Header {
    /// Parses the header found at the first [`MAGIC`] inside `data` (FFmpeg searches for it
    /// too). Values FFmpeg rejects are [`Error::Invalid`]; a frame size that does not match
    /// the mode is [`Error::Unsupported`].
    pub fn parse(data: &[u8]) -> Result<Self> {
        let start = data
            .windows(MAGIC.len())
            .position(|w| w == MAGIC)
            .ok_or_else(|| invalid("no header"))?;
        let field = |offset: usize| -> Result<i32> {
            data.get(start + offset..start + offset + 4)
                .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| invalid("truncated header"))
        };
        let rate = field(36)?;
        if rate <= 0 {
            return Err(invalid("sample rate"));
        }
        let mode = u32::try_from(field(40)?)
            .ok()
            .and_then(Mode::from_id)
            .ok_or_else(|| invalid("mode"))?;
        if field(44)? != 4 {
            return Err(invalid("bit-stream version"));
        }
        let channels = field(48)?;
        if !(1..=2).contains(&channels) {
            return Err(invalid("channel count"));
        }
        let shift = u32::from(mode == Mode::Ultra);
        let frame_size = field(56)?;
        if frame_size < 160 << shift || frame_size > i32::MAX >> shift {
            return Err(invalid("frame size"));
        }
        let frame_size = (frame_size << shift).min(mode.frame_len() as i32);
        if frame_size as usize != mode.frame_len() {
            return Err(Error::Unsupported(format!(
                "Speex frame size {frame_size} in {mode:?} mode"
            )));
        }
        let frames = field(64)?;
        if frames <= 0 || frames > 64 || frames >= i32::MAX / channels / frame_size {
            return Err(invalid("frames per packet"));
        }
        Ok(Self {
            sample_rate: rate as u32,
            mode,
            channels: channels as u16,
            frames_per_packet: frames as usize,
            vbr: field(60)? != 0,
            extra_headers: field(68)?.max(0) as u32,
        })
    }

    /// The parameters FFmpeg assumes without a header: the mode from the rate (anything but
    /// 8 or 16 kHz is ultra-wideband) and up to 64 frames per packet.
    pub fn from_stream(sample_rate: u32, channels: u16) -> Result<Self> {
        if sample_rate == 0 || i32::try_from(sample_rate).is_err() {
            return Err(invalid("sample rate"));
        }
        if !(1..=2).contains(&channels) {
            return Err(invalid("channel count"));
        }
        Ok(Self {
            sample_rate,
            mode: match sample_rate {
                8000 => Mode::Narrow,
                16000 => Mode::Wide,
                _ => Mode::Ultra,
            },
            channels,
            frames_per_packet: 64,
            vbr: false,
            extra_headers: 0,
        })
    }
}

/// Intensity stereo parameters, updated by in-band messages.
pub(crate) struct Stereo {
    pub balance: f32,
    pub e_ratio: f32,
    smooth_left: f32,
    smooth_right: f32,
}

impl Default for Stereo {
    fn default() -> Self {
        Self {
            balance: 1.0,
            e_ratio: 0.5,
            smooth_left: 1.0,
            smooth_right: 1.0,
        }
    }
}

impl Stereo {
    /// Spreads a mono frame into interleaved left and right with smoothed channel gains.
    fn expand(&mut self, mono: &[f32], out: &mut Vec<f32>) {
        let e_right = 1.0 / (self.e_ratio * (1.0 + self.balance)).sqrt();
        let e_left = self.balance.sqrt() * e_right;
        let start = out.len();
        out.resize(start + 2 * mono.len(), 0.0);
        // FFmpeg expands in place from the last sample, so the smoothing runs backwards.
        for (i, &v) in mono.iter().enumerate().rev() {
            self.smooth_left = self.smooth_left * 0.98 + e_left * 0.02;
            self.smooth_right = self.smooth_right * 0.98 + e_right * 0.02;
            out[start + 2 * i] = self.smooth_left * v;
            out[start + 2 * i + 1] = self.smooth_right * v;
        }
    }
}

struct Layers {
    narrow: Narrowband,
    wide: Option<SubBand>,
    ultra: Option<SubBand>,
}

impl Layers {
    fn new(mode: Mode) -> Self {
        Self {
            narrow: Narrowband::default(),
            wide: (mode != Mode::Narrow).then(|| SubBand::new(Band::Wide)),
            ultra: (mode == Mode::Ultra).then(|| SubBand::new(Band::Ultra)),
        }
    }

    /// Decodes one frame into `out` (640 samples of scratch; the frame is at the start).
    fn decode(&mut self, bits: &mut Bits, out: &mut [f32], stereo: &mut Stereo) -> Result<()> {
        let narrow = &mut self.narrow;
        match (&mut self.wide, &mut self.ultra) {
            (None, _) => narrow.decode(bits, &mut out[..160], None, stereo),
            (Some(wide), None) => {
                let (low, high) = out[..320].split_at_mut(160);
                narrow.decode(bits, low, Some(high), stereo)?;
                wide.decode(bits, &mut out[..320], None, narrow.pi_gain, narrow.exc_rms)
            }
            (Some(wide), Some(ultra)) => {
                let (lower, saved) = out[..640].split_at_mut(320);
                let (low, high) = lower.split_at_mut(160);
                narrow.decode(bits, low, Some(high), stereo)?;
                wide.decode(bits, lower, Some(saved), narrow.pi_gain, narrow.exc_rms)?;
                ultra.decode(bits, &mut out[..640], None, wide.pi_gain, wide.exc_rms)
            }
        }
    }
}

/// The samples a packet produced (interleaved when stereo), and the error that stopped it
/// early, if any.
pub struct Decoded {
    pub samples: Vec<f32>,
    pub error: Option<Error>,
}

/// Streaming Speex decoder; one [`AudioFrame`] per packet.
pub struct Decoder {
    header: Header,
    layers: Box<Layers>,
    stereo: Stereo,
    scratch: Box<[f32; 640]>,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder from the stream's Speex header (extradata of 80 bytes or more, as
    /// FFmpeg requires) or, without one, from its rate and channel count.
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if !is_speex(&info.codec) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not Speex",
                info.codec
            )));
        }
        if info.time_base.num <= 0 || info.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        let header = if info.extradata.len() >= 80 {
            Header::parse(&info.extradata)?
        } else {
            Header::from_stream(info.sample_rate, info.channels)?
        };
        Ok(Self::with_header(header, info.time_base))
    }

    /// A decoder for `header`, with timestamps in `time_base`.
    pub fn with_header(header: Header, time_base: Rational) -> Self {
        Self {
            header,
            layers: Box::new(Layers::new(header.mode)),
            stereo: Stereo::default(),
            scratch: Box::new([0.0; 640]),
            time_base,
            next_pts: None,
            pending: VecDeque::new(),
        }
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn sample_rate(&self) -> u32 {
        self.header.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.header.channels
    }

    /// Samples per channel in one frame.
    pub fn frame_len(&self) -> usize {
        self.header.mode.frame_len()
    }

    /// Sub-modes of the last decoded frame: narrowband, then wideband and ultra-wideband
    /// layers when the mode has them (coverage checks in the tests).
    #[doc(hidden)]
    pub fn submodes(&self) -> [Option<usize>; 3] {
        let layers = &self.layers;
        [
            Some(layers.narrow.submode),
            layers.wide.as_ref().map(|l| l.submode),
            layers.ultra.as_ref().map(|l| l.submode),
        ]
    }

    /// One pass of FFmpeg's `speex_decode_frame` over `data`: up to `frames_per_packet`
    /// frames, then the bytes it consumed.
    fn decode_frames(&mut self, data: &[u8], out: &mut Vec<f32>) -> Result<usize> {
        let mut bits = Bits::new(data);
        let len = self.frame_len();
        let start = out.len();
        for _ in 0..self.header.frames_per_packet {
            if let Err(error) =
                self.layers
                    .decode(&mut bits, &mut self.scratch[..], &mut self.stereo)
            {
                out.truncate(start);
                return Err(error);
            }
            let frame = &self.scratch[..len];
            if self.header.channels == 2 {
                self.stereo.expand(frame, out);
            } else {
                out.extend_from_slice(frame);
            }
            if bits.left() < 5 || bits.show(5) == 15 {
                break;
            }
        }
        for v in &mut out[start..] {
            *v *= 1.0 / 32768.0;
        }
        Ok(bits.position().div_ceil(8))
    }

    /// Decodes every frame of a packet. As in FFmpeg, a frame that fails discards the frames
    /// of its pass; the samples of earlier passes are returned with the error.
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
            match self.decode_frames(&data[at..], &mut samples) {
                Ok(used) => at += used,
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
            *self.layers = Layers::new(self.header.mode);
            self.stereo = Stereo::default();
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
        let frames = samples / usize::from(self.header.channels);
        let ticks = frames as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.header.sample_rate));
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
                sample_rate: self.header.sample_rate,
                channels: self.header.channels,
                samples,
            });
        }
        error.map_or(Ok(()), Err)
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    /// Drops queued output. Like FFmpeg, whose Speex decoder has no flush, the codec state
    /// carries over.
    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}
