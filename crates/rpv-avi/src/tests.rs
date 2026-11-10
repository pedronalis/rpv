use super::*;
use rpv_core::{Demuxer, SeekMode};
use std::time::Duration;

fn u16le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}
fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}
fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len() + 1);
    out.extend_from_slice(id);
    out.extend_from_slice(&u32le(data.len() as u32));
    out.extend_from_slice(data);
    if data.len() & 1 == 1 {
        out.push(0);
    }
    out
}
fn list(kind: &[u8; 4], children: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(kind);
    body.extend_from_slice(children);
    chunk(b"LIST", &body)
}

struct Spec {
    index: bool,
    absolute: bool,
    video_frames: usize,
    audio: bool,
    /// One audio chunk with this many bytes is written instead of one per video frame.
    big_pcm: Option<usize>,
    /// This video frame is written as an empty chunk (the index skips it, its time slot stays).
    empty_video: Option<usize>,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            index: true,
            absolute: false,
            video_frames: 5,
            audio: true,
            big_pcm: None,
            empty_video: None,
        }
    }
}

fn strh(
    kind: &[u8; 4],
    handler: &[u8; 4],
    scale: u32,
    rate: u32,
    length: u32,
    sample: u32,
) -> Vec<u8> {
    let mut b = vec![0u8; 56];
    b[0..4].copy_from_slice(kind);
    b[4..8].copy_from_slice(handler);
    b[20..24].copy_from_slice(&u32le(scale));
    b[24..28].copy_from_slice(&u32le(rate));
    b[28..32].copy_from_slice(&u32le(0));
    b[32..36].copy_from_slice(&u32le(length));
    b[44..48].copy_from_slice(&u32le(sample));
    b
}

fn bitmap(width: u32, height: u32) -> Vec<u8> {
    let mut b = vec![0u8; 40];
    b[0..4].copy_from_slice(&u32le(40));
    b[4..8].copy_from_slice(&u32le(width));
    b[8..12].copy_from_slice(&u32le(height));
    b[12..14].copy_from_slice(&u16le(1));
    b[14..16].copy_from_slice(&u16le(24));
    b[20..24].copy_from_slice(&u32le(width * height * 3));
    b
}

fn wave() -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[0..2].copy_from_slice(&u16le(1));
    b[2..4].copy_from_slice(&u16le(1));
    b[4..8].copy_from_slice(&u32le(8000));
    b[8..12].copy_from_slice(&u32le(16000));
    b[12..14].copy_from_slice(&u16le(2));
    b[14..16].copy_from_slice(&u16le(16));
    b
}

fn avih(streams: u32, frames: u32, index: bool) -> Vec<u8> {
    let mut b = vec![0u8; 56];
    b[0..4].copy_from_slice(&u32le(100_000));
    b[12..16].copy_from_slice(&u32le(if index { 0x10 } else { 0 }));
    b[16..20].copy_from_slice(&u32le(frames));
    b[24..28].copy_from_slice(&u32le(streams));
    b[32..36].copy_from_slice(&u32le(2));
    b[36..40].copy_from_slice(&u32le(2));
    b
}

