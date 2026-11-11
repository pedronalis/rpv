//! Controls and pause screens (mockups 1 and 2) as a draw list and the clickable areas.
//!
//! Every measure is the mockup's CSS on its 2560 x 1440 page, scaled by the screen height:
//! a 1080 or 2160 screen is the same picture at 0.75 or 1.5 times. Corners stay anchored to
//! their edges, so a wider screen only spreads them apart.

use super::data::{Panel, UiData, UiState, time_text};
use super::draw::{GradientDir, Rect, Shape, TextStyle, black, reversed, rgba, white};
use super::icons;

/// Text colors of style.css: `--dim`, `--soft`.
const DIM: f32 = 0.84;
const SOFT: f32 = 0.72;

/// Distance of the corner blocks from the screen edges (`--edge`).
const EDGE: f32 = 96.0;
/// Baselines on the 1440 page, measured from Chrome's rendering of the mockups.
const SERIES_BASELINE: f32 = 92.0;
const TITLE_BASELINE: f32 = 135.0;
const TIME_BASELINE: f32 = 1374.0;
const CONTROLS_CENTER: f32 = 1350.0;
const LABEL_BASELINE: f32 = 1356.0;
/// Height of the clickable band along the bottom edge (`.prog::before`).
const SEEK_BAND: f32 = 48.0;

#[derive(Clone, Debug, PartialEq)]
pub enum DrawItem {
    Shape(Shape),
    Text {
        style: TextStyle,
        text: String,
        x: f32,
        baseline: i32,
        tracking: f32,
    },
    Icon {
        path: &'static str,
        x: i32,
        y: i32,
        size: u32,
        stroke: f32,
        color: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// The progress line: seek to the clicked fraction of the width.
    Seek,
    Prev,
    PlayPause,
    Next,
    Mute,
    /// The volume slider: set the volume to the clicked fraction.
    Volume,
    Tracks,
    Info,
    Settings,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HitRect {
    pub rect: Rect,
    pub action: Action,
}

impl HitRect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let r = self.rect;
        x >= r.x as f32
            && y >= r.y as f32
            && x < (r.x + r.w as i32) as f32
            && y < (r.y + r.h as i32) as f32
    }
    /// Where `x` falls across the rectangle, from 0 at its left edge to 1 at its right.
    pub fn fraction(&self, x: f32) -> f64 {
        f64::from((x - self.rect.x as f32) / self.rect.w.max(1) as f32).clamp(0.0, 1.0)
    }
}

/// The topmost area under `(x, y)`.
pub fn hit(hits: &[HitRect], x: f32, y: f32) -> Option<HitRect> {
    hits.iter().rev().find(|h| h.contains(x, y)).copied()
}

/// Whether the cursor at `(x, y)` is over the progress line of a `screen` (it thickens and
/// shows the time under the cursor).
pub fn over_progress(screen: (u32, u32), at: (f32, f32)) -> bool {
    let scale = screen.1 as f32 / 1440.0;
    at.1 >= screen.1 as f32 - SEEK_BAND * scale
        && at.1 < screen.1 as f32
        && at.0 >= 0.0
        && at.0 < screen.0 as f32
}

/// Measures text: the advance of `text` set in `style` with `tracking`, in pixels.
pub type Measure<'a> = dyn FnMut(&TextStyle, &str, f32) -> f32 + 'a;

struct Page {
    scale: f32,
    width: f32,
    height: f32,
    items: Vec<DrawItem>,
    hits: Vec<HitRect>,
}

