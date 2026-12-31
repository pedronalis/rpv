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
use super::draw::{GradientDir, Rect, Shape, TextStyle, rgba, white};
use super::episode::Episode;
use super::icons;
use super::layout::{
    ASCENT, Action, Class, DIM, FLOOR_PRIMARY, FLOOR_TARGET, FLOOR_TEXT, FLOOR_TIME, HitRect,
    Measure, PILL, PILL_BORDER, Page, SOFT, fit, open_mark, pill, pill_baseline, window_controls,
    window_controls_metrics, wrap_lines,
};
use super::text::Msg;

/// A gradient over the whole breadth of its rectangle.
const FULL: &[(f32, f32)] = &[(0.0, 1.0), (1.0, 1.0)];
/// The baseline the number, "de 24", the series and the title share (`align-items: last
/// baseline`).
const HERO_BASELINE: f32 = 1200.0;
/// Baseline of the time and of the captions under the recent files.
const ROW_BASELINE: f32 = 1358.0;
const CARD: f32 = 288.0;
const CARD_GAP: f32 = 36.0;
const EDGE: f32 = 96.0;

/// Screen row of the mockup's row `design`, counted from the screen's bottom: the same as
/// `p.v(design)` on a 16:9 screen.
fn y(p: &Page, design: f32) -> f32 {
    p.height - p.v(1440.0 - design)
}

/// The start screen over the picture of the newest unfinished file, or the first one. Under an
/// open `panel` only the logo and the buttons stay.
pub(super) fn layout(
    p: &mut Page,
    state: &UiState,
    data: &UiData,
    home: &HomeView,
    panel: bool,
    measure: &mut Measure,
) {
    if panel {
        let (w, h) = (p.width, p.height);
        let under_subtitles = super::layout::subtitle_preview_open(p, state);
        if home.recents.is_empty() {
            let mut bg = Shape::solid(p.rect(0.0, 0.0, w, h), 0.0, super::draw::black(1.0));
            if under_subtitles {
                bg.flags = super::draw::SHAPE_SHADE;
            }
            p.shape(bg);
        }
        p.set_layer(super::draw::LAYER_PANEL);
        super::layout::panel_dim(p, under_subtitles);
        let top = p.rect(0.0, 0.0, w, p.v(220.0));
        p.vignette(top, &[(0.0, 0.50), (1.0, 0.0)], FULL);
        chrome(p, state, data);
        return;
    }
    match home.recents.split_first() {
        Some((newest, others)) => start(p, state, data, newest, others, measure),
        None => first(p, state, data, measure),
    }
}

/// The logo and the buttons of the top row, on one line with the window's.
fn chrome(p: &mut Page, state: &UiState, data: &UiData) {
    let (_, _, _, (_, center)) = window_controls_metrics(p);
    // The frame starts 0.1877 into its square: its ink stands on the margin.
    let left = p.v(EDGE) - 0.1877 * p.f(77.27, 20.0);
    logo(p, left, center, 77.27, 0.92);
    home_settings_button(p, state);
    window_controls(p, state, data);
}

