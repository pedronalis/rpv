//! File versions 3.80 to 3.97 against FFmpeg's `ape` decoder. The fixtures in
//! `tests/data/old` are cuts of public files (`scripts/fetch-ape-family.sh --fixtures`):
//! FFmpeg's FATE luckynight encodes by Monkey's Audio 3.80 to 3.94 and two 3.97 files, all
//! 16 bit stereo at normal, high or extra high compression. Patched copies of them reach the
//! paths no public file covers: fast and high compression before 3.93, insane on 3.93 and
//! later, mono, 8 and 24 bit. Entropy coding before 3.93 does not depend on the level, so a
//! patched level decodes the real residuals through another predictor; the other patches
//! decode garbage, which FFmpeg decodes the same way.

mod common;
use common::*;
use rpv_ape::{Decoder, Header};
use std::path::{Path, PathBuf};

/// Each old fixture with the SHA-256 of FFmpeg's 16 bit decode of it.
fn old_fixtures() -> Vec<(String, String)> {
    std::fs::read_to_string(data("old/expected.sha256"))
        .unwrap()
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            (fields[0].to_owned(), fields[2].to_owned())
        })
        .collect()
}

fn read(name: &str) -> Vec<u8> {
    std::fs::read(data(&format!("old/{name}.ape"))).unwrap()
}

/// FFmpeg's view of a file: every packet decoded leniently, in FFmpeg's sample format.
fn lenient(bytes: Vec<u8>) -> (Vec<u8>, Ape) {
    let ape = load_bytes(bytes);
    let mut decoder = ape.decoder();
    let samples: Vec<i32> = ape
        .packets
        .iter()
        .flat_map(|packet| decoder.decode_packet_lenient(packet).0)
        .collect();
    (ffmpeg_bytes(&samples, ape.bits), ape)
}

fn format(bits: u32) -> &'static str {
    match bits {
        8 => "u8",
        16 => "s16le",
        _ => "s32le",
    }
}

#[test]
fn old_fixtures_match_the_committed_ffmpeg_digests_and_live_ffmpeg() {
    let fixtures = old_fixtures();
    let mut versions: Vec<u16> = Vec::new();
    for (name, digest) in &fixtures {
        let (bytes, ape) = lenient(read(name));
        let header = Header::parse(&ape.info.extradata).unwrap();
        versions.push(header.version);
        assert!(bytes.len() > 50_000, "{name}: {} bytes", bytes.len());
        let peak = bytes
            .chunks(2)
            .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
            .max();
        assert!(peak > Some(100), "{name} is silent");
        assert_eq!(&sha256(&bytes), digest, "{name}");
        let path = data(&format!("old/{name}.ape"));
        assert_same(&bytes, &ffmpeg(&path, "s16le"), name);
    }
    versions.sort();
    versions.dedup();
    assert_eq!(versions, [3800, 3880, 3890, 3910, 3940, 3970]);
}

#[test]
fn whole_old_frames_decode_strictly() {
    // The frames these cuts keep whole: no CRC before 3.90, a matching one after.
    for (name, frames) in [
        ("v3800-c2000", 2),
        ("v3800-c4000", 1),
        ("v3880-c4000", 1),
        ("v3890-c2000", 2),
        ("v3910-c2000", 1),
    ] {
        let ape = load(&format!("old/{name}"));
        let mut decoder = ape.decoder();
        let mut lenient = ape.decoder();
        for packet in &ape.packets[..frames] {
            let samples = decoder
                .decode_packet(packet)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let (reference, result) = lenient.decode_packet_lenient(packet);
            assert!(result.is_ok(), "{name}");
            assert_eq!(samples, reference, "{name}");
            assert!(samples.len() >= 9216 * 2, "{name}");
        }
    }
    // The 3.91 frame's CRC catches a flipped bit.
    let ape = load("old/v3910-c2000");
    let mut flipped = ape.packets[0].clone();
    flipped[5000] ^= 0x10;
    assert!(ape.decoder().decode_packet(&flipped).is_err());
}

#[derive(Clone, Copy, Debug)]
enum Patch {
    Level(u16),
    Mono,
    Bits8,
    Bits24,
}

/// The fixture with one header field changed (all of them use the header layout of the
/// versions before 3.98).
fn patched(name: &str, patch: Patch) -> Vec<u8> {
    let mut bytes = read(name);
    let le16 = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    assert!(le16(4) < 3980);
    let flags = le16(8);
    assert_eq!(flags & 9, 0, "{name} is not 16 bit");
    let (at, value) = match patch {
        Patch::Level(level) => (6, level),
        Patch::Bits8 => (8, flags | 1),
        Patch::Bits24 => (8, flags | 8),
        Patch::Mono => (10, 1),
    };
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    bytes
}

/// FFmpeg's decode even when most frames fail, as garbage frames may.
fn ffmpeg_all(path: &Path, format: &str) -> Vec<u8> {
    let output = std::process::Command::new(
        std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()),
    )
    .args([
        "-v",
        "quiet",
        "-nostdin",
        "-threads",
        "1",
        "-max_error_rate",
        "1",
        "-i",
    ])
    .arg(path)
    .args(["-f", format, "-"])
    .output()
    .unwrap();
    assert!(output.status.success(), "{}", path.display());
    output.stdout
}

fn variant_path(name: &str, patch: Patch) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ape-{name}-{patch:?}.ape"))
}

#[test]
fn patched_old_headers_match_live_ffmpeg() {
    use Patch::*;
    let cases: [(&str, &[Patch]); 5] = [
        (
            "v3800-c2000",
            &[Level(1000), Level(3000), Mono, Bits8, Bits24],
        ),
        ("v3890-c2000", &[Level(1000), Level(3000), Mono]),
        (
            "v3910-c2000",
            &[Level(1000), Level(3000), Level(4000), Mono, Bits24],
        ),
        (
            "v3940-c4000",
            &[
                Level(1000),
                Level(2000),
                Level(3000),
                Level(5000),
                Mono,
                Bits24,
            ],
        ),
        (
            "v3970-c2000",
            &[
                Level(1000),
                Level(3000),
                Level(4000),
                Level(5000),
                Mono,
                Bits8,
                Bits24,
            ],
        ),
    ];
    let mut decoded = 0;
    for (name, patches) in cases {
        for &patch in patches {
            let bytes = patched(name, patch);
            let path = variant_path(name, patch);
            std::fs::write(&path, &bytes).unwrap();
            let (actual, ape) = lenient(bytes);
            let expected = ffmpeg_all(&path, format(ape.bits));
            assert_same(&actual, &expected, &format!("{name} {patch:?}"));
            eprintln!("{name} {patch:?}: {} bytes", actual.len());
            decoded += usize::from(!actual.is_empty());
            std::fs::remove_file(&path).unwrap();
        }
    }
    // Garbage may fail as a whole in both decoders, but most variants produce samples.
    assert!(decoded >= 20, "{decoded} variants produced samples");
}

#[test]
fn insane_compression_before_3_93_is_invalid() {
    let ape = load_bytes(patched("v3910-c2000", Patch::Level(5000)));
    assert!(matches!(
        Decoder::new(&ape.info, ape.bits),
        Err(rpv_core::Error::Invalid(_))
    ));
    let ape = load_bytes(patched("v3940-c4000", Patch::Level(5000)));
    assert!(Decoder::new(&ape.info, ape.bits).is_ok());
}
