//! HEVC CABAC engine and context initialisation (8-bit renorm form).
#![allow(clippy::needless_range_loop)]

use std::sync::OnceLock;

static BINTRACE: OnceLock<bool> = OnceLock::new();
static EPTRACE: OnceLock<bool> = OnceLock::new();

#[inline]
fn bintrace_enabled() -> bool {
    *BINTRACE.get_or_init(|| debug_flag!("RPV_BINTRACE"))
}

#[inline]
fn eptrace_enabled() -> bool {
    *EPTRACE.get_or_init(|| debug_flag!("RPV_EPTRACE"))
}

#[cold]
#[inline(never)]
fn trace_bin(bin_n: u64, bit: u32, range: u32, value: u64, bits_needed: i32, s: u8) {
    eprintln!(
        "HBIN {} {} {} {} {} {}",
        bin_n,
        bit,
        range,
        value >> 32,
        bits_needed,
        s
    );
}

#[cold]
#[inline(never)]
fn trace_ep(bin_n: u64, r: u32, range: u32, value: u64) {
    eprintln!("HEP {} {} {} {}", bin_n, r, range, value >> 32);
}

/// Number of context states used by the intra decoder.
pub const CONTEXTS: usize = 204;

pub const CU_TRANSQUANT_BYPASS: usize = 0;
pub const SPLIT: usize = 1; // 3
pub const SKIP: usize = 4; // 3
pub const MERGE_FLAG: usize = 7;
pub const MERGE_IDX: usize = 8;
pub const PART_SIZE: usize = 9; // 4
pub const PRED_MODE: usize = 13;
pub const INTRA_PRED: usize = 14;
pub const CHROMA_PRED: usize = 15; // 2
pub const INTER_DIR: usize = 17; // 5
pub const MVD: usize = 22; // 2
pub const REF_PIC: usize = 24; // 4
pub const DQP: usize = 28; // 3
pub const CHROMA_QP_FLAG: usize = 31;
pub const CHROMA_QP_IDC: usize = 32;
pub const CBF: usize = 33; // 2 sets * 5
pub const ROOT_CBF: usize = 43;
pub const LAST_X: usize = 44; // 2 sets * 15
pub const LAST_Y: usize = 74; // 2 sets * 15
pub const SIG_CG: usize = 104; // 2 * 2
pub const SIG: usize = 108; // 28 luma + 16 chroma
pub const ONE: usize = 152; // 24
pub const ABS: usize = 176; // 6
pub const MVP_IDX: usize = 182;
pub const SAO_MERGE: usize = 183;
pub const SAO_TYPE: usize = 184;
pub const TRANS_SUBDIV: usize = 185; // 3
pub const TRANSFORM_SKIP: usize = 188; // 2
pub const RDPCM_FLAG: usize = 190; // 2
pub const RDPCM_DIR: usize = 192; // 2
pub const CROSS_COMPONENT: usize = 194; // 10

const CNU: u8 = 154;

