//! Decodes the FATE DVB subtitle sample and compares every display set with
//! FFmpeg's own `dvbsub` decoder.
//!
//! Oracle method: `tests/dvbsub-oracle.c` opens the transport stream with
//! libavformat, rescales each PES PTS to microseconds, and decodes the packets
//! with libavcodec's `dvb_subtitle` decoder. It prints each display set's PTS,
//! rectangle count and each rectangle's position, size, flags and an FNV-1a 64
//! hash of its RGBA bytes, using the palette FFmpeg built.
//!
//! The decoder side consumes the very same packets through the oracle's dump
//! mode, so no transport-stream demuxer is needed here: this crate only owns
//! the subtitle decoder, and both sides start from identical PES payloads and
//! PTS values.
//!
//! The sample is the one FATE uses for `fate-sub-dvb`:
//!   rsync -a rsync://fate-suite.ffmpeg.org/fate-suite/sub/dvbsubtest_filter.ts \
//!       target/fate/sub/

mod common;

use common::{dump_packets, expected_lines, fingerprint, run, workspace};

const SAMPLE: &str = "target/fate/sub/dvbsubtest_filter.ts";
const STREAM: u32 = 2;

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_dvbsub_sample_matches_ffmpeg() {
    let sample = workspace().join(SAMPLE);
    assert!(
        sample.is_file(),
        "missing {}; fetch it with:\n  rsync -a rsync://fate-suite.ffmpeg.org/fate-suite/sub/dvbsubtest_filter.ts target/fate/sub/",
        sample.display()
    );
    let sample_text = sample.display().to_string();

    let expected_text = run(&[&sample_text, &STREAM.to_string()]);
    let expected = expected_lines(&expected_text);
    assert!(!expected.is_empty(), "oracle produced no display sets");

    let dumped = run(&["--dump", &sample_text, &STREAM.to_string()]);
    let packets = dump_packets(&dumped);
    assert_eq!(packets.len(), 46, "packet count");

    let mut decoder = rpv_dvbsub::Decoder::new();
    let mut ours = Vec::new();
    for (pts, data) in &packets {
        if let Some(set) = decoder.decode(data, *pts) {
            ours.push(fingerprint(&set));
        }
    }

    if ours != expected {
        let at = ours
            .iter()
            .zip(&expected)
            .position(|(a, b)| a != b)
            .unwrap_or(ours.len().min(expected.len()));
        panic!(
            "FATE sample differs at display set {} (ours {}, ffmpeg {}):\n\
             ours:\n{}\nffmpeg:\n{}",
            at,
            ours.len(),
            expected.len(),
            ours.get(at).map(String::as_str).unwrap_or("<none>"),
            expected.get(at).map(String::as_str).unwrap_or("<none>"),
        );
    }
    let rectangles: usize = ours.iter().map(|set| set.matches("\nR ").count()).sum();
    eprintln!(
        "{}: {} packets, {} display sets, {} rectangles, all identical to FFmpeg",
        SAMPLE,
        packets.len(),
        ours.len(),
        rectangles
    );
}
