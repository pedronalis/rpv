//! Named looks for subtitles: the four the player ships and the ones made in the settings,
//! kept in `sub-styles.conf` beside `rpv.conf`, one per line.
//!
//! "Default" keeps the plain path the player always drew. Every other look reaches plain
//! text (SRT, a sidecar file) through a synthetic ASS script, and styled subtitles (ASS,
//! WebVTT) only when the settings force it, on their main style alone.

use crate::settings::{SubPosition, SubSize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn hex(self) -> String {
        format!("{:02X}{:02X}{:02X}", self.0, self.1, self.2)
    }
    fn parse(text: &str) -> Option<Rgb> {
        let text = text.trim().trim_start_matches('#');
        if text.len() != 6 || !text.is_ascii() {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(&text[i..i + 2], 16).ok();
        Some(Rgb(byte(0)?, byte(2)?, byte(4)?))
    }
    /// The ASS colour with `alpha` (0 opaque, 255 clear).
    fn ass(self, alpha: u8) -> rpv_ass::Color {
        rpv_ass::Color {
            alpha,
            red: self.0,
            green: self.1,
            blue: self.2,
        }
    }
    fn of(color: rpv_ass::Color) -> Rgb {
        Rgb(color.red, color.green, color.blue)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Outline {
    None,
    #[default]
    Thin,
    Thick,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Shadow {
    #[default]
    None,
    Soft,
    Strong,
}

/// The box behind the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Backdrop {
    #[default]
    None,
    Half,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SubStyle {
    pub name: String,
    /// Font family; the renderer's fallback when the system lacks it.
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub size: SubSize,
    pub color: Rgb,
    pub outline: Outline,
    pub outline_color: Rgb,
    pub shadow: Shadow,
    pub backdrop: Backdrop,
}

const WHITE: Rgb = Rgb(0xFF, 0xFF, 0xFF);
const BLACK: Rgb = Rgb(0, 0, 0);

/// Names the player's own looks are saved under; the panel shows them translated.
pub const DEFAULT: &str = "default";
pub const FACTORY: [&str; 4] = [DEFAULT, "classic", "black-box", "yellow"];

/// The looks the player ships, in the panel's order. Their size is `sub-size`.
pub fn factory(size: SubSize) -> Vec<SubStyle> {
    let look = |name: &str, family: &str, bold, color, outline, shadow, backdrop| SubStyle {
        name: name.into(),
        family: family.into(),
        bold,
        italic: false,
        size,
        color,
        outline,
        outline_color: BLACK,
        shadow,
        backdrop,
    };
    vec![
        look(
            DEFAULT,
            "Noto Sans",
            true,
            WHITE,
            Outline::Thin,
            Shadow::None,
            Backdrop::None,
        ),
        look(
            "classic",
            "Noto Sans",
            true,
            WHITE,
            Outline::Thick,
            Shadow::Soft,
            Backdrop::None,
        ),
        look(
            "black-box",
            "Noto Sans",
            false,
            WHITE,
            Outline::None,
            Shadow::None,
            Backdrop::Full,
        ),
        look(
            "yellow",
            "Noto Sans",
            true,
            Rgb(0xFF, 0xE1, 0x4D),
            Outline::Thin,
            Shadow::Soft,
            Backdrop::None,
        ),
    ]
}

impl SubStyle {
    pub fn is_factory(&self) -> bool {
        FACTORY.contains(&self.name.as_str())
    }
    /// Plain text keeps the player's plain path in this look.
    pub fn is_plain(&self) -> bool {
        self.name == DEFAULT
    }
}

/// Every look in the panel's order: the player's, then the saved ones. A saved look that
/// takes a factory name is left out (its line stays in the file).
pub fn all(saved: &[SubStyle], size: SubSize) -> Vec<SubStyle> {
    let mut styles = factory(size);
    styles.extend(saved.iter().filter(|s| !s.is_factory()).cloned());
    styles
}

/// The look called `name`, or "Default" when there is none.
pub fn find(saved: &[SubStyle], size: SubSize, name: &str) -> SubStyle {
    let mut styles = all(saved, size);
    let at = styles.iter().position(|s| s.name == name).unwrap_or(0);
    styles.swap_remove(at)
}

// ---- The file ------------------------------------------------------------------------------

/// `text` safe as one tab-separated field of one line, and as an `rpv.conf` value (which
/// ends at `#` and loses its edge spaces).
pub fn escape(text: &str) -> String {
    let last = text.chars().count().saturating_sub(1);
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '#' => out.push_str("\\h"),
            ' ' if i == 0 || i == last => out.push_str("\\s"),
            // `rpv.conf` trims every kind of space at the edges.
            c if c.is_whitespace() && (i == 0 || i == last) => {
                out.push_str(&format!("\\u{:06X}", u32::from(c)))
            }
            c => out.push(c),
        }
    }
    out
}

pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('h') => out.push('#'),
            Some('s') => out.push(' '),
            Some('u') => {
                let hex: String = chars.by_ref().take(6).collect();
                out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn size_text(size: SubSize) -> &'static str {
    match size {
        SubSize::Small => "small",
        SubSize::Medium => "medium",
        SubSize::Large => "large",
    }
}

/// One line of the file, without its line ending.
pub fn line(style: &SubStyle) -> String {
    format!(
        "{}\tfamily={}\tweight={}\titalic={}\tsize={}\tcolor={}\toutline={}\toutline-color={}\tshadow={}\tbox={}",
        escape(&style.name),
        escape(&style.family),
        if style.bold { 700 } else { 400 },
        if style.italic { "yes" } else { "no" },
        size_text(style.size),
        style.color.hex(),
        match style.outline {
            Outline::None => "none",
            Outline::Thin => "thin",
            Outline::Thick => "thick",
        },
        style.outline_color.hex(),
        match style.shadow {
            Shadow::None => "none",
            Shadow::Soft => "soft",
            Shadow::Strong => "strong",
        },
        match style.backdrop {
            Backdrop::None => "none",
            Backdrop::Half => "half",
            Backdrop::Full => "full",
        },
    )
}

/// The look a line of the file holds; `None` for a comment, a blank line or a line it
/// cannot read. A field it does not know, or cannot read, keeps "Default"'s value.
pub fn parse_line(line: &str) -> Option<SubStyle> {
    let line = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\n', '\r']);
    if line.trim().is_empty() || line.starts_with('#') {
        return None;
    }
    let mut fields = line.split('\t');
    let name = unescape(fields.next()?);
    if name.trim().is_empty() {
        return None;
    }
    let mut style = SubStyle {
        name,
        ..factory(SubSize::Medium).swap_remove(0)
    };
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "family" => style.family = unescape(value),
            "weight" => style.bold = value.parse::<u32>().map_or(style.bold, |w| w >= 600),
            "italic" => style.italic = crate::settings::auto(value).unwrap_or(style.italic),
            "size" => {
                style.size = match value {
                    "small" => SubSize::Small,
                    "medium" => SubSize::Medium,
                    "large" => SubSize::Large,
                    _ => style.size,
                }
            }
            "color" => style.color = Rgb::parse(value).unwrap_or(style.color),
            "outline" => {
                style.outline = match value {
                    "none" => Outline::None,
                    "thin" => Outline::Thin,
                    "thick" => Outline::Thick,
                    _ => style.outline,
                }
            }
            "outline-color" => {
                style.outline_color = Rgb::parse(value).unwrap_or(style.outline_color)
            }
            "shadow" => {
                style.shadow = match value {
                    "none" => Shadow::None,
                    "soft" => Shadow::Soft,
                    "strong" => Shadow::Strong,
                    _ => style.shadow,
                }
            }
            "box" => {
                style.backdrop = match value {
                    "none" => Backdrop::None,
                    "half" => Backdrop::Half,
                    "full" => Backdrop::Full,
                    _ => style.backdrop,
                }
            }
            _ => {}
        }
    }
    Some(style)
}

