//! Edge-directed 2x luma upscaler, CPU reference. Method and weights come from the lab trial
//! (`lab/edi/trial.py`, weights exported by `lab/edi/export_weights.py`): each source pixel
//! becomes a 2x2 block, so no output pixel sits on a source pixel. The structure tensor of the
//! source picks one of 24 angle x 3 strength x 3 coherence buckets; the bucket's 4 x 49 weights
//! map the mean-removed 7x7 patch to the four outputs. Every output is limited to the min/max
//! of the 3x3 source neighbourhood.
use crate::{Error, Result};
use std::sync::OnceLock;

const BLOB: &[u8] = include_bytes!("edi_weights.bin");
/// SHA-256 of `edi_weights.bin`, checked by `tests/edi_reference.rs`.
pub const WEIGHTS_SHA256: &str = "6522b4ded5abfbce79007655795c699d0a63fbbe16f5986c694b2d16e1195297";

const K: usize = 7;
const ANGLES: usize = 24;
const STRENGTHS: usize = 3;
const COHERENCES: usize = 3;
const BUCKETS: usize = ANGLES * STRENGTHS * COHERENCES;
const HEADER: usize = 56;

struct Model {
    strength: [f64; 2],
    coherence: [f64; 2],
    weights: Vec<f32>,
}

fn model() -> &'static Model {
    static MODEL: OnceLock<Model> = OnceLock::new();
    MODEL.get_or_init(|| {
        let u32_at = |o: usize| u32::from_le_bytes(BLOB[o..o + 4].try_into().unwrap()) as usize;
        let f64_at = |o: usize| f64::from_le_bytes(BLOB[o..o + 8].try_into().unwrap());
        assert!(&BLOB[..8] == b"RPVEDI01");
        assert!(
            [u32_at(8), u32_at(12), u32_at(16), u32_at(20)] == [K, ANGLES, STRENGTHS, COHERENCES]
        );
        assert!(BLOB.len() == HEADER + BUCKETS * 4 * K * K * 4);
        Model {
            strength: [f64_at(24), f64_at(32)],
            coherence: [f64_at(40), f64_at(48)],
            weights: BLOB[HEADER..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect(),
        }
    })
}

// cv2.GaussianBlur((5, 5), sigma 1.0) taps.
fn gauss() -> [f64; 5] {
    let mut g = [0.0; 5];
    for (i, v) in g.iter_mut().enumerate() {
        let d = i as f64 - 2.0;
        *v = (-d * d / 2.0).exp();
    }
    let sum: f64 = g.iter().sum();
    g.map(|v| v / sum)
}

fn blur(a: &[f64], w: usize, h: usize) -> Vec<f64> {
    let g = gauss();
    let at = |x: i64, y: i64| {
        (
            x.clamp(0, w as i64 - 1) as usize,
            y.clamp(0, h as i64 - 1) as usize,
        )
    };
    let mut tmp = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            tmp[y * w + x] = (0..5)
                .map(|i| g[i] * a[y * w + at(x as i64 + i as i64 - 2, 0).0])
                .sum();
        }
    }
    let mut out = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = (0..5)
                .map(|i| g[i] * tmp[at(0, y as i64 + i as i64 - 2).1 * w + x])
                .sum();
        }
    }
    out
}

fn buckets(s: &[f64], w: usize, h: usize, m: &Model) -> Vec<usize> {
    let px = |x: i64, y: i64| {
        s[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize]
    };
    let n = w * h;
    let (mut gxx, mut gxy, mut gyy) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    for y in 0..h {
        for x in 0..w {
            let (xi, yi) = (x as i64, y as i64);
            let gx = 0.5 * (px(xi + 1, yi) - px(xi - 1, yi));
            let gy = 0.5 * (px(xi, yi + 1) - px(xi, yi - 1));
            let i = y * w + x;
            (gxx[i], gxy[i], gyy[i]) = (gx * gx, gx * gy, gy * gy);
        }
    }
    let (a, b, c) = (blur(&gxx, w, h), blur(&gxy, w, h), blur(&gyy, w, h));
    (0..n)
        .map(|i| {
            let disc = (((a[i] - c[i]) / 2.0).powi(2) + b[i] * b[i]).sqrt();
            let l1 = (a[i] + c[i]) / 2.0 + disc;
            let l2 = ((a[i] + c[i]) / 2.0 - disc).max(0.0);
            let st = l1.sqrt();
            let mu = (st - l2.sqrt()) / (st + l2.sqrt() + 1e-6);
            let theta = 0.5 * (2.0 * b[i]).atan2(a[i] - c[i]);
            let q = (((theta + std::f64::consts::FRAC_PI_2) / std::f64::consts::PI * ANGLES as f64)
                .floor() as usize)
                .min(ANGLES - 1);
            let sb = usize::from(st > m.strength[0]) + usize::from(st > m.strength[1]);
            let cb = usize::from(mu > m.coherence[0]) + usize::from(mu > m.coherence[1]);
            (q * STRENGTHS + sb) * COHERENCES + cb
        })
        .collect()
}

