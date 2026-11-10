//! WavPack DSD blocks (`ID_DSD_BLOCK`), as FFmpeg's `wv_unpack_dsd_high`, `_fast` and
//! `_copy` read them: one DSD byte (eight bits, most significant first) per channel per
//! sample, range coded with an adaptive bit predictor ("high", mode 3), range coded bytes
//! with history-indexed probability tables ("fast", mode 1), or stored (mode 0). Each
//! returns the planes and the block checksum of the decoded bytes.

use crate::invalid;
use rpv_core::Result;

const PTABLE_BINS: usize = 256;
const PTABLE_MASK: i32 = PTABLE_BINS as i32 - 1;
const UP: i32 = 0x0100_00fe;
const DOWN: i32 = 0x0001_0000;
const DECAY: u32 = 8;
const PRECISION: u32 = 20;
const VALUE_ONE: i32 = 1 << PRECISION;
const PRECISION_USE: u32 = 12;
const RATE_S: i32 = 20;
const MAX_HISTORY_BITS: u8 = 5;
const MAX_BIN_BYTES: usize = 1280;

/// FFmpeg's `GetByteContext`: reads past the end yield zero.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bytes<'_> {
    fn left(&self) -> usize {
        self.data.len() - self.at
    }

    fn byte(&mut self) -> u8 {
        let value = self.data.get(self.at).copied().unwrap_or(0);
        self.at = (self.at + 1).min(self.data.len());
        value
    }

    fn be32(&mut self) -> u32 {
        if self.left() < 4 {
            self.at = self.data.len();
            return 0;
        }
        let value = u32::from_be_bytes(self.data[self.at..self.at + 4].try_into().unwrap());
        self.at += 4;
        value
    }
}

fn byte_ready(high: u32, low: u32) -> bool {
    (high ^ low) & 0xff00_0000 == 0
}

fn update(checksum: u32, byte: u8) -> u32 {
    checksum
        .wrapping_add(checksum << 1)
        .wrapping_add(u32::from(byte))
}

/// Decoded planes (the right one only for stereo blocks) and their checksum.
pub(crate) type Unpacked = (Vec<u8>, Option<Vec<u8>>, u32);

pub(crate) fn unpack(mode: u8, data: &[u8], samples: usize, stereo: bool) -> Result<Unpacked> {
    let mut bytes = Bytes { data, at: 0 };
    match mode {
        3 => high(&mut bytes, samples, stereo),
        1 => fast(&mut bytes, samples, stereo),
        _ => copy(&mut bytes, samples, stereo),
    }
}

fn copy(bytes: &mut Bytes, samples: usize, stereo: bool) -> Result<Unpacked> {
    if bytes.left() != samples * (usize::from(stereo) + 1) {
        return Err(invalid("DSD copy block of the wrong size"));
    }
    let mut checksum = 0xffff_ffffu32;
    let mut left = Vec::with_capacity(samples);
    let mut right = stereo.then(|| Vec::with_capacity(samples));
    for _ in 0..samples {
        let byte = bytes.byte();
        checksum = update(checksum, byte);
        left.push(byte);
        if let Some(right) = &mut right {
            let byte = bytes.byte();
            checksum = update(checksum, byte);
            right.push(byte);
        }
    }
    Ok((left, right, checksum))
}

