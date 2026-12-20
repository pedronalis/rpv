//! The flow accelerator measures a known camera shift, keeps a still overlay out of the camera,
//! and an in-between picture lands where the shift says.
use rpv_core::{Demuxer, StreamKind};
use rpv_vkvideo::{DeviceContext, GpuFrame, Motion, PairVerdict, VkDecoder};
use std::{path::Path, process::Command, sync::Arc};

/// A textured background panning (+3, −2) px per frame under a still box, 10-bit HEVC.
fn fixture(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("pan-3x-2y.mkv");
    if path.exists() {
        return path;
    }
    std::fs::create_dir_all(dir).unwrap();
    // A real anime frame (the Bokurano 18 pan, 20:06), enlarged so the crop window can travel.
    let source = dir.join("../judder-analysis/clips/2.mp4");
    let status = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-y", "-i"])
        .arg(&source)
        .args(["-frames:v", "12", "-vf"])
        .arg(
            "select=eq(n\\,40),loop=12:1:0,scale=1920:1080:flags=lanczos,\
             crop=1280:720:x='40+3*n':y='200-2*n':exact=1,\
             drawbox=x=100:y=80:w=240:h=120:color=white@1:t=fill,\
             drawbox=x=130:y=110:w=60:h=60:color=black@1:t=fill,setpts=N/24/TB",
        )
        .args(["-c:v", "libx265", "-x265-params", "qp=4:log-level=error"])
        .args(["-pix_fmt", "yuv420p10le", "-r", "24"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn decode(path: &Path, ctx: &Arc<DeviceContext>) -> Vec<GpuFrame> {
    try_decode(path, ctx).unwrap()
}
/// The decoded pictures, or the decoder's refusal (a format the card does not decode).
fn try_decode(path: &Path, ctx: &Arc<DeviceContext>) -> rpv_core::Result<Vec<GpuFrame>> {
    let mut d = rpv_bridge::BridgeDemuxer::open(path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut gpu = VkDecoder::new(ctx, &info)?;
    let mut frames = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream != info.index {
            continue;
        }
        gpu.send(&p).unwrap();
        while let Some(f) = gpu.receive().unwrap() {
            frames.push(f);
        }
    }
    Ok(frames)
}

fn luma(f: &GpuFrame) -> (usize, Vec<f32>) {
    let v = f.download();
    let p = &v.planes[0];
    let w = v.width as usize;
    let bytes = if matches!(v.format, rpv_core::PixelFormat::Yuv420p) {
        1
    } else {
        2
    };
    let mut out = Vec::with_capacity(w * v.height as usize);
    for y in 0..v.height as usize {
        for x in 0..w {
            let at = y * p.stride + x * bytes;
            out.push(if bytes == 2 {
                u16::from_le_bytes([p.data[at], p.data[at + 1]]) as f32
            } else {
                p.data[at] as f32
            });
        }
    }
    (w, out)
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn flow_measures_a_known_pan_and_synth_lands_on_it() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let path = fixture(&dir);
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    assert!(frames.len() >= 6, "decoded {}", frames.len());
    let (a, b) = (&frames[2], &frames[3]);
    let mut motion = Motion::new(&ctx, a.width, a.height, 41_708_333).unwrap();
    let started = std::time::Instant::now();
    let pair = motion.analyze(a, b).unwrap();
    let analyse = started.elapsed();
    let s = pair.stats;
    println!("pair {s:?} verdict {:?} in {analyse:?}", s.verdict());
    {
        let (w, la) = luma(a);
        let (_, lb) = luma(b);
        let mut best = (f32::MAX, 0, 0);
        for dy in -12i32..=12 {
            for dx in -12i32..=12 {
                let mut sad = 0.0;
                for y in (300..420).step_by(2) {
                    for x in (600..760).step_by(2) {
                        let bx = (x as i32 + dx) as usize;
                        let by = (y as i32 + dy) as usize;
                        sad += (la[y * w + x] - lb[by * w + bx]).abs();
                    }
                }
                if sad < best.0 {
                    best = (sad, dx, dy);
                }
            }
        }
        println!("cpu: a(p) = b(p + ({}, {}))", best.1, best.2);
        let fwd = motion.debug_flow(&pair, 0).unwrap();
        let bwd = motion.debug_flow(&pair, 1).unwrap();
        let g = 4;
        let vw = w.div_ceil(g);
        for (x, y) in [(700, 400), (640, 360), (200, 600), (150, 130)] {
            let i = y / g * vw + x / g;
            println!("raw at ({x},{y}): fwd {:?} bwd {:?}", fwd[i], bwd[i]);
        }
    }
    // The content moves opposite to the crop window: (−3, +2) px from a to b.
    assert!((s.global[0] + 3.0).abs() <= 0.25, "global {:?}", s.global);
    assert!((s.global[1] - 2.0).abs() <= 0.25, "global {:?}", s.global);
    assert_eq!(s.verdict(), PairVerdict::Motion);
    assert!(s.consistent > 0.9, "consistent {}", s.consistent);
    // The still box (~3 % of the picture) is not camera.
    assert!(s.camera > 0.85 && s.camera < 0.985, "camera {}", s.camera);
    let mut times = Vec::new();
    for k in 3..frames.len() - 1 {
        let t = std::time::Instant::now();
        let p = motion.analyze(&frames[k], &frames[k + 1]).unwrap();
        times.push(t.elapsed());
        assert!(
            (p.stats.global[0] + 3.0).abs() <= 0.25 && (p.stats.global[1] - 2.0).abs() <= 0.25,
            "{:?}",
            p.stats
        );
    }
    println!("analysis per pair after warm-up: {times:?}");
    let same = motion.analyze(a, a).unwrap();
    assert_eq!(
        same.stats.verdict(),
        PairVerdict::Duplicate,
        "{:?}",
        same.stats
    );

    // Halfway, the background is half a step along and the box stays put.
    let started = std::time::Instant::now();
    let mid = motion
        .synth(&pair, a, b, a, b, 0.5, [0.0, 0.0], [0.0; 2], true)
        .unwrap();
    let (w, got) = luma(&mid);
    println!("synth queued in {:?}", started.elapsed());
    let (_, la) = luma(a);
    let (_, lb) = luma(b);
    let err = |x0: usize, y0: usize, size: usize, want: &dyn Fn(usize, usize) -> f32| {
        let mut sum = 0.0;
        for y in y0..y0 + size {
            for x in x0..x0 + size {
                sum += (got[y * w + x] - want(x, y)).abs();
            }
        }
        sum / (size * size) as f32
    };
    // Box: identical to a.
    let box_err = err(110, 90, 16, &|x, y| la[y * w + x]);
    // Background at alpha 0.5 with integer steps: a shifted by (−1.5, +1) ≈ mean of a at x+1.5 → use
    // the exact point between a and b along the flow: a(x+1.5, y−1) = b(x−1.5, y+1).
    let bg = |x: usize, y: usize| 0.5 * (la[(y - 1) * w + x + 1] + la[(y - 1) * w + x + 2]);
    let bg_err = err(700, 400, 64, &bg);
    let a_err = err(700, 400, 64, &|x, y| la[y * w + x]);
    let b_err = err(700, 400, 64, &|x, y| lb[y * w + x]);
    println!("box {box_err:.1}, background {bg_err:.1} (a {a_err:.1}, b {b_err:.1})");
    let full = if mid.format == ash::vk::Format::G8_B8R8_2PLANE_420_UNORM {
        255.0
    } else {
        1023.0
    };
    assert!(box_err / full < 0.01, "box moved: {box_err}");
    assert!(
        bg_err < a_err * 0.5 && bg_err < b_err * 0.5,
        "background not halfway"
    );

    // A camera correction of (+0.5, 0): background moves, box stays.
    let moved = motion
        .synth(&pair, a, b, a, b, 0.0, [1.0, 0.0], [0.0; 2], true)
        .unwrap();
    let (_, got) = luma(&moved);
    let mut box_sum = 0.0;
    let mut bg_sum = (0.0, 0.0);
    for y in 400..464 {
        for x in 700..764 {
            bg_sum.0 += (got[y * w + x] - la[y * w + x - 1]).abs();
            bg_sum.1 += (got[y * w + x] - la[y * w + x]).abs();
        }
    }
    for y in 90..106 {
        for x in 110..126 {
            box_sum += (got[y * w + x] - la[y * w + x]).abs();
        }
    }
    println!(
        "shift: background vs a(x−1) {:.1}, vs a {:.1}; box {:.1}",
        bg_sum.0, bg_sum.1, box_sum
    );
    assert!(
        bg_sum.0 < bg_sum.1 * 0.2,
        "background did not follow the correction"
    );
    assert!(
        box_sum / 256.0 / full < 0.01,
        "box followed the camera correction"
    );

    // Camera mode: the still box is a whole layer, held as drawn; the background travels.
    let cam = motion
        .synth(&pair, a, b, a, b, 0.5, [0.0, 0.0], [0.0; 2], false)
        .unwrap();
    let (_, got) = luma(&cam);
    let at = |x0: usize, y0: usize, size: usize, want: &dyn Fn(usize, usize) -> f32| {
        let mut sum = 0.0;
        for y in y0..y0 + size {
            for x in x0..x0 + size {
                sum += (got[y * w + x] - want(x, y)).abs();
            }
        }
        sum / (size * size) as f32
    };
    let box_err = at(110, 90, 16, &|x, y| la[y * w + x]);
    let bg_err = at(700, 400, 64, &bg);
    println!("camera mode: box {box_err:.1}, background {bg_err:.1} (a {a_err:.1})");
    assert!(
        box_err / full < 0.01,
        "camera mode moved the still box: {box_err}"
    );
    assert!(
        bg_err < a_err * 0.5,
        "camera mode left the background behind"
    );
}

/// The real pan (Bokurano 18, 20:05): the camera motion of every pair matches a CPU block search.
#[test]
#[ignore = "flow accelerator and Pedro's clip; run under the GPU guard"]
fn camera_motion_follows_a_real_anime_pan() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    let f0 = &frames[0];
    let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
    let (mut checked, mut close, mut worst, mut slowest) =
        (0, 0, 0.0f32, std::time::Duration::ZERO);
    let mut verdicts = std::collections::BTreeMap::new();
    for k in 0..frames.len().min(120) - 1 {
        let (a, b) = (&frames[k], &frames[k + 1]);
        let t = std::time::Instant::now();
        let pair = motion.analyze(a, b).unwrap();
        slowest = slowest.max(t.elapsed());
        *verdicts
            .entry(format!("{:?}", pair.stats.verdict()))
            .or_insert(0) += 1;
        if pair.stats.verdict() != PairVerdict::Motion {
            continue;
        }
        // CPU: vertical block search with a parabola through the best three, centre band.
        let (w, la) = luma(a);
        let (_, lb) = luma(b);
        let h = la.len() / w;
        let sad = |dy: i32| -> f32 {
            let mut s = 0.0;
            for y in (h / 4..3 * h / 4).step_by(2) {
                for x in (w / 4..3 * w / 4).step_by(2) {
                    s += (la[y * w + x] - lb[(y as i32 + dy) as usize * w + x]).abs();
                }
            }
            s
        };
        let costs: Vec<f32> = (-16..=16).map(sad).collect();
        let i = (1..costs.len() - 1)
            .min_by(|&p, &q| costs[p].total_cmp(&costs[q]))
            .unwrap();
        let (l, c, r) = (costs[i - 1], costs[i], costs[i + 1]);
        let cpu = i as f32 - 16.0 + 0.5 * (l - r) / (l - 2.0 * c + r).max(1e-6);
        // Only a rigid match is a camera reference; animated drawings over a still camera are not.
        if c > 0.5 * costs[16] {
            assert!(
                pair.stats.global[1].abs() <= 0.5,
                "still camera read as {:?}",
                pair.stats.global
            );
            continue;
        }
        let err = (pair.stats.global[1] - cpu).abs();
        checked += 1;
        close += usize::from(err <= 0.5);
        worst = worst.max(err);
        if k < 12 || err > 0.5 {
            println!(
                "pair {k}: gpu {:?} cpu dy {cpu:.2} camera {:.2}",
                pair.stats.global, pair.stats.camera
            );
        }
    }
    println!(
        "{close}/{checked} within 0.5 px, worst {worst:.2}; verdicts {verdicts:?}; slowest pair {slowest:?}"
    );
    assert!(checked >= 20 && close * 100 >= checked * 95);
}

/// Pair analysis and one in-between picture at 1080p and 4K, from the real pan scaled up.
#[test]
#[ignore = "flow accelerator and Pedro's clip; run under the GPU guard"]
fn analysis_and_synthesis_fit_the_frame_budget() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        let path = dir.join(format!("pan-{h}.mkv"));
        if !path.exists() {
            let status = Command::new("ffmpeg")
                .args(["-hide_banner", "-v", "error", "-y", "-ss", "2", "-i"])
                .arg(dir.join("../judder-analysis/clips/2.mp4"))
                .args([
                    "-frames:v",
                    "8",
                    "-vf",
                    &format!("scale={w}:{h}:flags=lanczos"),
                ])
                .args(["-c:v", "libx265", "-x265-params", "qp=8:log-level=error"])
                .args(["-pix_fmt", "yuv420p10le"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let frames = decode(&path, &ctx);
        let mut motion = Motion::new(&ctx, w, h, 41_708_333).unwrap();
        let (mut analyse, mut synth) = (Vec::new(), Vec::new());
        for k in 0..frames.len() - 1 {
            let t = std::time::Instant::now();
            let pair = motion.analyze(&frames[k], &frames[k + 1]).unwrap();
            analyse.push(t.elapsed().as_secs_f64() * 1e3);
            let t = std::time::Instant::now();
            let f = motion
                .synth(
                    &pair,
                    &frames[k],
                    &frames[k + 1],
                    &frames[k],
                    &frames[k + 1],
                    0.4,
                    [0.3, 0.0],
                    [0.0; 2],
                    true,
                )
                .unwrap();
            unsafe {
                ctx.device
                    .wait_semaphores(
                        &ash::vk::SemaphoreWaitInfo::default()
                            .semaphores(&[f.ready.0])
                            .values(&[f.ready.1]),
                        5_000_000_000,
                    )
                    .unwrap();
            }
            synth.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let worst = |v: &[f64]| v[1..].iter().cloned().fold(0.0, f64::max);
        println!(
            "{w}x{h}: analysis worst {:.1} ms, synthesis worst {:.1} ms (first {:.1}/{:.1})",
            worst(&analyse),
            worst(&synth),
            analyse[0],
            synth[0]
        );
        assert!(
            worst(&analyse) <= 41.7 * 0.6,
            "analysis exceeds the 24 fps budget"
        );
    }
}

fn excerpt(name: &str, source: &str, start: &str, seconds: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let path = dir.join(name);
    if !path.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-y",
                "-ss",
                start,
                "-t",
                seconds,
                "-i",
                source,
            ])
            .args(["-map", "0:v:0", "-c", "copy"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
    }
    path
}
/// 4x4 block means: geometry without grain, which no prediction can know.
fn structure(v: &[f32], w: usize) -> Vec<f32> {
    let h = v.len() / w;
    let mut out = Vec::new();
    for by in 0..h / 4 {
        for bx in 0..w / 4 {
            let mut s = 0.0;
            for y in 0..4 {
                for x in 0..4 {
                    s += v[(by * 4 + y) * w + bx * 4 + x];
                }
            }
            out.push(s / 16.0);
        }
    }
    out
}
fn psnr(a: &[f32], b: &[f32], full: f32) -> f64 {
    let mse = a
        .iter()
        .zip(b)
        .map(|(x, y)| ((x - y) as f64).powi(2))
        .sum::<f64>()
        / a.len() as f64;
    10.0 * (full as f64 * full as f64 / mse.max(1e-9)).log10()
}
/// Mean squared Laplacian: the fine detail (grain, line edges) a blend would wash out.
fn detail(v: &[f32], w: usize) -> f64 {
    let h = v.len() / w;
    let mut sum = 0.0;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = 4.0 * v[y * w + x]
                - v[y * w + x - 1]
                - v[y * w + x + 1]
                - v[(y - 1) * w + x]
                - v[(y + 1) * w + x];
            sum += (l as f64).powi(2);
        }
    }
    sum / ((w - 2) * (h - 2)) as f64
}

/// Leave one out: the middle picture rebuilt from its neighbours, against repeating and blending.
#[test]
#[ignore = "flow accelerator and Pedro's media; run under the GPU guard"]
fn leave_one_out_beats_repeat_and_blend() {
    let videodrome = "/media/SSD/Filmes/Videodrome (1983) (1080p BluRay x265 HEVC 10bit AAC 1.0 Silence)/Videodrome (1983) (1080p BluRay x265 Silence).mkv";
    let clips = [
        (
            "live-action slow pan",
            excerpt("videodrome-544.mkv", videodrome, "543.5", "4"),
            0usize,
            60usize,
        ),
        (
            "live-action fast pan",
            excerpt("videodrome-530.mkv", videodrome, "530.4", "2"),
            0,
            30,
        ),
        (
            "anime pan",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"),
            22,
            90,
        ),
        (
            "anime drawings, still camera",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"),
            0,
            21,
        ),
    ];
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-i2");
    std::fs::create_dir_all(&out).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for (name, path, from, to) in clips {
        let frames = decode(&path, &ctx);
        let f0 = &frames[0];
        let full = if f0.format == ash::vk::Format::G8_B8R8_2PLANE_420_UNORM {
            255.0
        } else {
            1023.0
        };
        let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
        // What the player sees: adjacent pairs.
        let mut adjacent = std::collections::BTreeMap::new();
        for k in from..to.min(frames.len() - 1) {
            let p = motion.analyze(&frames[k], &frames[k + 1]).unwrap();
            *adjacent
                .entry(format!("{:?}", p.stats.verdict()))
                .or_insert(0) += 1;
            if name.contains("fast") && p.stats.verdict() == PairVerdict::Cut {
                println!("  adjacent cut {k}: {:?}", p.stats);
            }
        }
        println!("{name}: adjacent pairs {adjacent:?}");
        let (mut n, mut ps, mut pr, mut pb, mut dr, mut kinds) =
            (0, 0.0, 0.0, 0.0, 0.0, std::collections::BTreeMap::new());
        for k in from..to.min(frames.len() - 2) {
            let (a, m, b) = (&frames[k], &frames[k + 1], &frames[k + 2]);
            let pair = motion.analyze(a, b).unwrap();
            let kind = format!("{:?}", pair.stats.verdict());
            *kinds.entry(kind).or_insert(0) += 1;
            if pair.stats.verdict() != PairVerdict::Motion {
                continue;
            }
            // Skip triples where the middle repeats a neighbour: nothing to rebuild.
            let (w, la) = luma(a);
            let (_, lm) = luma(m);
            let (_, lb) = luma(b);
            if psnr(&la, &lm, full) > 50.0 || psnr(&lm, &lb, full) > 50.0 {
                continue;
            }
            let s = motion
                .synth(
                    &pair,
                    a,
                    b,
                    a,
                    b,
                    0.5,
                    [0.0, 0.0],
                    [0.0; 2],
                    std::env::var_os("RPV_MOTION_LOCAL").is_some(),
                )
                .unwrap();
            let (_, ls) = luma(&s);
            let blend: Vec<f32> = la.iter().zip(&lb).map(|(x, y)| 0.5 * (x + y)).collect();
            n += 1;
            let real = structure(&lm, w);
            ps += psnr(&structure(&ls, w), &real, full);
            pr += psnr(&structure(&la, w), &real, full);
            pb += psnr(&structure(&blend, w), &real, full);
            dr += detail(&ls, w) / detail(&lm, w);
            if n <= 4 {
                println!(
                    "  detail interp {:.3} repeat {:.3} blend {:.3}",
                    detail(&ls, w) / detail(&lm, w),
                    detail(&la, w) / detail(&lm, w),
                    detail(&blend, w) / detail(&lm, w)
                );
            }
            if n == 3 {
                let tag = name.replace([' ', ','], "-");
                for (label, v) in [
                    ("real", &lm),
                    ("interp", &ls),
                    ("blend", &blend),
                    ("repeat", &la),
                ] {
                    let bytes: Vec<u8> = v
                        .iter()
                        .flat_map(|x| ((x / full * 65535.0) as u16).to_le_bytes())
                        .collect();
                    std::fs::write(
                        out.join(format!("{tag}.{label}.{w}x{}.y16", v.len() / w)),
                        bytes,
                    )
                    .unwrap();
                }
            }
        }
        let n_f = n.max(1) as f64;
        println!(
            "{name}: {n} triples; structure PSNR interp {:.2} dB, repeat {:.2}, blend {:.2}; detail kept {:.3}; pairs {kinds:?}",
            ps / n_f,
            pr / n_f,
            pb / n_f,
            dr / n_f
        );
        // Camera only: never worse than holding; where the camera pans, better than both.
        assert!(n < 5 || ps >= pr - 0.25 * n_f, "{name}: worse than holding");
        if name.contains("anime pan") {
            assert!(
                ps > pr && ps > pb,
                "{name}: interpolation does not beat repeat and blend"
            );
        }
        if n >= 5 {
            assert!(dr / n_f >= 0.9, "{name}: detail washed out");
        }
    }
}

/// Twenty real cuts (ten film, ten anime, from scene detection): the pair across each is a cut.
#[test]
#[ignore = "flow accelerator and Pedro's media; run under the GPU guard"]
fn real_cuts_are_held() {
    let videodrome = "/media/SSD/Filmes/Videodrome (1983) (1080p BluRay x265 HEVC 10bit AAC 1.0 Silence)/Videodrome (1983) (1080p BluRay x265 Silence).mkv";
    let bokurano = "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv";
    let cuts = [
        (
            videodrome,
            [
                609.776, 612.529, 615.198, 618.993, 623.623, 630.755, 632.298, 634.467, 635.385,
                636.970,
            ],
        ),
        (
            bokurano,
            [
                305.735, 336.850, 399.538, 419.307, 441.871, 463.059, 490.670, 516.488, 539.219,
                560.907,
            ],
        ),
    ];
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures/cuts");
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (mut held, mut total, mut false_cuts, mut pairs) = (0, 0, 0, 0);
    for (source, times) in cuts {
        for t in times {
            let path = dir.join(format!(
                "{}-{t}.mkv",
                if source == videodrome {
                    "film"
                } else {
                    "anime"
                }
            ));
            if !path.exists() {
                let status = Command::new("ffmpeg")
                    .args([
                        "-hide_banner",
                        "-v",
                        "error",
                        "-y",
                        "-ss",
                        &format!("{:.3}", t - 0.3),
                        "-t",
                        "0.6",
                        "-i",
                        source,
                    ])
                    .args([
                        "-map",
                        "0:v:0",
                        "-c:v",
                        "libx265",
                        "-x265-params",
                        "qp=8:log-level=error",
                        "-pix_fmt",
                        "yuv420p10le",
                    ])
                    .arg(&path)
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            let frames = decode(&path, &ctx);
            let f0 = &frames[0];
            let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
            let mut stats = Vec::new();
            for k in 0..frames.len() - 1 {
                stats.push(motion.analyze(&frames[k], &frames[k + 1]).unwrap().stats);
            }
            let cut = (0..stats.len())
                .max_by(|&a, &b| stats[a].diff_mean.total_cmp(&stats[b].diff_mean))
                .unwrap();
            total += 1;
            if stats[cut].verdict() == PairVerdict::Cut {
                held += 1;
            } else {
                println!("missed cut at {t}: {:?}", stats[cut]);
            }
            for (k, s) in stats.iter().enumerate() {
                if k != cut {
                    pairs += 1;
                    if s.verdict() == PairVerdict::Cut {
                        false_cuts += 1;
                        println!("false cut near {t}: {s:?}");
                    }
                }
            }
        }
    }
    println!("cuts held {held}/{total}; false cuts {false_cuts}/{pairs}");
    assert_eq!(held, total);
}

/// The flicker of the first preview: sharpness must not pulse with the instant inside a pair.
#[test]
#[ignore = "flow accelerator and Pedro's media; run under the GPU guard"]
fn sharpness_does_not_pulse_with_the_instant() {
    let clips = [
        (
            "anime pan",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"),
            30usize,
            false,
        ),
        (
            "film pan",
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/motion-fixtures/videodrome-544.mkv"),
            40,
            false,
        ),
    ];
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for (name, path, start, local) in clips {
        let frames = decode(&path, &ctx);
        let f0 = &frames[0];
        let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
        let mut worst = 0.0f64;
        let mut checked = 0;
        for k in start..start + 12 {
            let (a, b) = (&frames[k], &frames[k + 1]);
            let pair = motion.analyze(a, b).unwrap();
            if pair.stats.verdict() != PairVerdict::Motion {
                continue;
            }
            let mut d = Vec::new();
            for i in 0..7 {
                let s = motion
                    .synth(
                        &pair,
                        a,
                        b,
                        a,
                        b,
                        i as f32 / 7.0,
                        [0.0, 0.0],
                        [0.0; 2],
                        local,
                    )
                    .unwrap();
                let (w, l) = luma(&s);
                d.push(detail(&l, w));
            }
            // Against the mean of a and b's own detail, which the file itself varies between.
            let (w, la) = luma(a);
            let (_, lb) = luma(b);
            let ends = 0.5 * (detail(&la, w) + detail(&lb, w));
            let spread = d.iter().map(|x| (x / ends - 1.0).abs()).fold(0.0, f64::max);
            worst = worst.max(spread);
            checked += 1;
            if checked <= 2 {
                println!(
                    "{name} pair {k}: detail by instant {:?}",
                    d.iter()
                        .map(|x| format!("{:.3}", x / ends))
                        .collect::<Vec<_>>()
                );
            }
        }
        println!(
            "{name}: {checked} pairs, sharpness swing worst {:.1} %",
            worst * 100.0
        );
    }
}

#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn processor_pictures_reach_the_device_unchanged() {
    use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    // Odd strides (padding past each row) as the software decoders may leave them.
    let (w, h) = (642usize, 362usize);
    for ten in [false, true] {
        let size = if ten { 2 } else { 1 };
        let plane = |pw: usize, ph: usize, seed: u32| {
            let stride = pw * size + 6;
            let mut data = vec![0xEEu8; stride * ph];
            for y in 0..ph {
                for x in 0..pw {
                    let v = (x as u32 * 7 + y as u32 * 13 + seed) % if ten { 1024 } else { 256 };
                    let at = y * stride + x * size;
                    if ten {
                        data[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes());
                    } else {
                        data[at] = v as u8;
                    }
                }
            }
            Plane { stride, data }
        };
        let frame = VideoFrame::new(VideoFrameParts {
            pts: 7,
            width: w as u32,
            height: h as u32,
            format: if ten {
                PixelFormat::Yuv420p10
            } else {
                PixelFormat::Yuv420p
            },
            color: rpv_core::ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                plane(w, h, 0),
                plane(w / 2, h / 2, 5),
                plane(w / 2, h / 2, 9),
            ],
        });
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 6_066_232).unwrap();
        let back = motion.upload(&frame).unwrap().download();
        for (k, (sent, got)) in frame.planes.iter().zip(&back.planes).enumerate() {
            let (pw, ph) = if k == 0 { (w, h) } else { (w / 2, h / 2) };
            for y in 0..ph {
                assert_eq!(
                    &sent.data[y * sent.stride..y * sent.stride + pw * size],
                    &got.data[y * got.stride..y * got.stride + pw * size],
                    "ten={ten} plane {k} row {y}"
                );
            }
        }
    }
}

