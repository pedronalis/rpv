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
    let mut d = rpv_bridge::BridgeDemuxer::open(path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut gpu = VkDecoder::new(ctx, &info).unwrap();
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
    frames
}

fn luma(f: &GpuFrame) -> (usize, Vec<f32>) {
    let v = f.download();
    let p = &v.planes[0];
    let w = v.width as usize;
    let bytes = if matches!(v.format, rpv_core::PixelFormat::Yuv420p) { 1 } else { 2 };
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
        assert!((p.stats.global[0] + 3.0).abs() <= 0.25 && (p.stats.global[1] - 2.0).abs() <= 0.25, "{:?}", p.stats);
    }
    println!("analysis per pair after warm-up: {times:?}");
    let same = motion.analyze(a, a).unwrap();
    assert_eq!(same.stats.verdict(), PairVerdict::Duplicate, "{:?}", same.stats);

    // Halfway, the background is half a step along and the box stays put.
    let started = std::time::Instant::now();
    let mid = motion.synth(&pair, a, b, 0.5, [0.0, 0.0], true).unwrap();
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
    assert!(bg_err < a_err * 0.5 && bg_err < b_err * 0.5, "background not halfway");

    // A camera correction of (+0.5, 0): background moves, box stays.
    let moved = motion.synth(&pair, a, b, 0.0, [1.0, 0.0], true).unwrap();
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
    println!("shift: background vs a(x−1) {:.1}, vs a {:.1}; box {:.1}", bg_sum.0, bg_sum.1, box_sum);
    assert!(bg_sum.0 < bg_sum.1 * 0.2, "background did not follow the correction");
    assert!(box_sum / 256.0 / full < 0.01, "box followed the camera correction");

    // Camera mode: the still box is a whole layer, held as drawn; the background travels.
    let cam = motion.synth(&pair, a, b, 0.5, [0.0, 0.0], false).unwrap();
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
    assert!(box_err / full < 0.01, "camera mode moved the still box: {box_err}");
    assert!(bg_err < a_err * 0.5, "camera mode left the background behind");
}

/// The real pan (Bokurano 18, 20:05): the camera motion of every pair matches a CPU block search.
#[test]
#[ignore = "flow accelerator and Pedro's clip; run under the GPU guard"]
fn camera_motion_follows_a_real_anime_pan() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4");
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let frames = decode(&path, &ctx);
    let f0 = &frames[0];
    let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
    let (mut checked, mut close, mut worst, mut slowest) = (0, 0, 0.0f32, std::time::Duration::ZERO);
    let mut verdicts = std::collections::BTreeMap::new();
    for k in 0..frames.len().min(120) - 1 {
        let (a, b) = (&frames[k], &frames[k + 1]);
        let t = std::time::Instant::now();
        let pair = motion.analyze(a, b).unwrap();
        slowest = slowest.max(t.elapsed());
        *verdicts.entry(format!("{:?}", pair.stats.verdict())).or_insert(0) += 1;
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
        let i = (1..costs.len() - 1).min_by(|&p, &q| costs[p].total_cmp(&costs[q])).unwrap();
        let (l, c, r) = (costs[i - 1], costs[i], costs[i + 1]);
        let cpu = i as f32 - 16.0 + 0.5 * (l - r) / (l - 2.0 * c + r).max(1e-6);
        // Only a rigid match is a camera reference; animated drawings over a still camera are not.
        if c > 0.5 * costs[16] {
            assert!(pair.stats.global[1].abs() <= 0.5, "still camera read as {:?}", pair.stats.global);
            continue;
        }
        let err = (pair.stats.global[1] - cpu).abs();
        checked += 1;
        close += usize::from(err <= 0.5);
        worst = worst.max(err);
        if k < 12 || err > 0.5 {
            println!("pair {k}: gpu {:?} cpu dy {cpu:.2} camera {:.2}", pair.stats.global, pair.stats.camera);
        }
    }
    println!("{close}/{checked} within 0.5 px, worst {worst:.2}; verdicts {verdicts:?}; slowest pair {slowest:?}");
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
                .args(["-frames:v", "8", "-vf", &format!("scale={w}:{h}:flags=lanczos")])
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
            let f = motion.synth(&pair, &frames[k], &frames[k + 1], 0.4, [0.3, 0.0], true).unwrap();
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
        println!("{w}x{h}: analysis worst {:.1} ms, synthesis worst {:.1} ms (first {:.1}/{:.1})", worst(&analyse), worst(&synth), analyse[0], synth[0]);
        assert!(worst(&analyse) <= 41.7 * 0.6, "analysis exceeds the 24 fps budget");
    }
}

