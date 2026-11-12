//! The last resort for formats without a native path.
//!
//! With the `ffmpeg` feature these are the `rpv-bridge` backends, which link the host
//! FFmpeg. Without it (the default) the same names stand for backends that can never be
//! built: every fallback site then ends in a clean `Unsupported` error that names the codec
//! or container, and the player binary links no libav*.
use rpv_core::{Codec, Error};

#[cfg(not(feature = "ffmpeg"))]
pub(crate) use absent::*;
#[cfg(feature = "ffmpeg")]
pub(crate) use rpv_bridge::{
    BridgeAudioDecoder, BridgeDemuxer, BridgeVideoDecoder, decode_picture,
};

/// How the error of a build without FFmpeg starts.
pub(crate) const WITHOUT_FFMPEG: &str = "formato não suportado sem FFmpeg";

/// Adds why the native path refused to the error of a missing FFmpeg fallback; any other
/// error passes unchanged.
pub(crate) fn because(error: Error, reason: &str) -> Error {
    match error {
        Error::Unsupported(message) if message.starts_with(WITHOUT_FFMPEG) => {
            Error::Unsupported(format!("{message} ({reason})"))
        }
        other => other,
    }
}

/// The codec as FFmpeg would name it in a message.
#[cfg_attr(feature = "ffmpeg", allow(dead_code))]
pub(crate) fn codec_name(codec: &Codec) -> String {
    match codec {
        Codec::Other(name) => name.clone(),
        other => format!("{other:?}").to_lowercase(),
    }
}

#[cfg(not(feature = "ffmpeg"))]
mod absent {
    use super::{WITHOUT_FFMPEG, codec_name};
    use rpv_core::*;
    use std::{convert::Infallible, path::Path, time::Duration};

    fn refuse<T>(what: String) -> Result<T> {
        Err(Error::Unsupported(format!("{WITHOUT_FFMPEG}: {what}")))
    }

    pub(crate) struct BridgeDemuxer(Infallible);
    impl BridgeDemuxer {
        pub fn open(path: &Path) -> Result<Self> {
            let extension = path
                .extension()
                .map(|e| format!(" .{}", e.to_string_lossy()))
                .unwrap_or_default();
            refuse(format!("contêiner{extension}"))
        }
    }
    impl Demuxer for BridgeDemuxer {
        fn streams(&self) -> &[StreamInfo] {
            match self.0 {}
        }
        fn attachments(&self) -> &[Attachment] {
            match self.0 {}
        }
        fn duration(&self) -> Option<Duration> {
            match self.0 {}
        }
        fn read_packet(&mut self) -> Result<Option<Packet>> {
            match self.0 {}
        }
        fn seek(&mut self, _to: Duration, _mode: SeekMode) -> Result<()> {
            match self.0 {}
        }
    }

    pub(crate) fn decode_picture(data: &[u8], _max: u32) -> Result<VideoFrame> {
        let mime = rpv_core::cover::image_mime(data).unwrap_or("desconhecida");
        refuse(format!("imagem de capa {mime}"))
    }

    pub(crate) struct BridgeVideoDecoder(Infallible);
    impl BridgeVideoDecoder {
        pub fn new(info: &StreamInfo) -> Result<Self> {
            refuse(format!(
                "vídeo {} {}x{}",
                codec_name(&info.codec),
                info.width,
                info.height
            ))
        }
        pub fn finish(&mut self) -> Result<()> {
            match self.0 {}
        }
    }
    impl VideoDecoder for BridgeVideoDecoder {
        fn send(&mut self, _packet: &Packet) -> Result<()> {
            match self.0 {}
        }
        fn receive(&mut self) -> Result<Option<VideoFrame>> {
            match self.0 {}
        }
        fn flush(&mut self) {
            match self.0 {}
        }
    }

    pub(crate) struct BridgeAudioDecoder(Infallible);
    impl BridgeAudioDecoder {
        pub fn with_coding(info: &StreamInfo, _coding: AudioCoding) -> Result<Self> {
            refuse(format!(
                "áudio {} com {} canais",
                codec_name(&info.codec),
                info.channels
            ))
        }
        pub fn finish(&mut self) -> Result<()> {
            match self.0 {}
        }
    }
    impl AudioDecoder for BridgeAudioDecoder {
        fn send(&mut self, _packet: &Packet) -> Result<()> {
            match self.0 {}
        }
        fn receive(&mut self) -> Result<Option<AudioFrame>> {
            match self.0 {}
        }
        fn flush(&mut self) {
            match self.0 {}
        }
    }
}
