//! Unit tests for the program-stream layer.
use super::*;

fn pack() -> Vec<u8> {
    // MPEG-2 pack: 10 bytes after the start code.
    let mut out = vec![0, 0, 1, 0xba, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xf8];
    out.extend_from_slice(&[0xff; 4]);
    out
}

fn pes_mpeg2(code: u8, pts: Option<i64>, dts: Option<i64>, payload: &[u8]) -> Vec<u8> {
    let mut header = vec![0x80, 0x00, 0x00];
    if let Some(pts) = pts {
        header[1] = 0x80;
        header[2] = 5;
        header.extend_from_slice(&encode_pts(pts));
    }
    if let Some(dts) = dts {
        header[1] = 0xc0;
        header[2] = 10;
        header.extend_from_slice(&encode_pts(dts));
    }
    let mut body = header;
    if code == 0xbd {
        body.push(0x20);
    }
    body.extend_from_slice(payload);
    let mut out = vec![0, 0, 1, code];
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

fn encode_pts(value: i64) -> [u8; 5] {
    let value = value as u64;
    [
        0x21 | (((value >> 30) as u8 & 7) << 1),
        (value >> 22) as u8,
        ((value >> 14) as u8 & 0xfe) | 1,
        (value >> 7) as u8,
        ((value << 1) as u8 & 0xfe) | 1,
    ]
}

#[test]
fn pts_round_trips() {
    for value in [0, 1, 90_000, 0x1_ffff_ffff] {
        let encoded = encode_pts(value);
        assert_eq!(read_pts(&encoded), value);
    }
}

#[test]
fn opens_a_minimal_program_stream() {
    let data = [pack(), pes_mpeg2(0xe0, Some(9000), Some(9000), &[1, 2, 3])].concat();
    let mut demux = PsDemuxer::from_bytes(data).expect("open");
    assert_eq!(demux.streams().len(), 1);
    assert_eq!(demux.streams()[0].codec, Codec::Mpeg1);
    let header = demux.read_header().expect("header").expect("packet");
    assert_eq!(header.pts, Some(9000));
    assert_eq!(header.length, 3);
}

#[test]
fn rejects_non_program_streams() {
    assert!(PsDemuxer::from_bytes(b"not mpeg at all".to_vec()).is_err());
}

#[test]
fn truncated_pes_payload_is_short_not_a_panic() {
    let mut data = [pack(), pes_mpeg2(0xe0, Some(9000), Some(9000), &[1; 200])].concat();
    data.truncate(data.len() - 20);
    let mut demux = PsDemuxer::from_bytes(data).expect("open");
    let mut packets = 0;
    while let Some(packet) = demux.read_packet().expect("read") {
        assert!(packet.data.len() <= 200);
        packets += 1;
    }
    assert!(packets <= 1);
}

#[test]
fn vobsub_packets_are_reassembled_across_pes() {
    let spu = [0u8, 4, 0xaa, 0xbb];
    let data = [
        pack(),
        pes_mpeg2(0xbd, Some(1000), None, &spu[..2]),
        pack(),
        pes_mpeg2(0xbd, None, None, &spu[2..]),
    ]
    .concat();
    let mut demux = PsDemuxer::from_bytes(data).expect("open");
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().expect("read") {
        packets.push(packet);
    }
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].data, spu);
    assert_eq!(packets[0].pts, Some(1000));
    assert_eq!(demux.streams()[0].codec, Codec::VobSub);
}

#[test]
fn mpeg1_pes_header_pts_and_dts() {
    let mut body = vec![0x31];
    body.extend_from_slice(&encode_pts(12345)[1..]);
    body.extend_from_slice(&encode_pts(12000));
    body.extend_from_slice(&[1, 2, 3]);
    let mut data = pack();
    data.extend_from_slice(&[0, 0, 1, 0xe0]);
    data.extend_from_slice(&(body.len() as u16).to_be_bytes());
    data.extend_from_slice(&body);
    let mut demux = PsDemuxer::from_bytes(data).expect("open");
    let header = demux.read_header().expect("header").expect("packet");
    assert_eq!(header.pts, Some(12345));
    assert_eq!(header.dts, Some(12000));
}

#[test]
fn zero_length_subpicture_does_not_loop() {
    let data = [
        pack(),
        pes_mpeg2(0xbd, Some(1000), None, &[0, 0, 0, 0, 0, 0]),
        pes_mpeg2(0xbd, None, None, &[0, 4, 1, 2]),
    ]
    .concat();
    let mut demux = PsDemuxer::from_bytes(data).expect("open");
    let mut packets = 0;
    while let Some(packet) = demux.read_packet().expect("read") {
        assert!(!packet.data.is_empty());
        packets += 1;
    }
    assert_eq!(packets, 1);
}

