//! Granule decoding: Huffman, requantization, stereo, reordering, alias reduction,
//! inverse MDCT and the polyphase synthesis bank.

use crate::tables::{
    BAND_SIZE_LONG, BAND_SIZE_SHORT, CSA, ENWINDOW, HUFF_COUNTS, HUFF_LENS, HUFF_OFFSETS,
    HUFF_SELECT, HUFF_SYMS, IS_TABLE, LSF_NSF, PRETAB, QUAD_BITS, QUAD_CODES, SLEN,
};
use std::f64::consts::PI;
use std::sync::OnceLock;

/// The standard requantization is normalized with this factor before the IMDCT.
const IMDCT_SCALAR: f64 = 1.759;

/// Final output gain. The synthesis window is the reference decoder's floating point prototype;
/// the standard inverse MDCT used here is `1 / (32 / IMDCT_SCALAR)` times that decoder's internal
/// normalization, so this constant restores the same full scale.
const OUTPUT_GAIN: f32 = (IMDCT_SCALAR / 32.0) as f32;

/// A granule of one channel: side info plus the 576 requantized frequency lines.
#[derive(Clone)]
pub struct Granule {
    pub part2_3_length: u16,
    pub big_values: u16,
    pub global_gain: u8,
    pub scalefac_compress: u16,
    pub switch_point: bool,
    pub block_type: u8,
    pub table_select: [u8; 3],
    pub subblock_gain: [u8; 3],
    pub region_size: [u16; 3],
    pub preflag: u8,
    pub scalefac_scale: u8,
    pub count1table_select: u8,
    pub scfsi: u8,
    pub scale_factors: [u8; 40],
    pub long_end: u8,
    pub short_start: u8,
    pub sb_hybrid: [f32; 576],
}

impl Default for Granule {
    fn default() -> Self {
        Self {
            part2_3_length: 0,
            big_values: 0,
            global_gain: 0,
            scalefac_compress: 0,
            switch_point: false,
            block_type: 0,
            table_select: [0; 3],
            subblock_gain: [0; 3],
            region_size: [0; 3],
            preflag: 0,
            scalefac_scale: 0,
            count1table_select: 0,
            scfsi: 0,
            scale_factors: [0; 40],
            long_end: 0,
            short_start: 0,
            sb_hybrid: [0.0; 576],
        }
    }
}

/// Big-endian bit reader over the main-data reservoir. Reads past the end as zero bits, which
/// matches how a truncated frame is tolerated.
pub struct Bits<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    pub fn peek(&self, n: u32) -> u32 {
        let mut value = 0u32;
        for i in 0..n as usize {
            let bit = self.pos + i;
            let byte = bit >> 3;
            value = (value << 1)
                | if byte < self.data.len() {
                    ((self.data[byte] >> (7 - (bit & 7))) & 1) as u32
                } else {
                    0
                };
        }
        value
    }

    pub fn read(&mut self, n: u32) -> u32 {
        let value = self.peek(n);
        self.pos = self.pos.saturating_add(n as usize);
        value
    }

    pub fn skip(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n);
    }
}

/// One Huffman table: a ten bit prefix lookup plus a binary tree for the remaining long codes.
struct Vlc {
    lut: Vec<u32>,
    nodes: Vec<Node>,
}

#[derive(Clone, Copy)]
pub(crate) struct Node {
    child: [i16; 2],
    sym: i16,
}

