//! Unit tests for the SPU decoder: command parsing, both RLE variants, palette
//! conversion, transparent-border cropping and split packets.

use super::*;

fn area_bytes(x1: u16, x2: u16, y1: u16, y2: u16) -> [u8; 6] {
    [
        (x1 >> 4) as u8,
        (((x1 & 0x0f) << 4) | (x2 >> 8)) as u8,
        (x2 & 0xff) as u8,
        (y1 >> 4) as u8,
        (((y1 & 0x0f) << 4) | (y2 >> 8)) as u8,
        (y2 & 0xff) as u8,
    ]
}

/// A 2x2 two-bit SPU at (10, 20), every pixel palette index 1.
fn two_bit_spu(menu: bool) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 4];
    data.extend_from_slice(&100u16.to_be_bytes()); // command date
    data.extend_from_slice(&0u16.to_be_bytes()); // next command list
    if menu {
        data.push(0x00);
    }
    data.push(0x01); // start display time from the command date
    data.push(0x02); // end display time from the command date
    data.push(0x03); // colormap: cm[0]=0, cm[1]=1, cm[2]=2, cm[3]=3
    data.extend_from_slice(&[0x32, 0x10]);
    data.push(0x04); // alpha: all four entries 0xf
    data.extend_from_slice(&[0xff, 0xff]);
    data.push(0x05); // area
    data.extend_from_slice(&area_bytes(10, 11, 20, 21));
    data.push(0x06); // bitmap offsets
    let offsets = data.len();
    data.extend_from_slice(&[0, 0, 0, 0]);
    data.push(0xff);
    let first = data.len();
    data.push(0x90); // run of two pixels of color 1
    let second = data.len();
    data.push(0x90);
    data[offsets..offsets + 2].copy_from_slice(&(first as u16).to_be_bytes());
    data[offsets + 2..offsets + 4].copy_from_slice(&(second as u16).to_be_bytes());
    let size = data.len() as u16;
    data[0..2].copy_from_slice(&size.to_be_bytes());
    data
}

/// A 2x2 menu SPU whose only color is fully transparent.
fn transparent_menu_spu(menu: bool) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 4];
    data.extend_from_slice(&10u16.to_be_bytes());
    data.extend_from_slice(&0u16.to_be_bytes());
    if menu {
        data.push(0x00);
    }
    data.push(0x03); // every field maps to palette entry 0
    data.extend_from_slice(&[0x00, 0x00]);
    data.push(0x04); // alpha[0]=0, the others are opaque but unused
    data.extend_from_slice(&[0xff, 0x00]);
    data.push(0x05);
    data.extend_from_slice(&area_bytes(0, 1, 0, 1));
    data.push(0x06);
    let offsets = data.len();
    data.extend_from_slice(&[0, 0, 0, 0]);
    data.push(0xff);
    let first = data.len();
    data.push(0x80); // run of two pixels of color 0
    let second = data.len();
    data.push(0x80);
    data[offsets..offsets + 2].copy_from_slice(&(first as u16).to_be_bytes());
    data[offsets + 2..offsets + 4].copy_from_slice(&(second as u16).to_be_bytes());
    let size = data.len() as u16;
    data[0..2].copy_from_slice(&size.to_be_bytes());
    data
}

/// A 1x2 HD subpicture: big offsets, 8-bit RLE, YUV palette and contrast.
fn eight_bit_spu() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 10];
    data.extend_from_slice(&77u16.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    data.push(0x85); // area + 8-bit RLE
    data.extend_from_slice(&area_bytes(0, 0, 0, 1));
    data.push(0x86); // four-byte bitmap offsets
    let offsets = data.len();
    data.extend_from_slice(&[0; 8]);
    data.push(0x84); // contrast: 0 -> alpha 0xff
    data.extend_from_slice(&[0; 256]);
    data.push(0x83); // YUV palette, 256 entries
    let mut palette = vec![0u8; 768];
    palette[15..18].copy_from_slice(&[235, 128, 128]); // entry 5 is white
    data.extend_from_slice(&palette);
    data.push(0xff);
    // 8-bit run of one pixel: no-run bit, 8-bit color selector, color 5.
    let first = data.len();
    data.extend_from_slice(&[0x41, 0x40]);
    let second = data.len();
    data.extend_from_slice(&[0x41, 0x40]);
    data[offsets..offsets + 4].copy_from_slice(&(first as u32).to_be_bytes());
    data[offsets + 4..offsets + 8].copy_from_slice(&(second as u32).to_be_bytes());
    let size = data.len() as u32;
    data[2..6].copy_from_slice(&size.to_be_bytes());
    data
}

fn new_decoder() -> Decoder {
    Decoder::new(b"palette: 000000, 112233, 445566, 778899\nsize: 720x480\n")
}

#[test]
fn decodes_two_bit_fields_into_one_rgba_rect() {
    let mut decoder = new_decoder();
    let set = decoder.decode(&two_bit_spu(false), 42).unwrap();
    assert_eq!(set.pts, 42);
    assert_eq!(set.start_display_time, (100 << 10) / 90);
    assert_eq!(set.rects.len(), 1);
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (10, 20, 2, 2));
    assert_eq!(rect.rgba, [0x11, 0x22, 0x33, 0xff].repeat(4));
    assert!(!rect.forced);
    assert_eq!(decoder.dimensions(), (720, 480));
}