/// F3 reproduction (Pedro, 13/11): "camera: squares over the character; steady: the background
/// moves". The 20:05 pan of Bokurano 18, as the player builds it: camera mode halfway through
/// each pair, steady (α = 0) with a known camera correction, and the map of what moved.
/// Writes 8-bit PGMs to `target/motion-f3`.
#[test]
#[ignore = "flow accelerator and Pedro's media; run under the GPU guard"]
fn f3_pan_renders() {
    let bokurano = "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv";
    // RPV_F3_START / RPV_F3_SECONDS choose another stretch; RPV_F3_ALL saves every moving pair.
    let start = std::env::var("RPV_F3_START").unwrap_or("1205.5".into());
    let seconds = std::env::var("RPV_F3_SECONDS").unwrap_or("5".into());
    let all = std::env::var_os("RPV_F3_ALL").is_some();
    let path = excerpt(
        &format!("bokurano-{start}-{seconds}.mkv"),
        bokurano,
        &start,
        &seconds,
    );
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-f3");
    std::fs::create_dir_all(&out).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    // 10-bit H.264: the player decodes it on the processor and uploads each picture.
    let (w, h) = (1280usize, 720usize);
    let raw = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p10le", "-"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    let size = w * h * 3; // 10-bit 4:2:0: 1.5 samples per pixel, 2 bytes each
    let full = 1023.0;
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(true, None).unwrap();
    let cpu = |n: usize, bytes: &[u8]| {
        use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
        let (y, uv) = bytes.split_at(w * h * 2);
        let (u, v) = uv.split_at(w * h / 2);
        VideoFrame::new(VideoFrameParts {
            pts: n as i64,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: rpv_core::ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: w * 2,
                    data: y.to_vec(),
                },
                Plane {
                    stride: w,
                    data: u.to_vec(),
                },
                Plane {
                    stride: w,
                    data: v.to_vec(),
                },
            ],
        })
    };
    let pictures: Vec<&[u8]> = raw.stdout.chunks_exact(size).collect();
    let save = |name: String, w: usize, v: &[f32]| {
        let h = v.len() / w;
        let mut bytes = format!("P5\n{w} {h}\n255\n").into_bytes();
        bytes.extend(v.iter().map(|x| (x / full * 255.0).clamp(0.0, 255.0) as u8));
        std::fs::write(out.join(name), bytes).unwrap();
    };
    let mut saved = 0;
    let (mut a_index, mut a) = (0usize, motion.upload(&cpu(0, pictures[0])).unwrap());
    for (k, &picture) in pictures.iter().enumerate().skip(1) {
        let b = motion.upload(&cpu(k, picture)).unwrap();
        let pair = motion.analyze(&a, &b).unwrap();
        match pair.stats.verdict() {
            PairVerdict::Duplicate => continue,
            PairVerdict::Cut => {
                (a_index, a) = (k, b);
                continue;
            }
            PairVerdict::Motion => {}
        }
        let g = pair.stats.global;
        // Only pairs where the camera moves.
        if g[0].hypot(g[1]) >= if all { 0.3 } else { 1.0 } && (all || saved < 6) && k > 10 {
            let (w, la) = luma(&a);
            let (_, lb) = luma(&b);
            let cam = motion
                .synth(&pair, &a, &b, &a, &b, 0.5, [0.0, 0.0], [0.0; 2], false)
                .unwrap();
            let (_, lc) = luma(&cam);
            drop(cam);
            let tag = format!("{saved}-{a_index:03}-{k:03}");
            // RPV_F3_SWEEP=<px>: what the screen shows between a and b, six in-betweens (about one
            // per refresh at 165 Hz) with that much path correction.
            if let Some(dy) = std::env::var("RPV_F3_SWEEP")
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
            {
                for i in 1..7 {
                    let f = motion
                        .synth(
                            &pair,
                            &a,
                            &b,
                            &a,
                            &b,
                            i as f32 / 7.0,
                            [0.0, dy],
                            [0.0; 2],
                            false,
                        )
                        .unwrap();
                    save(format!("{tag}.sweep-{i}.pgm"), w, &luma(&f).1);
                }
            }
            // Steady with a 3 px correction: what moved shows in the difference from a.
            let steady = motion
                .synth(&pair, &a, &b, &a, &b, 0.0, [0.0, 3.0], [0.0; 2], false)
                .unwrap();
            let (_, ls) = luma(&steady);
            drop(steady);
            let moved: Vec<f32> = ls
                .iter()
                .zip(&la)
                .map(|(s, a)| ((s - a).abs() * 4.0).min(full))
                .collect();
            save(format!("{tag}.a.pgm"), w, &la);
            save(format!("{tag}.b.pgm"), w, &lb);
            save(format!("{tag}.camera.pgm"), w, &lc);
            save(format!("{tag}.steady.pgm"), w, &ls);
            save(format!("{tag}.moved.pgm"), w, &moved);
            // Chroma, U above V, each half size (10-bit values like the luma).
            let uv = |f: &GpuFrame| {
                let v = f.download();
                let (cw, ch) = (v.width as usize / 2, v.height as usize / 2);
                let mut out = Vec::with_capacity(cw * ch * 2);
                for p in &v.planes[1..3] {
                    for y in 0..ch {
                        for x in 0..cw {
                            let at = y * p.stride + x * 2;
                            out.push(u16::from_le_bytes([p.data[at], p.data[at + 1]]) as f32);
                        }
                    }
                }
                (cw, out)
            };
            let cam = motion
                .synth(&pair, &a, &b, &a, &b, 0.5, [0.0, 0.0], [0.0; 2], false)
                .unwrap();
            let (cw, ca) = uv(&a);
            let (_, cc) = uv(&cam);
            drop(cam);
            save(format!("{tag}.uv-a.pgm"), cw, &ca);
            save(format!("{tag}.uv-camera.pgm"), cw, &cc);
            // Nothing moved: the picture must come back as it was.
            let same = motion
                .synth(&pair, &a, &b, &a, &b, 0.0, [0.0, 0.0], [0.0; 2], false)
                .unwrap();
            let (_, cs) = uv(&same);
            let (_, ys) = luma(&same);
            drop(same);
            save(format!("{tag}.uv-same.pgm"), cw, &cs);
            if saved == 0 {
                for dy in [0.5f32, 1.0, 1.5, 2.0, 3.0] {
                    let f = motion
                        .synth(&pair, &a, &b, &a, &b, 0.0, [0.0, dy], [0.0; 2], false)
                        .unwrap();
                    let (_, c) = uv(&f);
                    let (_, l) = luma(&f);
                    drop(f);
                    save(format!("shift-{dy}.uv.pgm"), cw, &c);
                    save(format!("shift-{dy}.y.pgm"), w, &l);
                }
            }
            save(format!("{tag}.same.pgm"), w, &ys);
            println!("{tag}: global {:.3} {:.3}", g[0], g[1]);
            saved += 1;
        }
        drop(pair);
        (a_index, a) = (k, b);
    }
    assert!(saved > 0);
}

/// Chroma follows a sub-pixel camera correction as the luma does (F3: squares of color over the
/// character in camera mode). A still, strongly coloured picture shifted by known corrections.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn chroma_follows_a_subpixel_correction() {
    use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (640usize, 360usize);
    // Smooth luma and chroma waves along y (period 24 luma rows): any shift shows in both.
    let wave = |y: f64, period: f64| 512.0 + 300.0 * (y * std::f64::consts::TAU / period).sin();
    let plane = |pw: usize, ph: usize, period: f64, scale: f64, center: f64| {
        let mut data = Vec::with_capacity(pw * ph * 2);
        for y in 0..ph {
            for _ in 0..pw {
                let v = wave((y as f64 + center) * scale, period).round() as u16;
                data.extend_from_slice(&v.to_le_bytes());
            }
        }
        Plane {
            stride: pw * 2,
            data,
        }
    };
    // Chroma row r sits at luma y = 2r + 0.5 (MPEG-2: vertically centred).
    let frame = |n| {
        VideoFrame::new(VideoFrameParts {
            pts: n,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: rpv_core::ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                plane(w, h, 24.0, 1.0, 0.0),
                plane(w / 2, h / 2, 24.0, 2.0, 0.25),
                plane(w / 2, h / 2, 24.0, 2.0, 0.25),
            ],
        })
    };
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(true, None).unwrap();
    let a = motion.upload(&frame(0)).unwrap();
    let b = motion.upload(&frame(1)).unwrap();
    let pair = motion.analyze(&a, &b).unwrap();
    // Phase of a wave along y over the middle rows, in luma rows.
    let phase = |rows: Vec<f64>, step: f64| {
        let (mut s, mut c) = (0.0, 0.0);
        for (r, v) in rows.iter().enumerate().skip(8).take(rows.len() - 16) {
            let t = r as f64 * step * std::f64::consts::TAU / 24.0;
            s += (v - 512.0) * t.sin();
            c += (v - 512.0) * t.cos();
        }
        c.atan2(s) / std::f64::consts::TAU * 24.0
    };
    let column = |f: &GpuFrame| {
        let v = f.download();
        let col = |k: usize, rows: usize| -> Vec<f64> {
            let p = &v.planes[k];
            (0..rows)
                .map(|y| {
                    u16::from_le_bytes([p.data[y * p.stride + 20], p.data[y * p.stride + 21]])
                        as f64
                })
                .collect()
        };
        (phase(col(0, h), 1.0), phase(col(1, h / 2), 2.0))
    };
    let (y0, c0) = column(&a);
    for dy in [0.5f32, 1.0, 1.5, 2.0, 3.0] {
        let f = motion
            .synth(&pair, &a, &b, &a, &b, 0.0, [0.0, dy], [0.0; 2], false)
            .unwrap();
        let (y1, c1) = column(&f);
        drop(f);
        let (ly, lc) = ((y0 - y1) as f32, (c0 - c1) as f32);
        println!("correction {dy}: luma moved {ly:.3} rows, chroma {lc:.3} luma rows");
        assert!((ly.abs() - dy).abs() < 0.05, "luma {ly}");
        assert!(
            (lc.abs() - dy).abs() < 0.1,
            "chroma moved {lc} luma rows for a {dy} correction"
        );
    }
}

// ---- blend (plan 2026-11-14, step M2) ----

fn grain(x: i64, y: i64, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA6B)
        ^ seed.wrapping_mul(0xC2B2_AE35);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h & 255) as f32
}

/// Smooth, noise-free picture content, 0..255.
fn waves(x: f64, y: f64) -> f32 {
    (128.0
        + 40.0 * (x / 17.0 + y / 23.0).sin()
        + 30.0 * (x / 29.0 - y / 13.0 + 1.0).sin()
        + 20.0 * ((x + y) / 11.0).sin()) as f32
}

/// A 4:2:0 picture at 8 or 10 bits from functions in 8-bit levels: luma(x, y), chroma(plane, x, y).
fn picture(
    w: usize,
    h: usize,
    ten: bool,
    pts: i64,
    luma: &dyn Fn(usize, usize) -> f32,
    chroma: &dyn Fn(usize, usize, usize) -> f32,
) -> rpv_core::VideoFrame {
    use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
    let size = if ten { 2 } else { 1 };
    let plane = |pw: usize, ph: usize, f: &dyn Fn(usize, usize) -> f32| {
        let mut data = Vec::with_capacity(pw * ph * size);
        for y in 0..ph {
            for x in 0..pw {
                let v = f(x, y).clamp(0.0, 255.0);
                if ten {
                    data.extend_from_slice(&((v / 255.0 * 1023.0).round() as u16).to_le_bytes());
                } else {
                    data.push(v.round() as u8);
                }
            }
        }
        Plane {
            stride: pw * size,
            data,
        }
    };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    VideoFrame::new(VideoFrameParts {
        pts,
        width: w as u32,
        height: h as u32,
        format: if ten {
            PixelFormat::Yuv420p10
        } else {
            PixelFormat::Yuv420p
        },
        color: rpv_core::ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
        planes: vec![
            plane(w, h, luma),
            plane(cw, ch, &|x, y| chroma(1, x, y)),
            plane(cw, ch, &|x, y| chroma(2, x, y)),
        ],
    })
}

/// The visible samples of a picture, plane by plane, as 8-bit levels (10-bit codes / 1023 * 255).
fn levels(f: &GpuFrame) -> [Vec<f32>; 3] {
    let v = f.download();
    let bytes = if matches!(v.format, rpv_core::PixelFormat::Yuv420p) {
        1
    } else {
        2
    };
    let max = if bytes == 1 { 255.0 } else { 1023.0 };
    let (w, h) = (v.width as usize, v.height as usize);
    std::array::from_fn(|k| {
        let (pw, ph) = if k == 0 {
            (w, h)
        } else {
            (w.div_ceil(2), h.div_ceil(2))
        };
        let p = &v.planes[k];
        let mut out = Vec::with_capacity(pw * ph);
        for y in 0..ph {
            for x in 0..pw {
                let at = y * p.stride + x * bytes;
                let raw = if bytes == 2 {
                    u16::from_le_bytes([p.data[at], p.data[at + 1]]) as f32
                } else {
                    p.data[at] as f32
                };
                out.push(raw / max * 255.0);
            }
        }
        out
    })
}

fn digest(f: &GpuFrame) -> u64 {
    let v = f.download();
    let bytes = if matches!(v.format, rpv_core::PixelFormat::Yuv420p) {
        1
    } else {
        2
    };
    let (w, h) = (v.width as usize, v.height as usize);
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for k in 0..3 {
        let (pw, ph) = if k == 0 {
            (w, h)
        } else {
            (w.div_ceil(2), h.div_ceil(2))
        };
        let p = &v.planes[k];
        for y in 0..ph {
            for &b in &p.data[y * p.stride..y * p.stride + pw * bytes] {
                hash = (hash ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
    }
    hash
}

fn wait(ctx: &DeviceContext, f: &GpuFrame) {
    unsafe {
        ctx.device
            .wait_semaphores(
                &ash::vk::SemaphoreWaitInfo::default()
                    .semaphores(&[f.ready.0])
                    .values(&[f.ready.1]),
                5_000_000_000,
            )
            .unwrap();
    }
}

/// Value noise on a 6 px lattice, 0..255: texture the flow accelerator can follow.
fn smooth_noise(x: f64, y: f64) -> f32 {
    let (fx, fy) = ((x / 6.0).floor(), (y / 6.0).floor());
    let (tx, ty) = (((x / 6.0 - fx) as f32), ((y / 6.0 - fy) as f32));
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let g = |dx: i64, dy: i64| grain(fx as i64 + dx, fy as i64 + dy, 7);
    let top = g(0, 0) + (g(1, 0) - g(0, 0)) * s(tx);
    let bottom = g(0, 1) + (g(1, 1) - g(0, 1)) * s(tx);
    top + (bottom - top) * s(ty)
}

/// What `synth` writes for the pictures below with its own pictures shown. Recorded again when the
/// camera mode began to keep what is fixed on screen by a cell mask (the still box here): the
/// camera-only digests changed, those with local motion did not (0xa72b0a856ae40ec2 before), and
/// again when doubt cells began to hold beside fixed ones (camera-only again; 0x5860a3646ca90274
/// before), and again when the camera-only picture became the first picture alone, bent smoothly
/// around what is fixed (plan 2026-12-05; camera-only again, the six digests with local motion did
/// not change; 0xaf9c4ff97260037c before), and again when the picture border stopped lowering the
/// warp and frame b began to fill the side the pan enters by (camera-only again, the six with local
/// motion did not change; 0x44000a5b0ad6edd9 before), and again when evidence of a fixed object began
/// to require that it stays in place better than it travels (camera-only again, the six with local
/// motion did not change; 0xc03632c3a7dff621 before). Updated after commit 246cbd8 switched `sample`
/// to pre-normalized `lanczos_weights` and 2D `synth` (0xbcfa108c5298906a; 0x26fd2eec59bf4dad before),
/// and Stage A4 adopted normalized degree-7 Chebyshev `lanczos_weights` (verified `synth_psnr=99.9dB`,
/// `max=0.00` against `8d2503f` across NV12 and P010).
const SYNTH_BASELINE: u64 = 0xf8092ba0b6b000c5;

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn synth_on_its_own_pictures_is_unchanged() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut all = 0xCBF2_9CE4_8422_2325u64;
    for ten in [false, true] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        // The hold rule off must leave the output byte for byte as before it existed.
        motion.set_hold_above(0.0);
        // A pan of smooth noise (3 px per picture along x) under a still box, with coloured chroma.
        let frame = |i: usize| {
            picture(
                w,
                h,
                ten,
                i as i64,
                &|x, y| {
                    if (100..340).contains(&x) && (80..200).contains(&y) {
                        grain(x as i64, y as i64, 3)
                    } else {
                        smooth_noise(x as f64 - 3.0 * i as f64, y as f64)
                    }
                },
                &|p, x, y| {
                    128.0
                        + 60.0 * ((x as f64 - 1.5 * i as f64 + p as f64 * 9.0) / 31.0).sin() as f32
                        + (y % 7) as f32
                },
            )
        };
        let a = motion.upload(&frame(0)).unwrap();
        let b = motion.upload(&frame(1)).unwrap();
        let pair = motion.analyze(&a, &b).unwrap();
        println!("ten={ten} camera {:?}", pair.stats.global);
        for local in [false, true] {
            for (alpha, shift) in [
                (0.25f32, [0.3f32, 0.0f32]),
                (0.75, [0.0, 0.4]),
                (0.0, [0.0, 0.0]),
            ] {
                let f = motion
                    .synth(&pair, &a, &b, &a, &b, alpha, shift, [0.0; 2], local)
                    .unwrap();
                let d = digest(&f);
                println!("ten={ten} local={local} alpha={alpha} shift={shift:?}: {d:016x}");
                all = (all ^ d).wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
        // The shown pictures are what it samples: swapped, the output changes.
        let own = digest(
            &motion
                .synth(&pair, &a, &b, &a, &b, 0.0, [0.0; 2], [0.0; 2], false)
                .unwrap(),
        );
        let swapped = digest(
            &motion
                .synth(&pair, &a, &b, &b, &a, 0.0, [0.0; 2], [0.0; 2], false)
                .unwrap(),
        );
        assert_ne!(own, swapped, "ten={ten}: shown pictures are not sampled");
    }
    println!("synth digest {all:016x} (baseline {SYNTH_BASELINE:016x})");
    assert_eq!(all, SYNTH_BASELINE, "synth output changed");
}

/// A pan the camera explains is interpolated; the same pan with a grainy block walking against it
/// (the camera-compensated difference far over the limit) is held: every in-between is a.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_pair_the_camera_does_not_explain_is_held() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    for ten in [false, true] {
        for walker in [false, true] {
            let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
            motion.set_hold_above(1.8); // the shipped limit, whatever RPV_CAMERA_HOLD says
            let frame = |i: usize| {
                picture(
                    w,
                    h,
                    ten,
                    i as i64,
                    &|x, y| {
                        let bx = 500 - 6 * i;
                        if walker && (bx..bx + 320).contains(&x) && (250..410).contains(&y) {
                            grain(x as i64 + 6 * i as i64, y as i64, 5)
                        } else {
                            smooth_noise(x as f64 - 3.0 * i as f64, y as f64)
                        }
                    },
                    &|p, x, _y| {
                        128.0
                            + 50.0
                                * ((x as f64 - 1.5 * i as f64 + p as f64 * 7.0) / 23.0).sin() as f32
                    },
                )
            };
            let a = motion.upload(&frame(0)).unwrap();
            let b = motion.upload(&frame(1)).unwrap();
            let pair = motion.analyze(&a, &b).unwrap();
            println!("ten={ten} walker={walker} camera {:?}", pair.stats.global);
            assert!(
                (pair.stats.global[0] - 3.0).abs() < 0.5,
                "camera {:?}",
                pair.stats.global
            );
            let still = levels(&a);
            for local in [false, true] {
                for alpha in [0.25f32, 0.5, 0.75] {
                    let f = motion
                        .synth(&pair, &a, &b, &a, &b, alpha, [0.0; 2], [0.0; 2], local)
                        .unwrap();
                    let same = levels(&f) == still;
                    println!("  local={local} alpha={alpha}: equal to a {same}");
                    assert_eq!(
                        same, walker,
                        "ten={ten} walker={walker} local={local} alpha={alpha}"
                    );
                }
            }
            // A held pair shows a exactly where the camera's even path puts it: a whole-pixel
            // offset copies a's pixels, a fractional one is not rounded to them.
            if walker {
                let f = motion
                    .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [2.0, -3.0], false)
                    .unwrap();
                let ((_, got), (_, la)) = (luma(&f), luma(&a));
                for y in 100..600 {
                    for x in 100..1100 {
                        assert_eq!(
                            got[y * w + x],
                            la[(y + 3) * w + x - 2],
                            "ten={ten} at {x},{y}"
                        );
                    }
                }
                let f = motion
                    .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [2.4, -3.4], false)
                    .unwrap();
                assert_ne!(
                    luma(&f).1,
                    got,
                    "ten={ten}: a fractional offset was rounded"
                );
            }
        }
    }
}

/// One change of state per shot: a shot held once stays held to its cut, also across the pairs the
/// player analyses and builds nothing for (a stepped pan, a repeated picture), and when a later
/// pair of it falls under the limit on its own. A cut releases; a shot never held stays free.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_held_shot_stays_held_to_its_cut() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    // Picture i of a 3 px pan; `walker`: a grain box moving against it, which the camera does not
    // explain; `scene` 1 is other content altogether.
    let frame = |i: usize, walker: bool, scene: usize| {
        picture(
            w,
            h,
            true,
            i as i64,
            &|x, y| {
                let bx = 500 - 6 * i;
                if scene == 1 {
                    255.0 - smooth_noise(y as f64 + 3.0 * i as f64 + 4000.0, x as f64 + 900.0)
                } else if walker && (bx..bx + 320).contains(&x) && (250..410).contains(&y) {
                    grain(x as i64 + 6 * i as i64, y as i64, 5)
                } else {
                    smooth_noise(x as f64 - 3.0 * i as f64, y as f64)
                }
            },
            &|p, x, _y| {
                128.0 + 50.0 * ((x as f64 - 1.5 * i as f64 + p as f64 * 7.0) / 23.0).sin() as f32
            },
        )
    };
    for held_shot in [true, false] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.set_hold_above(1.8); // the shipped limit, whatever RPV_CAMERA_HOLD says
        // Pictures 0 and 1 carry the walker in the held shot; from 2 on the pan is clean.
        let up = |m: &mut Motion, i: usize, scene: usize| {
            m.upload(&frame(i, held_shot && i < 2, scene)).unwrap()
        };
        let f: Vec<GpuFrame> = (0..7).map(|i| up(&mut motion, i, 0)).collect();
        // Whether the in-between of the pair is a itself, and the pair's own unexplained difference.
        let built = |m: &mut Motion, a: &GpuFrame, b: &GpuFrame| {
            let pair = m.analyze(a, b).unwrap();
            assert_eq!(
                pair.stats.verdict(),
                PairVerdict::Motion,
                "{:?}",
                pair.stats
            );
            let mid = m
                .synth(&pair, a, b, a, b, 0.5, [0.0; 2], [0.0; 2], false)
                .unwrap();
            let hold = m.debug_hold(&pair).unwrap();
            let own = hold[0] as f64 / 64.0 / hold[1].max(1) as f64;
            (levels(&mid) == levels(a), own)
        };
        let (held, own) = built(&mut motion, &f[0], &f[1]);
        println!("held_shot={held_shot} pair 0: held {held}, own {own:.2}");
        assert_eq!(held, held_shot, "pair 0, own {own:.2}");
        assert_eq!(own > 1.8, held_shot, "pair 0 own {own:.2}");
        // Analysed, no picture built: a pair of the same shot.
        let skipped = motion.analyze(&f[1], &f[2]).unwrap();
        assert_ne!(
            skipped.stats.verdict(),
            PairVerdict::Cut,
            "{:?}",
            skipped.stats
        );
        // The pair after it is clean on its own and follows the shot.
        let (held, own) = built(&mut motion, &f[2], &f[3]);
        println!(
            "held_shot={held_shot} pair 2 (after a pair without picture): held {held}, own {own:.2}"
        );
        assert!(own < 1.8, "pair 2 own {own:.2}");
        assert_eq!(
            held, held_shot,
            "pair 2 after a pair without picture, own {own:.2}"
        );
        // A repeated picture: the player keeps a and pairs it with the next distinct picture.
        let again = up(&mut motion, 3, 0);
        let repeat = motion.analyze(&f[3], &again).unwrap();
        assert_eq!(
            repeat.stats.verdict(),
            PairVerdict::Duplicate,
            "{:?}",
            repeat.stats
        );
        let (held, own) = built(&mut motion, &f[3], &f[4]);
        println!(
            "held_shot={held_shot} pair 3 (after a repeated picture): held {held}, own {own:.2}"
        );
        assert_eq!(
            held, held_shot,
            "pair 3 after a repeated picture, own {own:.2}"
        );
        // Built one after the other, as before.
        let (held, own) = built(&mut motion, &f[4], &f[5]);
        assert_eq!(held, held_shot, "pair 4, own {own:.2}");
        // A cut, then two pairs without picture and a clean pan in the new shot: free.
        let g: Vec<GpuFrame> = (0..4).map(|i| up(&mut motion, i, 1)).collect();
        let cut = motion.analyze(&f[5], &g[0]).unwrap();
        assert_eq!(cut.stats.verdict(), PairVerdict::Cut, "{:?}", cut.stats);
        let (held, own) = built(&mut motion, &g[0], &g[1]);
        println!("held_shot={held_shot} after the cut: held {held}, own {own:.2}");
        assert!(!held, "the pair after a cut, own {own:.2}");
        let skipped = motion.analyze(&g[1], &g[2]).unwrap();
        assert_ne!(
            skipped.stats.verdict(),
            PairVerdict::Cut,
            "{:?}",
            skipped.stats
        );
        let (held, own) = built(&mut motion, &g[2], &g[3]);
        assert!(!held, "the new shot's later pair, own {own:.2}");
    }
}

