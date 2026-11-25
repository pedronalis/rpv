use crate::{ChromaLocation, Error, Result, filter::Polar};

/// Joint bilateral 4:2:0 reconstruction in native code units. The guide is
/// restored luma before synthetic grain. Range weights tend continuously to
/// one on a smooth guide. The current antiringed polar value is expressed as
/// nonnegative weights before range weighting, retaining its flat-guide result
/// without introducing signed weights into the joint bilateral.
pub fn chroma_guided(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
) -> Result<Vec<f64>> {
    let [w, h] = extent;
    if w == 0
        || h == 0
        || w > 8192
        || h > 8192
        || w as usize * h as usize > crate::noise::MAX_PIXELS
        || guide.len() != w as usize * h as usize
        || chroma.len() != w.div_ceil(2) as usize * h.div_ceil(2) as usize
    {
        return Err(Error::Limit("guided chroma geometry"));
    }
    if !matches!(depth, 8 | 10) {
        return Err(Error::Invalid("guided chroma depth"));
    }
    let offset = location.offset([1, 1])?;
    let max = f64::from((1u32 << depth) - 1);
    if chroma
        .iter()
        .chain(guide)
        .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
    {
        return Err(Error::Invalid("guided chroma code"));
    }
    let polar = Polar::default();
    let sigma = 4.0 * f64::from(1u32 << (depth - 8));
    let mut out = Vec::with_capacity(guide.len());
    for y in 0..h {
        for x in 0..w {
            out.push(guided_value(
                chroma,
                guide,
                extent,
                offset,
                &polar,
                sigma,
                [f64::from(x), f64::from(y)],
                guide[(y * w + x) as usize],
            )?);
        }
    }
    Ok(out)
}

/// The same reconstruction at a fractional luma position `pos` (source luma pixels) with an
/// explicit guide value `target` there. The edge-directed 2x stage calls it with the enlarged
/// luma as the target; at an integer position with the source luma it is `chroma_guided`.
pub fn chroma_guided_at(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
    pos: [f64; 2],
    target: f64,
) -> Result<f64> {
    let offset = location.offset([1, 1])?;
    let sigma = 4.0 * f64::from(1u32 << (depth - 8));
    guided_value(
        chroma,
        guide,
        extent,
        offset,
        &Polar::default(),
        sigma,
        pos,
        target,
    )
}

#[allow(clippy::too_many_arguments)]
fn guided_value(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    offset: [f64; 2],
    polar: &Polar,
    sigma: f64,
    pos: [f64; 2],
    target: f64,
) -> Result<f64> {
    let [w, h] = extent;
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let center = [(pos[0] - offset[0]) * 0.5, (pos[1] - offset[1]) * 0.5];
    let base = center.map(|v| v.floor() as i32);
    let mut values = [0.0; 16];
    let mut spatial = [0.0; 16];
    let mut ranges = [1.0; 16];
    for j in 0..4 {
        for i in 0..4 {
            let index = (j * 4 + i) as usize;
            let dx = f64::from(base[0] + i - 1) - center[0];
            let dy = f64::from(base[1] + j - 1) - center[1];
            spatial[index] = polar.weight(dx * dx + dy * dy);
            let sx = (base[0] + i - 1).clamp(0, cw as i32 - 1) as u32;
            let sy = (base[1] + j - 1).clamp(0, ch as i32 - 1) as u32;
            values[index] = chroma[(sy * cw + sx) as usize];
            let luma = luma_at(
                guide,
                extent,
                [f64::from(2 * sx) + offset[0], f64::from(2 * sy) + offset[1]],
            );
            let distance = (target - luma) / sigma;
            ranges[index] = 1.0 / (1.0 + distance * distance);
        }
    }
    let legacy = polar.sample(chroma, [cw, ch], center, 1.0)?;
    let (mut weights, bounded) = convex_weights(&values, &spatial, legacy);
    let reference = values[5];
    let mut sum = 0.0;
    let mut total = 0.0;
    for k in 0..16 {
        weights[k] *= ranges[k];
        sum += weights[k] * (values[k] - reference);
        total += weights[k];
    }
    // Preserve the old value exactly on a constant guide, including
    // chroma-only edges. It has the convex representation above.
    Ok(if ranges.iter().all(|v| *v == 1.0) {
        bounded
    } else {
        (reference + sum / total).clamp(
            values.iter().copied().fold(f64::INFINITY, f64::min),
            values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )
    })
}

// The positive-lobe mean and a support extreme bracket the bounded polar
// result. Their convex mixture reproduces it; ties share mass by |spatial|.
fn convex_weights(values: &[f64; 16], spatial: &[f64; 16], legacy: f64) -> ([f64; 16], f64) {
    let reference = values[5];
    let positive: f64 = spatial.iter().map(|v| v.max(0.0)).sum();
    let mean = reference
        + values
            .iter()
            .zip(spatial)
            .map(|(v, w)| w.max(0.0) * (v - reference))
            .sum::<f64>()
            / positive;
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for (&v, &w) in values.iter().zip(spatial) {
        if w != 0.0 {
            low = low.min(v);
            high = high.max(v);
        }
    }
    let bounded = legacy.clamp(low, high);
    let extreme = if bounded >= mean { high } else { low };
    let alpha = if extreme == mean {
        0.0
    } else {
        ((bounded - mean) / (extreme - mean)).clamp(0.0, 1.0)
    };
    let extreme_total: f64 = values
        .iter()
        .zip(spatial)
        .filter(|(v, _)| **v == extreme)
        .map(|(_, w)| w.abs())
        .sum();
    let weights = std::array::from_fn(|i| {
        (1.0 - alpha) * spatial[i].max(0.0) / positive
            + if values[i] == extreme {
                alpha * spatial[i].abs() / extreme_total
            } else {
                0.0
            }
    });
    (weights, bounded)
}

fn luma_at(guide: &[f64], [w, h]: [u32; 2], pos: [f64; 2]) -> f64 {
    let x = pos[0].clamp(0.0, f64::from(w - 1));
    let y = pos[1].clamp(0.0, f64::from(h - 1));
    let ix = x.floor() as u32;
    let iy = y.floor() as u32;
    let tx = x - f64::from(ix);
    let ty = y - f64::from(iy);
    let a = guide[(iy * w + ix) as usize];
    let b = guide[(iy * w + (ix + 1).min(w - 1)) as usize];
    let c = guide[((iy + 1).min(h - 1) * w + ix) as usize];
    let d = guide[((iy + 1).min(h - 1) * w + (ix + 1).min(w - 1)) as usize];
    let top = a + (b - a) * tx;
    let bottom = c + (d - c) * tx;
    top + (bottom - top) * ty
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn polar_baseline_has_an_explicit_nonnegative_unit_sum_representation() {
        let polar = Polar::default();
        for phase in [0.0, 0.25, 0.5, 0.75] {
            let spatial = std::array::from_fn(|i| {
                let dx = (i % 4) as f64 - 1.0 - phase;
                let dy = (i / 4) as f64 - 1.25;
                polar.weight(dx * dx + dy * dy)
            });
            let values = std::array::from_fn(|i| ((i * 73 + 19) % 256) as f64);
            for requested in [-10.0, 0.0, 100.0, 200.0, 256.0] {
                let (weights, bounded) = convex_weights(&values, &spatial, requested);
                assert!(weights.iter().all(|v| (0.0..=1.0).contains(v)));
                assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-12);
                let value = weights.iter().zip(values).map(|(w, v)| w * v).sum::<f64>();
                assert!((value - bounded).abs() < 1e-10);
            }
        }
    }
}
