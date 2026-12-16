//! `--ui-test card`: every drawing primitive on one screen, laid out on the mockups' 2560 x 1440
//! grid and scaled to the window.

use super::draw::{
    Canvas, Fonts, GradientDir, Rect, Shape, TextStyle, black, reversed, rgba, vignette, white,
};
use super::icons;

const SOFT: f32 = 0.72;
const DIM: f32 = 0.84;

/// Maps the 2560 x 1440 design grid onto the screen, centered.
struct Grid {
    scale: f32,
    x: i32,
    y: i32,
}

impl Grid {
    fn x(&self, v: f32) -> i32 {
        self.x + (v * self.scale).round() as i32
    }
    fn y(&self, v: f32) -> i32 {
        self.y + (v * self.scale).round() as i32
    }
    fn len(&self, v: f32) -> u32 {
        (v * self.scale).round().max(1.0) as u32
    }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            x: self.x(x),
            y: self.y(y),
            w: self.len(w),
            h: self.len(h),
        }
    }
    fn style(&self, size: f32, weight: f32, color: u32) -> TextStyle {
        TextStyle::new(size * self.scale, weight, color)
    }
}

pub(super) fn render(width: u32, height: u32, fonts: &mut Fonts) -> Result<Vec<u32>, String> {
    let scale = (width as f32 / 2560.0).min(height as f32 / 1440.0);
    let g = Grid {
        scale,
        x: ((width as f32 - 2560.0 * scale) / 2.0).round() as i32,
        y: ((height as f32 - 1440.0 * scale) / 2.0).round() as i32,
    };
    let mut c = Canvas::new(width, height);

    // Corner vignettes, `.vig.tl` and `.vig.br` of style.css.
    vignette(
        &mut c,
        g.rect(0.0, 0.0, 1200.0, 420.0),
        GradientDir::Vertical,
        &[(0.0, 0.72), (0.45, 0.38), (1.0, 0.0)],
        &[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)],
    );
    vignette(
        &mut c,
        g.rect(1460.0, 1040.0, 1100.0, 400.0),
        GradientDir::Vertical,
        &reversed(&[(0.0, 0.74), (0.45, 0.40), (1.0, 0.0)]),
        &reversed(&[(0.0, 1.0), (0.4, 0.75), (1.0, 0.0)]),
    );

    // The card.
    c.shape(Shape::solid(
        g.rect(360.0, 230.0, 1840.0, 940.0),
        28.0 * scale,
        rgba(6, 6, 9, 0.62),
    ));

    // Episode corner: number, total, series in italic and title.
    let number = g.style(96.0, 360.0, white(1.0)).opsz(72.0);
    let of = g.style(26.0, 400.0, white(SOFT));
    let series = g.style(26.0, 500.0, white(1.0)).italic();
    let title = g.style(44.0, 400.0, white(1.0)).opsz(72.0);
    let baseline = g.y(400.0);
    let mut x = g.x(440.0);
    x += c.text(fonts, &number, "18", x, baseline)? + g.len(12.0) as i32;
    x += c.text(fonts, &of, "de 24", x, baseline)? + g.len(36.0) as i32;
    c.text(fonts, &series, "Bokurano", x, g.y(356.0))?;
    c.text(fonts, &title, "Realidade", x, baseline)?;

    // Time corner, right-aligned: clock, elapsed and duration in tabular figures.
    let clock = g.style(26.0, 400.0, white(SOFT));
    let elapsed = g.style(76.0, 380.0, white(1.0)).opsz(72.0);
    let duration = g.style(34.0, 450.0, white(DIM));
    let parts = [
        (&clock, "11:32 · termina 11:44", g.len(38.0) as i32),
        (&elapsed, "10:55", g.len(16.0) as i32),
        (&duration, "/ 23:17", 0),
    ];
    let mut total = 0;
    for (style, text, gap) in parts {
        total += fonts.width(style, text)? + gap;
    }
    let mut x = g.x(2120.0) - total;
    for (style, text, gap) in parts {
        x += c.text(fonts, style, text, x, baseline)? + gap;
    }

    c.shape(Shape::solid(
        g.rect(440.0, 460.0, 1680.0, 1.0),
        0.0,
        white(0.16),
    ));

    // The nine icons at 44 px with a 3.2 px stroke, 34 px apart.
    let size = g.len(44.0);
    for (i, (_, path)) in icons::ALL.iter().enumerate() {
        let x = g.x(440.0 + i as f32 * (44.0 + 34.0));
        c.icon(path, x, g.y(520.0), size, 3.2 * scale, white(1.0))?;
    }
    // The play button size of the control row, for comparison.
    c.icon(
        icons::PLAY,
        g.x(1180.0),
        g.y(512.0),
        g.len(60.0),
        3.0 * scale,
        white(1.0),
    )?;

    // Rounded rectangle, circle, gradient pill and vertical gradient.
    c.shape(Shape::solid(
        g.rect(440.0, 640.0, 360.0, 160.0),
        24.0 * scale,
        white(0.16),
    ));
    let label = g.style(34.0, 400.0, white(DIM));
    c.text(fonts, &label, "Áudio · Legenda", g.x(476.0), g.y(734.0))?;
    c.shape(Shape::circle(
        g.x(940.0),
        g.y(720.0),
        g.len(160.0),
        white(1.0),
    ));
    c.shape(Shape {
        rect: g.rect(1100.0, 680.0, 640.0, 80.0),
        radius: 40.0 * scale,
        color_a: white(1.0),
        color_b: white(0.0),
        gradient_dir: GradientDir::Horizontal,
        mask: [255, 255],
    });
    c.shape(Shape {
        rect: g.rect(1800.0, 640.0, 320.0, 160.0),
        radius: 12.0 * scale,
        color_a: rgba(255, 255, 255, 0.9),
        color_b: rgba(255, 255, 255, 0.0),
        gradient_dir: GradientDir::Vertical,
        mask: [255, 64],
    });

    // Progress line as in `.prog.hover`: track, played part, chapter cuts, dot and the hover
    // label on a rounded rectangle.
    let (left, right, line) = (440.0, 2120.0, 940.0);
    let span = right - left;
    let played = 655.0 / 1397.0;
    c.shape(Shape::solid(
        g.rect(left, line, span, 16.0),
        0.0,
        white(0.34),
    ));
    c.shape(Shape::solid(
        g.rect(left, line, span * played, 16.0),
        0.0,
        white(1.0),
    ));
    let hover = 842.0 / 1397.0;
    c.shape(Shape::solid(
        g.rect(left + span * played, line, span * (hover - played), 16.0),
        0.0,
        white(0.62),
    ));
    for chapter in [90.0, 1307.0] {
        c.shape(Shape::solid(
            g.rect(left + span * chapter / 1397.0 - 2.0, line, 5.0, 16.0),
            0.0,
            black(0.9),
        ));
    }
    c.shape(Shape::circle(
        g.x(left + span * played),
        g.y(line + 16.0 - 15.0),
        g.len(30.0),
        white(1.0),
    ));
    let at = g.x(left + span * hover);
    c.shape(Shape::solid(
        Rect {
            x: at - g.len(1.5) as i32,
            y: g.y(line - 20.0),
            w: g.len(3.0),
            h: g.len(20.0),
        },
        0.0,
        white(1.0),
    ));
    let time = g.style(32.0, 450.0, white(1.0));
    let chapter = g.style(32.0, 400.0, white(DIM)).italic();
    let label = [(&time, "14:02 "), (&chapter, "· Episódio")];
    let mut text_width = 0;
    for (style, text) in label {
        text_width += fonts.width(style, text)?;
    }
    let box_width = text_width + g.len(32.0) as i32;
    let top = g.y(line - 20.0 - 12.0 - 54.0);
    c.shape(Shape::solid(
        Rect {
            x: at - box_width / 2,
            y: top,
            w: box_width as u32,
            h: g.len(54.0),
        },
        6.0 * scale,
        black(0.74),
    ));
    let mut x = at - box_width / 2 + g.len(16.0) as i32;
    for (style, text) in label {
        x += c.text(fonts, style, text, x, top + g.len(38.0) as i32)?;
    }

    // Accented running text in two weights and the italic.
    let body = g.style(34.0, 400.0, white(1.0));
    let note = g.style(34.0, 400.0, white(SOFT)).italic();
    let x = g.x(440.0);
    let advance = c.text(
        fonts,
        &body,
        "Próximo episódio automático: ",
        x,
        g.y(1080.0),
    )?;
    c.text(fonts, &note, "ligado · 10 s", x + advance, g.y(1080.0))?;

    c.pack(fonts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_draws_shapes_text_and_icons_inside_the_screen() {
        let mut fonts = Fonts::new(None);
        for (width, height) in [(2560, 1440), (1920, 1080), (1280, 1024)] {
            let words = render(width, height, &mut fonts).unwrap();
            assert_eq!(words[0], 1024);
            let count = words[1] as usize;
            let items: Vec<&[u32; 8]> = words[2..2 + 8 * count].as_chunks::<8>().0.iter().collect();
            let kinds = |k: u32| items.iter().filter(|w| w[7] & 255 == k).count();
            assert!(kinds(2) >= 12, "shapes: {}", kinds(2));
            // 9 + 1 icons and every letter of the text.
            assert!(kinds(3) > 100, "glyphs: {}", kinds(3));
            assert_eq!(kinds(2) + kinds(3), count);
            let strips = (words.len() - 2 - 8 * count) / 256;
            for w in &items {
                let (x, y) = (w[0] as i32, w[1] as i32);
                assert!(x >= 0 && y >= 0, "{w:?}");
                assert!(x + w[2] as i32 <= width as i32 && y + w[3] as i32 <= height as i32);
                if w[7] & 255 == 3 {
                    assert!(w[4] + w[2] <= 1024 && (w[5] + w[3]) as usize <= strips);
                }
            }
        }
    }
}
