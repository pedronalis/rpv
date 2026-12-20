//! VP9 boolean range decoder (specification section 9.2).
use rpv_core::{Error, Result};

pub(crate) struct RangeDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    high: u32,
    bits: i32,
    value: u64,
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
            value: 0,
            end_reached: 0,
        };
        let mut code = 0u64;
        for _ in 0..3 {
            code = (code << 8) | u64::from(d.next_byte());
        }
        d.value = code << 32;
        if d.pos + 4 <= d.data.len() {
            let chunk = u32::from_be_bytes([
                d.data[d.pos],
                d.data[d.pos + 1],
                d.data[d.pos + 2],
                d.data[d.pos + 3],
            ]);
            d.value |= u64::from(chunk);
            d.pos += 4;
            d.bits = -48;
        } else if d.pos < d.data.len() {
            let word = d.next_u16();
            d.value |= u64::from(word) << 16;
            d.bits = -32;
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

    #[cold]
    fn refill(&mut self) {
        if self.pos + 4 <= self.data.len() {
            let chunk = u32::from_be_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
            ]);
            self.value |= u64::from(chunk) << (16 + self.bits);
            self.pos += 4;
            self.bits -= 32;
        } else if self.pos < self.data.len() {
            let word = self.next_u16();
            self.value |= u64::from(word) << (32 + self.bits);
            self.bits -= 16;
        }
    }

    #[inline]
    fn renorm(&mut self) {
        let shift = norm_shift(self.high);
        self.high <<= shift;
        self.value <<= shift;
        self.bits += shift as i32;
        if self.bits >= 0 && self.pos < self.data.len() {
            self.refill();
        }
    }

    #[inline]
    pub(crate) fn bit(&mut self, prob: u8) -> bool {
        self.renorm();
        let low = 1 + (((self.high - 1) * u32::from(prob)) >> 8);
        let low_shift = u64::from(low) << 48;
        if self.value >= low_shift {
            self.high -= low;
            self.value -= low_shift;
            true
        } else {
            self.high = low;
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

    #[inline]
    pub(crate) fn tree(&mut self, tree: &[[i8; 2]], probs: &[u8]) -> u8 {
        let mut i = 0usize;
        loop {
            let b = self.bit(probs[i]);
            let next = tree[i][usize::from(b)];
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

#[cfg(test)]
mod tests {
    use super::*;

    struct RefRange<'a> {
        data: &'a [u8],
        pos: usize,
        high: u32,
        bits: i32,
        code: u32,
        end_reached: u32,
    }

    impl<'a> RefRange<'a> {
        fn new(data: &'a [u8]) -> Self {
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
            d
        }
        fn next_byte(&mut self) -> u8 {
            if self.pos < self.data.len() {
                let v = self.data[self.pos];
                self.pos += 1;
                v
            } else {
                0
            }
        }
        fn bit(&mut self, prob: u8) -> bool {
            let shift = self.high.leading_zeros() - 24;
            self.high <<= shift;
            self.code <<= shift;
            self.bits += shift as i32;
            if self.bits >= 0 && self.pos < self.data.len() {
                let w = (u32::from(self.next_byte()) << 8) | u32::from(self.next_byte());
                self.code |= w << self.bits;
                self.bits -= 16;
            }
            let low = 1 + (((self.high - 1) * u32::from(prob)) >> 8);
            let low_shift = low << 16;
            if self.code >= low_shift {
                self.high -= low;
                self.code -= low_shift;
                true
            } else {
                self.high = low;
                false
            }
        }
        fn at_end(&mut self) -> bool {
            if self.pos >= self.data.len() && self.bits >= 0 {
                self.end_reached += 1;
            }
            self.end_reached > 10
        }
    }

    #[test]
    fn u64_range_decoder_matches_u32_reference_for_all_lengths() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for len in 1usize..=20 {
            let mut data = vec![0u8; len];
            for b in &mut data {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                *b = (seed >> 56) as u8;
            }
            let mut fast = RangeDecoder::new(&data).unwrap();
            let mut reference = RefRange::new(&data);
            for step in 0..240 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let prob = ((seed >> 48) as u8).max(1);
                assert_eq!(fast.bit(prob), reference.bit(prob), "len={len} step={step}");
                assert_eq!(
                    fast.at_end(),
                    reference.at_end(),
                    "at_end len={len} step={step}"
                );
            }
        }
    }
}
