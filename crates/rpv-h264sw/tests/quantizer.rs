use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_h264sw::Decoder;

#[test]
fn quantizer_follows_every_decoded_picture() {
    for threads in [1, 2] {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut decoder = Decoder::new(&info).unwrap();
        decoder.set_threads(threads).unwrap();
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != info.index {
                continue;
            }
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                let quantizer = frame.metadata().quantizer.expect("picture quantizer");
                assert_eq!(quantizer.codec, rpv_core::QuantizerCodec::H264);
                assert!(quantizer.step.is_finite() && quantizer.step > 0.0);
                let map = frame.block_qp().expect("16x16 H.264 block QP map");
                assert_eq!(map.codec, rpv_core::video_metadata::CleanupCodec::H264);
                assert_eq!(map.cols, frame.width.div_ceil(16));
                assert_eq!(map.rows, frame.height.div_ceil(16));
                assert_eq!(map.step_q2.len(), (map.cols * map.rows) as usize);
                assert!(map.step_q2.iter().any(|&s| s > 0));
                count += 1;
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!(
                frame.metadata().quantizer.unwrap().codec,
                rpv_core::QuantizerCodec::H264
            );
            let map = frame.block_qp().expect("drained H.264 block QP map");
            assert_eq!(map.cols, frame.width.div_ceil(16));
            assert_eq!(map.rows, frame.height.div_ceil(16));
            count += 1;
        }
        assert_eq!(count, 48, "all fixture pictures must carry quantizers");
    }
}
