//! The panels in the shapes of the mockups (`config-v2/responsivo`, `revisao-visual`): the
//! settings, the tracks, the subtitle styles and the shortcuts on the same three columns, two or
//! one on a narrower window, and the scrolling all of them share.
//!
//! A one-column panel shows one section at a time under a line of section names. A panel
//! taller than its room, between the header and the bar, scrolls: the rows past the window are
//! left out whole and the rows near a cut edge fade, row by row.

use super::data::{
    FolderContentUi, FolderSubAssUi, LanguageChoice, LooksPage, SettingsView, TrackItem, UiData,
    UiState, UpdateUi,
};
use super::draw::{Shape, TextStyle, rgba, white};
use super::layout::{
    ASCENT, Action, Class, DIM, DrawItem, EDGE, FAINT, FLOOR_PRIMARY, FLOOR_TARGET, FLOOR_TEXT,
    HitRect, Measure, Page, SOFT, baseline_in, choice_names, fit,
};
use super::text::{Msg, UiLang};
use crate::settings::Key;

/// Rows of a panel seen through a window of the screen, `top` to `bottom`. Each row is drawn
/// where it falls unscrolled and ended with [`Rows::end`]; [`Rows::show`] then moves them by the
/// scroll, leaves out whole each row whose top or baseline falls outside the window, and fades
/// the rows near a cut edge.
pub(super) struct Rows {
    top: f32,
    bottom: f32,
    scroll: f32,
    items: usize,
    hits: usize,
    rows: Vec<Row>,
}

struct Row {
    /// Where the row's draw items and click areas end.
    items: usize,
    hits: usize,
    top: f32,
    /// The baseline of the row's last line.
    baseline: f32,
    bottom: f32,
}

impl Rows {
    pub(super) fn new(p: &Page, top: f32, bottom: f32) -> Self {
        Self::new_scrolled(p, top, bottom, 0.0)
    }

    pub(super) fn new_scrolled(p: &Page, top: f32, bottom: f32, scroll: f32) -> Self {
        Rows {
            top,
            bottom,
            scroll: scroll.max(0.0),
            items: p.items.len(),
            hits: p.hits.len(),
            rows: Vec::new(),
        }
    }

    /// Hover check for an unscrolled `rect` inside this scrolling viewport: requires the cursor
    /// to sit inside `[self.top, self.bottom]` and maps it by `+self.scroll`.
    pub(super) fn hovered(&self, state: &UiState, rect: super::draw::Rect) -> bool {
        let dy = self.scroll.round();
        state.hover.is_some_and(|(hx, hy)| {
            hy >= self.top
                && hy <= self.bottom
                && HitRect {
                    rect,
                    action: Action::Inside,
                }
                .contains(hx, hy + dy)
        })
    }

    /// Ends the row drawn since the last one.
    pub(super) fn end(&mut self, p: &Page, top: f32, baseline: f32, bottom: f32) {
        self.rows.push(Row {
            items: p.items.len(),
            hits: p.hits.len(),
            top,
            baseline,
            bottom,
        });
    }

    /// How far rows that end at `end` scroll in a window that closes at `bottom`.
    fn reach(p: &Page, end: f32, bottom: f32) -> f32 {
        if end > bottom + 0.5 {
            // The last row can always leave the fade.
            (end - bottom + p.f(48.0, 28.0)).ceil()
        } else {
            0.0
        }
    }

    /// Scrolls the rows by `scroll`, kept in range, between `left` and `right`. The window
    /// takes the clicks between the rows: [`Action::Scroll`] when the rows pass it, else
    /// [`Action::Inside`].
    pub(super) fn show(self, p: &mut Page, scroll: f32, left: f32, right: f32) {
        let end = self.rows.iter().map(|r| r.bottom).fold(self.top, f32::max);
        let room = self.bottom - self.top;
        let fade = p.f(48.0, 28.0);
        let max = Self::reach(p, end, self.bottom);
        let scroll = scroll.clamp(0.0, max).round();
        let window = p.rect(left, self.top, right, self.bottom);
        let action = if max > 0.0 {
            let max = max.min(f32::from(u16::MAX));
            Action::Scroll(max as u16, scroll.min(max) as u16)
        } else {
            Action::Inside
        };
        let items: Vec<DrawItem> = p.items.drain(self.items..).collect();
        let hits: Vec<HitRect> = p.hits.drain(self.hits..).collect();
        p.hits.push(HitRect {
            rect: window,
            action,
        });
        let dy = -scroll as i32;
        let (top, bottom) = (self.top.round() as i32, self.bottom.round() as i32);
        let target = (FLOOR_TARGET * p.density()).round() as i32;
        let (mut item, mut hit) = (0, 0);
        for row in &self.rows {
            let (row_items, row_hits) = (
                &items[item..row.items - self.items],
                &hits[hit..row.hits - self.hits],
            );
            (item, hit) = (row.items - self.items, row.hits - self.hits);
            let (row_top, baseline) = (row.top - scroll, row.baseline - scroll);
            let mut alpha: f32 = 1.0;
            if max > 0.0 {
                alpha = alpha.min((self.bottom - baseline) / fade);
                if scroll > 0.0 {
                    // Rows above are hidden: the top row dims as it nears the edge, whatever
                    // its height.
                    alpha = alpha.min(0.3 + (row_top - self.top) / fade);
                }
            }
            let alpha = alpha.clamp(0.0, 1.0);
            if row_top < self.top - 0.5 || baseline > self.bottom + 0.5 || alpha < 0.12 {
                continue;
            }
            p.items
                .extend(row_items.iter().map(|i| moved(i.clone(), dy, alpha)));
            for h in row_hits {
                // The click areas keep to the window: its edges border the header and the bar.
                let (y0, y1) = (
                    (h.rect.y + dy).max(top),
                    (h.rect.y + h.rect.h as i32 + dy).min(bottom),
                );
                // A row half under the fade answers once scrolled in, never on a sliver.
                if y1 - y0 >= target.min(h.rect.h as i32) {
                    p.hits.push(HitRect {
                        rect: super::draw::Rect {
                            y: y0,
                            h: (y1 - y0) as u32,
                            ..h.rect
                        },
                        action: h.action,
                    });
                }
            }
        }
        // Anything drawn after the last row stays as it is.
        p.items.extend(items[item..].iter().cloned());
        p.hits.extend(hits[hit..].iter().copied());
        if max > 0.0 {
            let content_h = (end - self.top).max(room + 1.0);
            let bar_w = (3.0 * p.density()).max(2.0);
            let thumb_h = (room * (room / content_h)).clamp(p.f(36.0, 24.0), room);
            let frac = (scroll / max).clamp(0.0, 1.0);
            let thumb_y = self.top + frac * (room - thumb_h);
            let thumb_x = (right - bar_w).round();
            p.shape(Shape::solid(
                p.rect(thumb_x, thumb_y, thumb_x + bar_w, thumb_y + thumb_h),
                bar_w / 2.0,
                white(0.28),
            ));
        }
    }
}

/// `color` with its alpha times `alpha`.
fn faded(color: u32, alpha: f32) -> u32 {
    let a = ((color >> 24) as f32 * alpha).round() as u32;
    (color & 0x00ff_ffff) | (a.min(255) << 24)
}

/// `item` moved down by `dy` pixels, its ink times `alpha`.
pub(super) fn moved(item: DrawItem, dy: i32, alpha: f32) -> DrawItem {
    match item {
        DrawItem::Layer(_) => item,
        DrawItem::Shape(mut s) => {
            s.rect.y += dy;
            s.color_a = faded(s.color_a, alpha);
            s.color_b = faded(s.color_b, alpha);
            DrawItem::Shape(s)
        }
        DrawItem::Text {
            mut style,
            text,
            x,
            baseline,
            tracking,
            shadow,
        } => {
            style.color = faded(style.color, alpha);
            DrawItem::Text {
                style,
                text,
                x,
                baseline: baseline + dy,
                tracking,
                shadow,
            }
        }
        DrawItem::Icon {
            path,
            x,
            y,
            size,
            stroke,
            color,
            shadow,
        } => DrawItem::Icon {
            path,
            x,
            y: y + dy,
            size,
            stroke,
            color: faded(color, alpha),
            shadow,
        },
        DrawItem::Picture {
            picture,
            mut rect,
            radius,
        } => {
            rect.y += dy;
            DrawItem::Picture {
                picture,
                rect,
                radius,
            }
        }
    }
}