// Initial values, indexed [slice_type][entry] with slice_type 0=B, 1=P, 2=I.
const INIT_TRANSQUANT: [[u8; 1]; 3] = [[154], [154], [154]];
const INIT_SPLIT: [[u8; 3]; 3] = [[107, 139, 126], [107, 139, 126], [139, 141, 157]];
const INIT_SKIP: [[u8; 3]; 3] = [[197, 185, 201], [197, 185, 201], [CNU, CNU, CNU]];
const INIT_MERGE_FLAG: [[u8; 1]; 3] = [[154], [110], [CNU]];
const INIT_MERGE_IDX: [[u8; 1]; 3] = [[137], [122], [CNU]];
const INIT_PART_SIZE: [[u8; 4]; 3] = [
    [154, 139, 154, 154],
    [154, 139, 154, 154],
    [184, CNU, CNU, CNU],
];
const INIT_PRED_MODE: [[u8; 1]; 3] = [[134], [149], [CNU]];
const INIT_INTRA_PRED: [[u8; 1]; 3] = [[183], [154], [184]];
const INIT_CHROMA_PRED: [[u8; 2]; 3] = [[152, 139], [152, 139], [63, 139]];
const INIT_INTER_DIR: [[u8; 5]; 3] = [
    [95, 79, 63, 31, 31],
    [95, 79, 63, 31, 31],
    [CNU, CNU, CNU, CNU, CNU],
];
const INIT_MVD: [[u8; 2]; 3] = [[169, 198], [140, 198], [CNU, CNU]];
const INIT_REF_PIC: [[u8; 4]; 3] = [
    [153, 153, CNU, CNU],
    [153, 153, CNU, CNU],
    [CNU, CNU, CNU, CNU],
];
const INIT_DQP: [[u8; 3]; 3] = [[154, 154, 154], [154, 154, 154], [154, 154, 154]];
const INIT_CHROMA_QP_FLAG: [[u8; 1]; 3] = [[154], [154], [154]];
const INIT_CHROMA_QP_IDC: [[u8; 1]; 3] = [[154], [154], [154]];
const INIT_CBF: [[u8; 10]; 3] = [
    [153, 111, CNU, CNU, CNU, 149, 92, 167, 154, 154],
    [153, 111, CNU, CNU, CNU, 149, 107, 167, 154, 154],
    [111, 141, CNU, CNU, CNU, 94, 138, 182, 154, 154],
];
const INIT_ROOT_CBF: [[u8; 1]; 3] = [[79], [79], [CNU]];
const INIT_LAST: [[u8; 30]; 3] = [
    [
        125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126, 111, 111, 79, 108, 123, 93, CNU,
        CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU,
    ],
    [
        125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111, 111, 95, 94, 108, 123, 108, CNU,
        CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU,
    ],
    [
        110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63,
        CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU, CNU,
    ],
];
const INIT_SIG_CG: [[u8; 4]; 3] = [
    [121, 140, 61, 154],
    [121, 140, 61, 154],
    [91, 171, 134, 141],
];
const INIT_SIG: [[u8; 44]; 3] = [
    [
        170, 154, 139, 153, 139, 123, 123, 63, 124, 166, 183, 140, 136, 153, 154, 166, 183, 140,
        136, 153, 154, 166, 183, 140, 136, 153, 154, 140, 170, 153, 138, 138, 122, 121, 122, 121,
        167, 151, 183, 140, 151, 183, 140, 140,
    ],
    [
        155, 154, 139, 153, 139, 123, 123, 63, 153, 166, 183, 140, 136, 153, 154, 166, 183, 140,
        136, 153, 154, 166, 183, 140, 136, 153, 154, 140, 170, 153, 123, 123, 107, 121, 107, 121,
        167, 151, 183, 140, 151, 183, 140, 140,
    ],
    [
        111, 111, 125, 110, 110, 94, 124, 108, 124, 107, 125, 141, 179, 153, 125, 107, 125, 141,
        179, 153, 125, 107, 125, 141, 179, 153, 125, 141, 140, 139, 182, 182, 152, 136, 152, 136,
        153, 136, 139, 111, 136, 139, 111, 111,
    ],
];
const INIT_ONE: [[u8; 24]; 3] = [
    [
        154, 196, 167, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 122, 169, 208,
        166, 167, 154, 152, 167, 182,
    ],
    [
        154, 196, 196, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 137, 169, 194,
        166, 167, 154, 167, 137, 182,
    ],
    [
        140, 92, 137, 138, 140, 152, 138, 139, 153, 74, 149, 92, 139, 107, 122, 152, 140, 179, 166,
        182, 140, 227, 122, 197,
    ],
];
const INIT_ABS: [[u8; 6]; 3] = [
    [107, 167, 91, 107, 107, 167],
    [107, 167, 91, 122, 107, 167],
    [138, 153, 136, 167, 152, 152],
];
const INIT_MVP_IDX: [[u8; 1]; 3] = [[168], [168], [CNU]];
const INIT_SAO_MERGE: [[u8; 1]; 3] = [[153], [153], [153]];
const INIT_SAO_TYPE: [[u8; 1]; 3] = [[160], [185], [200]];
const INIT_TRANS_SUBDIV: [[u8; 3]; 3] = [[224, 167, 122], [124, 138, 94], [153, 138, 138]];
const INIT_TRANSFORM_SKIP: [[u8; 2]; 3] = [[139, 139], [139, 139], [139, 139]];
const INIT_RDPCM_FLAG: [[u8; 2]; 3] = [[139, 139], [139, 139], [CNU, CNU]];
const INIT_RDPCM_DIR: [[u8; 2]; 3] = [[139, 139], [139, 139], [CNU, CNU]];
const INIT_CROSS_COMPONENT: [[u8; 10]; 3] = [[154; 10], [154; 10], [154; 10]];

