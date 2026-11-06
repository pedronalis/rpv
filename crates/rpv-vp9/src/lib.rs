//! Owned VP9 headers, superframe framing and reference events, without device access.
#![forbid(unsafe_code)]
pub mod data;
pub mod header;
mod state;
use rpv_core::{Error, Result};
pub use state::Parser;
use std::sync::Arc;
pub(crate) fn invalid(s: &str) -> Error {
    Error::Invalid(s.into())
}
pub fn superframes(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
        return Err(invalid("VP9 packet size"));
    }
    let marker = bytes[bytes.len() - 1];
    if marker & 0xe0 != 0xc0 {
        return Ok(vec![bytes]);
    }
    let frames = (marker & 7) as usize + 1;
    let mag = ((marker >> 3) & 3) as usize + 1;
    let size = 2 + frames * mag;
    if size > bytes.len() || bytes[bytes.len() - size] != marker {
        return Ok(vec![bytes]);
    }
    let end = bytes.len() - size;
    let mut out = Vec::new();
    let mut at = 0usize;
    for i in 0..frames {
        let mut n = 0usize;
        for j in 0..mag {
            n |= (bytes[end + 1 + i * mag + j] as usize) << (j * 8);
        }
        let next = at
            .checked_add(n)
            .filter(|&v| v <= end)
            .ok_or_else(|| invalid("VP9 superframe size overflow"))?;
        if n == 0 {
            return Err(invalid("VP9 empty superframe member"));
        }
        out.push(&bytes[at..next]);
        at = next;
    }
    if at != end {
        return Err(invalid("VP9 superframe has unclaimed bytes"));
    }
    Ok(out)
}
#[derive(Clone, Debug)]
pub struct Parameters {
    pub profile: u8,
    pub depth: u8,
    pub width: u32,
    pub height: u32,
    pub color: ash::vk::native::StdVideoVP9ColorConfig,
}
pub type Params = Arc<Parameters>;
#[derive(Clone, Debug)]
pub struct Picture {
    pub header: Arc<header::Header>,
    pub bitstream: Vec<u8>,
    pub offsets: Vec<u32>,
    pub sizes: Vec<u32>,
    pub compressed_header_offset: u32,
    pub tiles_offset: u32,
    pub slot: u8,
    pub references: Vec<u8>,
    pub reference_slots: [i32; 3],
    pub pts: i64,
    pub missing: bool,
}
#[derive(Clone, Debug)]
pub enum Event {
    Params(Params),
    Decode(Picture),
    Output { slot: u8, pts: i64 },
    Free { slot: u8 },
}
