//! Coverage rasterizer, bitmap masks and the two blurs libass applies.
//!
//! The rasterizer samples 16 vertical sub-rows per pixel and integrates each span exactly in x,
//! with nonzero winding. That is enough precision for the 12/255 comparison gate while staying
//! simple and dependency-free. Blur follows libass: `\blur` is a Gaussian with the quantized
//! sigma from `quantize_blur`, `\be` is libass's integer `[[1,2,1],[2,4,2],[1,2,1]]/16` box blur
//! applied `be` times (with libass's pre/post scaling when it runs more than once).

use rpv_text::outline::Point;
use std::sync::Arc;

/// 16 vertical samples per pixel.
const SUBSAMPLES: u32 = 16;
/// Largest bitmap side, matching the limit the text crate uses.
const MAX_SIDE: u32 = 8192;
/// Largest bitmap area (16 megapixels); larger outlines are dropped instead of allocating them.
const MAX_AREA: u64 = 4 * 1024 * 1024;

/// An 8-bit coverage mask positioned at `(x, y)` in output pixels.
#[derive(Clone, Debug)]
pub struct Mask {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub data: Arc<[u8]>,
}

impl Mask {
    pub fn empty() -> Self {
        Mask {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            stride: 0,
            data: Arc::from(Vec::new()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w as i32)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h as i32)
    }

    pub fn from_vec(x: i32, y: i32, w: u32, h: u32, data: Vec<u8>) -> Mask {
        debug_assert_eq!(data.len(), w as usize * h as usize);
        Mask {
            x,
            y,
            w,
            h,
            stride: w,
            data: Arc::from(data),
        }
    }

    pub fn pixel(&self, x: i32, y: i32) -> u8 {
        if x < self.x || y < self.y || x >= self.right() || y >= self.bottom() {
            return 0;
        }
        let col = (x - self.x) as usize;
        let row = (y - self.y) as usize;
        self.data[row * self.stride as usize + col]
    }

