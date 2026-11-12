//! Small, pinned golden samples; no process, media disk or external corpus required.
use rpv_core::*;
use rpv_vc1::Decoder;
fn info(codec: Codec, width: u32, height: u32, extradata: Vec<u8>) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec,
        time_base: Rational { num: 1, den: 1000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata,
        width,
        height,
        sample_rate: 0,
        channels: 0,
    }
}
fn packet(data: Vec<u8>, pts: i64, keyframe: bool) -> Packet {
    Packet {
        stream: 0,
        pts: Some(pts),
        dts: None,
        duration: Some(200),
        keyframe,
        data,
    }
}
fn simple() -> (StreamInfo, Vec<Packet>) {
    rcv(include_bytes!("data/main-b.rcv"))
}
fn rcv(data: &[u8]) -> (StreamInfo, Vec<Packet>) {
    let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let extra = data[8..8 + size].to_vec();
    let at = 8 + size;
    let height = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let width = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap());
    let mut at = at + 24;
    let mut packets = Vec::new();
    while at + 8 <= data.len() {
        let size = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]) as usize;
        let key = data[at + 3] & 0x80 != 0;
        let pts = i64::from(u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()));
        packets.push(packet(data[at + 8..at + 8 + size].to_vec(), pts, key));
        at += 8 + size;
    }
    (
        info(Codec::Other("wmv3".into()), width, height, extra),
        packets,
    )
}
fn advanced(data: &[u8]) -> (StreamInfo, Vec<Packet>) {
    let starts: Vec<usize> = data
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == [0, 0, 1, 0x0d])
        .map(|(i, _)| i)
        .collect();
    let mut packets = Vec::new();
    let mut start = 0;
    for end in starts
        .iter()
        .copied()
        .skip(1)
        .chain(std::iter::once(data.len()))
    {
        packets.push(packet(
            data[start..end].to_vec(),
            7 + packets.len() as i64 * 200,
            start == 0,
        ));
        start = end;
    }
    (info(Codec::Vc1, 0, 0, data[..starts[0]].to_vec()), packets)
}
fn hashes(decoder: &mut Decoder, packets: &[Packet]) -> Vec<String> {
    let mut frames = Vec::new();
    for packet in packets {
        decoder.send(packet).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            let bytes: Vec<u8> = frame
                .planes
                .iter()
                .flat_map(|p| p.data.iter().copied())
                .collect();
            frames.push(rpv_bridge::md5(&bytes));
        }
    }
    decoder.drain().unwrap();
    while let Some(frame) = decoder.receive().unwrap() {
        let bytes: Vec<u8> = frame
            .planes
            .iter()
            .flat_map(|p| p.data.iter().copied())
            .collect();
        frames.push(rpv_bridge::md5(&bytes));
    }
    frames
}
#[test]
fn progressive_adapter_matches_literal_ffmpeg_hashes_and_flush() {
    for ((info, packets), expected) in [
        (simple(), include_str!("data/main-b.rcv.md5")),
        (
            rcv(include_bytes!("data/main-4mv-376.rcv")),
            include_str!("data/main-4mv-376.rcv.md5"),
        ),
        (
            advanced(include_bytes!("data/SA00040.vc1")),
            include_str!("data/SA00040.vc1.md5"),
        ),
        (
            advanced(include_bytes!("data/SA00050.vc1")),
            include_str!("data/SA00050.vc1.md5"),
        ),
        (
            advanced(include_bytes!("data/advanced-bilinear-b.vc1")),
            include_str!("data/advanced-bilinear-b.vc1.md5"),
        ),
    ] {
        let mut decoder = Decoder::new(&info).unwrap();
        let want: Vec<&str> = expected.lines().collect();
        assert!(!want.is_empty());
        assert_eq!(hashes(&mut decoder, &packets), want);
        decoder.flush();
        assert!(decoder.receive().unwrap().is_none());
        assert_eq!(hashes(&mut decoder, &packets), want);
    }
}