/// The saved looks of `text`, in file order; a later line with the same name wins.
pub fn parse(text: &str) -> Vec<SubStyle> {
    let mut styles: Vec<SubStyle> = Vec::new();
    for style in text.lines().filter_map(parse_line) {
        match styles.iter_mut().find(|s| s.name == style.name) {
            Some(old) => *old = style,
            None => styles.push(style),
        }
    }
    styles
}

const FILE_HEADER: &str =
    "# rpv subtitle styles: one per line, the name and then its fields, separated by tabs.\n";

/// `original` with the saved looks replaced by `styles`: comments, lines the player cannot
/// read and lines under a factory name stay where they are, so a hand edit is never lost.
pub fn rewrite(original: &str, styles: &[SubStyle]) -> String {
    let mut text: String = original
        .split_inclusive('\n')
        .filter(|l| parse_line(l).is_none_or(|s| s.is_factory()))
        .collect();
    if text.trim().is_empty() {
        text = FILE_HEADER.into();
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    for style in styles.iter().filter(|s| !s.is_factory()) {
        text.push_str(&line(style));
        text.push('\n');
    }
    text
}

/// `sub-styles.conf`, beside `rpv.conf`.
pub fn path() -> PathBuf {
    crate::settings::path().with_file_name("sub-styles.conf")
}

/// The saved looks in `path`; a missing file has none.
pub fn load(path: &Path) -> std::io::Result<Vec<SubStyle>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Writes the saved looks, replacing the file atomically like `rpv.conf`.
pub fn save(path: &Path, styles: &[SubStyle]) -> std::io::Result<()> {
    crate::settings::replace(path, |original| rewrite(original, styles))
}

/// `original` with the lines of look `old` (and of `new`'s name) replaced by `new` where the
/// first of them was, or `new` added at the end; with `new` `None`, those lines go. Every
/// other line stays as it is.
pub fn rewrite_one(original: &str, old: Option<&str>, new: Option<&SubStyle>) -> String {
    let mut text = String::with_capacity(original.len() + 160);
    let mut placed = false;
    let push = |text: &mut String, style: &SubStyle| {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line(style));
        text.push('\n');
    };
    for l in original.split_inclusive('\n') {
        let hit = parse_line(l)
            .is_some_and(|s| Some(s.name.as_str()) == old || new.is_some_and(|n| n.name == s.name));
        if !hit {
            text.push_str(l);
        } else if !placed {
            placed = true;
            if let Some(style) = new {
                push(&mut text, style);
            }
        }
    }
    if !placed && let Some(style) = new {
        if text.trim().is_empty() {
            text = FILE_HEADER.into();
        }
        push(&mut text, style);
    }
    text
}

/// Saves one look against the file as it is now, so a look another player saved meanwhile
/// stays: `new` replaces look `old` (or is added), and `None` takes `old` out. The player's
/// own looks are never written. Refused, with the file unchanged, when `new`'s name is
/// another look's (`AlreadyExists`) or look `old` is no longer there (`NotFound`): another
/// player renamed or deleted it since this one read the file.
pub fn put(path: &Path, old: Option<&str>, new: Option<&SubStyle>) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    if old.is_some_and(|n| FACTORY.contains(&n)) || new.is_some_and(SubStyle::is_factory) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "the player's own looks are not saved",
        ));
    }
    // `replace` holds the folder's lock from the read to the rename.
    let mut refused = None;
    crate::settings::replace(path, |original| {
        refused = conflict(original, old, new);
        match refused {
            Some(_) => original.to_owned(),
            None => rewrite_one(original, old, new),
        }
    })?;
    match refused {
        Some(kind) => Err(Error::new(kind, "the saved looks changed meanwhile")),
        None => Ok(()),
    }
}

/// Why `new` cannot go in place of `old` in `original`, if it cannot.
fn conflict(
    original: &str,
    old: Option<&str>,
    new: Option<&SubStyle>,
) -> Option<std::io::ErrorKind> {
    let names: Vec<String> = original
        .lines()
        .filter_map(parse_line)
        .map(|s| s.name)
        .collect();
    if new.is_some_and(|n| {
        names
            .iter()
            .any(|s| *s == n.name && Some(s.as_str()) != old)
    }) {
        Some(std::io::ErrorKind::AlreadyExists)
    } else if new.is_some() && old.is_some_and(|o| !names.iter().any(|s| s == o)) {
        Some(std::io::ErrorKind::NotFound)
    } else {
        None
    }
}

/// `base`, or `base 2`, `base 3`… : the first that `taken` refuses.
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = base.trim();
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|name| !taken(name))
        .expect("a free name")
}

// ---- Editing in the settings ---------------------------------------------------------------

/// The six colours the panel offers, for the text and for its outline.
pub const SWATCHES: [Rgb; 6] = [
    WHITE,
    Rgb(0xFF, 0xF1, 0xA0),
    Rgb(0xA9, 0xEC, 0xF6),
    Rgb(0xBD, 0xF0, 0xA9),
    Rgb(0xC9, 0xC9, 0xC9),
    BLACK,
];

/// A field of a look the settings change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Weight,
    Italic,
    Size,
    Color,
    Outline,
    OutlineColor,
    Shadow,
    Backdrop,
}

/// The swatch of `color`; a colour none of them is (a copied one) comes after the six.
pub fn swatch(color: Rgb) -> usize {
    SWATCHES
        .iter()
        .position(|&s| s == color)
        .unwrap_or(SWATCHES.len())
}

