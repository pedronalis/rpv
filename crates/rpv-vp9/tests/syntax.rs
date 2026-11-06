#[test]
fn superframe_index_preserves_frame_bytes_and_rejects_size_overflow() {
    let bytes = [0x82, 0x12, 0x34, 0x86, 0x56, 0xc1, 3, 2, 0xc1];
    assert_eq!(
        rpv_vp9::superframes(&bytes).unwrap(),
        vec![&bytes[..3], &bytes[3..5]]
    );
    let bad = [0x82, 0x12, 0x34, 0x86, 0x56, 0xc1, 3, 99, 0xc1];
    assert!(rpv_vp9::superframes(&bad).is_err());
    assert_eq!(
        rpv_vp9::superframes(&[0x82, 0x12]).unwrap(),
        vec![&[0x82, 0x12][..]]
    );
    assert!(rpv_vp9::superframes(&[]).is_err());
}
#[test]
fn fixture_outputs_have_the_same_timestamps_as_the_software_decoder() {
    use rpv_core::{Demuxer, StreamKind, VideoDecoder};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join("test-data/mp4-vp9.mp4")).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut p = rpv_vp9::Parser::new(&info).unwrap();
    let mut cpu = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for e in p.push(&pkt).unwrap() {
            if let rpv_vp9::Event::Output { pts, .. } = e {
                got.push(pts);
            }
        }
        cpu.send(&pkt).unwrap();
        while let Some(f) = cpu.receive().unwrap() {
            want.push(f.pts);
        }
    }
    for e in p.flush() {
        if let rpv_vp9::Event::Output { pts, .. } = e {
            got.push(pts);
        }
    }
    cpu.finish().unwrap();
    while let Some(f) = cpu.receive().unwrap() {
        want.push(f.pts);
    }
    assert_eq!(got, want);
    assert_eq!(got.len(), 48);
    p.reset();
    assert!(p.flush().is_empty());
}

#[test]
fn headers_bound_tiles_and_only_read_live_physical_references() {
    use rpv_core::{Demuxer, StreamKind};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join("test-data/mp4-vp9.mp4")).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_vp9::Parser::new(&info).unwrap();
    let mut live = [false; 16];
    let mut n = 0;
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for e in parser.push(&pkt).unwrap() {
            match e {
                rpv_vp9::Event::Decode(p) => {
                    assert!(!live[p.slot as usize]);
                    assert_eq!((p.header.width, p.header.height), (320, 180));
                    assert_eq!(p.header.color.BitDepth, 8);
                    assert!(p.header.header_bytes > 0);
                    for &slot in &p.references {
                        assert!(live[slot as usize]);
                        assert_ne!(slot, p.slot);
                    }
                    for (&at, &size) in p.offsets.iter().zip(&p.sizes) {
                        assert!(size > 0);
                        assert!(at >= p.tiles_offset);
                        assert!(at as usize + size as usize <= p.bitstream.len());
                    }
                    live[p.slot as usize] = true;
                    n += 1;
                }
                rpv_vp9::Event::Free { slot } => {
                    assert!(live[slot as usize]);
                    live[slot as usize] = false;
                }
                rpv_vp9::Event::Output { slot, .. } => assert!(live[slot as usize]),
                _ => {}
            }
        }
    }
    for e in parser.flush() {
        if let rpv_vp9::Event::Free { slot } = e {
            live[slot as usize] = false;
        }
    }
    assert!(n >= 48);
    assert!(!live.iter().any(|&v| v));
    fn send_sync<T: Send + Sync>() {}
    send_sync::<rpv_vp9::header::Header>();
}

#[test]
fn a_rejected_late_superframe_member_cannot_change_live_reference_state() {
    use rpv_core::{Demuxer, StreamKind};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join("test-data/mp4-vp9.mp4")).unwrap();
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
    let mut parser = rpv_vp9::Parser::new(&info).unwrap();
    let mut got = Vec::new();
    let mut untouched = rpv_vp9::Parser::new(&info).unwrap();
    for (i, p) in packets.iter().enumerate() {
        if i == 12 {
            let mut bad = packets[0].clone();
            let len = bad.data.len();
            assert!(len < 65536);
            bad.data
                .extend_from_slice(&[0, 0xc9, len as u8, (len >> 8) as u8, 1, 0, 0xc9]);
            assert!(parser.push(&bad).is_err());
        }
        let want = untouched.push(p).unwrap();
        let events = parser.push(p).unwrap();
        assert_eq!(
            format!("{events:?}"),
            format!("{want:?}"),
            "reference state changed after rejection at packet {i}"
        );
        for e in events {
            if let rpv_vp9::Event::Output { pts, .. } = e {
                got.push(pts);
            }
        }
    }
    assert_eq!(
        got,
        packets.iter().map(|p| p.pts.unwrap()).collect::<Vec<_>>()
    );
}

#[test]
fn superframe_padding_before_the_index_is_ignored() {
    let bytes = [0x82, 0x12, 0x34, 0, 0, 0xc0, 3, 0xc0];
    assert_eq!(rpv_vp9::superframes(&bytes).unwrap(), vec![&bytes[..3]]);
}

#[test]
fn spatial_scalability_is_identified_before_the_first_temporal_unit_reaches_a_device() {
    use rpv_core::{Demuxer, StreamKind};
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/vp9/libvpx/vp90-2-22-svc_1280x720_3.ivf");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_vp9::Parser::new(&info).unwrap();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream != info.index {
            continue;
        }
        let events = parser.push(&p).unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e,rpv_vp9::Event::Params(p) if p.spatial_scalable))
        );
        return;
    }
    panic!("no packet");
}
