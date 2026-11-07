//! PCM oracle tests against FFmpeg.
//!
//! Every sample layout is generated from a FATE reference WAV, decoded by this crate and compared
//! with FFmpeg's integer output for the very same bytes. 24-bit samples are compared through
//! `s32le` (FFmpeg left aligns them); the crate keeps them right aligned, so the test shifts.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-pcm --test oracle -- --nocapture
//! ```

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_pcm::{Decoder, NativeSamples, SampleFormat};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Case {
    name: &'static str,
    codec: &'static str,
    source: &'static str,
    rate: u32,
    channels: u16,
    bits: u32,
    float: bool,
    /// Shift applied to our right-aligned integer before comparing with FFmpeg's output.
    shift: u32,
}

const CASES: [Case; 12] = [
    Case {
        name: "u8",
        codec: "pcm_u8",
        source: "luckynight_2ch_44kHz_s16.wav",
        rate: 44_100,
        channels: 2,
        bits: 8,
        float: false,
        shift: 8,
    },
    Case {
        name: "s8",
        codec: "pcm_s8",
        source: "luckynight_2ch_44kHz_s16.wav",
        rate: 44_100,
        channels: 2,
        bits: 8,
        float: false,
        shift: 8,
    },
    Case {
        name: "s16le",
        codec: "pcm_s16le",
        source: "luckynight_2ch_44kHz_s16.wav",
        rate: 44_100,
        channels: 2,
        bits: 16,
        float: false,
        shift: 0,
    },
    Case {
        name: "s16be",
        codec: "pcm_s16be",
        source: "luckynight_2ch_44kHz_s16.wav",
        rate: 44_100,
        channels: 2,
        bits: 16,
        float: false,
        shift: 0,
    },
    Case {
        name: "s24le",
        codec: "pcm_s24le",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 24,
        float: false,
        shift: 8,
    },
    Case {
        name: "s24be",
        codec: "pcm_s24be",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 24,
        float: false,
        shift: 8,
    },
    Case {
        name: "s32le",
        codec: "pcm_s32le",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 32,
        float: false,
        shift: 0,
    },
    Case {
        name: "s32be",
        codec: "pcm_s32be",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 32,
        float: false,
        shift: 0,
    },
    Case {
        name: "f32le",
        codec: "pcm_f32le",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 32,
        float: true,
        shift: 0,
    },
    Case {
        name: "f32be",
        codec: "pcm_f32be",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 32,
        float: true,
        shift: 0,
    },
    Case {
        name: "f64le",
        codec: "pcm_f64le",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 64,
        float: true,
        shift: 0,
    },
    Case {
        name: "f64be",
        codec: "pcm_f64be",
        source: "divertimenti_2ch_96kHz_s24.wav",
        rate: 96_000,
        channels: 2,
        bits: 64,
        float: true,
        shift: 0,
    },
];

fn stream(name: &str, rate: u32, channels: u16) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: if name == "pcm_s16le" {
            Codec::Pcm
        } else {
            Codec::Other(name.into())
        },
        time_base: Rational {
            num: 1,
            den: rate as i64,
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: rate,
        channels,
    }
}

fn raw_path(case: &Case) -> PathBuf {
    workspace()
        .join("target/pcm-corpus")
        .join(format!("{}.raw", case.name))
}

fn generate(case: &Case) -> bool {
    let path = raw_path(case);
    if path.is_file() {
        return true;
    }
    let source = workspace()
        .join("target/fate/audio-reference")
        .join(case.source);
    let status = Command::new("nice")
        .args(["-n", "19", "ffmpeg", "-v", "error", "-y", "-i"])
        .arg(&source)
        .args(["-c:a", case.codec, "-f", case.name])
        .arg(&path)
        .status()
        .expect("ffmpeg");
    status.success()
}

