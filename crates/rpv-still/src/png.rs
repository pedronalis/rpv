//! PNG (ISO/IEC 15948): every colour type and bit depth, palettes with `tRNS`, transparency
//! keys, Adam7 interlacing and `eXIf` orientation. Ancillary colour chunks (`gAMA`, `cHRM`,
//! `iCCP`, `sRGB`) are ignored, as FFmpeg ignores them; animated PNGs show their default image.
//!
//! Sixteen-bit samples become eight bits by rounding (`(v * 255 + 32895) >> 16`), FFmpeg's
//! conversion for `rgba` output. Chunk CRCs are not checked, and a truncated or damaged image
//! stream keeps the rows decoded before the damage (the rest stays zero, transparent black).
use crate::{Image, Limits, Pixels};
use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
use rpv_core::{Error, Result};

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Adam7 passes: x start, y start, x step, y step.
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("png: {what}"))
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

struct Header {
    width: usize,
    height: usize,
    depth: u8,
    color: u8,
    interlaced: bool,
}
impl Header {
    fn channels(&self) -> usize {
        match self.color {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            _ => 4,
        }
    }
    fn bits_per_pixel(&self) -> usize {
        self.channels() * usize::from(self.depth)
    }
    /// Bytes in one filtered row of `width` pixels, without the filter byte.
    fn row_bytes(&self, width: usize) -> usize {
        (width * self.bits_per_pixel()).div_ceil(8)
    }
    /// Pixel (sub-)images in stream order: (x0, y0, dx, dy, width, height).
    fn passes(&self) -> Vec<(usize, usize, usize, usize, usize, usize)> {
        if !self.interlaced {
            return vec![(0, 0, 1, 1, self.width, self.height)];
        }
        ADAM7
            .iter()
            .map(|&(x0, y0, dx, dy)| {
                let w = (self.width + dx - 1 - x0) / dx;
                let h = (self.height + dy - 1 - y0) / dy;
                (x0, y0, dx, dy, w, h)
            })
            .filter(|p| p.4 > 0 && p.5 > 0)
            .collect()
    }
}

