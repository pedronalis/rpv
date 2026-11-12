//! FLAC (Free Lossless Audio Codec) decoder.
//!
//! The decoder implements the complete frame path used by Matroska `A_FLAC` tracks and native
//! `.flac` files: STREAMINFO, the frame header with CRC-8, CONSTANT/VERBATIM/FIXED/LPC
//! subframes, Rice and Rice2 residuals with partitions, wasted bits, all four channel
//! assignments and 4 to 32 bit samples. A frame whose CRC-16 does not match is replaced by
//! silence of the same length, so playback keeps its timeline.
//!
//! Valid output is bit exact against FFmpeg's `flac` decoder. The integration tests compare the
//! native integer samples of every frame with `ffmpeg -f framemd5`, using one oracle process per
//! file and the same sample format as the file (`s8`, `s16`, `s24` or `s32`).

#![forbid(unsafe_code)]

use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

mod bits;
mod demux;
mod file;
mod frame;
mod picture;

pub use demux::FlacDemuxer;
pub use file::FlacFile;
pub use frame::DecodedFrame;

use frame::FrameDecoder;
use rpv_core::StreamInfo as CoreStreamInfo;

/// Parsed FLAC `STREAMINFO` metadata block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub min_block_size: u16,
    pub max_block_size: u16,
    pub min_frame_size: u32,
    pub max_frame_size: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    /// Zero when the file did not declare a total (streaming).
    pub total_samples: u64,
    pub md5: [u8; 16],
}

impl StreamInfo {
    /// Parses a bare 34-byte STREAMINFO, a `fLaC`-prefixed metadata block or a Matroska
    /// CodecPrivate payload carrying the 34 bytes.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let body = if data.len() >= 4 && &data[..4] == b"fLaC" {
            if data.len() < 42 {
                return Err(Error::Invalid("short FLAC metadata".into()));
            }
            &data[8..42]
        } else if data.len() >= 34 {
            &data[..34]
        } else {
            return Err(Error::Invalid("short FLAC STREAMINFO".into()));
        };
        let max_block_size = u16::from_be_bytes([body[2], body[3]]);
        if !(16..=65535).contains(&max_block_size) {
            return Err(Error::Invalid("invalid FLAC max block size".into()));
        }
        let sample_rate =
            ((body[10] as u32) << 12) | ((body[11] as u32) << 4) | (body[12] as u32 >> 4);
        let channels = (((body[12] >> 1) & 0x07) + 1) as u16;
        let bits_per_sample = ((((body[12] & 0x01) as u32) << 4) | (body[13] >> 4) as u32) + 1;
        if sample_rate == 0 {
            return Err(Error::Invalid("FLAC without sample rate".into()));
        }
        if bits_per_sample < 4 {
            return Err(Error::Invalid("FLAC below 4 bits per sample".into()));
        }
        let total_samples = (((body[13] & 0x0f) as u64) << 32)
            | ((body[14] as u64) << 24)
            | ((body[15] as u64) << 16)
            | ((body[16] as u64) << 8)
            | body[17] as u64;
        let mut md5 = [0; 16];
        md5.copy_from_slice(&body[18..34]);
        Ok(Self {
            min_block_size: u16::from_be_bytes([body[0], body[1]]),
            max_block_size,
            min_frame_size: ((body[4] as u32) << 16) | ((body[5] as u32) << 8) | body[6] as u32,
            max_frame_size: ((body[7] as u32) << 16) | ((body[8] as u32) << 8) | body[9] as u32,
            sample_rate,
            channels,
            bits_per_sample,
            total_samples,
            md5,
        })
    }
}

/// Streaming FLAC decoder implementing [`rpv_core::AudioDecoder`].
///
/// Packets carry one FLAC frame, as Matroska `A_FLAC` stores them. A packet may also hold
/// several complete frames; the decoder walks all of them. Timestamps come from the packet, so
/// the demuxer remains the authority, and a missing timestamp continues from the previous frame.
pub struct Decoder {
    info: StreamInfo,
    frames: FrameDecoder,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder from the track's CodecPrivate (`STREAMINFO`).
    pub fn new(stream: &CoreStreamInfo) -> Result<Self> {
        Self::from_streaminfo(StreamInfo::parse(&stream.extradata)?, stream.time_base)
    }

