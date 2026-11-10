//! DEFLATE (RFC 1951) and its zlib wrapper (RFC 1950), decoding into a bounded buffer.
//!
//! Output stops at `limit` bytes, so a small stream cannot grow without bound. Bytes decoded
//! before an error stay in the output; a caller may keep a partial result.
use rpv_core::{Error, Result};

/// Codes up to this many bits resolve with one table lookup.
const FAST: u32 = 9;
const MAX_BITS: usize = 15;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// Order in which code-length code lengths are sent.
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("deflate: {what}"))
}

/// Least-significant-bit-first reader.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}
impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            n: 0,
        }
    }
    fn refill(&mut self) {
        while self.n <= 56 {
            let Some(&byte) = self.data.get(self.pos) else {
                break;
            };
            self.buf |= u64::from(byte) << self.n;
            self.pos += 1;
            self.n += 8;
        }
    }
    fn bits(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if self.n < count {
            self.refill();
            if self.n < count {
                return Err(invalid("truncated stream"));
            }
        }
        let value = (self.buf & ((1u64 << count) - 1)) as u32;
        self.buf >>= count;
        self.n -= count;
        Ok(value)
    }
    /// Drops the bits left in the current byte and returns the byte position that follows.
    fn align(&mut self) -> usize {
        let drop = self.n % 8;
        self.buf >>= drop;
        self.n -= drop;
        let position = self.pos - (self.n / 8) as usize;
        self.buf = 0;
        self.n = 0;
        self.pos = position;
        position
    }
}

