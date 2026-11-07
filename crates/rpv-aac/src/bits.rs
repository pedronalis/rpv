//! MSB-first bit reader for AAC raw data blocks.

use rpv_core::{Error, Result};

#[derive(Clone)]
pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn bits_left(&self) -> isize {
        (self.data.len() * 8) as isize - self.pos as isize
    }

    #[inline]
    pub fn read(&mut self, n: u32) -> Result<u32> {
        debug_assert!(n <= 32);
        if self.pos + n as usize > self.data.len() * 8 {
            return Err(Error::Invalid("aac: bitstream overread".into()));
        }
        let mut value = 0u32;
        let mut left = n as usize;
        while left > 0 {
            let byte = self.data[self.pos / 8] as u32;
            let bit = self.pos % 8;
            let take = (8 - bit).min(left);
            let shift = 8 - bit - take;
            value = (value << take) | ((byte >> shift) & ((1u32 << take) - 1));
            self.pos += take;
            left -= take;
        }
        Ok(value)
    }

    /// Look at the next `n` bits without consuming them.
    pub fn peek(&mut self, n: u32) -> Result<u32> {
        let saved = self.pos;
        let value = self.read(n);
        self.pos = saved;
        value
    }

    #[inline]
    pub fn bit(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if self.bits_left() < n as isize {
            return Err(Error::Invalid("aac: bitstream overread".into()));
        }
        self.pos += n;
        Ok(())
    }

    /// Align to an absolute byte position counted from the start of the buffer.
    pub fn align(&mut self, reference: usize) -> Result<()> {
        let rem = (self.pos - reference) & 7;
        if rem != 0 {
            self.skip(8 - rem)?;
        }
        Ok(())
    }
}
