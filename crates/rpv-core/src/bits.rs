//! MSB-first bit reader for codec headers (H.264/HEVC Exp-Golomb, AV1 and VP9 descriptors).

use crate::{Error, Result};
use std::borrow::Cow;

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Fixed-width unsigned read, `n` ≤ 32 (`u(n)` in ITU, `f(n)` in AV1/VP9).
    pub fn u(&mut self, n: u32) -> Result<u32> {
        if n > 32 {
            return Err(Error::Invalid(format!("u({n}) is wider than 32 bits")));
        }
        if n as usize > self.bits_left() {
            return Err(truncated());
        }
        let mut value = 0u64;
        let mut need = n;
        while need > 0 {
            let offset = (self.pos % 8) as u32;
            let take = need.min(8 - offset);
            let byte = self.data[self.pos / 8] as u32;
            let bits = (byte >> (8 - offset - take)) & ((1 << take) - 1);
            value = (value << take) | bits as u64;
            self.pos += take as usize;
            need -= take;
        }
        Ok(value as u32)
    }

    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.u(1)? == 1)
    }

    /// Exp-Golomb unsigned; codes longer than 32 bits of value are invalid.
    pub fn ue(&mut self) -> Result<u32> {
        let zeros = self.leading_zeros(31)?;
        Ok(((1u64 << zeros) - 1 + self.u(zeros)? as u64) as u32)
    }

    pub fn se(&mut self) -> Result<i32> {
        let k = self.ue()? as i64;
        Ok(if k & 1 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }

    /// AV1 `uvlc()`: 32 or more leading zeros means `u32::MAX` without reading a value.
    pub fn uvlc(&mut self) -> Result<u32> {
        let zeros = self.leading_zeros(u32::MAX)?;
        if zeros >= 32 {
            return Ok(u32::MAX);
        }
        Ok(((1u64 << zeros) - 1 + self.u(zeros)? as u64) as u32)
    }

    /// AV1 `le(n)`: `n` ≤ 8 little-endian bytes.
    pub fn le(&mut self, n: u32) -> Result<u64> {
        if n > 8 {
            return Err(Error::Invalid(format!("le({n}) is wider than 8 bytes")));
        }
        let mut value = 0u64;
        for i in 0..n {
            value |= (self.u(8)? as u64) << (8 * i);
        }
        Ok(value)
    }

    /// AV1 `su(n)`: `n`-bit two's complement, 1 ≤ `n` ≤ 32.
    pub fn su(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Err(Error::Invalid("su(0)".into()));
        }
        let value = self.u(n)? as i64;
        let sign = 1i64 << (n - 1);
        Ok(if value & sign != 0 {
            value - 2 * sign
        } else {
            value
        } as i32)
    }

    /// AV1 `ns(n)`: non-symmetric unsigned value in `0..n`.
    pub fn ns(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Err(Error::Invalid("ns(0)".into()));
        }
        let w = 32 - n.leading_zeros();
        let m = ((1u64 << w) - n as u64) as u32;
        let v = self.u(w - 1)?;
        if v < m {
            return Ok(v);
        }
        let extra = self.u(1)?;
        Ok(((v as u64) * 2 - m as u64 + extra as u64) as u32)
    }

    pub fn byte_align(&mut self) {
        self.pos = self.pos.next_multiple_of(8).min(self.data.len() * 8);
    }

    /// Bits consumed so far.
    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn bits_left(&self) -> usize {
        self.data.len() * 8 - self.pos
    }

    fn leading_zeros(&mut self, max: u32) -> Result<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            if zeros == max {
                return Err(Error::Invalid("Exp-Golomb code longer than 32 bits".into()));
            }
            zeros += 1;
        }
        Ok(zeros)
    }
}

fn truncated() -> Error {
    Error::Invalid("header ends before its fields".into())
}

/// Drops the emulation prevention byte of every `00 00 03`, borrowing when there is none.
pub fn unescape(nal: &[u8]) -> Cow<'_, [u8]> {
    if !nal.windows(3).any(|w| w == [0, 0, 3]) {
        return Cow::Borrowed(nal);
    }
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    Cow::Owned(out)
}

