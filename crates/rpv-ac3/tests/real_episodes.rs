//! Full-episode proof against the FFmpeg oracle with the project's Matroska
//! demuxer and two complete 5.1 E-AC-3 tracks from read-only media.
//!
//! Run with:
//! `nice -n 19 cargo test -j 4 -p rpv-ac3 --release --test real_episodes -- --ignored --nocapture`
//!
//! The reference is streamed from `ffmpeg -f f32le` and compared sample by
//! sample, so a 24-minute 5.1 episode never has to fit in memory twice.

use rpv_ac3::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

const EPISODES: [&str; 2] = [
    "/media/SSD/Animes/The.Summer.Hikaru.Died.S01.1080p.NF.WEB-DL.DDP5.1.H.264.DUAL-OLYMPUS/The.Summer.Hikaru.Died.S01E01.Replacement.1080p.NF.WEB-DL.DDP5.1.H.264.DUAL-OLYMPUS.mkv",
    "/media/SSD/Animes/The.Summer.Hikaru.Died.S01.1080p.NF.WEB-DL.DDP5.1.H.264.DUAL-OLYMPUS/The.Summer.Hikaru.Died.S01E02.Suspicion.1080p.NF.WEB-DL.DDP5.1.H.264.DUAL-OLYMPUS.mkv",
];

/// Byte stream read from the ffmpeg child.
struct Oracle {
    child: Child,
    reader: BufReader<ChildStdout>,
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl Oracle {
    fn new(path: &Path, ordinal: usize) -> Self {
        let mut child = Command::new("nice")
            .args(["-n", "19"])
            .arg(ffmpeg_bin())
            .args(["-v", "error", "-threads", "2", "-i"])
            .arg(path)
            .args(["-map", &format!("0:a:{ordinal}"), "-f", "f32le", "-"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn ffmpeg");
        let stdout = child.stdout.take().expect("ffmpeg stdout");
        Self {
            child,
            reader: BufReader::new(stdout),
            buf: vec![0u8; 1 << 20],
            start: 0,
            end: 0,
        }
    }

    /// Copy exactly `out.len()` bytes, or return false at end of stream.
    fn take(&mut self, out: &mut [u8]) -> bool {
        let mut off = 0;
        while off < out.len() {
            if self.start == self.end {
                match self.reader.read(&mut self.buf) {
                    Ok(0) | Err(_) => return false,
                    Ok(n) => {
                        self.start = 0;
                        self.end = n;
                    }
                }
            }
            let n = (self.end - self.start).min(out.len() - off);
            out[off..off + n].copy_from_slice(&self.buf[self.start..self.start + n]);
            self.start += n;
            off += n;
        }
        true
    }

    fn finish(mut self) -> u64 {
        let mut extra = 0u64;
        let mut tmp = [0u8; 1 << 16];
        loop {
            if self.start == self.end {
                match self.reader.read(&mut self.buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        self.start = 0;
                        self.end = n;
                    }
                }
            }
            let n = self.end - self.start;
            tmp[..n].copy_from_slice(&self.buf[self.start..self.end]);
            extra += n as u64;
            self.start = self.end;
        }
        let _ = self.child.wait();
        extra
    }
}

fn episode(path: &str) {
    let path = PathBuf::from(path);
    assert!(path.exists(), "episode not present: {}", path.display());
    let mut demux = MkvDemuxer::open(&path).expect("open mkv");
    let streams = demux.streams().to_vec();
    let stream = streams
        .iter()
        .find(|s| s.kind == StreamKind::Audio && s.codec == Codec::Eac3)
        .cloned()
        .expect("eac3 track");
    let ordinal = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .position(|s| s.index == stream.index)
        .expect("audio ordinal");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut oracle = Oracle::new(&path, ordinal);
    let mut bytes = Vec::new();
    let mut samples = 0u64;
    let mut frames = 0u64;
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    let mut compared = 0u64;
    let mut channels = 0usize;
    let mut rate = 0u32;
    let mut first_pts = None;
    let mut last_pts = 0i64;
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            channels = frame.channels as usize;
            rate = frame.sample_rate;
            frames += 1;
            first_pts.get_or_insert(frame.pts);
            last_pts = frame.pts;
            samples += (frame.samples.len() / channels) as u64;
            bytes.resize(frame.samples.len() * 4, 0);
            if !oracle.take(&mut bytes) {
                continue;
            }
            for (i, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let reference = f32::from_le_bytes(*chunk);
                let d = frame.samples[i] - reference;
                peak = peak.max(d.abs());
                sum += (d * d) as f64;
                compared += 1;
            }
        }
    }
    let extra_bytes = oracle.finish();
    let reference_samples = compared / channels.max(1) as u64;
    let extra_samples = extra_bytes / 4 / channels.max(1) as u64;
    let rms = (sum / compared.max(1) as f64).sqrt() as f32;
    eprintln!(
        "{}: {} Hz, {} ch, {} frames, {} samples, reference {} samples (+{} extra), \
         first pts {:?}, last pts {last_pts}, peak {peak:.9}, rms {rms:.9}",
        path.file_name().unwrap().to_string_lossy(),
        rate,
        channels,
        frames,
        samples,
        reference_samples,
        extra_samples,
        first_pts,
    );
    assert_eq!(channels, 6);
    assert_eq!(rate, 48000);
    assert!(
        samples.abs_diff(reference_samples) <= 4096,
        "sample count differs by more than ~2 frames"
    );
    assert!(peak < 2e-6, "peak difference {peak}");
    assert!(rms < 2e-7, "rms difference {rms}");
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
