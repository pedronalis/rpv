//! Cover pictures embedded in audio tags (ID3v2 `APIC`/`PIC`, APEv2 `Cover Art`), returned as
//! attachments named the way Matroska names covers, so a player finds every cover one way.
use crate::Attachment;
use std::io::{Read, Seek, SeekFrom};

/// Largest tag or picture read while looking for a cover.
pub const MAX_PICTURE: usize = 32 << 20;

/// Media type of an encoded still picture, from its signature.
pub fn image_mime(data: &[u8]) -> Option<&'static str> {
    Some(if data.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if data.starts_with(b"BM") && data.len() > 26 {
        "image/bmp"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        "image/tiff"
    } else {
        return None;
    })
}

/// A cover attachment for picture bytes whose signature is a known image format.
pub fn attachment(data: &[u8]) -> Option<Attachment> {
    let mime = image_mime(data)?;
    if data.len() > MAX_PICTURE {
        return None;
    }
    Some(Attachment {
        name: format!("cover.{}", &mime[6..]).replace("jpeg", "jpg"),
        mime: mime.to_owned(),
        data: std::sync::Arc::from(data),
    })
}

/// The attachment a player shows as cover art: an image named `cover.*` first, then any
/// other image except Matroska's small and landscape variants, then any image at all.
pub fn choose(attachments: &[Attachment]) -> Option<&Attachment> {
    let images: Vec<_> = attachments
        .iter()
        .filter(|a| a.mime.starts_with("image/") || image_mime(&a.data).is_some())
        .collect();
    let name = |a: &Attachment| a.name.to_ascii_lowercase();
    images
        .iter()
        .find(|a| name(a).starts_with("cover."))
        .or_else(|| {
            images
                .iter()
                .find(|a| !name(a).starts_with("small_") && !name(a).contains("_land"))
        })
        .or_else(|| images.first())
        .copied()
}

fn syncsafe(b: &[u8]) -> Option<usize> {
    let b: [u8; 4] = b.get(..4)?.try_into().ok()?;
    if b.iter().any(|&x| x & 0x80 != 0) {
        return None;
    }
    Some(b.iter().fold(0usize, |n, &x| n << 7 | usize::from(x)))
}

fn be(b: &[u8]) -> usize {
    b.iter().fold(0usize, |n, &x| n << 8 | usize::from(x))
}

/// Removes ID3 unsynchronisation (`FF 00` becomes `FF`).
fn resync(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut previous = 0u8;
    for &byte in data {
        if !(previous == 0xff && byte == 0) {
            out.push(byte);
        }
        previous = byte;
    }
    out
}

/// Size of a complete ID3v2 tag from its 10 byte header, footer included.
pub fn id3v2_size(header: &[u8]) -> Option<usize> {
    if header.len() < 10 || &header[..3] != b"ID3" {
        return None;
    }
    let footer = if header[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + syncsafe(&header[6..10])? + footer)
}

