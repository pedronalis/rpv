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
#[ignore = "submits known-good H.264 pictures to Vulkan Video; monitor Xid before and after"]
fn h264_gpu_matches_the_software_oracle() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for name in ["h264.mp4", "h264.mkv"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name);
        let mut demux: Box<dyn Demuxer> = if name.ends_with("mp4") {
            Box::new(rpv_mp4::Mp4Demuxer::open(&path).unwrap())
        } else {
            Box::new(rpv_mkv::MkvDemuxer::open(&path).unwrap())
        };
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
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
                assert_eq!((f.width, f.height), (320, 180));
                if held.is_none() {
                    held = Some(f.clone());
                }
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
        assert_eq!(got, want, "{name}");
        gpu.flush();
        assert!(gpu.receive().unwrap().is_none());
        drop(gpu);
        let held = held.unwrap();
        assert_eq!(
            hash(held.download()),
            got[0].1,
            "a frame lease must survive flush and decoder destruction"
        );
        println!("{name}: {} matching GPU frames", got.len());
    }
}
