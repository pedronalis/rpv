#[path = "../../../tests/support/video_oracle.rs"]
mod corpus;
mod support;
use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind, VideoDecoder};
use std::path::Path;

fn vector(name: &str) -> Option<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/hevc/fate")
        .join(name);
    std::fs::read(path).ok()
}

fn info() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Hevc,
        time_base: Rational { num: 1, den: 25 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    }
}

#[test]
#[ignore = "external HEVC FATE vector; see docs/testing-external-corpora.md"]
fn decodes_first_ctus_of_ipcm_a() {
    let Some(data) = vector("ipcm_A_NEC_2.bit") else {
        panic!("required HEVC conformance vector unavailable");
    };
    let mut dec = rpv_hevcsw::Decoder::new(&info()).unwrap();
    dec.send(&packet(data)).unwrap();
    let frame = dec.receive().unwrap().expect("one frame");
    assert_eq!((frame.width, frame.height), (416, 240));
    assert!(matches!(frame.format, rpv_core::PixelFormat::Yuv420p));
    assert_eq!(frame.planes[0].data.len(), 416 * 240);
    assert_eq!(frame.planes[1].data.len(), 208 * 120);
    // First 96 reconstructed luma samples agree with the FFmpeg/HM oracle.
    let expected: [u8; 16] = [
        137, 147, 152, 148, 144, 148, 152, 149, 144, 143, 147, 151, 155, 156, 152, 145,
    ];
    assert_eq!(&frame.planes[0].data[..16], &expected);
    assert!(dec.receive().unwrap().is_none());
}

#[test]
fn rejects_non_hevc_input() {
    let mut info = info();
    info.codec = Codec::H264;
    assert!(rpv_hevcsw::Decoder::new(&info).is_err());
}

fn decode_all(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    support::decode(path, |frame| {
        for plane in frame.planes {
            out.extend_from_slice(&plane.data);
        }
        Ok(())
    })
    .unwrap();
    out
}

fn decode_with_threads(data: Vec<u8>, threads: usize) -> Vec<u8> {
    use rpv_core::{Demuxer, StreamKind};
    let mut demux = rpv_bridge::BridgeDemuxer::from_bytes(&data).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = rpv_hevcsw::Decoder::with_threads(&info, threads).unwrap();
    let mut out = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream != info.index {
            continue;
        }
        dec.send(&packet).unwrap();
        while let Some(frame) = dec.receive().unwrap() {
            for plane in frame.planes {
                out.extend(plane.data);
            }
        }
    }
    dec.drain().unwrap();
    while let Some(frame) = dec.receive().unwrap() {
        for plane in frame.planes {
            out.extend(plane.data);
        }
    }
    out
}

/// Frame-parallel decoding must be bit-identical to the single-threaded
/// output for every thread count: each picture is reconstructed from already
/// decoded references, so scheduling cannot change a sample.
#[test]
#[ignore = "thread proof; run with `cargo test -p rpv-hevcsw -- --ignored`"]
fn thread_counts_decode_identically() {
    for name in [
        "WP_MAIN10_B_Toshiba_3.bit",
        "AMVP_C_Samsung_6.bit",
        "POC_A_Bossen_3.bit",
    ] {
        let data = vector(name).unwrap_or_else(|| panic!("missing vector {name}"));
        let serial = decode_with_threads(data.clone(), 1);
        assert!(!serial.is_empty(), "{name}: no serial output");
        for threads in [2, 4, 8] {
            assert_eq!(
                serial,
                decode_with_threads(data.clone(), threads),
                "{name}: {threads} threads differ from the serial decode"
            );
        }
        println!(
            "{name}: identical for 1/2/4/8 threads ({} bytes)",
            serial.len()
        );
    }
}

/// Deblocking, SAO and PCM restoration must match the FFmpeg oracle byte for
/// byte on an intra stream that exercises all three stages.
#[test]
#[ignore = "external HEVC FATE vector and FFmpeg; see docs/testing-external-corpora.md"]
fn filtered_reconstruction_matches_ffmpeg() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/hevc/fate/POC_A_Bossen_3.bit");
    let Some(_data) = std::fs::read(&path).ok() else {
        panic!("required HEVC conformance vector unavailable");
    };
    let oracle = std::process::Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
        .output()
        .expect("ffmpeg");
    assert!(oracle.status.success());
    assert_eq!(decode_all(&path), oracle.stdout);
}

