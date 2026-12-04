use rpv_image::{
    ChromaLocation,
    restore::{
        chroma_guided,
        recon::{Krig, chroma_cfl, chroma_krig, chroma_krig_with},
    },
};

type Method = fn(&[f64], &[f64], [u32; 2], ChromaLocation, u8) -> rpv_image::Result<Vec<f64>>;
const METHODS: [(&str, Method); 3] = [
    ("joint", chroma_guided),
    ("cfl", chroma_cfl),
    ("krig", chroma_krig),
];

/// Bilinear 2:1 reduction to the chroma sites of `location` (tent of radius two
/// pixels, edges repeated), the same filter the reconstructions assume.
fn reduce(plane: &[f64], [w, h]: [u32; 2], offset: [f64; 2]) -> Vec<f64> {
    let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
    let tap = |site: f64, len: u32| -> Vec<(usize, f64)> {
        let first = (site - 2.0).floor() as i64 + 1;
        let mut t: Vec<_> = (first..first + 4)
            .filter_map(|p| {
                let v = 1.0 - (p as f64 - site).abs() / 2.0;
                (v > 0.0).then(|| (p.clamp(0, i64::from(len) - 1) as usize, v))
            })
            .collect();
        let s: f64 = t.iter().map(|x| x.1).sum();
        t.iter_mut().for_each(|x| x.1 /= s);
        t
    };
    let mut rows = vec![0.0; cw * h as usize];
    for sx in 0..cw {
        let t = tap(2.0 * sx as f64 + offset[0], w);
        for y in 0..h as usize {
            rows[y * cw + sx] = t.iter().map(|&(x, v)| v * plane[y * w as usize + x]).sum();
        }
    }
    let mut out = vec![0.0; cw * ch];
    for sy in 0..ch {
        let t = tap(2.0 * sy as f64 + offset[1], h);
        for sx in 0..cw {
            out[sy * cw + sx] = t.iter().map(|&(y, v)| v * rows[y * cw + sx]).sum();
        }
    }
    out
}

#[test]
fn flat_chroma_is_exact_and_results_are_deterministic() {
    let (w, h) = (40_u32, 24_u32);
    let guide: Vec<f64> = (0..w * h)
        .map(|i| if (i % w) % 7 < 3 { 40.0 } else { 210.0 })
        .collect();
    let flat = vec![131.0; 20 * 12];
    for (name, method) in METHODS {
        let out = method(&flat, &guide, [w, h], ChromaLocation::Left, 8).unwrap();
        assert!(out.iter().all(|&v| v == 131.0), "{name}");
    }
    let chroma: Vec<f64> = (0..20 * 12).map(|i| ((i * 37 + 11) % 200) as f64).collect();
    for (name, method) in METHODS {
        let a = method(&chroma, &guide, [w, h], ChromaLocation::Center, 8).unwrap();
        let b = method(&chroma, &guide, [w, h], ChromaLocation::Center, 8).unwrap();
        assert_eq!(a, b, "{name}");
        assert_eq!(a.len(), (w * h) as usize);
    }
}

#[test]
fn linear_chroma_ramp_is_sited_correctly() {
    // Chroma linear in luma coordinates, sampled at the declared sites. A siting
    // slip of half a luma pixel would cost one code at slope two.
    let (w, h) = (48_u32, 32_u32);
    let guide = vec![120.0; (w * h) as usize];
    for location in [
        ChromaLocation::Left,
        ChromaLocation::Center,
        ChromaLocation::TopLeft,
    ] {
        let [ox, oy] = location.offset([1, 1]).unwrap();
        let truth = |x: f64, y: f64| 20.0 + 2.0 * x + 1.5 * y;
        let chroma: Vec<f64> = (0..24 * 16)
            .map(|i| truth(2.0 * (i % 24) as f64 + ox, 2.0 * (i / 24) as f64 + oy))
            .collect();
        for (name, method) in METHODS {
            let out = method(&chroma, &guide, [w, h], location, 8).unwrap();
            for y in 6..h - 6 {
                for x in 6..w - 6 {
                    let e = out[(y * w + x) as usize] - truth(f64::from(x), f64::from(y));
                    assert!(e.abs() < 0.25, "{name} {location:?} at {x},{y}: {e}");
                }
            }
        }
    }
}

