//! Named looks for subtitles: the four the player ships and the ones made in the settings,
//! kept in `sub-styles.conf` beside `rpv.conf`, one per line.
//!
//! "Default" keeps the plain path the player always drew. Every other look reaches plain
//! text (SRT, a sidecar file) through a synthetic ASS script, and styled subtitles (ASS,
//! WebVTT) only when the settings force it, on their main dialogue family.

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

/// Style-level Gaussian blur softness behind text and outline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Blur {
    #[default]
    None,
    Soft,
    Strong,
}

/// Real TrueType weights exposed in the subtitle style editor.
pub const WEIGHTS: [u16; 4] = [400, 500, 600, 700];

/// Snaps any numeric font weight to the nearest supported editor weight (`400..=700`).
pub fn snap_weight(w: u32) -> u16 {
    WEIGHTS
        .into_iter()
        .min_by_key(|&c| (i64::from(w) - i64::from(c)).abs())
        .unwrap_or(400)
}

/// Continuous scale, vertical offset, opacity and tint adjustments applied to subtitle layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubAdjust {
    /// Continuous scale percent (`50..=200`, default `100`).
    pub scale_pct: u16,
    /// Vertical offset percent of frame height (`-20..=20`, default `0`; positive moves up).
    pub offset_pct: i8,
    /// Opacity multiplier (`0..=255`, default `255`).
    pub alpha_scale: u8,
    /// Desaturated cool tint for subtle secondary subtitles.
    pub subtle_tint: bool,
}

impl Default for SubAdjust {
    fn default() -> Self {
        Self {
            scale_pct: 100,
            offset_pct: 0,
            alpha_scale: 255,
            subtle_tint: false,
        }
    }
}

impl SubAdjust {
    pub fn is_identity(self) -> bool {
        self == Self::default()
    }