    pub fn from_streaminfo(info: StreamInfo, time_base: Rational) -> Result<Self> {
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(Error::Invalid("invalid FLAC time base".into()));
        }
        let frames = FrameDecoder::new(info.clone())?;
        Ok(Self {
            info,
            frames,
            time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn streaminfo(&self) -> &StreamInfo {
        &self.info
    }

    /// Decodes every whole frame in `data`, returning the native integer samples and their
    /// timestamps. [`AudioDecoder::send`] uses this and converts to `f32`.
    pub fn decode_packet(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
    ) -> Result<Vec<(i64, DecodedFrame)>> {
        let mut offset = 0;
        let mut decoded_frames = Vec::new();
        let mut retained_samples: usize =
            self.pending.iter().map(|frame| frame.samples.len()).sum();
        let mut current_pts = pts.or(self.next_pts).unwrap_or(0);
        while offset + 2 <= data.len() && frame::is_sync(&data[offset..]) {
            if decoded_frames.len() + self.pending.len() >= 64
                || retained_samples >= 16 * 1024 * 1024
            {
                return Err(Error::Invalid("FLAC output queue limit".into()));
            }
            let (decoded, consumed) = self.frames.decode(&data[offset..])?;
            retained_samples = retained_samples.saturating_add(decoded.samples.len());
            let duration = self.duration(decoded.block_size as u64);
            decoded_frames.push((current_pts, decoded));
            current_pts = current_pts.saturating_add(duration);
            offset += consumed;
        }
        if decoded_frames.is_empty() {
            return Err(Error::Invalid("packet without a FLAC frame".into()));
        }
        self.next_pts = Some(current_pts);
        Ok(decoded_frames)
    }

    /// Converts a sample count to the stream time base, truncating like the FFmpeg bridge.
    fn duration(&self, samples: u64) -> i64 {
        let numerator = samples as i128 * self.time_base.den as i128;
        let denominator = self.info.sample_rate as i128 * self.time_base.num as i128;
        (numerator / denominator) as i64
    }

    fn audio_frame(&self, decoded: DecodedFrame, pts: i64) -> AudioFrame {
        let scale = (1u64 << (decoded.bits_per_sample - 1)) as f32;
        let samples = decoded
            .samples
            .iter()
            .map(|sample| *sample as f32 / scale)
            .collect();
        AudioFrame {
            pts,
            sample_rate: decoded.sample_rate,
            channels: decoded.channels,
            samples,
        }
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let frames = self.decode_packet(&packet.data, packet.pts)?;
        for (pts, decoded) in frames {
            self.pending.push_back(self.audio_frame(decoded, pts));
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}

#[cfg(test)]
mod output_budget_tests {
    use super::*;
    #[test]
    fn byte_budget_rejects_more_decoding_with_one_large_pending_frame() {
        let data = include_bytes!("../tests/data/tiny.flac");
        let info = StreamInfo::parse(data).unwrap();
        let mut decoder = Decoder::from_streaminfo(info, Rational { num: 1, den: 48000 }).unwrap();
        decoder.pending.push_back(AudioFrame {
            pts: 0,
            sample_rate: 48000,
            channels: 2,
            samples: vec![0.0; 16 * 1024 * 1024],
        });
        let mut offset = 4;
        loop {
            let last = data[offset] & 0x80 != 0;
            let size = (usize::from(data[offset + 1]) << 16)
                | (usize::from(data[offset + 2]) << 8)
                | usize::from(data[offset + 3]);
            offset += 4 + size;
            if last {
                break;
            }
        }
        assert!(decoder.decode_packet(&data[offset..], Some(0)).is_err());
        assert_eq!(decoder.pending.len(), 1);
    }
}
