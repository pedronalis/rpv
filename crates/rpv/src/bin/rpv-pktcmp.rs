use rpv_core::{Codec, Demuxer, Rational, StreamInfo, StreamKind};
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

fn is_ogg(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("ogg" | "oga" | "ogv" | "opus" | "spx")
    )
}

type Signature = (StreamKind, Codec, Rational, u32, u32, u32, u16);

fn signature(info: &StreamInfo) -> Signature {
    (
        info.kind,
        info.codec.clone(),
        info.time_base,
        info.width,
        info.height,
        info.sample_rate,
        info.channels,
    )
}

fn to_ticks(seconds: f64, tb: Rational) -> i64 {
    if tb.num <= 0 || tb.den <= 0 || !seconds.is_finite() {
        return 0;
    }
    (seconds * tb.den as f64 / tb.num as f64).round() as i64
}

struct OracleLink {
    streams: Vec<StreamInfo>,
    packets: Vec<rpv_core::Packet>,
}

/// FFmpeg's Ogg demuxer refuses codec/rate/channel changes and resets timestamps on a chain, so a
/// chained file is compared one link at a time: each link is a complete FFmpeg input, and the
/// expected global timestamps are the per-link timestamps shifted by the sum of the previous links.
/// Packet bytes, sizes, per-link PTS/DTS and stream metadata still come from FFmpeg.
fn compare_ogg_chain(
    path: &Path,
    own: &mut rpv_ogg::OggDemuxer,
) -> Result<(usize, usize, usize, f64), Box<dyn std::error::Error>> {
    let ranges = own.link_ranges();
    if ranges.len() < 2 {
        return Err("not a chained Ogg file".into());
    }
    let bytes = std::fs::read(path)?;
    let mut links = Vec::with_capacity(ranges.len());
    for (index, &(start, end)) in ranges.iter().enumerate() {
        let Some(data) = bytes.get(start as usize..end as usize) else {
            return Err(
                format!("{path:?}: link {index} range {start}..{end} outside the file").into(),
            );
        };
        let mut bridge = rpv_bridge::BridgeDemuxer::from_bytes(data)
            .map_err(|e| format!("{path:?}: link {index} bridge open: {e:?}"))?;
        let streams = bridge.streams().to_vec();
        let mut packets = Vec::new();
        while let Some(packet) = bridge.read_packet()? {
            packets.push(packet);
        }
        links.push(OracleLink { streams, packets });
    }
    let mut seen: Vec<(Signature, usize, u32)> = Vec::new();
    let mut public: Vec<StreamInfo> = Vec::new();
    let mut expected = Vec::new();
    let mut offset = 0.0f64;
    let mut total = 0.0f64;
    for (link_index, link) in links.iter().enumerate() {
        let mut used: Vec<u32> = Vec::new();
        let mut groups = [0usize; 3];
        let mut map: HashMap<u32, (u32, Rational, i64)> = HashMap::new();
        for info in &link.streams {
            let kind = match info.kind {
                StreamKind::Video => 0,
                StreamKind::Audio => 1,
                StreamKind::Subtitle => 2,
            };
            let group = groups[kind];
            groups[kind] += 1;
            let wanted = signature(info);
            let global = match seen.iter().find(|(signature, track, public)| {
                *signature == wanted && *track == group && !used.contains(public)
            }) {
                Some((_, _, public)) => *public,
                None => {
                    let global = public.len() as u32;
                    seen.push((wanted.clone(), group, global));
                    let mut copy = info.clone();
                    copy.index = global;
                    public.push(copy);
                    global
                }
            };
            used.push(global);
            map.insert(
                info.index,
                (global, info.time_base, to_ticks(offset, info.time_base)),
            );
        }
        for packet in &link.packets {
            let Some(&(stream, _, start)) = map.get(&packet.stream) else {
                return Err(format!(
                    "{path:?}: link {link_index} bridge packet on unknown stream {}",
                    packet.stream
                )
                .into());
            };
            expected.push(rpv_core::Packet {
                stream,
                pts: packet.pts.map(|value| value.saturating_add(start)),
                dts: packet.dts.map(|value| value.saturating_add(start)),
                duration: packet.duration,
                keyframe: packet.keyframe,
                data: packet.data.clone(),
            });
        }
        // Playback length of this link: the end of the last packet of each stream.
        let mut end = 0.0f64;
        for info in &link.streams {
            let last = link
                .packets
                .iter()
                .rfind(|packet| packet.stream == info.index);
            let seconds = match last {
                Some(packet) => {
                    let ticks = packet
                        .pts
                        .map(|pts| pts.saturating_add(packet.duration.unwrap_or(0)))
                        .or(packet
                            .dts
                            .map(|dts| dts.saturating_add(packet.duration.unwrap_or(0))));
                    ticks.map_or(0.0, |ticks| {
                        ticks as f64 * info.time_base.num as f64 / info.time_base.den as f64
                    })
                }
                None => 0.0,
            };
            if seconds.is_finite() {
                end = end.max(seconds);
            }
        }
        total += end;
        offset += end;
    }
    let native = own.streams();
    if native.len() != public.len() {
        return Err(format!(
            "{path:?}: stream count: native={} chain oracle={}",
            native.len(),
            public.len()
        )
        .into());
    }
    for (a, b) in native.iter().zip(&public) {
        if a.index != b.index
            || a.kind != b.kind
            || !same_codec(&a.codec, &b.codec)
            || a.time_base != b.time_base
            || a.extradata != b.extradata
            || a.width != b.width
            || a.height != b.height
            || a.sample_rate != b.sample_rate
            || a.channels != b.channels
            || a.language != b.language
            || a.title != b.title
        {
            return Err(format!(
                "{path:?}: stream {}: native=({:?},{:?},{:?},{}x{},{} Hz,{} ch) chain oracle=({:?},{:?},{:?},{}x{},{} Hz,{} ch)",
                a.index,
                a.kind,
                a.codec,
                a.time_base,
                a.width,
                a.height,
                a.sample_rate,
                a.channels,
                b.kind,
                b.codec,
                b.time_base,
                b.width,
                b.height,
                b.sample_rate,
                b.channels
            )
            .into());
        }
    }
    let mut count = 0usize;
    loop {
        match (own.read_packet()?, expected.get(count).cloned()) {
            (None, None) => break,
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
                        "{path:?}: link packet {count}: native=({},{:?},{:?},{},{}) chain oracle=({},{:?},{:?},{},{})",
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
            _ => {
                return Err(format!(
                    "{path:?}: different packet counts after {count} (chain oracle {})",
                    expected.len()
                )
                .into());
            }
        }
        count += 1;
    }
    let native_duration = own.duration().map_or(0.0, |d| d.as_secs_f64());
    let tolerance = if public.iter().any(|info| info.kind == StreamKind::Video) {
        0.05
    } else {
        0.002
    };
    if (native_duration - total).abs() > tolerance {
        return Err(format!(
            "{path:?}: summed duration native {native_duration:.6}s chain oracle {total:.6}s"
        )
        .into());
    }
    Ok((count, public.len(), ranges.len(), total))
}

