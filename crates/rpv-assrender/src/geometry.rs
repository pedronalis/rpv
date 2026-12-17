//! Outline transforms and the border stroker.
//!
//! The matrices follow libass's `calc_transform_matrix`/`quantize_transform`: a homogeneous 3x3
//! matrix with a distant perspective camera, applied to the flattened control points. The stroker
//! offsets closed polylines outward with round joins, in the normalized space that turns an
//! elliptical border (`\xbord`/`\ybord`) back into a unit circle.

use rpv_text::outline::Point;

/// Everything libass feeds into the glyph transform.
#[derive(Clone, Copy, Debug)]
pub struct Transform {
    /// Total horizontal scale applied to the outline (style `\fscx`, plus drawing scale).
    pub scale_x: f64,
    /// Total vertical scale applied to the outline (style `\fscy`, plus drawing scale).
    pub scale_y: f64,
    /// Extra vertical offset in output pixels, used by drawings (`\pbo`).
    pub offset_y: f64,
    /// Baseline pen position in output pixels.
    pub x: f64,
    pub y: f64,
    /// Rotation origin in output pixels.
    pub center_x: f64,
    pub center_y: f64,
    /// Ascender in output pixels; `\fax` shears around the baseline.
    pub ascender: f64,
    pub frx: f64,
    pub fry: f64,
    pub frz: f64,
    pub fax: f64,
    pub fay: f64,
    /// Perspective camera distance in output pixels (`20000 * blur_scale_y` in libass).
    pub distance: f64,
}

impl Transform {
    /// 3x3 matrix mapping outline coordinates to output pixels, with the perspective divide still
    /// to be applied by [`transform_points`].
    pub fn matrix(&self) -> [[f64; 3]; 3] {
        let frx = self.frx.to_radians();
        let fry = self.fry.to_radians();
        let frz = self.frz.to_radians();
        let (sin_x, cos_x) = frx.sin_cos();
        let (sin_y, cos_y) = fry.sin_cos();
        let (sin_z, cos_z) = frz.sin_cos();

        let fax = self.fax * self.scale_x / self.scale_y;
        let fay = self.fay * self.scale_y / self.scale_x;
        let x1 = [1.0, fax, (self.x - self.center_x) + self.ascender * fax];
        let y1 = [fay, 1.0, self.y - self.center_y];

        let mut x2 = [0.0; 3];
        let mut y2 = [0.0; 3];
        for i in 0..3 {
            x2[i] = x1[i] * cos_z - y1[i] * sin_z;
            y2[i] = x1[i] * sin_z + y1[i] * cos_z;
        }

        let mut y3 = [0.0; 3];
        let mut z3 = [0.0; 3];
        for i in 0..3 {
            y3[i] = y2[i] * cos_x;
            z3[i] = y2[i] * sin_x;
        }

        let mut x4 = [0.0; 3];
        let mut z4 = [0.0; 3];
        for i in 0..3 {
            x4[i] = x2[i] * cos_y - z3[i] * sin_y;
            z4[i] = x2[i] * sin_y + z3[i] * cos_y;
        }

        let distance = self.distance.max(1.0);
        z4[2] += distance;

        let mut m1 = [[0.0; 3]; 3];
        for i in 0..3 {
            m1[0][i] = z4[i] * self.center_x + x4[i] * distance;
            m1[1][i] = z4[i] * self.center_y + y3[i] * distance;
            m1[2][i] = z4[i];
        }
        // libass scales the outline columns and then adds the glyph's own offset (drawings use
        // `offset_y` to put the drawing's ascender on the baseline).
        let mut m = [[0.0; 3]; 3];
        for i in 0..3 {
            m[0][i] = m1[0][i];
            m[1][i] = m1[1][i];
            m[2][i] = m1[2][i];
        }
        for row in 0..3 {
            m[row][0] = m1[row][0] * self.scale_x;
            m[row][1] = m1[row][1] * self.scale_y;
            m[row][2] = m1[row][1] * self.offset_y + m1[row][2];
        }
        m
    }

