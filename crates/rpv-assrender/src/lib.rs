//! CPU subtitle pipeline for the rpv player: font selection, ASS layout and rasterization.
//!
//! `rpv-assrender` is the CPU-side companion to `rpv-ass` (parsing) and `rpv-text` (shaping and
//! outlines). It selects fonts like libass 0.17, resolves the ASS override state, lays out
//! positioned glyphs and draws them into libass-shaped `Image` masks for a video timestamp.
#![forbid(unsafe_code)]

mod drawing;
mod geometry;
pub mod icon;
mod layout;
mod raster;
mod render;
mod state;

use rpv_ass::Font as EmbeddedFont;
use rpv_core::Attachment;
use rpv_text::catalog::Catalog;
pub use rpv_text::catalog::FaceRef;

pub use layout::{
    Clip, ClipDrawing, EventLayout, GlyphLayout, Karaoke, LayoutEngine, LayoutFrame, Rect, Scales,
};
pub use raster::Mask;
pub use render::{Frame, Image, MAX_FRAME_MASK_BYTES, MAX_IMAGES, Renderer};
pub use rpv_ass::{Color, KaraokeKind};

/// A font database built from Matroska attachments, ASS `[Fonts]` data and system fonts.
///
/// Both user-supplied sources are ahead of system fonts in every tie, mirroring libass's
/// embedded font provider. `attachments` are tried first, then `embedded`, both in their slice
/// order.
#[derive(Clone)]
pub struct FontSelector {
    catalog: std::sync::Arc<Catalog>,
}

impl FontSelector {
    /// Builds the database.
    ///
    /// Font metadata is read once here; the system font directories are scanned at the same time.
    /// Attachments whose name or bytes are empty are still offered to the font parser, which
    /// simply ignores data that is not a font. System fonts are discovered by walking the
    /// standard font directories, so fontconfig family aliases (for example Courier to Nimbus
    /// Mono PS) are not applied.
    pub fn new(attachments: &[Attachment], embedded: &[EmbeddedFont]) -> FontSelector {
        let fonts: Vec<(String, std::sync::Arc<[u8]>)> = attachments
            .iter()
            .map(|attachment| {
                (
                    attachment.name.clone(),
                    std::sync::Arc::clone(&attachment.data),
                )
            })
            .chain(embedded.iter().map(|font| {
                (
                    font.name.clone(),
                    std::sync::Arc::<[u8]>::from(font.data.as_slice()),
                )
            }))
            .collect();
        FontSelector {
            catalog: std::sync::Arc::new(Catalog::discover_shared(&fonts, None)),
        }
    }

    pub fn new_shared(
        attachments: &[(String, std::sync::Arc<[u8]>)],
        embedded: &[EmbeddedFont],
    ) -> FontSelector {
        let fonts: Vec<(String, std::sync::Arc<[u8]>)> = attachments
            .iter()
            .map(|(name, data)| (name.clone(), std::sync::Arc::clone(data)))
            .chain(embedded.iter().map(|font| {
                (
                    font.name.clone(),
                    std::sync::Arc::<[u8]>::from(font.data.as_slice()),
                )
            }))
            .collect();
        FontSelector {
            catalog: std::sync::Arc::new(Catalog::discover_shared(&fonts, None)),
        }
    }

    /// Chooses the face libass 0.17 would use for this ASS font request.
    ///
    /// * `family` is matched against every localized family, full and PostScript name, ignoring
    ///   ASCII case. A leading `@` requests ASS vertical layout and is ignored for the face
    ///   choice.
    /// * `bold_weight` is the resolved `\b` value: `1` means 700, `0` means 400, and values of 100
    ///   or more are exact TrueType weights.
    /// * `italic` requests an italic face.
    /// * `ch` must be covered by the chosen face. Pass `'\0'` when there is no glyph
    ///   requirement.
    ///
    /// Exact family matches are ranked by libass's attribute similarity; an exact full or
    /// PostScript name match wins immediately. If the matching family has no face with `ch`, the
    /// best covering face is used as a cmap fallback. Returns `None` when nothing covers `ch`.
    pub fn select(
        &self,
        family: &str,
        bold_weight: u16,
        italic: bool,
        ch: char,
    ) -> Option<FaceRef> {
        self.catalog.select(family, bold_weight, italic, ch)
    }

    /// Font bytes behind a selected face, shared with the catalog.
    pub fn face_data(&self, face: &FaceRef) -> Option<std::sync::Arc<[u8]>> {
        self.catalog.face_data(face)
    }

    /// Whether the requested family (or one of its full/PostScript names) exists.
    pub fn has_family(&self, family: &str) -> bool {
        self.catalog.has_family(family)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn read(path: &str) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    fn attachment(name: &str, path: &str) -> Attachment {
        Attachment {
            name: name.into(),
            mime: "application/x-truetype-font".into(),
            data: std::sync::Arc::from(read(path)),
        }
    }

    fn ass_uuencode(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            let group = [
                b0 >> 2,
                ((b0 & 0x03) << 4) | (b1 >> 4),
                ((b1 & 0x0f) << 2) | (b2 >> 6),
                b2 & 0x3f,
            ];
            let count = chunk.len() + 1;
            for &value in &group[..count] {
                out.push(char::from(value + 33));
            }
        }
        out
    }

    #[test]
    fn ass_fonts_section_reaches_the_selector() {
        let path = "/usr/share/fonts/msttcore/arialbd.ttf";
        if !Path::new(path).exists() {
            eprintln!("skipping: Arial Bold not installed");
            return;
        }
        let data = read(path);
        let encoded = ass_uuencode(&data);
        let mut script =
            String::from("[Script Info]\nScriptType: v4.00+\n\n[Fonts]\nfontname: arialbd.ttf\n");
        for line in encoded.as_bytes().chunks(80) {
            script.push_str(std::str::from_utf8(line).unwrap());
            script.push('\n');
        }
        let parsed = rpv_ass::parse_script(&script);
        assert_eq!(parsed.fonts.len(), 1);
        assert_eq!(parsed.fonts[0].name, "arialbd.ttf");
        assert_eq!(parsed.fonts[0].data, data);

        let selector = FontSelector::new(&[], &parsed.fonts);
        let face = selector.select("Arial", 700, false, 'A').unwrap();
        assert_eq!(face.attachment.as_deref(), Some("arialbd.ttf"));
    }

    #[test]
    fn matroska_and_embedded_fonts_both_beat_identical_system_faces() {
        let arial = "/usr/share/fonts/msttcore/arial.ttf";
        let arial_bold = "/usr/share/fonts/msttcore/arialbd.ttf";
        if !Path::new(arial).exists() || !Path::new(arial_bold).exists() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }

        let attached = [
            attachment("arial.ttf", arial),
            attachment("arialbd.ttf", arial_bold),
        ];
        let selector = FontSelector::new(&attached, &[]);
        let face = selector.select("Arial", 700, false, 'A').unwrap();
        assert_eq!(face.attachment.as_deref(), Some("arialbd.ttf"));
        assert_eq!(face.path, None);

        let embedded = [EmbeddedFont {
            name: "arialbd.ttf".into(),
            data: read(arial_bold),
        }];
        let selector = FontSelector::new(&[], &embedded);
        let face = selector.select("Arial", 1, false, 'A').unwrap();
        assert_eq!(face.attachment.as_deref(), Some("arialbd.ttf"));

        let system = FontSelector::new(&[], &[]);
        let face = system.select("Arial", 700, false, 'A').unwrap();
        assert!(face.path.is_some());
        assert_eq!(face.attachment, None);
    }
}