/// A round dot of `side` pixels centered on `(x, y)`.
pub(super) fn dot(p: &mut Page, x: f32, y: f32, side: f32, color: u32) {
    let rect = p.rect(
        x - side / 2.0,
        y - side / 2.0,
        x + side / 2.0,
        y + side / 2.0,
    );
    p.shape(Shape::solid(rect, rect.w.min(rect.h) as f32 / 2.0, color));
}

pub(super) fn hovered(state: &UiState, rect: super::draw::Rect) -> bool {
    state.hover.is_some_and(|(x, y)| {
        HitRect {
            rect,
            action: Action::Inside,
        }
        .contains(x, y)
    })
}

/// A line of names that wraps, the active one white after a dot: the sections of a
/// one-column panel (`.secs`), the network's kinds (`.kind`) and the information's labels.
#[derive(Clone)]
pub(super) struct Names {
    pub(super) style: TextStyle,
    pub(super) gap: f32,
    pub(super) row_gap: f32,
    /// The height of a line.
    pub(super) line: f32,
    /// The dot's side.
    pub(super) dot: f32,
    /// The dot's bottom over the baseline.
    pub(super) lift: f32,
    /// `None`: the active word moves aside for its dot. `Some(lead)`: the words keep their
    /// places, the dot `lead` before the first one and halfway in the gap before any other.
    pub(super) hang: Option<f32>,
}

impl Names {
    /// Each name's left edge and line, from `left`, a new line when the next passes `right`.
    pub(super) fn flow(
        &self,
        names: &[&str],
        active: Option<usize>,
        (left, right): (f32, f32),
        measure: &mut Measure,
    ) -> Vec<(f32, f32, usize)> {
        let mark = if self.hang.is_none() {
            2.0 * self.dot
        } else {
            0.0
        };
        let (mut x, mut line) = (left, 0);
        names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let width =
                    measure(&self.style, name, 0.0) + if Some(i) == active { mark } else { 0.0 };
                if x > left && x + width > right {
                    (x, line) = (left, line + 1);
                }
                let placed = (x, width, line);
                x += width + self.gap;
                placed
            })
            .collect()
    }

    pub(super) fn height(&self, lines: usize) -> f32 {
        lines as f32 * self.line + lines.saturating_sub(1) as f32 * self.row_gap
    }

    /// Draws the line from `top`; a click on a name gives `action` of its index. Returns the
    /// baseline of the last line and the bottom of the lines.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_in(
        &self,
        p: &mut Page,
        rows: Option<&Rows>,
        state: &UiState,
        names: &[&str],
        active: Option<usize>,
        (left, right, top): (f32, f32, f32),
        action: &dyn Fn(usize) -> Action,
        measure: &mut Measure,
    ) -> (f32, f32) {
        let placed = self.flow(names, active, (left, right), measure);
        let lines = placed.last().map_or(0, |&(_, _, l)| l + 1);
        let mut last = top;
        for (i, (name, &(x, width, line))) in names.iter().zip(&placed).enumerate() {
            let line_top = top + line as f32 * (self.line + self.row_gap);
            let baseline = baseline_in(line_top, self.line, self.style.size);
            last = baseline;
            let rect = p.rect(
                x - self.gap / 2.0,
                line_top - self.row_gap / 2.0,
                x + width + self.gap / 2.0,
                line_top + self.line + self.row_gap / 2.0,
            );
            let is_hovered = match rows {
                Some(r) => r.hovered(state, rect),
                None => hovered(state, rect),
            };
            let mut text_x = x;
            let alpha = if Some(i) == active {
                let center = match self.hang {
                    Some(lead) if i == 0 => x - lead,
                    Some(_) => x - self.gap / 2.0,
                    None => {
                        text_x += 2.0 * self.dot;
                        x + 0.27 * self.dot
                    }
                };
                let bottom = baseline - self.lift;
                dot(p, center, bottom - self.dot / 2.0, self.dot, white(1.0));
                1.0
            } else if is_hovered {
                DIM
            } else {
                FAINT
            };
            let style = TextStyle {
                color: white(alpha),
                ..self.style
            };
            p.text(style, name, text_x, baseline, 0.0);
            // The line is at least a click target tall; the gap splits between neighbours.
            p.hits.push(HitRect {
                rect,
                action: action(i),
            });
        }
        (last, top + self.height(lines))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw(
        &self,
        p: &mut Page,
        state: &UiState,
        names: &[&str],
        active: Option<usize>,
        place: (f32, f32, f32),
        action: &dyn Fn(usize) -> Action,
        measure: &mut Measure,
    ) -> (f32, f32) {
        self.draw_in(p, None, state, names, active, place, action, measure)
    }
}

/// Whether the window's panels go in one column.
pub(super) fn one_column(p: &Page) -> bool {
    p.class == Class::Tall || p.compact
}

/// The style of a one-column panel's section names.
fn names_style(p: &Page) -> TextStyle {
    p.style_min(32.0, FLOOR_PRIMARY, 400.0, white(FAINT))
}

/// The height of a line of those names, the first one of the panel.
pub(super) fn names_line(p: &Page) -> f32 {
    (1.2 * names_style(p).size).max(FLOOR_TARGET * p.density())
}

/// The bottom of a panel's room, over the bar.
fn room_bottom(p: &Page) -> f32 {
    p.bar_top() - p.f(24.0, 16.0)
}

/// Where a panel's rows stop: over the notice's line too while one shows; the rest scrolls in.
fn panel_bottom(p: &Page, state: &UiState) -> f32 {
    let bottom = room_bottom(p);
    if state.notice.is_none() {
        return bottom;
    }
    let (style, baseline) = super::layout::notice_line(p);
    bottom.min(baseline - ASCENT * style.size - p.f(10.0, 4.0))
}

// ------------------------------------------------------------------------------ settings

/// What a settings section holds.
enum Block {
    /// The steps of a mode, one choice of `Key`.
    Ladder(Key),
    /// An `.op` row: the setting's name and its choices.
    Op(Key, Msg),
    /// The subtitle looks: the row that opens their page, or on a one-column panel the page.
    Looks,
    /// Numeric stepper row (`− value +`, click value to reset).
    Stepper(Key, Msg),
    /// Installed version and update check/apply action row.
    Update,
}

/// Variant C's sections in their order: modes first.
const SECTIONS: [(Msg, &[Block]); 5] = [
    (
        Msg::Picture,
        &[
            Block::Ladder(Key::ImageQuality),
            Block::Op(Key::ImageEdgeUpscale, Msg::EdgeUpscaling),
            Block::Op(Key::HdrOutput, Msg::HdrOutput),
            Block::Op(Key::Hwdec, Msg::HardwareDecoding),
        ],
    ),
    (
        Msg::Motion,
        &[
            Block::Ladder(Key::Interp),
            Block::Op(Key::Pacing, Msg::Pacing),
            Block::Op(Key::CadenceDedup, Msg::DropRepeated),
            Block::Op(Key::Deinterlace, Msg::Deinterlace),
            Block::Op(Key::StillLock, Msg::SteadyStill),
        ],
    ),
    (
        Msg::Languages,
        &[
            Block::Op(Key::UiLang, Msg::UiLanguage),
            Block::Op(Key::AudioLang, Msg::PreferredAudio),
            Block::Op(Key::SubLang, Msg::PreferredSubtitles),
        ],
    ),
    (
        Msg::Subtitles,
        &[
            Block::Looks,
            Block::Op(Key::SubPosition, Msg::Position),
            Block::Op(Key::SubStyleAss, Msg::ApplyStyled),
        ],
    ),
    (
        Msg::Playback,
        &[
            Block::Op(Key::AutoplayNext, Msg::Autoplay),
            Block::Op(Key::KeepOpen, Msg::KeepOpen),
            Block::Op(Key::Resume, Msg::Resume),
            Block::Op(Key::ClickPause, Msg::ClickPause),
            Block::Op(Key::AutoUpdate, Msg::AutoUpdate),
            Block::Update,
        ],
    ),
];

