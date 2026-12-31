//! The settings' page of subtitle looks (`config-v2/responsivo/config`, screens `leg`, `fonte`
//! and `copia`): the named looks, each drawn in itself, with their actions; the fields of the
//! active one; and the list of the system's fonts, which scrolls on its own.
//!
//! On a Wide or Medium window it replaces the settings' columns, open from the subtitle
//! section's "Estilo" row; on a Tall or compact one it is the subtitle section itself.

use super::data::{LooksPage, SettingsView, UiState};
use super::draw::{Shape, TextStyle, rgba, white};
use super::layout::{
    Action, Class, DIM, EDGE, FAINT, FLOOR_PRIMARY, FLOOR_TARGET, HitRect, LookOp, Measure, Page,
    SOFT, choice_names, fit,
};
use super::panels::{Cfg, Names, Offer, Rows, dot, hovered, moved, op, op_offer, rule};
use super::text::{Msg, UiLang, look_name};
use crate::settings::Key;
use crate::sub_style::{Backdrop, Field, Outline, Rgb, SWATCHES, Shadow, SubStyle};

/// What the columns behind the open font list keep of their ink (`.back`).
const BACK: f32 = 0.42;
/// The dot of a look under the mouse: what a click would choose.
const OFFERED: f32 = 0.42;

/// The sizes of the list of looks.
struct Sizes {
    /// A look's name and its line.
    name: f32,
    line: f32,
    /// The scale of the list's geometry.
    k: f32,
    /// The actions under the list.
    acts: Names,
}

impl Sizes {
    fn new(p: &Page, cfg: &Cfg) -> Self {
        let name = p.f(50.0, FLOOR_PRIMARY);
        let k = name / 50.0;
        let act = p.style_min(29.0, FLOOR_PRIMARY, 400.0, white(0.90));
        Sizes {
            name,
            line: (84.0 * k).max(FLOOR_TARGET * p.density()),
            k,
            acts: Names {
                gap: 38.0 * act.size / 29.0,
                row_gap: 0.0,
                line: cfg.row,
                dot: 0.0,
                lift: 0.0,
                hang: None,
                style: act,
            },
        }
    }
}

/// `rgb` at `alpha`.
fn color(rgb: Rgb, alpha: f32) -> u32 {
    rgba(rgb.0, rgb.1, rgb.2, alpha)
}

/// The interface text of `look` at `size`: its family, weight, slant and colour.
fn look_style(look: &SubStyle, size: f32) -> TextStyle {
    let style = TextStyle::new(size, f32::from(look.weight), color(look.color, 1.0))
        .in_family(&look.family);
    if look.italic { style.italic() } else { style }
}

/// `text` drawn in `look` with its left edge at `x`: the box, the shadow, the outline and the
/// text. Returns its width.
fn look_text(
    p: &mut Page,
    look: &SubStyle,
    text: &str,
    size: f32,
    (x, baseline): (f32, f32),
    measure: &mut Measure,
) -> f32 {
    let style = look_style(look, size);
    let advance = measure(&style, text, 0.0);
    let boxed = look.backdrop != Backdrop::None;
    let pad = if boxed { 0.22 * size } else { 0.0 };
    if boxed {
        let shade = if look.backdrop == Backdrop::Full {
            0.78
        } else {
            0.5
        };
        p.fill(
            x,
            baseline - 0.96 * size,
            x + advance + 2.0 * pad,
            baseline + 0.3 * size,
            color(look.outline_color, shade),
        );
    }
    let x = x + pad;
    let (dx, dy, shade) = match look.shadow {
        Shadow::None => (0.0, 0.0, 0.0),
        Shadow::Soft => (0.0, 0.06 * size, 0.4),
        Shadow::Strong => (0.04 * size, 0.07 * size, 0.7),
    };
    if shade > 0.0 {
        let shadow = TextStyle {
            color: rgba(0, 0, 0, shade),
            ..style
        };
        p.text(shadow, text, x + dx, baseline + dy, 0.0);
    }
    // A ring of eight copies in the outline colour, as the mockup's text-shadow draws it.
    let ring = match look.outline {
        _ if boxed => 0.0,
        Outline::None => 0.0,
        Outline::Thin => (0.04 * size).max(p.density()),
        Outline::Thick => (0.07 * size).max(1.5 * p.density()),
    };
    if ring > 0.0 {
        let edge = TextStyle {
            color: color(look.outline_color, 1.0),
            ..style
        };
        for (ox, oy) in [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
            (0.7, 0.7),
            (-0.7, 0.7),
            (0.7, -0.7),
            (-0.7, -0.7),
        ] {
            p.text(edge, text, x + ox * ring, baseline + oy * ring, 0.0);
        }
    }
    p.text(style, text, x, baseline, 0.0);
    advance + 2.0 * pad
}

