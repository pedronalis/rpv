//! Cue color cascade and timestamp state, kept separate from ASS control syntax.
use super::font::{Declaration as FontDeclaration, Font};
use super::size::Sizing;
use rpv_ass::{AlphaTarget, Color, ColorTarget, Span, Tag, Transform};
use rpv_webvtt::{Cue, CueNode};
#[path = "visibility.rs"]
pub(super) mod visibility;

#[derive(Default, Clone, PartialEq, Eq, Hash)]
struct Selector {
    tag: String,
    classes: Vec<String>,
    id: Option<String>,
    past: bool,
    future: bool,
    root: bool,
    root_pseudo: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpecifiedColor {
    Value(Color),
    Current,
}
impl SpecifiedColor {
    fn resolve(self, inherited: Color) -> Color {
        match self {
            Self::Value(value) => value,
            Self::Current => inherited,
        }
    }
}
struct Rule {
    selector: Selector,
    value: Declaration,
    priority: (bool, usize, usize, usize, usize),
}
#[derive(Clone, Copy)]
enum Declaration {
    Color(SpecifiedColor),
    Font(FontDeclaration),
    Visibility(Option<bool>),
}
impl Declaration {
    fn key(self) -> u8 {
        match self {
            Self::Color(_) => 0,
            Self::Font(value) => value.key(),
            Self::Visibility(_) => 4,
        }
    }
}
struct Node<'a> {
    tag: &'static str,
    classes: &'a [String],
    class_set: std::collections::HashSet<&'a str>,
    begin: usize,
    end: usize,
    parent: Option<usize>,
}
struct Text<'a> {
    value: &'a str,
    parent: Option<usize>,
    emphasis: [bool; 3],
    annotation: Option<usize>,
}
#[derive(Default)]
struct Tree<'a> {
    nodes: Vec<Node<'a>>,
    text: Vec<Text<'a>>,
    timestamps: Vec<(usize, u64)>,
    order: usize,
    base_chars: usize,
    ruby: Vec<Ruby>,
}
impl<'a> Tree<'a> {
    fn walk(
        &mut self,
        nodes: &'a [CueNode],
        parent: Option<usize>,
        emphasis: [bool; 3],
        cue: &Cue,
        roles: (Option<usize>, Option<usize>),
    ) {
        let (mut ruby_start, annotation) = roles;
        for node in nodes {
            self.order += 1;
            if let CueNode::Timestamp(time) = node {
                if *time > cue.start_ms
                    && *time < cue.end_ms
                    && self
                        .timestamps
                        .last()
                        .is_none_or(|(_, previous)| time > previous)
                {
                    self.timestamps.push((self.order, *time));
                }
                continue;
            }
            if let CueNode::Text(value) = node {
                self.text.push(Text {
                    value,
                    parent,
                    emphasis,
                    annotation,
                });
                if annotation.is_none() {
                    self.base_chars += value.chars().count();
                }
                continue;
            }
            let (tag, classes, children, property) = match node {
                CueNode::Class { classes, children } => {
                    ("c", classes.as_slice(), children.as_slice(), None)
                }
                CueNode::Italic { classes, children } => {
                    ("i", classes.as_slice(), children.as_slice(), Some(0))
                }
                CueNode::Bold { classes, children } => {
                    ("b", classes.as_slice(), children.as_slice(), Some(1))
                }
                CueNode::Underline { classes, children } => {
                    ("u", classes.as_slice(), children.as_slice(), Some(2))
                }
                CueNode::Ruby { classes, children } => {
                    ("ruby", classes.as_slice(), children.as_slice(), None)
                }
                CueNode::RubyText { classes, children } => {
                    ("rt", classes.as_slice(), children.as_slice(), None)
                }
                CueNode::Voice {
                    classes, children, ..
                } => ("v", classes.as_slice(), children.as_slice(), None),
                CueNode::Lang {
                    classes, children, ..
                } => ("lang", classes.as_slice(), children.as_slice(), None),
                CueNode::Text(_) | CueNode::Timestamp(_) => unreachable!(),
            };
            let index = self.nodes.len();
            self.nodes.push(Node {
                tag,
                classes,
                class_set: classes.iter().map(String::as_str).collect(),
                begin: self.order,
                end: self.order,
                parent,
            });
            let mut state = emphasis;
            if let Some(property) = property {
                state[property] = true;
            }
            let mut child_roles = (None, annotation);
            if tag == "ruby" && annotation.is_none() {
                child_roles.0 = Some(self.base_chars);
            } else if tag == "rt"
                && let Some(start) = ruby_start
            {
                let group = self.ruby.len();
                self.ruby.push(Ruby {
                    start,
                    end: self.base_chars,
                    spans: vec![],
                    sizing: Sizing::default(),
                    visibility: vec![],
                });
                ruby_start = Some(self.base_chars);
                child_roles.1 = Some(group);
            }
            self.walk(children, Some(index), state, cue, child_roles);
            self.order += 1;
            self.nodes[index].end = self.order;
        }
    }
    fn times(&self, node: &Node<'_>) -> (Option<u64>, Option<u64>) {
        let before = self
            .timestamps
            .partition_point(|(order, _)| *order < node.begin);
        let after = self
            .timestamps
            .partition_point(|(order, _)| *order <= node.end);
        (
            before.checked_sub(1).map(|i| self.timestamps[i].1),
            self.timestamps.get(after).map(|(_, t)| *t),
        )
    }
}
use super::palette::named;

