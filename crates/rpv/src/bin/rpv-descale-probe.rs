//! Per-file studio-upscale detection, on the background scan's frame source.
//!
//! `rpv-descale-probe [--candidates N] [--keep N] [--dump DIR] [--order N] <file>...`
//! prints one line per file:
//! `<height> <kernel> drop=<x> excess=<x> frames=<pass>/<total> seconds=<s>` or
//! `none <height> <kernel> …` with the same measures of the best candidate.
use rpv_image::descale::{self, Errors, Kernel, Sample};
use rpv_image::restore::{clean, level};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

struct Args {
    candidates: usize,
    keep: usize,
    dump: Option<PathBuf>,
    order: usize,
    files: Vec<PathBuf>,
}

fn args() -> Option<Args> {
    let mut a = Args {
        candidates: 2 * descale::FRAMES,
        keep: descale::FRAMES,
        dump: None,
        order: 0,
        files: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--candidates" => a.candidates = it.next()?.parse().ok()?,
            "--keep" => a.keep = it.next()?.parse().ok()?,
            "--dump" => a.dump = Some(it.next()?.into()),
            "--order" => a.order = it.next()?.parse().ok()?,
            _ => a.files.push(arg.into()),
        }
    }
    (!a.files.is_empty() && a.candidates >= 1 && a.keep >= 1).then_some(a)
}

/// Keyframe seek points spread over 8%..92% of the file (opening and ending out).
fn fractions(n: usize) -> Vec<f64> {
    if n == 1 {
        return vec![0.5];
    }
    (0..n)
        .map(|i| 0.08 + 0.84 * i as f64 / (n - 1) as f64)
        .collect()
}

fn subset(e: &Errors, keep: &[usize]) -> Errors {
    let mut out = Errors {
        kernels: e.kernels.clone(),
        heights: e.heights.clone(),
        frames: keep.len(),
        source_height: e.source_height,
        e: Vec::with_capacity(e.kernels.len() * e.heights.len() * keep.len()),
    };
    for k in 0..e.kernels.len() {
        for h in 0..e.heights.len() {
            out.e.extend(keep.iter().map(|&f| e.at(k, h, f)));
        }
    }
    out
}

fn line(d: &descale::Detection, seconds: f64) -> String {
    let m = d.best;
    format!(
        "{}{} {} drop={:.3} excess={:.3} frames={}/{} seconds={:.1}",
        if d.native.is_some() { "" } else { "none " },
        m.height,
        m.kernel.name(),
        m.drop,
        m.excess,
        m.passing,
        m.frames,
        seconds
    )
}

fn dump(
    dir: &Path,
    file: &Path,
    times: &[f64],
    art: &[f64],
    kept: &[usize],
    e: &Errors,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let name = file
        .file_name()
        .map_or("file".into(), |n| n.to_string_lossy().into_owned());
    let mut out = std::io::BufWriter::new(std::fs::File::create(dir.join(format!("{name}.txt")))?);
    writeln!(out, "file {}", file.display())?;
    let join = |v: &mut dyn Iterator<Item = String>| v.collect::<Vec<_>>().join(" ");
    writeln!(
        out,
        "times {}",
        join(&mut times.iter().map(|t| format!("{t:.3}")))
    )?;
    writeln!(
        out,
        "line_art {}",
        join(&mut art.iter().map(|t| format!("{t:.6}")))
    )?;
    writeln!(
        out,
        "kept {}",
        join(&mut kept.iter().map(|t| t.to_string()))
    )?;
    for (ki, k) in e.kernels.iter().enumerate() {
        for (hi, h) in e.heights.iter().enumerate() {
            let row = join(&mut (0..e.frames).map(|f| format!("{:.6e}", e.at(ki, hi, f))));
            writeln!(out, "{} {h} {row}", k.name())?;
        }
    }
    out.flush()
}

struct Full {
    art: f64,
    luma: rpv::grain_scan::Luma,
}