impl Field {
    /// The choice `style` shows active, in the panel's order: Normal/Negrito, Ligado/Desligado,
    /// the sizes, the swatches, None/Thin/Thick, None/Soft/Strong, None/Box.
    pub fn active(self, style: &SubStyle) -> usize {
        match self {
            Field::Weight => usize::from(style.bold),
            Field::Italic => usize::from(!style.italic),
            Field::Size => match style.size {
                SubSize::Small => 0,
                SubSize::Medium => 1,
                SubSize::Large => 2,
            },
            Field::Color => swatch(style.color),
            Field::Outline => match style.outline {
                Outline::None => 0,
                Outline::Thin => 1,
                Outline::Thick => 2,
            },
            Field::OutlineColor => swatch(style.outline_color),
            Field::Shadow => match style.shadow {
                Shadow::None => 0,
                Shadow::Soft => 1,
                Shadow::Strong => 2,
            },
            Field::Backdrop => usize::from(style.backdrop != Backdrop::None),
        }
    }

    /// Sets choice `i` of the field on `style`. A choice past the field's, the copied colour
    /// and "Caixa" on a box already there change nothing, so a half box stays half.
    pub fn set(self, style: &mut SubStyle, i: usize) {
        if i == self.active(style) {
            return;
        }
        match (self, i) {
            (Field::Weight, 0 | 1) => style.bold = i == 1,
            (Field::Italic, 0 | 1) => style.italic = i == 0,
            (Field::Size, 0..=2) => {
                style.size = [SubSize::Small, SubSize::Medium, SubSize::Large][i]
            }
            (Field::Color, 0..=5) => style.color = SWATCHES[i],
            (Field::Outline, 0..=2) => {
                style.outline = [Outline::None, Outline::Thin, Outline::Thick][i]
            }
            (Field::OutlineColor, 0..=5) => style.outline_color = SWATCHES[i],
            (Field::Shadow, 0..=2) => {
                style.shadow = [Shadow::None, Shadow::Soft, Shadow::Strong][i]
            }
            (Field::Backdrop, 0) => style.backdrop = Backdrop::None,
            (Field::Backdrop, 1) => style.backdrop = Backdrop::Full,
            _ => {}
        }
    }
}

// ---- The ASS look --------------------------------------------------------------------------

/// The synthetic script's height; sizes below are in its pixels.
const PLAY_RES_Y: f64 = 1080.0;
/// "Medium": the plain path's em (a 24th of the picture) in ASS font size, which counts
/// ascender plus descender (about 1.36 em in Noto Sans and Open Sans).
const MEDIUM: f64 = PLAY_RES_Y / 24.0 * 1.36;
const SIZES: [(SubSize, f64); 3] = [
    (SubSize::Small, 0.8),
    (SubSize::Medium, 1.0),
    (SubSize::Large, 1.25),
];
const OUTLINES: [(Outline, f64); 3] = [
    (Outline::None, 0.0),
    (Outline::Thin, 2.5),
    (Outline::Thick, 5.0),
];
const SHADOWS: [(Shadow, f64); 3] = [
    (Shadow::None, 0.0),
    (Shadow::Soft, 2.0),
    (Shadow::Strong, 3.5),
];
/// The box's room around the text.
const BOX_PAD: f64 = 10.0;

fn scale_of(size: SubSize) -> f64 {
    SIZES
        .iter()
        .find(|(s, _)| *s == size)
        .map_or(1.0, |(_, k)| *k)
}

/// Puts `look` on an ASS style of a script `play_res_y` pixels high; alignment and margins
/// stay the script's.
pub fn apply(style: &mut rpv_ass::Style, look: &SubStyle, play_res_y: f64) {
    let unit = play_res_y / PLAY_RES_Y;
    if !look.family.trim().is_empty() {
        style.font_name = look.family.clone();
    }
    style.font_size = MEDIUM * scale_of(look.size) * unit;
    style.primary_color = look.color.ass(0);
    style.bold = look.bold;
    style.italic = look.italic;
    style.scale_x = 1.0;
    style.scale_y = 1.0;
    style.spacing = 0.0;
    style.angle = 0.0;
    let outline = OUTLINES
        .iter()
        .find(|(o, _)| *o == look.outline)
        .map_or(0.0, |(_, w)| *w);
    let shadow = SHADOWS
        .iter()
        .find(|(s, _)| *s == look.shadow)
        .map_or(0.0, |(_, w)| *w);
    match look.backdrop {
        Backdrop::None => {
            style.border_style = 1;
            style.outline = outline * unit;
            style.outline_color = look.outline_color.ass(0);
            style.shadow = shadow * unit;
            // A soft shadow is half seen.
            let alpha = if look.shadow == Shadow::Soft { 0x80 } else { 0 };
            style.back_color = BLACK.ass(alpha);
        }
        // An opaque box: drawn in the outline colour, as libass does; no shadow box under it.
        Backdrop::Half | Backdrop::Full => {
            style.border_style = 3;
            style.outline = BOX_PAD * unit;
            let alpha = if look.backdrop == Backdrop::Half {
                0x80
            } else {
                0
            };
            style.outline_color = look.outline_color.ass(alpha);
            style.shadow = 0.0;
            style.back_color = look.outline_color.ass(alpha);
        }
    }
}

/// The script plain text is drawn with: one `Default` style at the bottom or the top,
/// wrapped at 80 % of the width, for a picture `aspect` wide per unit of height.
pub fn header(position: SubPosition, aspect: f64) -> String {
    let width = (PLAY_RES_Y * aspect.clamp(0.25, 8.0)).round() as i32;
    let side = width / 10;
    let alignment = match position {
        SubPosition::Bottom => 2,
        SubPosition::Top => 8,
    };
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {width}\nPlayResY: {}\nWrapStyle: 0\nScaledBorderAndShadow: yes\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV\nStyle: Default,Noto Sans,{},&H00FFFFFF,&H00000000,&H80000000,-1,0,1,2,0,{alignment},{side},{side},{}\n[Events]\n",
        PLAY_RES_Y as i32,
        MEDIUM.round() as i32,
        (PLAY_RES_Y / 12.0) as i32,
    )
}

/// What a scene forces on the renderer: the look and the style it goes on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Forced {
    pub style: String,
    pub look: SubStyle,
}

/// Puts `forced` on its style of `script`, before the renderer is built.
pub fn force(script: &mut rpv_ass::Script, forced: &Forced) {
    let play_res_y = f64::from(script.info.play_res().1);
    for style in script
        .styles
        .iter_mut()
        .filter(|s| s.name.eq_ignore_ascii_case(&forced.style))
    {
        apply(style, &forced.look, play_res_y);
    }
}

