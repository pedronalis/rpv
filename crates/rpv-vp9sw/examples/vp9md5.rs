//! Decode a VP9 file and print/compare frame MD5s.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(&args[1]);
    let limit: usize = args
        .get(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let mut demux = BridgeDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new();
    if let Ok(t) = std::env::var("RPV_THREADS") {
        dec.set_threads(t.parse().unwrap_or(1));
    }
    let mut got = Vec::new();
    let mut n = 0;
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        if let Err(e) = dec.send(&pkt) {
            eprintln!("send frame {n}: {e}");
            break;
        }
        n += 1;
        while let Some(frame) = dec.receive().unwrap() {
            if got.is_empty() {
                let _ = std::fs::write("target/ours.yuv", pack(&frame));
            }
            if std::env::var_os("RPV_DUMP_ALL").is_some() {
                let _ = std::fs::write(format!("target/ours_{}.yuv", got.len()), pack(&frame));
            }
            got.push(hex(&md5(&pack(&frame))));
            if got.len() >= limit {
                break;
            }
        }
        if got.len() >= limit {
            break;
        }
    }
    if got.len() < limit {
        dec.drain().unwrap();
        while let Some(frame) = dec.receive().unwrap() {
            if got.is_empty() {
                let _ = std::fs::write("target/ours.yuv", pack(&frame));
            }
            if std::env::var_os("RPV_DUMP_ALL").is_some() {
                let _ = std::fs::write(format!("target/ours_{}.yuv", got.len()), pack(&frame));
            }
            got.push(hex(&md5(&pack(&frame))));
            if got.len() >= limit {
                break;
            }
        }
    }
    let want = if args.get(3).is_some_and(|v| v == "--oracle") {
        oracle(path)
    } else {
        Vec::new()
    };
    for (i, h) in got.iter().enumerate() {
        let mark = if want.get(i).is_some_and(|w| w == h) {
            "igual"
        } else if !want.is_empty() {
            "diferente"
        } else {
            ""
        };
        println!("{i} {h} {mark}");
    }
    if !want.is_empty() {
        let mut same = 0;
        let first = got.iter().zip(&want).position(|(a, b)| a != b);
        for (a, b) in got.iter().zip(&want) {
            if a == b {
                same += 1;
            }
        }
        println!(
            "got {} want {} same {} first {:?}",
            got.len(),
            want.len(),
            same,
            first
        );
    }
}

pub fn pack(frame: &rpv_core::VideoFrame) -> Vec<u8> {
    use rpv_core::PixelFormat;
    let (sx, sy, bytes) = match frame.format {
        PixelFormat::Yuv420p => (2usize, 2usize, 1usize),
        PixelFormat::Yuv420p10 | PixelFormat::Yuv420p12 => (2, 2, 2),
        PixelFormat::Yuv422p => (2, 1, 1),
        PixelFormat::Yuv422p10 | PixelFormat::Yuv422p12 => (2, 1, 2),
        PixelFormat::Yuv440p => (1, 2, 1),
        PixelFormat::Yuv440p10 | PixelFormat::Yuv440p12 => (1, 2, 2),
        PixelFormat::Yuv444p => (1, 1, 1),
        PixelFormat::Yuv444p10 | PixelFormat::Yuv444p12 => (1, 1, 2),
        _ => panic!("unsupported format {:?}", frame.format),
    };
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut out = Vec::new();
    for (i, plane) in frame.planes.iter().enumerate() {
        let (pw, ph) = if i == 0 {
            (w, h)
        } else {
            (w.div_ceil(sx), h.div_ceil(sy))
        };
        for row in 0..ph {
            let start = row * plane.stride;
            out.extend_from_slice(&plane.data[start..start + pw * bytes]);
        }
    }
    out
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    for chunk in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, v) in m.iter_mut().enumerate() {
            *v = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(S[i]));
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn oracle(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("nice")
        .args([
            "-n",
            "19",
            "/usr/bin/ffmpeg",
            "-v",
            "error",
            "-threads",
            "2",
            "-i",
        ])
        .arg(path)
        .args([
            "-map", "0:v:0", "-f", "framemd5", "-pix_fmt", "yuv420p", "-",
        ])
        .output()
        .unwrap();
    if !out.status.success() {
        eprintln!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}
