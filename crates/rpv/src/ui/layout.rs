//! The interface as a draw list and the clickable areas: controls and pause (mockups 1 and
//! 2), the quick notice (3), the tracks panel (4), the information panel (5), the next
//! episode countdown (6) and the settings panel (7).
//!
//! Every measure is the mockup's CSS on its 2560 x 1440 page, scaled by `u`, the smaller of
//! the height over 1440 and the width over the class's reference width (2560 Wide, 1800
//! Medium, 1440 Tall): a 1080 or 2160 screen is the same picture at 0.75 or 1.5 times.
//! Corners stay anchored to their edges, so a wider screen only spreads them apart. Below a
//! size the contract keeps floors: text 14 px, primary text 18, the time 32, icons 20 and
//! click targets 32, in physical pixels times the desktop's scale factor
//! (`docs/design/interface/mockups/config-v2/responsivo`).

use super::data::{
    InfoRow, LanguageChoice, NextUp, Notice, Panel, SettingsView, TrackItem, UiData, UiState,
    time_text,
};
use super::draw::{GradientDir, Rect, Shape, TextStyle, black, reversed, rgba, white};
use super::icons;
use crate::settings::Key;

/// Text colors of style.css: `--dim`, `--soft`, `--faint`.
pub(super) const DIM: f32 = 0.84;
pub(super) const SOFT: f32 = 0.72;
const FAINT: f32 = 0.48;

/// Newsreader's ascent and descent (hhea and typo metrics, 1470 and 530 of 2000 units), so
/// CSS `line-height: normal` is one em.
pub(super) const ASCENT: f32 = 0.735;
const DESCENT: f32 = 0.265;

/// Baseline of `size` text in a line box of `line` pixels starting at `top`, as Chrome sets it
/// in the mockups: whole-pixel ascent and descent, and the half leading rounded down. This
/// matched every row of mockups 4 and 5 to the pixel; the exact CSS formula drifted by one.
fn baseline_in(top: f32, line: f32, size: f32) -> f32 {
    let (ascent, descent) = ((ASCENT * size).round(), (DESCENT * size).round());
    top + ((line - ascent - descent) / 2.0).floor() + ascent
}

/// Distance of the corner blocks from the screen edges (`--edge`).
const EDGE: f32 = 96.0;
/// Baselines on the 1440 page, measured from Chrome's rendering of the mockups.
const SERIES_BASELINE: f32 = 92.0;
const TITLE_BASELINE: f32 = 135.0;
const TIME_BASELINE: f32 = 1374.0;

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
    Picture {
        picture: super::draw::Picture,
        rect: Rect,
        radius: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Play this audio stream (tracks panel).
    Audio(u32),
    /// Show this subtitle stream, or none (tracks panel).
    Subtitle(Option<u32>),
    /// Anywhere outside an open panel and the controls: close the panel.
    ClosePanel,
    /// Inside an open panel, between its entries: nothing.
    Inside,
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
    /// A setting's choice in the settings panel; `None` (its name) moves to the next choice.
    Setting(Key, Option<u8>),
    /// The countdown screen: open the next episode now.
    NextEpisode,
    /// The start screen: play the newest unfinished file from where it was left.
    Continue,
    /// The start screen: open this unfinished file, counted from the newest.
    OpenRecent(usize),
    /// The start screen: choose a file to open.
    OpenPicker,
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

/// The band of the progress line under the cursor at `at`, where the line thickens and
/// shows the time under the cursor; `None` when a control or nothing seeks there.
pub fn over_progress(hits: &[HitRect], at: (f32, f32)) -> Option<Rect> {
    hit(hits, at.0, at.1)
        .filter(|h| h.action == Action::Seek)
        .map(|h| h.rect)
}

/// The window's shape: Wide from 1.6 times as wide as tall, Medium from 0.85, Tall below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Wide,
    Medium,
    Tall,
}

impl Class {
    pub fn of(width: f32, height: f32) -> Self {
        let aspect = width / height.max(1.0);
        if aspect >= 1.6 {
            Self::Wide
        } else if aspect >= 0.85 {
            Self::Medium
        } else {
            Self::Tall
        }
    }
    /// The width the mockup's measures fill at scale 1.
    fn reference_width(self) -> f32 {
        match self {
            Self::Wide => 2560.0,
            Self::Medium => 1800.0,
            Self::Tall => 1440.0,
        }
    }
}

/// The contract's floors, in logical pixels.
pub(super) const FLOOR_TEXT: f32 = 14.0;
pub(super) const FLOOR_PRIMARY: f32 = 18.0;
pub(super) const FLOOR_TIME: f32 = 32.0;
const FLOOR_ICON: f32 = 20.0;
const FLOOR_TARGET: f32 = 32.0;

/// Measures text: the advance of `text` set in `style` with `tracking`, in pixels.
pub type Measure<'a> = dyn FnMut(&TextStyle, &str, f32) -> f32 + 'a;

pub(super) struct Page {
    scale: f32,
    /// The desktop's scale factor: the floors are logical pixels.
    density: f32,
    pub(super) class: Class,
    /// Under 1280 x 720 logical pixels: the bar sheds its least needed parts to fit.
    pub(super) compact: bool,
    pub(super) width: f32,
    pub(super) height: f32,
    items: Vec<DrawItem>,
    pub(super) hits: Vec<HitRect>,
    /// What the bar draws, for the hover label to keep clear of.
    bar: Vec<Rect>,
}

impl Page {
    pub(super) fn new(screen: (u32, u32), density: f64) -> Self {
        let (width, height) = (screen.0 as f32, screen.1 as f32);
        let density = (density as f32).max(1.0);
        let class = Class::of(width, height);
        Page {
            scale: (height / 1440.0).min(width / class.reference_width()),
            density,
            class,
            compact: height / density < 720.0 || width / density < 1280.0,
            width,
            height,
            items: Vec::new(),
            hits: Vec::new(),
            bar: Vec::new(),
        }
    }
    pub(super) fn v(&self, design: f32) -> f32 {
        design * self.scale
    }
    /// Screen row of the 1440 page's row `design`, the page centered on the screen: the
    /// notices keep to the middle of a window of any height.
    pub(super) fn mid(&self, design: f32) -> f32 {
        self.v(design) + (self.height - self.v(1440.0)) / 2.0
    }
    pub(super) fn density(&self) -> f32 {
        self.density
    }
    /// `design` pixels, never under `floor` logical pixels.
    pub(super) fn f(&self, design: f32, floor: f32) -> f32 {
        self.v(design).max(floor * self.density)
    }
    /// A rectangle from screen-pixel edges, rounded so neighbors share their edges.
    pub(super) fn rect(&self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        let (l, t) = (left.round() as i32, top.round() as i32);
        let (r, b) = (right.round() as i32, bottom.round() as i32);
        Rect {
            x: l,
            y: t,
            w: (r - l).max(0) as u32,
            h: (b - t).max(0) as u32,
        }
    }
    pub(super) fn shape(&mut self, shape: Shape) {
        if shape.rect.w > 0 && shape.rect.h > 0 {
            self.items.push(DrawItem::Shape(shape));
        }
    }
    pub(super) fn fill(&mut self, left: f32, top: f32, right: f32, bottom: f32, color: u32) {
        let rect = self.rect(left, top, right, bottom);
        self.shape(Shape::solid(rect, 0.0, color));
    }
    /// `size` design pixels, at least the 14 px text floor. The optical size stays the
    /// design's, as the mockup's CSS sets it on its 1440 page: following the screen pixels
    /// would draw a wider, softer cut on a 2160 screen and a narrower one on 1080, and the rows
    /// would no longer scale together.
    pub(super) fn style(&self, size: f32, weight: f32, color: u32) -> TextStyle {
        self.style_min(size, FLOOR_TEXT, weight, color)
    }
    /// [`Self::style`] with another floor: primary text and the time.
    /// Text held at its floor takes the optical size of the floor, as Chrome draws the
    /// responsive mockups: the sturdier cut small text is made for.
    pub(super) fn style_min(&self, size: f32, floor: f32, weight: f32, color: u32) -> TextStyle {
        let px = self.f(size, floor);
        let opsz = if px > self.v(size) { floor } else { size };
        TextStyle::new(px, weight, color).opsz(opsz)
    }
    pub(super) fn text(
        &mut self,
        style: TextStyle,
        text: &str,
        x: f32,
        baseline: f32,
        tracking: f32,
    ) {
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
    pub(super) fn icon(
        &mut self,
        path: &'static str,
        x: f32,
        center: f32,
        size: f32,
        stroke: f32,
    ) -> Rect {
        self.icon_colored(path, x, center, size, stroke, white(1.0))
    }
    pub(super) fn picture(&mut self, picture: &super::draw::Picture, rect: Rect, radius: f32) {
        self.items.push(DrawItem::Picture {
            picture: picture.clone(),
            rect,
            radius,
        });
    }
    pub(super) fn icon_colored(
        &mut self,
        path: &'static str,
        x: f32,
        center: f32,
        size: f32,
        stroke: f32,
        color: u32,
    ) -> Rect {
        let side = self.f(size, FLOOR_ICON);
        self.icon_px(path, x, center, side, stroke, color)
    }
    /// [`Self::icon_colored`] with the side already in screen pixels.
    pub(super) fn icon_px(
        &mut self,
        path: &'static str,
        x: f32,
        center: f32,
        side: f32,
        stroke: f32,
        color: u32,
    ) -> Rect {
        let side = side.round() as u32;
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
            // At the floor a 3.2 stroke would be a pixel and a third: 1.6 at least.
            stroke: (stroke * side as f32 / 48.0).max(1.6 * self.density),
            color,
        });
        rect
    }
    /// `rect` grown by `pad` design pixels into the area a click acts on, at least the 32 px
    /// target floor on each side.
    pub(super) fn hit(&mut self, rect: Rect, pad: f32, action: Action) {
        let floor = FLOOR_TARGET * self.density;
        let short = floor - rect.w.min(rect.h) as f32;
        let pad = self.v(pad).round().max((short / 2.0).ceil()) as i32;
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
    pub(super) fn vignette(&mut self, rect: Rect, along: &[(f32, f32)], across: &[(f32, f32)]) {
        self.vignette_in(rect, GradientDir::Vertical, along, across);
    }
    pub(super) fn vignette_in(
        &mut self,
        rect: Rect,
        gradient_dir: GradientDir,
        along: &[(f32, f32)],
        across: &[(f32, f32)],
    ) {
        let (length, breadth) = match gradient_dir {
            GradientDir::Vertical => (rect.h, rect.w),
            GradientDir::Horizontal => (rect.w, rect.h),
        };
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
                let cell = match gradient_dir {
                    GradientDir::Vertical => Rect {
                        x: rect.x + b0,
                        y: rect.y + a0,
                        w: (b1 - b0) as u32,
                        h: (a1 - a0) as u32,
                    },
                    GradientDir::Horizontal => Rect {
                        x: rect.x + a0,
                        y: rect.y + b0,
                        w: (a1 - a0) as u32,
                        h: (b1 - b0) as u32,
                    },
                };
                self.shape(Shape {
                    rect: cell,
                    radius: 0.0,
                    color_a: black(along[i].1),
                    color_b: black(along[i + 1].1),
                    gradient_dir,
                    mask: [byte(across[j].1), byte(across[j + 1].1)],
                });
            }
        }
    }
}

/// Whether `state` and `data` show the controls: while the mouse moved recently (the frame's
/// state carries `visible_until` only then), while paused and while a panel is open. A notice
/// alone shows without them.
pub fn controls_shown(state: &UiState, data: &UiData) -> bool {
    state.visible_until.is_some() || data.paused || state.panel != Panel::None
}

