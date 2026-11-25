//! The panels in the shapes of the responsive mockups (`config-v2/responsivo`): the settings of
//! variant C in three, two or one column, the tracks and the information in one column on a
//! Tall or compact window, and the scrolling all of them share.
//!
//! A one-column panel shows one section at a time under a line of section names. A panel
//! taller than its room, between the header and the bar, scrolls: the rows past the window are
//! left out whole and the rows near a cut edge fade, row by row.

use super::data::{InfoRow, LanguageChoice, LooksPage, Notice, SettingsView, TrackItem, UiState};
use super::draw::{Shape, TextStyle, rgba, white};
use super::layout::{
    Action, Class, DIM, DrawItem, EDGE, FAINT, FLOOR_PRIMARY, FLOOR_TARGET, HitRect, Measure, Page,
    SOFT, baseline_in, choice_names, fit, wrap_parts,
};
use super::text::Msg;
use crate::settings::Key;

/// Rows of a panel seen through a window of the screen, `top` to `bottom`. Each row is drawn
/// where it falls unscrolled and ended with [`Rows::end`]; [`Rows::show`] then moves them by the
/// scroll, leaves out whole each row whose top or baseline falls outside the window, and fades
/// the rows near a cut edge.
pub(super) struct Rows {
    top: f32,
    bottom: f32,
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
        Rows {
            top,
            bottom,
            items: p.items.len(),
            hits: p.hits.len(),
            rows: Vec::new(),
        }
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

