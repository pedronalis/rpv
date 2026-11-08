//! Chained-Ogg conformance sweep: generates Vorbis/Opus/FLAC/Theora links with `/usr/bin/ffmpeg`,
//! concatenates them with `cat`, and compares every packet against one FFmpeg bridge input per
//! logical link. FFmpeg's own Ogg demuxer refuses parameter changes inside a chain and resets the
//! timeline, so the link boundary is the only thing this test supplies; packet bytes, sizes,
//! per-link PTS/DTS, streams and extradata all come from FFmpeg.
use rpv_core::{Demuxer, Packet, StreamInfo, StreamKind};
use rpv_ogg::OggDemuxer;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
};

fn ffmpeg() -> &'static str {
    if Path::new("/usr/bin/ffmpeg").exists() {
        "/usr/bin/ffmpeg"
    } else {
        "ffmpeg"
    }
}

fn run(out: &Path, args: &[&str]) {
    let status = Command::new(ffmpeg())
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .unwrap_or_else(|e| panic!("ffmpeg for {out:?}: {e}"));
    assert!(status.success(), "ffmpeg failed for {out:?}");
}

fn cat(out: &Path, first: &Path, second: &Path) {
    let mut data = std::fs::read(first).unwrap_or_else(|e| panic!("read {first:?}: {e}"));
    data.extend(std::fs::read(second).unwrap_or_else(|e| panic!("read {second:?}: {e}")));
    std::fs::write(out, data).unwrap_or_else(|e| panic!("write {out:?}: {e}"));
}

fn vectors(root: &Path) -> Vec<PathBuf> {
    std::fs::create_dir_all(root).unwrap();
    let sine = |name: &str, rate: u32, channel: u16, tone: u32, codec: &str| {
        let path = root.join(name);
        let input = format!("sine=frequency={tone}:duration=1:sample_rate={rate}");
        let channels = channel.to_string();
        let mut args = vec!["-f", "lavfi", "-i", &input, "-ac", &channels, "-f", "ogg"];
        match codec {
            "vorbis" => args.extend(["-c:a", "libvorbis", "-q:a", "3"]),
            "flac" => args.extend(["-c:a", "flac"]),
            _ => args.extend(["-c:a", "libopus", "-b:a", "96k"]),
        }
        run(&path, &args);
        path
    };
    let video =
        |name: &str, width: u32, height: u32, rate: u32, seconds: f64, audio: Option<&str>| {
            let path = root.join(name);
            let video_input =
                format!("testsrc2=size={width}x{height}:rate={rate}:duration={seconds}");
            let audio_input = format!("sine=frequency=700:duration={seconds}:sample_rate=48000");
            let mut args = vec!["-f", "lavfi", "-i", &video_input];
            if let Some(codec) = audio {
                args.extend([
                    "-f",
                    "lavfi",
                    "-i",
                    &audio_input,
                    "-c:a",
                    codec,
                    "-shortest",
                ]);
            }
            args.extend(["-c:v", "libtheora", "-q:v", "5"]);
            run(&path, &args);
            path
        };
    let vorbis = sine("vorbis-44100.ogg", 44_100, 2, 440, "vorbis");
    let vorbis_b = sine("vorbis-44100-b.ogg", 44_100, 2, 660, "vorbis");
    let vorbis_low = sine("vorbis-8000-mono.ogg", 8_000, 1, 880, "vorbis");
    let opus = sine("opus-48000.ogg", 48_000, 2, 440, "opus");
    let opus_b = sine("opus-48000-b.ogg", 48_000, 2, 660, "opus");
    let opus_mono = sine("opus-48000-mono.ogg", 48_000, 1, 880, "opus");
    let flac = sine("flac-48000.ogg", 48_000, 1, 500, "flac");
    let flac_b = sine("flac-48000-b.ogg", 48_000, 1, 700, "flac");
    let flac_44 = sine("flac-44100.ogg", 44_100, 2, 500, "flac");
    let theora = video("theora-320.ogv", 320, 240, 25, 1.0, None);
    let theora_b = video("theora-320-b.ogv", 320, 240, 25, 0.8, None);
    let theora_hd = video("theora-640.ogv", 640, 360, 30, 1.0, None);
    let av = video("av-320.ogv", 320, 240, 25, 1.0, Some("libvorbis"));
    let av_hd = video("av-640.ogv", 640, 360, 30, 1.0, Some("libopus"));
    let mut out = Vec::new();
    let mut chain = |name: &str, a: &Path, b: &Path| {
        let path = root.join(name);
        cat(&path, a, b);
        out.push(path);
    };
    chain("chain-vorbis-same.ogg", &vorbis, &vorbis_b);
    chain("chain-vorbis-rate.ogg", &vorbis, &vorbis_low);
    chain("chain-vorbis-opus.ogg", &vorbis, &opus);
    chain("chain-opus-same.ogg", &opus, &opus_b);
    chain("chain-opus-mono.ogg", &opus, &opus_mono);
    chain("chain-opus-flac.ogg", &opus, &flac);
    chain("chain-flac-same.ogg", &flac, &flac_b);
    chain("chain-flac-rate.ogg", &flac, &flac_44);
    chain("chain-theora-same.ogv", &theora, &theora_b);
    chain("chain-theora-res.ogv", &theora, &theora_hd);
    chain("chain-av.ogv", &av, &av_hd);
    let three = root.join("chain-three.ogg");
    let mut data = std::fs::read(&vorbis).unwrap();
    data.extend(std::fs::read(&vorbis_low).unwrap());
    data.extend(std::fs::read(&opus).unwrap());
    std::fs::write(&three, data).unwrap();
    out.push(three);
    out
}

