//! Bit-exact comparison with FFmpeg's `ape` decoder on fixtures made by Monkey's Audio 13.46
//! (`tests/data/generate.sh`); `expected.sha256` holds the digest of FFmpeg's decode of each
//! one in FFmpeg's own sample format.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Demuxer, Packet};
use std::path::PathBuf;

fn decode_all(name: &str) -> (Vec<u8>, usize) {
    let ape = load(name);
    let mut decoder = ape.decoder();
    let samples: Vec<i32> = ape
        .packets
        .iter()
        .flat_map(|packet| {
            decoder
                .decode_packet(packet)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
        })
        .collect();
    (ffmpeg_bytes(&samples, ape.bits), ape.packets.len())
}

#[test]
fn matches_the_committed_ffmpeg_digests() {
    let fixtures = fixtures();
    assert_eq!(fixtures.len(), 18);
    let mut multi_frame = 0;
    for (name, _, digest) in &fixtures {
        let (bytes, packets) = decode_all(name);
        assert!(bytes.len() > 8000 || name.starts_with("silence"), "{name}");
        assert_eq!(&sha256(&bytes), digest, "{name}");
        multi_frame += usize::from(packets > 1);
    }
    assert_eq!(multi_frame, 2);
}

#[test]
fn matches_live_ffmpeg() {
    for (name, format, _) in fixtures() {
        let expected = ffmpeg(&data(&format!("{name}.ape")), &format);
        assert_same(&decode_all(&name).0, &expected, &name);
    }
}

#[test]
fn audio_decoder_scales_and_continues_timestamps() {
    for name in ["long16-c2000", "long24-c3000", "mono8-c2000"] {
        let ape = load(name);
        let mut decoder = ape.decoder();
        let mut reference = ape.decoder();
        let scale = f64::from(1u32 << (ape.bits - 1));
        let mut expected_pts = 0;
        for (index, data) in ape.packets.iter().enumerate() {
            let packet = Packet {
                stream: 0,
                pts: (index == 0).then_some(0),
                dts: None,
                duration: None,
                keyframe: true,
                data: data.clone(),
            };
            decoder.send(&packet).unwrap();
            let out = decoder.receive().unwrap().unwrap();
            let raw = reference.decode_packet(data).unwrap();
            assert_eq!(out.pts, expected_pts, "{name}");
            assert_eq!(out.channels, ape.info.channels);
            assert_eq!(out.samples.len(), raw.len());
            assert!(
                out.samples
                    .iter()
                    .zip(&raw)
                    .all(|(f, &i)| *f == (f64::from(i) / scale) as f32),
                "{name}"
            );
            expected_pts += (raw.len() / usize::from(ape.info.channels)) as i64;
        }
        assert!(decoder.receive().unwrap().is_none());
    }
}

/// Every `.ape` file in the directory `RPV_APE_DIR` names (FFmpeg's FATE and sample
/// files, say, as `scripts/fetch-ape-old.sh` downloads them) matches FFmpeg in its lenient
/// mode, which keeps the decoding steps before an error in a truncated frame: the same
/// sample count and every sample equal. Files FFmpeg's demuxer refuses are skipped.
#[test]
fn matches_ffmpeg_on_external_files() {
    let Some(dir) = std::env::var_os("RPV_APE_DIR").map(PathBuf::from) else {
        eprintln!("RPV_APE_DIR unset; skipped");
        return;
    };
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "ape"))
        .collect();
    paths.sort();
    let mut failures = Vec::new();
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(mut demux) = rpv_ape::ApeDemuxer::from_bytes(std::fs::read(path).unwrap()) else {
            eprintln!("{name}: refused by the demuxer");
            continue;
        };
        let info = demux.streams()[0].clone();
        let bits = demux.bits_per_sample();
        let header = rpv_ape::Header::parse(&info.extradata).unwrap();
        let mut decoder = rpv_ape::Decoder::new(&info, bits).unwrap();
        let mut samples = Vec::new();
        let mut errors = 0;
        while let Ok(Some(packet)) = demux.read_packet() {
            let (out, result) = decoder.decode_packet_lenient(&packet.data);
            samples.extend(out);
            errors += usize::from(result.is_err());
        }
        let format = match bits {
            8 => "u8",
            16 => "s16le",
            _ => "s32le",
        };
        let actual = ffmpeg_bytes(&samples, bits);
        let expected = ffmpeg(path, format);
        let same = actual == expected;
        eprintln!(
            "{name}: version {} level {} {}ch {bits} bit, {} samples, {errors} damaged frames, {}",
            header.version,
            header.compression,
            info.channels,
            samples.len() / usize::from(info.channels),
            if same {
                "identical to FFmpeg"
            } else {
                "DIFFERS"
            }
        );
        if !same {
            let first = actual.iter().zip(&expected).position(|(a, b)| a != b);
            failures.push(format!(
                "{name}: {} vs {} bytes, first difference at {first:?}",
                actual.len(),
                expected.len()
            ));
        }
    }
    assert!(!paths.is_empty());
    assert!(failures.is_empty(), "{failures:#?}");
}
