//! Software VP9 decoder: profiles 0-3 up to 12-bit, 4:2:0/4:2:2/4:4:0/4:4:4,
//! reconstruction and loop filtering. Working pictures are limited to 65536
//! pixels per dimension and 64 MiB of planes, prediction metadata and shadows;
//! larger allocations return Unsupported before payload decoding.
#![deny(unsafe_code)]
#![allow(
    clippy::manual_memcpy,
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::collapsible_if,
    clippy::needless_late_init,
    clippy::unnecessary_cast,
    clippy::manual_div_ceil
)]
mod block;
mod bool;
mod decoder;
mod frame;
mod inter;
mod intra;
mod loopfilter;
mod probs;
mod scan;
mod simd;
mod subpel;
mod tables;
mod tables_q;
mod transform;

pub use decoder::Decoder;

/// Returns `true` only when every subframe in a VP9 packet has `show_existing_frame == 1`.
///
/// Skipping any other VP9 frame would desynchronize `Parser::previous`, `Decoder::last_frame`,
/// probability contexts, or segmentation maps even when `refresh_frame_flags == 0`.
pub fn is_disposable_packet(data: &[u8]) -> bool {
    let Ok(frames) = rpv_vp9::superframes(data) else {
        return false;
    };
    !frames.is_empty() && frames.into_iter().all(is_vp9_show_existing)
}

fn is_vp9_show_existing(bytes: &[u8]) -> bool {
    let mut r = rpv_core::bits::BitReader::new(bytes);
    let Ok(marker) = r.u(2) else {
        return false;
    };
    if marker != 2 {
        return false;
    }
    let Ok(p0) = r.u(1) else {
        return false;
    };
    let Ok(p1) = r.u(1) else {
        return false;
    };
    let profile = p0 + (p1 << 1);
    if profile == 3 && !matches!(r.flag(), Ok(false)) {
        return false;
    }
    matches!(r.flag(), Ok(true))
}

#[cfg(test)]
mod disposable_tests {
    use super::is_disposable_packet;

    #[test]
    fn vp9_disposable_accepts_only_show_existing_frames() {
        // marker=2 (10), profile=0 (00), show_existing=1, idx=0 -> 0b1000_1000 = 0x88
        assert!(is_disposable_packet(&[0x88]));
        // marker=2 (10), profile=0 (00), show_existing=0 -> 0b1000_0000 = 0x80
        assert!(!is_disposable_packet(&[0x80, 0x00, 0x00]));
        // profile=3 (11), reserved=0, show_existing=1 -> 0b1011_0100 = 0xB4
        assert!(is_disposable_packet(&[0xB4, 0x00]));
        // profile=3 (11), reserved=1 -> invalid, must not skip
        assert!(!is_disposable_packet(&[0xBC, 0x00]));
        // Superframe mixing show_existing + normal frame -> must NOT skip
        // 2 frames of 1 byte each, mag=1 -> marker = 0xC0 | (0 << 3) | 1 = 0xC1
        let mixed = [0x88, 0x80, 0xC1, 1, 1, 0xC1];
        assert!(!is_disposable_packet(&mixed));
        // Superframe of two show_existing frames -> disposable
        let all_show = [0x88, 0x89, 0xC1, 1, 1, 0xC1];
        assert!(is_disposable_packet(&all_show));
        assert!(!is_disposable_packet(&[]));
    }
}
