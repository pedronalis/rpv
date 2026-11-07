//! Oracle tests against FFmpeg's MLP/TrueHD decoders.
//!
//! The FATE samples are raw access-unit streams. Every access unit is decoded and the native
//! integers are compared with FFmpeg's integer output: `s32le` for 24-bit TrueHD (FFmpeg writes
//! the 24-bit sample left aligned, so ours is shifted by 8) and `s16le` for 16-bit MLP. Any
//! differing sample is a failure.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-truehd --test oracle -- --nocapture
//! ```

use rpv_core::{Codec, Rational};
use rpv_truehd::{Decoder, access_unit_length};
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

struct Decoded {
    bits: u32,
    channels: u16,
    rate: u32,
    frames: Vec<usize>,
    samples: Vec<i32>,
}

fn decode_raw(path: &Path, codec: Codec) -> Decoded {
    let data = std::fs::read(path).expect("sample");
    let mut decoder = Decoder::from_codec(
        &codec,
        Rational {
            num: 1,
            den: 48_000,
        },
    )
    .expect("decoder");
    let mut out = Decoded {
        bits: 0,
        channels: 0,
        rate: 0,
        frames: Vec::new(),
        samples: Vec::new(),
    };
    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let Some(length) = access_unit_length(&data[pos..]) else {
            break;
        };
        if length > data.len() - pos {
            break;
        }
        if let Some(frame) = decoder
            .decode_access_unit(&data[pos..pos + length])
            .expect("decode")
        {
            if out.channels == 0 {
                out.bits = frame.bits_per_sample;
                out.channels = frame.channels;
                out.rate = frame.sample_rate;
            }
            assert_eq!(frame.channels, out.channels, "channel count changed");
            assert_eq!(frame.bits_per_sample, out.bits, "bit depth changed");
            out.frames.push(frame.samples.len() / out.channels as usize);
            out.samples.extend_from_slice(&frame.samples);
        }
        pos += length;
    }
    assert_eq!(decoder.integrity_failures(), 0, "integrity checks");
    out
}

fn reference(path: &Path, decoded: &Decoded) -> Vec<i32> {
    let format = if decoded.bits > 16 { "s32le" } else { "s16le" };
    let codec_name = if decoded.bits > 16 {
        "pcm_s32le"
    } else {
        "pcm_s16le"
    };
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", codec_name, "-f", format, "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    if decoded.bits > 16 {
        output
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| i32::from_le_bytes(*bytes))
            .collect()
    } else {
        output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| i16::from_le_bytes(*bytes) as i32)
            .collect()
    }
}

fn check(path: &Path, codec: Codec) {
    assert!(path.is_file(), "missing sample {}", path.display());
    let decoded = decode_raw(path, codec);
    let reference = reference(path, &decoded);
    let expected: Vec<i32> = if decoded.bits > 16 {
        decoded
            .samples
            .iter()
            .map(|sample| sample.wrapping_shl(8))
            .collect()
    } else {
        decoded.samples.clone()
    };
    assert!(
        !decoded.frames.is_empty(),
        "{} decoded no frames",
        path.display()
    );
    assert_eq!(
        expected.len(),
        reference.len(),
        "{} sample count",
        path.display()
    );
    if expected != reference {
        let at = expected
            .iter()
            .zip(&reference)
            .position(|(ours, theirs)| ours != theirs)
            .unwrap();
        let sample = at / decoded.channels as usize;
        let channel = at % decoded.channels as usize;
        panic!(
            "{} first difference at sample {sample} channel {channel}: ours {} ffmpeg {}",
            path.display(),
            expected[at],
            reference[at]
        );
    }
    println!(
        "{}: {} frames, {} samples, {} channels, {} bits, {} Hz",
        path.display(),
        decoded.frames.len(),
        decoded.samples.len() / decoded.channels as usize,
        decoded.channels,
        decoded.bits,
        decoded.rate
    );
}

#[test]
fn fate_atmos_truehd() {
    let path = workspace().join("target/fate/truehd/atmos.thd");
    check(&path, Codec::TrueHd);
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-y", "-threads", "2"])
        .args(args)
        .status()
        .expect("ffmpeg");
    assert!(status.success(), "ffmpeg {args:?}");
}

