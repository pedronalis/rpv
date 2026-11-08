//! Table-driven VLC decoding.
//!
//! Every table is a list of `(code, length)` pairs in bitstream order; the
//! decoded symbol is the index in the list. The tables are short (at most a
//! few hundred entries), so a linear walk per length is fast enough and keeps
//! the tables readable without a generated lookup tree.

use crate::bits::BitReader;
use rpv_core::{Error, Result};

/// Longest code in any VC-1 table used here.
const MAX_CODE_LEN: u32 = 32;

/// Decode one symbol from `table`.
pub fn decode(br: &mut BitReader, table: &[(u32, u8)]) -> Result<usize> {
    let mut code = 0u32;
    for length in 1..=MAX_CODE_LEN {
        code = (code << 1) | br.read(1)?;
        for (symbol, &(entry, entry_len)) in table.iter().enumerate() {
            if u32::from(entry_len) == length && entry == code {
                return Ok(symbol);
            }
        }
    }
    Err(Error::Invalid("vc1: invalid VLC code".into()))
}
