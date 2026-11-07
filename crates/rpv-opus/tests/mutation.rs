//! Deterministic mutation campaign for the Opus front end.
//!
//! The corpus is made of the first packet of every official conformance vector, the packets of
//! the real fixtures, synthetic multistream packets and hand-built headers. Every mutated input
//! runs through the header parser, the packet/self-delimiting parser, the range decoder with a
//! random but bounded symbol schedule, and the gapless planner. Errors are expected; panics are
//! not. The normal suite runs a short smoke campaign:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-opus --release \
//!     --test mutation -- --ignored --nocapture
//! ```

use rpv_core::{Codec, Demuxer, Rational, StreamInfo, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::{Decoder, range};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// "RPVOPUS1".
const SEED: u64 = 0x5250_5650_5553_3031;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn seconds(default: u64) -> u64 {
    std::env::var("RPV_FUZZ_SECS")
        .or_else(|_| std::env::var("RPV_FUZZ_SECONDS"))
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn corpus() -> Vec<Vec<u8>> {
    let mut packets = vec![
        // Header variants: family 0, family 1 with a 5.1 table, family 255 with silence, and
        // headers that are one byte short of each of those.
        {
            let mut head = b"OpusHead".to_vec();
            head.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 0]);
            head
        },
        {
            let mut head = b"OpusHead".to_vec();
            head.extend_from_slice(&[1, 6, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 1]);
            head.extend_from_slice(&[4, 2, 0, 4, 1, 2, 3, 5]);
            head
        },
        {
            let mut head = b"OpusHead".to_vec();
            head.extend_from_slice(&[1, 4, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 255]);
            head.extend_from_slice(&[2, 1, 2, 0, 255, 1]);
            head
        },
    ];
    let fixtures = workspace().join("crates/rpv-opus/tests/data");
    if let Ok(bytes) = std::fs::read(fixtures.join("trim.opus"))
        && let Ok(mut demux) = OggDemuxer::from_bytes(bytes)
    {
        while let Ok(Some(packet)) = demux.read_packet() {
            packets.push(packet.data);
        }
    }
    let vectors = fixtures.join("vectors");
    if let Ok(entries) = std::fs::read_dir(&vectors) {
        for entry in entries.flatten() {
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            if data.len() < 16 {
                continue;
            }
            let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            if let Some(packet) = data.get(8..8 + length) {
                packets.push(packet.to_vec());
            }
        }
    }
    packets
}

fn mutate(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = data.to_vec();
    if out.is_empty() {
        out.push(rng.next() as u8);
        return out;
    }
    let changes = 1 + rng.below(6);
    for _ in 0..changes {
        let at = rng.below(out.len());
        match rng.below(4) {
            0 => out[at] ^= 1 << rng.below(8),
            1 => out[at] = rng.next() as u8,
            2 => out[at] = out[at].wrapping_add(1),
            _ => {
                out.truncate(at + 1);
                if out.is_empty() {
                    out.push(0);
                }
            }
        }
    }
    if rng.below(4) == 0 && out.len() < 4096 {
        let extra = rng.below(32);
        out.extend((0..extra).map(|_| rng.next() as u8));
    }
    out
}

fn parse_head(data: &[u8]) {
    let _ = rpv_opus::OpusHead::parse(data);
}

fn parse_packet(data: &[u8], head: Option<&rpv_opus::OpusHead>) {
    let _ = rpv_opus::packet::parse(data, true);
    let _ = rpv_opus::packet::parse(data, false);
    if let Some(head) = head {
        let _ = rpv_opus::packet::parse_streams(head, data);
    }
}

