use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder};
use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::Path, process::Command, sync::Arc};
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
#[test]
#[ignore = "generates and decodes a known-good resolution switch; monitor Xid"]
fn sps_resolution_switch_preserves_old_frames_and_uses_new_dimensions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = root.join("test-data/h264.mp4");
    let first = root.join("target/h264-switch-first.h264");
    let second = root.join("target/h264-switch-second.h264");
    for (dest, resize) in [(&first, false), (&second, true)] {
        let mut command = Command::new("nice");
        command
            .args([
                "-n", "10", "ffmpeg", "-nostdin", "-v", "error", "-threads", "4", "-i",
            ])
            .arg(&source)
            .args(["-map", "0:v:0", "-frames:v", "2"]);
        if resize {
            command.args([
                "-vf",
                "scale=352:288",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-profile:v",
                "baseline",
                "-threads",
                "4",
                "-bf",
                "0",
                "-g",
                "2",
            ]);
        } else {
            command.args(["-c:v", "copy", "-bsf:v", "h264_mp4toannexb"]);
        }
        let result = command
            .args(["-f", "h264", "-y"])
            .arg(dest)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let path = root.join("target/h264-switch.h264");
    let mut bytes = std::fs::read(first).unwrap();
    bytes.extend_from_slice(&std::fs::read(second).unwrap());
    std::fs::write(&path, bytes).unwrap();
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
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
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        gpu.send(&pkt).unwrap();
        cpu.send(&pkt).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            if held.is_none() {
                held = Some(f.clone());
            }
            got.push(fingerprint(f.download()));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push(fingerprint(f));
        }
    }
    gpu.finish().unwrap();
    cpu.finish().unwrap();
    while let Some(f) = gpu.receive().unwrap() {
        got.push(fingerprint(f.download()));
    }
    while let Some(f) = cpu.receive().unwrap() {
        want.push(fingerprint(f));
    }
    assert_eq!(got.len(), 4);
    assert_eq!(got, want);
    assert_eq!((got[0].0, got[0].1), (320, 180));
    assert_eq!((got[3].0, got[3].1), (352, 288));
    drop(gpu);
    assert_eq!(fingerprint(held.unwrap().download()), got[0]);
    println!("4 matching frames across 320x180 -> 352x288; old lease preserved");
}
