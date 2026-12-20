//! JPEG (ITU-T T.81) with Huffman coding: baseline, extended sequential and progressive
//! 8-bit frames; grey, YCbCr with any integral subsampling, RGB, and Adobe CMYK/YCCK; restart
//! intervals; EXIF orientation. Arithmetic coding, lossless, hierarchical and 12-bit frames
//! are `Unsupported`.
//!
//! Damage inside entropy-coded data does not fail the picture: like libjpeg, missing data
//! reads as zero bits and a broken scan ends early, keeping what was decoded.
use crate::{Image, Limits, Pixels};
use rpv_core::{Error, Result};

/// Natural (row-major) position of the k-th coefficient in zig-zag order.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("jpeg: {what}"))
}

fn unsupported(what: &str) -> Error {
    Error::Unsupported(format!("jpeg: {what}"))
}

/// How the components of a frame encode colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorModel {
    Gray,
    Ycbcr,
    Rgb,
    /// Adobe CMYK, stored inverted (255 is no ink), as Photoshop writes it.
    Cmyk,
    /// Adobe YCCK: YCbCr for inverted C, M, Y, plus inverted K.
    Ycck,
}

/// One component's decoded samples at its own (subsampled) resolution.
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// A decoded frame before upsampling and colour conversion.
pub struct Raw {
    pub width: usize,
    pub height: usize,
    pub model: ColorModel,
    /// Horizontal and vertical upsampling factor of each component.
    pub factors: Vec<(usize, usize)>,
    pub planes: Vec<Plane>,
    /// EXIF orientation, 1 (upright) when absent.
    pub orientation: u8,
}

#[derive(Clone, Default)]
struct Huffman {
    /// `symbol << 8 | length` for codes up to `FAST` bits, zero when the code is longer.
    fast: Vec<u16>,
    /// Largest code of each length (-1 when none), and the offset from a code to its symbol.
    max: [i32; 18],
    offset: [i32; 17],
    symbols: Vec<u8>,
}
const FAST: u32 = 9;

impl Huffman {
    fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Self> {
        let mut table = Huffman {
            fast: vec![0; 1 << FAST],
            max: [-1; 18],
            offset: [0; 17],
            symbols: symbols.to_vec(),
        };
        let mut code = 0i32;
        let mut k = 0usize;
        for length in 1..=16 {
            let count = usize::from(counts[length - 1]);
            if code as usize + count > 1 << length {
                return Err(invalid("over-subscribed Huffman table"));
            }
            table.offset[length] = k as i32 - code;
            for _ in 0..count {
                if length as u32 <= FAST {
                    let shift = FAST - length as u32;
                    let first = (code as usize) << shift;
                    let entry = u16::from(symbols[k]) << 8 | length as u16;
                    table.fast[first..first + (1 << shift)].fill(entry);
                }
                code += 1;
                k += 1;
            }
            if count > 0 {
                table.max[length] = code - 1;
            }
            code <<= 1;
        }
        table.max[17] = i32::MAX;
        Ok(table)
    }
}

/// Most-significant-bit-first reader of entropy-coded data. At a marker it supplies zero bits
/// and remembers the marker; the byte position stays on the marker's 0xFF.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
    /// Zero bits supplied past a marker, at the end of the buffer.
    padding: u32,
    marker: Option<u8>,
}
impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            n: 0,
            padding: 0,
            marker: None,
        }
    }
    /// Every real bit before a marker that ends the scan is consumed. (A restart marker does
    /// not end it: an end-of-band run may leave blocks of the interval to fill without data.)
    fn exhausted(&self) -> bool {
        self.marker.is_some_and(|m| !(0xd0..=0xd7).contains(&m)) && self.n <= self.padding
    }
    fn refill(&mut self) {
        while self.n <= 56 {
            let mut byte = 0;
            if self.marker.is_none() {
                match self.data.get(self.pos..).unwrap_or_default() {
                    [0xff, 0x00, ..] => {
                        byte = 0xff;
                        self.pos += 2;
                    }
                    [0xff, m, ..] => self.marker = Some(*m),
                    [0xff] | [] => self.marker = Some(0xd9),
                    [b, ..] => {
                        byte = *b;
                        self.pos += 1;
                    }
                }
            }
            if self.marker.is_some() {
                self.padding += 8;
            }
            self.buf |= u64::from(byte) << (56 - self.n);
            self.n += 8;
        }
    }
    fn peek(&mut self, count: u32) -> u32 {
        if self.n < count {
            self.refill();
        }
        (self.buf >> (64 - count)) as u32
    }
    fn skip(&mut self, count: u32) {
        self.buf <<= count;
        self.n -= count;
        self.padding = self.padding.min(self.n);
    }
    fn bits(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        let value = self.peek(count);
        self.skip(count);
        value
    }
    /// A `count`-bit magnitude category value, sign-extended (T.81 F.2.2.1 EXTEND).
    fn signed(&mut self, count: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        let value = self.bits(count) as i32;
        if value < 1 << (count - 1) {
            value - (1 << count) + 1
        } else {
            value
        }
    }
    fn decode(&mut self, table: &Huffman) -> Result<u8> {
        let look = self.peek(16);
        let entry = table.fast[(look >> (16 - FAST)) as usize];
        if entry != 0 {
            self.skip(u32::from(entry & 0xff));
            return Ok((entry >> 8) as u8);
        }
        for length in FAST + 1..=16 {
            let code = (look >> (16 - length)) as i32;
            if code <= table.max[length as usize] {
                self.skip(length);
                let at = code + table.offset[length as usize];
                return table
                    .symbols
                    .get(at as usize)
                    .copied()
                    .ok_or_else(|| invalid("bad Huffman code"));
            }
        }
        Err(invalid("bad Huffman code"))
    }
    /// Discards buffered bits and steps over the next restart marker, searching forward for
    /// one if the data does not continue with it.
    fn restart(&mut self) {
        self.buf = 0;
        self.n = 0;
        self.padding = 0;
        self.marker = None;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xff {
                match self.data[self.pos + 1] {
                    0xd0..=0xd7 => {
                        self.pos += 2;
                        return;
                    }
                    0x00 | 0xff => {}
                    _ => return,
                }
            }
            self.pos += 1;
        }
    }
}

struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Samples per line and lines of the component.
    width: usize,
    height: usize,
    /// Blocks per line and block rows stored (whole MCUs).
    bw: usize,
    bh: usize,
    coefs: Vec<i16>,
    dc_table: usize,
    ac_table: usize,
    dc: i32,
    /// Quantisation table in natural order, fixed when the component first appears in a scan.
    quant: Option<[u16; 64]>,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    components: Vec<Component>,
    mcux: usize,
    mcuy: usize,
}

struct Scan {
    /// Indices into the frame's components.
    members: Vec<usize>,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    quant: [Option<[u16; 64]>; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    restart: usize,
    frame: Option<Frame>,
    adobe: Option<u8>,
    jfif: bool,
    orientation: u8,
    eobrun: u32,
}

impl<'a> Decoder<'a> {
    fn segment(&mut self) -> Result<&'a [u8]> {
        let data = self.data;
        let length = data
            .get(self.pos..self.pos + 2)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
            .ok_or_else(|| invalid("truncated segment"))?;
        if length < 2 || self.pos + length > data.len() {
            return Err(invalid("segment length"));
        }
        let body = &data[self.pos + 2..self.pos + length];
        self.pos += length;
        Ok(body)
    }

    /// The marker at or after `pos`, skipping fill bytes and anything that is not a marker.
    fn next_marker(&mut self) -> Option<u8> {
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xff {
                let marker = self.data[self.pos + 1];
                if marker != 0 && marker != 0xff && !(0xd0..=0xd7).contains(&marker) {
                    self.pos += 2;
                    return Some(marker);
                }
            }
            self.pos += 1;
        }
        None
    }

    fn quant_tables(&mut self, mut body: &[u8]) -> Result<()> {
        while let [pq_tq, rest @ ..] = body {
            let (precision, id) = (pq_tq >> 4, usize::from(pq_tq & 15));
            let size = if precision == 0 { 64 } else { 128 };
            if precision > 1 || id > 3 || rest.len() < size {
                return Err(invalid("DQT"));
            }
            let mut table = [0u16; 64];
            for k in 0..64 {
                table[ZIGZAG[k]] = if precision == 0 {
                    u16::from(rest[k])
                } else {
                    u16::from_be_bytes([rest[2 * k], rest[2 * k + 1]])
                };
            }
            self.quant[id] = Some(table);
            body = &rest[size..];
        }
        Ok(())
    }

    fn huffman_tables(&mut self, mut body: &[u8]) -> Result<()> {
        while body.len() >= 17 {
            let (class, id) = (body[0] >> 4, usize::from(body[0] & 15));
            let counts: [u8; 16] = body[1..17].try_into().unwrap();
            let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
            if class > 1 || id > 3 || total > 256 || body.len() < 17 + total {
                return Err(invalid("DHT"));
            }
            let table = Huffman::new(&counts, &body[17..17 + total])?;
            if class == 0 {
                self.dc[id] = Some(table);
            } else {
                self.ac[id] = Some(table);
            }
            body = &body[17 + total..];
        }
        Ok(())
    }

    fn start_frame(&mut self, body: &[u8], progressive: bool, limits: &Limits) -> Result<()> {
        if self.frame.is_some() {
            return Err(unsupported("more than one frame"));
        }
        let [precision, h1, h0, w1, w0, count, ref specs @ ..] = *body else {
            return Err(invalid("SOF"));
        };
        if precision != 8 {
            return Err(unsupported("sample precision other than 8 bits"));
        }
        let height = usize::from(u16::from_be_bytes([h1, h0]));
        let width = usize::from(u16::from_be_bytes([w1, w0]));
        if height == 0 {
            return Err(unsupported("height defined by DNL"));
        }
        if width == 0 {
            return Err(invalid("zero width"));
        }
        limits.check(width as u64, height as u64)?;
        let count = usize::from(count);
        if count == 0 || count > 4 || specs.len() < 3 * count {
            return Err(invalid("SOF components"));
        }
        let mut components = Vec::with_capacity(count);
        for spec in specs.as_chunks::<3>().0.iter().take(count) {
            let (h, v) = (usize::from(spec[1] >> 4), usize::from(spec[1] & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || spec[2] > 3 {
                return Err(invalid("sampling factors"));
            }
            if components.iter().any(|c: &Component| c.id == spec[0]) {
                return Err(invalid("duplicate component"));
            }
            components.push(Component {
                id: spec[0],
                h: if count == 1 { 1 } else { h },
                v: if count == 1 { 1 } else { v },
                tq: usize::from(spec[2]),
                width: 0,
                height: 0,
                bw: 0,
                bh: 0,
                coefs: Vec::new(),
                dc_table: 0,
                ac_table: 0,
                dc: 0,
                quant: None,
            });
        }
        let hmax = components.iter().map(|c| c.h).max().unwrap();
        let vmax = components.iter().map(|c| c.v).max().unwrap();
        if components
            .iter()
            .any(|c| hmax % c.h != 0 || vmax % c.v != 0)
        {
            return Err(unsupported("non-integral subsampling"));
        }
        let mcux = width.div_ceil(8 * hmax);
        let mcuy = height.div_ceil(8 * vmax);
        // Every block costs at least one bit of entropy-coded data, so a short file cannot
        // claim (and make us allocate for) a huge picture.
        let blocks: usize = components.iter().map(|c| mcux * c.h * mcuy * c.v).sum();
        if blocks > 8 * self.data.len() {
            return Err(invalid("picture larger than its data"));
        }
        for c in &mut components {
            c.width = (width * c.h).div_ceil(hmax);
            c.height = (height * c.v).div_ceil(vmax);
            c.bw = mcux * c.h;
            c.bh = mcuy * c.v;
            c.coefs = vec![0; c.bw * c.bh * 64];
        }
        self.frame = Some(Frame {
            width,
            height,
            progressive,
            components,
            mcux,
            mcuy,
        });
        Ok(())
    }

    fn scan_header(&mut self, body: &[u8]) -> Result<Scan> {
        let frame = self
            .frame
            .as_mut()
            .ok_or_else(|| invalid("SOS before SOF"))?;
        let count = usize::from(*body.first().ok_or_else(|| invalid("SOS"))?);
        if count == 0 || count > 4 || body.len() != 4 + 2 * count {
            return Err(invalid("SOS length"));
        }
        let mut members = Vec::with_capacity(count);
        for spec in body[1..1 + 2 * count].as_chunks::<2>().0 {
            let index = frame
                .components
                .iter()
                .position(|c| c.id == spec[0])
                .ok_or_else(|| invalid("scan component"))?;
            if members.contains(&index) {
                return Err(invalid("scan component repeated"));
            }
            let c = &mut frame.components[index];
            c.dc_table = usize::from(spec[1] >> 4);
            c.ac_table = usize::from(spec[1] & 15);
            if c.dc_table > 3 || c.ac_table > 3 {
                return Err(invalid("scan table"));
            }
            if c.quant.is_none() {
                c.quant = Some(self.quant[c.tq].ok_or_else(|| invalid("missing DQT"))?);
            }
            members.push(index);
        }
        let tail = &body[1 + 2 * count..];
        let scan = Scan {
            members,
            ss: usize::from(tail[0]),
            se: usize::from(tail[1]),
            ah: u32::from(tail[2] >> 4),
            al: u32::from(tail[2] & 15),
        };
        let blocks: usize = scan
            .members
            .iter()
            .map(|&i| frame.components[i].h * frame.components[i].v)
            .sum();
        if count > 1 && blocks > 10 {
            return Err(invalid("too many blocks in an MCU"));
        }
        // A sequential scan's spectral selection is ignored, as libjpeg ignores it.
        if frame.progressive {
            let dc = scan.ss == 0;
            if scan.se < scan.ss
                || scan.se > 63
                || (dc && scan.se != 0)
                || (!dc && count != 1)
                || scan.al > 13
                || scan.ah > 13
            {
                return Err(invalid("progressive scan parameters"));
            }
        }
        Ok(scan)
    }

    /// Decodes one scan, starting at `pos`. On damage the scan ends and keeps what it decoded.
    fn scan(&mut self, scan: &Scan) {
        let mut reader = Reader::new(self.data, self.pos);
        let _ = self.decode_scan(scan, &mut reader);
        self.pos = reader.pos;
    }

    fn decode_scan(&mut self, scan: &Scan, reader: &mut Reader) -> Result<()> {
        let (dc, ac, restart) = (&self.dc, &self.ac, self.restart);
        let eobrun = &mut self.eobrun;
        let frame = self.frame.as_mut().unwrap();
        let progressive = frame.progressive;
        let (mcux, mcuy) = (frame.mcux, frame.mcuy);
        let components = &mut frame.components;
        let single = scan.members.len() == 1;
        let units = if single {
            let c = &components[scan.members[0]];
            c.width.div_ceil(8) * c.height.div_ceil(8)
        } else {
            mcux * mcuy
        };
        *eobrun = 0;
        for unit in 0..units {
            if unit == 0 || (restart > 0 && unit % restart == 0) {
                if unit > 0 {
                    reader.restart();
                }
                for &i in &scan.members {
                    components[i].dc = 0;
                }
                *eobrun = 0;
            }
            if reader.exhausted() {
                // Like libjpeg, blocks after the end of the data keep what earlier scans gave.
                break;
            }
            let mut decode = |c: &mut Component, bx: usize, by: usize| {
                let tables = Tables {
                    dc: dc[c.dc_table].as_ref(),
                    ac: ac[c.ac_table].as_ref(),
                };
                block(scan, c, bx, by, progressive, tables, eobrun, reader)
            };
            if single {
                let c = &mut components[scan.members[0]];
                let per_line = c.width.div_ceil(8);
                decode(c, unit % per_line, unit / per_line)?;
            } else {
                let (mx, my) = (unit % mcux, unit / mcux);
                for &i in &scan.members {
                    let c = &mut components[i];
                    let (h, v) = (c.h, c.v);
                    for by in 0..v {
                        for bx in 0..h {
                            decode(c, mx * h + bx, my * v + by)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn app(&mut self, marker: u8, body: &[u8]) {
        match marker {
            0xe0 if body.starts_with(b"JFIF\0") => self.jfif = true,
            0xe1 if body.starts_with(b"Exif\0\0") && self.orientation == 1 => {
                self.orientation = crate::exif::orientation(&body[6..]).unwrap_or(1);
            }
            0xee if body.starts_with(b"Adobe") && body.len() >= 12 => {
                self.adobe = Some(body[11]);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
struct Tables<'t> {
    dc: Option<&'t Huffman>,
    ac: Option<&'t Huffman>,
}

/// Decodes the part of block (`bx`, `by`) of `c` that `scan` carries.
#[allow(clippy::too_many_arguments)]
fn block(
    scan: &Scan,
    c: &mut Component,
    bx: usize,
    by: usize,
    progressive: bool,
    tables: Tables,
    eobrun: &mut u32,
    reader: &mut Reader,
) -> Result<()> {
    let at = (by * c.bw + bx) * 64;
    let block: &mut [i16; 64] = (&mut c.coefs[at..at + 64]).try_into().unwrap();
    let dc_table = || tables.dc.ok_or_else(|| invalid("missing DC table"));
    let ac_table = || tables.ac.ok_or_else(|| invalid("missing AC table"));
    let saturate = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    if !progressive {
        let (dc_table, ac_table) = (dc_table()?, ac_table()?);
        let t = reader.decode(dc_table)?;
        if t > 11 {
            return Err(invalid("DC magnitude"));
        }
        c.dc = c.dc.wrapping_add(reader.signed(u32::from(t)));
        block[0] = saturate(c.dc);
        let mut k = 1;
        while k < 64 {
            let rs = reader.decode(ac_table)?;
            let (r, s) = (usize::from(rs >> 4), u32::from(rs & 15));
            if s == 0 {
                if r != 15 {
                    break;
                }
                k += 16;
                continue;
            }
            k += r;
            if k > 63 {
                return Err(invalid("coefficient index"));
            }
            block[ZIGZAG[k]] = saturate(reader.signed(s));
            k += 1;
        }
        return Ok(());
    }
    let al = scan.al;
    if scan.ss == 0 {
        if scan.ah == 0 {
            let t = reader.decode(dc_table()?)?;
            if t > 11 {
                return Err(invalid("DC magnitude"));
            }
            c.dc = c.dc.wrapping_add(reader.signed(u32::from(t)));
            block[0] = saturate(c.dc.wrapping_shl(al));
        } else if reader.bits(1) == 1 {
            block[0] |= 1 << al;
        }
        return Ok(());
    }
    let ac_table = ac_table()?;
    if scan.ah == 0 {
        // First AC scan of a spectral band.
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        let mut k = scan.ss;
        while k <= scan.se {
            let rs = reader.decode(ac_table)?;
            let (r, s) = (u32::from(rs >> 4), u32::from(rs & 15));
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) - 1 + reader.bits(r);
                    break;
                }
                k += 16;
                continue;
            }
            k += r as usize;
            if k > 63 {
                return Err(invalid("coefficient index"));
            }
            block[ZIGZAG[k]] = saturate(reader.signed(s).wrapping_shl(al));
            k += 1;
        }
        return Ok(());
    }
    // Refinement of a spectral band (T.81 G.1.2.3).
    let (plus, minus) = (1i16 << al, (-1i16) << al);
    let refine = |coef: &mut i16, reader: &mut Reader| {
        if reader.bits(1) == 1 && *coef & plus == 0 {
            *coef = coef.wrapping_add(if *coef >= 0 { plus } else { minus });
        }
    };
    let mut k = scan.ss;
    if *eobrun == 0 {
        while k <= scan.se {
            let rs = reader.decode(ac_table)?;
            let (mut r, s) = (i32::from(rs >> 4), rs & 15);
            let mut value = 0i16;
            if s == 0 {
                if r < 15 {
                    *eobrun = (1 << r) + reader.bits(r as u32);
                    break;
                }
            } else {
                value = if reader.bits(1) == 1 { plus } else { minus };
            }
            while k <= scan.se {
                let coef = &mut block[ZIGZAG[k]];
                if *coef != 0 {
                    refine(coef, reader);
                } else {
                    r -= 1;
                    if r < 0 {
                        break;
                    }
                }
                k += 1;
            }
            if value != 0 && k <= scan.se {
                block[ZIGZAG[k]] = value;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        while k <= scan.se {
            let coef = &mut block[ZIGZAG[k]];
            if *coef != 0 {
                refine(coef, reader);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
    Ok(())
}

/// Inverse DCT of one dequantised block into an 8x8 area of `out` (row stride `stride`).
fn idct(input: &[i32; 64], out: &mut [u8], stride: usize) {
    #[inline]
    fn descale(x: i64, n: u32) -> i64 {
        (x + (1i64 << (n - 1))) >> n
    }

    if input[1..].iter().all(|&c| c == 0) {
        let dc = (((i64::from(input[0]) + 4) >> 3) + 128).clamp(0, 255) as u8;
        for y in 0..8 {
            out[y * stride..y * stride + 8].fill(dc);
        }
        return;
    }

    const FIX_0_298631336: i64 = 2446;
    const FIX_0_390180644: i64 = 3196;
    const FIX_0_541196100: i64 = 4433;
    const FIX_0_765366865: i64 = 6270;
    const FIX_0_899976223: i64 = 7373;
    const FIX_1_175875602: i64 = 9633;
    const FIX_1_501321110: i64 = 12299;
    const FIX_1_847759065: i64 = 15137;
    const FIX_1_961570560: i64 = 16069;
    const FIX_2_053119869: i64 = 16819;
    const FIX_2_562915447: i64 = 20995;
    const FIX_3_072711026: i64 = 25172;
    const CONST_BITS: u32 = 13;
    const PASS1_BITS: u32 = 2;

    // Row pass (frequencies along horizontal axis, storing row-major).
    let mut temp = [0i64; 64];
    for v in 0..8 {
        let row = &input[v * 8..v * 8 + 8];
        if row[1] == 0
            && row[2] == 0
            && row[3] == 0
            && row[4] == 0
            && row[5] == 0
            && row[6] == 0
            && row[7] == 0
        {
            let dc = i64::from(row[0]) << PASS1_BITS;
            temp[v * 8..v * 8 + 8].fill(dc);
            continue;
        }
        let x0 = i64::from(row[0]);
        let x1 = i64::from(row[1]);
        let x2 = i64::from(row[2]);
        let x3 = i64::from(row[3]);
        let x4 = i64::from(row[4]);
        let x5 = i64::from(row[5]);
        let x6 = i64::from(row[6]);
        let x7 = i64::from(row[7]);

        let z1 = (x2 + x6) * FIX_0_541196100;
        let tmp2 = z1 + x6 * (-FIX_1_847759065);
        let tmp3 = z1 + x2 * FIX_0_765366865;
        let tmp0 = (x0 + x4) << CONST_BITS;
        let tmp1 = (x0 - x4) << CONST_BITS;
        let tmp10 = tmp0 + tmp3;
        let tmp13 = tmp0 - tmp3;
        let tmp11 = tmp1 + tmp2;
        let tmp12 = tmp1 - tmp2;

        let mut o0 = x7 * FIX_0_298631336;
        let mut o1 = x5 * FIX_2_053119869;
        let mut o2 = x3 * FIX_3_072711026;
        let mut o3 = x1 * FIX_1_501321110;
        let oz1 = (x7 + x1) * (-FIX_0_899976223);
        let oz2 = (x5 + x3) * (-FIX_2_562915447);
        let oz3 = x7 + x3;
        let oz4 = x5 + x1;
        let oz5 = (oz3 + oz4) * FIX_1_175875602;
        let oz3 = oz3 * (-FIX_1_961570560) + oz5;
        let oz4 = oz4 * (-FIX_0_390180644) + oz5;
        o0 += oz1 + oz3;
        o1 += oz2 + oz4;
        o2 += oz2 + oz3;
        o3 += oz1 + oz4;

        let dst = &mut temp[v * 8..v * 8 + 8];
        let s = CONST_BITS - PASS1_BITS;
        dst[0] = descale(tmp10 + o3, s);
        dst[7] = descale(tmp10 - o3, s);
        dst[1] = descale(tmp11 + o2, s);
        dst[6] = descale(tmp11 - o2, s);
        dst[2] = descale(tmp12 + o1, s);
        dst[5] = descale(tmp12 - o1, s);
        dst[3] = descale(tmp13 + o0, s);
        dst[4] = descale(tmp13 - o0, s);
    }

    // Column pass.
    for x in 0..8 {
        let c0 = temp[x];
        let c1 = temp[8 + x];
        let c2 = temp[16 + x];
        let c3 = temp[24 + x];
        let c4 = temp[32 + x];
        let c5 = temp[40 + x];
        let c6 = temp[48 + x];
        let c7 = temp[56 + x];
        if c1 == 0 && c2 == 0 && c3 == 0 && c4 == 0 && c5 == 0 && c6 == 0 && c7 == 0 {
            let dc = (((c0 + 16) >> 5) + 128).clamp(0, 255) as u8;
            for y in 0..8 {
                out[y * stride + x] = dc;
            }
            continue;
        }

        let z1 = (c2 + c6) * FIX_0_541196100;
        let tmp2 = z1 + c6 * (-FIX_1_847759065);
        let tmp3 = z1 + c2 * FIX_0_765366865;
        let tmp0 = (c0 + c4) << CONST_BITS;
        let tmp1 = (c0 - c4) << CONST_BITS;
        let tmp10 = tmp0 + tmp3;
        let tmp13 = tmp0 - tmp3;
        let tmp11 = tmp1 + tmp2;
        let tmp12 = tmp1 - tmp2;

        let mut o0 = c7 * FIX_0_298631336;
        let mut o1 = c5 * FIX_2_053119869;
        let mut o2 = c3 * FIX_3_072711026;
        let mut o3 = c1 * FIX_1_501321110;
        let oz1 = (c7 + c1) * (-FIX_0_899976223);
        let oz2 = (c5 + c3) * (-FIX_2_562915447);
        let oz3 = c7 + c3;
        let oz4 = c5 + c1;
        let oz5 = (oz3 + oz4) * FIX_1_175875602;
        let oz3 = oz3 * (-FIX_1_961570560) + oz5;
        let oz4 = oz4 * (-FIX_0_390180644) + oz5;
        o0 += oz1 + oz3;
        o1 += oz2 + oz4;
        o2 += oz2 + oz3;
        o3 += oz1 + oz4;

        let s = CONST_BITS + PASS1_BITS + 3;
        out[x] = (descale(tmp10 + o3, s) + 128).clamp(0, 255) as u8;
        out[7 * stride + x] = (descale(tmp10 - o3, s) + 128).clamp(0, 255) as u8;
        out[stride + x] = (descale(tmp11 + o2, s) + 128).clamp(0, 255) as u8;
        out[6 * stride + x] = (descale(tmp11 - o2, s) + 128).clamp(0, 255) as u8;
        out[2 * stride + x] = (descale(tmp12 + o1, s) + 128).clamp(0, 255) as u8;
        out[5 * stride + x] = (descale(tmp12 - o1, s) + 128).clamp(0, 255) as u8;
        out[3 * stride + x] = (descale(tmp13 + o0, s) + 128).clamp(0, 255) as u8;
        out[4 * stride + x] = (descale(tmp13 - o0, s) + 128).clamp(0, 255) as u8;
    }
}

/// Decodes the components of a JPEG without upsampling or colour conversion.
pub fn decode_raw(data: &[u8], limits: &Limits) -> Result<Raw> {
    raw(data, limits, false)
}
fn raw(data: &[u8], limits: &Limits, mjpeg: bool) -> Result<Raw> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return Err(invalid("no SOI"));
    }
    let mut d = Decoder {
        data,
        pos: 2,
        quant: [None; 4],
        dc: Default::default(),
        ac: Default::default(),
        restart: 0,
        frame: None,
        adobe: None,
        jfif: false,
        orientation: 1,
        eobrun: 0,
    };
    let mut scans = 0;
    while let Some(marker) = d.next_marker() {
        match marker {
            0x01 | 0xd8 => {}
            0xd9 => break,
            0xc0..=0xc2 => {
                let body = d.segment()?;
                d.start_frame(body, marker == 0xc2, limits)?;
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                return Err(unsupported(match marker {
                    0xc3 => "lossless",
                    0xc5..=0xc7 => "hierarchical",
                    _ => "arithmetic coding",
                }));
            }
            0xc4 => {
                let body = d.segment()?;
                d.huffman_tables(body)?;
            }
            0xdb => {
                let body = d.segment()?;
                d.quant_tables(body)?;
            }
            0xdd => {
                let body = d.segment()?;
                let [hi, lo] = *body else {
                    return Err(invalid("DRI"));
                };
                d.restart = usize::from(u16::from_be_bytes([hi, lo]));
            }
            0xda => {
                let body = d.segment()?;
                let scan = d.scan_header(body)?;
                if mjpeg {
                    // AVI frames may omit the four standard T.81 Annex K tables.
                    // Their bodies are the DHT segments of tests/data/baseline-420.jpg.
                    if d.dc.iter().chain(&d.ac).all(Option::is_none) {
                        d.huffman_tables(include_bytes!("mjpeg.dht"))?;
                    }
                    let mut reader = Reader::new(d.data, d.pos);
                    d.decode_scan(&scan, &mut reader)?;
                    d.pos = reader.pos;
                } else {
                    d.scan(&scan);
                }
                scans += 1;
                if !d.frame.as_ref().unwrap().progressive {
                    // A sequential frame with all its components in one scan is complete.
                    let total = d.frame.as_ref().unwrap().components.len();
                    if scan.members.len() == total {
                        break;
                    }
                }
            }
            0xe0..=0xef => {
                let body = d.segment()?;
                d.app(marker, body);
            }
            0xdc => return Err(unsupported("DNL")),
            _ => {
                // COM, JPG extensions and unknown markers with a length.
                d.segment()?;
            }
        }
    }
    let frame = d.frame.ok_or_else(|| invalid("no frame"))?;
    if scans == 0 {
        return Err(invalid("no scan"));
    }
    let model = match frame.components.len() {
        1 => ColorModel::Gray,
        3 => {
            let rgb_ids = frame.components.iter().map(|c| c.id).eq(*b"RGB");
            match d.adobe {
                Some(0) => ColorModel::Rgb,
                Some(_) => ColorModel::Ycbcr,
                None if d.jfif => ColorModel::Ycbcr,
                None if rgb_ids => ColorModel::Rgb,
                None => ColorModel::Ycbcr,
            }
        }
        4 => match d.adobe {
            Some(2) => ColorModel::Ycck,
            _ => ColorModel::Cmyk,
        },
        _ => return Err(unsupported("two-component frame")),
    };
    let hmax = frame.components.iter().map(|c| c.h).max().unwrap();
    let vmax = frame.components.iter().map(|c| c.v).max().unwrap();
    let mut factors = Vec::new();
    let mut planes = Vec::new();
    let mut dequantised = [0i32; 64];
    for c in &frame.components {
        let quant = c.quant.unwrap_or([0; 64]);
        let stride = c.width.div_ceil(8) * 8;
        let rows = c.height.div_ceil(8) * 8;
        let mut plane = vec![0u8; stride * rows];
        for by in 0..rows / 8 {
            for bx in 0..stride / 8 {
                let at = (by * c.bw + bx) * 64;
                for (k, value) in dequantised.iter_mut().enumerate() {
                    *value = i32::from(c.coefs[at + k]) * i32::from(quant[k]);
                }
                idct(&dequantised, &mut plane[by * 8 * stride + bx * 8..], stride);
            }
        }
        // Crop to the component's size (avoid copying when aligned to 8-pixel MCU grid).
        let data = if stride == c.width && rows == c.height {
            plane
        } else {
            let mut data = Vec::with_capacity(c.width * c.height);
            for y in 0..c.height {
                data.extend_from_slice(&plane[y * stride..y * stride + c.width]);
            }
            data
        };
        factors.push((hmax / c.h, vmax / c.v));
        planes.push(Plane {
            width: c.width,
            height: c.height,
            data,
        });
    }
    Ok(Raw {
        width: frame.width,
        height: frame.height,
        model,
        factors,
        planes,
        orientation: d.orientation,
    })
}

/// Source sample pairs and weights (out of `2 * factor`) for output `o`. At a factor of two,
/// linear interpolation between centred samples: output `o` sits at source position
/// `(o + 0.5) / 2 - 0.5`. Other factors repeat samples, as libjpeg does.
fn taps(o: usize, factor: usize, size: usize) -> (usize, usize, u32) {
    if factor != 2 {
        let i = (o / factor).min(size - 1);
        return (i, i, 0);
    }
    let at = (2 * o + 1) as isize - factor as isize;
    let span = 2 * factor as isize;
    let first = at.div_euclid(span);
    let weight = at.rem_euclid(span) as u32;
    let clamp = |i: isize| i.clamp(0, size as isize - 1) as usize;
    (clamp(first), clamp(first + 1), weight)
}

/// Upsamples a plane by `fx` x `fy` to `width` x `height`: libjpeg's "fancy" triangle filter
/// in each direction subsampled by two, sample repetition for other factors.
pub fn upsample(plane: &Plane, fx: usize, fy: usize, width: usize, height: usize) -> Vec<u8> {
    if fx == 1 && fy == 1 {
        return plane.data.clone();
    }
    let (sw, sh) = (plane.width, plane.height);
    if fx == 2 && fy == 2 && sw >= 2 && (width == 2 * sw || width == 2 * sw - 1) {
        let mut row = vec![0u32; sw];
        let mut out = vec![0u8; width * height];
        for y in 0..height {
            let (a, b, wy) = taps(y, 2, sh);
            let top = &plane.data[a * sw..(a + 1) * sw];
            let bottom = &plane.data[b * sw..(b + 1) * sw];
            let wy_inv = 4 - wy;
            for x in 0..sw {
                row[x] = wy_inv * u32::from(top[x]) + wy * u32::from(bottom[x]);
            }
            let line = &mut out[y * width..(y + 1) * width];
            line[0] = ((4 * row[0] + 8) >> 4) as u8;
            let pairs = (width - 1) / 2;
            for p in 0..pairs {
                let r0 = row[p];
                let r1 = row[p + 1];
                line[1 + 2 * p] = ((3 * r0 + r1 + 8) >> 4) as u8;
                line[2 + 2 * p] = ((r0 + 3 * r1 + 8) >> 4) as u8;
            }
            if width.is_multiple_of(2) {
                line[width - 1] = ((4 * row[sw - 1] + 8) >> 4) as u8;
            }
        }
        return out;
    }
    let (spanx, spany) = (2 * fx as u32, 2 * fy as u32);
    let columns: Vec<_> = (0..width).map(|x| taps(x, fx, sw)).collect();
    let mut row = vec![0u32; sw];
    let mut out = vec![0u8; width * height];
    let total = spanx * spany;
    for y in 0..height {
        let (a, b, w) = taps(y, fy, sh);
        let (top, bottom) = (
            &plane.data[a * sw..(a + 1) * sw],
            &plane.data[b * sw..(b + 1) * sw],
        );
        for (x, value) in row.iter_mut().enumerate() {
            *value = (spany - w) * u32::from(top[x]) + w * u32::from(bottom[x]);
        }
        let line = &mut out[y * width..(y + 1) * width];
        for (value, &(a, b, w)) in line.iter_mut().zip(&columns) {
            *value = (((spanx - w) * row[a] + w * row[b] + total / 2) / total) as u8;
        }
    }
    out
}

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Full-range BT.601 YCbCr to RGB (T.871).
pub fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (i32::from(y), i32::from(cb) - 128, i32::from(cr) - 128);
    [
        clamp(y + ((91881 * cr + 32768) >> 16)),
        clamp(y + ((-22554 * cb - 46802 * cr + 32768) >> 16)),
        clamp(y + ((116130 * cb + 32768) >> 16)),
    ]
}

pub fn decode(data: &[u8], limits: &Limits) -> Result<Image> {
    image(decode_raw(data, limits)?)
}
pub(super) fn mjpeg(data: &[u8]) -> Result<Image> {
    image(raw(data, &Limits::default(), true)?)
}
fn image(raw: Raw) -> Result<Image> {
    let (width, height) = (raw.width, raw.height);
    let mut full: Vec<Vec<u8>> = raw
        .planes
        .into_iter()
        .zip(&raw.factors)
        .map(|(p, &(fx, fy))| {
            if fx == 1 && fy == 1 && p.width == width && p.height == height {
                p.data
            } else {
                upsample(&p, fx, fy, width, height)
            }
        })
        .collect();
    let pixels = match raw.model {
        ColorModel::Gray => {
            let luma = full.pop().unwrap();
            Pixels::Ycbcr([luma, vec![128; width * height], vec![128; width * height]])
        }
        ColorModel::Ycbcr => {
            let [y, cb, cr]: [Vec<u8>; 3] = full.try_into().unwrap();
            Pixels::Ycbcr([y, cb, cr])
        }
        model => {
            let mut rgba = vec![255u8; width * height * 4];
            for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let rgb = match model {
                    ColorModel::Rgb => [full[0][i], full[1][i], full[2][i]],
                    _ => {
                        // YCCK carries C, M, Y uninverted as YCbCr "RGB"; K stays inverted.
                        let cmy = if model == ColorModel::Ycck {
                            ycbcr_to_rgb(full[0][i], full[1][i], full[2][i]).map(|v| 255 - v)
                        } else {
                            [full[0][i], full[1][i], full[2][i]]
                        };
                        let k = u32::from(full[3][i]);
                        cmy.map(|c| ((u32::from(c) * k + 127) / 255) as u8)
                    }
                };
                px[..3].copy_from_slice(&rgb);
            }
            Pixels::Rgba(rgba)
        }
    };
    Ok(Image {
        width: width as u32,
        height: height as u32,
        pixels,
    }
    .orient(raw.orientation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_idct_of_a_dc_block_is_flat() {
        let mut input = [0i32; 64];
        input[0] = 80; // 80 / 8 = 10 above mid-grey
        let mut out = [0u8; 64];
        idct(&input, &mut out, 8);
        assert!(out.iter().all(|&v| v == 138), "{out:?}");
    }

    #[test]
    fn fancy_upsampling_interpolates_between_centred_samples() {
        let plane = Plane {
            width: 2,
            height: 1,
            data: vec![0, 160],
        };
        assert_eq!(upsample(&plane, 2, 1, 4, 1), [0, 40, 120, 160]);
        assert_eq!(upsample(&plane, 2, 1, 3, 1), [0, 40, 120]);
        let column = Plane {
            width: 1,
            height: 2,
            data: vec![0, 160],
        };
        assert_eq!(upsample(&column, 1, 2, 1, 4), [0, 40, 120, 160]);
        assert_eq!(
            upsample(&plane, 4, 1, 8, 1),
            [0, 0, 0, 0, 160, 160, 160, 160]
        );
    }

    #[test]
    fn colour_conversion_keeps_grey_and_primaries() {
        assert_eq!(ycbcr_to_rgb(128, 128, 128), [128, 128, 128]);
        assert_eq!(ycbcr_to_rgb(76, 85, 255), [254, 0, 0]);
        assert_eq!(ycbcr_to_rgb(255, 128, 128), [255, 255, 255]);
    }
}