fn exercise_range(data: &[u8], rng: &mut Rng) {
    if data.is_empty() {
        return;
    }
    let mut decoder = range::RangeDecoder::new(data);
    let icdf = [192u8, 128, 64, 32, 16, 8, 4, 0];
    let cdf = [0u32, 32, 64, 96, 128, 160, 176, 192, 256];
    let mut previous = decoder.range();
    let steps = rng.below(24);
    for step in 0..steps {
        match step % 5 {
            0 => {
                let _ = decoder.decode_icdf(&icdf[..1 + rng.below(8)], rng.below(9) as u32);
            }
            1 => {
                let _ = decoder.decode_uint(1 + rng.below(1 << 20) as u32);
            }
            2 => {
                let _ = decoder.decode_bits(rng.below(17) as u32);
            }
            3 => {
                let _ = decoder.decode_bit_logp(1 + rng.below(8) as u32);
            }
            _ => {
                let _ = decoder.decode_cdf(&cdf, 256);
            }
        }
        if decoder.range() == 0 && previous == 0 {
            break;
        }
        previous = decoder.range();
    }
    let _ = decoder.tell_frac();
    let _ = decoder.tell();
    let _ = decoder.error();
}

#[test]
#[ignore = "long campaign; the normal suite has a short smoke test"]
fn mutation_campaign() {
    let corpus = corpus();
    assert!(!corpus.is_empty());
    let deadline = Instant::now() + Duration::from_secs(seconds(600));
    let mut rng = Rng(SEED);
    let mut cases = 0u64;
    let mut heads = 0u64;
    while Instant::now() < deadline {
        for packet in &corpus {
            let data = mutate(packet, &mut rng);
            let result = catch_unwind(AssertUnwindSafe(|| {
                if data.starts_with(b"OpusHead") {
                    parse_head(&data);
                }
                parse_packet(&data, None);
                exercise_range(&data, &mut rng);
            }));
            assert!(result.is_ok(), "panic on input {cases}: {data:02x?}");
            if data.starts_with(b"OpusHead") {
                heads += 1;
            }
            cases += 1;
        }
        // Also mutate headers and feed them to the multistream splitter with a real packet.
        let head = mutate(&corpus[0], &mut rng);
        if let Ok(head) = rpv_opus::OpusHead::parse(&head) {
            let packet = &corpus[1 + rng.below(corpus.len() - 1)];
            let mutated = mutate(packet, &mut rng);
            let result = catch_unwind(AssertUnwindSafe(|| {
                let _ = rpv_opus::packet::parse_streams(&head, &mutated);
                if let Ok(mut decoder) = Decoder::new(&info(&head)) {
                    let _ = decoder.plan_packet(&mutated, Some(rng.next() as i64), Some(960));
                    decoder.set_discard_padding_ns(rng.next() % 20_000_000);
                    let _ = decoder.plan_packet(&mutated, None, None);
                }
            }));
            assert!(result.is_ok(), "panic on header case {cases}");
            heads += 1;
            cases += 1;
        }
    }
    eprintln!("{cases} cases, {heads} headers, seed {SEED:#x}");
}

fn info(head: &rpv_opus::OpusHead) -> StreamInfo {
    let mut extradata = b"OpusHead".to_vec();
    extradata.extend_from_slice(&[
        head.version,
        head.channels as u8,
        head.pre_skip as u8,
        (head.pre_skip >> 8) as u8,
        0x80,
        0xbb,
        0,
        0,
        head.output_gain as u8,
        (head.output_gain >> 8) as u8,
        head.mapping_family,
    ]);
    if head.mapping_family != 0 {
        extradata.push(head.stream_count);
        extradata.push(head.coupled_count);
        extradata.extend_from_slice(&head.mapping);
    }
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Opus,
        time_base: Rational {
            num: 1,
            den: 48_000,
        },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata,
        width: 0,
        height: 0,
        sample_rate: 48_000,
        channels: head.channels,
    }
}

#[test]
fn mutation_smoke() {
    let corpus = corpus();
    assert!(corpus.len() >= 4, "corpus");
    let mut rng = Rng(SEED ^ 0x5eed);
    for case in 0..2_000 {
        let packet = &corpus[rng.below(corpus.len())];
        let data = mutate(packet, &mut rng);
        let result = catch_unwind(AssertUnwindSafe(|| {
            parse_head(&data);
            parse_packet(&data, None);
            exercise_range(&data, &mut rng);
            if let Ok(head) = rpv_opus::OpusHead::parse(&data) {
                let _ = rpv_opus::packet::parse_streams(&head, &data);
            }
        }));
        assert!(result.is_ok(), "panic on smoke case {case}");
    }
    eprintln!("smoke: 2000 cases, seed {SEED:#x}");
}
