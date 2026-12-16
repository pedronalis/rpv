//! Packet-boundary recovery on a self-contained, actual Hi10p CABAC stream.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Error, Packet, StreamInfo, StreamKind, VideoDecoder};
use rpv_h264sw::Decoder;

fn input() -> (StreamInfo, Vec<Packet>) {
    input_file("hi10-weighted-fade.h264")
}

fn input_file(name: &str) -> (StreamInfo, Vec<Packet>) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(mut packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            packet.pts = Some(packets.len() as i64);
            packets.push(packet);
        }
    }
    assert!(packets.len() >= 3);
    (info, packets)
}

fn truncated_payload(mut packet: Packet) -> Packet {
    let all = rpv_core::bits::nal_units(include_bytes!("data/hi10-weighted-fade.h264"), 0).unwrap();
    let sps = rpv_h264::syntax::parse_sps(all.iter().find(|n| n[0] & 31 == 7).unwrap()).unwrap();
    let pps =
        rpv_h264::syntax::parse_pps(all.iter().find(|n| n[0] & 31 == 8).unwrap(), &sps).unwrap();
    let nals = rpv_core::bits::nal_units(&packet.data, 0).unwrap();
    let nal = nals.iter().find(|n| n[0] & 31 == 1).unwrap();
    let header = rpv_h264::syntax::parse_slice(nal, &sps, &pps).unwrap();
    let offset = nal.as_ptr() as usize - packet.data.as_ptr() as usize;
    let end = offset + 1 + header.header_bits.div_ceil(8);
    packet.data.truncate(end);
    // The complete slice header remains, but no CABAC initialization bits.
    let nals = rpv_core::bits::nal_units(&packet.data, 0).unwrap();
    rpv_h264::syntax::parse_slice(nals.last().unwrap(), &sps, &pps).unwrap();
    packet
}

fn drain(dec: &mut Decoder) -> Vec<(i64, String)> {
    let mut frames = Vec::new();
    while let Some(frame) = dec.receive().unwrap() {
        let bytes: Vec<_> = frame
            .planes
            .iter()
            .flat_map(|p| p.data.iter().copied())
            .collect();
        frames.push((frame.pts, rpv_bridge::md5(&bytes)));
    }
    frames
}

#[test]
fn decode_error_preserves_queued_frame_and_next_pending_idr() {
    let (info, packets) = input();
    let mut dec = Decoder::new(&info).unwrap();
    dec.send(&packets[0]).unwrap();
    dec.send(&truncated_payload(packets[1].clone())).unwrap();
    let mut idr = packets[0].clone();
    idr.pts = Some(1000);
    assert!(matches!(dec.send(&idr), Err(Error::Invalid(_))));
    dec.finish().unwrap();
    let frames = drain(&mut dec);
    assert_eq!(frames.len(), 2);
    assert_eq!((frames[0].0, frames[1].0), (0, 1000));
    assert_eq!(frames[0].1, frames[1].1);
}

#[test]
fn parse_error_discards_inter_until_idr_and_flush_can_restart() {
    let (info, packets) = input();
    let mut dec = Decoder::new(&info).unwrap();
    dec.send(&packets[0]).unwrap();
    dec.send(&packets[1]).unwrap();
    let mut bad = packets[1].clone();
    bad.data = vec![0, 0, 1, 1];
    assert!(matches!(dec.send(&bad), Err(Error::Invalid(_))));
    dec.send(&packets[2]).unwrap();
    let mut idr = packets[0].clone();
    idr.pts = Some(1000);
    dec.send(&idr).unwrap();
    dec.finish().unwrap();
    let frames = drain(&mut dec);
    assert_eq!(frames.len(), 2);
    assert_eq!((frames[0].0, frames[1].0), (0, 1000));
    dec.flush();
    dec.send(&packets[0]).unwrap();
    dec.finish().unwrap();
    assert_eq!(drain(&mut dec).len(), 1);
}

#[test]
fn malformed_final_picture_reports_error_without_deleting_prior_output() {
    let (info, packets) = input();
    let mut dec = Decoder::new(&info).unwrap();
    dec.send(&packets[0]).unwrap();
    dec.send(&truncated_payload(packets[1].clone())).unwrap();
    assert!(matches!(dec.finish(), Err(Error::Invalid(_))));
    assert_eq!(drain(&mut dec).len(), 1);
    dec.flush();
    dec.send(&packets[0]).unwrap();
    dec.finish().unwrap();
    assert_eq!(drain(&mut dec).len(), 1);
}

