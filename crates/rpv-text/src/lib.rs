#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nonzero_winding_keeps_counter_holes_and_antialiases_edges() {
        let mut p = Path::default();
        p.move_to(0.25, -0.25);
        p.line_to(4.25, -0.25);
        p.line_to(4.25, -4.25);
        p.line_to(0.25, -4.25);
        p.close();
        p.move_to(1.25, -1.25);
        p.line_to(1.25, -3.25);
        p.line_to(3.25, -3.25);
        p.line_to(3.25, -1.25);
        p.close();
        let bitmap = rasterize(&p);
        let pixel = |x: i32, y: i32| {
            bitmap.alpha
                [((y - bitmap.top) as u32 * bitmap.width + (x - bitmap.left) as u32) as usize]
        };
        assert_eq!(pixel(2, 2), 0);
        assert_eq!(pixel(0, 1), 191);
        assert_eq!(pixel(1, 0), 191);
    }
    #[test]
    fn text_shaping_rasterizes_three_scripts_without_missing_glyphs() {
        for (font, text) in [
            ("/usr/share/fonts/msttcore/arial.ttf", "Ação e vídeo"),
            (
                "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc",
                "日本語の字幕",
            ),
            ("/usr/share/fonts/msttcore/arial.ttf", "مرحبا بالعالم"),
        ] {
            let Ok(bytes) = std::fs::read(font) else {
                eprintln!("skipping {text}: {font} not installed");
                continue;
            };
            let mut engine = Font::new(bytes).unwrap();
            let layout = engine.layout(text, 48.0).unwrap();
            assert!(!layout.quads.is_empty());
            assert!(layout.width > 100);
            assert!(engine.atlas.alpha.iter().any(|&a| a > 0 && a < 255));
            println!(
                "{text}: {} shaped glyphs, atlas {}x{}",
                layout.quads.len(),
                engine.atlas.width,
                engine.atlas.height
            );
        }
    }
}

use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, Size},
    outline::{DrawSettings, OutlinePen},
};
use std::collections::HashMap;
type Result<T> = std::result::Result<T, String>;
#[derive(Default)]
struct Path {
    edges: Vec<((f32, f32), (f32, f32))>,
    current: (f32, f32),
    start: (f32, f32),
}
impl Path {
    fn point(&mut self, p: (f32, f32)) {
        self.edges.push((self.current, p));
        self.current = p;
    }
}
impl OutlinePen for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.current = (x, -y);
        self.start = self.current;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.point((x, -y));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let a = self.current;
        for i in 1..=32 {
            let t = i as f32 / 32.0;
            let s = 1.0 - t;
            self.point((
                s * s * a.0 + 2.0 * s * t * cx + t * t * x,
                s * s * a.1 - 2.0 * s * t * cy - t * t * y,
            ));
        }
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let a = self.current;
        for i in 1..=48 {
            let t = i as f32 / 48.0;
            let s = 1.0 - t;
            self.point((
                s * s * s * a.0 + 3.0 * s * s * t * ax + 3.0 * s * t * t * bx + t * t * t * x,
                s * s * s * a.1 - 3.0 * s * s * t * ay - 3.0 * s * t * t * by - t * t * t * y,
            ));
        }
    }
    fn close(&mut self) {
        self.point(self.start);
    }
}
struct Bitmap {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    alpha: Vec<u8>,
}
fn rasterize(path: &Path) -> Bitmap {
    if path.edges.is_empty() {
        return Bitmap {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            alpha: vec![],
        };
    }
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(a, b) in &path.edges {
        min_x = min_x.min(a.0).min(b.0);
        max_x = max_x.max(a.0).max(b.0);
        min_y = min_y.min(a.1).min(b.1);
        max_y = max_y.max(a.1).max(b.1);
    }
    let left = min_x.floor() as i32 - 2;
    let top = min_y.floor() as i32 - 2;
    let right = max_x.ceil() as i32 + 2;
    let bottom = max_y.ceil() as i32 + 2;
    let width = (right - left).max(0) as u32;
    let height = (bottom - top).max(0) as u32;
    if width > 8192 || height > 8192 {
        return Bitmap {
            left,
            top,
            width: 0,
            height: 0,
            alpha: vec![],
        };
    }
    let mut coverage = vec![0.0f32; (width * height) as usize];
    let mut intersections = Vec::new();
    let mut row_edges: Vec<((f32, f32), (f32, f32), f32, i32)> = Vec::new();
    for row in 0..height {
        let row_top = top as f32 + row as f32;
        let row_min_sub = row_top + 0.5 / 8.0;
        let row_max_sub = row_top + 7.5 / 8.0;
        row_edges.clear();
        for &(a, b) in &path.edges {
            let (e_min, e_max, dir) = if b.1 > a.1 {
                (a.1, b.1, 1)
            } else if a.1 > b.1 {
                (b.1, a.1, -1)
            } else {
                continue;
            };
            if e_min <= row_max_sub && e_max > row_min_sub {
                row_edges.push((a, b, (b.0 - a.0) / (b.1 - a.1), dir));
            }
        }
        if row_edges.is_empty() {
            continue;
        }
        let row_base = (row * width) as usize;
        for sub in 0..8 {
            let y = row_top + (sub as f32 + 0.5) / 8.0;
            intersections.clear();
            for &(a, b, dx_dy, dir) in &row_edges {
                if (a.1 <= y && b.1 > y) || (b.1 <= y && a.1 > y) {
                    intersections.push((a.0 + (y - a.1) * dx_dy, dir));
                }
            }
            intersections.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            let mut start = 0.0;
            for &(x, delta) in &intersections {
                let prev = winding;
                winding += delta;
                if prev == 0 && winding != 0 {
                    start = x;
                }
                if prev != 0 && winding == 0 {
                    let a = (start - left as f32).max(0.0);
                    let b = (x - left as f32).min(width as f32);
                    for col in a.floor() as u32..(b.ceil() as u32).min(width) {
                        coverage[row_base + col as usize] +=
                            (b.min(col as f32 + 1.0) - a.max(col as f32)).clamp(0.0, 1.0) / 8.0;
                    }
                }
            }
        }
    }
    Bitmap {
        left,
        top,
        width,
        height,
        alpha: coverage
            .iter()
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect(),
    }
}
#[derive(Clone, Debug)]
pub struct Quad {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub atlas_x: u32,
    pub atlas_y: u32,
    pub color: u32,
    pub solid: bool,
}
#[derive(Clone, Default)]
pub struct Layout {
    pub quads: Vec<Quad>,
    pub width: u32,
    pub height: u32,
    /// Exact pen advance in pixels; `width` is its rounded-up magnitude.
    pub advance: f32,
}
pub struct Atlas {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
    x: u32,
    y: u32,
    row_height: u32,
}
#[derive(Clone)]
struct Cached {
    left: i32,
    top: i32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}
