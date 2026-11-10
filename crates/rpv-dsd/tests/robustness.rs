//! Damaged input: broken headers are `Error::Invalid`, truncated sound data plays up to the
//! cut exactly as FFmpeg plays it, and nothing panics.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Codec, Error, Packet, Rational, StreamInfo, StreamKind};
use rpv_dsd::Decoder;

/// Offset of the first byte of a DSDIFF file's `DSD ` sound chunk data.
fn sound_data(bytes: &[u8]) -> usize {
    let mut at = 16;
    loop {
        let size = u64::from_be_bytes(bytes[at + 4..at + 12].try_into().unwrap()) as usize;
        if &bytes[at..at + 4] == b"DSD " {
            return at + 12;
        }
        at += 12 + size + (size & 1);
    }
}

fn invalid<T>(result: rpv_core::Result<T>) -> bool {
    matches!(result, Err(Error::Invalid(_)))
}

#[test]
fn truncated_headers_are_invalid() {
    for (name, header) in [
        ("stereo-lsbf.dsf", 92),
        ("mono-msbf.dsf", 92),
        ("stereo.dff", 0),
        ("surround51.dff", 0),
    ] {
        let bytes = std::fs::read(data(name)).unwrap();
        // A DSDIFF header ends where its sound chunk starts.
        let header = if header == 0 {
            sound_data(&bytes)
        } else {
            header
        };
        for cut in 0..header {
            let result = load_bytes(name, bytes[..cut].to_vec());
            assert!(invalid(result), "{name} cut at {cut}");
        }
    }
}

#[test]
fn truncated_sound_data_matches_ffmpeg() {
    for name in ["stereo-lsbf.dsf", "surround51.dsf", "stereo.dff", "odd.dff"] {
        let bytes = std::fs::read(data(name)).unwrap();
        let start = if name.ends_with(".dsf") {
            92
        } else {
            sound_data(&bytes)
        };
        for cut in [1, 2, 3, 4095, 4096, 4097, 8191, 8192, 12345, 20001] {
            if start + cut >= bytes.len() {
                continue;
            }
            let truncated = &bytes[..start + cut];
            let ours = load_bytes(name, truncated.to_vec()).unwrap().decode();
            let file = Scratch::new(name, truncated);
            // FFmpeg gives up (no output, failure status) when every packet is too short.
            let expected = try_ffmpeg(&file.0).unwrap_or_default();
            assert_same(&ours, &expected, &format!("{name} cut at {cut}"));
        }
    }
}

fn patched(name: &str, at: usize, value: &[u8]) -> rpv_core::Result<Dsd> {
    let mut bytes = std::fs::read(data(name)).unwrap();
    bytes[at..at + value.len()].copy_from_slice(value);
    load_bytes(name, bytes)
}

#[test]
fn broken_dsf_fields_are_invalid() {
    let name = "stereo-lsbf.dsf";
    for (at, value, what) in [
        (0, &b"DSF "[..], "signature"),
        (4, &29u64.to_le_bytes()[..], "DSD chunk size"),
        (28, b"fmt!", "fmt tag"),
        (32, &51u64.to_le_bytes(), "fmt size"),
        (40, &2u32.to_le_bytes(), "format version"),
        (44, &1u32.to_le_bytes(), "format id"),
        (48, &7u32.to_le_bytes(), "channel type of six channels"),
        (52, &0u32.to_le_bytes(), "channel count"),
        (56, &7u32.to_le_bytes(), "sampling frequency"),
        (60, &4u32.to_le_bytes(), "bits per sample"),
        (72, &0u32.to_le_bytes(), "block size"),
        (72, &u32::MAX.to_le_bytes(), "block size"),
        (80, b"date", "data tag"),
    ] {
        assert!(invalid(patched(name, at, value)), "{what}");
    }
    // A channel type FFmpeg does not know keeps the stated count.
    let dsd = patched(name, 48, &9u32.to_le_bytes()).unwrap();
    assert_eq!(dsd.info.channels, 2);
    // A sample count beyond the zero padded blocks cannot be trimmed.
    let mut bytes = std::fs::read(data(name)).unwrap();
    bytes[64..72].copy_from_slice(&(21_168u64 * 8 + 8 * 4000).to_le_bytes());
    let mut demux = demux_bytes(name, bytes).unwrap();
    let mut result = Ok(None);
    for _ in 0..6 {
        result = demux.read_packet();
    }
    assert!(
        result.is_ok(),
        "the last block is untrimmed when it is all audio"
    );
    let mut bytes = std::fs::read(data(name)).unwrap();
    bytes[64..72].copy_from_slice(&(5u64 * 4096 * 8 - 8).to_le_bytes());
    let mut demux = demux_bytes(name, bytes).unwrap();
    for _ in 0..5 {
        assert!(demux.read_packet().unwrap().is_some());
    }
    assert!(invalid(demux.read_packet()));
}

