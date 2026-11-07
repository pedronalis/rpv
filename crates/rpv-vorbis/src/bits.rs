//! Least-significant-bit-first bit reader used by the Vorbis I bitstream.
//!
//! Vorbis packs fields starting at the least significant bit of each byte, unlike the
//! most-significant-first packing used by Matroska/EBML. All reads are bounds checked so a
//! truncated packet produces an error instead of reading past the buffer.

use rpv_core::{Error, Result};

pub struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub fn left(&self) -> usize {
        self.data.len() * 8 - self.bit
    }

    pub fn position(&self) -> usize {
        self.bit
    }

    pub fn read(&mut self, count: u32) -> Result<u32> {
        if count > 32 || count as usize > self.left() {
            return Err(Error::Invalid("truncated Vorbis bitstream".into()));
        }
        let mut value = 0u32;
        for index in 0..count as usize {
            let at = self.bit + index;
            let bit = (self.data[at >> 3] >> (at & 7)) & 1;
            value |= (bit as u32) << index;
        }
        self.bit += count as usize;
        Ok(value)
    }

    pub fn read_bit(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }

    pub fn read_u64(&mut self, count: u32) -> Result<u64> {
        if count > 64 {
            return Err(Error::Invalid("invalid Vorbis bit count".into()));
        }
        let low = self.read(count.min(32))? as u64;
        if count > 32 {
            let high = self.read(count - 32)? as u64;
            Ok(low | (high << 32))
        } else {
            Ok(low)
        }
    }

    /// Reads a 32-bit IEEE-754 value, which Vorbis stores little-sign-first as raw bits.
    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read(32)?))
    }

    pub fn align(&mut self) {
        self.bit = (self.bit + 7) & !7;
    }
}

/// Reads `count` bits as an unsigned value, rejecting values with no representation.
pub fn ilog(value: u32) -> u32 {
    if value == 0 {
        0
    } else {
        32 - value.leading_zeros()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fields_least_significant_first() {
        let mut bits = Bits::new(&[0b1011_0010, 0b0000_0001]);
        assert_eq!(bits.read(3).unwrap(), 0b010);
        assert_eq!(bits.read(5).unwrap(), 0b10110);
        assert_eq!(bits.read(8).unwrap(), 1);
        assert!(bits.read(1).is_err());
    }

    #[test]
    fn ilog_matches_vorbis_definition() {
        assert_eq!(ilog(0), 0);
        assert_eq!(ilog(1), 1);
        assert_eq!(ilog(2), 2);
        assert_eq!(ilog(255), 8);
        assert_eq!(ilog(256), 9);
    }
}