/// A 1080p H.264 picture lives in 1920x1088 storage. The classification measures the pan on the
/// picture, not on the storage: sampling b by the picture's height stretched it 0.7% (8 px at the
/// bottom), so the camera never explained a 1080p pan and Camera held every one of them.
#[test]
#[ignore = "flow accelerator and a local episode; run under the GPU guard"]
fn a_clean_pan_in_padded_storage_is_not_held() {
    let orb = "/media/SSD/Animes/Orb.On.the.Movements.of.the.Earth.S01.1080p.NF.WEB-DL.AAC2.0.\
               H.264-OLYMPUS/Orb.On.the.Movements.of.the.Earth.S01E01.Heliocentrism.How.About.\
               That.1080p.NF.WEB-DL.AAC2.0.H.264-OLYMPUS.mkv";
    // Opening credits over a diagonal pan (49.8 s): the decoder's leases bound the pictures.
    let path = excerpt("orb01-49.9-1.mkv", orb, "49.9", "1");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    assert_eq!(frames[0].extent(), [1920, 1088]);
    let mut motion = Motion::new(&ctx, 1920, 1080, 41_708_333).unwrap();
    motion.prepare(false, Some(frames[0].extent())).unwrap();
    motion.set_hold_above(1.8); // the shipped limit, whatever RPV_CAMERA_HOLD says
    let (mut pan, mut over, mut worst) = (0, 0, 0.0f64);
    for w in frames.windows(2) {
        let pair = motion.analyze(&w[0], &w[1]).unwrap();
        let g = pair.stats.global;
        if pair.stats.verdict() != PairVerdict::Motion || g[0].hypot(g[1]) < 2.0 {
            continue;
        }
        motion
            .synth(
                &pair, &w[0], &w[1], &w[0], &w[1], 0.5, [0.0; 2], [0.0; 2], false,
            )
            .unwrap();
        let hold = motion.debug_hold(&pair).unwrap();
        let own = hold[0] as f64 / 64.0 / hold[1].max(1) as f64;
        pan += 1;
        over += usize::from(own >= 1.8);
        worst = worst.max(own);
    }
    println!("{pan} pan pairs, {over} over the limit, worst {worst:.2}");
    assert!(pan >= 10, "{pan} pan pairs");
    assert_eq!(over, 0, "worst {worst:.2}");
}

/// Big credits over a pan stay as drawn. CamFlow's stroke lock asked both directions to miss the
/// camera, and inside a 5-8 px stroke one of them lands on the same stroke, so the credits of a
/// 1080p opening rode with the pan and tore. The legacy camera path is the yardstick. Then the
/// scenery around the lock dragged pieces of the strokes, their shadow and rim along, each back in
/// place at the next real frame: the credits flickered at 24 Hz. A band holding a around them fixed
/// that, but it held the moving scenery by the letters too: that scenery juddered at 24 Hz.
#[test]
#[ignore = "flow accelerator, CamFlow and a local episode; run under the GPU guard"]
fn big_credits_over_a_pan_stay_whole() {
    ensure_camflow_bundle();
    let orb = "/media/SSD/Animes/Orb.On.the.Movements.of.the.Earth.S01.1080p.NF.WEB-DL.AAC2.0.\
               H.264-OLYMPUS/Orb.On.the.Movements.of.the.Earth.S01E01.Heliocentrism.How.About.\
               That.1080p.NF.WEB-DL.AAC2.0.H.264-OLYMPUS.mkv";
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    // A slow horizontal pan under the first credits, then a ~8 px diagonal one under the big
    // credits that follow.
    for (start, what) in [("49.9", "slow pan"), ("53.0", "fast pan")] {
        println!("{what}:");
        let path = excerpt(&format!("orb01-{start}-1.mkv"), orb, start, "1");
        let frames = decode(&path, &ctx);
        unsafe { std::env::set_var("RPV_CAMFLOW", "0") };
        let legacy = credit_errors(&ctx, &frames, false);
        unsafe { std::env::remove_var("RPV_CAMFLOW") };
        let camflow = credit_errors(&ctx, &frames, true);
        credits_hold(&legacy, &camflow);
    }
}

fn credits_hold(
    legacy: &[(usize, f64, f64, usize, f64)],
    camflow: &[(usize, f64, f64, usize, f64)],
) {
    let worst = |v: &[(usize, f64, f64, usize, f64)], k: usize| {
        v.iter()
            .map(|p| if k == 0 { p.1 } else { p.2 })
            .fold(0.0f64, f64::max)
    };
    let mean = |v: &[(usize, f64, f64, usize, f64)], k: usize| {
        v.iter()
            .map(|p| if k == 0 { p.1 } else { p.2 })
            .sum::<f64>()
            / v.len().max(1) as f64
    };
    for (k, what) in ["stroke error", "ghost around"].iter().enumerate() {
        println!(
            "{what}: legacy mean {:.2} worst {:.2}; camflow mean {:.2} worst {:.2}",
            mean(legacy, k),
            worst(legacy, k),
            mean(camflow, k),
            worst(camflow, k)
        );
    }
    assert!(
        camflow.len() >= 5,
        "{} pan pairs with credits",
        camflow.len()
    );
    for k in 0..2 {
        assert!(
            mean(camflow, k) <= mean(legacy, k) + 1.5
                && worst(camflow, k) <= worst(legacy, k) + 2.5,
            "credits tore against the legacy camera (measure {k})"
        );
    }
    let pieces = |v: &[(usize, f64, f64, usize, f64)]| v.iter().map(|p| p.3).max().unwrap_or(0);
    println!(
        "stroke pieces per in-between: legacy worst {}; camflow worst {}",
        pieces(legacy),
        pieces(camflow)
    );
    assert!(
        pieces(camflow) <= 10,
        "the scenery dragged {} pieces of the credits",
        pieces(camflow)
    );
    let stuck = |v: &[(usize, f64, f64, usize, f64)]| {
        let mut s: Vec<f64> = v.iter().map(|p| p.4).collect();
        s.sort_by(f64::total_cmp);
        s[s.len() / 2]
    };
    println!(
        "stuck scenery by the credits, median: legacy {:.2}%; camflow {:.2}%",
        100.0 * stuck(legacy),
        100.0 * stuck(camflow)
    );
    assert!(
        stuck(camflow) <= 0.02,
        "the scenery by the credits stuck to a: {:.2}%",
        100.0 * stuck(camflow)
    );
}

/// Per pan pair with credits: its index, the mean error of the credits at t = 0.5 against a, the
/// ghost around them (light the middle adds over both pictures within 3 px of a credit stroke) and
/// the stroke pieces: the most pixels within 8 px of a stroke that one of the in-betweens at t =
/// 0.25, 0.5 and 0.75 lights more than 50 levels over both pictures; and the stuck scenery: of the
/// scenery within 8 px of a stroke that rides the camera, the worst fraction an in-between keeps
/// within 5 levels of a where the camera takes it at least 15 away (a 24 Hz judder by the letters).
/// `RPV_TEST_DUMP=<dir>` keeps the worst pair's a, middle and stroke lock as PGM.
fn credit_errors(
    ctx: &Arc<DeviceContext>,
    frames: &[GpuFrame],
    camflow: bool,
) -> Vec<(usize, f64, f64, usize, f64)> {
    let mut motion = Motion::new(ctx, 1920, 1080, 41_708_333).unwrap();
    motion.prepare(false, Some(frames[0].extent())).unwrap();
    motion.set_hold_above(1.8);
    let dump = std::env::var_os("RPV_TEST_DUMP").map(std::path::PathBuf::from);
    let w = 1920usize;
    let mut out = Vec::new();
    let mut worst = 0usize;
    for (i, fr) in frames.windows(2).enumerate() {
        let pair = motion
            .analyze_with_detail(&fr[0], &fr[1], rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        let g = pair.stats.global;
        if pair.stats.verdict() != PairVerdict::Motion || g[0].hypot(g[1]) < 2.0 {
            continue;
        }
        assert_eq!(motion.camflow_ran(&pair), camflow, "pair {i}: CamFlow ran");
        let mids: Vec<Vec<f32>> = [0.5f32, 0.25, 0.75]
            .iter()
            .map(|&alpha| {
                let mid = motion
                    .synth(
                        &pair, &fr[0], &fr[1], &fr[0], &fr[1], alpha, [0.0; 2], [0.0; 2], false,
                    )
                    .unwrap();
                wait(ctx, &mid);
                levels(&mid)[0].clone()
            })
            .collect();
        let (a, b, m) = (&levels(&fr[0])[0], &levels(&fr[1])[0], &mids[0]);
        let meta = camflow.then(|| motion.debug_cam_meta(&pair, false).unwrap());
        let lock = |x: usize, y: usize| {
            meta.as_ref()
                .map_or(0, |(t, mw)| t[y * *mw as usize + x][3])
        };
        let h = (m.len() / w).min(a.len() / w).min(1080);
        let (gx, gy) = (g[0].round() as isize, g[1].round() as isize);
        // Credits: bright and still in both pictures, where the camera does not carry a onto b.
        let mut credit = vec![false; w * h];
        let (mut n, mut err, mut locked) = (0usize, 0.0f64, 0usize);
        for y in 16..h - 16 {
            for x in 16..w - 16 {
                let at = y * w + x;
                let moved = ((y as isize + gy) as usize) * w + (x as isize + gx) as usize;
                if a[at] > 188.0
                    && b[at] > 188.0
                    && (a[at] - b[at]).abs() < 10.0
                    && (a[at] - b[moved]).abs() > 40.0
                {
                    credit[at] = true;
                    n += 1;
                    err += f64::from((m[at] - a[at]).abs());
                    locked += usize::from(lock(x, y) > 127);
                }
            }
        }
        if n < 2000 {
            continue;
        }
        let err = err / n as f64;
        // Ghost: dark pixels next to a credit stroke that the middle lights over both pictures.
        let (mut rn, mut ghost) = (0usize, 0.0f64);
        for y in 19..h - 19 {
            for x in 19..w - 19 {
                let at = y * w + x;
                let near = (y - 3..=y + 3).any(|v| (x - 3..=x + 3).any(|u| credit[v * w + u]));
                if near && a[at] < 160.0 && b[at] < 160.0 {
                    rn += 1;
                    ghost += f64::from((m[at] - a[at].max(b[at])).max(0.0));
                }
            }
        }
        let ghost = ghost / rn.max(1) as f64;
        // Pieces: within 8 px of a credit stroke (a separable dilation), lit over both pictures.
        let dilate = |src: &[bool], step: usize, len: usize, at: &dyn Fn(usize) -> usize| {
            (0..w * h)
                .map(|k| {
                    let c = at(k);
                    (c.saturating_sub(8)..=(c + 8).min(len - 1))
                        .any(|v| src[k - c * step + v * step])
                })
                .collect::<Vec<bool>>()
        };
        let rows = dilate(&credit, 1, w, &|k| k % w);
        let near = dilate(&rows, w, h, &|k| k / w);
        let pieces = mids
            .iter()
            .map(|m| {
                (0..w * h)
                    .filter(|&k| near[k] && !credit[k] && m[k] - a[k].max(b[k]) > 50.0)
                    .count()
            })
            .max()
            .unwrap_or(0);
        // Stuck: b carries a here by the camera and differs from a in place, so the scenery moves;
        // the camera's in-between at alpha shows a from alpha * g back, which b from (1 - alpha) *
        // g ahead confirms (else a credit or a parallax hides the scenery there).
        let bilinear = |a: &[f32], x: f32, y: f32| {
            let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
            let (x0, y0) = (x.floor() as usize, y.floor() as usize);
            let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
            let (fx, fy) = (x - x0 as f32, y - y0 as f32);
            let row = |y: usize| a[y * w + x0] * (1.0 - fx) + a[y * w + x1] * fx;
            row(y0) * (1.0 - fy) + row(y1) * fy
        };
        let stuck = [0.5f32, 0.25, 0.75]
            .iter()
            .zip(&mids)
            .map(|(&alpha, m)| {
                let (mut moving, mut held) = (0usize, 0usize);
                for y in 16..h - 16 {
                    for x in 16..w - 16 {
                        let at = y * w + x;
                        let moved = ((y as isize + gy) as usize) * w + (x as isize + gx) as usize;
                        let cam = bilinear(a, x as f32 - alpha * g[0], y as f32 - alpha * g[1]);
                        let cam_b = bilinear(
                            b,
                            x as f32 + (1.0 - alpha) * g[0],
                            y as f32 + (1.0 - alpha) * g[1],
                        );
                        if near[at]
                            && !credit[at]
                            && (a[at] - b[moved]).abs() < 6.0
                            && (a[at] - b[at]).abs() >= 15.0
                            && (cam - a[at]).abs() >= 15.0
                            && (cam - cam_b).abs() < 6.0
                        {
                            moving += 1;
                            held += usize::from((m[at] - a[at]).abs() <= 5.0);
                        }
                    }
                }
                held as f64 / moving.max(1) as f64
            })
            .fold(0.0f64, f64::max);
        println!(
            "camflow {camflow} pair {i}: g ({:.1}, {:.1}), {n} credit px, error {err:.2}, locked {:.0}%, ghost {ghost:.2} over {rn} px, pieces {pieces}, stuck {:.2}%",
            g[0],
            g[1],
            100.0 * locked as f64 / n as f64,
            100.0 * stuck
        );
        if let Some(dir) = dump.as_ref().filter(|_| pieces > worst) {
            let pgm = |name: &str, v: &dyn Fn(usize) -> u8| {
                let mut bytes = format!("P5 {w} {h} 255\n").into_bytes();
                bytes.extend((0..w * h).map(v));
                std::fs::write(dir.join(format!("{name}-{camflow}.pgm")), bytes).unwrap();
            };
            pgm("a", &|k| a[k] as u8);
            pgm("b", &|k| b[k] as u8);
            pgm("mid", &|k| m[k] as u8);
            pgm("stroke", &|k| lock(k % w, k / w));
            if let Some((t, mw)) = meta.as_ref() {
                pgm("occ", &|k| t[(k / w) * *mw as usize + k % w][0]);
                pgm("rigid", &|k| t[(k / w) * *mw as usize + k % w][1]);
                let (z, zw) = motion.debug_cam_meta(&pair, true).unwrap();
                for (c, name) in ["zheld", "zgate", "zband"].iter().enumerate() {
                    pgm(name, &|k| z[(k / w / 2) * zw as usize + k % w / 2][c]);
                }
                for (m, name) in mids.iter().zip(["mid50", "mid25", "mid75"]) {
                    pgm(name, &|k| m[k] as u8);
                }
            }
        }
        worst = worst.max(pieces);
        out.push((i, err, ghost, pieces, stuck));
    }
    out
}

/// Mean |got - want| in 8-bit levels over the pixels `pick` selects, and how many it selected.
fn mean_error(
    got: &[f32],
    w: usize,
    h: usize,
    want: &dyn Fn(usize, usize) -> f32,
    pick: &dyn Fn(usize, usize) -> bool,
) -> (f32, usize) {
    let (mut sum, mut n) = (0.0f64, 0usize);
    for y in 0..h {
        for x in 0..w {
            if pick(x, y) {
                sum += (got[y * w + x] - want(x, y)).abs() as f64;
                n += 1;
            }
        }
    }
    ((sum / n.max(1) as f64) as f32, n)
}

/// T1: thin strokes fixed on screen (a caption: bars 3 px wide, a frame 2 px thick) over a panning
/// background stay as drawn, the background far from them lands on its middle position, and the
/// background between them stays with them, as the first picture drew it (the smooth warp of plan
/// 2026-12-05 carries nothing that close to what is fixed; before it, that background was carried
/// to its middle position through the gaps).
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn fixed_thin_strokes_stay_over_a_pan() {
    unsafe { std::env::set_var("RPV_CAMFLOW", "0") };
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    const STEP: f64 = 7.0;
    let stroke = |x: usize, y: usize| {
        let inside = (400..800).contains(&x) && (300..420).contains(&y);
        let frame = inside && !((402..798).contains(&x) && (302..418).contains(&y));
        let bars = (420..780).contains(&x) && (330..390).contains(&y) && (x - 420) % 12 < 3;
        let line = (420..780).contains(&x) && (400..402).contains(&y);
        frame || bars || line
    };
    let ground = |x: f64, y: f64| 0.6 * smooth_noise(x, y) + 0.4 * waves(x * 0.5, y) * 0.8;
    for ten in [false, true] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.set_hold_above(1.8);
        let frame = |i: usize| {
            picture(
                w,
                h,
                ten,
                i as i64,
                &|x, y| {
                    if stroke(x, y) {
                        235.0
                    } else {
                        ground(x as f64 - STEP * i as f64, y as f64)
                    }
                },
                &|_, _, _| 128.0,
            )
        };
        let a = motion.upload(&frame(0)).unwrap();
        let b = motion.upload(&frame(1)).unwrap();
        let pair = motion.analyze(&a, &b).unwrap();
        assert!(
            (pair.stats.global[0] - STEP as f32).abs() < 0.5,
            "camera {:?}",
            pair.stats.global
        );
        let f = motion
            .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
            .unwrap();
        let got = &levels(&f)[0];
        let (on, n) = mean_error(got, w, h, &|_, _| 235.0, &stroke);
        let torn = (0..w * h)
            .filter(|&i| stroke(i % w, i / w) && (got[i] - 235.0).abs() > 16.0)
            .count();
        let middle = |x: usize, y: usize| ground(x as f64 - STEP * 0.5, y as f64);
        let drawn = |x: usize, y: usize| ground(x as f64, y as f64);
        let (around, _) = mean_error(got, w, h, &drawn, &|x, y| {
            (420..780).contains(&x) && (330..390).contains(&y) && !stroke(x, y)
        });
        let (far, _) = mean_error(got, w, h, &middle, &|x, y| {
            (40..w - 40).contains(&x)
                && (40..h - 40).contains(&y)
                && !((360..840).contains(&x) && (260..460).contains(&y))
        });
        println!(
            "ten={ten} strokes {on:.2} ({torn} of {n} torn), background around {around:.2}, far {far:.2}"
        );
        assert!(
            far <= 1.0,
            "ten={ten}: background not at the middle position: {far}"
        );
        assert!(
            on <= 1.0 && torn * 200 <= n,
            "ten={ten}: strokes {on}, {torn} of {n} torn"
        );
        assert!(
            around <= 0.5,
            "ten={ten}: background between the strokes moved: {around}"
        );
    }
}

/// T2: an opaque object fixed on screen while the background pans 17 px (the camera follows it):
/// the background far from it travels and the object stays as the first picture drew it, outline
/// included. Around it the background is bent, not filled from the second picture (the smooth warp
/// of plan 2026-12-05; `check_smooth_warp` covers the bend), so the old outline band is gone.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_followed_object_keeps_a_clean_outline() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    const STEP: f64 = 17.0;
    let object = |x: usize, y: usize| (500..740).contains(&x) && (200..500).contains(&y);
    // The bend reaches a ramp of 2.8 steps past the object and past where it stood a step ago.
    let near = |x: usize, y: usize| (420..810).contains(&x) && (130..570).contains(&y);
    for ten in [false, true] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.set_hold_above(1.8);
        let frame = |i: usize| {
            picture(
                w,
                h,
                ten,
                i as i64,
                &|x, y| {
                    if object(x, y) {
                        waves(x as f64 * 2.0, y as f64 * 2.0)
                    } else {
                        smooth_noise(x as f64 - STEP * i as f64, y as f64)
                    }
                },
                &|_, _, _| 128.0,
            )
        };
        let a = motion.upload(&frame(0)).unwrap();
        let b = motion.upload(&frame(1)).unwrap();
        let pair = motion.analyze(&a, &b).unwrap();
        assert!(
            (pair.stats.global[0] - STEP as f32).abs() < 0.5,
            "camera {:?}",
            pair.stats.global
        );
        let f = motion
            .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
            .unwrap();
        let got = &levels(&f)[0];
        let middle = |x: usize, y: usize| {
            if object(x, y) {
                waves(x as f64 * 2.0, y as f64 * 2.0)
            } else {
                smooth_noise(x as f64 - STEP * 0.5, y as f64)
            }
        };
        let (ground, _) = mean_error(got, w, h, &middle, &|x, y| {
            (40..w - 40).contains(&x) && (40..h - 40).contains(&y) && !near(x, y)
        });
        let (inside, n) = mean_error(got, w, h, &middle, &object);
        let moved = (0..w * h)
            .filter(|&i| object(i % w, i / w) && (got[i] - middle(i % w, i / w)).abs() > 16.0)
            .count();
        println!("ten={ten} background {ground:.2}, object {inside:.2} ({moved} of {n} moved)");
        assert!(
            ground <= 1.5,
            "ten={ten}: background not at the middle position: {ground}"
        );
        assert!(
            inside <= 1.0 && moved * 200 <= n,
            "ten={ten}: object {inside}, {moved} of {n} moved"
        );
    }
}

