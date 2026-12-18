//! Software DNxHD and DNxHR decoder (SMPTE VC-3).
//!
//! The decoder reads the frame header itself: CID, bit depth, 4:2:2 or 4:4:4,
//! interlace and adaptive macroblock interlace, the run-length coded
//! codebooks and the row scan index. Rows are independent bitstreams, so each
//! Slices/rows are independent bitstreams, so each coding unit is split into
//! macroblock-row bands and decoded by persistent `rpv_core::pool::WorkerPool`
//! workers; every worker owns a disjoint band of the three output planes.
//! Interlaced packets carry two coding units, laid into the output frame by
//! field parity.

#![forbid(unsafe_code)]
#![allow(
    clippy::explicit_counter_loop,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]

mod bits;
mod idct;
mod tables;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use bits::Bits;
use rpv_core::pool::WorkerPool;
use rpv_core::simd::append_packed_row;
use rpv_core::{ColorInfo, Error, Packet, PixelFormat, Plane, Result, VideoDecoder, VideoFrame};
use tables::{CidEntry, cid_entry};

/// Upper bound for the sample buffers of one frame. A damaged header cannot
/// make the decoder reserve more than this.
const MAX_FRAME_BYTES: usize = 64 << 20;
const MAX_DIMENSION: usize = 8192;
const MAX_MB_ROWS: usize = 512;
const MAX_MB_COLUMNS: usize = 512;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Default)]
pub struct Decoder {
    queue: VecDeque<VideoFrame>,
    pool: Option<WorkerPool>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    fn worker_pool(&mut self, threads: usize) -> Result<Option<&WorkerPool>> {
        if threads <= 1 {
            return Ok(None);
        }
        match self.pool.as_mut() {
            Some(pool) if pool.len() >= threads => {}
            Some(pool) => {
                pool.resize(threads)
                    .map_err(|e| Error::Invalid(format!("dnxhd worker pool: {e}")))?;
            }
            None => {
                self.pool = Some(
                    WorkerPool::new("dnxhd-dec", threads)
                        .map_err(|e| Error::Invalid(format!("dnxhd worker pool: {e}")))?,
                );
            }
        }
        Ok(self.pool.as_ref())
    }
}

fn be16(data: &[u8], at: usize) -> Result<u16> {
    let bytes = data
        .get(at..at + 2)
        .ok_or_else(|| Error::Invalid("dnxhd truncated 16-bit field".into()))?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| Error::Invalid("dnxhd truncated 32-bit field".into()))?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[derive(Clone)]
struct Header {
    cid: u32,
    width: usize,
    height: usize,
    mb_width: usize,
    mb_height: usize,
    data_offset: usize,
    coding_unit_size: usize,
    bit_depth: u8,
    is_444: bool,
    act: bool,
    mbaff: bool,
    interlaced: bool,
    parity: u8,
    scan: Vec<u32>,
    color: ColorInfo,
}

fn header_prefix(data: &[u8]) -> Option<bool> {
    if data.len() < 5 {
        return None;
    }
    let prefix = (u64::from(be32(data, 0).ok()?) << 16) | (u64::from(data[4]) << 8);
    if prefix == 0x0000_0280_0100 || prefix == 0x0000_0280_0200 {
        return Some(false);
    }
    let data_offset = (prefix >> 16) as usize;
    if prefix & 0xFFFF_0000_FFFF == 0x0300
        && (0x280..=0x2170).contains(&data_offset)
        && data_offset.is_multiple_of(4)
    {
        return Some(true);
    }
    None
}

