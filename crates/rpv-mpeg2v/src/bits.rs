//! Bounded bit reader for MPEG-1/2 start-code streams.

pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn at(data: &'a [u8], byte: usize) -> Self {
        Self {
            data,
            pos: byte * 8,
        }
    }

    pub fn bit_pos(&self) -> usize {
        self.pos
    }

    pub fn byte_pos(&self) -> usize {
        self.pos / 8
    }

    pub fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }

    pub fn bits_left(&self) -> usize {
        self.data.len() * 8 - self.pos
    }

    pub fn skip(&mut self, n: usize) -> Option<()> {
        if self.bits_left() < n {
            return None;
        }
        self.pos += n;
        Some(())
    }

    pub fn read(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.bits_left() < n {
            return None;
        }
        if n == 0 {
            return Some(0);
        }
        let offset = self.pos & 7;
        let byte = self.pos >> 3;
        if n + offset <= 32 && byte + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[byte],
                self.data[byte + 1],
                self.data[byte + 2],
                self.data[byte + 3],
            ]);
            self.pos += n;
            return Some((word << offset) >> (32 - n));
        }
        let mut value = 0u32;
        let mut left = n;
        while left > 0 {
            let byte = self.pos >> 3;
            let offset = self.pos & 7;
            let take = (8 - offset).min(left);
            let shift = 8 - offset - take;
            let mask = ((1u16 << take) - 1) as u8;
            value = (value << take) | u32::from((self.data[byte] >> shift) & mask);
            self.pos += take;
            left -= take;
        }
        Some(value)
    }

    pub fn read_bit(&mut self) -> Option<u32> {
        self.read(1)
    }

    pub fn peek(&self, n: usize) -> u32 {
        let n = n.min(32);
        if n == 0 {
            return 0;
        }
        let offset = self.pos & 7;
        let byte = self.pos >> 3;
        if n + offset <= 32 && byte + 4 <= self.data.len() {
            let word = u32::from_be_bytes([
                self.data[byte],
                self.data[byte + 1],
                self.data[byte + 2],
                self.data[byte + 3],
            ]);
            return (word << offset) >> (32 - n);
        }
        let mut value = 0u32;
        let mut pos = self.pos;
        let mut left = n.min(32);
        while left > 0 {
            let byte = pos >> 3;
            if byte >= self.data.len() {
                value <<= left;
                break;
            }
            let offset = pos & 7;
            let take = (8 - offset).min(left);
            let shift = 8 - offset - take;
            let mask = ((1u16 << take) - 1) as u8;
            value = (value << take) | u32::from((self.data[byte] >> shift) & mask);
            pos += take;
            left -= take;
        }
        value
    }

    /// Two's-complement sign extension, as used by escape coefficient levels.
    pub fn read_signed(&mut self, n: usize) -> Option<i32> {
        if n == 0 {
            return Some(0);
        }
        let value = self.read(n)? as i32;
        let half = 1i32 << (n - 1);
        Some(if value >= half {
            value - (1i32 << n)
        } else {
            value
        })
    }

    /// The MPEG differential code used by DC coefficients: the value range is split so
    /// that the most negative code is `-2^n + 1`.
    pub fn read_xbits(&mut self, n: usize) -> Option<i32> {
        if n == 0 {
            return Some(0);
        }
        let value = self.read(n)? as i32;
        let half = 1i32 << (n - 1);
        Some(if value < half {
            value - (1i32 << n) + 1
        } else {
            value
        })
    }

    /// Reads `1`-terminated extra data: each leading one bit is followed by eight data bits.
    pub fn skip_one_stop_bytes(&mut self) -> Option<()> {
        while self.read_bit()? != 0 {
            self.skip(8)?;
        }
        Some(())
    }
}

/// Finds the next byte-aligned `00 00 01` start code at or after `from`, returning its offset
/// and the byte after the prefix.
pub fn find_start_code(data: &[u8], from: usize) -> Option<(usize, u8)> {
    let mut i = from;
    while i + 3 < data.len() {
        let rel = data[i..data.len() - 3].iter().position(|&b| b == 0)?;
        i += rel;
        if data[i + 1] == 0 && data[i + 2] == 1 {
            return Some((i, data[i + 3]));
        }
        i += 1;
    }
    None
}
