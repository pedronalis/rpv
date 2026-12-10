//! Text in the installer: Newsreader (the player's own face) for Latin, the system's CJK serif for
//! the rest, laid out at the window's scale and placed on the browser's line boxes, so the window
//! matches the approved mock.

use rpv_text::{Atlas, Font, Quad};
use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider};
use std::collections::HashMap;
use std::sync::Arc;

static LATIN: &[u8] = include_bytes!("../../rpv/assets/fonts/Newsreader-VF.ttf");
static ITALIC: &[u8] = include_bytes!("../../rpv/assets/fonts/Newsreader-Italic-VF.ttf");

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Family {
    Latin,
    Italic,
    Jp,
    Sc,
}

/// Ascent, descent and line gap over the em, as the browser reads them.
#[derive(Clone, Copy, Debug)]
struct Metrics {
    ascent: f32,
    descent: f32,
    gap: f32,
}

fn metrics(data: &[u8], face: u32) -> Option<Metrics> {
    let font = FontRef::from_index(data, face).ok()?;
    let m = font.metrics(Size::unscaled(), LocationRef::default());
    let em = f32::from(m.units_per_em.max(1));
    Some(Metrics {
        ascent: m.ascent / em,
        descent: -m.descent / em,
        gap: m.leading / em,
    })
}

#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    /// CSS px.
    pub size: f32,
    pub weight: f32,
    /// `opsz`; the size itself when `None`, as the browser's automatic optical sizing does.
    pub opsz: Option<f32>,
    pub italic: bool,
    /// Han from the Simplified Chinese face instead of the Japanese one.
    pub sc: bool,
    /// Letter spacing, CSS px.
    pub tracking: f32,
}

impl Style {
    pub const fn new(size: f32) -> Self {
        Self {
            size,
            weight: 400.0,
            opsz: None,
            italic: false,
            sc: false,
            tracking: 0.0,
        }
    }
    pub const fn sc(mut self, sc: bool) -> Self {
        self.sc = sc;
        self
    }
}

#[derive(Clone)]
pub struct Piece {
    pub face: usize,
    /// Pen offset in device px.
    pub x: f32,
    pub quads: Vec<Quad>,
    /// Slanted on screen: the italic a CJK face lacks, synthesized as the browser does.
    pub shear: bool,
}

#[derive(Clone)]
pub struct Run {
    pub pieces: Vec<Piece>,
    /// Advance, CSS px.
    pub width: f32,
    size: f32,
    primary: Metrics,
    /// The `line-height: normal` box over and under the baseline, CSS px: every face used counts.
    above: f32,
    below: f32,
}

impl Run {
    /// Baseline in a line box `line` px tall from `top`: with a set line height only the
    /// primary face counts, as in the browser.
    pub fn baseline_in(&self, top: f32, line: f32) -> f32 {
        let m = self.primary;
        top + (line - (m.ascent + m.descent) * self.size) / 2.0 + m.ascent * self.size
    }
    pub fn normal_height(&self) -> f32 {
        self.above + self.below
    }
    pub fn baseline_normal(&self, top: f32) -> f32 {
        top + self.above
    }
}

type Source = Option<(Arc<[u8]>, u32, Metrics)>;

pub struct Fonts {
    faces: Vec<Font>,
    keys: HashMap<(Family, u32, u32), usize>,
    runs: HashMap<(String, [u32; 6]), Run>,
    latin: (Arc<[u8]>, Metrics),
    italic: (Arc<[u8]>, Metrics),
    /// The system's CJK faces, read on first use: `None` until tried.
    jp: Option<Source>,
    sc: Option<Source>,
}

impl Fonts {
    pub fn new() -> Self {
        Self {
            faces: Vec::new(),
            keys: HashMap::new(),
            runs: HashMap::new(),
            latin: (
                Arc::from(LATIN),
                metrics(LATIN, 0).expect("embedded Newsreader"),
            ),
            italic: (
                Arc::from(ITALIC),
                metrics(ITALIC, 0).expect("embedded Newsreader italic"),
            ),
            jp: None,
            sc: None,
        }
    }

    /// Drops glyphs and layouts once the atlases grow (the logo's text changes size while it
    /// moves), only between frames so no frame mixes old and new atlases.
    pub fn begin_frame(&mut self) {
        if self.faces.iter().any(|f| f.atlas.height > 1024) || self.runs.len() > 512 {
            self.faces.clear();
            self.keys.clear();
            self.runs.clear();
        }
    }

    pub fn atlas(&self, face: usize) -> &Atlas {
        &self.faces[face].atlas
    }

    fn source(&mut self, family: Family) -> Option<(Arc<[u8]>, u32, Metrics)> {
        match family {
            Family::Latin => Some((self.latin.0.clone(), 0, self.latin.1)),
            Family::Italic => Some((self.italic.0.clone(), 0, self.italic.1)),
            Family::Jp => self.jp.get_or_insert_with(|| system_cjk(false)).clone(),
            Family::Sc => self.sc.get_or_insert_with(|| system_cjk(true)).clone(),
        }
    }

    fn face(&mut self, family: Family, weight: f32, opsz: f32) -> Option<usize> {
        let cjk = matches!(family, Family::Jp | Family::Sc);
        let opsz = if cjk { 0.0 } else { opsz.clamp(6.0, 72.0) };
        let key = (family, weight.to_bits(), opsz.to_bits());
        if let Some(&i) = self.keys.get(&key) {
            return Some(i);
        }
        let (data, index, _) = self.source(family)?;
        let mut font = Font::new_face(data, index).ok()?;
        font.set_lossy(true);
        // Noto's variable CJK defaults to its thinnest weight; the browser asks for 400.
        font.set_variations(&[("wght", weight), ("opsz", opsz)]);
        self.faces.push(font);
        self.keys.insert(key, self.faces.len() - 1);
        Some(self.faces.len() - 1)
    }

