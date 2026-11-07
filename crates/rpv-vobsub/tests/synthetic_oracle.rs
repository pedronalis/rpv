//! Synthetic `.idx`/`.sub` with an HD 8-bit SPU (big offsets, YUV palette,
//! contrast) and a forced menu SPU, decoded by both rpv-vobsub and FFmpeg.
//!
//! The real FATE and `/media/SSD` samples are 2-bit subpictures, so this test
//! is the oracle proof for the 8-bit RLE and `SP_DCSQ` palette/contrast path.

mod common;

use rpv_vobsub::Idx;
use std::fs;

fn pack() -> Vec<u8> {
    let mut data = vec![0, 0, 1, 0xba];
    data.extend_from_slice(&[0x40; 10]);
    data
}

fn pes(substream: u8, spu: &[u8]) -> Vec<u8> {
    let mut body = vec![0x80, 0x80, 0x05, 0x21, 0x00, 0x01, 0x00, 0x01];
    body.push(substream);
    body.extend_from_slice(spu);
    let mut data = pack();
    data.extend_from_slice(&[0, 0, 1, 0xbd]);
    data.extend_from_slice(&(body.len() as u16).to_be_bytes());
    data.extend_from_slice(&body);
    data
}

fn area(x1: u16, x2: u16, y1: u16, y2: u16) -> [u8; 6] {
    [
        (x1 >> 4) as u8,
        (((x1 & 0x0f) << 4) | (x2 >> 8)) as u8,
        (x2 & 0xff) as u8,
        (y1 >> 4) as u8,
        (((y1 & 0x0f) << 4) | (y2 >> 8)) as u8,
        (y2 & 0xff) as u8,
    ]
}

/// 1x2 HD subpicture in white, with four-byte offsets.
fn eight_bit_spu() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 10];
    data.extend_from_slice(&77u16.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    data.push(0x85);
    data.extend_from_slice(&area(0, 0, 0, 1));
    data.push(0x86);
    let offsets = data.len();
    data.extend_from_slice(&[0; 8]);
    data.push(0x84);
    data.extend_from_slice(&[0; 256]);
    data.push(0x83);
    let mut palette = vec![0u8; 768];
    palette[15..18].copy_from_slice(&[235, 128, 128]);
    data.extend_from_slice(&palette);
    data.push(0xff);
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

/// 2x2 menu subpicture at (10, 20): forced and not cropped.
fn menu_spu() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 4];
    data.extend_from_slice(&100u16.to_be_bytes());
    data.extend_from_slice(&0u16.to_be_bytes());
    data.push(0x00);
    data.push(0x03);
    data.extend_from_slice(&[0x32, 0x10]);
    data.push(0x04);
    data.extend_from_slice(&[0xff, 0xff]);
    data.push(0x05);
    data.extend_from_slice(&area(10, 11, 20, 21));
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
fn synthetic_hd_and_menu_subtitles_match_ffmpeg() {
    let root = common::workspace().join("target/vobsub-synthetic");
    fs::create_dir_all(&root).expect("create synthetic directory");
    let idx_path = root.join("synthetic.idx");
    let sub_path = root.join("synthetic.sub");

    let mut sub = pes(0x20, &eight_bit_spu());
    assert!(
        sub.len() <= 0x800,
        "first pack must fit before filepos 0x800"
    );
    sub.resize(0x800, 0);
    sub.extend(pes(0x20, &menu_spu()));

    let idx = "# VobSub index file, v7 (do not modify this line!)\n\
        size: 1920x1080\n\
        palette: 000000, 112233, 445566, 778899\n\
        langidx: 0\n\
        id: en, index: 0\n\
        timestamp: 00:00:01:000, filepos: 000000000\n\
        timestamp: 00:00:02:000, filepos: 00000800\n";
    fs::write(&idx_path, idx).expect("write synthetic idx");
    fs::write(&sub_path, &sub).expect("write synthetic sub");

    let parsed = Idx::parse(idx.as_bytes()).expect("parse synthetic idx");
    let sets = parsed.decode(&sub, 0);
    let ours: Vec<String> = sets
        .iter()
        .map(|set| common::fingerprint(set, common::pts_us(set.pts, 1, 1000)))
        .collect();
    let expected = common::oracle_lines(&idx_path, &[0]);
    common::compare(
        "synthetic vobsub",
        &ours,
        expected.get(&0).map(Vec::as_slice).unwrap_or_default(),
    );

    assert_eq!(sets.len(), 2);
    assert_eq!((sets[0].rects[0].width, sets[0].rects[0].height), (1, 2));
    assert_eq!(sets[0].rects[0].rgba, [255, 255, 255, 255].repeat(2));
    assert!(!sets[0].rects[0].forced);
    assert_eq!((sets[1].rects[0].x, sets[1].rects[0].y), (10, 20));
    assert_eq!((sets[1].rects[0].width, sets[1].rects[0].height), (2, 2));
    assert!(sets[1].rects[0].forced);
    eprintln!(
        "synthetic HD 8-bit + menu SPU: {} subtitles match",
        ours.len()
    );
}
