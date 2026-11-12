//! Interface drawing: shapes, text and icons packed into the OSD word list.
//!
//! The OSD buffer is `[atlas width, item count, items..., atlas]`, eight words per item:
//! `x, y, w, h, word 4, word 5, color, word 7`. The low byte of word 7 is the item kind
//! (see `osd.wgsl`): 0 subtitle glyph, 1 solid quad, 2 shape, 3 interface glyph or icon. Glyph
//! kinds read their coverage from the atlas at `(word 4, word 5)`.

use rpv_text::Font;
use std::path::Path;

/// Newsreader, the interface typeface (SIL Open Font License, `assets/fonts/OFL.txt`).
pub const NEWSREADER: &[u8] = include_bytes!("../../assets/fonts/Newsreader-VF.ttf");
pub const NEWSREADER_ITALIC: &[u8] = include_bytes!("../../assets/fonts/Newsreader-Italic-VF.ttf");

const ATLAS_WIDTH: u32 = 1024;
const ATLAS_ROWS: u32 = 4096;

const KIND_SHAPE: u32 = 2;
const KIND_GLYPH: u32 = 3;

/// Straight-alpha color in the OSD packing: red in the low byte, alpha in the high byte.
pub const fn rgba(r: u8, g: u8, b: u8, alpha: f32) -> u32 {
    let a = (alpha * 255.0 + 0.5) as u32;
    (a << 24) | ((b as u32) << 16) | ((g as u32) << 8) | r as u32
}
pub const fn white(alpha: f32) -> u32 {
    rgba(255, 255, 255, alpha)
}
pub const fn black(alpha: f32) -> u32 {
    rgba(0, 0, 0, alpha)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GradientDir {
    /// `color_a` at the top edge, `color_b` at the bottom edge.
    #[default]
    Vertical,
    /// `color_a` at the left edge, `color_b` at the right edge.
    Horizontal,
}

/// A rounded rectangle filled with a two-stop gradient, drawn from its signed distance with a
/// one-pixel antialiased edge. A circle is a square with `radius = h / 2`.
///
/// `mask` is a second alpha ramp across the gradient (left to right for a vertical gradient,
/// top to bottom for a horizontal one) that multiplies the fill. A corner vignette is a grid of
/// these cells: the vertical gradient times the horizontal mask of the mockup's CSS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub rect: Rect,
    pub radius: f32,
    pub color_a: u32,
    pub color_b: u32,
    pub gradient_dir: GradientDir,
    pub mask: [u8; 2],
}

impl Shape {
    pub fn solid(rect: Rect, radius: f32, color: u32) -> Self {
        Self {
            rect,
            radius,
            color_a: color,
            color_b: color,
            gradient_dir: GradientDir::Vertical,
            mask: [255, 255],
        }
    }
    pub fn circle(center_x: i32, center_y: i32, diameter: u32, color: u32) -> Self {
        let r = (diameter / 2) as i32;
        Self::solid(
            Rect {
                x: center_x - r,
                y: center_y - r,
                w: diameter,
                h: diameter,
            },
            diameter as f32 / 2.0,
            color,
        )
    }
    fn words(&self) -> [u32; 8] {
        let radius = (self.radius.max(0.0) * 16.0).round().min(65535.0) as u32;
        let horizontal = u32::from(self.gradient_dir == GradientDir::Horizontal);
        [
            self.rect.x as u32,
            self.rect.y as u32,
            self.rect.w,
            self.rect.h,
            self.color_b,
            radius | (horizontal << 16),
            self.color_a,
            KIND_SHAPE | (u32::from(self.mask[0]) << 8) | (u32::from(self.mask[1]) << 16),
        ]
    }
}

/// Coverage of a rounded rectangle `size` wide at `local` (relative to its top-left corner),
/// the CPU twin of `rounded` in `osd.wgsl`.
pub fn rounded_coverage(local: (f32, f32), size: (f32, f32), radius: f32) -> f32 {
    let r = radius.min(size.0.min(size.1) * 0.5);
    let dx = (local.0 - size.0 * 0.5).abs() - (size.0 * 0.5 - r);
    let dy = (local.1 - size.1 * 0.5).abs() - (size.1 * 0.5 - r);
    let outside = dx.max(0.0).hypot(dy.max(0.0));
    let distance = outside + dx.max(dy).min(0.0) - r;
    (0.5 - distance).clamp(0.0, 1.0)
}

