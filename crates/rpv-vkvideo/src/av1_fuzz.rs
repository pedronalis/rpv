//! CPU-only mutation coverage of parser events at the native trust boundary.
use crate::{
    av1_validate as validate,
    validate::{Limits, reference_sizes},
};
use rpv_av1::{Event, Params, Parser};
use rpv_core::{Demuxer, Result, StreamKind};
use std::{
    path::Path,
    time::{Duration, Instant},
};
#[derive(Clone)]
struct State {
    params: Option<Params>,
    live: [bool; 16],
    dimensions: [Option<(u32, u32)>; 16],
}
impl State {
    fn new(params: Option<Params>) -> Self {
        Self {
            params,
            live: [false; 16],
            dimensions: [None; 16],
        }
    }
    fn reset(&mut self) {
        self.live.fill(false);
        self.dimensions.fill(None);
    }
    fn structural(&self, events: &[Event]) {
        let mut live = self.live;
        for e in events {
            match e {
                Event::Params(_) => {}
                Event::Decode(p) => {
                    assert!(
                        p.slot < 9 && !live[p.slot as usize],
                        "invalid parser destination slot"
                    );
                    for (i, (slot, _)) in p.references.iter().enumerate() {
                        assert!(
                            *slot < 9
                                && *slot != p.slot
                                && live[*slot as usize]
                                && !p.references[..i].iter().any(|(s, _)| s == slot),
                            "parser reference is not live and unique"
                        );
                    }
                    live[p.slot as usize] = true;
                }
                Event::Output { slot, .. } => assert!(
                    *slot < 9 && live[*slot as usize],
                    "parser output is not live"
                ),
                Event::Free { slot } => {
                    assert!(
                        *slot < 9 && live[*slot as usize],
                        "parser frees an inactive slot"
                    );
                    live[*slot as usize] = false;
                }
            }
        }
    }
    fn native(&mut self, events: &[Event]) -> Result<()> {
        for e in events {
            match e {
                Event::Params(p) => {
                    validate::parameters(p)?;
                    if let Some(old) = &self.params {
                        validate::sequence_change(old, p, self.live.iter().any(|&v| v))?;
                    }
                    self.params = Some(p.clone());
                }
                Event::Decode(p) => {
                    reference_sizes(
                        p.header.width,
                        p.header.height,
                        p.references.iter().map(|(slot, _)| *slot),
                        &self.dimensions,
                    )?;
                    validate::picture(
                        p,
                        &Limits {
                            bytes: 64 * 1024 * 1024,
                            slots: 9,
                            refs: 7,
                        },
                        &self.live,
                        self.params
                            .as_ref()
                            .expect("parser emitted a picture without parameters"),
                    )?;
                    self.live[p.slot as usize] = true;
                    self.dimensions[p.slot as usize] = Some((p.header.upscaled, p.header.height));
                }
                Event::Output { slot, .. } => assert!(self.live[*slot as usize]),
                Event::Free { slot } => {
                    self.live[*slot as usize] = false;
                    self.dimensions[*slot as usize] = None;
                }
            }
        }
        Ok(())
    }
}
fn push(parser: &mut Parser, state: &mut State, pkt: &rpv_core::Packet) -> (u64, u64) {
    let mut candidate = parser.clone();
    match candidate.push(pkt) {
        Ok(events) => {
            state.structural(&events);
            let mut checked = state.clone();
            if checked.native(&events).is_ok() {
                *parser = candidate;
                *state = checked;
                (1, 0)
            } else {
                parser.start_recovery();
                state.reset();
                (0, 1)
            }
        }
        Err(_) => {
            parser.start_recovery();
            state.reset();
            (0, 0)
        }
    }
}
#[test]
#[ignore = "600-second deterministic AV1 parser + native preflight campaign; CPU only"]
fn av1_mutations_preserve_live_reference_coherence_and_native_bounds() {
    const SEED: u64 = 0x5250564156315232;
    let seconds = std::env::var("RPV_FUZZ_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
    let mut paths: Vec<_> = manifest
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
        .filter(|p| p.starts_with("test-data/conformance/av1/") && !p.ends_with("/md5sum"))
        .map(|p| root.join(p))
        .collect();
    paths.push(root.join("test-data/av1.mkv"));
    for name in [
        "review-av1-recovery-forward.ivf",
        "review-av1-intra-only.ivf",
        "review-av1-odd-svt.mkv",
        "review-av1-odd8-svt.mkv",
        "review-av1-level31.mkv",
    ] {
        let p = root.join("target").join(name);
        if p.exists() {
            paths.push(p);
        }
    }
    for i in 1..=16 {
        let p = root.join(format!("target/review-av1-grain-{i}.ivf"));
        if p.exists() {
            paths.push(p);
        }
    }
    for lag in 0..=1 {
        let p = root.join(format!("target/review-av1-grain-lag{lag}.ivf"));
        if p.exists() {
            paths.push(p);
        }
    }
    paths.sort();
    let mut corpus = Vec::new();
    for path in paths {
        let Ok(mut d) = rpv_bridge::BridgeDemuxer::open(&path) else {
            continue;
        };
        let Some(info) = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .cloned()
        else {
            continue;
        };
        let mut packets = Vec::new();
        while packets.len() < 32 {
            let Ok(Some(p)) = d.read_packet() else { break };
            if p.stream == info.index && p.data.len() <= 1 << 20 {
                packets.push(p);
            }
        }
        if !packets.is_empty() {
            corpus.push((info, packets));
        }
    }
    assert!(corpus.len() >= 256);
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }
    let (mut rng, mut count, mut empty, mut accepted, mut rejected) =
        (SEED, 0u64, 0u64, 0u64, 0u64);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let (base, packets) = &corpus[next(&mut rng) as usize % corpus.len()];
        let mut info = base.clone();
        if !info.extradata.is_empty() && next(&mut rng).is_multiple_of(3) {
            let at = next(&mut rng) as usize % info.extradata.len();
            info.extradata[at] ^= next(&mut rng) as u8;
        }
        let mut packet = packets[next(&mut rng) as usize % packets.len()].clone();
        if !packet.data.is_empty() {
            for _ in 0..1 + next(&mut rng) % 16 {
                let at = next(&mut rng) as usize % packet.data.len();
                packet.data[at] ^= next(&mut rng) as u8;
            }
            if next(&mut rng).is_multiple_of(4) {
                packet
                    .data
                    .truncate(next(&mut rng) as usize % packet.data.len());
            }
        }
        let prefix = if count.is_multiple_of(2) {
            empty += 1;
            0
        } else {
            3
        };
        let recovering = next(&mut rng).is_multiple_of(4);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut parser) = Parser::new(&info) {
                let mut state = State::new(parser.initial_params());
                if recovering {
                    parser.start_recovery();
                }
                for p in packets.iter().take(prefix) {
                    let (a, r) = push(&mut parser, &mut state, p);
                    accepted += a;
                    rejected += r;
                }
                let (a, r) = push(&mut parser, &mut state, &packet);
                accepted += a;
                rejected += r;
                let events = parser.flush();
                state.structural(&events);
                let _ = state.native(&events);
            }
        }));
        if result.is_err() {
            std::fs::write(
                root.join("target/av1-native-fuzz-panic-packet.bin"),
                &packet.data,
            )
            .unwrap();
            std::fs::write(
                root.join("target/av1-native-fuzz-panic-extra.bin"),
                &info.extradata,
            )
            .unwrap();
            panic!("seed={SEED:#x}, iteration={count}, prefix={prefix}, recovering={recovering}");
        }
        count += 1;
    }
    assert!(empty > 0 && accepted > 0 && rejected > 0);
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3}s; {empty} from empty state; {accepted} batches accepted by native preflight; {rejected} native rejections; {} streams; zero panics/coherence failures",
        start.elapsed().as_secs_f64(),
        corpus.len()
    );
}
