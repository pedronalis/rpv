//! Bounded entropy damage on a real stream, followed by an unmodified random-access GOP.
use rpv_bridge::BridgeVideoDecoder;
use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder, VideoFrame};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::PathBuf, process::Command, sync::Arc};
const SEED: u64 = 0x525056564b4d3031;
fn kernel(start: &str) {
    let out = Command::new("journalctl")
        .args(["-k", "--since", start])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    if text.to_lowercase().contains("xid") {
        eprintln!("Xid: stop all GPU work immediately\n{text}");
        std::process::exit(90);
    }
}
fn hash(f: VideoFrame) -> String {
    rpv_bridge::md5(
        &f.planes
            .into_iter()
            .flat_map(|p| p.data)
            .collect::<Vec<_>>(),
    )
}
fn drain(gpu: &mut VkDecoder, out: &mut Vec<String>, threshold: i64) {
    while let Some(f) = gpu.receive().unwrap() {
        if f.pts >= threshold {
            out.push(hash(f.download()));
        }
    }
}
fn mutate(packet: &Packet, length_size: usize, seed: &mut u64, trial: usize) -> Packet {
    let nals = rpv_h264::nal_units(&packet.data, length_size).unwrap();
    let mut target = None;
    for nal in &nals {
        if matches!(nal[0] & 31, 1 | 5) && nal.len() > 2048 {
            target = Some(nal.as_ptr() as usize - packet.data.as_ptr() as usize);
            break;
        }
    }
    let target = target.unwrap();
    let mut bytes = Vec::new();
    for nal in nals {
        let mut nal = nal.to_vec();
        let offset = bytes.len() + length_size;
        if offset == target {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            if trial.is_multiple_of(4) {
                nal.truncate(nal.len() * 3 / 4);
            } else {
                let from = 512.max(nal.len() / 2);
                let span = nal.len() - from - 3;
                let index = (0..span)
                    .map(|n| from + (*seed as usize).wrapping_add(n) % span)
                    .find(|&i| nal[i - 2] > 3 && nal[i - 1] > 3 && nal[i + 1] > 3 && nal[i + 2] > 3)
                    .unwrap();
                nal[index] ^= 1 << (*seed % 8);
            }
        }
        let len = nal.len() as u32;
        bytes.extend_from_slice(&len.to_be_bytes()[4 - length_size..]);
        bytes.extend_from_slice(&nal);
    }
    Packet {
        data: bytes,
        ..packet.clone()
    }
}
#[test]
#[ignore = "exactly 100 guarded mutations on a real stream; requires source and kernel start"]
fn one_hundred_entropy_mutations_recover_on_the_next_idr_without_xid() {
    let source =
        PathBuf::from(std::env::var_os("RPV_MUTATION_SOURCE").expect("RPV_MUTATION_SOURCE"));
    let start = std::env::var("RPV_MUTATION_START").expect("RPV_MUTATION_START");
    kernel(&start);
    let mut demux = rpv_mkv::MkvDemuxer::open(&source).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let length_size = usize::from((info.extradata[4] & 3) + 1);
    let mut packets = Vec::new();
    while packets.len() < 32 {
        let p = demux.read_packet().unwrap().unwrap();
        if p.stream == info.index {
            packets.push(p);
        }
    }
    let target = (12..packets.len() - 5)
        .find(|&i| {
            rpv_h264::nal_units(&packets[i].data, length_size)
                .unwrap()
                .iter()
                .any(|n| matches!(n[0] & 31, 1 | 5) && n.len() > 2048)
        })
        .unwrap();
    let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
    let mut want = Vec::new();
    for p in &packets {
        oracle.send(p).unwrap();
        while let Some(f) = oracle.receive().unwrap() {
            want.push(hash(f));
        }
    }
    oracle.finish().unwrap();
    while let Some(f) = oracle.receive().unwrap() {
        want.push(hash(f));
    }
    assert_eq!(want.len(), 32);
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (mut seed, mut rejected) = (SEED, 0);
    let offset = 1_000_000_000i64;
    for trial in 0..100 {
        kernel(&start);
        let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
        let mut discard = Vec::new();
        for p in &packets[..target] {
            gpu.send(p).unwrap();
            drain(&mut gpu, &mut discard, i64::MAX);
        }
        let damaged = mutate(&packets[target], length_size, &mut seed, trial);
        for p in std::iter::once(&damaged).chain(packets[target + 1..target + 5].iter()) {
            if gpu.send(p).is_err() {
                rejected += 1;
                kernel(&start);
            }
            drain(&mut gpu, &mut discard, i64::MAX);
        }
        kernel(&start);
        let mut got = Vec::new();
        for (i, p) in packets.iter().enumerate() {
            let p = Packet {
                pts: Some(p.pts.unwrap_or(i as i64) + offset),
                dts: p.dts.map(|v| v + offset),
                ..p.clone()
            };
            gpu.send(&p).unwrap();
            drain(&mut gpu, &mut got, offset);
        }
        gpu.finish().unwrap();
        drain(&mut gpu, &mut got, offset);
        assert_eq!(got, want, "recovery trial {trial}, seed {SEED:#x}");
        kernel(&start);
        println!(
            "mutation {}: next IDR restored all 32 matching frames",
            trial + 1
        );
    }
    println!(
        "seed={SEED:#x}; 100 mutations; 3200 matching post-IDR frames; {rejected} rejected packets; zero Xid"
    );
}
