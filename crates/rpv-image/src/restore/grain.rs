//! Grain estimation in eight-bit code units, stored as the existing AV1 model.
use crate::{Error, Result};
pub type Model = ash::vk::native::StdVideoAV1FilmGrain;

#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub data: &'a [f64],
    pub width: usize,
    pub height: usize,
}
pub struct Frame<'a> {
    pub planes: [Plane<'a>; 3],
    pub depth: u8,
    pub quantizer_step: Option<f64>,
}

pub fn empty() -> Model {
    Model {
        flags: ash::vk::native::StdVideoAV1FilmGrainFlags {
            _bitfield_align_1: [],
            _bitfield_1: ash::vk::native::__BindgenBitfieldUnit::new([0; 4]),
        },
        grain_scaling_minus_8: 0,
        ar_coeff_lag: 1,
        ar_coeff_shift_minus_6: 1,
        grain_scale_shift: 0,
        grain_seed: 1,
        film_grain_params_ref_idx: 0,
        num_y_points: 0,
        point_y_value: [0; 14],
        point_y_scaling: [0; 14],
        num_cb_points: 0,
        point_cb_value: [0; 10],
        point_cb_scaling: [0; 10],
        num_cr_points: 0,
        point_cr_value: [0; 10],
        point_cr_scaling: [0; 10],
        ar_coeffs_y_plus_128: [-128; 24],
        ar_coeffs_cb_plus_128: [-128; 25],
        ar_coeffs_cr_plus_128: [-128; 25],
        cb_mult: 192,
        cb_luma_mult: 128,
        cb_offset: 256,
        cr_mult: 192,
        cr_luma_mult: 128,
        cr_offset: 256,
    }
}

/// Padding-free, versioned AV1 fields; no native struct bytes are persisted.
pub fn encode(g: &Model) -> Vec<u8> {
    let mut out = b"RPVG\x01".to_vec();
    out.extend(g.flags._bitfield_1.get(0, 32).to_le_bytes()[..4].iter());
    macro_rules! scalar { ($($f:ident),*) => { $(out.extend(g.$f.to_le_bytes());)* }; }
    macro_rules! array { ($($f:ident),*) => { $(out.extend(g.$f.iter().map(|v| *v as u8));)* }; }
    scalar!(
        grain_scaling_minus_8,
        ar_coeff_lag,
        ar_coeff_shift_minus_6,
        grain_scale_shift,
        grain_seed,
        film_grain_params_ref_idx,
        num_y_points
    );
    array!(point_y_value, point_y_scaling);
    scalar!(num_cb_points);
    array!(point_cb_value, point_cb_scaling);
    scalar!(num_cr_points);
    array!(
        point_cr_value,
        point_cr_scaling,
        ar_coeffs_y_plus_128,
        ar_coeffs_cb_plus_128,
        ar_coeffs_cr_plus_128
    );
    scalar!(
        cb_mult,
        cb_luma_mult,
        cb_offset,
        cr_mult,
        cr_luma_mult,
        cr_offset
    );
    out
}
pub fn decode(bytes: &[u8]) -> Option<Model> {
    if bytes.get(..5)? != b"RPVG\x01" {
        return None;
    }
    let mut bytes = &bytes[5..];
    let mut g = empty();
    g.flags._bitfield_1 =
        ash::vk::native::__BindgenBitfieldUnit::new(bytes.get(..4)?.try_into().ok()?);
    bytes = &bytes[4..];
    macro_rules! scalar { ($($f:ident),*) => { $(
        let n = std::mem::size_of_val(&g.$f);
        g.$f = bytes.get(..n)?.iter().enumerate().fold(0_u64, |v,(i,b)| v | (u64::from(*b) << (i*8))) as _;
        bytes = &bytes[n..];
    )* }; }
    macro_rules! array { ($($f:ident),*) => { $(
        let n = g.$f.len();
        for (out, value) in g.$f.iter_mut().zip(bytes.get(..n)?) { *out = *value as _; }
        bytes = &bytes[n..];
    )* }; }
    scalar!(
        grain_scaling_minus_8,
        ar_coeff_lag,
        ar_coeff_shift_minus_6,
        grain_scale_shift,
        grain_seed,
        film_grain_params_ref_idx,
        num_y_points
    );
    array!(point_y_value, point_y_scaling);
    scalar!(num_cb_points);
    array!(point_cb_value, point_cb_scaling);
    scalar!(num_cr_points);
    array!(
        point_cr_value,
        point_cr_scaling,
        ar_coeffs_y_plus_128,
        ar_coeffs_cb_plus_128,
        ar_coeffs_cr_plus_128
    );
    scalar!(
        cb_mult,
        cb_luma_mult,
        cb_offset,
        cr_mult,
        cr_luma_mult,
        cr_offset
    );
    if !bytes.is_empty()
        || g.ar_coeff_lag > 3
        || g.ar_coeff_shift_minus_6 > 3
        || g.grain_scale_shift > 3
        || g.grain_scaling_minus_8 > 3
        || g.cb_offset > 511
        || g.cr_offset > 511
    {
        return None;
    }
    for (values, n) in [
        (&g.point_y_value[..], g.num_y_points),
        (&g.point_cb_value[..], g.num_cb_points),
        (&g.point_cr_value[..], g.num_cr_points),
    ] {
        if n as usize > values.len() || values[..n as usize].windows(2).any(|w| w[0] >= w[1]) {
            return None;
        }
    }
    Some(g)
}

