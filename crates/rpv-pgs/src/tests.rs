//! Unit tests for segment parsing, display-set state and FFmpeg-compatible
//! handling of damaged packets.

use super::*;

fn segment(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn packet(segments: &[Vec<u8>]) -> Vec<u8> {
    segments.concat()
}

fn presentation(width: u16, height: u16, state: u8, palette: u8, refs: &[ObjectRef]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&width.to_be_bytes());
    body.extend_from_slice(&height.to_be_bytes());
    body.push(0x10); // frame rate code, unused
    body.extend_from_slice(&1u16.to_be_bytes()); // composition number
    body.push(state << 6);
    body.push(0); // palette update flag
    body.push(palette);
    body.push(refs.len() as u8);
    for reference in refs {
        body.extend_from_slice(&reference.id.to_be_bytes());
        body.push(0); // window id
        body.push(reference.flag);
        body.extend_from_slice(&(reference.x as u16).to_be_bytes());
        body.extend_from_slice(&(reference.y as u16).to_be_bytes());
        if let Some(crop) = reference.crop {
            body.extend_from_slice(&(crop.x as u16).to_be_bytes());
            body.extend_from_slice(&(crop.y as u16).to_be_bytes());
            body.extend_from_slice(&(crop.width as u16).to_be_bytes());
            body.extend_from_slice(&(crop.height as u16).to_be_bytes());
        }
    }
    segment(PRESENTATION_SEGMENT, &body)
}

fn palette_update(width: u16, height: u16, palette: u8) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&width.to_be_bytes());
    body.extend_from_slice(&height.to_be_bytes());
    body.push(0x10);
    body.extend_from_slice(&1u16.to_be_bytes());
    body.push(0); // normal state
    body.push(0x80); // palette update flag
    body.push(palette);
    body.push(0); // no composition objects
    segment(PRESENTATION_SEGMENT, &body)
}

fn palette(id: u8, entries: &[(u8, u8, u8, u8, u8)]) -> Vec<u8> {
    let mut body = vec![id, 0];
    for &(color, y, cr, cb, alpha) in entries {
        body.extend_from_slice(&[color, y, cr, cb, alpha]);
    }
    segment(PALETTE_SEGMENT, &body)
}

fn window() -> Vec<u8> {
    segment(WINDOW_SEGMENT, &[0; 10])
}

fn object_start(id: u16, width: u16, height: u16, total_rle: usize, bitmap: &[u8]) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    body.push(0); // version
    body.push(0x80); // start of object
    let total = total_rle + 4;
    body.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
    body.extend_from_slice(&width.to_be_bytes());
    body.extend_from_slice(&height.to_be_bytes());
    body.extend_from_slice(bitmap);
    segment(OBJECT_SEGMENT, &body)
}

fn object_continue(id: u16, bitmap: &[u8]) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    body.push(0);
    body.push(0); // continuation
    body.extend_from_slice(bitmap);
    segment(OBJECT_SEGMENT, &body)
}

fn end() -> Vec<u8> {
    segment(DISPLAY_SEGMENT, &[])
}

fn reference(id: u16, x: u16, y: u16) -> ObjectRef {
    ObjectRef {
        id,
        x: u32::from(x),
        y: u32::from(y),
        flag: 0,
        crop: None,
    }
}

/// Run of `run` pixels of `color`, in the PGS RLE encoding.
fn run(color: u8, run: usize) -> Vec<u8> {
    assert!(run > 0 && run <= 0x3fff);
    if run == 1 && color != 0 {
        return vec![color];
    }
    if run <= 0x3f {
        vec![0x00, 0x80 | run as u8, color]
    } else {
        vec![
            0x00,
            0x80 | 0x40 | ((run >> 8) & 0x3f) as u8,
            run as u8,
            color,
        ]
    }
}

fn newline() -> Vec<u8> {
    vec![0, 0]
}

fn first_color(rgba: &[u8]) -> [u8; 4] {
    [rgba[0], rgba[1], rgba[2], rgba[3]]
}

fn one_object_packet() -> Vec<u8> {
    packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 100, 200)]),
        window(),
        palette(0, &[(1, 235, 128, 128, 255)]),
        object_start(1, 2, 2, 3, &run(1, 4)),
        end(),
    ])
}

#[test]
fn decodes_segments_and_rle_into_rgba() {
    let mut decoder = Decoder::new();
    let set = decoder.decode(&one_object_packet(), 42).unwrap();
    assert_eq!(set.pts, 42);
    assert_eq!(set.rects.len(), 1);
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (100, 200, 2, 2));
    assert_eq!(rect.rgba.len(), 2 * 2 * 4);
    assert_eq!(first_color(&rect.rgba), [255, 255, 255, 255]);
    assert!(!rect.forced);
}

#[test]
fn empty_display_set_clears_the_screen() {
    let mut decoder = Decoder::new();
    let clear = packet(&[presentation(1920, 1080, 0, 0, &[]), end()]);
    let set = decoder.decode(&clear, 7).unwrap();
    assert_eq!(set.pts, 7);
    assert!(set.rects.is_empty());
}