#[test]
fn parser_rejects_many_access_units_before_constructing_unbounded_events() {
    let (info, packets) = input();
    let mut parser = rpv_h264::Parser::new(&info).unwrap();
    let mut batch = packets[0].clone();
    batch.data.clear();
    for _ in 0..6000 {
        batch.data.extend_from_slice(&packets[0].data);
        batch.data.extend_from_slice(&[0, 0, 1, 9, 0xf0]);
    }
    assert!(batch.data.len() < 64 * 1024 * 1024);
    assert!(matches!(parser.push(&batch), Err(Error::Unsupported(_))));
    // A rejected transaction cannot poison the next valid packet.
    parser.push(&packets[0]).unwrap();
    assert!(parser.pending_random_access());
}

#[test]
fn parse_error_preserves_complete_picture_held_for_b_reordering() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/synth-high10-cabac.h264");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new(&info).unwrap();
    let mut idr = None;
    for pts in 0..2 {
        let mut packet = demux.read_packet().unwrap().unwrap();
        packet.pts = Some(pts);
        if pts == 0 {
            idr = Some(packet.clone());
        }
        dec.send(&packet).unwrap();
    }
    // First AU is reconstructed; second AU remains pending, not complete.
    assert!(
        dec.receive().unwrap().is_none(),
        "fixture must exercise reordering"
    );
    let mut bad = demux.read_packet().unwrap().unwrap();
    bad.data = vec![0, 0, 1, 1];
    assert!(matches!(dec.send(&bad), Err(Error::Invalid(_))));
    let mut idr = idr.unwrap();
    idr.pts = Some(1000);
    dec.send(&idr).unwrap();
    dec.finish().unwrap();
    let frames = drain(&mut dec);
    let hashes = include_str!("data/synth-high10-cabac.md5");
    let first = hashes
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!((frames[0].0, frames[1].0), (0, 1000));
    let hash = first.split(',').next_back().unwrap().trim();
    assert_eq!(frames[0].1, hash);
    assert_eq!(frames[1].1, hash);
}

#[test]
fn recovery_starts_at_idr_inside_a_multi_access_unit_packet() {
    let (info, packets) = input();
    let mut dec = Decoder::new(&info).unwrap();
    dec.flush();
    let mut batch = packets[1].clone();
    batch.data.clear();
    for packet in [&packets[1], &packets[0], &packets[1]] {
        batch.data.extend_from_slice(&packet.data);
        batch.data.extend_from_slice(&[0, 0, 1, 9, 0xf0]);
    }
    dec.send(&batch).unwrap();
    dec.finish().unwrap();
    assert_eq!(drain(&mut dec).len(), 2);
}

#[test]
fn reconstruction_error_preserves_complete_reordered_picture() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/synth-high10-cabac.h264");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(mut packet) = demux.read_packet().unwrap() {
        packet.pts = Some(packets.len() as i64);
        packets.push(packet);
    }
    let mut dec = Decoder::new(&info).unwrap();
    dec.send(&packets[0]).unwrap();
    dec.send(&packets[1]).unwrap();
    let nals = rpv_h264::nal_units(&packets[0].data, 0).unwrap();
    let sps = rpv_h264::syntax::parse_sps(nals.iter().find(|n| n[0] & 31 == 7).unwrap()).unwrap();
    let pps =
        rpv_h264::syntax::parse_pps(nals.iter().find(|n| n[0] & 31 == 8).unwrap(), &sps).unwrap();
    let mut bad = packets[2].clone();
    let nals = rpv_h264::nal_units(&bad.data, 0).unwrap();
    let nal = nals.iter().find(|n| n[0] & 31 == 1).unwrap();
    let header = rpv_h264::syntax::parse_slice(nal, &sps, &pps).unwrap();
    let end =
        nal.as_ptr() as usize - bad.data.as_ptr() as usize + 1 + header.header_bits.div_ceil(8);
    bad.data.truncate(end);
    dec.send(&bad).unwrap();
    let mut got = drain(&mut dec);
    let mut idr = packets[0].clone();
    idr.pts = Some(1000);
    assert!(matches!(dec.send(&idr), Err(Error::Invalid(_))));
    dec.finish().unwrap();
    got.extend(drain(&mut dec));
    let hashes: Vec<_> = include_str!("data/synth-high10-cabac.md5")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.split(',').next_back().unwrap().trim().to_owned())
        .collect();
    assert_eq!(
        got,
        vec![
            (0, hashes[0].clone()),
            (1, hashes[2].clone()),
            (1000, hashes[0].clone())
        ]
    );
}

#[test]
fn pending_idr_after_discarded_inter_cannot_output_its_unreconstructed_dpb() {
    let (info, packets) = input_file("synth-high10-cabac.h264");
    let mut dec = Decoder::new(&info).unwrap();
    dec.flush();
    let mut batch = packets[1].clone();
    batch.data.extend_from_slice(&[0, 0, 1, 9, 0xf0]);
    batch.data.extend_from_slice(&packets[0].data);
    let mut parser = rpv_h264::Parser::new(&info).unwrap();
    parser.push(&batch).unwrap();
    assert!(
        !parser.pending_outputs().is_empty(),
        "discarded P must still await output"
    );
    assert!(parser.pending_random_access());
    let events = parser.end_access_unit().unwrap();
    assert!(
        matches!(events.first(), Some(rpv_h264::Event::Output { .. })),
        "IDR must permit output of prior pictures to expose the stale DPB"
    );
    dec.send(&batch).unwrap();
    dec.finish().unwrap();
    assert_eq!(drain(&mut dec).len(), 1);
}

