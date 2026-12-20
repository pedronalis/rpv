#![allow(
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::unnecessary_cast
)]
//! VC-1 Advanced-profile progressive P pictures.
//!
//! Implements the inter macroblock layer (motion vectors, coded-block pattern,
//! inter residual blocks) and the motion compensation needed by a P picture.
//! Intra macroblocks inside a P picture are not implemented yet and are
//! reported as `Unsupported`.

use crate::acdata;
use crate::advanced::{AdvancedFrameHeader, MbGeometry, MvMode};
use crate::bits::BitReader;
use crate::dsp;
use crate::interdata;
use crate::intra::{self, Planes};
use crate::tables;
use crate::vlc;
use crate::{EntryPoint, invalid};
use rpv_core::Result;

pub(crate) const OFFSET_TABLE: [[i32; 9]; 2] = [
    [0, 1, 2, 4, 8, 16, 32, 64, 128],
    [0, 1, 3, 7, 15, 31, 63, 127, 255],
];
pub(crate) const SIZE_TABLE: [i32; 6] = [0, 2, 3, 4, 5, 8];
pub(crate) const PAD: usize = 32;

pub(crate) struct MvGrid {
    pub(crate) mbw: usize,
    pub(crate) mbh: usize,
    pub(crate) mv: Vec<[i16; 2]>,
    /// Backward-list motion vectors (B pictures only).
    pub(crate) mv_back: Vec<[i16; 2]>,
    pub(crate) intra: Vec<u8>,
    pub(crate) chroma_intra: Vec<u8>,
    /// Per-block field/frame motion-vector flag of an interlaced frame.
    pub(crate) blk_mv_type: Vec<u8>,
    pub(crate) slice_first_line: bool,
}

impl MvGrid {
    pub(crate) fn new(mbw: usize, mbh: usize) -> Self {
        Self {
            mbw,
            mbh,
            mv: vec![[0, 0]; (mbw * 2 + 1) * mbh * 2],
            mv_back: vec![[0, 0]; (mbw * 2 + 1) * mbh * 2],
            intra: vec![0; (mbw * 2 + 1) * mbh * 2],
            chroma_intra: vec![0; mbw * mbh],
            blk_mv_type: vec![0; (mbw * 2 + 1) * mbh * 2],
            slice_first_line: false,
        }
    }

    pub(crate) fn stride(&self) -> usize {
        self.mbw * 2 + 1
    }

    pub(crate) fn index(&self, n: usize, mbx: usize, mby: usize) -> usize {
        (mby * 2 + (n >> 1)) * self.stride() + mbx * 2 + (n & 1)
    }
}

pub(crate) struct Padded {
    pub(crate) y: Vec<u8>,
    pub(crate) u: Vec<u8>,
    pub(crate) v: Vec<u8>,
    pub(crate) y_stride: usize,
    pub(crate) uv_stride: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) uv_width: usize,
    pub(crate) uv_height: usize,
    /// Parity-preserving edge padding for field motion compensation of
    /// frame-interlaced pictures. Empty for progressive pictures.
    pub(crate) y_field: Vec<u8>,
    pub(crate) u_field: Vec<u8>,
    pub(crate) v_field: Vec<u8>,
}

pub(crate) fn pad_plane_with(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    pad: usize,
) -> Vec<u8> {
    let out_stride = width + pad * 2;
    let mut out = vec![0u8; (height + pad * 2) * out_stride];
    if width == 0 || height == 0 {
        return out;
    }
    for y in 0..height {
        let row_start = (y + pad) * out_stride;
        let dst = &mut out[row_start..row_start + out_stride];
        let src_row = &src[y * stride..y * stride + width];
        dst[..pad].fill(src_row[0]);
        dst[pad..pad + width].copy_from_slice(src_row);
        dst[pad + width..].fill(src_row[width - 1]);
    }
    let first_row = pad * out_stride;
    for y in 0..pad {
        out.copy_within(first_row..first_row + out_stride, y * out_stride);
    }
    let last_row = (height + pad - 1) * out_stride;
    for y in height + pad..height + pad * 2 {
        out.copy_within(last_row..last_row + out_stride, y * out_stride);
    }
    out
}

pub(crate) fn pad_plane(src: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    pad_plane_with(src, width, height, stride, PAD)
}

pub(crate) fn mid_pred(a: i32, b: i32, c: i32) -> i32 {
    let lo = a.min(b);
    let hi = a.max(b);
    c.clamp(lo, hi)
}

pub(crate) fn median4(a: i32, b: i32, c: i32, d: i32) -> i32 {
    if a < b {
        if c < d {
            (b.min(d) + a.max(c)) / 2
        } else {
            (b.min(c) + a.max(d)) / 2
        }
    } else if c < d {
        (a.min(d) + b.max(c)) / 2
    } else {
        (a.min(c) + b.max(d)) / 2
    }
}

pub(crate) fn popcount4(value: usize) -> usize {
    (value & 1) + ((value >> 1) & 1) + ((value >> 2) & 1) + ((value >> 3) & 1)
}

/// Decode one AC coefficient.
///
/// `esc3_level_length` / `esc3_run_length` are shared by every block of a
/// picture, intra or inter (SMPTE 421M 7.1.1.6); they are only defined by the
/// first full escape of the picture.
pub(crate) fn decode_ac_coeff(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    codingset: usize,
    esc3_level_length: &mut u32,
    esc3_run_length: &mut u32,
) -> Result<(bool, usize, i16)> {
    let size = acdata::AC_SIZES[codingset];
    let mut index = vlc::decode(br, &acdata::AC_TABLES[codingset])?;
    if index >= size {
        return Err(invalid("invalid AC VLC symbol"));
    }
    let mut run;
    let mut level;
    let last;
    if index != size - 1 {
        let (r, l) = acdata::INDEX_DECODE[codingset][index];
        run = r as usize;
        level = l as i32;
        last = index >= acdata::LAST_DECODE[codingset];
        if br.read_bool()? {
            level = -level;
        }
    } else {
        let escape = if br.read_bool()? {
            0
        } else if br.read_bool()? {
            1
        } else {
            2
        };
        if escape != 2 {
            index = vlc::decode(br, &acdata::AC_TABLES[codingset])?;
            if index >= size - 1 {
                return Err(invalid("invalid AC escape symbol"));
            }
            let (r, l) = acdata::INDEX_DECODE[codingset][index];
            run = r as usize;
            level = l as i32;
            last = index >= acdata::LAST_DECODE[codingset];
            if escape == 0 {
                if last {
                    level += acdata::LAST_DELTA_LEVEL[codingset][run] as i32;
                } else {
                    level += acdata::DELTA_LEVEL[codingset][run] as i32;
                }
            } else if last {
                run += acdata::LAST_DELTA_RUN[codingset][level as usize] as usize + 1;
            } else {
                run += acdata::DELTA_RUN[codingset][level as usize] as usize + 1;
            }
            if br.read_bool()? {
                level = -level;
            }
        } else {
            last = br.read_bool()?;
            if *esc3_level_length == 0 {
                if header.pq < 8 || header.dquantfrm {
                    *esc3_level_length = br.read(3)?;
                    if *esc3_level_length == 0 {
                        *esc3_level_length = br.read(2)? + 8;
                    }
                } else {
                    // Table 60: the code counts zero bits up to the stop bit.
                    let mut n = 0;
                    while n < 6 && !br.read_bool()? {
                        n += 1;
                    }
                    *esc3_level_length = n + 2;
                }
                *esc3_run_length = 3 + br.read(2)?;
            }
            run = br.read(*esc3_run_length)? as usize;
            let sign = br.read_bool()?;
            level = br.read(*esc3_level_length)? as i32;
            if sign {
                level = -level;
            }
        }
    }
    Ok((last, run, level as i16))
}

