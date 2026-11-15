use rpv_av1sw::Decoder;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
#[test]
fn bitstream_grain_is_marked_on_decoded_av1_pictures() {
    for depth in [8, 10] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../test-data/conformance/av1/libaom/av1-1-b{depth}-23-film_grain-50.ivf"
        ));
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut decoder = Decoder::new(&info).unwrap();
        decoder.set_threads(1);
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != info.index {
                continue;
            }
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                assert!(
                    frame.metadata().stream_grain,
                    "depth={depth} picture {count}"
                );
                count += 1;
            }
        }
        decoder.drain().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert!(frame.metadata().stream_grain);
            count += 1;
        }
        assert_eq!(count, 10, "real AV1 film-grain fixture");
    }
}