/// The front cover of an ID3v2.2, 2.3 or 2.4 tag, else its first picture.
pub fn id3v2(tag: &[u8]) -> Option<Attachment> {
    let size = id3v2_size(tag)?;
    let (major, flags) = (tag[3], tag[5]);
    if !(2..=4).contains(&major) {
        return None;
    }
    let body = &tag[10..(size - if flags & 0x10 != 0 { 10 } else { 0 }).min(tag.len())];
    let body = if major < 4 && flags & 0x80 != 0 {
        resync(body)
    } else {
        body.to_vec()
    };
    let mut at = 0;
    if flags & 0x40 != 0 && major >= 3 {
        at = if major == 4 {
            syncsafe(body.get(..4)?)?
        } else {
            be(body.get(..4)?) + 4
        };
    }
    let (id_len, header_len, picture_id): (usize, usize, &[u8]) = if major == 2 {
        (3, 6, b"PIC")
    } else {
        (4, 10, b"APIC")
    };
    let mut first = None;
    while at + header_len <= body.len() {
        let id = &body[at..at + id_len];
        if id[0] == 0 {
            break;
        }
        let size = match major {
            2 => be(&body[at + 3..at + 6]),
            3 => be(&body[at + 4..at + 8]),
            _ => syncsafe(&body[at + 4..at + 8]).unwrap_or_else(|| be(&body[at + 4..at + 8])),
        };
        let frame_flags = if major >= 3 {
            be(&body[at + 8..at + 10])
        } else {
            0
        };
        let start = at + header_len;
        let Some(end) = start.checked_add(size).filter(|&end| end <= body.len()) else {
            break;
        };
        at = end;
        if id != picture_id {
            continue;
        }
        let mut frame = &body[start..end];
        let resynced;
        match major {
            3 => {
                if frame_flags & 0x00c0 != 0 {
                    continue;
                }
                if frame_flags & 0x0020 != 0 {
                    frame = frame.get(1..)?;
                }
            }
            4 => {
                if frame_flags & 0x000c != 0 {
                    continue;
                }
                if frame_flags & 0x0040 != 0 {
                    frame = frame.get(1..)?;
                }
                if frame_flags & 0x0001 != 0 {
                    frame = frame.get(4..)?;
                }
                if frame_flags & 0x0002 != 0 || flags & 0x80 != 0 {
                    resynced = resync(frame);
                    frame = &resynced;
                }
            }
            _ => (),
        }
        let Some((kind, picture)) = apic(frame, major) else {
            continue;
        };
        let Some(picture) = attachment(picture) else {
            continue;
        };
        if kind == 3 {
            return Some(picture);
        }
        first.get_or_insert(picture);
    }
    first
}

/// The cover of an ID3v2 tag that starts at byte `at` of `input`. The read position is
/// preserved.
pub fn id3v2_at<R: Read + Seek + ?Sized>(input: &mut R, at: u64) -> Option<Attachment> {
    let saved = input.stream_position().ok()?;
    let found = read_at(input, at, 10)
        .and_then(|header| id3v2_size(&header))
        .filter(|&size| size <= MAX_PICTURE)
        .and_then(|size| {
            let length = input.seek(SeekFrom::End(0)).ok()?;
            let size = (size as u64).min(length.saturating_sub(at)) as usize;
            read_at(input, at, size)
        })
        .and_then(|tag| id3v2(&tag));
    input.seek(SeekFrom::Start(saved)).ok()?;
    found
}

/// Picture type and data of an `APIC` (or ID3v2.2 `PIC`) frame body.
fn apic(frame: &[u8], major: u8) -> Option<(u8, &[u8])> {
    let encoding = *frame.first()?;
    let mut at = if major == 2 {
        4
    } else {
        1 + frame.get(1..)?.iter().position(|&b| b == 0)? + 1
    };
    let kind = *frame.get(at)?;
    at += 1;
    let rest = frame.get(at..)?;
    let description = if matches!(encoding, 1 | 2) {
        rest.as_chunks::<2>()
            .0
            .iter()
            .position(|pair| pair == &[0, 0])?
            * 2
            + 2
    } else {
        rest.iter().position(|&b| b == 0)? + 1
    };
    Some((kind, rest.get(description..)?))
}

/// The `Cover Art (Front)` item of an APEv2 tag at the end of `input` (before an optional
/// ID3v1 tag), else its first other `Cover Art` item. The read position is preserved.
pub fn ape_tag<R: Read + Seek + ?Sized>(input: &mut R) -> Option<Attachment> {
    let saved = input.stream_position().ok()?;
    let found = ape_tag_at_end(input);
    input.seek(SeekFrom::Start(saved)).ok()?;
    found
}

fn read_at<R: Read + Seek + ?Sized>(input: &mut R, at: u64, len: usize) -> Option<Vec<u8>> {
    input.seek(SeekFrom::Start(at)).ok()?;
    let mut data = vec![0; len];
    input.read_exact(&mut data).ok()?;
    Some(data)
}

