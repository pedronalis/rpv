use super::*;
use std::collections::HashMap;

const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x101;
const AUDIO_PID: u16 = 0x102;

fn section(table_id: u8, body: &[u8]) -> Vec<u8> {
    let length = body.len() + 4;
    let mut out = vec![table_id, 0xb0 | ((length >> 8) as u8 & 0x0f), length as u8];
    out.extend_from_slice(body);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

fn pat(pmt_pid: u16) -> Vec<u8> {
    section(
        0,
        &[
            0,
            1,
            0xc1,
            0,
            0,
            0,
            1,
            0xe0 | (pmt_pid >> 8) as u8,
            pmt_pid as u8,
        ],
    )
}

fn pmt(version: u8, streams: &[(u8, u16, Vec<u8>)]) -> Vec<u8> {
    let mut body = vec![
        0,
        1,
        0xc1 | (version << 1),
        0,
        0,
        0xe0 | (VIDEO_PID >> 8) as u8,
        VIDEO_PID as u8,
        0xf0,
        0,
    ];
    for (stream_type, pid, descriptors) in streams {
        body.push(*stream_type);
        body.push(0xe0 | (pid >> 8) as u8);
        body.push(*pid as u8);
        body.push(0xf0 | (descriptors.len() >> 8) as u8);
        body.push(descriptors.len() as u8);
        body.extend_from_slice(descriptors);
    }
    section(2, &body)
}

fn timestamp_bytes(prefix: u8, value: i64) -> [u8; 5] {
    [
        (prefix << 4) | ((((value >> 30) & 7) as u8) << 1) | 1,
        (value >> 22) as u8,
        ((((value >> 15) & 0x7f) as u8) << 1) | 1,
        (value >> 7) as u8,
        (((value & 0x7f) as u8) << 1) | 1,
    ]
}

fn pes(
    stream_id: u8,
    payload: &[u8],
    pts: Option<i64>,
    dts: Option<i64>,
    bounded: bool,
) -> Vec<u8> {
    let (flags, header_len) = match (pts, dts) {
        (Some(_), Some(_)) => (0xc0, 10),
        (Some(_), None) => (0x80, 5),
        _ => (0x00, 0),
    };
    let length = if bounded {
        3 + header_len + payload.len()
    } else {
        0
    };
    let mut out = vec![0, 0, 1, stream_id, (length >> 8) as u8, length as u8];
    if length == 0 {
        out.extend_from_slice(&[0x80, 0x80, header_len as u8]);
    } else {
        out.extend_from_slice(&[0x80, flags, header_len as u8]);
    }
    if let Some(pts) = pts {
        out.extend_from_slice(&timestamp_bytes(if dts.is_some() { 3 } else { 2 }, pts));
    }
    if let Some(dts) = dts {
        out.extend_from_slice(&timestamp_bytes(1, dts));
    }
    out.extend_from_slice(payload);
    out
}

struct Builder {
    out: Vec<u8>,
    cc: HashMap<u16, u8>,
    m2ts: bool,
}

impl Builder {
    fn new(m2ts: bool) -> Self {
        Self {
            out: Vec::new(),
            cc: HashMap::new(),
            m2ts,
        }
    }

    fn packet(&mut self, pid: u16, pusi: bool, payload: &[u8], pcr: Option<i64>, rai: bool) {
        let counter = self.cc.entry(pid).or_insert(0);
        let cc = *counter;
        *counter = (*counter + 1) & 0x0f;
        let needs_adaptation = pcr.is_some() || rai || payload.len() < 184;
        let max = if pcr.is_some() {
            176
        } else if needs_adaptation {
            182
        } else {
            184
        };
        let chunk = payload.len().min(max);
        let mut packet = vec![0u8; 188];
        packet[0] = SYNC;
        packet[1] = (if pusi { 0x40 } else { 0 }) | (pid >> 8) as u8;
        packet[2] = pid as u8;
        let mut at = 4;
        if needs_adaptation {
            let adaptation_len = 183 - chunk;
            packet[3] = 0x30 | cc;
            packet[4] = adaptation_len as u8;
            if adaptation_len >= 1 {
                packet[5] = (if pcr.is_some() { 0x10 } else { 0 }) | (if rai { 0x40 } else { 0 });
                if let Some(pcr) = pcr {
                    let value = pcr & ((1i64 << 33) - 1);
                    packet[6] = (value >> 25) as u8;
                    packet[7] = (value >> 17) as u8;
                    packet[8] = (value >> 9) as u8;
                    packet[9] = (value >> 1) as u8;
                    packet[10] = (((value & 1) << 7) as u8) | 0x7e;
                    packet[11] = 0;
                }
                let used = if pcr.is_some() { 7 } else { 1 };
                if adaptation_len > used {
                    packet[5 + used..5 + adaptation_len].fill(0xff);
                }
            }
            at = 5 + adaptation_len;
        } else {
            packet[3] = 0x10 | cc;
        }
        packet[at..at + chunk].copy_from_slice(&payload[..chunk]);
        if self.m2ts {
            self.out.extend_from_slice(&[0, 0, 0, 0]);
        }
        self.out.extend_from_slice(&packet);
        if chunk < payload.len() {
            self.packet(pid, false, &payload[chunk..], None, false);
        }
    }

    fn psi(&mut self, pid: u16, data: &[u8]) {
        let mut payload = vec![0u8];
        payload.extend_from_slice(data);
        self.packet(pid, true, &payload, None, false);
    }

    fn pes_packet(
        &mut self,
        pid: u16,
        stream_id: u8,
        payload: &[u8],
        pts: Option<i64>,
        dts: Option<i64>,
        bounded: bool,
    ) {
        let packet = pes(stream_id, payload, pts, dts, bounded);
        self.packet(pid, true, &packet, pts, false);
    }
}

fn h264_frame(idr: bool) -> Vec<u8> {
    let nal = if idr { 0x65 } else { 0x41 };
    let mut out = vec![0, 0, 0, 1, nal, 0x80];
    out.resize(64, 0xaa);
    out
}

fn adts_frame(size: usize) -> Vec<u8> {
    let mut frame = vec![0u8; size.max(7)];
    frame[0] = 0xff;
    frame[1] = 0xf1;
    frame[2] = 0x4c; // AAC-LC, 48 kHz (index 3)
    frame[3] = 0x40 | (((size >> 11) & 3) as u8);
    frame[4] = ((size >> 3) & 0xff) as u8;
    frame[5] = (((size & 7) << 5) as u8) | 0x1f;
    frame[6] = 0xfc;
    frame
}

fn ac3_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 1792];
    frame[..6].copy_from_slice(&[0x0b, 0x77, 0x00, 0x00, 30, 0x40]);
    frame
}

