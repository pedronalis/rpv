//! Oracle comparison for the features the single FATE sample does not cover:
//! 2-bit and 8-bit pixel strings, CLUT map tables, top/bottom fields, display
//! definition offsets, a missing CLUT (FFmpeg computes one from the pixel
//! indices), normal/acquisition/mode-change page states, repeated page
//! versions and a reused dirty region.
//!
//! The crafted packets are written to `target/dvbsub-synthetic/packets.bin`
//! and decoded by both this crate and libavcodec's `dvbsub` decoder through
//! the oracle's `--raw` mode.

mod common;

use common::{expected_lines, fingerprint, run, workspace};
use std::fs;

fn segment(kind: u8, page: u16, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x0f, kind];
    out.extend_from_slice(&page.to_be_bytes());
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn page_segment(timeout: u8, version: u8, state: u8, regions: &[(u8, u16, u16)]) -> Vec<u8> {
    let mut body = vec![timeout, (version << 4) | (state << 2)];
    for &(id, x, y) in regions {
        body.push(id);
        body.push(0);
        body.extend_from_slice(&x.to_be_bytes());
        body.extend_from_slice(&y.to_be_bytes());
    }
    segment(0x10, 1, &body)
}

/// A display definition with the display window flag and a 720x576 display.
fn display_definition(version: u8, x: u16, y: u16, width: u16, height: u16) -> Vec<u8> {
    let mut body = vec![(version << 4) | 0x08];
    body.extend_from_slice(&719u16.to_be_bytes());
    body.extend_from_slice(&575u16.to_be_bytes());
    body.extend_from_slice(&x.to_be_bytes());
    body.extend_from_slice(&(x + width - 1).to_be_bytes());
    body.extend_from_slice(&y.to_be_bytes());
    body.extend_from_slice(&(y + height - 1).to_be_bytes());
    segment(0x14, 1, &body)
}

/// `depth` is the region pixel depth (2, 4 or 8); objects are type 3.
#[allow(clippy::too_many_arguments)]
fn region_segment(
    id: u8,
    fill: bool,
    width: u16,
    height: u16,
    depth: u8,
    clut: u8,
    background: u8,
    objects: &[(u16, u16, u16)],
) -> Vec<u8> {
    let depth_code = match depth {
        2 => 0x04,
        8 => 0x0c,
        _ => 0x08,
    };
    let mut body = vec![id, u8::from(fill) << 3];
    body.extend_from_slice(&width.to_be_bytes());
    body.extend_from_slice(&height.to_be_bytes());
    body.push(depth_code);
    body.push(clut);
    match depth {
        8 => body.extend_from_slice(&[background, 0]),
        4 => body.extend_from_slice(&[0, background << 4]),
        _ => body.extend_from_slice(&[0, background << 2]),
    }
    for &(object, x, y) in objects {
        body.extend_from_slice(&object.to_be_bytes());
        // Object type 3 in the top two bits, then the 12-bit X position.
        body.push((3 << 6) | ((x >> 8) as u8 & 0x0f));
        body.push(x as u8);
        body.extend_from_slice(&y.to_be_bytes());
    }
    segment(0x11, 1, &body)
}

/// Full-range CLUT entries: `(entry, depth flag, y, cr, cb, transparency)`.
fn clut_segment(id: u8, version: u8, entries: &[(u8, u8, u8, u8, u8, u8)]) -> Vec<u8> {
    let mut body = vec![id, version << 4];
    for &(entry, depth, y, cr, cb, transparency) in entries {
        body.extend_from_slice(&[entry, depth | 1, y, cr, cb, transparency]);
    }
    segment(0x12, 1, &body)
}

fn object_segment(id: u16, non_modifying: bool, top: &[u8], bottom: &[u8]) -> Vec<u8> {
    let mut body = id.to_be_bytes().to_vec();
    body.push(u8::from(non_modifying) << 1);
    body.extend_from_slice(&(top.len() as u16).to_be_bytes());
    body.extend_from_slice(&(bottom.len() as u16).to_be_bytes());
    body.extend_from_slice(top);
    body.extend_from_slice(bottom);
    segment(0x13, 1, &body)
}

fn end_segment() -> Vec<u8> {
    segment(0x80, 1, &[0])
}

