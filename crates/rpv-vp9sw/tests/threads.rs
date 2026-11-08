//! Tile parallelism must not change a single decoded sample.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, PixelFormat, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;

fn decode(path: &Path, threads: usize, limit: usize) -> Vec<Vec<u8>> {
    let mut demux = BridgeDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new();
    dec.set_threads(threads);
    let mut frames = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        dec.send(&pkt).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            let (sx, sy, bytes) = match f.format {
                PixelFormat::Yuv420p => (2, 2, 1),
                PixelFormat::Yuv420p10 | PixelFormat::Yuv420p12 => (2, 2, 2),
                other => panic!("unexpected format {other:?}"),
            };
            let (w, h) = (f.width as usize, f.height as usize);
            let mut out = Vec::new();
            for (i, p) in f.planes.iter().enumerate() {
                let (pw, ph) = if i == 0 {
                    (w, h)
                } else {
                    (w.div_ceil(sx), h.div_ceil(sy))
                };
                for row in 0..ph {
                    let start = row * p.stride;
                    out.extend_from_slice(&p.data[start..start + pw * bytes]);
                }
            }
            frames.push(out);
            if frames.len() >= limit {
                return frames;
            }
        }
    }
    frames
}

#[test]
fn tile_workers_match_single_thread() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Frame-parallel decoding off exercises the entropy-count merge; the
    // sweep also runs every tiled vector with workers through RPV_THREADS.
    let name = "vp90-2-08-tile_1x4.webm";
    let path = root.join("test-data/conformance/vp9/libvpx").join(name);
    let one = decode(&path, 1, 2);
    let four = decode(&path, 4, 2);
    assert!(!one.is_empty(), "{name}: the tiled vector decoded no frames");
    assert_eq!(one.len(), four.len(), "{name}: frame count differs");
    for (i, (a, b)) in one.iter().zip(&four).enumerate() {
        assert_eq!(a, b, "{name}: frame {i} differs between 1 and 4 workers");
    }
}
