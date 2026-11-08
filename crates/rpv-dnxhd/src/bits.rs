//! Bounds-checked big-endian bit reader for the VC-3 entropy slices.

use rpv_core::{Error, Result};

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    #[inline]
    fn bit_at(&self, at: usize) -> Result<u32> {
        let byte = *self
            .data
            .get(at / 8)
            .ok_or_else(|| Error::Invalid("dnxhd entropy slice truncated".into()))?;
        Ok(u32::from(byte >> (7 - at % 8)) & 1)
    }

    #[inline]
    pub(crate) fn read_bit(&mut self) -> Result<u32> {
        let value = self.bit_at(self.bit)?;
        self.bit += 1;
        Ok(value)
    }

    /// Reads up to 32 bits, most significant first.
    pub(crate) fn read(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(Error::Invalid("dnxhd bit count".into()));
        }
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.read_bit()?;
        }
        Ok(value)
    }

    /// MPEG-1 DC style value: the leading bit says the sign, the remaining
    /// bits carry the magnitude with the positive half starting at 2^(n-1).
    pub(crate) fn xbits(&mut self, count: u32) -> Result<i32> {
        let value = self.read(count)? as i32;
        let sign = 1i32 << (count - 1);
        Ok(if value & sign != 0 {
            value
        } else {
            value - (1i32 << count) + 1
        })
    }
}