/// Additional subtitle adjustment controls shown in `LooksPage` column 3 on Wide windows and
/// inline inside the Subtitles section on Medium / one-column layouts.
const SUBTITLE_EXTRAS: &[Block] = &[
    Block::Stepper(Key::SubScale, Msg::SubScaleRow),
    Block::Stepper(Key::SubOffset, Msg::SubOffsetRow),
    Block::Op(Key::SubUseMargins, Msg::SubMarginsRow),
    Block::Op(Key::SubHdrNits, Msg::SubHdrNitsRow),
    Block::Op(Key::SubSecondaryMode, Msg::SubSecondaryRow),
    Block::Op(Key::SubStripSdh, Msg::SubStripSdhRow),
];

/// The subtitle section.
pub(super) const SUBTITLES: usize = 3;
/// The playback section, whose choices are longer.
const PLAYBACK: usize = 4;
/// "Completa", the last step of motion: struck through while the engine refuses it.
const FULL_MOTION: usize = 3;
/// "Redesenhada", the last step of the image: the network, whose kinds show under it.
const REDRAWN: usize = 4;

/// The sizes of the panel's text and the grid of its rows.
#[derive(Clone)]
pub(super) struct Cfg {
    pub(super) head: TextStyle,
    pub(super) name: TextStyle,
    pub(super) choice: TextStyle,
    pub(super) rank: TextStyle,
    pub(super) word: TextStyle,
    /// The height of a row, and of each line of choices in it.
    pub(super) row: f32,
    /// Where the choices start, from the row's left edge.
    pub(super) opts: f32,
    /// The step between the two choices of a row; 0 lets them follow each other.
    pub(super) cell: f32,
    /// The room between choices that follow each other.
    pub(super) gap: f32,
    /// From a choice back to the middle of its dot.
    pub(super) lead: f32,
    /// From a ladder's left edge to the middle of its track.
    pub(super) rail: f32,
    pub(super) kinds: Names,
}

impl Cfg {
    pub(super) fn new(p: &Page, one: bool) -> Self {
        let target = FLOOR_TARGET * p.density();
        let choice = p.style_min(
            if one { 29.0 } else { 27.0 },
            FLOOR_PRIMARY,
            400.0,
            white(FAINT),
        );
        let word = p
            .style_min(58.0, FLOOR_PRIMARY, 360.0, white(1.0))
            .opsz(72.0);
        let kind = p.style_min(32.0, FLOOR_PRIMARY, 400.0, white(FAINT));
        let (s, lk) = (choice.size / 27.0, word.size / 58.0);
        Cfg {
            head: p.style_min(36.0, FLOOR_PRIMARY, 400.0, white(DIM)).italic(),
            name: p.style_min(31.0, FLOOR_PRIMARY, 400.0, white(0.90)),
            choice,
            rank: p.style(17.0, 400.0, white(DIM)),
            word,
            row: p.v(if one { 74.0 } else { 61.0 }).max(target),
            opts: 0.0,
            cell: 0.0,
            gap: 44.0 * s,
            lead: 18.0 * s,
            rail: lk * if one { 18.0 } else { 11.0 },
            kinds: Names {
                gap: 34.0 * kind.size / 32.0,
                row_gap: 0.0,
                line: (49.0 * lk).max(target),
                dot: 11.0 * kind.size / 32.0,
                lift: 0.11 * kind.size,
                hang: None,
                style: kind,
            },
        }
    }

    /// The scale of the choices over the 27 px they are drawn at.
    pub(super) fn s(&self) -> f32 {
        self.choice.size / 27.0
    }

    /// From a column's left edge to the words beside a ladder's track.
    fn text(&self) -> f32 {
        60.0 * self.word.size / 58.0
    }

    /// From a heading's baseline down to its first row.
    pub(super) fn rise(&self) -> f32 {
        33.0 * self.head.size / 36.0
    }

    /// The baselines of the name and of the choices in the row at `top`.
    pub(super) fn baselines(&self, top: f32) -> (f32, f32) {
        let mid = top + self.row / 2.0;
        (mid + 0.306 * self.name.size, mid + 0.315 * self.choice.size)
    }
}

/// The hairline over a row.
pub(super) fn rule(p: &mut Page, left: f32, right: f32, top: f32) {
    p.fill(left, top, right, top + p.density(), white(0.18));
}

/// A column's left edge, width, where its choices start, and its sections.
type Column = (f32, f32, f32, Vec<usize>);

/// Computes column choice alignment and width for `SUBTITLE_EXTRAS`.
pub(super) fn fit_subtitle_extras(
    cfg: &mut Cfg,
    lang: UiLang,
    (width, opts): (f32, f32),
    measure: &mut Measure,
) {
    let s = cfg.s();
    let (mut name, mut cell, mut second, mut last) = (0.0f32, 130.0 * s, 0.0f32, 0.0f32);
    for block in SUBTITLE_EXTRAS {
        let (title, choices): (Msg, Vec<&'static str>) = match block {
            Block::Op(key, title) => (*title, choice_names(*key, lang)),
            Block::Stepper(Key::SubScale, title) => (*title, vec!["−", "100%", "+"]),
            Block::Stepper(Key::SubOffset, title) => (*title, vec!["−", "−20%", "+"]),
            _ => continue,
        };
        name = name.max(measure(&cfg.name, title.text(lang), 0.0));
        if let [a, b] = choices[..] {
            cell = cell.max(measure(&cfg.choice, a, 0.0) + 40.0 * s);
            second = second.max(measure(&cfg.choice, b, 0.0));
        } else if choices.len() == 3 {
            let ink: f32 = choices.iter().map(|w| measure(&cfg.choice, w, 0.0)).sum();
            last = last.max(ink + cfg.gap * 2.0);
        }
    }
    last = last.max(cell + second);
    cfg.cell = cell;
    cfg.opts = opts.max(name + 27.0 * s).min((width - last).max(0.0));
}

/// Draws `SUBTITLE_EXTRAS` starting at `y`. Returns the bottom.
#[allow(clippy::too_many_arguments)]
pub(super) fn subtitle_extras(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, mut y): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    for block in SUBTITLE_EXTRAS {
        let place = (x, width, y);
        y = match *block {
            Block::Op(key, name) => op(
                p,
                rows,
                state,
                view,
                cfg,
                (key, name.text(p.lang)),
                place,
                measure,
            ),
            Block::Stepper(key, name) => stepper_row(
                p,
                rows,
                state,
                view,
                cfg,
                (key, name.text(p.lang)),
                place,
                measure,
            ),
            _ => y,
        };
    }
    y
}

/// Sets where the choices of a column start: past its longest name, and early enough for its
/// longest pair of choices. Returns each section's step between two choices, and the width.
fn fit_column(
    cfg: &mut Cfg,
    (lang, one, include_sub_extras): (UiLang, bool, bool),
    sections: &[usize],
    (width, room, opts): (f32, f32, f32),
    measure: &mut Measure,
) -> (Vec<f32>, f32) {
    let s = cfg.s();
    let (mut name, mut last) = (0.0f32, 0.0f32);
    let mut cells = Vec::new();
    for &section in sections {
        let base = match section {
            _ if one => 159.0,
            PLAYBACK => 150.0,
            _ => 130.0,
        };
        let (mut cell, mut second) = (base * s, 0.0f32);
        let extra: &[Block] = if section == SUBTITLES && include_sub_extras {
            SUBTITLE_EXTRAS
        } else {
            &[]
        };
        for block in SECTIONS[section].1.iter().chain(extra) {
            let (title, choices): (Msg, Vec<&'static str>) = match block {
                Block::Op(key, title) => (*title, choice_names(*key, lang)),
                Block::Stepper(Key::SubScale, title) => (*title, vec!["−", "100%", "+"]),
                Block::Stepper(Key::SubOffset, title) => (*title, vec!["−", "−20%", "+"]),
                _ => continue,
            };
            name = name.max(measure(&cfg.name, title.text(lang), 0.0));
            if let [a, b] = choices[..] {
                cell = cell.max(measure(&cfg.choice, a, 0.0) + 40.0 * s);
                second = second.max(measure(&cfg.choice, b, 0.0));
            } else if choices.len() == 3 {
                let ink: f32 = choices.iter().map(|w| measure(&cfg.choice, w, 0.0)).sum();
                last = last.max(ink + cfg.gap * 2.0);
            }
        }
        last = last.max(cell + second);
        cells.push(cell);
    }
    cfg.opts = opts.max(name + 27.0 * s).min((room - last).max(0.0));
    (cells, width.max(cfg.opts + last).min(room.max(width)))
}