/// Encodes deterministic noise through FFmpeg's own `truehd` and `mlp` encoders. This covers
/// layouts and coding tools the FATE samples do not use (5.1, 7.1 and 16-bit MLP).
fn ensure_synthetic() -> [PathBuf; 5] {
    let dir = workspace().join("target/truehd-synth");
    std::fs::create_dir_all(&dir).unwrap();
    let wav51 = dir.join("src51.wav");
    let wav71 = dir.join("src71.wav");
    let wav20 = dir.join("src20.wav");
    let thd51 = dir.join("out51.thd");
    let thd71 = dir.join("out71.thd");
    let mlp20 = dir.join("out20.mlp");
    let wav24 = dir.join("src24.wav");
    let mlp24 = dir.join("out24.mlp");
    let mlp51 = dir.join("out51.mlp");
    if !wav51.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=pink:amplitude=0.6:sample_rate=48000:duration=3",
            "-ac",
            "6",
            "-c:a",
            "pcm_s24le",
            wav51.to_str().unwrap(),
        ]);
    }
    if !wav71.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=white:amplitude=0.5:sample_rate=48000:duration=3",
            "-ac",
            "8",
            "-c:a",
            "pcm_s24le",
            wav71.to_str().unwrap(),
        ]);
    }
    if !wav20.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=3",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
            wav20.to_str().unwrap(),
        ]);
    }
    if !wav24.is_file() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "anoisesrc=color=brown:amplitude=0.7:sample_rate=44100:duration=3",
            "-ac",
            "2",
            "-c:a",
            "pcm_s24le",
            wav24.to_str().unwrap(),
        ]);
    }
    if !thd51.is_file() {
        ffmpeg(&[
            "-i",
            wav51.to_str().unwrap(),
            "-strict",
            "-2",
            "-c:a",
            "truehd",
            "-f",
            "truehd",
            thd51.to_str().unwrap(),
        ]);
    }
    if !thd71.is_file() {
        ffmpeg(&[
            "-i",
            wav71.to_str().unwrap(),
            "-strict",
            "-2",
            "-c:a",
            "truehd",
            "-f",
            "truehd",
            thd71.to_str().unwrap(),
        ]);
    }
    if !mlp20.is_file() {
        ffmpeg(&[
            "-i",
            wav20.to_str().unwrap(),
            "-strict",
            "-2",
            "-c:a",
            "mlp",
            "-f",
            "mlp",
            mlp20.to_str().unwrap(),
        ]);
    }
    if !mlp51.is_file() {
        ffmpeg(&[
            "-i",
            wav51.to_str().unwrap(),
            "-strict",
            "-2",
            "-c:a",
            "mlp",
            "-f",
            "mlp",
            mlp51.to_str().unwrap(),
        ]);
    }
    if !mlp24.is_file() {
        ffmpeg(&[
            "-i",
            wav24.to_str().unwrap(),
            "-strict",
            "-2",
            "-c:a",
            "mlp",
            "-f",
            "mlp",
            mlp24.to_str().unwrap(),
        ]);
    }
    [thd51, thd71, mlp20, mlp24, mlp51]
}

#[test]
fn synthetic_encoder_corpus() {
    let [thd51, thd71, mlp20, mlp24, mlp51] = ensure_synthetic();
    check(&thd51, Codec::TrueHd);
    check(&thd71, Codec::TrueHd);
    check(&mlp20, Codec::Other("mlp".into()));
    check(&mlp24, Codec::Other("mlp".into()));
    check(&mlp51, Codec::Other("mlp".into()));
}

#[test]
fn fate_mlp_lossless() {
    let path = workspace().join("target/fate/lossless-audio/luckynight-partial.mlp");
    check(&path, Codec::Other("mlp".into()));
}

/// Sixty seconds of a real 7.1 Atmos remux, prepared once with:
///
/// ```text
/// ffmpeg -ss 300 -t 60 -i Dragonslayer...mkv -map 0:3 -c:a copy -f truehd \
///     target/truehd-real-60s.thd
/// ```
///
/// The raw file is not committed; the test is ignored when it is absent. The whole file is
/// compared (the seek lands on a major sync, so it covers more than the requested 60 s), which
/// includes the required 60 s window.
#[test]
#[ignore = "needs target/truehd-real-60s.thd from a real remux"]
fn real_remux_60s() {
    let path = workspace().join("target/truehd-real-60s.thd");
    if !path.is_file() {
        eprintln!("skipping: {} is absent", path.display());
        return;
    }
    check(&path, Codec::TrueHd);
}
