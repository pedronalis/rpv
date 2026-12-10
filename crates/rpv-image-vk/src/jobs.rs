//! Typed, bounded parameter packing. No GPU work occurs in these constructors.
use crate::{Error, Result};
use rpv_image::{
    ColorSpec, Range, Target,
    filter::{Axis, Weights},
};
pub struct Job {
    pub(crate) params: Vec<u32>,
    pub(crate) input: Vec<u32>,
    pub(crate) count: usize,
}
#[derive(Clone, Copy)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub offset: usize,
    pub row_stride: usize,
    pub pixel_stride: usize,
    pub component_bytes: u8,
    pub bit_shift: u8,
}
fn area(width: u32, height: u32) -> Result<usize> {
    let n = (width as usize)
        .checked_mul(height as usize)
        .ok_or(Error::Invalid("area overflow"))?;
    if width == 0 || height == 0 || width > 32768 || height > 32768 || n > 16_777_216 {
        return Err(Error::Invalid("image dimensions"));
    }
    Ok(n)
}
fn floats(values: &[f32]) -> Result<Vec<u32>> {
    if values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("non-finite samples"));
    }
    Ok(values.iter().map(|v| v.to_bits()).collect())
}
impl Job {
    /// Exercise the same normal-float residual carrier used by production images.
    pub fn pair_carrier_probe(values: &[[[f32; 2]; 3]]) -> Result<Self> {
        if values.is_empty() || values.len() > 65536 {
            return Err(Error::Invalid("carrier probe count"));
        }
        let input: Vec<f32> = values.iter().flatten().flatten().copied().collect();
        Ok(Self {
            params: vec![16, (values.len() * 7) as u32],
            input: floats(&input)?,
            count: values.len() * 7,
        })
    }

    pub fn wide_trace(values: &[f32]) -> Result<Self> {
        let mut out = Self::wide_probe(values)?;
        out.params[0] = 15;
        out.params[1] = (values.len() * 16) as u32;
        out.count = values.len() * 16;
        Ok(out)
    }
    /// Diagnostic decomposition; both limbs are returned without rounding their sum.
    pub fn wide_probe(values: &[f32]) -> Result<Self> {
        if values.is_empty()
            || values.len() > 65536
            || values
                .iter()
                .any(|v| !v.is_finite() || *v <= 0.0 || *v > 1.0)
        {
            return Err(Error::Invalid("wide probe inputs"));
        }
        Ok(Self {
            params: vec![14, (values.len() * 10) as u32],
            input: floats(values)?,
            count: values.len() * 10,
        })
    }

