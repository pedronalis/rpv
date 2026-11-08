//! VP9 boolean range decoder (specification section 9.2).
use rpv_core::{Error, Result};

pub(crate) struct RangeDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    high: u32,
    bits: i32,
    code: u32,
    end_reached: u32,
}

#[inline]
fn norm_shift(high: u32) -> u32 {
    high.leading_zeros() - 24
}

impl<'a> RangeDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self> {
        if data.is_empty() {
            return Err(Error::Invalid("VP9 empty tile".into()));
        }
        let mut d = Self {
            data,
            pos: 0,
            high: 255,
            bits: -16,
            code: 0,
            end_reached: 0,
        };
        for _ in 0..3 {
            d.code = (d.code << 8) | u32::from(d.next_byte());
        }
        Ok(d)
    }

    #[inline]
    fn next_byte(&mut self) -> u8 {
        if self.pos < self.data.len() {
            let v = self.data[self.pos];
            self.pos += 1;
            v
        } else {
            0
        }
    }

    #[inline]
    fn next_u16(&mut self) -> u32 {
        (u32::from(self.next_byte()) << 8) | u32::from(self.next_byte())
    }

    #[inline]
    fn renorm(&mut self) -> u32 {
        let shift = norm_shift(self.high);
        self.high <<= shift;
        self.code <<= shift;
        self.bits += shift as i32;
        if self.bits >= 0 && self.pos < self.data.len() {
            self.code |= self.next_u16() << self.bits;
            self.bits -= 16;
        }
        self.code
    }

    #[inline]
    pub(crate) fn bit(&mut self, prob: u8) -> bool {
        let code = self.renorm();
        let low = 1 + (((self.high - 1) * u32::from(prob)) >> 8);
        let low_shift = low << 16;
        if code >= low_shift {
            self.high -= low;
            self.code = code - low_shift;
            true
        } else {
            self.high = low;
            self.code = code;
            false
        }
    }

    #[inline]
    pub(crate) fn uint(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.bit(128));
        }
        v
    }

    pub(crate) fn tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut i = 0usize;
        loop {
            let b = self.bit(probs[i]);
            let next = tree[i * 2 + usize::from(b)];
            if next > 0 {
                i = next as usize;
            } else {
                return (-next) as u8;
            }
        }
    }

    pub(crate) fn at_end(&mut self) -> bool {
        if self.pos >= self.data.len() && self.bits >= 0 {
            self.end_reached += 1;
        }
        self.end_reached > 10
    }
}
