//! Matroska ASS packet ingestion for the player's streaming renderer.
use rpv_ass::{EventKind, Span, Tag, parse_packet};
use rpv_core::{Packet, Rational};

fn packet(text: &[u8]) -> Packet {
    Packet {
        stream: 3,
        pts: Some(12_345),
        dts: None,
        duration: Some(417),
        keyframe: true,
        data: text.to_vec(),
    }
}
const MS: Rational = Rational { num: 1, den: 1000 };

#[test]
fn matroska_fields_keep_order_style_and_override_tags() {
    let event = parse_packet(
        &packet(b"42,3,Signs,Alice,10,20,30,,{\\an8}Hello, world\\NNext"),
        MS,
    )
    .unwrap();
    assert_eq!(event.read_order, 42);
    assert_eq!((event.start_ms, event.end_ms), (12_345, 12_762));
    assert_eq!(event.event.kind, EventKind::Dialogue);
    assert_eq!(event.event.layer, 3);
    assert_eq!(event.event.style, "Signs");
    assert_eq!(event.event.name, "Alice");
    assert_eq!(
        (
            event.event.margin_l,
            event.event.margin_r,
            event.event.margin_v
        ),
        (10, 20, 30)
    );
    assert_eq!(event.event.text, "{\\an8}Hello, world\\NNext");
    assert!(event.event.spans.iter().any(
        |s| matches!(s, Span::Tags(tags) if tags.iter().any(|t| matches!(t, Tag::Alignment(_))))
    ));
}

#[test]
fn malformed_or_unbounded_packet_times_do_not_invent_a_visible_event() {
    let good = packet(b"0,0,Default,,0,0,0,,Text");
    for data in [
        b"missing fields".as_slice(),
        b"bad,0,Default,,0,0,0,,Text".as_slice(),
    ] {
        let mut p = good.clone();
        p.data = data.to_vec();
        assert!(parse_packet(&p, MS).is_none());
    }
    for duration in [None, Some(0), Some(-1)] {
        let mut p = good.clone();
        p.duration = duration;
        assert!(parse_packet(&p, MS).is_none());
    }
    let mut huge = good.clone();
    huge.pts = Some(i64::MAX);
    assert!(
        parse_packet(
            &huge,
            Rational {
                num: i64::MAX,
                den: 1
            }
        )
        .is_none()
    );
    let mut p = good.clone();
    p.pts = None;
    assert!(parse_packet(&p, MS).is_none());
    for tb in [
        Rational { num: 1, den: 0 },
        Rational { num: -1, den: 1 },
        Rational {
            num: i64::MAX,
            den: 1,
        },
    ] {
        assert!(parse_packet(&good, tb).is_none());
    }
}

#[test]
fn packets_preserve_negative_and_sub_centisecond_timing() {
    let mut p = packet(b"0,0,Default,,0,0,0,,Text");
    p.pts = Some(-5);
    p.duration = Some(41);
    let event = parse_packet(&p, MS).unwrap();
    assert_eq!((event.start_ms, event.end_ms), (-5, 36));
    p.pts = Some(30_000);
    p.duration = Some(1001);
    let event = parse_packet(
        &p,
        Rational {
            num: 1,
            den: 30_000,
        },
    )
    .unwrap();
    assert_eq!((event.start_ms, event.end_ms), (1000, 1033));
}
