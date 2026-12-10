//! The start screen, shown when the player opens without a file: version 3 of 12 Nov,
//! `docs/design/interface/inicial/variant-c-*`. The picture where the newest unfinished file
//! was left carries its episode, a play button and its progress, with the other unfinished
//! files and "Abrir" at the right; before anything was watched, the logo on black asks for a
//! file; while a file is dragged over the window, the drop screen.
//!
//! Measures are the mockup's on its 2560 x 1440 page, scaled like the controls
//! (`responsivo/telas/gen.py`, `home_page`). Baselines follow [`super::layout`]'s rule for
//! Chrome's line boxes.

use super::data::{HomeView, Recent, UiData, UiState, time_text};
use super::draw::{GradientDir, Shape, TextStyle, rgba, white};
use super::episode::Episode;
use super::icons;
use super::layout::{
    ASCENT, Action, Class, DIM, FLOOR_PRIMARY, FLOOR_TARGET, FLOOR_TIME, Measure, Page, SOFT, fit,
};
use super::text::Msg;

/// A gradient over the whole breadth of its rectangle.
const FULL: &[(f32, f32)] = &[(0.0, 1.0), (1.0, 1.0)];
/// The baseline the number, "de 24", the series and the title share (`align-items: last
/// baseline`).
const HERO_BASELINE: f32 = 1196.9;
/// Baseline of the time and of the captions under the recent files.
const ROW_BASELINE: f32 = 1356.0;
const CARD: f32 = 288.0;
const CARD_GAP: f32 = 36.0;
const EDGE: f32 = 96.0;

/// Screen row of the mockup's row `design`, counted from the screen's bottom: the same as
/// `p.v(design)` on a 16:9 screen.
fn y(p: &Page, design: f32) -> f32 {
    p.height - p.v(1440.0 - design)
}

/// The start screen over the picture of the newest unfinished file, or the first one.
pub(super) fn layout(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    home: &HomeView,
    measure: &mut Measure,
) {
    match home.recents.split_first() {
        Some((newest, others)) => start(p, state, data, newest, others, measure),
        None => first(p, state, data, measure),
    }
}

/// Episode number as the mockups set it: two digits at least.
fn number(n: u32) -> String {
    format!("{n:02}")
}

/// `.shade.*`, the logo, the newest file and the others (`variant-c-inicio`). A Wide window
/// sets the others in a row at the bottom right, beside the newest; Medium and Tall stack
/// them under it at the left. Tall, and a compact window whose cards would be too small for
/// their captions, list them in a column, each caption beside its picture.
fn start(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    newest: &Recent,
    others: &[Recent],
    measure: &mut Measure,
) {
    let (w, h) = (p.width, p.height);
    let stacked = p.class != Class::Wide;
    let listed = p.class == Class::Tall || (p.compact && p.v(CARD) < 120.0 * p.density());
    p.fill(0.0, 0.0, w, h, rgba(4, 5, 8, 0.16));
    let top = p.rect(0.0, 0.0, w, p.v(280.0));
    p.vignette(top, &[(0.0, 0.50), (1.0, 0.0)], FULL);
    let left = p.rect(0.0, 0.0, p.v(1560.0), h);
    p.vignette_in(
        left,
        GradientDir::Horizontal,
        &[(0.0, 0.66), (0.46, 0.34), (1.0, 0.0)],
        FULL,
    );
    // Stacked, the shade reaches up behind the newest file over the others.
    let shade = if stacked {
        h.min(p.v(860.0) + 0.5 * w)
    } else {
        p.v(860.0)
    };
    let bottom = p.rect(0.0, h - shade, w, h);
    p.vignette(
        bottom,
        &[(0.0, 0.0), (0.36, 0.28), (0.70, 0.70), (1.0, 0.92)],
        FULL,
    );
    // `.mark`: the 200 x 66 logo at (88, 58), at 84 %.
    logo(
        p,
        (p.v(77.33), p.v(46.99), 77.27),
        (p.v(159.02), p.v(103.13), 80.85),
        0.84,
    );
    home_settings_button(p, state);
    super::layout::window_controls(p, state, data);
    let top = (super::layout::window_controls_bottom(p) + p.f(24.0, 14.0))
        .max(p.header + p.f(24.0, 12.0));
    let edge = p.v(EDGE);
    super::layout::update_toast(
        p,
        state,
        data,
        super::layout::UpdateAnchor::TopRight {
            left: edge,
            right: w - edge,
            top,
        },
        measure,
    );
    let (card, card_height) = (p.v(CARD), p.v(162.0));
    let count = others.len() + 1;
    let (block_left, block_height) = if listed {
        let width = card + p.f(28.0, 8.0) + list_captions(p, others, measure);
        let gap = p.f(36.0, 8.0);
        let height = count as f32 * card_height + (count - 1) as f32 * gap;
        (
            if stacked {
                p.v(EDGE)
            } else {
                w - p.v(EDGE) - width
            },
            height,
        )
    } else {
        let width = count as f32 * card + (count - 1) as f32 * p.v(CARD_GAP);
        (
            if stacked {
                p.v(EDGE)
            } else {
                w - p.v(EDGE) - width
            },
            p.v(216.0),
        )
    };
    // `.col`: stacked, the newest file rises over the others and its 110 px margin.
    let lift = if stacked {
        p.v(15.0) + block_height + p.f(110.0, 24.0)
    } else {
        0.0
    };
    let right = if stacked {
        w - p.v(EDGE)
    } else {
        block_left - p.v(64.0)
    };
    hero(p, newest, right, lift, measure);
    if listed {
        list(p, others, block_left, h - p.v(75.0) - block_height, measure);
        return;
    }
    let mut x = block_left;
    for (i, recent) in others.iter().enumerate() {
        recent_picture(p, x, y(p, 1149.0), recent);
        caption(p, &recent.episode, x, y(p, ROW_BASELINE), card, measure);
        let rect = p.rect(x, y(p, 1149.0), x + card, y(p, 1365.0));
        p.hit(rect, 0.0, Action::OpenRecent(i + 1));
        x += p.v(CARD + CARD_GAP);
    }
    open_picture(p, x, y(p, 1148.0));
    open_caption(p, x, y(p, ROW_BASELINE), measure);
    let rect = p.rect(x, y(p, 1148.0), x + card, y(p, 1366.0));
    p.hit(rect, 0.0, Action::OpenPicker);
}