/// The interface over a `screen` of `(width, height)` pixels: what to draw, in painting
/// order, and the areas a click acts on. `measure` gives text advances.
///
/// The notice in `state` is drawn as given: the player passes it only while it lasts.
pub fn layout(
    state: &UiState,
    data: &UiData,
    screen: (u32, u32),
    measure: &mut Measure,
) -> (Vec<DrawItem>, Vec<HitRect>) {
    let mut p = Page::new(screen, data.scale_factor);
    let (w, h) = (p.width, p.height);
    if let Some(file) = &data.dragging {
        // Over the start screen's first page, the drop screen keeps its black.
        if data
            .home
            .as_ref()
            .is_some_and(|home| home.recents.is_empty())
        {
            p.fill(0.0, 0.0, w, h, black(1.0));
        }
        super::home::drop_screen(&mut p, file.as_ref(), measure);
        return (p.items, p.hits);
    }
    if let Some(home) = &data.home {
        super::home::layout(&mut p, home, measure);
        return (p.items, p.hits);
    }
    if let Some(next) = &data.next {
        // Mockup 6 alone: the countdown replaces the controls; a click anywhere opens the
        // next episode, except on the line, which still seeks.
        let all = p.rect(0.0, 0.0, w, h);
        p.hits.push(HitRect {
            rect: all,
            action: Action::NextEpisode,
        });
        bottom_corners(&mut p);
        next_up(&mut p, next, measure);
        let bar = Bar::new(&p, data, false, false, measure);
        let band = bar.band(&p);
        p.hits.push(HitRect {
            rect: band,
            action: Action::Seek,
        });
        let time_left = time(&mut p, data, &bar, measure);
        progress(&mut p, state, data, &bar, time_left, measure);
        return (p.items, p.hits);
    }
    let shown = controls_shown(state, data);
    let panel = state.panel != Panel::None;
    if panel {
        // `.dim.deep`: a panel sets the picture well back; a click outside it closes it.
        p.fill(0.0, 0.0, w, h, rgba(6, 6, 9, 0.55));
        let all = p.rect(0.0, 0.0, w, h);
        p.hits.push(HitRect {
            rect: all,
            action: Action::ClosePanel,
        });
    } else if data.paused {
        // `.dim`: the paused picture steps back.
        p.fill(0.0, 0.0, w, h, rgba(6, 6, 9, 0.18));
    }
    if shown {
        corners(&mut p);
        episode(&mut p, data, measure);
    }
    match state.panel {
        Panel::Tracks => tracks_panel(&mut p, state, data, measure),
        Panel::Info => info_panel(&mut p, &data.info, measure),
        Panel::Settings => {
            if let Some(view) = &data.settings {
                settings_panel(&mut p, state, view, measure);
            }
        }
        Panel::None => {}
    }
    if shown {
        let bar = Bar::new(&p, data, !panel, true, measure);
        // The line first: a button over the band wins the click.
        let band = bar.band(&p);
        p.hits.push(HitRect {
            rect: band,
            action: Action::Seek,
        });
        controls(&mut p, state, data, &bar, measure);
        let time_left = time(&mut p, data, &bar, measure);
        progress(&mut p, state, data, &bar, time_left, measure);
    }
    if let Some((notice, _)) = state.notice {
        quick_notice(&mut p, notice, data, measure);
    }
    (p.items, p.hits)
}

/// `.vig.floor`, `.vig.tl`, `.vig.bl`, `.vig.br`.
fn corners(p: &mut Page) {
    floor(p);
    let tl = p.rect(0.0, 0.0, p.v(1200.0), p.v(420.0));
    p.vignette(
        tl,
        &[(0.0, 0.72), (0.45, 0.38), (1.0, 0.0)],
        &[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)],
    );
    lower_corners(p);
}

/// `.vig.floor`, `.vig.bl`, `.vig.br`: the corners of mockup 6, without the top one.
fn bottom_corners(p: &mut Page) {
    floor(p);
    lower_corners(p);
}

/// `.vig.floor`: a 140 px shade along the bottom edge.
fn floor(p: &mut Page) {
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
}

/// `.vig.bl`, `.vig.br`.
fn lower_corners(p: &mut Page) {
    let (w, h) = (p.width, p.height);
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

/// `.ep`: number, "de N", series in italic over the title, on one baseline. A compact window
/// sheds "de N" and then the series while the title does not fit.
fn episode(p: &mut Page, data: &UiData, measure: &mut Measure) {
    let e = &data.episode;
    let (series, title) = match (&e.serie, &e.titulo) {
        (Some(series), Some(title)) if e.numero.is_some() => (Some(series), title),
        (Some(series), None) => (None, series),
        (_, Some(title)) => (None, title),
        (None, None) => return,
    };
    let edge = p.v(EDGE);
    let number_style = p
        .style_min(96.0, FLOOR_PRIMARY, 360.0, white(1.0))
        .opsz(72.0);
    let number_tracking = -0.02 * number_style.size;
    let of_style = p.style(26.0, 400.0, white(SOFT));
    let series_style = p.style(26.0, 500.0, white(1.0)).italic();
    let title_style = p
        .style_min(44.0, FLOOR_PRIMARY, 400.0, white(1.0))
        .opsz(72.0);
    let number = e.numero.map(|n| n.to_string());
    let of = data.total.filter(|_| e.numero.is_some()).map(|t| format!("de {t}"));
    let number_advance = number
        .as_ref()
        .map_or(0.0, |n| measure(&number_style, n, number_tracking));
    let of_advance = of.as_ref().map_or(0.0, |o| measure(&of_style, o, 0.0));
    let series_advance = series.map_or(0.0, |s| measure(&series_style, s, 0.0));
    let title_advance = measure(&title_style, title, 0.0);
    let (of_gap, stack_gap) = (p.f(12.0, 4.0), p.f(36.0, 8.0));
    let stack_left = |with_of: bool| {
        if number.is_none() {
            return edge;
        }
        let of = if with_of && of.is_some() {
            of_gap + of_advance
        } else {
            0.0
        };
        edge + number_advance + of + stack_gap
    };
    let (wide, width, number_size) = (p.class == Class::Wide && !p.compact, p.width, number_style.size);
    let room = |x: f32| {
        if wide {
            width / 2.0 - x
        } else {
            (width - 2.0 * edge - 3.0 * number_size).min(width - edge - x)
        }
    };
    // shortcut: one line cut with an ellipsis where the mockup wraps the title to two lines;
    // wrap it if long titles show up cut at the compact sizes.
    let (mut with_of, mut with_series) = (true, series.is_some());
    if p.compact {
        let fits = |with_of, with_series: bool| {
            let need = title_advance.max(if with_series { series_advance } else { 0.0 });
            need <= room(stack_left(with_of))
        };
        if !fits(true, with_series) {
            with_of = false;
            if !fits(false, with_series) {
                with_series = false;
            }
        }
    }
    // `align-items: last baseline` from 64 px under the top: the tallest of the number and
    // the stack sets the baseline, never higher than the mockup's.
    let top = p.v(64.0);
    let mut baseline = p.v(TITLE_BASELINE).max(top + 0.76 * title_style.size);
    if number.is_some() {
        baseline = baseline.max(top + ASCENT * number_style.size);
    }
    if with_series {
        baseline = baseline.max(top + 1.25 * series_style.size + 0.76 * title_style.size);
    }
    let mut x = edge;
    if let Some(number) = &number {
        p.text(number_style, number, x, baseline, number_tracking);
        x += number_advance;
        if let (true, Some(of)) = (with_of, &of) {
            x += of_gap;
            p.text(of_style, of, x, baseline, 0.0);
            x += of_advance;
        }
        x += stack_gap;
    }
    if let (true, Some(series)) = (with_series, series) {
        // The series' 1.25 line over the title's 1.05 one, as the stack sets them.
        let lift = p.v(TITLE_BASELINE - SERIES_BASELINE)
            + 0.39 * (series_style.size - p.v(26.0))
            + 0.76 * (title_style.size - p.v(44.0));
        let series = fit(series, &series_style, room(x), measure);
        p.text(series_style, &series, x, baseline - lift, 0.0);
    }
    let title = fit(title, &title_style, room(x), measure);
    p.text(title_style, &title, x, baseline, 0.0);
}

/// `text`, cut with an ellipsis to fit `room` pixels.
pub(super) fn fit(text: &str, style: &TextStyle, room: f32, measure: &mut Measure) -> String {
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

/// The parts of the bar, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Prev,
    PlayPause,
    Next,
    Volume,
    Slider,
    VolumeNumber,
    Tracks,
    TracksLabel,
    Info,
    Settings,
    Fullscreen,
}

/// A part of a row: its drawn width, the target padding around it, and the design gap and
/// floor that set its drawn edge apart from the part before.
#[derive(Clone, Copy, Debug)]
struct Cell {
    part: Part,
    width: f32,
    inset: f32,
    gap: f32,
    floor: f32,
    /// Added to the spacing: the target padding of the part before a shed tracks label,
    /// which the mockup keeps where the label was.
    extra: f32,
}

/// Where the bar puts its parts. A Wide window sets them in one row with the time at the
/// right and the line along the bottom edge; Medium and Tall in two, the time and the line
/// over the buttons. A compact window sheds the clock, the volume number and the tracks
/// label, in that order, until the row fits; a Wide one still too narrow takes two rows.
struct Bar {
    rows: u8,
    /// How many of the clock, the volume number and the tracks label are shed.
    shed: u8,
    with_clock: bool,
    /// Middle of the row of buttons.
    center: f32,
    icon: f32,
    play: f32,
    pad: f32,
    play_pad: f32,
    /// The least space between two buttons' drawn edges.
    gap: f32,
    /// Two rows: the baseline of the elapsed and the total time over the buttons.
    time_baseline: f32,
    /// The line's left and right ends; two rows: its middle.
    line: (f32, f32),
    line_center: f32,
}

impl Bar {
    fn new(p: &Page, data: &UiData, with_clock: bool, controls: bool, measure: &mut Measure) -> Self {
        let icon = p.f(44.0, FLOOR_ICON);
        let play = icon * 60.0 / 44.0;
        let target = FLOOR_TARGET * p.density;
        let pad = p.v(12.0).max((target - icon) / 2.0);
        let mut bar = Bar {
            rows: 1,
            shed: 0,
            with_clock,
            center: p.height - p.v(90.0),
            icon,
            play,
            pad,
            play_pad: p.v(8.0).max((target - play) / 2.0),
            gap: p.v(34.0).max(2.0 * pad),
            time_baseline: 0.0,
            line: (0.0, p.width),
            line_center: p.height,
        };
        if !controls {
            return bar;
        }
        let rows: &[u8] = if p.class == Class::Wide { &[1, 2] } else { &[2] };
        let most = if p.compact { 3 } else { 0 };
        'search: for &r in rows {
            bar.rows = r;
            for shed in 0..=most {
                bar.shed = shed;
                if bar.fits(p, data, measure) {
                    break 'search;
                }
            }
        }
        if bar.rows == 2 {
            let (elapsed, total, elapsed_style, total_style) = bar.row_times(p, data);
            bar.time_baseline =
                bar.center - (play + 2.0 * bar.play_pad) / 2.0 - p.f(36.0, 12.0);
            bar.line_center = bar.time_baseline - 0.35 * elapsed_style.size;
            let left = p.v(EDGE) + measure(&elapsed_style, &elapsed, 0.0) + bar.gap;
            let right = total.map_or(p.width - p.v(EDGE), |t| {
                p.width - p.v(EDGE) - measure(&total_style, &t, 0.0) - bar.gap
            });
            bar.line = (left, right.max(left));
        }
        bar
    }

    /// The elapsed and the total time of the row over the buttons, and their styles.
    fn row_times(&self, p: &Page, data: &UiData) -> (String, Option<String>, TextStyle, TextStyle) {
        let elapsed_style = p
            .style_min(76.0, FLOOR_TIME, 380.0, white(1.0))
            .opsz(72.0);
        let total_style = p.style(34.0, 450.0, white(DIM));
        let elapsed = time_text(data.position, data.duration);
        let total = data.duration.map(|d| time_text(d, Some(d)));
        (elapsed, total, elapsed_style, total_style)
    }

    /// The parts of the left and the right group; one row keeps them all on the left.
    fn cells(&self, p: &Page, data: &UiData, measure: &mut Measure) -> (Vec<Cell>, Vec<Cell>) {
        let label = p.style(26.0, 400.0, white(SOFT));
        let icon = |part, gap, floor| Cell {
            part,
            width: self.icon,
            inset: self.pad,
            gap,
            floor,
            extra: 0.0,
        };
        let mut left = vec![
            icon(Part::Prev, 0.0, 0.0),
            Cell {
                part: Part::PlayPause,
                width: self.play,
                inset: self.play_pad,
                gap: 34.0,
                floor: 12.0,
                extra: 0.0,
            },
            icon(Part::Next, 34.0, 12.0),
            icon(Part::Volume, 94.0, 24.0),
            Cell {
                part: Part::Slider,
                width: p.f(130.0, 48.0),
                inset: 0.0,
                gap: 16.0,
                floor: 6.0,
                extra: 0.0,
            },
        ];
        if self.rows == 1 && self.shed < 2 {
            left.push(Cell {
                part: Part::VolumeNumber,
                width: measure(&label, &data.volume.to_string(), 0.0),
                inset: 0.0,
                gap: 16.0,
                floor: 6.0,
                extra: 0.0,
            });
        }
        let mut right = if self.rows == 1 {
            vec![icon(Part::Tracks, 94.0, 24.0)]
        } else {
            vec![icon(Part::Tracks, 0.0, 0.0)]
        };
        if self.shed < 3 {
            right.push(Cell {
                part: Part::TracksLabel,
                width: measure(&label, &data.tracks, 0.0),
                inset: 0.0,
                gap: 16.0,
                floor: 6.0,
                extra: 0.0,
            });
        }
        let info = Cell {
            extra: if self.shed < 3 { 0.0 } else { self.pad },
            ..icon(Part::Info, 34.0, 12.0)
        };
        right.extend([
            info,
            icon(Part::Settings, 34.0, 12.0),
            icon(Part::Fullscreen, 34.0, 12.0),
        ]);
        if self.rows == 1 {
            left.append(&mut right);
        }
        (left, right)
    }

    /// The space between the drawn edges of `before` and `cell`: the design gap, its floor,
    /// and never so little that their targets overlap.
    fn spacing(p: &Page, before: &Cell, cell: &Cell) -> f32 {
        p.v(cell.gap)
            .max(cell.floor * p.density)
            .max(before.inset + cell.inset)
            + cell.extra
    }

    /// The drawn width of a row of `cells`.
    fn span(p: &Page, cells: &[Cell]) -> f32 {
        let gaps: f32 = cells
            .windows(2)
            .map(|pair| Self::spacing(p, &pair[0], &pair[1]))
            .sum();
        cells.iter().map(|c| c.width).sum::<f32>() + gaps
    }

    /// The width of one row's time: the clock, the elapsed and "/ total".
    fn time_width(&self, p: &Page, data: &UiData, measure: &mut Measure) -> f32 {
        let (elapsed, duration, clock) = time_texts(data);
        let (clock_style, elapsed_style, duration_style) = time_styles(p);
        let mut width = measure(&elapsed_style, &elapsed, 0.0);
        if let Some(duration) = duration {
            width += p.f(16.0, 6.0) + measure(&duration_style, &duration, 0.0);
        }
        if self.with_clock && self.shed < 1 {
            width += p.f(16.0, 6.0) + p.f(22.0, 4.0) + measure(&clock_style, &clock, 0.0);
        }
        width
    }

    fn fits(&self, p: &Page, data: &UiData, measure: &mut Measure) -> bool {
        let (left, right) = self.cells(p, data, measure);
        let edge = p.v(EDGE);
        let last = left.last().map_or(0.0, |c| c.inset);
        if self.rows == 1 {
            let end = edge - p.v(6.0) + Self::span(p, &left);
            end + last + self.gap <= p.width - edge - self.time_width(p, data, measure)
        } else {
            let end = edge + Self::span(p, &left);
            let first = right.first().map_or(0.0, |c| c.inset);
            end + last + self.gap <= p.width - edge - Self::span(p, &right) - first
        }
    }

    /// The band along the line that seeks.
    fn band(&self, p: &Page) -> Rect {
        let half = p.f(24.0, FLOOR_TARGET / 2.0);
        if self.rows == 1 {
            p.rect(0.0, p.height - 2.0 * half, p.width, p.height)
        } else {
            p.rect(
                self.line.0,
                self.line_center - half,
                self.line.1,
                self.line_center + half,
            )
        }
    }
}

