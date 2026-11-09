//! Software Apple ProRes decoder (422 Proxy/LT/Standard/HQ and 4444).
//!
//! The decoder parses the `icpf` frame itself: frame and picture headers,
//! quantization matrices, slice index tables, the adaptive DC/AC codebooks and
//! the integer inverse transform. 4:2:2 profiles decode to 10-bit YUV; 4444
//! decodes internally at 12 bits, drops alpha and converts the visible samples
//! to 10-bit. Interlaced frames carry two fields in one packet, laid into the
//! output frame by field parity.
//!
//! Slices are independent, so each field is split into row bands and decoded by
//! `std::thread` workers. Every worker owns a disjoint band of the three output
//! planes.

#![forbid(unsafe_code)]
#![allow(
    clippy::explicit_counter_loop,
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::collapsible_if
)]

mod bits;
mod idct;

use std::collections::VecDeque;

use bits::Bits;
use rpv_core::{ColorInfo, Error, Packet, PixelFormat, Plane, Result, VideoDecoder, VideoFrame};

/// Upper bound for one decoded frame, so a damaged header cannot request an
/// unbounded allocation.
const MAX_FRAME_BYTES: usize = 64 << 20;
const MAX_DIMENSION: u32 = 8192;
const MAX_SLICES: usize = 1 << 20;

const PROGRESSIVE_SCAN: [u8; 64] = [
    0, 1, 8, 9, 2, 3, 10, 11, 16, 17, 24, 25, 18, 19, 26, 27, 4, 5, 12, 20, 13, 6, 7, 14, 21, 28,
    29, 22, 15, 23, 30, 31, 32, 33, 40, 48, 41, 34, 35, 42, 49, 56, 57, 50, 43, 36, 37, 44, 51, 58,
    59, 52, 45, 38, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const INTERLACED_SCAN: [u8; 64] = [
    0, 8, 1, 9, 16, 24, 17, 25, 2, 10, 3, 11, 18, 26, 19, 27, 32, 40, 33, 34, 41, 48, 56, 49, 42,
    35, 43, 50, 57, 58, 51, 59, 4, 12, 5, 6, 13, 20, 28, 21, 14, 7, 15, 22, 29, 36, 44, 37, 30, 23,
    31, 38, 45, 52, 60, 53, 46, 39, 47, 54, 61, 62, 55, 63,
];

const FIRST_DC_CB: u8 = 0xB8;
const DC_CODEBOOK: [u8; 7] = [0x04, 0x28, 0x28, 0x4D, 0x4D, 0x70, 0x70];
const RUN_TO_CB: [u8; 16] = [
    0x06, 0x06, 0x05, 0x05, 0x04, 0x29, 0x29, 0x29, 0x29, 0x28, 0x28, 0x28, 0x28, 0x28, 0x28, 0x4C,
];
const LEVEL_TO_CB: [u8; 10] = [0x04, 0x0A, 0x05, 0x06, 0x04, 0x28, 0x28, 0x28, 0x28, 0x4C];

#[derive(Default)]
pub struct Decoder {
    queue: VecDeque<VideoFrame>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }
}

fn be16(data: &[u8], at: usize) -> Result<u16> {
    let bytes = data
        .get(at..at + 2)
        .ok_or_else(|| Error::Invalid("prores truncated 16-bit field".into()))?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| Error::Invalid("prores truncated 32-bit field".into()))?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[derive(Clone, Copy)]
struct FrameHeader {
    header_size: usize,
    width: usize,
    height: usize,
    frame_type: u8,
    four44: bool,
    twelve_bit: bool,
    color: ColorInfo,
    qmat_luma: [i16; 64],
    qmat_chroma: [i16; 64],
}

impl FrameHeader {
    fn interlaced(&self) -> bool {
        self.frame_type != 0
    }

    fn top_field_first(&self) -> bool {
        self.frame_type == 1
    }

    fn mb_width(&self) -> usize {
        (self.width + 15) >> 4
    }

    fn mb_height(&self) -> usize {
        if self.interlaced() {
            (self.height + 31) >> 5
        } else {
            (self.height + 15) >> 4
        }
    }

    fn scan(&self) -> &'static [u8; 64] {
        if self.interlaced() {
            &INTERLACED_SCAN
        } else {
            &PROGRESSIVE_SCAN
        }
    }
}