#[test]
fn object_split_over_several_ods_segments_is_reassembled() {
    let rle = run(3, 4);
    let (head, tail) = rle.split_at(1);
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(9, 5, 6)]),
        palette(0, &[(3, 81, 90, 240, 255)]),
        object_start(9, 2, 2, rle.len(), head),
        object_continue(9, tail),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!(set.rects[0].width, 2);
    assert_eq!(first_color(&set.rects[0].rgba), [8, 72, 255, 255]);
}

#[test]
fn normal_state_keeps_objects_and_epoch_start_flushes_them() {
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&one_object_packet(), 0).is_some());

    // State 0: the palette object is still valid, no ODS/PDS is repeated.
    let reuse = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 10, 20)]),
        end(),
    ]);
    let set = decoder.decode(&reuse, 10).unwrap();
    assert_eq!((set.rects[0].x, set.rects[0].y), (10, 20));
    assert_eq!(first_color(&set.rects[0].rgba), [255, 255, 255, 255]);

    // Acquisition point (1) releases the previous epoch.
    let acquisition = packet(&[
        presentation(1920, 1080, 1, 0, &[reference(1, 10, 20)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        end(),
    ]);
    let set = decoder.decode(&acquisition, 20).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));

    // Epoch start (2) does the same; the object is gone, palette is new.
    let epoch = packet(&[
        presentation(1920, 1080, 2, 0, &[reference(1, 10, 20)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        end(),
    ]);
    let set = decoder.decode(&epoch, 30).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));
}

#[test]
fn palette_update_clears_then_reuses_the_object_with_new_colors() {
    let mut decoder = Decoder::new();
    decoder.decode(&one_object_packet(), 0).unwrap();

    // Real Blu-ray palette updates carry no composition objects; FFmpeg emits
    // an empty display set for them.
    let update = packet(&[
        palette_update(1920, 1080, 1),
        palette(1, &[(1, 81, 90, 240, 255)]),
        end(),
    ]);
    assert!(decoder.decode(&update, 10).unwrap().rects.is_empty());

    let redraw = packet(&[presentation(1920, 1080, 0, 1, &[reference(1, 0, 0)]), end()]);
    let set = decoder.decode(&redraw, 20).unwrap();
    assert_eq!(first_color(&set.rects[0].rgba), [8, 72, 255, 255]);
}

#[test]
fn forced_flag_is_preserved() {
    let mut forced_ref = reference(1, 100, 200);
    forced_ref.flag = 0x40;
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[forced_ref]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        object_start(1, 1, 1, 1, &[1]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert!(set.rects[0].forced);
}

#[test]
fn cropped_object_only_returns_the_requested_region() {
    // 4x2 bitmap with eight distinct palette indices, cropped to x=1, w=2.
    let mut rle = Vec::new();
    for index in 0..8u8 {
        rle.extend_from_slice(&run(index, 1));
    }
    let mut cropped = reference(5, 10, 20);
    cropped.flag = 0x80;
    cropped.crop = Some(Crop {
        x: 1,
        y: 0,
        width: 2,
        height: 2,
    });
    let mut colors = Vec::new();
    for index in 0..8u8 {
        colors.push((index, index.wrapping_mul(20), 128, 128, 255));
    }
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[cropped]),
        palette(0, &colors),
        object_start(5, 4, 2, rle.len(), &rle),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (10, 20, 2, 2));
    let pixels: Vec<_> = rect.rgba.chunks(4).map(|p| p.to_vec()).collect();
    assert_eq!(pixels.len(), 4);
    let rgba = |index: u8| {
        let color = yuv_to_rgba(index.wrapping_mul(20), 128, 128, 255, true);
        [
            (color >> 16) as u8,
            (color >> 8) as u8,
            color as u8,
            (color >> 24) as u8,
        ]
    };
    assert_eq!(pixels[0], rgba(1));
    assert_eq!(pixels[1], rgba(2));
    assert_eq!(pixels[2], rgba(5));
    assert_eq!(pixels[3], rgba(6));
}

#[test]
fn bt601_is_used_for_sd_video() {
    let packet = packet(&[
        presentation(720, 480, 0, 0, &[reference(1, 0, 0)]),
        palette(0, &[(1, 81, 90, 240, 255)]),
        object_start(1, 1, 1, 1, &[1]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!(first_color(&set.rects[0].rgba), [15, 63, 255, 255]);
}

#[test]
fn missing_palette_drops_the_whole_display_set() {
    let packet = packet(&[
        presentation(1920, 1080, 0, 7, &[reference(1, 0, 0)]),
        object_start(1, 1, 1, 1, &[1]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&packet, 0).is_none());
}

#[test]
fn missing_object_yields_a_zero_sized_rect() {
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(77, 30, 40)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!(set.rects.len(), 1);
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 0, 0));
    assert!(rect.rgba.is_empty());
}

#[test]
fn short_rle_yields_a_zero_sized_rect() {
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 30, 40)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        // Declares ten bytes of RLE but supplies three: the object is stored
        // with a short buffer and decoding fails like FFmpeg's decode_rle.
        object_start(1, 2, 2, 10, &[1, 1, 1]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));
}