fn packet(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn write_framed(path: &std::path::Path, packets: &[Vec<u8>]) {
    let mut framed = Vec::new();
    for (index, data) in packets.iter().enumerate() {
        let pts = (index as i64 + 1) * 40_000;
        framed.extend_from_slice(&(data.len() as u32).to_be_bytes());
        framed.extend_from_slice(&pts.to_be_bytes());
        framed.extend_from_slice(data);
    }
    fs::write(path, framed).expect("write synthetic packets");
}

fn build_packets() -> Vec<Vec<u8>> {
    // Packet 1: 2-bit region, map table, top and bottom fields, display window.
    let two_bit_clut = clut_segment(
        0,
        0,
        &[
            (0, 0x80, 0, 128, 128, 0),
            (1, 0x80, 235, 128, 128, 0),
            (2, 0x80, 81, 240, 90, 0),
            (3, 0x80, 145, 34, 54, 128),
        ],
    );
    let top_2bit = [0x20, 0x03, 0x12, 0x10, 0x6d, 0xb6, 0x00];
    let bottom_2bit = [0x10, 0x35, 0x00];
    let first = packet(&[
        display_definition(0, 100, 200, 8, 2),
        page_segment(1, 1, 1, &[(0, 10, 20)]),
        region_segment(0, false, 8, 2, 2, 0, 0, &[(0x0048, 0, 0)]),
        two_bit_clut,
        object_segment(0x0048, false, &top_2bit, &bottom_2bit),
        end_segment(),
    ]);

    // Packet 2: 4-bit region with fill, two lines per field and a 0xf0 marker.
    let four_bit_clut = clut_segment(
        1,
        0,
        &[
            (0, 0x40, 0, 128, 128, 0),
            (1, 0x40, 235, 128, 128, 0),
            (2, 0x40, 81, 240, 90, 0),
            (3, 0x40, 145, 34, 54, 0),
            (4, 0x40, 41, 110, 240, 0),
            (5, 0x40, 200, 128, 128, 0),
            (6, 0x40, 170, 128, 128, 0),
            (7, 0x40, 100, 200, 100, 0),
            (8, 0x40, 60, 100, 200, 0),
        ],
    );
    let top_4bit = [0x11, 0x12, 0x34, 0x00, 0xf0, 0x11, 0x56, 0x78, 0x00];
    let second = packet(&[
        page_segment(1, 2, 1, &[(1, 0, 0)]),
        region_segment(1, true, 4, 4, 4, 1, 3, &[(0x0049, 0, 0)]),
        four_bit_clut,
        object_segment(0x0049, false, &top_4bit, &[]),
        end_segment(),
    ]);

    // Packet 3: 8-bit regions, 4-bit strings through a map table, an 8-bit run,
    // and two page entries so the reversed display order is visible.
    let mut map4to8 = [0u8; 16];
    map4to8[1] = 0x13;
    map4to8[2] = 0x23;
    map4to8[3] = 0x33;
    map4to8[4] = 0x43;
    let mut top_mapped = vec![0x22];
    top_mapped.extend_from_slice(&map4to8);
    top_mapped.extend_from_slice(&[0x11, 0x12, 0x34, 0x00]);
    let top_run = [0x12, 0x00, 0x84, 0x55, 0x00];
    let eight_bit_clut = clut_segment(
        2,
        0,
        &[
            (0x13, 0x20, 235, 128, 128, 0),
            (0x23, 0x20, 81, 240, 90, 0),
            (0x33, 0x20, 145, 34, 54, 0),
            (0x43, 0x20, 41, 110, 240, 0),
            (0x55, 0x20, 180, 100, 200, 0),
        ],
    );
    // A 2-bit string inside a 4-bit region exercises the 0x20 map table.
    let top_2bit_in_4bit = [0x20, 0x03, 0x12, 0x10, 0x6d, 0x00];
    let third = packet(&[
        page_segment(1, 3, 1, &[(2, 0, 0), (3, 10, 0), (5, 20, 0)]),
        region_segment(2, false, 4, 1, 8, 2, 0, &[(0x0050, 0, 0)]),
        region_segment(3, false, 4, 2, 8, 2, 0, &[(0x0051, 0, 0)]),
        region_segment(5, false, 4, 1, 4, 2, 0, &[(0x0053, 0, 0)]),
        eight_bit_clut,
        object_segment(0x0050, false, &top_mapped, &[]),
        object_segment(0x0051, false, &top_run, &[]),
        object_segment(0x0053, false, &top_2bit_in_4bit, &[]),
        end_segment(),
    ]);

    // Packet 4: 4-bit region without a CLUT of its own; FFmpeg computes one.
    let missing_clut_top = [0x11, 0x12, 0x34, 0x00, 0xf0, 0x11, 0x56, 0x78, 0x00];
    let fourth = packet(&[
        page_segment(1, 4, 1, &[(4, 0, 0)]),
        region_segment(4, false, 4, 4, 4, 9, 0, &[(0x0052, 0, 0)]),
        object_segment(0x0052, false, &missing_clut_top, &[]),
        end_segment(),
    ]);

    // Packet 5: normal state reuses the dirty region at a new position.
    let fifth = packet(&[page_segment(1, 5, 0, &[(4, 20, 30)]), end_segment()]);

    // Packet 6: the same page version is ignored, so the position stays.
    let sixth = packet(&[page_segment(1, 5, 0, &[(4, 40, 40)]), end_segment()]);

    // Packet 7: mode change drops every cache and shows an empty composition.
    let seventh = packet(&[page_segment(1, 6, 2, &[]), end_segment()]);

    vec![first, second, third, fourth, fifth, sixth, seventh]
}

#[test]
fn synthetic_packets_match_ffmpeg() {
    let packets = build_packets();
    let directory = workspace().join("target/dvbsub-synthetic");
    fs::create_dir_all(&directory).expect("create synthetic directory");
    let path = directory.join("packets.bin");
    write_framed(&path, &packets);

    let expected = expected_lines(&run(&["--raw", &path.display().to_string(), "1", "338"]));
    assert_eq!(expected.len(), packets.len(), "one display set per packet");

    let mut decoder = rpv_dvbsub::Decoder::new();
    let mut ours = Vec::new();
    for (index, data) in packets.iter().enumerate() {
        let pts = (index as i64 + 1) * 40_000;
        match decoder.decode(data, pts) {
            Some(set) => ours.push(fingerprint(&set)),
            None => panic!("packet {index} was rejected"),
        }
    }

    if ours != expected {
        let at = ours
            .iter()
            .zip(&expected)
            .position(|(a, b)| a != b)
            .unwrap_or(ours.len().min(expected.len()));
        panic!(
            "synthetic stream differs at display set {at}:\nours:\n{}\nffmpeg:\n{}",
            ours.get(at).map(String::as_str).unwrap_or("<none>"),
            expected.get(at).map(String::as_str).unwrap_or("<none>"),
        );
    }
    let rectangles: usize = ours.iter().map(|set| set.matches("\nR ").count()).sum();
    eprintln!(
        "{}: {} crafted packets, {} display sets, {} rectangles, all identical to FFmpeg",
        path.display(),
        packets.len(),
        ours.len(),
        rectangles
    );
}
