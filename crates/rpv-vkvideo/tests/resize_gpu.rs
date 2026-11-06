//! Known-good independent pictures must grow the native session without losing leases.
use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::Path, sync::Arc};
fn fingerprint(f: VideoFrame) -> (u32, u32, String) {
    (
        f.width,
        f.height,
        rpv_bridge::md5(
            &f.planes
                .into_iter()
                .flat_map(|p| p.data)
                .collect::<Vec<_>>(),
        ),
    )
}
fn resize(paths: &[&str], count: usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = None;
    let (mut got, mut want, mut held) = (Vec::new(), Vec::new(), None);
    for path in paths {
        let mut d = rpv_bridge::BridgeDemuxer::open(&root.join(path)).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let native = gpu.get_or_insert_with(|| VkDecoder::new(&ctx, &info).unwrap());
        let mut cpu = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
        while let Some(p) = d.read_packet().unwrap() {
            if p.stream != info.index {
                continue;
            }
            native.send(&p).unwrap();
            cpu.send(&p).unwrap();
            while let Some(f) = native.receive().unwrap() {
                assert_eq!(f.crop, [0, 0]);
                if held.is_none() {
                    held = Some(f.clone());
                }
                got.push(fingerprint(f.download()));
            }
            while let Some(f) = cpu.receive().unwrap() {
                want.push(fingerprint(f));
            }
        }
        cpu.finish().unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            want.push(fingerprint(f));
        }
    }
    let gpu = gpu.as_mut().unwrap();
    gpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        got.push(fingerprint(f.download()));
    }
    assert_eq!(got, want);
    assert_eq!(got.len(), count);
    assert_eq!(fingerprint(held.unwrap().download()), got[0]);
    assert_eq!((got.last().unwrap().0, got.last().unwrap().1), (512, 288));
    println!("{count} hashes and dimensions equal, old lease valid: {paths:?}");
}
#[test]
#[ignore = "known-good HEVC IDR resize; monitor Xid"]
fn hevc_independent_resize() {
    resize(&["target/review-hevc-switch.hevc"], 8);
}
#[test]
#[ignore = "known-good AV1 keyframe + new sequence; monitor Xid"]
fn av1_independent_resize() {
    resize(&["test-data/av1.mkv", "target/review-av1-resize.mkv"], 52);
}
