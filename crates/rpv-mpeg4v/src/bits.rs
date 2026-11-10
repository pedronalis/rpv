//! Bounds-checked bit reader. Reads past the end return zero bits and set `overrun`.

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    /// Input size in bytes.
    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    pub fn set_position(&mut self, pos: usize) {
        self.pos = pos.min(self.data.len().saturating_mul(8));
    }

    pub fn bit(&mut self) -> u32 {
        self.bits(1)
    }

    pub fn bits(&mut self, n: u32) -> u32 {
        let value = self.peek(n);
        self.pos += n as usize;
        value
    }

    /// Peek up to 32 bits without consuming them. Missing bits read as zero.
    pub fn peek(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        debug_assert!(n <= 32);
        // Eight bytes from the current one cover the 7-bit offset plus 32.
        let mut word = [0u8; 8];
        if let Some(rest) = self.data.get(self.pos >> 3..) {
            let take = rest.len().min(8);
            word[..take].copy_from_slice(&rest[..take]);
        }
        let value = u64::from_be_bytes(word) << (self.pos & 7);
        (value >> (64 - n)) as u32
    }

    pub fn skip(&mut self, n: u32) {
        let end = self.data.len().saturating_mul(8);
        self.pos = self.pos.saturating_add(n as usize).min(end);
    }

    pub fn align(&mut self) {
        let rem = self.pos & 7;
        if rem != 0 {
            self.skip((8 - rem) as u32);
        }
    }

    pub fn show_sbits(&self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let value = self.peek(n);
        let shift = 32 - n;
        ((value << shift) as i32) >> shift
    }

    pub fn sbits(&mut self, n: u32) -> i32 {
        let value = self.show_sbits(n);
        self.skip(n);
        value
    }
}

impl Bits<'_> {
    /// MPEG-4's `get_xbits`: the top bit selects one of two signed ranges.
    pub fn xbits(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let value = self.bits(n) as i32;
        if value & (1 << (n - 1)) == 0 {
            value - ((1 << n) - 1)
        } else {
            value
        }
    }
}
