//! Vorbis I codebooks: the canonical Huffman codebook and the optional vector quantiser.

use crate::bits::{Bits, ilog};
use rpv_core::{Error, Result};

/// Upper bounds that keep a hostile setup header from allocating unbounded memory.
const MAX_ENTRIES: usize = 1 << 16;
const MAX_VECTOR_VALUES: usize = 1 << 22;
const MAX_DIMENSIONS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupType {
    None,
    Type1,
    Type2,
}

const FAST_BITS: usize = 9;
const FAST_SIZE: usize = 1 << FAST_BITS;

#[derive(Clone, Debug)]
pub struct Codebook {
    dimensions: usize,
    entries: usize,
    lengths: Vec<u8>,
    lookup: LookupType,
    /// Pre-expanded codevectors (`entries * dimensions`) with the sequence accumulation applied.
    vectors: Vec<f32>,
    /// Binary decoding tree: positive values are child node indices, negative values encode a leaf
    /// symbol as `-symbol - 1`. A missing child is -1_000_000.
    tree: Vec<[i32; 2]>,
    /// 9-bit LSB-first Huffman LUT: low byte 1..=9 = leaf (len, symbol>>8); 10 = internal node at depth 9; 0 = fallback.
    fast: Vec<u32>,
}

impl Codebook {
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub fn entries(&self) -> usize {
        self.entries
    }

    pub fn vector_values(&self) -> usize {
        self.vectors.len()
    }

    pub fn has_vectors(&self) -> bool {
        self.lookup != LookupType::None
    }

    pub fn parse(bits: &mut Bits) -> Result<Self> {
        if bits.read(24)? != 0x56_43_42 {
            return Err(Error::Invalid("invalid Vorbis codebook sync".into()));
        }
        let dimensions = bits.read(16)? as usize;
        let entries = bits.read(24)? as usize;
        if dimensions == 0 || dimensions > MAX_DIMENSIONS {
            return Err(Error::Invalid("invalid Vorbis codebook dimensions".into()));
        }
        if entries == 0 || entries > MAX_ENTRIES {
            return Err(Error::Invalid("invalid Vorbis codebook entries".into()));
        }
        let mut lengths = vec![0u8; entries];
        let ordered = bits.read_bit()?;
        if ordered {
            // Ordered codebook: lengths rise monotonically.
            let mut current_entry = 0usize;
            let mut current_length = bits.read(5)? as usize + 1;
            while current_entry < entries {
                if current_length > 32 {
                    return Err(Error::Invalid("Vorbis codebook lengths too long".into()));
                }
                let count = bits.read(ilog((entries - current_entry) as u32))? as usize;
                let end = current_entry
                    .checked_add(count)
                    .filter(|end| *end <= entries)
                    .ok_or_else(|| Error::Invalid("Vorbis ordered codebook overflow".into()))?;
                for length in &mut lengths[current_entry..end] {
                    *length = current_length as u8;
                }
                current_entry = end;
                current_length += 1;
            }
        } else {
            let sparse = bits.read_bit()?;
            for length in &mut lengths {
                if sparse && !bits.read_bit()? {
                    continue;
                }
                *length = bits.read(5)? as u8 + 1;
            }
        }
        if lengths.iter().any(|length| *length > 32) {
            return Err(Error::Invalid("invalid Vorbis codebook length".into()));
        }

        let lookup = match bits.read(4)? {
            0 => LookupType::None,
            1 => LookupType::Type1,
            2 => LookupType::Type2,
            other => {
                return Err(Error::Unsupported(format!(
                    "Vorbis codebook lookup type {other}"
                )));
            }
        };

        let mut vectors = Vec::new();
        if lookup != LookupType::None {
            let minimum = vorbis_float(bits.read(32)?);
            let delta = vorbis_float(bits.read(32)?);
            let value_bits = bits.read(4)? + 1;
            let sequence = bits.read_bit()?;
            if !minimum.is_finite() || !delta.is_finite() {
                return Err(Error::Invalid("non-finite Vorbis codebook value".into()));
            }
            let lookup_values = match lookup {
                LookupType::Type1 => lookup1_values(entries, dimensions),
                _ => entries
                    .checked_mul(dimensions)
                    .filter(|values| *values <= MAX_VECTOR_VALUES)
                    .ok_or_else(|| Error::Invalid("Vorbis codebook too large".into()))?,
            };
            if lookup_values > MAX_VECTOR_VALUES {
                return Err(Error::Invalid("Vorbis codebook lookup too large".into()));
            }
            let mut multiplicands = Vec::with_capacity(lookup_values);
            for _ in 0..lookup_values {
                multiplicands.push(bits.read(value_bits)?);
            }
            let total_values = entries
                .checked_mul(dimensions)
                .filter(|values| *values <= MAX_VECTOR_VALUES)
                .ok_or_else(|| Error::Invalid("Vorbis codebook too large".into()))?;
            vectors = vec![0.0; total_values];
            for entry in 0..entries {
                if lengths[entry] == 0 {
                    continue;
                }
                let mut last = 0.0f32;
                let mut offset = entry;
                for component in 0..dimensions {
                    let index = match lookup {
                        LookupType::Type1 => {
                            let index = offset % lookup_values;
                            offset /= lookup_values;
                            index
                        }
                        _ => entry * dimensions + component,
                    };
                    let value = multiplicands[index] as f32 * delta + minimum + last;
                    vectors[entry * dimensions + component] = value;
                    if sequence {
                        last = value;
                    }
                }
            }
        }

        let mut table = Self {
            dimensions,
            entries,
            lengths,
            lookup,
            vectors,
            tree: vec![[MISSING, MISSING]],
            fast: vec![0; FAST_SIZE],
        };
        table.build_tree()?;
        Ok(table)
    }