/// The names of a one-column panel's sections from `start` on, the open one with its dot.
/// Returns where the section starts.
fn tabs(
    p: &mut Page,
    state: &UiState,
    cfg: &Cfg,
    titles: &[&str],
    open: usize,
    start: f32,
    measure: &mut Measure,
) -> f32 {
    let secs = names_style(p);
    let (k, lead) = (secs.size / 32.0, cfg.text());
    let names = Names {
        gap: 42.0 * k,
        row_gap: 8.0 * k,
        line: names_line(p),
        dot: 12.0 * k,
        lift: 0.11 * secs.size,
        hang: Some(lead - cfg.rail),
        style: secs,
    };
    // The names stand on the line of the steps' words, the dot on their track.
    let (left, right) = (p.v(EDGE), p.width - p.v(EDGE));
    let lines = names
        .flow(titles, Some(open), (left + lead, right), measure)
        .last()
        .map_or(1, |&(_, _, line)| line + 1);
    let below = start + names.height(lines);
    // A click between two names stays in the panel.
    let line = p.rect(left, start, right, below);
    p.hits.push(HitRect {
        rect: line,
        action: Action::Inside,
    });
    names.draw(
        p,
        state,
        titles,
        Some(open),
        (left + lead, right, start),
        &|i| Action::Section(i as u8),
        measure,
    );
    below + p.f(42.0, 14.0)
}

/// The settings: three columns on a Wide window, two on a Medium one, and on a Tall or compact
/// window the open section alone under the line of section names. Rows of every column stand on
/// one grid and their choices start on one line. A ladder sets a mode in one click on its step; a
/// click on a choice picks it, on the row's name moves to the next; a click on a language puts it
/// first.
pub(super) fn settings(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    data: &UiData,
    measure: &mut Measure,
) {
    let one = one_column(p);
    let mut cfg = Cfg::new(p, one);
    let (w, u) = (p.width, p.v(1.0));
    let (start, bottom) = (p.panel_top(), panel_bottom(p, state));
    let edge = p.v(EDGE);
    let (columns, first, top, content_bottom): (Vec<Column>, f32, f32, f32) = if one {
        let width = w - 2.0 * edge;
        let open = usize::from(state.section).min(SECTIONS.len() - 1);
        let titles = SECTIONS.map(|(name, _)| name.text(p.lang));
        let top = tabs(p, state, &cfg, &titles, open, start, measure);
        let (content_bottom, has_preview) = if open == SUBTITLES {
            super::layout::one_column_preview_bottom(p, top, bottom)
        } else {
            (bottom, false)
        };
        if has_preview {
            rule(p, edge, edge + width, content_bottom);
        }
        if open == SUBTITLES && state.looks == LooksPage::Fonts {
            let first = top + cfg.head.size + cfg.rise();
            let place = (edge, width, first, content_bottom);
            return super::looks::font_list(p, state, view, &cfg, place, measure);
        }
        (
            vec![(edge, width, width / 2.0, vec![open])],
            top,
            top,
            content_bottom,
        )
    } else {
        let first = (291.0 * u).max(start + cfg.head.size + cfg.rise());
        if state.looks != LooksPage::Closed {
            return super::looks::page(p, state, view, cfg, (first, bottom), measure);
        }
        let columns = if p.class == Class::Wide {
            let extra = (w - 2560.0 * u).max(0.0);
            vec![
                (edge, 600.0 * u, 340.0 * u, vec![0]),
                (796.0 * u + extra / 2.0, 640.0 * u, 384.0 * u, vec![1, 3]),
                (1536.0 * u + extra, 928.0 * u, 400.0 * u, vec![2, 4]),
            ]
        } else {
            let gap = p.f(100.0, 32.0);
            let column = (w - 2.0 * edge - gap) / 2.0;
            vec![
                (edge, column, 340.0 * u, vec![0, 2]),
                (edge + column + gap, column, 384.0 * u, vec![1, 3, 4]),
            ]
        };
        (columns, first, first - cfg.rise() - cfg.head.size, bottom)
    };
    let row = cfg.row;
    // The next line of the grid at or under `y`.
    let line = |y: f32| first + ((y - first) / row - 0.01).ceil().max(0.0) * row;
    let include_sub_extras = one || p.class != Class::Wide;
    let mut rows = Rows::new_scrolled(p, top, content_bottom, state.scroll);
    let (mut left, mut right) = (w, 0.0f32);
    for (c, (x, width, opts, sections)) in columns.iter().enumerate() {
        let room = columns
            .get(c + 1)
            .map_or(*width, |next| next.0 - x - 48.0 * u);
        let (cells, width) = fit_column(
            &mut cfg,
            (p.lang, one, include_sub_extras),
            sections,
            (*width, room, *opts),
            measure,
        );
        (left, right) = (left.min(*x), right.max(x + width));
        let mut y = first;
        for (n, &section) in sections.iter().enumerate() {
            let (title, blocks) = &SECTIONS[section];
            cfg.cell = cells[n];
            if !one {
                if n > 0 {
                    y = line(y) + 2.0 * row;
                }
                let baseline = y - cfg.rise();
                p.text(cfg.head, title.text(p.lang), *x, baseline, 0.0);
                rows.end(p, baseline - cfg.head.size, baseline, baseline);
            }
            for block in blocks.iter() {
                let place = (*x, width, y);
                y = match *block {
                    Block::Ladder(key) => {
                        // The first word's middle, not its line's top, answers the heading.
                        let from = if one {
                            y
                        } else {
                            y - 6.0 * cfg.word.size / 58.0
                        };
                        let place = (*x, width, from);
                        let below = ladder(p, &mut rows, state, view, &cfg, key, place, measure);
                        if one {
                            below + p.v(57.0)
                        } else if key == Key::ImageQuality {
                            line(below).max(first + 9.0 * row)
                        } else {
                            line(below)
                        }
                    }
                    Block::Looks if one => {
                        super::looks::column(p, &mut rows, state, view, &cfg, place, measure)
                    }
                    Block::Looks => {
                        super::looks::style_row(p, &mut rows, state, view, &cfg, place, measure)
                    }
                    Block::Op(key, name) => {
                        let named = (key, name.text(p.lang));
                        let end = op(p, &mut rows, state, view, &cfg, named, place, measure);
                        if key == Key::SubStyleAss && include_sub_extras {
                            folder_sub_ass_row(
                                p,
                                &mut rows,
                                state,
                                view,
                                &cfg,
                                (*x, width, end),
                                measure,
                            )
                        } else {
                            end
                        }
                    }
                    Block::Stepper(key, name) => stepper_row(
                        p,
                        &mut rows,
                        state,
                        view,
                        &cfg,
                        (key, name.text(p.lang)),
                        place,
                        measure,
                    ),
                    Block::Update => update_row(p, &mut rows, state, data, &cfg, place, measure),
                };
            }
            if section == SUBTITLES && include_sub_extras {
                y = subtitle_extras(p, &mut rows, state, view, &cfg, (*x, width, y), measure);
            }
        }
    }
    rows.show(p, state.scroll, left, right);
}