/// Transition tables for the combined state (pStateIdx << 1 | valMPS).
const NEXT_MPS: [u8; 128] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51,
    52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75,
    76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99,
    100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118,
    119, 120, 121, 122, 123, 124, 125, 124, 125, 126, 127,
];
const NEXT_LPS: [u8; 128] = [
    1, 0, 0, 1, 2, 3, 4, 5, 4, 5, 8, 9, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 18, 19, 22,
    23, 22, 23, 24, 25, 26, 27, 26, 27, 30, 31, 30, 31, 32, 33, 32, 33, 36, 37, 36, 37, 38, 39, 38,
    39, 42, 43, 42, 43, 44, 45, 44, 45, 46, 47, 48, 49, 48, 49, 50, 51, 52, 53, 52, 53, 54, 55, 54,
    55, 56, 57, 58, 59, 58, 59, 60, 61, 60, 61, 60, 61, 62, 63, 64, 65, 64, 65, 66, 67, 66, 67, 66,
    67, 68, 69, 68, 69, 70, 71, 70, 71, 70, 71, 72, 73, 72, 73, 72, 73, 74, 75, 74, 75, 74, 75, 76,
    77, 76, 77, 126, 127,
];
const LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240],
    [128, 167, 197, 227],
    [128, 158, 187, 216],
    [123, 150, 178, 205],
    [116, 142, 169, 195],
    [111, 135, 160, 185],
    [105, 128, 152, 175],
    [100, 122, 144, 166],
    [95, 116, 137, 158],
    [90, 110, 130, 150],
    [85, 104, 123, 142],
    [81, 99, 117, 135],
    [77, 94, 111, 128],
    [73, 89, 105, 122],
    [69, 85, 100, 116],
    [66, 80, 95, 110],
    [62, 76, 90, 104],
    [59, 72, 86, 99],
    [56, 69, 81, 94],
    [53, 65, 77, 89],
    [51, 62, 73, 85],
    [48, 59, 69, 80],
    [46, 56, 66, 76],
    [43, 53, 63, 72],
    [41, 50, 59, 69],
    [39, 48, 56, 65],
    [37, 45, 54, 62],
    [35, 43, 51, 59],
    [33, 41, 48, 56],
    [32, 39, 46, 53],
    [30, 37, 43, 50],
    [29, 35, 41, 48],
    [27, 33, 39, 45],
    [26, 31, 37, 43],
    [24, 30, 35, 41],
    [23, 28, 33, 39],
    [22, 27, 32, 37],
    [21, 26, 30, 35],
    [20, 24, 29, 33],
    [19, 23, 27, 31],
    [18, 22, 26, 30],
    [17, 21, 25, 28],
    [16, 20, 23, 27],
    [15, 19, 22, 25],
    [14, 18, 21, 24],
    [14, 17, 20, 23],
    [13, 16, 19, 22],
    [12, 15, 18, 21],
    [12, 14, 17, 20],
    [11, 14, 16, 19],
    [11, 13, 15, 18],
    [10, 12, 15, 17],
    [10, 12, 14, 16],
    [9, 11, 13, 15],
    [9, 11, 12, 14],
    [8, 10, 12, 14],
    [8, 9, 11, 13],
    [7, 9, 11, 12],
    [7, 9, 10, 12],
    [7, 8, 10, 11],
    [6, 8, 9, 11],
    [6, 7, 9, 10],
    [6, 7, 8, 9],
    [2, 2, 2, 2],
];
const RENORM: [u32; 32] = [
    6, 5, 4, 4, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

pub struct Contexts {
    pub state: [u8; CONTEXTS],
    /// Persistent Golomb-Rice statistics (spec 7.3.8.11 with
    /// `persistent_rice_adaptation_enabled_flag`): four sets indexed by
    /// luma/chroma and transformed/non-transformed (HM
    /// m_golombRiceAdaptationStatistics).
    pub rice: [u32; 4],
}

fn init_state(init: u8, qp: i32) -> u8 {
    let slope = i32::from(init >> 4) * 5 - 45;
    let offset = (i32::from(init & 15) << 3) - 16;
    let v = ((slope * qp) >> 4) + offset;
    let v = v.clamp(1, 126);
    let mps = (v >= 64) as u8;
    (((if mps != 0 { v - 64 } else { 63 - v }) as u8) << 1) + mps
}

impl Contexts {
    pub fn new(slice_type: u8, qp: i32, cabac_init: bool) -> Self {
        // HEVC switches the P/B initialisation table when cabac_init_flag is set.
        let mut t = usize::from(slice_type);
        if cabac_init && slice_type < 2 {
            t = 1 - t;
        }
        let qp = qp.clamp(0, 51);
        let mut state = [0u8; CONTEXTS];
        let mut put = |base: usize, values: &[u8]| {
            for (i, &v) in values.iter().enumerate() {
                state[base + i] = init_state(v, qp);
            }
        };
        put(CU_TRANSQUANT_BYPASS, &INIT_TRANSQUANT[t]);
        put(SPLIT, &INIT_SPLIT[t]);
        put(SKIP, &INIT_SKIP[t]);
        put(MERGE_FLAG, &INIT_MERGE_FLAG[t]);
        put(MERGE_IDX, &INIT_MERGE_IDX[t]);
        put(PART_SIZE, &INIT_PART_SIZE[t]);
        put(PRED_MODE, &INIT_PRED_MODE[t]);
        put(INTRA_PRED, &INIT_INTRA_PRED[t]);
        put(CHROMA_PRED, &INIT_CHROMA_PRED[t]);
        put(INTER_DIR, &INIT_INTER_DIR[t]);
        put(MVD, &INIT_MVD[t]);
        put(REF_PIC, &INIT_REF_PIC[t]);
        put(DQP, &INIT_DQP[t]);
        put(CHROMA_QP_FLAG, &INIT_CHROMA_QP_FLAG[t]);
        put(CHROMA_QP_IDC, &INIT_CHROMA_QP_IDC[t]);
        put(CBF, &INIT_CBF[t]);
        put(ROOT_CBF, &INIT_ROOT_CBF[t]);
        put(LAST_X, &INIT_LAST[t]);
        put(LAST_Y, &INIT_LAST[t]);
        put(SIG_CG, &INIT_SIG_CG[t]);
        put(SIG, &INIT_SIG[t]);
        put(ONE, &INIT_ONE[t]);
        put(ABS, &INIT_ABS[t]);
        put(MVP_IDX, &INIT_MVP_IDX[t]);
        put(SAO_MERGE, &INIT_SAO_MERGE[t]);
        put(SAO_TYPE, &INIT_SAO_TYPE[t]);
        put(TRANS_SUBDIV, &INIT_TRANS_SUBDIV[t]);
        put(TRANSFORM_SKIP, &INIT_TRANSFORM_SKIP[t]);
        put(RDPCM_FLAG, &INIT_RDPCM_FLAG[t]);
        put(RDPCM_DIR, &INIT_RDPCM_DIR[t]);
        put(CROSS_COMPONENT, &INIT_CROSS_COMPONENT[t]);
        Self {
            state,
            rice: [0; 4],
        }
    }
}

/// Arithmetic decoder working from a byte slice that begins at the CABAC payload.
pub struct Cabac<'a> {
    data: &'a [u8],
    start: usize,
    pos: usize,
    end: usize,
    range: u32,
    value: u64,
    bits_needed: i32,
    pcm_bit: u32,
    bin_n: u64,
    bintrace: bool,
    eptrace: bool,
}