/// `.ctl`: previous, play or pause, next; volume; tracks; info, settings, full screen.
fn controls(p: &mut Page, state: &UiState, data: &UiData, bar: &Bar, measure: &mut Measure) {
    let (left, right) = bar.cells(p, data, measure);
    if bar.rows == 1 {
        bar_row(p, state, data, bar, &left, p.v(EDGE - 6.0));
    } else {
        bar_row(p, state, data, bar, &left, p.v(EDGE));
        let start = p.width - p.v(EDGE) - Bar::span(p, &right);
        bar_row(p, state, data, bar, &right, start);
    }
}

/// The text box of `style` text from `x` with `advance`, on `baseline`.
fn text_box(p: &Page, style: &TextStyle, x: f32, advance: f32, baseline: f32) -> Rect {
    p.rect(
        x,
        baseline - ASCENT * style.size,
        x + advance,
        baseline + DESCENT * style.size,
    )
}

/// One group of the bar's `cells`, its first drawn edge at `start`.
fn bar_row(p: &mut Page, state: &UiState, data: &UiData, bar: &Bar, cells: &[Cell], start: f32) {
    let center = bar.center;
    let label = p.style(26.0, 400.0, white(SOFT));
    // A 26 px line set on the row's middle.
    let label_baseline = center + (ASCENT - 0.5) * label.size;
    let mut underline = None;
    let mut x = start;
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            x += Bar::spacing(p, &cells[i - 1], cell);
        }
        let icon = |p: &mut Page, path| p.icon_px(path, x, center, bar.icon, 3.2, white(1.0));
        match cell.part {
            Part::Prev | Part::Next | Part::Volume => {
                let (path, action) = match cell.part {
                    Part::Prev => (icons::PREV, Action::Prev),
                    Part::Next => (icons::NEXT, Action::Next),
                    _ if data.muted => (icons::VOL_MUTED, Action::Mute),
                    _ => (icons::VOL, Action::Mute),
                };
                let rect = icon(p, path);
                p.hit(rect, 12.0, action);
                p.bar.push(rect);
            }
            Part::PlayPause => {
                let path = if data.paused { icons::PLAY } else { icons::PAUSE };
                let rect = p.icon_px(path, x, center, bar.play, 3.0, white(1.0));
                p.hit(rect, 8.0, Action::PlayPause);
                p.bar.push(rect);
            }
            Part::Slider => {
                // A 4 px track, its target 44 px tall.
                let (left, right) = (x, x + cell.width);
                let half = p.f(2.0, 1.5);
                let (top, bottom) = (center - half, center + half);
                p.fill(left, top, right, bottom, white(0.30));
                let level = if data.muted {
                    0.0
                } else {
                    f32::from(data.volume.min(100)) / 100.0
                };
                p.fill(left, top, left + (right - left) * level, bottom, white(1.0));
                let reach = p.f(22.0, FLOOR_TARGET / 2.0);
                let slider = p.rect(left, center - reach, right, center + reach);
                p.hits.push(HitRect {
                    rect: slider,
                    action: Action::Volume,
                });
                p.bar.push(p.rect(left, top, right, bottom));
            }
            Part::VolumeNumber | Part::TracksLabel => {
                let text = match cell.part {
                    Part::VolumeNumber => data.volume.to_string(),
                    _ => data.tracks.clone(),
                };
                p.text(label, &text, x, label_baseline, 0.0);
                let rect = text_box(p, &label, x, cell.width, label_baseline);
                p.bar.push(rect);
            }
            Part::Tracks => {
                let rect = icon(p, icons::TRACKS);
                if state.panel == Panel::Tracks {
                    underline = Some(rect);
                }
                // One target over the icon and its label.
                let label_end = cells
                    .get(i + 1)
                    .filter(|c| c.part == Part::TracksLabel)
                    .map_or(rect.w as f32, |c| {
                        rect.w as f32 + Bar::spacing(p, cell, c) + c.width
                    });
                let group = p.rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.x as f32 + label_end,
                    (rect.y + rect.h as i32) as f32,
                );
                p.hit(group, 12.0, Action::Tracks);
                p.bar.push(rect);
            }
            Part::Info | Part::Settings | Part::Fullscreen => {
                let (path, action, panel) = match cell.part {
                    Part::Info => (icons::INFO, Action::Info, Panel::Info),
                    Part::Settings => (icons::GEAR, Action::Settings, Panel::Settings),
                    _ if data.fullscreen => (icons::EXITFS, Action::Fullscreen, Panel::None),
                    _ => (icons::ENTERFS, Action::Fullscreen, Panel::None),
                };
                let rect = icon(p, path);
                p.hit(rect, 12.0, action);
                if panel != Panel::None && state.panel == panel {
                    underline = Some(rect);
                }
                p.bar.push(rect);
            }
        }
        x += cell.width;
    }
    // `.on::after`: a 28 x 3 line 14 px under the icon of the open panel.
    if let Some(icon) = underline {
        let left = icon.x as f32 + p.f(8.0, 4.0);
        let bottom = (icon.y + icon.h as i32) as f32 + p.f(14.0, 5.0);
        let (width, height) = (p.f(28.0, 12.0), p.f(3.0, 2.0));
        p.fill(left, bottom - height, left + width, bottom, white(1.0));
    }
}

/// The clock (and when the episode ends), the elapsed and "/ total".
fn time_texts(data: &UiData) -> (String, Option<String>, String) {
    let clock = match data.ends_at() {
        Some(end) => format!("{} · termina {}", data.clock.text(), end.text()),
        None => data.clock.text(),
    };
    let elapsed = time_text(data.position, data.duration);
    let duration = data
        .duration
        .map(|d| format!("/ {}", time_text(d, Some(d))));
    (elapsed, duration, clock)
}

fn time_styles(p: &Page) -> (TextStyle, TextStyle, TextStyle) {
    (
        p.style(26.0, 400.0, white(SOFT)),
        p.style_min(76.0, FLOOR_TIME, 380.0, white(1.0)).opsz(72.0),
        p.style(34.0, 450.0, white(DIM)),
    )
}

/// `.time`: clock and end time (not under a panel, as in mockups 4 and 5), elapsed,
/// duration; right-aligned on one baseline. Two rows set the elapsed at the left edge and
/// the total at the right, the line between them. Returns where the time begins.
fn time(p: &mut Page, data: &UiData, bar: &Bar, measure: &mut Measure) -> f32 {
    if bar.rows == 2 {
        let (elapsed, total, elapsed_style, total_style) = bar.row_times(p, data);
        let baseline = bar.time_baseline;
        let x = p.v(EDGE);
        let advance = measure(&elapsed_style, &elapsed, 0.0);
        p.text(elapsed_style, &elapsed, x, baseline, 0.0);
        p.bar.push(text_box(p, &elapsed_style, x, advance, baseline));
        if let Some(total) = total {
            let advance = measure(&total_style, &total, 0.0);
            let x = p.width - p.v(EDGE) - advance;
            p.text(total_style, &total, x, baseline, 0.0);
            p.bar.push(text_box(p, &total_style, x, advance, baseline));
        }
        return p.width;
    }
    let baseline = p.height - p.v(1440.0 - TIME_BASELINE);
    let (clock_style, elapsed_style, duration_style) = time_styles(p);
    let (elapsed, duration, clock) = time_texts(data);
    let mut x = p.width - p.v(EDGE);
    if let Some(duration) = duration {
        let advance = measure(&duration_style, &duration, 0.0);
        x -= advance;
        p.text(duration_style, &duration, x, baseline, 0.0);
        p.bar.push(text_box(p, &duration_style, x, advance, baseline));
        x -= p.f(16.0, 6.0);
    }
    let advance = measure(&elapsed_style, &elapsed, 0.0);
    x -= advance;
    p.text(elapsed_style, &elapsed, x, baseline, 0.0);
    p.bar.push(text_box(p, &elapsed_style, x, advance, baseline));
    if !bar.with_clock || bar.shed >= 1 {
        return x;
    }
    // 16 px gap plus the 22 px margin of `.clock`.
    let advance = measure(&clock_style, &clock, 0.0);
    x -= p.f(16.0, 6.0) + p.f(22.0, 4.0) + advance;
    p.text(clock_style, &clock, x, baseline, 0.0);
    p.bar.push(text_box(p, &clock_style, x, advance, baseline));
    x
}