fn parse_header(data: &[u8], parity: Option<u8>) -> Result<Header> {
    if data.len() < 0x280 {
        return Err(Error::Invalid("dnxhd header shorter than 640 bytes".into()));
    }
    let hr = header_prefix(data).ok_or_else(|| Error::Invalid("dnxhd header prefix".into()))?;
    let bit_depth = match data[0x21] >> 5 {
        1 => 8,
        2 => 10,
        3 => 12,
        _ => return Err(Error::Invalid("dnxhd bit depth".into())),
    };
    let cid = be32(data, 0x28)?;
    let entry = cid_entry(cid).ok_or_else(|| Error::Unsupported(format!("dnxhd cid {cid}")))?;
    if entry.bit_depth != 0 && entry.bit_depth != bit_depth {
        return Err(Error::Invalid("dnxhd bit depth mismatches cid".into()));
    }
    if data[7] & 1 != 0 {
        return Err(Error::Unsupported("dnxhd alpha".into()));
    }
    let interlaced = data[5] & 2 != 0;
    let mut height = be16(data, 0x18)? as usize;
    let mut width = be16(data, 0x1a)? as usize;
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(Error::Invalid("dnxhd dimensions".into()));
    }
    if entry.width != 0 && width != entry.width as usize {
        // The DNx100 profiles code a wider raster and signal the real width
        // through the sample aspect ratio.
        width = entry.width as usize;
    }
    if entry.coding_unit_size != 0 && data.len() < entry.coding_unit_size as usize {
        return Err(Error::Invalid("dnxhd coding unit shorter than cid".into()));
    }
    let mb_width = (width + 15) >> 4;
    let mb_height = be16(data, 0x16c)? as usize;
    if mb_width == 0 || mb_width > MAX_MB_COLUMNS || mb_height == 0 || mb_height > MAX_MB_ROWS {
        return Err(Error::Invalid("dnxhd macroblock grid".into()));
    }
    if (height + 15) >> 4 == mb_height && interlaced {
        height <<= 1;
    }
    let data_offset = if mb_height > 68 {
        if !hr {
            return Err(Error::Invalid("dnxhd too many macroblock rows".into()));
        }
        0x170 + (mb_height << 2)
    } else {
        0x280
    };
    if (mb_height << usize::from(interlaced)) > (height + 15) >> 4 {
        return Err(Error::Invalid("dnxhd macroblock height".into()));
    }
    if data.len() < data_offset {
        return Err(Error::Invalid("dnxhd header past packet end".into()));
    }
    let payload = data.len() - data_offset;
    let mut scan = Vec::with_capacity(mb_height);
    for row in 0..mb_height {
        let at = 0x170 + (row << 2);
        let index = be32(data, at)?;
        if index as usize > payload {
            return Err(Error::Invalid("dnxhd row scan index".into()));
        }
        scan.push(index);
    }
    let mut matrix = match (data[0x2c] >> 1) & 3 {
        0 => 1,
        1 => 9,
        2 => 10,
        _ => 2,
    };
    let is_444 = (data[0x2c] >> 6) & 1 != 0;
    let act = data[0x2c] & 1 != 0;
    if is_444 && bit_depth == 8 {
        return Err(Error::Unsupported("dnxhd 4:4:4 8-bit".into()));
    }
    if is_444 && !act {
        matrix = 0;
    }
    Ok(Header {
        cid,
        width,
        height,
        mb_width,
        mb_height,
        data_offset,
        coding_unit_size: entry.coding_unit_size as usize,
        bit_depth,
        is_444,
        act,
        mbaff: (data[6] >> 5) & 1 != 0,
        interlaced,
        parity: parity.unwrap_or(data[5] & 1),
        scan,
        color: ColorInfo {
            matrix,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
    })
}

/// Nominal packet size of a raw elementary-stream frame, used by callers that
/// split a `.dnxhr` file into coding units.
pub fn raw_frame_size(cid: u32, width: u32, height: u32) -> Option<usize> {
    let entry = cid_entry(cid)?;
    if entry.frame_size != 0 {
        return Some(entry.frame_size as usize);
    }
    let (num, den) = entry.packet_scale;
    if den == 0 {
        return None;
    }
    let mut size = u64::from(height).div_ceil(16) * u64::from(width).div_ceil(16) * u64::from(num)
        / u64::from(den);
    size = (size + 2048) / 4096 * 4096;
    Some(size.max(8192) as usize)
}

#[derive(Clone, Copy)]
struct Node {
    child: [i32; 2],
    symbol: i32,
}

const VLC_LUT_BITS: u32 = 9;
const VLC_LUT_SIZE: usize = 1 << VLC_LUT_BITS;

struct Vlc {
    nodes: Vec<Node>,
    lut: [(i32, u8); VLC_LUT_SIZE],
}

impl Vlc {
    fn build(codes: &[u16], bits: &[u8], symbols: &[u16]) -> Result<Self> {
        let mut nodes = vec![Node {
            child: [-1, -1],
            symbol: -1,
        }];
        let mut lut = [(-1i32, 0u8); VLC_LUT_SIZE];
        for (index, (&code, &len)) in codes.iter().zip(bits).enumerate() {
            if len == 0 || len > 16 {
                return Err(Error::Invalid("dnxhd vlc code length".into()));
            }
            let symbol = *symbols
                .get(index)
                .ok_or_else(|| Error::Invalid("dnxhd vlc symbol".into()))?;
            let mut node = 0usize;
            for shift in (0..len).rev() {
                let bit = usize::from((code >> shift) & 1);
                let next = nodes[node].child[bit];
                if shift == 0 {
                    if next != -1 {
                        return Err(Error::Invalid("dnxhd vlc duplicate code".into()));
                    }
                    let leaf = nodes.len();
                    nodes.push(Node {
                        child: [-1, -1],
                        symbol: i32::from(symbol),
                    });
                    nodes[node].child[bit] = leaf as i32;
                    node = leaf;
                } else {
                    if next == -1 {
                        let internal = nodes.len();
                        nodes.push(Node {
                            child: [-1, -1],
                            symbol: -1,
                        });
                        nodes[node].child[bit] = internal as i32;
                        node = internal;
                    } else {
                        node = next as usize;
                        if nodes[node].symbol >= 0 {
                            return Err(Error::Invalid("dnxhd vlc prefix collision".into()));
                        }
                    }
                }
            }
            if u32::from(len) <= VLC_LUT_BITS {
                let pad = VLC_LUT_BITS - u32::from(len);
                let start = usize::from(code) << pad;
                let count = 1usize << pad;
                lut[start..start + count].fill((i32::from(symbol), len));
            }
        }
        Ok(Self { nodes, lut })
    }

