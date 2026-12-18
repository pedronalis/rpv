//! Table-driven VLC decoding.
//!
//! Every table is a list of `(code, length)` pairs in bitstream order; the
//! decoded symbol is the index in the list. The tables are short (at most a
//! few hundred entries), so a linear walk per length is fast enough and keeps
//! the tables readable without a generated lookup tree.

use crate::bits::BitReader;
use rpv_core::{Error, Result};
use std::cell::RefCell;
use std::sync::OnceLock;

/// Longest code in any VC-1 table used here.
const MAX_CODE_LEN: u32 = 32;
const LUT_BITS: u32 = 9;
const LUT_SIZE: usize = 1 << LUT_BITS;

struct CachedLut {
    ptr: usize,
    len: usize,
    lut: Box<[u32; LUT_SIZE]>,
}

thread_local! {
    static LUT_CACHE: RefCell<Vec<CachedLut>> = RefCell::new(Vec::with_capacity(32));
}

fn trace_vlc() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("VC1_TRACE_VLC").is_ok())
}

fn build_lut(table: &[(u32, u8)]) -> Box<[u32; LUT_SIZE]> {
    let mut lut = Box::new([0u32; LUT_SIZE]);
    for length in 1..=LUT_BITS {
        let len_u8 = length as u8;
        let shift = LUT_BITS - length;
        let fill_count = 1usize << shift;
        for (symbol, &(entry, entry_len)) in table.iter().enumerate() {
            if entry_len == len_u8 {
                let start = (entry as usize) << shift;
                let packed = (length << 24) | (symbol as u32 + 1);
                for slot in &mut lut[start..(start + fill_count).min(LUT_SIZE)] {
                    if *slot == 0 {
                        *slot = packed;
                    }
                }
            }
        }
    }
    lut
}

#[inline]
fn lookup_lut(table: &'static [(u32, u8)], idx: usize) -> u32 {
    let ptr = table.as_ptr() as usize;
    let len = table.len();
    LUT_CACHE.with(|cell| {
        {
            let cache = cell.borrow();
            if let Some(cached) = cache.iter().find(|c| c.ptr == ptr && c.len == len) {
                return cached.lut[idx];
            }
        }
        let lut = build_lut(table);
        let val = lut[idx];
        cell.borrow_mut().push(CachedLut { ptr, len, lut });
        val
    })
}

/// Decode one symbol from `table`.
#[inline]
pub fn decode(br: &mut BitReader, table: &'static [(u32, u8)]) -> Result<usize> {
    let (bits32, avail) = br.peek32();
    let entry = lookup_lut(table, (bits32 >> (32 - LUT_BITS)) as usize);
    if entry != 0 {
        let len = entry >> 24;
        if (len as usize) <= avail {
            br.consume(len);
            return Ok(((entry & 0x00FF_FFFF) - 1) as usize);
        }
    }
    decode_slow(br, table)
}

#[cold]
fn decode_slow(br: &mut BitReader, table: &[(u32, u8)]) -> Result<usize> {
    let start = br.bits_used();
    let mut code = 0u32;
    for length in 1..=MAX_CODE_LEN {
        code = (code << 1) | br.read(1)?;
        for (symbol, &(entry, entry_len)) in table.iter().enumerate() {
            if u32::from(entry_len) == length && entry == code {
                return Ok(symbol);
            }
        }
    }
    if trace_vlc() {
        eprintln!(
            "VLC FAIL start {start} code {code:x} len 32 table {}",
            table.len()
        );
    }
    Err(Error::Invalid("vc1: invalid VLC code".into()))
}

#[cfg(test)]
mod fast_path_tests {
    use super::*;

    #[test]
    fn bitreader_and_vlc_lut_match_short_long_and_eof() {
        static TEST_TAB: [(u32, u8); 4] = [
            (0b0, 1),             // sym 0: 1 bit
            (0b10, 2),            // sym 1: 2 bits
            (0b110, 3),           // sym 2: 3 bits
            (0b11_1111_1110, 10), // sym 3: 10 bits (> LUT_BITS)
        ];
        // Sequence: sym 0 (0), sym 2 (110), sym 3 (1111111110), sym 1 (10) -> 0110_1111 1111_1010 = 0x6F, 0xFA
        let data = [0x6Fu8, 0xFA];
        let mut br = BitReader::new(&data);
        assert_eq!(decode(&mut br, &TEST_TAB).unwrap(), 0);
        assert_eq!(br.bits_used(), 1);
        assert_eq!(decode(&mut br, &TEST_TAB).unwrap(), 2);
        assert_eq!(decode(&mut br, &TEST_TAB).unwrap(), 3);
        assert_eq!(decode(&mut br, &TEST_TAB).unwrap(), 1);
        assert_eq!(br.bits_left(), 0);
        assert!(decode(&mut br, &TEST_TAB).is_err());

        let mut at = BitReader::new_at(&data, 4).unwrap();
        assert_eq!(at.bits_left(), 12);
        assert_eq!(at.read(6).unwrap(), 0b11_1111);
        assert_eq!(at.bits_used(), 10);
        assert!(at.read(7).is_err());
    }

    #[test]
    fn pad_plane_matches_edge_clamping_reference() {
        for (fn_pad, got, pad) in [
            (
                32usize,
                {
                    let (w, h, stride) = (7, 5, 11);
                    let mut src = vec![0u8; h * stride];
                    for y in 0..h {
                        for x in 0..w {
                            src[y * stride + x] = ((y * 37 + x * 13 + 5) & 0xFF) as u8;
                        }
                    }
                    crate::inter::pad_plane(&src, w, h, stride)
                },
                32usize,
            ),
            (
                64usize,
                {
                    let (w, h, stride) = (7, 5, 11);
                    let mut src = vec![0u8; h * stride];
                    for y in 0..h {
                        for x in 0..w {
                            src[y * stride + x] = ((y * 37 + x * 13 + 5) & 0xFF) as u8;
                        }
                    }
                    crate::inter::pad_plane_with(&src, w, h, stride, 64)
                },
                64usize,
            ),
        ] {
            let (w, h, stride) = (7, 5, 11);
            let mut src = vec![0u8; h * stride];
            for y in 0..h {
                for x in 0..w {
                    src[y * stride + x] = ((y * 37 + x * 13 + 5) & 0xFF) as u8;
                }
            }
            let out_stride = w + pad * 2;
            assert_eq!(got.len(), (h + pad * 2) * out_stride, "pad={fn_pad}");
            for y in 0..h + pad * 2 {
                let sy = (y as isize - pad as isize).clamp(0, h as isize - 1) as usize;
                for x in 0..w + pad * 2 {
                    let sx = (x as isize - pad as isize).clamp(0, w as isize - 1) as usize;
                    assert_eq!(got[y * out_stride + x], src[sy * stride + sx]);
                }
            }
        }
    }
}
