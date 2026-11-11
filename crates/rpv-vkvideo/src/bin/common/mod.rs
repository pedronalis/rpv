use rpv_core::{Demuxer, Result};
use std::path::Path;
pub fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    Ok(
        match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "mkv" | "webm" => Box::new(rpv_mkv::MkvDemuxer::open(path)?),
            "mp4" | "mov" => Box::new(rpv_mp4::Mp4Demuxer::open(path)?),
            // The player's own transport-stream demuxer, so Blu-ray/TV
            // recordings are decoded without FFmpeg in the path.
            "ts" | "m2ts" | "mts" => Box::new(rpv_ts::TsDemuxer::open(path)?),
            _ => Box::new(rpv_bridge::BridgeDemuxer::open(path)?),
        },
    )
}