    #[inline(always)]
    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16> {
        let (idx, avail) = bits.peek9();
        if avail == 0 {
            return Err(Error::Invalid("dnxhd truncated bitstream".into()));
        }
        let (sym, len) = self.lut[idx as usize];
        if len > 0 {
            if u32::from(len) <= avail {
                bits.consume_cached(u32::from(len));
                return Ok(sym as u16);
            }
            return Err(Error::Invalid("dnxhd truncated bitstream".into()));
        }
        let mut node = 0usize;
        for _ in 0..16 {
            let bit = bits.read_bit()? as usize;
            let next = self.nodes[node].child[bit];
            if next < 0 {
                return Err(Error::Invalid("dnxhd vlc code".into()));
            }
            node = next as usize;
            if self.nodes[node].symbol >= 0 {
                return Ok(self.nodes[node].symbol as u16);
            }
        }
        Err(Error::Invalid("dnxhd vlc too long".into()))
    }
}

type TablesCache = OnceLock<Mutex<Vec<((u32, u8), Arc<Tables>)>>>;

fn cached_tables(cid: u32, bit_depth: u8, entry: &CidEntry) -> Result<Arc<Tables>> {
    static CACHE: TablesCache = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, tables)) = guard.iter().find(|&&(k, _)| k == (cid, bit_depth)) {
            return Ok(Arc::clone(tables));
        }
    }
    let built = Arc::new(Tables::new(entry, bit_depth)?);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, tables)) = guard.iter().find(|&&(k, _)| k == (cid, bit_depth)) {
        return Ok(Arc::clone(tables));
    }
    guard.push(((cid, bit_depth), Arc::clone(&built)));
    Ok(built)
}

struct Tables {
    ac: Vlc,
    dc: Vlc,
    run: Vlc,
}

impl Tables {
    fn new(entry: &CidEntry, bit_depth: u8) -> Result<Self> {
        let dc_len = if bit_depth > 8 {
            14.min(entry.dc_codes.len())
        } else {
            12.min(entry.dc_codes.len())
        };
        let dc_codes: Vec<u16> = entry.dc_codes[..dc_len]
            .iter()
            .map(|&value| u16::from(value))
            .collect();
        let dc_symbols: Vec<u16> = (0..dc_len as u16).collect();
        Ok(Self {
            ac: Vlc::build(entry.ac_codes, entry.ac_bits, &(0..257).collect::<Vec<_>>())?,
            dc: Vlc::build(&dc_codes, &entry.dc_bits[..dc_len], &dc_symbols)?,
            run: Vlc::build(
                entry.run_codes,
                entry.run_bits,
                &entry
                    .run
                    .iter()
                    .map(|&value| u16::from(value))
                    .collect::<Vec<_>>(),
            )?,
        })
    }
}

struct Frame {
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
    y_width: usize,
    c_width: usize,
    header: Header,
}

impl Frame {
    fn new(header: &Header) -> Result<Self> {
        let y_width = header.mb_width * 16;
        let height = header.mb_height * 16 * if header.interlaced { 2 } else { 1 };
        let c_width = if header.is_444 { y_width } else { y_width / 2 };
        let samples = (y_width + 2 * c_width)
            .checked_mul(height)
            .ok_or_else(|| Error::Invalid("dnxhd frame size".into()))?;
        if samples
            .checked_mul(2)
            .is_none_or(|bytes| bytes > MAX_FRAME_BYTES)
        {
            return Err(Error::Unsupported("dnxhd frame too large".into()));
        }
        Ok(Self {
            y: vec![0; y_width * height],
            u: vec![0; c_width * height],
            v: vec![0; c_width * height],
            y_width,
            c_width,
            header: header.clone(),
        })
    }

