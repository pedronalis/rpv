#![allow(
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::unnecessary_cast
)]
//! Field-interlaced VC-1 pictures (FCM 2).
//!
//! A field picture is decoded directly into the alternate rows of the output
//! frame: field line `r` lives at frame row `2*r + parity`. Motion
//! compensation reads reference frames through the same field grid, so the
//! picture is produced woven like the reference decoder. Field I and P
//! pictures are bit-exact against the FFmpeg oracle with the loop filter
//! disabled; B field pictures and the field in-loop filter are still open.

use crate::advanced::{AdvancedFrameHeader, FCM_FIELD_INTERLACE, MvMode};
use crate::bits::BitReader;
use crate::dsp;
use crate::inter::{OFFSET_TABLE, median4, mid_pred, popcount4};
use crate::interlacedata as idata;
use crate::intra::{self, Planes};
use crate::tables;
use crate::vlc;
use crate::{EntryPoint, Esc3, PictureType, invalid};
use rpv_core::Result;

const PAD: usize = 64;

/// A motion-compensated reference frame with the bookkeeping that B pictures
/// need for direct mode.
#[derive(Clone, Debug)]
pub struct FieldRef {
    pub planes: Planes,
    pub mbw: usize,
    pub mbh: usize,
    /// Block-grid motion vectors used as the backward/next reference.
    pub mv: Vec<[i16; 2]>,
    /// Per-block "opposite field" flags of the forward prediction.
    pub mv_f: Vec<u8>,
    pub mb_intra: Vec<u8>,
}

/// Decoder state for one field-picture pair. Both fields write into the same
/// full-frame motion tables so a later B picture can use them directly.
pub struct FieldGrid {
    pub mbw: usize,
    pub field_mbh: usize,
    pub full_mbh: usize,
    pub b8stride: usize,
    pub mb_stride: usize,
    pub field_mb_offset: usize,
    pub field_block_offset: usize,
    pub mv: [Vec<[i16; 2]>; 2],
    pub mv_f: [Vec<u8>; 2],
    pub intra_block: Vec<u8>,
    pub mb_intra: Vec<u8>,
    pub cbp: Vec<u32>,
    pub intra_mb: Vec<u8>,
    pub ttblk: Vec<u32>,
    pub mb_mv: Vec<[[i16; 2]; 4]>,
    pub mb_cmv: Vec<[i16; 2]>,
    pub mb_mv_f: Vec<u8>,
    pub mb_cmv_f: Vec<u8>,
    pub mb_fourmv: Vec<u8>,
    pub qscale: Vec<i16>,
    pub numref: u8,
}

impl FieldGrid {
    pub fn new(width: u32, height: u32) -> Self {
        let rows = (height as usize).div_ceil(16);
        let full_mbh = rows + (rows & 1);
        let mbw = (width as usize).div_ceil(16);
        let field_mbh = full_mbh / 2;
        let b8stride = mbw * 2 + 1;
        let blocks = b8stride * (full_mbh * 2 + 1);
        let mb_stride = mbw;
        FieldGrid {
            mbw,
            field_mbh,
            full_mbh,
            b8stride,
            mb_stride,
            field_mb_offset: 0,
            field_block_offset: 0,
            mv: [vec![[0, 0]; blocks], vec![[0, 0]; blocks]],
            mv_f: [vec![0; blocks], vec![0; blocks]],
            intra_block: vec![0; blocks],
            mb_intra: vec![0; mb_stride * full_mbh],
            cbp: vec![0; mb_stride * full_mbh],
            intra_mb: vec![0; mb_stride * full_mbh],
            ttblk: vec![0; mb_stride * full_mbh],
            mb_mv: vec![[[0, 0]; 4]; mb_stride * full_mbh],
            mb_cmv: vec![[0, 0]; mb_stride * full_mbh],
            mb_mv_f: vec![0; mb_stride * full_mbh * 4],
            mb_cmv_f: vec![0; mb_stride * full_mbh],
            mb_fourmv: vec![0; mb_stride * full_mbh],
            qscale: vec![0; mb_stride * full_mbh],
            numref: 0,
        }
    }

    fn block_index(&self, n: usize, mbx: usize, mby: usize) -> usize {
        (mby * 2 + (n >> 1)) * self.b8stride + mbx * 2 + (n & 1)
    }

    fn set_field(&mut self, field: usize) {
        self.field_block_offset = self.b8stride * (field * self.field_mbh * 2);
        self.field_mb_offset = field * self.field_mbh * self.mbw;
    }
}

struct Pad {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    stride: usize,
    uv_stride: usize,
    width: usize,
    height: usize,
    uv_width: usize,
    uv_height: usize,
}

fn pad_plane(src: &[u8], width: usize, height: usize) -> (Vec<u8>, usize) {
    let stride = width + PAD * 2;
    let mut out = vec![0u8; (height + PAD * 2) * stride];
    for y in 0..height + PAD * 2 {
        let sy = (y as isize - PAD as isize).clamp(0, height as isize - 1) as usize;
        for x in 0..width + PAD * 2 {
            let sx = (x as isize - PAD as isize).clamp(0, width as isize - 1) as usize;
            out[y * stride + x] = src[sy * width + sx];
        }
    }
    (out, stride)
}

/// Copy one field's rows out of a woven frame into a compact half-height
/// plane so ordinary progressive motion compensation can be used on it.
fn extract_field(planes: &Planes, parity: u8) -> Planes {
    let height = planes.height.div_ceil(2);
    let uv_width = planes.width / 2;
    let uv_height = planes.height.div_ceil(4);
    let mut out = Planes {
        width: planes.width,
        height,
        y: vec![0; planes.width * height],
        u: vec![0; uv_width * uv_height],
        v: vec![0; uv_width * uv_height],
    };
    for r in 0..height {
        let src = 2 * r + parity as usize;
        if src < planes.height {
            out.y[r * planes.width..(r + 1) * planes.width]
                .copy_from_slice(&planes.y[src * planes.width..(src + 1) * planes.width]);
        }
    }
    for r in 0..uv_height {
        let src = 2 * r + parity as usize;
        if src < planes.height / 2 {
            out.u[r * uv_width..(r + 1) * uv_width]
                .copy_from_slice(&planes.u[src * uv_width..(src + 1) * uv_width]);
            out.v[r * uv_width..(r + 1) * uv_width]
                .copy_from_slice(&planes.v[src * uv_width..(src + 1) * uv_width]);
        }
    }
    out
}

