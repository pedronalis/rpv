//! Frame-interlaced VC-1 pictures (FCM 1).
//!
//! A frame-interlaced picture is a full frame whose macroblocks may use frame
//! or field motion vectors (2MV/4MV field modes), field DCT (`FIELDTX`) and
//! field motion compensation. The decoder writes a woven frame, like the
//! reference decoder. I, P and B macroblock layers are implemented, B direct
//! mode reuses the next anchor's motion grid, and the interlaced in-loop
//! filter of I, P and B pictures filters each field with a two-row step.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

use crate::advanced::AdvancedFrameHeader;
use crate::bits::BitReader;
use crate::dsp;
use crate::field::decode_mvdata;
use crate::inter::{self, MvGrid, Padded, pad_plane};
use crate::interlacedata as idata;
use crate::intra::{self, Planes, loop_filter_edge};
use crate::vlc;
use crate::{EntryPoint, Esc3, invalid};
use rpv_core::Result;

const PAD: usize = 32;

/// Edge padding that keeps the row parity of the requested source row, so
/// field motion compensation outside the picture reads the nearest row of the
/// same field instead of always the first frame row.
fn pad_plane_parity(src: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    let out_stride = width + PAD * 2;
    let mut out = vec![0u8; (height + PAD * 2) * out_stride];
    let last = height as isize - 1;
    for y in 0..height + PAD * 2 {
        let source = y as isize - PAD as isize;
        let sy = if source < 0 {
            source.rem_euclid(2)
        } else if source > last {
            last - (source - last).rem_euclid(2)
        } else {
            source
        } as usize;
        for x in 0..width + PAD * 2 {
            let sx = (x as isize - PAD as isize).clamp(0, width as isize - 1) as usize;
            out[y * out_stride + x] = src[sy * stride + sx];
        }
    }
    out
}

/// Vertical rounding table of field chroma motion compensation.
const S_RNDTBLFIELD: [u8; 16] = [0, 0, 1, 2, 4, 4, 5, 6, 2, 2, 3, 8, 6, 6, 7, 12];

/// Motion-compensation mode of one interlaced-frame macroblock (Tables 160-171).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    OneMv,
    TwoMvField,
    FourMv,
    FourMvField,
    Intra,
}

/// `(type, FIELDTX, 1-MV differential present, residuals present)`.
fn mode_table(fourmvswitch: bool, index: usize) -> (Mode, bool, bool, bool) {
    const NON4: [(Mode, bool, bool, bool); 9] = [
        (Mode::OneMv, false, true, true),
        (Mode::OneMv, true, true, true),
        (Mode::OneMv, false, true, false),
        (Mode::OneMv, false, false, true),
        (Mode::OneMv, true, false, true),
        (Mode::TwoMvField, false, false, true),
        (Mode::TwoMvField, true, false, true),
        (Mode::TwoMvField, true, false, false),
        (Mode::Intra, false, false, false),
    ];
    const FOUR: [(Mode, bool, bool, bool); 15] = [
        (Mode::OneMv, false, true, true),
        (Mode::OneMv, true, true, true),
        (Mode::OneMv, false, true, false),
        (Mode::OneMv, false, false, true),
        (Mode::OneMv, true, false, true),
        (Mode::TwoMvField, false, false, true),
        (Mode::TwoMvField, true, false, true),
        (Mode::TwoMvField, true, false, false),
        (Mode::FourMv, false, false, true),
        (Mode::FourMv, true, false, true),
        (Mode::FourMv, false, false, false),
        (Mode::FourMvField, false, false, true),
        (Mode::FourMvField, true, false, true),
        (Mode::FourMvField, true, false, false),
        (Mode::Intra, false, false, false),
    ];
    if fourmvswitch {
        FOUR[index]
    } else {
        NON4[index]
    }
}

fn is_intra_mb(grid: &MvGrid, mbx: usize, mby: usize) -> bool {
    grid.chroma_intra[mby * grid.mbw + mbx] != 0
}

/// Predict and store one motion vector of an interlaced-frame picture
/// (8.3.5.4). `dir` selects the forward (0) or backward (1) list.
#[allow(clippy::too_many_arguments)]
fn pred_mv_intfr(
    grid: &mut MvGrid,
    header: &AdvancedFrameHeader,
    mbx: usize,
    mby: usize,
    n: usize,
    dmv_x: i32,
    dmv_y: i32,
    mvn: usize,
    dir: usize,
) {
    let wrap = grid.stride();
    let mbw = grid.mbw;
    let xy = grid.index(n, mbx, mby);
    macro_rules! mvi {
        ($i:expr) => {
            if dir == 0 {
                grid.mv[$i]
            } else {
                grid.mv_back[$i]
            }
        };
    }

    if is_intra_mb(grid, mbx, mby) {
        grid.mv[xy] = [0, 0];
        grid.mv_back[xy] = [0, 0];
        if mvn == 1 {
            for offset in [1usize, wrap, wrap + 1] {
                grid.mv[xy + offset] = [0, 0];
                grid.mv_back[xy + offset] = [0, 0];
            }
        }
        return;
    }

    let off: isize = if n == 0 || n == 1 { 1 } else { -1 };
    let mut a = [0i16; 2];
    let mut a_valid = false;
    if mbx > 0 || n == 1 || n == 3 {
        if grid.blk_mv_type[xy] != 0 || (grid.blk_mv_type[xy] == 0 && grid.blk_mv_type[xy - 1] == 0)
        {
            a = mvi!(xy - 1);
            a_valid = true;
        } else {
            let other = (xy as isize - 1 + off * wrap as isize) as usize;
            a = [
                ((mvi!(xy - 1)[0] as i32 + mvi!(other)[0] as i32 + 1) >> 1) as i16,
                ((mvi!(xy - 1)[1] as i32 + mvi!(other)[1] as i32 + 1) >> 1) as i16,
            ];
            a_valid = true;
        }
        if n & 1 == 0 && is_intra_mb(grid, mbx - 1, mby) {
            a_valid = false;
            a = [0, 0];
        }
    }

    let mut b = [0i16; 2];
    let mut c = [0i16; 2];
    let mut b_valid = false;
    let mut c_valid = false;

    if n == 0 || n == 1 || grid.blk_mv_type[xy] != 0 {
        if mby > 0 && !grid.slice_first_line {
            if !is_intra_mb(grid, mbx, mby - 1) {
                b_valid = true;
                let mut n_adj = n | 2;
                let pos_b = grid.index(n_adj, mbx, mby - 1);
                if grid.blk_mv_type[pos_b] != 0 && grid.blk_mv_type[xy] != 0 {
                    n_adj = (n & 2) | (n & 1);
                }
                b = mvi!(grid.index(n_adj, mbx, mby - 1));
                if grid.blk_mv_type[pos_b] != 0 && grid.blk_mv_type[xy] == 0 {
                    let other = mvi!(grid.index(n_adj ^ 2, mbx, mby - 1));
                    b = [
                        ((b[0] as i32 + other[0] as i32 + 1) >> 1) as i16,
                        ((b[1] as i32 + other[1] as i32 + 1) >> 1) as i16,
                    ];
                }
            }
            if mbw > 1 {
                // At the last column the top-right neighbour of the reference
                // is the first macroblock of the next row; the reference still
                // probes it before replacing C with the top-left candidate.
                if mbx + 1 < mbw && !is_intra_mb(grid, mbx + 1, mby - 1) {
                    c_valid = true;
                    let mut n_adj = 2usize;
                    let pos_c = grid.index(2, mbx + 1, mby - 1);
                    if grid.blk_mv_type[pos_c] != 0 && grid.blk_mv_type[xy] != 0 {
                        n_adj = n & 2;
                    }
                    c = mvi!(grid.index(n_adj, mbx + 1, mby - 1));
                    if grid.blk_mv_type[pos_c] != 0 && grid.blk_mv_type[xy] == 0 {
                        let other = mvi!(grid.index(n_adj ^ 2, mbx + 1, mby - 1));
                        c = [
                            ((c[0] as i32 + other[0] as i32 + 1) >> 1) as i16,
                            ((c[1] as i32 + other[1] as i32 + 1) >> 1) as i16,
                        ];
                    }
                }
                if mbx == mbw - 1 {
                    if mbx > 0 && !is_intra_mb(grid, mbx - 1, mby - 1) {
                        c_valid = true;
                        let mut n_adj = 3usize;
                        let pos_c = grid.index(3, mbx - 1, mby - 1);
                        if grid.blk_mv_type[pos_c] != 0 && grid.blk_mv_type[xy] != 0 {
                            n_adj = n | 1;
                        }
                        c = mvi!(grid.index(n_adj, mbx - 1, mby - 1));
                        if grid.blk_mv_type[pos_c] != 0 && grid.blk_mv_type[xy] == 0 {
                            let other = mvi!(grid.index(1, mbx - 1, mby - 1));
                            c = [
                                ((c[0] as i32 + other[0] as i32 + 1) >> 1) as i16,
                                ((c[1] as i32 + other[1] as i32 + 1) >> 1) as i16,
                            ];
                        }
                    } else {
                        c_valid = false;
                    }
                }
            }
        }
    } else {
        b_valid = true;
        b = mvi!(grid.index(1, mbx, mby));
        c_valid = true;
        c = mvi!(grid.index(0, mbx, mby));
    }

    let total_valid = usize::from(a_valid) + usize::from(b_valid) + usize::from(c_valid);
    if mbx == 0 && !(n == 1 || n == 3) {
        a = [0, 0];
    }
    if (grid.slice_first_line && grid.blk_mv_type[xy] != 0) || (grid.slice_first_line && n & 2 == 0)
    {
        b = [0, 0];
        c = [0, 0];
    }

    let mut px = 0i32;
    let mut py = 0i32;
    if grid.blk_mv_type[xy] == 0 {
        if mbw == 1 {
            px = b[0] as i32;
            py = b[1] as i32;
        } else if total_valid >= 2 {
            px = inter::mid_pred(a[0] as i32, b[0] as i32, c[0] as i32);
            py = inter::mid_pred(a[1] as i32, b[1] as i32, c[1] as i32);
        } else if total_valid != 0 {
            if a_valid {
                px = a[0] as i32;
                py = a[1] as i32;
            } else if b_valid {
                px = b[0] as i32;
                py = b[1] as i32;
            } else {
                px = c[0] as i32;
                py = c[1] as i32;
            }
        }
    } else {
        let field_a = a_valid && (a[1] & 4) != 0;
        let field_b = b_valid && (b[1] & 4) != 0;
        let field_c = c_valid && (c[1] & 4) != 0;
        let num_opp = usize::from(field_a) + usize::from(field_b) + usize::from(field_c);
        let num_same = total_valid - num_opp;
        if total_valid == 3 {
            if num_same == 3 || num_opp == 3 {
                px = inter::mid_pred(a[0] as i32, b[0] as i32, c[0] as i32);
                py = inter::mid_pred(a[1] as i32, b[1] as i32, c[1] as i32);
            } else if num_same >= num_opp {
                px = if !field_a { a[0] as i32 } else { b[0] as i32 };
                py = if !field_a { a[1] as i32 } else { b[1] as i32 };
            } else {
                px = if field_a { a[0] as i32 } else { b[0] as i32 };
                py = if field_a { a[1] as i32 } else { b[1] as i32 };
            }
        } else if total_valid == 2 {
            if num_same >= num_opp {
                if !field_a && a_valid {
                    px = a[0] as i32;
                    py = a[1] as i32;
                } else if !field_b && b_valid {
                    px = b[0] as i32;
                    py = b[1] as i32;
                } else {
                    px = c[0] as i32;
                    py = c[1] as i32;
                }
            } else if field_a && a_valid {
                px = a[0] as i32;
                py = a[1] as i32;
            } else {
                px = b[0] as i32;
                py = b[1] as i32;
            }
        } else if total_valid == 1 {
            if a_valid {
                px = a[0] as i32;
                py = a[1] as i32;
            } else if b_valid {
                px = b[0] as i32;
                py = b[1] as i32;
            } else {
                px = c[0] as i32;
                py = c[1] as i32;
            }
        }
    }

    let r_x = header.range_x;
    let r_y = header.range_y;
    let mx = ((px + dmv_x + r_x) & ((r_x << 1) - 1)) - r_x;
    let my = ((py + dmv_y + r_y) & ((r_y << 1) - 1)) - r_y;
    let mvf = [mx as i16, my as i16];
    let mut store = |index: usize| {
        if dir == 0 {
            grid.mv[index] = mvf;
        } else {
            grid.mv_back[index] = mvf;
        }
    };
    store(xy);
    if mvn == 1 {
        for offset in [1usize, wrap, wrap + 1] {
            store(xy + offset);
        }
    } else if mvn == 2 {
        store(xy + 1);
    }
}

