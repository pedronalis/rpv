//! The interface at 1080, 1440 and 2160 lines: the mockups' picture scaled by the height,
//! with every text and icon inside the screen and clear of the others.

use rpv::ui::{DrawItem, Fonts, Screen, layout};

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
    let (items, _) = layout(&state, &data, size, &mut |style, text, tracking| {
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
            DrawItem::Shape(_) | DrawItem::Picture { .. } => None,
        })
        .collect()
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