/// The widest caption of the list: the others and "Abrir O".
fn list_captions(p: &Page, others: &[Recent], measure: &mut Measure) -> f32 {
    let (number, rest) = caption_styles(p);
    let widest = others
        .iter()
        .map(|r| {
            let e = &r.episode;
            let name = e.serie.as_deref().or(e.titulo.as_deref()).unwrap_or("");
            match e.numero {
                Some(n) => {
                    measure(&number, &self::number(n), 0.0)
                        + p.f(14.0, 6.0)
                        + measure(&rest, name, 0.0)
                }
                None => measure(&number, name, 0.0),
            }
        })
        .fold(0.0, f32::max);
    widest.max(measure(&rest, Msg::Open.text(p.lang), 0.0) + p.v(14.0) + key_side(p))
}

/// The others in a column from `top`: each picture with its caption beside it, centered on
/// it, then "Abrir".
fn list(p: &mut Page, others: &[Recent], x: f32, top: f32, measure: &mut Measure) {
    let (card, card_height) = (p.v(CARD), p.v(162.0));
    let (gap, beside) = (p.f(36.0, 8.0), p.f(28.0, 8.0));
    let (number, _) = caption_styles(p);
    let room = p.width - p.v(EDGE) - (x + card + beside);
    let row_right = x + card + beside + list_captions(p, others, measure);
    let baseline = |top: f32| top + card_height / 2.0 + (ASCENT - 0.5) * number.size;
    let mut row_top = top;
    for (i, recent) in others.iter().enumerate() {
        recent_picture(p, x, row_top, recent);
        let text_x = x + card + beside;
        caption(p, &recent.episode, text_x, baseline(row_top), room, measure);
        let rect = p.rect(x, row_top, row_right, row_top + card_height);
        p.hit(rect, 0.0, Action::OpenRecent(i + 1));
        row_top += card_height + gap;
    }
    open_picture(p, x, row_top);
    open_caption(p, x + card + beside, baseline(row_top), measure);
    let rect = p.rect(x, row_top, row_right, row_top + card_height);
    p.hit(rect, 0.0, Action::OpenPicker);
}

