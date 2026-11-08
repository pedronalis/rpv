//! Mutation fuzzing with a fixed seed. The normal test runs for a few seconds;
//! the long run honours `RPV_FUZZ_SECS` (600 s for the task proof).

use std::path::Path;
use std::time::{Duration, Instant};

use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_theora::Decoder;

const SEED: u64 = 0x9e37_79b9_7f4a_7c15;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

struct Corpus {
    extradata: Vec<u8>,
    packets: Vec<Vec<u8>>,
    vp3: Option<(u32, usize, usize)>,
}

fn corpus(path: &Path, kind: &str) -> Corpus {
    match kind {
        "ogg" => {
            let mut demux = rpv_ogg::OggDemuxer::open(path).expect("open ogg");
            let stream = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .expect("video stream")
                .clone();
            let mut packets = Vec::new();
            while let Some(packet) = demux.read_packet().expect("packet") {
                if packet.stream == stream.index {
                    packets.push(packet.data);
                }
            }
            Corpus {
                extradata: stream.extradata,
                packets,
                vp3: None,
            }
        }
        "mkv" => {
            let mut demux = rpv_mkv::MkvDemuxer::open(path).expect("open mkv");
            let stream = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .expect("video stream")
                .clone();
            let mut packets = Vec::new();
            while let Some(packet) = demux.read_packet().expect("packet") {
                if packet.stream == stream.index {
                    packets.push(packet.data);
                }
            }
            Corpus {
                extradata: stream.extradata,
                packets,
                vp3: None,
            }
        }
        "avi" => {
            let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).expect("open avi");
            let stream = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .expect("video stream")
                .clone();
            let mut packets = Vec::new();
            while let Some(packet) = demux.read_packet().expect("packet") {
                if packet.stream == stream.index {
                    packets.push(packet.data);
                }
            }
            Corpus {
                extradata: Vec::new(),
                packets,
                vp3: Some((1, stream.width as usize, stream.height as usize)),
            }
        }
        _ => unreachable!(),
    }
}

fn mutate(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = data.to_vec();
    if out.is_empty() {
        return vec![0];
    }
    match rng.below(4) {
        0 => {
            for _ in 0..=rng.below(8) {
                let at = rng.below(out.len());
                out[at] ^= 1 << rng.below(8);
            }
        }
        1 => {
            let at = rng.below(out.len());
            out[at] = rng.next() as u8;
        }
        2 => {
            let cut = rng.below(out.len());
            out.truncate(cut.max(1));
        }
        _ => {
            let at = rng.below(out.len());
            let len = rng.below(8).min(out.len() - at);
            out[at..at + len].fill(0);
        }
    }
    out
}

fn fuzz_for(seconds: u64, external: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(if external {
        "../../target/fate/vp3"
    } else {
        "tests/data"
    });
    let vectors: &[(&str, &str)] = if external {
        &[
            ("offset_test.ogv", "ogg"),
            ("coeff_level64.mkv", "mkv"),
            ("vp31.avi", "avi"),
        ]
    } else {
        &[("tiny.ogv", "ogg")]
    };
    let mut rng = Rng(SEED);
    let mut iterations = 0u64;
    for &(name, kind) in vectors {
        let path = root.join(name);
        assert!(path.exists(), "missing FATE vector {}", path.display());
        let corpus = corpus(&path, kind);
        let deadline =
            Instant::now() + Duration::from_secs_f64(seconds as f64 / vectors.len() as f64);
        assert!(!corpus.packets.is_empty(), "{name} has no packets");
        while Instant::now() < deadline {
            let mut decoder = match &corpus.vp3 {
                Some((version, width, height)) => Decoder::vp3(*version, *width, *height),
                None => {
                    // Sometimes feed a mutated setup header: it must be
                    // rejected without panicking or allocating wildly.
                    let extradata = if rng.below(4) == 0 {
                        mutate(&corpus.extradata, &mut rng)
                    } else {
                        corpus.extradata.clone()
                    };
                    match Decoder::new(&extradata) {
                        Ok(decoder) => decoder,
                        Err(_) => continue,
                    }
                }
            };
            for _ in 0..rng.below(6) + 1 {
                let index = rng.below(corpus.packets.len());
                let data = mutate(&corpus.packets[index], &mut rng);
                let packet = rpv_core::Packet {
                    stream: 0,
                    pts: Some(0),
                    dts: Some(0),
                    duration: None,
                    keyframe: index == 0,
                    data,
                };
                let _ = decoder.send(&packet);
                while decoder.receive().expect("receive must not fail").is_some() {}
                iterations += 1;
                if iterations.is_multiple_of(2000) {
                    println!("... {iterations} mutated packets");
                }
            }
        }
    }
    assert!(iterations > 0, "fuzz did not run");
    println!("mutation fuzz: {iterations} mutated packets in {seconds}s, seed {SEED:#x}");
}

#[test]
fn mutation_smoke() {
    fuzz_for(3, false);
}

#[test]
#[ignore = "long mutation run; set RPV_FUZZ_SECS=600 for the task proof"]
fn mutation_600s() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    fuzz_for(seconds, true);
}
