//! Full-track decode speed for the native Vorbis decoder.
//!
//! The timing starts after every audio packet has been read into memory, so it measures the
//! decoder alone (release build, one core). Run with:
//!
//! ```text
//! RPV_VORBIS_BENCH=/path/to/track.ogg \
//!   nice -n 19 cargo test -j 4 -p rpv-vorbis --release --test performance -- --ignored --nocapture
//! ```
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_vorbis::Decoder;
use std::{path::PathBuf, time::Instant};

const DEFAULT: &str = "../../target/19-audio/gnosia-e01.ogg";

#[test]
#[ignore = "full track; release build and explicit path"]
fn full_track_decodes_at_least_200x_realtime() {
    let path = std::env::var_os("RPV_VORBIS_BENCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT));
    let mut demux = OggDemuxer::open(&path).expect("open track");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .cloned()
        .expect("Vorbis stream");
    let packets: Vec<Packet> = {
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().expect("packet") {
            if packet.stream == stream.index {
                packets.push(packet);
            }
        }
        packets
    };
    assert!(!packets.is_empty(), "no Vorbis packets");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let channels = stream.channels as u64;
    let rate = stream.sample_rate as u64;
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
        "Vorbis decode is only {ratio:.1}x realtime, below the 200x target"
    );
}
