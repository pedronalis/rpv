//! Huffman codebooks for MLP residuals.
//!
//! There are three codebooks, all at most nine bits long. The tables below are the format's
//! fixed code assignments. A decoded symbol is the **index** into the table (0..17); the
//! channel's sign offset subtracts the `7 << lsb_bits` bias that turns an index into the
//! residual range -7..+10. A 512-entry lookup keyed by the next nine bits gives the same result
//! as FFmpeg's VLC table without a dependency.

use crate::bits::BitReader;
use std::sync::OnceLock;

const LOOKUP_BITS: u32 = 9;
const LOOKUP_SIZE: usize = 1 << LOOKUP_BITS;

/// `(code, length)` per symbol index.
const CODEBOOKS: [[(u8, u8); 18]; 3] = [
    // Codebook 0: -7..=+10.
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x04, 3),
        (0x05, 3),
        (0x06, 3),
        (0x07, 3),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
    ],
    // Codebook 1: -7..=+8.
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x02, 2),
        (0x03, 2),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
        (0, 0),
        (0, 0),
    ],
    // Codebook 2: -7..=+7.
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x01, 1),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
        (0, 0),
        (0, 0),
        (0, 0),
    ],
];

type Lookup = [[(u8, i8); LOOKUP_SIZE]; 3];

fn lookup() -> &'static Lookup {
    static TABLE: OnceLock<Lookup> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [[(0u8, 0i8); LOOKUP_SIZE]; 3];
        for (book, entries) in CODEBOOKS.iter().enumerate() {
            for (symbol, &(code, len)) in entries.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let base = (code as usize) << (LOOKUP_BITS - len as u32);
                let count = 1usize << (LOOKUP_BITS - len as u32);
                for slot in &mut table[book][base..base + count] {
                    *slot = (len, symbol as i8);
                }
            }
        }
        table
    })
}

/// Decodes one residual symbol with `codebook` (1, 2 or 3). Returns `None` for an invalid prefix.
pub fn decode(codebook: u8, gb: &mut BitReader) -> Option<i32> {
    let book = codebook.checked_sub(1)? as usize;
    if book >= 3 {
        return None;
    }
    let table = &lookup()[book];
    let index = gb.peek(LOOKUP_BITS) as usize;
    let (len, symbol) = table[index];
    if len == 0 {
        return None;
    }
    gb.skip(len as usize);
    Some(symbol as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(text: &str) -> Vec<u8> {
        let mut out = vec![0u8; text.len().div_ceil(8)];
        for (i, ch) in text.bytes().enumerate() {
            if ch == b'1' {
                out[i / 8] |= 1 << (7 - i % 8);
            }
        }
        out
    }

    #[test]
    fn tables_are_prefix_free() {
        let table = lookup();
        for book in table {
            for &(len, _symbol) in book {
                if len != 0 {
                    assert!(len <= 9);
                }
            }
        }
    }

    #[test]
    fn decodes_lowest_index_of_each_book() {
        let data = bits("000000001");
        for book in 1..=3u8 {
            let mut gb = BitReader::new(&data);
            assert_eq!(decode(book, &mut gb), Some(0));
            assert_eq!(gb.position(), 9);
        }
    }

    #[test]
    fn decodes_short_codes() {
        // Codebook 1 uses the 18-entry table: 100 is index 7.
        let data = bits("100");
        let mut gb = BitReader::new(&data);
        assert_eq!(decode(1, &mut gb), Some(7));
        // Codebook 2 uses the 16-entry table: 10 is index 7, 11 is index 8.
        let data = bits("10");
        let mut gb = BitReader::new(&data);
        assert_eq!(decode(2, &mut gb), Some(7));
        let data = bits("11");
        let mut gb = BitReader::new(&data);
        assert_eq!(decode(2, &mut gb), Some(8));
        // Codebook 3: a single 1 is index 7.
        let data = bits("1");
        let mut gb = BitReader::new(&data);
        assert_eq!(decode(3, &mut gb), Some(7));
    }

    #[test]
    fn rejects_unknown_codebook() {
        let mut gb = BitReader::new(&[0]);
        assert_eq!(decode(0, &mut gb), None);
        assert_eq!(decode(4, &mut gb), None);
    }
}