/// How a run of interface text is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub weight: f32,
    pub italic: bool,
    /// Optical size; `None` follows the text size, like CSS `font-optical-sizing: auto`.
    pub opsz: Option<f32>,
    pub color: u32,
}

impl TextStyle {
    pub const fn new(size: f32, weight: f32, color: u32) -> Self {
        Self {
            size,
            weight,
            italic: false,
            opsz: None,
            color,
        }
    }
    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }
    pub const fn opsz(mut self, opsz: f32) -> Self {
        self.opsz = Some(opsz);
        self
    }
    fn key(&self) -> (bool, u32, u32) {
        let opsz = self.opsz.unwrap_or(self.size).clamp(6.0, 72.0);
        (self.italic, self.weight.to_bits(), opsz.to_bits())
    }
}

/// The interface typeface, with one rasterizer per variable instance in use.
///
/// Every instance sets lining, tabular figures (`lnum`, `tnum`), like the mockup's
/// `font-variant-numeric`, so a running clock does not shift.
pub struct Fonts {
    roman: Vec<u8>,
    italic: Vec<u8>,
    faces: Vec<((bool, u32, u32), Font)>,
}

impl Fonts {
    /// Uses `override_font` (the `--text-font` option) for every style when it can be read;
    /// otherwise the bundled Newsreader.
    pub fn new(override_font: Option<&Path>) -> Self {
        if let Some(path) = override_font {
            match std::fs::read(path) {
                Ok(data) => {
                    return Self {
                        roman: data.clone(),
                        italic: data,
                        faces: Vec::new(),
                    };
                }
                Err(e) => eprintln!("rpv: interface: {}: {e}", path.display()),
            }
        }
        Self {
            roman: NEWSREADER.to_vec(),
            italic: NEWSREADER_ITALIC.to_vec(),
            faces: Vec::new(),
        }
    }
    fn face(&mut self, style: &TextStyle) -> Result<usize, String> {
        let key = style.key();
        if let Some(index) = self.faces.iter().position(|(k, _)| *k == key) {
            return Ok(index);
        }
        let data = if style.italic {
            &self.italic
        } else {
            &self.roman
        };
        let mut font = Font::new(data.clone())?;
        font.set_variations(&[("wght", style.weight), ("opsz", f32::from_bits(key.2))]);
        font.set_features(&[(*b"lnum", 1), (*b"tnum", 1)]);
        self.faces.push((key, font));
        Ok(self.faces.len() - 1)
    }
    /// Advance width of `text`, in pixels.
    pub fn width(&mut self, style: &TextStyle, text: &str) -> Result<i32, String> {
        let face = self.face(style)?;
        Ok(self.faces[face].1.layout(text, style.size)?.width as i32)
    }
    /// Exact advance of `text` with `tracking` pixels added after every character, like CSS
    /// `letter-spacing`.
    pub fn advance(&mut self, style: &TextStyle, text: &str, tracking: f32) -> Result<f32, String> {
        let face = self.face(style)?;
        let advance = self.faces[face].1.layout(text, style.size)?.advance;
        Ok(advance + tracking * text.chars().count() as f32)
    }
}

enum Item {
    Shape(Shape),
    Glyph { source: Source, words: [u32; 8] },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Face(usize),
    Icons,
}

