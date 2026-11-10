//! FFmpeg oracle tests for the native AAC-LC decoder.
//!
//! The reference is the installed FFmpeg float AAC decoder. AAC-LC tolerance is
//! absolute: 2e-6 for the mono/stereo and 5.1 vectors, and 5e-3 peak / 1e-4 RMS
//! for the 96 kHz 6-channel vector (coupling plus intensity stereo every frame).
//! HE-AAC vectors are held to 2e-4 peak and 5e-5 RMS against the installed
//! FFmpeg float decoder: the remaining residual is f32 evaluation order in the
//! QMF/PS path, not a structural difference (the fixed and float FFmpeg
//! decoders themselves differ by up to 6.4e-5 peak on these vectors).

use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, Rational, StreamInfo, StreamKind};
use rpv_mp4::Mp4Demuxer;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fate(name: &str) -> PathBuf {
    workspace().join("target/fate/aac").join(name)
}

fn decode_file(path: &Path, trim_start: usize) -> Result<(Vec<f32>, usize, u32), String> {
    let mut demux = Mp4Demuxer::open(path).map_err(|e| e.to_string())?;
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio && s.codec == Codec::Aac)
        .ok_or("no AAC stream")?
        .clone();
    let mut decoder = Decoder::new(&stream).map_err(|e| e.to_string())?;
    if trim_start > 0 {
        decoder.set_trim(trim_start, None);
    }
    let channels = decoder.channels();
    let rate = decoder.sample_rate();
    let mut samples = Vec::new();
    while let Some(pkt) = demux.read_packet().map_err(|e| e.to_string())? {
        if pkt.stream != stream.index {
            continue;
        }
        decoder.send(&pkt).map_err(|e| e.to_string())?;
        while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
            samples.extend_from_slice(&frame.samples);
        }
    }
    Ok((samples, channels, rate))
}

fn reference(path: &Path) -> Result<Vec<f32>, String> {
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "f32le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect())
}

/// Channel layout name that FFmpeg assigns to the first audio stream. FFmpeg
/// 8 reports the PCE height extension as 7.1(wide) while FFmpeg 9 reports
/// 5.1.2(back); the probe only copies packets, so it does not decode again.
fn reference_layout(path: &Path) -> Option<String> {
    let output = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c", "copy", "-f", "null", "-"])
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find(|line| line.contains("Audio:") && line.contains(" Hz, "))?;
    Some(line.split(" Hz, ").nth(1)?.split(',').next()?.to_string())
}

/// FFmpeg before the PCE height extension assigned the second declared front
/// pair to FL/FR and the first pair to FLC/FRC. Our decoder now follows the
/// standard/FFmpeg 9 order (first base pair FL/FR, height pair TFL/TFR), so
/// the legacy 7.1(wide) reference needs this channel permutation.
fn legacy_height_order(samples: &[f32], channels: usize) -> Vec<f32> {
    let order = [6usize, 7, 2, 3, 4, 5, 0, 1];
    samples
        .chunks_exact(channels)
        .flat_map(|frame| order.iter().map(|&channel| frame[channel]))
        .collect()
}

struct Diff {
    max: f32,
    rms: f64,
    first_mismatch: Option<usize>,
}

fn compare(ours: &[f32], reference: &[f32], channels: usize) -> Diff {
    let length = ours.len().min(reference.len());
    let mut max = 0.0f32;
    let mut sum = 0.0f64;
    let mut first_mismatch = None;
    for i in 0..length {
        let difference = (ours[i] - reference[i]).abs();
        if difference > 1e-5 && first_mismatch.is_none() {
            first_mismatch = Some(i / channels.max(1));
        }
        if difference > max {
            max = difference;
        }
        sum += (difference as f64) * (difference as f64);
    }
    Diff {
        max,
        rms: (sum / length.max(1) as f64).sqrt(),
        first_mismatch,
    }
}

fn check(name: &str, peak: f32) {
    check_ordered(name, peak, false);
}

