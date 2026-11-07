//! The range decoder of RFC 6716, Section 4.1.
//!
//! Opus splits a frame between an arithmetic-coded prefix and raw bits packed at the end. The
//! decoder here follows the normative integer arithmetic exactly: 32-bit range and value, a
//! 7-bit fractional byte carried across renormalization, and zero bytes once the input is
//! exhausted. The symbol methods mirror `ec_decode`/`ec_dec_update` and the three shortcuts the
//! specification defines for binary and table-driven contexts.

const CODE_TOP: u32 = 0x8000_0000;
const CODE_BOT: u32 = 0x0080_0000;
const CODE_EXTRA: u32 = 7;
const SYM_BITS: u32 = 8;
const SYM_MAX: u32 = 255;
/// Bits of the integer that `decode_uint` codes with the range coder.
const UINT_BITS: u32 = 8;

/// Number of bits needed to store `value` (`0` for zero).
fn ilog(value: u32) -> u32 {
    u32::BITS - value.leading_zeros()
}

pub struct RangeDecoder<'a> {
    data: &'a [u8],
    /// Next byte the range coder reads from the front.
    offs: usize,
    /// Bytes already taken from the back for raw bits.
    end_offs: usize,
    /// Last byte read from the front, kept for the 7-bit split across renormalizations.
    rem: u32,
    val: u32,
    rng: u32,
    /// Saved `rng / ft` of the pending `decode`, used by `update`.
    ext: u32,
    nbits_total: u32,
    end_window: u32,
    end_bits: u32,
    /// Bytes of the frame that belong to the range coder. It shrinks when a redundant
    /// frame is carved from the tail of the packet.
    storage: usize,
    error: bool,
}

