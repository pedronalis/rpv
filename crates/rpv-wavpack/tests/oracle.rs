//! Bit-exact comparison with FFmpeg's `wavpack` decoder on fixtures made by the WavPack
//! 5.9.0 encoder and FFmpeg's (`tests/data/generate.sh`); the committed `.raw` files are
//! FFmpeg's decode of each one in the decoder's output format.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_wavpack::{Decoder, decode_packet};
use std::process::Command;

fn decode_all(name: &str) -> Vec<u8> {
    let wv = load(name);
    assert!(wv.packets.len() >= 2, "{name}: needs several packets");
    wv.packets
        .iter()
        .flat_map(|packet| {
            let frame = decode_packet(packet).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(frame.channels, usize::from(wv.info.channels), "{name}");
            assert_eq!(frame.sample_rate, wv.info.sample_rate, "{name}");
            bytes(&frame.samples)
        })
        .collect()
}

#[test]
fn matches_the_committed_ffmpeg_output() {
    for (name, _) in FIXTURES {
        let expected = std::fs::read(data(&format!("{name}.raw"))).unwrap();
        assert!(expected.len() > 8000, "{name}");
        assert_same(&decode_all(name), &expected, name);
    }
}

#[test]
fn matches_live_ffmpeg() {
    for (name, format) in FIXTURES {
        let output =
            Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
                .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
                .arg(data(&format!("{name}.wv")))
                .args(["-f", format, "-"])
                .output()
                .unwrap();
        assert!(output.status.success(), "{name}");
        assert_same(&decode_all(name), &output.stdout, name);
    }
}

#[test]
fn audio_decoder_scales_and_continues_timestamps() {
    for (name, scale) in [
        ("stereo16", 32768.0f64),
        ("stereo24", 2147483648.0),
        ("stereofloat", 1.0),
    ] {
        let wv = load(name);
        let mut decoder = Decoder::new(&wv.info).unwrap();
        let mut expected_pts = 0;
        for (index, data) in wv.packets.iter().enumerate() {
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
            let frame = decode_packet(data).unwrap();
            assert_eq!(out.pts, expected_pts, "{name}");
            assert_eq!(out.channels, 2);
            let raw: Vec<f64> = match &frame.samples {
                rpv_wavpack::Samples::S16(v) => v.iter().map(|&s| f64::from(s)).collect(),
                rpv_wavpack::Samples::S32(v) => v.iter().map(|&s| f64::from(s)).collect(),
                rpv_wavpack::Samples::F32(v) => v.iter().map(|&s| f64::from(s)).collect(),
            };
            assert_eq!(out.samples.len(), raw.len());
            assert!(
                out.samples
                    .iter()
                    .zip(&raw)
                    .all(|(f, i)| *f == (*i / scale) as f32),
                "{name}"
            );
            expected_pts += frame.frames() as i64;
        }
        assert!(decoder.receive().unwrap().is_none());
    }
}
