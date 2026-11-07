//! Packet-level comparison against the FFmpeg bridge on FATE program streams.
//!
//! Stream dimensions and audio parameters are compared too: MPEG-PS does not
//! carry them, so both sides derive them by probing the elementary stream.
//! Codec, kind, time base, language, width, height, sample rate, channels and
//! every packet (stream, PTS, DTS, size, hash and keyframe flag) are compared.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Codec, Demuxer, SeekMode};
use rpv_ps::PsDemuxer;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Once,
    time::Duration,
};

static FIXTURES: Once = Once::new();

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

/// Small program streams with the codecs a DVD carries. Generated with the
/// oracle itself so the corpus exists on any machine with FFmpeg.
fn ensure_fixtures(root: &Path) {
    FIXTURES.call_once(|| {
        let dir = root.join("target/ps-fixtures");
        let _ = fs::create_dir_all(&dir);
        let video = "testsrc2=size=352x288:rate=25";
        let audio = "sine=frequency=440:sample_rate=48000";
        let jobs: [(&str, &[&str]); 4] = [
            (
                "ps-mpeg1.mpg",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    video,
                    "-f",
                    "lavfi",
                    "-i",
                    audio,
                    "-t",
                    "2",
                    "-c:v",
                    "mpeg1video",
                    "-q:v",
                    "5",
                    "-c:a",
                    "mp2",
                    "-b:a",
                    "192k",
                    "-f",
                    "mpeg",
                ],
            ),
            (
                "ps-ac3.vob",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    video,
                    "-f",
                    "lavfi",
                    "-i",
                    audio,
                    "-t",
                    "2",
                    "-c:v",
                    "mpeg2video",
                    "-q:v",
                    "4",
                    "-c:a",
                    "ac3",
                    "-b:a",
                    "192k",
                    "-f",
                    "vob",
                ],
            ),
            (
                "ps-dts.vob",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    video,
                    "-f",
                    "lavfi",
                    "-i",
                    audio,
                    "-t",
                    "2",
                    "-c:v",
                    "mpeg2video",
                    "-q:v",
                    "4",
                    "-c:a",
                    "dca",
                    "-strict",
                    "-2",
                    "-b:a",
                    "768k",
                    "-f",
                    "vob",
                ],
            ),
            (
                "ps-lpcm.vob",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    video,
                    "-f",
                    "lavfi",
                    "-i",
                    audio,
                    "-t",
                    "1",
                    "-c:v",
                    "mpeg2video",
                    "-q:v",
                    "4",
                    "-c:a",
                    "pcm_dvd",
                    "-f",
                    "vob",
                ],
            ),
        ];
        for (name, args) in jobs {
            let path = dir.join(name);
            if path.exists() {
                continue;
            }
            let status = Command::new("nice")
                .args(["-n", "19"])
                .arg(ffmpeg_bin())
                .args(["-v", "error", "-y", "-threads", "2"])
                .args(args)
                .arg(&path)
                .status();
            if !status.is_ok_and(|status| status.success()) {
                eprintln!("could not generate {}", path.display());
            }
        }
        let single = dir.join("ps-ac3.vob");
        let joined = dir.join("ps-discontinuity.vob");
        if single.exists()
            && !joined.exists()
            && let Ok(data) = fs::read(&single)
        {
            let mut both = data.clone();
            both.extend_from_slice(&data);
            let _ = fs::write(&joined, both);
        }
    });
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn compatible(a: &Codec, b: &Codec) -> bool {
    a == b
        || matches!((a, b), (Codec::Mp2 | Codec::Mp3, Codec::Mp2 | Codec::Mp3))
        || matches!(
            (a, b),
            (Codec::Mp2 | Codec::Mp3, Codec::Other(name))
                | (Codec::Other(name), Codec::Mp2 | Codec::Mp3)
                if name == "mp2"
        )
}

fn corpus(include_external: bool) -> Vec<PathBuf> {
    let root = root();
    let mut paths = Vec::new();
    if include_external {
        for name in [
            "target/fate/mpegps/pcm_aud.mpg",
            "target/fate/mpeg2/matrixbench_mpeg2.lq1.mpg",
            "target/fate/mpeg2/dvd_single_frame.vob",
            "target/fate/mpeg2/dvd_still_frame.vob",
            "target/fate/sub/vobsub.sub",
        ] {
            let path = root.join(name);
            if path.exists() {
                paths.push(path);
            }
        }
    }
    ensure_fixtures(&root);
    for name in [
        "ps-ac3.vob",
        "ps-mpeg1.mpg",
        "ps-dts.vob",
        "ps-lpcm.vob",
        "ps-discontinuity.vob",
    ] {
        let path = root.join("target/ps-fixtures").join(name);
        if path.exists() {
            paths.push(path);
        }
    }
    paths
}

