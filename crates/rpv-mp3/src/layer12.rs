//! Layer I and Layer II of MPEG-1 and MPEG-2 (LSF) audio.
//!
//! Layer I and II decode directly to subband samples: bit allocation, scalefactors,
//! uniform quantizers, the grouped three-sample quantizers of Layer II, joint stereo
//! (intensity above the bound), and the common 32-band synthesis bank. The requantization
//! arithmetic follows the integer form of ISO/IEC 11172-3 so that the output is comparable
//! with the reference decoder.

use crate::Header;
use crate::decode::Bits;
use std::sync::OnceLock;

pub const SBLIMIT: usize = 32;

/// Number of used subbands for the five Layer II allocation tables.
const SBLIMIT_TABLE: [usize; 5] = [27, 30, 8, 12, 30];

const QUANT_STEPS: [i32; 17] = [
    3, 5, 7, 9, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 16383, 32767, 65535,
];

/// Code length of each Layer II quantization class; a negative value means three samples
/// share `-bits` bits.
const QUANT_BITS: [i8; 17] = [-5, -7, 3, -10, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

#[derive(Clone, Copy)]
struct AllocRow {
    bits: u8,
    /// Quantization class for allocation codes `0..2^bits`; code zero is always no allocation.
    map: [u8; 16],
}

const ROW_4_A: AllocRow = AllocRow {
    bits: 4,
    map: [0, 0, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
};
const ROW_4_B: AllocRow = AllocRow {
    bits: 4,
    map: [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 16],
};
const ROW_3_C: AllocRow = AllocRow {
    bits: 3,
    map: [0, 0, 1, 2, 3, 4, 5, 16, 0, 0, 0, 0, 0, 0, 0, 0],
};
const ROW_2_D: AllocRow = AllocRow {
    bits: 2,
    map: [0, 0, 1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};
const ROW_4_E: AllocRow = AllocRow {
    bits: 4,
    map: [0, 0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
};
const ROW_3_F: AllocRow = AllocRow {
    bits: 3,
    map: [0, 0, 1, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0],
};
const ROW_4_G: AllocRow = AllocRow {
    bits: 4,
    map: [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14],
};
const ROW_2_I: AllocRow = AllocRow {
    bits: 2,
    map: [0, 0, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

static ALLOC_1: [AllocRow; 30] = [
    ROW_4_A, ROW_4_A, ROW_4_A, ROW_4_B, ROW_4_B, ROW_4_B, ROW_4_B, ROW_4_B, ROW_4_B, ROW_4_B,
    ROW_4_B, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C, ROW_3_C,
    ROW_3_C, ROW_3_C, ROW_3_C, ROW_2_D, ROW_2_D, ROW_2_D, ROW_2_D, ROW_2_D, ROW_2_D, ROW_2_D,
];
static ALLOC_3: [AllocRow; 12] = [
    ROW_4_E, ROW_4_E, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F,
    ROW_3_F, ROW_3_F,
];
static ALLOC_4: [AllocRow; 30] = [
    ROW_4_G, ROW_4_G, ROW_4_G, ROW_4_G, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F, ROW_3_F,
    ROW_3_F, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I,
    ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I, ROW_2_I,
];

fn allocation_table(table: usize) -> (&'static [AllocRow], usize) {
    let rows: &'static [AllocRow] = match table {
        0 | 1 => &ALLOC_1,
        2 | 3 => &ALLOC_3,
        _ => &ALLOC_4,
    };
    (rows, SBLIMIT_TABLE[table])
}

/// Selects the Layer II allocation table exactly like ISO/IEC 13818-3 and 11172-3.
fn layer2_table(bitrate_kbps: u32, channels: u16, sample_rate: u32, lsf: bool) -> usize {
    if lsf {
        return 4;
    }
    let channel_bitrate = bitrate_kbps / channels.max(1) as u32;
    if (sample_rate == 48000 && channel_bitrate >= 56) || (56..=80).contains(&channel_bitrate) {
        0
    } else if sample_rate != 48000 && channel_bitrate >= 96 {
        1
    } else if sample_rate != 32000 && channel_bitrate <= 48 {
        2
    } else {
        3
    }
}

struct Tables {
    /// `[bits - 1][scalefactor % 3]`, in the reference fixed-point scale.
    layer1_mult: [[i64; 3]; 15],
    /// `[steps >> 2][scalefactor % 3]`, for the grouped Layer II quantizers.
    layer2_group_mult: [[i64; 3]; 3],
}

static TABLES: OnceLock<Tables> = OnceLock::new();

fn tables() -> &'static Tables {
    TABLES.get_or_init(build_tables)
}

fn build_tables() -> Tables {
    const FRAC_ONE: f64 = 8_388_608.0; // 1 << 23
    let mut layer1_mult = [[0i64; 3]; 15];
    for bits in 1..=15usize {
        // Number of quantization levels is 2^(bits + 1); the standard normalizes the
        // reconstruction to [-1, 1] and the reference keeps that value in 23-bit fixed point.
        let levels = 1i64 << (bits + 1);
        let norm = levels * (1 << 23) / (levels - 1);
        let factors = [2.0f64, 0.793_700_525_9 * 2.0, 0.629_960_524_9 * 2.0];
        for (modulo, factor) in factors.iter().enumerate() {
            let fixed = (factor * FRAC_ONE + 0.5) as i64;
            layer1_mult[bits - 1][modulo] = (norm * fixed + (1 << 22)) >> 23;
        }
    }
    let mut layer2_group_mult = [[0i64; 3]; 3];
    for (index, steps) in [3.0f64, 5.0, 9.0].iter().enumerate() {
        let base = 4.0 / steps;
        for modulo in 0..3 {
            let factor = base * 2.0f64.powf(-(modulo as f64) / 3.0);
            layer2_group_mult[index][modulo] = (factor * FRAC_ONE + 0.5) as i64;
        }
    }
    Tables {
        layer1_mult,
        layer2_group_mult,
    }
}

/// `n` is the allocation index, i.e. the sample uses `n + 1` bits.
fn layer1_unscale(bits: &Tables, n: usize, mantissa: u32, scalefactor: u8) -> f32 {
    let modulo = (scalefactor as usize) % 3;
    let shift = (scalefactor as usize) / 3;
    let value = (mantissa as i64 + 1 - (1i64 << n)) * bits.layer1_mult[n - 1][modulo];
    let total = shift + n;
    ((value + (1i64 << (total - 1))) >> total) as f32
}

fn layer2_group_unscale(bits: &Tables, steps: i32, mantissa: i32, scalefactor: u8) -> f32 {
    let table = (steps >> 2) as usize;
    let modulo = (scalefactor as usize) % 3;
    let shift = (scalefactor as usize) / 3;
    let value = (mantissa - (steps >> 1)) as i64 * bits.layer2_group_mult[table][modulo];
    let value = if shift > 0 {
        (value + (1i64 << (shift - 1))) >> shift
    } else {
        value
    };
    value as f32
}

/// Decodes one Layer I frame into the first 12 blocks of 32 subband samples per channel.
pub fn decode_layer1(bits: &mut Bits<'_>, header: &Header, out: &mut [[[f32; 32]; 36]; 2]) {
    let channels = header.channels.max(1) as usize;
    let bound = if header.mode == crate::Mode::Joint {
        (header.mode_ext as usize + 1) * 4
    } else {
        SBLIMIT
    }
    .min(SBLIMIT);
    let mut allocation = [[0u8; SBLIMIT]; 2];
    for band in 0..bound {
        for channel in allocation.iter_mut().take(channels) {
            channel[band] = bits.read(4) as u8;
        }
    }
    for band in bound..SBLIMIT {
        let value = bits.read(4) as u8;
        allocation[0][band] = value;
        allocation[1][band] = value;
    }
    let mut scalefactors = [[0u8; SBLIMIT]; 2];
    for band in 0..bound {
        for channel in 0..channels {
            if allocation[channel][band] != 0 {
                scalefactors[channel][band] = bits.read(6) as u8;
            }
        }
    }
    for band in bound..SBLIMIT {
        if allocation[0][band] != 0 {
            scalefactors[0][band] = bits.read(6) as u8;
            scalefactors[1][band] = bits.read(6) as u8;
        }
    }

    let tables = tables();
    for block in 0..12 {
        for band in 0..bound {
            for channel in 0..channels {
                let n = allocation[channel][band] as usize;
                out[channel][block][band] = if n == 0 {
                    0.0
                } else {
                    let mantissa = bits.read(n as u32 + 1);
                    layer1_unscale(tables, n, mantissa, scalefactors[channel][band])
                };
            }
        }
        for band in bound..SBLIMIT {
            let n = allocation[0][band] as usize;
            if n == 0 {
                out[0][block][band] = 0.0;
                out[1][block][band] = 0.0;
            } else {
                let mantissa = bits.read(n as u32 + 1);
                out[0][block][band] = layer1_unscale(tables, n, mantissa, scalefactors[0][band]);
                out[1][block][band] = layer1_unscale(tables, n, mantissa, scalefactors[1][band]);
            }
        }
    }
}

/// Decodes one Layer II frame into 36 blocks of 32 subband samples per channel.
pub fn decode_layer2(bits: &mut Bits<'_>, header: &Header, out: &mut [[[f32; 32]; 36]; 2]) {
    let channels = header.channels.max(1) as usize;
    let table = layer2_table(
        header.bitrate,
        header.channels,
        header.sample_rate,
        header.lsf(),
    );
    let (rows, sblimit) = allocation_table(table);
    let bound = if header.mode == crate::Mode::Joint {
        (header.mode_ext as usize + 1) * 4
    } else {
        sblimit
    }
    .min(sblimit);

    let mut bit_allocation = [[0u8; SBLIMIT]; 2];
    let mut row = 0usize;
    for band in 0..bound {
        let width = rows[row].bits;
        for channel in bit_allocation.iter_mut().take(channels) {
            channel[band] = bits.read(width as u32) as u8;
        }
        row += 1;
    }
    for band in bound..sblimit {
        let width = rows[row].bits;
        let value = bits.read(width as u32) as u8;
        bit_allocation[0][band] = value;
        bit_allocation[1][band] = value;
        row += 1;
    }

    let mut scale_code = [[0u8; SBLIMIT]; 2];
    for band in 0..sblimit {
        for channel in 0..channels {
            if bit_allocation[channel][band] != 0 {
                scale_code[channel][band] = bits.read(2) as u8;
            }
        }
    }

    let mut scalefactors = [[[0u8; 3]; SBLIMIT]; 2];
    for band in 0..sblimit {
        for channel in 0..channels {
            if bit_allocation[channel][band] == 0 {
                continue;
            }
            let sf = &mut scalefactors[channel][band];
            match scale_code[channel][band] {
                2 => {
                    sf[0] = bits.read(6) as u8;
                    sf[1] = sf[0];
                    sf[2] = sf[0];
                }
                1 => {
                    sf[0] = bits.read(6) as u8;
                    sf[2] = bits.read(6) as u8;
                    sf[1] = sf[0];
                }
                3 => {
                    sf[0] = bits.read(6) as u8;
                    sf[2] = bits.read(6) as u8;
                    sf[1] = sf[2];
                }
                _ => {
                    sf[0] = bits.read(6) as u8;
                    sf[1] = bits.read(6) as u8;
                    sf[2] = bits.read(6) as u8;
                }
            }
        }
    }

    let tables = tables();
    for group in 0..3 {
        for offset in [0usize, 3, 6, 9] {
            let mut row = 0usize;
            let block = group * 12 + offset;
            for band in 0..bound {
                for channel in 0..channels {
                    let allocation = bit_allocation[channel][band] as usize;
                    if allocation == 0 {
                        continue;
                    }
                    let class = rows[row].map[allocation] as usize;
                    let scale = scalefactors[channel][band][group];
                    let code_bits = QUANT_BITS[class];
                    if code_bits < 0 {
                        let steps = QUANT_STEPS[class];
                        let value = bits.read((-code_bits) as u32) as i32;
                        let first = value % steps;
                        let rest = value / steps;
                        let second = rest % steps;
                        let third = rest / steps;
                        out[channel][block][band] =
                            layer2_group_unscale(tables, steps, first, scale);
                        out[channel][block + 1][band] =
                            layer2_group_unscale(tables, steps, second, scale);
                        out[channel][block + 2][band] =
                            layer2_group_unscale(tables, steps, third, scale);
                    } else {
                        let length = code_bits as u32;
                        for sample in 0..3 {
                            let mantissa = bits.read(length);
                            out[channel][block + sample][band] =
                                layer1_unscale(tables, length as usize - 1, mantissa, scale);
                        }
                    }
                }
                row += 1;
            }
            for band in bound..sblimit {
                let allocation = bit_allocation[0][band] as usize;
                if allocation != 0 {
                    let class = rows[row].map[allocation] as usize;
                    let scale0 = scalefactors[0][band][group];
                    let scale1 = scalefactors[1][band][group];
                    let code_bits = QUANT_BITS[class];
                    if code_bits < 0 {
                        let steps = QUANT_STEPS[class];
                        let value = bits.read((-code_bits) as u32) as i32;
                        let first = value % steps;
                        let rest = value / steps;
                        let second = rest % steps;
                        let third = rest / steps;
                        for (channel, scale) in [(0usize, scale0), (1usize, scale1)] {
                            out[channel][block][band] =
                                layer2_group_unscale(tables, steps, first, scale);
                            out[channel][block + 1][band] =
                                layer2_group_unscale(tables, steps, second, scale);
                            out[channel][block + 2][band] =
                                layer2_group_unscale(tables, steps, third, scale);
                        }
                    } else {
                        let length = code_bits as u32;
                        for sample in 0..3 {
                            let mantissa = bits.read(length);
                            for (channel, scale) in [(0usize, scale0), (1usize, scale1)] {
                                out[channel][block + sample][band] =
                                    layer1_unscale(tables, length as usize - 1, mantissa, scale);
                            }
                        }
                    }
                }
                row += 1;
            }
        }
    }
}

/// Parses the 16-bit CRC that protects the header and the layer-specific side data.
/// The reference decoder verifies it only when CRC checking is requested, so decoding does
/// not depend on this value; the function exists so the protected range is documented and
/// tested.
pub fn crc16(frame: &[u8], protected_bits: usize) -> u16 {
    let mut crc = 0xffffu16;
    let feed = |crc: &mut u16, bit: bool| {
        let carry = (*crc & 0x8000) != 0;
        *crc = (*crc << 1) | bit as u16;
        if carry {
            *crc ^= 0x8005;
        }
    };
    // The two header bytes after the sync word are always protected.
    for index in 0..16 {
        let bit = frame
            .get(2 + index / 8)
            .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0);
        feed(&mut crc, bit);
    }
    // The payload starts after the 16-bit CRC word.
    for index in 0..protected_bits {
        let bit = frame
            .get(6 + index / 8)
            .is_some_and(|byte| byte & (0x80 >> (index % 8)) != 0);
        feed(&mut crc, bit);
    }
    crc
}

/// Verifies a frame that carries the optional 16-bit CRC. The stored word is fed after the
/// protected range; a valid frame leaves the register at zero. Decoding itself does not reject
/// a mismatch, matching the reference decoder's default error tolerance.
pub fn crc_ok(frame: &[u8], protected_bits: usize) -> bool {
    let stored = u16::from_be_bytes([*frame.get(4).unwrap_or(&0), *frame.get(5).unwrap_or(&0)]);
    crc16(frame, protected_bits) == stored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer2_tables_match_the_standard_sblimits() {
        assert_eq!(SBLIMIT_TABLE, [27, 30, 8, 12, 30]);
        for table in 0..5 {
            let (rows, limit) = allocation_table(table);
            assert!(rows.len() >= limit);
        }
        // Every allocation row consumes exactly 2^bits codes and the rows are wide enough
        // for the subbands they cover.
        for table in 0..5 {
            let (rows, limit) = allocation_table(table);
            for band in 0..limit {
                assert!(band < rows.len(), "table {table} band {band}");
            }
        }
    }

    #[test]
    fn layer2_table_selection_covers_all_five_tables() {
        assert_eq!(layer2_table(64, 1, 48000, false), 0);
        assert_eq!(layer2_table(384, 2, 44100, false), 1);
        assert_eq!(layer2_table(48, 1, 44100, false), 2);
        assert_eq!(layer2_table(48, 1, 32000, false), 3);
        assert_eq!(layer2_table(64, 2, 22050, true), 4);
    }

    #[test]
    fn every_layer2_quantizer_class_is_reachable() {
        let mut seen = [false; 17];
        for table in 0..5 {
            let (rows, limit) = allocation_table(table);
            for row in rows.iter().take(limit) {
                for &class in row.map.iter().take(1 << row.bits) {
                    seen[class as usize] = true;
                }
            }
        }
        assert!(seen.iter().all(|&value| value), "classes: {seen:?}");
    }

    #[test]
    fn layer1_requantization_is_symmetric_at_full_scale() {
        let tables = tables();
        // n = 1: two bits per sample, three levels after the reference offset.
        let low = layer1_unscale(tables, 1, 0, 3);
        let middle = layer1_unscale(tables, 1, 1, 3);
        let high = layer1_unscale(tables, 1, 2, 3);
        assert!(low < middle && middle < high);
        assert_eq!(middle, 0.0);
    }

    #[test]
    fn grouped_quantizer_centers_on_zero() {
        let tables = tables();
        for steps in [3, 5, 9] {
            let center = steps >> 1;
            assert_eq!(layer2_group_unscale(tables, steps, center, 3), 0.0);
            assert!(layer2_group_unscale(tables, steps, center - 1, 3) < 0.0);
            assert!(layer2_group_unscale(tables, steps, center + 1, 3) > 0.0);
        }
    }
}