#[test]
fn menu_subpicture_is_forced_and_keeps_transparent_pixels() {
    let mut decoder = new_decoder();
    let set = decoder.decode(&transparent_menu_spu(true), 1).unwrap();
    let rect = &set.rects[0];
    assert!(rect.forced);
    assert_eq!((rect.width, rect.height), (2, 2));
    assert_eq!(rect.rgba, [0, 0, 0, 0].repeat(4));

    // The same subpicture without the menu flag has nothing visible.
    let mut decoder = new_decoder();
    assert!(decoder.decode(&transparent_menu_spu(false), 1).is_none());
}

#[test]
fn decodes_hd_eight_bit_rle_and_yuv_palette() {
    let mut decoder = Decoder::new(b"size: 1920x1080\n");
    let set = decoder.decode(&eight_bit_spu(), 9).unwrap();
    let rect = &set.rects[0];
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 1, 2));
    assert_eq!(rect.rgba, [255, 255, 255, 255].repeat(2));
}

#[test]
fn split_spu_waits_for_the_next_packet() {
    let full = incomplete_spu();
    let split = 10;
    let mut decoder = new_decoder();
    assert!(decoder.decode(&full[..split], 5).is_none());
    let set = decoder.decode(&full[split..], 6).expect("completed SPU");
    assert_eq!(set.pts, 6);
    assert_eq!((set.rects[0].width, set.rects[0].height), (2, 2));
    // The cache is consumed once the SPU is complete.
    assert!(decoder.decode(&full, 7).is_some());
}

fn incomplete_spu() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 8];
    data.extend_from_slice(&[0, 0, 0, 0]);
    data.extend_from_slice(&100u16.to_be_bytes());
    data.extend_from_slice(&0u16.to_be_bytes());
    data.push(0x03);
    data.extend_from_slice(&[0x32, 0x10]);
    data.push(0x04);
    data.extend_from_slice(&[0xff, 0xff]);
    data.push(0x05);
    data.extend_from_slice(&area_bytes(0, 1, 0, 1));
    data.push(0x06);
    let offsets = data.len();
    data.extend_from_slice(&[0, 0, 0, 0]);
    data.push(0xff);
    let first = data.len();
    data.push(0x90);
    let second = data.len();
    data.push(0x90);
    data[offsets..offsets + 2].copy_from_slice(&(first as u16).to_be_bytes());
    data[offsets + 2..offsets + 4].copy_from_slice(&(second as u16).to_be_bytes());
    let size = data.len() as u16;
    data[0..2].copy_from_slice(&size.to_be_bytes());
    data
}

#[test]
fn crops_transparent_borders_like_ffmpeg() {
    let mut bitmap = vec![0u8; 16];
    bitmap[5] = 1; // (1, 1) in a 4x4 bitmap
    let mut palette = [0u32; 256];
    palette[0] = 0;
    palette[1] = 0xffff_ffff;
    let raw = RawRect {
        x: 100,
        y: 200,
        width: 4,
        height: 4,
        bitmap,
        palette,
        nb_colors: 4,
        forced: false,
    };
    let mut used = [false; 256];
    used[1] = true;
    let cropped = crop_transparent(raw, &used).unwrap();
    assert_eq!((cropped.x, cropped.y), (101, 201));
    assert_eq!((cropped.width, cropped.height), (1, 1));
    assert_eq!(cropped.bitmap, vec![1]);
}

#[test]
fn all_transparent_pixels_after_an_unused_opaque_color_are_dropped() {
    let mut palette = [0u32; 256];
    palette[0] = 0;
    palette[1] = 0xffff_ffff;
    let raw = RawRect {
        x: 0,
        y: 0,
        width: 2,
        height: 2,
        bitmap: vec![0; 4],
        palette,
        nb_colors: 4,
        forced: false,
    };
    let mut used = [false; 256];
    used[1] = true;
    assert!(crop_transparent(raw, &used).is_none());
}

#[test]
fn yuv_conversion_matches_ffmpeg_limited_range() {
    assert_eq!(yuv_to_rgba(235, 128, 128, 255), 0xffff_ffff);
    assert_eq!(yuv_to_rgba(16, 128, 128, 255), 0xff00_0000);
    assert_eq!(yuv_to_rgba(81, 90, 240, 255), 0xff0f_3fff);
}

#[test]
fn guess_palette_without_palette_uses_ffmpeg_levels() {
    let mut decoder = Decoder::default();
    decoder.alpha[0] = 0;
    decoder.alpha[1] = 0x0f;
    decoder.colormap[1] = 0;
    let mut palette = [0u32; 256];
    decoder.guess_palette(&mut palette);
    assert_eq!(palette[1], 0xfefefe | 0xff00_0000);
    assert_eq!(palette[0], 0);
}

#[test]
fn damaged_spu_never_panics() {
    let valid = two_bit_spu(false);
    for len in 0..valid.len() {
        let mut decoder = new_decoder();
        let _ = decoder.decode(&valid[..len], 0);
    }
    let mut decoder = new_decoder();
    for _ in 0..256 {
        let garbage = (0..64)
            .map(|i| (i as u8).wrapping_mul(37))
            .collect::<Vec<_>>();
        let _ = decoder.decode(&garbage, 0);
    }
}