#[test]
fn delayed_mpeg_video_keeps_missing_pts_and_interpolates_dts_at_sequence_rate() {
    let mut track = Track {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Mpeg2,
        parser: Parser::Video(VideoSplitter::new()),
        timing: Some(Timing::default()),
        audio_cur: None,
        audio_last_ts: None,
        audio_bytes: 0,
        audio_bytes_per_tick: None,
        pcm: None,
    };
    // 64x48, square pixels, frame_rate_code 2 = exactly 24 Hz.
    let first = vec![0, 0, 1, 0xb3, 0x04, 0x00, 0x30, 0x12, 0, 0, 1, 0, 0, 8];
    let p = vec![0, 0, 1, 0, 0, 16];
    let mut frames = vec![(first, Some(48750), Some(45000), None)];
    frames.extend((0..5).map(|_| (p.clone(), None, None, None)));
    let mut out = VecDeque::new();
    track.emit(frames, &mut out);
    assert_eq!(out[0].pts, Some(48750));
    assert_eq!(out[0].dts, Some(45000));
    for (packet, dts) in out.iter().skip(1).zip([48750, 52500, 56250, 60000, 63750]) {
        assert_eq!(packet.pts, None);
        assert_eq!(packet.dts, Some(dts));
    }
}

#[test]
fn audio_sync_header_split_across_pes_keeps_every_frame_byte() {
    // MPEG-1 Layer II, 192 kbit/s, 48 kHz: a 576-byte frame.
    let mut frame = vec![0x55; 576];
    frame[..4].copy_from_slice(&[0xff, 0xfd, 0xa4, 0]);
    for split in 1..4 {
        let mut first = frame.clone();
        first.extend_from_slice(&frame[..split]);
        let bytes = [
            pack(),
            pes_mpeg2(0xc0, Some(9000), None, &first),
            pack(),
            pes_mpeg2(0xc0, None, None, &frame[split..]),
        ]
        .concat();
        let mut demux = PsDemuxer::from_bytes(bytes).unwrap();
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            packets.push(packet);
        }
        assert_eq!(packets.len(), 2, "header split at {split}");
        assert_eq!(packets[0].data, frame);
        assert_eq!(packets[1].data, frame);
        assert_eq!(packets[1].pts, Some(11160));
    }
}

#[test]
fn parse_psm_reads_stream_types_after_length_field() {
    // ISO 13818-1 PSM body (after the 2-byte program_stream_map_length):
    // [ver, marker, ps_info_len=0, es_map_len=8, (0x1b->0xe0, 0), (0x81->0xbd, 0), 4-byte CRC]
    let psm = [
        0xe1, 0xff, 0x00, 0x00, 0x00, 0x08, 0x1b, 0xe0, 0x00, 0x00, 0x81, 0xbd, 0x00, 0x00, 0, 0,
        0, 0,
    ];
    let mut es_types = [0u8; 256];
    parse_psm(&psm, &mut es_types);
    assert_eq!(es_types[0xe0], 0x1b);
    assert_eq!(es_types[0xbd], 0x81);
}

