//! MSB-first bit reader for AAC raw data blocks.

use rpv_core::{Error, Result};

#[derive(Clone)]
pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    /// Exclusive bit limit, used to bound extension payloads.
    limit: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            limit: data.len() * 8,
        }
    }

    /// A reader over the next `n` bits of this reader, without consuming them.
    pub fn sub(&self, n: usize) -> Self {
        let limit = self.pos.saturating_add(n).min(self.limit);
        Self {
            data: self.data,
            pos: self.pos,
            limit,
        }
    }

    pub fn bit_pos(&self) -> usize {
        self.pos
    }

    pub fn bits_left(&self) -> isize {
        self.limit as isize - self.pos as isize
    }

    #[inline]
    pub fn read(&mut self, n: u32) -> Result<u32> {
        debug_assert!(n <= 32);
        if self.pos + n as usize > self.limit {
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
        if self.pos >= self.limit {
            return Err(Error::Invalid("aac: bitstream overread".into()));
        }
        let byte = self.data[self.pos >> 3];
        let value = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(value != 0)
    }

    /// Peeks up to 9 bits without consuming them. `None` when fewer bits remain.
    #[inline]
    pub fn peek9(&self) -> Option<u32> {
        let shift = self.pos & 7;
        let count = (shift + 9).div_ceil(8);
        if self.pos + 9 > self.limit {
            return None;
        }
        let byte = self.pos >> 3;
        let mut value = 0u32;
        for index in 0..count {
            value = (value << 8) | self.data[byte + index] as u32;
        }
        Some((value >> (count * 8 - shift - 9)) & 0x1ff)
    }

    /// Byte slice starting at the current bit position (diagnostics only).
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
