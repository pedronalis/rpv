//! The interface at 1080, 1440 and 2160 lines: the mockups' picture scaled by the height,
//! with every text and icon inside the screen and clear of the others; and at every shape of
//! window the responsive mockups draw, above the contract's floors.

use rpv::ui::{Action, DrawItem, Fonts, Screen, UiData, UiLang, UiState, layout};

/// The interface's four languages: every shape is checked in each.
const LANGS: [UiLang; 4] = UiLang::ALL;

const SCREENS: [Screen; 8] = [
    Screen::Barra,
    Screen::Pausa,
    Screen::Volume,
    Screen::Faixas,
    Screen::Info,
    Screen::Inicio,
    Screen::Primeira,
    Screen::Arraste,
];
const SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];

/// Newsreader's ascent and descent in ems: a text line box, as CSS `line-height: normal`.
const ASCENT: f32 = 0.735;
const DESCENT: f32 = 0.265;

/// A text's line box or an icon's square, in screen pixels.
#[derive(Clone, Debug)]
struct Ink {
    what: String,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Ink {
    fn overlaps(&self, other: &Ink) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

fn inks(screen: Screen, size: (u32, u32), fonts: &mut Fonts) -> Vec<Ink> {
    let (state, data, _) = screen.fixture(size).unwrap();
    inks_of(&state, &data, size, fonts)
}

fn inks_of(state: &UiState, data: &UiData, size: (u32, u32), fonts: &mut Fonts) -> Vec<Ink> {
    let (items, _) = layout(state, data, size, &mut |style, text, tracking| {
        fonts.advance(style, text, tracking).unwrap()
    });
    items
        .into_iter()
        .filter_map(|item| match item {
            DrawItem::Text {
                style,
                text,
                x,
                baseline,
                tracking,
                shadow: _,
            } => {
                let advance = fonts.advance(&style, &text, tracking).unwrap();
                // Letter spacing follows the last character too; it is not ink.
                let right = x + advance - tracking.max(0.0);
                Some(Ink {
                    left: x,
                    top: baseline as f32 - ASCENT * style.size,
                    right,
                    bottom: baseline as f32 + DESCENT * style.size,
                    what: text,
                })
            }
            DrawItem::Icon {
                path, x, y, size, ..
            } => Some(Ink {
                what: format!("icon {}", &path[..path.len().min(16)]),
                left: x as f32,
                top: y as f32,
                right: (x + size as i32) as f32,
                bottom: (y + size as i32) as f32,
            }),
            DrawItem::Layer(_) | DrawItem::Shape(_) | DrawItem::Picture { .. } => None,
        })
        .collect()
}

/// The seven sizes of the responsive mockups and one under the smallest window.
const SHAPES: [(u32, u32); 8] = [
    (640, 360),
    (1080, 1920),
    (1280, 720),
    (1280, 1440),
    (1920, 1080),
    (2560, 1440),
    (3440, 1440),
    (480, 270),
];

/// The shortcuts of a half window, and of a quarter of one, show without scrolling in every
/// language, on a doubled desktop scale too.
#[test]
fn the_shortcuts_of_a_tiled_window_need_no_scrolling() {
    let mut fonts = Fonts::new(None);
    let mut scrolled = Vec::new();
    for (size, density) in [
        ((1262, 1418), 1.0),
        ((1280, 1440), 1.0),
        ((1262, 700), 1.0),
        ((2560, 1440), 1.0),
        ((2524, 2836), 2.0),
    ] {
        for lang in LANGS {
            let (state, mut data, _) = Screen::Ajuda.fixture_in(size, lang).unwrap();
            data.scale_factor = density;
            let (_, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
                fonts.advance(style, text, tracking).unwrap()
            });
            if hits.iter().any(|h| matches!(h.action, Action::Scroll(..))) {
                scrolled.push((size, density, lang));
            }
            inside_and_apart("Ajuda", size, &inks_of(&state, &data, size, &mut fonts));
        }
    }
    assert!(scrolled.is_empty(), "{scrolled:?}");
}

/// The screens step 2 of the responsive plan lays out at every shape; the panels follow in
/// step 3.
const SHAPED: [Screen; 13] = [
    Screen::Barra,
    Screen::Pausa,
    Screen::Volume,
    Screen::Faixas,
    Screen::Info,
    Screen::Config,
    Screen::Proximo,
    Screen::Inicio,
    Screen::Primeira,
    Screen::Arraste,
    Screen::Leg,
    Screen::Copia,
    Screen::Fonte,
];

fn inside_and_apart(screen: &str, size: (u32, u32), inks: &[Ink]) {
    for ink in inks {
        assert!(
            ink.left >= 0.0
                && ink.top >= 0.0
                && ink.right <= size.0 as f32
                && ink.bottom <= size.1 as f32,
            "{screen} {size:?}: {ink:?} is cut by the screen edge"
        );
    }
    for (i, a) in inks.iter().enumerate() {
        for b in &inks[i + 1..] {
            // The logo is one mark drawn as layers in the same square; a subtitle look's
            // outline and shadow are copies of its text a little off it.
            let edges = |i: &Ink| [i.left, i.top, i.right, i.bottom];
            let near = ((a.bottom - a.top) * 0.15).max(4.0);
            let layers =
                (a.what.starts_with("icon") && b.what.starts_with("icon") && edges(a) == edges(b))
                    || (a.what == b.what
                        && edges(a)
                            .iter()
                            .zip(edges(b))
                            .all(|(x, y)| (x - y).abs() <= near));
            assert!(
                layers || !a.overlaps(b),
                "{screen} {size:?}: {a:?} runs into {b:?}"
            );
        }
    }
}

#[test]
fn every_shape_of_window_keeps_the_screens_inside_apart_and_above_the_floors() {
    let mut fonts = Fonts::new(None);
    for (lang, size) in LANGS.iter().flat_map(|l| SHAPES.map(|s| (*l, s))) {
        fonts.set_lang(lang);
        for screen in SHAPED {
            let (state, data, _) = screen.fixture_in(size, lang).unwrap();
            let inks = inks_of(&state, &data, size, &mut fonts);
            assert!(!inks.is_empty(), "{screen:?} {lang:?} {size:?}");
            inside_and_apart(&format!("{screen:?} {lang:?}"), size, &inks);
            let (items, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
                fonts.advance(style, text, tracking).unwrap()
            });
            for item in &items {
                match item {
                    DrawItem::Text { style, text, .. } => assert!(
                        style.size >= 14.0 - 1e-3,
                        "{screen:?} {lang:?} {size:?}: {text:?} at {} px",
                        style.size
                    ),
                    DrawItem::Icon {
                        size: side, path, ..
                    } => assert!(
                        *side >= 20,
                        "{screen:?} {lang:?} {size:?}: icon {} at {side} px",
                        &path[..path.len().min(16)]
                    ),
                    _ => {}
                }
            }
            use rpv::ui::Action;
            // A panel's own areas only keep its clicks from closing it: no target.
            let passive = |a: Action| {
                matches!(
                    a,
                    Action::Inside | Action::Scroll(..) | Action::ScrollFonts(..)
                )
            };
            for hit in hits.iter().filter(|h| !passive(h.action)) {
                assert!(
                    hit.rect.w >= 32 && hit.rect.h >= 32,
                    "{screen:?} {lang:?} {size:?}: {:?} answers on {:?}",
                    hit.action,
                    hit.rect
                );
            }
            // Buttons apart: a click lands on one. The line and the whole-screen areas sit
            // under the buttons on purpose.
            let buttons: Vec<_> = hits
                .iter()
                .filter(|h| {
                    !passive(h.action)
                        && !matches!(
                            h.action,
                            Action::Seek | Action::NextEpisode | Action::ClosePanel
                        )
                })
                .collect();
            for (i, a) in buttons.iter().enumerate() {
                for b in &buttons[i + 1..] {
                    let (a, b) = (a.rect, b.rect);
                    let apart = a.x + a.w as i32 <= b.x
                        || b.x + b.w as i32 <= a.x
                        || a.y + a.h as i32 <= b.y
                        || b.y + b.h as i32 <= a.y;
                    assert!(apart, "{screen:?} {lang:?} {size:?}: {a:?} over {b:?}");
                }
            }
        }
    }
}

