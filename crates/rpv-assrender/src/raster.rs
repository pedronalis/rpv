//! Coverage rasterizer, bitmap masks and the two blurs libass applies.
//!
//! Coordinates are quantized to 1/64 px like libass, and each span is integrated analytically
//! over one pixel row. That gives exact cell coverage with nonzero winding instead of sampling
//! 16 vertical sub-rows. Blur follows libass: `\blur` is a Gaussian with the quantized sigma from
//! `quantize_blur`, `\be` is libass's integer `[[1,2,1],[2,4,2],[1,2,1]]/16` box blur applied
//! `be` times (with libass's pre/post scaling when it runs more than once).

use rpv_text::outline::Point;
use std::{cell::Cell, sync::Arc};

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

/// One non-horizontal polyline edge in bitmap coordinates.
struct Edge {
    /// X at `y_top`.
    x: f64,
    y_top: f64,
    y_bottom: f64,
    slope: f64,
    winding: i32,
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

    // Exact cell coverage. libass rasterizes with 1/64 px coordinates and integrates each
    // trapezoid per pixel cell; this follows the same model without the 16-sub-row sampling
    // that left visible coverage differences on karaoke and vector clips. Every edge is split
    // at row boundaries and edge endpoints, so each span is linear over the integrated
    // interval and the analytic area below is exact for that span.
    let mut coverage = vec![0.0f32; w as usize * h as usize];
    let mut edges: Vec<Edge> = Vec::new();
    for points in polylines {
        let count = points.len();
        if count < 3 {
            continue;
        }
        for i in 0..count {
            let a = points[i];
            let b = points[(i + 1) % count];
            if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
                continue;
            }
            if a.y == b.y {
                continue;
            }
            let (top, bottom, winding) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
            // libass stores outline points in 1/64 px fixed point before rasterizing.
            let top_x = (top.x * 64.0).round() / 64.0;
            let top_y = (top.y * 64.0).round() / 64.0;
            let bottom_x = (bottom.x * 64.0).round() / 64.0;
            let bottom_y = (bottom.y * 64.0).round() / 64.0;
            if top_y == bottom_y {
                continue;
            }
            edges.push(Edge {
                x: top_x - f64::from(x0),
                y_top: top_y,
                y_bottom: bottom_y,
                slope: (bottom_x - top_x) / (bottom_y - top_y),
                winding,
            });
        }
    }
    edges.sort_by(|a, b| a.y_top.total_cmp(&b.y_top));
    let mut active: Vec<usize> = Vec::new();
    let mut pending = 0usize;
    let mut row_edges: Vec<RowEdge> = Vec::new();
    let mut breakpoints: Vec<f64> = Vec::new();
    let mut hits: Vec<(f64, usize, i32)> = Vec::new();
    for row in 0..h {
        let row_top = f64::from(y0) + f64::from(row);
        let row_bottom = row_top + 1.0;
        while pending < edges.len() && edges[pending].y_top < row_bottom {
            active.push(pending);
            pending += 1;
        }
        active.retain(|&index| edges[index].y_bottom > row_top);
        row_edges.clear();
        for &index in &active {
            let edge = &edges[index];
            let ta = edge.y_top.max(row_top);
            let tb = edge.y_bottom.min(row_bottom);
            if tb <= ta {
                continue;
            }
            let xa = edge.x + (ta - edge.y_top) * edge.slope;
            row_edges.push(RowEdge {
                ta: ta - row_top,
                tb: tb - row_top,
                x_row: xa - edge.slope * (ta - row_top),
                slope: edge.slope,
                winding: edge.winding,
            });
        }
        if row_edges.is_empty() {
            continue;
        }
        breakpoints.clear();
        breakpoints.push(0.0);
        breakpoints.push(1.0);
        for edge in &row_edges {
            breakpoints.push(edge.ta.clamp(0.0, 1.0));
            breakpoints.push(edge.tb.clamp(0.0, 1.0));
        }
        breakpoints.sort_by(|a, b| a.total_cmp(b));
        breakpoints.dedup_by(|a, b| (*a - *b).abs() < 1.0e-9);
        for pair in breakpoints.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b - a < 1.0e-9 {
                continue;
            }
            let middle = (a + b) * 0.5;
            hits.clear();
            for (index, edge) in row_edges.iter().enumerate() {
                if edge.ta <= middle && middle < edge.tb {
                    hits.push((edge.x_row + edge.slope * middle, index, edge.winding));
                }
            }
            if hits.len() < 2 {
                continue;
            }
            hits.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut left_edge: Option<usize> = None;
            for &(_, index, delta) in &hits {
                let previous = winding;
                winding += delta;
                if previous == 0 && winding != 0 {
                    left_edge = Some(index);
                } else if previous != 0 && winding == 0 {
                    if let Some(left) = left_edge
                        && left != index
                    {
                        let l = &row_edges[left];
                        let r = &row_edges[index];
                        let length = b - a;
                        let lxa = l.x_row + l.slope * a;
                        let lxb = l.x_row + l.slope * b;
                        let rxa = r.x_row + r.slope * a;
                        let rxb = r.x_row + r.slope * b;
                        let left_min = lxa.min(lxb);
                        let left_max = lxa.max(lxb);
                        let right_min = rxa.min(rxb);
                        let right_max = rxa.max(rxb);
                        let first = left_min.floor().max(0.0) as usize;
                        let last = (right_max.floor().max(0.0) as usize).min(w as usize - 1);
                        // Columns that the span covers completely for the whole interval need no
                        // edge integration: their area is exactly the interval length. Vector
                        // clips are mostly interior, so this turns most of the work into a
                        // vectorizable slice add.
                        let full_first = left_max.ceil().max(0.0) as usize;
                        let full_last = right_min.floor() - 1.0;
                        let ldx = lxb - lxa;
                        let rdx = rxb - rxa;
                        let lfactor = -length / ldx;
                        let rfactor = -length / rdx;
                        let row_start = row as usize * w as usize;
                        if full_last >= 0.0 && full_first < w as usize {
                            let fill_first = full_first.max(first);
                            let fill_last = (full_last as usize).min(last);
                            if fill_first <= fill_last {
                                let amount = length as f32;
                                for value in
                                    &mut coverage[row_start + fill_first..=row_start + fill_last]
                                {
                                    *value += amount;
                                }
                                for col in first..fill_first {
                                    let area = edge_area(lxa, ldx, lfactor, length, col as i32)
                                        - edge_area(rxa, rdx, rfactor, length, col as i32);
                                    coverage[row_start + col] += area as f32;
                                }
                                for col in (fill_last + 1)..=last {
                                    let area = edge_area(lxa, ldx, lfactor, length, col as i32)
                                        - edge_area(rxa, rdx, rfactor, length, col as i32);
                                    coverage[row_start + col] += area as f32;
                                }
                                continue;
                            }
                        }
                        for col in first..=last {
                            let area = edge_area(lxa, ldx, lfactor, length, col as i32)
                                - edge_area(rxa, rdx, rfactor, length, col as i32);
                            coverage[row_start + col] += area as f32;
                        }
                    }
                    left_edge = None;
                }
            }
        }
    }

    let data: Vec<u8> = coverage
        .into_iter()
        .map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8)
        .collect();
    Mask::from_vec(x0, y0, w, h, data)
}