pub struct Font {
    /// Font bytes, shared between instances of one file.
    data: std::sync::Arc<[u8]>,
    face: u32,
    shaper_data: harfrust::ShaperData,
    shaper_instance: Option<harfrust::ShaperInstance>,
    unicode_buffer: Option<harfrust::UnicodeBuffer>,
    shaped_scratch: Vec<(u32, i32, i32, i32)>,
    /// Variation axis values (`wght`, `opsz`, ...); empty means the font's default instance.
    variations: Vec<(String, f32)>,
    /// OpenType features applied to the whole run (for example `tnum`).
    features: Vec<harfrust::Feature>,
    /// A character the font lacks keeps its advance and draws nothing, instead of failing.
    lossy: bool,
    pub atlas: Atlas,
    cache: HashMap<(u32, u32), Cached>,
}
impl Font {
    pub fn new(data: impl Into<std::sync::Arc<[u8]>>) -> Result<Self> {
        Self::new_face(data, 0)
    }
    pub fn new_face(data: impl Into<std::sync::Arc<[u8]>>, face: u32) -> Result<Self> {
        let data = data.into();
        FontRef::from_index(&data, face).map_err(|e| e.to_string())?;
        let hf_face = harfrust::FontRef::from_index(&data, face).map_err(|e| e.to_string())?;
        let shaper_data = harfrust::ShaperData::new(&hf_face);
        Ok(Self {
            data,
            face,
            shaper_data,
            shaper_instance: None,
            unicode_buffer: None,
            shaped_scratch: Vec::new(),
            variations: Vec::new(),
            features: Vec::new(),
            lossy: false,
            atlas: Atlas {
                width: 1024,
                height: 128,
                alpha: vec![0; 1024 * 128],
                x: 0,
                y: 0,
                row_height: 0,
            },
            cache: HashMap::new(),
        })
    }
    /// Starts the glyph atlas `rows` high instead of 128 (it still doubles as glyphs come):
    /// for a face that draws one short line, such as a font's name in a list of fonts.
    pub fn with_atlas_rows(mut self, rows: u32) -> Self {
        if self.cache.is_empty() {
            self.atlas.height = rows.max(1);
            self.atlas.alpha = vec![0; (self.atlas.width * self.atlas.height) as usize];
        }
        self
    }
    pub fn layout(&mut self, text: &str, size: f32) -> Result<Layout> {
        // The start screen's episode number is 354 px tall on a 2160-line screen.
        if !size.is_finite() || !(1.0..=1024.0).contains(&size) || text.len() > 16384 {
            return Err("text limits exceeded".into());
        }
        let face =
            harfrust::FontRef::from_index(&self.data, self.face).map_err(|e| e.to_string())?;
        let shaper = self
            .shaper_data
            .shaper(&face)
            .instance(self.shaper_instance.as_ref())
            .build();
        let mut buffer = self
            .unicode_buffer
            .take()
            .unwrap_or_else(harfrust::UnicodeBuffer::new);
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let glyphs = shaper.shape(
            buffer,
            harfrust::ShapeOptions::default()
                .scale(Some((size * 64.0) as i32))
                .features(&self.features),
        );
        self.shaped_scratch.clear();
        self.shaped_scratch.extend(
            glyphs
                .glyph_infos()
                .iter()
                .zip(glyphs.glyph_positions())
                .map(|(i, p)| (i.glyph_id, p.x_advance, p.x_offset, p.y_offset)),
        );
        self.unicode_buffer = Some(glyphs.clear());
        let mut x = 0.0;
        let mut quads = Vec::new();
        let shaped = std::mem::take(&mut self.shaped_scratch);
        for &(id, advance, dx, dy) in &shaped {
            if id == 0 {
                if self.lossy {
                    x += advance as f32 / 64.0;
                    continue;
                }
                self.shaped_scratch = shaped;
                return Err("font has a missing glyph".into());
            }
            let glyph = match self.glyph(id, size) {
                Ok(glyph) => glyph,
                Err(err) => {
                    self.shaped_scratch = shaped;
                    return Err(err);
                }
            };
            if glyph.width > 0 {
                quads.push(Quad {
                    x: (x + dx as f32 / 64.0).round() as i32 + glyph.left,
                    y: -(dy as f32 / 64.0).round() as i32 + glyph.top,
                    width: glyph.width,
                    height: glyph.height,
                    atlas_x: glyph.x,
                    atlas_y: glyph.y,
                    color: 0xffffffff,
                    solid: false,
                });
            }
            x += advance as f32 / 64.0;
        }
        self.shaped_scratch = shaped;
        Ok(Layout {
            quads,
            advance: x,
            width: x.abs().ceil() as u32,
            height: (size * 1.3).ceil() as u32,
        })
    }
    fn glyph(&mut self, id: u32, size: f32) -> Result<Cached> {
        let key = (id, size.to_bits());
        if let Some(g) = self.cache.get(&key) {
            return Ok(g.clone());
        }
        let face = FontRef::from_index(&self.data, self.face).map_err(|e| e.to_string())?;
        let mut pen = Path::default();
        let settings: Vec<_> = self
            .variations
            .iter()
            .map(|(tag, value)| (tag.as_str(), *value))
            .collect();
        let location = face.axes().location(&settings);
        let coords = if !self.variations.is_empty() {
            LocationRef::new(location.coords())
        } else {
            LocationRef::default()
        };
        if let Some(outline) = face.outline_glyphs().get(skrifa::GlyphId::new(id)) {
            outline
                .draw(DrawSettings::unhinted(Size::new(size), coords), &mut pen)
                .map_err(|e| e.to_string())?;
        }
        let mut bitmap = rasterize(&pen);
        if bitmap.width > 0 {
            let padding = (size * 0.14).ceil() as u32;
            let width = bitmap.width + 2 * padding;
            let height = bitmap.height + 2 * padding;
            let mut alpha = vec![0u8; (width * height) as usize];
            for row in 0..bitmap.height {
                let from = (row * bitmap.width) as usize;
                let to = ((row + padding) * width + padding) as usize;
                alpha[to..to + bitmap.width as usize]
                    .copy_from_slice(&bitmap.alpha[from..from + bitmap.width as usize]);
            }
            bitmap = Bitmap {
                left: bitmap.left - padding as i32,
                top: bitmap.top - padding as i32,
                width,
                height,
                alpha,
            };
        }
        if self.atlas.x + bitmap.width > self.atlas.width {
            self.atlas.x = 0;
            self.atlas.y += self.atlas.row_height;
            self.atlas.row_height = 0;
        }
        let need = self.atlas.y + bitmap.height;
        if need > 4096 || bitmap.width > self.atlas.width {
            return Err("glyph atlas full".into());
        }
        while need > self.atlas.height {
            self.atlas.height *= 2;
            self.atlas
                .alpha
                .resize((self.atlas.width * self.atlas.height) as usize, 0);
        }
        let glyph = Cached {
            left: bitmap.left,
            top: bitmap.top,
            x: self.atlas.x,
            y: self.atlas.y,
            width: bitmap.width,
            height: bitmap.height,
        };
        for row in 0..bitmap.height {
            let to = ((self.atlas.y + row) * self.atlas.width + self.atlas.x) as usize;
            let from = (row * bitmap.width) as usize;
            self.atlas.alpha[to..to + bitmap.width as usize]
                .copy_from_slice(&bitmap.alpha[from..from + bitmap.width as usize]);
        }
        self.atlas.x += bitmap.width;
        self.atlas.row_height = self.atlas.row_height.max(bitmap.height);
        self.cache.insert(key, glyph.clone());
        Ok(glyph)
    }
}
impl Atlas {
    pub fn pack(&self, quads: &[Quad]) -> Vec<u32> {
        let mut words = vec![self.width, quads.len() as u32];
        for q in quads {
            words.extend([
                q.x as u32,
                q.y as u32,
                q.width,
                q.height,
                q.atlas_x,
                q.atlas_y,
                q.color,
                u32::from(q.solid),
            ]);
        }
        let packed_words = self.alpha.len() / 4;
        words.reserve(packed_words);
        for chunk in self.alpha.as_chunks::<4>().0 {
            words.push(u32::from_le_bytes(*chunk));
        }
        words
    }
}

