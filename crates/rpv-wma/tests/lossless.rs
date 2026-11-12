//! WMA Lossless against FFmpeg's `wmalossless` decoder, sample for sample.
//!
//! The committed fixtures are public samples: the FATE 24-bit "Mega Weird" test file and a
//! stream-copied 16-bit cut of the FATE `luckynight` file (`scripts/fetch-wma-family.sh`
//! recuts it). The four full FATE files are an opt-in run over `test-data/wma-family`.
//! The decoder is integer only, so the comparison is exact: FFmpeg's raw `s16`/`s32` output
//! against [`Decoder::decode_packet_raw`] plus the end-of-stream drain.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet, Rational};
use rpv_wma::lossless::Decoder;
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURES: &[(&str, u32)] = &[
    ("lossless-44k-16bit.wma", 16),
    ("lossless-48k-24bit-mega-weird.wma", 24),
];

/// Native decode of every packet and the drain, interleaved, with rejected packet indices.
fn decode_lossless(stream: &Stream) -> (Vec<i32>, Vec<usize>) {
    let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (index, packet) in stream.packets.iter().enumerate() {
        match decoder.decode_packet_raw(packet, &mut out) {
            Ok(()) => {}
            Err(rpv_core::Error::Invalid(_)) => errors.push(index),
            Err(error) => panic!("packet {index}: {error}"),
        }
    }
    out.extend(decoder.drain_raw());
    (out, errors)
}

/// FFmpeg's interleaved integer decode in the decoder's own sample format.
fn ffmpeg_raw(path: &Path, bits: u32) -> Vec<i32> {
    let format = if bits == 16 { "s16le" } else { "s32le" };
    let output = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or("/usr/bin/ffmpeg".into()))
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", format, "-"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{path:?}");
    if bits == 16 {
        let (samples, _) = output.stdout.as_chunks::<2>();
        samples
            .iter()
            .map(|c| i32::from(i16::from_le_bytes(*c)))
            .collect()
    } else {
        let (samples, _) = output.stdout.as_chunks::<4>();
        samples.iter().map(|c| i32::from_le_bytes(*c)).collect()
    }
}

/// Checks the native decode of `stream` equals FFmpeg's decode of `path` exactly.
fn check(path: &Path, stream: &Stream) -> usize {
    let started = std::time::Instant::now();
    let (native, rejected) = decode_lossless(stream);
    let elapsed = started.elapsed().as_secs_f64();
    let decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    let reference = ffmpeg_raw(path, decoder.bits_per_sample());
    let name = path.file_name().unwrap().to_string_lossy();
    let prefix = native
        .iter()
        .zip(&reference)
        .take_while(|(a, b)| a == b)
        .count();
    assert_eq!(
        native.len(),
        reference.len(),
        "{name}: sample count (the first {prefix} samples are equal)"
    );
    if let Some(at) = native.iter().zip(&reference).position(|(a, b)| a != b) {
        panic!(
            "{name}: first difference at sample {at} (frame {}): {} vs {}",
            at / decoder.channels(),
            native[at],
            reference[at]
        );
    }
    eprintln!(
        "{name}: rate={} channels={} bits={} extradata={:02x?} block_align={} packets={} \
         rejected={rejected:?} samples={} bit-exact speed={:.0}x",
        stream.info.sample_rate,
        decoder.channels(),
        decoder.bits_per_sample(),
        stream.info.extradata,
        stream.coding.block_align,
        stream.packets.len(),
        native.len(),
        native.len() as f64
            / decoder.channels() as f64
            / f64::from(stream.info.sample_rate)
            / elapsed.max(1e-9)
    );
    native.len()
}

#[test]
fn fixtures_equal_live_ffmpeg_bit_for_bit() {
    for &(name, bits) in FIXTURES {
        let path = data(name);
        let native = read_asf(&path);
        assert_eq!(
            Decoder::new(&native.info, native.coding)
                .unwrap()
                .bits_per_sample(),
            bits
        );
        assert!(check(&path, &native) > 20_000, "{name}");
        // The native demuxer and FFmpeg's packet split give the same samples.
        let split = read_with_ffmpeg_packets(&path);
        assert_eq!(
            decode_lossless(&split).0,
            decode_lossless(&native).0,
            "{name}"
        );
    }
}

