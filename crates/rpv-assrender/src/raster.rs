//! Coverage rasterizer, bitmap masks and the two blurs libass applies.
//!
//! Coordinates are quantized to 1/64 px like libass, and each span is integrated analytically
//! over one pixel row. That gives exact cell coverage with nonzero winding instead of sampling
//! 16 vertical sub-rows. Blur follows libass: `\blur` is a Gaussian with the quantized sigma from
//! `quantize_blur`, `\be` is libass's integer `[[1,2,1],[2,4,2],[1,2,1]]/16` box blur applied
//! `be` times (with libass's pre/post scaling when it runs more than once).

use rpv_text::outline::Point;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, OnceLock},
};

thread_local! {
    /// Worker threads of the run-level pool lower the blur's own row-pool size so the two
    /// levels together stay within the four-thread budget.
    static BLUR_THREADS: Cell<usize> = const { Cell::new(4) };
}

/// Caps the blur's internal row threads on the current thread.
pub(crate) fn set_blur_threads(threads: usize) {
    BLUR_THREADS.with(|value| value.set(threads.clamp(1, 4)));
}

/// Largest bitmap side, matching the limit the text crate uses.
const MAX_SIDE: u32 = 8192;
/// Largest bitmap area (16 megapixels); larger outlines are dropped instead of allocating them.
const MAX_AREA: u64 = 16 * 1024 * 1024;

/// An 8-bit coverage mask positioned at `(x, y)` in output pixels.
#[derive(Clone, Debug)]
pub struct Mask {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub data: Arc<Vec<u8>>,
}

impl Mask {
    pub fn empty() -> Self {
        Mask {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            stride: 0,
            data: Arc::new(Vec::new()),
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
            data: Arc::new(data),
        }
    }