    /// Builds the canonical Huffman tree. Vorbis assigns codewords using the lowest still-free
    /// leaf in the code space, exactly as specified, so the usual "lengths in order" shortcut is
    /// not valid.
    #[allow(clippy::needless_range_loop)] // the canonical code space is indexed by length
    fn build_tree(&mut self) -> Result<()> {
        let mut available = [0u32; 33];
        let Some(first) = self.lengths.iter().position(|length| *length != 0) else {
            return Ok(());
        };
        let length = self.lengths[first] as usize;
        self.insert(first, 0, length)?;
        for level in 1..=length {
            available[level] = 1u32 << (32 - level);
        }
        for entry in first + 1..self.entries {
            let length = self.lengths[entry] as usize;
            if length == 0 {
                continue;
            }
            let mut level = length;
            while level > 0 && available[level] == 0 {
                level -= 1;
            }
            if level == 0 {
                return Err(Error::Invalid("over-full Vorbis codebook".into()));
            }
            let code = available[level];
            available[level] = 0;
            self.insert(entry, code >> (32 - length), length)?;
            if level != length {
                for fill in (level + 1)..=length {
                    available[fill] = code + (1u32 << (32 - fill));
                }
            }
        }
        self.build_fast_lut();
        Ok(())
    }

    fn build_fast_lut(&mut self) {
        self.fast.fill(0);
        for (idx, slot) in self.fast.iter_mut().enumerate() {
            let mut node = 0usize;
            for step in 0..FAST_BITS {
                let branch = (idx >> step) & 1;
                let child = self.tree[node][branch];
                if child == MISSING {
                    *slot = 0;
                    break;
                }
                if child < 0 {
                    let symbol = (-child - 1) as u32;
                    *slot = (symbol << 8) | (step as u32 + 1);
                    break;
                }
                node = child as usize;
                if step + 1 == FAST_BITS {
                    *slot = ((node as u32) << 8) | (FAST_BITS as u32 + 1);
                }
            }
        }
    }

    fn insert(&mut self, symbol: usize, code: u32, length: usize) -> Result<()> {
        let mut node = 0usize;
        for (step, shift) in (0..length).rev().enumerate() {
            let branch = ((code >> shift) & 1) as usize;
            if step + 1 == length {
                if self.tree[node][branch] != MISSING {
                    return Err(Error::Invalid("colliding Vorbis codewords".into()));
                }
                self.tree[node][branch] = -(symbol as i32) - 1;
                return Ok(());
            }
            let child = self.tree[node][branch];
            if child == MISSING {
                let next = self.tree.len();
                self.tree.push([MISSING, MISSING]);
                self.tree[node][branch] = next as i32;
                node = next;
            } else if child < 0 {
                return Err(Error::Invalid("colliding Vorbis codewords".into()));
            } else {
                node = child as usize;
            }
        }
        Err(Error::Invalid("empty Vorbis codeword".into()))
    }

    /// Reads one codeword. `bits` must be positioned at a codeword boundary.
    #[inline]
    pub fn decode(&self, bits: &mut Bits) -> Result<usize> {
        if let Some(peek) = bits.peek_9() {
            let entry = self.fast[peek];
            let len = entry & 0xff;
            if (1..=FAST_BITS as u32).contains(&len) {
                bits.consume(len as usize);
                return Ok((entry >> 8) as usize);
            }
            if len == FAST_BITS as u32 + 1 {
                bits.consume(FAST_BITS);
                return self.decode_from(bits, (entry >> 8) as usize, FAST_BITS);
            }
        }
        self.decode_from(bits, 0, 0)
    }