    fn finish(self, pts: i64) -> Result<VideoFrame> {
        let header = &self.header;
        let depth = header.bit_depth;
        let format = match (header.is_444, header.act, depth) {
            (true, true, 10) => PixelFormat::Yuv444p10,
            (true, false, 10) => PixelFormat::Gbrp10,
            (true, true, 12) => PixelFormat::Yuv444p12,
            (true, false, 12) => PixelFormat::Gbrp12,
            (false, _, 12) => PixelFormat::Yuv422p12,
            (false, _, 10) => PixelFormat::Yuv422p10,
            _ => PixelFormat::Yuv422p,
        };
        let widths = [
            header.width,
            if header.is_444 {
                header.width
            } else {
                header.width.div_ceil(2)
            },
            if header.is_444 {
                header.width
            } else {
                header.width.div_ceil(2)
            },
        ];
        let mut planes = Vec::with_capacity(3);
        for (index, (source, width)) in [
            (&self.y, widths[0]),
            (&self.u, widths[1]),
            (&self.v, widths[2]),
        ]
        .into_iter()
        .enumerate()
        {
            let stride = width * if depth == 8 { 1 } else { 2 };
            let mut data = Vec::with_capacity(stride * header.height);
            let source_width = if index == 0 {
                self.y_width
            } else {
                self.c_width
            };
            let packed_bytes = if depth == 8 { 1 } else { 2 };
            for row in 0..header.height {
                let start = row * source_width;
                let samples = source
                    .get(start..start + width.min(source_width))
                    .ok_or_else(|| Error::Invalid("dnxhd plane crop".into()))?;
                append_packed_row(samples, &mut data, packed_bytes);
            }
            planes.push(Plane { stride, data });
        }
        Ok(VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: header.width as u32,
            height: header.height as u32,
            format,
            color: header.color,
            planes,
        }))
    }
}

fn decode_block(
    bits: &mut Bits<'_>,
    header: &Header,
    tables: &Tables,
    n: usize,
    block: &mut [i16; 64],
    last_dc: &mut [i32; 3],
    luma: &[i32; 64],
    chroma: &[i32; 64],
) -> Result<()> {
    block.fill(0);
    let (level_bias, level_shift, dc_shift, index_bits) = match header.bit_depth {
        8 => (32i32, 6u32, 0u32, 4u32),
        10 if header.is_444 || header.cid == 1271 => (32, 6, 0, 6),
        10 => (8, 4, 0, 6),
        12 if header.is_444 => (32, 4, 2, 6),
        12 => (8, 4, 2, 6),
        _ => return Err(Error::Unsupported("dnxhd bit depth".into())),
    };
    let (component, scale, weight) = if !header.is_444 {
        if n & 2 != 0 {
            (1 + (n & 1), chroma, header_entry(header)?.chroma_weight)
        } else {
            (0, luma, header_entry(header)?.luma_weight)
        }
    } else {
        let component = (n >> 1) % 3;
        if component != 0 {
            (component, chroma, header_entry(header)?.chroma_weight)
        } else {
            (0, luma, header_entry(header)?.luma_weight)
        }
    };

    let length = tables.dc.decode(bits)? as u32;
    if length != 0 {
        let level = bits.xbits(length)?;
        last_dc[component] = last_dc[component].wrapping_add(level << dc_shift);
    }
    block[0] = last_dc[component] as i16;

    let entry = header_entry(header)?;
    let eob = entry.eob_index;
    let mut i = 0usize;
    let mut index = tables.ac.decode(bits)?;
    while index != eob {
        let at = usize::from(index) * 2;
        let base = i32::from(
            *entry
                .ac_info
                .get(at)
                .ok_or_else(|| Error::Invalid("dnxhd ac info".into()))?,
        );
        let flags = *entry
            .ac_info
            .get(at + 1)
            .ok_or_else(|| Error::Invalid("dnxhd ac flags".into()))?;
        let negative = bits.read_bit()? != 0;
        let mut level = base;
        if flags & 1 != 0 {
            level = level.wrapping_add((bits.read(index_bits)? as i32) << 7);
        }
        if flags & 2 != 0 {
            let run = tables.run.decode(bits)? as usize;
            i = i.saturating_add(run);
        }
        i += 1;
        if i > 63 {
            return Err(Error::Invalid("dnxhd ac coefficient past block".into()));
        }
        let j = ZIGZAG[i];
        let mut value = level.wrapping_mul(scale[i]);
        value = value.wrapping_add(scale[i] >> 1);
        if level_bias < 32 || i32::from(weight[i]) != level_bias {
            value = value.wrapping_add(level_bias);
        }
        value >>= level_shift;
        block[j] = (if negative { -value } else { value }) as i16;
        index = tables.ac.decode(bits)?;
    }
    Ok(())
}

fn header_entry(header: &Header) -> Result<&'static CidEntry> {
    cid_entry(header.cid).ok_or_else(|| Error::Unsupported(format!("dnxhd cid {}", header.cid)))
}

