//! Synthetic Ogg streams that pin down lacing, chained and multiplexed links and granule timing.
use super::*;
use std::time::{Duration, Instant};

fn page(serial: u32, sequence: u32, flags: u8, granule: i64, packets: &[&[u8]]) -> Vec<u8> {
    let mut segments = Vec::new();
    let mut body = Vec::new();
    for packet in packets {
        let mut left = packet.len();
        while left >= 255 {
            segments.push(255);
            left -= 255;
        }
        segments.push(left as u8);
        body.extend_from_slice(packet);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(segments.len() as u8);
    out.extend_from_slice(&segments);
    out.extend_from_slice(&body);
    let crc = crc32(&out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    out
}

fn partial_page(serial: u32, sequence: u32, flags: u8, granule: i64, body: &[u8]) -> Vec<u8> {
    let mut segments = vec![255; body.len() / 255];
    assert_eq!(body.len() % 255, 0);
    assert!(!segments.is_empty());
    let mut out = Vec::new();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(segments.len() as u8);
    out.append(&mut segments);
    out.extend_from_slice(body);
    let crc = crc32(&out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    out
}

fn opus_head() -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(2);
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

fn opus_tags() -> Vec<u8> {
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

#[test]
fn opus_preskip_and_granule_are_applied() {
    let head = opus_head();
    let tags = opus_tags();
    let first = [0x08u8, 1, 2];
    let second = [0x08u8, 3, 4];
    let file = [
        page(7, 0, FLAG_BOS, 0, &[&head]),
        page(7, 1, 0, 0, &[&tags]),
        page(7, 2, FLAG_EOS, 1920, &[&first, &second]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.streams().len(), 1);
    let info = &demux.streams()[0];
    assert_eq!(info.codec, Codec::Opus);
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.channels, 2);
    assert_eq!(
        info.time_base,
        Rational {
            num: 1,
            den: 48_000
        }
    );
    assert_eq!(info.extradata, head);
    let a = demux.read_packet().unwrap().unwrap();
    let b = demux.read_packet().unwrap().unwrap();
    assert_eq!((a.pts, a.dts, a.data.len()), (Some(-312), Some(-312), 3));
    assert_eq!((b.pts, b.dts, b.data.len()), (Some(648), Some(648), 3));
    assert!(demux.read_packet().unwrap().is_none());
    assert_eq!(demux.duration(), Some(Duration::from_millis(40)));
}

#[test]
fn packet_split_over_two_pages_keeps_its_start() {
    let head = opus_head();
    let tags = opus_tags();
    let packet = vec![0x08u8; 300];
    let file = [
        page(9, 0, FLAG_BOS, 0, &[&head]),
        page(9, 1, 0, 0, &[&tags]),
        partial_page(9, 2, 0, 0, &packet[..255]),
        page(9, 3, FLAG_CONT | FLAG_EOS, 960, &[&packet[255..]]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(packet.data.len(), 300);
    assert_eq!(packet.pts, Some(-312));
}

#[test]
fn chained_links_continue_the_timeline() {
    let head = opus_head();
    let tags = opus_tags();
    let first = [0x08u8, 1];
    let second = [0x08u8, 2];
    let file = [
        page(1, 0, FLAG_BOS, 0, &[&head]),
        page(1, 1, 0, 0, &[&tags]),
        page(1, 2, FLAG_EOS, 960, &[&first]),
        page(2, 0, FLAG_BOS, 0, &[&head]),
        page(2, 1, 0, 0, &[&tags]),
        page(2, 2, FLAG_EOS, 960, &[&second]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.streams().len(), 1);
    let a = demux.read_packet().unwrap().unwrap();
    let b = demux.read_packet().unwrap().unwrap();
    assert_eq!(a.pts, Some(-312));
    assert_eq!(b.pts, Some(336));
}

#[test]
fn multiplexed_streams_are_not_mistaken_for_a_chain() {
    let head = opus_head();
    let tags = opus_tags();
    let one = [0x08u8, 1];
    let two = [0x08u8, 2];
    let file = [
        page(11, 0, FLAG_BOS, 0, &[&head]),
        page(22, 0, FLAG_BOS, 0, &[&head]),
        page(11, 1, 0, 0, &[&tags]),
        page(22, 1, 0, 0, &[&tags]),
        page(11, 2, FLAG_EOS, 960, &[&one]),
        page(22, 2, FLAG_EOS, 960, &[&two]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.streams().len(), 2);
    let mut streams = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        streams.push(packet.stream);
    }
    assert_eq!(streams, vec![0, 1]);
}

#[test]
fn bad_crc_page_is_skipped_and_the_next_page_plays() {
    let head = opus_head();
    let tags = opus_tags();
    let first = [0x08u8, 1];
    let second = [0x08u8, 2];
    let mut file = [
        page(3, 0, FLAG_BOS, 0, &[&head]),
        page(3, 1, 0, 0, &[&tags]),
        page(3, 2, 0, 960, &[&first]),
        page(3, 3, FLAG_EOS, 1920, &[&second]),
    ]
    .concat();
    let last = page(3, 3, FLAG_EOS, 1920, &[&second]);
    let at = file.len() - last.len() + 28;
    file[at] ^= 0xff;
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert!(demux.read_packet().unwrap().is_some());
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn vorbis_header_layouts_both_split() {
    let headers = [vec![1u8; 30], vec![3u8; 44], vec![5u8; 400]];
    let xiph = xiph_extradata(&headers);
    let split = vorbis::split_headers(&xiph).unwrap();
    assert_eq!(split[0], &headers[0][..]);
    assert_eq!(split[1], &headers[1][..]);
    assert_eq!(split[2], &headers[2][..]);
    let chained = chained_extradata(&headers);
    let split = vorbis::split_headers(&chained).unwrap();
    assert_eq!(split[2].len(), 400);
}

#[test]
fn seek_finds_a_later_granule() {
    let head = opus_head();
    let tags = opus_tags();
    let mut file = [
        page(5, 0, FLAG_BOS, 0, &[&head]),
        page(5, 1, 0, 0, &[&tags]),
    ]
    .concat();
    for n in 0..40u32 {
        let packet = [0x08u8, n as u8];
        file.extend(page(
            5,
            n + 2,
            if n == 39 { FLAG_EOS } else { 0 },
            (n as i64 + 1) * 960,
            &[&packet],
        ));
    }
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    demux
        .seek(Duration::from_millis(500), SeekMode::Exact)
        .unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    assert!(packet.pts.unwrap_or(0) >= 500 * 48 - 960);
}

#[test]
#[ignore = "600-second deterministic mutation campaign"]
fn mutation_campaign() {
    const SEED: u64 = 0x5250564f47473031;
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .or_else(|_| std::env::var("RPV_FUZZ_SECONDS"))
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate");
    let mut corpus = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("ogg" | "ogv" | "opus")
            ) && let Ok(bytes) = std::fs::read(&path)
                && bytes.len() < 1 << 20
            {
                corpus.push(bytes);
            }
        }
    }
    if corpus.is_empty() {
        return;
    }
    let mut state = SEED;
    fn next(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    let started = Instant::now();
    let mut count = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        let mut data = corpus[(next(&mut state) % corpus.len() as u64) as usize].clone();
        for _ in 0..1 + next(&mut state) % 16 {
            let at = (next(&mut state) as usize) % data.len();
            data[at] = next(&mut state) as u8;
        }
        if count.is_multiple_of(7) && data.len() > 32 {
            data.truncate((next(&mut state) as usize) % data.len());
        }
        count += 1;
        if count.is_multiple_of(1000) {
            eprintln!("ogg fuzz: {count} mutations");
        }
        if let Ok(mut demux) = OggDemuxer::from_bytes(data) {
            for _ in 0..64 {
                match demux.read_packet() {
                    Ok(Some(_)) => (),
                    _ => break,
                }
            }
            let _ = demux.seek(Duration::from_secs(next(&mut state) % 30), SeekMode::Exact);
        }
    }
    println!("ogg fuzz: seed {SEED:#x}, {count} mutations in {seconds}s");
}

fn opus_head_ch(channels: u8) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(channels);
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

#[test]
fn chained_parameter_change_is_signaled_to_the_player() {
    let head = opus_head();
    let mono = opus_head_ch(1);
    let tags = opus_tags();
    let first = [0x08u8, 1];
    let second = [0x08u8, 2];
    let file = [
        page(1, 0, FLAG_BOS, 0, &[&head]),
        page(1, 1, 0, 0, &[&tags]),
        page(1, 2, FLAG_EOS, 960, &[&first]),
        page(2, 0, FLAG_BOS, 0, &[&mono]),
        page(2, 1, 0, 0, &[&tags]),
        page(2, 2, FLAG_EOS, 960, &[&second]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.link_count(), 2);
    assert_eq!(demux.streams().len(), 2);
    assert_eq!(demux.streams()[0].channels, 2);
    assert_eq!(demux.streams()[1].channels, 1);
    let a = demux.read_packet().unwrap().unwrap();
    assert_eq!(a.stream, 0);
    assert!(demux.packet_extradata().is_none());
    let b = demux.read_packet().unwrap().unwrap();
    assert_eq!(b.stream, 1);
    let extradata = demux.packet_extradata().expect("new link extradata");
    assert_eq!(extradata, mono);
    assert_eq!(b.pts, Some(336));
    assert_eq!(demux.duration(), Some(Duration::from_millis(27)));
}

#[test]
fn seek_crosses_each_chained_link() {
    let head = opus_head();
    let mono = opus_head_ch(1);
    let tags = opus_tags();
    let mut file = [
        page(1, 0, FLAG_BOS, 0, &[&head]),
        page(1, 1, 0, 0, &[&tags]),
    ]
    .concat();
    for n in 0..20u32 {
        let packet = [0x08u8, n as u8];
        file.extend(page(
            1,
            n + 2,
            if n == 19 { FLAG_EOS } else { 0 },
            (n as i64 + 1) * 960,
            &[&packet],
        ));
    }
    file.extend(
        [
            page(2, 0, FLAG_BOS, 0, &[&mono]),
            page(2, 1, 0, 0, &[&tags]),
        ]
        .concat(),
    );
    for n in 0..20u32 {
        let packet = [0x08u8, 100 + n as u8];
        file.extend(page(
            2,
            n + 2,
            if n == 19 { FLAG_EOS } else { 0 },
            (n as i64 + 1) * 960,
            &[&packet],
        ));
    }
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.link_count(), 2);
    demux
        .seek(Duration::from_millis(600), SeekMode::Exact)
        .unwrap();
    let later = demux.read_packet().unwrap().unwrap();
    assert_eq!(later.stream, 1);
    assert!(later.pts.unwrap_or(0) >= 28_800, "{later:?}");
    demux
        .seek(Duration::from_millis(200), SeekMode::Exact)
        .unwrap();
    let earlier = demux.read_packet().unwrap().unwrap();
    assert_eq!(earlier.stream, 0);
    assert!(earlier.pts.unwrap_or(0) >= 9_600, "{earlier:?}");
}

#[test]
fn packet_segment_tracks_same_parameters_and_survives_seeking() {
    let head = opus_head();
    let tags = opus_tags();
    let data = [0x08, 0];
    let file = [
        page(1, 0, FLAG_BOS, 0, &[&head]),
        page(1, 1, 0, 0, &[&tags]),
        page(1, 2, FLAG_EOS, 960, &[&data]),
        page(2, 0, FLAG_BOS, 0, &[&head]),
        page(2, 1, 0, 0, &[&tags]),
        page(2, 2, FLAG_EOS, 960, &[&data]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    assert!(demux.has_stream_segments());
    let first = demux.read_packet().unwrap().unwrap();
    let a = demux
        .packet_stream_info(first.stream)
        .expect("first link metadata");
    let epoch = a.epoch;
    assert!(a.at_start);
    assert_eq!(a.info.index, first.stream);
    let second = demux.read_packet().unwrap().unwrap();
    let b = demux
        .packet_stream_info(first.stream)
        .expect("continued link metadata");
    assert_ne!(b.epoch, epoch);
    assert_eq!(b.info.index, second.stream);
    assert!(b.at_start);
    demux.seek(Duration::ZERO, SeekMode::Exact).unwrap();
    let replay = demux.read_packet().unwrap().unwrap();
    let a = demux
        .packet_stream_info(replay.stream)
        .expect("seek retained packet metadata");
    assert_eq!(a.epoch, epoch);
    assert!(a.at_start);
}

#[test]
fn theora_frame_type_uses_zero_for_intra_and_does_not_reuse_a_key_flag() {
    let head = opus_head();
    let tags = opus_tags();
    let file = [
        page(1, 0, FLAG_BOS, 0, &[&head]),
        page(1, 1, 0, 0, &[&tags]),
        page(1, 2, FLAG_EOS, 960, &[&[0x08, 0]]),
    ]
    .concat();
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    let stream = &mut demux.streams[0];
    let ctx = Ctx {
        granule: NO_GRANULE,
        eos: true,
        page_end: true,
        remaining: &[],
    };
    theora_packet(stream, &[0x00], &ctx);
    assert!(stream.keyframe, "intra frame was not a keyframe");
    theora_packet(stream, &[0x40], &ctx);
    assert!(!stream.keyframe, "inter frame was a keyframe");
    stream.keyframe = true;
    theora_packet(stream, &[], &ctx);
    assert!(
        !stream.keyframe,
        "empty duplicate inherited the previous key flag"
    );
}

#[test]
fn multiplexed_tracks_keep_their_identity_when_parameter_sets_swap() {
    let stereo = opus_head();
    let mut mono = stereo.clone();
    mono[9] = 1;
    let tags = opus_tags();
    let data = [0x08, 0];
    let mut file = Vec::new();
    for (a, b, first, second) in [
        (1, 2, &stereo, &mono),
        (3, 4, &mono, &stereo),
        (5, 6, &stereo, &mono),
    ] {
        file.extend(page(a, 0, FLAG_BOS, 0, &[first]));
        file.extend(page(b, 0, FLAG_BOS, 0, &[second]));
        file.extend(page(a, 1, 0, 0, &[&tags]));
        file.extend(page(b, 1, 0, 0, &[&tags]));
        file.extend(page(a, 2, FLAG_EOS, 960, &[&data]));
        file.extend(page(b, 2, FLAG_EOS, 960, &[&data]));
    }
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    let mut selected = 0;
    let mut rates = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if let Some(info) = demux.packet_stream_info(selected) {
            selected = info.info.index;
            rates.push((packet.stream, info.info.channels));
        }
    }
    assert_eq!(rates.len(), 3, "another multiplexed track was selected");
    assert_eq!(
        rates
            .iter()
            .map(|(_, channels)| *channels)
            .collect::<Vec<_>>(),
        vec![2, 1, 2]
    );
}

#[test]
fn truncated_chained_vorbis_comments_return_invalid_without_panicking() {
    let mut head = vec![0; 30];
    head[..7].copy_from_slice(b"\x01vorbis");
    head[11] = 2;
    head[12..16].copy_from_slice(&48000u32.to_le_bytes());
    head[28] = 0xb8;
    head[29] = 1;
    let valid = [
        page(1, 0, FLAG_BOS, 0, &[&opus_head()]),
        page(1, 1, 0, 0, &[&opus_tags()]),
        page(1, 2, FLAG_EOS, 960, &[&[0x08, 0]]),
    ]
    .concat();
    let file = [
        valid,
        page(2, 0, FLAG_BOS, 0, &[&head]),
        page(2, 1, 0, 0, &[&[3]]),
    ]
    .concat();
    let outcome = std::panic::catch_unwind(|| OggDemuxer::from_bytes(file));
    assert!(outcome.is_ok(), "short Vorbis comment panicked");
    assert!(outcome.unwrap().is_err());
}

#[test]
fn truncated_chained_flac_comments_return_invalid_without_panicking() {
    let mut head = vec![0; 51];
    head[..5].copy_from_slice(b"\x7fFLAC");
    head[27] = 48000u32.wrapping_shr(12) as u8;
    head[28] = (48000u32 >> 4) as u8;
    head[29] = ((48000u32 & 15) << 4) as u8;
    let valid = [
        page(1, 0, FLAG_BOS, 0, &[&opus_head()]),
        page(1, 1, 0, 0, &[&opus_tags()]),
        page(1, 2, FLAG_EOS, 960, &[&[0x08, 0]]),
    ]
    .concat();
    let file = [
        valid,
        page(2, 0, FLAG_BOS, 0, &[&head]),
        page(2, 1, 0, 0, &[&[4]]),
    ]
    .concat();
    let outcome = std::panic::catch_unwind(|| OggDemuxer::from_bytes(file));
    assert!(outcome.is_ok(), "short FLAC comment panicked");
    assert!(outcome.unwrap().is_err());
}

#[test]
fn chained_cover_art_keeps_public_track_indices_unique() {
    let comment = b"METADATA_BLOCK_PICTURE=AAAAAwAAAAlpbWFnZS9wbmcAAAAAAAAAAQAAAAEAAAAYAAAAAAAAAAiJUE5HDQoaCg==";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags.extend_from_slice(&1u32.to_le_bytes());
    tags.extend_from_slice(&(comment.len() as u32).to_le_bytes());
    tags.extend_from_slice(comment);
    let mut file = Vec::new();
    for serial in [1, 2] {
        file.extend(page(serial, 0, FLAG_BOS, 0, &[&opus_head()]));
        file.extend(page(serial, 1, 0, 0, &[&tags]));
        file.extend(page(serial, 2, FLAG_EOS, 960, &[&[0x08, 1]]));
    }
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    let catalog: Vec<_> = demux
        .streams()
        .iter()
        .map(|info| (info.index, info.codec.clone()))
        .collect();
    assert_eq!(
        catalog,
        vec![
            (0, Codec::Opus),
            (1, Codec::Other("png".into())),
            (2, Codec::Other("png".into()))
        ]
    );
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push((packet.stream, packet.data));
    }
    assert_eq!(packets.iter().filter(|(stream, _)| *stream == 0).count(), 2);
    for index in [1, 2] {
        assert_eq!(
            packets
                .iter()
                .filter(|(stream, data)| *stream == index && data == b"\x89PNG\r\n\x1a\n")
                .count(),
            1
        );
        assert_eq!(
            demux.attached_picture(index),
            Some(b"\x89PNG\r\n\x1a\n".as_slice()),
            "a cover stream must be marked as an attached picture"
        );
    }
    assert_eq!(demux.attached_picture(0), None);
    assert_eq!(demux.streams().len(), 3);
}

#[test]
fn video_keyframes_follow_payload_even_when_granules_disagree() {
    for (bytes, expected) in [
        (
            include_bytes!("../tests/data/bear.ogv").as_slice(),
            vec![true, false, false],
        ),
        (
            include_bytes!("../tests/data/videotest.ogv").as_slice(),
            vec![true, false, false],
        ),
    ] {
        let mut demux = OggDemuxer::from_bytes(bytes.to_vec()).unwrap();
        let video = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .index;
        let mut keys = Vec::new();
        while keys.len() < 3 {
            let packet = demux.read_packet().unwrap().expect("three video packets");
            if packet.stream == video {
                keys.push(packet.keyframe);
            }
        }
        assert_eq!(keys, expected);
    }
}

/// Speex: the header packet becomes the stream's extradata, the comment packet is metadata,
/// and timestamps and durations are FFmpeg's, also after seeking back to the start (where
/// the header pages are read again and must not reach the decoder).
#[test]
fn speex_streams_match_ffmpeg_and_skip_their_headers_after_a_seek() {
    use rpv_bridge::BridgeDemuxer;
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-speex/tests/data");
    for name in ["nb-q5.spx", "wb-fpp3.spx", "uwb-stereo.spx", "nb-dtx.spx"] {
        let path = data.join(name);
        let mut own = OggDemuxer::open(&path).unwrap();
        let info = own.streams()[0].clone();
        assert_eq!(info.codec, Codec::Other("speex".into()), "{name}");
        assert_eq!(info.extradata.len(), 80, "{name}");
        assert!(info.extradata.starts_with(b"Speex   "));
        let mut bridge = BridgeDemuxer::open(&path).unwrap();
        let expected = bridge.streams()[0].clone();
        assert_eq!(
            (info.sample_rate, info.channels, info.time_base),
            (expected.sample_rate, expected.channels, expected.time_base),
            "{name}"
        );
        let key = |p: &Packet| (p.pts, p.duration, p.data.clone());
        let read = |demux: &mut dyn Demuxer| {
            let mut packets = Vec::new();
            while let Some(packet) = demux.read_packet().unwrap() {
                packets.push(key(&packet));
            }
            packets
        };
        let reference = read(&mut bridge);
        let first = read(&mut own);
        assert_eq!(first, reference, "{name}");
        own.seek(Duration::ZERO, SeekMode::Keyframe).unwrap();
        assert_eq!(read(&mut own), reference, "{name} after a seek");
    }
}

#[test]
fn crc32_slice_by_8_matches_reference() {
    fn ref_crc(data: &[u8]) -> u32 {
        let mut crc = 0u32;
        for &byte in data {
            crc ^= u32::from(byte) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 {
                    (crc << 1) ^ 0x04c1_1db7
                } else {
                    crc << 1
                };
            }
        }
        crc
    }
    let mut buf = [0u8; 128];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(131).wrapping_add(17);
    }
    for len in 0..=128 {
        assert_eq!(crc32(&buf[..len]), ref_crc(&buf[..len]), "len={len}");
    }
}

fn vp8_head(fps_num: u32, fps_den: u32) -> Vec<u8> {
    let mut head = b"OVP80\x01\x00\x00".to_vec();
    head.extend_from_slice(&320u16.to_be_bytes());
    head.extend_from_slice(&240u16.to_be_bytes());
    head.extend_from_slice(&[0, 0, 1, 0, 0, 1]); // SAR 1:1
    head.extend_from_slice(&fps_num.to_be_bytes());
    head.extend_from_slice(&fps_den.to_be_bytes());
    head
}

fn vp8_granule(pts: u64, inv_dist: u64) -> i64 {
    (((pts + 1) << 32) | (1 << 30) | ((inv_dist & 0x07ff_ffff) << 3)) as i64
}

#[test]
fn vp8_keyframe_seek_uses_granule_distance() {
    let mut file = Vec::new();
    let tags = b"OVP80\x02 \0\0\0\0\0\0".to_vec();
    file.extend(page(7, 0, FLAG_BOS, 0, &[&vp8_head(30, 1)]));
    file.extend(page(7, 1, 0, 0, &[&tags]));
    // Padding enough pages so bisect jumps near the middle/end (> 4 KB)
    for frame in 0u64..120 {
        let is_key = frame % 30 == 0;
        let dist = frame % 30;
        let payload = vec![if is_key { 0x10 } else { 0x11 }; 256];
        let flags = if frame == 119 { FLAG_EOS } else { 0 };
        file.extend(page(
            7,
            2 + frame as u32,
            flags,
            vp8_granule(frame, dist),
            &[&payload],
        ));
    }
    let mut demux = OggDemuxer::from_bytes(file).unwrap();
    // Seek to frame 100 (3.33s): nearest preceding keyframe is frame 90 (NOT frame 0).
    demux
        .seek(Duration::from_millis(3333), SeekMode::Keyframe)
        .unwrap();
    let pkt = demux.read_packet().unwrap().unwrap();
    assert!(pkt.keyframe);
    assert_eq!(pkt.pts, Some(90));
}

#[test]
fn chained_reused_serial_falls_back_to_full_scan() {
    let mut link = Vec::new();
    link.extend(page(1, 0, FLAG_BOS, 0, &[&opus_head()]));
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&[0u8; 8]);
    link.extend(page(1, 1, 0, 0, &[&tags]));
    // Make each link > 1.1 MiB so combined chained file exceeds 2 MiB fast-path threshold.
    let pkt_payload = vec![0x08u8; 1800];
    let total_pages = 700u32;
    for i in 1..=total_pages {
        let flags = if i == total_pages { FLAG_EOS } else { 0 };
        let granule = i64::from(i) * 960;
        link.extend(page(1, i + 1, flags, granule, &[&pkt_payload]));
    }
    let mut file = link.clone();
    file.extend_from_slice(&link);
    assert!(file.len() > (2 << 20));
    let demux = OggDemuxer::from_bytes(file).unwrap();
    assert_eq!(demux.link_count(), 2);
    let secs = demux.chain_seconds().unwrap();
    let single = f64::from(total_pages) * 960.0 / 48_000.0;
    assert!(
        (secs - single * 2.0).abs() < 0.05,
        "secs={secs} vs expected {}",
        single * 2.0
    );
}