struct Patch {
    residual: [f64; 256],
    luma: Option<Box<[f64; 256]>>,
    mean: f64,
    smooth: f64,
}
fn detrend(r: &mut [f64; 256]) -> (f64, f64) {
    let (mut mean, mut gx, mut gy) = (0.0, 0.0, 0.0);
    for (at, v) in r.iter().enumerate() {
        mean += v / 256.0;
        gx += v * (at % 16) as f64 - v * 7.5;
        gy += v * (at / 16) as f64 - v * 7.5;
    }
    gx /= 5440.0;
    gy /= 5440.0;
    for (at, v) in r.iter_mut().enumerate() {
        *v -= mean + gx * ((at % 16) as f64 - 7.5) + gy * ((at / 16) as f64 - 7.5);
    }
    let mut smooth = 0.0;
    for j in 0..4 {
        for i in 0..4 {
            let mut sum = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    sum += r[(j * 4 + dy) * 16 + i * 4 + dx];
                }
            }
            smooth += (sum / 16.0).powi(2) / 16.0;
        }
    }
    (mean, smooth)
}
fn patches(plane: Plane<'_>, scale: f64, guide: Option<Plane<'_>>) -> Vec<Patch> {
    let mut out = Vec::new();
    // Bound the number of unscaled blocks, spread over the whole source.
    let step = ((plane.width * plane.height / (256 * 2048)).isqrt().max(1)) * 16;
    for y in (0..plane.height.saturating_sub(15)).step_by(step) {
        for x in (0..plane.width.saturating_sub(15)).step_by(step) {
            let mut residual = std::array::from_fn(|at| {
                plane.data[(y + at / 16) * plane.width + x + at % 16] / scale
            });
            let (mean, smooth) = detrend(&mut residual);
            if !(12.0..=243.0).contains(&mean) {
                continue;
            }
            let luma = guide.and_then(|guide| {
                let mut r = Box::new([0.0; 256]);
                for (at, v) in r.iter_mut().enumerate() {
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let sy = ((y + at / 16) * 2 + dy).min(guide.height - 1);
                            let sx = ((x + at % 16) * 2 + dx).min(guide.width - 1);
                            *v += guide.data[sy * guide.width + sx] / (4.0 * scale);
                        }
                    }
                }
                let (_, smooth) = detrend(&mut r);
                (smooth <= 4.0).then_some(r)
            });
            out.push(Patch {
                residual,
                luma,
                mean,
                smooth,
            });
        }
    }
    out
}
fn solve(mut a: [[f64; 6]; 5], n: usize) -> [f64; 5] {
    for i in 0..n {
        let pivot = (i..n)
            .max_by(|x, y| a[*x][i].abs().total_cmp(&a[*y][i].abs()))
            .unwrap();
        a.swap(i, pivot);
        let div = a[i][i];
        if div.abs() < 1e-9 {
            return [0.0; 5];
        }
        for v in &mut a[i][i..] {
            *v /= div;
        }
        let row = a[i];
        for (j, other) in a.iter_mut().enumerate().take(n) {
            if j != i {
                let mul = other[i];
                for (v, pivot) in other[i..].iter_mut().zip(&row[i..]) {
                    *v -= mul * pivot;
                }
            }
        }
    }
    std::array::from_fn(|i| if i < n { a[i][5] } else { 0.0 })
}
fn predictors(p: &Patch, y: usize, x: usize) -> [f64; 5] {
    let r = &p.residual;
    [
        r[(y - 1) * 16 + x - 1],
        r[(y - 1) * 16 + x],
        r[(y - 1) * 16 + x + 1],
        r[y * 16 + x - 1],
        p.luma.as_ref().map_or(0.0, |l| l[y * 16 + x]),
    ]
}
struct Estimate {
    points: Vec<(u8, u8)>,
    coeff: [i8; 4],
    luma: f64,
    sigma: f64,
}
/// Per brightness bin, the smoothest half of the patches that are smooth enough to be
/// texture rather than picture. Shared by the grain model and the flat-area floor.
fn select(patches: Vec<Patch>) -> Selection {
    let mut bins: [Vec<usize>; 8] = std::array::from_fn(|_| Vec::new());
    for (i, p) in patches.iter().enumerate() {
        bins[(p.mean as usize / 32).min(7)].push(i);
    }
    // An input index breaks ties in the same order as the stable full-patch sort.
    for bin in &mut bins {
        bin.sort_unstable_by(|&a, &b| {
            patches[a]
                .smooth
                .total_cmp(&patches[b].smooth)
                .then(a.cmp(&b))
        });
        bin.truncate((bin.len() / 2).max(1));
        bin.retain(|&p| patches[p].smooth <= 4.0);
    }
    Selection { patches, bins }
}
struct Selection {
    patches: Vec<Patch>,
    bins: [Vec<usize>; 8],
}
impl Selection {
    fn bin(&self, i: usize) -> impl Iterator<Item = &Patch> {
        self.bins[i].iter().map(|&p| &self.patches[p])
    }
}
fn estimate(selected: &Selection) -> Estimate {
    let mut a = [[0.0; 6]; 5];
    for p in (0..selected.bins.len()).flat_map(|i| selected.bin(i)) {
        for y in 1..16 {
            for x in 1..15 {
                let v = predictors(p, y, x);
                for i in 0..5 {
                    for j in 0..5 {
                        a[i][j] += v[i] * v[j];
                    }
                    a[i][5] += v[i] * p.residual[y * 16 + x];
                }
            }
        }
    }
    let coeff = solve(a, if a[4][4] > 1e-8 { 5 } else { 4 });
    let quantized = std::array::from_fn::<_, 4, _>(|i| {
        ((coeff[i] * 128.0).round().clamp(-128.0, 127.0) as i32 + 128) as u8 as i8
    });
    let spatial = quantized.map(|v| (v as u8 as f64 - 128.0) / 128.0);
    let mut points = Vec::new();
    let mut sigma_sum = 0.0;
    let mut sigma_count = 0;
    for (i, bin) in selected.bins.iter().enumerate() {
        if bin.len() < 3 {
            continue;
        }
        let mut energies = Vec::with_capacity(bin.len());
        for p in selected.bin(i) {
            let mut energy = 0.0;
            for y in 1..16 {
                for x in 1..15 {
                    let v = predictors(p, y, x);
                    let innovation = p.residual[y * 16 + x]
                        - v[..4].iter().zip(spatial).map(|(a, b)| a * b).sum::<f64>()
                        - coeff[4] * v[4];
                    energy += innovation * innovation / 210.0;
                }
            }
            energies.push(energy);
        }
        energies.sort_by(f64::total_cmp);
        // A few leftover texture/ringing blocks must not set an entire band's
        // grain amplitude. Gaussian block energy has a near-unbiased median.
        let sigma = energies[energies.len() / 2].sqrt();
        sigma_sum += sigma;
        sigma_count += 1;
        // Calibrated digital residues reach sigma 0.63 in eight-bit units.
        // Conservatively leave sub-code dither/compression residue unsynthesized.
        let sigma = if sigma < 0.75 { 0.0 } else { sigma };
        // Existing AV1 table sigma 512: >>4 then scale >>8 => scale/8.
        points.push((
            (i * 32 + 16) as u8,
            (sigma * 8.0).round().clamp(0.0, 255.0) as u8,
        ));
    }
    if points.iter().all(|p| p.1 == 0) {
        points.clear();
    }
    let sigma = if sigma_count == 0 {
        0.0
    } else {
        sigma_sum / sigma_count as f64
    };
    Estimate {
        points,
        coeff: quantized,
        luma: coeff[4],
        sigma,
    }
}