fn place_macroblock(
    header: &Header,
    frame_y: &mut [u16],
    frame_u: &mut [u16],
    frame_v: &mut [u16],
    blocks: &mut [[i16; 64]; 12],
    x: usize,
    global_row: usize,
    field: u8,
) {
    let y_width = header.mb_width * 16;
    let c_width = if header.is_444 { y_width } else { y_width / 2 };
    let multiplier = if header.interlaced { 2 } else { 1 };
    let luma_step = y_width * multiplier;
    let chroma_step = c_width * multiplier;
    let base = global_row * 16 * multiplier
        + if header.interlaced {
            usize::from(field)
        } else {
            0
        };
    let x16 = x * 16;
    // A frame-coded macroblock uses the normal frame step; an interlaced
    // macroblock is handled by `place_interlaced_macroblock`.
    let (l_stride, l_offset, c_stride, c_offset) =
        (luma_step, 8 * multiplier, chroma_step, 8 * multiplier);

    if !header.is_444 {
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16,
            base,
            &mut blocks[0],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16 + 8,
            base,
            &mut blocks[1],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16,
            base + l_offset,
            &mut blocks[4],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16 + 8,
            base + l_offset,
            &mut blocks[5],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x * 8,
            base,
            &mut blocks[2],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x * 8,
            base,
            &mut blocks[3],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x * 8,
            base + c_offset,
            &mut blocks[6],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x * 8,
            base + c_offset,
            &mut blocks[7],
            header.bit_depth,
        );
    } else {
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16,
            base,
            &mut blocks[0],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16 + 8,
            base,
            &mut blocks[1],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16,
            base + l_offset,
            &mut blocks[6],
            header.bit_depth,
        );
        idct::put(
            frame_y,
            l_stride,
            y_width,
            x16 + 8,
            base + l_offset,
            &mut blocks[7],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x16,
            base,
            &mut blocks[2],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x16 + 8,
            base,
            &mut blocks[3],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x16,
            base + c_offset,
            &mut blocks[8],
            header.bit_depth,
        );
        idct::put(
            frame_u,
            c_stride,
            c_width,
            x16 + 8,
            base + c_offset,
            &mut blocks[9],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x16,
            base,
            &mut blocks[4],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x16 + 8,
            base,
            &mut blocks[5],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x16,
            base + c_offset,
            &mut blocks[10],
            header.bit_depth,
        );
        idct::put(
            frame_v,
            c_stride,
            c_width,
            x16 + 8,
            base + c_offset,
            &mut blocks[11],
            header.bit_depth,
        );
    }
}

fn decode_row(
    payload: &[u8],
    header: &Header,
    tables: &Tables,
    row: usize,
    local_row: usize,
    field: u8,
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
) -> Result<()> {
    let offset = *header
        .scan
        .get(row)
        .ok_or_else(|| Error::Invalid("dnxhd row".into()))? as usize;
    let data = payload
        .get(offset..)
        .ok_or_else(|| Error::Invalid("dnxhd row offset".into()))?;
    let mut bits = Bits::new(data);
    let initial_dc = 1i32 << (header.bit_depth + 2);
    let mut last_dc = [initial_dc; 3];
    let mut luma = [0i32; 64];
    let mut chroma = [0i32; 64];
    let mut last_qscale = 0i32;
    let entry = header_entry(header)?;

    for x in 0..header.mb_width {
        let (interlaced_mb, qscale) = if header.mbaff {
            (bits.read_bit()? != 0, bits.read(10)? as i32)
        } else {
            (false, bits.read(11)? as i32)
        };
        let _act = bits.read_bit()?;
        if qscale != last_qscale {
            for index in 0..64 {
                luma[index] = qscale * i32::from(entry.luma_weight[index]);
                chroma[index] = qscale * i32::from(entry.chroma_weight[index]);
            }
            last_qscale = qscale;
        }
        let mut blocks = [[0i16; 64]; 12];
        let count = 8 + 4 * usize::from(header.is_444);
        for n in 0..count {
            decode_block(
                &mut bits,
                header,
                tables,
                n,
                &mut blocks[n],
                &mut last_dc,
                &luma,
                &chroma,
            )?;
        }
        if header.mbaff && interlaced_mb {
            // Re-run placement for the adaptive macroblock form. The helper
            // reads the frame geometry and writes the same blocks with the
            // doubled line step used by an interlaced macroblock.
            place_interlaced_macroblock(header, y, u, v, &mut blocks, x, local_row, field);
        } else {
            place_macroblock(header, y, u, v, &mut blocks, x, local_row, field);
        }
    }
    Ok(())
}

