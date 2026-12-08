//! Rivals of `chroma_guided` for 4:2:0 chroma reconstruction, same inputs and output.
//!
//! - `chroma_cfl`: chroma-from-luma. A local weighted linear regression of chroma on
//!   luma reduced to the chroma grid predicts chroma from the full-resolution luma; the
//!   prediction is mixed into the antiringed polar value by the regression's r^2. Idea
//!   after Artoriuz, "glsl-chroma-from-luma-prediction" (MIT).
//! - `chroma_krig`: kriging. Weights of the 4x4 chroma neighbourhood solve a kriging
//!   system whose covariance is a Gaussian of the joint distance in position and in
//!   reduced luma, with a nugget for coding noise; by default simple kriging of the
//!   residual around the antiringed polar value. Idea after igv's
//!   KrigBilateral (LGPL-3.0); textbook kriging, original code, nothing read or ported.
//!
//! Both clamp to the range of the 4x4 support, like the joint bilateral.
use crate::{ChromaLocation, Error, Result, filter::Polar};

/// Spatial sigma of the CfL regression window, in chroma samples.
const CFL_SIGMA: f64 = 1.0;
/// Luma variance floor of the CfL regression, in squared eight-bit codes.
const CFL_FLOOR: f64 = 1.0;
/// Kriging defaults, from two sweeps (13 settings) on six of the twelve table frames
/// (U plane):
/// simple kriging around the polar value beat ordinary kriging by about 3 dB;
/// position in chroma samples, luma in eight-bit codes, nugget relative to the sill.
const KRIG_SPACE: f64 = 1.0;
const KRIG_LUMA: f64 = 24.0;
const KRIG_NUGGET: f64 = 0.005;
const KRIG_ORDINARY: bool = false;

struct Plane<'a> {
    chroma: &'a [f64],
    extent: [u32; 2],
    offset: [f64; 2],
    reduced: Vec<f64>,
    scale: f64,
}

impl<'a> Plane<'a> {
    fn new(
        chroma: &'a [f64],
        guide: &'a [f64],
        extent: [u32; 2],
        location: ChromaLocation,
        depth: u8,
    ) -> Result<Self> {
        let [w, h] = extent;
        if w == 0
            || h == 0
            || w > 8192
            || h > 8192
            || w as usize * h as usize > crate::noise::MAX_PIXELS
            || guide.len() != w as usize * h as usize
            || chroma.len() != w.div_ceil(2) as usize * h.div_ceil(2) as usize
        {
            return Err(Error::Limit("chroma reconstruction geometry"));
        }
        if !matches!(depth, 8 | 10) {
            return Err(Error::Invalid("chroma reconstruction depth"));
        }
        let offset = location.offset([1, 1])?;
        let max = f64::from((1u32 << depth) - 1);
        if chroma
            .iter()
            .chain(guide)
            .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
        {
            return Err(Error::Invalid("chroma reconstruction code"));
        }
        Ok(Self {
            chroma,
            extent,
            offset,
            reduced: reduce_luma(guide, extent, offset),
            scale: f64::from(1u32 << (depth - 8)),
        })
    }

    fn chroma_size(&self) -> [u32; 2] {
        [self.extent[0].div_ceil(2), self.extent[1].div_ceil(2)]
    }

    /// The 4x4 chroma support of an arbitrary luma position `place`: sample values, reduced luma,
    /// offsets from the target in chroma samples, and the target in chroma coordinates.
    fn support_at(&self, place: [f64; 2]) -> Support {
        let [cw, ch] = self.chroma_size();
        let center = [
            (place[0] - self.offset[0]) * 0.5,
            (place[1] - self.offset[1]) * 0.5,
        ];
        let base = center.map(|v| v.floor() as i32);
        let mut s = Support {
            base,
            center,
            values: [0.0; 16],
            luma: [0.0; 16],
            delta: [[0.0; 2]; 16],
        };
        for j in 0..4 {
            for i in 0..4 {
                let k = (j * 4 + i) as usize;
                let sx = (base[0] + i - 1).clamp(0, cw as i32 - 1) as usize;
                let sy = (base[1] + j - 1).clamp(0, ch as i32 - 1) as usize;
                s.values[k] = self.chroma[sy * cw as usize + sx];
                s.luma[k] = self.reduced[sy * cw as usize + sx];
                s.delta[k] = [
                    f64::from(base[0] + i - 1) - center[0],
                    f64::from(base[1] + j - 1) - center[1],
                ];
            }
        }
        s
    }