fn build(spec: &Spec) -> Vec<u8> {
    let mut hdrl = Vec::new();
    hdrl.extend(chunk(
        b"avih",
        &avih(
            if spec.audio { 2 } else { 1 },
            spec.video_frames as u32,
            spec.index,
        ),
    ));
    let mut vstrl = Vec::new();
    vstrl.extend(chunk(
        b"strh",
        &strh(b"vids", b"raw ", 1, 10, spec.video_frames as u32, 0),
    ));
    vstrl.extend(chunk(b"strf", &bitmap(2, 2)));
    hdrl.extend(list(b"strl", &vstrl));
    if spec.audio {
        let mut astrl = Vec::new();
        let samples = spec
            .big_pcm
            .map_or((spec.video_frames * 8) as u32, |n| (n / 2) as u32);
        astrl.extend(chunk(
            b"strh",
            &strh(b"auds", b"\x01\0\0\0", 1, 8000, samples, 2),
        ));
        astrl.extend(chunk(b"strf", &wave()));
        hdrl.extend(list(b"strl", &astrl));
    }
    let hdrl = list(b"hdrl", &hdrl);

    // Build chunks without the index first, remembering where each chunk starts.
    let mut movi_body = b"movi".to_vec();
    let mut index_entries: Vec<([u8; 4], u64, u32)> = Vec::new();
    for frame in 0..spec.video_frames {
        let header_at = 12 + hdrl.len() as u64 + 8 + movi_body.len() as u64;
        let data: &[u8] = if spec.empty_video == Some(frame) {
            &[]
        } else {
            &[frame as u8, 1, 2, 3]
        };
        index_entries.push((*b"00dc", header_at, data.len() as u32));
        movi_body.extend(chunk(b"00dc", data));
        if spec.audio {
            match spec.big_pcm {
                Some(size) if frame == 2 => {
                    let header_at = 12 + hdrl.len() as u64 + 8 + movi_body.len() as u64;
                    let data = vec![0u8; size];
                    index_entries.push((*b"01wb", header_at, data.len() as u32));
                    movi_body.extend(chunk(b"01wb", &data));
                }
                Some(_) | None => {
                    let header_at = 12 + hdrl.len() as u64 + 8 + movi_body.len() as u64;
                    let data = vec![0u8; 16];
                    index_entries.push((*b"01wb", header_at, data.len() as u32));
                    movi_body.extend(chunk(b"01wb", &data));
                }
            }
        }
    }
    let movi = chunk(b"LIST", &movi_body);
    let movi_list = 12 + hdrl.len() as u64;
    let mut body = Vec::new();
    body.extend_from_slice(b"AVI ");
    body.extend_from_slice(&hdrl);
    body.extend_from_slice(&movi);

    if spec.index {
        let mut idx = Vec::new();
        for (tag, header_at, len) in &index_entries {
            let pos = if spec.absolute {
                *header_at
            } else {
                header_at - (movi_list + 4)
            };
            idx.extend_from_slice(tag);
            idx.extend_from_slice(&u32le(0x10));
            idx.extend_from_slice(&u32le(pos as u32));
            idx.extend_from_slice(&u32le(*len));
        }
        body.extend(chunk(b"idx1", &idx));
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&u32le(body.len() as u32));
    out.extend_from_slice(&body);
    out
}

fn collect(data: Vec<u8>) -> (AviDemuxer, Vec<Packet>) {
    let mut demux = AviDemuxer::from_bytes(data).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet);
    }
    (demux, packets)
}

#[test]
fn streams_and_relative_index_are_read() {
    let (demux, packets) = collect(build(&Spec::default()));
    assert_eq!(demux.streams().len(), 2);
    let video = &demux.streams()[0];
    assert_eq!(video.kind, StreamKind::Video);
    assert_eq!(video.codec, Codec::Other("rawvideo".into()));
    assert_eq!(video.time_base, Rational { num: 1, den: 10 });
    assert_eq!((video.width, video.height), (2, 2));
    let audio = &demux.streams()[1];
    assert_eq!(audio.kind, StreamKind::Audio);
    assert_eq!(audio.codec, Codec::Pcm);
    assert_eq!(audio.time_base, Rational { num: 1, den: 8000 });
    assert_eq!(audio.sample_rate, 8000);
    assert_eq!(audio.channels, 1);
    assert_eq!(packets.len(), 10, "five video and five audio packets");
    assert_eq!(packets[0].stream, 0);
    assert_eq!((packets[0].pts, packets[0].dts), (Some(0), Some(0)));
    assert_eq!(packets[1].stream, 1);
    assert_eq!((packets[1].pts, packets[1].dts), (Some(0), Some(0)));
    assert_eq!(packets[2].dts, Some(1));
    assert_eq!(packets[3].dts, Some(8), "PCM dts counts samples");
    assert_eq!(packets[0].duration, Some(1));
    assert_eq!(packets[1].duration, Some(8));
}