/// `.lad`: the steps of `key` down a track, a dot on each, the larger one on the active step and
/// the track white down to it; "Completa" struck through on a dashed track while the engine
/// refuses it, and the network's kinds under "Redesenhada", whose lines stay reserved on every
/// step so that the rows below never move. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn ladder(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    key: Key,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    #[derive(Clone, Copy, PartialEq)]
    enum Step {
        Passed,
        Active,
        Ahead,
        Refused,
    }
    let names = choice_names(key, p.lang);
    let refused = key == Key::Interp && view.full_refused;
    let mut active = view.values.active(key);
    if refused && active == FULL_MOTION {
        // The engine runs the camera mode instead.
        active = FULL_MOTION - 1;
    }
    let (lk, d) = (cfg.word.size / 58.0, p.density());
    let line = (84.0 * lk).max(FLOOR_TARGET * d);
    let track_x = x + cfg.rail;
    let track = (4.0 * lk).max(2.0 * d);
    let (small, large) = ((14.0 * lk).max(8.0 * d), (22.0 * lk).max(12.0 * d));
    let word_x = x + 60.0 * lk;
    let (mut y, mut above): (f32, Option<f32>) = (top, None);
    for (i, name) in names.iter().enumerate() {
        let step = if refused && i == FULL_MOTION {
            Step::Refused
        } else if i == active {
            Step::Active
        } else if i < active {
            Step::Passed
        } else {
            Step::Ahead
        };
        let center = y + line / 2.0;
        // The dots sit on the middle of the lowercase letters.
        let node = center + 6.0 * lk;
        if let Some(from) = above {
            let (l, r) = (track_x - track / 2.0, track_x + track / 2.0);
            if step == Step::Refused {
                let half = (3.0 * lk).max(1.5 * d) / 2.0;
                let mut at = from + lk * if i == active + 1 { 16.0 } else { 9.0 };
                while at < node {
                    let end = (at + 5.0 * lk).min(node);
                    p.fill(track_x - half, at, track_x + half, end, white(0.50));
                    at += 11.0 * lk;
                }
            } else {
                let alpha = if step == Step::Ahead { 0.30 } else { 1.0 };
                p.fill(l, from, r, node, white(alpha));
            }
        }
        match step {
            Step::Active => dot(p, track_x, node, large, white(1.0)),
            Step::Passed | Step::Ahead => dot(p, track_x, node, small, white(1.0)),
            Step::Refused => {}
        }
        above = Some(node);
        let area = p.rect(x, y, x + width, y + line);
        let alpha = match step {
            Step::Active => 1.0,
            _ if rows.hovered(state, area) => DIM,
            Step::Passed => 0.78,
            Step::Ahead => FAINT,
            Step::Refused => 0.34,
        };
        let style = TextStyle {
            color: white(alpha),
            ..cfg.word
        };
        let baseline = center + 19.0 * lk;
        p.text(style, name, word_x, baseline, 0.0);
        if step == Step::Refused {
            // The strikeout crosses the middle of the lowercase letters, or of the ideographs.
            let thick = (2.0 * lk).max(1.5 * d);
            let lift = if matches!(p.lang, UiLang::Ja | UiLang::Zh) {
                0.38
            } else {
                0.276
            };
            let mid = baseline - lift * style.size;
            let right = word_x + measure(&style, name, 0.0);
            p.fill(
                word_x,
                mid - thick / 2.0,
                right,
                mid + thick / 2.0,
                white(0.66),
            );
        }
        p.hits.push(HitRect {
            rect: area,
            action: Action::Setting(key, Some(i as u8)),
        });
        rows.end(p, y, baseline, y + line);
        y += line;
    }
    if key != Key::ImageQuality {
        return y;
    }
    let redrawn = active == REDRAWN;
    let below = y + cfg.kinds.line;
    if redrawn {
        // `.kind`: the network's kinds; "Desligada" is the steps above.
        let (baseline, _) = cfg.kinds.draw_in(
            p,
            Some(rows),
            state,
            &choice_names(Key::ImageNeural, p.lang)[1..],
            view.values.active(Key::ImageNeural).checked_sub(1),
            (word_x, x + width, y),
            &|i| Action::Setting(Key::ImageNeural, Some(i as u8 + 1)),
            measure,
        );
        rows.end(p, y, baseline, below);
    }
    y = below;
    let Some(folder) = view.folder_content else {
        return y;
    };
    let below = y + cfg.kinds.line;
    if redrawn {
        let area = p.rect(word_x, y, x + width, below);
        let s = cfg.s();
        let (label, mark, alpha) = match folder {
            FolderContentUi::CanRemember => (
                Msg::RememberFolder.text(p.lang).to_owned(),
                0.0,
                if rows.hovered(state, area) {
                    DIM
                } else {
                    FAINT
                },
            ),
            FolderContentUi::Remembered(content) => {
                let kind = match content {
                    crate::neural::Content::Anime => Msg::Anime,
                    crate::neural::Content::Film => Msg::Film,
                    crate::neural::Content::Unknown => Msg::Auto,
                };
                (
                    Msg::RememberedFolder.fill(p.lang, kind.text(p.lang)),
                    18.0 * s,
                    1.0,
                )
            }
        };
        let style = TextStyle {
            color: white(alpha),
            ..cfg.choice
        };
        let baseline = baseline_in(y, cfg.kinds.line, style.size);
        if mark > 0.0 {
            dot(p, word_x + 3.0 * s, baseline - 7.0 * s, 9.0 * s, white(1.0));
        }
        let room = (width - (word_x - x) - mark).max(0.0);
        let shown = fit(&label, &style, room, measure);
        p.text(style, &shown, word_x + mark, baseline, 0.0);
        p.hits.push(HitRect {
            rect: area,
            action: Action::RememberFolderContent,
        });
        rows.end(p, y, baseline, below);
    }
    below
}

/// 1-click folder rule row for `sub-ass-on`/`sub-ass-off`, shown under `ApplyStyled`.
pub(super) fn folder_sub_ass_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let Some(folder) = view.folder_sub_ass else {
        return top;
    };
    let s = cfg.s();
    let row_h = cfg.kinds.line;
    let below = top + row_h;
    rule(p, x, x + width, top);
    let area = p.rect(x, top, x + width, below);
    let (label, mark, alpha) = match folder {
        FolderSubAssUi::CanRemember => (
            Msg::RememberFolderSub.text(p.lang).to_owned(),
            0.0,
            if rows.hovered(state, area) {
                DIM
            } else {
                FAINT
            },
        ),
        FolderSubAssUi::Remembered(on) => {
            let state_word = if on { Msg::OnMasc } else { Msg::OffMasc };
            (
                Msg::RememberedFolderSub.fill(p.lang, state_word.text(p.lang)),
                18.0 * s,
                1.0,
            )
        }
    };
    let style = TextStyle {
        color: white(alpha),
        ..cfg.choice
    };
    let baseline = baseline_in(top, row_h, style.size);
    if mark > 0.0 {
        dot(p, x + 3.0 * s, baseline - 7.0 * s, 9.0 * s, white(1.0));
    }
    let room = (width - mark).max(0.0);
    let shown = fit(&label, &style, room, measure);
    p.text(style, &shown, x + mark, baseline, 0.0);
    p.hits.push(HitRect {
        rect: area,
        action: Action::RememberFolderSubAss,
    });
    rows.end(p, top, baseline, below);
    below
}

/// Numeric stepper row (`−  100%  +`): click value to reset to default.
#[allow(clippy::too_many_arguments)]
fn stepper_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (key, name): (Key, &str),
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let right = x + width;
    let bottom = top + cfg.row;
    rule(p, x, right, top);
    let (name_base, base) = cfg.baselines(top);
    let shown_name = fit(name, &cfg.name, cfg.opts, measure);
    p.text(cfg.name, &shown_name, x, name_base, 0.0);
    let value_text = match key {
        Key::SubScale => format!("{}%", view.values.sub_scale),
        Key::SubOffset => {
            let v = view.values.sub_offset;
            if v > 0 {
                format!("+{v}%")
            } else if v < 0 {
                format!("\u{2212}{}%", v.unsigned_abs())
            } else {
                "0%".into()
            }
        }
        _ => String::new(),
    };
    let s = cfg.s();
    let min_hit = FLOOR_TARGET * p.density();
    let minus_w = measure(&cfg.choice, "\u{2212}", 0.0);
    let val_w = measure(&cfg.choice, &value_text, 0.0).max(measure(&cfg.choice, "100%", 0.0));
    let plus_w = measure(&cfg.choice, "+", 0.0);
    let minus_slot = (minus_w + 16.0 * s).max(min_hit);
    let val_slot = (val_w + 24.0 * s).max(min_hit);
    let plus_slot = (plus_w + 16.0 * s).max(min_hit);
    let gap = 8.0 * s;
    let mut cx = x + cfg.opts;
    let minus_rect = p.rect(cx, top, cx + minus_slot, bottom);
    let minus_style = TextStyle {
        color: white(if rows.hovered(state, minus_rect) {
            1.0
        } else {
            SOFT
        }),
        ..cfg.choice
    };
    p.text(
        minus_style,
        "\u{2212}",
        cx + (minus_slot - minus_w) / 2.0,
        base,
        0.0,
    );
    p.hits.push(HitRect {
        rect: minus_rect,
        action: Action::Step(key, -1),
    });
    cx += minus_slot + gap;

    let val_rect = p.rect(cx, top, cx + val_slot, bottom);
    let val_style = TextStyle {
        color: white(1.0),
        ..cfg.choice
    };
    let actual_w = measure(&val_style, &value_text, 0.0);
    p.text(
        val_style,
        &value_text,
        cx + (val_slot - actual_w) / 2.0,
        base,
        0.0,
    );
    p.hits.push(HitRect {
        rect: val_rect,
        action: Action::Step(key, 0),
    });
    cx += val_slot + gap;

    let plus_rect = p.rect(cx, top, cx + plus_slot, bottom);
    let plus_style = TextStyle {
        color: white(if rows.hovered(state, plus_rect) {
            1.0
        } else {
            SOFT
        }),
        ..cfg.choice
    };
    p.text(plus_style, "+", cx + (plus_slot - plus_w) / 2.0, base, 0.0);
    p.hits.push(HitRect {
        rect: plus_rect,
        action: Action::Step(key, 1),
    });
    rows.end(p, top, base.max(name_base), bottom);
    bottom
}

