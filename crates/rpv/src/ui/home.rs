//! The start screen, shown when the player opens without a file: version 3 of 12 Nov,
//! `docs/design/interface/inicial/variant-c-*`. The picture where the newest unfinished file
//! was left carries its episode, a play button and its progress, with the other unfinished
//! files and "Abrir" at the right; before anything was watched, the logo on black asks for a
//! file; while a file is dragged over the window, the drop screen.
//!
//! Measures are the mockup's on its 2560 x 1440 page, scaled by the screen height like the
//! controls, or by the width on a narrower window (the player tiled beside the file manager
//! a file is dragged from), where the newest file and the row keep to the bottom. Baselines
//! follow [`super::layout`]'s rule for Chrome's line boxes.

use super::data::{HomeView, Recent, time_text};
use super::draw::{GradientDir, Shape, rgba, white};
use super::episode::Episode;
use super::icons;
use super::layout::{Action, DIM, Measure, Page, SOFT, fit};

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
pub(super) fn layout(p: &mut Page, home: &HomeView, measure: &mut Measure) {
    match home.recents.split_first() {
        Some((newest, others)) => start(p, newest, others, measure),
        None => first(p, measure),
    }
}

/// Episode number as the mockups set it: two digits at least.
fn number(n: u32) -> String {
    format!("{n:02}")
}

/// `.shade.*`, the logo, the newest file and the row of the others (`variant-c-inicio`).
fn start(p: &mut Page, newest: &Recent, others: &[Recent], measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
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
    let bottom = p.rect(0.0, h - p.v(860.0), w, h);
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
    let cards = others.len() + 1;
    let row_left = w - p.v(EDGE + CARD * cards as f32 + CARD_GAP * (cards - 1) as f32);
    hero(p, newest, row_left - p.v(64.0), measure);
    let mut x = row_left;
    for (i, recent) in others.iter().enumerate() {
        recent_card(p, x, recent, measure);
        let rect = p.rect(x, y(p, 1149.0), x + p.v(CARD), y(p, 1365.0));
        p.hit(rect, 0.0, Action::OpenRecent(i + 1));
        x += p.v(CARD + CARD_GAP);
    }
    open_card(p, x, measure);
}