fn validate_frames(frames: &[Frame<'_>]) -> Result<()> {
    if frames.len() > 16 {
        return Err(Error::Limit("grain frames"));
    }
    for f in frames {
        if !matches!(f.depth, 8 | 10)
            || f.quantizer_step.is_some_and(|q| !q.is_finite() || q <= 0.0)
        {
            return Err(Error::Invalid("grain frame"));
        }
        for p in &f.planes[1..] {
            if p.width != f.planes[0].width.div_ceil(2)
                || p.height != f.planes[0].height.div_ceil(2)
            {
                return Err(Error::Invalid("grain 420 geometry"));
            }
        }
        for p in f.planes {
            if p.width == 0
                || p.height == 0
                || p.width > 8192
                || p.height > 8192
                || p.width.checked_mul(p.height) != Some(p.data.len())
                || p.data.len() > crate::noise::MAX_PIXELS
            {
                return Err(Error::Limit("grain plane"));
            }
            let max = f64::from((1_u32 << f.depth) - 1);
            if p.data
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=max).contains(v))
            {
                return Err(Error::Invalid("grain code"));
            }
        }
    }
    Ok(())
}

fn best_quantizer(frames: &[Frame<'_>]) -> Option<f64> {
    frames
        .iter()
        .filter_map(|f| f.quantizer_step)
        .min_by(f64::total_cmp)
}

fn select_plane(frames: &[Frame<'_>], plane: usize, best: Option<f64>) -> Selection {
    let mut samples = Vec::new();
    for f in frames {
        if best.is_some_and(|b| f.quantizer_step.is_none_or(|q| q > b * 1.25)) {
            continue;
        }
        samples.extend(patches(
            f.planes[plane],
            f64::from(1_u32 << (f.depth - 8)),
            (plane != 0).then_some(f.planes[0]),
        ));
    }
    select(samples)
}

/// Select smooth blocks from the least quantized decoded pictures, remove their
/// fitted low-frequency plane, then fit a causal lag-one AV1 autoregression.
/// Values are native code units; all estimation and reduction use FP64.
pub fn measure(frames: &[Frame<'_>]) -> Result<Model> {
    validate_frames(frames)?;
    let best = best_quantizer(frames);
    let luma = estimate(&select_plane(frames, 0, best));
    Ok(measure_model(frames, best, luma))
}

fn measure_model(frames: &[Frame<'_>], best: Option<f64>, luma: Estimate) -> Model {
    let mut g = empty();
    let luma_sigma = luma.sigma;
    g.flags.set_overlap_flag(1);
    g.flags.set_update_grain(1);
    let chroma = (1..3).map(|plane| estimate(&select_plane(frames, plane, best)));
    for (plane, estimate) in std::iter::once(luma).chain(chroma).enumerate() {
        let points = estimate.points;
        let (n, x, y, ar): (&mut u8, &mut [u8], &mut [u8], &mut [i8]) = match plane {
            0 => (
                &mut g.num_y_points,
                &mut g.point_y_value,
                &mut g.point_y_scaling,
                &mut g.ar_coeffs_y_plus_128,
            ),
            1 => (
                &mut g.num_cb_points,
                &mut g.point_cb_value,
                &mut g.point_cb_scaling,
                &mut g.ar_coeffs_cb_plus_128,
            ),
            _ => (
                &mut g.num_cr_points,
                &mut g.point_cr_value,
                &mut g.point_cr_scaling,
                &mut g.ar_coeffs_cr_plus_128,
            ),
        };
        *n = points.len() as u8;
        for (i, (value, scale)) in points.into_iter().enumerate() {
            x[i] = value;
            y[i] = scale;
        }
        ar[..4].copy_from_slice(&estimate.coeff);
        if plane != 0 && estimate.sigma > 0.0 {
            let relation = estimate.luma * luma_sigma / estimate.sigma;
            ar[4] = ((relation * 128.0).round().clamp(-128.0, 127.0) as i32 + 128) as u8 as i8;
        }
    }
    g
}

/// The file's own fine texture in flat areas, per brightness bin of 32 eight-bit codes: the
/// median standard deviation of the detrended 16x16 luma residual over the patches `measure`
/// would use for luma. A bin with fewer than three patches takes the nearest measured bin
/// (the lower one on a tie); with no measured bin every value is zero.
pub fn floor(frames: &[Frame<'_>]) -> Result<[f64; 8]> {
    validate_frames(frames)?;
    let bins = select_plane(frames, 0, best_quantizer(frames));
    Ok(floor_from_selected(&bins))
}

/// Measures both the grain model and the flat-area texture with one luma patch selection.
pub fn measure_with_floor(frames: &[Frame<'_>]) -> Result<(Model, [f64; 8])> {
    validate_frames(frames)?;
    let best = best_quantizer(frames);
    let (luma, floor) = {
        let bins = select_plane(frames, 0, best);
        (estimate(&bins), floor_from_selected(&bins))
    };
    Ok((measure_model(frames, best, luma), floor))
}

fn floor_from_selected(selected: &Selection) -> [f64; 8] {
    let measured: [Option<f64>; 8] = std::array::from_fn(|i| {
        let n = selected.bins[i].len();
        if n < 3 {
            return None;
        }
        let mut sigmas: Vec<_> = selected
            .bin(i)
            .map(|p| (p.residual.iter().map(|v| v * v).sum::<f64>() / 256.0).sqrt())
            .collect();
        sigmas.sort_by(f64::total_cmp);
        Some((sigmas[(n - 1) / 2] + sigmas[n / 2]) / 2.0)
    });
    std::array::from_fn(|i| {
        (0..8)
            .filter(|&k| measured[k].is_some())
            .min_by_key(|&k| (k.abs_diff(i), k))
            .and_then(|k| measured[k])
            .unwrap_or(0.0)
    })
}

/// Restore only the estimated missing amplitude. Remaining = measured*(1-loss).
pub fn missing(model: &Model, loss: f64, ramp: f64) -> Model {
    let mut out = *model;
    let amount = if loss.is_finite() && ramp.is_finite() {
        loss.clamp(0.0, 1.0) * ramp.clamp(0.0, 1.0)
    } else {
        0.0
    };
    for points in [
        &mut out.point_y_scaling[..],
        &mut out.point_cb_scaling[..],
        &mut out.point_cr_scaling[..],
    ] {
        for v in points {
            *v = (f64::from(*v) * amount).round() as u8;
        }
    }
    out
}
pub fn is_empty(model: &Model) -> bool {
    model.point_y_scaling[..usize::from(model.num_y_points).min(14)]
        .iter()
        .all(|v| *v == 0)
        && (model.flags.chroma_scaling_from_luma() != 0
            || (model.point_cb_scaling[..usize::from(model.num_cb_points).min(10)]
                .iter()
                .all(|v| *v == 0)
                && model.point_cr_scaling[..usize::from(model.num_cr_points).min(10)]
                    .iter()
                    .all(|v| *v == 0)))
}
/// AV1 integer synthesis adds its code delta to the FP64 restored picture.
pub fn synthesize(frame: &Frame<'_>, model: &Model, seed: u16) -> Result<[Vec<f64>; 3]> {
    validate_frames(std::slice::from_ref(frame))?;
    let mut model = decode(&encode(model)).ok_or(Error::Invalid("grain model"))?;
    if is_empty(&model) {
        return Ok(frame.planes.map(|p| p.data.to_vec()));
    }
    model.grain_seed = seed;
    let w = frame.planes[0].width;
    let h = frame.planes[0].height;
    // AV1's final 8-bit rounding overstates weak grain (sigma .75 -> .875).
    // Use the same generator at 12 bits, then retain its sub-code delta.
    let factor = f64::from(1u32 << (12 - frame.depth));
    let output = crate::av1_grain::apply(&model, 12, [w, h], [1, 1], 3, false, |p, x, y| {
        (frame.planes[p].data[y * frame.planes[p].width + x] * factor).round() as u16
    });
    let maximum = f64::from((1u32 << frame.depth) - 1);
    Ok(std::array::from_fn(|p| {
        output[p]
            .iter()
            .zip(frame.planes[p].data)
            .map(|(&a, &b)| {
                (b + (f64::from(a) - (b * factor).round()) / factor).clamp(0.0, maximum)
            })
            .collect()
    }))
}

/// Source-time ramp: presenting the same picture again never advances it.
#[derive(Default)]
pub struct Ramp {
    model: Vec<u8>,
    picture: Option<u64>,
    seconds: f64,
}
impl Ramp {
    pub fn update(&mut self, model: Option<&Model>, picture: u64, delta: f64) -> f64 {
        let wire = model
            .filter(|g| !is_empty(g))
            .map(encode)
            .unwrap_or_default();
        if wire != self.model {
            self.model = wire;
            self.picture = Some(picture);
            self.seconds = 0.0;
        } else if self.picture != Some(picture) {
            if delta.is_finite() && (0.0..=1.0).contains(&delta) {
                self.seconds = (self.seconds + delta).min(1.0);
            }
            self.picture = Some(picture);
        }
        if self.model.is_empty() {
            0.0
        } else {
            self.seconds
        }
    }
}
pub fn seed(picture: u64) -> u16 {
    ((picture ^ (picture >> 32)) as u16).max(1)
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn equally_smooth_patches_keep_input_order_at_the_cut() {
        let selection = select(
            [1.0, 2.0, 2.0, 2.0, 0.5, 5.0]
                .into_iter()
                .enumerate()
                .map(|(i, smooth)| Patch {
                    residual: [i as f64; 256],
                    luma: None,
                    mean: 60.0,
                    smooth,
                })
                .collect(),
        );
        assert_eq!(selection.bins[1], [4, 0, 1]);
    }
}