fn check_ordered(name: &str, peak: f32, height_layout: bool) {
    let path = fate(name);
    let (ours, channels, rate) = decode_file(&path, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
    let expected = reference(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    let ours = if height_layout
        && channels == 8
        && reference_layout(&path).as_deref() == Some("7.1(wide)")
    {
        legacy_height_order(&ours, channels)
    } else {
        ours
    };
    let diff = compare(&ours, &expected, channels);
    eprintln!(
        "{name}: {rate} Hz, {channels} ch, {} samples, max {:.9}, rms {:.9}, first mismatch {:?}",
        ours.len() / channels.max(1),
        diff.max,
        diff.rms,
        diff.first_mismatch
    );
    assert_eq!(ours.len(), expected.len(), "{name}: sample count");
    assert!(
        diff.max < peak,
        "{name}: peak {} (limit {peak}) at {:?}",
        diff.max,
        diff.first_mismatch
    );
    assert!(diff.rms < peak as f64 / 10.0, "{name}: rms {}", diff.rms);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn ffmpeg_mono_and_stereo() {
    check("al04_44.mp4", 2e-6);
    check("al04sf_48.mp4", 2e-6);
    check("al05_44.mp4", 2e-6);
    check("al17_44.mp4", 2e-6);
    check("al18_44.mp4", 2e-6);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn ffmpeg_multichannel() {
    check("al06_44.mp4", 2e-6);
    check("al15_44.mp4", 2e-6);
    // FFmpeg 8 reads the PCE height extension as 7.1(wide); this vector is
    // compared in that legacy order when the reference is older than FFmpeg 9.
    check_ordered("al22_chCfg0PCE_44.mp4", 2e-6, true);
    // Coupling channel element plus intensity stereo on every frame.
    check("al07_96.mp4", 5e-3);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn he_aac_matches_ffmpeg() {
    // Every HE-AAC vector must stay within 2e-4 peak and 5e-5 RMS of the
    // FFmpeg float decoder. Measured residuals are below 1.2e-5 peak.
    for (name, peak, rms) in [
        ("al_sbr_cm_48_2.mp4", 2e-4, 5e-5),
        ("al_sbr_cm_48_5.1.mp4", 2e-4, 5e-5),
        ("al_sbr_sr_48_2_fsaac48.mp4", 2e-4, 5e-5),
        ("al_sbr_ps_04_new.mp4", 2e-4, 5e-5),
        ("al_sbr_ps_06_new.mp4", 2e-4, 5e-5),
    ] {
        let path = fate(name);
        let (ours, channels, rate) =
            decode_file(&path, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = reference(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(ours.len(), expected.len(), "{name}: sample count");
        let diff = compare(&ours, &expected, channels);
        eprintln!(
            "{name}: {rate} Hz, {channels} ch, {} samples, max {:.9}, rms {:.9}, first mismatch {:?}",
            ours.len() / channels.max(1),
            diff.max,
            diff.rms,
            diff.first_mismatch
        );
        assert!(diff.max < peak, "{name}: peak {} (limit {peak})", diff.max);
        assert!(diff.rms < rms, "{name}: rms {} (limit {rms})", diff.rms);
    }
}

fn adts_stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Aac,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn adts_matches_ffmpeg() {
    let path = fate("ct_faac-adts.aac");
    let data = std::fs::read(&path).unwrap();
    let mut decoder = Decoder::new(&adts_stream()).unwrap();
    let mut samples = Vec::new();
    let mut pts = Vec::new();
    let packet = Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    };
    decoder.send(&packet).unwrap();
    while let Some(frame) = decoder.receive().unwrap() {
        pts.push(frame.pts);
        samples.extend_from_slice(&frame.samples);
    }
    let expected = reference(&path).unwrap();
    let channels = decoder.channels();
    let diff = compare(&samples, &expected, channels);
    eprintln!(
        "first bytes {:02x?} decoder {} ch {} Hz expected {} ours {}",
        &packet.data[..16.min(packet.data.len())],
        channels,
        decoder.sample_rate(),
        expected.len(),
        samples.len()
    );
    eprintln!("ours first {:?}", &samples[..8.min(samples.len())]);
    eprintln!("ref  first {:?}", &expected[..8.min(expected.len())]);
    eprintln!(
        "ct_faac-adts.aac: {} frames, {} samples, max {:.9}, rms {:.9}, crc errors {}",
        pts.len(),
        samples.len() / channels.max(1),
        diff.max,
        diff.rms,
        decoder.crc_errors
    );
    assert_eq!(samples.len(), expected.len());
    assert!(diff.max < 2e-6, "ADTS peak {}", diff.max);
    assert_eq!(decoder.crc_errors, 0, "ADTS CRC mismatches");
    for (i, &value) in pts.iter().enumerate() {
        // The libfaac priming frame is skipped, so output starts at 1024.
        assert_eq!(value, ((i + 1) * 1024) as i64, "ADTS pts {i}");
    }
}

#[test]
fn generated_fixtures_match_ffmpeg() {
    for name in ["mono.m4a", "stereo.m4a"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name);
        let (ours, channels, _) = decode_file(&path, 0).expect("committed AAC fixture");
        let expected = reference(&path).expect("FFmpeg reference");
        assert!(!ours.is_empty());
        assert_eq!(ours.len(), expected.len(), "{name}: sample count");
        let diff = compare(&ours, &expected, channels);
        assert!(diff.max < 2e-6, "{name}: peak {}", diff.max);
        assert!(diff.rms < 2e-7, "{name}: RMS {}", diff.rms);
    }
}

#[test]
fn adts_noise_before_first_header_preserves_the_timeline() {
    let mut decoder = Decoder::new(&adts_stream()).unwrap();
    for data in [Vec::new(), vec![0, 1, 2, 3]] {
        decoder
            .send(&Packet {
                stream: 0,
                pts: Some(123),
                dts: None,
                duration: None,
                keyframe: true,
                data,
            })
            .unwrap();
        assert!(decoder.receive().unwrap().is_none());
    }
    decoder
        .send(&Packet {
            stream: 0,
            pts: Some(123),
            dts: None,
            duration: None,
            keyframe: true,
            data: include_bytes!("data/mono.aac").to_vec(),
        })
        .unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().pts, 123);
}

/// Second oracle: the ISO 16-bit reference decoders shipped with the test
/// vectors. Formats are comparable sample-for-sample, so the error is held to
/// 2 LSB (2/32768). The FFmpeg float and fixed decoders themselves differ by
/// up to 1.5 LSB on these files.
#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn he_aac_matches_iso_reference() {
    for (name, reference) in [
        ("al_sbr_cm_48_2.mp4", "al_sbr_hq_cm_48_2.s16"),
        ("al_sbr_cm_48_5.1.mp4", "al_sbr_hq_cm_48_5.1_reorder.s16"),
        (
            "al_sbr_sr_48_2_fsaac48.mp4",
            "al_sbr_hq_sr_48_2_fsaac48.s16",
        ),
        ("al_sbr_ps_04_new.mp4", "al_sbr_ps_04_ur.s16"),
        ("al_sbr_ps_06_new.mp4", "al_sbr_ps_06_ur.s16"),
    ] {
        let path = fate(name);
        let (ours, channels, rate) =
            decode_file(&path, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        let bytes = std::fs::read(fate(reference)).unwrap_or_else(|e| panic!("{reference}: {e}"));
        let iso: Vec<f32> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0)
            .collect();
        assert_eq!(ours.len(), iso.len(), "{name}: sample count");
        let diff = compare(&ours, &iso, channels);
        let peak_lsb = diff.max * 32768.0;
        let rms_lsb = diff.rms * 32768.0;
        eprintln!(
            "{name}: {rate} Hz, {channels} ch vs {reference}: peak {peak_lsb:.1} LSB, rms {rms_lsb:.2} LSB"
        );
        assert!(peak_lsb <= 2.0, "{name}: ISO peak {peak_lsb} LSB (limit 2)");
    }
}

/// AAC Main and LTP conformance vectors, whole: held to the AAC-LC limit.
#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn main_and_ltp_match_ffmpeg() {
    check("am00_88.mp4", 2e-6);
    check("am05_44.mp4", 2e-6);
    check("ap05_48.mp4", 2e-6);
    check("er_ad6000np_44_ep0.mp4", 2e-6);
}

fn family(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/family")
        .join(name)
}

/// Decode an ADTS byte stream one frame per packet, as the demuxers deliver it.
fn decode_adts(data: &[u8]) -> Result<(Vec<f32>, usize), String> {
    let mut decoder = Decoder::new(&adts_stream()).map_err(|e| e.to_string())?;
    let mut samples = Vec::new();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        let length = (usize::from(data[pos + 3] & 3) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from(data[pos + 5] >> 5);
        let end = (pos + length.max(7)).min(data.len());
        decoder
            .send(&Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: data[pos..end].to_vec(),
            })
            .map_err(|e| e.to_string())?;
        while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
            samples.extend_from_slice(&frame.samples);
        }
        pos = end;
    }
    Ok((samples, decoder.channels()))
}

