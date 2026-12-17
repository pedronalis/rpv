//! Positional reads backed directly by [`Input`].
use rpv_core::{Error, Result, container::Input};

pub struct Reader {
    input: Input,
}

impl Reader {
    pub fn new(input: Input) -> Self {
        Self { input }
    }

    pub fn len(&self) -> u64 {
        self.input.len
    }

    /// Bytes in `[at, at + len)`, or [`Error::Eof`] when the range crosses the file end.
    pub fn read(&mut self, at: u64, len: usize) -> Result<&[u8]> {
        let end = at
            .checked_add(len as u64)
            .ok_or_else(|| Error::Invalid("read offset overflow".into()))?;
        if end > self.input.len {
            return Err(Error::Eof);
        }
        self.input.read_slice(at, len)
    }

    pub fn array<const N: usize>(&mut self, at: u64) -> Result<[u8; N]> {
        let end = at
            .checked_add(N as u64)
            .ok_or_else(|| Error::Invalid("read offset overflow".into()))?;
        if end > self.input.len {
            return Err(Error::Eof);
        }
        self.input.read_exact_array(at)
    }

    pub fn vec(&mut self, at: u64, len: usize) -> Result<Vec<u8>> {
        if len as u64 > rpv_core::container::MAX_ELEMENT {
            return Err(Error::Invalid("read exceeds allocation limit".into()));
        }
        let end = at
            .checked_add(len as u64)
            .ok_or_else(|| Error::Invalid("read offset overflow".into()))?;
        if end > self.input.len {
            return Err(Error::Eof);
        }
        self.input.read(at, len as u64)
    }
}