fn header(data: &[u8]) -> Result<Header> {
    if data.len() != 13 {
        return Err(invalid("IHDR size"));
    }
    let (width, height) = (be32(&data[0..4]), be32(&data[4..8]));
    let (depth, color) = (data[8], data[9]);
    let allowed: &[u8] = match color {
        0 => &[1, 2, 4, 8, 16],
        3 => &[1, 2, 4, 8],
        2 | 4 | 6 => &[8, 16],
        _ => return Err(invalid("colour type")),
    };
    if !allowed.contains(&depth) {
        return Err(invalid("bit depth"));
    }
    if data[10] != 0 || data[11] != 0 || data[12] > 1 {
        return Err(Error::Unsupported(
            "png: compression, filter or interlace method".into(),
        ));
    }
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(invalid("dimensions"));
    }
    Ok(Header {
        width: width as usize,
        height: height as usize,
        depth,
        color,
        interlaced: data[12] == 1,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Reverses the filter of `row` in place against the previous unfiltered row.
fn unfilter(kind: u8, row: &mut [u8], previous: &[u8], bpp: usize) -> Result<()> {
    let head = bpp.min(row.len());
    match kind {
        0 => {}
        1 => {
            for i in bpp..row.len() {
                row[i] = row[i].wrapping_add(row[i - bpp]);
            }
        }
        2 => {
            for (x, &b) in row.iter_mut().zip(previous) {
                *x = x.wrapping_add(b);
            }
        }
        3 => {
            for i in 0..head {
                row[i] = row[i].wrapping_add(previous[i] >> 1);
            }
            for i in head..row.len() {
                row[i] = row[i]
                    .wrapping_add(((u16::from(row[i - bpp]) + u16::from(previous[i])) >> 1) as u8);
            }
        }
        4 => {
            // For i < bpp, left (a) and up-left (c) are 0, so paeth(0, b, 0) == b.
            for i in 0..head {
                row[i] = row[i].wrapping_add(previous[i]);
            }
            for i in head..row.len() {
                row[i] = row[i].wrapping_add(paeth(row[i - bpp], previous[i], previous[i - bpp]));
            }
        }
        _ => return Err(invalid("filter type")),
    }
    Ok(())
}

/// 16-bit to 8-bit with rounding.
fn narrow(hi: u8, lo: u8) -> u8 {
    ((u32::from(u16::from_be_bytes([hi, lo])) * 255 + 32895) >> 16) as u8
}

struct Converter<'a> {
    header: &'a Header,
    palette: [[u8; 4]; 256],
    /// Transparent sample value(s) of a grey or truecolour image, at the image's bit depth.
    key: Option<[u16; 3]>,
}
impl Converter<'_> {
    /// Sample `i` of a row of `depth`-bit samples.
    fn sample(&self, row: &[u8], i: usize) -> u16 {
        match self.header.depth {
            16 => u16::from_be_bytes([row[2 * i], row[2 * i + 1]]),
            8 => u16::from(row[i]),
            d => {
                let d = usize::from(d);
                let bit = i * d;
                let shift = 8 - d - bit % 8;
                u16::from((row[bit / 8] >> shift) & ((1 << d) - 1) as u8)
            }
        }
    }
    /// An 8-bit value of sample `i`.
    fn value(&self, row: &[u8], i: usize) -> u8 {
        match self.header.depth {
            16 => narrow(row[2 * i], row[2 * i + 1]),
            8 => row[i],
            d => {
                let scale = 255 / ((1u16 << d) - 1);
                (self.sample(row, i) * scale) as u8
            }
        }
    }
    fn pixel(&self, row: &[u8], x: usize) -> [u8; 4] {
        let keyed = |samples: &[u16]| {
            self.key
                .is_some_and(|key| samples.iter().zip(key).all(|(&s, k)| s == k))
        };
        match self.header.color {
            0 => {
                let v = self.value(row, x);
                let alpha = if keyed(&[self.sample(row, x)]) {
                    0
                } else {
                    255
                };
                [v, v, v, alpha]
            }
            2 => {
                let s = [3 * x, 3 * x + 1, 3 * x + 2];
                let alpha = if keyed(&s.map(|i| self.sample(row, i))) {
                    0
                } else {
                    255
                };
                [
                    self.value(row, s[0]),
                    self.value(row, s[1]),
                    self.value(row, s[2]),
                    alpha,
                ]
            }
            3 => self.palette[usize::from(self.sample(row, x))],
            4 => {
                let v = self.value(row, 2 * x);
                [v, v, v, self.value(row, 2 * x + 1)]
            }
            _ => [0, 1, 2, 3].map(|c| self.value(row, 4 * x + c)),
        }
    }
}

