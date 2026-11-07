//! Unhinted shaping and font metrics for subtitle layout.
//!
//! `rpv-text`'s original `Font` owns an atlas and rasterizes while it shapes. Subtitle layout only
//! needs advances, glyph ids and outline boxes, and it needs them at the exact pixel size libass
//! uses. This module keeps that smaller contract: HarfRust shapes a run, skrifa reports outline
//! control boxes, and both work from the same unhinted design metrics.

use crate::outline::{Contour, Outline, Point, Segment};
use harfrust::{Direction, Feature, UnicodeBuffer};
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlinePen},
};
use std::sync::Arc;

type Result<T> = std::result::Result<T, String>;

/// One shaped glyph, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    pub glyph_id: u32,
    /// Byte cluster in the input string this glyph belongs to.
    pub cluster: u32,
    pub advance_x: f64,
    pub advance_y: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

/// Vertical metrics of a face at one pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    /// Distance from the baseline to the top of the em box, in pixels.
    pub ascender: f64,
    /// Distance from the baseline to the bottom of the em box, in pixels.
    pub descender: f64,
}

impl FontMetrics {
    pub fn height(&self) -> f64 {
        self.ascender + self.descender
    }
}

/// Axis-aligned box from the outline's control points, in pixels at a given size.
///
/// Y grows upwards, like the font's design space. Callers flip it when placing a baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphBounds {
    pub x_min: f64,
    pub y_min: f64,
    pub x_max: f64,
    pub y_max: f64,
}

/// A face loaded from memory. Instances are cheap to clone.
#[derive(Clone)]
pub struct FaceShaper {
    data: Arc<[u8]>,
    index: u32,
}

impl FaceShaper {
    pub fn new(data: Arc<[u8]>, index: u32) -> Result<Self> {
        FontRef::from_index(&data, index).map_err(|error| error.to_string())?;
        Ok(Self { data, index })
    }