/// Installed release version + check/update row under Reprodução.
fn update_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    data: &UiData,
    cfg: &Cfg,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let lang = p.lang;
    let name = match data.version.as_deref() {
        Some(v) => format!("{} {v}", Msg::VersionLabel.text(lang)),
        None => Msg::VersionLabel.text(lang).to_owned(),
    };
    let (label, dot, alpha, act) = if crate::update::managed_package().is_some() {
        (
            Msg::UpdateManaged.text(lang).to_owned(),
            None,
            Some(FAINT),
            None,
        )
    } else {
        match &data.update {
            UpdateUi::Available(v) => (
                Msg::UpdateAvailable.fill(lang, v),
                Some(0),
                Some(1.0),
                Some(Action::UpdateApply),
            ),
            UpdateUi::Downloading(v, Some(pct)) => (
                Msg::UpdateDownloading.fill(lang, format!("{v} · {pct}%")),
                None,
                Some(DIM),
                None,
            ),
            UpdateUi::Downloading(v, None) => (
                Msg::UpdateDownloadingPlain.fill(lang, v),
                None,
                Some(DIM),
                None,
            ),
            UpdateUi::Installing(_) => (
                Msg::UpdateInstalling.text(lang).to_owned(),
                None,
                Some(DIM),
                None,
            ),
            UpdateUi::Failed(kind) => (
                format!(
                    "{} · {}",
                    super::text::update_error_msg(*kind).text(lang),
                    Msg::UpdateRetry.text(lang)
                ),
                None,
                Some(1.0),
                Some(Action::UpdateApply),
            ),
            UpdateUi::Checking => (
                Msg::UpdateChecking.text(lang).to_owned(),
                None,
                Some(DIM),
                None,
            ),
            UpdateUi::UpToDate => (
                Msg::UpdateUpToDate.text(lang).to_owned(),
                None,
                None,
                Some(Action::UpdateCheck),
            ),
            UpdateUi::None => (
                Msg::UpdateCheck.text(lang).to_owned(),
                None,
                None,
                Some(Action::UpdateCheck),
            ),
        }
    };
    let room = (width - cfg.lead).max(0.0);
    let shown = fit(&label, &cfg.choice, room, measure);
    let offer = Offer {
        choices: vec![(shown, 0.0, alpha)],
        ranks: Vec::new(),
        dot,
        gap: None,
    };
    op_offer(
        p,
        rows,
        state,
        cfg,
        (&name, act),
        &offer,
        &|_| act.unwrap_or(Action::Inside),
        (x, width, top),
        measure,
    )
}

/// One `.op` row of setting `key` whose top (its rule) is at `top`: see [`op_offer`].
#[allow(clippy::too_many_arguments)]
pub(super) fn op(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (key, name): (Key, &str),
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let start = p.items.len();
    // The package manager updates this build: the row shows it and takes no click.
    let locked_update = key == Key::AutoUpdate && crate::update::managed_package().is_some();
    // The choices: their words, each with the room before it (its rank) and its color.
    let languages: Option<&[LanguageChoice]> = match key {
        Key::AudioLang => Some(&view.audio),
        Key::SubLang => Some(&view.subtitle),
        _ => None,
    };
    let offer = match languages {
        Some(languages) => {
            let mut rank = 0;
            let mut ranks = Vec::new();
            let choices = languages
                .iter()
                .map(|l| {
                    let mark = if l.ranked {
                        rank += 1;
                        let text = rank.to_string();
                        let mark = measure(&cfg.rank, &text, 0.0) + 5.0 * cfg.s();
                        ranks.push(Some(text));
                        mark
                    } else {
                        ranks.push(None);
                        0.0
                    };
                    (l.name.clone(), mark, l.ranked.then_some(1.0))
                })
                .collect();
            Offer {
                choices,
                ranks,
                dot: None,
                gap: Some(32.0 * cfg.s()),
            }
        }
        None => {
            // The language row shows the language the interface speaks, whatever set it.
            let active = if key == Key::UiLang {
                p.lang as usize
            } else if locked_update {
                1
            } else {
                view.values.active(key)
            };
            Offer::dotted(cfg, &choice_names(key, p.lang), Some(active))
        }
    };
    let name_action = (languages.is_none() && !locked_update).then_some(Action::Setting(key, None));
    let bottom = op_offer(
        p,
        rows,
        state,
        cfg,
        (name, name_action),
        &offer,
        &|i| {
            if locked_update {
                Action::Inside
            } else {
                Action::Setting(key, Some(i as u8))
            }
        },
        (x, width, top),
        measure,
    );
    if matches!(key, Key::ImageEdgeUpscale | Key::HdrOutput) && !view.values.image_quality {
        // The contour upscale and HDR output belong to the image graph, which "Original" turns off.
        for item in &mut p.items[start..] {
            *item = moved(item.clone(), 0, 0.45);
        }
    }
    if locked_update {
        for item in &mut p.items[start..] {
            *item = moved(item.clone(), 0, 0.45);
        }
    }
    bottom
}

/// The choices of an `.op` row.
pub(super) struct Offer {
    /// Each choice's word, the room before it (its rank) and its alpha; `None` is faint, and
    /// brighter under the cursor.
    choices: Vec<(String, f32, Option<f32>)>,
    /// The rank before each choice, or none.
    ranks: Vec<Option<String>>,
    /// The choice with a dot before it.
    dot: Option<usize>,
    /// The room between choices that follow each other; `None` sets them on the row's cells.
    gap: Option<f32>,
}

impl Offer {
    /// `words` with a dot before the active one: two on the row's cells, more in a line.
    pub(super) fn dotted(cfg: &Cfg, words: &[&str], active: Option<usize>) -> Self {
        Offer {
            choices: words
                .iter()
                .enumerate()
                .map(|(i, word)| (word.to_string(), 0.0, (Some(i) == active).then_some(1.0)))
                .collect(),
            ranks: Vec::new(),
            dot: active,
            gap: (words.len() > 2 || cfg.cell == 0.0).then_some(cfg.gap),
        }
    }
}

