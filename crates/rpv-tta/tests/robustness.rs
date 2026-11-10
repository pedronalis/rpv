//! Corrupt, truncated and mutated frames must produce errors or samples, never panics.

mod common;
use common::*;
use rpv_core::{Codec, Error};
use rpv_tta::{Decoder, Header};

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
