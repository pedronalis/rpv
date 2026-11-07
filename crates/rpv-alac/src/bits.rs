//! MSB-first bit reader shared by the ALAC frame parser.

use rpv_core::{Error, Result};

pub struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
    cache: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            cache: 0,
            bits: 0,
        }
    }

    pub fn left(&self) -> usize {
        self.bits as usize + (self.data.len() - self.position) * 8
    }

    fn fill(&mut self) {
        while self.bits <= 56 && self.position < self.data.len() {
            self.cache = (self.cache << 8) | self.data[self.position] as u64;
            self.position += 1;
            self.bits += 8;
        }
    }

    pub fn read(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(Error::Invalid("ALAC bit count above 32".into()));
        }
        self.fill();
        if self.bits < count {
            return Err(Error::Eof);
        }
        let shift = self.bits - count;
        let mask = if count == 32 {
            u32::MAX as u64
        } else {
            (1u64 << count) - 1
        };
        let value = ((self.cache >> shift) & mask) as u32;
        self.bits -= count;
        Ok(value)
    }

    pub fn show(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(Error::Invalid("ALAC bit count above 32".into()));
        }
        self.fill();
        if self.bits < count {
            return Err(Error::Eof);
        }
        let shift = self.bits - count;
        let mask = if count == 32 {
            u32::MAX as u64
        } else {
            (1u64 << count) - 1
        };
        Ok(((self.cache >> shift) & mask) as u32)
    }

    pub fn skip(&mut self, count: u32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        self.fill();
        if self.bits < count {
            return Err(Error::Eof);
        }
        self.bits -= count;
        Ok(())
    }

    pub fn read_signed(&mut self, count: u32) -> Result<i32> {
        let value = self.read(count)?;
        Ok(if count == 0 {
            0
        } else if count >= 32 {
            value as i32
        } else {
            sign_extend(value as i32, count)
        })
    }

    /// Counts one-bits until the first zero or `max` bits, consuming the zero when seen.
    pub fn unary_ones(&mut self, max: u32) -> Result<u32> {
        for index in 0..max {
            if self.read(1)? == 0 {
                return Ok(index);
            }
        }
        Ok(max)
    }
}

pub fn sign_extend(value: i32, bits: u32) -> i32 {
    if bits >= 32 {
        value
    } else {
        (value << (32 - bits)) >> (32 - bits)
    }
}
