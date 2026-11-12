//! Fixed-seed mutation fuzz for the AAC-LC bitstream parser.
//!
//! The normal suite runs for a few seconds; the recorded 600 s proof run uses
//! `RPV_FUZZ_SECS=600` with seed `0x5250564141433031`.

use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, Rational, StreamInfo, StreamKind};
use rpv_mp4::Mp4Demuxer;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn adts_stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Aac,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

fn mp4_frames(path: &std::path::Path) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut demux = Mp4Demuxer::open(path).expect("fixture");
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio && s.codec == Codec::Aac)
        .expect("aac stream")
        .clone();
    let mut blocks = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream == stream.index {
            blocks.push(packet.data);
            if blocks.len() >= 200 {
                break;
            }
        }
    }
    (stream.extradata, blocks)
}

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    if data.is_empty() {
        return data;
    }
    let rounds = 1 + rng.below(8);
    for _ in 0..rounds {
        match rng.below(6) {
            0 => {
                let at = rng.below(data.len());
                data[at] ^= 1 << rng.below(8);
            }
            1 => {
                let at = rng.below(data.len());
                data[at] = rng.next() as u8;
            }
            2 => {
                let at = rng.below(data.len());
                data[at] = 0xff;
            }
            3 => {
                let at = rng.below(data.len());
                let n = 1 + rng.below((data.len() - at).min(16));
                for byte in &mut data[at..at + n] {
                    *byte = rng.next() as u8;
                }
            }
            4 => {
                let len = rng.below(data.len());
                data.truncate(len);
            }
            _ => {
                let at = rng.below(data.len());
                let value = rng.next() as u8;
                data.insert(at, value);
            }
        }
        if data.is_empty() {
            break;
        }
    }
    data
}

fn run(seconds: u64) {
    let seed = 0x5250_5641_4143_3031u64;
    let mut rng = Rng(seed);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let (extradata, blocks) = mp4_frames(&fixtures().join("mono.m4a"));
    let raw_stream = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Aac,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata,
        width: 0,
        height: 0,
        sample_rate: 44100,
        channels: 1,
    };
    let adts_data = std::fs::read(fixtures().join("mono.aac")).expect("adts fixture");
    let mut raw = Decoder::new(&raw_stream).expect("raw decoder");
    let mut adts = Decoder::new(&adts_stream()).expect("adts decoder");
    let mut iterations = 0u64;
    while Instant::now() < deadline {
        let base = &blocks[rng.below(blocks.len())];
        let mutated = mutate(&mut rng, base);
        let packet = Packet {
            stream: 0,
            pts: Some((rng.next() % 1000) as i64),
            dts: None,
            duration: None,
            keyframe: true,
            data: mutated,
        };
        let _ = raw.send(&packet);
        while let Ok(Some(_)) = raw.receive() {}
        if iterations.is_multiple_of(4) {
            let start = rng.below(adts_data.len().saturating_sub(1));
            let len = rng.below((adts_data.len() - start).min(8192)).max(1);
            let mutated = mutate(&mut rng, &adts_data[start..start + len]);
            let packet = Packet {
                stream: 0,
                pts: Some(0),
                dts: None,
                duration: None,
                keyframe: true,
                data: mutated,
            };
            let _ = adts.send(&packet);
            while let Ok(Some(_)) = adts.receive() {}
        }
        iterations += 1;
    }
    eprintln!("aac fuzz: seed {seed:#x}, {iterations} iterations in {seconds}s");
}

#[test]
#[ignore = "external HE-AAC corpus; see docs/testing-external-corpora.md"]
fn he_aac_mutation_fuzz() {
    let seconds = fuzz_seconds();
    assert!(seconds > 0, "HE-AAC fuzz duration must be positive");
    let he_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fate/aac/al_sbr_ps_06_new.mp4");
    let mut demux = Mp4Demuxer::open(&he_path).expect("external HE-AAC fixture");
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio && s.codec == Codec::Aac)
        .expect("HE-AAC stream")
        .clone();
    let mut blocks = Vec::new();
    while let Some(packet) = demux.read_packet().expect("HE-AAC packet") {
        if packet.stream == stream.index {
            blocks.push(packet.data);
        }
    }
    assert!(!blocks.is_empty(), "HE-AAC corpus has no packets");
    let mut decoder = Decoder::new(&stream).expect("HE-AAC decoder");
    let seed = 0x5250_5641_4143_3032u64;
    let mut rng = Rng(seed);
    // Start this campaign's clock after setup; the normal LC campaign must not
    // consume its entire budget before SBR/PS get their first mutation.
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut iterations = 0;
    while Instant::now() < deadline {
        let base = &blocks[rng.below(blocks.len())];
        let packet = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: mutate(&mut rng, base),
        };
        let _ = decoder.send(&packet);
        while let Ok(Some(_)) = decoder.receive() {}
        iterations += 1;
    }
    assert!(iterations > 0, "HE-AAC campaign did not execute");
    eprintln!("he-aac fuzz: seed {seed:#x}, {iterations} iterations in {seconds}s");
}
fn fuzz_seconds() -> u64 {
    std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
}

