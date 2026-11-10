//! Header validation, the no-header defaults, in-band messages, truncated and damaged
//! packets, and the state kept across an error.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Codec, Error, Packet, Rational, StreamInfo, StreamKind};
use rpv_speex::{Decoder, Header, Mode};

fn header(mode: i32, channels: i32, frame_size: i32, frames: i32) -> Vec<u8> {
    let mut h = vec![0u8; 80];
    h[..8].copy_from_slice(rpv_speex::MAGIC);
    let rate = [8000, 16000, 32000][mode.clamp(0, 2) as usize];
    for (at, value) in [
        (28, 1),
        (32, 80),
        (36, rate),
        (40, mode),
        (44, 4),
        (48, channels),
        (52, -1),
        (56, frame_size),
        (60, 0),
        (64, frames),
        (68, 0),
    ] {
        h[at..at + 4].copy_from_slice(&i32::to_le_bytes(value));
    }
    h
}

fn info(extradata: Vec<u8>, sample_rate: u32, channels: u16) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other("speex".into()),
        time_base: Rational {
            num: 1,
            den: sample_rate.max(1) as i64,
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata,
        width: 0,
        height: 0,
        sample_rate,
        channels,
    }
}

#[test]
fn headers_are_validated_like_ffmpeg() {
    let ok = Header::parse(&header(2, 2, 320, 3)).unwrap();
    assert_eq!(
        (ok.mode, ok.channels, ok.frames_per_packet),
        (Mode::Ultra, 2, 3)
    );
    assert_eq!(
        Header::parse(&header(2, 1, 640, 1)).unwrap().mode,
        Mode::Ultra
    );
    assert_eq!(
        Header::parse(&header(0, 1, 160, 64)).unwrap().sample_rate,
        8000
    );
    let mut prefixed = b"junk".to_vec();
    prefixed.extend(header(1, 1, 320, 1));
    assert_eq!(Header::parse(&prefixed).unwrap().mode, Mode::Wide);
    for bad in [
        header(3, 1, 160, 1),
        header(0, 0, 160, 1),
        header(0, 3, 160, 1),
        header(0, 1, 100, 1),
        header(2, 1, 160, 1),
        header(0, 1, 160, 0),
        header(0, 1, 160, 65),
        header(0, 1, 160, 1)[..60].to_vec(),
        vec![0; 80],
    ] {
        assert!(matches!(Header::parse(&bad), Err(Error::Invalid(_))));
    }
    let mut version = header(0, 1, 160, 1);
    version[44] = 3;
    assert!(matches!(Header::parse(&version), Err(Error::Invalid(_))));
    // A wideband header with a narrowband frame size: FFmpeg would overlap the frames.
    assert!(matches!(
        Header::parse(&header(1, 1, 160, 1)),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn without_a_header_the_rate_selects_the_mode() {
    for (rate, mode) in [
        (8000, Mode::Narrow),
        (16000, Mode::Wide),
        (32000, Mode::Ultra),
        (44100, Mode::Ultra),
    ] {
        let decoder = Decoder::new(&info(vec![], rate, 1)).unwrap();
        assert_eq!(decoder.header().mode, mode);
        assert_eq!(decoder.header().frames_per_packet, 64);
    }
    assert!(Decoder::new(&info(vec![], 0, 1)).is_err());
    assert!(Decoder::new(&info(vec![], 16000, 3)).is_err());
    let mut other = info(vec![], 16000, 1);
    other.codec = Codec::Vorbis;
    assert!(matches!(Decoder::new(&other), Err(Error::Unsupported(_))));
}

/// Bits, most significant first.
struct Writer(Vec<bool>);

impl Writer {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.0.push(value >> i & 1 != 0);
        }
    }
    fn bytes(mut self) -> Vec<u8> {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(true);
        }
        self.0
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |b, &bit| b << 1 | u8::from(bit)))
            .collect()
    }
}

/// `prefix` written in front of a packet's bits.
fn with_prefix(packet: &[u8], prefix: impl Fn(&mut Writer)) -> Vec<u8> {
    let mut w = Writer(Vec::new());
    prefix(&mut w);
    for &byte in packet {
        w.put(u32::from(byte), 8);
    }
    w.bytes()
}