    /// The 4x4 chroma support of luma pixel (x, y): sample values, reduced luma,
    /// offsets from the target in chroma samples, and the target in chroma coordinates.
    fn support(&self, x: u32, y: u32) -> Support {
        self.support_at([f64::from(x), f64::from(y)])
    }
}

struct Support {
    base: [i32; 2],
    center: [f64; 2],
    values: [f64; 16],
    luma: [f64; 16],
    delta: [[f64; 2]; 16],
}

impl Support {
    fn clamp(&self, v: f64) -> f64 {
        let low = self.values.iter().copied().fold(f64::INFINITY, f64::min);
        let high = self
            .values
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        v.clamp(low, high)
    }
}

/// Luma reduced to the chroma sites with a separable tent of radius two luma pixels
/// (the bilinear 2:1 reduction): [1 2 1]/4 on a co-sited axis, [1 3 3 1]/8 on a
/// centred one, edge pixels repeated.
fn reduce_luma(guide: &[f64], [w, h]: [u32; 2], offset: [f64; 2]) -> Vec<f64> {
    let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
    let taps = |site: f64, len: u32| -> Vec<(usize, f64)> {
        let first = (site - 2.0).floor() as i64 + 1;
        let mut t: Vec<(usize, f64)> = (first..first + 4)
            .filter_map(|p| {
                let weight = 1.0 - (p as f64 - site).abs() / 2.0;
                (weight > 0.0).then(|| (p.clamp(0, i64::from(len) - 1) as usize, weight))
            })
            .collect();
        let total: f64 = t.iter().map(|(_, v)| v).sum();
        t.iter_mut().for_each(|(_, v)| *v /= total);
        t
    };
    let mut rows = vec![0.0; cw * h as usize];
    for sx in 0..cw {
        let t = taps(2.0 * sx as f64 + offset[0], w);
        for y in 0..h as usize {
            rows[y * cw + sx] = t.iter().map(|&(x, v)| v * guide[y * w as usize + x]).sum();
        }
    }
    let mut out = vec![0.0; cw * ch];
    for sy in 0..ch {
        let t = taps(2.0 * sy as f64 + offset[1], h);
        for sx in 0..cw {
            out[sy * cw + sx] = t.iter().map(|&(y, v)| v * rows[y * cw + sx]).sum();
        }
    }
    out
}

#[allow(clippy::needless_range_loop)]
fn cfl_eval(
    plane: &Plane<'_>,
    polar: &Polar,
    s: &Support,
    guide_luma: f64,
    floor: f64,
) -> Result<f64> {
    let spatial = s.clamp(polar.sample(plane.chroma, plane.chroma_size(), s.center, 1.0)?);
    let (mut total, mut ml, mut mc) = (0.0, 0.0, 0.0);
    let mut weights = [0.0; 16];
    for k in 0..16 {
        let [dx, dy] = s.delta[k];
        weights[k] = (-(dx * dx + dy * dy) / (2.0 * CFL_SIGMA * CFL_SIGMA)).exp();
        total += weights[k];
        ml += weights[k] * s.luma[k];
        mc += weights[k] * s.values[k];
    }
    ml /= total;
    mc /= total;
    let (mut vl, mut vc, mut cov) = (0.0, 0.0, 0.0);
    for k in 0..16 {
        let (dl, dc) = (s.luma[k] - ml, s.values[k] - mc);
        vl += weights[k] * dl * dl;
        vc += weights[k] * dc * dc;
        cov += weights[k] * dl * dc;
    }
    vl = vl / total + floor;
    vc = vc / total + floor;
    cov /= total;
    let alpha = cov / vl;
    let predicted = mc + alpha * (guide_luma - ml);
    let r2 = (cov * cov / (vl * vc)).clamp(0.0, 1.0);
    Ok(s.clamp(spatial + r2 * (predicted - spatial)))
}

