//! The window's pixels, drawn on the CPU: shapes in the mock's 720 x 506 CSS px, painted at the
//! monitor's scale over black and blended like the browser (on sRGB values), then masked to the
//! rounded window as premultiplied BGRA. Rows go to threads in 16-row blocks dealt in turn, so the
//! disc's weight at the bottom spreads over all of them.

use crate::text::Fonts;
use std::ops::Range;

pub const W: f32 = 720.0;
pub const H: f32 = 506.0;
const RADIUS: f32 = 14.0;
const BLOCK: usize = 16;
/// The disc image's CSS size.
const DISC: f32 = 546.0;

static DISC_CLEAN: &[u8] = include_bytes!("../assets/disc.png");
static DISC_RAW: &[u8] = include_bytes!("../assets/disc-compressed.png");

pub type Rgb = [f32; 3];
pub const WHITE: Rgb = [1.0; 3];

/// A stroke piece: round ends make a capsule, so pieces of one path join round.
pub struct Seg {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub hw: f32,
    pub butt: bool,
}

pub struct Glyph {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub ax: u32,
    pub ay: u32,
}

pub enum Shape {
    RRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
    },
    /// The inner `width` of a rounded rectangle, like an inset box shadow or a border.
    Ring {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        width: f32,
    },
    /// One path: overlapping pieces cover once.
    Strokes(Vec<Seg>),
    /// An ellipse's outline, rotated by `angle` (rad) about its center, white with the opacity of
    /// a horizontal gradient across the 720 px of the ellipse's own (rotated) space.
    Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        angle: f32,
        hw: f32,
        stops: &'static [(f32, f32)],
    },
    /// The two discs, centered and turned by `spin` (rad), each with its opacity.
    Disc {
        cx: f32,
        cy: f32,
        spin: f32,
        clean: f32,
        raw: f32,
    },
    /// Glyphs in device px; `shear` slants them about that baseline (synthetic italic).
    Glyphs {
        face: usize,
        glyphs: Vec<Glyph>,
        shear: Option<i32>,
    },
}

pub struct Op {
    pub shape: Shape,
    pub color: Rgb,
    pub alpha: f32,
}

pub struct Painter {
    pub scale: f32,
    pub width: usize,
    pub height: usize,
    canvas: Vec<Rgb>,
    /// The disc images as decoded: side and straight RGBA.
    sources: [(usize, Vec<u8>); 2],
    /// The same, premultiplied and reduced to the screen's size.
    discs: [Vec<[u8; 4]>; 2],
    disc_size: usize,
}

impl Painter {
    pub fn new(scale: f32) -> Self {
        let decode = |png: &[u8]| {
            let image =
                rpv_still::decode(png, &rpv_still::Limits::default()).expect("embedded disc");
            assert_eq!(image.width, image.height, "the disc is square");
            (image.width as usize, image.rgba())
        };
        let mut painter = Self {
            scale: 0.0,
            width: 0,
            height: 0,
            canvas: Vec::new(),
            sources: [decode(DISC_CLEAN), decode(DISC_RAW)],
            discs: [Vec::new(), Vec::new()],
            disc_size: 0,
        };
        painter.set_scale(scale);
        painter
    }

    pub fn set_scale(&mut self, scale: f32) {
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        self.width = (W * scale).round() as usize;
        self.height = (H * scale).round() as usize;
        self.canvas = vec![[0.0; 3]; self.width * self.height];
        // Larger than the source would only blur; sampling spreads it instead.
        let size = ((DISC * scale).round() as usize).clamp(1, self.sources[0].0);
        self.disc_size = size;
        self.discs = [0, 1].map(|i| shrink(&self.sources[i].1, self.sources[i].0, size));
    }

    /// Paints `ops` into `out` (BGRA, premultiplied, `width` x `height`), the window at `opacity`.
    pub fn render(&mut self, ops: &[Op], fonts: &Fonts, opacity: f32, out: &mut [u8]) {
        assert_eq!(out.len(), self.width * self.height * 4);
        let Painter {
            canvas,
            discs,
            scale,
            width,
            height,
            disc_size,
            ..
        } = self;
        let ctx = Ctx {
            s: *scale,
            w: *width,
            h: *height,
            discs: [&discs[0], &discs[1]],
            disc_size: *disc_size,
            fonts,
            opacity,
        };
        let lanes = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(8);
        let mut work: Vec<Vec<_>> = (0..lanes).map(|_| Vec::new()).collect();
        for (i, (c, o)) in canvas
            .chunks_mut(BLOCK * ctx.w)
            .zip(out.chunks_mut(BLOCK * ctx.w * 4))
            .enumerate()
        {
            work[i % lanes].push((i * BLOCK, c, o));
        }
        std::thread::scope(|scope| {
            for lane in work {
                let ctx = &ctx;
                scope.spawn(move || {
                    for (y0, c, o) in lane {
                        ctx.block(ops, y0, c, o);
                    }
                });
            }
        });
    }
}

