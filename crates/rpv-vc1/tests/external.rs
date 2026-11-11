//! Diagnostic: one media file through the streaming `Decoder`, packets from the
//! FFmpeg demuxer, against `/usr/bin/ffmpeg` framemd5. Reports the first
//! divergent picture or the failing packet. Set `RPV_VC1_FILE`.
use rpv_core::*;
use rpv_vc1::Decoder;
use std::path::Path;

fn oracle(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "1", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

fn hash(frame: &VideoFrame) -> String {
    let bytes: Vec<u8> = frame
        .planes
        .iter()
        .flat_map(|p| p.data.iter().copied())
        .collect();
    rpv_bridge::md5(&bytes)
}

#[test]
#[ignore = "external: set RPV_VC1_FILE to a VC-1/WMV3 file"]
fn external_file_equals_ffmpeg_framemd5() {
    let path = std::env::var_os("RPV_VC1_FILE").expect("RPV_VC1_FILE");
    let path = Path::new(&path);
    let mut demux = rpv_bridge::BridgeDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut decoder = Decoder::new(&info).unwrap();
    let mut got = Vec::new();
    let mut packets = 0;
    let mut failure = None;
    while let Some(mut packet) = demux.read_packet().unwrap() {
        if packet.stream != info.index {
            continue;
        }
        if packet.pts.is_none() && packet.duration.is_none() {
            // Timing is irrelevant to the pixels; some demuxers omit it.
            packet.duration = Some(1);
        }
        packets += 1;
        if let Err(e) = decoder.send(&packet) {
            failure = Some(format!(
                "packet {} (pts {:?}): {e}",
                packets - 1,
                packet.pts
            ));
            break;
        }
        while let Some(frame) = decoder.receive().unwrap() {
            got.push(hash(&frame));
        }
    }
    if failure.is_none() {
        decoder.drain().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            got.push(hash(&frame));
        }
    }
    let want = oracle(path);
    let first = got.iter().zip(&want).position(|(a, b)| a != b);
    println!(
        "{}: {} packets, {} pictures, oracle {}, first difference {first:?}, failure {failure:?}",
        path.display(),
        packets,
        got.len(),
        want.len()
    );
    assert!(failure.is_none(), "{failure:?}");
    assert_eq!(first, None);
    assert_eq!(got.len(), want.len());
}