struct Slice<'a> {
    /// Starts at this slice; extends to the end of the picture so entropy
    /// reads just past the declared plane size see the following bytes, as the
    /// reference reader does.
    data: &'a [u8],
    size: usize,
    mb_x: usize,
    mb_y: usize,
    mb_count: usize,
}

struct Plane16 {
    width: usize,
    data: Vec<u16>,
}

impl Plane16 {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            data: vec![0; width * height],
        }
    }
}

struct Field {
    y: Plane16,
    u: Plane16,
    v: Plane16,
}

fn parse_frame_header(data: &[u8]) -> Result<FrameHeader> {
    if data.len() < 28 || &data[4..8] != b"icpf" {
        return Err(Error::Invalid("prores invalid frame header".into()));
    }
    let header = &data[8..];
    let header_size = be16(header, 0)? as usize;
    if header_size < 20 || header_size > header.len() {
        return Err(Error::Invalid("prores wrong frame header size".into()));
    }
    if be16(header, 2)? > 1 {
        return Err(Error::Unsupported("prores frame version".into()));
    }
    let width = be16(header, 8)? as usize;
    let height = be16(header, 10)? as usize;
    if width == 0
        || height == 0
        || width > MAX_DIMENSION as usize
        || height > MAX_DIMENSION as usize
    {
        return Err(Error::Invalid("prores dimensions".into()));
    }
    if width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(6))
        .is_none_or(|bytes| bytes > MAX_FRAME_BYTES)
    {
        return Err(Error::Unsupported("prores frame too large".into()));
    }

    let flags = header[12];
    let frame_type = (flags >> 2) & 3;
    let four44 = (flags & 0xC0) == 0xC0;
    let alpha_info = header[17] & 0x0f;
    if alpha_info > 2 {
        return Err(Error::Invalid("prores alpha mode".into()));
    }
    let header_flags = header[19];

    let mut qmat_luma = [4i16; 64];
    let mut qmat_chroma = [4i16; 64];
    let mut at = 20;
    if header_flags & 2 != 0 {
        if at + 64 > header_size {
            return Err(Error::Invalid("prores truncated luma matrix".into()));
        }
        for (index, value) in qmat_luma.iter_mut().enumerate() {
            *value = i16::from(header[at + index]);
        }
        at += 64;
    }
    if header_flags & 1 != 0 {
        if at + 64 > header_size {
            return Err(Error::Invalid("prores truncated chroma matrix".into()));
        }
        for (index, value) in qmat_chroma.iter_mut().enumerate() {
            *value = i16::from(header[at + index]);
        }
    } else {
        qmat_chroma = qmat_luma;
    }

    Ok(FrameHeader {
        header_size,
        width,
        height,
        frame_type,
        four44,
        twelve_bit: four44,
        color: ColorInfo {
            matrix: header[16],
            primaries: header[14],
            transfer: header[15],
            full_range: false,
        },
        qmat_luma,
        qmat_chroma,
    })
}