struct Ctx<'a> {
    s: f32,
    w: usize,
    h: usize,
    discs: [&'a [[u8; 4]]; 2],
    disc_size: usize,
    fonts: &'a Fonts,
    opacity: f32,
}

#[inline]
fn blend(px: &mut Rgb, color: Rgb, a: f32) {
    for i in 0..3 {
        px[i] += (color[i] - px[i]) * a;
    }
}

/// Signed distance from `p` to a rounded rectangle (center, half size, radius), device px.
#[inline]
fn rrect_sd(p: [f32; 2], c: [f32; 2], half: [f32; 2], r: f32) -> f32 {
    let qx = (p[0] - c[0]).abs() - (half[0] - r);
    let qy = (p[1] - c[1]).abs() - (half[1] - r);
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn cover(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

#[inline]
fn seg_cover(p: [f32; 2], a: [f32; 2], b: [f32; 2], hw: f32, butt: bool) -> f32 {
    let (pax, pay) = (p[0] - a[0], p[1] - a[1]);
    let (bax, bay) = (b[0] - a[0], b[1] - a[1]);
    let len2 = bax * bax + bay * bay;
    if butt {
        let len = len2.sqrt().max(1e-6);
        let along = (pax * bax + pay * bay) / len;
        let across = (pax * bay - pay * bax).abs() / len;
        cover(across - hw) * cover(-along.min(len - along))
    } else {
        let h = if len2 > 0.0 {
            ((pax * bax + pay * bay) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (dx, dy) = (pax - bax * h, pay - bay * h);
        cover((dx * dx + dy * dy).sqrt() - hw)
    }
}

/// Where the line `y` (from the center) crosses the ellipse of semi-axes `a`, `b` rotated by the
/// angle whose cosine and sine are given: the x interval (from the center) inside it.
fn ellipse_span(y: f32, a: f32, b: f32, cos: f32, sin: f32) -> Option<(f32, f32)> {
    let (a2, b2) = (a * a, b * b);
    let qa = cos * cos / a2 + sin * sin / b2;
    let qb = 2.0 * cos * sin * y * (1.0 / a2 - 1.0 / b2);
    let qc = y * y * (sin * sin / a2 + cos * cos / b2) - 1.0;
    let disc = qb * qb - 4.0 * qa * qc;
    (disc >= 0.0).then(|| {
        let root = disc.sqrt();
        ((-qb - root) / (2.0 * qa), (-qb + root) / (2.0 * qa))
    })
}

fn gradient(stops: &[(f32, f32)], u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    for pair in stops.windows(2) {
        let ((u0, a0), (u1, a1)) = (pair[0], pair[1]);
        if u <= u1 {
            return a0 + (a1 - a0) * ((u - u0) / (u1 - u0).max(1e-6)).clamp(0.0, 1.0);
        }
    }
    stops.last().map_or(0.0, |s| s.1)
}

/// Bilinear sample of a premultiplied square image, transparent outside.
#[inline]
fn sample(image: &[[u8; 4]], n: usize, u: f32, v: f32) -> [f32; 4] {
    let (x, y) = (u - 0.5, v - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let mut out = [0.0f32; 4];
    for (dy, wy) in [(0, 1.0 - fy), (1, fy)] {
        for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
            let (sx, sy) = (x0 + dx, y0 + dy);
            if sx < 0 || sy < 0 || sx >= n as isize || sy >= n as isize {
                continue;
            }
            let p = image[sy as usize * n + sx as usize];
            let w = wx * wy;
            for i in 0..4 {
                out[i] += f32::from(p[i]) * w;
            }
        }
    }
    out.map(|v| v / 255.0)
}

/// Area average of a straight-alpha RGBA square of side `n` down to side `d`, premultiplied.
fn shrink(src: &[u8], n: usize, d: usize) -> Vec<[u8; 4]> {
    let weights: Vec<(usize, Vec<f32>)> = (0..d)
        .map(|i| {
            let (lo, hi) = (
                i as f32 * n as f32 / d as f32,
                (i + 1) as f32 * n as f32 / d as f32,
            );
            let start = lo.floor() as usize;
            let end = (hi.ceil() as usize).min(n);
            let w: Vec<f32> = (start..end)
                .map(|j| (hi.min(j as f32 + 1.0) - lo.max(j as f32)).max(0.0) / (hi - lo))
                .collect();
            (start, w)
        })
        .collect();
    // Rows first: n rows of d premultiplied pixels.
    let mut rows = vec![[0.0f32; 4]; n * d];
    for y in 0..n {
        for (x, (start, w)) in weights.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, wk) in w.iter().enumerate() {
                let p = &src[(y * n + start + k) * 4..][..4];
                let a = f32::from(p[3]) / 255.0;
                for c in 0..3 {
                    acc[c] += f32::from(p[c]) * a * wk;
                }
                acc[3] += f32::from(p[3]) * wk;
            }
            rows[y * d + x] = acc;
        }
    }
    let mut out = vec![[0u8; 4]; d * d];
    for (y, (start, w)) in weights.iter().enumerate() {
        for x in 0..d {
            let mut acc = [0.0f32; 4];
            for (k, wk) in w.iter().enumerate() {
                let p = rows[(start + k) * d + x];
                for c in 0..4 {
                    acc[c] += p[c] * wk;
                }
            }
            out[y * d + x] = acc.map(|v| v.round().clamp(0.0, 255.0) as u8);
        }
    }
    out
}

impl Ctx<'_> {
    /// Local rows of the block [y0, y0 + rows) that the device span [top, bottom) touches.
    fn rows(&self, top: f32, bottom: f32, y0: usize, rows: usize) -> Range<usize> {
        let a = (top.floor() as isize - y0 as isize).clamp(0, rows as isize) as usize;
        let b = (bottom.ceil() as isize - y0 as isize).clamp(0, rows as isize) as usize;
        a..b.max(a)
    }
    fn cols(&self, left: f32, right: f32) -> Range<usize> {
        let a = (left.floor() as isize).clamp(0, self.w as isize) as usize;
        let b = (right.ceil() as isize).clamp(0, self.w as isize) as usize;
        a..b.max(a)
    }

    fn block(&self, ops: &[Op], y0: usize, canvas: &mut [Rgb], out: &mut [u8]) {
        canvas.fill([0.0; 3]);
        let rows = canvas.len() / self.w;
        for op in ops {
            self.draw(op, y0, rows, canvas);
        }
        self.finish(y0, rows, canvas, out);
    }

    fn draw(&self, op: &Op, y0: usize, rows: usize, canvas: &mut [Rgb]) {
        let (s, w) = (self.s, self.w);
        let px = |row: usize, col: usize| [col as f32 + 0.5, (y0 + row) as f32 + 0.5];
        match &op.shape {
            &Shape::RRect {
                x,
                y,
                w: rw,
                h: rh,
                r,
            }
            | &Shape::Ring {
                x,
                y,
                w: rw,
                h: rh,
                r,
                ..
            } => {
                let ring = match op.shape {
                    Shape::Ring { width, .. } => Some(width * s),
                    _ => None,
                };
                let (l, t, rt, b) = (x * s, y * s, (x + rw) * s, (y + rh) * s);
                let c = [(l + rt) / 2.0, (t + b) / 2.0];
                let half = [(rt - l) / 2.0, (b - t) / 2.0];
                let r = (r * s).min(half[0]).min(half[1]);
                let all = self.cols(l, rt);
                for row in self.rows(t, b, y0, rows) {
                    let py = (y0 + row) as f32 + 0.5;
                    // A ring's middle rows touch only its sides.
                    let edge = ring.map_or(0.0, |bw| bw + r + 1.0);
                    let sides = ring.is_some() && py > t + edge && py < b - edge;
                    let spans = if sides {
                        let bw = ring.unwrap_or(0.0) + 1.0;
                        [self.cols(l, l + bw), self.cols(rt - bw, rt)]
                    } else {
                        [all.clone(), 0..0]
                    };
                    for col in spans.into_iter().flatten() {
                        let d = rrect_sd(px(row, col), c, half, r);
                        let a = match ring {
                            Some(bw) => cover(d) - cover(d + bw),
                            None => cover(d),
                        } * op.alpha;
                        if a > 0.0 {
                            blend(&mut canvas[row * w + col], op.color, a);
                        }
                    }
                }
            }
            Shape::Strokes(segs) => {
                let dev = |p: [f32; 2]| [p[0] * s, p[1] * s];
                let (mut l, mut t, mut rt, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for g in segs {
                    let pad = g.hw * s + 1.0;
                    l = l.min(g.a[0].min(g.b[0]) * s - pad);
                    rt = rt.max(g.a[0].max(g.b[0]) * s + pad);
                    t = t.min(g.a[1].min(g.b[1]) * s - pad);
                    b = b.max(g.a[1].max(g.b[1]) * s + pad);
                }
                let (rr, cc) = (self.rows(t, b, y0, rows), self.cols(l, rt));
                if rr.is_empty() || cc.is_empty() {
                    return;
                }
                let cw = cc.len();
                let mut cov = vec![0.0f32; cw * rr.len()];
                for g in segs {
                    let (a, bb, hw) = (dev(g.a), dev(g.b), g.hw * s);
                    let pad = hw + 1.0;
                    let srows = self.rows(a[1].min(bb[1]) - pad, a[1].max(bb[1]) + pad, y0, rows);
                    let scols = self.cols(a[0].min(bb[0]) - pad, a[0].max(bb[0]) + pad);
                    for row in srows.start.max(rr.start)..srows.end.min(rr.end) {
                        for col in scols.start.max(cc.start)..scols.end.min(cc.end) {
                            let v = seg_cover(px(row, col), a, bb, hw, g.butt);
                            let slot = &mut cov[(row - rr.start) * cw + col - cc.start];
                            *slot = slot.max(v);
                        }
                    }
                }
                for row in rr.clone() {
                    for col in cc.clone() {
                        let a = cov[(row - rr.start) * cw + col - cc.start] * op.alpha;
                        if a > 0.0 {
                            blend(&mut canvas[row * w + col], op.color, a);
                        }
                    }
                }
            }
            &Shape::Ellipse {
                cx,
                cy,
                rx,
                ry,
                angle,
                hw,
                stops,
            } => {
                let (c, rxd, ryd, hwd) = ([cx * s, cy * s], rx * s, ry * s, hw * s);
                let (sin, cos) = angle.sin_cos();
                let pad = hwd + 1.0;
                for row in 0..rows {
                    let yy = (y0 + row) as f32 + 0.5 - c[1];
                    let Some((a, b)) = ellipse_span(yy, rxd + pad, ryd + pad, cos, sin) else {
                        continue;
                    };
                    let inner = (rxd > pad && ryd > pad)
                        .then(|| ellipse_span(yy, rxd - pad, ryd - pad, cos, sin))
                        .flatten();
                    let spans = match inner {
                        Some((ia, ib)) => [
                            self.cols(c[0] + a, c[0] + ia),
                            self.cols(c[0] + ib, c[0] + b),
                        ],
                        None => [self.cols(c[0] + a, c[0] + b), 0..0],
                    };
                    for col in spans.into_iter().flatten() {
                        let dx = col as f32 + 0.5 - c[0];
                        let (qx, qy) = (cos * dx + sin * yy, -sin * dx + cos * yy);
                        let f = qx * qx / (rxd * rxd) + qy * qy / (ryd * ryd) - 1.0;
                        let (gx, gy) = (2.0 * qx / (rxd * rxd), 2.0 * qy / (ryd * ryd));
                        let d = f / (gx * gx + gy * gy).sqrt().max(1e-6);
                        let v = cover(d.abs() - hwd);
                        if v > 0.0 {
                            let a = v * gradient(stops, (qx / s + cx) / W) * op.alpha;
                            blend(&mut canvas[row * w + col], op.color, a);
                        }
                    }
                }
            }
            &Shape::Disc {
                cx,
                cy,
                spin,
                clean,
                raw,
            } => {
                let c = [cx * s, cy * s];
                let rad = DISC / 2.0 * s;
                let n = self.disc_size;
                let k = n as f32 / (DISC * s);
                let (sin, cos) = spin.sin_cos();
                for row in 0..rows {
                    let dy = (y0 + row) as f32 + 0.5 - c[1];
                    if dy.abs() > rad + 1.0 {
                        continue;
                    }
                    let half = (rad * rad - dy * dy).max(0.0).sqrt() + 1.0;
                    for col in self.cols(c[0] - half, c[0] + half) {
                        let dx = col as f32 + 0.5 - c[0];
                        let u = (cos * dx + sin * dy) * k + n as f32 / 2.0;
                        let v = (-sin * dx + cos * dy) * k + n as f32 / 2.0;
                        let p = &mut canvas[row * w + col];
                        // The compressed disc lies on top: where it is opaque, the clean one is hidden.
                        let top = (raw > 0.0).then(|| sample(self.discs[1], n, u, v));
                        if top.is_none_or(|q| q[3] * raw < 0.999) && clean > 0.0 {
                            let q = sample(self.discs[0], n, u, v);
                            for i in 0..3 {
                                p[i] = p[i] * (1.0 - q[3] * clean) + q[i] * clean;
                            }
                        }
                        if let Some(q) = top {
                            for i in 0..3 {
                                p[i] = p[i] * (1.0 - q[3] * raw) + q[i] * raw;
                            }
                        }
                    }
                }
            }
            Shape::Glyphs {
                face,
                glyphs,
                shear,
            } => {
                let atlas = self.fonts.atlas(*face);
                let alpha = |x: i64, y: u32, g: &Glyph| -> f32 {
                    if x < 0 || x >= i64::from(g.w) {
                        return 0.0;
                    }
                    let i = ((g.ay + y) * atlas.width + g.ax + x as u32) as usize;
                    f32::from(atlas.alpha[i]) / 255.0
                };
                for g in glyphs {
                    let rr = self.rows(g.y as f32, (g.y + g.h as i32) as f32, y0, rows);
                    for row in rr {
                        let gy = ((y0 + row) as i32 - g.y) as u32;
                        // Synthetic italic: rows above the baseline move right by a quarter of
                        // their height, as the browser's oblique does.
                        let shift = shear
                            .map_or(0.0, |base| (base as f32 - ((y0 + row) as f32 + 0.5)) * 0.25);
                        let left = g.x as f32 + shift.floor();
                        for col in self.cols(left, left + g.w as f32 + 1.0) {
                            let sx = col as f32 - g.x as f32 - shift;
                            let i = sx.floor();
                            let f = sx - i;
                            let a =
                                alpha(i as i64, gy, g) * (1.0 - f) + alpha(i as i64 + 1, gy, g) * f;
                            if a > 0.0 {
                                blend(&mut canvas[row * w + col], op.color, a * op.alpha);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Rounds the window's corners, applies its opacity and writes premultiplied BGRA.
    fn finish(&self, y0: usize, rows: usize, canvas: &[Rgb], out: &mut [u8]) {
        let (w, h) = (self.w as f32, self.h as f32);
        let r = RADIUS * self.s;
        let (c, half) = ([w / 2.0, h / 2.0], [w / 2.0, h / 2.0]);
        for row in 0..rows {
            let py = (y0 + row) as f32 + 0.5;
            let corner_row = py < r + 1.0 || py > h - r - 1.0;
            for col in 0..self.w {
                let pxx = col as f32 + 0.5;
                let mut m = self.opacity;
                if corner_row && (pxx < r + 1.0 || pxx > w - r - 1.0) {
                    m *= cover(rrect_sd([pxx, py], c, half, r));
                }
                let p = canvas[row * self.w + col];
                let q = |v: f32| (v * m * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                out[(row * self.w + col) * 4..][..4].copy_from_slice(&[
                    q(p[2]),
                    q(p[1]),
                    q(p[0]),
                    q(1.0),
                ]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_and_coverage_agree_with_the_shapes() {
        // An unrotated ellipse: the line through the center spans the whole width.
        let (a, b) = ellipse_span(0.0, 10.0, 5.0, 1.0, 0.0).unwrap();
        assert!((a + 10.0).abs() < 1e-4 && (b - 10.0).abs() < 1e-4);
        assert!(ellipse_span(6.0, 10.0, 5.0, 1.0, 0.0).is_none());
        // Rotated a quarter turn, the tall axis is vertical.
        let (a, b) = ellipse_span(0.0, 10.0, 5.0, 0.0, 1.0).unwrap();
        assert!((a + 5.0).abs() < 1e-3 && (b - 5.0).abs() < 1e-3);
        assert_eq!(cover(-3.0), 1.0);
        assert_eq!(cover(3.0), 0.0);
        assert!((seg_cover([5.0, 0.5], [0.0, 0.5], [10.0, 0.5], 1.0, false) - 1.0).abs() < 1e-6);
        assert_eq!(
            seg_cover([12.0, 0.5], [0.0, 0.5], [10.0, 0.5], 1.0, true),
            0.0
        );
        assert!((gradient(&[(0.0, 0.0), (1.0, 1.0)], 0.25) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn shrinking_keeps_flat_color_and_premultiplies() {
        let src: Vec<u8> = [200u8, 100, 50, 128].repeat(9);
        let out = shrink(&src, 3, 2);
        assert_eq!(out.len(), 4);
        for p in out {
            assert_eq!(p, [100, 50, 25, 128]);
        }
    }
}
