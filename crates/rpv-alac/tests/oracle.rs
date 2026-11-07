//! ALAC oracle tests against FFmpeg.
//!
//! The committed fixtures and the files generated in `target/alac-corpus` are decoded through
//! the real MP4/Matroska demuxers and compared sample for sample with FFmpeg. The comparison uses
//! the native integer bytes (`s16le` for 16 bit, `s32le` for 20/24/32 bit), never float output.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-alac --test oracle -- --nocapture
//! ```

use rpv_alac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_mp4::Mp4Demuxer;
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

struct Decoded {
    bits: u32,
    channels: u16,
    frames: Vec<(i64, usize)>,
    bytes: Vec<u8>,
}

fn native_bytes(samples: &[i32], bits: u32) -> Vec<u8> {
    let shift = match bits {
        20 => 12,
        24 => 8,
        _ => 0,
    };
    let mut out = Vec::with_capacity(samples.len() * if bits == 16 { 2 } else { 4 });
    for sample in samples {
        if bits == 16 {
            out.extend_from_slice(&(*sample as i16).to_le_bytes());
        } else {
            out.extend_from_slice(&(sample << shift).to_le_bytes());
        }
    }
    out
}

fn decode(mut demux: Box<dyn Demuxer>) -> Decoded {
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Alac)
        .cloned()
        .expect("ALAC stream");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let bits = decoder.streaminfo().bit_depth as u32;
    let channels = decoder.streaminfo().channels as u16;
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        let frame = decoder
            .decode_packet(&packet.data, packet.pts)
            .expect("decode packet");
        frames.push((frame.pts, frame.samples.len() / frame.channels as usize));
        bytes.extend_from_slice(&native_bytes(&frame.samples, bits));
    }
    Decoded {
        bits,
        channels,
        frames,
        bytes,
    }
}

fn reference(path: &Path, bits: u32) -> (Vec<u8>, Vec<(i64, usize)>) {
    let codec = if bits == 16 { "pcm_s16le" } else { "pcm_s32le" };
    let format = if bits == 16 { "s16le" } else { "s32le" };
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
    let demux: Box<dyn Demuxer> = if path
        .extension()
        .is_some_and(|extension| extension == "mka" || extension == "mkv")
    {
        Box::new(MkvDemuxer::open(path).expect("mkv"))
    } else {
        Box::new(Mp4Demuxer::open(path).expect("mp4"))
    };
    let decoded = decode(demux);
    let (bytes, frames) = reference(path, decoded.bits);
    assert_eq!(
        decoded.frames.len(),
        frames.len(),
        "{} frame count",
        path.display()
    );
    for (index, (ours, theirs)) in decoded.frames.iter().zip(&frames).enumerate() {
        assert_eq!(ours, theirs, "{} frame {index}", path.display());
    }
    assert_eq!(
        decoded.bytes.len(),
        bytes.len(),
        "{} byte count",
        path.display()
    );
    assert_eq!(decoded.bytes, bytes, "{} samples", path.display());
    assert!(decoded.channels > 0);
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
    let corpus = workspace().join("target/alac-corpus");
    std::fs::create_dir_all(&corpus).unwrap();
    let source16 = corpus.join("src16.wav");
    let source51 = corpus.join("src51.wav");
    let source71 = corpus.join("src71.wav");
    if !source16.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=pink:amplitude=0.7:sample_rate=44100:duration=2",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
            source16.to_str().unwrap(),
        ]);
    }
    if !source51.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=white:amplitude=0.8:sample_rate=48000:duration=2",
            "-ac",
            "6",
            "-c:a",
            "pcm_s24le",
            source51.to_str().unwrap(),
        ]);
    }
    if !source71.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=white:amplitude=0.6:sample_rate=48000:duration=1",
            "-ac",
            "8",
            "-c:a",
            "pcm_s24le",
            source71.to_str().unwrap(),
        ]);
    }
    let recipes: [(&str, &Path, &[&str]); 5] = [
        ("alac-16.m4a", &source16, &["-c:a", "alac"]),
        (
            "alac-16-verbatim.m4a",
            &source16,
            &["-c:a", "alac", "-compression_level", "0"],
        ),
        ("alac-51-24.m4a", &source51, &["-c:a", "alac"]),
        ("alac-16.mka", &source16, &["-c:a", "alac"]),
        (
            "alac-71-24.m4a",
            &source71,
            &["-ac", "8", "-channel_layout", "7.1(wide)", "-c:a", "alac"],
        ),
    ];
    for (name, source, options) in recipes {
        let path = corpus.join(name);
        if path.is_file() {
            continue;
        }
        let mut args: Vec<&str> = vec!["-i", source.to_str().unwrap()];
        args.extend_from_slice(options);
        args.push(path.to_str().unwrap());
        ffmpeg(&args);
    }
    corpus
}

#[test]
fn committed_and_generated_fixtures_match_ffmpeg() {
    let corpus = ensure_corpus();
    let mut paths = vec![
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-20.m4a"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-32.m4a"),
    ];
    if let Ok(entries) = std::fs::read_dir(&corpus) {
        let mut generated: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "m4a" || extension == "mka")
            })
            .collect();
        generated.sort();
        paths.extend(generated);
    }
    for required in [
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-20.m4a"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-32.m4a"),
    ] {
        assert!(required.is_file(), "missing fixture {}", required.display());
    }
    let mut checked = 0;
    for path in paths {
        if !path.is_file() {
            continue;
        }
        check(&path);
        println!(
            "{}: {} bits, {} channels",
            path.display(),
            check_bits(&path),
            check_channels(&path)
        );
        checked += 1;
    }
    assert!(
        checked >= 7,
        "too few ALAC fixtures were checked: {checked}"
    );
}

fn check_bits(path: &Path) -> u32 {
    let demux: Box<dyn Demuxer> = if path
        .extension()
        .is_some_and(|extension| extension == "mka" || extension == "mkv")
    {
        Box::new(MkvDemuxer::open(path).unwrap())
    } else {
        Box::new(Mp4Demuxer::open(path).unwrap())
    };
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::Alac)
        .unwrap();
    Decoder::new(stream).unwrap().streaminfo().bit_depth as u32
}

fn check_channels(path: &Path) -> u16 {
    let demux: Box<dyn Demuxer> = if path
        .extension()
        .is_some_and(|extension| extension == "mka" || extension == "mkv")
    {
        Box::new(MkvDemuxer::open(path).unwrap())
    } else {
        Box::new(Mp4Demuxer::open(path).unwrap())
    };
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::Alac)
        .unwrap();
    Decoder::new(stream).unwrap().streaminfo().channels as u16
}

#[test]
fn audio_decoder_interface_matches_native() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-20.m4a");
    let mut demux = Mp4Demuxer::open(&path).expect("mp4");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::Alac)
        .cloned()
        .unwrap();
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut frames = 0;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        let native = decoder
            .decode_packet(&packet.data, packet.pts)
            .expect("decode");
        decoder.send(&packet).expect("send");
        let audio = decoder.receive().expect("receive").expect("frame");
        assert_eq!(audio.pts, native.pts);
        assert_eq!(audio.channels, native.channels);
        assert_eq!(
            audio.samples.len(),
            native.samples.len(),
            "interleaved sample count"
        );
        let scale = (1u64 << (native.bits_per_sample - 1)) as f32;
        for (ours, theirs) in audio.samples.iter().zip(&native.samples) {
            assert_eq!(*ours, *theirs as f32 / scale);
        }
        frames += 1;
    }
    assert!(frames > 0);
}
