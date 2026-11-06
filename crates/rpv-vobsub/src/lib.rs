//! VobSub (DVD subtitle) decoder.
//!
//! The format has two files: an `.idx` index with the subtitle timestamps, the
//! palette and the `size:` of the video, and an `.sub` file that stores the SPU
//! payloads inside an MPEG program stream. Matroska stores both halves in one
//! track: `S_VOBSUB` packets are the SPU payloads and CodecPrivate is the text
//! header of the `.idx` (the `size:` and `palette:` lines).
//!
//! [`Idx`] parses the index text, [`SubFile`] reassembles one SPU from the
//! MPEG-PS bytes and [`Decoder`] turns an SPU into the same rectangle shape
//! `rpv-pgs` uses: one RGBA bitmap with its top-left position. The decoders are
//! deliberately independent crates; the shared shape is duplicated here to
//! avoid a dependency between subtitle formats.
//!
//! Decoding follows FFmpeg's `dvdsubdec.c` bit for bit on valid streams:
//!
//! - 2-bit RLE, interleaved as two fields (odd rows first), and the 8-bit RLE
//!   used by HD-DVD subpictures;
//! - `SP_DCSQ` commands for display start/end, colormap, alpha, area, offsets,
//!   forced/menu flag and the HD palette/contrast commands;
//! - the palette from the `.idx` converted with the limited-range BT.601 integer
//!   math FFmpeg uses;
//! - transparent border cropping, except for menu (forced) subpictures.
//!
//! Damaged input degrades to a missing subtitle, never a panic. An SPU whose
//! command offset points past the available bytes but inside the declared size
//! is cached and completed by the next packet, exactly like FFmpeg's decoder.

#![forbid(unsafe_code)]

mod idx;
mod mpegps;
mod spu;

pub use idx::{CustomColors, Idx, IdxEntry, IdxStream, decode_idx_sub};
pub use mpegps::SubFile;
pub use spu::Decoder;

use rpv_core::Packet;

/// A decoded subtitle bitmap in RGBA, with the position of its top-left pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// `width * height` pixels, four bytes each, in R, G, B, A order.
    pub rgba: Vec<u8>,
    /// Forced-narrative flag, set for a menu subpicture (`0x00` command).
    pub forced: bool,
}

/// One subtitle: the rectangles to draw, and when they stop being displayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplaySet {
    /// PTS in the stream time base, as delivered by the demuxer.
    pub pts: i64,
    /// Start of the display, in milliseconds relative to `pts`, like FFmpeg's
    /// `AVSubtitle::start_display_time`.
    pub start_display_time: u32,
    /// End of the display, in milliseconds relative to `pts`, like FFmpeg's
    /// `AVSubtitle::end_display_time`.
    pub end_display_time: u32,
    pub rects: Vec<Rect>,
}

/// Decodes a packet that carries one SPU (the Matroska `S_VOBSUB` case).
#[must_use]
pub fn decode_packet(decoder: &mut Decoder, packet: &Packet) -> Option<DisplaySet> {
    decoder.decode_packet(packet)
}