impl Pad {
    fn new(planes: &Planes) -> Self {
        let (y, stride) = pad_plane(&planes.y, planes.width, planes.height);
        let uv_width = planes.width / 2;
        let uv_height = planes.height / 2;
        let (u, uv_stride) = pad_plane(&planes.u, uv_width, uv_height);
        let (v, _) = pad_plane(&planes.v, uv_width, uv_height);
        Pad {
            y,
            u,
            v,
            stride,
            uv_stride,
            width: planes.width,
            height: planes.height,
            uv_width,
            uv_height,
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

fn table(header: &AdvancedFrameHeader) -> Result<&'static [(u32, u8)]> {
    let index = (header.mbmode_table & 7) as usize;
    let mixed = header.mv_mode2 == Some(MvMode::MixedMv) || header.mv_mode == Some(MvMode::MixedMv);
    if mixed {
        Ok(&idata::vc1_if_mmv_mbmode[index][..])
    } else {
        Ok(&idata::vc1_if_1mv_mbmode[index][..])
    }
}

fn mvdata_table(header: &AdvancedFrameHeader) -> Result<&'static [(u32, u8)]> {
    let numref = header.numref as usize;
    if numref == 0 {
        let index = (header.imv_table & 3) as usize;
        Ok(&idata::vc1_1ref_mvdata[index][..])
    } else {
        let index = (header.imv_table & 7) as usize;
        Ok(&idata::vc1_2ref_mvdata[index][..])
    }
}

/// Interlaced MVDATA (8.3.5.2). Returns the differential MV components and,
/// for 2-reference pictures, the reference field selector.
pub(crate) fn decode_mvdata(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
) -> Result<(i32, i32, u8)> {
    let numref = header.numref;
    let table = mvdata_table(header)?;
    let esc = if numref == 0 { 71 } else { 125 };
    let index = vlc::decode(br, table)?;
    if std::env::var("VC1_TRACE_MV").is_ok() {
        eprintln!("MV index {index} numref {numref} bit {}", br.bits_used());
    }
    let extend_x = header.dmvrange & 1;
    let extend_y = (header.dmvrange >> 1) & 1;
    let dmv_x: i32;
    let dmv_y: i32;
    let pred_flag: u8;
    if index == esc {
        let x = br.read(header.k_x as u32)? as i32;
        let mut y = br.read(header.k_y as u32)? as i32;
        let f = if numref != 0 { (y & 1) as u8 } else { 0 };
        if numref != 0 {
            y = (y + (y & 1)) >> 1;
        }
        dmv_x = x;
        dmv_y = y;
        pred_flag = f;
    } else {
        let index1 = (index + 1) % 9;
        let x = if index1 != 0 {
            let val = br.read(index1 as u32 + extend_x as u32)? as i32;
            let sign = 0 - (val & 1);
            (sign ^ ((val >> 1) + OFFSET_TABLE[extend_x as usize][index1])) - sign
        } else {
            0
        };
        let index1 = (index + 1) / 9;
        let y = if index1 > numref as usize {
            let bits = (index1 >> numref) as u32 + extend_y as u32;
            let val = br.read(bits)? as i32;
            let sign = 0 - (val & 1);
            (sign ^ ((val >> 1) + OFFSET_TABLE[extend_y as usize][index1 >> numref])) - sign
        } else {
            0
        };
        let f = if numref != 0 { (index1 & 1) as u8 } else { 0 };
        dmv_x = x;
        dmv_y = y;
        pred_flag = f;
    }
    Ok((dmv_x, dmv_y, pred_flag))
}

struct ScaleCtx {
    cur_field_type: u8,
    quarter: bool,
    range_x: i32,
    range_y: i32,
    b_picture: bool,
    second_field: bool,
    refdist: u32,
    frfd: u32,
    brfd: u32,
}

fn scale_mv(value: i32, bfraction: i32, inv: bool, quarter: bool) -> i32 {
    let mut n = bfraction;
    if inv {
        n -= 256;
    }
    if !quarter {
        2 * ((value * n + 255) >> 9)
    } else {
        (value * n + 128) >> 8
    }
}

fn scaleforsame(ctx: &ScaleCtx, n: i32, dim: bool, dir: usize, ref_field_type: u8) -> i32 {
    let hpel = !ctx.quarter;
    let mut n = n >> usize::from(hpel);
    if ctx.b_picture && !ctx.second_field && dir != 0 {
        let brfd = ctx.brfd.min(3) as usize;
        let scalesame = idata::b_field_mvpred_scales[0][brfd] as i32;
        n = ((n * scalesame) >> 8) << usize::from(hpel);
        return n;
    }
    let mut refdist = if ctx.b_picture {
        if dir != 0 { ctx.brfd } else { ctx.frfd }
    } else {
        ctx.refdist
    };
    if refdist > 3 {
        refdist = 3;
    }
    let table_index = dir ^ usize::from(ctx.second_field);
    let refdist = refdist as usize;
    let same1 = idata::field_mvpred_scales[table_index][1][refdist] as i32;
    let same2 = idata::field_mvpred_scales[table_index][2][refdist] as i32;
    let zone_x = idata::field_mvpred_scales[table_index][3][refdist] as i32;
    let zone_y = idata::field_mvpred_scales[table_index][4][refdist] as i32;
    let off_x = idata::field_mvpred_scales[table_index][5][refdist] as i32;
    let off_y = idata::field_mvpred_scales[table_index][6][refdist] as i32;
    let (zone, off) = if dim {
        (zone_y, off_y)
    } else {
        (zone_x, off_x)
    };
    let limit = if dim { 63 } else { 255 };
    let mut scaled;
    if n.abs() > limit {
        scaled = n;
    } else if n.abs() < zone {
        scaled = (n * same1) >> 8;
    } else if n < 0 {
        scaled = ((n * same2) >> 8) - off;
    } else {
        scaled = ((n * same2) >> 8) + off;
    }
    if dim {
        if ctx.cur_field_type != 0 && ref_field_type == 0 {
            scaled = scaled.clamp(-ctx.range_y / 2 + 1, ctx.range_y / 2);
        } else {
            scaled = scaled.clamp(-ctx.range_y / 2, ctx.range_y / 2 - 1);
        }
    } else {
        scaled = scaled.clamp(-ctx.range_x, ctx.range_x - 1);
    }
    scaled << usize::from(hpel)
}

fn scaleforopp(ctx: &ScaleCtx, n: i32, dim: bool, dir: usize, ref_field_type: u8) -> i32 {
    let hpel = !ctx.quarter;
    let mut n = n >> usize::from(hpel);
    if ctx.b_picture && !ctx.second_field && dir == 1 {
        let brfd = ctx.brfd.min(3) as usize;
        let mut scaled;
        if dim {
            let zone = idata::b_field_mvpred_scales[4][brfd] as i32;
            let off = idata::b_field_mvpred_scales[6][brfd] as i32;
            let opp1 = idata::b_field_mvpred_scales[1][brfd] as i32;
            let opp2 = idata::b_field_mvpred_scales[2][brfd] as i32;
            if n.abs() > 63 {
                scaled = n;
            } else if n.abs() < zone {
                scaled = (n * opp1) >> 8;
            } else if n < 0 {
                scaled = ((n * opp2) >> 8) - off;
            } else {
                scaled = ((n * opp2) >> 8) + off;
            }
            if ctx.cur_field_type != 0 && ref_field_type == 0 {
                scaled = scaled.clamp(-ctx.range_y / 2 + 1, ctx.range_y / 2);
            } else {
                scaled = scaled.clamp(-ctx.range_y / 2, ctx.range_y / 2 - 1);
            }
        } else {
            let zone = idata::b_field_mvpred_scales[3][brfd] as i32;
            let off = idata::b_field_mvpred_scales[5][brfd] as i32;
            let opp1 = idata::b_field_mvpred_scales[1][brfd] as i32;
            let opp2 = idata::b_field_mvpred_scales[2][brfd] as i32;
            if n.abs() > 255 {
                scaled = n;
            } else if n.abs() < zone {
                scaled = (n * opp1) >> 8;
            } else if n < 0 {
                scaled = ((n * opp2) >> 8) - off;
            } else {
                scaled = ((n * opp2) >> 8) + off;
            }
            scaled = scaled.clamp(-ctx.range_x, ctx.range_x - 1);
        }
        return scaled << usize::from(hpel);
    }
    let mut refdist = if ctx.b_picture {
        if dir != 0 { ctx.brfd } else { ctx.frfd }
    } else {
        ctx.refdist
    };
    if refdist > 3 {
        refdist = 3;
    }
    let scaleopp =
        idata::field_mvpred_scales[dir ^ usize::from(ctx.second_field)][0][refdist as usize] as i32;
    n = ((n * scaleopp) >> 8) << usize::from(hpel);
    n
}

/// Predict and store one field motion vector (8.3.5.3). `dir` selects the
/// forward (0) or backward (1) reference list.
fn pred_mv(
    br: &mut BitReader,
    grid: &mut FieldGrid,
    header: &AdvancedFrameHeader,
    ctx: &ScaleCtx,
    mbx: usize,
    mby: usize,
    n: usize,
    dmv_x: i32,
    dmv_y: i32,
    mv1: bool,
    pred_flag: u8,
    dir: usize,
) -> Result<u8> {
    let index = grid.block_index(n, mbx, mby) + grid.field_block_offset;
    let stride = grid.b8stride;
    let mbw = grid.mbw;
    let mixedmv =
        header.mv_mode2 == Some(MvMode::MixedMv) || header.mv_mode == Some(MvMode::MixedMv);
    let mut dmv_x = dmv_x;
    let mut dmv_y = dmv_y;
    if !ctx.quarter {
        dmv_x *= 2;
        dmv_y *= 2;
    }
    let a_valid0 = mby > 0 || n == 2 || n == 3;
    let mut b_valid = a_valid0;
    let c_valid = mbx > 0 || n == 1 || n == 3;
    let off: isize;
    if mv1 {
        if mixedmv {
            off = if mbx + 1 == mbw { -2 } else { 2 };
        } else {
            off = if mbx + 1 == mbw { -1 } else { 2 };
        }
        b_valid = b_valid && mbw > 1;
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
                if mbx + 1 == mbw {
                    -1
                } else {
                    1
                }
            }
            2 => 1,
            _ => -1,
        };
        if mbw == 1 {
            b_valid = b_valid && c_valid;
        }
    }
    let a_valid = a_valid0 && grid.intra_block[index - stride] == 0;
    let b_index = (index as isize - stride as isize + off) as usize;
    let b_valid = b_valid && grid.intra_block[b_index] == 0;
    let c_valid = c_valid && grid.intra_block[index - 1] == 0;

    let (mut a, mut b, mut c) = ([0i16; 2], [0i16; 2], [0i16; 2]);
    let (mut a_f, mut b_f, mut c_f) = (0u8, 0u8, 0u8);
    let mut num_opp = 0i32;
    let mut num_same = 0i32;
    if a_valid {
        a = grid.mv[dir][index - stride];
        a_f = grid.mv_f[dir][index - stride];
        num_opp += a_f as i32;
        num_same += 1 - a_f as i32;
    }
    if b_valid {
        b = grid.mv[dir][b_index];
        b_f = grid.mv_f[dir][b_index];
        num_opp += b_f as i32;
        num_same += 1 - b_f as i32;
    }
    if c_valid {
        c = grid.mv[dir][index - 1];
        c_f = grid.mv_f[dir][index - 1];
        num_opp += c_f as i32;
        num_same += 1 - c_f as i32;
    }

    let opposite = if header.numref == 0 {
        1 - u8::from(header.reffield)
    } else if num_same <= num_opp {
        1 - pred_flag
    } else {
        pred_flag
    };
    let ref_field_type;
    if opposite != 0 {
        ref_field_type = ctx.cur_field_type ^ 1;
        if a_valid && a_f == 0 {
            a[0] = scaleforopp(ctx, a[0] as i32, false, dir, ref_field_type) as i16;
            a[1] = scaleforopp(ctx, a[1] as i32, true, dir, ref_field_type) as i16;
        }
        if b_valid && b_f == 0 {
            b[0] = scaleforopp(ctx, b[0] as i32, false, dir, ref_field_type) as i16;
            b[1] = scaleforopp(ctx, b[1] as i32, true, dir, ref_field_type) as i16;
        }
        if c_valid && c_f == 0 {
            c[0] = scaleforopp(ctx, c[0] as i32, false, dir, ref_field_type) as i16;
            c[1] = scaleforopp(ctx, c[1] as i32, true, dir, ref_field_type) as i16;
        }
    } else {
        ref_field_type = ctx.cur_field_type;
        if a_valid && a_f != 0 {
            a[0] = scaleforsame(ctx, a[0] as i32, false, dir, ref_field_type) as i16;
            a[1] = scaleforsame(ctx, a[1] as i32, true, dir, ref_field_type) as i16;
        }
        if b_valid && b_f != 0 {
            b[0] = scaleforsame(ctx, b[0] as i32, false, dir, ref_field_type) as i16;
            b[1] = scaleforsame(ctx, b[1] as i32, true, dir, ref_field_type) as i16;
        }
        if c_valid && c_f != 0 {
            c[0] = scaleforsame(ctx, c[0] as i32, false, dir, ref_field_type) as i16;
            c[1] = scaleforsame(ctx, c[1] as i32, true, dir, ref_field_type) as i16;
        }
    }

    let (mut px, mut py) = if a_valid {
        (a[0] as i32, a[1] as i32)
    } else if c_valid {
        (c[0] as i32, c[1] as i32)
    } else if b_valid {
        (b[0] as i32, b[1] as i32)
    } else {
        (0, 0)
    };
    if num_same + num_opp > 1 {
        px = mid_pred(a[0] as i32, b[0] as i32, c[0] as i32);
        py = mid_pred(a[1] as i32, b[1] as i32, c[1] as i32);
    }

    if !ctx.b_picture && a_valid && c_valid {
        let hybrid = 32;
        let mut sum = if grid.intra_block[index - stride] != 0 {
            px.abs() + py.abs()
        } else {
            (px - a[0] as i32).abs() + (py - a[1] as i32).abs()
        };
        let mut read = sum > hybrid;
        if !read {
            sum = if grid.intra_block[index - 1] != 0 {
                px.abs() + py.abs()
            } else {
                (px - c[0] as i32).abs() + (py - c[1] as i32).abs()
            };
            read = sum > hybrid;
        }
        if read {
            if br.read_bool()? {
                px = a[0] as i32;
                py = a[1] as i32;
            } else {
                px = c[0] as i32;
                py = c[1] as i32;
            }
        }
    }

    let mut range_y = ctx.range_y;
    if header.numref != 0 {
        range_y >>= 1;
    }
    let y_bias = i32::from(ctx.cur_field_type != 0 && ref_field_type == 0);
    let mx = ((px + dmv_x + ctx.range_x) & ((ctx.range_x << 1) - 1)) - ctx.range_x;
    let my = ((py + dmv_y + range_y - y_bias) & ((range_y << 1) - 1)) - range_y + y_bias;
    grid.mv[dir][index] = [mx as i16, my as i16];
    grid.mv_f[dir][index] = opposite;
    if mv1 {
        for offset in [1usize, stride, stride + 1] {
            grid.mv[dir][index + offset] = [mx as i16, my as i16];
            grid.mv_f[dir][index + offset] = opposite;
        }
    }
    Ok(ref_field_type)
}

