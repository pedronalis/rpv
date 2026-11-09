//! Bounded static HDR syntax shared by codec and container readers.
use crate::video_metadata::{ContentLight, MasteringDisplay};
/// SMPTE ST 2086 payload in HEVC/H.264 SEI and ISO BMFF `mdcv` (G,B,R order).
pub fn mastering(bytes: &[u8]) -> Option<MasteringDisplay> {
    let b = bytes.get(..24)?;
    let xy = |i| u16::from_be_bytes([b[i], b[i + 1]]);
    let pair = |i| [xy(i), xy(i + 2)];
    let lum = |i| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
    Some(MasteringDisplay {
        primaries: Some([pair(8), pair(0), pair(4)]),
        white: Some(pair(12)),
        max_luminance: Some(lum(16)),
        min_luminance: Some(lum(20)),
    })
}
pub fn content_light(bytes: &[u8]) -> Option<ContentLight> {
    let b = bytes.get(..4)?;
    Some(ContentLight {
        max_cll: Some(u16::from_be_bytes([b[0], b[1]])),
        max_fall: Some(u16::from_be_bytes([b[2], b[3]])),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mastering_reorders_gbr_preserves_zero_and_rejects_truncation() {
        let mut bytes = vec![];
        for v in [10u16, 20, 30, 40, 50, 60, 70, 80] {
            bytes.extend(v.to_be_bytes());
        }
        bytes.extend(10_000_000u32.to_be_bytes());
        bytes.extend(0u32.to_be_bytes());
        let m = mastering(&bytes).expect("24 byte ST2086");
        assert_eq!(m.primaries, Some([[50, 60], [10, 20], [30, 40]]));
        assert_eq!(m.max_luminance, Some(10_000_000));
        assert_eq!(m.min_luminance, Some(0));
        for n in 0..24 {
            assert_eq!(mastering(&bytes[..n]), None);
        }
    }
    #[test]
    fn light_zero_is_signaled_not_absent() {
        assert_eq!(
            content_light(&[0, 0, 1, 44]),
            Some(ContentLight {
                max_cll: Some(0),
                max_fall: Some(300)
            })
        );
        for n in 0..4 {
            assert_eq!(content_light(&[0; 4][..n]), None);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HdrState {
    pub mastering: Option<MasteringDisplay>,
    pub light: Option<ContentLight>,
}
impl HdrState {
    pub fn apply_to(
        self,
        m: &mut crate::video_metadata::FrameMetadata,
        origin: crate::video_metadata::Origin,
    ) {
        m.mastering = self
            .mastering
            .map(|value| crate::video_metadata::Tagged { value, origin });
        m.light = self
            .light
            .map(|value| crate::video_metadata::Tagged { value, origin });
    }
    /// Invalid optional metadata leaves the previous snapshot intact.
    pub fn sei(&mut self, ebsp: &[u8]) -> bool {
        if ebsp.len() > 65536 {
            return false;
        }
        let mut bytes = Vec::with_capacity(ebsp.len());
        let mut zeros = 0;
        for &b in ebsp {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            bytes.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        let mut cursor = 0;
        let mut next = *self;
        fn number(b: &[u8], i: &mut usize) -> Option<usize> {
            let mut n = 0usize;
            loop {
                let v = *b.get(*i)?;
                *i += 1;
                n = n.checked_add(v as usize)?;
                if v != 255 {
                    return Some(n);
                }
            }
        }
        while cursor < bytes.len() {
            if bytes[cursor..] == [128] {
                *self = next;
                return true;
            }
            let Some(kind) = number(&bytes, &mut cursor) else {
                return false;
            };
            let Some(size) = number(&bytes, &mut cursor) else {
                return false;
            };
            let Some(end) = cursor.checked_add(size) else {
                return false;
            };
            let Some(payload) = bytes.get(cursor..end) else {
                return false;
            };
            match kind {
                137 => {
                    let Some(m) = mastering(payload) else {
                        return false;
                    };
                    next.mastering = Some(m);
                }
                144 => {
                    let Some(m) = content_light(payload) else {
                        return false;
                    };
                    next.light = Some(m);
                }
                _ => (),
            }
            cursor = end;
        }
        false
    }
    pub fn av1(&mut self, payload: &[u8]) -> bool {
        if payload.len() > 65536 {
            return false;
        }
        let mut kind = 0u64;
        let mut start = 0;
        for (i, &b) in payload.iter().take(8).enumerate() {
            kind |= u64::from(b & 127) << (i * 7);
            if b & 128 == 0 {
                start = i + 1;
                break;
            }
        }
        if start == 0 {
            return false;
        }
        let bytes = &payload[start..];
        match kind {
            1 => {
                let Some(m) = content_light(bytes) else {
                    return false;
                };
                self.light = Some(m);
            }
            2 => {
                let Some(b) = bytes.get(..24) else {
                    return false;
                };
                let xy = |i| {
                    ((u64::from(u16::from_be_bytes([b[i], b[i + 1]])) * 50_000 + 32768) / 65536)
                        as u16
                };
                let pair = |i| [xy(i), xy(i + 2)];
                let lum = |i, den: u64| {
                    u32::try_from(
                        (u64::from(u32::from_be_bytes(b[i..i + 4].try_into().unwrap())) * 10_000
                            + den / 2)
                            / den,
                    )
                    .ok()
                };
                let Some(max_luminance) = lum(16, 256) else {
                    return false;
                };
                let Some(min_luminance) = lum(20, 16384) else {
                    return false;
                };
                self.mastering = Some(MasteringDisplay {
                    primaries: Some([pair(0), pair(4), pair(8)]),
                    white: Some(pair(12)),
                    max_luminance: Some(max_luminance),
                    min_luminance: Some(min_luminance),
                });
            }
            _ => (),
        }
        true
    }
}
#[cfg(test)]
mod syntax_tests {
    use super::*;
    #[test]
    fn sei_is_bounded_transactional_and_skips_unknown_payloads() {
        let mut state = HdrState::default();
        assert!(state.sei(&[144, 4, 0, 0, 1, 44, 128]));
        assert_eq!(state.light.unwrap().max_fall, Some(300));
        let before = state;
        assert!(!state.sei(&[144, 4, 0, 1]));
        assert_eq!(state, before);
        assert!(!state.sei(&[255; 1024]));
        assert_eq!(state, before);
        assert!(state.sei(&[5, 1, 99, 144, 4, 0, 1, 0, 2, 128]));
        assert_eq!(state.light.unwrap().max_cll, Some(1));
    }
    #[test]
    fn av1_uses_rgb_and_fixed_point_units() {
        let mut bytes = vec![2];
        for n in [32768u16, 16384, 8192, 4096, 2048, 1024, 32768, 32768] {
            bytes.extend(n.to_be_bytes());
        }
        bytes.extend(256_000u32.to_be_bytes());
        bytes.extend(0u32.to_be_bytes());
        bytes.push(128);
        let mut state = HdrState::default();
        assert!(state.av1(&bytes));
        let m = state.mastering.unwrap();
        assert_eq!(m.primaries.unwrap()[0], [25000, 12500]);
        assert_eq!(m.max_luminance, Some(10_000_000));
        assert_eq!(m.min_luminance, Some(0));
        let before = state;
        assert!(!state.av1(&[2, 0]));
        assert_eq!(state, before);
    }
}