/// Luma motion compensation of one 8x8 block with frame or field MV.
#[allow(clippy::too_many_arguments)]
fn mc_luma_intfr(
    ref_frame: &Padded,
    dst: &mut [u8],
    dst_stride: usize,
    out_x: usize,
    out_y: usize,
    mbx: usize,
    mby: usize,
    n: usize,
    mv: [i16; 2],
    fieldmv: bool,
    rnd: bool,
) {
    let mut mx = mv[0] as i32;
    let mut my = mv[1] as i32;
    let width = ref_frame.width as i32;
    let half_height = (ref_frame.height >> 1) as i32;
    let qx = (mbx * 16) as i32 + (mx >> 2);
    let qy = (mby * 8) as i32 + (my >> 3);
    if qx < -17 {
        mx -= 4 * (qx + 17);
    } else if qx > width {
        mx -= 4 * (qx - width);
    }
    if qy < -18 {
        my -= 8 * (qy + 18);
    } else if qy > half_height + 1 {
        my -= 8 * (qy - half_height - 1);
    }
    let col_off = (n & 1) * 8;
    let row_off = if fieldmv {
        usize::from(n > 1)
    } else {
        (n & 2) * 4
    };
    let dst_x = out_x + col_off;
    let dst_y = out_y + row_off;
    let sx = mbx as i32 * 16 + (n & 1) as i32 * 8 + (mx >> 2);
    let mut sy = if fieldmv {
        mby as i32 * 16 + i32::from(n > 1) + (my >> 2)
    } else {
        mby as i32 * 16 + (n & 2) as i32 * 4 + (my >> 2)
    };
    sy = sy.clamp(-18 + (sy & 1), ref_frame.height as i32 + (sy & 1));
    let src_x = (sx.clamp(-17, width) + PAD as i32) as usize;
    let out_stride = if fieldmv { dst_stride * 2 } else { dst_stride };
    let start = dst_y * dst_stride + dst_x;
    // Field motion compensation walks every other frame row. The padded
    // reference is a woven frame, so the doubled stride has to start at the
    // physical row (sy + PAD): slice the plane first and give the filter a
    // row offset of 1. Adding PAD and then doubling the stride would count
    // the padding twice and read past the plane near the bottom edge.
    if fieldmv {
        let plane = if ref_frame.y_field.is_empty() {
            &ref_frame.y
        } else {
            &ref_frame.y_field
        };
        let base = (sy + PAD as i32 - 2) as usize * ref_frame.y_stride;
        dsp::mspel_mc8(
            &mut dst[start..],
            out_stride,
            &plane[base..],
            ref_frame.y_stride * 2,
            src_x,
            1,
            (mx & 3) as u8,
            (my & 3) as u8,
            i32::from(rnd),
        );
    } else {
        // A frame vector in an interlaced picture still samples the
        // reference through the reference decoder's field-aware edge
        // emulation: above and below the picture each field clamps to the
        // nearest row of its own parity. `y_field` carries that padding.
        let plane = if ref_frame.y_field.is_empty() {
            &ref_frame.y
        } else {
            &ref_frame.y_field
        };
        dsp::mspel_mc8(
            &mut dst[start..],
            out_stride,
            plane,
            ref_frame.y_stride,
            src_x,
            (sy + PAD as i32) as usize,
            (mx & 3) as u8,
            (my & 3) as u8,
            i32::from(rnd),
        );
    }
}