/// `.hero`: number, "de N", series over the title, then play, the line and the time. Text
/// stops at `right`, where the row of recent files begins; `lift` raises it over the others.
fn hero(p: &mut Page, recent: &Recent, right: f32, lift: f32, measure: &mut Measure) {
    let y = |p: &Page, design: f32| y(p, design) - lift;
    let baseline = y(p, HERO_BASELINE);
    let mut x = p.v(EDGE);
    let e = &recent.episode;
    if let Some(n) = e.numero {
        let style = p
            .style_min(236.0, FLOOR_PRIMARY, 330.0, white(1.0))
            .opsz(72.0);
        let tracking = -0.035 * style.size;
        let text = number(n);
        let of_style = p.style(40.0, 400.0, white(SOFT));
        if let Some(prefix) = p.lang.episode_prefix() {
            p.text(of_style, prefix, x, baseline, 0.0);
            x += measure(&of_style, prefix, 0.0) + p.v(4.0);
        }
        p.text(style, &text, x, baseline, tracking);
        x += measure(&style, &text, tracking);
        if let Some(total) = recent.total {
            x += p.v(14.0);
            let style = of_style;
            let text = Msg::EpisodeOf.fill(p.lang, total);
            let advance = measure(&style, &text, 0.0);
            p.text(style, &text, x, baseline, 0.0);
            x += advance;
        }
        x += p.v(52.0);
    }
    let (series, title) = match (&e.serie, &e.titulo) {
        (Some(series), Some(title)) if e.numero.is_some() => (Some(series), title.as_str()),
        (Some(series), None) => (None, series.as_str()),
        (_, Some(title)) => (None, title.as_str()),
        (None, None) => (None, ""),
    };
    let room = right - x;
    let style = p
        .style_min(124.0, FLOOR_PRIMARY, 370.0, white(1.0))
        .opsz(72.0);
    if let Some(series) = series {
        let series_style = p.style(46.0, 500.0, white(1.0)).italic();
        let series = fit(series, &series_style, room, measure);
        // At the floors the series is larger than the title's scale: it keeps above it.
        let clear = baseline - ASCENT * style.size - (1.0 - ASCENT) * series_style.size - 1.0;
        p.text(series_style, &series, x, y(p, 1091.0).min(clear), 0.0);
    }
    let title = fit(title, &style, room, measure);
    p.text(style, &title, x, baseline, -0.012 * style.size);

    // `.go`: play, the 600 px line (no position dot), "01:04 / 23:17".
    let center = y(p, 1342.0);
    p.icon(icons::PLAY, p.v(86.0), center, 76.0, 3.0);
    if let Some(duration) = recent.duration.filter(|d| *d > 0.0) {
        let (left, line) = (p.v(192.0), p.v(600.0));
        let thick = p.f(5.0, 3.0);
        let (top, bottom) = (center - thick / 2.0, center + thick / 2.0);
        // White at 30 % over black at 40 %.
        p.fill(left, top, left + line, bottom, rgba(132, 132, 132, 0.58));
        let at = left + line * (recent.position / duration).clamp(0.0, 1.0) as f32;
        p.fill(left, top, at, bottom, white(1.0));
        let style = p.style_min(60.0, FLOOR_TIME, 380.0, white(1.0)).opsz(72.0);
        let elapsed = time_text(recent.position, Some(duration));
        let x = left + line + p.f(30.0, 8.0) + p.v(6.0);
        let advance = measure(&style, &elapsed, 0.0);
        p.text(style, &elapsed, x, y(p, ROW_BASELINE), 0.0);
        let style = p.style(32.0, 450.0, white(DIM));
        let total = format!("/ {}", time_text(duration, Some(duration)));
        p.text(
            style,
            &total,
            x + advance + p.f(12.0, 4.0),
            y(p, ROW_BASELINE),
            0.0,
        );
    }
    let rect = p.rect(p.v(86.0), y(p, 1040.0), right, y(p, 1384.0));
    p.hit(rect, 0.0, Action::Continue);
}

/// `.card .pic`: a dark picture `(x, top)` with the line of where the file was left.
fn recent_picture(p: &mut Page, x: f32, top: f32, recent: &Recent) {
    let bottom = top + p.v(162.0);
    let picture = p.rect(x, top, x + p.v(CARD), bottom);
    match &recent.picture {
        Some(frame) => p.picture(frame, picture, p.v(4.0)),
        None => p.shape(Shape::solid(picture, p.v(4.0), white(0.07))),
    }
    if let Some(duration) = recent.duration.filter(|d| *d > 0.0) {
        // `.rail`: white at 34 % over black at 55 %, along the picture's bottom.
        let top = bottom - p.f(5.0, 3.0);
        p.fill(x, top, x + p.v(CARD), bottom, rgba(123, 123, 123, 0.703));
        let at = x + p.v(CARD) * (recent.position / duration).clamp(0.0, 1.0) as f32;
        p.fill(x, top, at, bottom, white(1.0));
    }
}

