//! VC-1 coded bitplanes (SMPTE 421M §7.1.7).
//!
//! A bitplane is a one-bit-per-macroblock map used by the frame layer
//! (`ACPRED`, `CONDOVER`, `SKIPMB`, `MVTYPEMB`, ...). Seven code modes exist:
//! raw (bits follow in the macroblock layer), differential/normal 2-bit pairs,
//! differential/normal 6-bit blocks, and row/column skip maps.

use crate::bits::BitReader;
use crate::vlc;
use rpv_core::Result;

/// IMODE values as coded before the plane data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Imode {
    Raw = 0,
    Norm2 = 1,
    Diff2 = 2,
    Norm6 = 3,
    Diff6 = 4,
    RowSkip = 5,
    ColSkip = 6,
}

/// `(code, length)` pairs, indexed by `Imode`.
const IMODE_TABLE: [(u32, u8); 7] = [
    (0b0000, 4),
    (0b10, 2),
    (0b001, 3),
    (0b11, 2),
    (0b0001, 4),
    (0b010, 3),
    (0b011, 3),
];

/// Normal-2 code: symbol is the two-bit pattern.
const NORM2_TABLE: [(u32, u8); 4] = [(0b0, 1), (0b100, 3), (0b101, 3), (0b11, 2)];

/// Normal-6 code: symbol is the six-bit pattern.
const NORM6_TABLE: [(u32, u8); 64] = [
    (0x001, 1),
    (0x002, 4),
    (0x003, 4),
    (0x000, 8),
    (0x004, 4),
    (0x001, 8),
    (0x002, 8),
    (0x047, 10),
    (0x005, 4),
    (0x003, 8),
    (0x004, 8),
    (0x04B, 10),
    (0x005, 8),
    (0x04D, 10),
    (0x04E, 10),
    (0x30E, 13),
    (0x006, 4),
    (0x006, 8),
    (0x007, 8),
    (0x053, 10),
    (0x008, 8),
    (0x055, 10),
    (0x056, 10),
    (0x30D, 13),
    (0x009, 8),
    (0x059, 10),
    (0x05A, 10),
    (0x30C, 13),
    (0x05C, 10),
    (0x30B, 13),
    (0x30A, 13),
    (0x037, 9),
    (0x007, 4),
    (0x00A, 8),
    (0x00B, 8),
    (0x043, 10),
    (0x00C, 8),
    (0x045, 10),
    (0x046, 10),
    (0x309, 13),
    (0x00D, 8),
    (0x049, 10),
    (0x04A, 10),
    (0x308, 13),
    (0x04C, 10),
    (0x307, 13),
    (0x306, 13),
    (0x036, 9),
    (0x00E, 8),
    (0x051, 10),
    (0x052, 10),
    (0x305, 13),
    (0x054, 10),
    (0x304, 13),
    (0x303, 13),
    (0x035, 9),
    (0x058, 10),
    (0x302, 13),
    (0x301, 13),
    (0x034, 9),
    (0x300, 13),
    (0x033, 9),
    (0x032, 9),
    (0x007, 6),
];

/// A decoded plane plus the header information needed by the frame layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitplane {
    /// Row-major, one byte per macroblock (0 or 1).
    pub bits: Vec<u8>,
    pub imode: Imode,
    pub invert: bool,
    /// Raw planes carry their bits in the macroblock layer.
    pub raw: bool,
}

impl Bitplane {
    pub fn get(&self, mb_x: usize, mb_y: usize, width: usize) -> bool {
        self.bits[mb_y * width + mb_x] != 0
    }
}

fn row_skip(br: &mut BitReader, plane: &mut [u8], width: usize, height: usize) -> Result<()> {
    for y in 0..height {
        let row = &mut plane[y * width..(y + 1) * width];
        if !br.read_bool()? {
            row.fill(0);
        } else {
            for bit in row.iter_mut() {
                *bit = br.read(1)? as u8;
            }
        }
    }
    Ok(())
}

fn col_skip(br: &mut BitReader, plane: &mut [u8], width: usize, height: usize) -> Result<()> {
    for x in 0..width {
        if !br.read_bool()? {
            for y in 0..height {
                plane[y * width + x] = 0;
            }
        } else {
            for y in 0..height {
                plane[y * width + x] = br.read(1)? as u8;
            }
        }
    }
    Ok(())
}