#[test]
fn run_past_the_remaining_area_is_ignored() {
    // A five-pixel run in a 2x2 object does not fit; FFmpeg ignores it, so the
    // bitmap stays incomplete and the rect is dropped.
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 0, 0)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        object_start(1, 2, 2, 3, &[0x00, 0x85, 0x01]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));
}

#[test]
fn run_crossing_a_line_is_kept_like_ffmpeg() {
    // Three pixels on the first line of a 2x2 object: FFmpeg logs a short-line
    // warning but keeps filling from the current pixel offset.
    let mut rle = run(1, 3);
    rle.extend_from_slice(&newline());
    rle.extend_from_slice(&run(2, 1));
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 0, 0)]),
        palette(0, &[(1, 235, 128, 128, 255), (2, 16, 128, 128, 255)]),
        object_start(1, 2, 2, rle.len(), &rle),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    let rect = &set.rects[0];
    assert_eq!((rect.width, rect.height), (2, 2));
    assert_eq!(
        rect.rgba
            .chunks(4)
            .map(|p| [p[0], p[1], p[2], p[3]])
            .collect::<Vec<_>>(),
        vec![
            [255, 255, 255, 255],
            [255, 255, 255, 255],
            [255, 255, 255, 255],
            [0, 0, 0, 255],
        ]
    );
}

#[test]
fn short_line_eol_advances_pixel_to_next_scanline() {
    // 2x2 object: 1 pixel on row 0, then EOL (0x00 0x00), then 2 pixels on row 1.
    let mut rle = vec![1];
    rle.extend_from_slice(&newline());
    rle.extend_from_slice(&[2, 2]);
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 0, 0)]),
        palette(
            0,
            &[
                (0, 16, 128, 128, 0),
                (1, 235, 128, 128, 255),
                (2, 16, 128, 128, 255),
            ],
        ),
        object_start(1, 2, 2, rle.len(), &rle),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    let rect = &set.rects[0];
    assert_eq!((rect.width, rect.height), (2, 2));
    let px: Vec<_> = rect.rgba.chunks(4).collect();
    assert_eq!(px[0], [255, 255, 255, 255]);
    assert_eq!(px[1][3], 0); // zero-padded end of row 0
    assert_eq!(px[2], [0, 0, 0, 255]);
    assert_eq!(px[3], [0, 0, 0, 255]);
}

#[test]
fn truncated_segment_is_dropped_without_panicking() {
    let mut decoder = Decoder::new();
    // Declared 100-byte ODS with only three bytes available, then garbage that
    // looks like an END but is never reached: no display set.
    let packet = vec![PRESENTATION_SEGMENT, 0x00, 0x0b, 0x07, 0x80, 0x04, 0x38];
    assert!(decoder.decode(&packet, 0).is_none());
    let packet = vec![0x16, 0x00, 0x64, 0x07, 0x80, 0x04, 0x38, 0x80, 0];
    assert!(decoder.decode(&packet, 1).is_none());
}

#[test]
fn unknown_segment_is_ignored() {
    let mut packet = one_object_packet();
    let at = packet.len() - 3; // before END
    packet.splice(at..at, segment(0x99, &[1, 2, 3]));
    let mut decoder = Decoder::new();
    assert_eq!(decoder.decode(&packet, 0).unwrap().rects.len(), 1);
}

#[test]
fn duplicate_end_produces_one_display_set() {
    let mut packet = one_object_packet();
    packet.extend_from_slice(&end());
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!(set.rects.len(), 1);
}

#[test]
fn object_larger_than_video_is_rejected() {
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 0, 0)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        object_start(1, 2000, 10, 1, &[1]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));
}

#[test]
fn additional_fragment_without_a_start_is_ignored() {
    let packet = packet(&[
        presentation(1920, 1080, 0, 0, &[reference(1, 0, 0)]),
        palette(0, &[(1, 235, 128, 128, 255)]),
        object_continue(1, &[1, 2, 3]),
        end(),
    ]);
    let mut decoder = Decoder::new();
    let set = decoder.decode(&packet, 0).unwrap();
    assert_eq!((set.rects[0].width, set.rects[0].height), (0, 0));
}

#[test]
fn arbitrary_bytes_never_panic() {
    // A small deterministic LCG, so the corpus is reproducible without a
    // dependency. The decoder must reject every malformed layout safely.
    let mut state = 0x5250_5647_5355_4231u64;
    let mut decoder = Decoder::new();
    for _ in 0..20_000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let length = (state >> 33) as usize % 200;
        let mut packet = Vec::with_capacity(length);
        for _ in 0..length {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            packet.push((state >> 40) as u8);
        }
        let _ = decoder.decode(&packet, 0);
    }
}