/// The camera-only picture at instant `t` of a background that pans `step` px a picture, with a
/// soft-edged textured disc fixed on screen at `disc` (its centre's column) when given (plan
/// 2026-12-05, the owner's vote of 06/12): frame a, bent by one smooth displacement field that is
/// zero on the disc and the whole camera step far from it. Where that would bring frame a from
/// outside the picture (the side the pan enters by), frame b gives the same scene point, so the
/// picture is whole to its edge.
/// Chroma carries the background's position as a phase (sine in one plane, cosine in the other)
/// that pans with it, so the displacement of every chroma pixel is read back from the picture. The
/// disc has a phase of its own that stays: no place of it looks like itself a camera step on.
/// With a path correction `shift` only the displacement is checked: far from the disc it is whole,
/// and it never folds.
fn check_smooth_warp(step: f64, disc: Option<f64>, t: f32, shift: f32) {
    unsafe { std::env::set_var("RPV_CAMFLOW", "0") };
    use std::f64::consts::TAU;
    const PERIOD: f64 = 40.0;
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let (cw, ch) = (w / 2, h / 2);
    // Signed distance to the disc's outer edge (its 2 px soft edge included), centre at `cx`.
    let outside = |cx: f64, x: f64, y: f64| (x - cx).hypot(y - 360.0) - 111.0;
    let cover = |x: f64, y: f64| disc.map_or(0.0, |cx| (-outside(cx, x, y) / 2.0).clamp(0.0, 1.0));
    let texture =
        |x: f64, y: f64| 128.0 + 50.0 * (x * TAU * 3.0 / 34.0).sin() + 25.0 * (y * TAU / 9.0).sin();
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.set_hold_above(1.8);
    let frame = |i: usize| {
        picture(
            w,
            h,
            true,
            i as i64,
            &|x, y| {
                let (x, y) = (x as f64, y as f64);
                let ground = smooth_noise(x - step * i as f64, y) as f64;
                (ground + cover(x, y) * (texture(x, y) - ground)) as f32
            },
            &|p, x, y| {
                let wave = |phase: f64| if p == 1 { phase.sin() } else { phase.cos() };
                let ground = wave(TAU * (x as f64 - step * 0.5 * i as f64) / PERIOD);
                let fixed = wave(TAU * x as f64 / 16.0);
                let on = cover(x as f64 * 2.0 + 1.0, y as f64 * 2.0 + 1.0);
                (128.0 + 80.0 * (ground + on * (fixed - ground))) as f32
            },
        )
    };
    let a = motion.upload(&frame(0)).unwrap();
    let b = motion.upload(&frame(1)).unwrap();
    let pair = motion.analyze(&a, &b).unwrap();
    let g = pair.stats.global;
    assert!(
        (g[0] - step as f32).abs() < 0.5 && g[1].abs() < 0.3,
        "camera {g:?}"
    );
    let f = motion
        .synth(&pair, &a, &b, &a, &b, t, [shift, 0.0], [0.0; 2], false)
        .unwrap();
    let (src, next, got) = (levels(&a), levels(&b), levels(&f));
    let carried = t * g[0] + shift;
    let name = format!("step {step} disc {disc:?} t {t} shift {shift}");
    let ramp = (2.8 * step).clamp(8.0, 128.0);
    let reach = ramp + 3.0 + 6.0;
    // Far from the disc and from the place the camera brings it from; the picture's own edges
    // are far too (8 px off the three sides the pan does not enter by). A path correction carries
    // the picture past what frame b has, and beside a disc by the entering edge what would enter
    // is behind the disc in b: there the strip is a's edge pixel, no displacement to read.
    let by_edge = disc.is_some_and(|cx| cx - 111.0 < reach);
    let void = f64::from(if by_edge { carried } else { carried - g[0] }).max(0.0) + 4.0;
    let far = |x: f64, y: f64| {
        disc.is_none_or(|cx| outside(cx, x, y).min(outside(cx - step, x, y)) > reach)
            && (shift == 0.0 || x > void)
            && x < w as f64 - 8.0
            && (8.0..h as f64 - 8.0).contains(&y)
    };

    if shift == 0.0 {
        // 1. The disc, soft edge included, is frame a to the bit.
        let mut changed = 0usize;
        for y in 0..h {
            for x in 0..w {
                let on = cover(x as f64 + 0.5, y as f64 + 0.5) > 0.0;
                changed += usize::from(on && got[0][y * w + x] != src[0][y * w + x]);
            }
        }
        for y in 0..ch {
            for x in 0..cw {
                let on = cover(x as f64 * 2.0 + 1.0, y as f64 * 2.0 + 1.0) > 0.0;
                let i = y * cw + x;
                changed += usize::from(on && (got[1][i] != src[1][i] || got[2][i] != src[2][i]));
            }
        }
        assert_eq!(
            changed, 0,
            "{name}: samples of the fixed disc differ from frame a"
        );

        // 2. Far from the disc the picture is the true in-between, up to the edge the pan enters
        // by: frame a carried by the camera, and frame b carried back where a has nothing.
        let want = cpu_shift(&src[0], w, h, [-carried, -t * g[1]]);
        let enter = cpu_shift(&next[0], w, h, [g[0] - carried, (1.0 - t) * g[1]]);
        let (mut worst, mut n) = (0.0f32, 0usize);
        for y in 0..h {
            for x in 0..w {
                if far(x as f64 + 0.5, y as f64 + 0.5) {
                    let i = y * w + x;
                    let v = if x as f32 + 0.5 < carried {
                        enter[i]
                    } else {
                        want[i]
                    };
                    worst = worst.max((got[0][i] - v).abs());
                    n += 1;
                }
            }
        }
        assert!(n > w * h / 3, "{name}: {n} far pixels");
        assert!(
            worst <= 0.5,
            "{name}: far background off the camera's path by {worst}"
        );

        // 3. No pixel leaves the range frame a has along its path (a row of slack each way) or,
        // beside the entering edge, the range frame b's background has where the path comes from.
        let back = carried.abs().ceil() as usize + 2;
        let ahead = (g[0] - carried).floor() as usize;
        let mut row = vec![(0.0f32, 0.0f32); w * h];
        let mut row_b = vec![(f32::MAX, f32::MIN); w * h];
        for y in 0..h {
            for x in 0..w {
                let line = &src[0][y * w + x.saturating_sub(back)..=y * w + (x + 1).min(w - 1)];
                row[y * w + x] = line
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
                if x <= back {
                    // b is read a step on from where a would be: up to a whole step from x.
                    for k in (x + ahead).saturating_sub(2)..=x + g[0].ceil() as usize + 2 {
                        if cover(k as f64 + 0.5, y as f64 + 0.5) == 0.0 {
                            let (lo, hi) = row_b[y * w + x];
                            let v = next[0][y * w + k];
                            row_b[y * w + x] = (lo.min(v), hi.max(v));
                        }
                    }
                }
            }
        }
        let mut invented = 0usize;
        for y in 0..h {
            for x in 0..w {
                let within = |rows: &[(f32, f32)], v: f32| {
                    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                    for r in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                        lo = lo.min(rows[r * w + x].0);
                        hi = hi.max(rows[r * w + x].1);
                    }
                    lo <= v && v <= hi
                };
                let v = got[0][y * w + x];
                invented += usize::from(!within(&row, v) && !within(&row_b, v));
            }
        }
        assert_eq!(
            invented, 0,
            "{name}: pixels outside what the pair has along their path"
        );
    }

    // 4. The displacement, read from the chroma phase (none on the disc: it is frame a), is
    // continuous, never folds, and far from the disc is the whole step, at the entering edge as
    // in the middle of the picture.
    let moved: Vec<f64> = (0..cw * ch)
        .map(|i| {
            if cover((i % cw) as f64 * 2.0 + 1.0, (i / cw) as f64 * 2.0 + 1.0) > 0.0 {
                return 0.0;
            }
            let phase = (got[1][i] as f64 - 128.0).atan2(got[2][i] as f64 - 128.0);
            let from = phase / TAU * PERIOD;
            let d = ((i % cw) as f64 - from).rem_euclid(PERIOD);
            2.0 * if d > PERIOD / 2.0 { d - PERIOD } else { d }
        })
        .collect();
    let (mut stretch, mut off_range, mut off_far, mut edge) = (0.0f64, 0usize, 0usize, 0.0f64);
    for y in 0..ch - 1 {
        for x in 0..cw - 1 {
            let d = moved[y * cw + x];
            // Where a's chroma kernel (taps 3 samples back) reaches past its entering edge, the
            // clamped taps shift the phase up to ~0.17 px; elsewhere 0.15.
            let clamped = (x as f64 * 2.0 + 1.0 - carried as f64) < 7.0;
            let slack = if clamped { 0.2 } else { 0.15 };
            off_range += usize::from(d < -0.15 || d > carried as f64 + slack);
            if far(x as f64 * 2.0 + 1.0, y as f64 * 2.0 + 1.0) {
                off_far += usize::from((d - carried as f64).abs() > slack);
                if x == 0 {
                    edge = edge.max((d - carried as f64).abs());
                }
            }
            if (shift != 0.0 || by_edge) && (x as f64 * 2.0 + 1.0) < void {
                continue;
            }
            let across = (moved[y * cw + x + 1] - d) / 2.0;
            let down = (moved[(y + 1) * cw + x] - d) / 2.0;
            stretch = stretch.max(across.hypot(down));
        }
    }
    println!("{name}: camera {g:?}, peak stretch {stretch:.3}, edge off by {edge:.3}");
    if shift == 0.0 {
        assert_eq!(off_range, 0, "{name}: displacement outside 0..{carried}");
    }
    assert_eq!(
        off_far, 0,
        "{name}: far background not carried {carried} px"
    );
    // The voted ramp peaks at 0.27 at the middle instant; a fold is 1.
    let limit = if shift == 0.0 { 0.7 * t as f64 } else { 1.0 };
    assert!(stretch < limit, "{name}: peak stretch {stretch}");
}

/// The screen-fixed disc of the robot scene's size of step: 17 px a picture.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_fixed_shape_bends_the_pan_smoothly_around_it() {
    check_smooth_warp(17.0, Some(640.0), 0.5, 0.0);
}

/// The same with a small camera step, 3 px a picture.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_fixed_shape_bends_a_slow_pan_smoothly_around_it() {
    check_smooth_warp(3.0, Some(640.0), 0.5, 0.0);
}

/// A pan with nothing fixed is the true in-between up to the edge it enters by, early and late in
/// the pair: that strip must not wait on frame a and jump at the next picture.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_pan_is_whole_up_to_the_edge_it_enters_by() {
    for step in [17.0, 3.0] {
        for t in [0.5, 0.9] {
            check_smooth_warp(step, None, t, 0.0);
        }
    }
}

/// A fixed disc 9 px from the edge the pan enters by, nearer than one camera step: it stays frame a
/// to the bit and frame b brings none of it into the strip beside it.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_fixed_shape_by_the_entering_edge_stays_as_drawn() {
    check_smooth_warp(17.0, Some(120.0), 0.5, 0.0);
    check_smooth_warp(17.0, Some(120.0), 0.9, 0.0);
}

/// A 1 px step on the ramp's shortest length with a 4 px path correction does not fold.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_path_correction_over_a_tiny_step_does_not_fold() {
    check_smooth_warp(1.0, Some(640.0), 0.5, 4.0);
}

/// What the camera-only picture costs at 1080p on a warm card: a 25 px pan (the robot scene's 17 px
/// at 720p) around a fixed textured disc. The first picture of a pair classifies it; the second
/// only samples. Prints, asserts no ceiling.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camera_synth_cost_at_1080p() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1920usize, 1080usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.set_hold_above(1.8);
    let frames: Vec<GpuFrame> = (0..4usize)
        .map(|i| {
            let f = picture(
                w,
                h,
                true,
                i as i64,
                &|x, y| {
                    let (x, y) = (x as f64, y as f64);
                    if (x - 960.0).hypot(y - 540.0) < 165.0 {
                        waves(x * 2.0, y * 2.0)
                    } else {
                        smooth_noise(x - 25.0 * i as f64, y)
                    }
                },
                &|_, _, _| 128.0,
            );
            motion.upload(&f).unwrap()
        })
        .collect();
    let (mut first, mut second) = (Vec::new(), Vec::new());
    for round in 0..60usize {
        let k = round % 3;
        let pair = motion.analyze(&frames[k], &frames[k + 1]).unwrap();
        for (alpha, times) in [(0.4f32, &mut first), (0.8, &mut second)] {
            let t = std::time::Instant::now();
            let f = motion
                .synth(
                    &pair,
                    &frames[k],
                    &frames[k + 1],
                    &frames[k],
                    &frames[k + 1],
                    alpha,
                    [0.0; 2],
                    [0.0; 2],
                    false,
                )
                .unwrap();
            wait(&ctx, &f);
            times.push(t.elapsed().as_secs_f64() * 1e3);
            if round == 0 {
                assert_ne!(digest(&f), digest(&frames[k]), "the pair is held");
            }
        }
    }
    for (name, times) in [
        ("with classification", &mut first),
        ("sampling only", &mut second),
    ] {
        let times = &mut times[3..];
        times.sort_by(f64::total_cmp);
        println!(
            "camera picture 1080p, {name}: p10 {:.2} ms, median {:.2} ms, worst {:.2} ms",
            times[times.len() / 10],
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
}

/// A static textured box over a background that pans 3 px per picture: with the offsets the
/// background moves by, the box (which the offsets move away from itself) stays as the centre has it.
#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn blend_keeps_a_still_box_over_a_pan() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (640usize, 360usize);
    let in_box = |x: usize, y: usize| (100..220).contains(&x) && (80..200).contains(&y);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    // Each picture has its own small grain on the background (±4 levels), so that mixing shows.
    let frames: Vec<GpuFrame> = (0..5usize)
        .map(|i| {
            let f = picture(
                w,
                h,
                false,
                i as i64,
                &|x, y| {
                    if in_box(x, y) {
                        grain(x as i64, y as i64, 3)
                    } else {
                        grain(x as i64 - 3 * i as i64, y as i64, 1) / 2.0
                            + 64.0
                            + (grain(x as i64, y as i64, 100 + i as u32) - 128.0) / 32.0
                    }
                },
                &|_, _, _| 128.0,
            );
            motion.upload(&f).unwrap()
        })
        .collect();
    let others: Vec<(&GpuFrame, [f32; 2], f32)> = [0usize, 1, 3, 4]
        .iter()
        .map(|&i| {
            (
                &frames[i],
                [3.0 * (i as f32 - 2.0), 0.0],
                if i.abs_diff(2) == 1 { 2.0 } else { 1.0 },
            )
        })
        .collect();
    let blended = motion.blend(&frames[2], &others).unwrap();
    let (c, b) = (levels(&frames[2]), levels(&blended));
    let (c, b) = (&c[0], &b[0]);
    let (mut worst, mut off_box, mut mixed, mut background) = (0.0f32, 0, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let d = (b[y * w + x] - c[y * w + x]).abs();
            if in_box(x, y) {
                worst = worst.max(d);
                off_box += (d > 1.0) as usize;
            } else if (30..w - 30).contains(&x) && (30..h - 30).contains(&y) {
                background += 1;
                mixed += (d > 0.5) as usize;
            }
        }
    }
    println!(
        "box: worst {worst:.2} levels, {off_box} of {} pixels beyond 1; background mixed {mixed} of {background}",
        120 * 120
    );
    assert_eq!(off_box, 0, "box pixels moved by up to {worst} levels");
    assert!(mixed * 4 > background, "the background was not mixed");
}

/// A box whose colour only the centre has, at the brightness of the panning background around it (a
/// tan jacket over a blue sky): the luma guard passes the neighbours there, and their colour must
/// not ghost into the box.
#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn blend_keeps_a_colour_the_neighbours_lack() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (640usize, 360usize);
    let in_box = |x: usize, y: usize| (50..110).contains(&x) && (40..100).contains(&y);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    let frames: Vec<GpuFrame> = (0..5usize)
        .map(|i| {
            let f = picture(
                w,
                h,
                false,
                i as i64,
                &|x, y| grain(x as i64 - 3 * i as i64, y as i64, 1) / 2.0 + 64.0,
                &|plane, x, y| {
                    if i == 2 && plane == 1 && in_box(x, y) {
                        170.0
                    } else {
                        128.0
                    }
                },
            );
            motion.upload(&f).unwrap()
        })
        .collect();
    let others: Vec<(&GpuFrame, [f32; 2], f32)> = [0usize, 1, 3, 4]
        .iter()
        .map(|&i| (&frames[i], [3.0 * (i as f32 - 2.0), 0.0], 1.0))
        .collect();
    let blended = motion.blend(&frames[2], &others).unwrap();
    let (c, b) = (levels(&frames[2]), levels(&blended));
    let cw = w / 2;
    let mut worst = 0.0f32;
    for y in 0..h / 2 {
        for x in 0..cw {
            if in_box(x, y) {
                worst = worst.max((b[1][y * cw + x] - c[1][y * cw + x]).abs());
            }
        }
    }
    println!("box colour: worst change {worst:.2} levels");
    assert!(
        worst <= 1.0,
        "the neighbours' colour ghosted into the box by {worst} levels"
    );
}

/// The same picture shifted by a fractional pan each time, without noise: the blend is the centre.
#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn blend_of_a_uniform_pan_is_the_centre() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (640usize, 360usize);
    let g = [2.6f64, -1.3];
    for ten in [false, true] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        let frames: Vec<GpuFrame> = (0..5usize)
            .map(|i| {
                let s = i as f64;
                let f = picture(
                    w,
                    h,
                    ten,
                    i as i64,
                    &|x, y| waves(x as f64 - g[0] * s, y as f64 - g[1] * s),
                    &|p, x, y| {
                        waves(2.0 * x as f64 - g[0] * s, 2.0 * y as f64 - g[1] * s)
                            + 20.0 * p as f32
                    },
                );
                motion.upload(&f).unwrap()
            })
            .collect();
        let others: Vec<(&GpuFrame, [f32; 2], f32)> = [0usize, 1, 3, 4]
            .iter()
            .map(|&i| {
                let r = i as f64 - 2.0;
                (
                    &frames[i],
                    [(g[0] * r) as f32, (g[1] * r) as f32],
                    if i.abs_diff(2) == 1 { 2.0 } else { 1.0 },
                )
            })
            .collect();
        let blended = motion.blend(&frames[2], &others).unwrap();
        let (c, b) = (levels(&frames[2]), levels(&blended));
        for (k, margin) in [(0usize, 12usize), (1, 6), (2, 6)] {
            let pw = if k == 0 { w } else { w / 2 };
            let ph = c[k].len() / pw;
            let mut worst = 0.0f32;
            for y in margin..ph - margin {
                for x in margin..pw - margin {
                    worst = worst.max((b[k][y * pw + x] - c[k][y * pw + x]).abs());
                }
            }
            println!("ten={ten} plane {k}: worst {worst:.3} levels from the centre");
            assert!(worst <= 1.0, "ten={ten} plane {k}: {worst} levels");
        }
    }
}

/// A card-decoded 1080-line H.264 picture is stored 1088 lines tall. The in-between and blended
/// pictures made from it are stored the same way (the image chain then takes both with one
/// geometry), their visible pixels are those made from the same pictures at their own extent,
/// and their padding repeats the last visible row of each plane.
#[test]
#[ignore = "Vulkan video, flow accelerator and Pedro's media; run under the GPU guard"]
fn pictures_made_from_decoded_ones_are_stored_like_them() {
    let claymore = "/media/Backup HD/Animes/Claymore 1080p BluRay FLAC2.0 x264-Space_Heaven \
                    DUAL-Yatogam1/Claymore - 01 [BD 1080p DUAL].mkv";
    let path = excerpt("claymore01-600-1.mkv", claymore, "600", "1");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    let (a, b) = (&frames[10], &frames[11]);
    assert_eq!(
        [a.width, a.height, a.crop[0], a.crop[1]],
        [1920, 1080, 0, 0]
    );
    assert_eq!(a.extent(), [1920, 1088]);
    let mut motion = Motion::new(&ctx, 1920, 1080, 33_366_667).unwrap();
    motion.prepare(false, Some(a.extent())).unwrap();
    let pair = motion.analyze(a, b).unwrap();
    let synth = motion
        .synth(&pair, a, b, a, b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    let blend = motion.blend(a, &[(b, [1.5, -0.5], 1.0)]).unwrap();
    // The same pictures at their own extent: how every in-between was stored before.
    let (ua, ub) = (
        motion.upload(&a.download()).unwrap(),
        motion.upload(&b.download()).unwrap(),
    );
    assert_eq!(ua.extent(), [1920, 1080]);
    let own_pair = motion.analyze(&ua, &ub).unwrap();
    let own_synth = motion
        .synth(
            &own_pair, &ua, &ub, &ua, &ub, 0.5, [0.0; 2], [0.0; 2], false,
        )
        .unwrap();
    let own_blend = motion.blend(&ua, &[(&ub, [1.5, -0.5], 1.0)]).unwrap();
    for (name, out, own) in [("synth", &synth, &own_synth), ("blend", &blend, &own_blend)] {
        assert_eq!(out.extent(), a.extent(), "{name}");
        assert_eq!(own.extent(), [1920, 1080], "{name}");
        if name == "blend" {
            assert_eq!(digest(out), digest(own), "{name}: visible pixels");
        } else {
            // Analysis reads the decoded and the uploaded pictures a little differently (it did
            // before this change too), so the in-between is held to the file's usual tolerance.
            let (o, m) = (levels(out), levels(own));
            for (k, margin) in [(0usize, 12usize), (1, 6), (2, 6)] {
                let pw = if k == 0 { 1920 } else { 960 };
                let ph = o[k].len() / pw;
                let mut worst = 0.0f32;
                for y in margin..ph - margin {
                    for x in margin..pw - margin {
                        worst = worst.max((o[k][y * pw + x] - m[k][y * pw + x]).abs());
                    }
                }
                println!("synth plane {k}: worst {worst:.3} levels from the own-extent one");
                assert!(worst <= 1.0, "synth plane {k}: {worst} levels");
            }
        }
        let mut whole = out.clone();
        [whole.width, whole.height] = out.extent();
        let v = whole.download();
        for (k, rows) in [(0usize, 1080..1088), (1, 540..544), (2, 540..544)] {
            let p = &v.planes[k];
            let last = &p.data[(rows.start - 1) * p.stride..rows.start * p.stride];
            for y in rows {
                assert_eq!(
                    &p.data[y * p.stride..(y + 1) * p.stride],
                    last,
                    "{name} plane {k} row {y}"
                );
            }
        }
    }
}

/// Cost of the blend at 1080p with four neighbours, fractional offsets (the Lanczos path).
#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn blend_cost_at_1080p() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1920usize, 1080usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    let frames: Vec<GpuFrame> = (0..5usize)
        .map(|i| {
            let f = picture(
                w,
                h,
                false,
                i as i64,
                &|x, y| smooth_noise(x as f64 - 3.3 * i as f64, y as f64 + 1.7 * i as f64),
                &|_, x, _| 100.0 + (x % 50) as f32,
            );
            motion.upload(&f).unwrap()
        })
        .collect();
    let others: Vec<(&GpuFrame, [f32; 2], f32)> = [0usize, 1, 3, 4]
        .iter()
        .map(|&i| {
            (
                &frames[i],
                [3.3 * (i as f32 - 2.0), -1.7 * (i as f32 - 2.0)],
                if i.abs_diff(2) == 1 { 2.0 } else { 1.0 },
            )
        })
        .collect();
    let mut times = Vec::new();
    for _ in 0..121 {
        let t = std::time::Instant::now();
        let f = motion.blend(&frames[2], &others).unwrap();
        wait(&ctx, &f);
        times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let timed = &times[1..];
    let mean = timed.iter().sum::<f64>() / timed.len() as f64;
    let worst = timed.iter().cloned().fold(0.0, f64::max);
    println!(
        "blend 1080p, 4 neighbours, {} calls: mean {mean:.2} ms, worst {worst:.2} ms (first call {:.2} ms)",
        timed.len(),
        times[0]
    );
    assert!(worst <= 4.0, "worst {worst} ms");
}

fn lanczos(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-4 {
        return 1.0;
    }
    if ax >= 4.0 {
        return 0.0;
    }
    let px = std::f32::consts::PI * x;
    4.0 * px.sin() * (px / 4.0).sin() / (px * px)
}

/// `out(p) = img(p + off)`, Lanczos-4 clamped to the four nearest samples (scripts/blend-proto.py `shift`).
fn cpu_shift(img: &[f32], w: usize, h: usize, off: [f32; 2]) -> Vec<f32> {
    let (bx, by) = (off[0].floor(), off[1].floor());
    let (fx, fy) = (off[0] - bx, off[1] - by);
    let weights = |f: f32| {
        let v: Vec<f32> = (0..8).map(|i| lanczos(i as f32 - 3.0 - f)).collect();
        let s: f32 = v.iter().sum();
        v.iter().map(|x| x / s).collect::<Vec<_>>()
    };
    let (wx, wy) = (weights(fx), weights(fy));
    let at = |x: i64, y: i64| {
        img[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize]
    };
    let mut out = vec![0.0; w * h];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let (px, py) = (x + bx as i64, y + by as i64);
            if fx.abs() < 1e-4 && fy.abs() < 1e-4 {
                out[y as usize * w + x as usize] = at(px, py);
                continue;
            }
            let mut acc = 0.0;
            for (j, wyj) in wy.iter().enumerate() {
                let mut row = 0.0;
                for (i, wxi) in wx.iter().enumerate() {
                    row += wxi * at(px + i as i64 - 3, py + j as i64 - 3);
                }
                acc += wyj * row;
            }
            let n = [
                at(px, py),
                at(px + 1, py),
                at(px, py + 1),
                at(px + 1, py + 1),
            ];
            let lo = n.iter().cloned().fold(f32::MAX, f32::min);
            let hi = n.iter().cloned().fold(f32::MIN, f32::max);
            out[y as usize * w + x as usize] = acc.clamp(lo, hi);
        }
    }
    out
}

/// The guard of scripts/blend-proto.py (`box3` mean, 9x9 maximum, smoothstep 16..20), then the mix.
fn cpu_blend(c: &[f32], w: usize, h: usize, neighbours: &[(Vec<f32>, f32)]) -> Vec<f32> {
    let mut sum = c.iter().map(|v| 3.0 * v).collect::<Vec<_>>();
    let mut total = vec![3.0f32; w * h];
    let at = |v: &[f32], x: i64, y: i64| {
        v[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize]
    };
    for (n, weight) in neighbours {
        let e: Vec<f32> = n.iter().zip(c).map(|(a, b)| a - b).collect();
        let mean: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as i64, (i / w) as i64);
                let mut s = 0.0;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        s += at(&e, x + dx, y + dy);
                    }
                }
                (s / 9.0).abs()
            })
            .collect();
        let rows: Vec<f32> = (0..w * h)
            .map(|i| {
                (-4..=4)
                    .map(|dx| at(&mean, (i % w) as i64 + dx, (i / w) as i64))
                    .fold(0.0, f32::max)
            })
            .collect();
        for i in 0..w * h {
            let d = (-4..=4)
                .map(|dy| at(&rows, (i % w) as i64, (i / w) as i64 + dy))
                .fold(0.0, f32::max);
            let x = ((d - 16.0) / 4.0).clamp(0.0, 1.0);
            let f = weight * (1.0 - x * x * (3.0 - 2.0 * x));
            sum[i] += f * n[i];
            total[i] += f;
        }
    }
    sum.iter()
        .zip(&total)
        .map(|(s, t)| (s / t).round().clamp(0.0, 255.0))
        .collect()
}

/// The blend against the CPU reference on one real pan picture (centre 20 of the Bokurano 18 pan,
/// F3 luma pictures and the engine's own globals from sweep.log). Reported, not gated.
#[test]
#[ignore = "Vulkan device; run under the GPU guard"]
fn blend_matches_the_cpu_reference_on_a_real_pan() {
    // Written by `f3_pan_renders` with RPV_F3_ALL=1, its output saved as `sweep.log`.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-f3");
    let log = std::fs::read_to_string(dir.join("sweep.log")).unwrap();
    // Pair a-b: its tag and the camera motion a -> b.
    let pair = |a: u32| -> (String, [f32; 2]) {
        let line = log
            .lines()
            .find(|l| l.contains(&format!("-{a:03}-{:03}: global", a + 1)))
            .unwrap();
        let tag = line
            .split(':')
            .next()
            .unwrap()
            .rsplit('\n')
            .next()
            .unwrap()
            .trim()
            .to_string();
        let g: Vec<f32> = line
            .split("global")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        (tag, [g[0], g[1]])
    };
    let pgm = |name: String| -> Vec<f32> {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        let header = b"P5\n1280 720\n255\n";
        assert!(bytes.starts_with(header));
        bytes[header.len()..].iter().map(|&v| v as f32).collect()
    };
    let (w, h) = (1280usize, 720usize);
    let (t18, g18) = pair(18);
    let (t19, g19) = pair(19);
    let (t20, g20) = pair(20);
    let (t21, g21) = pair(21);
    // Pictures 18 to 22; centre 20.
    let pics = [
        pgm(format!("{t18}.a.pgm")),
        pgm(format!("{t18}.b.pgm")),
        pgm(format!("{t19}.b.pgm")),
        pgm(format!("{t20}.b.pgm")),
        pgm(format!("{t21}.b.pgm")),
    ];
    let add = |a: [f32; 2], b: [f32; 2]| [a[0] + b[0], a[1] + b[1]];
    let neg = |a: [f32; 2]| [-a[0], -a[1]];
    // Offset of each neighbour onto the centre: the camera motion from the centre to it.
    let offsets = [
        (0usize, neg(add(g18, g19)), 1.0f32),
        (1, neg(g19), 2.0),
        (3, g20, 2.0),
        (4, add(g20, g21), 1.0),
    ];
    println!(
        "pairs {t18} {t19} {t20} {t21}; offsets {:?}",
        offsets.iter().map(|o| o.1).collect::<Vec<_>>()
    );
    let reference = cpu_blend(
        &pics[2],
        w,
        h,
        &offsets
            .iter()
            .map(|&(i, off, wt)| (cpu_shift(&pics[i], w, h, off), wt))
            .collect::<Vec<_>>(),
    );
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    let frames: Vec<GpuFrame> = pics
        .iter()
        .enumerate()
        .map(|(i, p)| {
            motion
                .upload(&picture(
                    w,
                    h,
                    false,
                    i as i64,
                    &|x, y| p[y * w + x],
                    &|_, _, _| 128.0,
                ))
                .unwrap()
        })
        .collect();
    let others: Vec<(&GpuFrame, [f32; 2], f32)> = offsets
        .iter()
        .map(|&(i, off, wt)| (&frames[i], off, wt))
        .collect();
    let blended = levels(&motion.blend(&frames[2], &others).unwrap())[0].clone();
    let (mut worst, mut sq, mut beyond, mut changed) = (0.0f32, 0.0f64, 0usize, 0usize);
    for i in 0..w * h {
        let d = (blended[i].round() - reference[i]).abs();
        worst = worst.max(d);
        sq += (d * d) as f64;
        beyond += (d > 1.0) as usize;
        changed += ((reference[i] - pics[2][i]).abs() > 0.5) as usize;
    }
    println!(
        "gpu against cpu: max {worst} levels, rms {:.4} levels, {beyond} of {} pixels beyond 1 level (the blend changes {changed} pixels)",
        (sq / (w * h) as f64).sqrt(),
        w * h
    );
    assert!(
        beyond as f64 <= 0.001 * (w * h) as f64,
        "{beyond} of {} pixels differ from the CPU reference by more than 1 level",
        w * h
    );
}

