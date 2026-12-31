//! Section state machine for whole ASS/SSA scripts.

use crate::tags::{parse_double, parse_int_radix};
use crate::uuencode::decode_uuencode;
use crate::{
    Collisions, Color, Event, EventKind, Font, Graphic, Script, ScriptFormat, Style, YcbcrMatrix,
    parse_text,
};

const ASS_STYLE_FORMAT: &[&str] = &[
    "Name",
    "Fontname",
    "Fontsize",
    "PrimaryColour",
    "SecondaryColour",
    "OutlineColour",
    "BackColour",
    "Bold",
    "Italic",
    "Underline",
    "StrikeOut",
    "ScaleX",
    "ScaleY",
    "Spacing",
    "Angle",
    "BorderStyle",
    "Outline",
    "Shadow",
    "Alignment",
    "MarginL",
    "MarginR",
    "MarginV",
    "Encoding",
];

const SSA_STYLE_FORMAT: &[&str] = &[
    "Name",
    "Fontname",
    "Fontsize",
    "PrimaryColour",
    "SecondaryColour",
    "TertiaryColour",
    "BackColour",
    "Bold",
    "Italic",
    "BorderStyle",
    "Outline",
    "Shadow",
    "Alignment",
    "MarginL",
    "MarginR",
    "MarginV",
    "AlphaLevel",
    "Encoding",
];

const ASS_EVENT_FORMAT: &[&str] = &[
    "Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text",
];

const SSA_EVENT_FORMAT: &[&str] = &[
    "Marked", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Info,
    Styles,
    Events,
    Fonts,
    Graphics,
    Other,
}

#[derive(Default)]
struct Embedded {
    name: Option<String>,
    data: String,
    graphic: bool,
}

impl Embedded {
    fn start(&mut self, script: &mut Script, name: String, graphic: bool) {
        self.flush(script);
        self.name = Some(name);
        self.graphic = graphic;
    }

