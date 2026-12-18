use super::*;
use std::time::Duration;

fn tag(kind: u8, dts: u32, body: &[u8]) -> Vec<u8> {
    let mut tag = Vec::new();
    tag.push(kind);
    tag.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    tag.extend_from_slice(&dts.to_be_bytes()[1..]);
    tag.push((dts >> 24) as u8);
    tag.extend_from_slice(&[0, 0, 0]);
    tag.extend_from_slice(body);
    tag.extend_from_slice(&((body.len() + 11) as u32).to_be_bytes());
    tag
}

fn file(flags: u8, tags: &[Vec<u8>]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"FLV");
    data.push(1);
    data.push(flags);
    data.extend_from_slice(&9u32.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    for tag in tags {
        data.extend_from_slice(tag);
    }
    data
}

fn open(data: Vec<u8>) -> FlvDemuxer {
    FlvDemuxer::from_bytes(data).unwrap()
}

fn amf_string(text: &str) -> Vec<u8> {
    let mut value = vec![2];
    value.extend_from_slice(&(text.len() as u16).to_be_bytes());
    value.extend_from_slice(text.as_bytes());
    value
}

fn amf_number(value: f64) -> Vec<u8> {
    let mut out = vec![0];
    out.extend_from_slice(&value.to_be_bytes());
    out
}

fn amf_mixed(fields: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![8];
    out.extend_from_slice(&(fields.len() as u32).to_be_bytes());
    for (name, value) in fields {
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&[0, 0, 9]);
    out
}

fn amf_object(fields: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![3];
    for (name, value) in fields {
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&[0, 0, 9]);
    out
}

fn amf_array(numbers: &[f64]) -> Vec<u8> {
    let mut out = vec![0x0a];
    out.extend_from_slice(&(numbers.len() as u32).to_be_bytes());
    for number in numbers {
        out.extend_from_slice(&amf_number(*number));
    }
    out
}

fn cts_bytes(cts: i32) -> [u8; 3] {
    let bytes = (cts as u32).to_be_bytes();
    [bytes[1], bytes[2], bytes[3]]
}

fn h264_body(packet_type: u8, cts: i32, data: &[u8]) -> Vec<u8> {
    let mut body = vec![0x17, packet_type];
    body.extend_from_slice(&cts_bytes(cts));
    body.extend_from_slice(data);
    body
}

#[test]
fn extended_timestamp_and_negative_cts_are_decoded() {
    let dts = 0x0100_01f4;
    let data = file(0x01, &[tag(TAG_VIDEO, dts, &h264_body(1, -40, &[9, 8, 7]))]);
    let mut demux = open(data);
    assert_eq!(demux.streams().len(), 1);
    assert_eq!(demux.streams()[0].codec, Codec::H264);
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.stream, 0);
    assert_eq!(packet.dts, Some(dts as i64));
    assert_eq!(packet.pts, Some(dts as i64 - 40));
    assert_eq!(packet.data, vec![9, 8, 7]);
    assert!(packet.keyframe);
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn aac_sequence_header_becomes_extradata_and_sets_layout() {
    let data = file(
        0x04,
        &[
            tag(TAG_AUDIO, 0, &[0xaf, 0x00, 0x12, 0x10]),
            tag(TAG_AUDIO, 50, &[0xaf, 0x01, 0xaa, 0xbb]),
        ],
    );
    let mut demux = open(data);
    assert_eq!(demux.streams()[0].codec, Codec::Aac);
    assert_eq!(demux.streams()[0].extradata, vec![0x12, 0x10]);
    assert_eq!(demux.streams()[0].sample_rate, 44100);
    assert_eq!(demux.streams()[0].channels, 2);
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.data, vec![0xaa, 0xbb]);
    assert_eq!(packet.pts, Some(50));
    assert!(packet.keyframe);
}

