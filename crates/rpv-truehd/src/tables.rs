//! Channel layouts shared by MLP and TrueHD.
//!
//! Masks use the channel ids of the native (ascending) order, so the number of set bits is the
//! channel count and the rank of a channel among the set bits is its output index. TrueHD's
//! six-bit assignment numbers follow a different order, reproduced by `THD_ASSIGN_ORDER`.

/// Native channel ids, matching the order FFmpeg lays out a mask.
pub const CH_FRONT_LEFT: u8 = 0;
pub const CH_FRONT_RIGHT: u8 = 1;
pub const CH_FRONT_CENTER: u8 = 2;
pub const CH_LOW_FREQUENCY: u8 = 3;
pub const CH_BACK_LEFT: u8 = 4;
pub const CH_BACK_RIGHT: u8 = 5;
pub const CH_FRONT_LEFT_OF_CENTER: u8 = 6;
pub const CH_FRONT_RIGHT_OF_CENTER: u8 = 7;
pub const CH_BACK_CENTER: u8 = 8;
pub const CH_SIDE_LEFT: u8 = 9;
pub const CH_SIDE_RIGHT: u8 = 10;
pub const CH_TOP_CENTER: u8 = 11;
pub const CH_TOP_FRONT_LEFT: u8 = 12;
pub const CH_TOP_FRONT_CENTER: u8 = 13;
pub const CH_TOP_FRONT_RIGHT: u8 = 14;
pub const CH_WIDE_LEFT: u8 = 31;
pub const CH_WIDE_RIGHT: u8 = 32;
pub const CH_SURROUND_DIRECT_LEFT: u8 = 33;
pub const CH_SURROUND_DIRECT_RIGHT: u8 = 34;
pub const CH_LOW_FREQUENCY_2: u8 = 35;

const fn mask(channel: u8) -> u64 {
    1u64 << channel
}

pub const CH_LAYOUT_MONO: u64 = mask(CH_FRONT_CENTER);
pub const CH_LAYOUT_STEREO: u64 = mask(CH_FRONT_LEFT) | mask(CH_FRONT_RIGHT);
pub const CH_LAYOUT_2_1: u64 = CH_LAYOUT_STEREO | mask(CH_BACK_CENTER);
pub const CH_LAYOUT_QUAD: u64 = CH_LAYOUT_STEREO | mask(CH_BACK_LEFT) | mask(CH_BACK_RIGHT);
pub const CH_LAYOUT_2POINT1: u64 = CH_LAYOUT_STEREO | mask(CH_LOW_FREQUENCY);
pub const CH_LAYOUT_SURROUND: u64 = CH_LAYOUT_STEREO | mask(CH_FRONT_CENTER);
pub const CH_LAYOUT_4POINT0: u64 = CH_LAYOUT_SURROUND | mask(CH_BACK_CENTER);
pub const CH_LAYOUT_4POINT1: u64 = CH_LAYOUT_4POINT0 | mask(CH_LOW_FREQUENCY);
pub const CH_LAYOUT_5POINT0_BACK: u64 =
    CH_LAYOUT_SURROUND | mask(CH_BACK_LEFT) | mask(CH_BACK_RIGHT);
pub const CH_LAYOUT_5POINT1_BACK: u64 = CH_LAYOUT_5POINT0_BACK | mask(CH_LOW_FREQUENCY);
pub const CH_LAYOUT_QUAD_LFE: u64 = CH_LAYOUT_QUAD | mask(CH_LOW_FREQUENCY);

/// TrueHD assignment order: the six-bit `ch_assign` indexes this list.
pub const THD_ASSIGN_ORDER: [u8; 20] = [
    CH_FRONT_LEFT,
    CH_FRONT_RIGHT,
    CH_FRONT_CENTER,
    CH_LOW_FREQUENCY,
    CH_SIDE_LEFT,
    CH_SIDE_RIGHT,
    CH_TOP_FRONT_LEFT,
    CH_TOP_FRONT_RIGHT,
    CH_FRONT_LEFT_OF_CENTER,
    CH_FRONT_RIGHT_OF_CENTER,
    CH_BACK_LEFT,
    CH_BACK_RIGHT,
    CH_BACK_CENTER,
    CH_TOP_CENTER,
    CH_SURROUND_DIRECT_LEFT,
    CH_SURROUND_DIRECT_RIGHT,
    CH_WIDE_LEFT,
    CH_WIDE_RIGHT,
    CH_TOP_FRONT_CENTER,
    CH_LOW_FREQUENCY_2,
];

/// Number of channels contributed by each bit of a TrueHD channel map.
pub const THD_CHANNEL_COUNT: [u8; 13] = [2, 1, 1, 2, 2, 2, 2, 1, 1, 2, 2, 1, 1];