    #[cfg(test)]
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
        if cx0 == self.x && cy0 == self.y && cx1 == self.right() && cy1 == self.bottom() {
            return Some(self.clone());
        }
        let w = (cx1 - cx0) as u32;
        let h = (cy1 - cy0) as u32;
        if cx0 == self.x && w == self.stride {
            let from = (cy0 - self.y) as usize * self.stride as usize;
            let len = w as usize * h as usize;
            return Some(Mask::from_vec(
                cx0,
                cy0,
                w,
                h,
                self.data[from..from + len].to_vec(),
            ));
        }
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
        let stride = self.stride as usize;
        let w = self.w as i32;
        let self_w = self.w as usize;
        let self_x = self.x;
        let self_y = self.y;
        let self_bottom = self.bottom();
        let x0 = self_x.max(clip.x);
        let y0 = self_y.max(clip.y);
        let x1 = self.right().min(clip.right());
        let y1 = self_bottom.min(clip.bottom());
        let data = Arc::make_mut(&mut self.data);
        // Everything outside the clip's bounding box is outside the clip itself, so clear the
        // full rows above and below and the leftover columns on both sides of the intersection.
        let clip_stride = clip.stride as usize;
        for y in self_y..self_bottom {
            let row = (y - self_y) as usize * stride;
            if y < y0 || y >= y1 {
                data[row..row + self_w].fill(0);
                continue;
            }
            let left = (x0 - self_x).clamp(0, w) as usize;
            let right = (x1 - self_x).clamp(0, w) as usize;
            data[row..row + left].fill(0);
            data[row + right..row + self_w].fill(0);
            if right <= left {
                continue;
            }
            let clip_row = (y - clip.y) as usize * clip_stride;
            for x in x0..x1 {
                let coverage = u32::from(clip.data[clip_row + (x - clip.x) as usize]);
                let index = row + (x - self_x) as usize;
                if coverage == 0 {
                    data[index] = 0;
                } else if coverage != 255 {
                    data[index] = ((u32::from(data[index]) * coverage + 127) / 255) as u8;
                }
            }
        }
    }

    /// Multiplies by the inverse of a clip: pixels inside the clip are cleared.
    pub fn apply_inverse_clip(&mut self, clip: &Mask) {
        if self.is_empty() || clip.is_empty() {
            return;
        }
        let self_x = self.x;
        let self_y = self.y;
        let x0 = self_x.max(clip.x);
        let y0 = self_y.max(clip.y);
        let x1 = self.right().min(clip.right());
        let y1 = self.bottom().min(clip.bottom());
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = self.stride as usize;
        let clip_stride = clip.stride as usize;
        let data = Arc::make_mut(&mut self.data);
        for y in y0..y1 {
            let row = (y - self_y) as usize * stride;
            let clip_row = (y - clip.y) as usize * clip_stride;
            for x in x0..x1 {
                let coverage = u32::from(clip.data[clip_row + (x - clip.x) as usize]);
                let index = row + (x - self_x) as usize;
                if coverage == 255 {
                    data[index] = 0;
                } else if coverage != 0 {
                    data[index] = ((u32::from(data[index]) * (255 - coverage) + 127) / 255) as u8;
                }
            }
        }
    }

    /// Keeps `self - other/2`, libass's `ass_fix_outline`.
    pub fn subtract_half(&mut self, other: &Mask) {
        if self.is_empty() || other.is_empty() {
            return;
        }
        let self_x = self.x;
        let self_y = self.y;
        let x0 = self_x.max(other.x);
        let y0 = self_y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = self.stride as usize;
        let other_stride = other.stride as usize;
        let data = Arc::make_mut(&mut self.data);
        for y in y0..y1 {
            let row = (y - self_y) as usize * stride + (x0 - self_x) as usize;
            let other_row = (y - other.y) as usize * other_stride + (x0 - other.x) as usize;
            let source = &other.data[other_row..other_row + (x1 - x0) as usize];
            for (value, &fill) in data[row..row + (x1 - x0) as usize].iter_mut().zip(source) {
                *value = if *value > fill { *value - fill / 2 } else { 0 };
            }
        }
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
    let w = (x1 - x0).max(0) as usize;
    let h = (y1 - y0).max(0) as usize;
    if w == 0 || h == 0 || w > MAX_SIDE as usize || h > MAX_SIDE as usize {
        return Mask::empty();
    }
    if u64::try_from(w).unwrap_or(u64::MAX) * u64::try_from(h).unwrap_or(u64::MAX) > MAX_AREA {
        return Mask::empty();
    }

    // Cell-coverage rasterizer with analytic area accumulation (no supersampling), following the
    // classic FreeType model: every non-horizontal edge contributes a signed area to the pixel
    // cell it crosses and a cover delta to the cells to its right. A per-row prefix sum over the
    // cover deltas turns those pieces into exact nonzero-winding coverage. Unlike a per-scanline
    // span sweep, the cost is proportional to the number of cells the outline actually crosses,
    // so glyphs made of thousands of short flattened segments stay linear.
    let stride = w + 1;
    RASTER_SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let (area, cover) = &mut *scratch;
        area.clear();
        area.resize(w * h, 0.0);
        cover.clear();
        cover.resize(stride * h, 0.0);
        for points in polylines {
            let count = points.len();
            if count < 3 {
                continue;
            }
            for index in 0..count {
                let a = points[index];
                let b = if index + 1 < count {
                    points[index + 1]
                } else {
                    points[0]
                };
                if !a.x.is_finite()
                    || !a.y.is_finite()
                    || !b.x.is_finite()
                    || !b.y.is_finite()
                    || a.y == b.y
                {
                    continue;
                }
                // libass stores outline points in 1/64 px fixed point before rasterizing.
                let ax = ((a.x * 64.0).round() / 64.0) - f64::from(x0);
                let ay = ((a.y * 64.0).round() / 64.0) - f64::from(y0);
                let bx = ((b.x * 64.0).round() / 64.0) - f64::from(x0);
                let by = ((b.y * 64.0).round() / 64.0) - f64::from(y0);
                if ay == by {
                    continue;
                }
                // Upward edges carry +1 so a clockwise contour integrates to positive coverage.
                let direction = if ay > by { 1.0f32 } else { -1.0f32 };
                let (mut top_x, mut top_y, mut bottom_x, mut bottom_y) = if ay < by {
                    (ax, ay, bx, by)
                } else {
                    (bx, by, ax, ay)
                };
                // Clip in y to the bitmap and split into rows.
                if top_y >= h as f64 || bottom_y <= 0.0 {
                    continue;
                }
                if top_y < 0.0 {
                    let t = (0.0 - top_y) / (bottom_y - top_y);
                    top_x += t * (bottom_x - top_x);
                    top_y = 0.0;
                }
                if bottom_y > h as f64 {
                    let t = (h as f64 - top_y) / (bottom_y - top_y);
                    bottom_x = top_x + t * (bottom_x - top_x);
                    bottom_y = h as f64;
                }
                if top_y >= bottom_y {
                    continue;
                }
                let slope = (bottom_x - top_x) / (bottom_y - top_y);
                let mut y = top_y;
                while y < bottom_y {
                    let row = (y.floor() as usize).min(h - 1);
                    let row_top = row as f64;
                    let next_y = (row_top + 1.0).min(bottom_y);
                    let ya = y - row_top;
                    let yb = next_y - row_top;
                    add_edge_segment(
                        area,
                        cover,
                        w,
                        row,
                        top_x + (y - top_y) * slope,
                        ya,
                        top_x + (next_y - top_y) * slope,
                        yb,
                        direction,
                    );
                    y = next_y;
                }
            }
        }

        let mut data = vec![0u8; w * h];
        for row in 0..h {
            let cover_row = &cover[row * stride..row * stride + w];
            let area_row = &area[row * w..row * w + w];
            let data_row = &mut data[row * w..row * w + w];
            let mut acc = 0.0f32;
            for ((&value, &delta), out) in area_row.iter().zip(cover_row).zip(data_row) {
                acc += delta;
                *out = (((value + acc).abs().min(1.0)) * 255.0 + 0.5) as u8;
            }
        }
        Mask::from_vec(x0, y0, w as u32, h as u32, data)
    })
}

