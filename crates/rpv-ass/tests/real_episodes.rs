//! Reads the ASS track of three real episodes through the repository's own Matroska demuxer and
//! checks the Dialogue count against ffprobe's packet count for the same track.

use rpv_ass::{EventKind, parse_script};
use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::path::Path;
use std::process::Command;

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

const EPISODES: &[&str] = &[
    "/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv",
    "/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv",
    "/media/SSD/Animes/[Erai-raws] Ashita no Joe - 01 ~ 79 [1080p CR WEB-DL AVC EAC3][MultiSub]/[Erai-raws] Ashita no Joe - 01 [1080p CR WEB-DL AVC EAC3][MultiSub][8C73B561].mkv",
];

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn real_episode_dialogue_counts_match_ffprobe() {
    let episodes: Vec<&str> = EPISODES
        .iter()
        .copied()
        .filter(|path| Path::new(path).exists())
        .collect();
    if episodes.is_empty() {
        eprintln!("skipping: real episodes not present under /media/SSD/Animes");
        return;
    }
    if Command::new(ffprobe_bin())
        .arg("-version")
        .output()
        .is_err()
    {
        eprintln!("skipping: ffprobe not available");
        return;
    }

    for path in episodes {
        let (text, track_index) = read_ass_track(Path::new(path));
        let script = parse_script(&text);
        let dialogues = script
            .events
            .iter()
            .filter(|event| event.kind == EventKind::Dialogue)
            .count();
        let expected = ffprobe_packets(Path::new(path)) as usize;
        assert_eq!(
            dialogues, expected,
            "{path}: parsed {dialogues} Dialogue lines for stream {track_index}, ffprobe counted {expected} packets"
        );
        assert!(dialogues > 0, "{path}: empty subtitle track");
        eprintln!("{path}: {dialogues} Dialogue events for stream {track_index}");
    }
}

fn read_ass_track(path: &Path) -> (String, u32) {
    let mut demuxer = MkvDemuxer::open(path).expect("Matroska opens");
    let first_subtitle = demuxer
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Subtitle)
        .expect("episode has a subtitle track");
    assert_eq!(
        first_subtitle.codec,
        Codec::Ass,
        "the first subtitle track must be ASS"
    );
    let index = first_subtitle.index;
    let mut text = String::from_utf8_lossy(&first_subtitle.extradata).into_owned();
    if !text.ends_with('\n') {
        text.push('\n');
    }

    while let Some(packet) = demuxer.read_packet().expect("packet reads") {
        if packet.stream == index {
            text.push_str(&event_line(&packet));
            text.push('\n');
        }
    }
    (text, index)
}

/// Matroska ASS packets hold `ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect,
/// Text` and take the start and end times from the block timestamps. Rebuild the complete line so
/// the standalone script parser can read it.
fn event_line(packet: &rpv_core::Packet) -> String {
    let data = String::from_utf8_lossy(&packet.data);
    let data = data.trim_end_matches(['\r', '\n']);
    let Some((_, tail)) = data.split_once(',') else {
        return String::new();
    };
    let Some((layer, rest)) = tail.split_once(',') else {
        return String::new();
    };
    let start_ms = packet.pts.unwrap_or(0).max(0);
    let end_ms = start_ms + packet.duration.unwrap_or(0).max(0);
    format!(
        "Dialogue: {layer},{},{},{rest}",
        timecode(start_ms),
        timecode(end_ms)
    )
}

fn timecode(milliseconds: i64) -> String {
    let centiseconds = milliseconds / 10;
    let hours = centiseconds / 360_000;
    let minutes = centiseconds / 6_000 % 60;
    let seconds = centiseconds / 100 % 60;
    let fraction = centiseconds % 100;
    format!("{hours}:{minutes:02}:{seconds:02}.{fraction:02}")
}

fn ffprobe_packets(path: &Path) -> u32 {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "s:0",
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()
        .expect("ffprobe runs");
    assert!(
        output.status.success(),
        "ffprobe failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("ffprobe returns a packet count")
}