    pub fn font_ref(&self) -> Result<FontRef<'_>> {
        FontRef::from_index(&self.data, self.index).map_err(|error| error.to_string())
    }

    /// libass's line metrics: the `hhea` ascender/descender FreeType exposes as `face->ascender`
    /// and `face->descender`, with the OS/2 win/typo pairs and the head box as fallbacks.
    ///
    /// `size` is the same pixel size libass gives FreeType, whose `REAL_DIM` request scales the
    /// em by the `hhea` ascender-minus-descender span.
    pub fn metrics(&self, size: f64) -> Result<FontMetrics> {
        if !size.is_finite() || size <= 0.0 || size > 16384.0 {
            return Err("font size out of range".into());
        }
        let font = self.font_ref()?;
        let (asc, desc) = raw_vertical_metrics(&font);
        if asc <= 0 && desc <= 0 {
            return Ok(FontMetrics {
                ascender: size,
                descender: 0.0,
            });
        }
        let span = f64::from(verticals_span(&font).max(1));
        Ok(FontMetrics {
            ascender: size * f64::from(asc) / span,
            descender: size * f64::from(-desc).max(0.0) / span,
        })
    }

    /// Shapes one directional run. `size` is in pixels and the output is already scaled to it.
    ///
    /// Ligatures are disabled when `spacing` is non-zero, as libass does, so `\fsp` cannot change
    /// the number of glyphs behind the caller's back.
    pub fn shape(
        &self,
        text: &str,
        size: f64,
        rtl: bool,
        spacing: bool,
    ) -> Result<Vec<ShapedGlyph>> {
        if text.is_empty() {
            return Ok(vec![]);
        }
        if !size.is_finite() || size <= 0.0 || size > 16384.0 {
            return Err("font size out of range".into());
        }
        // HarfRust and skrifa pin different `read-fonts` releases, so each side parses the same
        // bytes with its own `FontRef`.
        let face = harfrust::FontRef::from_index(&self.data, self.index)
            .map_err(|error| error.to_string())?;
        let data = harfrust::ShaperData::new(&face);
        let shaper = data.shaper(&face).build();
        // libass gets horizontal advances from FreeType's hinted metrics cache, which for fonts
        // whose hinting programs scale against the OS/2 win pair ends up using that span rather
        // than the `hhea` span used for the outlines. Most fonts have both spans equal; for the
        // exceptions this is what keeps the pen positions on libass's grid.
        let em = self.advance_em_size(size)?;
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        buffer.set_direction(if rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        });
        let mut features = [
            Feature::new(harfrust::Tag::new(b"liga"), 1, ..),
            Feature::new(harfrust::Tag::new(b"clig"), 1, ..),
        ];
        if spacing {
            features[0].value = 0;
            features[1].value = 0;
        }
        let glyphs = shaper.shape(
            buffer,
            harfrust::ShapeOptions::default()
                .scale(Some((em * 64.0).round() as i32))
                .features(&features),
        );
        let mut shaped = Vec::with_capacity(glyphs.glyph_infos().len());
        for (info, position) in glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()) {
            let advance_x = f64::from(position.x_advance) / 64.0;
            // libass shapes with FreeType hinting at a fixed 256 px and scales the advances
            // down/up to the requested size, so horizontal advances are whole pixels at 256
            // ppem. That quantization is visible: Arial's H advances 47.1875 px without it but
            // libass uses 47.051 px, and the 0.15 px per glyph accumulates into a visible drift.
            let advance_x = if size > 0.0 {
                (advance_x * 256.0 / size).round() * size / 256.0
            } else {
                advance_x
            };
            shaped.push(ShapedGlyph {
                glyph_id: info.glyph_id,
                cluster: info.cluster,
                advance_x,
                advance_y: f64::from(position.y_advance) / 64.0,
                offset_x: f64::from(position.x_offset) / 64.0,
                offset_y: f64::from(position.y_offset) / 64.0,
            });
        }
        Ok(shaped)
    }

    /// Control-point box of a glyph outline. Returns `None` for an empty or missing glyph.
    ///
    /// FreeType builds the `cbox` libass uses from all outline points, including the control
    /// points of quadratic and cubic segments, so this pen records those points verbatim instead
    /// of flattening the curves.
    pub fn glyph_bounds(&self, glyph_id: u32, size: f64) -> Result<Option<GlyphBounds>> {
        if !size.is_finite() || size <= 0.0 || size > 16384.0 {
            return Err("font size out of range".into());
        }
        let face = self.font_ref()?;
        let Some(outline) = face.outline_glyphs().get(skrifa::GlyphId::new(glyph_id)) else {
            return Ok(None);
        };
        let em = self.em_size(size)?;
        let mut pen = BoundsPen {
            bounds: None,
            current: (0.0, 0.0),
        };
        outline
            .draw(
                DrawSettings::unhinted(Size::new(em as f32), LocationRef::default()),
                &mut pen,
            )
            .map_err(|error| error.to_string())?;
        Ok(pen.bounds.map(|(x_min, y_min, x_max, y_max)| GlyphBounds {
            x_min: f64::from(x_min),
            y_min: f64::from(y_min),
            x_max: f64::from(x_max),
            y_max: f64::from(y_max),
        }))
    }

    /// Glyph outline at `size` pixels, in font coordinates (y grows upwards).
    ///
    /// Curves are kept as curves: the caller decides the flattening tolerance, and a
    /// transformation such as libass's perspective matrix can be applied to the control points
    /// before flattening, exactly like `ass_outline_transform_3d`.
    pub fn outline(&self, glyph_id: u32, size: f64) -> Result<Option<Outline>> {
        if !size.is_finite() || size <= 0.0 || size > 16384.0 {
            return Err("font size out of range".into());
        }
        let face = self.font_ref()?;
        let Some(outline) = face.outline_glyphs().get(skrifa::GlyphId::new(glyph_id)) else {
            return Ok(None);
        };
        let em = self.em_size(size)?;
        let mut pen = PathPen::default();
        outline
            .draw(
                DrawSettings::unhinted(Size::new(em as f32), LocationRef::default()),
                &mut pen,
            )
            .map_err(|error| error.to_string())?;
        Ok((!pen.outline.contours.is_empty()).then_some(pen.outline))
    }

    /// Em size used for horizontal shaping (advances and offsets).
    fn advance_em_size(&self, size: f64) -> Result<f64> {
        let font = self.font_ref()?;
        let upem = font
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        let span = win_span(&font)
            .unwrap_or_else(|| verticals_span(&font))
            .max(1);
        Ok(size * f64::from(upem) / f64::from(span))
    }

    /// FreeType's `REAL_DIM` size request scales the em so that `ascender + descender` equals
    /// the requested size. libass asks for that size, so outline units are `size / (asc - desc)`
    /// pixels each, not `size / upem`.
    fn em_size(&self, size: f64) -> Result<f64> {
        let font = self.font_ref()?;
        let upem = font
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        let span = verticals_span(&font).max(1);
        Ok(size * f64::from(upem) / f64::from(span))
    }

    /// Whether the cmap maps `ch`.
    pub fn covers(&self, ch: char) -> bool {
        self.font_ref()
            .ok()
            .is_some_and(|font| font.charmap().map(ch).is_some())
    }
}

