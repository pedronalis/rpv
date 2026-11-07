//! Container integration for PCM: Matroska, QuickTime/MP4 sample entries and Blu-ray LPCM in
//! M2TS. Every file is decoded through the real demuxer and compared with FFmpeg's integer PCM.

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_mp4::Mp4Demuxer;
use rpv_pcm::{Decoder, NativeSamples, SampleFormat};
use rpv_ts::TsDemuxer;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

fn is_pcm(codec: &Codec) -> bool {
    matches!(codec, Codec::Pcm) || matches!(codec, Codec::Other(name) if name.starts_with("pcm_"))
}

struct Decoded {
    bits: u32,
    float: bool,
    frames: Vec<(i64, usize)>,
    bytes: Vec<u8>,
}

fn native_bytes(samples: &NativeSamples, bits: u32) -> Vec<u8> {
    let shift = match bits {
        8 => 8,
        20 => 12,
        24 => 8,
        _ => 0,
    };
    let mut out = Vec::new();
    match samples {
        NativeSamples::Int(values) => {
            if bits <= 16 {
                for value in values {
                    out.extend_from_slice(&((*value << shift) as i16).to_le_bytes());
                }
            } else {
                for value in values {
                    out.extend_from_slice(&(*value << shift).to_le_bytes());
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

fn decode(mut demux: Box<dyn Demuxer>) -> Decoded {
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && is_pcm(&stream.codec))
        .cloned()
        .expect("PCM stream");
    let format = SampleFormat::from_codec(&stream.codec).expect("PCM format");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    let mut bits = format.bits_per_sample();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        let frame = decoder
            .decode_packet(&packet.data, packet.pts)
            .expect("decode");
        bits = frame.bits_per_sample;
        frames.push((frame.pts, frame.samples.len() / frame.channels as usize));
        bytes.extend_from_slice(&native_bytes(&frame.samples, frame.bits_per_sample));
    }
    assert!(!bytes.is_empty(), "no PCM samples decoded");
    Decoded {
        bits,
        float: format.is_float(),
        frames,
        bytes,
    }
}

fn reference(path: &Path, bits: u32, float: Option<u32>) -> (Vec<u8>, Vec<(i64, usize)>) {
    let (codec, format) = match float {
        Some(64) => ("pcm_f64le", "f64le"),
        Some(_) => ("pcm_f32le", "f32le"),
        None if bits <= 16 => ("pcm_s16le", "s16le"),
        None => ("pcm_s32le", "s32le"),
    };
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", codec, "-f", format, "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let frames = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "frame=pts,nb_samples",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(frames.status.success(), "ffprobe {}", path.display());
    let frames = String::from_utf8_lossy(&frames.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut fields = line.trim().split(',');
            let pts = fields.next().unwrap().parse().unwrap();
            let samples = fields.next().unwrap().parse().unwrap();
            (pts, samples)
        })
        .collect();
    (output.stdout, frames)
}

fn check(path: &Path) {
    let demux: Box<dyn Demuxer> = match path.extension().and_then(|value| value.to_str()) {
        Some("mka" | "mkv") => Box::new(MkvDemuxer::open(path).expect("mkv")),
        Some("ts" | "m2ts") => Box::new(TsDemuxer::open(path).expect("ts")),
        _ => Box::new(Mp4Demuxer::open(path).expect("mp4")),
    };
    let decoded = decode(demux);
    let float = decoded.float.then_some(decoded.bits);
    let (bytes, frames) = reference(path, decoded.bits, float);
    assert_eq!(
        decoded.bytes.len(),
        bytes.len(),
        "{} byte count",
        path.display()
    );
    assert_eq!(decoded.bytes, bytes, "{} samples", path.display());
    let frame_bytes =
        decoded.bytes.len() / decoded.frames.iter().map(|(_, count)| count).sum::<usize>();
    let total: usize = decoded.frames.iter().map(|(_, count)| count).sum();
    assert_eq!(total * frame_bytes, decoded.bytes.len());
    assert_eq!(
        frames.iter().map(|(_, count)| count).sum::<usize>(),
        total,
        "{} total sample count",
        path.display()
    );
    // The demuxers may packetize PCM differently from FFmpeg (MOV stores one PCM frame per
    // sample table entry), so compare the timestamp at the same sample offset instead of the
    // packet count.
    let mut offset = 0usize;
    let mut pts_at = std::collections::BTreeMap::new();
    for (pts, count) in &decoded.frames {
        pts_at.insert(offset, *pts);
        offset += count;
    }
    let mut ff_offset = 0usize;
    for (pts, count) in &frames {
        assert_eq!(
            pts_at.get(&ff_offset),
            Some(pts),
            "{} pts at sample {ff_offset}",
            path.display()
        );
        ff_offset += count;
    }
    assert_eq!(ff_offset, total);
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-y"])
        .args(args)
        .status()
        .expect("ffmpeg");
    assert!(status.success(), "ffmpeg {args:?}");
}

fn ensure_corpus() -> PathBuf {
    let corpus = workspace().join("target/pcm-corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    let sources = [
        ("src16.wav", "44100", "2", "pcm_s16le"),
        ("src24.wav", "48000", "2", "pcm_s24le"),
        ("src96.wav", "96000", "2", "pcm_s24le"),
        ("src2.wav", "48000", "2", "pcm_s16le"),
        ("src6.wav", "48000", "6", "pcm_s24le"),
    ];
    for (name, rate, channels, codec) in sources {
        let path = corpus.join(name);
        if path.is_file() {
            continue;
        }
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &format!("anoisesrc=color=pink:amplitude=0.6:sample_rate={rate}:duration=1"),
            "-ac",
            channels,
            "-c:a",
            codec,
            path.to_str().unwrap(),
        ]);
    }
    let recipes: [(&str, &str, &[&str]); 8] = [
        ("twos.mov", "src16.wav", &["-c:a", "pcm_s16be", "-f", "mov"]),
        ("sowt.mov", "src16.wav", &["-c:a", "pcm_s16le", "-f", "mov"]),
        ("in24.mov", "src24.wav", &["-c:a", "pcm_s24be", "-f", "mov"]),
        ("in32.mov", "src24.wav", &["-c:a", "pcm_s32be", "-f", "mov"]),
        ("fl32.mov", "src24.wav", &["-c:a", "pcm_f32be", "-f", "mov"]),
        ("fl64.mov", "src24.wav", &["-c:a", "pcm_f64be", "-f", "mov"]),
        (
            "lpcm96.mov",
            "src96.wav",
            &["-c:a", "pcm_s24be", "-f", "mov"],
        ),
        (
            "bluray-6.m2ts",
            "src6.wav",
            &[
                "-c:a",
                "pcm_bluray",
                "-mpegts_m2ts_mode",
                "1",
                "-f",
                "mpegts",
            ],
        ),
    ];
    for (name, source, options) in recipes {
        let path = corpus.join(name);
        if path.is_file() {
            continue;
        }
        let source_path = corpus.join(source);
        let mut args: Vec<&str> = vec!["-i", source_path.to_str().unwrap()];
        args.extend_from_slice(options);
        args.push(path.to_str().unwrap());
        ffmpeg(&args);
    }
    let stereo = corpus.join("bluray-2.m2ts");
    if !stereo.is_file() {
        ffmpeg(&[
            "-i",
            corpus.join("src2.wav").to_str().unwrap(),
            "-c:a",
            "pcm_bluray",
            "-mpegts_m2ts_mode",
            "1",
            "-f",
            "mpegts",
            stereo.to_str().unwrap(),
        ]);
    }
    corpus
}

#[test]
fn containers_match_ffmpeg() {
    let corpus = ensure_corpus();
    let candidates = [
        corpus.join("twos.mov"),
        corpus.join("sowt.mov"),
        corpus.join("in24.mov"),
        corpus.join("in32.mov"),
        corpus.join("fl32.mov"),
        corpus.join("fl64.mov"),
        corpus.join("lpcm96.mov"),
        corpus.join("bluray-6.m2ts"),
        corpus.join("bluray-2.m2ts"),
    ];
    let mut checked = 0;
    for path in candidates {
        if !path.is_file() {
            println!("skipping missing {}", path.display());
            continue;
        }
        check(&path);
        checked += 1;
    }
    assert!(checked >= 4, "too few PCM containers were checked");
}
