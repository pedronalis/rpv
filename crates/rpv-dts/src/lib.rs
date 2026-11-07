//! DTS Coherent Acoustics core decoder.
//!
//! The crate decodes the backward-compatible 16/14-bit core of DTS, DTS-ES,
//! DTS 96/24 and DTS-HD streams: frame headers, subband ADPCM and VQ, joint
//! intensity coding, LFE interpolation and the 32-band QMF synthesis bank.
//! DTS-HD extension sub-streams (XLL/XBR/LBR) and the core XCh/XXCH/X96
//! extension data are skipped, so a DTS-HD MA or DTS:X stream plays as its
//! backward-compatible core, which is documented behaviour rather than an
//! error. The auxiliary-data downmix matrix is parsed and exposed through
//! [`Decoder::declared_downmix`]; like the FFmpeg oracle, the decoder does not
//! apply it unless a stereo request is made, and its output keeps the native
//! channel layout.
//!
//! `#![forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(non_upper_case_globals, dead_code)]
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

mod bits;
mod decode;
mod huff;
mod imdct;
mod tables;

use rpv_core::{AudioDecoder, AudioFrame, Packet, Result, StreamInfo};
use std::collections::VecDeque;

pub use decode::{Downmix, Header, normalize, parse_header};

/// DTS core decoder state.
pub struct Decoder {
    inner: decode::CoreDecoder,
    queue: VecDeque<AudioFrame>,
    time_base: rpv_core::Rational,
    sample_rate: u32,
    next_pts: i64,
}

impl Decoder {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: decode::CoreDecoder::new(),
            queue: VecDeque::new(),
            time_base: stream.time_base,
            sample_rate: stream.sample_rate,
            next_pts: 0,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.inner.channels()
    }

    /// Downmix matrix declared in the last decoded frame's auxiliary data.
    pub fn declared_downmix(&self) -> Option<&Downmix> {
        self.inner.downmix.as_ref()
    }

    /// Decode a packet that contains one or more complete core frames.
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<AudioFrame>> {
        self.send_packet(data, pts)?;
        Ok(self.queue.drain(..).collect())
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
            if u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]])
                != 0x7FFE_8001
            {
                // Skip extension sub-streams: look for the next core sync.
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
            let (samples, nsamples, channels) =
                self.inner.decode_frame(&buf[pos..pos + frame_size])?;
            let sample_rate = self.inner.sample_rate();
            if sample_rate != 0 {
                self.sample_rate = sample_rate;
            }
            let frame_pts = base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
            self.queue.push_back(AudioFrame {
                pts: frame_pts,
                sample_rate: self.sample_rate,
                channels: channels as u16,
                samples,
            });
            consumed += nsamples as i64;
            pos += frame_size;
            if pos + 4 <= buf.len()
                && u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]])
                    == 0x6458_2025
            {
                match find_core_sync(&buf[pos + 4..]) {
                    Some(next) => pos += 4 + next,
                    None => break,
                }
            }
        }
        self.next_pts = base + consumed * self.time_base.den / self.sample_rate.max(1) as i64;
        Ok(())
    }
}

fn find_core_sync(data: &[u8]) -> Option<usize> {
    if data.len() < 4 {
        return None;
    }
    data.windows(4)
        .position(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]) == 0x7FFE_8001)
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
    }
}
