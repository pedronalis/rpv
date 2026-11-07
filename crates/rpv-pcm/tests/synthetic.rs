//! Byte-level unit tests for every PCM layout, including the Blu-ray header path.

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_pcm::{Decoder, NativeSamples, SampleFormat};

fn stream(codec: &str, rate: u32, channels: u16) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other(codec.into()),
        time_base: Rational {
            num: 1,
            den: if rate == 0 { 48_000 } else { rate as i64 },
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: rate,
        channels,
    }
}

fn decode(codec: &str, rate: u32, channels: u16, data: &[u8]) -> NativeSamples {
    let mut decoder = Decoder::new(&stream(codec, rate, channels)).unwrap();
    decoder.decode_packet(data, Some(0)).unwrap().samples
}

fn ints(samples: NativeSamples) -> Vec<i32> {
    match samples {
        NativeSamples::Int(values) => values,
        other => panic!("expected integers, got {other:?}"),
    }
}

#[test]
fn integer_endianness_and_unsigned_centering() {
    let cases: [(&str, &[u8], &[i32]); 8] = [
        ("pcm_s16le", &[0x00, 0x80, 0xff, 0x7f], &[-32768, 32767]),
        ("pcm_s16be", &[0x80, 0x00, 0x7f, 0xff], &[-32768, 32767]),
        ("pcm_u16le", &[0x00, 0x00, 0xff, 0xff], &[-32768, 32767]),
        ("pcm_u16be", &[0x00, 0x00, 0xff, 0xff], &[-32768, 32767]),
        (
            "pcm_s24le",
            &[0x00, 0x00, 0x80, 0xff, 0xff, 0x7f],
            &[-8_388_608, 8_388_607],
        ),
        (
            "pcm_s24be",
            &[0x80, 0x00, 0x00, 0x7f, 0xff, 0xff],
            &[-8_388_608, 8_388_607],
        ),
        (
            "pcm_u24le",
            &[0x00, 0x00, 0x00, 0xff, 0xff, 0xff],
            &[-8_388_608, 8_388_607],
        ),
        (
            "pcm_u24be",
            &[0x00, 0x00, 0x00, 0xff, 0xff, 0xff],
            &[-8_388_608, 8_388_607],
        ),
    ];
    for (codec, bytes, expected) in cases {
        assert_eq!(ints(decode(codec, 48_000, 1, bytes)), expected, "{codec}");
    }

    let s32 = [
        (
            "pcm_s32le",
            [0x00, 0x00, 0x00, 0x80, 0xff, 0xff, 0xff, 0x7f],
        ),
        (
            "pcm_s32be",
            [0x80, 0x00, 0x00, 0x00, 0x7f, 0xff, 0xff, 0xff],
        ),
        (
            "pcm_u32le",
            [0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff],
        ),
        (
            "pcm_u32be",
            [0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff],
        ),
    ];
    for (codec, bytes) in s32 {
        assert_eq!(
            ints(decode(codec, 48_000, 1, &bytes)),
            [-2_147_483_648, 2_147_483_647],
            "{codec}"
        );
    }
}

#[test]
fn eight_bit_is_signed_centred() {
    assert_eq!(
        ints(decode("pcm_u8", 48_000, 1, &[0, 128, 255])),
        [-128, 0, 127]
    );
    assert_eq!(
        ints(decode("pcm_s8", 48_000, 1, &[0x80, 0x00, 0x7f])),
        [-128, 0, 127]
    );
}

#[test]
fn float_endianness_is_preserved() {
    let values = [0.0f32, -1.0, 0.5, 1.0];
    let mut le = Vec::new();
    let mut be = Vec::new();
    for value in values {
        le.extend_from_slice(&value.to_le_bytes());
        be.extend_from_slice(&value.to_be_bytes());
    }
    assert_eq!(
        decode("pcm_f32le", 48_000, 2, &le),
        NativeSamples::Float(values.to_vec())
    );
    assert_eq!(
        decode("pcm_f32be", 48_000, 2, &be),
        NativeSamples::Float(values.to_vec())
    );

    let values = [0.0f64, -1.0, 0.25];
    let mut le = Vec::new();
    let mut be = Vec::new();
    for value in values {
        le.extend_from_slice(&value.to_le_bytes());
        be.extend_from_slice(&value.to_be_bytes());
    }
    assert_eq!(
        decode("pcm_f64le", 48_000, 1, &le),
        NativeSamples::Double(values.to_vec())
    );
    assert_eq!(
        decode("pcm_f64be", 48_000, 1, &be),
        NativeSamples::Double(values.to_vec())
    );
}

