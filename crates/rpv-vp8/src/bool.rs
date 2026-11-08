//! VP8 boolean arithmetic decoder (RFC 6386 section 7).
use rpv_core::{Error, Result};

pub(crate) struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    count: i32,
}

impl<'a> BoolDecoder<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self> {
        if data.len() < 2 {
            return Err(Error::Invalid("VP8 boolean partition too short".into()));
        }
        let value = (u32::from(data[0]) << 8) | u32::from(data[1]);
        Ok(Self {
            data,
            pos: 2,
            value,
            range: 255,
            count: 0,
        })
    }

    /// Reads one boolean whose zero probability is `prob` (1..=255).
    #[inline]
    pub(crate) fn read(&mut self, prob: u8) -> bool {
        let prob = u32::from(prob);
        let split = 1 + (((self.range - 1) * prob) >> 8);
        let bit = if self.value >= split << 8 {
            self.range -= split;
            self.value -= split << 8;
            true
        } else {
            self.range = split;
            false
        };
        while self.range < 128 {
            self.range <<= 1;
            self.value <<= 1;
            self.count += 1;
            if self.count == 8 {
                self.count = 0;
                if self.pos < self.data.len() {
                    self.value |= u32::from(self.data[self.pos]);
                    self.pos += 1;
                }
            }
        }
        bit
    }

    /// Reads `n` literal bits, most significant first (RFC 6386 `bool_get_uint`).
    pub(crate) fn read_uint(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read(128));
        }
        v
    }

    /// Reads a present flag followed by a magnitude and sign, as VP8 does for deltas.
    pub(crate) fn maybe_int(&mut self, bits: u32) -> i32 {
        if !self.read(128) {
            return 0;
        }
        let mut v = self.read_uint(bits) as i32;
        if self.read(128) {
            v = -v;
        }
        v
    }

    pub(crate) fn read_tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut i = 0usize;
        loop {
            let b = self.read(probs[i >> 1]);
            let next = tree[i + usize::from(b)];
            if next > 0 {
                i = next as usize;
            } else {
                return (-next) as u8;
            }
        }
    }
}
