#![forbid(unsafe_code)]
//! H.264 syntax and reference management; no device or decoder dependency.

use rpv_core::{Error, Result};
pub mod syntax;

pub fn nal_units(data: &[u8], length_size: usize) -> Result<Vec<&[u8]>> {
    if length_size > 4 {
        return Err(Error::Invalid("invalid NAL length size".into()));
    }
    let mut units = Vec::new();
    if length_size != 0 {
        let mut at = 0;
        while at < data.len() {
            let size =
                rpv_core::container::uint(rpv_core::container::take(data, &mut at, length_size)?)?
                    as usize;
            let nal = rpv_core::container::take(data, &mut at, size)?;
            if !nal.is_empty() {
                units.push(nal);
            }
        }
    } else {
        let starts: Vec<_> = data
            .windows(3)
            .enumerate()
            .filter(|(_, w)| *w == [0, 0, 1])
            .map(|(i, _)| i)
            .collect();
        if starts.is_empty() || data[..starts[0]].iter().any(|&b| b != 0) {
            return Err(Error::Invalid("missing Annex B start code".into()));
        }
        for (i, &at) in starts.iter().enumerate() {
            let mut end = starts.get(i + 1).copied().unwrap_or(data.len());
            while end > at + 3 && data[end - 1] == 0 {
                end -= 1;
            }
            if end > at + 3 {
                units.push(&data[at + 3..end]);
            }
        }
    }
    if units.len() > 65536 || units.iter().any(|n| n[0] & 0x80 != 0) {
        return Err(Error::Invalid("invalid NAL header or count".into()));
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_and_avcc_keep_payload_and_reject_partial_lengths() {
        let expected = vec![&[0x67, 0x12][..], &[0x68, 0x34][..]];
        assert_eq!(
            nal_units(&[0, 0, 0, 1, 0x67, 0x12, 0, 0, 1, 0x68, 0x34, 0, 0], 0).unwrap(),
            expected
        );
        assert_eq!(
            nal_units(&[0, 2, 0x67, 0x12, 0, 2, 0x68, 0x34], 2).unwrap(),
            expected
        );
        assert!(nal_units(&[0, 5, 0x67], 2).is_err());
        assert!(nal_units(&[1, 0x67, 0], 2).is_err());
        assert!(nal_units(&[0x67], 0).is_err());
    }
}

#[derive(Clone, Debug)]
pub struct Params {
    pub sps: std::sync::Arc<syntax::Sps>,
    pub pps: std::sync::Arc<syntax::Pps>,
}
#[derive(Clone, Debug)]
pub struct Picture {
    pub header: ash::vk::native::StdVideoDecodeH264PictureInfo,
    pub bitstream: Vec<u8>,
    pub offsets: Vec<u32>,
    pub slot: u8,
    pub references: Vec<(u8, ash::vk::native::StdVideoDecodeH264ReferenceInfo)>,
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
mod state;
pub use state::Parser;

mod std_params;
