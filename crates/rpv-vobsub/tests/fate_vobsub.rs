//! FATE's `sub/vobsub.idx` + `.sub` pair, decoded both as an `.idx`/`.sub`
//! pair and as a Matroska `S_VOBSUB` track, against FFmpeg's own decoder.
//!
//! The Matroska file is generated once with `ffmpeg -c:s copy` from the same
//! FATE pair, because the public FATE suite has no Matroska VobSub sample.
//! The oracle method is documented in `tests/vobsub-oracle.c`.

mod common;

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_vobsub::{Decoder, Idx};
use std::{fs, path::Path, process::Command};

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ensure_matroska(idx: &Path, mkv: &Path) {
    if mkv.is_file() {
        return;
    }
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-y", "-threads", "2"])
        .arg("-i")
        .arg(idx)
        .args(["-map", "0:s:0", "-c:s", "copy"])
        .arg(mkv)
        .status()
        .expect("ffmpeg is required to mux the FATE sample into Matroska");
    assert!(status.success(), "could not mux {}", mkv.display());
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_vobsub_matches_ffmpeg_idx_and_matroska() {
    let directory = common::workspace().join("target/fate/sub");
    let idx_path = directory.join("vobsub.idx");
    let sub_path = directory.join("vobsub.sub");
    if !idx_path.is_file() || !sub_path.is_file() {
        eprintln!(
            "skipping: fetch the FATE sample into {}",
            directory.display()
        );
        return;
    }

    let idx = Idx::parse(&fs::read(&idx_path).expect("read idx")).expect("parse idx");
    assert_eq!(idx.streams.len(), 1);
    assert_eq!(idx.size, Some((720, 480)));
    let sub = fs::read(&sub_path).expect("read sub");
    let sets = idx.decode(&sub, 0);
    let ours: Vec<String> = sets
        .iter()
        .map(|set| common::fingerprint(set, common::pts_us(set.pts, 1, 1000)))
        .collect();
    let expected = common::oracle_lines(&idx_path, &[0]);
    common::compare(
        "FATE vobsub.idx",
        &ours,
        expected.get(&0).map(Vec::as_slice).unwrap_or_default(),
    );
    assert_eq!(ours.len(), 43, "visible subtitles in the FATE sample");
    eprintln!("FATE vobsub.idx: {} visible subtitles match", ours.len());

    let mkv_path = directory.join("vobsub.mkv");
    ensure_matroska(&idx_path, &mkv_path);
    let mut demuxer = MkvDemuxer::open(&mkv_path).expect("open Matroska sample");
    let stream = demuxer
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::VobSub)
        .cloned()
        .expect("S_VOBSUB track");
    assert!(
        !stream.extradata.is_empty(),
        "the Matroska track must carry the .idx header"
    );
    let time_base = stream.time_base;
    let mut decoder = Decoder::new(&stream.extradata);
    let mut ours = Vec::new();
    while let Some(packet) = demuxer.read_packet().expect("read packet") {
        if packet.stream != stream.index {
            continue;
        }
        if let Some(set) = decoder.decode_packet_with_time_base(&packet, time_base) {
            ours.push(common::fingerprint(
                &set,
                common::pts_us(packet.pts.unwrap_or(0), time_base.num, time_base.den),
            ));
        }
    }
    let expected = common::oracle_lines(&mkv_path, &[stream.index]);
    common::compare(
        "FATE vobsub.mkv",
        &ours,
        expected
            .get(&stream.index)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    );
    assert_eq!(ours.len(), 43, "visible subtitles in the Matroska sample");
    eprintln!("FATE vobsub.mkv: {} visible subtitles match", ours.len());
}
