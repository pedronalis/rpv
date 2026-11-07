//! Bitstream variants and packet framing.

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_dts::{Decoder, normalize};

fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Dts,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 48000,
        channels: 0,
    }
}

fn frames(count: usize) -> Option<Vec<u8>> {
    let data = include_bytes!("data/surround.dts");
    let mut out = Vec::new();
    let mut pos = 0;
    for _ in 0..count {
        let header = rpv_dts::parse_header(&data[pos..]).ok()?;
        let size = header.frame_size as usize;
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size;
    }
    Some(out)
}

fn decode(data: &[u8]) -> Vec<rpv_core::AudioFrame> {
    let mut decoder = Decoder::new(&stream()).unwrap();
    decoder.set_core_only(true);
    decoder
        .send(&Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: data.to_vec(),
        })
        .unwrap();
    let mut frames = Vec::new();
    while let Some(frame) = decoder.receive().unwrap() {
        frames.push(frame);
    }
    frames
}

#[test]
fn header_fields_and_declared_downmix() {
    let data = frames(1).expect("generated DTS fixture");
    let header = rpv_dts::parse_header(&data).unwrap();
    assert_eq!(header.audio_mode, 9);
    assert_eq!(header.sample_rate, 48000);
    assert_eq!(header.npcmblocks, 16);
    assert_eq!(header.lfe_present, 2);
    assert!(!header.aux_present);
    let decoder = Decoder::new(&stream()).unwrap();
    assert!(decoder.declared_downmix().is_none());
}

#[test]
fn concatenated_frames_advance_pts() {
    let data = frames(3).expect("generated DTS fixture");
    let decoded = decode(&data);
    assert_eq!(decoded.len(), 3);
    for (i, frame) in decoded.iter().enumerate() {
        assert_eq!(frame.channels, 6);
        assert_eq!(frame.pts, i as i64 * 512);
        assert_eq!(frame.sample_rate, 48000);
        assert_eq!(frame.samples.len(), 512 * 6);
    }
}

#[test]
fn little_endian_core_decodes_identically() {
    let data = frames(2).expect("generated DTS fixture");
    let mut swapped = data.clone();
    let (words, _) = swapped.as_chunks_mut::<2>();
    for word in words {
        word.swap(0, 1);
    }
    let reference = decode(&data);
    let ours = decode(&swapped);
    assert_eq!(ours.len(), reference.len());
    for (a, b) in ours.iter().zip(&reference) {
        assert_eq!(a.samples, b.samples);
    }
}

#[test]
fn fourteen_bit_repacking_is_lossless() {
    let mut values: Vec<u16> = (0..100)
        .map(|i| ((i * 7919 + 13) & 0x3fff) as u16)
        .collect();
    // The first two 14-bit words are the big-endian sync marker.
    values[0] = 0x1fff;
    values[1] = 0x2800;
    let mut packed = Vec::new();
    for value in &values {
        packed.extend_from_slice(&value.to_be_bytes());
    }
    // The upper two bits of the sync words are not part of the 14-bit data;
    // put the full marker on disk so the variant is detected.
    packed[..4].copy_from_slice(&[0x1f, 0xff, 0xe8, 0x00]);
    let converted = normalize(&packed).expect("14-bit normalize");
    let mut bits = Vec::new();
    for byte in &converted {
        for i in (0..8).rev() {
            bits.push((byte >> i) & 1);
        }
    }
    for (i, value) in values.iter().enumerate() {
        let mut got = 0u16;
        for bit in &bits[i * 14..i * 14 + 14] {
            got = (got << 1) | *bit as u16;
        }
        assert_eq!(got, *value, "word {i}");
    }
}

#[test]
fn decoder_constructs_and_decodes_on_a_standard_worker_stack() {
    fn decode_from_worker() -> Option<Vec<rpv_core::AudioFrame>> {
        let mut decoder = Decoder::new(&stream()).ok()?;
        decoder
            .decode_packet(include_bytes!("data/surround.dts"), Some(0))
            .ok()
    }
    let output = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(decode_from_worker)
        .unwrap()
        .join()
        .unwrap()
        .expect("generated core fixture must decode");
    assert_eq!(output.len(), 6);
    assert!(
        output
            .iter()
            .all(|f| f.channels == 6 && f.samples.len() == 3072)
    );
}