/// Splits Annex B or length-prefixed NAL units without changing compressed payloads.
pub fn nal_units(data: &[u8], length_size: usize) -> Result<Vec<&[u8]>> {
    if length_size > 4 {
        return Err(Error::Invalid("invalid NAL length size".into()));
    }
    let mut units = Vec::new();
    if length_size != 0 {
        let mut at = 0;
        while at < data.len() {
            let size = crate::container::uint(crate::container::take(data, &mut at, length_size)?)?
                as usize;
            let nal = crate::container::take(data, &mut at, size)?;
            if !nal.is_empty() {
                if units.len() >= 65536 {
                    return Err(Error::Invalid("NAL count exceeds limit".into()));
                }
                units.push(nal);
            }
        }
    } else {
        let starts: Vec<_> = data
            .windows(3)
            .enumerate()
            .filter(|(_, w)| *w == [0, 0, 1])
            .map(|(i, _)| i)
            .take(65537)
            .collect();
        if starts.len() > 65536 {
            return Err(Error::Invalid("NAL count exceeds limit".into()));
        }
        if starts.is_empty() || data[..starts[0]].iter().any(|&b| b != 0) {
            return Err(Error::Invalid("missing Annex B start code".into()));
        }
        for (i, &at) in starts.iter().enumerate() {
            let mut end = starts.get(i + 1).copied().unwrap_or(data.len());
            while end > at + 3 && data[end - 1] == 0 {
                end -= 1;
            }
            if end > at + 3 {
                units.push(&data[at + 3..end]);
            }
        }
    }
    if units.len() > 65536 || units.iter().any(|n| n[0] & 0x80 != 0) {
        return Err(Error::Invalid("invalid NAL header or count".into()));
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn u(&mut self, n: u32, v: u64) {
            for i in (0..n).rev() {
                self.bits.push(v >> i & 1 == 1);
            }
        }
        fn ue(&mut self, v: u32) {
            let code = v as u64 + 1;
            let len = 64 - code.leading_zeros();
            self.u(len - 1, 0);
            self.u(len, code);
        }
        fn se(&mut self, v: i32) {
            let v = v as i64;
            self.ue(if v > 0 { 2 * v - 1 } else { -2 * v } as u32);
        }
        fn bytes(&self) -> Vec<u8> {
            self.bits
                .chunks(8)
                .map(|c| {
                    (0..8).fold(0, |acc, i| {
                        acc << 1 | c.get(i).copied().unwrap_or(false) as u8
                    })
                })
                .collect()
        }
    }

    #[test]
    fn fixed_width_crosses_bytes() {
        let data = [0b1010_1100, 0b0101_1111, 0xff, 0x00, 0x12];
        let mut r = BitReader::new(&data);
        assert_eq!(r.u(0).unwrap(), 0);
        assert_eq!(r.u(3).unwrap(), 0b101);
        assert!(!r.flag().unwrap());
        assert_eq!(r.u(9).unwrap(), 0x18b);
        assert_eq!(r.position(), 13);
        assert_eq!(r.bits_left(), 27);
        r.byte_align();
        assert_eq!(r.position(), 16);
        assert_eq!(r.u(24).unwrap(), 0xff0012);
        assert_eq!(r.bits_left(), 0);
        assert!(r.u(1).is_err());
        r.byte_align();
        assert_eq!(r.position(), 40);
        assert_eq!(BitReader::new(&[0x80, 0, 0, 1]).u(32).unwrap(), 0x8000_0001);
        assert!(BitReader::new(&[0; 8]).u(33).is_err());
    }

    #[test]
    fn exp_golomb_known_codes() {
        // 1, 010, 011, 00100, 00111 → ue 0, 1, 2, 3, 6; se of the same codes: 0, 1, -1, 2, -3
        let data = [0b1010_0110, 0b0100_0011, 0b1000_0000];
        let mut r = BitReader::new(&data);
        let ue: Vec<u32> = (0..5).map(|_| r.ue().unwrap()).collect();
        assert_eq!(ue, [0, 1, 2, 3, 6]);
        let mut r = BitReader::new(&data);
        let se: Vec<i32> = (0..5).map(|_| r.se().unwrap()).collect();
        assert_eq!(se, [0, 1, -1, 2, -3]);
    }

    #[test]
    fn exp_golomb_round_trip_and_limits() {
        let ue = [0, 1, 2, 7, 8, 255, 65_535, 1 << 20, u32::MAX - 1];
        let se = [0, 1, -1, 2, -2, 127, -128, i32::MAX, -i32::MAX];
        let mut w = Writer::default();
        ue.iter().for_each(|&v| w.ue(v));
        se.iter().for_each(|&v| w.se(v));
        w.u(5, 0b10110);
        let data = w.bytes();
        let mut r = BitReader::new(&data);
        assert_eq!(ue.map(|_| r.ue().unwrap()), ue);
        assert_eq!(se.map(|_| r.se().unwrap()), se);
        assert_eq!(r.u(5).unwrap(), 0b10110);

        // 32 leading zeros cannot be a valid ue; all-zero data must not spin or panic
        let mut w = Writer::default();
        w.u(32, 0);
        w.u(33, 1);
        assert!(BitReader::new(&w.bytes()).ue().is_err());
        assert!(BitReader::new(&[0; 64]).ue().is_err());
        assert!(BitReader::new(&[0b0000_0010]).ue().is_err());
        assert!(BitReader::new(&[]).se().is_err());
    }

    #[test]
    fn av1_descriptors() {
        // uvlc: 1 → 0, 010 → 1, 00111 → 6
        let mut r = BitReader::new(&[0b1010_0011, 0b1000_0000]);
        assert_eq!(
            [r.uvlc().unwrap(), r.uvlc().unwrap(), r.uvlc().unwrap()],
            [0, 1, 6]
        );
        let mut w = Writer::default();
        w.u(40, 0);
        w.u(1, 1);
        w.u(7, 0);
        let data = w.bytes();
        let mut r = BitReader::new(&data);
        assert_eq!(r.uvlc().unwrap(), u32::MAX);
        assert_eq!(r.position(), 41);

        let mut r = BitReader::new(&[0x78, 0x56, 0x34, 0x12, 0xff]);
        assert_eq!(r.le(4).unwrap(), 0x1234_5678);
        assert_eq!(r.le(1).unwrap(), 0xff);
        assert!(r.le(1).is_err());
        assert!(BitReader::new(&[0; 16]).le(9).is_err());

        // su(4): 0111 → 7, 1000 → -8, 1111 → -1; su(1): 1 → -1
        let mut r = BitReader::new(&[0b0111_1000, 0b1111_1000]);
        assert_eq!(
            [
                r.su(4).unwrap(),
                r.su(4).unwrap(),
                r.su(4).unwrap(),
                r.su(1).unwrap()
            ],
            [7, -8, -1, -1]
        );
        assert_eq!(BitReader::new(&[0x80, 0, 0, 0]).su(32).unwrap(), i32::MIN);
        assert!(BitReader::new(&[0]).su(0).is_err());

        // ns(5): w=3, m=3; values 0..3 use 2 bits, 3..5 use 3 bits
        let mut w = Writer::default();
        for v in 0..5u64 {
            if v < 3 {
                w.u(2, v);
            } else {
                w.u(3, v + 3);
            }
        }
        let data = w.bytes();
        let mut r = BitReader::new(&data);
        assert_eq!([0; 5].map(|_| r.ns(5).unwrap()), [0, 1, 2, 3, 4]);
        assert_eq!(BitReader::new(&[]).ns(1).unwrap(), 0);
        assert!(BitReader::new(&[0]).ns(0).is_err());
        // every value of a non power of two range round-trips through the spec encoding
        for n in [3u32, 7, 9, 100, 1000] {
            let wb = 32 - n.leading_zeros();
            let m = (1 << wb) - n;
            let mut w = Writer::default();
            for v in 0..n {
                if v < m {
                    w.u(wb - 1, v as u64);
                } else {
                    w.u(wb - 1, ((v + m) >> 1) as u64);
                    w.u(1, ((v + m) & 1) as u64);
                }
            }
            let data = w.bytes();
            let mut r = BitReader::new(&data);
            for v in 0..n {
                assert_eq!(r.ns(n).unwrap(), v, "ns({n})");
            }
        }
    }

    #[test]
    fn unescape_removes_only_prevention_bytes() {
        assert!(matches!(unescape(&[0, 0, 1, 0x65, 3]), Cow::Borrowed(_)));
        assert_eq!(
            &*unescape(&[0x65, 0, 0, 3, 1, 0, 0, 3, 0, 0, 3]),
            [0x65, 0, 0, 1, 0, 0, 0, 0]
        );
        assert_eq!(&*unescape(&[0, 0, 3, 3]), [0, 0, 3]);
        assert_eq!(&*unescape(&[0, 3, 0, 0, 3]), [0, 3, 0, 0]);
        assert_eq!(&*unescape(&[]), [] as [u8; 0]);
    }
}