impl Page {
    fn v(&self, design: f32) -> f32 {
        design * self.scale
    }
    /// A rectangle from screen-pixel edges, rounded so neighbors share their edges.
    fn rect(&self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        let (l, t) = (left.round() as i32, top.round() as i32);
        let (r, b) = (right.round() as i32, bottom.round() as i32);
        Rect {
            x: l,
            y: t,
            w: (r - l).max(0) as u32,
            h: (b - t).max(0) as u32,
        }
    }
    fn shape(&mut self, shape: Shape) {
        if shape.rect.w > 0 && shape.rect.h > 0 {
            self.items.push(DrawItem::Shape(shape));
        }
    }
    fn fill(&mut self, left: f32, top: f32, right: f32, bottom: f32, color: u32) {
        let rect = self.rect(left, top, right, bottom);
        self.shape(Shape::solid(rect, 0.0, color));
    }
    fn style(&self, size: f32, weight: f32, color: u32) -> TextStyle {
        TextStyle::new(self.v(size), weight, color)
    }
    fn text(&mut self, style: TextStyle, text: &str, x: f32, baseline: f32, tracking: f32) {
        self.items.push(DrawItem::Text {
            style,
            text: text.to_owned(),
            x,
            baseline: baseline.round() as i32,
            tracking,
        });
    }
    /// An icon drawn in a `size` design-pixel square with its left edge at `x` and centered on
    /// `center`. `stroke` is in the icon's 48-unit box, like the SVG `stroke-width`.
    fn icon(&mut self, path: &'static str, x: f32, center: f32, size: f32, stroke: f32) -> Rect {
        let side = self.v(size).round() as u32;
        let rect = Rect {
            x: x.round() as i32,
            y: (center - side as f32 / 2.0).round() as i32,
            w: side,
            h: side,
        };
        self.items.push(DrawItem::Icon {
            path,
            x: rect.x,
            y: rect.y,
            size: side,
            stroke: stroke * side as f32 / 48.0,
            color: white(1.0),
        });
        rect
    }
    fn hit(&mut self, rect: Rect, pad: f32, action: Action) {
        let pad = self.v(pad).round() as i32;
        self.hits.push(HitRect {
            rect: Rect {
                x: rect.x - pad,
                y: rect.y - pad,
                w: rect.w + 2 * pad as u32,
                h: rect.h + 2 * pad as u32,
            },
            action,
        });
    }
    /// A CSS linear gradient under a linear-gradient mask, as in [`super::draw::vignette`].
    fn vignette(&mut self, rect: Rect, along: &[(f32, f32)], across: &[(f32, f32)]) {
        let (length, breadth) = (rect.h, rect.w);
        let at = |stops: &[(f32, f32)], i: usize, extent: u32| {
            (stops[i].0.clamp(0.0, 1.0) * extent as f32).round() as i32
        };
        let byte = |alpha: f32| (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        for i in 0..along.len().saturating_sub(1) {
            let (a0, a1) = (at(along, i, length), at(along, i + 1, length));
            for j in 0..across.len().saturating_sub(1) {
                let (b0, b1) = (at(across, j, breadth), at(across, j + 1, breadth));
                if a1 <= a0 || b1 <= b0 {
                    continue;
                }
                self.shape(Shape {
                    rect: Rect {
                        x: rect.x + b0,
                        y: rect.y + a0,
                        w: (b1 - b0) as u32,
                        h: (a1 - a0) as u32,
                    },
                    radius: 0.0,
                    color_a: black(along[i].1),
                    color_b: black(along[i + 1].1),
                    gradient_dir: GradientDir::Vertical,
                    mask: [byte(across[j].1), byte(across[j + 1].1)],
                });
            }
        }
    }
}

/// The interface over a `screen` of `(width, height)` pixels: what to draw, in painting
/// order, and the areas a click acts on. `measure` gives text advances.
pub fn layout(
    state: &UiState,
    data: &UiData,
    screen: (u32, u32),
    measure: &mut Measure,
) -> (Vec<DrawItem>, Vec<HitRect>) {
    let mut p = Page {
        scale: screen.1 as f32 / 1440.0,
        width: screen.0 as f32,
        height: screen.1 as f32,
        items: Vec::new(),
        hits: Vec::new(),
    };
    let (w, h) = (p.width, p.height);
    if data.paused {
        // `.dim`: the paused picture steps back.
        p.fill(0.0, 0.0, w, h, rgba(6, 6, 9, 0.18));
    }
    corners(&mut p);
    episode(&mut p, data, measure);
    controls(&mut p, state, data, measure);
    time(&mut p, data, measure);
    progress(&mut p, state, data, screen, measure);
    (p.items, p.hits)
}

/// `.vig.floor`, `.vig.tl`, `.vig.bl`, `.vig.br`.
fn corners(p: &mut Page) {
    let (w, h) = (p.width, p.height);
    let floor = p.rect(0.0, h - p.v(140.0), w, h);
    p.shape(Shape {
        rect: floor,
        radius: 0.0,
        color_a: black(0.0),
        color_b: black(0.52),
        gradient_dir: GradientDir::Vertical,
        mask: [255, 255],
    });
    let tl = p.rect(0.0, 0.0, p.v(1200.0), p.v(420.0));
    p.vignette(
        tl,
        &[(0.0, 0.72), (0.45, 0.38), (1.0, 0.0)],
        &[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)],
    );
    let bl = p.rect(0.0, h - p.v(400.0), p.v(1900.0), h);
    p.vignette(
        bl,
        &reversed(&[(0.0, 0.76), (0.45, 0.40), (1.0, 0.0)]),
        &[(0.0, 1.0), (0.5, 0.8), (1.0, 0.0)],
    );
    let br = p.rect(w - p.v(1100.0), h - p.v(400.0), w, h);
    p.vignette(
        br,
        &reversed(&[(0.0, 0.74), (0.45, 0.40), (1.0, 0.0)]),
        &reversed(&[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)]),
    );
}