#[derive(Default)]
struct PathPen {
    outline: Outline,
    current: Option<Point>,
}

impl PathPen {
    fn push(&mut self, segment: Segment) {
        if let Some(contour) = self.outline.contours.last_mut() {
            contour.segments.push(segment);
        }
    }
}

impl OutlinePen for PathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let point = Point::new(f64::from(x), f64::from(y));
        self.outline.contours.push(Contour {
            start: point,
            segments: Vec::new(),
        });
        self.current = Some(point);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = Point::new(f64::from(x), f64::from(y));
        self.push(Segment::Line { to });
        self.current = Some(to);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let control = Point::new(f64::from(cx), f64::from(cy));
        let to = Point::new(f64::from(x), f64::from(y));
        self.push(Segment::Quad { control, to });
        self.current = Some(to);
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let control1 = Point::new(f64::from(ax), f64::from(ay));
        let control2 = Point::new(f64::from(bx), f64::from(by));
        let to = Point::new(f64::from(x), f64::from(y));
        self.push(Segment::Cubic {
            control1,
            control2,
            to,
        });
        self.current = Some(to);
    }

    fn close(&mut self) {}
}

struct BoundsPen {
    bounds: Option<(f32, f32, f32, f32)>,
    current: (f32, f32),
}

impl BoundsPen {
    fn include(&mut self, x: f32, y: f32) {
        self.bounds = Some(match self.bounds {
            None => (x, y, x, y),
            Some((x_min, y_min, x_max, y_max)) => {
                (x_min.min(x), y_min.min(y), x_max.max(x), y_max.max(y))
            }
        });
    }
}

impl OutlinePen for BoundsPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.current = (x, y);
        self.include(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.current = (x, y);
        self.include(x, y);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.include(cx, cy);
        self.include(x, y);
        self.current = (x, y);
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        self.include(ax, ay);
        self.include(bx, by);
        self.include(x, y);
        self.current = (x, y);
    }

    fn close(&mut self) {
        self.include(self.current.0, self.current.1);
    }
}

/// Raw `(ascender, descender)` in font units, using the `hhea` pair FreeType exposes as
/// `face->ascender`/`face->descender`, then the OS/2 pairs as fallbacks.
fn raw_vertical_metrics(font: &FontRef) -> (i32, i32) {
    if let Some(data) = font.table_data(skrifa::Tag::new(b"hhea")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 8 {
            let asc = i16::from_be_bytes([bytes[4], bytes[5]]) as i32;
            let desc = i16::from_be_bytes([bytes[6], bytes[7]]) as i32;
            if asc - desc != 0 {
                return (asc, desc);
            }
        }
    }
    if let Some(data) = font.table_data(skrifa::Tag::new(b"OS/2")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 78 {
            let win_asc = i16::from_be_bytes([bytes[74], bytes[75]]) as i32;
            let win_desc = i16::from_be_bytes([bytes[76], bytes[77]]) as i32;
            if win_asc + win_desc != 0 {
                return (win_asc, -win_desc);
            }
            let typo_asc = i16::from_be_bytes([bytes[68], bytes[69]]) as i32;
            let typo_desc = i16::from_be_bytes([bytes[70], bytes[71]]) as i32;
            if typo_asc - typo_desc != 0 {
                return (typo_asc, typo_desc);
            }
        }
    }
    if let Some(data) = font.table_data(skrifa::Tag::new(b"head")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 44 {
            let y_min = i16::from_be_bytes([bytes[38], bytes[39]]) as i32;
            let y_max = i16::from_be_bytes([bytes[42], bytes[43]]) as i32;
            if y_max - y_min != 0 {
                return (y_max, y_min);
            }
        }
    }
    (0, 0)
}

