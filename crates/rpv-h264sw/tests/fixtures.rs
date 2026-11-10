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