fn fast(bytes: &mut Bytes, samples: usize, stereo: bool) -> Result<Unpacked> {
    if bytes.left() == 0 {
        return Err(invalid("empty DSD block"));
    }
    let history_bits = bytes.byte();
    if bytes.left() == 0 || history_bits > MAX_HISTORY_BITS {
        return Err(invalid("invalid DSD history"));
    }
    let bins = 1usize << history_bits;
    let max_probability = bytes.byte();
    let mut probabilities = vec![[0u8; 256]; bins];
    if max_probability < 0xff {
        let flat = probabilities.as_flattened_mut();
        let mut out = 0;
        while out < flat.len() && bytes.left() > 0 {
            let code = bytes.byte();
            if code > max_probability {
                let zeros = usize::from(code - max_probability);
                let end = (out + zeros).min(flat.len());
                flat[out..end].fill(0);
                out = end;
            } else if code != 0 {
                flat[out] = code;
                out += 1;
            } else {
                break;
            }
        }
        if out < flat.len() || (bytes.left() > 0 && bytes.byte() != 0) {
            return Err(invalid("invalid DSD probability table"));
        }
    } else if bytes.left() > bins * 256 {
        for row in &mut probabilities {
            for value in row.iter_mut() {
                *value = bytes.byte();
            }
        }
    } else {
        return Err(invalid("DSD probability table truncated"));
    }

    let mut summed = vec![[0u16; 256]; bins];
    let mut lookup = Vec::new();
    let mut starts = vec![0usize; bins];
    let mut total = 0usize;
    for (bin, row) in probabilities.iter().enumerate() {
        let mut sum = 0u32;
        for (i, &p) in row.iter().enumerate() {
            sum += u32::from(p);
            summed[bin][i] = sum as u16;
        }
        if sum != 0 {
            total += sum as usize;
            if total > bins * MAX_BIN_BYTES {
                return Err(invalid("DSD probability table too large"));
            }
            starts[bin] = lookup.len();
            for (i, &p) in row.iter().enumerate() {
                lookup.extend(std::iter::repeat_n(i as u8, usize::from(p)));
            }
        }
    }
    if bytes.left() < 4 {
        return Err(invalid("DSD block truncated"));
    }

    let mut checksum = 0xffff_ffffu32;
    let (mut low, mut high) = (0u32, 0xffff_ffffu32);
    let mut value = bytes.be32();
    let (mut p0, mut p1) = (0usize, 0usize);
    let mut planes = [
        Vec::with_capacity(samples),
        Vec::with_capacity(if stereo { samples } else { 0 }),
    ];
    let mask = bins - 1;
    for n in 0..samples * (usize::from(stereo) + 1) {
        let total = u32::from(summed[p0][255]);
        if total == 0 {
            return Err(invalid("empty DSD probability bin"));
        }
        let mut mult = high.wrapping_sub(low) / total;
        if mult == 0 {
            if bytes.left() >= 4 {
                value = bytes.be32();
            }
            low = 0;
            high = 0xffff_ffff;
            mult = high / total;
            if mult == 0 {
                return Err(invalid("DSD range underflow"));
            }
        }
        let index = value.wrapping_sub(low) / mult;
        if index >= total {
            return Err(invalid("DSD code out of range"));
        }
        let code = lookup[starts[p0] + index as usize];
        if code != 0 {
            low = low.wrapping_add(u32::from(summed[p0][usize::from(code) - 1]).wrapping_mul(mult));
        }
        planes[if stereo { n & 1 } else { 0 }].push(code);
        high = low
            .wrapping_add(u32::from(probabilities[p0][usize::from(code)]).wrapping_mul(mult))
            .wrapping_sub(1);
        checksum = update(checksum, code);
        if stereo {
            p0 = p1;
            p1 = usize::from(code) & mask;
        } else {
            p0 = usize::from(code) & mask;
        }
        while byte_ready(high, low) && bytes.left() > 0 {
            value = (value << 8) | u32::from(bytes.byte());
            high = (high << 8) | 0xff;
            low <<= 8;
        }
    }
    let [left, right] = planes;
    Ok((left, stereo.then_some(right), checksum))
}