/// The number's and the series' styles of a caption.
fn caption_styles(p: &Page) -> (TextStyle, TextStyle) {
    (
        p.style_min(34.0, FLOOR_PRIMARY, 400.0, white(1.0)),
        p.style_min(28.0, FLOOR_PRIMARY, 400.0, white(DIM)).italic(),
    )
}

/// `.cap`: "01 Ao Ashi", the number in 34 px and the series in italic 28 px, within `room`; a
/// file without a number shows its title.
fn caption(p: &mut Page, e: &Episode, x: f32, baseline: f32, room: f32, measure: &mut Measure) {
    let rest = e.serie.as_deref().or(e.titulo.as_deref()).unwrap_or("");
    let (style, series) = caption_styles(p);
    let Some(n) = e.numero else {
        let text = fit(rest, &style, room, measure);
        p.text(style, &text, x, baseline, 0.0);
        return;
    };
    let text = number(n);
    let advance = measure(&style, &text, 0.0);
    p.text(style, &text, x, baseline, 0.0);
    let gap = advance + p.f(14.0, 6.0);
    let rest = fit(rest, &series, room - gap, measure);
    p.text(series, &rest, x + gap, baseline, 0.0);
}

/// `.card.open .pic`: the folder on a faint square at `(x, top)`.
fn open_picture(p: &mut Page, x: f32, top: f32) {
    let picture = p.rect(x, top, x + p.v(CARD), top + p.v(162.0));
    p.shape(Shape::solid(picture, p.v(4.0), white(0.07)));
    let side = p.f(60.0, 20.0);
    p.icon_px(
        icons::FOLDER,
        x + (p.v(CARD) - side) / 2.0,
        top + p.v(81.0),
        side,
        3.0,
        white(DIM),
    );
}

/// `.card.open .cap`: "Abrir O".
fn open_caption(p: &mut Page, x: f32, baseline: f32, measure: &mut Measure) {
    let (_, style) = caption_styles(p);
    let style = TextStyle {
        italic: false,
        ..style
    };
    let open = Msg::Open.text(p.lang);
    let advance = measure(&style, open, 0.0);
    p.text(style, open, x, baseline, 0.0);
    key(
        p,
        x + advance + p.v(14.0),
        baseline - 0.75 * key_side(p),
        measure,
    );
}

/// The side of the key's square: 40 px, or more with its letter at the text floor.
fn key_side(p: &Page) -> f32 {
    p.v(40.0).max(p.f(26.0, 14.0) * 40.0 / 26.0)
}

/// `.key`: "O" on a 40 px rounded square whose top left is `(left, top)`.
fn key(p: &mut Page, left: f32, top: f32, measure: &mut Measure) {
    let side = key_side(p);
    let rect = p.rect(left, top, left + side, top + side);
    p.shape(Shape::solid(rect, p.f(6.0, 3.0), white(0.14)));
    let style = p.style(26.0, 400.0, white(1.0));
    let advance = measure(&style, "O", 0.0);
    p.text(
        style,
        "O",
        left + (side - advance) / 2.0,
        top + side * 0.65,
        0.0,
    );
}

/// `rpv-wordmark.svg`: the player frame in its 512-unit square at `icon` (left, top, side in
/// design pixels) and "rpv" in Newsreader 380 at `word` (pen, baseline, size in design
/// pixels), both at `alpha`.
fn logo(p: &mut Page, icon: (f32, f32, f32), word: (f32, f32, f32), alpha: f32) {
    let (left, top, side) = icon;
    // The mark is one picture: under the icon floor it scales whole, not icon by letters.
    let grow = (20.0 * p.density() / p.v(side)).max(1.0);
    let side_px = p.v(side) * grow;
    let center = top + side_px / 2.0;
    for (path, stroke, opacity) in [
        (icons::LOGO_REST, 2.25, 0.34),
        (icons::LOGO_FRAME, 2.25, 1.0),
        (icons::LOGO_HEAD, 5.25, 1.0),
        (icons::LOGO_PLAY, 2.0625, 1.0),
    ] {
        p.icon_px(path, left, center, side_px, stroke, white(alpha * opacity));
    }
    // Each letter at its pen position in the SVG (in em), which sets them looser than the
    // font's own spacing and kerning.
    let (x, baseline, size) = word;
    let style = TextStyle::new(p.v(size) * grow, 380.0, white(alpha)).opsz(72.0);
    let style = TextStyle {
        size: style.size.max(14.0 * p.density()),
        ..style
    };
    let x = left + (x - left) * grow;
    let baseline = top + (baseline - top) * grow;
    for (letter, at) in [("r", 0.0), ("p", 0.4035), ("v", 1.007)] {
        p.text(style, letter, x + style.size * at, baseline, 0.0);
    }
}