/// `.prog`: the line with chapter cuts, no position dot; under the cursor it thickens and
/// `.hov` names the time and chapter there. One row lays it along the bottom edge, two rows
/// between the elapsed and the total time. `time_left` is where one row's time begins: the
/// label stops short of it, and rises over any part of the bar it would touch.
fn progress(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    bar: &Bar,
    time_left: f32,
    measure: &mut Measure,
) {
    let band = bar.band(p);
    let hover = state.hover.filter(|&(x, y)| {
        x >= band.x as f32
            && y >= band.y as f32
            && x < (band.x + band.w as i32) as f32
            && y < (band.y + band.h as i32) as f32
    });
    let thick = if hover.is_some() {
        p.f(16.0, 6.0)
    } else {
        p.f(10.0, 4.0)
    };
    let (top, bottom) = if bar.rows == 1 {
        (p.height - thick, p.height)
    } else {
        (bar.line_center - thick / 2.0, bar.line_center + thick / 2.0)
    };
    let (left, right) = bar.line;
    let length = right - left;
    let duration = data.duration.filter(|d| *d > 0.0);
    let at = |seconds: f64| {
        left + duration.map_or(0.0, |d| (seconds / d).clamp(0.0, 1.0) as f32 * length)
    };
    let played = at(data.position);
    p.fill(left, top, right, bottom, black(0.45));
    p.fill(left, top, right, bottom, white(0.34));
    p.fill(left, top, played, bottom, white(1.0));
    let hover = hover.map(|(x, _)| x.clamp(left, right));
    if let Some(x) = hover {
        p.fill(played, top, x.max(played), bottom, white(0.62));
    }
    if duration.is_some() {
        let cut = p.f(5.0, 2.0);
        for chapter in &data.chapters {
            if chapter.start > 0.0 {
                let x = at(chapter.start) - cut * 0.4;
                p.fill(x, top, x + cut, bottom, black(0.9));
            }
        }
    }

    let (Some(x), Some(duration)) = (hover, duration) else {
        return;
    };
    let seconds = f64::from((x - left) / length.max(1.0)) * duration;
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
    let (pad_top, pad_side, pad_bottom) = (p.f(10.0, 4.0), p.f(16.0, 6.0), p.f(12.0, 5.0));
    let (stem, stem_width, tip_gap) = (p.f(20.0, 8.0), p.f(3.0, 2.0), p.f(12.0, 4.0));
    // `.hov i`: a 3 x 20 tick on the line, then the label 12 px above it.
    let tick_bottom = top;
    let mut tick_top = tick_bottom - stem;
    let box_width = 2.0 * pad_side + time_width + chapter_width;
    let box_height = pad_top + time_style.size + pad_bottom;
    let mut box_bottom = tick_top - tip_gap;
    // Toward the ends it slides in, never over the time at the right; the tick stays.
    let limit = if bar.rows == 1 {
        time_left - p.v(16.0)
    } else {
        p.width
    };
    let left_edge = (x - box_width / 2.0)
        .floor()
        .clamp(0.0, (limit - box_width).max(0.0));
    // Over a part of the bar, the label rises above the row and the tick reaches up to it.
    let near = |r: &Rect| {
        (r.x as f32) < left_edge + box_width + bar.gap
            && (r.x + r.w as i32) as f32 > left_edge - bar.gap
    };
    let touches = |r: &Rect, bottom: f32| {
        (r.x as f32) < left_edge + box_width
            && (r.x + r.w as i32) as f32 > left_edge
            && (r.y as f32) < bottom
            && (r.y + r.h as i32) as f32 > bottom - box_height
    };
    if p.bar.iter().any(|r| touches(r, box_bottom)) {
        let highest = p
            .bar
            .iter()
            .filter(|r| near(r))
            .map(|r| r.y as f32)
            .fold(box_bottom + tip_gap, f32::min);
        box_bottom = highest - tip_gap;
        tick_top = box_bottom + tip_gap;
    }
    // Centered on the cursor, snapped left as Chrome snaps the mockup's half pixels.
    let tick_left = (x - stem_width / 2.0).floor();
    p.fill(
        tick_left,
        tick_top,
        tick_left + stem_width,
        tick_bottom,
        white(1.0),
    );
    let box_top = box_bottom - box_height;
    let rect = p.rect(left_edge, box_top, left_edge + box_width, box_bottom);
    p.shape(Shape::solid(rect, p.f(6.0, 3.0), black(0.74)));
    let baseline = box_top + pad_top + 0.75 * time_style.size;
    let text_x = left_edge + pad_side;
    p.text(time_style, &time, text_x, baseline, 0.0);
    if let Some(chapter) = chapter {
        p.text(chapter_style, &chapter, text_x + time_width, baseline, 0.0);
    }
}

/// `.vig.r` and `.notice` of mockup 3: the volume gauge with its number, or the same corner
/// with the track now playing or the jump just made.
fn quick_notice(p: &mut Page, notice: Notice, data: &UiData, measure: &mut Measure) {
    let w = p.width;
    let setting = match notice {
        Notice::NotSaved => Some("Configurações não salvas"),
        Notice::NotApplied => Some("Configuração não aplicada"),
        _ => None,
    };
    if let Some(text) = setting {
        // It comes from the settings panel, whose veil already sets the picture back: one
        // line at the right edge between the panel and the time, clear of both.
        let style = p.style(34.0, 400.0, white(1.0)).italic();
        let x = w - p.v(EDGE) - measure(&style, text, 0.0);
        let bar_top = p.bar.iter().map(|r| r.y as f32).fold(p.height, f32::min);
        let baseline = (p.height - p.v(1440.0 - 1250.0))
            .min(bar_top - p.f(40.0, 12.0) - DESCENT * style.size);
        p.text(style, text, x, baseline, 0.0);
        return;
    }
    // `.vig.r`: 800 x 900 at the right edge, darkest at the edge, faded at top and bottom.
    let rect = p.rect(w - p.v(800.0), p.mid(270.0), w, p.mid(1170.0));
    p.vignette_in(
        rect,
        GradientDir::Horizontal,
        &reversed(&[(0.0, 0.62), (0.45, 0.30), (1.0, 0.0)]),
        &[(0.0, 0.0), (0.3, 1.0), (0.7, 1.0), (1.0, 0.0)],
    );
    let right = w - p.v(EDGE);
    match notice {
        Notice::Volume => volume_notice(p, data, measure),
        Notice::Seek(seconds) => {
            let style = p.style(112.0, 360.0, white(1.0)).opsz(72.0);
            let text = Notice::seek_text(seconds);
            let x = right - measure(&style, &text, 0.0);
            // One 112 px line centered on the screen's middle.
            p.text(style, &text, x, p.mid(baseline_in(664.0, 112.0, 112.0)), 0.0);
        }
        Notice::NotSaved | Notice::NotApplied => {}
        Notice::Audio | Notice::Subtitle | Notice::Interp(_) => {
            let (label, name) = match notice {
                Notice::Interp(on) => (
                    "Interpolação",
                    match on {
                        Some(crate::interp::Mode::Off) => "Desligada",
                        Some(crate::interp::Mode::Steady) => "Leve",
                        Some(crate::interp::Mode::Camera) => "Câmera",
                        Some(crate::interp::Mode::All) => "Completa",
                        None => "Indisponível",
                    },
                ),
                _ => {
                    let (label, items) = if notice == Notice::Audio {
                        ("Áudio", &data.audio)
                    } else {
                        ("Legenda", &data.subtitles)
                    };
                    let name = items
                        .iter()
                        .find(|t| t.active)
                        .map_or("Sem legenda", |t| t.name.as_str());
                    (label, name)
                }
            };
            // The panel's column head over its entry name, centered on the middle: a 38 px
            // line, 14 px, an 85.68 px line.
            let top = 720.0 - (38.0 + 14.0 + 85.68) / 2.0;
            let head = p.style(38.0, 400.0, white(DIM)).italic();
            let x = right - measure(&head, label, 0.0);
            p.text(head, label, x, p.mid(baseline_in(top, 38.0, 38.0)), 0.0);
            let style = p.style(84.0, 350.0, white(1.0)).opsz(72.0);
            let name = fit(name, &style, p.v(760.0), measure);
            let x = right - measure(&style, &name, 0.0);
            let baseline = baseline_in(top + 52.0, 85.68, 84.0);
            p.text(style, &name, x, p.mid(baseline), 0.0);
        }
    }
}

/// `.notice` of mockup 3: number over the speaker, and the 5 x 500 gauge with its tick.
fn volume_notice(p: &mut Page, data: &UiData, measure: &mut Measure) {
    let gauge_right = p.width - p.v(EDGE);
    let gauge_left = gauge_right - p.v(5.0);
    let (top, bottom) = (p.mid(470.0), p.mid(970.0));
    let level = f32::from(data.volume.min(100)) / 100.0;
    let filled = if data.muted { 0.0 } else { level };
    p.fill(gauge_left, top, gauge_right, bottom, black(0.4));
    p.fill(gauge_left, top, gauge_right, bottom, white(0.3));
    p.fill(
        gauge_left,
        bottom - (bottom - top) * filled,
        gauge_right,
        bottom,
        white(1.0),
    );
    // `.gauge b`: 23 x 3 from 9 px left of the gauge, its top at the level.
    let tick = top + (bottom - top) * (1.0 - level);
    p.fill(
        gauge_left - p.v(9.0),
        tick,
        gauge_left - p.v(9.0) + p.v(23.0),
        tick + p.v(3.0),
        white(1.0),
    );
    // `.read`: 200 px wide, 36 px left of the gauge.
    let read_right = gauge_left - p.v(36.0);
    // `.val`: top at the level, lifted by 60 % of its 112 px line; kept over the speaker.
    let style = p.style(112.0, 360.0, white(1.0)).opsz(72.0);
    let text = if data.muted {
        "Mudo".to_owned()
    } else {
        data.volume.to_string()
    };
    let value_top = 470.0 + 500.0 * (1.0 - level) - 0.6 * 112.0;
    let baseline = baseline_in(value_top, 112.0, 112.0).min(916.0);
    let x = read_right - measure(&style, &text, 0.0);
    p.text(style, &text, x, p.mid(baseline), 0.0);
    // `.ico`: 40 px, 2 px in from the right of `.read`, its bottom 6 px under the gauge.
    let side = p.v(40.0);
    let center = bottom + p.v(6.0) - side / 2.0;
    let icon = if data.muted {
        icons::VOL_MUTED
    } else {
        icons::VOL
    };
    p.icon_colored(
        icon,
        read_right - p.v(2.0) - side,
        center,
        40.0,
        3.0,
        white(DIM),
    );
}