/// Episode number as the mockups set it: two digits at least.
pub(super) fn number(n: u32) -> String {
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
    let listed = uses_list(p);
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
    chrome(p, state, data);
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
    let (block_width, block_height) = if listed {
        // Keep at least half of a compact wide window for the current file.
        // Use the same bounded width for captions and their click targets.
        let room = if stacked {
            w - 2.0 * edge
        } else {
            w / 2.0 - edge - p.v(64.0)
        };
        let width = card + p.f(28.0, 8.0) + list_captions(p, others, measure);
        let gap = p.f(36.0, 8.0);
        let height = count as f32 * card_height + (count - 1) as f32 * gap;
        (width.min(room), height)
    } else {
        let width = count as f32 * card + (count - 1) as f32 * p.v(CARD_GAP);
        (width, p.v(216.0))
    };
    let block_left = if stacked {
        edge
    } else {
        w - edge - block_width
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
        list(
            p,
            others,
            block_left,
            h - p.v(75.0) - block_height,
            block_width,
            measure,
        );
        return;
    }
    let mut x = block_left;
    for (i, recent) in others.iter().enumerate() {
        recent_picture(p, x, y(p, 1149.0), recent, measure);
        caption(p, &recent.episode, x, y(p, ROW_BASELINE), card, measure);
        let rect = p.rect(x, y(p, 1149.0), x + card, y(p, 1400.0));
        p.hit(rect, 0.0, Action::OpenRecent(i + 1));
        x += p.v(CARD + CARD_GAP);
    }
    open_picture(p, x, y(p, 1149.0));
    open_caption(p, x, y(p, ROW_BASELINE), card, measure);
    let rect = p.rect(x, y(p, 1149.0), x + card, y(p, 1400.0));
    p.hit(rect, 0.0, Action::OpenPicker);
}

fn uses_list(p: &Page) -> bool {
    p.class == Class::Tall || (p.compact && p.v(CARD) < 120.0 * p.density())
}

/// The widest caption of the list: the others and "Abrir Ctrl+O".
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
    let open = measure(&open_style(p), Msg::Open.text(p.lang), 0.0);
    widest.max(open + p.v(14.0) + key_width(p, measure))
}

/// The others in a column from `top`: each picture with its caption beside it, centered on
/// it, then "Abrir".
fn list(p: &mut Page, others: &[Recent], x: f32, top: f32, width: f32, measure: &mut Measure) {
    let (card, card_height) = (p.v(CARD), p.v(162.0));
    let (gap, beside) = (p.f(36.0, 8.0), p.f(28.0, 8.0));
    let (number, _) = caption_styles(p);
    let room = width - (card + beside);
    let row_right = x + width;
    let baseline = |top: f32| top + card_height / 2.0 + (ASCENT - 0.5) * number.size;
    let mut row_top = top;
    for (i, recent) in others.iter().enumerate() {
        recent_picture(p, x, row_top, recent, measure);
        let text_x = x + card + beside;
        caption(p, &recent.episode, text_x, baseline(row_top), room, measure);
        let rect = p.rect(x, row_top, row_right, row_top + card_height);
        p.hit(rect, 0.0, Action::OpenRecent(i + 1));
        row_top += card_height + gap;
    }
    open_picture(p, x, row_top);
    open_caption(p, x + card + beside, baseline(row_top), room, measure);
    let rect = p.rect(x, row_top, row_right, row_top + card_height);
    p.hit(rect, 0.0, Action::OpenPicker);
}

