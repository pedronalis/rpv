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
            _ => Box::new(rpv_bridge::BridgeDemuxer::open(path)?),
        },
    )
}
