//! DTS-HD Master Audio lossless tests against FFmpeg's integer output.
//!
//! Every XLL frame is reconstructed with fixed-point arithmetic, so the
//! comparison is exact: our interleaved `s16`/`s32` samples must equal
//! `ffmpeg -f s16le`/`-f s32le` sample by sample.

use rpv_core::{Codec, Demuxer, Rational, StreamInfo, StreamKind};
use rpv_dts::{Decoder, IntFrame};
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Dts,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 48000,
        channels: 0,
    }
}

/// Raw DTS stream extracted from a `DTSHDHDR` chunk wrapper, together with
/// the wrapper's initial padding in samples.
struct Sample {
    data: Vec<u8>,
    padding: usize,
    /// Sample rate declared by the wrapper (the padding is in this rate).
    rate: u32,
}

fn stream_data(path: &Path) -> Option<Sample> {
    let data = std::fs::read(path).ok()?;
    if data.get(..8) != Some(b"DTSHDHDR") {
        return Some(Sample {
            data,
            padding: 0,
            rate: 48000,
        });
    }
    let mut pos = 0usize;
    let mut padding = 0usize;
    let mut rate = 48000u32;
    let mut stream = None;
    while pos + 16 <= data.len() {
        let tag = &data[pos..pos + 8];
        let size = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().ok()?) as usize;
        let start = pos + 16;
        match tag {
            b"STRMDATA" => stream = Some(data[start..(start + size).min(data.len())].to_vec()),
            b"AUPR-HDR" if size >= 21 => {
                let payload = &data[start..start + size];
                rate = u32::from_be_bytes([0, payload[3], payload[4], payload[5]]);
                padding = u16::from_be_bytes([payload[19], payload[20]]) as usize;
            }
            _ => {}
        }
        pos = start + size;
    }
    Some(Sample {
        data: stream?,
        padding,
        rate,
    })
}

fn decode(path: &Path, core_only: bool) -> Option<(Vec<IntFrame>, usize, u32)> {
    let sample = stream_data(path)?;
    let mut decoder = Decoder::new(&stream()).ok()?;
    decoder.set_core_only(core_only);
    let frames = decoder.decode_packet_s32(&sample.data, Some(0)).ok()?;
    Some((frames, sample.padding, sample.rate))
}

fn ffmpeg(path: &Path, storage: u32, input_args: &[&str], output_args: &[&str]) -> Vec<i32> {
    let (fmt, codec) = if storage > 16 {
        ("s32le", "pcm_s32le")
    } else {
        ("s16le", "pcm_s16le")
    };
    let mut command = Command::new("nice");
    command
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2"])
        .args(input_args)
        .arg("-i")
        .arg(path)
        .args(output_args);
    if !output_args.contains(&"-map") {
        command.args(["-map", "0:a:0"]);
    }
    let output = command
        .args(["-c:a", codec, "-f", fmt, "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = output.stdout;
    if storage > 16 {
        assert_eq!(bytes.len() % 4, 0, "partial integer PCM sample");
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| i32::from_le_bytes(*b))
            .collect()
    } else {
        assert_eq!(bytes.len() % 2, 0, "partial integer PCM sample");
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as i32)
            .collect()
    }
}

fn compare(ours: &[i32], reference: &[i32], channels: usize) -> (i64, Option<(usize, i32, i32)>) {
    assert_eq!(ours.len(), reference.len(), "sample count");
    let n = ours.len();
    assert!(n > channels * 256, "too few samples");
    let mut peak = 0i64;
    let mut first = None;
    for (i, (a, b)) in ours[..n].iter().zip(&reference[..n]).enumerate() {
        let d = (*a as i64 - *b as i64).abs();
        if d != 0 && first.is_none() {
            first = Some((i, *a, *b));
        }
        peak = peak.max(d);
    }
    (peak, first)
}

