//! Decode a raw DTS file and write interleaved f32le to stdout.

use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use rpv_dts::Decoder;
use std::io::Write;

fn main() {
    let path = std::env::args().nth(1).expect("usage: dump_dts <file>");
    let data = std::fs::read(&path).expect("read");
    let stream = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Dts,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 48000,
        channels: 0,
    };
    let mut dec = Decoder::new(&stream).unwrap();
    let frames = dec.decode_packet(&data, Some(0)).unwrap();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut total = 0usize;
    let mut channels = 0usize;
    let mut peak = 0.0f32;
    for f in &frames {
        channels = f.channels as usize;
        total += f.samples.len() / channels;
        for &s in &f.samples {
            peak = peak.max(s.abs());
        }
        for s in &f.samples {
            out.write_all(&s.to_le_bytes()).unwrap();
        }
    }
    out.flush().unwrap();
    eprintln!(
        "frames={} samples={} channels={} peak={peak:.6}",
        frames.len(),
        total,
        channels
    );
}
