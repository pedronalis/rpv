//! The official Opus conformance vectors, framed by the parser under test.
//!
//! The `.bit` files interleave packets with their encoder-side final range state. The parser
//! must find every frame of every packet; the strongest independent check is the total number
//! of samples it announces, which has to equal the size of the reference `.dec` output
//! (48 kHz, stereo, 16-bit: four bytes per sample). The expected totals below come from those
//! `.dec` files, which are not stored in the repository.

use rpv_opus::packet::parse;
use std::path::{Path, PathBuf};

/// `(name, decoded samples, packets, frames, FNV-1a of every frame count and size)`.
///
/// The sample totals come from the `.dec` reference output. The packet/frame counts and hashes
/// were produced by `opus_packet_parse` from libopus over the same files, which checks every
/// frame boundary, not just the duration a packet announces.
const VECTORS: [(&str, usize, usize, usize, u64); 12] = [
    (
        "testvector01",
        1_415_040,
        2_147,
        5_524,
        0xe98c_2a10_c0df_ae64,
    ),
    (
        "testvector02",
        1_201_440,
        1_185,
        1_185,
        0x44d5_f620_bc6a_caea,
    ),
    ("testvector03", 1_015_680, 998, 998, 0x6bda_2a46_14f4_1cd5),
    (
        "testvector04",
        1_278_240,
        1_265,
        1_265,
        0xe309_9129_becd_807b,
    ),
    (
        "testvector05",
        1_304_160,
        2_037,
        2_037,
        0xbd94_3a11_b63d_c5f4,
    ),
    (
        "testvector06",
        1_200_960,
        1_876,
        1_876,
        0x0533_4d4d_039c_0927,
    ),
    (
        "testvector07",
        1_085_040,
        4_186,
        4_186,
        0xc42c_dab9_d571_97d4,
    ),
    (
        "testvector08",
        1_310_160,
        1_247,
        1_839,
        0xb656_c18b_93e3_1b4d,
    ),
    (
        "testvector09",
        1_323_600,
        1_337,
        1_896,
        0xfd69_b55f_ffc9_0748,
    ),
    (
        "testvector10",
        1_536_480,
        1_912,
        4_606,
        0xebf5_d945_2013_b91a,
    ),
    ("testvector11", 1_440_960, 553, 1_501, 0xa297_838f_bcf0_a5d8),
    (
        "testvector12",
        1_278_720,
        1_332,
        1_332,
        0xc919_6c22_0fa2_9cef,
    ),
];

fn mix(hash: &mut u64, value: u64) {
    for shift in (0..64).step_by(8) {
        *hash ^= (value >> shift) & 0xff;
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vectors")
}

#[test]
fn every_conformance_packet_parses_and_announces_the_reference_length() {
    for (name, expected_samples, expected_packets, expected_frames, expected_hash) in VECTORS {
        let data = std::fs::read(directory().join(format!("{name}.bit")))
            .unwrap_or_else(|error| panic!("{name}.bit: {error}"));
        let mut at = 0usize;
        let mut samples = 0usize;
        let mut packets = 0usize;
        let mut frames = 0usize;
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut ranges = Vec::new();
        while at + 8 <= data.len() {
            let length = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            ranges.push(u32::from_be_bytes(data[at + 4..at + 8].try_into().unwrap()));
            at += 8;
            let payload = data
                .get(at..at + length)
                .unwrap_or_else(|| panic!("{name}: packet {packets} runs past the file"));
            at += length;
            let parsed = parse(payload, false)
                .unwrap_or_else(|error| panic!("{name}: packet {packets}: {error}"));
            assert_eq!(parsed.consumed, length, "{name}: packet {packets}");
            samples += parsed.frames.len() * parsed.toc.samples;
            frames += parsed.frames.len();
            packets += 1;
            mix(&mut hash, parsed.frames.len() as u64);
            for frame in &parsed.frames {
                mix(&mut hash, frame.data.len() as u64);
            }
        }
        assert_eq!(at, data.len(), "{name}: trailing bytes");
        assert_eq!(packets, expected_packets, "{name}: packets");
        assert_eq!(samples, expected_samples, "{name}: samples");
        assert!(ranges.iter().all(|&range| range != 0), "{name}: zero range");
        assert_eq!(frames, expected_frames, "{name}: frames");
        assert_eq!(hash, expected_hash, "{name}: frame boundary hash");
        eprintln!(
            "{name}: {packets} packets, {frames} frames, {samples} samples, {hash:016x}, {} bytes",
            data.len()
        );
    }
}