/// Decode a bitplane of `width * height` macroblocks.
pub fn decode(br: &mut BitReader, width: usize, height: usize) -> Result<Bitplane> {
    let invert = br.read_bool()?;
    let imode = match vlc::decode(br, &IMODE_TABLE)? {
        0 => Imode::Raw,
        1 => Imode::Norm2,
        2 => Imode::Diff2,
        3 => Imode::Norm6,
        4 => Imode::Diff6,
        5 => Imode::RowSkip,
        6 => Imode::ColSkip,
        _ => unreachable!(),
    };
    let mut bits = vec![0u8; width * height];
    if imode == Imode::Raw {
        return Ok(Bitplane {
            bits,
            imode,
            invert,
            raw: true,
        });
    }
    match imode {
        Imode::Diff2 | Imode::Norm2 => {
            let mut index = 0;
            if !(width * height).is_multiple_of(2) {
                bits[0] = br.read(1)? as u8;
                index = 1;
            }
            while index < width * height {
                let code = vlc::decode(br, &NORM2_TABLE)?;
                bits[index] = (code & 1) as u8;
                if index + 1 < bits.len() {
                    bits[index + 1] = (code >> 1) as u8;
                }
                index += 2;
            }
        }
        Imode::Diff6 | Imode::Norm6 => {
            if height.is_multiple_of(3) && !width.is_multiple_of(3) {
                for y in (0..height).step_by(3) {
                    let mut x = usize::from(!width.is_multiple_of(2));
                    while x < width {
                        let code = vlc::decode(br, &NORM6_TABLE)?;
                        for row in 0..3 {
                            for col in 0..2 {
                                if x + col < width {
                                    bits[(y + row) * width + x + col] =
                                        ((code >> (row * 2 + col)) & 1) as u8;
                                }
                            }
                        }
                        x += 2;
                    }
                }
                if !width.is_multiple_of(2) {
                    // The odd leading column is coded with column skip.
                    for x in 0..1 {
                        if !br.read_bool()? {
                            for y in 0..height {
                                bits[y * width + x] = 0;
                            }
                        } else {
                            for y in 0..height {
                                bits[y * width + x] = br.read(1)? as u8;
                            }
                        }
                    }
                }
            } else {
                let mut y = usize::from(!height.is_multiple_of(2));
                while y < height {
                    let mut x = width % 3;
                    while x < width {
                        let code = vlc::decode(br, &NORM6_TABLE)?;
                        for row in 0..2 {
                            for col in 0..3 {
                                if x + col < width && y + row < height {
                                    bits[(y + row) * width + x + col] =
                                        ((code >> (row * 3 + col)) & 1) as u8;
                                }
                            }
                        }
                        x += 3;
                    }
                    y += 2;
                }
                let left = width % 3;
                if left != 0 {
                    for x in 0..left {
                        if !br.read_bool()? {
                            for row in 0..height {
                                bits[row * width + x] = 0;
                            }
                        } else {
                            for row in 0..height {
                                bits[row * width + x] = br.read(1)? as u8;
                            }
                        }
                    }
                }
                if !height.is_multiple_of(2) {
                    // The 3x2 layout starts at the second row, so the skipped
                    // odd row is the first one (SMPTE 421M 7.1.7).
                    let row = 0;
                    if !br.read_bool()? {
                        for x in left..width {
                            bits[row * width + x] = 0;
                        }
                    } else {
                        for x in left..width {
                            bits[row * width + x] = br.read(1)? as u8;
                        }
                    }
                }
            }
        }
        Imode::RowSkip => row_skip(br, &mut bits, width, height)?,
        Imode::ColSkip => col_skip(br, &mut bits, width, height)?,
        Imode::Raw => unreachable!(),
    }

    if matches!(imode, Imode::Diff2 | Imode::Diff6) {
        bits[0] ^= u8::from(invert);
        for x in 1..width {
            bits[x] ^= bits[x - 1];
        }
        for y in 1..height {
            let row = y * width;
            bits[row] ^= bits[row - width];
            for x in 1..width {
                let value = if bits[row + x - 1] != bits[row + x - width] {
                    u8::from(invert)
                } else {
                    bits[row + x - 1]
                };
                bits[row + x] ^= value;
            }
        }
    } else if invert {
        for bit in bits.iter_mut() {
            *bit ^= 1;
        }
    }
    Ok(Bitplane {
        bits,
        imode,
        invert,
        raw: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(bits: &[u8]) -> Bitplane {
        Bitplane {
            bits: bits.to_vec(),
            imode: Imode::Raw,
            invert: false,
            raw: false,
        }
    }

    #[test]
    fn raw_plane_reads_no_bits() {
        let mut br = BitReader::new(&[0b1000_0000]);
        let decoded = decode(&mut br, 4, 3).unwrap();
        assert_eq!(decoded.imode, Imode::Raw);
        assert!(decoded.raw);
        assert!(decoded.invert);
        assert_eq!(br.bits_left(), 3);
    }

    #[test]
    fn norm2_fills_pairs_in_order() {
        // invert=0, imode NORM2 (10), pair code 3 (11) then code 0 (0).
        let mut br = BitReader::new(&[0x58]);
        let decoded = decode(&mut br, 2, 2).unwrap();
        assert_eq!(decoded.imode, Imode::Norm2);
        assert_eq!(decoded.bits, vec![1, 1, 0, 0]);
    }

    #[test]
    fn rows_skip_zeroes_empty_rows() {
        // invert=0, imode ROWSKIP (010), row 0 skipped, row 1 coded 1 0.
        let mut br = BitReader::new(&[0b0010_0110]);
        let decoded = decode(&mut br, 2, 2).unwrap();
        assert_eq!(decoded.bits, vec![0, 0, 1, 0]);
    }

    #[test]
    fn differential_plane_is_reconstructed() {
        // invert=0, imode DIFF2 (001): pair code 3 (11), then code 0 (0).
        let mut br = BitReader::new(&[0x1c]);
        let decoded = decode(&mut br, 2, 2).unwrap();
        // Row 0: 1, 1^1 = 0. Row 1: 0^1 = 1; previous (1) differs from
        // above (0), so the last bit keeps the invert value 0.
        assert_eq!(decoded.bits, vec![1, 0, 1, 0]);
    }

    #[test]
    fn trivial_constructors_stay_consistent() {
        let p = plane(&[1, 0]);
        assert!(p.get(0, 0, 2));
        assert!(!p.get(1, 0, 2));
    }

    /// NORM6 with an odd height starts its 3x2 layout on the second row; the
    /// row that is coded separately is row 0, not the last row.
    #[test]
    fn norm6_odd_height_skips_the_first_row() {
        // invert = 0, imode NORM6 (symbol 3 -> bits 11), one six-bit zero
        // pattern for rows 1-2, then row skip 1 with bits 1,1,1 for row 0.
        let mut br = BitReader::new(&[0x7f]);
        let plane = decode(&mut br, 3, 3).unwrap();
        assert_eq!(plane.bits, vec![1, 1, 1, 0, 0, 0, 0, 0, 0]);
    }
}
