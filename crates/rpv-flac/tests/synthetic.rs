//! Synthetic FLAC files covering paths no reference encoder produces on demand: 4-bit samples,
//! 33-bit side channels at 32 bits, wasted bits, Rice2 partitions, escape codes, LPC and both
//! frame CRC failures. The same files are offered to FFmpeg in `synthetic_matches_ffmpeg`.

mod common;

use rpv_core::{AudioDecoder, Error, Packet, Rational};
use rpv_flac::{Decoder, FlacFile, StreamInfo};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const RATE: u32 = 44100;
const BITS: u32 = 16;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for byte in data {
        crc ^= (*byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct Writer {
    data: Vec<u8>,
    bit: usize,
}

impl Writer {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            bit: 0,
        }
    }
    fn put(&mut self, value: u64, count: u32) {
        for index in (0..count).rev() {
            if self.bit.is_multiple_of(8) {
                self.data.push(0);
            }
            let byte = self.bit / 8;
            let bit = ((value >> index) & 1) as u8;
            self.data[byte] |= bit << (7 - self.bit % 8);
            self.bit += 1;
        }
    }
    fn put_signed(&mut self, value: i64, count: u32) {
        let mask = if count == 64 {
            u64::MAX
        } else {
            (1u64 << count) - 1
        };
        self.put(value as u64 & mask, count);
    }
    fn align(&mut self) {
        while !self.bit.is_multiple_of(8) {
            self.put(0, 1);
        }
    }
}

fn streaminfo(info: &StreamInfo) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.put(info.min_block_size as u64, 16);
    writer.put(info.max_block_size as u64, 16);
    writer.put(info.min_frame_size as u64, 24);
    writer.put(info.max_frame_size as u64, 24);
    writer.put(info.sample_rate as u64, 20);
    writer.put((info.channels - 1) as u64, 3);
    writer.put((info.bits_per_sample - 1) as u64, 5);
    writer.put(info.total_samples, 36);
    for byte in info.md5 {
        writer.put(byte as u64, 8);
    }
    writer.data
}

fn native(info: &StreamInfo, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut file = b"fLaC".to_vec();
    let body = streaminfo(info);
    file.extend_from_slice(&[0x80, 0, 0, body.len() as u8]);
    file.extend_from_slice(&body);
    for frame in frames {
        file.extend_from_slice(frame);
    }
    file
}

fn info(block: u16, channels: u16, bits: u32) -> StreamInfo {
    StreamInfo {
        min_block_size: block,
        max_block_size: block,
        min_frame_size: 0,
        max_frame_size: 0,
        sample_rate: RATE,
        channels,
        bits_per_sample: bits,
        total_samples: 0,
        md5: [0; 16],
    }
}

fn frame_header(block: usize, channels: u8, bits: u32) -> Writer {
    let mut writer = Writer::new();
    writer.put(0x3ffe, 14);
    writer.put(0, 1);
    writer.put(0, 1); // fixed blocking
    writer.put(7, 4); // 16-bit block size follows
    writer.put(9, 4); // 44100 Hz
    writer.put(channels as u64, 4);
    let size_code = match bits {
        8 => 1,
        12 => 2,
        16 => 4,
        20 => 5,
        24 => 6,
        32 => 7,
        _ => 0, // STREAMINFO
    };
    writer.put(size_code, 3);
    writer.put(0, 1);
    writer.put(0, 8); // frame number 0
    writer.put(block as u64 - 1, 16);
    writer.align();
    writer.put(crc8(&writer.data) as u64, 8);
    writer
}

fn subframe_header(writer: &mut Writer, kind: u8, wasted: u32) {
    writer.put(0, 1);
    writer.put(kind as u64, 6);
    writer.put((wasted > 0) as u64, 1);
    if wasted > 0 {
        for _ in 0..wasted - 1 {
            writer.put(0, 1);
        }
        writer.put(1, 1);
    }
}