fn parse_picture<'a>(
    data: &'a [u8],
    width: usize,
    height: usize,
    frame_type: u8,
) -> Result<(usize, Vec<Slice<'a>>)> {
    if data.len() < 8 {
        return Err(Error::Invalid("prores truncated picture header".into()));
    }
    let header_size = (data[0] >> 3) as usize;
    if header_size < 8 || header_size > data.len() {
        return Err(Error::Invalid("prores wrong picture header size".into()));
    }
    let picture_size = be32(data, 1)? as usize;
    if picture_size < header_size || picture_size > data.len() {
        return Err(Error::Invalid("prores wrong picture data size".into()));
    }
    let log2_slice_mb_width = (data[7] >> 4) as u32;
    let log2_slice_mb_height = (data[7] & 0x0f) as u32;
    if log2_slice_mb_width > 3 || log2_slice_mb_height != 0 {
        return Err(Error::Unsupported("prores slice resolution".into()));
    }
    let slice_mb_width = 1usize << log2_slice_mb_width;
    let mb_width = (width + 15) >> 4;
    let mb_height = if frame_type != 0 {
        (height + 31) >> 5
    } else {
        (height + 15) >> 4
    };
    let slices_per_row =
        (mb_width >> log2_slice_mb_width) + (mb_width & (slice_mb_width - 1)).count_ones() as usize;
    let slice_count = mb_height
        .checked_mul(slices_per_row)
        .ok_or_else(|| Error::Invalid("prores slice count".into()))?;
    if slice_count == 0 || slice_count > MAX_SLICES || header_size + slice_count * 2 > picture_size
    {
        return Err(Error::Invalid("prores wrong slice count".into()));
    }

    let index = &data[header_size..header_size + slice_count * 2];
    let mut data_offset = header_size + slice_count * 2;
    let mut slices = Vec::with_capacity(slice_count);
    let mut slice_mb_count = slice_mb_width;
    let mut mb_x = 0usize;
    let mut mb_y = 0usize;
    for slice_index in 0..slice_count {
        let size = be16(index, slice_index * 2)? as usize;
        let end = data_offset
            .checked_add(size)
            .ok_or_else(|| Error::Invalid("prores slice size".into()))?;
        if end > picture_size || size < 6 {
            return Err(Error::Invalid("prores wrong slice data size".into()));
        }
        while mb_width - mb_x < slice_mb_count {
            slice_mb_count >>= 1;
        }
        slices.push(Slice {
            data: &data[data_offset..],
            size,
            mb_x,
            mb_y,
            mb_count: slice_mb_count,
        });
        data_offset = end;
        mb_x += slice_mb_count;
        if mb_x == mb_width {
            slice_mb_count = slice_mb_width;
            mb_x = 0;
            mb_y += 1;
        }
    }
    if mb_x != 0 || mb_y != mb_height {
        return Err(Error::Invalid("prores macroblock count".into()));
    }
    Ok((picture_size, slices))
}

fn decode_dc(bits: &mut Bits<'_>, blocks: &mut [i16], blocks_per_slice: usize) -> Result<()> {
    let mut code = bits.codeword(FIRST_DC_CB)?;
    let mut previous = (((code >> 1) as i32) ^ (-((code & 1) as i32))) as i16;
    blocks[0] = previous;
    code = 5;
    let mut sign = 0i32;
    for block in 1..blocks_per_slice {
        code = bits.codeword(DC_CODEBOOK[(code as usize).min(6)])?;
        if code != 0 {
            sign ^= -((code & 1) as i32);
        } else {
            sign = 0;
        }
        let delta = (((code + 1) >> 1) as i32 ^ sign) - sign;
        previous = previous.wrapping_add(delta as i16);
        blocks[block * 64] = previous;
    }
    Ok(())
}

fn decode_ac(
    bits: &mut Bits<'_>,
    blocks: &mut [i16],
    blocks_per_slice: usize,
    scan: &[u8; 64],
) -> Result<()> {
    let log2_blocks = blocks_per_slice.trailing_zeros() as usize;
    let block_mask = blocks_per_slice - 1;
    let max_coeffs = 64usize << log2_blocks;
    let mut run = 4u32;
    let mut level = 2u32;
    let mut position = block_mask;
    loop {
        let left = bits.remaining();
        if left == 0 || (left < 32 && bits.peek(left) == 0) {
            break;
        }
        run = bits.codeword(RUN_TO_CB[(run as usize).min(15)])?;
        position = position.wrapping_add(run as usize + 1);
        if position >= max_coeffs {
            return Err(Error::Invalid("prores AC position".into()));
        }
        level = bits.codeword(LEVEL_TO_CB[(level as usize).min(9)])?;
        level = level.wrapping_add(1);
        let coefficient = position >> log2_blocks;
        let sign = bits.read(1);
        let value = if sign == 1 {
            -(level as i32)
        } else {
            level as i32
        };
        blocks[((position & block_mask) << 6) + usize::from(scan[coefficient])] = value as i16;
    }
    Ok(())
}

fn decode_blocks(
    data: &[u8],
    size: usize,
    blocks_per_slice: usize,
    scan: &[u8; 64],
    empty_is_zero: bool,
) -> Result<Vec<i16>> {
    if blocks_per_slice == 0 || blocks_per_slice > MAX_SLICES {
        return Err(Error::Invalid("prores block count".into()));
    }
    let mut blocks = vec![0i16; blocks_per_slice * 64];
    if size == 0 {
        if empty_is_zero {
            return Ok(blocks);
        }
        return Err(Error::Invalid("prores empty luma slice".into()));
    }
    let mut bits = Bits::new(data, size);
    decode_dc(&mut bits, &mut blocks, blocks_per_slice)?;
    decode_ac(&mut bits, &mut blocks, blocks_per_slice, scan)?;
    Ok(blocks)
}