    pub fn scale(self) -> f64 {
        f64::from(self.scale_pct.clamp(50, 200)) / 100.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SubStyle {
    pub name: String,
    /// Font family; the renderer's fallback when the system lacks it.
    pub family: String,
    /// Numeric font weight (`400`, `500`, `600`, or `700`).
    pub weight: u16,
    pub italic: bool,
    pub size: SubSize,
    pub color: Rgb,
    pub outline: Outline,
    pub outline_color: Rgb,
    pub shadow: Shadow,
    pub backdrop: Backdrop,
    pub blur: Blur,
}

const WHITE: Rgb = Rgb(0xFF, 0xFF, 0xFF);
const BLACK: Rgb = Rgb(0, 0, 0);

/// Names the player's own looks are saved under; the panel shows them translated.
pub const DEFAULT: &str = "default";
pub const FACTORY: [&str; 4] = [DEFAULT, "classic", "black-box", "yellow"];

/// The looks the player ships, in the panel's order. Their size is `sub-size`.
pub fn factory(size: SubSize) -> Vec<SubStyle> {
    let look = |name: &str, family: &str, weight, color, outline, shadow, backdrop| SubStyle {
        name: name.into(),
        family: family.into(),
        weight,
        italic: false,
        size,
        color,
        outline,
        outline_color: BLACK,
        shadow,
        backdrop,
        blur: Blur::None,
    };
    vec![
        look(
            DEFAULT,
            "Noto Sans",
            700,
            WHITE,
            Outline::Thin,
            Shadow::None,
            Backdrop::None,
        ),
        look(
            "classic",
            "Noto Sans",
            700,
            WHITE,
            Outline::Thick,
            Shadow::Soft,
            Backdrop::None,
        ),
        look(
            "black-box",
            "Noto Sans",
            400,
            WHITE,
            Outline::None,
            Shadow::None,
            Backdrop::Full,
        ),
        look(
            "yellow",
            "Noto Sans",
            700,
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
    /// Whether the style's numeric weight counts as bold (`>= 600`).
    pub fn is_bold(&self) -> bool {
        self.weight >= 600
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
    let mut styles = factory(size);
    if let Some(at) = styles.iter().position(|s| s.name == name) {
        return styles.swap_remove(at);
    }
    if let Some(found) = saved.iter().find(|s| !s.is_factory() && s.name == name) {
        return found.clone();
    }
    styles.swap_remove(0)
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
        "{}\tfamily={}\tweight={}\titalic={}\tsize={}\tcolor={}\toutline={}\toutline-color={}\tshadow={}\tbox={}\tblur={}",
        escape(&style.name),
        escape(&style.family),
        snap_weight(u32::from(style.weight)),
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
        match style.blur {
            Blur::None => "none",
            Blur::Soft => "soft",
            Blur::Strong => "strong",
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
            "weight" => style.weight = value.parse::<u32>().map_or(style.weight, snap_weight),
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
            "blur" => {
                style.blur = match value {
                    "none" => Blur::None,
                    "soft" => Blur::Soft,
                    "strong" => Blur::Strong,
                    _ => style.blur,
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
    Blur,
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
            Field::Weight => WEIGHTS
                .iter()
                .position(|&w| w == style.weight)
                .unwrap_or_else(|| {
                    let snapped = snap_weight(u32::from(style.weight));
                    WEIGHTS.iter().position(|&w| w == snapped).unwrap_or(0)
                }),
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
            Field::Backdrop => match style.backdrop {
                Backdrop::None => 0,
                Backdrop::Half => 1,
                Backdrop::Full => 2,
            },
            Field::Blur => match style.blur {
                Blur::None => 0,
                Blur::Soft => 1,
                Blur::Strong => 2,
            },
        }
    }

    /// Sets choice `i` of the field on `style`. A choice past the field's or the copied colour
    /// changes nothing.
    pub fn set(self, style: &mut SubStyle, i: usize) {
        if i == self.active(style) {
            return;
        }
        match (self, i) {
            (Field::Weight, 0..=3) => style.weight = WEIGHTS[i],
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
            (Field::Backdrop, 0..=2) => {
                style.backdrop = [Backdrop::None, Backdrop::Half, Backdrop::Full][i]
            }
            (Field::Blur, 0..=2) => style.blur = [Blur::None, Blur::Soft, Blur::Strong][i],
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
const BLURS: [(Blur, f64); 3] = [(Blur::None, 0.0), (Blur::Soft, 0.6), (Blur::Strong, 1.2)];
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
    let weight = snap_weight(u32::from(look.weight));
    style.font_weight = Some(weight);
    style.bold = weight >= 600;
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
    let has_text_outline = look.backdrop == Backdrop::None && look.outline != Outline::None;
    style.blur = if has_text_outline {
        BLURS
            .iter()
            .find(|(b, _)| *b == look.blur)
            .map_or(0.0, |(_, v)| *v)
            * unit
    } else {
        0.0
    };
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

fn dim_ass_color(color: &mut rpv_ass::Color, alpha_scale: u8, subtle_tint: bool) {
    if subtle_tint {
        let luma = 0.299 * f64::from(color.red)
            + 0.587 * f64::from(color.green)
            + 0.114 * f64::from(color.blue);
        let mix = |c: u8, t: f64| -> u8 {
            ((f64::from(c) * 0.55 + luma * 0.45) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        color.red = mix(color.red, 0.90);
        color.green = mix(color.green, 0.92);
        color.blue = mix(color.blue, 0.96);
    }
    if alpha_scale < 255 {
        let opacity = u16::from(255 - color.alpha);
        let scaled = (opacity * u16::from(alpha_scale) + 127) / 255;
        color.alpha = (255 - scaled.min(255)) as u8;
    }
}

/// Applies continuous scale, vertical offset, opacity and subtle tint to dialogue styles of
/// `script`. Original sign clones, excluded sign/song styles and rotated styles stay untouched.
pub fn apply_script_adjustments(script: &mut rpv_ass::Script, adjust: SubAdjust) {
    if adjust.is_identity() {
        return;
    }
    let play_res_y = f64::from(script.info.play_res().1);
    let scale = adjust.scale();
    let offset_y = play_res_y * f64::from(adjust.offset_pct.clamp(-20, 20)) / 100.0;
    let format = script.format;
    for style in &mut script.styles {
        if style.name.starts_with(ORIG_STYLE_PREFIX) {
            continue;
        }
        let is_themed_clone = style.name.starts_with(THEME_STYLE_PREFIX);
        if !is_themed_clone && (is_excluded_style_name(&style.name) || style.angle.abs() > 1.0) {
            continue;
        }
        if (scale - 1.0).abs() > 1e-6 {
            style.font_size *= scale;
            style.outline *= scale;
            style.shadow *= scale;
            style.blur *= scale;
        }
        if offset_y.abs() > 1e-6 {
            let align = match format {
                rpv_ass::ScriptFormat::Ass => style.alignment,
                rpv_ass::ScriptFormat::Ssa => match style.alignment {
                    5..=7 => style.alignment + 2,
                    9..=11 => style.alignment - 5,
                    other => other,
                },
            };
            if (1..=3).contains(&align) {
                style.margin_v = (f64::from(style.margin_v) + offset_y).round().max(0.0) as i32;
            } else if (7..=9).contains(&align) {
                style.margin_v = (f64::from(style.margin_v) - offset_y).round().max(0.0) as i32;
            }
        }
        if adjust.subtle_tint || adjust.alpha_scale < 255 {
            dim_ass_color(
                &mut style.primary_color,
                adjust.alpha_scale,
                adjust.subtle_tint,
            );
            dim_ass_color(
                &mut style.secondary_color,
                adjust.alpha_scale,
                adjust.subtle_tint,
            );
            dim_ass_color(
                &mut style.outline_color,
                adjust.alpha_scale,
                adjust.subtle_tint,
            );
            dim_ass_color(
                &mut style.back_color,
                adjust.alpha_scale,
                adjust.subtle_tint,
            );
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

/// What a scene forces on the renderer: the look and the dialogue style family it goes on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Forced {
    pub style: String,
    pub look: SubStyle,
}

/// Canonical ASS style name: trims whitespace and libass's optional leading `*`.
fn clean_style_name(name: &str) -> &str {
    name.trim().trim_start_matches('*').trim()
}

const ORIG_STYLE_PREFIX: &str = "\x01rpv-orig:";
const THEME_STYLE_PREFIX: &str = "\x01rpv-theme:";
const THEME_FALLBACK_STYLE: &str = "\x01rpv-theme";

fn orig_style_name(name: &str) -> String {
    format!("{ORIG_STYLE_PREFIX}{}", clean_style_name(name))
}

fn themed_style_name(name: &str) -> String {
    format!("{THEME_STYLE_PREFIX}{}", clean_style_name(name))
}

fn is_internal_style_name(name: &str) -> bool {
    name.starts_with(ORIG_STYLE_PREFIX)
        || name.starts_with(THEME_STYLE_PREFIX)
        || name == THEME_FALLBACK_STYLE
}

/// Folds fullwidth ASCII (`！`..`～`, e.g. Crunchyroll's `Ｍ`) to plain ASCII.
fn fold_fullwidth_ascii(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

/// Splits a style name into lowercase tokens across punctuation, CamelCase, and digit boundaries.
fn style_tokens(name: &str) -> Vec<String> {
    let chars: Vec<char> = clean_style_name(name)
        .chars()
        .map(fold_fullwidth_ascii)
        .collect();
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let camel = (prev.is_lowercase() && c.is_uppercase())
                || (prev.is_uppercase()
                    && c.is_uppercase()
                    && next.is_some_and(char::is_lowercase));
            let kind_change = prev.is_alphabetic() != c.is_alphabetic();
            if camel || kind_change {
                tokens.push(std::mem::take(&mut cur));
            }
        }
        for lower in c.to_lowercase() {
            cur.push(lower);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut merged = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "off" && tokens.get(i + 1).is_some_and(|next| next == "screen") {
            merged.push("offscreen".to_owned());
            i += 2;
        } else if tokens[i] == "v" && tokens.get(i + 1).is_some_and(|next| next == "o") {
            merged.push("vo".to_owned());
            i += 2;
        } else if tokens[i] == "o" && tokens.get(i + 1).is_some_and(|next| next == "s") {
            merged.push("os".to_owned());
            i += 2;
        } else if !tokens[i].is_empty()
            && tokens[i].chars().all(|c| c.is_ascii_digit())
            && tokens
                .get(i + 1)
                .is_some_and(|next| matches!(next.as_str(), "st" | "nd" | "rd" | "th"))
        {
            merged.push(format!("{}{}", tokens[i], tokens[i + 1]));
            i += 2;
        } else {
            merged.push(std::mem::take(&mut tokens[i]));
            i += 1;
        }
    }
    merged
}

/// Styles that represent signs, typesetting, songs, karaoke, titles, credits or notes rather
/// than dialogue.
pub fn is_excluded_style_name(name: &str) -> bool {
    style_tokens(name).iter().any(|t| {
        matches!(
            t.as_str(),
            "sign"
                | "signs"
                | "placa"
                | "placas"
                | "ts"
                | "typeset"
                | "typesetting"
                | "note"
                | "notes"
                | "nota"
                | "notas"
                | "tl"
                | "tlnote"
                | "tlnotes"
                | "translator"
                | "caption"
                | "captions"
                | "label"
                | "labels"
                | "screen"
                | "tela"
                | "letter"
                | "carta"
                | "book"
                | "livro"
                | "paper"
                | "papel"
                | "map"
                | "mapa"
                | "banner"
                | "board"
                | "poster"
                | "cartaz"
                | "chalkboard"
                | "quadro"
                | "hud"
                | "chat"
                | "sms"
                | "texting"
                | "newspaper"
                | "jornal"
                | "diary"
                | "diario"
                | "diário"
                | "document"
                | "documento"
                | "computer"
                | "monitor"
                | "website"
                | "email"
                | "mail"
                | "menu"
                | "calendar"
                | "calendario"
                | "calendário"
                | "clock"
                | "relogio"
                | "relógio"
                | "op"
                | "ed"
                | "end"
                | "opening"
                | "ending"
                | "abertura"
                | "encerramento"
                | "song"
                | "songs"
                | "insert"
                | "insertsong"
                | "lyric"
                | "lyrics"
                | "letra"
                | "letras"
                | "music"
                | "musica"
                | "música"
                | "karaoke"
                | "kara"
                | "kfx"
                | "romaji"
                | "kanji"
                | "furigana"
                | "choir"
                | "chorus"
                | "sing"
                | "singing"
                | "ost"
                | "theme"
                | "tema"
                | "bgm"
                | "vocal"
                | "vocals"
                | "title"
                | "titles"
                | "titulo"
                | "título"
                | "eptitle"
                | "episode"
                | "episodio"
                | "episódio"
                | "preview"
                | "previa"
                | "prévia"
                | "next"
                | "proximo"
                | "próximo"
                | "credit"
                | "credits"
                | "credito"
                | "crédito"
                | "creditos"
                | "créditos"
                | "staff"
                | "cast"
                | "eyecatch"
                | "logo"
                | "chapter"
                | "capitulo"
                | "capítulo"
                | "watermark"
                | "fansub"
                | "sponsor"
                | "patrocinio"
                | "patrocínio"
                | "disclaimer"
                | "aviso"
                | "warning"
                | "act"
                | "arc"
                | "arco"
                | "date"
                | "data"
                | "location"
                | "local"
                | "place"
                | "lugar"
                | "intro"
                | "outro"
                | "recap"
                | "resumo"
                | "teaser"
                | "trailer"
                | "cm"
                | "commercial"
                | "bumper"
                | "card"
                | "intermission"
                | "heading"
                | "header"
                | "footer"
                | "footnote"
                | "footnotes"
                | "sfx"
                | "fx"
                | "telop"
                | "eyecatcher"
                | "intertitle"
                | "ruby"
                | "rubi"
                | "onomatopoeia"
                | "chyron"
        )
    })
}

fn is_dialogue_base_token(token: &str) -> bool {
    matches!(
        token,
        "default"
            | "main"
            | "dialogue"
            | "dialog"
            | "dialogo"
            | "diálogo"
            | "talk"
            | "normal"
            | "standard"
            | "base"
            | "sub"
            | "subs"
            | "subtitle"
            | "subtitles"
            | "legenda"
            | "legendas"
            | "padrão"
            | "padrao"
            | "fala"
            | "falas"
            | "principal"
            | "speech"
            | "line"
            | "lines"
            | "regular"
            | "primary"
            | "primario"
            | "primário"
            | "cr"
            | "crunchyroll"
            | "crunchy"
    )
}

fn is_dialogue_modifier_token(token: &str) -> bool {
    matches!(
        token,
        "italic"
            | "italics"
            | "italico"
            | "itálico"
            | "italicos"
            | "itálicos"
            | "ital"
            | "ita"
            | "cursiva"
            | "kursiv"
            | "italique"
            | "bold"
            | "negrito"
            | "emphasis"
            | "emph"
            | "top"
            | "ontop"
            | "topo"
            | "upper"
            | "high"
            | "cima"
            | "bottom"
            | "bot"
            | "low"
            | "lower"
            | "down"
            | "baixo"
            | "embaixo"
            | "overlap"
            | "over"
            | "overlay"
            | "sobreposicao"
            | "sobreposição"
            | "alt"
            | "alternate"
            | "alternative"
            | "secondary"
            | "secundaria"
            | "secundária"
            | "second"
            | "1st"
            | "2nd"
            | "3rd"
            | "other"
            | "extra"
            | "flashback"
            | "flashbacks"
            | "fb"
            | "memory"
            | "memoria"
            | "memória"
            | "past"
            | "passado"
            | "recall"
            | "dream"
            | "sonho"
            | "thought"
            | "thoughts"
            | "pensamento"
            | "pensamentos"
            | "thinking"
            | "internal"
            | "interno"
            | "interna"
            | "inner"
            | "inside"
            | "mind"
            | "mente"
            | "mono"
            | "monologue"
            | "monologo"
            | "monólogo"
            | "narrator"
            | "narration"
            | "narrador"
            | "narracao"
            | "narração"
            | "voiceover"
            | "voice"
            | "vo"
            | "whisper"
            | "whispering"
            | "sussurro"
            | "quiet"
            | "soft"
            | "murmur"
            | "offscreen"
            | "bg"
            | "background"
            | "crowd"
            | "chatter"
            | "distant"
            | "echo"
            | "eco"
            | "phone"
            | "telefone"
            | "radio"
            | "rádio"
            | "comms"
            | "comm"
            | "intercom"
            | "speaker"
            | "broadcast"
            | "narr"
            | "telepathy"
            | "telepatia"
            | "shout"
            | "scream"
            | "yell"
            | "grito"
    )
}

fn is_italic_modifier_token(token: &str) -> bool {
    matches!(
        token,
        "italic"
            | "italics"
            | "italico"
            | "itálico"
            | "italicos"
            | "itálicos"
            | "ital"
            | "ita"
            | "cursiva"
            | "kursiv"
            | "italique"
            | "it"
    )
}

/// Modifier tokens only recognized when suffixed onto the base dialogue style name (e.g.
/// `"Default_Small"`, `"Main_Left"`, `"Default_OS"`, `"Default_It"`), never standalone where they
/// could name a sign.
fn is_prefix_only_modifier_token(token: &str) -> bool {
    matches!(
        token,
        "small"
            | "left"
            | "right"
            | "center"
            | "centre"
            | "os"
            | "it"
            | "mid"
            | "middle"
            | "large"
            | "big"
            | "copy"
    )
}

/// Short connector/suffix tokens only meaningful alongside a base or modifier token (e.g.
/// `"On Top"`, `"Em cima"`, `"DefaultI"`, `"Main_M"`).
fn is_dialogue_aux_token(token: &str) -> bool {
    matches!(token, "on" | "em" | "off" | "up" | "i" | "m" | "b")
        || (!token.is_empty() && token.chars().all(|c| c.is_ascii_digit()))
}

fn is_pure_dialogue_base_name(name: &str) -> bool {
    let tokens = style_tokens(name);
    !tokens.is_empty()
        && !is_excluded_style_name(name)
        && tokens.iter().any(|t| is_dialogue_base_token(t))
        && tokens
            .iter()
            .all(|t| is_dialogue_base_token(t) || t.chars().all(|c| c.is_ascii_digit()))
}

fn is_standalone_dialogue_variant_name(name: &str) -> bool {
    let tokens = style_tokens(name);
    !tokens.is_empty()
        && !is_excluded_style_name(name)
        && tokens.iter().any(|t| is_dialogue_modifier_token(t))
        && tokens.iter().all(|t| {
            is_dialogue_modifier_token(t) || is_dialogue_base_token(t) || is_dialogue_aux_token(t)
        })
}

// A suffix like "-Main" is evidence for election, but doesn't make two unrelated
// series' main styles members of the same dialogue family.
fn is_named_dialogue_base(name: &str) -> bool {
    !is_excluded_style_name(name)
        && (style_tokens(name)
            .last()
            .is_some_and(|t| is_dialogue_base_token(t))
            || is_pure_dialogue_base_name(name))
}

// "Series 2-Main" and "Series 2-Flashback-Italics" share the full stem, including
// any numbers. A common stem alone is not enough to pull in a caption.
fn is_sibling_variant(candidate: &[String], base: &[String]) -> bool {
    let Some((role, stem)) = base.split_last() else {
        return false;
    };
    !stem.is_empty()
        && is_dialogue_base_token(role)
        && candidate.strip_prefix(stem).is_some_and(|tail| {
            tail.iter().any(|t| is_dialogue_modifier_token(t))
                && tail
                    .iter()
                    .all(|t| is_dialogue_modifier_token(t) || is_dialogue_aux_token(t))
        })
}

fn is_prefix_dialogue_variant(candidate: &str, base: &str) -> bool {
    let s_tokens = style_tokens(candidate);
    let b_tokens = style_tokens(base);
    if is_sibling_variant(&s_tokens, &b_tokens) {
        return true;
    }
    if b_tokens.is_empty() || s_tokens.len() <= b_tokens.len() || !s_tokens.starts_with(&b_tokens) {
        return false;
    }
    let tail = &s_tokens[b_tokens.len()..];
    tail.iter().all(|t| {
        is_dialogue_modifier_token(t)
            || is_prefix_only_modifier_token(t)
            || is_dialogue_aux_token(t)
    })
}

fn is_bottom_alignment(format: rpv_ass::ScriptFormat, alignment: i32) -> bool {
    match format {
        rpv_ass::ScriptFormat::Ass => matches!(alignment, 1..=3),
        rpv_ass::ScriptFormat::Ssa => matches!(alignment, 1..=3 | 8),
    }
}

fn is_dialogue_alignment(format: rpv_ass::ScriptFormat, alignment: i32) -> bool {
    match format {
        rpv_ass::ScriptFormat::Ass => matches!(alignment, 1..=3 | 7..=9),
        rpv_ass::ScriptFormat::Ssa => matches!(alignment, 1..=3 | 5..=8),
    }
}

fn is_non_dialogue_style(script: &rpv_ass::Script, name: &str) -> bool {
    if is_excluded_style_name(name) {
        return true;
    }
    let clean = clean_style_name(name);
    script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(clean))
        .is_some_and(|s| s.angle.abs() > 1.0 || !is_dialogue_alignment(script.format, s.alignment))
}

fn dialogue_typography_compatible(
    candidate: &rpv_ass::Style,
    base: &rpv_ass::Style,
    format: rpv_ass::ScriptFormat,
) -> bool {
    if candidate.angle.abs() > 1.0 || !is_dialogue_alignment(format, candidate.alignment) {
        return false;
    }
    base.font_size <= 0.0
        || (candidate.font_size >= base.font_size * 0.65
            && candidate.font_size <= base.font_size * 1.45)
}

/// Visual clone of `base` (same font, size, colours, border style and unrotated dialogue
/// alignment, differing only in emphasis/placement/margins). Catches localized or custom-named
/// dialogue variants (e.g. `Cursiva`, `回想`, `Pensando`) without touching coloured signs.
fn is_visual_dialogue_sibling(
    candidate: &rpv_ass::Style,
    base: &rpv_ass::Style,
    format: rpv_ass::ScriptFormat,
) -> bool {
    let c_font = candidate.font_name.trim_start_matches('@');
    let b_font = base.font_name.trim_start_matches('@');
    c_font.eq_ignore_ascii_case(b_font)
        && candidate.primary_color == base.primary_color
        && candidate.outline_color == base.outline_color
        && candidate.border_style == base.border_style
        && candidate.angle.abs() <= 1.0
        && (candidate.font_size - base.font_size).abs() <= (base.font_size * 0.15).max(1.0)
        && (candidate.outline - base.outline).abs() <= (base.outline * 0.5).max(1.5)
        && (candidate.scale_x - base.scale_x).abs() <= 0.15
        && (candidate.scale_y - base.scale_y).abs() <= 0.15
        && is_dialogue_alignment(format, candidate.alignment)
}

fn header_main_style_in(script: &rpv_ass::Script) -> Option<String> {
    let play_res_y = f64::from(script.info.play_res().1);
    let is_dummy_default =
        |s: &rpv_ass::Style| play_res_y >= 720.0 && s.font_size > 0.0 && s.font_size <= 24.0;
    let default = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case("Default"));
    if let Some(s) = default.filter(|s| !is_dummy_default(s)) {
        return Some(clean_style_name(&s.name).to_owned());
    }
    if let Some(s) = script.styles.iter().find(|s| {
        !s.italic
            && is_named_dialogue_base(&s.name)
            && s.angle.abs() <= 1.0
            && is_dialogue_alignment(script.format, s.alignment)
            && !is_dummy_default(s)
            && (play_res_y < 720.0 || s.font_size >= play_res_y * 0.035)
    }) {
        return Some(clean_style_name(&s.name).to_owned());
    }
    // Prefer a real dialogue-sized custom/anime-named upright bottom style (e.g. `Kusuriya`,
    // `Bokurano`) over Aegisub's 20 px placeholder `Default`.
    if let Some(s) = script.styles.iter().find(|s| {
        !is_excluded_style_name(&s.name)
            && !is_standalone_dialogue_variant_name(&s.name)
            && !s.italic
            && !is_dummy_default(s)
            && s.angle.abs() <= 1.0
            && is_bottom_alignment(script.format, s.alignment)
            && (play_res_y < 720.0 || s.font_size >= play_res_y * 0.035)
    }) {
        return Some(clean_style_name(&s.name).to_owned());
    }
    if let Some(s) = default {
        return Some(clean_style_name(&s.name).to_owned());
    }
    if let Some(s) = script
        .styles
        .iter()
        .find(|s| !s.italic && is_pure_dialogue_base_name(&s.name))
    {
        return Some(clean_style_name(&s.name).to_owned());
    }
    if let Some(s) = script
        .styles
        .iter()
        .find(|s| is_pure_dialogue_base_name(&s.name))
    {
        return Some(clean_style_name(&s.name).to_owned());
    }
    if let Some(s) = script.styles.iter().find(|s| {
        !is_excluded_style_name(&s.name)
            && !s.italic
            && s.angle.abs() <= 1.0
            && is_bottom_alignment(script.format, s.alignment)
    }) {
        return Some(clean_style_name(&s.name).to_owned());
    }
    script
        .styles
        .iter()
        .find(|s| {
            !is_excluded_style_name(&s.name) && is_bottom_alignment(script.format, s.alignment)
        })
        .map(|s| clean_style_name(&s.name).to_owned())
}

/// Picks the script's primary dialogue style directly from `[V4+ Styles]` when no dialogue cues
/// have been observed yet (for example when pausing in a gap and turning styled-override on).
pub fn header_main_style(header: &str) -> Option<String> {
    let script = rpv_ass::parse_script(header);
    header_main_style_in(&script)
}

/// Resolves the base dialogue style and every style in `script` that belongs to the dialogue
/// family of `main` (for example `Default` together with `italics`, `Default_Top`, `Flashback`,
/// `Overlap`, and visual clones), while leaving signs, songs, titles, and notes untouched.
///
/// If `main` itself is a dialogue variant (for example `italics` or `Main_Italic` when playback
/// paused directly on a thought line before any `Default` cue was seen), promotes its non-italic
/// base style so relative emphasis (italic/bold) stays faithful across the whole family.
pub fn dialogue_family(script: &rpv_ass::Script, main: &str) -> (String, Vec<String>) {
    let want = clean_style_name(main);
    let Some(anchor) = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(want))
    else {
        return (want.to_owned(), vec![want.to_owned()]);
    };
    let anchor_name = clean_style_name(&anchor.name);

    // Promote from a variant (e.g. `italics`, `Default_Italic`, `Main_Top`, `Default_Small`) to
    // its non-italic base.
    let anchor_tokens = style_tokens(anchor_name);
    let mut prefix_tokens = anchor_tokens.clone();
    while prefix_tokens.last().is_some_and(|t| {
        is_dialogue_modifier_token(t)
            || is_prefix_only_modifier_token(t)
            || is_dialogue_aux_token(t)
    }) {
        prefix_tokens.pop();
    }
    let has_variant_suffix = prefix_tokens.len() < anchor_tokens.len()
        && (!prefix_tokens.is_empty()
            || anchor_tokens.iter().any(|t| is_dialogue_modifier_token(t)));
    let base = if !is_excluded_style_name(anchor_name)
        && (is_standalone_dialogue_variant_name(anchor_name) || has_variant_suffix || anchor.italic)
    {
        let by_prefix = (!prefix_tokens.is_empty()).then(|| {
            script.styles.iter().rev().find(|s| {
                !is_excluded_style_name(&s.name)
                    && style_tokens(&s.name) == prefix_tokens
                    && dialogue_typography_compatible(s, anchor, script.format)
            })
        });
        let by_sibling = || {
            script.styles.iter().rev().find(|s| {
                !s.italic
                    && !is_excluded_style_name(&s.name)
                    && is_sibling_variant(&anchor_tokens, &style_tokens(&s.name))
                    && dialogue_typography_compatible(s, anchor, script.format)
            })
        };
        let by_visual_base = || {
            script.styles.iter().rev().find(|s| {
                !s.italic
                    && is_pure_dialogue_base_name(&s.name)
                    && is_visual_dialogue_sibling(s, anchor, script.format)
            })
        };
        let by_default = || {
            script.styles.iter().rev().find(|s| {
                !s.italic
                    && clean_style_name(&s.name).eq_ignore_ascii_case("Default")
                    && dialogue_typography_compatible(s, anchor, script.format)
            })
        };
        let by_base_name = || {
            script.styles.iter().find(|s| {
                !s.italic
                    && is_pure_dialogue_base_name(&s.name)
                    && dialogue_typography_compatible(s, anchor, script.format)
            })
        };
        let by_visual_upright_sibling = || {
            script.styles.iter().rev().find(|s| {
                !s.italic
                    && !is_excluded_style_name(&s.name)
                    && !is_standalone_dialogue_variant_name(&s.name)
                    && is_visual_dialogue_sibling(s, anchor, script.format)
            })
        };
        by_prefix
            .flatten()
            .or_else(by_sibling)
            .or_else(by_visual_base)
            .or_else(by_default)
            .or_else(by_base_name)
            .or_else(by_visual_upright_sibling)
            .unwrap_or(anchor)
    } else {
        anchor
    };
    let base_name = clean_style_name(&base.name).to_owned();
    let mut family = vec![base_name.clone()];
    if !family
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(anchor_name))
    {
        family.push(anchor_name.to_owned());
    }

    // Only expand to sibling variants when the base itself is not an excluded sign/song style.
    if !is_excluded_style_name(&base_name) {
        for s in &script.styles {
            let name = clean_style_name(&s.name);
            if name.is_empty() || is_excluded_style_name(name) {
                continue;
            }
            if family
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                continue;
            }
            let named_variant = (is_prefix_dialogue_variant(name, &base_name)
                || is_standalone_dialogue_variant_name(name)
                || is_pure_dialogue_base_name(name))
                && dialogue_typography_compatible(s, base, script.format);
            if named_variant || is_visual_dialogue_sibling(s, base, script.format) {
                family.push(name.to_owned());
            }
        }
    }
    (base_name, family)
}

/// Remaps an ASS/SSA alignment integer to the opposite vertical edge while preserving horizontal
/// column (left/center/right) and leaving middle-row alignments unchanged.
fn remap_alignment(format: rpv_ass::ScriptFormat, alignment: i32, target: SubPosition) -> i32 {
    match (format, target) {
        (rpv_ass::ScriptFormat::Ass, SubPosition::Top) => match alignment {
            0 => 8,
            1 => 7,
            2 => 8,
            3 => 9,
            other => other,
        },
        (rpv_ass::ScriptFormat::Ass, SubPosition::Bottom) => match alignment {
            0 => 2,
            7 => 1,
            8 => 2,
            9 => 3,
            other => other,
        },
        (rpv_ass::ScriptFormat::Ssa, SubPosition::Top) => match alignment {
            0 => 6,
            1 => 5,
            2 => 6,
            3 => 7,
            other => other,
        },
        (rpv_ass::ScriptFormat::Ssa, SubPosition::Bottom) => match alignment {
            0 => 2,
            5 => 1,
            6 => 2,
            7 => 3,
            other => other,
        },
    }
}

/// Moves non-rotated bottom/top styles of `script` to `target` for secondary subtitle display.
pub fn reposition_script(script: &mut rpv_ass::Script, target: SubPosition) {
    let format = script.format;
    for style in &mut script.styles {
        if style.angle.abs() > 1.0
            || style.name.starts_with(ORIG_STYLE_PREFIX)
            || (!style.name.starts_with(THEME_STYLE_PREFIX) && is_excluded_style_name(&style.name))
        {
            continue;
        }
        style.alignment = remap_alignment(format, style.alignment, target);
    }
}

fn remap_tag_alignment(align: rpv_ass::Alignment, target: SubPosition) -> rpv_ass::Alignment {
    match align {
        rpv_ass::Alignment::Numpad(n) => rpv_ass::Alignment::Numpad(remap_alignment(
            rpv_ass::ScriptFormat::Ass,
            i32::from(n),
            target,
        ) as u8),
        rpv_ass::Alignment::Legacy(n) => rpv_ass::Alignment::Legacy(remap_alignment(
            rpv_ass::ScriptFormat::Ssa,
            i32::from(n),
            target,
        ) as u8),
    }
}

fn reposition_tags(tags: &mut [rpv_ass::Tag], target: SubPosition) -> bool {
    let mut changed = false;
    for tag in tags {
        match tag {
            rpv_ass::Tag::Alignment(Some(align)) => {
                let next = remap_tag_alignment(*align, target);
                if next != *align {
                    *align = next;
                    changed = true;
                }
            }
            rpv_ass::Tag::Transform(t) => {
                if reposition_tags(&mut t.tags, target) {
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// Moves inline `\an`/`\a` alignment tags of non-sign ASS cues to `target`, reusing unchanged
/// `Arc` events from `previous` so the subtitle worker avoids redundant re-rasterization.
pub fn reposition_cues(
    cues: &[crate::subtitle::Cue],
    target: SubPosition,
    previous: &[crate::subtitle::Cue],
) -> Vec<crate::subtitle::Cue> {
    let mut head: std::collections::HashMap<(u64, u32), usize> =
        std::collections::HashMap::with_capacity(previous.len());
    let mut next = vec![usize::MAX; previous.len()];
    for (idx, p) in previous.iter().enumerate().rev() {
        if let Some(a) = p.ass.as_ref()
            && let Some(prev_head) = head.insert((p.start.to_bits(), a.read_order), idx)
        {
            next[idx] = prev_head;
        }
    }
    cues.iter()
        .map(|cue| {
            let Some(ass) = cue
                .ass
                .as_ref()
                .filter(|a| !is_sign(&a.event) && !a.event.style.starts_with(ORIG_STYLE_PREFIX))
            else {
                return cue.clone();
            };
            let has_align = ass.event.spans.iter().any(|s| match s {
                rpv_ass::Span::Tags(tags) => tags.iter().any(|t| match t {
                    rpv_ass::Tag::Alignment(Some(a)) => remap_tag_alignment(*a, target) != *a,
                    rpv_ass::Tag::Transform(tr) => tr.tags.iter().any(|tt| {
                        matches!(tt, rpv_ass::Tag::Alignment(Some(a)) if remap_tag_alignment(*a, target) != *a)
                    }),
                    _ => false,
                }),
                _ => false,
            });
            if !has_align {
                return cue.clone();
            }
            let mut moved = cue.clone();
            let event = &mut std::sync::Arc::make_mut(moved.ass.as_mut().unwrap()).event;
            for span in &mut event.spans {
                if let rpv_ass::Span::Tags(tags) = span {
                    reposition_tags(tags, target);
                }
            }
            let mut cur = head.get(&(cue.start.to_bits(), ass.read_order)).copied();
            while let Some(idx) = cur {
                let p = &previous[idx];
                if p.ass.as_ref().is_some_and(|o| o.event == *event) {
                    return p.clone();
                }
                cur = (next[idx] != usize::MAX).then_some(next[idx]);
            }
            moved
        })
        .collect()
}

/// Puts `forced` on the dialogue style family of `script` and prepares themed clones for plain
/// edge-band non-dialogue styles plus untouched original clones for dialogue styles, before the
/// renderer is built.
///
/// Variant dialogue styles (such as `italics` for internal thoughts or `Default_Top` for
/// overlapping lines) receive the user's look while preserving their relative italic/bold
/// emphasis, alignment and margins. Non-dialogue styles stay untouched in place so signs,
/// animations and karaoke keep their exact original typography; plain edge captions routed to
/// [`THEME_STYLE_PREFIX`] receive the full theme with their alignment and margins intact.
pub fn force(script: &mut rpv_ass::Script, forced: &Forced) {
    let play_res_y = f64::from(script.info.play_res().1);
    let (base_name, family) = dialogue_family(script, &forced.style);
    let (base_bold, raw_base_italic) = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(&base_name))
        .map_or((false, false), |s| (s.bold, s.italic));
    // When a script defines only an explicit italic variant (e.g. `Style: italics` without an
    // upright `Default`), keep its italic emphasis instead of treating it as the upright baseline.
    let base_italic = raw_base_italic
        && !style_tokens(&base_name)
            .iter()
            .any(|t| is_italic_modifier_token(t));
    let mut fallback = rpv_ass::Style {
        name: THEME_FALLBACK_STYLE.to_owned(),
        alignment: 2,
        ..rpv_ass::Style::default()
    };
    apply(&mut fallback, &forced.look, play_res_y);
    let mut extras = vec![fallback];
    for style in &mut script.styles {
        let clean = clean_style_name(&style.name).to_owned();
        if clean.is_empty() || is_internal_style_name(&clean) {
            continue;
        }
        if family.iter().any(|f| f.eq_ignore_ascii_case(&clean)) {
            let mut orig = style.clone();
            orig.name = orig_style_name(&clean);
            extras.push(orig);
            let keep_italic = style.italic && !base_italic;
            let keep_bold = style.bold && !base_bold;
            apply(style, &forced.look, play_res_y);
            if keep_italic {
                style.italic = true;
            }
            if keep_bold {
                style.bold = true;
                style.font_weight = Some(forced.look.weight.max(700));
            }
        } else {
            let mut themed = style.clone();
            themed.name = themed_style_name(&clean);
            let keep_italic = themed.italic && !base_italic;
            apply(&mut themed, &forced.look, play_res_y);
            if keep_italic {
                themed.italic = true;
            }
            extras.push(themed);
        }
    }
    script.styles.extend(extras);
}

/// `event` without the override tags that would undo a forced look: font, size,
/// colours, outline and shadow. Placement, movement, clips, fades, drawings, and
/// inline bold/italic emphasis (`\b`, `\i`) stay.
pub fn strip(event: &mut rpv_ass::Event) {
    strip_in_family(event, &[], None);
}

fn strip_in_family(
    event: &mut rpv_ass::Event,
    family: &[String],
    self_themed: Option<(&str, &str)>,
) {
    use rpv_ass::{Span, Tag};
    fn keep(tags: &mut Vec<Tag>, family: &[String], self_themed: Option<(&str, &str)>) {
        tags.retain_mut(|t| match t {
            Tag::Transform(t) => {
                keep(&mut t.tags, family, self_themed);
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
            | Tag::Shadow { .. } => false,
            Tag::Reset(Some(name)) => {
                let target = clean_style_name(name);
                if family.iter().any(|f| f.eq_ignore_ascii_case(target)) {
                    true
                } else if let Some((orig, themed)) = self_themed
                    && orig.eq_ignore_ascii_case(target)
                {
                    *name = themed.to_owned();
                    true
                } else {
                    false
                }
            }
            _ => true,
        });
    }
    for span in &mut event.spans {
        if let Span::Tags(tags) = span {
            keep(tags, family, self_themed);
        }
    }
    event
        .spans
        .retain(|s| !matches!(s, Span::Tags(tags) if tags.is_empty()));
}

/// An event placed by hand (`\pos`, `\move`), drawn (`\p`), sung (`\k`) or tagged with an
/// effect (e.g. `fx` karaoke): a sign or a song, not dialogue.
pub fn is_sign(event: &rpv_ass::Event) -> bool {
    use rpv_ass::{Span, Tag};
    !event.effect.trim().is_empty() || event.spans.iter().any(|s| {
        matches!(s, Span::Tags(tags) if tags.iter().any(|t| matches!(
            t,
            Tag::Position { .. } | Tag::Move { .. } | Tag::DrawingScale(1..) | Tag::Karaoke { .. }
        )))
    })
}

fn has_visible_text(event: &rpv_ass::Event) -> bool {
    event.spans.iter().any(|s| match s {
        rpv_ass::Span::Text(text) => text.chars().any(|c| !c.is_whitespace()),
        _ => false,
    })
}

fn count(counts: &mut Vec<(String, usize)>, event: &rpv_ass::Event) {
    if is_sign(event) || !has_visible_text(event) {
        return;
    }
    let name = clean_style_name(&event.style);
    match counts
        .iter_mut()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
    {
        Some((_, n)) => *n += 1,
        None => counts.push((name.to_owned(), 1)),
    }
}

/// An unpositioned sign can be the first packet. Only prefer the header when it
/// identifies a dialogue family and the lone cue differs in placement and look.
fn dialogue_hint(header: &str, candidate: &str) -> Option<String> {
    if header.is_empty()
        || is_named_dialogue_base(candidate)
        || is_standalone_dialogue_variant_name(candidate)
    {
        return None;
    }
    let script = parse_header_cached(header);
    let observed = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(candidate))?;
    let name = header_main_style_in(&script)?;
    let base = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name) == name)?;
    (is_named_dialogue_base(&name)
        && !base.italic
        && base.angle.abs() <= 1.0
        && is_dialogue_alignment(script.format, base.alignment)
        && observed.alignment != base.alignment
        && !is_visual_dialogue_sibling(observed, base, script.format)
        && !script.styles.iter().any(|s| {
            is_named_dialogue_base(&s.name) && is_prefix_dialogue_variant(candidate, &s.name)
        })
        && script.styles.iter().any(|s| {
            !is_excluded_style_name(&s.name)
                && (is_prefix_dialogue_variant(&s.name, &name)
                    || is_standalone_dialogue_variant_name(&s.name))
                && dialogue_typography_compatible(s, base, script.format)
        }))
    .then_some(name)
}

/// Prefer eligible dialogue over excluded signs/songs. Break frequency ties by
/// Default, a named dialogue base, then alphabetical order.
fn most_used_with(
    counts: &[(String, usize)],
    non_dialogue: &std::collections::HashSet<String>,
    header: &str,
) -> Option<String> {
    let pick = |iter: Box<dyn Iterator<Item = &(String, usize)> + '_>| {
        iter.max_by(|(a, n), (b, m)| {
            n.cmp(m)
                .then_with(|| {
                    a.eq_ignore_ascii_case("Default")
                        .cmp(&b.eq_ignore_ascii_case("Default"))
                })
                .then_with(|| is_named_dialogue_base(a).cmp(&is_named_dialogue_base(b)))
                .then_with(|| b.to_lowercase().cmp(&a.to_lowercase()))
        })
        .map(|(name, n)| {
            if *n == 1
                && let Some(base) = dialogue_hint(header, name)
            {
                return base;
            }
            name.clone()
        })
    };
    pick(Box::new(counts.iter().filter(|(name, _)| {
        !is_excluded_style_name(name) && !non_dialogue.contains(&name.to_ascii_lowercase())
    })))
    .or_else(|| pick(Box::new(counts.iter())))
}

/// The dialogue style of the loaded cues: the one most events use without being placed by
/// hand, drawn or sung.
pub fn main_style(cues: &[crate::subtitle::Cue]) -> Option<String> {
    main_style_with_header(cues, "")
}

fn main_style_with_header(cues: &[crate::subtitle::Cue], header: &str) -> Option<String> {
    let mut counts = Vec::new();
    for cue in cues.iter().filter_map(|c| c.ass.as_ref()) {
        count(&mut counts, &cue.event);
    }
    most_used_with(&counts, &std::collections::HashSet::new(), header)
}

fn parse_header_cached(header: &str) -> std::sync::Arc<rpv_ass::Script> {
    use std::hash::{Hash, Hasher};
    use std::sync::{Arc, Mutex, OnceLock};

    type CachedHeaderScript = Option<(u64, String, Arc<rpv_ass::Script>)>;
    static CACHE: OnceLock<Mutex<CachedHeaderScript>> = OnceLock::new();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    header.hash(&mut hasher);
    let hash = hasher.finish();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock()
        && let Some((cached_hash, cached_header, cached_script)) = guard.as_ref()
        && *cached_hash == hash
        && cached_header == header
    {
        return Arc::clone(cached_script);
    }
    let parsed = Arc::new(rpv_ass::parse_script(header));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((hash, header.to_owned(), Arc::clone(&parsed)));
    }
    parsed
}

/// The dialogue style of one track, counted over every event loaded since the track was
/// chosen, so a stretch of songs or signs in the loaded window does not move a forced look.
#[derive(Debug, Default)]
pub struct MainStyle {
    track: Option<u32>,
    header: u64,
    non_dialogue: std::collections::HashSet<String>,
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
        let header_hash = hasher.finish();
        if track != self.track || header_hash != self.header {
            let mut non_dialogue = std::collections::HashSet::new();
            if !header.is_empty() {
                let script = parse_header_cached(header);
                for s in &script.styles {
                    let clean = clean_style_name(&s.name);
                    if !clean.is_empty()
                        && (s.angle.abs() > 1.0
                            || !is_dialogue_alignment(script.format, s.alignment))
                    {
                        non_dialogue.insert(clean.to_ascii_lowercase());
                    }
                }
            }
            *self = Self {
                track,
                header: header_hash,
                non_dialogue,
                ..Self::default()
            };
        }
        for cue in cues.iter().filter_map(|c| c.ass.as_ref()) {
            if self.seen.insert((cue.start_ms, cue.read_order)) {
                count(&mut self.counts, &cue.event);
            }
        }
        most_used_with(&self.counts, &self.non_dialogue, header)
    }
}

fn is_middle_tag_alignment(alignment: rpv_ass::Alignment) -> bool {
    matches!(
        alignment,
        rpv_ass::Alignment::Numpad(4..=6) | rpv_ass::Alignment::Legacy(9..=11)
    )
}

fn is_edge_tag_alignment(alignment: rpv_ass::Alignment) -> bool {
    matches!(
        alignment,
        rpv_ass::Alignment::Numpad(1..=3 | 7..=9) | rpv_ass::Alignment::Legacy(1..=3 | 5..=7)
    )
}

fn is_dialogue_sign(event: &rpv_ass::Event) -> bool {
    use rpv_ass::{Span, Tag};
    fn has_sign_tag(tags: &[Tag]) -> bool {
        tags.iter().any(|t| match t {
            Tag::Position { .. }
            | Tag::Move { .. }
            | Tag::Origin { .. }
            | Tag::Rotation { .. }
            | Tag::ShearX(_)
            | Tag::ShearY(_)
            | Tag::Clip { .. }
            | Tag::DrawingScale(1..)
            | Tag::BaselineOffset(_)
            | Tag::Karaoke { .. }
            | Tag::KaraokeTiming { .. } => true,
            Tag::Alignment(Some(a)) => is_middle_tag_alignment(*a),
            Tag::Transform(tr) => has_sign_tag(&tr.tags),
            _ => false,
        })
    }
    !event.effect.trim().is_empty()
        || event
            .spans
            .iter()
            .any(|s| matches!(s, Span::Tags(tags) if has_sign_tag(tags)))
}

fn is_plain_caption_event(
    event: &rpv_ass::Event,
    style: &rpv_ass::Style,
    format: rpv_ass::ScriptFormat,
    play_res: (u32, u32),
    family: &[String],
    orig_name: &str,
) -> bool {
    use rpv_ass::{Span, Tag};
    if style.angle.abs() > 1.0
        || (style.scale_x - 1.0).abs() > 0.15
        || (style.scale_y - 1.0).abs() > 0.15
        || style.font_name.starts_with('@')
        || !event.effect.trim().is_empty()
    {
        return false;
    }
    let inline_align = event.spans.iter().find_map(|s| match s {
        Span::Tags(tags) => tags.iter().find_map(|t| match t {
            Tag::Alignment(Some(a)) => Some(*a),
            _ => None,
        }),
        _ => None,
    });
    let align_ok = match inline_align {
        Some(a) => is_edge_tag_alignment(a),
        None => is_dialogue_alignment(format, style.alignment),
    };
    if !align_ok {
        return false;
    }
    let eff_ml = if event.margin_l > 0 {
        event.margin_l
    } else {
        style.margin_l
    };
    let eff_mr = if event.margin_r > 0 {
        event.margin_r
    } else {
        style.margin_r
    };
    let eff_mv = if event.margin_v > 0 {
        event.margin_v
    } else {
        style.margin_v
    };
    let res_x = f64::from(play_res.0).max(1.0);
    let res_y = f64::from(play_res.1).max(1.0);
    if f64::from(eff_mv) > res_y * 0.18
        || f64::from(eff_ml.max(eff_mr)) > res_x * 0.35
        || f64::from(eff_ml.saturating_add(eff_mr)) > res_x * 0.50
    {
        return false;
    }
    !event.spans.iter().any(|s| {
        matches!(s, Span::Tags(tags) if tags.iter().any(|t| match t {
            Tag::Position { .. }
            | Tag::Move { .. }
            | Tag::Origin { .. }
            | Tag::Rotation { .. }
            | Tag::ShearX(_)
            | Tag::ShearY(_)
            | Tag::Clip { .. }
            | Tag::Transform(_)
            | Tag::DrawingScale(1..)
            | Tag::BaselineOffset(_)
            | Tag::Karaoke { .. }
            | Tag::KaraokeTiming { .. }
            | Tag::FontName(Some(_))
            | Tag::FontEncoding(_)
            | Tag::FontSpacing(_)
            | Tag::ScaleX(_)
            | Tag::ScaleY(_)
            | Tag::ResetScale => true,
            Tag::Reset(Some(name)) => {
                let target = clean_style_name(name);
                !target.eq_ignore_ascii_case(orig_name)
                    && !family.iter().any(|f| f.eq_ignore_ascii_case(target))
            }
            _ => false,
        }))
    })
}

fn find_declared_style<'a>(script: &'a rpv_ass::Script, name: &str) -> Option<&'a rpv_ass::Style> {
    let clean = clean_style_name(name);
    script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(clean))
}

fn is_family_reset_target(name: &str, family: &[String], script: &rpv_ass::Script) -> bool {
    let target = clean_style_name(name);
    family.iter().any(|f| f.eq_ignore_ascii_case(target))
        && find_declared_style(script, target).is_some()
}

fn has_family_reset(event: &rpv_ass::Event, family: &[String], script: &rpv_ass::Script) -> bool {
    use rpv_ass::{Span, Tag};
    fn check(tags: &[Tag], family: &[String], script: &rpv_ass::Script) -> bool {
        tags.iter().any(|t| match t {
            Tag::Reset(Some(name)) => is_family_reset_target(name, family, script),
            Tag::Transform(tr) => check(&tr.tags, family, script),
            _ => false,
        })
    }
    event
        .spans
        .iter()
        .any(|s| matches!(s, Span::Tags(tags) if check(tags, family, script)))
}

fn redirect_resets_to_orig(
    event: &mut rpv_ass::Event,
    family: &[String],
    script: &rpv_ass::Script,
) {
    use rpv_ass::{Span, Tag};
    fn rewrite(tags: &mut [Tag], family: &[String], script: &rpv_ass::Script) {
        for tag in tags {
            match tag {
                Tag::Reset(Some(name)) if is_family_reset_target(name, family, script) => {
                    *name = orig_style_name(name);
                }
                Tag::Transform(tr) => rewrite(&mut tr.tags, family, script),
                _ => {}
            }
        }
    }
    for span in &mut event.spans {
        if let Span::Tags(tags) = span {
            rewrite(tags, family, script);
        }
    }
}

#[derive(Clone, Copy)]
enum ForcedMode<'a> {
    Ass(&'a rpv_ass::Script),
    WebVtt,
    DialogueOnly,
}

/// Routes each event to its themed style or its untouched original style clone.
/// An event `previous` already holds in the exact same rewritten form keeps that copy, so the
/// renderer and the shown picture see no change.
fn forced_cues_for(
    cues: &[crate::subtitle::Cue],
    styles: &[String],
    previous: &[crate::subtitle::Cue],
    mode: ForcedMode<'_>,
) -> Vec<crate::subtitle::Cue> {
    let mut head: std::collections::HashMap<(u64, u32), usize> =
        std::collections::HashMap::with_capacity(previous.len());
    let mut next = vec![usize::MAX; previous.len()];
    for (idx, p) in previous.iter().enumerate().rev() {
        if let Some(a) = p.ass.as_ref()
            && let Some(prev_head) = head.insert((p.start.to_bits(), a.read_order), idx)
        {
            next[idx] = prev_head;
        }
    }
    let reuse = |cue: &crate::subtitle::Cue,
                 read_order: u32,
                 candidate: crate::subtitle::Cue|
     -> crate::subtitle::Cue {
        let cand_event = &candidate.ass.as_ref().unwrap().event;
        // A previous scene that was not forced holds the event with its tags: never reuse it.
        let mut cur = head.get(&(cue.start.to_bits(), read_order)).copied();
        while let Some(idx) = cur {
            let p = &previous[idx];
            if p.ass.as_ref().is_some_and(|o| o.event == *cand_event) {
                return p.clone();
            }
            cur = (next[idx] != usize::MAX).then_some(next[idx]);
        }
        candidate
    };
    let default_style = rpv_ass::Style {
        alignment: 2,
        ..rpv_ass::Style::default()
    };
    cues.iter()
        .map(|cue| {
            let Some(ass) = cue.ass.as_ref() else {
                return cue.clone();
            };
            let clean = clean_style_name(&ass.event.style);
            let dialogue = styles.iter().any(|s| clean.eq_ignore_ascii_case(s));
            match mode {
                ForcedMode::WebVtt => {
                    if !dialogue {
                        return cue.clone();
                    }
                    let mut stripped = cue.clone();
                    let event = &mut std::sync::Arc::make_mut(stripped.ass.as_mut().unwrap()).event;
                    strip_in_family(event, styles, None);
                    reuse(cue, ass.read_order, stripped)
                }
                ForcedMode::DialogueOnly => {
                    if !dialogue || is_sign(&ass.event) {
                        return cue.clone();
                    }
                    let mut stripped = cue.clone();
                    let event = &mut std::sync::Arc::make_mut(stripped.ass.as_mut().unwrap()).event;
                    strip_in_family(event, styles, None);
                    reuse(cue, ass.read_order, stripped)
                }
                ForcedMode::Ass(script) => {
                    let declared = find_declared_style(script, clean);
                    if dialogue {
                        if !is_dialogue_sign(&ass.event) {
                            let mut stripped = cue.clone();
                            let event =
                                &mut std::sync::Arc::make_mut(stripped.ass.as_mut().unwrap()).event;
                            strip_in_family(event, styles, None);
                            reuse(cue, ass.read_order, stripped)
                        } else if declared.is_some() || has_family_reset(&ass.event, styles, script)
                        {
                            let mut preserved = cue.clone();
                            let event =
                                &mut std::sync::Arc::make_mut(preserved.ass.as_mut().unwrap())
                                    .event;
                            if declared.is_some() {
                                event.style = orig_style_name(clean);
                            }
                            redirect_resets_to_orig(event, styles, script);
                            reuse(cue, ass.read_order, preserved)
                        } else {
                            cue.clone()
                        }
                    } else {
                        let style_ref = declared.unwrap_or(&default_style);
                        if is_plain_caption_event(
                            &ass.event,
                            style_ref,
                            script.format,
                            script.info.play_res(),
                            styles,
                            clean,
                        ) {
                            let mut themed = cue.clone();
                            let event =
                                &mut std::sync::Arc::make_mut(themed.ass.as_mut().unwrap()).event;
                            let target_style = if declared.is_some() {
                                themed_style_name(clean)
                            } else {
                                THEME_FALLBACK_STYLE.to_owned()
                            };
                            event.style = target_style.clone();
                            strip_in_family(event, styles, Some((clean, target_style.as_str())));
                            reuse(cue, ass.read_order, themed)
                        } else if has_family_reset(&ass.event, styles, script) {
                            let mut preserved = cue.clone();
                            let event =
                                &mut std::sync::Arc::make_mut(preserved.ass.as_mut().unwrap())
                                    .event;
                            redirect_resets_to_orig(event, styles, script);
                            reuse(cue, ass.read_order, preserved)
                        } else {
                            cue.clone()
                        }
                    }
                }
            }
        })
        .collect()
}

/// `cues` with the look tags stripped from the events of `style`. An event `previous`
/// already holds stripped keeps that copy, so the renderer and the shown picture see no change.
pub fn forced_cues(
    cues: &[crate::subtitle::Cue],
    style: &str,
    previous: &[crate::subtitle::Cue],
) -> Vec<crate::subtitle::Cue> {
    forced_cues_for(
        cues,
        &[clean_style_name(style).to_owned()],
        previous,
        ForcedMode::DialogueOnly,
    )
}

/// `cues` with the look tags stripped from non-sign events in the dialogue style family of `main`
/// within the ASS script `header`.
pub fn forced_cues_in(
    header: &str,
    cues: &[crate::subtitle::Cue],
    main: &str,
    previous: &[crate::subtitle::Cue],
) -> Vec<crate::subtitle::Cue> {
    let script = parse_header_cached(header);
    let (_, family) = dialogue_family(&script, main);
    forced_cues_for(cues, &family, previous, ForcedMode::DialogueOnly)
}

/// Resolves the canonical base dialogue style (for `Forced.style`) and strips look tags across
/// its entire dialogue family in a single parse of `header`. Returning the canonical base avoids
/// spurious renderer rebuilds when cue counts cross between `Default` and variant styles such as
/// `italics`.
pub fn resolve_forced(
    header: &str,
    detected: Option<&str>,
    cues: &[crate::subtitle::Cue],
    previous: &[crate::subtitle::Cue],
) -> (String, Vec<crate::subtitle::Cue>) {
    resolve_forced_for(header, detected, cues, previous, true)
}

/// Like [`resolve_forced`], selecting ASS/SSA per-event theme routing when `is_ass` is true or
/// WebVTT dialogue-only stripping (preserving positioned `line:`/`position:`/`REGION` cues) when
/// false.
pub fn resolve_forced_for(
    header: &str,
    detected: Option<&str>,
    cues: &[crate::subtitle::Cue],
    previous: &[crate::subtitle::Cue],
    is_ass: bool,
) -> (String, Vec<crate::subtitle::Cue>) {
    let script = parse_header_cached(header);
    let elected = detected
        .filter(|s| !is_non_dialogue_style(&script, s))
        .map(str::to_owned)
        .or_else(|| header_main_style_in(&script))
        .or_else(|| detected.map(str::to_owned))
        .unwrap_or_else(|| "Default".into());
    let (base, family) = dialogue_family(&script, &elected);
    let mode = if is_ass {
        ForcedMode::Ass(script.as_ref())
    } else {
        ForcedMode::WebVtt
    };
    (base, forced_cues_for(cues, &family, previous, mode))
}

/// The nearest of `steps` to `value`.
fn nearest<T: Copy>(steps: &[(T, f64)], value: f64) -> T {
    steps
        .iter()
        .min_by(|a, b| (a.1 - value).abs().total_cmp(&(b.1 - value).abs()))
        .unwrap()
        .0
}

/// A new look called `name` copied from the base dialogue style of the episode's script (`header`,
/// the ASS track's own) as its loaded cues use it, falling back to `[V4+ Styles]` when paused in
/// a gap between lines.
pub fn copy(header: &str, cues: &[crate::subtitle::Cue], name: &str) -> Option<SubStyle> {
    copy_with_detected(header, None, cues, name)
}

/// Like [`copy`], also accepting a dialogue style already tracked across the track by
/// [`MainStyle`] so pausing in a gap on a multi-track header still copies the active track's style.
pub fn copy_with_detected(
    header: &str,
    tracked: Option<&str>,
    cues: &[crate::subtitle::Cue],
    name: &str,
) -> Option<SubStyle> {
    let script = parse_header_cached(header);
    let detected = tracked
        .map(str::to_owned)
        .or_else(|| main_style_with_header(cues, header));
    let elected = detected
        .as_deref()
        .filter(|s| !is_non_dialogue_style(&script, s))
        .map(str::to_owned)
        .or_else(|| header_main_style_in(&script))
        .or(detected)?;
    let (base, _) = dialogue_family(&script, &elected);
    let style = script
        .styles
        .iter()
        .rev()
        .find(|s| clean_style_name(&s.name).eq_ignore_ascii_case(&base))?;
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
        weight: snap_weight(u32::from(style.font_weight.unwrap_or(if style.bold {
            700
        } else {
            400
        }))),
        italic: style.italic,
        size: nearest(&SIZES, style.font_size * unit / MEDIUM),
        color: Rgb::of(style.primary_color),
        outline: nearest(&OUTLINES, style.outline * unit),
        outline_color: Rgb::of(style.outline_color),
        shadow: nearest(&SHADOWS, style.shadow * unit),
        backdrop,
        blur: Blur::None,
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
    let mut prev_orders: std::collections::HashSet<u32> =
        std::collections::HashSet::with_capacity(previous.len());
    let mut used_orders: std::collections::HashSet<u32> =
        std::collections::HashSet::with_capacity(cues.len());
    type SpanCueBuckets<'a> =
        std::collections::HashMap<(u64, u64, &'a str), Vec<(&'a crate::subtitle::Cue, u32)>>;
    let mut prev_by_span: SpanCueBuckets<'_> =
        std::collections::HashMap::with_capacity(previous.len());
    for p in previous {
        if let Some(a) = p.ass.as_ref() {
            prev_orders.insert(a.read_order);
            prev_by_span
                .entry((p.start.to_bits(), p.end.to_bits(), p.text.as_str()))
                .or_default()
                .push((p, a.read_order));
        }
    }
    for cue in cues
        .iter()
        .filter(|c| c.bitmap.is_none() && !c.text.is_empty())
    {
        let start_ms = (cue.start * 1000.0).round().max(0.0) as i64;
        let end_ms = (cue.end * 1000.0).round().max(0.0) as i64;
        // The renderer keeps one event per read order, so a cue keeps its read order for as
        // long as it stays loaded and a new cue never takes one still in use.
        if let Some(bucket) =
            prev_by_span.get(&(cue.start.to_bits(), cue.end.to_bits(), cue.text.as_str()))
            && let Some(&(old, order)) = bucket.iter().find(|&(p, order)| {
                p.styled_text == cue.styled_text && !used_orders.contains(order)
            })
        {
            used_orders.insert(order);
            out.push(old.clone());
            continue;
        }
        let base = (start_ms as u32).wrapping_mul(SAME_START);
        let free = (0..SAME_START)
            .map(|k| base.wrapping_add(k))
            .find(|order| !used_orders.contains(order) && !prev_orders.contains(order));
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
            crate::subtitle::ass_packet_rich(&packet, rpv_core::Rational { num: 1, den: 1000 })
        {
            used_orders.insert(read_order);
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
            weight: 700,
            italic: false,
            size: SubSize::Large,
            color: Rgb(0xF4, 0xF1, 0xE6),
            outline: Outline::Thick,
            outline_color: Rgb(0x1B, 0x24, 0x40),
            shadow: Shadow::Strong,
            backdrop: Backdrop::Half,
            blur: Blur::None,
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
        assert_eq!(style.weight, default.weight);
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
                weight: 700,
                italic: false,
                // 78 px over a 1080 script against Medium's ~61.
                size: SubSize::Large,
                color: Rgb(0xF4, 0xF1, 0xE6),
                outline: Outline::Thick,
                outline_color: Rgb(0x1B, 0x24, 0x40),
                shadow: Shadow::Strong,
                backdrop: Backdrop::None,
                blur: Blur::None,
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
            (english.weight, english.color, english.shadow),
            (400, Rgb(0xC8, 0xD0, 0xDE), Shadow::None)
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
                weight: 700,
                italic: false,
                size: SubSize::Medium,
                color: Rgb(0xFF, 0xFF, 0xFF),
                outline: Outline::Thin,
                outline_color: Rgb(0, 0, 0),
                shadow: Shadow::Soft,
                backdrop: Backdrop::None,
                blur: Blur::None,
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
            weight: 400,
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
        assert_eq!(Field::Weight.active(&look), 3);
        Field::Weight.set(&mut look, 1);
        assert_eq!(look.weight, 500);
        assert_eq!(Field::Italic.active(&look), 1, "Desligado");
        Field::Color.set(&mut look, SWATCHES.len());
        assert_eq!(look.color, mine().color, "the copied swatch keeps it");
        Field::Color.set(&mut look, 1);
        assert_eq!(look.color, SWATCHES[1]);
        Field::Italic.set(&mut look, 0);
        assert!(look.italic);
        Field::Size.set(&mut look, 0);
        assert_eq!(look.size, SubSize::Small);
        Field::Backdrop.set(&mut look, 0);
        assert_eq!(look.backdrop, Backdrop::None);
        Field::Backdrop.set(&mut look, 1);
        assert_eq!(look.backdrop, Backdrop::Half);
        Field::Backdrop.set(&mut look, 2);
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

    const CRUNCHY_SCRIPT: &str = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Default_Top,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: On Top,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: italics_top,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: Flashback,Arial,60,&H00E0E0E0,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Overlap,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: OffScreen,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Default (M),Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: 回想,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Sign,Impact,44,&H0000FFFF,&H000000FF,&H00201000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: Sign_Top,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,20,20,20,1
Style: OnScreen,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,20,20,20,1
Style: OP_Italic,Georgia,54,&H00FFCCAA,&H000000FF,&H00000000,&H00000000,0,-1,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: EpTitle,Times New Roman,70,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,3,0,5,20,20,20,1
Style: TLNote,Arial,38,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: TiltedLabel,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,15,1,3,1,2,20,20,20,1
Style: ColoredCard,Arial,62,&H0000AAFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,20,20,20,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
";

    fn ass_packet_cue(
        read_order: u32,
        start_ms: i64,
        end_ms: i64,
        style: &str,
        actor: &str,
        text: &str,
    ) -> crate::subtitle::Cue {
        let packet = rpv_core::Packet {
            stream: 0,
            pts: Some(start_ms),
            dts: None,
            duration: Some(end_ms - start_ms),
            keyframe: true,
            data: format!("{read_order},0,{style},{actor},0,0,0,,{text}").into_bytes(),
        };
        crate::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap()
    }

    // A coloured, unpositioned caption can arrive before the first spoken line in an MKV.
    const PREFIXED: &str = "\
[Script Info]
PlayResX: 640
PlayResY: 360
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Italic, Angle, Alignment
Style: Art-Main,Arial,22,&H00123456,&H00ABCDEF,0,0,5
Style: Tilt-Main,Arial,22,&H00123456,&H00ABCDEF,0,15,2
Style: Amber,Arial,22,&H00776655,&H00ABCDEF,0,0,7
Style: Amber 2,Arial,22,&H00123456,&H00ABCDEF,0,0,8
Style: Nova 2-Main,Arial,22,&H00FFFFFF,&H00000000,0,0,2
Style: Nova 2-Flashback-Italics,Arial,22,&H00CCCCCC,&H00300000,-1,0,2
Style: Nova 2_Top,Arial,22,&H00EEEEEE,&H00300000,0,0,8
Style: Nova 2-Title,Arial,22,&H00FFFFFF,&H00000000,0,0,8
Style: Nova 2-Sale,Arial,22,&H00123456,&H00ABCDEF,0,0,8
Style: Nova 3-Main,Arial,22,&H00FFEEDD,&H00000000,0,0,2
Style: Nova 3-Flashback-Top,Arial,22,&H00CCCCCC,&H00300000,0,0,8
Style: Orchid,Arial,22,&H00FFAA00,&H00000000,0,0,2
[Events]
";

    #[test]
    fn unplaced_caption_cannot_steal_the_first_line_in_either_order() {
        let caption = ass_packet_cue(1, 170, 1450, "Amber 2", "", r"Sale\N{\c&H123456&\bord1}50%");
        let placed = ass_packet_cue(3, 170, 1450, "Amber 2", "", r"{\pos(200,50)}Sign");
        let speech = ass_packet_cue(0, 0, 1450, "Nova 2-Main", "", "Hello");
        for cues in [
            [speech.clone(), caption.clone()],
            [caption.clone(), speech.clone()],
        ] {
            let mut tracker = MainStyle::default();
            for window in [&cues[..1], &cues[..]] {
                let detected = tracker.update(Some(2), PREFIXED, window);
                let (base, forced) = resolve_forced(PREFIXED, detected.as_deref(), window, &[]);
                assert_eq!(base, "Nova 2-Main");
                for cue in forced.iter().filter_map(|c| c.ass.as_ref()) {
                    if cue.event.style == themed_style_name("Amber 2") {
                        let has_color = cue.event.spans.iter().any(|s| {
                            matches!(s, rpv_ass::Span::Tags(tags) if tags.iter().any(|t| {
                                matches!(t, rpv_ass::Tag::Color { .. } | rpv_ass::Tag::Border { .. })
                            }))
                        });
                        assert!(!has_color, "plain caption must strip inline look overrides");
                    } else if cue.read_order == 3 {
                        assert!(std::sync::Arc::ptr_eq(cue, placed.ass.as_ref().unwrap()));
                    } else {
                        assert_ne!(cue.event.style, "Amber 2");
                    }
                }
            }
            assert_eq!(main_style(&cues).as_deref(), Some("Nova 2-Main"));
        }
        let (_, with_placed) = resolve_forced(
            PREFIXED,
            Some("Nova 2-Main"),
            std::slice::from_ref(&placed),
            &[],
        );
        assert!(std::sync::Arc::ptr_eq(
            with_placed[0].ass.as_ref().unwrap(),
            placed.ass.as_ref().unwrap()
        ));
        // A repeatedly observed custom style is stronger evidence than a header hint.
        let other = ass_packet_cue(2, 2000, 3000, "Amber 2", "", "Hi");
        let mut tracker = MainStyle::default();
        assert_eq!(
            tracker
                .update(Some(2), PREFIXED, &[caption, speech, other])
                .as_deref(),
            Some("Amber 2")
        );
    }

    #[test]
    fn prefixed_dialogue_siblings_share_a_base_even_when_their_colours_differ() {
        let mut script = rpv_ass::parse_script(PREFIXED);
        for anchor in ["Nova 2-Main", "Nova 2-Flashback-Italics", "Nova 2_Top"] {
            let (base, mut family) = dialogue_family(&script, anchor);
            assert_eq!(base, "Nova 2-Main");
            family.sort();
            assert_eq!(
                family,
                ["Nova 2-Flashback-Italics", "Nova 2-Main", "Nova 2_Top"]
            );
        }
        let look = find(&[], SubSize::Medium, "yellow");
        force(
            &mut script,
            &Forced {
                style: "Nova 2-Main".into(),
                look: look.clone(),
            },
        );
        let style = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        assert!(style("Nova 2-Flashback-Italics").italic);
        assert_eq!(style("Nova 2_Top").alignment, 8);
        assert_eq!(
            Rgb::of(style("Nova 2-Flashback-Italics").primary_color),
            look.color
        );
        assert_ne!(Rgb::of(style("Amber 2").primary_color), look.color);
    }

    #[test]
    fn header_hint_respects_other_dialogue_styles_and_complete_prefixes() {
        assert_eq!(header_main_style(PREFIXED).as_deref(), Some("Nova 2-Main"));
        for (name, expected) in [
            ("Orchid", "Orchid"),
            ("Nova 3-Flashback-Top", "Nova 3-Main"),
        ] {
            let cues = [ass_packet_cue(0, 0, 1500, name, "", "Hi")];
            let detected = MainStyle::default().update(Some(2), PREFIXED, &cues);
            let (base, _) = resolve_forced(PREFIXED, detected.as_deref(), &cues, &[]);
            assert_eq!(base, expected);
        }
        let script = rpv_ass::parse_script(&PREFIXED.replace("Nova 2", "OS"));
        assert_eq!(dialogue_family(&script, "OS_Top").0, "OS-Main");
    }

    #[test]
    fn plain_edge_captions_get_full_theme_and_reuse_cues_across_theme_changes() {
        let cues = [
            ass_packet_cue(0, 0, 1500, "Nova 2-Main", "", "Hello"),
            ass_packet_cue(
                1,
                0,
                1500,
                "Amber 2",
                "",
                r"{\fad(150,150)}Sale\N{\c&H123456&\bord1.5\3c&H654321&\fs30}50%",
            ),
            ass_packet_cue(2, 0, 1500, "Amber 2", "", r"{\pos(200,50)}Sale"),
        ];
        let (base, first) = resolve_forced_for(PREFIXED, Some("Nova 2-Main"), &cues, &[], true);
        assert_eq!(base, "Nova 2-Main");
        let caption = first[1].ass.as_ref().unwrap();
        assert_eq!(caption.event.style, themed_style_name("Amber 2"));
        assert!(!caption.event.spans.iter().any(|s| {
            matches!(s, rpv_ass::Span::Tags(tags) if tags.iter().any(|t| matches!(
                t,
                rpv_ass::Tag::Color { .. }
                    | rpv_ass::Tag::Border { .. }
                    | rpv_ass::Tag::FontSize(_)
            )))
        }));
        assert!(caption.event.spans.iter().any(|s| {
            matches!(s, rpv_ass::Span::Tags(tags) if tags.iter().any(|t| matches!(
                t,
                rpv_ass::Tag::FadeSimple { .. }
            )))
        }));
        // Positioned sign on the same non-dialogue style stays untouched (zero clone).
        assert!(std::sync::Arc::ptr_eq(
            first[2].ass.as_ref().unwrap(),
            cues[2].ass.as_ref().unwrap()
        ));
        // Resolving again (e.g. live theme switch Crunchyroll -> Eternal) reuses cached Arcs.
        let (_, again) = resolve_forced_for(PREFIXED, Some("Nova 2-Main"), &cues, &first, true);
        assert!(std::sync::Arc::ptr_eq(
            caption,
            again[1].ass.as_ref().unwrap()
        ));

        // Verify `force()` applies full theme to the themed clone while leaving original untouched.
        let look = SubStyle {
            name: "Eternal".into(),
            family: "Literata SemiBold".into(),
            weight: 400,
            italic: false,
            size: SubSize::Large,
            color: Rgb(0xFF, 0xF1, 0xA0),
            outline: Outline::Thin,
            outline_color: BLACK,
            shadow: Shadow::Strong,
            backdrop: Backdrop::Half,
            blur: Blur::None,
        };
        let mut script = rpv_ass::parse_script(PREFIXED);
        force(
            &mut script,
            &Forced {
                style: base,
                look: look.clone(),
            },
        );
        let orig = script.styles.iter().find(|s| s.name == "Amber 2").unwrap();
        assert_eq!(orig.font_name, "Arial");
        assert_eq!(Rgb::of(orig.primary_color), Rgb(0x56, 0x34, 0x12));
        let themed = script
            .styles
            .iter()
            .find(|s| s.name == themed_style_name("Amber 2"))
            .unwrap();
        assert_eq!(themed.font_name, "Literata SemiBold");
        assert!(!themed.bold);
        assert_eq!(Rgb::of(themed.primary_color), look.color);
        assert_eq!(themed.border_style, 3);
        assert_eq!(themed.alignment, 8);
        assert_eq!(themed.margin_v, orig.margin_v);
    }

    #[test]
    fn placed_text_keeps_the_original_style_across_resets_and_explicit_fonts() {
        let header = PREFIXED.replace("Amber,Arial", "Amber,Calibri");
        let cues = [ass_packet_cue(
            1,
            0,
            1500,
            "Nova 2-Main",
            "",
            r"{\pos(20,20)}A{\r}B{\r*AMBER}C{\fnSymbol}D{\fn0}E{\r\fnVerdana}F{\fn}G{\rMissing}H{\t(0,500,\r)}I",
        )];
        let (base, out) = resolve_forced_for(&header, Some("Nova 2-Main"), &cues, &[], true);
        let styled = out[0].ass.as_ref().unwrap();
        assert_eq!(styled.event.style, orig_style_name("Nova 2-Main"));

        let mut script = rpv_ass::parse_script(&header);
        force(
            &mut script,
            &Forced {
                style: base,
                look: SubStyle {
                    name: "Theme".into(),
                    family: "Chosen".into(),
                    weight: 700,
                    italic: false,
                    size: SubSize::Large,
                    color: Rgb(0xFF, 0xF1, 0xA0),
                    outline: Outline::Thick,
                    outline_color: BLACK,
                    shadow: Shadow::Strong,
                    backdrop: Backdrop::None,
                    blur: Blur::None,
                },
            },
        );
        // Verify original style clone keeps untouched font, size, color and outline.
        let orig_clone = script
            .styles
            .iter()
            .find(|s| s.name == orig_style_name("Nova 2-Main"))
            .unwrap();
        assert_eq!(orig_clone.font_name, "Arial");
        assert_eq!(orig_clone.font_size, 22.0);
        assert_eq!(Rgb::of(orig_clone.primary_color), Rgb(0xFF, 0xFF, 0xFF));

        // Verify actual reset routing targets orig clone for family styles and leaves `*AMBER` alone.
        let resets: Vec<Option<String>> = styled
            .event
            .spans
            .iter()
            .filter_map(|span| match span {
                rpv_ass::Span::Tags(tags) => tags.iter().find_map(|t| match t {
                    rpv_ass::Tag::Reset(name) => Some(name.clone()),
                    rpv_ass::Tag::Transform(tr) => tr.tags.iter().find_map(|tt| match tt {
                        rpv_ass::Tag::Reset(name) => Some(name.clone()),
                        _ => None,
                    }),
                    _ => None,
                }),
                _ => None,
            })
            .collect();
        assert_eq!(
            resets,
            vec![
                None,
                Some("*AMBER".into()),
                None,
                Some("Missing".into()),
                None,
            ]
        );
        let (_, reused) = resolve_forced_for(&header, Some("Nova 2-Main"), &cues, &out, true);
        assert!(std::sync::Arc::ptr_eq(
            styled,
            reused[0].ass.as_ref().unwrap()
        ));

        // Explicit named reset to a family style inside a placed sign redirects to orig clone.
        let named_reset = [ass_packet_cue(
            2,
            0,
            1500,
            "Signs",
            "",
            r"{\pos(20,20)}X{\rNova 2-Main}Y{\t(0,500,\rNova 2-Flashback-Italics)}Z",
        )];
        let (_, nr_out) = resolve_forced_for(&header, Some("Nova 2-Main"), &named_reset, &[], true);
        let nr_event = &nr_out[0].ass.as_ref().unwrap().event;
        assert_eq!(nr_event.style, "Signs");
        let nr_resets: Vec<String> = nr_event
            .spans
            .iter()
            .flat_map(|s| match s {
                rpv_ass::Span::Tags(tags) => tags
                    .iter()
                    .filter_map(|t| match t {
                        rpv_ass::Tag::Reset(Some(n)) => Some(n.clone()),
                        rpv_ass::Tag::Transform(tr) => tr.tags.iter().find_map(|tt| match tt {
                            rpv_ass::Tag::Reset(Some(n)) => Some(n.clone()),
                            _ => None,
                        }),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(
            nr_resets,
            vec![
                orig_style_name("Nova 2-Main"),
                orig_style_name("Nova 2-Flashback-Italics"),
            ]
        );
    }

    #[test]
    fn positioned_animated_and_typeset_text_keeps_its_style() {
        let header = PREFIXED.replace("Amber 2", "Signs").replace(
            "[Events]",
            "Style: Nova 2-Main-Left,Arial,22,&H00FFFFFF,&H00000000,0,0,1\n[Events]",
        );
        for (name, text) in [
            ("Signs", r"{\move(0,0,10,10)}Moving"),
            ("Signs", r"{\frz15}Rotated"),
            ("Signs", r"{\clip(0,0,10,10)}Clipped"),
            ("Signs", r"{\t(0,500,\fs30)}Animated"),
            ("Signs", r"{\fnSymbol}A"),
            ("Signs", r"{\k20}Song"),
            ("Signs", r"{\p1}m 0 0 l 10 10"),
            ("Signs", r"{\an5}Middle"),
            ("Art-Main", "Middle"),
            ("Tilt-Main", "Rotated style"),
        ] {
            let cues = [ass_packet_cue(1, 0, 1500, name, "", text)];
            let (_, out) = resolve_forced_for(&header, Some("Nova 2-Main"), &cues, &[], true);
            assert!(
                std::sync::Arc::ptr_eq(cues[0].ass.as_ref().unwrap(), out[0].ass.as_ref().unwrap()),
                "{text}"
            );
        }
        // Plain edge/corner captions get full themed style clones; dialogue variants keep their
        // themed dialogue style; positioned dialogue signs route to orig style clone.
        let mixed = [
            ass_packet_cue(1, 0, 1500, "Nova 2-Main", "", r"{\pos(50,30)}Placed"),
            ass_packet_cue(2, 0, 1500, "Signs", "", r"{\an2}Centered"),
            ass_packet_cue(3, 0, 1500, "Signs", "", r"{\an7}Corner"),
            ass_packet_cue(4, 0, 1500, "Amber", "", "Left style"),
            ass_packet_cue(5, 0, 1500, "Nova 2-Title", "", "Title"),
            ass_packet_cue(6, 0, 1500, "Nova 2-Main-Left", "", "Side"),
        ];
        let (_, out) = resolve_forced_for(&header, Some("Nova 2-Main"), &mixed, &[], true);
        let styles: Vec<&str> = out
            .iter()
            .map(|c| c.ass.as_ref().unwrap().event.style.as_str())
            .collect();
        assert_eq!(
            styles,
            [
                orig_style_name("Nova 2-Main").as_str(),
                themed_style_name("Signs").as_str(),
                themed_style_name("Signs").as_str(),
                themed_style_name("Amber").as_str(),
                themed_style_name("Nova 2-Title").as_str(),
                "Nova 2-Main-Left",
            ]
        );
    }

    #[test]
    fn crunchyroll_thought_line_italics_with_actor_annotation_gets_forced_look_and_keeps_italic() {
        let yellow = find(&[], SubSize::Medium, "yellow");
        let black_box = find(&[], SubSize::Medium, "black-box");
        let maomao = ass_packet_cue(
            1,
            236_770,
            238_750,
            "italics",
            "Maomao (Ｍ) ",
            "Não quero participar\\Nde jeito nenhum.",
        );
        let lahan = ass_packet_cue(
            2,
            239_460,
            242_300,
            "Default",
            "Lahan",
            "Fique tranquila.\\NAquilo é demais para mim também.",
        );
        // Verify parsing of the actor field `(Ｍ)` does not corrupt style or text.
        assert_eq!(maomao.ass.as_ref().unwrap().event.style, "italics");
        assert_eq!(maomao.text, "Não quero participar\nde jeito nenhum.");
        assert_eq!(lahan.ass.as_ref().unwrap().event.style, "Default");

        for look in [&yellow, &black_box] {
            let mut script = rpv_ass::parse_script(CRUNCHY_SCRIPT);
            force(
                &mut script,
                &Forced {
                    style: "Default".into(),
                    look: look.clone(),
                },
            );
            let default_style = script.styles.iter().find(|s| s.name == "Default").unwrap();
            let italics_style = script.styles.iter().find(|s| s.name == "italics").unwrap();
            assert_eq!(default_style.font_name, look.family);
            assert_eq!(italics_style.font_name, look.family);
            assert_eq!(Rgb::of(default_style.primary_color), look.color);
            assert_eq!(Rgb::of(italics_style.primary_color), look.color);
            assert_eq!(default_style.bold, look.is_bold());
            assert_eq!(italics_style.bold, look.is_bold());
            assert!(!default_style.italic);
            assert!(italics_style.italic, "thought line must stay italic");
            assert_eq!(
                italics_style.border_style, default_style.border_style,
                "box/outline mode must match the forced look"
            );

            // Render both cues through LayoutEngine and Renderer to confirm glyphs & colours.
            let cues = forced_cues_in(
                CRUNCHY_SCRIPT,
                &[maomao.clone(), lahan.clone()],
                "Default",
                &[],
            );
            script.events = cues
                .iter()
                .map(|c| c.ass.as_ref().unwrap().event.clone())
                .collect();
            let fonts = rpv_assrender::FontSelector::new(&[], &script.fonts);
            let mut engine = rpv_assrender::LayoutEngine::new(&script, fonts.clone());
            engine.set_frame_size(1920, 1080, 1920, 1080);

            let thought_layout = engine.layout(237_500);
            assert_eq!(thought_layout.events.len(), 1);
            assert!(!thought_layout.events[0].glyphs.is_empty());
            assert!(
                thought_layout.events[0].glyphs.iter().all(|g| g.italic),
                "Maomao (Ｍ) thought glyphs must all be italic"
            );

            let speech_layout = engine.layout(240_500);
            assert_eq!(speech_layout.events.len(), 1);
            assert!(!speech_layout.events[0].glyphs.is_empty());
            assert!(
                speech_layout.events[0].glyphs.iter().all(|g| !g.italic),
                "Lahan dialogue glyphs must stay upright"
            );

            let mut renderer = rpv_assrender::Renderer::new(&script, fonts);
            renderer.set_frame_size(1920, 1080, 1920, 1080);
            let want_color = ((u32::from(look.color.0)) << 24)
                | ((u32::from(look.color.1)) << 16)
                | ((u32::from(look.color.2)) << 8);
            let thought_frame = renderer.render(237_500);
            assert!(
                thought_frame.images.iter().any(|i| i.color == want_color),
                "thought line did not render in forced colour {want_color:#010x}"
            );
            let speech_frame = renderer.render(240_500);
            assert!(
                speech_frame.images.iter().any(|i| i.color == want_color),
                "default line did not render in forced colour {want_color:#010x}"
            );
        }
    }

    #[test]
    fn pausing_directly_on_italics_or_gap_or_op_promotes_non_italic_base_for_force_and_copy() {
        let maomao_only = [ass_packet_cue(
            1,
            236_770,
            238_750,
            "italics",
            "Maomao (Ｍ) ",
            "Não quero participar",
        )];
        let yellow = find(&[], SubSize::Medium, "yellow");
        let mut script = rpv_ass::parse_script(CRUNCHY_SCRIPT);
        // Anchored on `italics` because playback paused directly on a thought line.
        force(
            &mut script,
            &Forced {
                style: "italics".into(),
                look: yellow.clone(),
            },
        );
        let default_style = script.styles.iter().find(|s| s.name == "Default").unwrap();
        let italics_style = script.styles.iter().find(|s| s.name == "italics").unwrap();
        assert_eq!(Rgb::of(default_style.primary_color), yellow.color);
        assert_eq!(Rgb::of(italics_style.primary_color), yellow.color);
        assert!(
            !default_style.italic,
            "Default stays non-italic even when anchored on italics"
        );
        assert!(
            italics_style.italic,
            "italics stays italic when anchored on italics"
        );

        // Copy while paused on `italics` copies the upright `Default` base, not italic.
        let copied_on_italics = copy(CRUNCHY_SCRIPT, &maomao_only, "Diários").unwrap();
        assert!(!copied_on_italics.italic);
        assert_eq!(copied_on_italics.family, "Arial");

        // Copy while paused in a gap (0 cues loaded) falls back to `[V4+ Styles]`.
        let copied_in_gap = copy(CRUNCHY_SCRIPT, &[], "Diários").unwrap();
        assert!(!copied_in_gap.italic);
        assert_eq!(copied_in_gap.family, "Arial");
        assert_eq!(
            header_main_style(CRUNCHY_SCRIPT).as_deref(),
            Some("Default")
        );

        // Copy while paused during an OP song ignores `OP_Italic` and copies `Default`.
        let op_only = [ass_packet_cue(10, 1000, 4000, "OP_Italic", "", "La la la")];
        let copied_in_op = copy(CRUNCHY_SCRIPT, &op_only, "Diários").unwrap();
        assert_eq!(copied_in_op.family, "Arial");
        assert!(!copied_in_op.italic);
    }

    #[test]
    fn dialogue_family_covers_all_dialogue_variants_and_leaves_signs_songs_and_notes_untouched() {
        let mut script = rpv_ass::parse_script(CRUNCHY_SCRIPT);
        let yellow = find(&[], SubSize::Medium, "yellow");
        force(
            &mut script,
            &Forced {
                style: "Default".into(),
                look: yellow.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();

        for forced_variant in [
            "Default",
            "italics",
            "Default_Top",
            "On Top",
            "italics_top",
            "Flashback",
            "Overlap",
            "OffScreen",
            "Default (M)",
            "回想",
        ] {
            let s = by_name(forced_variant);
            assert_eq!(
                s.font_name, yellow.family,
                "dialogue variant {forced_variant:?} was not forced"
            );
            assert_eq!(
                Rgb::of(s.primary_color),
                yellow.color,
                "dialogue variant {forced_variant:?} missed forced colour"
            );
        }
        // Top variants keep top alignment (8); italic variants keep italic = true.
        assert_eq!(by_name("Default_Top").alignment, 8);
        assert_eq!(by_name("On Top").alignment, 8);
        assert_eq!(by_name("italics_top").alignment, 8);
        assert!(by_name("italics_top").italic);
        assert!(by_name("Flashback").italic);
        assert!(by_name("OffScreen").italic);
        assert!(by_name("Default (M)").italic);
        assert!(by_name("回想").italic);
        assert!(!by_name("Default_Top").italic);
        assert!(!by_name("Overlap").italic);

        for untouched in [
            "Sign",
            "Sign_Top",
            "OnScreen",
            "OP_Italic",
            "EpTitle",
            "TLNote",
            "TiltedLabel",
            "ColoredCard",
        ] {
            let s = by_name(untouched);
            assert_ne!(
                Rgb::of(s.primary_color),
                yellow.color,
                "non-dialogue style {untouched:?} was wrongly forced"
            );
        }
        assert_eq!(by_name("Sign").font_name, "Impact");
        assert_eq!(by_name("OP_Italic").font_name, "Georgia");
        assert_eq!(by_name("EpTitle").font_name, "Times New Roman");

        // `forced_cues_in` strips look tags across dialogue variants, preserves `\ritalics`
        // (in-family reset), strips `\rSign` (out-of-family reset), and never strips `\pos` signs
        // even if placed on `Default` or `italics`.
        let cues = [
            ass_packet_cue(
                1,
                0,
                2000,
                "italics",
                "Maomao (Ｍ) ",
                "{\\c&H0000FF&\\fnComic\\i0}normal{\\i1} thought",
            ),
            ass_packet_cue(
                2,
                0,
                2000,
                "Default",
                "Lahan",
                "{\\ritalics}inner{\\r}{\\rSign}speech",
            ),
            ass_packet_cue(
                3,
                0,
                2000,
                "Default",
                "",
                "{\\pos(400,200)\\c&H0000FF&\\fnImpact}Wall Sign",
            ),
            ass_packet_cue(
                4,
                0,
                2000,
                "*italics",
                "Maomao (Ｍ) ",
                "{\\fs99}leading star",
            ),
        ];
        let out = forced_cues_in(CRUNCHY_SCRIPT, &cues, "Default", &[]);
        let tags_of = |idx: usize| -> Vec<rpv_ass::Tag> {
            out[idx]
                .ass
                .as_ref()
                .unwrap()
                .event
                .spans
                .iter()
                .filter_map(|s| match s {
                    rpv_ass::Span::Tags(t) => Some(t.iter().cloned()),
                    _ => None,
                })
                .flatten()
                .collect()
        };
        assert_eq!(
            tags_of(0),
            vec![
                rpv_ass::Tag::Italic(Some(false)),
                rpv_ass::Tag::Italic(Some(true))
            ],
            "italics cue must strip look overrides while keeping inline \\i0/\\i1"
        );
        assert_eq!(
            tags_of(1),
            vec![
                rpv_ass::Tag::Reset(Some("italics".into())),
                rpv_ass::Tag::Reset(None)
            ],
            "in-family \\ritalics stays while out-of-family \\rSign is stripped"
        );
        assert!(
            std::sync::Arc::ptr_eq(out[2].ass.as_ref().unwrap(), cues[2].ass.as_ref().unwrap()),
            "\\pos sign placed on Default must not be stripped"
        );
        assert!(
            tags_of(3).is_empty(),
            "leading-* style name `*italics` must still be stripped"
        );
    }

    #[test]
    fn forcing_preserves_relative_bold_and_handles_main_with_dummy_default() {
        const SCRIPT_WITH_MAIN: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1
Style: Main,Open Sans,64,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Main_Italic,Open Sans,64,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Main_Bold,Open Sans,64,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let black_box = find(&[], SubSize::Medium, "black-box");
        assert!(!black_box.is_bold());
        let mut script = rpv_ass::parse_script(SCRIPT_WITH_MAIN);
        // Anchored on `Main_Italic`: must promote to `Main` (not dummy 20px `Default`) and
        // preserve relative italic on `Main_Italic` and relative bold on `Main_Bold`.
        force(
            &mut script,
            &Forced {
                style: "Main_Italic".into(),
                look: black_box.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by_name("Main").font_name, black_box.family);
        assert!(!by_name("Main").bold && !by_name("Main").italic);
        assert!(!by_name("Main_Italic").bold && by_name("Main_Italic").italic);
        assert!(by_name("Main_Bold").bold && !by_name("Main_Bold").italic);
        assert_eq!(
            by_name("Default").font_name,
            "Arial",
            "dummy 20px Default untouched"
        );
        // Even in a gap with 0 cues, `header_main_style` must prefer real 64px `Main` over
        // Aegisub's tiny 20px placeholder `Default`.
        assert_eq!(header_main_style(SCRIPT_WITH_MAIN).as_deref(), Some("Main"));

        // An opening song (`OP`, 25 un-karaoked lines) must not outvote 10 lines of `Main` and
        // push detection back onto the dummy `Default`.
        let mut tracker = MainStyle::default();
        let mut op_and_main = Vec::new();
        for i in 0..25u32 {
            op_and_main.push(ass_packet_cue(
                i,
                i64::from(i) * 1000,
                i64::from(i) * 1000 + 800,
                "OP",
                "",
                "La la",
            ));
        }
        for i in 25..35u32 {
            op_and_main.push(ass_packet_cue(
                i,
                i64::from(i) * 1000,
                i64::from(i) * 1000 + 800,
                "Main",
                "",
                "Fala",
            ));
        }
        assert_eq!(
            tracker
                .update(Some(2), SCRIPT_WITH_MAIN, &op_and_main)
                .as_deref(),
            Some("Main")
        );
    }

    #[test]
    fn fullwidth_ordinals_prefix_variants_os_signs_and_canonical_base_stability() {
        const EDGE_SCRIPT: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Default (Ｍ),Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Default_2nd,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: Default_Small,Arial,48,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,2,1,2,100,100,50,1
Style: Default_Left,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,1,100,100,50,1
Style: OS,Impact,50,&H0000FFFF,&H000000FF,&H00201000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: TV,Courier New,48,&H0000FF00,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: Background,Impact,60,&H000000FF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,20,20,20,1
[Events]
";
        let yellow = find(&[], SubSize::Medium, "yellow");
        let mut script = rpv_ass::parse_script(EDGE_SCRIPT);
        force(
            &mut script,
            &Forced {
                style: "Default".into(),
                look: yellow.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();

        for forced_variant in [
            "Default",
            "italics",
            "Default (Ｍ)",
            "Default_2nd",
            "Default_Small",
            "Default_Left",
        ] {
            let s = by_name(forced_variant);
            assert_eq!(
                Rgb::of(s.primary_color),
                yellow.color,
                "{forced_variant:?} must receive forced look"
            );
        }
        assert!(by_name("Default (Ｍ)").italic);
        assert_eq!(by_name("Default_Left").alignment, 1);

        // On-Screen (`OS`), TV graphic (`TV`) and centered `Alignment=5` `Background` signs must
        // stay untouched when their typography differs from dialogue.
        for sign in ["OS", "TV", "Background"] {
            let s = by_name(sign);
            assert_ne!(
                Rgb::of(s.primary_color),
                yellow.color,
                "sign style {sign:?} was wrongly forced"
            );
        }

        // Canonical base from `resolve_forced` stays `"Default"` whether paused on `italics`,
        // `Default (Ｍ)`, `Default_Small`, or `Default`, preventing renderer rebuilds mid-episode.
        for detected in [
            Some("italics"),
            Some("Default (Ｍ)"),
            Some("Default_Small"),
            Some("Default"),
            None,
        ] {
            let (base, _) = resolve_forced(EDGE_SCRIPT, detected, &[], &[]);
            assert_eq!(
                base, "Default",
                "detected={detected:?} must resolve to canonical base"
            );
        }

        // When `OS` genuinely clones `Default`'s dialogue typography (off-screen dialogue), visual
        // sibling matching still includes it.
        const OS_DIALOGUE_SCRIPT: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: OS,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let mut os_script = rpv_ass::parse_script(OS_DIALOGUE_SCRIPT);
        force(
            &mut os_script,
            &Forced {
                style: "Default".into(),
                look: yellow.clone(),
            },
        );
        let os_style = os_script.styles.iter().find(|s| s.name == "OS").unwrap();
        assert_eq!(Rgb::of(os_style.primary_color), yellow.color);
        assert!(os_style.italic);
    }

    #[test]
    fn ssa_top_dialogue_included_and_ssa_middle_sign_excluded() {
        const SSA_SCRIPT: &str = "\
[Script Info]
ScriptType: v4.00
PlayResX: 1920
PlayResY: 1080
[V4 Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding
Style: Default,Arial,62,16777215,255,0,0,-1,0,1,3,1,2,100,100,50,0,1
Style: italics_top,Arial,62,16777215,255,0,0,-1,-1,1,3,1,6,100,100,45,0,1
Style: MiddleCard,Arial,62,16777215,255,0,0,-1,0,1,3,1,9,100,100,50,0,1
[Events]
";
        let yellow = find(&[], SubSize::Medium, "yellow");
        let mut script = rpv_ass::parse_script(SSA_SCRIPT);
        force(
            &mut script,
            &Forced {
                style: "Default".into(),
                look: yellow.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        assert_eq!(Rgb::of(by_name("Default").primary_color), yellow.color);
        assert_eq!(
            Rgb::of(by_name("italics_top").primary_color),
            yellow.color,
            "SSA Alignment=6 (top-center) dialogue must be forced"
        );
        assert!(by_name("italics_top").italic);
        assert_ne!(
            Rgb::of(by_name("MiddleCard").primary_color),
            yellow.color,
            "SSA Alignment=9 (middle-left) sign must stay untouched"
        );
    }

    #[test]
    fn anime_named_base_with_italics_and_dummy_default_preserves_italic_and_copies_upright() {
        const ANIME_SCRIPT: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1
Style: Kusuriya,Trebuchet MS,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Trebuchet MS,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let yellow = find(&[], SubSize::Medium, "yellow");
        // 1. Paused directly on `italics` before any `Kusuriya` cue was seen.
        let mut script = rpv_ass::parse_script(ANIME_SCRIPT);
        force(
            &mut script,
            &Forced {
                style: "italics".into(),
                look: yellow.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|st| st.name == name).unwrap();
        assert_eq!(Rgb::of(by_name("Kusuriya").primary_color), yellow.color);
        assert!(!by_name("Kusuriya").italic);
        assert_eq!(Rgb::of(by_name("italics").primary_color), yellow.color);
        assert!(
            by_name("italics").italic,
            "italics must keep italic when paired with anime-named upright base"
        );
        assert_eq!(
            by_name("Default").font_name,
            "Arial",
            "dummy 20px Default untouched"
        );

        let maomao_only = [ass_packet_cue(
            1,
            236_770,
            238_750,
            "italics",
            "Maomao (Ｍ) ",
            "Não quero participar.",
        )];
        let copied = copy(ANIME_SCRIPT, &maomao_only, "Diários").unwrap();
        assert_eq!(copied.family, "Trebuchet MS");
        assert!(!copied.italic, "copy must take upright Kusuriya base");

        // 2. Paused in a gap (0 cues loaded) must pick real 62px Kusuriya, not dummy 20px Default.
        assert_eq!(header_main_style(ANIME_SCRIPT).as_deref(), Some("Kusuriya"));

        // 3. Script defining ONLY `Style: italics` (relying on libass fallback for Default).
        const ITALICS_ONLY: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: italics,Trebuchet MS,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let mut only = rpv_ass::parse_script(ITALICS_ONLY);
        force(
            &mut only,
            &Forced {
                style: "italics".into(),
                look: yellow.clone(),
            },
        );
        assert_eq!(Rgb::of(only.styles[0].primary_color), yellow.color);
        assert!(
            only.styles[0].italic,
            "standalone italics-only style must keep italic"
        );
    }

    #[test]
    fn unplaced_sfx_rotated_and_middle_signs_cannot_hijack_dialogue_family() {
        const SIGN_HEAVY: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: SFX,Impact,50,&H0000FFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
Style: TiltedBanner,Georgia,48,&H00FF8800,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,12,1,2,0,8,20,20,20,1
Style: CenterBox,Georgia,48,&H00FF8800,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,20,20,20,1
[Events]
";
        let mut tracker = MainStyle::default();
        let mut cues = Vec::new();
        for i in 0..5u32 {
            cues.push(ass_packet_cue(
                i,
                i64::from(i) * 500,
                i64::from(i) * 500 + 400,
                "SFX",
                "",
                "BOOM",
            ));
            cues.push(ass_packet_cue(
                10 + i,
                i64::from(i) * 500,
                i64::from(i) * 500 + 400,
                "TiltedBanner",
                "",
                "Plaquinha",
            ));
            cues.push(ass_packet_cue(
                20 + i,
                i64::from(i) * 500,
                i64::from(i) * 500 + 400,
                "CenterBox",
                "",
                "Cartão",
            ));
        }
        cues.push(ass_packet_cue(
            30,
            3000,
            5000,
            "italics",
            "Maomao (Ｍ) ",
            "Não quero participar.",
        ));
        let detected = tracker.update(Some(2), SIGN_HEAVY, &cues);
        let (base, _) = resolve_forced(SIGN_HEAVY, detected.as_deref(), &cues, &[]);
        assert_eq!(
            base, "Default",
            "unplaced signs must not hijack base dialogue style (detected={detected:?})"
        );
        // Even if only rotated/middle signs were seen before pausing, resolve_forced falls back to Default.
        let (base_from_tilt, _) = resolve_forced(SIGN_HEAVY, Some("TiltedBanner"), &[], &[]);
        let (base_from_center, _) = resolve_forced(SIGN_HEAVY, Some("CenterBox"), &[], &[]);
        assert_eq!(base_from_tilt, "Default");
        assert_eq!(base_from_center, "Default");
    }

    #[test]
    fn dotted_vo_os_numbered_dialogue_siblings_and_prefix_modifiers_are_forced() {
        const VARIANTS: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Dialogue_1,Arial,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Dialogue_2,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,8,100,100,45,1
Style: Dialogue_1 (V.O.),Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: V.O. Italics,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Dialogue_1 (O.S.),Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Dialogue_1_It,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: Telepathy,Arial,60,&H00EEEEEE,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: OS,Impact,50,&H0000FFFF,&H000000FF,&H00201000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,20,1
[Events]
";
        let yellow = find(&[], SubSize::Medium, "yellow");
        let mut script = rpv_ass::parse_script(VARIANTS);
        force(
            &mut script,
            &Forced {
                style: "Dialogue_1".into(),
                look: yellow.clone(),
            },
        );
        let by_name = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        for variant in [
            "Dialogue_1",
            "Dialogue_2",
            "Dialogue_1 (V.O.)",
            "V.O. Italics",
            "Dialogue_1 (O.S.)",
            "Dialogue_1_It",
            "Telepathy",
        ] {
            assert_eq!(
                Rgb::of(by_name(variant).primary_color),
                yellow.color,
                "{variant:?} must receive forced look"
            );
        }
        assert!(by_name("Dialogue_1 (V.O.)").italic);
        assert!(by_name("V.O. Italics").italic);
        assert!(by_name("Dialogue_1 (O.S.)").italic);
        assert!(by_name("Dialogue_1_It").italic);
        assert!(by_name("Telepathy").italic);
        assert_ne!(
            Rgb::of(by_name("OS").primary_color),
            yellow.color,
            "standalone sign-styled OS must remain untouched"
        );
    }

    #[test]
    fn copy_with_detected_uses_tracked_style_in_gap_on_multi_track_header() {
        const MULTI_HEAD: &str = "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Bokurano,Continuum Bold,53,&H00DED0C8,&H000019FF,&H003E221B,&H00000000,0,0,0,0,100,100,0.5,0,1,3.5,0,2,60,60,33,0\nStyle: Padrão CR,Trebuchet MS,45,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,1,1,2,40,40,15,1\n[Events]\n";
        let mut tracker = MainStyle::default();
        let seen = [
            ass_packet_cue(1, 1000, 3000, "Bokurano", "", "When did you decide?"),
            ass_packet_cue(2, 4000, 6000, "Bokurano", "", "Late last night."),
        ];
        let tracked = tracker.update(Some(2), MULTI_HEAD, &seen);
        // Paused later in a gap (0 cues active): copy_with_detected must still copy `Bokurano`,
        // not fall back to `Padrão CR`.
        let copied = copy_with_detected(MULTI_HEAD, tracked.as_deref(), &[], "Bokurano").unwrap();
        assert_eq!(copied.family, "Continuum Bold");
        assert_eq!(copied.weight, 400);
    }

    #[test]
    fn reposition_script_flips_edges_keeps_middle_and_skips_rotated() {
        const S: &str = "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Bot,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\nStyle: BotL,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,1,10,10,10,1\nStyle: TopR,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,9,10,10,10,1\nStyle: Mid,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,5,10,10,10,1\nStyle: Rot,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,15,1,1,0,2,10,10,10,1\n[Events]\n";
        let mut script = rpv_ass::parse_script(S);
        reposition_script(&mut script, SubPosition::Top);
        assert_eq!(script.styles[0].alignment, 8);
        assert_eq!(script.styles[1].alignment, 7);
        assert_eq!(script.styles[2].alignment, 9);
        assert_eq!(script.styles[3].alignment, 5);
        assert_eq!(script.styles[4].alignment, 2);
        // Idempotent when applied again to the same target.
        reposition_script(&mut script, SubPosition::Top);
        assert_eq!(script.styles[0].alignment, 8);
        // Flipping back to Bottom flips top rows only.
        reposition_script(&mut script, SubPosition::Bottom);
        assert_eq!(script.styles[0].alignment, 2);
        assert_eq!(script.styles[1].alignment, 1);
        assert_eq!(script.styles[2].alignment, 3);
        assert_eq!(script.styles[3].alignment, 5);
        assert_eq!(script.styles[4].alignment, 2);

        // SSA legacy alignments (bottom 1/2/3 <-> top 5/6/7).
        const SSA: &str = "[Script Info]\nScriptType: v4.00\n[V4 Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\nStyle: Default,Arial,20,16777215,255,0,0,0,0,1,1,0,2,10,10,10,0,1\n[Events]\n";
        let mut ssa = rpv_ass::parse_script(SSA);
        reposition_script(&mut ssa, SubPosition::Top);
        assert_eq!(ssa.styles[0].alignment, 6);
        reposition_script(&mut ssa, SubPosition::Bottom);
        assert_eq!(ssa.styles[0].alignment, 2);
    }

    #[test]
    fn reposition_cues_moves_dialogue_alignment_skips_signs_and_reuses_arcs() {
        let dialogue = ass_packet_cue(1, 0, 2000, "Default", "", "{\\an2}Hello");
        let sign_pos = ass_packet_cue(2, 0, 2000, "Default", "", "{\\an2\\pos(100,100)}Sign");
        let sign_move = ass_packet_cue(3, 0, 2000, "Default", "", "{\\an2\\move(0,0,10,10)}Move");
        let sign_draw = ass_packet_cue(4, 0, 2000, "Default", "", "{\\an2\\p1}m 0 0 l 10 10");
        let cues = vec![dialogue, sign_pos, sign_move, sign_draw];
        let moved = reposition_cues(&cues, SubPosition::Top, &[]);
        let first_tags = moved[0]
            .ass
            .as_ref()
            .unwrap()
            .event
            .spans
            .iter()
            .find_map(|s| {
                if let rpv_ass::Span::Tags(tags) = s {
                    Some(tags.as_slice())
                } else {
                    None
                }
            });
        assert!(matches!(
            first_tags,
            Some([rpv_ass::Tag::Alignment(Some(rpv_ass::Alignment::Numpad(8)))])
        ));
        assert!(std::sync::Arc::ptr_eq(
            moved[1].ass.as_ref().unwrap(),
            cues[1].ass.as_ref().unwrap()
        ));
        assert!(std::sync::Arc::ptr_eq(
            moved[2].ass.as_ref().unwrap(),
            cues[2].ass.as_ref().unwrap()
        ));
        assert!(std::sync::Arc::ptr_eq(
            moved[3].ass.as_ref().unwrap(),
            cues[3].ass.as_ref().unwrap()
        ));
        let reused = reposition_cues(&cues, SubPosition::Top, &moved);
        assert!(std::sync::Arc::ptr_eq(
            reused[0].ass.as_ref().unwrap(),
            moved[0].ass.as_ref().unwrap()
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn ass_packet_cue_full(
        read_order: u32,
        start_ms: i64,
        end_ms: i64,
        style: &str,
        actor: &str,
        margin_l: i32,
        margin_r: i32,
        margin_v: i32,
        effect: &str,
        text: &str,
    ) -> crate::subtitle::Cue {
        let packet = rpv_core::Packet {
            stream: 0,
            pts: Some(start_ms),
            dts: None,
            duration: Some(end_ms - start_ms),
            keyframe: true,
            data: format!(
                "{read_order},0,{style},{actor},{margin_l},{margin_r},{margin_v},{effect},{text}"
            )
            .into_bytes(),
        };
        crate::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap()
    }

    #[test]
    fn mushoku_06_themes_plain_endcima_and_tradu_variants_while_preserving_fx_and_titles() {
        const MUSHOKU: &str = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 1280
PlayResY: 720
ScaledBorderAndShadow: yes
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Tradu,Trebuchet MS,40,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,1,2,30,30,20,1
Style: Tradu - Copy,Trebuchet MS,40,&H00FFFFFF,&H000000FF,&H00560011,&H00000000,0,0,0,0,100,100,0,0,1,2,1,2,30,30,20,1
Style: EndCima,Vijaya,55,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1.5,1,8,10,10,10,1
Style: EndBaixo,Vijaya,55,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1.5,1,2,10,10,15,1
Style: Titulo,Georgia,50,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,20,20,260,1
Style: EA,Impact,40,&H0000FFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,10,10,10,1
[Events]
";
        let empty_end_1 = ass_packet_cue_full(0, 1000, 3000, "EndBaixo", "", 0, 0, 0, "", "");
        let empty_end_2 = ass_packet_cue_full(1, 3000, 5000, "EndBaixo", "", 0, 0, 0, "", "   ");
        let tradu = ass_packet_cue_full(2, 5000, 8000, "Tradu", "", 0, 0, 0, "", "Olá!");
        let tradu_copy = ass_packet_cue_full(3, 8000, 11000, "Tradu - Copy", "", 0, 0, 0, "", "Ei");
        let tradu_an1 =
            ass_packet_cue_full(4, 11000, 14000, "Tradu", "", 0, 0, 0, "", r"{\an1}No canto");
        let end_cima_op = ass_packet_cue_full(
            5,
            327_000,
            331_000,
            "EndCima",
            "",
            0,
            0,
            0,
            "",
            r"{\fad(150,150)}souzou no ue daremo tatenu basho",
        );
        let end_cima_fx = ass_packet_cue_full(
            6,
            1_352_000,
            1_355_000,
            "EndCima",
            "",
            0,
            0,
            0,
            "fx",
            r"{\an5\pos(640,100)\move(640,100,640,90)\fry20\t(0,200,\fscx120)\p1}m 0 0 l 10 10",
        );
        let end_baixo_ed = ass_packet_cue_full(
            7, 1_352_000, 1_355_000, "EndBaixo", "", 0, 0, 0, "", "Ending",
        );
        let titulo_mid =
            ass_packet_cue_full(8, 20000, 23000, "Titulo", "", 0, 0, 260, "", "Episódio 6");
        let ea_pos = ass_packet_cue_full(
            9,
            25000,
            28000,
            "EA",
            "",
            0,
            0,
            0,
            "",
            r"{\pos(300,200)}Placa",
        );
        let cues = [
            empty_end_1,
            empty_end_2,
            tradu,
            tradu_copy,
            tradu_an1,
            end_cima_op,
            end_cima_fx,
            end_baixo_ed,
            titulo_mid,
            ea_pos,
        ];

        // Empty EndBaixo events and "end" style name must not hijack MainStyle.
        let mut tracker = MainStyle::default();
        let detected = tracker.update(Some(2), MUSHOKU, &cues[..2]);
        assert_eq!(detected, None);
        let detected = tracker.update(Some(2), MUSHOKU, &cues);
        assert_eq!(detected.as_deref(), Some("Tradu"));

        let (base, family) = dialogue_family(&rpv_ass::parse_script(MUSHOKU), "Tradu");
        assert_eq!(base, "Tradu");
        assert!(
            family.iter().any(|s| s == "Tradu - Copy"),
            "Tradu - Copy must join dialogue family: {family:?}"
        );

        let (resolved_base, out) =
            resolve_forced_for(MUSHOKU, detected.as_deref(), &cues, &[], true);
        assert_eq!(resolved_base, "Tradu");
        assert_eq!(out[2].ass.as_ref().unwrap().event.style, "Tradu");
        assert_eq!(out[3].ass.as_ref().unwrap().event.style, "Tradu - Copy");
        assert_eq!(
            out[4].ass.as_ref().unwrap().event.style,
            "Tradu",
            "Tradu {{\\an1}} must stay themed instead of reverting font"
        );
        assert_eq!(
            out[5].ass.as_ref().unwrap().event.style,
            themed_style_name("EndCima")
        );
        assert!(
            std::sync::Arc::ptr_eq(out[6].ass.as_ref().unwrap(), cues[6].ass.as_ref().unwrap()),
            "EndCima fx event must stay untouched"
        );
        assert_eq!(
            out[7].ass.as_ref().unwrap().event.style,
            themed_style_name("EndBaixo")
        );
        assert!(
            std::sync::Arc::ptr_eq(out[8].ass.as_ref().unwrap(), cues[8].ass.as_ref().unwrap()),
            "mid-screen Titulo (MarginV=260/720) must stay untouched"
        );
        assert!(
            std::sync::Arc::ptr_eq(out[9].ass.as_ref().unwrap(), cues[9].ass.as_ref().unwrap()),
            "EA \\pos sign must stay untouched"
        );

        // Verify via rpv_assrender::Renderer that Crunchyroll and Eternal apply full theme to
        // EndCima OP while keeping top position and keeping EndCima fx untouched.
        for look in [
            SubStyle {
                name: "Crunchyroll".into(),
                family: "DejaVu Sans".into(),
                weight: 700,
                italic: false,
                size: SubSize::Medium,
                color: Rgb(0xFF, 0xFF, 0xFF),
                outline: Outline::Thick,
                outline_color: BLACK,
                shadow: Shadow::Strong,
                backdrop: Backdrop::None,
                blur: Blur::None,
            },
            SubStyle {
                name: "Eternal".into(),
                family: "DejaVu Serif".into(),
                weight: 400,
                italic: false,
                size: SubSize::Large,
                color: Rgb(0xFF, 0xF1, 0xA0),
                outline: Outline::Thin,
                outline_color: BLACK,
                shadow: Shadow::Strong,
                backdrop: Backdrop::None,
                blur: Blur::None,
            },
        ] {
            let mut script = rpv_ass::parse_script(MUSHOKU);
            force(
                &mut script,
                &Forced {
                    style: resolved_base.clone(),
                    look: look.clone(),
                },
            );
            let orig_end = script.styles.iter().find(|s| s.name == "EndCima").unwrap();
            assert_eq!(orig_end.font_name, "Vijaya");
            assert_eq!(orig_end.font_size, 55.0);
            assert!(!orig_end.bold);

            let fonts = rpv_assrender::FontSelector::new(&[], &[]);
            let mut renderer = rpv_assrender::Renderer::new(&script, fonts);
            renderer.set_frame_size(1280, 720, 1280, 720);
            for cue in &out {
                if let Some(ass) = cue.ass.as_ref() {
                    renderer.push_event(ass);
                }
            }
            let op_layout = renderer.layout(328_000);
            assert_eq!(op_layout.events.len(), 1);
            let op_ev = &op_layout.events[0];
            assert_eq!(
                op_ev.alignment, 6,
                "top-center alignment (VALIGN_TOP | HALIGN_CENTER)"
            );
            assert!(
                op_ev.rect.y < 120,
                "EndCima OP must remain at top: {:?}",
                op_ev.rect
            );
            let glyph = &op_ev.glyphs[0];
            assert_eq!(Rgb::of(glyph.colors[0]), look.color);
            assert_eq!(glyph.bold_weight >= 700, look.is_bold());
            let expected_size = MEDIUM * scale_of(look.size) * (720.0 / PLAY_RES_Y);
            assert!(
                (glyph.size - expected_size).abs() < 1.5,
                "expected size ~{expected_size}, got {}",
                glyph.size
            );
        }
    }

    #[test]
    fn real_anime_dialogue_margins_variants_and_plain_vs_margin_card_captions() {
        // Kite: every Default dialogue line has MarginV=50 on 1080p + inline pink color/size.
        const KITE: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: Default,Arial,60,&H00FFFFFF,&H00000000,-1,0,100,100,0,1,2,1,2,20,20,50
[Events]
";
        let kite_cue = [ass_packet_cue_full(
            1,
            1000,
            3000,
            "Default",
            "",
            0,
            0,
            50,
            "",
            r"{\fs50\c&HE321EB&\3c&HBB12AE&}Sawa!",
        )];
        let (_, kite_out) = resolve_forced_for(KITE, Some("Default"), &kite_cue, &[], true);
        let kite_ev = &kite_out[0].ass.as_ref().unwrap().event;
        assert_eq!(kite_ev.style, "Default");
        assert_eq!(kite_ev.margin_v, 50);
        assert!(
            kite_ev
                .spans
                .iter()
                .all(|s| !matches!(s, rpv_ass::Span::Tags(_)))
        );

        // Black Clover: Black-Opening themed, Black-Flashback-Inside in dialogue family,
        // narrow margin boxes (>50% width), an=4/6 and MarginV > 18% untouched.
        const BC: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: Black-Dialogue,Trebuchet MS,64,&H00FFFFFF,&H00000000,-1,0,100,100,0,1,3,1,2,80,80,45
Style: Black-Flashback-Inside,Trebuchet MS,64,&H00FFFFFF,&H00000000,-1,-1,100,100,0,1,3,1,2,80,80,45
Style: Black-Opening,Georgia,48,&H0000FFFF,&H00000000,0,0,100,100,0,1,2,0,8,20,20,30
Style: sign_4680_box,Impact,40,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,8,700,700,40
Style: sign_4870_side,Impact,40,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,4,40,40,40
Style: Black-EpTitle,Georgia,60,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,2,40,40,260
[Events]
";
        let (_, bc_fam) = dialogue_family(&rpv_ass::parse_script(BC), "Black-Dialogue");
        assert!(bc_fam.iter().any(|s| s == "Black-Flashback-Inside"));
        let bc_cues = [
            ass_packet_cue(1, 0, 1000, "Black-Opening", "", "OP"),
            ass_packet_cue(2, 0, 1000, "sign_4680_box", "", "Narrow box"),
            ass_packet_cue(3, 0, 1000, "sign_4870_side", "", "Mid-left"),
            ass_packet_cue(4, 0, 1000, "Black-EpTitle", "", "Ep 1"),
        ];
        let (_, bc_out) = resolve_forced_for(BC, Some("Black-Dialogue"), &bc_cues, &[], true);
        assert_eq!(
            bc_out[0].ass.as_ref().unwrap().event.style,
            themed_style_name("Black-Opening")
        );
        for i in 1..=3 {
            assert!(
                std::sync::Arc::ptr_eq(
                    bc_out[i].ass.as_ref().unwrap(),
                    bc_cues[i].ass.as_ref().unwrap()
                ),
                "bc cue {i} must stay untouched"
            );
        }

        // Ashita no Joe 2: lyrics keep italic, corner/edge signs themed, ANJ2-Title MarginV=360 untouched.
        const ANJ2: &str = "\
[Script Info]
PlayResX: 1280
PlayResY: 720
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: ANJ2-Dialogue,Arial,48,&H00FFFFFF,&H00000000,-1,0,100,100,0,1,2,1,2,40,40,30
Style: ANJ2-lyrics_opening,Arial,40,&H00FFEEAA,&H00000000,0,-1,100,100,0,1,2,0,8,20,20,20
Style: ANJ2-tobecontinued,Georgia,38,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,3,20,283,30
Style: ANJ2-Title,Georgia,50,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,8,20,20,240
[Events]
";
        let anj_cues = [
            ass_packet_cue(1, 0, 1000, "ANJ2-lyrics_opening", "", "Lyric"),
            ass_packet_cue(2, 0, 1000, "ANJ2-tobecontinued", "", "Continua"),
            ass_packet_cue(3, 0, 1000, "ANJ2-Title", "", "Título"),
        ];
        let (_, anj_out) = resolve_forced_for(ANJ2, Some("ANJ2-Dialogue"), &anj_cues, &[], true);
        assert_eq!(
            anj_out[0].ass.as_ref().unwrap().event.style,
            themed_style_name("ANJ2-lyrics_opening")
        );
        assert_eq!(
            anj_out[1].ass.as_ref().unwrap().event.style,
            themed_style_name("ANJ2-tobecontinued")
        );
        assert!(std::sync::Arc::ptr_eq(
            anj_out[2].ass.as_ref().unwrap(),
            anj_cues[2].ass.as_ref().unwrap()
        ));
        let mut anj_script = rpv_ass::parse_script(ANJ2);
        force(
            &mut anj_script,
            &Forced {
                style: "ANJ2-Dialogue".into(),
                look: find(&[], SubSize::Medium, "yellow"),
            },
        );
        assert!(
            anj_script
                .styles
                .iter()
                .find(|s| s.name == themed_style_name("ANJ2-lyrics_opening"))
                .unwrap()
                .italic
        );

        // Bokurano / Cobra / Regios / One Pace / Boogiepop.
        const COBRA: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: Fala,Trebuchet MS,60,&H00FFFFFF,&H00000000,-1,0,100,100,0,1,2,1,2,40,40,30
Style: Fala - Copy,Trebuchet MS,60,&H00FFFFFF,&H00005500,-1,0,100,100,0,1,2,1,2,40,40,30
[Events]
";
        let (_, cobra_fam) = dialogue_family(&rpv_ass::parse_script(COBRA), "Fala");
        assert!(cobra_fam.iter().any(|s| s == "Fala - Copy"));

        const MIXED_LIB: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: Padrão CR,Trebuchet MS,60,&H00FFFFFF,&H00000000,-1,0,100,100,0,1,2,1,2,40,40,30
Style: overlay,Trebuchet MS,60,&H1EFFFFFF,&H00000000,-1,0,100,100,0,1,2,1,2,40,40,30
Style: Opening - Eng,Arial,44,&H00FFFFFF,&H00000000,0,0,75,120,0,1,2,0,8,20,20,20
Style: OP-BR,Arial,44,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,8,20,20,20
Style: Title-207-,Georgia,50,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,0,8,20,20,383
[Events]
";
        let (_, mix_fam) = dialogue_family(&rpv_ass::parse_script(MIXED_LIB), "Padrão CR");
        assert!(mix_fam.iter().any(|s| s == "overlay"));
        let mix_cues = [
            ass_packet_cue(1, 0, 1000, "Padrão CR", "", r"{\pos(200,300)}Wall"),
            ass_packet_cue(2, 0, 1000, "Opening - Eng", "", "Stretched"),
            ass_packet_cue(3, 0, 1000, "OP-BR", "", r"{\3c&H112233&}OP line"),
            ass_packet_cue(4, 0, 1000, "Title-207-", "", "Arc"),
            ass_packet_cue(5, 0, 1000, "OP-BR", "", r"{\k20}Karaoke"),
            ass_packet_cue(6, 0, 1000, "Undeclared", "", "Fallback caption"),
        ];
        let (_, mix_out) = resolve_forced_for(MIXED_LIB, Some("Padrão CR"), &mix_cues, &[], true);
        assert_eq!(
            mix_out[0].ass.as_ref().unwrap().event.style,
            orig_style_name("Padrão CR")
        );
        assert!(std::sync::Arc::ptr_eq(
            mix_out[1].ass.as_ref().unwrap(),
            mix_cues[1].ass.as_ref().unwrap()
        ));
        assert_eq!(
            mix_out[2].ass.as_ref().unwrap().event.style,
            themed_style_name("OP-BR")
        );
        assert!(std::sync::Arc::ptr_eq(
            mix_out[3].ass.as_ref().unwrap(),
            mix_cues[3].ass.as_ref().unwrap()
        ));
        assert!(std::sync::Arc::ptr_eq(
            mix_out[4].ass.as_ref().unwrap(),
            mix_cues[4].ass.as_ref().unwrap()
        ));
        assert_eq!(
            mix_out[5].ass.as_ref().unwrap().event.style,
            THEME_FALLBACK_STYLE
        );
    }

    #[test]
    fn webvtt_positioned_cues_strip_look_tags_and_dual_sub_keeps_orig_signs_anchored() {
        const VTT: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, Bold, Italic, ScaleX, ScaleY, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV
Style: Default,Arial,50,&H00FFFFFF,&H00000000,0,0,100,100,0,1,2,1,2,20,20,20
Style: OP,Arial,44,&H00FFEEAA,&H00000000,0,0,100,100,0,1,2,0,2,20,20,20
[Events]
";
        let vtt_cues = [ass_packet_cue(
            1,
            0,
            2000,
            "Default",
            "",
            r"{\an8\pos(960,108)\c&H0000FF&\fs40}Hello",
        )];
        let (_, vtt_out) = resolve_forced_for(VTT, Some("Default"), &vtt_cues, &[], false);
        let ev = &vtt_out[0].ass.as_ref().unwrap().event;
        assert_eq!(ev.style, "Default");
        let tags: Vec<&rpv_ass::Tag> = ev
            .spans
            .iter()
            .filter_map(|s| match s {
                rpv_ass::Span::Tags(t) => Some(t.as_slice()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(tags.iter().any(|t| matches!(t, rpv_ass::Tag::Alignment(_))));
        assert!(
            tags.iter()
                .any(|t| matches!(t, rpv_ass::Tag::Position { .. }))
        );
        assert!(
            !tags
                .iter()
                .any(|t| matches!(t, rpv_ass::Tag::Color { .. } | rpv_ass::Tag::FontSize(_)))
        );

        // Dual subtitle: themed clone flips to Top, while orig clone stays Bottom.
        let mut dual = rpv_ass::parse_script(VTT);
        force(
            &mut dual,
            &Forced {
                style: "Default".into(),
                look: find(&[], SubSize::Medium, "yellow"),
            },
        );
        reposition_script(&mut dual, SubPosition::Top);
        assert_eq!(
            dual.styles
                .iter()
                .find(|s| s.name == themed_style_name("OP"))
                .unwrap()
                .alignment,
            8
        );
        assert_eq!(
            dual.styles
                .iter()
                .find(|s| s.name == orig_style_name("Default"))
                .unwrap()
                .alignment,
            2
        );
        let dual_cues = [
            ass_packet_cue(
                1,
                0,
                2000,
                &orig_style_name("Default"),
                "",
                r"{\an2}Keep me",
            ),
            ass_packet_cue(2, 0, 2000, &themed_style_name("OP"), "", r"{\an2}Flip me"),
        ];
        let moved = reposition_cues(&dual_cues, SubPosition::Top, &[]);
        assert!(std::sync::Arc::ptr_eq(
            moved[0].ass.as_ref().unwrap(),
            dual_cues[0].ass.as_ref().unwrap()
        ));
        assert!(moved[1].ass.as_ref().unwrap().event.spans.iter().any(|s| {
            matches!(s, rpv_ass::Span::Tags(tags) if tags.contains(&rpv_ass::Tag::Alignment(Some(rpv_ass::Alignment::Numpad(8)))))
        }));
    }

    #[test]
    fn weight_blur_half_backdrop_roundtrip_and_script_adjustments() {
        for weight in WEIGHTS {
            let look = SubStyle {
                weight,
                blur: Blur::Strong,
                backdrop: Backdrop::Half,
                ..mine()
            };
            let parsed = parse_line(&line(&look)).expect("saved look parses");
            assert_eq!(parsed.weight, weight);
            assert_eq!(parsed.blur, Blur::Strong);
            assert_eq!(parsed.backdrop, Backdrop::Half);
            assert_eq!(
                Field::Weight.active(&parsed),
                WEIGHTS.iter().position(|&w| w == weight).unwrap()
            );
            assert_eq!(Field::Blur.active(&parsed), 2);
            assert_eq!(Field::Backdrop.active(&parsed), 1);
        }
        let legacy = parse_line("Legacy\tfamily=Noto Sans\tweight=bold\tsize=medium\tcolor=FFFFFF\toutline=thin\toutline-color=000000\tshadow=none\tbackdrop=none").unwrap();
        assert_eq!(legacy.weight, 700);
        assert!(legacy.is_bold());

        let orig_name = format!("{ORIG_STYLE_PREFIX}Default");
        let ass = format!(
            "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Noto Sans,60,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n\
Style: Sign,Noto Sans,40,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n\
Style: {orig_name},Noto Sans,60,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n\
Style: Rotated,Noto Sans,50,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,12,1,2,1,2,20,20,40,1\n"
        );
        let mut script = rpv_ass::parse_script(&ass);
        apply_script_adjustments(
            &mut script,
            SubAdjust {
                scale_pct: 120,
                offset_pct: 10,
                alpha_scale: 204,
                subtle_tint: true,
            },
        );
        let style = |name: &str| script.styles.iter().find(|s| s.name == name).unwrap();
        assert!((style("Default").font_size - 72.0).abs() < 1e-6);
        assert_eq!(style("Default").margin_v, 148);
        assert!((style("Sign").font_size - 40.0).abs() < 1e-6);
        assert!((style(&orig_name).font_size - 60.0).abs() < 1e-6);
        assert!((style("Rotated").font_size - 50.0).abs() < 1e-6);
    }

    #[test]
    fn blur_applies_only_with_outline_and_no_backdrop_and_reposition_skips_signs() {
        let base_ass = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Noto Sans,60,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n\
Style: Sign,Noto Sans,40,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n\
Style: OP,Noto Sans,40,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,20,20,40,1\n";
        let mut script = rpv_ass::parse_script(base_ass);
        let style = &mut script.styles[0];
        let mut look = SubStyle {
            blur: Blur::Strong,
            backdrop: Backdrop::None,
            outline: Outline::Thin,
            ..mine()
        };
        apply(style, &look, 1080.0);
        assert!(style.blur > 0.0);
        for (backdrop, outline) in [
            (Backdrop::Half, Outline::Thin),
            (Backdrop::Full, Outline::Thick),
            (Backdrop::None, Outline::None),
        ] {
            look.backdrop = backdrop;
            look.outline = outline;
            apply(style, &look, 1080.0);
            assert_eq!(
                style.blur, 0.0,
                "blur must be 0 for {backdrop:?}/{outline:?}"
            );
        }
        reposition_script(&mut script, SubPosition::Top);
        assert_eq!(
            script
                .styles
                .iter()
                .find(|s| s.name == "Default")
                .unwrap()
                .alignment,
            8
        );
        assert_eq!(
            script
                .styles
                .iter()
                .find(|s| s.name == "Sign")
                .unwrap()
                .alignment,
            2
        );
        assert_eq!(
            script
                .styles
                .iter()
                .find(|s| s.name == "OP")
                .unwrap()
                .alignment,
            2
        );
    }
}