/// FFmpeg's `init_ptable`.
fn init_ptable(table: &mut [i32; PTABLE_BINS], rate_i: i32, rate_s: i32) {
    let mut value = 0x0080_8000i32;
    let mut rate = rate_i << 8;
    for _ in 0..(rate + 128) >> 8 {
        value += (DOWN - value) >> DECAY;
    }
    for i in 0..PTABLE_BINS / 2 {
        table[i] = value;
        table[PTABLE_BINS - 1 - i] = 0x0100_ffff - value;
        if value > 0x0001_0000 {
            rate = rate.wrapping_add(rate.wrapping_mul(rate_s).wrapping_add(128) >> 8);
            for _ in 0..(rate.wrapping_add(64) >> 7).max(0) {
                value += (DOWN - value) >> DECAY;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Filter {
    value: i32,
    fltr0: i32,
    fltr1: i32,
    fltr2: i32,
    fltr3: i32,
    fltr4: i32,
    fltr5: i32,
    fltr6: i32,
    factor: i32,
    byte: u32,
}

impl Filter {
    fn predict(&mut self) {
        self.value = self
            .fltr1
            .wrapping_sub(self.fltr5)
            .wrapping_add(self.fltr6.wrapping_mul(self.factor) >> 2);
    }

    /// Updates the filter after decoding one bit (`fltr0` is -1 for a one, 0 for a zero).
    fn adapt(&mut self) {
        self.value = self.value.wrapping_add(self.fltr6.wrapping_mul(8));
        self.byte = (self.byte << 1) | (self.fltr0 & 1) as u32;
        let toward = ((self.value ^ self.fltr0) >> 31) | 1;
        let crossed = (self.value ^ self.value.wrapping_sub(self.fltr6.wrapping_mul(16))) >> 31;
        self.factor = self.factor.wrapping_add(toward & crossed);
        let one = self.fltr0 & VALUE_ONE;
        self.fltr1 = self.fltr1.wrapping_add(one.wrapping_sub(self.fltr1) >> 6);
        self.fltr2 = self.fltr2.wrapping_add(one.wrapping_sub(self.fltr2) >> 4);
        self.fltr3 = self
            .fltr3
            .wrapping_add(self.fltr2.wrapping_sub(self.fltr3) >> 4);
        self.fltr4 = self
            .fltr4
            .wrapping_add(self.fltr3.wrapping_sub(self.fltr4) >> 4);
        self.value = self.fltr4.wrapping_sub(self.fltr5) >> 4;
        self.fltr5 = self.fltr5.wrapping_add(self.value);
        self.fltr6 = self
            .fltr6
            .wrapping_add(self.value.wrapping_sub(self.fltr6) >> 3);
        self.predict();
    }
}

/// The shared range coder state of a "high" block.
struct Range<'a, 'b> {
    bytes: &'a mut Bytes<'b>,
    table: [i32; PTABLE_BINS],
    low: u32,
    high: u32,
    value: u32,
}

impl Range<'_, '_> {
    /// Decodes one bit of `filter`'s channel.
    fn bit(&mut self, filter: &mut Filter) -> Result<()> {
        let slot = ((filter.value >> (PRECISION - PRECISION_USE)) & PTABLE_MASK) as usize;
        let p = &mut self.table[slot];
        let split = self
            .low
            .wrapping_add((self.high.wrapping_sub(self.low) >> 8).wrapping_mul((*p >> 16) as u32));
        if self.value <= split {
            self.high = split;
            *p += (UP - *p) >> DECAY;
            filter.fltr0 = -1;
        } else {
            self.low = split.wrapping_add(1);
            *p += (DOWN - *p) >> DECAY;
            filter.fltr0 = 0;
        }
        if byte_ready(self.high, self.low) && self.bytes.left() == 0 {
            return Err(invalid("DSD block truncated"));
        }
        while byte_ready(self.high, self.low) && self.bytes.left() > 0 {
            self.value = (self.value << 8) | u32::from(self.bytes.byte());
            self.high = (self.high << 8) | 0xff;
            self.low <<= 8;
        }
        filter.adapt();
        Ok(())
    }
}

fn high(bytes: &mut Bytes, samples: usize, stereo: bool) -> Result<Unpacked> {
    if bytes.left() < if stereo { 20 } else { 13 } {
        return Err(invalid("DSD block header truncated"));
    }
    let rate_i = i32::from(bytes.byte());
    let rate_s = i32::from(bytes.byte());
    if rate_s != RATE_S {
        return Err(invalid("invalid DSD rate shift"));
    }
    let mut table = [0i32; PTABLE_BINS];
    init_ptable(&mut table, rate_i, rate_s);
    let mut filters = [Filter::default(); 2];
    for filter in &mut filters[..usize::from(stereo) + 1] {
        filter.fltr1 = i32::from(bytes.byte()) << (PRECISION - 8);
        filter.fltr2 = i32::from(bytes.byte()) << (PRECISION - 8);
        filter.fltr3 = i32::from(bytes.byte()) << (PRECISION - 8);
        filter.fltr4 = i32::from(bytes.byte()) << (PRECISION - 8);
        filter.fltr5 = i32::from(bytes.byte()) << (PRECISION - 8);
        filter.fltr6 = 0;
        let low = i32::from(bytes.byte());
        let high = i32::from(bytes.byte()) << 8;
        filter.factor = i32::from((low | high) as u16 as i16);
    }
    let value = bytes.be32();
    let mut range = Range {
        bytes,
        table,
        low: 0,
        high: 0xffff_ffff,
        value,
    };
    let mut checksum = 0xffff_ffffu32;
    let mut left = Vec::with_capacity(samples);
    let mut right = Vec::with_capacity(if stereo { samples } else { 0 });
    let [l, r] = &mut filters;
    for _ in 0..samples {
        l.predict();
        if stereo {
            r.predict();
        }
        for _ in 0..8 {
            range.bit(l)?;
            if stereo {
                range.bit(r)?;
            }
        }
        let byte = l.byte as u8;
        checksum = update(checksum, byte);
        left.push(byte);
        l.factor = l.factor.wrapping_sub(l.factor.wrapping_add(512) >> 10);
        if stereo {
            let byte = r.byte as u8;
            checksum = update(checksum, byte);
            right.push(byte);
            r.factor = r.factor.wrapping_sub(r.factor.wrapping_add(512) >> 10);
        }
    }
    Ok((left, stereo.then_some(right), checksum))
}