/// `.hero`: number, "de N", series over the title, then play, the line and the time. Text
/// stops at `right`, where the row of recent files begins; `lift` raises it over the others.
fn hero(p: &mut Page, recent: &Recent, right: f32, lift: f32, measure: &mut Measure) {
    let y = |p: &Page, design: f32| y(p, design) - lift;
    // The clock stops shrinking at its text floor. Leave room for the
    // episode number's descent when a long timestamp reaches underneath it.
    let baseline = if recent.duration.is_some_and(|d| d > 0.0) && recent.episode.numero.is_some() {
        let clock_top = y(p, ROW_BASELINE) - ASCENT * p.f(60.0, FLOOR_TIME);
        y(p, HERO_BASELINE).min(clock_top - (1.0 - ASCENT) * p.f(236.0, FLOOR_PRIMARY) - 1.0)
    } else {
        y(p, HERO_BASELINE)
    };
    // The zero of the big number starts 8 px into its advance: its ink stands on the margin.
    let mut x = p.v(EDGE - 8.0);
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
    let mut style = p
        .style_min(124.0, FLOOR_PRIMARY, 370.0, white(1.0))
        .opsz(72.0);
    let mut tracking = -0.012 * style.size;
    let lines = if measure(&style, title, tracking) <= room {
        vec![title.to_owned()]
    } else {
        style.size = p.f(88.0, FLOOR_PRIMARY);
        tracking = 0.0;
        two_lines(title, &style, &style, room, measure)
    };
    let step = p.v(100.0).max(1.14 * style.size);
    let first = baseline - (lines.len() - 1) as f32 * step;
    let badge = recent
        .up_next
        .then(|| {
            let style = p.style_min(22.0, 14.0, 500.0, white(1.0));
            let width = measure(&style, Msg::UpNext.text(p.lang), 0.0) + 2.0 * p.f(14.0, 8.0);
            (style, width)
        })
        .filter(|&(_, width)| width <= room);
    if let Some(series) = series {
        let series_style = p.style(46.0, 500.0, white(1.0)).italic();
        let gap = p.f(20.0, 8.0);
        let badge =
            badge.filter(|&(_, width)| width + gap + measure(&series_style, "…", 0.0) <= room);
        let reserved = badge.map_or(0.0, |(_, width)| width + gap);
        let series = fit(series, &series_style, room - reserved, measure);
        // At the floors the series is larger than the title's scale: it keeps above it.
        let clear = first - ASCENT * style.size - (1.0 - ASCENT) * series_style.size - 1.0;
        let series_y = y(p, 1091.0).min(clear);
        p.text(series_style, &series, x, series_y, 0.0);
        if let Some((badge_style, width)) = badge {
            let sw = measure(&series_style, &series, 0.0);
            up_next_badge(
                p,
                x + sw + gap,
                series_y - 0.36 * series_style.size,
                badge_style,
                width,
            );
        }
    } else if let Some((badge_style, width)) = badge {
        let clear = first - ASCENT * style.size - p.f(26.0, 14.0);
        up_next_badge(p, x, clear, badge_style, width);
    }
    for (i, line) in lines.iter().enumerate() {
        p.text(style, line, x, first + i as f32 * step, tracking);
    }

    // `.go`: play, the 600 px line (no position dot), "01:04 / 23:17".
    let center = y(p, 1342.0);
    p.icon(icons::PLAY, p.v(75.5), center, 76.0, 3.0);
    if let Some(duration) = recent.duration.filter(|d| *d > 0.0) {
        // The time has a logical font-size floor. Shorten the rail first so
        // both timestamps stay inside the continue target at high DPI.
        let style = p.style_min(60.0, FLOOR_TIME, 380.0, white(1.0)).opsz(72.0);
        let elapsed = time_text(recent.position, Some(duration));
        let total_style = p.style(32.0, 450.0, white(DIM));
        let total = format!("/ {}", time_text(duration, Some(duration)));
        let advance = measure(&style, &elapsed, 0.0) + p.f(14.0, 4.0);
        let times = advance + measure(&total_style, &total, 0.0);
        let left = p.v(192.0);
        let gap = p.f(40.0, 10.0);
        let line = (right - left - gap - times).clamp(0.0, p.v(600.0));
        let thick = p.f(5.0, 3.0);
        let (top, bottom) = (center - thick / 2.0, center + thick / 2.0);
        // White at 30 % over black at 40 %.
        p.fill(left, top, left + line, bottom, rgba(132, 132, 132, 0.58));
        let at = left + line * (recent.position / duration).clamp(0.0, 1.0) as f32;
        p.fill(left, top, at, bottom, white(1.0));
        let x = left + line + gap;
        p.text(style, &elapsed, x, y(p, ROW_BASELINE), 0.0);
        p.text(total_style, &total, x + advance, y(p, ROW_BASELINE), 0.0);
    }
    let top = y(p, 1040.0).min(first - style.size);
    let rect = p.rect(p.v(75.5), top, right, y(p, 1384.0));
    p.hit(rect, 0.0, Action::Continue);
}

