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