#[test]
fn broken_dff_properties_are_invalid() {
    let bytes = std::fs::read(data("stereo.dff")).unwrap();
    let find = |tag: &[u8]| bytes.windows(4).position(|w| w == tag).unwrap();
    let name = "stereo.dff";
    for (at, value, what) in [
        (0, &b"FORM"[..], "form"),
        (12, b"DSX ", "form type"),
        (find(b"FVER"), b"FVEX", "version chunk"),
        (find(b"CMPR") + 12, b"PCM ", "compression"),
        (find(b"CHNL") + 12, &[0, 0], "channel count"),
        (find(b"CHNL") + 4, &1u64.to_be_bytes(), "channel list"),
        (find(b"FS  ") + 12, &7u32.to_be_bytes(), "sample rate"),
        (find(b"LSCO") + 12, &[0, 1], "loudspeaker configuration"),
        (find(b"FS  ") + 4, &u64::MAX.to_be_bytes(), "property size"),
    ] {
        assert!(invalid(patched(name, at, value)), "{what}");
    }
    // Without a sound chunk there is nothing to play.
    let mut renamed = bytes.clone();
    let sound = sound_data(&renamed) - 12;
    renamed[sound..sound + 4].copy_from_slice(b"XSD ");
    assert!(invalid(load_bytes(name, renamed)));
    // FFmpeg's other IFF formats are left to FFmpeg.
    let mut foreign = bytes.clone();
    let diin = find(b"DIIN");
    foreign[diin..diin + 4].copy_from_slice(b"VHDR");
    assert!(matches!(
        load_bytes(name, foreign),
        Err(Error::Unsupported(_))
    ));
}

fn stream(codec: &str, channels: u16) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other(codec.into()),
        time_base: Rational {
            num: 1,
            den: 352_800,
        },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 352_800,
        channels,
    }
}

#[test]
fn the_decoder_checks_its_stream_and_tolerates_short_packets() {
    assert!(matches!(
        Decoder::new(&stream("dst", 2)),
        Err(Error::Unsupported(_))
    ));
    assert!(invalid(Decoder::new(&stream("dsd_lsbf", 0))));
    let mut zero_rate = stream("dsd_lsbf", 2);
    zero_rate.sample_rate = 0;
    assert!(invalid(Decoder::new(&zero_rate)));
    for codec in ["dsd_lsbf", "dsd_msbf", "dsd_lsbf_planar", "dsd_msbf_planar"] {
        let mut decoder = Decoder::new(&stream(codec, 3)).unwrap();
        for data in [vec![], vec![1], vec![1, 2]] {
            let packet = Packet {
                stream: 0,
                pts: Some(0),
                dts: None,
                duration: None,
                keyframe: true,
                data,
            };
            decoder.send(&packet).unwrap();
            assert!(decoder.receive().unwrap().is_none(), "{codec}");
        }
        // Trailing bytes short of a sample per channel are dropped, as FFmpeg drops them.
        assert_eq!(decoder.decode_packet(&[0x69; 7]).len(), 6);
    }
}
