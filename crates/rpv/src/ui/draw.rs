//! Interface drawing: shapes, text and icons packed into the OSD word list.
//!
//! The OSD buffer is `[atlas width, item count, items..., atlas]`, eight words per item:
//! `x, y, w, h, word 4, word 5, color, word 7`. The low byte of word 7 is the item kind
//! (see `osd.wgsl`): 0 subtitle glyph, 1 solid quad, 2 shape, 3 interface glyph or icon, 4
//! picture. Glyph kinds read their coverage from the atlas at `(word 4, word 5)`, pictures
//! their colors.

use rpv_text::Font;
use std::path::Path;

/// Newsreader, the interface typeface (SIL Open Font License, `assets/fonts/OFL.txt`).
pub const NEWSREADER: &[u8] = include_bytes!("../../assets/fonts/Newsreader-VF.ttf");
pub const NEWSREADER_ITALIC: &[u8] = include_bytes!("../../assets/fonts/Newsreader-Italic-VF.ttf");

const ATLAS_WIDTH: u32 = 1024;
const ATLAS_ROWS: u32 = 4096;
// Font::layout currently reports capacity errors as strings. An exhausted
// raster cache does not mean the selected system font is unusable.
pub(super) const GLYPH_ATLAS_FULL: &str = "glyph atlas full";
// Bound both the number of measurements and the size of retained UI strings.
const MAX_ADVANCES: usize = 256;
const MAX_MEASURED_BYTES: usize = 256;
const MAX_CACHED_FACES: usize = 96;

const KIND_SHAPE: u32 = 2;
const KIND_GLYPH: u32 = 3;
const KIND_PICTURE: u32 = 4;
const KIND_SHADE: u32 = 5;

/// Animation layer encoded in bits 24..=25 of OSD item word 7 (`osd.wgsl`).
pub const LAYER_STATIC: u32 = 0;
pub const LAYER_HUD: u32 = 1;
pub const LAYER_PANEL: u32 = 2;
pub const LAYER_NOTICE: u32 = 3;

/// `Shape::flags` bit: smooth cubic gradient falloff (used for HUD vignettes).
pub const SHAPE_SMOOTH_CURVE: u32 = 1 << 17;
/// `Shape::flags` bit: a black shade over the video, drawn before the subtitles.
pub const SHAPE_SHADE: u32 = 1 << 21;

type ScaledPictureCache =
    std::sync::Arc<std::sync::Mutex<Option<(u32, u32, std::sync::Arc<[u32]>)>>>;

/// A small picture the interface shows, like the last frame seen of a recent file: `width` x
/// `height` straight-alpha colors in the OSD packing ([`rgba`]), row by row.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: std::sync::Arc<[u32]>,
    scaled_cache: ScaledPictureCache,
}