/// Use the same measured width that the title reserved for the pill.
fn up_next_badge(p: &mut Page, left: f32, center_y: f32, style: TextStyle, w: f32) {
    let text = Msg::UpNext.text(p.lang);
    let pad_x = p.f(14.0, 8.0);
    let h = p.f(34.0, 22.0);
    let rect = p.rect(left, center_y - h / 2.0, left + w, center_y + h / 2.0);
    pill(p, rect, h / 2.0, PILL, PILL_BORDER);
    let baseline = pill_baseline(center_y, style.size);
    p.text(style, text, left + pad_x, baseline, 0.0);
}

/// `.card .pic`: a dark picture `(x, top)` with the line of where the file was left.
fn recent_picture(p: &mut Page, x: f32, top: f32, recent: &Recent, measure: &mut Measure) {
    let bottom = top + p.v(162.0);
    let picture = p.rect(x, top, x + p.v(CARD), bottom);
    match &recent.picture {
        Some(frame) => p.picture(frame, picture, p.v(4.0)),
        None => p.shape(Shape::solid(picture, p.v(4.0), white(0.07))),
    }
    if recent.up_next {
        let inset = p.f(10.0, 6.0);
        let h = p.f(34.0, 22.0);
        let badge_cy = top + inset + h / 2.0;
        let label = Msg::UpNext.text(p.lang);
        let st = p.style_min(20.0, 14.0, 500.0, white(1.0));
        let pad_x = p.f(12.0, 6.0);
        let bw = measure(&st, label, 0.0) + 2.0 * pad_x;
        if bw + 2.0 * inset <= p.v(CARD) {
            let left = x + inset;
            let rect = p.rect(left, badge_cy - h / 2.0, left + bw, badge_cy + h / 2.0);
            pill(p, rect, h / 2.0, PILL, PILL_BORDER);
            let baseline = pill_baseline(badge_cy, st.size);
            p.text(st, label, left + pad_x, baseline, 0.0);
        }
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
        p.style_min(34.0, FLOOR_PRIMARY, 400.0, white(0.9)),
        p.style_min(28.0, FLOOR_PRIMARY, 400.0, white(DIM)).italic(),
    )
}

/// `text` over two lines: broken at its " - ", which the break replaces, or between words.
fn two_lines(
    text: &str,
    first: &TextStyle,
    second: &TextStyle,
    room: f32,
    measure: &mut Measure,
) -> Vec<String> {
    match text.split_once(" - ") {
        Some((name, rest)) if measure(first, name, 0.0) <= room => {
            vec![name.to_owned(), fit(rest, second, room, measure)]
        }
        _ => wrap_lines(text, first, room, 2, measure),
    }
}

/// `.cap`: "01 Ao Ashi", the number in 34 px and the series in italic 28 px, within `room`,
/// over two lines when it is longer; a file without a number shows its title.
fn caption(p: &mut Page, e: &Episode, x: f32, baseline: f32, room: f32, measure: &mut Measure) {
    let rest = e.serie.as_deref().or(e.titulo.as_deref()).unwrap_or("");
    let (style, series) = caption_styles(p);
    let second = p.style(24.0, 400.0, white(SOFT)).italic();
    let number = e.numero.map(number);
    let (first, gap) = match &number {
        Some(text) => (series, measure(&style, text, 0.0) + p.f(14.0, 6.0)),
        None => (style, 0.0),
    };
    let room = room - gap;
    let down = p.f(32.0, 18.0);
    let listed = uses_list(p);
    // Adding and subtracting the thumbnail and gap can lose a fraction
    // of a pixel. Do not wrap the widest caption as the window moves by 1 px.
    let overflow = measure(&first, rest, 0.0) > room + 0.5;
    // Beside a thumbnail, center the whole caption, including the number.
    // On the shortest rows a second line would reach the next click target.
    let lines = (overflow && (!listed || style.size + down <= p.v(162.0)))
        .then(|| two_lines(rest, &first, &second, room, measure));
    let baseline = if listed && lines.as_ref().is_some_and(|lines| lines.len() == 2) {
        baseline - down / 2.0
    } else {
        baseline
    };
    if let Some(text) = &number {
        p.text(style, text, x, baseline, 0.0);
    }
    if let Some(lines) = lines {
        for (line, (style, dy)) in lines.iter().zip([(first, 0.0), (second, down)]) {
            p.text(style, line, x + gap, baseline + dy, 0.0);
        }
    } else if overflow {
        let line = fit(rest, &first, room, measure);
        p.text(first, &line, x + gap, baseline, 0.0);
    } else {
        p.text(first, rest, x + gap, baseline, 0.0);
    }
}

