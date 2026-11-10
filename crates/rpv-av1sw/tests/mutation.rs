use rpv_av1sw::Decoder;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Packet, StreamInfo, StreamKind, VideoDecoder};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[path = "../../rpv-vp9sw/tests/support/mod.rs"]
mod support;
use support::{md5, pack};

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn seed(name: &str) -> (StreamInfo, Vec<Packet>) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/av1/libaom")
        .join(name);
    let mut demux = BridgeDemuxer::open(&path).expect("required AV1 fuzz seed unavailable");
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .expect("video stream")
        .clone();
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet().expect("seed packet") {
        if p.stream == info.index {
            packets.push(p);
        }
    }
    (info, packets)
}

/// Decodes every packet (continuing after errors) and drains; returns the
/// frame hashes and whether any call failed.
fn decode(info: &StreamInfo, packets: &[Packet], threads: usize) -> (Vec<String>, bool) {
    let mut dec = Decoder::new(info).unwrap();
    dec.set_threads(threads);
    let mut got = Vec::new();
    let mut failed = false;
    for p in packets {
        failed |= dec.send(p).is_err();
        loop {
            match dec.receive() {
                Ok(Some(f)) => got.push(md5(&pack(&f))),
                Ok(None) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
    }
    failed |= dec.drain().is_err();
    loop {
        match dec.receive() {
            Ok(Some(f)) => got.push(md5(&pack(&f))),
            Ok(None) => break,
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    (got, failed)
}

/// Mutated pinned vectors decoded with frame threads (`RPV_AV1SW_THREADS`,
/// default 4) never panic and never hang (each stream has a watchdog of
/// `RPV_FUZZ_STREAM_SECS`, default 60 s). A mutated stream that decodes
/// without any error must give the same frames with 1 thread.
#[test]
#[ignore = "external AV1 seeds; RPV_FUZZ_SECS=600 for a full run"]
fn mutated_streams_never_panic_or_hang() {
    let seeds: Vec<_> = [
        "av1-1-b8-03-sizeup.mkv",
        "av1-1-b8-04-cdfupdate.ivf",
        "av1-1-b8-05-mv.ivf",
        "av1-1-b8-06-mfmv.ivf",
        "av1-1-b8-16-intra_only-intrabc-extreme-dv.ivf",
        "av1-1-b8-22-svc-L2T2.ivf",
        "av1-1-b8-23-film_grain-50.ivf",
        "av1-1-b10-00-quantizer-38.ivf",
        "av1-1-b10-23-film_grain-50.ivf",
    ]
    .iter()
    .map(|n| seed(n))
    .collect();
    let secs = env("RPV_FUZZ_SECS", 5);
    let watchdog = Duration::from_secs(env("RPV_FUZZ_STREAM_SECS", 60));
    let threads = env("RPV_AV1SW_THREADS", 4) as usize;
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ env("RPV_FUZZ_SEED", 0);
    let (mut runs, mut clean, mut compared) = (0u64, 0u64, 0u64);
    while Instant::now() < deadline {
        runs += 1;
        let (info, base) = &seeds[(runs as usize) % seeds.len()];
        let mut packets = base.clone();
        let flips = 1 + (xorshift(&mut rng) % 8) as usize;
        for _ in 0..flips {
            let p = &mut packets[(xorshift(&mut rng) as usize) % base.len()];
            if p.data.is_empty() {
                continue;
            }
            let i = (xorshift(&mut rng) as usize) % p.data.len();
            p.data[i] ^= 1 << (xorshift(&mut rng) % 8);
        }
        match xorshift(&mut rng) % 4 {
            0 => {
                let p = &mut packets[(xorshift(&mut rng) as usize) % base.len()];
                let n = (xorshift(&mut rng) as usize) % (p.data.len() + 1);
                p.data.truncate(n);
            }
            1 => {
                let i = (xorshift(&mut rng) as usize) % packets.len();
                packets.remove(i);
            }
            _ => {}
        }
        let (tx, rx) = mpsc::channel();
        let (info2, packets2) = (info.clone(), packets.clone());
        let worker = std::thread::spawn(move || {
            let threaded = decode(&info2, &packets2, threads);
            let single = (!threaded.1).then(|| decode(&info2, &packets2, 1));
            let _ = tx.send(());
            (threaded, single)
        });
        match rx.recv_timeout(watchdog) {
            Ok(()) => {}
            // The worker dropped the sender without reporting: it panicked.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = worker.join();
                panic!("run {runs}: decoder panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("run {runs}: decode did not finish within {watchdog:?} (deadlock?)")
            }
        }
        let ((frames, _failed), single) = match worker.join() {
            Ok(r) => r,
            Err(_) => panic!("run {runs}: decoder panicked"),
        };
        if let Some((one, one_failed)) = single {
            clean += 1;
            if !one_failed {
                compared += 1;
                assert_eq!(frames, one, "run {runs}: {threads} threads differ from 1");
            }
        }
    }
    eprintln!(
        "fuzz runs: {runs}, without errors: {clean}, compared with 1 thread: {compared}, threads {threads}"
    );
}