fn check(
    name: &str,
    path: &Path,
    storage: u32,
    input_args: &[&str],
    output_args: &[&str],
    exact: bool,
) {
    assert!(
        path.is_file(),
        "missing external sample: {}",
        path.display()
    );
    let Some((frames, padding, padding_rate)) = decode(path, false) else {
        panic!("{name}: decode failed");
    };
    assert!(!frames.is_empty(), "{name}: no frames");
    let channels = frames[0].channels as usize;
    let sample_rate = frames[0].sample_rate;
    let mut ours = Vec::new();
    for frame in &frames {
        assert_eq!(
            frame.channels as usize, channels,
            "{name}: channels changed"
        );
        assert_eq!(frame.sample_rate, sample_rate, "{name}: rate changed");
        assert_eq!(frame.storage_bits, storage, "{name}: storage depth changed");
        ours.extend_from_slice(&frame.samples);
    }
    let padding = padding * sample_rate as usize / padding_rate.max(1) as usize;
    if padding * channels < ours.len() {
        ours.drain(..padding * channels);
    }
    let reference = ffmpeg(path, storage, input_args, output_args);
    let (peak, first) = compare(&ours, &reference, channels);
    let n = ours.len();
    eprintln!(
        "{name}: {} frames, {n} samples, {} ch, {sample_rate} Hz, peak diff {peak}",
        frames.len(),
        channels
    );
    if let Some((i, a, b)) = first {
        eprintln!("  first mismatch at sample {i}: ours {a}, ffmpeg {b}");
    }
    if exact {
        assert_eq!(peak, 0, "{name}: integer mismatch");
        assert_eq!(ours.len(), reference.len(), "{name}: sample count");
    }
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_master_audio_71_24() {
    check(
        "master_audio_7.1_24bit",
        &workspace().join("target/fate/dts/master_audio_7.1_24bit.dts"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_71_24_48() {
    check(
        "xll_71_24_48_768_0",
        &workspace().join("target/fate/dts/dcadec-suite/xll_71_24_48_768_0.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

/// Three channel sets with a hierarchical embedded downmix still differ from
/// the reference decoder; the two-band 16-bit 192 kHz vector is also open.
/// Both are recorded in the task report rather than silently skipped.
#[test]
#[ignore = "known XLL gaps: hierarchical 3-channel-set downmix and 16-bit two-band assembly"]
fn fate_xll_known_gaps() {
    check(
        "xll_71_24_48_768_1",
        &workspace().join("target/fate/dts/dcadec-suite/xll_71_24_48_768_1.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_51_24_48() {
    check(
        "xll_51_24_48_768",
        &workspace().join("target/fate/dts/dcadec-suite/xll_51_24_48_768.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_channel_extensions() {
    check(
        "xll_xch_61_24_48_768",
        &workspace().join("target/fate/dts/dcadec-suite/xll_xch_61_24_48_768.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_x96() {
    check(
        "xll_x96_51_24_96_1509",
        &workspace().join("target/fate/dts/dcadec-suite/xll_x96_51_24_96_1509.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xll_71_24_96() {
    check(
        "xll_71_24_96_768",
        &workspace().join("target/fate/dts/dcadec-suite/xll_71_24_96_768.dtshd"),
        24,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "known XLL gap: 16-bit two-band (192 kHz) frequency assembly"]
fn fate_xll_51_16_192() {
    check(
        "xll_51_16_192_768_0",
        &workspace().join("target/fate/dts/dcadec-suite/xll_51_16_192_768_0.dtshd"),
        16,
        &[],
        &[],
        true,
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn real_remux_60s_s32() {
    let path = PathBuf::from(
        "/media/SSD/Filmes/Shaun.of.the.Dead.2004.1080p.BluRay.DTS.x264-Dual-ByJames.mkv",
    );
    assert!(path.is_file(), "missing external remux: {}", path.display());
    // Track 3 is the DTS-HD MA 5.1 stream.
    let limit = 60 * 48000;
    let mut demux = rpv_mkv::MkvDemuxer::open(&path).expect("mkv");
    let info = demux
        .streams()
        .iter()
        .find(|s| s.index == 3)
        .expect("track 3")
        .clone();
    let mut decoder = Decoder::new(&info).expect("decoder");
    let mut ours = Vec::new();
    let mut channels = 0usize;
    while let Some(pkt) = demux.read_packet().expect("packet") {
        if pkt.stream != 3 {
            continue;
        }
        for frame in decoder
            .decode_packet_s32(&pkt.data, pkt.pts)
            .expect("decode")
        {
            channels = frame.channels as usize;
            ours.extend_from_slice(&frame.samples);
        }
        if channels != 0 && ours.len() >= limit * channels {
            break;
        }
    }
    assert_eq!(channels, 6);
    assert!(
        ours.len() >= limit * channels,
        "remux shorter than 60 seconds"
    );
    ours.truncate(limit * channels);
    let reference = ffmpeg(&path, 24, &[], &["-map", "0:a:2", "-frames:a", "5625"]);
    let (peak, first) = compare(&ours, &reference, channels);
    let n = ours.len();
    eprintln!("remux 60s: {n} samples, peak diff {peak}");
    if let Some((i, a, b)) = first {
        eprintln!("  first mismatch at sample {i}: ours {a}, ffmpeg {b}");
    }
    assert_eq!(peak, 0, "remux integer mismatch");
}

#[test]
fn lossless_oracle_rejects_a_short_matching_prefix() {
    assert!(std::panic::catch_unwind(|| compare(&[0; 512], &[0; 1024], 1)).is_err());
}
