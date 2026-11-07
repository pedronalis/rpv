//! Vorbis packet timing: only the identification and setup headers are parsed, enough to know the
//! block sizes of each mode and therefore the duration of every audio packet.
use rpv_core::{Error, Result};

pub const HEADER: u8 = 1;
pub const COMMENT: u8 = 2;
pub const SETUP: u8 = 4;

/// Reads bits most-significant first, the order used by the Vorbis setup header bitstream.
struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }
    fn left(&self) -> usize {
        self.data.len() * 8 - self.bit
    }
    fn read(&mut self, count: usize) -> Option<u32> {
        if count > 32 || count > self.left() {
            return None;
        }
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit >> 3];
            value = (value << 1) | ((byte >> (7 - (self.bit & 7))) & 1) as u32;
            self.bit += 1;
        }
        Some(value)
    }
    fn skip(&mut self, count: usize) {
        self.bit = (self.bit + count).min(self.data.len() * 8);
    }
    fn position(&self) -> usize {
        self.bit
    }
    fn seek(&mut self, bit: usize) {
        self.bit = bit.min(self.data.len() * 8);
    }
}

pub struct Parser {
    blocksize: [usize; 2],
    mode_count: usize,
    mode_mask: u8,
    prev_mask: u8,
    mode_blocksize: [bool; 64],
    previous: usize,
}

/// Splits Vorbis extradata in either layout FFmpeg accepts: the Xiph lacing written for the first
/// link, or the three big-endian 16-bit lengths written for a chained link.
pub fn split_headers(data: &[u8]) -> Option<[&[u8]; 3]> {
    if data.len() >= 6 && u16::from_be_bytes([data[0], data[1]]) == 30 {
        let mut at = 0usize;
        let mut headers = [&[][..]; 3];
        for slot in &mut headers {
            let len = usize::from(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
            at += 2;
            let end = at.checked_add(len)?;
            *slot = data.get(at..end)?;
            at = end;
        }
        return Some(headers);
    }
    if data.len() >= 3 && data[0] == 2 {
        let mut at = 1;
        let mut len = [0usize; 2];
        for slot in &mut len {
            let mut value = 0usize;
            loop {
                let byte = *data.get(at)?;
                at += 1;
                value += byte as usize;
                if byte != 255 {
                    break;
                }
            }
            *slot = value;
        }
        let rest = data.len() - at;
        if len[0] + len[1] > rest {
            return None;
        }
        let third = rest - len[0] - len[1];
        let mut start = at;
        let mut headers = [&[][..]; 3];
        for (i, count) in [len[0], len[1], third].into_iter().enumerate() {
            headers[i] = data.get(start..start + count)?;
            start += count;
        }
        return Some(headers);
    }
    None
}

fn identifier(parser: &mut Parser, data: &[u8]) -> Result<()> {
    if data.len() < 30 || data[0] != 1 || &data[1..7] != b"vorbis" {
        return Err(Error::Invalid(
            "invalid Vorbis identification header".into(),
        ));
    }
    if data[29] & 1 == 0 {
        return Err(Error::Invalid("invalid Vorbis framing bit".into()));
    }
    parser.blocksize = [1 << (data[28] & 0x0f), 1 << (data[28] >> 4)];
    Ok(())
}

fn setup(parser: &mut Parser, data: &[u8]) -> Result<()> {
    if data.len() < 7 || data[0] != 5 || &data[1..7] != b"vorbis" {
        return Err(Error::Invalid("invalid Vorbis setup header".into()));
    }
    let reverse: Vec<u8> = data.iter().rev().copied().collect();
    let mut bits = Bits::new(&reverse);
    let mut framing = 0;
    while bits.left() > 97 {
        if bits.read(1) == Some(1) {
            framing = bits.position();
            break;
        }
    }
    if framing == 0 {
        return Err(Error::Invalid("invalid Vorbis setup header".into()));
    }
    let mut count = 0usize;
    let mut last = 0usize;
    while bits.left() >= 97 {
        if bits.read(8).is_none_or(|v| v > 63)
            || bits.read(16) != Some(0)
            || bits.read(16) != Some(0)
        {
            break;
        }
        bits.skip(1);
        count += 1;
        if count > 64 {
            break;
        }
        let saved = bits.position();
        if bits.read(6).map(|v| v as usize + 1) == Some(count) {
            last = count;
        }
        bits.seek(saved);
    }
    if last == 0 || last > 63 {
        return Err(Error::Invalid("invalid Vorbis mode count".into()));
    }
    parser.mode_count = last;
    let width = (usize::BITS - (last - 1).leading_zeros()) as usize;
    parser.mode_mask = (((1u16 << width) - 1) << 1) as u8;
    parser.prev_mask = parser.mode_mask | 0x1;
    parser.prev_mask += 1;
    bits.seek(framing);
    for i in (0..last).rev() {
        bits.skip(40);
        parser.mode_blocksize[i] = bits.read(1) == Some(1);
    }
    parser.previous = parser.blocksize[parser.mode_blocksize[0] as usize];
    Ok(())
}

impl Parser {
    pub fn new(extradata: &[u8]) -> Result<Self> {
        let headers = split_headers(extradata)
            .ok_or_else(|| Error::Invalid("corrupt Vorbis extradata".into()))?;
        let mut parser = Self {
            blocksize: [0; 2],
            mode_count: 0,
            mode_mask: 0,
            prev_mask: 0,
            mode_blocksize: [false; 64],
            previous: 0,
        };
        identifier(&mut parser, headers[0])?;
        setup(&mut parser, headers[2])?;
        Ok(parser)
    }
    pub fn reset(&mut self) {
        self.previous = self.blocksize[self.mode_blocksize[0] as usize];
    }
    /// Returns the packet duration and sets `flags` to HEADER, COMMENT or SETUP for a header packet.
    pub fn frame(&mut self, data: &[u8], flags: &mut u8) -> Result<usize> {
        *flags = 0;
        if data.is_empty() {
            return Ok(0);
        }
        if data[0] & 1 != 0 {
            *flags = match data[0] {
                1 => HEADER,
                3 => COMMENT,
                5 => SETUP,
                _ => 0,
            };
            return Ok(0);
        }
        let mode = if self.mode_count <= 1 {
            0
        } else {
            ((data[0] & self.mode_mask) >> 1) as usize
        };
        if mode >= self.mode_count {
            return Err(Error::Invalid("invalid Vorbis mode".into()));
        }
        let mut previous = self.previous;
        if self.mode_blocksize[mode] {
            let flag = usize::from(data[0] & self.prev_mask != 0);
            previous = self.blocksize[flag];
        }
        let current = self.blocksize[self.mode_blocksize[mode] as usize];
        self.previous = current;
        Ok((previous + current) >> 2)
    }
}
