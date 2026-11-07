//! Parser for ASS vector drawings (`\p`).
//!
//! The tokenizer and the B-spline conversion follow libass's `ass_drawing.c`: commands are
//! `m`, `n`, `l`, `b`, `s`, `p` and `c`; coordinates are in script pixels and y grows downwards,
//! so the resulting outline is already in screen orientation. The scale of `\p` and `\pbo` is
//! applied later, when the drawing is laid out and rasterized.

use rpv_text::outline::{Contour, Outline, Point, Segment};

/// One parsed drawing, in script pixels.
#[derive(Clone, Debug, Default)]
pub struct Drawing {
    pub outline: Outline,
    /// Control-point box: `x0, y0, x1, y1`.
    pub bbox: (f64, f64, f64, f64),
    /// Width in drawing units, which is the glyph advance.
    pub advance: f64,
    /// Height in drawing units (`y1 - y0`), like libass's `val->asc`.
    pub height: f64,
}

impl Drawing {
    pub fn is_empty(&self) -> bool {
        self.outline.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Move,
    MoveNoClose,
    Line,
    Cubic,
    BSpline,
    ExtendSpline,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    kind: Kind,
    point: Point,
}

/// Parses a drawing string. Returns `None` when the tokenizer rejects it, matching libass's
/// "all drawings whose first known command is not m are rejected" rule.
pub fn parse_drawing(text: &str) -> Option<Drawing> {
    let tokens = tokenize(text)?;
    let mut outline = Outline::default();
    let mut bbox: Option<(f64, f64, f64, f64)> = None;
    let mut update = |p: Point| {
        bbox = Some(match bbox {
            None => (p.x, p.y, p.x, p.y),
            Some((x0, y0, x1, y1)) => (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y)),
        });
    };
    let mut pen = Point::new(0.0, 0.0);
    let mut started = false;
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        match token.kind {
            Kind::Move => {
                pen = token.point;
                update(pen);
                if started {
                    started = false;
                }
                index += 1;
            }
            Kind::MoveNoClose => {
                pen = token.point;
                update(pen);
                index += 1;
            }
            Kind::Line => {
                update(token.point);
                if !started {
                    outline.contours.push(Contour {
                        start: pen,
                        segments: Vec::new(),
                    });
                    started = true;
                }
                if let Some(contour) = outline.contours.last_mut() {
                    contour.segments.push(Segment::Line { to: token.point });
                }
                pen = token.point;
                index += 1;
            }
            Kind::Cubic => {
                if index + 2 >= tokens.len() {
                    break;
                }
                let c1 = tokens[index].point;
                let c2 = tokens[index + 1].point;
                let end = tokens[index + 2].point;
                for point in [c1, c2, end] {
                    update(point);
                }
                if !started {
                    outline.contours.push(Contour {
                        start: pen,
                        segments: Vec::new(),
                    });
                    started = true;
                }
                if let Some(contour) = outline.contours.last_mut() {
                    contour.segments.push(Segment::Cubic {
                        control1: c1,
                        control2: c2,
                        to: end,
                    });
                }
                pen = end;
                index += 3;
            }
            Kind::BSpline => {
                if index + 2 >= tokens.len() {
                    break;
                }
                let p0 = pen;
                let p1 = tokens[index].point;
                let p2 = tokens[index + 1].point;
                let p3 = tokens[index + 2].point;
                add_spline(&mut outline, &mut started, p0, p1, p2, p3, &mut update);
                pen = p3;
                index += 3;
            }
            Kind::ExtendSpline => {
                if index < 3 {
                    index += 1;
                    continue;
                }
                let p0 = tokens[index - 3].point;
                let p1 = tokens[index - 2].point;
                let p2 = tokens[index - 1].point;
                let p3 = tokens[index].point;
                add_spline(&mut outline, &mut started, p0, p1, p2, p3, &mut update);
                pen = p3;
                index += 1;
            }
        }
    }
    let (x0, y0, x1, y1) = bbox?;
    Some(Drawing {
        outline,
        bbox: (x0, y0, x1, y1),
        advance: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    })
}