/// `event` without the override tags that would undo a forced look: font, size,
/// colours, outline and shadow. Placement, movement, clips, fades, drawings, and
/// inline bold/italic emphasis (`\b`, `\i`) stay.
pub fn strip(event: &mut rpv_ass::Event) {
    use rpv_ass::{Span, Tag};
    fn keep(tags: &mut Vec<Tag>) {
        tags.retain_mut(|t| match t {
            Tag::Transform(t) => {
                keep(&mut t.tags);
                !t.tags.is_empty()
            }
            Tag::FontName(_)
            | Tag::FontSize(_)
            | Tag::ScaleX(_)
            | Tag::ScaleY(_)
            | Tag::ResetScale
            | Tag::Color { .. }
            | Tag::Alpha { .. }
            | Tag::Border { .. }
            | Tag::Shadow { .. }
            | Tag::Reset(Some(_)) => false,
            _ => true,
        });
    }
    for span in &mut event.spans {
        if let Span::Tags(tags) = span {
            keep(tags);
        }
    }
    event
        .spans
        .retain(|s| !matches!(s, Span::Tags(tags) if tags.is_empty()));
}

/// An event placed by hand (`\pos`, `\move`), drawn (`\p`) or sung (`\k`): a sign or
/// a song, not dialogue.
fn is_sign(event: &rpv_ass::Event) -> bool {
    use rpv_ass::{Span, Tag};
    event.spans.iter().any(|s| {
        matches!(s, Span::Tags(tags) if tags.iter().any(|t| matches!(
            t,
            Tag::Position { .. } | Tag::Move { .. } | Tag::DrawingScale(1..) | Tag::Karaoke { .. }
        )))
    })
}

fn count(counts: &mut Vec<(String, usize)>, event: &rpv_ass::Event) {
    if is_sign(event) {
        return;
    }
    let name = event.style.trim_start_matches('*');
    match counts
        .iter_mut()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
    {
        Some((_, n)) => *n += 1,
        None => counts.push((name.to_owned(), 1)),
    }
}

/// The most used style; "Default" wins a tie, then the first name in alphabetical order.
fn most_used(counts: &[(String, usize)]) -> Option<String> {
    counts
        .iter()
        .max_by(|(a, n), (b, m)| {
            n.cmp(m)
                .then_with(|| {
                    a.eq_ignore_ascii_case("Default")
                        .cmp(&b.eq_ignore_ascii_case("Default"))
                })
                .then_with(|| b.to_lowercase().cmp(&a.to_lowercase()))
        })
        .map(|(name, _)| name.clone())
}

/// The dialogue style of the loaded cues: the one most events use without being placed by
/// hand, drawn or sung.
pub fn main_style(cues: &[crate::subtitle::Cue]) -> Option<String> {
    let mut counts = Vec::new();
    for cue in cues.iter().filter_map(|c| c.ass.as_ref()) {
        count(&mut counts, &cue.event);
    }
    most_used(&counts)
}

/// The dialogue style of one track, counted over every event loaded since the track was
/// chosen, so a stretch of songs or signs in the loaded window does not move a forced look.
#[derive(Debug, Default)]
pub struct MainStyle {
    track: Option<u32>,
    header: u64,
    seen: std::collections::HashSet<(i64, u32)>,
    counts: Vec<(String, usize)>,
}

impl MainStyle {
    /// Counts the events of `cues` not seen yet on `track` of the script headed by `header`;
    /// returns the dialogue style. Another track or another file's header starts over, so a
    /// style elected in the previous file is never forced on names this one lacks.
    pub fn update(
        &mut self,
        track: Option<u32>,
        header: &str,
        cues: &[crate::subtitle::Cue],
    ) -> Option<String> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        header.hash(&mut hasher);
        let header = hasher.finish();
        if track != self.track || header != self.header {
            *self = Self {
                track,
                header,
                ..Self::default()
            };
        }
        for cue in cues.iter().filter_map(|c| c.ass.as_ref()) {
            if self.seen.insert((cue.start_ms, cue.read_order)) {
                count(&mut self.counts, &cue.event);
            }
        }
        most_used(&self.counts)
    }
}

/// `cues` with the look tags stripped from the events of `style`. An event `previous`
/// already holds stripped keeps that copy, so the renderer and the shown picture see no change.
pub fn forced_cues(
    cues: &[crate::subtitle::Cue],
    style: &str,
    previous: &[crate::subtitle::Cue],
) -> Vec<crate::subtitle::Cue> {
    cues.iter()
        .map(|cue| {
            let Some(ass) = cue.ass.as_ref().filter(|a| {
                a.event
                    .style
                    .trim_start_matches('*')
                    .eq_ignore_ascii_case(style)
            }) else {
                return cue.clone();
            };
            let mut stripped = cue.clone();
            strip(&mut std::sync::Arc::make_mut(stripped.ass.as_mut().unwrap()).event);
            let event = &stripped.ass.as_ref().unwrap().event;
            // A previous scene that was not forced holds the event with its tags: never reuse it.
            previous
                .iter()
                .find(|p| {
                    p.start == cue.start
                        && p.ass
                            .as_ref()
                            .is_some_and(|o| o.read_order == ass.read_order && o.event == *event)
                })
                .cloned()
                .unwrap_or(stripped)
        })
        .collect()
}

/// The nearest of `steps` to `value`.
fn nearest<T: Copy>(steps: &[(T, f64)], value: f64) -> T {
    steps
        .iter()
        .min_by(|a, b| (a.1 - value).abs().total_cmp(&(b.1 - value).abs()))
        .unwrap()
        .0
}

/// A new look called `name` copied from the main style of the episode's script (`header`,
/// the ASS track's own) as its loaded cues use it.
pub fn copy(header: &str, cues: &[crate::subtitle::Cue], name: &str) -> Option<SubStyle> {
    let script = rpv_ass::parse_script(header);
    let main = main_style(cues)?;
    let style = script
        .styles
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&main))?;
    let unit = PLAY_RES_Y / f64::from(script.info.play_res().1);
    // The box is drawn in the outline colour.
    let backdrop = match (style.border_style, style.outline_color.alpha) {
        (3, 0..=0x3F) => Backdrop::Full,
        (3, _) => Backdrop::Half,
        _ => Backdrop::None,
    };
    Some(SubStyle {
        name: name.into(),
        family: style.font_name.trim_start_matches('@').into(),
        bold: style.bold,
        italic: style.italic,
        size: nearest(&SIZES, style.font_size * unit / MEDIUM),
        color: Rgb::of(style.primary_color),
        outline: nearest(&OUTLINES, style.outline * unit),
        outline_color: Rgb::of(style.outline_color),
        shadow: nearest(&SHADOWS, style.shadow * unit),
        backdrop,
    })
}