impl<'a> RangeDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut decoder = Self {
            data,
            offs: 0,
            end_offs: 0,
            rem: 0,
            val: 0,
            rng: 1 << CODE_EXTRA,
            ext: 0,
            nbits_total: 32 + 1 - ((32 - CODE_EXTRA) / SYM_BITS) * SYM_BITS,
            end_window: 0,
            end_bits: 0,
            storage: data.len(),
            error: false,
        };
        decoder.rem = decoder.read_byte();
        decoder.val = decoder.rng - 1 - (decoder.rem >> (SYM_BITS - CODE_EXTRA));
        decoder.normalize();
        decoder
    }

    fn read_byte(&mut self) -> u32 {
        if self.offs < self.storage {
            let byte = self.data[self.offs];
            self.offs += 1;
            u32::from(byte)
        } else {
            0
        }
    }

    fn read_byte_from_end(&mut self) -> u32 {
        let available = self.storage.saturating_sub(self.end_offs);
        let byte = if available > 0 {
            self.end_offs += 1;
            self.data[self.storage - self.end_offs]
        } else {
            0
        };
        u32::from(byte)
    }

    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.nbits_total += SYM_BITS;
            self.rng <<= SYM_BITS;
            let previous = self.rem;
            self.rem = self.read_byte();
            let sym = ((previous << SYM_BITS) | self.rem) >> (SYM_BITS - CODE_EXTRA);
            self.val =
                (self.val.wrapping_shl(SYM_BITS) + (SYM_MAX - (sym & SYM_MAX))) & (CODE_TOP - 1);
        }
    }

    /// First half of decoding a symbol: computes `fs` for a context of total frequency `ft`.
    pub fn decode(&mut self, ft: u32) -> u32 {
        debug_assert!(ft > 0 && ft <= 65_535);
        self.ext = self.rng / ft;
        let quotient = self.val / self.ext;
        ft - quotient.saturating_add(1).min(ft)
    }

    /// Second half of decoding a symbol with cumulative frequencies `fl`, `fh` out of `ft`.
    pub fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let low = self.ext.wrapping_mul(ft - fh);
        self.val = self.val.wrapping_sub(low);
        self.rng = if fl > 0 {
            self.ext.wrapping_mul(fh - fl)
        } else {
            self.rng.wrapping_sub(low)
        };
        self.normalize();
    }

    /// Decodes the symbol whose cumulative distribution is `cdf` (ending at `ft`).
    pub fn decode_cdf(&mut self, cdf: &[u32], ft: u32) -> usize {
        let fs = self.decode(ft);
        let mut index = 0usize;
        while index + 1 < cdf.len() && fs >= cdf[index + 1] {
            index += 1;
        }
        let fl = cdf[index];
        let fh = cdf.get(index + 1).copied().unwrap_or(ft);
        self.update(fl, fh, ft);
        index
    }

    /// Decodes a symbol from an inverse CDF table (`icdf[k] = ft - fh[k]`), `ftb` bits of total.
    pub fn decode_icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        debug_assert!(ftb <= 8);
        let mut range = self.rng;
        let value = self.val;
        let step = range >> ftb;
        let mut index = 0usize;
        loop {
            let previous = range;
            let Some(&entry) = icdf.get(index) else {
                self.error = true;
                return index;
            };
            range = step.wrapping_mul(u32::from(entry));
            if value >= range {
                self.val = value - range;
                self.rng = previous - range;
                self.normalize();
                return index;
            }
            index += 1;
        }
    }

    /// Decodes one equiprobable bit with probability `1/(1<<logp)` of a one.
    pub fn decode_bit_logp(&mut self, logp: u32) -> bool {
        debug_assert!(logp >= 1);
        let step = self.rng >> logp;
        let one = self.val < step;
        if !one {
            self.val -= step;
        }
        self.rng = if one { step } else { self.rng - step };
        self.normalize();
        one
    }

    /// Decodes `bits` uniformly distributed bits from the raw tail of the frame.
    pub fn decode_bits(&mut self, bits: u32) -> u32 {
        debug_assert!(bits <= 32);
        let mut available = self.end_bits;
        if available < bits {
            loop {
                let byte = self.read_byte_from_end();
                self.end_window |= byte << available;
                available += SYM_BITS;
                if available > 32 - SYM_BITS {
                    break;
                }
            }
        }
        let mask = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        let value = self.end_window & mask;
        self.end_window = if bits == 32 {
            0
        } else {
            self.end_window >> bits
        };
        self.end_bits = available - bits;
        self.nbits_total += bits;
        value
    }

    /// Decodes one of `ft` equiprobable integers, using at most eight range-coded high bits.
    pub fn decode_uint(&mut self, ft: u32) -> u32 {
        if ft <= 1 {
            return 0;
        }
        let top = ft - 1;
        let mut bits = ilog(top);
        if bits > UINT_BITS {
            bits -= UINT_BITS;
            let high_ft = (top >> bits) + 1;
            let high = self.decode(high_ft);
            self.update(high, high + 1, high_ft);
            let value = (high << bits) | self.decode_bits(bits);
            if value <= top {
                return value;
            }
            self.error = true;
            return top;
        }
        let value = self.decode(ft);
        self.update(value, value + 1, ft);
        value
    }

    /// Bits consumed so far, as the encoder would report them.
    pub fn tell(&self) -> u32 {
        self.nbits_total - ilog(self.rng)
    }

    /// Forces `tell` to report `bits`, as the specification does after a silence flag.
    pub fn force_tell(&mut self, bits: u32) {
        let current = self.tell();
        if bits > current {
            self.nbits_total += bits - current;
        }
    }

    /// Size of the input in bytes, which bounds the bit budget of the frame.
    pub fn storage(&self) -> u32 {
        self.storage as u32
    }

    /// Shrinks the bytes the range coder may consume, as when the tail of the packet
    /// holds a redundant frame that is decoded separately.
    pub fn set_storage(&mut self, bytes: usize) {
        self.storage = bytes.min(self.data.len());
    }

    pub fn tell_frac(&self) -> u32 {
        let nbits = self.nbits_total << 3;
        let mut leading = ilog(self.rng);
        let mut range = self.rng >> (leading - 16);
        for _ in 0..3 {
            range = (range * range) >> 15;
            let bit = range >> 16;
            leading = (leading << 1) | bit;
            range >>= bit;
        }
        nbits - leading
    }

    /// Final range value; a correct decoder reproduces the encoder's final state.
    pub fn range(&self) -> u32 {
        self.rng
    }

    pub fn error(&self) -> bool {
        self.error
    }

    pub fn bytes_read(&self) -> usize {
        self.offs
    }

    pub fn bytes_read_from_end(&self) -> usize {
        self.end_offs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_decodes_zeros() {
        let mut decoder = RangeDecoder::new(&[]);
        assert_eq!(decoder.decode(2), 0);
        decoder.update(0, 1, 2);
        assert!(!decoder.error());
        assert_eq!(decoder.decode_uint(1000), 0);
        assert_eq!(decoder.decode_bits(0), 0);
    }

    #[test]
    fn icdf_matches_cdf_decoding() {
        // Uniform four-symbol context, expressed both ways.
        let bytes = [0x9c, 0x21, 0x55, 0x77, 0x12];
        let mut a = RangeDecoder::new(&bytes);
        let mut b = RangeDecoder::new(&bytes);
        let icdf = [192u8, 128, 64, 0];
        let cdf = [0u32, 64, 128, 192, 256];
        for _ in 0..20 {
            assert_eq!(
                a.decode_icdf(&icdf, 8),
                b.decode_cdf(&cdf, 256),
                "the two symbol interfaces must agree"
            );
            assert_eq!(a.range(), b.range());
            assert_eq!(a.tell(), b.tell());
        }
    }

    #[test]
    fn bit_logp_and_bin_agree_with_generic_decode() {
        let bytes = [0x16, 0x23, 0x04, 0x00, 0xaa, 0xbb];
        let mut a = RangeDecoder::new(&bytes);
        let mut b = RangeDecoder::new(&bytes);
        for _ in 0..12 {
            let one = a.decode_bit_logp(2);
            let fs = b.decode(4);
            let value = if fs < 3 { 0 } else { 1 };
            b.update(
                if value == 0 { 0 } else { 3 },
                if value == 0 { 3 } else { 4 },
                4,
            );
            assert_eq!(one, value == 1);
            assert_eq!(a.range(), b.range());
            let s = a.decode_bits(5);
            let s2 = b.decode_bits(5);
            assert_eq!(s, s2);
        }
    }

    #[test]
    fn uint_uses_range_coded_high_bits_then_raw_bits() {
        let bytes = [0x5a, 0x17, 0x33, 0x91, 0x02, 0x88];
        let mut decoder = RangeDecoder::new(&bytes);
        for ft in [2u32, 3, 17, 256, 1000, 65_536, 1_000_000] {
            let value = decoder.decode_uint(ft);
            assert!(value < ft, "value {value} out of range for {ft}");
        }
    }

    #[test]
    fn tell_grows_by_whole_bits() {
        let bytes = [0x88u8; 32];
        let mut decoder = RangeDecoder::new(&bytes);
        let start = decoder.tell();
        let mut previous = start;
        for _ in 0..30 {
            decoder.decode_bit_logp(1);
            let now = decoder.tell();
            assert!(now >= previous);
            assert!(now - previous <= 8);
            previous = now;
        }
        assert!(decoder.tell() > start);
    }

    #[test]
    fn matches_the_reference_decoder_on_a_fixed_schedule() {
        // Input and expected values generated with the RFC 6716 reference implementation
        // (`ec_dec` from Appendix A) over this exact schedule: one symbol from an 8-entry
        // icdf (ftb 8), one `bit_logp(3)`, one `uint(100000)` and five raw bits, 24 times.
        let mut bytes = [0u8; 64];
        let mut seed = 0x1234_5678u32;
        for byte in &mut bytes {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        let icdf = [252u8, 248, 240, 224, 192, 128, 44, 0];
        let golden = [
            (5, 0, 96284, 13, 0x24924900, 25),
            (5, 0, 25320, 4, 0x0a72f000, 49),
            (2, 0, 10696, 6, 0x5f889200, 76),
            (6, 1, 27642, 2, 0x051e2c00, 102),
            (7, 0, 45814, 5, 0x01015a00, 126),
            (6, 0, 64147, 8, 0x6081c000, 150),
            (4, 1, 18513, 30, 0x01f83200, 178),
            (5, 0, 1169, 3, 0x00900e49, 201),
            (5, 1, 77883, 23, 0x05e13900, 228),
            (2, 1, 15953, 30, 0x07ae0100, 258),
            (6, 0, 43954, 1, 0x02e14000, 281),
            (6, 0, 67689, 17, 0x01147800, 304),
            (6, 0, 59642, 23, 0x67ad0000, 328),
            (6, 0, 8237, 2, 0x26e0e000, 351),
            (2, 0, 43063, 6, 0x01637500, 378),
            (2, 0, 64166, 25, 0x0cb1e400, 405),
            (3, 0, 95598, 18, 0x00e82200, 431),
            (5, 0, 64741, 14, 0x4252db00, 454),
            (6, 0, 44473, 22, 0x18df1200, 478),
            (0, 0, 86259, 21, 0x71b29b00, 506),
            (6, 0, 62238, 6, 0x2aa2fa00, 529),
            (6, 0, 83558, 11, 0x0ffd1d00, 553),
            (5, 0, 58055, 14, 0x04917600, 576),
            (2, 1, 16892, 15, 0x05f77500, 606),
        ];
        let mut decoder = RangeDecoder::new(&bytes);
        assert_eq!(
            (decoder.range(), decoder.tell(), decoder.tell_frac()),
            (0x8000_0000, 1, 8)
        );
        for (index, &(symbol, bit, integer, raw, range, tell)) in golden.iter().enumerate() {
            assert_eq!(decoder.decode_icdf(&icdf, 8), symbol, "icdf at {index}");
            assert_eq!(decoder.decode_bit_logp(3), bit == 1, "bit at {index}");
            assert_eq!(decoder.decode_uint(100_000), integer, "uint at {index}");
            assert_eq!(decoder.decode_bits(5), raw, "raw at {index}");
            assert_eq!(decoder.range(), range, "range at {index}");
            assert_eq!(decoder.tell(), tell, "tell at {index}");
        }
        assert_eq!(decoder.range(), 0x05f7_7500);
        assert_eq!(decoder.tell_frac(), 4844);
        assert!(!decoder.error());
        assert_eq!(decoder.bytes_read(), 37);
        assert_eq!(decoder.bytes_read_from_end(), 42);
    }
}
