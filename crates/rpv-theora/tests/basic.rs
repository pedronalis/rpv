mod support;
use rpv_core::{Demuxer, VideoDecoder};

fn input() -> (rpv_core::StreamInfo, Vec<rpv_core::Packet>) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ogv");
    let mut demux = rpv_ogg::OggDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == rpv_core::StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream == info.index {
            packets.push(pkt);
        }
    }
    (info, packets)
}

#[test]
fn flush_discards_pending_output_and_references() {
    let (info, packets) = input();
    let mut decoder = rpv_theora::Decoder::new(&info.extradata).unwrap();
    decoder.send(&packets[0]).unwrap();
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
    let inter = packets
        .iter()
        .find(|p| p.data.first().is_some_and(|b| b & 0x40 != 0))
        .expect("interframe fixture");
    assert!(decoder.send(inter).is_err());
    decoder.send(&packets[0]).unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().width, 64);
}

#[test]
fn invalid_repeated_header_cannot_corrupt_existing_geometry() {
    let (info, packets) = input();
    let mut decoder = rpv_theora::Decoder::new(&info.extradata).unwrap();
    decoder.send(&packets[0]).unwrap();
    decoder.receive().unwrap();
    let at = info
        .extradata
        .windows(7)
        .position(|w| w == b"\x80theora")
        .unwrap();
    let mut header = info.extradata[at..at + 42].to_vec();
    header[10..12].copy_from_slice(&256u16.to_be_bytes());
    assert!(decoder.send_packet(&header, 123).is_err());
    assert_eq!((decoder.width, decoder.height), (64, 48));
    decoder.send(&packets[0]).unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().width, 64);
}

#[test]
fn generated_theora_matches_pinned_oracle() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ogv");
    let (frames, error) = support::decode_ogg(&path);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        support::hashes(&frames),
        [
            "3f77c71b3370f055408535e48eadce7b",
            "3f77c71b3370f055408535e48eadce7b",
            "4dab544d45a80a256f9ff034f1d486b5",
        ]
    );
}