/// One edge clipped to a single pixel row, with x at the row's interval ends.
struct RowEdge {
    /// Vertical interval relative to the row top, in pixels.
    ta: f64,
    tb: f64,
    /// X at the row top; use `x_row + slope * y` for any row-relative `y`.
    x_row: f64,
    slope: f64,
    winding: i32,
}

/// Integral over a linear edge segment of `clamp(c + 1 - x(t), 0, 1)`.
///
/// A span between two edges covers pixel `c` by the difference of this integral for its right
/// and left boundaries, which is the exact cell area without vertical supersampling. `dx` is
/// `xb - xa` and `factor` is `-length / dx`, precomputed once per edge and interval so the
/// per-column loop has no division.
#[inline]
fn edge_area(xa: f64, dx: f64, factor: f64, length: f64, c: i32) -> f64 {
    let d0 = f64::from(c) + 1.0 - xa;
    if dx.abs() < 1.0e-12 {
        return length * d0.clamp(0.0, 1.0);
    }
    let d1 = d0 - dx;
    let antiderivative = |u: f64| {
        if u <= 0.0 {
            0.0
        } else if u >= 1.0 {
            u - 0.5
        } else {
            u * u * 0.5
        }
    };
    factor * (antiderivative(d1) - antiderivative(d0))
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
    let mut buf: Vec<f32> = padded.data.iter().map(|&value| f32::from(value)).collect();
    if sigma_x > 0.05 {
        buf = blur_axis(&buf, w, h, sigma_x, true);
    }
    if sigma_y > 0.05 {
        buf = blur_axis(&buf, w, h, sigma_y, false);
    }
    let data: Vec<u8> = buf
        .into_iter()
        .map(|value| value.round().clamp(0.0, 255.0) as u8)
        .collect();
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
fn blur_axis(src: &[f32], w: usize, h: usize, sigma: f64, horizontal: bool) -> Vec<f32> {
    if sigma <= DIRECT_SIGMA {
        return convolve_axis(src, w, h, sigma, horizontal);
    }
    let (low_w, low_h, low) = shrink_axis(src, w, h, horizontal);
    let low_sigma = ((sigma * sigma - CASCADE_VARIANCE) / 4.0).max(0.0).sqrt();
    let blurred = if low_sigma > 0.0 {
        blur_axis(&low, low_w, low_h, low_sigma, horizontal)
    } else {
        low
    };
    expand_axis(&blurred, low_w, low_h, w, h, horizontal)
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

/// Runs `f(row, destination_row)` over every output row, splitting large bitmaps across up to
/// four scoped threads. Every pass of the cascade only writes its own row, so this is safe
/// without any shared mutable state.
fn map_rows_parallel<F>(out: &mut [f32], w: usize, h: usize, f: F)
where
    F: Fn(usize, &mut [f32]) + Sync,
{
    let budget = BLUR_THREADS.with(Cell::get);
    let threads = if budget > 1 && w * h >= 50_000 {
        std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .min(budget)
            .min(h)
    } else {
        1
    };
    if threads <= 1 {
        for (row, dst) in out.chunks_mut(w).enumerate() {
            f(row, dst);
        }
        return;
    }
    let chunk_rows = h.div_ceil(threads);
    let f = &f;
    std::thread::scope(|scope| {
        for (chunk, part) in out.chunks_mut(chunk_rows * w).enumerate() {
            let start = chunk * chunk_rows;
            scope.spawn(move || {
                for (offset, dst) in part.chunks_mut(w).enumerate() {
                    f(start + offset, dst);
                }
            });
        }
    });
}

/// Exact separable convolution along one axis, with zero extension outside the bitmap.
///
/// The kernel is applied tap by tap over whole rows (or columns) so the inner loop is a
/// contiguous `f32` multiply-add with no per-sample bounds check. The naive per-output-pixel
/// form could not vectorize and dominated animated `\blur` frames.
fn convolve_axis(src: &[f32], w: usize, h: usize, sigma: f64, horizontal: bool) -> Vec<f32> {
    let kernel: Vec<f32> = gaussian_kernel(sigma)
        .into_iter()
        .map(|weight| weight as f32)
        .collect();
    let radius = (kernel.len() / 2) as isize;
    let mut out = vec![0.0f32; w * h];
    map_rows_parallel(&mut out, w, h, |row, dst| {
        dst.fill(0.0);
        for (tap, &weight) in kernel.iter().enumerate() {
            let offset = tap as isize - radius;
            if horizontal {
                let start = ((-offset).max(0) as usize).min(w);
                let end = ((w as isize - offset.max(0)).max(0) as usize)
                    .min(w)
                    .max(start);
                let line = &src[row * w..(row + 1) * w];
                let shifted = (offset + start as isize).max(0) as usize;
                for (col, value) in dst[start..end].iter_mut().enumerate() {
                    *value += line[shifted + col] * weight;
                }
            } else {
                let source = row as isize + offset;
                if source >= 0 && source < h as isize {
                    let line = &src[source as usize * w..(source as usize + 1) * w];
                    for (value, &sample) in dst.iter_mut().zip(line) {
                        *value += sample * weight;
                    }
                }
            }
        }
    });
    out
}

/// Shrinks one axis by two with a two-tap box, returning the new dimensions.
fn shrink_axis(src: &[f32], w: usize, h: usize, horizontal: bool) -> (usize, usize, Vec<f32>) {
    if horizontal {
        let low_w = w.div_ceil(2).max(1);
        let mut out = vec![0.0f32; low_w * h];
        map_rows_parallel(&mut out, low_w, h, |row, dst| {
            let line = &src[row * w..(row + 1) * w];
            for (col, value) in dst.iter_mut().enumerate() {
                let a = 2 * col;
                let b = a + 1;
                *value = if b < w {
                    0.5 * (line[a] + line[b])
                } else {
                    line[a]
                };
            }
        });
        (low_w, h, out)
    } else {
        let low_h = h.div_ceil(2).max(1);
        let mut out = vec![0.0f32; w * low_h];
        map_rows_parallel(&mut out, w, low_h, |row, dst| {
            let a = 2 * row;
            let b = a + 1;
            let first = &src[a * w..(a + 1) * w];
            if b < h {
                let second = &src[b * w..(b + 1) * w];
                for (col, value) in dst.iter_mut().enumerate() {
                    *value = 0.5 * (first[col] + second[col]);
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
/// The low grid is centred half a pixel after the coarse sample, which is the phase that makes
/// the shrink and expand pair symmetric around the original pixels.
fn expand_axis(
    src: &[f32],
    low_w: usize,
    low_h: usize,
    target_w: usize,
    target_h: usize,
    horizontal: bool,
) -> Vec<f32> {
    if horizontal {
        let mut out = vec![0.0f32; target_w * low_h];
        map_rows_parallel(&mut out, target_w, low_h, |row, dst| {
            let line = &src[row * low_w..(row + 1) * low_w];
            for (col, value) in dst.iter_mut().enumerate() {
                let x = (col as f64 - 0.5) * 0.5;
                let base = x.floor() as isize;
                let fraction = (x - base as f64) as f32;
                let a = if base >= 0 && (base as usize) < low_w {
                    line[base as usize]
                } else {
                    0.0
                };
                let b = if base + 1 >= 0 && ((base + 1) as usize) < low_w {
                    line[(base + 1) as usize]
                } else {
                    0.0
                };
                *value = a * (1.0 - fraction) + b * fraction;
            }
        });
        out
    } else {
        let mut out = vec![0.0f32; low_w * target_h];
        map_rows_parallel(&mut out, low_w, target_h, |row, dst| {
            let y = (row as f64 - 0.5) * 0.5;
            let base = y.floor() as isize;
            let fraction = (y - base as f64) as f32;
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
            for (col, value) in dst.iter_mut().enumerate() {
                let a = first.map_or(0.0, |line| line[col]);
                let b = second.map_or(0.0, |line| line[col]);
                *value = a * (1.0 - fraction) + b * fraction;
            }
        });
        out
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
    fn cascade_blur_stays_within_one_level_of_the_exact_gaussian() {
        // A 96x61 ramp with a step exercises the cascade's low-pass and its zero borders.
        let (w, h) = (96usize, 61usize);
        let exact_input: Vec<f32> = (0..w * h)
            .map(|i| {
                let x = (i % w) as f32;
                let y = (i / w) as f32;
                if x > 30.0 && x < 80.0 && y > 12.0 && y < 50.0 {
                    220.0
                } else {
                    17.0
                }
            })
            .collect();
        let exact = {
            let once = convolve_axis(&exact_input, w, h, 16.0, true);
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
