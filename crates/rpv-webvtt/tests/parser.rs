//! Unit coverage for every cue setting, every cue text tag and the file parser's tolerance.

use rpv_webvtt::{
    Align, CueNode, LineAlign, PositionAlign, Scroll, Vertical, parse_bytes, parse_timestamp,
};

fn parse(text: &str) -> rpv_webvtt::Document {
    parse_bytes(text.as_bytes()).expect("valid WebVTT")
}

fn cue(text: &str) -> rpv_webvtt::Cue {
    parse(text).cues.remove(0)
}

fn settings(line: &str) -> rpv_webvtt::Settings {
    cue(&format!("WEBVTT\n\n00:00.000 --> 00:01.000 {line}\nx\n")).settings
}

#[test]
fn timestamps_accept_both_forms_and_reject_bad_fractions() {
    assert_eq!(parse_timestamp("00:01.000"), Some(1000));
    assert_eq!(parse_timestamp("01:02:03.004"), Some(3_723_004));
    assert_eq!(parse_timestamp("59:00.123"), Some(3_540_123));
    assert_eq!(parse_timestamp("1:23:45.678"), Some(5_025_678));
    assert_eq!(parse_timestamp("00:01.00"), None);
    assert_eq!(parse_timestamp("00:01.0000"), None);
    assert_eq!(parse_timestamp("00:60.000"), None);
    assert_eq!(parse_timestamp("0:01.000"), None);
    assert_eq!(parse_timestamp("00:01"), None);
}

#[test]
fn header_signature_notes_styles_and_regions_are_stored() {
    let document = parse(
        "\u{feff}WEBVTT - title\r\nKind: captions\r\n\r\nNOTE first\r\ncomment\r\n\r\n\
         STYLE\r\n::cue { color: red }\r\n\r\n\
         REGION\r\nid:fred width:40% lines:3 regionanchor:0%,100% viewportanchor:10%,90% scroll:up\r\n\r\n\
         00:00.000 --> 00:01.000\r\nhello\r\n",
    );
    assert_eq!(document.header.signature, "WEBVTT - title");
    assert_eq!(document.header.lines, ["Kind: captions"]);
    assert_eq!(document.notes, ["first\ncomment"]);
    assert_eq!(document.styles, ["::cue { color: red }"]);
    assert_eq!(
        document.regions,
        [rpv_webvtt::Region {
            id: "fred".into(),
            width: 40.0,
            lines: 3,
            region_anchor: (0.0, 100.0),
            viewport_anchor: (10.0, 90.0),
            scroll: Scroll::Up,
        }]
    );
    assert_eq!(document.cues.len(), 1);
    assert_eq!(document.cues[0].payload, "hello");
}

#[test]
fn cue_identifier_and_defaults() {
    let parsed = cue("WEBVTT\n\nintro\n00:01.500 --> 00:03.250\nline one\nline two\n");
    assert_eq!(parsed.identifier.as_deref(), Some("intro"));
    assert_eq!((parsed.start_ms, parsed.end_ms), (1500, 3250));
    assert_eq!(parsed.payload, "line one\nline two");
    assert_eq!(parsed.settings, rpv_webvtt::Settings::default());
}

#[test]
fn every_setting_is_typed() {
    let vertical = settings("vertical:rl");
    assert_eq!(vertical.vertical, Some(Vertical::Rl));
    assert_eq!(settings("vertical:lr").vertical, Some(Vertical::Lr));
    assert_eq!(settings("vertical:xx").vertical, None);

    let line = settings("line:-1").line.expect("line number");
    assert_eq!(
        (line.value, line.snap_to_lines, line.align),
        (-1.0, true, LineAlign::Start)
    );
    let line = settings("line:25%,center").line.expect("line percentage");
    assert_eq!(
        (line.value, line.snap_to_lines, line.align),
        (25.0, false, LineAlign::Center)
    );
    let line = settings("line:0,end").line.expect("line end");
    assert_eq!((line.value, line.align), (0.0, LineAlign::End));
    assert!(settings("line:25%,bogus").line.is_none());
    assert!(settings("line:101%").line.is_none());
    assert!(settings("line:.5").line.is_none());

    let position = settings("position:20%").position.expect("position");
    assert_eq!(
        (position.value, position.align),
        (20.0, PositionAlign::Auto)
    );
    let position = settings("position:20%,line-right")
        .position
        .expect("position align");
    assert_eq!(
        (position.value, position.align),
        (20.0, PositionAlign::LineRight)
    );
    assert!(settings("position:20%,center,extra").position.is_none());

    assert_eq!(settings("size:60%").size, 60.0);
    assert_eq!(settings("size:bogus").size, 100.0);
    assert_eq!(settings("align:left").align, Align::Left);
    assert_eq!(settings("align:right").align, Align::Right);
    assert_eq!(settings("align:start").align, Align::Start);
    assert_eq!(settings("align:end").align, Align::End);
    assert_eq!(settings("align:bogus").align, Align::Center);
}