/// Predict and store one motion vector (`n` is the 8x8 block index).
#[allow(clippy::too_many_arguments)]
fn pred_mv(
    br: &mut BitReader,
    state: &mut MvGrid,
    mbx: usize,
    mby: usize,
    n: usize,
    dmv_x: i32,
    dmv_y: i32,
    mv1: bool,
    k_x: u8,
    k_y: u8,
) -> Result<()> {
    let index = state.index(n, mbx, mby);
    let stride = state.stride();
    let width = state.mbw;
    let height = state.mbh;

    let a_valid = (mby > 0 || n == 2 || n == 3) && !(state.slice_first_line && n < 2);
    let mut b_valid = a_valid;
    let c_valid = mbx > 0 || n == 1 || n == 3;
    let off: isize;
    if mv1 {
        off = if mbx + 1 == width { -1 } else { 2 };
        b_valid = b_valid && width > 1;
    } else {
        off = match n {
            0 => {
                if mbx > 0 {
                    -1
                } else {
                    1
                }
            }
            1 => {
                if mbx + 1 == width {
                    -1
                } else {
                    1
                }
            }
            2 => 1,
            _ => -1,
        };
    }

    let a_value = if a_valid {
        state.mv[index - stride]
    } else {
        [0, 0]
    };
    let b_index = if b_valid {
        Some((index as isize - stride as isize + off) as usize)
    } else {
        None
    };
    let b_value = b_index.map(|i| state.mv[i]).unwrap_or([0, 0]);
    let c_value = if c_valid { state.mv[index - 1] } else { [0, 0] };
    let a_intra = a_valid && state.intra[index - stride] != 0;
    let c_intra = c_valid && state.intra[index - 1] != 0;

    let valid = u8::from(a_valid) + u8::from(b_valid) + u8::from(c_valid);
    let (mut px, mut py) = if valid > 1 {
        (
            mid_pred(a_value[0] as i32, b_value[0] as i32, c_value[0] as i32),
            mid_pred(a_value[1] as i32, b_value[1] as i32, c_value[1] as i32),
        )
    } else if a_valid {
        (a_value[0] as i32, a_value[1] as i32)
    } else if c_valid {
        (c_value[0] as i32, c_value[1] as i32)
    } else if b_valid {
        (b_value[0] as i32, b_value[1] as i32)
    } else {
        (0, 0)
    };

    // Pull the predictor back into the picture, 8.3.5.3.4.
    let mv_limit = if mv1 { -60 } else { -28 };
    let qx = (mbx as i32) * 64 + if n == 1 || n == 3 { 32 } else { 0 };
    let qy = (mby as i32) * 64 + if n == 2 || n == 3 { 32 } else { 0 };
    let max_x = ((width as i32) << 6) - 4;
    let max_y = ((height as i32) << 6) - 4;
    if qx + px < mv_limit {
        px = mv_limit - qx;
    }
    if qy + py < mv_limit {
        py = mv_limit - qy;
    }
    if qx + px > max_x {
        px = max_x - qx;
    }
    if qy + py > max_y {
        py = max_y - qy;
    }

    // Hybrid prediction, 8.3.5.3.5.
    if a_valid && c_valid {
        let sum = if a_intra {
            px.abs() + py.abs()
        } else {
            (px - a_value[0] as i32).abs() + (py - a_value[1] as i32).abs()
        };
        let mut read = sum > 32;
        if !read {
            let sum = if c_intra {
                px.abs() + py.abs()
            } else {
                (px - c_value[0] as i32).abs() + (py - c_value[1] as i32).abs()
            };
            read = sum > 32;
        }
        if read {
            if br.read_bool()? {
                px = a_value[0] as i32;
                py = a_value[1] as i32;
            } else {
                px = c_value[0] as i32;
                py = c_value[1] as i32;
            }
        }
    }

    let range_x = 1i32 << (k_x - 1);
    let range_y = 1i32 << (k_y - 1);
    let mx = ((px + dmv_x + range_x) & ((range_x << 1) - 1)) - range_x;
    let my = ((py + dmv_y + range_y) & ((range_y << 1) - 1)) - range_y;
    state.mv[index] = [mx as i16, my as i16];
    if mv1 {
        for offset in [1usize, stride, stride + 1] {
            state.mv[index + offset] = [mx as i16, my as i16];
        }
    }
    Ok(())
}

/// MVDATA (8.3.5.2); half-pel pictures send one bit less for the largest
/// offsets and for escaped differentials.
pub(crate) fn decode_mvdata_q(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    quarter_sample: bool,
) -> Result<(i32, i32, bool, bool)> {
    let less = |index1: i32| i32::from(!quarter_sample && index1 == 5);
    let table = &interdata::vc1_mv_diff[(header.mv_table_index & 3) as usize];
    let symbol = vlc::decode(br, table)?;
    let mut index = symbol as i32 + 1;
    let mut has_coeffs = false;
    if index > 36 {
        has_coeffs = true;
        index -= 37;
    }
    let mut intra = false;
    let (dmv_x, dmv_y) = if index == 0 {
        (0, 0)
    } else if index == 35 {
        let x = br.read((header.k_x - 1 + u8::from(quarter_sample)) as u32)? as i32;
        let y = br.read((header.k_y - 1 + u8::from(quarter_sample)) as u32)? as i32;
        (x, y)
    } else if index == 36 {
        intra = true;
        (0, 0)
    } else {
        let index1 = index % 6;
        let mut x = OFFSET_TABLE[1][index1 as usize];
        let bits = SIZE_TABLE[index1 as usize] - less(index1);
        if bits > 0 {
            let value = br.read(bits as u32)? as i32;
            let sign = 0 - (value & 1);
            x = (sign ^ ((value >> 1) + x)) - sign;
        }
        let index1 = index / 6;
        let mut y = OFFSET_TABLE[1][index1 as usize];
        let bits = SIZE_TABLE[index1 as usize] - less(index1);
        if bits > 0 {
            let value = br.read(bits as u32)? as i32;
            let sign = 0 - (value & 1);
            y = (sign ^ ((value >> 1) + y)) - sign;
        }
        (x, y)
    };
    Ok((dmv_x, dmv_y, has_coeffs, intra))
}