/// An `.op` row whose top (its rule) is at `top`: the name, and the choices from the column's
/// line on. Choices past the right edge go on another line there; a name or a choice too long
/// for the column gets the whole line, the choices under it. A click on a choice gives `action`
/// of its index, one on the name `name_action`. Returns the bottom.
#[allow(clippy::too_many_arguments)]
pub(super) fn op_offer(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (name, name_action): (&str, Option<Action>),
    offer: &Offer,
    action: &dyn Fn(usize) -> Action,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let (right, s) = (x + width, cfg.s());
    rule(p, x, right, top);
    let widths: Vec<f32> = offer
        .choices
        .iter()
        .map(|(choice, mark, _)| mark + measure(&cfg.choice, choice, 0.0))
        .collect();
    let flow = |left: f32| {
        let (mut cx, mut line) = (left, 0usize);
        widths
            .iter()
            .enumerate()
            .map(|(i, w)| {
                if i > 0 && cx + w > right + 0.5 {
                    (cx, line) = (left, line + 1);
                }
                let placed = (cx, line);
                cx += match offer.gap {
                    Some(gap) => w + gap,
                    None => cfg.cell.max(w + 40.0 * s),
                };
                placed
            })
            .collect::<Vec<_>>()
    };
    let named = measure(&cfg.name, name, 0.0);
    let beside = (x + cfg.opts).max(x + named + 27.0 * s);
    let mut placed = flow(beside);
    // The lines the name keeps for itself.
    let mut first = 0;
    let past = placed
        .iter()
        .zip(&widths)
        .any(|(&(cx, _), w)| cx + w > right + 0.5);
    let pushed = beside > x + cfg.opts + 0.5 && placed.last().is_some_and(|&(_, line)| line > 0);
    if past || pushed {
        first = 1;
        placed = flow(x + cfg.lead);
    }
    let lines = placed.last().map_or(1, |&(_, line)| line + 1);
    let bottom = top + (first + lines) as f32 * cfg.row;
    let (name_base, _) = cfg.baselines(top);
    let shown = fit(name, &cfg.name, width, measure);
    p.text(cfg.name, &shown, x, name_base, 0.0);
    if let Some(name_action) = name_action {
        let end = x + named.max(FLOOR_TARGET * p.density());
        p.hits.push(HitRect {
            rect: p.rect(x, top, end, top + cfg.row),
            action: name_action,
        });
    }
    // Half of the least room `flow` leaves between two choices: their areas meet, never overlap.
    let pad = offer.gap.unwrap_or(40.0 * s) / 2.0;
    // Each line scrolls on its own: together they may be taller than a small window.
    let (mut open, mut last) = (top, name_base);
    for (i, ((choice, mark, alpha), (&(cx, line), w))) in offer
        .choices
        .iter()
        .zip(placed.iter().zip(&widths))
        .enumerate()
    {
        let band = top + (first + line) as f32 * cfg.row;
        let (_, base) = cfg.baselines(band);
        if band > open {
            rows.end(p, open, last, band);
            (open, last) = (band, base);
        }
        let rect = p.rect(cx - pad, band, cx + w + pad, band + cfg.row);
        let alpha = alpha.unwrap_or(if rows.hovered(state, rect) {
            DIM
        } else {
            FAINT
        });
        if offer.dot == Some(i) {
            dot(p, cx - cfg.lead, base - 7.0 * s, 9.0 * s, white(alpha));
        }
        if let Some(Some(rank)) = offer.ranks.get(i) {
            p.text(cfg.rank, rank, cx, base - 8.0 * s, 0.0);
        }
        let style = TextStyle {
            color: white(alpha),
            ..cfg.choice
        };
        p.text(style, choice, cx + mark, base, 0.0);
        p.hits.push(HitRect {
            rect,
            action: action(i),
        });
        last = last.max(base);
    }
    rows.end(p, open, last, bottom);
    bottom
}

// ------------------------------------------------------------------------------ tracks

/// The audio and the subtitles on the settings' grid: each track's name large, a dot before the
/// active one and what tells it apart under it, and the night mode in a row under the audio.
/// When a list is taller than the room the names stand one to a line and scroll, the heading
/// counting them. A one-column panel opens one list at a time, under its tabs.
pub(super) fn tracks(
    p: &mut Page,
    state: &UiState,
    columns: &[(&str, &[TrackItem], bool)],
    night: bool,
    measure: &mut Measure,
) {
    let one = one_column(p);
    let mut cfg = Cfg::new(p, one);
    let (w, u, edge) = (p.width, p.v(1.0), p.v(EDGE));
    let (start, bottom) = (p.panel_top(), panel_bottom(p, state));
    let first = (291.0 * u).max(start + cfg.head.size + cfg.rise());
    let large = p
        .style_min(84.0, FLOOR_PRIMARY, 350.0, white(FAINT))
        .opsz(72.0);
    let note = p.style(32.0, 400.0, white(FAINT));
    // A large name's scale and its detail's.
    let (n, d) = (large.size / 84.0, note.size / 32.0);
    let lead = cfg.text();
    // The lists on show, each with its left edge, its width and that of the row under it.
    let (shown, top, cell): (Vec<_>, f32, f32) = if one {
        let titles: Vec<&str> = columns.iter().map(|&(title, ..)| title).collect();
        let open = usize::from(state.section).min(columns.len() - 1);
        let top = tabs(p, state, &cfg, &titles, open, start, measure);
        let width = w - 2.0 * edge;
        cfg.opts = width / 2.0;
        (vec![(columns[open], (edge, width, width))], top, 159.0)
    } else {
        cfg.opts = 340.0 * u;
        let places = if p.class == Class::Wide {
            let second = 1536.0 * u + (w - 2560.0 * u).max(0.0);
            let width = w - edge - second;
            [(edge, width, 600.0 * u), (second, width, width)]
        } else {
            let gap = p.f(100.0, 32.0);
            let width = (w - 2.0 * edge - gap) / 2.0;
            [(edge, width, width), (edge + width + gap, width, width)]
        };
        let shown = columns.iter().copied().zip(places).collect();
        (shown, first - 7.0 * n, 130.0)
    };
    // The night row's two choices, on the column's line unless the words need the room.
    let words = [Msg::OnMasc, Msg::OffMasc].map(|m| m.text(p.lang));
    let s = cfg.s();
    cfg.cell = (cell * s).max(measure(&cfg.choice, words[0], 0.0) + 40.0 * s);
    let pair = cfg.cell + measure(&cfg.choice, words[1], 0.0);
    let night_name = Msg::NightMode.text(p.lang);
    let night_room = measure(&cfg.name, night_name, 0.0) + 27.0 * s + pair;

    // The room a list keeps for the "2" of its second subtitle.
    let count = |items: &[TrackItem]| {
        let picks = items.iter().filter(|t| t.id.is_some() || t.external);
        picks.count()
    };
    let seconds = |items: &[TrackItem], audio: bool| !audio && count(items) >= 2;
    let mark = 34.0 * n;
    let mark_room = super::layout::secondary_pill_metrics(p.density(), mark).3 + 16.0 * u;
    // Each entry's detail, on at most two lines, and its height.
    let mut lists = Vec::new();
    let mut long = false;
    for &((_, items, audio), (_, width, _)) in &shown {
        let room = width
            - lead
            - if seconds(items, audio) {
                mark_room
            } else {
                0.0
            };
        let entries: Vec<(Vec<String>, f32)> = items
            .iter()
            .map(|item| {
                let lines = item.detail.as_deref().map_or(Vec::new(), |detail| {
                    super::layout::wrap_lines(detail, &note, room, 2, measure)
                });
                let more = lines.len().saturating_sub(1) as f32;
                let height = 130.0 * n + if lines.is_empty() { 0.0 } else { 34.0 * d };
                (lines, height + 41.6 * d * more)
            })
            .collect();
        let height: f32 = entries.iter().map(|(_, height)| height).sum();
        let under = if audio { 69.4 * n + cfg.row } else { 0.0 };
        // A passing notice does not turn the names into the compact list.
        long |= !one && top + height + under > room_bottom(p) + 0.5;
        lists.push(entries);
    }
    let name = if long {
        p.style_min(52.0, FLOOR_PRIMARY, 350.0, white(FAINT))
            .opsz(52.0)
    } else {
        large
    };
    let k = name.size / 84.0;

    for (((title, items, audio), (x, width, under)), mut entries) in shown.into_iter().zip(lists) {
        let right = x + width;
        if long {
            let line = (76.0 * u).max(FLOOR_TARGET * p.density());
            entries.iter_mut().for_each(|(_, height)| *height = line);
        }
        let night_top = top + entries.iter().map(|(_, height)| height).sum::<f32>() + 69.4 * k;
        cfg.opts = cfg.opts.min((width - pair).max(0.0));
        let under = under.max(cfg.opts + pair).min(width);
        let end = if !audio {
            night_top - 69.4 * k
        } else if night_room > under {
            // A name too long for the choices beside it takes a line of its own.
            night_top + 2.0 * cfg.row
        } else {
            night_top + cfg.row
        };
        let scroll = state.scroll.clamp(0.0, Rows::reach(p, end, bottom)).round();
        if !one {
            let baseline = first - cfg.rise();
            p.text(cfg.head, title, x, baseline, 0.0);
            if end > room_bottom(p) + 0.5 {
                // Tracks, not "Sem legenda".
                let after = x + measure(&cfg.head, title, 0.0);
                let plain = p.style_min(36.0, FLOOR_PRIMARY, 400.0, white(DIM));
                p.text(plain, &format!(" · {}", count(items)), after, baseline, 0.0);
            }
        }
        let window = (top, bottom.min(end));
        let mut rows = Rows::new_scrolled(p, window.0, window.1, scroll);
        let mut y = top;
        for (item, (lines, height)) in items.iter().zip(&entries) {
            let base = if long {
                y + height / 2.0 + 0.306 * name.size
            } else {
                y + 88.0 * n
            };
            let second = seconds(items, audio)
                && !item.active
                && super::layout::pick_secondary(item).is_some();
            let limit = right - if second { mark_room } else { 0.0 };
            let area = HitRect {
                rect: p.rect(x, y, limit, y + height),
                action: super::layout::pick(item, audio).unwrap_or(Action::Inside),
            };
            // The two subtitles on screen are marked, the second one also by its "2".
            let on = item.active || item.secondary;
            let (alpha, quiet) = if on {
                (1.0, DIM)
            } else if rows.hovered(state, area.rect) {
                (DIM, SOFT)
            } else {
                (FAINT, FAINT)
            };
            let middle = base - 23.0 * k;
            if on {
                dot(p, x + cfg.rail, middle, 18.0 * k, white(1.0));
            }
            let words = fit(&item.name, &name, limit - x - lead, measure);
            let style = TextStyle {
                color: white(alpha),
                ..name
            };
            p.text(style, &words, x + lead, base, 0.0);
            let mut last = base;
            if long {
                // Beside the name, when there is room to read it.
                let aside = p.style(30.0, 400.0, white(quiet));
                let after = x + lead + measure(&name, &words, 0.0) + 18.0 * u;
                if let Some(detail) = item.detail.as_deref()
                    && limit - after > 60.0 * u
                {
                    let detail = fit(detail, &aside, limit - after, measure);
                    p.text(aside, &detail, after, base, 0.0);
                }
            } else {
                let style = TextStyle {
                    color: white(quiet),
                    ..note
                };
                for (i, line) in lines.iter().enumerate() {
                    last = base + 16.0 * n + (34.0 + 41.6 * i as f32) * d;
                    p.text(style, line, x + lead, last, 0.0);
                }
            }
            p.hits.push(area);
            if second
                && let Some((hit, _)) = super::layout::draw_secondary_pill(
                    p,
                    item,
                    (right, middle, if long { 28.0 * u } else { mark }, scroll),
                    state.hover,
                    Some(window),
                    measure,
                )
            {
                p.hits.push(hit);
            }
            rows.end(p, y, last, y + height);
            y += height;
        }
        if audio {
            let on = usize::from(!night);
            let toggle = Action::ToggleNightMode;
            op_offer(
                p,
                &mut rows,
                state,
                &cfg,
                (night_name, Some(toggle)),
                &Offer::dotted(&cfg, &words, Some(on)),
                &|i| if i == on { Action::Inside } else { toggle },
                (x, under, night_top),
                measure,
            );
        }
        // The scroll's mark stands past the "2"s.
        rows.show(p, scroll, x, right + 16.0 * u);
    }
}