/// `.ep`: number, "de N", series in italic over the title, on one baseline.
fn episode(p: &mut Page, data: &UiData, measure: &mut Measure) {
    let mut x = p.v(EDGE);
    let baseline = p.v(TITLE_BASELINE);
    let e = &data.episode;
    if let Some(number) = e.numero {
        let style = p.style(96.0, 360.0, white(1.0)).opsz(72.0);
        let tracking = p.v(-0.02 * 96.0);
        let text = number.to_string();
        let advance = measure(&style, &text, tracking);
        p.text(style, &text, x, baseline, tracking);
        x += advance;
        if let Some(total) = data.total {
            // 22 px gap less the -10 px margin of `.of`.
            x += p.v(12.0);
            let style = p.style(26.0, 400.0, white(SOFT));
            let text = format!("de {total}");
            let advance = measure(&style, &text, 0.0);
            p.text(style, &text, x, baseline, 0.0);
            x += advance;
        }
        // 22 px gap plus the 14 px margin of `.stack`.
        x += p.v(36.0);
    }
    let (series, title) = match (&e.serie, &e.titulo) {
        (Some(series), Some(title)) if e.numero.is_some() => (Some(series), title),
        (Some(series), None) => (None, series),
        (_, Some(title)) => (None, title),
        (None, None) => return,
    };
    if let Some(series) = series {
        let style = p.style(26.0, 500.0, white(1.0)).italic();
        p.text(style, series, x, p.v(SERIES_BASELINE), 0.0);
    }
    let style = p.style(44.0, 400.0, white(1.0)).opsz(72.0);
    let room = p.width / 2.0 - x;
    let title = fit(title, &style, room, measure);
    p.text(style, &title, x, baseline, 0.0);
}

/// `text`, cut with an ellipsis to fit `room` pixels.
fn fit(text: &str, style: &TextStyle, room: f32, measure: &mut Measure) -> String {
    if measure(style, text, 0.0) <= room {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cut: String = chars.iter().collect::<String>().trim_end().to_owned() + "…";
        if measure(style, &cut, 0.0) <= room {
            return cut;
        }
    }
    "…".to_owned()
}