fn mc_luma(
    pad: &Pad,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    field_y: usize,
    mx: i32,
    my: i32,
    cur_ft: u8,
    ref_ft: u8,
    rnd: bool,
    mspel: bool,
) {
    let mut my = my;
    if cur_ft != ref_ft {
        my = my - 2 + 4 * cur_ft as i32;
    }
    let sx = (x as i32 + (mx >> 2)).clamp(-17, pad.width as i32) + PAD as i32;
    let field_height = pad.height;
    let sy = (field_y as i32 + (my >> 2)).clamp(-18, field_height as i32 + 1) + PAD as i32;
    if mspel {
        dsp::mspel_mc8(
            dst,
            dst_stride,
            &pad.y,
            pad.stride,
            sx as usize,
            sy as usize,
            (mx & 3) as u8,
            (my & 3) as u8,
            i32::from(rnd),
        );
    } else {
        hpel_mc8(
            dst,
            dst_stride,
            &pad.y,
            pad.stride,
            sx as usize,
            sy as usize,
            (mx & 2) != 0,
            (my & 2) != 0,
            rnd,
        );
    }
}

/// Half-pel bilinear luma motion compensation (HPEL_BILIN mode).
#[allow(clippy::too_many_arguments)]
fn hpel_mc8(
    dst: &mut [u8],
    dst_stride: usize,
    src: &[u8],
    src_stride: usize,
    x: usize,
    y: usize,
    dx: bool,
    dy: bool,
    rnd: bool,
) {
    let bias2 = if rnd { 1 } else { 2 };
    for row in 0..8 {
        let sy = y + row;
        for col in 0..8 {
            let a = src[sy * src_stride + x + col] as i32;
            let value = if dx && dy {
                let b = src[sy * src_stride + x + col + 1] as i32;
                let c = src[(sy + 1) * src_stride + x + col] as i32;
                let d = src[(sy + 1) * src_stride + x + col + 1] as i32;
                (a + b + c + d + bias2) >> 2
            } else if dx {
                (a + src[sy * src_stride + x + col + 1] as i32 + bias2 - 1) >> 1
            } else if dy {
                (a + src[(sy + 1) * src_stride + x + col] as i32 + bias2 - 1) >> 1
            } else {
                a
            };
            dst[row * dst_stride + col] = value.clamp(0, 255) as u8;
        }
    }
}

fn mc_chroma(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    x: usize,
    field_y: usize,
    uvmx: i32,
    uvmy: i32,
    cur_ft: u8,
    ref_ft: u8,
    rnd: bool,
    uv_width: usize,
    uv_field_height: usize,
) {
    let mut uvmy = uvmy;
    if cur_ft != ref_ft {
        uvmy += 2 - 4 * ref_ft as i32;
    }
    let sx = (x as i32 + (uvmx >> 2)).clamp(-8, uv_width as i32) + PAD as i32;
    let sy = (field_y as i32 + (uvmy >> 2)).clamp(-8, uv_field_height as i32 + 1) + PAD as i32;
    let sy = sy as usize;
    let sx = sx as usize;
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
            dst[row * dst_stride + col] = value.clamp(0, 255) as u8;
        }
    }
}

fn avg_block(dst: &mut [u8], tmp: &[u8], stride: usize) {
    for row in 0..8 {
        for col in 0..8 {
            let index = row * stride + col;
            dst[index] = ((dst[index] as u32 + tmp[row * 8 + col] as u32 + 1) >> 1) as u8;
        }
    }
}

fn get_luma_mv(grid: &FieldGrid, dir: usize, mbx: usize, mby: usize) -> (i32, i32, i32) {
    get_luma_mv_at(grid, dir, mbx, mby, grid.field_block_offset)
}

fn get_luma_mv_at(
    grid: &FieldGrid,
    dir: usize,
    mbx: usize,
    mby: usize,
    offset: usize,
) -> (i32, i32, i32) {
    let mut idx = 0usize;
    let mut mvs = [[0i16; 2]; 4];
    for n in 0..4 {
        let i = grid.block_index(n, mbx, mby) + offset;
        mvs[n] = grid.mv[dir][i];
        if grid.mv_f[dir][i] != 0 {
            idx |= 1 << n;
        }
    }
    let opp = popcount4(idx) as i32;
    let (tx, ty) = match opp {
        0 | 4 => (
            median4(
                mvs[0][0] as i32,
                mvs[1][0] as i32,
                mvs[2][0] as i32,
                mvs[3][0] as i32,
            ),
            median4(
                mvs[0][1] as i32,
                mvs[1][1] as i32,
                mvs[2][1] as i32,
                mvs[3][1] as i32,
            ),
        ),
        1 => (
            mid_pred(
                mvs[usize::from(idx < 2)][0] as i32,
                mvs[1 + usize::from(idx < 4)][0] as i32,
                mvs[2 + usize::from(idx < 8)][0] as i32,
            ),
            mid_pred(
                mvs[usize::from(idx < 2)][1] as i32,
                mvs[1 + usize::from(idx < 4)][1] as i32,
                mvs[2 + usize::from(idx < 8)][1] as i32,
            ),
        ),
        3 => (
            mid_pred(
                mvs[usize::from(idx > 0xd)][0] as i32,
                mvs[1 + usize::from(idx > 0xb)][0] as i32,
                mvs[2 + usize::from(idx > 0x7)][0] as i32,
            ),
            mid_pred(
                mvs[usize::from(idx > 0xd)][1] as i32,
                mvs[1 + usize::from(idx > 0xb)][1] as i32,
                mvs[2 + usize::from(idx > 0x7)][1] as i32,
            ),
        ),
        _ => {
            const INDEX2: [u8; 16] = [
                0, 0, 0, 0x23, 0, 0x13, 0x03, 0, 0, 0x12, 0x02, 0, 0x01, 0, 0, 0,
            ];
            let pair = INDEX2[idx];
            (
                (mvs[(pair >> 4) as usize][0] as i32 + mvs[(pair & 0xf) as usize][0] as i32) / 2,
                (mvs[(pair >> 4) as usize][1] as i32 + mvs[(pair & 0xf) as usize][1] as i32) / 2,
            )
        }
    };
    (tx, ty, opp)
}

fn get_chroma_mv(
    grid: &FieldGrid,
    dir: usize,
    mbx: usize,
    mby: usize,
    mb_intra: u8,
) -> (i32, i32, u8) {
    let mut idx = 0usize;
    let mut mvs = [[0i16; 2]; 4];
    for n in 0..4 {
        let i = grid.block_index(n, mbx, mby) + grid.field_block_offset;
        mvs[n] = grid.mv[dir][i];
        let intra = mb_intra & (1 << n) == 0;
        if intra {
            idx |= 1 << n;
        }
    }
    let count = popcount4(idx) as u8;
    let (tx, ty) = match count {
        4 => (
            median4(
                mvs[0][0] as i32,
                mvs[1][0] as i32,
                mvs[2][0] as i32,
                mvs[3][0] as i32,
            ),
            median4(
                mvs[0][1] as i32,
                mvs[1][1] as i32,
                mvs[2][1] as i32,
                mvs[3][1] as i32,
            ),
        ),
        3 => (
            mid_pred(
                mvs[usize::from(idx > 0xd)][0] as i32,
                mvs[1 + usize::from(idx > 0xb)][0] as i32,
                mvs[2 + usize::from(idx > 0x7)][0] as i32,
            ),
            mid_pred(
                mvs[usize::from(idx > 0xd)][1] as i32,
                mvs[1 + usize::from(idx > 0xb)][1] as i32,
                mvs[2 + usize::from(idx > 0x7)][1] as i32,
            ),
        ),
        2 => {
            const INDEX2: [u8; 16] = [
                0, 0, 0, 0x01, 0, 0x02, 0x12, 0, 0, 0x03, 0x13, 0, 0x23, 0, 0, 0,
            ];
            let pair = INDEX2[idx];
            (
                (mvs[(pair >> 4) as usize][0] as i32 + mvs[(pair & 0xf) as usize][0] as i32) / 2,
                (mvs[(pair >> 4) as usize][1] as i32 + mvs[(pair & 0xf) as usize][1] as i32) / 2,
            )
        }
        _ => return (0, 0, 0),
    };
    (tx, ty, count)
}

