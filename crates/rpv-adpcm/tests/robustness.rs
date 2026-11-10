//! Corrupt, truncated and mutated packets must produce errors or samples, never panics.

mod common;
use common::*;
use rpv_adpcm::Decoder;
use rpv_core::{AudioDecoder, Codec, Error, Packet};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: None,
        dts: None,
        duration: None,
        keyframe: true,
        data,
    }
}

fn wav(name: &str) -> Wav {
    parse_wav(&std::fs::read(data(&format!("{name}.wav"))).unwrap())
}

#[test]
fn truncated_headers_and_empty_packets_are_invalid() {
    for name in FIXTURES {
        let wav = wav(name);
        let mut decoder = Decoder::new(&stream(&wav), wav.block_align).unwrap();
        let header = if wav.codec == "adpcm_ms" { 7 } else { 4 } * wav.channels as usize;
        for len in [0, 1, header - 1] {
            let error = decoder.send(&packet(wav.data[..len].to_vec())).unwrap_err();
            assert!(
                matches!(error, Error::Invalid(_)),
                "{name} len {len}: {error:?}"
            );
        }
        assert!(decoder.receive().unwrap().is_none(), "{name}");
        // A fragment too short for a header after a whole block is dropped, like FFmpeg.
        let block = wav.data[..wav.block_align as usize].to_vec();
        let mut data = block.clone();
        data.push(0);
        decoder.send(&packet(block)).unwrap();
        let whole = decoder.receive().unwrap().unwrap();
        decoder.send(&packet(data)).unwrap();
        assert_eq!(
            decoder.receive().unwrap().unwrap().samples,
            whole.samples,
            "{name}"
        );
    }
}

#[test]
fn out_of_range_predictor_state_is_invalid() {
    let ima = wav("ima_mono");
    let mut block = ima.data[..ima.block_align as usize].to_vec();
    block[2] = 89;
    let mut decoder = Decoder::new(&stream(&ima), ima.block_align).unwrap();
    assert!(matches!(
        decoder.send(&packet(block.clone())),
        Err(Error::Invalid(_))
    ));
    block[2] = 0;
    block[3] = 0x80;
    assert!(matches!(
        decoder.send(&packet(block)),
        Err(Error::Invalid(_))
    ));

    let ms = wav("ms_stereo");
    let mut block = ms.data[..ms.block_align as usize].to_vec();
    block[1] = 7;
    let mut decoder = Decoder::new(&stream(&ms), ms.block_align).unwrap();
    assert!(matches!(
        decoder.send(&packet(block)),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn unsupported_variants_are_reported_as_unsupported() {
    let ima = wav("ima_stereo");
    let mut info = stream(&ima);
    assert!(matches!(Decoder::new(&info, 0), Err(Error::Unsupported(_))));
    info.channels = 6;
    assert!(matches!(
        Decoder::new(&info, ima.block_align),
        Err(Error::Unsupported(_))
    ));
    info.channels = 2;
    // Declared samples per block that do not match the four bit layout (e.g. 3 or 5 bit IMA).
    info.extradata = vec![0x11, 0x00];
    assert!(matches!(
        Decoder::new(&info, ima.block_align),
        Err(Error::Unsupported(_))
    ));
    info.codec = Codec::Other("adpcm_g726".into());
    assert!(matches!(
        Decoder::new(&info, ima.block_align),
        Err(Error::Unsupported(_))
    ));
    info.codec = Codec::Aac;
    assert!(matches!(
        Decoder::new(&info, ima.block_align),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn invalid_geometry_is_rejected() {
    let ima = wav("ima_mono");
    let mut info = stream(&ima);
    info.sample_rate = 0;
    assert!(matches!(Decoder::new(&info, 256), Err(Error::Invalid(_))));
    info.sample_rate = 8000;
    info.channels = 0;
    assert!(matches!(Decoder::new(&info, 256), Err(Error::Invalid(_))));
    info.channels = 1;
    assert!(matches!(Decoder::new(&info, 2), Err(Error::Invalid(_))));
    assert!(matches!(Decoder::new(&info, 70000), Err(Error::Invalid(_))));
    info.time_base.num = 0;
    assert!(matches!(Decoder::new(&info, 256), Err(Error::Invalid(_))));
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn mutation_smoke_never_panics() {
    let mut state = 0x5250_5641_4450_4d01u64;
    let start = std::time::Instant::now();
    let mut cases = 0u32;
    while start.elapsed() < std::time::Duration::from_secs(2) || cases < 2000 {
        let wav = wav(FIXTURES[next(&mut state) as usize % FIXTURES.len()]);
        let mut decoder = Decoder::new(&stream(&wav), wav.block_align).unwrap();
        let blocks = (wav.data.len() / wav.block_align as usize).max(1);
        let first = next(&mut state) as usize % blocks * wav.block_align as usize;
        let mut data =
            wav.data[first..(first + wav.block_align as usize * 2).min(wav.data.len())].to_vec();
        for _ in 0..=next(&mut state) % 8 {
            let at = next(&mut state) as usize % data.len();
            match next(&mut state) % 4 {
                0 => data[at] ^= 1 << (next(&mut state) % 8),
                1 => data[at] = next(&mut state) as u8,
                2 => data.truncate(at.max(1)),
                _ => data.insert(at, next(&mut state) as u8),
            }
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let sent = decoder.send(&packet(data.clone()));
            if sent.is_ok() {
                let frame = decoder.receive().unwrap().unwrap();
                assert!(frame.samples.iter().all(|s| (-1.0..1.0).contains(s)));
                assert_eq!(frame.samples.len() % frame.channels as usize, 0);
            }
        }));
        assert!(result.is_ok(), "panic on {data:02x?}");
        cases += 1;
    }
}
