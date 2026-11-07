//! MPEG-4/MPEG-1/MPEG-2 picture headers needed for AVI timestamps.
//!
//! AVI gives every chunk a decode timestamp but no presentation timestamp. FFmpeg derives
//! the PTS from the picture type and the `low_delay`/B-frame flags it parsed from the
//! sequence headers. Only the few header fields that decision needs are read here.
use rpv_core::Codec;

#[derive(Clone, Copy, Debug, Default)]
pub struct Picture {
    /// MPEG picture coding type: 1 = I, 2 = P, 3 = B, 4 = S/D.
    pub pict_type: Option<u8>,
    /// `true` when the stream promises no reordering (no B-frames).
    pub low_delay: Option<bool>,
    /// A VOL control block (and therefore an explicit `low_delay` bit) was present.
    pub vol_control: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Scan {
    pub vops: usize,
    pub second_vop: Option<usize>,
    pub packed_marker: Option<usize>,
}

fn start_codes(data: &[u8], code: u8) -> impl Iterator<Item = usize> + '_ {
    data.windows(4)
        .enumerate()
        .filter(move |(_, w)| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] == code)
        .map(|(i, _)| i + 4)
}

fn first_start(data: &[u8], code: u8) -> Option<usize> {
    start_codes(data, code).next()
}

/// Inspect the first picture header in a chunk, plus any VOL/sequence header it carries.
pub fn inspect(codec: &Codec, data: &[u8]) -> Picture {
    match codec {
        Codec::Mpeg4Asp => inspect_mpeg4(data),
        Codec::Mpeg1 | Codec::Mpeg2 => inspect_mpeg12(data),
        _ => Picture::default(),
    }
}

fn inspect_mpeg4(data: &[u8]) -> Picture {
    let mut picture = Picture::default();
    if let Some(at) = first_start(data, 0xb6)
        && let Some(&b) = data.get(at)
    {
        picture.pict_type = Some(((b >> 6) & 3) + 1);
    }
    // The VOL normally lives in extradata; look for one in the packet too so files that
    // start with an in-band VOL still get the right `low_delay`.
    if let Some(at) = first_start(data, 0x20)
        && let Some((control, low_delay)) = vol(data.get(at..).unwrap_or(&[]))
    {
        picture.low_delay = Some(low_delay);
        picture.vol_control = control;
    }
    picture
}

fn inspect_mpeg12(data: &[u8]) -> Picture {
    let mut picture = Picture::default();
    for pos in start_codes(data, 0x00) {
        if let Some(&b) = data.get(pos + 1) {
            picture.pict_type = Some((b >> 3) & 7);
            break;
        }
    }
    for pos in start_codes(data, 0xb5) {
        let payload = data.get(pos..).unwrap_or(&[]);
        if payload.len() >= 6 && payload[0] >> 4 == 1 {
            picture.low_delay = Some(payload[5] >> 7 == 0);
            picture.vol_control = true;
            break;
        }
    }
    picture
}

/// `low_delay` from an MPEG-4 VOL header, if present.
pub fn vol_low_delay(data: &[u8]) -> Option<(bool, bool)> {
    let at = first_start(data, 0x20)?;
    vol(data.get(at..)?)
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn bits(&mut self, count: usize) -> Option<u32> {
        if self.bit + count > self.data.len() * 8 {
            return None;
        }
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit / 8];
            let shift = 7 - (self.bit % 8);
            value = (value << 1) | u32::from((byte >> shift) & 1);
            self.bit += 1;
        }
        Some(value)
    }
}

fn vol(data: &[u8]) -> Option<(bool, bool)> {
    let mut bits = Bits::new(data);
    bits.bits(1)?; // random_accessible_vol
    let vo_type = bits.bits(8)?;
    if bits.bits(1)? != 0 {
        bits.bits(4)?; // vo_ver_id
        bits.bits(3)?; // vo_priority
    }
    let aspect = bits.bits(4)?;
    if aspect == 15 {
        bits.bits(8)?;
        bits.bits(8)?;
    }
    let control = bits.bits(1)? != 0;
    let low_delay = if control {
        bits.bits(2)?; // chroma_format
        let low_delay = bits.bits(1)? != 0;
        if bits.bits(1)? != 0 {
            // vbv_parameters
            bits.bits(15)?;
            bits.bits(1)?;
            bits.bits(15)?;
            bits.bits(1)?;
            bits.bits(15)?;
            bits.bits(1)?;
            bits.bits(3)?;
            bits.bits(11)?;
            bits.bits(1)?;
            bits.bits(15)?;
            bits.bits(1)?;
        }
        low_delay
    } else {
        // Simple and Advanced Simple profiles imply low delay unless overridden.
        vo_type == 1 || vo_type == 17
    };
    Some((control, low_delay))
}

/// Length of the leading headers FFmpeg lifts as MPEG-4 extradata: everything before the
/// first group-of-pictures or VOP start code.
pub fn extradata_len(data: &[u8]) -> Option<usize> {
    for (i, w) in data.windows(4).enumerate() {
        if w == [0, 0, 1, 0xb3] || w == [0, 0, 1, 0xb6] {
            return (i > 4).then_some(i);
        }
    }
    None
}

/// Position of VOP start codes and of a trailing DivX `p` marker, for the unpack filter.
pub fn scan(data: &[u8]) -> Scan {
    let mut result = Scan::default();
    for (i, w) in data.windows(4).enumerate() {
        if w == [0, 0, 1, 0xb6] {
            result.vops += 1;
            if result.vops == 2 {
                result.second_vop = Some(i);
            }
        } else if w == [0, 0, 1, 0xb2] {
            let tail = &data[i + 4..];
            for j in 0..255usize {
                if tail.get(j) == Some(&b'p') && tail.get(j + 1) == Some(&0) {
                    result.packed_marker = Some(i + 4 + j);
                    break;
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vop_type_and_packed_marker_are_found() {
        let mut data = vec![0, 0, 1, 0xb2];
        data.extend_from_slice(b"DivX999p\0");
        data.extend_from_slice(&[0, 0, 1, 0xb6, 0x00]);
        data.extend_from_slice(&[0, 0, 1, 0xb6, 0x80]);
        let picture = inspect(&Codec::Mpeg4Asp, &data);
        assert_eq!(picture.pict_type, Some(1));
        let scan = scan(&data);
        assert_eq!(scan.vops, 2);
        assert_eq!(scan.second_vop, Some(data.len() - 5));
        assert_eq!(scan.packed_marker, Some(4 + 7));
    }

    #[test]
    fn vol_low_delay_bit_is_read() {
        // Real Xvid VOL: advanced simple profile, VOL control present, low_delay=0.
        let data = [0x08, 0xd4, 0x8d, 0x08];
        assert_eq!(
            vol_low_delay(&[0, 0, 1, 0x20, data[0], data[1], data[2], data[3]]),
            Some((true, false))
        );
    }
}