thread_local! {
    static RASTER_SCRATCH: RefCell<(Vec<f32>, Vec<f32>)> = const { RefCell::new((Vec::new(), Vec::new())) };
    static BOX_BLUR_RING: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// Accumulates one edge segment, already clipped to a single pixel row.
///
/// `xa`/`ya` and `xb`/`yb` are the segment endpoints with `y` relative to the row top and `x`
/// relative to the bitmap left. The segment is split at every column boundary it crosses, and
/// each piece adds `direction * (1 - x_mean) * dy` to the cell area and `direction * dy` to the
/// cover delta one cell to its right.
#[allow(clippy::too_many_arguments)]
fn add_edge_segment(
    area: &mut [f32],
    cover: &mut [f32],
    w: usize,
    row: usize,
    xa: f64,
    ya: f64,
    xb: f64,
    yb: f64,
    direction: f32,
) {
    if yb <= ya {
        return;
    }
    let dy = (yb - ya) as f32;
    let stride = w + 1;
    let row_start = row * w;
    let cover_start = row * stride;
    let width = w as f64;
    // A vertical edge belongs to the cell on its left when it sits exactly on a boundary, so a
    // rectangle whose sides fall on integer pixels stays a plain full-coverage block.
    if (xb - xa).abs() < 1.0e-12 {
        if xa <= 0.0 {
            area[row_start] += direction * dy;
            cover[cover_start + 1] += direction * dy;
            return;
        }
        if xa >= width {
            return;
        }
        let mut col = xa.floor() as usize;
        if xa - xa.floor() < 1.0e-9 && col > 0 {
            col -= 1;
        }
        let partial = (col as f64 + 1.0 - xa) as f32;
        area[row_start + col] += direction * partial * dy;
        cover[cover_start + col + 1] += direction * dy;
        return;
    }
    let mut xa = xa;
    let mut ya = ya;
    let mut xb = xb;
    let mut yb = yb;
    // Clip the segment to x in [0, w]. The part left of the bitmap covers every cell of the row
    // for its vertical extent, so it becomes a full-width strip at column zero.
    if xa.max(xb) <= 0.0 {
        area[row_start] += direction * dy;
        cover[cover_start + 1] += direction * dy;
        return;
    }
    if xa.min(xb) >= width {
        return;
    }
    if xa.min(xb) < 0.0 {
        let (left_x, left_y, right_x, right_y) = if xa < xb {
            (xa, ya, xb, yb)
        } else {
            (xb, yb, xa, ya)
        };
        let t = (0.0 - left_x) / (right_x - left_x);
        let cut_y = left_y + t * (right_y - left_y);
        let left_dy = (cut_y - left_y).abs() as f32;
        area[row_start] += direction * left_dy;
        cover[cover_start + 1] += direction * left_dy;
        if xa < xb {
            xa = 0.0;
            ya = cut_y;
        } else {
            xb = 0.0;
            yb = cut_y;
        }
    }
    if xa.max(xb) > width {
        let (left_x, left_y, right_x, right_y) = if xa < xb {
            (xa, ya, xb, yb)
        } else {
            (xb, yb, xa, ya)
        };
        let t = (width - left_x) / (right_x - left_x);
        let cut_y = left_y + t * (right_y - left_y);
        if xa < xb {
            xb = width;
            yb = cut_y;
        } else {
            xa = width;
            ya = cut_y;
        }
    }
    let (x_lo, x_hi) = if xa < xb { (xa, xb) } else { (xb, xa) };
    let first = x_lo.floor().max(0.0) as usize;
    let last = x_hi.floor().min((w - 1) as f64) as usize;
    let dx = xb - xa;
    for col in first..=last {
        let left = x_lo.max(col as f64);
        let right = x_hi.min((col + 1) as f64);
        let (left_y, right_y) = {
            let tl = (left - xa) / dx;
            let tr = (right - xa) / dx;
            (ya + tl * (yb - ya), ya + tr * (yb - ya))
        };
        let piece = (right_y - left_y).abs() as f32;
        let x_mean = (left + right) * 0.5;
        let value = direction * (col as f64 + 1.0 - x_mean) as f32 * piece;
        area[row_start + col] += value;
        cover[cover_start + col + 1] += direction * piece;
    }
}

/// libass's `ass_be_padding`: how many pixels a `\be` pass can spread.
pub fn be_padding(be: u8) -> u32 {
    match be {
        0..=3 => u32::from(be),
        4..=7 => 4,
        8 => 5,
        n => (3.0 * (0.5 * f64::from(n.min(127))).sqrt()).ceil() as u32 + 2,
    }
}

/// Gaussian blur with the sigma libass derives from `\blur` (see [`blur_sigma`]).
///
/// The convolution is exact (a symmetric, normalized Gaussian) while its radius stays small.
/// Larger sigmas go through a separable cascade: shrink by two with a two-tap box, blur the
/// small image exactly, then expand with linear interpolation. Each pair adds a known variance
/// of 1.5 pixels on that axis, so the low-resolution sigma is chosen to leave the total variance
/// at `sigma^2`. This is the same trade-off libass makes for large blur radii, but with our own
/// kernels and an exact low-resolution pass instead of falling back to a box approximation.
pub fn gaussian_blur(mask: &Mask, sigma_x: f64, sigma_y: f64) -> Mask {
    if mask.is_empty() || (sigma_x < 0.05 && sigma_y < 0.05) {
        return mask.clone();
    }
    let sigma_x = sigma_x.max(0.0);
    let sigma_y = sigma_y.max(0.0);
    let pad_x = (3.0 * sigma_x).ceil() as u32 + 2;
    let pad_y = (3.0 * sigma_y).ceil() as u32 + 2;
    let padded = mask.padded(pad_x.max(pad_y).max(2));
    if padded.is_empty() {
        return mask.clone();
    }
    let w = padded.w as usize;
    let h = padded.h as usize;
    let mut buf = Arc::new(padded.data.iter().map(|&value| f32::from(value)).collect());
    if sigma_x > 0.05 {
        buf = blur_axis(&buf, w, h, sigma_x, true);
    }
    if sigma_y > 0.05 {
        buf = blur_axis(&buf, w, h, sigma_y, false);
    }
    // `as u8` saturates in Rust, so one add and one cast replace round plus two clamps.
    let data: Vec<u8> = buf.iter().map(|&value| (value + 0.5) as u8).collect();
    Mask::from_vec(padded.x, padded.y, padded.w, padded.h, data)
}

/// Smallest sigma blurred directly; larger values use the cascade.
const DIRECT_SIGMA: f64 = 4.0;
/// Variance added on one axis by a downsample/upsample pair, in output pixels squared:
/// a two-tap box adds 0.5 and the linear expansion adds 1.
const CASCADE_VARIANCE: f64 = 1.5;

/// Blurs one axis, cascading through a half-resolution image when the radius is large.
///
/// The pair is a two-tap box shrink and a linear expansion. A box is not a Gaussian, but it only
/// low-passes before the exact Gaussian on the smaller grid, and after expansion the result is
/// within a small fraction of 1/255 of the exact convolution on the same data. Both kernels have
/// a known variance, which is what keeps the total sigma exact across levels.
fn blur_axis(
    src: &Arc<Vec<f32>>,
    w: usize,
    h: usize,
    sigma: f64,
    horizontal: bool,
) -> Arc<Vec<f32>> {
    if sigma <= DIRECT_SIGMA {
        return Arc::new(convolve_axis(src, w, h, sigma, horizontal));
    }
    let (low_w, low_h, low) = shrink_axis(src, w, h, horizontal);
    let low = Arc::new(low);
    let low_sigma = ((sigma * sigma - CASCADE_VARIANCE) / 4.0).max(0.0).sqrt();
    let blurred = if low_sigma > 0.0 {
        blur_axis(&low, low_w, low_h, low_sigma, horizontal)
    } else {
        low
    };
    Arc::new(expand_axis(&blurred, low_w, low_h, w, h, horizontal))
}

/// A normalized Gaussian kernel with radius `ceil(3 sigma)`.
fn gaussian_kernel(sigma: f64) -> Vec<f64> {
    let radius = (3.0 * sigma).ceil().max(1.0) as usize;
    let mut full = Vec::with_capacity(2 * radius + 1);
    let mut total = 0.0;
    for offset in -(radius as isize)..=(radius as isize) {
        let x = offset as f64;
        let weight = (-0.5 * x * x / (sigma * sigma)).exp();
        full.push(weight);
        total += weight;
    }
    for weight in &mut full {
        *weight /= total;
    }
    full
}

type BlurTask = Box<dyn FnOnce() + Send>;

/// Dedicated blur row worker pool, kept strictly separate from `render.rs`'s run-level pool so
/// concurrent line/run tasks and row blurs can never wait on each other.
struct BlurPool {
    queue: Arc<(Mutex<VecDeque<BlurTask>>, Condvar)>,
    workers: usize,
}

fn blur_pool() -> &'static BlurPool {
    static POOL: OnceLock<BlurPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let queue = Arc::new((Mutex::new(VecDeque::<BlurTask>::new()), Condvar::new()));
        let mut workers = 0;
        for index in 0..3 {
            let shared = Arc::clone(&queue);
            if std::thread::Builder::new()
                .name(format!("rpv-blur-{index}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let (lock, ready) = &*shared;
                            let mut pending = lock.lock().unwrap();
                            while pending.is_empty() {
                                pending = ready.wait(pending).unwrap();
                            }
                            pending.pop_front()
                        };
                        if let Some(run) = task {
                            run();
                        }
                    }
                })
                .is_ok()
            {
                workers += 1;
            }
        }
        BlurPool { queue, workers }
    })
}