fn add_spline(
    outline: &mut Outline,
    started: &mut bool,
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    update: &mut impl FnMut(Point),
) {
    for point in [p0, p1, p2, p3] {
        update(point);
    }
    let x01 = (p1.x - p0.x) / 3.0;
    let y01 = (p1.y - p0.y) / 3.0;
    let x12 = (p2.x - p1.x) / 3.0;
    let y12 = (p2.y - p1.y) / 3.0;
    let x23 = (p3.x - p2.x) / 3.0;
    let y23 = (p3.y - p2.y) / 3.0;

    // The B-spline becomes a cubic between the two middle points; the outer points only shape
    // the handles (libass `drawing_add_curve` with `spline = true`).
    let start = Point::new(p1.x + (x12 - x01) / 2.0, p1.y + (y12 - y01) / 2.0);
    let end = Point::new(p2.x + (x23 - x12) / 2.0, p2.y + (y23 - y12) / 2.0);
    let control1 = Point::new(p1.x + x12, p1.y + y12);
    let control2 = Point::new(p2.x - x12, p2.y - y12);

    if !*started {
        outline.contours.push(Contour {
            start,
            segments: Vec::new(),
        });
        *started = true;
    }
    if let Some(contour) = outline.contours.last_mut() {
        contour.segments.push(Segment::Cubic {
            control1,
            control2,
            to: end,
        });
    }
}