#[test]
fn luma_aligned_edge_is_sharper_than_the_unguided_polar() {
    // 4:4:4 truth: a stroke boundary at odd x shared by luma and chroma.
    let (w, h) = (64_u32, 32_u32);
    let edge = |x: u32| x >= 33;
    let luma: Vec<f64> = (0..w * h)
        .map(|i| if edge(i % w) { 200.0 } else { 50.0 })
        .collect();
    let truth: Vec<f64> = (0..w * h)
        .map(|i| if edge(i % w) { 160.0 } else { 100.0 })
        .collect();
    let offset = ChromaLocation::Left.offset([1, 1]).unwrap();
    let chroma = reduce(&truth, [w, h], offset);
    let flat = vec![128.0; luma.len()];
    let polar = chroma_guided(&chroma, &flat, [w, h], ChromaLocation::Left, 8).unwrap();
    let error = |p: &[f64]| -> f64 {
        (0..h)
            .flat_map(|y| (28..38).map(move |x| (y * w + x) as usize))
            .map(|i| (p[i] - truth[i]).powi(2))
            .sum()
    };
    let base = error(&polar);
    for (name, method) in METHODS {
        let out = method(&chroma, &luma, [w, h], ChromaLocation::Left, 8).unwrap();
        assert!(
            error(&out) < 0.5 * base,
            "{name}: {} vs polar {base}",
            error(&out)
        );
    }
}

#[test]
fn invalid_geometry_depth_and_codes_are_rejected() {
    for (name, method) in [("cfl", chroma_cfl as Method), ("krig", chroma_krig)] {
        assert!(
            method(&[0.0; 3], &[0.0; 16], [4, 4], ChromaLocation::Left, 8).is_err(),
            "{name}"
        );
        assert!(method(&[0.0; 4], &[0.0; 15], [4, 4], ChromaLocation::Left, 8).is_err());
        assert!(method(&[0.0; 4], &[0.0; 16], [4, 4], ChromaLocation::Left, 9).is_err());
        assert!(method(&[256.0; 4], &[0.0; 16], [4, 4], ChromaLocation::Left, 8).is_err());
        assert!(method(&[0.0; 4], &[0.0; 16], [4, 4], ChromaLocation::Unknown(9), 8).is_err());
    }
    for bad in [
        Krig {
            space: 0.0,
            ..Krig::default()
        },
        Krig {
            luma: f64::NAN,
            ..Krig::default()
        },
        Krig {
            nugget: -1.0,
            ..Krig::default()
        },
    ] {
        assert!(
            chroma_krig_with(&[0.0; 4], &[0.0; 16], [4, 4], ChromaLocation::Left, 8, bad).is_err()
        );
    }
}

#[test]
fn ten_bit_is_eight_bit_times_four() {
    let (w, h) = (24_u32, 16_u32);
    let guide: Vec<f64> = (0..w * h).map(|i| ((i * 29 + 3) % 230) as f64).collect();
    let chroma: Vec<f64> = (0..12 * 8).map(|i| ((i * 53 + 7) % 220) as f64).collect();
    let (guide10, chroma10): (Vec<f64>, Vec<f64>) = (
        guide.iter().map(|v| v * 4.0).collect(),
        chroma.iter().map(|v| v * 4.0).collect(),
    );
    for (name, method) in METHODS {
        let a = method(&chroma, &guide, [w, h], ChromaLocation::Left, 8).unwrap();
        let b = method(&chroma10, &guide10, [w, h], ChromaLocation::Left, 10).unwrap();
        for (x, y) in a.iter().zip(&b) {
            assert!((4.0 * x - y).abs() < 1e-6, "{name}: {x} {y}");
        }
    }
}

#[test]
fn ordinary_kriging_variant_is_bounded() {
    let (w, h) = (24_u32, 16_u32);
    let guide: Vec<f64> = (0..w * h).map(|i| ((i * 29 + 3) % 230) as f64).collect();
    let chroma: Vec<f64> = (0..12 * 8).map(|i| ((i * 53 + 7) % 220) as f64).collect();
    let ordinary = Krig {
        ordinary: true,
        ..Krig::default()
    };
    let out = chroma_krig_with(&chroma, &guide, [w, h], ChromaLocation::Left, 8, ordinary).unwrap();
    let (lo, hi) = chroma
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    assert!(out.iter().all(|v| (lo..=hi).contains(v)));
    assert_ne!(
        out,
        chroma_krig(&chroma, &guide, [w, h], ChromaLocation::Left, 8).unwrap()
    );
}