    /// Crops to `[x0, x1) x [y0, y1)` and returns `None` when the intersection is empty.
    pub fn crop(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<Mask> {
        let cx0 = x0.max(self.x);
        let cy0 = y0.max(self.y);
        let cx1 = x1.min(self.right());
        let cy1 = y1.min(self.bottom());
        if cx1 <= cx0 || cy1 <= cy0 {
            return None;
        }
        let w = (cx1 - cx0) as u32;
        let h = (cy1 - cy0) as u32;
        let mut data = vec![0u8; w as usize * h as usize];
        for row in 0..h as usize {
            let src = (cy0 - self.y) as usize + row;
            let dst = row * w as usize;
            let from = src * self.stride as usize + (cx0 - self.x) as usize;
            data[dst..dst + w as usize].copy_from_slice(&self.data[from..from + w as usize]);
        }
        Some(Mask::from_vec(cx0, cy0, w, h, data))
    }

    /// Grows the bitmap by zero pixels on every side.
    pub fn padded(&self, pad: u32) -> Mask {
        if pad == 0 || self.is_empty() {
            return self.clone();
        }
        let w = self.w + 2 * pad;
        let h = self.h + 2 * pad;
        if w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_AREA {
            return self.clone();
        }
        let mut data = vec![0u8; w as usize * h as usize];
        for row in 0..self.h as usize {
            let dst = (row + pad as usize) * w as usize + pad as usize;
            let src = row * self.stride as usize;
            data[dst..dst + self.w as usize]
                .copy_from_slice(&self.data[src..src + self.w as usize]);
        }
        Mask::from_vec(self.x - pad as i32, self.y - pad as i32, w, h, data)
    }

    /// Multiplies by a clip mask; pixels outside the clip are cleared.
    pub fn apply_clip(&mut self, clip: &Mask) {
        if self.is_empty() {
            return;
        }
        let mut data = self.data.to_vec();
        for row in 0..self.h as usize {
            for col in 0..self.w as usize {
                let x = self.x + col as i32;
                let y = self.y + row as i32;
                let coverage = u32::from(clip.pixel(x, y));
                if coverage == 0 {
                    data[row * self.stride as usize + col] = 0;
                } else if coverage != 255 {
                    let value = u32::from(data[row * self.stride as usize + col]);
                    data[row * self.stride as usize + col] = ((value * coverage + 127) / 255) as u8;
                }
            }
        }
        self.data = Arc::from(data);
    }

    /// Multiplies by the inverse of a clip: pixels inside the clip are cleared.
    pub fn apply_inverse_clip(&mut self, clip: &Mask) {
        if self.is_empty() {
            return;
        }
        let mut data = self.data.to_vec();
        for row in 0..self.h as usize {
            for col in 0..self.w as usize {
                let x = self.x + col as i32;
                let y = self.y + row as i32;
                let coverage = u32::from(clip.pixel(x, y));
                if coverage == 255 {
                    data[row * self.stride as usize + col] = 0;
                } else if coverage != 0 {
                    let value = u32::from(data[row * self.stride as usize + col]);
                    data[row * self.stride as usize + col] =
                        ((value * (255 - coverage) + 127) / 255) as u8;
                }
            }
        }
        self.data = Arc::from(data);
    }

    /// Keeps `self - other`, used to turn a dilated glyph into its border ring.
    pub fn subtract(&mut self, other: &Mask) {
        if self.is_empty() || other.is_empty() {
            return;
        }
        let mut data = self.data.to_vec();
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        for y in y0..y1 {
            for x in x0..x1 {
                let index = (y - self.y) as usize * self.stride as usize + (x - self.x) as usize;
                let fill = other.pixel(x, y);
                data[index] = data[index].saturating_sub(fill);
            }
        }
        self.data = Arc::from(data);
    }

    /// Keeps `self - other/2`, libass's `ass_fix_outline`.
    pub fn subtract_half(&mut self, other: &Mask) {
        if self.is_empty() || other.is_empty() {
            return;
        }
        let mut data = self.data.to_vec();
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        for y in y0..y1 {
            for x in x0..x1 {
                let index = (y - self.y) as usize * self.stride as usize + (x - self.x) as usize;
                let fill = other.pixel(x, y);
                data[index] = if data[index] > fill {
                    data[index] - fill / 2
                } else {
                    0
                };
            }
        }
        self.data = Arc::from(data);
    }
}

/// Rasterizes closed polylines with nonzero winding, adding `padding` pixels of margin.
pub fn rasterize(polylines: &[Vec<Point>], padding: i32) -> Mask {
    rasterize_within(polylines, padding, None)
}

/// Like [`rasterize`], but only produces coverage inside `bounds` (`x0, y0, x1, y1`).
pub fn rasterize_within(
    polylines: &[Vec<Point>],
    padding: i32,
    bounds: Option<(i32, i32, i32, i32)>,
) -> Mask {
    let mut x_min = f64::INFINITY;
    let mut y_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for points in polylines {
        for point in points {
            if !point.x.is_finite() || !point.y.is_finite() {
                continue;
            }
            x_min = x_min.min(point.x);
            y_min = y_min.min(point.y);
            x_max = x_max.max(point.x);
            y_max = y_max.max(point.y);
        }
    }
    if !x_min.is_finite() || !y_min.is_finite() {
        return Mask::empty();
    }
    let pad = padding.max(0);
    // Clamp before casting: crafted drawings can carry huge coordinates, and the i32
    // subtraction of saturated casts would overflow in debug builds.
    let clamp = |value: f64| value.clamp(-1.0e6, 1.0e6) as i32;
    let pad_f = f64::from(pad);
    let mut x0 = clamp(x_min.floor() - 1.0 - pad_f);
    let mut y0 = clamp(y_min.floor() - 1.0 - pad_f);
    let mut x1 = clamp(x_max.ceil() + 1.0 + pad_f);
    let mut y1 = clamp(y_max.ceil() + 1.0 + pad_f);
    if let Some((bx0, by0, bx1, by1)) = bounds {
        x0 = x0.max(bx0);
        y0 = y0.max(by0);
        x1 = x1.min(bx1);
        y1 = y1.min(by1);
    }
    let w = (x1 - x0).max(0) as u32;
    let h = (y1 - y0).max(0) as u32;
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_AREA {
        return Mask::empty();
    }

    // Very large bitmaps (signs, drawings) trade vertical precision for bounded time.
    let subsamples = if u64::from(w) * u64::from(h) > 4_000_000 {
        4
    } else {
        SUBSAMPLES
    };
    let mut coverage = vec![0.0f32; w as usize * h as usize];
    let mut intersections: Vec<(f64, i32)> = Vec::new();
    for row in 0..h {
        for sub in 0..subsamples {
            let sample_y =
                f64::from(y0) + f64::from(row) + (f64::from(sub) + 0.5) / f64::from(subsamples);
            intersections.clear();
            for points in polylines {
                let count = points.len();
                if count < 3 {
                    continue;
                }
                for i in 0..count {
                    let a = points[i];
                    let b = points[(i + 1) % count];
                    if (a.y <= sample_y && b.y > sample_y) || (b.y <= sample_y && a.y > sample_y) {
                        let t = (sample_y - a.y) / (b.y - a.y);
                        intersections.push((a.x + t * (b.x - a.x), if b.y > a.y { 1 } else { -1 }));
                    }
                }
            }
            if intersections.len() < 2 {
                continue;
            }
            intersections.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut start = 0.0f64;
            for &(x, delta) in &intersections {
                let previous = winding;
                winding += delta;
                if previous == 0 && winding != 0 {
                    start = x;
                } else if previous != 0 && winding == 0 {
                    add_span(
                        &mut coverage,
                        row,
                        w,
                        start - f64::from(x0),
                        x - f64::from(x0),
                    );
                }
            }
        }
    }

    let scale = 255.0 / subsamples as f32;
    let data: Vec<u8> = coverage
        .into_iter()
        .map(|value| (value * scale).round().clamp(0.0, 255.0) as u8)
        .collect();
    Mask::from_vec(x0, y0, w, h, data)
}

fn add_span(coverage: &mut [f32], row: u32, width: u32, start: f64, end: f64) {
    let a = start.max(0.0);
    let b = end.min(f64::from(width));
    if b <= a {
        return;
    }
    let first = a.floor() as u32;
    let last = (b.ceil() as u32).min(width);
    for col in first..last {
        let left = a.max(f64::from(col));
        let right = b.min(f64::from(col) + 1.0);
        if right > left {
            coverage[row as usize * width as usize + col as usize] += (right - left) as f32;
        }
    }
}

/// libass's `ass_be_padding`: how many pixels a `\be` pass can spread.
pub fn be_padding(be: u8) -> u32 {
    match be {
        0..=3 => u32::from(be),
        4..=7 => 4,
        _ => 5,
    }
}

/// Gaussian blur with the sigma libass derives from `\blur` (see [`blur_sigma`]).
pub fn gaussian_blur(mask: &Mask, sigma_x: f64, sigma_y: f64) -> Mask {
    if mask.is_empty() || (sigma_x < 0.05 && sigma_y < 0.05) {
        return mask.clone();
    }
    let radius_x = (3.0 * sigma_x).ceil() as u32;
    let radius_y = (3.0 * sigma_y).ceil() as u32;
    let padded = mask.padded(radius_x.max(radius_y) + 1);
    if padded.is_empty() {
        return mask.clone();
    }
    let w = padded.w as usize;
    let h = padded.h as usize;
    if sigma_x.max(sigma_y) > 8.0 {
        // Large radii: three box passes are a standard Gaussian approximation and keep the cost
        // linear. libass uses a cascade of small kernels for the same reason.
        return box_gaussian(&padded, sigma_x, sigma_y);
    }
    let kernel_x = gaussian_kernel(sigma_x, radius_x);
    let kernel_y = gaussian_kernel(sigma_y, radius_y);
    let mut intermediate = vec![0.0f32; w * h];
    for row in 0..h {
        for col in 0..w {
            let mut sum = 0.0f64;
            for (i, &weight) in kernel_x.iter().enumerate() {
                let offset = i as isize - radius_x as isize;
                let sample = (col as isize + offset).clamp(0, w as isize - 1) as usize;
                sum += f64::from(padded.data[row * w + sample]) * weight;
            }
            intermediate[row * w + col] = sum as f32;
        }
    }
    let mut data = vec![0u8; w * h];
    for row in 0..h {
        for col in 0..w {
            let mut sum = 0.0f64;
            for (i, &weight) in kernel_y.iter().enumerate() {
                let offset = i as isize - radius_y as isize;
                let sample = (row as isize + offset).clamp(0, h as isize - 1) as usize;
                sum += f64::from(intermediate[sample * w + col]) * weight;
            }
            data[row * w + col] = sum.round().clamp(0.0, 255.0) as u8;
        }
    }
    Mask::from_vec(padded.x, padded.y, padded.w, padded.h, data)
}

/// Approximates a Gaussian with three box passes (zero outside the padded mask).
fn box_gaussian(mask: &Mask, sigma_x: f64, sigma_y: f64) -> Mask {
    let radius = |sigma: f64| -> usize {
        if sigma < 0.3 {
            0
        } else {
            (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0)
                .round()
                .max(0.0) as usize
        }
    };
    let rx = radius(sigma_x);
    let ry = radius(sigma_y);
    let w = mask.w as usize;
    let h = mask.h as usize;
    let mut buf: Vec<f32> = mask.data.iter().map(|&value| f32::from(value)).collect();
    let mut scratch = vec![0.0f32; w * h];
    for _ in 0..3 {
        if rx > 0 {
            box_pass(&buf, &mut scratch, w, h, rx, true);
            box_pass(&scratch, &mut buf, w, h, rx, false);
        }
        if ry > 0 {
            box_pass(&buf, &mut scratch, w, h, ry, false);
            box_pass(&scratch, &mut buf, w, h, ry, true);
        }
    }
    let data: Vec<u8> = buf
        .into_iter()
        .map(|value| value.round().clamp(0.0, 255.0) as u8)
        .collect();
    Mask::from_vec(mask.x, mask.y, mask.w, mask.h, data)
}

/// One separable box pass. `horizontal` selects the axis; source and destination differ.
fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, radius: usize, horizontal: bool) {
    let window = 2 * radius + 1;
    if horizontal {
        for row in 0..h {
            let line = &src[row * w..(row + 1) * w];
            let out = &mut dst[row * w..(row + 1) * w];
            let mut sum = 0.0f32;
            for value in &line[..radius.min(w)] {
                sum += value;
            }
            for col in 0..w {
                let right = col + radius;
                if right < w {
                    sum += line[right];
                }
                if col > radius {
                    sum -= line[col - radius - 1];
                }
                out[col] = sum / window as f32;
            }
        }
    } else {
        for col in 0..w {
            let mut sum = 0.0f32;
            for row in 0..radius.min(h) {
                sum += src[row * w + col];
            }
            for row in 0..h {
                let bottom = row + radius;
                if bottom < h {
                    sum += src[bottom * w + col];
                }
                if row > radius {
                    sum -= src[(row - radius - 1) * w + col];
                }
                dst[row * w + col] = sum / window as f32;
            }
        }
    }
}

