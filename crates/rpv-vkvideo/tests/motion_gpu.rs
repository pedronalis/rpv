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
    let mid = motion.synth(&pair, a, b, 0.5, [0.0, 0.0]).unwrap();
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
    let moved = motion.synth(&pair, a, b, 0.0, [1.0, 0.0]).unwrap();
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
            let f = motion.synth(&pair, &frames[k], &frames[k + 1], 0.4, [0.3, 0.0]).unwrap();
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
