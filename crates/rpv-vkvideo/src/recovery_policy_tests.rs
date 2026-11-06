//! Real decode with deterministic native-result injection, never damaged GPU entropy.
use crate::{
    DeviceContext, VkDecoder,
    video_session::{FAILED_ALLOCATION, FAILED_QUERY},
};
use rpv_core::{Demuxer, Error, StreamKind, VideoDecoder, VideoFrame};
use std::{path::Path, sync::Arc};
fn hash(f: VideoFrame) -> String {
    rpv_bridge::md5(
        &f.planes
            .into_iter()
            .flat_map(|p| p.data)
            .collect::<Vec<_>>(),
    )
}
fn run(path: &str, allocation: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join(path)).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == info.index {
            packets.push(p);
        }
    }
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    if allocation {
        FAILED_ALLOCATION.set(true);
        let mut rejected = false;
        for p in &packets {
            match gpu.send(p) {
                Err(Error::Unsupported(_)) => {
                    rejected = true;
                    break;
                }
                Err(e) => panic!("allocation must select software: {e}"),
                Ok(()) => {}
            }
        }
        assert!(
            rejected,
            "opening allocation exhaustion must return Unsupported"
        );
        assert!(!FAILED_ALLOCATION.get());
        return;
    }
    let mut last = None;
    for p in &packets[..12] {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            last = Some(hash(f.download()));
        }
    }
    let mut last = last.unwrap();
    FAILED_QUERY.set(true);
    let mut concealed = 0;
    for (i, p) in packets[12..20].iter().enumerate() {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            let got = hash(f.download());
            if FAILED_QUERY.get() {
                last = got;
            } else {
                assert_eq!(
                    got,
                    last,
                    "failed status must repeat the previous good image at packet {}",
                    i + 12
                );
                concealed += 1;
            }
        }
    }
    assert!(!FAILED_QUERY.get());
    assert!(concealed > 0);
    let mut cpu = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    for p in &packets {
        gpu.send(p).unwrap();
        cpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            got.push((f.pts, hash(f.download())));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push((f.pts, hash(f)));
        }
    }
    gpu.finish().unwrap();
    cpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        got.push((f.pts, hash(f.download())));
    }
    while let Some(f) = cpu.receive().unwrap() {
        want.push((f.pts, hash(f)));
    }
    assert_eq!(got.len(), 48);
    assert_eq!(got, want);
    println!(
        "{:?}: injected failed status concealed {concealed} outputs, 48 recovered hashes + PTS equal",
        info.codec
    );
}
macro_rules! tests {
    ($status:ident,$oom:ident,$path:literal) => {
        #[test]
        #[ignore = "known-good GPU work with failed query-result injection; monitor Xid"]
        fn $status() {
            run($path, false);
        }
        #[test]
        #[ignore = "opening allocation-result injection; monitor Xid"]
        fn $oom() {
            run($path, true);
        }
    };
}
tests!(h264_status, h264_allocation, "test-data/h264.mp4");
tests!(hevc_status, hevc_allocation, "test-data/hevc.mkv");
tests!(av1_status, av1_allocation, "test-data/av1.mkv");
tests!(vp9_status, vp9_allocation, "test-data/mp4-vp9.mp4");