/// The model as GPU words for the production shader: 0..4 the strength and coherence
/// thresholds (f32 bits), 4 is left zero for the caller (word offset of the output plane), 8..
/// the weights, 4 x 49 per bucket in the reference's order.
pub fn shader_words() -> Vec<u32> {
    let m = model();
    let mut words = vec![0u32; 8];
    for (i, v) in m.strength.iter().chain(&m.coherence).enumerate() {
        words[i] = (*v as f32).to_bits();
    }
    words.extend(m.weights.iter().map(|v| v.to_bits()));
    words
}

/// Upscales a luma plane by two. `input` is row-major Y' in eight-bit code units as `f64`
/// (finite, 0.0..=255.0, fractions allowed); the result is `2*width` by `2*height` in the same
/// units. Borders replicate the edge pixels.
pub fn edi_2x(input: &[f64], width: u32, height: u32) -> Result<Vec<f64>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0
        || h == 0
        || width > 8192
        || height > 8192
        || w.checked_mul(h)
            .is_none_or(|n| n != input.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("edi plane"));
    }
    if input
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=255.0).contains(v))
    {
        return Err(Error::Invalid("edi code"));
    }
    let m = model();
    let bucket = buckets(input, w, h, m);
    let px = |x: i64, y: i64| {
        input[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize]
    };
    let mut out = vec![0.0; 4 * w * h];
    let mut patch = [0.0_f32; K * K];
    for y in 0..h {
        for x in 0..w {
            let (xi, yi) = (x as i64, y as i64);
            for (i, p) in patch.iter_mut().enumerate() {
                *p = px(xi + (i % K) as i64 - 3, yi + (i / K) as i64 - 3) as f32;
            }
            let mean = patch.iter().sum::<f32>() / (K * K) as f32;
            let (mut lo, mut hi) = (f64::MAX, f64::MIN);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let v = px(xi + dx, yi + dy);
                    (lo, hi) = (lo.min(v), hi.max(v));
                }
            }
            let base = bucket[y * w + x] * 4 * K * K;
            for o in 0..4 {
                let wt = &m.weights[base + o * K * K..base + (o + 1) * K * K];
                let acc: f32 = patch.iter().zip(wt).map(|(p, k)| (p - mean) * k).sum();
                let v = f64::from(acc + mean).clamp(lo, hi);
                out[(2 * y + o / 2) * 2 * w + 2 * x + o % 2] = v;
            }
        }
    }
    Ok(out)
}

/// Grain contribution of the enlarged picture: `delta` is the per-source-pixel grain
/// contribution (`width` by `height`); every output pixel takes the four nearest source samples
/// weighted bilinearly at its centre (source position `x/2 - 1/4`), edges clamped. The four
/// outputs of one source pixel therefore never share one sample. Result: `2*width` by `2*height`.
pub fn grain_2x(delta: &[f64], width: u32, height: u32) -> Result<Vec<f64>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0
        || h == 0
        || width > 8192
        || height > 8192
        || w.checked_mul(h)
            .is_none_or(|n| n != delta.len() || n > crate::noise::MAX_PIXELS)
    {
        return Err(Error::Limit("edi grain plane"));
    }
    let at = |x: i64, y: i64| {
        delta[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize]
    };
    let mut out = vec![0.0; 4 * w * h];
    for y in 0..2 * h {
        for x in 0..2 * w {
            let (px, py) = (x as f64 * 0.5 - 0.25, y as f64 * 0.5 - 0.25);
            let (bx, by) = (px.floor(), py.floor());
            let (tx, ty) = (px - bx, py - by);
            let (bx, by) = (bx as i64, by as i64);
            let top = at(bx, by) * (1.0 - tx) + at(bx + 1, by) * tx;
            let bottom = at(bx, by + 1) * (1.0 - tx) + at(bx + 1, by + 1) * tx;
            out[y * 2 * w + x] = top * (1.0 - ty) + bottom * ty;
        }
    }
    Ok(out)
}
