//! Bit-exact comparison with FFmpeg's `wavpack` decoder on fixtures made by the WavPack
//! 5.9.0 encoder and FFmpeg's (`tests/data/generate.sh`); the committed `.raw` files are
//! FFmpeg's decode of each one in the decoder's output format. DSD fixtures
//! (`tests/data/generate-dsd.sh`) are compared as `f32le` through the stateful decoder.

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
                rpv_wavpack::Samples::Dsd(_) => unreachable!("{name} is PCM"),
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

/// Every packet of a DSD fixture through one decoder, as `f32le` bytes.
fn decode_dsd(name: &str) -> Vec<u8> {
    let wv = load(name);
    assert!(wv.packets.len() >= 2, "{name}: needs several packets");
    let mut decoder = Decoder::new(&wv.info).unwrap();
    wv.packets
        .iter()
        .flat_map(|packet| {
            let (frame, samples) = decoder
                .decode_f32(packet)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(
                matches!(frame.samples, rpv_wavpack::Samples::Dsd(_)),
                "{name}"
            );
            assert_eq!(frame.channels, usize::from(wv.info.channels), "{name}");
            assert_eq!(frame.sample_rate, wv.info.sample_rate, "{name}");
            assert_eq!(samples.len(), frame.samples.len(), "{name}");
            samples
        })
        .flat_map(|s| s.to_le_bytes())
        .collect()
}

#[test]
fn dsd_matches_the_committed_ffmpeg_digests() {
    let expected = dsd_expected();
    assert_eq!(expected.len(), DSD_FIXTURES.len());
    for (name, digest, samples) in expected {
        assert!(DSD_FIXTURES.contains(&name.as_str()), "{name}");
        let bytes = decode_dsd(&name);
        assert_eq!(bytes.len(), samples * 4, "{name}");
        assert_eq!(sha256(&bytes), digest, "{name}");
    }
}

#[test]
fn dsd_matches_live_ffmpeg() {
    for name in DSD_FIXTURES {
        let output =
            Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
                .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
                .arg(data(&format!("{name}.wv")))
                .args(["-f", "f32le", "-"])
                .output()
                .unwrap();
        assert!(output.status.success(), "{name}");
        assert_same(&decode_dsd(name), &output.stdout, name);
    }
}

#[test]
fn dsd_filter_history_follows_ffmpeg_across_flush_and_pcm() {
    let wv = load("dsd-high");
    assert_eq!(wv.info.sample_rate, 352_800);
    let fresh = |data: &[u8]| Decoder::new(&wv.info).unwrap().decode_f32(data).unwrap().1;
    let mut decoder = Decoder::new(&wv.info).unwrap();
    let first = decoder.decode_f32(&wv.packets[0]).unwrap().1;
    assert_eq!(first, fresh(&wv.packets[0]));
    // The second packet continues the first one's history.
    let second = decoder.decode_f32(&wv.packets[1]).unwrap().1;
    assert_ne!(second, fresh(&wv.packets[1]));
    // FFmpeg's flush drops the history, and so does a PCM packet.
    decoder.flush();
    assert_eq!(
        decoder.decode_f32(&wv.packets[1]).unwrap().1,
        fresh(&wv.packets[1])
    );
    let pcm = load("stereo16");
    decoder.decode_f32(&pcm.packets[0]).unwrap();
    assert_eq!(
        decoder.decode_f32(&wv.packets[2]).unwrap().1,
        fresh(&wv.packets[2])
    );
    // A channel count change starts a new history too.
    let mono = load("dsd-mono-high");
    decoder.decode_f32(&wv.packets[0]).unwrap();
    assert_eq!(
        decoder.decode_f32(&mono.packets[1]).unwrap().1,
        Decoder::new(&mono.info)
            .unwrap()
            .decode_f32(&mono.packets[1])
            .unwrap()
            .1
    );
}

#[test]
fn dsd_audio_frames_carry_the_pcm_rate_and_timestamps() {
    let wv = load("dsd-fast");
    let mut decoder = Decoder::new(&wv.info).unwrap();
    let mut reference = Decoder::new(&wv.info).unwrap();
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
        assert_eq!(out.pts, expected_pts);
        assert_eq!((out.sample_rate, out.channels), (352_800, 2));
        assert_eq!(out.samples, reference.decode_f32(data).unwrap().1);
        expected_pts += (out.samples.len() / 2) as i64;
    }
}
