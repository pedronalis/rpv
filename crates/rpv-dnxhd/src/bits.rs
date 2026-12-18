use rpv_core::{Error, Result};

/// Fast MSB-first `u64`-cached bitstream reader for VC-3 / DNxHD.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    byte_pos: usize,
    cache: u64,
    bits_in_cache: u32,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut bits = Self {
            data,
            byte_pos: 0,
            cache: 0,
            bits_in_cache: 0,
        };
        bits.refill();
        bits
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.bits_in_cache < 32 && self.byte_pos + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[self.byte_pos],
                self.data[self.byte_pos + 1],
                self.data[self.byte_pos + 2],
                self.data[self.byte_pos + 3],
            ]);
            self.cache |= u64::from(word) << (32 - self.bits_in_cache);
            self.byte_pos += 4;
            self.bits_in_cache += 32;
            return;
        }
        while self.bits_in_cache <= 56 && self.byte_pos < self.data.len() {
            self.cache |= u64::from(self.data[self.byte_pos]) << (56 - self.bits_in_cache);
            self.byte_pos += 1;
            self.bits_in_cache += 8;
        }
    }

    #[inline(always)]
    pub(crate) fn peek9(&mut self) -> (u32, u32) {
        if self.bits_in_cache < 9 {
            self.refill();
        }
        ((self.cache >> 55) as u32, self.bits_in_cache.min(9))
    }

    #[inline(always)]
    pub(crate) fn consume_cached(&mut self, count: u32) {
        debug_assert!(count > 0 && count <= self.bits_in_cache);
        self.cache <<= count;
        self.bits_in_cache -= count;
    }

    #[inline(always)]
    pub(crate) fn read_bit(&mut self) -> Result<u32> {
        if self.bits_in_cache == 0 {
            self.refill();
            if self.bits_in_cache == 0 {
                return Err(Error::Invalid("dnxhd truncated bitstream".into()));
            }
        }
        let bit = (self.cache >> 63) as u32;
        self.cache <<= 1;
        self.bits_in_cache -= 1;
        Ok(bit)
    }

    #[inline(always)]
    pub(crate) fn read(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(Error::Invalid("dnxhd bit count".into()));
        }
        if self.bits_in_cache < count {
            self.refill();
            if self.bits_in_cache < count {
                return Err(Error::Invalid("dnxhd truncated bitstream".into()));
            }
        }
        let value = (self.cache >> (64 - count)) as u32;
        self.cache <<= count;
        self.bits_in_cache -= count;
        Ok(value)
    }

    #[inline(always)]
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
