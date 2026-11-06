use rpv_core::{Demuxer, StreamKind};
#[test]
fn obu_lengths_extensions_and_payloads_preserve_original_bytes() {
    let bytes = [0x12, 0, 0x2e, 0x48, 1, 0xff, 0x0a, 1, 0x80];
    let obus = rpv_av1::obu::parse(&bytes).unwrap();
    assert_eq!(obus.len(), 3);
    assert_eq!((obus[0].kind, obus[0].payload.len()), (2, 0));
    assert_eq!((obus[1].kind, obus[1].temporal, obus[1].spatial), (5, 2, 1));
    assert_eq!(obus[1].payload, &[0xff]);
    assert_eq!(obus[1].bytes, &bytes[2..6]);
    assert_eq!(
        (obus[2].kind, obus[2].offset, obus[2].header_size),
        (1, 6, 2)
    );
    for bad in [&[0x92, 0][..], &[0x0a, 0x80][..], &[0x0a, 2, 0][..]] {
        assert!(rpv_av1::obu::parse(bad).is_err(), "{bad:?}");
    }
}
#[test]
fn sequence_fixture_preserves_profile_depth_and_maximum_geometry() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap();
    let bytes = if info.extradata.first() == Some(&0x81) {
        &info.extradata[4..]
    } else {
        &info.extradata
    };
    let obus = rpv_av1::obu::parse(bytes).unwrap();
    let seq = obus.iter().find(|o| o.kind == 1).unwrap();
    let s = rpv_av1::sequence::parse(seq.payload).unwrap();
    assert_eq!((s.profile, s.depth, s.width, s.height), (0, 8, 320, 180));
    for cut in 0..seq.payload.len() {
        assert!(
            rpv_av1::sequence::parse(&seq.payload[..cut]).is_err(),
            "accepted prefix {cut}"
        );
    }
}

#[test]
fn all_public_sequences_are_owned_complete_and_safe_to_send() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<rpv_av1::sequence::Sequence>();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
    let mut count = 0;
    let mut failures = Vec::new();
    for name in manifest
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
        .filter(|p| p.starts_with("test-data/conformance/av1/") && !p.ends_with("/md5sum"))
    {
        let result = (|| -> rpv_core::Result<()> {
            let mut d = rpv_bridge::BridgeDemuxer::open(&root.join(name))?;
            let info = d
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap()
                .clone();
            let mut found = false;
            while let Some(pkt) = d.read_packet()? {
                if pkt.stream != info.index {
                    continue;
                }
                for o in rpv_av1::obu::parse(&pkt.data)? {
                    if o.kind == 1 {
                        let seq = rpv_av1::sequence::parse(o.payload)?;
                        assert!(seq.width > 0 && seq.height > 0);
                        found = true;
                    }
                }
            }
            if !found {
                return Err(rpv_core::Error::Invalid(
                    "no sequence OBU in public vector".into(),
                ));
            }
            Ok(())
        })();
        count += 1;
        if let Err(e) = result {
            failures.push(format!("{name}: {e}"));
        }
    }
    assert!(count > 200);
    println!("{count} AV1 vectors, {} sequence failures", failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn frame_header_reads_the_fixture_keyframe_and_show_existing_without_tile_decode() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let extra = if info.extradata.first() == Some(&0x81) {
        &info.extradata[4..]
    } else {
        &info.extradata
    };
    let obus = rpv_av1::obu::parse(extra).unwrap();
    let seq = rpv_av1::sequence::parse(obus.iter().find(|o| o.kind == 1).unwrap().payload).unwrap();
    let mut refs = std::array::from_fn(|_| None);
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for o in rpv_av1::obu::parse(&pkt.data).unwrap() {
            if o.kind != 6 {
                continue;
            }
            let mut h =
                rpv_av1::header::parse(o.payload, &seq, &mut refs, o.temporal, o.spatial).unwrap();
            assert_eq!(
                (h.data.frame_type, h.width, h.height, h.upscaled),
                (0, 320, 180, 320)
            );
            assert!(h.show);
            assert_eq!(
                (h.data.primary_ref_frame, h.data.refresh_frame_flags),
                (7, 255)
            );
            assert!(h.header_bits > 0 && h.header_bits < o.payload.len() * 8);
            for cut in 0..h.header_bits.div_ceil(8) {
                let mut empty = std::array::from_fn(|_| None);
                assert!(
                    rpv_av1::header::parse(
                        &o.payload[..cut],
                        &seq,
                        &mut empty,
                        o.temporal,
                        o.spatial
                    )
                    .is_err(),
                    "accepted truncated frame header at {cut}"
                );
            }
            assert_eq!((h.tiles.data.TileCols, h.tiles.data.TileRows), (1, 1));
            h.show = false;
            h.showable = true;
            refs[0] = Some(rpv_av1::header::Reference {
                slot: 3,
                header: std::sync::Arc::new(h),
                valid: true,
            });
            let shown = rpv_av1::header::parse(&[0x88], &seq, &mut refs, 0, 0).unwrap();
            assert_eq!(
                (
                    shown.show_existing,
                    shown.data.refresh_frame_flags,
                    shown.width
                ),
                (Some(0), 255, 320)
            );
            assert!(shown.show);
            return;
        }
    }
    panic!("no AV1 frame OBU");
}

#[test]
fn skip_mode_selects_the_first_reference_name_when_order_hints_tie() {
    use rpv_core::{Demuxer, StreamKind};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut d = rpv_bridge::BridgeDemuxer::open(&root.join("test-data/av1.mkv")).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for event in parser.push(&pkt).unwrap() {
            if let rpv_av1::Event::Decode(p) = event
                && p.header.data.OrderHint == 8
            {
                assert_eq!(p.header.data.SkipModeFrame, [1, 5]);
                return;
            }
        }
    }
    panic!("fixture lacks bidirectional frame 8");
}

#[test]
fn obu_reserved_bits_are_ignored_but_the_forbidden_bit_is_rejected() {
    for header in [0x7a, 0x7b] {
        for extension in 0..8 {
            let bytes = [header | 4, 0x48 | extension, 1, 0xff];
            let o = rpv_av1::obu::parse(&bytes).unwrap();
            assert_eq!(
                (o[0].kind, o[0].temporal, o[0].spatial, o[0].payload),
                (15, 2, 1, &[0xff][..])
            );
            let bytes = [header | 0x80, 1, 0xff];
            assert!(rpv_av1::obu::parse(&bytes).is_err());
        }
    }
}