/// The pinned public files of `scripts/fetch-wma-family.sh` that are WMA Lossless.
fn external_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/wma-family");
    [
        "fate-Mega_Weird_Audio_Test_24bit.wma",
        "fate-g2_24bit.wma",
        "fate-luckynight-partial.wma",
        "fate-master_audio_2.0_24bit.wma",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

#[test]
#[ignore = "external files: scripts/fetch-wma-family.sh, or RPV_WMA_LOSSLESS_FILES"]
fn external_files_equal_ffmpeg() {
    let files = std::env::var("RPV_WMA_LOSSLESS_FILES").map_or_else(
        |_| external_files(),
        |list| list.split(':').map(PathBuf::from).collect(),
    );
    for path in files {
        assert!(path.exists(), "{} is missing", path.display());
        check(&path, &read_with_ffmpeg_packets(&path));
    }
}

#[test]
fn audio_decoder_continues_timestamps_drains_and_restarts_after_flush() {
    let stream = read_asf(&data("lossless-44k-16bit.wma"));
    let (expected, _) = decode_lossless(&stream);
    let mut info = stream.info.clone();
    info.time_base = Rational { num: 1, den: 44100 };
    let mut decoder = Decoder::new(&info, stream.coding).unwrap();
    assert_eq!((decoder.channels(), decoder.sample_rate()), (2, 44100));
    assert_eq!(decoder.channel_mask(), 3);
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
    let mut collect = |decoder: &mut Decoder, samples: &mut Vec<f32>| {
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!((frame.channels, frame.sample_rate), (2, 44100));
            if let Some(next) = next {
                assert_eq!(frame.pts, next);
            }
            next = Some(frame.pts + frame.samples.len() as i64 / 2);
            samples.extend(frame.samples);
        }
    };
    for index in 0..stream.packets.len() {
        decoder
            .send(&packet(index, (index == 0).then_some(1000)))
            .unwrap();
        collect(&mut decoder, &mut samples);
    }
    decoder.finish();
    collect(&mut decoder, &mut samples);
    decoder.finish();
    assert!(decoder.receive().unwrap().is_none());
    let expected: Vec<f32> = expected.iter().map(|&s| s as f32 / 32768.0).collect();
    assert_eq!(samples, expected);

    // After a flush the decoder waits for the next packet start and a seekable tile.
    decoder.flush();
    let mut after = Vec::new();
    for index in 1..stream.packets.len() {
        let _ = decoder.send(&packet(index, None));
        while let Some(frame) = decoder.receive().unwrap() {
            after.extend(frame.samples);
        }
    }
    decoder.finish();
    while let Some(frame) = decoder.receive().unwrap() {
        after.extend(frame.samples);
    }
    assert!(!after.is_empty() && after.len() < expected.len());
    assert_eq!(after[..], expected[expected.len() - after.len()..]);
}

#[test]
fn bad_parameters_are_reported() {
    let stream = read_asf(&data("lossless-48k-24bit-mega-weird.wma"));
    let mut info = stream.info.clone();
    assert!(Decoder::new(&info, stream.coding).is_ok());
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
    // 20-bit samples.
    let mut info = stream.info.clone();
    info.extradata[0] = 20;
    assert!(matches!(
        Decoder::new(&info, stream.coding),
        Err(rpv_core::Error::Invalid(_))
    ));
    // Nine speakers.
    let mut info = stream.info.clone();
    info.extradata[2..6].copy_from_slice(&0x1ffu32.to_le_bytes());
    assert!(matches!(
        Decoder::new(&info, stream.coding),
        Err(rpv_core::Error::Unsupported(_))
    ));
    let mut info = stream.info.clone();
    info.codec = rpv_core::Codec::Other("wmapro".into());
    assert!(Decoder::new(&info, stream.coding).is_err());
    // A short packet is rejected and the decoder continues with the next one.
    let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
    let mut out = Vec::new();
    assert!(
        decoder
            .decode_packet_raw(&stream.packets[0][..2], &mut out)
            .is_err()
    );
    for packet in &stream.packets {
        decoder.decode_packet_raw(packet, &mut out).unwrap();
    }
}
