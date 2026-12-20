//! MSB-first bit reader for the ProRes entropy-coded coefficient stream.
//!
//! ProRes uses FFmpeg's 32-bit cache reader: looking past the end of a slice
//! reads zero padding, and a zero cache means a unary prefix of 31 zeros.

use rpv_core::{Error, Result};

pub(crate) struct Bits<'a> {
    /// Bytes from the start of the plane; like the reference reader this may
    /// extend past the logical plane end into the following slice data.
    data: &'a [u8],
    size_bits: usize,
    bit: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8], size: usize) -> Self {
        Self {
            data,
            size_bits: size.saturating_mul(8),
            bit: 0,
        }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.size_bits.saturating_sub(self.bit)
    }

    /// Reads up to 32 bits without consuming them. Missing bits are zero.
    #[inline]
    pub(crate) fn peek32(&self) -> u32 {
        let byte = self.bit >> 3;
        let offset = self.bit & 7;
        if let Some(chunk) = self.data.get(byte..byte + 8) {
            let word = u64::from_be_bytes(chunk.try_into().unwrap());
            return ((word << offset) >> 32) as u32;
        }
        let mut word = 0u64;
        // Five bytes are enough for 32 bits starting at any bit offset.
        for index in 0..5 {
            let value = self.data.get(byte + index).copied().unwrap_or(0) as u64;
            word = (word << 8) | value;
        }
        ((word >> (8 - offset)) & 0xffff_ffff) as u32
    }

    /// Reads up to 32 bits without consuming them. Missing bits are zero.
    #[inline]
    pub(crate) fn peek(&self, count: usize) -> u32 {
        if count == 0 {
            return 0;
        }
        let count = count.min(32);
        self.peek32() >> (32 - count)
    }

    pub(crate) fn skip(&mut self, count: usize) {
        // The reference reader clamps its index at the logical end plus the
        // eight padding bits it keeps in the cache.
        self.bit = self
            .bit
            .saturating_add(count)
            .min(self.size_bits.saturating_add(8));
    }

    pub(crate) fn read(&mut self, count: usize) -> u32 {
        let value = self.peek(count);
        self.skip(count);
        value
    }

    /// Decodes one ProRes adaptive codebook codeword, following the integer
    /// arithmetic of the reference decoder exactly.
    pub(crate) fn codeword(&mut self, codebook: u8) -> Result<u32> {
        let switch_bits = u32::from(codebook & 3);
        let rice_order = u32::from(codebook >> 5);
        let exp_order = u32::from((codebook >> 2) & 7);

        let cache = self.peek32();
        let q = cache.leading_zeros().min(31);

        if q > switch_bits {
            let bits = exp_order.wrapping_sub(switch_bits).wrapping_add(q << 1);
            if bits > 31 {
                return Err(Error::Invalid("prores codeword too long".into()));
            }
            let value = (cache >> (32 - bits))
                .wrapping_sub(1 << exp_order)
                .wrapping_add((switch_bits + 1) << rice_order);
            self.skip(bits as usize);
            Ok(value)
        } else if rice_order != 0 {
            let q_bits = q as usize + 1;
            let total = q_bits + rice_order as usize;
            if total <= 32 && self.bit + total <= self.size_bits {
                let low = (cache >> (32 - total)) & ((1u32 << rice_order) - 1);
                self.skip(total);
                Ok((q << rice_order) | low)
            } else {
                self.skip(q_bits);
                let low = self.read(rice_order as usize);
                Ok((q << rice_order) | low)
            }
        } else {
            self.skip((q + 1) as usize);
            Ok(q)
        }
    }
}