/// The width [`look_text`] gives `text`.
fn look_width(look: &SubStyle, text: &str, size: f32, measure: &mut Measure) -> f32 {
    let pad = if look.backdrop == Backdrop::None {
        0.0
    } else {
        0.44 * size
    };
    measure(&look_style(look, size), text, 0.0) + pad
}

/// Every item drawn since `from` times `alpha`.
fn dim(p: &mut Page, from: usize, alpha: f32) {
    for item in &mut p.items[from..] {
        *item = moved(item.clone(), 0, alpha);
    }
}

/// A column's heading over its first row at `first`; a click on it gives `action`.
fn head(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (title, action): (Msg, Option<Action>),
    (x, first): (f32, f32),
    measure: &mut Measure,
) {
    let baseline = first - cfg.rise();
    let label = if action == Some(Action::LooksBack) {
        format!("‹ {}", title.text(p.lang))
    } else {
        title.text(p.lang).to_owned()
    };
    let mut style = cfg.head;
    if let Some(action) = action {
        let target = FLOOR_TARGET * p.density();
        let width = measure(&style, &label, 0.0).max(target);
        let top = first - (cfg.rise() + 0.9 * style.size).max(target);
        let rect = p.rect(x, top, x + width, first);
        if rows.hovered(state, rect) {
            style.color = white(1.0);
        }
        p.hits.push(HitRect { rect, action });
    }
    p.text(style, &label, x, baseline, 0.0);
    rows.end(p, baseline - style.size, baseline, baseline);
}

/// The name being typed, as it shows in `room`: whole, or its end after "…" so the caret
/// stays in sight. Returns the shown text and the part of it typed so far (the rest is still
/// being composed).
fn typed_tail(
    edit: &super::data::NameEdit,
    style: &TextStyle,
    room: f32,
    measure: &mut Measure,
) -> (String, String) {
    let whole: Vec<char> = edit.text.chars().chain(edit.preedit.chars()).collect();
    let typed = edit.text.chars().count();
    let mut from = 0;
    let shown = |from: usize| {
        let lead = if from > 0 { "…" } else { "" };
        lead.to_owned() + &whole[from..].iter().collect::<String>()
    };
    while from < whole.len() && measure(style, &shown(from), 0.0) > room {
        from += 1;
    }
    let text = shown(from);
    let lead = if from > 0 { "…" } else { "" };
    let done = lead.to_owned() + &whole[from.min(typed)..typed].iter().collect::<String>();
    (text, done)
}

/// Look `i`'s name as its row shows it in `room`: cut with "…", or the tail of the name
/// being typed for the active one.
fn shown_name(
    view: &SettingsView,
    state: &UiState,
    i: usize,
    (size, room): (f32, f32),
    lang: super::text::UiLang,
    measure: &mut Measure,
) -> (String, Option<String>) {
    let look = &view.looks[i];
    let style = look_style(look, size);
    let room = room - (look_width(look, "", size, measure));
    match &state.name_edit {
        Some(edit) if Some(i) == view.look().map(|(a, _)| a) => {
            // The caret after the text keeps a little room of its own.
            let (text, done) = typed_tail(edit, &style, room - 0.12 * size, measure);
            (text, Some(done))
        }
        _ => (
            fit(look_name(&look.name, lang), &style, room, measure),
            None,
        ),
    }
}

/// The caret and the selection of the name being typed, drawn over the text at `x`; `done` is
/// the typed part of `shown`, the rest still composing.
#[allow(clippy::too_many_arguments)]
fn edit_marks(
    p: &mut Page,
    look: &SubStyle,
    state: &UiState,
    (shown, done): (&str, &str),
    size: f32,
    (x, baseline): (f32, f32),
    measure: &mut Measure,
) {
    let Some(edit) = &state.name_edit else {
        return;
    };
    let pad = if look.backdrop == Backdrop::None {
        0.0
    } else {
        0.22 * size
    };
    let style = look_style(look, size);
    let typed = measure(&style, done, 0.0);
    let x = x + pad;
    if edit.selected && !edit.text.is_empty() {
        p.fill(
            x,
            baseline - 0.9 * size,
            x + typed,
            baseline + 0.25 * size,
            white(0.22),
        );
    }
    let end = x + measure(&style, shown, 0.0);
    if !edit.preedit.is_empty() {
        let under = baseline + 0.12 * size;
        p.fill(
            x + typed,
            under,
            end,
            under + p.density().max(1.0),
            white(0.9),
        );
    }
    let bar = (2.0 * p.density()).max(1.0);
    p.fill(
        end + bar,
        baseline - 0.8 * size,
        end + 2.0 * bar,
        baseline + 0.15 * size,
        white(1.0),
    );
}