/// 4x4 chroma motion compensation of one sub-block of an interlaced frame.
#[allow(clippy::too_many_arguments)]
fn mc_chroma_intfr_block(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    out_x: usize,
    out_y: usize,
    mbx: usize,
    mby: usize,
    i: usize,
    mv: [i16; 2],
    fieldmv: bool,
    rnd: bool,
    uv_width: usize,
    height: usize,
) {
    let tx = mv[0] as i32;
    let uvmx = (tx + if tx & 3 == 3 { 1 } else { 0 }) >> 1;
    let ty = mv[1] as i32;
    let uvmy = if fieldmv {
        (ty >> 4) * 8 + S_RNDTBLFIELD[(ty & 0xF) as usize] as i32
    } else {
        (ty + if ty & 3 == 3 { 1 } else { 0 }) >> 1
    };
    let v_dist: usize = if fieldmv { 1 } else { 4 };
    let row_off: usize = if i & 2 != 0 { v_dist } else { 0 };
    let col_off = (i & 1) * 4;
    let uvsrc_x = mbx as i32 * 8 + col_off as i32 + (uvmx >> 2);
    let mut uvsrc_y = mby as i32 * 8 + row_off as i32 + (uvmy >> 2);
    let half = (height >> 1) as i32;
    uvsrc_y = uvsrc_y.clamp(-8 + (uvsrc_y & 1), half + (uvsrc_y & 1));
    let out_stride = dst_stride;
    let sx = (uvsrc_x.clamp(-8, uv_width as i32) + PAD as i32) as usize;
    let sy = (uvsrc_y + PAD as i32) as usize;
    let hmode = ((uvmx & 3) * 2) as usize;
    let vmode = ((uvmy & 3) * 2) as usize;
    let a = ((8 - hmode) * (8 - vmode)) as i32;
    let b = (hmode * (8 - vmode)) as i32;
    let c = ((8 - hmode) * vmode) as i32;
    let d = (hmode * vmode) as i32;
    let bias = if rnd { 32 - 4 } else { 32 };
    let dst_x = out_x + col_off;
    let dst_y = out_y + row_off;
    // Field chroma is interpolated on alternate frame rows; the padding is
    // part of the physical row, so it must not be doubled with the step.
    let step = if fieldmv { 2 } else { 1 };
    for row in 0..4 {
        for col in 0..4 {
            let s = &src[(sy + row * step) * src_stride + sx + col..];
            let value = (a * s[0] as i32
                + b * s[1] as i32
                + c * s[src_stride * step] as i32
                + d * s[src_stride * step + 1] as i32
                + bias)
                >> 6;
            dst[(dst_y + row * step) * out_stride + dst_x + col] = value.clamp(0, 255) as u8;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mc_chroma_intfr(
    ref_frame: &Padded,
    dst_u: &mut [u8],
    dst_v: &mut [u8],
    dst_stride: usize,
    out_x: usize,
    out_y: usize,
    mbx: usize,
    mby: usize,
    mvs: &[[i16; 2]; 4],
    fieldmv: bool,
    rnd: bool,
    height: usize,
) {
    // Chroma edge emulation of an interlaced reference also preserves the
    // row parity, for frame as well as field vectors.
    let (u_plane, v_plane) = if !ref_frame.u_field.is_empty() {
        (&ref_frame.u_field, &ref_frame.v_field)
    } else {
        (&ref_frame.u, &ref_frame.v)
    };
    for i in 0..4 {
        mc_chroma_intfr_block(
            u_plane,
            ref_frame.uv_stride,
            dst_u,
            dst_stride,
            out_x,
            out_y,
            mbx,
            mby,
            i,
            mvs[i],
            fieldmv,
            rnd,
            ref_frame.uv_width,
            height,
        );
        mc_chroma_intfr_block(
            v_plane,
            ref_frame.uv_stride,
            dst_v,
            dst_stride,
            out_x,
            out_y,
            mbx,
            mby,
            i,
            mvs[i],
            fieldmv,
            rnd,
            ref_frame.uv_width,
            height,
        );
    }
}

fn read_mode(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<usize> {
    if header.fourmvswitch {
        let table = &idata::vc1_intfr_4mv_mbmode[(header.mbmode_table & 3) as usize];
        vlc::decode(br, table)
    } else {
        let table = &idata::vc1_intfr_non4mv_mbmode[(header.mbmode_table & 3) as usize];
        vlc::decode(br, table)
    }
}

fn read_cbp_intfr(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<u32> {
    let table = &idata::vc1_icbpcy_p[(header.icbp_table & 7) as usize];
    Ok(1 + vlc::decode(br, table)? as u32)
}

fn read_two_mv_pattern(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<usize> {
    let table = &idata::vc1_2mv_block_pattern[(header.twomv_table & 3) as usize];
    vlc::decode(br, table)
}

fn read_four_mv_pattern(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<usize> {
    let table = &idata::vc1_4mv_block_pattern[(header.fourmv_table & 3) as usize];
    vlc::decode(br, table)
}

/// Chroma motion compensation of a frame vector in a frame-interlaced
/// picture: the reference clamps the source row to the nearest row of the
/// same parity (`-8 + (y & 1)`), unlike progressive pictures.
#[allow(clippy::too_many_arguments)]
fn mc_chroma_intfr_frame(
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
    let mut uvy = y as i32 + (uvmy >> 2);
    uvy = uvy.clamp(-8 + (uvy & 1), uv_height as i32 + (uvy & 1));
    let sx = ((x as i32 + (uvmx >> 2)).clamp(-8, uv_width as i32) + PAD as i32) as usize;
    let sy = (uvy + PAD as i32) as usize;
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

/// Chroma planes of an interlaced reference with parity-preserving edge
/// padding. A frame vector in a frame-interlaced picture still uses the
/// reference decoder's field-aware edge emulation.
fn chroma_planes(padded: &Padded) -> (&[u8], &[u8]) {
    if padded.u_field.is_empty() {
        (&padded.u, &padded.v)
    } else {
        (&padded.u_field, &padded.v_field)
    }
}

/// Decode a frame-interlaced P picture. The frame is decoded into full
/// macroblock rows and then cropped to the coded height.
pub fn decode_p_frame_intfr_slices_state(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    reference: &Planes,
    slices: &[crate::Slice],
    esc3: &mut Esc3,
) -> Result<IntfrFrame> {
    if header.picture_type != crate::PictureType::P {
        return Err(invalid("decode_p_frame_intfr on a non-P picture"));
    }
    intra::validate_planes(
        entry.coded_width as usize,
        entry.coded_height as usize,
        reference,
    )?;
    esc3.level_length = 0;
    let geom = crate::advanced::MbGeometry::new(entry.coded_width, entry.coded_height);
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    let uv_width = width / 2;
    let uv_height = height / 2;
    let mb_rows = geom.height;
    let work_height = mb_rows * 16;
    let work_uv_height = mb_rows * 8;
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
        y_field: pad_plane_parity(&reference.y, width, height, width),
        u_field: pad_plane_parity(&reference.u, uv_width, uv_height, uv_width),
        v_field: pad_plane_parity(&reference.v, uv_width, uv_height, uv_width),
    };
    let unescaped = crate::unescape(payload);
    let (u_ref, v_ref) = chroma_planes(&padded);
    let mut output_y = vec![0u8; width * work_height];
    let mut output_u = vec![0u8; uv_width * work_uv_height];
    let mut output_v = vec![0u8; uv_width * work_uv_height];

    let mut grid = MvGrid::new(geom.width, geom.height);
    let codingset = intra::ac_codingset(true, header.c_ac_table_index, header.pqindex);
    // For P pictures the intra table is selected by the C AC table index
    // (the Y index is only coded for I/BI pictures).
    let luma_intra_codingset = intra::ac_codingset(false, header.c_ac_table_index, header.pqindex);
    let mut state = intra::State::new(header, entry, width, height);
    state.set_field_interlaced(true);
    state.esc3_level_length = esc3.level_length;
    state.esc3_run_length = esc3.run_length;
    let mut intra_records: Vec<(usize, usize, [bool; 6], bool)> = Vec::new();
    let mut p_cbp = vec![0u32; geom.width * mb_rows];
    let mut p_intra = vec![0u8; geom.width * mb_rows];
    let mut p_ttblk = vec![0u32; geom.width * mb_rows];
    let mut p_fieldtx = vec![0u8; geom.width * mb_rows];
    let mut p_mv = vec![[[0i16; 2]; 4]; geom.width * mb_rows];
    let mut p_cmv = vec![[0i16; 2]; geom.width * mb_rows];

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

    for (start_row, end_row, data, bit_offset) in parts {
        let mut br = BitReader::new_at(data, bit_offset)?;
        state.esc3_level_length = 0;
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let trace = *TRACE.get_or_init(|| std::env::var("VC1_TRACE").is_ok());
        for mby in start_row..end_row {
            grid.slice_first_line = mby == start_row;
            state.set_slice_first_line(mby == start_row);
            for mbx in 0..geom.width {
                if trace {
                    eprintln!("TRACE MB {mbx},{mby} bit {}", br.bits_used());
                }
                let mb_pos = mby * geom.width + mbx;
                let mut mquant = header.pq as i32;
                let skipped = match header.skip.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geom.width),
                    None => false,
                };
                let mut block_cbp = 0u32;
                let mut block_tt = 0u32;
                let mut block_intra = 0u8;

                if skipped {
                    for n in 0..4 {
                        let index = grid.index(n, mbx, mby);
                        grid.blk_mv_type[index] = 0;
                        grid.intra[index] = 0;
                        grid.mv[index] = [0, 0];
                        grid.mv_back[index] = [0, 0];
                    }
                    grid.chroma_intra[mb_pos] = 0;
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 1, 0);
                    let mv = grid.mv[grid.index(0, mbx, mby)];
                    for n in 0..4 {
                        mc_luma_intfr(
                            &padded,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            mv,
                            false,
                            header.rnd,
                        );
                    }
                    let uvmx = (mv[0] as i32 + if mv[0] as i32 & 3 == 3 { 1 } else { 0 }) >> 1;
                    let uvmy = (mv[1] as i32 + if mv[1] as i32 & 3 == 3 { 1 } else { 0 }) >> 1;
                    mc_chroma_intfr_frame(
                        u_ref,
                        padded.uv_stride,
                        &mut output_u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        padded.uv_width,
                        padded.uv_height,
                    );
                    mc_chroma_intfr_frame(
                        v_ref,
                        padded.uv_stride,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        padded.uv_width,
                        padded.uv_height,
                    );
                    grid.chroma_intra[mb_pos] = 0;
                    for n in 0..4 {
                        p_mv[mb_pos][n] = mv;
                    }
                    p_cmv[mb_pos] = [mv[0] / 2, mv[1] / 2];
                    p_cbp[mb_pos] = 0;
                    p_intra[mb_pos] = 0;
                    p_ttblk[mb_pos] = 0;
                    p_fieldtx[mb_pos] = 0;
                    state.set_qscale(mbx, mby, 0);
                    continue;
                }

                let index = read_mode(&mut br, header)?;
                let (mode, mode_fieldtx, diff_present, coeffs_present) =
                    mode_table(header.fourmvswitch, index);
                if trace {
                    eprintln!(
                        "MODE {mbx},{mby} idx {index} fieldtx {mode_fieldtx} diff {diff_present} coeffs {coeffs_present} bit {}",
                        br.bits_used()
                    );
                }
                let mut fieldtx = mode_fieldtx;
                for n in 0..4 {
                    let block = grid.index(n, mbx, mby);
                    grid.blk_mv_type[block] =
                        u8::from(matches!(mode, Mode::TwoMvField | Mode::FourMvField));
                }

                if mode == Mode::Intra {
                    fieldtx = br.read_bool()?;
                    grid.chroma_intra[mb_pos] = 1;
                    for n in 0..4 {
                        let block = grid.index(n, mbx, mby);
                        grid.intra[block] = 1;
                        grid.mv[block] = [0, 0];
                        grid.mv_back[block] = [0, 0];
                    }
                    let mb_has_coeffs = br.read_bool()?;
                    let cbp = if mb_has_coeffs {
                        read_cbp_intfr(&mut br, header)?
                    } else {
                        0
                    };
                    let ac_pred = br.read_bool()?;
                    mquant = intra::get_mquant(&mut br, header, entry, mbx, mby, geom)?;
                    state.set_ac_pred(ac_pred);
                    state.set_fieldtx(fieldtx);
                    state.set_qscale(mbx, mby, mquant as i16);
                    state.set_y_dc_scale(mquant.abs());
                    let mut flags = [true; 6];
                    for i in 0..6usize {
                        flags[i] = true;
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        let (plane, n) = match i {
                            0..=3 => (intra::Plane::Luma, i),
                            4 => (intra::Plane::U, 4),
                            _ => (intra::Plane::V, 4),
                        };
                        inter::set_block_avail(&mut state, &grid, mbx, mby, i);
                        let table = if i < 4 {
                            luma_intra_codingset
                        } else {
                            codingset
                        };
                        state.decode_block(&mut br, plane, mbx, mby, n, coded, mquant, table)?;
                        if trace {
                            eprintln!(
                                "IBLK {mbx},{mby} i {i} val {} bit {}",
                                u8::from(coded),
                                br.bits_used()
                            );
                        }
                    }
                    intra_records.push((mbx, mby, flags, fieldtx));
                    block_cbp = 0x00FF_FFFF;
                    block_intra = 0x3F;
                    p_cbp[mb_pos] = block_cbp;
                    p_intra[mb_pos] = block_intra;
                    p_ttblk[mb_pos] = 0;
                    p_fieldtx[mb_pos] = u8::from(fieldtx);
                    for n in 0..4 {
                        p_mv[mb_pos][n] = [0, 0];
                    }
                    p_cmv[mb_pos] = [0, 0];
                    continue;
                }

                let cbp = if coeffs_present {
                    read_cbp_intfr(&mut br, header)?
                } else {
                    0
                };
                if trace {
                    eprintln!("CBP {mbx},{mby} = {cbp} bit {}", br.bits_used());
                }
                let fieldmv = matches!(mode, Mode::TwoMvField | Mode::FourMvField);
                let mut mvs = [[0i16; 2]; 4];
                match mode {
                    Mode::FourMv | Mode::FourMvField => {
                        let pattern = read_four_mv_pattern(&mut br, header)?;
                        for n in 0..4 {
                            let (mut dmv_x, mut dmv_y) = (0, 0);
                            if pattern & (8 >> n) != 0 {
                                let (x, y, _) = decode_mvdata(&mut br, header)?;
                                dmv_x = x;
                                dmv_y = y;
                            }
                            pred_mv_intfr(&mut grid, header, mbx, mby, n, dmv_x, dmv_y, 0, 0);
                            mvs[n] = grid.mv[grid.index(n, mbx, mby)];
                            mc_luma_intfr(
                                &padded,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                mvs[n],
                                fieldmv,
                                header.rnd,
                            );
                        }
                    }
                    Mode::TwoMvField => {
                        let pattern = read_two_mv_pattern(&mut br, header)?;
                        if trace {
                            eprintln!("PAT {mbx},{mby} = {pattern} bit {}", br.bits_used());
                        }
                        for pair in 0..2 {
                            let mut dmv_x = 0;
                            let mut dmv_y = 0;
                            if pattern & (2 >> pair) != 0 {
                                let (x, y, _) = decode_mvdata(&mut br, header)?;
                                dmv_x = x;
                                dmv_y = y;
                            }
                            let n = pair * 2;
                            if trace {
                                eprintln!(
                                    "MVD {mbx},{mby} pair {pair} d {dmv_x},{dmv_y} bit {}",
                                    br.bits_used()
                                );
                            }
                            pred_mv_intfr(&mut grid, header, mbx, mby, n, dmv_x, dmv_y, 2, 0);
                            if trace {
                                eprintln!("PRED {mbx},{mby} pair {pair} bit {}", br.bits_used());
                            }
                            let mv = grid.mv[grid.index(n, mbx, mby)];
                            mvs[n] = mv;
                            mvs[n + 1] = mv;
                            mc_luma_intfr(
                                &padded,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                mv,
                                fieldmv,
                                header.rnd,
                            );
                            mc_luma_intfr(
                                &padded,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n + 1,
                                mv,
                                fieldmv,
                                header.rnd,
                            );
                        }
                    }
                    _ => {
                        let mut dmv_x = 0;
                        let mut dmv_y = 0;
                        if diff_present {
                            let (x, y, _) = decode_mvdata(&mut br, header)?;
                            dmv_x = x;
                            dmv_y = y;
                        }
                        pred_mv_intfr(&mut grid, header, mbx, mby, 0, dmv_x, dmv_y, 1, 0);
                        let mv = grid.mv[grid.index(0, mbx, mby)];
                        mvs = [mv; 4];
                        for n in 0..4 {
                            mc_luma_intfr(
                                &padded,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                mv,
                                false,
                                header.rnd,
                            );
                        }
                    }
                }
                if fieldmv || mode != Mode::OneMv {
                    mc_chroma_intfr(
                        &padded,
                        &mut output_u,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        mbx,
                        mby,
                        &mvs,
                        fieldmv,
                        header.rnd,
                        height,
                    );
                } else {
                    let mx = mvs[0][0] as i32;
                    let my = mvs[0][1] as i32;
                    let uvmx = (mx + if mx & 3 == 3 { 1 } else { 0 }) >> 1;
                    let uvmy = (my + if my & 3 == 3 { 1 } else { 0 }) >> 1;
                    mc_chroma_intfr_frame(
                        u_ref,
                        padded.uv_stride,
                        &mut output_u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        padded.uv_width,
                        padded.uv_height,
                    );
                    mc_chroma_intfr_frame(
                        v_ref,
                        padded.uv_stride,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        padded.uv_width,
                        padded.uv_height,
                    );
                }
                // Same chroma plane layout: v starts after u in the work buffer.
                for n in 0..4 {
                    let block = grid.index(n, mbx, mby);
                    grid.intra[block] = 0;
                }
                grid.chroma_intra[mb_pos] = 0;
                if cbp != 0 {
                    mquant = intra::get_mquant(&mut br, header, entry, mbx, mby, geom)?;
                }
                state.set_qscale(mbx, mby, mquant as i16);
                let mut ttmb = header.ttfrm as i32;
                if !header.ttmbf && cbp != 0 {
                    ttmb = vlc::decode(&mut br, &crate::interdata::vc1_ttmb[header.tt_index()])?
                        as i32;
                }
                let mut first_block = true;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let (row, col, stride, plane_stride) = if i < 4 {
                        (
                            mby * 16 + if fieldtx { i >> 1 } else { (i >> 1) * 8 },
                            mbx * 16 + (i & 1) * 8,
                            if fieldtx { width * 2 } else { width },
                            width,
                        )
                    } else {
                        (mby * 8, mbx * 8, uv_width, uv_width)
                    };
                    let start = row * plane_stride + col;
                    let (pat, tt_value) = if i < 4 {
                        crate::inter::decode_inter_block(
                            &mut br,
                            false,
                            true,
                            header,
                            &mut state.esc3_level_length,
                            &mut state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output_y[start..],
                            stride,
                            header.tt_index(),
                        )?
                    } else if i == 4 {
                        crate::inter::decode_inter_block(
                            &mut br,
                            false,
                            true,
                            header,
                            &mut state.esc3_level_length,
                            &mut state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output_u[start..],
                            stride,
                            header.tt_index(),
                        )?
                    } else {
                        crate::inter::decode_inter_block(
                            &mut br,
                            false,
                            true,
                            header,
                            &mut state.esc3_level_length,
                            &mut state.esc3_run_length,
                            mquant,
                            codingset,
                            ttmb,
                            first_block,
                            &mut output_v[start..],
                            stride,
                            header.tt_index(),
                        )?
                    };
                    if trace {
                        eprintln!("EBLK {mbx},{mby} i {i} pat {pat} bit {}", br.bits_used());
                    }
                    block_cbp |= pat << (i * 4);
                    block_tt |= u32::from(tt_value) << (i * 4);
                    if !header.ttmbf && ttmb < 8 {
                        ttmb = -1;
                    }
                    first_block = false;
                }
                p_mv[mb_pos] = mvs;
                p_cmv[mb_pos] = mvs[0];
                p_cbp[mb_pos] = block_cbp;
                p_intra[mb_pos] = block_intra;
                p_ttblk[mb_pos] = block_tt;
                p_fieldtx[mb_pos] = u8::from(fieldtx);
            }
        }
    }
    for (mbx, mby, flags, fieldtx) in intra_records {
        let stride = if fieldtx { width * 2 } else { width };
        for n in 0..4usize {
            if !flags[n] {
                continue;
            }
            let block = state.block(intra::Plane::Luma, mbx, mby, n);
            let row = mby * 16 + if fieldtx { n >> 1 } else { (n >> 1) * 8 };
            let col = mbx * 16 + (n & 1) * 8;
            put_block_strided(&block, &mut output_y, stride, row * width + col);
        }
        if flags[4] {
            let block = state.block(intra::Plane::U, mbx, mby, 4);
            put_block_uv(&block, &mut output_u, uv_width, mbx * 8, mby * 8);
        }
        if flags[5] {
            let block = state.block(intra::Plane::V, mbx, mby, 4);
            put_block_uv(&block, &mut output_v, uv_width, mbx * 8, mby * 8);
        }
    }

    esc3.level_length = state.esc3_level_length;
    esc3.run_length = state.esc3_run_length;
    if entry.loop_filter {
        // Filter the full macroblock grid, like the reference, which keeps
        // the reconstructed rows of a partial last macroblock row.
        p_intfr_loop_filter_frame(
            &mut output_y,
            &mut output_u,
            &mut output_v,
            width,
            uv_width,
            geom.width,
            geom.height,
            header.pq as i32,
            &p_fieldtx,
            &p_ttblk,
        );
    }
    let mut planes = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; uv_width * uv_height],
        v: vec![0u8; uv_width * uv_height],
    };
    planes.y.copy_from_slice(&output_y[..width * height]);
    planes.u.copy_from_slice(&output_u[..uv_width * uv_height]);
    planes.v.copy_from_slice(&output_v[..uv_width * uv_height]);
    Ok(IntfrFrame {
        planes,
        mbw: geom.width,
        mbh: geom.height,
        mv_back: grid.mv.clone(),
        mv_back_stride: grid.stride(),
        mv_f: grid.blk_mv_type.clone(),
        fieldtx: p_fieldtx,
        ttblk: p_ttblk,
        cbp: p_cbp,
        is_intra: p_intra,
    })
}

/// Write one decoded intra block with an arbitrary destination stride.
fn put_block_strided(block: &[i16; 64], dst: &mut [u8], stride: usize, start: usize) {
    for row in 0..8 {
        for col in 0..8 {
            let value = block[row * 8 + col] as i32 + 128;
            dst[start + row * stride + col] = value.clamp(0, 255) as u8;
        }
    }
}

fn put_block_uv(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    for row in 0..8 {
        for col in 0..8 {
            let value = block[row * 8 + col] as i32 + 128;
            dst[(y + row) * stride + x + col] = value.clamp(0, 255) as u8;
        }
    }
}

/// A decoded frame-interlaced picture plus the per-macroblock metadata the
/// in-loop filter and the direct mode of following B pictures need.
#[derive(Clone, Debug)]
pub struct IntfrFrame {
    pub planes: Planes,
    pub mbw: usize,
    pub mbh: usize,
    /// Backward-list motion of the last coded picture, indexed like `MvGrid`.
    pub mv_back: Vec<[i16; 2]>,
    pub mv_back_stride: usize,
    /// Per-block field/frame motion-vector flags, like `MvGrid::blk_mv_type`.
    pub mv_f: Vec<u8>,
    pub fieldtx: Vec<u8>,
    pub ttblk: Vec<u32>,
    pub cbp: Vec<u32>,
    pub is_intra: Vec<u8>,
}

fn scale_mv_intfr(value: i32, bfraction: i32, inv: bool) -> i32 {
    let mut n = bfraction;
    if inv {
        n -= 256;
    }
    (value * n + 128) >> 8
}

fn decode012_intfr(br: &mut BitReader) -> Result<u8> {
    if !br.read_bool()? {
        Ok(0)
    } else {
        Ok(br.read(1)? as u8 + 1)
    }
}

fn luma_origin(ox: usize, oy: usize, n: usize, fieldmv: bool) -> (usize, usize) {
    let col = ox + (n & 1) * 8;
    let row = oy
        + if fieldmv {
            usize::from(n > 1)
        } else {
            (n & 2) * 4
        };
    (col, row)
}

fn read_b_mode(br: &mut BitReader, header: &AdvancedFrameHeader) -> Result<usize> {
    let table = &idata::vc1_intfr_non4mv_mbmode[(header.mbmode_table & 3) as usize];
    vlc::decode(br, table)
}

const B_BACKWARD: u8 = 0;
const B_FORWARD: u8 = 1;
const B_INTERPOLATED: u8 = 2;

fn padded_from(reference: &Planes, width: usize, height: usize) -> Padded {
    let uv_width = width / 2;
    let uv_height = height / 2;
    Padded {
        y: pad_plane(&reference.y, width, height, width),
        u: pad_plane(&reference.u, uv_width, uv_height, uv_width),
        v: pad_plane(&reference.v, uv_width, uv_height, uv_width),
        y_stride: width + PAD * 2,
        uv_stride: uv_width + PAD * 2,
        width,
        height,
        uv_width,
        uv_height,
        y_field: pad_plane_parity(&reference.y, width, height, width),
        u_field: pad_plane_parity(&reference.u, uv_width, uv_height, uv_width),
        v_field: pad_plane_parity(&reference.v, uv_width, uv_height, uv_width),
    }
}

fn avg_into_at(
    dst: &mut [u8],
    stride: usize,
    base: usize,
    tmp: &[u8],
    tmp_stride: usize,
    tmp_base: usize,
    width: usize,
    height: usize,
    round: bool,
) {
    let bias = u32::from(round);
    for row in 0..height {
        for col in 0..width {
            let index = base + row * stride + col;
            let src = tmp_base + row * tmp_stride + col;
            dst[index] = ((dst[index] as u32 + tmp[src] as u32 + bias) >> 1) as u8;
        }
    }
}

fn mc_luma_avg(
    reference: &Padded,
    dst: &mut [u8],
    stride: usize,
    ox: usize,
    oy: usize,
    mbx: usize,
    mby: usize,
    n: usize,
    mv: [i16; 2],
    fieldmv: bool,
    rnd: bool,
    round: bool,
) {
    let mut tmp = [0u8; 16 * 16];
    mc_luma_intfr(reference, &mut tmp, 16, 0, 0, mbx, mby, n, mv, fieldmv, rnd);
    let (col, row) = luma_origin(0, 0, n, fieldmv);
    // Field motion compensation writes every other output row, so the
    // temporary buffer is stepped the same way.
    let tmp_stride = if fieldmv { 32 } else { 16 };
    // Field motion compensation writes every other output row as well, so the
    // destination is stepped two rows per output row like the put path.
    let out_stride = if fieldmv { stride * 2 } else { stride };
    avg_into_at(
        dst,
        out_stride,
        (oy + row) * stride + ox + col,
        &tmp,
        tmp_stride,
        row * 16 + col,
        8,
        8,
        round,
    );
}

fn mc_chroma_avg(
    reference: &Padded,
    dst_u: &mut [u8],
    dst_v: &mut [u8],
    stride: usize,
    ox: usize,
    oy: usize,
    mbx: usize,
    mby: usize,
    mvs: &[[i16; 2]; 4],
    fieldmv: bool,
    rnd: bool,
    height: usize,
    round: bool,
) {
    let mut tu = [0u8; 64];
    let mut tv = [0u8; 64];
    mc_chroma_intfr(
        reference, &mut tu, &mut tv, 8, 0, 0, mbx, mby, mvs, fieldmv, rnd, height,
    );
    let v_dist = if fieldmv { 1 } else { 4 };
    let step = if fieldmv { 2 } else { 1 };
    for i in 0..4 {
        let col = (i & 1) * 4;
        let row = if i & 2 != 0 { v_dist } else { 0 };
        let base = (oy + row) * stride + ox + col;
        let bias = u32::from(round);
        for r in 0..4 {
            for c in 0..4 {
                let index = base + r * step * stride + c;
                let src = (row + r * step) * 8 + col + c;
                dst_u[index] = ((dst_u[index] as u32 + tu[src] as u32 + bias) >> 1) as u8;
                dst_v[index] = ((dst_v[index] as u32 + tv[src] as u32 + bias) >> 1) as u8;
            }
        }
    }
}

/// Decode a frame-interlaced B picture. `last` is the previous anchor and
/// `next` the following one; `next_mv` is that anchor's backward motion grid
/// used by direct macroblocks.
#[allow(clippy::too_many_arguments)]
pub fn decode_b_frame_intfr_slices_state(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    last: &Planes,
    next: &Planes,
    next_mv: &[[i16; 2]],
    next_stride: usize,
    slices: &[crate::Slice],
    esc3: &mut Esc3,
) -> Result<IntfrFrame> {
    if header.picture_type != crate::PictureType::B {
        return Err(invalid("decode_b_frame_intfr on a non-B picture"));
    }
    intra::validate_planes(
        entry.coded_width as usize,
        entry.coded_height as usize,
        last,
    )?;
    intra::validate_planes(
        entry.coded_width as usize,
        entry.coded_height as usize,
        next,
    )?;
    esc3.level_length = 0;
    let geom = crate::advanced::MbGeometry::new(entry.coded_width, entry.coded_height);
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    let uv_width = width / 2;
    let uv_height = height / 2;
    let mb_rows = geom.height;
    let work_height = mb_rows * 16;
    let work_uv_height = mb_rows * 8;
    let padded_last = padded_from(last, width, height);
    let padded_next = padded_from(next, width, height);
    let (u_last, v_last) = chroma_planes(&padded_last);
    let unescaped = crate::unescape(payload);
    let mut output_y = vec![0u8; width * work_height];
    let mut output_u = vec![0u8; uv_width * work_uv_height];
    let mut output_v = vec![0u8; uv_width * work_uv_height];

    let mut grid = MvGrid::new(geom.width, geom.height);
    let codingset = intra::ac_codingset(true, header.c_ac_table_index, header.pqindex);
    let luma_intra_codingset = intra::ac_codingset(false, header.c_ac_table_index, header.pqindex);
    let mut state = intra::State::new(header, entry, width, height);
    state.set_field_interlaced(true);
    state.esc3_level_length = esc3.level_length;
    state.esc3_run_length = esc3.run_length;
    let mut intra_records: Vec<(usize, usize, [bool; 6], bool)> = Vec::new();
    let mut p_cbp = vec![0u32; geom.width * mb_rows];
    let mut p_intra = vec![0u8; geom.width * mb_rows];
    let mut p_ttblk = vec![0u32; geom.width * mb_rows];
    let mut p_fieldtx = vec![0u8; geom.width * mb_rows];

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

    for (start_row, end_row, data, bit_offset) in parts {
        let mut br = BitReader::new_at(data, bit_offset)?;
        state.esc3_level_length = 0;
        for mby in start_row..end_row {
            grid.slice_first_line = mby == start_row;
            state.set_slice_first_line(mby == start_row);
            for mbx in 0..geom.width {
                let mb_pos = mby * geom.width + mbx;
                let mut mquant = header.pq as i32;
                let skipped = match header.skip.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geom.width),
                    None => false,
                };
                let idx = if skipped {
                    0
                } else {
                    read_b_mode(&mut br, header)?
                };
                let (mode, mode_fieldtx, diff_present, coeffs_present) = mode_table(false, idx);
                let fieldmv = matches!(mode, Mode::TwoMvField);
                if !skipped {
                    for n in 0..4 {
                        let block = grid.index(n, mbx, mby);
                        grid.blk_mv_type[block] = u8::from(fieldmv);
                    }
                }
                let mut block_cbp = 0u32;
                let mut block_tt = 0u32;
                let mut block_intra = 0u8;
                let mut fieldtx = mode_fieldtx;

                if mode == Mode::Intra {
                    fieldtx = br.read_bool()?;
                    grid.chroma_intra[mb_pos] = 1;
                    for n in 0..4 {
                        let block = grid.index(n, mbx, mby);
                        grid.intra[block] = 1;
                        grid.mv[block] = [0, 0];
                        grid.mv_back[block] = [0, 0];
                    }
                    let mb_has_coeffs = br.read_bool()?;
                    let cbp = if mb_has_coeffs {
                        read_cbp_intfr(&mut br, header)?
                    } else {
                        0
                    };
                    let ac_pred = br.read_bool()?;
                    mquant = intra::get_mquant(&mut br, header, entry, mbx, mby, geom)?;
                    state.set_ac_pred(ac_pred);
                    state.set_fieldtx(fieldtx);
                    state.set_qscale(mbx, mby, mquant as i16);
                    state.set_y_dc_scale(mquant.abs());
                    let mut flags = [true; 6];
                    for i in 0..6usize {
                        flags[i] = true;
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        let (plane, n) = match i {
                            0..=3 => (intra::Plane::Luma, i),
                            4 => (intra::Plane::U, 4),
                            _ => (intra::Plane::V, 4),
                        };
                        inter::set_block_avail(&mut state, &grid, mbx, mby, i);
                        let table = if i < 4 {
                            luma_intra_codingset
                        } else {
                            codingset
                        };
                        state.decode_block(&mut br, plane, mbx, mby, n, coded, mquant, table)?;
                    }
                    intra_records.push((mbx, mby, flags, fieldtx));
                    block_cbp = 0x00FF_FFFF;
                    block_intra = 0x3F;
                    p_cbp[mb_pos] = block_cbp;
                    p_intra[mb_pos] = block_intra;
                    p_ttblk[mb_pos] = 0;
                    p_fieldtx[mb_pos] = u8::from(fieldtx);
                    continue;
                }

                let twomv = fieldmv;
                let direct = match header.direct.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, geom.width),
                    None => false,
                };
                let mut bmvtype = B_BACKWARD;
                let mut mvsw = false;
                if !direct {
                    let value = decode012_intfr(&mut br)?;
                    bmvtype = match value {
                        0 => {
                            if header.bfraction >= 128 {
                                B_BACKWARD
                            } else {
                                B_FORWARD
                            }
                        }
                        1 => {
                            if header.bfraction >= 128 {
                                B_FORWARD
                            } else {
                                B_BACKWARD
                            }
                        }
                        _ => B_INTERPOLATED,
                    };
                    if twomv && bmvtype != B_INTERPOLATED {
                        mvsw = br.read_bool()?;
                    }
                }

                if skipped {
                    for n in 0..4 {
                        let block = grid.index(n, mbx, mby);
                        grid.intra[block] = 0;
                        grid.blk_mv_type[block] = 0;
                        grid.mv[block] = [0, 0];
                        grid.mv_back[block] = [0, 0];
                    }
                    grid.chroma_intra[mb_pos] = 0;
                    if direct {
                        let source = next_mv
                            .get(grid.index(0, mbx, mby))
                            .copied()
                            .unwrap_or([0, 0]);
                        let forward = [
                            scale_mv_intfr(source[0] as i32, header.bfraction, false) as i16,
                            scale_mv_intfr(source[1] as i32, header.bfraction, false) as i16,
                        ];
                        let backward = [
                            scale_mv_intfr(source[0] as i32, header.bfraction, true) as i16,
                            scale_mv_intfr(source[1] as i32, header.bfraction, true) as i16,
                        ];
                        for n in 0..4 {
                            let block = grid.index(n, mbx, mby);
                            grid.mv[block] = forward;
                            grid.mv_back[block] = backward;
                        }
                    }
                    let mut dir = B_FORWARD;
                    if !direct {
                        if bmvtype == B_INTERPOLATED {
                            pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 1, 0);
                            pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 1, 1);
                        } else {
                            dir = bmvtype;
                            let d = usize::from(dir == B_BACKWARD);
                            pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 1, d);
                            if mvsw {
                                for i in 0..2 {
                                    let index0 = grid.index(i, mbx, mby);
                                    let index2 = grid.index(i + 2, mbx, mby);
                                    if d == 0 {
                                        grid.mv[index2] = grid.mv[index0];
                                        grid.mv_back[index0] = grid.mv_back[index2];
                                    } else {
                                        grid.mv_back[index2] = grid.mv_back[index0];
                                        grid.mv[index0] = grid.mv[index2];
                                    }
                                }
                            } else {
                                for n in 0..4 {
                                    let indexn = grid.index(n, mbx, mby);
                                    grid.blk_mv_type[indexn] = 1;
                                }
                                pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 2, 1 - d);
                                for i in 0..2 {
                                    let index0 = grid.index(i, mbx, mby);
                                    let index2 = grid.index(i + 2, mbx, mby);
                                    if d == 0 {
                                        grid.mv_back[index2] = grid.mv_back[index0];
                                    } else {
                                        grid.mv[index2] = grid.mv[index0];
                                    }
                                }
                            }
                        }
                    }
                    let fwd = grid.mv[grid.index(0, mbx, mby)];
                    let dir_index = if dir == B_BACKWARD { 1 } else { 0 };
                    let mv = if dir_index == 0 {
                        fwd
                    } else {
                        grid.mv_back[grid.index(0, mbx, mby)]
                    };
                    let reference = if dir_index == 0 {
                        &padded_last
                    } else {
                        &padded_next
                    };
                    for n in 0..4 {
                        mc_luma_intfr(
                            reference,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            mv,
                            false,
                            header.rnd,
                        );
                    }
                    let uvmx = (mv[0] as i32 + if mv[0] as i32 & 3 == 3 { 1 } else { 0 }) >> 1;
                    let uvmy = (mv[1] as i32 + if mv[1] as i32 & 3 == 3 { 1 } else { 0 }) >> 1;
                    let (u_dir, v_dir) = chroma_planes(reference);
                    mc_chroma_intfr_frame(
                        u_dir,
                        reference.uv_stride,
                        &mut output_u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        reference.uv_width,
                        reference.uv_height,
                    );
                    mc_chroma_intfr_frame(
                        v_dir,
                        reference.uv_stride,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvmx,
                        uvmy,
                        header.rnd,
                        reference.uv_width,
                        reference.uv_height,
                    );
                    if direct || bmvtype == B_INTERPOLATED {
                        let other = if dir_index == 0 {
                            &padded_next
                        } else {
                            &padded_last
                        };
                        let bmv = grid.mv_back[grid.index(0, mbx, mby)];
                        for n in 0..4 {
                            mc_luma_avg(
                                other,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                bmv,
                                false,
                                header.rnd,
                                true,
                            );
                        }
                        let mvs = [bmv; 4];
                        mc_chroma_avg(
                            other,
                            &mut output_u,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            &mvs,
                            false,
                            header.rnd,
                            height,
                            true,
                        );
                    }
                    p_cbp[mb_pos] = 0;
                    p_intra[mb_pos] = 0;
                    p_ttblk[mb_pos] = 0;
                    p_fieldtx[mb_pos] = 0;
                    state.set_qscale(mbx, mby, 0);
                    continue;
                }

                let cbp = if coeffs_present {
                    read_cbp_intfr(&mut br, header)?
                } else {
                    0
                };
                // Motion vectors of both lists, one entry per luma block.
                let mut mv0 = [[0i16; 2]; 4];
                let mut mv1 = [[0i16; 2]; 4];
                let mut mvbp = 0usize;
                if !direct {
                    if bmvtype == B_INTERPOLATED && twomv {
                        mvbp = read_four_mv_pattern(&mut br, header)?;
                    } else if bmvtype == B_INTERPOLATED || twomv {
                        mvbp = read_two_mv_pattern(&mut br, header)?;
                    }
                }
                for n in 0..4 {
                    let block = grid.index(n, mbx, mby);
                    grid.intra[block] = 0;
                    grid.mv[block] = [0, 0];
                    grid.mv_back[block] = [0, 0];
                }
                grid.chroma_intra[mb_pos] = 0;

                if direct {
                    if twomv {
                        for pair in 0..2 {
                            let base = grid.index(pair * 2, mbx, mby);
                            let source = next_mv.get(base).copied().unwrap_or([0, 0]);
                            let _ = next_stride;
                            for k in 0..2 {
                                let n = pair * 2 + k;
                                let block = grid.index(n, mbx, mby);
                                grid.mv[block] = [
                                    scale_mv_intfr(source[0] as i32, header.bfraction, false)
                                        as i16,
                                    scale_mv_intfr(source[1] as i32, header.bfraction, false)
                                        as i16,
                                ];
                                grid.mv_back[block] = [
                                    scale_mv_intfr(source[0] as i32, header.bfraction, true) as i16,
                                    scale_mv_intfr(source[1] as i32, header.bfraction, true) as i16,
                                ];
                                mv0[n] = grid.mv[block];
                                mv1[n] = grid.mv_back[block];
                            }
                        }
                        for n in 0..4 {
                            mc_luma_intfr(
                                &padded_last,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                mv0[n],
                                true,
                                header.rnd,
                            );
                            mc_luma_avg(
                                &padded_next,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                mv1[n],
                                true,
                                header.rnd,
                                true,
                            );
                        }
                        mc_chroma_intfr(
                            &padded_last,
                            &mut output_u,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            &mv0,
                            true,
                            header.rnd,
                            height,
                        );
                        mc_chroma_avg(
                            &padded_next,
                            &mut output_u,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            &mv1,
                            true,
                            header.rnd,
                            height,
                            true,
                        );
                    } else {
                        let source = next_mv
                            .get(grid.index(0, mbx, mby))
                            .copied()
                            .unwrap_or([0, 0]);
                        let forward = [
                            scale_mv_intfr(source[0] as i32, header.bfraction, false) as i16,
                            scale_mv_intfr(source[1] as i32, header.bfraction, false) as i16,
                        ];
                        let backward = [
                            scale_mv_intfr(source[0] as i32, header.bfraction, true) as i16,
                            scale_mv_intfr(source[1] as i32, header.bfraction, true) as i16,
                        ];
                        for n in 0..4 {
                            let block = grid.index(n, mbx, mby);
                            grid.mv[block] = forward;
                            grid.mv_back[block] = backward;
                            mv0[n] = forward;
                            mv1[n] = backward;
                        }
                        for n in 0..4 {
                            mc_luma_intfr(
                                &padded_last,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                forward,
                                false,
                                header.rnd,
                            );
                            mc_luma_avg(
                                &padded_next,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                n,
                                backward,
                                false,
                                header.rnd,
                                true,
                            );
                        }
                        let fuv = chroma_mv(forward);
                        let buv = chroma_mv(backward);
                        mc_chroma_intfr_frame(
                            u_last,
                            padded_last.uv_stride,
                            &mut output_u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            fuv.0,
                            fuv.1,
                            header.rnd,
                            padded_last.uv_width,
                            padded_last.uv_height,
                        );
                        mc_chroma_intfr_frame(
                            v_last,
                            padded_last.uv_stride,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            fuv.0,
                            fuv.1,
                            header.rnd,
                            padded_last.uv_width,
                            padded_last.uv_height,
                        );
                        let mvs = [backward; 4];
                        mc_chroma_avg(
                            &padded_next,
                            &mut output_u,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            &mvs,
                            false,
                            header.rnd,
                            height,
                            true,
                        );
                        let _ = buv;
                    }
                } else if bmvtype == B_INTERPOLATED && twomv {
                    for i in 0..4 {
                        let dir = i & 1;
                        let mut dmv_x = 0;
                        let mut dmv_y = 0;
                        if mvbp & (8 >> i) != 0 {
                            let (x, y, _) = decode_mvdata(&mut br, header)?;
                            dmv_x = x;
                            dmv_y = y;
                        }
                        let j = if i > 1 { 2 } else { 0 };
                        pred_mv_intfr(&mut grid, header, mbx, mby, j, dmv_x, dmv_y, 2, dir);
                        let mv = if dir == 0 {
                            grid.mv[grid.index(j, mbx, mby)]
                        } else {
                            grid.mv_back[grid.index(j, mbx, mby)]
                        };
                        // The forward pass overwrites the prediction; the
                        // backward pass averages with it, like the reference's
                        // `avg` flag on the second direction.
                        if dir == 0 {
                            mc_luma_intfr(
                                &padded_last,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                j,
                                mv,
                                true,
                                header.rnd,
                            );
                            mc_luma_intfr(
                                &padded_last,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                j + 1,
                                mv,
                                true,
                                header.rnd,
                            );
                        } else {
                            mc_luma_avg(
                                &padded_next,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                j,
                                mv,
                                true,
                                header.rnd,
                                true,
                            );
                            mc_luma_avg(
                                &padded_next,
                                &mut output_y,
                                width,
                                mbx * 16,
                                mby * 16,
                                mbx,
                                mby,
                                j + 1,
                                mv,
                                true,
                                header.rnd,
                                true,
                            );
                        }
                        if dir == 0 {
                            mv0[j] = mv;
                            mv0[j + 1] = mv;
                        } else {
                            mv1[j] = mv;
                            mv1[j + 1] = mv;
                        }
                    }
                    mc_chroma_intfr(
                        &padded_last,
                        &mut output_u,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        mbx,
                        mby,
                        &mv0,
                        true,
                        header.rnd,
                        height,
                    );
                    mc_chroma_avg(
                        &padded_next,
                        &mut output_u,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        mbx,
                        mby,
                        &mv1,
                        true,
                        header.rnd,
                        height,
                        true,
                    );
                } else if bmvtype == B_INTERPOLATED {
                    let mut dmv_x = 0;
                    let mut dmv_y = 0;
                    if mvbp & 2 != 0 {
                        let (x, y, _) = decode_mvdata(&mut br, header)?;
                        dmv_x = x;
                        dmv_y = y;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, dmv_x, dmv_y, 1, 0);
                    let mv = grid.mv[grid.index(0, mbx, mby)];
                    for n in 0..4 {
                        mc_luma_intfr(
                            &padded_last,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            mv,
                            false,
                            header.rnd,
                        );
                    }
                    let fuv = chroma_mv(mv);
                    mc_chroma_intfr_frame(
                        u_last,
                        padded_last.uv_stride,
                        &mut output_u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        fuv.0,
                        fuv.1,
                        header.rnd,
                        padded_last.uv_width,
                        padded_last.uv_height,
                    );
                    mc_chroma_intfr_frame(
                        v_last,
                        padded_last.uv_stride,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        fuv.0,
                        fuv.1,
                        header.rnd,
                        padded_last.uv_width,
                        padded_last.uv_height,
                    );
                    let mut dmv_x = 0;
                    let mut dmv_y = 0;
                    if mvbp & 1 != 0 {
                        let (x, y, _) = decode_mvdata(&mut br, header)?;
                        dmv_x = x;
                        dmv_y = y;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, dmv_x, dmv_y, 1, 1);
                    let bmv = grid.mv_back[grid.index(0, mbx, mby)];
                    for n in 0..4 {
                        mc_luma_avg(
                            &padded_next,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            bmv,
                            false,
                            header.rnd,
                            true,
                        );
                    }
                    let mvs = [bmv; 4];
                    mc_chroma_avg(
                        &padded_next,
                        &mut output_u,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        mbx,
                        mby,
                        &mvs,
                        false,
                        header.rnd,
                        height,
                        true,
                    );
                } else if twomv {
                    let dir = if bmvtype == B_BACKWARD { 1usize } else { 0 };
                    let dir2 = if mvsw { 1 - dir } else { dir };
                    let mut dmv_x = 0;
                    let mut dmv_y = 0;
                    if mvbp & 2 != 0 {
                        let (x, y, _) = decode_mvdata(&mut br, header)?;
                        dmv_x = x;
                        dmv_y = y;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, dmv_x, dmv_y, 2, dir);
                    let mut dmv_x = 0;
                    let mut dmv_y = 0;
                    if mvbp & 1 != 0 {
                        let (x, y, _) = decode_mvdata(&mut br, header)?;
                        dmv_x = x;
                        dmv_y = y;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 2, dmv_x, dmv_y, 2, dir2);
                    if mvsw {
                        // The first field pair keeps the motion of the first
                        // vector for `dir`, the second pair the motion of the
                        // second vector for `dir2` (SMPTE 421M 8.3.5).
                        for i in 0..2 {
                            let index0 = grid.index(i, mbx, mby);
                            let index2 = grid.index(i + 2, mbx, mby);
                            if dir == 0 {
                                grid.mv[index2] = grid.mv[index0];
                            } else {
                                grid.mv_back[index2] = grid.mv_back[index0];
                            }
                            if dir2 == 0 {
                                grid.mv[index0] = grid.mv[index2];
                            } else {
                                grid.mv_back[index0] = grid.mv_back[index2];
                            }
                        }
                    } else {
                        pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 2, 1 - dir);
                        pred_mv_intfr(&mut grid, header, mbx, mby, 2, 0, 0, 2, 1 - dir);
                    }
                    for n in 0..4 {
                        let d = if n < 2 { dir } else { dir2 };
                        let mv = if d == 0 {
                            grid.mv[grid.index(n, mbx, mby)]
                        } else {
                            grid.mv_back[grid.index(n, mbx, mby)]
                        };
                        let reference = if d == 0 { &padded_last } else { &padded_next };
                        mc_luma_intfr(
                            reference,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            mv,
                            true,
                            header.rnd,
                        );
                        if d == 0 {
                            mv0[n] = mv;
                        } else {
                            mv1[n] = mv;
                        }
                    }
                    for i in 0..4 {
                        let d = if i < 2 { dir } else { dir2 };
                        let reference = if d == 0 { &padded_last } else { &padded_next };
                        let (plane_u, plane_v) = chroma_planes(reference);
                        let mv = if d == 0 { mv0[i] } else { mv1[i] };
                        let uvm = chroma_mv(mv);
                        let _ = uvm;
                        mc_chroma_intfr_block(
                            plane_u,
                            reference.uv_stride,
                            &mut output_u,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            i,
                            mv,
                            true,
                            header.rnd,
                            reference.uv_width,
                            height,
                        );
                        mc_chroma_intfr_block(
                            plane_v,
                            reference.uv_stride,
                            &mut output_v,
                            uv_width,
                            mbx * 8,
                            mby * 8,
                            mbx,
                            mby,
                            i,
                            mv,
                            true,
                            header.rnd,
                            reference.uv_width,
                            height,
                        );
                    }
                } else {
                    let dir = if bmvtype == B_BACKWARD { 1usize } else { 0 };
                    let mut dmv_x = 0;
                    let mut dmv_y = 0;
                    if diff_present {
                        let (x, y, _) = decode_mvdata(&mut br, header)?;
                        dmv_x = x;
                        dmv_y = y;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, dmv_x, dmv_y, 1, dir);
                    for n in 0..4 {
                        let indexn = grid.index(n, mbx, mby);
                        grid.blk_mv_type[indexn] = 1;
                    }
                    pred_mv_intfr(&mut grid, header, mbx, mby, 0, 0, 0, 2, 1 - dir);
                    for i in 0..2 {
                        let index0 = grid.index(i, mbx, mby);
                        let index2 = grid.index(i + 2, mbx, mby);
                        grid.mv_back[index2] = grid.mv_back[index0];
                        grid.mv[index2] = grid.mv[index0];
                    }
                    let mv = if dir == 0 {
                        grid.mv[grid.index(0, mbx, mby)]
                    } else {
                        grid.mv_back[grid.index(0, mbx, mby)]
                    };
                    let reference = if dir == 0 { &padded_last } else { &padded_next };
                    for n in 0..4 {
                        mc_luma_intfr(
                            reference,
                            &mut output_y,
                            width,
                            mbx * 16,
                            mby * 16,
                            mbx,
                            mby,
                            n,
                            mv,
                            false,
                            header.rnd,
                        );
                    }
                    let uvm = chroma_mv(mv);
                    mc_chroma_intfr_frame(
                        chroma_planes(reference).0,
                        reference.uv_stride,
                        &mut output_u,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvm.0,
                        uvm.1,
                        header.rnd,
                        reference.uv_width,
                        reference.uv_height,
                    );
                    mc_chroma_intfr_frame(
                        chroma_planes(reference).1,
                        reference.uv_stride,
                        &mut output_v,
                        uv_width,
                        mbx * 8,
                        mby * 8,
                        uvm.0,
                        uvm.1,
                        header.rnd,
                        reference.uv_width,
                        reference.uv_height,
                    );
                }

                if cbp != 0 {
                    mquant = intra::get_mquant(&mut br, header, entry, mbx, mby, geom)?;
                }
                state.set_qscale(mbx, mby, mquant as i16);
                let mut ttmb = header.ttfrm as i32;
                if !header.ttmbf && cbp != 0 {
                    ttmb = vlc::decode(&mut br, &crate::interdata::vc1_ttmb[header.tt_index()])?
                        as i32;
                }
                let mut first_block = true;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let (row, col, stride, plane_stride) = if i < 4 {
                        (
                            mby * 16 + if fieldtx { i >> 1 } else { (i >> 1) * 8 },
                            mbx * 16 + (i & 1) * 8,
                            if fieldtx { width * 2 } else { width },
                            width,
                        )
                    } else {
                        (mby * 8, mbx * 8, uv_width, uv_width)
                    };
                    let start = row * plane_stride + col;
                    let plane = if i == 4 {
                        &mut output_u
                    } else if i == 5 {
                        &mut output_v
                    } else {
                        &mut output_y
                    };
                    let (pat, tt_value) = crate::inter::decode_inter_block(
                        &mut br,
                        false,
                        true,
                        header,
                        &mut state.esc3_level_length,
                        &mut state.esc3_run_length,
                        mquant,
                        codingset,
                        ttmb,
                        first_block,
                        &mut plane[start..],
                        stride,
                        header.tt_index(),
                    )?;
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
                p_fieldtx[mb_pos] = u8::from(fieldtx);
            }
        }
    }
    for (mbx, mby, flags, fieldtx) in intra_records {
        let stride = if fieldtx { width * 2 } else { width };
        for n in 0..4usize {
            if !flags[n] {
                continue;
            }
            let block = state.block(intra::Plane::Luma, mbx, mby, n);
            let row = mby * 16 + if fieldtx { n >> 1 } else { (n >> 1) * 8 };
            let col = mbx * 16 + (n & 1) * 8;
            put_block_strided(&block, &mut output_y, stride, row * width + col);
        }
        if flags[4] {
            let block = state.block(intra::Plane::U, mbx, mby, 4);
            put_block_uv(&block, &mut output_u, uv_width, mbx * 8, mby * 8);
        }
        if flags[5] {
            let block = state.block(intra::Plane::V, mbx, mby, 4);
            put_block_uv(&block, &mut output_v, uv_width, mbx * 8, mby * 8);
        }
    }

    esc3.level_length = state.esc3_level_length;
    esc3.run_length = state.esc3_run_length;
    if entry.loop_filter {
        // Filter the full macroblock grid, like the reference, which keeps
        // the reconstructed rows of a partial last macroblock row.
        p_intfr_loop_filter_frame(
            &mut output_y,
            &mut output_u,
            &mut output_v,
            width,
            uv_width,
            geom.width,
            geom.height,
            header.pq as i32,
            &p_fieldtx,
            &p_ttblk,
        );
    }
    let mut planes = Planes {
        width,
        height,
        y: vec![0u8; width * height],
        u: vec![0u8; uv_width * uv_height],
        v: vec![0u8; uv_width * uv_height],
    };
    planes.y.copy_from_slice(&output_y[..width * height]);
    planes.u.copy_from_slice(&output_u[..uv_width * uv_height]);
    planes.v.copy_from_slice(&output_v[..uv_width * uv_height]);
    Ok(IntfrFrame {
        planes,
        mbw: geom.width,
        mbh: geom.height,
        mv_back: grid.mv_back.clone(),
        mv_back_stride: grid.stride(),
        mv_f: grid.blk_mv_type.clone(),
        fieldtx: p_fieldtx,
        ttblk: p_ttblk,
        cbp: p_cbp,
        is_intra: p_intra,
    })
}

