//! MSB-first bit reader for AC-3/E-AC-3 syntax elements.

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

    pub fn bits_left(&self) -> usize {
        self.data.len() * 8 - self.pos
    }

    #[inline]
    pub fn read(&mut self, n: u32) -> Result<u32> {
        if n > 32 {
            return Err(Error::Invalid("ac3: read wider than 32 bits".into()));
        }
        if self.pos + n as usize > self.data.len() * 8 {
            return Err(Error::Invalid("ac3: bitstream overread".into()));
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

    pub fn peek(&mut self, n: u32) -> Result<u32> {
        let saved = self.pos;
        let value = self.read(n);
        self.pos = saved;
        value
    }

    #[inline]
    pub fn read_signed(&mut self, n: u32) -> Result<i32> {
        let value = self.read(n)? as i64;
        let sign = 1i64 << (n - 1);
        Ok(if value & sign != 0 {
            value - 2 * sign
        } else {
            value
        } as i32)
    }

    #[inline]
    pub fn bit(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if n > self.bits_left() {
            return Err(Error::Invalid("ac3: bitstream overread".into()));
        }
        self.pos += n;
        Ok(())
    }
}
