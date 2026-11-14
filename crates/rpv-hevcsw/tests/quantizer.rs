use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_hevcsw::Decoder;

#[test]
fn quantizer_follows_every_decoded_picture() {
    for threads in [1, 2] {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut decoder = Decoder::with_threads(&info, threads).unwrap();
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != info.index {
                continue;
            }
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                let quantizer = frame.metadata().quantizer.expect("picture quantizer");
                assert_eq!(quantizer.codec, rpv_core::QuantizerCodec::Hevc);
                assert!(quantizer.step.is_finite() && quantizer.step > 0.0);
                count += 1;
            }
        }
        decoder.drain().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!(
                frame.metadata().quantizer.unwrap().codec,
                rpv_core::QuantizerCodec::Hevc
            );
            count += 1;
        }
        assert_eq!(count, 48, "all fixture pictures must carry quantizers");
    }
}
