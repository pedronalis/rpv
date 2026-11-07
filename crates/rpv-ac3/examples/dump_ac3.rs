//! Decode a raw AC-3/E-AC-3 file to interleaved little-endian f32.
//!
//! Usage: `dump_ac3 <input> <output.f32>`. The whole file is handed to the
//! decoder as one packet, which lets it merge an independent frame with the
//! dependent E-AC-3 substream that follows it, the same superframe grouping
//! the reference demuxer performs. This is a development aid for comparing
//! against `ffmpeg -f f32le`.

use rpv_ac3::Decoder;
use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use std::io::Write;

fn main() {
    let mut args = std::env::args().skip(1);
    let input = args.next().expect("input");
    let output = args.next().expect("output");
    let bytes = std::fs::read(&input).expect("read input");
    let stream = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Ac3,
        time_base: Rational { num: 1, den: 48000 },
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
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let frames = decoder.decode_packet(&bytes, Some(0)).expect("decode");
    let mut out = Vec::new();
    let mut samples_per_channel = 0usize;
    for frame in frames {
        samples_per_channel += frame.samples.len() / frame.channels as usize;
        for sample in frame.samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    let mut file = std::fs::File::create(&output).expect("create output");
    file.write_all(&out).expect("write output");
    eprintln!(
        "{}: {} samples/channel ({:.3} s)",
        input,
        samples_per_channel,
        samples_per_channel as f32 / 48000.0
    );
}