struct McEnv<'a> {
    last: [Option<&'a Pad>; 2],
    next: [Option<&'a Pad>; 2],
    current: Option<&'a Pad>,
    field_index: usize,
    cur_ft: u8,
    rnd: bool,
    mspel: bool,
    fastuvmc: bool,
    out_y: &'a mut [u8],
    out_u: &'a mut [u8],
    out_v: &'a mut [u8],
    stride: usize,
    uv_stride: usize,
}

fn mc_1mv(env: &mut McEnv, grid: &mut FieldGrid, mbx: usize, mby: usize, dir: usize) {
    let index = grid.block_index(0, mbx, mby) + grid.field_block_offset;
    let mv = grid.mv[dir][index];
    let opposite = grid.mv_f[dir][index];
    let ref_ft = env.cur_ft ^ opposite;
    let use_current = dir == 0 && env.field_index == 1 && opposite != 0;
    let pad_ptr = if use_current {
        env.current
    } else if dir == 0 {
        env.last[ref_ft as usize]
    } else {
        env.next[ref_ft as usize]
    };
    let pad = match pad_ptr {
        Some(p) => p,
        None => return,
    };
    let mx = mv[0] as i32;
    let my = mv[1] as i32;
    for n in 0..4 {
        let x = mbx * 16 + (n & 1) * 8;
        let fy = mby * 16 + (n >> 1) * 8;
        let start = fy * env.stride + x;
        let stride = env.stride;
        mc_luma(
            pad,
            &mut env.out_y[start..],
            stride,
            x,
            fy,
            mx,
            my,
            env.cur_ft,
            ref_ft,
            env.rnd,
            env.mspel,
        );
        grid.mb_mv[grid.field_mb_offset + mby * grid.mbw + mbx][n] = mv;
        grid.mb_mv_f[(grid.field_mb_offset + mby * grid.mbw + mbx) * 4 + n] = opposite;
    }
    let mut uvmx = (mx + if mx & 3 == 3 { 1 } else { 0 }) >> 1;
    let mut uvmy = (my + if my & 3 == 3 { 1 } else { 0 }) >> 1;
    if env.fastuvmc {
        uvmx += if uvmx < 0 { uvmx & 1 } else { -(uvmx & 1) };
        uvmy += if uvmy < 0 { uvmy & 1 } else { -(uvmy & 1) };
    }
    let mb = grid.field_mb_offset + mby * grid.mbw + mbx;
    grid.mb_cmv[mb] = [uvmx as i16, uvmy as i16];
    grid.mb_cmv_f[mb] = opposite;
    for (plane, out) in [(&pad.u, &mut *env.out_u), (&pad.v, &mut *env.out_v)] {
        let ux = mbx * 8;
        let ufy = mby * 8;
        let start = ufy * env.uv_stride + ux;
        mc_chroma(
            plane,
            pad.uv_stride,
            &mut out[start..],
            env.uv_stride,
            ux,
            ufy,
            uvmx,
            uvmy,
            env.cur_ft,
            ref_ft,
            env.rnd,
            pad.uv_width,
            pad.uv_height,
        );
    }
}

fn mc_4mv_luma(
    env: &mut McEnv,
    grid: &mut FieldGrid,
    mbx: usize,
    mby: usize,
    n: usize,
    dir: usize,
) {
    let index = grid.block_index(n, mbx, mby) + grid.field_block_offset;
    let mv = grid.mv[dir][index];
    let opposite = grid.mv_f[dir][index];
    let ref_ft = env.cur_ft ^ opposite;
    let use_current = dir == 0 && env.field_index == 1 && opposite != 0;
    let pad = if use_current {
        env.current
    } else if dir == 1 {
        env.next[ref_ft as usize]
    } else {
        env.last[ref_ft as usize]
    };
    let pad = match pad {
        Some(p) => p,
        None => return,
    };
    let mx = mv[0] as i32;
    let my = mv[1] as i32;
    let x = mbx * 16 + (n & 1) * 8;
    let fy = mby * 16 + (n >> 1) * 8;
    let start = fy * env.stride + x;
    let stride = env.stride;
    mc_luma(
        pad,
        &mut env.out_y[start..],
        stride,
        x,
        fy,
        mx,
        my,
        env.cur_ft,
        ref_ft,
        env.rnd,
        env.mspel,
    );
    let mb = grid.field_mb_offset + mby * grid.mbw + mbx;
    grid.mb_mv[mb][n] = mv;
    grid.mb_mv_f[mb * 4 + n] = opposite;
}

fn mc_4mv_chroma(env: &mut McEnv, grid: &mut FieldGrid, mbx: usize, mby: usize, dir: usize) {
    let mb = grid.field_mb_offset + mby * grid.mbw + mbx;
    let intra = grid.intra_mb[mb];
    let (tx, ty, chroma_ref) = if grid.numref == 0 {
        let first = grid.block_index(0, mbx, mby) + grid.field_block_offset;
        let rft = env.cur_ft ^ grid.mv_f[dir][first];
        match get_chroma_mv(grid, dir, mbx, mby, intra) {
            (_, _, 0) => return,
            (tx, ty, _) => (tx, ty, rft),
        }
    } else {
        let (tx, ty, opp) = get_luma_mv(grid, dir, mbx, mby);
        (tx, ty, env.cur_ft ^ u8::from(opp > 2))
    };
    let use_current = dir == 0 && env.field_index == 1 && chroma_ref != env.cur_ft;
    let pad = if use_current {
        env.current
    } else if dir == 1 {
        env.next[chroma_ref as usize]
    } else {
        env.last[chroma_ref as usize]
    };
    let pad = match pad {
        Some(p) => p,
        None => return,
    };
    let mut uvmx = (tx + if tx & 3 == 3 { 1 } else { 0 }) >> 1;
    let mut uvmy = (ty + if ty & 3 == 3 { 1 } else { 0 }) >> 1;
    if env.fastuvmc {
        uvmx += if uvmx < 0 { uvmx & 1 } else { -(uvmx & 1) };
        uvmy += if uvmy < 0 { uvmy & 1 } else { -(uvmy & 1) };
    }
    grid.mb_cmv[mb] = [uvmx as i16, uvmy as i16];
    grid.mb_cmv_f[mb] = env.cur_ft ^ chroma_ref;
    for (plane, out) in [(&pad.u, &mut *env.out_u), (&pad.v, &mut *env.out_v)] {
        let ux = mbx * 8;
        let ufy = mby * 8;
        let start = ufy * env.uv_stride + ux;
        mc_chroma(
            plane,
            pad.uv_stride,
            &mut out[start..],
            env.uv_stride,
            ux,
            ufy,
            uvmx,
            uvmy,
            env.cur_ft,
            chroma_ref,
            env.rnd,
            pad.uv_width,
            pad.uv_height,
        );
    }
}

fn mc_interp(env: &mut McEnv, grid: &mut FieldGrid, mbx: usize, mby: usize) {
    let index = grid.block_index(0, mbx, mby) + grid.field_block_offset;
    let mv = grid.mv[1][index];
    let opposite = grid.mv_f[1][index];
    let ref_ft = env.cur_ft ^ opposite;
    let pad = match env.next[ref_ft as usize] {
        Some(p) => p,
        None => return,
    };
    let mx = mv[0] as i32;
    let my = mv[1] as i32;
    for n in 0..4 {
        let x = mbx * 16 + (n & 1) * 8;
        let fy = mby * 16 + (n >> 1) * 8;
        let mut tmp = [0u8; 64];
        mc_luma(
            pad, &mut tmp, 8, x, fy, mx, my, env.cur_ft, ref_ft, env.rnd, env.mspel,
        );
        let start = fy * env.stride + x;
        avg_block(&mut env.out_y[start..], &tmp, env.stride);
    }
    let mut uvmx = (mx + if mx & 3 == 3 { 1 } else { 0 }) >> 1;
    let mut uvmy = (my + if my & 3 == 3 { 1 } else { 0 }) >> 1;
    if env.fastuvmc {
        uvmx += if uvmx < 0 { uvmx & 1 } else { -(uvmx & 1) };
        uvmy += if uvmy < 0 { uvmy & 1 } else { -(uvmy & 1) };
    }
    for (plane, out) in [(&pad.u, &mut *env.out_u), (&pad.v, &mut *env.out_v)] {
        let ux = mbx * 8;
        let ufy = mby * 8;
        let mut tmp = [0u8; 64];
        mc_chroma(
            plane,
            pad.uv_stride,
            &mut tmp,
            8,
            ux,
            ufy,
            uvmx,
            uvmy,
            env.cur_ft,
            ref_ft,
            env.rnd,
            pad.uv_width,
            pad.uv_height,
        );
        let start = ufy * env.uv_stride + ux;
        for row in 0..8 {
            for col in 0..8 {
                let i = start + row * env.uv_stride + col;
                let t = row * 8 + col;
                out[i] = ((out[i] as u32 + tmp[t] as u32 + 1) >> 1) as u8;
            }
        }
    }
}

/// Decode one field picture into its rows of the woven output frame.
///
/// `parity` is the row parity of this field (`0` top, `1` bottom) and
/// `field_index` selects the first or second field of the pair. The field
/// in-loop filter is not applied here.
#[allow(clippy::match_like_matches_macro)]
pub fn decode_field_picture(
    payload: &[u8],
    bit_offset: usize,
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    output: &mut Planes,
    parity: u8,
    field_index: usize,
    last: Option<&FieldRef>,
    next: Option<&FieldRef>,
    current_field: Option<&Planes>,
    grid: &mut FieldGrid,
    esc3: &mut Esc3,
) -> Result<()> {
    if header.fcm != FCM_FIELD_INTERLACE {
        return Err(invalid("decode_field_picture on a non-field picture"));
    }
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    intra::validate_planes(width, height, output)?;
    let mbw = width.div_ceil(16);
    let full_mbh = height.div_ceil(16).next_multiple_of(2);
    let stride = mbw * 2 + 1;
    let blocks = stride * (full_mbh * 2 + 1);
    let mbs = mbw * full_mbh;
    if parity > 1
        || field_index > 1
        || grid.mbw != mbw
        || grid.full_mbh != full_mbh
        || grid.field_mbh != full_mbh / 2
        || grid.b8stride != stride
        || grid.mb_stride != mbw
        || grid.mv.iter().any(|v| v.len() < blocks)
        || grid.mv_f.iter().any(|v| v.len() < blocks)
        || grid.intra_block.len() < blocks
        || grid.mb_intra.len() < mbs
        || grid.cbp.len() < mbs
        || grid.intra_mb.len() < mbs
        || grid.ttblk.len() < mbs
        || grid.mb_mv.len() < mbs
        || grid.mb_cmv.len() < mbs
        || grid.mb_mv_f.len() < mbs * 4
        || grid.mb_cmv_f.len() < mbs
        || grid.mb_fourmv.len() < mbs
        || grid.qscale.len() < mbs
    {
        return Err(invalid("VC-1 incompatible field grid"));
    }
    // Frame references omit the bottom sentinel row that FieldGrid owns;
    // field prediction only indexes actual block rows in either layout.
    let reference_blocks = stride * full_mbh * 2;
    for reference in last.into_iter().chain(next) {
        intra::validate_planes(width, height, &reference.planes)?;
        if reference.mbw != mbw
            || reference.mbh != full_mbh
            || reference.mv.len() < reference_blocks
            || reference.mv_f.len() < reference_blocks
            || reference.mb_intra.len() < mbs
        {
            return Err(invalid("VC-1 incompatible field reference grid"));
        }
    }
    if let Some(planes) = current_field {
        intra::validate_planes(width, height, planes)?;
    }
    grid.set_field(field_index);
    grid.numref = header.numref;
    let mbw = grid.mbw;
    let field_mbh = grid.field_mbh;
    let qscale = header.pq as i32;
    let quarter = match header.mv_mode {
        Some(MvMode::HpelBilin) | Some(MvMode::Hpel) => false,
        _ => true,
    };
    let mspel = header.mv_mode != Some(MvMode::HpelBilin);
    let ctx = ScaleCtx {
        cur_field_type: header.cur_field_type,
        quarter,
        range_x: header.range_x,
        range_y: header.range_y,
        b_picture: header.picture_type == PictureType::B,
        second_field: field_index == 1,
        refdist: header.refdist,
        frfd: header.frfd,
        brfd: header.brfd,
    };
    let unescaped = crate::unescape(payload);
    let mut br = BitReader::new_at(&unescaped, bit_offset)?;
    let mbmode_table = table(header)?;
    let field_height = field_mbh * 16;
    let uv_width_out = output.width / 2;
    let uv_field_height = field_mbh * 8;
    // The reference filters the woven frame in place; its frame buffers carry
    // padding below the last row, which the 8-tap filter reads. Keep the same
    // zeroed padding at the end of the field plane so the filter decisions at
    // the bottom edge match.
    const FILTER_PAD: usize = 8;
    let mut field_out = Planes {
        width: output.width,
        height: field_height + FILTER_PAD,
        y: vec![0; output.width * (field_height + FILTER_PAD)],
        u: vec![0; uv_width_out * (uv_field_height + FILTER_PAD)],
        v: vec![0; uv_width_out * (uv_field_height + FILTER_PAD)],
    };
    let mut intra_state = intra::State::new(header, entry, output.width, field_height);
    // Intra blocks of a field-coded P/B picture use the interlaced 8x8 scan.
    intra_state.set_field_scan(
        header.picture_type == PictureType::P || header.picture_type == PictureType::B,
    );

    intra_state.esc3_level_length = esc3.level_length;
    intra_state.esc3_run_length = esc3.run_length;
    let mut intra_records: Vec<(usize, usize, [bool; 6])> = Vec::new();
    if esc3.level_length == 0 {
        // per-picture reset only for the level width
    }
    intra_state.esc3_level_length = 0;

    let padded_last = [
        last.map(|r| Pad::new(&extract_field(&r.planes, 0))),
        last.map(|r| Pad::new(&extract_field(&r.planes, 1))),
    ];
    let padded_next = [
        next.map(|r| Pad::new(&extract_field(&r.planes, 0))),
        next.map(|r| Pad::new(&extract_field(&r.planes, 1))),
    ];
    // The only field available while the second field is decoded is the first
    // one; it lives on the opposite row parity of the woven output frame.
    let padded_current = current_field.map(|planes| Pad::new(&extract_field(planes, 1 - parity)));
    let width = output.width;
    let uv_width = width / 2;
    let stride = width;
    let uv_stride = uv_width;
    let (out_y, out_u, out_v) = (&mut field_out.y, &mut field_out.u, &mut field_out.v);
    let mut env = McEnv {
        last: [padded_last[0].as_ref(), padded_last[1].as_ref()],
        next: [padded_next[0].as_ref(), padded_next[1].as_ref()],
        current: padded_current.as_ref(),
        field_index,
        cur_ft: parity,
        rnd: header.rnd,
        mspel,
        fastuvmc: entry.fastuvmc,
        out_y,
        out_u,
        out_v,
        stride,
        uv_stride,
    };

    for mby in 0..field_mbh {
        for mbx in 0..mbw {
            let mb = grid.field_mb_offset + mby * mbw + mbx;
            let fourmv;
            let mut is_intra = [false; 6];
            let is_coded = [false; 6];
            let mut block_cbp = 0u32;
            let mut block_tt = 0u32;
            let mut block_intra = 0u8;
            let mut mquant = qscale;

            if header.picture_type == PictureType::P {
                let idx = vlc::decode(&mut br, mbmode_table)?;
                if idx <= 1 {
                    is_intra = [true; 6];
                    mquant = apply_dquant(&mut br, header, entry, mquant, mbx, mby, field_mbh);
                    intra_state.set_qscale(mbx, mby, mquant as i16);
                    grid.qscale[mb] = mquant as i16;
                    let ac_pred = br.read_bool()?;
                    intra_state.set_ac_pred(ac_pred);
                    let has_coeffs = idx & 1 != 0;
                    let cbp = if has_coeffs {
                        1 + vlc::decode(
                            &mut br,
                            &idata::vc1_icbpcy_p[(header.icbp_table & 7) as usize][..],
                        )? as u32
                    } else {
                        0
                    };
                    for i in 0..6usize {
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        if i < 4 {
                            // The reference marks the current block as intra
                            // before it derives neighbour availability, so the
                            // second luma block already sees the first one.
                            let bi = grid.block_index(i, mbx, mby) + grid.field_block_offset;
                            grid.intra_block[bi] = 1;
                        }
                        set_avail(&mut intra_state, grid, mbx, mby, i);
                        let (plane, n) = block_place(i);
                        intra_state.decode_block(
                            &mut br,
                            plane,
                            mbx,
                            mby,
                            n,
                            coded,
                            mquant,
                            intra_table_inter(header, i),
                        )?;
                    }
                    intra_records.push((mbx, mby, is_intra));
                    block_cbp = 0x00FF_FFFF;
                    block_intra = 0x3F;
                    grid.mb_intra[mb] = 0x3F;
                    for n in 0..4 {
                        let bi = grid.block_index(n, mbx, mby) + grid.field_block_offset;
                        grid.intra_block[bi] = 1;
                        grid.mv[0][bi] = [0, 0];
                        grid.mv[1][bi] = [0, 0];
                        grid.mv_f[0][bi] = 0;
                        grid.mv_f[1][bi] = 0;
                        grid.mb_mv[mb][n] = [0, 0];
                        grid.mb_mv_f[mb * 4 + n] = 0;
                    }
                    grid.mb_cmv[mb] = [0, 0];
                    grid.mb_cmv_f[mb] = 0;
                    grid.cbp[mb] = block_cbp;
                    grid.intra_mb[mb] = block_intra;
                    grid.ttblk[mb] = block_tt;
                    continue;
                }
                fourmv = idx > 5;
                grid.mb_fourmv[mb] = u8::from(fourmv);
                let mut first_block = true;
                let mut ttmb = header.ttfrm as i32;
                if fourmv {
                    let pattern = vlc::decode(
                        &mut br,
                        &idata::vc1_4mv_block_pattern[(header.fourmv_table & 3) as usize][..],
                    )?;
                    for n in 0..4 {
                        let (dmv_x, dmv_y, pred_flag) = if pattern & (8 >> n) != 0 {
                            decode_mvdata(&mut br, header)?
                        } else {
                            (0, 0, 0)
                        };
                        pred_mv(
                            &mut br, grid, header, &ctx, mbx, mby, n, dmv_x, dmv_y, false,
                            pred_flag, 0,
                        )?;
                        mc_4mv_luma(&mut env, grid, mbx, mby, n, 0);
                    }
                    mc_4mv_chroma(&mut env, grid, mbx, mby, 0);
                } else {
                    let (dmv_x, dmv_y, pred_flag) = if idx & 1 != 0 {
                        decode_mvdata(&mut br, header)?
                    } else {
                        (0, 0, 0)
                    };
                    pred_mv(
                        &mut br, grid, header, &ctx, mbx, mby, 0, dmv_x, dmv_y, true, pred_flag, 0,
                    )?;
                    mc_1mv(&mut env, grid, mbx, mby, 0);
                }
                for n in 0..4 {
                    let bi = grid.block_index(n, mbx, mby) + grid.field_block_offset;
                    grid.intra_block[bi] = 0;
                }
                let has_coeffs = if fourmv { idx & 1 != 0 } else { idx & 2 == 0 };
                let cbp = if has_coeffs {
                    1 + vlc::decode(
                        &mut br,
                        &idata::vc1_icbpcy_p[(header.icbp_table & 7) as usize][..],
                    )? as u32
                } else {
                    0
                };
                if cbp != 0 {
                    mquant = apply_dquant(&mut br, header, entry, mquant, mbx, mby, field_mbh);
                }
                grid.qscale[mb] = mquant as i16;
                if !header.ttmbf && cbp != 0 {
                    ttmb = vlc::decode(&mut br, &crate::interdata::vc1_ttmb[header.tt_index()])?
                        as i32;
                }
                let mut first = first_block;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let (pat, tt) = decode_block_i(
                        &mut br,
                        header,
                        &mut intra_state,
                        mquant,
                        ttmb,
                        first,
                        &mut env,
                        grid,
                        mbx,
                        mby,
                        i,
                        false,
                    )?;
                    block_cbp |= pat << (i * 4);
                    block_tt |= u32::from(tt) << (i * 4);
                    if !header.ttmbf && ttmb < 8 {
                        ttmb = -1;
                    }
                    first = false;
                }
                let _ = first_block;
                first_block = false;
                let _ = first_block;
                grid.mb_intra[mb] = 0;
                grid.cbp[mb] = block_cbp;
                grid.intra_mb[mb] = block_intra;
                grid.ttblk[mb] = block_tt;
            } else if header.picture_type == PictureType::B {
                let idx = vlc::decode(&mut br, mbmode_table)?;
                if idx <= 1 {
                    is_intra = [true; 6];
                    mquant = apply_dquant(&mut br, header, entry, mquant, mbx, mby, field_mbh);
                    intra_state.set_qscale(mbx, mby, mquant as i16);
                    grid.qscale[mb] = mquant as i16;
                    let ac_pred = br.read_bool()?;
                    intra_state.set_ac_pred(ac_pred);
                    let has_coeffs = idx & 1 != 0;
                    let cbp = if has_coeffs {
                        1 + vlc::decode(
                            &mut br,
                            &idata::vc1_icbpcy_p[(header.icbp_table & 7) as usize][..],
                        )? as u32
                    } else {
                        0
                    };
                    for i in 0..6usize {
                        let coded = (cbp >> (5 - i)) & 1 != 0;
                        if i < 4 {
                            // The reference marks the current block as intra
                            // before it derives neighbour availability, so the
                            // second luma block already sees the first one.
                            let bi = grid.block_index(i, mbx, mby) + grid.field_block_offset;
                            grid.intra_block[bi] = 1;
                        }
                        set_avail(&mut intra_state, grid, mbx, mby, i);
                        let (plane, n) = block_place(i);
                        intra_state.decode_block(
                            &mut br,
                            plane,
                            mbx,
                            mby,
                            n,
                            coded,
                            mquant,
                            intra_table_inter(header, i),
                        )?;
                    }
                    intra_records.push((mbx, mby, is_intra));
                    block_cbp = 0x00FF_FFFF;
                    block_intra = 0x3F;
                    grid.mb_intra[mb] = 0x3F;
                    for n in 0..4 {
                        let bi = grid.block_index(n, mbx, mby) + grid.field_block_offset;
                        grid.intra_block[bi] = 1;
                        grid.mv[0][bi] = [0, 0];
                        grid.mv[1][bi] = [0, 0];
                        grid.mv_f[0][bi] = 0;
                        grid.mv_f[1][bi] = 0;
                        grid.mb_mv[mb][n] = [0, 0];
                        grid.mb_mv_f[mb * 4 + n] = 0;
                    }
                    grid.mb_cmv[mb] = [0, 0];
                    grid.mb_cmv_f[mb] = 0;
                    grid.cbp[mb] = block_cbp;
                    grid.intra_mb[mb] = block_intra;
                    grid.ttblk[mb] = block_tt;
                    continue;
                }
                fourmv = idx > 5;
                let fwd = if let Some(plane) = header.forward.as_ref() {
                    if plane.raw {
                        br.read_bool()?
                    } else {
                        plane.get(mbx, mby, mbw)
                    }
                } else {
                    false
                };
                let mut bmvtype = if fwd { BMV_FORWARD } else { BMV_BACKWARD };
                let mut first_block = true;
                let mut ttmb = header.ttfrm as i32;
                if fourmv {
                    if fwd {
                        bmvtype = BMV_FORWARD;
                    }
                    let pattern = vlc::decode(
                        &mut br,
                        &idata::vc1_4mv_block_pattern[(header.fourmv_table & 3) as usize][..],
                    )?;
                    for n in 0..4 {
                        let (dmv_x, dmv_y, pred_flag) = if pattern & (8 >> n) != 0 {
                            decode_mvdata(&mut br, header)?
                        } else {
                            (0, 0, 0)
                        };
                        let mut dx = [0i32; 2];
                        let mut dy = [0i32; 2];
                        let mut pf = [0u8; 2];
                        let d = usize::from(bmvtype == BMV_BACKWARD);
                        dx[d] = dmv_x;
                        dy[d] = dmv_y;
                        pf[d] = pred_flag;
                        pred_b_mv_intfi(
                            &mut br, grid, header, &ctx, mbx, mby, n, dx, dy, false, pf, bmvtype,
                            last, next,
                        )?;
                        mc_4mv_luma(
                            &mut env,
                            grid,
                            mbx,
                            mby,
                            n,
                            usize::from(bmvtype == BMV_BACKWARD),
                        );
                    }
                    mc_4mv_chroma(
                        &mut env,
                        grid,
                        mbx,
                        mby,
                        usize::from(bmvtype == BMV_BACKWARD),
                    );
                } else {
                    let mut dmv_x = [0i32; 2];
                    let mut dmv_y = [0i32; 2];
                    let mut pred_flag = [0u8; 2];
                    let mut interpmvp = false;
                    if !fwd {
                        bmvtype = match decode012(&mut br)? {
                            0 => BMV_BACKWARD,
                            1 => BMV_DIRECT,
                            _ => {
                                interpmvp = br.read_bool()?;
                                BMV_INTERPOLATED
                            }
                        };
                    }
                    if bmvtype != BMV_DIRECT && idx & 1 != 0 {
                        let d = usize::from(bmvtype == BMV_BACKWARD);
                        let (x, y, f) = decode_mvdata(&mut br, header)?;
                        dmv_x[d] = x;
                        dmv_y[d] = y;
                        pred_flag[d] = f;
                    }
                    if interpmvp {
                        let (x, y, f) = decode_mvdata(&mut br, header)?;
                        dmv_x[1] = x;
                        dmv_y[1] = y;
                        pred_flag[1] = f;
                    }
                    pred_b_mv_intfi(
                        &mut br, grid, header, &ctx, mbx, mby, 0, dmv_x, dmv_y, true, pred_flag,
                        bmvtype, last, next,
                    )?;
                    if bmvtype == BMV_BACKWARD
                        || bmvtype == BMV_INTERPOLATED
                        || bmvtype == BMV_DIRECT
                    {
                        // The helper above only computed the first direction; do
                        // the other one explicitly below.
                    }
                    match bmvtype {
                        BMV_FORWARD => mc_1mv(&mut env, grid, mbx, mby, 0),
                        BMV_BACKWARD => mc_1mv(&mut env, grid, mbx, mby, 1),
                        _ => {
                            mc_1mv(&mut env, grid, mbx, mby, 0);
                            mc_interp(&mut env, grid, mbx, mby);
                        }
                    }
                }
                for n in 0..4 {
                    let bi = grid.block_index(n, mbx, mby) + grid.field_block_offset;
                    grid.intra_block[bi] = 0;
                }
                let has_coeffs = if fourmv { idx & 1 != 0 } else { idx & 2 == 0 };
                let cbp = if has_coeffs {
                    1 + vlc::decode(
                        &mut br,
                        &idata::vc1_icbpcy_p[(header.icbp_table & 7) as usize][..],
                    )? as u32
                } else {
                    0
                };
                if cbp != 0 {
                    mquant = apply_dquant(&mut br, header, entry, mquant, mbx, mby, field_mbh);
                }
                grid.qscale[mb] = mquant as i16;
                if !header.ttmbf && cbp != 0 {
                    ttmb = vlc::decode(&mut br, &crate::interdata::vc1_ttmb[header.tt_index()])?
                        as i32;
                }
                let mut first = first_block;
                for i in 0..6usize {
                    if (cbp >> (5 - i)) & 1 == 0 {
                        continue;
                    }
                    let (pat, tt) = decode_block_i(
                        &mut br,
                        header,
                        &mut intra_state,
                        mquant,
                        ttmb,
                        first,
                        &mut env,
                        grid,
                        mbx,
                        mby,
                        i,
                        false,
                    )?;
                    block_cbp |= pat << (i * 4);
                    block_tt |= u32::from(tt) << (i * 4);
                    if !header.ttmbf && ttmb < 8 {
                        ttmb = -1;
                    }
                    first = false;
                }
                let _ = first_block;
                first_block = false;
                let _ = first_block;
                grid.mb_intra[mb] = 0;
                grid.cbp[mb] = block_cbp;
                grid.intra_mb[mb] = block_intra;
                grid.ttblk[mb] = block_tt;
            } else if header.picture_type == PictureType::I
                || header.picture_type == PictureType::Bi
            {
                let mut cbp = vlc::decode(&mut br, &tables::MB_I_TABLE)? as u32;
                if cbp >= 64 {
                    return Err(invalid("invalid intra CBP symbol"));
                }
                let ac_pred = match header.acpred.as_ref() {
                    Some(plane) if plane.raw => br.read_bool()?,
                    Some(plane) => plane.get(mbx, mby, mbw),
                    None => false,
                };
                // MQUANT follows CBPCY and ACPRED (vc1_decode_i_blocks_adv).
                mquant = apply_dquant(&mut br, header, entry, mquant, mbx, mby, field_mbh);
                intra_state.set_qscale(mbx, mby, mquant as i16);
                grid.qscale[mb] = mquant as i16;
                intra_state.set_ac_pred(ac_pred);
                for k in 0..6usize {
                    let mut val = (cbp >> (5 - k)) & 1;
                    if k < 4 {
                        val = u32::from(intra::coded_block_pred(
                            &mut intra_state,
                            mbx,
                            mby,
                            k,
                            val as u8,
                        ));
                        cbp |= val << (5 - k);
                    }
                    let (plane, n) = block_place(k);
                    intra_state.decode_block(
                        &mut br,
                        plane,
                        mbx,
                        mby,
                        n,
                        val != 0,
                        mquant,
                        intra_table_i(header, k),
                    )?;
                }
                for n in 0..4 {
                    let bi = grid.block_index(n, mbx, mby) + grid.field_block_offset;
                    grid.intra_block[bi] = 1;
                    grid.mv[0][bi] = [0, 0];
                    grid.mv[1][bi] = [0, 0];
                    grid.mv_f[0][bi] = 0;
                    grid.mv_f[1][bi] = 0;
                    grid.mb_mv[mb][n] = [0, 0];
                    grid.mb_mv_f[mb * 4 + n] = 0;
                }
                grid.mb_intra[mb] = 0x3F;
                grid.mb_cmv[mb] = [0, 0];
                grid.mb_cmv_f[mb] = 0;
                grid.cbp[mb] = 0x00FF_FFFF;
                grid.intra_mb[mb] = 0x3F;
                grid.ttblk[mb] = 0;
                intra_records.push((mbx, mby, [true; 6]));
            }
            let _ = (is_intra, is_coded);
        }
    }

    if !intra_records.is_empty() {
        for (mbx, mby, flags) in intra_records {
            for n in 0..4usize {
                if !flags[n] {
                    continue;
                }
                let block = intra_state.block(intra::Plane::Luma, mbx, mby, n);
                let x = mbx * 16 + (n & 1) * 8;
                let fy = mby * 16 + (n >> 1) * 8;
                put_field_block(&block, &mut field_out.y, stride, x, fy);
            }
            if flags[4] {
                let block = intra_state.block(intra::Plane::U, mbx, mby, 4);
                put_field_block(&block, &mut field_out.u, uv_stride, mbx * 8, mby * 8);
            }
            if flags[5] {
                let block = intra_state.block(intra::Plane::V, mbx, mby, 5);
                put_field_block(&block, &mut field_out.v, uv_stride, mbx * 8, mby * 8);
            }
        }
    }
    esc3.run_length = intra_state.esc3_run_length;
    esc3.level_length = intra_state.esc3_level_length;

    if entry.loop_filter {
        let uv_width = output.width / 2;
        match header.picture_type {
            PictureType::I | PictureType::Bi => intra::loop_filter_frame(
                &mut field_out.y,
                &mut field_out.u,
                &mut field_out.v,
                output.width,
                field_height,
                header.pq as i32,
            ),
            PictureType::P => {
                let start = grid.field_mb_offset;
                let end = start + field_mbh * mbw;
                crate::inter::p_loop_filter_frame(
                    &mut field_out.y,
                    &mut field_out.u,
                    &mut field_out.v,
                    output.width,
                    uv_width,
                    mbw,
                    field_mbh,
                    header.pq as i32,
                    &grid.cbp[start..end],
                    &grid.intra_mb[start..end],
                    &grid.ttblk[start..end],
                    &grid.mb_mv[start..end],
                    &grid.mb_cmv[start..end],
                    Some(&grid.mb_mv_f[start * 4..end * 4]),
                    Some(&grid.mb_cmv_f[start..end]),
                    None,
                );
            }
            PictureType::B => b_intfi_loop_filter_frame(
                &mut field_out.y,
                &mut field_out.u,
                &mut field_out.v,
                output.width,
                uv_width,
                mbw,
                field_mbh,
                header.pq as i32,
                &grid.cbp[grid.field_mb_offset..grid.field_mb_offset + field_mbh * mbw],
                &grid.ttblk[grid.field_mb_offset..grid.field_mb_offset + field_mbh * mbw],
            ),
            _ => {}
        }
    }
    let frame_height = output.height;
    let field_rows = frame_height.div_ceil(2);
    for r in 0..field_rows.min(field_out.height) {
        let dst_row = 2 * r + parity as usize;
        if dst_row < frame_height {
            output.y[dst_row * width..(dst_row + 1) * width]
                .copy_from_slice(&field_out.y[r * width..(r + 1) * width]);
        }
    }
    let uv_frame_height = frame_height / 2;
    let uv_field_rows = uv_frame_height.div_ceil(2);
    for r in 0..uv_field_rows.min(field_out.height / 2) {
        let dst_row = 2 * r + parity as usize;
        if dst_row < uv_frame_height {
            output.u[dst_row * uv_width..(dst_row + 1) * uv_width]
                .copy_from_slice(&field_out.u[r * uv_width..(r + 1) * uv_width]);
            output.v[dst_row * uv_width..(dst_row + 1) * uv_width]
                .copy_from_slice(&field_out.v[r * uv_width..(r + 1) * uv_width]);
        }
    }
    Ok(())
}