/// The actions on the list, each with whether the active look allows it.
fn look_ops(view: &SettingsView) -> Vec<(Msg, LookOp, bool)> {
    let factory = view.look().is_none_or(|(_, l)| l.is_factory());
    let mut acts = vec![
        (Msg::NewStyle, LookOp::New, true),
        (Msg::Duplicate, LookOp::Duplicate, true),
        (Msg::Rename, LookOp::Rename, !factory),
        (Msg::Delete, LookOp::Delete, !factory),
    ];
    if view.can_copy {
        acts.push((Msg::CopyStyle, LookOp::Copy, true));
    }
    acts
}

/// The height of [`actions`] between `x` and `right`.
fn actions_height(
    p: &Page,
    view: &SettingsView,
    names: &Names,
    (x, right): (f32, f32),
    measure: &mut Measure,
) -> f32 {
    let mut height = 0.0;
    for group in look_ops(view).chunks(4) {
        let words: Vec<&str> = group.iter().map(|(m, ..)| m.text(p.lang)).collect();
        let lines = names
            .flow(&words, None, (x, right), measure)
            .last()
            .map_or(1, |&(_, _, line)| line + 1);
        height += names.height(lines);
    }
    height
}

/// The actions under the list, at `top` from `x`: a row for what the active look allows, the
/// factory looks' Renomear and Apagar faint and inert, and one for the copy of the episode's own
/// subtitles. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn actions(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    names: &Names,
    (x, right, mut top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    for group in look_ops(view).chunks(4) {
        rule(p, x, right, top);
        let words: Vec<&str> = group.iter().map(|(m, ..)| m.text(p.lang)).collect();
        let placed = names.flow(&words, None, (x, right), measure);
        let mut bottom = top;
        for ((word, &(_, op, on)), &(left, width, line)) in words.iter().zip(group).zip(&placed) {
            let line_top = top + line as f32 * names.line;
            let baseline = line_top + names.line / 2.0 + 0.293 * names.style.size;
            bottom = line_top + names.line;
            let rect = p.rect(
                left - names.gap / 2.0,
                line_top,
                left + width + names.gap / 2.0,
                bottom,
            );
            let mut style = names.style;
            if !on {
                style.color = white(0.34);
            } else if rows.hovered(state, rect) {
                style.color = white(1.0);
            }
            p.text(style, word, left, baseline, 0.0);
            p.hits.push(HitRect {
                rect,
                action: if on {
                    Action::LookOp(op)
                } else {
                    Action::Inside
                },
            });
            rows.end(p, line_top, baseline, bottom);
        }
        top = bottom;
    }
    top
}

/// The named looks (`.lad.styles`), one per row of the same height, each drawn in itself and
/// cut with "…" at the column's edge, a dot on the active one alone. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn list(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    (cfg, sizes): (&Cfg, &Sizes),
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let Some((active, _)) = view.look() else {
        return top;
    };
    let k = sizes.k;
    let indent = 60.0 * k;
    let mut y = top;
    for (i, style) in view.looks.iter().enumerate() {
        let on = i == active;
        let (name, done) = shown_name(
            view,
            state,
            i,
            (sizes.name, width - indent),
            p.lang,
            measure,
        );
        let rect = p.rect(x, y, x + width, y + sizes.line);
        let baseline = y + sizes.line / 2.0 + 0.26 * sizes.name;
        if on || rows.hovered(state, rect) {
            let side = (18.0 * k).max(10.0 * p.density());
            let middle = baseline - 0.32 * sizes.name;
            let ink = white(if on { 1.0 } else { OFFERED });
            dot(p, x + cfg.rail, middle, side, ink);
        }
        look_text(p, style, &name, sizes.name, (x + indent, baseline), measure);
        if let Some(done) = done {
            edit_marks(
                p,
                style,
                state,
                (&name, &done),
                sizes.name,
                (x + indent, baseline),
                measure,
            );
        }
        p.hits.push(HitRect {
            rect,
            action: Action::Look(i as u8),
        });
        y += sizes.line;
        rows.end(p, y - sizes.line, baseline, y);
    }
    y
}

