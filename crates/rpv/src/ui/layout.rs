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

use std::borrow::Cow;

use super::data::{
    NextUp, Node, Notice, Panel, Pipeline, TrackItem, UiData, UiState, UpdateUi, time_text,
};
use super::draw::{
    GradientDir, Rect, SHAPE_SHADE, SHAPE_SMOOTH_CURVE, Shape, TextStyle, black, reversed, rgba,
    white,
};
use super::icons;
use super::text::{Msg, UiLang};
use crate::settings::Key;

/// Text colors of style.css: `--dim`, `--soft`, `--faint`.
pub(super) const DIM: f32 = 0.84;
pub(super) const SOFT: f32 = 0.72;
pub(super) const FAINT: f32 = 0.60;

/// Newsreader's ascent and descent (hhea and typo metrics, 1470 and 530 of 2000 units), so
/// CSS `line-height: normal` is one em.
pub(super) const ASCENT: f32 = 0.735;
pub(super) const DESCENT: f32 = 0.265;

/// Baseline of `size` text in a line box of `line` pixels starting at `top`, as Chrome sets it
/// in the mockups: whole-pixel ascent and descent, and the half leading rounded down. This
/// matched every row of mockups 4 and 5 to the pixel; the exact CSS formula drifted by one.
pub(super) fn baseline_in(top: f32, line: f32, size: f32) -> f32 {
    let (ascent, descent) = ((ASCENT * size).round(), (DESCENT * size).round());
    top + ((line - ascent - descent) / 2.0).floor() + ascent
}

/// Distance of the corner blocks from the screen edges (`--edge`).
pub(super) const EDGE: f32 = 96.0;
/// Baselines on the 1440 page, measured from Chrome's rendering of the mockups.
/// The row of the episode number, the status chips and the window's buttons.
const HEADER_ROW: f32 = 103.0;
/// What is out of the ordinary: a boosted volume, a warning, a forced setting.
pub(super) const AMBER: u32 = rgba(245, 194, 96, 1.0);
/// A white pill: a name over the picture that asks for nothing.
pub(super) const PILL: u32 = rgba(14, 15, 20, 0.78);
pub(super) const PILL_BORDER: u32 = white(0.45);
const SERIES_BASELINE: f32 = 92.0;
const TITLE_BASELINE: f32 = 135.0;
const TIME_BASELINE: f32 = 1374.0;

#[derive(Clone, Debug, PartialEq)]
pub enum DrawItem {
    /// Sets the animation layer (`draw::LAYER_*`) for subsequent emitted items.
    Layer(u32),
    Shape(Shape),
    Text {
        style: TextStyle,
        text: String,
        x: f32,
        baseline: i32,
        tracking: f32,
        shadow: u8,
    },
    Icon {
        path: &'static str,
        x: i32,
        y: i32,
        size: u32,
        stroke: f32,
        color: u32,
        shadow: u8,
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
    /// Show the subtitle file beside the video (tracks panel).
    Sidecar(usize),
    /// Toggle or set this embedded subtitle stream as the secondary subtitle (tracks panel).
    SecondarySubtitle(Option<u32>),
    /// Toggle or set this external subtitle file as the secondary subtitle (tracks panel).
    SecondarySidecar(usize),
    /// Toggle Night Mode dynamic range compressor (tracks panel).
    ToggleNightMode,
    /// Anywhere outside an open panel and the controls: close the panel.
    ClosePanel,
    /// Top-right window minimize button.
    Minimize,
    /// Top-right window maximize/restore button.
    Maximize,
    /// Top-right window close button.
    Close,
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
    /// Save or remove the current file's folder rule in `series.conf`.
    RememberFolderContent,
    /// Save or remove the current file's `sub-ass-on`/`sub-ass-off` rule in `series.conf`.
    RememberFolderSubAss,
    /// Step a numeric setting (`-1` down, `0` reset, `+1` up).
    Step(Key, i8),
    /// A one-column panel's section name: open that section.
    Section(u8),
    /// The visible room of a panel that scrolls, by at most this many pixels, and how far it
    /// is scrolled; a click there does nothing, as [`Action::Inside`].
    Scroll(u16, u16),
    /// The subtitle section's look row: open the page of looks.
    Looks,
    /// The heading of the page of looks: back to the settings.
    LooksBack,
    /// A look on the page, by its place in [`super::SettingsView::looks`]: make it active.
    Look(u8),
    /// An action on the looks.
    LookOp(LookOp),
    /// Choice `u8` of a field of the active look.
    Field(crate::sub_style::Field, u8),
    /// The font row: open or close the list of fonts.
    Fonts,
    /// A font of the list, by its place in [`super::SettingsView::families`].
    Family(u16),
    /// The room of the font list, which scrolls by at most this many pixels and is scrolled
    /// by the second.
    ScrollFonts(u32, u32),
    /// The scrollbar track of the font list, carrying its `max` scroll.
    ScrollFontsTrack(u32),
    /// Check GitHub Releases now for a newer stable version.
    UpdateCheck,
    /// Download and install the available update (or open browser outside AppImage).
    UpdateApply,
    /// Dismiss the floating update toast for the current session.
    UpdateDismiss,
    /// The countdown screen: open the next episode now.
    NextEpisode,
    /// The start screen: play the newest unfinished file from where it was left.
    Continue,
    /// The start screen: open this unfinished file, counted from the newest.
    OpenRecent(usize),
    /// The start screen: choose a file to open.
    OpenPicker,
    /// Open or toggle the keyboard shortcuts help modal (`?` / `F1`).
    Help,
    /// Click on an active amber status chip to reset or toggle its override.
    Chip(super::data::ChipAction),
}

/// What the page of looks does to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LookOp {
    /// A new look from "Padrão", active, its name ready to type.
    New,
    /// A new look from the main style of the subtitle track on screen.
    Copy,
    Duplicate,
    Rename,
    Delete,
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

/// How far the open panel scrolls, when it does; with `at`, only the panel under it.
pub fn scroll_room(hits: &[HitRect], at: Option<(f32, f32)>) -> Option<f32> {
    hits.iter().rev().find_map(|h| match h.action {
        Action::Scroll(max, _) if at.is_none_or(|(x, y)| h.contains(x, y)) => Some(f32::from(max)),
        _ => None,
    })
}

/// How far the open panel is scrolled, as last drawn.
pub fn scroll_shown(hits: &[HitRect]) -> Option<f32> {
    hits.iter().rev().find_map(|h| match h.action {
        Action::Scroll(_, now) => Some(f32::from(now)),
        _ => None,
    })
}

/// How far the font list under `at` (anywhere, for `None`) scrolls at most, and how far it
/// is scrolled.
pub fn font_room(hits: &[HitRect], at: Option<(f32, f32)>) -> Option<(f32, f32)> {
    hits.iter().rev().find_map(|h| match h.action {
        Action::ScrollFonts(max, now) if at.is_none_or(|(x, y)| h.contains(x, y)) => {
            Some((max as f32, now as f32))
        }
        _ => None,
    })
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
pub(super) const FLOOR_ICON: f32 = 20.0;
pub(super) const FLOOR_TARGET: f32 = 32.0;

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
    pub(super) items: Vec<DrawItem>,
    pub(super) hits: Vec<HitRect>,
    /// What the bar draws, for the hover label to keep clear of.
    bar: Vec<Rect>,
    /// The bottom of the episode's header, where a panel may start.
    pub(super) header: f32,
    /// The language the interface speaks.
    pub(super) lang: UiLang,
    /// Optional 1 px dark drop shadow alpha (`0..255`) for bare-video HUD glyphs/icons.
    pub(super) hud_shadow: u8,
    /// Current animation layer (`draw::LAYER_*`) emitted into [`DrawItem::Layer`].
    layer: u32,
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
            header: 0.0,
            lang: UiLang::Pt,
            hud_shadow: 0,
            layer: super::draw::LAYER_STATIC,
        }
    }
    pub(super) fn set_layer(&mut self, layer: u32) {
        if self.layer != layer {
            self.layer = layer;
            self.items.push(DrawItem::Layer(layer));
        }
    }
    pub(super) fn v(&self, design: f32) -> f32 {
        design * self.scale
    }
    /// The top of what the bar draws; the bottom of the screen without a bar.
    pub(super) fn bar_top(&self) -> f32 {
        self.bar
            .iter()
            .map(|r| r.y as f32)
            .fold(self.height, f32::min)
    }
    /// Screen row of the 1440 page's row `design`, the page centered on the screen: the
    /// notices keep to the middle of a window of any height.
    pub(super) fn mid(&self, design: f32) -> f32 {
        self.v(design) + (self.height - self.v(1440.0)) / 2.0
    }
    pub(super) fn density(&self) -> f32 {
        self.density
    }
    /// What the header's rows rise by off a Wide window: the half window's mockup has the
    /// buttons on row 87, not 103.
    fn header_lift(&self) -> f32 {
        if self.class == Class::Wide {
            0.0
        } else {
            self.v(16.0)
        }
    }
    /// Where a panel starts: at one height for every panel, on the start screen too, and lower
    /// only under a header that reaches it.
    pub(super) fn panel_top(&self) -> f32 {
        let (row, gap) = if self.class == Class::Wide {
            (222.0, self.f(62.0, 16.0))
        } else {
            (198.0, self.f(24.0, 12.0))
        };
        self.v(row).max(self.header + gap)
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
            shadow: self.hud_shadow,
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
            shadow: self.hud_shadow,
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
    /// A CSS linear gradient under a linear-gradient mask, as in [`super::draw::vignette`]: a
    /// shade over the video, so the subtitles stay bright on top of it.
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
                    flags: SHAPE_SMOOTH_CURVE | SHAPE_SHADE,
                });
            }
        }
    }
}

/// Whether `state` and `data` show the controls: while the mouse moved recently (the frame's
/// state carries `visible_until` only then), while paused, while pinned, in Audio Mode and
/// while a panel is open. A notice alone shows without them.
pub fn controls_shown(state: &UiState, data: &UiData) -> bool {
    state.visible_until.is_some()
        || data.paused
        || data.audio_only
        || state.hud_pinned
        || state.panel.holds_controls()
}

/// Converts a volume slider fraction (`0.0..=1.0`) to gain (`0.0..=1.5`), placing `100%` at
/// `2/3` of the track with a `±2%` snap detent.
pub fn volume_fraction_to_level(frac: f64) -> f32 {
    let raw = (frac.clamp(0.0, 1.0) * 1.5) as f32;
    if (raw - 1.0).abs() <= 0.02 {
        1.0
    } else {
        raw.clamp(0.0, crate::audio::MAX_VOLUME)
    }
}

/// Snaps cursor position `x` on the seek track to the nearest chapter start (`start > 0.0`)
/// within `8.0 * scale` pixels. Returns `(seconds, snapped_chapter_index)`.
pub fn snap_chapter_detent(
    x: f32,
    track_left: f32,
    track_width: f32,
    duration: f64,
    chapters: &[super::data::Chapter],
    scale: f32,
) -> (f64, Option<usize>) {
    let width = track_width.max(1.0);
    let clamped_x = x.clamp(track_left, track_left + width);
    let radius = 8.0 * scale.max(1.0);
    let mut best: Option<(usize, f32, f64)> = None;
    if duration > 0.0 {
        for (i, ch) in chapters.iter().enumerate() {
            if ch.start <= 0.0 || ch.start > duration {
                continue;
            }
            let cx = track_left + (ch.start / duration).clamp(0.0, 1.0) as f32 * width;
            let dist = (clamped_x - cx).abs();
            if dist <= radius && best.is_none_or(|(_, bd, _)| dist < bd) {
                best = Some((i, dist, ch.start));
            }
        }
    }
    if let Some((idx, _, start)) = best {
        (start, Some(idx))
    } else {
        let frac = f64::from((clamped_x - track_left) / width).clamp(0.0, 1.0);
        (frac * duration.max(0.0), None)
    }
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
    p.lang = data.lang;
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
        let settings = data
            .settings
            .as_ref()
            .filter(|_| state.panel == Panel::Settings);
        let help = state.panel == Panel::Help;
        let panel = help || settings.is_some();
        super::home::layout(&mut p, state, data, home, panel, measure);
        if let Some(view) = settings {
            super::panels::settings(&mut p, state, view, data, measure);
        } else if help {
            super::panels::help(&mut p, state, measure);
        }
        if let Some((notice, _)) = state.notice {
            p.set_layer(super::draw::LAYER_NOTICE);
            quick_notice(&mut p, notice, data, panel, measure);
        }
        return (p.items, p.hits);
    }
    if let Some(fit) = &data.fit {
        fit_screen(&mut p, fit, data, measure);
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
        top_right_corner(&mut p);
        window_controls(&mut p, state, data);
        next_up(&mut p, next, data.total, measure);
        let bar = Bar::new(&p, data, false, false, measure);
        let band = bar.band(&p);
        p.hits.push(HitRect {
            rect: band,
            action: Action::Seek,
        });
        time(&mut p, data, &bar, measure);
        progress(&mut p, state, data, &bar, measure);
        return (p.items, p.hits);
    }
    let shown = controls_shown(state, data);
    // The stats overlay keeps the picture playing beside it: no shade, and clicks act as usual.
    let panel = state.panel.holds_controls();
    // Dedicated Audio Mode: opaque dark backdrop + centered cover/disc card, persistent HUD.
    if data.audio_only {
        p.fill(0.0, 0.0, w, h, rgba(10, 10, 14, 1.0));
        audio_mode(&mut p, data, measure);
    } else {
        if data.paused && !panel {
            // `.dim`: the paused picture steps back, under the curtain.
            p.fill(0.0, 0.0, w, h, rgba(6, 6, 9, 0.18));
        }
        if let Some((split, treated)) = data.ab_split {
            curtain(&mut p, split, treated, measure);
        }
    }
    if panel {
        p.set_layer(super::draw::LAYER_PANEL);
        let under_subtitles = subtitle_preview_open(&p, state);
        panel_dim(&mut p, under_subtitles);
    }
    let bar_from = p.items.len();
    let chips = place_chips(&p, data, measure);
    let chips = Some(chips).filter(|c| shown && !panel && !c.boxes.is_empty());
    // Where the top line's words end: at the pills on their row, else at the window's buttons.
    let row_end = chips
        .as_ref()
        .filter(|c| c.on_row)
        .and_then(Chips::left)
        .unwrap_or(p.width - window_controls_right_extent(&p));
    if shown {
        p.set_layer(super::draw::LAYER_HUD);
        if !panel && !data.audio_only {
            p.hud_shadow = 115;
        }
        if !data.audio_only {
            corners(&mut p, state.panel != Panel::Info);
        }
        // The stats overlay takes the top left corner and names the file itself.
        if state.panel != Panel::Info && !data.audio_only {
            episode(&mut p, data, row_end, measure);
        }
        window_controls(&mut p, state, data);
        if let Some(chips) = &chips {
            status_chips(&mut p, state, data, chips);
        }
    }
    let bar_from = if shown { p.items.len() } else { bar_from };
    if shown {
        let bar = Bar::new(&p, data, !panel, true, measure);
        // The line first: a button over the band wins the click.
        let band = bar.band(&p);
        p.hits.push(HitRect {
            rect: band,
            action: Action::Seek,
        });
        controls(&mut p, state, data, &bar, measure);
        time(&mut p, data, &bar, measure);
        progress(&mut p, state, data, &bar, measure);
    }
    p.hud_shadow = 0;
    // After the bar, whose top bounds the panel; neither covers the other.
    match state.panel {
        Panel::Tracks => {
            p.set_layer(super::draw::LAYER_PANEL);
            tracks_panel(&mut p, state, data, measure);
        }
        Panel::Info => {
            p.set_layer(super::draw::LAYER_PANEL);
            if let Some(info) = &data.info {
                // Above the bar and every text or icon drawn with it, the time included.
                let ink = p.items[bar_from..]
                    .iter()
                    .filter_map(|i| match i {
                        DrawItem::Text {
                            style, baseline, ..
                        } => Some(*baseline as f32 - style.size),
                        DrawItem::Icon { y, .. } => Some(*y as f32),
                        _ => None,
                    })
                    .fold(p.bar_top(), f32::min);
                let bottom = ink - p.v(24.0);
                stats_overlay(&mut p, info, bottom, shown.then_some(row_end), measure);
            }
        }
        Panel::Settings => {
            p.set_layer(super::draw::LAYER_PANEL);
            if let Some(view) = &data.settings {
                super::panels::settings(&mut p, state, view, data, measure);
            }
        }
        Panel::Help => {
            p.set_layer(super::draw::LAYER_PANEL);
            super::panels::help(&mut p, state, measure);
        }
        Panel::None => {}
    }
    if state.panel == Panel::None
        && data.next.is_none()
        && (shown
            || state.update_toast_until.is_some()
            || matches!(
                data.update,
                UpdateUi::Downloading(..) | UpdateUi::Installing(_)
            ))
    {
        p.set_layer(super::draw::LAYER_HUD);
        let controls_top = window_controls_bottom(&p)
            + p.f(18.0, 10.0)
            + chips
                .filter(|c| !c.on_row)
                .map_or(0.0, |c| c.height + p.f(14.0, 8.0));
        let num_sz = p.f(96.0, FLOOR_PRIMARY);
        let title_sz = p.f(44.0, FLOOR_PRIMARY);
        let title_top = p.v(64.0) - p.header_lift();
        let base_floor = (p.v(TITLE_BASELINE) - p.header_lift())
            .max(title_top + ASCENT * num_sz)
            .max(title_top + 1.25 * p.v(26.0) + 0.76 * title_sz);
        let header_floor = base_floor + (DESCENT * num_sz).max((DESCENT + 0.025) * title_sz);
        let top = (header_floor.max(p.header) + p.f(22.0, 10.0)).max(controls_top);
        let edge = p.v(EDGE);
        update_toast(
            &mut p,
            state,
            data,
            UpdateAnchor::TopRight {
                left: edge,
                right: w - edge,
                top,
            },
            measure,
        );
    }
    if let Some((notice, _)) = state.notice {
        p.set_layer(super::draw::LAYER_NOTICE);
        quick_notice(&mut p, notice, data, panel, measure);
    }
    (p.items, p.hits)
}

/// Anchor placement for the floating obsidian+amber update pill.
pub(super) enum UpdateAnchor {
    BottomCenter {
        left: f32,
        right: f32,
        center_y: f32,
    },
    TopRight {
        left: f32,
        right: f32,
        top: f32,
    },
}

/// Pill height of [`update_toast`] in window pixels.
pub(super) fn update_toast_height(p: &Page) -> f32 {
    let d = p.density();
    p.f(68.0, 44.0).max(FLOOR_TARGET * d + 8.0 * d)
}