#[test]
fn the_initial_sequence_header_is_available_after_a_long_seek() {
    let sequence = [0, 0, 1, 0xb3, 4, 0, 0x30, 0x12, 0, 0, 0x20, 0];
    let data = [
        pack(),
        pes_mpeg2(0xe0, Some(9000), None, &sequence),
        pack(),
        pes_mpeg2(0xe0, Some(10000), None, &[0, 0, 1, 0, 0, 8]),
    ]
    .concat();
    let mut demux = PsDemuxer::from_bytes(data).unwrap();
    assert_eq!(demux.streams()[0].extradata, sequence);
    demux
        .seek(Duration::from_secs(6), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(
        demux.tracks[0].timing.as_ref().unwrap().frame_duration,
        3750
    );
}

#[test]
fn extended_sequence_rate_also_drives_unstamped_packets_after_seeking() {
    let sequence = [
        0, 0, 1, 0xb3, 4, 0, 0x40, 0x13, 0xff, 0xff, 0xe0, 0x18, 0, 0, 1, 0xb5, 0x14, 0x8a, 0, 1,
        0, 1,
    ];
    let picture = vec![0, 0, 1, 0, 0, 8];
    let data = [
        pack(),
        pes_mpeg2(0xe0, Some(9000), None, &sequence),
        pack(),
        pes_mpeg2(0xe0, Some(10000), None, &picture),
    ]
    .concat();
    let mut demux = PsDemuxer::from_bytes(data).unwrap();
    for seek in [false, true] {
        let first = if seek {
            demux
                .seek(Duration::from_secs(6), SeekMode::Keyframe)
                .unwrap();
            picture.clone()
        } else {
            [sequence.to_vec(), picture.clone()].concat()
        };
        let mut out = VecDeque::new();
        demux.tracks[0].emit(
            vec![
                (first, Some(90000), Some(90000), None),
                (picture.clone(), None, None, None),
            ],
            &mut out,
        );
        assert_eq!(out[1].pts, Some(97200));
    }
}

#[test]
fn a_timestamp_probe_can_use_audio_but_untimed_video_must_count_from_the_start() {
    let data = [
        pack(),
        pes_mpeg2(0xe0, None, None, &[0, 0, 1, 0, 0, 8]),
        pack(),
        pes_mpeg2(0xc0, Some(90_000), None, &[1; 200]),
        pack(),
        pes_mpeg2(0xe0, None, None, &[0, 0, 1, 0, 0, 8]),
        pack(),
        pes_mpeg2(0xc0, Some(180_000), None, &[1; 200]),
    ]
    .concat();
    let mut demux = PsDemuxer::from_bytes(data).unwrap();
    assert_eq!(
        demux.timestamp_after(0, Some(0x1e0)).unwrap().unwrap().1,
        90_000
    );
    demux
        .seek(Duration::from_secs(3), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(demux.pos, 0);
}

#[test]
fn a_second_video_stream_cannot_move_the_first_streams_seek_anchor() {
    let header = [0, 0, 1, 0xb3, 0x04, 0x00, 0x30, 0x12, 0, 0, 1, 0, 0, 8];
    let data = [
        pack(),
        pes_mpeg2(0xe0, Some(9000), None, &header),
        pack(),
        pes_mpeg2(0xe1, Some(90_000), None, &header),
    ]
    .concat();
    let end = data.len() as u64;
    let mut demux = PsDemuxer::from_bytes(data).unwrap();
    assert_eq!(demux.keyframe_before(end), Some(pack().len() as u64));
}

#[test]
fn keyframe_before_an_open_gop_keeps_the_past_reference_for_leading_b_pictures() {
    let first = pes_mpeg2(0xe0, Some(9000), None, &[0, 0, 1, 0, 0, 8]);
    // Temporal reference 2 puts two B pictures before this I picture.
    let next = pes_mpeg2(0xe0, Some(90_000), None, &[0, 0, 1, 0, 0, 0x88]);
    let bytes = [pack(), first, pack(), next].concat();
    let end = bytes.len() as u64;
    let mut demux = PsDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(demux.keyframe_before(end), Some(pack().len() as u64));
}

#[test]
fn keyframe_before_picks_last_i_picture_and_false_sync_does_not_stall() {
    let i_pic = [0, 0, 1, 0x00, 0x00, 0x08];
    let p1 = pes_mpeg2(0xe0, Some(9000), None, &i_pic);
    let p2 = pes_mpeg2(0xe0, Some(90_000), None, &i_pic);
    let first_start = pack().len() as u64;
    let second_start = first_start + p1.len() as u64 + pack().len() as u64;
    let bytes = [pack(), p1, pack(), p2].concat();
    let end = bytes.len() as u64;
    let mut demux = PsDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(demux.keyframe_before(end), Some(second_start));

    // False AC-3 sync inside junk must not wedge AudioSplitter.
    let mut ac3 = vec![0x22; 768];
    ac3[..5].copy_from_slice(&[0x0b, 0x77, 0x00, 0x00, 0x14]);
    let mut s = AudioSplitter::new(parse::Kind::Ac3);
    let mut out = Vec::new();
    let mut data = vec![0x0b, 0x77, 0x00, 0x00, 0x14];
    data.resize(32, 0x55);
    data.extend_from_slice(&ac3);
    data.extend_from_slice(&ac3);
    s.feed(&data, Some(9000), Some(9000), &mut out);
    s.finish(&mut out);
    assert_eq!(out.len(), 2);
}

#[test]
fn pes_timestamp_goes_to_the_first_frame_starting_in_it() {
    // After a seek the first PES starts inside an AC-3 frame and later PES
    // boundaries never line up with frame starts (DVD: 768-byte frames in
    // ~2 KB packets). A PES timestamp belongs to the first frame that starts
    // inside that PES, as in FFmpeg's parsers.
    let mut frame = vec![0x55; 768];
    frame[..5].copy_from_slice(&[0x0b, 0x77, 0x00, 0x00, 0x14]);
    let mut data = vec![0x55; 300];
    for _ in 0..4 {
        data.extend_from_slice(&frame);
    }
    let mut s = AudioSplitter::new(parse::Kind::Ac3);
    let mut out = Vec::new();
    for (k, chunk) in data.chunks(1000).enumerate() {
        let ts = 90_000 * (k as i64 + 1);
        s.feed(chunk, Some(ts), Some(ts), &mut out);
    }
    s.finish(&mut out);
    let pts: Vec<Option<i64>> = out.iter().map(|frame| frame.1).collect();
    // Frames start at 300, 1068, 1836 and 2604: in packets 1, 2, 2 and 3.
    assert_eq!(pts.len(), 4);
    assert_eq!(pts[1], Some(180_000));
    assert!(pts[2].is_some());
    assert_eq!(pts[3], Some(270_000));
}
