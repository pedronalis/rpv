//! Mutated MS-MPEG-4 streams never panic and never grow memory without bound.
//! `RPV_FUZZ_SECS` sets the duration (default 2 s).
use std::path::Path;
use std::time::{Duration, Instant};

use rpv_core::{Demuxer, Packet, VideoDecoder};
use rpv_mpeg4v::msmpeg4::{Decoder, Version};

fn next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// Video packets of the committed fixtures, the mutation seeds.
fn corpus() -> Vec<Vec<u8>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/msmpeg4");
    let mut packets = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "avi") {
            continue;
        }
        let mut demux = rpv_avi::AviDemuxer::open(&path).unwrap();
        let video = demux.streams()[0].index;
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream == video && !packet.data.is_empty() {
                packets.push(packet.data);
            }
        }
    }
    assert!(packets.len() > 200);
    packets
}

#[test]
fn mutated_pictures_never_panic() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2u64);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let corpus = corpus();
    let mut state = 0x4d50_3433_0000_0001u64;
    let versions = [Version::V1, Version::V2, Version::V3];
    let mut pictures = 0u64;
    let mut frames = 0u64;
    while Instant::now() < deadline {
        let version = versions[(next(&mut state) % 3) as usize];
        // Mostly the fixture sizes, sometimes any size up to 720x576.
        let (width, height) = if next(&mut state).is_multiple_of(4) {
            (
                1 + (next(&mut state) % 720) as u32,
                1 + (next(&mut state) % 576) as u32,
            )
        } else {
            [
                (202, 138),
                (176, 144),
                (160, 112),
                (128, 96),
                (201, 137),
                (320, 240),
            ][(next(&mut state) % 6) as usize]
        };
        let mut decoder = Decoder::new(version, width, height).unwrap();
        let start = (next(&mut state) as usize) % corpus.len();
        for i in 0..(1 + next(&mut state) % 40) as usize {
            let mut data = corpus[(start + i) % corpus.len()].clone();
            match next(&mut state) % 5 {
                0 => {
                    for _ in 0..1 + next(&mut state) % 8 {
                        let bit = (next(&mut state) as usize) % (data.len() * 8);
                        data[bit / 8] ^= 0x80 >> (bit % 8);
                    }
                }
                1 => {
                    let keep = (next(&mut state) as usize) % (data.len() + 1);
                    data.truncate(keep);
                }
                2 => {
                    let at = (next(&mut state) as usize) % data.len();
                    for byte in &mut data[at..] {
                        *byte = next(&mut state) as u8;
                    }
                }
                3 => data.iter_mut().for_each(|b| *b = next(&mut state) as u8),
                _ => {}
            }
            pictures += 1;
            let packet = Packet {
                stream: 0,
                pts: Some(i as i64),
                dts: None,
                duration: None,
                keyframe: false,
                data,
            };
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                assert_eq!((frame.width, frame.height), (width, height));
                frames += 1;
            }
        }
        if next(&mut state).is_multiple_of(8) {
            decoder.flush();
        }
    }
    println!("pictures={pictures} frames={frames}");
    assert!(pictures > 0);
}
