//! Files whose container clock does not start at zero (Blu-ray M2TS at 600 s, Matroska cut
//! from a recording) play, seek, resume, end and time their subtitles from zero, as mpv's
//! `--rebase-start-time` does.
use super::*;

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/start-offset")
        .join(name)
}

fn open(name: &str) -> Decoder {
    let mut media = Decoder::open(&fixture(name)).unwrap();
    media.audio.pause(true);
    media
}

/// What the media worker does between `from` and `until`, in 1/48 s steps: the PTS of each
/// new picture and every subtitle interval seen on the way.
struct Played {
    pictures: Vec<f64>,
    cues: Vec<(f64, f64)>,
}
fn play(media: &mut Decoder, from: f64, until: f64) -> Played {
    let (mut pictures, mut cues, mut shown) = (vec![], vec![], None);
    let mut time = from;
    while time <= until {
        media.advance(time).unwrap();
        if let Some(frame) = &media.current
            && shown != Some(frame.identity())
        {
            shown = Some(frame.identity());
            pictures.push(seconds(frame.pts(), media.time_base));
        }
        for cue in &media.subtitle_cues {
            let interval = (cue.start, cue.end);
            if !cues.contains(&interval) {
                cues.push(interval);
            }
        }
        if media.eof && media.pending.is_empty() {
            break;
        }
        time += 1.0 / 48.0;
    }
    Played { pictures, cues }
}

fn near(value: f64, expected: f64) -> bool {
    (value - expected).abs() < 0.002
}

#[test]
fn a_blu_ray_clock_starting_at_600_s_plays_from_zero() {
    for name in ["start-600.m2ts", "start-10.mkv"] {
        let mut media = open(name);
        let played = play(&mut media, 0.0, 2.0);
        let first = played.pictures[0];
        assert!(
            (0.0..0.05).contains(&first),
            "{name}: first picture at {first}"
        );
        let last = *played.pictures.last().unwrap();
        assert!(last >= 1.9, "{name}: pictures stop at {last}");
        assert!(
            played.pictures.len() >= 45,
            "{name}: {}",
            played.pictures.len()
        );
        let audio = media.decoded_audio_end;
        assert!(
            (2.0..5.0).contains(&audio),
            "{name}: audio decoded to {audio}"
        );
        let duration = media.duration().unwrap().as_secs_f64();
        assert!(
            (9.9..10.1).contains(&duration),
            "{name}: duration {duration}"
        );
    }
}

#[test]
fn seeking_maps_media_time_onto_the_container_clock() {
    for name in ["start-600.m2ts", "start-10.mkv"] {
        let mut media = open(name);
        media.seek(5.0).unwrap();
        let played = play(&mut media, 5.0, 6.0);
        let first = played.pictures[0];
        assert!((4.0..=5.0).contains(&first), "{name}: seek showed {first}");
        let last = *played.pictures.last().unwrap();
        assert!(last >= 5.9, "{name}: pictures stop at {last}");
        let audio = media.decoded_audio_end;
        assert!(
            (6.0..9.0).contains(&audio),
            "{name}: audio decoded to {audio}"
        );
        // Back to the very start, and a target past the end stays inside the file.
        media.seek(0.0).unwrap();
        let first = play(&mut media, 0.0, 0.1).pictures[0];
        assert!((0.0..0.05).contains(&first), "{name}: start showed {first}");
        media.seek(1e6).unwrap();
        assert!(media.duration().unwrap().as_secs_f64() < 11.0);
    }
}

#[test]
fn resuming_restores_media_time() {
    for name in ["start-600.m2ts", "start-10.mkv"] {
        let mut media = open(name);
        media
            .restore(&crate::controls::Position {
                path: fixture(name),
                seconds: 3.0,
                audio_idx: media.audio_index.map_or(-1, |i| i as i32),
                sub_idx: media.subtitle_index.map_or(-1, |i| i as i32),
            })
            .unwrap();
        assert_eq!(media.audio.clock(), 3.0, "{name}");
        let shown = seconds(media.current.as_ref().unwrap().pts(), media.time_base);
        assert!((2.0..=3.0).contains(&shown), "{name}: resumed at {shown}");
    }
}

#[test]
fn the_file_ends_at_its_length_not_at_its_container_clock() {
    for name in ["start-600.m2ts", "start-10.mkv"] {
        let mut media = open(name);
        let played = play(&mut media, 0.0, 30.0);
        assert!(media.eof, "{name}");
        let last = *played.pictures.last().unwrap();
        assert!((9.9..10.0).contains(&last), "{name}: last picture {last}");
        // The window closes once the clock reaches the duration: right after the last picture.
        let duration = media.duration().unwrap().as_secs_f64();
        assert!(
            duration > last && duration < last + 0.2,
            "{name}: {duration}"
        );
        assert!(media.decoded_audio_end <= duration + 0.1, "{name}");
    }
}

#[test]
fn pgs_in_m2ts_keeps_its_place_on_the_picture() {
    let mut media = open("start-600.m2ts");
    let pgs = media
        .demux
        .streams()
        .iter()
        .find(|s| s.codec == Codec::Pgs)
        .unwrap()
        .index;
    media.subtitle_index = Some(pgs);
    media.seek(0.0).unwrap();
    let played = play(&mut media, 0.0, 9.5);
    // Video starts 5.333 ms after the audio, the file's start; PGS shares the video clock.
    let lead = 0.4 - 0.394_667;
    assert!(
        played
            .cues
            .iter()
            .any(|&(start, end)| near(start, lead) && near(end, 5.0 + lead)),
        "{:?}",
        played.cues
    );
    assert!(
        played
            .cues
            .iter()
            .any(|&(start, end)| near(start, 7.0 + lead) && near(end, 9.0 + lead)),
        "{:?}",
        played.cues
    );
}