/// Draw list for one overlay, in painting order.
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    items: Vec<Item>,
    icons: Vec<u8>,
    shelf: (u32, u32, u32),
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            items: Vec::new(),
            icons: Vec::new(),
            shelf: (0, 0, 0),
        }
    }
    pub fn shape(&mut self, shape: Shape) {
        if shape.rect.w > 0 && shape.rect.h > 0 {
            self.items.push(Item::Shape(shape));
        }
    }
    /// Sets `text` with its pen at `x` and its baseline at `baseline`; returns the advance.
    pub fn text(
        &mut self,
        fonts: &mut Fonts,
        style: &TextStyle,
        text: &str,
        x: i32,
        baseline: i32,
    ) -> Result<i32, String> {
        let face = fonts.face(style)?;
        let layout = fonts.faces[face].1.layout(text, style.size)?;
        for q in layout.quads {
            self.items.push(Item::Glyph {
                source: Source::Face(face),
                words: [
                    (q.x + x) as u32,
                    (q.y + baseline) as u32,
                    q.width,
                    q.height,
                    q.atlas_x,
                    q.atlas_y,
                    style.color,
                    KIND_GLYPH,
                ],
            });
        }
        Ok(layout.width as i32)
    }
    /// Like [`Canvas::text`], with `tracking` pixels after each character (CSS `letter-spacing`).
    pub fn tracked_text(
        &mut self,
        fonts: &mut Fonts,
        style: &TextStyle,
        text: &str,
        x: f32,
        baseline: i32,
        tracking: f32,
    ) -> Result<f32, String> {
        if tracking == 0.0 {
            let face = fonts.face(style)?;
            let advance = fonts.faces[face].1.layout(text, style.size)?.advance;
            self.text(fonts, style, text, x.round() as i32, baseline)?;
            return Ok(advance);
        }
        // Each character where the shaped run puts it, kerning included, plus the tracking
        // before it: the advance of the text up to and with it, less its own advance.
        let face = fonts.face(style)?;
        let mut pen = x;
        for (n, (i, c)) in text.char_indices().enumerate() {
            let end = i + c.len_utf8();
            let font = &mut fonts.faces[face].1;
            let own = font.layout(&text[i..end], style.size)?.advance;
            let at = font.layout(&text[..end], style.size)?.advance - own;
            pen = x + at + tracking * n as f32;
            self.text(fonts, style, &text[i..end], pen.round() as i32, baseline)?;
            pen += own + tracking;
        }
        Ok(pen - x)
    }
    /// Strokes an icon path (see [`super::icons`]) into a `size` square at `(x, y)`.
    pub fn icon(
        &mut self,
        path: &str,
        x: i32,
        y: i32,
        size: u32,
        stroke: f32,
        color: u32,
    ) -> Result<(), String> {
        let mask = rpv_assrender::icon::rasterize(path, stroke, size);
        if mask.is_empty() {
            return Err("invalid icon".into());
        }
        let (mut sx, mut sy, mut row) = self.shelf;
        if sx + mask.w > ATLAS_WIDTH {
            (sx, sy, row) = (0, sy + row, 0);
        }
        if mask.w > ATLAS_WIDTH || sy + mask.h > ATLAS_ROWS {
            return Err("icon atlas full".into());
        }
        let rows = ((sy + mask.h) * ATLAS_WIDTH) as usize;
        if self.icons.len() < rows {
            self.icons.resize(rows, 0);
        }
        for r in 0..mask.h {
            let from = (r * mask.stride) as usize;
            let to = ((sy + r) * ATLAS_WIDTH + sx) as usize;
            self.icons[to..to + mask.w as usize]
                .copy_from_slice(&mask.data[from..from + mask.w as usize]);
        }
        self.items.push(Item::Glyph {
            source: Source::Icons,
            words: [
                x as u32, y as u32, mask.w, mask.h, sx, sy, color, KIND_GLYPH,
            ],
        });
        self.shelf = (sx + mask.w, sy, row.max(mask.h));
        Ok(())
    }
    /// The OSD words: items in painting order, then the glyph atlases stacked vertically.
    pub fn pack(&self, fonts: &Fonts) -> Result<Vec<u32>, String> {
        let mut sources: Vec<Source> = self
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Glyph { source, .. } => Some(*source),
                Item::Shape(_) => None,
            })
            .collect();
        sources.sort();
        sources.dedup();
        let height = |s: &Source| match s {
            Source::Face(f) => fonts.faces[*f].1.atlas.height,
            Source::Icons => self.icons.len() as u32 / ATLAS_WIDTH,
        };
        let mut offsets = Vec::with_capacity(sources.len());
        let mut rows = 0;
        for source in &sources {
            offsets.push((*source, rows));
            rows += height(source);
        }
        if rows > ATLAS_ROWS {
            return Err("interface atlas exceeds 4096 rows".into());
        }
        let mut words =
            Vec::with_capacity(2 + 8 * self.items.len() + (rows * ATLAS_WIDTH) as usize);
        words.extend([ATLAS_WIDTH, self.items.len() as u32]);
        for item in &self.items {
            match item {
                Item::Shape(shape) => words.extend(shape.words()),
                Item::Glyph { source, words: w } => {
                    let offset = offsets.iter().find(|(s, _)| s == source).unwrap().1;
                    let mut w = *w;
                    w[5] += offset;
                    words.extend(w);
                }
            }
        }
        for source in &sources {
            match source {
                Source::Face(f) => {
                    let atlas = &fonts.faces[*f].1.atlas;
                    debug_assert_eq!(atlas.width, ATLAS_WIDTH);
                    words.extend(atlas.alpha.iter().map(|&a| u32::from(a)));
                }
                Source::Icons => words.extend(self.icons.iter().map(|&a| u32::from(a))),
            }
        }
        Ok(words)
    }
}