#[test]
fn every_screen_draws_at_every_shape_of_window() {
    for (lang, size) in LANGS.iter().flat_map(|l| SHAPES.map(|s| (*l, s))) {
        // One player session draws at one size, its glyph caches keeping what it has shown.
        let mut fonts = Fonts::new(None);
        for screen in SCREENS.iter().chain(&SHAPED).chain(&[Screen::Config]) {
            let (state, data, _) = screen.fixture_in(size, lang).unwrap();
            rpv::ui::draw(&state, &data, size, &mut fonts)
                .unwrap_or_else(|e| panic!("{screen:?} {lang:?} {size:?}: {e}"));
        }
    }
}

/// A build its package manager updates (Flatpak, Microsoft Store, AUR) shows the update row
/// locked. The player reads that once per process, so the screens are drawn again in another.
#[test]
fn every_screen_draws_in_a_build_its_package_manager_updates() {
    const ID: &str = "FLATPAK_ID";
    if std::env::var_os(ID).is_none() {
        let again = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["every_screen_draws_", "--test-threads=1"])
            .env(ID, "io.github.pedronalis.rpv")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&again.stdout);
        assert!(again.status.success(), "{said}");
        return;
    }
    let mut fonts = Fonts::new(None);
    let size = (2560, 1440);
    let (state, data, _) = Screen::Config.fixture(size).unwrap();
    let (items, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
        fonts.advance(style, text, tracking).unwrap()
    });
    let name = rpv::ui::Msg::AutoUpdate.text(UiLang::Pt);
    assert!(
        items
            .iter()
            .any(|i| matches!(i, DrawItem::Text { text, .. } if text == name)),
        "no update row"
    );
    assert!(
        !hits.iter().any(|h| matches!(
            h.action,
            rpv::ui::Action::Setting(rpv::settings::Key::AutoUpdate, _)
        )),
        "the locked update row takes a click"
    );
}

