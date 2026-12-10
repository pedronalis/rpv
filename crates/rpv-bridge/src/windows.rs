//! Windows fallback for the temporary FFmpeg bridge.
//!
//! Cross-checking the workspace from Linux cannot provide Windows FFmpeg import libraries,
//! so this backend keeps the public API and reports [`Error::Unsupported`] instead of linking
//! the host FFmpeg. The real Windows build in phase 8 must replace it with the `ffmpeg`
//! backend once the target libraries and DLLs are part of the build.
use rpv_core::*;
use std::{
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};

const UNAVAILABLE: &str =
    "FFmpeg bridge is not built for Windows; phase 8 needs Windows FFmpeg import libraries";

fn unavailable<T>() -> Result<T> {
    Err(Error::Unsupported(UNAVAILABLE.into()))
}

/// Codec mapping used by the oracle tests; kept for API parity with the FFmpeg backend.
pub fn codec(name: &str) -> Codec {
    match name {
        "h264" => Codec::H264,
        "hevc" => Codec::Hevc,
        "av1" => Codec::Av1,
        "vp9" => Codec::Vp9,
        "vp8" => Codec::Vp8,
        "mpeg2video" => Codec::Mpeg2,
        "mpeg1video" => Codec::Mpeg1,
        "mpeg4" => Codec::Mpeg4Asp,
        "vc1" => Codec::Vc1,
        "theora" => Codec::Theora,
        "prores" => Codec::ProRes,
        "aac" => Codec::Aac,
        "ac3" => Codec::Ac3,
        "eac3" => Codec::Eac3,
        "dts" => Codec::Dts,
        "truehd" => Codec::TrueHd,
        "flac" => Codec::Flac,
        "opus" => Codec::Opus,
        "vorbis" => Codec::Vorbis,
        "mp2" => Codec::Mp2,
        "mp3" => Codec::Mp3,
        "alac" => Codec::Alac,
        "ass" | "ssa" => Codec::Ass,
        "subrip" | "srt" => Codec::Srt,
        "mov_text" => Codec::MovText,
        "hdmv_pgs_subtitle" => Codec::Pgs,
        "dvd_subtitle" => Codec::VobSub,
        "webvtt" => Codec::WebVtt,
        "dvb_subtitle" => Codec::DvbSub,
        "pcm_s16le" => Codec::Pcm,
        other => Codec::Other(other.into()),
    }
}

pub struct BridgeDemuxer {
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
}
impl BridgeDemuxer {
    pub fn open(_path: &Path) -> Result<Self> {
        unavailable()
    }
    pub fn from_bytes(_data: &[u8]) -> Result<Self> {
        unavailable()
    }
}
impl Demuxer for BridgeDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn duration(&self) -> Option<Duration> {
        None
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        unavailable()
    }
    fn seek(&mut self, _to: Duration, _mode: SeekMode) -> Result<()> {
        unavailable()
    }
}

/// Cover pictures need FFmpeg's image decoders; the player shows a plain frame instead.
pub fn decode_picture(_data: &[u8], _max: u32) -> Result<VideoFrame> {
    unavailable()
}

pub struct BridgeVideoDecoder;
impl BridgeVideoDecoder {
    pub fn new(_info: &StreamInfo) -> Result<Self> {
        unavailable()
    }
    pub fn finish(&mut self) -> Result<()> {
        unavailable()
    }
}
impl VideoDecoder for BridgeVideoDecoder {
    fn send(&mut self, _pkt: &Packet) -> Result<()> {
        unavailable()
    }
    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        unavailable()
    }
    fn flush(&mut self) {}
}

pub struct BridgeAudioDecoder;
impl BridgeAudioDecoder {
    pub fn with_coding(_info: &StreamInfo, _coding: AudioCoding) -> Result<Self> {
        unavailable()
    }
    pub fn new(_info: &StreamInfo) -> Result<Self> {
        unavailable()
    }
    pub fn finish(&mut self) -> Result<()> {
        unavailable()
    }
}
impl AudioDecoder for BridgeAudioDecoder {
    fn send(&mut self, _pkt: &Packet) -> Result<()> {
        unavailable()
    }
    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        unavailable()
    }
    fn flush(&mut self) {}
}

/// No oracle checksum is available without the Windows bridge. Fail explicitly
/// so a checksum worker cannot publish a successful empty digest.
pub fn md5(_data: &[u8]) -> String {
    panic!("MD5 unavailable without the Windows FFmpeg bridge")
}

/// Monotonic process clock in nanoseconds, the same unit Vulkan present timing expects.
///
/// The FFmpeg backend asks `av_gettime_relative`; Windows uses the process epoch because
/// Rust's `Instant` is monotonic and only differences of these values are consumed.
pub fn monotonic_ns() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    #[test]
    fn unavailable_md5_cannot_publish_a_successful_empty_digest() {
        assert!(std::panic::catch_unwind(|| super::md5(b"different frame")).is_err());
    }
}
