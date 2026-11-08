use crate::{Error, Filter, Result};
pub const MAX_DIMENSION: u32 = 32768;
pub const MAX_TAPS: usize = 1_048_576;
#[derive(Clone, Copy, Debug)]
pub enum Axis {
    Horizontal,
    Vertical,
}
pub fn chroma_weights(
    filter: Filter,
    luma_len: u32,
    subsampling: u8,
    location: crate::ChromaLocation,
    axis: Axis,
) -> Result<Weights> {
    if luma_len == 0 || luma_len > MAX_DIMENSION {
        return Err(Error::Limit("chroma dimensions"));
    }
    if subsampling > 1 {
        return Err(Error::Unsupported {
            field: "subsampling",
            code: subsampling.into(),
        });
    }
    let n = luma_len.div_ceil(1u32 << subsampling);
    let offsets = location.offset([subsampling; 2])?;
    let siting = match axis {
        Axis::Horizontal => offsets[0],
        Axis::Vertical => offsets[1],
    };
    // Reconstruct on the complete lattice first. For odd luma dimensions, the
    // virtual last output is cropped, never squeezed into the visible extent.
    let virtual_len = n
        .checked_mul(1u32 << subsampling)
        .ok_or(Error::Limit("chroma extent"))?;
    let mut w = weights(
        filter,
        n,
        virtual_len,
        0.5 - 0.5 / f64::from(1u32 << subsampling) - siting / f64::from(1u32 << subsampling),
    )?;
    w.rows.truncate(luma_len as usize);
    Ok(w)
}
#[derive(Clone, Copy, Debug)]
pub struct Tap {
    pub index: u32,
    pub weight: f64,
}
#[derive(Clone, Debug)]
pub struct Row {
    pub taps: Vec<Tap>,
    pub central: [u32; 2],
}
#[derive(Clone, Debug)]
pub struct Weights {
    pub source_len: u32,
    pub rows: Vec<Row>,
    antiring_enabled: bool,
}
/// Pixel-center coordinates: (out + .5) * source / target - .5 + offset.
/// Offset is in SOURCE sample units; crop and chroma siting must use that unit.
/// Clamp extension is folded into unique taps, including extreme reductions.
pub fn weights(filter: Filter, source_len: u32, target_len: u32, offset: f64) -> Result<Weights> {
    if source_len == 0 || target_len == 0 || !offset.is_finite() {
        return Err(Error::Invalid("dimensions/offset"));
    }
    if source_len > MAX_DIMENSION
        || target_len > MAX_DIMENSION
        || offset.abs() > MAX_DIMENSION as f64
    {
        return Err(Error::Limit("filter dimensions/offset"));
    }
    let scale = (source_len as f64 / target_len as f64).max(1.0);
    let radius = scale
        * match filter {
            Filter::Bilinear => 1.0,
            Filter::CatmullRom => 2.0,
            Filter::Lanczos3 => 3.0,
        };
    let work = (2.0 * radius).ceil() as usize + 2;
    if work
        .checked_mul(target_len as usize)
        .is_none_or(|n| n > MAX_TAPS)
    {
        return Err(Error::Limit("filter work"));
    }
    let clamp = |x: i64| x.clamp(0, i64::from(source_len) - 1) as u32;
    let mut rows = Vec::with_capacity(target_len as usize);
    for out in 0..target_len {
        let center = (out as f64 + 0.5) * source_len as f64 / target_len as f64 - 0.5 + offset;
        let mut taps: Vec<Tap> = Vec::new();
        let mut sum = 0.0;
        for k in (center - radius).ceil() as i64..=(center + radius).floor() as i64 {
            let w = kernel(filter, (k as f64 - center) / scale);
            if w == 0.0 {
                continue;
            }
            let index = clamp(k);
            if let Some(last) = taps.last_mut().filter(|t| t.index == index) {
                last.weight += w;
            } else {
                taps.push(Tap { index, weight: w });
            }
            sum += w;
        }
        if !sum.is_finite() || sum.abs() < 1e-12 {
            return Err(Error::Invalid("filter normalization"));
        }
        for tap in &mut taps {
            tap.weight /= sum;
        }
        rows.push(Row {
            taps,
            central: [clamp(center.floor() as i64), clamp(center.ceil() as i64)],
        });
    }
    Ok(Weights {
        source_len,
        rows,
        antiring_enabled: target_len > source_len && filter != Filter::Bilinear,
    })
}
fn kernel(filter: Filter, x: f64) -> f64 {
    let x = x.abs();
    match filter {
        Filter::Bilinear => (1.0 - x).max(0.0),
        Filter::CatmullRom => {
            if x < 1.0 {
                1.5 * x * x * x - 2.5 * x * x + 1.0
            } else if x < 2.0 {
                -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
            } else {
                0.0
            }
        }
        Filter::Lanczos3 => {
            if x >= 3.0 {
                0.0
            } else if x < 1e-12 {
                1.0
            } else {
                let p = std::f64::consts::PI * x;
                (p.sin() / p) * ((p / 3.0).sin() / (p / 3.0))
            }
        }
    }
}
impl Weights {
    /// Whether the CPU-approved policy permits antiringing for this table.
    pub fn antiring_enabled(&self) -> bool {
        self.antiring_enabled
    }
    /// Upscale-only clamp to two adjacent input samples, mixed by strength.
    /// Never clamp a widened reduction kernel to just its central samples.
    /// The separable GPU consumer must apply the same policy in each axis.
    pub fn sample(&self, row: usize, source: &[f64], antiring: f64) -> Result<f64> {
        if source.len() != self.source_len as usize
            || !antiring.is_finite()
            || !(0.0..=1.0).contains(&antiring)
        {
            return Err(Error::Invalid("samples/antiring"));
        }
        let row = self.rows.get(row).ok_or(Error::Invalid("row"))?;
        let get = |i: u32| {
            source
                .get(i as usize)
                .copied()
                .filter(|v| v.is_finite())
                .ok_or(Error::Invalid("sample/index"))
        };
        let mut result = 0.0;
        for tap in &row.taps {
            if !tap.weight.is_finite() {
                return Err(Error::Invalid("weight"));
            }
            result += get(tap.index)? * tap.weight;
        }
        if !result.is_finite() {
            return Err(Error::Invalid("filtered value"));
        }
        if !self.antiring_enabled {
            return Ok(result);
        }
        let a = get(row.central[0])?;
        let b = get(row.central[1])?;
        Ok(result * (1.0 - antiring) + result.clamp(a.min(b), a.max(b)) * antiring)
    }
}
