//! Flow-space 4-DOF similarity RANSAC + closed-form Huber IRLS pan detector.
//!
//! Consumes the `s = 8` coarse flow grid produced by `rpv-nn`'s `extract_s8_flow` pass
//! (2 `vec4<f32>` = 32 bytes per 8x8 cell). Direct 4-DOF similarity `(tx, ty, s, r)` cannot shear,
//! rejecting static-background + moving-foreground traps while staying locked onto true camera
//! pans, zooms, dollies, and rolls (even with static credits overlays).
//!
//! A guarded 6-DOF affine polish on similarity inliers produces `h_cam: [f32; 6]` in internal
//! pixel coordinates matching `RifePanParams::h_cam`.

const SQRT_2_3: f32 = 0.816_496_6; // sqrt(2 / 3), RMS radius of (x, y) over [-1, 1]^2.

/// Maximum cell count emitted by `rpv-nn`'s `extract_s8_flow_wgsl`.
pub const COARSE_FLOW_MAX_CELLS: u32 = 1100;

/// Deterministic stride on the `s = 8` grid (`(pw/8) x (ph/8)`) matching `extract_s8_flow_wgsl`.
pub fn coarse_flow_step(pw: u32, ph: u32) -> u32 {
    let full_gw = pw / 8;
    let full_gh = ph / 8;
    let mut s = 1u32;
    while full_gw.div_ceil(s) * full_gh.div_ceil(s) > COARSE_FLOW_MAX_CELLS {
        s += 1;
    }
    s
}

/// Exact 32-byte layout emitted per 8x8 cell by `extract_s8_flow_wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CoarseCell {
    pub fx0: f32,
    pub fy0: f32,
    pub fx1: f32,
    pub fy1: f32,
    pub tex_grad: f32,
    pub diff_mad: f32,
    pub valid: f32,
    pub warped_diff: f32,
}

/// Converts a raw slice of `f32` (`8 * cell_count` floats) into `CoarseCell` values.
pub fn cells_from_f32(raw: &[f32]) -> Vec<CoarseCell> {
    let mut out = Vec::with_capacity(raw.len() / 8);
    for c in raw.as_chunks::<8>().0 {
        out.push(CoarseCell {
            fx0: c[0],
            fy0: c[1],
            fx1: c[2],
            fy1: c[3],
            tex_grad: c[4],
            diff_mad: c[5],
            valid: c[6],
            warped_diff: c[7],
        });
    }
    out
}

/// Tunable thresholds for [`PanDetector`].
#[derive(Clone, Copy, Debug)]
pub struct PanConfig {
    /// Frame-pair luma/RGB MAD below which the pair is treated as a duplicate frame (skipped).
    pub dup_mad: f32,
    /// Minimum MAD to accept a non-static pair (rejects RIFE INT8 DC bias on static shots).
    pub min_mad: f32,
    /// MAD above which the pair is classified as a cut (resets hysteresis immediately).
    pub cut_mad: f32,
    /// Primary per-cell texture gradient threshold (8-bit units).
    pub tex_min: f32,
    /// Minimum RMS camera displacement `m_cam` in internal pixels.
    pub m_cam_min: f32,
    /// Upper bound on `m_cam / max(mad, 0.5)` to reject hallucinated motion on flat shots.
    pub mmad_max: f32,
    /// Minimum fraction of textured cells matching the 4-DOF model within `max(1.0, 0.25 * pm)`.
    pub inlier_min: f32,
    /// Maximum fraction of textured cells that appear still while the model predicts motion.
    pub still_bg_max: f32,
    /// Maximum fraction of low-contrast (`tex_grad >= 0.75`) cells that appear still while the
    /// model predicts motion (catches dark static walls dropped by `tex_min`).
    pub still_bg_lowtex_max: f32,
    /// Minimum number of quadrants (out of 4) with `>= 3` textured cells and `>= 25%` inliers.
    pub quad_min: u8,
    /// Optional directional parallax fallback agreement (`> 1.0` disables the fallback).
    pub dir_agree_min: f32,
    /// Minimum cosine similarity between consecutive 4D isometric motion vectors.
    pub temp_cos_min: f32,
    /// Consecutive coherent pan pairs required to enter active pan state.
    pub min_run: u32,
    /// Number of deterministic 2-point RANSAC trials.
    pub ransac_iters: usize,
    /// Maximum strided sample count used during RANSAC scoring.
    pub max_ransac_samples: usize,
    /// Maximum strided sample count used during Huber IRLS refinement.
    pub max_irls_samples: usize,
}

impl Default for PanConfig {
    fn default() -> Self {
        Self {
            dup_mad: 0.35,
            min_mad: 0.50,
            cut_mad: 38.0,
            tex_min: 2.5,
            m_cam_min: 1.0,
            mmad_max: 10.0,
            inlier_min: 0.38,
            still_bg_max: 0.18,
            still_bg_lowtex_max: 0.26,
            quad_min: 3,
            dir_agree_min: 0.55,
            temp_cos_min: 0.75,
            min_run: 2,
            ransac_iters: 48,
            max_ransac_samples: 128,
            max_irls_samples: 160,
        }
    }
}