fn chroma_mv(mv: [i16; 2]) -> (i32, i32) {
    let mx = mv[0] as i32;
    let my = mv[1] as i32;
    (
        (mx + if mx & 3 == 3 { 1 } else { 0 }) >> 1,
        (my + if my & 3 == 3 { 1 } else { 0 }) >> 1,
    )
}

/// In-loop filter of a frame-interlaced (FCM 1) P or B picture.
///
/// `ttblk` holds the transform type of each block (four bits per block) and
/// `fieldtx` one flag per macroblock. The reference filters both fields of
/// every edge with a two-row step.
pub(crate) fn p_intfr_loop_filter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbh: usize,
    pq: i32,
    fieldtx: &[u8],
    ttblk: &[u32],
) {
    // Filter inside a padded copy: the reference frame buffer has zeroed rows
    // below the picture, and the bottom edge of the last macroblock row is
    // filtered even when that row is partial (1080 lines, 68 macroblock rows).
    let height = y.len() / y_stride;
    let uv_height = u.len() / uv_stride;
    let mut py = vec![0u8; y_stride * (height + 16)];
    let mut pu = vec![0u8; uv_stride * (uv_height + 16)];
    let mut pv = vec![0u8; uv_stride * (uv_height + 16)];
    py[..y_stride * height].copy_from_slice(&y[..y_stride * height]);
    pu[..uv_stride * uv_height].copy_from_slice(&u[..uv_stride * uv_height]);
    pv[..uv_stride * uv_height].copy_from_slice(&v[..uv_stride * uv_height]);
    p_intfr_loop_filter_frame_inner(
        &mut py, &mut pu, &mut pv, y_stride, uv_stride, mbw, mbh, pq, fieldtx, ttblk,
    );
    y[..y_stride * height].copy_from_slice(&py[..y_stride * height]);
    u[..uv_stride * uv_height].copy_from_slice(&pu[..uv_stride * uv_height]);
    v[..uv_stride * uv_height].copy_from_slice(&pv[..uv_stride * uv_height]);
}