/// `.ctl`: previous, play or pause, next; volume; tracks; info, settings, full screen.
fn controls(p: &mut Page, state: &UiState, data: &UiData, measure: &mut Measure) {
    let center = p.v(CONTROLS_CENTER);
    let gap = p.v(34.0);
    let inner = p.v(16.0);
    let label = p.style(26.0, 400.0, white(SOFT));
    let label_baseline = p.v(LABEL_BASELINE);
    let mut x = p.v(EDGE - 6.0);
    let mut underline = None;

    let prev = p.icon(icons::PREV, x, center, 44.0, 3.2);
    p.hit(prev, 12.0, Action::Prev);
    x += prev.w as f32 + gap;
    let pp = p.icon(
        if data.paused {
            icons::PLAY
        } else {
            icons::PAUSE
        },
        x,
        center,
        60.0,
        3.0,
    );
    p.hit(pp, 8.0, Action::PlayPause);
    x += pp.w as f32 + gap;
    let next = p.icon(icons::NEXT, x, center, 44.0, 3.2);
    p.hit(next, 12.0, Action::Next);
    x += next.w as f32 + gap + p.v(26.0) + gap;

    // Volume: icon, 130 x 4 slider, number.
    let volume = p.icon(
        if data.muted {
            icons::VOL_MUTED
        } else {
            icons::VOL
        },
        x,
        center,
        44.0,
        3.2,
    );
    p.hit(volume, 12.0, Action::Mute);
    x += volume.w as f32 + inner;
    let (left, right) = (x, x + p.v(130.0));
    let (top, bottom) = (center - p.v(2.0), center + p.v(2.0));
    p.fill(left, top, right, bottom, white(0.30));
    let level = if data.muted {
        0.0
    } else {
        f32::from(data.volume.min(100)) / 100.0
    };
    p.fill(left, top, left + (right - left) * level, bottom, white(1.0));
    let slider = p.rect(left, center - p.v(22.0), right, center + p.v(22.0));
    p.hits.push(HitRect {
        rect: slider,
        action: Action::Volume,
    });
    x = right + inner;
    let text = data.volume.to_string();
    p.text(label, &text, x, label_baseline, 0.0);
    x += measure(&label, &text, 0.0) + gap + p.v(26.0) + gap;

    // Active tracks: icon and "Português · Português".
    let tracks = p.icon(icons::TRACKS, x, center, 44.0, 3.2);
    if state.panel == Panel::Tracks {
        underline = Some(tracks);
    }
    x += tracks.w as f32 + inner;
    let advance = measure(&label, &data.tracks, 0.0);
    p.text(label, &data.tracks, x, label_baseline, 0.0);
    let group = p.rect(
        tracks.x as f32,
        tracks.y as f32,
        x + advance,
        (tracks.y + tracks.h as i32) as f32,
    );
    p.hit(group, 12.0, Action::Tracks);
    x += advance + gap;

    for (path, action, panel) in [
        (icons::INFO, Action::Info, Panel::Info),
        (icons::GEAR, Action::Settings, Panel::Settings),
        (
            if data.fullscreen {
                icons::EXITFS
            } else {
                icons::ENTERFS
            },
            Action::Fullscreen,
            Panel::None,
        ),
    ] {
        let rect = p.icon(path, x, center, 44.0, 3.2);
        p.hit(rect, 12.0, action);
        if panel != Panel::None && state.panel == panel {
            underline = Some(rect);
        }
        x += rect.w as f32 + gap;
    }

    // `.on::after`: a 28 x 3 line 14 px under the icon of the open panel.
    if let Some(icon) = underline {
        let left = icon.x as f32 + p.v(8.0);
        let bottom = (icon.y + icon.h as i32) as f32 + p.v(14.0);
        p.fill(
            left,
            bottom - p.v(3.0),
            left + p.v(28.0),
            bottom,
            white(1.0),
        );
    }
}

