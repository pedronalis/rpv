use rpv_core::{Demuxer, StreamKind};
#[test]
fn static_hdr_is_snapshotted_before_reorder_and_survives_reset() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let mut demux = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_h264::Parser::new(&info).unwrap();
    let mut pictures = vec![];
    let mut n = 0u16;
    let mut clean = None;
    while let Some(mut pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        if clean.is_none() {
            clean = Some(pkt.clone());
        }
        n += 1;
        pkt.pts = Some(i64::from(n));
        pkt.dts = Some(i64::from(n));
        let mut metadata = {
            let nal = vec![6, 144, 4, (n >> 8) as u8, n as u8, 0, 0, 128];
            let mut v = vec![];
            if info.extradata.first() == Some(&1) {
                let len = (info.extradata[4] & 3) as usize + 1;
                v.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - len..]);
            } else {
                v.extend_from_slice(&[0, 0, 1]);
            }
            v.extend(nal);
            v
        };
        metadata.extend_from_slice(&pkt.data);
        pkt.data = metadata;
        for event in parser.push(&pkt).unwrap() {
            if let rpv_h264::Event::Decode(p) = event
                && !p.missing
            {
                pictures.push(p);
            }
        }
    }
    for event in parser.flush() {
        if let rpv_h264::Event::Decode(p) = event
            && !p.missing
        {
            pictures.push(p);
        }
    }
    parser.reset();
    let mut replay = parser.push(&clean.unwrap()).unwrap();
    replay.extend(parser.flush());
    let mut replayed = 0;
    for event in replay {
        if let rpv_h264::Event::Decode(p) = event {
            replayed += 1;
            assert_eq!(
                p.hdr,
                Default::default(),
                "seek must not inherit future HDR"
            );
        }
    }
    assert!(replayed > 0, "reset test must decode a picture");
    assert_eq!(pictures.len(), 48);
    for p in pictures {
        assert_eq!(
            p.hdr.light.expect("per picture HDR").max_cll,
            Some(p.pts as u16)
        );
        assert_eq!(p.hdr.light.unwrap().max_fall, Some(0));
    }
}

#[test]
fn reset_restores_hdr_from_initial_configuration() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let mut d = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
    let mut info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut pkt = loop {
        let p = d.read_packet().unwrap().unwrap();
        if p.stream == info.index {
            break p;
        }
    };
    let length = (info.extradata[4] & 3) as usize + 1;
    let original = info.extradata.clone();
    let mut at = 6usize;
    let mut extra = vec![0, 0, 1, 6, 144, 4, 3, 9, 0, 0, 128];
    let mut group = original[5] & 31;
    for _ in 0..2 {
        for _ in 0..group {
            let size = u16::from_be_bytes([original[at], original[at + 1]]) as usize;
            at += 2;
            extra.extend([0, 0, 1]);
            extra.extend_from_slice(&original[at..at + size]);
            at += size;
        }
        if at < original.len() {
            group = original[at];
            at += 1;
        }
    }
    info.extradata = extra;
    pkt.data = rpv_core::bits::nal_units(&pkt.data, length)
        .unwrap()
        .into_iter()
        .flat_map(|n| [&[0, 0, 1][..], n].concat())
        .collect();
    let update = vec![0, 0, 1, 6, 144, 4, 3, 231, 0, 0, 128];
    let mut parser = rpv_h264::Parser::new(&info).unwrap();
    parser.push(&pkt).unwrap();
    let mut changed = pkt.clone();
    changed.data = update;
    parser.push(&changed).unwrap();
    parser.reset();
    let mut events = parser.push(&pkt).unwrap();
    events.extend(parser.flush());
    let mut n = 0;
    for e in events {
        if let rpv_h264::Event::Decode(p) = e {
            assert_eq!(p.hdr.light.unwrap().max_cll, Some(777));
            n += 1;
        }
    }
    assert_eq!(n, 1);
}