fn p_intfr_loop_filter_frame_inner(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbh: usize,
    pq: i32,
    fieldtx: &[u8],
    ttblk: &[u32],
) {
    let run = |y: &mut [u8],
               u: &mut [u8],
               v: &mut [u8],
               mbx: usize,
               mby: usize,
               flags: u32,
               vertical: bool| {
        let tx = fieldtx[mby * mbw + mbx] != 0;
        let tt = ttblk[mby * mbw + mbx];
        intfr_loop_filter(
            y, u, v, y_stride, uv_stride, mbx, mby, flags, tx, tt, vertical, pq,
        );
    };
    for mby in 0..mbh {
        for mbx in 0..mbw {
            if mbx > 0 && mby > 0 {
                let flags = if mby == 1 { TOP_EDGE } else { 0 };
                run(y, u, v, mbx - 1, mby - 1, flags, true);
            }
            if mbx + 1 == mbw && mby > 0 {
                let flags = if mby == 1 { TOP_EDGE } else { 0 };
                run(y, u, v, mbx, mby - 1, flags, true);
            }
            if mby + 1 == mbh {
                let flags = if mbh == 1 {
                    TOP_EDGE | BOTTOM_EDGE
                } else {
                    BOTTOM_EDGE
                };
                if mbx > 0 {
                    run(y, u, v, mbx - 1, mby, flags, true);
                }
                if mbx + 1 == mbw {
                    run(y, u, v, mbx, mby, flags, true);
                }
            }
            if mby >= 2 {
                if mbx >= 2 {
                    let flags = if mbx == 2 { LEFT_EDGE } else { 0 };
                    run(y, u, v, mbx - 2, mby - 2, flags, false);
                }
                if mbx + 1 == mbw {
                    if mbx >= 1 {
                        let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                        run(y, u, v, mbx - 1, mby - 2, flags, false);
                    }
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(y, u, v, mbx, mby - 2, flags, false);
                }
            }
            if mby + 1 == mbh {
                if mby >= 1 {
                    if mbx >= 2 {
                        let flags = if mbx == 2 { LEFT_EDGE } else { 0 };
                        run(y, u, v, mbx - 2, mby - 1, flags, false);
                    }
                    if mbx + 1 == mbw {
                        if mbx >= 1 {
                            let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                            run(y, u, v, mbx - 1, mby - 1, flags, false);
                        }
                        let flags = if mbx == 0 {
                            LEFT_EDGE | RIGHT_EDGE
                        } else {
                            RIGHT_EDGE
                        };
                        run(y, u, v, mbx, mby - 1, flags, false);
                    }
                }
                if mbx >= 2 {
                    let flags = if mbx == 2 { LEFT_EDGE } else { 0 };
                    run(y, u, v, mbx - 2, mby, flags, false);
                }
                if mbx + 1 == mbw {
                    if mbx >= 1 {
                        let flags = if mbx == 1 { LEFT_EDGE } else { 0 };
                        run(y, u, v, mbx - 1, mby, flags, false);
                    }
                    let flags = if mbx == 0 {
                        LEFT_EDGE | RIGHT_EDGE
                    } else {
                        RIGHT_EDGE
                    };
                    run(y, u, v, mbx, mby, flags, false);
                }
            }
        }
    }
}