fn bluray_packet(layout: u8, rate_code: u8, bits_code: u8, source: &[i32]) -> Vec<u8> {
    let mut data = vec![0, 0, (layout << 4) | rate_code, bits_code << 6];
    if bits_code == 1 {
        for sample in source {
            data.extend_from_slice(&(*sample as i16).to_be_bytes());
        }
    } else {
        for sample in source {
            data.extend_from_slice(&sample.to_be_bytes()[1..4]);
        }
    }
    data
}

#[test]
fn bluray_six_channel_reorders_to_ffmpeg_layout() {
    // Source order is L, R, C, LBack, RBack, LFE; the player wants L, R, C, LFE, LBack, RBack.
    let source = [1, 2, 3, 4, 5, 6];
    let mut decoder = Decoder::new(&stream("pcm_bluray", 0, 0)).unwrap();
    let frame = decoder
        .decode_packet(&bluray_packet(9, 1, 1, &source), Some(0))
        .unwrap();
    assert_eq!(frame.sample_rate, 48_000);
    assert_eq!(frame.channels, 6);
    assert_eq!(frame.bits_per_sample, 16);
    assert_eq!(frame.samples, NativeSamples::Int(vec![1, 2, 3, 6, 4, 5]));
}

#[test]
fn bluray_7_1_and_24_bit() {
    // L, R, C, LSide, LBack, RBack, RSide, LFE -> FL, FR, FC, LFE, BL, BR, SL, SR.
    let source = [10, 20, 30, 40, 50, 60, 70, 80];
    let mut decoder = Decoder::new(&stream("pcm_bluray", 0, 0)).unwrap();
    let frame = decoder
        .decode_packet(&bluray_packet(11, 1, 3, &source), Some(0))
        .unwrap();
    assert_eq!(frame.channels, 8);
    assert_eq!(frame.bits_per_sample, 24);
    assert_eq!(
        frame.samples,
        NativeSamples::Int(vec![10, 20, 30, 80, 50, 60, 40, 70])
    );
}

#[test]
fn malformed_packets_are_rejected_without_panicking() {
    assert!(Decoder::new(&stream("pcm_s16le", 0, 2)).is_err());
    let mut decoder = Decoder::new(&stream("pcm_s16le", 44_100, 2)).unwrap();
    assert!(decoder.decode_packet(&[1, 2], Some(0)).is_err());
    let mut decoder = Decoder::new(&stream("pcm_bluray", 0, 0)).unwrap();
    assert!(decoder.decode_packet(&[], Some(0)).is_err());
    assert!(decoder.decode_packet(&[0, 0, 0x31, 0x40], Some(0)).is_err());
    // Reserved channel layout 2 and reserved rate 2.
    assert!(
        decoder
            .decode_packet(&[0, 0, 0x21, 0x40, 0, 0], Some(0))
            .is_err()
    );
    assert!(
        decoder
            .decode_packet(&[0, 0, 0x32, 0x40, 0, 0], Some(0))
            .is_err()
    );
}

#[test]
fn trailing_partial_sample_is_ignored() {
    let mut decoder = Decoder::new(&stream("pcm_s16le", 44_100, 2)).unwrap();
    let frame = decoder
        .decode_packet(&[0, 0, 1, 0, 2, 0, 3, 0, 9], Some(0))
        .unwrap();
    assert_eq!(frame.samples, NativeSamples::Int(vec![0, 1, 2, 3]));
}

#[test]
fn format_from_codec_aliases() {
    assert_eq!(
        SampleFormat::from_codec(&Codec::Pcm).unwrap(),
        SampleFormat::S16Le
    );
    assert_eq!(
        SampleFormat::from_codec(&Codec::Other("pcm_s24be".into())).unwrap(),
        SampleFormat::S24Be
    );
    assert!(SampleFormat::from_codec(&Codec::Aac).is_err());
    assert!(SampleFormat::from_codec(&Codec::Other("pcm_unknown".into())).is_err());
}

#[test]
fn audio_frame_scales_integers() {
    let mut decoder = Decoder::new(&stream("pcm_s24le", 48_000, 1)).unwrap();
    let mut packet = Packet {
        stream: 0,
        pts: Some(7),
        dts: None,
        duration: None,
        keyframe: true,
        data: vec![0x00, 0x00, 0x40],
    };
    decoder.send(&packet).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(frame.pts, 7);
    assert_eq!(frame.samples, vec![0.5]);
    packet.pts = None;
    decoder.send(&packet).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(
        frame.pts, 8,
        "missing PTS continues from the previous sample"
    );
}