// ------------------------------------------------------------------------------ help modal

/// The `?` / `F1` panel: the player's keys ([`super::shortcuts::SHORTCUTS`]), group by group on
/// the settings' columns.
pub(super) fn help(p: &mut Page, state: &UiState, measure: &mut Measure) {
    use super::shortcuts::{Group, SHORTCUTS};
    let one = one_column(p);
    let cfg = Cfg::new(p, one);
    let (w, u, edge, lang) = (p.width, p.v(1.0), p.v(EDGE), p.lang);
    let key = p.style_min(25.0, FLOOR_TEXT, 500.0, white(1.0));
    let label = p.style_min(28.0, FLOOR_TEXT, 400.0, white(0.92));
    let (h, k) = (cfg.head.size / 36.0, key.size / 25.0);
    let (cap, pad, between) = (37.0 * k, 13.0 * k, 8.0 * k);
    let pitch = p.v(55.0).max(cap + 6.0 * k);
    let of = |group: Group| SHORTCUTS.iter().filter(move |s| s.group == group);
    // Where a column's descriptions start, past its widest keys, and where the longest one ends.
    let extent = |groups: &[Group], measure: &mut Measure| {
        let column = || groups.iter().flat_map(|&group| of(group));
        let keys = column()
            .map(|s| {
                let words = s.keys.iter().map(|c| measure(&key, c.text(lang), 0.0));
                words.map(|word| word + 2.0 * pad + between).sum::<f32>() - between
            })
            .fold(0.0, f32::max);
        let words = column()
            .map(|s| measure(&label, s.label.text(lang), 0.0))
            .fold(0.0, f32::max);
        let start = keys + 24.0 * k;
        (start, start + words)
    };
    // Equal columns between the margins, where the rows of each fit it.
    let gap = p.f(100.0, 32.0);
    let equal = |columns: &[&'static [Group]], measure: &mut Measure| {
        let n = columns.len() as f32;
        let width = (w - 2.0 * edge - gap * (n - 1.0)) / n;
        let fits = columns.iter().all(|c| extent(c, measure).1 <= width);
        let at = |i: usize| edge + i as f32 * (width + gap);
        let placed = columns.iter().enumerate();
        fits.then(|| placed.map(|(i, &c)| (at(i), width, c)).collect::<Vec<_>>())
    };
    let columns: Vec<(f32, f32, &[Group])> = if p.class == Class::Wide && !p.compact {
        let extra = (w - 2560.0 * u).max(0.0);
        let at = [
            (edge, 652.0 * u),
            (796.0 * u + extra / 2.0, 692.0 * u),
            (1536.0 * u + extra, 928.0 * u),
        ];
        at.into_iter()
            .zip(Group::THREE)
            .map(|((x, width), groups)| (x, width, groups))
            .collect()
    } else {
        equal(&Group::THREE, measure)
            .or_else(|| equal(&Group::TWO, measure))
            .unwrap_or_else(|| vec![(edge, w - 2.0 * edge, Group::ONE[0])])
    };
    let first = if one {
        // On the line where the other panels' section names stand.
        baseline_in(p.panel_top(), names_line(p), cfg.head.size)
    } else {
        (258.0 * u).max(p.panel_top() + cfg.head.size)
    };
    let bottom = panel_bottom(p, state);
    let mut rows = Rows::new_scrolled(p, first - cfg.head.size, bottom, state.scroll);
    let right = columns.last().map_or(w, |&(x, width, _)| x + width);
    for (x, width, groups) in columns {
        let (start, _) = extent(groups, measure);
        let mut base = first;
        for &group in groups {
            p.text(cfg.head, group.label(lang), x, base, 0.0);
            rows.end(p, base - cfg.head.size, base, base);
            let mut y = base + 23.5 * h;
            for s in of(group) {
                let mid = y + pitch / 2.0;
                let mut left = x;
                for word in s.keys.iter().map(|c| c.text(lang)) {
                    let right = left + measure(&key, word, 0.0) + 2.0 * pad;
                    let rect = p.rect(left, mid - cap / 2.0, right, mid + cap / 2.0);
                    p.shape(Shape::solid(rect, 8.0 * k, rgba(24, 26, 34, 0.88)));
                    p.shape(Shape::ring(rect, 8.0 * k, p.density(), white(0.2)));
                    p.text(key, word, left + pad, mid + 0.34 * key.size, 0.0);
                    left = right + between;
                }
                let line = mid + 0.34 * label.size;
                let text = fit(s.label.text(lang), &label, width - start, measure);
                p.text(label, &text, x + start, line, 0.0);
                rows.end(p, y, line, y + pitch);
                y += pitch;
            }
            base = y + 80.5 * h;
        }
    }
    rows.show(p, state.scroll, edge, right);
}
