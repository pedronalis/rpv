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

// Packet corruption is detected on CPU before mutated entropy reaches Vulkan.
fn damaged_packet_repeats_until_random_access(path: &str) {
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
    let mut last = None;
    for p in &packets[..12] {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            last = Some(f);
        }
    }
    let last = last.unwrap();
    let want = hash(last.download());
    let mut bad = packets[12].clone();
    bad.data.truncate(1);
    gpu.send(&bad)
        .expect("packet damage must resynchronize without a software fallback");
    let f = gpu
        .receive()
        .unwrap()
        .expect("damaged packet must repeat the last good frame");
    assert_eq!(
        (f.pts, hash(f.download())),
        (bad.pts.or(bad.dts).unwrap(), want.clone())
    );
    for p in &packets[13..20] {
        assert!(!p.keyframe);
        gpu.send(p).unwrap();
        let f = gpu
            .receive()
            .unwrap()
            .expect("dependent packet must repeat the last good frame");
        assert_eq!(
            (f.pts, hash(f.download())),
            (p.pts.or(p.dts).unwrap(), want.clone())
        );
    }
    let mut cpu = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut expected) = (Vec::new(), Vec::new());
    for p in &packets {
        gpu.send(p).unwrap();
        cpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            if got.is_empty() {
                assert_eq!(
                    f.image, last.image,
                    "same-size recovery must reuse the image array"
                );
            }
            got.push((f.pts, hash(f.download())));
        }
        while let Some(f) = cpu.receive().unwrap() {
            expected.push((f.pts, hash(f)));
        }
    }
    gpu.finish().unwrap();
    cpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        got.push((f.pts, hash(f.download())));
    }
    while let Some(f) = cpu.receive().unwrap() {
        expected.push((f.pts, hash(f)));
    }
    assert_eq!(got, expected);
    assert_eq!(got.len(), 48);
    assert_eq!(hash(last.download()), want);
    println!(
        "{:?}: 8 concealed frames with current PTS, 48 recovered hashes and timestamps equal, old lease valid",
        info.codec
    );
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn h264_damage_resynchronizes() {
    damaged_packet_repeats_until_random_access("test-data/h264.mp4");
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn hevc_damage_resynchronizes() {
    damaged_packet_repeats_until_random_access("test-data/hevc.mkv");
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn av1_damage_resynchronizes() {
    damaged_packet_repeats_until_random_access("test-data/av1.mkv");
}
#[test]
#[ignore = "GPU batch, monitor Xid"]
fn vp9_damage_resynchronizes() {
    damaged_packet_repeats_until_random_access("test-data/mp4-vp9.mp4");
}

#[test]
#[ignore = "known-good x264 open GOP recovery point; monitor Xid"]
fn h264_non_idr_recovery_point_resumes_without_waiting_for_an_idr() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = BridgeDemuxer::open(&root.join("target/review-h264-open-gop.mkv")).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let length = (info.extradata[4] & 3) as usize + 1;
    let mut packets = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == info.index {
            packets.push(p);
        }
    }
    let recovery = packets
        .iter()
        .enumerate()
        .skip(12)
        .find_map(|(i, p)| {
            let nals = rpv_h264::nal_units(&p.data, length).unwrap();
            if nals.iter().any(|n| n[0] & 31 == 5) {
                return None;
            }
            nals.iter()
                .find_map(|n| {
                    if n[0] & 31 == 6 {
                        rpv_h264::sei::recovery_point(n).unwrap()
                    } else {
                        None
                    }
                })
                .map(|point| (i, point))
        })
        .expect("encoder must provide a non-IDR recovery point");
    assert_eq!(recovery.1.frame_count, 0);
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let mut expected = std::collections::BTreeMap::new();
    for p in &packets {
        cpu.send(p).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            expected.insert(f.pts, hash(f));
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        expected.insert(f.pts, hash(f));
    }
    let damaged_at = recovery.0 - 5;
    let mut last = None;
    for p in &packets[..damaged_at] {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            last = Some(hash(f.download()));
        }
    }
    let last = last.unwrap();
    let mut bad = packets[damaged_at].clone();
    bad.data.truncate(1);
    gpu.send(&bad).unwrap();
    let concealed = gpu.receive().unwrap().unwrap();
    assert_eq!(
        (concealed.pts, hash(concealed.download())),
        (bad.pts.unwrap(), last.clone())
    );
    let mut recovered = 0;
    for (i, p) in packets.iter().enumerate().skip(damaged_at + 1) {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            if i < recovery.0 {
                assert_eq!((f.pts, hash(f.download())), (p.pts.unwrap(), last.clone()));
            }
            if i >= recovery.0 + 5 && f.pts >= packets[recovery.0].pts.unwrap() {
                assert_eq!(
                    hash(f.download()),
                    expected[&f.pts],
                    "recovery point {}, output {}",
                    recovery.0,
                    f.pts
                );
                recovered += 1;
            }
        }
    }
    gpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        assert_eq!(hash(f.download()), expected[&f.pts]);
        recovered += 1;
    }
    assert!(
        recovered > 48,
        "only {recovered} outputs recovered after a non-IDR I picture"
    );
    println!(
        "{recovered} open-GOP hashes equal after non-IDR recovery point at packet {}",
        recovery.0
    );
}