fn ticks(seconds: f64, tb: rpv_core::Rational) -> i64 {
    if tb.num <= 0 || tb.den <= 0 || !seconds.is_finite() {
        return 0;
    }
    (seconds * tb.den as f64 / tb.num as f64).round() as i64
}

struct Link {
    streams: Vec<StreamInfo>,
    packets: Vec<Packet>,
    played: f64,
}

fn compare(path: &Path) -> Result<(usize, usize, f64), String> {
    let mut own = OggDemuxer::open(path).map_err(|e| format!("open native: {e:?}"))?;
    let ranges = own.link_ranges();
    if ranges.len() < 2 {
        return Err(format!(
            "{} logical link(s), expected a chain",
            ranges.len()
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
    let mut links = Vec::new();
    for (index, &(start, end)) in ranges.iter().enumerate() {
        let Some(data) = bytes.get(start as usize..end as usize) else {
            return Err(format!(
                "link {index} range {start}..{end} outside the file"
            ));
        };
        let mut bridge = rpv_bridge::BridgeDemuxer::from_bytes(data)
            .map_err(|e| format!("bridge link {index}: {e:?}"))?;
        let streams = bridge.streams().to_vec();
        let mut packets = Vec::new();
        while let Some(packet) = bridge
            .read_packet()
            .map_err(|e| format!("bridge read: {e:?}"))?
        {
            packets.push(packet);
        }
        let mut played = 0.0f64;
        for info in &streams {
            if let Some(last) = packets.iter().rfind(|p| p.stream == info.index) {
                let end = last
                    .pts
                    .or(last.dts)
                    .map(|pts| pts + last.duration.unwrap_or(0));
                if let Some(end) = end {
                    played = played
                        .max(end as f64 * info.time_base.num as f64 / info.time_base.den as f64);
                }
            }
        }
        links.push(Link {
            streams,
            packets,
            played,
        });
    }
    type Sig = (
        StreamKind,
        rpv_core::Codec,
        rpv_core::Rational,
        u32,
        u32,
        u32,
        u16,
    );
    let mut seen: Vec<(Sig, usize, u32)> = Vec::new();
    let mut public: Vec<StreamInfo> = Vec::new();
    let mut expected: Vec<(Packet, bool)> = Vec::new();
    let mut offset = 0.0f64;
    let mut total = 0.0f64;
    for (link_index, link) in links.iter().enumerate() {
        let mut used = Vec::new();
        let mut groups = [0usize; 3];
        let mut first: Vec<u32> = Vec::new();
        let mut map: HashMap<u32, (u32, i64)> = HashMap::new();
        for info in &link.streams {
            let kind = match info.kind {
                StreamKind::Video => 0,
                StreamKind::Audio => 1,
                StreamKind::Subtitle => 2,
            };
            let group = groups[kind];
            groups[kind] += 1;
            let wanted: Sig = (
                info.kind,
                info.codec.clone(),
                info.time_base,
                info.width,
                info.height,
                info.sample_rate,
                info.channels,
            );
            let global = match seen.iter().find(|(sig, track, public)| {
                *sig == wanted && *track == group && !used.contains(public)
            }) {
                Some((_, _, public)) => *public,
                None => {
                    let global = public.len() as u32;
                    seen.push((wanted, group, global));
                    let mut copy = info.clone();
                    copy.index = global;
                    public.push(copy);
                    global
                }
            };
            used.push(global);
            map.insert(info.index, (global, ticks(offset, info.time_base)));
        }
        for packet in &link.packets {
            let Some(&(stream, start)) = map.get(&packet.stream) else {
                return Err(format!("bridge packet on unknown stream {}", packet.stream));
            };
            let signal = link_index > 0 && !first.contains(&packet.stream);
            if signal {
                first.push(packet.stream);
            }
            expected.push((
                Packet {
                    stream,
                    pts: packet.pts.map(|pts| pts + start),
                    dts: packet.dts.map(|dts| dts + start),
                    duration: packet.duration,
                    keyframe: packet.keyframe,
                    data: packet.data.clone(),
                },
                signal,
            ));
        }
        total += link.played;
        offset += link.played;
    }
    if own.streams().len() != public.len() {
        return Err(format!(
            "stream count native={} oracle={}",
            own.streams().len(),
            public.len()
        ));
    }
    for (a, b) in own.streams().iter().zip(&public) {
        if a.index != b.index
            || a.kind != b.kind
            || a.codec != b.codec
            || a.time_base != b.time_base
            || a.extradata != b.extradata
            || a.width != b.width
            || a.height != b.height
            || a.sample_rate != b.sample_rate
            || a.channels != b.channels
        {
            return Err(format!("stream {} metadata differs", a.index));
        }
    }
    let mut count = 0usize;
    loop {
        match (
            own.read_packet()
                .map_err(|e| format!("native read: {e:?}"))?,
            expected.get(count),
        ) {
            (None, None) => break,
            (Some(a), Some((b, signal))) => {
                if *signal && own.packet_extradata().is_none() {
                    return Err(format!(
                        "packet {count}: parameter change without new extradata"
                    ));
                }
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
                        "packet {count} native=({},{:?},{:?},{}) oracle=({},{:?},{:?},{})",
                        a.stream,
                        a.pts,
                        a.dts,
                        a.data.len(),
                        b.stream,
                        b.pts,
                        b.dts,
                        b.data.len()
                    ));
                }
            }
            _ => return Err(format!("different packet count after {count}")),
        }
        count += 1;
    }
    let native = own.duration().map_or(0.0, |d| d.as_secs_f64());
    let tolerance = if public.iter().any(|s| s.kind == StreamKind::Video) {
        0.05
    } else {
        0.002
    };
    if (native - total).abs() > tolerance {
        return Err(format!(
            "summed duration {native:.6}s vs oracle {total:.6}s"
        ));
    }
    for fraction in [0.25, 0.75] {
        let target = total * fraction;
        let mut seeker = OggDemuxer::open(path).map_err(|e| format!("reopen for seek: {e:?}"))?;
        seeker
            .seek(
                std::time::Duration::from_secs_f64(target),
                rpv_core::SeekMode::Exact,
            )
            .map_err(|e| format!("seek {target:.3}s: {e:?}"))?;
        let packet = seeker
            .read_packet()
            .map_err(|e| format!("read after seek: {e:?}"))?
            .ok_or_else(|| format!("seek {target:.3}s returned no packet"))?;
        let tb = seeker
            .streams()
            .iter()
            .find(|info| info.index == packet.stream)
            .map(|info| info.time_base)
            .ok_or_else(|| format!("seek returned unknown stream {}", packet.stream))?;
        let wanted = ticks(target, tb);
        if packet.pts.unwrap_or(i64::MIN) < wanted {
            return Err(format!(
                "seek {target:.3}s landed at {:?} before {wanted}",
                packet.pts
            ));
        }
    }
    Ok((count, ranges.len(), total))
}

#[test]
#[ignore = "external: generates FFmpeg chain vectors and compares against one bridge input per link"]
fn chained_ogg_matches_ffmpeg_per_link() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ogg-chain-vectors");
    let list = vectors(&root);
    let mut igual = 0usize;
    let mut diferente = 0usize;
    for path in &list {
        let name = path.file_name().unwrap().to_string_lossy();
        match compare(path) {
            Ok((packets, links, seconds)) => {
                println!("{name}: igual ({packets} pacotes, {links} links, {seconds:.6} s)");
                igual += 1;
            }
            Err(error) => {
                println!("{name}: diferente ({error})");
                diferente += 1;
            }
        }
    }
    assert_eq!(diferente, 0, "{diferente} chained vectors diverged");
    assert!(igual >= 12, "only {igual} vectors proved");
}