/// Subtle top-right `GEAR` button beside window controls on the start screen (no extra text).
fn home_settings_button(p: &mut Page, state: &UiState) {
    let (side, pad, step, outer) = super::layout::window_controls_metrics(p);
    let inset = (outer + pad) as f32;
    let close_x = (p.width - inset - side).floor();
    let center = inset + side / 2.0;
    let x = close_x - 3.0 * step - p.f(14.0, 8.0);
    let hit_rect = super::draw::Rect {
        x: x.round() as i32 - pad,
        y: (center - side / 2.0).round() as i32 - pad,
        w: side.round() as u32 + 2 * pad as u32,
        h: side.round() as u32 + 2 * pad as u32,
    };
    let alpha = if super::panels::hovered(state, hit_rect) {
        1.0
    } else {
        SOFT
    };
    p.icon_px(icons::GEAR, x, center, side, 3.0, white(alpha));
    p.hits.push(super::layout::HitRect {
        rect: hit_rect,
        action: Action::Settings,
    });
}

/// `variant-c-primeira`: nothing watched yet. The logo, the invitation to drop a file and
/// "Abrir arquivo O", centered on black.
fn first(p: &mut Page, state: &UiState, data: &UiData, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    p.fill(0.0, 0.0, w, h, super::draw::black(1.0));
    home_settings_button(p, state);
    super::layout::window_controls(p, state, data);
    let (cx, cy) = (w / 2.0, h / 2.0);
    // The 640 x 212 logo at (960, 476.4): positions from the page's center at (1280, 720).
    logo(
        p,
        (cx + p.v(925.84 - 1280.0), cy + p.v(441.55 - 720.0), 247.3),
        (cx + p.v(1187.29 - 1280.0), cy + p.v(621.21 - 720.0), 258.75),
        1.0,
    );
    let style = p.style(64.0, 380.0, white(1.0)).opsz(72.0);
    let tracking = p.v(-0.005 * 64.0);
    let text = Msg::DragHere.text(p.lang);
    let advance = measure(&style, text, tracking);
    p.text(style, text, cx - advance / 2.0, cy + p.v(114.4), tracking);
    // `.open`: folder, 18, "Abrir arquivo", 18 + 10, the key; centered as one row.
    let style = p.style(36.0, 400.0, white(DIM));
    let label = Msg::OpenFile.text(p.lang);
    let advance = measure(&style, label, 0.0);
    let side = p.f(46.0, 20.0);
    let row = side + p.v(18.0 + 28.0) + advance + key_side(p);
    let left = cx - row / 2.0;
    let center = cy + p.v(201.8);
    let folder = p.icon_px(icons::FOLDER, left, center, side, 3.0, white(DIM));
    let x = left + side + p.v(18.0);
    let baseline = cy + p.v(209.8) + (ASCENT - 0.5) * (style.size - p.v(36.0));
    p.text(style, label, x, baseline, 0.0);
    key(
        p,
        x + advance + p.v(28.0),
        center - key_side(p) / 2.0,
        measure,
    );
    let rect = p.rect(
        left,
        folder.y as f32,
        left + row,
        (folder.y + folder.h as i32) as f32,
    );
    p.hit(rect, 12.0, Action::OpenPicker);
    let open_bottom = folder.y as f32
        + folder.h as f32
        + p.v(12.0)
            .max((FLOOR_TARGET * p.density() - folder.h as f32) / 2.0);
    let pill_h = super::layout::update_toast_height(p);
    let center_y = (h - p.f(32.0, 8.0) - pill_h / 2.0)
        .max(open_bottom + pill_h / 2.0 + 4.0 * p.density())
        .min(h - pill_h / 2.0 - 2.0 * p.density());
    let edge = p.v(EDGE);
    super::layout::update_toast(
        p,
        state,
        data,
        super::layout::UpdateAnchor::BottomCenter {
            left: edge,
            right: w - edge,
            center_y,
        },
        measure,
    );
}