/// `.time`: clock and end time, elapsed, duration; right-aligned on one baseline.
fn time(p: &mut Page, data: &UiData, measure: &mut Measure) {
    let baseline = p.v(TIME_BASELINE);
    let clock_style = p.style(26.0, 400.0, white(SOFT));
    let elapsed_style = p.style(76.0, 380.0, white(1.0)).opsz(72.0);
    let duration_style = p.style(34.0, 450.0, white(DIM));
    let clock = match data.ends_at() {
        Some(end) => format!("{} · termina {}", data.clock.text(), end.text()),
        None => data.clock.text(),
    };
    let elapsed = time_text(data.position, data.duration);
    let duration = data
        .duration
        .map(|d| format!("/ {}", time_text(d, Some(d))));
    let mut x = p.width - p.v(EDGE);
    if let Some(duration) = duration {
        x -= measure(&duration_style, &duration, 0.0);
        p.text(duration_style, &duration, x, baseline, 0.0);
        x -= p.v(16.0);
    }
    x -= measure(&elapsed_style, &elapsed, 0.0);
    p.text(elapsed_style, &elapsed, x, baseline, 0.0);
    // 16 px gap plus the 22 px margin of `.clock`.
    x -= p.v(38.0) + measure(&clock_style, &clock, 0.0);
    p.text(clock_style, &clock, x, baseline, 0.0);
}

