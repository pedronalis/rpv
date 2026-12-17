//! Override tags (`{...}`) and the text between them.
//!
//! The tag grammar mirrors libass's parser, including its argument splitting: parenthesized
//! arguments are split on commas, a backslash inside them swallows the rest up to the next `)`,
//! and empty arguments disappear. Tags outside parentheses take everything up to the next
//! backslash, so `\fnArial Black` keeps the space and `\fs20abc` swallows `abc` after reading 20.

/// ASS colour: `&HAABBGGRR`, with alpha 0 meaning opaque.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub alpha: u8,
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Color {
    /// Converts the integer form used by styles and colour tags.
    pub fn from_ass(value: u32) -> Self {
        Self {
            alpha: (value >> 24) as u8,
            red: value as u8,
            green: (value >> 8) as u8,
            blue: (value >> 16) as u8,
        }
    }
}

/// Which edge effect a border or shadow tag changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Both,
    X,
    Y,
}

/// Which colour a tag changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorTarget {
    Primary,
    Secondary,
    Outline,
    Back,
}

/// Which alpha a tag changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaTarget {
    Primary,
    Secondary,
    Outline,
    Back,
    All,
}

/// Rotation axis of `\frx`, `\fry` and `\frz`/`\fr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotationAxis {
    X,
    Y,
    Z,
}

/// `\an` (numpad alignment) or the legacy `\a` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Numpad(u8),
    Legacy(u8),
}

/// Font sizing. ASS syntax produces Set/Scale/Style; Em is for CSS projections.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontSizeChange {
    /// Absolute size.
    Set(f64),
    /// Size of the EM square, independent of a font's ASS/FreeType REAL_DIM span.
    /// This host-side variant has no ASS text syntax.
    Em(f64),
    /// Relative change in tenths, as written with a leading sign.
    Scale(f64),
    /// Reset to the style's size.
    Style,
}

/// Karaoke effect introduced by `\k`, `\K`/`\kf` and `\ko`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KaraokeKind {
    /// `\k`: instant swap.
    Instant,
    /// `\K` and `\kf`: smooth sweep.
    Sweep,
    /// `\ko`: outline sweep.
    Outline,
}

/// `\fade` with seven arguments. Times are milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fade {
    pub start_alpha: i32,
    pub mid_alpha: i32,
    pub end_alpha: i32,
    pub times: [i32; 4],
}

/// `\t(...)`: animated tags. Times are milliseconds; `end_ms == 0` means the event end.
#[derive(Clone, Debug, PartialEq)]
pub struct Transform {
    pub start_ms: i32,
    pub end_ms: i32,
    pub accel: f64,
    pub tags: Vec<Tag>,
}

/// Result of `\clip`/`\iclip`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipShape {
    /// Four coordinates, in script pixels.
    Rectangle { x0: i32, y0: i32, x1: i32, y1: i32 },
    /// Drawing commands (`m 0 0 l ...`) with the scale used by `\clip(scale, ...)`.
    Drawing { scale: u32, commands: String },
}