fn base_builder(m2ts: bool) -> Builder {
    let mut b = Builder::new(m2ts);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(
            0,
            &[
                (0x1b, VIDEO_PID, vec![]),
                (0x0f, AUDIO_PID, vec![0x0a, 3, b'p', b'o', b'r']),
            ],
        ),
    );
    b
}

#[test]
fn parses_pat_pmt_and_two_pes() {
    let mut b = base_builder(false);
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(true),
        Some(90_000),
        None,
        false,
    );
    b.pes_packet(AUDIO_PID, 0xc0, &adts_frame(100), Some(90_000), None, true);
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(false),
        Some(93_600),
        None,
        false,
    );
    b.pes_packet(AUDIO_PID, 0xc0, &adts_frame(120), Some(91_920), None, true);
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.packet_size(), 188);
    assert_eq!(d.streams().len(), 2);
    assert_eq!(d.streams()[0].codec, Codec::H264);
    assert_eq!(d.streams()[0].kind, StreamKind::Video);
    assert_eq!(d.streams()[1].codec, Codec::Aac);
    assert_eq!(d.streams()[1].language.as_deref(), Some("por"));
    let mut packets = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        packets.push(p);
    }
    let video: Vec<_> = packets.iter().filter(|p| p.stream == 0).collect();
    assert_eq!(video.len(), 2);
    assert!(video[0].keyframe);
    assert!(!video[1].keyframe);
    assert_eq!(video[0].pts, Some(90_000));
    let audio: Vec<_> = packets.iter().filter(|p| p.stream == 1).collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0].pts, Some(90_000));
    assert_eq!(audio[1].pts, Some(91_920));
    assert_eq!(audio[0].data.len(), 100);
    assert_eq!(audio[0].duration, Some(1920));
}

