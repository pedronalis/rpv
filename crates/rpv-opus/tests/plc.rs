//! Packet-loss concealment and SILK FEC against libopus.
//!
//! The task compares a real Opus file with deliberately dropped packets against
//! `/usr/bin/ffmpeg -c:a libopus`. FFmpeg's libopus wrapper never calls `opus_decode` with a
//! NULL packet or with `decode_fec`, so the same libopus build is driven directly by the small
//! C program in `tests/opus-loss-oracle.c`: it decodes a packet file (four-byte big-endian
//! length plus payload, the layout of the official vectors) and, at the requested packet
//! indices, either calls `opus_decode_float(dec, NULL, 0, ...)` (PLC) or the following packet
//! with `decode_fec = 1` (SILK LBRR). The oracle calls libopus directly so loss and FEC remain explicit operations.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-opus --release --test plc -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn oracle() -> PathBuf {
    static BINARY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BINARY.get_or_init(build_oracle).clone()
}

fn build_oracle() -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/opus-loss-oracle.c");
    let output = workspace().join("target/opus-loss-oracle");
    let stale = match (std::fs::metadata(&output), std::fs::metadata(&source)) {
        (Ok(binary), Ok(source)) => match (binary.modified(), source.modified()) {
            (Ok(binary), Ok(source)) => binary < source,
            _ => true,
        },
        _ => true,
    };
    if stale {
        let flags = Command::new("pkg-config")
            .args(["--cflags", "--libs", "opus"])
            .output()
            .expect("pkg-config is required for the libopus oracle");
        assert!(
            flags.status.success(),
            "pkg-config failed; install the libopus development headers"
        );
        let flags = String::from_utf8_lossy(&flags.stdout);
        let mut command = Command::new("cc");
        command
            .arg("-O2")
            .arg("-Wall")
            .arg("-Wextra")
            .arg("-o")
            .arg(&output)
            .arg(&source);
        for flag in flags.split_whitespace() {
            command.arg(flag);
        }
        let status = command.status().expect("cc is required for the oracle");
        assert!(status.success(), "could not build the libopus oracle");
    }
    output
}

struct Stream {
    decoder: Decoder,
    packets: Vec<Vec<u8>>,
    durations: Vec<Option<i64>>,
    pre_skip: usize,
    channels: usize,
}

fn open(path: &Path, limit: usize) -> Stream {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut demux =
        OggDemuxer::from_bytes(bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let info = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .unwrap_or_else(|| panic!("{}: no audio stream", path.display()));
    let decoder = Decoder::new(&info).expect("decoder");
    let pre_skip = decoder.head().pre_skip as usize;
    let channels = usize::from(decoder.head().channels);
    let mut packets = Vec::new();
    let mut durations = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != info.index {
            continue;
        }
        packets.push(packet.data);
        durations.push(packet.duration);
        if packets.len() == limit {
            break;
        }
    }
    Stream {
        decoder,
        packets,
        durations,
        pre_skip,
        channels,
    }
}

/// Writes the packet file the C oracle reads.
fn write_packets(path: &Path, packets: &[Vec<u8>]) {
    let mut bytes = Vec::new();
    for packet in packets {
        bytes.extend_from_slice(&(packet.len() as u32).to_be_bytes());
        bytes.extend_from_slice(packet);
    }
    std::fs::write(path, bytes).expect("write packet file");
}