#[test]
fn hevc_enhanced_sequence_header_and_coded_frame() {
    let mut sequence = vec![0x90];
    sequence.extend_from_slice(b"hvc1");
    sequence.extend_from_slice(&[0x01, 0x02, 0x03]);
    let mut coded = vec![0x91];
    coded.extend_from_slice(b"hvc1");
    coded.extend_from_slice(&cts_bytes(33));
    coded.extend_from_slice(&[0xde, 0xad]);
    let data = file(
        0x01,
        &[tag(TAG_VIDEO, 0, &sequence), tag(TAG_VIDEO, 100, &coded)],
    );
    let mut demux = open(data);
    assert_eq!(demux.streams()[0].codec, Codec::Hevc);
    assert_eq!(demux.streams()[0].extradata, vec![0x01, 0x02, 0x03]);
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.dts, Some(100));
    assert_eq!(packet.pts, Some(133));
    assert_eq!(packet.data, vec![0xde, 0xad]);
    assert!(packet.keyframe);
}

fn seekable_file() -> (Vec<u8>, [f64; 3]) {
    let fields = |positions: [f64; 3]| {
        amf_mixed(&[
            ("duration", amf_number(2.0)),
            ("width", amf_number(320.0)),
            ("height", amf_number(240.0)),
            (
                "keyframes",
                amf_object(&[
                    ("times", amf_array(&[0.0, 1000.0, 2000.0])),
                    ("filepositions", amf_array(&positions)),
                ]),
            ),
        ])
    };
    let metadata = |positions| {
        let mut body = amf_string("onMetaData");
        body.extend_from_slice(&fields(positions));
        tag(TAG_SCRIPT, 0, &body)
    };
    let frames = [
        tag(TAG_VIDEO, 0, &h264_body(1, 0, &[1])),
        tag(TAG_VIDEO, 1000, &h264_body(1, 0, &[2])),
        tag(TAG_VIDEO, 2000, &h264_body(1, 0, &[3])),
    ];
    let placeholder = metadata([0.0; 3]);
    let first = 9 + 4 + placeholder.len();
    let second = first + frames[0].len();
    let third = second + frames[1].len();
    let metadata = metadata([first as f64, second as f64, third as f64]);
    assert_eq!(metadata.len(), placeholder.len());
    let mut data = file(0x01, &[metadata]);
    for frame in &frames {
        data.extend_from_slice(frame);
    }
    (data, [first as f64, second as f64, third as f64])
}

#[test]
fn metadata_keyframe_index_drives_seeking() {
    let (data, positions) = seekable_file();
    let mut demux = open(data);
    assert_eq!(demux.duration(), Some(Duration::from_secs(2)));
    assert_eq!(
        (demux.streams()[0].width, demux.streams()[0].height),
        (320, 240)
    );
    demux
        .seek(Duration::from_millis(1500), SeekMode::Keyframe)
        .unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.pts, Some(1000));
    assert_eq!(packet.data, vec![2]);
    demux
        .seek(Duration::from_millis(2500), SeekMode::Exact)
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(2000));
    demux.seek(Duration::ZERO, SeekMode::Keyframe).unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(0));
    // The metadata positions really are the tag offsets this fixture wrote.
    assert!(positions[0] > 9.0);
}

#[test]
fn seeking_scans_keyframes_when_metadata_has_none() {
    let data = file(
        0x01,
        &[
            tag(TAG_VIDEO, 0, &h264_body(1, 0, &[1])),
            tag(TAG_VIDEO, 1000, &h264_body(1, 0, &[2])),
            tag(TAG_VIDEO, 2000, &h264_body(1, 0, &[3])),
        ],
    );
    let mut demux = open(data);
    demux
        .seek(Duration::from_millis(1500), SeekMode::Keyframe)
        .unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.pts, Some(1000));
    assert_eq!(packet.data, vec![2]);
    demux
        .seek(Duration::from_millis(9000), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(2000));
}

