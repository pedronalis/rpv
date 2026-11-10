//! CAVLC parsing for the H.264 macroblock layer of I slices (spec clauses 7.3.5, 9.1, 9.2).
//!
//! Tables are the normative VLCs of Tables 9-4(a), 9-5, 9-7, 9-8, 9-9(a) and 9-10;
//! the generated `cavlc_tables.rs` keeps the exact bit strings.

use crate::cavlc_tables as tables;
use rpv_core::Error;
use rpv_core::Result;
use rpv_core::bits::BitReader;
use std::sync::OnceLock;

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 CAVLC: {s}"))
}

/// A complete VLC lookup table addressed by a fixed-width peek.
struct Vlc {
    width: u32,
    table: Vec<u32>,
}

impl Vlc {
    fn build_pairs(entries: &[(u8, u8, &str)]) -> Self {
        let pairs: Vec<(u32, &str)> = entries
            .iter()
            .map(|&(to, tc, code)| (u32::from(to) << 8 | u32::from(tc), code))
            .collect();
        Self::build_values(&pairs)
    }

    /// `entries` maps a code bit string to a value; no code is a prefix of
    /// another (the generator validates this when emitting the tables).
    fn build_values(entries: &[(u32, &str)]) -> Self {
        let width = entries.iter().map(|&(_, c)| c.len()).max().unwrap_or(0) as u32;
        let mut table = vec![0u32; 1usize << width];
        for &(value, code) in entries {
            let len = code.len() as u32;
            let bits = u32::from_str_radix(code, 2).unwrap_or(0) << (width - len);
            let span = 1usize << (width - len);
            for slot in &mut table[bits as usize..bits as usize + span] {
                *slot = (len << 16) | value;
            }
        }
        Self { width, table }
    }

    fn decode(&self, r: &mut Reader) -> Result<u32> {
        let (peeked, avail) = r.peek(self.width);
        let entry = self.table[peeked as usize];
        let (len, value) = (entry >> 16, entry & 0xffff);
        if len == 0 {
            return Err(invalid("invalid VLC code"));
        }
        if len as usize > avail {
            return Err(invalid("VLC code past slice end"));
        }
        r.u(len)?;
        Ok(value)
    }
}

struct Tables {
    coeff_token: [Vlc; 6],
    total_zeros: [Vlc; 15],
    chroma_zeros: [Vlc; 3],
    chroma422_zeros: [Vlc; 7],
    run_before: [Vlc; 7],
}

impl Tables {
    fn new() -> Self {
        let coeff_token = [
            Vlc::build_pairs(&tables::COEFF_TOKEN_N0),
            Vlc::build_pairs(&tables::COEFF_TOKEN_N2),
            Vlc::build_pairs(&tables::COEFF_TOKEN_N4),
            Vlc::build_pairs(&tables::COEFF_TOKEN_N8),
            Vlc::build_pairs(&tables::COEFF_TOKEN_CHROMA_DC),
            Vlc::build_pairs(&tables::COEFF_TOKEN_CHROMA422_DC),
        ];
        let compact = |list: &[(u8, &str)]| {
            let entries: Vec<(u32, &str)> = list
                .iter()
                .filter(|&&(_, code)| !code.is_empty())
                .map(|&(value, code)| (u32::from(value), code))
                .collect();
            Vlc::build_values(&entries)
        };
        let total_zeros = tables::TOTAL_ZEROS.map(|list| compact(&list));
        let chroma_zeros = tables::CHROMA_DC_TOTAL_ZEROS.map(|list| compact(&list));
        let chroma422_zeros = tables::CHROMA422_DC_TOTAL_ZEROS.map(|list| compact(&list));
        let run_before = tables::RUN_BEFORE.map(|list| compact(&list));
        Self {
            coeff_token,
            total_zeros,
            chroma_zeros,
            chroma422_zeros,
            run_before,
        }
    }
}

static TABLES: OnceLock<Tables> = OnceLock::new();

fn tables() -> &'static Tables {
    TABLES.get_or_init(Tables::new)
}