#[test]
fn m2ts_wrapper_resyncs_after_garbage_and_a_broken_packet() {
    let mut b = Builder::new(true);
    let mut prefix = vec![0xde, 0xad, 0xbe, 0xef, 1, 2, 3];
    prefix.extend_from_slice(&b.out);
    b.out = prefix;
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(true),
        Some(90_000),
        None,
        false,
    );
    // A packet whose sync byte is destroyed forces the byte scanner to resynchronise.
    let broken_at = b.out.len() + 4;
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(false),
        Some(93_600),
        None,
        false,
    );
    b.out[broken_at] = 0;
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(false),
        Some(97_200),
        None,
        false,
    );
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.packet_size(), 192);
    assert_eq!(d.streams().len(), 1);
    let mut pts = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        pts.push(p.pts);
    }
    assert!(d.resyncs() > 0);
    assert!(pts.contains(&Some(90_000)));
    assert!(pts.contains(&Some(97_200)));
}

#[test]
fn a_new_pmt_version_appends_streams() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(true),
        Some(90_000),
        None,
        false,
    );
    b.psi(
        PMT_PID,
        &pmt(
            1,
            &[
                (0x1b, VIDEO_PID, vec![]),
                (0x0f, AUDIO_PID, vec![0x0a, 3, b'e', b'n', b'g']),
            ],
        ),
    );
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(false),
        Some(93_600),
        None,
        false,
    );
    b.pes_packet(AUDIO_PID, 0xc0, &adts_frame(80), Some(93_600), None, true);
    let d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.streams().len(), 2);
    assert_eq!(d.streams()[1].index, 1);
    assert_eq!(d.streams()[1].language.as_deref(), Some("eng"));
}

#[test]
fn thirty_three_bit_timestamps_are_unwrapped() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    let near = (1i64 << 33) - 1000;
    b.pes_packet(VIDEO_PID, 0xe0, &h264_frame(true), Some(near), None, false);
    b.pes_packet(VIDEO_PID, 0xe0, &h264_frame(false), Some(100), None, false);
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    let mut pts = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        pts.push(p.pts.unwrap());
    }
    assert_eq!(pts.len(), 2);
    assert_eq!(pts[0], near);
    assert!(pts[1] > pts[0]);
    assert_eq!(pts[1], (1i64 << 33) + 100);
}

#[test]
fn a_cut_pes_is_delivered_at_eof() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    let mut frame = h264_frame(true);
    frame.resize(300, 0xbb);
    b.pes_packet(VIDEO_PID, 0xe0, &frame, Some(90_000), None, false);
    let cut = b.out.len() - 100;
    let mut d = TsDemuxer::from_bytes(b.out[..cut].to_vec()).unwrap();
    let mut packets = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        packets.push(p);
    }
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].pts, Some(90_000));
    assert!(packets[0].data.len() < frame.len());
    assert_eq!(packets[0].data, frame[..packets[0].data.len()]);
}

#[test]
fn ac3_payloads_split_into_frames_with_interpolated_timestamps() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x81, AUDIO_PID, vec![])]));
    let frame = ac3_frame();
    let mut payload = Vec::new();
    payload.extend_from_slice(&frame);
    payload.extend_from_slice(&frame);
    payload.extend_from_slice(&frame);
    b.pes_packet(AUDIO_PID, 0xbd, &payload, Some(90_000), None, true);
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    let mut packets = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        packets.push(p);
    }
    assert_eq!(packets.len(), 3);
    for (i, packet) in packets.iter().enumerate() {
        assert_eq!(packet.data.len(), 1792);
        assert_eq!(packet.pts, Some(90_000 + i as i64 * 2880));
        assert_eq!(packet.duration, Some(2880));
    }
}

