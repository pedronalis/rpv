//! `S_TEXT/WEBVTT` Matroska tracks.
//!
//! Matroska stores the global blocks (header, `STYLE`, `REGION`, `NOTE`) in `CodecPrivate` and
//! each cue text in the Block. The cue identifier, settings and preceding comments travel in the
//! `BlockAdditional` of `BlockAddID` 1 as `settings\nidentifier\ncomments` (Matroska WebVTT
//! storage). FFmpeg's own WebM muxer instead writes `identifier\nsettings\ntext` inside the Block,
//! so both layouts are exposed as separate entry points.

use crate::{Cue, Document, Region, Settings, parse_bytes};
use rpv_core::Result;

/// Parses the `CodecPrivate` of an `S_TEXT/WEBVTT` track.
///
/// An empty `CodecPrivate` is valid and yields an empty document. The bytes normally start with
/// `WEBVTT` and hold no cues.
pub fn parse_codec_private(data: &[u8]) -> Result<Document> {
    if data.is_empty() {
        return Ok(Document::default());
    }
    parse_bytes(data)
}

/// Parses one Matroska WebVTT cue in the layout of the Matroska specification.
///
/// `addition` is the `BlockAdditional` with `BlockAddID` 1, when the block has one. `regions` are
/// the regions of the track's `CodecPrivate`, used to resolve a `region:` setting.
pub fn parse_mkv_cue(
    text: &[u8],
    addition: Option<&[u8]>,
    regions: &[Region],
    start_ms: u64,
    end_ms: u64,
) -> Cue {
    let (settings_text, identifier, notes) = addition
        .map(addition_parts)
        .unwrap_or_else(|| (String::new(), None, vec![]));
    cue_from(
        text,
        identifier,
        &settings_text,
        notes,
        regions,
        start_ms,
        end_ms,
    )
}

/// Parses one WebM cue written by FFmpeg: `identifier\nsettings\ntext` inside the Block.
pub fn parse_webm_cue(text: &[u8], start_ms: u64, end_ms: u64) -> Cue {
    let text = String::from_utf8_lossy(text);
    let mut lines = text.splitn(3, '\n');
    let identifier = lines.next().unwrap_or_default();
    let settings_text = lines.next().unwrap_or_default();
    let payload = lines.next().unwrap_or_default();
    cue_from(
        payload.as_bytes(),
        (!identifier.is_empty()).then(|| identifier.to_string()),
        settings_text,
        vec![],
        &[],
        start_ms,
        end_ms,
    )
}

/// UTF-8 with replacement, line endings normalized and trailing line feeds removed.
fn cue_text(data: &[u8]) -> String {
    let raw = String::from_utf8_lossy(data);
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\0' => out.push('\u{fffd}'),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            _ => out.push(c),
        }
    }
    out.trim_end_matches('\n').to_string()
}

fn addition_parts(data: &[u8]) -> (String, Option<String>, Vec<String>) {
    let text = String::from_utf8_lossy(data);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = text.splitn(3, '\n');
    let settings = lines.next().unwrap_or_default().to_string();
    let identifier = lines.next().unwrap_or_default();
    let comments = lines.next().unwrap_or_default();
    let notes = if comments.is_empty() {
        vec![]
    } else {
        split_notes(comments)
    };
    (
        settings,
        (!identifier.is_empty()).then(|| identifier.to_string()),
        notes,
    )
}

fn split_notes(text: &str) -> Vec<String> {
    let mut notes = vec![];
    let mut current = String::new();
    for line in text.split('\n') {
        if line.starts_with("NOTE") && !current.is_empty() {
            notes.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        notes.push(current);
    }
    notes
}

fn cue_from(
    text: &[u8],
    identifier: Option<String>,
    settings_text: &str,
    notes: Vec<String>,
    regions: &[Region],
    start_ms: u64,
    end_ms: u64,
) -> Cue {
    let payload = cue_text(text);
    Cue {
        identifier,
        start_ms,
        end_ms,
        settings: settings_from(settings_text, regions),
        text: crate::parse_cue_text(&payload),
        payload,
        notes,
    }
}

/// The settings list alone, as it appears in a Matroska `BlockAdditional` first line.
pub fn settings_from(input: &str, regions: &[Region]) -> Settings {
    crate::parse::settings_from(input, regions)
}
