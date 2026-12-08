//! Stroke-contour cleanup: a clamped smoothing confined to a thin band around strong
//! luma edges, independent of the quantizer. Thresholds are in eight-bit codes and
//! scale by four at ten bits. Parameters follow vs-jetpack `hq_dering` (MIT); the
//! code is original.
use crate::{Error, Result};

/// Squared gradient magnitude above which a pixel is a stroke edge (60 codes).
const EDGE: f64 = 60.0 * 60.0;

/// Luma only. Edge pixels (the stroke itself) and everything beyond one pixel of an
/// edge are returned bit-exact. Inside that band the pixel moves towards the
/// MinBlur of the 3x3 median and mean, limited by an elastic cap of -12/+3 codes
/// (-6/+2 with a measured grain model, which leaves grain alone).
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
    let (dark, light) = if grain_model { (6.0, 2.0) } else { (12.0, 3.0) };
    let (w, h) = (width as i32, height as i32);
    let at = |x: i32, y: i32| {
        input[(y.clamp(0, h - 1) as u32 * width + x.clamp(0, w - 1) as u32) as usize]
    };
    let edge_grad = |x: i32, y: i32| {
        let p = |dx: i32, dy: i32| at(x + dx, y + dy);
        let gx = (p(-1, -1) + p(-1, 0) + p(-1, 1)) - (p(1, -1) + p(1, 0) + p(1, 1));
        let gy = (p(-1, -1) + p(0, -1) + p(1, -1)) - (p(-1, 1) + p(0, 1) + p(1, 1));
        (gx, gy)
    };
    let edge_limit = EDGE * scale * scale;
    let edge = |x: i32, y: i32| {
        let (gx, gy) = edge_grad(x, y);
        gx * gx + gy * gy > edge_limit
    };
    // Distance-2 outer ring along the edge normal: only cardinal/diagonal 2 px offsets whose edge
    // gradient aligns with the offset direction (`cos^2 >= 0.25`, i.e. within 60 degrees of normal)
    // receive half-weight halo cleanup; pixels farther away remain 100% bit-exact.
    const RING2: [(i32, i32); 8] = [
        (-2, 0),
        (2, 0),
        (0, -2),
        (0, 2),
        (-2, -2),
        (2, -2),
        (-2, 2),
        (2, 2),
    ];
    let mut out = input.to_vec();
    for y in 0..h {
        for x in 0..w {
            if edge(x, y) {
                continue;
            }
            // Only pixels of the plane can be edges; out-of-plane neighbours do not count.
            let near1 = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    (0..w).contains(&(x + dx)) && (0..h).contains(&(y + dy)) && edge(x + dx, y + dy)
                })
            });
            let ring_w = if near1 {
                1.0
            } else {
                let near2 = RING2.iter().any(|&(dx, dy)| {
                    let (nx, ny) = (x + dx, y + dy);
                    if !(0..w).contains(&nx) || !(0..h).contains(&ny) {
                        return false;
                    }
                    let (gx, gy) = edge_grad(nx, ny);
                    let g2 = gx * gx + gy * gy;
                    if g2 <= edge_limit {
                        return false;
                    }
                    let dot = gx * f64::from(dx) + gy * f64::from(dy);
                    let d2 = f64::from(dx * dx + dy * dy);
                    dot * dot >= 0.25 * g2 * d2
                });
                if near2 { 0.5 } else { continue }
            };
            let centre = at(x, y);
            let mut window = [0.0; 9];
            for (i, v) in window.iter_mut().enumerate() {
                *v = at(x + i as i32 % 3 - 1, y + i as i32 / 3 - 1);
            }
            let sum: f64 = window.iter().sum();
            window.sort_by(f64::total_cmp);
            let dm = window[4] - centre;
            let db = (sum - 9.0 * centre) / 9.0;
            let d = if dm * db > 0.0 {
                if dm.abs() < db.abs() { dm } else { db }
            } else {
                0.0
            };
            let t = if d < 0.0 { dark } else { light } * scale;
            let f = ((2.0 * t - d.abs()) / t).clamp(0.0, 1.0);
            out[(y as u32 * width + x as u32) as usize] =
                (centre + ring_w * d * f).clamp(0.0, max);
        }
    }
    Ok(out)
}

/// Chroma contour cleanup with symmetric caps (chroma has no dark or light side).
const CHROMA_CAP: f64 = 12.0;
const CHROMA_CAP_GRAIN: f64 = 6.0;

/// The same cleanup on a 4:2:0 chroma plane (U or V), steered by the luma edges.
/// `width` and `height` are the luma extent; `chroma` holds `ceil(w/2) x ceil(h/2)`
/// samples. A chroma sample is an edge when any luma pixel of its 2x2 footprint is a
/// luma stroke edge (same 60-code Sobel test as `dering`); edge samples and everything
/// beyond one chroma sample of an edge are returned bit-exact. Inside that band the
/// sample moves towards the MinBlur of its 3x3 chroma median and mean, capped
/// elastically at 12 codes either way (6 with a measured grain model).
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
    let sample = |x: i32, y: i32| chroma[(y.clamp(0, ch - 1) * cw + x.clamp(0, cw - 1)) as usize];
    let mut out = chroma.to_vec();
    for y in 0..ch {
        for x in 0..cw {
            let near = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    (0..cw).contains(&(x + dx))
                        && (0..ch).contains(&(y + dy))
                        && edges[((y + dy) * cw + x + dx) as usize]
                })
            });
            if edges[(y * cw + x) as usize] || !near {
                continue;
            }
            let centre = sample(x, y);
            let mut window = [0.0; 9];
            for (i, v) in window.iter_mut().enumerate() {
                *v = sample(x + i as i32 % 3 - 1, y + i as i32 / 3 - 1);
            }
            let sum: f64 = window.iter().sum();
            window.sort_by(f64::total_cmp);
            let dm = window[4] - centre;
            let db = (sum - 9.0 * centre) / 9.0;
            let d = if dm * db > 0.0 {
                if dm.abs() < db.abs() { dm } else { db }
            } else {
                0.0
            };
            let f = ((2.0 * cap - d.abs()) / cap).clamp(0.0, 1.0);
            out[(y * cw + x) as usize] = (centre + d * f).clamp(0.0, max);
        }
    }
    Ok(out)
}
