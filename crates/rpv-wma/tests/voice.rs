//! WMA Voice against FFmpeg's `wmavoice` decoder, within a tolerance.
//!
//! The committed fixtures are stream-copied cuts of the public samples (`voice-*.wma`); the
//! full public samples are an opt-in run over
//! `test-data/wma-family` (`scripts/fetch-wma-family.sh`).
//!
//! Why not bit exact: the bitstream, excitation and LPC synthesis follow the reference, but
//! the postfilter (Wiener denoise and adaptive gain) runs FFmpeg's single precision FFTs, which
//! this decoder evaluates in double precision. The postfilter rounds the log spectrum and the
//! phase to integer table indices, so an input that differs in the last float bit can pick the
//! neighbouring index; the difference then decays over a few frames through the synthesis
//! filters. A 3e-6 relative perturbation of the forward FFT alone moves the worst superframe
//! of the 11 kbit/s file from 3.7e-4 to 1.9e-3, the same order as the differences below.
//! Measured against FFmpeg 8.1 (peak error in any 480-sample superframe, SNR of the whole file):
//!
//! | file | peak | SNR |
//! |---|---|---|
//! | CBR-7K | 1.7e-6 | 130.9 dB |
//! | CBR-11K | 3.7e-4 | 95.5 dB |
//! | CBR-19K | 3.7e-3 | 75.9 dB |
//! | wmav_8 | 9.2e-7 | 132 dB |
//! | wmv3-wmaspeeech | 1.0e-4 | 93.2 dB |
//!
//! A decoding bug (a wrong pulse, gain or LSP) breaks a whole frame by the size of the signal
//! and drops the SNR below 40 dB, so the bounds below separate the two.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet, Rational};
use rpv_wma::voice::Decoder;
use std::path::{Path, PathBuf};

/// Largest error allowed on any sample (full scale is 1.0).
const PEAK_TOLERANCE: f32 = 5e-3;
/// Smallest whole-file signal-to-error ratio allowed.
const SNR_FLOOR_DB: f64 = 70.0;

/// Native decode of every packet and the drain, with the indices of rejected packets.
fn decode_voice(stream: &Stream) -> (Vec<f32>, Vec<usize>) {
    let mut decoder = Decoder::new(&stream.info, stream.coding.block_align).unwrap();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (index, packet) in stream.packets.iter().enumerate() {
        match decoder.decode_packet(packet, &mut out) {
            Ok(()) => {}
            Err(rpv_core::Error::Invalid(_)) => errors.push(index),
            Err(error) => panic!("packet {index}: {error}"),
        }
    }
    out.extend(decoder.drain());
    (out, errors)
}

/// Checks the native decode of `stream` against FFmpeg's of `path`; returns the sample count.
fn check(path: &Path, stream: &Stream) -> usize {
    let started = std::time::Instant::now();
    let (native, rejected) = decode_voice(stream);
    let elapsed = started.elapsed().as_secs_f64();
    let reference = ffmpeg(path);
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    let c = compare(&native, &reference, 480, &name);
    let signal: f64 = reference.iter().map(|s| f64::from(*s).powi(2)).sum();
    let snr = 10.0 * (signal / (c.rms.powi(2) * c.samples as f64).max(1e-30)).log10();
    eprintln!(
        "{name}: rate={} block_align={} packets={} rejected={rejected:?} samples={} \
         peak={:.3e} rms={:.3e} snr={snr:.1} dB speed={:.0}x",
        stream.info.sample_rate,
        stream.coding.block_align,
        stream.packets.len(),
        c.samples,
        c.peak,
        c.rms,
        c.samples as f64 / f64::from(stream.info.sample_rate) / elapsed.max(1e-9)
    );
    assert!(c.peak <= PEAK_TOLERANCE, "{name}: peak {:.3e}", c.peak);
    assert!(snr >= SNR_FLOOR_DB, "{name}: SNR {snr:.1} dB");
    c.samples
}

#[test]
fn fixture_matches_live_ffmpeg() {
    let path = data("voice-8k-cbr-7k.wma");
    let native = read_asf(&path);
    assert!(check(&path, &native) > 30_000);
    // The native demuxer and FFmpeg's packet split give the same samples.
    assert_eq!(
        decode_voice(&read_with_ffmpeg_packets(&path)).0,
        decode_voice(&native).0
    );
}

