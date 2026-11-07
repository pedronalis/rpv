//! MSB-first bit reader with bounded reads.
//!
//! TrueHD and MLP pack every field most significant bit first. The decoder peeks up to nine
//! bits for the Huffman tables, so peeking past the end zero-fills instead of failing; actual
//! reads that need more bits than the buffer holds return [`Error::Eof`]. That keeps malformed
//! packets from ever indexing outside the input.

use rpv_core::{Error, Result};

#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    len: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            len: data.len() * 8,
        }
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    /// Reads up to 32 bits. A read that runs past the end is an I/O-style end of data; callers
    /// turn it into an invalid packet.
    pub fn read(&mut self, bits: u32) -> Result<u32> {
        debug_assert!(bits <= 32);
        if self.pos + bits as usize > self.len {
            return Err(Error::Eof);
        }
        let mut value = 0u32;
        for _ in 0..bits {
            let byte = self.data[self.pos >> 3];
            let bit = (byte >> (7 - (self.pos & 7))) & 1;
            value = (value << 1) | bit as u32;
            self.pos += 1;
        }
        Ok(value)
    }

    /// Reads `bits` and sign-extends the result.
    pub fn read_signed(&mut self, bits: u32) -> Result<i32> {
        let value = self.read(bits)?;
        Ok(sign_extend(value, bits))
    }

    pub fn read_bit(&mut self) -> Result<u8> {
        Ok(self.read(1)? as u8)
    }

    /// Zero-padded peek, mirroring the padding FFmpeg's bit reader relies on.
    pub fn peek(&self, bits: u32) -> u32 {
        debug_assert!(bits <= 32);
        let mut value = 0u32;
        for i in 0..bits as usize {
            let at = self.pos + i;
            let bit = if at < self.len {
                (self.data[at >> 3] >> (7 - (at & 7))) & 1
            } else {
                0
            };
            value = (value << 1) | bit as u32;
        }
        value
    }

    /// Moves forward; the structural checks after the block loop decide whether landing past
    /// the end is a length mismatch. This mirrors `skip_bits` on a padded packet.
    pub fn skip(&mut self, bits: usize) {
        self.pos = self.pos.saturating_add(bits);
    }

    pub fn skip_to_16(&mut self) {
        let pad = (16 - (self.pos & 15)) & 15;
        self.skip(pad);
    }
}

pub fn sign_extend(value: u32, bits: u32) -> i32 {
    if bits == 0 {
        return 0;
    }
    let shift = 32 - bits;
    ((value << shift) as i32) >> shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_msb_first_and_stops_at_end() {
        let mut gb = BitReader::new(&[0b1011_0010, 0x55]);
        assert_eq!(gb.read(3).unwrap(), 0b101);
        assert_eq!(gb.read(5).unwrap(), 0b1_0010);
        assert_eq!(gb.read(3).unwrap(), 0b010);
        assert_eq!(gb.read(5).unwrap(), 0b1_0101);
        assert!(gb.read(1).is_err());
    }

    #[test]
    fn signed_reads_extend() {
        let mut gb = BitReader::new(&[0b1110_0000]);
        assert_eq!(gb.read_signed(3).unwrap(), -1);
        assert_eq!(gb.read_signed(5).unwrap(), 0);
    }

    #[test]
    fn peek_pads_with_zeroes() {
        let gb = BitReader::new(&[0xff]);
        assert_eq!(gb.peek(9), 0x1fe);
    }
}
