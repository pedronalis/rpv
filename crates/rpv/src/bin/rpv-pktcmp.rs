use rpv_core::Demuxer;
use std::{collections::HashSet, path::Path, process::ExitCode};
fn compare(path: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let mut bridge = rpv_bridge::BridgeDemuxer::open(path)?;
    let mut own: Box<dyn Demuxer> = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mkv" | "mka" | "webm") => Box::new(rpv_mkv::MkvDemuxer::open(path)?),
        Some("mp4" | "m4v" | "m4a" | "mov") => Box::new(rpv_mp4::Mp4Demuxer::open(path)?),
        Some("ogg" | "oga" | "ogv" | "opus" | "spx") => Box::new(rpv_ogg::OggDemuxer::open(path)?),
        Some("ts" | "m2ts" | "mts") => Box::new(rpv_ts::TsDemuxer::open(path)?),
        _ => return Err("no native demuxer for this container".into()),
    };
    // FFmpeg exposes data streams it cannot map to rpv-core, and returns their packets; the
    // native demuxer drops them, so they are not part of the packet comparison.
    let bridge_streams: HashSet<u32> = bridge.streams().iter().map(|s| s.index).collect();
    let mut count = 0;
    loop {
        let bridge_packet = loop {
            match bridge.read_packet()? {
                Some(packet) if !bridge_streams.contains(&packet.stream) => continue,
                other => break other,
            }
        };
        match (own.read_packet()?, bridge_packet) {
            (None, None) => return Ok(count),
            (Some(a), Some(b)) => {
                if (
                    a.stream,
                    a.pts,
                    a.dts,
                    a.data.len(),
                    rpv_bridge::md5(&a.data),
                ) != (
                    b.stream,
                    b.pts,
                    b.dts,
                    b.data.len(),
                    rpv_bridge::md5(&b.data),
                ) {
                    return Err(format!(
                        "packet {count}: native=({},{:?},{:?},{},{}) bridge=({},{:?},{:?},{},{})",
                        a.stream,
                        a.pts,
                        a.dts,
                        a.data.len(),
                        rpv_bridge::md5(&a.data),
                        b.stream,
                        b.pts,
                        b.dts,
                        b.data.len(),
                        rpv_bridge::md5(&b.data)
                    )
                    .into());
                }
            }
            _ => return Err(format!("different packet counts after {count}").into()),
        }
        count += 1;
    }
}
fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("uso: rpv-pktcmp <arquivo>");
        return ExitCode::from(2);
    };
    match compare(Path::new(&path)) {
        Ok(count) => {
            println!("{count} pacotes idênticos (stream, PTS, DTS, tamanho e hash)");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rpv-pktcmp: {e}");
            ExitCode::FAILURE
        }
    }
}