#[cfg(test)]
mod subtitle_font_tests {
    use super::*;
    #[test]
    fn variable_subtitle_weight_changes_coverage_without_changing_face() {
        let path = "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc";
        let Ok(bytes) = std::fs::read(path) else {
            eprintln!("skipping: {path} not installed");
            return;
        };
        let mut font = Font::new(bytes).unwrap();
        let _ = font.layout("字幕", 48.0).unwrap();
        let thin: u64 = font.atlas.alpha.iter().map(|&x| x as u64).sum();
        font.set_weight(650.0);
        let _ = font.layout("字幕", 48.0).unwrap();
        let bold: u64 = font.atlas.alpha.iter().map(|&x| x as u64).sum();
        assert!(bold > thin * 2, "thin={thin}, bold={bold}");
        assert!(font.covers('字'));
        assert!(!font.covers('ش'));
    }
}

impl Font {
    pub fn set_weight(&mut self, weight: f32) {
        self.set_variations(&[("wght", weight)]);
    }
    /// Selects a variable-font instance. Axes the font lacks are ignored; changing the instance
    /// drops every cached glyph.
    pub fn set_variations(&mut self, axes: &[(&str, f32)]) {
        let axes: Vec<(String, f32)> = axes.iter().map(|&(t, v)| (t.to_owned(), v)).collect();
        if self.variations != axes {
            self.variations = axes;
            self.shaper_instance = if self.variations.is_empty() {
                None
            } else {
                harfrust::FontRef::from_index(&self.data, self.face)
                    .ok()
                    .map(|face| {
                        harfrust::ShaperInstance::from_variations(
                            &face,
                            self.variations
                                .iter()
                                .map(|(tag, value)| (tag.as_str(), *value)),
                        )
                    })
            };
            self.cache.clear();
            self.atlas.alpha.fill(0);
            self.atlas.x = 0;
            self.atlas.y = 0;
            self.atlas.row_height = 0;
        }
    }
    /// Enables OpenType features (`*b"tnum"`, ...) for every later layout.
    pub fn set_features(&mut self, features: &[([u8; 4], u32)]) {
        self.features = features
            .iter()
            .map(|(tag, value)| harfrust::Feature::new(harfrust::Tag::new(tag), *value, ..))
            .collect();
    }
    /// Lays out a character the font lacks as an empty space instead of failing.
    pub fn set_lossy(&mut self, lossy: bool) {
        self.lossy = lossy;
    }
    /// Variation axes as `(tag, min, default, max)`.
    pub fn axes(&self) -> Vec<(String, f32, f32, f32)> {
        FontRef::from_index(&self.data, self.face)
            .map(|f| {
                f.axes()
                    .iter()
                    .map(|a| {
                        (
                            a.tag().to_string(),
                            a.min_value(),
                            a.default_value(),
                            a.max_value(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    /// The font file's bytes, shared.
    pub fn data(&self) -> std::sync::Arc<[u8]> {
        self.data.clone()
    }
    pub fn covers(&self, c: char) -> bool {
        FontRef::from_index(&self.data, self.face)
            .ok()
            .is_some_and(|f| f.charmap().map(c).is_some())
    }
}
pub mod catalog;
pub mod outline;
pub mod shape;