/// `.prog`: the line along the bottom edge with chapter cuts and the position dot; under the
/// cursor it thickens and `.hov` names the time and chapter there.
fn progress(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    screen: (u32, u32),
    measure: &mut Measure,
) {
    let (w, h) = (p.width, p.height);
    p.hits.push(HitRect {
        rect: p.rect(0.0, h - p.v(SEEK_BAND), w, h),
        action: Action::Seek,
    });
    let hover = state.hover.filter(|&at| over_progress(screen, at));
    let thick = p.v(if hover.is_some() { 16.0 } else { 10.0 });
    let top = h - thick;
    let duration = data.duration.filter(|d| *d > 0.0);
    let at = |seconds: f64| duration.map_or(0.0, |d| (seconds / d).clamp(0.0, 1.0) as f32 * w);
    let played = at(data.position);
    p.fill(0.0, top, w, h, black(0.45));
    p.fill(0.0, top, w, h, white(0.34));
    p.fill(0.0, top, played, h, white(1.0));
    if let Some((x, _)) = hover {
        p.fill(played, top, x.max(played), h, white(0.62));
    }
    if duration.is_some() {
        for chapter in &data.chapters {
            if chapter.start > 0.0 {
                let x = at(chapter.start) - p.v(2.0);
                p.fill(x, top, x + p.v(5.0), h, black(0.9));
            }
        }
    }
    let dot = p.v(if hover.is_some() { 30.0 } else { 22.0 });
    let rect = p.rect(played - dot / 2.0, h - dot, played + dot / 2.0, h);
    p.shape(Shape::solid(rect, rect.h as f32 / 2.0, white(1.0)));

    let (Some((x, _)), Some(duration)) = (hover, duration) else {
        return;
    };
    let seconds = f64::from(x / w) * duration;
    let time_style = p.style(32.0, 450.0, white(1.0));
    let chapter_style = p.style(32.0, 400.0, white(DIM)).italic();
    let time = time_text(seconds, Some(duration));
    let chapter = data.chapter_at(seconds).map(|c| format!("· {}", c.name));
    let time = if chapter.is_some() {
        format!("{time} ")
    } else {
        time
    };
    let time_width = measure(&time_style, &time, 0.0);
    let chapter_width = chapter
        .as_ref()
        .map_or(0.0, |c| measure(&chapter_style, c, 0.0));
    // `.hov i`: a 3 x 20 tick 16 px over the bottom edge, then the label 12 px above it.
    let tick_bottom = h - p.v(16.0);
    let tick_top = tick_bottom - p.v(20.0);
    // Centered on the cursor, snapped left as Chrome snaps the mockup's half pixels.
    let tick_left = (x - p.v(1.5)).floor();
    p.fill(
        tick_left,
        tick_top,
        tick_left + p.v(3.0),
        tick_bottom,
        white(1.0),
    );
    let box_width = p.v(32.0) + time_width + chapter_width;
    let box_bottom = tick_top - p.v(12.0);
    let box_top = box_bottom - p.v(54.0);
    let left = (x - box_width / 2.0)
        .floor()
        .clamp(0.0, (w - box_width).max(0.0));
    let rect = p.rect(left, box_top, left + box_width, box_bottom);
    p.shape(Shape::solid(rect, p.v(6.0), black(0.74)));
    let baseline = box_top + p.v(34.0);
    let text_x = left + p.v(16.0);
    p.text(time_style, &time, text_x, baseline, 0.0);
    if let Some(chapter) = chapter {
        p.text(chapter_style, &chapter, text_x + time_width, baseline, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::super::data::{Chapter, ClockTime};
    use super::super::episode::Episode;
    use super::*;

    /// Every character 0.5 em wide: hit-testing does not depend on the font.
    fn fixed(style: &TextStyle, text: &str, tracking: f32) -> f32 {
        text.chars().count() as f32 * (style.size * 0.5 + tracking)
    }

    fn data() -> UiData {
        UiData {
            episode: Episode {
                serie: Some("Bokurano".into()),
                numero: Some(18),
                titulo: Some("Realidade".into()),
            },
            total: Some(24),
            position: 655.0,
            duration: Some(1397.0),
            chapters: vec![
                Chapter {
                    start: 0.0,
                    name: "Abertura".into(),
                },
                Chapter {
                    start: 90.0,
                    name: "Episódio".into(),
                },
                Chapter {
                    start: 1307.0,
                    name: "Encerramento".into(),
                },
            ],
            tracks: "Português · Português".into(),
            volume: 65,
            muted: false,
            paused: false,
            clock: ClockTime {
                hour: 11,
                minute: 32,
            },
            fullscreen: true,
        }
    }

    fn center(hits: &[HitRect], action: Action) -> (f32, f32) {
        let r = hits.iter().find(|h| h.action == action).unwrap().rect;
        (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
    }

    #[test]
    fn every_button_and_the_line_answer_at_their_place_and_nothing_elsewhere() {
        let (_, hits) = layout(&UiState::default(), &data(), (2560, 1440), &mut fixed);
        // The control row, left to right, centered on y = 1350.
        let order = [
            Action::Prev,
            Action::PlayPause,
            Action::Next,
            Action::Mute,
            Action::Volume,
            Action::Tracks,
            Action::Info,
            Action::Settings,
            Action::Fullscreen,
        ];
        let mut last = 0.0;
        for action in order {
            let (x, y) = center(&hits, action);
            assert!(x > last, "{action:?} at {x}");
            assert!((y - 1350.0).abs() <= 1.0, "{action:?} at y {y}");
            assert_eq!(hit(&hits, x, y).map(|h| h.action), Some(action));
            last = x;
        }
        // The progress line covers the bottom 48 px across the whole width, and the fraction
        // under the cursor is the seek target.
        let seek = hit(&hits, 1280.0, 1439.0).unwrap();
        assert_eq!(seek.action, Action::Seek);
        assert!((seek.fraction(1280.0) - 0.5).abs() < 1e-6);
        assert_eq!(
            hit(&hits, 0.0, 1393.0).map(|h| h.action),
            Some(Action::Seek)
        );
        assert_eq!(
            hit(&hits, 2559.0, 1392.0).map(|h| h.action),
            Some(Action::Seek)
        );
        assert_eq!(hit(&hits, 2000.0, 1391.0), None);
        // Away from every control.
        for (x, y) in [
            (1280.0, 720.0),
            (50.0, 50.0),
            (2500.0, 1300.0),
            (1800.0, 1350.0),
        ] {
            assert_eq!(hit(&hits, x, y), None, "({x}, {y})");
        }
        // Slider: left end mutes nothing but sets zero, right end sets full.
        let slider = hits.iter().find(|h| h.action == Action::Volume).unwrap();
        assert_eq!(slider.fraction(slider.rect.x as f32), 0.0);
        assert_eq!(
            slider.fraction((slider.rect.x + slider.rect.w as i32) as f32),
            1.0
        );
    }

    #[test]
    fn the_layout_scales_with_the_screen_height() {
        let big = layout(&UiState::default(), &data(), (2560, 1440), &mut fixed).1;
        for (width, height) in [(1920, 1080), (3840, 2160)] {
            let scale = height as f32 / 1440.0;
            let small = layout(&UiState::default(), &data(), (width, height), &mut fixed).1;
            for action in [
                Action::Prev,
                Action::PlayPause,
                Action::Tracks,
                Action::Info,
            ] {
                let (bx, by) = center(&big, action);
                let (sx, sy) = center(&small, action);
                assert!(
                    (sx - bx * scale).abs() <= 2.0,
                    "{action:?}: {sx} vs {}",
                    bx * scale
                );
                assert!(
                    (sy - by * scale).abs() <= 2.0,
                    "{action:?}: {sy} vs {}",
                    by * scale
                );
            }
            // Right-anchored text stays 96 px (scaled) from the right edge.
            let (items, _) = layout(&UiState::default(), &data(), (width, height), &mut fixed);
            let duration = items
                .iter()
                .find_map(|i| match i {
                    DrawItem::Text { text, x, style, .. } if text == "/ 23:17" => {
                        Some(x + fixed(style, text, 0.0))
                    }
                    _ => None,
                })
                .unwrap();
            assert!((duration - (width as f32 - 96.0 * scale)).abs() < 0.5);
        }
    }

    #[test]
    fn hovering_the_line_thickens_it_and_names_time_and_chapter() {
        let texts = |state: &UiState| -> Vec<String> {
            layout(state, &data(), (2560, 1440), &mut fixed)
                .0
                .into_iter()
                .filter_map(|i| match i {
                    DrawItem::Text { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        };
        let mut state = UiState::default();
        let plain = texts(&state);
        assert!(plain.contains(&"10:55".to_owned()));
        assert!(plain.contains(&"11:32 · termina 11:44".to_owned()));
        assert!(plain.contains(&"de 24".to_owned()));
        assert!(!plain.iter().any(|t| t.starts_with("14:02")));
        state.hover = Some((1543.0, 1430.0));
        let hovered = texts(&state);
        assert!(hovered.contains(&"14:02 ".to_owned()), "{hovered:?}");
        assert!(hovered.contains(&"· Episódio".to_owned()));
        // Above the band, no label.
        state.hover = Some((1543.0, 1300.0));
        assert_eq!(texts(&state), plain);
    }

    #[test]
    fn pause_shows_the_play_icon_and_dims_the_picture() {
        let mut paused = data();
        paused.paused = true;
        let (items, _) = layout(&UiState::default(), &paused, (2560, 1440), &mut fixed);
        assert!(matches!(&items[0], DrawItem::Shape(s) if s.rect.w == 2560 && s.rect.h == 1440));
        assert!(
            items
                .iter()
                .any(|i| matches!(i, DrawItem::Icon { path, .. } if *path == icons::PLAY))
        );
        let (items, _) = layout(&UiState::default(), &data(), (2560, 1440), &mut fixed);
        assert!(
            items
                .iter()
                .any(|i| matches!(i, DrawItem::Icon { path, .. } if *path == icons::PAUSE))
        );
    }

    #[test]
    fn a_bare_file_name_is_the_title_alone() {
        let mut raw = data();
        raw.episode = Episode {
            serie: None,
            numero: None,
            titulo: Some("abertura".into()),
        };
        raw.total = None;
        raw.chapters.clear();
        raw.duration = None;
        let (items, _) = layout(&UiState::default(), &raw, (2560, 1440), &mut fixed);
        let texts: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Text { text, x, .. } => Some((text.as_str(), *x)),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&("abertura", 96.0)), "{texts:?}");
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t.starts_with("de ") || t.starts_with('/'))
        );
    }
}