/// Chroma-from-luma reconstruction; arguments and result as `chroma_guided`.
pub fn chroma_cfl(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
) -> Result<Vec<f64>> {
    let plane = Plane::new(chroma, guide, extent, location, depth)?;
    let polar = Polar::default();
    let floor = CFL_FLOOR * plane.scale * plane.scale;
    let [w, h] = extent;
    let mut out = Vec::with_capacity(guide.len());
    for y in 0..h {
        for x in 0..w {
            let s = plane.support(x, y);
            out.push(cfl_eval(
                &plane,
                &polar,
                &s,
                guide[(y * w + x) as usize],
                floor,
            )?);
        }
    }
    Ok(out)
}

/// Chroma-from-luma reconstruction at an arbitrary luma position `place`, with `guide_luma` as
/// the target luma (e.g. enlarged 2x EDI luma); at an integer position with source luma it matches
/// `chroma_cfl`.
#[allow(clippy::too_many_arguments)]
pub fn chroma_cfl_at(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
    place: [f64; 2],
    guide_luma: f64,
) -> Result<f64> {
    let plane = Plane::new(chroma, guide, extent, location, depth)?;
    let polar = Polar::default();
    let floor = CFL_FLOOR * plane.scale * plane.scale;
    let s = plane.support_at(place);
    cfl_eval(&plane, &polar, &s, guide_luma, floor)
}

/// Kriging covariance and trend. `space` is in chroma samples, `luma` in eight-bit
/// codes (scaled by four at ten bits), `nugget` relative to the unit sill.
/// `ordinary` forces weights summing to one; otherwise simple kriging of the
/// residual around the antiringed polar value (which it returns where no sample
/// correlates with the target).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Krig {
    pub space: f64,
    pub luma: f64,
    pub nugget: f64,
    pub ordinary: bool,
}
impl Default for Krig {
    fn default() -> Self {
        Self {
            space: KRIG_SPACE,
            luma: KRIG_LUMA,
            nugget: KRIG_NUGGET,
            ordinary: KRIG_ORDINARY,
        }
    }
}

/// Kriging reconstruction with `Krig::default()`; arguments and result as `chroma_guided`.
pub fn chroma_krig(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
) -> Result<Vec<f64>> {
    chroma_krig_with(chroma, guide, extent, location, depth, Krig::default())
}