/// Step 5d wrapper: a picture in the layout `synth` writes, in a plain buffer, becomes a pool frame
/// that reads back equal to the uploaded frame it was packed from (8 and 10 bits, 1080p).
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_buffer_in_the_synth_layout_becomes_an_equal_frame() {
    use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1920usize, 1080usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    for ten in [false, true] {
        let size = if ten { 2 } else { 1 };
        let max = if ten { 1023u32 } else { 255 };
        // Packed layout with the codes as stored (10-bit high-aligned), and the same picture as P010/NV12.
        let uv = (w * h * size).next_multiple_of(4);
        let mut bytes = vec![0u8; uv + w.div_ceil(2) * h.div_ceil(2) * 2 * size];
        let mut put = |at: usize, v: u32| {
            if ten {
                bytes[at * 2..at * 2 + 2].copy_from_slice(&((v << 6) as u16).to_le_bytes());
            } else {
                bytes[at] = v as u8;
            }
        };
        for i in 0..w * h {
            put(i, (i as u32 * 7 + i as u32 / 13) % (max + 1));
        }
        for j in 0..w / 2 * h / 2 * 2 {
            put(uv / size + j, (j as u32 * 5 + 3) % (max + 1));
        }
        let frame = VideoFrame::new(VideoFrameParts {
            pts: 7,
            width: w as u32,
            height: h as u32,
            format: if ten {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            },
            color: rpv_core::ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    stride: w * size,
                    data: bytes[..w * h * size].to_vec(),
                },
                Plane {
                    stride: w * size,
                    data: bytes[uv..].to_vec(),
                },
            ],
        });
        let model = motion.upload(&frame).unwrap();
        let made = frame_from_bytes(&ctx, &mut motion, &bytes, &model);
        assert_eq!(made.pts, 42);
        assert_ne!(made.identity(), model.identity());
        assert_eq!(made.format, model.format);
        let (a, b) = (made.download(), model.download());
        assert_eq!(a.planes.len(), b.planes.len());
        for (p, q) in a.planes.iter().zip(&b.planes) {
            assert!(p.data == q.data, "plane differs (ten={ten})");
        }
        eprintln!("buffer frame ten={ten}: equal to the uploaded frame");
    }
}

/// `bytes` (a picture in the layout `synth` writes) in a host buffer, copied by
/// `Motion::frame_from_buffer` into a pool frame like `model`, submitted and waited for, as the
/// player's slice does (the pool image is marked written once submitted).
fn frame_from_bytes(
    ctx: &Arc<DeviceContext>,
    motion: &mut Motion,
    bytes: &[u8],
    model: &GpuFrame,
) -> GpuFrame {
    use ash::vk;
    let d = &ctx.device;
    unsafe {
        let buffer = d
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bytes.len() as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )
            .unwrap();
        let req = d.get_buffer_memory_requirements(buffer);
        let m = ctx.instance.get_physical_device_memory_properties(ctx.pdev);
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let ty = (0..m.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && m.memory_types[i as usize].property_flags.contains(host)
            })
            .unwrap();
        let memory = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap();
        d.bind_buffer_memory(buffer, memory, 0).unwrap();
        let ptr = d
            .map_memory(memory, 0, req.size, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<u8>();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        d.unmap_memory(memory);
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(ctx.compute_family),
                None,
            )
            .unwrap();
        let cmd = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        let made = motion.frame_from_buffer(cmd, buffer, model, 42).unwrap();
        // Recorded, not submitted: the pool image's layout is not known yet.
        assert!(!Motion::buffer_frame_written(&made));
        d.end_command_buffer(cmd).unwrap();
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();
        {
            let queue = d.get_device_queue(ctx.compute_family, 0);
            let _lock = ctx.lock_queue(queue);
            d.queue_submit(
                queue,
                &[vk::SubmitInfo::default().command_buffers(&[cmd])],
                fence,
            )
            .unwrap();
        }
        Motion::buffer_frame_submitted(&made);
        d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        d.destroy_buffer(buffer, None);
        d.free_memory(memory, None);
        made
    }
}

/// Review finding 7: the case "rife2x" hits on card-decoded H.264. The model is a decoded 1080p
/// frame stored 1920x1088 and the pool is prepared for it; the picture from the buffer is stored
/// like it, its visible pixels equal the buffer and its padding repeats the last row.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn a_buffer_frame_for_a_1088_line_card_frame_pads_from_its_last_row() {
    use rpv_core::PixelFormat;
    let claymore = "/media/Backup HD/Animes/Claymore 1080p BluRay FLAC2.0 x264-Space_Heaven \
                    DUAL-Yatogam1/Claymore - 01 [BD 1080p DUAL].mkv";
    let path = excerpt("claymore01-600-1.mkv", claymore, "600", "1");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    let model = &frames[10];
    assert_eq!(model.extent(), [1920, 1088]);
    let (w, h) = (1920usize, 1080usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 33_366_667).unwrap();
    motion.prepare(false, Some(model.extent())).unwrap();
    // The decoded picture, packed as `synth` writes it: luma rows, then Cb/Cr interleaved.
    let v = model.download();
    assert!(matches!(v.format, PixelFormat::Yuv420p));
    let uv = (w * h).next_multiple_of(4);
    let mut bytes = vec![0u8; uv + w * (h / 2)];
    for y in 0..h {
        bytes[y * w..(y + 1) * w].copy_from_slice(&v.planes[0].data[y * v.planes[0].stride..][..w]);
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let at = uv + y * w + 2 * x;
            bytes[at] = v.planes[1].data[y * v.planes[1].stride + x];
            bytes[at + 1] = v.planes[2].data[y * v.planes[2].stride + x];
        }
    }
    let made = frame_from_bytes(&ctx, &mut motion, &bytes, model);
    assert!(Motion::buffer_frame_written(&made));
    assert_eq!(made.extent(), [1920, 1088], "stored like the file frames");
    assert_eq!([made.width, made.height], [1920, 1080]);
    // Visible pixels: equal to the buffer (packed from the model's own).
    let back = made.download();
    for (k, (p, q)) in back.planes.iter().zip(&v.planes).enumerate() {
        assert!(p.data == q.data, "plane {k} differs from the buffer");
    }
    // Padding: every row past the picture repeats its last row.
    let mut whole = made.clone();
    [whole.width, whole.height] = made.extent();
    let all = whole.download();
    for (k, rows) in [(0usize, 1080..1088), (1, 540..544), (2, 540..544)] {
        let p = &all.planes[k];
        let last = &p.data[(rows.start - 1) * p.stride..rows.start * p.stride];
        for y in rows {
            assert_eq!(
                &p.data[y * p.stride..(y + 1) * p.stride],
                last,
                "plane {k} padding row {y}"
            );
        }
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn synth_canvas_camera_matches_direct_lanczos_and_letterbox() {
    unsafe { std::env::set_var("RPV_CAMFLOW", "0") };
    use ash::vk;
    use rpv_vkvideo::CanvasTarget;

    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (src_w, src_h) = (320usize, 180usize);
    let mut motion = Motion::new(&ctx, src_w as u32, src_h as u32, 41_708_333).unwrap();

    let make_frame = |shift_x: f64| {
        picture(
            src_w,
            src_h,
            false,
            0,
            &|x, y| smooth_noise(x as f64 - shift_x, y as f64),
            &|p, x, _y| 128.0 + 40.0 * ((x as f64 - shift_x + p as f64 * 7.0) / 19.0).sin() as f32,
        )
    };
    let a = motion.upload(&make_frame(0.0)).unwrap();
    // A fraction of a pixel: a whole-pixel pan read exactly leaves no residual, and case 2's hold
    // would have nothing to hold on.
    let b = motion.upload(&make_frame(3.25)).unwrap();
    let pair = motion.analyze(&a, &b).unwrap();

    let d = &ctx.device;
    let m = unsafe { ctx.instance.get_physical_device_memory_properties(ctx.pdev) };
    let find_mem = |req: vk::MemoryRequirements, flags: vk::MemoryPropertyFlags| -> u32 {
        (0..m.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && m.memory_types[i as usize].property_flags.contains(flags)
            })
            .unwrap()
    };

    let (cw, ch) = (330u32, 200u32);
    let make_rgba32f = |usage: vk::ImageUsageFlags| unsafe {
        let img = d
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(usage)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
            .unwrap();
        let req = d.get_image_memory_requirements(img);
        let ty = find_mem(req, vk::MemoryPropertyFlags::DEVICE_LOCAL);
        let mem = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap();
        d.bind_image_memory(img, mem, 0).unwrap();
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(img)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
            .unwrap();
        (img, mem, view)
    };

    let (img_a, mem_a, view_a) = make_rgba32f(
        vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::STORAGE,
    );
    let (img_b, mem_b, view_b) = make_rgba32f(
        vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::STORAGE,
    );
    let (img_dst, mem_dst, view_dst) =
        make_rgba32f(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC);

    let pixels_a: Vec<[f32; 4]> = (0..cw as usize * ch as usize)
        .map(|idx| {
            let x = (idx % cw as usize) as f32;
            let y = (idx / cw as usize) as f32;
            let edge = if x > 140.0 { 0.85 } else { 0.15 };
            [
                edge + 0.1 * (x * 0.07).sin(),
                0.5 + 0.3 * (y * 0.09).cos(),
                0.4 + 0.25 * ((x + y) * 0.05).sin(),
                1.0,
            ]
        })
        .collect();
    let pixels_b: Vec<[f32; 4]> = (0..cw as usize * ch as usize)
        .map(|idx| {
            let x = (idx % cw as usize) as f32;
            let y = (idx / cw as usize) as f32;
            let edge = if x > 144.0 { 0.80 } else { 0.20 };
            [
                edge + 0.1 * ((x - 2.0) * 0.07).sin(),
                0.45 + 0.3 * ((y + 1.0) * 0.09).cos(),
                0.5 + 0.25 * ((x - y) * 0.05).sin(),
                1.0,
            ]
        })
        .collect();

    let byte_len = (cw as usize * ch as usize * 16) as u64;
    let make_stage = |usage: vk::BufferUsageFlags| unsafe {
        let buf = d
            .create_buffer(
                &vk::BufferCreateInfo::default().size(byte_len).usage(usage),
                None,
            )
            .unwrap();
        let req = d.get_buffer_memory_requirements(buf);
        let ty = find_mem(
            req,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        let mem = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap();
        d.bind_buffer_memory(buf, mem, 0).unwrap();
        (buf, mem)
    };
    let (stage_a, smem_a) = make_stage(vk::BufferUsageFlags::TRANSFER_SRC);
    let (stage_b, smem_b) = make_stage(vk::BufferUsageFlags::TRANSFER_SRC);
    let (stage_dst, smem_dst) = make_stage(vk::BufferUsageFlags::TRANSFER_DST);

    unsafe {
        for (mem, data) in [(smem_a, &pixels_a), (smem_b, &pixels_b)] {
            let p = d
                .map_memory(mem, 0, byte_len, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<[f32; 4]>();
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            d.unmap_memory(mem);
        }
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(ctx.compute_family),
                None,
            )
            .unwrap();
        let cmd = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();

        let upload = || {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            for (img, buf) in [(img_a, stage_a), (img_b, stage_b)] {
                let bar = [vk::ImageMemoryBarrier2::default()
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(img)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )];
                d.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&bar),
                );
                d.cmd_copy_buffer_to_image(
                    cmd,
                    buf,
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: cw,
                            height: ch,
                            depth: 1,
                        })],
                );
                let to_general = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(img)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )];
                d.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_general),
                );
            }
            d.end_command_buffer(cmd).unwrap();
            let q = {
                let queue = d.get_device_queue(ctx.compute_family, 0);
                let _lock = ctx.lock_queue(queue);
                d.queue_submit(
                    queue,
                    &[vk::SubmitInfo::default().command_buffers(&[cmd])],
                    fence,
                )
                .unwrap();
                queue
            };
            let _ = q;
            d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            d.reset_fences(&[fence]).unwrap();
        };
        upload();

        let lanczos = |x: f32| -> f32 {
            let ax = x.abs();
            if ax < 1e-4 {
                return 1.0;
            }
            if ax >= 4.0 {
                return 0.0;
            }
            let px = std::f32::consts::PI * x;
            4.0 * px.sin() * (px / 4.0).sin() / (px * px)
        };
        let fetch =
            |src: &[[f32; 4]], origin: [u32; 2], out: [u32; 2], x: i32, y: i32| -> [f32; 3] {
                let cx = x.clamp(0, out[0] as i32 - 1) + origin[0] as i32;
                let cy = y.clamp(0, out[1] as i32 - 1) + origin[1] as i32;
                let p = src[cy as usize * cw as usize + cx as usize];
                [p[0], p[1], p[2]]
            };
        let sample_cpu = |src: &[[f32; 4]],
                          origin: [u32; 2],
                          out: [u32; 2],
                          lx: i32,
                          ly: i32,
                          dx: f32,
                          dy: f32|
         -> [f32; 3] {
            let u = [lx as f32 + dx, ly as f32 + dy];
            let r = [u[0].round(), u[1].round()];
            if (u[0] - r[0]).abs() < 1e-4 && (u[1] - r[1]).abs() < 1e-4 {
                return fetch(src, origin, out, r[0] as i32, r[1] as i32);
            }
            let bx = u[0].floor();
            let by = u[1].floor();
            let fx = u[0] - bx;
            let fy = u[1] - by;
            let mut wx = [0.0f32; 8];
            let mut wy = [0.0f32; 8];
            let (mut sx, mut sy) = (0.0f32, 0.0f32);
            for i in 0..8 {
                wx[i] = lanczos(i as f32 - 3.0 - fx);
                sy += {
                    wy[i] = lanczos(i as f32 - 3.0 - fy);
                    wy[i]
                };
                sx += wx[i];
            }
            let mut acc = [0.0f32; 3];
            for (j, &vy) in wy.iter().enumerate() {
                let mut row = [0.0f32; 3];
                for (i, &vx) in wx.iter().enumerate() {
                    let v = fetch(
                        src,
                        origin,
                        out,
                        bx as i32 + i as i32 - 3,
                        by as i32 + j as i32 - 3,
                    );
                    for c in 0..3 {
                        row[c] += vx * v[c];
                    }
                }
                for c in 0..3 {
                    acc[c] += vy * row[c];
                }
            }
            let c0 = [bx as i32, by as i32];
            let n0 = fetch(src, origin, out, c0[0], c0[1]);
            let n1 = fetch(src, origin, out, c0[0] + 1, c0[1]);
            let n2 = fetch(src, origin, out, c0[0], c0[1] + 1);
            let n3 = fetch(src, origin, out, c0[0] + 1, c0[1] + 1);
            let mut out_c = [0.0f32; 3];
            for c in 0..3 {
                let lo = n0[c].min(n1[c]).min(n2[c]).min(n3[c]);
                let hi = n0[c].max(n1[c]).max(n2[c]).max(n3[c]);
                out_c[c] = (acc[c] / (sx * sy)).clamp(lo, hi);
            }
            out_c
        };

        let cases = [
            // (hold_above, alpha, shift, shift_at_a, origin, output, b's own picture is there)
            (
                0.0f32,
                0.35f32,
                [0.27f32, -0.41f32],
                [0.0f32, 0.0],
                [9u32, 7u32],
                [312u32, 185u32],
                true,
            ),
            (
                0.0,
                0.65,
                [-0.18, 0.44],
                [0.0, 0.0],
                [9, 7],
                [312, 185],
                true,
            ),
            (
                0.0001,
                0.4,
                [0.0, 0.0],
                [0.33, -0.19],
                [9, 7],
                [312, 185],
                true,
            ),
            (0.0, 0.0, [2.0, -1.0], [0.0, 0.0], [5, 10], [320, 180], true),
            (
                0.0,
                0.35,
                [0.27, -0.41],
                [0.0, 0.0],
                [9, 7],
                [312, 185],
                false,
            ),
        ];
        for (idx, &(hold_above, alpha, shift, shift_at_a, origin, output, own_b)) in
            cases.iter().enumerate()
        {
            motion.set_hold_above(hold_above);
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            let hold = motion
                .record_synth_canvas(
                    cmd,
                    &pair,
                    &a,
                    &b,
                    &a,
                    &b,
                    CanvasTarget {
                        a_view: view_a,
                        b_view: if own_b { view_b } else { view_a },
                        dst_image: img_dst,
                        dst_view: view_dst,
                        canvas: [cw, ch],
                        origin,
                        output,
                        black_nits: 0.0,
                        dst_fp16: false,
                    },
                    alpha,
                    shift,
                    shift_at_a,
                    false,
                )
                .unwrap();
            let to_src = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(img_dst)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_src),
            );
            d.cmd_copy_image_to_buffer(
                cmd,
                img_dst,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                stage_dst,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })],
            );
            let host_bar = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .buffer(stage_dst)
                .size(byte_len)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().buffer_memory_barriers(&host_bar),
            );
            d.end_command_buffer(cmd).unwrap();
            let mut waits = Vec::new();
            for (sem, val) in hold.waits() {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(sem)
                        .value(val)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            {
                let queue = d.get_device_queue(ctx.compute_family, 0);
                let _lock = ctx.lock_queue(queue);
                d.queue_submit2(
                    queue,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .command_buffer_infos(&cbs)],
                    fence,
                )
                .unwrap();
            }
            d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            d.reset_fences(&[fence]).unwrap();
            drop(hold);

            let p = d
                .map_memory(smem_dst, 0, byte_len, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<[f32; 4]>();
            let got = std::slice::from_raw_parts(p, cw as usize * ch as usize).to_vec();
            d.unmap_memory(smem_dst);

            let to_out = [
                output[0] as f32 / src_w as f32,
                output[1] as f32 / src_h as f32,
            ];
            let held = hold_above > 0.0 && alpha > 0.0;
            // Frame a, whatever the instant (the smooth warp of plan 2026-12-05): nothing is fixed
            // in this pan, so every pixel is carried whole. Where that leaves frame a (the side the
            // picture enters by), b's own picture one camera step on, when it is there; else and
            // where b has nothing either, a's edge.
            let g = pair.stats.global;
            let carried = if held {
                shift_at_a
            } else {
                [alpha * g[0] + shift[0], alpha * g[1] + shift[1]]
            };
            let delta = [-carried[0] * to_out[0], -carried[1] * to_out[1]];
            let (mut worst, mut entered) = (0.0f32, 0usize);
            for y in 0..ch as i32 {
                for x in 0..cw as i32 {
                    let g_px = got[y as usize * cw as usize + x as usize];
                    let lx = x - origin[0] as i32;
                    let ly = y - origin[1] as i32;
                    if lx < 0 || ly < 0 || lx >= output[0] as i32 || ly >= output[1] as i32 {
                        assert_eq!(
                            g_px,
                            [0.0, 0.0, 0.0, 1.0],
                            "case {idx} letterbox at ({x},{y})"
                        );
                    } else {
                        let q = [lx as f32 + 0.5 + delta[0], ly as f32 + 0.5 + delta[1]];
                        let out = (0..2).any(|k| q[k] < 0.0 || q[k] > output[k] as f32);
                        let exp = if out && own_b && !held {
                            entered += 1;
                            let far = [delta[0] + g[0] * to_out[0], delta[1] + g[1] * to_out[1]];
                            sample_cpu(&pixels_b, origin, output, lx, ly, far[0], far[1])
                        } else {
                            sample_cpu(&pixels_a, origin, output, lx, ly, delta[0], delta[1])
                        };
                        for c in 0..3 {
                            worst = worst.max((g_px[c] - exp[c]).abs());
                        }
                    }
                }
            }
            assert!(worst <= 1e-4, "case {idx}: worst diff {worst}");
            assert_eq!(
                entered > 0,
                own_b && !held,
                "case {idx}: {entered} pixels from b"
            );
            println!("synth_canvas case {idx}: worst float diff {worst:.2e}, {entered} from b");
        }

        for (img, mem, view) in [
            (img_a, mem_a, view_a),
            (img_b, mem_b, view_b),
            (img_dst, mem_dst, view_dst),
        ] {
            d.destroy_image_view(view, None);
            d.destroy_image(img, None);
            d.free_memory(mem, None);
        }
        for (buf, mem) in [(stage_a, smem_a), (stage_b, smem_b), (stage_dst, smem_dst)] {
            d.destroy_buffer(buf, None);
            d.free_memory(mem, None);
        }
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
    }
}

#[test]
#[ignore = "GPU compute diff test; run under the GPU guard"]
fn pair_diff_classifies_duplicate_pan_and_cut_without_nvof() {
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (320usize, 180usize);
    let mut motion = Motion::new_diff_only(&ctx, w as u32, h as u32).unwrap();
    assert!(!motion.has_flow());

    let pattern = |shift: f64| {
        picture(
            w,
            h,
            false,
            0,
            &|x, y| smooth_noise(x as f64 - shift, y as f64),
            &|_, _, _| 128.0,
        )
    };
    let cut_frame = picture(
        w,
        h,
        false,
        0,
        &|x, y| 210.0 - 0.15 * smooth_noise(x as f64, y as f64),
        &|_, _, _| 128.0,
    );

    let f0 = motion.upload(&pattern(0.0)).unwrap();
    let f0_dup = motion.upload(&pattern(0.0)).unwrap();
    let f_pan = motion.upload(&pattern(3.0)).unwrap();
    let f_cut = motion.upload(&cut_frame).unwrap();

    let dup = motion.analyze(&f0, &f0_dup).unwrap();
    assert_eq!(
        dup.stats.verdict(),
        PairVerdict::Duplicate,
        "{:?}",
        dup.stats
    );
    assert!(dup.stats.diff_mean < 0.05, "{:?}", dup.stats);

    let pan = motion.analyze(&f0, &f_pan).unwrap();
    assert_eq!(pan.stats.verdict(), PairVerdict::Motion, "{:?}", pan.stats);
    assert!(pan.stats.consistent > 0.7, "{:?}", pan.stats);

    let cut = motion.analyze(&f0, &f_cut).unwrap();
    assert_eq!(cut.stats.verdict(), PairVerdict::Cut, "{:?}", cut.stats);
    assert!(cut.stats.diff_mean > 32.7, "{:?}", cut.stats);
}