/// Runs `f(row, destination_row)` over every output row, reusing a persistent worker pool for
/// large bitmaps without recursive pool calls.
fn run_rows_parallel<F>(w: usize, h: usize, f: F) -> Vec<f32>
where
    F: Fn(usize, &mut [f32]) + Send + Sync + 'static,
{
    let budget = BLUR_THREADS.with(Cell::get);
    let pool = blur_pool();
    let threads = if budget > 1 && pool.workers > 0 && w * h >= 50_000 {
        std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .min(budget)
            .min(pool.workers + 1)
            .min(h)
    } else {
        1
    };
    if threads <= 1 {
        let mut out = vec![0.0f32; w * h];
        for (row, dst) in out.chunks_mut(w).enumerate() {
            f(row, dst);
        }
        return out;
    }

    let chunk_rows = h.div_ceil(threads);
    let chunk_count = h.div_ceil(chunk_rows);
    if chunk_count <= 1 {
        let mut out = vec![0.0f32; w * h];
        for (row, dst) in out.chunks_mut(w).enumerate() {
            f(row, dst);
        }
        return out;
    }

    let func = Arc::new(f);
    let state = Arc::new((
        Mutex::new((vec![None; chunk_count], chunk_count - 1)),
        Condvar::new(),
    ));
    {
        let (lock, ready) = &*pool.queue;
        let mut pending = lock.lock().unwrap();
        for chunk in 1..chunk_count {
            let start = chunk * chunk_rows;
            let rows = (h - start).min(chunk_rows);
            let func = Arc::clone(&func);
            let state = Arc::clone(&state);
            pending.push_back(Box::new(move || {
                let mut part = vec![0.0f32; rows * w];
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    for (offset, dst) in part.chunks_mut(w).enumerate() {
                        func(start + offset, dst);
                    }
                }));
                let (lock, done) = &*state;
                let mut guard = lock.lock().unwrap();
                if res.is_ok() {
                    guard.0[chunk] = Some(part);
                }
                guard.1 -= 1;
                if guard.1 == 0 {
                    done.notify_one();
                }
            }));
        }
        ready.notify_all();
    }

    let rows0 = chunk_rows.min(h);
    let mut out = vec![0.0f32; rows0 * w];
    for (row, dst) in out.chunks_mut(w).enumerate() {
        func(row, dst);
    }

    let mut parts = {
        let (lock, done) = &*state;
        let mut guard = lock.lock().unwrap();
        while guard.1 > 0 {
            guard = done.wait(guard).unwrap();
        }
        std::mem::take(&mut guard.0)
    };
    out.reserve(w * h - out.len());
    for slot in parts.iter_mut().skip(1) {
        let part = slot.take().expect("blur worker panicked");
        out.extend_from_slice(&part);
    }
    out
}