    /// Applies the homogeneous matrix to every point of a closed polyline.
    #[cfg(test)]
    pub fn transform_points(&self, points: &[Point]) -> Vec<Point> {
        let m = self.matrix();
        map_points(points, &m)
    }
}

/// Applies a homogeneous 3x3 matrix to each point, dividing by the last coordinate.
#[cfg(test)]
fn map_points(points: &[Point], m: &[[f64; 3]; 3]) -> Vec<Point> {
    points
        .iter()
        .map(|p| {
            let vx = m[0][0] * p.x + m[0][1] * p.y + m[0][2];
            let vy = m[1][0] * p.x + m[1][1] * p.y + m[1][2];
            let vz = m[2][0] * p.x + m[2][1] * p.y + m[2][2];
            let w = 1.0 / vz.max(0.1);
            Point::new(vx * w, vy * w)
        })
        .collect()
}

/// Offsets every closed polyline outward by `border_x`/`border_y`, with round joins.
///
/// The outline is moved to a space where the border is a unit circle, offset by one, and mapped
/// back. Self-intersections are left in the result: the nonzero winding rasterizer resolves them,
/// which is what makes this work for glyphs with holes and for concave contours.
/// Like [`stroke`], but `sign = -1` offsets inward. libass rasterizes both offsets and subtracts
/// them to get the border ring, which has half of its width inside the glyph.
pub fn stroke_signed(
    polylines: &[Vec<Point>],
    border_x: f64,
    border_y: f64,
    sign: f64,
) -> Vec<Vec<Point>> {
    stroke_contours(polylines, border_x, border_y, sign, None)
}

/// Font contours use one winding for the filled side, including counters.
pub(crate) fn stroke_font_outline(
    polylines: &[Vec<Point>],
    border_x: f64,
    border_y: f64,
    sign: f64,
) -> Vec<Vec<Point>> {
    let orientation = polylines
        .iter()
        .map(|p| signed_area(p))
        .max_by(|a, b| a.abs().total_cmp(&b.abs()))
        .unwrap_or(0.0);
    stroke_contours(polylines, border_x, border_y, sign, Some(orientation))
}

fn stroke_contours(
    polylines: &[Vec<Point>],
    border_x: f64,
    border_y: f64,
    sign: f64,
    orientation: Option<f64>,
) -> Vec<Vec<Point>> {
    if border_x <= 0.0 && border_y <= 0.0 {
        return polylines.to_vec();
    }
    let x_scale = if border_x > 0.0 { border_x } else { 1e-3 };
    let y_scale = if border_y > 0.0 { border_y } else { 1e-3 };
    // Chord tolerance for round joins: libass rasterizes in 1/64 px, and a join on a half-pixel
    // border does not need the 128 segments a ten-pixel border does.
    const JOIN_TOLERANCE: f64 = 1.0 / 64.0;
    let radius = border_x.max(border_y).max(JOIN_TOLERANCE);
    let join_step = 2.0 * (1.0 - JOIN_TOLERANCE / radius).clamp(-1.0, 1.0).acos();
    let step_angle = join_step.max(0.02);
    let cos_thresh = step_angle.cos() + 1e-12;
    let inv_x = 1.0 / x_scale;
    let inv_y = 1.0 / y_scale;
    let mut normalized = Vec::new();
    let mut normals = Vec::new();
    let mut result = Vec::with_capacity(polylines.len());
    for points in polylines {
        if points.len() < 3 {
            continue;
        }
        let area = orientation.unwrap_or_else(|| signed_area(points));
        let direction = if area < 0.0 { -sign } else { sign };
        normalized.clear();
        normalized.extend(
            points
                .iter()
                .map(|p| Point::new(p.x * inv_x, p.y * inv_y)),
        );
        let mut offset = offset_closed(&normalized, &mut normals, direction, step_angle, cos_thresh);
        if offset.len() < 3 {
            continue;
        }
        for p in &mut offset {
            p.x *= x_scale;
            p.y *= y_scale;
        }
        result.push(offset);
    }
    result
}

