//! FFmpeg oracle tests for the FLAC decoder.
//!
//! `tiny_fixture_hashes` runs in the normal suite and checks the committed fixture against
//! hashes produced once by FFmpeg. The heavier tests are opt-in:
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-flac --test oracle -- --ignored --nocapture
//! ```
//!
//! They encode the FATE reference WAVs with FFmpeg into `target/flac-corpus/` (16 bit channel
//! modes, FIXED and both LPC solvers, 24 and 32 bit, an 8 bit file and a 5.1 file), decode three
//! real FLAC albums from `/media/SSD` (read-only), and decode the Matroska `A_FLAC` fixtures in
//! `test-data/`. Every frame's native integer PCM is hashed with the MD5 implementation in
//! `common` and compared with `ffmpeg -c:a pcm_s{8,16,24,32}le -f framemd5`.

mod common;

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_flac::{DecodedFrame, FlacFile};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn pcm(frame: &DecodedFrame) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.samples.len() * (frame.bits_per_sample as usize / 8));
    for sample in &frame.samples {
        match frame.bits_per_sample {
            8 => out.push(*sample as i8 as u8),
            16 => out.extend_from_slice(&(*sample as i16).to_le_bytes()),
            24 => out.extend_from_slice(&sample.to_le_bytes()[..3]),
            32 => out.extend_from_slice(&sample.to_le_bytes()),
            other => panic!("no PCM container for {other} bits"),
        }
    }
    out
}

#[derive(Debug)]
struct OracleFrame {
    pts: i64,
    duration: i64,
    size: i64,
    hash: String,
}

fn codec(bits: u32) -> String {
    match bits {
        8 => "pcm_s8".into(),
        16 => "pcm_s16le".into(),
        24 => "pcm_s24le".into(),
        32 => "pcm_s32le".into(),
        other => panic!("no oracle codec for {other} bits"),
    }
}

fn oracle(path: &Path, bits: u32) -> Vec<OracleFrame> {
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", &codec(bits), "-f", "framemd5", "-"])
        .output()
        .expect("ffmpeg is required for the FLAC oracle");
    assert!(
        output.status.success(),
        "ffmpeg {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            assert_eq!(fields.len(), 6, "framemd5 line {line}");
            OracleFrame {
                pts: fields[2].parse().unwrap(),
                duration: fields[3].parse().unwrap(),
                size: fields[4].parse().unwrap(),
                hash: fields[5].into(),
            }
        })
        .collect()
}

/// Decodes a native file and lists `(pts, duration, size, hash)` per frame.
fn decoded_frames(path: &Path) -> Vec<OracleFrame> {
    let mut file = FlacFile::open(path).expect("open native FLAC");
    let bits = file.streaminfo().bits_per_sample;
    let mut frames = Vec::new();
    let mut pts = 0i64;
    while let Some(frame) = file.next_frame().expect("decode frame") {
        let data = pcm(&frame);
        frames.push(OracleFrame {
            pts,
            duration: frame.block_size as i64,
            size: data.len() as i64,
            hash: common::hex(&common::md5(&data)),
        });
        assert!(frame.crc_ok || frame.samples.iter().all(|s| *s == 0));
        assert_eq!(frame.bits_per_sample, bits);
        pts += frame.block_size as i64;
    }
    frames
}

fn compare_native(path: &Path) -> usize {
    let bits = FlacFile::open(path).unwrap().streaminfo().bits_per_sample;
    let ours = decoded_frames(path);
    let reference = oracle(path, bits);
    assert_eq!(
        ours.len(),
        reference.len(),
        "{} frame count",
        path.display()
    );
    for (index, (left, right)) in ours.iter().zip(&reference).enumerate() {
        assert_eq!(left.pts, right.pts, "{} frame {index} pts", path.display());
        assert_eq!(
            left.duration,
            right.duration,
            "{} frame {index} duration",
            path.display()
        );
        assert_eq!(
            left.size,
            right.size,
            "{} frame {index} size",
            path.display()
        );
        assert_eq!(
            left.hash,
            right.hash,
            "{} frame {index} samples",
            path.display()
        );
    }
    ours.len()
}

