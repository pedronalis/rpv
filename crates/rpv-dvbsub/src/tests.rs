use super::*;
use rpv_core::Packet;

fn segment(kind: u8, page: u16, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x0f, kind];
    out.extend_from_slice(&page.to_be_bytes());
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn page(version: u8, state: u8, regions: &[(u8, u16, u16)]) -> Vec<u8> {
    let mut body = vec![1, (version << 4) | (state << 2)];
    for &(id, x, y) in regions {
        body.extend_from_slice(&[id, 0]);
        body.extend_from_slice(&x.to_be_bytes());
        body.extend_from_slice(&y.to_be_bytes());
    }
    segment(0x10, 1, &body)
}

/// A 2x2 four-bit region filled by a single object at its top-left corner.
fn complete_parts(version: u8, x: u16, y: u16) -> Vec<Vec<u8>> {
    let mut region = vec![0, 0];
    region.extend_from_slice(&2u16.to_be_bytes());
    region.extend_from_slice(&2u16.to_be_bytes());
    region.extend_from_slice(&[0x08, 0, 0, 0]);
    region.extend_from_slice(&0x1234u16.to_be_bytes());
    region.push(0xc0);
    region.push(0);
    region.extend_from_slice(&0u16.to_be_bytes());
    let clut = segment(
        0x12,
        1,
        &[
            0, 0x41, 0, 128, 128, 0, // transparent
            1, 0x41, 235, 128, 128, 0, // white
        ],
    );
    let object = segment(
        0x13,
        1,
        &[0x12, 0x34, 0x00, 0x00, 0x03, 0x00, 0x00, 0x11, 0x11, 0x00],
    );
    vec![
        page(version, 1, &[(0, x, y)]),
        segment(0x11, 1, &region),
        clut,
        object,
    ]
}

fn complete_packet(version: u8, x: u16, y: u16) -> Vec<u8> {
    let mut parts = complete_parts(version, x, y);
    parts.push(segment(0x80, 1, &[0]));
    parts.concat()
}

#[test]
fn empty_end_display_clears() {
    let mut decoder = Decoder::new();
    let packet = segment(0x80, 1, &[0]);
    let set = decoder.decode(&packet, 42).expect("end of display set");
    assert_eq!(set.pts, 42);
    assert!(set.rects.is_empty());
}

#[test]
fn short_or_unknown_packet_is_ignored() {
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&[], 0).is_none());
    assert!(decoder.decode(&[0x0f, 0x10, 0, 1, 0, 0], 0).is_none());
    assert!(decoder.decode(&[0x00; 16], 0).is_none());
}

#[test]
fn complete_packet_renders_an_opaque_rectangle() {
    let mut decoder = Decoder::new();
    let set = decoder
        .decode(&complete_packet(1, 5, 6), 7)
        .expect("display set");
    assert_eq!(set.pts, 7);
    assert_eq!(set.rects.len(), 1);
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (5, 6, 2, 2));
    assert_eq!(rect.rgba, [255, 255, 255, 255].repeat(4));
    assert!(!rect.forced);
}

#[test]
fn missing_end_segment_is_emulated() {
    let mut decoder = Decoder::new();
    let set = decoder
        .decode(&complete_parts(1, 2, 3).concat(), 0)
        .expect("emulated end of display set");
    assert_eq!(set.rects.len(), 1);
}

#[test]
fn truncated_segment_discards_the_packet() {
    let mut decoder = Decoder::new();
    let mut packet = complete_packet(1, 0, 0);
    packet.extend_from_slice(&[0x0f, 0x10, 0, 1, 0xff, 0xff]);
    assert!(decoder.decode(&packet, 0).is_none());
}

#[test]
fn second_display_set_with_rectangles_is_rejected() {
    let mut decoder = Decoder::new();
    let mut parts = complete_parts(1, 0, 0);
    parts.push(segment(0x80, 1, &[0]));
    parts.push(segment(0x80, 1, &[0]));
    assert!(decoder.decode(&parts.concat(), 0).is_none());

    let mut decoder = Decoder::new();
    let empty = [segment(0x80, 1, &[0]), segment(0x80, 1, &[0])].concat();
    let set = decoder.decode(&empty, 0).expect("two empty display sets");
    assert!(set.rects.is_empty());
}

#[test]
fn repeated_page_version_keeps_the_composition() {
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&complete_packet(1, 5, 6), 0).is_some());
    // Same version: the new position must be ignored, but the region is still
    // dirty and is emitted where the first composition put it.
    let mut parts = [page(1, 0, &[(0, 50, 60)]), segment(0x80, 1, &[0])];
    let set = decoder
        .decode(&parts.concat(), 0)
        .expect("repeated version");
    assert_eq!((set.rects[0].x, set.rects[0].y), (5, 6));
    // A new version moves the same dirty region.
    parts[0] = page(2, 0, &[(0, 50, 60)]);
    let set = decoder.decode(&parts.concat(), 0).expect("new version");
    assert_eq!((set.rects[0].x, set.rects[0].y), (50, 60));
}

#[test]
fn mode_change_drops_the_caches() {
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&complete_packet(1, 0, 0), 0).is_some());
    let packet = [
        page(2, 2, &[]),
        // The old object is gone, so this ODS cannot resolve an object.
        segment(0x80, 1, &[0]),
    ]
    .concat();
    let set = decoder.decode(&packet, 0).expect("mode change");
    assert!(set.rects.is_empty());
}

#[test]
fn page_filter_accepts_only_configured_pages() {
    let page_one = segment(0x80, 1, &[0]);
    let page_two = segment(0x80, 2, &[0]);
    let mut decoder = Decoder::with_extradata(&[0, 1, 1, 0x52, 0]);
    assert!(decoder.decode(&page_one, 0).is_some());
    assert!(decoder.decode(&page_two, 0).is_none());
    // FFmpeg accepts every page when either id is unknown.
    decoder.set_pages(Some(1), None);
    assert!(decoder.decode(&page_two, 0).is_some());
    // Invalid extradata leaves the accept-all default in place.
    let mut decoder = Decoder::with_extradata(&[0, 1, 1]);
    assert!(decoder.decode(&page_two, 0).is_some());
}

#[test]
fn decode_packet_uses_the_packet_pts() {
    let mut decoder = Decoder::new();
    let packet = Packet {
        stream: 3,
        pts: Some(1234),
        dts: None,
        duration: None,
        keyframe: true,
        data: segment(0x80, 1, &[0]),
    };
    let set = decoder.decode_packet(&packet).expect("display set");
    assert_eq!(set.pts, 1234);
}
