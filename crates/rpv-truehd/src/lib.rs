//! TrueHD and MLP lossless audio decoder.
//!
//! `rpv-truehd` decodes the lossless MLP and TrueHD bitstreams found on Blu-ray remuxes,
//! including the 8-channel presentation of Dolby Atmos. The fourth Atmos substream carries
//! object metadata, not PCM, and is ignored exactly like the reference decoder: the audio
//! output is the 8-channel (or the widest available 5.1/2.0) presentation. Object rendering is
//! out of scope.
//!
//! Output is bit exact against FFmpeg's `mlp`/`truehd` decoders: every filter, matrix, noise
//! generator and packing shift follows the same fixed-point operations. [`DecodedFrame`] keeps
//! integers in FFmpeg's `s16`/`s32` scale (24-bit values for streams wider than 16 bits);
//! [`AudioDecoder`] scales them to `f32` in `-1.0..=1.0` with that same scale.
//!
//! `#![forbid(unsafe_code)]`, no external dependencies. Every allocation is bounded by the
//! format maximums (160 samples per access unit, 8 channels, 8 matrices, 4 substreams).

#![forbid(unsafe_code)]
#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]

mod bits;
mod crc;
mod decode;
mod huff;
mod tables;

pub use decode::DecodedFrame;
use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

/// Length in bytes of the access unit starting at `data[0]`, if the length field is usable.
pub fn access_unit_length(data: &[u8]) -> Option<usize> {
    if data.len() < 2 {
        return None;
    }
    let raw = u16::from_be_bytes([data[0], data[1]]);
    let length = ((raw & 0x0fff) as usize) * 2;
    (length >= 4).then_some(length)
}

/// TrueHD/MLP decoder implementing the workspace audio contract.
pub struct Decoder {
    inner: decode::Decoder,
    time_base: Rational,
    queue: VecDeque<(AudioFrame, u64)>,
    received_mask: u64,
    next_pts: i64,
    sample_rate: u32,
    channels: u16,
}

impl Decoder {
    /// Builds a decoder from an `rpv-core` stream. Both `Codec::TrueHd` and the Matroska
    /// `A_MLP` name (`Codec::Other("mlp")`) are accepted.
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        Self::from_codec(&stream.codec, stream.time_base)
    }

    pub fn from_codec(codec: &Codec, time_base: Rational) -> Result<Self> {
        let is_truehd = match codec {
            Codec::TrueHd => true,
            Codec::Other(name) if name == "mlp" => false,
            other => return Err(Error::Unsupported(format!("not MLP/TrueHD: {other:?}"))),
        };
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(Error::Invalid("invalid MLP time base".into()));
        }
        Ok(Self {
            inner: decode::Decoder::new(is_truehd),
            time_base,
            queue: VecDeque::new(),
            received_mask: 0,
            next_pts: 0,
            sample_rate: 0,
            channels: 0,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.max(self.inner.sample_rate())
    }

    /// Speaker mask in decoded native channel order.
    pub fn channel_mask(&self) -> u64 {
        self.received_mask
    }

    pub fn channels(&self) -> u16 {
        if self.channels != 0 {
            self.channels
        } else {
            self.inner.channels() as u16
        }
    }

    /// Number of CRC, parity and lossless checks that failed so far.
    pub fn integrity_failures(&self) -> u64 {
        self.inner.integrity_failures()
    }

    /// Decodes one complete access unit and returns its native integer samples.
    pub fn decode_access_unit(&mut self, data: &[u8]) -> Result<Option<DecodedFrame>> {
        let frame = self.inner.decode_access_unit(data)?;
        if let Some(frame) = &frame {
            self.sample_rate = frame.sample_rate;
            self.channels = frame.channels;
        }
        Ok(frame)
    }

    /// Decodes every complete access unit in `data` and queues the resulting audio frames.
    fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let base = pts.unwrap_or(self.next_pts);
        let mut pos = 0usize;
        let mut consumed = 0i64;

        while pos + 2 <= data.len() {
            if self.queue.len() >= 64
                || self
                    .queue
                    .iter()
                    .map(|(frame, _)| frame.samples.len())
                    .sum::<usize>()
                    >= 16 * 1024 * 1024
            {
                return Err(Error::Invalid("TrueHD output queue limit".into()));
            }
            let Some(length) = access_unit_length(&data[pos..]) else {
                break;
            };
            if length > data.len() - pos {
                break;
            }
            let unit = &data[pos..pos + length];
            match self.inner.decode_access_unit(unit)? {
                Some(frame) => {
                    self.sample_rate = frame.sample_rate;
                    self.channels = frame.channels;
                    let channels = frame.channels.max(1) as usize;
                    let count = frame.samples.len() / channels;
                    let scale = if frame.bits_per_sample > 16 {
                        1.0 / 8_388_608.0
                    } else {
                        1.0 / 32_768.0
                    };
                    let samples = frame
                        .samples
                        .iter()
                        .map(|value| *value as f32 * scale)
                        .collect();
                    let frame_pts =
                        base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
                    self.queue.push_back((
                        AudioFrame {
                            pts: frame_pts,
                            sample_rate: frame.sample_rate,
                            channels: frame.channels,
                            samples,
                        },
                        self.inner.channel_mask(),
                    ));
                    consumed += count as i64;
                }
                None => {
                    // A unit without valid stream parameters produces no audio.
                }
            }
            pos += length;
        }

        self.next_pts = base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
        Ok(())
    }

    /// Decodes every complete access unit in `data` and returns the resulting audio frames.
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<AudioFrame>> {
        self.send_packet(data, pts)?;
        Ok(self
            .queue
            .drain(..)
            .map(|(frame, _)| frame)
            .collect::<Vec<_>>())
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.is_empty() {
            return Ok(());
        }
        self.send_packet(&pkt.data, pkt.pts)
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.queue.pop_front().map(|(frame, mask)| {
            self.received_mask = mask;
            frame
        }))
    }

    fn flush(&mut self) {
        self.inner.flush();
        self.queue.clear();
        self.next_pts = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_unit_length_reads_twelve_bits() {
        assert_eq!(access_unit_length(&[0x22, 0x38]), Some(1136));
        assert_eq!(access_unit_length(&[0x00, 0x00]), None);
        assert_eq!(access_unit_length(&[0x00]), None);
    }

    #[test]
    fn rejects_other_codecs() {
        assert!(Decoder::from_codec(&Codec::Flac, Rational { num: 1, den: 48000 }).is_err());
        assert!(Decoder::from_codec(&Codec::TrueHd, Rational { num: 0, den: 1 }).is_err());
    }
}