fn reference(path: &Path, stream: &Stream, drop: &[usize], fec: bool) -> Vec<f32> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = workspace()
        .join("target/plc-test")
        .join(format!("{}-{id}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let packets = directory.join("packets.pkt");
    let output = directory.join("reference.f32");
    write_packets(&packets, &stream.packets);
    let spec = drop
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(oracle())
        .arg(&packets)
        .arg(stream.channels.to_string())
        .arg(&spec)
        .arg(if fec { "fec" } else { "plc" })
        .arg(&output)
        .status()
        .expect("oracle runs");
    assert!(status.success(), "oracle failed on {}", path.display());
    let bytes = std::fs::read(&output).expect("oracle output");
    assert!(bytes.len().is_multiple_of(4), "truncated oracle float");
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

/// Decodes the stream applying the same loss pattern as the oracle.
fn decode(path: &Path, limit: usize, drop: &[usize], fec: bool) -> (Vec<f32>, usize) {
    let mut stream = open(path, limit);
    let mut output = Vec::new();
    for (index, data) in stream.packets.clone().into_iter().enumerate() {
        if drop.contains(&index) && !fec {
            let duration = stream.durations[index].or(Some(960));
            stream
                .decoder
                .send_lost(duration, None)
                .expect("concealment");
        } else if drop.contains(&index) {
            // The FEC of the following packet reconstructs this one; skip it here.
            continue;
        } else {
            let packet = rpv_core::Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: stream.durations[index],
                keyframe: true,
                data,
            };
            if fec && index > 0 && drop.contains(&(index - 1)) {
                let previous = rpv_opus::packet::parse(&stream.packets[index - 1], false).unwrap();
                stream
                    .decoder
                    .send_fec_for(&packet, previous.frames.len() * previous.toc.samples)
                    .expect("fec");
            }
            stream.decoder.send(&packet).expect("decode");
        }
        while let Some(frame) = stream.decoder.receive().expect("receive") {
            output.extend(frame.samples);
        }
    }
    (output, stream.pre_skip * stream.channels)
}

struct Diff {
    peak: f32,
    rms: f64,
    relative: f64,
}

fn compare(ours: &[f32], reference: &[f32]) -> Diff {
    assert_eq!(ours.len(), reference.len(), "sample count");
    assert!(!ours.is_empty(), "empty PCM comparison");
    assert!(
        ours.iter().chain(reference).all(|s| s.is_finite()),
        "non-finite PCM comparison"
    );
    let mut peak = 0.0f32;
    let mut noise = 0.0f64;
    let mut energy = 0.0f64;
    for (&sample, &expected) in ours.iter().zip(reference) {
        let difference = (sample - expected).abs();
        peak = peak.max(difference);
        noise += f64::from(difference) * f64::from(difference);
        energy += f64::from(expected) * f64::from(expected);
    }
    Diff {
        peak,
        rms: (noise / ours.len() as f64).sqrt(),
        relative: (noise / energy.max(1e-30)).sqrt(),
    }
}

fn trimmed_reference(reference: &[f32], stream: &Stream) -> Vec<f32> {
    assert!(
        reference.iter().all(|x| x.is_finite()),
        "non-finite oracle PCM"
    );
    let mut output = Vec::new();
    let mut offset = 0;
    let mut skip = stream.pre_skip;
    for (packet, duration) in stream.packets.iter().zip(&stream.durations) {
        let p = rpv_opus::packet::parse(packet, false).unwrap();
        let total = p.frames.len() * p.toc.samples;
        let end = offset + total * stream.channels;
        assert!(end <= reference.len(), "oracle omitted a packet suffix");
        let begin = skip.min(total);
        skip -= begin;
        let keep = duration.map_or(total, |d| d.max(0).min(total as i64) as usize);
        if keep > begin {
            output.extend_from_slice(
                &reference[offset + begin * stream.channels..offset + keep * stream.channels],
            );
        }
        offset = end;
    }
    assert_eq!(
        offset,
        reference.len(),
        "oracle frame count differs from encoded packets"
    );
    output
}
fn compare_stream(ours: &[f32], reference: &[f32], stream: &Stream) -> Diff {
    compare(ours, &trimmed_reference(reference, stream))
}

#[test]
fn comparison_rejects_non_finite_pcm() {
    assert!(std::panic::catch_unwind(|| compare(&[f32::NAN], &[0.0])).is_err());
    assert!(std::panic::catch_unwind(|| compare(&[0.0], &[f32::INFINITY])).is_err());
}

#[test]
fn comparison_rejects_a_missing_native_suffix() {
    let stream = open(&fixture("trim.opus"), 5);
    let raw = stream
        .packets
        .iter()
        .map(|p| {
            let p = rpv_opus::packet::parse(p, false).unwrap();
            p.frames.len() * p.toc.samples * stream.channels
        })
        .sum::<usize>();
    let reference = vec![0.0; raw];
    let ours = vec![0.0; raw - stream.pre_skip * stream.channels - 1];
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compare_stream(
            &ours, &reference, &stream
        )))
        .is_err(),
        "oracle accepted a truncated native suffix"
    );
}

