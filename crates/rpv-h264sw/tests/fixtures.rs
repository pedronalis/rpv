//! Self-contained pixel regressions; oracle hashes are versioned with inputs.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_h264sw::Decoder;
use std::path::Path;

/// Every fixture decodes identically with one, two and four threads.
fn verify(name: &str, hashes: &str) {
    for threads in [1, 2, 4] {
        verify_threads(name, hashes, threads);
    }
}

fn verify_threads(name: &str, hashes: &str, threads: usize) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new(&info).unwrap();
    dec.set_threads(threads).unwrap();
    let expected: Vec<_> = hashes
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<_> = l.split(',').map(str::trim).collect();
            (f[4].parse::<usize>().unwrap(), f[5].to_owned())
        })
        .collect();
    assert!(!expected.is_empty());
    let mut count = 0;
    let mut drain = |dec: &mut Decoder| {
        while let Some(frame) = dec.receive().unwrap() {
            let bytes: Vec<_> = frame
                .planes
                .iter()
                .flat_map(|p| p.data.iter().copied())
                .collect();
            if count == 0
                && let Ok(path) = std::env::var("RPV_H264_DUMP_FRAME")
            {
                std::fs::write(path, &bytes).unwrap();
            }
            assert!(count < expected.len(), "extra output frame {count}");
            assert_eq!(bytes.len(), expected[count].0);
            assert_eq!(
                rpv_bridge::md5(&bytes),
                expected[count].1,
                "frame {count}, {threads} threads"
            );
            count += 1;
        }
    };
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream == info.index {
            dec.send(&pkt).unwrap();
            drain(&mut dec);
        }
    }
    dec.finish().unwrap();
    drain(&mut dec);
    assert_eq!(count, expected.len());
}

#[test]
fn hi10_cabac_4x4_matches_pinned_oracle() {
    verify(
        "hi10-cabac-4x4.h264",
        include_str!("data/hi10-cabac-4x4.md5"),
    );
}

#[test]
fn synth_high8_cabac_matches_pinned_oracle() {
    verify(
        "synth-high8-cabac.h264",
        include_str!("data/synth-high8-cabac.md5"),
    );
}

#[test]
fn synth_high10_cabac_matches_pinned_oracle() {
    verify(
        "synth-high10-cabac.h264",
        include_str!("data/synth-high10-cabac.md5"),
    );
}

#[test]
fn synth_high8_cavlc_matches_pinned_oracle() {
    verify(
        "synth-high8-cavlc.h264",
        include_str!("data/synth-high8-cavlc.md5"),
    );
}

#[test]
fn high8_intra8_cabac_matches_pinned_oracle() {
    verify(
        "high8-intra8-cabac.h264",
        include_str!("data/high8-intra8-cabac.md5"),
    );
}

#[test]
fn high8_intra8_cavlc_matches_pinned_oracle() {
    verify(
        "high8-intra8-cavlc.h264",
        include_str!("data/high8-intra8-cavlc.md5"),
    );
}

#[test]
fn high8_inter_cavlc_matches_pinned_oracle() {
    verify(
        "high8-inter-cavlc.h264",
        include_str!("data/high8-inter-cavlc.md5"),
    );
}

#[test]
fn high8_inter_cabac_matches_pinned_oracle() {
    verify(
        "high8-inter-cabac.h264",
        include_str!("data/high8-inter-cabac.md5"),
    );
}

#[test]
fn direct_noinfer_cabac_matches_pinned_oracle() {
    verify(
        "direct-noinfer-HCAFR2_HHI.264",
        include_str!("data/direct-noinfer-HCAFR2_HHI.264.md5"),
    );
}

#[test]
fn direct_noinfer_cavlc_matches_pinned_oracle() {
    verify(
        "direct-noinfer-Freh1_B.264",
        include_str!("data/direct-noinfer-Freh1_B.264.md5"),
    );
}

#[test]
fn hi10_weighted_fade_matches_pinned_oracle() {
    verify(
        "hi10-weighted-fade.h264",
        include_str!("data/hi10-weighted-fade.md5"),
    );
}

#[test]
fn chroma422_cavlc_matches_pinned_oracle() {
    verify("yuv422p-cavlc.h264", include_str!("data/yuv422p-cavlc.md5"));
    verify(
        "yuv422p10le-cavlc.h264",
        include_str!("data/yuv422p10le-cavlc.md5"),
    );
}

#[test]
fn chroma422_cabac_matches_pinned_oracle() {
    verify("yuv422p-cabac.h264", include_str!("data/yuv422p-cabac.md5"));
    verify(
        "yuv422p10le-cabac.h264",
        include_str!("data/yuv422p10le-cabac.md5"),
    );
}

#[test]
fn chroma444_cavlc_matches_pinned_oracle() {
    verify("yuv444p-cavlc.h264", include_str!("data/yuv444p-cavlc.md5"));
    verify(
        "yuv444p10le-cavlc.h264",
        include_str!("data/yuv444p10le-cavlc.md5"),
    );
}