/// Stylish floating update pill shown on the start screen and on playback startup.
pub(super) fn update_toast(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    anchor: UpdateAnchor,
    measure: &mut Measure,
) {
    if state.update_dismissed {
        return;
    }
    const AMBER_SOFT: u32 = rgba(245, 194, 96, 0.16);
    const AMBER_RING: u32 = rgba(245, 194, 96, 0.38);
    const SURFACE_TOP: u32 = rgba(22, 23, 29, 0.94);
    const SURFACE_BOT: u32 = rgba(12, 13, 17, 0.96);
    const BTN_INK: u32 = rgba(16, 16, 20, 1.0);

    let lang = p.lang;
    let (msg, btn_label, progress, is_failed): (String, Option<&str>, Option<f32>, bool) =
        match &data.update {
            UpdateUi::Available(v) => (
                Msg::UpdateReady.fill(lang, v),
                Some(Msg::UpdateAction.text(lang)),
                None,
                false,
            ),
            UpdateUi::Downloading(v, Some(pct)) => (
                Msg::UpdateDownloading.fill(lang, format!("{v} · {pct}%")),
                None,
                Some(f32::from(*pct) / 100.0),
                false,
            ),
            UpdateUi::Downloading(v, None) => (
                Msg::UpdateDownloadingPlain.fill(lang, v),
                None,
                Some(0.35),
                false,
            ),
            UpdateUi::Installing(_) => (
                Msg::UpdateInstalling.text(lang).to_owned(),
                None,
                Some(1.0),
                false,
            ),
            UpdateUi::Failed(kind) => (
                super::text::update_error_msg(*kind).text(lang).to_owned(),
                Some(Msg::UpdateRetry.text(lang)),
                None,
                true,
            ),
            UpdateUi::None | UpdateUi::Checking | UpdateUi::UpToDate => return,
        };

    let (bound_l, bound_r, y, centered) = match anchor {
        UpdateAnchor::BottomCenter {
            left,
            right,
            center_y,
        } => {
            let h = update_toast_height(p);
            (left, right, center_y - h / 2.0, true)
        }
        UpdateAnchor::TopRight { left, right, top } => (left, right, top, false),
    };
    let d = p.density();
    let max_w = (bound_r - bound_l).max(0.0);
    if max_w < 180.0 * d {
        return;
    }

    let pill_h = update_toast_height(p);
    let radius = pill_h / 2.0;
    let pad_x = p.f(14.0, 8.0);
    let gap = p.f(14.0, 8.0);
    let show_badge = max_w >= 280.0 * d;
    let badge_d = pill_h - p.f(20.0, 12.0);
    let msg_style = p.style_min(
        24.0,
        FLOOR_TEXT,
        420.0,
        if is_failed { AMBER } else { white(0.95) },
    );

    let actionable = btn_label.is_some();
    let btn_h = pill_h - p.f(20.0, 12.0);
    let btn_pad = p.f(22.0, 12.0);
    let btn_style = p.style_min(22.0, FLOOR_TEXT, 520.0, BTN_INK);
    let btn_adv = btn_label.map_or(0.0, |l| measure(&btn_style, l, 0.0));
    let btn_w = btn_label.map_or(0.0, |_| (btn_adv + 2.0 * btn_pad).max(FLOOR_TARGET * d));

    let close_d = (pill_h - p.f(22.0, 12.0))
        .max(FLOOR_TARGET * d)
        .min(pill_h - 4.0 * d);
    let close_gap = p.f(8.0, 4.0);

    let fixed_w = pad_x * 2.0
        + if show_badge { badge_d + gap } else { 0.0 }
        + if actionable {
            gap + btn_w + close_gap + close_d
        } else {
            0.0
        };
    let text_room = (max_w - fixed_w).max(0.0);
    let shown = fit(&msg, &msg_style, text_room, measure);
    if shown.is_empty() && !actionable {
        return;
    }
    let text_w = if shown.is_empty() {
        0.0
    } else {
        measure(&msg_style, &shown, 0.0)
    };
    let pill_w = (fixed_w + text_w).min(max_w);
    let x = if centered {
        bound_l + ((max_w - pill_w) / 2.0).max(0.0)
    } else {
        (bound_r - pill_w).max(bound_l)
    };

    let pill_rect = p.rect(x, y, x + pill_w, y + pill_h);
    let shadow_rect = p.rect(
        x - 3.0 * d,
        y + 4.0 * d,
        x + pill_w + 3.0 * d,
        y + pill_h + 6.0 * d,
    );
    let inner_rect = p.rect(
        x + 1.0,
        y + 1.0,
        (x + pill_w - 1.0).max(x + 1.0),
        (y + pill_h - 1.0).max(y + 1.0),
    );
    p.shape(Shape::solid(shadow_rect, radius + 3.0 * d, black(0.42)));
    p.shape(Shape::solid(pill_rect, radius, white(0.16)));
    p.shape(Shape {
        rect: inner_rect,
        radius: (radius - 1.0).max(0.0),
        color_a: SURFACE_TOP,
        color_b: SURFACE_BOT,
        gradient_dir: GradientDir::Vertical,
        mask: [255, 255],
        flags: 0,
    });

    let mut cur_x = x + pad_x;
    let mid_y = y + pill_h / 2.0;
    if show_badge {
        let bx = (cur_x + badge_d / 2.0).round() as i32;
        let by = mid_y.round() as i32;
        let bd = badge_d.round() as u32;
        p.shape(Shape::circle(bx, by, bd, AMBER_RING));
        p.shape(Shape::circle(bx, by, bd.saturating_sub(2), AMBER_SOFT));
        let icon_side = badge_d * 0.56;
        p.icon_px(
            icons::UPDATE,
            cur_x + (badge_d - icon_side) / 2.0,
            mid_y,
            icon_side,
            3.0,
            AMBER,
        );
        cur_x += badge_d + gap;
    }

    if !shown.is_empty() {
        let msg_base = baseline_in(y, pill_h, msg_style.size);
        p.text(msg_style, &shown, cur_x, msg_base, 0.0);
    }

    if let Some(label) = btn_label {
        let close_x = x + pill_w - pad_x - close_d;
        let close_y = mid_y - close_d / 2.0;
        let dismiss_rect = p.rect(close_x, close_y, close_x + close_d, close_y + close_d);
        let btn_x = (close_x - close_gap - btn_w).max(cur_x);
        let btn_y = mid_y - btn_h / 2.0;
        let btn_rect = p.rect(btn_x, btn_y, btn_x + btn_w, btn_y + btn_h);
        let apply_right = (dismiss_rect.x as f32 - 2.0).max(x + 1.0);
        let apply_rect = p.rect(x, y, apply_right, y + pill_h);

        let btn_hovered = super::panels::hovered(state, apply_rect);
        let close_hovered = super::panels::hovered(state, dismiss_rect);
        p.shape(Shape::solid(
            btn_rect,
            btn_h / 2.0,
            white(if btn_hovered { 1.0 } else { 0.92 }),
        ));
        let btn_tx = btn_x + (btn_w - btn_adv) / 2.0;
        let btn_base = baseline_in(btn_y, btn_h, btn_style.size);
        p.text(btn_style, label, btn_tx, btn_base, 0.0);

        if close_hovered {
            p.shape(Shape::circle(
                dismiss_rect.x + dismiss_rect.w as i32 / 2,
                dismiss_rect.y + dismiss_rect.h as i32 / 2,
                dismiss_rect.w.min(dismiss_rect.h),
                white(0.12),
            ));
        }
        let icon_side = p.f(18.0, 11.0);
        p.icon_px(
            icons::CLOSE,
            close_x + (close_d - icon_side) / 2.0,
            mid_y,
            icon_side,
            3.2,
            white(if close_hovered { 0.98 } else { 0.56 }),
        );

        if apply_rect.w > 0 && apply_rect.x + apply_rect.w as i32 <= dismiss_rect.x {
            p.hits.push(HitRect {
                rect: apply_rect,
                action: Action::UpdateApply,
            });
        }
        p.hits.push(HitRect {
            rect: dismiss_rect,
            action: Action::UpdateDismiss,
        });
    } else if let Some(frac) = progress {
        let track_l = x + radius;
        let track_r = (x + pill_w - radius).max(track_l + 4.0);
        let bar_h = p.f(3.0, 2.0);
        let bar_y = y + pill_h - bar_h - p.f(4.0, 2.0);
        let bar_r = bar_h / 2.0;
        p.shape(Shape::solid(
            p.rect(track_l, bar_y, track_r, bar_y + bar_h),
            bar_r,
            white(0.12),
        ));
        let fill_r = track_l + (track_r - track_l) * frac.clamp(0.05, 1.0);
        p.shape(Shape::solid(
            p.rect(track_l, bar_y, fill_r, bar_y + bar_h),
            bar_r,
            AMBER,
        ));
    }
}

/// `.vig.floor`, `.vig.tl` when `top_left`, `.vig.bl`, `.vig.br`, plus a compact top-right
/// corner shade behind the window close button.
fn corners(p: &mut Page, top_left: bool) {
    floor(p);
    if top_left {
        let tl = p.rect(0.0, 0.0, p.v(1640.0), p.v(420.0));
        p.vignette(
            tl,
            &[(0.0, 0.72), (0.45, 0.38), (1.0, 0.0)],
            &[(0.0, 1.0), (0.62, 0.86), (1.0, 0.0)],
        );
    }
    top_right_corner(p);
    lower_corners(p);
}

fn top_right_corner(p: &mut Page) {
    let w = p.width;
    let tr = p.rect((w - p.v(960.0)).max(0.0), 0.0, w, p.v(300.0));
    p.vignette(
        tr,
        &[(0.0, 0.64), (0.5, 0.28), (1.0, 0.0)],
        &reversed(&[(0.0, 1.0), (0.45, 0.7), (1.0, 0.0)]),
    );
}

/// Geometry of the top-right `−`, `□`/`❐`, `×` window controls: `(side, hit_pad, step, center
/// of the close button)`. They stand on the row of the episode number, the ink of the `×` on
/// the page's margin.
pub(super) fn window_controls_metrics(p: &Page) -> (f32, i32, f32, (f32, f32)) {
    let side = if p.class == Class::Wide {
        p.f(40.0, FLOOR_ICON)
    } else {
        p.f(51.0, FLOOR_ICON)
    };
    let floor = FLOOR_TARGET * p.density();
    let pad = p.v(4.0).round().max(((floor - side) / 2.0).ceil()) as i32;
    let step = p.f(60.0, 34.0).max(side.round() + 2.0 * pad as f32);
    // Keep hit targets outside the 7 * scale frameless resize border in main.rs.
    let inset = p.f(10.0, 8.0).ceil() + pad as f32 + side / 2.0;
    let close = (
        p.width - (p.v(EDGE) + 0.225 * side).max(inset),
        (p.v(HEADER_ROW) - p.header_lift()).max(inset),
    );
    (side, pad, step, close)
}

/// Distance from the right edge of the window to the left edge of the minimize hit target.
pub(super) fn window_controls_right_extent(p: &Page) -> f32 {
    let (side, pad, step, close) = window_controls_metrics(p);
    p.width - close.0 + 2.0 * step + side / 2.0 + pad as f32
}

/// Bottom edge of the top-right window controls' hit targets.
pub(super) fn window_controls_bottom(p: &Page) -> f32 {
    let (side, pad, _, close) = window_controls_metrics(p);
    close.1 + side / 2.0 + pad as f32
}

/// The white stroke under the button of the open panel.
pub(super) fn open_mark(p: &mut Page, cx: f32, cy: f32, side: f32) {
    let width = (0.64 * side).round();
    let (x, top) = ((cx - width / 2.0).round(), (cy + 0.75 * side).round());
    let bottom = top + p.f(3.0, 2.0).round();
    p.fill(x, top, x + width, bottom, white(1.0));
}

/// Whether the settings panel uses the single-column layout for `screen` and `density`.
pub fn is_one_column(screen: (u32, u32), density: f64) -> bool {
    super::panels::one_column(&Page::new(screen, density))
}

/// True when the subtitle editor (either the multi-column looks page or the one-column Subtitles
/// section) is visible and dims into `SHAPE_SHADE` so live previews render above it.
pub(super) fn subtitle_preview_open(p: &Page, state: &UiState) -> bool {
    state.panel == Panel::Settings
        && (state.looks != super::data::LooksPage::Closed
            || (super::panels::one_column(p)
                && usize::from(state.section) == super::panels::SUBTITLES))
}

/// Public check matching [`subtitle_preview_open`] for live subtitle preview activation.
pub fn subtitle_editor_open(state: &UiState, screen: (u32, u32), density: f64) -> bool {
    subtitle_preview_open(&Page::new(screen, density), state)
}

/// Shared bottom reservation for the one-column Subtitles tab and Font list preview strip.
pub(super) fn one_column_preview_bottom(p: &Page, top: f32, bottom: f32) -> (f32, bool) {
    let avail = (bottom - top).max(0.0);
    let want = (p.height * 0.13).clamp(110.0 * p.density(), 196.0 * p.density());
    let preview_h = if avail >= want + 460.0 * p.density() {
        want
    } else {
        0.0
    };
    (bottom - preview_h, preview_h > 0.0)
}

/// Shared bottom reservation for the multi-column looks page preview strip.
pub(super) fn looks_preview_bottom(
    p: &Page,
    first: f32,
    bottom: f32,
    has_folder_row: bool,
) -> (f32, bool) {
    let u = p.v(1.0);
    let min_row = FLOOR_TARGET * p.density();
    let folder_h = if has_folder_row {
        super::panels::Cfg::new(p, false).kinds.line
    } else {
        0.0
    };
    let min_col2 = 12.0 * min_row + folder_h;
    let total_avail = (bottom - first).max(0.0);
    let preview_h = if total_avail >= min_col2 + 120.0 * u {
        (total_avail - min_col2).min(168.0 * u)
    } else {
        0.0
    };
    (bottom - preview_h, preview_h > 0.0)
}

/// Top Y coordinate (in physical pixels) of the live subtitle preview strip below the editor
/// hairline, matching [`looks_preview_bottom`] and [`one_column_preview_bottom`].
pub fn subtitle_preview_top(
    state: &UiState,
    screen: (u32, u32),
    density: f64,
    bar_top: Option<i32>,
    has_folder_row: bool,
) -> Option<i32> {
    let p = Page::new(screen, density);
    if !subtitle_preview_open(&p, state) {
        return None;
    }
    let bottom = bar_top.map_or(p.height, |t| t as f32) - p.f(24.0, 16.0);
    let pad = (8.0 * p.density()).round();
    if super::panels::one_column(&p) {
        let top = p.panel_top() + super::panels::names_line(&p) + p.f(42.0, 14.0);
        let (content_bottom, has_preview) = one_column_preview_bottom(&p, top, bottom);
        has_preview.then_some((content_bottom + pad).round() as i32)
    } else {
        let cfg = super::panels::Cfg::new(&p, false);
        let first = (291.0 * p.v(1.0)).max(p.panel_top() + cfg.head.size + cfg.rise());
        let (content_bottom, has_preview) = looks_preview_bottom(&p, first, bottom, has_folder_row);
        has_preview.then_some((content_bottom + pad).round() as i32)
    }
}

/// `.dim.deep`: an open panel sets the picture well back; a click outside it closes it.
/// When `under_subtitles` is true, it draws in the `SHAPE_SHADE` layer so live subtitle
/// previews remain crisp above the dim.
pub(super) fn panel_dim(p: &mut Page, under_subtitles: bool) {
    let all = p.rect(0.0, 0.0, p.width, p.height);
    let mut shape = Shape::solid(all, 0.0, rgba(6, 6, 9, 0.72));
    if under_subtitles {
        shape.flags = SHAPE_SHADE;
    }
    p.shape(shape);
    p.hits.push(HitRect {
        rect: all,
        action: Action::ClosePanel,
    });
}

/// Size in physical pixels of the top-right area that must remain on screen.
#[cfg(windows)]
pub fn window_controls_size(screen: (u32, u32), density: f64) -> (u32, u32) {
    let page = Page::new(screen, density);
    (
        window_controls_right_extent(&page).ceil() as u32,
        window_controls_bottom(&page).ceil() as u32,
    )
}

