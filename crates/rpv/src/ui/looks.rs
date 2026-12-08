//! The settings' page of subtitle looks (`config-v2/responsivo/config`, screens `leg`, `fonte`
//! and `copia`): the named looks, each drawn in itself, with their actions; the fields of the
//! active one; and the list of the system's fonts, which scrolls on its own.
//!
//! On a Wide or Medium window it replaces the settings' columns, open from the subtitle
//! section's "Estilo" row; on a Tall or compact one it is the subtitle section itself.

use super::data::{LooksPage, SettingsView, UiState};
use super::draw::{TextStyle, rgba, white};
use super::layout::{
    Action, Class, DIM, FAINT, FLOOR_PRIMARY, FLOOR_TARGET, HitRect, LookOp, Measure, Page, SOFT,
    baseline_in, choice_names, fit,
};
use super::panels::{Cfg, Names, Offer, Rows, dot, hovered, moved, op, op_offer};
use super::text::{Msg, look_name};
use crate::settings::Key;
use crate::sub_style::{Backdrop, Field, Outline, Rgb, SWATCHES, Shadow, SubStyle};

/// What the columns behind the open font list keep of their ink (`.back`).
const BACK: f32 = 0.42;
/// The ink of a look's name that is not the active one.
const RESTING: f32 = 0.8;

/// The sizes of the page, as the responsive CSS sets them.
struct Sizes {
    /// A look's name in the list (`.styles .st .w`) and its line.
    name: f32,
    line: f32,
    /// The scale of the list's geometry (`sk`).
    k: f32,
    /// The actions under the active look and under the list (`.kind`).
    acts: Names,
    /// A swatch's side.
    swatch: f32,
}

impl Sizes {
    fn new(p: &Page) -> Self {
        let name = p.f(50.0, FLOOR_PRIMARY);
        let k = name / 50.0;
        let kind = p.style_min(32.0, FLOOR_PRIMARY, 400.0, white(SOFT));
        Sizes {
            name,
            line: (84.0 * k).max(FLOOR_TARGET * p.density()),
            k,
            acts: Names {
                gap: 34.0 * kind.size / 32.0,
                row_gap: 0.0,
                line: kind.size.max(FLOOR_TARGET * p.density()),
                dot: 11.0 * kind.size / 32.0,
                lift: 0.06 * kind.size,
                style: kind,
            },
            swatch: p.f(30.0, 18.0),
        }
    }
}

/// `rgb` at `alpha`.
fn color(rgb: Rgb, alpha: f32) -> u32 {
    rgba(rgb.0, rgb.1, rgb.2, alpha)
}

/// The interface text of `look` at `size`: its family, weight, slant and colour.
fn look_style(look: &SubStyle, size: f32, alpha: f32) -> TextStyle {
    let style = TextStyle::new(
        size,
        if look.bold { 700.0 } else { 400.0 },
        color(look.color, alpha),
    )
    .in_family(&look.family);
    if look.italic { style.italic() } else { style }
}

/// `text` drawn in `look` with its left edge at `x`: the box, the shadow, the outline and the
/// text, all times `alpha`. Returns its width.
#[allow(clippy::too_many_arguments)]
fn look_text(
    p: &mut Page,
    look: &SubStyle,
    text: &str,
    size: f32,
    (x, baseline): (f32, f32),
    alpha: f32,
    measure: &mut Measure,
) -> f32 {
    let style = look_style(look, size, alpha);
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
            color(look.outline_color, shade * alpha),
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
            color: rgba(0, 0, 0, shade * alpha),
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
            color: color(look.outline_color, alpha),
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
    measure(&look_style(look, size, 1.0), text, 0.0) + pad
}

/// Every item drawn since `from` times `alpha`.
fn dim(p: &mut Page, from: usize, alpha: f32) {
    for item in &mut p.items[from..] {
        *item = moved(item.clone(), 0, alpha);
    }
}

