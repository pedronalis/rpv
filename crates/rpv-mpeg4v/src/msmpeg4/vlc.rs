//! Multi-level lookup for the long MS-MPEG-4 codes (up to 26 bits), which a
//! single flat table would make too large.

use crate::bits::Bits;

const ROOT_BITS: u32 = 9;

#[derive(Clone, Copy)]
struct Entry {
    /// Symbol for a leaf, start of the next table for a link.
    value: u32,
    /// Bits a leaf consumes at this level; negative: link with that many
    /// index bits; zero: no code starts here.
    len: i8,
}

pub(crate) struct LongVlc {
    table: Vec<Entry>,
}

impl LongVlc {
    /// `codes` are `(code, length)` with the symbol being the index; entries
    /// of length zero are absent.
    pub fn new(codes: &[(u32, u8)]) -> Self {
        let list: Vec<(u32, u8, u32)> = codes
            .iter()
            .enumerate()
            .filter(|(_, (_, len))| *len > 0)
            .map(|(symbol, &(code, len))| (code, len, symbol as u32))
            .collect();
        Self::with_symbols(&list)
    }

    /// `(code, length, symbol)` triples.
    pub fn with_symbols(codes: &[(u32, u8, u32)]) -> Self {
        let mut table = Vec::new();
        build(&mut table, codes, ROOT_BITS);
        Self { table }
    }

    pub fn decode(&self, br: &mut Bits<'_>) -> Option<u32> {
        let mut base = 0usize;
        let mut bits = ROOT_BITS;
        loop {
            let entry = self.table[base + br.peek(bits) as usize];
            if entry.len > 0 {
                br.skip(entry.len as u32);
                return Some(entry.value);
            }
            if entry.len == 0 {
                return None;
            }
            br.skip(bits);
            base = entry.value as usize;
            bits = (-entry.len) as u32;
        }
    }
}

fn build(table: &mut Vec<Entry>, codes: &[(u32, u8, u32)], bits: u32) -> usize {
    let start = table.len();
    table.resize(start + (1 << bits), Entry { value: 0, len: 0 });
    let mut long: Vec<(u32, (u32, u8, u32))> = Vec::new();
    for &(code, len, symbol) in codes {
        let len32 = u32::from(len);
        if len32 <= bits {
            let shift = bits - len32;
            let first = (code as usize) << shift;
            for slot in &mut table[start + first..start + first + (1 << shift)] {
                *slot = Entry {
                    value: symbol,
                    len: len as i8,
                };
            }
        } else {
            let rest = len32 - bits;
            let prefix = code >> rest;
            long.push((prefix, (code & ((1 << rest) - 1), rest as u8, symbol)));
        }
    }
    long.sort_by_key(|&(prefix, _)| prefix);
    let mut i = 0;
    while i < long.len() {
        let prefix = long[i].0;
        let mut j = i;
        while j < long.len() && long[j].0 == prefix {
            j += 1;
        }
        let group: Vec<(u32, u8, u32)> = long[i..j].iter().map(|&(_, entry)| entry).collect();
        let longest = group
            .iter()
            .map(|&(_, len, _)| u32::from(len))
            .max()
            .unwrap_or(1);
        let sub_bits = longest.min(ROOT_BITS);
        let at = build(table, &group, sub_bits);
        table[start + prefix as usize] = Entry {
            value: at as u32,
            len: -(sub_bits as i8),
        };
        i = j;
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_codes_resolve_through_subtables() {
        // 1, 01, 001, then 25 zero bits and a one (a 26-bit code), and the
        // all-zero 26-bit code.
        let codes = [(1, 1), (1, 2), (1, 3), (1, 26), (0, 26)];
        let vlc = LongVlc::new(&codes);
        let data = [0b1010_0100, 0, 0, 0b0000_0001, 0, 0, 0, 0];
        let mut br = Bits::new(&data);
        assert_eq!(vlc.decode(&mut br), Some(0));
        assert_eq!(vlc.decode(&mut br), Some(1));
        assert_eq!(vlc.decode(&mut br), Some(2));
        assert_eq!(vlc.decode(&mut br), Some(3));
        assert_eq!(br.position(), 32);
        assert_eq!(vlc.decode(&mut br), Some(4));
        // Codes missing from an incomplete table decode to nothing.
        let partial = LongVlc::new(&[(1, 1)]);
        assert_eq!(partial.decode(&mut Bits::new(&[0])), None);
    }
}