#[test]
fn a_doubled_desktop_scale_draws_the_same_picture_twice_as_large() {
    let mut fonts = Fonts::new(None);
    for (w, h) in [(640, 360), (1280, 720), (540, 960)] {
        for screen in SHAPED {
            let (state, data, _) = screen.fixture((w, h)).unwrap();
            let single = inks_of(&state, &data, (w, h), &mut fonts);
            let single_hover = state.hover;
            let (mut state, mut data, _) = screen.fixture((2 * w, 2 * h)).unwrap();
            data.scale_factor = 2.0;
            // The same cursor, on a screen of twice as many pixels.
            state.hover = single_hover.map(|(x, y)| (2.0 * x, 2.0 * y));
            let double = inks_of(&state, &data, (2 * w, 2 * h), &mut fonts);
            assert_eq!(
                single.iter().map(|i| &i.what).collect::<Vec<_>>(),
                double.iter().map(|i| &i.what).collect::<Vec<_>>(),
                "{screen:?} {w}x{h}"
            );
            for (a, b) in single.iter().zip(&double) {
                for (here, there) in [
                    (a.left, b.left),
                    (a.top, b.top),
                    (a.right, b.right),
                    (a.bottom, b.bottom),
                ] {
                    assert!(
                        (2.0 * here - there).abs() <= 4.0,
                        "{screen:?} {w}x{h} {:?}: {there} against {here} doubled",
                        a.what
                    );
                }
            }
        }
    }
}

