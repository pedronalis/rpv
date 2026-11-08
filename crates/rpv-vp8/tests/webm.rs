mod common;
use rpv_core::{Codec, Demuxer, StreamKind, VideoDecoder};
use rpv_vp8::Decoder;

#[test]
#[ignore = "needs target/vp8-720p.webm and ffmpeg"]
fn webm_framemd5() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/vp8-720p.webm");
    assert!(
        path.is_file(),
        "missing target/vp8-720p.webm; see docs/testing-external-corpora.md"
    );
    let want = common::oracle(&path);
    let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    assert_eq!(info.codec, Codec::Vp8);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        dec.send(&pkt).unwrap();
        while let Some(frame) = VideoDecoder::receive(&mut dec).unwrap() {
            got.push(common::hex(&common::md5(&common::pack(&frame))));
        }
    }
    assert_eq!(got.len(), want.len());
    for (i, (a, b)) in got.iter().zip(&want).enumerate() {
        assert_eq!(a, b, "quadro {i}");
    }
    println!("{} quadros iguais ao framemd5", got.len());
}