/// One typed override tag.
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    /// `\b`: 0, 1 or an exact font weight. `None` restores the style weight.
    Bold(Option<i32>),
    Italic(Option<bool>),
    Underline(Option<bool>),
    Strikeout(Option<bool>),
    /// `\fn`. `None` restores the style family.
    FontName(Option<String>),
    FontSize(FontSizeChange),
    /// `\fsp`. `None` restores the style spacing.
    FontSpacing(Option<f64>),
    /// `\fscx`, as a ratio.
    ScaleX(Option<f64>),
    /// `\fscy`, as a ratio.
    ScaleY(Option<f64>),
    /// `\fsc`, restoring both style scales.
    ResetScale,
    /// `\frx`, `\fry`, `\frz`/`\fr`. `None` restores the style value (zero for X/Y).
    Rotation {
        axis: RotationAxis,
        degrees: Option<f64>,
    },
    ShearX(f64),
    ShearY(f64),
    /// `\bord`, `\xbord`, `\ybord`. `None` restores the style outline.
    Border {
        axis: Axis,
        width: Option<f64>,
    },
    /// `\shad`, `\xshad`, `\yshad`. `None` restores the style shadow.
    Shadow {
        axis: Axis,
        offset: Option<f64>,
    },
    /// `\blur`, clamped to `0..=100` like libass.
    Blur(f64),
    /// `\be` (blur edges), clamped to `0..=127` after libass's `+0.5` rounding.
    Bevel(u8),
    /// `\fe`. `None` restores the style encoding.
    FontEncoding(Option<i32>),
    /// `\c`, `\1c`..`\4c`. `None` restores the style colour.
    Color {
        target: ColorTarget,
        color: Option<Color>,
    },
    /// `\alpha`, `\1a`..`\4a`. `None` restores the style alpha.
    Alpha {
        target: AlphaTarget,
        alpha: Option<u8>,
    },
    /// `\an`/`\a`. `None` means the value was invalid and libass would use the style alignment.
    Alignment(Option<Alignment>),
    /// `\k`, `\K`, `\kf`, `\ko`; duration in centiseconds.
    Karaoke {
        kind: KaraokeKind,
        duration_cs: f64,
    },
    /// `\kt`; offset in centiseconds.
    KaraokeTiming {
        offset_cs: f64,
    },
    /// `\q`. `None` restores the track wrap style.
    WrapStyle(Option<u8>),
    /// `\r`; `None` restores the event style.
    Reset(Option<String>),
    Position {
        x: f64,
        y: f64,
    },
    /// `\move`; times in milliseconds, absent for the four-argument form.
    Move {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        t1: Option<i32>,
        t2: Option<i32>,
    },
    Origin {
        x: f64,
        y: f64,
    },
    Fade(Fade),
    /// `\fad`/two-argument `\fade`; times in milliseconds.
    FadeSimple {
        in_ms: i32,
        out_ms: i32,
    },
    Transform(Transform),
    /// `\clip` or `\iclip`.
    Clip {
        inverse: bool,
        shape: ClipShape,
    },
    /// `\p`, clamped to zero or more.
    DrawingScale(u32),
    /// `\pbo`, in pixels.
    BaselineOffset(f64),
}

/// A line-break escape inside event text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineBreak {
    /// `\N`, unconditional.
    Hard,
    /// `\n`; renders as a break only with `WrapStyle: 2`, otherwise as a space.
    Soft,
}

/// One piece of event text.
#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    /// Literal text, with escapes already resolved.
    Text(String),
    Break(LineBreak),
    /// `\h`, a non-breaking space.
    HardSpace,
    /// One `{...}` block.
    Tags(Vec<Tag>),
}

/// Splits event text into literal runs, breaks and typed override blocks.
pub fn parse_text(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut literal = String::new();
    let mut i = 0usize;
    // Once no `}` is left, every remaining `{` is literal. Remembering that keeps a long run of
    // unclosed braces linear instead of searching the whole tail once per brace.
    let mut no_closing_brace = false;

    while i < bytes.len() {
        match bytes[i] {
            b'{' if !no_closing_brace => {
                let Some(offset) = text[i + 1..].find('}') else {
                    no_closing_brace = true;
                    literal.push('{');
                    i += 1;
                    continue;
                };
                let end = i + 1 + offset;
                let mut tags = Vec::new();
                parse_tags(&text[i + 1..end], &mut tags);
                if !tags.is_empty() {
                    flush_text(&mut literal, &mut spans);
                    spans.push(Span::Tags(tags));
                }
                i = end + 1;
            }
            b'{' => {
                literal.push('{');
                i += 1;
            }
            b'\\' => match bytes.get(i + 1) {
                Some(b'N') => {
                    flush_text(&mut literal, &mut spans);
                    spans.push(Span::Break(LineBreak::Hard));
                    i += 2;
                }
                Some(b'n') => {
                    flush_text(&mut literal, &mut spans);
                    spans.push(Span::Break(LineBreak::Soft));
                    i += 2;
                }
                Some(b'h') => {
                    flush_text(&mut literal, &mut spans);
                    spans.push(Span::HardSpace);
                    i += 2;
                }
                Some(b'{') => {
                    literal.push('{');
                    i += 2;
                }
                Some(b'}') => {
                    literal.push('}');
                    i += 2;
                }
                _ => {
                    literal.push('\\');
                    i += 1;
                }
            },
            b'\t' => {
                literal.push(' ');
                i += 1;
            }
            _ => {
                let Some(character) = text[i..].chars().next() else {
                    break;
                };
                literal.push(character);
                i += character.len_utf8();
            }
        }
    }
    flush_text(&mut literal, &mut spans);
    spans
}