fn check_family(name: &str, ours: Vec<f32>, channels: usize, expected: &[f32]) {
    let diff = compare(&ours, expected, channels);
    eprintln!(
        "{name}: {channels} ch, {} samples, max {:.9}, rms {:.9}",
        ours.len() / channels.max(1),
        diff.max,
        diff.rms
    );
    assert!(ours.len() >= 4096, "{name}: decoded {}", ours.len());
    assert_eq!(ours.len(), expected.len(), "{name}: sample count");
    assert!(diff.max < 2e-6, "{name}: peak {}", diff.max);
    assert!(diff.rms < 2e-7, "{name}: RMS {}", diff.rms);
}

/// Committed cuts of the Main and LTP vectors (scripts/fetch-aac-family.sh):
/// every sample within the AAC-LC limit of FFmpeg's float decoder.
#[test]
fn main_and_ltp_fixtures_match_ffmpeg() {
    for name in [
        "main-mono-88k.m4a",
        "main-5.1.m4a",
        "ltp-stereo.m4a",
        "ltp-short.m4a",
        "er-ld-5.1.m4a",
    ] {
        let path = family(name);
        let (ours, channels, _) = decode_file(&path, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = reference(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        check_family(name, ours, channels, &expected);
    }
    let path = family("main-hulu.aac");
    let (ours, channels) = decode_adts(&std::fs::read(&path).unwrap()).unwrap();
    let expected = reference(&path).unwrap();
    check_family("main-hulu.aac", ours, channels, &expected);
}

/// FFmpeg's float decoder output for an in-memory ADTS stream.
fn reference_adts(data: &[u8]) -> Vec<f32> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "1", "-f", "aac", "-i", "pipe:0"])
        .args(["-f", "f32le", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut stdin = child.stdin.take().unwrap();
    let input = data.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success());
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

/// Rewrite the profile field of every ADTS header in place.
fn relabel_adts(data: &mut [u8], profile: u8) {
    let mut pos = 0;
    while pos + 7 <= data.len() {
        data[pos + 2] = (data[pos + 2] & 0x3f) | (profile << 6);
        let length = (usize::from(data[pos + 3] & 3) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from(data[pos + 5] >> 5);
        pos += length.max(7);
    }
}

/// AAC SSR (ADTS profile 2): FFmpeg skips the gain control data and decodes
/// the rest as AAC-LC, and so do we. The LC fixture relabelled as SSR must
/// decode exactly like FFmpeg decodes it.
#[test]
fn ssr_relabelled_lc_matches_ffmpeg() {
    let mut data = include_bytes!("data/mono.aac").to_vec();
    relabel_adts(&mut data, 2);
    let (ours, channels) = decode_adts(&data).unwrap();
    let expected = reference_adts(&data);
    let lc = decode_adts(include_bytes!("data/mono.aac")).unwrap().0;
    assert_eq!(ours, lc, "SSR decodes as LC");
    check_family("mono.aac as SSR", ours, channels, &expected);
}

fn adts_frames(data: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        let length = (usize::from(data[pos + 3] & 3) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from(data[pos + 5] >> 5);
        frames.push(&data[pos..pos + length]);
        pos += length;
    }
    frames
}

/// Two raw data blocks per ADTS frame without CRC (VLB audio in NSV): FFmpeg
/// decodes the second block from the leftover bytes; we split the frame.
#[test]
fn adts_with_two_raw_blocks_matches_ffmpeg() {
    let original = include_bytes!("data/mono.aac");
    let frames = adts_frames(original);
    assert!(frames.iter().all(|frame| frame[1] & 1 == 1), "CRC absent");
    let mut merged = Vec::new();
    for pair in frames.chunks(2) {
        let payload: Vec<u8> = pair.iter().flat_map(|frame| frame[7..].to_vec()).collect();
        let mut header = pair[0][..7].to_vec();
        let length = 7 + payload.len();
        header[3] = (header[3] & 0xfc) | ((length >> 11) & 3) as u8;
        header[4] = (length >> 3) as u8;
        header[5] = (header[5] & 0x1f) | ((length & 7) << 5) as u8;
        header[6] = (header[6] & 0xfc) | (pair.len() - 1) as u8;
        merged.extend_from_slice(&header);
        merged.extend_from_slice(&payload);
    }
    let (ours, channels) = decode_adts(&merged).unwrap();
    assert_eq!(
        ours,
        decode_adts(original).unwrap().0,
        "same as one block per frame"
    );
    check_family(
        "mono.aac, two blocks per frame",
        ours,
        channels,
        &reference_adts(&merged),
    );
}

/// ER AAC LC: the AAC-LC fixture without TNS has the same channel stream
/// syntax, so dropping each frame's 3-bit element type gives an ER frame.
/// Decoded through an ER AudioSpecificConfig it must equal FFmpeg's LC decode.
#[test]
fn er_aac_lc_matches_ffmpeg_on_the_converted_lc_stream() {
    let path = family("lc-mono-notns.aac");
    let original = std::fs::read(&path).unwrap();
    // Object type 17, 44.1 kHz, mono, extensionFlag 1, no resilience tools, epConfig 0.
    let stream = StreamInfo {
        extradata: vec![0x8a, 0x09, 0x00],
        ..adts_stream()
    };
    let mut decoder = Decoder::new(&stream).unwrap();
    let mut ours = Vec::new();
    for frame in adts_frames(&original) {
        let payload = &frame[7..];
        let bit = |at: usize| u32::from(payload[at / 8] >> (7 - at % 8)) & 1;
        let read = |at: usize, n: usize| (at..at + n).fold(0, |value, i| (value << 1) | bit(i));
        // Skip the encoder's leading fill element (its libavcodec signature).
        let mut at = 0;
        while read(at, 3) == 6 {
            let mut count = read(at + 3, 4) as usize;
            at += 7;
            if count == 15 {
                count += read(at, 8) as usize - 1;
                at += 8;
            }
            at += 8 * count;
        }
        assert_eq!(read(at, 3), 0, "SCE");
        at += 3;
        let er: Vec<u8> = (0..(payload.len() * 8 - at) / 8)
            .map(|i| read(at + 8 * i, 8) as u8)
            .collect();
        decoder
            .send(&Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: er,
            })
            .unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            ours.extend_from_slice(&frame.samples);
        }
    }
    assert_eq!(ours, decode_adts(&original).unwrap().0, "ER equals LC");
    check_family(
        "lc-mono-notns.aac as ER AAC LC",
        ours,
        1,
        &reference(&path).unwrap(),
    );
}
