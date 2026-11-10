//! Bit-exact comparison with FFmpeg's `tta` decoder on fixtures made by FFmpeg's TTA encoder
//! (`tests/data/generate.sh`); the committed `.raw` files are FFmpeg's decode of each one.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_tta::Decoder;
use std::process::Command;

fn decode_all(name: &str) -> Vec<i32> {
    let tta = parse(&std::fs::read(data(&format!("{name}.tta"))).unwrap());
    let decoder = Decoder::new(&tta.info).unwrap();
    tta.frames
        .iter()
        .flat_map(|frame| decoder.decode_packet(frame).unwrap())
        .collect()
}

#[test]
fn matches_the_committed_ffmpeg_output() {
    for name in FIXTURES {
        let raw = std::fs::read(data(&format!("{name}.raw"))).unwrap();
        let expected = reference(name, &raw);
        assert!(expected.len() > 4000, "{name}");
        assert_same(&decode_all(name), &expected, name);
    }
}

#[test]
fn matches_live_ffmpeg() {
    for name in FIXTURES {
        let format = match *name {
            "mono8" => "u8",
            "stereo24" => "s32le",
            _ => "s16le",
        };
        let output =
            Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
                .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
                .arg(data(&format!("{name}.tta")))
                .args(["-f", format, "-"])
                .output()
                .unwrap();
        assert!(output.status.success(), "{name}");
        assert_same(&decode_all(name), &reference(name, &output.stdout), name);
    }
}

#[test]
fn audio_decoder_scales_and_continues_timestamps() {
    let tta = parse(&std::fs::read(data("mono16.tta")).unwrap());
    assert!(tta.frames.len() >= 3, "needs full and partial frames");
    let mut decoder = Decoder::new(&tta.info).unwrap();
    let mut expected_pts = 0;
    for (index, frame) in tta.frames.iter().enumerate() {
        let packet = Packet {
            stream: 0,
            pts: (index == 0).then_some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: frame.clone(),
        };
        decoder.send(&packet).unwrap();
        let out = decoder.receive().unwrap().unwrap();
        let native = Decoder::new(&tta.info)
            .unwrap()
            .decode_packet(frame)
            .unwrap();
        assert_eq!(out.pts, expected_pts);
        assert_eq!(out.channels, 1);
        assert_eq!(out.samples.len(), native.len());
        assert!(
            out.samples
                .iter()
                .zip(&native)
                .all(|(f, i)| *f == *i as f32 / 32768.0)
        );
        expected_pts += native.len() as i64;
    }
    assert!(decoder.receive().unwrap().is_none());
}