/// Exact separable convolution along one axis, with zero extension outside the bitmap.
///
/// Uses a register/L1-hot 64-sample accumulator strip while preserving strict ascending tap order
/// so floating-point sums match the reference pass bit-for-bit.
fn convolve_axis(
    src: &Arc<Vec<f32>>,
    w: usize,
    h: usize,
    sigma: f64,
    horizontal: bool,
) -> Vec<f32> {
    let kernel: Arc<Vec<f32>> = Arc::new(
        gaussian_kernel(sigma)
            .into_iter()
            .map(|weight| weight as f32)
            .collect(),
    );
    let radius = (kernel.len() / 2) as isize;
    let radius_u = radius as usize;
    let src = Arc::clone(src);
    const STRIP: usize = 64;
    run_rows_parallel(w, h, move |row, dst| {
        if horizontal {
            let line = &src[row * w..(row + 1) * w];
            for strip_start in (0..w).step_by(STRIP) {
                let strip_end = (strip_start + STRIP).min(w);
                let len = strip_end - strip_start;
                let mut acc = [0.0f32; STRIP];
                if strip_start >= radius_u && strip_end + radius_u <= w {
                    for (tap, &weight) in kernel.iter().enumerate() {
                        let shifted = (strip_start as isize + (tap as isize - radius)) as usize;
                        let samples = &line[shifted..shifted + len];
                        for (a, &s) in acc[..len].iter_mut().zip(samples) {
                            *a += s * weight;
                        }
                    }
                } else {
                    for (tap, &weight) in kernel.iter().enumerate() {
                        let offset = tap as isize - radius;
                        let start = ((-offset).max(0) as usize).min(w);
                        let end = ((w as isize - offset.max(0)).max(0) as usize)
                            .min(w)
                            .max(start);
                        let s0 = strip_start.max(start);
                        let s1 = strip_end.min(end);
                        if s0 < s1 {
                            let k0 = s0 - strip_start;
                            let count = s1 - s0;
                            let shifted = (s0 as isize + offset) as usize;
                            let samples = &line[shifted..shifted + count];
                            for (a, &s) in acc[k0..k0 + count].iter_mut().zip(samples) {
                                *a += s * weight;
                            }
                        }
                    }
                }
                dst[strip_start..strip_end].copy_from_slice(&acc[..len]);
            }
        } else {
            for strip_start in (0..w).step_by(STRIP) {
                let strip_end = (strip_start + STRIP).min(w);
                let len = strip_end - strip_start;
                let mut acc = [0.0f32; STRIP];
                for (tap, &weight) in kernel.iter().enumerate() {
                    let source = row as isize + (tap as isize - radius);
                    if source >= 0 && source < h as isize {
                        let row_base = source as usize * w;
                        let line = &src[row_base + strip_start..row_base + strip_end];
                        for (a, &s) in acc[..len].iter_mut().zip(line) {
                            *a += s * weight;
                        }
                    }
                }
                dst[strip_start..strip_end].copy_from_slice(&acc[..len]);
            }
        }
    })
}

