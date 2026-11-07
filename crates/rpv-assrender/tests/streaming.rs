//! Streaming ASS delivery without rebuilding font discovery or replaying old dialogues.
use rpv_ass::{PacketEvent, parse_packet, parse_script};
use rpv_assrender::{FontSelector, Renderer};
use rpv_core::{Packet, Rational};
use std::sync::Arc;

const HEADER: &str = "[Script Info]\nPlayResX: 384\nPlayResY: 288\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, BorderStyle, Outline, Shadow, Alignment\nStyle: Default,Arial,20,&H00FFFFFF,&H00000000,&H00000000,1,0,0,7\n[Events]\n";
fn renderer() -> Renderer {
    let script = parse_script(HEADER);
    Renderer::new(&script, FontSelector::new(&[], &[]))
}
fn event(order: u32, start: i64, duration: i64, color: &str) -> PacketEvent {
    parse_packet(&Packet {
        stream: 2, pts: Some(start), dts: None, duration: Some(duration), keyframe: true,
        data: format!("{order},0,Default,,0,0,0,,{{\\p1\\an7\\pos(10,10)\\c{color}}}m 0 0 l 60 0 60 40 0 40").into_bytes(),
    }, Rational { num: 1, den: 1000 }).unwrap()
}

#[test]
fn arriving_dialogue_invalidates_empty_frame_and_reuses_static_images() {
    let mut r = renderer();
    assert!(r.render(1000).images.is_empty());
    assert!(r.push_event(&event(42, 1000, 1000, "&HFFFFFF&")));
    let first = r.render(1000);
    assert!(first.changed);
    assert!(!first.images.is_empty());
    let repeated = r.render(1001);
    assert!(!repeated.changed);
    assert!(Arc::ptr_eq(&first.images, &repeated.images));
    assert!(r.render(2000).images.is_empty());
}

#[test]
fn duplicate_packet_does_not_double_blend_and_seek_clears_old_images() {
    let mut r = renderer();
    let e = event(7, 1000, 1000, "&HFFFFFF&");
    assert!(r.push_event(&e));
    let before = r.render(1100);
    assert!(!r.push_event(&e));
    let repeated = r.render(1100);
    assert!(!repeated.changed);
    assert_eq!(before.images.len(), repeated.images.len());
    r.clear_events();
    let clear = r.render(1100);
    assert!(clear.changed);
    assert!(clear.images.is_empty());
    assert!(!r.render(1101).changed);
    assert!(
        r.push_event(&e),
        "the same ReadOrder may be replayed after seek"
    );
    let replay = r.render(1100);
    assert!(!replay.images.is_empty());
    assert!(
        Arc::ptr_eq(&before.images[0].mask, &replay.images[0].mask),
        "seek must retain the raster cache and font catalog"
    );
}

#[test]
fn exact_packet_ms_are_used_instead_of_truncated_file_centiseconds() {
    let mut r = renderer();
    assert!(r.push_event(&event(9, 1005, 11, "&HFFFFFF&")));
    assert!(r.render(1004).images.is_empty());
    assert!(!r.render(1005).images.is_empty());
    assert!(!r.render(1015).images.is_empty());
    assert!(r.render(1016).images.is_empty());
}

#[test]
fn late_earlier_event_keeps_layer_and_read_order_blend_order() {
    let mut r = renderer();
    assert!(r.push_event(&event(42, 1000, 1000, "&H0000FF&")));
    assert!(r.push_event(&event(1, 1000, 1000, "&H00FF00&")));
    let frame = r.render(1000);
    let colors: Vec<_> = frame.images.iter().map(|image| image.color).collect();
    assert!(colors.contains(&0x00ff_0000));
    assert!(colors.contains(&0xff00_0000));
    assert_eq!(colors.last(), Some(&0xff00_0000));
}

#[test]
fn packet_style_uses_the_tracks_codec_private_style() {
    let script = parse_script(&HEADER.replace("&H00FFFFFF", "&H000000FF"));
    let mut r = Renderer::new(&script, FontSelector::new(&[], &[]));
    let mut e = event(1, 1000, 1000, "&HFFFFFF&");
    e.event.text = "{\\p1\\an7\\pos(10,10)}m 0 0 l 60 0 60 40 0 40".to_string();
    e.event.spans = rpv_ass::parse_text(&e.event.text);
    assert!(r.push_event(&e));
    let frame = r.render(1000);
    assert!(!frame.images.is_empty());
    assert_eq!(
        frame.images.last().unwrap().color,
        0xff00_0000,
        "the fill uses the CodecPrivate style; shadow masks may remain black"
    );
}
