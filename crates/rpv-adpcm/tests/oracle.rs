//! Bit-exact comparison with FFmpeg's `adpcm_ima_wav` and `adpcm_ms` decoders.
//!
//! `tests/data/*.wav` were produced with `/usr/bin/ffmpeg -c:a adpcm_ima_wav|adpcm_ms` from
//! synthetic signals (see the README beside them); the matching `.s16` files are
//! `ffmpeg -i x.wav -f s16le -`. The live test regenerates the reference on every run.

mod common;
use common::*;
use rpv_adpcm::Decoder;
use rpv_core::{AudioDecoder, Packet};
use std::process::Command;

fn packet(data: &[u8], pts: Option<i64>) -> Packet {
    Packet {
        stream: 0,
        pts,
        dts: pts,
        duration: None,
        keyframe: true,
        data: data.to_vec(),
    }
}

fn decode_with(wav: &Wav, blocks_per_packet: usize) -> Vec<i16> {
    let mut decoder = Decoder::new(&stream(wav), wav.block_align).unwrap();
    let mut out = Vec::new();
    for chunk in wav
        .data
        .chunks(wav.block_align as usize * blocks_per_packet)
    {
        decoder.send(&packet(chunk, None)).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            out.extend(frame.samples.iter().map(|s| (s * 32768.0) as i16));
        }
    }
    out
}

#[test]
fn matches_the_committed_ffmpeg_output_for_every_packetisation() {
    for name in FIXTURES {
        let wav = parse_wav(&std::fs::read(data(&format!("{name}.wav"))).unwrap());
        let expected = s16(&std::fs::read(data(&format!("{name}.s16"))).unwrap());
        assert!(!expected.is_empty(), "{name}");
        for per_packet in [1, 2, 3, 1000] {
            assert_same(
                &decode_with(&wav, per_packet),
                &expected,
                &format!("{name} x{per_packet}"),
            );
        }
    }
}

#[test]
fn matches_live_ffmpeg() {
    for name in FIXTURES {
        let path = data(&format!("{name}.wav"));
        let output =
            Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
                .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
                .arg(&path)
                .args(["-f", "s16le", "-"])
                .output()
                .unwrap();
        assert!(output.status.success(), "{name}");
        let wav = parse_wav(&std::fs::read(&path).unwrap());
        assert_same(&decode_with(&wav, 1), &s16(&output.stdout), name);
    }
}

#[test]
fn partial_final_block_matches_ffmpeg() {
    for name in FIXTURES {
        let path = data(&format!("{name}.wav"));
        let wav = parse_wav(&std::fs::read(&path).unwrap());
        let align = wav.block_align as usize;
        let header = if wav.codec == "adpcm_ms" { 7 } else { 4 } * wav.channels as usize;
        // Cut the last block at several byte counts, keeping the container header intact.
        // FFmpeg reads past the end of a stereo MS block cut inside its header and invents a
        // sample there, so `header - 1` is only compared for IMA ADPCM.
        let short = if wav.codec == "adpcm_ms" {
            1
        } else {
            header - 1
        };
        for keep in [
            1,
            short,
            header,
            header + 1,
            header + 5,
            align / 2,
            align - 1,
        ] {
            let cut = (wav.data.len() / align - 1) * align + keep;
            let mut truncated = wav.data.clone();
            truncated.truncate(cut);
            let reference = ffmpeg_raw(&path, cut);
            let mut decoder = Decoder::new(&stream(&wav), wav.block_align).unwrap();
            let mut ours = Vec::new();
            decoder.send(&packet(&truncated, None)).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                ours.extend(frame.samples.iter().map(|s| (s * 32768.0) as i16));
            }
            assert_same(&ours, &reference, &format!("{name} keep={keep}"));
        }
    }
}

/// FFmpeg's reading of `path` with its data chunk truncated to `data_len` bytes.
fn ffmpeg_raw(path: &std::path::Path, data_len: usize) -> Vec<i16> {
    let mut bytes = std::fs::read(path).unwrap();
    let wav = parse_wav(&bytes);
    let start = bytes.len() - wav.data.len();
    bytes.truncate(start + data_len);
    // Patch the data chunk size so the demuxer does not wait for the missing bytes.
    let size_at = start - 4;
    bytes[size_at..size_at + 4].copy_from_slice(&(data_len as u32).to_le_bytes());
    let tmp = std::env::temp_dir().join(format!("rpv-adpcm-{}-{data_len}.wav", std::process::id()));
    std::fs::write(&tmp, &bytes).unwrap();
    let output = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(&tmp)
        .args(["-f", "s16le", "-"])
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&tmp);
    s16(&output.stdout)
}

#[test]
fn timestamps_continue_from_the_sample_count() {
    let wav = parse_wav(&std::fs::read(data("ima_mono.wav")).unwrap());
    let mut decoder = Decoder::new(&stream(&wav), wav.block_align).unwrap();
    let mut expected = 0i64;
    for chunk in wav.data.chunks(wav.block_align as usize) {
        decoder
            .send(&packet(chunk, if expected == 0 { Some(0) } else { None }))
            .unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.pts, expected);
        expected += (frame.samples.len() / frame.channels as usize) as i64;
    }
}