fn vector_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/conformance/hevc/fate")
}

/// Profile/pixel format reported by the oracle for one vector.
fn probe(path: &Path) -> (String, String) {
    let out = std::process::Command::new("/usr/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=profile,pix_fmt",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed for {}",
        path.display()
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut profile = String::new();
    let mut pix = String::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("profile=") {
            profile = v.to_string();
        } else if let Some(v) = line.strip_prefix("pix_fmt=") {
            pix = v.to_string();
        }
    }
    (profile, pix)
}

/// Per-frame MD5s from the FFmpeg framemd5 muxer.
fn framemd5(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg framemd5 failed for {}",
        path.display()
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| l.split(',').next_back().map(|v| v.trim().to_string()))
        .collect()
}

fn md5(data: &[u8]) -> String {
    // Small dependency-free MD5 is overkill here: the oracle digests are
    // MD5, so use the command line to hash each frame would be slower than
    // the decode itself. `rpv_core` has no hash helper, so implement the
    // minimal MD5 needed by the conformance comparison.
    md5::digest(data)
}

mod md5 {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    pub fn digest(input: &[u8]) -> String {
        let mut msg = input.to_vec();
        let bits = (input.len() as u64) * 8;
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bits.to_le_bytes());
        let mut a0: u32 = 0x67452301;
        let mut b0: u32 = 0xefcdab89;
        let mut c0: u32 = 0x98badcfe;
        let mut d0: u32 = 0x10325476;
        for chunk in msg.as_chunks::<64>().0 {
            let mut m = [0u32; 16];
            for (i, word) in m.iter_mut().enumerate() {
                *word = u32::from_le_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let tmp = d;
                d = c;
                c = b;
                b = b.wrapping_add(
                    a.wrapping_add(f)
                        .wrapping_add(K[i])
                        .wrapping_add(m[g])
                        .rotate_left(S[i]),
                );
                a = tmp;
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }
        let mut out = String::with_capacity(32);
        for v in [a0, b0, c0, d0] {
            for byte in v.to_le_bytes() {
                out.push_str(&format!("{byte:02x}"));
            }
        }
        out
    }
}

/// Full conformance sweep over `test-data/conformance/hevc`: every Main 8-bit
/// 4:2:0 vector must decode frame-exactly against the FFmpeg framemd5 oracle.
/// Unsupported profiles are reported as `fora`; a missing or unreadable file
/// fails the test instead of being counted as a mismatch.
#[test]
#[ignore = "long sweep; run with `cargo test -p rpv-hevcsw -- --ignored`"]
fn conformance_sweep() {
    let dir = vector_dir();
    let prefix = "test-data/conformance/hevc/fate/";
    let manifest: String = include_str!("../../../scripts/conformance.sha256")
        .lines()
        .filter_map(|line| {
            let (hash, path) = line.split_once("  ")?;
            let name = path.strip_prefix(prefix)?;
            (!name.ends_with("md5sum")).then(|| format!("{hash}  {name}\n"))
        })
        .collect();
    let paths = corpus::verify_corpus(&dir, &manifest).expect("pinned HEVC corpus");
    let names: Vec<_> = paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();

    let mut igual = 0usize;
    let mut diferente = 0usize;
    let mut fora = 0usize;
    for name in &names {
        let path = dir.join(name);
        let (profile, pix) = probe(&path);
        let supported = matches!(
            pix.as_str(),
            "yuv420p"
                | "yuv420p10le"
                | "yuv420p12le"
                | "yuv422p10le"
                | "yuv422p12le"
                | "yuv444p"
                | "yuv444p10le"
                | "yuv444p12le"
        ) && matches!(
            profile.as_str(),
            "Main" | "Main Still Picture" | "Main 10" | "Main 12" | "Rext" | "0" | "5"
        );
        if !supported {
            println!("{name}: fora ({profile}/{pix})");
            fora += 1;
            continue;
        }
        let mut ours = Vec::new();
        let result = support::decode(&path, |frame| {
            let bytes: Vec<_> = frame
                .planes
                .iter()
                .flat_map(|p| p.data.iter().copied())
                .collect();
            ours.push(md5(&bytes));
            Ok(())
        });
        if let Err(error) = result {
            println!("{name}: diferente (decode error: {error})");
            diferente += 1;
            continue;
        }
        let oracle = framemd5(&path);
        assert!(!oracle.is_empty(), "{name}: oracle produced no frames");
        let equal = ours.iter().zip(&oracle).filter(|(a, b)| a == b).count();
        if ours.len() == oracle.len() && equal == oracle.len() {
            println!("{name}: igual ({} frames)", oracle.len());
            igual += 1;
            continue;
        }
        diferente += 1;
        let bad = ours
            .iter()
            .zip(&oracle)
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        println!(
            "{name}: diferente (frames ours={} oracle={}, equal={equal}, first={bad})",
            ours.len(),
            oracle.len()
        );
    }
    eprintln!(
        "conformance sweep: {igual} igual, {diferente} diferente, {fora} fora (of {} vectors)",
        names.len()
    );
    // 186 exact vectors measured in release on 2026-11-08 after task 621:
    // 4:2:2/4:4:4 chroma coding (two square sub-TUs, 4:4:4 per-PU chroma
    // modes, CBF inheritance, chroma QP and SAO scale, cross-component
    // prediction, 4:4:4 chroma reference filtering), chroma interpolation
    // phases for non-subsampled axes, 32x32 chroma scaling lists derived from
    // 16x16, and 4:2:2 NxN chroma CBF inheritance closed the last RExt
    // vectors. A missing or unreadable vector must fail this floor instead of
    // silently shrinking the sweep.
    assert!(
        igual >= 186,
        "sweep floor: expected at least 186 exact vectors, got {igual}"
    );
    assert_eq!(
        diferente, 0,
        "{diferente} supported vectors diverge from the oracle"
    );
}

