use rpv_ass::{
    Alignment, AlphaTarget, Axis, ClipShape, Color, ColorTarget, EventKind, Fade, FontSizeChange,
    KaraokeKind, LineBreak, RotationAxis, ScriptFormat, Span, Tag, Transform, YcbcrMatrix,
    decode_uuencode, parse_script, parse_text, parse_timecode,
};

fn block(body: &str) -> Vec<Tag> {
    let source = format!("{{{body}}}");
    let spans = parse_text(&source);
    match spans.as_slice() {
        [] => Vec::new(),
        [Span::Tags(tags)] => tags.clone(),
        other => panic!("expected one tag block in {source:?}, got {other:?}"),
    }
}

fn tags(body: &str) -> Vec<Tag> {
    let tags = block(body);
    assert!(!tags.is_empty(), "expected a tag block in {body:?}");
    tags
}

fn single(body: &str) -> Tag {
    let mut tags = tags(body);
    assert_eq!(tags.len(), 1, "expected one tag in {body:?}: {tags:?}");
    tags.remove(0)
}

fn all(body: &str) -> Vec<Tag> {
    block(body)
}

#[test]
fn script_info_headers_and_bom_crlf() {
    let text = "\u{feff}[Script Info]\r\n\
        ; comment\r\n\
        PlayResX: 1280\r\n\
        PlayResY: 720\r\n\
        ScaledBorderAndShadow: yes\r\n\
        Kerning: yes\r\n\
        WrapStyle: 3\r\n\
        YCbCr Matrix: PC.709\r\n\
        Timer: 50.5\r\n";
    let script = parse_script(text);
    assert_eq!(script.info.play_res_x, Some(1280));
    assert_eq!(script.info.play_res_y, Some(720));
    assert_eq!(script.info.scaled_border_and_shadow, Some(true));
    assert_eq!(script.info.kerning, Some(true));
    assert_eq!(script.info.wrap_style, Some(3));
    assert_eq!(script.info.ycbcr_matrix, Some(YcbcrMatrix::Pc709));
    assert_eq!(script.info.timer, Some(50.5));
    assert_eq!(script.format, ScriptFormat::Ass);

    let matrix = parse_script(
        "[Script Info]\nYCbCr Matrix: TV.601\nScaledBorderAndShadow: 0\nScriptType: v4.00\n",
    );
    assert_eq!(matrix.info.ycbcr_matrix, Some(YcbcrMatrix::Tv601));
    assert_eq!(matrix.info.scaled_border_and_shadow, Some(false));
    // libass leaves Kerning at zero when the header is absent, so the default is not "on".
    assert_eq!(matrix.info.kerning, None);
    assert_eq!(matrix.format, ScriptFormat::Ssa);

    let hdr = parse_script("[Script Info]\nYCbCr Matrix: TV.2020\n");
    assert_eq!(hdr.info.ycbcr_matrix, Some(YcbcrMatrix::Tv2020));

    let unknown = parse_script("[Script Info]\nYCbCr Matrix: something else\n");
    assert_eq!(unknown.info.ycbcr_matrix, Some(YcbcrMatrix::Unknown));
}

#[test]
fn ass_styles_follow_reordered_format() {
    let text = "[V4+ Styles]\n\
        Format: Fontname, Name, Fontsize, Alignment, MarginV, MarginL, MarginR, Encoding, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, PrimaryColour, SecondaryColour, OutlineColour, BackColour\n\
        Style: My Font,Header,36,7,12,3,4,5,-1,-1,1,0,150,50,2.5,15,3,1.5,0.5,&H11223344,&H01020304,&H05060708,&H090A0B0C\n";
    let script = parse_script(text);
    assert_eq!(script.styles.len(), 1);
    let style = &script.styles[0];
    assert_eq!(style.name, "Header");
    assert_eq!(style.font_name, "My Font");
    assert_eq!(style.font_size, 36.0);
    assert_eq!(style.alignment, 7);
    assert_eq!(style.margin_v, 12);
    assert_eq!(style.margin_l, 3);
    assert_eq!(style.margin_r, 4);
    assert_eq!(style.encoding, 5);
    assert!(style.bold);
    assert!(style.italic);
    assert!(style.underline);
    assert!(!style.strikeout);
    assert_eq!(style.scale_x, 1.5);
    assert_eq!(style.scale_y, 0.5);
    assert_eq!(style.spacing, 2.5);
    assert_eq!(style.angle, 15.0);
    assert_eq!(style.border_style, 3);
    assert_eq!(style.outline, 1.5);
    assert_eq!(style.shadow, 0.5);
    assert_eq!(
        style.primary_color,
        Color {
            alpha: 0x11,
            red: 0x44,
            green: 0x33,
            blue: 0x22
        }
    );
    assert_eq!(
        style.secondary_color,
        Color {
            alpha: 1,
            red: 4,
            green: 3,
            blue: 2
        }
    );
    assert_eq!(
        style.outline_color,
        Color {
            alpha: 5,
            red: 8,
            green: 7,
            blue: 6
        }
    );
    assert_eq!(
        style.back_color,
        Color {
            alpha: 9,
            red: 0x0c,
            green: 0x0b,
            blue: 0x0a
        }
    );
}

