//! Canonical Huffman decoder built from the AAC codebooks.

use crate::bits::Bits;
use crate::tables;
use rpv_core::{Error, Result};

type Nodes = Vec<[i32; 2]>;
/// `[symbol, length]` for a 9-bit prefix; `[0, 0]` means "walk the tree".
type Fast = Vec<[u16; 2]>;

/// One or more Huffman trees. Spectral tables keep all eleven codebooks;
/// the scalefactor table keeps a single tree.
pub struct Huffman {
    trees: Vec<Nodes>,
    fast: Vec<Fast>,
}

impl Huffman {
    fn build(codes: &[u32], bits: &[u8]) -> Result<(Nodes, Fast)> {
        let mut nodes: Nodes = vec![[0i32; 2]];
        let mut fast = vec![[0u16; 2]; 512];
        for (symbol, (&code, &length)) in codes.iter().zip(bits).enumerate() {
            if length == 0 || length > 20 {
                return Err(Error::Invalid("aac: bad Huffman code length".into()));
            }
            let mut node = 0usize;
            for shift in (0..length).rev() {
                let bit = ((code >> shift) & 1) as usize;
                if shift == 0 {
                    if nodes[node][bit] != 0 {
                        return Err(Error::Invalid("aac: duplicate Huffman code".into()));
                    }
                    nodes[node][bit] = -(symbol as i32) - 1;
                } else {
                    if nodes[node][bit] <= 0 {
                        if nodes[node][bit] < 0 {
                            return Err(Error::Invalid("aac: Huffman prefix clash".into()));
                        }
                        nodes.push([0; 2]);
                        let next = nodes.len() as i32;
                        nodes[node][bit] = next;
                    }
                    node = nodes[node][bit] as usize - 1;
                }
            }
            if length <= 9 {
                let shift = 9 - length;
                let start = ((code as usize) & ((1 << length) - 1)) << shift;
                let count = 1usize << shift;
                for entry in &mut fast[start..start + count] {
                    if entry[1] == 0 || (length as u16) < entry[1] {
                        *entry = [symbol as u16, length as u16];
                    }
                }
            }
        }
        Ok((nodes, fast))
    }

    pub fn new_scalefactors() -> Self {
        let (nodes, fast) =
            Self::build(&tables::SF_CODES, &tables::SF_BITS).expect("scalefactor codebook");
        Self {
            trees: vec![nodes],
            fast: vec![fast],
        }
    }

    pub fn new_spectral() -> Self {
        const CODES: [&[u16]; 11] = [
            &tables::CODES1,
            &tables::CODES2,
            &tables::CODES3,
            &tables::CODES4,
            &tables::CODES5,
            &tables::CODES6,
            &tables::CODES7,
            &tables::CODES8,
            &tables::CODES9,
            &tables::CODES10,
            &tables::CODES11,
        ];
        const BITS: [&[u8]; 11] = [
            &tables::BITS1,
            &tables::BITS2,
            &tables::BITS3,
            &tables::BITS4,
            &tables::BITS5,
            &tables::BITS6,
            &tables::BITS7,
            &tables::BITS8,
            &tables::BITS9,
            &tables::BITS10,
            &tables::BITS11,
        ];
        let mut trees = Vec::with_capacity(11);
        let mut fast = Vec::with_capacity(11);
        for i in 0..11 {
            let codes: Vec<u32> = CODES[i].iter().map(|&v| v as u32).collect();
            let (nodes, table) = Self::build(&codes, BITS[i]).expect("spectral codebook");
            trees.push(nodes);
            fast.push(table);
        }
        Self { trees, fast }
    }

    pub fn spectral(&self, book: usize) -> Tree<'_> {
        Tree {
            nodes: &self.trees[book],
            fast: &self.fast[book],
        }
    }

    pub fn scalefactor(&self) -> Tree<'_> {
        Tree {
            nodes: &self.trees[0],
            fast: &self.fast[0],
        }
    }
}

/// Canonical Huffman decoder for codebooks given as `(value, length)` pairs.
/// SBR and PS tables list the values directly, including negative deltas.
pub struct Canonical {
    nodes: Vec<[i32; 2]>,
    values: Vec<i32>,
    fast: Vec<(i32, u8)>,
}

