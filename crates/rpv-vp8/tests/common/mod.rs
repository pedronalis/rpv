#![allow(dead_code)]
use std::path::{Path, PathBuf};

pub fn ivf_frames(data: &[u8]) -> Vec<(Vec<u8>, i64)> {
    assert!(data.len() >= 32 && &data[..4] == b"DKIF");
    let mut at = 32usize;
    let mut out = Vec::new();
    while at + 12 <= data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let ts = u64::from_le_bytes(data[at + 4..at + 12].try_into().unwrap()) as i64;
        at += 12;
        if size == 0 || at + size > data.len() {
            break;
        }
        out.push((data[at..at + size].to_vec(), ts));
        at += size;
    }
    out
}

pub fn manifest() -> Vec<(&'static str, &'static str, usize, usize)> {
    include_str!("../data/fate-manifest.tsv")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| {
            let columns: Vec<_> = line.split('\t').collect();
            assert_eq!(columns.len(), 4);
            (
                columns[0],
                columns[1],
                columns[2].parse().unwrap(),
                columns[3].parse().unwrap(),
            )
        })
        .collect()
}

pub fn vectors() -> Vec<PathBuf> {
    vectors_from(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/vp8fate"))
}

pub fn vectors_from(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .expect("missing VP8 corpus; see docs/testing-external-corpora.md")
        .map(|e| e.expect("unreadable VP8 corpus entry"))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "ivf"))
        .collect();
    v.sort();
    assert!(!v.is_empty(), "empty VP8 corpus: {}", dir.display());
    let expected = manifest();
    assert_eq!(v.len(), expected.len(), "incomplete VP8 FATE corpus");
    for (path, &(name, digest, packets, shown)) in v.iter().zip(&expected) {
        assert_eq!(
            path.file_name().unwrap().to_str().unwrap(),
            name,
            "unexpected FATE vector"
        );
        let data = std::fs::read(path).expect("unreadable FATE vector");
        assert_eq!(hex(&md5(&data)), digest, "changed FATE vector: {name}");
        let frames = ivf_frames(&data);
        assert_eq!(frames.len(), packets, "incomplete IVF packet count: {name}");
        assert_eq!(
            frames
                .iter()
                .filter(|(data, _)| data[0] & 0x10 != 0)
                .count(),
            shown,
            "wrong shown frame count: {name}"
        );
    }
    v
}

pub fn pack(frame: &rpv_core::VideoFrame) -> Vec<u8> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::new();
    for (i, plane) in frame.planes.iter().enumerate() {
        let (pw, ph) = if i == 0 { (w, h) } else { (cw, ch) };
        for row in 0..ph {
            out.extend_from_slice(&plane.data[row * plane.stride..row * plane.stride + pw]);
        }
    }
    out
}

// Small MD5 implementation, used to reproduce `-f framemd5` output.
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
        .args(["-n", "19"])
        .arg(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "/usr/bin/ffmpeg".into()))
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args([
            "-map", "0:v:0", "-f", "framemd5", "-pix_fmt", "yuv420p", "-",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let frames: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect();
    assert!(!frames.is_empty(), "empty VP8 oracle output");
    frames
}