/// Column measures of `.sheet` (mockup 4), on the 1440 page.
const SHEET_COLUMN: f32 = 760.0;
const SHEET_GAP: f32 = 220.0;
/// `.col h2`: a 38 px line and 46 px under it.
const SHEET_HEAD: f32 = 38.0 + 46.0;
/// `.it .n` is 84 px on a 1.02 line, `.it .d` 34 px on a 1.3 line 6 px under it, and each
/// entry keeps 44 px below.
const ENTRY_NAME: f32 = 84.0 * 1.02;
const ENTRY_DETAIL: f32 = 6.0 + 34.0 * 1.3;
const ENTRY_GAP: f32 = 44.0;
/// Room the sheet keeps between the episode corner and the controls; a taller list shrinks.
const SHEET_ROOM: f32 = 1040.0;

fn entry_height(item: &TrackItem) -> f32 {
    ENTRY_NAME
        + if item.detail.is_some() {
            ENTRY_DETAIL
        } else {
            0.0
        }
        + ENTRY_GAP
}

/// `.sheet` of mockup 4: audio and subtitle columns, the active entry white with a dot, the
/// entry under the mouse brighter, each entry a click that selects it.
fn tracks_panel(p: &mut Page, state: &UiState, data: &UiData, measure: &mut Measure) {
    let mut columns: Vec<(&str, &[TrackItem], bool)> = Vec::new();
    if !data.audio.is_empty() {
        columns.push(("Áudio", &data.audio, true));
    }
    // Only "Sem legenda" means the file has no subtitles to choose.
    if data.subtitles.iter().any(|t| t.id.is_some()) {
        columns.push(("Legenda", &data.subtitles, false));
    }
    if columns.is_empty() {
        return;
    }
    let natural = columns
        .iter()
        .map(|(_, items, _)| SHEET_HEAD + items.iter().map(entry_height).sum::<f32>())
        .fold(0.0, f32::max);
    // A list taller than the room is set smaller, all of it alike.
    let k = (SHEET_ROOM / natural).min(1.0);
    let unit = p.scale * k;
    let d = |design: f32| design * unit;
    // `top: 50%; transform: translateY(-54%)`, which Chrome lands on a whole pixel.
    let top = p.v((720.0 - 0.54 * natural * k).round());
    let span = columns.len() as f32 * SHEET_COLUMN + (columns.len() - 1) as f32 * SHEET_GAP;
    // A screen narrower than 16:9 narrows the columns and their gap, keeping the dots of the
    // first column 70 px in from the edge.
    let kx = ((p.width - 2.0 * p.v(70.0)) / p.v(span)).min(1.0);
    let (column, gap) = (p.v(SHEET_COLUMN) * kx, p.v(SHEET_GAP) * kx);
    let mut left = (p.width - p.v(span) * kx) / 2.0;
    let sheet = p.rect(
        left - p.v(60.0),
        top,
        left + p.v(span) * kx,
        top + d(natural),
    );
    p.hits.push(HitRect {
        rect: sheet,
        action: Action::Inside,
    });
    let hover = state.hover;
    for (head, items, audio) in columns {
        let style = p.style(38.0 * k, 400.0, white(DIM)).italic();
        // `padding-left: 2px`.
        p.text(
            style,
            head,
            left + p.v(2.0),
            top + d(baseline_in(0.0, 38.0, 38.0)),
            0.0,
        );
        let mut y = top + d(SHEET_HEAD);
        for item in items {
            let height = d(entry_height(item));
            let action = if audio {
                item.id.map(Action::Audio)
            } else {
                Some(Action::Subtitle(item.id))
            };
            let area = HitRect {
                rect: p.rect(
                    left - p.v(60.0),
                    y - d(ENTRY_GAP / 2.0),
                    left + column,
                    y + height - d(ENTRY_GAP / 2.0),
                ),
                action: action.unwrap_or(Action::Inside),
            };
            let hovered = hover.is_some_and(|(x, y)| area.contains(x, y));
            let (name_alpha, detail_alpha) = if item.active {
                (1.0, DIM)
            } else if hovered {
                (DIM, SOFT)
            } else {
                (FAINT, FAINT)
            };
            if item.active {
                // `.it.act::before`: an 18 px dot 50 px left of the entry, 38 px down.
                let dot = p.rect(
                    left - p.v(50.0),
                    y + d(38.0),
                    left - p.v(50.0) + d(18.0),
                    y + d(38.0) + d(18.0),
                );
                p.shape(Shape::solid(dot, dot.h as f32 / 2.0, white(1.0)));
            }
            let name_style = p.style(84.0 * k, 350.0, white(name_alpha)).opsz(72.0);
            let name = fit(&item.name, &name_style, column, measure);
            p.text(
                name_style,
                &name,
                left,
                y + d(baseline_in(0.0, ENTRY_NAME, 84.0)),
                0.0,
            );
            if let Some(detail) = &item.detail {
                let style = p.style(34.0 * k, 400.0, white(detail_alpha));
                let detail = fit(detail, &style, column, measure);
                let baseline = ENTRY_NAME + baseline_in(6.0, 34.0 * 1.3, 34.0);
                p.text(style, &detail, left, y + d(baseline), 0.0);
            }
            if action.is_some() {
                p.hits.push(area);
            }
            y += height;
        }
        left += column + gap;
    }
}

/// `.spec` of mockup 5: labels right-aligned in a 300 px column, values in a 1100 px column
/// 64 px to the right, rows 26 px above and below with a faint rule on top of all but the first.
fn info_panel(p: &mut Page, rows: &[InfoRow], measure: &mut Measure) {
    if rows.is_empty() {
        return;
    }
    const LABEL: f32 = 300.0;
    const GAP: f32 = 64.0;
    const VALUE: f32 = 1100.0;
    const PAD: f32 = 26.0;
    const LINE: f32 = 56.0;
    // `small`: 4 px margin, then lines of a 34 px font on a 1.4 line.
    const SMALL_GAP: f32 = 4.0;
    const SMALL_LINE: f32 = 34.0 * 1.4;
    let label_style = p.style(34.0, 400.0, white(DIM)).italic();
    let value_style = p.style(46.0, 400.0, white(1.0));
    let detail_style = p.style(34.0, 400.0, white(DIM));
    // A detail wider than its column wraps, as the block `small` does, but between its parts.
    let details: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.detail.as_deref().map_or(Vec::new(), |d| {
                wrap_parts(d, " · ", &detail_style, p.v(VALUE), measure)
            })
        })
        .collect();
    let row_height = |i: usize, lines: usize| {
        let rule = if i == 0 { 0.0 } else { 1.0 };
        let small = if lines == 0 {
            0.0
        } else {
            SMALL_GAP + SMALL_LINE * lines as f32
        };
        rule + PAD + LINE + small + PAD
    };
    let total: f32 = details
        .iter()
        .enumerate()
        .map(|(i, d)| row_height(i, d.len()))
        .sum();
    // `left: 50%; top: 50%; transform: translate(-50%, -52%)`.
    let left = (p.width - p.v(LABEL + GAP + VALUE)) / 2.0;
    // Chrome lands the translated grid on a whole pixel.
    let mut y = p.v((720.0 - 0.52 * total).round());
    let grid = p.rect(left, y, left + p.v(LABEL + GAP + VALUE), y + p.v(total));
    p.hits.push(HitRect {
        rect: grid,
        action: Action::Inside,
    });
    let label_right = left + p.v(LABEL);
    let value_left = label_right + p.v(GAP);
    for (i, (row, detail)) in rows.iter().zip(&details).enumerate() {
        let mut line = y + p.v(PAD);
        if i > 0 {
            let rule = p.v(1.0).max(1.0);
            p.fill(left, y, label_right, y + rule, white(0.16));
            p.fill(
                value_left,
                y,
                value_left + p.v(VALUE),
                y + rule,
                white(0.16),
            );
            line += p.v(1.0);
        }
        let label = fit(&row.label, &label_style, p.v(LABEL), measure);
        let x = label_right - measure(&label_style, &label, 0.0);
        p.text(
            label_style,
            &label,
            x,
            line + p.v(baseline_in(0.0, LINE, 34.0)),
            0.0,
        );
        let value = fit(&row.value, &value_style, p.v(VALUE), measure);
        p.text(
            value_style,
            &value,
            value_left,
            line + p.v(baseline_in(0.0, LINE, 46.0)),
            0.0,
        );
        for (n, text) in detail.iter().enumerate() {
            let top = LINE + SMALL_GAP + SMALL_LINE * n as f32;
            let baseline = baseline_in(top, SMALL_LINE, 34.0);
            p.text(detail_style, text, value_left, line + p.v(baseline), 0.0);
        }
        y += p.v(row_height(i, detail.len()));
    }
}

/// `text` in lines no wider than `room`, broken between its `separator`-joined parts; a part
/// wider than the room alone is cut with an ellipsis.
fn wrap_parts(
    text: &str,
    separator: &str,
    style: &TextStyle,
    room: f32,
    measure: &mut Measure,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for part in text.split(separator) {
        let joined = if current.is_empty() {
            part.to_owned()
        } else {
            format!("{current}{separator}{part}")
        };
        if current.is_empty() || measure(style, &joined, 0.0) <= room {
            current = joined;
        } else {
            lines.push(fit(&current, style, room, measure));
            current = part.to_owned();
        }
    }
    if !current.is_empty() {
        lines.push(fit(&current, style, room, measure));
    }
    lines
}

/// Measures of `.cfg` (mockup 7), on the 1440 page: two 1030 px columns 140 px apart; an
/// `h2` is a 36 px line with 14 px under it and 64 px over all but the first; an `.op` row
/// is a 1 px rule, 22 px, a 44 px name on a 1.1 line and 22 px.
const CFG_COLUMN: f32 = 1030.0;
const CFG_GAP: f32 = 140.0;
const CFG_HEAD: f32 = 36.0 + 14.0;
const CFG_SECTION: f32 = 64.0;
const CFG_ROW: f32 = 1.0 + 22.0 + 44.0 * 1.1 + 22.0;
/// `.op .v`: 34 px choices 34 px apart; the active one has a 12 px dot 14 px before it.
const CFG_CHOICE_GAP: f32 = 34.0;
const CFG_DOT: f32 = 12.0;
const CFG_DOT_GAP: f32 = 14.0;

/// One row of the settings panel: what it sets, its name and the small note after it.
struct SettingRow {
    key: Key,
    name: &'static str,
    note: Option<&'static str>,
}

const fn row(key: Key, name: &'static str) -> SettingRow {
    SettingRow {
        key,
        name,
        note: None,
    }
}

/// The two columns of mockup 7: sections of rows.
const CFG_COLUMNS: [[(&str, &[SettingRow]); 2]; 2] = [
    [
        (
            "Idiomas",
            &[
                row(Key::AudioLang, "Áudio preferido"),
                row(Key::SubLang, "Legenda preferida"),
            ],
        ),
        (
            "Imagem",
            &[
                row(Key::ImageQuality, "Qualidade de imagem"),
                row(Key::ImageDeband, "Restauração"),
                row(Key::Hwdec, "Decodificar pela placa"),
            ],
        ),
    ],
    [
        (
            "Legenda",
            &[
                SettingRow {
                    key: Key::SubSize,
                    name: "Tamanho",
                    note: Some("SRT"),
                },
                row(Key::SubPosition, "Posição"),
            ],
        ),
        (
            "Reprodução",
            &[
                row(Key::AutoplayNext, "Próximo episódio automático"),
                row(Key::Resume, "Retomar de onde parou"),
            ],
        ),
    ],
];

/// The words of `key`'s choices, in the order of [`crate::settings::Settings::active`].
pub fn choice_names(key: Key) -> &'static [&'static str] {
    match key {
        Key::AudioLang | Key::SubLang => &[],
        Key::ImageQuality => &["Ligada", "Desligada"],
        Key::ImageDeband => &["Completa", "Só faixas", "Desligada"],
        Key::ImageClean
        | Key::ImageDering
        | Key::ImageDenoise
        | Key::ImageGrainGuard
        | Key::ImageEdgeUpscale
        | Key::ImageGrain
        | Key::ImageChromaGuided
        | Key::Resume => &["Ligado", "Desligado"],
        Key::Hwdec => &["Automático", "Nunca"],
        Key::CadenceDedup => &["Automático", "Desligado"],
        Key::SubSize => &["Pequeno", "Médio", "Grande"],
        Key::SubPosition => &["Embaixo", "Em cima"],
        Key::AutoplayNext => &["Ligado · 10 s", "Desligado"],
        Key::Pacing => &["Automático", "Mais próximo"],
        Key::Interp => &["Desligada", "Leve", "Câmera", "Completa"],
        Key::ImageNeural => &["Desligada", "Automática", "Anime", "Filme"],
    }
}