fn place_interlaced_macroblock(
    header: &Header,
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    blocks: &mut [[i16; 64]; 12],
    x: usize,
    row: usize,
    field: u8,
) {
    let y_width = header.mb_width * 16;
    let c_width = if header.is_444 { y_width } else { y_width / 2 };
    let multiplier = if header.interlaced { 2 } else { 1 };
    let luma_step = y_width * multiplier;
    let chroma_step = c_width * multiplier;
    let base = row * 16 * multiplier
        + if header.interlaced {
            usize::from(field)
        } else {
            0
        };
    let x16 = x * 16;
    let l_stride = luma_step * 2;
    let c_stride = chroma_step * 2;
    let l_offset = 1;
    let c_offset = 1;

    if !header.is_444 {
        idct::put(
            y,
            l_stride,
            y_width,
            x16,
            base,
            &mut blocks[0],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16 + 8,
            base,
            &mut blocks[1],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16,
            base + l_offset,
            &mut blocks[4],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16 + 8,
            base + l_offset,
            &mut blocks[5],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x * 8,
            base,
            &mut blocks[2],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x * 8,
            base,
            &mut blocks[3],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x * 8,
            base + c_offset,
            &mut blocks[6],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x * 8,
            base + c_offset,
            &mut blocks[7],
            header.bit_depth,
        );
    } else {
        idct::put(
            y,
            l_stride,
            y_width,
            x16,
            base,
            &mut blocks[0],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16 + 8,
            base,
            &mut blocks[1],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16,
            base + l_offset,
            &mut blocks[6],
            header.bit_depth,
        );
        idct::put(
            y,
            l_stride,
            y_width,
            x16 + 8,
            base + l_offset,
            &mut blocks[7],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x16,
            base,
            &mut blocks[2],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x16 + 8,
            base,
            &mut blocks[3],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x16,
            base + c_offset,
            &mut blocks[8],
            header.bit_depth,
        );
        idct::put(
            u,
            c_stride,
            c_width,
            x16 + 8,
            base + c_offset,
            &mut blocks[9],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x16,
            base,
            &mut blocks[4],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x16 + 8,
            base,
            &mut blocks[5],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x16,
            base + c_offset,
            &mut blocks[10],
            header.bit_depth,
        );
        idct::put(
            v,
            c_stride,
            c_width,
            x16 + 8,
            base + c_offset,
            &mut blocks[11],
            header.bit_depth,
        );
    }
}

fn decode_band(
    payload: &[u8],
    header: &Header,
    tables: &Tables,
    first_row: usize,
    rows: usize,
    field: u8,
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
) -> Result<()> {
    for row in 0..rows {
        decode_row(
            payload,
            header,
            tables,
            first_row + row,
            row,
            field,
            y,
            u,
            v,
        )?;
    }
    Ok(())
}

fn validate_frame_bounds(header: &Header) -> Result<(usize, usize, usize)> {
    let y_width = header.mb_width * 16;
    let height = header.mb_height * 16 * if header.interlaced { 2 } else { 1 };
    let c_width = if header.is_444 { y_width } else { y_width / 2 };
    let samples = (y_width + 2 * c_width)
        .checked_mul(height)
        .ok_or_else(|| Error::Invalid("dnxhd frame size".into()))?;
    if samples
        .checked_mul(2)
        .is_none_or(|bytes| bytes > MAX_FRAME_BYTES)
    {
        return Err(Error::Unsupported("dnxhd frame too large".into()));
    }
    Ok((y_width, c_width, height))
}

fn plane_format_and_widths(header: &Header) -> (PixelFormat, [usize; 3]) {
    let depth = header.bit_depth;
    let format = match (header.is_444, header.act, depth) {
        (true, true, 10) => PixelFormat::Yuv444p10,
        (true, false, 10) => PixelFormat::Gbrp10,
        (true, true, 12) => PixelFormat::Yuv444p12,
        (true, false, 12) => PixelFormat::Gbrp12,
        (false, _, 12) => PixelFormat::Yuv422p12,
        (false, _, 10) => PixelFormat::Yuv422p10,
        _ => PixelFormat::Yuv422p,
    };
    let cw = if header.is_444 {
        header.width
    } else {
        header.width.div_ceil(2)
    };
    (format, [header.width, cw, cw])
}

fn pack_band_rows(
    src: &[u16],
    src_width: usize,
    vis_width: usize,
    vis_rows: usize,
    packed_bytes: usize,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(vis_width * packed_bytes * vis_rows);
    let copy_w = vis_width.min(src_width);
    for row in 0..vis_rows {
        let start = row * src_width;
        let samples = src
            .get(start..start + copy_w)
            .ok_or_else(|| Error::Invalid("dnxhd plane crop".into()))?;
        append_packed_row(samples, &mut out, packed_bytes);
    }
    Ok(out)
}