/// Paints `items`, in order, into the OSD words.
pub fn paint(
    width: u32,
    height: u32,
    items: &[super::layout::DrawItem],
    fonts: &mut Fonts,
) -> Result<Vec<u32>, String> {
    use super::layout::DrawItem;
    let mut canvas = Canvas::new(width, height);
    for item in items {
        match item {
            DrawItem::Shape(shape) => canvas.shape(*shape),
            DrawItem::Text {
                style,
                text,
                x,
                baseline,
                tracking,
            } => {
                canvas.tracked_text(fonts, style, text, *x, *baseline, *tracking)?;
            }
            DrawItem::Icon {
                path,
                x,
                y,
                size,
                stroke,
                color,
            } => canvas.icon(path, *x, *y, *size, *stroke, *color)?,
        }
    }
    canvas.pack(fonts)
}

/// One OSD word list drawing `above` over `below`: items in order, atlases stacked.
pub fn merge(below: &[u32], above: &[u32]) -> Result<Vec<u32>, String> {
    let parts = |w: &[u32]| -> Result<(usize, usize), String> {
        if w.len() < 2 || w[0] != ATLAS_WIDTH {
            return Err("OSD words of another atlas width".into());
        }
        let end = 2 + 8 * w[1] as usize;
        if end > w.len() || !(w.len() - end).is_multiple_of(ATLAS_WIDTH as usize) {
            return Err("malformed OSD words".into());
        }
        Ok((w[1] as usize, end))
    };
    let (count_below, items_below) = parts(below)?;
    let (count_above, items_above) = parts(above)?;
    let rows_below = ((below.len() - items_below) / ATLAS_WIDTH as usize) as u32;
    if rows_below as usize + (above.len() - items_above) / ATLAS_WIDTH as usize
        > ATLAS_ROWS as usize
    {
        return Err("interface atlas exceeds 4096 rows".into());
    }
    let mut words = Vec::with_capacity(below.len() + above.len());
    words.extend([ATLAS_WIDTH, (count_below + count_above) as u32]);
    words.extend_from_slice(&below[2..items_below]);
    for item in above[2..items_above].as_chunks::<8>().0 {
        let mut item = *item;
        // Glyph kinds read the atlas at word 5; shapes keep their radius there.
        if matches!(item[7] & 255, 0 | 3) {
            item[5] += rows_below;
        }
        words.extend(item);
    }
    words.extend_from_slice(&below[items_below..]);
    words.extend_from_slice(&above[items_above..]);
    Ok(words)
}