/// `.card.open .pic`: the folder on a faint square at `(x, top)`.
fn open_picture(p: &mut Page, x: f32, top: f32) {
    let picture = p.rect(x, top, x + p.v(CARD), top + p.v(162.0));
    p.shape(Shape::solid(picture, p.v(4.0), white(0.07)));
    let side = p.f(52.0, 20.0);
    p.icon_px(
        icons::FOLDER,
        x + (p.v(CARD) - side) / 2.0,
        top + p.v(81.0),
        side,
        3.0,
        white(DIM),
    );
}

/// `.card.open .cap`: "Abrir Ctrl+O".
fn open_caption(p: &mut Page, x: f32, baseline: f32, room: f32, measure: &mut Measure) {
    let style = open_style(p);
    let open = Msg::Open.text(p.lang);
    let advance = measure(&style, open, 0.0);
    p.text(style, open, x, baseline, 0.0);
    if advance + p.v(14.0) + key_width(p, measure) > room + 0.5 {
        return;
    }
    key(
        p,
        x + advance + p.v(14.0),
        baseline - KEY_BASELINE * key_side(p),
        measure,
    );
}

fn open_style(p: &Page) -> TextStyle {
    p.style_min(30.0, FLOOR_PRIMARY, 400.0, white(DIM))
}

/// The key that opens a file, here and over a video; the `O` alone pins the controls.
const KEY: &str = "Ctrl+O";

/// Where the key's word stands in its cap, from the top.
const KEY_BASELINE: f32 = 0.737;

fn key_style(p: &Page) -> TextStyle {
    p.style(26.0, 400.0, white(0.9))
}

/// The cap's height: 38 px, or more with its word at the text floor.
fn key_side(p: &Page) -> f32 {
    p.v(38.0).max(p.f(26.0, FLOOR_TEXT) * 38.0 / 26.0)
}

/// The cap's width: its word with the air a single letter has.
fn key_width(p: &Page, measure: &mut Measure) -> f32 {
    measure(&key_style(p), KEY, 0.0) + 0.6 * key_side(p)
}

/// `.key`: [`KEY`] on a rounded cap whose top left is `(left, top)`.
fn key(p: &mut Page, left: f32, top: f32, measure: &mut Measure) {
    let (width, side) = (key_width(p, measure), key_side(p));
    let rect = p.rect(left, top, left + width, top + side);
    p.shape(Shape::solid(rect, p.f(6.0, 3.0), white(0.14)));
    p.text(
        key_style(p),
        KEY,
        left + 0.3 * side,
        top + side * KEY_BASELINE,
        0.0,
    );
}