/// Bit reader over one slice RBSP with `more_rbsp_data` support (clause 7.4.1.2.4).
pub struct Reader<'a> {
    bits: BitReader<'a>,
    rbsp: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Builds a reader over the unescaped NAL payload starting after the
    /// slice header, which ended at bit `header_bits`. `rbsp` and the bit
    /// reader share the same base so `peek`/`more` stay aligned.
    pub fn new(rbsp: &'a [u8], header_bits: usize) -> Result<Self> {
        let (skip, whole) = (header_bits % 8, header_bits / 8);
        if whole > rbsp.len() {
            return Err(invalid("slice header beyond NAL end"));
        }
        let data = &rbsp[whole..];
        let mut bits = BitReader::new(data);
        if skip > 0 {
            bits.u(skip as u32)?;
        }
        Ok(Self { bits, rbsp: data })
    }

    /// Reads one bit.
    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.bits.u(1)? == 1)
    }

    /// Reads `n` bits.
    pub fn u(&mut self, n: u32) -> Result<u32> {
        self.bits.u(n)
    }

    /// Reads ue(v), rejecting values above `max`.
    pub fn ue(&mut self, max: u32) -> Result<u32> {
        let v = self.bits.ue()?;
        if v > max {
            return Err(invalid("ue(v) out of range"));
        }
        Ok(v)
    }

    /// Reads se(v), rejecting values outside `min..=max`.
    pub fn se(&mut self, min: i32, max: i32) -> Result<i32> {
        let v = self.bits.se()?;
        if v < min || v > max {
            return Err(invalid("se(v) out of range"));
        }
        Ok(v)
    }

    /// Value of the next `n` bits with zero padding past the end, and how
    /// many of them are really present.
    fn peek(&self, n: u32) -> (u32, usize) {
        let pos = self.bits.position();
        let data = self.rbsp;
        let byte = pos >> 3;
        let off = pos & 7;
        let mut window = 0u64;
        for i in 0..5 {
            let b = data.get(byte + i).copied().unwrap_or(0);
            window = window << 8 | b as u64;
        }
        let shift = 40u64 - u64::from(n) - off as u64;
        let value = if shift < 64 {
            (window >> shift) & ((1u64 << n) - 1)
        } else {
            0
        } as u32;
        let avail = self.bits.bits_left().min(n as usize);
        (value, avail)
    }

    /// `more_rbsp_data()` for slice data.
    pub fn more(&self) -> bool {
        let mut rest = BitReader::new(&self.rbsp[self.bits.position() / 8..]);
        let _ = rest.u((self.bits.position() % 8) as u32);
        if !rest.flag().unwrap_or(false) {
            return true;
        }
        while rest.bits_left() > 0 {
            if rest.u(rest.bits_left().min(32) as u32).unwrap_or(1) != 0 {
                return true;
            }
        }
        false
    }

    /// Byte alignment before I_PCM samples, with the alignment bits required
    /// to be zero (clause 7.3.5.3).
    pub fn byte_align_pcm(&mut self) -> Result<()> {
        while !self.bits.position().is_multiple_of(8) {
            if self.flag()? {
                return Err(invalid("nonzero pcm alignment bit"));
            }
        }
        Ok(())
    }
}

/// Decoded transform coefficient levels of one block, in scan order, plus
/// `TotalCoeff` for the neighbourhood context of later blocks.
#[derive(Clone, Copy)]
pub struct Levels {
    pub coeff: [i32; 16],
    pub total: u8,
}

impl Levels {
    pub(crate) fn zero() -> Self {
        Self {
            coeff: [0; 16],
            total: 0,
        }
    }
}

/// Decoded levels of one 8x8 transform block, in scan order: one
/// CABAC 64-position block or four CAVLC segments interleaved at 4*k+s. `total` is the significant coefficient count.
#[derive(Clone, Copy)]
pub struct Levels64 {
    pub coeff: [i32; 64],
    pub total: u8,
    /// TotalCoeff of each CAVLC 16-coefficient segment (the whole
    /// block count for CABAC, which codes the block in one piece).
    pub seg_totals: [u8; 4],
}

