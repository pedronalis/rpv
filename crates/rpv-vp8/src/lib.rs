//! Software VP8 decoder: parser, reconstruction and loop filtering.
#![forbid(unsafe_code)]
#![allow(
    clippy::manual_memcpy,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]
mod bool;
mod decoder;
mod filter;
mod frame;
mod header;
mod idct;
mod predict;
mod tables;

pub use decoder::Decoder;
use rpv_core::{Packet, Result, VideoDecoder, VideoFrame};

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        self.decode(&pkt.data, pkt.pts.unwrap_or(0))
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(Decoder::receive(self))
    }

    fn flush(&mut self) {
        Decoder::flush(self);
    }
}