const LEFT_EDGE: u32 = 1 << 0;
const RIGHT_EDGE: u32 = 1 << 1;
const TOP_EDGE: u32 = 1 << 2;
const BOTTOM_EDGE: u32 = 1 << 3;

/// Transform types that split a block vertically or horizontally and add an
/// internal edge to the filter (matching `TT_4X4`, `TT_8X4` and `TT_4X8`).
fn split_block(tt: u32) -> bool {
    tt == u32::from(crate::interdata::TT_4X4) || tt == u32::from(crate::interdata::TT_8X4)
}

fn split_block_h(tt: u32) -> bool {
    tt == u32::from(crate::interdata::TT_4X4) || tt == u32::from(crate::interdata::TT_4X8)
}

#[allow(clippy::too_many_arguments)]
fn intfr_loop_filter(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbx: usize,
    mby: usize,
    flags: u32,
    fieldtx: bool,
    ttblk: u32,
    vertical: bool,
    pq: i32,
) {
    let luma = ((mby * 16) * y_stride + mbx * 16) as isize;
    let chroma = ((mby * 8) * uv_stride + mbx * 8) as isize;
    for i in 0..6usize {
        let tt = (ttblk >> (i * 4)) & 0xF;
        let (buf, stride, base) = if i > 3 {
            let buf = if i == 4 { &mut *u } else { &mut *v };
            (buf, uv_stride, chroma)
        } else {
            (
                &mut *y,
                y_stride,
                luma + ((i & 2) * 4 * y_stride + (i & 1) * 8) as isize,
            )
        };
        let ls = stride as isize;
        if vertical {
            if i < 4 {
                if fieldtx {
                    if i < 2 {
                        if split_block(tt) {
                            loop_filter_edge(buf, base + 8 * ls, 1, 2 * ls, 8, pq);
                        }
                        if (flags & BOTTOM_EDGE) == 0 {
                            loop_filter_edge(buf, base + 16 * ls, 1, 2 * ls, 8, pq);
                        }
                    } else {
                        if split_block(tt) {
                            loop_filter_edge(buf, base + ls, 1, 2 * ls, 8, pq);
                        }
                        if (flags & BOTTOM_EDGE) == 0 {
                            loop_filter_edge(buf, base + 9 * ls, 1, 2 * ls, 8, pq);
                        }
                    }
                } else if i < 2 {
                    if (flags & TOP_EDGE) == 0 && split_block(tt) {
                        loop_filter_edge(buf, base + 4 * ls, 1, 2 * ls, 8, pq);
                        loop_filter_edge(buf, base + 5 * ls, 1, 2 * ls, 8, pq);
                    }
                    loop_filter_edge(buf, base + 8 * ls, 1, 2 * ls, 8, pq);
                    loop_filter_edge(buf, base + 9 * ls, 1, 2 * ls, 8, pq);
                } else if (flags & BOTTOM_EDGE) == 0 {
                    if split_block(tt) {
                        loop_filter_edge(buf, base + 4 * ls, 1, 2 * ls, 8, pq);
                        loop_filter_edge(buf, base + 5 * ls, 1, 2 * ls, 8, pq);
                    }
                    loop_filter_edge(buf, base + 8 * ls, 1, 2 * ls, 8, pq);
                    loop_filter_edge(buf, base + 9 * ls, 1, 2 * ls, 8, pq);
                }
            } else if (flags & BOTTOM_EDGE) == 0 {
                if (flags & TOP_EDGE) == 0 && split_block(tt) {
                    loop_filter_edge(buf, base + 4 * ls, 1, 2 * ls, 8, pq);
                    loop_filter_edge(buf, base + 5 * ls, 1, 2 * ls, 8, pq);
                }
                loop_filter_edge(buf, base + 8 * ls, 1, 2 * ls, 8, pq);
                loop_filter_edge(buf, base + 9 * ls, 1, 2 * ls, 8, pq);
            }
        } else if i < 4 {
            if fieldtx {
                if i < 2 {
                    if split_block_h(tt) {
                        loop_filter_edge(buf, base + 4, 2 * ls, 1, 8, pq);
                    }
                    if (flags & RIGHT_EDGE) == 0 || i == 0 {
                        loop_filter_edge(buf, base + 8, 2 * ls, 1, 8, pq);
                    }
                } else {
                    if split_block_h(tt) {
                        loop_filter_edge(buf, base - 7 * ls + 4, 2 * ls, 1, 8, pq);
                    }
                    if (flags & RIGHT_EDGE) == 0 || i == 2 {
                        loop_filter_edge(buf, base - 7 * ls + 8, 2 * ls, 1, 8, pq);
                    }
                }
            } else {
                if split_block_h(tt) {
                    loop_filter_edge(buf, base + 4, 2 * ls, 1, 4, pq);
                    loop_filter_edge(buf, base + ls + 4, 2 * ls, 1, 4, pq);
                }
                if (flags & RIGHT_EDGE) == 0 || (i & 5) == 0 {
                    loop_filter_edge(buf, base + 8, 2 * ls, 1, 4, pq);
                    loop_filter_edge(buf, base + ls + 8, 2 * ls, 1, 4, pq);
                }
            }
        } else {
            if split_block_h(tt) {
                loop_filter_edge(buf, base + 4, 2 * ls, 1, 4, pq);
                loop_filter_edge(buf, base + ls + 4, 2 * ls, 1, 4, pq);
            }
            if (flags & RIGHT_EDGE) == 0 {
                loop_filter_edge(buf, base + 8, 2 * ls, 1, 4, pq);
                loop_filter_edge(buf, base + ls + 8, 2 * ls, 1, 4, pq);
            }
        }
    }
}
