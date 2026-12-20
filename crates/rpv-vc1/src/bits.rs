//! MSB-first bit reader with a hard bound on the input length.

use rpv_core::{Error, Result};

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    cache: u64,
    cache_bits: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            cache: 0,
            cache_bits: 0,
        }
    }

    /// Reader positioned at an arbitrary bit offset (used by VC-1 slices,
    /// whose headers do not start on a byte boundary).
    pub fn new_at(data: &'a [u8], bit_offset: usize) -> Result<Self> {
        if bit_offset > data.len() * 8 {
            return Err(Error::Invalid("vc1: bit offset past end".into()));
        }
        let mut reader = Self {
            data,
            pos: bit_offset / 8,
            cache: 0,
            cache_bits: 0,
        };
        let skip = (bit_offset % 8) as u32;
        if skip > 0 {
            reader.refill();
            reader.consume(skip);
        }
        Ok(reader)
    }

    /// Bits consumed so far.
    #[inline]
    pub fn bits_used(&self) -> usize {
        self.pos * 8 - self.cache_bits as usize
    }

    #[inline]
    pub fn bits_left(&self) -> usize {
        (self.data.len() - self.pos) * 8 + self.cache_bits as usize
    }

    #[inline]
    fn refill(&mut self) {
        if self.cache_bits <= 32 && self.pos + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
            ]);
            self.cache |= (word as u64) << (32 - self.cache_bits);
            self.pos += 4;
            self.cache_bits += 32;
        }
        while self.cache_bits <= 56 && self.pos < self.data.len() {
            self.cache |= (self.data[self.pos] as u64) << (56 - self.cache_bits);
            self.pos += 1;
            self.cache_bits += 8;
        }
    }

    /// Peek up to 32 MSB-aligned bits (zero-padded at LSB) and available bit count `<= 32`.
    #[inline]
    pub fn peek32(&mut self) -> (u32, usize) {
        if self.cache_bits < 32 && self.pos < self.data.len() {
            self.refill();
        }
        let avail = (self.cache_bits as usize).min(32);
        ((self.cache >> 32) as u32, avail)
    }

    /// Consume `n` cached bits (`n <= self.cache_bits`).
    #[inline]
    pub fn consume(&mut self, n: u32) {
        debug_assert!(n <= self.cache_bits);
        if n == 64 {
            self.cache = 0;
        } else {
            self.cache <<= n;
        }
        self.cache_bits -= n;
    }

    #[inline]
    pub fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(Error::Invalid("vc1: read > 32 bits".into()));
        }
        if self.cache_bits < n {
            if n as usize > self.bits_left() {
                return Err(Error::Invalid("vc1: bitstream ended".into()));
            }
            self.refill();
        }
        let value = (self.cache >> (64 - n)) as u32;
        self.consume(n);
        Ok(value)
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }
}
