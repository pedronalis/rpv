use rpv_core::video_metadata::{FrameMetadata, Origin, Tagged};
pub(super) fn update(kind: &[u8; 4], bytes: &[u8], m: &mut Option<FrameMetadata>) {
    let mut next = m.unwrap_or_else(|| FrameMetadata::unspecified(8));
    next.color.origin = Origin::Container;
    match kind {
        b"colr" => {
            let full = bytes.get(..4) == Some(b"nclx");
            if (!full && bytes.get(..4) != Some(b"nclc"))
                || bytes.len() < if full { 11 } else { 10 }
            {
                return;
            }
            let code = |i| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
            next.color.value.primaries = code(4);
            next.color.value.transfer = code(6);
            next.color.value.matrix = code(8);
            next.presence.primaries = true;
            next.presence.transfer = true;
            next.presence.matrix = true;
            if full {
                next.color.value.range = if bytes[10] & 128 != 0 {
                    rpv_core::video_metadata::Range::Full
                } else {
                    rpv_core::video_metadata::Range::Limited
                };
                next.presence.range = true;
            }
        }
        b"mdcv" => {
            let Some(value) = rpv_core::hdr::mastering(bytes) else {
                return;
            };
            next.mastering = Some(Tagged {
                value,
                origin: Origin::Container,
            });
        }
        b"clli" => {
            let Some(value) = rpv_core::hdr::content_light(bytes) else {
                return;
            };
            next.light = Some(Tagged {
                value,
                origin: Origin::Container,
            });
        }
        _ => return,
    }
    *m = Some(next);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nclx_and_static_hdr_keep_exact_codes_and_zero() {
        let mut m = None;
        update(
            b"colr",
            &[b'n', b'c', b'l', b'x', 0, 9, 0, 16, 0, 9, 128],
            &mut m,
        );
        let raw = m.expect("nclx");
        assert_eq!(raw.color.origin, Origin::Container);
        assert_eq!(raw.color.value.transfer, 16);
        assert!(raw.presence.range);
        update(b"clli", &[0, 0, 1, 44], &mut m);
        assert_eq!(m.unwrap().light.unwrap().value.max_cll, Some(0));
        update(b"colr", b"nclx", &mut m);
        assert_eq!(m.unwrap().color, raw.color);
    }
    #[test]
    fn nclc_leaves_range_absent_and_reserved_codes_intact() {
        let mut m = None;
        update(
            b"colr",
            &[b'n', b'c', b'l', b'c', 0, 255, 0, 2, 0, 2],
            &mut m,
        );
        let m = m.unwrap();
        assert_eq!(m.color.value.primaries, 255);
        assert!(!m.presence.range);
        assert!(m.light.is_none());
    }
}
