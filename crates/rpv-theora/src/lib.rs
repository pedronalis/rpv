//! Software Theora and VP3 video decoder.
//!
//! Header parsing, superblock/fragment coding, DC prediction, half-pixel
//! motion compensation, loop filter and the VP3 integer inverse transform.
#![forbid(unsafe_code)]

mod bits;
mod decode;
mod huffman;
mod idct;
mod tables;

pub use decode::Decoder;

use rpv_core::{Packet, Result, VideoDecoder, VideoFrame};

impl VideoDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        self.send_packet(&packet.data, packet.pts.unwrap_or(0))
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.take_frame())
    }

    fn flush(&mut self) {
        self.reset();
    }
}

impl Decoder {
    pub fn take_frame(&mut self) -> Option<VideoFrame> {
        if self.has_frame() {
            let pts = self.packet_pts();
            self.clear_frame();
            Some(self.make_frame(pts))
        } else {
            None
        }
    }
}
