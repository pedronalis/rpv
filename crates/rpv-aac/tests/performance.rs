//! Full-episode decode speed for the native AAC decoder.
//!
//! The timing starts after every audio packet has been read into memory, so it measures the
//! decoder alone (release build, one core). Run with:
//!
//! ```text
//! RPV_AAC_BENCH=/path/to/episode.mkv \
//!   nice -n 19 cargo test -j 4 -p rpv-aac --release --test performance -- --ignored --nocapture
//! ```
use rpv_aac::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::{path::PathBuf, time::Instant};

const DEFAULT: &str = "/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv";

#[test]
#[ignore = "full episode; release build and explicit path"]
fn full_episode_decodes_at_least_200x_realtime() {
    let path = std::env::var_os("RPV_AAC_BENCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT));
    let mut demux = MkvDemuxer::open(&path).expect("open episode");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Aac)
        .cloned()
        .expect("AAC stream");
    let packets: Vec<Packet> = {
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().expect("packet") {
            if packet.stream == stream.index {
                packets.push(packet);
            }
        }
        packets
    };
    assert!(!packets.is_empty(), "no AAC packets");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let channels = decoder.channels() as u64;
    let rate = decoder.sample_rate() as u64;
    let start = Instant::now();
    let mut frames = 0u64;
    let mut samples = 0u64;
    for packet in &packets {
        decoder.send(packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            frames += 1;
            samples += frame.samples.len() as u64;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let audio_seconds = samples as f64 / (channels * rate) as f64;
    let ratio = audio_seconds / elapsed;
    eprintln!(
        "{}: {frames} frames, {:.3} s audio in {elapsed:.3} s = {ratio:.1}x realtime ({} channels, {rate} Hz)",
        path.file_name().unwrap().to_string_lossy(),
        audio_seconds,
        channels,
    );
    assert!(
        ratio >= 200.0,
        "AAC decode is only {ratio:.1}x realtime, below the 200x target"
    );
}

#[test]
#[ignore = "external HE-AAC corpus; release build"]
fn he_aac_decodes_at_least_10x_realtime() {
    use rpv_mp4::Mp4Demuxer;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fate/aac/al_sbr_ps_06_new.mp4");
    if !path.exists() {
        eprintln!("HE-AAC benchmark skipped: {} missing", path.display());
        return;
    }
    let mut demux = Mp4Demuxer::open(&path).expect("open HE-AAC");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Aac)
        .cloned()
        .expect("AAC stream");
    let packets: Vec<Packet> = {
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().expect("packet") {
            if packet.stream == stream.index {
                packets.push(packet);
            }
        }
        packets
    };
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let channels = decoder.channels() as u64;
    let rate = decoder.sample_rate() as u64;
    let start = Instant::now();
    let mut frames = 0u64;
    let mut samples = 0u64;
    for packet in &packets {
        decoder.send(packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            frames += 1;
            samples += frame.samples.len() as u64;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let audio_seconds = samples as f64 / (channels * rate) as f64;
    let ratio = audio_seconds / elapsed;
    eprintln!(
        "{}: {frames} frames, {:.3} s audio in {elapsed:.3} s = {ratio:.1}x realtime ({} channels, {rate} Hz)",
        path.file_name().unwrap().to_string_lossy(),
        audio_seconds,
        channels,
    );
    assert!(ratio >= 10.0, "HE-AAC decode is only {ratio:.1}x realtime");
}
