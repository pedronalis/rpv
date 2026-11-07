//! Gapless timeline of a real Opus stream against FFmpeg's decoded frame list.
//!
//! FFmpeg's `ffprobe -show_frames` reports, for each decoded packet, the timestamp in the
//! stream time base and the samples it actually returns. The fixtures in `test-data/opus` are
//! a 1.005 s tone in Ogg and in Matroska; the second one carries the encoder delay and a block
//! `DiscardPadding`, so it exercises both trims.

use rpv_core::{Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn expected(name: &str) -> Vec<(i64, usize)> {
    let text = std::fs::read_to_string(fixture(name)).expect("golden frame list");
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (pts, samples) = line.split_once(',').expect("pts,samples");
            (pts.parse().unwrap(), samples.parse().unwrap())
        })
        .collect()
}

fn compare(got: &[(i64, usize)], want: &[(i64, usize)]) {
    assert_eq!(got.len(), want.len(), "frame count");
    for (index, (got, want)) in got.iter().zip(want).enumerate() {
        assert_eq!(got, want, "frame {index}");
    }
}

#[test]
fn ogg_granule_and_pre_skip_match_ffmpeg() {
    let bytes = std::fs::read(fixture("trim.opus")).expect("trim.opus");
    let mut demux = OggDemuxer::from_bytes(bytes).expect("open ogg");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("one audio stream");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut got = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        for frame in decoder
            .plan_packet(&packet.data, packet.pts, packet.duration)
            .expect("plan")
        {
            got.push((frame.pts, frame.samples));
        }
    }
    compare(&got, &expected("trim-ogg-frames.txt"));
    let total: usize = got.iter().map(|frame| frame.1).sum();
    assert_eq!(total, 48_240, "1.005 s at 48 kHz");
    assert_eq!(got.first(), Some(&(0, 648)), "pre-skip is cut, not shifted");
    assert_eq!(
        got.last(),
        Some(&(47_688, 552)),
        "final granule cuts the tail"
    );
}

#[test]
fn matroska_discard_padding_and_codec_delay_match_ffmpeg() {
    let bytes = std::fs::read(fixture("trim.mkv")).expect("trim.mkv");
    let mut demux = MkvDemuxer::from_bytes(bytes).expect("open mkv");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("one audio stream");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut got = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        if let Some(nanoseconds) = demux.discard_padding_ns() {
            decoder.set_discard_padding_ns(nanoseconds);
        }
        for frame in decoder
            .plan_packet(&packet.data, packet.pts, packet.duration)
            .expect("plan")
        {
            got.push((frame.pts, frame.samples));
        }
    }
    compare(&got, &expected("trim-mkv-frames.txt"));
    let total: usize = got.iter().map(|frame| frame.1).sum();
    assert_eq!(
        total, 48_240,
        "codec delay and discard padding cancel exactly"
    );
}
