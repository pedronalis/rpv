//! Bounded byte readers shared by native container parsers.
use crate::{Error, Result};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
pub const MAX_ELEMENT: u64 = 64 * 1024 * 1024;
/// Initial read-ahead for random seeks / header probes, doubling up to `READ_AHEAD_MAX` on
/// sequential forward streaming or backward scans.
const READ_AHEAD_MIN: usize = 64 * 1024;
const READ_AHEAD_MAX: usize = 2 * 1024 * 1024;
enum Source {
    File { file: File, pos: u64 },
    Memory(Vec<u8>),
}
pub struct Input {
    source: Source,
    pub len: u64,
    buf_at: u64,
    buf: Vec<u8>,
    window: usize,
}
impl Input {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            source: Source::File { file, pos: 0 },
            len,
            buf_at: 0,
            buf: Vec::new(),
            window: READ_AHEAD_MIN,
        })
    }
    pub fn memory(data: Vec<u8>) -> Self {
        let len = data.len() as u64;
        Self {
            source: Source::Memory(data),
            len,
            buf_at: 0,
            buf: Vec::new(),
            window: READ_AHEAD_MIN,
        }
    }
    fn ensure_bounds(&self, at: u64, len: u64) -> Result<()> {
        if len > MAX_ELEMENT || at.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(invalid("element exceeds input or allocation limit"));
        }
        Ok(())
    }
    pub fn read_slice(&mut self, at: u64, len: usize) -> Result<&[u8]> {
        self.ensure_bounds(at, len as u64)?;
        if len == 0 {
            return Ok(&[]);
        }
        match &mut self.source {
            Source::Memory(data) => {
                let start = at as usize;
                Ok(&data[start..start + len])
            }
            Source::File { file, pos } => {
                let end = at + len as u64;
                let buf_end = self.buf_at.saturating_add(self.buf.len() as u64);
                if at >= self.buf_at && end <= buf_end {
                    let off = (at - self.buf_at) as usize;
                    return Ok(&self.buf[off..off + len]);
                }
                let (fill_at, avail) = if len <= READ_AHEAD_MAX {
                    // Sequential forward or short backward progress doubles the read-ahead up to 2 MiB;
                    // random seeks reset to 64 KiB so metadata/Cues probes never over-read.
                    let sequential = !self.buf.is_empty()
                        && at >= self.buf_at
                        && at <= buf_end.saturating_add(READ_AHEAD_MIN as u64);
                    let backward = !self.buf.is_empty()
                        && at < self.buf_at
                        && self.buf_at - at <= READ_AHEAD_MIN as u64;
                    self.window = if sequential || backward {
                        (self.window.saturating_mul(2)).min(READ_AHEAD_MAX)
                    } else {
                        READ_AHEAD_MIN
                    };
                    let want = self.window.max(len).min(READ_AHEAD_MAX);
                    let fill_at = if backward {
                        let end_want = end.max(self.buf_at).min(self.len);
                        end_want.saturating_sub(want as u64).min(at)
                    } else {
                        at
                    };
                    let avail = (self.len - fill_at).min(want as u64) as usize;
                    if self.buf.capacity() > READ_AHEAD_MAX * 2 {
                        self.buf.shrink_to(READ_AHEAD_MAX);
                    }
                    (fill_at, avail)
                } else {
                    self.window = READ_AHEAD_MIN;
                    (at, len)
                };
                self.buf.resize(avail, 0);
                if let Err(err) = read_file_exact(file, pos, fill_at, &mut self.buf) {
                    self.buf.clear();
                    return Err(err);
                }
                self.buf_at = fill_at;
                let off = (at - fill_at) as usize;
                Ok(&self.buf[off..off + len])
            }
        }
    }
    pub fn read_exact_array<const N: usize>(&mut self, at: u64) -> Result<[u8; N]> {
        Ok(self.read_slice(at, N)?.try_into().unwrap())
    }
    pub fn read_into(&mut self, at: u64, dst: &mut [u8]) -> Result<()> {
        self.ensure_bounds(at, dst.len() as u64)?;
        if dst.is_empty() {
            return Ok(());
        }
        if matches!(self.source, Source::Memory(_)) || dst.len() <= READ_AHEAD_MAX {
            let slice = self.read_slice(at, dst.len())?;
            dst.copy_from_slice(slice);
            return Ok(());
        }
        match &mut self.source {
            Source::File { file, pos } => read_file_exact(file, pos, at, dst),
            Source::Memory(_) => unreachable!(),
        }
    }
    pub fn read(&mut self, at: u64, len: u64) -> Result<Vec<u8>> {
        self.ensure_bounds(at, len)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if matches!(self.source, Source::Memory(_)) || len <= READ_AHEAD_MAX as u64 {
            return Ok(self.read_slice(at, len as usize)?.to_vec());
        }
        let mut bytes = vec![0; len as usize];
        self.read_into(at, &mut bytes)?;
        Ok(bytes)
    }
    pub fn ebml(&mut self, at: u64, end: u64) -> Result<Element> {
        if at >= end {
            return Err(Error::Eof);
        }
        let data = self.read_slice(at, (end - at).min(16) as usize)?;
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
fn read_file_exact(file: &mut File, pos: &mut u64, at: u64, dst: &mut [u8]) -> Result<()> {
    if *pos != at
        && let Err(err) = file.seek(SeekFrom::Start(at))
    {
        *pos = u64::MAX;
        return Err(err.into());
    }
    if let Err(err) = file.read_exact(dst) {
        *pos = u64::MAX;
        return Err(err.into());
    }
    *pos = at + dst.len() as u64;
    Ok(())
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

    #[test]
    fn backward_scan_and_zero_copy_slice_helpers_match_memory() {
        let len = 512 * 1024;
        let data: Vec<u8> = (0..len).map(|i| ((i * 73 + 5) & 0xff) as u8).collect();
        let path = std::env::temp_dir().join(format!("rpv-input-back-{}.bin", std::process::id()));
        std::fs::write(&path, &data).unwrap();
        let mut file_in = Input::open(&path).unwrap();
        let mut mem_in = Input::memory(data);
        let mut pos = (len - 188) as u64;
        // First read establishes a buffer near the tail; subsequent 188B backward steps must align
        // behind `pos` and hit cache cleanly across window boundaries.
        for _ in 0..800 {
            let f_arr = file_in.read_exact_array::<188>(pos).unwrap();
            let m_arr = mem_in.read_exact_array::<188>(pos).unwrap();
            assert_eq!(f_arr, m_arr);
            assert_eq!(
                file_in.read_slice(pos, 64).unwrap(),
                mem_in.read_slice(pos, 64).unwrap()
            );
            pos -= 188;
        }
        let mut buf = vec![0u8; 320];
        file_in.read_into(1234, &mut buf).unwrap();
        assert_eq!(buf.as_slice(), mem_in.read_slice(1234, 320).unwrap());
        assert!(file_in.read_exact_array::<8>(len as u64 - 4).is_err());
        assert!(file_in.read_slice(u64::MAX - 2, 8).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