fn decode_field(
    payload: &[u8],
    header: &Arc<Header>,
    tables: &Arc<Tables>,
    pool: Option<&WorkerPool>,
    frame: &mut Frame,
    field: u8,
) -> Result<()> {
    let multiplier = if header.interlaced { 2 } else { 1 };
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(8)
        .min(header.mb_height)
        .max(1);
    let rows_per_band = header.mb_height.div_ceil(threads);
    let band_count = header.mb_height.div_ceil(rows_per_band);
    if band_count <= 1 || pool.is_none() {
        return decode_band(
            payload,
            header,
            tables,
            0,
            header.mb_height,
            field,
            &mut frame.y,
            &mut frame.u,
            &mut frame.v,
        );
    }

    let pool = pool.expect("checked is_some above");
    let span = rows_per_band * 16 * multiplier;
    let y_width = frame.y_width;
    let c_width = frame.c_width;
    let payload_arc: Arc<[u8]> = Arc::from(payload);
    struct FieldBand {
        start_line: usize,
        band_lines: usize,
        y: Vec<u16>,
        u: Vec<u16>,
        v: Vec<u16>,
    }
    let mut handles = Vec::with_capacity(band_count);
    let mut first_row = 0usize;
    for _ in 0..band_count {
        let rows = (header.mb_height - first_row).min(rows_per_band);
        let band_lines = rows * 16 * multiplier;
        let p = Arc::clone(&payload_arc);
        let h = Arc::clone(header);
        let t = Arc::clone(tables);
        handles.push(pool.submit(move || -> Result<FieldBand> {
            let mut y = vec![0u16; band_lines * y_width];
            let mut u = vec![0u16; band_lines * c_width];
            let mut v = vec![0u16; band_lines * c_width];
            decode_band(&p, &h, &t, first_row, rows, field, &mut y, &mut u, &mut v)?;
            Ok(FieldBand {
                start_line: first_row * span,
                band_lines,
                y,
                u,
                v,
            })
        }));
        first_row += rows;
    }
    for handle in handles {
        let FieldBand {
            start_line,
            band_lines,
            y: y_band,
            u: u_band,
            v: v_band,
        } = handle
            .join()
            .map_err(|_| Error::Invalid("dnxhd row thread panicked".into()))??;
        let step = if header.interlaced { 2 } else { 1 };
        let start_parity = if header.interlaced {
            usize::from(field)
        } else {
            0
        };
        for line in (start_parity..band_lines).step_by(step) {
            let dst_line = start_line + line;
            let dst_y = dst_line * y_width;
            let src_y = line * y_width;
            frame.y[dst_y..dst_y + y_width].copy_from_slice(&y_band[src_y..src_y + y_width]);
            let dst_c = dst_line * c_width;
            let src_c = line * c_width;
            frame.u[dst_c..dst_c + c_width].copy_from_slice(&u_band[src_c..src_c + c_width]);
            frame.v[dst_c..dst_c + c_width].copy_from_slice(&v_band[src_c..src_c + c_width]);
        }
    }
    Ok(())
}

fn decode_progressive_parallel(
    payload: &[u8],
    header: &Arc<Header>,
    tables: &Arc<Tables>,
    pool: &WorkerPool,
    y_width: usize,
    c_width: usize,
    pts: i64,
) -> Result<VideoFrame> {
    let threads = pool.len().min(header.mb_height).max(1);
    let rows_per_band = header.mb_height.div_ceil(threads);
    let band_count = header.mb_height.div_ceil(rows_per_band);
    let payload_arc: Arc<[u8]> = Arc::from(payload);
    let packed_bytes = if header.bit_depth == 8 { 1 } else { 2 };
    let (format, widths) = plane_format_and_widths(header);
    let mut handles = Vec::with_capacity(band_count);
    let mut first_row = 0usize;
    for _ in 0..band_count {
        let rows = (header.mb_height - first_row).min(rows_per_band);
        let p = Arc::clone(&payload_arc);
        let h = Arc::clone(header);
        let t = Arc::clone(tables);
        handles.push(pool.submit(move || -> Result<[Vec<u8>; 3]> {
            let band_lines = rows * 16;
            let mut y = vec![0u16; band_lines * y_width];
            let mut u = vec![0u16; band_lines * c_width];
            let mut v = vec![0u16; band_lines * c_width];
            decode_band(&p, &h, &t, first_row, rows, 0, &mut y, &mut u, &mut v)?;
            let start_px_row = first_row * 16;
            let vis_rows = h.height.saturating_sub(start_px_row).min(band_lines);
            Ok([
                pack_band_rows(&y, y_width, widths[0], vis_rows, packed_bytes)?,
                pack_band_rows(&u, c_width, widths[1], vis_rows, packed_bytes)?,
                pack_band_rows(&v, c_width, widths[2], vis_rows, packed_bytes)?,
            ])
        }));
        first_row += rows;
    }
    let mut plane_data = [
        Vec::with_capacity(widths[0] * packed_bytes * header.height),
        Vec::with_capacity(widths[1] * packed_bytes * header.height),
        Vec::with_capacity(widths[2] * packed_bytes * header.height),
    ];
    for handle in handles {
        let band = handle
            .join()
            .map_err(|_| Error::Invalid("dnxhd row thread panicked".into()))??;
        for idx in 0..3 {
            plane_data[idx].extend_from_slice(&band[idx]);
        }
    }
    let [py, pu, pv] = plane_data;
    Ok(VideoFrame::new(rpv_core::VideoFrameParts {
        pts,
        width: header.width as u32,
        height: header.height as u32,
        format,
        color: header.color,
        planes: vec![
            Plane {
                stride: widths[0] * packed_bytes,
                data: py,
            },
            Plane {
                stride: widths[1] * packed_bytes,
                data: pu,
            },
            Plane {
                stride: widths[2] * packed_bytes,
                data: pv,
            },
        ],
    }))
}

