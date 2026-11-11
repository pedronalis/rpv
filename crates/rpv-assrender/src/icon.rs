//! Stroked interface icons drawn from ASS drawing paths.
//!
//! An icon is an ASS drawing (`m`, `l`, `b`) in a 48 x 48 box, like the SVG `viewBox` the
//! interface mockups were drawn in. Unlike a subtitle drawing, which is always filled, an icon is
//! stroked: every contour is an open path with round caps and round joins, and a contour is
//! closed only when its last point returns to its first. A zero-length contour (`m x y l x y`)
//! is a dot as wide as the stroke.
//!
//! Coverage is the distance from each pixel center to the flattened path, so the stroke has the
//! same width everywhere and a one-pixel antialiased edge. The libass border stroker offsets
//! closed contours only, which cannot draw an open line such as `m 13 12 l 13 36`.

use crate::drawing::parse_drawing;
use crate::raster::Mask;
use rpv_text::outline::{Point, Segment};

/// Side of the square the icon paths are drawn in.
pub const VIEWBOX: f64 = 48.0;

/// Largest icon side accepted, in pixels.
const MAX_SIZE: u32 = 1024;

/// Rasterizes `path` as a stroke `stroke_px` output pixels wide into a `size_px` square mask at
/// `(0, 0)`. An unparsable path or an invalid size yields an empty mask.
pub fn rasterize(path: &str, stroke_px: f32, size_px: u32) -> Mask {
    if size_px == 0 || size_px > MAX_SIZE || !stroke_px.is_finite() || stroke_px <= 0.0 {
        return Mask::empty();
    }
    let Some(drawing) = parse_drawing(path) else {
        return Mask::empty();
    };
    let scale = f64::from(size_px) / VIEWBOX;
    let at = |p: Point| Point::new(p.x * scale, p.y * scale);
    let mut segments: Vec<(Point, Point)> = Vec::new();
    for contour in &drawing.outline.contours {
        let mut current = at(contour.start);
        if contour.segments.is_empty() {
            segments.push((current, current));
        }
        for segment in &contour.segments {
            match *segment {
                Segment::Line { to } => {
                    let to = at(to);
                    segments.push((current, to));
                    current = to;
                }
                Segment::Quad { control, to } => {
                    let (c, to) = (at(control), at(to));
                    let from = current;
                    let steps = curve_steps(&[from, c, to]);
                    for i in 1..=steps {
                        let t = i as f64 / steps as f64;
                        let s = 1.0 - t;
                        let p = Point::new(
                            s * s * from.x + 2.0 * s * t * c.x + t * t * to.x,
                            s * s * from.y + 2.0 * s * t * c.y + t * t * to.y,
                        );
                        segments.push((current, p));
                        current = p;
                    }
                }
                Segment::Cubic {
                    control1,
                    control2,
                    to,
                } => {
                    let (c1, c2, to) = (at(control1), at(control2), at(to));
                    let from = current;
                    let steps = curve_steps(&[from, c1, c2, to]);
                    for i in 1..=steps {
                        let t = i as f64 / steps as f64;
                        let s = 1.0 - t;
                        let p = Point::new(
                            s * s * s * from.x
                                + 3.0 * s * s * t * c1.x
                                + 3.0 * s * t * t * c2.x
                                + t * t * t * to.x,
                            s * s * s * from.y
                                + 3.0 * s * s * t * c1.y
                                + 3.0 * s * t * t * c2.y
                                + t * t * t * to.y,
                        );
                        segments.push((current, p));
                        current = p;
                    }
                }
            }
        }
    }
    let radius = f64::from(stroke_px) / 2.0;
    let size = size_px as usize;
    let mut data = vec![0u8; size * size];
    for (row, line) in data.chunks_exact_mut(size).enumerate() {
        let y = row as f64 + 0.5;
        // Only segments whose box reaches this row can cover it.
        let near: Vec<&(Point, Point)> = segments
            .iter()
            .filter(|(a, b)| a.y.min(b.y) - radius - 1.0 <= y && a.y.max(b.y) + radius + 1.0 >= y)
            .collect();
        if near.is_empty() {
            continue;
        }
        for (col, out) in line.iter_mut().enumerate() {
            let p = Point::new(col as f64 + 0.5, y);
            let distance = near
                .iter()
                .map(|(a, b)| distance_to_segment(p, *a, *b))
                .fold(f64::INFINITY, f64::min);
            let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
            *out = (coverage * 255.0).round() as u8;
        }
    }
    Mask::from_vec(0, 0, size_px, size_px, data)
}

