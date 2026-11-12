//! Bounded recovery-point SEI parsing; unrelated payloads remain opaque.
use crate::syntax::invalid;
use rpv_core::{
    Result,
    bits::{BitReader, unescape},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryPoint {
    pub frame_count: u32,
    pub exact_match: bool,
    pub broken_link: bool,
}
pub fn recovery_point(nal: &[u8]) -> Result<Option<RecoveryPoint>> {
    if nal.first().is_none_or(|b| b & 0x9f != 6) || nal.len() > 64 * 1024 * 1024 {
        return Err(invalid("H.264 SEI NAL"));
    }
    let bytes = unescape(&nal[1..]);
    let mut at = 0;
    let mut point = None;
    fn number(bytes: &[u8], at: &mut usize) -> Result<usize> {
        let mut value = 0usize;
        loop {
            let b = *bytes
                .get(*at)
                .ok_or_else(|| invalid("truncated H.264 SEI length"))?;
            *at += 1;
            value = value
                .checked_add(b as usize)
                .ok_or_else(|| invalid("H.264 SEI length overflow"))?;
            if b != 255 {
                return Ok(value);
            }
        }
    }
    while at < bytes.len() {
        if bytes[at] == 0x80 && bytes[at + 1..].iter().all(|&b| b == 0) {
            return Ok(point);
        }
        let kind = number(&bytes, &mut at)?;
        let size = number(&bytes, &mut at)?;
        let end = at
            .checked_add(size)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| invalid("truncated H.264 SEI payload"))?;
        if kind == 6 {
            let mut r = BitReader::new(&bytes[at..end]);
            let frame_count = r.ue()?;
            if frame_count > 65535 {
                return Err(invalid("H.264 recovery distance exceeds MaxFrameNum"));
            }
            let exact_match = r.flag()?;
            let broken_link = r.flag()?;
            r.u(2)?;
            point = Some(RecoveryPoint {
                frame_count,
                exact_match,
                broken_link,
            });
        }
        at = end;
    }
    Err(invalid("H.264 SEI trailing bits missing"))
}
/// The x264 build named by a user data unregistered SEI payload of `nal`
/// (`x264 - core N` after the 16-byte UUID, read like FFmpeg's
/// `sscanf("x264 - core %d")`, with FFmpeg's `core 0000…1` case read as
/// 67). Malformed SEI yields `None`: the version is advisory.
pub fn x264_build(nal: &[u8]) -> Option<u32> {
    if nal.first().is_none_or(|b| b & 0x9f != 6) || nal.len() > 64 * 1024 * 1024 {
        return None;
    }
    let bytes = unescape(&nal[1..]);
    let mut at = 0;
    let mut build = None;
    let number = |at: &mut usize| -> Option<usize> {
        let mut value = 0usize;
        loop {
            let b = *bytes.get(*at)?;
            *at += 1;
            value = value.checked_add(b as usize)?;
            if b != 255 {
                return Some(value);
            }
        }
    };
    while at < bytes.len() && !(bytes[at] == 0x80 && bytes[at + 1..].iter().all(|&b| b == 0)) {
        let kind = number(&mut at)?;
        let size = number(&mut at)?;
        let end = at.checked_add(size).filter(|&end| end <= bytes.len())?;
        if kind == 5 && size >= 16 {
            let text = &bytes[at + 16..end];
            let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
            if let Some(n) = scan_x264(text) {
                if n == 1 && text.starts_with(b"x264 - core 0000") {
                    build = Some(67);
                } else if n > 0 {
                    build = Some(n as u32);
                }
            }
        }
        at = end;
    }
    build
}

/// `sscanf(text, "x264 - core %d")`: each format space skips any white
/// space, the literals must match and `%d` reads an optionally signed
/// decimal after white space (saturating where C leaves it undefined).
fn scan_x264(text: &[u8]) -> Option<i64> {
    let space = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r');
    let mut at = 0;
    let skip = |at: &mut usize| {
        while text.get(*at).copied().is_some_and(space) {
            *at += 1;
        }
    };
    for (i, literal) in [&b"x264"[..], &b"-"[..], &b"core"[..]].iter().enumerate() {
        if i > 0 {
            skip(&mut at);
        }
        if !text[at..].starts_with(literal) {
            return None;
        }
        at += literal.len();
    }
    skip(&mut at);
    let negative = match text.get(at) {
        Some(b'-') => {
            at += 1;
            true
        }
        Some(b'+') => {
            at += 1;
            false
        }
        _ => false,
    };
    let digits = text[at..].iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let value = text[at..at + digits].iter().fold(0i64, |v, &d| {
        (v * 10 + i64::from(d - b'0')).min(i64::from(i32::MAX) + 1)
    });
    Some(if negative {
        -value
    } else {
        value.min(i64::from(i32::MAX))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_data(text: &[u8]) -> Vec<u8> {
        let mut nal = vec![6, 5, (16 + text.len()) as u8];
        nal.extend_from_slice(&[0xdc; 16]);
        nal.extend_from_slice(text);
        nal.push(0x80);
        nal
    }

    #[test]
    fn x264_build_reads_the_user_data_version_like_ffmpeg() {
        assert_eq!(
            x264_build(&user_data(b"x264 - core 129 r2230 1cffe9f - H.264")),
            Some(129)
        );
        assert_eq!(x264_build(&user_data(b"x264-core 68\0junk")), Some(68));
        assert_eq!(x264_build(&user_data(b"x264 - core 0000 r1")), None);
        assert_eq!(x264_build(&user_data(b"x264 - core 00001")), Some(67));
        assert_eq!(x264_build(&user_data(b"x264 - core -5")), None);
        assert_eq!(x264_build(&user_data(b"x265 - core 3")), None);
        assert_eq!(x264_build(&user_data(b"x264 - core")), None);
        // Recovery-point payloads and malformed SEI name no build.
        assert_eq!(x264_build(&[6, 6, 1, 0xc4, 0x80]), None);
        assert_eq!(x264_build(&[6, 5, 40, 0]), None);
    }
    #[test]
    fn recovery_point_preserves_the_recovery_distance_and_flags() {
        assert_eq!(
            recovery_point(&[6, 6, 1, 0xc4, 0x80]).unwrap(),
            Some(RecoveryPoint {
                frame_count: 0,
                exact_match: true,
                broken_link: false
            })
        );
        assert_eq!(
            recovery_point(&[6, 6, 1, 0x71, 0x80]).unwrap(),
            Some(RecoveryPoint {
                frame_count: 2,
                exact_match: true,
                broken_link: false
            })
        );
        assert!(recovery_point(&[6, 6, 2, 0xc4]).is_err());
        assert_eq!(recovery_point(&[6, 5, 2, 0, 0, 0x80]).unwrap(), None);
    }
}