impl Vlc {
    fn build(lengths: &[u8], symbols: &[u8]) -> Self {
        let mut nodes = vec![Node {
            child: [-1, -1],
            sym: -1,
        }];
        let mut code = 0u64;
        for (&len, &symbol) in lengths.iter().zip(symbols) {
            if len > 0 {
                let bits = (code >> (32 - len)) as u32;
                let mut node = 0usize;
                for depth in 0..len as u32 {
                    let bit = ((bits >> (len as u32 - 1 - depth)) & 1) as usize;
                    let child = nodes[node].child[bit];
                    if child < 0 {
                        let index = nodes.len();
                        nodes.push(Node {
                            child: [-1, -1],
                            sym: -1,
                        });
                        nodes[node].child[bit] = index as i16;
                        node = index;
                    } else {
                        node = child as usize;
                    }
                }
                nodes[node].sym = symbol as i16;
                code += 1u64 << (32 - len as u32);
            }
        }
        let mut vlc = Self {
            lut: vec![0; 1 << 10],
            nodes,
        };
        for prefix in 0..(1u32 << 10) {
            let mut node = 0usize;
            let mut depth = 0u32;
            loop {
                if vlc.nodes[node].sym >= 0 {
                    vlc.lut[prefix as usize] =
                        0x8000_0000 | ((depth as u32) << 16) | vlc.nodes[node].sym as u32;
                    break;
                }
                if depth == 10 {
                    break;
                }
                let bit = ((prefix >> (9 - depth)) & 1) as usize;
                let child = vlc.nodes[node].child[bit];
                if child < 0 {
                    break;
                }
                node = child as usize;
                depth += 1;
            }
        }
        vlc
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Option<u16> {
        let entry = self.lut[bits.peek(10) as usize];
        if entry & 0x8000_0000 != 0 {
            bits.skip(((entry >> 16) & 0x3f) as usize);
            return Some((entry & 0xffff) as u16);
        }
        let mut node = 0usize;
        for _ in 0..24 {
            let bit = bits.read(1) as usize;
            let child = self.nodes[node].child[bit];
            if child < 0 {
                return None;
            }
            node = child as usize;
            if self.nodes[node].sym >= 0 {
                return Some(self.nodes[node].sym as u16);
            }
        }
        None
    }
}

/// Count1 quadrature lookup: up to six bits, each set bit is a non-zero coefficient.
struct QuadVlc {
    lut: Vec<u32>,
    nodes: Vec<Node>,
}

impl QuadVlc {
    fn build(codes: &[u8], lengths: &[u8]) -> Self {
        let mut vlc = Vlc {
            lut: Vec::new(),
            nodes: vec![Node {
                child: [-1, -1],
                sym: -1,
            }],
        };
        for (symbol, (&code, &len)) in codes.iter().zip(lengths).enumerate() {
            let mut node = 0usize;
            for depth in 0..len as u32 {
                let bit = ((code as u32 >> (len as u32 - 1 - depth)) & 1) as usize;
                let child = vlc.nodes[node].child[bit];
                if child < 0 {
                    let index = vlc.nodes.len();
                    vlc.nodes.push(Node {
                        child: [-1, -1],
                        sym: -1,
                    });
                    vlc.nodes[node].child[bit] = index as i16;
                    node = index;
                } else {
                    node = child as usize;
                }
            }
            // The symbol is the four-bit count1 pattern (the table index), not the code word:
            // the decoder later uses it as the mask of the four coefficients.
            vlc.nodes[node].sym = symbol as i16;
        }
        vlc.lut = vec![0; 1 << 6];
        for prefix in 0..(1u32 << 6) {
            let mut node = 0usize;
            let mut depth = 0u32;
            loop {
                if vlc.nodes[node].sym >= 0 {
                    vlc.lut[prefix as usize] =
                        0x8000_0000 | (depth << 16) | vlc.nodes[node].sym as u32;
                    break;
                }
                if depth == 6 {
                    break;
                }
                let bit = ((prefix >> (5 - depth)) & 1) as usize;
                let child = vlc.nodes[node].child[bit];
                if child < 0 {
                    break;
                }
                node = child as usize;
                depth += 1;
            }
        }
        Self {
            lut: vlc.lut,
            nodes: vlc.nodes,
        }
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Option<u16> {
        let entry = self.lut[bits.peek(6) as usize];
        if entry & 0x8000_0000 != 0 {
            bits.skip(((entry >> 16) & 0x3f) as usize);
            return Some((entry & 0xffff) as u16);
        }
        let mut node = 0usize;
        for _ in 0..8 {
            let bit = bits.read(1) as usize;
            let child = self.nodes[node].child[bit];
            if child < 0 {
                return None;
            }
            node = child as usize;
            if self.nodes[node].sym >= 0 {
                return Some(self.nodes[node].sym as u16);
            }
        }
        None
    }
}

pub(crate) struct Dsp {
    rot9_cos: [f32; 9],
    rot9_sin: [f32; 9],
    tw9_re: [f32; 9],
    tw9_im: [f32; 9],
    rot3_cos: [f32; 3],
    rot3_sin: [f32; 3],
    dct_inv2cos32: [f32; 16],
    dct_inv2cos16: [f32; 8],
    dct_inv2cos8: [f32; 4],
    dct_inv2cos4: [f32; 2],
    window: [f32; 512],
    expval: [[f32; 16]; 512],
    exp_table: [f32; 512],
    exp_4_3: [i8; (8191 + 16) * 4],
    value_4_3: [u32; (8191 + 16) * 4],
    is_lsf: [[[f32; 16]; 2]; 2],
    window_long: [[f32; 36]; 4],
    window_short: [f32; 12],
    vlc: Vec<Vlc>,
    quad: [QuadVlc; 2],
    band_index: [[u16; 23]; 9],
}

static DSP: OnceLock<Dsp> = OnceLock::new();

pub fn dsp() -> &'static Dsp {
    DSP.get_or_init(build_dsp)
}

fn build_dsp() -> Dsp {
    let mut rot9_cos = [0.0f32; 9];
    let mut rot9_sin = [0.0f32; 9];
    let mut tw9_re = [0.0f32; 9];
    let mut tw9_im = [0.0f32; 9];
    for idx in 0..9 {
        let angle = -PI * (idx as f64 + 0.125) / 18.0;
        let (s, c) = angle.sin_cos();
        rot9_cos[idx] = c as f32;
        rot9_sin[idx] = s as f32;
        let tw_angle = -2.0 * PI * idx as f64 / 9.0;
        let (ts, tc) = tw_angle.sin_cos();
        tw9_re[idx] = tc as f32;
        tw9_im[idx] = ts as f32;
    }
    let mut rot3_cos = [0.0f32; 3];
    let mut rot3_sin = [0.0f32; 3];
    for idx in 0..3 {
        let angle = -PI * (idx as f64 + 0.125) / 6.0;
        let (s, c) = angle.sin_cos();
        rot3_cos[idx] = c as f32;
        rot3_sin[idx] = s as f32;
    }
    let mut dct_inv2cos32 = [0.0f32; 16];
    for (k, slot) in dct_inv2cos32.iter_mut().enumerate() {
        *slot = (0.5 / ((2.0 * k as f64 + 1.0) * PI / 64.0).cos()) as f32;
    }
    let mut dct_inv2cos16 = [0.0f32; 8];
    for (k, slot) in dct_inv2cos16.iter_mut().enumerate() {
        *slot = (0.5 / ((2.0 * k as f64 + 1.0) * PI / 32.0).cos()) as f32;
    }
    let mut dct_inv2cos8 = [0.0f32; 4];
    for (k, slot) in dct_inv2cos8.iter_mut().enumerate() {
        *slot = (0.5 / ((2.0 * k as f64 + 1.0) * PI / 16.0).cos()) as f32;
    }
    let mut dct_inv2cos4 = [0.0f32; 2];
    for (k, slot) in dct_inv2cos4.iter_mut().enumerate() {
        *slot = (0.5 / ((2.0 * k as f64 + 1.0) * PI / 8.0).cos()) as f32;
    }
    // Requantization tables, generated exactly like the reference floating point decoder:
    // value^(4/3) * 2^(exponent/4) / IMDCT_SCALAR.
    let exp2_lut = [
        1.0f64,
        1.18920711500272106672,
        std::f64::consts::SQRT_2,
        1.68179283050742908606,
    ];
    let mut pow43 = [0.0f64; 16];
    for (i, value) in pow43.iter_mut().enumerate() {
        *value = i as f64 * (i as f64).cbrt();
    }
    let mut expval = [[0.0f32; 16]; 512];
    let mut exp2_base = 2.0f64.powi(-72);
    for (exponent, row) in expval.iter_mut().enumerate() {
        if exponent != 0 && (exponent & 3) == 0 {
            exp2_base *= 2.0;
        }
        let exp2_val = exp2_base * exp2_lut[exponent & 3] / IMDCT_SCALAR;
        for (value, slot) in row.iter_mut().enumerate() {
            *slot = (pow43[value] * exp2_val) as f32;
        }
    }
    let mut exp_table = [0.0f32; 512];
    for (exponent, slot) in exp_table.iter_mut().enumerate() {
        *slot = expval[exponent][1];
    }

    // Integer value^(4/3) * 2^(exponent/4) used for the linbits escape values.
    let size = (8191 + 16) * 4;
    let mut exp_4_3 = [0i8; (8191 + 16) * 4];
    let mut value_4_3 = [0u32; (8191 + 16) * 4];
    let mut pow43_val = 0.0f64;
    for i in 1..size {
        let value = i as f64 / 4.0;
        if (i & 3) == 0 {
            pow43_val = value / IMDCT_SCALAR * value.cbrt();
        }
        let f = pow43_val * exp2_lut[i & 3];
        if f > 0.0 {
            let bits = f.to_bits();
            let mut e = ((bits >> 52) & 0x7ff) as i32 - 1022;
            let fm = f * 2.0f64.powi(-e);
            let m = (fm * (1u64 << 31) as f64).round() as u32;
            e += 23 - 31 + 5 - 100;
            value_4_3[i] = m;
            exp_4_3[i] = (-e).clamp(-128, 127) as i8;
        }
    }

    // Intensity stereo coefficients for MPEG-2/2.5.
    let mut is_lsf = [[[0.0f32; 16]; 2]; 2];
    for i in 0..16 {
        for j in 0..2 {
            let e = -((j + 1) as f64) * (((i + 1) >> 1) as f64);
            let f = (e / 4.0).exp2();
            let k = i & 1;
            is_lsf[j][k ^ 1][i] = f as f32;
            is_lsf[j][k][i] = 1.0;
        }
    }

    // Long block windows: normal, start, (short handled separately), stop.
    let mut window_long = [[0.0f32; 36]; 4];
    for i in 0..36 {
        let base = (PI * (i as f64 + 0.5) / 36.0).sin() as f32;
        window_long[0][i] = base;
        window_long[1][i] = if i >= 30 {
            0.0
        } else if i >= 24 {
            (PI * (i as f64 - 18.0 + 0.5) / 12.0).sin() as f32
        } else if i >= 18 {
            1.0
        } else {
            base
        };
        window_long[3][i] = if i < 6 {
            0.0
        } else if i < 12 {
            (PI * (i as f64 - 6.0 + 0.5) / 12.0).sin() as f32
        } else if i < 18 {
            1.0
        } else {
            base
        };
    }
    let mut window_short = [0.0f32; 12];
    for (i, value) in window_short.iter_mut().enumerate() {
        *value = (PI * (i as f64 + 0.5) / 12.0).sin() as f32;
    }

    // Synthesis window from the ISO prototype half window, with the standard sign pattern.
    let mut window = [0.0f32; 512];
    let scale = 2.0f32.powi(-(16 + 23));
    for i in 0..=256 {
        let mut value = ENWINDOW[i] as f32 * scale;
        window[i] = value;
        if (i & 63) != 0 {
            value = -value;
        }
        if i != 0 {
            window[512 - i] = value;
        }
    }

    // Huffman tables, canonical codes assigned in the order of the standard's code lists.
    let mut vlc = Vec::with_capacity(15);
    for table in 0..15 {
        let offset = HUFF_OFFSETS[table] as usize;
        let count = HUFF_COUNTS[table] as usize;
        vlc.push(Vlc::build(
            &HUFF_LENS[offset..offset + count],
            &HUFF_SYMS[offset..offset + count],
        ));
    }
    let quad = [
        QuadVlc::build(&QUAD_CODES[0], &QUAD_BITS[0]),
        QuadVlc::build(&QUAD_CODES[1], &QUAD_BITS[1]),
    ];

    let mut band_index = [[0u16; 23]; 9];
    for (rate, row) in band_index.iter_mut().enumerate() {
        let mut index = 0u16;
        for (band, slot) in row.iter_mut().enumerate().take(22) {
            *slot = index;
            index += BAND_SIZE_LONG[rate][band] as u16 / 2;
        }
        row[22] = index;
    }

    Dsp {
        rot9_cos,
        rot9_sin,
        tw9_re,
        tw9_im,
        rot3_cos,
        rot3_sin,
        dct_inv2cos32,
        dct_inv2cos16,
        dct_inv2cos8,
        dct_inv2cos4,
        window,
        expval,
        exp_table,
        exp_4_3,
        value_4_3,
        is_lsf,
        window_long,
        window_short,
        vlc,
        quad,
        band_index,
    }
}

impl Dsp {
    /// `value^(4/3) * 2^(exponent/4)` for the linbits escape path.
    fn unscale(&self, value: u32, exponent: i32) -> f32 {
        let index = 4 * value as usize + (exponent & 3) as usize;
        if index >= self.value_4_3.len() {
            return 0.0;
        }
        let e = self.exp_4_3[index] as i32 - (exponent >> 2);
        if e > 31 {
            return 0.0;
        }
        let m = self.value_4_3[index];
        if e < 0 {
            return m.wrapping_shl((-e) as u32) as f32;
        }
        let m = (m + ((1u32 << e) >> 1)) >> e;
        m as f32
    }

