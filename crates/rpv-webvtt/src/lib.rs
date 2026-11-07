//! WebVTT parsing: files and the `S_TEXT/WEBVTT` Matroska track.
//!
//! The file parser follows the W3C WebVTT parsing algorithms, including their error tolerance:
//! an invalid cue setting is ignored on its own, an unknown tag is dropped, a malformed character
//! reference stays literal, and only a bad file signature rejects the whole file. `STYLE`, `REGION`
//! and `NOTE` blocks, the header and every cue setting are kept in a typed form.
//!
//! Cue text is parsed into the node tree of the specification (`c`, `i`, `b`, `u`, `ruby`, `rt`,
//! `v`, `lang`, timestamps and decoded character references). No input makes the parser panic.
#![forbid(unsafe_code)]

mod mkv;
mod parse;
mod text;

pub use mkv::{parse_codec_private, parse_mkv_cue, parse_webm_cue};
pub use text::{CueNode, parse_cue_text};

use rpv_core::Result;
use std::path::Path;

/// A complete `.vtt` file.
#[derive(Clone, Debug, Default)]
pub struct Document {
    pub header: Header,
    /// `NOTE` blocks, in file order, without the `NOTE` keyword.
    pub notes: Vec<String>,
    /// CSS text of each `STYLE` block, without the `STYLE` keyword.
    pub styles: Vec<String>,
    pub regions: Vec<Region>,
    pub cues: Vec<Cue>,
}

/// The first line and the header block that follows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// The signature line verbatim (`WEBVTT` plus any trailing text).
    pub signature: String,
    /// Header block lines, before the first blank line.
    pub lines: Vec<String>,
}

/// One `REGION` block with the defaults of the specification.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub id: String,
    pub width: f64,
    pub lines: u32,
    pub region_anchor: (f64, f64),
    pub viewport_anchor: (f64, f64),
    pub scroll: Scroll,
}

impl Default for Region {
    fn default() -> Self {
        Self {
            id: String::new(),
            width: 100.0,
            lines: 3,
            region_anchor: (0.0, 100.0),
            viewport_anchor: (0.0, 100.0),
            scroll: Scroll::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scroll {
    #[default]
    None,
    Up,
}

/// One caption or subtitle cue.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub identifier: Option<String>,
    /// Start time in milliseconds on the file timeline.
    pub start_ms: u64,
    /// End time in milliseconds on the file timeline.
    pub end_ms: u64,
    pub settings: Settings,
    /// Cue text as a tree of the specification's node objects.
    pub text: Vec<CueNode>,
    /// Raw cue text, before tokenization.
    pub payload: String,
    /// Raw `NOTE` blocks carried in a Matroska `BlockAdditional`; empty for file cues.
    pub notes: Vec<String>,
}

impl Cue {
    /// Every character of the cue text in document order, including ruby annotations.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for node in &self.text {
            node.append_text(&mut out, true);
        }
        out
    }

    /// Text for chapter extraction: like `plain_text` but without `rt` annotations.
    pub fn chapter_text(&self) -> String {
        let mut out = String::new();
        for node in &self.text {
            node.append_text(&mut out, false);
        }
        out
    }
}

/// Cue settings with the values the specification assigns when a setting is absent.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub vertical: Option<Vertical>,
    pub line: Option<LineSetting>,
    pub position: Option<PositionSetting>,
    pub size: f64,
    pub align: Align,
    /// Identifier of the region this cue belongs to, after the invalidating settings are applied.
    pub region: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            vertical: None,
            line: None,
            position: None,
            size: 100.0,
            align: Align::Center,
            region: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vertical {
    /// `vertical:rl`, vertical growing left.
    Rl,
    /// `vertical:lr`, vertical growing right.
    Lr,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineSetting {
    /// Line number, or a percentage of the viewport when `snap_to_lines` is false.
    pub value: f64,
    pub snap_to_lines: bool,
    pub align: LineAlign,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineAlign {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionSetting {
    pub value: f64,
    pub align: PositionAlign,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PositionAlign {
    #[default]
    Auto,
    LineLeft,
    Center,
    LineRight,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    Start,
    #[default]
    Center,
    End,
    Left,
    Right,
}

/// Parses a whole WebVTT file from bytes, decoding UTF-8 with replacement.
pub fn parse_bytes(bytes: &[u8]) -> Result<Document> {
    parse::parse_bytes(bytes)
}

/// Reads and parses a `.vtt` file.
pub fn parse_file(path: impl AsRef<Path>) -> Result<Document> {
    parse_bytes(&std::fs::read(path)?)
}

/// Parses one WebVTT timestamp (`mm:ss.ttt` or `hh:mm:ss.ttt`) into milliseconds.
pub fn parse_timestamp(text: &str) -> Option<u64> {
    parse::parse_timestamp(text)
}