    fn flush(&mut self, script: &mut Script) {
        let Some(name) = self.name.take() else {
            self.data.clear();
            return;
        };
        if !self.data.is_empty() {
            let data = decode_uuencode(&self.data);
            if self.graphic {
                script.graphics.push(Graphic { name, data });
            } else {
                script.fonts.push(Font { name, data });
            }
        }
        self.data.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StyleField {
    Name,
    Fontname,
    Fontsize,
    PrimaryColour,
    SecondaryColour,
    OutlineColour,
    BackColour,
    Bold,
    Italic,
    Underline,
    StrikeOut,
    ScaleX,
    ScaleY,
    Spacing,
    Angle,
    BorderStyle,
    Outline,
    Shadow,
    Alignment,
    MarginL,
    MarginR,
    MarginV,
    Encoding,
    AlphaLevel,
    Unknown,
}

impl StyleField {
    fn from_name(field: &str) -> Self {
        if field.eq_ignore_ascii_case("Name") {
            Self::Name
        } else if field.eq_ignore_ascii_case("Fontname") {
            Self::Fontname
        } else if field.eq_ignore_ascii_case("Fontsize") {
            Self::Fontsize
        } else if field.eq_ignore_ascii_case("PrimaryColour")
            || field.eq_ignore_ascii_case("PrimaryColor")
        {
            Self::PrimaryColour
        } else if field.eq_ignore_ascii_case("SecondaryColour")
            || field.eq_ignore_ascii_case("SecondaryColor")
        {
            Self::SecondaryColour
        } else if field.eq_ignore_ascii_case("OutlineColour")
            || field.eq_ignore_ascii_case("OutlineColor")
            || field.eq_ignore_ascii_case("TertiaryColour")
            || field.eq_ignore_ascii_case("TertiaryColor")
        {
            Self::OutlineColour
        } else if field.eq_ignore_ascii_case("BackColour")
            || field.eq_ignore_ascii_case("BackColor")
        {
            Self::BackColour
        } else if field.eq_ignore_ascii_case("Bold") {
            Self::Bold
        } else if field.eq_ignore_ascii_case("Italic") {
            Self::Italic
        } else if field.eq_ignore_ascii_case("Underline") {
            Self::Underline
        } else if field.eq_ignore_ascii_case("StrikeOut") {
            Self::StrikeOut
        } else if field.eq_ignore_ascii_case("ScaleX") {
            Self::ScaleX
        } else if field.eq_ignore_ascii_case("ScaleY") {
            Self::ScaleY
        } else if field.eq_ignore_ascii_case("Spacing") {
            Self::Spacing
        } else if field.eq_ignore_ascii_case("Angle") {
            Self::Angle
        } else if field.eq_ignore_ascii_case("BorderStyle") {
            Self::BorderStyle
        } else if field.eq_ignore_ascii_case("Outline") {
            Self::Outline
        } else if field.eq_ignore_ascii_case("Shadow") {
            Self::Shadow
        } else if field.eq_ignore_ascii_case("Alignment") {
            Self::Alignment
        } else if field.eq_ignore_ascii_case("MarginL") {
            Self::MarginL
        } else if field.eq_ignore_ascii_case("MarginR") {
            Self::MarginR
        } else if field.eq_ignore_ascii_case("MarginV") {
            Self::MarginV
        } else if field.eq_ignore_ascii_case("Encoding") {
            Self::Encoding
        } else if field.eq_ignore_ascii_case("AlphaLevel") {
            Self::AlphaLevel
        } else {
            Self::Unknown
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventField {
    Layer,
    Marked,
    Start,
    End,
    Style,
    Name,
    MarginL,
    MarginR,
    MarginV,
    Effect,
    Text,
    Unknown,
}

impl EventField {
    fn from_name(field: &str) -> Self {
        if field.eq_ignore_ascii_case("Text") {
            Self::Text
        } else if field.eq_ignore_ascii_case("Layer") {
            Self::Layer
        } else if field.eq_ignore_ascii_case("Marked") {
            Self::Marked
        } else if field.eq_ignore_ascii_case("Start") {
            Self::Start
        } else if field.eq_ignore_ascii_case("End") {
            Self::End
        } else if field.eq_ignore_ascii_case("Style") {
            Self::Style
        } else if field.eq_ignore_ascii_case("Name") || field.eq_ignore_ascii_case("Actor") {
            Self::Name
        } else if field.eq_ignore_ascii_case("MarginL") {
            Self::MarginL
        } else if field.eq_ignore_ascii_case("MarginR") {
            Self::MarginR
        } else if field.eq_ignore_ascii_case("MarginV") {
            Self::MarginV
        } else if field.eq_ignore_ascii_case("Effect") {
            Self::Effect
        } else {
            Self::Unknown
        }
    }
}

pub(crate) fn parse(text: &str) -> Script {
    let mut script = Script::default();
    let mut section = Section::Other;
    let mut embedded = Embedded::default();
    let mut style_fields: Vec<StyleField> = Vec::new();
    let mut event_fields: Vec<EventField> = Vec::new();

    for raw in text.split(['\n', '\r']) {
        let line = normalize(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((next, format)) = header(line) {
            embedded.flush(&mut script);
            section = next;
            if let Some(format) = format {
                script.format = format;
            }
            continue;
        }

        match section {
            Section::Info => parse_info(line, &mut script),
            Section::Styles => parse_styles_line(line, &mut script, &mut style_fields),
            Section::Events => parse_events_line(line, &mut script, &mut event_fields),
            Section::Fonts => {
                if let Some(name) = strip_prefix_ci(line, "fontname:") {
                    embedded.start(&mut script, name.trim_start().to_string(), false);
                } else {
                    embedded.data.push_str(line);
                }
            }
            Section::Graphics => {
                if let Some(name) = strip_prefix_ci(line, "filename:") {
                    embedded.start(&mut script, name.trim_start().to_string(), true);
                } else {
                    embedded.data.push_str(line);
                }
            }
            Section::Other => {}
        }
    }
    embedded.flush(&mut script);
    script
}

fn normalize(line: &str) -> &str {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = line.strip_prefix('\u{feff}').unwrap_or(line);
    line.trim_start_matches([' ', '\t'])
}

fn header(line: &str) -> Option<(Section, Option<ScriptFormat>)> {
    const HEADERS: &[(&str, Section, Option<ScriptFormat>)] = &[
        ("[Script Info]", Section::Info, None),
        ("[V4 Styles]", Section::Styles, Some(ScriptFormat::Ssa)),
        ("[V4+ Styles]", Section::Styles, Some(ScriptFormat::Ass)),
        ("[Events]", Section::Events, None),
        ("[Fonts]", Section::Fonts, None),
        ("[Graphics]", Section::Graphics, None),
    ];
    HEADERS
        .iter()
        .find(|(name, _, _)| strip_prefix_ci(line, name).is_some())
        .map(|&(_, section, format)| (section, format))
}

fn strip_prefix_ci<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    line.get(..prefix.len())
        .filter(|start| start.eq_ignore_ascii_case(prefix))
        .map(|_| &line[prefix.len()..])
}

fn parse_info(line: &str, script: &mut Script) {
    let Some((key, value)) = line.split_once(':') else {
        return;
    };
    let key = key.trim();
    let value = value.trim();

    if key.eq_ignore_ascii_case("PlayResX") {
        script.info.play_res_x = parse_resolution(value);
    } else if key.eq_ignore_ascii_case("PlayResY") {
        script.info.play_res_y = parse_resolution(value);
    } else if key.eq_ignore_ascii_case("LayoutResX") {
        script.info.layout_res_x = parse_resolution(value);
    } else if key.eq_ignore_ascii_case("LayoutResY") {
        script.info.layout_res_y = parse_resolution(value);
    } else if key.eq_ignore_ascii_case("ScaledBorderAndShadow") {
        script.info.scaled_border_and_shadow = Some(parse_bool(value));
    } else if key.eq_ignore_ascii_case("Kerning") {
        script.info.kerning = Some(parse_bool(value));
    } else if key.eq_ignore_ascii_case("WrapStyle") {
        script.info.wrap_style = u8::try_from(parse_int_header(value)).ok();
    } else if key.eq_ignore_ascii_case("Collisions") {
        if value.eq_ignore_ascii_case("Reverse") {
            script.info.collisions = Some(Collisions::Reverse);
        } else if value.eq_ignore_ascii_case("Normal") {
            script.info.collisions = Some(Collisions::Normal);
        }
    } else if key.eq_ignore_ascii_case("YCbCr Matrix") {
        if !value.is_empty() {
            script.info.ycbcr_matrix = Some(parse_ycbcr(value));
        }
    } else if key.eq_ignore_ascii_case("Timer") {
        script.info.timer = Some(parse_double(value));
    } else if key.eq_ignore_ascii_case("ScriptType") {
        let value = value.trim().to_ascii_lowercase();
        if value.ends_with('+') {
            script.format = ScriptFormat::Ass;
        } else if value.contains("4.00") {
            script.format = ScriptFormat::Ssa;
        }
    }
}

fn parse_resolution(value: &str) -> Option<u32> {
    if value.is_empty() {
        return None;
    }
    u32::try_from(parse_int_header(value)).ok()
}

fn parse_bool(value: &str) -> bool {
    let value = value.trim_start();
    value
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("yes"))
        || parse_int_header(value) > 0
}

fn parse_ycbcr(value: &str) -> YcbcrMatrix {
    if value.eq_ignore_ascii_case("none") {
        YcbcrMatrix::None
    } else if value.eq_ignore_ascii_case("tv.601") {
        YcbcrMatrix::Tv601
    } else if value.eq_ignore_ascii_case("pc.601") {
        YcbcrMatrix::Pc601
    } else if value.eq_ignore_ascii_case("tv.709") {
        YcbcrMatrix::Tv709
    } else if value.eq_ignore_ascii_case("pc.709") {
        YcbcrMatrix::Pc709
    } else if value.eq_ignore_ascii_case("tv.240m") {
        YcbcrMatrix::Tv240m
    } else if value.eq_ignore_ascii_case("pc.240m") {
        YcbcrMatrix::Pc240m
    } else if value.eq_ignore_ascii_case("tv.2020") {
        YcbcrMatrix::Tv2020
    } else if value.eq_ignore_ascii_case("pc.2020") {
        YcbcrMatrix::Pc2020
    } else if value.eq_ignore_ascii_case("tv.fcc") {
        YcbcrMatrix::TvFcc
    } else if value.eq_ignore_ascii_case("pc.fcc") {
        YcbcrMatrix::PcFcc
    } else {
        YcbcrMatrix::Unknown
    }
}

fn parse_styles_line(line: &str, script: &mut Script, style_fields: &mut Vec<StyleField>) {
    if let Some(format) = strip_prefix_ci(line, "format:") {
        script.style_format = split_format(format);
        *style_fields = script
            .style_format
            .iter()
            .map(|f| StyleField::from_name(f))
            .collect();
        return;
    }
    let Some(value) = strip_prefix_ci(line, "style:") else {
        return;
    };
    if script.style_format.is_empty() {
        script.style_format = default_style_format(script.format);
        *style_fields = script
            .style_format
            .iter()
            .map(|f| StyleField::from_name(f))
            .collect();
    }
    let style = parse_style(value.trim_start(), style_fields, script.format);
    script.styles.push(style);
}

fn default_style_format(format: ScriptFormat) -> Vec<String> {
    let fields = match format {
        ScriptFormat::Ass => ASS_STYLE_FORMAT,
        ScriptFormat::Ssa => SSA_STYLE_FORMAT,
    };
    fields.iter().map(|field| (*field).to_string()).collect()
}

fn default_event_format(format: ScriptFormat) -> Vec<String> {
    let fields = match format {
        ScriptFormat::Ass => ASS_EVENT_FORMAT,
        ScriptFormat::Ssa => SSA_EVENT_FORMAT,
    };
    fields.iter().map(|field| (*field).to_string()).collect()
}

fn split_format(format: &str) -> Vec<String> {
    format
        .split(',')
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_style(value: &str, format: &[StyleField], script_format: ScriptFormat) -> Style {
    let mut style = Style {
        scale_x: 100.0,
        scale_y: 100.0,
        ..Style::default()
    };
    let mut alpha_level = None;
    let mut position = 0usize;

    for &field in format {
        let Some((token, next)) = next_token(value, position) else {
            break;
        };
        position = next;

        match field {
            StyleField::Name => style.name = token.trim_start_matches('*').to_string(),
            StyleField::Fontname => style.font_name = token.to_string(),
            StyleField::Fontsize => style.font_size = parse_double(token),
            StyleField::PrimaryColour => style.primary_color = parse_color_header(token),
            StyleField::SecondaryColour => style.secondary_color = parse_color_header(token),
            StyleField::OutlineColour => style.outline_color = parse_color_header(token),
            StyleField::BackColour => style.back_color = parse_color_header(token),
            StyleField::Bold => {
                let raw = parse_int_header(token);
                if raw >= 100 {
                    let weight = raw.clamp(100, 900) as u16;
                    style.font_weight = Some(weight);
                    style.bold = weight >= 600;
                } else {
                    style.font_weight = None;
                    style.bold = raw != 0;
                }
            }
            StyleField::Italic => style.italic = parse_int_header(token) != 0,
            StyleField::Underline => style.underline = parse_int_header(token) != 0,
            StyleField::StrikeOut => style.strikeout = parse_int_header(token) != 0,
            StyleField::ScaleX => style.scale_x = parse_double(token),
            StyleField::ScaleY => style.scale_y = parse_double(token),
            StyleField::Spacing => style.spacing = parse_double(token),
            StyleField::Angle => style.angle = parse_double(token),
            StyleField::BorderStyle => style.border_style = parse_int_header(token),
            StyleField::Outline => style.outline = parse_double(token),
            StyleField::Shadow => style.shadow = parse_double(token),
            StyleField::Alignment => style.alignment = parse_int_header(token),
            StyleField::MarginL => style.margin_l = parse_int_header(token),
            StyleField::MarginR => style.margin_r = parse_int_header(token),
            StyleField::MarginV => style.margin_v = parse_int_header(token),
            StyleField::Encoding => style.encoding = parse_int_header(token),
            StyleField::AlphaLevel => alpha_level = Some(parse_int_header(token)),
            StyleField::Unknown => {}
        }
    }

    if style.name.is_empty() {
        style.name = "Default".to_string();
    }
    if style.font_name.is_empty() {
        style.font_name = "Arial".to_string();
    }
    style.scale_x = style.scale_x.max(0.0) / 100.0;
    style.scale_y = style.scale_y.max(0.0) / 100.0;
    style.spacing = style.spacing.max(0.0);
    style.outline = style.outline.max(0.0);
    style.shadow = style.shadow.max(0.0);

    if script_format == ScriptFormat::Ssa
        && let Some(alpha) = alpha_level
    {
        let alpha = alpha.clamp(0, 255) as u8;
        style.primary_color.alpha = alpha;
        style.secondary_color.alpha = alpha;
        style.outline_color.alpha = alpha;
        style.back_color.alpha = alpha;
    }
    style
}

fn parse_events_line(line: &str, script: &mut Script, event_fields: &mut Vec<EventField>) {
    if let Some(format) = strip_prefix_ci(line, "format:") {
        script.event_format = split_format(format);
        *event_fields = script
            .event_format
            .iter()
            .map(|f| EventField::from_name(f))
            .collect();
        return;
    }
    let (kind, rest) = if let Some(rest) = strip_prefix_ci(line, "dialogue:") {
        (EventKind::Dialogue, rest)
    } else if let Some(rest) = strip_prefix_ci(line, "comment:") {
        (EventKind::Comment, rest)
    } else {
        return;
    };
    if script.event_format.is_empty() {
        script.event_format = default_event_format(script.format);
        *event_fields = script
            .event_format
            .iter()
            .map(|f| EventField::from_name(f))
            .collect();
    }
    if let Some(event) = parse_event(kind, rest.trim_start(), event_fields) {
        script.events.push(event);
    }
}

fn parse_event(kind: EventKind, value: &str, format: &[EventField]) -> Option<Event> {
    let mut event = Event {
        kind,
        layer: 0,
        start_cs: 0,
        end_cs: 0,
        style: String::new(),
        name: String::new(),
        margin_l: 0,
        margin_r: 0,
        margin_v: 0,
        effect: String::new(),
        text: String::new(),
        spans: Vec::new(),
    };
    let mut position = 0usize;
    let mut has_text = false;

    for &field in format {
        if field == EventField::Text {
            let text = &value[position.min(value.len())..];
            event.text = text.trim_end_matches([' ', '\t', '\r']).to_string();
            has_text = true;
            break;
        }
        let Some((token, next)) = next_token(value, position) else {
            break;
        };
        position = next;

        match field {
            EventField::Layer => event.layer = parse_int_header(token),
            EventField::Marked => {
                let token = token.rsplit_once('=').map_or(token, |(_, value)| value);
                event.layer = parse_int_header(token);
            }
            EventField::Start => event.start_cs = parse_timecode(token).unwrap_or(0),
            EventField::End => event.end_cs = parse_timecode(token).unwrap_or(0),
            EventField::Style => event.style = token.to_string(),
            EventField::Name => event.name = token.to_string(),
            EventField::MarginL => event.margin_l = parse_int_header(token),
            EventField::MarginR => event.margin_r = parse_int_header(token),
            EventField::MarginV => event.margin_v = parse_int_header(token),
            EventField::Effect => event.effect = token.to_string(),
            EventField::Text | EventField::Unknown => {}
        }
    }

    if !has_text {
        return None;
    }
    event.spans = parse_text(&event.text);
    Some(event)
}

fn next_token(value: &str, position: usize) -> Option<(&str, usize)> {
    let bytes = value.as_bytes();
    let mut start = position;
    while start < bytes.len() && (bytes[start] == b' ' || bytes[start] == b'\t') {
        start += 1;
    }
    if start >= bytes.len() {
        return None;
    }
    let mut end = start;
    while end < bytes.len() && bytes[end] != b',' {
        end += 1;
    }
    let mut trimmed = end;
    while trimmed > start && (bytes[trimmed - 1] == b' ' || bytes[trimmed - 1] == b'\t') {
        trimmed -= 1;
    }
    let next = if end < bytes.len() { end + 1 } else { end };
    Some((&value[start..trimmed], next))
}

pub(crate) fn parse_int_header(value: &str) -> i32 {
    let value = value.trim_start();
    if let Some(digits) = strip_prefix_ci(value, "&h") {
        parse_int_radix(digits, 16)
    } else if let Some(digits) = strip_prefix_ci(value, "0x") {
        parse_int_radix(digits, 16)
    } else {
        parse_int_radix(value, 10)
    }
}

fn parse_color_header(value: &str) -> Color {
    let value = value.trim_start();
    if let Some(digits) = strip_prefix_ci(value, "&h") {
        Color::from_ass(parse_u32_radix(digits, 16))
    } else if let Some(digits) = strip_prefix_ci(value, "0x") {
        Color::from_ass(parse_u32_radix(digits, 16))
    } else {
        Color::from_ass(parse_u32_radix(value, 10))
    }
}

/// Header integers are reduced modulo 2^32 like VSFilter's `scanf`, unlike tag arguments.
fn parse_u32_radix(value: &str, radix: u32) -> u32 {
    let bytes = value.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut negative = false;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        negative = bytes[i] == b'-';
        i += 1;
    }
    if radix == 16
        && i + 1 < bytes.len()
        && bytes[i] == b'0'
        && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
    {
        i += 2;
    }
    let digits_at = i;
    let mut value = 0u32;
    while i < bytes.len() {
        let digit = match bytes[i] {
            b'0'..=b'9' => u32::from(bytes[i] - b'0'),
            b'a'..=b'f' => u32::from(bytes[i] - b'a') + 10,
            b'A'..=b'F' => u32::from(bytes[i] - b'A') + 10,
            _ => break,
        };
        if digit >= radix {
            break;
        }
        value = value.wrapping_mul(radix).wrapping_add(digit);
        i += 1;
    }
    if i == digits_at {
        return 0;
    }
    if negative {
        value.wrapping_neg()
    } else {
        value
    }
}

pub(crate) fn parse_timecode(text: &str) -> Option<u32> {
    let bytes = text.as_bytes();
    let mut position = 0usize;

    let hours = read_int(bytes, &mut position)?;
    expect(bytes, &mut position, b':')?;
    let minutes = read_int(bytes, &mut position)?;
    expect(bytes, &mut position, b':')?;
    let seconds = read_int(bytes, &mut position)?;
    expect(bytes, &mut position, b'.')?;
    let fraction = read_unsigned(bytes, &mut position)?;

    let total_seconds = i128::from(hours)
        .checked_mul(3600)?
        .checked_add(i128::from(minutes).checked_mul(60)?)?
        .checked_add(i128::from(seconds))?;
    let centiseconds = total_seconds
        .checked_mul(100)?
        .checked_add(i128::from(fraction))?;
    u32::try_from(centiseconds).ok()
}

fn skip_whitespace(bytes: &[u8], position: &mut usize) {
    while *position < bytes.len() && bytes[*position].is_ascii_whitespace() {
        *position += 1;
    }
}

fn read_int(bytes: &[u8], position: &mut usize) -> Option<i64> {
    skip_whitespace(bytes, position);
    let mut negative = false;
    if *position < bytes.len() && (bytes[*position] == b'+' || bytes[*position] == b'-') {
        negative = bytes[*position] == b'-';
        *position += 1;
    }
    let magnitude = read_unsigned(bytes, position)?;
    let value = i128::from(magnitude);
    let value = if negative { -value } else { value };
    i64::try_from(value).ok()
}

fn read_unsigned(bytes: &[u8], position: &mut usize) -> Option<u32> {
    let start = *position;
    let mut value = 0u32;
    while *position < bytes.len() && bytes[*position].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(u32::from(bytes[*position] - b'0'));
        *position += 1;
    }
    (*position > start).then_some(value)
}

fn expect(bytes: &[u8], position: &mut usize, byte: u8) -> Option<()> {
    if bytes.get(*position) == Some(&byte) {
        *position += 1;
        Some(())
    } else {
        None
    }
}

#[cfg(test)]
mod collisions_tests {
    use crate::{Collisions, parse_script};

    #[test]
    fn parses_collisions_normal_and_reverse() {
        let rev = parse_script("[Script Info]\nCollisions: Reverse\n");
        assert_eq!(rev.info.collisions, Some(Collisions::Reverse));
        let norm = parse_script("[Script Info]\nCollisions: normal\n");
        assert_eq!(norm.info.collisions, Some(Collisions::Normal));
        let none = parse_script("[Script Info]\nPlayResX: 1280\n");
        assert_eq!(none.info.collisions, None);
    }

    #[test]
    fn parses_numeric_font_weights_and_legacy_bold_flags() {
        let script = parse_script(
            "[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: W400,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,400,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\
Style: W500,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,500,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\
Style: W600,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,600,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\
Style: W700,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,700,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\
Style: LegacyOn,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n\
Style: LegacyOff,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n",
        );
        let style = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        assert_eq!(style("W400").font_weight, Some(400));
        assert_eq!(style("W500").font_weight, Some(500));
        assert_eq!(style("W600").font_weight, Some(600));
        assert_eq!(style("W700").font_weight, Some(700));
        assert!(style("LegacyOn").bold);
        assert_eq!(style("LegacyOn").font_weight, None);
        assert!(!style("LegacyOff").bold);
        assert_eq!(style("LegacyOff").font_weight, None);
    }
}