#[test]
fn truncated_tag_delivers_present_bytes_then_ends() {
    let first = tag(TAG_AUDIO, 0, &[0x2f, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let second = tag(
        TAG_AUDIO,
        100,
        &[0x2f, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
    );
    let mut data = file(0x04, &[first, second]);
    // Keep only four payload bytes of the second tag.
    data.truncate(data.len() - 10);
    let mut demux = open(data);
    assert_eq!(demux.read_packet().unwrap().unwrap().data.len(), 10);
    let partial = demux.read_packet().unwrap().unwrap();
    assert_eq!(partial.data, vec![11, 12, 13, 14]);
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn incomplete_avc_nal_cannot_be_a_random_access_point() {
    let mut demux = open(include_bytes!("../tests/data/truncated.flv").to_vec());
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet);
    }
    let last = packets.last().unwrap();
    assert_eq!(packets.len(), 135);
    assert_eq!(
        (last.pts, last.dts, last.data.len()),
        (Some(2080), Some(2000), 2614)
    );
    assert!(!last.keyframe);
}

#[test]
fn the_last_tag_timestamp_stands_in_for_a_missing_duration_only() {
    // Speex (codec 11) is wideband whatever the rate bits say.
    let tags: Vec<_> = (0..3u32)
        .map(|i| tag(TAG_AUDIO, 0x0001_2345 * i, &[0xb6, 0x1e, 0x00, 0x7f]))
        .collect();
    let mut demux = open(file(0x04, &tags));
    assert_eq!(demux.streams()[0].sample_rate, 16000);
    let expected = Some(Duration::from_millis(2 * 0x0001_2345));
    assert_eq!(demux.duration(), expected);
    while demux.read_packet().unwrap().is_some() {}
    assert_eq!(demux.duration(), expected);
    // A metadata duration stays after the last packet.
    let mut with_metadata = vec![tag(
        TAG_SCRIPT,
        0,
        &[
            amf_string("onMetaData"),
            amf_mixed(&[("duration", amf_number(0.05))]),
        ]
        .concat(),
    )];
    with_metadata.extend(tags);
    let mut demux = open(file(0x04, &with_metadata));
    assert_eq!(demux.duration(), Some(Duration::from_millis(50)));
    while demux.read_packet().unwrap().is_some() {}
    assert_eq!(demux.duration(), Some(Duration::from_millis(50)));
}

#[test]
fn elementary_audio_headers_override_the_flv_rate_hint() {
    let demux = open(include_bytes!("../tests/data/audio48000.flv").to_vec());
    let info = &demux.streams()[0];
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
}

#[test]
fn enhanced_ac3_recovers_its_missing_sample_rate() {
    let mut body = b"\x91ac-3".to_vec();
    body.extend_from_slice(&[
        0x0b, 0x77, 0xfe, 0x95, 0x14, 0x40, 0x43, 0xe1, 0x06, 0xf4, 0x63, 0x70, 0xc0, 0xc0, 0xc2,
        0x18,
    ]);
    let demux = open(file(0x04, &[tag(TAG_AUDIO, 0, &body)]));
    assert_eq!(
        (demux.streams()[0].sample_rate, demux.streams()[0].channels),
        (48000, 2)
    );
}

#[test]
fn raw_aac_cannot_override_asc_with_a_fake_adts_header() {
    let data = file(
        0x04,
        &[
            tag(TAG_AUDIO, 0, &[0xaf, 0, 0x11, 0x90]),
            tag(
                TAG_AUDIO,
                20,
                &[0xaf, 1, 0xff, 0xf1, 0x50, 0x40, 0x01, 0x1f, 0xfc],
            ),
        ],
    );
    let mut demux = open(data);
    while demux.read_packet().unwrap().is_some() {}
    assert_eq!(
        (demux.streams()[0].sample_rate, demux.streams()[0].channels),
        (48000, 2)
    );
}

fn amf_num(n: f64) -> Vec<u8> {
    let mut out = vec![0];
    out.extend_from_slice(&n.to_be_bytes());
    out
}

fn amf_str(s: &str) -> Vec<u8> {
    let mut out = vec![2];
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    out
}

fn onmetadata_script_body(duration: f64, times: &[f64], positions: &[f64]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&amf_str("onMetaData"));
    body.push(8); // ECMAArray
    body.extend_from_slice(&2u32.to_be_bytes());
    let push_key = |buf: &mut Vec<u8>, k: &str| {
        buf.extend_from_slice(&(k.len() as u16).to_be_bytes());
        buf.extend_from_slice(k.as_bytes());
    };
    push_key(&mut body, "duration");
    body.extend_from_slice(&amf_num(duration));
    push_key(&mut body, "keyframes");
    body.push(3); // Object
    push_key(&mut body, "times");
    body.push(10); // StrictArray
    body.extend_from_slice(&(times.len() as u32).to_be_bytes());
    for &t in times {
        body.extend_from_slice(&amf_num(t));
    }
    push_key(&mut body, "filepositions");
    body.push(10);
    body.extend_from_slice(&(positions.len() as u32).to_be_bytes());
    for &p in positions {
        body.extend_from_slice(&amf_num(p));
    }
    body.extend_from_slice(&[0, 0, 9]); // Object end
    body.extend_from_slice(&[0, 0, 9]); // ECMAArray end
    body
}

#[test]
fn onmetadata_valid_keyframes_marks_scanned_and_seeks() {
    let k0_payload = [FRAME_KEY | 2, 1];
    let k1_payload = [FRAME_KEY | 2, 2];
    let header_len = 13u64;
    let dummy_script = tag(
        TAG_SCRIPT,
        0,
        &onmetadata_script_body(2.0, &[0.0, 1.0], &[0.0, 0.0]),
    );
    let pos0 = header_len + dummy_script.len() as u64;
    let t0 = tag(TAG_VIDEO, 0, &k0_payload);
    let pos1 = pos0 + t0.len() as u64;
    let script = tag(
        TAG_SCRIPT,
        0,
        &onmetadata_script_body(2.0, &[0.0, 1000.0], &[pos0 as f64, pos1 as f64]),
    );
    assert_eq!(script.len(), dummy_script.len());
    let data = file(0x01, &[script, t0, tag(TAG_VIDEO, 1000, &k1_payload)]);
    let mut demux = open(data);
    while !demux.scanned_keyframes {
        if demux.read_packet().unwrap().is_none() {
            break;
        }
    }
    assert!(
        demux.scanned_keyframes,
        "valid onMetaData keyframes should skip full rescan"
    );
    assert!(demux.keyframes.iter().any(|k| k.position == pos1));
    demux
        .seek(Duration::from_millis(1000), SeekMode::Keyframe)
        .unwrap();
    let pkt = demux.read_packet().unwrap().unwrap();
    assert_eq!(pkt.data, vec![2]);
}

#[test]
fn onmetadata_invalid_keyframes_falls_back_to_scan() {
    let bad_script = tag(
        TAG_SCRIPT,
        0,
        &onmetadata_script_body(2.0, &[0.0, 1.0], &[1.0, 2.0]),
    );
    let data = file(
        0x01,
        &[
            bad_script,
            tag(TAG_VIDEO, 0, &[FRAME_KEY | 2, 10]),
            tag(TAG_VIDEO, 500, &[FRAME_KEY | 2, 20]),
        ],
    );
    let mut demux = open(data);
    let _ = demux.read_packet().unwrap().unwrap();
    assert!(
        !demux.scanned_keyframes,
        "invalid onMetaData filepositions must be rejected"
    );
    demux
        .seek(Duration::from_millis(500), SeekMode::Keyframe)
        .unwrap();
    assert!(demux.scanned_keyframes);
    let pkt = demux.read_packet().unwrap().unwrap();
    assert_eq!(pkt.pts, Some(500));
}