fn gaussian_kernel(sigma: f64, radius: u32) -> Vec<f64> {
    if sigma < 0.05 {
        return vec![1.0];
    }
    let mut kernel = Vec::with_capacity(radius as usize * 2 + 1);
    let mut total = 0.0;
    for i in 0..=radius {
        let x = f64::from(i);
        let weight = (-x * x / (2.0 * sigma * sigma)).exp();
        kernel.push(weight);
        total += if i == 0 { weight } else { 2.0 * weight };
    }
    for weight in &mut kernel {
        *weight /= total;
    }
    // Mirror the one-sided kernel into a symmetric one.
    let mut full = Vec::with_capacity(radius as usize * 2 + 1);
    for i in (1..=radius).rev() {
        full.push(kernel[i as usize]);
    }
    full.extend_from_slice(&kernel);
    full
}

/// libass's `quantize_blur` + `restore_blur`: the sigma it uses for a `\blur` radius.
pub fn blur_sigma(radius: f64) -> f64 {
    const BLUR_PRECISION: f64 = 1.0 / 256.0;
    const POSITION_PRECISION: f64 = 8.0;
    let scale = 64.0 * BLUR_PRECISION / POSITION_PRECISION;
    let radius = radius * scale;
    let quantized = (1.0 + radius).ln() / BLUR_PRECISION;
    let quantized = quantized.round();
    // `restore_blur` returns sigma^2; the Gaussian itself is parameterized by sigma.
    ((BLUR_PRECISION * quantized).exp_m1() / scale).max(0.0)
}

