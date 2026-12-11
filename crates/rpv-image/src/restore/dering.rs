//! Stroke-contour cleanup: a clamped smoothing confined to a 3-pixel normal-aligned band around
//! strong luma edges, independent of the quantizer. Excludes stroke-edge pixels from the local
//! 3x3 neighborhood so both bright halos and dark mosquito specks beside dark strokes are cleaned
//! without bleeding across outlines. Thresholds are in eight-bit codes and scale by four at ten
//! bits.
use crate::{Error, Result};

/// Squared Prewitt gradient magnitude above which a pixel is a stroke edge (60 codes).
const EDGE: f64 = 60.0 * 60.0;
/// Maximum code distance for a non-edge neighbor to join the same-side background set (luma).
const LUMA_SAME_SIDE: f64 = 48.0;
/// Maximum code distance for a non-edge neighbor to join the same-side background set (chroma).
const CHROMA_SAME_SIDE: f64 = 36.0;

/// Distance-2 ring offsets (all 16 pixels at Chebyshev distance 2).
const RING2: [(i32, i32); 16] = [
    (-2, 0),
    (2, 0),
    (0, -2),
    (0, 2),
    (-2, -2),
    (2, -2),
    (-2, 2),
    (2, 2),
    (-2, -1),
    (-2, 1),
    (2, -1),
    (2, 1),
    (-1, -2),
    (1, -2),
    (-1, 2),
    (1, 2),
];

/// Distance-3 ring offsets along cardinal, diagonal and 3:1 normals.
const RING3: [(i32, i32); 16] = [
    (-3, 0),
    (3, 0),
    (0, -3),
    (0, 3),
    (-3, -3),
    (3, -3),
    (-3, 3),
    (3, 3),
    (-3, -1),
    (-3, 1),
    (3, -1),
    (3, 1),
    (-1, -3),
    (1, -3),
    (-1, 3),
    (1, 3),
];

/// MinBlur step toward the edge-excluded 3x3 median and neighbor mean (falling back to the full
/// 3x3 window when fewer than two non-edge same-side neighbors exist). Always bounded by the full
/// 3x3 median (`dm_full`) so monotonic anti-aliased ramps and color transitions beside edges never
/// shift when one side of the window is excluded.
fn edge_excluding_minblur(centre: f64, window: &[f64; 9], valid: &[bool; 9]) -> f64 {
    let mut all = *window;
    all.sort_by(f64::total_cmp);
    let dm_full = all[4] - centre;
    if dm_full == 0.0 {
        return 0.0;
    }
    let mut nb_sum = 0.0;
    let mut nb_cnt = 0_usize;
    let mut vals = [0.0; 9];
    let mut val_cnt = 0_usize;
    for i in 0..9 {
        if i == 4 {
            vals[val_cnt] = centre;
            val_cnt += 1;
        } else if valid[i] {
            nb_sum += window[i];
            nb_cnt += 1;
            vals[val_cnt] = window[i];
            val_cnt += 1;
        }
    }
    if nb_cnt >= 2 {
        vals[..val_cnt].sort_by(f64::total_cmp);
        let med = 0.5 * (vals[(val_cnt - 1) / 2] + vals[val_cnt / 2]);
        let dm = med - centre;
        let db = nb_sum / nb_cnt as f64 - centre;
        if dm_full * db > 0.0 && dm * db > 0.0 {
            let mag = dm_full.abs().min(dm.abs()).min(db.abs());
            if db < 0.0 { -mag } else { mag }
        } else {
            0.0
        }
    } else {
        let sum: f64 = window.iter().sum();
        let db = (sum - 9.0 * centre) / 9.0;
        if dm_full * db > 0.0 {
            if dm_full.abs() < db.abs() {
                dm_full
            } else {
                db
            }
        } else {
            0.0
        }
    }
}