/// Flattening steps for a curve: about one per half pixel of control-polygon length.
fn curve_steps(points: &[Point]) -> usize {
    let length: f64 = points
        .windows(2)
        .map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y))
        .sum();
    if !length.is_finite() {
        return 1;
    }
    ((length * 2.0).ceil() as usize).clamp(4, 512)
}

fn distance_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let t = if length < 1e-12 {
        0.0
    } else {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / length).clamp(0.0, 1.0)
    };
    (p.x - (a.x + t * dx)).hypot(p.y - (a.y + t * dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAUSE: &str = "m 18 11 l 18 37 m 30 11 l 30 37";

    fn at(mask: &Mask, x: u32, y: u32) -> u8 {
        mask.data[(y * mask.stride + x) as usize]
    }

    #[test]
    fn icon_fills_its_square_and_draws_a_symmetric_stroke() {
        let mask = rasterize(PAUSE, 3.0, 48);
        assert_eq!((mask.x, mask.y, mask.w, mask.h), (0, 0, 48, 48));
        assert!(mask.data.contains(&255));
        // The two bars are mirror images around x = 24.
        for y in 0..48 {
            for x in 0..24 {
                assert_eq!(at(&mask, x, y), at(&mask, 47 - x, y), "({x}, {y})");
            }
        }
        // Centered on x = 18, a pixel and a half to each side.
        assert_eq!(at(&mask, 17, 24), 255);
        assert_eq!(at(&mask, 16, 24), 128);
        assert_eq!(at(&mask, 15, 24), 0);
        // Round cap: the stroke reaches past the end point by half its width.
        assert!(at(&mask, 17, 9) > 0 && at(&mask, 17, 8) == 0);
        assert_eq!(at(&mask, 24, 24), 0);
    }

    #[test]
    fn open_paths_stay_open_and_closed_paths_are_joined() {
        // An open corner must not get the diagonal a filled drawing would close it with.
        let corner = rasterize("m 18 8 l 18 18 l 8 18", 3.0, 48);
        assert_eq!(at(&corner, 12, 12), 0);
        assert_eq!(at(&corner, 17, 12), 255);
        let triangle = rasterize("m 16 10.5 l 37 24 l 16 37.5 l 16 10.5", 3.0, 48);
        assert_eq!(at(&triangle, 16, 24), 255, "closing edge");
        assert_eq!(at(&triangle, 24, 24), 0, "interior stays hollow");
    }

    #[test]
    fn scaling_keeps_the_stroke_width_in_output_pixels() {
        for size in [24, 44, 96] {
            let mask = rasterize(PAUSE, 3.2, size);
            let row = size / 2;
            let ink: u32 = (0..size).map(|x| u32::from(at(&mask, x, row))).sum();
            // Two bars, each 3.2 px wide.
            let width = ink as f64 / 255.0 / 2.0;
            assert!((width - 3.2).abs() < 0.1, "size {size}: {width}");
        }
    }

    #[test]
    fn a_zero_length_contour_is_a_dot_and_bad_input_is_empty() {
        let dot = rasterize("m 24 24 l 24 24", 8.0, 48);
        assert_eq!(at(&dot, 23, 23), 255);
        assert_eq!(at(&dot, 30, 23), 0);
        assert!(rasterize("l 1 2", 3.0, 48).is_empty());
        assert!(rasterize(PAUSE, 0.0, 48).is_empty());
        assert!(rasterize(PAUSE, 3.0, 0).is_empty());
        assert!(rasterize(PAUSE, f32::NAN, 48).is_empty());
    }
}
