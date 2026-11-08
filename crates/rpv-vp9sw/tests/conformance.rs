use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::{Path, PathBuf};

fn vectors() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
    manifest
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, p)| root.join(p)))
        .filter(|p| p.starts_with(root.join("test-data/conformance/vp9/")))
        .filter(|p| !p.to_string_lossy().ends_with("md5sum"))
        .filter(|p| {
            std::env::var("RPV_CONFORMANCE_FILTER")
                .map_or(true, |f| p.file_name().unwrap().to_string_lossy().contains(&f))
        })
        .collect()
}

fn oracle(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("nice")
        .args(["-n", "19", "/usr/bin/ffmpeg", "-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-pix_fmt", "yuv420p", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

fn md5(data: &[u8]) -> String {
    // Delegated to a tiny local implementation kept in the example helper.
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    for c in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, v) in m.iter_mut().enumerate() {
            *v = u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut cc, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & cc) | (!b & d), i),
                1 => ((d & b) | (!d & cc), (5 * i + 1) % 16),
                2 => (b ^ cc ^ d, (3 * i + 5) % 16),
                _ => (cc ^ (b | !d), (7 * i) % 16),
            };
            let t = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = cc;
            cc = b;
            b = b.wrapping_add(t.rotate_left(S[i]));
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(cc);
        h[3] = h[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

fn pack(f: &rpv_core::VideoFrame) -> Vec<u8> {
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::new();
    for (i, p) in f.planes.iter().enumerate() {
        let (pw, ph) = if i == 0 { (w, h) } else { (cw, ch) };
        for row in 0..ph {
            out.extend_from_slice(&p.data[row * p.stride..row * p.stride + pw]);
        }
    }
    out
}

#[test]
#[ignore = "all VP9 profile-0 vectors against ffmpeg framemd5"]
fn framemd5() {
    let (mut equal, mut different, mut outside, mut errors) = (0, 0, 0, 0);
    for path in vectors() {
        let want = oracle(&path);
        let decoded: Result<Result<Vec<String>, String>, _> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut demux = BridgeDemuxer::open(&path).map_err(|e| e.to_string())?;
            let info = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .ok_or_else(|| "no video stream".to_string())?
                .clone();
            let mut dec = Decoder::new();
            let mut got = Vec::new();
            while let Some(pkt) = demux.read_packet().map_err(|e| e.to_string())? {
                if pkt.stream != info.index {
                    continue;
                }
                dec.send(&pkt).map_err(|e| e.to_string())?;
                while let Some(f) = dec.receive().map_err(|e| e.to_string())? {
                    got.push(md5(&pack(&f)));
                }
            }
            Ok(got)
        }));
        let got = match decoded {
            Ok(Ok(got)) => got,
            Ok(Err(e)) => {
                if e.contains("profile") {
                    println!("fora {}: {e}", path.display());
                    outside += 1;
                } else {
                    println!("erro {}: {e}", path.display());
                    errors += 1;
                }
                continue;
            }
            Err(_) => {
                println!("erro {}: panic", path.display());
                errors += 1;
                continue;
            }
        };
        if got == want {
            println!("igual {}: {} quadros", path.display(), got.len());
            equal += 1;
        } else {
            let first = got.iter().zip(&want).position(|(a, b)| a != b);
            println!(
                "diferente {}: {} quadros, primeiro {:?}",
                path.display(),
                got.len(),
                first
            );
            different += 1;
        }
    }
    println!("{equal} iguais, {different} diferentes, {outside} fora, {errors} erros");
    // A sweep that never fails proves nothing: a missing vector or a read
    // error must be a hard failure, and every supported vector must match.
    assert_eq!(errors, 0, "{errors} vectors failed to decode");
    assert_eq!(different, 0, "{different} supported vectors differ from ffmpeg");
    assert!(
        equal >= 427,
        "only {equal} equal vectors, expected at least 427"
    );
}