/// An `.op` row that opens something: its name, and from the column's line on a value that
/// `draw` sets (given its left edge and baseline; `value` wide) with a chevron after it. A click
/// on the row gives `action`. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn opener(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (name, open, action): (&str, bool, Action),
    (x, width, top): (f32, f32, f32),
    value: f32,
    draw: &mut dyn FnMut(&mut Page, f32, f32, &mut Measure),
    measure: &mut Measure,
) -> f32 {
    let (right, bottom, s) = (x + width, top + cfg.row, cfg.s());
    rule(p, x, right, top);
    let (name_base, base) = cfg.baselines(top);
    let shown = fit(name, &cfg.name, cfg.opts, measure);
    p.text(cfg.name, &shown, x, name_base, 0.0);
    let left = x + cfg.opts;
    draw(p, left, base, measure);
    let rect = p.rect(x, top, right, bottom);
    let mut chevron = cfg.choice;
    if open || rows.hovered(state, rect) {
        chevron.color = white(DIM);
    }
    p.text(chevron, "›", left + value + 16.0 * s, base - s, 0.0);
    p.hits.push(HitRect { rect, action });
    rows.end(p, top, base.max(name_base), bottom);
    bottom
}

/// An `.op` row of a colour: the six swatches from the column's line on, a copied colour after
/// them, the active one ringed; they get a line of their own on a column too narrow for them. A
/// click on swatch `i` gives `Field(field, i)`. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn swatch_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (field, name): (Field, Msg),
    look: &SubStyle,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let (right, s, target) = (x + width, cfg.s(), FLOOR_TARGET * p.density());
    rule(p, x, right, top);
    let (name_base, _) = cfg.baselines(top);
    let shown = fit(name.text(p.lang), &cfg.name, width, measure);
    p.text(cfg.name, &shown, x, name_base, 0.0);
    let colors: Vec<Rgb> = SWATCHES
        .iter()
        .copied()
        .chain(copied(field, look))
        .collect();
    let steps = (colors.len() - 1) as f32;
    // The first swatch's middle, and the step to the next one, with room for the last one's ring.
    let from = |left: f32| {
        let first = left + 14.0 * s;
        let room = (right - 22.0 * s - first) / steps;
        (first, room.min(48.0 * s).max(target))
    };
    let (mut band, (mut first, mut pitch)) = (top, from(x + cfg.opts));
    if first + steps * pitch + 22.0 * s > right + 0.5 {
        band += cfg.row;
        (first, pitch) = from(x + cfg.lead);
        rows.end(p, top, name_base, band);
    }
    let bottom = band + cfg.row;
    let middle = band + cfg.row / 2.0 + 0.5 * s;
    let active = field.active(look);
    for (i, rgb) in colors.iter().enumerate() {
        let cx = first + i as f32 * pitch;
        let rect = p.rect(cx - pitch / 2.0, band, cx + pitch / 2.0, bottom);
        dot(p, cx, middle, 28.0 * s, color(*rgb, 1.0));
        ring(p, (cx, middle), 29.5 * s, 1.5 * s, white(0.40));
        if i == active {
            ring(p, (cx, middle), 43.0 * s, 3.0 * s, white(1.0));
        } else if rows.hovered(state, rect) {
            ring(p, (cx, middle), 41.5 * s, 1.5 * s, white(SOFT));
        }
        p.hits.push(HitRect {
            rect,
            action: Action::Field(field, i as u8),
        });
    }
    rows.end(p, band, name_base.max(middle), bottom);
    bottom
}

/// A round outline `stroke` wide inside a circle of `side` centered on `(x, y)`.
fn ring(p: &mut Page, (x, y): (f32, f32), side: f32, stroke: f32, color: u32) {
    let half = side / 2.0;
    let rect = p.rect(x - half, y - half, x + half, y + half);
    let radius = rect.w.min(rect.h) as f32 / 2.0;
    let stroke = stroke.max(p.density());
    p.shape(Shape::ring(rect, radius, stroke, color));
}

/// An `.op` row of a field of the look, its choices `words`.
#[allow(clippy::too_many_arguments)]
fn field_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (field, name, words): (Field, Msg, &[&str]),
    look: &SubStyle,
    place: (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let offer = Offer::dotted(cfg, words, Some(field.active(look)));
    op_offer(
        p,
        rows,
        state,
        cfg,
        (name.text(p.lang), None),
        &offer,
        &|i| Action::Field(field, i as u8),
        place,
        measure,
    )
}

/// The colour of `field` when it is none of the six swatches: one copied from an episode.
fn copied(field: Field, look: &SubStyle) -> Option<Rgb> {
    let rgb = if field == Field::Color {
        look.color
    } else {
        look.outline_color
    };
    (crate::sub_style::swatch(rgb) == SWATCHES.len()).then_some(rgb)
}

