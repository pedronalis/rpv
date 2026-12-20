//! Ideal-mask probe for CamFlow's fixed-stroke decision (docs/plans/2026-12-19-camflow-decisao.md,
//! etapa 2): plays raw pairs through the real analysis, zone and synthesis, once with CamFlow's own
//! decision and once per mask set with the fixed-stroke channel (`.w` of the meta) replaced, and
//! writes what the scoring needs.
//!
//! usage: camflow_mask_probe LIST OUT [--learned] [MASK_DIR...]
//! - LIST lines: `tag width height dir a b`, raw 8-bit 4:2:0 pictures `dir/a` and `dir/b`. A line
//!   whose `a` is the previous line's `b` continues the sequence (same picture, same shot).
//!   Append three optional x/y offsets to replay the player's path at 25%, 50% and 75%.
//! - `--learned`: let the injected mask confirm a fixed stroke during a redraw.
//! - `MASK_DIR/<tag>.w`: one byte per meta texel, the fixed-stroke channel for that pair; pairs
//!   without one keep CamFlow's.
//! - `OUT/<set>/`: `pairs.csv`, and per pair CamFlow ran on `<tag>.meta` (RGBA texels),
//!   `<tag>.zone` (RGBA, half size) and `<tag>-{1024,2048,3072}.y` (luma of the in-betweens at 25,
//!   50 and 75%). The set is `rule` for CamFlow's own decision, else the mask dir's name.
//!
//! Run it under `scripts/phase7-offscreen-guard.py` with `RPV_MODELS_DIR` at the CamFlow bundle.
use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame, VideoFrameParts};
use rpv_vkvideo::{AnalysisDetail, DeviceContext, GpuFrame, Motion, PairVerdict};
use std::{fs, path::Path, sync::Arc};

struct Line {
    tag: String,
    w: usize,
    h: usize,
    dir: String,
    a: String,
    b: String,
    shifts: [[f32; 2]; 3],
}

fn picture(line: &Line, name: &str) -> VideoFrame {
    let path = Path::new(&line.dir).join(name);
    let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (w, h) = (line.w, line.h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    assert_eq!(bytes.len(), w * h + 2 * cw * ch, "{}: size", path.display());
    let (y, uv) = bytes.split_at(w * h);
    let (u, v) = uv.split_at(cw * ch);
    VideoFrame::new(VideoFrameParts {
        pts: name.parse().unwrap_or(0),
        width: w as u32,
        height: h as u32,
        format: PixelFormat::Yuv420p,
        // shortcut: BT.709 for every source, as the Codex probe; the stroke cases change luma only.
        color: ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
        planes: vec![
            Plane {
                stride: w,
                data: y.to_vec(),
            },
            Plane {
                stride: cw,
                data: u.to_vec(),
            },
            Plane {
                stride: cw,
                data: v.to_vec(),
            },
        ],
    })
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
            .expect("picture ready");
    }
}

fn luma(f: &GpuFrame, w: usize, h: usize) -> Vec<u8> {
    let v = f.download();
    assert!(matches!(v.format, PixelFormat::Yuv420p), "8-bit output");
    let p = &v.planes[0];
    (0..h)
        .flat_map(|y| p.data[y * p.stride..y * p.stride + w].iter().copied())
        .collect()
}

