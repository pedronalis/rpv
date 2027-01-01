//! ASS/SSA script parsing: metadata, styles, events, embedded files and override tags.
//!
//! The parser is deliberately forgiving in the same places libass is: unknown override tags are
//! ignored, a missing `)` on a tag argument list still consumes the line, a number stops at the
//! first non-digit, and an unknown section keeps its lines out of the typed model. No input makes
//! it panic.
//!
//! Event times are stored in centiseconds (`H:MM:SS.cc`, exactly like the file). Times inside
//! override tags keep the unit the ASS specification gives them, which is milliseconds for `\t`,
//! `\move`, `\fad` and `\fade`, and centiseconds for karaoke tags.
#![forbid(unsafe_code)]

mod packet;
mod parse;
mod tags;
mod uuencode;

use rpv_core::{Error, Result};
use std::path::Path;

pub use packet::{PacketEvent, parse_packet};
pub use tags::{
    Alignment, AlphaTarget, Axis, ClipShape, Color, ColorTarget, Fade, FontSizeChange, KaraokeKind,
    LineBreak, RotationAxis, Span, Tag, Transform, parse_text,
};
pub use uuencode::decode_uuencode;

/// Script flavor, selected by `[V4 Styles]` / `[V4+ Styles]` or by `ScriptType:`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptFormat {
    /// ASS (`[V4+ Styles]`, `ScriptType: v4.00+`).
    #[default]
    Ass,
    /// SSA (`[V4 Styles]`, `ScriptType: v4.00`).
    Ssa,
}

/// `[Script Info]` fields that affect layout or colour conversion.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptInfo {
    pub play_res_x: Option<u32>,
    pub play_res_y: Option<u32>,
    /// Canvas the ASS was authored on, when it differs from `PlayResX/Y`.
    pub layout_res_x: Option<u32>,
    pub layout_res_y: Option<u32>,
    pub scaled_border_and_shadow: Option<bool>,
    /// `Kerning:` from `[Script Info]`. libass defaults to off when the line is absent.
    pub kerning: Option<bool>,
    pub wrap_style: Option<u8>,
    /// `Collisions:` from `[Script Info]` (`Normal` or `Reverse`).
    pub collisions: Option<Collisions>,
    pub ycbcr_matrix: Option<YcbcrMatrix>,
    /// Value of `Timer:`, the karaoke speed percentage (100.0 is normal speed).
    pub timer: Option<f64>,
}

/// `Collisions:` from `[Script Info]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Collisions {
    #[default]
    Normal,
    Reverse,
}

impl ScriptInfo {
    /// The canvas the script is laid out on, as libass derives it when a side is missing or 0.
    pub fn play_res(&self) -> (u32, u32) {
        match (self.play_res_x, self.play_res_y) {
            (Some(x), Some(y)) if x > 0 && y > 0 => (x, y),
            (None, None) => (384, 288),
            (Some(1280), None) => (1280, 1024),
            (Some(x), None) => (x, ((u64::from(x) * 3) / 4).max(1) as u32),
            (None, Some(1024)) => (1280, 1024),
            (None, Some(y)) => (((u64::from(y) * 4) / 3).max(1) as u32, y),
            _ => (384, 288),
        }
    }
}

/// `YCbCr Matrix:` from `[Script Info]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YcbcrMatrix {
    None,
    Tv601,
    Pc601,
    Tv709,
    Pc709,
    Tv240m,
    Pc240m,
    Tv2020,
    Pc2020,
    TvFcc,
    PcFcc,
    Unknown,
}

/// One `Style:` line, mapped through the active `Format:` line.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub name: String,
    pub font_name: String,
    pub font_size: f64,
    pub primary_color: Color,
    pub secondary_color: Color,
    pub outline_color: Color,
    pub back_color: Color,
    pub bold: bool,
    /// Optional numeric TrueType weight (`100..=900`) when set explicitly.
    pub font_weight: Option<u16>,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    /// Horizontal scale as a ratio (`100` in the file becomes `1.0`).
    pub scale_x: f64,
    /// Vertical scale as a ratio (`100` in the file becomes `1.0`).
    pub scale_y: f64,
    pub spacing: f64,
    pub angle: f64,
    pub border_style: i32,
    pub outline: f64,
    pub shadow: f64,
    /// Style-level Gaussian blur radius in script pixels (runtime/theme extension).
    pub blur: f64,
    /// Raw alignment value as written in the file.
    pub alignment: i32,
    pub margin_l: i32,
    pub margin_r: i32,
    pub margin_v: i32,
    pub encoding: i32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            name: String::new(),
            font_name: String::new(),
            font_size: 0.0,
            primary_color: Color::default(),
            secondary_color: Color::default(),
            outline_color: Color::default(),
            back_color: Color::default(),
            bold: false,
            font_weight: None,
            italic: false,
            underline: false,
            strikeout: false,
            scale_x: 1.0,
            scale_y: 1.0,
            spacing: 0.0,
            angle: 0.0,
            border_style: 0,
            outline: 0.0,
            shadow: 0.0,
            blur: 0.0,
            alignment: 0,
            margin_l: 0,
            margin_r: 0,
            margin_v: 0,
            encoding: 0,
        }
    }
}

/// `Dialogue:` or `Comment:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Dialogue,
    Comment,
}

/// One `Dialogue:` or `Comment:` line.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    pub layer: i32,
    /// Start time in centiseconds.
    pub start_cs: u32,
    /// End time in centiseconds.
    pub end_cs: u32,
    pub style: String,
    pub name: String,
    pub margin_l: i32,
    pub margin_r: i32,
    pub margin_v: i32,
    pub effect: String,
    /// Raw text field, with commas preserved.
    pub text: String,
    /// `text` split into literal runs and typed override tags.
    pub spans: Vec<Span>,
}

impl Event {
    /// Event duration in centiseconds, saturating at zero for malformed negative ranges.
    pub fn duration_cs(&self) -> u32 {
        self.end_cs.saturating_sub(self.start_cs)
    }
}

/// One embedded font from `[Fonts]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Font {
    pub name: String,
    pub data: Vec<u8>,
}

/// One embedded graphic from `[Graphics]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graphic {
    pub name: String,
    pub data: Vec<u8>,
}

/// A complete ASS/SSA script.
#[derive(Clone, Debug, Default)]
pub struct Script {
    pub format: ScriptFormat,
    pub info: ScriptInfo,
    /// Effective style `Format:` fields, in file order.
    pub style_format: Vec<String>,
    /// Effective event `Format:` fields, in file order.
    pub event_format: Vec<String>,
    pub styles: Vec<Style>,
    pub events: Vec<Event>,
    pub fonts: Vec<Font>,
    pub graphics: Vec<Graphic>,
}

/// Parses a whole ASS/SSA script. Malformed lines are skipped or consume their prefix, never panic.
pub fn parse_script(text: &str) -> Script {
    parse::parse(text)
}

/// Reads and parses an ASS/SSA file.
///
/// Only UTF-8 scripts are accepted; a BOM is fine. Legacy codepages are left to the caller.
pub fn parse_file(path: impl AsRef<Path>) -> Result<Script> {
    let bytes = std::fs::read(path)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| Error::Invalid(format!("ASS script is not UTF-8: {error}")))?;
    Ok(parse_script(text))
}

/// Parses `H:MM:SS.cc` into centiseconds, following libass's integer semantics.
///
/// The fraction is read as an integer of centiseconds, so `.5` means five centiseconds, not half
/// a second. The dot and at least one fraction digit are required.
pub fn parse_timecode(text: &str) -> Option<u32> {
    parse::parse_timecode(text)
}