fn probe(a: &Args, file: &Path) -> Result<String, String> {
    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let mut samples: Vec<Sample> = Vec::new();
    let mut times = Vec::new();
    let mut full: Vec<Full> = Vec::new();
    let mut height = 0;
    rpv::grain_scan::luma_keyframes(file, &fractions(a.candidates), &cancel, |l| {
        height = l.height;
        let s = descale::sample(
            &l.plane,
            l.width as u32,
            l.height as u32,
            l.depth,
            descale::COLUMN_STEP,
        );
        let Ok(s) = s else {
            return Ok(true); // flat frame: nothing to measure
        };
        times.push(l.time);
        if a.order > 0 {
            full.push(Full {
                art: s.line_art,
                luma: l,
            });
            full.sort_by(|x, y| y.art.total_cmp(&x.art));
            full.truncate(a.order);
        }
        samples.push(s);
        Ok(true)
    })?;
    if samples.len() < 3 {
        return Err(format!("only {} usable keyframes", samples.len()));
    }
    let art: Vec<f64> = samples.iter().map(|s| s.line_art).collect();
    let mut order: Vec<usize> = (0..samples.len()).collect();
    order.sort_by(|&x, &y| art[y].total_cmp(&art[x]));
    order.truncate(a.keep);
    order.sort_unstable();
    let decision = if let Some(dir) = &a.dump {
        let all = descale::errors(&samples, descale::HEIGHTS).map_err(|e| e.to_string())?;
        dump(dir, file, &times, &art, &order, &all).map_err(|e| e.to_string())?;
        descale::decide(&subset(&all, &order))
    } else {
        let kept: Vec<Sample> = order.iter().map(|&i| samples[i].clone()).collect();
        drop(samples);
        descale::detect(&kept).map_err(|e| e.to_string())?
    };
    let seconds = started.elapsed().as_secs_f64();
    let mut text = line(&decision, seconds);
    if height != descale::SOURCE_HEIGHT as usize {
        text.push_str(&format!(" source_height={height}"));
    }
    if a.order > 0 {
        text.push_str(&order_check(
            &full,
            decision.best.height,
            decision.best.kernel,
        )?);
    }
    Ok(text)
}