/// `.cfg` of mockup 7: the settings in two columns of sections, each row its name at the
/// left and its choices at the right, the active one white with a dot; the language rows
/// list the preferred languages in order. A click on a choice picks it, on the active one or
/// on the row's name moves to the next; a click on a language puts it first.
fn settings_panel(p: &mut Page, state: &UiState, view: &SettingsView, measure: &mut Measure) {
    let height = |sections: &[(&str, &[SettingRow])]| {
        sections
            .iter()
            .enumerate()
            .map(|(i, (_, rows))| {
                (if i > 0 { CFG_SECTION } else { 0.0 }) + CFG_HEAD + rows.len() as f32 * CFG_ROW
            })
            .sum::<f32>()
    };
    let natural = CFG_COLUMNS.iter().map(|c| height(c)).fold(0.0, f32::max);
    let span = 2.0 * CFG_COLUMN + CFG_GAP;
    // A screen narrower than 16:9 sets the whole panel smaller, keeping 70 px at the sides.
    let k = ((p.width - 2.0 * p.v(70.0)) / p.v(span)).min(1.0);
    let scale = p.scale;
    let d = |design: f32| design * scale * k;
    // `top: 50%; transform: translateY(-55%)`, which Chrome lands on a whole pixel.
    let top = p.v((720.0 - 0.55 * natural * k).round());
    let mut left = (p.width - d(span)) / 2.0;
    let sheet = p.rect(left, top, left + d(span), top + d(natural));
    p.hits.push(HitRect {
        rect: sheet,
        action: Action::Inside,
    });
    for sections in &CFG_COLUMNS {
        let right = left + d(CFG_COLUMN);
        let mut y = top;
        for (i, (head, rows)) in sections.iter().enumerate() {
            if i > 0 {
                y += d(CFG_SECTION);
            }
            let style = p.style(36.0 * k, 400.0, white(DIM)).italic();
            // `margin-left: 2px`.
            p.text(
                style,
                head,
                left + d(2.0),
                y + d(baseline_in(0.0, 36.0, 36.0)),
                0.0,
            );
            y += d(CFG_HEAD);
            for row in rows.iter() {
                setting_row(p, state, view, row, (left, right, y), k, measure);
                y += d(CFG_ROW);
            }
        }
        left = right + d(CFG_GAP);
    }
}

/// One `.op` row whose top (its rule) is at `y`, between `left` and `right`.
fn setting_row(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    row: &SettingRow,
    (left, right, y): (f32, f32, f32),
    k: f32,
    measure: &mut Measure,
) {
    let scale = p.scale;
    let d = |design: f32| design * scale * k;
    let rule = d(1.0).max(1.0);
    p.fill(left, y, right, y + rule, white(0.16));
    let bottom = y + d(CFG_ROW);
    // `.op` aligns the name and the choices on one baseline in the 1.1 line of the name.
    let baseline = y + d(1.0 + 22.0 + baseline_in(0.0, 44.0 * 1.1, 44.0));
    let name_style = p.style(44.0 * k, 400.0, white(1.0)).opsz(72.0);
    p.text(name_style, row.name, left, baseline, 0.0);
    let mut name_right = left + measure(&name_style, row.name, 0.0);
    if let Some(note) = row.note {
        // `.k small`: 26 px, 14 px after the name, tracked by 0.04 em; it inherits the
        // name's `font-variation-settings`, so the optical size stays 72.
        let style = p.style(26.0 * k, 400.0, white(SOFT)).opsz(72.0);
        let tracking = d(0.04 * 26.0);
        let x = name_right + d(14.0);
        p.text(style, note, x, baseline, tracking);
        name_right = x + measure(&style, note, tracking);
    }
    let hovered = |rect: Rect| {
        state.hover.is_some_and(|(x, y)| {
            HitRect {
                rect,
                action: Action::Inside,
            }
            .contains(x, y)
        })
    };
    let gap = d(CFG_CHOICE_GAP);
    let area = |p: &Page, x0: f32, x1: f32| p.rect(x0 - gap / 2.0, y, x1 + gap / 2.0, bottom);
    match row.key {
        Key::AudioLang | Key::SubLang => {
            let languages = if row.key == Key::AudioLang {
                &view.audio
            } else {
                &view.subtitle
            };
            language_choices(
                p,
                row.key,
                languages,
                (name_right, right, y, bottom),
                k,
                measure,
            );
        }
        key => {
            let names = choice_names(key);
            let active = view.values.active(key);
            let style = |p: &Page, alpha: f32| p.style(34.0 * k, 400.0, white(alpha));
            let widths: Vec<f32> = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let mark = if i == active {
                        d(CFG_DOT + CFG_DOT_GAP)
                    } else {
                        0.0
                    };
                    mark + measure(&style(p, 1.0), name, 0.0)
                })
                .collect();
            let total = widths.iter().sum::<f32>() + gap * (names.len() - 1) as f32;
            let mut x = right - total;
            for (i, (name, width)) in names.iter().zip(&widths).enumerate() {
                let rect = area(p, x, x + width);
                if i == active {
                    // `span.act::before`: the dot is the inline-flex box's first item, so the
                    // box sits on the dot's bottom edge and the word 2 px lower; the dot is
                    // then lifted 3 px.
                    let dot = p.rect(
                        x,
                        baseline - d(15.0),
                        x + d(CFG_DOT),
                        baseline - d(15.0) + d(CFG_DOT),
                    );
                    p.shape(Shape::solid(dot, dot.h as f32 / 2.0, white(1.0)));
                    let at = x + d(CFG_DOT + CFG_DOT_GAP);
                    p.text(style(p, 1.0), name, at, baseline + d(2.0), 0.0);
                } else {
                    let alpha = if hovered(rect) { SOFT } else { FAINT };
                    p.text(style(p, alpha), name, x, baseline, 0.0);
                }
                p.hits.push(HitRect {
                    rect,
                    action: Action::Setting(key, Some(i as u8)),
                });
                x += width + gap;
            }
            let name_area = p.rect(left, y, name_right, bottom);
            p.hits.push(HitRect {
                rect: name_area,
                action: Action::Setting(key, None),
            });
        }
    }
}

/// `.v.ord`: the preferred languages numbered in order, the file's other languages after
/// them, faint and unnumbered; set right-aligned after `name_right`, smaller if they would
/// not fit.
fn language_choices(
    p: &mut Page,
    key: Key,
    languages: &[LanguageChoice],
    (name_right, right, top, bottom): (f32, f32, f32, f32),
    k: f32,
    measure: &mut Measure,
) {
    if languages.is_empty() {
        return;
    }
    let scale = p.scale;
    let baseline = top + (1.0 + 22.0 + baseline_in(0.0, 44.0 * 1.1, 44.0)) * scale * k;
    let widths = |p: &Page, k: f32, measure: &mut Measure| -> Vec<(f32, f32)> {
        let name = p.style(34.0 * k, 400.0, white(1.0));
        let sup = p.style(22.0 * k, 400.0, white(SOFT));
        let mut rank = 0;
        languages
            .iter()
            .map(|l| {
                let mark = if l.ranked {
                    rank += 1;
                    measure(&sup, &rank.to_string(), 0.0) + 8.0 * scale * k
                } else {
                    0.0
                };
                (mark, measure(&name, &l.name, 0.0))
            })
            .collect()
    };
    let total = |w: &[(f32, f32)], k: f32| {
        w.iter().map(|(a, b)| a + b).sum::<f32>()
            + CFG_CHOICE_GAP * scale * k * (w.len() - 1) as f32
    };
    // Keep the 40 px `.op` gap from the name.
    let room = right - name_right - 40.0 * scale * k;
    let mut k = k;
    let mut w = widths(p, k, measure);
    let natural = total(&w, k);
    if natural > room && room > 0.0 {
        k *= room / natural;
        w = widths(p, k, measure);
    }
    let d = |design: f32| design * scale * k;
    let gap = d(CFG_CHOICE_GAP);
    let mut x = right - total(&w, k);
    let mut rank = 0;
    for (i, (language, (mark, width))) in languages.iter().zip(&w).enumerate() {
        if language.ranked {
            rank += 1;
            // `sup`: 22 px, 10 px over the baseline, 8 px before the name.
            let style = p.style(22.0 * k, 400.0, white(SOFT));
            p.text(style, &rank.to_string(), x, baseline - d(10.0), 0.0);
        }
        let alpha = if language.ranked { 1.0 } else { FAINT };
        let style = p.style(34.0 * k, 400.0, white(alpha));
        p.text(style, &language.name, x + mark, baseline, 0.0);
        let rect = p.rect(x - gap / 2.0, top, x + mark + width + gap / 2.0, bottom);
        p.hits.push(HitRect {
            rect,
            action: Action::Setting(key, Some(i as u8)),
        });
        x += mark + width + gap;
    }
}

