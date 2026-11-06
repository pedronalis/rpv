use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder};
use rpv_core::{Demuxer, Error, Packet, StreamKind, VideoDecoder, VideoFrame};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::Path, sync::Arc};
fn hash(f: VideoFrame) -> String {
    rpv_bridge::md5(
        &f.planes
            .into_iter()
            .flat_map(|p| p.data)
            .collect::<Vec<_>>(),
    )
}
#[test]
#[ignore = "rejects FMO on CPU, then submits only known-good H.264; monitor Xid"]
fn rejected_parameter_batch_cannot_poison_the_next_valid_gop() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("test-data/h264.mp4");
    let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    assert_eq!(info.extradata[4] & 3, 3);
    let mut bad =
        BridgeDemuxer::open(&root.join("test-data/conformance/h264/fate/FM1_BT_B.h264")).unwrap();
    let raw = bad.read_packet().unwrap().unwrap();
    let mut bytes = Vec::new();
    for nal in rpv_h264::nal_units(&raw.data, 0).unwrap() {
        bytes.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        bytes.extend_from_slice(nal);
    }
    bytes.extend_from_slice(&[0, 0, 0, 2, 9, 0xf0]);
    let events = rpv_h264::Parser::new(&info)
        .unwrap()
        .push(&Packet {
            stream: info.index,
            pts: Some(-1),
            dts: Some(-1),
            duration: None,
            keyframe: true,
            data: bytes.clone(),
        })
        .unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e,rpv_h264::Event::Params(p) if p.pps.groups>1)),
        "test packet must expose FMO before submission"
    );
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    assert!(matches!(
        gpu.send(&Packet {
            stream: info.index,
            pts: Some(-1),
            dts: Some(-1),
            duration: None,
            keyframe: true,
            data: bytes
        }),
        Err(Error::Unsupported(_))
    ));
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        gpu.send(&pkt).unwrap();
        cpu.send(&pkt).unwrap();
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
    println!("48 matching frames after rejected FMO parameter batch");
}
