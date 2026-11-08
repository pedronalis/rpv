//! Table-driven variable-length decoding.

use std::sync::LazyLock;

use crate::bits::Bits;
use crate::tables;

pub(crate) struct Vlc {
    entries: Vec<(i16, i8)>,
    bits: u32,
}

impl Vlc {
    pub fn new(codes: &[(u16, u8)], max_bits: u32) -> Self {
        let size = 1usize << max_bits;
        let mut entries = vec![(0i16, 0i8); size];
        for (symbol, &(code, len)) in codes.iter().enumerate() {
            if len == 0 || len as u32 > max_bits {
                continue;
            }
            let shift = max_bits - len as u32;
            let base = (code as usize) << shift;
            for slot in &mut entries[base..base + (1usize << shift)] {
                *slot = (symbol as i16, len as i8);
            }
        }
        Self {
            entries,
            bits: max_bits,
        }
    }

    pub fn decode(&self, bits: &mut Bits<'_>) -> Option<i16> {
        let index = bits.peek(self.bits) as usize;
        let (symbol, len) = self.entries[index];
        if len == 0 {
            return None;
        }
        bits.skip(len as u32);
        Some(symbol)
    }
}

impl Vlc {
    /// Canonical code assignment from codeword lengths, in the order the
    /// reference decoder's from-lengths initializer uses.
    pub fn from_lengths(lengths: &[u8], max_bits: u32) -> Self {
        let mut order: Vec<usize> = (0..lengths.len()).collect();
        order.sort_by_key(|&symbol| (lengths[symbol], symbol));
        let mut codes = vec![(0u16, 0u8); lengths.len()];
        let mut code = 0u32;
        let mut previous = 0u8;
        for symbol in order {
            let length = lengths[symbol];
            if length == 0 {
                continue;
            }
            code <<= u32::from(length - previous);
            codes[symbol] = (code as u16, length);
            code += 1;
            previous = length;
        }
        Self::new(&codes, max_bits)
    }
}

pub(crate) static INTRA_MCBPC: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::INTRA_MCBPC, 9));
pub(crate) static INTER_MCBPC: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::INTER_MCBPC, 9));
pub(crate) static CBPY: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::CBPY, 6));
pub(crate) static MB_TYPE_B: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::MB_TYPE_B[..4], 5));
pub(crate) static MV: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::MV, 12));
pub(crate) static DC_LUM: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::DC_LUM, 11));
pub(crate) static DC_CHROM: LazyLock<Vlc> = LazyLock::new(|| Vlc::new(&tables::DC_CHROM, 12));
pub(crate) static SPRITE_TRAJECTORY: LazyLock<Vlc> =
    LazyLock::new(|| Vlc::from_lengths(&tables::SPRITE_TRAJECTORY_LENS, 12));

fn rl_codes(table: &[(u16, u8, u8, i8)]) -> Vec<(u16, u8)> {
    let mut codes: Vec<(u16, u8)> = table.iter().map(|&(code, len, _, _)| (code, len)).collect();
    codes.push((0x3, 7));
    codes
}

pub(crate) static INTRA_RL_VLC: LazyLock<Vlc> =
    LazyLock::new(|| Vlc::new(&rl_codes(&tables::INTRA_RL), 12));
pub(crate) static INTER_RL_VLC: LazyLock<Vlc> =
    LazyLock::new(|| Vlc::new(&rl_codes(&tables::INTER_RL), 12));

#[inline]
pub(crate) fn round_chroma(x: i32) -> i32 {
    i32::from(tables::CHROMA_ROUND[(x & 0xf) as usize]) + (x >> 3)
}

pub(crate) struct RlLimits {
    pub max_level: [[i8; 64]; 2],
    pub max_run: [[i8; 64]; 2],
}

fn rl_limits(table: &[(u16, u8, u8, i8)], last_count: usize) -> RlLimits {
    let mut max_level = [[0i8; 64]; 2];
    let mut max_run = [[0i8; 64]; 2];
    for (index, &(_, _, run, level)) in table.iter().enumerate() {
        let last = usize::from(index >= last_count);
        let run = run as usize;
        let level = level as usize;
        if level < 64 && max_level[last][run] < level as i8 {
            max_level[last][run] = level as i8;
        }
        if run < 64 && max_run[last][level] < run as i8 {
            max_run[last][level] = run as i8;
        }
    }
    RlLimits { max_level, max_run }
}

pub(crate) static INTRA_LIMITS: LazyLock<RlLimits> =
    LazyLock::new(|| rl_limits(&tables::INTRA_RL, 67));
pub(crate) static INTER_LIMITS: LazyLock<RlLimits> =
    LazyLock::new(|| rl_limits(&tables::INTER_RL, 58));