fn flush_text(literal: &mut String, spans: &mut Vec<Span>) {
    if !literal.is_empty() {
        spans.push(Span::Text(std::mem::take(literal)));
    }
}

// First-byte dispatch matching canonical ASS tag order (longest prefix first per byte).

const MAX_VALID_ARGS: usize = 7;
/// `\t(...)` nests through `parse_tags`; a crafted script must not recurse without bound.
const MAX_TAG_DEPTH: usize = 32;

struct TagArgs {
    items: [(usize, usize); MAX_VALID_ARGS + 1],
    len: usize,
}

impl TagArgs {
    #[inline]
    fn new() -> Self {
        Self {
            items: [(0, 0); MAX_VALID_ARGS + 1],
            len: 0,
        }
    }

    #[inline]
    fn as_slice(&self) -> &[(usize, usize)] {
        &self.items[..self.len]
    }
}

#[inline]
fn find_tag(tail: &str) -> Option<(&'static str, bool)> {
    let candidates: &[(&str, bool)] = match *tail.as_bytes().first()? {
        b'1' => &[("1c", false), ("1a", false)],
        b'2' => &[("2c", false), ("2a", false)],
        b'3' => &[("3c", false), ("3a", false)],
        b'4' => &[("4c", false), ("4a", false)],
        b'a' => &[("alpha", false), ("an", false), ("a", false)],
        b'b' => &[
            ("blur", false),
            ("bord", false),
            ("be", false),
            ("b", false),
        ],
        b'c' => &[("clip", true), ("c", false)],
        b'f' => &[
            ("fax", false),
            ("fay", false),
            ("fscx", false),
            ("fscy", false),
            ("fsc", false),
            ("fsp", false),
            ("fs", false),
            ("frx", false),
            ("fry", false),
            ("frz", false),
            ("fr", false),
            ("fn", false),
            ("fade", true),
            ("fad", true),
            ("fe", false),
        ],
        b'i' => &[("iclip", true), ("i", false)],
        b'k' => &[("kt", false), ("kf", false), ("ko", false), ("k", false)],
        b'K' => &[("K", false)],
        b'm' => &[("move", true)],
        b'o' => &[("org", true)],
        b'p' => &[("pos", true), ("pbo", false), ("p", false)],
        b'q' => &[("q", false)],
        b'r' => &[("r", false)],
        b's' => &[("shad", false), ("s", false)],
        b't' => &[("t", true)],
        b'u' => &[("u", false)],
        b'x' => &[("xbord", false), ("xshad", false)],
        b'y' => &[("ybord", false), ("yshad", false)],
        _ => return None,
    };
    candidates
        .iter()
        .find(|&&(name, _)| tail.starts_with(name))
        .copied()
}

fn parse_tags(body: &str, out: &mut Vec<Tag>) {
    parse_tags_at(body, out, 0);
}

fn parse_tags_at(body: &str, out: &mut Vec<Tag>, depth: usize) {
    let bytes = body.as_bytes();
    let mut p = 0usize;

    while p < bytes.len() {
        while p < bytes.len() && bytes[p] != b'\\' {
            p += 1;
        }
        if p >= bytes.len() {
            break;
        }
        p += 1;
        while p < bytes.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
            p += 1;
        }

        let name_at = p;
        let mut q = p;
        while q < bytes.len() && bytes[q] != b'(' && bytes[q] != b'\\' {
            q += 1;
        }
        if q == name_at {
            continue;
        }
        let name_end = q;

        let mut args = TagArgs::new();
        let mut backslash_arg = false;
        if q < bytes.len() && bytes[q] == b'(' {
            q += 1;
            loop {
                while q < bytes.len() && (bytes[q] == b' ' || bytes[q] == b'\t') {
                    q += 1;
                }
                let mut r = q;
                while r < bytes.len() && bytes[r] != b',' && bytes[r] != b'\\' && bytes[r] != b')' {
                    r += 1;
                }
                if r < bytes.len() && bytes[r] == b',' {
                    push_arg(body, &mut args, q, r);
                    q = r + 1;
                } else {
                    if r < bytes.len() && bytes[r] == b'\\' {
                        backslash_arg = true;
                        r = match body[r..].find(')') {
                            Some(offset) => r + offset,
                            None => bytes.len(),
                        };
                    }
                    push_arg(body, &mut args, q, r);
                    q = r;
                    if q < bytes.len() {
                        q += 1;
                    }
                    break;
                }
            }
        }

        let tail = &body[name_at..name_end];
        let Some((name, complex)) = find_tag(tail) else {
            p = q;
            continue;
        };
        let after_name = name_at + name.len();
        if !complex {
            push_arg(body, &mut args, after_name, name_end);
        }
        apply_tag(name, body, args.as_slice(), backslash_arg, out, depth);
        p = q;
    }
}

