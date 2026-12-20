//! DTS Coherent Acoustics and DTS-HD decoder.
//!
//! The crate decodes the backward-compatible 16/14-bit core of DTS, DTS-ES,
//! DTS 96/24 and DTS-HD streams: frame headers, subband ADPCM and VQ, joint
//! intensity coding, LFE interpolation and the 32-band QMF synthesis bank.
//! The core XCh, XXCH and X96 extensions are decoded when present, and the
//! DTS-HD Master Audio XLL extension is reconstructed losslessly.
//!
//! XLL output is bit exact against the reference decoder in integer form:
//! [`Decoder::decode_packet_s32`] returns FFmpeg's `s16`/`s32` samples before
//! the float conversion, and [`AudioDecoder`] scales those integers to `f32`.
//! Plain core playback uses the floating point synthesis bank, exactly like
//! FFmpeg's default float output.
//!
//! Known limits: the 96 kHz core extension (X96) is synthesized with the
//! fixed-point bank only, so its float output is not bit comparable with
//! FFmpeg's float path; XLL streams with more than two channel-set levels of
//! hierarchical downmix and 16-bit two-band 192 kHz frames are decoded but not
//! yet bit exact (the ordinary 5.1/7.1, XCh, XXCH and 96 kHz XLL cases are).
//!
//! `#![forbid(unsafe_code)]`, no external dependencies. Every allocation is
//! bounded by the format maximums.

#![forbid(unsafe_code)]
#![allow(non_upper_case_globals, dead_code)]
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

mod bits;
mod decode;
mod exss;
mod fixed;
mod fixed_tables;
mod huff;
mod imdct;
mod tables;
mod xll;

use rpv_core::{AudioDecoder, AudioFrame, Packet, Result, StreamInfo};
use std::collections::VecDeque;

pub use decode::{Downmix, Header, normalize, parse_header};
pub use exss::Asset;

const CORE_SYNC: u32 = 0x7FFE_8001;
const SUBSTREAM_SYNC: u32 = 0x6458_2025;
const EXT_XLL: u32 = 0x200;

/// One losslessly decoded frame with its native integer samples.
#[derive(Clone, Debug)]
pub struct IntFrame {
    pub pts: i64,
    pub sample_rate: u32,
    pub channels: u16,
    pub storage_bits: u32,
    /// Interleaved samples in FFmpeg's output scale (s16 or 24-bit s32).
    pub samples: Vec<i32>,
}

/// DTS core and DTS-HD decoder state.
pub struct Decoder {
    inner: Box<decode::CoreDecoder>,
    xll: xll::XllDecoder,
    queue: VecDeque<(AudioFrame, u64)>,
    int_queue: VecDeque<IntFrame>,
    time_base: rpv_core::Rational,
    sample_rate: u32,
    next_pts: i64,
    core_only: bool,
    fixed_core: bool,
    decoded_mask: u64,
    received_mask: u64,
}

