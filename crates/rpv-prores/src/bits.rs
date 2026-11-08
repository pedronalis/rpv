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
    pub(crate) fn peek(&self, count: usize) -> u32 {
        if count == 0 {
            return 0;
        }
        let count = count.min(32);
        let byte = self.bit / 8;
        let offset = self.bit % 8;
        let mut word = 0u64;
        // Five bytes are enough for 32 bits starting at any bit offset.
        for index in 0..5 {
            let value = self.data.get(byte + index).copied().unwrap_or(0) as u64;
            word = (word << 8) | value;
        }
        let shift = 40 - offset - count;
        ((word >> shift) & ((1u64 << count) - 1)) as u32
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

        let cache = self.peek(32);
        let q = if cache == 0 {
            31
        } else {
            cache.leading_zeros().min(31)
        };

        if q > switch_bits {
            let bits = exp_order.wrapping_sub(switch_bits).wrapping_add(q << 1);
            if bits > 31 {
                return Err(Error::Invalid("prores codeword too long".into()));
            }
            let value = self
                .peek(bits as usize)
                .wrapping_sub(1 << exp_order)
                .wrapping_add((switch_bits + 1) << rice_order);
            self.skip(bits as usize);
            Ok(value)
        } else if rice_order != 0 {
            self.skip((q + 1) as usize);
            let low = self.read(rice_order as usize);
            Ok((q << rice_order) | low)
        } else {
            self.skip((q + 1) as usize);
            Ok(q)
        }
    }
}