fn right_normal(a: Point, b: Point) -> Point {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-12 {
        Point::new(0.0, 0.0)
    } else {
        let inv = 1.0 / len;
        Point::new(dy * inv, -dx * inv)
    }
}

fn signed_area(points: &[Point]) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    let mut area = 0.0;
    for i in 0..n {
        let a = points[i];
        let b = if i + 1 < n { points[i + 1] } else { points[0] };
        area += a.x * b.y - b.x * a.y;
    }
    area
}

fn offset_closed(
    points: &[Point],
    normals: &mut Vec<Point>,
    direction: f64,
    join_step: f64,
    cos_thresh: f64,
) -> Vec<Point> {
    let n = points.len();
    normals.clear();
    normals.reserve(n);
    for i in 0..n {
        let b = if i + 1 < n { points[i + 1] } else { points[0] };
        let normal = right_normal(points[i], b);
        normals.push(Point::new(normal.x * direction, normal.y * direction));
    }
    let mut result = Vec::with_capacity(n * 4);
    for i in 0..n {
        let next_idx = if i + 1 < n { i + 1 } else { 0 };
        let a = points[i];
        let b = points[next_idx];
        let normal = normals[i];
        if normal.x == 0.0 && normal.y == 0.0 {
            continue;
        }
        result.push(Point::new(a.x + normal.x, a.y + normal.y));
        result.push(Point::new(b.x + normal.x, b.y + normal.y));
        // Round join from this edge's normal to the next one.
        let next = normals[next_idx];
        if next.x != 0.0 || next.y != 0.0 {
            let dot = normal.x * next.x + normal.y * next.y;
            if dot >= cos_thresh {
                continue;
            }
            let start = normal.y.atan2(normal.x);
            let end = next.y.atan2(next.x);
            let mut delta = end - start;
            while delta > std::f64::consts::PI {
                delta -= std::f64::consts::TAU;
            }
            while delta < -std::f64::consts::PI {
                delta += std::f64::consts::TAU;
            }
            let steps = ((delta.abs() / join_step).ceil() as usize).clamp(1, 128);
            for step in 1..steps {
                let angle = start + delta * (step as f64 / steps as f64);
                let (sin_a, cos_a) = angle.sin_cos();
                result.push(Point::new(b.x + cos_a, b.y + sin_a));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(size: f64) -> Vec<Point> {
        vec![
            Point::new(0.0, 0.0),
            Point::new(size, 0.0),
            Point::new(size, size),
            Point::new(0.0, size),
        ]
    }

    fn area(points: &[Point]) -> f64 {
        let mut sum = 0.0;
        for i in 0..points.len() {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            sum += a.x * b.y - b.x * a.y;
        }
        sum / 2.0
    }

    #[test]
    fn uniform_stroke_keeps_the_winding_and_grows_the_box() {
        let stroked = stroke_signed(&[square(10.0)], 2.0, 2.0, 1.0);
        assert_eq!(stroked.len(), 1);
        assert!(area(&stroked[0]).abs() > 100.0);
        let bounds = bounds(&stroked[0]);
        assert!(bounds.0 <= -1.99 && bounds.2 >= 11.99, "{bounds:?}");
    }

    fn bounds(points: &[Point]) -> (f64, f64, f64, f64) {
        let mut b = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for p in points {
            b.0 = b.0.min(p.x);
            b.1 = b.1.min(p.y);
            b.2 = b.2.max(p.x);
            b.3 = b.3.max(p.y);
        }
        b
    }

    #[test]
    fn a_negative_contour_is_also_expanded() {
        let mut outline = square(10.0);
        outline.reverse();
        let stroked = stroke_signed(&[outline], 2.0, 2.0, 1.0);
        assert_eq!(stroked.len(), 1);
        let b = bounds(&stroked[0]);
        assert!(b.0 <= -1.99 && b.2 >= 11.99, "{b:?}");
        assert!(b.1 <= -1.99 && b.3 >= 11.99, "{b:?}");
    }

    #[test]
    fn a_counter_shrinks_when_its_surrounding_ink_grows() {
        for reverse in [false, true] {
            let mut outer = square(30.0);
            let mut hole: Vec<_> = square(10.0)
                .into_iter()
                .map(|p| Point::new(p.x + 10.0, p.y + 10.0))
                .collect();
            hole.reverse();
            if reverse {
                outer.reverse();
                hole.reverse();
            }
            let stroked = stroke_font_outline(&[outer, hole], 2.0, 2.0, 1.0);
            let mask = crate::raster::rasterize(&stroked, 0);
            assert_eq!(
                mask.pixel(11, 15),
                255,
                "the border enlarged a letter counter"
            );
            assert_eq!(mask.pixel(15, 15), 0, "the counter was filled entirely");
        }
    }

    #[test]
    fn disjoint_opposite_winding_components_both_grow() {
        let outer = square(30.0);
        let mut other: Vec<_> = square(10.0)
            .into_iter()
            .map(|p| Point::new(p.x + 40.0, p.y))
            .collect();
        other.reverse();
        let stroked = stroke_signed(&[outer, other], 2.0, 2.0, 1.0);
        let mask = crate::raster::rasterize(&stroked, 0);
        assert_eq!(mask.pixel(38, 5), 255);
        assert_eq!(mask.pixel(51, 5), 255);
    }

    #[test]
    fn elliptic_stroke_expands_x_and_y_by_their_own_radii() {
        let stroked = stroke_signed(&[square(10.0)], 1.0, 3.0, 1.0);
        let b = bounds(&stroked[0]);
        assert!(b.0 <= -0.99 && b.2 >= 10.99, "{b:?}");
        assert!(b.1 <= -2.99 && b.3 >= 12.99, "{b:?}");
    }

    #[test]
    fn zero_border_is_the_identity() {
        let outline = vec![square(4.0)];
        assert_eq!(stroke_signed(&outline, 0.0, 0.0, 1.0), outline);
    }

    #[test]
    fn perspective_matrix_keeps_the_center_fixed_and_shrinks_with_depth() {
        let t = Transform {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_y: 0.0,
            x: 100.0,
            y: 100.0,
            center_x: 100.0,
            center_y: 100.0,
            ascender: 0.0,
            frx: 0.0,
            fry: 30.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            distance: 20000.0,
        };
        let mapped = t.transform_points(&[Point::new(0.0, 0.0), Point::new(10.0, 0.0)]);
        assert!((mapped[0].x - 100.0).abs() < 0.01);
        assert!((mapped[0].y - 100.0).abs() < 0.01);
        // A positive \fry pushes the right edge away from the camera, so it shrinks.
        assert!(mapped[1].x < 110.0, "{mapped:?}");
    }

    #[test]
    fn perspective_matrix_scales_homogeneous_row_too() {
        let mut t = Transform {
            scale_x: 2.0,
            scale_y: 1.5,
            offset_y: 10.0,
            x: 100.0,
            y: 100.0,
            center_x: 100.0,
            center_y: 100.0,
            ascender: 0.0,
            frx: 25.0,
            fry: 30.0,
            frz: 0.0,
            fax: 0.0,
            fay: 0.0,
            distance: 500.0,
        };
        // Transforming (10, 20) with scale_x=2, scale_y=1.5, offset_y=10 must match transforming
        // the already-scaled/offset point (20, 40) with unit scale and zero offset.
        let p_scaled = t.transform_points(&[Point::new(10.0, 20.0)])[0];
        t.scale_x = 1.0;
        t.scale_y = 1.0;
        t.offset_y = 0.0;
        let p_unit = t.transform_points(&[Point::new(20.0, 40.0)])[0];
        assert!(
            (p_scaled.x - p_unit.x).abs() < 1e-6,
            "{p_scaled:?} vs {p_unit:?}"
        );
        assert!(
            (p_scaled.y - p_unit.y).abs() < 1e-6,
            "{p_scaled:?} vs {p_unit:?}"
        );
    }
}