/// OS/2 `usWinAscent + usWinDescent`, the span the hinted advance cache scales to on the fonts
/// where FreeType's hinting instructions depend on it.
fn win_span(font: &FontRef) -> Option<i32> {
    let data = font.table_data(skrifa::Tag::new(b"OS/2"))?;
    let bytes = data.as_bytes();
    if bytes.len() < 78 {
        return None;
    }
    let win_asc = i16::from_be_bytes([bytes[74], bytes[75]]) as i32;
    let win_desc = i16::from_be_bytes([bytes[76], bytes[77]]) as i32;
    (win_asc + win_desc != 0).then_some(win_asc + win_desc)
}

/// Span FreeType's `REAL_DIM` request scales to the pixel size: the `hhea` ascender minus
/// descender (the line gap is not part of it).
fn verticals_span(font: &FontRef) -> i32 {
    let (asc, desc) = raw_vertical_metrics(font);
    (asc - desc).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const ARIAL: &str = "/usr/share/fonts/msttcore/arial.ttf";

    fn arial() -> Option<FaceShaper> {
        let data = std::fs::read(ARIAL).ok()?;
        FaceShaper::new(Arc::from(data), 0).ok()
    }

    #[test]
    fn arial_metrics_use_the_hhea_pair_and_the_real_dim_span() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        // Arial: hhea ascender 1854, descender -434, span 2288.
        let metrics = font.metrics(40.0).unwrap();
        assert!((metrics.ascender - 40.0 * 1854.0 / 2288.0).abs() < 0.01);
        assert!((metrics.descender - 40.0 * 434.0 / 2288.0).abs() < 0.01);
    }

    #[test]
    fn shaping_returns_pixel_advances_and_kerning() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let left = font.shape("AV", 48.0, false, false).unwrap();
        assert_eq!(left.len(), 2);
        // Arial's AV pair kerns below the sum of the two nominal advances.
        let separate: f64 = font
            .shape("A", 48.0, false, false)
            .unwrap()
            .iter()
            .chain(font.shape("V", 48.0, false, false).unwrap().iter())
            .map(|glyph| glyph.advance_x)
            .sum();
        let together: f64 = left.iter().map(|glyph| glyph.advance_x).sum();
        assert!(together < separate, "{together} < {separate}");
        assert!(left.iter().all(|glyph| glyph.advance_x > 5.0));
    }

    #[test]
    fn arial_h_advance_is_quantized_like_the_hinted_256px_metric() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let glyph = font.shape("H", 73.0, false, false).unwrap()[0];
        assert!(
            (glyph.advance_x - 47.050_781_25).abs() < 1e-6,
            "{}",
            glyph.advance_x
        );
    }

    #[test]
    fn arabic_runs_are_shaped_into_joined_glyphs_in_visual_order() {
        let Some(data) = std::fs::read(ARIAL).ok() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let Ok(font) = FaceShaper::new(Arc::from(data), 0) else {
            return;
        };
        let visual = font.shape("مرحبا", 40.0, true, false).unwrap();
        assert_eq!(visual.len(), 5);
        assert!(visual.iter().all(|glyph| glyph.glyph_id != 0));
        assert!(visual.iter().all(|glyph| glyph.advance_x > 0.0));
        // Arabic joins letters: the RTL run must not reuse the isolated presentation forms.
        let isolated = font.shape("م", 40.0, true, false).unwrap();
        assert_ne!(visual[0].glyph_id, isolated[0].glyph_id);
    }

    #[test]
    fn outline_bounds_cover_the_advance_and_sit_on_the_baseline() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let glyph = font.shape("A", 100.0, false, false).unwrap()[0];
        let bounds = font.glyph_bounds(glyph.glyph_id, 100.0).unwrap().unwrap();
        assert!(bounds.y_min.abs() < 0.5, "{bounds:?}");
        assert!(bounds.y_max > 60.0 && bounds.y_max < 100.0, "{bounds:?}");
        assert!(
            bounds.x_min > -1.0 && bounds.x_max <= glyph.advance_x + 1.0,
            "{bounds:?}"
        );
        assert!(font.glyph_bounds(0xffff_ffff, 100.0).unwrap().is_none());
    }

    #[test]
    fn missing_glyph_has_glyph_id_zero_from_harfrust() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let glyphs = font.shape("\u{10FFFF}", 20.0, false, false).unwrap();
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyphs[0].glyph_id, 0);
        assert!(!font.covers('\u{10FFFF}'));
        assert!(Path::new(ARIAL).exists());
    }
}