/// Top-right minimize, maximize/restore and close window controls.
pub(super) fn window_controls(p: &mut Page, state: &UiState, data: &UiData) {
    let (side, pad, step, (close, center)) = window_controls_metrics(p);
    let close_x = close - side / 2.0;
    let max_icon = if data.maximized || data.fullscreen {
        icons::RESTORE
    } else {
        icons::MAXIMIZE
    };
    let buttons = [
        (close_x - 2.0 * step, icons::MINIMIZE, Action::Minimize),
        (close_x - step, max_icon, Action::Maximize),
        (close_x, icons::CLOSE, Action::Close),
    ];
    for (x, icon, action) in buttons {
        let icon_rect = Rect {
            x: x.round() as i32,
            y: (center - side / 2.0).round() as i32,
            w: side.round() as u32,
            h: side.round() as u32,
        };
        let hit_rect = Rect {
            x: icon_rect.x - pad,
            y: icon_rect.y - pad,
            w: icon_rect.w + 2 * pad as u32,
            h: icon_rect.h + 2 * pad as u32,
        };
        let alpha = if super::panels::hovered(state, hit_rect) {
            1.0
        } else {
            DIM
        };
        p.icon_px(icon, x, center, side, 3.2, white(alpha));
        p.hits.push(HitRect {
            rect: hit_rect,
            action,
        });
    }
    p.header = p.header.max(window_controls_bottom(p));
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
        flags: SHAPE_SHADE,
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
/// sheds "de N" and then the series while the title does not fit. The title stops short of
/// `clear`, where the chips or the window controls begin.
fn episode(p: &mut Page, data: &UiData, clear: f32, measure: &mut Measure) {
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
    let number = e.numero.map(super::home::number);
    let of = data
        .total
        .filter(|_| e.numero.is_some())
        .map(|t| Msg::EpisodeOf.fill(p.lang, t));
    // `.pre`: "第" before the number in Chinese and Japanese. The mockup tucks it 10 px into
    // the number's side bearing; flush keeps the two boxes apart on every window.
    let prefix = number.as_ref().and(p.lang.episode_prefix());
    let prefix_advance = prefix.map_or(0.0, |t| measure(&of_style, t, 0.0));
    let number_advance = prefix_advance
        + number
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
    let (wide, width, number_size) = (
        p.class == Class::Wide && !p.compact,
        p.width,
        number_style.size,
    );
    // The wide title may run to 1700 px from the page's edge, on two lines, while keeping
    // clear of the chips and the window controls.
    let max_right = clear - p.f(36.0, 16.0);
    let long_room = p.v(1700.0);
    let room = |x: f32| {
        if wide {
            (edge + long_room - x).min(max_right - x)
        } else {
            (width - 2.0 * edge - 3.0 * number_size).min(max_right - x)
        }
    };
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
    let top = p.v(64.0) - p.header_lift();
    let row = p.v(TITLE_BASELINE) - p.header_lift();
    let mut baseline = row.max(top + 0.76 * title_style.size);
    if number.is_some() {
        baseline = baseline.max(top + ASCENT * number_style.size);
    }
    if with_series {
        baseline = baseline.max(top + 1.25 * series_style.size + 0.76 * title_style.size);
    }
    let mut x = edge;
    if let Some(number) = &number {
        if let Some(prefix) = prefix {
            p.text(of_style, prefix, x, baseline, 0.0);
        }
        p.text(
            number_style,
            number,
            x + prefix_advance,
            baseline,
            number_tracking,
        );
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
    let lines = wrap_lines(title, &title_style, room(x), 2, measure);
    let leading = 1.12 * title_style.size;
    for (n, line) in lines.iter().enumerate() {
        p.text(title_style, line, x, baseline + n as f32 * leading, 0.0);
    }
    // The bottoms of the number's box and the title's last 1.05 line.
    let number_bottom = if number.is_some() {
        DESCENT * number_size
    } else {
        0.0
    };
    let title_bottom =
        (lines.len().max(1) - 1) as f32 * leading + (DESCENT + 0.025) * title_style.size;
    p.header = baseline + number_bottom.max(title_bottom);
}

/// What choosing `item` of the tracks panel does.
pub(super) fn pick(item: &TrackItem, audio: bool) -> Option<Action> {
    if item.external {
        Some(Action::Sidecar(item.id.unwrap_or(0) as usize))
    } else if audio {
        item.id.map(Action::Audio)
    } else {
        Some(Action::Subtitle(item.id))
    }
}

/// What clicking the `"2"` secondary pill (or right-clicking a subtitle row) does.
pub(super) fn pick_secondary(item: &TrackItem) -> Option<Action> {
    if item.external {
        Some(Action::SecondarySidecar(item.id.unwrap_or(0) as usize))
    } else if item.id.is_some() {
        Some(Action::SecondarySubtitle(item.id))
    } else {
        None
    }
}

pub(super) fn secondary_pill_metrics(density: f32, size: f32) -> (f32, f32, f32, f32, f32) {
    let text_px = (size * 0.58).max(FLOOR_TEXT * density);
    let h = size.max(text_px + 8.0 * density).max(22.0 * density);
    let w = (h * 1.15).max(h + 4.0 * density);
    let hit_w = w.max(FLOOR_TARGET * density);
    let hit_h = h.max(FLOOR_TARGET * density);
    (h, w, text_px, hit_w, hit_h)
}

pub(super) fn draw_secondary_pill(
    p: &mut Page,
    item: &TrackItem,
    (right, center_y, size, scroll_dy): (f32, f32, f32, f32),
    hover: Option<(f32, f32)>,
    clip_y: Option<(f32, f32)>,
    measure: &mut Measure,
) -> Option<(HitRect, f32)> {
    let action = pick_secondary(item)?;
    let (h, w, text_px, hit_w, hit_h) = secondary_pill_metrics(p.density(), size);
    let hit_rect = p.rect(
        right - hit_w,
        center_y - hit_h / 2.0,
        right,
        center_y + hit_h / 2.0,
    );
    let pill_cx = hit_rect.x as f32 + hit_rect.w as f32 / 2.0;
    let pill_cy = hit_rect.y as f32 + hit_rect.h as f32 / 2.0;
    let rect = p.rect(
        pill_cx - w / 2.0,
        pill_cy - h / 2.0,
        pill_cx + w / 2.0,
        pill_cy + h / 2.0,
    );
    let hovered = hover.is_some_and(|(hx, hy)| {
        clip_y.is_none_or(|(top, bot)| hy >= top && hy <= bot)
            && HitRect {
                rect: hit_rect,
                action,
            }
            .contains(hx, hy + scroll_dy)
    });
    let border = if item.secondary {
        white(1.0)
    } else if hovered {
        white(0.75)
    } else {
        white(0.28)
    };
    let fill = if item.secondary {
        white(1.0)
    } else if hovered {
        rgba(38, 40, 48, 0.94)
    } else {
        rgba(20, 21, 26, 0.92)
    };
    let radius = rect.h as f32 / 2.0;
    p.shape(Shape::solid(rect, radius, border));
    let inner = p.rect(
        rect.x as f32 + 1.0,
        rect.y as f32 + 1.0,
        (rect.x + rect.w as i32) as f32 - 1.0,
        (rect.y + rect.h as i32) as f32 - 1.0,
    );
    p.shape(Shape::solid(inner, (radius - 1.0).max(0.0), fill));
    let text_color = if item.secondary {
        rgba(16, 17, 23, 1.0)
    } else if hovered {
        white(1.0)
    } else {
        white(0.68)
    };
    let style = TextStyle::new(text_px, 500.0, text_color);
    let tw = measure(&style, "2", 0.0);
    let tx = rect.x as f32 + (rect.w as f32 - tw) / 2.0;
    let ty = rect.y as f32 + (rect.h as f32 - style.size) / 2.0 + style.size * 0.80;
    p.text(style, "2", tx, ty, 0.0);
    Some((
        HitRect {
            rect: hit_rect,
            action,
        },
        hit_w,
    ))
}

/// `text` broken between words into at most `max` lines no wider than `room`; the last line
/// takes the rest, cut with an ellipsis.
pub(super) fn wrap_lines(
    text: &str,
    style: &TextStyle,
    room: f32,
    max: usize,
    measure: &mut Measure,
) -> Vec<String> {
    let mut lines = wrap_parts(text, " ", style, room, measure);
    if lines.len() > max {
        // Rebuild the tail from the words, since wrap_parts already cut long words.
        let words: Vec<&str> = text.split(' ').collect();
        let kept: usize = lines[..max - 1].iter().map(|l| l.split(' ').count()).sum();
        lines.truncate(max - 1);
        lines.push(fit(
            &words[kept.min(words.len())..].join(" "),
            style,
            room,
            measure,
        ));
    }
    lines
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
    Info,
    Settings,
    Fullscreen,
    Tracks,
    TracksLabel,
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
/// label, in that order, until the row fits; a Wide one still too narrow takes two rows, which
/// in any window shed the label they have no room for.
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
    fn new(
        p: &Page,
        data: &UiData,
        with_clock: bool,
        controls: bool,
        measure: &mut Measure,
    ) -> Self {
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
        let rows: &[u8] = if p.class == Class::Wide {
            &[1, 2]
        } else {
            &[2]
        };
        'search: for &r in rows {
            bar.rows = r;
            let most = if p.compact || r == 2 { 3 } else { 0 };
            for shed in 0..=most {
                bar.shed = shed;
                if bar.fits(p, data, measure) {
                    break 'search;
                }
            }
        }
        if bar.rows == 2 {
            let (elapsed, total, elapsed_style, total_style) = bar.row_times(p, data);
            bar.time_baseline = bar.center - (play + 2.0 * bar.play_pad) / 2.0 - p.f(36.0, 12.0);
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
        let elapsed_style = p.style_min(76.0, FLOOR_TIME, 380.0, white(1.0)).opsz(72.0);
        let total_style = p.style(34.0, 450.0, white(DIM));
        let elapsed = time_text(data.position, data.duration);
        let total = data.duration.map(|d| time_text(d, Some(d)));
        (elapsed, total, elapsed_style, total_style)
    }

    /// The parts of the left and the right group; one row keeps them all on the left, where
    /// nothing before the tracks changes width, so no button ever moves.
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
            icon(Part::Volume, 93.0, 24.0),
            Cell {
                part: Part::Slider,
                width: p.f(130.0, 48.0),
                inset: 0.0,
                gap: 17.0,
                floor: 6.0,
                extra: 0.0,
            },
        ];
        if self.rows == 1 && self.shed < 2 {
            left.push(Cell {
                part: Part::VolumeNumber,
                width: p.v(44.0).max(measure(&label, "150", 0.0)),
                inset: 0.0,
                gap: 16.0,
                floor: 6.0,
                extra: 0.0,
            });
        }
        let tracks_label = (self.shed < 3).then(|| Cell {
            part: Part::TracksLabel,
            width: measure(&label, &data.tracks, 0.0),
            inset: 0.0,
            gap: 16.0,
            floor: 6.0,
            extra: 0.0,
        });
        let buttons = |gap, floor, extra| {
            [
                Cell {
                    extra,
                    ..icon(Part::Info, gap, floor)
                },
                icon(Part::Settings, 34.0, 12.0),
                icon(Part::Fullscreen, 34.0, 12.0),
            ]
        };
        if self.rows == 1 {
            left.extend(buttons(94.0, 24.0, 0.0));
            left.push(icon(Part::Tracks, 78.0, 24.0));
            left.extend(tracks_label);
            return (left, Vec::new());
        }
        let extra = if self.shed < 3 { 0.0 } else { self.pad };
        let mut right = vec![icon(Part::Tracks, 0.0, 0.0)];
        right.extend(tracks_label);
        right.extend(buttons(34.0, 12.0, extra));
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

/// `.ctl`: previous, play or pause, next; volume; info, settings, full screen; tracks.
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
                let path = if data.paused {
                    icons::PLAY
                } else {
                    icons::PAUSE
                };
                let rect = p.icon_px(path, x, center, bar.play, 3.0, white(1.0));
                p.hit(rect, 8.0, Action::PlayPause);
                p.bar.push(rect);
            }
            Part::Slider => {
                let (left, right) = (x, x + cell.width);
                let half = p.f(2.0, 1.5);
                volume_track(p, data, (left, center - half), cell.width, 2.0 * half);
                let reach = p.f(22.0, FLOOR_TARGET / 2.0);
                let slider = p.rect(left, center - reach, right, center + reach);
                p.hits.push(HitRect {
                    rect: slider,
                    action: Action::Volume,
                });
                p.bar
                    .push(p.rect(left, center - half, right, center + half));
            }
            Part::VolumeNumber | Part::TracksLabel => {
                let (text, color) = match cell.part {
                    Part::VolumeNumber if data.muted => (data.volume.to_string(), white(0.36)),
                    Part::VolumeNumber if data.volume > 100 => (data.volume.to_string(), AMBER),
                    Part::VolumeNumber => (data.volume.to_string(), label.color),
                    _ => (data.tracks.clone(), label.color),
                };
                let label = TextStyle { color, ..label };
                p.text(label, &text, x, label_baseline, 0.0);
                let rect = text_box(p, &label, x, cell.width, label_baseline);
                p.bar.push(rect);
            }
            Part::Tracks => {
                let rect = icon(p, icons::TRACKS);
                if state.panel == Panel::Tracks {
                    open_mark(p, x + bar.icon / 2.0, center, bar.icon);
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
                    open_mark(p, x + bar.icon / 2.0, center, bar.icon);
                }
                p.bar.push(rect);
            }
        }
        x += cell.width;
    }
}

/// The volume from `at`, `width` long: up to 100 % a white line, then the boost to 150 %
/// apart and thinner, filled in amber.
fn volume_track(p: &mut Page, data: &UiData, (left, top): (f32, f32), width: f32, thick: f32) {
    let volume = if data.muted {
        0.0
    } else {
        f32::from(data.volume.min(150))
    };
    let unity = left + width * 2.0 / 3.0;
    let at = |v: f32| left + width * v / 150.0;
    let gap = p.f(4.0, 2.0);
    let thin = (thick / 2.0).max(1.0);
    p.fill(left, top, unity, top + thick, white(0.30));
    let boost_top = top + (thick - thin) / 2.0;
    p.fill(
        unity + gap,
        boost_top,
        left + width,
        boost_top + thin,
        white(0.30),
    );
    p.fill(left, top, at(volume.min(100.0)), top + thick, white(1.0));
    if volume > 100.0 {
        p.fill(
            unity + gap,
            top,
            at(volume).max(unity + gap),
            top + thick,
            AMBER,
        );
    }
}