/// One mask per TrueHD channel-map bit.
pub const THD_LAYOUT: [u64; 13] = [
    mask(CH_FRONT_LEFT) | mask(CH_FRONT_RIGHT),
    mask(CH_FRONT_CENTER),
    mask(CH_LOW_FREQUENCY),
    mask(CH_SIDE_LEFT) | mask(CH_SIDE_RIGHT),
    mask(CH_TOP_FRONT_LEFT) | mask(CH_TOP_FRONT_RIGHT),
    mask(CH_FRONT_LEFT_OF_CENTER) | mask(CH_FRONT_RIGHT_OF_CENTER),
    mask(CH_BACK_LEFT) | mask(CH_BACK_RIGHT),
    mask(CH_BACK_CENTER),
    mask(CH_TOP_CENTER),
    mask(CH_SURROUND_DIRECT_LEFT) | mask(CH_SURROUND_DIRECT_RIGHT),
    mask(CH_WIDE_LEFT) | mask(CH_WIDE_RIGHT),
    mask(CH_TOP_FRONT_CENTER),
    mask(CH_LOW_FREQUENCY_2),
];

pub const MLP_LAYOUT: [u64; 32] = [
    CH_LAYOUT_MONO,
    CH_LAYOUT_STEREO,
    CH_LAYOUT_2_1,
    CH_LAYOUT_QUAD,
    CH_LAYOUT_2POINT1,
    CH_LAYOUT_2_1 | mask(CH_LOW_FREQUENCY),
    CH_LAYOUT_QUAD_LFE,
    CH_LAYOUT_SURROUND,
    CH_LAYOUT_4POINT0,
    CH_LAYOUT_5POINT0_BACK,
    CH_LAYOUT_SURROUND | mask(CH_LOW_FREQUENCY),
    CH_LAYOUT_4POINT1,
    CH_LAYOUT_5POINT1_BACK,
    CH_LAYOUT_4POINT0,
    CH_LAYOUT_5POINT0_BACK,
    CH_LAYOUT_SURROUND | mask(CH_LOW_FREQUENCY),
    CH_LAYOUT_4POINT1,
    CH_LAYOUT_5POINT1_BACK,
    CH_LAYOUT_QUAD_LFE,
    CH_LAYOUT_5POINT0_BACK,
    CH_LAYOUT_5POINT1_BACK,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
];

pub fn mask_count(mask: u64) -> usize {
    mask.count_ones() as usize
}

/// Output index of `channel` in a native-order layout.
pub fn mask_index(mask: u64, channel: u8) -> Option<usize> {
    if mask & (1u64 << channel) == 0 {
        return None;
    }
    Some((mask & ((1u64 << channel) - 1)).count_ones() as usize)
}

/// The `index`-th channel present in `mask`, following the TrueHD assignment order.
pub fn extract_thd_channel(mask: u64, index: u32) -> Option<u8> {
    if mask_count(mask) <= index as usize {
        return None;
    }
    let mut left = index;
    for &channel in &THD_ASSIGN_ORDER {
        if mask & (1u64 << channel) != 0 {
            if left == 0 {
                return Some(channel);
            }
            left -= 1;
        }
    }
    None
}

pub fn truehd_channels(chanmap: u32) -> u8 {
    let mut channels = 0u8;
    for (bit, count) in THD_CHANNEL_COUNT.iter().enumerate() {
        if chanmap & (1 << bit) != 0 {
            channels += *count;
        }
    }
    channels
}

pub fn truehd_layout(chanmap: u32) -> u64 {
    let mut layout = 0u64;
    for (bit, part) in THD_LAYOUT.iter().enumerate() {
        if chanmap & (1 << bit) != 0 {
            layout |= *part;
        }
    }
    layout
}

pub fn mlp_samplerate(bits: u32) -> u32 {
    if bits == 0xF {
        return 0;
    }
    let base = if bits & 8 != 0 { 44100 } else { 48000 };
    base << (bits & 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_order_maps_to_native_order() {
        // 7.1: LR, C, LFE, LRs, LRrs -> native order keeps LFE before back channels.
        let layout = THD_LAYOUT[0] | THD_LAYOUT[1] | THD_LAYOUT[2] | THD_LAYOUT[3] | THD_LAYOUT[6];
        assert_eq!(mask_count(layout), 8);
        assert_eq!(extract_thd_channel(layout, 0), Some(CH_FRONT_LEFT));
        assert_eq!(extract_thd_channel(layout, 3), Some(CH_LOW_FREQUENCY));
        assert_eq!(extract_thd_channel(layout, 4), Some(CH_SIDE_LEFT));
        assert_eq!(mask_index(layout, CH_FRONT_LEFT), Some(0));
        assert_eq!(mask_index(layout, CH_LOW_FREQUENCY), Some(3));
        assert_eq!(mask_index(layout, CH_BACK_LEFT), Some(4));
        assert_eq!(mask_index(layout, CH_SIDE_LEFT), Some(6));
    }

    #[test]
    fn channel_maps_and_rates() {
        assert_eq!(truehd_channels(0b111), 4);
        assert_eq!(
            truehd_layout(0b11),
            CH_LAYOUT_STEREO | mask(CH_FRONT_CENTER)
        );
        assert_eq!(mlp_samplerate(0), 48000);
        assert_eq!(mlp_samplerate(8), 44100);
        assert_eq!(mlp_samplerate(9), 88200);
        assert_eq!(mlp_samplerate(0xf), 0);
    }
}