fn verbatim(writer: &mut Writer, samples: &[i64], bits: u32, wasted: u32) {
    subframe_header(writer, 1, wasted);
    for sample in samples {
        writer.put_signed(sample >> wasted, bits - wasted);
    }
}

fn constant(writer: &mut Writer, sample: i64, bits: u32) {
    subframe_header(writer, 0, 0);
    writer.put_signed(sample, bits);
}

fn rice(writer: &mut Writer, value: i64, parameter: u32) {
    let zigzag = if value >= 0 {
        (value as u64) << 1
    } else {
        ((-value) as u64) * 2 - 1
    };
    let quotient = zigzag >> parameter;
    for _ in 0..quotient {
        writer.put(0, 1);
    }
    writer.put(1, 1);
    if parameter > 0 {
        writer.put(zigzag & ((1u64 << parameter) - 1), parameter);
    }
}

#[allow(clippy::too_many_arguments)]
fn residual(
    writer: &mut Writer,
    block: usize,
    predictor: usize,
    values: &[i64],
    method: u32,
    partition_order: u32,
    parameters: &[u32],
    raw: Option<u32>,
) {
    writer.put(method as u64, 2);
    writer.put(partition_order as u64, 4);
    let partition = block >> partition_order;
    let parameter_bits = 4 + method;
    let escape = (1u32 << parameter_bits) - 1;
    let mut index = 0;
    for (number, parameter) in parameters.iter().enumerate() {
        let count = if number == 0 {
            partition - predictor
        } else {
            partition
        };
        if let Some(raw) = raw.filter(|_| *parameter == escape) {
            writer.put(*parameter as u64, parameter_bits);
            writer.put(raw as u64, 5);
            for _ in 0..count {
                writer.put_signed(values[index], raw);
                index += 1;
            }
        } else {
            writer.put(*parameter as u64, parameter_bits);
            for _ in 0..count {
                rice(writer, values[index], *parameter);
                index += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fixed(
    writer: &mut Writer,
    samples: &[i64],
    bits: u32,
    order: usize,
    method: u32,
    partition_order: u32,
    parameters: &[u32],
    raw: Option<u32>,
) {
    subframe_header(writer, 8 + order as u8, 0);
    for sample in &samples[..order] {
        writer.put_signed(*sample, bits);
    }
    let mut values = Vec::new();
    for index in order..samples.len() {
        let prediction = match order {
            0 => 0,
            1 => samples[index - 1],
            2 => 2 * samples[index - 1] - samples[index - 2],
            3 => 3 * samples[index - 1] - 3 * samples[index - 2] + samples[index - 3],
            _ => {
                4 * samples[index - 1] - 6 * samples[index - 2] + 4 * samples[index - 3]
                    - samples[index - 4]
            }
        };
        values.push(samples[index] - prediction);
    }
    residual(
        writer,
        samples.len(),
        order,
        &values,
        method,
        partition_order,
        parameters,
        raw,
    );
}

fn finish(mut writer: Writer) -> Vec<u8> {
    writer.align();
    let crc = crc16(&writer.data);
    writer.put(crc as u64, 16);
    writer.data
}

fn decode(name: &str, bytes: &[u8]) -> (Vec<rpv_flac::DecodedFrame>, Option<Error>) {
    let path = write_tmp(&format!("{name}.flac"), bytes);
    let mut file = FlacFile::open(&path).unwrap();
    let mut frames = Vec::new();
    loop {
        match file.next_frame() {
            Ok(Some(frame)) => frames.push(frame),
            Ok(None) => return (frames, None),
            Err(error) => return (frames, Some(error)),
        }
    }
}

fn tmp_dir() -> PathBuf {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/flac-synthetic");
    let _ = fs::create_dir_all(&directory);
    directory
}

fn write_tmp(name: &str, bytes: &[u8]) -> PathBuf {
    let path = tmp_dir().join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn four_bit_verbatim() {
    let samples: Vec<i64> = (0..64).map(|index| index % 16 - 8).collect();
    let mut writer = frame_header(64, 0, 4);
    verbatim(&mut writer, &samples, 4, 0);
    let bytes = native(&info(64, 1, 4), &[finish(writer)]);
    let (frames, error) = decode("four-bit", &bytes);
    assert!(error.is_none());
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0].samples,
        samples.iter().map(|s| *s as i32).collect::<Vec<_>>()
    );
    assert!(frames[0].crc_ok);
}

#[test]
fn thirty_two_bit_side_channel() {
    let l = [i64::from(i32::MAX), -1, 123456789, 1];
    let r = [i64::from(i32::MIN), 1, -987654321, -1];
    let left: Vec<i64> = (0..16).map(|index| l[index % 4]).collect();
    let right: Vec<i64> = (0..16).map(|index| r[index % 4]).collect();
    let block = left.len();
    let mut writer = frame_header(block, 8, 32);
    verbatim(&mut writer, &left, 32, 0);
    let side: Vec<i64> = left.iter().zip(&right).map(|(l, r)| l - r).collect();
    verbatim(&mut writer, &side, 33, 0);
    let bytes = native(&info(block as u16, 2, 32), &[finish(writer)]);
    let (frames, error) = decode("thirty-two-side", &bytes);
    assert!(error.is_none(), "{error:?}");
    let mut expected = Vec::new();
    for index in 0..block {
        expected.push(left[index] as i32);
        expected.push(right[index] as i32);
    }
    assert_eq!(frames[0].samples, expected);
}

#[test]
fn twelve_and_twenty_bits() {
    for (bits, bound) in [(12u32, 2048i64), (20, 524_288)] {
        let samples: Vec<i64> = (0..32)
            .map(|index| (index * 37) as i64 % (bound * 2) - bound)
            .collect();
        let mut writer = frame_header(32, 0, bits);
        verbatim(&mut writer, &samples, bits, 0);
        let bytes = native(&info(32, 1, bits), &[finish(writer)]);
        let (frames, error) = decode(&format!("{bits}-bit"), &bytes);
        assert!(error.is_none(), "{error:?}");
        assert_eq!(
            frames[0].samples,
            samples
                .iter()
                .map(|sample| *sample as i32)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn wasted_bits_and_constant() {
    let samples: Vec<i64> = (0..16).map(|index| [12, -8, 4, 0][index % 4]).collect();
    let mut writer = frame_header(16, 0, 16);
    verbatim(&mut writer, &samples, 16, 2);
    let bytes = native(&info(16, 1, 16), &[finish(writer)]);
    let (frames, error) = decode("wasted", &bytes);
    assert!(error.is_none());
    assert_eq!(
        frames[0].samples,
        samples.iter().map(|s| *s as i32).collect::<Vec<_>>()
    );

    let mut writer = frame_header(16, 0, 16);
    constant(&mut writer, -1234, 16);
    let bytes = native(&info(16, 1, 16), &[finish(writer)]);
    let (frames, _) = decode("constant", &bytes);
    assert_eq!(frames[0].samples, vec![-1234; 16]);
}

#[test]
fn fixed_rice2_with_escape_partition() {
    let samples: Vec<i64> = (0..16).map(|index| index * index - 40).collect();
    let mut writer = frame_header(16, 0, BITS);
    fixed(&mut writer, &samples, BITS, 2, 1, 1, &[3, 31], Some(6));
    let bytes = native(&info(16, 1, BITS), &[finish(writer)]);
    let (frames, error) = decode("rice2", &bytes);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        frames[0].samples,
        samples.iter().map(|s| *s as i32).collect::<Vec<_>>()
    );
}

#[test]
fn lpc_predictor() {
    let samples: Vec<i64> = (0..64).map(|index| index * 3 - 20).collect();
    let mut writer = frame_header(64, 0, BITS);
    // residual() assumes predictor order 0 partition math; an order-2 LPC stream needs the
    // residual count reduced by two, so write the header and coefficients by hand.
    subframe_header(&mut writer, 0x20 + 1, 0);
    for sample in &samples[..2] {
        writer.put_signed(*sample, BITS);
    }
    writer.put(4, 4); // precision 5
    writer.put_signed(1, 5); // shift
    writer.put_signed(4, 5);
    writer.put_signed(-2, 5);
    writer.put(0, 2);
    writer.put(0, 4);
    writer.put(0, 4);
    for _ in 0..62 {
        writer.put(1, 1); // zero residual
    }
    let bytes = native(&info(64, 1, BITS), &[finish(writer)]);
    let (frames, error) = decode("lpc", &bytes);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(
        frames[0].samples,
        samples.iter().map(|s| *s as i32).collect::<Vec<_>>()
    );
}

#[test]
fn frame_crc_error_becomes_silence() {
    let mut writer = frame_header(16, 0, BITS);
    verbatim(
        &mut writer,
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
        BITS,
        0,
    );
    let mut bytes = finish(writer);
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    let (frames, error) = decode("crc16", &native(&info(16, 1, BITS), &[bytes]));
    assert!(error.is_none());
    assert!(!frames[0].crc_ok);
    assert!(frames[0].samples.iter().all(|sample| *sample == 0));
}

#[test]
fn header_crc_error_is_rejected() {
    let mut writer = frame_header(16, 0, BITS);
    verbatim(&mut writer, &[0; 16], BITS, 0);
    let mut bytes = finish(writer);
    bytes[5] ^= 0x01; // header CRC-8 byte
    let (frames, error) = decode("crc8", &native(&info(16, 1, BITS), &[bytes]));
    assert!(frames.is_empty());
    assert!(matches!(error, Some(Error::Invalid(_))));
}

#[test]
fn audio_decoder_keeps_the_timeline() {
    let mut writer = frame_header(1024, 0, BITS);
    verbatim(&mut writer, &vec![16384; 1024], BITS, 0);
    let frame = finish(writer);
    let stream = rpv_core::StreamInfo {
        index: 0,
        kind: rpv_core::StreamKind::Audio,
        codec: rpv_core::Codec::Flac,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: streaminfo(&info(1024, 1, BITS)),
        width: 0,
        height: 0,
        sample_rate: RATE,
        channels: 1,
    };
    let mut decoder = Decoder::new(&stream).unwrap();
    let packet = Packet {
        stream: 0,
        pts: Some(1000),
        dts: Some(1000),
        duration: Some(24),
        keyframe: true,
        data: frame.clone(),
    };
    decoder.send(&packet).unwrap();
    let first = decoder.receive().unwrap().unwrap();
    assert_eq!(first.pts, 1000);
    assert_eq!(first.samples.len(), 1024);
    assert!((first.samples[0] - 0.5).abs() < 1e-6);
    decoder.send(&packet).unwrap();
    let second = decoder.receive().unwrap().unwrap();
    // A packet timestamp wins; a missing one continues from the previous frame.
    let packet = Packet {
        pts: None,
        ..packet
    };
    decoder.send(&packet).unwrap();
    let third = decoder.receive().unwrap().unwrap();
    assert_eq!(second.pts, 1000);
    assert_eq!(third.pts, 2024);
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
}

fn oracle(path: &Path, bits: u32) -> Vec<(i64, String)> {
    let codec = match bits {
        4 | 8 | 12 | 16 => "pcm_s16le",
        20 | 24 => "pcm_s24le",
        _ => "pcm_s32le",
    };
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", codec, "-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            (fields[3].parse().unwrap(), fields[5].to_string())
        })
        .collect()
}

fn ours(frame: &rpv_flac::DecodedFrame, container_bits: u32) -> String {
    let shift = container_bits - frame.bits_per_sample;
    let mut bytes = Vec::new();
    for sample in &frame.samples {
        let value = (*sample as i64) << shift;
        match container_bits {
            16 => bytes.extend_from_slice(&(value as i16).to_le_bytes()),
            24 => bytes.extend_from_slice(&value.to_le_bytes()[..3]),
            _ => bytes.extend_from_slice(&(value as i32).to_le_bytes()),
        }
    }
    common::hex(&common::md5(&bytes))
}

#[test]
#[ignore = "synthetic 4 to 32 bit files against FFmpeg"]
fn synthetic_matches_ffmpeg() {
    let mut cases: Vec<(&str, Vec<u8>, u32)> = Vec::new();

    let samples: Vec<i64> = (0..64).map(|index| index % 16 - 8).collect();
    let mut writer = frame_header(64, 0, 4);
    verbatim(&mut writer, &samples, 4, 0);
    cases.push(("4-bit.flac", native(&info(64, 1, 4), &[finish(writer)]), 4));

    let l = [i64::from(i32::MAX), -1, 123456789, 1];
    let r = [i64::from(i32::MIN), 1, -987654321, -1];
    let left: Vec<i64> = (0..16).map(|index| l[index % 4]).collect();
    let right: Vec<i64> = (0..16).map(|index| r[index % 4]).collect();
    let mut writer = frame_header(left.len(), 8, 32);
    verbatim(&mut writer, &left, 32, 0);
    let side: Vec<i64> = left.iter().zip(&right).map(|(l, r)| l - r).collect();
    verbatim(&mut writer, &side, 33, 0);
    cases.push((
        "32-side.flac",
        native(&info(left.len() as u16, 2, 32), &[finish(writer)]),
        32,
    ));

    let samples: Vec<i64> = (0..16).map(|index| [12, -8, 4, 0][index % 4]).collect();
    let mut writer = frame_header(16, 0, 16);
    verbatim(&mut writer, &samples, 16, 2);
    cases.push((
        "16-wasted.flac",
        native(&info(16, 1, 16), &[finish(writer)]),
        16,
    ));

    let samples: Vec<i64> = (0..16).map(|index| index * index - 40).collect();
    let mut writer = frame_header(16, 0, BITS);
    fixed(&mut writer, &samples, BITS, 2, 1, 1, &[3, 31], Some(6));
    cases.push((
        "16-rice2.flac",
        native(&info(16, 1, BITS), &[finish(writer)]),
        16,
    ));

    let samples: Vec<i64> = (0..64).map(|index| index * 3 - 20).collect();
    let mut writer = frame_header(64, 0, BITS);
    subframe_header(&mut writer, 0x20 + 1, 0);
    for sample in &samples[..2] {
        writer.put_signed(*sample, BITS);
    }
    writer.put(4, 4);
    writer.put_signed(1, 5);
    writer.put_signed(4, 5);
    writer.put_signed(-2, 5);
    writer.put(0, 2);
    writer.put(0, 4);
    writer.put(0, 4);
    for _ in 0..62 {
        writer.put(1, 1);
    }
    cases.push((
        "16-lpc.flac",
        native(&info(64, 1, BITS), &[finish(writer)]),
        16,
    ));

    for (bits, bound) in [(12u32, 2048i64), (20, 524_288)] {
        let samples: Vec<i64> = (0..32)
            .map(|index| (index * 37) as i64 % (bound * 2) - bound)
            .collect();
        let mut writer = frame_header(32, 0, bits);
        verbatim(&mut writer, &samples, bits, 0);
        cases.push((
            if bits == 12 {
                "12-bit.flac"
            } else {
                "20-bit.flac"
            },
            native(&info(32, 1, bits), &[finish(writer)]),
            bits,
        ));
    }

    for (name, bytes, bits) in cases {
        let path = write_tmp(name, &bytes);
        let reference = oracle(&path, bits);
        let mut file = FlacFile::open(&path).unwrap();
        let mut index = 0;
        while let Some(frame) = file.next_frame().unwrap() {
            let container = if bits <= 16 {
                16
            } else if bits <= 24 {
                24
            } else {
                32
            };
            assert_eq!(
                frame.block_size as i64, reference[index].0,
                "{name} duration"
            );
            assert_eq!(
                ours(&frame, container),
                reference[index].1,
                "{name} frame {index}"
            );
            index += 1;
        }
        assert_eq!(index, reference.len(), "{name} frames");
        println!("{name}: {index} frame(s) bit exact");
    }
}