fn tokenize(text: &str) -> Option<Vec<Token>> {
    let bytes = text.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let mut index = 0usize;
    let mut saw_move = false;
    let mut spline_start: Option<usize> = None;
    while index < bytes.len() {
        let command = bytes[index] as char;
        index += 1;
        match command {
            'm' => {
                saw_move = true;
                if tokens.is_empty() {
                    let mut at = index;
                    let Some(point) = parse_point(bytes, &mut at) else {
                        continue;
                    };
                    index = at;
                    tokens.push(Token {
                        kind: Kind::Move,
                        point,
                    });
                }
                let mut at = index;
                while let Some(point) = parse_point(bytes, &mut at) {
                    tokens.push(Token {
                        kind: Kind::Move,
                        point,
                    });
                }
                index = at;
            }
            'n' => {
                if tokens.is_empty() {
                    let mut at = index;
                    let Some(point) = parse_point(bytes, &mut at) else {
                        continue;
                    };
                    if !saw_move {
                        return None;
                    }
                    index = at;
                    tokens.push(Token {
                        kind: Kind::MoveNoClose,
                        point,
                    });
                }
                let mut at = index;
                while let Some(point) = parse_point(bytes, &mut at) {
                    tokens.push(Token {
                        kind: Kind::MoveNoClose,
                        point,
                    });
                }
                index = at;
            }
            'l' => {
                if tokens.is_empty() {
                    continue;
                }
                let mut at = index;
                while let Some(point) = parse_point(bytes, &mut at) {
                    tokens.push(Token {
                        kind: Kind::Line,
                        point,
                    });
                }
                index = at;
            }
            'b' => {
                if tokens.is_empty() {
                    continue;
                }
                let mut at = index;
                while let (Some(p1), Some(p2), Some(p3)) = (
                    parse_point(bytes, &mut at),
                    parse_point(bytes, &mut at),
                    parse_point(bytes, &mut at),
                ) {
                    for point in [p1, p2, p3] {
                        tokens.push(Token {
                            kind: Kind::Cubic,
                            point,
                        });
                    }
                }
                index = at;
            }
            's' => {
                if tokens.is_empty() {
                    continue;
                }
                spline_start = Some(tokens.len());
                let mut at = index;
                let points = [
                    parse_point(bytes, &mut at),
                    parse_point(bytes, &mut at),
                    parse_point(bytes, &mut at),
                ];
                let [Some(p1), Some(p2), Some(p3)] = points else {
                    spline_start = None;
                    index = at;
                    continue;
                };
                for point in [p1, p2, p3] {
                    tokens.push(Token {
                        kind: Kind::BSpline,
                        point,
                    });
                }
                let mut next = at;
                while let Some(point) = parse_point(bytes, &mut next) {
                    tokens.push(Token {
                        kind: Kind::ExtendSpline,
                        point,
                    });
                }
                index = next;
            }
            'p' => {
                if tokens.len() < 3 {
                    continue;
                }
                let mut at = index;
                while let Some(point) = parse_point(bytes, &mut at) {
                    tokens.push(Token {
                        kind: Kind::ExtendSpline,
                        point,
                    });
                }
                index = at;
            }
            'c' => {
                let Some(start) = spline_start else {
                    continue;
                };
                if start + 2 >= tokens.len() {
                    spline_start = None;
                    continue;
                }
                for offset in 0..3 {
                    let point = tokens[start + offset].point;
                    tokens.push(Token {
                        kind: Kind::ExtendSpline,
                        point,
                    });
                }
                spline_start = Some(start + 3);
            }
            _ => {}
        }
        if tokens.len() > 10_000 {
            return None;
        }
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

fn parse_point(bytes: &[u8], index: &mut usize) -> Option<Point> {
    let x = parse_number(bytes, index)?;
    let y = parse_number(bytes, index)?;
    Some(Point::new(x, y))
}

fn parse_number(bytes: &[u8], index: &mut usize) -> Option<f64> {
    while *index < bytes.len() && (bytes[*index] as char).is_whitespace() {
        *index += 1;
    }
    let start = *index;
    let mut at = *index;
    if at < bytes.len() && (bytes[at] == b'-' || bytes[at] == b'+') {
        at += 1;
    }
    let mut digits = 0;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
        digits += 1;
    }
    if at < bytes.len() && bytes[at] == b'.' {
        at += 1;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        *index = at.max(start);
        return None;
    }
    if at < bytes.len() && (bytes[at] == b'e' || bytes[at] == b'E') {
        let mut exponent = at + 1;
        if exponent < bytes.len() && (bytes[exponent] == b'-' || bytes[exponent] == b'+') {
            exponent += 1;
        }
        let mut exponent_digits = 0;
        while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            exponent += 1;
            exponent_digits += 1;
        }
        if exponent_digits > 0 {
            at = exponent;
        }
    }
    let text = std::str::from_utf8(&bytes[start..at]).ok()?;
    *index = at;
    text.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rectangle_has_the_expected_box_and_advance() {
        let drawing = parse_drawing("m 0 0 l 100 0 100 50 0 50").unwrap();
        assert_eq!(drawing.bbox, (0.0, 0.0, 100.0, 50.0));
        assert_eq!(drawing.advance, 100.0);
        assert_eq!(drawing.height, 50.0);
        assert_eq!(drawing.outline.contours.len(), 1);
        assert_eq!(drawing.outline.contours[0].segments.len(), 3);
    }

    #[test]
    fn a_second_move_starts_a_new_contour_and_n_does_not() {
        let drawing =
            parse_drawing("m 0 0 l 10 0 10 10 0 10 m 20 20 l 30 20 30 30 n 40 40 l 50 50").unwrap();
        // `n` does not close the contour, so the following line continues the previous one
        // (VSFilter-compatible: the move itself is lost, as in libass's token conversion).
        assert_eq!(drawing.outline.contours.len(), 2);
        assert_eq!(drawing.outline.contours[1].start, Point::new(20.0, 20.0));
        assert_eq!(
            drawing.outline.contours[1].segments.last().unwrap().end(),
            Point::new(50.0, 50.0)
        );
    }

    #[test]
    fn cubic_beziers_keep_their_control_points() {
        let drawing = parse_drawing("m 0 0 b 10 0 20 10 20 20").unwrap();
        let contour = &drawing.outline.contours[0];
        assert_eq!(contour.segments.len(), 1);
        match contour.segments[0] {
            Segment::Cubic {
                control1,
                control2,
                to,
            } => {
                assert_eq!(control1, Point::new(10.0, 0.0));
                assert_eq!(control2, Point::new(20.0, 10.0));
                assert_eq!(to, Point::new(20.0, 20.0));
            }
            other => panic!("expected a cubic, got {other:?}"),
        }
    }

    #[test]
    fn a_b_spline_and_c_produce_a_closed_curve() {
        let drawing = parse_drawing("m 0 0 s 10 0 20 10 20 20 0 20 c").unwrap();
        assert!(drawing.outline.contours[0].segments.len() >= 3);
        assert!(drawing.advance > 10.0);
    }

    #[test]
    fn a_drawing_that_does_not_start_with_m_is_rejected() {
        assert!(parse_drawing("l 10 10 20 20").is_none());
        assert!(parse_drawing("").is_none());
        assert!(parse_drawing("n 1 2 l 3 4").is_none());
    }

    #[test]
    fn negative_and_decimal_coordinates_are_accepted() {
        let drawing = parse_drawing("m -1.5 .5 l 2.25 -3.75").unwrap();
        assert_eq!(drawing.bbox.0, -1.5);
        assert_eq!(drawing.bbox.1, -3.75);
    }
}