/// libass's `\be`: pre-scale, repeat the 3x3 kernel, post-scale when `be > 1`, then one more pass.
pub fn be_blur(mask: &Mask, be: u8) -> Mask {
    if be == 0 || mask.is_empty() {
        return mask.clone();
    }
    let padded = mask.padded(be_padding(be));
    let mut buf = padded.data.to_vec();
    let w = padded.w as usize;
    let h = padded.h as usize;
    if be > 1 {
        for value in &mut buf {
            *value = ((*value >> 1) + 1) >> 1;
        }
        for _ in 1..be {
            box_blur_once(&mut buf, w, h);
        }
        for value in &mut buf {
            let value8 = *value;
            *value = (value8 << 2).wrapping_sub(u8::from(value8 > 32));
        }
    }
    box_blur_once(&mut buf, w, h);
    Mask::from_vec(padded.x, padded.y, padded.w, padded.h, buf)
}

/// The 3x3 `[[1,2,1],[2,4,2],[1,2,1]]/16` kernel with edge clamping.
fn box_blur_once(buf: &mut [u8], w: usize, h: usize) {
    if w < 2 || h < 2 {
        return;
    }
    let mut tmp = vec![0u16; w * h];
    for row in 0..h {
        for col in 0..w {
            // libass extends the bitmap with zeros, not with the edge pixel: the border pixel
            // gets 2a+b and is later divided by 16, exactly like the C sliding sum.
            let left = if col > 0 {
                u16::from(buf[row * w + col - 1])
            } else {
                0
            };
            let right = if col + 1 < w {
                u16::from(buf[row * w + col + 1])
            } else {
                0
            };
            tmp[row * w + col] = left + 2 * u16::from(buf[row * w + col]) + right;
        }
    }
    for row in 0..h {
        for col in 0..w {
            let up = if row > 0 {
                u32::from(tmp[(row - 1) * w + col])
            } else {
                0
            };
            let down = if row + 1 < h {
                u32::from(tmp[(row + 1) * w + col])
            } else {
                0
            };
            let sum = up + 2 * u32::from(tmp[row * w + col]) + down;
            buf[row * w + col] = (sum >> 4) as u8;
        }
    }
}