impl<'a> Cabac<'a> {
    pub fn new(data: &'a [u8], offset: usize) -> Self {
        Self::new_bounded(data, offset, data.len())
    }

    /// A CABAC substream that must not read past `end`; a tile or WPP row is
    /// an independent substream and bytes from the next one are not part of
    /// it (spec 7.3.8.1).
    pub fn new_bounded(data: &'a [u8], offset: usize, end: usize) -> Self {
        let offset = offset.min(data.len());
        let end = end.clamp(offset, data.len());
        let mut out = Self {
            data,
            start: offset,
            pos: offset,
            end,
            range: 0x1FE,
            value: 0,
            bits_needed: -8,
            pcm_bit: 0,
            bin_n: 0,
            bintrace: bintrace_enabled(),
            eptrace: eptrace_enabled(),
        };
        let a = out.byte();
        let b = out.byte();
        out.value = ((u64::from(a) << 8) | u64::from(b)) << 32;
        out
    }

    #[inline(always)]
    fn byte(&mut self) -> u8 {
        let v = if self.pos < self.end {
            self.data[self.pos]
        } else {
            0
        };
        self.pos += 1;
        v
    }

    #[inline(always)]
    fn refill(&mut self) {
        let word = if let Some(chunk) = self
            .data
            .get(self.pos..self.pos + 4)
            .filter(|_| self.pos + 4 <= self.end)
        {
            self.pos += 4;
            u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        } else {
            let b0 = u32::from(self.byte());
            let b1 = u32::from(self.byte());
            let b2 = u32::from(self.byte());
            let b3 = u32::from(self.byte());
            (b0 << 24) | (b1 << 16) | (b2 << 8) | b3
        };
        self.value = self
            .value
            .wrapping_add(u64::from(word) << (self.bits_needed as u32 + 8));
        self.bits_needed -= 32;
    }