fn reference(case: &Case, path: &Path) -> Vec<u8> {
    let (codec, format) = if case.float {
        if case.bits == 64 {
            ("pcm_f64le", "f64le")
        } else {
            ("pcm_f32le", "f32le")
        }
    } else if case.bits == 16 || case.bits == 8 {
        ("pcm_s16le", "s16le")
    } else {
        ("pcm_s32le", "s32le")
    };
    let mut command = Command::new("nice");
    command.args([
        "-n",
        "19",
        "ffmpeg",
        "-v",
        "error",
        "-threads",
        "2",
        "-f",
        case.name,
        "-ar",
        &case.rate.to_string(),
        "-ac",
        &case.channels.to_string(),
        "-i",
    ]);
    command.arg(path).args(["-c:a", codec, "-f", format, "-"]);
    let output = command.output().expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn native_bytes(samples: &NativeSamples, case: &Case) -> Vec<u8> {
    let mut out = Vec::new();
    match samples {
        NativeSamples::Int(values) => {
            if case.bits <= 16 {
                for value in values {
                    out.extend_from_slice(&((value << case.shift) as i16).to_le_bytes());
                }
            } else {
                for value in values {
                    out.extend_from_slice(&(value << case.shift).to_le_bytes());
                }
            }
        }
        NativeSamples::Float(values) => {
            for value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
        NativeSamples::Double(values) => {
            for value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    out
}

#[test]
fn all_raw_formats_match_ffmpeg() {
    let mut checked = 0;
    for case in &CASES {
        if !generate(case) {
            println!("skipping {} (ffmpeg could not generate it)", case.name);
            continue;
        }
        let path = raw_path(case);
        let data = std::fs::read(&path).unwrap();
        let mut decoder =
            Decoder::new(&stream(case.codec, case.rate, case.channels)).expect("decoder");
        let frame = decoder
            .decode_packet(&data, Some(0))
            .expect("decode packet");
        assert_eq!(frame.samples.len() % case.channels as usize, 0);
        let ours = native_bytes(&frame.samples, case);
        let theirs = reference(case, &path);
        assert_eq!(
            ours.len(),
            theirs.len(),
            "{} byte count ({} vs {})",
            case.name,
            ours.len(),
            theirs.len()
        );
        assert_eq!(ours, theirs, "{} samples", case.name);
        checked += 1;
    }
    assert_eq!(checked, CASES.len(), "not every PCM format was checked");
}

#[test]
fn pts_follows_packets_and_sample_counts() {
    let case = &CASES[2];
    generate(case);
    let data = std::fs::read(raw_path(case)).unwrap();
    let frame_bytes = 2 * case.channels as usize;
    let chunk = 1000 * frame_bytes;
    let mut decoder = Decoder::new(&stream(case.codec, case.rate, case.channels)).expect("decoder");
    let mut pts = 0i64;
    let mut frames = 0;
    for block in data.chunks(chunk) {
        if block.len() < frame_bytes {
            break;
        }
        decoder
            .send(&Packet {
                stream: 0,
                pts: Some(pts),
                dts: None,
                duration: None,
                keyframe: true,
                data: block.to_vec(),
            })
            .expect("send");
        let frame = decoder.receive().expect("receive").expect("frame");
        assert_eq!(frame.pts, pts);
        assert_eq!(
            frame.samples.len() / case.channels as usize,
            block.len() / frame_bytes
        );
        pts += (block.len() / frame_bytes) as i64;
        frames += 1;
    }
    assert!(frames > 10);
    decoder.flush();
    assert!(decoder.receive().expect("receive").is_none());
}

#[test]
fn format_names_round_trip() {
    for case in &CASES {
        let format = SampleFormat::from_codec(&Codec::Other(case.codec.into())).unwrap();
        assert_eq!(format.name(), case.codec);
        assert_eq!(format.bits_per_sample(), case.bits);
        assert_eq!(format.is_float(), case.float);
    }
    assert_eq!(
        SampleFormat::from_codec(&Codec::Pcm).unwrap(),
        SampleFormat::S16Le
    );
    assert_eq!(
        SampleFormat::from_codec(&Codec::Other("pcm_bluray".into())).unwrap(),
        SampleFormat::BluRay
    );
}