/// Residual block parsing for CAVLC (clause 9.2), generic over `maxNumCoeff`
/// (`16` luma, `15` chroma/luma AC, `4` chroma DC of 4:2:0).
///
/// `left`/`above` mirror the per-block context: the `TotalCoeff` of the
/// blocks to the left and above, or `None` when the neighbouring macroblock is
/// not available for this derivation (clause 6.4.8). `chroma_dc` selects the
/// fixed nC = -1 table.
pub fn residual_block(
    r: &mut Reader,
    max_coeff: usize,
    left: Option<u8>,
    above: Option<u8>,
    chroma_dc: bool,
) -> Result<Levels> {
    let t = tables();
    let class = if chroma_dc {
        if max_coeff == 8 { 5 } else { 4 }
    } else {
        let nc = match (left, above) {
            (Some(a), Some(b)) => ((a + b + 1) >> 1) as i32,
            (Some(a), None) | (None, Some(a)) => a as i32,
            (None, None) => 0,
        };
        match nc {
            0..=1 => 0,
            2..=3 => 1,
            4..=7 => 2,
            _ => 3,
        }
    };
    let entry = t.coeff_token[class].decode(r)?;
    let (to, tc) = ((entry >> 8) as u8, (entry & 0xff) as u8);
    let mut out = Levels::zero();
    if tc == 0 {
        return Ok(out);
    }
    if tc as usize > max_coeff || (max_coeff == 15 && tc == 16) {
        return Err(invalid("TotalCoeff exceeds block capacity"));
    }
    // Trailing ones.
    let mut levels = [0i32; 16];
    let mut suffix_length = if tc > 10 && to < 3 { 1u32 } else { 0 };
    let mut idx = 0usize;
    for _ in 0..to {
        levels[idx] = if r.flag()? { -1 } else { 1 };
        idx += 1;
    }
    // Remaining levels (9.2.2).
    for _ in to..tc {
        let prefix = leading_zeros(r)?;
        let suffix_size = if prefix == 14 && suffix_length == 0 {
            4
        } else if prefix >= 15 {
            prefix - 3
        } else {
            suffix_length
        };
        let suffix = if suffix_size > 0 {
            r.u(suffix_size)? as u64
        } else {
            0
        };
        let mut code = (prefix.min(15) << suffix_length) as u64 + suffix;
        if prefix >= 15 && suffix_length == 0 {
            code += 15;
        }
        if prefix >= 16 {
            code += (1u64 << (prefix - 3)) - 4096;
        }
        if idx == to as usize && to < 3 {
            code += 2;
        }
        let level = if code.is_multiple_of(2) {
            ((code + 2) >> 1) as i64 as i32
        } else {
            -(((code + 1) >> 1) as i64) as i32
        };
        if !(-131072..=131071).contains(&level) {
            return Err(invalid("coefficient level out of spec range"));
        }
        levels[idx] = level;
        idx += 1;
        if suffix_length == 0 {
            suffix_length = 1;
        }
        if level.unsigned_abs() > (3 << (suffix_length - 1)) && suffix_length < 6 {
            suffix_length += 1;
        }
    }
    // Runs (9.2.3).
    let mut zeros_left = if tc as usize == max_coeff {
        0
    } else if chroma_dc && max_coeff == 8 {
        t.chroma422_zeros[tc as usize - 1].decode(r)? as usize
    } else if chroma_dc {
        t.chroma_zeros[tc as usize - 1].decode(r)? as usize
    } else {
        t.total_zeros[tc as usize - 1].decode(r)? as usize
    };
    let mut runs = [0usize; 16];
    for slot in runs.iter_mut().take(tc as usize - 1) {
        if zeros_left > 0 {
            let column = (zeros_left.min(7) - 1).min(6);
            let run = t.run_before[column].decode(r)? as usize;
            if run > zeros_left {
                return Err(invalid("run_before exceeds zeros_left"));
            }
            *slot = run;
            zeros_left -= run;
        }
    }
    runs[tc as usize - 1] = zeros_left;
    // Combine (9.2.4).
    let mut coeff_num = -1i32;
    for i in (0..tc as usize).rev() {
        coeff_num += runs[i] as i32 + 1;
        out.coeff[coeff_num as usize] = levels[i];
    }
    out.total = tc;
    Ok(out)
}

fn leading_zeros(r: &mut Reader) -> Result<u32> {
    let mut zeros = 0u32;
    while !r.flag()? {
        zeros += 1;
        if zeros > 31 {
            return Err(invalid("level_prefix too long"));
        }
    }
    Ok(zeros)
}

/// `coded_block_pattern` for I macroblocks with 4:2:0 chroma, Table 9-4(a)
/// `Intra_4x4` column; `(luma, chroma)` follow equation 7-36.
const CBP_INTRA: [u8; 48] = [
    47, 31, 15, 0, 23, 27, 29, 30, 7, 11, 13, 14, 39, 43, 45, 46, 16, 3, 5, 10, 12, 19, 21, 26, 28,
    35, 37, 42, 44, 1, 2, 4, 8, 17, 18, 20, 24, 6, 9, 22, 25, 32, 33, 34, 36, 40, 38, 41,
];

/// `coded_block_pattern` for inter macroblocks with 4:2:0 chroma,
/// Table 7-10 inter column: bit 4 is CodedBlockPatternChroma, bits 0 to 3
/// CodedBlockPatternLuma.
const CBP_INTER: [u8; 48] = [
    0, 16, 1, 2, 4, 8, 32, 3, 5, 10, 12, 15, 47, 7, 11, 13, 14, 6, 9, 31, 35, 37, 42, 44, 33, 34,
    36, 40, 39, 43, 45, 46, 17, 18, 20, 24, 19, 21, 26, 28, 23, 27, 29, 30, 22, 25, 38, 41,
];

/// Parses the `coded_block_pattern` of an inter macroblock; returns
/// `(CodedBlockPatternLuma, CodedBlockPatternChroma)`.
pub fn coded_block_pattern_inter(r: &mut Reader) -> Result<(u8, u8)> {
    let code = r.ue(47)? as usize;
    let cbp = CBP_INTER[code] as usize;
    Ok(((cbp & 15) as u8, (cbp >> 4) as u8))
}