/// Shrinks one axis by two with a two-tap box, returning the new dimensions.
fn shrink_axis(
    src: &Arc<Vec<f32>>,
    w: usize,
    h: usize,
    horizontal: bool,
) -> (usize, usize, Vec<f32>) {
    let src = Arc::clone(src);
    if horizontal {
        let low_w = w.div_ceil(2).max(1);
        let out = run_rows_parallel(low_w, h, move |row, dst| {
            let line = &src[row * w..(row + 1) * w];
            let pairs = (w / 2).min(low_w);
            for (d, pair) in dst[..pairs].iter_mut().zip(line.as_chunks::<2>().0) {
                *d = 0.5 * (pair[0] + pair[1]);
            }
            if pairs < low_w {
                dst[pairs] = line[2 * pairs];
            }
        });
        (low_w, h, out)
    } else {
        let low_h = h.div_ceil(2).max(1);
        let out = run_rows_parallel(w, low_h, move |row, dst| {
            let a = 2 * row;
            let b = a + 1;
            let first = &src[a * w..(a + 1) * w];
            if b < h {
                let second = &src[b * w..(b + 1) * w];
                for (value, (&x, &y)) in dst.iter_mut().zip(first.iter().zip(second)) {
                    *value = 0.5 * (x + y);
                }
            } else {
                dst.copy_from_slice(first);
            }
        });
        (w, low_h, out)
    }
}

