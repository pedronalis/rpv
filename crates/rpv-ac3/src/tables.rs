//! Numeric tables from the AC-3 (ATSC A/52) and E-AC-3 specifications.
//!
//! Frame sizes, critical bands, hearing thresholds, bit-allocation constants
//! and the quantization tables of Section 7.3. Tables that the standard
//! defines through a formula are generated at runtime by [`Mantissas`].

/// Frame sizes in 16-bit words: [frame size code][sample rate code].
pub const FRAME_SIZE: [[u16; 3]; 38] = [
    [64, 69, 96],
    [64, 70, 96],
    [80, 87, 120],
    [80, 88, 120],
    [96, 104, 144],
    [96, 105, 144],
    [112, 121, 168],
    [112, 122, 168],
    [128, 139, 192],
    [128, 140, 192],
    [160, 174, 240],
    [160, 175, 240],
    [192, 208, 288],
    [192, 209, 288],
    [224, 243, 336],
    [224, 244, 336],
    [256, 278, 384],
    [256, 279, 384],
    [320, 348, 480],
    [320, 349, 480],
    [384, 417, 576],
    [384, 418, 576],
    [448, 487, 672],
    [448, 488, 672],
    [512, 557, 768],
    [512, 558, 768],
    [640, 696, 960],
    [640, 697, 960],
    [768, 835, 1152],
    [768, 836, 1152],
    [896, 975, 1344],
    [896, 976, 1344],
    [1024, 1114, 1536],
    [1024, 1115, 1536],
    [1152, 1253, 1728],
    [1152, 1254, 1728],
    [1280, 1393, 1920],
    [1280, 1394, 1920],
];