fn push_arg(body: &str, args: &mut TagArgs, start: usize, end: usize) {
    if args.len > MAX_VALID_ARGS {
        return;
    }
    let mut end = end;
    while end > start && matches!(body.as_bytes()[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    if end > start {
        args.items[args.len] = (start, end);
        args.len += 1;
    }
}

fn arg<'a>(body: &'a str, args: &[(usize, usize)], index: usize) -> &'a str {
    args.get(index)
        .map_or("", |&(start, end)| &body[start..end])
}

fn apply_tag(
    name: &str,
    body: &str,
    args: &[(usize, usize)],
    backslash_arg: bool,
    out: &mut Vec<Tag>,
    depth: usize,
) {
    let value = arg(body, args, 0);
    let has_arg = !args.is_empty();

    match name {
        "xbord" => out.push(Tag::Border {
            axis: Axis::X,
            width: has_arg.then(|| parse_double(value).max(0.0)),
        }),
        "ybord" => out.push(Tag::Border {
            axis: Axis::Y,
            width: has_arg.then(|| parse_double(value).max(0.0)),
        }),
        "bord" => out.push(Tag::Border {
            axis: Axis::Both,
            width: has_arg.then(|| parse_double(value).max(0.0)),
        }),
        "xshad" => out.push(Tag::Shadow {
            axis: Axis::X,
            offset: has_arg.then(|| parse_double(value)),
        }),
        "yshad" => out.push(Tag::Shadow {
            axis: Axis::Y,
            offset: has_arg.then(|| parse_double(value)),
        }),
        "shad" => out.push(Tag::Shadow {
            axis: Axis::Both,
            offset: has_arg.then(|| parse_double(value).max(0.0)),
        }),
        "fax" => out.push(Tag::ShearX(if has_arg { parse_double(value) } else { 0.0 })),
        "fay" => out.push(Tag::ShearY(if has_arg { parse_double(value) } else { 0.0 })),
        "blur" => {
            let blur = if has_arg { parse_double(value) } else { 0.0 };
            out.push(Tag::Blur(blur.clamp(0.0, 100.0)));
        }
        "fscx" => out.push(Tag::ScaleX(
            has_arg.then(|| (parse_double(value) / 100.0).max(0.0)),
        )),
        "fscy" => out.push(Tag::ScaleY(
            has_arg.then(|| (parse_double(value) / 100.0).max(0.0)),
        )),
        "fsc" => out.push(Tag::ResetScale),
        "fsp" => out.push(Tag::FontSpacing(has_arg.then(|| parse_double(value)))),
        "fs" => {
            if !has_arg {
                out.push(Tag::FontSize(FontSizeChange::Style));
            } else {
                let size = parse_double(value);
                let relative = matches!(value.as_bytes().first(), Some(b'+' | b'-'));
                let change = if relative {
                    FontSizeChange::Scale(size)
                } else if size <= 0.0 {
                    FontSizeChange::Style
                } else {
                    FontSizeChange::Set(size)
                };
                out.push(Tag::FontSize(change));
            }
        }
        "frx" => out.push(Tag::Rotation {
            axis: RotationAxis::X,
            degrees: has_arg.then(|| parse_double(value)),
        }),
        "fry" => out.push(Tag::Rotation {
            axis: RotationAxis::Y,
            degrees: has_arg.then(|| parse_double(value)),
        }),
        "frz" | "fr" => out.push(Tag::Rotation {
            axis: RotationAxis::Z,
            degrees: has_arg.then(|| parse_double(value)),
        }),
        "fn" => {
            let family = value.trim_start_matches([' ', '\t']);
            out.push(Tag::FontName(
                if !has_arg || family.is_empty() || family == "0" {
                    None
                } else {
                    Some(family.to_string())
                },
            ));
        }
        "alpha" => out.push(Tag::Alpha {
            target: AlphaTarget::All,
            alpha: has_arg.then(|| parse_alpha(value)),
        }),
        "1a" | "2a" | "3a" | "4a" => out.push(Tag::Alpha {
            target: alpha_target(name),
            alpha: has_arg.then(|| parse_alpha(value)),
        }),
        "an" => {
            let value = parse_int(value);
            out.push(Tag::Alignment(
                (1..=9)
                    .contains(&value)
                    .then_some(Alignment::Numpad(value as u8)),
            ));
        }
        "a" => {
            let value = parse_int(value);
            let alignment = if (1..=11).contains(&value) {
                let value = if value & 3 == 0 { 5 } else { value };
                Some(Alignment::Legacy(value as u8))
            } else {
                None
            };
            out.push(Tag::Alignment(alignment));
        }
        "pos" => {
            if args.len() == 2 {
                out.push(Tag::Position {
                    x: parse_double(arg(body, args, 0)),
                    y: parse_double(arg(body, args, 1)),
                });
            }
        }
        "move" => {
            if args.len() == 4 || args.len() == 6 {
                let mut t1 = None;
                let mut t2 = None;
                if args.len() == 6 {
                    let first = parse_int(arg(body, args, 4));
                    let second = parse_int(arg(body, args, 5));
                    let (start, end) = if first > second {
                        (second, first)
                    } else {
                        (first, second)
                    };
                    t1 = Some(start);
                    t2 = Some(end);
                }
                out.push(Tag::Move {
                    x1: parse_double(arg(body, args, 0)),
                    y1: parse_double(arg(body, args, 1)),
                    x2: parse_double(arg(body, args, 2)),
                    y2: parse_double(arg(body, args, 3)),
                    t1,
                    t2,
                });
            }
        }
        "org" => {
            if args.len() == 2 {
                out.push(Tag::Origin {
                    x: parse_double(arg(body, args, 0)),
                    y: parse_double(arg(body, args, 1)),
                });
            }
        }
        "fad" | "fade" => match args.len() {
            2 => out.push(Tag::FadeSimple {
                in_ms: parse_int(arg(body, args, 0)),
                out_ms: parse_int(arg(body, args, 1)),
            }),
            7 => out.push(Tag::Fade(Fade {
                start_alpha: parse_int(arg(body, args, 0)),
                mid_alpha: parse_int(arg(body, args, 1)),
                end_alpha: parse_int(arg(body, args, 2)),
                times: [
                    parse_int(arg(body, args, 3)),
                    parse_int(arg(body, args, 4)),
                    parse_int(arg(body, args, 5)),
                    parse_int(arg(body, args, 6)),
                ],
            })),
            _ => {}
        },
        "t" => {
            if let Some(transform) = parse_transform(body, args, backslash_arg, depth) {
                out.push(Tag::Transform(transform));
            }
        }
        "clip" | "iclip" => {
            if let Some(shape) = parse_clip(body, args) {
                out.push(Tag::Clip {
                    inverse: name == "iclip",
                    shape,
                });
            }
        }
        "c" | "1c" | "2c" | "3c" | "4c" => out.push(Tag::Color {
            target: color_target(name),
            color: has_arg.then(|| parse_color(value)),
        }),
        "r" => out.push(Tag::Reset(has_arg.then(|| value.to_string()))),
        "be" => out.push(Tag::Bevel(parse_bevel(value, has_arg))),
        "b" => {
            let weight = if has_arg {
                let weight = parse_int(value);
                (weight == 0 || weight == 1 || weight >= 100).then_some(weight)
            } else {
                None
            };
            out.push(Tag::Bold(weight));
        }
        "i" => out.push(Tag::Italic(parse_flag(value, has_arg))),
        "s" => out.push(Tag::Strikeout(parse_flag(value, has_arg))),
        "u" => out.push(Tag::Underline(parse_flag(value, has_arg))),
        "kt" => out.push(Tag::KaraokeTiming {
            offset_cs: if has_arg { parse_double(value) } else { 0.0 },
        }),
        "kf" | "K" => out.push(Tag::Karaoke {
            kind: KaraokeKind::Sweep,
            duration_cs: karaoke_duration(value, has_arg),
        }),
        "ko" => out.push(Tag::Karaoke {
            kind: KaraokeKind::Outline,
            duration_cs: karaoke_duration(value, has_arg),
        }),
        "k" => out.push(Tag::Karaoke {
            kind: KaraokeKind::Instant,
            duration_cs: karaoke_duration(value, has_arg),
        }),
        "pbo" => out.push(Tag::BaselineOffset(if has_arg {
            parse_double(value)
        } else {
            0.0
        })),
        "p" => out.push(Tag::DrawingScale(parse_int(value).max(0) as u32)),
        "q" => {
            let wrap = if has_arg {
                let wrap = parse_int(value);
                (0..=3).contains(&wrap).then_some(wrap as u8)
            } else {
                None
            };
            out.push(Tag::WrapStyle(wrap));
        }
        "fe" => out.push(Tag::FontEncoding(has_arg.then(|| parse_int(value)))),
        _ => {}
    }
}

