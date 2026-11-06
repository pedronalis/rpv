use rpv_core::{Demuxer, StreamKind, VideoDecoder};
#[test]
fn fixture_outputs_match_software_and_only_read_live_reference_slots() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    let mut cpu = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    let mut live = [false; 16];
    let mut decodes = 0;
    let mut events = |events: Vec<rpv_av1::Event>| {
        for e in events {
            match e {
                rpv_av1::Event::Decode(p) => {
                    assert!(!live[p.slot as usize]);
                    for (slot, _) in p.references {
                        assert!(live[slot as usize]);
                        assert_ne!(slot, p.slot);
                    }
                    live[p.slot as usize] = true;
                    decodes += 1;
                }
                rpv_av1::Event::Output { slot, pts } => {
                    assert!(live[slot as usize]);
                    got.push(pts);
                }
                rpv_av1::Event::Free { slot } => {
                    assert!(live[slot as usize]);
                    live[slot as usize] = false;
                }
                _ => {}
            }
        }
    };
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        events(parser.push(&pkt).unwrap());
        cpu.send(&pkt).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            want.push(f.pts);
        }
    }
    events(parser.flush());
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        want.push(f.pts);
    }
    assert_eq!(got, want);
    assert_eq!(got.len(), 48);
    assert!(decodes >= 48);
    assert!(!live.iter().any(|&v| v));
    parser.reset();
    assert!(parser.flush().is_empty());
}

#[test]
fn svc_decodes_both_layers_but_presents_only_the_highest_spatial_layer() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/av1/fate/av1-1-b8-22-svc-L2T1.ivf");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    let mut spatial = [None; 16];
    let (mut outputs, mut decoded) = (0, 0);
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for e in parser.push(&pkt).unwrap() {
            match e {
                rpv_av1::Event::Decode(p) => {
                    spatial[p.slot as usize] = Some(p.header.spatial);
                    decoded += 1;
                }
                rpv_av1::Event::Output { slot, .. } => {
                    assert_eq!(spatial[slot as usize], Some(1));
                    outputs += 1;
                }
                rpv_av1::Event::Free { slot } => spatial[slot as usize] = None,
                _ => {}
            }
        }
    }
    assert_eq!((decoded, outputs), (16, 8));
}

#[test]
fn a_late_header_rejection_cannot_change_the_live_reference_state() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream == info.index {
            packets.push(pkt);
        }
    }
    assert_eq!(packets.len(), 48);
    let want: Vec<_> = packets.iter().map(|p| p.pts.unwrap()).collect();
    assert_eq!(&want[..3], &[0, 42, 83]);
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    let mut got = Vec::new();
    for (index, pkt) in packets.iter().enumerate() {
        if index == 12 {
            let mut bad = packets[0].clone();
            bad.data.extend_from_slice(&[0x1a, 1, 0]);
            assert!(matches!(
                parser.push(&bad),
                Err(rpv_core::Error::Invalid(_))
            ));
        }
        for e in parser.push(pkt).unwrap() {
            if let rpv_av1::Event::Output { pts, .. } = e {
                got.push(pts);
            }
        }
    }
    for e in parser.flush() {
        if let rpv_av1::Event::Output { pts, .. } = e {
            got.push(pts);
        }
    }
    assert_eq!(got, want);
}
