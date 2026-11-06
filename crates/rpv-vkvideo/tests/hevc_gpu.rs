use rpv_bridge::BridgeVideoDecoder;
use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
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
#[ignore = "known-good HEVC Main10 GPU batch; check Xid before and after"]
fn hevc_main10_matches_software_and_keeps_its_frame_lease() {
    let limit = std::env::var("RPV_GPU_PACKET_LIMIT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(48);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let mut d = rpv_mkv::MkvDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    let mut held = None;
    let mut n = 0;
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        gpu.send(&pkt).unwrap();
        cpu.send(&pkt).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            assert_eq!((f.width, f.height), (320, 180));
            if held.is_none() {
                held = Some(f.clone());
            }
            got.push((f.pts, hash(f.download())));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push((f.pts, hash(f)));
        }
        n += 1;
        if n >= limit {
            break;
        }
    }
    gpu.finish().unwrap();
    cpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        if held.is_none() {
            held = Some(f.clone());
        }
        got.push((f.pts, hash(f.download())));
    }
    while let Some(f) = cpu.receive().unwrap() {
        want.push((f.pts, hash(f)));
    }
    assert_eq!(got, want);
    assert_eq!(got.len(), limit.min(48));
    gpu.flush();
    assert!(gpu.receive().unwrap().is_none());
    drop(gpu);
    assert_eq!(hash(held.unwrap().download()), got[0].1);
    println!(
        "HEVC Main10: {} hashes and timestamps equal, held lease valid",
        got.len()
    );
}

#[test]
#[ignore = "known-good HEVC replay after seek and CPU rejection; monitor Xid"]
fn hevc_seek_and_rejected_packet_preserve_output_and_old_leases() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let mut d = rpv_mkv::MkvDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream == info.index {
            packets.push(pkt);
        }
    }
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let mut want = Vec::new();
    for pkt in &packets {
        cpu.send(pkt).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            want.push((f.pts, hash(f)));
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        want.push((f.pts, hash(f)));
    }
    assert_eq!(want.len(), 48);
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    let mut held = None;
    for round in 0..3 {
        if round == 1 {
            gpu.flush();
            assert!(gpu.receive().unwrap().is_none());
        }
        if round == 2 {
            let mut invalid = packets[0].clone();
            invalid.data.truncate(1);
            gpu.send(&invalid).unwrap();
            let concealed = gpu.receive().unwrap().expect("repeat the last good image");
            assert_eq!(concealed.pts, invalid.pts.or(invalid.dts).unwrap());
            assert_eq!(hash(concealed.download()), want.last().unwrap().1);
            assert!(gpu.receive().unwrap().is_none());
        }
        let mut got = Vec::new();
        for pkt in &packets {
            gpu.send(pkt).unwrap();
            while let Some(f) = gpu.receive().unwrap() {
                if held.is_none() {
                    held = Some(f.clone());
                }
                got.push((f.pts, hash(f.download())));
            }
        }
        gpu.finish().unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            got.push((f.pts, hash(f.download())));
        }
        assert_eq!(got, want, "round {round}");
    }
    drop(gpu);
    assert_eq!(hash(held.unwrap().download()), want[0].1);
    println!("144 HEVC hashes and timestamps equal across seek and CPU rejection; old lease valid");
}

#[test]
#[ignore = "known-good HEVC concealment after CPU rejection; monitor Xid"]
fn hevc_dependent_packets_after_rejection_repeat_until_irap_without_software_fallback() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let mut d = rpv_mkv::MkvDemuxer::open(&path).unwrap();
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
    let mut previous = None;
    for p in &packets[..12] {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            previous = Some(hash(f.download()));
        }
    }
    let previous = previous.unwrap();
    let mut bad = packets[12].clone();
    bad.data.truncate(1);
    gpu.send(&bad).unwrap();
    let concealed = gpu.receive().unwrap().unwrap();
    assert_eq!(
        (concealed.pts, hash(concealed.download())),
        (bad.pts.unwrap(), previous.clone())
    );
    for p in &packets[13..20] {
        let result = gpu.send(p);
        assert!(
            result.is_ok(),
            "dependent packet must stay on native recovery: {result:?}"
        );
        let f = gpu.receive().unwrap().expect("conceal with previous image");
        assert_eq!(f.pts, p.pts.unwrap());
        assert_eq!(hash(f.download()), previous);
        assert!(gpu.receive().unwrap().is_none());
    }
    gpu.send(&packets[0]).unwrap();
    for p in &packets[1..12] {
        gpu.send(p).unwrap();
    }
    let mut n = 0;
    while gpu.receive().unwrap().is_some() {
        n += 1;
    }
    assert!(n > 0);
    println!("seven dependent PTS repeat the previous image, IRAP resumes native output");
}