impl Canonical {
    pub fn from_pairs(pairs: &[(i16, u8)], offset: i16) -> Result<Self> {
        let max_len = pairs
            .iter()
            .map(|&(_, len)| len as usize)
            .max()
            .unwrap_or(0);
        if max_len == 0 || max_len > 24 {
            return Err(Error::Invalid("aac: bad canonical code length".into()));
        }
        // The PS/SBR tables list their `(value, length)` pairs in the code
        // order of the specification, so codes are assigned sequentially with
        // a 32-bit fixed-point cursor (the same rule FFmpeg's
        // `ff_vlc_init_from_lengths` uses), not by grouping lengths first.
        let mut nodes: Vec<[i32; 2]> = vec![[0; 2]];
        let mut values: Vec<i32> = Vec::new();
        let mut fast = vec![(0i32, 0u8); 512];
        let mut cursor = 0u64;
        for &(value, len) in pairs {
            let len = len as usize;
            if len == 0 {
                return Err(Error::Invalid("aac: bad canonical code length".into()));
            }
            let shift = 32 - len;
            if cursor & ((1u64 << shift) - 1) != 0 {
                return Err(Error::Invalid("aac: canonical code overflow".into()));
            }
            let code = (cursor >> shift) as u32;
            cursor += 1u64 << shift;
            if cursor > u32::MAX as u64 + 1 {
                return Err(Error::Invalid("aac: overdetermined canonical tree".into()));
            }
            let mut node = 0usize;
            for shift in (0..len).rev() {
                let bit = ((code >> shift) & 1) as usize;
                if shift == 0 {
                    if nodes[node][bit] != 0 {
                        return Err(Error::Invalid("aac: duplicate canonical code".into()));
                    }
                    nodes[node][bit] = -(values.len() as i32) - 1;
                    values.push(value as i32 + offset as i32);
                } else {
                    if nodes[node][bit] <= 0 {
                        if nodes[node][bit] < 0 {
                            return Err(Error::Invalid("aac: canonical prefix clash".into()));
                        }
                        nodes.push([0; 2]);
                        let next_node = nodes.len() as i32;
                        nodes[node][bit] = next_node;
                    }
                    node = nodes[node][bit] as usize - 1;
                }
            }
            if len <= 9 {
                let shift = 9 - len;
                let start = ((code as usize) & ((1 << len) - 1)) << shift;
                let count = 1usize << shift;
                for entry in &mut fast[start..start + count] {
                    if entry.1 == 0 || (len as u8) < entry.1 {
                        *entry = (value as i32 + offset as i32, len as u8);
                    }
                }
            }
        }
        Ok(Self {
            nodes,
            values,
            fast,
        })
    }

    #[inline]
    pub fn decode(&self, bits: &mut Bits) -> Result<i32> {
        if let Some(prefix) = bits.peek9() {
            let entry = self.fast[prefix as usize];
            if entry.1 != 0 {
                bits.skip(entry.1 as usize)?;
                return Ok(entry.0);
            }
        }
        let mut node = 0usize;
        loop {
            let bit = usize::from(bits.bit()?);
            let child = self.nodes[node][bit];
            if child < 0 {
                return Ok(self.values[(-child - 1) as usize]);
            }
            if child == 0 {
                return Err(Error::Invalid("aac: invalid canonical code".into()));
            }
            node = child as usize - 1;
        }
    }
}

pub struct Tree<'a> {
    nodes: &'a [[i32; 2]],
    fast: &'a [[u16; 2]],
}

impl Tree<'_> {
    #[inline]
    pub fn decode(&self, bits: &mut Bits) -> Result<usize> {
        if let Some(prefix) = bits.peek9() {
            let entry = self.fast[prefix as usize];
            if entry[1] != 0 {
                bits.skip(entry[1] as usize)?;
                return Ok(entry[0] as usize);
            }
        }
        let mut node = 0usize;
        loop {
            let bit = usize::from(bits.bit()?);
            let child = self.nodes[node][bit];
            if child < 0 {
                return Ok((-child - 1) as usize);
            }
            if child == 0 {
                return Err(Error::Invalid("aac: invalid Huffman code".into()));
            }
            node = child as usize - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODES: [&[u16]; 11] = [
        &tables::CODES1,
        &tables::CODES2,
        &tables::CODES3,
        &tables::CODES4,
        &tables::CODES5,
        &tables::CODES6,
        &tables::CODES7,
        &tables::CODES8,
        &tables::CODES9,
        &tables::CODES10,
        &tables::CODES11,
    ];
    const BITS: [&[u8]; 11] = [
        &tables::BITS1,
        &tables::BITS2,
        &tables::BITS3,
        &tables::BITS4,
        &tables::BITS5,
        &tables::BITS6,
        &tables::BITS7,
        &tables::BITS8,
        &tables::BITS9,
        &tables::BITS10,
        &tables::BITS11,
    ];

    fn check(codes: &[u32], lengths: &[u8]) {
        let (nodes, fast) = Huffman::build(codes, lengths).expect("valid codebook");
        let tree = Tree {
            nodes: &nodes,
            fast: &fast,
        };
        for (symbol, (&code, &length)) in codes.iter().zip(lengths).enumerate() {
            let mut bytes = [0u8; 3];
            let shifted = code << (24 - u32::from(length));
            bytes.copy_from_slice(&shifted.to_be_bytes()[1..]);
            let mut bits = Bits::new(&bytes);
            let before = bits.bits_left();
            let decoded = tree.decode(&mut bits).expect("decode");
            assert_eq!(decoded, symbol, "symbol {symbol} length {length}");
            assert_eq!(before - bits.bits_left(), isize::from(length));
        }
    }

    #[test]
    fn fast_prefix_table_matches_every_spectral_and_scalefactor_code() {
        check(&tables::SF_CODES, &tables::SF_BITS);
        for index in 0..11 {
            let codes: Vec<u32> = CODES[index].iter().map(|&code| u32::from(code)).collect();
            check(&codes, BITS[index]);
        }
    }
}