/// Detection outcome and estimated camera displacement field for one frame pair.
#[derive(Clone, Copy, Debug, Default)]
pub struct PanEstimate {
    pub is_dup: bool,
    pub is_cut: bool,
    pub pair_pan: bool,
    pub is_pan: bool,
    pub run: u32,
    pub m_cam: f32,
    pub mad: f32,
    pub wdiff_med: f32,
    pub inlier_frac_15: f32,
    pub inlier_frac_25: f32,
    pub a_still_bg: f32,
    pub a_still_bg_lowtex: f32,
    pub quad_ok_25: u8,
    pub dir_agree_frac: f32,
    pub dir_quad_ok: u8,
    pub valid_textured: u32,
    /// `[tx, ty, s, r]` in normalized `[-1, 1]^2` coordinates.
    pub sim4: [f32; 4],
    /// `(h0, h1, h2, h3, h4, h5)` in internal pixel coordinates matching `RifePanParams::h_cam`.
    pub h_cam: [f32; 6],
    /// Estimated shot noise floor in 8-bit levels (`[0.0, 20.0]`).
    pub sigma_bg: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct TexSample {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    mag2: f32,
    diff_mad: f32,
    quad: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct SigmaSample {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    tex_grad: f32,
    warped_diff: f32,
}

/// Stateful per-stream pan detector with zero steady-state allocations.
pub struct PanDetector {
    cfg: PanConfig,
    run: u32,
    prev_w: Option<[f32; 4]>,
    in_pan: bool,
    tex_buf: Vec<TexSample>,
    rx: Vec<f32>,
    ry: Vec<f32>,
    ru: Vec<f32>,
    rv: Vec<f32>,
    irls_buf: Vec<Sample>,
    irls_w: Vec<f32>,
    sigma_buf: Vec<SigmaSample>,
    lowtex_still_xy: Vec<(f32, f32)>,
    wdiff_scratch: Vec<f32>,
}

impl PanDetector {
    pub fn new(cfg: PanConfig) -> Self {
        let r_cap = cfg.max_ransac_samples.max(16);
        let i_cap = cfg.max_irls_samples.max(16);
        Self {
            cfg,
            run: 0,
            prev_w: None,
            in_pan: false,
            tex_buf: Vec::with_capacity(4096),
            rx: Vec::with_capacity(r_cap),
            ry: Vec::with_capacity(r_cap),
            ru: Vec::with_capacity(r_cap),
            rv: Vec::with_capacity(r_cap),
            irls_buf: Vec::with_capacity(i_cap),
            irls_w: Vec::with_capacity(i_cap),
            sigma_buf: Vec::with_capacity(128),
            lowtex_still_xy: Vec::with_capacity(2048),
            wdiff_scratch: Vec::with_capacity(128),
        }
    }

    pub fn config(&self) -> PanConfig {
        self.cfg
    }

    pub fn reset(&mut self) {
        self.run = 0;
        self.prev_w = None;
        self.in_pan = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_grid(
        &mut self,
        cells: &[CoarseCell],
        gw: usize,
        gh: usize,
        cx0: f32,
        cy0: f32,
        inv_hx: f32,
        inv_hy: f32,
        step: usize,
        cell_step: u32,
        tex_thresh: f32,
    ) -> (f32, u32, u32) {
        self.tex_buf.clear();
        self.sigma_buf.clear();
        self.lowtex_still_xy.clear();
        let hm = gh / 2;
        let wm = gw / 2;
        let est_cells = gw.div_ceil(step) * gh.div_ceil(step);
        let sig_stride = (est_cells / 128).max(1);
        let lt_stride = if est_cells > 2048 {
            (est_cells / 2048).max(1)
        } else {
            1
        };
        let cell_px = cell_step as f32 * 8.0;
        let step_x_dx = (step as f32 * cell_px) * inv_hx;
        let x_start = (3.5 - cx0) * inv_hx;

        let mut mad_sum = 0.0f32;
        let mut valid_cnt = 0u32;
        let mut lowtex_valid = 0u32;
        let mut sig_rem = 1usize;
        let mut lt_rem = 1usize;

        for cy in (0..gh).step_by(step) {
            let row = &cells[cy * gw..cy * gw + gw];
            let qy = u8::from(cy >= hm) * 2;
            let y = (cy as f32 * cell_px + 3.5 - cy0) * inv_hy;
            let mut x = x_start;
            for cx in (0..gw).step_by(step) {
                let c = &row[cx];
                if c.valid > 0.5 {
                    mad_sum += c.diff_mad;
                    valid_cnt += 1;

                    let u = c.fx1 - c.fx0;
                    let v = c.fy1 - c.fy0;
                    let mag2 = u * u + v * v;

                    sig_rem -= 1;
                    if sig_rem == 0 {
                        sig_rem = sig_stride;
                        if self.sigma_buf.len() < 128 {
                            self.sigma_buf.push(SigmaSample {
                                x,
                                y,
                                u,
                                v,
                                tex_grad: c.tex_grad,
                                warped_diff: c.warped_diff,
                            });
                        }
                    }

                    if c.tex_grad >= 0.75 {
                        lt_rem -= 1;
                        if lt_rem == 0 {
                            lt_rem = lt_stride;
                            lowtex_valid += 1;
                            if mag2 < 0.25 && c.diff_mad < 1.5 && self.lowtex_still_xy.len() < 2048
                            {
                                self.lowtex_still_xy.push((x, y));
                            }
                        }
                        if c.tex_grad >= tex_thresh {
                            self.tex_buf.push(TexSample {
                                x,
                                y,
                                u,
                                v,
                                mag2,
                                diff_mad: c.diff_mad,
                                quad: qy + u8::from(cx >= wm),
                            });
                        }
                    }
                }
                x += step_x_dx;
            }
        }
        let mad = if valid_cnt > 0 {
            mad_sum / valid_cnt as f32
        } else {
            0.0
        };
        (mad, valid_cnt, lowtex_valid)
    }

    /// Classifies one frame pair from `extract_s8_flow` output (`gw * gh` cells).
    pub fn detect_pair(
        &mut self,
        cells: &[CoarseCell],
        gw: u32,
        gh: u32,
        iw: u32,
        ih: u32,
    ) -> PanEstimate {
        let mut out = PanEstimate::default();
        let total = (gw as usize).saturating_mul(gh as usize);
        if total == 0 || cells.len() < total || iw == 0 || ih == 0 {
            self.reset();
            return out;
        }
        let cells = &cells[..total];
        let gwu = gw as usize;
        let ghu = gh as usize;
        let cx0 = 0.5 * iw as f32;
        let cy0 = 0.5 * ih as f32;
        let inv_hx = 1.0 / cx0.max(1.0);
        let inv_hy = 1.0 / cy0.max(1.0);

        let pw = iw.div_ceil(64) * 64;
        let ph = ih.div_ceil(64) * 64;
        let full_gw = pw / 8;
        let full_gh = ph / 8;
        let gpu_step = coarse_flow_step(pw, ph);
        let cell_step = if gw >= iw / 8 {
            1
        } else if gw == full_gw.div_ceil(gpu_step) && gh == full_gh.div_ceil(gpu_step) {
            gpu_step
        } else {
            ((full_gw + gw / 2) / gw).max(1)
        };

        // Single-pass 2D strided scan (step=1 directly on compact GPU grids <= 1100 cells).
        let step = ((total as f32 / 1500.0).sqrt().ceil() as usize).max(1);
        let (mut mad, mut valid_cnt, mut lowtex_valid) = self.scan_grid(
            cells,
            gwu,
            ghu,
            cx0,
            cy0,
            inv_hx,
            inv_hy,
            step,
            cell_step,
            self.cfg.tex_min,
        );
        if self.tex_buf.len() < 48 && step > 1 {
            let step2 = (step / 2).max(1);
            (mad, valid_cnt, lowtex_valid) = self.scan_grid(
                cells,
                gwu,
                ghu,
                cx0,
                cy0,
                inv_hx,
                inv_hy,
                step2,
                cell_step,
                self.cfg.tex_min,
            );
        }
        if valid_cnt == 0 {
            self.reset();
            return out;
        }

        let wdiff_med = median_warped_diff(&self.sigma_buf, &mut self.wdiff_scratch);
        out.mad = mad;
        out.wdiff_med = wdiff_med;

        // Invariant 1: duplicate frames skip hysteresis; cuts/static frames reset immediately.
        if mad < self.cfg.dup_mad {
            out.is_dup = true;
            out.is_pan = self.in_pan;
            out.run = self.run;
            out.sigma_bg = estimate_sigma_bg(&self.sigma_buf, &mut self.wdiff_scratch, None);
            return out;
        }
        // Warped-residual cut guard: high-contrast ink tilts can have mad > cut_mad while
        // still matching cleanly after flow warp (low wdiff_med).
        if mad > self.cfg.cut_mad && (wdiff_med > 0.55 * mad || wdiff_med > 18.0) {
            self.reset();
            out.is_cut = true;
            return out;
        }
        if self.tex_buf.len() < 16 {
            (mad, valid_cnt, lowtex_valid) =
                self.scan_grid(cells, gwu, ghu, cx0, cy0, inv_hx, inv_hy, 1, cell_step, 1.0);
            out.mad = mad;
            if valid_cnt == 0 {
                self.reset();
                return out;
            }
        }
        let n_tex = self.tex_buf.len();
        out.valid_textured = n_tex as u32;
        if mad < self.cfg.min_mad || n_tex < 12 {
            self.reset();
            out.sigma_bg = estimate_sigma_bg(&self.sigma_buf, &mut self.wdiff_scratch, None);
            return out;
        }

        // Build compact SoA sample buffers for zero-sqrt SIMD-friendly RANSAC.
        let r_cap = self.cfg.max_ransac_samples.max(16);
        let r_stride = n_tex.div_ceil(r_cap).max(1);
        self.rx.clear();
        self.ry.clear();
        self.ru.clear();
        self.rv.clear();
        for k in (0..n_tex).step_by(r_stride) {
            let p = self.tex_buf[k];
            self.rx.push(p.x);
            self.ry.push(p.y);
            self.ru.push(p.u);
            self.rv.push(p.v);
        }

        // Direct 4-DOF similarity RANSAC (2-point minimal sample cannot shear; division-free SIMD).
        let nr = self.rx.len();
        let (rx, ry, ru, rv) = (
            &self.rx[..nr],
            &self.ry[..nr],
            &self.ru[..nr],
            &self.rv[..nr],
        );
        let nr64 = nr as u64;
        let early_exit_score = ((nr as u32) * 80) / 100;
        let n4 = nr & !3;
        let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ (n_tex as u64);
        let mov_m2_min = 0.81 * self.cfg.m_cam_min * self.cfg.m_cam_min;
        let mut best_score = 0u32;
        let mut best_sim = [0.0f32; 4]; // [tx, ty, s, r]
        let mut best_mov_score = 0u32;
        let mut best_mov_sim = [0.0f32; 4];
        for _ in 0..self.cfg.ransac_iters {
            let i = (((xorshift64(&mut rng) as u32) as u64 * nr64) >> 32) as usize;
            let mut j = (((xorshift64(&mut rng) as u32) as u64 * nr64) >> 32) as usize;
            if i == j {
                j += 1;
                if j == nr {
                    j = 0;
                }
            }
            let (ax, ay, au, av) = (rx[i], ry[i], ru[i], rv[i]);
            let dx = rx[j] - ax;
            let dy = ry[j] - ay;
            let d2 = dx * dx + dy * dy;
            if d2 < 0.04 {
                continue;
            }
            let du = ru[j] - au;
            let dv = rv[j] - av;
            let inv_d2 = 1.0 / d2;
            let s = (dx * du + dy * dv) * inv_d2;
            let r = (dx * dv - dy * du) * inv_d2;
            let tx = au - s * ax + r * ay;
            let ty = av - r * ax - s * ay;

            let mut acc = [0u32; 4];
            let mut k = 0usize;
            while k < n4 {
                for (m, slot) in acc.iter_mut().enumerate() {
                    let idx = k + m;
                    let x = rx[idx];
                    let y = ry[idx];
                    let pu = tx + s * x - r * y;
                    let pv = ty + r * x + s * y;
                    let pm2 = pu * pu + pv * pv;
                    let thr2 = (0.0625 * pm2).max(1.0);
                    let ex = pu - ru[idx];
                    let ey = pv - rv[idx];
                    let err2 = ex * ex + ey * ey;
                    *slot += u32::from(err2 < thr2);
                }
                k += 4;
            }
            let mut score = acc[0] + acc[1] + acc[2] + acc[3];
            while k < nr {
                let x = rx[k];
                let y = ry[k];
                let pu = tx + s * x - r * y;
                let pv = ty + r * x + s * y;
                let pm2 = pu * pu + pv * pv;
                let thr2 = (0.0625 * pm2).max(1.0);
                let ex = pu - ru[k];
                let ey = pv - rv[k];
                let err2 = ex * ex + ey * ey;
                score += u32::from(err2 < thr2);
                k += 1;
            }
            if score > best_score {
                best_score = score;
                best_sim = [tx, ty, s, r];
            }
            let m_cand2 = tx * tx + ty * ty + (2.0 / 3.0) * (s * s + r * r);
            if m_cand2 >= mov_m2_min && score > best_mov_score {
                best_mov_score = score;
                best_mov_sim = [tx, ty, s, r];
            }
            if best_score >= early_exit_score {
                break;
            }
        }
        let m_best2 = best_sim[0] * best_sim[0]
            + best_sim[1] * best_sim[1]
            + (2.0 / 3.0) * (best_sim[2] * best_sim[2] + best_sim[3] * best_sim[3]);
        if m_best2 < self.cfg.m_cam_min * self.cfg.m_cam_min
            && best_mov_score >= ((nr as u32) * 35) / 100
        {
            best_sim = best_mov_sim;
            best_score = best_mov_score;
        }

        // Build strided sample buffer for closed-form 3-step Huber IRLS.
        let i_cap = self.cfg.max_irls_samples.max(16);
        let i_stride = n_tex.div_ceil(i_cap).max(1);
        self.irls_buf.clear();
        self.irls_w.clear();
        let mut init_inliers = 0usize;
        let [mut tx, mut ty, mut s, mut r] = best_sim;
        for k in (0..n_tex).step_by(i_stride) {
            let t = self.tex_buf[k];
            let p = Sample {
                x: t.x,
                y: t.y,
                u: t.u,
                v: t.v,
            };
            let pu = tx + s * p.x - r * p.y;
            let pv = ty + r * p.x + s * p.y;
            let pm2 = pu * pu + pv * pv;
            let thr2 = (0.0625 * pm2).max(1.0);
            let ex = pu - p.u;
            let ey = pv - p.v;
            let err2 = ex * ex + ey * ey;
            let w = if best_score > 0 && err2 <= thr2 {
                init_inliers += 1;
                1.0
            } else {
                0.0
            };
            self.irls_buf.push(p);
            self.irls_w.push(w);
        }
        if init_inliers < 6 {
            self.irls_w.fill(1.0);
            s = 0.0;
            r = 0.0;
            tx = median_f32(&mut self.ru[..nr]);
            ty = median_f32(&mut self.rv[..nr]);
        }

        // Closed-form centered 4-DOF Huber IRLS (3 steps, zero matrix inversion, zero hypot).
        for iter in 0..3 {
            let mut ws = 0.0f32;
            let (mut xb, mut yb, mut ub, mut vb) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for (p, &w) in self.irls_buf.iter().zip(&self.irls_w) {
                if w <= 0.0 {
                    continue;
                }
                ws += w;
                xb += w * p.x;
                yb += w * p.y;
                ub += w * p.u;
                vb += w * p.v;
            }
            if ws <= 1e-6 {
                break;
            }
            let inv_w = 1.0 / ws;
            xb *= inv_w;
            yb *= inv_w;
            ub *= inv_w;
            vb *= inv_w;

            let (mut den, mut ns, mut nr_num) = (0.0f32, 0.0f32, 0.0f32);
            for (p, &w) in self.irls_buf.iter().zip(&self.irls_w) {
                if w <= 0.0 {
                    continue;
                }
                let dx = p.x - xb;
                let dy = p.y - yb;
                let du = p.u - ub;
                let dv = p.v - vb;
                den += w * (dx * dx + dy * dy);
                ns += w * (dx * du + dy * dv);
                nr_num += w * (dx * dv - dy * du);
            }
            let (sn, rn) = if den > 1e-4 {
                (ns / den, nr_num / den)
            } else {
                (0.0, 0.0)
            };
            tx = ub - sn * xb + rn * yb;
            ty = vb - rn * xb - sn * yb;
            s = sn;
            r = rn;

            if iter < 2 {
                for (p, w) in self.irls_buf.iter().zip(&mut self.irls_w) {
                    let pu = tx + s * p.x - r * p.y;
                    let pv = ty + r * p.x + s * p.y;
                    let pm2 = pu * pu + pv * pv;
                    let delta2 = (0.04 * pm2).max(0.5625);
                    let ex = pu - p.u;
                    let ey = pv - p.v;
                    let err2 = ex * ex + ey * ey;
                    *w = if err2 <= delta2 {
                        1.0
                    } else if err2 <= 4.0 * delta2 {
                        (delta2 / err2).sqrt()
                    } else {
                        0.0
                    };
                }
            }
        }

        // Exact L2 RMS displacement over [-1, 1]^2.
        let m_cam = (tx * tx + ty * ty + (2.0 / 3.0) * (s * s + r * r)).sqrt();
        out.sim4 = [tx, ty, s, r];
        out.m_cam = m_cam;

        // Metric pass over compact textured samples + normal matrix for guarded 6-DOF polish.
        let mut inl15 = 0u32;
        let mut inl25 = 0u32;
        let mut still_bg = 0u32;
        let mut dir_ok = 0u32;
        let mut q_tex = [0u32; 4];
        let mut q_inl25 = [0u32; 4];
        let mut q_dir = [0u32; 4];

        // Normal equations A * pu6 = bu, A * pv6 = bv for [1, x, y] (f32 accum, f64 solve).
        let (mut a00f, mut a01f, mut a02f, mut a11f, mut a12f, mut a22f) =
            (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let (mut bu0f, mut bu1f, mut bu2f) = (0.0f32, 0.0f32, 0.0f32);
        let (mut bv0f, mut bv1f, mut bv2f) = (0.0f32, 0.0f32, 0.0f32);

        for p in &self.tex_buf {
            let q = usize::from(p.quad);
            q_tex[q] += 1;

            let pu = tx + s * p.x - r * p.y;
            let pv = ty + r * p.x + s * p.y;
            let pm2 = pu * pu + pv * pv;
            let ex = pu - p.u;
            let ey = pv - p.v;
            let err2 = ex * ex + ey * ey;

            if err2 <= (0.0225 * pm2).max(0.5625) {
                inl15 += 1;
            }
            if err2 <= (0.0625 * pm2).max(1.0) {
                inl25 += 1;
                q_inl25[q] += 1;
                a00f += 1.0;
                a01f += p.x;
                a02f += p.y;
                a11f += p.x * p.x;
                a12f += p.x * p.y;
                a22f += p.y * p.y;
                bu0f += p.u;
                bu1f += p.x * p.u;
                bu2f += p.y * p.u;
                bv0f += p.v;
                bv1f += p.x * p.v;
                bv2f += p.y * p.v;
            }
            if p.mag2 < 0.1225 && p.diff_mad < 3.0 && pm2 >= 0.4225 {
                still_bg += 1;
            }
            if pm2 >= 0.64 && p.mag2 >= 0.16 && p.mag2 >= 0.1225 * pm2 && p.mag2 <= 9.0 * pm2 {
                let dot = p.u * pu + p.v * pv;
                if dot > 0.0 && dot * dot >= 0.64 * p.mag2 * pm2 {
                    dir_ok += 1;
                    q_dir[q] += 1;
                }
            }
        }
        let (a00, a01, a02, a11, a12, a22) = (
            f64::from(a00f),
            f64::from(a01f),
            f64::from(a02f),
            f64::from(a11f),
            f64::from(a12f),
            f64::from(a22f),
        );
        let (bu0, bu1, bu2) = (f64::from(bu0f), f64::from(bu1f), f64::from(bu2f));
        let (bv0, bv1, bv2) = (f64::from(bv0f), f64::from(bv1f), f64::from(bv2f));

        let inv_ntex = 1.0 / n_tex as f32;
        out.inlier_frac_15 = inl15 as f32 * inv_ntex;
        out.inlier_frac_25 = inl25 as f32 * inv_ntex;
        out.a_still_bg = still_bg as f32 * inv_ntex;
        out.dir_agree_frac = dir_ok as f32 * inv_ntex;

        // Low-contrast still-background veto (catches dark static walls dropped by tex_min).
        let mut lowtex_still = 0u32;
        for &(x, y) in &self.lowtex_still_xy {
            let pu = tx + s * x - r * y;
            let pv = ty + r * x + s * y;
            if pu * pu + pv * pv >= 0.4225 {
                lowtex_still += 1;
            }
        }
        out.a_still_bg_lowtex = if lowtex_valid > 0 {
            lowtex_still as f32 / lowtex_valid as f32
        } else {
            0.0
        };

        let mut quad_ok_25 = 0u8;
        let mut dir_quad_ok = 0u8;
        for q in 0..4 {
            if q_tex[q] >= 3 {
                let qt = q_tex[q] as f32;
                if q_inl25[q] as f32 / qt >= 0.25 {
                    quad_ok_25 += 1;
                }
                if q_dir[q] as f32 / qt >= 0.35 {
                    dir_quad_ok += 1;
                }
            }
        }
        out.quad_ok_25 = quad_ok_25;
        out.dir_quad_ok = dir_quad_ok;

        // Guarded 6-DOF affine polish on similarity inliers -> pixel-space h_cam.
        let (mut txn, mut a11n, mut a12n, mut tyn, mut a21n, mut a22n) = (tx, s, -r, ty, r, s);
        if inl25 >= 6 {
            let det = a00 * (a11 * a22 - a12 * a12) - a01 * (a01 * a22 - a12 * a02)
                + a02 * (a01 * a12 - a11 * a02);
            if det.abs() > 1e-4 {
                let inv_det = 1.0 / det;
                let solve = |b0: f64, b1: f64, b2: f64| -> (f64, f64, f64) {
                    let d0 = b0 * (a11 * a22 - a12 * a12) - a01 * (b1 * a22 - a12 * b2)
                        + a02 * (b1 * a12 - a11 * b2);
                    let d1 = a00 * (b1 * a22 - a12 * b2) - b0 * (a01 * a22 - a12 * a02)
                        + a02 * (a01 * b2 - b1 * a02);
                    let d2 = a00 * (a11 * b2 - b1 * a12) - a01 * (a01 * b2 - b1 * a02)
                        + b0 * (a01 * a12 - a11 * a02);
                    (d0 * inv_det, d1 * inv_det, d2 * inv_det)
                };
                let (ptx, p11, p12) = solve(bu0, bu1, bu2);
                let (pty, p21, p22) = solve(bv0, bv1, bv2);
                let non_sim = ((p11 - p22) * (p11 - p22) + (p12 + p21) * (p12 + p21)).sqrt() as f32
                    / m_cam.max(1.0);
                if non_sim <= 0.40
                    && ptx.is_finite()
                    && p11.is_finite()
                    && p12.is_finite()
                    && pty.is_finite()
                    && p21.is_finite()
                    && p22.is_finite()
                {
                    txn = ptx as f32;
                    a11n = p11 as f32;
                    a12n = p12 as f32;
                    tyn = pty as f32;
                    a21n = p21 as f32;
                    a22n = p22 as f32;
                }
            }
        }
        let h0 = a11n * inv_hx;
        let h1 = a12n * inv_hy;
        let h2 = txn - h0 * cx0 - h1 * cy0;
        let h3 = a21n * inv_hx;
        let h4 = a22n * inv_hy;
        let h5 = tyn - h3 * cx0 - h4 * cy0;
        out.h_cam = [h0, h1, h2, h3, h4, h5];

        // Estimate shot noise floor sigma_bg from cached sigma_buf (zero rescan of cells).
        out.sigma_bg = estimate_sigma_bg(&self.sigma_buf, &mut self.wdiff_scratch, Some(out.sim4));

        // Invariants 2 & 3: speed/MAD sanity + spatial consensus + still-BG vetoes.
        let motion_ok = m_cam >= self.cfg.m_cam_min && (m_cam / mad.max(0.5)) <= self.cfg.mmad_max;
        let primary_ok =
            out.inlier_frac_25 >= self.cfg.inlier_min && out.quad_ok_25 >= self.cfg.quad_min;
        let parallax_ok = self.cfg.dir_agree_min <= 1.0
            && out.quad_ok_25 >= self.cfg.quad_min
            && out.inlier_frac_25 >= 0.25
            && out.dir_agree_frac >= self.cfg.dir_agree_min
            && out.dir_quad_ok >= 3
            && out.a_still_bg <= 0.03
            && wdiff_med <= 0.45 * mad.max(0.5);
        let spatial_ok = out.a_still_bg <= self.cfg.still_bg_max
            && out.a_still_bg_lowtex <= self.cfg.still_bg_lowtex_max
            && (primary_ok || parallax_ok);
        let pair_pan = motion_ok && spatial_ok;
        out.pair_pan = pair_pan;

        // Invariant 4: 4D isometric temporal coherence, zero carry-over hold.
        if pair_pan {
            let w = [tx, ty, s * SQRT_2_3, r * SQRT_2_3];
            let coherent = self
                .prev_w
                .is_some_and(|pw| cos_4d(pw, w) >= self.cfg.temp_cos_min);
            if coherent {
                self.run += 1;
            } else {
                self.run = 1;
            }
            self.prev_w = Some(w);
            self.in_pan = self.run >= self.cfg.min_run;
        } else {
            self.reset();
        }
        out.run = self.run;
        out.is_pan = self.in_pan;
        out
    }
}

#[inline]
fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[inline]
fn cos_4d(a: [f32; 4], b: [f32; 4]) -> f32 {
    let na2 = a[0] * a[0] + a[1] * a[1] + a[2] * a[2] + a[3] * a[3];
    let nb2 = b[0] * b[0] + b[1] * b[1] + b[2] * b[2] + b[3] * b[3];
    if na2 < 1e-12 || nb2 < 1e-12 {
        return 0.0;
    }
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    dot / (na2 * nb2).sqrt()
}

fn median_f32(buf: &mut [f32]) -> f32 {
    if buf.is_empty() {
        return 0.0;
    }
    let mid = buf.len() / 2;
    buf.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    buf[mid]
}

fn median_warped_diff(sigma_buf: &[SigmaSample], scratch: &mut Vec<f32>) -> f32 {
    scratch.clear();
    for s in sigma_buf {
        scratch.push(s.warped_diff);
    }
    median_f32(scratch)
}

/// Estimates `sigma_bg` (8-bit levels, `[0.0, 20.0]`) as the median of `warped_diff` over cached
/// strided valid samples (preferring low-texture inlier cells to ignore foreground edges).
fn estimate_sigma_bg(
    sigma_buf: &[SigmaSample],
    scratch: &mut Vec<f32>,
    sim: Option<[f32; 4]>,
) -> f32 {
    scratch.clear();
    if let Some([tx, ty, s, r]) = sim {
        for p in sigma_buf {
            if p.tex_grad >= 15.0 {
                continue;
            }
            let pu = tx + s * p.x - r * p.y;
            let pv = ty + r * p.x + s * p.y;
            let pm2 = pu * pu + pv * pv;
            let ex = pu - p.u;
            let ey = pv - p.v;
            if ex * ex + ey * ey <= (0.0625 * pm2).max(1.0) {
                scratch.push(p.warped_diff);
            }
        }
    }
    if scratch.len() < 16 {
        scratch.clear();
        for p in sigma_buf {
            scratch.push(p.warped_diff);
        }
    }
    if scratch.is_empty() {
        return 0.0;
    }
    median_f32(scratch).clamp(0.0, 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_grid(
        gw: u32,
        gh: u32,
        iw: u32,
        ih: u32,
        mut cell_fn: impl FnMut(u32, u32, f32, f32) -> CoarseCell,
    ) -> Vec<CoarseCell> {
        let cx0 = 0.5 * iw as f32;
        let cy0 = 0.5 * ih as f32;
        let mut out = Vec::with_capacity((gw * gh) as usize);
        for cy in 0..gh {
            for cx in 0..gw {
                let xn = (cx as f32 * 8.0 + 3.5 - cx0) / cx0.max(1.0);
                let yn = (cy as f32 * 8.0 + 3.5 - cy0) / cy0.max(1.0);
                out.push(cell_fn(cx, cy, xn, yn));
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn sim_cell(
        tx: f32,
        ty: f32,
        s: f32,
        r: f32,
        xn: f32,
        yn: f32,
        mad: f32,
        wd: f32,
    ) -> CoarseCell {
        let u = tx + s * xn - r * yn;
        let v = ty + r * xn + s * yn;
        CoarseCell {
            fx0: -0.5 * u,
            fy0: -0.5 * v,
            fx1: 0.5 * u,
            fy1: 0.5 * v,
            tex_grad: 12.0,
            diff_mad: mad,
            valid: 1.0,
            warped_diff: wd,
        }
    }

    #[test]
    fn pure_diagonal_pan_enters_on_second_frame_with_exact_h_cam() {
        let (iw, ih) = (1920u32, 1080u32);
        let (gw, gh) = (iw.div_ceil(64) * 8, ih.div_ceil(64) * 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, cy, xn, yn| {
            let valid = if cx * 8 < iw && cy * 8 < ih { 1.0 } else { 0.0 };
            let mut c = sim_cell(6.0, -3.5, 0.0, 0.0, xn, yn, 8.0, 1.5);
            c.valid = valid;
            c
        });
        let mut det = PanDetector::new(PanConfig::default());
        let e1 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e1.pair_pan && !e1.is_pan && e1.run == 1);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e2.is_pan && e2.run == 2);
        for (sx, sy) in [
            (0.0f32, 0.0),
            (1919.0, 0.0),
            (0.0, 1079.0),
            (1919.0, 1079.0),
        ] {
            let du = e2.h_cam[0] * sx + e2.h_cam[1] * sy + e2.h_cam[2];
            let dv = e2.h_cam[3] * sx + e2.h_cam[4] * sy + e2.h_cam[5];
            assert!((du - 6.0).abs() < 1e-3, "du={du}");
            assert!((dv + 3.5).abs() < 1e-3, "dv={dv}");
        }
    }

    #[test]
    fn pure_zoom_push_in_is_not_vetoed_at_focus_of_expansion() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(0.0, 0.0, 2.0, 0.0, xn, yn, 4.0, 1.0)
        });
        let mut det = PanDetector::new(PanConfig::default());
        let _ = det.detect_pair(&cells, gw, gh, iw, ih);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e2.is_pan, "zoom should pass: {e2:?}");
        assert!(e2.a_still_bg < 0.05, "a_still_bg={}", e2.a_still_bg);
        assert!((e2.sim4[2] - 2.0).abs() < 1e-2);
    }

    #[test]
    fn pure_roll_rotation_estimates_exact_h_cam() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(0.0, 0.0, 0.0, 2.5, xn, yn, 5.0, 1.0)
        });
        let mut det = PanDetector::new(PanConfig::default());
        let _ = det.detect_pair(&cells, gw, gh, iw, ih);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e2.is_pan, "roll should pass: {e2:?}");
        let sx = 639.0f32;
        let sy = 383.0f32;
        let du = e2.h_cam[0] * sx + e2.h_cam[1] * sy + e2.h_cam[2];
        let dv = e2.h_cam[3] * sx + e2.h_cam[4] * sy + e2.h_cam[5];
        let xn = (sx - 320.0) / 320.0;
        let yn = (sy - 192.0) / 192.0;
        assert!((du - (-2.5 * yn)).abs() < 1e-2, "du={du}");
        assert!((dv - (2.5 * xn)).abs() < 1e-2, "dv={dv}");
    }

    #[test]
    fn pan_with_static_credits_overlay_locks_onto_background() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, cy, xn, yn| {
            // Realistic ~12.5% static credits overlay in the top corner/band.
            if cy < gh / 8 && cx < gw || (cy < gh / 4 && cx < gw / 4) {
                sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 0.5, 0.2)
            } else {
                sim_cell(5.0, 1.0, 0.0, 0.0, xn, yn, 7.0, 1.0)
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        let _ = det.detect_pair(&cells, gw, gh, iw, ih);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e2.is_pan, "credits overlay should still pass: {e2:?}");
        assert!(
            (e2.sim4[0] - 5.0).abs() < 0.1 && (e2.sim4[1] - 1.0).abs() < 0.1,
            "sim4={:?}",
            e2.sim4
        );
    }

    #[test]
    fn shear_trap_wall_hand_is_rejected() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, _, xn, yn| {
            if cx >= (gw * 65) / 100 {
                sim_cell(0.0, 14.0, 0.0, 0.0, xn, yn, 10.0, 2.0)
            } else {
                sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 0.2, 0.2)
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        for _ in 0..4 {
            let e = det.detect_pair(&cells, gw, gh, iw, ih);
            assert!(
                !e.is_pan && !e.pair_pan,
                "shear trap must be rejected: {e:?}"
            );
        }
    }

    #[test]
    fn claymore_credits_roll_beside_still_picture_is_rejected() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, _, xn, yn| {
            if cx >= gw / 2 {
                sim_cell(0.0, -6.0, 0.0, 0.0, xn, yn, 12.0, 1.0)
            } else {
                sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 0.2, 0.2)
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        for _ in 0..4 {
            let e = det.detect_pair(&cells, gw, gh, iw, ih);
            assert!(
                !e.is_pan && !e.pair_pan,
                "roll beside still must fail: {e:?}"
            );
        }
    }

    #[test]
    fn cut_dup_no_hold_carry_and_oscillation_behave_cleanly() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let pan = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(4.0, 0.0, 0.0, 0.0, xn, yn, 6.0, 1.0)
        });
        let pan_rev = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(-4.0, 0.0, 0.0, 0.0, xn, yn, 6.0, 1.0)
        });
        let dup = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 0.1, 0.1)
        });
        let still = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 1.0, 0.5)
        });
        let cut = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(4.0, 0.0, 0.0, 0.0, xn, yn, 45.0, 35.0)
        });

        let mut det = PanDetector::new(PanConfig::default());
        // [pan, dup, dup, pan] enters pan on 2nd active frame.
        assert!(!det.detect_pair(&pan, gw, gh, iw, ih).is_pan);
        let d1 = det.detect_pair(&dup, gw, gh, iw, ih);
        let d2 = det.detect_pair(&dup, gw, gh, iw, ih);
        assert!(d1.is_dup && d1.run == 1 && d2.is_dup && d2.run == 1);
        let p2 = det.detect_pair(&pan, gw, gh, iw, ih);
        assert!(p2.is_pan && p2.run == 2);

        // Cut resets immediately.
        let c = det.detect_pair(&cut, gw, gh, iw, ih);
        assert!(c.is_cut && !c.is_pan && c.run == 0);

        // No carry-over hold: single still miss drops immediately.
        assert!(!det.detect_pair(&pan, gw, gh, iw, ih).is_pan);
        assert!(det.detect_pair(&pan, gw, gh, iw, ih).is_pan);
        let s = det.detect_pair(&still, gw, gh, iw, ih);
        assert!(!s.is_pan && s.run == 0);
        let p_after = det.detect_pair(&pan, gw, gh, iw, ih);
        assert!(!p_after.is_pan && p_after.run == 1);

        // Oscillating close-up (sign flip) never reaches run == 2.
        det.reset();
        for k in 0..6 {
            let e = det.detect_pair(if k % 2 == 0 { &pan } else { &pan_rev }, gw, gh, iw, ih);
            assert!(!e.is_pan && e.run == 1, "oscillation k={k}: {e:?}");
        }
    }

    #[test]
    fn sigma_bg_median_ignores_outlier_spikes() {
        let (iw, ih) = (320u32, 192u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let mut idx = 0usize;
        let cells = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            let wd = if idx.is_multiple_of(10) { 80.0 } else { 7.5 };
            idx += 1;
            sim_cell(3.0, 0.0, 0.0, 0.0, xn, yn, 8.0, wd)
        });
        let mut det = PanDetector::new(PanConfig::default());
        let e = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!((e.sigma_bg - 7.5).abs() < 0.1, "sigma_bg={}", e.sigma_bg);
    }

    #[test]
    fn high_contrast_ink_tilt_is_not_misclassified_as_cut() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |_, _, xn, yn| {
            sim_cell(0.0, 9.0, 0.0, 0.0, xn, yn, 46.0, 3.0)
        });
        let mut det = PanDetector::new(PanConfig::default());
        let e1 = det.detect_pair(&cells, gw, gh, iw, ih);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(!e1.is_cut && e1.pair_pan, "e1={e1:?}");
        assert!(!e2.is_cut && e2.is_pan, "e2={e2:?}");
    }

    #[test]
    fn low_texture_static_wall_with_moving_hand_is_vetoed() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, _, xn, yn| {
            if cx >= (gw * 70) / 100 {
                sim_cell(0.0, 10.0, 0.0, 0.0, xn, yn, 8.0, 1.0)
            } else {
                let mut c = sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 0.3, 0.2);
                c.tex_grad = 1.2;
                c
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        for _ in 0..4 {
            let e = det.detect_pair(&cells, gw, gh, iw, ih);
            assert!(
                !e.pair_pan && !e.is_pan && e.a_still_bg_lowtex > 0.5,
                "low-texture static wall should be vetoed: {e:?}"
            );
        }
    }

    #[test]
    fn localized_explosion_two_quadrants_is_rejected() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        let cells = make_grid(gw, gh, iw, ih, |cx, cy, xn, yn| {
            if cy >= gh / 2 {
                // Coherent fast motion in bottom two quadrants only.
                sim_cell(12.0, 6.0, 0.0, 0.0, xn, yn, 16.0, 5.0)
            } else {
                // Chaotic incoherent motion in top two quadrants.
                let sign = if (cx + cy) % 2 == 0 { 1.0 } else { -1.0 };
                sim_cell(-8.0 * sign, 14.0 * sign, 0.0, 0.0, xn, yn, 16.0, 6.0)
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        for _ in 0..4 {
            let e = det.detect_pair(&cells, gw, gh, iw, ih);
            assert!(
                e.quad_ok_25 <= 2 && !e.pair_pan && !e.is_pan,
                "2-quadrant explosion must be rejected: {e:?}"
            );
        }
    }

    #[test]
    fn compact_gpu_grid_matches_full_grid_h_cam() {
        let (iw, ih) = (1920u32, 1080u32);
        let (pw, ph) = (iw.div_ceil(64) * 64, ih.div_ceil(64) * 64);
        let (fgw, fgh) = (pw / 8, ph / 8);
        let step = coarse_flow_step(pw, ph);
        assert_eq!(step, 6);
        assert_eq!(coarse_flow_step(1280, 768), 4);
        assert_eq!(coarse_flow_step(896, 512), 3);

        let full = make_grid(fgw, fgh, iw, ih, |cx, cy, xn, yn| {
            let valid = if cx * 8 < iw && cy * 8 < ih { 1.0 } else { 0.0 };
            let mut c = sim_cell(5.5, -2.5, 1.2, 0.8, xn, yn, 9.0, 1.5);
            c.valid = valid;
            c
        });
        let (cgw, cgh) = (fgw.div_ceil(step), fgh.div_ceil(step));
        let mut compact = Vec::with_capacity((cgw * cgh) as usize);
        for cy in 0..cgh {
            for cx in 0..cgw {
                compact.push(full[((cy * step) * fgw + (cx * step)) as usize]);
            }
        }

        let mut det_full = PanDetector::new(PanConfig::default());
        let _ = det_full.detect_pair(&full, fgw, fgh, iw, ih);
        let ef = det_full.detect_pair(&full, fgw, fgh, iw, ih);

        let mut det_cmp = PanDetector::new(PanConfig::default());
        let _ = det_cmp.detect_pair(&compact, cgw, cgh, iw, ih);
        let ec = det_cmp.detect_pair(&compact, cgw, cgh, iw, ih);

        assert!(ef.is_pan && ec.is_pan, "ef={ef:?} ec={ec:?}");
        for (sx, sy) in [
            (0.0f32, 0.0),
            (1919.0, 0.0),
            (0.0, 1079.0),
            (1919.0, 1079.0),
        ] {
            let duf = ef.h_cam[0] * sx + ef.h_cam[1] * sy + ef.h_cam[2];
            let dvf = ef.h_cam[3] * sx + ef.h_cam[4] * sy + ef.h_cam[5];
            let duc = ec.h_cam[0] * sx + ec.h_cam[1] * sy + ec.h_cam[2];
            let dvc = ec.h_cam[3] * sx + ec.h_cam[4] * sy + ec.h_cam[5];
            assert!(
                (duf - duc).abs() < 1e-2 && (dvf - dvc).abs() < 1e-2,
                "corner ({sx},{sy}): full=({duf},{dvf}) compact=({duc},{dvc})"
            );
        }
    }

    #[test]
    fn pan_with_heavy_static_credits_prefers_moving_background() {
        let (iw, ih) = (640u32, 384u32);
        let (gw, gh) = (iw / 8, ih / 8);
        // ~45% static crisp credits overlay (diff_mad=4.0 simulates edge/compression activity so
        // real a_still_bg stays <= 0.14), ~55% true 2.0 px pan.
        let cells = make_grid(gw, gh, iw, ih, |cx, cy, xn, yn| {
            let is_credit = ((cx + cy * 3) % 9) < 4;
            if is_credit {
                sim_cell(0.0, 0.0, 0.0, 0.0, xn, yn, 4.0, 0.5)
            } else {
                sim_cell(2.0, 0.0, 0.0, 0.0, xn, yn, 5.0, 1.0)
            }
        });
        let mut det = PanDetector::new(PanConfig::default());
        let e1 = det.detect_pair(&cells, gw, gh, iw, ih);
        let e2 = det.detect_pair(&cells, gw, gh, iw, ih);
        assert!(e1.pair_pan && e2.is_pan, "e1={e1:?} e2={e2:?}");
        assert!(
            (e2.sim4[0] - 2.0).abs() < 0.15 && e2.sim4[1].abs() < 0.15,
            "sim4={:?}",
            e2.sim4
        );
    }
}
