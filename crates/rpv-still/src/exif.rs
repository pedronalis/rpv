//! The orientation tag (0x0112) of an Exif TIFF structure, and its application to an image.
use crate::{Image, Pixels};

/// Orientation 2..=8 from a TIFF header and IFD0, or `None` for upright or unreadable data.
pub fn orientation(tiff: &[u8]) -> Option<u8> {
    let big = match tiff.get(..4)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b: [u8; 2] = tiff.get(at..at + 2)?.try_into().ok()?;
        Some(if big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    };
    let ifd = {
        let b: [u8; 4] = tiff.get(4..8)?.try_into().ok()?;
        (if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }) as usize
    };
    let count = usize::from(u16_at(ifd)?);
    (0..count)
        .map(|i| ifd + 2 + 12 * i)
        .find(|&entry| u16_at(entry) == Some(0x0112) && u16_at(entry + 2) == Some(3))
        .and_then(|entry| u16_at(entry + 8))
        .filter(|o| (2..=8).contains(o))
        .map(|o| o as u8)
}

/// Rewrites `data` (`width` x `height` pixels of `size` bytes) as seen upright.
fn transform(data: &[u8], width: usize, height: usize, size: usize, orientation: u8) -> Vec<u8> {
    let transposed = orientation >= 5;
    let (out_w, out_h) = if transposed {
        (height, width)
    } else {
        (width, height)
    };
    let mut out = vec![0u8; data.len()];
    for oy in 0..out_h {
        for ox in 0..out_w {
            // Source coordinates of output (ox, oy) for each EXIF orientation.
            let (x, y) = match orientation {
                2 => (width - 1 - ox, oy),
                3 => (width - 1 - ox, height - 1 - oy),
                4 => (ox, height - 1 - oy),
                5 => (oy, ox),
                6 => (oy, height - 1 - ox),
                7 => (width - 1 - oy, height - 1 - ox),
                8 => (width - 1 - oy, ox),
                _ => (ox, oy),
            };
            let from = (y * width + x) * size;
            let to = (oy * out_w + ox) * size;
            out[to..to + size].copy_from_slice(&data[from..from + size]);
        }
    }
    out
}

impl Image {
    /// The image turned upright for an EXIF orientation (1..=8).
    pub fn orient(self, orientation: u8) -> Image {
        if !(2..=8).contains(&orientation) {
            return self;
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let pixels = match self.pixels {
            Pixels::Rgba(data) => Pixels::Rgba(transform(&data, w, h, 4, orientation)),
            Pixels::Ycbcr(planes) => {
                Pixels::Ycbcr(planes.map(|p| transform(&p, w, h, 1, orientation)))
            }
        };
        let (width, height) = if orientation >= 5 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Image {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_orientation_turns_the_image_upright() {
        // A 3x2 image stored for each orientation; upright it reads 0 1 2 / 3 4 5.
        let stored: [(u8, u32, &[u8]); 8] = [
            (1, 3, &[0, 1, 2, 3, 4, 5]),
            (2, 3, &[2, 1, 0, 5, 4, 3]),
            (3, 3, &[5, 4, 3, 2, 1, 0]),
            (4, 3, &[3, 4, 5, 0, 1, 2]),
            (5, 2, &[0, 3, 1, 4, 2, 5]),
            (6, 2, &[2, 5, 1, 4, 0, 3]),
            (7, 2, &[5, 2, 4, 1, 3, 0]),
            (8, 2, &[3, 0, 4, 1, 5, 2]),
        ];
        for (orientation, width, data) in stored {
            let image = Image {
                width,
                height: 6 / width,
                pixels: Pixels::Ycbcr([data.to_vec(), data.to_vec(), data.to_vec()]),
            }
            .orient(orientation);
            assert_eq!((image.width, image.height), (3, 2), "{orientation}");
            let Pixels::Ycbcr(planes) = image.pixels else {
                unreachable!()
            };
            assert_eq!(planes[0], [0, 1, 2, 3, 4, 5], "{orientation}");
        }
    }

    #[test]
    fn the_orientation_tag_is_read_in_both_byte_orders() {
        let mut le = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0".to_vec();
        assert_eq!(orientation(&le), Some(6));
        le[18] = 1;
        assert_eq!(orientation(&le), None);
        let be = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x08\0\0";
        assert_eq!(orientation(be), Some(8));
        assert_eq!(orientation(b"MM\0*\xff\xff\xff\xff"), None);
    }
}