#[test]
fn ssa_styles_and_marked_events() {
    let text = "[V4 Styles]\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\n\
        Style: Ssa,Serif,20,&HFFFFFF,&H0000FF,&H00FF00,&H000000,-1,0,1,2,3,8,5,6,7,128,0\n\
        [Events]\n\
        Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
        Dialogue: Marked=0,0:00:01.00,0:00:02.00,Ssa,Actor,1,2,3,,Hi\n";
    let script = parse_script(text);
    assert_eq!(script.format, ScriptFormat::Ssa);
    let style = &script.styles[0];
    assert_eq!(style.alignment, 8);
    assert!(style.bold);
    assert_eq!(style.outline_color.alpha, 128);
    assert_eq!(style.primary_color.alpha, 128);
    assert_eq!(style.primary_color.red, 0xff);
    assert_eq!(style.outline_color.green, 0xff);
    assert_eq!(script.events.len(), 1);
    let event = &script.events[0];
    assert_eq!(event.kind, EventKind::Dialogue);
    assert_eq!(event.layer, 0);
    assert_eq!(event.start_cs, 100);
    assert_eq!(event.end_cs, 200);
    assert_eq!(event.name, "Actor");
    assert_eq!(event.text, "Hi");
}

#[test]
fn events_text_keeps_commas_and_comments_parse() {
    let text = "[Events]\n\
        Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
        Dialogue: 0,0:00:01.00,0:00:03.25,Default,Alice,1,2,3,Fade,Hello, world\\NSecond line\n\
        Comment: 0,0:00:07.00,0:00:08.00,Default,,0,0,0,,ignored, comment\n";
    let script = parse_script(text);
    assert_eq!(script.events.len(), 2);
    let event = &script.events[0];
    assert_eq!(event.start_cs, 100);
    assert_eq!(event.end_cs, 325);
    assert_eq!(event.duration_cs(), 225);
    assert_eq!(event.style, "Default");
    assert_eq!(event.name, "Alice");
    assert_eq!(event.margin_l, 1);
    assert_eq!(event.margin_r, 2);
    assert_eq!(event.margin_v, 3);
    assert_eq!(event.effect, "Fade");
    assert_eq!(event.text, "Hello, world\\NSecond line");
    assert_eq!(
        event.spans,
        vec![
            Span::Text("Hello, world".to_string()),
            Span::Break(LineBreak::Hard),
            Span::Text("Second line".to_string()),
        ]
    );
    assert_eq!(script.events[1].kind, EventKind::Comment);
    assert_eq!(script.events[1].text, "ignored, comment");
}

#[test]
fn event_without_text_is_dropped() {
    let text = "[Events]\nFormat: Layer, Start, End\nDialogue: 0,0:00:01.00,0:00:02.00\n";
    assert!(parse_script(text).events.is_empty());

    let fallback = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,fallback format\n";
    let script = parse_script(fallback);
    assert_eq!(script.events.len(), 1);
    assert_eq!(script.events[0].text, "fallback format");
}

#[test]
fn timecodes_are_centiseconds() {
    assert_eq!(parse_timecode("0:00:00.00"), Some(0));
    assert_eq!(parse_timecode("0:00:01.50"), Some(150));
    assert_eq!(parse_timecode("1:02:03.45"), Some(372_345));
    assert_eq!(parse_timecode("0:00:01.5"), Some(105));
    assert_eq!(parse_timecode("0:0:1.2"), Some(102));
    assert_eq!(parse_timecode("0:00:01.005"), Some(105));
    assert_eq!(parse_timecode("0:00:01"), None);
    assert_eq!(parse_timecode("0:00:01."), None);
    assert_eq!(parse_timecode("junk"), None);
    assert_eq!(parse_timecode("-1:00:00.00"), None);
}