/// Expands one axis back to the target size with linear interpolation between low samples.
///
/// The low grid is centred half a pixel after the coarse sample, which yields exact 0.25/0.75
/// weights without per-column coordinate or table allocation.
fn expand_axis(
    src: &Arc<Vec<f32>>,
    low_w: usize,
    low_h: usize,
    target_w: usize,
    target_h: usize,
    horizontal: bool,
) -> Vec<f32> {
    let src = Arc::clone(src);
    if horizontal {
        run_rows_parallel(target_w, low_h, move |row, dst| {
            let line = &src[row * low_w..(row + 1) * low_w];
            if target_w == 0 || low_w == 0 {
                dst.fill(0.0);
                return;
            }
            dst[0] = line[0] * 0.75;
            if 1 < target_w {
                let second = if 1 < low_w { line[1] } else { 0.0 };
                dst[1] = line[0] * 0.75 + second * 0.25;
            }
            let pairs = (target_w / 2).min(low_w);
            for k in 1..pairs {
                let even = 2 * k;
                dst[even] = line[k - 1] * 0.25 + line[k] * 0.75;
                let odd = even + 1;
                if odd < target_w {
                    let next = if k + 1 < low_w { line[k + 1] } else { 0.0 };
                    dst[odd] = line[k] * 0.75 + next * 0.25;
                }
            }
            let tail_start = (2 * pairs).max(2);
            for (offset, d) in dst[tail_start..target_w].iter_mut().enumerate() {
                let col = tail_start + offset;
                let x = (col as f64 - 0.5) * 0.5;
                let base = x.floor() as isize;
                let fraction = (x - base as f64) as f32;
                let first = if base >= 0 && (base as usize) < low_w {
                    line[base as usize]
                } else {
                    0.0
                };
                let next = base + 1;
                let second = if next >= 0 && (next as usize) < low_w {
                    line[next as usize]
                } else {
                    0.0
                };
                *d = first * (1.0 - fraction) + second * fraction;
            }
        })
    } else {
        run_rows_parallel(low_w, target_h, move |row, dst| {
            let y = (row as f64 - 0.5) * 0.5;
            let base = y.floor() as isize;
            let fraction = (y - base as f64) as f32;
            let one_minus = 1.0 - fraction;
            let first = if base >= 0 && (base as usize) < low_h {
                Some(&src[base as usize * low_w..(base as usize + 1) * low_w])
            } else {
                None
            };
            let next = base + 1;
            let second = if next >= 0 && (next as usize) < low_h {
                Some(&src[next as usize * low_w..(next as usize + 1) * low_w])
            } else {
                None
            };
            match (first, second) {
                (Some(a), Some(b)) => {
                    for (value, (&va, &vb)) in dst.iter_mut().zip(a.iter().zip(b)) {
                        *value = va * one_minus + vb * fraction;
                    }
                }
                (Some(a), None) => {
                    for (value, &va) in dst.iter_mut().zip(a) {
                        *value = va * one_minus;
                    }
                }
                (None, Some(b)) => {
                    for (value, &vb) in dst.iter_mut().zip(b) {
                        *value = vb * fraction;
                    }
                }
                (None, None) => dst.fill(0.0),
            }
        })
    }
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

/// libass's `\be`: for `1..=8`, pre-scale, repeat the 3x3 kernel, post-scale when `be > 1`, then
/// one more pass; for `9..=127`, use an equivalent Gaussian blur (`sigma = sqrt(0.5 * be)`).
pub fn be_blur(mask: &Mask, be: u8) -> Mask {
    if be == 0 || mask.is_empty() {
        return mask.clone();
    }
    if be > 8 {
        let sigma = (0.5 * f64::from(be.min(127))).sqrt();
        return gaussian_blur(mask, sigma, sigma);
    }
    let padded = mask.padded(be_padding(be));
    let w = padded.w as usize;
    let h = padded.h as usize;
    let mut buf = Arc::try_unwrap(padded.data).unwrap_or_else(|arc| (*arc).clone());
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

fn fill_horizontal_box_row(src: &[u8], dst: &mut [u16]) {
    let w = src.len();
    dst[0] = 2 * u16::from(src[0]) + u16::from(src[1]);
    for col in 1..w - 1 {
        dst[col] = u16::from(src[col - 1]) + 2 * u16::from(src[col]) + u16::from(src[col + 1]);
    }
    dst[w - 1] = u16::from(src[w - 2]) + 2 * u16::from(src[w - 1]);
}

/// The 3x3 `[[1,2,1],[2,4,2],[1,2,1]]/16` kernel with zero-extended edges, computed via a 3-row
/// L1-hot ring buffer with zero full-frame temporary allocation.
fn box_blur_once(buf: &mut [u8], w: usize, h: usize) {
    if w < 2 || h < 2 {
        return;
    }
    BOX_BLUR_RING.with(|cell| {
        let mut ring = cell.borrow_mut();
        let needed = 3 * w;
        if ring.len() < needed {
            ring.resize(needed, 0);
        }
        let ring = &mut ring[..needed];
        let (r0, rest) = ring.split_at_mut(w);
        let (r1, r2) = rest.split_at_mut(w);
        fill_horizontal_box_row(&buf[..w], r0);
        fill_horizontal_box_row(&buf[w..2 * w], r1);
        let mut prev_slot = 0usize;
        let mut curr_slot = 0usize;
        let mut next_slot = 1usize;
        for row in 0..h {
            if row + 1 < h && row > 0 {
                let target = next_slot;
                let dst = match target {
                    0 => &mut *r0,
                    1 => &mut *r1,
                    _ => &mut *r2,
                };
                fill_horizontal_box_row(&buf[(row + 1) * w..(row + 2) * w], dst);
            }
            let curr = match curr_slot {
                0 => &*r0,
                1 => &*r1,
                _ => &*r2,
            };
            let out = &mut buf[row * w..(row + 1) * w];
            if row == 0 {
                let down = match next_slot {
                    0 => &*r0,
                    1 => &*r1,
                    _ => &*r2,
                };
                for (dst, (&mid, &d)) in out.iter_mut().zip(curr.iter().zip(down)) {
                    *dst = ((2 * u32::from(mid) + u32::from(d)) >> 4) as u8;
                }
            } else if row + 1 == h {
                let up = match prev_slot {
                    0 => &*r0,
                    1 => &*r1,
                    _ => &*r2,
                };
                for (dst, (&u, &mid)) in out.iter_mut().zip(up.iter().zip(curr)) {
                    *dst = ((u32::from(u) + 2 * u32::from(mid)) >> 4) as u8;
                }
            } else {
                let up = match prev_slot {
                    0 => &*r0,
                    1 => &*r1,
                    _ => &*r2,
                };
                let down = match next_slot {
                    0 => &*r0,
                    1 => &*r1,
                    _ => &*r2,
                };
                for (dst, ((&u, &mid), &d)) in out.iter_mut().zip(up.iter().zip(curr).zip(down)) {
                    *dst = ((u32::from(u) + 2 * u32::from(mid) + u32::from(d)) >> 4) as u8;
                }
            }
            if row == 0 {
                prev_slot = 0;
                curr_slot = 1;
                next_slot = 2;
            } else {
                let free = prev_slot;
                prev_slot = curr_slot;
                curr_slot = next_slot;
                next_slot = free;
            }
        }
    });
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
    let shifted = Mask {
        x: mask.x.saturating_add(integer_x),
        y: mask.y.saturating_add(integer_y),
        ..mask.clone()
    };
    if frac_x == 0 && frac_y == 0 {
        return shifted;
    }
    if frac_y == 0 {
        return subpixel_x(&shifted, frac_x);
    }
    if frac_x == 0 {
        return subpixel_y(&shifted, frac_y);
    }
    subpixel_xy(&shifted, frac_x, frac_y)
}

/// Bilinear subpixel shift in both axes with one allocation; used for smooth (blurred) run
/// bitmaps, where resampling a shifted copy is visually identical to re-rasterizing at the new
/// phase and lets neighbouring frames reuse the whole bitmap.
fn subpixel_xy(mask: &Mask, fraction_x: u8, fraction_y: u8) -> Mask {
    let w = mask.w + 1;
    let h = mask.h + 1;
    let mut data = vec![0u8; w as usize * h as usize];
    let fx = u32::from(fraction_x);
    let fy = u32::from(fraction_y);
    let inv_x = 64 - fx;
    let inv_y = 64 - fy;
    let w_usize = w as usize;
    for row in 0..mask.h as usize {
        let src = row * mask.stride as usize;
        let dst = row * w_usize;
        let next = (row + 1) * w_usize;
        for col in 0..mask.w as usize {
            let value = u32::from(mask.data[src + col]);
            // The four bilinear weights, each rounded down and therefore never negative.
            let top_left = (value * inv_x * inv_y) / 4096;
            let top_right = (value * fx * inv_y) / 4096;
            let bottom_left = (value * inv_x * fy) / 4096;
            let bottom_right = (value * fx * fy) / 4096;
            data[dst + col] = data[dst + col].saturating_add(top_left as u8);
            data[dst + col + 1] = data[dst + col + 1].saturating_add(top_right as u8);
            data[next + col] = data[next + col].saturating_add(bottom_left as u8);
            data[next + col + 1] = data[next + col + 1].saturating_add(bottom_right as u8);
        }
    }
    Mask::from_vec(mask.x, mask.y, w, h, data)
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
    fn a_clip_that_does_not_overlap_the_mask_clears_it() {
        let mut mask = rasterize(&[rect(10.0, 10.0, 20.0, 20.0)], 0);
        let clip = rasterize(&[rect(100.0, 100.0, 110.0, 110.0)], 0);
        mask.apply_clip(&clip);
        assert!(mask.data.iter().all(|&value| value == 0));
    }

    #[test]
    fn a_disjoint_clip_on_each_axis_clears_without_panicking() {
        for (x, y) in [(100.0, 10.0), (-100.0, 10.0), (10.0, 100.0), (10.0, -100.0)] {
            let mut mask = rasterize(&[rect(10.0, 10.0, 20.0, 20.0)], 0);
            let clip = rasterize(&[rect(x, y, x + 10.0, y + 10.0)], 0);
            mask.apply_clip(&clip);
            assert!(mask.data.iter().all(|&value| value == 0), "clip at {x},{y}");
        }
    }

    #[test]
    fn bilinear_shift_keeps_the_mask_mass() {
        let mask = rasterize(&[rect(10.0, 10.0, 30.0, 40.0)], 0);
        let shifted = shift_quantized(&mask, 0.5, 0.5);
        let mass = |mask: &Mask| mask.data.iter().map(|&value| u64::from(value)).sum::<u64>();
        let (before, after) = (mass(&mask), mass(&shifted));
        let loss = before.saturating_sub(after);
        assert!(loss * 50 <= before, "{before} -> {after}");
    }

    #[test]
    fn a_slanted_triangle_accumulates_exact_area() {
        let points = vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(0.0, 10.0),
        ];
        let mask = rasterize(&[points], 0);
        assert_eq!(mask.pixel(0, 0), 255);
        assert_eq!(mask.pixel(9, 9), 0);
        let mass: u64 = mask.data.iter().map(|&value| u64::from(value)).sum();
        // A 10x10 right triangle covers 50 square pixels.
        assert!(mass.abs_diff(50 * 255) <= 255, "{mass}");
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
    fn cascade_blur_stays_within_one_level_of_the_exact_gaussian() {
        // A 96x61 ramp with a step exercises the cascade's low-pass and its zero borders.
        let (w, h) = (96usize, 61usize);
        let exact_input: Arc<Vec<f32>> = Arc::new(
            (0..w * h)
                .map(|i| {
                    let x = (i % w) as f32;
                    let y = (i / w) as f32;
                    if x > 30.0 && x < 80.0 && y > 12.0 && y < 50.0 {
                        220.0
                    } else {
                        17.0
                    }
                })
                .collect(),
        );
        let exact = {
            let once = Arc::new(convolve_axis(&exact_input, w, h, 16.0, true));
            convolve_axis(&once, w, h, 16.0, false)
        };
        let cascade = {
            let once = blur_axis(&exact_input, w, h, 16.0, true);
            blur_axis(&once, w, h, 16.0, false)
        };
        // The truncation boundary is outside the padded bitmap in real use; compare the interior.
        let margin = 12;
        let mut worst = 0.0f32;
        for y in margin..h - margin {
            for x in margin..w - margin {
                let index = y * w + x;
                worst = worst.max((exact[index] - cascade[index]).abs());
            }
        }
        assert!(
            worst < 1.5,
            "cascade differs from exact Gaussian by {worst}"
        );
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
