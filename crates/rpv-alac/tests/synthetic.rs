//! Cookie parsing and uncompressed-frame unit tests for ALAC.

use rpv_alac::{Decoder, StreamInfo};
use rpv_core::{Codec, Rational, StreamInfo as CoreStreamInfo, StreamKind};

struct BitWriter {
    bits: Vec<u8>,
}

impl BitWriter {
    fn new() -> Self {
        Self { bits: Vec::new() }
    }
    fn put(&mut self, value: u32, count: u32) {
        for index in (0..count).rev() {
            self.bits.push(((value >> index) & 1) as u8);
        }
    }
    fn data(mut self) -> Vec<u8> {
        while !self.bits.len().is_multiple_of(8) {
            self.bits.push(0);
        }
        self.bits
            .chunks(8)
            .map(|chunk| chunk.iter().fold(0u8, |byte, bit| (byte << 1) | bit))
            .collect()
    }
}

fn cookie(bit_depth: u8, channels: u8, frame_length: u32, rate: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&frame_length.to_be_bytes());
    out.push(0); // compatible version
    out.push(bit_depth);
    out.push(40); // rice history multiplier
    out.push(10); // initial history
    out.push(14); // rice limit
    out.push(channels);
    out.extend_from_slice(&255u16.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&rate.to_be_bytes());
    out
}

fn core(extradata: Vec<u8>, rate: u32, channels: u16) -> CoreStreamInfo {
    CoreStreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Alac,
        time_base: Rational {
            num: 1,
            den: rate as i64,
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata,
        width: 0,
        height: 0,
        sample_rate: rate,
        channels,
    }
}

fn uncompressed_frame(bit_depth: u8, channels: u8, samples: &[i32]) -> Vec<u8> {
    let count = samples.len() / channels as usize;
    let mut writer = BitWriter::new();
    writer.put(if channels == 2 { 1 } else { 0 }, 3);
    writer.put(0, 4);
    writer.put(0, 12);
    writer.put(1, 1); // sample count present
    // The decoder validates bps even for uncompressed frames; 32-bit stereo needs the extra
    // byte field set so bps stays within 32.
    writer.put(if bit_depth == 32 { 2 } else { 0 }, 2);
    writer.put(1, 1); // verbatim (not compressed)
    writer.put(count as u32, 32);
    let mask = if bit_depth == 32 {
        u32::MAX
    } else {
        (1u32 << bit_depth) - 1
    };
    for sample in samples {
        writer.put(*sample as u32 & mask, bit_depth as u32);
    }
    writer.put(7, 3); // END
    writer.data()
}

#[test]
fn cookie_accepts_bare_and_atom_forms() {
    let bare = cookie(24, 2, 4096, 48_000);
    let info = StreamInfo::parse(&bare).expect("bare cookie");
    assert_eq!(info.bit_depth, 24);
    assert_eq!(info.channels, 2);
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.frame_length, 4096);

    let mut atom = Vec::new();
    atom.extend_from_slice(&36u32.to_be_bytes());
    atom.extend_from_slice(b"alac");
    atom.extend_from_slice(&0u32.to_be_bytes());
    atom.extend_from_slice(&bare);
    assert_eq!(StreamInfo::parse(&atom).unwrap(), info);
}

#[test]
fn cookie_rejects_invalid_fields() {
    assert!(StreamInfo::parse(&[]).is_err());
    assert!(StreamInfo::parse(&cookie(16, 2, 0, 44_100)).is_err());
    assert!(StreamInfo::parse(&cookie(15, 2, 4096, 44_100)).is_err());
    assert!(StreamInfo::parse(&cookie(16, 0, 4096, 44_100)).is_err());
    assert!(StreamInfo::parse(&cookie(16, 9, 4096, 44_100)).is_err());
    assert!(StreamInfo::parse(&cookie(16, 2, 4096, 0)).is_err());
}

#[test]
fn uncompressed_frame_16_bits() {
    let data = uncompressed_frame(16, 2, &[-32768, 32767, 0, 1]);
    let mut decoder = Decoder::new(&core(cookie(16, 2, 4, 44_100), 44_100, 2)).unwrap();
    let frame = decoder.decode_packet(&data, Some(0)).unwrap();
    assert_eq!(frame.samples, vec![-32768, 32767, 0, 1]);
    assert_eq!(frame.bits_per_sample, 16);
    assert_eq!(frame.channels, 2);
}

#[test]
fn uncompressed_frame_20_bits() {
    let values = [-524_288, 524_287, 1, -1];
    let data = uncompressed_frame(20, 1, &values);
    let mut decoder = Decoder::new(&core(cookie(20, 1, 4, 48_000), 48_000, 1)).unwrap();
    let frame = decoder.decode_packet(&data, Some(0)).unwrap();
    assert_eq!(frame.samples, values);
    assert_eq!(frame.bits_per_sample, 20);
}

#[test]
fn uncompressed_frame_32_bits() {
    let values = [-2_147_483_648, 2_147_483_647, 0, 123_456_789];
    let data = uncompressed_frame(32, 2, &[-2_147_483_648, 2_147_483_647, 0, 123_456_789]);
    let mut decoder = Decoder::new(&core(cookie(32, 2, 2, 96_000), 96_000, 2)).unwrap();
    let frame = decoder.decode_packet(&data, Some(0)).unwrap();
    assert_eq!(frame.samples, values);
    assert_eq!(frame.bits_per_sample, 32);
}

#[test]
fn truncated_and_empty_frames_are_errors() {
    let mut decoder = Decoder::new(&core(cookie(16, 2, 4096, 44_100), 44_100, 2)).unwrap();
    assert!(decoder.decode_packet(&[], Some(0)).is_err());
    assert!(decoder.decode_packet(&[0x00], Some(0)).is_err());
    let data = uncompressed_frame(16, 2, &[1, 2, 3, 4]);
    assert!(
        decoder
            .decode_packet(&data[..data.len() - 2], Some(0))
            .is_err()
    );
}

#[test]
fn frame_pts_advances_by_sample_count() {
    let data = uncompressed_frame(16, 2, &[0, 0, 0, 0]);
    let mut decoder = Decoder::new(&core(cookie(16, 2, 2, 44_100), 44_100, 2)).unwrap();
    let first = decoder.decode_packet(&data, Some(100)).unwrap();
    assert_eq!(first.pts, 100);
    let second = decoder.decode_packet(&data, None).unwrap();
    assert_eq!(second.pts, 102, "two samples at 44100 Hz");
}

#[test]
fn audio_frame_scales_to_unit_range() {
    let data = uncompressed_frame(24, 1, &[4_194_304]);
    let mut decoder = Decoder::new(&core(cookie(24, 1, 1, 48_000), 48_000, 1)).unwrap();
    let native = decoder.decode_packet(&data, Some(0)).unwrap();
    let audio = decoder.audio_frame(native);
    assert_eq!(audio.samples, vec![0.5]);
}