/// Stream-copied cuts of the public samples: 7, 11 and 19 kbit/s CBR, a 2 s 11 kbit/s cut and
/// the wmav_8 file that mixes WMA Pro superframes into the voice stream.
#[test]
fn committed_cuts_match_live_ffmpeg() {
    for name in [
        "voice-8k-cbr7k.wma",
        "voice-8k-cbr11k.wma",
        "voice-8k-cbr11k-2s.wma",
        "voice-16k-cbr19k.wma",
        "voice-8k-wmav8.wma",
    ] {
        let path = data(name);
        check(&path, &read_asf(&path));
    }
}

#[test]
fn the_music_superframes_of_wmav8_are_rejected_like_ffmpeg() {
    let (samples, rejected) = decode_voice(&read_asf(&data("voice-8k-wmav8.wma")));
    // FFmpeg reports "WMAPro-in-WMAVoice" for each of the first 24 packets.
    assert_eq!(rejected, (0..24).collect::<Vec<_>>());
    assert!(samples.iter().any(|s| s.abs() > 0.1));
}

fn external_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/wma-family");
    [
        "fate-streaming_CBR-7K.wma",
        "fate-streaming_CBR-11K.wma",
        "fate-streaming_CBR-19K.wma",
        "wmav_8.wma",
        "wmv3-wmaspeeech.wmv",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

#[test]
#[ignore = "external files: scripts/fetch-wma-family.sh, or RPV_WMA_VOICE_FILES"]
fn external_files_match_ffmpeg() {
    let files = std::env::var("RPV_WMA_VOICE_FILES").map_or_else(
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
    let stream = read_asf(&data("voice-8k-cbr-7k.wma"));
    let (expected, _) = decode_voice(&stream);
    let mut info = stream.info.clone();
    info.time_base = Rational { num: 1, den: 8000 };
    let mut decoder = Decoder::new(&info, stream.coding.block_align).unwrap();
    assert_eq!(decoder.sample_rate(), 8000);
    assert!(decoder.has_postfilter());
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
            assert_eq!((frame.channels, frame.sample_rate), (1, 8000));
            if let Some(next) = next {
                assert_eq!(frame.pts, next);
            }
            next = Some(frame.pts + frame.samples.len() as i64);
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
    assert_eq!(samples, expected);

    // After a flush the decoder restarts from the reset state and keeps decoding.
    decoder.flush();
    let mut after = Vec::new();
    for index in stream.packets.len() / 2..stream.packets.len() {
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
    assert!(after.iter().all(|s| s.is_finite()));
}

#[test]
fn bad_parameters_are_reported() {
    let stream = read_asf(&data("voice-8k-cbr-7k.wma"));
    let block_align = stream.coding.block_align;
    assert!(Decoder::new(&stream.info, block_align).is_ok());
    assert!(matches!(
        Decoder::new(&stream.info, 0),
        Err(rpv_core::Error::Invalid(_))
    ));
    let mut info = stream.info.clone();
    info.extradata.truncate(40);
    assert!(matches!(
        Decoder::new(&info, block_align),
        Err(rpv_core::Error::Invalid(_))
    ));
    // Denoise strength 15.
    let mut info = stream.info.clone();
    info.extradata[18] |= 0x3c;
    assert!(matches!(
        Decoder::new(&info, block_align),
        Err(rpv_core::Error::Invalid(_))
    ));
    let mut info = stream.info.clone();
    info.sample_rate = 96_000;
    assert!(matches!(
        Decoder::new(&info, block_align),
        Err(rpv_core::Error::Unsupported(_))
    ));
    let mut info = stream.info.clone();
    info.codec = rpv_core::Codec::Other("wmapro".into());
    assert!(matches!(
        Decoder::new(&info, block_align),
        Err(rpv_core::Error::Unsupported(_))
    ));
    // Truncated and garbage packets are rejected; the decoder continues with the next ones.
    let mut decoder = Decoder::new(&stream.info, block_align).unwrap();
    let mut out = Vec::new();
    let _ = decoder.decode_packet(&stream.packets[3][..5], &mut out);
    let _ = decoder.decode_packet(&vec![0xff; stream.packets[3].len()], &mut out);
    for packet in &stream.packets {
        let _ = decoder.decode_packet(packet, &mut out);
    }
    assert!(out.len() > 30_000 && out.iter().all(|s| s.is_finite()));
}