/// An `h2` at `top`; a click on it gives `action`. Returns the top of what follows.
fn head(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    cfg: &Cfg,
    (title, action): (Msg, Option<Action>),
    (x, top): (f32, f32),
    measure: &mut Measure,
) -> f32 {
    let line = 1.2 * cfg.head.size;
    let baseline = baseline_in(top, line, cfg.head.size);
    let text = title.text(p.lang);
    let mut style = cfg.head;
    let target = FLOOR_TARGET * p.density();
    // A heading that answers a click keeps a whole target under its top.
    let mut below = top + line;
    if let Some(action) = action {
        let width = measure(&style, text, 0.0).max(target);
        below = top + line.max(target);
        let rect = p.rect(x, top, x + width, below);
        if rows.hovered(state, rect) {
            style.color = white(1.0);
        }
        p.hits.push(HitRect { rect, action });
    }
    p.text(style, text, x + p.v(2.0), baseline, 0.0);
    rows.end(p, top, baseline, below);
    (top + line + p.f(18.0, 6.0)).max(below)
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
    let style = look_style(look, size, 1.0);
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
    let style = look_style(look, size, 1.0);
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

/// The height of [`actions`] between `x` and `right`: one line, or more on a narrow column.
fn actions_height(
    p: &Page,
    view: &SettingsView,
    names: &Names,
    (x, right): (f32, f32),
    measure: &mut Measure,
) -> f32 {
    let words: Vec<&str> = look_ops(view)
        .iter()
        .map(|(m, ..)| m.text(p.lang))
        .collect();
    let lines = names
        .flow(p, &words, None, (x, right), measure)
        .last()
        .map_or(1, |&(_, _, line)| line + 1);
    lines as f32 * names.line + (lines - 1) as f32 * names.row_gap
}

/// The line of actions under the list (`.lacts`) at `top` from `x`: "Novo estilo", then what
/// the active look allows, the factory looks' Renomear and Apagar faint and inert. Returns the
/// bottom.
fn actions(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    names: &Names,
    (x, right, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let acts = look_ops(view);
    let words: Vec<&str> = acts.iter().map(|(m, ..)| m.text(p.lang)).collect();
    let placed = names.flow(p, &words, None, (x, right), measure);
    let mut bottom = top;
    for ((word, &(_, op, on)), &(left, width, line)) in words.iter().zip(&acts).zip(&placed) {
        let line_top = top + line as f32 * (names.line + names.row_gap);
        let baseline = baseline_in(line_top, names.line, names.style.size);
        let rect = p.rect(
            left - names.gap / 2.0,
            line_top,
            left + width + names.gap / 2.0,
            line_top + names.line,
        );
        let ink = if !on {
            FAINT * SOFT
        } else if rows.hovered(state, rect) {
            1.0
        } else {
            SOFT
        };
        let style = TextStyle {
            color: white(ink),
            ..names.style
        };
        p.text(style, word, left, baseline, 0.0);
        p.hits.push(HitRect {
            rect,
            action: if on {
                Action::LookOp(op)
            } else {
                Action::Inside
            },
        });
        bottom = line_top + names.line;
        rows.end(p, line_top, baseline, bottom);
    }
    bottom
}

/// The named looks (`.lad.styles`), one per row of the same height, each drawn in itself and
/// cut with "…" at the column's edge. Returns the bottom.
fn list(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    sizes: &Sizes,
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
        let baseline = baseline_in(y, sizes.line, sizes.name);
        let center = (x + 18.0 * k, y + sizes.line / 2.0);
        let d = p.density();
        if on {
            dot(p, center.0, center.1, (22.0 * k).max(12.0 * d), white(1.0));
        } else {
            let side = (14.0 * k).max(8.0 * d);
            let border = (2.0 * k).max(1.5 * d);
            dot(p, center.0, center.1, side, white(0.42));
            dot(
                p,
                center.0,
                center.1,
                side - 2.0 * border,
                rgba(10, 10, 14, 0.9),
            );
        }
        let alpha = if on || rows.hovered(state, rect) {
            1.0
        } else {
            RESTING
        };
        look_text(
            p,
            style,
            &name,
            sizes.name,
            (x + indent, baseline),
            alpha,
            measure,
        );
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

/// An `.op` row that opens something: its name at the left, at the right a value `draw`
/// sets (given its left edge and baseline; `value` wide) and a faint chevron. A click on the
/// row gives `action`. Returns the bottom.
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
    let right = x + width;
    let rule = p.density();
    p.fill(x, top, right, top + rule, white(0.16));
    let line = 1.15 * cfg.name.size;
    let first = top + rule + cfg.pad;
    let baseline = baseline_in(first, line, cfg.name.size);
    let bottom = first + line + cfg.pad;
    let rect = p.rect(x, top, right, bottom);
    let mut style = cfg.name;
    if open || rows.hovered(state, rect) {
        style.color = white(1.0);
    }
    p.text(
        style,
        &fit(name, &style, width / 2.0, measure),
        x,
        baseline,
        0.0,
    );
    let size = cfg.choice.size;
    let chev = TextStyle {
        size: p.f(30.0, FLOOR_PRIMARY),
        color: white(FAINT),
        ..cfg.choice
    };
    let chev_w = measure(&chev, "›", 0.0);
    let chev_x = right - chev_w;
    let value_x = (chev_x - 16.0 * size / 27.0 - value).max(x + width / 2.0);
    draw(p, value_x, baseline, measure);
    p.text(chev, "›", chev_x, baseline, 0.0);
    p.hits.push(HitRect { rect, action });
    rows.end(p, top, baseline, bottom);
    bottom
}

/// The swatches at the right of the line `top`..`top + line`, the active one ringed; a copied
/// colour comes after the six. A click on swatch `i` gives `Field(field, i)`.
#[allow(clippy::too_many_arguments)]
fn swatches(
    p: &mut Page,
    rows: &Rows,
    state: &UiState,
    sizes: &Sizes,
    (field, active, extra): (Field, usize, Option<Rgb>),
    (right, top, line): (f32, f32, f32),
) {
    let side = sizes.swatch;
    let s = side / 30.0;
    let pitch = (side + 18.0 * s).max(FLOOR_TARGET * p.density());
    let colors: Vec<Rgb> = SWATCHES.iter().copied().chain(extra).collect();
    let target = (FLOOR_TARGET * p.density()).max(line);
    let cy = top + line / 2.0;
    let last = right - 8.0 * s - side / 2.0;
    for (i, rgb) in colors.iter().enumerate() {
        let cx = last - (colors.len() - 1 - i) as f32 * pitch;
        let rect = p.rect(
            cx - pitch / 2.0,
            cy - target / 2.0,
            cx + pitch / 2.0,
            cy + target / 2.0,
        );
        if i == active {
            dot(p, cx, cy, side + 16.0 * s, white(1.0));
            dot(p, cx, cy, side + 10.0 * s, rgba(8, 8, 12, 0.92));
        } else if rows.hovered(state, rect) {
            dot(p, cx, cy, side + 6.0 * s, white(0.5));
        }
        dot(p, cx, cy, side, white(0.38));
        dot(
            p,
            cx,
            cy,
            side - 3.0 * p.density().max(1.0),
            color(*rgb, 1.0),
        );
        p.hits.push(HitRect {
            rect,
            action: Action::Field(field, i as u8),
        });
    }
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
    let offer = Offer::dotted(p, cfg, words, Some(field.active(look)));
    op_offer(
        p,
        rows,
        state,
        cfg,
        (name.text(p.lang), None, false),
        &offer,
        &|i| Action::Field(field, i as u8),
        place,
        measure,
    )
}

/// The colour rows' swatch line: on the name's line (`Cor`) or under the outline's choices.
fn copied(field: Field, look: &SubStyle) -> Option<Rgb> {
    let rgb = if field == Field::Color {
        look.color
    } else {
        look.outline_color
    };
    (crate::sub_style::swatch(rgb) == SWATCHES.len()).then_some(rgb)
}

/// The active look's fields under `h2` "Estilo" from `top`; with the font list open beside
/// them, all but the font row step back. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn fields(
    p: &mut Page,
    rows: &mut Rows,
    state: &UiState,
    view: &SettingsView,
    (cfg, sizes): (&Cfg, &Sizes),
    (x, width, top): (f32, f32, f32),
    measure: &mut Measure,
) -> f32 {
    let Some((_, look)) = view.look() else {
        return top;
    };
    let open = state.looks == LooksPage::Fonts;
    let start = p.items.len();
    let mut y = head(p, rows, state, cfg, (Msg::Style, None), (x, top), measure);
    if open {
        dim(p, start, BACK);
    }
    let family = TextStyle {
        color: white(1.0),
        ..cfg.choice
    }
    .in_family(&look.family);
    let shown = fit(&look.family, &family, width / 2.0, measure);
    let value = measure(&family, &shown, 0.0);
    y = opener(
        p,
        rows,
        state,
        cfg,
        (Msg::Font.text(p.lang), open, Action::Fonts),
        (x, width, y),
        value,
        &mut |p, vx, baseline, _| p.text(family, &shown, vx, baseline, 0.0),
        measure,
    );
    let start = p.items.len();
    let lang = p.lang;
    let names = |k: Key| choice_names(k, lang);
    let place = |y| (x, width, y);
    y = field_row(
        p,
        rows,
        state,
        cfg,
        (
            Field::Weight,
            Msg::Weight,
            &[Msg::Regular.text(lang), Msg::Bold.text(lang)],
        ),
        look,
        place(y),
        measure,
    );
    y = field_row(
        p,
        rows,
        state,
        cfg,
        (Field::Italic, Msg::Italic, &names(Key::SubStyleAss)),
        look,
        place(y),
        measure,
    );
    y = field_row(
        p,
        rows,
        state,
        cfg,
        (Field::Size, Msg::Size, &names(Key::SubSize)),
        look,
        place(y),
        measure,
    );
    // Cor: the swatches on the name's line.
    let rule = p.density();
    p.fill(x, y, x + width, y + rule, white(0.16));
    let line = 1.15 * cfg.name.size;
    let first = y + rule + cfg.pad;
    let baseline = baseline_in(first, line, cfg.name.size);
    p.text(cfg.name, Msg::Color.text(lang), x, baseline, 0.0);
    let color_field = (
        Field::Color,
        Field::Color.active(look),
        copied(Field::Color, look),
    );
    swatches(p, rows, state, sizes, color_field, (x + width, first, line));
    let bottom = first + line + cfg.pad;
    rows.end(p, y, baseline, bottom);
    y = bottom;
    // Contorno: its choices, then its colours on a line under them.
    let outline = [
        Msg::NoneMasc.text(lang),
        Msg::Thin.text(lang),
        Msg::Thick.text(lang),
    ];
    let from = p.hits.len();
    let after = field_row(
        p,
        rows,
        state,
        cfg,
        (Field::Outline, Msg::OutlineRow, &outline),
        look,
        place(y),
        measure,
    );
    // The choices answer down to the colours' click areas under them, which step down on a
    // small window to leave the choices a whole target.
    let target = (FLOOR_TARGET * p.density()).max(sizes.swatch);
    let choices = p.hits[from..].iter().map(|h| h.rect.y).min().unwrap_or(0);
    let lowest = (choices as f32 + (FLOOR_TARGET * p.density()).ceil()).ceil();
    let second = (after - cfg.pad + cfg.row_gap).max(lowest - sizes.swatch / 2.0 + target / 2.0);
    let under = (second + sizes.swatch / 2.0 - target / 2.0).round() as i32;
    for hit in &mut p.hits[from..] {
        hit.rect.h = hit.rect.h.min((under - hit.rect.y).max(0) as u32);
    }
    let ring = (
        Field::OutlineColor,
        Field::OutlineColor.active(look),
        copied(Field::OutlineColor, look),
    );
    swatches(
        p,
        rows,
        state,
        sizes,
        ring,
        (x + width, second, sizes.swatch),
    );
    let bottom = second + sizes.swatch + cfg.pad;
    rows.end(p, second, second + sizes.swatch, bottom);
    y = bottom;
    let shadow = [
        Msg::NoneFem.text(lang),
        Msg::Soft.text(lang),
        Msg::Strong.text(lang),
    ];
    y = field_row(
        p,
        rows,
        state,
        cfg,
        (Field::Shadow, Msg::ShadowRow, &shadow),
        look,
        place(y),
        measure,
    );
    let backdrop = [Msg::NoneMasc.text(lang), Msg::BoxBackground.text(lang)];
    y = field_row(
        p,
        rows,
        state,
        cfg,
        (Field::Backdrop, Msg::Background, &backdrop),
        look,
        place(y),
        measure,
    );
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
    op(
        p,
        rows,
        state,
        view,
        cfg,
        (Key::SubStyleAss, Msg::ApplyStyled.text(lang)),
        (x, width, y),
        measure,
    )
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
    let size = p.f(28.0, FLOOR_PRIMARY);
    // The value keeps to the row's right half, clear of the chevron.
    let room = place.1 / 2.0 - 2.0 * size - look_width(look, "", size, measure);
    let name = fit(
        look_name(&look.name, p.lang),
        &look_style(look, size, 1.0),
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
            look_text(p, look, &name, size, (vx, baseline), 1.0, measure);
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
    let sizes = Sizes::new(p);
    let y = list(p, rows, state, view, &sizes, (x, width, top), measure);
    let y = actions(
        p,
        rows,
        state,
        view,
        &sizes.acts,
        (x, x + width, y + p.f(6.0, 2.0)),
        measure,
    ) + p.f(36.0, 10.0);
    // Posição and Aplicar follow as the section's own rows.
    fields(p, rows, state, view, (cfg, &sizes), (x, width, y), measure)
}

/// The page on a Wide window (looks, fields, fonts) or a Medium one (the fonts take the
/// fields' place), from `top` to `bottom`.
pub(super) fn page(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (top, bottom): (f32, f32),
    measure: &mut Measure,
) {
    let sizes = Sizes::new(p);
    let (w, u) = (p.width, p.v(1.0));
    let wide = p.class == Class::Wide;
    let (one, two, three) = if wide {
        let box_w = w.min(2560.0 * u);
        let left = (w - box_w) / 2.0 + 180.0 * u;
        let width = box_w - 360.0 * u;
        let (a, b, gap) = (600.0 * u, 690.0 * u, 100.0 * u);
        let third = left + a + b + 2.0 * gap;
        (
            (left, a),
            (left + a + gap, b),
            (third, (width - a - b - 2.0 * gap).max(0.0)),
        )
    } else {
        let side = p.f(180.0, 24.0);
        let gap = p.f(100.0, 32.0);
        let column = (w - 2.0 * side - gap) / 2.0;
        let two = (side + column + gap, column);
        ((side, column), two, two)
    };
    let fonts = state.looks == LooksPage::Fonts;
    let page_right = if wide || fonts {
        three.0 + three.1
    } else {
        two.0 + two.1
    };
    p.hits.push(HitRect {
        rect: p.rect(one.0, top, page_right, bottom),
        action: Action::Inside,
    });
    // Only the list scrolls; the heading, the actions under the list and the fields stay.
    let mut fixed = Rows::new(p, top, bottom);
    // Column two first: its last row is where the line of actions under a long list ends.
    let mut anchor = bottom;
    if !fonts || wide {
        let y = fields(
            p,
            &mut fixed,
            state,
            view,
            (cfg, &sizes),
            (two.0, two.1, top),
            measure,
        );
        let from = p.items.len();
        let end = placement(p, &mut fixed, state, view, cfg, (two.0, two.1, y), measure);
        if fonts {
            dim(p, from, BACK);
        }
        anchor = end.min(bottom);
    }
    let start = p.items.len();
    let back = Some(Action::LooksBack);
    let y = head(
        p,
        &mut fixed,
        state,
        cfg,
        (Msg::Subtitles, back),
        (one.0, top),
        measure,
    );
    let gap = p.f(18.0, 8.0);
    // The actions may run past the list's column, up to column two.
    let reach = (one.0, two.0 - p.v(16.0));
    let natural = view.looks.len() as f32 * sizes.line;
    let under = actions_height(p, view, &sizes.acts, reach, measure);
    let rule = p.density();
    let list_bottom = (y + natural).min(anchor - 2.0 * gap - rule - under).max(y);
    let scroll = match view.look() {
        // Opening: the active look in the middle of the window.
        Some((active, _)) if state.scroll < 0.0 => {
            active as f32 * sizes.line - (list_bottom - y - sizes.line) / 2.0
        }
        _ => state.scroll,
    };
    let room = list_bottom - y;
    let fade = p.f(48.0, 28.0);
    let max_scroll = if natural > room + 0.5 {
        (natural - room + fade).ceil()
    } else {
        0.0
    };
    let mut rows = Rows::new_scrolled(p, y, list_bottom, scroll.clamp(0.0, max_scroll));
    list(
        p,
        &mut rows,
        state,
        view,
        &sizes,
        (one.0, one.1, y),
        measure,
    );
    rows.show(p, scroll, one.0, one.0 + one.1);
    p.fill(
        reach.0,
        list_bottom + gap,
        reach.1,
        list_bottom + gap + rule,
        white(0.16),
    );
    actions(
        p,
        &mut fixed,
        state,
        view,
        &sizes.acts,
        (reach.0, reach.1, list_bottom + 2.0 * gap + rule),
        measure,
    );
    if fonts {
        dim(p, start, BACK);
    }
    // The fixed rows are left as drawn.
    drop(fixed);
    if fonts {
        font_list(
            p,
            state,
            view,
            cfg,
            (three.0, three.1, top, bottom),
            measure,
        );
    }
}

/// `h2` "Fonte" and the system's fonts under it, each in itself, the look's own with a dot,
/// from `top` to `bottom`. Only the rows in sight are drawn: a system has hundreds. The list
/// opens with the look's font in its middle.
pub(super) fn font_list(
    p: &mut Page,
    state: &UiState,
    view: &SettingsView,
    cfg: &Cfg,
    (x, width, top, bottom): (f32, f32, f32, f32),
    measure: &mut Measure,
) {
    let mut heading = Rows::new(p, top, bottom);
    let after_head = head(
        p,
        &mut heading,
        state,
        cfg,
        (Msg::Font, Some(Action::Fonts)),
        (x, top),
        measure,
    );
    // The heading never scrolls: its row is left as drawn.
    drop(heading);
    // Live filter line directly under "Fonte": minimal text + hairline, no extra box chrome.
    let search_style = cfg.choice;
    let search_line = (1.35 * search_style.size).max(FLOOR_TARGET * p.density());
    let search_baseline = baseline_in(after_head, search_line, search_style.size);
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
    let qx = x + p.v(2.0);
    p.text(q_style, &shown_q, qx, search_baseline, 0.0);
    if !empty_search {
        let end = qx + measure(&q_style, &shown_q, 0.0);
        if !state.font_preedit.is_empty() {
            let typed_w = measure(&q_style, &typed_q, 0.0);
            let under = search_baseline + 0.12 * q_style.size;
            p.fill(
                qx + typed_w,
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
    let rule = p.density();
    let search_bottom = after_head + search_line;
    p.fill(
        x,
        search_bottom,
        x + width,
        search_bottom + rule,
        white(if empty_search { 0.16 } else { 0.45 }),
    );
    let list_top = search_bottom + rule + p.f(14.0, 6.0);

    let fam = p.style_min(38.0, FLOOR_PRIMARY, 400.0, white(SOFT));
    let row = (66.0 * fam.size / 38.0).max(FLOOR_TARGET * p.density());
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
        rect: p.rect(x, after_head, x + width, bottom),
        action: Action::ScrollFonts(max as u32, scroll as u32),
    });
    let has_scrollbar = max > 0.0 && room >= FLOOR_TARGET * p.density();
    let gutter = if has_scrollbar {
        p.f(28.0, FLOOR_TARGET)
    } else {
        0.0
    };
    let list_width = (width - gutter).max(0.0);
    let d = 11.0 * fam.size / 38.0;
    let indent = d + 22.0 * fam.size / 38.0;
    let first = (scroll / row).floor() as usize;
    let last = (((scroll + room) / row).ceil() as usize).min(count);
    for (i, &(orig_idx, family_name)) in filtered[first..last].iter().enumerate() {
        let i = first + i;
        let y = list_top + i as f32 * row - scroll;
        let baseline = baseline_in(y, row, fam.size);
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
            dot(
                p,
                x + d / 2.0,
                baseline - 0.1 * fam.size - d / 2.0,
                d,
                white(alpha),
            );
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