fn ape_tag_at_end<R: Read + Seek + ?Sized>(input: &mut R) -> Option<Attachment> {
    let length = input.seek(SeekFrom::End(0)).ok()?;
    let mut ends = vec![length];
    if length >= 128 && read_at(input, length - 128, 3)? == b"TAG" {
        ends.push(length - 128);
    }
    for end in ends {
        if end < 32 {
            continue;
        }
        let footer = read_at(input, end - 32, 32)?;
        if &footer[..8] != b"APETAGEX" {
            continue;
        }
        let le = |at: usize| u32::from_le_bytes(footer[at..at + 4].try_into().unwrap()) as usize;
        let (size, count) = (le(12), le(16));
        if !(32..=MAX_PICTURE).contains(&size) || size as u64 > end {
            return None;
        }
        let items = read_at(input, end - size as u64, size - 32)?;
        return ape_items(&items, count);
    }
    None
}

fn ape_items(items: &[u8], count: usize) -> Option<Attachment> {
    let mut at = 0;
    let mut other = None;
    for _ in 0..count.min(65_536) {
        let header = items.get(at..at + 8)?;
        let size = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let flags = u32::from_le_bytes(header[4..].try_into().unwrap());
        at += 8;
        let key_len = items.get(at..)?.iter().position(|&b| b == 0)?;
        let key = &items[at..at + key_len];
        at += key_len + 1;
        let value = items.get(at..at.checked_add(size)?)?;
        at += size;
        let binary = (flags >> 1) & 3 == 1;
        if !binary || key.len() < 9 || !key[..9].eq_ignore_ascii_case(b"cover art") {
            continue;
        }
        // A binary cover item is a file name, a NUL, then the picture.
        let Some(picture) = value
            .iter()
            .position(|&b| b == 0)
            .and_then(|name| attachment(&value[name + 1..]))
        else {
            continue;
        };
        if key.eq_ignore_ascii_case(b"cover art (front)") {
            return Some(picture);
        }
        other.get_or_insert(picture);
    }
    other
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 1, 2, 3];
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn frame(id: &[u8], body: &[u8], syncsafe_size: bool) -> Vec<u8> {
        let size = body.len() as u32;
        let size = if syncsafe_size {
            (size & 0x7f) | (size & 0x3f80) << 1 | (size & 0x1f_c000) << 2
        } else {
            size
        };
        [id, &size.to_be_bytes(), &[0, 0], body].concat()
    }
    fn tag(major: u8, frames: &[Vec<u8>]) -> Vec<u8> {
        let body = frames.concat();
        let size = body.len() as u32;
        let size = (size & 0x7f) | (size & 0x3f80) << 1 | (size & 0x1f_c000) << 2;
        [b"ID3", &[major, 0, 0][..], &size.to_be_bytes(), &body].concat()
    }
    fn apic_body(kind: u8, encoding: u8, picture: &[u8]) -> Vec<u8> {
        let description: &[u8] = if encoding == 1 {
            &[0xff, 0xfe, b'x', 0, 0, 0]
        } else {
            b"x\0"
        };
        [
            &[encoding][..],
            b"image/jpeg\0",
            &[kind],
            description,
            picture,
        ]
        .concat()
    }

    #[test]
    fn id3v2_prefers_the_front_cover_in_both_frame_size_codings() {
        for (major, syncsafe_size) in [(3, false), (4, true)] {
            let tag = tag(
                major,
                &[
                    frame(b"TIT2", b"\0title", syncsafe_size),
                    frame(b"APIC", &apic_body(0, 1, PNG), syncsafe_size),
                    frame(b"APIC", &apic_body(3, 0, JPEG), syncsafe_size),
                ],
            );
            let cover = id3v2(&tag).unwrap();
            assert_eq!(cover.data.as_ref(), JPEG, "ID3v2.{major}");
            assert_eq!(
                (cover.name.as_str(), cover.mime.as_str()),
                ("cover.jpg", "image/jpeg")
            );
        }
    }

    #[test]
    fn id3v2_falls_back_to_the_first_picture_and_reads_v22() {
        let tag3 = tag(3, &[frame(b"APIC", &apic_body(0, 1, PNG), false)]);
        assert_eq!(id3v2(&tag3).unwrap().mime, "image/png");
        let pic = [&[0u8][..], b"PNG", &[3], b"\0", PNG].concat();
        let mut v22 = b"PIC".to_vec();
        v22.extend_from_slice(&(pic.len() as u32).to_be_bytes()[1..]);
        v22.extend_from_slice(&pic);
        assert_eq!(id3v2(&tag(2, &[v22])).unwrap().data.as_ref(), PNG);
    }

    #[test]
    fn id3v2_at_an_offset_keeps_the_read_position() {
        let tag = tag(3, &[frame(b"APIC", &apic_body(3, 0, JPEG), false)]);
        let mut input = std::io::Cursor::new([b"head".as_slice(), &tag].concat());
        input.seek(SeekFrom::Start(2)).unwrap();
        assert_eq!(id3v2_at(&mut input, 4).unwrap().data.as_ref(), JPEG);
        assert_eq!(input.stream_position().unwrap(), 2);
        assert!(id3v2_at(&mut input, 0).is_none());
        assert!(id3v2_at(&mut input, 999).is_none());
    }

    #[test]
    fn id3v2_without_a_picture_or_truncated_has_no_cover() {
        let full = tag(3, &[frame(b"APIC", &apic_body(3, 0, JPEG), false)]);
        assert!(id3v2(&full[..full.len() - 4]).is_none());
        assert!(id3v2(&tag(3, &[frame(b"TIT2", b"\0t", false)])).is_none());
        assert!(id3v2(b"ID3").is_none());
    }

    fn ape(items: &[(&[u8], u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (key, flags, value) in items {
            body.extend_from_slice(&(value.len() as u32).to_le_bytes());
            body.extend_from_slice(&flags.to_le_bytes());
            body.extend_from_slice(key);
            body.push(0);
            body.extend_from_slice(value);
        }
        let mut footer = b"APETAGEX".to_vec();
        for n in [2000, body.len() as u32 + 32, items.len() as u32, 0, 0, 0] {
            footer.extend_from_slice(&n.to_le_bytes());
        }
        [body, footer].concat()
    }

    #[test]
    fn ape_tag_front_cover_is_found_before_an_id3v1_tag_and_keeps_the_position() {
        let tag = ape(&[
            (b"Title", 0, b"x".to_vec()),
            (b"Cover Art (Back)", 2, [b"b.png\0", PNG].concat()),
            (b"COVER ART (FRONT)", 2, [b"f.jpg\0", JPEG].concat()),
        ]);
        let mut file = [b"audio".to_vec(), tag, b"TAG".to_vec(), vec![0; 125]].concat();
        let mut input = std::io::Cursor::new(&mut file);
        input.seek(SeekFrom::Start(3)).unwrap();
        assert_eq!(ape_tag(&mut input).unwrap().data.as_ref(), JPEG);
        assert_eq!(input.stream_position().unwrap(), 3);
        let back = ape(&[(b"Cover Art (Back)", 2, [b"b.png\0", PNG].concat())]);
        let mut input = std::io::Cursor::new(back);
        assert_eq!(ape_tag(&mut input).unwrap().data.as_ref(), PNG);
        let text = ape(&[(b"Cover Art (Front)", 0, [b"f\0", JPEG].concat())]);
        assert!(ape_tag(&mut std::io::Cursor::new(text)).is_none());
    }

    #[test]
    fn matroska_cover_names_decide_between_image_attachments() {
        let a = |name: &str, mime: &str| Attachment {
            name: name.into(),
            mime: mime.into(),
            data: if mime.starts_with("image/") {
                std::sync::Arc::from(JPEG)
            } else {
                std::sync::Arc::from(&[0, 1, 0, 0][..])
            },
        };
        let list = [
            a("font.ttf", "font/ttf"),
            a("small_cover.jpg", "image/jpeg"),
            a("Cover.png", "image/png"),
        ];
        assert_eq!(choose(&list).unwrap().name, "Cover.png");
        assert_eq!(choose(&list[..2]).unwrap().name, "small_cover.jpg");
        assert!(choose(&list[..1]).is_none());
    }
}
