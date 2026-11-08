use rpv_core::{Demuxer, VideoDecoder};
use std::path::Path;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let path = Path::new(&path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (stream, packets) = if ext == "mkv" {
        let mut demux = rpv_mkv::MkvDemuxer::open(path).expect("mkv");
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.kind == rpv_core::StreamKind::Video)
            .expect("video")
            .clone();
        let mut packets = Vec::new();
        while let Some(p) = demux.read_packet().expect("packet") {
            packets.push(p);
        }
        (stream, packets)
    } else if ext == "avi" {
        let mut demux = rpv_avi::AviDemuxer::open_unpacked(path).expect("avi");
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.kind == rpv_core::StreamKind::Video)
            .expect("video")
            .clone();
        let mut packets = Vec::new();
        while let Some(p) = demux.read_packet().expect("packet") {
            packets.push(p);
        }
        (stream, packets)
    } else {
        let mut demux = rpv_ogg::OggDemuxer::open(path).expect("ogg");
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.kind == rpv_core::StreamKind::Video)
            .expect("video")
            .clone();
        let mut packets = Vec::new();
        while let Some(p) = demux.read_packet().expect("packet") {
            packets.push(p);
        }
        (stream, packets)
    };
    let mut decoder = if ext == "mkv" {
        rpv_theora::Decoder::new(&stream.extradata).expect("headers")
    } else if ext == "avi" {
        let version = if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("vp31"))
        {
            1
        } else {
            0
        };
        rpv_theora::Decoder::vp3(version, stream.width as usize, stream.height as usize)
    } else {
        rpv_theora::Decoder::new(&stream.extradata).expect("headers")
    };
    let mut n = 0;
    for packet in packets {
        if packet.stream != stream.index {
            continue;
        }
        if let Err(error) = decoder.send(&packet) {
            eprintln!("frame {n}: {error}");
            break;
        }
        while let Some(frame) = decoder.receive().expect("receive") {
            let mut bytes = Vec::new();
            for plane in &frame.planes {
                bytes.extend_from_slice(&plane.data);
            }
            let out = std::env::args()
                .nth(2)
                .map(|p| p.replace("{n}", &n.to_string()))
                .unwrap_or_else(|| format!("frame{n}.raw"));
            std::fs::write(out, &bytes).expect("write");
            n += 1;
        }
    }
    eprintln!("frames {n}");
}