    /// Scrolls the rows by `scroll`, kept in range, between `left` and `right`. The window
    /// takes the clicks between the rows: [`Action::Scroll`] when the rows pass it, else
    /// [`Action::Inside`].
    pub(super) fn show(self, p: &mut Page, scroll: f32, left: f32, right: f32) {
        let end = self.rows.iter().map(|r| r.bottom).fold(self.top, f32::max);
        let room = self.bottom - self.top;
        let fade = p.f(48.0, 28.0);
        // The last row can always leave the fade.
        let max = if end - self.top > room + 0.5 {
            (end - self.top - room + fade).ceil()
        } else {
            0.0
        };
        let scroll = scroll.clamp(0.0, max).round();
        let window = p.rect(left, self.top, right, self.bottom);
        let action = if max > 0.0 {
            Action::Scroll(max.min(f32::from(u16::MAX)) as u16)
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
                    alpha = alpha.min((baseline - self.top) / fade);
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
        } => {
            style.color = faded(style.color, alpha);
            DrawItem::Text {
                style,
                text,
                x,
                baseline: baseline + dy,
                tracking,
            }
        }
        DrawItem::Icon {
            path,
            x,
            y,
            size,
            stroke,
            color,
        } => DrawItem::Icon {
            path,
            x,
            y: y + dy,
            size,
            stroke,
            color: faded(color, alpha),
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
pub(super) struct Names {
    pub(super) style: TextStyle,
    pub(super) gap: f32,
    pub(super) row_gap: f32,
    /// The height of a line.
    pub(super) line: f32,
    /// The dot's side; the word follows it by a dot and 2 px.
    pub(super) dot: f32,
    /// The dot's bottom over the baseline.
    pub(super) lift: f32,
}

impl Names {
    /// Each name's left edge and line, from `left`, a new line when the next passes `right`.
    pub(super) fn flow(
        &self,
        p: &Page,
        names: &[&str],
        active: Option<usize>,
        (left, right): (f32, f32),
        measure: &mut Measure,
    ) -> Vec<(f32, f32, usize)> {
        let mark = 2.0 * self.dot + 2.0 * p.density();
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

    fn height(&self, lines: usize) -> f32 {
        lines as f32 * self.line + lines.saturating_sub(1) as f32 * self.row_gap
    }

    /// Draws the line from `top`; a click on a name gives `action` of its index. Returns the
    /// baseline of the last line and the bottom of the lines.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        p: &mut Page,
        state: &UiState,
        names: &[&str],
        active: Option<usize>,
        (left, right, top): (f32, f32, f32),
        action: &dyn Fn(usize) -> Action,
        measure: &mut Measure,
    ) -> (f32, f32) {
        let placed = self.flow(p, names, active, (left, right), measure);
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
            let mut text_x = x;
            let alpha = if Some(i) == active {
                let bottom = baseline - self.lift;
                dot(
                    p,
                    x + self.dot / 2.0,
                    bottom - self.dot / 2.0,
                    self.dot,
                    white(1.0),
                );
                text_x += 2.0 * self.dot + 2.0 * p.density();
                1.0
            } else if hovered(state, rect) {
                SOFT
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
}

/// Where a one-column panel goes: the window's edges and whether it is one.
fn one_column(p: &Page) -> bool {
    p.class == Class::Tall || p.compact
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
}

/// Variant C's sections in their order: modes first.
const SECTIONS: [(Msg, &[Block]); 5] = [
    (
        Msg::Picture,
        &[
            Block::Ladder(Key::ImageQuality),
            Block::Op(Key::ImageEdgeUpscale, Msg::EdgeUpscaling),
            Block::Op(Key::Hwdec, Msg::HardwareDecoding),
        ],
    ),
    (
        Msg::Motion,
        &[
            Block::Ladder(Key::Interp),
            Block::Op(Key::Pacing, Msg::Pacing),
            Block::Op(Key::CadenceDedup, Msg::DropRepeated),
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
            Block::Op(Key::Resume, Msg::Resume),
        ],
    ),
];

/// The subtitle section.
const SUBTITLES: usize = 3;
/// "Completa", the last step of motion: struck through while the engine refuses it.
const FULL_MOTION: usize = 3;
/// "Redesenhada", the last step of the image: the network, whose kinds show under it.
const REDRAWN: usize = 4;

/// The sizes of the panel's text, as variant C's responsive CSS sets them.
pub(super) struct Cfg {
    pub(super) head: TextStyle,
    pub(super) name: TextStyle,
    pub(super) choice: TextStyle,
    pub(super) rank: TextStyle,
    pub(super) word: TextStyle,
    pub(super) pad: f32,
    pub(super) row_gap: f32,
    pub(super) kinds: Names,
}

impl Cfg {
    fn new(p: &Page) -> Self {
        let kind = p.style_min(32.0, FLOOR_PRIMARY, 400.0, white(FAINT));
        Cfg {
            head: p.style_min(36.0, FLOOR_PRIMARY, 400.0, white(DIM)).italic(),
            name: p.style_min(31.0, FLOOR_PRIMARY, 400.0, white(DIM)),
            choice: p.style_min(27.0, FLOOR_PRIMARY, 400.0, white(FAINT)),
            rank: p.style(18.0, 400.0, white(SOFT)),
            word: p
                .style_min(58.0, FLOOR_PRIMARY, 360.0, white(1.0))
                .opsz(72.0),
            pad: p.f(17.0, 6.0),
            row_gap: p.f(8.0, 4.0),
            kinds: Names {
                gap: 34.0 * kind.size / 32.0,
                row_gap: 0.0,
                line: kind.size.max(FLOOR_TARGET * p.density()),
                dot: 11.0 * kind.size / 32.0,
                lift: 0.06 * kind.size,
                style: kind,
            },
        }
    }
}

/// A column's left edge, width and sections.
type Column = (f32, f32, Vec<usize>);

/// The settings of variant C: three columns on a Wide window, two on a Medium one, and on a Tall
/// or compact window the open section alone under the line of section names. A ladder sets a
/// mode in one click on its step; a click on a choice picks it, on the row's name moves to the
/// next; a click on a language puts it first.
pub(super) fn settings(p: &mut Page, state: &UiState, view: &SettingsView, measure: &mut Measure) {
    let cfg = Cfg::new(p);
    let (w, u) = (p.width, p.v(1.0));
    let start = p.header + p.f(40.0, 16.0);
    let mut bottom = p.bar_top() - p.f(24.0, 16.0);
    if let Some((Notice::NotSaved | Notice::NotApplied, _)) = state.notice {
        // The rows stop over that line while it shows; the rest scrolls in.
        let (style, baseline) = super::layout::setting_notice_line(p);
        bottom = bottom.min(baseline - style.size - p.f(24.0, 8.0));
    }
    let one = one_column(p);
    if !one && state.looks != LooksPage::Closed {
        let top = (318.0 * p.v(1.0)).max(start);
        return super::looks::page(p, state, view, &cfg, (top, bottom), measure);
    }
    let (columns, top, heads): (Vec<Column>, f32, bool) = if one {
        let edge = p.v(EDGE);
        let width = if p.class == Class::Tall {
            w - 2.0 * edge
        } else {
            (w - 2.0 * edge).min(640.0 * p.density())
        };
        let open = usize::from(state.section).min(SECTIONS.len() - 1);
        let secs = p.style_min(32.0, FLOOR_PRIMARY, 400.0, white(FAINT));
        let names = Names {
            gap: 40.0 * secs.size / 36.0,
            row_gap: 8.0 * secs.size / 36.0,
            line: (1.2 * secs.size).max(FLOOR_TARGET * p.density()),
            dot: 11.0 * secs.size / 32.0,
            lift: 0.06 * secs.size,
            style: secs,
        };
        let titles = SECTIONS.map(|(name, _)| name.text(p.lang));
        let lines = names
            .flow(p, &titles, Some(open), (edge, edge + width), measure)
            .last()
            .map_or(1, |&(_, _, l)| l + 1);
        let below = start + names.height(lines);
        let area = p.rect(edge, start, edge + width, below);
        p.hits.push(HitRect {
            rect: area,
            action: Action::Inside,
        });
        names.draw(
            p,
            state,
            &titles,
            Some(open),
            (edge, edge + width, start),
            &|i| Action::Section(i as u8),
            measure,
        );
        let top = below + 18.0 * secs.size / 36.0;
        if open == SUBTITLES && state.looks == LooksPage::Fonts {
            return super::looks::font_list(p, state, view, &cfg, (edge, width, top, bottom), measure);
        }
        (vec![(edge, width, vec![open])], top, false)
    } else if p.class == Class::Wide {
        // Centred at its 16:9 width on an ultrawide window.
        let box_w = w.min(2560.0 * u);
        let left = (w - box_w) / 2.0 + 180.0 * u;
        let width = box_w - 360.0 * u;
        let (a, b, gap) = (600.0 * u, 690.0 * u, 100.0 * u);
        let columns = vec![
            (left, a, vec![0]),
            (left + a + gap, b, vec![1]),
            (
                left + a + b + 2.0 * gap,
                width - a - b - 2.0 * gap,
                vec![2, 3, 4],
            ),
        ];
        (columns, (318.0 * u).max(start), true)
    } else {
        let side = p.f(180.0, 24.0);
        let gap = p.f(100.0, 32.0);
        let column = (w - 2.0 * side - gap) / 2.0;
        let columns = vec![
            (side, column, vec![0, 2]),
            (side + column + gap, column, vec![1, 3, 4]),
        ];
        (columns, (318.0 * u).max(start), true)
    };
    let mut rows = Rows::new(p, top, bottom);
    let (mut left, mut right) = (w, 0.0f32);
    for (x, width, sections) in &columns {
        (left, right) = (left.min(*x), right.max(x + width));
        let mut y = top;
        for (n, &section) in sections.iter().enumerate() {
            let (title, blocks) = &SECTIONS[section];
            if heads {
                if n > 0 {
                    y += p.f(58.0, 18.0);
                }
                let line = 1.2 * cfg.head.size;
                let baseline = baseline_in(y, line, cfg.head.size);
                p.text(cfg.head, title.text(p.lang), x + 2.0 * u, baseline, 0.0);
                rows.end(p, y, baseline, y + line);
                y += line + p.f(18.0, 6.0);
            }
            for block in blocks.iter() {
                y = match *block {
                    Block::Ladder(key) => ladder(
                        p,
                        &mut rows,
                        state,
                        view,
                        &cfg,
                        key,
                        (*x, *width, y),
                        measure,
                    ),
                    Block::Looks if heads => super::looks::style_row(
                        p,
                        &mut rows,
                        state,
                        view,
                        &cfg,
                        (*x, *width, y),
                        measure,
                    ),
                    Block::Looks => super::looks::column(
                        p,
                        &mut rows,
                        state,
                        view,
                        &cfg,
                        (*x, *width, y),
                        measure,
                    ),
                    Block::Op(key, name) => {
                        let name = name.text(p.lang);
                        op(
                            p,
                            &mut rows,
                            state,
                            view,
                            &cfg,
                            (key, name),
                            (*x, *width, y),
                            measure,
                        )
                    }
                };
            }
        }
    }
    rows.show(p, state.scroll, left, right);
}

/// `.lad`: the steps of `key` down a track, the steps passed and the active one on a white
/// track, the active one white with a larger dot; "Completa" struck through on a dashed track
/// while the engine refuses it, and the network's kinds under "Redesenhada". Returns the bottom.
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
    let track_x = x + 18.0 * lk;
    let track = (4.0 * lk).max(2.0 * d);
    let (small, large) = ((14.0 * lk).max(8.0 * d), (22.0 * lk).max(12.0 * d));
    let ring = (2.0 * lk).max(1.5 * d);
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
        // The track from the dot above, under it, to this step's center.
        if let Some(from) = above {
            let (l, r) = (track_x - track / 2.0, track_x + track / 2.0);
            if step == Step::Refused {
                let dash = 8.0 * lk;
                let mut at = y - line / 2.0;
                while at < center {
                    let (a, b) = (at.max(from), (at + dash).min(center));
                    if b > a {
                        p.fill(l, a, r, b, white(0.26));
                    }
                    at += 2.0 * dash;
                }
            } else {
                let color = if step == Step::Ahead {
                    white(0.30)
                } else {
                    white(1.0)
                };
                p.fill(l, from, r, center, color);
            }
        }
        match step {
            Step::Active => dot(p, track_x, center, large, white(1.0)),
            Step::Passed => dot(p, track_x, center, small, white(1.0)),
            Step::Ahead => {
                let fill = rgba(10, 10, 14, 0.9);
                dot(p, track_x, center, small, fill);
                dot(p, track_x, center, small, white(0.42));
                dot(p, track_x, center, small - 2.0 * ring, fill);
            }
            Step::Refused => {}
        }
        above = Some(match step {
            Step::Active => center + large / 2.0,
            Step::Refused => center,
            _ => center + small / 2.0,
        });
        let area = p.rect(x, y, x + width, y + line);
        let alpha = match step {
            Step::Active => 1.0,
            _ if hovered(state, area) => DIM,
            Step::Passed => SOFT,
            Step::Ahead => 0.40,
            Step::Refused => 0.26,
        };
        let style = TextStyle {
            color: white(alpha),
            ..cfg.word
        };
        let baseline = baseline_in(y, line, style.size);
        p.text(style, name, word_x, baseline, 0.0);
        if step == Step::Refused {
            // The font's strikeout, a quarter em over the baseline.
            let thick = (3.0 * lk).max(1.5 * d);
            let mid = baseline - 0.25 * style.size;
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
        if key == Key::ImageQuality && i == REDRAWN && step == Step::Active {
            // `.kind`: the network's kinds; "Desligada" is the steps above.
            let kinds = &choice_names(Key::ImageNeural, p.lang)[1..];
            let on = view.values.active(Key::ImageNeural).checked_sub(1);
            let (baseline, bottom) = cfg.kinds.draw(
                p,
                state,
                kinds,
                on,
                (word_x, x + width, y),
                &|i| Action::Setting(Key::ImageNeural, Some(i as u8 + 1)),
                measure,
            );
            let bottom = bottom + p.f(6.0, 2.0);
            rows.end(p, y, baseline, bottom);
            y = bottom;
        }
    }
    y + p.f(30.0, 8.0)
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
    let size = cfg.choice.size;
    // The choices: their words, each with the room before it (a dot or a rank) and its color.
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
                        let mark = measure(&cfg.rank, &text, 0.0) + 6.0 * size / 27.0;
                        ranks.push(Some(text));
                        mark
                    } else {
                        ranks.push(None);
                        0.0
                    };
                    let alpha = if l.ranked { DIM } else { FAINT };
                    (l.name.clone(), mark, Some(alpha))
                })
                .collect();
            Offer { choices, ranks }
        }
        None => {
            // The language row shows the language the interface speaks, whatever set it.
            let active = if key == Key::UiLang {
                p.lang as usize
            } else {
                view.values.active(key)
            };
            Offer::dotted(p, cfg, &choice_names(key, p.lang), Some(active))
        }
    };
    let name_action = languages.is_none().then_some(Action::Setting(key, None));
    let wrap = key == Key::SubStyleAss;
    let bottom = op_offer(
        p,
        rows,
        state,
        cfg,
        (name, name_action, wrap),
        &offer,
        &|i| Action::Setting(key, Some(i as u8)),
        (x, width, top),
        measure,
    );
    if key == Key::ImageEdgeUpscale && !view.values.image_quality {
        // The contour upscale belongs to the image graph, which "Original" turns off.
        for item in &mut p.items[start..] {
            *item = moved(item.clone(), 0, 0.45);
        }
    }
    bottom
}