/// `rpv-wordmark.svg`: the player frame in its 512-unit square of `side` design pixels and
/// "rpv" in Newsreader 380 beside it, both at `alpha`. One picture: under the icon floor it
/// scales whole.
fn logo(p: &mut Page, left: f32, center: f32, side: f32, alpha: f32) {
    let side = p.f(side, 20.0);
    for (path, stroke, opacity) in [
        (icons::LOGO_REST, 2.25, 0.34),
        (icons::LOGO_FRAME, 2.25, 1.0),
        (icons::LOGO_HEAD, 5.25, 1.0),
        (icons::LOGO_PLAY, 2.0625, 1.0),
    ] {
        p.icon_px(path, left, center, side, stroke, white(alpha * opacity));
    }
    // Each letter at its pen position in the SVG (in em), which sets them looser than the
    // font's own spacing and kerning.
    let size = (1.0463 * side).max(FLOOR_TEXT * p.density());
    let style = TextStyle::new(size, 380.0, white(alpha)).opsz(72.0);
    for (letter, at) in [("r", 0.0), ("p", 0.4035), ("v", 1.007)] {
        let x = left + 1.057 * side + size * at;
        p.text(style, letter, x, center + 0.2272 * side, 0.0);
    }
}

/// The gear beside the window's buttons, past a hairline; marked while a panel is open.
fn home_settings_button(p: &mut Page, state: &UiState) {
    let (side, pad, step, (close, center)) = window_controls_metrics(p);
    let (gap, rule) = if p.class == Class::Wide {
        (p.f(36.0, 14.0), p.f(46.0, 22.0))
    } else {
        (p.f(24.0, 14.0), p.f(37.0, 22.0))
    };
    let cx = close - 3.0 * step - gap;
    let (x, half) = ((cx + rule).round(), (p.v(34.0) / 2.0).round());
    let thick = p.density().max(1.0);
    p.fill(x, center - half, x + thick, center + half, white(0.24));
    let icon = p.rect(
        cx - side / 2.0,
        center - side / 2.0,
        cx + side / 2.0,
        center + side / 2.0,
    );
    let rect = Rect {
        x: icon.x - pad,
        y: icon.y - pad,
        w: icon.w + 2 * pad as u32,
        h: icon.h + 2 * pad as u32,
    };
    let open = state.panel == super::data::Panel::Settings;
    let alpha = if open || super::panels::hovered(state, rect) {
        1.0
    } else {
        DIM
    };
    p.icon_px(
        icons::GEAR,
        cx - side / 2.0,
        center,
        side,
        3.2,
        white(alpha),
    );
    if open {
        open_mark(p, cx, center, side);
    }
    p.hits.push(HitRect {
        rect,
        action: Action::Settings,
    });
}