fn block_mut(blocks: &mut [i16], index: usize) -> &mut [i16; 64] {
    (&mut blocks[index * 64..index * 64 + 64])
        .try_into()
        .expect("64-coefficient block")
}

fn qmat_for(qmat: &[i16; 64], qscale: i32) -> [i16; 64] {
    let mut scaled = [0i16; 64];
    for index in 0..64 {
        scaled[index] = i32::from(qmat[index]).wrapping_mul(qscale) as i16;
    }
    scaled
}

fn decode_slice(
    slice: &Slice<'_>,
    band_y: usize,
    four44: bool,
    twelve_bit: bool,
    qmat_luma: &[i16; 64],
    qmat_chroma: &[i16; 64],
    scan: &[u8; 64],
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    y_width: usize,
    c_width: usize,
) -> Result<()> {
    let window = slice.data;
    let size = slice.size;
    if size < 6 {
        return Err(Error::Invalid("prores short slice".into()));
    }
    let data = &window[..size];
    let header_size = (data[0] >> 3) as usize;
    if header_size < 6 || header_size > data.len() {
        return Err(Error::Invalid("prores slice header size".into()));
    }
    let mut qscale = i32::from(data[1]).clamp(1, 224);
    if qscale > 128 {
        qscale = (qscale - 96) << 2;
    }
    let y_size = be16(data, 2)? as usize;
    let u_size = be16(data, 4)? as usize;
    let mut v_size = data
        .len()
        .checked_sub(header_size)
        .and_then(|rest| rest.checked_sub(y_size))
        .and_then(|rest| rest.checked_sub(u_size))
        .ok_or_else(|| Error::Invalid("prores plane sizes".into()))?;
    if header_size > 7 {
        v_size = be16(data, 6)? as usize;
    }
    if header_size + y_size + u_size + v_size > data.len() {
        return Err(Error::Invalid("prores plane sizes".into()));
    }
    let y_start = header_size;
    let u_start = y_start + y_size;
    let v_start = u_start + u_size;

    let scaled_luma = qmat_for(qmat_luma, qscale);
    let scaled_chroma = qmat_for(qmat_chroma, qscale);

    let mut luma_blocks =
        decode_blocks(&window[y_start..], y_size, slice.mb_count * 4, scan, false).map_err(
            |error| {
                Error::Invalid(format!(
                    "slice {}x{} luma: {error:?}",
                    slice.mb_x, slice.mb_y
                ))
            },
        )?;
    let chroma_blocks_per_mb = if four44 { 4 } else { 2 };
    let mut chroma_blocks = decode_blocks(
        &window[u_start..],
        u_size,
        slice.mb_count * chroma_blocks_per_mb,
        scan,
        true,
    )
    .map_err(|error| Error::Invalid(format!("slice {}x{} U: {error:?}", slice.mb_x, slice.mb_y)))?;
    let mut chroma_v_blocks = decode_blocks(
        &window[v_start..],
        v_size,
        slice.mb_count * chroma_blocks_per_mb,
        scan,
        true,
    )
    .map_err(|error| Error::Invalid(format!("slice {}x{} V: {error:?}", slice.mb_x, slice.mb_y)))?;

    let local_y = slice
        .mb_y
        .checked_sub(band_y)
        .ok_or_else(|| Error::Invalid("prores slice band".into()))?;
    let luma_x = slice.mb_x * 16;
    let luma_y = local_y * 16;
    for block in 0..slice.mb_count {
        let x = luma_x + block * 16;
        idct::put(
            y,
            y_width,
            x,
            luma_y,
            block_mut(&mut luma_blocks, block * 4),
            &scaled_luma,
            twelve_bit,
        );
        idct::put(
            y,
            y_width,
            x + 8,
            luma_y,
            block_mut(&mut luma_blocks, block * 4 + 1),
            &scaled_luma,
            twelve_bit,
        );
        idct::put(
            y,
            y_width,
            x,
            luma_y + 8,
            block_mut(&mut luma_blocks, block * 4 + 2),
            &scaled_luma,
            twelve_bit,
        );
        idct::put(
            y,
            y_width,
            x + 8,
            luma_y + 8,
            block_mut(&mut luma_blocks, block * 4 + 3),
            &scaled_luma,
            twelve_bit,
        );
    }

    let chroma_x = slice.mb_x * if four44 { 16 } else { 8 };
    let chroma_y = local_y * 16;
    for block in 0..slice.mb_count {
        for half in 0..(chroma_blocks_per_mb / 2) {
            let block_x = chroma_x + block * if four44 { 16 } else { 8 };
            let x = block_x + half * 8;
            let index = (block * chroma_blocks_per_mb / 2 + half) * 2;
            idct::put(
                u,
                c_width,
                x,
                chroma_y,
                block_mut(&mut chroma_blocks, index),
                &scaled_chroma,
                twelve_bit,
            );
            idct::put(
                u,
                c_width,
                x,
                chroma_y + 8,
                block_mut(&mut chroma_blocks, index + 1),
                &scaled_chroma,
                twelve_bit,
            );
            idct::put(
                v,
                c_width,
                x,
                chroma_y,
                block_mut(&mut chroma_v_blocks, index),
                &scaled_chroma,
                twelve_bit,
            );
            idct::put(
                v,
                c_width,
                x,
                chroma_y + 8,
                block_mut(&mut chroma_v_blocks, index + 1),
                &scaled_chroma,
                twelve_bit,
            );
        }
    }
    Ok(())
}

