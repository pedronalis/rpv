//! Bounded low-overhead OBUs; payloads always borrow their original bytes.
use rpv_core::{Error, Result};
#[derive(Debug)]
pub struct Obu<'a> {
    pub kind: u8,
    pub temporal: u8,
    pub spatial: u8,
    pub payload: &'a [u8],
    pub bytes: &'a [u8],
    pub offset: usize,
    pub header_size: usize,
}
fn invalid() -> Error {
    Error::Invalid("invalid or truncated AV1 OBU".into())
}
pub fn leb(data: &[u8], at: &mut usize) -> Result<usize> {
    let mut value = 0u64;
    for n in 0..8 {
        let b = *data.get(*at).ok_or_else(invalid)?;
        *at += 1;
        value |= ((b & 127) as u64) << (7 * n);
        if b & 128 == 0 {
            return usize::try_from(value).map_err(|_| invalid());
        }
    }
    Err(invalid())
}
pub fn parse(data: &[u8]) -> Result<Vec<Obu<'_>>> {
    if data.len() > 64 * 1024 * 1024 {
        return Err(invalid());
    }
    let (mut at, mut out) = (0, Vec::new());
    while at < data.len() {
        if out.len() >= 65536 {
            return Err(invalid());
        }
        let start = at;
        let h = data[at];
        at += 1;
        if h & 0x81 != 0 {
            return Err(invalid());
        }
        let (mut temporal, mut spatial) = (0, 0);
        if h & 4 != 0 {
            let e = *data.get(at).ok_or_else(invalid)?;
            at += 1;
            if e & 7 != 0 {
                return Err(invalid());
            }
            temporal = e >> 5;
            spatial = (e >> 3) & 3;
        }
        let size = if h & 2 != 0 {
            leb(data, &mut at)?
        } else {
            data.len() - at
        };
        let end = at
            .checked_add(size)
            .filter(|&v| v <= data.len())
            .ok_or_else(invalid)?;
        out.push(Obu {
            kind: (h >> 3) & 15,
            temporal,
            spatial,
            payload: &data[at..end],
            bytes: &data[start..end],
            offset: start,
            header_size: at - start,
        });
        at = end;
    }
    Ok(out)
}
