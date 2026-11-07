//! Real-remux test through the workspace Matroska demuxer.
//!
//! It checks that an `A_TRUEHD` track maps to `Codec::TrueHd`, that the demuxer packets carry
//! the four-byte access-unit header the decoder expects, and that the first 60 s decode bit
//! exactly against FFmpeg. The media path is read-only and the test is ignored when the remux is
//! absent.
//!
//! ```text
//! nice -n 19 cargo test -j 4 --release -p rpv-truehd --test remux -- --ignored --nocapture
//! ```

use rpv_core::{Codec, Demuxer, StreamInfo, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_truehd::Decoder;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const REMUX: &str = "/media/SSD/Filmes/Dragonslayer.1981.1080p.BluRay.Remux.AVC.TrueHD.7.1.Atmos-oldtime.Dual-CM.mkv";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
#[ignore = "needs the Dragonslayer remux on /media/SSD"]
fn mkv_atmos_60s() {
    let path = Path::new(REMUX);
    if !path.is_file() {
        eprintln!("skipping: {} is absent", path.display());
        return;
    }
    let mut demux = MkvDemuxer::open(path).expect("mkv");
    let stream: StreamInfo = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::TrueHd)
        .cloned()
        .expect("TrueHD track");
    assert_eq!(stream.channels, 8);

    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut raw = Vec::new();
    let mut ours = Vec::new();
    let mut frames = 0usize;
    let mut positions = 0usize;
    while positions < 60 * 48_000 {
        let Some(packet) = demux.read_packet().expect("packet") else {
            break;
        };
        if packet.stream != stream.index {
            continue;
        }
        raw.extend_from_slice(&packet.data);
        let mut pos = 0usize;
        while pos + 2 <= packet.data.len() {
            let length = rpv_truehd::access_unit_length(&packet.data[pos..]).expect("length");
            if length > packet.data.len() - pos {
                break;
            }
            if let Some(frame) = decoder
                .decode_access_unit(&packet.data[pos..pos + length])
                .expect("decode")
            {
                assert_eq!(frame.channels, 8);
                assert!(frame.bits_per_sample > 16);
                ours.extend(frame.samples.iter().map(|sample| sample << 8));
                frames += 1;
                positions += frame.samples.len() / frame.channels as usize;
            }
            pos += length;
        }
    }
    assert!(positions >= 60 * 48_000, "only {positions} samples read");
    assert_eq!(decoder.integrity_failures(), 0);

    // FFmpeg decodes the very same byte window, so container seek and timestamps stay out of
    // the comparison.
    let raw_path = workspace().join("target/truehd-mkv-window.thd");
    std::fs::write(&raw_path, &raw).expect("write window");
    let output = Command::new("nice")
        .args(["-n", "19", "ffmpeg", "-v", "error", "-threads", "2", "-i"])
        .arg(&raw_path)
        .args(["-map", "0:a:0", "-c:a", "pcm_s32le", "-f", "s32le", "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reference: Vec<i32> = output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| i32::from_le_bytes(*bytes))
        .collect();

    assert_eq!(ours.len(), reference.len(), "sample count");
    if ours != reference {
        let at = ours
            .iter()
            .zip(&reference)
            .position(|(a, b)| a != b)
            .unwrap();
        panic!(
            "first difference at sample {}: ours {} ffmpeg {}",
            at, ours[at], reference[at]
        );
    }
    println!("MKV: {frames} access units, {positions} samples, 8 channels, bit exact");
}