#[test]
fn a_bad_packet_discards_its_partial_state_but_keeps_prior_output() {
    let (info, packets) = advanced(include_bytes!("data/SA00040.vc1"));
    let mut decoder = Decoder::new(&info).unwrap();
    decoder.send(&packets[0]).unwrap();
    let mut bad = packets[1].clone();
    bad.data.extend_from_slice(&[0, 0, 1, 0x0e]);
    assert!(decoder.send(&bad).is_err());
    let frame = decoder
        .receive()
        .unwrap()
        .expect("previous complete packet remains queued");
    let bytes: Vec<u8> = frame
        .planes
        .iter()
        .flat_map(|p| p.data.iter().copied())
        .collect();
    assert_eq!(
        rpv_bridge::md5(&bytes),
        include_str!("data/SA00040.vc1.md5").lines().next().unwrap()
    );
    decoder.drain().unwrap();
    assert!(decoder.receive().unwrap().is_none());
    decoder.flush();
    assert_eq!(hashes(&mut decoder, &packets).len(), 15);
}

#[test]
fn full_output_drain_can_be_retried_without_losing_the_tail() {
    let (info, packets) = advanced(include_bytes!("data/SA00040.vc1"));
    let mut decoder = Decoder::new(&info).unwrap();
    for i in 0..65 {
        let mut key = packets[0].clone();
        key.pts = Some(i * 200);
        decoder.send(&key).unwrap();
    }
    assert!(decoder.drain().is_err());
    let mut count = 0;
    while decoder.receive().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 64);
    decoder.drain().unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().pts, 12800);
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
fn multiple_access_units_cannot_silently_duplicate_packet_pts() {
    let (info, packets) = advanced(include_bytes!("data/SA00040.vc1"));
    let mut decoder = Decoder::new(&info).unwrap();
    let mut combined = packets[0].clone();
    combined.data.extend_from_slice(&packets[1].data);
    assert!(matches!(
        decoder.send(&combined),
        Err(Error::Unsupported(_))
    ));
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
#[ignore = "external: deterministic 600-second mutation campaign of the streaming adapter"]
fn streaming_mutation_campaign() {
    use std::time::{Duration, Instant};
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let cases = [
        simple(),
        advanced(include_bytes!("data/SA00040.vc1")),
        advanced(include_bytes!("data/SA00050.vc1")),
    ];
    let mut state = 0x5250565643315031u64;
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    let started = Instant::now();
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        let (info, packets) = &cases[next(&mut state) as usize % cases.len()];
        let mut info = info.clone();
        if count.is_multiple_of(8) && !info.extradata.is_empty() {
            let at = next(&mut state) as usize % info.extradata.len();
            info.extradata[at] = next(&mut state) as u8;
        }
        let mut packet = packets[next(&mut state) as usize % packets.len()].clone();
        for _ in 0..1 + next(&mut state) % 12 {
            if !packet.data.is_empty() {
                let at = next(&mut state) as usize % packet.data.len();
                packet.data[at] = next(&mut state) as u8;
            }
        }
        if count.is_multiple_of(7) && !packet.data.is_empty() {
            packet
                .data
                .truncate(next(&mut state) as usize % packet.data.len());
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut decoder) = Decoder::new(&info) {
                let _ = decoder.send(&packet);
                for _ in 0..65 {
                    if !matches!(decoder.receive(), Ok(Some(_))) {
                        break;
                    }
                }
                let _ = decoder.drain();
                decoder.flush();
                let _ = decoder.send(&packets[0]);
                let _ = decoder.drain();
                for _ in 0..65 {
                    if !matches!(decoder.receive(), Ok(Some(_))) {
                        break;
                    }
                }
            }
        }));
        assert!(result.is_ok(), "adapter panic at mutation {count}");
        count += 1;
    }
    assert!(count > 0);
    println!("VC-1 adapter seed 0x5250565643315031: {count} mutations, 0 panics in {seconds}s");
}