#[test]
fn uuencode_decodes_ass_streams() {
    assert_eq!(decode_uuencode("16.4)1"), b"ASS!");
    assert_eq!(decode_uuencode("2UF'/!"), b"GIF8");
    assert_eq!(decode_uuencode(""), b"");
    assert_eq!(decode_uuencode("!!"), b"\0");
    assert_eq!(decode_uuencode("!!!"), b"\0\0");
    assert_eq!(
        decode_uuencode("!1)$\"!5'\"QA*#AM-$1Y0\r\n%\"%3%R16&B=9'2I<(\"U"),
        (1u8..=29).collect::<Vec<u8>>()
    );
    assert_eq!(
        roundtrip(&(0u8..=255).collect::<Vec<u8>>()),
        (0u8..=255).collect::<Vec<u8>>()
    );
}

#[test]
fn embedded_fonts_and_graphics_decode() {
    let text = "[Fonts]\n\
        fontname: one.ttf\n\
        16.4)1\n\
        fontname: two.ttf\n\
        2UF'/!\n\
        [Graphics]\n\
        filename: image.gif\n\
        2UF'/!\n";
    let script = parse_script(text);
    assert_eq!(script.fonts.len(), 2);
    assert_eq!(script.fonts[0].name, "one.ttf");
    assert_eq!(script.fonts[0].data, b"ASS!");
    assert_eq!(script.fonts[1].name, "two.ttf");
    assert_eq!(script.fonts[1].data, b"GIF8");
    assert_eq!(script.graphics.len(), 1);
    assert_eq!(script.graphics[0].name, "image.gif");
    assert_eq!(script.graphics[0].data, b"GIF8");
}

#[test]
fn text_escapes_and_blocks() {
    assert_eq!(
        parse_text("a\\Nb\\nc\\hd\\{e\\}f\\qg\tz"),
        vec![
            Span::Text("a".to_string()),
            Span::Break(LineBreak::Hard),
            Span::Text("b".to_string()),
            Span::Break(LineBreak::Soft),
            Span::Text("c".to_string()),
            Span::HardSpace,
            Span::Text("d{e}f\\qg z".to_string()),
        ]
    );
    assert_eq!(
        parse_text("{unclosed"),
        vec![Span::Text("{unclosed".to_string())]
    );
    assert_eq!(parse_text("a{}b"), vec![Span::Text("ab".to_string())]);
    assert_eq!(parse_text("a{\\zzz}b"), vec![Span::Text("ab".to_string())]);
    assert_eq!(
        parse_text("a{\\pos(1,2)}b"),
        vec![
            Span::Text("a".to_string()),
            Span::Tags(vec![Tag::Position { x: 1.0, y: 2.0 }]),
            Span::Text("b".to_string()),
        ]
    );
}

#[test]
fn malformed_override_tags_follow_libass() {
    assert_eq!(
        parse_text("{\\fs20abc}X"),
        vec![
            Span::Tags(vec![Tag::FontSize(FontSizeChange::Set(20.0))]),
            Span::Text("X".to_string()),
        ]
    );
    assert_eq!(
        parse_text("{\\pos(10,20}text"),
        vec![
            Span::Tags(vec![Tag::Position { x: 10.0, y: 20.0 }]),
            Span::Text("text".to_string()),
        ]
    );
    assert_eq!(
        parse_text("{\\t(\\fs20}text"),
        vec![
            Span::Tags(vec![Tag::Transform(Transform {
                start_ms: 0,
                end_ms: 0,
                accel: 1.0,
                tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))],
            })]),
            Span::Text("text".to_string()),
        ]
    );
    assert!(all("\\zzz10").is_empty());
    assert!(all("\\move(10,20)").is_empty());
    assert!(all("\\clip(1,2,3)").is_empty());
    assert!(all("\\pos(1)").is_empty());
}

#[test]
fn font_name_and_reset_tags() {
    assert_eq!(
        single("\\fnArial Black"),
        Tag::FontName(Some("Arial Black".to_string()))
    );
    assert_eq!(
        single("\\fn Arial Black"),
        Tag::FontName(Some("Arial Black".to_string()))
    );
    assert_eq!(single("\\fn"), Tag::FontName(None));
    assert_eq!(single("\\fn0"), Tag::FontName(None));
    assert_eq!(single("\\rSigns"), Tag::Reset(Some("Signs".to_string())));
    assert_eq!(single("\\r"), Tag::Reset(None));
}