/// The choices at the right of an `.op` row.
pub(super) struct Offer {
    /// Each choice's word, the room before it (a dot or a rank) and its alpha; `None` is
    /// faint, and soft under the cursor.
    choices: Vec<(String, f32, Option<f32>)>,
    /// The language ranks drawn in the room before each word; empty for a dotted row.
    ranks: Vec<Option<String>>,
}

impl Offer {
    /// `words`, the `active` one white after a dot.
    pub(super) fn dotted(p: &Page, cfg: &Cfg, words: &[&str], active: Option<usize>) -> Self {
        let dot_side = 9.0 * cfg.choice.size / 27.0;
        let choices = words
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let on = Some(i) == active;
                let mark = if on {
                    2.0 * dot_side + 2.0 * p.density()
                } else {
                    0.0
                };
                (c.to_string(), mark, on.then_some(1.0))
            })
            .collect();
        Offer {
            choices,
            ranks: Vec::new(),
        }
    }
}

/// One `.op` row whose top (its rule) is at `top`: the name at the left and the choices at the
/// right on its baseline, or on a line of their own under it when both do not fit; `wrap`
/// (`.op.wk`) breaks the name instead while two lines of it fit. A click on choice `i` gives
/// `action(i)`, on the name `name_action`. Returns the bottom.
#[allow(clippy::too_many_arguments)]
pub(super) fn op_offer(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (name, name_action, wrap): (&str, Option<Action>, bool),
    offer: &Offer,
    action: &dyn Fn(usize) -> Action,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let right = x + width;
    // A CSS pixel.
    let rule = p.density();
    p.fill(x, top, right, top + rule, white(0.16));
    let size = cfg.choice.size;
    let line = 1.15 * cfg.name.size;
    let first = top + rule + cfg.pad;
    let baseline = baseline_in(first, line, cfg.name.size);
    let gap = 26.0 * size / 27.0;
    let widths: Vec<f32> = offer
        .choices
        .iter()
        .map(|(c, mark, _)| mark + measure(&cfg.choice, c, 0.0))
        .collect();
    let total = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let space = 30.0 * size / 27.0;
    let mut names = vec![name.to_owned()];
    let mut together = x + measure(&cfg.name, name, 0.0) + space + total <= right;
    if !together && wrap {
        let lines = wrap_parts(name, " ", &cfg.name, right - total - space - x, measure);
        if lines.len() <= 2 && lines.iter().all(|l| !l.ends_with('…')) {
            (names, together) = (lines, true);
        }
    }
    let mut name_right = x;
    for (n, text) in names.iter().enumerate() {
        p.text(cfg.name, text, x, baseline + n as f32 * line, 0.0);
        name_right = name_right.max(x + measure(&cfg.name, text, 0.0));
    }
    let name_bottom = first + line * names.len() as f32;
    // `.op` wraps: the choices go under the name, still at the right.
    let (line_top, choices_baseline, bottom, split) = if together {
        let bottom = name_bottom + cfg.pad;
        (top, baseline, bottom, bottom)
    } else {
        // Two lines, each a click target tall: the row grows under its choices if need be.
        let target = FLOOR_TARGET * p.density();
        let second = first + line + cfg.row_gap;
        let split = (second - cfg.row_gap / 2.0).max(top + target);
        let bottom = (second + size + cfg.pad).max(split + target);
        (split, baseline_in(second, size, size), bottom, split)
    };
    let dot_side = 9.0 * size / 27.0;
    // shortcut: choices wider than the panel start at its left and run past the right; shrink
    // them if a window that narrow shows up.
    let mut cx = (right - total).max(x);
    for (i, ((choice, mark, alpha), width)) in offer.choices.iter().zip(&widths).enumerate() {
        let rect = p.rect(cx - gap / 2.0, line_top, cx + width + gap / 2.0, bottom);
        let alpha = match alpha {
            Some(a) => *a,
            None if hovered(state, rect) => SOFT,
            None => FAINT,
        };
        if offer.ranks.is_empty() && *mark > 0.0 {
            // `span.on::before`: the dot sits .07 em over the baseline.
            let dot_bottom = choices_baseline - 0.07 * size;
            dot(
                p,
                cx + dot_side / 2.0,
                dot_bottom - dot_side / 2.0,
                dot_side,
                white(1.0),
            );
        }
        if let Some(Some(rank)) = offer.ranks.get(i) {
            p.text(
                cfg.rank,
                rank,
                cx,
                choices_baseline - 8.0 * size / 27.0,
                0.0,
            );
        }
        let style = TextStyle {
            color: white(alpha),
            ..cfg.choice
        };
        p.text(style, choice, cx + mark, choices_baseline, 0.0);
        p.hits.push(HitRect {
            rect,
            action: action(i),
        });
        cx += width + gap;
    }
    if let Some(name_action) = name_action {
        // A short name ("Size", "位置") still makes a whole target.
        let area = p.rect(
            x,
            top,
            name_right.max(x + FLOOR_TARGET * p.density()),
            split.max(name_bottom),
        );
        p.hits.push(HitRect {
            rect: area,
            action: name_action,
        });
    }
    rows.end(p, top, choices_baseline.max(baseline + (names.len() - 1) as f32 * line), bottom);
    bottom
}