/// Shifts a mask by a quantized pixel offset (1/64 units), like `ass_shift_bitmap`.
///
/// The integer part only moves the mask's origin; the six fractional bits are spread over the
/// neighbouring pixel.
pub fn shift_quantized(mask: &Mask, dx: f64, dy: f64) -> Mask {
    let xi = (dx * 64.0).round() as i32;
    let yi = (dy * 64.0).round() as i32;
    let integer_x = xi >> 6;
    let integer_y = yi >> 6;
    let frac_x = (xi & 63) as u8;
    let frac_y = (yi & 63) as u8;
    let mut shifted = Mask {
        x: mask.x.saturating_add(integer_x),
        y: mask.y.saturating_add(integer_y),
        ..mask.clone()
    };
    if frac_x != 0 {
        shifted = subpixel_x(&shifted, frac_x);
    }
    if frac_y != 0 {
        shifted = subpixel_y(&shifted, frac_y);
    }
    shifted
}

fn subpixel_x(mask: &Mask, fraction: u8) -> Mask {
    let w = mask.w + 1;
    let mut data = vec![0u8; w as usize * mask.h as usize];
    let f = u32::from(fraction);
    for row in 0..mask.h as usize {
        let src = row * mask.stride as usize;
        let dst = row * w as usize;
        for col in 0..mask.w as usize {
            let value = u32::from(mask.data[src + col]);
            let moved = ((value * f) / 64) as u8;
            data[dst + col] = data[dst + col].saturating_add((value as u8) - moved);
            if f > 0 {
                data[dst + col + 1] = data[dst + col + 1].saturating_add(moved);
            }
        }
    }
    Mask::from_vec(mask.x, mask.y, w, mask.h, data)
}