fn decode_packet(decoder: &mut Decoder, packet: &Packet) -> Result<VideoFrame> {
    if packet.data.len() < 0x280 {
        return Err(Error::Invalid("dnxhd packet too short".into()));
    }
    let first = Arc::new(parse_header(&packet.data, None)?);
    let entry = header_entry(&first)?;
    let tables = cached_tables(first.cid, first.bit_depth, entry)?;
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(8)
        .min(first.mb_height)
        .max(1);
    let _ = decoder.worker_pool(threads)?;
    let pool = decoder.pool.as_ref();
    let unit = first.coding_unit_size;
    let first_payload = if first.interlaced && unit != 0 {
        packet
            .data
            .get(..unit)
            .ok_or_else(|| Error::Invalid("dnxhd first field".into()))?
    } else {
        &packet.data[..]
    };
    if !first.interlaced {
        let (y_width, c_width, _) = validate_frame_bounds(&first)?;
        if let Some(pool) = pool.filter(|_| threads > 1) {
            return decode_progressive_parallel(
                &first_payload[first.data_offset..],
                &first,
                &tables,
                pool,
                y_width,
                c_width,
                packet.pts.unwrap_or(0),
            );
        }
    }
    let mut frame = Frame::new(&first)?;
    decode_field(
        &first_payload[first.data_offset..],
        &first,
        &tables,
        pool,
        &mut frame,
        if first.interlaced { first.parity } else { 0 },
    )?;
    if first.interlaced {
        if unit == 0 || packet.data.len() < unit * 2 {
            return Err(Error::Invalid("dnxhd missing second field".into()));
        }
        let second_data = &packet.data[unit..unit * 2];
        let second = Arc::new(parse_header(second_data, Some(1 - first.parity))?);
        if second.width != first.width
            || second.height != first.height
            || second.bit_depth != first.bit_depth
            || second.is_444 != first.is_444
            || second.mb_width != first.mb_width
            || second.mb_height != first.mb_height
        {
            return Err(Error::Invalid("dnxhd field format changed".into()));
        }
        decode_field(
            &second_data[second.data_offset..],
            &second,
            &tables,
            pool,
            &mut frame,
            1 - first.parity,
        )?;
    }
    frame.finish(packet.pts.unwrap_or(0))
}

impl VideoDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        if self.queue.len() >= 4 {
            return Err(Error::Invalid("unconsumed video output limit".into()));
        }
        if packet.data.is_empty() {
            return Err(Error::Invalid("dnxhd empty packet".into()));
        }
        let frame = decode_packet(self, packet)?;
        let queued: usize = self
            .queue
            .iter()
            .flat_map(|frame| &frame.planes)
            .map(|plane| plane.data.len())
            .sum();
        let bytes: usize = frame.planes.iter().map(|plane| plane.data.len()).sum();
        if queued.saturating_add(bytes) > 64 << 20 {
            return Err(Error::Invalid("unconsumed video byte limit".into()));
        }
        self.queue.push_back(frame);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.queue.pop_front())
    }

    fn flush(&mut self) {
        self.queue.clear();
    }
}

#[cfg(test)]
mod byte_budget_tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    fn byte_budget_is_independent_of_frame_count() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/dnxhr-lb.mov");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let index = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .index;
        let packet = loop {
            let p = demux.read_packet().unwrap().unwrap();
            if p.stream == index {
                break p;
            }
        };
        let mut decoder = Decoder::new();
        decoder.send(&packet).unwrap();
        // Inject retained payload at the byte ceiling while leaving count below four.
        let mut retained = decoder.receive().unwrap().unwrap();
        retained.planes[0].data.resize(64 << 20, 0);
        decoder.queue.push_back(retained);
        assert!(decoder.send(&packet).is_err());
        decoder.flush();
        decoder.send(&packet).unwrap();
        assert!(decoder.receive().unwrap().is_some());
    }
}
