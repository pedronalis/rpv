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
#[ignore = "known-good VP9 GPU batch; check Xid before and after"]
fn vp9_matches_software_and_keeps_its_frame_lease() {
    let limit = std::env::var("RPV_GPU_PACKET_LIMIT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(48);
    let path = std::env::var_os("RPV_VP9_GPU_INPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/mp4-vp9.mp4")
        });
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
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
            assert_eq!((f.width, f.height), (info.width, info.height));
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
    assert!(!got.is_empty());
    gpu.flush();
    assert!(gpu.receive().unwrap().is_none());
    drop(gpu);
    assert_eq!(hash(held.unwrap().download()), got[0].1);
    println!(
        "VP9: {} hashes and timestamps equal, held lease valid",
        got.len()
    );
}

#[test]
#[ignore = "known-good VP9 replay after seek and CPU rejection; monitor Xid"]
fn vp9_seek_and_rejected_packet_preserve_output_and_old_leases() {
    let path = std::env::var_os("RPV_VP9_GPU_INPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/mp4-vp9.mp4")
        });
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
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
    println!("144 VP9 hashes and timestamps equal across seek and CPU rejection; old lease valid");
}

#[test]
#[ignore = "known-good VP9 keyframe grows the session; monitor Xid"]
fn vp9_larger_keyframe_recreates_the_session_instead_of_using_software() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join("test-data/mp4-vp9.mp4")).unwrap();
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
            if held.is_none() {
                held = Some(f.clone());
            }
            got.push((f.width, f.height, hash(f.download())));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push((f.width, f.height, hash(f)));
        }
        n += 1;
        if n == 4 {
            break;
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        want.push((f.width, f.height, hash(f)));
    }
    let mut d =
        rpv_bridge::BridgeDemuxer::open(&root.join("target/review-vp9-resize.mkv")).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        gpu.send(&pkt).unwrap();
        cpu.send(&pkt).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            got.push((f.width, f.height, hash(f.download())));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push((f.width, f.height, hash(f)));
        }
    }
    gpu.finish().unwrap();
    cpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        got.push((f.width, f.height, hash(f.download())));
    }
    while let Some(f) = cpu.receive().unwrap() {
        want.push((f.width, f.height, hash(f)));
    }
    assert_eq!(got, want);
    assert_eq!(got.len(), 8);
    assert_eq!(hash(held.unwrap().download()), got[0].2);
    println!("VP9 320x180 to 512x288: 8 hashes and dimensions equal, old lease valid");
}