    pub fn band_index_long(&self, rate: usize, band: usize) -> u16 {
        self.band_index[rate][band.min(22)]
    }

    /// Parses scalefactors, computes exponents and decodes the Huffman residue for one granule.
    pub fn decode_granule(
        &self,
        bits: &mut Bits<'_>,
        g: &mut Granule,
        previous_scale_factors: &[u8; 40],
        lsf: bool,
        sample_rate_index: usize,
        is_intensity_channel: bool,
        granule_start: usize,
    ) -> bool {
        let end = granule_start + g.part2_3_length as usize;
        if !lsf {
            let slen1 = SLEN[0][g.scalefac_compress as usize & 15] as u32;
            let slen2 = SLEN[1][g.scalefac_compress as usize & 15] as u32;
            if g.block_type == 2 {
                let n = if g.switch_point { 17 } else { 18 };
                let mut j = 0usize;
                for _ in 0..n {
                    g.scale_factors[j] = if slen1 > 0 { bits.read(slen1) as u8 } else { 0 };
                    j += 1;
                }
                for _ in 0..18 {
                    g.scale_factors[j] = if slen2 > 0 { bits.read(slen2) as u8 } else { 0 };
                    j += 1;
                }
                for _ in 0..3 {
                    g.scale_factors[j] = 0;
                    j += 1;
                }
            } else {
                let sc = *previous_scale_factors;
                let mut j = 0usize;
                for k in 0..4 {
                    let n = if k == 0 { 6 } else { 5 };
                    if (g.scfsi & (0x8 >> k)) == 0 {
                        let slen = if k < 2 { slen1 } else { slen2 };
                        for _ in 0..n {
                            g.scale_factors[j] = if slen > 0 { bits.read(slen) as u8 } else { 0 };
                            j += 1;
                        }
                    } else {
                        for _ in 0..n {
                            g.scale_factors[j] = sc[j];
                            j += 1;
                        }
                    }
                }
                g.scale_factors[j] = 0;
            }
        } else {
            let tindex = if g.block_type == 2 {
                if g.switch_point { 2 } else { 1 }
            } else {
                0
            };
            let mut sf = g.scalefac_compress as i32;
            let (tindex2, slen) = if is_intensity_channel {
                sf >>= 1;
                if sf < 180 {
                    (3usize, lsf_expand(sf, 6, 6, 0))
                } else if sf < 244 {
                    (4usize, lsf_expand(sf - 180, 4, 4, 0))
                } else {
                    (5usize, lsf_expand(sf - 244, 3, 0, 0))
                }
            } else if sf < 400 {
                (0usize, lsf_expand(sf, 5, 4, 4))
            } else if sf < 500 {
                (1usize, lsf_expand(sf - 400, 5, 4, 0))
            } else {
                g.preflag = 1;
                (2usize, lsf_expand(sf - 500, 3, 0, 0))
            };
            let mut j = 0usize;
            for k in 0..4 {
                let n = LSF_NSF[tindex2][tindex][k] as usize;
                let sl = slen[k];
                for _ in 0..n {
                    g.scale_factors[j] = if sl > 0 {
                        bits.read(sl as u32) as u8
                    } else {
                        0
                    };
                    j += 1;
                }
            }
            while j < 40 {
                g.scale_factors[j] = 0;
                j += 1;
            }
        }

        let mut exponents = [0i16; 576];
        compute_exponents(g, &mut exponents, lsf, sample_rate_index);

        self.huffman(bits, g, &exponents, end)
    }