/// `.next` of mockup 6: the next episode's number, "Próximo" over its title, and the
/// countdown line with the seconds left.
fn next_up(p: &mut Page, next: &NextUp, measure: &mut Measure) {
    let left = p.v(EDGE);
    let h = p.height;
    // `bottom: calc(var(--base) + 4px)`: the countdown is a 30 px line, 28 px under the row.
    // Sizes come from the styles, which keep the floors on a small window.
    let style = p.style(30.0, 450.0, white(1.0));
    let line = style.size.max(p.v(30.0));
    let cd_top = h - p.v(64.0) - line;
    let center = cd_top + line / 2.0;
    let line_right = left + p.v(400.0);
    let half = p.f(2.0, 1.5);
    let (top, bottom) = (center - half, center + half);
    p.fill(left, top, line_right, bottom, black(0.4));
    p.fill(left, top, line_right, bottom, white(0.3));
    let fraction = (next.remaining / super::data::COUNTDOWN.as_secs_f32()).clamp(0.0, 1.0);
    p.fill(left, top, left + p.v(400.0) * fraction, bottom, white(1.0));
    let seconds = next.remaining.ceil().max(0.0) as u32;
    p.text(
        style,
        &seconds.to_string(),
        line_right + p.f(18.0, 6.0),
        cd_top + baseline_in(0.0, line, style.size),
        0.0,
    );
    // `.row`, last baselines aligned: the number's 0.9 line hangs 20.4 px under its baseline,
    // deeper than the title's, so the shared baseline is 20.4 px over the row's bottom.
    let number_style = p.style(96.0, 360.0, white(1.0)).opsz(72.0);
    let label = p.style(28.0, 500.0, white(1.0)).italic();
    let title_style = p.style(56.0, 400.0, white(1.0)).opsz(72.0);
    let (n, l, t) = (number_style.size, label.size * 1.2, title_style.size);
    let row_bottom = cd_top - p.v(28.0);
    let number_below = n * 0.9 - baseline_in(0.0, n * 0.9, n);
    let title_baseline = l + p.v(2.0) + baseline_in(0.0, t, t);
    let title_below = l + p.v(2.0) + t - title_baseline;
    let below = if next.episode.numero.is_some() {
        number_below.max(title_below)
    } else {
        title_below
    };
    let baseline = row_bottom - below;
    let mut x = left;
    if let Some(number) = next.episode.numero {
        let tracking = -0.02 * n;
        let text = number.to_string();
        p.text(number_style, &text, x, baseline, tracking);
        x += measure(&number_style, &text, tracking) + p.f(30.0, 8.0);
    }
    let stack_top = baseline - title_baseline;
    p.text(
        label,
        "Próximo",
        x,
        stack_top + baseline_in(0.0, l, label.size),
        0.0,
    );
    let e = &next.episode;
    let title = e
        .titulo
        .as_deref()
        .or(e.serie.as_deref())
        .unwrap_or_default();
    let title = fit(title, &title_style, p.width / 2.0 - x, measure);
    p.text(title_style, &title, x, baseline, 0.0);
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
            ..Default::default()
        }
    }

    /// The state of a frame while the mouse moved recently.
    fn shown() -> UiState {
        UiState {
            visible_until: Some(std::time::Instant::now()),
            ..Default::default()
        }
    }

    fn center(hits: &[HitRect], action: Action) -> (f32, f32) {
        let r = hits.iter().find(|h| h.action == action).unwrap().rect;
        (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
    }

    #[test]
    fn every_button_and_the_line_answer_at_their_place_and_nothing_elsewhere() {
        let (_, hits) = layout(&shown(), &data(), (2560, 1440), &mut fixed);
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
        let big = layout(&shown(), &data(), (2560, 1440), &mut fixed).1;
        for (width, height) in [(1920, 1080), (3840, 2160)] {
            let scale = height as f32 / 1440.0;
            let small = layout(&shown(), &data(), (width, height), &mut fixed).1;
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
            let (items, _) = layout(&shown(), &data(), (width, height), &mut fixed);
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
        let mut state = shown();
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
    fn the_hover_label_at_the_end_of_the_line_stays_clear_of_the_time() {
        let shown_texts = |hover: Option<(f32, f32)>| {
            let mut state = shown();
            state.hover = hover;
            let (items, _) = layout(&state, &data(), (2560, 1440), &mut fixed);
            items
                .into_iter()
                .filter_map(|i| match i {
                    DrawItem::Text { text, x, style, .. } => {
                        Some((text.clone(), x, x + fixed(&style, &text, 0.0)))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let plain = shown_texts(None);
        let time_left = plain
            .iter()
            .filter(|t| t.0 == "10:55" || t.0.starts_with("/ ") || t.0.contains("termina"))
            .map(|t| t.1)
            .fold(f32::MAX, f32::min);
        for x in [2559.0, 2400.0, 2000.0] {
            let label: Vec<_> = shown_texts(Some((x, 1430.0)))
                .into_iter()
                .filter(|t| !plain.contains(t))
                .collect();
            assert!(!label.is_empty());
            // The text, its 16 px padding and 16 px of air end before the time begins.
            for (text, _, right) in &label {
                assert!(
                    right + 32.0 <= time_left + 0.01,
                    "{text} {right} {time_left}"
                );
            }
        }
    }

    #[test]
    fn a_setting_that_did_not_take_says_so_on_the_line_of_the_failed_save() {
        let (mut state, data, _) = crate::ui::Screen::Config.fixture((2560, 1440)).unwrap();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        state.notice = Some((Notice::NotApplied, far));
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        let line = texts(&items)
            .into_iter()
            .find(|r| r.0 == "Configuração não aplicada")
            .unwrap();
        assert_eq!(line.2, 1250);
    }

    #[test]
    fn pause_shows_the_play_icon_and_dims_the_picture() {
        let mut paused = data();
        paused.paused = true;
        let (items, _) = layout(&shown(), &paused, (2560, 1440), &mut fixed);
        assert!(matches!(&items[0], DrawItem::Shape(s) if s.rect.w == 2560 && s.rect.h == 1440));
        assert!(
            items
                .iter()
                .any(|i| matches!(i, DrawItem::Icon { path, .. } if *path == icons::PLAY))
        );
        let (items, _) = layout(&shown(), &data(), (2560, 1440), &mut fixed);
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
        let (items, _) = layout(&shown(), &raw, (2560, 1440), &mut fixed);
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

    fn texts(items: &[DrawItem]) -> Vec<(String, f32, i32, u32)> {
        items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Text {
                    text,
                    x,
                    baseline,
                    style,
                    ..
                } => Some((text.clone(), *x, *baseline, style.color)),
                _ => None,
            })
            .collect()
    }

    fn with_tracks() -> UiData {
        let (_, mut data, _) = crate::ui::Screen::Faixas.fixture((2560, 1440)).unwrap();
        data.position = 312.0;
        data
    }

    fn tracks_state(hover: Option<(f32, f32)>) -> UiState {
        UiState {
            panel: Panel::Tracks,
            hover,
            ..Default::default()
        }
    }

    #[test]
    fn the_tracks_panel_lists_each_entry_with_its_click_and_marks_the_active_one() {
        let data = with_tracks();
        let (items, hits) = layout(&tracks_state(None), &data, (2560, 1440), &mut fixed);
        let entries = [
            Action::Audio(1),
            Action::Audio(2),
            Action::Subtitle(Some(3)),
            Action::Subtitle(Some(4)),
            Action::Subtitle(None),
        ];
        // Every entry answers at its own center, audio on the left, subtitles on the right,
        // each column top to bottom.
        let mut seen = Vec::new();
        for action in entries {
            let (x, y) = center(&hits, action);
            assert_eq!(hit(&hits, x, y).map(|h| h.action), Some(action));
            seen.push((x, y));
        }
        assert!(seen[0].0 < 1280.0 && seen[2].0 > 1280.0);
        assert!(seen[0].1 < seen[1].1);
        assert!(seen[2].1 < seen[3].1 && seen[3].1 < seen[4].1);
        // Entry areas never overlap: each point answers one entry.
        for (i, a) in entries.iter().enumerate() {
            let ra = hits.iter().find(|h| h.action == *a).unwrap().rect;
            for b in &entries[i + 1..] {
                let rb = hits.iter().find(|h| h.action == *b).unwrap().rect;
                let apart = ra.x + ra.w as i32 <= rb.x
                    || rb.x + rb.w as i32 <= ra.x
                    || ra.y + ra.h as i32 <= rb.y
                    || rb.y + rb.h as i32 <= ra.y;
                assert!(apart, "{a:?} {ra:?} overlaps {b:?} {rb:?}");
            }
        }
        // Outside the sheet a click closes the panel; the controls still answer.
        assert_eq!(
            hit(&hits, 100.0, 700.0).map(|h| h.action),
            Some(Action::ClosePanel)
        );
        assert_eq!(
            hit(&hits, 1280.0, 300.0).map(|h| h.action),
            Some(Action::ClosePanel)
        );
        let (x, y) = center(&hits, Action::Tracks);
        assert_eq!(hit(&hits, x, y).map(|h| h.action), Some(Action::Tracks));
        // Names and details as in mockup 4; active names white, the others faint.
        let t = texts(&items);
        let color = |text: &str, nth: usize| {
            t.iter()
                .filter(|(s, ..)| s == text)
                .nth(nth)
                .unwrap_or_else(|| panic!("{text} {nth}: {t:?}"))
                .3
        };
        for head in ["Áudio", "Legenda", "Álamo AC3 2.0", "Dekinai · ASS"] {
            assert!(t.iter().any(|(s, ..)| s == head), "{head}");
        }
        assert_eq!(color("Português", 0), white(1.0));
        assert_eq!(color("Português", 1), white(1.0));
        assert_eq!(color("Japonês", 0), white(FAINT));
        assert_eq!(color("Sem legenda", 0), white(FAINT));
        // The clock leaves the corner while a panel is open (mockups 4 and 5).
        assert!(!t.iter().any(|(s, ..)| s.contains("termina")));
        // One dot, beside the active audio and the active subtitle.
        let dots: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Shape(s) if s.rect.w == 18 && s.rect.h == 18 => Some(s.rect),
                _ => None,
            })
            .collect();
        assert_eq!(dots.len(), 2, "{dots:?}");
        for (dot, action) in dots
            .iter()
            .zip([Action::Audio(1), Action::Subtitle(Some(3))])
        {
            let entry = hits.iter().find(|h| h.action == action).unwrap().rect;
            assert!(dot.y > entry.y && dot.y + 18 < entry.y + entry.h as i32);
        }
    }

    #[test]
    fn the_entry_under_the_mouse_brightens_and_the_mark_follows_the_active_track() {
        let mut data = with_tracks();
        let hits = layout(&tracks_state(None), &data, (2560, 1440), &mut fixed).1;
        let japanese = center(&hits, Action::Audio(2));
        let (items, _) = layout(
            &tracks_state(Some(japanese)),
            &data,
            (2560, 1440),
            &mut fixed,
        );
        let t = texts(&items);
        let japonês = t.iter().find(|(s, ..)| s == "Japonês").unwrap();
        assert_eq!(japonês.3, white(DIM));
        // The other faint entries stay faint.
        let ingles = t.iter().find(|(s, ..)| s == "Inglês").unwrap();
        assert_eq!(ingles.3, white(FAINT));
        // After the click the player marks Japanese active.
        data.audio[0].active = false;
        data.audio[1].active = true;
        let t = texts(&layout(&tracks_state(None), &data, (2560, 1440), &mut fixed).0);
        assert_eq!(
            t.iter().find(|(s, ..)| s == "Japonês").unwrap().3,
            white(1.0)
        );
        assert_eq!(
            t.iter().find(|(s, ..)| s == "Português").unwrap().3,
            white(FAINT)
        );
    }

    #[test]
    fn a_long_list_shrinks_into_the_room_between_the_corners() {
        let mut data = with_tracks();
        data.subtitles = (0..12)
            .map(|i| TrackItem {
                id: Some(10 + i),
                name: format!("Legenda {i}"),
                detail: Some("ASS".into()),
                active: i == 0,
            })
            .collect();
        let (_, hits) = layout(&tracks_state(None), &data, (2560, 1440), &mut fixed);
        let entries: Vec<_> = hits
            .iter()
            .filter(|h| matches!(h.action, Action::Subtitle(_)))
            .collect();
        assert_eq!(entries.len(), 12);
        let top = entries.iter().map(|h| h.rect.y).min().unwrap();
        let bottom = entries
            .iter()
            .map(|h| h.rect.y + h.rect.h as i32)
            .max()
            .unwrap();
        assert!(top >= 150 && bottom <= 1290, "{top}..{bottom}");
    }

    #[test]
    fn the_information_panel_aligns_labels_right_and_values_left() {
        let (state, data, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let find = |text: &str| t.iter().find(|(s, ..)| s == text).unwrap().clone();
        let labels = ["Arquivo", "Vídeo", "Áudio", "Legenda", "Tela"];
        let values = [
            "Bokurano 18 - Realidade.mkv",
            "H.264 High 10",
            "AC-3 2.0",
            "ASS",
            "2560×1440",
        ];
        let mut last = 0;
        for (label, value) in labels.into_iter().zip(values) {
            let (l, v) = (find(label), find(value));
            // Labels end on the 300 px column's right edge, 548 + 300.
            let style = TextStyle::new(34.0, 400.0, 0);
            assert!(
                (l.1 + fixed(&style, label, 0.0) - 848.0).abs() < 0.5,
                "{label}"
            );
            assert_eq!(v.1, 912.0, "{value}");
            assert!(v.2 > last);
            last = v.2;
        }
        assert!(find("524 MB · 23:17").2 > find("Bokurano 18 - Realidade.mkv").2);
        // A faint rule over every row but the first, in both columns.
        let rules = items
            .iter()
            .filter(
                |i| matches!(i, DrawItem::Shape(s) if s.rect.h == 1 && s.color_a == white(0.16)),
            )
            .count();
        assert_eq!(rules, 2 * (labels.len() - 1));
        assert_eq!(
            hit(&hits, 1280.0, 720.0).map(|h| h.action),
            Some(Action::Inside)
        );
        assert_eq!(
            hit(&hits, 200.0, 720.0).map(|h| h.action),
            Some(Action::ClosePanel)
        );
        let (x, y) = center(&hits, Action::Info);
        assert_eq!(hit(&hits, x, y).map(|h| h.action), Some(Action::Info));
    }

    #[test]
    fn the_settings_panel_puts_each_choice_under_its_click_with_the_mockup_rules() {
        let (state, data, _) = crate::ui::Screen::Config.fixture((2560, 1440)).unwrap();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let at = |name: &str| t.iter().find(|r| r.0 == name).unwrap().clone();
        // Columns at 180 and 1350, rows 93.4 px apart from the first rule at 423.
        assert_eq!(at("Idiomas").1, 182.0);
        assert_eq!(at("Idiomas").2, 399);
        assert_eq!(at("Legenda").1, 1352.0);
        assert_eq!(at("Áudio preferido").2, 480);
        assert_eq!(at("Qualidade de imagem").2, 781);
        assert_eq!((at("Tamanho").1, at("Tamanho").2), (1350.0, 480));
        let rules: Vec<i32> = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Shape(s) if s.rect.h == 1 && s.rect.w == 1030 => Some(s.rect.y),
                _ => None,
            })
            .collect();
        assert_eq!(rules, [423, 516, 724, 817, 911, 423, 516, 724, 817]);
        // The active choice is white, 2 px under the row's baseline, after a 12 px dot; the
        // others are faint; the last choice ends at the column's right edge.
        let ligada = at("Ligada");
        assert_eq!((ligada.2, ligada.3), (783, white(1.0)));
        let desligada = at("Desligada");
        assert_eq!((desligada.2, desligada.3), (781, white(FAINT)));
        let width = desligada.0.chars().count() as f32 * 17.0;
        assert!((desligada.1 + width - 1210.0).abs() < 0.01);
        assert!(items.iter().any(|i| matches!(i, DrawItem::Shape(s)
            if s.rect.w == 12 && s.rect.h == 12 && s.rect.y == 766
                && s.rect.x as f32 == ligada.1 - 26.0)));
        // Languages: numbered, in order, all white.
        let names: Vec<_> = t
            .iter()
            .filter(|r| r.2 == 480 && r.1 > 600.0 && r.1 < 1210.0)
            .map(|r| r.0.as_str())
            .collect();
        assert_eq!(names, ["Japonês", "Português", "Inglês"]);
        assert_eq!(at("1").2, 470);
        // Every choice answers at its center, and between them the panel keeps the click.
        let center = |action: Action| {
            let r = hits.iter().rev().find(|h| h.action == action).unwrap().rect;
            (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
        };
        for action in [
            Action::Setting(Key::AudioLang, Some(1)),
            Action::Setting(Key::SubLang, Some(0)),
            Action::Setting(Key::ImageQuality, Some(1)),
            Action::Setting(Key::ImageDeband, Some(0)),
            Action::Setting(Key::Hwdec, Some(1)),
            Action::Setting(Key::SubSize, Some(2)),
            Action::Setting(Key::SubPosition, Some(1)),
            Action::Setting(Key::AutoplayNext, Some(1)),
            Action::Setting(Key::Resume, Some(0)),
            Action::Setting(Key::Resume, None),
            Action::Settings,
        ] {
            let (x, y) = center(action);
            assert_eq!(
                hit(&hits, x, y).map(|h| h.action),
                Some(action),
                "{action:?}"
            );
        }
        assert_eq!(
            hit(&hits, 1280.0, 600.0).map(|h| h.action),
            Some(Action::Inside)
        );
        assert_eq!(
            hit(&hits, 1280.0, 200.0).map(|h| h.action),
            Some(Action::ClosePanel)
        );
        // The veil, the gear underlined, and the clock gone as under the other panels.
        assert!(matches!(&items[0], DrawItem::Shape(s) if s.rect.w == 2560 && s.rect.h == 1440));
        assert!(!t.iter().any(|r| r.0.contains("termina")));
    }

    #[test]
    fn the_choice_under_the_mouse_brightens_and_other_languages_follow_faint() {
        let (mut state, mut data, _) = crate::ui::Screen::Config.fixture((2560, 1440)).unwrap();
        let (_, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let r = hits
            .iter()
            .find(|h| h.action == Action::Setting(Key::Hwdec, Some(1)))
            .unwrap()
            .rect;
        state.hover = Some((r.x as f32 + 5.0, r.y as f32 + 5.0));
        let view = data.settings.as_mut().unwrap();
        view.subtitle.push(LanguageChoice {
            code: "spa".into(),
            name: "Espanhol".into(),
            ranked: false,
        });
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let color = |name: &str| t.iter().find(|r| r.0 == name).unwrap().3;
        assert_eq!(color("Nunca"), white(SOFT));
        assert_eq!(color("Desligada"), white(FAINT));
        assert_eq!(color("Espanhol"), white(FAINT));
        // Only ranked languages get a number: "1" and "2" twice (audio has three).
        assert_eq!(t.iter().filter(|r| r.0 == "3").count(), 1);
        assert!(
            hits.iter()
                .any(|h| h.action == Action::Setting(Key::SubLang, Some(2)))
        );
    }

    #[test]
    fn a_failed_save_says_so_in_one_line_clear_of_the_panel_and_the_time() {
        let (mut state, data, _) = crate::ui::Screen::Config.fixture((2560, 1440)).unwrap();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        state.notice = Some((Notice::NotSaved, far));
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let line = t
            .iter()
            .find(|r| r.0 == "Configurações não salvas")
            .unwrap();
        assert_eq!(line.2, 1250);
        assert!((line.1 + 24.0 * 17.0 - 2464.0).abs() < 0.01);
        // Nothing of the panel or the time sits on that line.
        assert!(!t.iter().any(|r| r.2 > 1150 && r.2 < 1300 && r.0 != line.0));
    }

    #[test]
    fn the_settings_panel_fits_a_narrow_screen() {
        let (state, data, _) = crate::ui::Screen::Config.fixture((1280, 1024)).unwrap();
        let (items, hits) = layout(&state, &data, (1280, 1024), &mut fixed);
        for item in &items {
            if let DrawItem::Text { x, text, style, .. } = item {
                let right = x + fixed(style, text, 0.0);
                assert!(*x >= 0.0 && right <= 1280.5, "{text} {x} {right}");
            }
        }
        assert!(
            hits.iter()
                .any(|h| h.action == Action::Setting(Key::Resume, Some(1)) && h.rect.x < 1280)
        );
    }

    #[test]
    fn the_countdown_screen_draws_mockup_six_and_a_click_opens_the_next_episode() {
        let (state, data, _) = crate::ui::Screen::Proximo.fixture((2560, 1440)).unwrap();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let at = |name: &str| t.iter().find(|r| r.0 == name).unwrap().clone();
        assert_eq!((at("19").1, at("19").2), (96.0, 1298));
        assert_eq!(at("Mãe").2, 1298);
        assert_eq!(at("Próximo").2, 1244);
        assert_eq!(at("8").2, 1368);
        assert_eq!(at("23:05").2, 1374);
        // No episode corner, no controls and no clock: only the countdown and the time.
        assert!(
            !t.iter()
                .any(|r| r.0 == "Realidade" || r.0.contains("termina"))
        );
        assert!(!items.iter().any(|i| matches!(i, DrawItem::Icon { .. })));
        // The line: 400 px, 80 % white, 4 px tall at 1359.
        let fills: Vec<Rect> = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Shape(s) if s.rect.h == 4 && s.rect.x == 96 => Some(s.rect),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 3);
        assert_eq!((fills[0].y, fills[0].w, fills[2].w), (1359, 400, 320));
        assert_eq!(
            hit(&hits, 1280.0, 600.0).map(|h| h.action),
            Some(Action::NextEpisode)
        );
        assert_eq!(
            hit(&hits, 1280.0, 1439.0).map(|h| h.action),
            Some(Action::Seek)
        );
    }

    #[test]
    fn the_countdown_counts_whole_seconds_and_empties_its_line() {
        let (state, mut data, _) = crate::ui::Screen::Proximo.fixture((2560, 1440)).unwrap();
        let next = data.next.as_mut().unwrap();
        next.remaining = 0.25;
        next.episode.numero = None;
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        assert!(t.iter().any(|r| r.0 == "1" && r.2 == 1368));
        // Without a number the title starts at the edge.
        assert_eq!(t.iter().find(|r| r.0 == "Mãe").unwrap().1, 96.0);
        let line = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Shape(s) if s.rect.h == 4 && s.rect.x == 96 => Some(s.rect.w),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(line, [400, 400, 10]);
    }

    #[test]
    fn a_detail_wider_than_its_column_wraps_between_its_parts() {
        let (state, mut data, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        let before = texts(&layout(&state, &data, (2560, 1440), &mut fixed).0);
        let tela = |t: &[(String, f32, i32, u32)]| t.iter().find(|r| r.0 == "Tela").unwrap().2;
        data.info[1].detail = Some(
            "1280×720 · 23,976 quadros/s · 10 bits · BT.709 · decodificado no processador".into(),
        );
        let after = texts(&layout(&state, &data, (2560, 1440), &mut fixed).0);
        let lines: Vec<_> = after
            .iter()
            .filter(|r| r.1 == 912.0 && r.2 > 540 && r.2 < 700)
            .map(|r| (r.0.as_str(), r.2))
            .collect();
        assert_eq!(
            lines,
            [
                ("1280×720 · 23,976 quadros/s · 10 bits · BT.709", 583),
                ("decodificado no processador", 630),
            ],
            "{after:?}"
        );
        // The grid grows by one 47.6 px line, 52 % of it upward (`translate(-50%, -52%)`).
        assert!((22..=23).contains(&(tela(&after) - tela(&before))));
    }

    #[test]
    fn a_notice_stands_alone_at_the_right_edge() {
        let mut state = UiState {
            notice: Some((Notice::Volume, std::time::Instant::now())),
            ..Default::default()
        };
        let mut d = with_tracks();
        let (items, hits) = layout(&state, &d, (2560, 1440), &mut fixed);
        assert!(hits.is_empty(), "{hits:?}");
        let t = texts(&items);
        assert_eq!(t.len(), 1, "{t:?}");
        // "65" ends 36 px left of the gauge, its baseline at the 65 % tick (mockup 3).
        let style = TextStyle::new(112.0, 360.0, 0);
        assert!((t[0].1 + fixed(&style, "65", 0.0) - 2423.0).abs() < 0.5);
        assert_eq!(t[0].2, 660);
        assert!(
            items
                .iter()
                .any(|i| matches!(i, DrawItem::Icon { path, .. } if *path == icons::VOL))
        );
        d.muted = true;
        let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
        assert_eq!(t[0].0, "Mudo");
        for (notice, words) in [
            (Notice::Audio, ["Áudio", "Português"]),
            (Notice::Subtitle, ["Legenda", "Português"]),
        ] {
            state.notice = Some((notice, std::time::Instant::now()));
            let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
            let found: Vec<_> = t.iter().map(|(s, ..)| s.as_str()).collect();
            assert_eq!(found, words);
            // Right-aligned on the screen's edge less 96 px.
            for (text, x, _, color) in &t {
                let size = if *color == white(DIM) { 38.0 } else { 84.0 };
                let style = TextStyle::new(size, 400.0, 0);
                assert!(
                    (x + fixed(&style, text, 0.0) - 2464.0).abs() < 0.5,
                    "{text}"
                );
            }
        }
        d.subtitles
            .iter_mut()
            .for_each(|s| s.active = s.id.is_none());
        let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
        assert_eq!(t[1].0, "Sem legenda");
        state.notice = Some((Notice::Seek(-60), std::time::Instant::now()));
        let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, "\u{2212}1 min");
        // With the controls showing too, the notice is drawn over them.
        state.visible_until = Some(std::time::Instant::now());
        let (items, hits) = layout(&state, &d, (2560, 1440), &mut fixed);
        assert!(hits.iter().any(|h| h.action == Action::Seek));
        assert!(
            matches!(items.last(), Some(DrawItem::Text { text, .. }) if text == "\u{2212}1 min")
        );
    }
}