/// `chroma_krig` with explicit covariance and trend parameters.
#[allow(clippy::needless_range_loop)]
pub fn chroma_krig_with(
    chroma: &[f64],
    guide: &[f64],
    extent: [u32; 2],
    location: ChromaLocation,
    depth: u8,
    params: Krig,
) -> Result<Vec<f64>> {
    let plane = Plane::new(chroma, guide, extent, location, depth)?;
    if [params.space, params.luma, params.nugget]
        .iter()
        .any(|v| !v.is_finite() || *v <= 0.0)
    {
        return Err(Error::Invalid("kriging parameters"));
    }
    let polar = Polar::default();
    let luma_scale = params.luma * plane.scale;
    let covariance = |d2: f64, dl: f64| {
        (-d2 / (2.0 * params.space * params.space) - dl * dl / (2.0 * luma_scale * luma_scale))
            .exp()
    };
    let [w, h] = extent;
    let mut out = Vec::with_capacity(guide.len());
    // The kriging matrix depends only on the support, shared by neighbouring pixels.
    let mut cached: Option<([i32; 2], [[f64; 16]; 16])> = None;
    for y in 0..h {
        for x in 0..w {
            let s = plane.support(x, y);
            let factor = match cached {
                Some((base, f)) if base == s.base => f,
                _ => {
                    let mut k = [[0.0; 16]; 16];
                    for a in 0..16 {
                        for b in 0..16 {
                            let dx = s.delta[a][0] - s.delta[b][0];
                            let dy = s.delta[a][1] - s.delta[b][1];
                            k[a][b] = covariance(dx * dx + dy * dy, s.luma[a] - s.luma[b]);
                        }
                        k[a][a] += params.nugget;
                    }
                    let f = cholesky(k);
                    cached = Some((s.base, f));
                    f
                }
            };
            let target = guide[(y * w + x) as usize];
            let rhs: [f64; 16] = std::array::from_fn(|a| {
                let [dx, dy] = s.delta[a];
                covariance(dx * dx + dy * dy, s.luma[a] - target)
            });
            let simple = solve(&factor, rhs);
            let value = if params.ordinary {
                let ones = solve(&factor, [1.0; 16]);
                let lambda = (1.0 - simple.iter().sum::<f64>()) / ones.iter().sum::<f64>();
                (0..16)
                    .map(|a| (simple[a] + lambda * ones[a]) * s.values[a])
                    .sum()
            } else {
                let trend = s.clamp(polar.sample(chroma, plane.chroma_size(), s.center, 1.0)?);
                trend
                    + (0..16)
                        .map(|a| simple[a] * (s.values[a] - trend))
                        .sum::<f64>()
            };
            out.push(s.clamp(value));
        }
    }
    Ok(out)
}

/// Lower Cholesky factor of a symmetric positive-definite 16x16 matrix.
fn cholesky(k: [[f64; 16]; 16]) -> [[f64; 16]; 16] {
    let mut l = [[0.0; 16]; 16];
    for i in 0..16 {
        for j in 0..=i {
            let sum: f64 = (0..j).map(|p| l[i][p] * l[j][p]).sum();
            l[i][j] = if i == j {
                (k[i][i] - sum).max(1e-12).sqrt()
            } else {
                (k[i][j] - sum) / l[j][j]
            };
        }
    }
    l
}

fn solve(l: &[[f64; 16]; 16], b: [f64; 16]) -> [f64; 16] {
    let mut z = [0.0; 16];
    for i in 0..16 {
        z[i] = (b[i] - (0..i).map(|p| l[i][p] * z[p]).sum::<f64>()) / l[i][i];
    }
    let mut x = [0.0; 16];
    for i in (0..16).rev() {
        x[i] = (z[i] - (i + 1..16).map(|p| l[p][i] * x[p]).sum::<f64>()) / l[i][i];
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chroma_cfl_at_matches_chroma_cfl_at_integer_positions() {
        let extent = [16, 12];
        let [w, h] = extent;
        let guide: Vec<f64> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w as u32, i / w as u32);
                40.0 + f64::from((x * 13 + y * 7) % 160)
            })
            .collect();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let chroma: Vec<f64> = (0..cw * ch)
            .map(|i| {
                let (x, y) = (i % cw, i / cw);
                60.0 + f64::from((x * 19 + y * 11) % 120)
            })
            .collect();
        let loc = ChromaLocation::Left;
        let full = chroma_cfl(&chroma, &guide, extent, loc, 8).unwrap();
        for y in 0..h {
            for x in 0..w {
                let got = chroma_cfl_at(
                    &chroma,
                    &guide,
                    extent,
                    loc,
                    8,
                    [f64::from(x), f64::from(y)],
                    guide[(y * w + x) as usize],
                )
                .unwrap();
                assert!(
                    (got - full[(y * w + x) as usize]).abs() < 1e-12,
                    "mismatch at ({x}, {y}): {got} vs {}",
                    full[(y * w + x) as usize]
                );
            }
        }
    }
}