    fn huffman(
        &self,
        bits: &mut Bits<'_>,
        g: &mut Granule,
        exponents: &[i16; 576],
        end: usize,
    ) -> bool {
        let mut s_index = 0usize;
        for region in 0..3 {
            let pairs = g.region_size[region] as usize;
            if pairs == 0 {
                continue;
            }
            let (table, linbits) = HUFF_SELECT[g.table_select[region] as usize];
            if table == 0xff {
                let stop = (s_index + 2 * pairs).min(576);
                g.sb_hybrid[s_index..stop].fill(0.0);
                s_index += 2 * pairs;
                continue;
            }
            let vlc = &self.vlc[table as usize];
            for _ in 0..pairs {
                if bits.pos >= end {
                    break;
                }
                let Some(symbol) = vlc.decode(bits) else {
                    break;
                };
                if symbol == 0 {
                    if s_index + 1 < 576 {
                        g.sb_hybrid[s_index] = 0.0;
                        g.sb_hybrid[s_index + 1] = 0.0;
                    }
                    s_index += 2;
                    continue;
                }
                let exponent = exponents[s_index.min(575)] as i32;
                if (symbol >> 4) != 0 && (symbol & 15) != 0 {
                    let mut x = (symbol >> 4) as u32;
                    let mut y = (symbol & 15) as u32;
                    if x < 15 {
                        let mut v = self.expval[exponent.clamp(0, 511) as usize][x as usize];
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[s_index] = v;
                    } else {
                        x += bits.read(linbits as u32);
                        let mut v = self.unscale(x, exponent);
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[s_index] = v;
                    }
                    if y < 15 {
                        let mut v = self.expval[exponent.clamp(0, 511) as usize][y as usize];
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[s_index + 1] = v;
                    } else {
                        y += bits.read(linbits as u32);
                        let mut v = self.unscale(y, exponent);
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[s_index + 1] = v;
                    }
                } else {
                    let mut x = (symbol >> 4) as u32;
                    let y = (symbol & 15) as u32;
                    x += y;
                    let slot = s_index + usize::from(y != 0);
                    if x < 15 {
                        let mut v = self.expval[exponent.clamp(0, 511) as usize][x as usize];
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[slot] = v;
                    } else {
                        x += bits.read(linbits as u32);
                        let mut v = self.unscale(x, exponent);
                        if bits.read(1) != 0 {
                            v = -v;
                        }
                        g.sb_hybrid[slot] = v;
                    }
                    g.sb_hybrid[s_index + usize::from(y == 0)] = 0.0;
                }
                s_index += 2;
            }
        }

        let quad = &self.quad[g.count1table_select as usize];
        while s_index <= 572 {
            if bits.pos >= end {
                break;
            }
            let Some(mut code) = quad.decode(bits) else {
                break;
            };
            g.sb_hybrid[s_index..s_index + 4].fill(0.0);
            while code != 0 {
                const IDXTAB: [usize; 16] = [3, 3, 2, 2, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
                let index = IDXTAB[code as usize];
                let position = s_index + index;
                code ^= 8 >> index;
                let mut v = self.exp_table[exponents[position.min(575)].clamp(0, 511) as usize];
                if bits.read(1) != 0 {
                    v = -v;
                }
                g.sb_hybrid[position] = v;
            }
            s_index += 4;
        }

        let stop = s_index.min(576);
        g.sb_hybrid[stop..].fill(0.0);
        bits.pos = end;
        true
    }

    /// Reorders the three short windows of each band into time order.
    pub fn reorder(&self, g: &mut Granule, sample_rate_index: usize) {
        if g.block_type != 2 {
            return;
        }
        let mut ptr = if g.switch_point {
            if sample_rate_index != 8 { 36 } else { 72 }
        } else {
            0
        };
        let mut tmp = [0.0f32; 576];
        for band in g.short_start as usize..13 {
            let len = BAND_SIZE_SHORT[sample_rate_index][band] as usize;
            if len == 0 || ptr + 3 * len > 576 {
                break;
            }
            for j in 0..len {
                tmp[3 * j] = g.sb_hybrid[ptr + j];
                tmp[3 * j + 1] = g.sb_hybrid[ptr + j + len];
                tmp[3 * j + 2] = g.sb_hybrid[ptr + j + 2 * len];
            }
            g.sb_hybrid[ptr..ptr + 3 * len].copy_from_slice(&tmp[..3 * len]);
            ptr += 3 * len;
        }
    }

    /// Applies the alias reduction butterflies between adjacent long subbands.
    pub fn antialias(&self, g: &mut Granule) {
        let n = if g.block_type == 2 {
            if !g.switch_point {
                return;
            }
            1
        } else {
            31
        };
        for band in 0..n {
            let base = (band + 1) * 18;
            for j in 0..8 {
                let a = base - 1 - j;
                let b = base + j;
                let tmp0 = g.sb_hybrid[a];
                let tmp1 = g.sb_hybrid[b];
                g.sb_hybrid[a] = tmp0 * CSA[j][0] - tmp1 * CSA[j][1];
                g.sb_hybrid[b] = tmp0 * CSA[j][1] + tmp1 * CSA[j][0];
            }
        }
    }

    /// IMDCT and overlap-add for one granule, writing 18 blocks of 32 subband samples.
    #[inline]
    fn imdct36_fast(&self, input: &[f32], out: &mut [f32; 36]) {
        const SIN60: f32 = 0.866_025_4;
        let mut re = [0.0f32; 9];
        let mut im = [0.0f32; 9];
        for idx in 0..9 {
            let a = -input[17 - 2 * idx];
            let b = input[2 * idx];
            let c = self.rot9_cos[idx];
            let s = self.rot9_sin[idx];
            re[idx] = a * c - b * s;
            im[idx] = a * s + b * c;
        }
        // 3x3 digit-reversal transpose.
        for (a, b) in [(1, 3), (2, 6), (5, 7)] {
            re.swap(a, b);
            im.swap(a, b);
        }
        // Stage 1: radix-3 (len = 3), twiddle-free.
        for start in [0usize, 3, 6] {
            let (x0r, x0i) = (re[start], im[start]);
            let (x1r, x1i) = (re[start + 1], im[start + 1]);
            let (x2r, x2i) = (re[start + 2], im[start + 2]);
            let sr = x1r + x2r;
            let si = x1i + x2i;
            let dr = x1r - x2r;
            let di = x1i - x2i;
            let mr = x0r - 0.5 * sr;
            let mi = x0i - 0.5 * si;
            re[start] = x0r + sr;
            im[start] = x0i + si;
            re[start + 1] = mr + SIN60 * di;
            im[start + 1] = mi - SIN60 * dr;
            re[start + 2] = mr - SIN60 * di;
            im[start + 2] = mi + SIN60 * dr;
        }
        // Stage 2: radix-3 (len = 9, step = 1).
        for offset in 0..3 {
            let (w1r, w1i) = (self.tw9_re[offset], self.tw9_im[offset]);
            let (w2r, w2i) = (self.tw9_re[2 * offset], self.tw9_im[2 * offset]);
            let (x0r, x0i) = (re[offset], im[offset]);
            let (a1r, a1i) = (re[offset + 3], im[offset + 3]);
            let (a2r, a2i) = (re[offset + 6], im[offset + 6]);
            let x1r = a1r * w1r - a1i * w1i;
            let x1i = a1r * w1i + a1i * w1r;
            let x2r = a2r * w2r - a2i * w2i;
            let x2i = a2r * w2i + a2i * w2r;
            let sr = x1r + x2r;
            let si = x1i + x2i;
            let dr = x1r - x2r;
            let di = x1i - x2i;
            let mr = x0r - 0.5 * sr;
            let mi = x0i - 0.5 * si;
            re[offset] = x0r + sr;
            im[offset] = x0i + si;
            re[offset + 3] = mr + SIN60 * di;
            im[offset + 3] = mi - SIN60 * dr;
            re[offset + 6] = mr - SIN60 * di;
            im[offset + 6] = mi + SIN60 * dr;
        }
        for k in 0..9 {
            let a = re[k];
            let b = im[k];
            let c = self.rot9_cos[k];
            let s = self.rot9_sin[k];
            let h_even = a * c - b * s;
            let h_odd = a * s + b * c;
            let idx_even = 2 * k;
            if idx_even < 9 {
                out[8 - idx_even] = h_even;
                out[9 + idx_even] = -h_even;
            } else {
                let u = idx_even - 9;
                out[18 + u] = -h_even;
                out[35 - u] = -h_even;
            }
            let idx_odd = 17 - 2 * k;
            if idx_odd < 9 {
                out[8 - idx_odd] = h_odd;
                out[9 + idx_odd] = -h_odd;
            } else {
                let u = idx_odd - 9;
                out[18 + u] = -h_odd;
                out[35 - u] = -h_odd;
            }
        }
    }

    #[inline]
    fn imdct12_fast(&self, input: &[f32], window_offset: usize, out: &mut [f32; 12]) {
        const SIN60: f32 = 0.866_025_4;
        let mut re = [0.0f32; 3];
        let mut im = [0.0f32; 3];
        for idx in 0..3 {
            let a = -input[3 * (5 - 2 * idx) + window_offset];
            let b = input[3 * (2 * idx) + window_offset];
            let c = self.rot3_cos[idx];
            let s = self.rot3_sin[idx];
            re[idx] = a * c - b * s;
            im[idx] = a * s + b * c;
        }
        let (x0r, x0i) = (re[0], im[0]);
        let (x1r, x1i) = (re[1], im[1]);
        let (x2r, x2i) = (re[2], im[2]);
        let sr = x1r + x2r;
        let si = x1i + x2i;
        let dr = x1r - x2r;
        let di = x1i - x2i;
        let mr = x0r - 0.5 * sr;
        let mi = x0i - 0.5 * si;
        re[0] = x0r + sr;
        im[0] = x0i + si;
        re[1] = mr + SIN60 * di;
        im[1] = mi - SIN60 * dr;
        re[2] = mr - SIN60 * di;
        im[2] = mi + SIN60 * dr;
        for k in 0..3 {
            let a = re[k];
            let b = im[k];
            let c = self.rot3_cos[k];
            let s = self.rot3_sin[k];
            let h_even = a * c - b * s;
            let h_odd = a * s + b * c;
            let idx_even = 2 * k;
            if idx_even < 3 {
                out[2 - idx_even] = h_even;
                out[3 + idx_even] = -h_even;
            } else {
                let u = idx_even - 3;
                out[6 + u] = -h_even;
                out[11 - u] = -h_even;
            }
            let idx_odd = 5 - 2 * k;
            if idx_odd < 3 {
                out[2 - idx_odd] = h_odd;
                out[3 + idx_odd] = -h_odd;
            } else {
                let u = idx_odd - 3;
                out[6 + u] = -h_odd;
                out[11 - u] = -h_odd;
            }
        }
    }

    pub fn imdct(&self, g: &Granule, overlap: &mut [[f32; 18]; 32], out: &mut [[f32; 32]; 18]) {
        let long_end = if g.block_type == 2 {
            if g.switch_point { 2 } else { 0 }
        } else {
            32
        };
        for band in 0..32 {
            let input = &g.sb_hybrid[band * 18..band * 18 + 18];
            let parity = band & 1 == 1;
            let mut result = [0.0f32; 18];
            if band < long_end {
                // In a window-switched frame the first two long subbands always use the
                // normal window, whatever the block type of the granule.
                let window = if g.switch_point && band < 2 {
                    &self.window_long[0]
                } else {
                    &self.window_long[g.block_type as usize & 3]
                };
                let mut raw = [0.0f32; 36];
                self.imdct36_fast(input, &mut raw);
                let mut windowed = [0.0f32; 36];
                for i in 0..36 {
                    let mut value = raw[i] * window[i];
                    if parity && (i & 1) == 1 {
                        value = -value;
                    }
                    windowed[i] = value;
                }
                for i in 0..18 {
                    result[i] = windowed[i] + overlap[band][i];
                    overlap[band][i] = windowed[18 + i];
                }
            } else {
                let mut buffer = overlap[band];
                for i in 0..6 {
                    result[i] = buffer[i];
                }
                for window in 0..3 {
                    let mut raw = [0.0f32; 12];
                    self.imdct12_fast(input, window, &mut raw);
                    let mut transformed = [0.0f32; 12];
                    for i in 0..12 {
                        let mut value = raw[i] * self.window_short[i];
                        if parity && (i & 1) == 1 {
                            value = -value;
                        }
                        transformed[i] = value;
                    }
                    match window {
                        0 => {
                            for i in 0..6 {
                                result[6 + i] = transformed[i] + buffer[6 + i];
                                buffer[12 + i] = transformed[6 + i];
                            }
                        }
                        1 => {
                            for i in 0..6 {
                                result[12 + i] = transformed[i] + buffer[12 + i];
                                buffer[i] = transformed[6 + i];
                            }
                        }
                        _ => {
                            for i in 0..6 {
                                buffer[i] = transformed[i] + buffer[i];
                                buffer[6 + i] = transformed[6 + i];
                                buffer[12 + i] = 0.0;
                            }
                        }
                    }
                }
                overlap[band] = buffer;
            }
            for i in 0..18 {
                out[i][band] = result[i];
            }
        }
    }

    /// Polyphase synthesis for 32 subband samples, appending 32 PCM samples.
    ///
    /// This is the same 512-tap filter bank layout the reference decoder uses: a 32-point
    /// matrixing transform, a circular history buffer and the prototype window read with the
    /// standard phase alternation.
    pub fn synthesize(
        &self,
        state: &mut [f32; 1024],
        offset: &mut usize,
        dither: &mut f32,
        subband: &[f32],
        out: &mut [f32; 32],
    ) {
        self.synthesize_gain(state, offset, dither, subband, out, OUTPUT_GAIN);
    }

    #[inline]
    fn dct4(&self, x: &[f32; 4]) -> [f32; 4] {
        const INV_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let e0 = x[0] + x[3];
        let e1 = x[1] + x[2];
        let o0 = (x[0] - x[3]) * self.dct_inv2cos4[0];
        let o1 = (x[1] - x[2]) * self.dct_inv2cos4[1];
        let y0 = e0 + e1;
        let y2 = (e0 - e1) * INV_SQRT2;
        let z0 = o0 + o1;
        let z1 = (o0 - o1) * INV_SQRT2;
        [y0, z0 + z1, y2, z1]
    }

    #[inline]
    fn dct8(&self, x: &[f32; 8]) -> [f32; 8] {
        let mut e = [0.0f32; 4];
        let mut o = [0.0f32; 4];
        for k in 0..4 {
            e[k] = x[k] + x[7 - k];
            o[k] = (x[k] - x[7 - k]) * self.dct_inv2cos8[k];
        }
        let even = self.dct4(&e);
        let odd = self.dct4(&o);
        [
            even[0],
            odd[0] + odd[1],
            even[1],
            odd[1] + odd[2],
            even[2],
            odd[2] + odd[3],
            even[3],
            odd[3],
        ]
    }

    #[inline]
    fn dct16(&self, x: &[f32; 16]) -> [f32; 16] {
        let mut e = [0.0f32; 8];
        let mut o = [0.0f32; 8];
        for k in 0..8 {
            e[k] = x[k] + x[15 - k];
            o[k] = (x[k] - x[15 - k]) * self.dct_inv2cos16[k];
        }
        let even = self.dct8(&e);
        let odd = self.dct8(&o);
        let mut out = [0.0f32; 16];
        for r in 0..8 {
            out[2 * r] = even[r];
            out[2 * r + 1] = if r < 7 { odd[r] + odd[r + 1] } else { odd[r] };
        }
        out
    }

    #[inline]
    fn dct32(&self, subband: &[f32]) -> [f32; 32] {
        let mut e = [0.0f32; 16];
        let mut o = [0.0f32; 16];
        for k in 0..16 {
            let a = subband[k];
            let b = subband[31 - k];
            e[k] = a + b;
            o[k] = (a - b) * self.dct_inv2cos32[k];
        }
        let even = self.dct16(&e);
        let odd = self.dct16(&o);
        let mut out = [0.0f32; 32];
        for r in 0..16 {
            out[2 * r] = even[r];
            out[2 * r + 1] = if r < 15 { odd[r] + odd[r + 1] } else { odd[r] };
        }
        out
    }

    /// Same filter bank with an explicit output gain. Layer I/II feed subband samples already
    /// in the reference 23-bit fixed-point scale, so they use a different gain from Layer III.
    #[allow(clippy::too_many_arguments)]
    pub fn synthesize_gain(
        &self,
        state: &mut [f32; 1024],
        offset: &mut usize,
        dither: &mut f32,
        subband: &[f32],
        out: &mut [f32; 32],
        gain: f32,
    ) {
        let transformed = self.dct32(&subband[..32]);
        state[*offset..*offset + 32].copy_from_slice(&transformed);
        for i in 0..32 {
            state[*offset + 512 + i] = state[*offset + i];
        }
        let sb = &state[*offset..*offset + 544];
        let w = &self.window;
        let mut result = [0.0f32; 32];

        let mut sum = *dither;
        for k in 0..8 {
            sum += w[k * 64] * sb[16 + k * 64];
        }
        for k in 0..8 {
            sum -= w[32 + k * 64] * sb[48 + k * 64];
        }
        result[0] = sum;
        sum = 0.0;
        let mut wl = 1usize;
        let mut wr = 31usize;
        for j in 1..16 {
            let mut sum2 = 0.0f32;
            for k in 0..8 {
                let value = sb[16 + j + k * 64];
                sum += w[wl + k * 64] * value;
                sum2 -= w[wr + k * 64] * value;
            }
            for k in 0..8 {
                let value = sb[48 - j + k * 64];
                sum -= w[32 + wl + k * 64] * value;
                sum2 -= w[32 + wr + k * 64] * value;
            }
            result[j] = sum;
            sum = sum2;
            result[32 - j] = sum;
            sum = 0.0;
            wl += 1;
            wr -= 1;
        }
        for k in 0..8 {
            sum -= w[32 + wl + k * 64] * sb[32 + k * 64];
        }
        result[16] = sum;
        // The floating point reference resets the accumulator after every rounded sample, so
        // the carry into the next block is always zero.
        *dither = 0.0;
        *offset = (*offset + 512 - 32) & 511;
        for value in &mut result {
            *value *= gain;
        }
        out.copy_from_slice(&result);
    }

    pub fn intensity_lsf(&self, table: usize, channel: usize, sf: usize) -> f32 {
        self.is_lsf[table][channel][sf.min(15)]
    }
}

fn lsf_expand(sf: i32, n1: i32, n2: i32, n3: i32) -> [i32; 4] {
    let split = |value: &mut i32, n: i32| -> i32 {
        if n > 1 {
            let m = *value / n;
            let remainder = *value - n * m;
            *value = m;
            remainder
        } else {
            0
        }
    };
    let mut value = sf;
    let mut slen = [0i32; 4];
    slen[3] = split(&mut value, n3);
    slen[2] = split(&mut value, n2);
    slen[1] = split(&mut value, n1);
    slen[0] = value;
    slen
}

fn compute_exponents(
    g: &Granule,
    exponents: &mut [i16; 576],
    _lsf: bool,
    sample_rate_index: usize,
) {
    let gain = g.global_gain as i32 - 210;
    let shift = g.scalefac_scale as i32 + 1;
    let long_sizes = &BAND_SIZE_LONG[sample_rate_index];
    let mut position = 0usize;
    for band in 0..g.long_end as usize {
        let scalefactor = g.scale_factors[band.min(39)] as i32
            + if g.preflag != 0 {
                PRETAB[band.min(21)] as i32
            } else {
                0
            };
        let value = gain - (scalefactor << shift) + 400;
        let length = long_sizes[band.min(21)] as usize;
        for _ in 0..length {
            if position < 576 {
                exponents[position] = value as i16;
                position += 1;
            }
        }
    }
    if g.short_start < 13 {
        let short_sizes = &BAND_SIZE_SHORT[sample_rate_index];
        let gains = [
            gain - ((g.subblock_gain[0] as i32) << 3),
            gain - ((g.subblock_gain[1] as i32) << 3),
            gain - ((g.subblock_gain[2] as i32) << 3),
        ];
        let mut k = g.long_end as usize;
        for band in g.short_start as usize..13 {
            let length = short_sizes[band] as usize;
            for window in 0..3 {
                let scalefactor = g.scale_factors[k.min(39)] as i32;
                k += 1;
                let value = gains[window] - (scalefactor << shift) + 400;
                for _ in 0..length {
                    if position < 576 {
                        exponents[position] = value as i16;
                        position += 1;
                    }
                }
            }
        }
    }
    while position < 576 {
        exponents[position] = 0;
        position += 1;
    }
}

/// Joint stereo: mid/side and intensity. Both arrays are the 576 lines of one granule.
pub fn stereo(
    dsp: &Dsp,
    left: &mut [f32; 576],
    right: &mut [f32; 576],
    g0: &Granule,
    g1: &Granule,
    mode_ext: u8,
    lsf: bool,
    sample_rate_index: usize,
) {
    const MODE_EXT_I_STEREO: u8 = 1;
    const MODE_EXT_MS_STEREO: u8 = 2;
    let isqrt2 = std::f32::consts::FRAC_1_SQRT_2;

    if mode_ext & MODE_EXT_I_STEREO != 0 {
        let (table_index, sf_max) = if lsf {
            ((g1.scalefac_compress & 1) as usize, 16usize)
        } else {
            (usize::MAX, 7usize)
        };
        let is_value = |channel: usize, sf: usize| -> f32 {
            if lsf {
                dsp.intensity_lsf(table_index, channel, sf)
            } else {
                IS_TABLE[channel][sf.min(15)]
            }
        };

        let mut found_short = [false; 3];
        let mut tab0 = 576isize;
        let mut tab1 = 576isize;
        let mut k = (13 - g1.short_start as isize) * 3 + g1.long_end as isize - 3;
        for band in (g1.short_start as usize..=12).rev() {
            if band != 11 {
                k -= 3;
            }
            let length = BAND_SIZE_SHORT[sample_rate_index][band] as usize;
            for window in (0..3).rev() {
                // The three short windows are laid out one after the other; each window is
                // stepped back by one band length.
                tab0 -= length as isize;
                tab1 -= length as isize;
                let start0 = tab0 as usize;
                let start1 = tab1 as usize;
                if !found_short[window] {
                    if right[start1..start1 + length].iter().any(|&v| v != 0.0) {
                        found_short[window] = true;
                    } else {
                        let sf = g1.scale_factors[(k + window as isize).max(0) as usize] as usize;
                        if sf >= sf_max {
                            found_short[window] = true;
                        } else {
                            let v1 = is_value(0, sf);
                            let v2 = is_value(1, sf);
                            for j in 0..length {
                                let value = left[start0 + j];
                                left[start0 + j] = value * v1;
                                right[start1 + j] = value * v2;
                            }
                        }
                    }
                }
                if found_short[window] && mode_ext & MODE_EXT_MS_STEREO != 0 {
                    for j in 0..length {
                        let a = left[start0 + j];
                        let b = right[start1 + j];
                        left[start0 + j] = (a + b) * isqrt2;
                        right[start1 + j] = (a - b) * isqrt2;
                    }
                }
            }
        }

        let mut found = found_short[0] || found_short[1] || found_short[2];
        let mut tab0 = 576isize;
        let mut tab1 = 576isize;
        for band in (0..g1.long_end as usize).rev() {
            let length = BAND_SIZE_LONG[sample_rate_index][band] as usize;
            tab0 -= length as isize;
            tab1 -= length as isize;
            let start0 = tab0 as usize;
            let start1 = tab1 as usize;
            if !found {
                if right[start1..start1 + length].iter().any(|&v| v != 0.0) {
                    found = true;
                } else {
                    let sf_index = if band == 21 { 20 } else { band };
                    let sf = g1.scale_factors[sf_index] as usize;
                    if sf >= sf_max {
                        found = true;
                    } else {
                        let v1 = is_value(0, sf);
                        let v2 = is_value(1, sf);
                        for j in 0..length {
                            let value = left[start0 + j];
                            left[start0 + j] = value * v1;
                            right[start1 + j] = value * v2;
                        }
                    }
                }
            }
            if found && mode_ext & MODE_EXT_MS_STEREO != 0 {
                for j in 0..length {
                    let a = left[start0 + j];
                    let b = right[start1 + j];
                    left[start0 + j] = (a + b) * isqrt2;
                    right[start1 + j] = (a - b) * isqrt2;
                }
            }
        }
        let _ = g0;
    } else if mode_ext & MODE_EXT_MS_STEREO != 0 {
        for i in 0..576 {
            let a = left[i];
            let b = right[i];
            left[i] = a + b;
            right[i] = a - b;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zero_crossing_rate(samples: &[f32]) -> f64 {
        let mut crossings = 0;
        for window in samples.windows(2) {
            if (window[0] < 0.0) != (window[1] < 0.0) {
                crossings += 1;
            }
        }
        crossings as f64 * 44100.0 / (2.0 * samples.len() as f64)
    }

    /// Regression: count1 VLC symbols are the four-bit coefficient patterns (the table index),
    /// not the code words stored in `QUAD_CODES`.
    #[test]
    fn count1_symbols_are_patterns() {
        let dsp = dsp();
        for (table, (&codes, &lengths)) in QUAD_CODES.iter().zip(QUAD_BITS.iter()).enumerate() {
            for pattern in 0..16usize {
                let length = lengths[pattern] as usize;
                let code = codes[pattern];
                let mut bytes = [0u8; 2];
                for bit in 0..length {
                    if (code >> (length - 1 - bit)) & 1 != 0 {
                        bytes[bit / 8] |= 1 << (7 - bit % 8);
                    }
                }
                let mut bits = Bits::new(&bytes, 0);
                assert_eq!(
                    dsp.quad[table].decode(&mut bits),
                    Some(pattern as u16),
                    "table {table} code {code:#06b} must decode to pattern {pattern:#06b}"
                );
                assert_eq!(bits.pos, length, "table {table} code length");
            }
        }
    }

    /// Regression: intensity stereo must walk all three short windows of every band. A common
    /// mistake steps the band pointer once per band instead of once per window, leaving two
    /// thirds of the short-block spectrum unscaled.
    #[test]
    fn intensity_stereo_covers_all_short_windows() {
        let dsp = dsp();
        let granule = Granule {
            block_type: 2,
            short_start: 0,
            long_end: 0,
            ..Granule::default()
        };
        let mut left = [0.0f32; 576];
        let mut right = [0.0f32; 576];
        for (index, value) in left.iter_mut().enumerate() {
            *value = (index + 1) as f32;
        }
        stereo(
            dsp, &mut left, &mut right, &granule, &granule, 1, // intensity stereo only
            false, 0,
        );
        // `IS_TABLE[0][0] == 0` and `IS_TABLE[1][0] == 1`, so the left channel is muted and
        // the right channel must receive every original left sample.
        for index in 0..576 {
            assert_eq!(left[index], 0.0, "left line {index}");
            assert_eq!(
                right[index],
                (index + 1) as f32,
                "short window line {index} was not intensity scaled"
            );
        }
    }

    /// Regression: a window-switched granule uses the normal window for its first two long
    /// subbands and the block-type window for the rest, even for start (1) and stop (3) blocks.
    #[test]
    fn switched_long_blocks_use_normal_window_for_first_bands() {
        let dsp = dsp();
        for block_type in [1u8, 3u8] {
            let mut g = Granule {
                block_type,
                switch_point: true,
                ..Granule::default()
            };
            g.sb_hybrid[0] = 1.0;
            g.sb_hybrid[2 * 18] = 1.0;
            let mut overlap = [[0.0f32; 18]; 32];
            let mut out = [[0.0f32; 32]; 18];
            dsp.imdct(&g, &mut overlap, &mut out);

            for i in 0..18 {
                let cos_coeff = (PI / 72.0 * (2.0 * (18 + i) as f64 + 19.0)).cos() as f32;
                let expected = cos_coeff * dsp.window_long[0][18 + i];
                assert!(
                    (overlap[0][i] - expected).abs() < 1e-6,
                    "block type {block_type}: band 0 must use the normal window"
                );
                let expected = cos_coeff * dsp.window_long[block_type as usize][18 + i];
                assert!(
                    (overlap[2][i] - expected).abs() < 1e-6,
                    "block type {block_type}: band 2 must use the block-type window"
                );
            }
        }
    }

    #[test]
    fn fast_imdct_and_dct32_match_direct_formulas() {
        let d = dsp();
        let in18: [f32; 18] = std::array::from_fn(|k| ((k as f32 + 1.0) * 0.31).sin() * 2.5);
        let mut out36 = [0.0f32; 36];
        d.imdct36_fast(&in18, &mut out36);
        for (i, &got) in out36.iter().enumerate() {
            let mut expected = 0.0f64;
            for (k, &x) in in18.iter().enumerate() {
                expected += f64::from(x)
                    * (PI / 72.0 * (2.0 * i as f64 + 19.0) * (2.0 * k as f64 + 1.0)).cos();
            }
            let diff = (got - expected as f32).abs();
            assert!(
                diff < 1e-4,
                "imdct36 i={i}: got={got}, exp={expected}, diff={diff}"
            );
        }

        let in12: [f32; 18] = std::array::from_fn(|k| ((k as f32 + 1.0) * 0.43).cos() * 2.5);
        for w in 0..3 {
            let mut out12 = [0.0f32; 12];
            d.imdct12_fast(&in12, w, &mut out12);
            for (i, &got) in out12.iter().enumerate() {
                let mut expected = 0.0f64;
                for k in 0..6 {
                    expected += f64::from(in12[3 * k + w])
                        * (PI / 24.0 * (2.0 * i as f64 + 7.0) * (2.0 * k as f64 + 1.0)).cos();
                }
                let diff = (got - expected as f32).abs();
                assert!(
                    diff < 1e-4,
                    "imdct12 w={w} i={i}: got={got}, exp={expected}, diff={diff}"
                );
            }
        }

        let in32: [f32; 32] = std::array::from_fn(|k| ((k as f32 + 1.0) * 0.19).sin() * 3.0);
        let out32 = d.dct32(&in32);
        for (i, &got) in out32.iter().enumerate() {
            let mut expected = 0.0f64;
            for (k, &x) in in32.iter().enumerate() {
                expected += f64::from(x) * (i as f64 * (2.0 * k as f64 + 1.0) * PI / 64.0).cos();
            }
            let diff = (got - expected as f32).abs();
            assert!(
                diff < 1e-4,
                "dct32 i={i}: got={got}, exp={expected}, diff={diff}"
            );
        }
    }

    #[test]
    fn synthesis_subband_frequency() {
        let dsp = dsp();
        for band in 0..5usize {
            let mut state = [0.0f32; 1024];
            let mut output = Vec::new();
            let mut n = 0usize;
            let mut offset = 0usize;
            let mut dither = 0.0f32;
            for _ in 0..200 {
                let mut subband = [0.0f32; 32];
                for sample in &mut subband {
                    let phase = std::f64::consts::TAU * (band as f64 + 0.5) / 2.0 * n as f64;
                    *sample = phase.cos() as f32;
                    n += 1;
                }
                let mut out = [0.0f32; 32];
                dsp.synthesize(&mut state, &mut offset, &mut dither, &subband, &mut out);
                output.extend_from_slice(&out);
            }
            let rate = zero_crossing_rate(&output[2048..]);
            eprintln!(
                "band {band}: {rate:.1} Hz (expected {:.1})",
                (band as f64 + 0.5) * 44100.0 / 64.0
            );
        }
    }
}