#[test]
fn numeric_and_flag_tags() {
    assert_eq!(single("\\b0"), Tag::Bold(Some(0)));
    assert_eq!(single("\\b1"), Tag::Bold(Some(1)));
    assert_eq!(single("\\b700"), Tag::Bold(Some(700)));
    assert_eq!(single("\\b2"), Tag::Bold(None));
    assert_eq!(single("\\b"), Tag::Bold(None));
    assert_eq!(single("\\i1"), Tag::Italic(Some(true)));
    assert_eq!(single("\\i2"), Tag::Italic(None));
    assert_eq!(single("\\s0"), Tag::Strikeout(Some(false)));
    assert_eq!(single("\\u1"), Tag::Underline(Some(true)));
    assert_eq!(single("\\fs18"), Tag::FontSize(FontSizeChange::Set(18.0)));
    assert_eq!(
        single("\\fs+10"),
        Tag::FontSize(FontSizeChange::Scale(10.0))
    );
    assert_eq!(
        single("\\fs-10"),
        Tag::FontSize(FontSizeChange::Scale(-10.0))
    );
    assert_eq!(single("\\fs0"), Tag::FontSize(FontSizeChange::Style));
    assert_eq!(single("\\fs"), Tag::FontSize(FontSizeChange::Style));
    assert_eq!(single("\\fsp4"), Tag::FontSpacing(Some(4.0)));
    assert_eq!(single("\\fsp"), Tag::FontSpacing(None));
    assert_eq!(single("\\fscx120"), Tag::ScaleX(Some(1.2)));
    assert_eq!(single("\\fscx-50"), Tag::ScaleX(Some(0.0)));
    assert_eq!(single("\\fscx"), Tag::ScaleX(None));
    assert_eq!(single("\\fscy80"), Tag::ScaleY(Some(0.8)));
    assert_eq!(single("\\fsc"), Tag::ResetScale);
    assert_eq!(
        single("\\frx15"),
        Tag::Rotation {
            axis: RotationAxis::X,
            degrees: Some(15.0)
        }
    );
    assert_eq!(
        single("\\fry"),
        Tag::Rotation {
            axis: RotationAxis::Y,
            degrees: None
        }
    );
    assert_eq!(
        single("\\fr45"),
        Tag::Rotation {
            axis: RotationAxis::Z,
            degrees: Some(45.0)
        }
    );
    assert_eq!(single("\\fax"), Tag::ShearX(0.0));
    assert_eq!(single("\\fay2.5"), Tag::ShearY(2.5));
}

#[test]
fn border_shadow_blur_and_bevel_tags() {
    assert_eq!(
        single("\\bord-4"),
        Tag::Border {
            axis: Axis::Both,
            width: Some(0.0)
        }
    );
    assert_eq!(
        single("\\xbord2.5"),
        Tag::Border {
            axis: Axis::X,
            width: Some(2.5)
        }
    );
    assert_eq!(
        single("\\ybord"),
        Tag::Border {
            axis: Axis::Y,
            width: None
        }
    );
    assert_eq!(
        single("\\shad-1"),
        Tag::Shadow {
            axis: Axis::Both,
            offset: Some(0.0)
        }
    );
    assert_eq!(
        single("\\xshad-4.5"),
        Tag::Shadow {
            axis: Axis::X,
            offset: Some(-4.5)
        }
    );
    assert_eq!(single("\\blur-5"), Tag::Blur(0.0));
    assert_eq!(single("\\blur1000"), Tag::Blur(100.0));
    assert_eq!(single("\\blur"), Tag::Blur(0.0));
    assert_eq!(single("\\be0.7"), Tag::Bevel(1));
    assert_eq!(single("\\be-0.6"), Tag::Bevel(0));
    assert_eq!(single("\\be1000"), Tag::Bevel(127));
    assert_eq!(single("\\be"), Tag::Bevel(0));
    assert_eq!(single("\\fe5"), Tag::FontEncoding(Some(5)));
    assert_eq!(single("\\fe"), Tag::FontEncoding(None));
}