#[test]
#[ignore = "libdav1d-validated hidden forward key; monitor Xid"]
fn av1_hidden_forward_key_recovers_when_the_same_packet_loses_an_inter_reference() {
    av1_intra_recovery("target/review-av1-recovery-forward.ivf", 80);
}
#[test]
#[ignore = "libdav1d-validated non-resilient intra-only; monitor Xid"]
fn av1_non_resilient_intra_only_recovers_with_consistent_parser_and_session() {
    av1_intra_recovery("target/review-av1-intra-only.ivf", 1);
}
fn av1_intra_recovery(path: &str, count: usize) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = BridgeDemuxer::open(&root.join(path)).unwrap();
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
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let mut expected = std::collections::BTreeMap::new();
    for p in &packets {
        cpu.send(p).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            expected.insert(f.pts, hash(f));
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        expected.insert(f.pts, hash(f));
    }
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
    for p in &packets[..8] {
        gpu.send(p).unwrap();
        while gpu.receive().unwrap().is_some() {}
    }
    let mut bad = packets[8].clone();
    bad.data.truncate(1);
    gpu.send(&bad).unwrap();
    while gpu.receive().unwrap().is_some() {}
    let mut recovered = 0;
    for (i, p) in packets.iter().enumerate().skip(9) {
        gpu.send(p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            if i >= 17 {
                assert_eq!(
                    hash(f.download()),
                    expected[&f.pts],
                    "forward key output at packet {i}, PTS {}",
                    f.pts
                );
                recovered += 1;
            }
        }
    }
    gpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        assert_eq!(hash(f.download()), expected[&f.pts]);
        recovered += 1;
    }
    assert_eq!(recovered, count);
    println!("{count} hashes equal after independent hidden intra recovery: {path}");
}

#[test]
#[ignore = "known-good x265 CRA startup, seek and splice; monitor Xid"]
fn hevc_cra_handles_mid_gop_start_seek_and_splice_without_eos() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = BridgeDemuxer::open(&root.join("target/review-hevc-cra.mkv")).unwrap();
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
    let length = (info.extradata[21] & 3) as usize + 1;
    let cra = packets
        .iter()
        .enumerate()
        .skip(8)
        .find(|(_, p)| {
            rpv_hevc::nal_units(&p.data, length)
                .unwrap()
                .iter()
                .any(|n| n[0] >> 1 & 63 == 21)
        })
        .map(|(i, _)| i)
        .expect("fixture must contain CRA");
    let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
    let mut expected = std::collections::BTreeMap::new();
    for p in &packets {
        cpu.send(p).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            expected.insert(f.pts, hash(f));
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        expected.insert(f.pts, hash(f));
    }
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for mode in 0..3 {
        let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
        if mode != 0 {
            for p in &packets[..8] {
                gpu.send(p).unwrap();
                while gpu.receive().unwrap().is_some() {}
            }
        }
        if mode == 1 {
            gpu.flush();
        }
        let start = if mode == 2 { cra } else { cra - 4 };
        let mut checked = 0;
        for (i, p) in packets.iter().enumerate().skip(start) {
            gpu.send(p).unwrap();
            while let Some(f) = gpu.receive().unwrap() {
                if i < cra {
                    assert!(
                        mode == 2,
                        "dependent pictures must be suppressed before the first CRA"
                    );
                }
                if i >= cra + 5 && f.pts >= packets[cra].pts.unwrap() {
                    assert_eq!(
                        hash(f.download()),
                        expected[&f.pts],
                        "CRA mode {mode}, packet {i}"
                    );
                    checked += 1;
                }
            }
        }
        gpu.finish().unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            assert_eq!(hash(f.download()), expected[&f.pts]);
            checked += 1;
        }
        assert!(
            checked >= 48,
            "mode {mode}: only {checked} recovered outputs"
        );
        println!("CRA mode {mode}: {checked} hashes equal after independent point {cra}");
    }
}