#[test]
fn continuity_loss_is_counted_and_later_pes_survive() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    let mut payload = vec![0, 0, 0, 1, 0x65, 0x80];
    payload.resize(400, 0xaa);
    let packet = pes(0xe0, &payload, Some(90_000), None, false);
    let first = b.out.len();
    b.packet(VIDEO_PID, true, &packet, Some(90_000), true);
    let broken = first + 2 * 188;
    let second_pts = 180_000;
    b.pes_packet(
        VIDEO_PID,
        0xe0,
        &h264_frame(true),
        Some(second_pts),
        None,
        false,
    );
    let mut data = b.out;
    data.drain(broken..broken + 188);
    let mut d = TsDemuxer::from_bytes(data).unwrap();
    let mut pts = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        pts.push(p.pts);
    }
    assert!(d.continuity_errors() > 0);
    assert!(pts.contains(&Some(second_pts)));
}

#[test]
fn seek_bisection_lands_on_the_previous_keyframe() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    for i in 0..200i64 {
        let pts = i * 3600;
        let idr = i % 25 == 0;
        b.packet(
            VIDEO_PID,
            true,
            &pes(0xe0, &h264_frame(idr), Some(pts), None, false),
            Some(pts),
            idr,
        );
    }
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    d.seek(Duration::from_millis(4500), SeekMode::Keyframe)
        .unwrap();
    let first = d.read_packet().unwrap().unwrap();
    assert_eq!(first.stream, 0);
    assert!(first.keyframe, "seek must land on a keyframe");
    assert_eq!(first.pts, Some(360_000));
    d.seek(Duration::from_millis(4500), SeekMode::Exact)
        .unwrap();
    let first = d.read_packet().unwrap().unwrap();
    assert!(first.pts.unwrap() >= 405_000);
}

/// A Blu-ray clip: video from 600 s, its audio a little earlier.
fn blu_ray_clock() -> Vec<u8> {
    const START: i64 = 600 * 90_000;
    let mut b = Builder::new(true);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(0, &[(0x1b, VIDEO_PID, vec![]), (0x0f, AUDIO_PID, vec![])]),
    );
    b.pes_packet(
        AUDIO_PID,
        0xc0,
        &adts_frame(100),
        Some(START - 480),
        None,
        true,
    );
    for i in 0..200i64 {
        let pts = START + i * 3600;
        let idr = i % 25 == 0;
        b.packet(
            VIDEO_PID,
            true,
            &pes(0xe0, &h264_frame(idr), Some(pts), None, false),
            Some(pts),
            idr,
        );
    }
    b.out
}

#[test]
fn start_time_is_the_earliest_audio_or_video_timestamp() {
    let d = TsDemuxer::from_bytes(blu_ray_clock()).unwrap();
    assert_eq!(
        d.start_time(),
        Some(Duration::from_nanos((600 * 90_000 - 480) * 100_000 / 9))
    );
    let duration = d.duration().unwrap().as_secs_f64();
    assert!(duration > 6.0 && duration < 9.0, "a span, not {duration}");
}

#[test]
fn seek_targets_are_on_the_container_clock() {
    let mut d = TsDemuxer::from_bytes(blu_ray_clock()).unwrap();
    d.seek(Duration::from_millis(604_500), SeekMode::Keyframe)
        .unwrap();
    let first = loop {
        let packet = d.read_packet().unwrap().unwrap();
        if packet.stream == 0 {
            break packet;
        }
    };
    assert!(first.keyframe);
    assert_eq!(first.pts, Some(600 * 90_000 + 360_000));
}