pub const SAMPLE_RATES: [u32; 4] = [48000, 44100, 32000, 0];
pub const CHANNELS: [usize; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

pub const BAND_START: [usize; 51] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 31, 34, 37, 40, 43, 46, 49, 55, 61, 67, 73, 79, 85, 97, 109, 121, 133, 157, 181,
    205, 229, 253,
];
/// 18-bit fixed-point log add helper used when integrating PSD bands.
pub const LOG_ADD: [i16; 260] = [
    0x40, 0x3f, 0x3e, 0x3d, 0x3c, 0x3b, 0x3a, 0x39, 0x38, 0x37, 0x36, 0x35, 0x34, 0x34, 0x33, 0x32,
    0x31, 0x30, 0x2f, 0x2f, 0x2e, 0x2d, 0x2c, 0x2c, 0x2b, 0x2a, 0x29, 0x29, 0x28, 0x27, 0x26, 0x26,
    0x25, 0x24, 0x24, 0x23, 0x23, 0x22, 0x21, 0x21, 0x20, 0x20, 0x1f, 0x1e, 0x1e, 0x1d, 0x1d, 0x1c,
    0x1c, 0x1b, 0x1b, 0x1a, 0x1a, 0x19, 0x19, 0x18, 0x18, 0x17, 0x17, 0x16, 0x16, 0x15, 0x15, 0x15,
    0x14, 0x14, 0x13, 0x13, 0x13, 0x12, 0x12, 0x12, 0x11, 0x11, 0x11, 0x10, 0x10, 0x10, 0x0f, 0x0f,
    0x0f, 0x0e, 0x0e, 0x0e, 0x0d, 0x0d, 0x0d, 0x0d, 0x0c, 0x0c, 0x0c, 0x0c, 0x0b, 0x0b, 0x0b, 0x0b,
    0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x09, 0x09, 0x09, 0x09, 0x09, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08,
    0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x05, 0x05,
    0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04,
    0x04, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x02,
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,
    0x02, 0x02, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// Absolute hearing threshold per critical band and sample-rate/bsid class.
pub const HEARING_THRESHOLD: [[i16; 3]; 50] = [
    [0x04d0, 0x04f0, 0x0580],
    [0x04d0, 0x04f0, 0x0580],
    [0x0440, 0x0460, 0x04b0],
    [0x0400, 0x0410, 0x0450],
    [0x03e0, 0x03e0, 0x0420],
    [0x03c0, 0x03d0, 0x03f0],
    [0x03b0, 0x03c0, 0x03e0],
    [0x03b0, 0x03b0, 0x03d0],
    [0x03a0, 0x03b0, 0x03c0],
    [0x03a0, 0x03a0, 0x03b0],
    [0x03a0, 0x03a0, 0x03b0],
    [0x03a0, 0x03a0, 0x03b0],
    [0x03a0, 0x03a0, 0x03a0],
    [0x0390, 0x03a0, 0x03a0],
    [0x0390, 0x0390, 0x03a0],
    [0x0390, 0x0390, 0x03a0],
    [0x0380, 0x0390, 0x03a0],
    [0x0380, 0x0380, 0x03a0],
    [0x0370, 0x0380, 0x03a0],
    [0x0370, 0x0380, 0x03a0],
    [0x0360, 0x0370, 0x0390],
    [0x0360, 0x0370, 0x0390],
    [0x0350, 0x0360, 0x0390],
    [0x0350, 0x0360, 0x0390],
    [0x0340, 0x0350, 0x0380],
    [0x0340, 0x0350, 0x0380],
    [0x0330, 0x0340, 0x0380],
    [0x0320, 0x0340, 0x0370],
    [0x0310, 0x0320, 0x0360],
    [0x0300, 0x0310, 0x0350],
    [0x02f0, 0x0300, 0x0340],
    [0x02f0, 0x02f0, 0x0330],
    [0x02f0, 0x02f0, 0x0320],
    [0x02f0, 0x02f0, 0x0310],
    [0x0300, 0x02f0, 0x0300],
    [0x0310, 0x0300, 0x02f0],
    [0x0340, 0x0320, 0x02f0],
    [0x0390, 0x0350, 0x02f0],
    [0x03e0, 0x0390, 0x0300],
    [0x0420, 0x03e0, 0x0310],
    [0x0460, 0x0420, 0x0330],
    [0x0490, 0x0450, 0x0350],
    [0x04a0, 0x04a0, 0x03c0],
    [0x0460, 0x0490, 0x0410],
    [0x0440, 0x0460, 0x0470],
    [0x0440, 0x0440, 0x04a0],
    [0x0520, 0x0480, 0x0460],
    [0x0800, 0x0630, 0x0440],
    [0x0840, 0x0840, 0x0450],
    [0x0840, 0x0840, 0x04e0],
];

pub const SLOW_DECAY: [u8; 4] = [0x0f, 0x11, 0x13, 0x15];
pub const FAST_DECAY: [u8; 4] = [0x3f, 0x53, 0x67, 0x7b];
pub const SLOW_GAIN: [i32; 4] = [0x540, 0x4d8, 0x478, 0x410];
pub const DB_PER_BIT: [i32; 4] = [0x000, 0x700, 0x900, 0xb00];
pub const FLOOR: [i32; 8] = [0x2f0, 0x2b0, 0x270, 0x230, 0x1f0, 0x170, 0x0f0, -2048];
pub const FAST_GAIN: [i32; 8] = [0x080, 0x100, 0x180, 0x200, 0x280, 0x300, 0x380, 0x400];

/// Mapping of bit-allocation pointer to quantizer.
pub const BAP: [u8; 64] = [
    0, 1, 1, 1, 1, 1, 2, 2, 3, 3, 3, 4, 4, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9, 9,
    10, 10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 13, 14, 14, 14, 14, 14, 14, 14, 14,
    15, 15, 15, 15, 15, 15, 15, 15, 15,
];

pub const QUANTIZATION: [u8; 16] = [0, 3, 5, 7, 11, 15, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

pub const REMATRIX_BAND: [usize; 5] = [13, 25, 37, 61, 253];

pub const EAC3_DEFAULT_CPL_BAND_STRUCT: [u8; 18] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 1, 1, 1, 1, 1];

pub const EAC3_DEFAULT_SPX_BAND_STRUCT: [u8; 17] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1];

/// E-AC-3 bit-allocation pointer for the high-efficiency quantizers.
pub const EAC3_HEBAP: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 8, 8, 9, 9, 9, 10, 10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12,
    13, 13, 13, 13, 14, 14, 14, 14, 15, 15, 15, 15, 16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18,
    18, 18, 18, 18, 19, 19, 19, 19, 19, 19, 19, 19, 19,
];

/// Number of bits used by each high-efficiency mantissa (index = hebap).
pub const EAC3_BITS_VS_HEBAP: [u8; 20] = [
    0, 2, 3, 4, 5, 7, 8, 9, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16,
];

/// Gain-adaptive quantization remapping, Gk=1, indexed by `hebap - 8`.
pub const EAC3_GAQ_REMAP_1: [i16; 12] = [4681, 2185, 1057, 520, 258, 129, 64, 32, 16, 8, 2, 0];

/// GAQ large-mantissa remapping A, indexed by `hebap - 8`, Gk 2 and 4.
pub const EAC3_GAQ_REMAP_2_4_A: [[i16; 2]; 9] = [
    [-10923, -4681],
    [-14043, -6554],
    [-15292, -7399],
    [-15855, -7802],
    [-16124, -7998],
    [-16255, -8096],
    [-16320, -8144],
    [-16352, -8168],
    [-16368, -8180],
];