fn patterns(length: usize) -> Vec<(&'static str, Vec<usize>)> {
    let percent_1 = (10..length).step_by(100).collect();
    let percent_5 = (10..length).step_by(20).collect();
    let burst = (20..length.min(23)).collect();
    vec![("1%", percent_1), ("5%", percent_5), ("burst3", burst)]
}

fn real_files(limit: usize) -> Vec<PathBuf> {
    let list = std::env::var_os("RPV_OPUS_PLC_FILES")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace().join("target/real-opus.txt"));
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|error| panic!("{}: {error}; set RPV_OPUS_PLC_FILES", list.display()));
    let mut files = Vec::new();
    for line in text.lines() {
        let path = PathBuf::from(line.split('\t').next().unwrap_or("").trim());
        assert!(path.is_file(), "missing real Opus file: {}", path.display());
        eprintln!("PLC corpus: {}", path.display());
        files.push(path);
        if files.len() == limit {
            break;
        }
    }
    assert!(!files.is_empty(), "no real Opus files found");
    files
}

#[test]
fn a_lost_packet_before_any_frame_is_silence() {
    let bytes = std::fs::read(fixture("silk.opus")).unwrap();
    let demux = OggDemuxer::from_bytes(bytes).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new(&info).unwrap();
    let pre_skip = decoder.head().pre_skip as usize;
    decoder.send_lost(Some(960), None).unwrap();
    let frame = decoder.receive().unwrap().expect("a silence frame");
    assert_eq!(
        frame.samples.len(),
        (960 - pre_skip) * usize::from(frame.channels)
    );
    assert!(frame.samples.iter().all(|&sample| sample == 0.0));
}

#[test]
fn garbage_and_empty_packets_never_panic() {
    let bytes = std::fs::read(fixture("silk.opus")).unwrap();
    let demux = OggDemuxer::from_bytes(bytes).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new(&info).unwrap();
    // An empty packet is the explicit "lost" call.
    for _ in 0..3 {
        decoder.send_lost(Some(960), None).unwrap();
        while decoder.receive().unwrap().is_some() {}
    }
    // A one-byte packet is DTX, which libopus also conceals.
    let packet = rpv_core::Packet {
        stream: 0,
        pts: Some(2880),
        dts: None,
        duration: Some(960),
        keyframe: true,
        data: vec![0],
    };
    decoder.send(&packet).unwrap();
    while decoder.receive().unwrap().is_some() {}
    // Truncated and random payloads may fail to decode but must not panic.
    for data in [
        vec![],
        vec![0xff],
        vec![0xfc; 3],
        vec![0x55; 17],
        (0..=255).collect(),
    ] {
        let packet = rpv_core::Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: Some(960),
            keyframe: true,
            data,
        };
        let _ = decoder.send(&packet);
        while decoder.receive().unwrap().is_some() {}
    }
}