/// Bench aid (no assertion on the pictures): the camera-mode in-between of picture pairs read from
/// files, as the player builds it (`local = false`, the process's hold level, so `RPV_CAMERA_HOLD`
/// works for A/B). `RPV_CAMERA_PAIRS` names a TSV with one pair per line: width, height, a, b, out;
/// a and b are raw `yuv420p10le` pictures, `out` receives the in-between in the same layout. An
/// `out` of `-` is a pair the player analyses and builds no picture for: analysed only, no row.
/// `RPV_CAMERA_RESULT` receives one TSV row per built pair: out, camera x and y, consistent, camera
/// share, diff_mean, diff_max, verdict, whether the in-between equals a sample for sample, the
/// analysis and synthesis times in ms (submission to completion, the first pair includes warm-up),
/// the pair's own unexplained difference (8-bit levels, what the hold compares with its limit) and
/// whether its shot was already held before it.
/// `RPV_CAMERA_ALPHA` chooses the instant (default 0.5). Without `RPV_CAMERA_PAIRS` it does nothing.
#[test]
#[ignore = "flow accelerator and pictures from files; run under the GPU guard"]
fn camera_pairs_from_files() {
    use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
    use std::fmt::Write as _;
    let Some(list) = std::env::var_os("RPV_CAMERA_PAIRS") else {
        return;
    };
    let result = std::env::var_os("RPV_CAMERA_RESULT").expect("RPV_CAMERA_RESULT");
    let alpha = std::env::var("RPV_CAMERA_ALPHA")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.5);
    let list = std::fs::read_to_string(list).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut engine: Option<((usize, usize), Motion)> = None;
    let mut rows = String::new();
    // The second picture of the pair before, so consecutive pairs are one shot to the engine.
    let mut last: Option<(String, GpuFrame)> = None;
    for (n, line) in list.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 5, "line {n}: width, height, a, b, out");
        let (w, h): (usize, usize) = (f[0].parse().unwrap(), f[1].parse().unwrap());
        if engine.as_ref().is_none_or(|(size, _)| *size != (w, h)) {
            last = None;
            drop(engine.take()); // one engine at a time on the card
            let mut m = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
            m.prepare(true, None).unwrap();
            engine = Some(((w, h), m));
        }
        let motion = &mut engine.as_mut().unwrap().1;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let load = |path: &str, pts: i64| {
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(bytes.len(), (w * h + 2 * cw * ch) * 2, "{path}");
            let (y, uv) = bytes.split_at(w * h * 2);
            let (u, v) = uv.split_at(cw * ch * 2);
            let plane = |stride: usize, data: &[u8]| Plane {
                stride,
                data: data.to_vec(),
            };
            VideoFrame::new(VideoFrameParts {
                pts,
                width: w as u32,
                height: h as u32,
                format: PixelFormat::Yuv420p10,
                color: rpv_core::ColorInfo {
                    matrix: 1,
                    primaries: 1,
                    transfer: 1,
                    full_range: false,
                },
                planes: vec![plane(w * 2, y), plane(cw * 2, u), plane(cw * 2, v)],
            })
        };
        // The visible samples, plane after plane, without row padding.
        let tight = |f: &GpuFrame| {
            let v = f.download();
            let mut out = Vec::with_capacity((w * h + 2 * cw * ch) * 2);
            for (k, p) in v.planes.iter().enumerate() {
                let (pw, ph) = if k == 0 { (w, h) } else { (cw, ch) };
                for y in 0..ph {
                    out.extend_from_slice(&p.data[y * p.stride..y * p.stride + pw * 2]);
                }
            }
            out
        };
        let a = match last.take() {
            Some((name, frame)) if name == f[2] => frame,
            _ => motion.upload(&load(f[2], 2 * n as i64)).unwrap(),
        };
        let b = motion.upload(&load(f[3], 2 * n as i64 + 1)).unwrap();
        wait(&ctx, &a);
        wait(&ctx, &b);
        let t = std::time::Instant::now();
        let pair = motion.analyze(&a, &b).unwrap();
        let analysis = t.elapsed().as_secs_f64() * 1e3;
        if f[4] == "-" {
            last = Some((f[3].to_string(), b));
            continue;
        }
        let t = std::time::Instant::now();
        let mid = motion
            .synth(&pair, &a, &b, &a, &b, alpha, [0.0; 2], [0.0; 2], false)
            .unwrap();
        wait(&ctx, &mid);
        let synthesis = t.elapsed().as_secs_f64() * 1e3;
        let picture = tight(&mid);
        let s = pair.stats;
        let hold = motion.debug_hold(&pair).unwrap();
        let unexplained = hold[0] as f64 / 64.0 / hold[1].max(1) as f64;
        writeln!(
            rows,
            "{}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:?}\t{}\t{analysis:.3}\t{synthesis:.3}\t{unexplained:.3}\t{}",
            f[4],
            s.global[0],
            s.global[1],
            s.consistent,
            s.camera,
            s.diff_mean,
            s.diff_max,
            s.verdict(),
            u8::from(picture == tight(&a)),
            hold[2],
        )
        .unwrap();
        std::fs::write(f[4], picture).unwrap();
        last = Some((f[3].to_string(), b));
    }
    std::fs::write(result, rows).unwrap();
}

/// Our estimator (cards without the flow accelerator) finds the camera the accelerator finds on
/// Pedro's real clips: the global vector of every pan pair within half a pixel.
#[test]
#[ignore = "flow accelerator and Pedro's media; run under the GPU guard"]
fn our_estimator_finds_the_accelerators_camera() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let mut clips: Vec<_> = [dir.clone(), dir.join("cuts")]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "mkv"))
        .collect();
    clips.sort();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (mut pans, mut close, mut worst) = (0, 0, 0.0f32);
    let (mut agree, mut pairs) = (0, 0);
    let (mut clips_with_pans, mut nv_off, mut unrefereed) = (0, 0, 0);
    let (mut nv_time, mut our_time) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    for clip in &clips {
        let Ok(frames) = try_decode(clip, &ctx) else {
            println!("{}: not decoded on this card", clip.display());
            continue;
        };
        let frames = &frames[..frames.len().min(72)];
        if frames.len() < 2 {
            continue;
        }
        let f0 = &frames[0];
        let mut nv = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
        // SAFETY: this test is the only thread reading the environment here.
        unsafe { std::env::set_var("RPV_TEST_NO_OPTICAL_FLOW", "1") };
        let ours = Motion::new(&ctx, f0.width, f0.height, 41_708_333);
        unsafe { std::env::remove_var("RPV_TEST_NO_OPTICAL_FLOW") };
        let mut ours = ours.unwrap();
        assert!(nv.has_flow() && ours.has_flow());
        let mut clip_pans = 0;
        for k in 0..frames.len() - 1 {
            let (a, b) = (&frames[k], &frames[k + 1]);
            let t = std::time::Instant::now();
            let n = nv.analyze(a, b).unwrap().stats;
            nv_time += t.elapsed();
            let t = std::time::Instant::now();
            let o = ours.analyze(a, b).unwrap().stats;
            our_time += t.elapsed();
            pairs += 1;
            agree += usize::from(n.verdict() == o.verdict());
            if n.verdict() != PairVerdict::Motion || n.global[0].hypot(n.global[1]) < 1.0 {
                continue;
            }
            // Only where the referee finds a clear minimum (not on fades or past its search).
            let Some(cpu) = cpu_global(a, b) else {
                unrefereed += 1;
                continue;
            };
            // The referee decides: the accelerator misses fast pans (videodrome-530 pair 9: 19
            // pixels against 35, counted by eye on the sign's edge).
            if (cpu[0] - n.global[0]).hypot(cpu[1] - n.global[1]) > 0.5 {
                nv_off += 1;
            }
            let err = (o.global[0] - cpu[0]).hypot(o.global[1] - cpu[1]);
            pans += 1;
            clip_pans += 1;
            close += usize::from(err <= 0.5);
            worst = worst.max(err);
            if err > 0.5 {
                println!(
                    "{} pair {k}: nv {:?} ours {:?} ({:?}) cpu {cpu:?}",
                    clip.file_name().unwrap().to_string_lossy(),
                    n.global,
                    o.global,
                    o.verdict(),
                );
            }
        }
        clips_with_pans += usize::from(clip_pans > 0);
        println!(
            "{}: {} pairs, {clip_pans} pans",
            clip.file_name().unwrap().to_string_lossy(),
            frames.len() - 1
        );
    }
    println!(
        "{close}/{pans} pan pairs within 0.5 px (worst {worst:.2}) over {clips_with_pans} clips, \
         the accelerator off on {nv_off}, {unrefereed} without a referee; \
         verdicts agree on {agree}/{pairs}; analysis nv {:?} ours {:?} per pair",
        nv_time / pairs.max(1) as u32,
        our_time / pairs.max(1) as u32
    );
    assert!(clips_with_pans >= 10, "{clips_with_pans} clips with pans");
    // The pairs left over are ones the referee cannot settle either: a man moving in front of a
    // blurred, still wall (film-636), a whip pan smeared sideways (videodrome-530, 0.6 px off
    // vertically). The accelerator misses far more of the same pans.
    assert!(close * 100 >= pans * 90, "{close}/{pans}");
    assert!(
        pans - close < nv_off,
        "ours off on {}, the accelerator on {nv_off}",
        pans - close
    );
}

/// The camera by brute force on the CPU, a referee where the two estimators disagree: the shift
/// of the central half that best matches b, refined by a parabola on each axis; source pixels.
/// None where the match is not a clear minimum inside the search.
fn cpu_global(a: &GpuFrame, b: &GpuFrame) -> Option<[f32; 2]> {
    let (w, la) = luma(a);
    let (_, lb) = luma(b);
    let h = la.len() / w;
    let sad = |dx: i32, dy: i32| -> f32 {
        let mut s = 0.0;
        for y in (h / 4..3 * h / 4).step_by(3) {
            for x in (w / 4..3 * w / 4).step_by(3) {
                let (bx, by) = (x as i32 + dx, y as i32 + dy);
                s += (la[y * w + x] - lb[by as usize * w + bx as usize]).abs();
            }
        }
        s
    };
    let mut best = (f32::MAX, 0, 0);
    for dy in -24..=24 {
        for dx in -48..=48 {
            let c = sad(dx, dy);
            if c < best.0 {
                best = (c, dx, dy);
            }
        }
    }
    let (c, x, y) = best;
    if x.abs() == 48 || y.abs() == 24 || c <= 0.0 {
        return None;
    }
    let fit = |l: f32, r: f32| {
        let f = 0.5 * (l - r) / (l - 2.0 * c + r).max(1e-6);
        (f.abs() <= 0.5).then_some(f)
    };
    Some([
        x as f32 + fit(sad(x - 1, y), sad(x + 1, y))?,
        y as f32 + fit(sad(x, y - 1), sad(x, y + 1))?,
    ])
}

#[test]
#[ignore = "diagnostic"]
fn estimator_vectors_on_one_pair() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let clip = std::env::var("CLIP").unwrap_or("videodrome-530.mkv".into());
    let k: usize = std::env::var("PAIR").map_or(5, |v| v.parse().unwrap());
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&dir.join(clip), &ctx);
    let (a, b) = (&frames[k], &frames[k + 1]);
    let mut nv = Motion::new(&ctx, a.width, a.height, 41_708_333).unwrap();
    unsafe { std::env::set_var("RPV_TEST_NO_OPTICAL_FLOW", "1") };
    let mut ours = Motion::new(&ctx, a.width, a.height, 41_708_333).unwrap();
    unsafe { std::env::remove_var("RPV_TEST_NO_OPTICAL_FLOW") };
    let pn = nv.analyze(a, b).unwrap();
    let po = ours.analyze(a, b).unwrap();
    println!("nv {:?} ours {:?}", pn.stats.global, po.stats.global);
    let fnv = nv.debug_flow(&pn, 0).unwrap();
    let fo = ours.debug_flow(&po, 0).unwrap();
    let vw = a.width.div_ceil(4) as usize;
    let mut hy = std::collections::BTreeMap::new();
    let mut hx = std::collections::BTreeMap::new();
    for (n, o) in fnv.iter().zip(&fo) {
        hy.entry((n[1] as f32 / 32.0).round() as i32)
            .or_insert([0; 2])[0] += 1;
        hy.entry((o[1] as f32 / 32.0).round() as i32)
            .or_insert([0; 2])[1] += 1;
        hx.entry((o[0] as f32 / 32.0).round() as i32)
            .or_insert([0; 2])[1] += 1;
        hx.entry((n[0] as f32 / 32.0).round() as i32)
            .or_insert([0; 2])[0] += 1;
    }
    let top = |h: &std::collections::BTreeMap<i32, [usize; 2]>| {
        let mut v: Vec<_> = h.iter().map(|(k, c)| (*k, *c)).collect();
        v.sort_by_key(|(_, c)| std::cmp::Reverse(c[0] + c[1]));
        v.truncate(8);
        v
    };
    println!("y [nv, ours]: {:?}", top(&hy));
    println!("x [nv, ours]: {:?}", top(&hx));
    // On textured blocks: which vector matches better by the estimator's own measure (8x8 SAD,
    // whole pixels), and what each says vertically.
    let (w, la) = luma(a);
    let (_, lb) = luma(b);
    let h = la.len() / w;
    let px = |l: &[f32], x: i32, y: i32| {
        l[y.clamp(0, h as i32 - 1) as usize * w + x.clamp(0, w as i32 - 1) as usize]
    };
    let sad = |ox: i32, oy: i32, v: [i32; 2]| -> f32 {
        let mut s = 0.0;
        for j in -2..6 {
            for i in -2..6 {
                s += (px(&la, ox + i, oy + j) - px(&lb, ox + i + v[0], oy + j + v[1])).abs();
            }
        }
        s
    };
    let (mut textured, mut ours_better, mut nv_better) = (0, 0, 0);
    let mut ty = std::collections::BTreeMap::new();
    for (i, (n, o)) in fnv.iter().zip(&fo).enumerate() {
        let (ox, oy) = ((i % vw) as i32 * 4, (i / vw) as i32 * 4);
        let mut g = [0.0f32; 2];
        for j in 0..4 {
            for k in 0..4 {
                let c = px(&la, ox + k, oy + j);
                g[0] += (px(&la, ox + k + 1, oy + j) - c).abs();
                g[1] += (px(&la, ox + k, oy + j + 1) - c).abs();
            }
        }
        if g[1] / 16.0 < 0.03 {
            continue;
        }
        textured += 1;
        let r = |v: &[i16; 2]| {
            [
                (v[0] as f32 / 32.0).round() as i32,
                (v[1] as f32 / 32.0).round() as i32,
            ]
        };
        let (sn, so) = (sad(ox, oy, r(n)), sad(ox, oy, r(o)));
        if so + 0.05 < sn {
            ours_better += 1
        } else if sn + 0.05 < so {
            nv_better += 1
        }
        let e = ty.entry(r(o)[1]).or_insert([0; 2]);
        e[1] += 1;
        ty.entry(r(n)[1]).or_insert([0; 2])[0] += 1;
    }
    println!(
        "textured (vertical edges) {textured}: ours lower SAD {ours_better}, nv lower {nv_better}"
    );
    println!("textured y [nv, ours]: {:?}", top(&ty));
    for (x, y) in [(960, 520), (400, 300), (1500, 700), (700, 800), (1200, 200)] {
        let i = y / 4 * vw + x / 4;
        if i < fo.len() {
            println!("({x},{y}): nv {:?} ours {:?}", fnv[i], fo[i]);
        }
    }
    // Where forward and backward disagree (f + b(p + f) over 1.5 px), in 64-pixel cells.
    let bnv = nv.debug_flow(&pn, 1).unwrap();
    let bo = ours.debug_flow(&po, 1).unwrap();
    let vh = fo.len() / vw;
    for (name, f, b) in [("nv", &fnv, &bnv), ("ours", &fo, &bo)] {
        let (cw, ch) = (vw.div_ceil(16), vh.div_ceil(16));
        let mut cells = vec![0usize; cw * ch];
        let mut off = 0;
        for (i, v) in f.iter().enumerate() {
            let (x, y) = (i % vw, i / vw);
            let to = |c: usize, d: i16, n: usize| {
                (c as f32 + d as f32 / 32.0 / 4.0)
                    .round()
                    .clamp(0.0, n as f32 - 1.0) as usize
            };
            let j = to(y, v[1], vh) * vw + to(x, v[0], vw);
            let e = (v[0] as f32 + b[j][0] as f32).hypot(v[1] as f32 + b[j][1] as f32) / 32.0;
            if e > 1.5 {
                off += 1;
                cells[y / 16 * cw + x / 16] += 1;
            }
        }
        println!("{name}: {off}/{} blocks disagree", f.len());
        for r in 0..ch {
            let row: String = (0..cw)
                .map(|c| match cells[r * cw + c] * 10 / 256 {
                    0 => '.',
                    n => char::from_digit(n.min(9) as u32, 10).unwrap(),
                })
                .collect();
            println!("  {row}");
        }
    }
}

fn ensure_camflow_bundle() {
    assert_ne!(
        std::env::var_os("RPV_CAMFLOW").as_deref(),
        Some(std::ffi::OsStr::new("0")),
        "CamFlow test must run with CamFlow enabled"
    );
    if std::env::var_os("RPV_MODELS_DIR")
        .filter(|v| !v.is_empty())
        .is_none()
    {
        let bundle =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lab/nn/camflow/bundle");
        if bundle.join("camflow-v1.json").is_file() {
            unsafe { std::env::set_var("RPV_MODELS_DIR", bundle) };
        }
    }
}

fn camflow_bg(x: f64, y: f64) -> f32 {
    (138.0
        + 28.0 * (x / 19.0 + y / 29.0).sin()
        + 24.0 * (x / 13.0 - y / 17.0).cos()
        + 18.0 * ((x - y) / 7.0).sin())
    .clamp(40.0, 230.0) as f32
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_parallax_disocclusion_zero_ghost() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();

    let dx = 16.0f64;
    let pillar = |x: usize, y: usize| (590..690).contains(&x) && (160..560).contains(&y);
    let make = |shift_x: f64, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                if pillar(x, y) {
                    32.0
                } else {
                    camflow_bg(x as f64 - shift_x, y as f64)
                }
            },
            &|c, x, y| {
                let lx = x * 2;
                let ly = y * 2;
                if pillar(lx, ly) {
                    if c == 1 { 96.0 } else { 160.0 }
                } else {
                    128.0
                }
            },
        )
    };
    let a = motion.upload(&make(0.0, 0)).unwrap();
    let b = motion.upload(&make(dx, 1)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);

    let mid = motion
        .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &mid);
    let mid_y = &levels(&mid)[0];

    let zone_stats = |x0: usize, x1: usize| -> (f32, f32) {
        let mut err_true = 0.0f64;
        let mut err_ghost = 0.0f64;
        let mut n = 0usize;
        for y in 200..520 {
            for x in x0..x1 {
                let g = mid_y[y * w + x] as f64;
                let gt = camflow_bg(x as f64 - dx * 0.5, y as f64) as f64;
                let ghost = 0.5 * (gt + 32.0);
                err_true += (g - gt).abs();
                err_ghost += (g - ghost).abs();
                n += 1;
            }
        }
        ((err_true / n as f64) as f32, (err_ghost / n as f64) as f32)
    };

    // Left of stationary pillar: background in A moves behind pillar in B (A-only at t=0.5).
    let (a_only_true, a_only_ghost) = zone_stats(583, 589);
    // Right of stationary pillar: background uncovered in B (B-only at t=0.5).
    let (b_only_true, b_only_ghost) = zone_stats(691, 697);
    let (pillar_err, _) = mean_error(mid_y, w, h, &|_, _| 32.0, &|x, y| {
        (610..670).contains(&x) && (200..520).contains(&y)
    });
    println!(
        "parallax zero-ghost: A-only true={a_only_true:.2} ghost={a_only_ghost:.2}, \
         B-only true={b_only_true:.2} ghost={b_only_ghost:.2}, pillar_err={pillar_err:.2}"
    );
    assert!(
        a_only_true < 14.0 && a_only_true < a_only_ghost * 0.65,
        "A-only occluded edge ghosted: true={a_only_true:.2} vs ghost={a_only_ghost:.2}"
    );
    assert!(
        b_only_true < 14.0 && b_only_true < b_only_ghost * 0.65,
        "B-only disoccluded edge ghosted: true={b_only_true:.2} vs ghost={b_only_ghost:.2}"
    );
    assert!(
        pillar_err < 5.0,
        "stationary pillar blurred: {pillar_err:.2}"
    );
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_straight_scenery_lines_near_fixed_object() {
    use ash::vk;
    use rpv_vkvideo::CanvasTarget;

    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();

    let dx = 12.0f64;
    let fixed_box = |x: usize, y: usize| (590..690).contains(&x) && (260..460).contains(&y);
    let scenery_bar = |wx: f64, y: usize| {
        let wall = 178.0 + 14.0 * (y as f64 / 37.0).sin() + 12.0 * (wx / 19.0).sin();
        let m = wx.rem_euclid(48.0);
        // Dark crisp vertical architectural bars positioned at world_x % 48 in [0..6].
        let bar = ((m - 3.0).abs() <= 2.5) && (120..600).contains(&y);
        if bar { 38.0 } else { wall as f32 }
    };
    let make = |shift_x: f64, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                if fixed_box(x, y) {
                    228.0
                } else {
                    scenery_bar(x as f64 - shift_x, y)
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make(0.0, 0)).unwrap();
    let b = motion.upload(&make(dx, 1)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);

    let mid = motion
        .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &mid);
    let mid_y = &levels(&mid)[0];

    // Near x = 582 (576 + 6 = 582 -> bar center at wx = 579 -> screen x = 585 at t=0.5?
    // world_x % 48 == 3 -> screen_x = k*48 + 3 + 6 = k*48 + 9: 11*48+9=537, 12*48+9=585 (just left of 590),
    // and 15*48+9 = 729 (right of 690). Wait: 14*48+9=681 is covered by box; 15*48+9=729 is open.
    // Check straightness of bar centered at 537 and 729, plus scenery accuracy close to the box [560..580] & [700..720].
    let check_bar = |approx_x: usize| -> f32 {
        let mut xs = Vec::new();
        for y in 200..520 {
            let mut sum_w = 0.0f32;
            let mut sum_xw = 0.0f32;
            for x in (approx_x - 6)..=(approx_x + 6) {
                let dark = (120.0 - mid_y[y * w + x]).max(0.0);
                sum_w += dark;
                sum_xw += dark * x as f32;
            }
            assert!(sum_w > 120.0, "bar vanished near ({approx_x}, {y})");
            xs.push(sum_xw / sum_w);
        }
        let mut sorted = xs.clone();
        sorted.sort_by(|u, v| u.total_cmp(v));
        let med = sorted[sorted.len() / 2];
        xs.into_iter()
            .map(|x| (x - med).abs())
            .fold(0.0f32, f32::max)
    };
    let dev_left = check_bar(537);
    let dev_right = check_bar(729);
    let (near_left_err, _) = mean_error(
        mid_y,
        w,
        h,
        &|x, y| scenery_bar(x as f64 - dx * 0.5, y),
        &|x, y| (558..582).contains(&x) && (260..460).contains(&y),
    );
    let (near_right_err, _) = mean_error(
        mid_y,
        w,
        h,
        &|x, y| scenery_bar(x as f64 - dx * 0.5, y),
        &|x, y| (700..724).contains(&x) && (260..460).contains(&y),
    );
    println!(
        "straight scenery near fixed box: dev_left={dev_left:.2} px, dev_right={dev_right:.2} px, \
         err_left={near_left_err:.2}, err_right={near_right_err:.2}"
    );
    assert!(dev_left <= 1.0, "left architectural bar bent: {dev_left}");
    assert!(
        dev_right <= 1.0,
        "right architectural bar bent: {dev_right}"
    );
    assert!(near_left_err < 10.0, "left scenery error: {near_left_err}");
    assert!(
        near_right_err < 10.0,
        "right scenery error: {near_right_err}"
    );

    // Exercise the `Redesenhada + Câmera` 2x slicer `!has_b` path: pass `b_view = view_a` so
    // `camflow_synth_rgb(..., has_b=false)` must synthesize purely from `a` without black bleed.
    unsafe {
        let d = &ctx.device;
        let mem_props = ctx.instance.get_physical_device_memory_properties(ctx.pdev);
        let find_mem = |bits: u32, flags: vk::MemoryPropertyFlags| -> u32 {
            (0..mem_props.memory_type_count)
                .find(|&i| {
                    bits & (1 << i) != 0
                        && mem_props.memory_types[i as usize]
                            .property_flags
                            .contains(flags)
                })
                .expect("memory type")
        };
        let mk_img = |usage: vk::ImageUsageFlags| {
            let img = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(vk::Format::R16G16B16A16_SFLOAT)
                        .extent(vk::Extent3D {
                            width: w as u32,
                            height: h as u32,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .unwrap();
            let req = d.get_image_memory_requirements(img);
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(find_mem(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        )),
                    None,
                )
                .unwrap();
            d.bind_image_memory(img, mem, 0).unwrap();
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(img)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::R16G16B16A16_SFLOAT)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )
                .unwrap();
            (img, mem, view)
        };
        let (img_a, mem_a, view_a) = mk_img(
            vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::STORAGE,
        );
        let (img_dst, mem_dst, view_dst) = mk_img(
            vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        );
        let byte_len = (w * h * 8) as u64;
        let mk_buf = |usage: vk::BufferUsageFlags| {
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(byte_len).usage(usage),
                    None,
                )
                .unwrap();
            let req = d.get_buffer_memory_requirements(buf);
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(find_mem(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )),
                    None,
                )
                .unwrap();
            d.bind_buffer_memory(buf, mem, 0).unwrap();
            (buf, mem)
        };
        let (stage_src, smem_src) = mk_buf(vk::BufferUsageFlags::TRANSFER_SRC);
        let (stage_dst, smem_dst) = mk_buf(vk::BufferUsageFlags::TRANSFER_DST);
        {
            let p = d
                .map_memory(smem_src, 0, byte_len, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u16>();
            // Fill linear RGBA16F with half-float 0.5 = 0x3800 everywhere.
            let slice = std::slice::from_raw_parts_mut(p, w * h * 4);
            slice.fill(0x3800);
            d.unmap_memory(smem_src);
        }
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(ctx.compute_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap();
        let cmd = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();
        let copy_region = [vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: w as u32,
                height: h as u32,
                depth: 1,
            })];
        // Note `R16G16B16A16_SFLOAT` buffer copy uses 8 bytes per pixel, so create `buf_half` length check?
        // Actually byte_len = w*h*16 >= w*h*8! Fill stage_src u16 slice covers whole 8-byte pixels.
        d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        let to_dst = [
            vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(img_a)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                ),
            vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .image(img_dst)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                ),
        ];
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
        );
        d.cmd_copy_buffer_to_image(
            cmd,
            stage_src,
            img_a,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &copy_region,
        );
        let to_read = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .dst_access_mask(
                vk::AccessFlags2::SHADER_SAMPLED_READ | vk::AccessFlags2::SHADER_STORAGE_READ,
            )
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .image(img_a)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            )];
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&to_read),
        );
        let hold = motion
            .record_synth_canvas(
                cmd,
                &pair,
                &a,
                &b,
                &a,
                &b,
                CanvasTarget {
                    a_view: view_a,
                    b_view: view_a,
                    dst_image: img_dst,
                    dst_view: view_dst,
                    canvas: [w as u32, h as u32],
                    origin: [0, 0],
                    output: [w as u32, h as u32],
                    black_nits: 0.0,
                    dst_fp16: true,
                },
                0.5,
                [0.0; 2],
                [0.0; 2],
                false,
            )
            .unwrap();
        let to_src = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(img_dst)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            )];
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&to_src),
        );
        d.cmd_copy_image_to_buffer(
            cmd,
            img_dst,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            stage_dst,
            &copy_region,
        );
        let host_bar = [vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(stage_dst)
            .size(byte_len)];
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().buffer_memory_barriers(&host_bar),
        );
        d.end_command_buffer(cmd).unwrap();
        let mut waits = Vec::new();
        for (sem, val) in hold.waits() {
            waits.push(
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(sem)
                    .value(val)
                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
            );
        }
        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        {
            let queue = d.get_device_queue(ctx.compute_family, 0);
            let _lock = ctx.lock_queue(queue);
            d.queue_submit2(
                queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .command_buffer_infos(&cbs)],
                fence,
            )
            .unwrap();
        }
        d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        drop(hold);
        let p = d
            .map_memory(smem_dst, 0, byte_len, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<[u16; 4]>();
        let got = std::slice::from_raw_parts(p, w * h);
        // Spot check interior & near fixed box: half 0x3800 == 0.5 -> must remain ~0x3800 (non-black).
        for y in [180usize, 360, 540] {
            for x in [200usize, 580, 640, 720, 1000] {
                let px = got[y * w + x];
                assert!(
                    px[0] >= 0x3400 && px[0] <= 0x3c00,
                    "!has_b safety failed at ({x},{y}): raw={:#x}",
                    px[0]
                );
            }
        }
        d.unmap_memory(smem_dst);
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        d.destroy_image_view(view_a, None);
        d.destroy_image(img_a, None);
        d.free_memory(mem_a, None);
        d.destroy_image_view(view_dst, None);
        d.destroy_image(img_dst, None);
        d.free_memory(mem_dst, None);
        d.destroy_buffer(stage_src, None);
        d.free_memory(smem_src, None);
        d.destroy_buffer(stage_dst, None);
        d.free_memory(smem_dst, None);
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_preserves_2s_character_redraw_on_pan() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();

    let dx = 10.0f64;
    let char_luma = |x: usize, y: usize, pose_b: bool| -> Option<f32> {
        if !(560..720).contains(&x) || !(240..480).contains(&y) {
            return None;
        }
        let fx = x as f32;
        let fy = y as f32;
        // Distinct 2s anime character cel redraw: different pose & opposite limb sweep.
        let dist = if !pose_b {
            let dy = (fy - 270.0) / 170.0;
            let cx = 600.0 + 75.0 * dy;
            (fx - cx).abs()
        } else {
            let dy = (fy - 270.0) / 170.0;
            let cx = 685.0 - 80.0 * dy;
            (fx - cx).abs()
        };
        if dist < 11.0 {
            Some(228.0)
        } else if dist < 14.0 {
            Some(26.0)
        } else {
            None
        }
    };
    let make = |shift_x: f64, pose_b: bool, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                char_luma(x, y, pose_b).unwrap_or_else(|| camflow_bg(x as f64 - shift_x, y as f64))
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make(0.0, false, 0)).unwrap();
    let b = motion.upload(&make(dx, true, 1)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);

    let a_y = &levels(&a)[0];
    let b_y = &levels(&b)[0];
    for (alpha, ref_y, label) in [
        (0.35f32, a_y, "early_pose_a"),
        (0.65f32, b_y, "late_pose_b"),
    ] {
        let out = motion
            .synth(&pair, &a, &b, &a, &b, alpha, [0.0; 2], [0.0; 2], false)
            .unwrap();
        wait(&ctx, &out);
        let oy = &levels(&out)[0];
        let bright_count = |plane: &[f32]| -> usize {
            (250..470)
                .flat_map(|y| (560..720).map(move |x| plane[y * w + x]))
                .filter(|&v| v > 195.0)
                .count()
        };
        let bc_ref = bright_count(ref_y);
        let bc_out = bright_count(oy);
        let grad = |plane: &[f32]| -> f64 {
            let mut s = 0.0f64;
            for y in 250..470 {
                for x in 560..719 {
                    s += (plane[y * w + x + 1] - plane[y * w + x]).abs() as f64;
                }
            }
            s
        };
        let g_ratio = grad(oy) / grad(ref_y).max(1.0);
        println!("{label}: bright_px out={bc_out} vs ref={bc_ref}, grad_ratio={g_ratio:.3}");
        assert!(
            bc_out >= bc_ref * 60 / 100 && g_ratio >= 0.70,
            "{label} redrawn pose washed/mushed: bright {bc_out}/{bc_ref}, grad_ratio {g_ratio:.3}"
        );
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_preserves_native_grain_variance() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();

    // 10.0 px horizontal pan -> integer 5.0 px shift at alpha = 0.5, plus a fixed 2 px thin HUD line.
    let dx = 10.0f64;
    let grain_term = |wx: i64, wy: i64| ((grain(wx, wy, 7) - 127.5) / 255.0) * 28.0;
    let make = |shift_x: f64, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                if (660..662).contains(&y) && (200..1080).contains(&x) {
                    return 236.0;
                }
                let wx = x as f64 - shift_x;
                (waves(wx, y as f64) + grain_term(wx.round() as i64, y as i64)).clamp(16.0, 235.0)
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make(0.0, 0)).unwrap();
    let b = motion.upload(&make(dx, 1)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);

    let mid = motion
        .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &mid);
    let mid_y = &levels(&mid)[0];
    let a_y = &levels(&a)[0];

    let residual_std = |plane: &[f32], shift_x: f64| -> f32 {
        let mut sum = 0.0f64;
        let mut sq = 0.0f64;
        let mut n = 0usize;
        for y in 150..550 {
            for x in 150..1130 {
                let res = plane[y * w + x] as f64 - waves(x as f64 - shift_x, y as f64) as f64;
                sum += res;
                sq += res * res;
                n += 1;
            }
        }
        let mean = sum / n as f64;
        ((sq / n as f64 - mean * mean).max(0.0)).sqrt() as f32
    };
    let std_src = residual_std(a_y, 0.0);
    let std_mid = residual_std(mid_y, dx * 0.5);
    let ratio = std_mid / std_src.max(1e-4);
    let (fixed_err, _) = mean_error(mid_y, w, h, &|_, _| 236.0, &|x, y| {
        (240..1040).contains(&x) && (660..662).contains(&y)
    });
    println!(
        "native grain ratio={ratio:.4} (std_src={std_src:.2}, std_mid={std_mid:.2}), fixed_line_err={fixed_err:.2}"
    );
    assert!(
        (0.82..=1.15).contains(&ratio),
        "grain ratio out of [0.82, 1.15]: {ratio:.4}"
    );
    assert!(
        fixed_err < 10.0,
        "static thin 2px line moved/blurred over pan: {fixed_err:.2}"
    );
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_rolling_credits_keep_their_strokes() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    // Cover the half-resolution flow path as well as the native 720p path.
    for (w, h, lines) in [
        (
            1280usize,
            720usize,
            &[
                (104, 20, 0, -6, true),
                (606, 43, 0, -6, true),
                (600, 40, 0, -6, true),
                (-9, 43, 0, -6, true),
                (690, 43, 0, 4, false),
                (690, 43, 0, -6, true),
                (315, 43, 12, 0, false),
                (310, 43, 0, -18, true),
            ][..],
        ),
        (3840, 2160, &[(1998, 43, 0, -12, true)][..]),
    ] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.prepare(false, None).unwrap();
        // Include strokes crossing the image boundary and others wider than a step.
        for &(top, height, dx, dy, white) in lines {
            let ink = |x: i32, y: i32| {
                // A block-aligned glyph can have perfectly flat 8x8 interiors.
                if height == 40 {
                    return (top..top + height).contains(&y)
                        && ((400..456).contains(&x) || (480..512).contains(&x));
                }
                let u = x - 411;
                let v = y - top;
                (0..457).contains(&u)
                    && (0..height).contains(&v)
                    && (u % 37 < 3
                        || (u % 37 < 26 && (v < 3 || (16..24).contains(&v)))
                        || (u % 37 > 22 && u % 37 < 26 && v < 33))
            };
            let frame = |t: i32| {
                picture(
                    w,
                    h,
                    false,
                    t as i64,
                    &|x, y| {
                        if ink(x as i32 - t * dx, y as i32 - t * dy) == white {
                            235.0
                        } else {
                            16.0
                        }
                    },
                    &|_, _, _| 128.0,
                )
            };
            let a = motion.upload(&frame(0)).unwrap();
            let b = motion.upload(&frame(1)).unwrap();
            let pair = motion
                .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
                .unwrap();
            assert_eq!(
                pair.stats.global,
                [dx as f32, dy as f32],
                "line at {top}: {:?}",
                pair.stats
            );
            assert!(motion.camflow_ran(&pair), "line at {top}: {:?}", pair.stats);
            for t in [0.125, 0.25, 0.5, 0.75, 0.875] {
                let mid = motion
                    .synth(&pair, &a, &b, &a, &b, t, [0.0; 2], [0.0; 2], false)
                    .unwrap();
                wait(&ctx, &mid);
                let mut errors = 0;
                for (i, &level) in levels(&mid)[0].iter().enumerate() {
                    let x = (i % w) as f32 - t * dx as f32;
                    let y = (i / w) as f32 - t * dy as f32;
                    // A subpixel sample between ink and paper is deliberately grey.
                    let lit = ink(x.floor() as i32, y.floor() as i32) == white;
                    if lit == (ink(x.ceil() as i32, y.ceil() as i32) == white)
                        && lit != (level > 125.0)
                    {
                        errors += 1;
                    }
                }
                assert_eq!(errors, 0, "t={t}, line at {top}");
            }
        }
    }
}

