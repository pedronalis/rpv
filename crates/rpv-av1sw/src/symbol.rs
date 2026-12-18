//! Symbol decoder (AV1 specification section 8.2).
use crate::simd;
use rpv_core::{Error, Result};

pub struct SymbolDecoder<'a> {
    data: &'a [u8],
    /// Next unread byte index in `data`.
    byte_pos: usize,
    /// Pending bitstream bits aligned to the MSB of a 64-bit reservoir.
    bit_buf: u64,
    /// Number of valid bits currently sitting at the top of `bit_buf`.
    bits_left: u32,
    value: u32,
    range: u32,
    max_bits: i64,
    pub disable_update: bool,
}

impl<'a> SymbolDecoder<'a> {
    pub fn new(data: &'a [u8], disable_update: bool) -> Result<Self> {
        if data.is_empty() {
            return Err(Error::Invalid("empty AV1 tile".into()));
        }
        let mut d = Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bits_left: 0,
            value: 0,
            range: 1 << 15,
            max_bits: 8 * data.len() as i64 - 15,
            disable_update,
        };
        let num = (data.len() * 8).min(15) as u32;
        let buf = d.bits(num);
        let padded = buf << (15 - num);
        d.value = ((1 << 15) - 1) ^ padded;
        Ok(d)
    }

    #[cold]
    fn refill(&mut self) {
        if self.bits_left <= 32 && self.byte_pos + 4 <= self.data.len() {
            let v = u32::from_be_bytes(
                self.data[self.byte_pos..self.byte_pos + 4]
                    .try_into()
                    .unwrap(),
            );
            self.bit_buf |= u64::from(v) << (32 - self.bits_left);
            self.bits_left += 32;
            self.byte_pos += 4;
        }
        while self.bits_left <= 56 && self.byte_pos < self.data.len() {
            self.bit_buf |= u64::from(self.data[self.byte_pos]) << (56 - self.bits_left);
            self.bits_left += 8;
            self.byte_pos += 1;
        }
    }

    #[inline(always)]
    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.bits_left < n {
            self.refill();
        }
        let v = (self.bit_buf >> (64 - n)) as u32;
        self.bit_buf <<= n;
        self.bits_left = self.bits_left.saturating_sub(n);
        v
    }

    /// Bits consumed past the end of the tile (padding); conformance requires
    /// this to stay within 14 bits at exit.
    pub fn overrun(&self) -> bool {
        self.max_bits < -14
    }

    #[inline]
    pub fn symbol(&mut self, cdf: &mut [u16]) -> usize {
        let n = cdf.len() - 1;
        let mut cur = self.range;
        let mut symbol = usize::MAX;
        let mut prev;
        let range_hi = self.range >> 8;
        loop {
            symbol = symbol.wrapping_add(1);
            prev = cur;
            let f = (1u32 << 15) - cdf[symbol] as u32;
            cur = ((range_hi * (f >> 6)) >> 1) + 4 * (n - symbol - 1) as u32;
            if self.value >= cur {
                break;
            }
        }
        self.range = prev - cur;
        self.value -= cur;
        let bits = self.range.leading_zeros() - 16;
        self.range <<= bits;
        let num = (bits as i64).min(self.max_bits.max(0)) as u32;
        let new = self.bits(num);
        let padded = new << (bits - num);
        self.value = padded ^ (((self.value + 1) << bits) - 1);
        self.max_bits -= bits as i64;
        if !self.disable_update {
            let count = cdf[n];
            let rate = 3
                + (count > 15) as u32
                + (count > 31) as u32
                + (31 - (n as u32).leading_zeros()).min(2);
            simd::update_cdf(cdf, symbol, rate);
            cdf[n] += (count < 32) as u16;
        }
        symbol
    }

    #[inline]
    pub fn bool(&mut self) -> bool {
        let mid = ((self.range >> 8) << 7) + 4;
        let v = if self.value >= mid {
            self.range -= mid;
            self.value -= mid;
            false
        } else {
            self.range = mid;
            true
        };
        let bits = self.range.leading_zeros() - 16;
        self.range <<= bits;
        let num = (bits as i64).min(self.max_bits.max(0)) as u32;
        let new = self.bits(num);
        let padded = new << (bits - num);
        self.value = padded ^ (((self.value + 1) << bits) - 1);
        self.max_bits -= bits as i64;
        v
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        let mut x = 0;
        for _ in 0..n {
            x = (x << 1) | self.bool() as u32;
        }
        x
    }

    /// NS(n): non-symmetric unsigned value coded with booleans.
    pub fn ns(&mut self, n: u32) -> u32 {
        let mut w = 0;
        let mut x = n;
        while x != 0 {
            x >>= 1;
            w += 1;
        }
        let m = (1 << w) - n;
        let v = self.literal(w - 1);
        if v < m {
            return v;
        }
        let extra = self.literal(1);
        (v << 1) - m + extra
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RefSymbolDecoder<'a> {
        data: &'a [u8],
        pos: usize,
        value: u32,
        range: u32,
        max_bits: i64,
        disable_update: bool,
    }

    impl<'a> RefSymbolDecoder<'a> {
        fn new(data: &'a [u8], disable_update: bool) -> Self {
            let mut d = Self {
                data,
                pos: 0,
                value: 0,
                range: 1 << 15,
                max_bits: 8 * data.len() as i64 - 15,
                disable_update,
            };
            let num = (data.len() * 8).min(15) as u32;
            let buf = d.bits(num);
            d.value = ((1 << 15) - 1) ^ (buf << (15 - num));
            d
        }
        fn bits(&mut self, n: u32) -> u32 {
            let mut v = 0;
            for _ in 0..n {
                let b = self.data.get(self.pos >> 3).copied().unwrap_or(0);
                v = (v << 1) | ((b >> (7 - (self.pos & 7))) & 1) as u32;
                self.pos += 1;
            }
            v
        }
        fn symbol(&mut self, cdf: &mut [u16]) -> usize {
            let n = cdf.len() - 1;
            let mut cur = self.range;
            let mut symbol = usize::MAX;
            let mut prev;
            loop {
                symbol = symbol.wrapping_add(1);
                prev = cur;
                let f = (1u32 << 15) - cdf[symbol] as u32;
                cur = ((self.range >> 8) * (f >> 6)) >> 1;
                cur += 4 * (n - symbol - 1) as u32;
                if self.value >= cur {
                    break;
                }
            }
            self.range = prev - cur;
            self.value -= cur;
            let bits = 15 - (31 - self.range.leading_zeros());
            self.range <<= bits;
            let num = (bits as i64).min(self.max_bits.max(0)) as u32;
            let new = self.bits(num);
            self.value = (new << (bits - num)) ^ (((self.value + 1) << bits) - 1);
            self.max_bits -= bits as i64;
            if !self.disable_update {
                let count = cdf[n];
                let rate = 3
                    + (count > 15) as u32
                    + (count > 31) as u32
                    + (31 - (n as u32).leading_zeros()).min(2);
                let mut tmp = 0u32;
                for i in 0..n - 1 {
                    if i == symbol {
                        tmp = 1 << 15;
                    }
                    let c = cdf[i] as u32;
                    if tmp < c {
                        cdf[i] -= ((c - tmp) >> rate) as u16;
                    } else {
                        cdf[i] += ((tmp - c) >> rate) as u16;
                    }
                }
                cdf[n] += (count < 32) as u16;
            }
            symbol
        }
        fn bool(&mut self) -> bool {
            let mut cdf = [1 << 14, 1 << 15, 0];
            let save = self.disable_update;
            self.disable_update = true;
            let v = self.symbol(&mut cdf);
            self.disable_update = save;
            v == 1
        }
    }

    #[test]
    fn booleans_of_an_all_zero_buffer_decode_without_overrun() {
        let data = [0u8; 4];
        let mut d = SymbolDecoder::new(&data, false).unwrap();
        for _ in 0..8 {
            d.bool();
        }
        assert!(!d.overrun());
    }

    #[test]
    fn symbol_and_bool_reservoir_match_reference_bit_for_bit() {
        let data: Vec<u8> = (0..257).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        for &slice_len in &[1usize, 2, 7, 64, 257] {
            let slice = &data[..slice_len];
            let mut fast = SymbolDecoder::new(slice, false).unwrap();
            let mut refd = RefSymbolDecoder::new(slice, false);
            let mut cdf_a = [
                2048u16, 4096, 8192, 12000, 16384, 20000, 24000, 28000, 30000, 31500, 32768, 0,
            ];
            let mut cdf_b = cdf_a;
            for step in 0..80 {
                if step % 3 == 0 {
                    assert_eq!(fast.bool(), refd.bool(), "bool step={step} len={slice_len}");
                } else {
                    assert_eq!(
                        fast.symbol(&mut cdf_a),
                        refd.symbol(&mut cdf_b),
                        "sym step={step} len={slice_len}"
                    );
                    assert_eq!(cdf_a, cdf_b);
                }
                assert_eq!(fast.overrun(), refd.max_bits < -14);
            }
        }
    }
}
