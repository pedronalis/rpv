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

/// CPU-only ingestion probe; real files are opt-in and never required by the suite.
#[test]
#[ignore = "set RPV_INGEST_ASS to an extracted ASS file, then run --ignored --nocapture"]
fn measure_streaming_ingestion() {
    use std::time::{Duration, Instant};
    let mut script = parse_script(HEADER);
    if let Ok(path) = std::env::var("RPV_INGEST_ASS") {
        script = parse_script(&std::fs::read_to_string(path).unwrap());
    } else {
        script.events = (0..10_000)
            .map(|n| {
                let mut e = event(n, i64::from(n) * 100, 500, "&HFFFFFF&").event;
                e.start_cs = n * 10;
                e.end_cs = n * 10 + 50;
                e
            })
            .collect();
    }
    let packets: Vec<_> = script
        .events
        .iter()
        .enumerate()
        .map(|(n, e)| PacketEvent {
            read_order: n as u32,
            start_ms: i64::from(e.start_cs) * 10,
            end_ms: i64::from(e.end_cs) * 10,
            event: e.clone(),
        })
        .collect();
    script.events.clear();
    let mut r = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
    let mut windows = [Duration::ZERO; 2];
    for (batch, chunk) in packets.chunks(32).enumerate() {
        let last = (batch * 32 + chunk.len()).min(packets.len());
        let start = packets[last - 1].start_ms - 120_000;
        let retained: Vec<_> = packets[..last]
            .iter()
            .filter(|e| e.end_ms > start)
            .collect();
        let now = Instant::now();
        r.sync_events(&retained);
        windows[usize::from(last > packets.len() / 2)] += now.elapsed();
    }
    eprintln!(
        "ingestion events={} first_half_ms={:.3} second_half_ms={:.3}",
        packets.len(),
        windows[0].as_secs_f64() * 1000.0,
        windows[1].as_secs_f64() * 1000.0
    );
}

#[test]
fn streaming_snapshot_removes_old_events_without_replaying_unchanged_masks() {
    let mut r = renderer();
    let old = event(1, 1000, 2000, "&HFFFFFF&");
    let next = event(2, 1000, 2000, "&H0000FF&");
    assert!(r.sync_events(&[&old]));
    let first = r.render(1100);
    assert!(!r.sync_events(&[&old, &old]));
    let unchanged = r.render(1100);
    assert!(Arc::ptr_eq(&first.images, &unchanged.images));
    assert!(r.sync_events(&[&next]));
    let replacement = r.render(1100);
    assert_eq!(replacement.images.len(), first.images.len());
    assert_eq!(replacement.images.last().unwrap().color, 0xff00_0000);
    assert!(r.sync_events(&[]));
    assert!(r.render(1100).images.is_empty());
    assert!(r.sync_events(&[&old]), "a pruned ReadOrder may be replayed");
    let replay = r.render(1100);
    assert!(Arc::ptr_eq(&first.images[0].mask, &replay.images[0].mask));
}

#[test]
fn external_layout_moves_pixels_and_cannot_poison_the_native_render_cache() {
    let mut r = renderer();
    r.push_event(&event(1, 1000, 1000, "&HFFFFFF&"));
    let original = r.render(1000);
    let mut layout = r.layout(1000);
    for e in &mut layout.events {
        for g in &mut e.glyphs {
            g.x += 23.0;
        }
    }
    let moved = r.render_layout(&layout);
    assert_eq!(moved.images[0].x, original.images[0].x + 23);
    assert!(moved.changed);
    let restored = r.render(1001);
    assert_eq!(
        restored.images[0].x, original.images[0].x,
        "external layout escaped into native ASS cache"
    );
    assert!(restored.changed);
}

#[test]
fn inspecting_geometry_before_first_render_cannot_hide_the_frame() {
    let mut r = renderer();
    r.push_event(&event(1, 1000, 1000, "&HFFFFFF&"));
    assert!(!r.layout(1000).events.is_empty());
    assert!(
        !r.render(1000).images.is_empty(),
        "layout inspection poisoned the empty-image fast path"
    );
}

#[test]
fn checking_visibility_before_first_render_cannot_hide_the_frame() {
    let mut r = renderer();
    r.push_event(&event(1, 1000, 1000, "&HFFFFFF&"));
    assert!(r.has_visible_events(1000));
    assert!(!r.render(1000).images.is_empty());
}

#[test]
fn checking_visibility_at_eof_cannot_keep_an_expired_frame() {
    let mut r = renderer();
    r.push_event(&event(1, 1000, 1000, "&HFFFFFF&"));
    assert!(!r.render(1000).images.is_empty());
    assert!(!r.has_visible_events(2000));
    assert!(r.render(2001).images.is_empty());
}