/// `.hero`: number, "de N", series over the title, then play, the line and the time. Text
/// stops at `right`, where the row of recent files begins.
fn hero(p: &mut Page, recent: &Recent, right: f32, measure: &mut Measure) {
    let baseline = y(p, HERO_BASELINE);
    let mut x = p.v(EDGE);
    let e = &recent.episode;
    if let Some(n) = e.numero {
        let style = p.style(236.0, 330.0, white(1.0)).opsz(72.0);
        let tracking = p.v(-0.035 * 236.0);
        let text = number(n);
        x += measure(&style, &text, tracking);
        p.text(style, &text, p.v(EDGE), baseline, tracking);
        if let Some(total) = recent.total {
            x += p.v(14.0);
            let style = p.style(40.0, 400.0, white(SOFT));
            let text = format!("de {total}");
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
    if let Some(series) = series {
        let style = p.style(46.0, 500.0, white(1.0)).italic();
        let series = fit(series, &style, room, measure);
        p.text(style, &series, x, y(p, 1091.0), 0.0);
    }
    let style = p.style(124.0, 370.0, white(1.0)).opsz(72.0);
    let title = fit(title, &style, room, measure);
    p.text(style, &title, x, baseline, p.v(-0.012 * 124.0));

    // `.go`: play, the 600 px line with its dot, "01:04 / 23:17".
    let center = y(p, 1342.0);
    p.icon(icons::PLAY, p.v(86.0), center, 76.0, 3.0);
    if let Some(duration) = recent.duration.filter(|d| *d > 0.0) {
        let (left, line) = (p.v(192.0), p.v(600.0));
        let (top, bottom) = (y(p, 1339.5), y(p, 1344.5));
        // White at 30 % over black at 40 %.
        p.fill(left, top, left + line, bottom, rgba(132, 132, 132, 0.58));
        let at = left + line * (recent.position / duration).clamp(0.0, 1.0) as f32;
        p.fill(left, top, at, bottom, white(1.0));
        let dot = p.v(24.0).round() as u32;
        p.shape(Shape::circle(
            at.round() as i32,
            center.round() as i32,
            dot,
            white(1.0),
        ));
        let style = p.style(60.0, 380.0, white(1.0)).opsz(72.0);
        let elapsed = time_text(recent.position, Some(duration));
        let x = p.v(828.0);
        let advance = measure(&style, &elapsed, 0.0);
        p.text(style, &elapsed, x, y(p, ROW_BASELINE), 0.0);
        let style = p.style(32.0, 450.0, white(DIM));
        let total = format!("/ {}", time_text(duration, Some(duration)));
        p.text(
            style,
            &total,
            x + advance + p.v(12.0),
            y(p, ROW_BASELINE),
            0.0,
        );
    }
    let rect = p.rect(p.v(86.0), y(p, 1040.0), right, y(p, 1384.0));
    p.hit(rect, 0.0, Action::Continue);
}

/// `.card`: a dark picture with the line of where the file was left, and "01 Ao Ashi".
fn recent_card(p: &mut Page, x: f32, recent: &Recent, measure: &mut Measure) {
    let (top, bottom) = (y(p, 1149.0), y(p, 1311.0));
    let picture = p.rect(x, top, x + p.v(CARD), bottom);
    match &recent.picture {
        Some(frame) => p.picture(frame, picture, p.v(4.0)),
        None => p.shape(Shape::solid(picture, p.v(4.0), white(0.07))),
    }
    if let Some(duration) = recent.duration.filter(|d| *d > 0.0) {
        // `.rail`: white at 34 % over black at 55 %, along the picture's bottom.
        let top = y(p, 1306.0);
        p.fill(x, top, x + p.v(CARD), bottom, rgba(123, 123, 123, 0.703));
        let at = x + p.v(CARD) * (recent.position / duration).clamp(0.0, 1.0) as f32;
        p.fill(x, top, at, bottom, white(1.0));
    }
    caption(p, &recent.episode, x, measure);
}

/// `.cap`: the number in 34 px and the series in italic 28 px; a file without a number shows
/// its title.
fn caption(p: &mut Page, e: &Episode, x: f32, measure: &mut Measure) {
    let baseline = y(p, ROW_BASELINE);
    let room = p.v(CARD);
    let rest = e.serie.as_deref().or(e.titulo.as_deref()).unwrap_or("");
    let style = p.style(34.0, 400.0, white(1.0));
    let Some(n) = e.numero else {
        let text = fit(rest, &style, room, measure);
        p.text(style, &text, x, baseline, 0.0);
        return;
    };
    let text = number(n);
    let advance = measure(&style, &text, 0.0);
    p.text(style, &text, x, baseline, 0.0);
    let style = p.style(28.0, 400.0, white(DIM)).italic();
    let gap = advance + p.v(14.0);
    let rest = fit(rest, &style, room - gap, measure);
    p.text(style, &rest, x + gap, baseline, 0.0);
}

/// `.card.open`: the folder and "Abrir O".
fn open_card(p: &mut Page, x: f32, measure: &mut Measure) {
    let picture = p.rect(x, y(p, 1148.0), x + p.v(CARD), y(p, 1310.0));
    p.shape(Shape::solid(picture, p.v(4.0), white(0.07)));
    p.icon_colored(
        icons::FOLDER,
        x + p.v(114.0),
        y(p, 1229.0),
        60.0,
        3.0,
        white(DIM),
    );
    let style = p.style(28.0, 400.0, white(DIM));
    let advance = measure(&style, "Abrir", 0.0);
    p.text(style, "Abrir", x, y(p, ROW_BASELINE), 0.0);
    key(p, x + advance + p.v(14.0), y(p, 1326.0), measure);
    let rect = p.rect(x, y(p, 1148.0), x + p.v(CARD), y(p, 1366.0));
    p.hit(rect, 0.0, Action::OpenPicker);
}

/// `.key`: "O" on a 40 px rounded square whose top left is `(left, top)`.
fn key(p: &mut Page, left: f32, top: f32, measure: &mut Measure) {
    let side = p.v(40.0);
    let rect = p.rect(left, top, left + side, top + side);
    p.shape(Shape::solid(rect, p.v(6.0), white(0.14)));
    let style = p.style(26.0, 400.0, white(1.0));
    let advance = measure(&style, "O", 0.0);
    p.text(
        style,
        "O",
        left + (side - advance) / 2.0,
        top + p.v(26.0),
        0.0,
    );
}

/// `rpv-wordmark.svg`: the player frame in its 512-unit square at `icon` (left, top, side in
/// design pixels) and "rpv" in Newsreader 380 at `word` (pen, baseline, size in design
/// pixels), both at `alpha`.
fn logo(p: &mut Page, icon: (f32, f32, f32), word: (f32, f32, f32), alpha: f32) {
    let (left, top, side) = icon;
    let center = top + p.v(side) / 2.0;
    for (path, stroke, opacity) in [
        (icons::LOGO_REST, 2.25, 0.34),
        (icons::LOGO_FRAME, 2.25, 1.0),
        (icons::LOGO_HEAD, 5.25, 1.0),
        (icons::LOGO_PLAY, 2.0625, 1.0),
    ] {
        p.icon_colored(path, left, center, side, stroke, white(alpha * opacity));
    }
    // Each letter at its pen position in the SVG (in em), which sets them looser than the
    // font's own spacing and kerning.
    let (x, baseline, size) = word;
    let style = p.style(size, 380.0, white(alpha)).opsz(72.0);
    for (letter, at) in [("r", 0.0), ("p", 0.4035), ("v", 1.007)] {
        p.text(style, letter, x + p.v(size * at), baseline, 0.0);
    }
}

/// `variant-c-primeira`: nothing watched yet. The logo, the invitation to drop a file and
/// "Abrir arquivo O", centered on black.
fn first(p: &mut Page, measure: &mut Measure) {
    let (w, h) = (p.width, p.height);
    p.fill(0.0, 0.0, w, h, super::draw::black(1.0));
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
    let text = "Arraste um vídeo ou uma pasta para cá";
    let advance = measure(&style, text, tracking);
    p.text(style, text, cx - advance / 2.0, cy + p.v(114.4), tracking);
    // `.open`: folder, 18, "Abrir arquivo", 18 + 10, the key; centered as one row.
    let style = p.style(36.0, 400.0, white(DIM));
    let label = "Abrir arquivo";
    let advance = measure(&style, label, 0.0);
    let row = p.v(46.0 + 18.0 + 28.0 + 40.0) + advance;
    let left = cx - row / 2.0;
    let center = cy + p.v(201.8);
    let folder = p.icon_colored(icons::FOLDER, left, center, 46.0, 3.0, white(DIM));
    let x = left + p.v(64.0);
    p.text(style, label, x, cy + p.v(209.8), 0.0);
    key(p, x + advance + p.v(28.0), cy + p.v(181.8), measure);
    let rect = p.rect(
        left,
        folder.y as f32,
        left + row,
        (folder.y + folder.h as i32) as f32,
    );
    p.hit(rect, 12.0, Action::OpenPicker);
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
    let text = "Solte para assistir";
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
    use super::super::data::UiData;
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
        // The last one: the player tiled beside the file manager on a 2560 x 1440 screen.
        for (width, height) in [
            (2560, 1440),
            (1920, 1080),
            (3840, 2160),
            (1280, 1024),
            (1253, 1398),
        ] {
            let (items, hits) = layout(&Default::default(), &data, (width, height), &mut fixed);
            let s = (height as f32 / 1440.0).min(width as f32 / 2560.0);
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
            // The newest file's area ends before the first card on every shape of screen.
            let continue_right = hits
                .iter()
                .find(|h| h.action == Action::Continue)
                .map(|h| h.rect.x + h.rect.w as i32)
                .unwrap();
            assert!((continue_right as f32) < card(0.0) - 144.0 * s);
            let words = texts(&items);
            for word in ["r", "p", "v", "18", "de 24", "Bokurano", "Realidade"] {
                assert!(words.contains(&word), "{word} in {words:?}");
            }
            for word in [
                "01:04",
                "/ 23:17",
                "01",
                "Ao Ashi",
                "03",
                "Black Clover",
                "Abrir",
                "O",
            ] {
                assert!(words.contains(&word), "{word} in {words:?}");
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
        assert_eq!(hit(&hits, 1280.0, 300.0), None);
        // Black first: nothing of a picture behind shows through.
        assert!(
            matches!(&items[0], DrawItem::Shape(s) if s.color_a == super::super::draw::black(1.0))
        );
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
}
