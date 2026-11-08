use rpv_core::{Codec, Demuxer};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::Path,
    process::{Command, ExitCode},
};

/// FFmpeg reports the same MPEG audio / LATM stream under different names depending on the
/// probing stage, so those spellings are accepted here.
fn same_codec(a: &Codec, b: &Codec) -> bool {
    a == b
        || matches!((a, b),
            (Codec::Aac, Codec::Other(name)) | (Codec::Other(name), Codec::Aac)
                if name == "aac_latm")
        || matches!((a, b), (Codec::Mp2 | Codec::Mp3, Codec::Mp2 | Codec::Mp3))
        || matches!((a, b),
            (Codec::Mp2 | Codec::Mp3, Codec::Other(name))
                | (Codec::Other(name), Codec::Mp2 | Codec::Mp3)
                if name == "mp2")
}

fn ffprobe_bin() -> OsString {
    if let Some(path) = std::env::var_os("RPV_FFPROBE") {
        return path;
    }
    // Windows has no /usr/bin; rely on ffprobe.exe from PATH (or RPV_FFPROBE).
    if cfg!(windows) {
        "ffprobe".into()
    } else {
        "/usr/bin/ffprobe".into()
    }
}

/// Metadata FFmpeg derives by probing one stream.
struct FfStream {
    kind: String,
    width: u32,
    height: u32,
    sample_rate: u32,
    channels: u16,
}

fn ffprobe_streams(path: &Path) -> Result<HashMap<u32, FfStream>, Box<dyn std::error::Error>> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=index,codec_type,width,height,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    // The default writer prints one `key=value` block per stream, and a TS with a program
    // lists the same streams twice (program stream list and global stream list); the map
    // keeps one entry per raw index.
    let mut streams: HashMap<u32, FfStream> = HashMap::new();
    let mut current: Option<(u32, FfStream)> = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key == "index" {
            if let Some((index, stream)) = current.take() {
                streams.insert(index, stream);
            }
            let Some(index) = value.parse().ok() else {
                continue;
            };
            current = Some((
                index,
                FfStream {
                    kind: String::new(),
                    width: 0,
                    height: 0,
                    sample_rate: 0,
                    channels: 0,
                },
            ));
            continue;
        }
        let Some((_, stream)) = current.as_mut() else {
            continue;
        };
        match key {
            "codec_type" => stream.kind = value.to_string(),
            "width" => stream.width = value.parse().unwrap_or(0),
            "height" => stream.height = value.parse().unwrap_or(0),
            "sample_rate" => stream.sample_rate = value.parse().unwrap_or(0),
            "channels" => stream.channels = u16::try_from(value.parse().unwrap_or(0)).unwrap_or(0),
            _ => {}
        }
    }
    if let Some((index, stream)) = current {
        streams.insert(index, stream);
    }
    Ok(streams)
}

fn is_probed_container(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("ts" | "m2ts" | "mts" | "ps" | "vob" | "mpg" | "mpeg" | "evo" | "m2p" | "sub")
    )
}

/// Compares the picture size and audio parameters of every TS/PS stream with `/usr/bin/ffprobe`.
///
/// Streams are paired by position with the bridge, whose `index` is the raw FFmpeg stream index.
/// Data/subtitle streams carry no size, so only video and audio rows are checked.
fn compare_probe_metadata(
    path: &Path,
    own: &dyn Demuxer,
    bridge: &rpv_bridge::BridgeDemuxer,
) -> Result<usize, Box<dyn std::error::Error>> {
    if !is_probed_container(path) {
        return Ok(0);
    }
    let expected = ffprobe_streams(path)?;
    let mut checked = 0usize;
    for (own_stream, bridge_stream) in own.streams().iter().zip(bridge.streams()) {
        let Some(reference) = expected.get(&bridge_stream.index) else {
            continue;
        };
        let label = format!(
            "{}: stream {} ({:?})",
            path.display(),
            own_stream.index,
            own_stream.codec
        );
        match reference.kind.as_str() {
            "video" => {
                if (own_stream.width, own_stream.height) != (reference.width, reference.height) {
                    return Err(format!(
                        "{label}: {}x{} vs ffprobe {}x{}",
                        own_stream.width, own_stream.height, reference.width, reference.height
                    )
                    .into());
                }
                checked += 1;
            }
            "audio" => {
                if (own_stream.sample_rate, own_stream.channels)
                    != (reference.sample_rate, reference.channels)
                {
                    return Err(format!(
                        "{label}: {} Hz {} ch vs ffprobe {} Hz {} ch",
                        own_stream.sample_rate,
                        own_stream.channels,
                        reference.sample_rate,
                        reference.channels
                    )
                    .into());
                }
                checked += 1;
            }
            _ => {}
        }
    }
    Ok(checked)
}

fn compare(path: &Path) -> Result<(usize, usize), Box<dyn std::error::Error>> {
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
    let metadata = compare_probe_metadata(path, own.as_ref(), &bridge)?;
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
            (None, None) => return Ok((count, metadata)),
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
        Ok((count, metadata)) => {
            println!(
                "{count} pacotes idênticos (codec, idioma, stream, PTS, DTS, tamanho e hash); \
                 {metadata} faixas com largura, altura, taxa e canais iguais ao ffprobe"
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rpv-pktcmp: {e}");
            ExitCode::FAILURE
        }
    }
}
