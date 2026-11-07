use rpv_core::{Codec, Demuxer};
use std::{collections::HashMap, path::Path, process::ExitCode};

/// FFmpeg reports the same MPEG audio / LATM stream under two names depending on the
/// probing stage, so both spellings are accepted here.
fn same_codec(a: &Codec, b: &Codec) -> bool {
    a == b
        || matches!((a, b),
            (Codec::Aac, Codec::Other(name)) | (Codec::Other(name), Codec::Aac)
                if name == "aac_latm")
        || matches!((a, b),
            (Codec::Mp3, Codec::Other(name)) | (Codec::Other(name), Codec::Mp3)
                if name == "mp2")
}

fn compare(path: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let mut bridge = rpv_bridge::BridgeDemuxer::open(path)?;
    let mut own: Box<dyn Demuxer> = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("avi" | "divx") => Box::new(rpv_avi::AviDemuxer::open(path)?),
        Some("mkv" | "mka" | "webm") => Box::new(rpv_mkv::MkvDemuxer::open(path)?),
        Some("mp4" | "m4v" | "m4a" | "mov") => Box::new(rpv_mp4::Mp4Demuxer::open(path)?),
        Some("ogg" | "oga" | "ogv" | "opus" | "spx") => Box::new(rpv_ogg::OggDemuxer::open(path)?),
        Some("ts" | "m2ts" | "mts") => Box::new(rpv_ts::TsDemuxer::open(path)?),
        Some("ps" | "vob" | "mpg" | "mpeg" | "evo" | "m2p" | "sub") => {
            Box::new(rpv_ps::PsDemuxer::open(path)?)
        }
        Some("flv") => Box::new(rpv_flv::FlvDemuxer::open(path)?),
        Some("asf" | "wmv" | "wma") => Box::new(rpv_asf::AsfDemuxer::open(path)?),
        _ => return Err("no native demuxer for this container".into()),
    };
    // The bridge drops FFmpeg streams it cannot map to rpv-core but keeps their raw indices,
    // so streams are paired by position and packets are translated back to native indices.
    if own.streams().len() != bridge.streams().len() {
        return Err(format!(
            "stream count: native={} bridge={}",
            own.streams().len(),
            bridge.streams().len()
        )
        .into());
    }
    let mut bridge_to_own = HashMap::new();
    for (own_stream, bridge_stream) in own.streams().iter().zip(bridge.streams()) {
        if own_stream.kind != bridge_stream.kind
            || !same_codec(&own_stream.codec, &bridge_stream.codec)
            || own_stream.language != bridge_stream.language
            || own_stream.time_base != bridge_stream.time_base
        {
            return Err(format!(
                "stream {}: native=({:?},{:?},{:?},{:?}) bridge[index {}]=({:?},{:?},{:?},{:?})",
                own_stream.index,
                own_stream.kind,
                own_stream.codec,
                own_stream.language,
                own_stream.time_base,
                bridge_stream.index,
                bridge_stream.kind,
                bridge_stream.codec,
                bridge_stream.language,
                bridge_stream.time_base
            )
            .into());
        }
        bridge_to_own.insert(bridge_stream.index, own_stream.index);
    }
    let mut count = 0;
    loop {
        let bridge_packet = loop {
            match bridge.read_packet()? {
                Some(mut packet) => match bridge_to_own.get(&packet.stream) {
                    Some(&stream) => {
                        packet.stream = stream;
                        break Some(packet);
                    }
                    None => continue,
                },
                None => break None,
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
            println!("{count} pacotes idênticos (codec, idioma, stream, PTS, DTS, tamanho e hash)");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rpv-pktcmp: {e}");
            ExitCode::FAILURE
        }
    }
}