/// 24 fps video in B-frame decode order (0, 3, 1, 2, 6, 4, 5, ...) and AAC with one frame per
/// PES; with `audio_tail` the audio goes on for one second after the last picture. A
/// `gap` puts one stray byte in the middle, off the packet grid. Returns the stream and
/// where it ends, in 90 kHz ticks.
fn ending(audio_tail: bool, gap: bool) -> (Vec<u8>, i64) {
    const FRAME: i64 = 3750;
    const AUDIO: i64 = 1920;
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(0, &[(0x1b, VIDEO_PID, vec![]), (0x0f, AUDIO_PID, vec![])]),
    );
    let mut order = vec![0i64];
    for n in (1..240).step_by(3) {
        order.extend([n + 2, n, n + 1]);
    }
    let mut audio = 0i64;
    for (decoded, &n) in order.iter().enumerate() {
        let (pts, dts) = (n * FRAME, decoded as i64 * FRAME);
        b.packet(
            VIDEO_PID,
            true,
            &pes(0xe0, &h264_frame(n == 0), Some(pts), Some(dts), false),
            Some(dts),
            n == 0,
        );
        while audio <= dts {
            b.pes_packet(AUDIO_PID, 0xc0, &adts_frame(100), Some(audio), None, true);
            audio += AUDIO;
        }
        if gap && decoded == 120 {
            b.out.push(0);
        }
    }
    let video_end = 241 * FRAME;
    let end = if audio_tail {
        let until = video_end + 90_000;
        while audio < until {
            b.pes_packet(AUDIO_PID, 0xc0, &adts_frame(100), Some(audio), None, true);
            audio += AUDIO;
        }
        audio
    } else {
        video_end
    };
    (b.out, end)
}

fn length_ticks(data: Vec<u8>) -> i64 {
    let d = TsDemuxer::from_bytes(data).unwrap();
    ((d.duration().unwrap().as_nanos() * 9 + 50_000) / 100_000) as i64
}

#[test]
fn the_end_of_b_frame_video_is_its_last_picture_plus_one_frame() {
    let (data, end) = ending(false, false);
    // Audio stops before the last picture's display ends; video alone decides.
    assert_eq!(length_ticks(data), end);
}

#[test]
fn audio_that_outlasts_the_picture_counts_its_last_frame() {
    let (data, end) = ending(true, false);
    assert_eq!(length_ticks(data), end);
}

#[test]
fn a_stray_byte_does_not_lose_the_end_of_the_file() {
    let (data, end) = ending(true, true);
    assert_eq!(length_ticks(data), end);
}

#[test]
fn duration_is_estimated_from_the_probe() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(PMT_PID, &pmt(0, &[(0x1b, VIDEO_PID, vec![])]));
    for i in 0..200i64 {
        let pts = i * 3600;
        b.packet(
            VIDEO_PID,
            true,
            &pes(0xe0, &h264_frame(i % 25 == 0), Some(pts), None, false),
            Some(pts),
            i % 25 == 0,
        );
    }
    let d = TsDemuxer::from_bytes(b.out).unwrap();
    let duration = d.duration().unwrap().as_secs_f64();
    assert!(duration > 6.0 && duration < 9.0, "estimated {duration}");
}

#[test]
fn subtitle_private_streams_keep_their_language() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(
            0,
            &[
                (0x1b, VIDEO_PID, vec![]),
                (0x90, 0x120, vec![0x05, 4, b'H', b'D', b'M', b'V']),
                (
                    0x06,
                    0x121,
                    vec![0x59, 8, b'p', b'o', b'r', 0x10, 0, 1, 0, 0],
                ),
            ],
        ),
    );
    b.packet(0x1fff, false, &[0xff; 184], None, false);
    let d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.streams().len(), 3);
    assert_eq!(d.streams()[1].kind, StreamKind::Subtitle);
    assert_eq!(d.streams()[1].codec, Codec::Pgs);
    assert_eq!(d.streams()[2].kind, StreamKind::Subtitle);
    assert_eq!(d.streams()[2].codec, Codec::DvbSub);
    assert_eq!(d.streams()[2].language.as_deref(), Some("por"));
}

fn mapped(stream_type: u8, descriptors: &[u8]) -> (StreamKind, Codec) {
    stream_map(stream_type, descriptors, None).expect("stream type is supported")
}

fn registration_descriptor(tag: &[u8; 4]) -> Vec<u8> {
    let mut out = vec![0x05, 4];
    out.extend_from_slice(tag);
    out
}