/// The rows of a look's fields under its font, each with its choices. A colour has no words: its
/// row holds the swatches.
fn field_rows(lang: UiLang) -> [(Field, Msg, Vec<&'static str>); 9] {
    let words = |all: &[Msg]| all.iter().map(|m| m.text(lang)).collect::<Vec<_>>();
    [
        (
            Field::Weight,
            Msg::Weight,
            words(&[
                Msg::Weight400,
                Msg::Weight500,
                Msg::Weight600,
                Msg::Weight700,
            ]),
        ),
        (
            Field::Italic,
            Msg::Italic,
            choice_names(Key::SubStyleAss, lang),
        ),
        (Field::Size, Msg::Size, choice_names(Key::SubSize, lang)),
        (Field::Color, Msg::Color, Vec::new()),
        (
            Field::Outline,
            Msg::OutlineRow,
            words(&[Msg::NoneMasc, Msg::Thin, Msg::Thick]),
        ),
        (Field::OutlineColor, Msg::OutlineColor, Vec::new()),
        (
            Field::Shadow,
            Msg::ShadowRow,
            words(&[Msg::NoneFem, Msg::Soft, Msg::Strong]),
        ),
        (
            Field::Backdrop,
            Msg::Background,
            words(&[Msg::NoneMasc, Msg::HalfBox, Msg::BoxBackground]),
        ),
        (
            Field::Blur,
            Msg::BlurRow,
            words(&[Msg::NoneMasc, Msg::Soft, Msg::Strong]),
        ),
    ]
}

/// The active look's fields under the heading "Estilo", the first at `top`; with the font list
/// open beside them, all but the font row step back. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn fields(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, top): (f32, f32, f32),
    draw_head: bool,
    measure: &mut Measure,
) -> f32 {
    let Some((_, look)) = view.look() else {
        return top;
    };
    let open = state.looks == LooksPage::Fonts;
    if draw_head {
        let start = p.items.len();
        head(p, rows, state, cfg, (Msg::Style, None), (x, top), measure);
        if open {
            dim(p, start, BACK);
        }
    }
    let family = TextStyle {
        color: white(1.0),
        ..cfg.choice
    }
    .in_family(&look.family);
    let room = width - cfg.opts - 40.0 * cfg.s();
    let shown = fit(&look.family, &family, room, measure);
    let value = measure(&family, &shown, 0.0);
    let mut y = opener(
        p,
        rows,
        state,
        cfg,
        (Msg::Font.text(p.lang), open, Action::Fonts),
        (x, width, top),
        value,
        &mut |p, vx, baseline, _| p.text(family, &shown, vx, baseline, 0.0),
        measure,
    );
    let start = p.items.len();
    for (field, name, words) in &field_rows(p.lang) {
        let place = (x, width, y);
        y = if words.is_empty() {
            swatch_row(p, rows, state, cfg, (*field, *name), look, place, measure)
        } else {
            let row = (*field, *name, words.as_slice());
            field_row(p, rows, state, cfg, row, look, place, measure)
        };
    }
    if open {
        dim(p, start, BACK);
    }
    y
}

/// Posição and "Aplicar em legendas estilizadas". Returns the bottom.
fn placement(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let lang = p.lang;
    let y = op(
        p,
        rows,
        state,
        view,
        cfg,
        (Key::SubPosition, Msg::Position.text(lang)),
        (x, width, top),
        measure,
    );
    let y = op(
        p,
        rows,
        state,
        view,
        cfg,
        (Key::SubStyleAss, Msg::ApplyStyled.text(lang)),
        (x, width, y),
        measure,
    );
    super::panels::folder_sub_ass_row(p, rows, state, view, cfg, (x, width, y), measure)
}

