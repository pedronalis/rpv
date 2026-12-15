//! Bounded-memory decode/framemd5 proof. Never retains raw video or all hashes.
//! RPV_PERF_FILE selects read-only media; RPV_PERF_VERIFY enables the oracle.
//! RPV_PERF_FRAMES limits diagnostic prefixes; only EOF counts as a full proof.
//! RPV_PERF_THREADS selects the decoder thread count (default 1).
//! RPV_PERF_GAP_MS pauses after draining each packet's frames, like a
//! player presenting them, so pictures finish between `receive` and `send`.
//! RPV_PERF_NATIVE_MD5 writes `frame,md5` of every native frame (no oracle
//! needed; compare offline against a complete FFmpeg framemd5 list).
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder, VideoFrame};
use rpv_h264sw::Decoder;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Instant;

struct Oracle {
    child: Child,
    output: BufReader<ChildStdout>,
    hashes: Option<BufWriter<std::fs::File>>,
}
impl Oracle {
    fn new(path: &Path) -> Self {
        let mut child =
            Command::new(std::env::var("RPV_FFMPEG").unwrap_or_else(|_| "/usr/bin/ffmpeg".into()))
                .args(["-v", "error", "-hwaccel", "none", "-threads", "2", "-i"])
                .arg(path)
                // Preserve the decoder's native pixel format, including 10 bits.
                .args([
                    "-map", "0:v:0", "-an", "-sn", "-threads", "2", "-f", "framemd5", "-",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let hashes = std::env::var_os("RPV_PERF_HASHES").map(|path| {
            let mut writer = BufWriter::new(std::fs::File::create(path).unwrap());
            writeln!(
                writer,
                "frame,pts,width,height,pixel_format,bytes,native_md5,ffmpeg_md5"
            )
            .unwrap();
            writer
        });
        Self {
            child,
            output,
            hashes,
        }
    }
    fn next(&mut self) -> Option<(usize, String)> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.output.read_line(&mut line).unwrap() == 0 {
                return None;
            }
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            assert_eq!(fields.len(), 6, "malformed framemd5 line");
            return Some((fields[4].parse().unwrap(), fields[5].to_owned()));
        }
    }
    fn check(&mut self, frame: &VideoFrame, count: usize) {
        let bytes: Vec<_> = frame
            .planes
            .iter()
            .flat_map(|p| p.data.iter().copied())
            .collect();
        let (size, hash) = self.next().expect("native decoder produced an extra frame");
        assert_eq!(bytes.len(), size, "native pixel format/size, frame {count}");
        let actual = rpv_bridge::md5(&bytes);
        if let Some(writer) = &mut self.hashes {
            writeln!(
                writer,
                "{count},{},{},{},{:?},{},{actual},{hash}",
                frame.pts,
                frame.width,
                frame.height,
                frame.format,
                bytes.len()
            )
            .unwrap();
        }
        assert_eq!(actual, hash, "frame {count}, PTS {}", frame.pts);
    }
}
impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_native(native: &mut BufWriter<std::fs::File>, frame: &VideoFrame, count: usize) {
    let bytes: Vec<_> = frame
        .planes
        .iter()
        .flat_map(|p| p.data.iter().copied())
        .collect();
    writeln!(
        native,
        "{count},{},{}",
        bytes.len(),
        rpv_bridge::md5(&bytes)
    )
    .unwrap();
}