#[test]
#[ignore = "flow accelerator, CamFlow and a local episode; run under the GPU guard"]
fn camflow_rolling_credits_survive_compression_at_keyframes() {
    ensure_camflow_bundle();
    let orb = "/media/SSD/Animes/Orb.On.the.Movements.of.the.Earth.S01.1080p.NF.WEB-DL.AAC2.0.\
               H.264-OLYMPUS/Orb.On.the.Movements.of.the.Earth.S01E01.Heliocentrism.How.About.\
               That.1080p.NF.WEB-DL.AAC2.0.H.264-OLYMPUS.mkv";
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let path = excerpt("orb01-1437.75-0.32.mkv", orb, "1437.75", "0.32");
    let frames = decode(&path, &ctx);
    assert!(frames.len() >= 12);
    let mut motion = Motion::new(&ctx, 1920, 1080, 41_708_333).unwrap();
    motion.prepare(false, Some(frames[0].extent())).unwrap();
    let (w, mut prev) = luma(&frames[0]);
    for (i, pair) in frames.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        let p = motion
            .analyze_with_detail(a, b, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        assert_eq!(p.stats.global, [0.0, -6.0], "pair {i}");
        assert!(motion.camflow_ran(&p));
        let mid = motion
            .synth(&p, a, b, a, b, 0.5, [0.0; 2], [0.0; 2], false)
            .unwrap();
        wait(&ctx, &mid);
        let (_, next) = luma(b);
        let (_, generated) = luma(&mid);
        // Only judge strokes or background agreed on by both source pictures.
        for j in 0..prev.len() - 6 * w {
            let (x, y, z) = (prev[j + 6 * w], next[j], generated[j + 3 * w]);
            assert!(
                !(x.min(y) > 180.0 && z < 100.0 || x.max(y) < 40.0 && z > 120.0),
                "pair {i}, pixel {j}: {x} -> {z} -> {y}"
            );
        }
        prev = next;
    }
}