pub fn decode(data: &[u8], limits: &Limits) -> Result<Image> {
    if !data.starts_with(SIGNATURE) {
        return Err(invalid("signature"));
    }
    let mut pos = 8;
    let mut ihdr = None;
    let mut palette: Option<&[u8]> = None;
    let mut trns: Option<&[u8]> = None;
    let mut exif: Option<&[u8]> = None;
    let mut idat = Vec::new();
    while pos + 8 <= data.len() {
        let length = be32(&data[pos..]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let start = pos + 8;
        let end = start.saturating_add(length).min(data.len());
        let body = &data[start..end];
        let truncated = end - start < length;
        match kind {
            b"IHDR" if ihdr.is_none() => ihdr = Some(header(body)?),
            _ if ihdr.is_none() => return Err(invalid("IHDR is not first")),
            b"PLTE" => palette = Some(body),
            b"tRNS" => trns = Some(body),
            b"eXIf" => exif = Some(body),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ if kind[0] & 0x20 == 0 => {
                return Err(Error::Unsupported(format!(
                    "png: critical chunk {}",
                    String::from_utf8_lossy(kind)
                )));
            }
            _ => {}
        }
        if truncated {
            break;
        }
        pos = end + 4;
    }
    let header = ihdr.ok_or_else(|| invalid("no IHDR"))?;
    limits.check(header.width as u64, header.height as u64)?;
    if idat.is_empty() {
        return Err(invalid("no image data"));
    }
    let mut converter = Converter {
        header: &header,
        palette: [[0, 0, 0, 255]; 256],
        key: None,
    };
    if header.color == 3 {
        let plte = palette.ok_or_else(|| invalid("palette image without PLTE"))?;
        for (entry, rgb) in converter.palette.iter_mut().zip(plte.as_chunks::<3>().0) {
            entry[..3].copy_from_slice(rgb);
        }
        for (entry, &alpha) in converter.palette.iter_mut().zip(trns.unwrap_or_default()) {
            entry[3] = alpha;
        }
    } else if let Some(t) = trns {
        let read = |i: usize| {
            t.get(2 * i..2 * i + 2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
        };
        converter.key = match header.color {
            0 => read(0).map(|g| [g, 0, 0]),
            2 => match (read(0), read(1), read(2)) {
                (Some(r), Some(g), Some(b)) => Some([r, g, b]),
                _ => None,
            },
            _ => None,
        };
        if let (Some(key), true) = (converter.key.as_mut(), header.depth < 16) {
            // Only the low `depth` bits of a key are significant.
            let mask = (1u16 << header.depth) - 1;
            key.iter_mut().for_each(|k| *k &= mask);
        }
    }

    let passes = header.passes();
    let raw_size: usize = passes
        .iter()
        .map(|p| p.5 * (1 + header.row_bytes(p.4)))
        .sum();
    // DEFLATE expands at most 1032:1, so a short stream cannot claim (and make us allocate
    // for) a huge picture.
    if raw_size > idat.len().saturating_mul(1032).saturating_add(1024) {
        return Err(invalid("picture larger than its data"));
    }
    let mut raw = vec![0u8; raw_size];
    let mut box_dec = DecompressorOxide::new();
    let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER
        | inflate_flags::TINFL_FLAG_IGNORE_ADLER32
        | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, _, out_written) = decompress(&mut box_dec, &idat, &mut raw, 0, flags);
    if !matches!(status, TINFLStatus::Done | TINFLStatus::HasMoreOutput) && out_written == 0 {
        return Err(invalid("deflate stream"));
    }
    drop(idat);
    let damaged_at = out_written;

    let (width, height) = (header.width, header.height);
    let mut rgba = vec![0u8; width * height * 4];
    let bpp = header.bits_per_pixel().div_ceil(8);
    let fast_8bit_row = !header.interlaced && header.depth == 8 && converter.key.is_none();
    let mut at = 0;
    let mut zero_prev = Vec::new();
    for (x0, y0, dx, dy, w, h) in passes {
        let stride = header.row_bytes(w);
        if zero_prev.len() < stride {
            zero_prev.resize(stride, 0);
        }
        for y in 0..h {
            let row_start = at + 1;
            if row_start > damaged_at {
                break;
            }
            let kind = raw[at];
            let (before, after) = raw.split_at_mut(row_start);
            let row = &mut after[..stride];
            let previous = if y == 0 {
                &zero_prev[..stride]
            } else {
                &before[row_start - 1 - stride..row_start - 1]
            };
            unfilter(kind, row, previous, bpp)?;
            if fast_8bit_row && header.color == 6 {
                let dst = (y0 + y * dy) * width * 4;
                rgba[dst..dst + stride].copy_from_slice(row);
            } else if fast_8bit_row && header.color == 2 {
                let dst = &mut rgba[(y0 + y * dy) * width * 4..(y0 + y * dy) * width * 4 + w * 4];
                for (px, dst_px) in row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0)
                {
                    *dst_px = [px[0], px[1], px[2], 255];
                }
            } else {
                let out_row = (y0 + y * dy) * width;
                for x in 0..w {
                    let o = (out_row + x0 + x * dx) * 4;
                    rgba[o..o + 4].copy_from_slice(&converter.pixel(row, x));
                }
            }
            at = row_start + stride;
        }
        if at + 1 > damaged_at {
            break;
        }
    }
    let image = Image {
        width: width as u32,
        height: height as u32,
        pixels: Pixels::Rgba(rgba),
    };
    Ok(match exif.and_then(crate::exif::orientation) {
        Some(o) => image.orient(o),
        None => image,
    })
}