#[test]
#[ignore = "external CPU-only input; RPV_PERF_VERIFY=1 proves every native frame against FFmpeg"]
fn perf_decode() {
    let path = std::env::var("RPV_PERF_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../test-data/conformance/h264/fate/NLMQ1_JVC_C.264")
        });
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new(&info).unwrap();
    let threads = std::env::var("RPV_PERF_THREADS")
        .ok()
        .map_or(1, |v| v.parse::<usize>().unwrap());
    dec.set_threads(threads).unwrap();
    let mut native = std::env::var_os("RPV_PERF_NATIVE_MD5")
        .map(|path| BufWriter::new(std::fs::File::create(path).unwrap()));
    let limit = std::env::var("RPV_PERF_FRAMES")
        .ok()
        .map(|v| v.parse::<usize>().unwrap());
    assert!(limit.is_none_or(|n| n > 0));
    let mut oracle = std::env::var_os("RPV_PERF_VERIFY").map(|_| Oracle::new(&path));
    let gap = std::env::var("RPV_PERF_GAP_MS")
        .ok()
        .map(|v| std::time::Duration::from_millis(v.parse().unwrap()));
    let mut frames = 0;
    let start = Instant::now();
    let mut partial = false;
    'packets: while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        dec.send(&pkt)
            .unwrap_or_else(|e| panic!("native send after {frames} frames: {e:?}"));
        while let Some(frame) = dec.receive().unwrap() {
            if let Some(oracle) = &mut oracle {
                oracle.check(&frame, frames);
            }
            if let Some(native) = &mut native {
                write_native(native, &frame, frames);
            }
            frames += 1;
            if frames % 1000 == 0 {
                println!(
                    "progress frames={frames} pts={} elapsed_s={:.3}",
                    frame.pts,
                    start.elapsed().as_secs_f64()
                );
            }
            if limit.is_some_and(|n| frames >= n) {
                partial = true;
                break 'packets;
            }
        }
        if let Some(gap) = gap {
            std::thread::sleep(gap);
        }
    }
    if !partial {
        dec.finish()
            .unwrap_or_else(|e| panic!("native EOF after {frames} frames: {e:?}"));
        while let Some(frame) = dec.receive().unwrap() {
            if let Some(oracle) = &mut oracle {
                oracle.check(&frame, frames);
            }
            if let Some(native) = &mut native {
                write_native(native, &frame, frames);
            }
            frames += 1;
        }
        if let Some(oracle) = &mut oracle {
            assert!(
                oracle.next().is_none(),
                "native decoder omitted trailing frames"
            );
            assert!(oracle.child.wait().unwrap().success());
        }
    }
    assert!(frames > 0, "empty proof");
    if let Some(native) = &mut native {
        native.flush().unwrap();
    }
    println!(
        "{}: {frames} frames, {}x{}, {:.3}s, {:.3} fps, threads={threads}, oracle={}, {}",
        path.display(),
        info.width,
        info.height,
        start.elapsed().as_secs_f64(),
        frames as f64 / start.elapsed().as_secs_f64(),
        oracle.is_some(),
        if partial { "PARTIAL" } else { "EOF" }
    );
}

/// Seek latency: for each keyframe after the first, `flush` and send from it
/// until the first frame comes out; prints the sends and milliseconds.
/// RPV_PERF_SEEKING turns on the decoder's seeking mode after each flush.
#[test]
#[ignore = "external CPU-only input; RPV_PERF_FILE and RPV_PERF_THREADS as above"]
fn perf_seek_first_frame() {
    let path = PathBuf::from(std::env::var("RPV_PERF_FILE").unwrap());
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream == info.index {
            packets.push(pkt);
        }
    }
    let keys: Vec<usize> = (1..packets.len())
        .filter(|&i| packets[i].keyframe)
        .take(12)
        .collect();
    let threads = std::env::var("RPV_PERF_THREADS")
        .ok()
        .map_or(1, |v| v.parse::<usize>().unwrap());
    let mut dec = Decoder::new(&info).unwrap();
    dec.set_threads(threads).unwrap();
    for &key in &keys {
        dec.flush();
        dec.set_seeking(std::env::var_os("RPV_PERF_SEEKING").is_some());
        let start = Instant::now();
        let mut sends = 0;
        let first = 'out: {
            for pkt in &packets[key..] {
                dec.send(pkt).unwrap();
                sends += 1;
                if let Some(frame) = dec.receive().unwrap() {
                    break 'out frame.pts;
                }
            }
            panic!("no frame after keyframe {key}");
        };
        println!(
            "seek key={key} pts={:?} first={first} sends={sends} ms={:.1}",
            packets[key].pts,
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}