#[test]
fn a_later_entry_point_cannot_change_an_earlier_picture() {
    for (data, golden) in [
        (
            include_bytes!("data/SA00040.vc1").as_slice(),
            include_str!("data/SA00040.vc1.md5"),
        ),
        (
            include_bytes!("data/SA00050.vc1").as_slice(),
            include_str!("data/SA00050.vc1.md5"),
        ),
    ] {
        let (info, packets) = advanced(data);
        let (_, entry) = rpv_vc1::split_start_codes(&info.extradata)
            .into_iter()
            .find(|(code, _)| *code == 0x0e)
            .unwrap();
        let mut later = entry.to_vec();
        later[0] ^= 0x08;
        let mut packet = packets[0].clone();
        packet.data.extend_from_slice(&[0, 0, 1, 0x0e]);
        packet.data.extend_from_slice(&later);
        let mut decoder = Decoder::new(&info).unwrap();
        assert_eq!(
            hashes(&mut decoder, &[packet]),
            vec![golden.lines().next().unwrap()]
        );
    }
}

#[test]
fn a_bad_packet_preserves_a_previously_held_complete_picture() {
    let (info, packets) = advanced(include_bytes!("data/SA00040.vc1"));
    let mut decoder = Decoder::new(&info).unwrap();
    decoder.send(&packets[0]).unwrap();
    decoder.send(&packets[1]).unwrap();
    let mut bad = packets[2].clone();
    bad.data.extend_from_slice(&[0, 0, 1, 0x0e]);
    assert!(decoder.send(&bad).is_err());
    let got = hashes(&mut decoder, &[]);
    let want: Vec<_> = include_str!("data/SA00040.vc1.md5")
        .lines()
        .take(2)
        .collect();
    assert_eq!(got, want);
}

#[test]
fn a_picture_height_off_the_macroblock_grid_decodes_and_crops() {
    let (full, packets) = simple();
    assert_eq!(full.height % 16, 0);
    let cut = StreamInfo {
        height: full.height - 8,
        ..full.clone()
    };
    let decode = |info: &StreamInfo| {
        let mut decoder = Decoder::new(info).unwrap();
        let mut frames = Vec::new();
        for packet in &packets {
            decoder.send(packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                frames.push(frame);
            }
        }
        decoder.drain().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            frames.push(frame);
        }
        frames
    };
    let (whole, cropped) = (decode(&full), decode(&cut));
    assert_eq!(whole.len(), cropped.len());
    // The leading I picture is the full decode without its last 8 rows.
    let (a, b) = (&whole[0], &cropped[0]);
    assert_eq!((b.width, b.height), (full.width, cut.height));
    let rows = |frame: &VideoFrame, plane: usize, count: usize| {
        let p = &frame.planes[plane];
        p.data[..p.stride * count].to_vec()
    };
    assert_eq!(rows(a, 0, cut.height as usize), b.planes[0].data);
    assert_eq!(rows(a, 1, cut.height as usize / 2), b.planes[1].data);
}

#[test]
fn a_main_p_intra_macroblock_reads_luma_with_the_picture_ac_table() {
    // One P picture whose intra luma blocks use TRANSACFRM: reading them with
    // the I-picture-only TRANSACFRM2 (always zero in P) ran past the payload.
    let sequence = rpv_vc1::simple::parse_sequence_header(&[0x4b, 0xf9, 0x0a, 0x01]).unwrap();
    let payload = include_bytes!("data/main-p-intra-ac.bin");
    let header = rpv_vc1::simple::parse_frame_header(payload, &sequence, 44, 24).unwrap();
    let (width, height) = (704, 384);
    let flat = rpv_vc1::intra::Planes {
        width,
        height,
        y: vec![128; width * height],
        u: vec![128; width * height / 4],
        v: vec![128; width * height / 4],
    };
    rpv_vc1::simple::decode_p_frame(payload, &sequence, &header, &flat, width, height).unwrap();
}