    pub fn bin_count(&self) -> u64 {
        self.bin_n
    }

    pub fn byte_pos(&self) -> usize {
        self.pos
    }

    pub fn bits_pending(&self) -> i32 {
        self.bits_needed
    }

    #[inline(always)]
    pub fn decode(&mut self, state: &mut u8) -> u32 {
        let this_n = self.bin_n;
        self.bin_n += 1;
        let s = *state;
        // `self.range` stays in [256, 510] before subtracting `lps`, so `(range >> 6) - 4 == (range >> 6) & 3`.
        let col = ((self.range >> 6) & 3) as usize;
        let lps = u32::from(LPS[(s >> 1) as usize][col]);
        self.range = self.range.wrapping_sub(lps);
        let scaled = u64::from(self.range) << 39;
        let bit;
        if self.value < scaled {
            bit = u32::from(s & 1);
            *state = NEXT_MPS[usize::from(s)];
            if scaled < (256u64 << 39) {
                self.range = (scaled >> 38) as u32;
                self.value = self.value.wrapping_add(self.value);
                self.bits_needed += 1;
                if self.bits_needed >= 0 {
                    self.refill();
                }
            }
        } else {
            bit = u32::from(1 - (s & 1));
            let num_bits = RENORM[(lps >> 3) as usize];
            self.value = self.value.wrapping_sub(scaled).wrapping_shl(num_bits);
            self.range = lps.wrapping_shl(num_bits);
            *state = NEXT_LPS[usize::from(s)];
            self.bits_needed += num_bits as i32;
            if self.bits_needed >= 0 {
                self.refill();
            }
        }
        if self.bintrace {
            trace_bin(this_n, bit, self.range, self.value, self.bits_needed, s);
        }
        bit
    }

