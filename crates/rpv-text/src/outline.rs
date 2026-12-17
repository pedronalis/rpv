//! Glyph outlines as curves, plus the flattening and transform helpers the rasterizer needs.
//!
//! Coordinates are in pixels at the requested size and follow the font's design space: y grows
//! upwards. Callers that work in screen space flip the outline with [`Outline::flip_y`].

/// A point in outline space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// One segment of a contour. Every field is absolute, so segments can be transformed and
/// flattened without walking the path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    Line {
        to: Point,
    },
    Quad {
        control: Point,
        to: Point,
    },
    Cubic {
        control1: Point,
        control2: Point,
        to: Point,
    },
}

impl Segment {
    pub fn end(&self) -> Point {
        match *self {
            Segment::Line { to } | Segment::Quad { to, .. } | Segment::Cubic { to, .. } => to,
        }
    }
}

/// One closed contour.
#[derive(Clone, Debug, PartialEq)]
pub struct Contour {
    pub start: Point,
    pub segments: Vec<Segment>,
}

/// All contours of a glyph or drawing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    pub contours: Vec<Contour>,
}

/// Axis-aligned box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x_min: f64,
    pub y_min: f64,
    pub x_max: f64,
    pub y_max: f64,
}

impl Bounds {
    pub fn width(&self) -> f64 {
        self.x_max - self.x_min
    }

    pub fn height(&self) -> f64 {
        self.y_max - self.y_min
    }
}

impl Outline {
    pub fn is_empty(&self) -> bool {
        self.contours.is_empty()
    }

    /// Box of the control points, which is FreeType's `cbox` and what libass stores as the glyph
    /// box. Curves can leave it, but its corners always contain the flattened path.
    pub fn control_bounds(&self) -> Option<Bounds> {
        let mut bounds: Option<Bounds> = None;
        let mut update = |p: Point| {
            bounds = Some(match bounds {
                None => Bounds {
                    x_min: p.x,
                    y_min: p.y,
                    x_max: p.x,
                    y_max: p.y,
                },
                Some(mut b) => {
                    b.x_min = b.x_min.min(p.x);
                    b.y_min = b.y_min.min(p.y);
                    b.x_max = b.x_max.max(p.x);
                    b.y_max = b.y_max.max(p.y);
                    b
                }
            });
        };
        for contour in &self.contours {
            update(contour.start);
            for segment in &contour.segments {
                match *segment {
                    Segment::Line { to } => update(to),
                    Segment::Quad { control, to } => {
                        update(control);
                        update(to);
                    }
                    Segment::Cubic {
                        control1,
                        control2,
                        to,
                    } => {
                        update(control1);
                        update(control2);
                        update(to);
                    }
                }
            }
        }
        bounds
    }

