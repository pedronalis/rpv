//! WMA Pro against FFmpeg's `wmapro` decoder, frame by frame.
//!
//! The committed fixtures (`tests/data/pro-*.wma`) are public samples: the FATE 5.1 cut and
//! stream-copied cuts of samples.ffmpeg.org files (7.1, 24-bit 96 kHz stereo, 16 kHz mono
//! with length-prefixed frames); `scripts/fetch-wma-family.sh` fetches the sources and recuts them. The full
//! files are an opt-in run over `test-data/wma-family` (`scripts/fetch-wma-family.sh`).
//!
//! Everything but the inverse MDCT follows the reference operation by operation; the FFT
//! factorisation rounds differently, which leaves at most 2.1e-7 at full scale over the
//! eight sample files (2.6 hours of 1 to 8 channel audio). [`TOLERANCE`] keeps the WMA v1/v2
//! bound.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet, Rational};
use rpv_wma::pro::Decoder;
use std::path::{Path, PathBuf};

/// Peak absolute difference allowed against FFmpeg in every frame.
const TOLERANCE: f32 = 2e-6;

const FIXTURES: &[(&str, u16)] = &[
    ("pro-48k-5.1-latin.wma", 6),
    ("pro-48k-7.1.wma", 8),
    ("pro-48k-5.1-24bit.wma", 6),
    ("pro-96k-24bit-stereo.wma", 2),
    ("pro-16k-mono.wma", 1),
];

/// Native decode of every packet, interleaved, with the indices of rejected packets.
fn decode_pro(stream: &Stream) -> (Vec<f32>, Vec<usize>) {
    let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (index, packet) in stream.packets.iter().enumerate() {
        match decoder.decode_packet(packet) {
            Ok(samples) => out.extend(samples),
            Err(rpv_core::Error::Invalid(_)) => errors.push(index),
            Err(error) => panic!("packet {index}: {error}"),
        }
    }
    (out, errors)
}

/// Compares the native decode of `stream` with FFmpeg's decode of `path` frame by frame.
fn check(path: &Path, stream: &Stream) -> Comparison {
    let started = std::time::Instant::now();
    let (native, rejected) = decode_pro(stream);
    let elapsed = started.elapsed().as_secs_f64();
    let reference = ffmpeg(path);
    let context = path.display().to_string();
    let frame = 2048 * usize::from(stream.info.channels);
    let c = compare(&native, &reference, frame, &context);
    for (index, peak) in c.frame_peaks.iter().enumerate() {
        assert!(*peak <= TOLERANCE, "{context} frame {index}: peak {peak}");
    }
    eprintln!(
        "{}: rate={} channels={} extradata={:02x?} block_align={} packets={} \
         rejected={rejected:?} samples={} peak={:.3e} rms={:.3e} speed={:.0}x",
        path.file_name().unwrap().to_string_lossy(),
        stream.info.sample_rate,
        stream.info.channels,
        stream.info.extradata,
        stream.coding.block_align,
        stream.packets.len(),
        c.samples,
        c.peak,
        c.rms,
        c.samples as f64
            / f64::from(stream.info.channels)
            / f64::from(stream.info.sample_rate)
            / elapsed.max(1e-9)
    );
    c
}

#[test]
fn fixtures_match_live_ffmpeg_in_every_frame() {
    for &(name, channels) in FIXTURES {
        let path = data(name);
        // The native demuxer and FFmpeg's packet split give the same PCM.
        let native = read_asf(&path);
        assert_eq!(native.info.channels, channels, "{name}");
        let c = check(&path, &native);
        assert!(c.samples > 20_000, "{name}");
        assert!(c.peak > 0.0 || c.rms == 0.0);
        let split = read_with_ffmpeg_packets(&path);
        assert_eq!(decode_pro(&split).0, decode_pro(&native).0, "{name}");
    }
}