    #[inline(always)]
    pub fn bypass(&mut self) -> u32 {
        let r = if self.range == 256 {
            self.aligned_bins(1)
        } else {
            self.value = self.value.wrapping_add(self.value);
            self.bits_needed += 1;
            if self.bits_needed >= 0 {
                self.refill();
            }
            let scaled = u64::from(self.range) << 39;
            if self.value >= scaled {
                self.value = self.value.wrapping_sub(scaled);
                1
            } else {
                0
            }
        };
        if self.eptrace {
            trace_ep(self.bin_n, r, self.range, self.value);
        }
        r
    }

    #[inline(always)]
    pub fn bins(&mut self, num_bins: u32) -> u32 {
        if num_bins == 0 {
            return 0;
        }
        if self.range == 256 {
            return self.aligned_bins(num_bins);
        }
        let mut bins = 0;
        let mut left = num_bins;
        while left > 0 {
            let take = left.min(8);
            self.bits_needed += take as i32;
            self.value <<= take;
            if self.bits_needed >= 0 {
                self.refill();
            }
            let mut scaled = u64::from(self.range) << (39 + take);
            for _ in 0..take {
                bins += bins;
                scaled >>= 1;
                if self.value >= scaled {
                    bins += 1;
                    self.value = self.value.wrapping_sub(scaled);
                }
            }
            left -= take;
        }
        bins
    }

    #[inline(always)]
    pub fn aligned_bins(&mut self, num_bins: u32) -> u32 {
        let mut bins = 0;
        let mut left = num_bins;
        while left > 0 {
            let take = left.min(8);
            let mask = (1u64 << take) - 1;
            let new = ((self.value >> (47 - take)) & mask) as u32;
            bins = (bins << take) | new;
            self.value = self.value.wrapping_shl(take) & 0x7FFF_FFFF_FFFF;
            left -= take;
            self.bits_needed += take as i32;
            if self.bits_needed >= 0 {
                self.refill();
            }
        }
        bins
    }

    /// Byte-aligns the arithmetic coder before a bypass run (spec 9.3.2.2,
    /// `cabac_bypass_alignment_enabled_flag`).
    pub fn align(&mut self) {
        self.range = 256;
    }

    #[inline(always)]
    pub fn terminate(&mut self) -> u32 {
        self.range = self.range.wrapping_sub(2);
        let scaled = u64::from(self.range) << 39;
        if self.value >= scaled {
            1
        } else {
            if scaled < (256u64 << 39) {
                self.range = (scaled >> 38) as u32;
                self.value = self.value.wrapping_add(self.value);
                self.bits_needed += 1;
                if self.bits_needed >= 0 {
                    self.refill();
                }
            }
            0
        }
    }

    /// Reads `bits` raw bits at the current byte position (used by PCM).
    pub fn read_pcm(&mut self, bits: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..bits {
            let byte = self.data.get(self.pos).copied().unwrap_or(0);
            let bit = (byte >> (7 - (self.pcm_bit & 7))) & 1;
            self.pcm_bit += 1;
            if self.pcm_bit & 7 == 0 {
                self.pos += 1;
            }
            v = (v << 1) | u32::from(bit);
        }
        v
    }

    /// Moves the raw-bit cursor to the first byte after the arithmetic-coded bits.
    pub fn align_pcm(&mut self) {
        let extra = ((-self.bits_needed).max(0) as usize).saturating_sub(1) / 8;
        self.pos = self.pos.saturating_sub(extra);
        self.pcm_bit = 0;
    }

    /// Restarts the arithmetic decoder at the current byte position.
    pub fn restart(&mut self) {
        self.start = self.pos;
        self.range = 0x1FE;
        self.bits_needed = -8;
        self.pcm_bit = 0;
        let a = self.byte();
        let b = self.byte();
        self.value = ((u64::from(a) << 8) | u64::from(b)) << 32;
    }
}
