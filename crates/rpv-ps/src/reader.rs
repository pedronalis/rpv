//! Buffered positional reads over an [`Input`].
use rpv_core::{Error, Result, container::Input};

const CHUNK: u64 = 64 * 1024;

pub struct Reader {
    input: Input,
    block: Vec<u8>,
    at: u64,
}

impl Reader {
    pub fn new(input: Input) -> Self {
        Self {
            input,
            block: Vec::new(),
            at: 0,
        }
    }

    pub fn len(&self) -> u64 {
        self.input.len
    }

    /// Bytes in `[at, at + len)`, or [`Error::Eof`] when the range crosses the file end.
    pub fn read(&mut self, at: u64, len: usize) -> Result<&[u8]> {
        let end = at
            .checked_add(len as u64)
            .ok_or_else(|| Error::Invalid("read offset overflow".into()))?;
        if len == 0 {
            return Ok(&[]);
        }
        if end > self.input.len {
            return Err(Error::Eof);
        }
        if at < self.at || end > self.at + self.block.len() as u64 {
            let want = CHUNK.max(len as u64).min(self.input.len - at);
            self.block = self.input.read(at, want)?;
            self.at = at;
        }
        let start = (at - self.at) as usize;
        self.block
            .get(start..start + len)
            .ok_or_else(|| Error::Invalid("short read".into()))
    }

    pub fn vec(&mut self, at: u64, len: usize) -> Result<Vec<u8>> {
        Ok(self.read(at, len)?.to_vec())
    }
}
