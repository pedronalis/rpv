//! WebVTT file, timestamp and setting parsing.

use crate::{
    Align, Cue, Document, Header, LineAlign, LineSetting, PositionAlign, PositionSetting, Region,
    Scroll, Settings, Vertical,
};
use rpv_core::{Error, Result};

/// Parses a whole file from bytes. Invalid UTF-8 becomes U+FFFD, as the specification requires.
pub fn parse_bytes(bytes: &[u8]) -> Result<Document> {
    let text = String::from_utf8_lossy(bytes);
    parse_text(&normalize(&text))
}

/// Parses a timestamp that must occupy the whole string.
pub fn parse_timestamp(text: &str) -> Option<u64> {
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0;
    let value = timestamp(&chars, &mut at)?;
    (at == chars.len()).then_some(value)
}

fn normalize(input: &str) -> String {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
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
    out
}

fn parse_text(text: &str) -> Result<Document> {
    let lines: Vec<&str> = text.split('\n').collect();
    let signature = lines.first().copied().unwrap_or_default();
    let signed = signature == "WEBVTT"
        || signature
            .strip_prefix("WEBVTT")
            .is_some_and(|rest| rest.starts_with([' ', '\t']));
    if !signed {
        return Err(Error::Invalid("missing WebVTT signature".into()));
    }
    let mut document = Document {
        header: Header {
            signature: signature.to_string(),
            lines: vec![],
        },
        ..Document::default()
    };
    let mut at = 1usize;
    if at >= lines.len() {
        return Ok(document);
    }
    // The header block is everything between the signature line and the first blank line.
    if !lines[at].is_empty() {
        while at < lines.len() && !lines[at].is_empty() {
            document.header.lines.push(lines[at].to_string());
            at += 1;
        }
    }
    while at < lines.len() && lines[at].is_empty() {
        at += 1;
    }
    let mut seen_cue = false;
    while at < lines.len() {
        match block(&lines, &mut at, &mut seen_cue, &document.regions) {
            Some(Block::Cue(cue)) => document.cues.push(cue),
            Some(Block::Style(style)) => document.styles.push(style),
            Some(Block::Region(region)) => document.regions.push(region),
            Some(Block::Note(note)) => document.notes.push(note),
            None => (),
        }
        while at < lines.len() && lines[at].is_empty() {
            at += 1;
        }
    }
    Ok(document)
}

enum Block {
    Cue(Cue),
    Style(String),
    Region(Region),
    Note(String),
}

fn block(lines: &[&str], at: &mut usize, seen_cue: &mut bool, regions: &[Region]) -> Option<Block> {
    let mut line_count = 0usize;
    let mut first_line = "";
    let mut buffer = String::new();
    let mut cue: Option<Cue> = None;
    let mut style = false;
    let mut region = false;
    let mut seen_arrow = false;
    loop {
        if *at >= lines.len() {
            break;
        }
        let line = lines[*at];
        *at += 1;
        line_count += 1;
        if line_count == 1 {
            first_line = line;
        }
        if line.contains("-->") {
            if line_count == 1 || (line_count == 2 && !seen_arrow) {
                seen_arrow = true;
                if let Ok((start_ms, end_ms, settings)) = timing(line, regions) {
                    let identifier = (!buffer.is_empty()).then(|| std::mem::take(&mut buffer));
                    buffer.clear();
                    cue = Some(Cue {
                        identifier,
                        start_ms,
                        end_ms,
                        settings,
                        text: vec![],
                        payload: String::new(),
                        notes: vec![],
                    });
                    *seen_cue = true;
                }
            } else {
                *at -= 1;
                break;
            }
        } else if line.is_empty() {
            break;
        } else {
            if line_count == 2 && !*seen_cue {
                if tag_line(&buffer, "STYLE") {
                    style = true;
                    buffer.clear();
                } else if tag_line(&buffer, "REGION") {
                    region = true;
                    buffer.clear();
                }
            }
            if !buffer.is_empty() {
                buffer.push('\n');
            }
            buffer.push_str(line);
        }
    }
    if let Some(mut cue) = cue {
        cue.payload = buffer;
        cue.text = crate::parse_cue_text(&cue.payload);
        return Some(Block::Cue(cue));
    }
    if style {
        return Some(Block::Style(buffer));
    }
    if region {
        return Some(Block::Region(parse_region(&buffer)));
    }
    if note_line(first_line) {
        return Some(Block::Note(note_text(&buffer)));
    }
    None
}

