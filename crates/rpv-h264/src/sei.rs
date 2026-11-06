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
#[cfg(test)]
mod tests {
    use super::*;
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