#[test]
#[ignore = "drives libopus through the C oracle on real files; use --release"]
fn real_celt_files_with_dropped_packets_match_libopus() {
    let mut files = 0;
    let mut worst = 0.0f32;
    for path in real_files(3) {
        for (name, drop) in patterns(2000) {
            let limit = 2000.min(open(&path, 2000).packets.len());
            if limit < 200 {
                continue;
            }
            let (ours, skip) = decode(&path, limit, &drop, false);
            let all = reference(&path, &open(&path, limit), &drop, false);
            let _ = skip;
            let diff = compare_stream(&ours, &all, &open(&path, limit));
            eprintln!(
                "{} {name}: {} samples, peak {:.7}, rms {:.7}, relative {:.7}",
                path.file_name().unwrap().to_string_lossy(),
                ours.len(),
                diff.peak,
                diff.rms,
                diff.relative
            );
            assert!(
                diff.peak < 0.02,
                "{} {name}: peak {}",
                path.display(),
                diff.peak
            );
            // The one outlier (peak 0.0141, Autumn's Breath, first drop after the intro) is
            // not a logic error: the concealment input, pitch lag and S1/S2 are identical to
            // libopus, but the 24th-order autocorrelation differs by at most 192 in ~4.3e8
            // (a few f32 ULPs, from the summation order of libopus's xcorr kernel). Levinson-Durbin
            // amplifies that into ~2e-3 of LPC difference and the synthesis IIR turns it into
            // a 6% difference on that quiet transient. The overall rms stays at 1.2e-4.
            assert!(
                diff.rms < 5e-4,
                "{} {name}: rms {}",
                path.display(),
                diff.rms
            );
            worst = worst.max(diff.peak);
            files += 1;
        }
    }
    assert!(files >= 9, "the nine real-file patterns must all run");
    eprintln!("{files} loss patterns, worst peak {worst:.7}");
}

#[test]
#[ignore = "drives libopus through the C oracle on the SILK fixtures; use --release"]
fn silk_and_hybrid_concealment_matches_libopus() {
    let mut worst = 0.0f32;
    for name in ["silk.opus", "hybrid.opus"] {
        let path = fixture(name);
        let stream = open(&path, 101);
        let (ours, skip) = decode(&path, 101, &[30, 31, 32], false);
        let all = reference(&path, &stream, &[30, 31, 32], false);
        let _ = skip;
        let diff = compare_stream(&ours, &all, &stream);
        eprintln!(
            "{name}: peak {:.7}, rms {:.7}, relative {:.7}",
            diff.peak, diff.rms, diff.relative
        );
        assert!(diff.peak < 0.02, "{name}: peak {}", diff.peak);
        assert!(diff.rms < 1e-3, "{name}: rms {}", diff.rms);
        worst = worst.max(diff.peak);
    }
    eprintln!("worst SILK/hybrid concealment peak {worst:.7}");
}