fn apply_dquant(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    entry: &EntryPoint,
    mquant: i32,
    mbx: usize,
    mby: usize,
    _field_mbh: usize,
) -> i32 {
    if !header.dquantfrm {
        return mquant;
    }
    let geometry = crate::advanced::MbGeometry::for_field(entry.coded_width, entry.coded_height);
    intra::get_mquant(br, header, entry, mbx, mby, geometry).unwrap_or(mquant)
}

fn block_place(i: usize) -> (intra::Plane, usize) {
    match i {
        0..=3 => (intra::Plane::Luma, i),
        4 => (intra::Plane::U, 4),
        _ => (intra::Plane::V, 4),
    }
}

fn intra_table_i(header: &AdvancedFrameHeader, i: usize) -> usize {
    if i < 4 {
        crate::intra::ac_codingset(false, header.y_ac_table_index, header.pqindex)
    } else {
        crate::intra::ac_codingset(true, header.c_ac_table_index, header.pqindex)
    }
}

fn intra_table_inter(header: &AdvancedFrameHeader, i: usize) -> usize {
    // The reference selects the intra luma table from C_AC_TAB in P/B pictures
    // (vc1_decode_p_blocks), unlike an I picture which uses Y_AC_TAB.
    if i < 4 {
        crate::intra::ac_codingset(false, header.c_ac_table_index, header.pqindex)
    } else {
        crate::intra::ac_codingset(true, header.c_ac_table_index, header.pqindex)
    }
}

