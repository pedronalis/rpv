//! Output channel order against FFmpeg.
//!
//! `tones51.opus` is a 5.1 tone encoded by FFmpeg's libopus wrapper: each input channel carries
//! a different frequency (300/400/500/600/700/800 Hz in the native FL,FR,FC,LFE,BL,BR order).
//! Decoding it with FFmpeg and taking the peak of every output channel returns exactly those
//! frequencies in that order, which pins FFmpeg's output to its native 5.1 layout. The header of
//! that file, streams 4 / coupled 2 / mapping `[0,4,1,2,3,5]`, is what the expected list below
//! maps: Vorbis order gets permuted back to the native layout through the Vorbis offset table.

use rpv_core::{Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::path::Path;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name),
    )
    .expect("fixture")
}

#[test]
fn five_one_channels_land_in_ffmpeg_order() {
    let demux = OggDemuxer::from_bytes(fixture("tones51.opus")).expect("open");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("audio");
    let decoder = Decoder::new(&stream).expect("decoder");
    let head = decoder.head();
    assert_eq!(head.channels, 6);
    assert_eq!(head.mapping_family, 1);
    assert_eq!(head.stream_count, 4);
    assert_eq!(head.coupled_count, 2);
    assert_eq!(head.mapping, vec![0, 4, 1, 2, 3, 5]);
    assert_eq!(
        decoder.channels(),
        &[
            Some((0, 0)), // FL 300 Hz
            Some((0, 1)), // FR 400 Hz
            Some((2, 0)), // FC 500 Hz
            Some((3, 0)), // LFE 600 Hz
            Some((1, 0)), // BL 700 Hz
            Some((1, 1)), // BR 800 Hz
        ]
    );
}

#[test]
fn family_255_keeps_the_mapping_order_and_pads_silence() {
    let mut extradata = b"OpusHead".to_vec();
    extradata.extend_from_slice(&[1, 4, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 255]);
    extradata.extend_from_slice(&[2, 1, 2, 0, 255, 1]);
    let decoder = Decoder::from_extradata(
        &extradata,
        rpv_core::Rational {
            num: 1,
            den: 48_000,
        },
    )
    .expect("decoder");
    assert_eq!(
        decoder.channels(),
        &[Some((1, 0)), Some((0, 0)), None, Some((0, 1))]
    );
    assert_eq!(decoder.head().pre_skip, 312);
}

#[test]
fn five_one_decodes_each_input_frequency_in_the_right_channel() {
    let bytes = fixture("tones51.opus");
    let mut demux = OggDemuxer::from_bytes(bytes).expect("open");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("audio");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut channels = vec![Vec::new(); 6];
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        rpv_core::AudioDecoder::send(&mut decoder, &packet).expect("decode");
        while let Some(frame) = rpv_core::AudioDecoder::receive(&mut decoder).expect("frame") {
            for (position, channel) in channels.iter_mut().enumerate() {
                for sample in frame.samples.as_chunks::<6>().0 {
                    channel.push(sample[position]);
                }
            }
        }
    }
    let expected = [300.0, 400.0, 500.0, 600.0, 700.0, 800.0];
    for (position, channel) in channels.iter().enumerate() {
        let start = channel.len() / 4;
        let slice = &channel[start..start + 9600.min(channel.len() - start)];
        let mut best = (0.0f64, 0.0f64);
        for frequency in [300.0, 400.0, 500.0, 600.0, 700.0, 800.0] {
            let mut real = 0.0f64;
            let mut imaginary = 0.0f64;
            for (index, sample) in slice.iter().enumerate() {
                let angle = 2.0 * std::f64::consts::PI * frequency * index as f64 / 48_000.0;
                real += f64::from(*sample) * angle.cos();
                imaginary -= f64::from(*sample) * angle.sin();
            }
            let power = real * real + imaginary * imaginary;
            if power > best.0 {
                best = (power, frequency);
            }
        }
        assert_eq!(best.1, expected[position], "channel {position}");
    }
}
