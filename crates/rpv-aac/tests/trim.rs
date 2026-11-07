//! Container priming (edit list and `iTunSMPB`) forwarded to the native AAC decoder.
//!
//! Both tests are opt-in because they need FFmpeg to build the oracle and one of them writes
//! the injected fixture under `target/`. They prove that the decoded frame timestamps and
//! sample counts are exactly FFmpeg's after the container trim is applied.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-aac --release --test trim -- --ignored --nocapture
//! ```

use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, AudioTrim, Codec, Demuxer, StreamKind};
use rpv_mp4::Mp4Demuxer;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

fn audio_stream(demux: &Mp4Demuxer) -> rpv_core::StreamInfo {
    demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Aac)
        .cloned()
        .expect("AAC stream")
}

fn decode(path: &Path) -> (Vec<(i64, usize)>, AudioTrim, u32) {
    let mut demux = Mp4Demuxer::open(path).expect("open mp4");
    let stream = audio_stream(&demux);
    let trim = Demuxer::audio_trim(&demux, stream.index).unwrap_or(AudioTrim {
        start: 0,
        end: None,
    });
    let mut decoder = Decoder::new(&stream).expect("decoder");
    if trim.start > 0 {
        decoder.set_trim(trim.start as usize, trim.end.map(|end| end as usize));
    }
    let channels = u32::from(stream.channels.max(1));
    let mut frames = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            frames.push((frame.pts, frame.samples.len() / channels as usize));
        }
    }
    (frames, trim, stream.sample_rate)
}

fn reference_frames(path: &Path) -> Vec<(i64, usize)> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_frames",
            "-show_entries",
            "frame=pts,nb_samples",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(output.status.success(), "ffprobe failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let line = line.trim_end_matches(',');
            let (pts, samples) = line.split_once(',').expect("pts,samples");
            (pts.parse().unwrap(), samples.parse().unwrap())
        })
        .collect()
}

fn compare(path: &Path) {
    let (ours, trim, rate) = decode(path);
    let expected = reference_frames(path);
    assert_eq!(trim.start, 1024, "{}: container priming", path.display());
    assert_eq!(
        ours.len(),
        expected.len(),
        "{}: frame count",
        path.display()
    );
    for (index, (ours, expected)) in ours.iter().zip(&expected).enumerate() {
        assert_eq!(ours, expected, "{}: frame {index}", path.display());
    }
    let total: usize = ours.iter().map(|(_, samples)| samples).sum();
    eprintln!(
        "{}: {} frames, {total} samples, start trim {} at {rate} Hz",
        path.file_name().unwrap().to_string_lossy(),
        ours.len(),
        trim.start
    );
}

fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&(8 + payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0u8; 4];
    body.extend_from_slice(payload);
    atom(kind, &body)
}

/// Adds `udta/meta/ilst/----` with an `iTunSMPB` string to the first `moov` of an MP4/M4A.
fn inject_itunsmpb(source: &Path, destination: &Path, priming: u32) {
    let data = std::fs::read(source).expect("source mp4");
    let mut at = 0usize;
    let mut moov = None;
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        if size < 8 || at + size > data.len() {
            break;
        }
        if &data[at + 4..at + 8] == b"moov" {
            moov = Some((at, size));
            break;
        }
        at += size;
    }
    let (moov_at, moov_size) = moov.expect("moov");
    let text = format!(
        " 00000000 {priming:08X} 00000000 0000000000001400 0000000000000000 0000000000000000 0000000000000000 0000000000000000 00000000 00000000 00000000 00000000"
    );
    let mean = full_box(b"mean", b"com.apple.iTunes");
    let name = full_box(b"name", b"iTunSMPB");
    let mut data_payload = 4u32.to_be_bytes().to_vec();
    data_payload.extend_from_slice(&0u32.to_be_bytes());
    data_payload.extend_from_slice(text.as_bytes());
    let custom = atom(
        b"----",
        &[mean, name, atom(b"data", &data_payload)].concat(),
    );
    let ilst = atom(b"ilst", &custom);
    let mut hdlr_payload = vec![0u8; 4];
    hdlr_payload.extend_from_slice(b"mdir");
    hdlr_payload.extend_from_slice(b"appl");
    hdlr_payload.extend_from_slice(&[0u8; 8]);
    hdlr_payload.push(0);
    let meta = full_box(b"meta", &[full_box(b"hdlr", &hdlr_payload), ilst].concat());
    let udta = atom(b"udta", &meta);
    let mut moov_payload = data[moov_at + 8..moov_at + moov_size].to_vec();
    moov_payload.extend_from_slice(&udta);
    let new_moov = atom(b"moov", &moov_payload);
    let mut output = data[..moov_at].to_vec();
    output.extend_from_slice(&new_moov);
    output.extend_from_slice(&data[moov_at + moov_size..]);
    std::fs::create_dir_all(destination.parent().unwrap()).expect("target dir");
    std::fs::write(destination, output).expect("write injected mp4");
}

#[test]
#[ignore = "writes a generated MP4 under target/ and needs ffprobe"]
fn itunsmpb_priming_matches_ffmpeg() {
    let root = workspace();
    let generated = root.join("target/19-audio/stereo-itun-rs.m4a");
    inject_itunsmpb(
        &root.join("crates/rpv-aac/tests/data/stereo.m4a"),
        &generated,
        1024,
    );
    compare(&generated);
}

#[test]
#[ignore = "writes a generated MP4 under target/ and needs ffmpeg"]
fn edit_list_priming_matches_ffmpeg() {
    let generated = workspace().join("target/19-audio/editlist-rs.m4a");
    std::fs::create_dir_all(generated.parent().unwrap()).expect("target dir");
    let status = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("sine=frequency=997:sample_rate=44100:duration=3")
        .args(["-af", "atrim=end_sample=120000", "-ac", "2"])
        .args(["-c:a", "aac", "-b:a", "128k", "-threads", "2"])
        .arg(&generated)
        .status()
        .expect("ffmpeg");
    assert!(status.success(), "ffmpeg fixture");
    compare(&generated);
}