fn set_avail(state: &mut intra::State, grid: &FieldGrid, mbx: usize, mby: usize, i: usize) {
    let mb = grid.field_mb_offset + mby * grid.mbw + mbx;
    let (above, left) = if i < 4 {
        let index = grid.block_index(i, mbx, mby) + grid.field_block_offset;
        let above_valid =
            (mby > 0 || i == 2 || i == 3) && grid.intra_block[index - grid.b8stride] != 0;
        let left_valid = (mbx > 0 || i == 1 || i == 3) && grid.intra_block[index - 1] != 0;
        (above_valid, left_valid)
    } else {
        let above = mby > 0
            && grid.mb_intra[grid.field_mb_offset + (mby - 1) * grid.mbw + mbx] & (1 << i) != 0;
        let left = mbx > 0 && grid.mb_intra[mb + grid.mb_stride - 1 - grid.mbw] & (1 << i) != 0;
        (above, left)
    };
    state.set_avail(above, left);
}

fn put_field_block(block: &[i16; 64], dst: &mut [u8], stride: usize, x: usize, y: usize) {
    crate::intra::put_block(block, dst, stride, x, y);
}

#[allow(clippy::too_many_arguments)]
fn decode_block_i(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    state: &mut intra::State,
    mquant: i32,
    ttmb: i32,
    first_block: bool,
    env: &mut McEnv,
    grid: &mut FieldGrid,
    mbx: usize,
    mby: usize,
    i: usize,
    _b: bool,
) -> Result<(u32, u8)> {
    let codingset = crate::intra::ac_codingset(true, header.c_ac_table_index, header.pqindex);
    let stride = if i < 4 { env.stride } else { env.uv_stride };
    let x = if i < 4 {
        mbx * 16 + (i & 1) * 8
    } else {
        mbx * 8
    };
    let fy = if i < 4 {
        mby * 16 + (i >> 1) * 8
    } else {
        mby * 8
    };
    let buffer = if i < 4 {
        &mut *env.out_y
    } else if i == 4 {
        &mut *env.out_u
    } else {
        &mut *env.out_v
    };
    let start = fy * stride + x;
    let (pat, tt) = crate::inter::decode_inter_block(
        br,
        false,
        true,
        header,
        &mut state.esc3_level_length,
        &mut state.esc3_run_length,
        mquant,
        codingset,
        ttmb,
        first_block,
        &mut buffer[start..],
        stride,
        header.tt_index(),
    )?;
    let bi = if i < 4 {
        grid.block_index(i, mbx, mby) + grid.field_block_offset
    } else {
        0
    };
    if i < 4 {
        grid.intra_block[bi] = 0;
    }
    Ok((pat, tt))
}