// ------------------------------------------------------------------------------ tracks

/// The track sheet on a Tall or compact window: "Áudio" and "Legenda" as tabs, the open one
/// white with a dot, its entries under them, the whole centred between the header and the bar.
pub(super) fn tracks_one(
    p: &mut Page,
    state: &UiState,
    columns: &[(&str, &[TrackItem], bool)],
    measure: &mut Measure,
) {
    let edge = p.v(EDGE);
    let density = p.density();
    let dot_x = p.f(50.0, 14.0);
    let left = edge + dot_x;
    let right = p.width - edge;
    let head = p.style(38.0, 400.0, white(FAINT)).italic();
    let tab_gap = p.v(64.0).max(head.size * 1.6);
    let tab_dot = (head.size * 18.0 / 84.0 * 1.4).max(6.0 * density);
    let tab_dot_x = (head.size * 0.62).max(tab_dot + 6.0 * density);
    let below_tabs = p.f(46.0, 10.0);
    let gap = p.f(44.0, 10.0);
    let detail_gap = p.f(6.0, 1.0);
    let mark = p.f(18.0, 6.0);
    let name_style = p
        .style_min(84.0, FLOOR_PRIMARY, 350.0, white(FAINT))
        .opsz(72.0);
    let detail_style = p.style(34.0, 400.0, white(FAINT));
    let open = usize::from(state.section).min(columns.len() - 1);
    let (_, items, audio) = columns[open];
    let entry = |item: &TrackItem| {
        1.02 * name_style.size
            + if item.detail.is_some() {
                detail_gap + 1.3 * detail_style.size
            } else {
                0.0
            }
    };
    let list: f32 =
        items.iter().map(entry).sum::<f32>() + gap * items.len().saturating_sub(1) as f32;
    let height = head.size + below_tabs + list;
    let (header, bar) = (p.header, p.bar_top());
    let top = (header + (bar - header - height) / 2.0).max(header + p.f(40.0, 16.0));
    // The tabs, on a line box of one em.
    let tabs = p.rect(left - dot_x, top, right, top + head.size + below_tabs);
    p.hits.push(HitRect {
        rect: tabs,
        action: Action::Inside,
    });
    let baseline = baseline_in(top, head.size, head.size);
    let mut x = left;
    for (i, (name, _, _)) in columns.iter().enumerate() {
        let width = measure(&head, name, 0.0);
        let pad = ((FLOOR_TARGET * density - head.size) / 2.0).max(0.0);
        let rect = p.rect(
            x - tab_gap / 2.0,
            top - pad,
            x + width + tab_gap / 2.0,
            top + head.size + pad,
        );
        let alpha = if i == open {
            dot(
                p,
                x - tab_dot_x + tab_dot / 2.0,
                top + head.size * 0.56,
                tab_dot,
                white(1.0),
            );
            1.0
        } else if hovered(state, rect) {
            SOFT
        } else {
            FAINT
        };
        p.text(
            TextStyle {
                color: white(alpha),
                ..head
            },
            name,
            x,
            baseline,
            0.0,
        );
        p.hits.push(HitRect {
            rect,
            action: Action::Section(i as u8),
        });
        x += width + tab_gap;
    }
    let list_top = top + head.size + below_tabs;
    let mut rows = Rows::new(p, list_top, bar - p.f(24.0, 16.0));
    let mut y = list_top;
    for item in items {
        let height = entry(item);
        let action = if audio {
            item.id.map(Action::Audio)
        } else {
            Some(Action::Subtitle(item.id))
        };
        let rect = p.rect(left - dot_x, y - gap / 2.0, right, y + height + gap / 2.0);
        let (name_alpha, detail_alpha) = if item.active {
            (1.0, DIM)
        } else if hovered(state, rect) {
            (DIM, SOFT)
        } else {
            (FAINT, FAINT)
        };
        if item.active {
            let at = y + name_style.size * 0.452 + 0.01 * name_style.size + mark / 2.0;
            dot(p, left - dot_x + mark / 2.0, at, mark, white(1.0));
        }
        let style = TextStyle {
            color: white(name_alpha),
            ..name_style
        };
        let name = fit(&item.name, &style, right - left, measure);
        let mut baseline = baseline_in(y, 1.02 * style.size, style.size);
        p.text(style, &name, left, baseline, 0.0);
        if let Some(detail) = &item.detail {
            let style = TextStyle {
                color: white(detail_alpha),
                ..detail_style
            };
            let detail = fit(detail, &style, right - left, measure);
            let line_top = y + 1.02 * name_style.size + detail_gap;
            baseline = baseline_in(line_top, 1.3 * style.size, style.size);
            p.text(style, &detail, left, baseline, 0.0);
        }
        if let Some(action) = action {
            p.hits.push(HitRect { rect, action });
        }
        rows.end(p, y, baseline, y + height);
        y += height + gap;
    }
    rows.show(p, state.scroll, left - dot_x, right);
}