/// GAQ large-mantissa remapping B, indexed by `hebap - 8`, Gk 2 and 4.
pub const EAC3_GAQ_REMAP_2_4_B: [[i16; 2]; 9] = [
    [-5461, -1170],
    [-11703, -4915],
    [-14199, -6606],
    [-15327, -7412],
    [-15864, -7805],
    [-16126, -7999],
    [-16255, -8096],
    [-16320, -8144],
    [-16352, -8168],
];

/// Per-frame SNR table entries for E-AC-3's frame exponent strategy LUT.
pub const EAC3_FRM_EXPSTR: [[u8; 6]; 32] = [
    [1, 0, 0, 0, 0, 0],
    [1, 0, 0, 0, 0, 3],
    [1, 0, 0, 0, 2, 0],
    [1, 0, 0, 0, 3, 3],
    [2, 0, 0, 2, 0, 0],
    [2, 0, 0, 2, 0, 3],
    [2, 0, 0, 3, 2, 0],
    [2, 0, 0, 3, 3, 3],
    [2, 0, 1, 0, 0, 0],
    [2, 0, 2, 0, 0, 3],
    [2, 0, 2, 0, 2, 0],
    [2, 0, 2, 0, 3, 3],
    [2, 0, 3, 2, 0, 0],
    [2, 0, 3, 2, 0, 3],
    [2, 0, 3, 3, 2, 0],
    [2, 0, 3, 3, 3, 3],
    [3, 1, 0, 0, 0, 0],
    [3, 1, 0, 0, 0, 3],
    [3, 2, 0, 0, 2, 0],
    [3, 2, 0, 0, 3, 3],
    [3, 2, 0, 2, 0, 0],
    [3, 2, 0, 2, 0, 3],
    [3, 2, 0, 3, 2, 0],
    [3, 2, 0, 3, 3, 3],
    [3, 3, 1, 0, 0, 0],
    [3, 3, 2, 0, 0, 3],
    [3, 3, 2, 0, 2, 0],
    [3, 3, 2, 0, 3, 3],
    [3, 3, 3, 2, 0, 0],
    [3, 3, 3, 2, 0, 3],
    [3, 3, 3, 3, 2, 0],
    [3, 3, 3, 3, 3, 3],
];

/// Generated grouped-mantissa tables.
pub struct Mantissas {
    pub bap1: [[i32; 3]; 32],
    pub bap2: [[i32; 3]; 128],
    pub bap3: [i32; 8],
    pub bap4: [[i32; 2]; 128],
    pub bap5: [i32; 16],
}

fn ungroup5(code: usize) -> [usize; 3] {
    [code / 9, (code % 9) / 3, (code % 9) % 3]
}

fn ungroup7(code: usize) -> [usize; 3] {
    [code / 25, (code % 25) / 5, (code % 25) % 5]
}

fn symmetric(code: i32, levels: i32) -> i32 {
    ((code - (levels >> 1)) * (1 << 24)) / levels
}

impl Mantissas {
    pub fn new() -> Self {
        let mut bap1 = [[0; 3]; 32];
        for (i, entry) in bap1.iter_mut().enumerate() {
            let g = ungroup5(i);
            for j in 0..3 {
                entry[j] = symmetric(g[j] as i32, 3);
            }
        }
        let mut bap2 = [[0; 3]; 128];
        let mut bap4 = [[0; 2]; 128];
        for i in 0..128 {
            let g = ungroup7(i);
            for j in 0..3 {
                bap2[i][j] = symmetric(g[j] as i32, 5);
            }
            bap4[i][0] = symmetric((i / 11) as i32, 11);
            bap4[i][1] = symmetric((i % 11) as i32, 11);
        }
        let mut bap3 = [0; 8];
        for (i, value) in bap3.iter_mut().enumerate().take(7) {
            *value = symmetric(i as i32, 7);
        }
        let mut bap5 = [0; 16];
        for (i, value) in bap5.iter_mut().enumerate().take(15) {
            *value = symmetric(i as i32, 15);
        }
        Self {
            bap1,
            bap2,
            bap3,
            bap4,
            bap5,
        }
    }
}

impl Default for Mantissas {
    fn default() -> Self {
        Self::new()
    }
}

/// Critical band containing a coefficient bin.
pub fn bin_to_band(bin: usize) -> usize {
    if bin >= 253 {
        return 49;
    }
    let mut band = 0;
    while band + 1 < BAND_START.len() && BAND_START[band + 1] <= bin {
        band += 1;
    }
    band
}