fn compare(path: &Path) -> Result<(usize, usize, usize, f64), Box<dyn std::error::Error>> {
    // Open the native Ogg demuxer once: for a chain it is used directly, for a plain file it
    // becomes the `own` side of the packet loop below.
    let mut native_ogg = if is_ogg(path) {
        Some(rpv_ogg::OggDemuxer::open(path)?)
    } else {
        None
    };
    if let Some(ogg) = native_ogg.as_mut()
        && ogg.link_count() > 1
    {
        let (packets, streams, links, seconds) = compare_ogg_chain(path, ogg)?;
        return Ok((packets, streams, links, seconds));
    }
    let mut bridge = rpv_bridge::BridgeDemuxer::open(path)?;
    let mut own: Box<dyn Demuxer> = if let Some(ogg) = native_ogg {
        Box::new(ogg)
    } else {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("avi" | "divx") => Box::new(rpv_avi::AviDemuxer::open(path)?),
            Some("mkv" | "mka" | "webm") => Box::new(rpv_mkv::MkvDemuxer::open(path)?),
            Some("mp4" | "m4v" | "m4a" | "mov") => Box::new(rpv_mp4::Mp4Demuxer::open(path)?),
            Some("ogg" | "oga" | "ogv" | "opus" | "spx") => {
                Box::new(rpv_ogg::OggDemuxer::open(path)?)
            }
            Some("ts" | "m2ts" | "mts") => Box::new(rpv_ts::TsDemuxer::open(path)?),
            Some("ps" | "vob" | "mpg" | "mpeg" | "evo" | "m2p" | "sub") => {
                Box::new(rpv_ps::PsDemuxer::open(path)?)
            }
            Some("flv") => Box::new(rpv_flv::FlvDemuxer::open(path)?),
            Some("asf" | "wmv" | "wma") => Box::new(rpv_asf::AsfDemuxer::open(path)?),
            _ => return Err("no native demuxer for this container".into()),
        }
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
            (None, None) => return Ok((count, metadata, 0, 0.0)),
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
        Ok((count, metadata, links, seconds)) => {
            if links > 0 {
                println!(
                    "{count} pacotes idênticos em {links} links (codec, idioma, stream, PTS, DTS, \
                     tamanho e hash por link); {metadata} faixas; duração total somada {seconds:.6} s"
                );
            } else {
                println!(
                    "{count} pacotes idênticos (codec, idioma, stream, PTS, DTS, tamanho e hash); \
                     {metadata} faixas com largura, altura, taxa e canais iguais ao ffprobe"
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rpv-pktcmp: {e}");
            ExitCode::FAILURE
        }
    }
}