/// `variant-c-primeira`: nothing watched yet. The logo, the invitation to drop a file and
/// "Abrir arquivo Ctrl+O", centered on black.
fn first(p: &mut Page, state: &UiState, data: &UiData, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    p.fill(0.0, 0.0, w, h, super::draw::black(1.0));
    home_settings_button(p, state);
    window_controls(p, state, data);
    let (cx, cy) = (w / 2.0, h / 2.0);
    // The 640 x 212 logo at (960, 476.4): positions from the page's center at (1280, 720).
    logo(
        p,
        cx + p.v(925.84 - 1280.0),
        cy + p.v(565.2 - 720.0),
        247.3,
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
    let row = side + p.v(18.0 + 28.0) + advance + key_width(p, measure);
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
                "Ctrl+O",
            ] {
                assert!(words.contains(&word), "{word} at {width}x{height}");
            }
        }
    }

    #[test]
    fn compact_home_keeps_a_short_title_beside_long_recent_names() {
        let mut data = home(crate::ui::Screen::Inicio);
        data.scale_factor = 1.5;
        let recents = &mut data.home.as_mut().unwrap().recents;
        recents[0].episode.serie = Some("A Short Story".into());
        recents[0].episode.titulo = None;
        recents[1].episode.serie = Some("Recent ".repeat(24));
        let (items, _) = layout(&Default::default(), &data, (1280, 720), &mut fixed);
        assert!(texts(&items).contains(&"A Short Story"));
    }

    #[test]
    fn a_recent_that_fits_stays_on_one_line_during_resize() {
        let mut data = home(crate::ui::Screen::Inicio);
        data.scale_factor = 1.5;
        let recents = &mut data.home.as_mut().unwrap().recents;
        recents[1].episode.serie = Some("A Short Story".into());
        recents[2].episode.serie = Some("Film".into());
        for w in 960..1160 {
            let size = (w, w * 9 / 16);
            let (items, _) = layout(&Default::default(), &data, size, &mut fixed);
            assert!(texts(&items).contains(&"A Short Story"), "{size:?}");
        }
    }

    #[test]
    fn long_names_and_hour_long_times_stay_in_their_home_columns_at_high_dpi() {
        let mut data = home(crate::ui::Screen::Inicio);
        let recents = &mut data.home.as_mut().unwrap().recents;
        recents[0].episode.serie = Some("Series ".repeat(24));
        recents[0].episode.titulo = Some("Title ".repeat(24));
        recents[0].up_next = true;
        recents[0].position = 4612.0;
        recents[0].duration = Some(8000.0);
        recents[1].episode.serie = Some("Recent ".repeat(24));
        recents[2].episode.numero = None;
        recents[2].episode.serie = Some("Film ".repeat(24));
        for (screen, scale) in [
            ((480, 270), 1.0),
            ((640, 360), 1.0),
            ((640, 400), 1.0),
            ((640, 401), 1.0),
            ((960, 540), 1.5),
            ((1280, 720), 1.5),
            ((1280, 720), 2.0),
            ((720, 1280), 1.5),
            ((1920, 1080), 1.0),
            ((3840, 2160), 1.5),
        ] {
            data.scale_factor = scale;
            let (items, hits) = layout(&Default::default(), &data, screen, &mut fixed);
            let area = |action| hits.iter().find(|h| h.action == action).unwrap().rect;
            let hero = area(Action::Continue);
            for action in [
                Action::OpenRecent(1),
                Action::OpenRecent(2),
                Action::OpenPicker,
            ] {
                let row = area(action);
                assert!(row.x >= 0 && row.x + row.w as i32 <= screen.0 as i32);
                assert!(
                    hero.x + hero.w as i32 <= row.x || hero.y + hero.h as i32 <= row.y,
                    "{hero:?} over {row:?} at {screen:?} x {scale}"
                );
            }
            let bounds = |word| {
                items
                    .iter()
                    .find_map(|item| match item {
                        DrawItem::Text {
                            text,
                            baseline,
                            style,
                            ..
                        } if text == word => {
                            let top = *baseline as f32 - ASCENT * style.size;
                            Some((top, top + style.size))
                        }
                        _ => None,
                    })
                    .unwrap()
            };
            assert!(
                bounds("18").1 <= bounds("1:16:52").0,
                "clock at {screen:?} x {scale}"
            );
            // Test the glyph advances too. The rail and time can overflow even
            // when the click targets do not overlap.
            for (prefix, action) in [
                ("Series", Action::Continue),
                ("Title", Action::Continue),
                (Msg::UpNext.text(data.lang), Action::Continue),
                ("1:16:52", Action::Continue),
                ("/ 2:13:20", Action::Continue),
                ("Recent", Action::OpenRecent(1)),
                ("Film", Action::OpenRecent(2)),
                (Msg::Open.text(data.lang), Action::OpenPicker),
                (KEY, Action::OpenPicker),
            ] {
                let rect = area(action);
                let (x, end) = items
                    .iter()
                    .find_map(|item| match item {
                        DrawItem::Text {
                            text,
                            x,
                            style,
                            tracking,
                            ..
                        } if text.starts_with(prefix) => {
                            Some((*x, *x + fixed(style, text, *tracking)))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {prefix:?} at {screen:?} x {scale}"));
                assert!(
                    x >= rect.x as f32 - 1.0 && end <= rect.x as f32 + rect.w as f32 + 1.0,
                    "{prefix:?} {x}..{end} outside {rect:?} at {screen:?} x {scale}"
                );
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
