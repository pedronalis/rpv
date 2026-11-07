//! Canonical Huffman decoder built from the AAC codebooks.

use crate::bits::Bits;
use crate::tables;
use rpv_core::{Error, Result};

type Nodes = Vec<[i32; 2]>;

/// One or more Huffman trees. Spectral tables keep all eleven codebooks;
/// the scalefactor table keeps a single tree.
pub struct Huffman {
    trees: Vec<Nodes>,
}

impl Huffman {
    fn build(codes: &[u32], bits: &[u8]) -> Result<Nodes> {
        let mut nodes: Nodes = vec![[0i32; 2]];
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
        }
        Ok(nodes)
    }

    pub fn new_scalefactors() -> Self {
        Self {
            trees: vec![
                Self::build(&tables::SF_CODES, &tables::SF_BITS).expect("scalefactor codebook"),
            ],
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
        for i in 0..11 {
            let codes: Vec<u32> = CODES[i].iter().map(|&v| v as u32).collect();
            trees.push(Self::build(&codes, BITS[i]).expect("spectral codebook"));
        }
        Self { trees }
    }

    pub fn spectral(&self, book: usize) -> Tree<'_> {
        Tree {
            nodes: &self.trees[book],
        }
    }

    pub fn scalefactor(&self) -> Tree<'_> {
        Tree {
            nodes: &self.trees[0],
        }
    }
}

pub struct Tree<'a> {
    nodes: &'a [[i32; 2]],
}

impl Tree<'_> {
    #[inline]
    pub fn decode(&self, bits: &mut Bits) -> Result<usize> {
        let mut node = 0usize;
        loop {
            let bit = bits.read(1)? as usize;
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