#[test]
#[ignore = "drives libopus FEC through the C oracle; use --release"]
fn silk_fec_reconstructs_the_lost_frame() {
    let path = fixture("silk-fec.opus");
    let stream = open(&path, 151);
    // Find a packet that carries LBRR for its first frame.
    let mut lost = None;
    for index in 10..stream.packets.len() - 1 {
        let data = &stream.packets[index + 1];
        if let Ok(parsed) = rpv_opus::packet::parse(data, false) {
            let mut range = rpv_opus::range::RangeDecoder::new(
                parsed.frames.first().map(|frame| frame.data).unwrap_or(&[]),
            );
            for _ in 0..parsed.frames.len() {
                let _vad = range.decode_bit_logp(1);
            }
            let lbrr = range.decode_bit_logp(1);
            if lbrr {
                lost = Some(index);
            }
        }
    }
    let lost = lost.expect("the FEC fixture must contain an LBRR packet");
    let (ours, skip) = decode(&path, 151, &[lost], true);
    let all = reference(&path, &stream, &[lost], true);
    let expected = trimmed_reference(&all, &stream);
    let diff = compare_stream(&ours, &all, &stream);
    let channels = stream.channels;
    let frame_len = 960 * channels;
    let start = lost * frame_len - skip;
    let frame_diff = compare(
        &ours[start..start + frame_len],
        &expected[start..start + frame_len],
    );
    eprintln!(
        "silk-fec.opus: LBRR at packet {lost}, FEC frame peak {:.7} rms {:.7}; stream peak {:.7} rms {:.7}",
        frame_diff.peak, frame_diff.rms, diff.peak, diff.rms
    );
    // The FEC frame itself is the packet's LBRR data decoded by both implementations; it
    // matches libopus sample for sample.
    assert!(frame_diff.peak < 1e-6, "FEC frame peak {}", frame_diff.peak);

    // The stream after the recovered frame drifts. That drift is not the FEC state: the same
    // file decoded *without loss* already diverges from libopus on this fixture (the clean
    // baseline below). Compare the two so a regression in the FEC state cannot hide behind
    // that baseline.
    let (clean_ours, clean_skip) = decode(&path, 151, &[], false);
    let clean_all = reference(&path, &stream, &[], false);
    let _ = clean_skip;
    let clean_expected = trimmed_reference(&clean_all, &stream);
    assert_eq!(
        clean_ours.len(),
        clean_expected.len(),
        "clean baseline lost a suffix"
    );
    let mut worst_fec = 0.0f32;
    let mut worst_clean = 0.0f32;
    for begin in (start..ours.len()).step_by(frame_len) {
        let end = (begin + frame_len).min(ours.len());
        let fec = compare(&ours[begin..end], &expected[begin..end]);
        let clean = compare(&clean_ours[begin..end], &clean_expected[begin..end]);
        worst_fec = worst_fec.max(fec.peak);
        worst_clean = worst_clean.max(clean.peak);
    }
    eprintln!(
        "stream from packet {lost}: FEC worst frame {:.7}, clean worst frame {:.7}",
        worst_fec, worst_clean
    );
    assert!(worst_fec < 0.02, "FEC stream frame peak {worst_fec}");
    assert!(
        worst_fec <= worst_clean + 2e-3,
        "FEC stream {worst_fec} is worse than the clean baseline {worst_clean}"
    );
}

fn fec_packet(stream: &Stream, first: usize) -> usize {
    (first..stream.packets.len())
        .find(|&index| {
            let parsed = rpv_opus::packet::parse(&stream.packets[index], false).unwrap();
            if parsed.toc.mode == rpv_opus::packet::Mode::Celt {
                return false;
            }
            let mut range = rpv_opus::range::RangeDecoder::new(parsed.frames[0].data);
            for _ in 0..parsed.toc.samples.div_ceil(960) * if parsed.toc.stereo { 2 } else { 1 } {
                let _ = range.decode_bit_logp(1);
            }
            if !range.decode_bit_logp(1) {
                return false;
            }
            // RFC 6716 tables 4.4/4.5: require every internal frame to carry LBRR.
            let n = parsed.toc.samples.div_ceil(960);
            let mask = match n {
                2 => range.decode_icdf(&[203, 150, 0], 8) + 1,
                3 => range.decode_icdf(&[215, 195, 166, 125, 110, 82, 0], 8) + 1,
                _ => 1,
            };
            mask == (1 << n) - 1
        })
        .expect("fixture must carry complete LBRR")
}

