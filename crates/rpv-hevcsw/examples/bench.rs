//! Throughput helper for the task-62 performance proof: decode an Annex-B HEVC
//! file as access units with 1..N worker threads and report end-to-end fps.
//!
//! usage: bench <file.hevc> [frames] [threads...]
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: bench <file.hevc> [frames] [threads...]");
    let limit: usize = args
        .next()
        .map(|v| v.parse().expect("frames must be a number"))
        .unwrap_or(usize::MAX);
    let threads: Vec<usize> = {
        let rest: Vec<usize> = args
            .map(|v| v.parse().expect("threads must be numbers"))
            .collect();
        if rest.is_empty() { vec![1, 4, 8] } else { rest }
    };
    for &n in &threads {
        let mut demux = rpv_bridge::BridgeDemuxer::open(std::path::Path::new(&path)).expect("open");
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .expect("video")
            .clone();
        let mut dec = rpv_hevcsw::Decoder::with_threads(&info, n).expect("decoder");
        let start = Instant::now();
        let mut frames = 0;
        // `RPV_BENCH_BATCH=N` sends N access units per call (frame parallelism).
        let batch: usize = std::env::var("RPV_BENCH_BATCH")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        let mut pending = Vec::new();
        let mut read = 0;
        while read < limit {
            let Some(packet) = demux.read_packet().expect("packet") else {
                break;
            };
            if packet.stream != info.index {
                continue;
            }
            read += 1;
            pending.push(packet);
            if pending.len() == batch {
                dec.send_batch(&pending).expect("send");
                pending.clear();
            }
            while dec.receive().expect("receive").is_some() {
                frames += 1;
            }
        }
        dec.send_batch(&pending).expect("send");
        while dec.receive().expect("receive").is_some() {
            frames += 1;
        }
        {
            dec.drain().expect("drain");
            while dec.receive().expect("receive").is_some() {
                frames += 1;
            }
        }
        let secs = start.elapsed().as_secs_f64();
        println!(
            "threads={n} frames={frames} wall={secs:.2}s {:.1} fps",
            frames as f64 / secs
        );
    }
}