    fn decode_from(&self, bits: &mut Bits, mut node: usize, start_depth: usize) -> Result<usize> {
        for _ in start_depth..32 {
            let branch = usize::from(bits.read_bit()?);
            let child = self.tree[node][branch];
            if child == MISSING {
                return Err(Error::Invalid("invalid Vorbis Huffman code".into()));
            }
            if child < 0 {
                return Ok((-child - 1) as usize);
            }
            node = child as usize;
        }
        Err(Error::Invalid("Vorbis codeword too long".into()))
    }

    /// Reads one codeword and returns its codevector, if the codebook has one.
    pub fn vector(&self, entry: usize) -> Result<&[f32]> {
        if self.lookup == LookupType::None {
            return Err(Error::Invalid(
                "Vorbis codebook without a lookup used as VQ".into(),
            ));
        }
        if entry >= self.entries {
            return Err(Error::Invalid("Vorbis codevector out of range".into()));
        }
        let start = entry * self.dimensions;
        Ok(&self.vectors[start..start + self.dimensions])
    }

    /// Computes the largest `r` with `r^dimensions <= entries`.
    pub fn lookup_values(entries: usize, dimensions: usize) -> usize {
        lookup1_values(entries, dimensions)
    }
}

const MISSING: i32 = -1_000_000;

/// Vorbis stores codebook minimum and delta in its own 32-bit float format: 21 mantissa bits,
/// a 10-bit biased exponent and a sign bit.
fn vorbis_float(bits: u32) -> f32 {
    let mantissa = (bits & 0x1f_ffff) as f64;
    let exponent = ((bits >> 21) & 0x3ff) as i32;
    let value = mantissa * 2f64.powi(exponent - 788);
    (if bits & 0x8000_0000 != 0 {
        -value
    } else {
        value
    }) as f32
}

fn lookup1_values(entries: usize, dimensions: usize) -> usize {
    let mut value = 1usize;
    loop {
        let next = value + 1;
        let mut power = 1usize;
        let mut overflow = false;
        for _ in 0..dimensions {
            match power.checked_mul(next) {
                Some(product) => power = product,
                None => {
                    overflow = true;
                    break;
                }
            }
        }
        if overflow || power > entries {
            return value;
        }
        value = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_one_values() {
        assert_eq!(lookup1_values(1, 1), 1);
        assert_eq!(lookup1_values(16, 2), 4);
        assert_eq!(lookup1_values(17, 2), 4);
        assert_eq!(lookup1_values(25, 2), 5);
        assert_eq!(lookup1_values(1000, 3), 10);
    }

    struct Writer {
        data: Vec<u8>,
        bit: usize,
    }

    impl Writer {
        fn new() -> Self {
            Self {
                data: Vec::new(),
                bit: 0,
            }
        }

        fn push(&mut self, value: u32, count: u32) {
            for index in 0..count {
                if self.bit.is_multiple_of(8) {
                    self.data.push(0);
                }
                if (value >> index) & 1 != 0 {
                    let byte = self.bit / 8;
                    self.data[byte] |= 1 << (self.bit % 8);
                }
                self.bit += 1;
            }
        }
    }

    #[test]
    fn parses_lookup_type_two_and_canonical_codes() {
        let mut writer = Writer::new();
        writer.push(0x56_43_42, 24);
        writer.push(2, 16); // dimensions
        writer.push(3, 24); // entries
        writer.push(0, 1); // not ordered
        writer.push(0, 1); // not sparse
        writer.push(0, 5); // length 1
        writer.push(1, 5); // length 2
        writer.push(1, 5); // length 2
        writer.push(2, 4); // lookup type 2
        writer.push(0, 32); // minimum 0
        writer.push(0x6010_0000, 32); // delta 1.0 in Vorbis float format
        writer.push(0, 4); // value bits = 1
        writer.push(0, 1); // sequence_p off
        for value in [0, 1, 0, 1, 0, 1] {
            writer.push(value, 1);
        }
        let mut bits = Bits::new(&writer.data);
        let book = Codebook::parse(&mut bits).unwrap();
        assert_eq!(book.dimensions(), 2);
        assert_eq!(book.entries(), 3);
        assert!(book.has_vectors());
        assert_eq!(book.vector(0).unwrap(), &[0.0, 1.0]);
        assert_eq!(book.vector(1).unwrap(), &[0.0, 1.0]);
        assert_eq!(book.vector(2).unwrap(), &[0.0, 1.0]);

        // Canonical codewords: entry 0 is one zero bit, entries 1 and 2 are 10 and 11. The
        // packet packs them least-significant bit first: 0, 1, 0, 1, 1.
        let mut packet = Bits::new(&[0b0001_1010]);
        assert_eq!(book.decode(&mut packet).unwrap(), 0);
        assert_eq!(book.decode(&mut packet).unwrap(), 1);
        assert_eq!(book.decode(&mut packet).unwrap(), 2);
    }
}
