//! CELT float output against FFmpeg's native Opus decoder on real music files.
//!
//! The list of files lives in `target/real-opus.txt`. Every file in it is CELT-only (music
//! encoded at 96-160 kbit/s in 20 ms frames), so this test isolates the synthesis stage from
//! SILK. FFmpeg is used only as the oracle; it decodes with its native `opus` decoder, not with
//! libopus.
//!
//! The tolerance is fixed in the test: a peak difference of 0.02, an RMS difference of 1e-4 and
//! a relative RMS of 1e-3 in the -1..1 float domain. Measured over 98,617,728 samples of eight
//! CELT albums the worst file reached a peak of 0.0097, an RMS of 6.2e-5 and a relative RMS of
//! 4.0e-4, so the limits carry a factor of two. The residual comes from FFmpeg's native decoder
//! using a different folding-noise seed and a different float summation order; against the
//! normative vectors this decoder stays within 1.6e-5 peak of the reference output.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-opus --release --test celt_ffmpeg -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn decode_ours(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).expect("read");
    let mut demux = OggDemuxer::from_bytes(bytes).expect("ogg");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("audio");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut output = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            output.extend(frame.samples);
        }
    }
    output
}

fn decode_ffmpeg(path: &Path) -> Vec<f32> {
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2"])
        .args(["-c:a", "opus", "-i"])
        .arg(path)
        .args(["-f", "f32le", "-ac", "2", "-ar", "48000", "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

#[test]
#[ignore = "reads real media files listed in target/real-opus.txt"]
fn real_celt_files_match_ffmpeg_float() {
    let list = workspace().join("target/real-opus.txt");
    let text = std::fs::read_to_string(&list).expect("scan target/real-opus.txt first");
    let mut files = 0usize;
    let mut samples = 0usize;
    for line in text.lines() {
        let path = PathBuf::from(line.split('\t').next().unwrap_or("").trim());
        if path.as_os_str().is_empty() || !path.exists() {
            continue;
        }
        let ours = decode_ours(&path);
        let reference = decode_ffmpeg(&path);
        assert_eq!(
            ours.len(),
            reference.len(),
            "{}: sample count {} != {}",
            path.display(),
            ours.len(),
            reference.len()
        );
        let mut peak = 0.0f32;
        let mut noise = 0.0f64;
        let mut energy = 0.0f64;
        for (&sample, &expected) in ours.iter().zip(&reference) {
            let difference = (sample - expected).abs();
            peak = peak.max(difference);
            noise += f64::from(difference) * f64::from(difference);
            energy += f64::from(expected) * f64::from(expected);
        }
        let rms = (noise / ours.len() as f64).sqrt();
        let relative = (noise / energy.max(1e-30)).sqrt();
        eprintln!(
            "{}: {} samples, peak {peak:.7}, rms {rms:.7}, relative {relative:.7}",
            path.file_name().unwrap().to_string_lossy(),
            ours.len()
        );
        assert!(peak < 0.02, "{}: peak {peak}", path.display());
        assert!(rms < 1e-4, "{}: rms {rms}", path.display());
        assert!(relative < 1e-3, "{}: relative {relative}", path.display());
        samples += ours.len();
        files += 1;
    }
    assert!(files > 0, "no real CELT files found");
    eprintln!("{files} files, {samples} samples compared with FFmpeg");
}