/// The subtitle section's row that opens the page: "Estilo" and the active look drawn in
/// itself. Returns the bottom.
pub(super) fn style_row(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    place: (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let Some((_, look)) = view.look() else {
        return place.2;
    };
    let size = p.f(26.0, FLOOR_PRIMARY);
    // The value leaves room for the chevron after it.
    let room = place.1 - cfg.opts - 40.0 * cfg.s() - look_width(look, "", size, measure);
    let name = fit(
        look_name(&look.name, p.lang),
        &look_style(look, size),
        room,
        measure,
    );
    let value = look_width(look, &name, size, measure);
    opener(
        p,
        rows,
        state,
        cfg,
        (Msg::Style.text(p.lang), false, Action::Looks),
        place,
        value,
        &mut |p, vx, baseline, measure| {
            look_text(p, look, &name, size, (vx, baseline), measure);
        },
        measure,
    )
}

/// The looks, the fields, the placement: the subtitle section of a one-column panel, from
/// `top`. Returns the bottom.
pub(super) fn column(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let sizes = Sizes::new(p, cfg);
    let place = (x, width, top);
    let y = list(p, rows, state, view, (cfg, &sizes), place, measure);
    let place = (x, x + width, y + p.v(20.0));
    let y = actions(p, rows, state, view, &sizes.acts, place, measure);
    // Posição and Aplicar follow as the section's own rows.
    let place = (x, width, y + p.v(50.0) + cfg.head.size + cfg.rise());
    fields(p, rows, state, view, cfg, place, true, measure)
}

/// The page on a Wide window (looks, fields, fonts), or on a Medium or a low one (the fonts take
/// the fields' place), on the settings' own columns, their first rows at `first`, down to
/// `bottom`.
pub(super) fn page(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    mut cfg: Cfg,
    (first, bottom): (f32, f32),
    measure: &mut Measure,
) {
    let (s, u) = (cfg.s(), p.v(1.0));
    (cfg.gap, cfg.lead) = (34.0 * s, 14.0 * s);
    let sizes = Sizes::new(p, &cfg);
    // On a low window the text, at its floor, would break the rows of the narrow second column.
    let wide = p.class == Class::Wide && p.height / p.density() > 760.0;
    let (one, two, three) = if wide {
        let extra = (p.width - 2560.0 * u).max(0.0);
        (
            (EDGE * u, 600.0 * u),
            (796.0 * u + extra / 2.0, 692.0 * u),
            (1536.0 * u + extra, 928.0 * u),
        )
    } else {
        let (edge, gap) = (EDGE * u, p.f(100.0, 32.0));
        let column = (p.width - 2.0 * edge - gap) / 2.0;
        let two = (edge + column + gap, column);
        ((edge, column), two, two)
    };
    // Every choice follows the one before it, from past the longest name of the column and early
    // enough for its longest line of choices.
    let (mut named, mut longest) = (measure(&cfg.name, Msg::Font.text(p.lang), 0.0), 0.0f32);
    let placed = [
        (Msg::Position, choice_names(Key::SubPosition, p.lang)),
        (Msg::ApplyStyled, choice_names(Key::SubStyleAss, p.lang)),
    ];
    let own = field_rows(p.lang).map(|(_, name, words)| (name, words));
    for (name, words) in own.iter().chain(&placed) {
        named = named.max(measure(&cfg.name, name.text(p.lang), 0.0));
        let ink: f32 = words.iter().map(|w| measure(&cfg.choice, w, 0.0)).sum();
        longest = longest.max(ink + cfg.gap * words.len().saturating_sub(1) as f32);
    }
    cfg.opts = (384.0 * u).min(two.1 - longest).max(named + 27.0 * s);
    let fonts = state.looks == LooksPage::Fonts;
    let top = first - cfg.rise() - cfg.head.size;
    // Reserve a clear bottom strip so live subtitle previews render directly over the dimmed
    // backdrop without overlapping any editor row.
    let min_row = FLOOR_TARGET * p.density();
    let folder_h = if view.folder_sub_ass.is_some() {
        cfg.kinds.line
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
    let content_bottom = bottom - preview_h;
    let page_right = if wide || fonts {
        three.0 + three.1
    } else {
        two.0 + two.1
    };
    p.hits.push(HitRect {
        rect: p.rect(one.0, top, page_right, content_bottom),
        action: Action::Inside,
    });
    if preview_h > 0.0 {
        rule(p, one.0, page_right, content_bottom);
    }
    // Only the lists scroll; the heading and the actions under the look list stay.
    let mut fixed = Rows::new(p, top, content_bottom);
    // Column two first: its last row is where the actions under a long list end.
    let mut anchor = content_bottom;
    if !fonts || wide {
        if view.look().is_some() {
            let start = p.items.len();
            head(
                p,
                &mut fixed,
                state,
                &cfg,
                (Msg::Style, None),
                (two.0, first),
                measure,
            );
            if fonts {
                dim(p, start, BACK);
            }
        }
        let mut col2_cfg = cfg.clone();
        let avail = (content_bottom - first).max(0.0);
        if 12.0 * col2_cfg.row + folder_h > avail {
            col2_cfg.row = ((avail - folder_h) / 12.0).max(min_row);
        }
        let place = (two.0, two.1, first);
        let y = fields(p, &mut fixed, state, view, &col2_cfg, place, false, measure);
        let from = p.items.len();
        let place = (two.0, two.1, y);
        let end = placement(p, &mut fixed, state, view, &col2_cfg, place, measure);
        if fonts {
            dim(p, from, BACK);
        }
        anchor = end.min(content_bottom);
    }
    if wide && !fonts {
        head(
            p,
            &mut fixed,
            state,
            &cfg,
            (Msg::SubAdjustHead, None),
            (three.0, first),
            measure,
        );
        let mut col3_cfg = cfg.clone();
        super::panels::fit_subtitle_extras(&mut col3_cfg, p.lang, (three.1, 400.0 * u), measure);
        super::panels::subtitle_extras(
            p,
            &mut fixed,
            state,
            view,
            &col3_cfg,
            (three.0, three.1, first),
            measure,
        );
    }
    let start = p.items.len();
    let title = (Msg::Subtitles, Some(Action::LooksBack));
    let place = (one.0, first);
    head(p, &mut fixed, state, &cfg, title, place, measure);
    let reach = (one.0, one.0 + one.1);
    let natural = view.looks.len() as f32 * sizes.line;
    let under = actions_height(p, view, &sizes.acts, reach, measure);
    // The actions stand on the grid, on its eighth row or under a longer list.
    let list_bottom = (first + (natural / cfg.row).ceil().max(8.0) * cfg.row)
        .min(anchor - under)
        .max(first);
    let room = list_bottom - first;
    let scroll = match view.look() {
        // Opening: the active look in the middle of the window.
        Some((active, _)) if state.scroll < 0.0 => {
            active as f32 * sizes.line - (room - sizes.line) / 2.0
        }
        _ => state.scroll,
    };
    let fade = p.f(48.0, 28.0);
    let max_scroll = if natural > room + 0.5 {
        (natural - room + fade).ceil()
    } else {
        0.0
    };
    let mut rows = Rows::new_scrolled(p, first, list_bottom, scroll.clamp(0.0, max_scroll));
    let place = (one.0, one.1, first);
    list(p, &mut rows, state, view, (&cfg, &sizes), place, measure);
    rows.show(p, scroll, one.0, one.0 + one.1);
    let place = (reach.0, reach.1, list_bottom);
    actions(p, &mut fixed, state, view, &sizes.acts, place, measure);
    if fonts {
        dim(p, start, BACK);
    }
    // The fixed rows are left as drawn.
    drop(fixed);
    if fonts {
        let place = (three.0, three.1, first, content_bottom);
        font_list(p, state, view, &cfg, place, measure);
    }
}

/// The heading "Fonte", the search on its first row at `first`, and the system's fonts under it
/// down to `bottom`, each in itself, the look's own with a dot. Only the rows in sight are drawn: a system has hundreds. The list
/// opens with the look's font in its middle.
pub(super) fn font_list(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, first, bottom): (f32, f32, f32, f32),
    measure: &mut Measure,
) {
    let mut heading = Rows::new(p, first - cfg.rise() - cfg.head.size, bottom);
    let title = (Msg::Font, Some(Action::Fonts));
    head(p, &mut heading, state, cfg, title, (x, first), measure);
    // The heading never scrolls: its row is left as drawn.
    drop(heading);
    if first + cfg.row > bottom + 0.5 {
        // Under the smallest window: no room for the search, only the way back.
        return;
    }
    // The live filter is the first row: its text between two hairlines, no box.
    rule(p, x, x + width, first);
    let search_style = cfg.choice;
    let (_, search_baseline) = cfg.baselines(first);
    let empty_search = state.font_query.is_empty() && state.font_preedit.is_empty();
    let (shown_q, typed_q) = if empty_search {
        (Msg::SearchFont.text(p.lang).to_owned(), String::new())
    } else {
        let room = width - 0.3 * search_style.size;
        let whole: Vec<char> = state
            .font_query
            .chars()
            .chain(state.font_preedit.chars())
            .collect();
        let typed = state.font_query.chars().count();
        let mut from = 0;
        let mk = |from: usize| {
            let lead = if from > 0 { "…" } else { "" };
            lead.to_owned() + &whole[from..].iter().collect::<String>()
        };
        while from < whole.len() && measure(&search_style, &mk(from), 0.0) > room {
            from += 1;
        }
        let lead = if from > 0 { "…" } else { "" };
        let done = lead.to_owned() + &whole[from.min(typed)..typed].iter().collect::<String>();
        (mk(from), done)
    };
    let q_style = TextStyle {
        color: white(if empty_search { FAINT } else { 1.0 }),
        ..search_style
    };
    p.text(q_style, &shown_q, x, search_baseline, 0.0);
    if !empty_search {
        let end = x + measure(&q_style, &shown_q, 0.0);
        if !state.font_preedit.is_empty() {
            let typed_w = measure(&q_style, &typed_q, 0.0);
            let under = search_baseline + 0.12 * q_style.size;
            p.fill(
                x + typed_w,
                under,
                end,
                under + p.density().max(1.0),
                white(0.9),
            );
        }
        let bar = (2.0 * p.density()).max(1.0);
        p.fill(
            end + bar,
            search_baseline - 0.8 * q_style.size,
            end + 2.0 * bar,
            search_baseline + 0.15 * q_style.size,
            white(1.0),
        );
    }
    let list_top = first + cfg.row;
    p.fill(
        x,
        list_top,
        x + width,
        list_top + p.density(),
        white(if empty_search { 0.18 } else { 0.45 }),
    );

    let fam = p.style_min(34.0, FLOOR_PRIMARY, 400.0, white(SOFT));
    let row = cfg.row;
    let room = (bottom - list_top).max(0.0);
    let fade = p.f(48.0, 28.0);
    let query = state.font_query.trim().to_lowercase();
    let filtered: Vec<(usize, &str)> = view
        .families
        .iter()
        .enumerate()
        .filter(|(_, f)| query.is_empty() || f.to_lowercase().contains(&query))
        .map(|(i, f)| (i, f.as_str()))
        .collect();
    let count = filtered.len();
    let max = if count as f32 * row > room {
        (count as f32 * row - room + fade).ceil()
    } else {
        0.0
    };
    let active = view.look().and_then(|(_, l)| {
        filtered
            .iter()
            .position(|(_, f)| f.eq_ignore_ascii_case(&l.family))
    });
    let scroll = if state.font_scroll < 0.0 {
        active.map_or(0.0, |a| a as f32 * row - room / 2.0 + row / 2.0)
    } else {
        state.font_scroll
    }
    .clamp(0.0, max)
    .round();
    p.hits.push(HitRect {
        rect: p.rect(x, first, x + width, bottom),
        action: Action::ScrollFonts(max as u32, scroll as u32),
    });
    let has_scrollbar = max > 0.0 && room >= FLOOR_TARGET * p.density();
    let gutter = if has_scrollbar {
        p.f(28.0, FLOOR_TARGET)
    } else {
        0.0
    };
    let list_width = (width - gutter).max(0.0);
    let k = fam.size / 34.0;
    let indent = 60.0 * k;
    let first = (scroll / row).floor() as usize;
    let last = (((scroll + room) / row).ceil() as usize).min(count);
    for (i, &(orig_idx, family_name)) in filtered[first..last].iter().enumerate() {
        let i = first + i;
        let y = list_top + i as f32 * row - scroll;
        let middle = y + row / 2.0;
        let baseline = middle + 0.338 * fam.size;
        let mut alpha: f32 = 1.0;
        if max > 0.0 {
            alpha = alpha.min((bottom - baseline) / fade);
            if scroll > 0.0 {
                alpha = alpha.min(0.3 + (y - list_top) / fade);
            }
        }
        if y < list_top - 0.5 || baseline > bottom + 0.5 || alpha < 0.12 {
            continue;
        }
        let alpha = alpha.clamp(0.0, 1.0);
        let rect = p.rect(x, y.max(list_top), x + list_width, (y + row).min(bottom));
        let on = Some(i) == active;
        if on {
            dot(p, x + cfg.rail, middle + 0.5 * k, 18.0 * k, white(alpha));
        }
        let ink = if on {
            1.0
        } else if hovered(state, rect) {
            DIM
        } else {
            SOFT
        };
        let style = TextStyle {
            color: white(ink * alpha),
            ..fam
        }
        .in_family(family_name);
        let name = fit(family_name, &style, (list_width - indent).max(0.0), measure);
        p.text(style, &name, x + indent, baseline, 0.0);
        p.hits.push(HitRect {
            rect,
            action: Action::Family(orig_idx as u16),
        });
    }
    if has_scrollbar {
        let track_w = p.f(4.0, 2.0);
        let track_x = x + width - gutter / 2.0 - track_w / 2.0;
        let track_rect = p.rect(track_x, list_top, track_x + track_w, bottom);
        p.shape(super::draw::Shape::solid(
            track_rect,
            track_w / 2.0,
            white(0.16),
        ));
        let total_h = (count as f32 * row + fade).max(room + 1.0);
        let min_thumb = p.f(44.0, 24.0).min(room);
        let thumb_h = (room * room / total_h).clamp(min_thumb, room);
        let thumb_y = list_top + (scroll / max) * (room - thumb_h);
        let track_hit = p.rect(x + list_width, list_top, x + width, bottom);
        let thumb_alpha = if hovered(state, track_hit) {
            0.88
        } else {
            0.52
        };
        let thumb_rect = p.rect(track_x, thumb_y, track_x + track_w, thumb_y + thumb_h);
        p.shape(super::draw::Shape::solid(
            thumb_rect,
            track_w / 2.0,
            white(thumb_alpha),
        ));
        p.hits.push(HitRect {
            rect: track_hit,
            action: Action::ScrollFontsTrack(max as u32),
        });
    }
}