fn color_target(name: &str) -> ColorTarget {
    match name {
        "2c" => ColorTarget::Secondary,
        "3c" => ColorTarget::Outline,
        "4c" => ColorTarget::Back,
        _ => ColorTarget::Primary,
    }
}

fn alpha_target(name: &str) -> AlphaTarget {
    match name {
        "2a" => AlphaTarget::Secondary,
        "3a" => AlphaTarget::Outline,
        "4a" => AlphaTarget::Back,
        _ => AlphaTarget::Primary,
    }
}

fn parse_flag(value: &str, has_arg: bool) -> Option<bool> {
    if !has_arg {
        return None;
    }
    match parse_int(value) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn karaoke_duration(value: &str, has_arg: bool) -> f64 {
    if has_arg { parse_double(value) } else { 100.0 }
}

fn parse_transform(
    body: &str,
    args: &[(usize, usize)],
    backslash_arg: bool,
    depth: usize,
) -> Option<Transform> {
    if !backslash_arg || args.is_empty() || depth >= MAX_TAG_DEPTH {
        return None;
    }
    let count = args.len() - 1;
    if count > 3 {
        return None;
    }
    let (start_ms, end_ms, accel) = match count {
        0 => (0, 0, 1.0),
        1 => (0, 0, parse_double(arg(body, args, 0))),
        2 => (
            truncate_i32(parse_double(arg(body, args, 0))),
            truncate_i32(parse_double(arg(body, args, 1))),
            1.0,
        ),
        _ => (
            parse_int(arg(body, args, 0)),
            parse_int(arg(body, args, 1)),
            parse_double(arg(body, args, 2)),
        ),
    };
    let (start, end) = args[count];
    let mut tags = Vec::new();
    parse_tags_at(&body[start..end], &mut tags, depth + 1);
    Some(Transform {
        start_ms,
        end_ms,
        accel,
        tags,
    })
}

fn parse_clip(body: &str, args: &[(usize, usize)]) -> Option<ClipShape> {
    match args.len() {
        4 => Some(ClipShape::Rectangle {
            x0: parse_int(arg(body, args, 0)),
            y0: parse_int(arg(body, args, 1)),
            x1: parse_int(arg(body, args, 2)),
            y1: parse_int(arg(body, args, 3)),
        }),
        1 => Some(ClipShape::Drawing {
            scale: 1,
            commands: arg(body, args, 0).to_string(),
        }),
        2 => Some(ClipShape::Drawing {
            scale: parse_int(arg(body, args, 0)).max(1) as u32,
            commands: arg(body, args, 1).to_string(),
        }),
        _ => None,
    }
}

fn parse_bevel(value: &str, has_arg: bool) -> u8 {
    if !has_arg {
        return 0;
    }
    truncate_i32(parse_double(value) + 0.5).clamp(0, 127) as u8
}

/// libass's `dtoi32`: out-of-range and NaN values become `i32::MIN`.
fn truncate_i32(value: f64) -> i32 {
    if !value.is_finite() || value <= f64::from(i32::MIN) || value >= f64::from(i32::MAX) + 1.0 {
        i32::MIN
    } else {
        value as i32
    }
}

pub(crate) fn parse_color(value: &str) -> Color {
    let digits = value.trim_start_matches(['&', 'H']);
    Color::from_ass(parse_int_radix(digits, 16) as u32)
}

fn parse_alpha(value: &str) -> u8 {
    let digits = value.trim_start_matches(['&', 'H']);
    parse_int_radix(digits, 16) as u8
}

pub(crate) fn parse_double(value: &str) -> f64 {
    let bytes = value.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if digits && i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut exponent = i + 1;
        if exponent < bytes.len() && (bytes[exponent] == b'+' || bytes[exponent] == b'-') {
            exponent += 1;
        }
        let digits_at = exponent;
        while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            exponent += 1;
        }
        if exponent > digits_at {
            i = exponent;
        }
    }
    if !digits {
        return 0.0;
    }
    value[start..i].parse::<f64>().unwrap_or(0.0)
}

