//! Corrupt, truncated and mutated frames must produce errors or samples, never panics.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Codec, Error, Packet};
use rpv_tta::{Decoder, Header};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn load(name: &str) -> Tta {
    parse(&std::fs::read(data(&format!("{name}.tta"))).unwrap())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// Re-seals a mutated frame so the CRC check passes and the entropy decoder sees the damage.
fn reseal(mut frame: Vec<u8>) -> Vec<u8> {
    let at = frame.len() - 4;
    let crc = crc32(&frame[..at]);
    frame[at..].copy_from_slice(&crc.to_le_bytes());
    frame
}

#[test]
fn damaged_frames_are_invalid() {
    for name in FIXTURES {
        let tta = load(name);
        let decoder = Decoder::new(&tta.info).unwrap();
        let frame = &tta.frames[0];
        let mut flipped = frame.clone();
        flipped[frame.len() / 2] ^= 0x10;
        for bad in [
            Vec::new(),
            frame[..3].to_vec(),
            frame[..frame.len() - 1].to_vec(),
            frame[..frame.len() / 2].to_vec(),
            flipped,
        ] {
            let error = decoder.decode_packet(&bad).unwrap_err();
            assert!(matches!(error, Error::Invalid(_)), "{name}: {error:?}");
        }
        // Valid CRC over a truncated body: the entropy decoder runs out of bits.
        let cut = reseal(frame[..frame.len() / 2].to_vec());
        let error = decoder.decode_packet(&cut).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{name}: {error:?}");
    }
}

#[test]
fn bad_headers_and_variants_are_reported() {
    let tta = load("stereo16");
    let mut info = tta.info.clone();
    info.extradata.truncate(10);
    assert!(matches!(Decoder::new(&info), Err(Error::Invalid(_))));
    let mut info = tta.info.clone();
    info.extradata[0] = b'X';
    assert!(matches!(Decoder::new(&info), Err(Error::Invalid(_))));
    let mut info = tta.info.clone();
    info.extradata[4] = 2; // encrypted
    assert!(matches!(Decoder::new(&info), Err(Error::Unsupported(_))));
    info.extradata[4] = 7;
    assert!(matches!(Decoder::new(&info), Err(Error::Invalid(_))));
    for (at, value, unsupported) in [
        (8usize, 32u8, true),
        (8, 0, true),
        (6, 0, false),
        (10, 0, false),
    ] {
        let mut info = tta.info.clone();
        info.extradata[at] = value;
        if at == 10 {
            info.extradata[11..14].fill(0);
        }
        let error = Decoder::new(&info).err().unwrap();
        if unsupported {
            assert!(matches!(error, Error::Unsupported(_)), "{at}: {error:?}");
        } else {
            assert!(matches!(error, Error::Invalid(_)), "{at}: {error:?}");
        }
    }
    let mut info = tta.info.clone();
    info.codec = Codec::Mp3;
    assert!(matches!(Decoder::new(&info), Err(Error::Unsupported(_))));
    let mut info = tta.info.clone();
    info.time_base.den = 0;
    assert!(matches!(Decoder::new(&info), Err(Error::Invalid(_))));
    assert_eq!(Header::parse(&tta.info.extradata).unwrap().channels, 2);
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn mutation_smoke_never_panics() {
    let corpus: Vec<Tta> = FIXTURES.iter().map(|name| load(name)).collect();
    let mut state = 0x5250_5654_5441_3031u64;
    let start = std::time::Instant::now();
    let mut cases = 0u32;
    while start.elapsed() < std::time::Duration::from_secs(2) || cases < 300 {
        let tta = &corpus[next(&mut state) as usize % corpus.len()];
        let frame = &tta.frames[next(&mut state) as usize % tta.frames.len()];
        let mut data = frame.clone();
        for _ in 0..=next(&mut state) % 6 {
            let at = next(&mut state) as usize % data.len();
            match next(&mut state) % 4 {
                0 => data[at] ^= 1 << (next(&mut state) % 8),
                1 => data[at] = next(&mut state) as u8,
                2 => data.truncate(at.max(1)),
                _ => data.insert(at, next(&mut state) as u8),
            }
        }
        // Half of the cases keep a valid CRC so the entropy and filter stages are exercised.
        if next(&mut state).is_multiple_of(2) && data.len() >= 4 {
            data = reseal(data);
        }
        let mut decoder = Decoder::new(&tta.info).unwrap();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let packet = Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: data.clone(),
            };
            if decoder.send(&packet).is_ok() {
                let out = decoder.receive().unwrap().unwrap();
                assert!(out.samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                assert_eq!(out.samples.len() % out.channels as usize, 0);
            }
        }));
        assert!(result.is_ok(), "panic on {data:02x?}");
        cases += 1;
    }
}