const TINY_HASHES: [&str; 12] = [
    "55d6c8759d32518b17aab4abcad90fb0",
    "b42f47657b5234356c70754b71f53cca",
    "0f0034c56644dabe86e5936a9d6d876e",
    "b55a19fca591364797707c2ec7c7cfb3",
    "59599ad16a170a3308d9e6fb6b802931",
    "cc071d41fc1726bb3d0c31c29551cd48",
    "d69b8c21673cba966d94e5ae01957181",
    "7fe25f4d32eba00fbf402313e8c2e096",
    "a66928338ce6b2b5d7a880dddc21f414",
    "638b7953e9468081b560976880466fd1",
    "1495c27548b4dc5bd3294058d73fc473",
    "ba57a70f9d8efec8f24d3df2df0d6ca2",
];

#[test]
fn tiny_fixture_hashes() {
    let frames = decoded_frames(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/tiny.flac")
            .as_path(),
    );
    assert_eq!(frames.len(), TINY_HASHES.len());
    for (frame, expected) in frames.iter().zip(TINY_HASHES) {
        assert_eq!(frame.hash, expected);
    }
    assert_eq!(frames.iter().map(|f| f.duration).sum::<i64>(), 2205);
}

fn fate_corpus() -> Vec<PathBuf> {
    let directory = workspace().join("target/flac-corpus");
    let reference = workspace().join("target/fate/audio-reference");
    let recipes: [(&str, &str, &[&str]); 10] = [
        (
            "16-indep.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-ch_mode", "indep"],
        ),
        (
            "16-leftside.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-ch_mode", "left_side"],
        ),
        (
            "16-rightside.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-ch_mode", "right_side"],
        ),
        (
            "16-midside.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-ch_mode", "mid_side"],
        ),
        (
            "16-fixed.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-lpc_type", "fixed"],
        ),
        (
            "16-cholesky.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-lpc_type", "cholesky"],
        ),
        (
            "16-levinson.flac",
            "luckynight_2ch_44kHz_s16.wav",
            &["-lpc_type", "levinson"],
        ),
        (
            "24-comp8.flac",
            "divertimenti_2ch_96kHz_s24.wav",
            &["-compression_level", "8"],
        ),
        (
            "32-wasted.flac",
            "drums_2ch_44kHz_s32_wastedbits.wav",
            &["-strict", "experimental"],
        ),
        ("rice-params.flac", "chorusnoise_2ch_44kHz_s16.wav", &[]),
    ];
    if !directory.is_dir() {
        fs::create_dir_all(&directory).unwrap();
    }
    let mut paths = Vec::new();
    for (name, source, options) in recipes {
        let path = directory.join(name);
        let source_path = reference.join(source);
        if !source_path.is_file() {
            panic!("missing FATE sample {}", source_path.display());
        }
        let stale = !path.is_file();
        if stale {
            let status = Command::new(ffmpeg_bin())
                .args(["-v", "error", "-y", "-i"])
                .arg(&source_path)
                .args(["-c:a", "flac"])
                .args(options)
                .arg(&path)
                .status()
                .expect("ffmpeg encode");
            assert!(status.success(), "could not encode {}", path.display());
        }
        paths.push(path);
    }
    // The 8 bit and 5.1 files need a source the FLAC encoder accepts as such.
    let eight = directory.join("8-bit.flac");
    if !eight.is_file() {
        let wav = directory.join("8.wav");
        let _ = fs::remove_file(&wav);
        let status = Command::new("sox")
            .arg(reference.join("luckynight_2ch_44kHz_s16.wav"))
            .args(["-b", "8"])
            .arg(&wav)
            .status()
            .expect("sox");
        assert!(status.success());
        let status = Command::new("flac")
            .args(["-s", "-f", "-8", "-o"])
            .arg(&eight)
            .arg(&wav)
            .status()
            .expect("flac");
        assert!(status.success());
        let _ = fs::remove_file(wav);
    }
    paths.push(eight);

    let surround = directory.join("24-51.flac");
    if !surround.is_file() {
        let wav = directory.join("51.wav");
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("aevalsrc=0.2*sin(2*PI*440*t)|0.2*sin(2*PI*550*t)|0.2*sin(2*PI*660*t)|0.2*sin(2*PI*770*t)|0.2*sin(2*PI*880*t)|0.2*sin(2*PI*990*t):s=48000:d=3:c=5.1")
            .args(["-c:a", "pcm_s24le"])
            .arg(&wav)
            .status()
            .expect("ffmpeg surround");
        assert!(status.success());
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-y", "-i"])
            .arg(&wav)
            .args(["-c:a", "flac"])
            .arg(&surround)
            .status()
            .expect("ffmpeg surround encode");
        assert!(status.success());
        let _ = fs::remove_file(wav);
    }
    paths.push(surround);
    paths
}

