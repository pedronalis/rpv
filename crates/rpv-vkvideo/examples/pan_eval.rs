//! Evaluates compiled `rpv_vkvideo::pan_detect::PanDetector` over cached `.cflow` dumps.
//!
//! Usage:
//!   pan_eval --scenes <scenes.tsv> --out <report.json>
//!            [--m-cam-min F] [--inlier-min F] [--still-bg-max F] [--still-bg-lowtex-max F]
//!            [--quad-min N] [--dir-agree-min F] [--temp-cos-min F] [--mmad-max F]
//!            [--min-mad F] [--dup-mad F] [--tex-min F] [--cut-mad F]

use rpv_vkvideo::pan_detect::{CoarseCell, PanConfig, PanDetector, coarse_flow_step};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

fn read_cflow_into(
    path: &Path,
    raw_buf: &mut Vec<u8>,
    cells_buf: &mut Vec<CoarseCell>,
) -> Result<(u32, u32, u32, u32), String> {
    raw_buf.clear();
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    f.read_to_end(raw_buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if raw_buf.len() < 16 {
        return Err(format!("short cflow header in {}", path.display()));
    }
    let u32_at = |o: usize| u32::from_le_bytes(raw_buf[o..o + 4].try_into().unwrap());
    let iw = u32_at(0);
    let ih = u32_at(4);
    let gw = u32_at(8);
    let gh = u32_at(12);
    let pw = iw.div_ceil(64) * 64;
    let ph = ih.div_ceil(64) * 64;
    let full_gw = pw / 8;
    let full_gh = ph / 8;
    let s = coarse_flow_step(pw, ph);
    cells_buf.clear();
    let f32_at = |b: &[u8], o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let data = &raw_buf[16..];
    if gw == full_gw && gh == full_gh && s > 1 {
        let cgw = full_gw.div_ceil(s);
        let cgh = full_gh.div_ceil(s);
        let fgw = full_gw as usize;
        let su = s as usize;
        for cy in 0..cgh as usize {
            let fy = cy * su;
            for cx in 0..cgw as usize {
                let off = (fy * fgw + cx * su) * 32;
                let c = &data[off..off + 32];
                cells_buf.push(CoarseCell {
                    fx0: f32_at(c, 0),
                    fy0: f32_at(c, 4),
                    fx1: f32_at(c, 8),
                    fy1: f32_at(c, 12),
                    tex_grad: f32_at(c, 16),
                    diff_mad: f32_at(c, 20),
                    valid: f32_at(c, 24),
                    warped_diff: f32_at(c, 28),
                });
            }
        }
        Ok((iw, ih, cgw, cgh))
    } else {
        for c in data.as_chunks::<32>().0 {
            cells_buf.push(CoarseCell {
                fx0: f32_at(c, 0),
                fy0: f32_at(c, 4),
                fx1: f32_at(c, 8),
                fy1: f32_at(c, 12),
                tex_grad: f32_at(c, 16),
                diff_mad: f32_at(c, 20),
                valid: f32_at(c, 24),
                warped_diff: f32_at(c, 28),
            });
        }
        Ok((iw, ih, gw, gh))
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn median(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    let m = vals.len() / 2;
    vals.select_nth_unstable_by(m, |a, b| a.total_cmp(b));
    vals[m]
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut scenes_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut cfg = PanConfig::default();

    let mut i = 0;
    while i < args.len() {
        let next = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {}", args[*i - 1]))
        };
        let res: Result<(), String> = (|| match args[i].as_str() {
            "--scenes" => {
                scenes_path = Some(PathBuf::from(next(&mut i)?));
                Ok(())
            }
            "--out" => {
                out_path = Some(PathBuf::from(next(&mut i)?));
                Ok(())
            }
            "--m-cam-min" => {
                cfg.m_cam_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--inlier-min" => {
                cfg.inlier_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--still-bg-max" => {
                cfg.still_bg_max = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--still-bg-lowtex-max" => {
                cfg.still_bg_lowtex_max = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--quad-min" => {
                cfg.quad_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--dir-agree-min" => {
                cfg.dir_agree_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--temp-cos-min" => {
                cfg.temp_cos_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--mmad-max" => {
                cfg.mmad_max = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--min-mad" => {
                cfg.min_mad = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--dup-mad" => {
                cfg.dup_mad = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--tex-min" => {
                cfg.tex_min = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            "--cut-mad" => {
                cfg.cut_mad = next(&mut i)?.parse().map_err(|e| format!("{e}"))?;
                Ok(())
            }
            other => Err(format!("unknown flag {other}")),
        })();
        if let Err(e) = res {
            eprintln!("pan_eval: {e}");
            return ExitCode::from(2);
        }
        i += 1;
    }

    let Some(scenes_path) = scenes_path else {
        eprintln!("pan_eval: --scenes is required");
        return ExitCode::from(2);
    };
    let text = match fs::read_to_string(&scenes_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("pan_eval: read {}: {e}", scenes_path.display());
            return ExitCode::FAILURE;
        }
    };

    let mut det = PanDetector::new(cfg);
    let mut raw_buf: Vec<u8> = Vec::with_capacity(16 + 240 * 136 * 32);
    let mut cells_buf: Vec<CoarseCell> = Vec::with_capacity(240 * 136);
    let mut times_us_all: Vec<f64> = Vec::new();
    let mut times_us_1080: Vec<f64> = Vec::new();
    let mut warmup_left = 10usize;
    let mut scene_json: Vec<String> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 6 {
            eprintln!("pan_eval: malformed row: {line}");
            return ExitCode::FAILURE;
        }
        let name = cols[0];
        let tier = cols[1];
        let gt_class = cols[2];
        let expected_pan = cols[3] == "1" || cols[3].eq_ignore_ascii_case("true");
        let group = cols[4];
        let paths: Vec<&str> = cols[5].split(',').filter(|s| !s.is_empty()).collect();

        det.reset();
        let mut active_hits = 0u32;
        let mut active_total = 0u32;
        let mut dup_cnt = 0u32;
        let mut cut_cnt = 0u32;
        let mut max_run = 0u32;
        let mut max_m_cam = 0.0f32;
        let mut inl25s = Vec::new();
        let mut stills = Vec::new();
        let mut stills_lt = Vec::new();
        let mut dir_agrees = Vec::new();
        let mut mads = Vec::new();
        let mut sigmas = Vec::new();
        let mut min_quad = 4u8;
        let mut pred_pan = false;

        for p in paths {
            let (iw, ih, gw, gh) = match read_cflow_into(Path::new(p), &mut raw_buf, &mut cells_buf)
            {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("pan_eval: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if warmup_left > 0 {
                let _ = det.detect_pair(&cells_buf, gw, gh, iw, ih);
                det.reset();
                warmup_left -= 1;
            }
            let t0 = Instant::now();
            let est = det.detect_pair(&cells_buf, gw, gh, iw, ih);
            let us = t0.elapsed().as_secs_f64() * 1e6;
            if !est.is_dup && !est.is_cut {
                times_us_all.push(us);
                if iw >= 1900 && ih >= 1000 {
                    times_us_1080.push(us);
                }
            }
            if est.is_dup {
                dup_cnt += 1;
                continue;
            }
            if est.is_cut {
                cut_cnt += 1;
                continue;
            }
            active_total += 1;
            if est.pair_pan {
                active_hits += 1;
            }
            if est.is_pan {
                pred_pan = true;
            }
            max_run = max_run.max(est.run);
            max_m_cam = max_m_cam.max(est.m_cam);
            inl25s.push(est.inlier_frac_25);
            stills.push(est.a_still_bg);
            stills_lt.push(est.a_still_bg_lowtex);
            dir_agrees.push(est.dir_agree_frac);
            mads.push(est.mad);
            sigmas.push(est.sigma_bg);
            min_quad = min_quad.min(est.quad_ok_25);
        }
        if active_total == 0 {
            min_quad = 0;
        }
        scene_json.push(format!(
            concat!(
                "    {{\"name\":\"{}\",\"tier\":\"{}\",\"gt_class\":\"{}\",\"group\":\"{}\",",
                "\"expected_pan\":{},\"pred_pan\":{},\"pair_hits\":\"{}/{}\",\"dup\":{},\"cut\":{},",
                "\"max_run\":{},\"max_m_cam\":{:.4},\"med_inl25\":{:.4},\"med_still\":{:.4},\"med_still_lt\":{:.4},",
                "\"med_dir\":{:.4},\"min_quad\":{},\"med_mad\":{:.3},\"med_sigma_bg\":{:.3}}}"
            ),
            json_escape(name),
            json_escape(tier),
            json_escape(gt_class),
            json_escape(group),
            expected_pan,
            pred_pan,
            active_hits,
            active_total,
            dup_cnt,
            cut_cnt,
            max_run,
            max_m_cam,
            median(&mut inl25s),
            median(&mut stills),
            median(&mut stills_lt),
            median(&mut dir_agrees),
            min_quad,
            median(&mut mads),
            median(&mut sigmas),
        ));
    }

    times_us_all.sort_by(f64::total_cmp);
    times_us_1080.sort_by(f64::total_cmp);
    let timing_src = if times_us_1080.is_empty() {
        &times_us_all
    } else {
        &times_us_1080
    };
    let json = format!(
        concat!(
            "{{\n",
            "  \"config\": {{\"dup_mad\":{:.3},\"min_mad\":{:.3},\"cut_mad\":{:.2},\"tex_min\":{:.2},",
            "\"m_cam_min\":{:.3},\"mmad_max\":{:.2},\"inlier_min\":{:.3},\"still_bg_max\":{:.3},\"still_bg_lowtex_max\":{:.3},",
            "\"quad_min\":{},\"dir_agree_min\":{:.3},\"temp_cos_min\":{:.3},\"min_run\":{}}},\n",
            "  \"timing_1080p_us\": {{\"n\":{},\"p50\":{:.2},\"p95\":{:.2},\"p99\":{:.2},\"max\":{:.2}}},\n",
            "  \"timing_all_us\": {{\"n\":{},\"p50\":{:.2},\"p95\":{:.2},\"p99\":{:.2},\"max\":{:.2}}},\n",
            "  \"scenes\": [\n{}\n  ]\n",
            "}}\n"
        ),
        cfg.dup_mad,
        cfg.min_mad,
        cfg.cut_mad,
        cfg.tex_min,
        cfg.m_cam_min,
        cfg.mmad_max,
        cfg.inlier_min,
        cfg.still_bg_max,
        cfg.still_bg_lowtex_max,
        cfg.quad_min,
        cfg.dir_agree_min,
        cfg.temp_cos_min,
        cfg.min_run,
        times_us_1080.len(),
        pct(timing_src, 0.50),
        pct(timing_src, 0.95),
        pct(timing_src, 0.99),
        timing_src.last().copied().unwrap_or(0.0),
        times_us_all.len(),
        pct(&times_us_all, 0.50),
        pct(&times_us_all, 0.95),
        pct(&times_us_all, 0.99),
        times_us_all.last().copied().unwrap_or(0.0),
        scene_json.join(",\n"),
    );
    if let Some(p) = out_path {
        if let Err(e) = fs::write(&p, &json) {
            eprintln!("pan_eval: write {}: {e}", p.display());
            return ExitCode::FAILURE;
        }
    } else {
        print!("{json}");
    }
    ExitCode::SUCCESS
}