#[test]
fn private_stream_descriptors_select_the_codec_in_order() {
    assert_eq!(mapped(0x06, &[0x6a, 1, 0]), (StreamKind::Audio, Codec::Ac3));
    assert_eq!(
        mapped(0x06, &[0x7a, 1, 0]),
        (StreamKind::Audio, Codec::Eac3)
    );
    assert_eq!(mapped(0x06, &[0x7b, 1, 0]), (StreamKind::Audio, Codec::Dts));
    assert_eq!(
        mapped(0x06, &[0x59, 8, b'p', b'o', b'r', 0x10, 0, 1, 0, 0]),
        (StreamKind::Subtitle, Codec::DvbSub)
    );
    assert_eq!(
        mapped(0x06, &[0x56, 5, 0, 0, 0, 0, 0]),
        (StreamKind::Subtitle, Codec::Other("dvb_teletext".into()))
    );
    assert_eq!(
        mapped(0x06, &[0x52, 1, 0x30, 0xfd, 3, 0, 8, 0]),
        (StreamKind::Subtitle, Codec::Other("arib_caption".into()))
    );
    assert_eq!(
        mapped(0x06, &[0xfd, 3, 0, 0x12, 0]),
        (StreamKind::Subtitle, Codec::Other("arib_caption".into()))
    );
    for (tag, expected) in [
        (b"AC-3", Codec::Ac3),
        (b"EAC3", Codec::Eac3),
        (b"DTS1", Codec::Dts),
        (b"DTS2", Codec::Dts),
        (b"DTS3", Codec::Dts),
        (b"HEVC", Codec::Hevc),
        (b"Opus", Codec::Opus),
        (b"VC-1", Codec::Vc1),
        (b"BSSD", Codec::Other("s302m".into())),
    ] {
        assert_eq!(
            mapped(0x06, &registration_descriptor(tag)).1,
            expected,
            "{tag:?}"
        );
    }
    // The first descriptor that names a codec wins, as in FFmpeg.
    let mut both = vec![0x6a, 1, 0];
    both.extend_from_slice(&registration_descriptor(b"BSSD"));
    assert_eq!(mapped(0x06, &both).1, Codec::Ac3);
    let mut reverse = registration_descriptor(b"BSSD");
    reverse.extend_from_slice(&[0x6a, 1, 0]);
    assert_eq!(mapped(0x06, &reverse).1, Codec::Other("s302m".into()));
}

#[test]
fn atsc_and_bluray_stream_types_keep_their_codecs() {
    assert_eq!(mapped(0x81, &[]), (StreamKind::Audio, Codec::Ac3));
    assert_eq!(mapped(0x87, &[]), (StreamKind::Audio, Codec::Eac3));
    let hdmv = registration_descriptor(b"HDMV");
    assert_eq!(
        mapped(0x80, &hdmv),
        (StreamKind::Audio, Codec::Other("pcm_bluray".into()))
    );
    assert_eq!(mapped(0x82, &hdmv), (StreamKind::Audio, Codec::Dts));
    assert_eq!(mapped(0x83, &hdmv), (StreamKind::Audio, Codec::TrueHd));
    assert_eq!(mapped(0x85, &hdmv), (StreamKind::Audio, Codec::Dts));
    assert_eq!(mapped(0x86, &hdmv), (StreamKind::Audio, Codec::Dts));
    assert_eq!(mapped(0x90, &hdmv), (StreamKind::Subtitle, Codec::Pgs));
    assert_eq!(
        stream_map(0x90, &[], Some(*b"HDMV")).unwrap(),
        (StreamKind::Subtitle, Codec::Pgs)
    );
}

#[test]
fn a_second_pmt_entry_for_the_same_pid_remaps_the_codec() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(
            0,
            &[
                (0x04, AUDIO_PID, vec![0x0a, 3, b'e', b'n', b'g']),
                (0x06, AUDIO_PID, vec![0x6a, 1, 0]),
            ],
        ),
    );
    let frame = ac3_frame();
    let mut payload = Vec::new();
    payload.extend_from_slice(&frame);
    payload.extend_from_slice(&frame);
    payload.extend_from_slice(&frame);
    b.pes_packet(AUDIO_PID, 0xbd, &payload, Some(90_000), None, true);
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.streams().len(), 1);
    assert_eq!(d.streams()[0].codec, Codec::Ac3);
    assert_eq!(d.streams()[0].language.as_deref(), Some("eng"));
    let mut packets = Vec::new();
    while let Some(packet) = d.read_packet().unwrap() {
        packets.push(packet);
    }
    assert_eq!(packets.len(), 3);
    for (i, packet) in packets.iter().enumerate() {
        assert_eq!(packet.data.len(), 1792);
        assert_eq!(packet.pts, Some(90_000 + i as i64 * 2880));
    }
}