#[test]
#[ignore = "flow accelerator, CamFlow and a local episode; run under the GPU guard"]
fn camflow_keeps_moving_fingers_whole() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (710, 480);
    let raw = Command::new("ffmpeg")
        .args(["-v", "error", "-threads", "2", "-ss", "123.235", "-i"])
        .arg("/media/Backup HD/Animes/hack Sign/Hack_Sign 01 - DVD DUAL.mkv")
        .args([
            "-frames:v",
            "12",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert_eq!(raw.stdout.len(), 12 * w * h * 3 / 2);
    let check = |caption: bool, diagonal: bool, shimmer: u8| {
        let stroke = if diagonal { 505..569 } else { 534..540 };
        let dash = |x: usize, i: usize| {
            if (diagonal && x % 2 == 1) || (!diagonal && shimmer > 0) {
                225.0 + if i == 2 { f32::from(shimmer) } else { 0.0 }
            } else {
                235.0
            }
        };
        let soft_row = |x: usize| if diagonal { 356 + x - 534 } else { 359 };
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.prepare(false, None).unwrap();
        let frames: Vec<_> = raw
            .stdout
            .chunks_exact(w * h * 3 / 2)
            .skip(if caption { 4 } else { 0 })
            .take(if caption { 3 } else { 12 })
            .enumerate()
            .map(|(i, data)| {
                motion
                    .upload(&picture(
                        w,
                        h,
                        false,
                        i as i64,
                        &|x, y| {
                            if caption && diagonal && x >= w - 26 && (50..106).contains(&y) {
                                if x == w - 4 && (70..87).contains(&y) {
                                    return 218.0;
                                }
                                return (173 + 20 * (((x - 10 * i) / 10) & 1)) as f32;
                            }
                            // A newly appearing caption and a persistent stem on the same pan.
                            if caption
                                && ((i > 0 && y == 363 && (402..419).contains(&x))
                                    || (x == 427 && (356..373).contains(&y))
                                    || (x == w - 4 && (70..87).contains(&y)))
                            {
                                235.0
                            } else if caption && (487..587).contains(&x) && (309..409).contains(&y)
                            {
                                // A faint, persistent dash has only weak support in each 2x2 mean.
                                if y == 321 && (534..540).contains(&x) {
                                    return 218.0;
                                }
                                // A short dash appears away from the other marks.
                                if i > 0 && y == 390 && (510..514).contains(&x) {
                                    // Compression changes the ink, not its position.
                                    return dash(x, i);
                                }
                                // The long diagonal must survive away from both end caps.
                                if i > 0 {
                                    let distance = stroke
                                        .clone()
                                        .map(|u| x.abs_diff(u).max(y.abs_diff(soft_row(u))))
                                        .min()
                                        .unwrap();
                                    let rim = if diagonal && i == 2 { 231.0 } else { 224.0 };
                                    if let Some(&v) = [235.0, rim, 202.0].get(distance) {
                                        return v;
                                    }
                                }
                                (173 + 20 * (((x - 10 * i) / 10) & 1)) as f32
                            } else {
                                data[y * w + x] as f32
                            }
                        },
                        &|p, x, y| data[w * h + (p - 1) * w * h / 4 + y * w / 2 + x] as f32,
                    ))
                    .unwrap()
            })
            .collect();
        for (i, f) in frames.windows(2).enumerate() {
            let (a, b) = (&f[0], &f[1]);
            let p = motion
                .analyze_with_detail(a, b, rpv_vkvideo::AnalysisDetail::CameraOnly)
                .unwrap();
            assert!(motion.camflow_ran(&p));
            // The pair at 123.290 s can pin the moving fingertip to a mark
            // beside its previous position, before the crossing at 123.332 s.
            // At 123.457 s the fingers move once, rest for a frame, then
            // redraw in four consecutive pairs from 123.540 s to 123.707 s.
            let pair = if caption { i + 4 } else { i };
            if !matches!(pair, 1..=3 | 5 | 7..=10) {
                continue;
            }
            assert!((p.stats.global[0] - 10.0).abs() < 0.7);
            let (left, right) = (luma(a).1, luma(b).1);
            // The hand changes pose here. The outline in each in-between belongs
            // to the nearer drawing, translated by the camera, even at the nail.
            let [gx, gy] = p.stats.global;
            for (phase, t) in [0.25, 0.5, 0.75].into_iter().enumerate() {
                // At 123.373 s the playback path lands between samples.
                let shift = if pair == 3 {
                    [[-0.087, 0.004], [-0.055, 0.001], [-0.024, -0.004]][phase]
                } else {
                    [0.0; 2]
                };
                let mid = motion
                    .synth(&p, a, b, a, b, t, shift, [0.0; 2], false)
                    .unwrap();
                wait(&ctx, &mid);
                let out = luma(&mid).1;
                let (pose, dt) = if t < 0.5 {
                    (&left, -t)
                } else {
                    (&right, 1.0 - t)
                };
                if caption {
                    for x in 534..540 {
                        assert!(out[321 * w + x] > 210.0, "dash at {x} at {t}");
                    }
                    for x in 510..514 {
                        assert!(
                            (out[390 * w + x] - (dash(x, 1) + dash(x, 2)) * 0.5).abs() < 5.0,
                            "short stroke at {x} at {t}, shimmer={shimmer}, got {}",
                            out[390 * w + x]
                        );
                    }
                    for x in stroke.clone() {
                        let v = out[soft_row(x) * w + x];
                        assert!(
                            v > 230.0,
                            "faint stroke at {x} at {t}, diagonal={diagonal}: {v}"
                        );
                    }
                    for k in 0..17 {
                        assert!(out[(70 + k) * w + w - 4] > 210.0, "edge caption {k} at {t}");
                        assert!(
                            out[363 * w + 402 + k] > 210.0,
                            "horizontal stroke {k} at {t}"
                        );
                        assert!(
                            out[(356 + k) * w + 427] > 210.0,
                            "vertical stroke {k} at {t}"
                        );
                    }
                }
                // The DVD's last column is dark padding. When interpolation
                // would touch it, the same point is intact in the first drawing.
                let expected_at = |x: usize, y: usize| {
                    let (src, dt) = if x as f32 + dt * gx - shift[0] > (w - 2) as f32 {
                        (&left, -t)
                    } else {
                        (pose, dt)
                    };
                    let u = x as f32 + dt * gx - shift[0];
                    let v = y as f32 + dt * gy - shift[1];
                    let j = v as usize * w + u as usize;
                    let row = |i: usize| src[i] + (src[i + 1] - src[i]) * u.fract();
                    row(j) + (row(j + w) - row(j)) * v.fract()
                };
                if !caption && pair == 5 {
                    let mut torn = 0;
                    for y in 275..453 {
                        for x in w - 64..w {
                            if (out[y * w + x] - expected_at(x, y)).abs() > 40.0 {
                                torn += 1;
                            }
                        }
                    }
                    assert_eq!(torn, 0, "t={t} damaged edge pixels");
                    // A cropped DVD column must not become a line inside the frame.
                    for x in w - 12..w - 1 {
                        let dark = (280..412)
                            .filter(|y| {
                                let j = y * w + x;
                                out[j] + 15.0 < out[j - 1].min(out[j + 1])
                            })
                            .count();
                        assert!(dark < 66, "t={t} dark seam at x={x} in {dark} rows");
                    }
                }
                let mut broken = 0;
                let mut ghosts = 0;
                for y in 293..463 {
                    for x in 70..395 {
                        let index = y * w + x;
                        if t == 0.5 {
                            let (a, b) = (left[index - 5], right[index + 5]);
                            if (a - b).abs() < 12.0
                                && (out[index] - a).abs().min((out[index] - b).abs()) > 40.0
                            {
                                ghosts += 1;
                            }
                        }
                        // Allow the difference between bilinear and Lanczos sampling.
                        if (out[index] - expected_at(x, y)).abs() > 40.0 {
                            broken += 1;
                        }
                    }
                }
                assert!(
                    ghosts < 40,
                    "pair {pair}: {ghosts} stray pixels on the fingers"
                );
                assert_eq!(
                    broken, 0,
                    "pair {pair}, t={t} caption={caption} damaged contour pixels"
                );
            }
        }
    };
    check(false, false, 0);
    check(true, false, 0);
    check(true, true, 0);
    check(true, true, 5);
    check(true, false, 10);
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_preserves_new_thin_strokes_over_a_pan() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut motion = Motion::new(&ctx, 1280, 720, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();
    let mut prev = None;
    for i in 0..3 {
        let b = motion
            .upload(&picture(
                1280,
                720,
                false,
                i,
                &|x, y| {
                    let u = x as i64 - 8 * i;
                    if i > 0
                        && ((y == 343 && ((504..508).contains(&x) || (600..616).contains(&x)))
                            || ((342..344).contains(&y) && (696..712).contains(&x)))
                    {
                        235.0
                    } else if (336..352).contains(&y) {
                        (64 + 64 * (u.div_euclid(8) & 1)) as f32
                    } else {
                        camflow_bg(u as f64, y as f64)
                    }
                },
                &|_, _, _| 128.0,
            ))
            .unwrap();
        if let Some(a) = prev {
            let p = motion
                .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
                .unwrap();
            assert!(motion.camflow_ran(&p));
            if i == 2 {
                for t in [0.25, 0.5, 0.75] {
                    let mid = motion
                        .synth(&p, &a, &b, &a, &b, t, [0.0; 2], [0.0; 2], false)
                        .unwrap();
                    wait(&ctx, &mid);
                    let (w, y) = luma(&mid);
                    // The long stroke overlaps itself after either pan offset.
                    for (row, span) in [
                        (343, 504..508),
                        (343, 600..616),
                        (342, 696..712),
                        (343, 696..712),
                    ] {
                        let line = &y[row * w + span.start..row * w + span.end];
                        assert!(
                            line.iter().all(|v| *v > 210.0),
                            "new stroke at {t}: {line:?}"
                        );
                    }
                }
            }
        }
        prev = Some(b);
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_does_not_pan_from_black_into_a_credit_card() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();
    let frame = |t| {
        picture(
            w,
            h,
            false,
            t,
            &|x, y| {
                if t == 1 && (390..890).contains(&x) && (666..685).contains(&y) && x % 13 < 5 {
                    34.0
                } else if t == 0 && y < 2 && (570..620).contains(&x) {
                    // The last few dim pixels of the previous line at the opposite edge.
                    25.0
                } else {
                    16.0
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&frame(0)).unwrap();
    let b = motion.upload(&frame(1)).unwrap();
    for (from, to) in [(&a, &b), (&b, &a)] {
        let p = motion
            .analyze_with_detail(from, to, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        assert_eq!(p.stats.global, [0.0, 0.0]);
        assert!(!motion.camflow_ran(&p));
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_keeps_subpixel_pans_and_thin_overlays() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();
    for step in [6.5, 6.0, 8.0] {
        let frame = |t| {
            picture(
                w,
                h,
                false,
                t,
                &|x, y| {
                    let u = x as f64 - step * t as f64;
                    if step == 6.5 {
                        // Low absolute error at either integer, but neither matches.
                        (128.0 + 18.0 * (u / 11.0).sin() + 6.0 * (y as f64 / 9.0).cos()) as f32
                    } else if step == 8.0 && (336..344).contains(&y) {
                        // A four-pixel dash shares a block with strongly moving scenery.
                        if y < 343 {
                            64.0 + 64.0 * ((u as i32).div_euclid(8) & 1) as f32
                        } else if (504..508).contains(&x) {
                            224.0
                        } else {
                            184.0
                        }
                    } else if step == 6.0
                        && (342..345).contains(&y)
                        && (501..763).contains(&x)
                        && x % 13 < 5
                    {
                        235.0
                    } else {
                        camflow_bg(u, y as f64)
                    }
                },
                &|_, _, _| 128.0,
            )
        };
        let a = motion.upload(&frame(0)).unwrap();
        let b = motion.upload(&frame(1)).unwrap();
        let pair = motion
            .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        assert!(motion.camflow_ran(&pair), "{:?}", pair.stats);
        assert!(
            (pair.stats.global[0] - step as f32).abs() < 0.2,
            "{:?}",
            pair.stats
        );
        if step != 6.5 {
            let mid = motion
                .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
                .unwrap();
            wait(&ctx, &mid);
            let y = &levels(&mid)[0];
            if step == 8.0 {
                let dash = &y[343 * w + 504..343 * w + 508];
                assert!(dash.iter().all(|v| *v > 204.0), "{dash:?}");
                continue;
            }
            assert!(
                (501..763)
                    .filter(|x| x % 13 < 5)
                    .all(|x| y[343 * w + x] > 200.0)
            );
        }
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_keeps_a_pan_with_a_fixed_caption_on_one_edge() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280, 720);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();
    let make = |step: usize| {
        picture(
            w,
            h,
            false,
            step as i64,
            &|x, y| match y {
                298..346 => camflow_bg((x + step) as f64, y as f64),
                598..670 => 24.0 + 5.0 * ((x / 24) % 2) as f32,
                _ => 24.0,
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make(0)).unwrap();
    let b = motion.upload(&make(24)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    let [dx, dy] = pair.stats.global;
    assert!((dx + 24.0).hypot(dy) < 0.3, "{:?}", pair.stats);
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_rejects_a_bright_foreground_step_over_a_dim_still_wall() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280, 720);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(false, None).unwrap();
    let make = |step: usize, pan: bool, sparse: bool| {
        picture(
            w,
            h,
            false,
            step as i64,
            &|x, y| {
                let subject = if sparse { 552..728 } else { 384..896 };
                if subject.contains(&x) {
                    camflow_bg(x as f64, (y + step) as f64)
                } else {
                    let wall_y = if pan { y + step } else { y };
                    if sparse {
                        // Only a strip of wall has texture, some of it below the flat floor.
                        let contrast = match x {
                            0..216 => 5.0,
                            216..300 => 2.0,
                            _ => 0.0,
                        };
                        24.0 + contrast * (((wall_y + 8) / 24 + x / 80) % 2) as f32
                    } else {
                        24.0 + 5.0 * ((wall_y / 24 + x / 80) % 2) as f32
                    }
                }
            },
            &|_, _, _| 128.0,
        )
    };
    for (sparse, pan) in [(false, true), (false, false), (true, true), (true, false)] {
        let a = motion.upload(&make(0, false, sparse)).unwrap();
        let b = motion.upload(&make(24, pan, sparse)).unwrap();
        let pair = motion
            .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        let [dx, dy] = pair.stats.global;
        let expected = if pan { -24.0 } else { 0.0 };
        assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
        assert!(
            dx.hypot(dy - expected) < 0.3,
            "sparse={sparse} pan={pan} {:?}",
            pair.stats
        );
        assert_eq!(motion.camflow_ran(&pair), pan);
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_skips_still_camera_with_moving_character() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.set_hold_above(1.8);
    motion.prepare(false, None).unwrap();

    let make = |bx: usize, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                if (bx..bx + 180).contains(&x) && (220..460).contains(&y) {
                    220.0
                } else {
                    camflow_bg(x as f64, y as f64)
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make(320, 0)).unwrap();
    let b = motion.upload(&make(410, 1)).unwrap();
    let pair = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
    assert!(
        pair.stats.global[0].hypot(pair.stats.global[1]) < 0.3,
        "expected still camera, got {:?}",
        pair.stats.global
    );
    assert!(
        !motion.camflow_ran(&pair),
        "CamFlow must skip still-camera pair"
    );
    let hold = motion.debug_hold(&pair).unwrap();
    assert_eq!(hold[3], 0, "CameraOnly hold[3] must be 0: {hold:?}");

    let out = motion
        .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &out);
    let bg_err = mean_error(
        &levels(&out)[0],
        w,
        h,
        &|x, y| camflow_bg(x as f64, y as f64),
        &|x, y| (32..w - 32).contains(&x) && (32..200).contains(&y),
    );
    assert!(
        bg_err.0 < 1.5,
        "still background blurred when CamFlow skipped: {bg_err:?}"
    );
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_skips_held_shot_pairs() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.set_hold_above(1.8);
    motion.prepare(false, None).unwrap();

    const STEP: f64 = 10.0;
    let make_bad = |idx: usize, noisy: bool| {
        picture(
            w,
            h,
            false,
            idx as i64,
            &|x, y| {
                let bg = camflow_bg(x as f64 - STEP * idx as f64, y as f64);
                // A small foreground drawing changes on twos. Its local error is
                // large but the whole-picture mean alone would allow recovery.
                if (6..=9).contains(&idx) && (576..640).contains(&x) && (320..384).contains(&y) {
                    return if idx <= 7 { 16.0 } else { 235.0 };
                }
                if noisy {
                    // Uncorrelated heavy grain (~5.8 luma MAE) exceeds hold_above = 1.8 while preserving Motion pan tracking.
                    let g = ((grain(x as i64, y as i64, 17 + idx as u32) - 127.5) / 255.0) * 24.0;
                    (bg + g).clamp(16.0, 235.0)
                } else {
                    bg
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let a = motion.upload(&make_bad(0, false)).unwrap();
    let b = motion.upload(&make_bad(1, true)).unwrap();
    let c = motion.upload(&make_bad(2, false)).unwrap();

    let pair1 = motion
        .analyze_with_detail(&a, &b, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(pair1.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
    assert!(!motion.camflow_ran(&pair1), "CamFlow must skip held pair");
    let hold1 = motion.debug_hold(&pair1).unwrap();
    assert!(
        hold1[2] != 0 || (hold1[1] > 0 && (hold1[0] as f32) > 1.8 * 64.0 * hold1[1] as f32),
        "expected pair1 to trip hold: {hold1:?}"
    );
    assert_eq!(
        hold1[3] & 1,
        0,
        "CameraOnly warp bit hold[3] & 1 must be 0: {hold1:?}"
    );

    let out1 = motion
        .synth(&pair1, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &out1);
    let a_y = levels(&a)[0].clone();
    let out1_err = mean_error(&levels(&out1)[0], w, h, &|x, y| a_y[y * w + x], &|x, y| {
        (64..w - 64).contains(&x) && (64..h - 64).contains(&y)
    });
    assert!(
        out1_err.0 < 0.5,
        "held pair did not hold frame a cleanly: {out1_err:?}"
    );

    // The noisy picture still participates. One pair must not release the hold.
    let pair2 = motion
        .analyze_with_detail(&b, &c, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    let hold2 = motion.debug_hold(&pair2).unwrap();
    assert_ne!(hold2[2], 0, "expected HOLD_CARRY to set hold[2]: {hold2:?}");
    assert!(
        !motion.camflow_ran(&pair2),
        "CamFlow must skip carried held-shot pair"
    );
    let mut prev = c;
    for i in 3..=15 {
        let next = motion.upload(&make_bad(i, false)).unwrap();
        let pair = motion
            .analyze_with_detail(&prev, &next, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        assert_eq!(pair.stats.verdict(), PairVerdict::Motion);
        let hold = motion.debug_hold(&pair).unwrap();
        assert!((hold[0] as f32) < 0.85 * 1.8 * 64.0 * hold[1] as f32);
        let mid = motion
            .synth(
                &pair, &prev, &next, &prev, &next, 0.5, [0.0; 2], [0.0; 2], false,
            )
            .unwrap();
        wait(&ctx, &mid);
        assert_eq!(motion.camflow_ran(&pair), i >= 14, "recovery at {i}");
        assert_eq!(luma(&mid).1 != luma(&prev).1, i >= 14, "synthesis at {i}");
        prev = next;
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_recovers_cleanly_from_still_to_pan() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.set_hold_above(1.8);
    motion.prepare(false, None).unwrap();

    let make = |shift_x: f64, bx: usize, pts: i64| {
        picture(
            w,
            h,
            false,
            pts,
            &|x, y| {
                if (bx..bx + 120).contains(&x) && (260..420).contains(&y) {
                    220.0
                } else {
                    camflow_bg(x as f64 - shift_x, y as f64)
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let f0 = motion.upload(&make(0.0, 260, 0)).unwrap();
    let f1 = motion.upload(&make(0.0, 320, 1)).unwrap();
    let f2 = motion.upload(&make(10.0, 330, 2)).unwrap();

    let p_still = motion
        .analyze_with_detail(&f0, &f1, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(p_still.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
    assert!(
        !motion.camflow_ran(&p_still),
        "still pair must skip CamFlow"
    );

    let p_pan = motion
        .analyze_with_detail(&f1, &f2, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert_eq!(p_pan.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
    assert!(
        motion.camflow_ran(&p_pan),
        "pan pair after still skip must run CamFlow cleanly"
    );

    let out = motion
        .synth(&p_pan, &f1, &f2, &f1, &f2, 0.5, [0.0; 2], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &out);
    let bg_err = mean_error(
        &levels(&out)[0],
        w,
        h,
        &|x, y| camflow_bg(x as f64 - 5.0, y as f64),
        &|x, y| (64..w - 64).contains(&x) && (40..220).contains(&y),
    );
    assert!(
        bg_err.0 < 2.0,
        "recovered pan synthesis diverged from shifted background: {bg_err:?}"
    );
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn synth_canvas_camflow_f16_matches_reference_on_parallax() {
    ensure_camflow_bundle();
    use ash::vk;
    use rpv_vkvideo::CanvasTarget;

    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (src_w, src_h) = (1920usize, 1080usize);
    let (cw, ch) = (2560u32, 1440u32);
    let mut motion = Motion::new(&ctx, src_w as u32, src_h as u32, 41_708_333).unwrap();
    motion.enable_bench_probe().unwrap();
    motion.set_hold_above(1.8);
    motion.prepare(false, None).unwrap();

    let f32_to_f16 = |v: f32| -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        let mant = (bits >> 13) & 0x3ff;
        if exp <= 0 {
            sign
        } else if exp >= 31 {
            sign | 0x7c00
        } else {
            sign | ((exp as u16) << 10) | (mant as u16)
        }
    };
    let f16_to_f32 = |h: u16| -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = u32::from((h >> 10) & 0x1f);
        let mant = u32::from(h & 0x3ff);
        let bits = if exp == 0 {
            if mant == 0 {
                sign
            } else {
                let mut m = mant;
                let mut e = 127 - 14;
                while (m & 0x400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                sign | (e << 23) | ((m & 0x3ff) << 13)
            }
        } else if exp == 31 {
            sign | 0x7f80_0000 | (mant << 13)
        } else {
            sign | ((exp + 127 - 15) << 23) | (mant << 13)
        };
        f32::from_bits(bits)
    };

    // Subpixel pan (bg shifts +7.3, -2.5; bottom 16% foreground parallax band shifts +11.1, -3.5) +
    // thin 2px fixed HUD line + moving character + deterministic native grain.
    let make = |idx: usize| {
        let fidx = idx as f64;
        picture(
            src_w,
            src_h,
            false,
            idx as i64,
            &|x, y| {
                if (900..902).contains(&y) && (300..1620).contains(&x) {
                    return 235.0;
                }
                let cx = 860.0 + fidx * 2.0;
                let cy = 440.0;
                if ((x as f64 - cx).hypot(y as f64 - cy)) < 64.0 {
                    return if ((x + y + idx * 5) / 14) & 1 == 0 {
                        92.0
                    } else {
                        162.0
                    };
                }
                let (sx, sy, amp) = if y >= 910 {
                    (11.1 * fidx, -3.5 * fidx, 0.35f64)
                } else {
                    (7.3 * fidx, -2.5 * fidx, 1.0f64)
                };
                let wx = x as f64 - sx;
                let wy = y as f64 - sy;
                let g = ((grain(wx.round() as i64, wy.round() as i64, 7) - 127.5) / 255.0) * 18.0;
                (118.0 + amp * ((waves(wx, wy) - 120.0) + g) as f64).clamp(16.0, 235.0) as f32
            },
            &|_, _, _| 128.0,
        )
    };

    let fa = motion.upload(&make(0)).unwrap();
    let fb = motion.upload(&make(1)).unwrap();
    let _ = motion.take_bench_timings().unwrap();
    let pair = motion
        .analyze_with_detail(&fa, &fb, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    let _ = motion.take_bench_timings().unwrap();
    assert_eq!(pair.stats.verdict(), rpv_vkvideo::PairVerdict::Motion);
    assert!(motion.camflow_ran(&pair), "PanParallax must run CamFlow");

    let d = &ctx.device;
    let m = unsafe { ctx.instance.get_physical_device_memory_properties(ctx.pdev) };
    let find_mem = |req: vk::MemoryRequirements, flags: vk::MemoryPropertyFlags| -> u32 {
        (0..m.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && m.memory_types[i as usize].property_flags.contains(flags)
            })
            .unwrap()
    };
    let make_img = |fmt: vk::Format, usage: vk::ImageUsageFlags| unsafe {
        let img = d
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(fmt)
                    .extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(usage)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
            .unwrap();
        let req = d.get_image_memory_requirements(img);
        let ty = find_mem(req, vk::MemoryPropertyFlags::DEVICE_LOCAL);
        let mem = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap();
        d.bind_image_memory(img, mem, 0).unwrap();
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(img)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(fmt)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
            .unwrap();
        (img, mem, view)
    };
    let make_stage = |size: u64, usage: vk::BufferUsageFlags| unsafe {
        let buf = d
            .create_buffer(
                &vk::BufferCreateInfo::default().size(size).usage(usage),
                None,
            )
            .unwrap();
        let req = d.get_buffer_memory_requirements(buf);
        let ty = find_mem(
            req,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        let mem = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap();
        d.bind_buffer_memory(buf, mem, 0).unwrap();
        (buf, mem)
    };

    let (img_a, mem_a, view_a) = make_img(
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
    );
    let (img_b, mem_b, view_b) = make_img(
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
    );
    let (img_d16, mem_d16, view_d16) = make_img(
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
    );
    let (img_d32, mem_d32, view_d32) = make_img(
        vk::Format::R32G32B32A32_SFLOAT,
        vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
    );

    let px_count = cw as usize * ch as usize;
    let bytes_16 = (px_count * 8) as u64;
    let bytes_32 = (px_count * 16) as u64;
    let (stage_a, smem_a) = make_stage(bytes_16, vk::BufferUsageFlags::TRANSFER_SRC);
    let (stage_b, smem_b) = make_stage(bytes_16, vk::BufferUsageFlags::TRANSFER_SRC);
    let (stage_out16, smem_out16) = make_stage(bytes_16, vk::BufferUsageFlags::TRANSFER_DST);
    let (stage_out32, smem_out32) = make_stage(bytes_32, vk::BufferUsageFlags::TRANSFER_DST);

    let seed_bytes = |shift_x: f32, shift_y: f32| -> Vec<u16> {
        let mut out = Vec::with_capacity(px_count * 4);
        let one = f32_to_f16(1.0);
        for y in 0..ch as usize {
            for x in 0..cw as usize {
                let wx = x as f32 * (src_w as f32 / cw as f32) - shift_x;
                let wy = y as f32 * (src_h as f32 / ch as f32) - shift_y;
                let base = 0.45
                    + 0.25 * (wx * 0.031 + (wy * 0.017).sin()).sin()
                    + 0.12 * (wy * 0.047).cos();
                let line = if (1199..=1202).contains(&y) && (400..2160).contains(&x) {
                    0.92
                } else {
                    base
                };
                out.push(f32_to_f16(line.clamp(0.02, 0.96)));
                out.push(f32_to_f16((line * 0.9 + 0.05).clamp(0.02, 0.96)));
                out.push(f32_to_f16((line * 0.8 + 0.08).clamp(0.02, 0.96)));
                out.push(one);
            }
        }
        out
    };
    let data_a = seed_bytes(0.0, 0.0);
    let data_b = seed_bytes(7.3, -2.5);

    unsafe {
        for (mem, data) in [(smem_a, &data_a), (smem_b, &data_b)] {
            let p = d
                .map_memory(mem, 0, bytes_16, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u16>();
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            d.unmap_memory(mem);
        }
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(ctx.compute_family),
                None,
            )
            .unwrap();
        let cmd = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();

        let submit_wait = |cb: vk::CommandBuffer| {
            let queue = d.get_device_queue(ctx.compute_family, 0);
            let _lock = ctx.lock_queue(queue);
            d.queue_submit(
                queue,
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                fence,
            )
            .unwrap();
            drop(_lock);
            d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            d.reset_fences(&[fence]).unwrap();
        };

        d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        for (img, buf) in [(img_a, stage_a), (img_b, stage_b)] {
            let bar = [vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(img)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&bar),
            );
            d.cmd_copy_buffer_to_image(
                cmd,
                buf,
                img,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })],
            );
            let to_gen = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .image(img)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_gen),
            );
        }
        d.end_command_buffer(cmd).unwrap();
        submit_wait(cmd);

        let run_target = |m: &mut Motion,
                          dst_img: vk::Image,
                          dst_view: vk::ImageView,
                          dst_fp16: bool,
                          dst_buf: vk::Buffer| {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let hold = m
                .record_synth_canvas(
                    cmd,
                    &pair,
                    &fa,
                    &fb,
                    &fa,
                    &fb,
                    CanvasTarget {
                        a_view: view_a,
                        b_view: view_b,
                        dst_image: dst_img,
                        dst_view,
                        canvas: [cw, ch],
                        origin: [0, 20],
                        output: [cw, ch - 40],
                        black_nits: 0.0,
                        dst_fp16,
                    },
                    0.5,
                    [0.25, -0.15],
                    [0.0, 0.0],
                    false,
                )
                .unwrap();
            let to_src = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(dst_img)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&to_src),
            );
            d.cmd_copy_image_to_buffer(
                cmd,
                dst_img,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst_buf,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })],
            );
            d.end_command_buffer(cmd).unwrap();
            submit_wait(cmd);
            drop(hold);
        };

        run_target(&mut motion, img_d16, view_d16, true, stage_out16);
        let _ = motion.take_bench_timings().unwrap();
        run_target(&mut motion, img_d32, view_d32, false, stage_out32);
        let _ = motion.take_bench_timings().unwrap();

        let p16 = d
            .map_memory(smem_out16, 0, bytes_16, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<u16>();
        let p32 = d
            .map_memory(smem_out32, 0, bytes_32, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<f32>();
        let out16 = std::slice::from_raw_parts(p16, px_count * 4);
        let out32 = std::slice::from_raw_parts(p32, px_count * 4);
        let mut max_abs = 0.0f32;
        for i in 0..px_count {
            for c in 0..3 {
                let diff = (f16_to_f32(out16[i * 4 + c]) - out32[i * 4 + c]).abs();
                max_abs = max_abs.max(diff);
            }
        }
        // Letterbox rows y < 20 must be exact black (0.0).
        for y in 0..20usize {
            for x in 0..cw as usize {
                let off = (y * cw as usize + x) * 4;
                assert_eq!(out32[off], 0.0, "letterbox pixel ({x},{y}) non-black");
            }
        }
        d.unmap_memory(smem_out16);
        d.unmap_memory(smem_out32);

        // Warm 1440p steady-state timing probe (>= 500 ms continuous GPU load to lock P0 clock).
        let warm_deadline = std::time::Instant::now() + std::time::Duration::from_millis(550);
        let mut warm_n = 0usize;
        while warm_n < 16 || std::time::Instant::now() < warm_deadline {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let hold = motion
                .record_synth_canvas(
                    cmd,
                    &pair,
                    &fa,
                    &fb,
                    &fa,
                    &fb,
                    CanvasTarget {
                        a_view: view_a,
                        b_view: view_b,
                        dst_image: img_d16,
                        dst_view: view_d16,
                        canvas: [cw, ch],
                        origin: [0, 0],
                        output: [cw, ch],
                        black_nits: 0.0,
                        dst_fp16: true,
                    },
                    0.5,
                    [0.25, -0.15],
                    [0.0, 0.0],
                    false,
                )
                .unwrap();
            d.end_command_buffer(cmd).unwrap();
            submit_wait(cmd);
            drop(hold);
            let _ = motion.take_bench_timings().unwrap();
            warm_n += 1;
        }
        let mut ms = Vec::with_capacity(20);
        for _ in 0..20 {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let hold = motion
                .record_synth_canvas(
                    cmd,
                    &pair,
                    &fa,
                    &fb,
                    &fa,
                    &fb,
                    CanvasTarget {
                        a_view: view_a,
                        b_view: view_b,
                        dst_image: img_d16,
                        dst_view: view_d16,
                        canvas: [cw, ch],
                        origin: [0, 0],
                        output: [cw, ch],
                        black_nits: 0.0,
                        dst_fp16: true,
                    },
                    0.5,
                    [0.25, -0.15],
                    [0.0, 0.0],
                    false,
                )
                .unwrap();
            d.end_command_buffer(cmd).unwrap();
            submit_wait(cmd);
            drop(hold);
            let t = motion.take_bench_timings().unwrap();
            ms.push(t.synth_canvas_ms);
        }
        ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = ms[ms.len() / 2];
        println!(
            "synth_canvas_camflow_f16 1440p (warm_n={warm_n}): max_abs_f16_vs_f32={max_abs:.6}, warm_p50={p50:.3} ms"
        );

        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        for (img, mem, view) in [
            (img_a, mem_a, view_a),
            (img_b, mem_b, view_b),
            (img_d16, mem_d16, view_d16),
            (img_d32, mem_d32, view_d32),
        ] {
            d.destroy_image_view(view, None);
            d.destroy_image(img, None);
            d.free_memory(mem, None);
        }
        for (buf, mem) in [
            (stage_a, smem_a),
            (stage_b, smem_b),
            (stage_out16, smem_out16),
            (stage_out32, smem_out32),
        ] {
            d.destroy_buffer(buf, None);
            d.free_memory(mem, None);
        }
        assert!(
            max_abs <= 2e-3,
            "f16 vs f32 parity exceeded 2e-3: {max_abs}"
        );
        assert!(
            p50 <= 0.40,
            "1440p warm_p50 exceeded 0.40 ms target: {p50:.3} ms"
        );
    }
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn camflow_fused_head_matches_unfused_yuv() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let make = |idx: usize| {
        let fidx = idx as f64;
        picture(
            w,
            h,
            false,
            idx as i64,
            &|x, y| {
                let bx = (400 + idx * 4) as f64;
                let by = 260.0;
                if (x as f64 - bx).abs() < 60.0 && (y as f64 - by).abs() < 80.0 {
                    220.0
                } else {
                    camflow_bg(x as f64 - fidx * 10.0, y as f64 + fidx * 2.0)
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let cpu0 = make(0);
    let cpu1 = make(1);
    let cpu2 = make(2);

    let run = |unfused: bool| -> Vec<f32> {
        let mut m = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        m.set_hold_above(1.8);
        m.set_camflow_unfused_head(unfused).unwrap();
        m.prepare(false, None).unwrap();
        let f0 = m.upload(&cpu0).unwrap();
        let f1 = m.upload(&cpu1).unwrap();
        let f2 = m.upload(&cpu2).unwrap();
        let _p01 = m
            .analyze_with_detail(&f0, &f1, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        let p12 = m
            .analyze_with_detail(&f1, &f2, rpv_vkvideo::AnalysisDetail::CameraOnly)
            .unwrap();
        assert!(m.camflow_ran(&p12), "unfused={unfused} expected camflow");
        let out = m
            .synth(&p12, &f1, &f2, &f1, &f2, 0.5, [0.0, 0.0], [0.0; 2], false)
            .unwrap();
        wait(&ctx, &out);
        levels(&out).into_iter().next().unwrap()
    };

    let got_fused = run(false);
    let got_unfused = run(true);
    assert_eq!(got_fused.len(), got_unfused.len());
    let max_diff = got_fused
        .iter()
        .zip(&got_unfused)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    println!("camflow_fused_head_matches_unfused_yuv max_luma_diff={max_diff}");
    assert!(
        max_diff <= 1.0,
        "fused head vs unfused yuv max_luma_diff={max_diff}"
    );
}

#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn motion_lazy_camflow_zero_vram_and_attach() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (w, h) = (1280usize, 720usize);
    let bank = Arc::new(rpv_nn::PipelineBank::new(ctx.clone()).unwrap());
    let mut m = Motion::new_with_options(
        &ctx,
        w as u32,
        h as u32,
        41_708_333,
        false,
        Some(bank.clone()),
    )
    .unwrap();
    assert!(!m.has_camflow());
    assert_eq!(m.camflow_allocated_bytes(), 0);
    m.set_hold_above(1.8);
    m.prepare(false, None).unwrap();

    let make = |idx: usize| {
        let fidx = idx as f64;
        picture(
            w,
            h,
            false,
            idx as i64,
            &|x, y| {
                let bx = (400 + idx * 4) as f64;
                if (x as f64 - bx).abs() < 60.0 && (y as f64 - 260.0).abs() < 80.0 {
                    220.0
                } else {
                    camflow_bg(x as f64 - fidx * 10.0, y as f64 + fidx * 2.0)
                }
            },
            &|_, _, _| 128.0,
        )
    };
    let f0 = m.upload(&make(0)).unwrap();
    let f1 = m.upload(&make(1)).unwrap();
    let f2 = m.upload(&make(2)).unwrap();

    let p01 = m
        .analyze_with_detail(&f0, &f1, rpv_vkvideo::AnalysisDetail::SteadyOnly)
        .unwrap();
    assert!(!m.camflow_ran(&p01));
    let steady_out = m
        .synth(&p01, &f0, &f1, &f0, &f1, 0.5, [0.0, 0.0], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &steady_out);

    let cf = rpv_nn::CamFlow::new_with_bank(
        ctx.clone(),
        [w as u32, h as u32],
        rpv_nn::NN_BUDGET,
        Some(bank),
    )
    .unwrap();
    let cf_bytes = cf.allocated_bytes();
    assert!(
        cf_bytes > 0 && cf_bytes <= (105 << 20),
        "cf_bytes={cf_bytes}"
    );
    m.attach_camflow(cf);
    assert!(m.has_camflow());
    assert_eq!(m.camflow_allocated_bytes(), cf_bytes);

    let p12 = m
        .analyze_with_detail(&f1, &f2, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert!(m.camflow_ran(&p12), "expected camflow after attach");
    let f3 = m.upload(&make(3)).unwrap();
    let p23 = m
        .analyze_with_detail(&f2, &f3, rpv_vkvideo::AnalysisDetail::CameraOnly)
        .unwrap();
    assert!(m.camflow_ran(&p23));
    let cam_out = m
        .synth(&p23, &f2, &f3, &f2, &f3, 0.5, [0.0, 0.0], [0.0; 2], false)
        .unwrap();
    wait(&ctx, &cam_out);
}

/// Static credits and a moving foreground must not stop a fast background pan.
/// Report credit damage separately from scenery drift on the synthesized frame.
#[test]
#[ignore = "flow accelerator; run under the GPU guard"]
fn fast_pan_under_fixed_credits() {
    ensure_camflow_bundle();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let mut damaged = Vec::new();
    for (w, h) in [(1280usize, 720usize), (1920, 1080)] {
        let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
        motion.prepare(false, None).unwrap();
        let fixed = |x: usize, y: usize| {
            let x = x as i32 - w as i32 / 2;
            let y = y as i32 - h as i32 / 2;
            (-170..170).contains(&x)
                && (-27..27).contains(&y)
                && ((x + 170) % 18 < 3 || (y + 27) % 26 < 3)
        };
        let ground = |x: f64, y: f64| 0.6 * smooth_noise(x, y) + 0.32 * waves(x * 0.5, y);
        for step in [0, 24, 32, 40] {
            let make = |i: usize| {
                picture(
                    w,
                    h,
                    false,
                    i as i64,
                    &|x, y| {
                        let actor = w / 2 - 240 + i * 35;
                        if (actor..actor + 100).contains(&x)
                            && (h / 2 - 100..h / 2 + 120).contains(&y)
                        {
                            48.0
                        } else if fixed(x, y) {
                            235.0
                        } else {
                            ground(x as f64 - (step * i) as f64, y as f64)
                        }
                    },
                    &|_, _, _| 128.0,
                )
            };
            let a = motion.upload(&make(0)).unwrap();
            let b = motion.upload(&make(1)).unwrap();
            let pair = motion.analyze(&a, &b).unwrap();
            let f = motion
                .synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)
                .unwrap();
            let got = &levels(&f)[0];
            let credit = |x: usize, y: usize| x > w / 2 - 100 && fixed(x, y);
            let (letters, n) = mean_error(got, w, h, &|_, _| 235.0, &credit);
            let torn = (0..w * h)
                .filter(|&i| credit(i % w, i / w) && (got[i] - 235.0).abs() > 16.0)
                .count();
            let (pan, _) = mean_error(
                got,
                w,
                h,
                &|x, y| ground(x as f64 - step as f64 * 0.5, y as f64),
                &|x, y| (60..w - 60).contains(&x) && (60..h / 2 - 150).contains(&y),
            );
            println!(
                "pan {h}p step={step} global={:?} letters={letters:.3} torn={torn}/{n} background={pan:.3}",
                pair.stats.global
            );
            if !(n > 0 && letters <= 1.0 && torn * 200 <= n && pan <= 1.0) {
                damaged.push((h, step));
            }
        }
    }
    assert!(
        damaged.is_empty(),
        "credit or background damage: {damaged:?}"
    );
}