/// The pinned public files of `scripts/fetch-wma-family.sh` that are WMA Pro.
fn external_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/wma-family");
    [
        "fate-Beethovens_9th-1_small.wma",
        "fate-latin_192_mulitchannel_cut.wma",
        "8_Channel_ID.wma",
        "classical_16_16_1_8000_off_0_off_1_29.wma",
        "classical_22_16_1_14000_v3c_0_extend_0_29.wma",
        "classical_22_16_2_16000_v3c_0_exclusive_0_29.wma",
        "Classical_48_24_6_Q25_2_3.wma",
        "Classical_96_24_2_Q75_2_3.wma",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

#[test]
#[ignore = "external files: scripts/fetch-wma-family.sh, or RPV_WMA_PRO_FILES"]
fn external_files_match_ffmpeg() {
    let files = std::env::var("RPV_WMA_PRO_FILES").map_or_else(
        |_| external_files(),
        |list| list.split(':').map(PathBuf::from).collect(),
    );
    let mut peak = 0f32;
    for path in files {
        assert!(path.exists(), "{} is missing", path.display());
        peak = peak.max(check(&path, &read_with_ffmpeg_packets(&path)).peak);
    }
    eprintln!("overall peak={peak:.3e}");
}

#[test]
fn audio_decoder_continues_timestamps_and_restarts_after_flush() {
    let stream = read_asf(&data("pro-16k-mono.wma"));
    let (expected, _) = decode_pro(&stream);
    let mut info = stream.info.clone();
    info.time_base = Rational { num: 1, den: 16000 };
    let mut decoder = Decoder::new(&info, stream.coding).unwrap();
    assert_eq!((decoder.channels(), decoder.sample_rate()), (1, 16000));
    assert_eq!(decoder.channel_mask(), 4);
    let packet = |index: usize, pts: Option<i64>| Packet {
        stream: 0,
        pts,
        dts: None,
        duration: None,
        keyframe: true,
        data: stream.packets[index].clone(),
    };
    let mut samples = Vec::new();
    let mut next = None;
    for index in 0..stream.packets.len() {
        decoder
            .send(&packet(index, (index == 0).then_some(1000)))
            .unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!((frame.channels, frame.sample_rate), (1, 16000));
            if let Some(next) = next {
                assert_eq!(frame.pts, next);
            }
            next = Some(frame.pts + frame.samples.len() as i64);
            samples.extend(frame.samples);
        }
    }
    assert_eq!(samples, expected);

    // After a flush the decoder resynchronises at the next packet and skips one frame, as
    // the reference does after a seek.
    decoder.flush();
    let mut after = Vec::new();
    for index in 3..stream.packets.len() {
        decoder.send(&packet(index, None)).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            after.extend(frame.samples);
        }
    }
    assert!(!after.is_empty() && after.len() < expected.len());
    assert!(after.iter().all(|sample| sample.is_finite()));
}

#[test]
fn bad_parameters_are_reported() {
    let stream = read_asf(&data("pro-48k-5.1-latin.wma"));
    let mut info = stream.info.clone();
    assert!(Decoder::new(&info, stream.coding).is_ok());
    // No block alignment or short extradata: the reference refuses these too.
    let mut coding = stream.coding;
    coding.block_align = 0;
    assert!(matches!(
        Decoder::new(&info, coding),
        Err(rpv_core::Error::Unsupported(_))
    ));
    info.extradata.truncate(10);
    assert!(matches!(
        Decoder::new(&info, stream.coding),
        Err(rpv_core::Error::Unsupported(_))
    ));
    // A mask with more speakers than the container's channels.
    let mut info = stream.info.clone();
    info.channels = 2;
    assert!(Decoder::new(&info, stream.coding).is_err());
    // 128 subframes per frame.
    let mut info = stream.info.clone();
    info.extradata[14] |= 0x38;
    assert!(matches!(
        Decoder::new(&info, stream.coding),
        Err(rpv_core::Error::Invalid(_))
    ));
    let mut info = stream.info.clone();
    info.codec = rpv_core::Codec::Other("wmav2".into());
    assert!(Decoder::new(&info, stream.coding).is_err());
    // A short packet is rejected and the decoder continues with the next one.
    let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    assert!(decoder.decode_packet(&stream.packets[0][..100]).is_err());
    for packet in &stream.packets[..3] {
        decoder.decode_packet(packet).unwrap();
    }
}
