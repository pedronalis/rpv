//! MSB-first bit reader with FFmpeg's checked-reader semantics: reads past the end return
//! zero bits and the position stops eight bits after the end, so a truncated frame decodes
//! with zeros instead of failing halfway.

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    index: usize,
    size: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            index: 0,
            size: data.len() * 8,
        }
    }

    fn bit_at(&self, at: usize) -> u32 {
        match self.data.get(at >> 3) {
            Some(byte) => u32::from(byte >> (7 - (at & 7)) & 1),
            None => 0,
        }
    }

    /// The next `count` bits (at most 32) without consuming them.
    pub fn show(&self, count: u32) -> u32 {
        (0..count as usize).fold(0, |value, offset| {
            (value << 1) | self.bit_at(self.index + offset)
        })
    }

    pub fn read(&mut self, count: u32) -> u32 {
        let value = self.show(count);
        self.skip(count as usize);
        value
    }

    pub fn read1(&mut self) -> bool {
        self.read(1) != 0
    }

    pub fn skip(&mut self, count: usize) {
        self.index = self.index.saturating_add(count).min(self.size + 8);
    }

    /// Bits left before the end; negative once a read ran past it.
    pub fn left(&self) -> isize {
        self.size as isize - self.index as isize
    }

    pub fn position(&self) -> usize {
        self.index
    }
}