#[test]
fn in_band_messages_are_skipped() {
    for name in ["nb-q5.spx", "wb-q8.spx", "uwb-q3.spx", "nb-fpp4.spx"] {
        let stream = read(&data(name));
        let plain = decode(&stream).0;
        let prefixed = Stream {
            info: stream.info.clone(),
            packets: stream
                .packets
                .iter()
                .map(|p| {
                    with_prefix(p, |w| {
                        // A user message of two bytes, then an 8-bit and a 32-bit request:
                        // 88 bits, so the frame's own padding still ends the packet.
                        w.put(13, 5);
                        w.put(2, 4);
                        w.put(0x5a5a5, 21);
                        w.put(14, 5);
                        w.put(8, 4);
                        w.put(0xa5, 8);
                        w.put(14, 5);
                        w.put(12, 4);
                        w.put(0xdead_beef, 32);
                    })
                })
                .collect(),
        };
        let (out, rejected) = decode(&prefixed);
        assert!(rejected.is_empty(), "{name}");
        assert_eq!(out, plain, "{name}");
    }
}

#[test]
fn in_band_stereo_changes_the_balance() {
    let stream = read(&data("nb-q5.spx"));
    let mut stereo_info = stream.info.clone();
    stereo_info.extradata[48] = 2;
    let mut decoder = Decoder::new(&stereo_info).unwrap();
    let packet = with_prefix(&stream.packets[10], |w| {
        // Balance exp(+0.25 * 8): the left channel is louder. Two more requests make
        // the prefix whole bytes.
        w.put(14, 5);
        w.put(9, 4);
        w.put(0, 1);
        w.put(8, 5);
        w.put(3, 2);
        w.put(14, 5);
        w.put(5, 4);
        w.put(0xf, 4);
        w.put(14, 5);
        w.put(1, 4);
        w.put(1, 1);
    });
    let mut left = 0f64;
    let mut right = 0f64;
    for _ in 0..20 {
        let decoded = decoder.decode_packet(&packet);
        assert!(decoded.error.is_none());
        for pair in decoded.samples.chunks(2) {
            left += f64::from(pair[0]).powi(2);
            right += f64::from(pair[1]).powi(2);
        }
    }
    assert!(left > 4.0 * right, "left {left} right {right}");
}

#[test]
fn damaged_packets_are_errors_and_keep_the_state() {
    let stream = read(&data("wb-q8.spx"));
    let mut decoder = Decoder::new(&stream.info).unwrap();
    for bad in [
        vec![],
        vec![0x7f],           // a terminator where a frame should start
        vec![0b0100_1000],    // narrowband mode 9
        vec![0b1000_0000; 3], // a wideband layer with the reserved sub-mode 0
        vec![0b1111_1111; 8], // three wideband layers
    ] {
        let decoded = decoder.decode_packet(&bad);
        assert!(
            matches!(decoded.error, Some(Error::Invalid(_))),
            "{bad:02x?}"
        );
        assert!(decoded.samples.is_empty());
    }
    // A truncated frame reads zeros past the end, as FFmpeg's reader does.
    let cut = &stream.packets[5][..4];
    let decoded = decoder.decode_packet(cut);
    assert!(decoded.error.is_none());
    assert_eq!(decoded.samples.len(), 320);
    // Each packet still decodes.
    for packet in &stream.packets {
        let decoded = decoder.decode_packet(packet);
        assert!(decoded.error.is_none());
        assert!(decoded.samples.iter().all(|s| s.is_finite()));
    }
}

#[test]
fn frames_carry_timestamps_and_flush_keeps_state() {
    let stream = read(&data("nb-stereo.spx"));
    let mut decoder = Decoder::new(&stream.info).unwrap();
    let packet = |data: &[u8], pts| Packet {
        stream: 0,
        pts,
        dts: None,
        duration: None,
        keyframe: true,
        data: data.to_vec(),
    };
    decoder
        .send(&packet(&stream.packets[0], Some(160)))
        .unwrap();
    decoder.send(&packet(&stream.packets[1], None)).unwrap();
    let a = decoder.receive().unwrap().unwrap();
    let b = decoder.receive().unwrap().unwrap();
    assert_eq!(
        (a.pts, a.channels, a.sample_rate, a.samples.len()),
        (160, 2, 8000, 320)
    );
    assert_eq!(b.pts, 320);
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&packet(&stream.packets[2], None)).unwrap();
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
}