fn decode_band(
    slices: &[Slice<'_>],
    band_y: usize,
    four44: bool,
    twelve_bit: bool,
    qmat_luma: &[i16; 64],
    qmat_chroma: &[i16; 64],
    scan: &[u8; 64],
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    y_width: usize,
    c_width: usize,
) -> Result<()> {
    for slice in slices {
        decode_slice(
            slice,
            band_y,
            four44,
            twelve_bit,
            qmat_luma,
            qmat_chroma,
            scan,
            y,
            u,
            v,
            y_width,
            c_width,
        )?;
    }
    Ok(())
}

fn decode_field(header: &FrameHeader, picture: &[u8]) -> Result<(usize, Field)> {
    let (size, slices) = parse_picture(picture, header.width, header.height, header.frame_type)?;
    let mb_width = header.mb_width();
    let mb_height = header.mb_height();
    let luma_width = mb_width * 16;
    let chroma_width = if header.four44 {
        luma_width
    } else {
        luma_width / 2
    };
    let height = mb_height * 16;
    let mut y = Plane16::new(luma_width, height);
    let mut u = Plane16::new(chroma_width, height);
    let mut v = Plane16::new(chroma_width, height);
    let slices_per_row = slices.len() / mb_height;
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(8)
        .min(mb_height)
        .max(1);
    let rows_per_band = mb_height.div_ceil(threads);
    let band_count = mb_height.div_ceil(rows_per_band);
    let band_pixels = rows_per_band * 16;
    let scan = header.scan();
    let qmat_luma = header.qmat_luma;
    let qmat_chroma = header.qmat_chroma;
    let four44 = header.four44;
    let twelve_bit = header.twelve_bit;
    let y_width = y.width;
    let c_width = u.width;

    let mut y_bands = y.data.chunks_mut(band_pixels * y.width);
    let mut u_bands = u.data.chunks_mut(band_pixels * u.width);
    let mut v_bands = v.data.chunks_mut(band_pixels * v.width);
    std::thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::with_capacity(band_count);
        let mut first_row = 0usize;
        for _ in 0..band_count {
            let rows = (mb_height - first_row).min(rows_per_band);
            let y_band = y_bands
                .next()
                .ok_or_else(|| Error::Invalid("prores luma band".into()))?;
            let u_band = u_bands
                .next()
                .ok_or_else(|| Error::Invalid("prores chroma band".into()))?;
            let v_band = v_bands
                .next()
                .ok_or_else(|| Error::Invalid("prores chroma band".into()))?;
            let first_slice = first_row * slices_per_row;
            let last_slice = (first_row + rows) * slices_per_row;
            let band_slices = slices
                .get(first_slice..last_slice)
                .ok_or_else(|| Error::Invalid("prores band slices".into()))?;
            let band_y = first_row;
            handles.push(scope.spawn(move || {
                decode_band(
                    band_slices,
                    band_y,
                    four44,
                    twelve_bit,
                    &qmat_luma,
                    &qmat_chroma,
                    scan,
                    y_band,
                    u_band,
                    v_band,
                    y_width,
                    c_width,
                )
            }));
            first_row += rows;
        }
        for handle in handles {
            handle
                .join()
                .map_err(|_| Error::Invalid("prores slice thread panicked".into()))??;
        }
        Ok(())
    })?;
    Ok((size, Field { y, u, v }))
}