    /// `text` in `style` at scale `s`; characters no face has take no room.
    pub fn run(&mut self, text: &str, style: Style, s: f32) -> Run {
        // Quarter-pixel sizes keep the moving logo from filling the atlas with near twins.
        let size = (style.size * s * 4.0).round().max(4.0) / 4.0;
        let key = (
            text.to_owned(),
            [
                size.to_bits(),
                style.weight.to_bits(),
                style.opsz.unwrap_or(style.size).to_bits(),
                u32::from(style.italic),
                u32::from(style.sc),
                style.tracking.to_bits(),
            ],
        );
        if let Some(run) = self.runs.get(&key) {
            return run.clone();
        }
        let latin = FontRef::new(LATIN).expect("embedded Newsreader");
        let charmap = latin.charmap();
        let base = if style.italic {
            Family::Italic
        } else {
            Family::Latin
        };
        let cjk = if style.sc { Family::Sc } else { Family::Jp };
        let mut groups: Vec<(Family, String)> = Vec::new();
        for c in text.chars() {
            let family = if charmap.map(c).is_some() { base } else { cjk };
            match groups.last_mut() {
                Some((f, s)) if *f == family => s.push(c),
                _ => groups.push((family, c.to_string())),
            }
        }
        let primary = if style.italic {
            self.italic.1
        } else {
            self.latin.1
        };
        let mut above = primary.ascent + primary.gap / 2.0;
        let mut below = primary.descent + primary.gap / 2.0;
        let total = text.chars().count() as f32;
        let mut pieces = Vec::new();
        let (mut pen, mut before) = (0.0f32, 0.0f32);
        for (family, piece) in groups {
            let n = piece.chars().count() as f32;
            let opsz = style.opsz.unwrap_or(style.size);
            let face = self.face(family, style.weight, opsz);
            let Some((layout, face)) =
                face.and_then(|i| Some((self.faces[i].layout(&piece, size).ok()?, i)))
            else {
                before += n;
                continue;
            };
            if let Some((_, _, m)) = self.source(family) {
                above = above.max(m.ascent + m.gap / 2.0);
                below = below.max(m.descent + m.gap / 2.0);
            }
            let mut quads = layout.quads;
            if style.tracking != 0.0 && layout.advance > 0.0 {
                // The spacing after each character, spread by where the glyph sits in the piece.
                for q in &mut quads {
                    let at = ((q.x as f32 + q.width as f32 / 2.0) / layout.advance).clamp(0.0, 1.0);
                    q.x += (style.tracking * s * (before + at * n)).round() as i32;
                }
            }
            pieces.push(Piece {
                face,
                x: pen + style.tracking * s * before,
                quads,
                shear: style.italic && matches!(family, Family::Jp | Family::Sc),
            });
            pen += layout.advance;
            before += n;
        }
        let run = Run {
            pieces,
            width: pen / s + style.tracking * total,
            size: style.size,
            primary,
            above: above * style.size,
            below: below * style.size,
        };
        self.runs.insert(key, run.clone());
        run
    }
}

/// The system's CJK serif (sans when the serif is missing): Windows' own faces, or Noto on Linux,
/// where the frame dump runs.
fn system_cjk(sc: bool) -> Source {
    let candidates: Vec<(std::path::PathBuf, u32)> = if cfg!(windows) {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
        let names: &[&str] = if sc {
            &["simsun.ttc", "msyh.ttc"]
        } else {
            &[
                "yumin.ttf",
                "msmincho.ttc",
                "YuGothR.ttc",
                "meiryo.ttc",
                "msgothic.ttc",
            ]
        };
        names.iter().map(|n| (dir.join(n), 0)).collect()
    } else {
        let noto = "/usr/share/fonts/google-noto-serif-cjk-vf-fonts/NotoSerifCJK-VF.ttc";
        vec![(noto.into(), if sc { 2 } else { 0 })]
    };
    candidates.into_iter().find_map(|(path, face)| {
        let data: Arc<[u8]> = std::fs::read(path).ok()?.into();
        let m = metrics(&data, face)?;
        Some((data, face, m))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_and_cjk_split_and_line_boxes_follow_the_browser() {
        let mut fonts = Fonts::new();
        let latin = fonts.run("Instalar", Style::new(19.0), 2.0);
        assert_eq!(latin.pieces.len(), 1);
        assert!(latin.width > 50.0 && latin.width < 90.0, "{}", latin.width);
        // Newsreader alone: the line box of `line-height: 1` and `normal` put the baseline alike.
        let one = latin.baseline_in(0.0, 19.0);
        assert!((one - 0.735 * 19.0).abs() < 0.3, "{one}");
        let mixed = fonts.run("Windows で rpv", Style::new(18.0), 1.0);
        if fonts.jp.clone().flatten().is_some() {
            assert_eq!(mixed.pieces.len(), 3);
            assert!(mixed.normal_height() > latin.normal_height() / 19.0 * 18.0);
        }
        let spaced = fonts.run(
            "Pronto",
            Style {
                tracking: -0.25,
                ..Style::new(50.0)
            },
            1.0,
        );
        let plain = fonts.run("Pronto", Style::new(50.0), 1.0);
        assert!((plain.width - spaced.width - 1.5).abs() < 1e-3);
    }
}