    /// Flips y, turning font coordinates into screen coordinates.
    pub fn flip_y(&self) -> Outline {
        let flip = |p: Point| Point::new(p.x, -p.y);
        Outline {
            contours: self
                .contours
                .iter()
                .map(|contour| Contour {
                    start: flip(contour.start),
                    segments: contour
                        .segments
                        .iter()
                        .map(|segment| match *segment {
                            Segment::Line { to } => Segment::Line { to: flip(to) },
                            Segment::Quad { control, to } => Segment::Quad {
                                control: flip(control),
                                to: flip(to),
                            },
                            Segment::Cubic {
                                control1,
                                control2,
                                to,
                            } => Segment::Cubic {
                                control1: flip(control1),
                                control2: flip(control2),
                                to: flip(to),
                            },
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// Applies a 3x3 homogeneous matrix, including the perspective divide, to every control
    /// point. This is what libass does before rasterizing (`ass_outline_transform_3d`), so the
    /// transformed curves are the same approximation even though a projective map does not
    /// preserve conics exactly.
    pub fn transform(&self, matrix: &[[f64; 3]; 3]) -> Outline {
        let map = |p: Point| {
            let v = [
                matrix[0][0] * p.x + matrix[0][1] * p.y + matrix[0][2],
                matrix[1][0] * p.x + matrix[1][1] * p.y + matrix[1][2],
                matrix[2][0] * p.x + matrix[2][1] * p.y + matrix[2][2],
            ];
            let w = 1.0 / v[2].max(0.1);
            Point::new(v[0] * w, v[1] * w)
        };
        Outline {
            contours: self
                .contours
                .iter()
                .map(|contour| Contour {
                    start: map(contour.start),
                    segments: contour
                        .segments
                        .iter()
                        .map(|segment| match *segment {
                            Segment::Line { to } => Segment::Line { to: map(to) },
                            Segment::Quad { control, to } => Segment::Quad {
                                control: map(control),
                                to: map(to),
                            },
                            Segment::Cubic {
                                control1,
                                control2,
                                to,
                            } => Segment::Cubic {
                                control1: map(control1),
                                control2: map(control2),
                                to: map(to),
                            },
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// Closed polylines with every curve flattened within `tolerance` pixels.
    ///
    /// A zero-length contour is dropped. The first point is not repeated at the end.
    pub fn flatten(&self, tolerance: f64) -> Vec<Vec<Point>> {
        let tolerance = tolerance.max(0.01);
        let mut result = Vec::with_capacity(self.contours.len());
        for contour in &self.contours {
            let mut points = Vec::with_capacity(contour.segments.len() + 4);
            let mut current = contour.start;
            points.push(current);
            for segment in &contour.segments {
                match *segment {
                    Segment::Line { to } => {
                        points.push(to);
                        current = to;
                    }
                    Segment::Quad { control, to } => {
                        flatten_quad(current, control, to, tolerance, 0, &mut points);
                        current = to;
                    }
                    Segment::Cubic {
                        control1,
                        control2,
                        to,
                    } => {
                        flatten_cubic(current, control1, control2, to, tolerance, 0, &mut points);
                        current = to;
                    }
                }
            }
            // Drop an explicit closing duplicate and degenerate contours.
            while points.len() > 1
                && (points[points.len() - 1].x - points[0].x).abs() < 1e-9
                && (points[points.len() - 1].y - points[0].y).abs() < 1e-9
            {
                points.pop();
            }
            if points.len() >= 3 {
                result.push(points);
            }
        }
        result
    }

    /// Applies `matrix` (with perspective divide) and flattens curves into closed polylines
    /// in a single pass without building an intermediate `Outline`.
    pub fn transform_and_flatten(&self, matrix: &[[f64; 3]; 3], tolerance: f64) -> Vec<Vec<Point>> {
        let map = |p: Point| {
            let v = [
                matrix[0][0] * p.x + matrix[0][1] * p.y + matrix[0][2],
                matrix[1][0] * p.x + matrix[1][1] * p.y + matrix[1][2],
                matrix[2][0] * p.x + matrix[2][1] * p.y + matrix[2][2],
            ];
            let w = 1.0 / v[2].max(0.1);
            Point::new(v[0] * w, v[1] * w)
        };
        let tolerance = tolerance.max(0.01);
        let mut result = Vec::with_capacity(self.contours.len());
        for contour in &self.contours {
            let mut points = Vec::with_capacity(contour.segments.len() + 4);
            let mut current = map(contour.start);
            points.push(current);
            for segment in &contour.segments {
                match *segment {
                    Segment::Line { to } => {
                        let to = map(to);
                        points.push(to);
                        current = to;
                    }
                    Segment::Quad { control, to } => {
                        let control = map(control);
                        let to = map(to);
                        flatten_quad(current, control, to, tolerance, 0, &mut points);
                        current = to;
                    }
                    Segment::Cubic {
                        control1,
                        control2,
                        to,
                    } => {
                        let control1 = map(control1);
                        let control2 = map(control2);
                        let to = map(to);
                        flatten_cubic(current, control1, control2, to, tolerance, 0, &mut points);
                        current = to;
                    }
                }
            }
            // Drop an explicit closing duplicate and degenerate contours.
            while points.len() > 1
                && (points[points.len() - 1].x - points[0].x).abs() < 1e-9
                && (points[points.len() - 1].y - points[0].y).abs() < 1e-9
            {
                points.pop();
            }
            if points.len() >= 3 {
                result.push(points);
            }
        }
        result
    }
}

fn distance_to_line(p: Point, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    if len < 1e-12 {
        return (p.x - a.x).hypot(p.y - a.y);
    }
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len
}

fn flatten_quad(p0: Point, c: Point, p1: Point, tolerance: f64, depth: u32, out: &mut Vec<Point>) {
    // Distance of the control point from the chord bounds the curve's deviation. The depth cap
    // keeps crafted or degenerate outlines from recursing without bound.
    if out.len() > 8192
        || depth >= 18
        || !p0.x.is_finite()
        || !p0.y.is_finite()
        || !p1.x.is_finite()
        || !p1.y.is_finite()
        || distance_to_line(c, p0, p1) <= tolerance
    {
        out.push(p1);
        return;
    }
    let p01 = midpoint(p0, c);
    let p12 = midpoint(c, p1);
    let mid = midpoint(p01, p12);
    flatten_quad(p0, p01, mid, tolerance, depth + 1, out);
    flatten_quad(mid, p12, p1, tolerance, depth + 1, out);
}

#[allow(clippy::too_many_arguments)]
fn flatten_cubic(
    p0: Point,
    c1: Point,
    c2: Point,
    p1: Point,
    tolerance: f64,
    depth: u32,
    out: &mut Vec<Point>,
) {
    let deviation = if p0.x.is_finite() && p0.y.is_finite() && p1.x.is_finite() && p1.y.is_finite()
    {
        distance_to_line(c1, p0, p1).max(distance_to_line(c2, p0, p1))
    } else {
        0.0
    };
    if out.len() > 8192 || depth >= 18 || deviation <= tolerance {
        out.push(p1);
        return;
    }
    let p01 = midpoint(p0, c1);
    let p12 = midpoint(c1, c2);
    let p23 = midpoint(c2, p1);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let mid = midpoint(p012, p123);
    flatten_cubic(p0, p01, p012, mid, tolerance, depth + 1, out);
    flatten_cubic(mid, p123, p23, p1, tolerance, depth + 1, out);
}

fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Outline {
        Outline {
            contours: vec![Contour {
                start: Point::new(0.0, 0.0),
                segments: vec![
                    Segment::Line {
                        to: Point::new(10.0, 0.0),
                    },
                    Segment::Line {
                        to: Point::new(10.0, 10.0),
                    },
                    Segment::Line {
                        to: Point::new(0.0, 10.0),
                    },
                ],
            }],
        }
    }

    #[test]
    fn control_bounds_include_off_curve_points() {
        let outline = Outline {
            contours: vec![Contour {
                start: Point::new(0.0, 0.0),
                segments: vec![Segment::Quad {
                    control: Point::new(5.0, 12.0),
                    to: Point::new(10.0, 0.0),
                }],
            }],
        };
        let bounds = outline.control_bounds().unwrap();
        assert_eq!(bounds.y_max, 12.0);
        assert_eq!(bounds.x_max, 10.0);
    }

    #[test]
    fn flatten_closes_on_the_start_without_repeating_it() {
        let polylines = square().flatten(0.1);
        assert_eq!(polylines.len(), 1);
        assert_eq!(polylines[0].len(), 4);
        assert_eq!(polylines[0][0], Point::new(0.0, 0.0));
        assert_ne!(polylines[0].last(), Some(&Point::new(0.0, 0.0)));
    }

    #[test]
    fn perspective_transform_divides_by_w() {
        let matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 2.0]];
        let transformed = square().transform(&matrix);
        let start = transformed.contours[0].start;
        assert!((start.x - 0.0).abs() < 1e-12);
        let first = transformed.contours[0].segments[0].end();
        assert!((first.x - 5.0).abs() < 1e-12);
    }

    #[test]
    fn flip_y_negates_every_point() {
        let flipped = square().flip_y();
        assert_eq!(flipped.contours[0].start, Point::new(0.0, -0.0));
        assert_eq!(
            flipped.contours[0].segments[1].end(),
            Point::new(10.0, -10.0)
        );
    }
}
