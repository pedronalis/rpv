//! Picture metadata attachment shared with the CPU-only session tests.
use rpv_core::VideoMetadata;

pub(crate) fn h264(
    mut metadata: VideoMetadata,
    params: &rpv_h264::Params,
    picture: &rpv_h264::Picture,
) -> VideoMetadata {
    metadata.quantizer = picture.quantizer(&params.pps);
    metadata
}
pub(crate) fn hevc(
    mut metadata: VideoMetadata,
    params: &rpv_hevc::Params,
    picture: &rpv_hevc::Picture,
) -> VideoMetadata {
    metadata.quantizer = picture.quantizer(&params.sps, &params.pps);
    metadata
}
pub(crate) fn av1(
    mut metadata: VideoMetadata,
    params: &rpv_av1::Params,
    picture: &rpv_av1::Picture,
) -> VideoMetadata {
    metadata.quantizer = picture.header.quantizer(params.depth);
    metadata.stream_grain = picture.header.data.flags.apply_grain() != 0;
    metadata
}
pub(crate) fn vp9(mut metadata: VideoMetadata, picture: &rpv_vp9::Picture) -> VideoMetadata {
    metadata.quantizer = picture.header.quantizer();
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{Demuxer, QuantizerCodec, StreamKind};

    #[test]
    fn av1_bitstream_grain_is_carried_by_gpu_picture_metadata() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/conformance/av1/libaom/av1-1-b8-23-film_grain-50.ivf");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_av1::Parser::new(&info).unwrap();
        let mut params = parser.initial_params();
        let mut count = 0;
        let mut slots = [None; 8];
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != info.index {
                continue;
            }
            for event in parser.push(&packet).unwrap() {
                match event {
                    rpv_av1::Event::Params(p) => params = Some(p),
                    rpv_av1::Event::Decode(p) if !p.missing => {
                        let metadata = av1(
                            VideoMetadata::legacy(
                                rpv_core::ColorInfo {
                                    matrix: 1,
                                    primaries: 1,
                                    transfer: 1,
                                    full_range: false,
                                },
                                8,
                            ),
                            params.as_ref().unwrap(),
                            &p,
                        );
                        assert_eq!(
                            metadata.stream_grain,
                            p.header.data.flags.apply_grain() != 0
                        );
                        slots[p.slot as usize] = Some(metadata.stream_grain);
                    }
                    rpv_av1::Event::Output { slot, .. } => {
                        assert_eq!(slots[slot as usize], Some(true), "displayed AV1 grain");
                        count += 1;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(count, 10);
    }
    macro_rules! session_test {
        ($name:ident, $parser:path, $event:path, $codec:ident, $file:literal, $attach:expr) => {
            #[test]
            fn $name() {
                use $event as E;
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(concat!("../../test-data/", $file));
                let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
                let info = demux
                    .streams()
                    .iter()
                    .find(|s| s.kind == StreamKind::Video)
                    .unwrap()
                    .clone();
                let mut parser = <$parser>::new(&info).unwrap();
                let mut params = parser.initial_params();
                let mut count = 0;
                loop {
                    let packet = demux.read_packet().unwrap();
                    if let Some(p) = &packet
                        && p.stream != info.index
                    {
                        continue;
                    }
                    let events = if let Some(p) = &packet {
                        parser.push(p).unwrap()
                    } else {
                        parser.flush()
                    };
                    for event in events {
                        match event {
                            E::Params(p) => params = Some(p),
                            E::Decode(p) if !p.missing => {
                                let blank = VideoMetadata::legacy(
                                    rpv_core::ColorInfo {
                                        matrix: 1,
                                        primaries: 1,
                                        transfer: 1,
                                        full_range: false,
                                    },
                                    8,
                                );
                                assert!(blank.quantizer.is_none());
                                let metadata = $attach(blank, params.as_ref().unwrap(), &p);
                                let q = metadata.quantizer.expect("GPU session picture metadata");
                                assert_eq!(q.codec, QuantizerCodec::$codec);
                                assert!(q.step > 0.0 && q.step.is_finite());
                                count += 1;
                            }
                            _ => {}
                        }
                    }
                    if packet.is_none() {
                        break;
                    }
                }
                assert!(count >= 48);
            }
        };
    }
    session_test!(
        h264_gpu_picture_quantizer,
        rpv_h264::Parser,
        rpv_h264::Event,
        H264,
        "h264.mp4",
        h264
    );
    session_test!(
        hevc_gpu_picture_quantizer,
        rpv_hevc::Parser,
        rpv_hevc::Event,
        Hevc,
        "hevc.mkv",
        hevc
    );
    session_test!(
        av1_gpu_picture_quantizer,
        rpv_av1::Parser,
        rpv_av1::Event,
        Av1,
        "av1.mkv",
        av1
    );
    session_test!(
        vp9_gpu_picture_quantizer,
        rpv_vp9::Parser,
        rpv_vp9::Event,
        Vp9,
        "mp4-vp9.mp4",
        |m, _a: &rpv_vp9::Params, p| vp9(m, p)
    );
}