/// Luma only. Edge pixels (the stroke itself) and everything outside the 3-pixel normal-aligned
/// band around an edge are returned bit-exact. Inside that band the pixel moves toward the
/// edge-excluding MinBlur of its 3x3 median and mean, limited by an elastic cap of -12/+10 codes
/// (-8/+6 with a measured grain model).
pub fn dering(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    grain_model: bool,
) -> Result<Vec<f64>> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("restore dering plane"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("restore dering parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let (dark, light) = if grain_model {
        (8.0, 6.0)
    } else {
        (12.0, 10.0)
    };
    let same_side = LUMA_SAME_SIDE * scale;
    let (w, h) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize]
    };
    let edge_limit = EDGE * scale * scale;
    let mut grads = vec![(0.0_f64, 0.0_f64); input.len()];
    let mut is_edge = vec![false; input.len()];
    for y in 0..h {
        for x in 0..w {
            let p = |dx: i32, dy: i32| at(x + dx, y + dy);
            let gx = (p(-1, -1) + p(-1, 0) + p(-1, 1)) - (p(1, -1) + p(1, 0) + p(1, 1));
            let gy = (p(-1, -1) + p(0, -1) + p(1, -1)) - (p(-1, 1) + p(0, 1) + p(1, 1));
            if gx * gx + gy * gy > edge_limit {
                let idx = (y as u32 * width + x as u32) as usize;
                grads[idx] = (gx, gy);
                is_edge[idx] = true;
            }
        }
    }
    let edge_at = |x: i32, y: i32| {
        (0..w).contains(&x)
            && (0..h).contains(&y)
            && is_edge[(y as u32 * width + x as u32) as usize]
    };
    let ring_hit = |x: i32, y: i32, offsets: &[(i32, i32)], cos2_min: f64| -> bool {
        offsets.iter().any(|&(dx, dy)| {
            let (nx, ny) = (x + dx, y + dy);
            if !(0..w).contains(&nx) || !(0..h).contains(&ny) {
                return false;
            }
            let idx = (ny as u32 * width + nx as u32) as usize;
            if !is_edge[idx] {
                return false;
            }
            let (gx, gy) = grads[idx];
            let g2 = gx * gx + gy * gy;
            let dot = gx * f64::from(dx) + gy * f64::from(dy);
            let d2 = f64::from(dx * dx + dy * dy);
            dot * dot >= cos2_min * g2 * d2
        })
    };

    let mut out = input.to_vec();
    for y in 0..h {
        for x in 0..w {
            let idx = (y as u32 * width + x as u32) as usize;
            if is_edge[idx] {
                continue;
            }
            let near1 = (-1..=1).any(|dy| (-1..=1).any(|dx| edge_at(x + dx, y + dy)));
            let ring_w = if near1 {
                1.0
            } else if ring_hit(x, y, &RING2, 0.25) {
                0.70
            } else if ring_hit(x, y, &RING3, 0.50) {
                0.40
            } else {
                continue;
            };
            let centre = input[idx];
            let mut window = [0.0; 9];
            let mut valid = [false; 9];
            for dy in -1..=1_i32 {
                for dx in -1..=1_i32 {
                    let k = ((dy + 1) * 3 + (dx + 1)) as usize;
                    let v = at(x + dx, y + dy);
                    window[k] = v;
                    valid[k] =
                        k == 4 || (!edge_at(x + dx, y + dy) && (v - centre).abs() <= same_side);
                }
            }
            let d = edge_excluding_minblur(centre, &window, &valid);
            let t = if d < 0.0 { dark } else { light } * scale;
            let f = ((2.0 * t - d.abs()) / t).clamp(0.0, 1.0);
            out[idx] = (centre + ring_w * d * f).clamp(0.0, max);
        }
    }
    Ok(out)
}

/// Chroma contour cleanup with symmetric caps (chroma has no dark or light side).
const CHROMA_CAP: f64 = 12.0;
const CHROMA_CAP_GRAIN: f64 = 6.0;

/// The same edge-excluding cleanup on a 4:2:0 chroma plane (U or V), steered by the luma edges.
/// `width` and `height` are the luma extent; `chroma` holds `ceil(w/2) x ceil(h/2)` samples.
/// A chroma sample is an edge when any luma pixel of its 2x2 footprint is a luma stroke edge;
/// edge samples and everything beyond one chroma sample of an edge are returned bit-exact.
pub fn dering_chroma(
    chroma: &[f64],
    luma: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    grain_model: bool,
) -> Result<Vec<f64>> {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize)
            .checked_mul(height as usize)
            .is_none_or(|n| n != luma.len() || n > crate::noise::MAX_PIXELS)
        || chroma.len() != cw as usize * ch as usize
    {
        return Err(Error::Limit("restore chroma dering plane"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("restore dering parameters"));
    }
    let max = f64::from((1_u32 << depth) - 1);
    if chroma
        .iter()
        .chain(luma)
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("restore code"));
    }
    let scale = f64::from(1_u32 << (depth - 8));
    let cap = if grain_model {
        CHROMA_CAP_GRAIN
    } else {
        CHROMA_CAP
    } * scale;
    let same_side = CHROMA_SAME_SIDE * scale;
    let (w, h) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        luma[(y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize]
    };
    let luma_edge = |x: i32, y: i32| {
        let p = |dx: i32, dy: i32| at(x + dx, y + dy);
        let gx = (p(-1, -1) + p(-1, 0) + p(-1, 1)) - (p(1, -1) + p(1, 0) + p(1, 1));
        let gy = (p(-1, -1) + p(0, -1) + p(1, -1)) - (p(-1, 1) + p(0, 1) + p(1, 1));
        gx * gx + gy * gy > EDGE * scale * scale
    };
    let (cw, ch) = (cw as i32, ch as i32);
    let mut edges = vec![false; chroma.len()];
    for cy in 0..ch {
        for cx in 0..cw {
            edges[(cy * cw + cx) as usize] = (0..2).any(|j| {
                (0..2).any(|i| {
                    let (x, y) = (2 * cx + i, 2 * cy + j);
                    x < w && y < h && luma_edge(x, y)
                })
            });
        }
    }
    let cedge_at = |x: i32, y: i32| {
        (0..cw).contains(&x) && (0..ch).contains(&y) && edges[(y * cw + x) as usize]
    };
    let sample = |x: i32, y: i32| chroma[(y.clamp(0, ch - 1) * cw + x.clamp(0, cw - 1)) as usize];
    let mut out = chroma.to_vec();
    for y in 0..ch {
        for x in 0..cw {
            let near = (-1..=1).any(|dy| (-1..=1).any(|dx| cedge_at(x + dx, y + dy)));
            if edges[(y * cw + x) as usize] || !near {
                continue;
            }
            let centre = sample(x, y);
            let mut window = [0.0; 9];
            let mut valid = [false; 9];
            for dy in -1..=1_i32 {
                for dx in -1..=1_i32 {
                    let k = ((dy + 1) * 3 + (dx + 1)) as usize;
                    let v = sample(x + dx, y + dy);
                    window[k] = v;
                    valid[k] =
                        k == 4 || (!cedge_at(x + dx, y + dy) && (v - centre).abs() <= same_side);
                }
            }
            let d = edge_excluding_minblur(centre, &window, &valid);
            let f = ((2.0 * cap - d.abs()) / cap).clamp(0.0, 1.0);
            out[(y * cw + x) as usize] = (centre + d * f).clamp(0.0, max);
        }
    }
    Ok(out)
}
