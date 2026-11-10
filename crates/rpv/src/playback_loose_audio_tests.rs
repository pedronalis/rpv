//! Loose FLAC, MPEG audio and WAV files through the native demuxers and the player's audio
//! decoder, against FFmpeg: the same samples, the same duration, seeks that land within one
//! packet of FFmpeg's and the same cover picture.
//!
//! `loose_audio_fixtures_match_ffmpeg` runs in the normal suite. The same checks run
//! read-only over real files listed one per line in `RPV_LOOSE_AUDIO_LIST`:
//!
//! ```text
//! RPV_LOOSE_AUDIO_LIST=files.txt python3 scripts/cpu-proof-guard.py --heavy -- cargo test \
//!     -j 4 --release -p rpv loose_audio_files_match_ffmpeg -- --ignored --nocapture
//! ```
use super::*;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/loose-audio")
        .join(name)
}

fn tool(name: &str) -> std::ffi::OsString {
    let variable = if name == "ffmpeg" {
        "RPV_FFMPEG"
    } else {
        "RPV_FFPROBE"
    };
    std::env::var_os(variable).unwrap_or_else(|| format!("/usr/bin/{name}").into())
}

struct Oracle(Child);
impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn probe(path: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let output = Command::new(tool("ffprobe"))
        .args(["-v", "error", "-threads", "1"])
        .args(args)
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The largest sample difference allowed against FFmpeg's float output.
fn limit(codec: &Codec, channels: u16) -> f32 {
    match codec {
        Codec::Mp3 => 1. / 32768. + 1e-7,
        Codec::Mp2 => 1e-4,
        Codec::Other(name) if name == "mp1" => 1e-4,
        // Integer and float stereo convert exactly; FFmpeg's mono upmix and surround
        // downmix round in another order.
        _ if channels > 2 => 2e-6,
        _ if channels == 1 => 1e-7,
        _ => 0.0,
    }
}

#[derive(Debug)]
#[allow(dead_code)]
struct Report {
    codec: Codec,
    samples: u64,
    peak: f32,
    duration: (f64, f64),
    seeks: usize,
    cover: Option<usize>,
}

fn fail<T>(message: String) -> std::result::Result<T, String> {
    Err(message)
}

/// Every check on one file; `Err` names the first difference.
fn check(path: &Path) -> std::result::Result<Report, String> {
    let mut source = crate::playback_source::open(path).map_err(|e| format!("open: {e}"))?;
    if source.backend != "native" {
        return fail("opened through FFmpeg".into());
    }
    let stream = source
        .demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .ok_or("no audio stream")?
        .clone();
    let mut decoder = Decoder::from_demux(&stream, source.demux.as_ref(), true)
        .map_err(|e| format!("decoder: {e}"))?;
    if decoder.backend() != "native" {
        return fail(format!("{:?} decodes through FFmpeg", stream.codec));
    }

    // Samples: streamed against `ffmpeg -ac 2 -f f32le`.
    let mut oracle = Oracle(
        Command::new(tool("ffmpeg"))
            .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-ac", "2", "-f", "f32le", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?,
    );
    let mut pipe = oracle.0.stdout.take().unwrap();
    let (mut count, mut peak, mut short) = (0u64, 0f32, false);
    let mut compare = |decoder: &mut Decoder| -> std::result::Result<(), String> {
        while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
            if frame.channels != 2 {
                return fail("player output is not stereo".into());
            }
            let mut bytes = vec![0; frame.samples.len() * 4];
            if pipe.read_exact(&mut bytes).is_err() {
                short = true;
                return fail(format!("native output exceeds FFmpeg after {count} values"));
            }
            for (actual, raw) in frame.samples.iter().zip(bytes.as_chunks::<4>().0) {
                let delta = (actual - f32::from_le_bytes(*raw)).abs();
                if delta.is_nan() {
                    return fail("NaN sample".into());
                }
                peak = peak.max(delta);
                count += 1;
            }
        }
        Ok(())
    };
    while let Some(packet) = source
        .demux
        .read_packet()
        .map_err(|e| format!("read: {e}"))?
    {
        if packet.stream != stream.index {
            continue;
        }
        match decoder.send(&packet, source.demux.packet_discard_padding()) {
            Err(Error::Invalid(_)) => (),
            result => result.map_err(|e| format!("decode: {e}"))?,
        }
        if decoder.backend() != "native" {
            return fail("fell back to FFmpeg mid-stream".into());
        }
        compare(&mut decoder)?;
    }
    decoder.finish().map_err(|e| e.to_string())?;
    compare(&mut decoder)?;
    let mut rest = Vec::new();
    pipe.read_to_end(&mut rest).map_err(|e| e.to_string())?;
    if !rest.is_empty() || short {
        return fail(format!(
            "native output is {} values shorter than FFmpeg's",
            rest.len() / 4
        ));
    }
    let limit = limit(&stream.codec, stream.channels);
    if peak > limit {
        return fail(format!("peak difference {peak} above {limit}"));
    }

    // Duration, as `ffprobe` states it.
    let reference: f64 = probe(
        path,
        &["-show_entries", "format=duration", "-of", "csv=p=0"],
    )?
    .parse()
    .map_err(|_| "ffprobe duration")?;
    let duration = source.demux.duration().ok_or("no duration")?.as_secs_f64();
    if (duration - reference).abs() > 2e-6 {
        return fail(format!("duration {duration} instead of {reference}"));
    }

    // Seeks: the first packet after each seek starts within one packet of FFmpeg's.
    let tb = stream.time_base;
    let seconds = |pts: i64| pts as f64 * tb.num as f64 / tb.den as f64;
    let mut seeks = 0;
    for fraction in [0.0, 0.13, 0.5, 0.77] {
        let target = reference * fraction;
        source
            .demux
            .seek(
                std::time::Duration::from_secs_f64(target),
                SeekMode::Keyframe,
            )
            .map_err(|e| format!("seek: {e}"))?;
        let packet = loop {
            match source.demux.read_packet().map_err(|e| e.to_string())? {
                Some(p) if p.stream == stream.index => break p,
                Some(_) => (),
                None => return fail(format!("nothing after a seek to {target}")),
            }
        };
        let ours = seconds(packet.pts.ok_or("packet without pts")?);
        let span = seconds(packet.duration.unwrap_or(0)).max(0.0);
        // FFmpeg's generic FLAC seek sometimes gives up on short files; then the packet
        // must hold the target itself.
        let theirs: Option<f64> = probe(
            path,
            &[
                "-select_streams",
                "a:0",
                "-read_intervals",
                &format!("{target}%+#1"),
                "-show_entries",
                "packet=pts_time",
                "-of",
                "csv=p=0",
            ],
        )?
        .lines()
        .next()
        .and_then(|line| line.split(',').next()?.parse().ok());
        let theirs = theirs.unwrap_or(ours);
        if (ours - theirs).abs() > span.max(0.0261) + 1e-6
            || ours > target + 1e-6
            || target >= ours + span.max(0.0261) + 1e-6
        {
            return fail(format!(
                "seek to {target:.4} lands at {ours:.4}, FFmpeg at {theirs:.4} (packet {span:.4})"
            ));
        }
        seeks += 1;
    }

    // Cover: the bytes FFmpeg exposes as the first attached picture.
    let bridge = rpv_bridge::BridgeDemuxer::open(path).map_err(|e| e.to_string())?;
    let theirs = bridge
        .streams()
        .iter()
        .find_map(|s| bridge.attached_picture(s.index));
    let ours = rpv_core::cover::choose(source.demux.attachments()).map(|a| a.data.as_slice());
    if ours != theirs {
        return fail(format!(
            "cover of {:?} bytes instead of {:?}",
            ours.map(<[u8]>::len),
            theirs.map(<[u8]>::len)
        ));
    }
    Ok(Report {
        codec: stream.codec,
        samples: count / 2,
        peak,
        duration: (duration, reference),
        seeks,
        cover: ours.map(<[u8]>::len),
    })
}