pub(crate) fn decode_cbp_p(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<u32> {
    let table = &interdata::vc1_cbpcy_p[(header.cbptab & 3) as usize];
    vlc::decode(br, table).map(|v| v as u32)
}

fn add_block(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    for row in 0..8 {
        for col in 0..8 {
            let value = dst[(y + row) * stride + x + col] as i32 + block[row * 8 + col] as i32;
            dst[(y + row) * stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

fn decode012(br: &mut BitReader) -> Result<u8> {
    if !br.read_bool()? {
        Ok(0)
    } else {
        Ok(br.read(1)? as u8 + 1)
    }
}

/// Decode the AC coefficients of one inter block and add its residual to the
/// motion-compensated destination. Returns the block pattern used by the
/// overlap and loop filters (one bit per 4x4 quadrant).
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_inter_block(
    br: &mut BitReader,
    simple_scans: bool,
    interlaced: bool,
    header: &AdvancedFrameHeader,
    esc3_level_length: &mut u32,
    esc3_run_length: &mut u32,
    mquant: i32,
    codingset: usize,
    ttmb: i32,
    first_block: bool,
    dst: &mut [u8],
    stride: usize,
    tt_index: usize,
) -> Result<(u32, u8)> {
    use interdata::{
        TT_4X4, TT_4X8, TT_4X8_LEFT, TT_4X8_RIGHT, TT_8X4, TT_8X4_BOTTOM, TT_8X4_TOP, TT_8X8,
    };
    let zz_8x4 = if simple_scans {
        &interdata::zz_8x4_simple
    } else if interlaced {
        &crate::interlacedata::zz_interlaced_8x4
    } else {
        &interdata::zz_8x4
    };
    let zz_4x8 = if simple_scans {
        &interdata::zz_4x8_simple
    } else if interlaced {
        &crate::interlacedata::zz_interlaced_4x8
    } else {
        &interdata::zz_4x8
    };
    let zz_4x4 = if interlaced {
        &crate::interlacedata::zz_interlaced_4x4
    } else {
        &interdata::zz_4x4
    };
    let zz_8x8 = if interlaced {
        // Interlaced inter blocks use the transposed interlaced scan (7.1.4.3).
        &crate::interlacedata::zzi_interlaced_8x8
    } else {
        &acdata::ZIGZAG[0]
    };
    let mut block = [0i16; 64];
    let quant = mquant.unsigned_abs() as i32;
    let scale = quant * 2
        + if mquant >= 0 {
            i32::from(header.halfpq)
        } else {
            0
        };
    let mut ttblk = if ttmb == -1 {
        interdata::ttblk_to_tt[tt_index][vlc::decode(br, &interdata::vc1_ttblk[tt_index])?]
    } else {
        (ttmb & 7) as u8
    };
    let mut subblkpat = 0u8;
    if ttblk == TT_4X4 {
        subblkpat = !(vlc::decode(br, &interdata::vc1_subblkpat[tt_index])? as u8 + 1) & 0xF;
    }
    if ttblk != TT_8X8
        && ttblk != TT_4X4
        && (header.ttmbf || (ttmb != -1 && (ttmb & 8) != 0 && !first_block))
    {
        subblkpat = decode012(br)?;
        if subblkpat != 0 {
            subblkpat ^= 3;
        }
        if ttblk == TT_8X4_TOP || ttblk == TT_8X4_BOTTOM {
            ttblk = TT_8X4;
        }
        if ttblk == TT_4X8_RIGHT || ttblk == TT_4X8_LEFT {
            ttblk = TT_4X8;
        }
    }
    if ttblk == TT_8X4_TOP || ttblk == TT_8X4_BOTTOM {
        subblkpat = 2 - u8::from(ttblk == TT_8X4_TOP);
        ttblk = TT_8X4;
    }
    if ttblk == TT_4X8_RIGHT || ttblk == TT_4X8_LEFT {
        subblkpat = 2 - u8::from(ttblk == TT_4X8_LEFT);
        ttblk = TT_4X8;
    }

    let pat: u32;
    match ttblk {
        TT_8X8 => {
            pat = 0xF;
            let mut last = false;
            let mut i = 0usize;
            while !last {
                let (l, skip, value) =
                    decode_ac_coeff(br, header, codingset, esc3_level_length, esc3_run_length)?;
                last = l;
                i += skip;
                if i > 63 {
                    break;
                }
                let mut coefficient = value as i32 * scale;
                if !header.pquantizer {
                    coefficient += if coefficient < 0 { -quant } else { quant };
                }
                block[zz_8x8[i] as usize] = coefficient as i16;
                i += 1;
            }
            if i == 1 {
                dsp::inv_trans_8x8_dc(dst, stride, &block);
            } else {
                dsp::inv_trans_8x8(&mut block);
                add_block(&block, dst, stride, 0, 0);
            }
        }
        TT_4X4 => {
            pat = u32::from(!subblkpat & 0xF);
            for j in 0..4usize {
                let last = subblkpat & (1 << (3 - j)) != 0;
                let off = (j & 1) * 4 + (j & 2) * 16;
                let mut i = 0usize;
                let mut ended = false;
                while !ended && !last {
                    let (l, skip, value) =
                        decode_ac_coeff(br, header, codingset, esc3_level_length, esc3_run_length)?;
                    ended = l;
                    i += skip;
                    if i > 15 {
                        break;
                    }
                    let mut coefficient = value as i32 * scale;
                    if !header.pquantizer {
                        coefficient += if coefficient < 0 { -quant } else { quant };
                    }
                    block[off + zz_4x4[i] as usize] = coefficient as i16;
                    i += 1;
                }
                if !last {
                    let base = (j & 2) * 2 * stride + (j & 1) * 4;
                    if i == 1 {
                        dsp::inv_trans_4x4_dc(&mut dst[base..], stride, &block[off..]);
                    } else {
                        dsp::inv_trans_4x4(&mut dst[base..], stride, &mut block[off..]);
                    }
                }
            }
        }
        TT_8X4 => {
            pat = u32::from(!((subblkpat & 2) * 6 + (subblkpat & 1) * 3) & 0xF);
            for j in 0..2usize {
                let last = subblkpat & (1 << (1 - j)) != 0;
                let off = j * 32;
                let mut i = 0usize;
                let mut ended = false;
                while !ended && !last {
                    let (l, skip, value) =
                        decode_ac_coeff(br, header, codingset, esc3_level_length, esc3_run_length)?;
                    ended = l;
                    i += skip;
                    if i > 31 {
                        break;
                    }
                    let mut coefficient = value as i32 * scale;
                    if !header.pquantizer {
                        coefficient += if coefficient < 0 { -quant } else { quant };
                    }
                    block[off + zz_8x4[i] as usize] = coefficient as i16;
                    i += 1;
                }
                if !last {
                    let base = j * 4 * stride;
                    if i == 1 {
                        dsp::inv_trans_8x4_dc(&mut dst[base..], stride, &block[off..]);
                    } else {
                        dsp::inv_trans_8x4(&mut dst[base..], stride, &mut block[off..]);
                    }
                }
            }
        }
        TT_4X8 => {
            pat = u32::from(!(subblkpat * 5) & 0xF);
            for j in 0..2usize {
                let last = subblkpat & (1 << (1 - j)) != 0;
                let off = j * 4;
                let mut i = 0usize;
                let mut ended = false;
                while !ended && !last {
                    let (l, skip, value) =
                        decode_ac_coeff(br, header, codingset, esc3_level_length, esc3_run_length)?;
                    ended = l;
                    i += skip;
                    if i > 31 {
                        break;
                    }
                    let mut coefficient = value as i32 * scale;
                    if !header.pquantizer {
                        coefficient += if coefficient < 0 { -quant } else { quant };
                    }
                    block[off + zz_4x8[i] as usize] = coefficient as i16;
                    i += 1;
                }
                if !last {
                    let base = j * 4;
                    if i == 1 {
                        dsp::inv_trans_4x8_dc(&mut dst[base..], stride, &block[off..]);
                    } else {
                        dsp::inv_trans_4x8(&mut dst[base..], stride, &mut block[off..]);
                    }
                }
            }
        }
        _ => unreachable!(),
    }
    Ok((pat, ttblk))
}

fn mc_luma(
    padded: &Padded,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    y: usize,
    mx: i32,
    my: i32,
    rnd: bool,
    one_mv: bool,
    mspel: bool,
) {
    // Clamp the source origin to the reference decoder's window so that the
    // interpolation taps stay inside the edge-replicated padding. A one-vector
    // macroblock clamps its origin and keeps the block offset (vc1_mc_1mv).
    let (ox, oy) = if one_mv { (x & !15, y & !15) } else { (x, y) };
    let sx = (ox as i32 + (mx >> 2)).clamp(-17, padded.width as i32) + (x - ox + PAD) as i32;
    let sy = (oy as i32 + (my >> 2)).clamp(-18, padded.height as i32 + 1) + (y - oy + PAD) as i32;
    let sx = sx as usize;
    let sy = sy as usize;
    if !mspel {
        // Half-pel bilinear pictures (MVMODE 1MV-HPEL-BILIN).
        let mut block = [0u8; 64];
        let dxy = ((my & 2) | ((mx & 2) >> 1)) as usize;
        crate::bframe::hpel(&mut block, &padded.y, padded.y_stride, sx, sy, dxy, rnd);
        for row in 0..8 {
            dst[(y + row) * dst_stride + x..][..8].copy_from_slice(&block[row * 8..][..8]);
        }
        return;
    }
    dsp::mspel_mc8(
        &mut dst[y * dst_stride + x..],
        dst_stride,
        &padded.y,
        padded.y_stride,
        sx,
        sy,
        (mx & 3) as u8,
        (my & 3) as u8,
        i32::from(rnd),
    );
}

#[allow(clippy::too_many_arguments)]
/// FASTUVMC rounds chroma vectors toward zero to the half-pel grid.
pub(crate) fn fast_uv(uvmx: i32, uvmy: i32, fastuvmc: bool) -> (i32, i32) {
    if !fastuvmc {
        return (uvmx, uvmy);
    }
    let round = |v: i32| v + if v < 0 { v & 1 } else { -(v & 1) };
    (round(uvmx), round(uvmy))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mc_chroma(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    y: usize,
    uvmx: i32,
    uvmy: i32,
    rnd: bool,
    uv_width: usize,
    uv_height: usize,
) {
    let sx = (x as i32 + (uvmx >> 2)).clamp(-8, uv_width as i32) + PAD as i32;
    let sy = (y as i32 + (uvmy >> 2)).clamp(-8, uv_height as i32) + PAD as i32;
    let sx = sx as usize;
    let sy = sy as usize;
    let hmode = (uvmx & 3) * 2;
    let vmode = (uvmy & 3) * 2;
    let a = (8 - hmode) * (8 - vmode);
    let b = hmode * (8 - vmode);
    let c = (8 - hmode) * vmode;
    let d = hmode * vmode;
    let bias = if rnd { 32 - 4 } else { 32 };
    for row in 0..8 {
        for col in 0..8 {
            let s = &src[(sy + row) * src_stride + sx + col..];
            let value = (a * s[0] as i32
                + b * s[1] as i32
                + c * s[src_stride] as i32
                + d * s[src_stride + 1] as i32
                + bias)
                >> 6;
            dst[(y + row) * dst_stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

/// Neighbour availability of block `i` for DC/AC prediction in a P picture.
pub(crate) fn block_avail(mv: &MvGrid, mbx: usize, mby: usize, i: usize) -> (bool, bool) {
    let (above_available, left_available) = if i < 4 {
        let index = mv.index(i, mbx, mby);
        let above_available = (mby > 0 || i == 2 || i == 3) && !(mv.slice_first_line && i < 2);
        let left_available = mbx > 0 || i == 1 || i == 3;
        (
            above_available && mv.intra[index - mv.stride()] != 0,
            left_available && mv.intra[index - 1] != 0,
        )
    } else {
        (
            mby > 0 && !mv.slice_first_line && mv.chroma_intra[(mby - 1) * mv.mbw + mbx] != 0,
            mbx > 0 && mv.chroma_intra[mby * mv.mbw + mbx - 1] != 0,
        )
    };
    (above_available, left_available)
}

pub(crate) fn set_block_avail(
    state: &mut intra::State,
    mv: &MvGrid,
    mbx: usize,
    mby: usize,
    i: usize,
) {
    let (above, left) = block_avail(mv, mbx, mby, i);
    state.set_avail(above, left);
}

fn chroma_mv(mv: &MvGrid, mbx: usize, mby: usize) -> Option<(i32, i32)> {
    let mut mask = 0usize;
    for n in 0..4 {
        if mv.intra[mv.index(n, mbx, mby)] == 0 {
            mask |= 1 << n;
        }
    }
    let values: Vec<[i16; 2]> = (0..4)
        .map(|n| {
            let i = mv.index(n, mbx, mby);
            mv.mv[i]
        })
        .collect();
    let get = |i: usize| values[i as usize];
    let result = match popcount4(mask) {
        4 => (
            median4(
                get(0)[0] as i32,
                get(1)[0] as i32,
                get(2)[0] as i32,
                get(3)[0] as i32,
            ),
            median4(
                get(0)[1] as i32,
                get(1)[1] as i32,
                get(2)[1] as i32,
                get(3)[1] as i32,
            ),
        ),
        3 => (
            mid_pred(
                get(usize::from(mask > 0xd))[0] as i32,
                get(1 + usize::from(mask > 0xb))[0] as i32,
                get(2 + usize::from(mask > 0x7))[0] as i32,
            ),
            mid_pred(
                get(usize::from(mask > 0xd))[1] as i32,
                get(1 + usize::from(mask > 0xb))[1] as i32,
                get(2 + usize::from(mask > 0x7))[1] as i32,
            ),
        ),
        2 => {
            const INDEX2: [u8; 16] = [
                0, 0, 0, 0x01, 0, 0x02, 0x12, 0, 0, 0x03, 0x13, 0, 0x23, 0, 0, 0,
            ];
            let pair = INDEX2[mask];
            (
                (get((pair >> 4) as usize)[0] as i32 + get((pair & 0xf) as usize)[0] as i32) / 2,
                (get((pair >> 4) as usize)[1] as i32 + get((pair & 0xf) as usize)[1] as i32) / 2,
            )
        }
        _ => return None,
    };
    Some(result)
}

/// Decode one progressive P picture.
pub fn decode_p_frame(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    reference: &Planes,
) -> Result<Planes> {
    decode_p_frame_slices(payload, entry, header, reference, &[])
}

/// Decode a P picture that may be split into resync-marker slices.
pub fn decode_p_frame_slices(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    reference: &Planes,
    slices: &[crate::Slice],
) -> Result<Planes> {
    let mut esc3 = crate::Esc3::default();
    decode_p_frame_slices_state(payload, entry, header, reference, slices, &mut esc3)
}

/// Decode a P picture with decoder-lifetime escape-3 state.
pub fn decode_p_frame_slices_state(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    reference: &Planes,
    slices: &[crate::Slice],
    esc3: &mut crate::Esc3,
) -> Result<Planes> {
    decode_p_frame_motion(payload, entry, header, reference, slices, esc3).map(|(planes, _)| planes)
}

/// Decode a progressive or frame-interlaced P picture and return, for a
/// progressive picture, the per-macroblock vectors B direct mode reads.
pub fn decode_p_frame_motion(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    reference: &Planes,
    slices: &[crate::Slice],
    esc3: &mut crate::Esc3,
) -> Result<(Planes, Vec<[i16; 2]>)> {
    if header.picture_type != crate::PictureType::P {
        return Err(invalid("decode_p_frame on a non-P picture"));
    }
    intra::validate_planes(
        entry.coded_width as usize,
        entry.coded_height as usize,
        reference,
    )?;
    if header.fcm == crate::advanced::FCM_FRAME_INTERLACE {
        return crate::intfr::decode_p_frame_intfr_slices_state(
            payload, entry, header, reference, slices, esc3,
        )
        .map(|frame| (frame.planes, Vec::new()));
    }
    // The reference clears the level width at every picture boundary while
    // the run width survives in the decoder context.
    esc3.level_length = 0;
    let geom = MbGeometry::new(entry.coded_width, entry.coded_height);
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    let uv_width = width / 2;
    let uv_height = height / 2;
    // MVMODE (with MVMODE2 under intensity compensation) selects quarter- or
    // half-pel vectors and bicubic or bilinear luma interpolation.
    let mode = if header.mv_mode == Some(MvMode::IntensityComp) {
        header.mv_mode2
    } else {
        header.mv_mode
    };
    let quarter_sample = !matches!(mode, Some(MvMode::Hpel) | Some(MvMode::HpelBilin));
    let mspel = mode != Some(MvMode::HpelBilin);
    let pel = if quarter_sample { 1 } else { 2 };
    let mvdata = |br: &mut BitReader| {
        decode_mvdata_q(br, header, quarter_sample)
            .map(|(x, y, coeffs, intra)| (x * pel, y * pel, coeffs, intra))
    };
    let compensated;
    let reference = if header.mv_mode == Some(MvMode::IntensityComp) {
        compensated =
            crate::simple::intensity_compensate(reference, header.lumscale, header.lumshift);
        &compensated
    } else {
        reference
    };
    let padded = Padded {
        y: pad_plane(&reference.y, width, height, width),
        u: pad_plane(&reference.u, uv_width, uv_height, uv_width),
        v: pad_plane(&reference.v, uv_width, uv_height, uv_width),
        y_stride: width + PAD * 2,
        uv_stride: uv_width + PAD * 2,
        width,
        height,
        uv_width,
        uv_height,
        y_field: Vec::new(),
        u_field: Vec::new(),
        v_field: Vec::new(),
    };
    let unescaped = crate::unescape(payload);
    // Reconstruct whole macroblock rows; the filter reads the rows below the
    // picture, and the result is cropped to the coded size.
    let work_height = geom.height * 16;
    let mut output = Planes {
        width,
        height: work_height,
        y: vec![0u8; width * work_height],
        u: vec![0u8; uv_width * work_height / 2],
        v: vec![0u8; uv_width * work_height / 2],
    };
    let mut mv_grid = MvGrid::new(geom.width, geom.height);
    let codingset = intra::ac_codingset(true, header.c_ac_table_index, header.pqindex);
    let luma_intra_codingset = intra::ac_codingset(false, header.c_ac_table_index, header.pqindex);
    let rnd = header.rnd;
    let tt_index = header.tt_index();
    let mut intra_state = intra::State::new(header, entry, width, height);
    intra_state.esc3_level_length = esc3.level_length;
    intra_state.esc3_run_length = esc3.run_length;
    let mut intra_records: Vec<(usize, usize, [bool; 6])> = Vec::new();
    let mb_count = geom.width * geom.height;
    let mut p_cbp = vec![0u32; mb_count];
    let mut p_intra = vec![0u8; mb_count];
    let mut p_ttblk = vec![0u32; mb_count];
    let mut p_mv = vec![[[0i16; 2]; 4]; mb_count];
    let mut p_cmv = vec![[0i16; 2]; mb_count];
    // Per-macroblock vector a following B picture reads in direct mode: the
    // 1MV vector, the 4MV chroma vector, zero for intra (motion_val[1]).
    let mut motion = vec![[0i16; 2]; mb_count];

    let mut parts: Vec<(usize, usize, &[u8], usize)> = Vec::new();
    let first_end = slices
        .first()
        .map(|s| s.mby_start)
        .unwrap_or(geom.height)
        .min(geom.height);
    if first_end > 0 {
        parts.push((0, first_end, unescaped.as_slice(), header.bits));
    }
    for (index, slice) in slices.iter().enumerate() {
        let start = slice.mby_start.min(geom.height);
        let end = slices
            .get(index + 1)
            .map(|s| s.mby_start)
            .unwrap_or(geom.height)
            .min(geom.height);
        if start < end {
            parts.push((start, end, slice.payload.as_slice(), slice.bit_offset));
        }
    }
    let slice_starts: Vec<usize> = slices.iter().map(|s| s.mby_start).collect();
    for (start_row, end_row, data, bit_offset) in parts {
        let mut br = BitReader::new_at(data, bit_offset)?;
        intra_state.esc3_level_length = 0;
        for mby in start_row..end_row {
            mv_grid.slice_first_line = mby == start_row;
            intra_state.set_slice_first_line(mby == start_row);
            for mbx in 0..geom.width {
                let mb_pos = mby * geom.width + mbx;
                // MQUANT (GET_MQUANT) where the macroblock layer carries it.
                let mut mquant = header.pq as i32;
                let read_mquant =
                    |br: &mut BitReader| intra::get_mquant(br, header, entry, mbx, mby, geom);
                let mut block_cbp = 0u32;
                let mut block_tt = 0u32;
                let mut block_intra = 0u8;
                let fourmv = match header.mv_type.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geom.width),
                    None => false,
                };
                let skipped = match header.skip.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geom.width),
                    None => false,
                };

                intra_state.set_qscale(mbx, mby, if skipped { 0 } else { mquant as i16 });
                if skipped {
                    // A skipped macroblock still uses the MV mode selected by the
                    // per-macroblock 4MV bit: 1MV duplicates one predictor, 4MV
                    // predicts each luma block separately.
                    if fourmv {
                        for n in 0..4 {
                            pred_mv(
                                &mut br,
                                &mut mv_grid,
                                mbx,
                                mby,
                                n,
                                0,
                                0,
                                false,
                                header.k_x,
                                header.k_y,
                            )?;
                        }
                    } else {
                        pred_mv(
                            &mut br,
                            &mut mv_grid,
                            mbx,
                            mby,
                            0,
                            0,
                            0,
                            true,
                            header.k_x,
                            header.k_y,
                        )?;
                    }
                    for n in 0..4 {
                        let index = mv_grid.index(n, mbx, mby);
                        mv_grid.intra[index] = 0;
                    }
                    mv_grid.chroma_intra[mby * geom.width + mbx] = 0;
                    for n in 0..4 {
                        let index = mv_grid.index(n, mbx, mby);
                        let mv = mv_grid.mv[index];
                        mc_luma(
                            &padded,
                            &mut output.y,
                            width,
                            mbx * 16 + (n & 1) * 8,
                            mby * 16 + (n >> 1) * 8,
                            mv[0] as i32,
                            mv[1] as i32,
                            rnd,
                            !fourmv,
                            mspel,
                        );
                    }
                    if let Some((tx, ty)) = chroma_mv(&mv_grid, mbx, mby) {
                        motion[mb_pos] = [tx as i16, ty as i16];
                        let uvmx = (tx + if tx & 3 == 3 { 1 } else { 0 }) >> 1;
                        let uvmy = (ty + if ty & 3 == 3 { 1 } else { 0 }) >> 1;
                        p_cmv[mb_pos] = [uvmx as i16, uvmy as i16];
                        let (uvmx, uvmy) = fast_uv(uvmx, uvmy, entry.fastuvmc);
                        mc_chroma(
                            &padded.u,
                            padded.uv_stride,
                            &mut output.u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            rnd,
                            padded.uv_width,
                            padded.uv_height,
                        );
                        mc_chroma(
                            &padded.v,
                            padded.uv_stride,
                            &mut output.v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            rnd,
                            padded.uv_width,
                            padded.uv_height,
                        );
                    }
                    for n in 0..4 {
                        p_mv[mb_pos][n] = mv_grid.mv[mv_grid.index(n, mbx, mby)];
                    }
                    p_cbp[mb_pos] = 0;
                    p_intra[mb_pos] = 0;
                    p_ttblk[mb_pos] = 0;
                    continue;
                }

                if fourmv {
                    let cbp = decode_cbp_p(&mut br, header)?;
                    let mut ttmb = header.ttfrm as i32;
                    let mut first_block = true;
                    let mut intra_count = 0usize;
                    let mut is_intra = [false; 6];
                    let mut is_coded = [false; 6];
                    for n in 0..4usize {
                        let val = (cbp >> (5 - n)) & 1 != 0;
                        let (mut dmv_x, mut dmv_y) = (0, 0);
                        let mut has_coeffs = false;
                        let mut is_intra_block = false;
                        if val {
                            let (x, y, coeffs, intra_block) = mvdata(&mut br)?;
                            dmv_x = x;
                            dmv_y = y;
                            has_coeffs = coeffs;
                            is_intra_block = intra_block;
                        }
                        if is_intra_block {
                            intra_count += 1;
                        }
                        let index = mv_grid.index(n, mbx, mby);
                        if is_intra_block {
                            // An intra block has no motion vector and reads no
                            // hybrid-prediction bit.
                            mv_grid.mv[index] = [0, 0];
                        } else {
                            pred_mv(
                                &mut br,
                                &mut mv_grid,
                                mbx,
                                mby,
                                n,
                                dmv_x,
                                dmv_y,
                                false,
                                header.k_x,
                                header.k_y,
                            )?;
                        }
                        mv_grid.intra[index] = u8::from(is_intra_block);
                        is_intra[n] = is_intra_block;
                        is_coded[n] = has_coeffs;
                        if !is_intra_block {
                            let mv = mv_grid.mv[index];
                            mc_luma(
                                &padded,
                                &mut output.y,
                                width,
                                mbx * 16 + (n & 1) * 8,
                                mby * 16 + (n >> 1) * 8,
                                mv[0] as i32,
                                mv[1] as i32,
                                rnd,
                                false,
                                mspel,
                            );
                        }
                    }
                    is_intra[4] = intra_count >= 3;
                    is_intra[5] = intra_count >= 3;
                    is_coded[4] = (cbp >> 1) & 1 != 0;
                    is_coded[5] = cbp & 1 != 0;
                    if let Some((tx, ty)) = chroma_mv(&mv_grid, mbx, mby) {
                        motion[mb_pos] = [tx as i16, ty as i16];
                        let uvmx = (tx + if tx & 3 == 3 { 1 } else { 0 }) >> 1;
                        let uvmy = (ty + if ty & 3 == 3 { 1 } else { 0 }) >> 1;
                        p_cmv[mb_pos] = [uvmx as i16, uvmy as i16];
                        let (uvmx, uvmy) = fast_uv(uvmx, uvmy, entry.fastuvmc);
                        mc_chroma(
                            &padded.u,
                            padded.uv_stride,
                            &mut output.u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            rnd,
                            padded.uv_width,
                            padded.uv_height,
                        );
                        mc_chroma(
                            &padded.v,
                            padded.uv_stride,
                            &mut output.v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            uvmx,
                            uvmy,
                            rnd,
                            padded.uv_width,
                            padded.uv_height,
                        );
                    }
                    for n in 0..4 {
                        p_mv[mb_pos][n] = mv_grid.mv[mv_grid.index(n, mbx, mby)];
                    }
                    for i in 0..6 {
                        if is_intra[i] {
                            block_intra |= 1 << i;
                            block_cbp |= 0xF << (i * 4);
                        }
                    }
                    let coded_inter = (0..6).any(|i| !is_intra[i] && is_coded[i]);
                    if intra_count > 0 || coded_inter {
                        mquant = read_mquant(&mut br)?;
                    }
                    if intra_count > 0 {
                        let mut intrapred = false;
                        for i in 0..6usize {
                            if !is_intra[i] {
                                continue;
                            }
                            let (above, left) = block_avail(&mv_grid, mbx, mby, i);
                            if above || left {
                                intrapred = true;
                                break;
                            }
                        }
                        let ac_pred = if intrapred { br.read_bool()? } else { false };
                        intra_state.set_ac_pred(ac_pred);
                        intra_state.set_qscale(mbx, mby, mquant as i16);
                    }
                    if !header.ttmbf && coded_inter {
                        ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[tt_index])? as i32;
                    }
                    for i in 0..6usize {
                        if is_intra[i] {
                            set_block_avail(&mut intra_state, &mv_grid, mbx, mby, i);
                            let (plane, n) = match i {
                                0..=3 => (intra::Plane::Luma, i),
                                4 => (intra::Plane::U, 4),
                                _ => (intra::Plane::V, 4),
                            };
                            let table = if i < 4 {
                                luma_intra_codingset
                            } else {
                                codingset
                            };
                            intra_state.decode_block(
                                &mut br,
                                plane,
                                mbx,
                                mby,
                                n,
                                is_coded[i],
                                mquant,
                                table,
                            )?;
                            continue;
                        }
                        if !is_coded[i] {
                            continue;
                        }
                        let (pat, tt_value) = if i < 4 {
                            decode_inter_block(
                                &mut br,
                                false,
                                false,
                                header,
                                &mut intra_state.esc3_level_length,
                                &mut intra_state.esc3_run_length,
                                mquant,
                                codingset,
                                ttmb,
                                first_block,
                                &mut output.y
                                    [(mby * 16 + (i >> 1) * 8) * width + mbx * 16 + (i & 1) * 8..],
                                width,
                                tt_index,
                            )?
                        } else if i == 4 {
                            decode_inter_block(
                                &mut br,
                                false,
                                false,
                                header,
                                &mut intra_state.esc3_level_length,
                                &mut intra_state.esc3_run_length,
                                mquant,
                                codingset,
                                ttmb,
                                first_block,
                                &mut output.u[(mby * 8) * uv_width + mbx * 8..],
                                uv_width,
                                tt_index,
                            )?
                        } else {
                            decode_inter_block(
                                &mut br,
                                false,
                                false,
                                header,
                                &mut intra_state.esc3_level_length,
                                &mut intra_state.esc3_run_length,
                                mquant,
                                codingset,
                                ttmb,
                                first_block,
                                &mut output.v[(mby * 8) * uv_width + mbx * 8..],
                                uv_width,
                                tt_index,
                            )?
                        };
                        block_cbp |= pat << (i * 4);
                        block_tt |= u32::from(tt_value) << (i * 4);
                        if !header.ttmbf && ttmb < 8 {
                            ttmb = -1;
                        }
                        first_block = false;
                    }
                    mv_grid.chroma_intra[mby * geom.width + mbx] = u8::from(is_intra[4]);
                    p_cbp[mb_pos] = block_cbp;
                    p_intra[mb_pos] = block_intra;
                    p_ttblk[mb_pos] = block_tt;
                    if intra_count > 0 {
                        intra_records.push((mbx, mby, is_intra));
                    }
                    continue;
                }

                let (dmv_x, dmv_y, has_coeffs, is_intra_block) = mvdata(&mut br)?;
                if is_intra_block {
                    // An intra MB in 1MV mode has no motion data at all: the
                    // reference predictor returns before reading the hybrid bit.
                    for n in 0..4 {
                        let index = mv_grid.index(n, mbx, mby);
                        mv_grid.mv[index] = [0, 0];
                        mv_grid.intra[index] = 1;
                    }
                    mv_grid.chroma_intra[mby * geom.width + mbx] = 1;
                    // An intra MB without the "has coeffs" flag keeps CBP at zero
                    // and reads no CBP VLC at all (7.1.1.6, table 17); MQUANT
                    // then precedes ACPRED, otherwise it follows the CBP.
                    let (ac_pred, cbp) = if has_coeffs {
                        let ac_pred = br.read_bool()?;
                        let cbp = decode_cbp_p(&mut br, header)?;
                        mquant = read_mquant(&mut br)?;
                        (ac_pred, cbp)
                    } else {
                        mquant = read_mquant(&mut br)?;
                        (br.read_bool()?, 0)
                    };
                    intra_state.set_ac_pred(ac_pred);
                    intra_state.set_qscale(mbx, mby, mquant as i16);
                    let mut flags = [true; 6];
                    for i in 0..6usize {
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        flags[i] = true;
                        let (plane, n) = match i {
                            0..=3 => (intra::Plane::Luma, i),
                            4 => (intra::Plane::U, 4),
                            _ => (intra::Plane::V, 4),
                        };
                        set_block_avail(&mut intra_state, &mv_grid, mbx, mby, i);
                        let table = if i < 4 {
                            luma_intra_codingset
                        } else {
                            codingset
                        };
                        intra_state
                            .decode_block(&mut br, plane, mbx, mby, n, coded, mquant, table)?;
                    }
                    intra_records.push((mbx, mby, flags));
                    block_cbp = 0x00FF_FFFF;
                    block_intra = 0x3F;
                    p_cbp[mb_pos] = block_cbp;
                    p_intra[mb_pos] = block_intra;
                    p_ttblk[mb_pos] = 0;
                    for n in 0..4 {
                        p_mv[mb_pos][n] = [0, 0];
                    }
                    p_cmv[mb_pos] = [0, 0];
                    let _ = (dmv_x, dmv_y);
                    continue;
                }
                pred_mv(
                    &mut br,
                    &mut mv_grid,
                    mbx,
                    mby,
                    0,
                    dmv_x,
                    dmv_y,
                    true,
                    header.k_x,
                    header.k_y,
                )?;
                let cbp = if has_coeffs {
                    let cbp = decode_cbp_p(&mut br, header)?;
                    mquant = read_mquant(&mut br)?;
                    cbp
                } else {
                    0
                };
                let mut ttmb = header.ttfrm as i32;
                if !header.ttmbf && has_coeffs {
                    ttmb = vlc::decode(&mut br, &interdata::vc1_ttmb[tt_index])? as i32;
                }
                let index = mv_grid.index(0, mbx, mby);
                for n in 0..4 {
                    let intra_index = mv_grid.index(n, mbx, mby);
                    mv_grid.intra[intra_index] = 0;
                }
                mv_grid.chroma_intra[mby * geom.width + mbx] = 0;
                let mv = mv_grid.mv[index];
                for n in 0..4usize {
                    mc_luma(
                        &padded,
                        &mut output.y,
                        width,
                        mbx * 16 + (n & 1) * 8,
                        mby * 16 + (n >> 1) * 8,
                        mv[0] as i32,
                        mv[1] as i32,
                        rnd,
                        true,
                        mspel,
                    );
                }
                let mx = mv[0] as i32;
                let my = mv[1] as i32;
                let uvmx = (mx + if mx & 3 == 3 { 1 } else { 0 }) >> 1;
                let uvmy = (my + if my & 3 == 3 { 1 } else { 0 }) >> 1;
                p_cmv[mb_pos] = [uvmx as i16, uvmy as i16];
                let (uvmx, uvmy) = fast_uv(uvmx, uvmy, entry.fastuvmc);
                motion[mb_pos] = mv;
                for n in 0..4 {
                    p_mv[mb_pos][n] = mv;
                }
                mc_chroma(
                    &padded.u,
                    padded.uv_stride,
                    &mut output.u,
                    uv_width,
                    mbx * 8,
                    mby * 8,
                    uvmx,
                    uvmy,
                    rnd,
                    padded.uv_width,
                    padded.uv_height,
                );
                mc_chroma(
                    &padded.v,
                    padded.uv_stride,
                    &mut output.v,
                    uv_width,
                    mbx * 8,
                    mby * 8,
                    uvmx,
                    uvmy,
                    rnd,
                    padded.uv_width,
                    padded.uv_height,
                );
                let mut first_block = true;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let (pat, tt_value) = if i < 4 {
                        decode_inter_block(
                            &mut br,
                            false,
                            false,
                            header,
                            &mut intra_state.esc3_level_length,
                            &mut intra_state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output.y
                                [(mby * 16 + (i >> 1) * 8) * width + mbx * 16 + (i & 1) * 8..],
                            width,
                            tt_index,
                        )?
                    } else if i == 4 {
                        decode_inter_block(
                            &mut br,
                            false,
                            false,
                            header,
                            &mut intra_state.esc3_level_length,
                            &mut intra_state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output.u[(mby * 8) * uv_width + mbx * 8..],
                            uv_width,
                            tt_index,
                        )?
                    } else {
                        decode_inter_block(
                            &mut br,
                            false,
                            false,
                            header,
                            &mut intra_state.esc3_level_length,
                            &mut intra_state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output.v[(mby * 8) * uv_width + mbx * 8..],
                            uv_width,
                            tt_index,
                        )?
                    };
                    block_cbp |= pat << (i * 4);
                    block_tt |= u32::from(tt_value) << (i * 4);
                    if !header.ttmbf && ttmb < 8 {
                        ttmb = -1;
                    }
                    first_block = false;
                }
                p_cbp[mb_pos] = block_cbp;
                p_intra[mb_pos] = block_intra;
                p_ttblk[mb_pos] = block_tt;
            }
        }
    }
    if !intra_records.is_empty() {
        put_intra_blocks(
            &intra_state,
            &intra_records,
            &mut output,
            geom,
            header.pq >= 9 && entry.overlap,
            &slice_starts,
        );
    }
    let _ = tables::MB_I_TABLE;
    esc3.level_length = intra_state.esc3_level_length;
    esc3.run_length = intra_state.esc3_run_length;
    if entry.loop_filter {
        p_loop_filter_frame(
            &mut output.y,
            &mut output.u,
            &mut output.v,
            width,
            width / 2,
            geom.width,
            geom.height,
            header.pq as i32,
            &p_cbp,
            &p_intra,
            &p_ttblk,
            &p_mv,
            &p_cmv,
            None,
            None,
            Some(&slice_starts),
        );
    }
    Ok((crate::simple::crop(output, width, height), motion))
}

/// Write the intra blocks of a P picture, first smoothing every edge between
/// two intra blocks when overlap applies (ff_vc1_p_overlap_filter): all
/// vertical edges, then all horizontal ones, none across a slice top.
fn put_intra_blocks(
    state: &intra::State,
    records: &[(usize, usize, [bool; 6])],
    output: &mut Planes,
    geom: MbGeometry,
    overlap: bool,
    slice_starts: &[usize],
) {
    let (bw, bh) = (geom.width * 2, geom.height * 2);
    let mut luma: Vec<Option<[i16; 64]>> = vec![None; bw * bh];
    let mut chroma: [Vec<Option<[i16; 64]>>; 2] = [
        vec![None; geom.width * geom.height],
        vec![None; geom.width * geom.height],
    ];
    for &(mbx, mby, flags) in records {
        for n in 0..4usize {
            if flags[n] {
                luma[(mby * 2 + (n >> 1)) * bw + mbx * 2 + (n & 1)] =
                    Some(state.block(intra::Plane::Luma, mbx, mby, n));
            }
        }
        for (k, plane) in [intra::Plane::U, intra::Plane::V].into_iter().enumerate() {
            if flags[4 + k] {
                chroma[k][mby * geom.width + mbx] = Some(state.block(plane, mbx, mby, 4));
            }
        }
    }
    if overlap {
        let pair = |grid: &mut Vec<Option<[i16; 64]>>, a: usize, b: usize, vertical: bool| {
            if let (Some(mut first), Some(mut second)) = (grid[a], grid[b]) {
                if vertical {
                    intra::v_overlap(&mut first, &mut second);
                } else {
                    intra::h_overlap(&mut first, &mut second);
                }
                grid[a] = Some(first);
                grid[b] = Some(second);
            }
        };
        for row in 0..bh {
            for col in 1..bw {
                pair(&mut luma, row * bw + col - 1, row * bw + col, false);
            }
        }
        for plane in &mut chroma {
            for mby in 0..geom.height {
                for mbx in 1..geom.width {
                    let at = mby * geom.width + mbx;
                    pair(plane, at - 1, at, false);
                }
            }
        }
        let slice_top = |mby: usize| slice_starts.contains(&mby);
        for row in 1..bh {
            if row % 2 == 0 && slice_top(row / 2) {
                continue;
            }
            for col in 0..bw {
                pair(&mut luma, (row - 1) * bw + col, row * bw + col, true);
            }
        }
        for plane in &mut chroma {
            for mby in 1..geom.height {
                if slice_top(mby) {
                    continue;
                }
                for mbx in 0..geom.width {
                    let at = mby * geom.width + mbx;
                    pair(plane, at - geom.width, at, true);
                }
            }
        }
    }
    let width = output.width;
    for (index, block) in luma.iter().enumerate() {
        if let Some(block) = block {
            let (x, y) = ((index % bw) * 8, (index / bw) * 8);
            intra::put_block(block, &mut output.y, width, x, y);
        }
    }
    for (plane, blocks) in [&mut output.u, &mut output.v].into_iter().zip(&chroma) {
        for (index, block) in blocks.iter().enumerate() {
            if let Some(block) = block {
                let (x, y) = ((index % geom.width) * 8, (index / geom.width) * 8);
                intra::put_block(block, plane, width / 2, x, y);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn p_v_loop_filter(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbx: usize,
    mby: usize,
    pq: i32,
    cbp: &[u32],
    intra: &[u8],
    ttblk: &[u32],
    mv: &[[[i16; 2]; 4]],
    cmv: &[[i16; 2]],
    mv_field: Option<&[u8]>,
    cmv_field: Option<&[u8]>,
    mbw: usize,
    skip_bottom: bool,
) {
    let mb = mby * mbw + mbx;
    let cbp0 = cbp[mb];
    let intra0 = intra[mb];
    let tt = ttblk[mb];
    for i in 0..6usize {
        let top_cbp = (cbp0 >> (i * 4)) & 0xF;
        let top_intra = intra0 & (1 << i) != 0;
        let skip = skip_bottom && i >= 2;
        let (buf, stride, x, ypos) = if i < 4 {
            (
                &mut *y,
                y_stride,
                mbx * 16 + (i & 1) * 8,
                mby * 16 + (i & 2) * 4,
            )
        } else if i == 4 {
            (&mut *u, uv_stride, mbx * 8, mby * 8)
        } else {
            (&mut *v, uv_stride, mbx * 8, mby * 8)
        };
        let linesize = stride;
        if !skip {
            let (bottom_cbp, bottom_intra, same_mv) = if i < 2 {
                let same_field = mv_field.is_none_or(|f| f[mb * 4 + i] == f[mb * 4 + i + 2]);
                (
                    (cbp0 >> ((i + 2) * 4)) & 0xF,
                    intra0 & (1 << (i + 2)) != 0,
                    mv[mb][i] == mv[mb][i + 2] && same_field,
                )
            } else if i < 4 {
                let below = mb + mbw;
                let same_field = mv_field.is_none_or(|f| f[mb * 4 + i] == f[below * 4 + i - 2]);
                (
                    (cbp[below] >> ((i - 2) * 4)) & 0xF,
                    intra[below] & (1 << (i - 2)) != 0,
                    mv[mb][i] == mv[below][i - 2] && same_field,
                )
            } else {
                let below = mb + mbw;
                let same_field = cmv_field.is_none_or(|f| f[mb] == f[below]);
                (
                    (cbp[below] >> (i * 4)) & 0xF,
                    intra[below] & (1 << i) != 0,
                    cmv[mb] == cmv[below] && same_field,
                )
            };
            let base = ((ypos + 8) * stride + x) as isize;
            if top_intra || bottom_intra || !same_mv {
                intra::v_filter(buf, base, linesize, 8, pq);
            } else {
                let idx = (top_cbp | (bottom_cbp >> 2)) & 3;
                if idx & 1 != 0 {
                    intra::v_filter(buf, base + 4, linesize, 4, pq);
                }
                if idx & 2 != 0 {
                    intra::v_filter(buf, base, linesize, 4, pq);
                }
            }
        }
        let block_tt = (tt >> (i * 4)) & 0xF;
        if block_tt == u32::from(interdata::TT_4X4) || block_tt == u32::from(interdata::TT_8X4) {
            let inner = ((ypos + 4) * stride + x) as isize;
            if top_cbp & 5 != 0 {
                intra::v_filter(buf, inner + 4, linesize, 4, pq);
            }
            if top_cbp & 10 != 0 {
                intra::v_filter(buf, inner, linesize, 4, pq);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn p_h_loop_filter(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbx: usize,
    mby: usize,
    pq: i32,
    cbp: &[u32],
    intra: &[u8],
    ttblk: &[u32],
    mv: &[[[i16; 2]; 4]],
    cmv: &[[i16; 2]],
    mv_field: Option<&[u8]>,
    cmv_field: Option<&[u8]>,
    mbw: usize,
    skip_right: bool,
) {
    let mb = mby * mbw + mbx;
    let cbp0 = cbp[mb];
    let intra0 = intra[mb];
    let tt = ttblk[mb];
    for i in 0..6usize {
        let left_cbp = (cbp0 >> (i * 4)) & 0xF;
        let left_intra = intra0 & (1 << i) != 0;
        let skip = skip_right && (i & 1 != 0 || i >= 4);
        let (buf, stride, x, ypos) = if i < 4 {
            (
                &mut *y,
                y_stride,
                mbx * 16 + (i & 1) * 8,
                mby * 16 + (i & 2) * 4,
            )
        } else if i == 4 {
            (&mut *u, uv_stride, mbx * 8, mby * 8)
        } else {
            (&mut *v, uv_stride, mbx * 8, mby * 8)
        };
        let linesize = stride;
        if !skip {
            let (right_cbp, right_intra, same_mv) = if i < 4 {
                if i & 1 != 0 {
                    let right = mb + 1;
                    let same_field = mv_field.is_none_or(|f| f[mb * 4 + i] == f[right * 4 + i - 1]);
                    (
                        (cbp[right] >> ((i - 1) * 4)) & 0xF,
                        intra[right] & (1 << (i - 1)) != 0,
                        mv[mb][i] == mv[right][i - 1] && same_field,
                    )
                } else {
                    let same_field = mv_field.is_none_or(|f| f[mb * 4 + i] == f[mb * 4 + i + 1]);
                    (
                        (cbp0 >> ((i + 1) * 4)) & 0xF,
                        intra0 & (1 << (i + 1)) != 0,
                        mv[mb][i] == mv[mb][i + 1] && same_field,
                    )
                }
            } else {
                let right = mb + 1;
                let same_field = cmv_field.is_none_or(|f| f[mb] == f[right]);
                (
                    (cbp[right] >> (i * 4)) & 0xF,
                    intra[right] & (1 << i) != 0,
                    cmv[mb] == cmv[right] && same_field,
                )
            };
            let base = (ypos * stride + x + 8) as isize;
            if left_intra || right_intra || !same_mv {
                intra::h_filter(buf, base, linesize, 8, pq);
            } else {
                let idx = (left_cbp | (right_cbp >> 1)) & 5;
                if idx & 1 != 0 {
                    intra::h_filter(buf, base + 4 * linesize as isize, linesize, 4, pq);
                }
                if idx & 4 != 0 {
                    intra::h_filter(buf, base, linesize, 4, pq);
                }
            }
        }
        let block_tt = (tt >> (i * 4)) & 0xF;
        if block_tt == u32::from(interdata::TT_4X4) || block_tt == u32::from(interdata::TT_4X8) {
            let inner = (ypos * stride + x + 4) as isize;
            if left_cbp & 3 != 0 {
                intra::h_filter(buf, inner + 4 * linesize as isize, linesize, 4, pq);
            }
            if left_cbp & 12 != 0 {
                intra::h_filter(buf, inner, linesize, 4, pq);
            }
        }
    }
}

/// Apply the progressive P-picture loop filter after the whole picture is
/// reconstructed, in the same delayed order as the reference decoder.
#[allow(clippy::too_many_arguments)]
pub(crate) fn p_loop_filter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbh: usize,
    pq: i32,
    cbp: &[u32],
    intra: &[u8],
    ttblk: &[u32],
    mv: &[[[i16; 2]; 4]],
    cmv: &[[i16; 2]],
    mv_field: Option<&[u8]>,
    cmv_field: Option<&[u8]>,
    slice_starts: Option<&[usize]>,
) {
    let at_slice_start = |row: usize| -> bool {
        match slice_starts {
            Some(starts) => starts.contains(&row),
            None => false,
        }
    };
    let is_last_row = |row: usize| row + 1 >= mbh;
    let skip_bottom = |row: usize| is_last_row(row) || at_slice_start(row + 1);
    let skip_right = |col: usize| col + 1 >= mbw;

    for mby in 0..mbh {
        for mbx in 0..mbw {
            if mby >= 2 {
                if mbx > 0 {
                    p_v_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 1,
                        mby - 2,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_bottom(mby - 2),
                    );
                }
                if mbx + 1 == mbw {
                    p_v_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx,
                        mby - 2,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_bottom(mby - 2),
                    );
                }
            }
            if mby + 1 == mbh {
                if mby >= 1 {
                    if mbx > 0 {
                        p_v_loop_filter(
                            y,
                            u,
                            v,
                            y_stride,
                            uv_stride,
                            mbx - 1,
                            mby - 1,
                            pq,
                            cbp,
                            intra,
                            ttblk,
                            mv,
                            cmv,
                            mv_field,
                            cmv_field,
                            mbw,
                            skip_bottom(mby - 1),
                        );
                    }
                    if mbx + 1 == mbw {
                        p_v_loop_filter(
                            y,
                            u,
                            v,
                            y_stride,
                            uv_stride,
                            mbx,
                            mby - 1,
                            pq,
                            cbp,
                            intra,
                            ttblk,
                            mv,
                            cmv,
                            mv_field,
                            cmv_field,
                            mbw,
                            skip_bottom(mby - 1),
                        );
                    }
                }
                if mbx > 0 {
                    p_v_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 1,
                        mby,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_bottom(mby),
                    );
                }
                if mbx + 1 == mbw {
                    p_v_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx,
                        mby,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_bottom(mby),
                    );
                }
            }
            if mby >= 2 {
                if mbx >= 2 {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 2,
                        mby - 2,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx - 2),
                    );
                }
                if mbx + 1 == mbw && mbx >= 1 {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 1,
                        mby - 2,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx - 1),
                    );
                }
                if mbx + 1 == mbw {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx,
                        mby - 2,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx),
                    );
                }
            }
            if mby + 1 == mbh {
                if mby >= 1 {
                    if mbx >= 2 {
                        p_h_loop_filter(
                            y,
                            u,
                            v,
                            y_stride,
                            uv_stride,
                            mbx - 2,
                            mby - 1,
                            pq,
                            cbp,
                            intra,
                            ttblk,
                            mv,
                            cmv,
                            mv_field,
                            cmv_field,
                            mbw,
                            skip_right(mbx - 2),
                        );
                    }
                    if mbx + 1 == mbw && mbx >= 1 {
                        p_h_loop_filter(
                            y,
                            u,
                            v,
                            y_stride,
                            uv_stride,
                            mbx - 1,
                            mby - 1,
                            pq,
                            cbp,
                            intra,
                            ttblk,
                            mv,
                            cmv,
                            mv_field,
                            cmv_field,
                            mbw,
                            skip_right(mbx - 1),
                        );
                    }
                    if mbx + 1 == mbw {
                        p_h_loop_filter(
                            y,
                            u,
                            v,
                            y_stride,
                            uv_stride,
                            mbx,
                            mby - 1,
                            pq,
                            cbp,
                            intra,
                            ttblk,
                            mv,
                            cmv,
                            mv_field,
                            cmv_field,
                            mbw,
                            skip_right(mbx),
                        );
                    }
                }
                if mbx >= 2 {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 2,
                        mby,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx - 2),
                    );
                }
                if mbx + 1 == mbw && mbx >= 1 {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx - 1,
                        mby,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx - 1),
                    );
                }
                if mbx + 1 == mbw {
                    p_h_loop_filter(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbx,
                        mby,
                        pq,
                        cbp,
                        intra,
                        ttblk,
                        mv,
                        cmv,
                        mv_field,
                        cmv_field,
                        mbw,
                        skip_right(mbx),
                    );
                }
            }
        }
    }
}