/// The clock (and when the episode ends), the elapsed and "/ total".
fn time_texts(data: &UiData) -> (String, Option<String>, String) {
    let clock = match data.ends_at() {
        Some(end) => format!(
            "{} · {}",
            data.clock.text(),
            Msg::EndsAt.fill(data.lang, end.text())
        ),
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
/// the total at the right, the line between them.
fn time(p: &mut Page, data: &UiData, bar: &Bar, measure: &mut Measure) {
    if bar.rows == 2 {
        let (elapsed, total, elapsed_style, total_style) = bar.row_times(p, data);
        let baseline = bar.time_baseline;
        let x = p.v(EDGE);
        let advance = measure(&elapsed_style, &elapsed, 0.0);
        p.text(elapsed_style, &elapsed, x, baseline, 0.0);
        p.bar
            .push(text_box(p, &elapsed_style, x, advance, baseline));
        if let Some(total) = total {
            let advance = measure(&total_style, &total, 0.0);
            let x = p.width - p.v(EDGE) - advance;
            p.text(total_style, &total, x, baseline, 0.0);
            p.bar.push(text_box(p, &total_style, x, advance, baseline));
        }
        return;
    }
    let baseline = p.height - p.v(1440.0 - TIME_BASELINE);
    let (clock_style, elapsed_style, duration_style) = time_styles(p);
    let (elapsed, duration, clock) = time_texts(data);
    let mut x = p.width - p.v(EDGE);
    if let Some(duration) = duration {
        let advance = measure(&duration_style, &duration, 0.0);
        x -= advance;
        p.text(duration_style, &duration, x, baseline, 0.0);
        p.bar
            .push(text_box(p, &duration_style, x, advance, baseline));
        x -= p.f(16.0, 6.0);
    }
    let advance = measure(&elapsed_style, &elapsed, 0.0);
    x -= advance;
    p.text(elapsed_style, &elapsed, x, baseline, 0.0);
    p.bar
        .push(text_box(p, &elapsed_style, x, advance, baseline));
    if !bar.with_clock || bar.shed >= 1 {
        return;
    }
    // 16 px gap plus the 22 px margin of `.clock`.
    let advance = measure(&clock_style, &clock, 0.0);
    x -= p.f(16.0, 6.0) + p.f(22.0, 4.0) + advance;
    p.text(clock_style, &clock, x, baseline, 0.0);
    p.bar.push(text_box(p, &clock_style, x, advance, baseline));
}

/// `.prog`: the line with chapter cuts, no position dot; under the cursor it thickens and
/// `.hov` names the time and chapter there, right over the line. One row lays it along the
/// bottom edge, two rows between the elapsed and the total time.
fn progress(p: &mut Page, state: &UiState, data: &UiData, bar: &Bar, measure: &mut Measure) {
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
    let snapped = match (hover, duration) {
        (Some(hx), Some(d)) => {
            let (secs, idx) = snap_chapter_detent(hx, left, length, d, &data.chapters, p.density());
            let sx = if idx.is_some() { at(secs) } else { hx };
            Some((sx, secs, idx))
        }
        _ => None,
    };
    if let Some((sx, _, _)) = snapped {
        p.fill(played, top, sx.max(played), bottom, white(0.62));
    }
    if duration.is_some() {
        let cut = p.f(5.0, 2.0);
        let snapped_idx = snapped.and_then(|(_, _, idx)| idx);
        for (i, chapter) in data.chapters.iter().enumerate() {
            if chapter.start > 0.0 {
                let x = at(chapter.start) - cut * 0.4;
                if snapped_idx == Some(i) {
                    let lift = p.f(4.0, 2.0);
                    p.fill(x, top - lift, x + cut, bottom, white(0.92));
                } else {
                    p.fill(x, top, x + cut, bottom, black(0.9));
                }
            }
        }
    }

    let (Some((x, seconds, snapped_idx)), Some(duration)) = (snapped, duration) else {
        return;
    };
    let thumb_d = p.f(20.0, 12.0).round() as u32;
    let half_d = (thumb_d as f32 / 2.0).ceil();
    let thumb_y = ((top + bottom) / 2.0)
        .clamp(half_d, (p.height - half_d).max(half_d))
        .round() as i32;
    p.shape(Shape::circle(
        x.round() as i32,
        thumb_y,
        thumb_d,
        white(1.0),
    ));
    let time_style = p.style(30.0, 500.0, white(1.0));
    let chapter_style = p.style(30.0, 400.0, white(DIM)).italic();
    let time = time_text(seconds, Some(duration));
    let chapter = snapped_idx
        .and_then(|i| data.chapters.get(i))
        .or_else(|| data.chapter_at(seconds))
        .map(|c| format!("· {}", c.name));
    let gap = chapter.as_ref().map_or(0.0, |_| 0.3 * time_style.size);
    let time_width = measure(&time_style, &time, 0.0);
    // Centered on the cursor, sliding in at the ends: between the two times in two rows.
    let (from, to) = if bar.rows == 1 {
        (p.v(16.0), p.width - p.v(16.0))
    } else {
        bar.line
    };
    let chapter = chapter.map(|c| {
        let room = to - from - time_width - gap;
        fit(&c, &chapter_style, room, measure)
    });
    let chapter_width = chapter
        .as_ref()
        .map_or(0.0, |c| measure(&chapter_style, c, 0.0));
    let width = time_width + gap + chapter_width;
    let left = (x - width / 2.0).min(to - width).max(from);
    let mut baseline = top - p.f(13.0, 5.0);
    // In a small window the buttons, held at their floor, reach down to the label: over the row.
    let buttons = bar.center + bar.play / 2.0;
    if bar.rows == 1 && buttons > baseline - ASCENT * time_style.size {
        baseline = p.bar_top() - p.f(13.0, 5.0) - DESCENT * time_style.size;
    }
    p.text(time_style, &time, left, baseline, 0.0);
    if let Some(chapter) = chapter {
        let at = left + time_width + gap;
        p.text(chapter_style, &chapter, at, baseline, 0.0);
    }
}

/// The style and baseline of the line a notice takes between an open panel and the time.
pub(super) fn notice_line(p: &Page) -> (TextStyle, f32) {
    let style = p.style(34.0, 400.0, white(1.0)).italic();
    let baseline =
        (p.height - p.v(1440.0 - 1250.0)).min(p.bar_top() - p.f(40.0, 12.0) - DESCENT * style.size);
    (style, baseline)
}

/// Adds `text` to the last of `lines`, or to a new one: whole where it fits, else by its words,
/// a word wider than a line by the parts of a file's name (its extension stays with the last
/// one) and those by their letters.
fn flow(lines: &mut Vec<String>, text: &str, level: u8, fits: &mut dyn FnMut(&str) -> bool) {
    let last = lines.last_mut().unwrap();
    if fits(&format!("{last}{text}")) {
        return last.push_str(text);
    }
    if fits(text) || level == 3 {
        return lines.push(text.to_owned());
    }
    let extension = text.rfind('.');
    let mut start = 0;
    for (i, c) in text.char_indices() {
        let end = i + c.len_utf8();
        let gap = match level {
            0 => c == ' ',
            1 => matches!(c, '_' | '-' | ']') || c == '.' && Some(i) != extension,
            _ => true,
        };
        if gap || end == text.len() {
            flow(lines, &text[start..end], level + 1, fits);
            start = end;
        }
    }
}

/// `text` on at most `max` lines of `room`. What does not fit leaves from the middle: the
/// captures of an episode differ at the end of their names.
fn wrap_name(
    text: &str,
    style: &TextStyle,
    room: f32,
    max: usize,
    measure: &mut Measure,
) -> Vec<String> {
    let mut wrap = |text: &str| -> Vec<String> {
        let mut lines = vec![String::new()];
        flow(&mut lines, text, 0, &mut |line| {
            measure(style, line.trim_end(), 0.0) <= room
        });
        lines.iter().map(|line| line.trim().to_owned()).collect()
    };
    let whole = wrap(text);
    if whole.len() <= max {
        return whole;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut cut = |keep: usize| {
        let head: String = chars[..keep.div_ceil(2)].iter().collect();
        let tail: String = chars[chars.len() - keep / 2..].iter().collect();
        wrap(&format!("{}…{}", head.trim_end(), tail.trim_start()))
    };
    // The most letters that still fit.
    let (mut kept, mut over) = (0, chars.len());
    while over - kept > 1 {
        let keep = kept.midpoint(over);
        if cut(keep).len() <= max {
            kept = keep;
        } else {
            over = keep;
        }
    }
    cut(kept)
}

/// The one notice: what changed over its new value, right-aligned on the middle rows. Every
/// notice has this size and this place, but over an open `panel` it takes one line under it.
fn quick_notice(p: &mut Page, notice: Notice, data: &UiData, panel: bool, measure: &mut Measure) {
    let w = p.width;
    let setting = match notice {
        Notice::NotSaved => Some(Msg::NotSaved.text(p.lang)),
        Notice::NotApplied => Some(Msg::NotApplied.text(p.lang)),
        Notice::CannotOpen => Some(Msg::CannotOpen.text(p.lang)),
        _ => None,
    };
    if let Some(text) = setting {
        // One line at the right edge between the panel and the time, clamped to screen width.
        let (style, baseline) = notice_line(p);
        let text = fit(text, &style, (w - 2.0 * p.v(EDGE)).max(0.0), measure);
        let x = w - p.v(EDGE) - measure(&style, &text, 0.0);
        p.text(style, &text, x, baseline, 0.0);
        return;
    }
    let lang = p.lang;
    let masc = |on: bool| if on { Msg::OnMasc } else { Msg::OffMasc }.text(lang);
    let fem = |on: bool| if on { Msg::OnFem } else { Msg::OffFem }.text(lang);
    let mut ink = white(1.0);
    let mut detail: Option<&str> = None;
    // What changed, and what it is now. A jump says both by itself.
    let (label, value): (&str, Cow<str>) = match notice {
        Notice::NotSaved | Notice::NotApplied | Notice::CannotOpen => return,
        Notice::Volume => {
            if data.volume > 100 && !data.muted {
                ink = AMBER;
            }
            let value = if data.muted {
                Msg::Muted.text(lang).into()
            } else {
                data.volume.to_string().into()
            };
            (Msg::Volume.text(lang), value)
        }
        Notice::Seek(seconds) => ("", Notice::seek_text(seconds, lang).into()),
        Notice::Speed(hundredths) => (
            Msg::Speed.text(lang),
            Notice::speed_text(hundredths, lang).into(),
        ),
        Notice::SubDelay(ms) => (Msg::HelpSubDelay.text(lang), Notice::delay_text(ms).into()),
        Notice::SubScale(pct) => (Msg::HelpSubScale.text(lang), format!("{pct}%").into()),
        Notice::SubOffset(pct) => (
            Msg::HelpSubOffset.text(lang),
            if pct > 0 {
                format!("+{pct}%")
            } else if pct < 0 {
                format!("\u{2212}{}%", pct.unsigned_abs())
            } else {
                "0%".into()
            }
            .into(),
        ),
        Notice::AudioDelay(ms) => (
            Msg::HelpAudioDelay.text(lang),
            Notice::delay_text(ms).into(),
        ),
        Notice::Screenshot => {
            detail = data.screenshot_name.as_deref();
            (Msg::Screenshot.text(lang), Msg::Saved.text(lang).into())
        }
        Notice::Loop(on) => (Msg::Loop.text(lang), fem(on).into()),
        Notice::NightMode(on) => (Msg::NightMode.text(lang), masc(on).into()),
        Notice::OnTop(on) => (Msg::HelpOnTop.text(lang), masc(on).into()),
        Notice::Ab(on) => (Msg::AbCompare.text(lang), fem(on).into()),
        Notice::HudPin(on) => (Msg::HelpHudPin.text(lang), masc(on).into()),
        Notice::Reset => (
            Msg::Overrides.text(lang),
            Msg::OverridesReset.text(lang).into(),
        ),
        Notice::Aspect(aspect) => (
            Msg::Aspect.text(lang),
            match aspect {
                crate::display_shape::AspectOverride::Auto => Msg::AspectAuto.text(lang).into(),
                other => other.label().into(),
            },
        ),
        Notice::Interp(mode) => (
            Msg::Motion.text(lang),
            match mode {
                Some(crate::interp::Mode::Off) => Msg::OffMasc,
                Some(crate::interp::Mode::Steady) => Msg::Light,
                Some(crate::interp::Mode::Camera) => Msg::Camera,
                Some(crate::interp::Mode::All) => Msg::FullMasc,
                None => Msg::Unavailable,
            }
            .text(lang)
            .into(),
        ),
        Notice::DolbyVisionProfile5 => {
            detail = Some(Msg::DolbyVisionProfile5Detail.text(lang));
            (
                Msg::DolbyVision.text(lang),
                Msg::DolbyVisionProfile5.text(lang).into(),
            )
        }
        Notice::SecondarySubtitle => {
            let shown = data.subtitles.iter().find(|t| t.secondary);
            detail = shown.and_then(|t| t.detail.as_deref());
            (
                Msg::SecondarySubtitle.text(lang),
                shown
                    .map_or(Msg::NoneFem.text(lang), |t| t.name.as_str())
                    .into(),
            )
        }
        Notice::Audio | Notice::AudioFallback | Notice::Subtitle => {
            let (label, items, empty) = match notice {
                Notice::Audio => (Msg::Audio, &data.audio, Msg::NoAudio),
                Notice::AudioFallback => (Msg::AudioFallback, &data.audio, Msg::NoAudio),
                _ => (Msg::Subtitles, &data.subtitles, Msg::NoSubtitles),
            };
            let shown = items.iter().find(|t| t.active);
            detail = shown.and_then(|t| {
                if notice == Notice::AudioFallback {
                    data.audio_fallback_detail.as_deref()
                } else {
                    t.detail.as_deref()
                }
            });
            (
                label.text(lang),
                shown.map_or(empty.text(lang), |t| t.name.as_str()).into(),
            )
        }
    };
    let right = w - p.v(EDGE);
    if panel {
        let (line, baseline) = notice_line(p);
        let tone = |color, italic| TextStyle {
            color,
            italic,
            ..line
        };
        let gap = 0.45 * line.size;
        let mut room = (w - 2.0 * p.v(EDGE)).max(0.0);
        let mut words = Vec::new();
        for (style, text) in [
            (tone(white(SOFT), true), label),
            (tone(ink, false), &*value),
        ] {
            let text = fit(text, &style, room, measure);
            let advance = measure(&style, &text, 0.0);
            if advance > 0.0 {
                room -= advance + gap;
                words.push((style, text, advance));
            }
        }
        // What does not fit the right column, a long file name, stays out: cut it says little,
        // and whole it runs over the subtitles.
        if let Some(text) = detail {
            let style = tone(white(SOFT), false);
            let advance = measure(&style, text, 0.0);
            let used: f32 = words.iter().map(|w| w.2 + gap).sum();
            if used + advance <= p.v(928.0) {
                words.push((style, text.into(), advance));
            }
        }
        let mut x = right;
        for (style, text, advance) in words.iter().rev() {
            x -= advance;
            p.text(*style, text, x, baseline, 0.0);
            x -= gap;
        }
        return;
    }
    let detail_style = p.style(38.0, 400.0, white(0.85));
    let detail = wrap_name(
        detail.unwrap_or_default(),
        &detail_style,
        p.v(760.0),
        3,
        measure,
    );
    let widest = detail
        .iter()
        .map(|line| measure(&detail_style, line, 0.0))
        .fold(0.0, f32::max);
    // One continuous shade down the whole side, so the words read over a bright scene: wide
    // enough for the longest line to start where it is dark.
    let reach = p.v(1060.0).max((p.v(EDGE) + widest) / 0.38).min(w);
    let side = p.rect(w - reach, 0.0, w, p.height);
    p.vignette_in(
        side,
        GradientDir::Horizontal,
        &[(0.0, 0.0), (0.35, 0.16), (0.62, 0.44), (1.0, 0.72)],
        &[(0.0, 1.0), (1.0, 1.0)],
    );
    let label_style = p.style(38.0, 400.0, white(0.9)).italic();
    let value_style = p.style(84.0, 350.0, ink).opsz(72.0);
    for (style, text, row) in [(label_style, label, 678.0), (value_style, &*value, 763.0)] {
        if !text.is_empty() {
            let text = fit(text, &style, p.v(760.0), measure);
            let x = right - measure(&style, &text, 0.0);
            p.text(style, &text, x, p.mid(row), 0.0);
        }
    }
    for (n, text) in detail.iter().enumerate().filter(|(_, t)| !t.is_empty()) {
        let x = right - measure(&detail_style, text, 0.0);
        let baseline = p.mid(826.0) + n as f32 * 1.2 * detail_style.size;
        p.text(detail_style, text, x, baseline, 0.0);
    }
    if notice == Notice::Volume {
        let width = p.v(300.0);
        let at = (right - width, p.mid(804.0));
        volume_track(p, data, at, width, p.f(6.0, 3.0));
    }
}

/// The audio and subtitle lists the file has; [`super::panels::tracks`] lays them out.
fn tracks_panel(p: &mut Page, state: &UiState, data: &UiData, measure: &mut Measure) {
    let mut columns: Vec<(&str, &[TrackItem], bool)> = Vec::new();
    if !data.audio.is_empty() {
        columns.push((Msg::Audio.text(p.lang), &data.audio, true));
    }
    // Only "Sem legenda" (or Audio Mode) means there are no subtitles to choose.
    if !data.audio_only && data.subtitles.iter().any(|t| t.id.is_some() || t.external) {
        columns.push((Msg::Subtitles.text(p.lang), &data.subtitles, false));
    }
    if columns.is_empty() {
        let style = p.style(34.0, 400.0, white(DIM)).italic();
        let text = Msg::NoTracks.text(p.lang);
        let tw = measure(&style, text, 0.0);
        let x = ((p.width - tw) / 2.0).max(p.v(EDGE));
        // Clear of the episode's title on a low window.
        let y = (p.height / 2.0).max(p.header + p.v(88.0));
        p.text(style, text, x, y, 0.0);
        return;
    }
    super::panels::tracks(p, state, &columns, data.night_mode, measure);
}

/// The stats overlay (`i`), over the playing picture: the file's name, then the stages the
/// picture goes through, down a rail. A lit node works on the picture and a hollow one is off;
/// amber, a ring with the reason in words, is only for what the player gave up by itself. The
/// dotted connectors carry the picture rate: their dots are as dense as the rate. It keeps to
/// the top left corner, over `bottom`, on shades of its own; the file's name ends before
/// `row_end`, where the header's own parts start.
fn stats_overlay(
    p: &mut Page,
    info: &Pipeline,
    bottom: f32,
    row_end: Option<f32>,
    measure: &mut Measure,
) {
    // The rail's measures: the rings' 38 px box never under the 20 px icon floor.
    let rs = p.v(1.0).max(20.0 * p.density() / 38.0);
    let r = |design: f32| design * rs;
    let even = |px: f32| ((px / 2.0).round() * 2.0).max(2.0) as u32;
    let file_style = p.style_min(40.0, FLOOR_PRIMARY, 400.0, white(1.0));
    let label_style = p.style(36.0, 430.0, white(1.0));
    let value_style = p.style(30.0, 420.0, white(0.92));
    let detail_style = p.style(25.0, 400.0, white(SOFT));
    let why_style = p.style(25.0, 400.0, AMBER).italic();
    let rate_style = detail_style.italic();
    // The distances between the lines, growing with text held at its floor.
    let k = detail_style.size / 25.0;

    let left = p.v(EDGE);
    let cx = (left + r(11.0)).round() as i32;
    let label_x = left + r(60.0);
    let label_width = info
        .stages
        .iter()
        .flat_map(|s| {
            let rate = s.out.as_ref().and_then(|c| c.text.as_deref());
            [
                measure(&label_style, &s.label, 0.0),
                rate.map_or(0.0, |t| measure(&rate_style, t, 0.0)),
            ]
        })
        .fold(0.0, f32::max);
    let fig_x = (label_x + label_width + p.v(48.0)).max(p.v(406.0));
    let room = (p.width - fig_x - p.v(48.0)).max(0.0);

    // Each stage's own line, down from the first one's, and where its words end.
    let plan = |details: bool, full: bool| -> Vec<(f32, f32)> {
        let steps = if full {
            [107.0, 140.0, 173.0]
        } else {
            [82.0, 98.0, 133.0]
        };
        let mut next = 0.0;
        let lines = info.stages.iter().map(|s| {
            let detail = details && (s.detail.is_some() || s.cost.is_some());
            let under = usize::from(detail) + usize::from(s.why.is_some());
            let line = next;
            next += k * steps[under];
            (line, line + k * [21.0, 53.0, 88.0][under])
        });
        lines.collect()
    };
    let file_line = p.v(116.0) - p.header_lift();
    let first = |file: bool| {
        if file {
            file_line + 67.0 * k
        } else {
            p.v(72.0) - p.header_lift() + 21.0 * k
        }
    };
    // Too tall for the window: the stages close up first, then the file name goes, then the
    // second lines; what still does not fit is left out from the bottom.
    let (details, file, lines) = [
        (true, true, true),
        (true, true, false),
        (true, false, false),
    ]
    .into_iter()
    .map(|(details, file, full)| (details, file, plan(details, full)))
    .find(|(_, file, lines)| {
        let end = lines.last().map_or(0.0, |&(_, end)| end);
        first(*file) + end <= bottom
    })
    .unwrap_or_else(|| (false, false, plan(false, false)));
    let mut first = first(file);
    if super::panels::one_column(p) {
        // On the line where the other panels' section names stand, as far as the room goes.
        let end = lines.last().map_or(0.0, |&(_, end)| end);
        let names = p.panel_top() + super::panels::names_line(p) / 2.0;
        first = first.max(names.min(bottom - end));
    }
    let lines: Vec<(f32, f32)> = lines
        .into_iter()
        .map(|(line, end)| (first + line, first + end))
        .take_while(|&(_, end)| end <= bottom)
        .collect();

    // The corner's shade, a vertical gradient under a horizontal mask.
    let widest = info
        .stages
        .iter()
        .flat_map(|s| [s.value.as_deref(), s.detail.as_deref(), s.why.as_deref()])
        .flatten()
        .map(|t| measure(&value_style, t, 0.0))
        .fold(0.0, f32::max)
        .min(room);
    let end = lines.last().map_or(first, |&(_, end)| end);
    let shade = p.rect(
        0.0,
        0.0,
        (fig_x + widest + p.v(600.0)).max(p.v(1500.0)).min(p.width),
        (end + p.v(244.0)).min(p.height),
    );
    p.vignette(
        shade,
        &[(0.0, 0.80), (0.72, 0.70), (1.0, 0.0)],
        &[(0.0, 1.0), (0.5, 0.85), (1.0, 0.0)],
    );
    if file {
        let right = row_end.map_or(p.width - p.v(48.0), |end| end - p.f(24.0, 12.0));
        let name = fit(&info.file, &file_style, (right - left).max(0.0), measure);
        // The name's shade gives out only past its last letter.
        let end = left + measure(&file_style, &name, 0.0);
        let width = (end / 0.8).min(p.width);
        let shade = p.rect(0.0, 0.0, width, p.v(230.0));
        p.vignette(
            shade,
            &[(0.0, 0.78), (0.5, 0.62), (1.0, 0.0)],
            &[(0.0, 1.0), (end / width, 0.92), (1.0, 0.0)],
        );
        p.text(file_style, &name, left, file_line, 0.0);
    }

    // A figure's text at its place; returns its width.
    let mut figure = |p: &mut Page, style: TextStyle, text: &str, baseline: f32| {
        let text = fit(text, &style, room, measure);
        p.text(style, &text, fig_x, baseline, 0.0);
        measure(&style, &text, 0.0)
    };
    for (i, (stage, &(line, _))) in info.stages.iter().zip(&lines).enumerate() {
        let cy = line.round() as i32;
        let ring = |side: f32, color: u32| {
            let disc = Shape::circle(cx, cy, even(r(side)), color);
            Shape::ring(disc.rect, disc.radius, r(2.5), color)
        };
        match stage.node {
            Node::On => p.shape(Shape::circle(cx, cy, even(r(32.0)), white(0.16))),
            Node::Stepped => p.shape(ring(34.5, AMBER)),
            Node::Off => {
                let by_itself = stage.why.is_some();
                let color = if by_itself { AMBER } else { white(FAINT) };
                p.shape(Shape::circle(cx, cy, even(r(14.0)), rgba(0, 0, 0, 0.40)));
                p.shape(ring(16.5, color));
            }
        }
        let lit = |style: TextStyle| match stage.node {
            Node::Off => TextStyle {
                color: white(FAINT),
                ..style
            },
            _ => style,
        };
        if stage.node != Node::Off {
            p.shape(Shape::circle(cx, cy, even(r(16.0)), white(1.0)));
        }
        p.text(lit(label_style), &stage.label, label_x, line + 9.0 * k, 0.0);
        if let Some(value) = &stage.value {
            figure(p, lit(value_style), value, line + 8.0 * k);
        }
        let mut under = line + 46.0 * k;
        if let Some(detail) = stage.detail.as_ref().filter(|_| details) {
            figure(p, detail_style, detail, under);
            under += 35.0 * k;
        } else if let Some(cost) = stage.cost.as_ref().filter(|_| details) {
            let text = figure(p, detail_style, &cost.text, under);
            // The time of one refresh as a line, the part of it this takes filled in.
            let from = fig_x + (text + r(16.0)).max(r(84.0));
            if let Some(share) = cost.share
                && from + r(140.0) <= fig_x + room
            {
                let mid = cy as f32 + 32.0 * k;
                let filled = from + r(140.0) * share.clamp(0.0, 1.0);
                p.fill(
                    from,
                    mid - r(1.0),
                    from + r(140.0),
                    mid + r(1.0),
                    white(0.34),
                );
                p.fill(from, mid - r(2.0), filled, mid + r(2.0), white(1.0));
            }
            under += 35.0 * k;
        }
        if let Some(why) = &stage.why {
            figure(p, why_style, why, under);
        }

        let (Some(out), Some(&(next, _))) = (&stage.out, lines.get(i + 1)) else {
            continue;
        };
        // Dots as dense as the rate: 12 px apart at 23.976, 5.5 at 165.
        let dot = even(r(4.0));
        let pitch = r(12.0 * (23.976 / out.per_second.unwrap_or(23.976)).powf(0.4) as f32)
            .max(dot as f32 + 1.5);
        let color = white(if out.dim { 0.30 } else { 0.90 });
        let mut at = line + r(24.0);
        while at <= next - r(24.0) {
            p.shape(Shape::circle(cx, at.round() as i32, dot, color));
            at += pitch;
        }
        if let Some(text) = &out.text {
            let baseline = (line + next) / 2.0 + 0.25 * rate_style.size;
            p.text(rate_style, text, label_x, baseline, 0.0);
        }
    }
}

/// `text` in lines no wider than `room`, broken between its `separator`-joined parts; a part
/// wider than the room alone is cut with an ellipsis.
pub(super) fn wrap_parts(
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

/// The words of `key`'s choices, in the order of [`crate::settings::Settings::active`].
pub fn choice_names(key: Key, lang: UiLang) -> Vec<&'static str> {
    use Msg::*;
    let msgs: &[Msg] = match key {
        Key::AudioLang
        | Key::SubLang
        | Key::SubStyle
        | Key::SubSecondaryStyle
        | Key::SubScale
        | Key::SubOffset
        | Key::Volume => &[],
        Key::UiLang => return UiLang::ALL.iter().map(|l| l.endonym()).collect(),
        Key::ImageQuality => &[Original, Basic, Debanded, Restored, Redrawn],
        Key::ImageDeband => &[Full, BandsOnly, OffFem],
        Key::ImageClean
        | Key::ImageDering
        | Key::ImageDenoise
        | Key::ImageGrainGuard
        | Key::ImageGrain
        | Key::ImageChromaGuided
        | Key::Resume
        | Key::ClickPause
        | Key::StillLock
        | Key::SubStyleAss
        | Key::SubUseMargins
        | Key::SubStripSdh
        | Key::KeepOpen
        | Key::NightMode => &[OnMasc, OffMasc],
        Key::SubHdrNits => &[Nits100, Nits150, Nits203],
        Key::SubSecondaryMode => &[SubSecSame, SubSecSmaller, SubSecSubtle],
        Key::ImageEdgeUpscale | Key::AutoUpdate => &[OnFem, OffFem],
        Key::HdrOutput => &[Auto, OffFem],
        Key::Hwdec => &[Auto, Never],
        Key::SteadyOversample | Key::CadenceDedup | Key::Deinterlace | Key::MeasurePeak => {
            &[Auto, OffMasc]
        }
        Key::SubSize => &[Small, Medium, Large],
        Key::SubPosition => &[Bottom, Top],
        Key::AutoplayNext => &[AutoplayOn, OffMasc],
        Key::Pacing => &[Auto, Nearest],
        Key::Interp => &[OffMasc, Light, Camera, FullMasc],
        Key::ImageNeural => &[OffFem, Auto, Anime, Film],
    };
    msgs.iter().map(|m| m.text(lang)).collect()
}

/// Dedicated Audio Mode screen: opaque dark surface, centered framed cover art (or vector
/// disc placeholder), title/subtitle/detail, without any subtitle labels.
fn audio_mode(p: &mut Page, data: &UiData, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    let fallback_title = data
        .episode
        .titulo
        .as_deref()
        .or(data.episode.serie.as_deref())
        .unwrap_or("");
    let (cover, title, subtitle, detail) = match &data.audio_mode {
        Some(v) => (
            v.cover.as_ref(),
            v.title.as_str(),
            v.subtitle.as_deref(),
            v.detail.as_deref(),
        ),
        None => (
            None,
            fallback_title,
            Some(Msg::AudioOnly.text(p.lang)),
            None,
        ),
    };
    let art_side = p.v(460.0).min(h * 0.44).min(w * 0.56).max(p.f(140.0, 96.0));
    let title_style = p
        .style_min(64.0, FLOOR_PRIMARY, 380.0, white(1.0))
        .opsz(72.0);
    let sub_style = p.style_min(34.0, FLOOR_PRIMARY, 400.0, white(DIM)).italic();
    let detail_style = p.style_min(24.0, FLOOR_TEXT, 420.0, white(FAINT));
    let gap_after_art = p.f(44.0, 18.0);
    let text_h = title_style.size * 1.15
        + if subtitle.is_some() {
            p.f(10.0, 4.0) + sub_style.size * 1.15
        } else {
            0.0
        }
        + if detail.is_some() {
            p.f(10.0, 4.0) + detail_style.size * 1.2
        } else {
            0.0
        };
    let bar_reserve = p.v(210.0).max(p.f(120.0, 88.0));
    let usable_h = (h - bar_reserve).max(art_side + text_h);
    let block_h = art_side + gap_after_art + text_h;
    let art_top = ((usable_h - block_h) / 2.0).max(p.f(56.0, 28.0));
    let art_left = ((w - art_side) / 2.0).round();
    let radius = p.f(14.0, 8.0);
    let outer = p.rect(art_left, art_top, art_left + art_side, art_top + art_side);
    let inner = p.rect(
        art_left + 1.0,
        art_top + 1.0,
        art_left + art_side - 1.0,
        art_top + art_side - 1.0,
    );
    p.shape(Shape::solid(outer, radius, white(0.14)));
    p.shape(Shape::solid(
        inner,
        (radius - 1.0).max(0.0),
        rgba(16, 17, 23, 1.0),
    ));
    if let Some(pic) = cover {
        p.picture(pic, inner, (radius - 1.0).max(0.0));
    } else {
        // Minimal concentric vector disc placeholder.
        let cx = (art_left + art_side / 2.0).round() as i32;
        let cy = (art_top + art_side / 2.0).round() as i32;
        let d_outer = (art_side * 0.56).round() as u32;
        let d_mid = (art_side * 0.22).round() as u32;
        let d_hole = (art_side * 0.08).round() as u32;
        p.shape(Shape::circle(cx, cy, d_outer, rgba(255, 255, 255, 0.12)));
        p.shape(Shape::circle(
            cx,
            cy,
            d_outer.saturating_sub(2),
            rgba(22, 23, 30, 1.0),
        ));
        p.shape(Shape::circle(cx, cy, d_mid, white(0.20)));
        p.shape(Shape::circle(cx, cy, d_hole, rgba(16, 17, 23, 1.0)));
    }
    let room = (w - 2.0 * p.v(EDGE)).max(120.0 * p.density());
    let mut y = art_top + art_side + gap_after_art;
    let shown_title = fit(title, &title_style, room, measure);
    let tw = measure(&title_style, &shown_title, 0.0);
    let t_base = baseline_in(y, title_style.size * 1.15, title_style.size);
    p.text(title_style, &shown_title, (w - tw) / 2.0, t_base, 0.0);
    y += title_style.size * 1.15;
    if let Some(sub) = subtitle {
        y += p.f(10.0, 4.0);
        let shown_sub = fit(sub, &sub_style, room, measure);
        let sw = measure(&sub_style, &shown_sub, 0.0);
        let s_base = baseline_in(y, sub_style.size * 1.15, sub_style.size);
        p.text(sub_style, &shown_sub, (w - sw) / 2.0, s_base, 0.0);
        y += sub_style.size * 1.15;
    }
    if let Some(det) = detail {
        y += p.f(10.0, 4.0);
        let shown_det = fit(det, &detail_style, room, measure);
        let dw = measure(&detail_style, &shown_det, 0.0);
        let d_base = baseline_in(y, detail_style.size * 1.2, detail_style.size);
        p.text(detail_style, &shown_det, (w - dw) / 2.0, d_base, 0.0);
    }
}

/// Where the status chips stand: left of the minimize button on its row, or under the window
/// controls when they would take the title's room.
struct Chips {
    /// Index in `UiData::status_chips`, left edge and width, from the right.
    boxes: Vec<(usize, f32, f32)>,
    top: f32,
    height: f32,
    on_row: bool,
}

impl Chips {
    fn left(&self) -> Option<f32> {
        self.boxes.last().map(|b| b.1)
    }
}

fn chip_style(p: &Page) -> TextStyle {
    p.style_min(22.0, FLOOR_TEXT, 500.0, AMBER)
}

/// The baseline that sets capitals of `size` in the middle of a row at `center`.
pub(super) fn pill_baseline(center: f32, size: f32) -> f32 {
    center + 0.34 * size
}

fn place_chips(p: &Page, data: &UiData, measure: &mut Measure) -> Chips {
    let style = chip_style(p);
    let (pad, gap) = (p.f(16.0, 10.0), p.f(12.0, 8.0));
    let height = p.f(37.0, FLOOR_TARGET).round();
    let edge = p.v(EDGE);
    let widths: Vec<f32> = data
        .status_chips
        .iter()
        .map(|c| (measure(&style, &c.label, 0.0) + 2.0 * pad).max(FLOOR_TARGET * p.density()))
        .collect();
    let total = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let center = window_controls_metrics(p).3.1;
    let row_right = p.width - window_controls_right_extent(p) - p.f(30.0, 10.0);
    let on_row = row_right - total >= 0.55 * p.width;
    let (mut right, top) = if on_row {
        (row_right, (center - height / 2.0).round())
    } else {
        (p.width - edge, window_controls_bottom(p) + p.f(16.0, 10.0))
    };
    let mut boxes = Vec::new();
    for (i, width) in widths.into_iter().enumerate().rev() {
        let left = right - width;
        if left < edge {
            break;
        }
        boxes.push((i, left, width));
        right = left - gap;
    }
    Chips {
        boxes,
        top,
        height,
        on_row,
    }
}

/// A rounded label with a one-pixel outline, its text set by the caller.
pub(super) fn pill(p: &mut Page, rect: Rect, radius: f32, fill: u32, border: u32) {
    p.shape(Shape::solid(rect, radius, fill));
    p.shape(Shape::ring(
        rect,
        radius,
        p.density().round().max(1.0),
        border,
    ));
}

/// Clickable amber status pills: what is out of the ordinary in this session.
fn status_chips(p: &mut Page, state: &UiState, data: &UiData, chips: &Chips) {
    let style = chip_style(p);
    let pad = p.f(16.0, 10.0);
    let base = pill_baseline(chips.top + chips.height / 2.0, style.size);
    for &(i, left, width) in &chips.boxes {
        let chip = &data.status_chips[i];
        let rect = p.rect(left, chips.top, left + width, chips.top + chips.height);
        let (fill, border) = if super::panels::hovered(state, rect) {
            (rgba(32, 27, 18, 0.88), rgba(245, 165, 36, 0.85))
        } else {
            (rgba(18, 16, 12, 0.78), rgba(245, 165, 36, 0.50))
        };
        pill(p, rect, chips.height / 2.0, fill, border);
        p.text(style, &chip.label, left + pad, base, 0.0);
        p.hits.push(HitRect {
            rect,
            action: Action::Chip(chip.action),
        });
    }
}

/// The A/B curtain: the line, its handle and the name of each side, under the controls.
fn curtain(p: &mut Page, split: f32, treated: &str, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    let x = (split.clamp(0.0, 1.0) * w).round();
    let half = p.density().round().max(1.0);
    // The line fades out before the bar; its dark edge keeps it in sight over a white picture.
    for (reach, color, faded) in [
        (2.0 * half, black(0.45), black(0.0)),
        (half, white(0.8), white(0.0)),
    ] {
        let solid = p.rect(x - reach, 0.0, x + reach, 0.7 * h);
        p.shape(Shape::solid(solid, 0.0, color));
        p.shape(Shape {
            color_b: faded,
            ..Shape::solid(p.rect(x - reach, 0.7 * h, x + reach, 0.8 * h), 0.0, color)
        });
    }
    let center = (h / 2.0).round();
    let radius = p.f(11.0, 8.0).round();
    let stroke = p.f(1.0, 1.0).round().max(1.0);
    let disc = |r: f32| Rect {
        x: (x - r) as i32,
        y: (center - r) as i32,
        w: (2.0 * r) as u32,
        h: (2.0 * r) as u32,
    };
    let edge = radius + stroke;
    p.shape(Shape::solid(disc(edge), edge, black(0.45)));
    p.shape(Shape::solid(disc(radius), radius, white(0.92)));
    let style = p.style_min(22.0, FLOOR_TEXT, 500.0, white(1.0));
    let (pad, away, height) = (p.f(16.0, 10.0), p.f(28.0, 18.0), p.f(37.0, 24.0).round());
    let base = pill_baseline(center, style.size);
    let original = Msg::Original.text(p.lang);
    for (name, on_left) in [(original, true), (treated, false)] {
        let width = measure(&style, name, 0.0) + 2.0 * pad;
        let left = if on_left { x - away - width } else { x + away };
        // A side dragged too narrow for its name goes without.
        if left < pad || left + width > w - pad {
            continue;
        }
        let top = center - height / 2.0;
        let rect = p.rect(left, top, left + width, top + height);
        pill(p, rect, height / 2.0, PILL, PILL_BORDER);
        p.text(style, name, left + pad, base, 0.0);
    }
}

/// The measuring screen over the first video on a new card (`telas/v2/variant-b`): the load
/// drawn by a pen as it is measured, under the limit's hairline; each choice given up written
/// struck where it fell; the pair that fits on the settled line. Then the line flattens and
/// falls to the seek bar while the pen rewinds to the start.
fn fit_screen(p: &mut Page, fit: &super::data::FitView, data: &UiData, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    let span = |v: f32, a: f32, b: f32| ((v - a) / (b - a)).clamp(0.0, 1.0);
    let smooth = |k: f32| k * k * (3.0 - 2.0 * k);
    let ease = |k: f32| 1.0 - (1.0 - k).powi(3);
    let lerp = |a: f32, b: f32, k: f32| a + (b - a) * k;
    let shown = ease(span(fit.t, 0.0, 0.4));
    let flat = smooth(span(fit.hold, 0.45, 0.65));
    let fall = smooth(span(fit.hold, 0.6, 1.0));
    let stay = 1.0 - smooth(span(fit.hold, 0.45, 0.7));

    p.fill(0.0, 0.0, w, h, rgba(5, 6, 9, 0.66 * shown * (1.0 - fall)));
    let band = p.rect(0.0, p.mid(180.0), w, p.mid(940.0));
    let k = 0.34 * shown * (1.0 - fall);
    p.vignette(
        band,
        &[(0.0, 0.0), (0.3, k), (0.7, k), (1.0, 0.0)],
        &[(0.0, 1.0), (1.0, 1.0)],
    );
    corners(p, true);
    let clear = p.width - window_controls_right_extent(p);
    episode(p, data, clear, measure);

    // The load on the 1440 page: 0 at row 1000, the 0.8 limit at row 636, a heavier load
    // eased under the top so a struggling card still reads as a line.
    let (floor_row, height) = (p.mid(1000.0), p.v(490.0));
    let row = move |load: f32| floor_row - height * 1.6 * (load.max(0.0) / 1.6).tanh();
    let limit = row(0.8);
    let speed = p.v(520.0);
    let pen_end = w - p.v(96.0);
    let shift = (fit.t * speed - pen_end).max(0.0);
    let pen = fit.t * speed - shift;
    let per = fit.tick * speed;
    let last = fit.trace.last().copied().unwrap_or(0.0);
    let rest = row(last);
    let bar = h - p.v(5.0);
    let trace_at = |x: f32| {
        let s = ((x + shift) / per).max(0.0);
        let i = s.floor() as usize;
        let at = |i: usize| fit.trace.get(i).copied().unwrap_or(last);
        lerp(at(i), at(i + 1), s.fract())
    };
    let y_at = |x: f32| {
        let y = if x <= pen { row(trace_at(x)) } else { rest };
        lerp(lerp(y, rest, flat), bar, fall)
    };

    let hairline = ease(span(fit.t, 0.05, 0.65));
    let half = p.v(1.0).max(0.5);
    p.fill(
        0.0,
        limit - half,
        w * hairline,
        limit + half,
        white(0.30 * stay),
    );

    // The line, in columns a few pixels wide, each spanning the rise from the one before.
    let knob = lerp(pen, 0.0, fall);
    let reach = lerp(pen, w, flat);
    let thick = lerp(p.f(3.0, 2.0), p.v(10.0), fall);
    let col = p.v(3.0).max(1.0);
    if !fit.trace.is_empty() {
        let mut x = 0.0;
        let mut prev = y_at(0.0);
        while x < reach {
            let mut next = (x + col).min(reach);
            let mut y = y_at(next);
            // A steep stretch in single pixels, or its columns read as stairs.
            if (y - prev).abs() > thick {
                next = (x + 1.0).min(reach);
                y = y_at(next);
            }
            let color = if fall > 0.0 && x >= knob {
                white(lerp(1.0, 0.34, fall))
            } else {
                white(1.0)
            };
            p.fill(
                x,
                prev.min(y) - thick / 2.0,
                next,
                prev.max(y) + thick / 2.0,
                color,
            );
            prev = y;
            x = next;
        }
        let d = lerp(p.v(13.0), p.v(22.0), fall).max(4.0).round() as u32;
        let ky = if fall > 0.0 { bar } else { y_at(pen) };
        p.shape(Shape::circle(
            knob.round() as i32,
            ky.round() as i32,
            d,
            white(ease(span(fit.t, 0.4, 0.6))),
        ));
    }

    // Each choice given up, written over the line where it fell, struck a beat later.
    let lang = p.lang;
    let names = move |key: Key| choice_names(key, lang);
    for &(at, key, from) in &fit.drops {
        let x = at as f32 * per - shift;
        let Some(&name) = names(key).get(from) else {
            continue;
        };
        let age = fit.t - at as f32 * fit.tick;
        let a = ease(span(age, 0.0, 0.28));
        let struck = smooth(span(age, 0.26, 0.56));
        let style = p
            .style(46.0, 420.0, white(a * (1.0 - 0.42 * struck) * stay))
            .italic();
        let width = measure(&style, name, 0.0);
        if x + width / 2.0 < 0.0 {
            continue;
        }
        let around = (at.saturating_sub(4)..=at + 4)
            .filter_map(|i| fit.trace.get(i))
            .map(|&l| row(l))
            .fold(f32::MAX, f32::min);
        let baseline = (around - p.v(64.0)).max(p.header + style.size) + (1.0 - a) * p.v(12.0);
        let left = x - width / 2.0;
        p.text(style, name, left, baseline, 0.0);
        let strike = baseline - 0.22 * style.size;
        let reach = width + p.v(12.0);
        p.fill(
            left - p.v(6.0),
            strike - p.v(1.25),
            left - p.v(6.0) + reach * struck,
            strike + p.v(1.25),
            white(0.78 * a * (1.0 - 0.42 * struck) * stay),
        );
    }

    // The pair that fits, on the settled line before the pen.
    if let Some((motion, image)) = fit.settled {
        let (Some(&motion), Some(&image)) = (
            names(Key::Interp).get(motion),
            names(Key::ImageQuality).get(image),
        ) else {
            return;
        };
        let a = ease(span(fit.hold, 0.0, 0.12)) * stay;
        let style = p.style(64.0, 380.0, white(a)).opsz(72.0);
        let dot = TextStyle {
            color: white(0.55 * a),
            ..style
        };
        let gap = 0.32 * style.size;
        let widths = [
            measure(&style, motion, 0.0),
            measure(&dot, "·", 0.0),
            measure(&style, image, 0.0),
        ];
        let total = widths[0] + widths[1] + widths[2] + 2.0 * gap;
        let left = (pen - p.v(84.0) - total).max(p.v(EDGE));
        let baseline = rest - p.v(30.0);
        p.text(style, motion, left, baseline, 0.0);
        let x = left + widths[0] + gap;
        p.text(dot, "·", x, baseline, 0.0);
        p.text(style, image, x + widths[1] + gap, baseline, 0.0);
    }

    // `.say`: what is happening, over the bottom left corner.
    let intro = ease(span(fit.t, 0.1, 0.55)) * stay;
    let title = p.style(68.0, 360.0, white(intro)).opsz(72.0);
    let note = p.style(34.0, 400.0, white(SOFT * intro)).italic();
    let left = p.v(EDGE);
    let lift = (1.0 - ease(span(fit.t, 0.1, 0.55))) * p.v(14.0);
    p.text(
        title,
        Msg::FitTitle.text(p.lang),
        left,
        h - p.v(308.0) + lift,
        0.0,
    );
    p.text(
        note,
        Msg::FitNote.text(p.lang),
        left,
        h - p.v(245.0) + lift,
        0.0,
    );
}

/// `.next` of mockup 6: the next episode's number as the header writes it, "Próximo" over
/// its title, and the countdown line with the seconds left.
fn next_up(p: &mut Page, next: &NextUp, total: Option<u32>, measure: &mut Measure) {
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
        let small = p.style(26.0, 400.0, white(SOFT));
        if let Some(prefix) = p.lang.episode_prefix() {
            p.text(small, prefix, x, baseline, 0.0);
            x += measure(&small, prefix, 0.0);
        }
        let text = super::home::number(number);
        p.text(number_style, &text, x, baseline, tracking);
        x += measure(&number_style, &text, tracking);
        if let Some(total) = total {
            let of = Msg::EpisodeOf.fill(p.lang, total);
            x += p.f(12.0, 4.0);
            p.text(small, &of, x, baseline, 0.0);
            x += measure(&small, &of, 0.0);
        }
        x += p.f(36.0, 8.0);
    }
    let stack_top = baseline - title_baseline;
    p.text(
        label,
        Msg::Next.text(p.lang),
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
    use super::super::data::{Chapter, ClockTime, LanguageChoice};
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
            Action::Info,
            Action::Settings,
            Action::Fullscreen,
            Action::Tracks,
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
        assert!(hovered.contains(&"14:02".to_owned()), "{hovered:?}");
        assert!(hovered.contains(&"· Episódio".to_owned()));
        // Above the band, no label.
        state.hover = Some((1543.0, 1300.0));
        assert_eq!(texts(&state), plain);
    }

    #[test]
    fn the_hover_label_sits_under_the_time_and_inside_the_window() {
        let shown_texts = |hover: Option<(f32, f32)>| {
            let mut state = shown();
            state.hover = hover;
            let (items, _) = layout(&state, &data(), (2560, 1440), &mut fixed);
            items
                .into_iter()
                .filter_map(|i| match i {
                    DrawItem::Text {
                        text,
                        x,
                        baseline,
                        style,
                        ..
                    } => Some((
                        x,
                        x + fixed(&style, &text, 0.0),
                        baseline as f32 - 0.7 * style.size,
                        baseline,
                        text,
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let plain = shown_texts(None);
        let time = plain.iter().find(|t| t.4 == "10:55").unwrap().3;
        for x in [0.0, 2559.0, 2400.0, 2000.0] {
            let label: Vec<_> = shown_texts(Some((x, 1430.0)))
                .into_iter()
                .filter(|t| !plain.contains(t))
                .collect();
            assert!(!label.is_empty());
            for (left, right, top, _, text) in &label {
                assert!(*left >= 16.0 && *right <= 2544.0, "{text} {left} {right}");
                assert!(*top > time as f32, "{text} {top} {time}");
            }
        }
    }

    /// The box of what an item draws, for the texts and the icons.
    fn ink(item: &DrawItem) -> Option<(f32, f32, f32, f32)> {
        match item {
            DrawItem::Text {
                text,
                x,
                baseline,
                style,
                ..
            } => Some((
                *x,
                *baseline as f32 - 0.7 * style.size,
                x + fixed(style, text, 0.0),
                *baseline as f32,
            )),
            DrawItem::Icon { x, y, size, .. } => Some((
                *x as f32,
                *y as f32,
                (*x + *size as i32) as f32,
                (*y + *size as i32) as f32,
            )),
            _ => None,
        }
    }

    fn apart(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
        a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1
    }

    #[test]
    fn the_hover_label_covers_no_part_of_the_bar_in_any_window() {
        for size in [(640, 360), (960, 540), (1280, 720), (2560, 1440)] {
            let drawn = |hover: Option<(f32, f32)>| {
                let mut state = shown();
                state.hover = hover;
                let (items, _) = layout(&state, &data(), size, &mut fixed);
                items.iter().filter_map(ink).collect::<Vec<_>>()
            };
            let plain = drawn(None);
            for x in (0..size.0).step_by(size.0 as usize / 32) {
                let hovered = drawn(Some((x as f32, size.1 as f32 - 2.0)));
                let label: Vec<_> = hovered.iter().filter(|b| !plain.contains(b)).collect();
                assert!(!label.is_empty(), "{size:?} {x}");
                for l in label {
                    let hit = plain.iter().find(|b| !apart(*l, **b));
                    assert!(hit.is_none(), "{size:?} {x}: {l:?} over {hit:?}");
                }
            }
        }
    }

    #[test]
    fn a_long_tracks_label_never_pushes_the_buttons_over_each_other() {
        let mut long = data();
        long.tracks = "Áudio em português · Legenda em português + inglês".into();
        for size in [(1440, 2560), (1080, 1920), (1920, 1440), (2560, 1440)] {
            let (items, hits) = layout(&shown(), &long, size, &mut fixed);
            let boxes: Vec<_> = items.iter().filter_map(ink).collect();
            for (i, a) in boxes.iter().enumerate() {
                for b in &boxes[i + 1..] {
                    assert!(apart(*a, *b), "{size:?}: {a:?} over {b:?}");
                }
            }
            for action in [Action::Mute, Action::Tracks, Action::Fullscreen] {
                let (x, y) = center(&hits, action);
                assert_eq!(hit(&hits, x, y).map(|h| h.action), Some(action), "{size:?}");
            }
        }
    }

    #[test]
    fn a_long_file_name_in_the_info_ends_before_the_pills() {
        let (mut state, mut d, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        state.visible_until = Some(std::time::Instant::now());
        d.info.as_mut().unwrap().file = "Bokurano - 18 [BD 1080p] ".repeat(8);
        d.status_chips = crate::ui::Screen::Audio
            .fixture((2560, 1440))
            .unwrap()
            .1
            .status_chips;
        for size in [(2560, 1440), (1280, 720), (1264, 1418), (1080, 1920)] {
            let (items, hits) = layout(&state, &d, size, &mut fixed);
            let pills: Vec<_> = hits
                .iter()
                .filter(|h| matches!(h.action, Action::Chip(_)))
                .map(|h| {
                    let r = h.rect;
                    let (x, y) = (r.x as f32, r.y as f32);
                    (x, y, x + r.w as f32, y + r.h as f32)
                })
                .collect();
            assert_eq!(pills.len(), 2, "{size:?}");
            for item in &items {
                let DrawItem::Text { text, .. } = item else {
                    continue;
                };
                if d.status_chips.iter().any(|c| c.label == *text) {
                    continue;
                }
                let words = ink(item).unwrap();
                for pill in &pills {
                    assert!(apart(words, *pill), "{size:?}: {text} {words:?} {pill:?}");
                }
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
        assert!(matches!(
            items.iter().find(|i| !matches!(i, DrawItem::Layer(_))),
            Some(DrawItem::Shape(s)) if s.rect.w == 2560 && s.rect.h == 1440
        ));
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

    /// The page of looks with thirty saved looks, one of them with a name far wider than the
    /// column, `active` the look in use.
    fn many_looks(screen: (u32, u32), active: &str) -> (UiState, UiData) {
        let (mut state, mut data, _) = crate::ui::Screen::Leg.fixture(screen).unwrap();
        let view = data.settings.as_mut().unwrap();
        let mine = view.looks.last().unwrap().clone();
        for n in 0..30 {
            let mut look = mine.clone();
            look.name = if n == 0 {
                "Legenda amarela grande para filmes antigos com contorno grosso".into()
            } else {
                format!("Modelo {n:02}")
            };
            view.looks.push(look);
        }
        view.values.sub_style = active.into();
        state.scroll = -1.0;
        (state, data)
    }

    #[test]
    fn many_looks_scroll_alone_over_a_fixed_line_of_actions() {
        for screen in [(2560, 1440), (1280, 720)] {
            let (state, data) = many_looks(screen, "Modelo 28");
            let (items, hits) = layout(&state, &data, screen, &mut fixed);
            let window = hits
                .iter()
                .find(|h| matches!(h.action, Action::Scroll(..)))
                .expect("the list scrolls")
                .rect;
            let (top, bottom) = (window.y, window.y + window.h as i32);
            // Opening shows the active look, far down the list, in the window.
            assert!(scroll_shown(&hits).unwrap() > 0.0, "{screen:?}");
            let looks: Vec<_> = hits
                .iter()
                .filter(|h| matches!(h.action, Action::Look(_)))
                .collect();
            assert!(looks.iter().all(|h| h.rect.y >= top && h.rect.y < bottom));
            let active = data.settings.as_ref().unwrap().look().unwrap().0;
            assert!(looks.iter().any(|h| h.action == Action::Look(active as u8)));
            // One line of actions under the window, and the fields with Posição beside it.
            let drawn = texts(&items);
            let at = |word: &str| {
                drawn
                    .iter()
                    .find(|t| t.0 == word)
                    .unwrap_or_else(|| panic!("{word} drawn at {screen:?}"))
                    .clone()
            };
            for word in ["Novo estilo", "Duplicar", "Renomear", "Apagar"] {
                assert!(at(word).2 > bottom, "{word} under the list at {screen:?}");
            }
            assert!((at("Apagar").2 as f32) < screen.1 as f32);
            assert!(
                hits.iter()
                    .any(|h| h.action == Action::LookOp(LookOp::Rename))
            );
            assert!(at("Posição").2 > at("Fundo").2);
            assert!((at("Posição").2 as f32) < screen.1 as f32);
            assert!(at("Posição").1 > window.x as f32 + window.w as f32);
            // A name wider than the column is cut; with the list at its top it shows.
            let (mut state, data) = (state, data);
            state.scroll = 0.0;
            let (items, _) = layout(&state, &data, screen, &mut fixed);
            assert!(
                texts(&items)
                    .iter()
                    .any(|t| t.0.starts_with("Legenda amarela") && t.0.ends_with('…')),
                "{screen:?}"
            );
        }
    }

    #[test]
    fn a_factory_look_shows_rename_and_delete_inert_and_a_long_rename_shows_its_end() {
        let screen = (2560, 1440);
        let (state, data) = many_looks(screen, "");
        let (items, hits) = layout(&state, &data, screen, &mut fixed);
        assert!(texts(&items).iter().any(|t| t.0 == "Renomear"));
        assert!(
            !hits
                .iter()
                .any(|h| matches!(h.action, Action::LookOp(LookOp::Rename | LookOp::Delete)))
        );
        let long = "Legenda amarela grande para filmes antigos com contorno grosso";
        let (mut state, data) = many_looks(screen, long);
        state.name_edit = Some(super::super::data::NameEdit {
            text: format!("{long} e mais"),
            selected: false,
            preedit: String::new(),
        });
        let (items, _) = layout(&state, &data, screen, &mut fixed);
        assert!(
            texts(&items)
                .iter()
                .any(|t| t.0.starts_with('…') && t.0.ends_with("grosso e mais"))
        );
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
        // The names stand on the settings' columns, each with its format or its credit under it.
        let rows = texts(&items);
        let place = |text: &str| {
            let row = rows.iter().find(|r| r.0 == text).unwrap();
            (row.1, row.2)
        };
        assert_eq!(place("Áudio"), (96.0, 258));
        assert_eq!(place("Legenda"), (1536.0, 258));
        assert_eq!(place("Português"), (156.0, 372));
        assert_eq!(place("Álamo AC3 2.0"), (156.0, 422));
        assert_eq!(place("Japonês"), (156.0, 536));
        assert_eq!(place("AC3 2.0"), (156.0, 586));
        assert_eq!(place("Modo noite"), (96.0, 722));
        // Outside the lists a click closes the panel; the controls still answer.
        assert_eq!(
            hit(&hits, 100.0, 1000.0).map(|h| h.action),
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
        for head in ["Áudio", "Legenda", "Álamo AC3 2.0", "Dekinai"] {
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
    fn night_mode_toggle_fits_and_is_clickable_across_window_sizes() {
        let mut data = with_tracks();
        data.night_mode = true;
        for (w, h) in [(2560, 1440), (1280, 720), (800, 600)] {
            let mut st = tracks_state(None);
            st.section = 0;
            let (items, hits) = layout(&st, &data, (w, h), &mut fixed);
            let target = hits
                .iter()
                .find(|hr| hr.action == Action::ToggleNightMode)
                .unwrap_or_else(|| panic!("missing NightMode toggle at {w}x{h}"));
            assert!(target.rect.x >= 0 && target.rect.x + target.rect.w as i32 <= w as i32);
            assert!(target.rect.y >= 0 && target.rect.y + target.rect.h as i32 <= h as i32);
            assert!(
                texts(&items)
                    .iter()
                    .any(|(s, ..)| s == Msg::NightMode.text(UiLang::Pt)),
                "missing NightMode label at {w}x{h}"
            );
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
    fn a_long_list_turns_to_one_line_entries_that_scroll_above_the_subtitle() {
        let mut data = with_tracks();
        data.subtitles = (0..42)
            .map(|i| TrackItem {
                id: Some(10 + i),
                name: format!("Legenda {i}"),
                detail: Some("SDH".into()),
                active: i == 0,
                secondary: false,
                external: false,
            })
            .chain([TrackItem {
                id: None,
                name: "Sem legenda".into(),
                detail: None,
                active: false,
                secondary: false,
                external: false,
            }])
            .collect();
        let state = tracks_state(None);
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        // The header counts the tracks, not "Sem legenda"; the short audio column has no count.
        assert!(t.iter().any(|(s, ..)| s == " · 42"), "{t:?}");
        assert_eq!(t.iter().filter(|(s, ..)| s.starts_with(" · ")).count(), 1);
        // One-line entries: the name and its detail on one baseline.
        let name = t.iter().find(|(s, ..)| s == "Legenda 0").unwrap();
        let detail = t.iter().find(|(s, ..)| s == "SDH").unwrap();
        assert_eq!(name.2, detail.2);
        assert!(detail.1 > name.1);
        // The shown rows keep between the title and the controls.
        let entries: Vec<_> = hits
            .iter()
            .filter(|h| matches!(h.action, Action::Subtitle(_)))
            .collect();
        assert!(
            entries.len() >= 9 && entries.len() < 43,
            "{}",
            entries.len()
        );
        let top = entries.iter().map(|h| h.rect.y).min().unwrap();
        let bottom = entries
            .iter()
            .map(|h| h.rect.y + h.rect.h as i32)
            .max()
            .unwrap();
        let controls = |hits: &[HitRect]| {
            let tracks = hits.iter().find(|h| h.action == Action::Tracks).unwrap();
            tracks.rect.y
        };
        assert!(top >= 258 && bottom <= controls(&hits), "{top}..{bottom}");
        // Scrolled to its end, the list shows "Sem legenda" and still ends above the controls.
        let max = scroll_room(&hits, Some((1600.0, 600.0))).expect("the list scrolls");
        let mut end = state.clone();
        end.scroll = max;
        let (items, hits) = layout(&end, &data, (2560, 1440), &mut fixed);
        assert!(texts(&items).iter().any(|(s, ..)| s == "Sem legenda"));
        answers(&hits, &[Action::Subtitle(None)]);
        assert!(
            hits.iter()
                .filter(|h| matches!(h.action, Action::Subtitle(_)))
                .all(|h| h.rect.y + h.rect.h as i32 <= controls(&hits))
        );
        // A 1280 x 720 window lays out the same, at half the size.
        let (_, small) = layout(&state, &data, (1280, 720), &mut fixed);
        let entries = small
            .iter()
            .filter(|h| matches!(h.action, Action::Subtitle(_)))
            .count();
        assert!((9..43).contains(&entries), "{entries}");
    }

    /// Every action's click area answers at its center.
    fn answers(hits: &[HitRect], actions: &[Action]) {
        for &action in actions {
            let r = hits
                .iter()
                .rev()
                .find(|h| h.action == action)
                .unwrap_or_else(|| panic!("{action:?} has no click area"))
                .rect;
            let (x, y) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
            assert_eq!(
                hit(hits, x, y).map(|h| h.action),
                Some(action),
                "{action:?}"
            );
        }
    }

    #[test]
    fn the_settings_panel_draws_variant_c_in_three_columns_with_each_choice_under_its_click() {
        let (state, data, _) = crate::ui::Screen::Config.fixture((2560, 1440)).unwrap();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let t = texts(&items);
        let at = |name: &str| t.iter().find(|r| r.0 == name).unwrap().clone();
        // The three columns every panel shares, their headings on one line.
        assert_eq!(at("Imagem").1, 96.0);
        assert_eq!(at("Movimento").1, 796.0);
        assert_eq!(at("Idiomas").1, 1536.0);
        assert_eq!(at("Imagem").2, at("Movimento").2);
        assert_eq!(at("Imagem").2, at("Idiomas").2);
        // The rows of the three columns stand on one grid, and a column's choices start on one
        // line, whatever their names.
        assert_eq!(
            at("Remover quadros repetidos").2,
            at("Retomar de onde parou").2
        );
        let first = |key: Key| {
            let action = Action::Setting(key, Some(0));
            hits.iter().find(|h| h.action == action).unwrap().rect.x
        };
        for column in [
            &[Key::ImageEdgeUpscale, Key::HdrOutput, Key::Hwdec][..],
            &[Key::Pacing, Key::Deinterlace, Key::SubPosition],
            &[Key::Resume, Key::ClickPause, Key::AutoUpdate],
        ] {
            for &key in column {
                assert_eq!(first(key), first(column[0]), "{key:?}");
            }
        }
        // The image ladder: the steps passed soft, "Redesenhada" white with the kinds under it,
        // "Anime" on.
        assert_eq!(at("Original").3, white(0.78));
        assert_eq!(at("Redesenhada").3, white(1.0));
        assert_eq!(at("Anime").3, white(1.0));
        assert_eq!(at("Auto").3, white(FAINT));
        assert!(at("Anime").2 > at("Redesenhada").2);
        // Motion asks for "Completo", which the engine refuses: "Câmera" runs and "Completo"
        // is struck through.
        assert_eq!(at("Câmera").3, white(1.0));
        let full = at("Completo");
        assert_eq!(full.3, white(0.34));
        assert!(items.iter().any(|i| matches!(i, DrawItem::Shape(s)
            if s.color_a == white(0.66) && s.rect.x as f32 <= full.1 + 1.0
                && (s.rect.y - full.2).abs() < 30)));
        // A rule over every row: three in Picture, four in Motion, twelve in the third (incl. KeepOpen).
        let rules = items
            .iter()
            .filter(
                |i| matches!(i, DrawItem::Shape(s) if s.rect.h == 1 && s.color_a == white(0.18)),
            )
            .count();
        assert_eq!(rules, 3 + 4 + 12);
        answers(
            &hits,
            &[
                Action::Setting(Key::ImageQuality, Some(0)),
                Action::Setting(Key::ImageQuality, Some(2)),
                Action::Setting(Key::ImageNeural, Some(1)),
                Action::Setting(Key::ImageNeural, Some(3)),
                Action::RememberFolderContent,
                Action::Setting(Key::ImageEdgeUpscale, Some(0)),
                Action::Setting(Key::HdrOutput, Some(0)),
                Action::Setting(Key::Hwdec, Some(1)),
                Action::Setting(Key::Interp, Some(0)),
                Action::Setting(Key::Interp, Some(3)),
                Action::Setting(Key::Pacing, Some(1)),
                Action::Setting(Key::CadenceDedup, Some(1)),
                Action::Setting(Key::Deinterlace, Some(1)),
                Action::Setting(Key::StillLock, Some(0)),
                Action::Setting(Key::AudioLang, Some(1)),
                Action::Setting(Key::SubLang, Some(0)),
                Action::Looks,
                Action::Setting(Key::SubPosition, Some(1)),
                Action::Setting(Key::SubStyleAss, Some(1)),
                Action::Setting(Key::AutoplayNext, Some(1)),
                Action::Setting(Key::Resume, Some(0)),
                Action::Setting(Key::Resume, None),
                Action::Setting(Key::ClickPause, Some(0)),
                Action::Setting(Key::ClickPause, None),
                Action::Setting(Key::AutoUpdate, Some(0)),
                Action::UpdateCheck,
                Action::Settings,
            ],
        );
        // Between the columns the panel keeps the click; above it the click closes.
        assert_eq!(
            hit(&hits, 746.0, 600.0).map(|h| h.action),
            Some(Action::Inside)
        );
        assert_eq!(
            hit(&hits, 1280.0, 200.0).map(|h| h.action),
            Some(Action::ClosePanel)
        );
        assert!(matches!(
            items.iter().find(|i| !matches!(i, DrawItem::Layer(_))),
            Some(DrawItem::Shape(s)) if s.rect.w == 2560 && s.rect.h == 1440
        ));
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
        assert_eq!(color("Nunca"), white(DIM));
        assert_eq!(color("Ligada"), white(FAINT));
        assert_eq!(color("Espanhol"), white(FAINT));
        // Only ranked languages get a number: "1" and "2" twice (audio has three).
        assert_eq!(t.iter().filter(|r| r.0 == "3").count(), 1);
        assert!(
            hits.iter()
                .any(|h| h.action == Action::Setting(Key::SubLang, Some(2)))
        );
        // A step of a ladder brightens under the mouse too.
        let r = hits
            .iter()
            .find(|h| h.action == Action::Setting(Key::ImageQuality, Some(1)))
            .unwrap()
            .rect;
        state.hover = Some((r.x as f32 + 5.0, r.y as f32 + 5.0));
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        assert_eq!(
            texts(&items).iter().find(|r| r.0 == "Básica").unwrap().3,
            white(DIM)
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
        let near: Vec<_> = t
            .iter()
            .filter(|r| r.2 > 1200 && r.2 < 1300 && r.0 != line.0)
            .collect();
        assert!(near.is_empty(), "{near:?}");
    }

    #[test]
    fn a_notice_over_an_open_panel_is_one_line_clear_of_its_rows() {
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let line = |s: &str| s.chars().count() as f32 * 17.0;
        for screen in [
            crate::ui::Screen::Faixas,
            crate::ui::Screen::Config,
            crate::ui::Screen::Ajuda,
        ] {
            let (mut state, mut data, _) = screen.fixture((2560, 1440)).unwrap();
            data.volume = 130;
            let quiet = texts(&layout(&state, &data, (2560, 1440), &mut fixed).0);
            state.notice = Some((Notice::Volume, far));
            let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
            let t = texts(&items);
            let at = |s: &str| t.iter().find(|r| r.0 == s && r.2 == 1250).unwrap();
            // The value keeps its color and ends at the margin, its name before it.
            assert_eq!((at("130").1 + line("130"), at("130").3), (2464.0, AMBER));
            assert!(at("Volume").1 + line("Volume") < at("130").1);
            let near: Vec<_> = t
                .iter()
                .filter(|r| r.2 > 1200 && r.2 < 1300 && r.0 != "130" && r.0 != "Volume")
                .collect();
            assert!(near.is_empty(), "{screen:?} {near:?}");
            // Every row of the panel stays as it was, as bright as before.
            for row in quiet.iter().filter(|r| r.2 < 1200) {
                assert!(t.contains(row), "{screen:?} {row:?}");
            }
            // A long file name would run over the subtitles: only its label and value show.
            data.screenshot_name = Some("Bokurano - S01E18 - Realidade ".repeat(3) + ".png");
            state.notice = Some((Notice::Screenshot, far));
            let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
            let said: Vec<_> = texts(&items).into_iter().filter(|r| r.2 == 1250).collect();
            assert_eq!(said.len(), 2, "{screen:?} {said:?}");
        }
    }

    #[test]
    fn the_panels_of_a_half_window_start_at_one_height() {
        // Half of a 2560 x 1440 screen, as Hyprland tiles it.
        let size = (1262, 1418);
        let scale = 1262.0 / 1800.0;
        let mut seen = Vec::new();
        for (home, panel) in [
            (true, Panel::Settings),
            (true, Panel::Help),
            (false, Panel::Settings),
            (false, Panel::Tracks),
            (false, Panel::Help),
        ] {
            let screen = if home {
                crate::ui::Screen::Inicio
            } else {
                crate::ui::Screen::Config
            };
            let (mut state, mut data, _) = screen.fixture(size).unwrap();
            state.panel = panel;
            if home {
                let (_, config, _) = crate::ui::Screen::Config.fixture(size).unwrap();
                data.settings = config.settings;
            }
            let (items, hits) = layout(&state, &data, size, &mut fixed);
            // The buttons stand on row 87 of the mockup, panel or not.
            let (_, y) = center(&hits, Action::Close);
            assert!((y - 87.0 * scale).abs() < 1.0, "{home} {panel:?}: {y}");
            let first = match panel {
                Panel::Help => Msg::HelpGroupPlayback.text(data.lang),
                Panel::Tracks => Msg::Audio.text(data.lang),
                _ => Msg::Picture.text(data.lang),
            };
            let row = texts(&items).into_iter().find(|t| t.0 == first);
            seen.push((home, panel, row.unwrap().2));
        }
        let (low, high) = seen.iter().fold((i32::MAX, 0), |(low, high), r| {
            (low.min(r.2), high.max(r.2))
        });
        assert!(high - low <= 2, "{seen:?}");
    }

    #[test]
    fn a_file_name_in_a_notice_shows_whole_or_loses_its_middle() {
        let (_, mut data, _) = crate::ui::Screen::Barra.fixture((2560, 1440)).unwrap();
        let mut shown = |name: &str| -> Vec<String> {
            data.screenshot_name = Some(name.to_owned());
            let state = UiState {
                notice: Some((Notice::Screenshot, std::time::Instant::now())),
                ..Default::default()
            };
            let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
            let detail = texts(&items).into_iter().filter(|t| t.2 >= 826);
            detail
                .map(|(text, x, ..)| {
                    let right = x + text.chars().count() as f32 * 19.0;
                    assert!(
                        x >= 2464.0 - 760.5 && (right - 2464.0).abs() < 0.5,
                        "{text}"
                    );
                    text
                })
                .collect()
        };
        // 40 letters to a line.
        assert_eq!(shown("Bokurano-18-655.png"), ["Bokurano-18-655.png"]);
        assert_eq!(
            shown("[Grupo] Bokurano - 18 - Realidade [BD 1080p]-20261228-224310-123.png"),
            [
                "[Grupo] Bokurano - 18 - Realidade [BD",
                "1080p]-20261228-224310-123.png"
            ]
        );
        // One word wider than the line breaks where a file's name can.
        let dotted = "Bokurano.S01E18.Realidade.1080p.BluRay.x264-GRUPO-20261228-224310-123.png";
        let lines = shown(dotted);
        assert_eq!(lines.concat(), dotted);
        assert!(
            lines[0].ends_with('.') || lines[0].ends_with('-'),
            "{lines:?}"
        );
        // Over three lines the start and the end stay: the end tells captures apart.
        let long = format!(
            "{}-20261228-224310-123.png",
            "Bokurano episódio ".repeat(12)
        );
        let lines = shown(&long);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Bokurano episódio"));
        assert!(lines.concat().contains('…'));
        assert!(lines[2].ends_with("-20261228-224310-123.png"), "{lines:?}");
    }

    #[test]
    fn the_settings_panel_fits_a_narrow_screen_and_scrolls_to_its_last_row() {
        let size = (1280, 1024);
        let (mut state, data, _) = crate::ui::Screen::Config.fixture(size).unwrap();
        let inside = |items: &[DrawItem]| {
            for item in items {
                if let DrawItem::Text { x, text, style, .. } = item {
                    let right = x + fixed(style, text, 0.0);
                    assert!(*x >= 0.0 && right <= 1280.5, "{text} {x} {right}");
                }
            }
        };
        let (items, hits) = layout(&state, &data, size, &mut fixed);
        inside(&items);
        // Two columns: the image beside motion.
        let t = texts(&items);
        let at = |name: &str| t.iter().find(|r| r.0 == name).unwrap().clone();
        assert_eq!(at("Imagem").2, at("Movimento").2);
        assert!(at("Movimento").1 > 600.0);
        let resume = Action::Setting(Key::Resume, Some(1));
        let Some(max) = scroll_room(&hits, None) else {
            return answers(&hits, &[resume]);
        };
        // Scrolled to its end, the last row answers and nothing passes the bar.
        state.scroll = max;
        let (items, hits) = layout(&state, &data, size, &mut fixed);
        inside(&items);
        answers(&hits, &[resume]);
        let window = hits
            .iter()
            .find(|h| matches!(h.action, Action::Scroll(..)))
            .unwrap()
            .rect;
        let names = [
            "Retomar de onde parou",
            "Próximo automático",
            "Ligado",
            "Desligado",
        ];
        for r in texts(&items)
            .iter()
            .filter(|r| names.contains(&r.0.as_str()))
        {
            assert!(r.2 <= window.y + window.h as i32, "{r:?} passes the window");
        }
    }

    #[test]
    fn a_tall_window_shows_one_section_under_the_line_of_section_names() {
        let size = (1080, 1920);
        let (mut state, data, _) = crate::ui::Screen::Config.fixture(size).unwrap();
        let (items, hits) = layout(&state, &data, size, &mut fixed);
        let t = texts(&items);
        let has = |t: &[(String, f32, i32, u32)], name: &str| t.iter().any(|r| r.0 == name);
        // "Imagem" open: its ladder shows, motion's does not, and the open name is white.
        assert!(has(&t, "Redesenhada") && !has(&t, "Câmera"));
        assert_eq!(t.iter().find(|r| r.0 == "Imagem").unwrap().3, white(1.0));
        assert_eq!(
            t.iter().find(|r| r.0 == "Movimento").unwrap().3,
            white(FAINT)
        );
        answers(&hits, &[Action::Section(1), Action::Section(4)]);
        state.section = 1;
        let (items, hits) = layout(&state, &data, size, &mut fixed);
        let t = texts(&items);
        assert!(has(&t, "Câmera") && !has(&t, "Redesenhada"));
        answers(
            &hits,
            &[
                Action::Setting(Key::Interp, Some(1)),
                Action::Setting(Key::Pacing, Some(0)),
            ],
        );
    }

    #[test]
    fn a_scrolled_panel_leaves_out_cut_rows_and_fades_the_rows_near_its_edges() {
        let size = (640, 360);
        let (mut state, data, _) = crate::ui::Screen::Config.fixture(size).unwrap();
        let (_, hits) = layout(&state, &data, size, &mut fixed);
        let max = scroll_room(&hits, None).expect("the image section passes a 360-line window");
        let window = hits
            .iter()
            .find(|h| matches!(h.action, Action::Scroll(..)))
            .unwrap()
            .rect;
        let (top, bottom) = (window.y, window.y + window.h as i32);
        for scroll in [0.0, max / 2.0, max] {
            state.scroll = scroll;
            let (items, _) = layout(&state, &data, size, &mut fixed);
            let mut picture_labels = choice_names(Key::ImageQuality, UiLang::Pt);
            picture_labels.extend([
                Msg::EdgeUpscaling.text(UiLang::Pt),
                Msg::HdrOutput.text(UiLang::Pt),
                Msg::HardwareDecoding.text(UiLang::Pt),
            ]);
            let shown: Vec<_> = texts(&items)
                .into_iter()
                .filter(|r| picture_labels.contains(&r.0.as_str()))
                .collect();
            assert!(!shown.is_empty(), "{scroll}");
            for r in &shown {
                assert!(
                    r.2 >= top && r.2 <= bottom,
                    "{} at {} in {top}..{bottom}",
                    r.0,
                    r.2
                );
            }
            // A row in the outer half of a fade has at most half its ink (28 px fades here).
            for r in &shown {
                let edge = if scroll > 0.0 {
                    (bottom - r.2).min(r.2 - top)
                } else {
                    bottom - r.2
                };
                if edge < 14 && (scroll < max || r.2 - top < 14) {
                    assert!(r.3 >> 24 <= 128, "{r:?} {edge}");
                }
            }
        }
    }

    #[test]
    fn the_tall_track_sheet_and_information_open_one_tab_at_a_time() {
        let size = (1080, 1920);
        let (mut state, data, _) = crate::ui::Screen::Faixas.fixture(size).unwrap();
        let (items, hits) = layout(&state, &data, size, &mut fixed);
        let t = texts(&items);
        assert_eq!(t.iter().find(|r| r.0 == "Legenda").unwrap().3, white(1.0));
        assert_eq!(t.iter().find(|r| r.0 == "Áudio").unwrap().3, white(FAINT));
        answers(&hits, &[Action::Section(0), Action::Subtitle(None)]);
        state.section = 0;
        let (_, hits) = layout(&state, &data, size, &mut fixed);
        assert!(hits.iter().any(|h| matches!(h.action, Action::Audio(_))));
        assert!(!hits.iter().any(|h| matches!(h.action, Action::Subtitle(_))));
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
        // No episode corner, no controls and no clock: only the countdown, the time and window controls.
        assert!(
            !t.iter()
                .any(|r| r.0 == "Realidade" || r.0.contains("termina"))
        );
        assert!(items.iter().all(|i| !matches!(
            i,
            DrawItem::Icon { path, .. }
                if !matches!(
                    *path,
                    icons::MINIMIZE | icons::MAXIMIZE | icons::RESTORE | icons::CLOSE
                )
        )));
        assert_eq!(
            hit(&hits, 2335.0, 103.0).map(|h| h.action),
            Some(Action::Minimize)
        );
        assert_eq!(
            hit(&hits, 2395.0, 103.0).map(|h| h.action),
            Some(Action::Maximize)
        );
        assert_eq!(
            hit(&hits, 2455.0, 103.0).map(|h| h.action),
            Some(Action::Close)
        );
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
    fn the_stats_overlay_keeps_the_margin_and_warns_only_of_what_the_player_gave_up() {
        let (state, mut data, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        // No shade over the picture, no click area, no controls: only the corner.
        assert!(hits.is_empty(), "{hits:?}");
        assert!(
            !items
                .iter()
                .any(|i| matches!(i, DrawItem::Shape(s) if s.rect.w == 2560 && s.rect.h == 1440))
        );
        let t = texts(&items);
        let at = |name: &str| t.iter().find(|r| r.0.starts_with(name)).unwrap().clone();
        // The file on the margin of the other screens, the stages 60 px into it.
        let info = data.info.clone().unwrap();
        assert_eq!((at(&info.file).1, at(&info.file).2), (96.0, 116));
        assert_eq!((at("Decodificação").1, at("Decodificação").2), (156.0, 192));
        // Values 48 px right of the widest label, on the label's line.
        let figure = 156.0 + 13.0 * 18.0 + 48.0;
        assert_eq!((at("H.264").1, at("H.264").2), (figure, 191));
        // A lit node with its halo on the rail, 11 px into it.
        let node = |d: u32| {
            items.iter().any(|i| {
                matches!(i, DrawItem::Shape(s) if s.rect.w == d && s.rect.x + d as i32 / 2 == 107)
            })
        };
        assert!(node(16) && node(32));
        assert!(!items.iter().any(|i| matches!(i, DrawItem::Icon { .. })));

        // The motion given up by the player: a hollow amber ring and its reason, in amber.
        let (facts, mut stats) = (
            crate::ui::data::MediaFacts {
                file_name: info.file.clone(),
                ..Default::default()
            },
            crate::stats::Stats::default(),
        );
        stats.interp_setting = crate::interp::Mode::Camera;
        stats.interp_off = Some(crate::stats::InterpOff::BesideNetwork);
        data.info = Some(crate::ui::data::pipeline(&facts, &stats, false, UiLang::Pt));
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        let ring = |items: &[DrawItem], color: u32| {
            items.iter().any(
                |i| matches!(i, DrawItem::Shape(s) if s.flags >> 22 != 0 && s.color_a == color),
            )
        };
        assert!(ring(&items, AMBER));
        let t = texts(&items);
        let why = t
            .iter()
            .find(|r| r.0 == "a placa não aguentou as duas")
            .unwrap();
        assert_eq!(why.3, AMBER);
        assert_eq!(
            t.iter().find(|r| r.0 == "Movimento").unwrap().3,
            white(FAINT)
        );
        // Turned off by the user: the same ring in white, "off", nothing to explain.
        stats.interp_setting = crate::interp::Mode::Off;
        stats.interp_off = Some(crate::stats::InterpOff::Setting);
        data.info = Some(crate::ui::data::pipeline(&facts, &stats, false, UiLang::Pt));
        let (items, _) = layout(&state, &data, (2560, 1440), &mut fixed);
        assert!(ring(&items, white(FAINT)) && !ring(&items, AMBER));
        let t = texts(&items);
        assert!(t.iter().all(|r| r.3 != AMBER), "{t:?}");
        assert_eq!(
            t.iter().find(|r| r.0 == "Desligado").unwrap().3,
            white(FAINT)
        );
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
        // The name over the value, and under them the track, all ending at the margin.
        let found: Vec<_> = t.iter().map(|r| (r.0.as_str(), r.2, r.3)).collect();
        assert_eq!(
            found,
            [("Volume", 678, white(0.90)), ("65", 763, white(1.0))]
        );
        let track = |items: &[DrawItem]| {
            items
                .iter()
                .filter_map(|i| match i {
                    DrawItem::Shape(s) if s.rect.x >= 2164 && s.rect.h <= 6 => {
                        Some(s.rect.x + s.rect.w as i32)
                    }
                    _ => None,
                })
                .max()
        };
        assert_eq!(track(&items), Some(2464));
        // The shade behind them darkens toward the edge, the same all the way down.
        let shade: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Shape(s) if s.flags & SHAPE_SHADE != 0 => {
                    Some((s.rect.x, s.rect.y, s.rect.h, s.color_b >> 24))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            shade,
            [
                (1500, 0, 1440, 41),
                (1871, 0, 1440, 112),
                (2157, 0, 1440, 184)
            ]
        );
        d.volume = 130;
        let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
        assert_eq!((t[1].0.as_str(), t[1].3), ("130", AMBER));
        d.muted = true;
        let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
        assert_eq!((t[1].0.as_str(), t[1].3), ("Mudo", white(1.0)));
        for (notice, words) in [
            (Notice::Audio, ["Áudio", "Português", "Álamo AC3 2.0"]),
            (
                Notice::DolbyVisionProfile5,
                [
                    "Dolby Vision",
                    "Sem suporte",
                    "Perfil 5 · cores podem ficar erradas",
                ],
            ),
            (
                Notice::Subtitle,
                ["Legenda", "Português", "Joseph, Hakamatsu & markubex"],
            ),
        ] {
            state.notice = Some((notice, std::time::Instant::now()));
            let t = texts(&layout(&state, &d, (2560, 1440), &mut fixed).0);
            let found: Vec<_> = t.iter().map(|(s, ..)| s.as_str()).collect();
            assert_eq!(found, words);
            // Right-aligned on the screen's edge less 96 px.
            for (text, x, _, color) in &t {
                // Head and detail 38 px, the name 84.
                let size = if *color == white(1.0) { 84.0 } else { 38.0 };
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

    #[test]
    fn audio_fallback_notice_shows_the_selected_track_in_each_language() {
        let stream = |index, codec, language: &str, channels| rpv_core::StreamInfo {
            index,
            kind: rpv_core::StreamKind::Audio,
            codec,
            time_base: rpv_core::Rational { num: 1, den: 1000 },
            language: Some(language.into()),
            title: None,
            default: false,
            forced: false,
            extradata: vec![],
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels,
        };
        let streams = [
            stream(2, rpv_core::Codec::Dts, "por", 6),
            stream(1, rpv_core::Codec::Ac3, "jpn", 2),
        ];
        let now = std::time::Instant::now();
        let mut state = UiState::default();
        state.notify(Notice::AudioFallback, now);
        for (lang, label, name) in [
            (UiLang::Pt, "Áudio alternativo", "Japonês"),
            (UiLang::En, "Alternate audio", "Japanese"),
            (UiLang::Zh, "备用音频", "日语"),
            (UiLang::Ja, "代替音声", "日本語"),
        ] {
            let mut d = UiData {
                lang,
                audio: crate::ui::data::track_items(
                    &streams,
                    rpv_core::StreamKind::Audio,
                    Some(1),
                    None,
                    &["por".into()],
                    &[],
                    None,
                    lang,
                ),
                audio_fallback_detail: Some(crate::ui::data::audio_codec_detail(&streams[1], lang)),
                ..Default::default()
            };
            let (items, _) = layout(&state, &d, (2560, 1440), &mut fixed);
            let rows = texts(&items);
            let words: Vec<_> = rows.iter().map(|(text, ..)| text.as_str()).collect();
            assert_eq!(words, [label, name, "AC3 2.0"]);

            let mut unlabelled = streams[1].clone();
            unlabelled.language = None;
            let active_track = |stream: &rpv_core::StreamInfo| {
                crate::ui::data::track_items(
                    std::slice::from_ref(stream),
                    rpv_core::StreamKind::Audio,
                    Some(1),
                    None,
                    &[],
                    &[],
                    None,
                    lang,
                )
            };
            d.audio = active_track(&unlabelled);
            let (items, _) = layout(&state, &d, (390, 219), &mut fixed);
            let words = texts(&items);
            assert_eq!(words[1].0, Msg::Track.fill(lang, 1));
            assert_eq!(words[2].0, "AC3 2.0");

            unlabelled.title = Some("長いトラック名".repeat(20));
            d.audio = active_track(&unlabelled);
            let (items, _) = layout(&state, &d, (390, 219), &mut fixed);
            let words = texts(&items);
            assert!(words[1].0.ends_with('…'));
            assert!(words.iter().all(|(_, x, ..)| *x >= 0.0));
            assert_eq!(words[2].0, "AC3 2.0");
        }
    }

    #[test]
    fn seek_notice_keeps_nonwhole_minutes_in_seconds() {
        for (lang, unit) in [
            (UiLang::Pt, "s"),
            (UiLang::En, "s"),
            (UiLang::Zh, "秒"),
            (UiLang::Ja, "秒"),
        ] {
            let d = UiData {
                lang,
                ..Default::default()
            };
            for (seconds, amount) in [(8, "+8"), (68, "+68"), (-68, "−68")] {
                let mut state = UiState::default();
                state.notify(Notice::Seek(seconds), std::time::Instant::now());
                let (items, _) = layout(&state, &d, (2560, 1440), &mut fixed);
                let words: Vec<_> = texts(&items).into_iter().map(|(text, ..)| text).collect();
                assert_eq!(words, [format!("{amount} {unit}")]);
            }
        }
    }

    #[test]
    fn close_button_fits_every_window_and_keeps_info_panel_tall() {
        for screen in [
            (480, 270),
            (640, 360),
            (1280, 720),
            (1080, 1920),
            (2560, 1440),
            (3440, 1440),
        ] {
            for scr in [crate::ui::Screen::Barra, crate::ui::Screen::Config] {
                let (state, mut data, _) = scr.fixture(screen).unwrap();
                data.fullscreen = false;
                data.maximized = false;
                let (items, hits) = layout(&state, &data, screen, &mut fixed);
                let mut rects = Vec::new();
                for action in [Action::Minimize, Action::Maximize, Action::Close] {
                    let rect = hits
                        .iter()
                        .find(|h| h.action == action)
                        .unwrap_or_else(|| panic!("missing {action:?} on {scr:?} at {screen:?}"))
                        .rect;
                    assert!(
                        rect.x >= 0
                            && rect.y >= 0
                            && rect.x + rect.w as i32 <= screen.0 as i32
                            && rect.y + rect.h as i32 <= screen.1 as i32,
                        "{action:?} {rect:?} out of {screen:?}"
                    );
                    let cx = rect.x as f32 + rect.w as f32 / 2.0;
                    let cy = rect.y as f32 + rect.h as f32 / 2.0;
                    assert_eq!(hit(&hits, cx, cy).map(|h| h.action), Some(action));
                    // On the row of the episode number, the × ending at the page's margin.
                    if action == Action::Close && screen == (2560, 1440) {
                        assert_eq!((cx, cy), (2455.0, 103.0), "{scr:?}");
                    }
                    rects.push(rect);
                }
                for (i, a) in rects.iter().enumerate() {
                    for b in &rects[i + 1..] {
                        let apart = a.x + a.w as i32 <= b.x
                            || b.x + b.w as i32 <= a.x
                            || a.y + a.h as i32 <= b.y
                            || b.y + b.h as i32 <= a.y;
                        assert!(apart, "{a:?} over {b:?} at {screen:?}");
                    }
                }
                assert!(
                    items.iter().any(|it| matches!(it, DrawItem::Icon { path, .. } if *path == super::super::icons::MAXIMIZE))
                );
                data.maximized = true;
                let (max_items, _) = layout(&state, &data, screen, &mut fixed);
                assert!(
                    max_items.iter().any(|it| matches!(it, DrawItem::Icon { path, .. } if *path == super::super::icons::RESTORE))
                );
            }
        }
        // Info overlay with idle cursor has no window controls.
        let (state, data, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        let (_, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        assert!(!hits.iter().any(|h| matches!(
            h.action,
            Action::Minimize | Action::Maximize | Action::Close
        )));
        // Info overlay with visible controls keeps window controls above bar_from, so the panel keeps its room.
        let mut state_shown = state.clone();
        state_shown.visible_until = Some(std::time::Instant::now());
        let (items, hits) = layout(&state_shown, &data, (2560, 1440), &mut fixed);
        assert!(hits.iter().any(|h| h.action == Action::Minimize));
        assert!(hits.iter().any(|h| h.action == Action::Maximize));
        assert!(hits.iter().any(|h| h.action == Action::Close));
        assert!(texts(&items).iter().any(|r| r.0 == "Decodificação"));
    }

    #[test]
    fn font_search_filters_preserving_original_indices_and_heading_clicks() {
        let (mut state, mut data, _) = crate::ui::Screen::Fonte.fixture((2560, 1440)).unwrap();
        let families = data.settings.as_ref().unwrap().families.clone();
        let target_idx = families
            .iter()
            .position(|f| f == "Open Sans")
            .expect("Open Sans in fixture");
        state.font_query = "open".into();
        let (items, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let font_hits: Vec<_> = hits
            .iter()
            .filter_map(|h| match h.action {
                Action::Family(i) => Some(i),
                _ => None,
            })
            .collect();
        assert_eq!(font_hits, vec![target_idx as u16]);
        // Clicking the "Fonte" heading hits Action::Fonts rather than being shadowed by ScrollFonts.
        let heading = hits
            .iter()
            .find(|h| h.action == Action::Fonts)
            .unwrap()
            .rect;
        assert_eq!(
            hit(
                &hits,
                heading.x as f32 + heading.w as f32 / 2.0,
                heading.y as f32 + heading.h as f32 / 2.0
            )
            .map(|h| h.action),
            Some(Action::Fonts)
        );
        // Searching an empty match leaves zero family hits cleanly without panicking.
        state.font_query = "zzzz-nonexistent".into();
        let (_, empty_hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        assert!(
            !empty_hits
                .iter()
                .any(|h| matches!(h.action, Action::Family(_)))
        );
        // Scrollbar appears when the family list overflows.
        state.font_query.clear();
        let view = data.settings.as_mut().unwrap();
        view.families = (0..60).map(|i| format!("Font {i:02}")).collect();
        let (_, scroll_hits) = layout(&state, &data, (1280, 720), &mut fixed);
        assert!(
            scroll_hits
                .iter()
                .any(|h| matches!(h.action, Action::ScrollFontsTrack(_)))
        );
        let _ = items;
    }

    #[test]
    fn update_toast_fits_playback_without_overlapping_controls_or_bar() {
        for screen in [(1280, 720), (1920, 1080), (2560, 1440)] {
            let mut y_seen: Option<(i32, i32)> = None;
            for visible in [false, true] {
                let mut state = if visible { shown() } else { UiState::default() };
                state.update_toast_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
                let mut data = crate::ui::Screen::Pausa.fixture(screen).unwrap().1;
                data.paused = visible;
                data.version = Some("2026.12.2".into());
                data.update = UpdateUi::Available("2026.12.9".into());
                let (_, hits) = layout(&state, &data, screen, &mut fixed);
                let apply = hits
                    .iter()
                    .find(|h| h.action == Action::UpdateApply)
                    .unwrap()
                    .rect;
                let dismiss = hits
                    .iter()
                    .find(|h| h.action == Action::UpdateDismiss)
                    .unwrap()
                    .rect;
                if let Some((ay, dy)) = y_seen {
                    assert_eq!(
                        (apply.y, dismiss.y),
                        (ay, dy),
                        "toast shifted vertically at {screen:?}"
                    );
                } else {
                    y_seen = Some((apply.y, dismiss.y));
                }
                assert!(apply.x >= 0 && apply.y >= 0);
                assert!(dismiss.x + dismiss.w as i32 <= screen.0 as i32);
                assert!(
                    apply.x + apply.w as i32 <= dismiss.x,
                    "{apply:?} vs {dismiss:?}"
                );
                if let Some(close) = hits.iter().find(|h| h.action == Action::Close) {
                    assert!(apply.y >= close.rect.y + close.rect.h as i32);
                }
                for other in &hits {
                    if matches!(
                        other.action,
                        Action::UpdateApply | Action::UpdateDismiss | Action::ClosePanel
                    ) {
                        continue;
                    }
                    let b = other.rect;
                    let apart = |a: Rect, b: Rect| {
                        a.x + a.w as i32 <= b.x
                            || b.x + b.w as i32 <= a.x
                            || a.y + a.h as i32 <= b.y
                            || b.y + b.h as i32 <= a.y
                    };
                    assert!(
                        apart(apply, b),
                        "{apply:?} overlapped {:?} ({b:?}) at {screen:?}",
                        other.action
                    );
                    assert!(
                        apart(dismiss, b),
                        "{dismiss:?} overlapped {:?} ({b:?}) at {screen:?}",
                        other.action
                    );
                }

                // Dismissed state removes both toast hits.
                state.update_dismissed = true;
                let (_, dismissed_hits) = layout(&state, &data, screen, &mut fixed);
                assert!(
                    !dismissed_hits
                        .iter()
                        .any(|h| matches!(h.action, Action::UpdateApply | Action::UpdateDismiss))
                );
            }

            // Downloading state renders progress bar cleanly without dismiss hit.
            let mut dl_data = crate::ui::Screen::Pausa.fixture(screen).unwrap().1;
            dl_data.paused = false;
            dl_data.update = UpdateUi::Downloading("2026.12.9".into(), Some(64));
            let (_, dl_hits) = layout(&UiState::default(), &dl_data, screen, &mut fixed);
            assert!(
                !dl_hits
                    .iter()
                    .any(|h| matches!(h.action, Action::UpdateApply | Action::UpdateDismiss))
            );
        }
    }

    #[test]
    fn i18n_audio_notice_auto_update_gender_and_next_up_prefix() {
        // Notice::Audio with no active audio track shows Msg::NoAudio, never Msg::NoSubtitles.
        let mut state = UiState::default();
        let now = std::time::Instant::now();
        state.notify(Notice::Audio, now);
        let mut d = data();
        d.audio.clear();
        let (items, _) = layout(&state, &d, (1920, 1080), &mut fixed);
        let t = texts(&items);
        let found: Vec<&str> = t.iter().map(|(s, ..)| s.as_str()).collect();
        assert!(found.contains(&"Sem áudio"), "got {found:?}");
        assert!(!found.contains(&"Sem legenda"), "got {found:?}");

        // AutoUpdate uses feminine "Ligada"/"Desligada" in Portuguese.
        assert_eq!(
            choice_names(Key::AutoUpdate, UiLang::Pt),
            ["Ligada", "Desligada"]
        );

        // next_up includes "第" prefix in Chinese and Japanese.
        for lang in [UiLang::Zh, UiLang::Ja] {
            let mut d = data();
            d.lang = lang;
            d.next = Some(NextUp {
                episode: Episode {
                    serie: Some("Bokurano".into()),
                    numero: Some(19),
                    titulo: Some("Next".into()),
                },
                remaining: 8.0,
            });
            let (items, _) = layout(&UiState::default(), &d, (1920, 1080), &mut fixed);
            let t = texts(&items);
            let found: Vec<&str> = t.iter().map(|(s, ..)| s.as_str()).collect();
            assert!(found.contains(&"第"), "{lang:?} missing 第 in {found:?}");
            assert!(found.contains(&"19"), "{lang:?} missing 19 in {found:?}");
        }
    }

    #[test]
    fn update_toast_hides_under_info_panel_and_cannot_open_fits_narrow_screens() {
        let mut state = shown();
        state.panel = Panel::Info;
        state.update_toast_until =
            Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
        let mut d = crate::ui::Screen::Info.fixture((1280, 720)).unwrap().1;
        d.version = Some("2026.12.2".into());
        d.update = UpdateUi::Available("2026.12.9".into());
        let (_, hits) = layout(&state, &d, (1280, 720), &mut fixed);
        assert!(
            !hits
                .iter()
                .any(|h| matches!(h.action, Action::UpdateApply | Action::UpdateDismiss)),
            "update_toast must not overlap Panel::Info"
        );

        let mut notice_state = UiState::default();
        notice_state.notify(Notice::CannotOpen, std::time::Instant::now());
        let (items, _) = layout(&notice_state, &data(), (400, 300), &mut fixed);
        for (text, x, _, _) in texts(&items) {
            assert!(x >= 0.0, "notice overflowed left edge: {text} at x={x}");
        }
    }

    #[test]
    fn volume_fraction_places_unity_at_two_thirds_with_detent_and_boost() {
        assert!((volume_fraction_to_level(0.0) - 0.0).abs() < 1e-6);
        assert!((volume_fraction_to_level(2.0 / 3.0) - 1.0).abs() < 1e-6);
        // Inside ±2% detent around 100% snaps to unity.
        assert!((volume_fraction_to_level(1.015 / 1.5) - 1.0).abs() < 1e-6);
        assert!((volume_fraction_to_level(0.985 / 1.5) - 1.0).abs() < 1e-6);
        // Boost up to 150%.
        assert!((volume_fraction_to_level(1.0) - 1.5).abs() < 1e-6);
        assert!((volume_fraction_to_level(1.4) - 1.5).abs() < 1e-6);
    }

    #[test]
    fn seek_chapter_detent_snaps_within_eight_scaled_pixels() {
        let chapters = vec![
            Chapter {
                start: 0.0,
                name: "Intro".into(),
            },
            Chapter {
                start: 50.0,
                name: "Opening".into(),
            },
        ];
        // Chapter 50s of 100s on [100..1100] is at x=600. Within 8 px snaps.
        assert_eq!(
            snap_chapter_detent(594.0, 100.0, 1000.0, 100.0, &chapters, 1.0),
            (50.0, Some(1))
        );
        // Outside 8 px at scale 1.0 does not snap.
        let (s, idx) = snap_chapter_detent(588.0, 100.0, 1000.0, 100.0, &chapters, 1.0);
        assert_eq!(idx, None);
        assert!((s - 48.8).abs() < 1e-3);
        // Inside 16 px at scale 2.0 snaps.
        assert_eq!(
            snap_chapter_detent(588.0, 100.0, 1000.0, 100.0, &chapters, 2.0),
            (50.0, Some(1))
        );
    }

    #[test]
    fn audio_mode_omits_no_subtitle_text_and_help_fits_target_sizes() {
        let (state, d, _) = crate::ui::Screen::Audio.fixture((1280, 720)).unwrap();
        let (items, _) = layout(&state, &d, (1280, 720), &mut fixed);
        let found: Vec<String> = texts(&items).into_iter().map(|(s, ..)| s).collect();
        assert!(
            !found.iter().any(|s| s.contains("Sem legenda")),
            "audio mode must omit 'Sem legenda': {found:?}"
        );
        assert!(
            found.iter().any(|s| s == "Áudio em português"),
            "the bar says the language is the audio's: {found:?}"
        );

        for size in [(2560, 1440), (1264, 1418), (1280, 720), (800, 600)] {
            let (mut hs, hd, _) = crate::ui::Screen::Ajuda.fixture(size).unwrap();
            let (items, hits) = layout(&hs, &hd, size, &mut fixed);
            let shown_texts: Vec<String> = texts(&items).into_iter().map(|(s, ..)| s).collect();
            assert!(
                shown_texts
                    .iter()
                    .any(|s| s == Msg::HelpGroupPlayback.text(hd.lang)),
                "help heading missing at {size:?}"
            );
            if hd.lang == UiLang::Pt {
                for key in super::super::shortcuts::SHORTCUTS
                    .iter()
                    .flat_map(|s| s.keys)
                {
                    let k = key.text(UiLang::Pt);
                    for forbidden in ["Space", "Wheel", "Dbl-click"] {
                        assert!(
                            !k.contains(forbidden),
                            "unlocalized keycap '{k}' contains '{forbidden}'"
                        );
                    }
                }
            }
            if size == (2560, 1440) {
                // The descriptions of a column all start at the same x, whatever their group.
                let shown = texts(&items);
                for groups in super::super::shortcuts::Group::THREE {
                    let starts: Vec<f32> = super::super::shortcuts::SHORTCUTS
                        .iter()
                        .filter(|s| groups.contains(&s.group))
                        .map(|s| s.label.text(hd.lang))
                        .map(|label| shown.iter().find(|t| t.0 == label).unwrap().1)
                        .collect();
                    assert!(
                        starts.iter().all(|x| (x - starts[0]).abs() < 0.5),
                        "{groups:?}: {starts:?}"
                    );
                }
            }
            if size == (800, 600) {
                // Single-column compact layout scrolls to reveal later shortcut groups.
                let max = hits
                    .iter()
                    .find_map(|h| match h.action {
                        Action::Scroll(m, _) => Some(f32::from(m)),
                        _ => None,
                    })
                    .expect("expected scroll area at (800, 600)");
                let mut seen = std::collections::BTreeSet::new();
                for frac in 0..=20 {
                    hs.scroll = max * frac as f32 / 20.0;
                    let (scrolled, _) = layout(&hs, &hd, size, &mut fixed);
                    for (s, ..) in texts(&scrolled) {
                        seen.insert(s);
                    }
                }
                for sc in super::super::shortcuts::SHORTCUTS {
                    let label = sc.label.text(hd.lang);
                    assert!(
                        seen.contains(label),
                        "help shortcut '{label}' missing across scroll range [0, {max}] at {size:?}"
                    );
                }
            } else {
                let scroll_hit = hits.iter().find(|h| matches!(h.action, Action::Scroll(..)));
                assert!(
                    scroll_hit.is_none(),
                    "help modal should fit without scrolling at {size:?}: {scroll_hit:?}"
                );
                for sc in super::super::shortcuts::SHORTCUTS {
                    let label = sc.label.text(hd.lang);
                    assert!(
                        shown_texts.iter().any(|s| s == label),
                        "help shortcut '{label}' missing at {size:?}"
                    );
                    for key in sc.keys {
                        let key = key.text(hd.lang);
                        assert!(
                            shown_texts.iter().any(|s| s == key),
                            "help keycap '{key}' missing at {size:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn secondary_pill_hidden_on_primary_and_single_track_and_wins_hit_test() {
        let mut data = with_tracks();
        // With 2 selectable subtitles (id 3 active, id 4 inactive): only row 4 gets a "2" pill.
        let state = tracks_state(None);
        let (_, hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        let sec_hits: Vec<_> = hits
            .iter()
            .filter(|h| matches!(h.action, Action::SecondarySubtitle(_)))
            .collect();
        assert_eq!(sec_hits.len(), 1);
        assert_eq!(sec_hits[0].action, Action::SecondarySubtitle(Some(4)));
        let pill_rect = sec_hits[0].rect;
        let cx = pill_rect.x as f32 + pill_rect.w as f32 / 2.0;
        let cy = pill_rect.y as f32 + pill_rect.h as f32 / 2.0;
        assert_eq!(
            hit(&hits, cx, cy).map(|h| h.action),
            Some(Action::SecondarySubtitle(Some(4))),
            "\"2\" pill must take priority over row click"
        );

        // With <2 selectable subtitles, no "2" pill is shown.
        data.subtitles.retain(|t| t.id != Some(4));
        let (_, single_hits) = layout(&state, &data, (2560, 1440), &mut fixed);
        assert!(
            !single_hits
                .iter()
                .any(|h| matches!(h.action, Action::SecondarySubtitle(_)))
        );

        // Notice::SecondarySubtitle localizes across all 4 languages.
        let notice_state = UiState {
            notice: Some((Notice::SecondarySubtitle, std::time::Instant::now())),
            ..Default::default()
        };
        let mut labels = Vec::new();
        for lang in [UiLang::Pt, UiLang::En, UiLang::Zh, UiLang::Ja] {
            let mut d = with_tracks();
            d.lang = lang;
            d.subtitles[1].secondary = true;
            let (items, _) = layout(&notice_state, &d, (1920, 1080), &mut fixed);
            labels.push(texts(&items)[0].0.clone());
        }
        assert_eq!(
            labels,
            [
                "Legenda secundária",
                "Secondary subtitle",
                "副字幕",
                "副字幕"
            ]
        );
    }

    #[test]
    fn looks_page_dims_under_subtitles_and_keeps_heading_visible_across_sizes() {
        for lang in UiLang::ALL {
            assert!(!Msg::SubPreviewSample.text(lang).is_empty());
            assert!(!Msg::BlurRow.text(lang).is_empty());
            assert!(!Msg::HalfBox.text(lang).is_empty());
        }
        let state = UiState {
            panel: Panel::Settings,
            section: 3,
            looks: crate::ui::LooksPage::Open,
            ..Default::default()
        };
        let data = crate::ui::Screen::Leg
            .fixture_in((2560, 1440), UiLang::Pt)
            .unwrap()
            .1;
        for size in [(2560, 1440), (1920, 1080), (1280, 900), (960, 720)] {
            let (items, hits) = layout(&state, &data, size, &mut fixed);
            assert!(
                items
                    .iter()
                    .any(|i| matches!(i, DrawItem::Shape(s) if s.flags & SHAPE_SHADE != 0)),
                "looks backdrop must draw on SHAPE_SHADE layer at {size:?}"
            );
            let style_headings = texts(&items)
                .into_iter()
                .filter(|(t, _, _, _)| t == "Estilo")
                .count();
            assert!(
                style_headings >= 1,
                "\"Estilo\" heading must stay visible at {size:?}"
            );
            let has_blur = |hs: &[HitRect]| {
                hs.iter()
                    .any(|h| matches!(h.action, Action::Field(crate::sub_style::Field::Blur, _)))
            };
            if size.0 < 1280 && !has_blur(&hits) {
                let mut scrolled = state.clone();
                scrolled.scroll = scroll_room(&hits, None)
                    .unwrap_or_else(|| panic!("blur row unreachable at {size:?}"));
                let (_, scrolled_hits) = layout(&scrolled, &data, size, &mut fixed);
                assert!(
                    has_blur(&scrolled_hits),
                    "blur row must be clickable after scrolling at {size:?}"
                );
            } else {
                assert!(has_blur(&hits), "blur row must be clickable at {size:?}");
            }
        }
        // Stepper buttons appear on Wide LooksPage column 3 and on the one-column Subtitles tab.
        let (_, wide_hits) = layout(&state, &data, (1920, 1080), &mut fixed);
        assert!(
            wide_hits
                .iter()
                .any(|h| matches!(h.action, Action::Step(Key::SubScale, -1)))
        );
        assert!(
            wide_hits
                .iter()
                .any(|h| matches!(h.action, Action::Step(Key::SubOffset, 1)))
        );
        let sub_state = UiState {
            panel: Panel::Settings,
            section: 3,
            looks: crate::ui::LooksPage::Closed,
            ..Default::default()
        };
        let (_, sub_hits) = layout(&sub_state, &data, (1080, 1920), &mut fixed);
        assert!(
            sub_hits
                .iter()
                .any(|h| matches!(h.action, Action::Step(Key::SubScale, -1)))
        );
        assert!(
            sub_hits
                .iter()
                .any(|h| matches!(h.action, Action::Step(Key::SubOffset, 1)))
        );
    }

    #[test]
    fn option_a_font_picker_keeps_columns_bright_and_highlights_font_row() {
        let state = UiState {
            panel: Panel::Settings,
            section: 3,
            looks: crate::ui::LooksPage::Fonts,
            ..Default::default()
        };
        let data = crate::ui::Screen::Leg
            .fixture_in((1920, 1080), UiLang::Pt)
            .unwrap()
            .1;
        for size in [(1920, 1080), (2560, 1440)] {
            let (items, _) = layout(&state, &data, size, &mut fixed);
            let all_texts = texts(&items);
            assert!(
                all_texts.iter().any(|(t, _, _, _)| t == "‹ Fonte"),
                "Col 3 heading must read '‹ Fonte' at {size:?}"
            );
            assert!(
                all_texts.iter().any(|(t, _, _, _)| t == "‹"),
                "Active Font row must flip chevron to '‹' at {size:?}"
            );
            // Option A: zero BACK = 0.42 dimming on Col 1 & Col 2 headings or Font/Style labels.
            for label in ["‹ Legenda", "Estilo", "Fonte", "Peso", "Cor"] {
                let alpha = items
                    .iter()
                    .find_map(|i| match i {
                        DrawItem::Text { text, style, .. } if text == label => {
                            Some(((style.color >> 24) & 0xFF) as f32 / 255.0)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing label {label} at {size:?}"));
                assert!(
                    alpha > 0.70,
                    "label {label} must remain bright (not dimmed to 0.42), got alpha={alpha:.2} at {size:?}"
                );
            }
            // Subtle tonal highlight pill behind active Font row (white at 0.08 alpha).
            assert!(
                items.iter().any(|i| matches!(
                    i,
                    DrawItem::Shape(s) if s.flags & SHAPE_SHADE == 0 && s.color_a == white(0.08)
                )),
                "active Font row must draw subtle white(0.08) highlight pill at {size:?}"
            );
        }
    }

    #[test]
    fn tall_subtitles_and_fonts_reserve_preview_strip_and_home_empty_shades() {
        let data = crate::ui::Screen::Leg
            .fixture_in((1264, 1386), UiLang::Pt)
            .unwrap()
            .1;
        for looks in [crate::ui::LooksPage::Closed, crate::ui::LooksPage::Fonts] {
            let state = UiState {
                panel: Panel::Settings,
                section: 3,
                looks,
                ..Default::default()
            };
            let (items, hits) = layout(&state, &data, (1264, 1386), &mut fixed);
            assert!(
                items
                    .iter()
                    .any(|i| matches!(i, DrawItem::Shape(s) if s.flags & SHAPE_SHADE != 0)),
                "Tall subtitles/fonts must draw backdrop on SHAPE_SHADE for {looks:?}"
            );
            let bar_top = hits
                .iter()
                .filter(|h| {
                    matches!(
                        h.action,
                        Action::PlayPause | Action::Seek | Action::Settings
                    )
                })
                .map(|h| h.rect.y)
                .min();
            let preview_top =
                subtitle_preview_top(&state, (1264, 1386), 1.0, bar_top, true).unwrap();
            if looks == crate::ui::LooksPage::Fonts {
                assert!(texts(&items).iter().any(|(t, _, _, _)| t == "‹ Fonte"));
                for h in &hits {
                    if matches!(h.action, Action::Family(_) | Action::ScrollFontsTrack(_)) {
                        assert!(
                            h.rect.y + h.rect.h as i32 <= preview_top,
                            "font hit overlapped preview strip: {h:?} > {preview_top}"
                        );
                    }
                }
            }
        }
        // Bug 7: Empty Home puts full-screen black backdrop on SHAPE_SHADE when subtitle editor is open.
        for (size, looks) in [
            ((1920, 1080), crate::ui::LooksPage::Open),
            ((1264, 1386), crate::ui::LooksPage::Closed),
        ] {
            let mut home_data = data.clone();
            home_data.home = Some(crate::ui::HomeView::default());
            let state = UiState {
                panel: Panel::Settings,
                section: 3,
                looks,
                ..Default::default()
            };
            let (items, _) = layout(&state, &home_data, size, &mut fixed);
            let full_shapes: Vec<_> = items
                .iter()
                .filter_map(|i| match i {
                    DrawItem::Shape(s) if s.rect.w == size.0 && s.rect.h == size.1 => Some(s),
                    _ => None,
                })
                .collect();
            assert!(!full_shapes.is_empty());
            for s in full_shapes {
                assert!(
                    s.flags & SHAPE_SHADE != 0,
                    "empty Home full-screen shape must use SHAPE_SHADE at {size:?}: {s:?}"
                );
            }
        }
        // Bug 12: pt-BR gender agreement and folder rule hairline.
        assert_eq!(Msg::HalfBox.text(UiLang::Pt), "Meio");
        let state = UiState {
            panel: Panel::Settings,
            section: 3,
            looks: crate::ui::LooksPage::Open,
            ..Default::default()
        };
        let mut with_folder = data;
        with_folder.settings.as_mut().unwrap().folder_sub_ass =
            Some(crate::ui::data::FolderSubAssUi::CanRemember);
        let (items, hits) = layout(&state, &with_folder, (1920, 1080), &mut fixed);
        assert!(texts(&items).iter().any(|(t, _, _, _)| t == "Nenhuma"));
        let folder_hit = hits
            .iter()
            .find(|h| h.action == Action::RememberFolderSubAss)
            .expect("folder rule row hit")
            .rect;
        assert!(
            items.iter().any(|i| match i {
                DrawItem::Shape(s) => {
                    s.rect.h <= 2
                        && s.rect.x <= folder_hit.x + 2
                        && (s.rect.y - folder_hit.y).abs() <= 2
                }
                _ => false,
            }),
            "folder rule row must have a hairline rule along its top edge"
        );
    }
}