const BMV_BACKWARD: u8 = 0;
const BMV_FORWARD: u8 = 1;
const BMV_INTERPOLATED: u8 = 2;
const BMV_DIRECT: u8 = 3;

#[allow(clippy::too_many_arguments)]
fn pred_b_mv_intfi(
    br: &mut BitReader,
    grid: &mut FieldGrid,
    header: &AdvancedFrameHeader,
    ctx: &ScaleCtx,
    mbx: usize,
    mby: usize,
    n: usize,
    dmv_x: [i32; 2],
    dmv_y: [i32; 2],
    mv1: bool,
    pred_flag: [u8; 2],
    bmvtype: u8,
    _last: Option<&FieldRef>,
    next: Option<&FieldRef>,
) -> Result<()> {
    if bmvtype == BMV_DIRECT {
        let next = match next {
            Some(r) => r,
            None => return Err(invalid("direct B macroblock without a next reference")),
        };
        let mb = grid.field_mb_offset + mby * grid.mbw + mbx;
        let index = grid.block_index(0, mbx, mby) + grid.field_block_offset;
        let (mv0, mv1v, f) = if next.mb_intra[mb] == 0 {
            let m = next.mv[index];
            let q = ctx.quarter;
            let m0 = [
                scale_mv(m[0] as i32, header.bfraction, false, q) as i16,
                scale_mv(m[1] as i32, header.bfraction, false, q) as i16,
            ];
            let m1 = [
                scale_mv(m[0] as i32, header.bfraction, true, q) as i16,
                scale_mv(m[1] as i32, header.bfraction, true, q) as i16,
            ];
            let mut total = 0;
            for k in 0..4 {
                total += next.mv_f[grid.block_index(k, mbx, mby) + grid.field_block_offset] as i32;
            }
            (m0, m1, u8::from(total > 2))
        } else {
            ([0, 0], [0, 0], 0)
        };
        for k in 0..4 {
            let i = grid.block_index(k, mbx, mby) + grid.field_block_offset;
            grid.mv[0][i] = mv0;
            grid.mv[1][i] = mv1v;
            grid.mv_f[0][i] = f;
            grid.mv_f[1][i] = f;
        }
        return Ok(());
    }
    if bmvtype == BMV_INTERPOLATED {
        pred_mv(
            br,
            grid,
            header,
            ctx,
            mbx,
            mby,
            0,
            dmv_x[0],
            dmv_y[0],
            true,
            pred_flag[0],
            0,
        )?;
        pred_mv(
            br,
            grid,
            header,
            ctx,
            mbx,
            mby,
            0,
            dmv_x[1],
            dmv_y[1],
            true,
            pred_flag[1],
            1,
        )?;
        return Ok(());
    }
    let dir = usize::from(bmvtype == BMV_BACKWARD);
    if dir == 1 {
        pred_mv(
            br,
            grid,
            header,
            ctx,
            mbx,
            mby,
            n,
            dmv_x[1],
            dmv_y[1],
            mv1,
            pred_flag[1],
            1,
        )?;
        if n == 3 || mv1 {
            pred_mv(
                br, grid, header, ctx, mbx, mby, 0, dmv_x[0], dmv_y[0], true, 0, 0,
            )?;
        }
    } else {
        pred_mv(
            br,
            grid,
            header,
            ctx,
            mbx,
            mby,
            n,
            dmv_x[0],
            dmv_y[0],
            mv1,
            pred_flag[0],
            0,
        )?;
        if n == 3 || mv1 {
            pred_mv(
                br, grid, header, ctx, mbx, mby, 0, dmv_x[1], dmv_y[1], true, 0, 1,
            )?;
        }
    }
    Ok(())
}