impl Picture {
    /// A picture from RGB rows, opaque.
    pub fn from_rgb(width: u32, height: u32, rgb: &[u8]) -> Option<Self> {
        (width > 0 && rgb.len() == (width * height * 3) as usize).then(|| Self {
            width,
            height,
            pixels: rgb
                .as_chunks::<3>()
                .0
                .iter()
                .map(|[r, g, b]| rgba(*r, *g, *b, 1.0))
                .collect(),
            scaled_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
        })
    }
    /// The color at `(x, y)` in picture pixels, blended from the four nearest pixels.
    fn sample(&self, x: f32, y: f32) -> u32 {
        let (w, h) = (self.width as usize, self.height as usize);
        let (x, y) = (
            (x - 0.5).clamp(0.0, (w - 1) as f32),
            (y - 0.5).clamp(0.0, (h - 1) as f32),
        );
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: usize, y: usize, shift: u32| ((self.pixels[y * w + x] >> shift) & 255) as f32;
        (0..4).fold(0, |color, channel| {
            let shift = channel * 8;
            let top = at(x0, y0, shift) * (1.0 - fx) + at(x1, y0, shift) * fx;
            let bottom = at(x0, y1, shift) * (1.0 - fx) + at(x1, y1, shift) * fx;
            color | (((top * (1.0 - fy) + bottom * fy).round() as u32) << shift)
        })
    }
    /// The picture redrawn `width` x `height`, cached per target dimensions.
    pub fn scaled(&self, width: u32, height: u32) -> std::sync::Arc<[u32]> {
        if let Ok(guard) = self.scaled_cache.lock()
            && let Some((w, h, ref cached)) = *guard
            && w == width
            && h == height
        {
            return std::sync::Arc::clone(cached);
        }
        let (sx, sy) = (
            self.width as f32 / width as f32,
            self.height as f32 / height as f32,
        );
        let scaled: std::sync::Arc<[u32]> = (0..height)
            .flat_map(|y| {
                (0..width).map(move |x| self.sample((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy))
            })
            .collect();
        if let Ok(mut guard) = self.scaled_cache.lock() {
            *guard = Some((width, height, std::sync::Arc::clone(&scaled)));
        }
        scaled
    }
}

// The overlay's cache key prints the interface data: a picture prints its size and a digest.
impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digest = self.pixels.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &p| {
            (h ^ u64::from(p)).wrapping_mul(0x100_0000_01b3)
        });
        write!(f, "Picture({}x{} {digest:016x})", self.width, self.height)
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && (std::sync::Arc::ptr_eq(&self.pixels, &other.pixels) || self.pixels == other.pixels)
    }
}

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
    /// Optional `osd.wgsl` shape flags (`word 5` bits 17..=21; `0` = default linear), and
    /// from bit 22 the stroke of an outline in 1/16 px (`0` = filled).
    pub flags: u32,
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
            flags: 0,
        }
    }
    /// An outline `stroke` px wide inside the edge of `rect`.
    pub fn ring(rect: Rect, radius: f32, stroke: f32, color: u32) -> Self {
        Self {
            flags: ((stroke * 16.0).round().clamp(1.0, 1023.0) as u32) << 22,
            ..Self::solid(rect, radius, color)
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
        let kind = if self.flags & SHAPE_SHADE == 0 {
            KIND_SHAPE
        } else {
            KIND_SHADE
        };
        [
            self.rect.x as u32,
            self.rect.y as u32,
            self.rect.w,
            self.rect.h,
            self.color_b,
            radius | (horizontal << 16) | self.flags,
            self.color_a,
            kind | (u32::from(self.mask[0]) << 8) | (u32::from(self.mask[1]) << 16),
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
    /// A system family to set the text in (a subtitle look's name, a font of the list),
    /// interned by [`family`]; `None` is the interface typeface.
    pub family: Option<&'static str>,
}

/// `name` as a [`TextStyle::family`].
///
/// shortcut: names are kept for the life of the player, which sees at most the system's
/// families and the looks' own; intern them per catalog if a long session ever grows it.
pub fn family(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&known) = names.iter().find(|n| **n == name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.push(leaked);
    leaked
}

impl TextStyle {
    pub const fn new(size: f32, weight: f32, color: u32) -> Self {
        Self {
            size,
            weight,
            italic: false,
            opsz: None,
            color,
            family: None,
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
    /// The text in the system family `name` (see [`family`]).
    pub fn in_family(mut self, name: &str) -> Self {
        self.family = Some(family(name));
        self
    }
    fn key(&self) -> (bool, u32, u32) {
        let opsz = self.opsz.unwrap_or(self.size).clamp(6.0, 72.0);
        (self.italic, self.weight.to_bits(), opsz.to_bits())
    }
}

/// One rasterizer: the system face it comes from (`None` for the interface typeface), then
/// italic, weight and optical size.
type FaceKey = (Option<u32>, bool, u32, u32);

/// The interface typeface, with one rasterizer per variable instance in use, and system faces
/// for the characters it lacks (a Japanese or Chinese title).
///
/// Every instance sets lining, tabular figures (`lnum`, `tnum`), like the mockup's
/// `font-variant-numeric`, so a running clock does not shift. A character no face covers is
/// an empty space, never an error.
pub struct Fonts {
    roman: std::sync::Arc<[u8]>,
    italic: std::sync::Arc<[u8]>,
    faces: Vec<(FaceKey, Font)>,
    raster_target: Option<((u32, u32), f64)>,
    advances: std::collections::HashMap<Box<str>, (TextStyle, f32)>,
    lang: super::text::UiLang,
    /// The system's faces, read the first time a character falls back.
    catalog: Option<rpv_text::catalog::Catalog>,
    /// The system face chosen for each character that fell back; `None` when none covers it.
    fallback: std::collections::HashMap<char, Option<rpv_text::catalog::FaceRef>>,
    /// The face of each family a style names, by weight and italic; `None` when the system
    /// lacks it.
    families:
        std::collections::HashMap<(&'static str, u16, bool), Option<rpv_text::catalog::FaceRef>>,
}

impl Fonts {
    /// Uses `override_font` (the `--text-font` option) for every style when it can be read;
    /// otherwise the bundled Newsreader.
    pub fn new(override_font: Option<&Path>) -> Self {
        let (roman, italic) = match override_font.map(|path| (path, std::fs::read(path))) {
            Some((_, Ok(data))) => {
                let data: std::sync::Arc<[u8]> = data.into();
                (data.clone(), data)
            }
            Some((path, Err(e))) => {
                eprintln!("rpv: interface: {}: {e}", path.display());
                (NEWSREADER.into(), NEWSREADER_ITALIC.into())
            }
            None => (NEWSREADER.into(), NEWSREADER_ITALIC.into()),
        };
        Self {
            roman,
            italic,
            faces: Vec::new(),
            raster_target: None,
            advances: Default::default(),
            lang: super::text::UiLang::from_env(),
            catalog: None,
            fallback: Default::default(),
            families: Default::default(),
        }
    }
    /// The interface language, which orders the system faces a character falls back to.
    pub fn set_lang(&mut self, lang: super::text::UiLang) {
        if lang != self.lang {
            self.lang = lang;
            self.fallback.clear();
            self.advances.clear();
        }
    }
    pub fn lang(&self) -> super::text::UiLang {
        self.lang
    }
    fn face(&mut self, style: &TextStyle) -> Result<usize, String> {
        self.instance(style, None)
    }
    /// The rasterizer for `style` in the interface typeface, or in the system face `system`.
    fn instance(
        &mut self,
        style: &TextStyle,
        system: Option<&rpv_text::catalog::FaceRef>,
    ) -> Result<usize, String> {
        let (italic, weight, opsz) = style.key();
        let key = (system.map(|f| f.order), italic, weight, opsz);
        if let Some(index) = self.faces.iter().position(|(k, _)| *k == key) {
            return Ok(index);
        }
        let font = match system {
            None if style.italic => Font::new(self.italic.clone())?,
            None => Font::new(self.roman.clone())?,
            Some(face) => {
                // Instances of one file share its bytes (a CJK collection is 57 MB).
                let shared = self
                    .faces
                    .iter()
                    .find(|(k, _)| k.0 == Some(face.order))
                    .map(|(_, f)| f.data());
                let data = match shared {
                    Some(data) => data,
                    None => self
                        .catalog
                        .as_ref()
                        .and_then(|c| c.face_data(face))
                        .ok_or("system font unreadable")?,
                };
                Font::new_face(data, face.index)?
            }
        };
        // A frame stacks the atlas of every face it uses, under 4096 rows: the page of
        // subtitle looks uses dozens of faces, most for a word or two.
        let mut font = font.with_atlas_rows(32);
        // Axes a face lacks are ignored: a CJK face takes the weight, not the optical size.
        font.set_variations(&[("wght", style.weight), ("opsz", f32::from_bits(opsz))]);
        font.set_features(&[(*b"lnum", 1), (*b"tnum", 1)]);
        font.set_lossy(true);
        self.faces.push((key, font));
        Ok(self.faces.len() - 1)
    }
    /// The system face for `c`: the language's CJK families first, then any face that covers
    /// it.
    fn system_face(&mut self, c: char, style: &TextStyle) -> Option<rpv_text::catalog::FaceRef> {
        if let Some(found) = self.fallback.get(&c) {
            return found.clone();
        }
        let catalog = self
            .catalog
            .get_or_insert_with(|| rpv_text::catalog::Catalog::discover(&[], None));
        let weight = style.weight.round().clamp(100.0, 900.0) as u16;
        // `select` takes any covering face when the family is missing: ask only for the
        // families present, and keep a face only when it is the one asked for.
        let found = self
            .lang
            .cjk_families()
            .into_iter()
            .filter(|family| catalog.has_family(family))
            .find_map(|family| {
                catalog
                    .select(family, weight, style.italic, c)
                    .filter(|f| f.family.eq_ignore_ascii_case(family))
            })
            .or_else(|| catalog.select("", weight, style.italic, c));
        self.fallback.insert(c, found.clone());
        found
    }
    /// The system face of the family `style` names, at its weight and slant.
    fn family_face(&mut self, style: &TextStyle) -> Option<rpv_text::catalog::FaceRef> {
        let family = style.family?;
        let weight = style.weight.round().clamp(100.0, 900.0) as u16;
        let key = (family, weight, style.italic);
        if let Some(found) = self.families.get(&key) {
            return found.clone();
        }
        let catalog = self
            .catalog
            .get_or_insert_with(|| rpv_text::catalog::Catalog::discover(&[], None));
        // `select` takes any covering face when the family is missing: keep only its own.
        let found = catalog
            .select(family, weight, style.italic, 'a')
            .filter(|f| f.family.eq_ignore_ascii_case(family));
        self.families.insert(key, found.clone());
        found
    }
    /// Glyphs already carry their exact pixel size. Retain small atlases when
    /// the window changes, retiring only large ones between canvases. The
    /// episode number alone can fill a face with dozens of different sizes.
    pub(super) fn begin_frame(&mut self, screen: (u32, u32), scale: f64) {
        self.trim_system_faces();
        let target = (screen, scale);
        if self.raster_target != Some(target) {
            self.faces
                .retain(|(_, font)| font.atlas.height < ATLAS_ROWS / 4);
            self.raster_target = Some(target);
        }
    }

    pub(super) fn discard_rasters(&mut self) {
        self.faces.clear();
        self.advances.clear();
    }

    /// Drop system faces first when scrolling through a large font list.
    /// Call only between frames, when no canvas holds face indices.
    pub fn trim_system_faces(&mut self) {
        if self.faces.len() > MAX_CACHED_FACES {
            self.faces.retain(|(k, _)| k.0.is_none());
            // Variable optical sizes also create distinct bundled faces.
            if self.faces.len() > MAX_CACHED_FACES {
                self.faces.clear();
            }
        }
    }
    fn invalidate_system_face(&mut self, face: usize, style: &TextStyle) -> bool {
        let Some(order) = self.faces.get(face).and_then(|(k, _)| k.0) else {
            return false;
        };
        self.advances.clear();
        if let Some(family) = style.family {
            let weight = style.weight.round().clamp(100.0, 900.0) as u16;
            if self
                .families
                .get(&(family, weight, style.italic))
                .is_some_and(|v| v.as_ref().is_some_and(|f| f.order == order))
            {
                self.families.insert((family, weight, style.italic), None);
            }
        }
        for val in self.fallback.values_mut() {
            if val.as_ref().is_some_and(|f| f.order == order) {
                *val = None;
            }
        }
        true
    }
    /// `text` cut into runs of one rasterizer each: the interface typeface (or the family the
    /// style names), or a system face for the characters it lacks. Spaces stay in the run
    /// they follow.
    fn runs<'t>(
        &mut self,
        style: &TextStyle,
        text: &'t str,
    ) -> Result<Vec<(usize, &'t str)>, String> {
        let own = match self.family_face(style) {
            Some(face) => match self.instance(style, Some(&face)) {
                Ok(idx) => idx,
                Err(e) => {
                    eprintln!("rpv: fonte {:?}: {e}", style.family);
                    self.advances.clear();
                    if let Some(family) = style.family {
                        let weight = style.weight.round().clamp(100.0, 900.0) as u16;
                        self.families.insert((family, weight, style.italic), None);
                    }
                    self.face(style)?
                }
            },
            None => self.face(style)?,
        };
        // Each run's face and the byte it starts at.
        let mut starts: Vec<(usize, usize)> = Vec::new();
        for (i, c) in text.char_indices() {
            let face = if c.is_whitespace() || c.is_control() {
                starts.last().map_or(own, |r| r.0)
            } else if self.faces[own].1.covers(c) {
                own
            } else {
                match self.system_face(c, style) {
                    Some(system) => match self.instance(style, Some(&system)) {
                        Ok(idx) => idx,
                        Err(e) => {
                            eprintln!("rpv: fonte fallback '{}': {e}", c);
                            self.advances.clear();
                            self.fallback.insert(c, None);
                            own
                        }
                    },
                    // Nothing covers it: the typeface lays it out as an empty space.
                    None => own,
                }
            };
            if starts.last().is_none_or(|r| r.0 != face) {
                starts.push((face, i));
            }
        }
        let ends = starts.iter().skip(1).map(|r| r.1).chain([text.len()]);
        Ok(starts
            .iter()
            .zip(ends)
            .map(|(&(face, start), end)| (face, &text[start..end]))
            .collect())
    }
    /// Advance width of `text`, in pixels.
    pub fn width(&mut self, style: &TextStyle, text: &str) -> Result<i32, String> {
        Ok(self.advance(style, text, 0.0)?.abs().ceil() as i32)
    }
    /// Exact advance of `text` with `tracking` pixels added after every character, like CSS
    /// `letter-spacing`.
    pub fn advance(&mut self, style: &TextStyle, text: &str, tracking: f32) -> Result<f32, String> {
        // fit() often measures the same prefixes on successive layouts. Cache
        // their shaped advances, never glyph indices or the chosen line break.
        let cacheable = text.len() <= MAX_MEASURED_BYTES;
        let spacing = tracking * text.chars().count() as f32;
        if cacheable
            && let Some((previous, advance)) = self.advances.get(text)
            && previous == style
        {
            return Ok(advance + spacing);
        }
        let mut advance = 0.0;
        for (face, run) in self.runs(style, text)? {
            let layout = match self.faces[face].1.layout(run, style.size) {
                Ok(layout) => layout,
                Err(e) if e != GLYPH_ATLAS_FULL && self.invalidate_system_face(face, style) => {
                    eprintln!("rpv: fonte {:?}: {e}", style.family);
                    let fallback = self.face(style)?;
                    self.faces[fallback].1.layout(run, style.size)?
                }
                Err(e) => return Err(e),
            };
            advance += layout.advance;
        }
        if cacheable {
            if let Some(entry) = self.advances.get_mut(text) {
                *entry = (*style, advance);
            } else {
                if self.advances.len() >= MAX_ADVANCES {
                    self.advances.clear();
                }
                self.advances.insert(text.into(), (*style, advance));
            }
        }
        Ok(advance + spacing)
    }
}

enum Item {
    Shape(Shape),
    Glyph { source: Source, words: [u32; 8] },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Glyphs,
    Icons,
    Pictures,
}

/// Draw list for one overlay, in painting order.
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    layer: u32,
    items: Vec<(u32, Item)>,
    glyphs: Vec<u8>,
    glyph_shelf: (u32, u32, u32),
    #[allow(clippy::type_complexity)]
    glyph_map: std::collections::HashMap<(usize, u32, u32, u32, u32), (u32, u32)>,
    icons: Vec<u8>,
    shelf: (u32, u32, u32),
    pictures: Vec<u32>,
    picture_shelf: (u32, u32, u32),
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            layer: LAYER_STATIC,
            items: Vec::new(),
            glyphs: Vec::new(),
            glyph_shelf: (0, 0, 0),
            glyph_map: std::collections::HashMap::new(),
            icons: Vec::new(),
            shelf: (0, 0, 0),
            pictures: Vec::new(),
            picture_shelf: (0, 0, 0),
        }
    }
    pub fn set_layer(&mut self, layer: u32) {
        self.layer = layer & 3;
    }
    pub fn shape(&mut self, shape: Shape) {
        if shape.rect.w > 0 && shape.rect.h > 0 {
            self.items.push((self.layer, Item::Shape(shape)));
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
        let mut pen = 0.0;
        for (face, run) in fonts.runs(style, text)? {
            pen += self.run(fonts, face, style, run, x as f32 + pen, baseline, 0)?;
        }
        Ok(pen.abs().ceil() as i32)
    }
    /// Sets `text` in one rasterizer with its pen at `x`; returns the exact advance.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        fonts: &mut Fonts,
        face: usize,
        style: &TextStyle,
        text: &str,
        x: f32,
        baseline: i32,
        shadow: u8,
    ) -> Result<f32, String> {
        let (face, layout) = match fonts.faces[face].1.layout(text, style.size) {
            Ok(layout) => (face, layout),
            Err(e) if e != GLYPH_ATLAS_FULL && fonts.invalidate_system_face(face, style) => {
                eprintln!("rpv: fonte {:?}: {e}", style.family);
                let fallback = fonts.face(style)?;
                let layout = fonts.faces[fallback].1.layout(text, style.size)?;
                (fallback, layout)
            }
            Err(e) => return Err(e),
        };
        let x = x.round() as i32;
        for q in layout.quads {
            let (sx, sy) = if q.width == 0 || q.height == 0 {
                (0, 0)
            } else {
                let key = (face, q.atlas_x, q.atlas_y, q.width, q.height);
                if let Some(&pos) = self.glyph_map.get(&key) {
                    pos
                } else {
                    let (mut sx, mut sy, mut row) = self.glyph_shelf;
                    if sx + q.width > ATLAS_WIDTH {
                        (sx, sy, row) = (0, sy + row, 0);
                    }
                    if q.width > ATLAS_WIDTH || sy + q.height > ATLAS_ROWS {
                        // This frame alone is too large. Retrying with fresh faces cannot help.
                        return Err("interface glyph atlas full".into());
                    }
                    let rows = ((sy + q.height) * ATLAS_WIDTH) as usize;
                    if self.glyphs.len() < rows {
                        self.glyphs.resize(rows, 0);
                    }
                    let src = &fonts.faces[face].1.atlas;
                    for r in 0..q.height {
                        let from = ((q.atlas_y + r) * src.width + q.atlas_x) as usize;
                        let to = ((sy + r) * ATLAS_WIDTH + sx) as usize;
                        self.glyphs[to..to + q.width as usize]
                            .copy_from_slice(&src.alpha[from..from + q.width as usize]);
                    }
                    self.glyph_shelf = (sx + q.width, sy, row.max(q.height));
                    self.glyph_map.insert(key, (sx, sy));
                    (sx, sy)
                }
            };
            self.items.push((
                self.layer,
                Item::Glyph {
                    source: Source::Glyphs,
                    words: [
                        (q.x + x) as u32,
                        (q.y + baseline) as u32,
                        q.width,
                        q.height,
                        sx,
                        sy,
                        style.color,
                        KIND_GLYPH | (u32::from(shadow) << 8),
                    ],
                },
            ));
        }
        Ok(layout.advance)
    }
    /// Like [`Canvas::text`], with `tracking` pixels after each character (CSS `letter-spacing`)
    /// and an optional 1 px dark drop shadow (`0` = none).
    #[allow(clippy::too_many_arguments)]
    pub fn tracked_text(
        &mut self,
        fonts: &mut Fonts,
        style: &TextStyle,
        text: &str,
        x: f32,
        baseline: i32,
        tracking: f32,
    ) -> Result<f32, String> {
        self.tracked_text_with_shadow(fonts, style, text, x, baseline, tracking, 0)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn tracked_text_with_shadow(
        &mut self,
        fonts: &mut Fonts,
        style: &TextStyle,
        text: &str,
        x: f32,
        baseline: i32,
        tracking: f32,
        shadow: u8,
    ) -> Result<f32, String> {
        let runs = fonts.runs(style, text)?;
        if tracking == 0.0 {
            // The pen starts on a whole pixel, as a single `text` call puts it.
            let mut pen = x.round();
            for (face, run) in runs {
                pen += self.run(fonts, face, style, run, pen, baseline, shadow)?;
            }
            return Ok(pen - x.round());
        }
        // Each character where its shaped run puts it, kerning included, plus the tracking
        // before it: the advance of the run up to and with it, less its own advance.
        let mut pen = x;
        for (mut face, run) in runs {
            if let Err(e) = fonts.faces[face].1.layout(run, style.size) {
                if e == GLYPH_ATLAS_FULL || !fonts.invalidate_system_face(face, style) {
                    return Err(e);
                }
                face = fonts.face(style)?;
            }
            let start = pen;
            for (n, (i, c)) in run.char_indices().enumerate() {
                let end = i + c.len_utf8();
                let font = &mut fonts.faces[face].1;
                let own = font.layout(&run[i..end], style.size)?.advance;
                let at = font.layout(&run[..end], style.size)?.advance - own;
                let here = start + at + tracking * n as f32;
                self.run(fonts, face, style, &run[i..end], here, baseline, shadow)?;
                pen = here + own + tracking;
            }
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
        self.icon_with_shadow(path, x, y, size, stroke, color, 0)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn icon_with_shadow(
        &mut self,
        path: &str,
        x: i32,
        y: i32,
        size: u32,
        stroke: f32,
        color: u32,
        shadow: u8,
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
        self.items.push((
            self.layer,
            Item::Glyph {
                source: Source::Icons,
                words: [
                    x as u32,
                    y as u32,
                    mask.w,
                    mask.h,
                    sx,
                    sy,
                    color,
                    KIND_GLYPH | (u32::from(shadow) << 8),
                ],
            },
        ));
        self.shelf = (sx + mask.w, sy, row.max(mask.h));
        Ok(())
    }
    /// Draws `picture` into `rect`, its corners rounded by `radius` pixels.
    pub fn picture(&mut self, picture: &Picture, rect: Rect, radius: f32) -> Result<(), String> {
        let (w, h) = (rect.w, rect.h);
        if w == 0 || h == 0 || picture.width == 0 || picture.height == 0 {
            return Ok(());
        }
        let (mut sx, mut sy, mut row) = self.picture_shelf;
        if sx + w > ATLAS_WIDTH {
            (sx, sy, row) = (0, sy + row, 0);
        }
        if w > ATLAS_WIDTH || sy + h > ATLAS_ROWS {
            return Err("picture atlas full".into());
        }
        let rows = ((sy + h) * ATLAS_WIDTH) as usize;
        if self.pictures.len() < rows {
            self.pictures.resize(rows, 0);
        }
        for (r, line) in picture.scaled(w, h).chunks(w as usize).enumerate() {
            let to = ((sy + r as u32) * ATLAS_WIDTH + sx) as usize;
            self.pictures[to..to + w as usize].copy_from_slice(line);
        }
        let radius = radius.round().clamp(0.0, 255.0) as u32;
        self.items.push((
            self.layer,
            Item::Glyph {
                source: Source::Pictures,
                words: [
                    rect.x as u32,
                    rect.y as u32,
                    w,
                    h,
                    sx,
                    sy,
                    white(1.0),
                    KIND_PICTURE | (radius << 8),
                ],
            },
        ));
        self.picture_shelf = (sx + w, sy, row.max(h));
        Ok(())
    }
    /// The OSD words: items in painting order, then the 4x-packed glyph/icon and RGBA atlases
    /// stacked in 256-word (`ATLAS_WIDTH / 4`) strips.
    pub fn pack(&self, _fonts: &Fonts) -> Result<Vec<u32>, String> {
        let mut sources: Vec<Source> = self
            .items
            .iter()
            .filter_map(|(_, i)| match i {
                Item::Glyph { source, .. } => Some(*source),
                Item::Shape(_) => None,
            })
            .collect();
        sources.sort();
        sources.dedup();
        let strips_for = |s: &Source| match s {
            Source::Glyphs => self.glyphs.len() as u32 / ATLAS_WIDTH,
            Source::Icons => self.icons.len() as u32 / ATLAS_WIDTH,
            Source::Pictures => (self.pictures.len() as u32 / ATLAS_WIDTH) * 4,
        };
        let mut offsets = Vec::with_capacity(sources.len());
        let mut strips = 0;
        for source in &sources {
            offsets.push((*source, strips));
            strips += strips_for(source);
        }
        if strips > ATLAS_ROWS * 4 {
            let strip_list: Vec<u32> = sources.iter().map(strips_for).collect();
            return Err(format!(
                "interface atlas exceeds strip limit: {strip_list:?}"
            ));
        }
        let strip_words = (ATLAS_WIDTH / 4) as usize;
        let mut words =
            Vec::with_capacity(2 + 8 * self.items.len() + strips as usize * strip_words);
        words.extend([ATLAS_WIDTH, self.items.len() as u32]);
        for (layer, item) in &self.items {
            let layer_bits = (layer & 3) << 24;
            match item {
                Item::Shape(shape) => {
                    let mut w = shape.words();
                    w[7] = (w[7] & !(3 << 24)) | layer_bits;
                    words.extend(w);
                }
                Item::Glyph { source, words: w } => {
                    let offset = offsets.iter().find(|(s, _)| s == source).unwrap().1;
                    let mut w = *w;
                    w[5] = match source {
                        Source::Pictures => offset + w[5] * 4,
                        Source::Glyphs | Source::Icons => offset + w[5],
                    };
                    w[7] = (w[7] & !(3 << 24)) | layer_bits;
                    words.extend(w);
                }
            }
        }
        let extend_packed = |out: &mut Vec<u32>, alpha: &[u8]| {
            for c in alpha.as_chunks::<4>().0 {
                out.push(u32::from_le_bytes(*c));
            }
        };
        for source in &sources {
            match source {
                Source::Glyphs => extend_packed(&mut words, &self.glyphs),
                Source::Icons => extend_packed(&mut words, &self.icons),
                Source::Pictures => words.extend_from_slice(&self.pictures),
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
            DrawItem::Layer(layer) => canvas.set_layer(*layer),
            DrawItem::Shape(shape) => canvas.shape(*shape),
            DrawItem::Text {
                style,
                text,
                x,
                baseline,
                tracking,
                shadow,
            } => {
                canvas.tracked_text_with_shadow(
                    fonts, style, text, *x, *baseline, *tracking, *shadow,
                )?;
            }
            DrawItem::Icon {
                path,
                x,
                y,
                size,
                stroke,
                color,
                shadow,
            } => canvas.icon_with_shadow(path, *x, *y, *size, *stroke, *color, *shadow)?,
            DrawItem::Picture {
                picture,
                rect,
                radius,
            } => canvas.picture(picture, *rect, *radius)?,
        }
    }
    canvas.pack(fonts)
}

/// One OSD word list drawing `above` over `below`: items in order, atlases stacked.
pub fn merge(below: &[u32], above: &[u32]) -> Result<Vec<u32>, String> {
    let strip_words = (ATLAS_WIDTH / 4) as usize;
    let parts = |w: &[u32]| -> Result<(usize, usize), String> {
        if w.len() < 2 || w[0] != ATLAS_WIDTH {
            return Err("OSD words of another atlas width".into());
        }
        let end = 2 + 8 * w[1] as usize;
        if end > w.len() || !(w.len() - end).is_multiple_of(strip_words) {
            return Err("malformed OSD words".into());
        }
        Ok((w[1] as usize, end))
    };
    let (count_below, items_below) = parts(below)?;
    let (count_above, items_above) = parts(above)?;
    let strips_below = ((below.len() - items_below) / strip_words) as u32;
    if strips_below as usize + (above.len() - items_above) / strip_words > (ATLAS_ROWS * 4) as usize
    {
        return Err("interface atlas exceeds strip limit".into());
    }
    let mut words = Vec::with_capacity(below.len() + above.len());
    words.extend([ATLAS_WIDTH, (count_below + count_above) as u32]);
    words.extend_from_slice(&below[2..items_below]);
    for item in above[2..items_above].as_chunks::<8>().0 {
        let mut item = *item;
        // Glyph and picture kinds read the atlas at word 5 (in strips); shapes keep their radius there.
        if matches!(item[7] & 255, 0 | 3 | 4) {
            item[5] += strips_below;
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
                flags: 0,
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
    fn shapes_pack_their_kind_and_their_stroke() {
        let rect = Rect {
            x: 1,
            y: 2,
            w: 30,
            h: 30,
        };
        let full = Shape::solid(rect, 15.0, 7).words();
        assert_eq!((full[7] & 0xff, full[5] >> 22), (KIND_SHAPE, 0));
        let ring = Shape::ring(rect, 15.0, 2.5, 7).words();
        assert_eq!((ring[5] & 0xffff, ring[5] >> 22), (15 * 16, 40));
        let shade = Shape {
            flags: SHAPE_SHADE,
            ..Shape::solid(rect, 0.0, 7)
        };
        assert_eq!(shade.words()[7] & 0xff, KIND_SHADE);
    }

    #[test]
    fn a_one_pixel_resize_reuses_small_glyph_atlases() {
        let mut fonts = Fonts::new(None);
        let style = TextStyle::new(24.0, 400.0, white(1.0));
        fonts.begin_frame((1280, 720), 1.5);
        fonts.width(&style, "12").unwrap();
        let face = fonts.face(&style).unwrap();
        let raster = fonts.faces[face].1.atlas.alpha.clone();
        assert!(raster.iter().any(|&a| a != 0));
        fonts.begin_frame((1281, 720), 1.5);
        assert_eq!(fonts.faces.len(), 1);
        assert!(fonts.faces[face].1.atlas.alpha == raster);
    }

    #[test]
    fn measured_widths_keep_exact_style_and_tracking_and_stay_bounded() {
        use crate::ui::UiLang;
        let mut fonts = Fonts::new(None);
        fonts.set_lang(UiLang::Pt);
        let text = "Afição…";
        let regular = TextStyle::new(28.0, 400.0, white(1.0));
        for style in [
            regular,
            regular.italic(),
            regular.opsz(14.0),
            TextStyle::new(28.25, 600.0, white(1.0)),
            regular,
        ] {
            let mut fresh = Fonts::new(None);
            let width = fresh.advance(&style, text, 0.0).unwrap();
            assert_eq!(fonts.advance(&style, text, 0.0).unwrap(), width);
            assert_eq!(
                fonts.advance(&style, text, -0.5).unwrap(),
                width - 0.5 * text.chars().count() as f32
            );
        }
        assert_eq!(fonts.advances.len(), 1);
        fonts.set_lang(UiLang::Ja);
        assert!(fonts.advances.is_empty());
        fonts
            .width(&regular, &"A".repeat(MAX_MEASURED_BYTES + 1))
            .unwrap();
        assert!(fonts.advances.is_empty());
        for n in 0..=MAX_ADVANCES {
            fonts.width(&regular, &format!("Title {n}")).unwrap();
        }
        assert!(fonts.advances.len() <= MAX_ADVANCES);
    }

    #[test]
    fn full_atlas_recovers_before_publishing_the_frame() {
        use crate::ui::{Screen, draw};
        let screen = (2560, 1440);
        let (state, data, _) = Screen::Inicio.fixture(screen).unwrap();
        let mut fonts = Fonts::new(None);
        fonts.begin_frame(screen, data.scale_factor);
        let style = TextStyle::new(236.0, 330.0, white(1.0)).opsz(72.0);
        let face = fonts.face(&style).unwrap();
        // Fill the same face used by the episode number without caching its digits.
        let font = &mut fonts.faces[face].1;
        assert!((0..100).any(|n| font.layout("WM", 310.0 + n as f32).is_err()));
        assert_eq!(
            font.layout("18", 236.0).err().as_deref(),
            Some(GLYPH_ATLAS_FULL)
        );
        let got = draw(&state, &data, screen, &mut fonts).unwrap();
        let fresh = draw(&state, &data, screen, &mut Fonts::new(None)).unwrap();
        assert_eq!(got.1, fresh.1);
        assert!(got.0 == fresh.0);
    }

    #[test]
    fn a_picture_is_redrawn_at_its_card_size_and_packed_with_its_colors() {
        // Left half red, right half blue, 4 x 2.
        let rgb: Vec<u8> = (0..8)
            .flat_map(|i| if i % 4 < 2 { [255, 0, 0] } else { [0, 0, 255] })
            .collect();
        let picture = Picture::from_rgb(4, 2, &rgb).unwrap();
        assert!(Picture::from_rgb(4, 2, &rgb[3..]).is_none());
        let scaled = picture.scaled(8, 4);
        assert_eq!(scaled[0], rgba(255, 0, 0, 1.0));
        assert_eq!(scaled[7], rgba(0, 0, 255, 1.0));
        let mut canvas = Canvas::new(100, 100);
        let rect = Rect {
            x: 10,
            y: 20,
            w: 8,
            h: 4,
        };
        canvas.picture(&picture, rect, 3.0).unwrap();
        let fonts = Fonts::new(None);
        let words = canvas.pack(&fonts).unwrap();
        let item = &words[2..10];
        assert_eq!(&item[..4], &[10, 20, 8, 4]);
        assert_eq!(item[7], KIND_PICTURE | (3 << 8));
        let atlas = &words[10..];
        assert_eq!(atlas.len(), (ATLAS_WIDTH * 4) as usize);
        assert_eq!(atlas[0], rgba(255, 0, 0, 1.0));
        assert_eq!(atlas[ATLAS_WIDTH as usize + 7], rgba(0, 0, 255, 1.0));
        // The overlay's cache key names the picture by its size and digest, not its pixels.
        assert!(format!("{picture:?}").starts_with("Picture(4x2 "));
    }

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
            flags: 0,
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
            .map(|(_, i)| match i {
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
            words[start..]
                .iter()
                .map(|&w| w.to_le_bytes().into_iter().map(u64::from).sum::<u64>())
                .sum::<u64>()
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

    fn glyphs(canvas: &Canvas) -> usize {
        canvas
            .items
            .iter()
            .filter(|(_, i)| matches!(i, Item::Glyph { .. }))
            .count()
    }

    #[test]
    fn japanese_and_chinese_titles_fall_back_to_their_system_face_by_language() {
        use crate::ui::text::UiLang;
        let style = TextStyle::new(44.0, 500.0, white(1.0));
        for (lang, title, han, preferred) in [
            (UiLang::Ja, "ぼくらの 18 · 現実", '現', "Noto Serif CJK JP"),
            (UiLang::Zh, "我们的 18 · 现实", '现', "Noto Serif CJK SC"),
        ] {
            assert_eq!(lang.cjk_families()[0], preferred);
            let mut fonts = Fonts::new(None);
            fonts.set_lang(lang);
            let mut canvas = Canvas::new(1280, 720);
            let width = canvas.text(&mut fonts, &style, title, 10, 100).unwrap();
            // Every character but the spaces drew ink, in the Latin face or the CJK one.
            // Some CJK faces (such as Windows Yu Gothic UI) decompose voiced kana like
            // `ぼ` into base + dakuten glyphs, so shaped quads can outnumber characters.
            let inked = title.chars().filter(|c| !c.is_whitespace()).count();
            assert!(
                glyphs(&canvas) >= inked,
                "{title}: drew {} glyphs for {inked} non-whitespace characters",
                glyphs(&canvas)
            );
            assert_eq!(width, fonts.width(&style, title).unwrap(), "{title}");
            // Check language preference among installed faces. Windows often
            // provides Meiryo or YaHei instead of Noto.
            let catalog = fonts.catalog.as_ref().unwrap();
            let expected = lang
                .cjk_families()
                .into_iter()
                .find_map(|family| {
                    catalog
                        .select(family, 500, false, han)
                        .filter(|face| face.family.eq_ignore_ascii_case(family))
                })
                .or_else(|| catalog.select("", 500, false, han))
                .expect("a system font covering the title");
            let chosen = fonts.fallback[&han].as_ref().unwrap();
            assert_eq!(chosen.family, expected.family, "{title}");
            // The digits stay in Newsreader with its tabular figures.
            assert!(fonts.faces.iter().any(|(k, _)| k.0.is_none()));
            canvas.pack(&fonts).unwrap();
            for c in title.chars().filter(|c| !c.is_whitespace()) {
                let mut one = Canvas::new(1280, 720);
                let mut buf = [0u8; 4];
                one.text(&mut fonts, &style, c.encode_utf8(&mut buf), 10, 100)
                    .unwrap();
                assert!(glyphs(&one) >= 1, "{title}: character '{c}' drew no ink");
            }
            // Tracked text measures and draws the same advance across the runs.
            let measured = fonts.advance(&style, title, 3.0).unwrap();
            let drawn = Canvas::new(1280, 720)
                .tracked_text(&mut fonts, &style, title, 10.0, 100, 3.0)
                .unwrap();
            assert!((measured - drawn).abs() < 0.01, "{measured} {drawn}");
        }
    }

    #[test]
    fn a_character_no_face_covers_is_an_empty_space_not_an_error() {
        let style = TextStyle::new(44.0, 400.0, white(1.0));
        let mut fonts = Fonts::new(None);
        let mut canvas = Canvas::new(640, 360);
        // Some system fonts map U+FFFF to a glyph.
        let missing = ['\u{10FFFF}', '\u{10FFFE}', '\u{FDD0}']
            .into_iter()
            .find(|&c| fonts.system_face(c, &style).is_none())
            .expect("a noncharacter without a system glyph");
        let text = format!("A{missing}B");
        let width = canvas.text(&mut fonts, &style, &text, 0, 100).unwrap();
        assert_eq!(glyphs(&canvas), 2);
        assert!(width >= fonts.width(&style, "AB").unwrap());
        canvas.pack(&fonts).unwrap();
    }

    #[test]
    fn packed_atlas_merge_preserves_glyph_icon_and_picture_addressing() {
        let mut fonts = Fonts::new(None);
        let style = TextStyle::new(24.0, 400.0, white(1.0));
        let mut sub_canvas = Canvas::new(640, 360);
        sub_canvas.text(&mut fonts, &style, "Ab", 10, 300).unwrap();
        let mut sub_words = sub_canvas.pack(&fonts).unwrap();
        // Force subtitle kind 0 on the subtitle glyphs as Catalog::pack produces.
        let sub_count = sub_words[1] as usize;
        for q in 0..sub_count {
            sub_words[2 + q * 8 + 7] = 0;
        }

        let mut ui_canvas = Canvas::new(640, 360);
        ui_canvas.text(&mut fonts, &style, "Cd", 20, 100).unwrap();
        ui_canvas
            .icon(crate::ui::icons::PLAY, 40, 40, 24, 2.0, white(1.0))
            .unwrap();
        let rgb: Vec<u8> = [255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]
            .into_iter()
            .collect();
        let picture = Picture::from_rgb(2, 2, &rgb).unwrap();
        let s1 = picture.scaled(4, 4);
        let s2 = picture.scaled(4, 4);
        assert!(std::sync::Arc::ptr_eq(&s1, &s2));
        ui_canvas
            .picture(
                &picture,
                Rect {
                    x: 80,
                    y: 80,
                    w: 4,
                    h: 4,
                },
                0.0,
            )
            .unwrap();
        let ui_words = ui_canvas.pack(&fonts).unwrap();
        let merged = merge(&sub_words, &ui_words).unwrap();

        let total_items = merged[1] as usize;
        assert_eq!(total_items, sub_count + ui_words[1] as usize);
        let atlas = &merged[2 + 8 * total_items..];
        let strip = (merged[0] >> 2) as usize;
        let read_coverage = |q_idx: usize, lx: usize, ly: usize| -> u8 {
            let q = &merged[2 + q_idx * 8..10 + q_idx * 8];
            let ax = q[4] as usize + lx;
            let ay = q[5] as usize + ly;
            let word = atlas[ay * strip + (ax >> 2)];
            ((word >> ((ax & 3) * 8)) & 255) as u8
        };
        let read_rgba = |q_idx: usize, lx: usize, ly: usize| -> u32 {
            let q = &merged[2 + q_idx * 8..10 + q_idx * 8];
            atlas[q[5] as usize * strip + ly * merged[0] as usize + q[4] as usize + lx]
        };

        // Subtitle (kind 0), UI glyphs & icon (kind 3), and Picture (kind 4) all unpack cleanly.
        let mut kind0_ink = 0u64;
        let mut kind3_ink = 0u64;
        let mut seen_pic = false;
        for q_idx in 0..total_items {
            let q = &merged[2 + q_idx * 8..10 + q_idx * 8];
            match q[7] & 255 {
                0 => {
                    for ly in 0..q[3] as usize {
                        for lx in 0..q[2] as usize {
                            kind0_ink += u64::from(read_coverage(q_idx, lx, ly));
                        }
                    }
                }
                3 => {
                    for ly in 0..q[3] as usize {
                        for lx in 0..q[2] as usize {
                            kind3_ink += u64::from(read_coverage(q_idx, lx, ly));
                        }
                    }
                }
                4 => {
                    seen_pic = true;
                    assert_eq!(read_rgba(q_idx, 0, 0), rgba(255, 0, 0, 1.0));
                    assert_eq!(read_rgba(q_idx, 3, 3), rgba(255, 255, 0, 1.0));
                }
                other => panic!("unexpected kind {other}"),
            }
        }
        assert!(kind0_ink > 0 && kind3_ink > 0 && seen_pic);
    }
}
