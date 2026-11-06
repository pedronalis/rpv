mod common;
use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder};
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_h264::{Event, Parser};
use std::path::Path;

fn outputs(events: Vec<Event>, out: &mut Vec<i64>) {
    for event in events {
        if let Event::Output { pts, .. } = event {
            out.push(pts);
        }
    }
}
#[test]
fn packet_timestamps_follow_the_decoded_picture_order() {
    for name in ["h264.mp4", "h264.mkv"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name);
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = Parser::new(&info).unwrap();
        let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
        let (mut got, mut want) = (Vec::new(), Vec::new());
        let mut number = 0;
        while let Some(mut pkt) = demux.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            pkt.pts = Some(number);
            number += 1;
            outputs(parser.push(&pkt).unwrap(), &mut got);
            oracle.send(&pkt).unwrap();
            while let Some(f) = oracle.receive().unwrap() {
                want.push(f.pts);
            }
        }
        outputs(parser.flush(), &mut got);
        oracle.finish().unwrap();
        while let Some(f) = oracle.receive().unwrap() {
            want.push(f.pts);
        }
        assert!(!want.is_empty());
        assert_eq!(got, want, "{name}");
        parser.reset();
        assert!(parser.flush().is_empty());
    }
}

#[test]
fn slices_of_one_picture_can_cross_packet_boundaries() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/h264/fate/FM1_FT_E.264");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let pkt = demux.read_packet().unwrap().unwrap();
    let units = rpv_h264::nal_units(&pkt.data, 0).unwrap();
    assert!(units.iter().filter(|n| n[0] & 31 == 5).count() > 1);
    let mut parser = Parser::new(&info).unwrap();
    let params = parser.initial_params().unwrap();
    assert_eq!((params.sps.width, params.sps.height), (176, 144));
    let mut got = Vec::new();
    for nal in units {
        let mut p = pkt.clone();
        p.data = vec![0, 0, 1];
        p.data.extend_from_slice(nal);
        p.pts = Some(73);
        outputs(parser.push(&p).unwrap(), &mut got);
    }
    outputs(parser.flush(), &mut got);
    assert_eq!(got, [73]);
}

#[test]
#[ignore = "measure the software oracle limitation on four FMO streams"]
fn fmo_software_oracle_measurement() {
    for name in [
        "FM1_BT_B.h264",
        "FM1_FT_E.264",
        "FM2_SVA_B.264",
        "FM2_SVA_C.264",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/conformance/h264/fate")
            .join(name);
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
        let (mut frames, mut errors) = (0, 0);
        while let Some(pkt) = demux.read_packet().unwrap() {
            if oracle.send(&pkt).is_err() {
                errors += 1;
            }
            loop {
                match oracle.receive() {
                    Ok(Some(_)) => frames += 1,
                    Ok(None) => break,
                    Err(_) => {
                        errors += 1;
                        break;
                    }
                }
            }
        }
        let _ = oracle.finish();
        while let Ok(Some(_)) = oracle.receive() {
            frames += 1;
        }
        println!("{name}: {frames} software oracle frames, {errors} errors");
    }
}

#[test]
fn every_conformance_event_preserves_live_slots_and_slice_boundaries() {
    use std::collections::BTreeSet;
    for path in common::h264_paths() {
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = Parser::new(&info).unwrap();
        let mut slots = BTreeSet::new();
        let check = |events: Vec<Event>, slots: &mut BTreeSet<u8>| {
            for event in events {
                match event {
                    Event::Params(p) => p.with_std(|s, p| {
                        assert_eq!(s.seq_parameter_set_id, p.seq_parameter_set_id);
                        assert_ne!(s.level_idc, 2147483647);
                    }),
                    Event::Decode(p) => {
                        assert!(p.slot < 17, "{}", path.display());
                        if p.header.flags.field_pic_flag() != 0 && slots.contains(&p.slot) {
                            assert_eq!(
                                p.header.flags.complementary_field_pair(),
                                1,
                                "{}",
                                path.display()
                            );
                        }
                        assert!(p.references.len() <= 16, "{}", path.display());
                        for (slot, _) in p.references {
                            assert!(
                                slots.contains(&slot),
                                "{}: reference {slot} before decode",
                                path.display()
                            );
                        }
                        if !p.missing {
                            assert!(!p.offsets.is_empty());
                            for offset in p.offsets {
                                assert_eq!(
                                    p.bitstream.get(offset as usize..offset as usize + 3),
                                    Some(&[0, 0, 1][..])
                                );
                            }
                        }
                        slots.insert(p.slot);
                    }
                    Event::Output { slot, .. } => assert!(slots.contains(&slot)),
                    Event::Free { slot } => assert!(
                        slots.remove(&slot),
                        "{}: freeing absent slot {slot}",
                        path.display()
                    ),
                }
            }
        };
        while let Some(pkt) = demux.read_packet().unwrap() {
            check(parser.push(&pkt).unwrap(), &mut slots);
        }
        check(parser.flush(), &mut slots);
        assert!(slots.is_empty());
    }
}

#[test]
fn a_rejected_packet_does_not_change_parameter_or_reference_state() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let (mut clean, mut interrupted) = (Parser::new(&info).unwrap(), Parser::new(&info).unwrap());
    let (mut want, mut got) = (Vec::new(), Vec::new());
    let mut number = 0;
    while let Some(mut pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        pkt.pts = Some(number);
        number += 1;
        outputs(clean.push(&pkt).unwrap(), &mut want);
        let mut invalid = pkt.clone();
        invalid.data = vec![0, 0, 0, 8, 0x67];
        assert!(interrupted.push(&invalid).is_err());
        outputs(interrupted.push(&pkt).unwrap(), &mut got);
    }
    outputs(clean.flush(), &mut want);
    outputs(interrupted.flush(), &mut got);
    assert_eq!(got, want);
    assert_eq!(got.len(), 48);
}

#[test]
fn progressive_references_are_frames_rather_than_complementary_fields() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = Parser::new(&info).unwrap();
    let mut refs = 0;
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for event in parser.push(&pkt).unwrap() {
            if let Event::Decode(p) = event {
                for (_, r) in p.references {
                    refs += 1;
                    assert_eq!(r.flags.top_field_flag(), 0);
                    assert_eq!(r.flags.bottom_field_flag(), 0);
                }
            }
        }
    }
    assert!(refs > 0);
}

#[test]
fn idr_slices_cannot_be_nonreference_pictures() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut pkt = loop {
        let pkt = demux.read_packet().unwrap().unwrap();
        if pkt.stream == info.index {
            break pkt;
        }
    };
    let mut saw_idr = false;
    let mut data = Vec::new();
    for nal in rpv_h264::nal_units(&pkt.data, 4).unwrap() {
        let mut nal = nal.to_vec();
        if nal[0] & 31 == 5 {
            nal[0] &= !0x60;
            saw_idr = true;
        }
        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        data.extend_from_slice(&nal);
    }
    assert!(saw_idr);
    pkt.data = data;
    assert!(Parser::new(&info).unwrap().push(&pkt).is_err());
}
