//! AC-3 and E-AC-3 audio decoder.
//!
//! Implements the full decoding path of ATSC A/52 / ETSI TS 102 366 used by
//! Matroska (`A_AC3`/`A_EAC3`), MP4 (`ac-3`/`ec-3`) and MPEG-TS streams:
//! syncinfo and BSI, exponent strategies and differential decoding, the
//! coupling and rematrixing tools, bit allocation and masking, grouped
//! mantissas with dither, block switching and the O(M log M) FFT form of the
//! 512/256-point IMDCT, and E-AC-3 independent/dependent substreams with AHT
//! and spectral extension.
//!
//! Channels are delivered in FFmpeg's native order for the stream layout, at
//! the original channel count (no downmix). A dependent substream that follows
//! an independent frame is merged through the custom channel map, which is how
//! the 7.1 superframes (including an AC-3 5.1 core with an E-AC-3 extension)
//! reach eight channels. Dynamic range is applied exactly like FFmpeg's
//! default `-drc_scale 1`; dialogue normalisation is not applied because
//! FFmpeg only does it when a target level is requested.
//!
//! `#![forbid(unsafe_code)]`, no external dependencies.

#![forbid(unsafe_code)]
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]
#![allow(clippy::manual_range_contains, clippy::type_complexity)]

mod bits;
mod decode;
mod eac3_tables;
mod imdct;
mod tables;

use rpv_core::{AudioDecoder, AudioFrame, Packet, Result, StreamInfo};
use std::collections::VecDeque;

pub use decode::{Header, find_sync, parse_header};

/// AC-3/E-AC-3 decoder state.
pub struct Decoder {
    inner: decode::Decoder,
    queue: VecDeque<(AudioFrame, u64)>,
    received_mask: u64,
}

impl Decoder {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: decode::Decoder::new(stream)?,
            queue: VecDeque::new(),
            received_mask: 0,
        })
    }

    /// Speaker mask associated with the last frame returned by receive.
    pub fn channel_mask(&self) -> u64 {
        self.received_mask
    }

    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    /// Decode a complete packet (one or more frames).
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<Vec<AudioFrame>> {
        self.inner.send_packet(data, pts)?;
        Ok(self.inner.take_frames())
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.is_empty() {
            return Ok(());
        }
        match self.inner.send_packet(&pkt.data, pkt.pts) {
            Ok(()) => Ok(()),
            Err(rpv_core::Error::Eof) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        if self.queue.is_empty() {
            self.queue = self.inner.take_frames_with_layout().into();
        }
        Ok(self.queue.pop_front().map(|(frame, mask)| {
            self.received_mask = mask;
            frame
        }))
    }

    fn flush(&mut self) {
        self.inner.flush();
        self.queue.clear();
    }
}