/// A slice whose data ends early fails on a worker thread: the decoder
/// replays from the state before that packet, so the frames match one
/// thread exactly and every error of one thread reaches the caller.
#[test]
fn threaded_reconstruction_error_replays_to_single_thread_output() {
    let (info, packets) = input_file("synth-high10-cabac.h264");
    let nals = rpv_h264::nal_units(&packets[0].data, 0).unwrap();
    let sps = rpv_h264::syntax::parse_sps(nals.iter().find(|n| n[0] & 31 == 7).unwrap()).unwrap();
    let pps =
        rpv_h264::syntax::parse_pps(nals.iter().find(|n| n[0] & 31 == 8).unwrap(), &sps).unwrap();
    let mut bad = packets[2].clone();
    let nals = rpv_h264::nal_units(&bad.data, 0).unwrap();
    let nal = nals.iter().find(|n| n[0] & 31 == 1).unwrap();
    let header = rpv_h264::syntax::parse_slice(nal, &sps, &pps).unwrap();
    let end =
        nal.as_ptr() as usize - bad.data.as_ptr() as usize + 1 + header.header_bits.div_ceil(8);
    bad.data.truncate(end);
    let mut idr = packets[0].clone();
    idr.pts = Some(1000);
    let mut inputs = vec![packets[0].clone(), packets[1].clone(), bad];
    inputs.extend(packets[3..].iter().cloned());
    inputs.push(idr);
    inputs.extend(packets[1..].iter().cloned());
    let run = |threads: usize| {
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(threads).unwrap();
        let (mut frames, mut errors) = (Vec::new(), 0);
        for packet in &inputs {
            errors += usize::from(dec.send(packet).is_err());
            frames.extend(drain(&mut dec));
        }
        // `finish` reports every error left, folded into one.
        if let Err(e) = dec.finish() {
            errors += 1 + format!("{e:?}").matches(rpv_h264sw::LATER_ERRORS).count();
        }
        assert!(dec.finish().is_ok(), "errors left after finish");
        frames.extend(drain(&mut dec));
        (frames, errors)
    };
    let (single, single_errors) = run(1);
    assert!(single_errors > 0 && single.len() > 3);
    for threads in [2, 4] {
        let (frames, errors) = run(threads);
        assert_eq!(frames, single, "{threads} threads");
        assert_eq!(errors, single_errors, "{threads} threads");
    }
}

/// Thread counts are limited to 1..=16, with 0 picking one automatically.
#[test]
fn thread_count_is_bounded() {
    let (info, _) = input();
    let mut dec = Decoder::new(&info).unwrap();
    for threads in 0..=16 {
        dec.set_threads(threads).unwrap();
    }
    assert!(matches!(dec.set_threads(17), Err(Error::Unsupported(_))));
}

/// BA1_Sony_D: one IDR, then only I pictures that the demuxer flags as
/// keyframes. A flush (a seek) resumes at such a picture, like FFmpeg;
/// damage after decoding resumed still waits for an IDR or a recovery
/// point.
#[test]
fn flush_resumes_at_a_keyframe_i_picture_but_damage_still_waits_for_an_idr() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/h264/fate/BA1_Sony_D.jsv");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux.streams()[0].clone();
    let mut packets = Vec::new();
    while let Some(mut packet) = demux.read_packet().unwrap() {
        packet.pts = Some(packets.len() as i64);
        packets.push(packet);
    }
    let mut dec = Decoder::new(&info).unwrap();
    for packet in &packets {
        dec.send(packet).unwrap();
    }
    dec.finish().unwrap();
    let all = drain(&mut dec);
    assert_eq!(all.len(), packets.len());
    let key = 9;
    assert!(packets[key].keyframe);

    dec.flush();
    for packet in &packets[key..] {
        dec.send(packet).unwrap();
    }
    dec.finish().unwrap();
    assert_eq!(drain(&mut dec), all[key..]);

    dec.flush();
    for packet in &packets[key..key + 2] {
        dec.send(packet).unwrap();
    }
    let mut bad = packets[key + 2].clone();
    bad.data = vec![0, 0, 1, 1];
    assert!(matches!(dec.send(&bad), Err(Error::Invalid(_))));
    for packet in &packets[key + 3..] {
        dec.send(packet).unwrap();
    }
    dec.finish().unwrap();
    // The parse error also drops the picture still pending at it.
    assert_eq!(drain(&mut dec), all[key..key + 1]);
}