const FIXTURES: &[&str] = &[
    "flac-cover-seektable.flac",
    "flac-24bit-noseektable.flac",
    "flac-8bit-block100.flac",
    "flac-variable-blocking.flac",
    "flac-51.flac",
    "flac-id3-apic.flac",
    "flac-comment-picture.flac",
    "mp3-vbr-lame-cover.mp3",
    "mp3-cbr-info.mp3",
    "mp3-cbr-notag-id3v1.mp3",
    "mp3-lsf-vbr.mp3",
    "mp3-vbri.mp3",
    "mp2-stereo.mp2",
    "../audio/mp1.mp1",
    "../audio-only/cover.mp3",
    "../../../../rpv-mp3/tests/data/sine.mp3",
    "wav-s16-list.wav",
    "wav-s24-51-extensible.wav",
    "wav-f32-3ch-extensible.wav",
    "wav-f64-mono.wav",
    "wav-u8-mono.wav",
    "wav-s32-stereo.wav",
    "wav-rf64.wav",
    "wav-mp3.wav",
    "wav-id3-cover.wav",
    "wav-truncated.wav",
    "wav-unsized-data.wav",
    "../audio/fallback.wav",
    "../audio/adpcm-ima.wav",
    "../audio/adpcm-ms.wav",
];

#[test]
fn loose_audio_fixtures_match_ffmpeg() {
    for name in FIXTURES {
        let report = check(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        eprintln!("{name}: {report:?}");
        assert!(report.samples > 1000, "{name}");
    }
}

#[test]
#[ignore = "real files listed in RPV_LOOSE_AUDIO_LIST, read-only; release build"]
fn loose_audio_files_match_ffmpeg() {
    let list = std::env::var("RPV_LOOSE_AUDIO_LIST").expect("RPV_LOOSE_AUDIO_LIST");
    let list = std::fs::read_to_string(list).unwrap();
    let (mut equal, mut different) = (0, Vec::new());
    for line in list.lines().filter(|l| !l.trim().is_empty()) {
        let path = Path::new(line.trim());
        match std::panic::catch_unwind(|| check(path)) {
            Ok(Ok(report)) => {
                equal += 1;
                eprintln!("EQUAL {}: {report:?}", path.display());
            }
            Ok(Err(error)) => {
                eprintln!("DIFFERENT {}: {error}", path.display());
                different.push(path.to_owned());
            }
            Err(_) => {
                eprintln!("PANIC {}", path.display());
                different.push(path.to_owned());
            }
        }
    }
    eprintln!("loose audio: {equal} equal, {} different", different.len());
    assert!(different.is_empty(), "{different:?}");
}