/// Fills `rect` with black whose alpha follows `along` (stops `(position, alpha)` from the top
/// edge, or from the left edge for a horizontal gradient) times the `across` ramp, one cell
/// per pair of stops. This is a CSS linear gradient under a linear-gradient mask.
pub fn vignette(
    canvas: &mut Canvas,
    rect: Rect,
    gradient_dir: GradientDir,
    along: &[(f32, f32)],
    across: &[(f32, f32)],
) {
    let (length, breadth) = match gradient_dir {
        GradientDir::Vertical => (rect.h, rect.w),
        GradientDir::Horizontal => (rect.w, rect.h),
    };
    let at = |stops: &[(f32, f32)], i: usize, extent: u32| {
        (stops[i].0.clamp(0.0, 1.0) * extent as f32).round() as i32
    };
    for i in 0..along.len().saturating_sub(1) {
        let (a0, a1) = (at(along, i, length), at(along, i + 1, length));
        for j in 0..across.len().saturating_sub(1) {
            let (b0, b1) = (at(across, j, breadth), at(across, j + 1, breadth));
            if a1 <= a0 || b1 <= b0 {
                continue;
            }
            let cell = match gradient_dir {
                GradientDir::Vertical => Rect {
                    x: rect.x + b0,
                    y: rect.y + a0,
                    w: (b1 - b0) as u32,
                    h: (a1 - a0) as u32,
                },
                GradientDir::Horizontal => Rect {
                    x: rect.x + a0,
                    y: rect.y + b0,
                    w: (a1 - a0) as u32,
                    h: (b1 - b0) as u32,
                },
            };
            let byte = |alpha: f32| (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            canvas.shape(Shape {
                rect: cell,
                radius: 0.0,
                color_a: black(along[i].1),
                color_b: black(along[i + 1].1),
                gradient_dir,
                mask: [byte(across[j].1), byte(across[j + 1].1)],
            });
        }
    }
}

/// Stops given from the far edge (CSS `0deg` or `270deg`), as stops from the near edge.
pub fn reversed(stops: &[(f32, f32)]) -> Vec<(f32, f32)> {
    stops.iter().rev().map(|&(p, a)| (1.0 - p, a)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rectangle_coverage_is_full_inside_empty_outside_and_half_on_the_edge() {
        let size = (100.0, 40.0);
        assert_eq!(rounded_coverage((50.5, 20.5), size, 12.0), 1.0);
        assert_eq!(
            rounded_coverage((0.5, 20.5), size, 12.0),
            1.0,
            "straight left edge"
        );
        assert_eq!(rounded_coverage((-0.5, 20.5), size, 12.0), 0.0);
        assert_eq!(
            rounded_coverage((50.0, 0.0), size, 12.0),
            0.5,
            "on the top edge"
        );
        // The corner pixel of a square rectangle is solid; a rounded one cuts it away.
        assert_eq!(rounded_coverage((0.5, 0.5), size, 0.0), 1.0);
        assert_eq!(rounded_coverage((0.5, 0.5), size, 12.0), 0.0);
        // On the arc, 45 degrees from the corner center: about half covered.
        let d = 12.0 - 12.0 / 2f32.sqrt();
        assert!((rounded_coverage((d, d), size, 12.0) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn a_square_with_half_side_radius_is_a_circle() {
        let size = (30.0, 30.0);
        for angle in [0.0f32, 0.4, 1.1, 2.0, 3.0, 4.5] {
            let (s, c) = angle.sin_cos();
            let on = (15.0 + 15.0 * c, 15.0 + 15.0 * s);
            assert!(
                (rounded_coverage(on, size, 15.0) - 0.5).abs() < 1e-3,
                "{angle}"
            );
            let inside = (15.0 + 13.0 * c, 15.0 + 13.0 * s);
            assert_eq!(rounded_coverage(inside, size, 15.0), 1.0);
            let outside = (15.0 + 17.0 * c, 15.0 + 17.0 * s);
            assert_eq!(rounded_coverage(outside, size, 15.0), 0.0);
        }
        // A radius larger than half the side is clamped to a circle.
        assert_eq!(
            rounded_coverage((15.0, 0.0), size, 99.0),
            rounded_coverage((15.0, 0.0), size, 15.0)
        );
    }

    #[test]
    fn shape_words_carry_radius_gradient_and_mask() {
        let shape = Shape {
            rect: Rect {
                x: -4,
                y: 10,
                w: 30,
                h: 30,
            },
            radius: 15.0,
            color_a: black(0.72),
            color_b: white(0.0),
            gradient_dir: GradientDir::Horizontal,
            mask: [255, 64],
        };
        let w = shape.words();
        assert_eq!(w[0] as i32, -4);
        assert_eq!(w[5] & 0xffff, 240);
        assert_eq!(w[5] >> 16, 1);
        assert_eq!(w[7] & 255, 2);
        assert_eq!((w[7] >> 8) & 255, 255);
        assert_eq!((w[7] >> 16) & 255, 64);
        assert_eq!((w[6] >> 24, w[4] >> 24), (184, 0));
    }

    #[test]
    fn vignette_splits_into_one_cell_per_pair_of_stops() {
        let mut canvas = Canvas::new(2560, 1440);
        let rect = Rect {
            x: 0,
            y: 0,
            w: 1200,
            h: 420,
        };
        vignette(
            &mut canvas,
            rect,
            GradientDir::Vertical,
            &[(0.0, 0.72), (0.45, 0.38), (1.0, 0.0)],
            &[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)],
        );
        let cells: Vec<Shape> = canvas
            .items
            .iter()
            .map(|i| match i {
                Item::Shape(s) => *s,
                Item::Glyph { .. } => unreachable!(),
            })
            .collect();
        assert_eq!(cells.len(), 4);
        assert_eq!(
            cells.iter().map(|s| s.rect.w * s.rect.h).sum::<u32>(),
            1200 * 420
        );
        assert_eq!((cells[0].rect.w, cells[0].rect.h), (480, 189));
        assert_eq!(cells[3].mask, [191, 0]);
        assert_eq!(cells[3].color_b >> 24, 0);
        assert_eq!(
            reversed(&[(0.0, 0.74), (0.45, 0.4), (1.0, 0.0)])[1],
            (0.55, 0.4)
        );
    }

    #[test]
    fn bundled_newsreader_loads_with_weight_optical_size_and_italic() {
        for data in [NEWSREADER, NEWSREADER_ITALIC] {
            let font = Font::new(data.to_vec()).unwrap();
            let axes = font.axes();
            assert!(
                axes.iter()
                    .any(|(t, min, _, max)| t == "wght" && *min <= 360.0 && *max >= 500.0),
                "{axes:?}"
            );
            assert!(
                axes.iter()
                    .any(|(t, min, _, max)| t == "opsz" && *min <= 26.0 && *max >= 72.0),
                "{axes:?}"
            );
        }
        let mut fonts = Fonts::new(None);
        let roman = TextStyle::new(44.0, 400.0, white(1.0));
        let light = TextStyle::new(44.0, 360.0, white(1.0));
        let italic = roman.italic();
        let text = "Realidade";
        let (r, l, i) = (
            fonts.width(&roman, text).unwrap(),
            fonts.width(&light, text).unwrap(),
            fonts.width(&italic, text).unwrap(),
        );
        assert!(r > 150 && l > 150 && i > 150);
        assert_ne!(r, i, "the italic file is a different design");
        // Ink grows with weight.
        let ink = |fonts: &mut Fonts, style: &TextStyle| {
            let mut canvas = Canvas::new(800, 200);
            canvas.text(fonts, style, text, 10, 100).unwrap();
            let words = canvas.pack(fonts).unwrap();
            let start = 2 + 8 * words[1] as usize;
            words[start..].iter().map(|&a| u64::from(a)).sum::<u64>()
        };
        let heavy = TextStyle::new(44.0, 700.0, white(1.0));
        assert!(ink(&mut fonts, &heavy) > ink(&mut fonts, &light) * 5 / 4);
        // Tabular figures: every digit has the same advance.
        let clock = TextStyle::new(76.0, 380.0, white(1.0)).opsz(72.0);
        let widths: Vec<i32> = (0..10)
            .map(|d| fonts.width(&clock, &d.to_string().repeat(4)).unwrap())
            .collect();
        assert!(widths.iter().all(|&w| w == widths[0]), "{widths:?}");
        assert_eq!(
            fonts.width(&clock, "10:55").unwrap(),
            fonts.width(&clock, "23:17").unwrap()
        );
    }

    #[test]
    fn text_font_override_replaces_the_bundled_face() {
        let path = "/usr/share/fonts/msttcore/arial.ttf";
        if !Path::new(path).exists() {
            return;
        }
        let style = TextStyle::new(44.0, 400.0, white(1.0));
        let bundled = Fonts::new(None).width(&style, "Realidade").unwrap();
        let other = Fonts::new(Some(Path::new(path)))
            .width(&style, "Realidade")
            .unwrap();
        assert_ne!(bundled, other);
    }
}