#[test]
fn bad_settings_do_not_discard_the_good_ones() {
    let settings = settings("bogus:1 vertical:rl size:nope align:end");
    assert_eq!(settings.vertical, Some(Vertical::Rl));
    assert_eq!(settings.size, 100.0);
    assert_eq!(settings.align, Align::End);
}

#[test]
fn region_reference_is_resolved_and_invalidated() {
    let text = "\
WEBVTT

REGION
id:fred width:40% lines:3

00:00.000 --> 00:01.000 region:fred
x

00:01.000 --> 00:02.000 region:fred size:50%
y

00:02.000 --> 00:03.000 size:50% region:fred
z

00:03.000 --> 00:04.000 region:fred vertical:rl
w

00:04.000 --> 00:05.000 region:fred line:0
v

00:05.000 --> 00:06.000 region:missing
u
";
    let cues = parse(text).cues;
    assert_eq!(cues[0].settings.region.as_deref(), Some("fred"));
    assert_eq!(cues[1].settings.region, None);
    assert_eq!(cues[2].settings.region.as_deref(), Some("fred"));
    assert_eq!(cues[3].settings.region, None);
    assert_eq!(cues[4].settings.region, None);
    assert_eq!(cues[5].settings.region, None);
}

#[test]
fn every_text_tag_and_entity_is_parsed() {
    let cue = cue("WEBVTT\n\n00:00.000 --> 00:05.000\n\
         <b>B</b><i>I</i><u>U</u><c.red.big>C</c><v.loud Roger>V</v>\
         <lang ja>L</lang><ruby>愛<rt>あい</rt></ruby><00:01.000>T\
         &amp;&lt;&gt;&nbsp;&lrm;&rlm;&#233;&#x1F600;\n");
    assert!(matches!(&cue.text[0], CueNode::Bold { .. }));
    assert!(matches!(&cue.text[1], CueNode::Italic { .. }));
    assert!(matches!(&cue.text[2], CueNode::Underline { .. }));
    assert!(matches!(&cue.text[3], CueNode::Class { classes, .. } if classes == &["red", "big"]));
    assert!(
        matches!(&cue.text[4], CueNode::Voice { name, classes, .. } if name == "Roger" && classes == &["loud"])
    );
    assert!(matches!(&cue.text[5], CueNode::Lang { language, .. } if language == "ja"));
    assert!(matches!(&cue.text[6], CueNode::Ruby { .. }));
    assert!(matches!(&cue.text[7], CueNode::Timestamp(1000)));
    assert_eq!(
        cue.plain_text(),
        "BIUCVL愛あいT&<>\u{a0}\u{200e}\u{200f}é😀"
    );
    assert_eq!(cue.chapter_text(), "BIUCVL愛T&<>\u{a0}\u{200e}\u{200f}é😀");
}

#[test]
fn malformed_cues_and_tags_do_not_stop_the_file() {
    let document = parse(
        "WEBVTT\n\n\
         00:00.000 --> nope\nbad timing\n\n\
         00:01.000 --> 00:02.000\n<v Roger<b>unclosed <unknown>text\n\n\
         00:03.000 --> 00:04.000\n&nope; &ampx &#xZZ;\n",
    );
    assert_eq!(document.cues.len(), 2);
    assert_eq!(document.cues[0].plain_text(), "unclosed text");
    assert_eq!(document.cues[1].plain_text(), "&nope; &ampx &#xZZ;");
}

#[test]
fn a_missing_signature_rejects_the_file() {
    assert!(parse_bytes(b"00:00.000 --> 00:01.000\nx\n").is_err());
    assert!(parse_bytes(b"WEBVTTX\n\n00:00.000 --> 00:01.000\nx\n").is_err());
    assert!(parse_bytes(b"WEBVTT").is_ok());
    assert!(parse_bytes(b"WEBVTT\tok\n\n00:00.000 --> 00:01.000\nx\n").is_ok());
}

#[test]
fn style_and_region_blocks_after_the_first_cue_are_ignored_as_the_spec_says() {
    let document = parse(
        "WEBVTT\n\n00:00.000 --> 00:01.000\nx\n\nSTYLE\n::cue {}\n\nREGION\nid:a width:10%\n",
    );
    assert!(document.styles.is_empty());
    assert!(document.regions.is_empty());
    assert_eq!(document.cues.len(), 1);
}