/// `variant-c-arraste`: a file dragged over the window. Deep shade, a white frame 40 px in,
/// play, "Solte para assistir" and the file's episode once its name is known.
pub(super) fn drop_screen(p: &mut Page, file: Option<&Episode>, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    p.fill(0.0, 0.0, w, h, rgba(4, 5, 8, 0.86));
    let (inset, inner) = (p.v(40.0), p.v(44.0));
    p.fill(inset, inset, w - inset, inner, white(1.0));
    p.fill(inset, h - inner, w - inset, h - inset, white(1.0));
    p.fill(inset, inset, inner, h - inset, white(1.0));
    p.fill(w - inner, inset, w - inset, h - inset, white(1.0));
    // `.drop`, centered: 378 px tall with the file's row, 300 without.
    let (cx, block) = (w / 2.0, if file.is_some() { 378.0 } else { 300.0 });
    let top = h / 2.0 - p.v(block / 2.0);
    p.icon(icons::PLAY, cx - p.v(59.0), top + p.v(66.0), 132.0, 1.6);
    let style = p.style(112.0, 370.0, white(1.0)).opsz(72.0);
    let tracking = p.v(-0.012 * 112.0);
    let text = Msg::DropToWatch.text(p.lang);
    let advance = measure(&style, text, tracking);
    p.text(style, text, cx - advance / 2.0, top + p.v(270.0), tracking);
    let Some(e) = file else {
        return;
    };
    let baseline = top + p.v(366.0);
    let rest = e.serie.as_deref().or(e.titulo.as_deref()).unwrap_or("");
    let style = p.style(44.0, 400.0, white(1.0));
    let room = w - p.v(2.0 * 160.0);
    let Some(n) = e.numero else {
        let text = fit(rest, &style, room, measure);
        let advance = measure(&style, &text, 0.0);
        p.text(style, &text, cx - advance / 2.0, baseline, 0.0);
        return;
    };
    let text = number(n);
    let first = measure(&style, &text, 0.0) + p.v(16.0);
    let second = p.style(40.0, 400.0, white(DIM)).italic();
    let rest = fit(rest, &second, room - first, measure);
    let row = first + measure(&second, &rest, 0.0);
    let x = cx - row / 2.0;
    p.text(style, &text, x, baseline, 0.0);
    p.text(second, &rest, x + first, baseline, 0.0);
}

#[cfg(test)]
mod tests {
    use super::super::data::{UiData, UpdateUi};
    use super::super::draw::TextStyle;
    use super::super::layout::{DrawItem, hit, layout};
    use super::*;

    /// Every character 0.5 em wide, as in the controls' tests.
    fn fixed(style: &TextStyle, text: &str, tracking: f32) -> f32 {
        text.chars().count() as f32 * (style.size * 0.5 + tracking)
    }

    fn home(screen: crate::ui::Screen) -> UiData {
        screen.fixture((2560, 1440)).unwrap().1
    }

