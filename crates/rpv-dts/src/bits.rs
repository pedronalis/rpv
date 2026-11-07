//! Bounds-checked MSB-first bit reader.

use rpv_core::{Error, Result};

#[derive(Clone, Copy)]
pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn left(&self) -> i64 {
        (self.data.len() * 8) as i64 - self.pos as i64
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn total_bits(&self) -> usize {
        self.data.len() * 8
    }

    /// Number of zero bits before the next one bit, as used by Rice codes.
    pub fn unary(&mut self) -> Result<u32> {
        let mut count = 0u32;
        loop {
            if self.left() <= 0 {
                return Err(Error::Invalid("dts: unterminated unary code".into()));
            }
            if self.read(1)? != 0 {
                return Ok(count);
            }
            count += 1;
            if count > 1 << 24 {
                return Err(Error::Invalid("dts: unary code too long".into()));
            }
        }
    }

    pub fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 || self.left() < n as i64 {
            return Err(Error::Invalid("dts: bitstream exhausted".into()));
        }
        let mut value = 0u64;
        let mut need = n;
        while need > 0 {
            let byte = self.data[self.pos / 8];
            let offset = (self.pos % 8) as u32;
            let avail = 8 - offset;
            let take = avail.min(need);
            let chunk = (byte >> (avail - take)) & (((1u16 << take) - 1) as u8);
            value = (value << take) | chunk as u64;
            self.pos += take as usize;
            need -= take;
        }
        Ok(value as u32)
    }

    pub fn read_signed(&mut self, n: u32) -> Result<i32> {
        let v = self.read(n)?;
        if n == 0 {
            return Ok(0);
        }
        Ok(((v << (32 - n)) as i32) >> (32 - n))
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        if self.left() < n as i64 {
            return Err(Error::Invalid("dts: bitstream exhausted".into()));
        }
        self.pos += n;
        Ok(())
    }

    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() * 8 {
            return Err(Error::Invalid("dts: bitstream exhausted".into()));
        }
        self.pos = pos;
        Ok(())
    }

    pub fn align(&mut self, bits: usize) -> Result<()> {
        let rem = self.pos % bits;
        if rem != 0 {
            self.skip(bits - rem)?;
        }
        Ok(())
    }
}