/// Residual of the inverse at the detected height on the raw luma and on the
/// luma after `restore::clean` (step and strength from the frame's quantizer,
/// as the player's ramp gives them), vertical and horizontal (nearest whole width).
fn order_check(full: &[Full], native: u32, kernel: Kernel) -> Result<String, String> {
    let mut out = String::new();
    for f in full {
        let l = &f.luma;
        let (w, h) = (l.width as u32, l.height as u32);
        let (step, ramp) = l
            .quantizer
            .map_or((0.0, 0.0), |q| (q.step, level::force(Some(q))));
        // The ramp gives 0 on clean Blu-ray keyframes; force full strength so
        // the comparison measures something (labelled in the output).
        let strength = if ramp > 0.0 { ramp } else { 1.0 };
        let cleaned = if strength > 0.0 {
            clean(&l.plane, w, h, l.depth, step, strength).map_err(|e| e.to_string())?
        } else {
            l.plane.clone()
        };
        let (_, span) = descale::native_width(w, h, native);
        let nw = span.round() as u32;
        let mut parts = Vec::new();
        for (name, plane) in [("raw", &l.plane), ("clean", &cleaned)] {
            let ki = Kernel::ALL.iter().position(|&k| k == kernel).unwrap_or(0);
            let v = descale::sample(plane, w, h, l.depth, 1).map_err(|e| e.to_string())?;
            let ev = descale::errors(&[v], native - 8..=native + 8).map_err(|e| e.to_string())?;
            let dv = descale::frame_drops(&ev, ki, 8).map_or(0.0, |d| d[0]);
            let t: Vec<f64> = (0..w as usize)
                .flat_map(|x| (0..h as usize).map(move |y| (x, y)))
                .map(|(x, y)| plane[y * w as usize + x])
                .collect();
            let s = descale::sample(&t, h, w, l.depth, 1).map_err(|e| e.to_string())?;
            let eh = descale::errors(&[s], nw - 8..=nw + 8).map_err(|e| e.to_string())?;
            let dh = descale::frame_drops(&eh, ki, 8).map_or(0.0, |d| d[0]);
            // Errors are in nominal-range units; ×(219·4) gives ten-bit codes.
            parts.push(format!(
                "{name}: v={:.4} (drop {dv:.2}) h{nw}={:.4} (drop {dh:.2})",
                ev.at(ki, 8, 0) * 876.0,
                eh.at(ki, 8, 0) * 876.0
            ));
        }
        // Horizontal model check: mean |A·X − Y| over the interior with the
        // exact solve, integer widths against the fractional span descale() uses.
        let t: Vec<f64> = (0..w as usize)
            .flat_map(|x| (0..h as usize).map(move |y| (x, y)))
            .map(|(x, y)| l.plane[y * w as usize + x])
            .collect();
        let to10 = f64::from(1u32 << (10 - l.depth.min(10)));
        let resid = |a: &descale::Matrix, y: &[f64], cols: usize| -> Result<f64, String> {
            let x = descale::solve(a, y, cols).map_err(|e| e.to_string())?;
            let back = a.apply(&x, cols);
            let rows = y.len() / cols;
            let inner = &y[descale::BORDER * cols..(rows - descale::BORDER) * cols];
            let b = &back[descale::BORDER * cols..(rows - descale::BORDER) * cols];
            Ok(
                inner.iter().zip(b).map(|(p, q)| (p - q).abs()).sum::<f64>() / inner.len() as f64
                    * to10,
            )
        };
        let (iw, span_f) = descale::native_width(w, h, native);
        let mut models = vec![format!(
            "v{native}={:.4}",
            resid(
                &descale::matrix(native as usize, h as usize, kernel).map_err(|e| e.to_string())?,
                &l.plane,
                w as usize
            )?
        )];
        for nw in [iw - 2, iw - 1, iw] {
            let a = descale::matrix(nw as usize, w as usize, kernel).map_err(|e| e.to_string())?;
            models.push(format!("h{nw}={:.4}", resid(&a, &t, h as usize)?));
        }
        let a = descale::matrix_span(iw as usize, w as usize, span_f, kernel)
            .map_err(|e| e.to_string())?;
        models.push(format!(
            "h{iw}@{span_f:.2}={:.4}",
            resid(&a, &t, h as usize)?
        ));
        out.push_str(&format!(
            "\n  mean residual all interior pixels: {}",
            models.join(" ")
        ));
        // Real-content check of the truncated inverse and of the credits mask.
        let n = descale::Native {
            height: native,
            kernel,
        };
        let fast = descale::descale(&l.plane, w, h, l.depth, n).map_err(|e| e.to_string())?;
        let exact =
            descale::descale_exact(&l.plane, w, h, l.depth, n).map_err(|e| e.to_string())?;
        let (fw, fh) = (fast.width as usize, fast.height as usize);
        let mut inner: f64 = 0.0;
        let mut all: f64 = 0.0;
        for y in 0..fh {
            for x in 0..fw {
                let d = (fast.plane[y * fw + x] - exact.plane[y * fw + x]).abs() * to10;
                all = all.max(d);
                if (40..fh - 40).contains(&y) && (40..fw - 40).contains(&x) {
                    inner = inner.max(d);
                }
            }
        }
        let credit = descale::credit_mask(&l.plane, w, h, l.depth, n).map_err(|e| e.to_string())?;
        let keep = descale::keep_source(&l.plane, w, h, l.depth, n).map_err(|e| e.to_string())?;
        let share = |v: &[f64], f: fn(f64) -> bool| {
            v.iter().filter(|&&x| f(x)).count() as f64 / v.len() as f64
        };
        out.push_str(&format!(
            "\n  t={:.1}s step={step:.2} ramp={ramp:.3} strength={strength:.3} {} | inverse-vs-exact max {inner:.4} (all {all:.4}) 10-bit codes | credit {:.4} | keep<0.5 {:.4}",
            l.time,
            parts.join(" | "),
            share(&credit, |x| x > 0.5),
            share(&keep, |x| x < 0.5)
        ));
    }
    Ok(out)
}

fn main() -> ExitCode {
    let Some(a) = args() else {
        eprintln!(
            "usage: rpv-descale-probe [--candidates N] [--keep N] [--dump DIR] [--order N] <file>..."
        );
        return ExitCode::from(2);
    };
    let mut status = ExitCode::SUCCESS;
    for file in &a.files {
        match probe(&a, file) {
            Ok(text) => println!("{text}\t{}", file.display()),
            Err(e) => {
                println!("error {e}\t{}", file.display());
                status = ExitCode::FAILURE;
            }
        }
    }
    status
}
