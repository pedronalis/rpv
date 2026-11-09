//! Symbol decoder (AV1 specification section 8.2).
use rpv_core::{Error, Result};

pub struct SymbolDecoder<'a> {
    data: &'a [u8],
    /// Next unread bit position in `data`.
    pos: usize,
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
            pos: 0,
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

    fn bits(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos >> 3).copied().unwrap_or(0);
            v = (v << 1) | ((byte >> (7 - (self.pos & 7))) & 1) as u32;
            self.pos += 1;
        }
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
        let padded = new << (bits - num);
        self.value = padded ^ (((self.value + 1) << bits) - 1);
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

    #[inline]
    pub fn bool(&mut self) -> bool {
        let mut cdf = [1 << 14, 1 << 15, 0];
        let save = self.disable_update;
        self.disable_update = true;
        let v = self.symbol(&mut cdf);
        self.disable_update = save;
        v == 1
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        let mut x = 0;
        for _ in 0..n {
            x = 2 * x + self.bool() as u32;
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
    #[test]
    fn booleans_of_an_all_zero_buffer_decode_without_overrun() {
        let data = [0u8; 4];
        let mut d = SymbolDecoder::new(&data, false).unwrap();
        for _ in 0..8 {
            d.bool();
        }
        assert!(!d.overrun());
    }
}