#[test]
fn colour_and_alpha_tags() {
    assert_eq!(
        single("\\c&H112233&"),
        Tag::Color {
            target: ColorTarget::Primary,
            color: Some(Color {
                alpha: 0,
                red: 0x33,
                green: 0x22,
                blue: 0x11
            })
        }
    );
    assert_eq!(
        single("\\1c&H112233"),
        Tag::Color {
            target: ColorTarget::Primary,
            color: Some(Color {
                alpha: 0,
                red: 0x33,
                green: 0x22,
                blue: 0x11
            })
        }
    );
    assert_eq!(
        single("\\2cH102030"),
        Tag::Color {
            target: ColorTarget::Secondary,
            color: Some(Color {
                alpha: 0,
                red: 0x30,
                green: 0x20,
                blue: 0x10
            })
        }
    );
    assert_eq!(
        single("\\c"),
        Tag::Color {
            target: ColorTarget::Primary,
            color: None
        }
    );
    assert_eq!(
        single("\\alpha&H80&"),
        Tag::Alpha {
            target: AlphaTarget::All,
            alpha: Some(0x80)
        }
    );
    assert_eq!(
        single("\\1a&H20"),
        Tag::Alpha {
            target: AlphaTarget::Primary,
            alpha: Some(0x20)
        }
    );
    assert_eq!(
        single("\\4a80"),
        Tag::Alpha {
            target: AlphaTarget::Back,
            alpha: Some(0x80)
        }
    );
    assert_eq!(
        single("\\alpha"),
        Tag::Alpha {
            target: AlphaTarget::All,
            alpha: None
        }
    );
}

#[test]
fn alignment_and_karaoke_tags() {
    assert_eq!(single("\\an8"), Tag::Alignment(Some(Alignment::Numpad(8))));
    assert_eq!(single("\\an0"), Tag::Alignment(None));
    assert_eq!(single("\\a4"), Tag::Alignment(Some(Alignment::Legacy(5))));
    assert_eq!(single("\\a9"), Tag::Alignment(Some(Alignment::Legacy(9))));
    assert_eq!(single("\\a12"), Tag::Alignment(None));
    assert_eq!(
        single("\\k50"),
        Tag::Karaoke {
            kind: KaraokeKind::Instant,
            duration_cs: 50.0
        }
    );
    assert_eq!(
        single("\\K"),
        Tag::Karaoke {
            kind: KaraokeKind::Sweep,
            duration_cs: 100.0
        }
    );
    assert_eq!(
        single("\\kf25"),
        Tag::Karaoke {
            kind: KaraokeKind::Sweep,
            duration_cs: 25.0
        }
    );
    assert_eq!(
        single("\\ko"),
        Tag::Karaoke {
            kind: KaraokeKind::Outline,
            duration_cs: 100.0
        }
    );
    assert_eq!(single("\\kt30"), Tag::KaraokeTiming { offset_cs: 30.0 });
    assert_eq!(single("\\q2"), Tag::WrapStyle(Some(2)));
    assert_eq!(single("\\q9"), Tag::WrapStyle(None));
    assert_eq!(single("\\q"), Tag::WrapStyle(None));
}

#[test]
fn position_move_origin_and_fades() {
    assert_eq!(
        single("\\move(10,20,30,40,500,100)"),
        Tag::Move {
            x1: 10.0,
            y1: 20.0,
            x2: 30.0,
            y2: 40.0,
            t1: Some(100),
            t2: Some(500)
        }
    );
    assert_eq!(
        single("\\move(10,20,30,40)"),
        Tag::Move {
            x1: 10.0,
            y1: 20.0,
            x2: 30.0,
            y2: 40.0,
            t1: None,
            t2: None
        }
    );
    assert_eq!(single("\\org(5,6)"), Tag::Origin { x: 5.0, y: 6.0 });
    assert_eq!(
        single("\\fad(200,300)"),
        Tag::FadeSimple {
            in_ms: 200,
            out_ms: 300
        }
    );
    assert_eq!(
        single("\\fade(200,300)"),
        Tag::FadeSimple {
            in_ms: 200,
            out_ms: 300
        }
    );
    assert_eq!(
        single("\\fade(255,0,255,0,500,1000,1500)"),
        Tag::Fade(Fade {
            start_alpha: 255,
            mid_alpha: 0,
            end_alpha: 255,
            times: [0, 500, 1000, 1500]
        })
    );
}