#[test]
fn dvb_subtitle_pes_prefix_is_removed_and_segments_are_concatenated() {
    let mut b = Builder::new(false);
    b.psi(0, &pat(PMT_PID));
    b.psi(
        PMT_PID,
        &pmt(
            0,
            &[(
                0x06,
                AUDIO_PID,
                vec![0x59, 8, b'p', b'o', b'r', 0x10, 0, 1, 0, 0],
            )],
        ),
    );
    let payload = [
        0x20, 0x00, 0x0f, 0x10, 0x00, 0x01, 0x00, 0x02, 0x0f, 0x20, 0x0f, 0x80, 0x00, 0x01, 0x00,
        0x00, 0xff,
    ];
    b.pes_packet(AUDIO_PID, 0xbd, &payload, Some(90_000), None, true);
    let mut d = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(d.streams()[0].codec, Codec::DvbSub);
    let packet = d.read_packet().unwrap().expect("subtitle packet");
    assert_eq!(packet.data, payload[2..16]);
}

/// Bytes from a fixed linear congruential generator, standing in for compressed audio.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x5250_5654_5331_u64;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as u8
        })
        .collect()
}

fn sniff(bytes: &[u8]) -> bool {
    let path = std::env::temp_dir().join(format!(
        "rpv-ts-sniff-{}-{}",
        std::process::id(),
        bytes.len()
    ));
    std::fs::write(&path, bytes).unwrap();
    let result = is_transport_stream(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    result
}

#[test]
fn a_few_aligned_sync_bytes_in_other_data_are_not_a_transport_stream() {
    // An MP3 once opened as a transport stream: three or more 0x47 bytes with plausible
    // headers, 188 bytes apart, inside half a megabyte of compressed audio.
    for run in [3, 5, 8] {
        let mut bytes = noise(512 << 10);
        for k in 0..run {
            bytes[70_000 + k * PACKET..][..4].copy_from_slice(&[SYNC, 0x01, 0x00, 0x10]);
        }
        // The lenient resynchronisation search of the demuxer itself still finds them.
        assert!(detect(&mut Reader::new(Input::memory(bytes.clone()))).is_ok());
        assert!(!sniff(&bytes), "{run} syncs");
    }
    assert!(!sniff(&noise(4096)));
    assert!(!sniff(&[SYNC; 100]));
}

#[test]
fn real_packet_runs_are_a_transport_stream_in_every_wrapper() {
    for m2ts in [false, true] {
        let mut b = base_builder(m2ts);
        for frame in 0..30 {
            b.pes_packet(
                VIDEO_PID,
                0xe0,
                &h264_frame(frame % 10 == 0),
                Some(90_000 + frame * 3600),
                None,
                false,
            );
        }
        assert!(sniff(&b.out), "m2ts {m2ts}");
        // Behind junk, and stretched to 204-byte packets.
        let mut prefixed = noise(511);
        prefixed.extend_from_slice(&b.out);
        assert!(sniff(&prefixed), "prefixed m2ts {m2ts}");
        if !m2ts {
            let dvhs: Vec<u8> = b
                .out
                .as_chunks::<PACKET>()
                .0
                .iter()
                .flat_map(|packet| [&packet[..], &[0xff; 16]].concat())
                .collect();
            assert!(sniff(&dvhs));
        }
    }
}

#[test]
fn pcr_90khz_base_is_not_divided_by_300() {
    let mut b = base_builder(false);
    // 10 seconds in 90 kHz ticks: 900_000 -> 1_800_000 (PCR-only clock, PES without PTS).
    b.packet(VIDEO_PID, false, &[], Some(900_000), false);
    let mid = b.out.len() as u64;
    b.pes_packet(VIDEO_PID, 0xe0, &h264_frame(true), None, None, true);
    let end_pcr = b.out.len() as u64;
    b.packet(VIDEO_PID, false, &[], Some(1_800_000), false);
    let mut demux = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(demux.timestamp_at(0), Some(900_000));
    assert_eq!(demux.timestamp_at(end_pcr), Some(1_800_000));
    assert_eq!(demux.refine(0, 1_350_000), demux.probe_start.unwrap().0);
    assert!(demux.refine(0, 1_800_000) >= mid);
    // 5 packets total, 2-packet span between 900_000 and 1_800_000 (10 s) -> 25 s extrapolated
    // (the old `pcr / 300` bug produced 0.083 s).
    let dur = demux
        .duration()
        .expect("duration from 90 kHz PCR")
        .as_secs_f64();
    assert!((dur - 25.0).abs() < 0.05, "expected 25.0s, got {dur}s");
}

#[test]
fn exact_14_byte_pes_header_extracts_pts() {
    let mut b = base_builder(false);
    // Adaptation field of 169 bytes leaves exactly 14 bytes of payload (9-byte PES + 5-byte PTS).
    let mut pes = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5];
    let pts = 90_000i64;
    pes.push(0x21 | (((pts >> 30) & 7) << 1) as u8);
    pes.push(((pts >> 22) & 0xff) as u8);
    pes.push(1 | (((pts >> 15) & 0x7f) << 1) as u8);
    pes.push(((pts >> 7) & 0xff) as u8);
    pes.push(1 | ((pts & 0x7f) << 1) as u8);
    assert_eq!(pes.len(), 14);
    b.packet(VIDEO_PID, true, &pes, None, true);
    b.packet(VIDEO_PID, false, &h264_frame(true), None, false);
    let demux = TsDemuxer::from_bytes(b.out).unwrap();
    assert_eq!(demux.first_pts.get(&VIDEO_PID), Some(&pts));
}