/// PSNR of the three reconstructions on real frames. Ground truth 4:4:4 is a 1080p
/// 4:2:0 frame with its luma halved to the native chroma sites (Left); that truth is
/// subsampled again to 4:2:0 and reconstructed. Frames: `frames.tsv` (name, WxH, seek, path)
/// and `<name>.yuv` (yuv420p) in `$RPV_CHROMA_FRAMES`; the table also goes to
/// `$RPV_CHROMA_FRAMES/psnr.tsv`. Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore]
fn psnr_table_on_real_frames() {
    let dir =
        std::path::PathBuf::from(std::env::var("RPV_CHROMA_FRAMES").expect("RPV_CHROMA_FRAMES"));
    let list = std::fs::read_to_string(dir.join("frames.tsv")).unwrap();
    let location = ChromaLocation::Left;
    let offset = location.offset([1, 1]).unwrap();
    let names = ["polar", "joint", "cfl", "krig"];
    let mut table = String::from("frame\tsize\tedge%");
    for n in names {
        table += &format!("\t{n}\t{n}_edge");
    }
    table += "\n";
    let mut totals = [[0.0_f64; 2]; 4];
    let mut edge_frames = 0;
    let mut frames = 0;
    for line in list.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split('\t');
        let name = fields.next().unwrap();
        let dims: Vec<u32> = fields
            .next()
            .unwrap()
            .split('x')
            .filter_map(|v| v.parse().ok())
            .take(2)
            .collect();
        let (w, h) = (dims[0], dims[1]);
        let bytes = std::fs::read(dir.join(format!("{name}.yuv"))).unwrap();
        assert_eq!(bytes.len(), (w * h * 3 / 2) as usize, "{name} size");
        let planes: Vec<f64> = bytes.iter().map(|&b| f64::from(b)).collect();
        let (y, rest) = planes.split_at((w * h) as usize);
        let (u, v) = rest.split_at((w * h / 4) as usize);
        let (gw, gh) = (w / 2, h / 2);
        let luma = reduce(y, [w, h], offset);
        let flat = vec![128.0; luma.len()];
        // Edge pixels: 3x3 range of either true chroma plane above eight codes.
        let edge: Vec<bool> = (0..gw * gh)
            .map(|i| {
                let (x, yy) = ((i % gw) as i32, (i / gw) as i32);
                [u, v].iter().any(|p| {
                    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            let sx = (x + dx).clamp(0, gw as i32 - 1) as u32;
                            let sy = (yy + dy).clamp(0, gh as i32 - 1) as u32;
                            let s = p[(sy * gw + sx) as usize];
                            lo = lo.min(s);
                            hi = hi.max(s);
                        }
                    }
                    hi - lo > 8.0
                })
            })
            .collect();
        let edges = edge.iter().filter(|&&e| e).count();
        let mut sq = [[0.0_f64; 2]; 4];
        for truth in [u, v] {
            let sub = reduce(truth, [gw, gh], offset);
            let outs = [
                chroma_guided(&sub, &flat, [gw, gh], location, 8).unwrap(),
                chroma_guided(&sub, &luma, [gw, gh], location, 8).unwrap(),
                chroma_cfl(&sub, &luma, [gw, gh], location, 8).unwrap(),
                chroma_krig(&sub, &luma, [gw, gh], location, 8).unwrap(),
            ];
            for (m, out) in outs.iter().enumerate() {
                for (i, (&o, &t)) in out.iter().zip(truth).enumerate() {
                    let e = (o - t) * (o - t);
                    sq[m][0] += e;
                    if edge[i] {
                        sq[m][1] += e;
                    }
                }
            }
        }
        let psnr = |s: f64, n: usize| 10.0 * (255.0 * 255.0 / (s / n as f64).max(1e-12)).log10();
        table += &format!(
            "{name}\t{gw}x{gh}\t{:.1}",
            100.0 * edges as f64 / (gw * gh) as f64
        );
        for m in 0..4 {
            let whole = psnr(sq[m][0], 2 * (gw * gh) as usize);
            let at_edges = psnr(sq[m][1], 2 * edges.max(1));
            totals[m][0] += whole;
            if edges > 0 {
                totals[m][1] += at_edges;
            }
            table += &format!("\t{whole:.2}\t{at_edges:.2}");
        }
        table += "\n";
        frames += 1;
        edge_frames += usize::from(edges > 0);
    }
    table += &format!("mean\t{frames} frames\t");
    for t in totals {
        table += &format!(
            "\t{:.2}\t{:.2}",
            t[0] / frames as f64,
            t[1] / edge_frames.max(1) as f64
        );
    }
    table += "\n";
    std::fs::write(dir.join("psnr.tsv"), &table).unwrap();
    println!("{table}");
    assert_eq!(frames, 12);
}
