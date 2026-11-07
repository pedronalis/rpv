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
    inner: decode::CoreDecoder,
    xll: xll::XllDecoder,
    queue: VecDeque<AudioFrame>,
    int_queue: VecDeque<IntFrame>,
    time_base: rpv_core::Rational,
    sample_rate: u32,
    next_pts: i64,
    core_only: bool,
    fixed_core: bool,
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
        })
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
        self.send_packet(data, pts)?;
        Ok(self.queue.drain(..).collect())
    }

    /// Decode a packet and return the lossless frames with integer samples.
    pub fn decode_packet_s32(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<IntFrame>> {
        self.send_packet(data, pts)?;
        Ok(self.int_queue.drain(..).collect())
    }

    fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<()> {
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
                self.push_float(pts, float, channels);
                Ok(nsamples)
            }
        }
    }

    fn produce_core(&mut self, pts: i64) -> Result<usize> {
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
        if self.inner.has_x96() {
            let core = self.inner.filter_core_fixed(true)?;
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
            self.push_float(pts, float, channels);
            return Ok(nsamples);
        }
        let (samples, nsamples, channels) = self.inner.filter_frame()?;
        self.sample_rate = self.inner.sample_rate();
        self.push_float(pts, samples, channels);
        Ok(nsamples)
    }

    fn push_float(&mut self, pts: i64, samples: Vec<f32>, channels: usize) {
        self.queue.push_back(AudioFrame {
            pts,
            sample_rate: self.sample_rate,
            channels: channels as u16,
            samples,
        });
    }
}

fn find_core_sync(data: &[u8]) -> Option<usize> {
    if data.len() < 4 {
        return None;
    }
    data.windows(4)
        .position(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]) == CORE_SYNC)
}

fn normalize_from(data: &[u8]) -> Option<Vec<u8>> {
    for offset in 0..data.len().saturating_sub(3).min(4096) {
        if let Some(buf) = normalize(&data[offset..]) {
            return Some(buf);
        }
        if find_core_sync(&data[offset..]) == Some(0) {
            return normalize(&data[offset..]);
        }
    }
    None
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.is_empty() {
            return Ok(());
        }
        self.send_packet(&pkt.data, pkt.pts)
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.queue.pop_front())
    }

    fn flush(&mut self) {
        self.inner.flush();
        self.queue.clear();
        self.int_queue.clear();
        self.next_pts = 0;
    }
}