/// One pass over the list; `masks` replaces `.w` from `rule`'s meta for the pairs it has a file for.
fn pass(
    ctx: &Arc<DeviceContext>,
    lines: &[Line],
    out: &Path,
    masks: Option<(&Path, &Path)>,
    learned: bool,
) -> usize {
    fs::create_dir_all(out).unwrap();
    let mut csv = String::from("tag,verdict,gx,gy,camflow,override,meta,learned\n");
    let mut model: Option<((usize, usize), Motion)> = None;
    let mut last: Option<(String, GpuFrame)> = None;
    let mut overridden = 0;
    for line in lines {
        if model
            .as_ref()
            .is_none_or(|(size, _)| *size != (line.w, line.h))
        {
            last = None;
            drop(model.take());
            let mut m = Motion::new(ctx, line.w as u32, line.h as u32, 41_708_333).unwrap();
            m.prepare(false, None).unwrap();
            model = Some(((line.w, line.h), m));
        }
        let m = &mut model.as_mut().unwrap().1;
        let a = match last.take() {
            Some((name, f)) if name == line.a => f,
            _ => m.upload(&picture(line, &line.a)).unwrap(),
        };
        let b = m.upload(&picture(line, &line.b)).unwrap();
        wait(ctx, &a);
        wait(ctx, &b);
        let mask = masks.and_then(|(dir, rule)| {
            let w = fs::read(dir.join(format!("{}.w", line.tag))).ok()?;
            let meta = fs::read(rule.join(format!("{}.meta", line.tag)))
                .unwrap_or_else(|e| panic!("{}: rule meta: {e}", line.tag));
            assert_eq!(meta.len(), 4 * w.len(), "{}: mask size", line.tag);
            Some(
                meta.as_chunks::<4>()
                    .0
                    .iter()
                    .zip(&w)
                    .map(|(t, &k)| [t[0], t[1], t[2], k])
                    .collect::<Vec<[u8; 4]>>(),
            )
        });
        m.debug_override_cam_meta(mask.as_deref(), learned).unwrap();
        let pair = m
            .analyze_with_detail(&a, &b, AnalysisDetail::CameraOnly)
            .unwrap();
        let ran = m.camflow_ran(&pair);
        let verdict = pair.stats.verdict();
        let g = pair.stats.global;
        assert!(
            mask.is_none() || ran,
            "{}: mask given but CamFlow skipped the pair",
            line.tag
        );
        overridden += usize::from(mask.is_some());
        let mut meta_size = String::new();
        if ran && verdict == PairVerdict::Motion {
            for (q12, shift) in [1024u32, 2048, 3072].into_iter().zip(line.shifts) {
                let mid = m
                    .synth(
                        &pair,
                        &a,
                        &b,
                        &a,
                        &b,
                        q12 as f32 / 4096.0,
                        shift,
                        [0.0; 2],
                        false,
                    )
                    .unwrap();
                wait(ctx, &mid);
                fs::write(
                    out.join(format!("{}-{q12}.y", line.tag)),
                    luma(&mid, line.w, line.h),
                )
                .unwrap();
            }
            for (zone, ext) in [(false, "meta"), (true, "zone")] {
                let (texels, width) = m.debug_cam_meta(&pair, zone).unwrap();
                fs::write(
                    out.join(format!("{}.{ext}", line.tag)),
                    texels.as_flattened(),
                )
                .unwrap();
                if !zone {
                    meta_size = format!("{width}x{}", texels.len() / width as usize);
                }
            }
        }
        csv += &format!(
            "{},{verdict:?},{:.4},{:.4},{},{},{meta_size},{}\n",
            line.tag,
            g[0],
            g[1],
            u8::from(ran),
            u8::from(mask.is_some()),
            u8::from(mask.is_some() && learned)
        );
        last = Some((line.b.clone(), b));
    }
    fs::write(out.join("pairs.csv"), csv).unwrap();
    overridden
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert!(
        args.len() >= 3,
        "usage: camflow_mask_probe LIST OUT [--learned] [MASK_DIR...]"
    );
    let lines: Vec<Line> = fs::read_to_string(&args[1])
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert!(matches!(f.len(), 6 | 12), "list line: {l}");
            let mut shifts = [[0.0f32; 2]; 3];
            for (dst, value) in shifts.iter_mut().flatten().zip(&f[6..]) {
                *dst = value.parse().unwrap();
                assert!(dst.is_finite(), "invalid shift: {l}");
            }
            Line {
                tag: f[0].into(),
                w: f[1].parse().unwrap(),
                h: f[2].parse().unwrap(),
                dir: f[3].into(),
                a: f[4].into(),
                b: f[5].into(),
                shifts,
            }
        })
        .collect();
    let out = Path::new(&args[2]);
    let ctx = Arc::new(DeviceContext::headless().unwrap());
    let rule = out.join("rule");
    pass(&ctx, &lines, &rule, None, false);
    let learned = args.get(3).is_some_and(|s| s == "--learned");
    for dir in &args[3 + usize::from(learned)..] {
        let dir = Path::new(dir);
        let set = dir.file_name().unwrap();
        let n = pass(&ctx, &lines, &out.join(set), Some((dir, &rule)), learned);
        println!("{}: {n} pairs overridden", set.to_string_lossy());
    }
}