fn compare(path: &Path) {
    let name = path.display().to_string();
    let mut own = PsDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: open: {e:?}"));
    let mut bridge = BridgeDemuxer::open(path).unwrap_or_else(|e| panic!("{name}: bridge: {e:?}"));
    assert_eq!(
        own.streams().len(),
        bridge.streams().len(),
        "{name}: streams"
    );
    for (a, b) in own.streams().iter().zip(bridge.streams()) {
        assert_eq!(a.kind, b.kind, "{name}: stream {} kind", a.index);
        assert!(
            compatible(&a.codec, &b.codec),
            "{name}: stream {} codec {:?} vs {:?}",
            a.index,
            a.codec,
            b.codec
        );
        assert_eq!(
            a.time_base, b.time_base,
            "{name}: stream {} time base",
            a.index
        );
        assert_eq!(
            a.language, b.language,
            "{name}: stream {} language",
            a.index
        );
        assert_eq!(
            (a.width, a.height, a.sample_rate, a.channels),
            (b.width, b.height, b.sample_rate, b.channels),
            "{name}: stream {} probed size/audio parameters",
            a.index
        );
    }
    let mut count = 0usize;
    loop {
        let a = own.read_packet().unwrap();
        let b = bridge.read_packet().unwrap();
        match (a, b) {
            (None, None) => break,
            (Some(a), Some(b)) => {
                assert_eq!(
                    (
                        a.stream,
                        a.pts,
                        a.dts,
                        a.data.len(),
                        rpv_bridge::md5(&a.data)
                    ),
                    (
                        b.stream,
                        b.pts,
                        b.dts,
                        b.data.len(),
                        rpv_bridge::md5(&b.data)
                    ),
                    "{name}: packet {count}"
                );
                assert_eq!(a.keyframe, b.keyframe, "{name}: packet {count} keyframe");
            }
            (a, b) => panic!(
                "{name}: different packet counts after {count}: own={:?} bridge={:?}",
                a.map(|p| (p.stream, p.pts, p.dts, p.data.len())),
                b.map(|p| (p.stream, p.pts, p.dts, p.data.len()))
            ),
        }
        count += 1;
    }
    eprintln!(
        "{name}: {count} identical packets, duration own={:?} bridge={:?}",
        own.duration(),
        bridge.duration()
    );
}

#[test]
fn packets_match_the_bridge() {
    let corpus = corpus(false);
    if corpus.is_empty() {
        eprintln!("skipping program-stream oracle: no corpus");
        return;
    }
    for path in corpus {
        compare(&path);
    }
}

#[test]
fn seek_reaches_the_requested_time_and_resumes_packets() {
    let root = root();
    ensure_fixtures(&root);
    ensure_fixtures(&root);
    for name in ["target/ps-fixtures/ps-ac3.vob"] {
        let path = root.join(name);
        if !path.exists() {
            continue;
        }
        let mut demux = PsDemuxer::open(&path).expect("open");
        let duration = demux.duration().unwrap_or(Duration::from_secs(1));
        let target = duration / 2;
        demux.seek(target, SeekMode::Exact).expect("seek");
        let mut first = None;
        for _ in 0..200 {
            let Some(packet) = demux.read_packet().expect("read after seek") else {
                break;
            };
            if packet.pts.is_some() {
                first = packet.pts;
                break;
            }
        }
        let first = first.unwrap_or_else(|| panic!("{name}: no timestamp after seek"));
        let target_ticks = (target.as_micros() as i64) * 9 / 100;
        assert!(
            first >= target_ticks - 90_000,
            "{name}: first PTS {first} is far before target {target_ticks}"
        );
        eprintln!("{name}: seek to {target:?} landed on {first}");
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn vobsub_packets_decode_with_rpv_vobsub() {
    let root = root();
    let idx_path = root.join("target/fate/sub/vobsub.idx");
    let sub_path = root.join("target/fate/sub/vobsub.sub");
    if !idx_path.exists() || !sub_path.exists() {
        eprintln!("skipping VobSub integration: FATE sample missing");
        return;
    }
    let idx = rpv_vobsub::Idx::parse(&std::fs::read(&idx_path).expect("read idx")).expect("idx");
    let expected = idx.decode(&std::fs::read(&sub_path).expect("read sub"), 0);
    let mut demux = PsDemuxer::open(&sub_path).expect("open sub");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::VobSub)
        .cloned()
        .expect("VobSub stream");
    let mut decoder = rpv_vobsub::Decoder::new(idx.header.as_bytes());
    let mut decoded = 0usize;
    while let Some(packet) = demux.read_packet().expect("read") {
        if packet.stream != stream.index {
            continue;
        }
        if rpv_vobsub::decode_packet(&mut decoder, &packet).is_some() {
            decoded += 1;
        }
    }
    assert_eq!(
        decoded,
        expected.len(),
        "every SPU the demuxer produced must decode"
    );
    assert!(decoded >= 40, "FATE sample has {decoded} subtitles");
    eprintln!("VobSub: {decoded} demuxed SPUs decoded");
}

#[test]
fn concatenated_vob_cells_restart_the_timeline_without_breaking() {
    ensure_fixtures(&root());
    let path = root().join("target/ps-fixtures/ps-discontinuity.vob");
    if path.exists() {
        let mut demux = PsDemuxer::open(&path).expect("open");
        let mut video = Vec::new();
        while let Some(packet) = demux.read_packet().expect("read") {
            if packet.stream == 0
                && let Some(pts) = packet.pts
            {
                video.push(pts);
            }
        }
        assert!(
            video.windows(2).any(|pair| pair[1] < pair[0]),
            "the second cell must restart the timeline"
        );
        demux
            .seek(Duration::from_millis(1000), SeekMode::Exact)
            .expect("seek across the cell boundary");
        let mut found = false;
        for _ in 0..200 {
            let Some(packet) = demux.read_packet().expect("read after seek") else {
                break;
            };
            if packet.pts.is_some_and(|pts| pts >= 90_000) {
                found = true;
                break;
            }
        }
        assert!(found, "seek must land on the requested second");
    }
}

#[test]
#[ignore = "FATE corpus; see docs/testing-external-corpora.md"]
fn fate_packets_match_the_bridge() {
    for path in corpus(true) {
        compare(&path);
    }
}