#[test]
fn chroma444_cabac_matches_pinned_oracle() {
    verify("yuv444p-cabac.h264", include_str!("data/yuv444p-cabac.md5"));
    verify(
        "yuv444p10le-cabac.h264",
        include_str!("data/yuv444p10le-cabac.md5"),
    );
}

#[test]
fn chroma444_tools_matches_pinned_oracle() {
    // Three slices, JVT scaling matrices, Cb QP offset, explicit and
    // implicit weights, temporal direct, deblocking offsets, odd crop.
    for name in [
        "yuv444p-cavlc-tools",
        "yuv444p-cabac-tools",
        "yuv444p10le-cavlc-tools",
        "yuv444p10le-cabac-tools",
    ] {
        let hashes = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.md5")),
        )
        .unwrap();
        verify(&format!("{name}.h264"), &hashes);
    }
}

#[test]
fn chroma444_intra4x4_matches_pinned_oracle() {
    // 4x4 transforms only, constrained intra prediction, negative Cb QP offset.
    for name in [
        "yuv444p-cavlc-intra4x4",
        "yuv444p-cabac-intra4x4",
        "yuv444p10le-cavlc-intra4x4",
        "yuv444p10le-cabac-intra4x4",
    ] {
        let hashes = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.md5")),
        )
        .unwrap();
        verify(&format!("{name}.h264"), &hashes);
    }
}

#[test]
fn default_scaling_fallback_matches_pinned_oracle() {
    // PPS matrix with every list absent and no SPS matrix: the default
    // lists (fall-back rule A), in 4:2:0 and 4:4:4, 8 and 10 bit.
    for pix in ["yuv420p", "yuv420p10le", "yuv444p", "yuv444p10le"] {
        for entropy in ["cavlc", "cabac"] {
            let name = format!("{pix}-{entropy}-cqm");
            let hashes = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.md5")),
            )
            .unwrap();
            verify(&format!("{name}.h264"), &hashes);
        }
    }
}

/// Reads the oracle of `name` next to it and verifies the stream.
fn verify_named(name: &str) {
    let hashes = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{name}.md5")),
    )
    .unwrap();
    verify(&format!("{name}.h264"), &hashes);
}

#[test]
fn lossless_matches_pinned_oracle() {
    // qpprime_y_zero_transform_bypass_flag with QP 0: every macroblock
    // bypasses scaling and transform, intra vertical/horizontal blocks
    // decode the residual DPCM (clause 8.5.15); all three samplings, 8 and
    // 10 bit, odd crops, I/P/B with 8x8 transforms.
    for pix in [
        "yuv420p",
        "yuv420p10le",
        "yuv422p",
        "yuv422p10le",
        "yuv444p",
        "yuv444p10le",
    ] {
        for entropy in ["cavlc", "cabac"] {
            verify_named(&format!("{pix}-{entropy}-lossless"));
        }
    }
}

#[test]
fn x264_before_151_lossless_matches_pinned_oracle() {
    // The SEI names x264 build 150: FFmpeg predicts lossless Intra_8x8
    // vertical/horizontal blocks from unfiltered references, as those
    // encoders did; these oracles differ from the normative decode.
    verify_named("yuv420p10le-cabac-lossless-x264old");
    verify_named("yuv444p-cavlc-lossless-x264old");
}

#[test]
fn x264_build_applies_from_the_picture_that_follows_its_sei() {
    // The build-150 lossless IDR (the first access unit of the 4:4:4
    // x264old fixture, whose pixels depend on the pre-151 deviations)
    // followed by a stream whose SEI names build 165. The IDR is emitted
    // when the next stream arrives; it must still decode with build 150,
    // as FFmpeg does, not with the build of the stream after it.
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let read = |name: &str| std::fs::read(data.join(name)).unwrap();
    let old = read("yuv444p-cavlc-lossless-x264old.h264");
    let idr = &old[..8418];
    assert_eq!(&old[8418..8422], [0, 0, 0, 1], "first access unit boundary");
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("x264-build-switch.h264");
    std::fs::write(&path, [idr, &read("yuv444p-cavlc-lossless.h264")].concat()).unwrap();
    let md5 = |name: &str| std::fs::read_to_string(data.join(name)).unwrap();
    let old = md5("yuv444p-cavlc-lossless-x264old.md5");
    let frame0 = old.lines().find(|l| !l.starts_with('#')).unwrap();
    let hashes = format!("{frame0}\n{}", md5("yuv444p-cavlc-lossless.md5"));
    verify(path.to_str().unwrap(), &hashes);
}

#[test]
fn chroma422_tools_matches_pinned_oracle() {
    // The 4:4:4 tools settings on 4:2:2 with an odd height crop.
    for name in [
        "yuv422p-cavlc-tools",
        "yuv422p-cabac-tools",
        "yuv422p10le-cavlc-tools",
        "yuv422p10le-cabac-tools",
    ] {
        verify_named(name);
    }
}

#[test]
fn chroma444_odd_crop_matches_pinned_oracle() {
    // 49x37: odd crop on both axes, B frames, every partition.
    for name in [
        "yuv444p-cavlc-odd",
        "yuv444p-cabac-odd",
        "yuv444p10le-cavlc-odd",
        "yuv444p10le-cabac-odd",
    ] {
        verify_named(name);
    }
}