    pub fn filter(
        weights: &Weights,
        input: &[f32],
        width: u32,
        height: u32,
        axis: Axis,
        antiring: f32,
    ) -> Result<Self> {
        if input.len() != area(width, height)? || !(0.0..=1.0).contains(&antiring) {
            return Err(Error::Invalid("samples/antiring"));
        }
        let horizontal = matches!(axis, Axis::Horizontal);
        if weights.source_len != if horizontal { width } else { height }
            || weights.rows.is_empty()
            || weights.rows.len() > 32768
        {
            return Err(Error::Invalid("filter table dimensions"));
        }
        let out_width = if horizontal {
            weights.rows.len() as u32
        } else {
            width
        };
        let out_height = if horizontal {
            height
        } else {
            weights.rows.len() as u32
        };
        let count = area(out_width, out_height)?;
        let taps = weights.rows.iter().try_fold(0usize, |n, r| {
            n.checked_add(r.taps.len())
                .ok_or(Error::Invalid("tap overflow"))
        })?;
        if taps > rpv_image::filter::MAX_TAPS {
            return Err(Error::Invalid("filter work"));
        }
        let mut p = vec![0; 8 + 4 * weights.rows.len()];
        p[..8].copy_from_slice(&[
            0,
            count as u32,
            width,
            out_width,
            out_height,
            u32::from(!horizontal),
            if weights.antiring_enabled() {
                antiring.to_bits()
            } else {
                0
            },
            weights.rows.len() as u32,
        ]);
        for (idx, row) in weights.rows.iter().enumerate() {
            if row.taps.is_empty()
                || row.central.iter().any(|&i| i >= weights.source_len)
                || row.taps.iter().any(|t| {
                    t.index >= weights.source_len
                        || !t.weight.is_finite()
                        || !((t.weight as f32).is_finite())
                })
            {
                return Err(Error::Invalid("filter indices/weights"));
            }
            let start = p.len() as u32;
            p[8 + idx * 4..12 + idx * 4].copy_from_slice(&[
                start,
                row.taps.len() as u32,
                row.central[0],
                row.central[1],
            ]);
            for tap in &row.taps {
                p.push(tap.index);
                p.push((tap.weight as f32).to_bits());
            }
        }
        Ok(Self {
            params: p,
            input: floats(input)?,
            count,
        })
    }
    /// Byte-addressed planar, NV12 and P010 components, including padded rows.
    pub fn unpack(bytes: &[u8], plane: Plane) -> Result<Self> {
        let count = area(plane.width, plane.height)?;
        if !matches!(plane.component_bytes, 1 | 2)
            || plane.bit_shift >= plane.component_bytes * 8
            || plane.pixel_stride < plane.component_bytes as usize
        {
            return Err(Error::Invalid("plane component"));
        }
        let row = (plane.width as usize - 1)
            .checked_mul(plane.pixel_stride)
            .and_then(|v| v.checked_add(plane.component_bytes as usize))
            .ok_or(Error::Invalid("plane row overflow"))?;
        let end = (plane.height as usize - 1)
            .checked_mul(plane.row_stride)
            .and_then(|v| v.checked_add(plane.offset))
            .and_then(|v| v.checked_add(row))
            .ok_or(Error::Invalid("plane extent overflow"))?;
        if row > plane.row_stride
            || end > bytes.len()
            || bytes.len() > 128 * 1024 * 1024
            || [plane.offset, plane.row_stride, plane.pixel_stride]
                .iter()
                .any(|&v| v > u32::MAX as usize)
        {
            return Err(Error::Invalid("plane storage"));
        }
        let input = bytes
            .chunks(4)
            .map(|chunk| {
                let mut b = [0; 4];
                b[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(b)
            })
            .collect();
        Ok(Self {
            params: vec![
                1,
                count as u32,
                plane.width,
                plane.offset as u32,
                plane.row_stride as u32,
                plane.pixel_stride as u32,
                plane.component_bytes as u32,
                plane.bit_shift as u32,
            ],
            input,
            count,
        })
    }
    pub fn ycbcr(codes: &[[f32; 3]], source: ColorSpec) -> Result<Self> {
        rpv_image::color::Transform::new(source, Target::sdr(203.0))
            .map_err(|_| Error::Invalid("color specification"))?;
        if codes.is_empty() || codes.len() > 16_777_216 / 3 {
            return Err(Error::Invalid("color count"));
        }
        let input: Vec<f32> = codes.iter().flatten().copied().collect();
        let count = input.len();
        let (kr, kb) = match source.matrix {
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            8 => (0.25, 0.25),
            9 | 10 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        let mut params = vec![
            2,
            count as u32,
            source.matrix as u32,
            u32::from(source.range == Range::Full),
            source.bit_depth as u32,
        ];
        for value in [kr, kb] {
            let hi = value as f32;
            params.extend([hi.to_bits(), ((value - f64::from(hi)) as f32).to_bits()]);
        }
        let shift = f64::from(1u32 << (source.bit_depth - 8));
        let full = source.range == Range::Full;
        let y_span = if full {
            f64::from((1u32 << source.bit_depth) - 1)
        } else {
            219.0 * shift
        };
        let uv_span = if full { y_span } else { 224.0 * shift };
        for value in [
            1.0 / y_span,
            1.0 / uv_span,
            2.0 * (1.0 - kr),
            2.0 * (1.0 - kb),
            -2.0 * kb * (1.0 - kb) / (1.0 - kr - kb),
            -2.0 * kr * (1.0 - kr) / (1.0 - kr - kb),
        ] {
            let hi = value as f32;
            params.extend([hi.to_bits(), ((value - f64::from(hi)) as f32).to_bits()]);
        }
        Ok(Self {
            params,
            input: floats(&input)?,
            count,
        })
    }
}

impl Job {
    pub fn color(
        rgb: &[[f32; 3]],
        transform: &rpv_image::color::Transform,
        encode: bool,
    ) -> Result<Self> {
        if rgb.is_empty() || rgb.len() > 16_777_216 {
            return Err(Error::Invalid("color dimensions"));
        }
        let input: Vec<_> = rgb.iter().flatten().copied().collect();
        let spec = transform.source_spec();
        let target = transform.target();
        let reference = transform.reference();
        if [target.peak_nits, reference.sdr_white_nits]
            .iter()
            .any(|&v| !((v as f32).is_normal()))
        {
            return Err(Error::Invalid("luminance outside normal FP32 domain"));
        }
        if encode && target.transfer == rpv_image::OutputTransfer::Bt1886 {
            let low = (target.black_nits as f32).powf(1.0 / 2.4);
            let high = (target.peak_nits as f32).powf(1.0 / 2.4);
            if high - low <= 16.0 * f32::EPSILON * high {
                return Err(Error::Invalid("BT.1886 span collapses in FP32"));
            }
        }

        let mut p = vec![
            if encode { 4 } else { 3 },
            input.len() as u32,
            spec.transfer as u32,
            spec.matrix as u32,
            (reference.sdr_white_nits as f32).to_bits(),
            (reference.hlg_peak_nits as f32).to_bits(),
        ];
        p.extend(
            transform
                .gamut_matrix()
                .into_iter()
                .flatten()
                .map(|v| (v as f32).to_bits()),
        );
        let (source, target_luma) = transform.luma_coefficients();
        p.extend(
            source
                .into_iter()
                .chain(target_luma)
                .map(|v| (v as f32).to_bits()),
        );
        p.push(match target.transfer {
            rpv_image::OutputTransfer::Bt1886 => 1886,
            rpv_image::OutputTransfer::H273(v) => v as u32,
        });
        p.push((target.black_nits as f32).to_bits());
        p.push((target.peak_nits as f32).to_bits());
        for v in transform.gamut_matrix().into_iter().flatten().chain(source) {
            p.push(((v - f64::from(v as f32)) as f32).to_bits());
        }
        let gamma = 1.2 + 0.42 * (reference.hlg_peak_nits / 1000.0).log10() - 1.0;
        p.extend([
            (gamma as f32).to_bits(),
            ((gamma - f64::from(gamma as f32)) as f32).to_bits(),
        ]);
        p.extend(
            [reference.sdr_white_nits, reference.hlg_peak_nits]
                .map(|v| ((v - f64::from(v as f32)) as f32).to_bits()),
        );
        Ok(Self {
            params: p,
            count: input.len(),
            input: floats(&input)?,
        })
    }
    pub fn tone(nits: &[f32], curve: &rpv_image::tone::Curve) -> Result<Self> {
        if nits.is_empty() || nits.len() > 16_777_216 {
            return Err(Error::Invalid("tone dimensions"));
        }
        let source = curve.source_peak_nits();
        let t = curve.target();
        let white = source.min(t.peak_nits);
        let (knots, values, slopes) = curve.spline_nodes();
        let mut p = vec![
            5,
            nits.len() as u32,
            u32::from(curve.mapping() == rpv_image::ToneMap::Spline),
            (source as f32).to_bits(),
            (t.black_nits as f32).to_bits(),
            (white as f32).to_bits(),
        ];
        p.extend(
            knots
                .into_iter()
                .chain(values)
                .chain(slopes)
                .map(|v| (v as f32).to_bits()),
        );
        let lo = rpv_image::color::pq_encode(0.0);
        let span = rpv_image::color::pq_encode(source) - lo;
        let min = (rpv_image::color::pq_encode(t.black_nits) - lo) / span;
        let max = (rpv_image::color::pq_encode(white) - lo) / span;
        let power = if min > 0.0 {
            4.0_f64.min(1.0 / min)
        } else {
            4.0
        };
        p.extend([lo, span, min, max, 1.5 * max - 0.5, power].map(|v| (v as f32).to_bits()));
        Ok(Self {
            params: p,
            input: floats(nits)?,
            count: nits.len(),
        })
    }
    pub fn quantize(
        rgb: &[[f32; 3]],
        width: u32,
        height: u32,
        source_id: u64,
        depth: u8,
        dither: bool,
    ) -> Result<Self> {
        if rgb.len() != area(width, height)? || !(8..=16).contains(&depth) {
            return Err(Error::Invalid("quantization parameters"));
        }
        let input: Vec<_> = rgb.iter().flatten().copied().collect();
        Ok(Self {
            params: vec![
                6,
                input.len() as u32,
                width,
                height,
                depth as u32,
                source_id as u32,
                (source_id >> 32) as u32,
                u32::from(dither),
            ],
            count: input.len(),
            input: floats(&input)?,
        })
    }
    pub fn deband(
        rgb: &[[f32; 3]],
        width: u32,
        height: u32,
        params: rpv_image::noise::Deband,
    ) -> Result<Self> {
        if rgb.len() != area(width, height)?
            || !(1..=16).contains(&params.radius)
            || !params.threshold.is_finite()
            || !(0.0..=0.05).contains(&params.threshold)
            || !(0.0..=1.0).contains(&params.strength)
            || rgb
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(Error::Invalid("deband parameters"));
        }
        let input: Vec<_> = rgb.iter().flatten().copied().collect();
        Ok(Self {
            params: vec![
                7,
                input.len() as u32,
                width,
                height,
                params.radius as u32,
                (params.threshold as f32).to_bits(),
                (params.strength as f32).to_bits(),
                u32::from(params.enabled),
            ],
            count: input.len(),
            input: floats(&input)?,
        })
    }
    /// Raw PCG words for exact tests, not rounded through f32.
    pub fn random_hash(points: &[(u32, u32, u64)]) -> Result<Self> {
        if points.is_empty() || points.len() > 16_777_216 {
            return Err(Error::Invalid("random count"));
        }
        Ok(Self {
            params: vec![8, points.len() as u32],
            input: points
                .iter()
                .flat_map(|&(x, y, id)| [x, y, id as u32, (id >> 32) as u32])
                .collect(),
            count: points.len(),
        })
    }
    /// Rectangular noise in LSB units;23 high random bits have exact FP32 midpoints.
    pub fn dither_lsb(points: &[(u32, u32, u64)]) -> Result<Self> {
        let mut job = Self::random_hash(points)?;
        job.params[0] = 12;
        Ok(job)
    }
    /// PQ-spaced bins feed the approved CPU PeakState; raw u32 counters.
    pub fn histogram(nits: &[f32], bins: u32) -> Result<Self> {
        if nits.is_empty()
            || nits.len() > 16_777_216
            || !(2..=4096).contains(&bins)
            || nits
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=10000.0).contains(v))
        {
            return Err(Error::Invalid("histogram parameters"));
        }
        let mut p = vec![9, nits.len() as u32, bins];
        // CPU-generated decision edges avoid a transcendental rounding
        // disagreement moving a GPU luminance into the adjacent PQ bin.
        for b in 1..bins {
            let edge = rpv_image::color::pq_decode(f64::from(b) / f64::from(bins));
            let mut f = edge as f32;
            if f64::from(f) < edge {
                f = f.next_up();
            }
            p.push(f.to_bits());
        }
        Ok(Self {
            params: p,
            input: floats(nits)?,
            count: bins as usize,
        })
    }
    /// Both RGB inputs are already target-linear cd/m²; alpha is straight.
    pub fn blend(base: &[[f32; 3]], overlay: &[[f32; 4]]) -> Result<Self> {
        if base.is_empty()
            || base.len() != overlay.len()
            || base.len() > 16_777_216
            || base
                .iter()
                .flatten()
                .any(|v| !v.is_finite() || v.abs() > 100000.0)
            || overlay.iter().any(|p| {
                p.iter().any(|v| !v.is_finite())
                    || p[..3].iter().any(|v| !(0.0..=10000.0).contains(v))
                    || !(0.0..=1.0).contains(&p[3])
            })
        {
            return Err(Error::Invalid("linear overlay parameters"));
        }
        let input: Vec<_> = base
            .iter()
            .zip(overlay)
            .flat_map(|(b, o)| b.iter().chain(o).copied())
            .collect();
        Ok(Self {
            params: vec![10, (base.len() * 3) as u32],
            count: base.len() * 3,
            input: floats(&input)?,
        })
    }
    pub fn pq_probe(nits: &[f32]) -> Result<Self> {
        if nits.is_empty()
            || nits.len() > 16_777_216
            || nits
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=10000.0).contains(v))
        {
            return Err(Error::Invalid("PQ probe samples"));
        }
        let input: Vec<f32> = nits
            .iter()
            .flat_map(|&v| [v, rpv_image::color::pq_encode(f64::from(v)) as f32])
            .collect();
        Ok(Self {
            params: vec![13, (nits.len() * 3) as u32],
            count: nits.len() * 3,
            input: floats(&input)?,
        })
    }
    /// FP16 rounding rejection probe; does not claim an image-format roundtrip.
    pub fn half_precision(values: &[f32]) -> Result<Self> {
        if values.is_empty()
            || values.len() > 16_777_216
            || values.iter().any(|v| v.abs() > 65504.0)
        {
            return Err(Error::Invalid("half precision inputs"));
        }
        Ok(Self {
            params: vec![11, values.len() as u32],
            count: values.len(),
            input: floats(values)?,
        })
    }
}
