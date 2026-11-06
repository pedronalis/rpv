use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder};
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
#[ignore = "submits known-good PAFF/MBAFF vectors; monitor Xid before and after"]
fn h264_paff_mbaff_and_frame_field_switching_match_software() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for name in [
        "camp_mot_fld0_full.26l",
        "camp_mot_mbaff0_full.26l",
        "camp_mot_picaff0_full.26l",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/conformance/h264/fate")
            .join(name);
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut gpu = VkDecoder::new(&ctx, &info).unwrap();
        let mut cpu = BridgeVideoDecoder::new(&info).unwrap();
        let (mut got, mut want) = (Vec::new(), Vec::new());
        while let Some(pkt) = demux.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            gpu.send(&pkt).unwrap();
            cpu.send(&pkt).unwrap();
            while let Some(f) = gpu.receive().unwrap() {
                got.push(hash(f.download()));
            }
            while let Some(f) = cpu.receive().unwrap() {
                want.push(hash(f));
            }
        }
        gpu.finish().unwrap();
        cpu.finish().unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            got.push(hash(f.download()));
        }
        while let Some(f) = cpu.receive().unwrap() {
            want.push(hash(f));
        }
        assert!(!want.is_empty());
        assert_eq!(got, want, "{name}");
        println!("{name}: {} matching woven frames", got.len());
    }
}