/// `coded_block_pattern` with ChromaArrayType 0 or 3, Table 9-4(b):
/// the intra and inter columns, CodedBlockPatternLuma only.
const CBP_LUMA_ONLY_INTRA: [u8; 16] = [15, 0, 7, 11, 13, 14, 3, 5, 10, 12, 1, 2, 4, 8, 6, 9];
const CBP_LUMA_ONLY_INTER: [u8; 16] = [0, 1, 2, 4, 8, 3, 5, 10, 12, 15, 7, 11, 13, 14, 6, 9];

/// Parses `coded_block_pattern` of a 4:4:4 macroblock; the chroma
/// pattern is always 0 (clause 7.4.5).
pub fn coded_block_pattern_luma_only(r: &mut Reader, intra: bool) -> Result<(u8, u8)> {
    let code = r.ue(15)? as usize;
    let table = if intra {
        &CBP_LUMA_ONLY_INTRA
    } else {
        &CBP_LUMA_ONLY_INTER
    };
    Ok((table[code], 0))
}

/// Parses `coded_block_pattern`; returns `(CodedBlockPatternLuma, CodedBlockPatternChroma)`.
pub fn coded_block_pattern(r: &mut Reader) -> Result<(u8, u8)> {
    let code = r.ue(47)? as usize;
    let cbp = CBP_INTRA[code] as usize;
    Ok(((cbp & 15) as u8, (cbp >> 4) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs a bit string plus one rbsp stop bit into bytes.
    fn pack(bits: &str) -> Vec<u8> {
        let mut acc = 0u128;
        let mut count = 0usize;
        for b in bits.bytes().chain(b"1".iter().copied()) {
            acc = acc << 1 | u32::from(b == b'1') as u128;
            count += 1;
        }
        let total = count.div_ceil(8) * 8;
        acc <<= total - count;
        (0..total)
            .step_by(8)
            .map(|i| (acc >> (total - 8 - i)) as u8)
            .collect()
    }

    /// `Reader` over the packed bits, starting at bit 0.
    fn reader<'a>(data: &'a [u8]) -> Reader<'a> {
        Reader::new(data, 0).unwrap()
    }

    #[test]
    fn every_coeff_token_code_round_trips() {
        for (class, source) in [
            &tables::COEFF_TOKEN_N0[..],
            &tables::COEFF_TOKEN_N2[..],
            &tables::COEFF_TOKEN_N4[..],
            &tables::COEFF_TOKEN_N8[..],
            &tables::COEFF_TOKEN_CHROMA_DC[..],
        ]
        .into_iter()
        .enumerate()
        {
            let t = tables();
            for &(to, tc, code) in source {
                let data = pack(code);
                let mut r = reader(&data);
                let entry = t.coeff_token[class].decode(&mut r).unwrap();
                assert_eq!((entry >> 8) as u8, to, "class {class} code {code}");
                assert_eq!((entry & 0xff) as u8, tc, "class {class} code {code}");
            }
        }
    }

    #[test]
    fn residual_block_decodes_a_hand_built_pattern() {
        // (TO=3, TC=3) for nC<2 is "0001 1" (Table 9-5); signs 1,0,1;
        // total_zeros (tzVlcIndex 3, tz=1) is "111" (Table 9-7); run_before
        // with zerosLeft 1 twice ("1"), stop bit.
        let bits = "00011" // coeff_token: TO=3 TC=3
            .to_string()
            + "101" // trailing one signs: -1, +1, -1
            + "111" // total_zeros = 1
            + "11" // two run_before codes, both 0
            + "1"; // rbsp stop bit
        let data = pack(&bits);
        let mut r = reader(&data);
        let out = residual_block(&mut r, 16, Some(0), Some(0), false).unwrap();
        assert_eq!(out.total, 3);
        // 9.2.4 walk from the last parsed level (lowest frequency):
        // coeffNum = -1 + runVal[2] + 1 = 1 for levelVal[2], then 2, then 3.
        assert_eq!(out.coeff[0], 0);
        assert_eq!(out.coeff[1], -1);
        assert_eq!(out.coeff[2], 1);
        assert_eq!(out.coeff[3], -1);
        assert!(out.coeff[4..].iter().all(|&c| c == 0));
    }

    #[test]
    fn total_coeff_zero_block_consumes_one_bit() {
        let data = pack("11"); // "1" = TO=0 TC=0, then stop bit
        let mut r = reader(&data);
        let out = residual_block(&mut r, 16, Some(0), Some(0), false).unwrap();
        assert_eq!(out.total, 0);
        assert!(out.coeff.iter().all(|&c| c == 0));
    }
}