    fn texts(items: &[DrawItem]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|i| match i {
                DrawItem::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_start_screen_continues_opens_recent_files_and_the_picker() {
        let data = home(crate::ui::Screen::Inicio);
        for (width, height) in [(2560, 1440), (1920, 1080), (3840, 2160)] {
            let (_, hits) = layout(&Default::default(), &data, (width, height), &mut fixed);
            let s = height as f32 / 1440.0;
            let row = |design: f32| height as f32 - (1440.0 - design) * s;
            let at = |x: f32, y: f32| hit(&hits, x, row(y)).map(|h| h.action);
            // Play, the number and the title continue the newest file.
            assert_eq!(at(124.0 * s, 1342.0), Some(Action::Continue));
            assert_eq!(at(200.0 * s, 1150.0), Some(Action::Continue));
            // The cards, anchored to the right edge: Ao Ashi, Black Clover, "Abrir".
            let right = width as f32 - 96.0 * s;
            let card = |n: f32| right - (288.0 * (3.0 - n) + 36.0 * (2.0 - n) - 144.0) * s;
            assert_eq!(at(card(0.0), 1230.0), Some(Action::OpenRecent(1)));
            assert_eq!(at(card(1.0), 1230.0), Some(Action::OpenRecent(2)));
            assert_eq!(at(card(2.0), 1230.0), Some(Action::OpenPicker));
            assert_eq!(hit(&hits, width as f32 / 2.0, 300.0 * s), None);
        }
        // Every shape of window: the four areas apart, inside it, all the words drawn. The
        // 1253 x 1398 one is the player tiled beside the file manager on a 2560 x 1440 screen.
        for (width, height) in [
            (640, 360),
            (480, 270),
            (1280, 720),
            (1280, 1024),
            (1253, 1398),
            (1280, 1440),
            (1080, 1920),
            (3440, 1440),
        ] {
            let (items, hits) = layout(&Default::default(), &data, (width, height), &mut fixed);
            let area = |action| {
                hits.iter()
                    .find(|h| h.action == action)
                    .map(|h| h.rect)
                    .unwrap_or_else(|| panic!("{action:?} at {width}x{height}"))
            };
            let areas = [
                area(Action::Continue),
                area(Action::OpenRecent(1)),
                area(Action::OpenRecent(2)),
                area(Action::OpenPicker),
                area(Action::Minimize),
                area(Action::Maximize),
                area(Action::Close),
            ];
            for (i, a) in areas.iter().enumerate() {
                assert!(
                    a.x >= 0
                        && a.y >= 0
                        && a.x + a.w as i32 <= width as i32
                        && a.y + a.h as i32 <= height as i32,
                    "{i} {a:?} out of {width}x{height}"
                );
                for b in &areas[i + 1..] {
                    let apart = a.x + a.w as i32 <= b.x
                        || b.x + b.w as i32 <= a.x
                        || a.y + a.h as i32 <= b.y
                        || b.y + b.h as i32 <= a.y;
                    assert!(apart, "{a:?} over {b:?} at {width}x{height}");
                }
            }
            let words = texts(&items);
            for word in [
                "r",
                "p",
                "v",
                "18",
                "de 24",
                "Bokurano",
                "Realidade",
                "01:04",
                "/ 23:17",
                "01",
                "Ao Ashi",
                "03",
                "Black Clover",
                "Abrir",
                "O",
            ] {
                assert!(words.contains(&word), "{word} at {width}x{height}");
            }
        }
    }

    #[test]
    fn without_a_length_the_line_and_the_time_wait_for_it() {
        let mut data = home(crate::ui::Screen::Inicio);
        let home = data.home.as_mut().unwrap();
        home.recents[0].duration = None;
        home.recents.truncate(1);
        let (items, hits) = layout(&Default::default(), &data, (2560, 1440), &mut fixed);
        let words = texts(&items);
        assert!(!words.contains(&"01:04") && words.contains(&"Realidade"));
        // Only "Abrir" is left at the right, at the edge.
        assert_eq!(
            hit(&hits, 2464.0 - 144.0, 1230.0).map(|h| h.action),
            Some(Action::OpenPicker)
        );
        // Where the other files were, the newest one's area reaches on.
        assert_eq!(
            hit(&hits, 1852.0 + 144.0, 1230.0).map(|h| h.action),
            Some(Action::Continue)
        );
    }

    #[test]
    fn the_first_screen_asks_for_a_file_and_opens_the_picker() {
        let data = home(crate::ui::Screen::Primeira);
        let (items, hits) = layout(&Default::default(), &data, (2560, 1440), &mut fixed);
        let words = texts(&items);
        assert!(words.contains(&"Arraste um vídeo ou uma pasta para cá"));
        assert!(words.contains(&"Abrir arquivo") && words.contains(&"v"));
        assert_eq!(
            hit(&hits, 1280.0, 921.8).map(|h| h.action),
            Some(Action::OpenPicker)
        );
        assert_eq!(
            hit(&hits, 2560.0 - 14.0 - 20.0 - 120.0, 14.0 + 20.0).map(|h| h.action),
            Some(Action::Minimize)
        );
        assert_eq!(
            hit(&hits, 2560.0 - 14.0 - 20.0 - 60.0, 14.0 + 20.0).map(|h| h.action),
            Some(Action::Maximize)
        );
        assert_eq!(
            hit(&hits, 2560.0 - 14.0 - 20.0, 14.0 + 20.0).map(|h| h.action),
            Some(Action::Close)
        );
        assert_eq!(hit(&hits, 1280.0, 300.0), None);
        // Black first: nothing of a picture behind shows through.
        assert!(
            matches!(&items[0], DrawItem::Shape(s) if s.color_a == super::super::draw::black(1.0))
        );
    }

    #[test]
    fn update_banner_fits_both_start_screens_without_overlapping() {
        for screen in [
            (480, 270),
            (640, 360),
            (1280, 720),
            (1080, 1920),
            (2560, 1440),
            (3440, 1440),
        ] {
            for scr in [crate::ui::Screen::Inicio, crate::ui::Screen::Primeira] {
                let mut data = home(scr);
                data.version = Some("2026.12.2".into());
                data.update = UpdateUi::Available("2026.12.9".into());
                let (_, hits) = layout(&Default::default(), &data, screen, &mut fixed);
                assert_eq!(
                    hits.iter()
                        .filter(|h| h.action == Action::UpdateApply)
                        .count(),
                    1,
                    "expected 1 UpdateApply on {scr:?} at {screen:?}"
                );
                assert_eq!(
                    hits.iter()
                        .filter(|h| h.action == Action::UpdateDismiss)
                        .count(),
                    1,
                    "expected 1 UpdateDismiss on {scr:?} at {screen:?}"
                );
                for action in [Action::UpdateApply, Action::UpdateDismiss] {
                    let up = hits
                        .iter()
                        .find(|h| h.action == action)
                        .unwrap_or_else(|| panic!("missing {action:?} on {scr:?} at {screen:?}"))
                        .rect;
                    assert!(
                        up.x >= 0
                            && up.y >= 0
                            && up.x + up.w as i32 <= screen.0 as i32
                            && up.y + up.h as i32 <= screen.1 as i32,
                        "{up:?} out of {screen:?}"
                    );
                    for other in &hits {
                        if other.action == action {
                            continue;
                        }
                        let b = other.rect;
                        let apart = up.x + up.w as i32 <= b.x
                            || b.x + b.w as i32 <= up.x
                            || up.y + up.h as i32 <= b.y
                            || b.y + b.h as i32 <= up.y;
                        assert!(
                            apart,
                            "{action:?} ({up:?}) overlapped {:?} ({b:?}) at {screen:?}",
                            other.action
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_dragged_file_replaces_the_screen_with_the_drop_target() {
        let data = home(crate::ui::Screen::Arraste);
        let (items, hits) = layout(&Default::default(), &data, (2560, 1440), &mut fixed);
        assert_eq!(texts(&items), ["Solte para assistir", "02", "Ao Ashi"]);
        assert!(hits.is_empty());
        let mut unknown = data.clone();
        unknown.dragging = Some(None);
        let (items, _) = layout(&Default::default(), &unknown, (2560, 1440), &mut fixed);
        assert_eq!(texts(&items), ["Solte para assistir"]);
    }

    #[test]
    fn a_film_without_a_number_shows_its_title() {
        let mut data = home(crate::ui::Screen::Inicio);
        let recents = &mut data.home.as_mut().unwrap().recents;
        recents[0].episode = Episode {
            serie: None,
            numero: None,
            titulo: Some("Blade Runner 2049".into()),
        };
        recents[1].episode = recents[0].episode.clone();
        let (items, _) = layout(&Default::default(), &data, (2560, 1440), &mut fixed);
        let words = texts(&items);
        assert!(!words.contains(&"de 24"));
        assert_eq!(words.iter().filter(|w| w.starts_with("Blade")).count(), 2);
    }

    #[test]
    fn start_screens_expose_subtle_gear_button_without_extra_text_and_open_settings() {
        for screen in [crate::ui::Screen::Primeira, crate::ui::Screen::Inicio] {
            let mut data = home(screen);
            let (_, hits) = layout(&Default::default(), &data, (1920, 1080), &mut fixed);
            let gear = hits
                .iter()
                .find(|h| h.action == Action::Settings)
                .expect("home screen should expose GEAR Action::Settings");
            let minimize = hits
                .iter()
                .find(|h| h.action == Action::Minimize)
                .expect("minimize button");
            assert!(
                gear.rect.x + gear.rect.w as i32 <= minimize.rect.x,
                "gear must sit left of minimize without overlapping"
            );

            // Opening Panel::Settings on Home draws the settings panel and a ClosePanel backdrop.
            let mut state = UiState::default();
            state.toggle(crate::ui::Panel::Settings);
            data.settings = Some(crate::ui::SettingsView::new(
                &crate::settings::Settings::default(),
                &[],
                crate::ui::UiLang::Pt,
            ));
            let (_, open_hits) = layout(&state, &data, (1920, 1080), &mut fixed);
            assert!(open_hits.iter().any(|h| h.action == Action::ClosePanel));
            assert!(
                open_hits
                    .iter()
                    .any(|h| matches!(h.action, Action::Setting(..)))
            );
        }
    }
}