// ---- Plain text as ASS ---------------------------------------------------------------------

/// Plain text as ASS event text: line breaks become `\N`, a brace stays a brace, and a
/// backslash stays a backslash (a word joiner keeps it from reading as an escape).
pub fn event_text(plain: &str) -> String {
    let mut out = String::with_capacity(plain.len());
    let mut chars = plain.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push('\\');
                if matches!(chars.peek(), Some('N' | 'n' | 'h' | '{' | '}')) {
                    out.push('\u{2060}');
                }
            }
            '{' => out.push_str("\\{"),
            '\n' => out.push_str("\\N"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Read orders per millisecond of start: room for this many cues starting together.
const SAME_START: u32 = 16;

/// Plain cues as `Default` events of the synthetic script. A cue already converted in
/// `previous` keeps its event, so the renderer and the shown picture see no change.
pub fn plain_as_ass(
    cues: &[crate::subtitle::Cue],
    previous: &[crate::subtitle::Cue],
) -> Vec<crate::subtitle::Cue> {
    let mut out: Vec<crate::subtitle::Cue> = Vec::with_capacity(cues.len());
    let used = |out: &[crate::subtitle::Cue], order: u32| {
        out.iter()
            .any(|c| c.ass.as_ref().is_some_and(|a| a.read_order == order))
    };
    for cue in cues
        .iter()
        .filter(|c| c.bitmap.is_none() && !c.text.is_empty())
    {
        let start_ms = (cue.start * 1000.0).round().max(0.0) as i64;
        let end_ms = (cue.end * 1000.0).round().max(0.0) as i64;
        // The renderer keeps one event per read order, so a cue keeps its read order for as
        // long as it stays loaded and a new cue never takes one still in use.
        if let Some(old) = previous.iter().find(|p| {
            p.start == cue.start
                && p.end == cue.end
                && p.text == cue.text
                && p.styled_text == cue.styled_text
                && p.ass.as_ref().is_some_and(|a| !used(&out, a.read_order))
        }) {
            out.push(old.clone());
            continue;
        }
        let base = (start_ms as u32).wrapping_mul(SAME_START);
        let free = (0..SAME_START)
            .map(|k| base.wrapping_add(k))
            .find(|&order| {
                !used(&out, order)
                    && !previous
                        .iter()
                        .any(|p| p.ass.as_ref().is_some_and(|a| a.read_order == order))
            });
        // shortcut: more than SAME_START cues on one millisecond drop the rest; none seen yet.
        let Some(read_order) = free else {
            continue;
        };
        let payload = cue
            .styled_text
            .clone()
            .unwrap_or_else(|| event_text(&cue.text));
        let packet = rpv_core::Packet {
            stream: 0,
            pts: Some(start_ms),
            dts: None,
            duration: Some((end_ms - start_ms).max(1)),
            keyframe: true,
            data: format!("{read_order},0,Default,,0,0,0,,{payload}").into_bytes(),
        };
        if let Some(mut converted) =
            crate::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 })
        {
            converted.text = cue.text.clone();
            converted.styled_text = cue.styled_text.clone();
            converted.start = cue.start;
            converted.end = cue.end;
            out.push(converted);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mine() -> SubStyle {
        SubStyle {
            name: "Meu anime".into(),
            family: "Open Sans".into(),
            bold: true,
            italic: false,
            size: SubSize::Large,
            color: Rgb(0xF4, 0xF1, 0xE6),
            outline: Outline::Thick,
            outline_color: Rgb(0x1B, 0x24, 0x40),
            shadow: Shadow::Strong,
            backdrop: Backdrop::Half,
        }
    }

    #[test]
    fn a_look_comes_back_whole_with_any_name() {
        for name in [
            "Meu anime",
            "tab\there",
            "back\\slash \\t",
            "#hash # inside",
            " edge spaces ",
            "linha\nquebrada\r",
            "Ação é ótima",
            "我的动画",
            "アニメ字幕",
            "a=b",
            "\\",
            "アニメ\u{3000}",
            "\u{a0}x\u{2003}",
        ] {
            let style = SubStyle {
                name: name.into(),
                family: format!("{name} Sans"),
                ..mine()
            };
            let text = rewrite("", std::slice::from_ref(&style));
            assert_eq!(parse(&text), vec![style], "{name:?} in {text:?}");
            // The same text is the active name in `rpv.conf`.
            let conf =
                crate::settings::rewrite("", &[(crate::settings::Key::SubStyle, escape(name))]);
            assert_eq!(
                crate::settings::Settings::parse(&conf).sub_style,
                name,
                "{conf:?}"
            );
        }
    }

    #[test]
    fn a_save_keeps_comments_and_lines_it_cannot_read_and_never_writes_the_factory_looks() {
        let original = "# mine\nnot a style line? \t\n\tfamily=nameless\nOld\tcolor=112233\nclassic\tcolor=FF0000\n";
        let text = rewrite(original, &[mine(), factory(SubSize::Medium).remove(1)]);
        assert_eq!(
            text,
            format!(
                "# mine\n\tfamily=nameless\nclassic\tcolor=FF0000\n{}\n",
                line(&mine())
            ),
            "the old saved look is replaced, the factory one never written"
        );
    }

    #[test]
    fn an_unknown_or_broken_field_keeps_the_default_value() {
        let style =
            parse_line("A\tcolor=zz\tweight=bold\tsize=huge\tnew-field=1\toutline=thick").unwrap();
        let default = factory(SubSize::Medium).remove(0);
        assert_eq!(style.color, default.color);
        assert_eq!(style.bold, default.bold);
        assert_eq!(style.size, default.size);
        assert_eq!(style.outline, Outline::Thick);
    }

    #[test]
    fn a_factory_name_finds_the_factory_look_and_an_unknown_one_finds_default() {
        let saved = vec![
            mine(),
            SubStyle {
                name: "classic".into(),
                ..mine()
            },
        ];
        assert_eq!(find(&saved, SubSize::Small, "Meu anime"), mine());
        let classic = find(&saved, SubSize::Small, "classic");
        assert!(classic.is_factory());
        assert_eq!(
            classic.size,
            SubSize::Small,
            "factory looks follow sub-size"
        );
        assert!(find(&saved, SubSize::Small, "gone").is_plain());
        assert_eq!(all(&saved, SubSize::Medium).len(), 5);
    }

    #[test]
    fn plain_text_never_reads_as_ass_markup() {
        for text in [
            "{\\p1}m 0 0 l 10 10",
            "a\\Nb",
            "c:\\new\\h",
            "{\\b1}x}",
            "x\ny",
        ] {
            let packet = format!("0,0,Default,,0,0,0,,{}", event_text(text));
            let spans = rpv_ass::parse_packet(
                &rpv_core::Packet {
                    stream: 0,
                    pts: Some(0),
                    dts: None,
                    duration: Some(1000),
                    keyframe: true,
                    data: packet.into_bytes(),
                },
                rpv_core::Rational { num: 1, den: 1000 },
            )
            .unwrap()
            .event
            .spans;
            let mut shown = String::new();
            for span in &spans {
                match span {
                    rpv_ass::Span::Text(t) => shown.push_str(&t.replace('\u{2060}', "")),
                    rpv_ass::Span::Break(rpv_ass::LineBreak::Hard) => shown.push('\n'),
                    other => panic!("{text:?} produced {other:?}"),
                }
            }
            assert_eq!(shown, text);
        }
    }

    fn cue(start: f64, text: &str) -> crate::subtitle::Cue {
        crate::subtitle::Cue {
            start,
            end: start + 2.0,
            text: text.into(),
            styled_text: None,
            ass: None,
            bitmap: None,
            webvtt: None,
        }
    }

    #[test]
    fn plain_cues_keep_their_events_and_read_orders_across_scenes() {
        let first = plain_as_ass(&[cue(1.0, "um"), cue(1.0, "dois"), cue(5.0, "três")], &[]);
        let orders: Vec<u32> = first
            .iter()
            .map(|c| c.ass.as_ref().unwrap().read_order)
            .collect();
        assert_eq!(orders, [16000, 16001, 80000]);
        assert_eq!(first[0].ass.as_ref().unwrap().start_ms, 1000);
        assert_eq!(first[0].ass.as_ref().unwrap().end_ms, 3000);
        // The window moves on: the cues still loaded are the same events.
        let second = plain_as_ass(
            &[cue(1.0, "dois"), cue(5.0, "três"), cue(9.0, "quatro")],
            &first,
        );
        assert!(std::sync::Arc::ptr_eq(
            second[1].ass.as_ref().unwrap(),
            first[2].ass.as_ref().unwrap()
        ));
        // "dois" keeps its read order though "um", before it, is gone.
        assert_eq!(second[0].ass.as_ref().unwrap().read_order, 16001);
        // A new cue on the same start never takes a read order still loaded.
        let third = plain_as_ass(&[cue(1.0, "dois"), cue(1.0, "um de novo")], &second);
        let orders: Vec<u32> = third
            .iter()
            .map(|c| c.ass.as_ref().unwrap().read_order)
            .collect();
        assert_eq!(orders, [16001, 16000]);
    }

    fn ass_cue(style: &str, text: &str) -> crate::subtitle::Cue {
        let packet = rpv_core::Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: Some(1000),
            keyframe: true,
            data: format!("0,0,{style},,0,0,0,,{text}").into_bytes(),
        };
        crate::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap()
    }

    const SCRIPT: &str = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Open Sans,78,&H00E6F1F4,&H000000FF,&H0040241B,&H00000000,-1,0,0,0,100,100,0,0,1,5,3,2,120,120,60,1\nStyle: Sign,Arial,40,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,8,10,10,10,1\n[Events]\n";

    #[test]
    fn the_copy_takes_the_dialogue_style_not_the_signs() {
        let cues = [
            ass_cue("Sign", "{\\pos(10,10)}A"),
            ass_cue("Sign", "{\\pos(20,10)}B"),
            ass_cue("Sign", "{\\p1}m 0 0 l 1 1{\\p0}"),
            ass_cue("Default", "fala"),
            ass_cue("Sign", "{\\an8}sem posição"),
        ];
        let copied = copy(SCRIPT, &cues, "Bokurano").unwrap();
        assert_eq!(
            copied,
            SubStyle {
                name: "Bokurano".into(),
                family: "Open Sans".into(),
                bold: true,
                italic: false,
                // 78 px over a 1080 script against Medium's ~61.
                size: SubSize::Large,
                color: Rgb(0xF4, 0xF1, 0xE6),
                outline: Outline::Thick,
                outline_color: Rgb(0x1B, 0x24, 0x40),
                shadow: Shadow::Strong,
                backdrop: Backdrop::None,
            }
        );
        // One each: "Default" wins the tie.
        let tie = [ass_cue("Sign", "a"), ass_cue("Default", "b")];
        assert_eq!(main_style(&tie).as_deref(), Some("Default"));
        let forced = forced_cues(&cues, "default", &[]);
        assert!(std::sync::Arc::ptr_eq(
            forced[0].ass.as_ref().unwrap(),
            cues[0].ass.as_ref().unwrap()
        ));
        assert!(!std::sync::Arc::ptr_eq(
            forced[3].ass.as_ref().unwrap(),
            cues[3].ass.as_ref().unwrap()
        ));
        let again = forced_cues(&cues, "Default", &forced);
        assert!(std::sync::Arc::ptr_eq(
            again[3].ass.as_ref().unwrap(),
            forced[3].ass.as_ref().unwrap()
        ));
        // Turned on over a scene that was not forced: the tags still go.
        let tagged = [ass_cue(
            "Default",
            "{\\c&H0000FF&\\rSign\\t(0,500,\\fs90\\blur2)}fala",
        )];
        let forced = forced_cues(&tagged, "Default", &tagged);
        let spans = &forced[0].ass.as_ref().unwrap().event.spans;
        let tags: Vec<&rpv_ass::Tag> = spans
            .iter()
            .filter_map(|s| match s {
                rpv_ass::Span::Tags(t) => Some(t),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            matches!(tags[..], [rpv_ass::Tag::Transform(t)] if matches!(t.tags[..], [rpv_ass::Tag::Blur(_)])),
            "{tags:?}"
        );
    }

    #[test]
    fn the_main_style_of_a_track_holds_through_a_song() {
        let mut main = MainStyle::default();
        let mut talk: Vec<crate::subtitle::Cue> = (0..3)
            .map(|i| {
                let mut c = ass_cue("Main", "fala");
                std::sync::Arc::make_mut(c.ass.as_mut().unwrap()).read_order = i;
                c
            })
            .collect();
        assert_eq!(main.update(Some(2), "", &talk).as_deref(), Some("Main"));
        // The window moves to the opening: sung lines and one unplaced song line.
        let song: Vec<crate::subtitle::Cue> = (10..14)
            .map(|i| {
                let mut c = ass_cue(if i == 10 { "OP" } else { "OP-k" }, "{\\k20}la");
                if i == 10 {
                    c = ass_cue("OP", "la la");
                }
                std::sync::Arc::make_mut(c.ass.as_mut().unwrap()).read_order = i;
                c
            })
            .collect();
        assert_eq!(main.update(Some(2), "", &song).as_deref(), Some("Main"));
        assert_eq!(
            main_style(&song).as_deref(),
            Some("OP"),
            "the window alone moves"
        );
        // Another track starts over.
        talk.truncate(1);
        assert_eq!(main.update(Some(3), "", &song).as_deref(), Some("OP"));
    }

    #[test]
    fn another_file_on_the_same_track_elects_its_own_main_style() {
        let cues = |style: &str, n: u32| -> Vec<crate::subtitle::Cue> {
            (0..n)
                .map(|i| {
                    let mut c = ass_cue(style, "fala");
                    std::sync::Arc::make_mut(c.ass.as_mut().unwrap()).read_order = i;
                    c
                })
                .collect()
        };
        let mut main = MainStyle::default();
        let first = cues("Main", 5);
        assert_eq!(
            main.update(Some(3), "Style: Main", &first).as_deref(),
            Some("Main")
        );
        // The next episode, opened without closing the player: same track number, other styles.
        let second = cues("Dialogue", 2);
        assert_eq!(
            main.update(Some(3), "Style: Dialogue", &second).as_deref(),
            Some("Dialogue")
        );
    }

    /// The two tracks of Bokurano 18, with their own style lines and events.
    #[test]
    fn the_copy_of_bokurano_18_follows_each_track() {
        const HEAD: &str = "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Bokurano,Continuum Bold,53,&H00DED0C8,&H000019FF,&H003E221B,&H00000000,0,0,0,0,100,100,0.5,0,1,3.5,0,2,60,60,33,0\nStyle: Padrão CR,Trebuchet MS,45,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,1,1,2,40,40,15,1\nStyle: TS,Arial Rounded MT,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,0,0,0,1\n[Events]\n";
        let sign = ass_cue(
            "TS",
            "{\\bord0\\fs31\\fnArchangelsk\\pos(138.958,530.473)}Animation Work: GONZO",
        );
        let english = [
            sign.clone(),
            ass_cue("Bokurano", "When did you decide this?"),
            ass_cue("Bokurano", "Late last night."),
        ];
        let english = copy(HEAD, &english, "Bokurano").unwrap();
        // 53 px over 720 is ~80 at 1080: Large; a 3.5 outline is ~5: Thick, navy.
        assert_eq!(
            (
                english.family.as_str(),
                english.size,
                english.outline,
                english.outline_color
            ),
            (
                "Continuum Bold",
                SubSize::Large,
                Outline::Thick,
                Rgb(0x1B, 0x22, 0x3E)
            )
        );
        assert_eq!(
            (english.bold, english.color, english.shadow),
            (false, Rgb(0xC8, 0xD0, 0xDE), Shadow::None)
        );
        let portuguese = [
            sign,
            ass_cue("Padrão CR", "Ontem à noite."),
            ass_cue("Padrão CR", "Houve muitos problemas ao longo do caminho."),
        ];
        let portuguese = copy(HEAD, &portuguese, "Bokurano").unwrap();
        assert_eq!(
            portuguese,
            SubStyle {
                name: "Bokurano".into(),
                family: "Trebuchet MS".into(),
                bold: true,
                italic: false,
                size: SubSize::Medium,
                color: Rgb(0xFF, 0xFF, 0xFF),
                outline: Outline::Thin,
                outline_color: Rgb(0, 0, 0),
                shadow: Shadow::Soft,
                backdrop: Backdrop::None,
            }
        );
    }

    #[test]
    fn forcing_changes_only_the_main_style_and_strips_only_the_look_tags() {
        let mut script = rpv_ass::parse_script(SCRIPT);
        let look = SubStyle {
            family: "Noto Serif".into(),
            backdrop: Backdrop::None,
            ..mine()
        };
        force(
            &mut script,
            &Forced {
                style: "default".into(),
                look: look.clone(),
            },
        );
        let main = &script.styles[0];
        assert_eq!(main.font_name, "Noto Serif");
        assert_eq!(Rgb::of(main.primary_color), look.color);
        assert_eq!(
            (main.alignment, main.margin_v),
            (2, 60),
            "placement stays the script's"
        );
        assert_eq!(script.styles[1].font_name, "Arial", "signs keep their look");
        let mut event = ass_cue(
            "Default",
            "{\\fnComic\\c&H0000FF&\\bord9\\shad4\\b1\\i1\\fs90\\pos(5,5)\\fad(100,100)}fala",
        )
        .ass
        .unwrap()
        .event
        .clone();
        strip(&mut event);
        let rpv_ass::Span::Tags(tags) = &event.spans[0] else {
            panic!("{:?}", event.spans)
        };
        assert_eq!(
            tags.len(),
            4,
            "bold, italic, position and fade stay: {tags:?}"
        );
    }

    #[test]
    fn the_font_list_puts_the_episode_fonts_first_and_names_each_family_once() {
        let system = rpv_text::catalog::Catalog::discover(&[], None).families();
        let mut sorted = system.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(system, sorted);
        let mut once = system.clone();
        once.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        assert_eq!(system, once);
        // An episode font goes first even when the system has it too.
        let Some(file) = std::fs::read_dir("/usr/share/fonts/google-noto-vf")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "ttf"))
        else {
            eprintln!("skipping the attachment half: no Noto variable font");
            return;
        };
        let attached = vec![("episode.ttf".to_owned(), std::fs::read(&file).unwrap())];
        let catalog = rpv_text::catalog::Catalog::discover(&attached, None);
        let families = catalog.families();
        assert!(catalog.has_family(&families[0]), "{families:?}");
        assert!(
            system.iter().any(|f| f.eq_ignore_ascii_case(&families[0])),
            "the attached family is a system one here, listed once and first: {:?}",
            &families[..3]
        );
        assert_eq!(families.len(), system.len());
    }

    #[test]
    fn a_half_box_is_drawn_half_seen_behind_the_text() {
        let header = header(SubPosition::Bottom, 16.0 / 9.0);
        let mut script = rpv_ass::parse_script(&header);
        force(
            &mut script,
            &Forced {
                style: "Default".into(),
                look: mine(),
            },
        );
        let fonts = rpv_assrender::FontSelector::new(&[], &script.fonts);
        let mut renderer = rpv_assrender::Renderer::new(&script, fonts);
        renderer.set_frame_size(1920, 1080, 1920, 1080);
        let cues = plain_as_ass(&[cue(0.0, "Meu anime")], &[]);
        let events: Vec<_> = cues.iter().map(|c| c.ass.as_deref().unwrap()).collect();
        renderer.sync_events(&events);
        let frame = renderer.render(500);
        let fill = frame
            .images
            .iter()
            .find(|i| i.color == 0xF4F1_E600)
            .expect("the text in its colour");
        let backdrop = frame
            .images
            .iter()
            .find(|i| i.color == 0x1B24_4080)
            .expect("a half-seen box in the outline colour");
        assert!(
            backdrop.w > fill.w && backdrop.h > fill.h,
            "{backdrop:?} around {fill:?}"
        );
        // Bottom: the text sits a twelfth of the height over the edge.
        assert!((fill.y + fill.h as i32) < 1080 - 80, "{fill:?}");
    }

    #[test]
    fn one_look_is_saved_in_its_place_and_the_others_stay() {
        let other = SubStyle {
            name: "Outro".into(),
            ..mine()
        };
        let original = format!(
            "# mine\n{}\n# not a look\n{}\n{}",
            line(&mine()),
            line(&other),
            line(&mine())
        );
        let renamed = SubStyle {
            name: "Novo\tnome".into(),
            bold: false,
            ..mine()
        };
        let text = rewrite_one(&original, Some("Meu anime"), Some(&renamed));
        assert_eq!(
            text,
            format!(
                "# mine\n{}\n# not a look\n{}\n",
                line(&renamed),
                line(&other)
            )
        );
        assert_eq!(parse(&text), vec![renamed.clone(), other.clone()]);
        // Taken out, and added at the end of a file that ends without a line break.
        let text = rewrite_one(&text, Some("Novo\tnome"), None);
        assert_eq!(parse(&text), vec![other.clone()]);
        let text = rewrite_one(text.trim_end(), None, Some(&mine()));
        assert_eq!(parse(&text), vec![other, mine()]);
        assert!(rewrite_one("", None, Some(&mine())).starts_with(FILE_HEADER));
    }

    #[test]
    fn the_players_own_looks_are_never_saved_one_at_a_time() {
        let dir = std::env::temp_dir().join(format!("rpv-put-{}", std::process::id()));
        let path = dir.join("sub-styles.conf");
        let factory = factory(SubSize::Medium).swap_remove(1);
        assert!(put(&path, None, Some(&factory)).is_err());
        assert!(put(&path, Some(DEFAULT), Some(&mine())).is_err());
        put(&path, None, Some(&mine())).unwrap();
        put(&path, Some("Meu anime"), None).unwrap();
        assert_eq!(load(&path).unwrap(), Vec::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_save_from_a_stale_list_never_overwrites_or_brings_back_a_look() {
        use std::io::ErrorKind;
        let dir = std::env::temp_dir().join(format!("rpv-put-stale-{}", std::process::id()));
        let path = dir.join("sub-styles.conf");
        let other = SubStyle {
            name: "Outro".into(),
            ..mine()
        };
        put(&path, None, Some(&mine())).unwrap();
        put(&path, None, Some(&other)).unwrap();
        // Another player saved a look of the same name meanwhile: neither one is lost.
        let clash = SubStyle {
            color: Rgb(1, 2, 3),
            ..mine()
        };
        assert_eq!(
            put(&path, None, Some(&clash)).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        let renamed = SubStyle {
            name: "Outro".into(),
            ..mine()
        };
        let err = put(&path, Some("Meu anime"), Some(&renamed)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(load(&path).unwrap(), vec![mine(), other.clone()]);
        // Another player deleted it meanwhile: a change to it does not bring it back.
        put(&path, Some("Meu anime"), None).unwrap();
        let err = put(&path, Some("Meu anime"), Some(&clash)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert_eq!(load(&path).unwrap(), vec![other]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_field_shows_and_takes_its_choices() {
        let mut look = mine();
        assert_eq!(
            Field::Color.active(&look),
            SWATCHES.len(),
            "a copied colour"
        );
        assert_eq!(Field::Weight.active(&look), 1);
        assert_eq!(Field::Italic.active(&look), 1, "Desligado");
        Field::Color.set(&mut look, SWATCHES.len());
        assert_eq!(look.color, mine().color, "the copied swatch keeps it");
        Field::Color.set(&mut look, 1);
        assert_eq!(look.color, SWATCHES[1]);
        Field::Italic.set(&mut look, 0);
        assert!(look.italic);
        Field::Size.set(&mut look, 0);
        assert_eq!(look.size, SubSize::Small);
        look.backdrop = Backdrop::Half;
        Field::Backdrop.set(&mut look, 1);
        assert_eq!(look.backdrop, Backdrop::Half, "Caixa keeps a half box");
        Field::Backdrop.set(&mut look, 0);
        Field::Backdrop.set(&mut look, 1);
        assert_eq!(look.backdrop, Backdrop::Full);
        Field::Shadow.set(&mut look, 9);
        assert_eq!(look.shadow, mine().shadow, "a choice past the field's");
    }

    #[test]
    fn a_taken_name_gets_the_next_number() {
        let taken = ["Meu anime", "Meu anime 2"];
        assert_eq!(
            unique_name("Meu anime", |n| taken.contains(&n)),
            "Meu anime 3"
        );
        assert_eq!(unique_name(" Outro ", |n| taken.contains(&n)), "Outro");
    }

    #[test]
    fn srt_italic_markup_renders_italic_glyphs_without_literal_tags_on_default_and_custom_looks() {
        let parsed =
            crate::subtitle::parse_srt("1\n00:00:00,000 --> 00:00:02,000\n<i>Este...</i>\n");
        let cues = plain_as_ass(&parsed.cues, &[]);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Este...");
        let event = &cues[0].ass.as_ref().unwrap().event;
        assert_eq!(
            event
                .spans
                .iter()
                .filter_map(|s| match s {
                    rpv_ass::Span::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<String>(),
            "Este..."
        );
        let header = header(SubPosition::Bottom, 16.0 / 9.0);
        for look in [factory(SubSize::Medium).remove(0), mine()] {
            let mut script = rpv_ass::parse_script(&header);
            force(
                &mut script,
                &Forced {
                    style: "Default".into(),
                    look,
                },
            );
            script.events = vec![event.clone()];
            let fonts = rpv_assrender::FontSelector::new(&[], &script.fonts);
            let mut engine = rpv_assrender::LayoutEngine::new(&script, fonts);
            engine.set_frame_size(1920, 1080, 1920, 1080);
            let frame = engine.layout(500);
            assert_eq!(frame.events.len(), 1);
            let glyphs = &frame.events[0].glyphs;
            // "Este..." has 7 non-whitespace glyphs, all italic.
            assert_eq!(glyphs.len(), 7, "{glyphs:?}");
            assert!(glyphs.iter().all(|g| g.italic), "{glyphs:?}");
        }
    }
}
