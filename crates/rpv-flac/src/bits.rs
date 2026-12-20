//! Big-endian bit reader plus the two CRCs and the UTF-8-like frame number used by FLAC.

use rpv_core::{Error, Result};

/// Upper bound for a Rice quotient. Valid streams stay far below it; the cap keeps a hostile
/// unary run from spending quadratic time or overflowing the sample math.
const MAX_UNARY: u64 = 1 << 34;

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub(crate) fn position(&self) -> usize {
        self.bit
    }

    fn remaining(&self) -> usize {
        self.data.len() * 8 - self.bit
    }

    #[inline]
    pub(crate) fn read(&mut self, count: u32) -> Result<u64> {
        if count > 64 || count as usize > self.remaining() {
            return Err(Error::Invalid("truncated FLAC frame".into()));
        }
        if count == 0 {
            return Ok(0);
        }
        let byte_idx = self.bit >> 3;
        let bit_off = self.bit & 7;
        if self.data.len() - byte_idx >= 8 && bit_off + count as usize <= 64 {
            let word = u64::from_be_bytes(self.data[byte_idx..byte_idx + 8].try_into().unwrap());
            self.bit += count as usize;
            return Ok((word << bit_off) >> (64 - count));
        }
        let mut value = 0u64;
        let mut left = count as usize;
        while left > 0 {
            let byte = self.data[self.bit / 8];
            let offset = self.bit % 8;
            let take = (8 - offset).min(left);
            let shift = 8 - offset - take;
            let part = (byte >> shift) & ((1u16 << take) - 1) as u8;
            value = (value << take) | part as u64;
            self.bit += take;
            left -= take;
        }
        Ok(value)
    }

    /// Reads a two's-complement sample of `count` bits (up to 33 in a FLAC side channel).
    pub(crate) fn read_signed(&mut self, count: u32) -> Result<i64> {
        if count == 0 {
            return Ok(0);
        }
        let value = self.read(count)? as i64;
        let shift = 64 - count;
        Ok((value << shift) >> shift)
    }

    /// Reads a unary code: zero or more zero bits terminated by a one.
    pub(crate) fn unary(&mut self) -> Result<u64> {
        let mut zeros = 0u64;
        loop {
            if self.bit >= self.data.len() * 8 {
                return Err(Error::Invalid("truncated unary code".into()));
            }
            let byte = self.data[self.bit / 8];
            let offset = self.bit % 8;
            let available = 8 - offset;
            let masked = byte & (0xff >> offset);
            if masked != 0 {
                let lead = masked.leading_zeros() as usize - offset;
                zeros += lead as u64;
                self.bit += lead + 1;
                if zeros > MAX_UNARY {
                    return Err(Error::Invalid("FLAC unary code too long".into()));
                }
                return Ok(zeros);
            }
            zeros += available as u64;
            self.bit += available;
            if zeros > MAX_UNARY {
                return Err(Error::Invalid("FLAC unary code too long".into()));
            }
        }
    }

    pub(crate) fn align(&mut self) {
        self.bit = self.bit.div_ceil(8) * 8;
    }

    /// FLAC stores the sample/frame number in an extension of UTF-8, up to 7 bytes / 36 bits.
    pub(crate) fn utf8_number(&mut self) -> Result<u64> {
        let first = self.read(8)? as u8;
        if first & 0x80 == 0 {
            return Ok(first as u64);
        }
        let ones = (!first).leading_zeros() as usize;
        if !(2..=7).contains(&ones) {
            return Err(Error::Invalid("invalid FLAC frame number".into()));
        }
        let mut value = (first & (0xff >> ones)) as u64;
        for _ in 1..ones {
            let byte = self.read(8)? as u8;
            if byte & 0xc0 != 0x80 {
                return Err(Error::Invalid("invalid FLAC frame number".into()));
            }
            value = (value << 6) | (byte & 0x3f) as u64;
        }
        Ok(value)
    }
}

const fn make_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn make_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC8_TABLE: [u8; 256] = make_crc8_table();
static CRC16_TABLE: [u16; 256] = make_crc16_table();

pub(crate) fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        crc = CRC8_TABLE[(crc ^ byte) as usize];
    }
    crc
}

pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in data {
        crc = (crc << 8) ^ CRC16_TABLE[((crc >> 8) as u8 ^ byte) as usize];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_unaligned_fields() {
        let mut bits = Bits::new(&[0b1011_0010, 0b0110_1111]);
        assert_eq!(bits.read(3).unwrap(), 0b101);
        assert_eq!(bits.read(5).unwrap(), 0b10010);
        assert_eq!(bits.read(4).unwrap(), 0b0110);
        assert_eq!(bits.read(4).unwrap(), 0b1111);
        assert!(bits.read(1).is_err());
    }

    #[test]
    fn unary_runs_across_bytes() {
        let mut bits = Bits::new(&[0, 0, 0b0001_0000]);
        assert_eq!(bits.unary().unwrap(), 19);
        assert_eq!(bits.read(4).unwrap(), 0);
    }

    #[test]
    fn utf8_numbers() {
        let mut one = Bits::new(&[0x7f]);
        assert_eq!(one.utf8_number().unwrap(), 0x7f);
        let mut two = Bits::new(&[0xc2, 0xa0]);
        assert_eq!(two.utf8_number().unwrap(), 0xa0);
        let mut seven = Bits::new(&[0xfe, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80]);
        assert_eq!(seven.utf8_number().unwrap(), 0);
        let mut bad = Bits::new(&[0xff]);
        assert!(bad.utf8_number().is_err());
    }

    #[test]
    fn crc_known_values() {
        assert_eq!(crc8(b"123456789"), 0xf4);
        assert_eq!(crc16(b"123456789"), 0xfee8);
    }
}