#[test]
fn mutation_fuzz() {
    let seconds = fuzz_seconds();
    run(seconds);
}

/// Mutation fuzz of the AAC Main, LTP, ER AAC LD/LC and multi-block ADTS
/// paths on the committed family fixtures (seed `0x5250564141433033`).
#[test]
fn family_mutation_fuzz() {
    let family = fixtures().join("family");
    let mut targets: Vec<(Decoder, Vec<Vec<u8>>)> = Vec::new();
    for name in [
        "main-mono-88k.m4a",
        "main-5.1.m4a",
        "ltp-stereo.m4a",
        "er-ld-5.1.m4a",
    ] {
        let path = family.join(name);
        let demux = Mp4Demuxer::open(&path).expect("fixture");
        let stream = demux.streams()[0].clone();
        let (_, blocks) = mp4_frames(&path);
        targets.push((Decoder::new(&stream).expect(name), blocks));
    }
    // ER AAC LC (object type 17, 44.1 kHz, mono) fed with LC raw blocks.
    let (_, lc_blocks) = mp4_frames(&fixtures().join("mono.m4a"));
    let er_lc = StreamInfo {
        extradata: vec![0x8a, 0x09, 0x00],
        ..adts_stream()
    };
    targets.push((Decoder::new(&er_lc).expect("ER AAC LC"), lc_blocks));
    // ADTS Main, the same frames relabelled LTP, and two raw blocks per frame.
    let hulu = std::fs::read(family.join("main-hulu.aac")).expect("ADTS Main");
    let mut ltp = hulu.clone();
    let mut multi = hulu.clone();
    let mut pos = 0;
    while pos + 7 <= hulu.len() {
        ltp[pos + 2] = (ltp[pos + 2] & 0x3f) | (3 << 6);
        multi[pos + 6] |= 1;
        let length = (usize::from(hulu[pos + 3] & 3) << 11)
            | (usize::from(hulu[pos + 4]) << 3)
            | usize::from(hulu[pos + 5] >> 5);
        pos += length.max(7);
    }
    let adts_inputs = [hulu, ltp, multi];
    let mut adts: Vec<Decoder> = (0..3)
        .map(|_| Decoder::new(&adts_stream()).expect("ADTS decoder"))
        .collect();

    let seconds = fuzz_seconds();
    let seed = 0x5250_5641_4143_3033u64;
    let mut rng = Rng(seed);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut iterations = 0u64;
    while Instant::now() < deadline {
        let which = rng.below(targets.len() + adts.len());
        let data = if which < targets.len() {
            let blocks = &targets[which].1;
            let pick = rng.below(blocks.len());
            mutate(&mut rng, &blocks[pick])
        } else {
            let input = &adts_inputs[which - targets.len()];
            let start = rng.below(input.len().saturating_sub(1));
            let len = rng.below((input.len() - start).min(4096)).max(1);
            mutate(&mut rng, &input[start..start + len])
        };
        let packet = Packet {
            stream: 0,
            pts: Some((rng.next() % 1000) as i64),
            dts: None,
            duration: None,
            keyframe: true,
            data,
        };
        let decoder = if which < targets.len() {
            &mut targets[which].0
        } else {
            &mut adts[which - targets.len()]
        };
        let _ = decoder.send(&packet);
        while let Ok(Some(_)) = decoder.receive() {}
        iterations += 1;
    }
    eprintln!("aac family fuzz: seed {seed:#x}, {iterations} iterations in {seconds}s");
}