// CSS Values 4 numbers require digits after a decimal point and in an exponent.
pub(super) fn css_number(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    let mut i = usize::from(bytes.first().is_some_and(|b| matches!(b, b'+' | b'-')));
    let first = i;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let fraction = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == fraction {
            return None;
        }
    } else if i == first {
        return None;
    }
    if bytes.get(i).is_some_and(|b| matches!(b, b'e' | b'E')) {
        i += 1;
        if bytes.get(i).is_some_and(|b| matches!(b, b'+' | b'-')) {
            i += 1;
        }
        let exponent = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exponent {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    // A valid huge decimal may become infinity here; channel/alpha clamp below
    // converts it to the permitted range. Bare NaN/inf never pass the grammar.
    value.parse().ok()
}
fn number(value: &str, percentage_scale: f64) -> Option<f64> {
    let value = value.trim();
    if let Some(digits) = value.strip_suffix('%') {
        // Divide first so exact half-byte percentages (50%, 90%) round upwards.
        Some(css_number(digits)? / 100.0 * percentage_scale)
    } else {
        css_number(value)
    }
}

fn rgb(value: &str) -> Option<Color> {
    let (name, body) = value.split_once('(')?;
    if !matches!(name, "rgb" | "rgba") {
        return None;
    }
    let body = body.strip_suffix(')')?;
    let (channels, alpha) = if body.contains(',') {
        if body.contains('/') {
            return None;
        }
        let parts: Vec<_> = body.split(',').take(5).map(str::trim).collect();
        if parts.len() != 3 && parts.len() != 4 {
            return None;
        }
        let percent = parts[0].ends_with('%');
        if parts[..3].iter().any(|c| c.ends_with('%') != percent) {
            return None;
        }
        ([parts[0], parts[1], parts[2]], parts.get(3).copied())
    } else {
        let (channels, alpha) = body
            .split_once('/')
            .map_or((body, None), |(c, a)| (c, Some(a.trim())));
        let mut parts = channels.split_ascii_whitespace();
        let channels = [parts.next()?, parts.next()?, parts.next()?];
        if parts.next().is_some() {
            return None;
        }
        (channels, alpha)
    };
    let byte = |s| number(s, 255.0).map(|n| n.clamp(0.0, 255.0).round() as u8);
    let alpha = if let Some(value) = alpha {
        number(value, 1.0)?.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Some(Color {
        red: byte(channels[0])?,
        green: byte(channels[1])?,
        blue: byte(channels[2])?,
        alpha: 255 - (alpha * 255.0).round() as u8,
    })
}
fn color(value: &str) -> Option<Color> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(digits) = value.strip_prefix('#') {
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let x = u32::from_str_radix(digits, 16).ok()?;
        let (rgb, opacity) = match digits.len() {
            3 => (
                (((x >> 8) * 17) << 16) | ((((x >> 4) & 15) * 17) << 8) | ((x & 15) * 17),
                255,
            ),
            4 => (
                ((((x >> 12) * 17) << 16) | ((((x >> 8) & 15) * 17) << 8) | (((x >> 4) & 15) * 17)),
                (x & 15) * 17,
            ),
            6 => (x, 255),
            8 => (x >> 8, x & 255),
            _ => return None,
        };
        return Some(Color {
            red: (rgb >> 16) as u8,
            green: (rgb >> 8) as u8,
            blue: rgb as u8,
            alpha: 255 - opacity as u8,
        });
    }
    named(&value).or_else(|| rgb(&value))
}
fn selector(source: &str) -> Option<Selector> {
    let source = source.trim();
    if source == "::cue" || source == "::cue(:root)" {
        return Some(Selector {
            root: true,
            root_pseudo: source == "::cue(:root)",
            ..Selector::default()
        });
    }
    let mut source = source.strip_prefix("::cue(")?.strip_suffix(')')?;
    if source.is_empty() {
        return None;
    }
    let mut result = Selector::default();
    let end = source.find(['.', '#', ':']).unwrap_or(source.len());
    result.tag = source[..end].to_owned();
    source = &source[end..];
    if !["", "*", "c", "i", "b", "u", "ruby", "rt", "v", "lang"].contains(&result.tag.as_str()) {
        return None;
    }
    while !source.is_empty() {
        let prefix = source.as_bytes()[0];
        source = &source[1..];
        let end = source.find(['.', '#', ':']).unwrap_or(source.len());
        let value = &source[..end];
        if value.is_empty()
            || !value
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        {
            return None;
        }
        match prefix {
            b'.' => result.classes.push(value.to_owned()),
            b'#' if result.id.is_none() => {
                result.root = true;
                result.id = Some(value.to_owned());
            }
            b':' if value == "past" => result.past = true,
            b':' if value == "future" => result.future = true,
            _ => return None,
        }
        source = &source[end..];
    }
    Some(result)
}
fn rules(blocks: &[String]) -> Vec<Rule> {
    let mut result = vec![];
    for block in blocks {
        // Ignore comments before reading declarations; malformed comments consume the tail.
        let mut clean = String::new();
        let mut tail = block.as_str();
        while let Some(start) = tail.find("/*") {
            clean.push_str(&tail[..start]);
            let Some(end) = tail[start + 2..].find("*/") else {
                tail = "";
                break;
            };
            tail = &tail[start + 2 + end + 2..];
        }
        clean.push_str(tail);
        let mut tail = clean.as_str();
        while let Some((selectors, rest)) = tail.split_once('{') {
            let Some((body, rest)) = rest.split_once('}') else {
                break;
            };
            tail = rest;
            let mut winners: [Option<(Declaration, bool)>; 5] = [None; 5];
            for declaration in body.split(';') {
                let Some((property, value)) = declaration.split_once(':') else {
                    continue;
                };
                let property = property.trim();
                let (value, important) = match value.rsplit_once('!') {
                    Some((value, suffix)) if suffix.trim().eq_ignore_ascii_case("important") => {
                        (value, true)
                    }
                    _ => (value, false),
                };
                let specified = if property.eq_ignore_ascii_case("color") {
                    if value.trim().eq_ignore_ascii_case("currentcolor") {
                        Some(Declaration::Color(SpecifiedColor::Current))
                    } else {
                        color(value).map(|c| Declaration::Color(SpecifiedColor::Value(c)))
                    }
                } else if property.eq_ignore_ascii_case("visibility") {
                    match value.trim().to_ascii_lowercase().as_str() {
                        "visible" | "initial" => Some(Declaration::Visibility(Some(true))),
                        "hidden" | "collapse" => Some(Declaration::Visibility(Some(false))),
                        "inherit" | "unset" => Some(Declaration::Visibility(None)),
                        _ => None,
                    }
                } else {
                    FontDeclaration::parse(property, value).map(Declaration::Font)
                };
                if let Some(value) = specified {
                    let winner = &mut winners[usize::from(value.key())];
                    if winner.is_none_or(|(_, old)| important || !old) {
                        *winner = Some((value, important));
                    }
                }
            }
            for source in selectors.split(',') {
                let Some(selector) = selector(source) else {
                    continue;
                };
                for (value, important) in winners.into_iter().flatten() {
                    // WebVTT §8.2.1 disallows font properties in temporal selectors.
                    if matches!(value, Declaration::Font(_)) && (selector.past || selector.future) {
                        continue;
                    }
                    if result.len() == 4096 {
                        result.sort_by_key(|r: &Rule| r.priority);
                        return result;
                    }
                    let priority = (
                        important,
                        usize::from(selector.id.is_some()),
                        selector.classes.len()
                            + usize::from(selector.past)
                            + usize::from(selector.future)
                            + usize::from(selector.root_pseudo),
                        usize::from(!selector.tag.is_empty() && selector.tag != "*"),
                        result.len(),
                    );
                    result.push(Rule {
                        selector: selector.clone(),
                        value,
                        priority,
                    });
                }
            }
        }
    }
    result.sort_by_key(|r| r.priority);
    result
}

/// A track's rules are compiled once, before decoding its first cue.
pub(crate) struct Sheet {
    rules: Vec<Rule>,
}
impl Sheet {
    pub(crate) fn new(blocks: &[String]) -> Self {
        let mut unique = std::collections::HashMap::new();
        for rule in rules(blocks) {
            unique.insert((rule.selector.clone(), rule.value.key()), rule);
        }
        let mut compiled: Vec<_> = unique.into_values().collect();
        compiled.sort_by_key(|r| r.priority);
        Self { rules: compiled }
    }
}
#[derive(Default)]
struct Work {
    checks: usize,
    exhausted: bool,
}
impl Work {
    fn step(&mut self) -> bool {
        if self.checks == 4_000_000 {
            self.exhausted = true;
            return false;
        }
        self.checks += 1;
        true
    }
}
type Timeline = std::sync::Arc<Vec<(u64, Color)>>;
fn at<T: Copy>(points: &[(u64, T)], time: u64) -> T {
    points[points
        .partition_point(|(t, _)| *t <= time)
        .saturating_sub(1)]
    .1
}
fn root_color(sheet: &Sheet, cue: &Cue) -> Color {
    sheet
        .rules
        .iter()
        .rev()
        .find(|r| {
            let s = &r.selector;
            matches!(r.value, Declaration::Color(_))
                && (s.root || s.tag == "*")
                && (s.tag.is_empty() || s.tag == "*")
                && s.classes.is_empty()
                && !s.past
                && !s.future
                && s.id
                    .as_ref()
                    .is_none_or(|id| cue.identifier.as_ref() == Some(id))
        })
        .map_or_else(
            || named("white").unwrap(),
            |r| match r.value {
                Declaration::Color(c) => c.resolve(named("white").unwrap()),
                _ => unreachable!(),
            },
        )
}
fn timeline(
    tree: &Tree<'_>,
    node: &Node<'_>,
    parent: &Timeline,
    sheet: &Sheet,
    cue: &Cue,
    work: &mut Work,
) -> Timeline {
    let fallback = node.classes.iter().rev().find_map(|c| {
        [
            "white", "lime", "cyan", "red", "yellow", "magenta", "blue", "black",
        ]
        .contains(&c.as_str())
        .then(|| named(c).unwrap())
    });
    let mut matching = vec![];
    for rule in sheet.rules.iter().rev() {
        if !work.step() {
            break;
        }
        let s = &rule.selector;
        if matches!(rule.value, Declaration::Color(_))
            && !s.root
            && (s.tag.is_empty() || s.tag == "*" || s.tag == node.tag)
            && s.classes
                .iter()
                .all(|c| work.step() && node.class_set.contains(c.as_str()))
        {
            matching.push(rule);
        }
    }
    if matching.is_empty() && fallback.is_none() {
        return parent.clone();
    }
    let (before, after) = tree.times(node);
    let mut boundaries = std::collections::BTreeSet::from([cue.start_ms]);
    if matching.iter().any(|r| r.selector.future)
        && let Some(t) = before
    {
        boundaries.insert(t);
    }
    if matching.iter().any(|r| r.selector.past)
        && let Some(t) = after
    {
        boundaries.insert(t.saturating_add(1));
    }
    let mut own = vec![];
    for time in boundaries
        .into_iter()
        .filter(|t| *t >= cue.start_ms && *t < cue.end_ms)
    {
        let value = matching
            .iter()
            .find(|r| {
                let s = &r.selector;
                (!s.past || after.is_some_and(|t| t < time))
                    && (!s.future || before.is_some_and(|t| t > time))
            })
            .map(|r| match r.value {
                Declaration::Color(c) => c,
                _ => unreachable!(),
            })
            .or(fallback.map(SpecifiedColor::Value))
            // A winning currentcolor declaration inherits; it must suppress
            // earlier author colors and the UA class color, not be ignored.
            .and_then(|value| match value {
                SpecifiedColor::Value(color) => Some(color),
                SpecifiedColor::Current => None,
            });
        own.push((time, value));
    }
    if own.iter().all(|(_, v)| *v == own[0].1) {
        return own[0].1.map_or_else(
            || parent.clone(),
            |color| std::sync::Arc::new(vec![(cue.start_ms, color)]),
        );
    }
    let boundaries: std::collections::BTreeSet<_> = parent
        .iter()
        .map(|(t, _)| *t)
        .chain(own.iter().map(|(t, _)| *t))
        .collect();
    let mut result = vec![];
    for time in boundaries {
        let value = at(&own, time).unwrap_or_else(|| at(parent, time));
        if result.last().is_none_or(|(_, old)| *old != value) {
            result.push((time, value));
        }
    }
    std::sync::Arc::new(result)
}
fn font(sheet: &Sheet, cue: &Cue, node: Option<&Node<'_>>, parent: Font, work: &mut Work) -> Font {
    let mut result = parent.element(node.map_or("", |node| node.tag));
    let mut seen = [false; 4];
    for rule in sheet.rules.iter().rev() {
        if !work.step() {
            break;
        }
        let Declaration::Font(value) = rule.value else {
            continue;
        };
        let key = usize::from(value.key());
        if seen[key] {
            continue;
        }
        let s = &rule.selector;
        let matches = if let Some(node) = node {
            !s.root
                && (s.tag.is_empty() || s.tag == "*" || s.tag == node.tag)
                && s.classes
                    .iter()
                    .all(|c| work.step() && node.class_set.contains(c.as_str()))
        } else {
            (s.root || s.tag == "*")
                && (s.tag.is_empty() || s.tag == "*")
                && s.classes.is_empty()
                && s.id
                    .as_ref()
                    .is_none_or(|id| cue.identifier.as_ref() == Some(id))
        };
        if matches {
            result.apply(value, parent);
            seen[key] = true;
            if seen[1] && seen[2] && seen[3] {
                break;
            }
        }
    }
    result
}
fn tags(color: Color) -> Vec<Tag> {
    vec![
        Tag::Color {
            target: ColorTarget::Primary,
            color: Some(color),
        },
        Tag::Alpha {
            target: AlphaTarget::Primary,
            alpha: Some(color.alpha),
        },
    ]
}
#[derive(Clone, Debug)]
pub(crate) struct Ruby {
    pub start: usize,
    pub end: usize,
    pub spans: Vec<Span>,
    pub sizing: Sizing,
    pub visibility: Vec<visibility::PaintSpan>,
}
#[derive(Default)]
pub(super) struct Parts {
    pub all: Vec<Span>,
    pub base: Vec<Span>,
    pub ruby: Vec<Ruby>,
    pub sizing: Sizing,
    pub base_sizing: Sizing,
    pub visibility: Vec<visibility::PaintSpan>,
    pub base_visibility: Vec<visibility::PaintSpan>,
}
pub(super) fn parts(cue: &Cue, sheet: &Sheet) -> Parts {
    let mut result = Parts::default();
    if cue.end_ms <= cue.start_ms {
        return result;
    }
    let mut tree = Tree::default();
    tree.walk(&cue.text, None, [false; 3], cue, (None, None));
    let root = std::sync::Arc::new(vec![(cue.start_ms, root_color(sheet, cue))]);
    let root_visibility = visibility::root(sheet, cue);
    let mut timelines: Vec<Timeline> = vec![];
    let mut visible = vec![];
    let mut work = Work::default();
    let root_font = font(sheet, cue, None, Font::default(), &mut work);
    let mut fonts: Vec<Font> = vec![];
    let mut all_chars = 0;
    let mut base_chars = 0;
    let mut annotation_chars = vec![0; tree.ruby.len()];
    for node in &tree.nodes {
        let parent = node.parent.map_or(&root, |i| &timelines[i]);
        timelines.push(timeline(&tree, node, parent, sheet, cue, &mut work));
        let inherited = node.parent.map_or(&root_visibility, |i| &visible[i]);
        visible.push(visibility::timeline(
            &tree, node, inherited, sheet, cue, &mut work,
        ));
        let parent_font = node.parent.map_or(root_font, |i| fonts[i]);
        fonts.push(font(sheet, cue, Some(node), parent_font, &mut work));
    }
    if work.exhausted {
        eprintln!("rpv: WebVTT style work budget exhausted; retaining inherited styles");
    }
    for text in &tree.text {
        let colors = text.parent.map_or(&root, |i| &timelines[i]);
        let visibility = text.parent.map_or(&root_visibility, |i| &visible[i]);
        let font = text.parent.map_or(root_font, |i| fonts[i]);
        let mut controls = font.tags();
        controls.push(Tag::Alpha {
            target: AlphaTarget::All,
            alpha: None,
        });
        controls.push(Tag::Underline(Some(text.emphasis[2])));
        controls.extend(tags(colors[0].1));
        for &(time, color) in colors
            .iter()
            .skip(1)
            .filter(|_| font.size.script_pixels([1920, 1080]) != 0.0)
        {
            let offset = time.saturating_sub(cue.start_ms).min(i32::MAX as u64) as i32;
            controls.push(Tag::Transform(Transform {
                start_ms: offset,
                end_ms: offset,
                accel: 1.0,
                tags: tags(color),
            }));
        }
        if font.size.script_pixels([1920, 1080]) == 0.0 {
            controls.push(Tag::Alpha {
                target: AlphaTarget::All,
                alpha: Some(255),
            });
        }
        let mut out = vec![Span::Tags(controls)];
        for (i, line) in text.value.split('\n').enumerate() {
            if i > 0 {
                out.push(Span::Break(rpv_ass::LineBreak::Hard));
            }
            if !line.is_empty() {
                out.push(Span::Text(line.to_owned()));
            }
        }
        result.sizing.0.push((result.all.len(), font.size));
        let count = text.value.chars().count();
        let paint = |start| visibility::PaintSpan {
            start,
            end: start + count,
            values: visibility.clone(),
        };
        let needs_visibility = visibility.iter().any(|(_, visible)| !visible);
        if needs_visibility {
            result.visibility.push(paint(all_chars));
        }
        all_chars += count;
        result.all.extend(out.iter().cloned());
        if let Some(group) = text.annotation {
            let offset = tree.ruby[group].spans.len();
            tree.ruby[group].sizing.0.push((offset, font.size));
            tree.ruby[group].spans.extend(out);
            if needs_visibility {
                tree.ruby[group]
                    .visibility
                    .push(paint(annotation_chars[group]));
            }
            annotation_chars[group] += count;
        } else {
            result.base_sizing.0.push((result.base.len(), font.size));
            result.base.extend(out);
            if needs_visibility {
                result.base_visibility.push(paint(base_chars));
            }
            base_chars += count;
        }
    }
    result.ruby = tree.ruby;
    result
}