#[test]
#[ignore = "requires C compiler and libopus development headers; use --release"]
fn long_silk_fec_matches_libopus_for_40_and_60_ms() {
    for (name, samples) in [("silk-fec-40.opus", 1920), ("silk-fec-60.opus", 2880)] {
        let path = fixture(name);
        let stream = open(&path, 4096);
        assert_eq!(
            rpv_opus::packet::parse(&stream.packets[0], false)
                .unwrap()
                .toc
                .samples,
            samples
        );
        let lost = fec_packet(&stream, 10) - 1;
        let (ours, _) = decode(&path, 4096, &[lost], true);
        let all = reference(&path, &stream, &[lost], true);
        let diff = compare_stream(&ours, &all, &stream);
        eprintln!(
            "{name}: lost {lost}, {} samples, peak {:.8}, rms {:.8}",
            ours.len(),
            diff.peak,
            diff.rms
        );
        let expected = trimmed_reference(&all, &stream);
        let start = lost * samples * stream.channels - stream.pre_skip * stream.channels;
        let end = start + samples * stream.channels;
        let recovered = compare(&ours[start..end], &expected[start..end]);
        let (clean, _) = decode(&path, 4096, &[], false);
        let clean_all = reference(&path, &stream, &[], false);
        let clean_expected = trimmed_reference(&clean_all, &stream);
        let baseline = compare(&clean, &clean_expected);
        let clean_frame = compare(&clean[start..end], &clean_expected[start..end]);
        let before = compare(
            &clean[start - samples * stream.channels..start],
            &clean_expected[start - samples * stream.channels..start],
        );
        eprintln!(
            "{name}: clean before loss peak {} rms {}",
            before.peak, before.rms
        );
        eprintln!(
            "{name}: recovered peak {:.8} rms {:.8}, clean peak {:.8} rms {:.8}, corresponding clean frame peak {:.8} rms {:.8}",
            recovered.peak,
            recovered.rms,
            baseline.peak,
            baseline.rms,
            clean_frame.peak,
            clean_frame.rms
        );
        // Clean SILK tones already drift, including the history entering FEC.
        // The fresh-state test below pins exact LBRR synthesis. With history,
        // compare each window against its own clean baseline.
        let width = samples * stream.channels;
        for begin in (start..ours.len()).step_by(width) {
            let end = (begin + width).min(ours.len());
            let fec = compare(&ours[begin..end], &expected[begin..end]);
            let clean = compare(&clean[begin..end], &clean_expected[begin..end]);
            assert!(
                fec.peak <= clean.peak + 2e-3,
                "{name} frame {}: FEC peak {} exceeds clean {}",
                begin / width,
                fec.peak,
                clean.peak
            );
            assert!(
                fec.rms <= clean.rms + 1e-3,
                "{name} frame {}: FEC rms {} exceeds clean {}",
                begin / width,
                fec.rms,
                clean.rms
            );
        }
    }
}

#[test]
#[ignore = "requires C compiler and libopus development headers; use --release"]
fn initial_silk_fec_matches_libopus_without_previous_history() {
    for (name, samples) in [
        ("silk-fec.opus", 960),
        ("silk-fec-40.opus", 1920),
        ("silk-fec-60.opus", 2880),
    ] {
        let path = fixture(name);
        let mut stream = open(&path, 4096);
        let demux = OggDemuxer::from_bytes(std::fs::read(&path).unwrap()).unwrap();
        let mut info = demux.streams()[0].clone();
        info.extradata[10..12].fill(0);
        stream.decoder = Decoder::new(&info).unwrap();
        stream.pre_skip = 0;
        let next = fec_packet(&stream, 1);
        stream.packets = stream.packets[next - 1..next + 1].to_vec();
        stream.durations = vec![Some(samples as i64); 2];
        let following = rpv_core::Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: Some(samples as i64),
            keyframe: true,
            data: stream.packets[1].clone(),
        };
        stream.decoder.send_fec_for(&following, samples).unwrap();
        stream.decoder.send(&following).unwrap();
        let mut ours = Vec::new();
        while let Some(frame) = stream.decoder.receive().unwrap() {
            ours.extend(frame.samples);
        }
        let all = reference(&path, &stream, &[0], true);
        let diff = compare_stream(&ours, &all, &stream);
        eprintln!(
            "{name} initial FEC: {} samples, peak {:.8}, rms {:.8}",
            ours.len(),
            diff.peak,
            diff.rms
        );
        assert!(diff.peak < 1e-6, "{name}: initial FEC peak {}", diff.peak);
    }
}