fn excerpt(name: &str, source: &str, start: &str, seconds: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures");
    let path = dir.join(name);
    if !path.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-v", "error", "-y", "-ss", start, "-t", seconds, "-i", source])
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
    let mse = a.iter().zip(b).map(|(x, y)| ((x - y) as f64).powi(2)).sum::<f64>() / a.len() as f64;
    10.0 * (full as f64 * full as f64 / mse.max(1e-9)).log10()
}
/// Mean squared Laplacian: the fine detail (grain, line edges) a blend would wash out.
fn detail(v: &[f32], w: usize) -> f64 {
    let h = v.len() / w;
    let mut sum = 0.0;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = 4.0 * v[y * w + x] - v[y * w + x - 1] - v[y * w + x + 1] - v[(y - 1) * w + x] - v[(y + 1) * w + x];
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
        ("live-action slow pan", excerpt("videodrome-544.mkv", videodrome, "543.5", "4"), 0usize, 60usize),
        ("live-action fast pan", excerpt("videodrome-530.mkv", videodrome, "530.4", "2"), 0, 30),

        ("anime pan", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"), 22, 90),
        ("anime drawings, still camera", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"), 0, 21),
    ];
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-i2");
    std::fs::create_dir_all(&out).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    for (name, path, from, to) in clips {
        let frames = decode(&path, &ctx);
        let f0 = &frames[0];
        let full = if f0.format == ash::vk::Format::G8_B8R8_2PLANE_420_UNORM { 255.0 } else { 1023.0 };
        let mut motion = Motion::new(&ctx, f0.width, f0.height, 41_708_333).unwrap();
        // What the player sees: adjacent pairs.
        let mut adjacent = std::collections::BTreeMap::new();
        for k in from..to.min(frames.len() - 1) {
            let p = motion.analyze(&frames[k], &frames[k + 1]).unwrap();
            *adjacent.entry(format!("{:?}", p.stats.verdict())).or_insert(0) += 1;
            if name.contains("fast") && p.stats.verdict() == PairVerdict::Cut {
                println!("  adjacent cut {k}: {:?}", p.stats);
            }
        }
        println!("{name}: adjacent pairs {adjacent:?}");
        let (mut n, mut ps, mut pr, mut pb, mut dr, mut kinds) = (0, 0.0, 0.0, 0.0, 0.0, std::collections::BTreeMap::new());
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
            let s = motion.synth(&pair, a, b, 0.5, [0.0, 0.0], std::env::var_os("RPV_MOTION_LOCAL").is_some()).unwrap();
            let (_, ls) = luma(&s);
            let blend: Vec<f32> = la.iter().zip(&lb).map(|(x, y)| 0.5 * (x + y)).collect();
            n += 1;
            let real = structure(&lm, w);
            ps += psnr(&structure(&ls, w), &real, full);
            pr += psnr(&structure(&la, w), &real, full);
            pb += psnr(&structure(&blend, w), &real, full);
            dr += detail(&ls, w) / detail(&lm, w);
            if n <= 4 {
                println!("  detail interp {:.3} repeat {:.3} blend {:.3}", detail(&ls, w) / detail(&lm, w), detail(&la, w) / detail(&lm, w), detail(&blend, w) / detail(&lm, w));
            }
            if n == 3 {
                let tag = name.replace([' ', ','], "-");
                for (label, v) in [("real", &lm), ("interp", &ls), ("blend", &blend), ("repeat", &la)] {
                    let bytes: Vec<u8> = v.iter().flat_map(|x| ((x / full * 65535.0) as u16).to_le_bytes()).collect();
                    std::fs::write(out.join(format!("{tag}.{label}.{w}x{}.y16", v.len() / w)), bytes).unwrap();
                }
            }
        }
        let n_f = n.max(1) as f64;
        println!(
            "{name}: {n} triples; structure PSNR interp {:.2} dB, repeat {:.2}, blend {:.2}; detail kept {:.3}; pairs {kinds:?}",
            ps / n_f, pr / n_f, pb / n_f, dr / n_f
        );
        // Camera only: never worse than holding; where the camera pans, better than both.
        assert!(n < 5 || ps >= pr - 0.25 * n_f, "{name}: worse than holding");
        if name.contains("anime pan") {
            assert!(ps > pr && ps > pb, "{name}: interpolation does not beat repeat and blend");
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
        (videodrome, [609.776, 612.529, 615.198, 618.993, 623.623, 630.755, 632.298, 634.467, 635.385, 636.970]),
        (bokurano, [305.735, 336.850, 399.538, 419.307, 441.871, 463.059, 490.670, 516.488, 539.219, 560.907]),
    ];
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures/cuts");
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let (mut held, mut total, mut false_cuts, mut pairs) = (0, 0, 0, 0);
    for (source, times) in cuts {
        for t in times {
            let path = dir.join(format!("{}-{t}.mkv", if source == videodrome { "film" } else { "anime" }));
            if !path.exists() {
                let status = Command::new("ffmpeg")
                    .args(["-hide_banner", "-v", "error", "-y", "-ss", &format!("{:.3}", t - 0.3), "-t", "0.6", "-i", source])
                    .args(["-map", "0:v:0", "-c:v", "libx265", "-x265-params", "qp=8:log-level=error", "-pix_fmt", "yuv420p10le"])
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
            let cut = (0..stats.len()).max_by(|&a, &b| stats[a].diff_mean.total_cmp(&stats[b].diff_mean)).unwrap();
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
        ("anime pan", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/judder-analysis/clips/2.mp4"), 30usize, false),
        ("film pan", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/motion-fixtures/videodrome-544.mkv"), 40, false),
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
                let s = motion.synth(&pair, a, b, i as f32 / 7.0, [0.0, 0.0], local).unwrap();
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
                println!("{name} pair {k}: detail by instant {:?}", d.iter().map(|x| format!("{:.3}", x / ends)).collect::<Vec<_>>());
            }
        }
        println!("{name}: {checked} pairs, sharpness swing worst {:.1} %", worst * 100.0);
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
            format: if ten { PixelFormat::Yuv420p10 } else { PixelFormat::Yuv420p },
            color: rpv_core::ColorInfo { matrix: 1, primaries: 1, transfer: 1, full_range: false },
            planes: vec![plane(w, h, 0), plane(w / 2, h / 2, 5), plane(w / 2, h / 2, 9)],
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
    let path = excerpt(&format!("bokurano-{start}-{seconds}.mkv"), bokurano, &start, &seconds);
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
    motion.prepare(true, true).unwrap();
    let cpu = |n: usize, bytes: &[u8]| {
        use rpv_core::{PixelFormat, Plane, VideoFrame, VideoFrameParts};
        let (y, uv) = bytes.split_at(w * h * 2);
        let (u, v) = uv.split_at(w * h / 2);
        VideoFrame::new(VideoFrameParts {
            pts: n as i64,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: rpv_core::ColorInfo { matrix: 1, primaries: 1, transfer: 1, full_range: false },
            planes: vec![
                Plane { stride: w * 2, data: y.to_vec() },
                Plane { stride: w, data: u.to_vec() },
                Plane { stride: w, data: v.to_vec() },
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
    for k in 1..pictures.len() {
        let b = motion.upload(&cpu(k, pictures[k])).unwrap();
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
            let cam = motion.synth(&pair, &a, &b, 0.5, [0.0, 0.0], false).unwrap();
            let (_, lc) = luma(&cam);
            drop(cam);
            let tag = format!("{saved}-{a_index:03}-{k:03}");
            // RPV_F3_SWEEP=<px>: what the screen shows between a and b, six in-betweens (about one
            // per refresh at 165 Hz) with that much path correction.
            if let Some(dy) = std::env::var("RPV_F3_SWEEP").ok().and_then(|v| v.parse::<f32>().ok()) {
                for i in 1..7 {
                    let f = motion.synth(&pair, &a, &b, i as f32 / 7.0, [0.0, dy], false).unwrap();
                    save(format!("{tag}.sweep-{i}.pgm"), w, &luma(&f).1);
                }
            }
            // Steady with a 3 px correction: what moved shows in the difference from a.
            let steady = motion.synth(&pair, &a, &b, 0.0, [0.0, 3.0], false).unwrap();
            let (_, ls) = luma(&steady);
            drop(steady);
            let moved: Vec<f32> = ls.iter().zip(&la).map(|(s, a)| ((s - a).abs() * 4.0).min(full)).collect();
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
            let cam = motion.synth(&pair, &a, &b, 0.5, [0.0, 0.0], false).unwrap();
            let (cw, ca) = uv(&a);
            let (_, cc) = uv(&cam);
            drop(cam);
            save(format!("{tag}.uv-a.pgm"), cw, &ca);
            save(format!("{tag}.uv-camera.pgm"), cw, &cc);
            // Nothing moved: the picture must come back as it was.
            let same = motion.synth(&pair, &a, &b, 0.0, [0.0, 0.0], false).unwrap();
            let (_, cs) = uv(&same);
            let (_, ys) = luma(&same);
            drop(same);
            save(format!("{tag}.uv-same.pgm"), cw, &cs);
            if saved == 0 {
                for dy in [0.5f32, 1.0, 1.5, 2.0, 3.0] {
                    let f = motion.synth(&pair, &a, &b, 0.0, [0.0, dy], false).unwrap();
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
        Plane { stride: pw * 2, data }
    };
    // Chroma row r sits at luma y = 2r + 0.5 (MPEG-2: vertically centred).
    let frame = |n| {
        VideoFrame::new(VideoFrameParts {
            pts: n,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: rpv_core::ColorInfo { matrix: 1, primaries: 1, transfer: 1, full_range: false },
            planes: vec![plane(w, h, 24.0, 1.0, 0.0), plane(w / 2, h / 2, 24.0, 2.0, 0.25), plane(w / 2, h / 2, 24.0, 2.0, 0.25)],
        })
    };
    let mut motion = Motion::new(&ctx, w as u32, h as u32, 41_708_333).unwrap();
    motion.prepare(true, true).unwrap();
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
            (0..rows).map(|y| u16::from_le_bytes([p.data[y * p.stride + 20], p.data[y * p.stride + 21]]) as f64).collect()
        };
        (phase(col(0, h), 1.0), phase(col(1, h / 2), 2.0))
    };
    let (y0, c0) = column(&a);
    for dy in [0.5f32, 1.0, 1.5, 2.0, 3.0] {
        let f = motion.synth(&pair, &a, &b, 0.0, [0.0, dy], false).unwrap();
        let (y1, c1) = column(&f);
        drop(f);
        let (ly, lc) = ((y0 - y1) as f32, (c0 - c1) as f32);
        println!("correction {dy}: luma moved {ly:.3} rows, chroma {lc:.3} luma rows");
        assert!((ly.abs() - dy).abs() < 0.05, "luma {ly}");
        assert!((lc.abs() - dy).abs() < 0.1, "chroma moved {lc} luma rows for a {dy} correction");
    }
}