impl Decoder {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: decode::CoreDecoder::new(),
            xll: xll::XllDecoder::new(),
            queue: VecDeque::new(),
            int_queue: VecDeque::new(),
            time_base: stream.time_base,
            sample_rate: stream.sample_rate,
            next_pts: 0,
            core_only: false,
            fixed_core: false,
            decoded_mask: 0,
            received_mask: 0,
        })
    }

    /// Speaker mask in decoded native channel order, including XLL extensions.
    pub fn channel_mask(&self) -> u64 {
        self.received_mask
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.inner.channels()
    }

    /// Decode only the backward-compatible core, like FFmpeg's `core_only`.
    pub fn set_core_only(&mut self, on: bool) {
        self.core_only = on;
    }

    /// Force the fixed-point core synthesis (FFmpeg's bitexact mode) for
    /// core-only streams.
    pub fn set_fixed_core(&mut self, on: bool) {
        self.fixed_core = on;
    }

    /// Downmix matrix declared in the last decoded frame's auxiliary data.
    pub fn declared_downmix(&self) -> Option<&Downmix> {
        self.inner.downmix.as_ref()
    }

    /// Decode a packet and return its audio frames.
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<AudioFrame>> {
        let result = self.send_packet(data, pts);
        self.int_queue.clear();
        result?;
        Ok(self.queue.drain(..).map(|(frame, _)| frame).collect())
    }

    /// Decode a packet and return the lossless frames with integer samples.
    pub fn decode_packet_s32(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<IntFrame>> {
        let result = self.send_packet(data, pts);
        self.queue.clear();
        result?;
        Ok(self.int_queue.drain(..).collect())
    }

    fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        let queued = (self.queue.len(), self.int_queue.len());
        let result = self.decode_frames(data, pts);
        if result.is_err() {
            // An error cannot leave partial PCM from this packet for a later call.
            // Preserve earlier send() output that the caller has not received yet.
            self.queue.truncate(queued.0);
            self.int_queue.truncate(queued.1);
        }
        result
    }

    fn decode_frames(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
        if data.len() < 18 {
            return Ok(());
        }
        let Some(buf) = normalize_from(data) else {
            return Ok(());
        };
        let base = pts.unwrap_or(self.next_pts);
        let mut pos = 0usize;
        let mut consumed = 0i64;
        while pos + 18 <= buf.len() {
            if self.queue.len() >= 64
                || self
                    .queue
                    .iter()
                    .map(|(frame, _)| frame.samples.len())
                    .sum::<usize>()
                    >= 16 * 1024 * 1024
            {
                return Err(rpv_core::Error::Invalid("DTS output queue limit".into()));
            }
            let marker = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
            if marker != CORE_SYNC {
                if marker == SUBSTREAM_SYNC
                    && let Ok(frame) = exss::parse(&buf[pos..])
                {
                    pos += frame.size.max(1);
                    continue;
                }
                match find_core_sync(&buf[pos + 1..]) {
                    Some(next) => {
                        pos += 1 + next;
                        continue;
                    }
                    None => break,
                }
            }
            let header = match parse_header(&buf[pos..]) {
                Ok(h) => h,
                Err(_) => break,
            };
            let frame_size = header.frame_size as usize;
            if frame_size > buf.len() - pos {
                break;
            }
            let core_data = &buf[pos..pos + frame_size];
            self.inner.parse_core_frame(core_data)?;

            let aligned = (frame_size + 3) & !3;
            let mut exss_frame = None;
            if !self.core_only {
                let exss_start = pos + aligned;
                if exss_start + 4 <= buf.len()
                    && u32::from_be_bytes([
                        buf[exss_start],
                        buf[exss_start + 1],
                        buf[exss_start + 2],
                        buf[exss_start + 3],
                    ]) == SUBSTREAM_SYNC
                    && let Ok(frame) = exss::parse(&buf[exss_start..])
                {
                    exss_frame = Some((exss_start, frame));
                }
            }

            let frame_pts = base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
            let nsamples = if self.core_only {
                self.produce_core(frame_pts)?
            } else if let Some((exss_start, exss)) = &exss_frame {
                let asset = exss.asset.clone();
                let exss_slice = &buf[*exss_start..*exss_start + exss.size];
                let xll_present = asset.extension_mask & EXT_XLL != 0 && asset.xll_size != 0;
                self.inner.parse_core_extensions(
                    core_data,
                    Some(exss_slice),
                    &asset,
                    xll_present,
                )?;
                if xll_present {
                    self.produce_xll(frame_pts, exss_slice, &asset)?
                } else {
                    self.produce_core(frame_pts)?
                }
            } else {
                self.inner
                    .parse_core_extensions(core_data, None, &Asset::default(), false)?;
                self.produce_core(frame_pts)?
            };

            consumed += nsamples as i64;
            pos += if let Some((_, exss)) = &exss_frame {
                aligned + exss.size
            } else {
                frame_size
            };
            // Some containers pad the substream; skip a stray EXSS sync.
            if pos + 4 <= buf.len()
                && u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]])
                    == SUBSTREAM_SYNC
            {
                match exss::parse(&buf[pos..]) {
                    Ok(frame) => pos += frame.size,
                    Err(_) => break,
                }
            }
        }
        self.sample_rate = self.inner.sample_rate().max(self.sample_rate);
        self.next_pts = base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
        Ok(())
    }

    fn produce_xll(&mut self, pts: i64, exss_data: &[u8], asset: &Asset) -> Result<usize> {
        let end = (asset.xll_offset + asset.xll_size).min(exss_data.len());
        if asset.xll_offset >= end {
            return self.produce_core(pts);
        }
        let xll_data = &exss_data[asset.xll_offset..end];
        let x96 = match self.xll.probe_frequency(xll_data, asset) {
            Ok(freq) => freq == 96000 && self.inner.sample_rate() == 48000,
            Err(_) => false,
        };
        let core = match self.inner.filter_core_fixed(x96) {
            Ok(core) => core,
            Err(_) => return self.produce_core(pts),
        };
        match self.xll.decode(xll_data, asset, Some(&core)) {
            Ok(decoded) => {
                self.sample_rate = decoded.sample_rate;
                self.decoded_mask = decoded.channel_mask;
                let channels = decoded.channels.max(1) as usize;
                let nsamples = decoded.samples.len() / channels;
                let scale = if decoded.storage_bits > 16 {
                    1.0 / 2_147_483_648.0
                } else {
                    1.0 / 32_768.0
                };
                let float: Vec<f32> = decoded.samples.iter().map(|v| *v as f32 * scale).collect();
                self.push_float(pts, float, channels);
                self.int_queue.push_back(IntFrame {
                    pts,
                    sample_rate: decoded.sample_rate,
                    channels: decoded.channels,
                    storage_bits: decoded.storage_bits,
                    samples: decoded.samples,
                });
                Ok(nsamples)
            }
            Err(_err) => {
                // Fall back to the fixed-point core, as FFmpeg does.
                let nsamples = core.nsamples;
                let order = core.channel_order();
                let channels = order.len().max(1);
                let mut float = Vec::with_capacity(nsamples * channels);
                for n in 0..nsamples {
                    for &spkr in &order {
                        if let Some(plane) = &core.samples[spkr] {
                            float.push(plane[n] as f32 / 2_147_483_648.0);
                        }
                    }
                }
                self.decoded_mask = self.inner.wav_channel_mask();
                self.push_float(pts, float, channels);
                Ok(nsamples)
            }
        }
    }

    fn produce_core(&mut self, pts: i64) -> Result<usize> {
        self.decoded_mask = self.inner.wav_channel_mask();
        if self.fixed_core {
            let core = self.inner.filter_core_fixed(false)?;
            let nsamples = core.nsamples;
            let order = core.channel_order();
            let channels = order.len().max(1);
            let mut float = Vec::with_capacity(nsamples * channels);
            let mut ints = Vec::with_capacity(nsamples * channels);
            for n in 0..nsamples {
                for &spkr in &order {
                    if let Some(plane) = &core.samples[spkr] {
                        let s32 = plane[n].wrapping_mul(256);
                        float.push(s32 as f32 / 2_147_483_648.0);
                        ints.push(s32);
                    }
                }
            }
            self.int_queue.push_back(IntFrame {
                pts,
                sample_rate: self.sample_rate,
                channels: channels as u16,
                storage_bits: 24,
                samples: ints,
            });
            self.push_float(pts, float, channels);
            return Ok(nsamples);
        }
        let x96 = self.inner.has_x96();
        let (samples, nsamples, channels) = self.inner.filter_frame()?;
        self.sample_rate = self.inner.sample_rate() << usize::from(x96);
        self.push_float(pts, samples, channels);
        Ok(nsamples)
    }

    fn push_float(&mut self, pts: i64, samples: Vec<f32>, channels: usize) {
        self.queue.push_back((
            AudioFrame {
                pts,
                sample_rate: self.sample_rate,
                channels: channels as u16,
                samples,
            },
            self.decoded_mask,
        ));
    }
}

