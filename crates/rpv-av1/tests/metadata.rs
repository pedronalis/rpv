use rpv_core::{Demuxer, StreamKind};
#[test]
fn static_hdr_is_snapshotted_before_reorder_and_survives_reset() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut demux = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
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
        let mut metadata = vec![0x2a, 6, 1, (n >> 8) as u8, n as u8, 0, 0, 128];
        metadata.extend_from_slice(&pkt.data);
        pkt.data = metadata;
        for event in parser.push(&pkt).unwrap() {
            if let rpv_av1::Event::Decode(p) = event
                && !p.missing
            {
                pictures.push(p);
            }
        }
    }
    for event in parser.flush() {
        if let rpv_av1::Event::Decode(p) = event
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
        if let rpv_av1::Event::Decode(p) = event {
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
fn show_existing_has_new_hdr_without_changing_the_decoded_reference() {
    use rpv_av1::Event;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    let mut chosen = None;
    while let Some(mut pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        pkt.data = [vec![0x2a, 6, 1, 3, 232, 0, 0, 128], pkt.data].concat();
        for event in parser.push(&pkt).unwrap() {
            if let Event::Decode(p) = event
                && p.header.showable
                && p.header.data.refresh_frame_flags != 0
            {
                chosen = Some(p);
            }
        }
        if chosen.is_some() {
            break;
        }
    }
    let original = chosen.expect("showable reference");
    let index = original.header.data.refresh_frame_flags.trailing_zeros() as u8;
    let mut pkt = rpv_core::Packet {
        stream: info.index,
        pts: Some(999),
        dts: None,
        duration: None,
        keyframe: false,
        data: vec![
            0x12,
            0,
            0x2a,
            6,
            1,
            7,
            208,
            0,
            0,
            128,
            0x1a,
            1,
            0x88 | (index << 4),
            0x12,
            0,
        ],
    };
    let events = parser.push(&pkt).unwrap();
    let mut outputs = 0;
    for event in events {
        if let Event::Output { pts: 999, hdr, .. } = event {
            assert_eq!(hdr.light.unwrap().max_cll, Some(2000));
            outputs += 1;
        }
    }
    assert_eq!(outputs, 1);
    assert_eq!(original.hdr.light.unwrap().max_cll, Some(1000));
    // Later metadata must not retroactively change the presentation already selected.
    pkt.pts = Some(1000);
    pkt.data = vec![
        0x1a,
        1,
        0x88 | (index << 4),
        0x2a,
        6,
        1,
        11,
        184,
        0,
        0,
        128,
        0x12,
        0,
    ];
    let events = parser.push(&pkt).unwrap();
    assert!(events.iter().any(
        |e| matches!(e,Event::Output{pts:1000,hdr,..} if hdr.light.unwrap().max_cll==Some(2000))
    ));
}

#[test]
fn reset_restores_hdr_from_initial_configuration() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
    let mut info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let pkt = loop {
        let p = d.read_packet().unwrap().unwrap();
        if p.stream == info.index {
            break p;
        }
    };
    info.extradata.extend([0x2a, 6, 1, 3, 9, 0, 0, 128]);
    let update = vec![0x2a, 6, 1, 3, 231, 0, 0, 128];
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    parser.push(&pkt).unwrap();
    let mut changed = pkt.clone();
    changed.data = update;
    parser.push(&changed).unwrap();
    parser.reset();
    let mut events = parser.push(&pkt).unwrap();
    events.extend(parser.flush());
    let mut n = 0;
    for e in events {
        if let rpv_av1::Event::Decode(p) = e {
            assert_eq!(p.hdr.light.unwrap().max_cll, Some(777));
            n += 1;
        }
    }
    assert_eq!(n, 1);
}
