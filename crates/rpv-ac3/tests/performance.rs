//! Full-episode decode speed for the native AC-3 decoder.
//!
//! Run with:
//! `RPV_AC3_BENCH=/path/to/episode.mkv nice -n 19 cargo test -j 4 -p rpv-ac3 --release --test performance -- --ignored --nocapture`
use rpv_ac3::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::{path::PathBuf, time::Instant};

const DEFAULT: &str = "../../target/19-audio/gnosia-e01-ac3.mkv";

#[test]
#[ignore = "full episode; release build and explicit path"]
fn full_episode_decode_speed() {
    let path = std::env::var_os("RPV_AC3_BENCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT));
    let mut demux = MkvDemuxer::open(&path).expect("open episode");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Ac3)
        .cloned()
        .expect("AC-3 stream");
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
    let channels = u64::from(stream.channels.max(1));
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
    let audio_seconds = samples as f64 / (channels * u64::from(stream.sample_rate)) as f64;
    eprintln!(
        "{}: {frames} frames, {:.3} s audio in {elapsed:.3} s = {:.1}x realtime",
        path.file_name().unwrap().to_string_lossy(),
        audio_seconds,
        audio_seconds / elapsed
    );
}