fn tag_line(line: &str, tag: &str) -> bool {
    line.strip_prefix(tag)
        .is_some_and(|rest| rest.chars().all(is_whitespace))
}

fn note_line(line: &str) -> bool {
    line == "NOTE" || line.starts_with("NOTE ") || line.starts_with("NOTE\t")
}

fn note_text(buffer: &str) -> String {
    let rest = buffer.strip_prefix("NOTE").unwrap_or(buffer);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    rest.trim_start_matches([' ', '\t']).to_string()
}

fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r')
}

/// Parses one timing line: start, arrow, end and the settings list.
fn timing(line: &str, regions: &[Region]) -> std::result::Result<(u64, u64, Settings), ()> {
    let chars: Vec<char> = line.chars().collect();
    let mut at = 0usize;
    skip_whitespace(&chars, &mut at);
    let start = timestamp(&chars, &mut at).ok_or(())?;
    skip_whitespace(&chars, &mut at);
    for expected in ['-', '-', '>'] {
        if chars.get(at) != Some(&expected) {
            return Err(());
        }
        at += 1;
    }
    skip_whitespace(&chars, &mut at);
    let end = timestamp(&chars, &mut at).ok_or(())?;
    let settings: String = chars[at..].iter().collect();
    Ok((start, end, settings_from(&settings, regions)))
}

fn skip_whitespace(chars: &[char], at: &mut usize) {
    while chars.get(*at).is_some_and(|c| is_whitespace(*c)) {
        *at += 1;
    }
}

/// Collects one WebVTT timestamp; returns milliseconds and leaves `at` after the fraction.
fn timestamp(chars: &[char], at: &mut usize) -> Option<u64> {
    let start = *at;
    let first = digits(chars, at)?;
    let first_text: String = chars[start..*at].iter().collect();
    let mut hours = first_text.len() != 2 || first > 59;
    if chars.get(*at) != Some(&':') {
        return None;
    }
    *at += 1;
    let second_start = *at;
    let _second = digits(chars, at)?;
    if *at - second_start != 2 {
        return None;
    }
    let second: String = chars[second_start..*at].iter().collect();
    let second: u64 = second.parse().ok()?;
    let (value2, value3);
    if hours || chars.get(*at) == Some(&':') {
        if chars.get(*at) != Some(&':') {
            return None;
        }
        *at += 1;
        let third_start = *at;
        let _third = digits(chars, at)?;
        if *at - third_start != 2 {
            return None;
        }
        let third: String = chars[third_start..*at].iter().collect();
        value2 = second;
        value3 = third.parse().ok()?;
        hours = true;
    } else {
        value2 = first;
        value3 = second;
    }
    if chars.get(*at) != Some(&'.') {
        return None;
    }
    *at += 1;
    let fraction_start = *at;
    let _ = digits(chars, at)?;
    if *at - fraction_start != 3 {
        return None;
    }
    let fraction: String = chars[fraction_start..*at].iter().collect();
    let fraction: u64 = fraction.parse().ok()?;
    if value2 > 59 || value3 > 59 {
        return None;
    }
    let value1 = if hours { first } else { 0 };
    let total = value1
        .checked_mul(3600)?
        .checked_add(value2.checked_mul(60)?)?
        .checked_add(value3)?;
    total.checked_mul(1000)?.checked_add(fraction)
}

fn digits(chars: &[char], at: &mut usize) -> Option<u64> {
    let start = *at;
    let mut value = 0u64;
    while let Some(c) = chars.get(*at) {
        let Some(digit) = c.to_digit(10) else {
            break;
        };
        value = value.checked_mul(10)?.checked_add(u64::from(digit))?;
        *at += 1;
    }
    (*at > start).then_some(value)
}

pub(crate) fn settings_from(input: &str, regions: &[Region]) -> Settings {
    let mut result = Settings::default();
    for token in input.split_ascii_whitespace() {
        let Some(colon) = token.find(':') else {
            continue;
        };
        if colon == 0 || colon + 1 == token.len() {
            continue;
        }
        let name = &token[..colon];
        let value = &token[colon + 1..];
        match name {
            "region" => {
                result.region = regions
                    .iter()
                    .rev()
                    .find(|region| region.id == value)
                    .map(|region| region.id.clone());
            }
            "vertical" => {
                result.vertical = match value {
                    "rl" => Some(Vertical::Rl),
                    "lr" => Some(Vertical::Lr),
                    _ => continue,
                };
                result.region = None;
            }
            "line" => {
                if let Some(line) = line_setting(value) {
                    result.line = Some(line);
                    result.region = None;
                }
            }
            "position" => {
                if let Some(position) = position_setting(value) {
                    result.position = Some(position);
                }
            }
            "size" => {
                if let Some(size) = percentage(value) {
                    result.size = size;
                    if size != 100.0 {
                        result.region = None;
                    }
                }
            }
            "align" => {
                if let Some(align) = align(value) {
                    result.align = align;
                }
            }
            _ => (),
        }
    }
    result
}