#[test]
fn audio_splitter_survives_pes_boundary_and_false_sync() {
    // 48 kHz AC-3 192 kbps (fscod=0, frmsizecod=20 -> 768 bytes).
    let mut ac3 = vec![0x22; 768];
    ac3[..5].copy_from_slice(&[0x0b, 0x77, 0x00, 0x00, 0x14]);

    // Split across PES boundary leaving 2 sync bytes at end of first PES.
    let mut s = split::Splitter::new(split::Kind::Ac3);
    let mut out = Vec::new();
    s.feed(&ac3[..2], Some(9000), Some(9000), &mut out);
    assert!(out.is_empty());
    s.feed(&ac3[2..], None, None, &mut out);
    s.feed(&ac3, Some(11_880), Some(11_880), &mut out);
    s.finish(&mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].0, ac3);
    assert_eq!(out[1].0, ac3);

    // False sync inside junk before two real AC-3 frames must not wedge forever.
    let mut s = split::Splitter::new(split::Kind::Ac3);
    let mut out = Vec::new();
    let mut bogus = vec![0x0b, 0x77, 0x00, 0x00, 0x14];
    bogus.resize(32, 0xaa);
    bogus.extend_from_slice(&ac3);
    bogus.extend_from_slice(&ac3);
    s.feed(&bogus, Some(9000), Some(9000), &mut out);
    s.finish(&mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].0, ac3);
    assert_eq!(out[1].0, ac3);
}

#[test]
fn au_splitter_caps_unbounded_accumulation() {
    let mut s = au::Splitter::new(false);
    let mut out = Vec::new();
    let chunk = vec![0xaa; 8 << 20];
    for _ in 0..6 {
        s.feed(&chunk, Some(9000), Some(9000), &mut out);
    }
    s.finish(&mut out);
    // The accumulated junk stayed bounded under 32 MiB.
    assert!(out.iter().all(|(d, _, _)| d.len() <= 32 << 20));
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
    let mut s = split::Splitter::new(split::Kind::Ac3);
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
