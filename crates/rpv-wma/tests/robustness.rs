//! Corrupt, truncated and unsupported input: errors, never panics.

mod common;
#[path = "common/synth.rs"]
mod synth;
use common::*;
use rpv_core::{AudioCoding, Codec, Error};
use rpv_wma::Decoder;

fn streams() -> Vec<Stream> {
    let mut out: Vec<Stream> = ["v2-44k-stereo-32k", "v1-22k-mono-32k", "v2-16k-mono-24k"]
        .iter()
        .map(|name| read_asf(&data(&format!("{name}.wma"))))
        .collect();
    for config in synth::CONFIGS {
        let (info, coding, packets) =
            synth::read_wav(&std::fs::read(data(&format!("synth-{}.wav", config.name))).unwrap());
        out.push(Stream {
            info,
            coding,
            packets,
        });
    }
    out
}

#[test]
fn truncated_packets_are_invalid() {
    for stream in streams() {
        let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
        let packet = &stream.packets[1];
        for bad in [
            Vec::new(),
            packet[..1].to_vec(),
            packet[..packet.len() / 2].to_vec(),
            packet[..packet.len() - 1].to_vec(),
        ] {
            let error = decoder.decode_packet(&bad).unwrap_err();
            assert!(matches!(error, Error::Invalid(_)), "{error:?}");
        }
        // A whole superframe of ones: out of range block lengths, or a total gain escape
        // that runs past the end of the data.
        let ones = vec![0xff; packet.len()];
        let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
        for packet in &stream.packets[..2] {
            let _ = decoder.decode_packet(packet);
        }
        let error = decoder.decode_packet(&ones).unwrap_err();
        assert!(
            matches!(error, Error::Invalid(_)),
            "{:?}: {error:?}",
            stream.info.codec
        );
        // The decoder keeps working after an error.
        for packet in &stream.packets[2..] {
            let _ = decoder.decode_packet(packet);
        }
        assert!(!decoder.drain().is_empty());
    }
}

#[test]
fn garbage_superframes_are_rejected_without_panics() {
    for stream in streams() {
        let mut rejected = 0;
        for fill in [0x00u8, 0xff, 0x55, 0xaa, 0x80, 0x7f] {
            let mut decoder = Decoder::new(&stream.info, stream.coding).unwrap();
            let packet = vec![fill; stream.coding.block_align as usize];
            for _ in 0..4 {
                match decoder.decode_packet(&packet) {
                    Ok(samples) => assert!(samples.iter().all(|s| s.is_finite())),
                    Err(Error::Invalid(_)) => rejected += 1,
                    Err(error) => panic!("{error:?}"),
                }
            }
        }
        assert!(rejected > 0, "{:?}", stream.info.codec);
    }
}

#[test]
fn bad_parameters_and_variants_are_reported() {
    let stream = read_asf(&data("v2-44k-stereo-32k.wma"));
    let check = |info: &rpv_core::StreamInfo, coding: AudioCoding, unsupported: bool| {
        let error = Decoder::new(info, coding).err().unwrap();
        if unsupported {
            assert!(matches!(error, Error::Unsupported(_)), "{error:?}");
        } else {
            assert!(matches!(error, Error::Invalid(_)), "{error:?}");
        }
    };
    let coding = stream.coding;
    for codec in ["wmapro", "wmalossless", "wmavoice", "tta"] {
        let mut info = stream.info.clone();
        info.codec = Codec::Other(codec.into());
        check(&info, coding, true);
    }
    let mut info = stream.info.clone();
    info.codec = Codec::Mp3;
    check(&info, coding, true);
    // Container parameters FFmpeg also needs: block alignment and bit rate.
    check(&stream.info, AudioCoding::default(), true);
    check(
        &stream.info,
        AudioCoding {
            block_align: 0,
            ..coding
        },
        true,
    );
    check(
        &stream.info,
        AudioCoding {
            bit_rate: 0,
            ..coding
        },
        true,
    );
    check(
        &stream.info,
        AudioCoding {
            block_align: 40000,
            ..coding
        },
        false,
    );
    for (channels, rate) in [(0, 44100), (3, 44100), (6, 44100), (2, 0), (2, 96000)] {
        let mut info = stream.info.clone();
        info.channels = channels;
        info.sample_rate = rate;
        check(&info, coding, false);
    }
    let mut info = stream.info.clone();
    info.time_base.den = 0;
    check(&info, coding, false);
    // Version 1 with variable block lengths and VLC exponents has no defined band layout.
    let mut info = stream.info.clone();
    info.codec = Codec::Other("wmav1".into());
    info.extradata = vec![0, 0, 0x05, 0];
    check(&info, coding, true);
    info.extradata = vec![0, 0, 0x04, 0];
    assert!(
        Decoder::new(&info, coding).is_ok(),
        "LSP with variable blocks is supported"
    );
    // Short or empty extradata means no optional features.
    let mut info = stream.info.clone();
    info.extradata.clear();
    assert!(Decoder::new(&info, coding).is_ok());
}