const REAL: [&str; 3] = [
    "/media/SSD/Musica/proderics & melodybloom/01 - proderics & melodybloom - wasted time.flac",
    "/media/SSD/Musica/proderics/01 - proderics - whistle.flac",
    "/media/SSD/Musica/The Smiths/03 - The Smiths - I Know It's Over (2011 Remaster).flac",
];

#[test]
#[ignore = "FATE corpus and three real albums against FFmpeg"]
fn native_matches_ffmpeg() {
    let mut files = 0;
    let mut frames = 0;
    for path in fate_corpus() {
        let count = compare_native(&path);
        println!("{}: {count} frames", path.display());
        files += 1;
        frames += count;
    }
    for path in REAL {
        let path = Path::new(path);
        if !path.is_file() {
            println!("skipping missing real file {}", path.display());
            continue;
        }
        let count = compare_native(path);
        println!("{}: {count} frames", path.display());
        files += 1;
        frames += count;
    }
    assert!(files >= 12, "only {files} native files compared");
    println!("native: {files} files, {frames} frames bit exact");
}

#[test]
#[ignore = "Matroska A_FLAC fixtures against FFmpeg"]
fn matroska_matches_ffmpeg() {
    let mut files = 0;
    let mut frames = 0;
    for name in [
        "flac.mka",
        "matrix-h264-flac.mkv",
        "matrix-av1-flac.mkv",
        "matrix-hevc-flac.mkv",
    ] {
        let path = workspace().join("test-data").join(name);
        if !path.is_file() {
            println!("skipping missing {}", path.display());
            continue;
        }
        let mut demuxer = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let stream = demuxer
            .streams()
            .iter()
            .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Flac)
            .cloned()
            .expect("FLAC track");
        let mut decoder = rpv_flac::Decoder::new(&stream).unwrap();
        let mut ours = Vec::new();
        loop {
            match demuxer.read_packet() {
                Ok(Some(packet)) if packet.stream == stream.index => {
                    for (pts, frame) in decoder.decode_packet(&packet.data, packet.pts).unwrap() {
                        let data = pcm(&frame);
                        ours.push(OracleFrame {
                            pts,
                            duration: frame.block_size as i64,
                            size: data.len() as i64,
                            hash: common::hex(&common::md5(&data)),
                        });
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => panic!("demux {}: {error}", path.display()),
            }
        }
        let reference = oracle(&path, 16);
        assert_eq!(ours.len(), reference.len(), "{} frames", path.display());
        for (index, (left, right)) in ours.iter().zip(&reference).enumerate() {
            assert_eq!(
                left.size,
                right.size,
                "{} frame {index} size",
                path.display()
            );
            assert_eq!(
                left.hash,
                right.hash,
                "{} frame {index} samples",
                path.display()
            );
            // FFmpeg rescales the Matroska millisecond time base to 1/sample_rate for the muxer,
            // so the packet timestamps belong to the demuxer, not to this decoder.
        }
        println!("{}: {} frames", path.display(), ours.len());
        files += 1;
        frames += ours.len();
    }
    assert!(files >= 4, "only {files} Matroska files compared");
    println!("matroska: {files} files, {frames} frames bit exact");
}

#[test]
#[ignore = "decode speed in seconds of audio per second of CPU"]
fn decode_speed() {
    let path = Path::new(REAL[0]);
    if !path.is_file() {
        panic!("missing {}", path.display());
    }
    let mut file = FlacFile::open(path).unwrap();
    let rate = file.streaminfo().sample_rate as f64;
    let started = std::time::Instant::now();
    let mut samples = 0u64;
    let mut frames = 0u64;
    while let Some(frame) = file.next_frame().unwrap() {
        samples += frame.block_size as u64;
        frames += 1;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let audio = samples as f64 / rate;
    println!(
        "{}: {frames} frames, {audio:.3} s audio in {elapsed:.3} s CPU = {:.1}x realtime",
        path.display(),
        audio / elapsed
    );
    assert_eq!(samples, file.streaminfo().total_samples);
}
