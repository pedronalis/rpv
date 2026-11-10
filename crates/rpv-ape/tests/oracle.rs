//! Bit-exact comparison with FFmpeg's `ape` decoder on fixtures made by Monkey's Audio 13.46
//! (`tests/data/generate.sh`); `expected.sha256` holds the digest of FFmpeg's decode of each
//! one in FFmpeg's own sample format.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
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

/// Every `.ape` file in the directory `RPV_APE_DIR` names (FFmpeg's FATE samples, say):
/// files of version 3.99 match FFmpeg in its lenient mode, which keeps the decoding steps
/// before an error in a truncated frame; older versions are refused as unsupported.
#[test]
fn matches_ffmpeg_on_external_files() {
    let Some(dir) = std::env::var_os("RPV_APE_DIR").map(PathBuf::from) else {
        eprintln!("RPV_APE_DIR unset; skipped");
        return;
    };
    let (mut current, mut old) = (0, 0);
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "ape") {
            continue;
        }
        let name = path.display().to_string();
        let ape = load_bytes(std::fs::read(&path).unwrap());
        let Ok(mut decoder) = rpv_ape::Decoder::new(&ape.info, ape.bits) else {
            assert!(
                matches!(
                    rpv_ape::Decoder::new(&ape.info, ape.bits),
                    Err(rpv_core::Error::Unsupported(_))
                ),
                "{name}"
            );
            assert!(decoder_version(&ape) < rpv_ape::MIN_VERSION, "{name}");
            old += 1;
            continue;
        };
        let mut samples = Vec::new();
        for packet in &ape.packets {
            samples.extend(decoder.decode_packet_lenient(packet).0);
        }
        let format = match ape.bits {
            8 => "u8",
            16 => "s16le",
            _ => "s32le",
        };
        assert_same(
            &ffmpeg_bytes(&samples, ape.bits),
            &ffmpeg(&path, format),
            &name,
        );
        current += 1;
    }
    eprintln!("{current} files matched FFmpeg, {old} older versions refused");
    assert!(current > 0);
}

fn decoder_version(ape: &Ape) -> u16 {
    rpv_ape::Header::parse(&ape.info.extradata).unwrap().version
}
