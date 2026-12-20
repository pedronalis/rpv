//! Bit-exact locks on the AAC-LC and HE-AAC output.
//!
//! The LC/SBR/PS path is used daily and passed a timing proof; new object
//! types must not move a single bit of it. Each entry is the FNV-1a hash of
//! the decoded f32 sample bits plus the sample count. `PINNED_FIXTURES` were
//! re-pinned after Wave 4 replaced `rpv_dsp::HalfImdct` with a folded `n/2`
//! FFT (verified `< 2e-6` peak / `< 2e-7` RMS against FFmpeg in `oracle.rs`).

use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, Rational, StreamInfo, StreamKind};
use rpv_mp4::Mp4Demuxer;
use std::path::{Path, PathBuf};

fn fnv(samples: &[f32]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for sample in samples {
        for byte in sample.to_bits().to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn decode_mp4(path: &Path) -> Vec<f32> {
    let mut demux = Mp4Demuxer::open(path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio && s.codec == Codec::Aac)
        .expect("AAC stream")
        .clone();
    let mut decoder = Decoder::new(&stream).unwrap();
    let mut samples = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != stream.index {
            continue;
        }
        decoder.send(&pkt).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            samples.extend_from_slice(&frame.samples);
        }
    }
    samples
}

fn decode_adts(path: &Path) -> Vec<f32> {
    let stream = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Aac,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    };
    let mut decoder = Decoder::new(&stream).unwrap();
    let data = std::fs::read(path).unwrap();
    let mut samples = Vec::new();
    let mut pos = 0;
    // One ADTS frame per packet, as the demuxer delivers them.
    while pos + 7 <= data.len() {
        let length = (usize::from(data[pos + 3] & 3) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from(data[pos + 5] >> 5);
        let end = (pos + length.max(7)).min(data.len());
        decoder
            .send(&Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: data[pos..end].to_vec(),
            })
            .unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            samples.extend_from_slice(&frame.samples);
        }
        pos = end;
    }
    samples
}

fn check(path: PathBuf, expected: (usize, u64)) -> bool {
    let samples = if path.extension().is_some_and(|e| e == "aac") {
        decode_adts(&path)
    } else {
        decode_mp4(&path)
    };
    let got = (samples.len(), fnv(&samples));
    eprintln!(
        "{:?}: ({}, {:#018x})",
        path.file_name().unwrap(),
        got.0,
        got.1
    );
    got == expected
}

#[test]
fn committed_lc_fixtures_are_bit_identical() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut ok = true;
    for (name, expected) in PINNED_FIXTURES {
        ok &= check(data.join(name), expected);
    }
    assert!(ok, "LC output moved");
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_lc_and_he_vectors_are_bit_identical() {
    let fate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/aac");
    let mut ok = true;
    for (name, expected) in PINNED_FATE {
        ok &= check(fate.join(name), expected);
    }
    assert!(ok, "LC/HE output moved");
}

const PINNED_FIXTURES: [(&str, (usize, u64)); 3] = [
    ("mono.m4a", (6_144, 0xcea7_0ade_7caa_1740)),
    ("stereo.m4a", (12_288, 0xe021_ce11_54a9_396a)),
    ("mono.aac", (6_144, 0xcea7_0ade_7caa_1740)),
];

// External ignored FATE hashes below were captured on the pre-Wave-4 `HalfImdct`
// and must be refreshed when `target/fate/aac` is present locally.
const PINNED_FATE: [(&str, (usize, u64)); 15] = [
    ("al04_44.mp4", (363_520, 0xf2c5_b337_e02d_2275)),
    ("al04sf_48.mp4", (370_560, 0x52f2_12e6_2d0d_daeb)),
    ("al05_44.mp4", (655_360, 0x09d3_6616_04ee_c884)),
    ("al06_44.mp4", (1_090_560, 0x967f_dd22_f37a_8fe3)),
    ("al07_96.mp4", (4_792_320, 0x1585_121d_5159_bd71)),
    ("al15_44.mp4", (798_720, 0x0a2f_34a6_5150_3e6b)),
    ("al17_44.mp4", (661_504, 0x5e3f_808f_02b3_8754)),
    ("al18_44.mp4", (2_880_512, 0x03f9_2403_9abf_f755)),
    ("al22_chCfg0PCE_44.mp4", (425_984, 0x59ed_ce7a_3135_afa7)),
    ("al_sbr_cm_48_2.mp4", (3_088_384, 0xcb7a_f8b8_fe75_8d00)),
    ("al_sbr_cm_48_5.1.mp4", (9_265_152, 0x1a1e_160f_1b43_98a0)),
    (
        "al_sbr_sr_48_2_fsaac48.mp4",
        (2_351_104, 0x4ad4_91d1_7dfe_4363),
    ),
    ("al_sbr_ps_04_new.mp4", (434_176, 0x1929_ea39_7108_9cc0)),
    ("al_sbr_ps_06_new.mp4", (868_352, 0x2c34_996a_16c7_f7ce)),
    ("ct_faac-adts.aac", (1_761_280, 0x42d2_dc95_7270_b2d3)),
];