fn find_core_sync(data: &[u8]) -> Option<usize> {
    if data.len() < 4 {
        return None;
    }
    data.windows(4)
        .position(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]) == CORE_SYNC)
}

fn normalize_from(data: &[u8]) -> Option<std::borrow::Cow<'_, [u8]>> {
    for offset in 0..data.len().saturating_sub(3).min(4096) {
        if let Some(buf) = decode::normalize_cow(&data[offset..]) {
            return Some(buf);
        }
        if find_core_sync(&data[offset..]) == Some(0) {
            return decode::normalize_cow(&data[offset..]);
        }
    }
    None
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.is_empty() {
            return Ok(());
        }
        let result = self.send_packet(&pkt.data, pkt.pts);
        self.int_queue.clear();
        result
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
        self.int_queue.clear();
        self.next_pts = 0;
    }
}

#[cfg(test)]
mod output_lifetime_tests {
    use super::*;

    fn stream() -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Audio,
            codec: rpv_core::Codec::Dts,
            time_base: rpv_core::Rational { num: 1, den: 48000 },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: vec![],
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels: 6,
        }
    }
    const FIXTURE: &[u8] = include_bytes!("../tests/data/surround.dts");

    #[test]
    fn byte_budget_rejects_more_decoding_with_one_large_pending_frame() {
        let mut decoder = Decoder::new(&stream()).unwrap();
        decoder.push_float(0, vec![0.0; 16 * 1024 * 1024], 6);
        assert!(decoder.decode_frames(FIXTURE, Some(0)).is_err());
        assert_eq!(decoder.queue.len(), 1);
    }

    #[test]
    fn float_api_does_not_retain_unused_integer_pcm() {
        let mut decoder = Decoder::new(&stream()).unwrap();
        decoder.set_fixed_core(true);
        for _ in 0..8 {
            assert_eq!(decoder.decode_packet(FIXTURE, None).unwrap().len(), 6);
            assert!(
                decoder.int_queue.is_empty(),
                "unused integer PCM accumulates per packet"
            );
        }
    }
    #[test]
    fn integer_api_does_not_retain_unused_float_pcm() {
        let mut decoder = Decoder::new(&stream()).unwrap();
        decoder.set_fixed_core(true);
        for _ in 0..8 {
            assert_eq!(decoder.decode_packet_s32(FIXTURE, None).unwrap().len(), 6);
            assert!(
                decoder.queue.is_empty(),
                "unused float PCM accumulates per packet"
            );
        }
    }
    #[test]
    fn trait_send_receive_does_not_retain_unused_integer_pcm() {
        let mut decoder = Decoder::new(&stream()).unwrap();
        decoder.set_fixed_core(true);
        let packet = Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: None,
            keyframe: true,
            data: FIXTURE.to_vec(),
        };
        for _ in 0..8 {
            decoder.send(&packet).unwrap();
            let mut count = 0;
            while decoder.receive().unwrap().is_some() {
                count += 1;
            }
            assert_eq!(count, 6);
            assert!(
                decoder.int_queue.is_empty(),
                "trait output retains a second PCM copy"
            );
        }
    }

    fn partially_invalid_packet() -> Vec<u8> {
        let mut packet = FIXTURE[..2048].to_vec();
        packet[1024 + 18..].fill(0xff);
        packet
    }

    #[test]
    fn failed_packet_cannot_retain_partial_pcm_in_either_api() {
        let bad = partially_invalid_packet();
        for integers in [false, true] {
            let mut decoder = Decoder::new(&stream()).unwrap();
            decoder.set_fixed_core(true);
            for _ in 0..4 {
                let failed = if integers {
                    decoder.decode_packet_s32(&bad, None).is_err()
                } else {
                    decoder.decode_packet(&bad, None).is_err()
                };
                assert!(failed, "second AU must be rejected");
                assert!(
                    decoder.queue.is_empty() && decoder.int_queue.is_empty(),
                    "failed packet retained PCM"
                );
            }
            let count = if integers {
                decoder.decode_packet_s32(FIXTURE, None).unwrap().len()
            } else {
                decoder.decode_packet(FIXTURE, None).unwrap().len()
            };
            assert_eq!(
                count, 6,
                "recovery emitted frames from an earlier failed packet"
            );
        }
    }

    #[test]
    fn trait_error_discards_only_that_packets_partial_output() {
        let mut decoder = Decoder::new(&stream()).unwrap();
        decoder.set_fixed_core(true);
        let mut packet = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: FIXTURE.to_vec(),
        };
        decoder.send(&packet).unwrap();
        packet.data = partially_invalid_packet();
        for _ in 0..4 {
            assert!(decoder.send(&packet).is_err());
            assert_eq!(
                decoder.queue.len(),
                6,
                "error erased earlier output or appended partial PCM"
            );
            assert!(decoder.int_queue.is_empty());
        }
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 6);
        packet.data = FIXTURE.to_vec();
        decoder.send(&packet).unwrap();
        let mut recovered = 0;
        while decoder.receive().unwrap().is_some() {
            recovered += 1;
        }
        assert_eq!(recovered, 6);
    }
}
