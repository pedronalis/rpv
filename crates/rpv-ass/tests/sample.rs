use rpv_ass::{
    Color, EventKind, FontSizeChange, LineBreak, Span, Tag, Transform, YcbcrMatrix, parse_file,
};
use std::path::{Path, PathBuf};

fn sample_path() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let generated = root.join("../../test-data/sample.ass");
    if generated.exists() {
        generated
    } else {
        root.join("tests/fixtures/sample.ass")
    }
}

#[test]
fn sample_script_has_every_section() {
    let path = sample_path();
    let script = parse_file(&path).expect("sample.ass opens");

    assert_eq!(script.info.play_res_x, Some(1920));
    assert_eq!(script.info.play_res_y, Some(1080));
    assert_eq!(script.info.scaled_border_and_shadow, Some(true));
    assert_eq!(script.info.wrap_style, Some(2));
    assert_eq!(script.info.ycbcr_matrix, Some(YcbcrMatrix::Tv709));
    assert_eq!(script.info.timer, Some(100.0));

    assert_eq!(script.styles.len(), 2);
    let default = &script.styles[0];
    assert_eq!(default.name, "Default");
    assert_eq!(default.font_name, "Noto Sans");
    assert_eq!(default.font_size, 48.0);
    assert!(default.bold);
    assert_eq!(default.scale_x, 1.0);
    assert_eq!(default.scale_y, 1.0);
    assert_eq!(default.outline, 3.0);
    assert_eq!(default.shadow, 1.0);
    assert_eq!(default.alignment, 2);
    assert_eq!(
        (default.margin_l, default.margin_r, default.margin_v),
        (20, 20, 30)
    );
    assert_eq!(
        default.primary_color,
        Color {
            alpha: 0,
            red: 0xff,
            green: 0xff,
            blue: 0xff
        }
    );
    assert_eq!(default.back_color.alpha, 0x80);

    let signs = &script.styles[1];
    assert_eq!(signs.name, "Signs");
    assert_eq!(signs.font_name, "DejaVu Sans");
    assert_eq!(signs.font_size, 64.0);
    assert!(signs.bold);
    assert_eq!(signs.scale_x, 0.9);
    assert_eq!(signs.scale_y, 1.1);
    assert_eq!(signs.spacing, 1.5);
    assert_eq!(
        signs.primary_color,
        Color {
            alpha: 0,
            red: 0xff,
            green: 0xff,
            blue: 0
        }
    );

    assert_eq!(script.fonts.len(), 1);
    assert_eq!(script.fonts[0].name, "sample.ttf");
    assert_eq!(script.fonts[0].data, b"ASS!");
    assert_eq!(script.graphics.len(), 1);
    assert_eq!(script.graphics[0].name, "sample.gif");
    assert_eq!(script.graphics[0].data, b"GIF8");

    assert_eq!(script.events.len(), 4);
    assert_eq!(
        script
            .events
            .iter()
            .filter(|event| event.kind == EventKind::Dialogue)
            .count(),
        3
    );

    let first = &script.events[0];
    assert_eq!(first.start_cs, 100);
    assert_eq!(first.end_cs, 325);
    assert_eq!(first.style, "Default");
    assert_eq!(first.text, "Hello, world\\NSecond line");
    assert_eq!(
        first.spans,
        vec![
            Span::Text("Hello, world".to_string()),
            Span::Break(LineBreak::Hard),
            Span::Text("Second line".to_string()),
        ]
    );

    let second = &script.events[1];
    assert_eq!(second.layer, 3);
    assert_eq!(second.start_cs, 450);
    assert_eq!(second.end_cs, 600);
    assert_eq!(second.name, "Narrator");
    assert_eq!(
        (second.margin_l, second.margin_r, second.margin_v),
        (10, 20, 30)
    );
    assert_eq!(second.effect, "Fade");
    assert_eq!(
        second.spans,
        vec![
            Span::Tags(vec![
                Tag::Position { x: 960.0, y: 540.0 },
                Tag::FadeSimple {
                    in_ms: 200,
                    out_ms: 300
                },
            ]),
            Span::Text("Tagged ".to_string()),
            Span::HardSpace,
            Span::Text(" text".to_string()),
        ]
    );

    let comment = &script.events[2];
    assert_eq!(comment.kind, EventKind::Comment);
    assert_eq!(
        comment.spans,
        vec![
            Span::Text("ignored,".to_string()),
            Span::Break(LineBreak::Hard),
            Span::Text("comment".to_string()),
        ]
    );

    let nested = &script.events[3];
    assert_eq!(nested.start_cs, 372_345);
    assert_eq!(
        nested.spans,
        vec![
            Span::Tags(vec![Tag::Transform(Transform {
                start_ms: 0,
                end_ms: 1000,
                accel: 1.0,
                tags: vec![
                    Tag::FontSize(FontSizeChange::Set(24.0)),
                    Tag::Transform(Transform {
                        start_ms: 0,
                        end_ms: 500,
                        accel: 1.0,
                        tags: vec![Tag::Bold(Some(1))],
                    }),
                ],
            })]),
            Span::Text("Nested".to_string()),
        ]
    );
}