// ------------------------------------------------------------------------------ information

/// The information on a Tall or compact window: the labels on a line, the open one white with
/// a dot, and its value with its detail under them, centred on the window.
pub(super) fn info_one(p: &mut Page, state: &UiState, rows: &[InfoRow], measure: &mut Measure) {
    let edge = p.v(EDGE);
    let (left, right) = (edge, p.width - edge);
    let label = p.style(34.0, 400.0, white(FAINT)).italic();
    let names = Names {
        gap: label.size * 34.0 / 32.0,
        row_gap: 0.0,
        line: (1.4 * label.size).max(FLOOR_TARGET * p.density()),
        dot: label.size * 11.0 / 32.0,
        lift: 0.06 * label.size,
        style: label,
    };
    let value_style = p.style_min(46.0, FLOOR_PRIMARY, 400.0, white(1.0));
    let detail_style = p.style(34.0, 400.0, white(DIM));
    let line = p.v(56.0).max(value_style.size * 56.0 / 46.0);
    let small_line = 1.4 * detail_style.size;
    let open = usize::from(state.section).min(rows.len() - 1);
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    let lines = names
        .flow(p, &labels, Some(open), (left, right), measure)
        .last()
        .map_or(1, |&(_, _, l)| l + 1);
    let row = &rows[open];
    let detail = row.detail.as_deref().map_or(Vec::new(), |d| {
        wrap_parts(d, " · ", &detail_style, right - left, measure)
    });
    let below = p.f(52.0, 14.0);
    let small = if detail.is_empty() {
        0.0
    } else {
        p.v(4.0) + small_line * detail.len() as f32
    };
    let height = names.height(lines) + below + line + small;
    let top = ((p.height - height) / 2.0).round();
    let area = p.rect(left, top, right, top + height);
    p.hits.push(HitRect {
        rect: area,
        action: Action::Inside,
    });
    let (_, names_bottom) = names.draw(
        p,
        state,
        &labels,
        Some(open),
        (left, right, top),
        &|i| Action::Section(i as u8),
        measure,
    );
    let y = names_bottom + below;
    let value = fit(&row.value, &value_style, right - left, measure);
    p.text(
        value_style,
        &value,
        left,
        baseline_in(y, line, value_style.size),
        0.0,
    );
    for (n, text) in detail.iter().enumerate() {
        let line_top = y + line + p.v(4.0) + small_line * n as f32;
        let baseline = baseline_in(line_top, small_line, detail_style.size);
        p.text(detail_style, text, left, baseline, 0.0);
    }
}