fn line_setting(value: &str) -> Option<LineSetting> {
    let (line, alignment) = match value.split_once(',') {
        Some((line, alignment)) => (line, Some(alignment)),
        None => (value, None),
    };
    if !line.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let (number, snap_to_lines) = if line.ends_with('%') {
        (percentage(line)?, false)
    } else {
        if !line
            .chars()
            .all(|c| c == '-' || c == '.' || c.is_ascii_digit())
        {
            return None;
        }
        if line.chars().skip(1).any(|c| c == '-') {
            return None;
        }
        if line.chars().filter(|&c| c == '.').count() > 1 {
            return None;
        }
        if let Some(dot) = line.find('.') {
            let before = line[..dot].chars().last();
            let after = line[dot + 1..].chars().next();
            if !before.is_some_and(|c| c.is_ascii_digit())
                || !after.is_some_and(|c| c.is_ascii_digit())
            {
                return None;
            }
        }
        (line.parse().ok()?, true)
    };
    let align = match alignment {
        None => LineAlign::Start,
        Some("start") => LineAlign::Start,
        Some("center") => LineAlign::Center,
        Some("end") => LineAlign::End,
        Some(_) => return None,
    };
    Some(LineSetting {
        value: number,
        snap_to_lines,
        align,
    })
}

fn position_setting(value: &str) -> Option<PositionSetting> {
    let (position, alignment) = match value.split_once(',') {
        Some((position, alignment)) => (position, Some(alignment)),
        None => (value, None),
    };
    let value = percentage(position)?;
    let align = match alignment {
        None => PositionAlign::Auto,
        Some("line-left") => PositionAlign::LineLeft,
        Some("center") => PositionAlign::Center,
        Some("line-right") => PositionAlign::LineRight,
        Some(_) => return None,
    };
    Some(PositionSetting { value, align })
}

fn percentage(value: &str) -> Option<f64> {
    let number = value.strip_suffix('%')?;
    if number.is_empty()
        || !number.chars().all(|c| c == '.' || c.is_ascii_digit())
        || number.starts_with('.')
        || number.ends_with('.')
        || number.chars().filter(|&c| c == '.').count() > 1
    {
        return None;
    }
    let value: f64 = number.parse().ok()?;
    (0.0..=100.0).contains(&value).then_some(value)
}

fn align(value: &str) -> Option<Align> {
    match value {
        "start" => Some(Align::Start),
        "center" => Some(Align::Center),
        "end" => Some(Align::End),
        "left" => Some(Align::Left),
        "right" => Some(Align::Right),
        _ => None,
    }
}

/// Parses the settings list of a `REGION` block; bad settings are ignored one by one.
pub fn parse_region(input: &str) -> Region {
    let mut region = Region::default();
    for token in input.split_ascii_whitespace() {
        let Some(colon) = token.find(':') else {
            continue;
        };
        if colon == 0 || colon + 1 == token.len() {
            continue;
        }
        let name = &token[..colon];
        let value = &token[colon + 1..];
        match name {
            "id" => region.id = value.to_string(),
            "width" => {
                if let Some(width) = percentage(value) {
                    region.width = width;
                }
            }
            "lines" => {
                if value.chars().all(|c| c.is_ascii_digit())
                    && let Ok(lines) = value.parse()
                {
                    region.lines = lines;
                }
            }
            "regionanchor" => {
                if let Some(anchor) = anchor(value) {
                    region.region_anchor = anchor;
                }
            }
            "viewportanchor" => {
                if let Some(anchor) = anchor(value) {
                    region.viewport_anchor = anchor;
                }
            }
            "scroll" if value == "up" => region.scroll = Scroll::Up,
            _ => (),
        }
    }
    region
}

fn anchor(value: &str) -> Option<(f64, f64)> {
    let (x, y) = value.split_once(',')?;
    Some((percentage(x)?, percentage(y)?))
}