fn parse_int(value: &str) -> i32 {
    parse_int_radix(value, 10)
}

pub(crate) fn parse_int_radix(value: &str, radix: u32) -> i32 {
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
    let mut magnitude = 0u64;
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
        magnitude = magnitude
            .saturating_mul(u64::from(radix))
            .saturating_add(u64::from(digit));
        i += 1;
    }
    if i == digits_at {
        return 0;
    }
    let signed = if negative {
        -(magnitude as i128)
    } else {
        magnitude as i128
    };
    signed.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::find_tag;

    const CANONICAL_TAG_NAMES: &[(&str, bool)] = &[
        ("xbord", false),
        ("ybord", false),
        ("xshad", false),
        ("yshad", false),
        ("fax", false),
        ("fay", false),
        ("iclip", true),
        ("blur", false),
        ("fscx", false),
        ("fscy", false),
        ("fsc", false),
        ("fsp", false),
        ("fs", false),
        ("bord", false),
        ("move", true),
        ("frx", false),
        ("fry", false),
        ("frz", false),
        ("fr", false),
        ("fn", false),
        ("alpha", false),
        ("an", false),
        ("a", false),
        ("pos", true),
        ("fade", true),
        ("fad", true),
        ("org", true),
        ("t", true),
        ("clip", true),
        ("c", false),
        ("1c", false),
        ("2c", false),
        ("3c", false),
        ("4c", false),
        ("1a", false),
        ("2a", false),
        ("3a", false),
        ("4a", false),
        ("r", false),
        ("be", false),
        ("b", false),
        ("i", false),
        ("kt", false),
        ("kf", false),
        ("K", false),
        ("ko", false),
        ("k", false),
        ("shad", false),
        ("s", false),
        ("u", false),
        ("pbo", false),
        ("p", false),
        ("q", false),
        ("fe", false),
    ];

    fn linear_find_tag(tail: &str) -> Option<(&'static str, bool)> {
        CANONICAL_TAG_NAMES
            .iter()
            .find(|&&(name, _)| tail.starts_with(name))
            .copied()
    }

    #[test]
    fn first_byte_tag_dispatch_matches_canonical_order() {
        let samples = [
            "",
            "unknown",
            "fad(10,20)",
            "fade(1,2,3,4,5,6,7)",
            "fax0.1",
            "fay-0.2",
            "fa",
            "fscx100",
            "fscy100",
            "fsc100",
            "fsp2",
            "fs20",
            "frx10",
            "fry10",
            "frz10",
            "fr10",
            "fnArial",
            "fe1",
            "blur2",
            "bord3",
            "be1",
            "b1",
            "b700",
            "clip(0,0,10,10)",
            "c&HFFFFFF&",
            "iclip(0,0,10,10)",
            "i1",
            "kt10",
            "kf20",
            "ko30",
            "k40",
            "K50",
            "pos(10,20)",
            "pbo5",
            "p1",
            "s1",
            "shad2",
            "xbord1",
            "xshad1",
            "ybord1",
            "yshad1",
            "alpha&H80&",
            "an8",
            "a2",
            "1c&H00&",
            "1a&H80&",
            "t(0,100,\\blur2)",
        ];
        for sample in samples {
            assert_eq!(find_tag(sample), linear_find_tag(sample), "sample={sample}");
        }
        for &(name, _) in CANONICAL_TAG_NAMES {
            assert_eq!(find_tag(name), linear_find_tag(name), "tag={name}");
        }
    }
}