#[test]
fn clipper_and_drawing_tags() {
    assert_eq!(
        single("\\clip(1,2,3,4)"),
        Tag::Clip {
            inverse: false,
            shape: ClipShape::Rectangle {
                x0: 1,
                y0: 2,
                x1: 3,
                y1: 4
            }
        }
    );
    assert_eq!(
        single("\\iclip(10,20,30,40)"),
        Tag::Clip {
            inverse: true,
            shape: ClipShape::Rectangle {
                x0: 10,
                y0: 20,
                x1: 30,
                y1: 40
            }
        }
    );
    assert_eq!(
        single("\\clip(m 0 0 l 10 0 10 10)"),
        Tag::Clip {
            inverse: false,
            shape: ClipShape::Drawing {
                scale: 1,
                commands: "m 0 0 l 10 0 10 10".to_string()
            }
        }
    );
    assert_eq!(
        single("\\clip(2,m 0 0 l 10 0)"),
        Tag::Clip {
            inverse: false,
            shape: ClipShape::Drawing {
                scale: 2,
                commands: "m 0 0 l 10 0".to_string()
            }
        }
    );
    assert_eq!(single("\\p2"), Tag::DrawingScale(2));
    assert_eq!(single("\\p-1"), Tag::DrawingScale(0));
    assert_eq!(single("\\p"), Tag::DrawingScale(0));
    assert_eq!(single("\\pbo-12.5"), Tag::BaselineOffset(-12.5));
}

#[test]
fn transform_timing_and_nesting() {
    assert_eq!(
        single("\\t(100,500,\\fs20)"),
        Tag::Transform(Transform {
            start_ms: 100,
            end_ms: 500,
            accel: 1.0,
            tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))]
        })
    );
    assert_eq!(
        single("\\t(100,500,2,\\fs20)"),
        Tag::Transform(Transform {
            start_ms: 100,
            end_ms: 500,
            accel: 2.0,
            tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))]
        })
    );
    assert_eq!(
        single("\\t(500,\\fs20)"),
        Tag::Transform(Transform {
            start_ms: 0,
            end_ms: 0,
            accel: 500.0,
            tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))]
        })
    );
    assert_eq!(
        single("\\t(0.5,1.5,\\fs20)"),
        Tag::Transform(Transform {
            start_ms: 0,
            end_ms: 1,
            accel: 1.0,
            tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))]
        })
    );
    assert_eq!(
        single("\\t(\\fs20)"),
        Tag::Transform(Transform {
            start_ms: 0,
            end_ms: 0,
            accel: 1.0,
            tags: vec![Tag::FontSize(FontSizeChange::Set(20.0))]
        })
    );
    assert_eq!(
        single("\\t(0,1000,\\fs24\\t(0,500,\\b1))"),
        Tag::Transform(Transform {
            start_ms: 0,
            end_ms: 1000,
            accel: 1.0,
            tags: vec![
                Tag::FontSize(FontSizeChange::Set(24.0)),
                Tag::Transform(Transform {
                    start_ms: 0,
                    end_ms: 500,
                    accel: 1.0,
                    tags: vec![Tag::Bold(Some(1))]
                })
            ]
        })
    );
    assert!(all("\\t").is_empty());
    assert!(all("\\t(100,500)").is_empty());
}

#[test]
fn arbitrary_input_never_panics() {
    const ALPHABET: &[u8] = b"{}\\()&H,+-.0123456789abcfhknstxyzNKT[] \t\r\nABCDEF*#;:";
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state
    };
    for _ in 0..600 {
        let length = (next() % 200) as usize;
        let mut text = String::new();
        for _ in 0..length {
            text.push(ALPHABET[(next() as usize) % ALPHABET.len()] as char);
        }
        let _ = parse_text(&text);
        let _ = parse_script(&text);
        let _ = parse_timecode(&text);
    }
}

fn roundtrip(data: &[u8]) -> Vec<u8> {
    let encoded = encode(data, 80);
    decode_uuencode(&encoded)
}

fn encode(data: &[u8], width: usize) -> String {
    let mut out = String::new();
    let mut written = 0usize;
    for position in (0..data.len()).step_by(3) {
        let mut source = [0u8; 3];
        let take = (data.len() - position).min(3);
        source[..take].copy_from_slice(&data[position..position + take]);
        let group = [
            source[0] >> 2,
            ((source[0] & 0x03) << 4) | (source[1] >> 4),
            ((source[1] & 0x0f) << 2) | (source[2] >> 6),
            source[2] & 0x3f,
        ];
        for &byte in group.iter().take(take + 1) {
            out.push(char::from(byte + 33));
            written += 1;
            if written == width && position + 3 < data.len() {
                written = 0;
                out.push('\n');
            }
        }
    }
    out
}