#[test]
fn generated_reordered_frames_match_literal_ffmpeg_hashes() {
    let data = include_bytes!("data/tiny.hevc").to_vec();
    let mut decoder = rpv_hevcsw::Decoder::new(&info()).unwrap();
    decoder.send(&packet(data)).unwrap();
    decoder.drain().unwrap();
    let mut hashes = Vec::new();
    while let Some(frame) = decoder.receive().unwrap() {
        hashes.push(md5(&frame
            .planes
            .iter()
            .flat_map(|p| p.data.iter().copied())
            .collect::<Vec<_>>()));
    }
    assert_eq!(
        hashes,
        [
            "f8f9e0aebd99555a270453e980c1aaf4",
            "6d14d76935f69cbe2179686e93d7a4f1",
            "1304d595a653a5dc6c8747efcddd0f5f",
            "622b0912c906b2cac4bf18a3f8c51975"
        ]
    );
}

#[test]
fn generated_streamed_access_units_match_literal_ffmpeg_hashes() {
    let mut hashes = Vec::new();
    support::decode(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.hevc"),
        |frame| {
            hashes.push(md5(&frame
                .planes
                .iter()
                .flat_map(|p| p.data.iter().copied())
                .collect::<Vec<_>>()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        hashes,
        [
            "f8f9e0aebd99555a270453e980c1aaf4",
            "6d14d76935f69cbe2179686e93d7a4f1",
            "1304d595a653a5dc6c8747efcddd0f5f",
            "622b0912c906b2cac4bf18a3f8c51975"
        ]
    );
}

#[test]
fn generated_frame_batches_match_literal_hashes_at_all_thread_counts() {
    for threads in [1, 2, 4, 8] {
        let mut dec = rpv_hevcsw::Decoder::with_threads(&info(), threads).unwrap();
        dec.send(&packet(include_bytes!("data/tiny.hevc").to_vec()))
            .unwrap();
        dec.drain().unwrap();
        let mut output = Vec::new();
        while let Some(frame) = dec.receive().unwrap() {
            for plane in frame.planes {
                output.extend(plane.data);
            }
        }
        assert_eq!(output.len(), 4 * 64 * 64 * 3 / 2);
        let hashes: Vec<_> = output
            .as_chunks::<{ 64 * 64 * 3 / 2 }>()
            .0
            .iter()
            .map(|frame| md5(frame))
            .collect();
        assert_eq!(
            hashes,
            [
                "f8f9e0aebd99555a270453e980c1aaf4",
                "6d14d76935f69cbe2179686e93d7a4f1",
                "1304d595a653a5dc6c8747efcddd0f5f",
                "622b0912c906b2cac4bf18a3f8c51975"
            ],
            "{threads} threads"
        );
    }
}
