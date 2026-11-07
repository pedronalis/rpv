//! Full-episode proof against the FFmpeg oracle, using the project's MKV
//! demuxer and real anime tracks on read-only media.
//!
//! Run with:
//! `nice -n 19 cargo test -j 4 -p rpv-aac --release --test real_episodes -- --ignored --nocapture`

use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

const EPISODES: [&str; 3] = [
    "/media/SSD/Animes/Star.Blazers.2199.S01E/Star.Blazers.2199.S01E21.Prison.Planet.17.1080p.CR.WEB-DL.AAC2.0.H.264.JPN-Levaculik.mkv",
    "/media/SSD/Animes/Black Clover/Black Clover - 001 [BD JAP 1080p x265 AAC][DUAL][Mattmurdock].mkv",
    "/media/SSD/Animes/[EnergyFansubber]Kurozuka -/[EnergyFansubber]Kurozuka - 01 - (Softsub) - (HD 1280x720).mkv",
];

fn reference(path: &Path, ordinal: usize) -> Result<Vec<f32>, String> {
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", &format!("0:a:{ordinal}"), "-f", "f32le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect())
}

fn episode(path: &str) {
    let path = PathBuf::from(path);
    let mut demux = MkvDemuxer::open(&path).expect("open mkv");
    let mut selected = None;
    for stream in demux.streams() {
        if stream.kind == StreamKind::Audio && selected.is_none() && stream.codec == Codec::Aac {
            selected = Some(stream.clone());
        }
    }
    let stream = selected.expect("aac track");
    let audio_ordinal = demux
        .streams()
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .position(|s| s.index == stream.index)
        .expect("ordinal");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let channels = decoder.channels();
    let rate = decoder.sample_rate();
    let mut samples = Vec::new();
    let mut frames = 0usize;
    let mut first_pts = None;
    let mut last_pts = 0i64;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            if first_pts.is_none() {
                first_pts = Some(frame.pts);
            }
            last_pts = frame.pts;
            frames += 1;
            samples.extend_from_slice(&frame.samples);
        }
    }
    let expected = reference(&path, audio_ordinal).expect("ffmpeg");
    let per_channel = samples.len() / channels;
    let reference_frames = expected.len() / channels;
    // Container-delay handling lives in the demuxer; try the small set of
    // whole-frame offsets a leading CodecDelay can introduce.
    let candidates = [0isize, 1024, 2048, -1024, -2048];
    let mut best = (f64::MAX, 0isize);
    for shift in candidates {
        let mut sum = 0.0f64;
        let mut count = 0usize;
        for i in 0..20_000usize {
            let ours = i as isize + shift;
            if ours < 0 || ours as usize >= per_channel || i >= reference_frames {
                continue;
            }
            for c in 0..channels {
                let a = samples[ours as usize * channels + c];
                let b = expected[i * channels + c];
                sum += ((a - b) as f64).powi(2);
                count += 1;
            }
        }
        let rms = (sum / count.max(1) as f64).sqrt();
        if rms < best.0 {
            best = (rms, shift);
        }
    }
    let shift = best.1;
    let mut max = 0.0f32;
    let mut sum = 0.0f64;
    let mut compared = 0usize;
    for i in 0..reference_frames {
        let ours = i as isize + shift;
        if ours < 0 || ours as usize >= per_channel {
            continue;
        }
        for c in 0..channels {
            let a = samples[ours as usize * channels + c];
            let b = expected[i * channels + c];
            let difference = (a - b).abs();
            max = max.max(difference);
            sum += (difference as f64) * (difference as f64);
            compared += 1;
        }
    }
    let rms = (sum / compared.max(1) as f64).sqrt();
    eprintln!(
        "{}: {} Hz, {} ch, {} frames ({} samples), reference {} frames ({} samples), \\
         shift {shift}, pts {:?}..={last_pts}, max {max:.9}, rms {rms:.9}",
        path.file_name().unwrap().to_string_lossy(),
        rate,
        channels,
        frames,
        per_channel,
        reference_frames,
        reference_frames,
        first_pts,
    );
    assert!(
        (per_channel as isize - reference_frames as isize).abs() <= 4096,
        "sample count differs by more than two frames"
    );
    assert!(max < 1e-2, "peak difference {max}");
    assert!(rms < 1e-4, "rms difference {rms}");
}

#[test]
#[ignore = "decodes full episodes from /media/SSD"]
fn full_episodes() {
    if let Ok(index) = std::env::var("RPV_EPISODE") {
        let index: usize = index.parse().expect("episode index");
        episode(EPISODES[index]);
    } else {
        for path in EPISODES {
            episode(path);
        }
    }
}