/// Canonical Huffman code: counts per length, symbols in code order, and a lookup table of
/// `symbol << 4 | length` for codes no longer than `FAST` (zero where none fits).
struct Huffman {
    count: [u16; MAX_BITS + 1],
    symbol: Vec<u16>,
    fast: Vec<u16>,
}
impl Huffman {
    /// Builds the code for `lengths` (one per symbol, zero for unused). Over-subscribed sets
    /// are rejected; incomplete ones are accepted and fail only if an unused code appears.
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut count = [0u16; MAX_BITS + 1];
        for &length in lengths {
            count[usize::from(length)] += 1;
        }
        count[0] = 0;
        let mut left = 1i32;
        for &c in &count[1..] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(invalid("over-subscribed code"));
            }
        }
        let mut offset = [0u16; MAX_BITS + 2];
        for length in 1..=MAX_BITS {
            offset[length + 1] = offset[length] + count[length];
        }
        let mut symbol = vec![0u16; usize::from(offset[MAX_BITS + 1])];
        let mut next = offset;
        for (s, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let slot = &mut next[usize::from(length)];
                symbol[usize::from(*slot)] = s as u16;
                *slot += 1;
            }
        }
        let mut fast = vec![0u16; 1 << FAST];
        let mut code = 0u32;
        let mut index = 0usize;
        for (length, &n) in count.iter().enumerate().take(FAST as usize + 1).skip(1) {
            for _ in 0..n {
                let reversed = code.reverse_bits() >> (32 - length);
                let entry = symbol[index] << 4 | length as u16;
                let mut slot = reversed as usize;
                while slot < fast.len() {
                    fast[slot] = entry;
                    slot += 1 << length;
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Ok(Self {
            count,
            symbol,
            fast,
        })
    }

    fn decode(&self, bits: &mut Bits) -> Result<u16> {
        if bits.n < FAST {
            bits.refill();
        }
        if bits.n >= FAST {
            let entry = self.fast[(bits.buf & ((1 << FAST) - 1)) as usize];
            if entry != 0 {
                let length = u32::from(entry & 15);
                bits.buf >>= length;
                bits.n -= length;
                return Ok(entry >> 4);
            }
        }
        // Bit-serial canonical decode: `code` is the value read so far, `first` the first code
        // of this length and `index` the position of that code's symbol.
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..=MAX_BITS {
            code |= bits.bits(1)? as i32;
            let count = i32::from(self.count[length]);
            if code - first < count {
                return Ok(self.symbol[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(invalid("unused code"))
    }
}

fn fixed() -> (Huffman, Huffman) {
    let mut lengths = [0u8; 288];
    lengths[..144].fill(8);
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths[280..].fill(8);
    (
        Huffman::new(&lengths).expect("fixed literal code"),
        Huffman::new(&[5; 30]).expect("fixed distance code"),
    )
}

fn dynamic(bits: &mut Bits) -> Result<(Huffman, Huffman)> {
    let literals = bits.bits(5)? as usize + 257;
    let distances = bits.bits(5)? as usize + 1;
    let codes = bits.bits(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Err(invalid("too many codes"));
    }
    let mut clen = [0u8; 19];
    for &at in &CLEN_ORDER[..codes] {
        clen[at] = bits.bits(3)? as u8;
    }
    let code = Huffman::new(&clen)?;
    let mut lengths = [0u8; 286 + 30];
    let total = literals + distances;
    let mut i = 0;
    while i < total {
        let symbol = code.decode(bits)?;
        let (value, repeat) = match symbol {
            0..=15 => (symbol as u8, 1),
            16 => {
                if i == 0 {
                    return Err(invalid("repeat without a length"));
                }
                (lengths[i - 1], 3 + bits.bits(2)? as usize)
            }
            17 => (0, 3 + bits.bits(3)? as usize),
            _ => (0, 11 + bits.bits(7)? as usize),
        };
        if i + repeat > total {
            return Err(invalid("lengths overflow"));
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    if lengths[256] == 0 {
        return Err(invalid("no end-of-block code"));
    }
    Ok((
        Huffman::new(&lengths[..literals])?,
        Huffman::new(&lengths[literals..total])?,
    ))
}

/// Decodes one compressed block; returns `false` once `limit` is reached.
fn block(
    bits: &mut Bits,
    out: &mut Vec<u8>,
    limit: usize,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<bool> {
    loop {
        let symbol = lit.decode(bits)?;
        match symbol {
            0..=255 => {
                if out.len() >= limit {
                    return Ok(false);
                }
                out.push(symbol as u8);
            }
            256 => return Ok(true),
            257..=285 => {
                let at = usize::from(symbol - 257);
                let length =
                    usize::from(LENGTH_BASE[at]) + bits.bits(u32::from(LENGTH_EXTRA[at]))? as usize;
                let d = usize::from(dist.decode(bits)?);
                if d >= 30 {
                    return Err(invalid("bad distance code"));
                }
                let distance =
                    usize::from(DIST_BASE[d]) + bits.bits(u32::from(DIST_EXTRA[d]))? as usize;
                if distance > out.len() {
                    return Err(invalid("distance before the start"));
                }
                let length = length.min(limit - out.len().min(limit));
                let start = out.len() - distance;
                for k in 0..length {
                    let byte = out[start + k];
                    out.push(byte);
                }
                if out.len() >= limit {
                    return Ok(false);
                }
            }
            _ => return Err(invalid("bad literal/length code")),
        }
    }
}

/// Decodes a raw DEFLATE stream into `out`, stopping at `limit` bytes of output. Returns the
/// number of input bytes consumed when the final block ends.
pub fn inflate(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<usize> {
    let mut bits = Bits::new(data);
    let mut tables: Option<(Huffman, Huffman)> = None;
    loop {
        let last = bits.bits(1)? == 1;
        match bits.bits(2)? {
            0 => {
                let at = bits.align();
                let header = data.get(at..at + 4).ok_or_else(|| invalid("truncated"))?;
                let length = usize::from(u16::from_le_bytes([header[0], header[1]]));
                let check = u16::from_le_bytes([header[2], header[3]]);
                if check != !(length as u16) {
                    return Err(invalid("stored length check"));
                }
                let start = at + 4;
                let available = data.len().saturating_sub(start);
                let room = limit.saturating_sub(out.len());
                let take = length.min(available).min(room);
                out.extend_from_slice(&data[start..start + take]);
                if take == room && room < length {
                    return Ok(start + take);
                }
                if take < length {
                    return Err(invalid("truncated stored block"));
                }
                bits.pos = start + length;
            }
            1 => {
                let (lit, dist) = tables.get_or_insert_with(fixed);
                if !block(&mut bits, out, limit, lit, dist)? {
                    return Ok(bits.pos);
                }
            }
            2 => {
                let (lit, dist) = dynamic(&mut bits)?;
                let more = block(&mut bits, out, limit, &lit, &dist)?;
                if !more {
                    return Ok(bits.pos);
                }
            }
            _ => return Err(invalid("reserved block type")),
        }
        if last {
            return Ok(bits.align());
        }
    }
}

/// Decodes a zlib stream (RFC 1950). The Adler-32 trailer is not checked.
pub fn zlib(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let [cmf, flg, ..] = *data else {
        return Err(Error::Invalid("zlib: truncated header".into()));
    };
    if cmf & 15 != 8 || cmf >> 4 > 7 || (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(Error::Invalid("zlib: bad header".into()));
    }
    if flg & 0x20 != 0 {
        return Err(Error::Unsupported("zlib: preset dictionary".into()));
    }
    inflate(&data[2..], out, limit).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_fixed_and_dynamic_blocks_decode() {
        // "hello" as a stored block.
        let stored = [1, 5, 0, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o'];
        let mut out = vec![];
        inflate(&stored, &mut out, 100).unwrap();
        assert_eq!(out, b"hello");
        let text: Vec<u8> = (0..5000u32).map(|i| (i * i % 251) as u8 ^ b'a').collect();
        for level in [1, 6, 9] {
            let packed = miniz_oxide::deflate::compress_to_vec_zlib(&text, level);
            let mut out = vec![];
            zlib(&packed, &mut out, usize::MAX).unwrap();
            assert_eq!(out, text, "level {level}");
        }
    }

    #[test]
    fn output_stops_at_the_limit() {
        let zeros = vec![0u8; 1 << 20];
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&zeros, 9);
        let mut out = vec![];
        zlib(&packed, &mut out, 1000).unwrap();
        assert_eq!(out.len(), 1000);
    }

    #[test]
    fn over_subscribed_and_reserved_streams_fail() {
        assert!(Huffman::new(&[1, 1, 1]).is_err());
        let mut out = vec![];
        assert!(inflate(&[0b111], &mut out, 10).is_err());
        assert!(zlib(&[0x78, 0x00], &mut out, 10).is_err());
    }
}