#[test]
fn every_text_and_icon_sits_inside_the_screen_apart_from_the_others() {
    for size in SIZES {
        let mut fonts = Fonts::new(None);
        for screen in SCREENS {
            let inks = inks(screen, size, &mut fonts);
            assert!(!inks.is_empty(), "{screen:?} {size:?}");
            for ink in &inks {
                assert!(
                    ink.left >= 0.0
                        && ink.top >= 0.0
                        && ink.right <= size.0 as f32
                        && ink.bottom <= size.1 as f32,
                    "{screen:?} {size:?}: {ink:?} is cut by the screen edge"
                );
            }
            for (i, a) in inks.iter().enumerate() {
                for b in &inks[i + 1..] {
                    // The logo is one mark drawn as layers in the same square.
                    let layers = a.what.starts_with("icon")
                        && b.what.starts_with("icon")
                        && (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom);
                    assert!(
                        layers || !a.overlaps(b),
                        "{screen:?} {size:?}: {a:?} runs into {b:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn smaller_and_larger_screens_are_the_1440_picture_scaled() {
    let mut fonts = Fonts::new(None);
    let reference: Vec<Vec<Ink>> = SCREENS
        .iter()
        .map(|&s| inks(s, (2560, 1440), &mut fonts))
        .collect();
    for size in [(1920, 1080), (3840, 2160)] {
        let scale = size.1 as f32 / 1440.0;
        let mut fonts = Fonts::new(None);
        for (screen, reference) in SCREENS.iter().zip(&reference) {
            let inks = inks(*screen, size, &mut fonts);
            assert_eq!(
                inks.iter().map(|i| &i.what).collect::<Vec<_>>(),
                reference.iter().map(|i| &i.what).collect::<Vec<_>>(),
                "{screen:?} {size:?}: another text or a cut title"
            );
            for (ink, at_1440) in inks.iter().zip(reference) {
                // Each position rounds to whole pixels at both sizes, and a row of icons and
                // labels carries the rounding of the ones before it: two pixels at 1440. Text
                // keeps the design's optical size; following the screen's pixel size, a 2160
                // row ran 40 px wider than the 1440 one scaled (11 Nov).
                let tolerance = 2.0 * scale.max(1.0);
                for (edge, here, there) in [
                    ("left", ink.left, at_1440.left),
                    ("top", ink.top, at_1440.top),
                    ("right", ink.right, at_1440.right),
                    ("bottom", ink.bottom, at_1440.bottom),
                ] {
                    assert!(
                        (here - there * scale).abs() <= tolerance,
                        "{screen:?} {size:?} {:?} {edge}: {here} against {} scaled from 1440",
                        ink.what,
                        there * scale
                    );
                }
            }
        }
    }
}

/// What one change of the interface costs: packing on the overlay worker, and the bytes the
/// presentation loop copies to the graphics card (a plain copy here; the player's own upload is
/// timed with `--log-timing`). Writes the table to `RPV_UI_COST_REPORT` when set.
#[test]
#[ignore = "measurement: cargo test --release --test ui_scale -- --ignored"]
fn cost_of_one_interface_change() {
    use std::time::{Duration, Instant};
    let mut report = String::from("screen size bytes pack_ms_median pack_ms_max copy_ms_median\n");
    let median = |v: &mut Vec<Duration>| {
        v.sort();
        v[v.len() / 2].as_secs_f64() * 1e3
    };
    let mut target = vec![0u32; 8 << 20];
    for size in [(2560, 1440), (3840, 2160)] {
        let mut fonts = Fonts::new(None);
        for screen in SCREENS {
            let (mut state, data, _) = screen.fixture(size).unwrap();
            // The first pack rasterizes the glyphs; the player repacks with them cached.
            rpv::ui::draw(&state, &data, size, &mut fonts).unwrap();
            let (mut packs, mut copies, mut bytes) = (Vec::new(), Vec::new(), 0);
            for step in 1..=60 {
                // What changes the picture while it runs: the next step of the line and the
                // clock, and the cursor one pixel along it.
                let mut data = data.clone();
                data.position += 0.55 * step as f64;
                if let Some(hover) = state.hover.as_mut() {
                    hover.0 += 1.0;
                }
                let started = Instant::now();
                let (words, _) = rpv::ui::draw(&state, &data, size, &mut fonts).unwrap();
                packs.push(started.elapsed());
                let started = Instant::now();
                target[..words.len()].copy_from_slice(&words);
                std::hint::black_box(&target);
                copies.push(started.elapsed());
                bytes = words.len() * 4;
            }
            let max = packs.iter().max().unwrap().as_secs_f64() * 1e3;
            report += &format!(
                "{screen:?} {}x{} {bytes} {:.3} {max:.3} {:.3}\n",
                size.0,
                size.1,
                median(&mut packs),
                median(&mut copies)
            );
        }
    }
    print!("{report}");
    if let Ok(path) = std::env::var("RPV_UI_COST_REPORT") {
        std::fs::write(path, report).unwrap();
    }
}

/// On the page of subtitle looks, every look, every action on them and every choice of every
/// field answers a click at every shape of window, scrolled to where it shows.
#[test]
fn every_field_and_action_of_the_looks_page_answers_a_click() {
    use rpv::settings::Key;
    use rpv::sub_style::Field;
    use rpv::ui::{Action, LookOp};
    let mut fonts = Fonts::new(None);
    let mut wanted: Vec<Action> = (0..5).map(Action::Look).collect();
    wanted.extend(
        [
            LookOp::New,
            LookOp::Copy,
            LookOp::Duplicate,
            LookOp::Rename,
            LookOp::Delete,
        ]
        .map(Action::LookOp),
    );
    for (field, count) in [
        (Field::Weight, 2),
        (Field::Italic, 2),
        (Field::Size, 3),
        (Field::Color, 6),
        (Field::Outline, 3),
        (Field::OutlineColor, 6),
        (Field::Shadow, 3),
        (Field::Backdrop, 2),
    ] {
        wanted.extend((0..count).map(|i| Action::Field(field, i)));
    }
    wanted.push(Action::Fonts);
    wanted.extend((0..2).map(|i| Action::Setting(Key::SubPosition, Some(i))));
    wanted.extend((0..2).map(|i| Action::Setting(Key::SubStyleAss, Some(i))));
    for size in SHAPES {
        let (mut state, data, _) = Screen::Leg.fixture_in(size, UiLang::Pt).unwrap();
        let mut seen = Vec::new();
        let mut scroll = 0.0;
        loop {
            state.scroll = scroll;
            let (_, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
                fonts.advance(style, text, tracking).unwrap()
            });
            seen.extend(hits.iter().map(|h| h.action));
            for once in [Action::Setting(Key::SubPosition, Some(0)), Action::Fonts] {
                let n = hits.iter().filter(|h| h.action == once).count();
                assert!(n <= 1, "{size:?}: {once:?} drawn {n} times");
            }
            let max = hits.iter().find_map(|h| match h.action {
                Action::Scroll(max, _) => Some(f32::from(max)),
                _ => None,
            });
            match max {
                Some(max) if scroll < max => scroll = (scroll + 8.0).min(max),
                _ => break,
            }
        }
        for action in &wanted {
            assert!(seen.contains(action), "{size:?}: no click gives {action:?}");
        }
        if size.0 >= 1280 && size.1 >= 720 && size.0 > size.1 {
            assert!(seen.contains(&Action::LooksBack), "{size:?}: no way back");
        }
        // The font list: the look's font among the rows it opens on, on a window of at least
        // the smallest size (under it a list has no room).
        if size.1 < 360 {
            continue;
        }
        let (state, data, _) = Screen::Fonte.fixture_in(size, UiLang::Pt).unwrap();
        let (_, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
            fonts.advance(style, text, tracking).unwrap()
        });
        assert!(
            hits.iter().any(|h| h.action == Action::Family(5)),
            "{size:?}: Noto Sans is not in sight"
        );
    }
}

/// On the windows the page is drawn for, each field of a look is one line in every language.
#[test]
fn a_field_of_the_looks_page_is_one_line_in_every_language() {
    let mut fonts = Fonts::new(None);
    for (lang, size) in LANGS.iter().flat_map(|l| SIZES.map(|s| (*l, s))) {
        fonts.set_lang(lang);
        let (state, data, _) = Screen::Leg.fixture_in(size, lang).unwrap();
        let (_, hits) = layout(&state, &data, size, &mut |style, text, tracking| {
            fonts.advance(style, text, tracking).unwrap()
        });
        let mut fields = std::collections::BTreeMap::new();
        for hit in &hits {
            if let rpv::ui::Action::Field(field, i) = hit.action {
                let top = *fields.entry(format!("{field:?}")).or_insert(hit.rect.y);
                assert_eq!(hit.rect.y, top, "{lang:?} {size:?}: {field:?} {i} breaks");
            }
        }
        assert_eq!(fields.len(), 9, "{lang:?} {size:?}");
    }
}

/// The stats overlay in its three states of the mock, with the longest reason the engine
/// writes, under the controls and without them: inside, apart and above the floors in every
/// language at every shape.
#[test]
fn the_stats_overlay_fits_every_state_language_and_shape() {
    use rpv::interp::Mode;
    use rpv::neural::{Net, NetOff};
    use rpv::stats::{InterpOff, Stats};
    let case = |state: u8| {
        let mut s = Stats::default();
        s.interp_setting = Mode::Camera;
        s.interp = Mode::Camera;
        s.invented_per_s = 7;
        s.late = 1234;
        s.missed = 56;
        s.net = Some((Net::Restore1xAnime, [1920, 1080]));
        s.net_ms = Some(3.7);
        match state {
            1 => {}
            2 => {
                s.net = Some((Net::Restore2xAnime, [1280, 720]));
                s.interp = Mode::Off;
                s.interp_off = Some(InterpOff::BesideNetwork);
            }
            3 => s.net_skipped = Some((Net::Restore2xAnime, NetOff::Slow)),
            _ => {
                s.net = None;
                s.net_off = Some(NetOff::Failed(rpv::stats::EngineReason::OutOfMemory));
                s.interp = Mode::Off;
                s.interp_off = Some(InterpOff::Engine(rpv::stats::EngineReason::Failed));
            }
        }
        s
    };
    let mut fonts = Fonts::new(None);
    for (lang, size) in LANGS.iter().flat_map(|l| SHAPES.map(|s| (*l, s))) {
        fonts.set_lang(lang);
        let (mut state, mut data, _) = Screen::Info.fixture_in(size, lang).unwrap();
        let facts = rpv::ui::data::MediaFacts {
            file_name: "[Group] A Very Long Series Name - 18 (BD 1080p HEVC FLAC) [ABCD1234].mkv"
                .into(),
            video: Some(rpv::ui::data::VideoFacts {
                codec: "HEVC".into(),
                width: 3840,
                height: 2160,
                frame_rate: Some(24000.0 / 1001.0),
                bits: Some(10),
                ..Default::default()
            }),
            screen: Some(rpv::ui::data::ScreenFacts {
                width: 3840,
                height: 2160,
                refresh_hz: Some(143.856),
                hdr: true,
                pace: Some(rpv::ui::data::ScreenPace {
                    hz: 143.856,
                    per_frame: 6,
                    vrr: true,
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        for bar in [false, true] {
            state.visible_until =
                bar.then(|| std::time::Instant::now() + std::time::Duration::from_secs(60));
            for n in 1..=4 {
                data.info = Some(rpv::ui::data::pipeline(&facts, &case(n), false, lang));
                let inks = inks_of(&state, &data, size, &mut fonts);
                let what = format!("overlay {n} bar {bar} {lang:?}");
                inside_and_apart(&what, size, &inks);
            }
        }
    }
}
