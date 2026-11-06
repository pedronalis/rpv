use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_hevc::{Event, Parser};
#[test]
fn fixture_outputs_match_software_pts_and_keep_live_reference_slots() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|v| v.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut software = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
    let mut p = Parser::new(&info).unwrap();
    let (mut got, mut want) = (Vec::new(), Vec::new());
    let mut live = [false; 16];
    let mut events = |events: Vec<Event>| {
        for e in events {
            match e {
                Event::Decode(v) => {
                    assert!(v.slot < 16);
                    for &(slot, _) in &v.references {
                        assert!(live[slot as usize]);
                        assert_ne!(slot, v.slot);
                    }
                    assert!(!live[v.slot as usize]);
                    live[v.slot as usize] = true;
                }
                Event::Output { slot, pts } => {
                    assert!(live[slot as usize]);
                    got.push(pts);
                }
                Event::Free { slot } => {
                    assert!(live[slot as usize]);
                    live[slot as usize] = false;
                }
                Event::Params(_) => {}
            }
        }
    };
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        software.send(&pkt).unwrap();
        while let Some(v) = software.receive().unwrap() {
            want.push(v.pts);
        }
        events(p.push(&pkt).unwrap());
    }
    software.finish().unwrap();
    while let Some(v) = software.receive().unwrap() {
        want.push(v.pts);
    }
    events(p.flush());
    assert_eq!(got, want);
    assert_eq!(got.len(), 48);
    assert!(!live.iter().any(|&v| v));
    p.reset();
    assert!(p.flush().is_empty());
}
fn indexed_events(name: &str) -> Vec<Event> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/hevc/fate")
        .join(name);
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut p = Parser::new(&info).unwrap();
    let mut events = Vec::new();
    let mut index = 0;
    while let Some(mut pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        pkt.pts = Some(index);
        index += 1;
        events.extend(p.push(&pkt).unwrap());
    }
    events.extend(p.flush());
    events
}
#[test]
fn non_reference_tid0_pictures_do_not_change_the_poc_wrap_anchor() {
    let events = indexed_events("POC_A_Bossen_3.bit");
    let pocs: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let Event::Decode(p) = e {
                Some(p.header.PicOrderCntVal)
            } else {
                None
            }
        })
        .collect();
    let outputs: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let Event::Output { pts, .. } = e {
                Some(*pts)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(pocs, [0, -7, 8, 16, 1]);
    assert_eq!(outputs, [1, 0, 4, 2, 3]);
}
#[test]
fn eos_keeps_pending_pictures_until_the_next_irap_output_decision() {
    for (name, count) in [
        ("NoOutPrior_A_Qualcomm_1.bit", 40),
        ("RAP_B_Bossen_1.bit", 80),
    ] {
        let events = indexed_events(name);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Output { .. }))
                .count(),
            count,
            "{name}"
        );
    }
}
#[test]
fn pps_can_arrive_before_the_sps_it_will_use() {
    let events = indexed_events("RPS_C_ericsson_5.bit");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Output { .. }))
            .count(),
        40
    );
}
#[test]
fn main_profile_future_extension_keeps_output_order_and_marks_native_fallback() {
    let events = indexed_events("PS_A_VIDYO_3.bit");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Output { .. }))
            .count(),
        25
    );
    let flags: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let Event::Params(p) = e {
                Some(p.pps.unsupported_extension)
            } else {
                None
            }
        })
        .collect();
    assert!(!flags.is_empty());
    assert!(flags.into_iter().all(|v| v));
}

#[test]
fn native_references_only_use_previously_reference_marked_pictures() {
    for name in ["NUT_A_ericsson_4.bit", "NUT_A_ericsson_5.bit"] {
        let mut reference = [false; 16];
        for event in indexed_events(name) {
            match event {
                Event::Decode(p) => {
                    for (slot, _) in &p.references {
                        assert!(
                            reference[*slot as usize],
                            "{name}: POC {} uses non-reference slot {slot}",
                            p.header.PicOrderCntVal
                        );
                    }
                    reference[p.slot as usize] = p.header.flags.IsReference() != 0;
                }
                Event::Free { slot } => reference[slot as usize] = false,
                _ => {}
            }
        }
    }
}