fn subpixel_y(mask: &Mask, fraction: u8) -> Mask {
    let h = mask.h + 1;
    let mut data = vec![0u8; mask.w as usize * h as usize];
    let f = u32::from(fraction);
    for row in 0..mask.h as usize {
        let src = row * mask.stride as usize;
        let dst = row * mask.w as usize;
        let next = (row + 1) * mask.w as usize;
        for col in 0..mask.w as usize {
            let value = u32::from(mask.data[src + col]);
            let moved = ((value * f) / 64) as u8;
            data[dst + col] = data[dst + col].saturating_add((value as u8) - moved);
            if f > 0 {
                data[next + col] = data[next + col].saturating_add(moved);
            }
        }
    }
    Mask::from_vec(mask.x, mask.y, mask.w, h, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Point> {
        vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ]
    }

    #[test]
    fn a_pixel_aligned_rectangle_is_fully_covered_inside_and_empty_outside() {
        let mask = rasterize(&[rect(10.0, 20.0, 30.0, 40.0)], 0);
        assert_eq!(mask.pixel(10, 20), 255);
        assert_eq!(mask.pixel(29, 39), 255);
        assert_eq!(mask.pixel(9, 20), 0);
        assert_eq!(mask.pixel(30, 40), 0);
    }

    #[test]
    fn a_half_pixel_offset_produces_antialiased_columns() {
        let mask = rasterize(&[rect(10.0, 20.0, 10.5, 40.0)], 0);
        // 16 sub-samples, all inside the horizontal half pixel: half coverage everywhere.
        let value = mask.pixel(10, 25);
        assert!((120..=135).contains(&value), "{value}");
        assert_eq!(mask.pixel(11, 25), 0);
    }

    #[test]
    fn counter_holes_stay_empty_with_nonzero_winding() {
        let outer = rect(0.0, 0.0, 10.0, 10.0);
        let mut inner = rect(3.0, 3.0, 7.0, 7.0);
        inner.reverse();
        let mask = rasterize(&[outer, inner], 0);
        assert_eq!(mask.pixel(1, 1), 255);
        assert_eq!(mask.pixel(5, 5), 0);
    }

    #[test]
    fn gaussian_blur_preserves_mass_and_spreads_edges() {
        let mask = rasterize(&[rect(10.0, 10.0, 20.0, 20.0)], 0);
        let blurred = gaussian_blur(&mask, 1.5, 1.5);
        let before: u64 = mask.data.iter().map(|&v| u64::from(v)).sum();
        let after: u64 = blurred.data.iter().map(|&v| u64::from(v)).sum();
        assert!((before as i64 - after as i64).abs() < before as i64 / 20);
        assert!(blurred.pixel(8, 15) > 0);
    }

    #[test]
    fn be_blur_uses_the_vs_filter_kernel_and_keeps_mass() {
        let mask = rasterize(&[rect(10.0, 10.0, 20.0, 20.0)], 0);
        let blurred = be_blur(&mask, 1);
        assert!(blurred.pixel(9, 15) > 0);
        let before: u64 = mask.data.iter().map(|&v| u64::from(v)).sum();
        let after: u64 = blurred.data.iter().map(|&v| u64::from(v)).sum();
        assert!((before as i64 - after as i64).abs() < before as i64 / 10);
    }

    #[test]
    fn multi_pass_be_blur_handles_high_values_without_overflow() {
        let mask = rasterize(&[rect(0.0, 0.0, 40.0, 40.0)], 0);
        let blurred = be_blur(&mask, 2);
        assert!(!blurred.is_empty());
        // The pre/post scaling can produce 64, where the VSFilter post-scale wraps in C.
        assert!(blurred.pixel(20, 20) > 200);
    }

    #[test]
    fn blur_sigma_is_monotonic_and_matches_the_libass_curve() {
        let small = blur_sigma(1.0);
        let large = blur_sigma(4.0);
        assert!(small > 0.0 && large > small, "{small} {large}");
        // libass's radius is already a sigma, so restore_blur(quantize_blur(r)) ~ r.
        assert!((blur_sigma(3.0) - 3.0).abs() < 0.08);
    }

    #[test]
    fn fractional_shift_moves_coverage_right_and_down() {
        let mask = rasterize(&[rect(0.0, 0.0, 4.0, 4.0)], 0);
        let shifted = shift_quantized(&mask, 0.5, 0.0);
        assert!((127..=128).contains(&shifted.pixel(0, 1)));
        assert!((127..=128).contains(&shifted.pixel(4, 1)));
    }
}