#[test]
fn absolute_idx1_offsets_give_the_same_packets() {
    let relative = build(&Spec::default());
    let absolute = build(&Spec {
        absolute: true,
        ..Spec::default()
    });
    let (_, a) = collect(relative);
    let (_, b) = collect(absolute);
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(
            (x.stream, x.pts, x.dts, x.data.len()),
            (y.stream, y.pts, y.dts, y.data.len())
        );
    }
}

#[test]
fn absent_index_still_reads_and_seek_scans() {
    let (mut demux, packets) = collect(build(&Spec {
        index: false,
        ..Spec::default()
    }));
    assert_eq!(packets.len(), 10);
    demux
        .seek(Duration::from_millis(200), SeekMode::Keyframe)
        .unwrap();
    assert!(demux.read_packet().unwrap().is_some());
}

#[test]
fn pcm_is_split_in_1024_sample_packets() {
    let (_, packets) = collect(build(&Spec {
        video_frames: 5,
        big_pcm: Some(4096),
        ..Spec::default()
    }));
    let audio: Vec<_> = packets.iter().filter(|p| p.stream == 1).collect();
    // Two ordinary 8-sample chunks before the big one, then two 1024-sample packets, then
    // two ordinary chunks after it.
    assert_eq!(audio.len(), 6);
    assert_eq!(audio[1].data.len(), 16);
    assert_eq!(audio[2].data.len(), 2048);
    assert_eq!(audio[3].data.len(), 2048);
    assert_eq!(audio[2].dts, Some(16));
    assert_eq!(audio[3].dts, Some(1040));
}

#[test]
fn truncated_final_chunk_yields_a_partial_packet() {
    let mut data = build(&Spec {
        video_frames: 3,
        audio: false,
        index: false,
        ..Spec::default()
    });
    // Cut 2 bytes off the last video chunk's four-byte payload. The RIFF size still
    // declares the whole chunk, like a file cut while downloading.
    data.truncate(data.len() - 2);
    let (_, packets) = collect(data);
    assert_eq!(packets.len(), 3);
    assert_eq!(packets[2].data.len(), 2);
}

#[test]
fn broken_scale_and_rate_fall_back_to_the_frame_period() {
    let spec = Spec {
        video_frames: 1,
        audio: false,
        ..Spec::default()
    };
    let mut data = build(&spec);
    // strh is inside hdrl at a stable offset for this tiny file; find the scale field.
    let strh_at = data.windows(4).position(|w| w == b"strh").unwrap();
    data[strh_at + 8 + 20..strh_at + 8 + 28].fill(0);
    let demux = AviDemuxer::from_bytes(data).unwrap();
    assert_eq!(demux.streams()[0].time_base, Rational { num: 1, den: 10 });
}

#[test]
fn seek_lands_on_the_previous_keyframe() {
    let (mut demux, _) = collect(build(&Spec {
        video_frames: 20,
        audio: false,
        ..Spec::default()
    }));
    demux
        .seek(Duration::from_millis(120), SeekMode::Keyframe)
        .unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert!(packet.dts.unwrap() <= 1);
}

#[test]
fn mpeg4_picture_header_classifies_keys_even_when_an_index_disagrees() {
    let mut data = build(&Spec {
        audio: false,
        video_frames: 3,
        ..Spec::default()
    });
    let at = data.windows(4).position(|w| w == b"strf").unwrap();
    data[at + 8 + 16..at + 8 + 20].copy_from_slice(b"xvid");
    let mut demux = AviDemuxer::from_bytes(data).unwrap();
    let payloads = [
        vec![0, 0, 1, 0xb6, 0x16, 0x4f],
        vec![0, 0, 1, 0xb6, 0x80],
        vec![0, 0, 1, 0xb6, 0x40],
    ];
    for (i, data) in payloads.into_iter().enumerate() {
        demux.emit(0, data, i as i64, 1, i != 0, false).unwrap();
    }
    let flags: Vec<_> = demux.queue.iter().map(|p| p.keyframe).collect();
    assert_eq!(flags, vec![true, false, false]);
}

