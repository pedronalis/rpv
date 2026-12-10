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
    instance::{Location, LocationRef, Size},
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
    shaper_data: Arc<harfrust::ShaperData>,
    /// A named instance of a variable font, and where it sits in variation space.
    instance: Option<(usize, Location)>,
}

impl FaceShaper {
    pub fn new(data: Arc<[u8]>, index: u32) -> Result<Self> {
        Self::with_instance(data, index, None)
    }

    /// The face drawn at a named instance of its variable font (`None`: the default one).
    pub fn with_instance(data: Arc<[u8]>, index: u32, instance: Option<u16>) -> Result<Self> {
        let font = FontRef::from_index(&data, index).map_err(|error| error.to_string())?;
        let hf_face =
            harfrust::FontRef::from_index(&data, index).map_err(|error| error.to_string())?;
        let shaper_data = Arc::new(harfrust::ShaperData::new(&hf_face));
        let instance = match instance {
            Some(i) => {
                let named = font
                    .named_instances()
                    .get(usize::from(i))
                    .ok_or("no such named instance")?;
                Some((usize::from(i), named.location()))
            }
            None => None,
        };
        Ok(Self {
            data,
            index,
            shaper_data,
            instance,
        })
    }

    fn location(&self) -> LocationRef<'_> {
        self.instance
            .as_ref()
            .map_or_else(LocationRef::default, |(_, location)| location.into())
    }

    pub fn font_ref(&self) -> Result<FontRef<'_>> {
        FontRef::from_index(&self.data, self.index).map_err(|error| error.to_string())
    }

    /// libass's line metrics: `ass_font.c`'s `set_font_metrics` overwrites FreeType's
    /// ascender/descender with the OS/2 win pair (read as signed shorts) whenever it is non-zero,
    /// so `face->ascender - face->descender` is the win span, not the `hhea` one. The `hhea`
    /// pair, the OS/2 typo pair and the head box are only fallbacks for fonts without usable win
    /// values.
    ///
    /// `size` is the same pixel size libass gives FreeType, whose `REAL_DIM` request scales the
    /// em by that ascender-minus-descender span.
    pub fn metrics(&self, size: f64) -> Result<FontMetrics> {
        if !size.is_finite() || size <= 0.0 || size > 16384.0 {
            return Err("font size out of range".into());
        }
        let font = self.font_ref()?;
        let (asc, desc) = selected_vertical_metrics(&font);
        if asc <= 0 && desc <= 0 {
            return Ok(FontMetrics {
                ascender: size,
                descender: 0.0,
            });
        }
        let span = f64::from((asc - desc).max(1));
        Ok(FontMetrics {
            ascender: size * f64::from(asc) / span,
            descender: size * f64::from(-desc).max(0.0) / span,
        })
    }

    /// Shapes one directional run. `size` is in pixels and the output is already scaled to it.
    ///
    /// Ligatures are disabled when `spacing` is non-zero, as libass does, so `\fsp` cannot change
    /// the number of glyphs behind the caller's back. `kerning` mirrors the ASS `Kerning:` header:
    /// libass leaves it off when the header is absent, which disables both the GPOS `kern` feature
    /// and the legacy kern table.
    pub fn shape(
        &self,
        text: &str,
        size: f64,
        rtl: bool,
        spacing: bool,
        kerning: bool,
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
        let instance = self
            .instance
            .as_ref()
            .map(|(i, _)| harfrust::ShaperInstance::from_named_instance(&face, *i));
        let shaper = self
            .shaper_data
            .shaper(&face)
            .instance(instance.as_ref())
            .build();
        // libass asks FreeType for a `REAL_DIM` size, which scales the ascender-minus-descender
        // span to the requested *font size*. `set_font_metrics` has already replaced that span
        // with the OS/2 win pair. With hinting disabled in libass's settings it then shapes at a
        // fixed 256-pixel font size, so FreeType's integer ppem is 256 * upem / span rounded;
        // libass applies `font_size / 256` afterwards.
        let font = self.font_ref()?;
        let upem = font
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        let span = libass_span(&font);
        let ppem = hinted_ppem(i32::from(upem), span);
        let scale = size / 256.0;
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
            Feature::new(harfrust::Tag::new(b"kern"), u32::from(kerning), ..),
        ];
        if spacing {
            features[0].value = 0;
            features[1].value = 0;
        }
        let glyphs = shaper.shape(
            buffer,
            harfrust::ShapeOptions::default()
                .scale(Some((ppem * 64.0).round() as i32))
                .features(&features),
        );
        let mut shaped = Vec::with_capacity(glyphs.glyph_infos().len());
        for (info, position) in glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()) {
            // FreeType's advance cache uses FT_LOAD_DEFAULT, so the hinting instructions grid-fit
            // the advance to a whole pixel at this ppem; HarfBuzz reads that 26.6 metric and
            // libass scales it by `font_size / 256`. Arial's H is 165 px at 229 ppem, which is
            // 47.05078125 px at size 73; rounding the unhinted design advance instead drifts by
            // about 0.15 px per glyph. Glyph offsets are not grid-fitted.
            let advance_x = (f64::from(position.x_advance) / 64.0).round() * scale;
            shaped.push(ShapedGlyph {
                glyph_id: info.glyph_id,
                cluster: info.cluster,
                advance_x,
                advance_y: f64::from(position.y_advance) / 64.0 * scale,
                offset_x: f64::from(position.x_offset) / 64.0 * scale,
                offset_y: f64::from(position.y_offset) / 64.0 * scale,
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
                DrawSettings::unhinted(Size::new(em as f32), self.location()),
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
                DrawSettings::unhinted(Size::new(em as f32), self.location()),
                &mut pen,
            )
            .map_err(|error| error.to_string())?;
        Ok((!pen.outline.contours.is_empty()).then_some(pen.outline))
    }

    /// Ratio between the em size FreeType uses and the requested pixel size. libass's
    /// `` synthetic embolden strength comes from this em, not from the requested size.
    pub fn em_ratio(&self) -> Result<f64> {
        let font = self.font_ref()?;
        let upem = font
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        let span = libass_span(&font);
        Ok(f64::from(upem) / f64::from(span.max(1)))
    }

    /// FreeType's `REAL_DIM` size request scales the em so that `ascender - descender` equals
    /// the requested size. libass asks for that size, so outline units are `size / (asc - desc)`
    /// pixels each, not `size / upem`.
    fn em_size(&self, size: f64) -> Result<f64> {
        let font = self.font_ref()?;
        let upem = font
            .metrics(Size::unscaled(), LocationRef::default())
            .units_per_em;
        let span = libass_span(&font);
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

/// `(ascender, descender)` in font units after libass's `set_font_metrics`.
///
/// The OS/2 win pair wins when its signed-short sum is non-zero. Otherwise FreeType's own
/// choice (normally `hhea`) is kept; the typo pair and the head box are the last-resort
/// fallbacks libass uses for fonts with broken vertical metrics.
fn selected_vertical_metrics(font: &FontRef) -> (i32, i32) {
    if let Some(data) = font.table_data(skrifa::Tag::new(b"OS/2")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 78 {
            let win_asc = i16::from_be_bytes([bytes[74], bytes[75]]) as i32;
            let win_desc = i16::from_be_bytes([bytes[76], bytes[77]]) as i32;
            if win_asc + win_desc != 0 {
                return (win_asc, -win_desc);
            }
        }
    }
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

/// Span FreeType's `REAL_DIM` request scales to the pixel size, after libass's override.
fn libass_span(font: &FontRef) -> i32 {
    let (asc, desc) = selected_vertical_metrics(font);
    (asc - desc).max(1)
}

/// Integer ppem FreeType derives from a `REAL_DIM` request for 256 pixels.
///
/// `x_scale` is a 16.16 factor that maps font units to 26.6 pixels; the ppem is that em size
/// rounded to whole pixels. Reproducing the integer truncation matters: Lucida's `i` advances
/// 73.5 px at the exact 256-pixel em, and FreeType hints it up to 74 px because its ppem is 245.
fn hinted_ppem(upem: i32, span: i32) -> f64 {
    let span = i64::from(span.max(1));
    // FreeType's FT_DivFix(16384, span): 256 px in 26.6 units per font-unit span.
    let x_scale = (16384i64 * 65536 + span / 2) / span;
    let em_26_6 = (i64::from(upem) * x_scale + 32768) >> 16;
    ((em_26_6 + 32) >> 6) as f64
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
    fn arial_metrics_use_the_win_pair_and_the_real_dim_span() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        // Arial: OS/2 win ascender 1854, descender 434, the same span as hhea here.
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
        let left = font.shape("AV", 48.0, false, false, true).unwrap();
        assert_eq!(left.len(), 2);
        // Arial's AV pair kerns below the sum of the two nominal advances.
        let separate: f64 = font
            .shape("A", 48.0, false, false, true)
            .unwrap()
            .iter()
            .chain(font.shape("V", 48.0, false, false, true).unwrap().iter())
            .map(|glyph| glyph.advance_x)
            .sum();
        let together: f64 = left.iter().map(|glyph| glyph.advance_x).sum();
        assert!(together < separate, "{together} < {separate}");
        assert!(left.iter().all(|glyph| glyph.advance_x > 5.0));
    }

    #[test]
    fn win_metrics_override_hhea_like_libass_set_font_metrics() {
        let path = "/usr/share/fonts/google-carlito-fonts/Carlito-Regular.ttf";
        let Some(data) = std::fs::read(path).ok() else {
            eprintln!("skipping: Carlito not installed");
            return;
        };
        let font = FaceShaper::new(Arc::from(data), 0).unwrap();
        // Carlito: hhea 1536/-512 (span 2048), OS/2 win 1950/550 (span 2500). libass replaces
        // the face metrics with the win pair before asking FreeType for a REAL_DIM size.
        let metrics = font.metrics(40.0).unwrap();
        assert!((metrics.ascender - 40.0 * 1950.0 / 2500.0).abs() < 0.01);
        assert!((metrics.descender - 40.0 * 550.0 / 2500.0).abs() < 0.01);
    }

    #[test]
    fn kerning_off_matches_libass_default() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let separate: f64 = font
            .shape("A", 48.0, false, false, false)
            .unwrap()
            .iter()
            .chain(font.shape("V", 48.0, false, false, false).unwrap().iter())
            .map(|glyph| glyph.advance_x)
            .sum();
        let together: f64 = font
            .shape("AV", 48.0, false, false, false)
            .unwrap()
            .iter()
            .map(|glyph| glyph.advance_x)
            .sum();
        assert!(
            (together - separate).abs() < 1e-9,
            "kerning off: {together} != {separate}"
        );
    }

    #[test]
    fn arial_h_advance_is_quantized_like_the_hinted_256px_metric() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let glyph = font.shape("H", 73.0, false, false, false).unwrap()[0];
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
        let visual = font.shape("مرحبا", 40.0, true, false, false).unwrap();
        assert_eq!(visual.len(), 5);
        assert!(visual.iter().all(|glyph| glyph.glyph_id != 0));
        assert!(visual.iter().all(|glyph| glyph.advance_x > 0.0));
        // Arabic joins letters: the RTL run must not reuse the isolated presentation forms.
        let isolated = font.shape("م", 40.0, true, false, false).unwrap();
        assert_ne!(visual[0].glyph_id, isolated[0].glyph_id);
    }

    #[test]
    fn outline_bounds_cover_the_advance_and_sit_on_the_baseline() {
        let Some(font) = arial() else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        let glyph = font.shape("A", 100.0, false, false, false).unwrap()[0];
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
        let glyphs = font.shape("\u{10FFFF}", 20.0, false, false, false).unwrap();
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyphs[0].glyph_id, 0);
        assert!(!font.covers('\u{10FFFF}'));
        assert!(Path::new(ARIAL).exists());
    }
}
