#![allow(dead_code)]
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Error, Result, StreamKind, VideoDecoder, VideoFrame};
use std::path::Path;

/// Feed complete access units, draining output between sends. A whole film is
/// not one send: the public decoder deliberately limits retained output.
pub fn decode(path: &Path, mut output: impl FnMut(VideoFrame) -> Result<()>) -> Result<()> {
    let mut demux = BridgeDemuxer::open(path)?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .ok_or_else(|| Error::Invalid("no HEVC video stream".into()))?
        .clone();
    let mut decoder = rpv_hevcsw::Decoder::new(&info)?;
    while let Some(packet) = demux.read_packet()? {
        if packet.stream != info.index {
            continue;
        }
        decoder.send(&packet)?;
        while let Some(frame) = decoder.receive()? {
            output(frame)?;
        }
    }
    decoder.drain()?;
    while let Some(frame) = decoder.receive()? {
        output(frame)?;
    }
    Ok(())
}
