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
        Ok(Self {
            params: vec![
                2,
                count as u32,
                source.matrix as u32,
                u32::from(source.range == Range::Full),
                source.bit_depth as u32,
            ],
            input: floats(&input)?,
            count,
        })
    }
}