fn push_sample(out: &mut Vec<u8>, value: u16, twelve_bit: bool) {
    let value = if twelve_bit {
        // 12-bit ProRes is limited range. The reference converts it to
        // 10-bit limited range by scaling the 256..3760 code range onto
        // 64..940, with rounding, before clipping.
        let scaled = ((i32::from(value) - 256 + 2) >> 2) + 64;
        scaled.clamp(0, 1023) as u16
    } else {
        value
    };
    out.extend_from_slice(&value.to_le_bytes());
}

fn frame_plane(
    fields: &[Field],
    plane: usize,
    width: usize,
    height: usize,
    parity0: usize,
    interlaced: bool,
    twelve_bit: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height * 2);
    for row in 0..height {
        let (field, line) = if interlaced {
            let field = if row % 2 == parity0 { 0 } else { 1 };
            (field, row / 2)
        } else {
            (0, row)
        };
        let source = fields.get(field).map(|field| match plane {
            0 => &field.y,
            1 => &field.u,
            _ => &field.v,
        });
        for column in 0..width {
            let value = source
                .and_then(|plane| plane.data.get(line * plane.width + column))
                .copied()
                .unwrap_or(0);
            push_sample(&mut out, value, twelve_bit);
        }
    }
    out
}

fn assemble(header: &FrameHeader, fields: &[Field], pts: i64) -> VideoFrame {
    let interlaced = header.interlaced();
    let parity0 = if header.top_field_first() { 0 } else { 1 };
    let chroma_width = if header.four44 {
        header.width
    } else {
        header.width.div_ceil(2)
    };
    let y = frame_plane(
        fields,
        0,
        header.width,
        header.height,
        parity0,
        interlaced,
        header.twelve_bit,
    );
    let u = frame_plane(
        fields,
        1,
        chroma_width,
        header.height,
        parity0,
        interlaced,
        header.twelve_bit,
    );
    let v = frame_plane(
        fields,
        2,
        chroma_width,
        header.height,
        parity0,
        interlaced,
        header.twelve_bit,
    );
    let format = if header.four44 {
        PixelFormat::Yuv444p10
    } else {
        PixelFormat::Yuv422p10
    };
    VideoFrame::new(rpv_core::VideoFrameParts {
        pts,
        width: header.width as u32,
        height: header.height as u32,
        format,
        color: header.color,
        planes: vec![
            Plane {
                stride: header.width * 2,
                data: y,
            },
            Plane {
                stride: chroma_width * 2,
                data: u,
            },
            Plane {
                stride: chroma_width * 2,
                data: v,
            },
        ],
    })
    .with_metadata({
        let mut m = rpv_core::VideoMetadata::decoded(header.color, 10);
        m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
        m.decoded.presence.range = false;
        m
    })
}

fn decode_packet(packet: &Packet) -> Result<VideoFrame> {
    let header = parse_frame_header(&packet.data)?;
    let fields_in_frame = if header.interlaced() { 2 } else { 1 };
    let mut fields = Vec::with_capacity(fields_in_frame);
    let mut offset = 8 + header.header_size;
    for _ in 0..fields_in_frame {
        if offset + 8 > packet.data.len() {
            return Err(Error::Invalid("prores missing field".into()));
        }
        let (size, field) = decode_field(&header, &packet.data[offset..])?;
        offset = offset
            .checked_add(size)
            .ok_or_else(|| Error::Invalid("prores field size".into()))?;
        fields.push(field);
    }
    Ok(assemble(&header, &fields, packet.pts.unwrap_or(0)))
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if self.queue.len() >= 4 {
            return Err(Error::Invalid("unconsumed video output limit".into()));
        }
        if pkt.data.is_empty() {
            return Err(Error::Invalid("prores empty packet".into()));
        }
        let frame = decode_packet(pkt)?;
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
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/prores-422.mov");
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
