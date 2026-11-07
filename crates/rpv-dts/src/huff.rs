//! Canonical Huffman decoding for the DTS core codebooks.

use crate::bits::Bits;
use rpv_core::{Error, Result};

/// One codebook, built from the (symbol, length) pairs of the stream syntax.
pub struct Huffman {
    /// For each code length: ascending (code prefix, symbol) pairs.
    tables: Vec<Vec<(u32, i16)>>,
    max_len: u32,
}

impl Huffman {
    pub fn new(pairs: &[(i16, u8)]) -> Self {
        let max_len = pairs.iter().map(|&(_, len)| len as u32).max().unwrap_or(0);
        let mut tables: Vec<Vec<(u32, i16)>> = vec![Vec::new(); max_len as usize + 1];
        let mut code = 0u32;
        for &(symbol, len) in pairs {
            let len = len as u32;
            debug_assert!(len > 0 && len <= 32);
            let prefix = code >> (32 - len);
            tables[len as usize].push((prefix, symbol));
            code = code.wrapping_add(1u32 << (32 - len));
        }
        for table in &mut tables {
            table.sort_unstable();
        }
        Self { tables, max_len }
    }

    /// Decode one symbol adding `offset` to it.
    pub fn decode(&self, bits: &mut Bits, offset: i32) -> Result<i32> {
        let mut prefix = 0u32;
        for len in 1..=self.max_len {
            prefix = (prefix << 1) | bits.read(1)?;
            let table = &self.tables[len as usize];
            if table.is_empty() {
                continue;
            }
            if let Ok(index) = table.binary_search_by_key(&prefix, |&(code, _)| code) {
                return Ok(table[index].1 as i32 + offset);
            }
        }
        Err(Error::Invalid("dts: invalid Huffman code".into()))
    }
}
