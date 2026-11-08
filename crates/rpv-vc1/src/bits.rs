//! MSB-first bit reader with a hard bound on the input length.

use rpv_core::{Error, Result};

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit: 0,
        }
    }

    /// Bits consumed so far.
    pub fn bits_used(&self) -> usize {
        self.pos * 8 + self.bit as usize
    }

    pub fn bits_left(&self) -> usize {
        (self.data.len() - self.pos) * 8 - self.bit as usize
    }

    pub fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if n as usize > self.bits_left() {
            return Err(Error::Invalid("vc1: bitstream ended".into()));
        }
        let mut value = 0u32;
        let mut left = n;
        while left > 0 {
            let byte = self.data[self.pos];
            let avail = 8 - self.bit;
            let take = avail.min(left);
            let shift = avail - take;
            value = (value << take) | ((byte >> shift) as u32 & ((1 << take) - 1));
            self.bit += take;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
            left -= take;
        }
        Ok(value)
    }

    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }

    /// Discard `n` bits.
    pub fn skip(&mut self, n: usize) -> Result<()> {
        if n > self.bits_left() {
            return Err(Error::Invalid("vc1: bitstream ended".into()));
        }
        let byte = n / 8;
        let bit = n % 8;
        self.pos += byte;
        if bit > 0 {
            self.read(bit as u32)?;
        }
        Ok(())
    }

}
