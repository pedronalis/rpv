//! Bounded byte readers shared by native container parsers.
use crate::{Error, Result};
use std::{
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    path::Path,
};
pub const MAX_ELEMENT: u64 = 64 * 1024 * 1024;
/// Initial read-ahead for random seeks / header probes, doubling up to `READ_AHEAD_MAX` on
/// sequential forward streaming to amortize spinning-HDD and FUSE/NTFS read latency.
const READ_AHEAD_MIN: usize = 64 * 1024;
const READ_AHEAD_MAX: usize = 2 * 1024 * 1024;
trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}
pub struct Input {
    reader: Box<dyn ReadSeek>,
    pub len: u64,
    buffered: bool,
    buf_at: u64,
    buf: Vec<u8>,
    window: usize,
}
impl Input {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            reader: Box::new(file),
            len,
            buffered: true,
            buf_at: 0,
            buf: Vec::new(),
            window: READ_AHEAD_MIN,
        })
    }
    pub fn memory(data: Vec<u8>) -> Self {
        let len = data.len() as u64;
        Self {
            reader: Box::new(Cursor::new(data)),
            len,
            buffered: false,
            buf_at: 0,
            buf: Vec::new(),
            window: READ_AHEAD_MIN,
        }
    }
    pub fn read(&mut self, at: u64, len: u64) -> Result<Vec<u8>> {
        if len > MAX_ELEMENT || at.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(invalid("element exceeds input or allocation limit"));
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let end = at + len;
        let buf_end = self.buf_at.saturating_add(self.buf.len() as u64);
        if self.buffered && at >= self.buf_at && end <= buf_end {
            let off = (at - self.buf_at) as usize;
            return Ok(self.buf[off..off + len as usize].to_vec());
        }
        if self.buffered && len <= READ_AHEAD_MAX as u64 {
            // Sequential forward progress (overlapping tail or advancing within 64 KiB past
            // the previous window) doubles the read-ahead up to 2 MiB; random seeks reset to
            // 64 KiB so metadata/Cues probes never over-read.
            let sequential = !self.buf.is_empty()
                && at >= self.buf_at
                && at <= buf_end.saturating_add(READ_AHEAD_MIN as u64);
            self.window = if sequential {
                (self.window.saturating_mul(2)).min(READ_AHEAD_MAX)
            } else {
                READ_AHEAD_MIN
            };
            let want = self.window.max(len as usize).min(READ_AHEAD_MAX);
            let avail = (self.len - at).min(want as u64) as usize;
            self.buf.resize(avail, 0);
            if let Err(err) = self
                .reader
                .seek(SeekFrom::Start(at))
                .and_then(|_| self.reader.read_exact(&mut self.buf))
            {
                self.buf.clear();
                return Err(err.into());
            }
            self.buf_at = at;
            return Ok(self.buf[..len as usize].to_vec());
        }
        let mut bytes = vec![0; len as usize];
        self.reader.seek(SeekFrom::Start(at))?;
        self.reader.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    pub fn ebml(&mut self, at: u64, end: u64) -> Result<Element> {
        if at >= end {
            return Err(Error::Eof);
        }
        let data = self.read(at, (end - at).min(16))?;
        let mut cursor = 0;
        let (id, id_len) = vint(&data, &mut cursor, true)?;
        if id_len > 4 {
            return Err(invalid("EBML ID exceeds four bytes"));
        }
        let (size, size_len) = vint(&data, &mut cursor, false)?;
        let unknown = size == (1u64 << (7 * size_len)) - 1;
        let data_at = at + cursor as u64;
        let next = if unknown {
            end
        } else {
            data_at
                .checked_add(size)
                .filter(|&v| v <= end)
                .ok_or_else(|| invalid("truncated EBML element"))?
        };
        Ok(Element {
            id,
            data: data_at,
            end: next,
            unknown,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Element {
    pub id: u64,
    pub data: u64,
    pub end: u64,
    pub unknown: bool,
}
pub fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
pub fn take<'a>(data: &'a [u8], at: &mut usize, count: usize) -> Result<&'a [u8]> {
    let end = at
        .checked_add(count)
        .ok_or_else(|| invalid("byte offset overflow"))?;
    let bytes = data
        .get(*at..end)
        .ok_or_else(|| invalid("truncated bytes"))?;
    *at = end;
    Ok(bytes)
}
pub fn vint(data: &[u8], at: &mut usize, id: bool) -> Result<(u64, usize)> {
    let first = take(data, at, 1)?[0];
    if first == 0 {
        return Err(invalid("zero EBML vint"));
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(invalid("oversize EBML vint"));
    }
    let mut value = if id {
        first as u64
    } else {
        (first & (0xffu16 >> len) as u8) as u64
    };
    for &b in take(data, at, len - 1)? {
        value = (value << 8) | b as u64;
    }
    Ok((value, len))
}
pub fn elements(data: &[u8]) -> Result<Vec<(u64, &[u8])>> {
    let mut result = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let (id, _) = vint(data, &mut at, true)?;
        let (size, _) = vint(data, &mut at, false)?;
        let len = usize::try_from(size).map_err(|_| invalid("EBML size overflow"))?;
        let child = take(data, &mut at, len)?;
        result.push((id, child));
        if result.len() > 1_000_000 {
            return Err(invalid("too many elements"));
        }
    }
    Ok(result)
}
pub fn uint(data: &[u8]) -> Result<u64> {
    if data.len() > 8 {
        return Err(invalid("integer too large"));
    }
    Ok(data.iter().fold(0, |v, &b| (v << 8) | b as u64))
}
pub fn float(data: &[u8]) -> Result<f64> {
    let value = match data.len() {
        4 => f32::from_be_bytes(data.try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(data.try_into().unwrap()),
        _ => return Err(invalid("invalid float size")),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid("non-finite float"))
    }
}
pub fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data)
        .trim_end_matches('\0')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eight_byte_sizes_and_unknown_sizes_do_not_shift_a_byte_by_eight() {
        assert_eq!(
            vint(&[1, 0, 0, 0, 0, 0, 0, 0], &mut 0, false).unwrap(),
            (0, 8)
        );
        assert_eq!(
            vint(&[1, 255, 255, 255, 255, 255, 255, 255], &mut 0, false).unwrap(),
            ((1u64 << 56) - 1, 8)
        );
        assert!(vint(&[0], &mut 0, false).is_err());
    }

    #[test]
    fn buffered_file_input_matches_memory_across_hits_misses_and_large_reads() {
        let len = READ_AHEAD_MAX + 128 * 1024;
        let data: Vec<u8> = (0..len).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();
        let path = std::env::temp_dir().join(format!("rpv-input-buf-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        let mut file_in = Input::open(&path).unwrap();
        let mut mem_in = Input::memory(data);
        // Sequential misses grow the read-ahead window up to READ_AHEAD_MAX; random seeks reset.
        let mut seq_at = 0_u64;
        while seq_at < (READ_AHEAD_MIN * 8) as u64 {
            assert_eq!(
                file_in.read(seq_at, 32).unwrap(),
                mem_in.read(seq_at, 32).unwrap()
            );
            seq_at += READ_AHEAD_MIN as u64;
        }
        assert!(file_in.window > READ_AHEAD_MIN);
        for &(at, count) in &[
            (0_u64, 0_u64),
            (0, 12),
            (12, 8),
            (4096, 16),
            (READ_AHEAD_MIN as u64 - 8, 24),
            (READ_AHEAD_MIN as u64 + 100, 32),
            (10, (READ_AHEAD_MAX + 512) as u64),
            (64, 16),
            ((len - 7) as u64, 7),
        ] {
            assert_eq!(
                file_in.read(at, count).unwrap(),
                mem_in.read(at, count).unwrap(),
                "mismatch at ({at}, {count})"
            );
        }
        assert_eq!(file_in.window, READ_AHEAD_MIN);
        assert!(file_in.read(len as u64, 1).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
