//! Unsupported stream properties always propagate so playback can fall back to software,
//! even on a mid-stream switch after native GPU decoding has already started.
//! Corrupt packets (`Error::Invalid`) still resynchronize and repeat the last good frame.
use rpv_core::{Codec, Demuxer, Error, Packet, StreamInfo, StreamKind};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::Path, sync::Arc};
fn packets(path: &str) -> (StreamInfo, Vec<Packet>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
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
    (info, packets)
}
fn unsupported_after_opening_propagates_for_fallback(good: &str, bad: &str) {
    let (info, packets) = packets(good);
    let (bad_info, bad_packets) = self::packets(bad);
    let mut bad = bad_packets[0].clone();
    if matches!(info.codec, Codec::H264 | Codec::Hevc) {
        let index = if info.codec == Codec::H264 { 4 } else { 21 };
        let from = if bad_info.extradata.first() == Some(&1) {
            (bad_info.extradata[index] & 3) as usize + 1
        } else {
            0
        };
        let to = (info.extradata[index] & 3) as usize + 1;
        let mut bytes = Vec::new();
        for nal in rpv_core::bits::nal_units(&bad.data, from).unwrap() {
            bytes.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - to..]);
            bytes.extend_from_slice(nal);
        }
        bad.data = bytes;
    }
    bad.stream = info.index;
    bad.pts = Some(99999);
    bad.dts = bad.pts;
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut unopened = VkDecoder::new(&ctx, &info).unwrap();
    assert!(
        matches!(unopened.send(&bad), Err(Error::Unsupported(_))),
        "fixture must reach Unsupported before any native submission"
    );
    drop(unopened);
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    let mut last = None;
    for p in &packets[..12] {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            last = Some(f);
        }
    }
    let last = last.unwrap();
    let previous = last.download();
    assert!(
        matches!(gpu.send(&bad), Err(Error::Unsupported(_))),
        "Unsupported after opening must propagate so Video::fallback() can switch to CPU"
    );
    // Corrupt/invalid packet must still recover on GPU by repeating the last good frame.
    let mut corrupt = packets[0].clone();
    corrupt.pts = Some(99999);
    corrupt.dts = corrupt.pts;
    corrupt.data = vec![0xff; 16];
    gpu.send(&corrupt)
        .expect("corrupt packet after opening must resynchronize on the GPU");
    if let Some(f) = gpu.receive().unwrap() {
        assert_eq!(f.width, last.width);
        assert_eq!(f.height, last.height);
        assert_eq!(
            f.download()
                .planes
                .iter()
                .map(|p| &p.data)
                .collect::<Vec<_>>(),
            previous.planes.iter().map(|p| &p.data).collect::<Vec<_>>()
        );
    }
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn h264_unsupported_propagates_after_opening() {
    unsupported_after_opening_propagates_for_fallback(
        "test-data/h264.mp4",
        "test-data/conformance/h264/fate/FM1_BT_B.h264",
    );
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn hevc_unsupported_propagates_after_opening() {
    unsupported_after_opening_propagates_for_fallback(
        "test-data/hevc.mkv",
        "test-data/conformance/hevc/fate/Main_422_10_A_RExt_Sony_1.bin",
    );
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn av1_unsupported_propagates_after_opening() {
    unsupported_after_opening_propagates_for_fallback(
        "test-data/av1.mkv",
        "test-data/conformance/av1/libaom/av1-1-b8-24-monochrome.ivf",
    );
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn vp9_unsupported_propagates_after_opening() {
    unsupported_after_opening_propagates_for_fallback(
        "test-data/mp4-vp9.mp4",
        "target/review-vp9-profile1.mkv",
    );
}