/// B-picture field loop filter (SMPTE 421M 8.6). Unlike the I/P filters it
/// never compares motion vectors; the coded-block pattern and transform type
/// decide the filtered edges. The order below mirrors the reference decoder's
/// one-row/one-column trailing schedule.
#[allow(clippy::too_many_arguments)]
fn b_v_mb(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbx: usize,
    mby: usize,
    pq: i32,
    cbp: &[u32],
    ttblk: &[u32],
    bottom_edge: bool,
) {
    let mb = mby * mbw + mbx;
    for i in 0..6usize {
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
        let block_cbp = (cbp[mb] >> (i * 4)) & 0xF;
        if !(bottom_edge && i >= 2) {
            let base = ((ypos + 8) * stride + x) as isize;
            crate::intra::v_filter(buf, base, stride, 8, pq);
        }
        let tt = (ttblk[mb] >> (i * 4)) & 0xF;
        if tt == u32::from(crate::interdata::TT_4X4) || tt == u32::from(crate::interdata::TT_8X4) {
            let inner = ((ypos + 4) * stride + x) as isize;
            let idx = (block_cbp | (block_cbp >> 2)) & 3;
            if idx & 1 != 0 {
                crate::intra::v_filter(buf, inner + 4, stride, 4, pq);
            }
            if idx & 2 != 0 {
                crate::intra::v_filter(buf, inner, stride, 4, pq);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn b_h_mb(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbx: usize,
    mby: usize,
    pq: i32,
    cbp: &[u32],
    ttblk: &[u32],
    right_edge: bool,
) {
    let mb = mby * mbw + mbx;
    for i in 0..6usize {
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
        let block_cbp = (cbp[mb] >> (i * 4)) & 0xF;
        if !(right_edge && (i & 5) != 0) {
            let base = (ypos * stride + x + 8) as isize;
            crate::intra::h_filter(buf, base, stride, 8, pq);
        }
        let tt = (ttblk[mb] >> (i * 4)) & 0xF;
        if tt == u32::from(crate::interdata::TT_4X4) || tt == u32::from(crate::interdata::TT_4X8) {
            let inner = (ypos * stride + x + 4) as isize;
            let idx = (block_cbp | (block_cbp >> 1)) & 5;
            if idx & 1 != 0 {
                crate::intra::h_filter(buf, inner + 4 * stride as isize, stride, 4, pq);
            }
            if idx & 4 != 0 {
                crate::intra::h_filter(buf, inner, stride, 4, pq);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn b_intfi_loop_filter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    y_stride: usize,
    uv_stride: usize,
    mbw: usize,
    mbh: usize,
    pq: i32,
    cbp: &[u32],
    ttblk: &[u32],
) {
    for mby in 0..mbh {
        for mbx in 0..mbw {
            if mby > 0 {
                b_v_mb(
                    y,
                    u,
                    v,
                    y_stride,
                    uv_stride,
                    mbw,
                    mbx,
                    mby - 1,
                    pq,
                    cbp,
                    ttblk,
                    false,
                );
            }
            if mby + 1 == mbh {
                b_v_mb(
                    y, u, v, y_stride, uv_stride, mbw, mbx, mby, pq, cbp, ttblk, true,
                );
            }
            if mby > 0 {
                if mbx > 0 {
                    b_h_mb(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbw,
                        mbx - 1,
                        mby - 1,
                        pq,
                        cbp,
                        ttblk,
                        false,
                    );
                }
                if mbx + 1 == mbw {
                    b_h_mb(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbw,
                        mbw - 1,
                        mby - 1,
                        pq,
                        cbp,
                        ttblk,
                        true,
                    );
                }
            }
            if mby + 1 == mbh {
                if mbx > 0 {
                    b_h_mb(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbw,
                        mbx - 1,
                        mby,
                        pq,
                        cbp,
                        ttblk,
                        false,
                    );
                }
                if mbx + 1 == mbw {
                    b_h_mb(
                        y,
                        u,
                        v,
                        y_stride,
                        uv_stride,
                        mbw,
                        mbw - 1,
                        mby,
                        pq,
                        cbp,
                        ttblk,
                        true,
                    );
                }
            }
        }
    }
}

/// Combine the two field grids/// Combine the two field grids of a picture into the reference metadata a B
/// picture needs.
pub fn finish_ref(planes: Planes, grid: &FieldGrid) -> FieldRef {
    // The reference keeps motion_val[1] for direct B pictures. A field P
    // picture only fills it for 1-MV macroblocks; 4-MV field macroblocks leave
    // it at zero, so mirror that here instead of exposing all four luma MVs.
    let mut mv = grid.mv[0].clone();
    for mby in 0..grid.full_mbh {
        for mbx in 0..grid.mbw {
            if grid.mb_fourmv[mby * grid.mbw + mbx] == 0 {
                continue;
            }
            // The reference stores the chroma motion vector of a 4-MV field
            // macroblock in motion_val[1][0] and leaves the other three luma
            // slots untouched, which direct B pictures then reuse.
            let (local_mby, offset) = if mby >= grid.field_mbh {
                (mby - grid.field_mbh, grid.b8stride * grid.field_mbh * 2)
            } else {
                (mby, 0)
            };
            let (tx, ty, _) = get_luma_mv_at(grid, 0, mbx, local_mby, offset);
            for n in 0..4 {
                mv[grid.block_index(n, mbx, mby)] = if n == 0 {
                    [tx as i16, ty as i16]
                } else {
                    [0, 0]
                };
            }
        }
    }
    FieldRef {
        mbw: grid.mbw,
        mbh: grid.full_mbh,
        planes,
        mv,
        mv_f: grid.mv_f[0].clone(),
        mb_intra: grid.mb_intra.clone(),
    }
}