#[test]
fn matroska_ass_lines_keep_their_place_on_the_picture() {
    let mut media = open("start-10.mkv");
    assert!(media.subtitle_index.is_some());
    let played = play(&mut media, 0.0, 8.5);
    assert_eq!(
        played
            .cues
            .iter()
            .map(|&(start, end)| (
                (start * 1000.0).round() as i64,
                (end * 1000.0).round() as i64
            ))
            .collect::<Vec<_>>(),
        [(1000, 3000), (6000, 8000)]
    );
    // After a seek the reader starts over on the same clock.
    media.seek(6.5).unwrap();
    let played = play(&mut media, 6.5, 7.0);
    assert!(played.cues.contains(&(6.0, 8.0)), "{:?}", played.cues);
}

#[test]
fn the_start_is_removed_once_in_each_track_time_base() {
    let start = Duration::from_nanos(601_394_666_666);
    let ts = Rational {
        num: 1,
        den: 90_000,
    };
    assert_eq!(crate::playback_source::start_ticks(start, ts), 54_125_520);
    let ms = Rational { num: 1, den: 1000 };
    assert_eq!(crate::playback_source::start_ticks(start, ms), 601_395);
    assert_eq!(crate::playback_source::start_ticks(Duration::ZERO, ts), 0);
}

#[test]
fn start_times_match_ffmpeg() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    // `ffprobe -show_entries format=start_time`, to the microsecond.
    for (path, start) in [
        (root.join("audio-only/video-cover.mkv"), None),
        (root.join("subtitles.mkv"), None),
        (root.join("audio/container.ts"), Some(1.431_644)),
        (root.join("audio/container.vob"), Some(0.531_644)),
        (fixture("start-600.m2ts"), Some(601.394_667)),
        (fixture("start-10.mkv"), Some(10.0)),
        (fixture("part.mkv"), Some(4.0)),
        (fixture("sync-10.mkv"), Some(10.0)),
        (fixture("start-10.mp4"), Some(9.978)),
    ] {
        let source = crate::playback_source::open(&path).unwrap();
        let found = source.demux.start_time().map(|s| s.as_secs_f64());
        assert_eq!(
            found.map(|s| (s * 1e6).round() as i64),
            start.map(|s| (s * 1e6_f64).round() as i64),
            "{}",
            path.display()
        );
    }
}

/// FFmpeg writes Matroska `Duration` as the end time, mkvmerge as the length; either way the
/// player gets the length, so seeking reaches the end of the file.
#[test]
fn matroska_duration_is_the_length_whoever_wrote_it() {
    // (file, length as ffprobe or mkvinfo states it)
    for (name, length) in [
        ("start-10.mkv", 10.021),
        ("part.mkv", 4.042),
        ("sync-10.mkv", 10.026),
    ] {
        let mut media = open(name);
        let duration = media.duration().unwrap().as_secs_f64();
        assert!((duration - length).abs() < 0.001, "{name}: {duration}");
        media.seek(length - 1.0).unwrap();
        let shown = play(&mut media, length - 1.0, length - 0.9).pictures[0];
        assert!(
            (length - 2.0..=length - 1.0).contains(&shown),
            "{name}: seek showed {shown}"
        );
    }
}

/// An MP4 whose edit list opens with a 10 s empty edit plays its first picture at once.
#[test]
fn an_mp4_delayed_by_its_edit_list_plays_from_zero() {
    let mut media = open("start-10.mp4");
    let duration = media.duration().unwrap().as_secs_f64();
    assert!((duration - 4.022).abs() < 0.001, "{duration}");
    let played = play(&mut media, 0.0, 1.0);
    // Audio priming starts 22 ms before the picture, as in FFmpeg's start time.
    assert!(near(played.pictures[0], 0.022), "{:?}", played.pictures);
    assert!(*played.pictures.last().unwrap() >= 0.9);
    media.seek(2.5).unwrap();
    let shown = play(&mut media, 2.5, 2.6).pictures[0];
    assert!((1.5..=2.5).contains(&shown), "seek showed {shown}");
}

/// The native readers and FFmpeg's agree on where each file starts.
#[cfg(feature = "ffmpeg")]
#[test]
fn native_and_ffmpeg_readers_agree_on_the_start() {
    for name in [
        "start-600.m2ts",
        "start-10.mkv",
        "part.mkv",
        "sync-10.mkv",
        "start-10.mp4",
    ] {
        let path = fixture(name);
        let native = crate::playback_source::open(&path)
            .unwrap()
            .demux
            .start_time();
        let bridge = crate::ffmpeg::BridgeDemuxer::open(&path)
            .unwrap()
            .start_time();
        // To the microsecond FFmpeg keeps, rounded.
        let micros = |s: Option<Duration>| s.map(|s| (s.as_nanos() + 500) / 1000);
        assert_eq!(micros(native), micros(bridge), "{name}");
    }
}
