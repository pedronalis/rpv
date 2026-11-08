//! Canonical Huffman decoding, matching the code assignment used by the
//! reference decoder: entries keep their on-disk order and each one takes the
//! next free 32-bit prefix of its length.

use crate::bits::BitReader;
use rpv_core::{Error, Result};

#[derive(Clone, Default)]
pub struct Huffman {
    /// Codes of each length, ascending, with their symbols.
    levels: Vec<Vec<(u32, u8)>>,
}

impl Huffman {
    /// Build from `(length, symbol)` pairs in stream order. A zero length
    /// skips the entry, as in the reference table builder.
    pub fn from_lengths(lengths: &[(u8, u8)]) -> Result<Self> {
        let mut code: u64 = 0;
        let mut levels: Vec<Vec<(u32, u8)>> = vec![Vec::new(); 33];
        for &(len, symbol) in lengths {
            if len == 0 {
                continue;
            }
            if len > 32 || code & ((1u64 << (32 - len)) - 1) != 0 {
                return Err(Error::Invalid("theora: invalid huffman table".into()));
            }
            levels[len as usize].push(((code >> (32 - len)) as u32, symbol));
            code += 1u64 << (32 - len);
        }
        Ok(Self { levels })
    }

    /// Build from a table of `lengths[i]` with symbol `i + offset`.
    pub fn from_lens(lens: &[u8], offset: i32) -> Result<Self> {
        let pairs: Vec<(u8, u8)> = lens
            .iter()
            .enumerate()
            .map(|(i, &len)| (len, (i as i32 + offset) as u8))
            .collect();
        Self::from_lengths(&pairs)
    }

    /// Same as `from_lens` but with an explicit symbol table.
    pub fn from_lens_symbols(lens: &[u8], symbols: &[u8]) -> Result<Self> {
        let pairs: Vec<(u8, u8)> = lens.iter().copied().zip(symbols.iter().copied()).collect();
        Self::from_lengths(&pairs)
    }

    pub fn decode(&self, br: &mut BitReader) -> Result<i32> {
        let mut code = 0u32;
        for len in 1..self.levels.len() {
            code = (code << 1) | br.read(1)?;
            if let Some(symbol) = self.levels[len]
                .iter()
                .find(|&&(c, _)| c == code)
                .map(|&(_, symbol)| symbol)
            {
                return Ok(symbol as i32);
            }
        }
        Err(Error::Invalid("theora: unknown huffman code".into()))
    }
}