fn mpeg4_wrong_index_fixture() -> Vec<u8> {
    let mut hdrl = chunk(b"avih", &avih(1, 3, true));
    let mut stream = chunk(b"strh", &strh(b"vids", b"xvid", 1, 10, 3, 0));
    let mut format = bitmap(2, 2);
    format[16..20].copy_from_slice(b"xvid");
    stream.extend(chunk(b"strf", &format));
    hdrl.extend(list(b"strl", &stream));
    let hdrl = list(b"hdrl", &hdrl);
    let movi_at = 12 + hdrl.len() + 8;
    let mut movi = b"movi".to_vec();
    let mut idx = Vec::new();
    for (i, kind) in [0, 0x40, 0].into_iter().enumerate() {
        let offset = movi.len();
        let payload = [0, 0, 1, 0xb6, kind];
        movi.extend(chunk(b"00dc", &payload));
        idx.extend_from_slice(b"00dc");
        idx.extend_from_slice(&u32le(if i == 1 { 0x10 } else { 0 }));
        idx.extend_from_slice(&u32le(offset as u32));
        idx.extend_from_slice(&u32le(payload.len() as u32));
    }
    let mut body = b"AVI ".to_vec();
    body.extend(hdrl);
    body.extend(chunk(b"LIST", &movi));
    body.extend(chunk(b"idx1", &idx));
    let data = chunk(b"RIFF", &body);
    assert_eq!(&data[movi_at..movi_at + 4], b"movi");
    data
}

#[test]
fn mpeg4_seek_uses_picture_keys_in_both_indexed_modes() {
    let data = mpeg4_wrong_index_fixture();
    for ni in [false, true] {
        let mut demux = AviDemuxer::from_bytes(data.clone()).unwrap();
        demux.non_interleaved = ni;
        for (ms, want) in [(120, 0), (0, 0), (220, 2)] {
            demux
                .seek(Duration::from_millis(ms), SeekMode::Keyframe)
                .unwrap();
            let packet = demux.read_packet().unwrap().unwrap();
            assert_eq!(packet.dts, Some(want), "NI={ni} seek={ms}");
            assert!(packet.keyframe);
        }
    }
}

#[test]
fn an_adversarial_mpeg4_index_has_a_bounded_seek_cost() {
    for ni in [false, true] {
        let mut demux = AviDemuxer::from_bytes(mpeg4_wrong_index_fixture()).unwrap();
        demux.non_interleaved = ni;
        let p = demux.tracks[0].index[1];
        demux.tracks[0].index = (0..4097)
            .map(|i| IndexEntry { timestamp: i, ..p })
            .collect();
        assert!(
            matches!(
                demux.seek(Duration::from_secs(1000), SeekMode::Keyframe),
                Err(Error::Invalid(_))
            ),
            "NI={ni} unbounded key scan accepted"
        );
    }
}

#[test]
fn non_interleaved_read_ends_when_the_index_skips_a_frame() {
    // An empty chunk leaves a gap in the video index timestamps. The non-interleaved
    // reader used to rewind to the entry before the gap and return it forever.
    let mut demux = AviDemuxer::from_bytes(build(&Spec {
        video_frames: 6,
        audio: false,
        empty_video: Some(2),
        ..Spec::default()
    }))
    .unwrap();
    demux.non_interleaved = true;
    let mut packets = 0;
    while demux.read_packet().unwrap().is_some() {
        packets += 1;
        assert!(packets <= 100, "the demuxer never reached end of file");
    }
    assert_eq!(packets, 5, "six frames minus the empty one");
}

#[test]
fn non_interleaved_read_ends_when_the_file_is_cut_inside_an_indexed_chunk() {
    // The index still lists chunks the truncated file no longer holds. A track that owed
    // bytes of such a chunk was never retired and the reader spun without a packet.
    let data = build(&Spec::default());
    let idx1 = 8 + 16 * 10;
    let cut = (data.len() - idx1 - 8) as u64;
    let mut demux = AviDemuxer::from_bytes(data).unwrap();
    demux.non_interleaved = true;
    demux.input.len = cut;
    let mut packets = 0;
    while demux.read_packet().unwrap().is_some() {
        packets += 1;
        assert!(packets <= 100, "the demuxer never reached end of file");
    }
    assert!(packets >= 9, "everything before the cut is still read");
}
