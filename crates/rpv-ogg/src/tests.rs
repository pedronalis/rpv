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
    assert_eq!(b.pts, Some(648));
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
