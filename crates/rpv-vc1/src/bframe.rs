#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]
//! VC-1 Advanced-profile progressive B pictures (SMPTE 421M 7.1.3, 8.4).
//!
//! The macroblock layer follows the reference decoder's `vc1_decode_b_mb`:
//! direct/skip bitplanes, BMVTYPE, interpolated macroblocks with a second
//! MVDATA, intra macroblocks, DQUANT and the variable-size transform. Motion
//! compensation reads the two anchors through the same edge window as the P
//! path; interpolated prediction averages the backward prediction into the
//! forward one. The picture is reconstructed on whole macroblock rows, then
//! filtered with the intra-style in-loop filter and cropped.

use crate::advanced::{AdvancedFrameHeader, MbGeometry, MvMode};
use crate::bits::BitReader;
use crate::dsp;
use crate::inter::{self, MvGrid, PAD, decode_cbp_p, mid_pred, pad_plane};
use crate::interdata;
use crate::intra::{self, Planes};
use crate::vlc;
use crate::{EntryPoint, PictureType, invalid};
use rpv_core::Result;

struct Reference {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
    width: usize,
    height: usize,
}

impl Reference {
    fn new(planes: &Planes) -> Self {
        let (width, height) = (planes.width, planes.height);
        Self {
            y: pad_plane(&planes.y, width, height, width),
            u: pad_plane(&planes.u, width / 2, height / 2, width / 2),
            v: pad_plane(&planes.v, width / 2, height / 2, width / 2),
            y_stride: width + PAD * 2,
            uv_stride: width / 2 + PAD * 2,
            width,
            height,
        }
    }
}

struct Mc {
    quarter_sample: bool,
    rnd: bool,
    fastuvmc: bool,
}

impl Mc {
    /// Predict the 16x16 luma and both 8x8 chroma blocks of macroblock
    /// (`mbx`, `mby`) from `r`, writing or averaging into `out`.
    fn predict(
        &self,
        r: &Reference,
        out: &mut Planes,
        stride: usize,
        mbx: usize,
        mby: usize,
        mv: [i16; 2],
        average: bool,
    ) {
        let (mx, my) = (mv[0] as i32, mv[1] as i32);
        // Advanced-profile edge window (vc1_mc_1mv / vc1_interp_mc).
        let src_x = ((mbx * 16) as i32 + (mx >> 2)).clamp(-17, r.width as i32);
        let src_y = ((mby * 16) as i32 + (my >> 2)).clamp(-18, r.height as i32 + 1);
        for n in 0..4usize {
            let bx = (src_x + ((n & 1) * 8) as i32 + PAD as i32) as usize;
            let by = (src_y + ((n >> 1) * 8) as i32 + PAD as i32) as usize;
            let mut block = [0u8; 64];
            if self.quarter_sample {
                dsp::mspel_mc8(
                    &mut block,
                    8,
                    &r.y,
                    r.y_stride,
                    bx,
                    by,
                    (mx & 3) as u8,
                    (my & 3) as u8,
                    i32::from(self.rnd),
                );
            } else {
                let dxy = ((my & 2) | ((mx & 2) >> 1)) as usize;
                hpel(&mut block, &r.y, r.y_stride, bx, by, dxy, self.rnd);
            }
            let x0 = mbx * 16 + (n & 1) * 8;
            let y0 = mby * 16 + (n >> 1) * 8;
            store(&mut out.y, stride, x0, y0, &block, average);
        }
        let mut uvmx = (mx + i32::from(mx & 3 == 3)) >> 1;
        let mut uvmy = (my + i32::from(my & 3 == 3)) >> 1;
        if self.fastuvmc {
            // The averaged backward prediction (vc1_interp_mc) rounds away
            // from zero; every other prediction rounds toward zero.
            let sign = if average { -1 } else { 1 };
            uvmx += sign * if uvmx < 0 { uvmx & 1 } else { -(uvmx & 1) };
            uvmy += sign * if uvmy < 0 { uvmy & 1 } else { -(uvmy & 1) };
        }
        let uv_w = r.width as i32 / 2;
        let uv_h = r.height as i32 / 2;
        let sx = (((mbx * 8) as i32 + (uvmx >> 2)).clamp(-8, uv_w) + PAD as i32) as usize;
        let sy = (((mby * 8) as i32 + (uvmy >> 2)).clamp(-8, uv_h) + PAD as i32) as usize;
        for (src, dst) in [(&r.u, &mut out.u), (&r.v, &mut out.v)] {
            let block = chroma(src, r.uv_stride, sx, sy, uvmx, uvmy, self.rnd);
            store(dst, stride / 2, mbx * 8, mby * 8, &block, average);
        }
    }
}

fn store(dst: &mut [u8], stride: usize, x: usize, y: usize, block: &[u8; 64], average: bool) {
    for row in 0..8 {
        let line = &mut dst[(y + row) * stride + x..][..8];
        for col in 0..8 {
            let value = block[row * 8 + col];
            line[col] = if average {
                ((u16::from(line[col]) + u16::from(value) + 1) >> 1) as u8
            } else {
                value
            };
        }
    }
}

/// Half-pel bilinear luma (`put_pixels` / `put_no_rnd_pixels` when RND is set).
pub(crate) fn hpel(
    dst: &mut [u8; 64],
    src: &[u8],
    stride: usize,
    x: usize,
    y: usize,
    dxy: usize,
    rnd: bool,
) {
    let bias = u32::from(!rnd);
    for row in 0..8 {
        for col in 0..8 {
            let o = (y + row) * stride + x + col;
            let a = u32::from(src[o]);
            dst[row * 8 + col] = match dxy {
                0 => a,
                1 => (a + u32::from(src[o + 1]) + bias) >> 1,
                2 => (a + u32::from(src[o + stride]) + bias) >> 1,
                _ => {
                    (a + u32::from(src[o + 1])
                        + u32::from(src[o + stride])
                        + u32::from(src[o + stride + 1])
                        + 1
                        + bias)
                        >> 2
                }
            } as u8;
        }
    }
}

/// Quarter-pel bilinear chroma.
fn chroma(
    src: &[u8],
    stride: usize,
    x: usize,
    y: usize,
    uvmx: i32,
    uvmy: i32,
    rnd: bool,
) -> [u8; 64] {
    let h = (uvmx & 3) * 2;
    let v = (uvmy & 3) * 2;
    let (a, b, c, d) = ((8 - h) * (8 - v), h * (8 - v), (8 - h) * v, h * v);
    let bias = if rnd { 28 } else { 32 };
    let mut out = [0u8; 64];
    for row in 0..8 {
        for col in 0..8 {
            let o = (y + row) * stride + x + col;
            let value = (a * i32::from(src[o])
                + b * i32::from(src[o + 1])
                + c * i32::from(src[o + stride])
                + d * i32::from(src[o + stride + 1])
                + bias)
                >> 6;
            out[row * 8 + col] = value.clamp(0, 255) as u8;
        }
    }
    out
}

fn scale_mv(value: i32, bfraction: i32, inverse: bool, quarter_sample: bool) -> i32 {
    let n = if inverse { bfraction - 256 } else { bfraction };
    if quarter_sample {
        (value * n + 128) >> 8
    } else {
        2 * ((value * n + 255) >> 9)
    }
}

const BACKWARD: u8 = 0;
const FORWARD: u8 = 1;
const INTERPOLATED: u8 = 2;

struct Vectors {
    mbw: usize,
    mbh: usize,
    /// Forward (0) and backward (1) vectors of each macroblock.
    mv: [Vec<[i16; 2]>; 2],
}

impl Vectors {
    /// `ff_vc1_pred_b_mv` for an Advanced-profile progressive picture.
    #[allow(clippy::too_many_arguments)]
    fn predict(
        &mut self,
        next_motion: &[[i16; 2]],
        header: &AdvancedFrameHeader,
        quarter_sample: bool,
        first_line: bool,
        mbx: usize,
        mby: usize,
        mut dmv: [[i32; 2]; 2],
        direct: bool,
        mvtype: u8,
        intra: bool,
    ) {
        let pos = mby * self.mbw + mbx;
        if !quarter_sample {
            for d in &mut dmv {
                d[0] *= 2;
                d[1] *= 2;
            }
        }
        if intra {
            self.mv[0][pos] = [0, 0];
            self.mv[1][pos] = [0, 0];
            return;
        }
        let (w, h) = (self.mbw as i32, self.mbh as i32);
        let (qx, qy) = ((mbx as i32) << 6, (mby as i32) << 6);
        let colocated = next_motion.get(pos).copied().unwrap_or([0, 0]);
        let seed = |inverse: bool| -> [i16; 2] {
            let x = scale_mv(
                colocated[0] as i32,
                header.bfraction,
                inverse,
                quarter_sample,
            );
            let y = scale_mv(
                colocated[1] as i32,
                header.bfraction,
                inverse,
                quarter_sample,
            );
            [
                x.clamp(-60 - qx, (w << 6) - 4 - qx) as i16,
                y.clamp(-60 - qy, (h << 6) - 4 - qy) as i16,
            ]
        };
        let mut out = [seed(false), seed(true)];
        if !direct {
            for dir in 0..2usize {
                let coded = match dir {
                    0 => mvtype == FORWARD || mvtype == INTERPOLATED,
                    _ => mvtype == BACKWARD || mvtype == INTERPOLATED,
                };
                if !coded {
                    continue;
                }
                let field = &self.mv[dir];
                let c = if mbx > 0 { field[pos - 1] } else { [0, 0] };
                let (mut px, mut py) = if !first_line {
                    let a = field[pos - self.mbw];
                    if self.mbw == 1 {
                        (a[0] as i32, a[1] as i32)
                    } else {
                        let b = if mbx + 1 == self.mbw {
                            field[pos - self.mbw - 1]
                        } else {
                            field[pos - self.mbw + 1]
                        };
                        (
                            mid_pred(a[0] as i32, b[0] as i32, c[0] as i32),
                            mid_pred(a[1] as i32, b[1] as i32, c[1] as i32),
                        )
                    }
                } else if mbx > 0 {
                    (c[0] as i32, c[1] as i32)
                } else {
                    (0, 0)
                };
                // Pullback (8.3.5.3.4) with the Advanced-profile 1/4-pel grid.
                let (x_max, y_max) = ((w << 6) - 4, (h << 6) - 4);
                if qx + px < -60 {
                    px = -60 - qx;
                }
                if qy + py < -60 {
                    py = -60 - qy;
                }
                if qx + px > x_max {
                    px = x_max - qx;
                }
                if qy + py > y_max {
                    py = y_max - qy;
                }
                let (rx, ry) = (header.range_x, header.range_y);
                out[dir] = [
                    (((px + dmv[dir][0] + rx) & ((rx << 1) - 1)) - rx) as i16,
                    (((py + dmv[dir][1] + ry) & ((ry << 1) - 1)) - ry) as i16,
                ];
            }
        }
        self.mv[0][pos] = out[0];
        self.mv[1][pos] = out[1];
    }
}

/// Decode a progressive B picture between `last` (forward reference) and
/// `next` (backward reference). `next_motion` holds the next anchor's
/// per-macroblock motion vectors for direct prediction.
#[allow(clippy::too_many_arguments)]
pub fn decode_b_frame_slices_state(
    payload: &[u8],
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    last: &Planes,
    next: &Planes,
    next_motion: &[[i16; 2]],
    slices: &[crate::Slice],
    esc3: &mut crate::Esc3,
) -> Result<Planes> {
    if header.picture_type != PictureType::B || header.fcm != crate::advanced::FCM_PROGRESSIVE {
        return Err(invalid("decode_b_frame on a non-progressive-B picture"));
    }
    let width = entry.coded_width as usize;
    let height = entry.coded_height as usize;
    intra::validate_planes(width, height, last)?;
    intra::validate_planes(width, height, next)?;
    let geom = MbGeometry::new(entry.coded_width, entry.coded_height);
    if next_motion.len() < geom.width * geom.height {
        return Err(invalid("VC-1 B direct motion grid"));
    }
    esc3.level_length = 0;
    let quarter_sample = header.mv_mode != Some(MvMode::HpelBilin);
    let mc = Mc {
        quarter_sample,
        rnd: header.rnd,
        fastuvmc: entry.fastuvmc,
    };
    let refs = [Reference::new(last), Reference::new(next)];
    let work_height = geom.height * 16;
    let mut out = Planes {
        width,
        height: work_height,
        y: vec![0u8; width * work_height],
        u: vec![0u8; width / 2 * work_height / 2],
        v: vec![0u8; width / 2 * work_height / 2],
    };
    let unescaped = crate::unescape(payload);
    let mut intra_state = intra::State::new(header, entry, width, height);
    intra_state.esc3_level_length = esc3.level_length;
    intra_state.esc3_run_length = esc3.run_length;
    let intra_codingset = intra::ac_codingset(false, header.c_ac_table_index, header.pqindex);
    let inter_codingset = intra::ac_codingset(true, header.c_ac_table_index, header.pqindex);
    let tt_index = header.tt_index();
    let mut grid = MvGrid::new(geom.width, geom.height);
    let mut vectors = Vectors {
        mbw: geom.width,
        mbh: geom.height,
        mv: [
            vec![[0, 0]; geom.width * geom.height],
            vec![[0, 0]; geom.width * geom.height],
        ],
    };
    let mut parts: Vec<(usize, usize, &[u8], usize)> = Vec::new();
    let first_end = slices
        .first()
        .map_or(geom.height, |s| s.mby_start)
        .min(geom.height);
    if first_end > 0 {
        parts.push((0, first_end, unescaped.as_slice(), header.bits));
    }
    for (index, slice) in slices.iter().enumerate() {
        let start = slice.mby_start.min(geom.height);
        let end = slices
            .get(index + 1)
            .map_or(geom.height, |s| s.mby_start)
            .min(geom.height);
        if start < end {
            parts.push((start, end, slice.payload.as_slice(), slice.bit_offset));
        }
    }
    let mut ranges = Vec::new();
    for (start_row, end_row, data, bit_offset) in parts {
        ranges.push((start_row, end_row));
        let mut br = BitReader::new_at(data, bit_offset)?;
        intra_state.esc3_level_length = 0;
        for mby in start_row..end_row {
            let first_line = mby == start_row;
            grid.slice_first_line = first_line;
            intra_state.set_slice_first_line(first_line);
            for mbx in 0..geom.width {
                decode_mb(
                    &mut br,
                    entry,
                    header,
                    geom,
                    &mc,
                    &refs,
                    next_motion,
                    &mut out,
                    width,
                    &mut grid,
                    &mut vectors,
                    &mut intra_state,
                    intra_codingset,
                    inter_codingset,
                    tt_index,
                    quarter_sample,
                    first_line,
                    mbx,
                    mby,
                )?;
            }
        }
    }
    esc3.level_length = intra_state.esc3_level_length;
    esc3.run_length = intra_state.esc3_run_length;
    if entry.loop_filter {
        let cw = width / 2;
        for (start_row, end_row) in ranges {
            let (y0, y1) = (start_row * 16, end_row * 16);
            let (c0, c1) = (start_row * 8, end_row * 8);
            let mut sy = out.y[y0 * width..y1 * width].to_vec();
            let mut su = out.u[c0 * cw..c1 * cw].to_vec();
            let mut sv = out.v[c0 * cw..c1 * cw].to_vec();
            intra::loop_filter_frame(&mut sy, &mut su, &mut sv, width, y1 - y0, header.pq as i32);
            out.y[y0 * width..y1 * width].copy_from_slice(&sy);
            out.u[c0 * cw..c1 * cw].copy_from_slice(&su);
            out.v[c0 * cw..c1 * cw].copy_from_slice(&sv);
        }
    }
    out.height = height;
    out.y.truncate(width * height);
    out.u.truncate(width / 2 * (height / 2));
    out.v.truncate(width / 2 * (height / 2));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn decode_mb(
    br: &mut BitReader,
    entry: &EntryPoint,
    header: &AdvancedFrameHeader,
    geom: MbGeometry,
    mc: &Mc,
    refs: &[Reference; 2],
    next_motion: &[[i16; 2]],
    out: &mut Planes,
    width: usize,
    grid: &mut MvGrid,
    vectors: &mut Vectors,
    intra_state: &mut intra::State,
    intra_codingset: usize,
    inter_codingset: usize,
    tt_index: usize,
    quarter_sample: bool,
    first_line: bool,
    mbx: usize,
    mby: usize,
) -> Result<()> {
    let read_plane = |br: &mut BitReader, plane: &Option<crate::bitplane::Bitplane>| {
        Ok::<bool, rpv_core::Error>(match plane {
            Some(p) if p.raw => br.read_bool()?,
            Some(p) => p.get(mbx, mby, geom.width),
            None => false,
        })
    };
    let direct = read_plane(br, &header.direct)?;
    let skipped = read_plane(br, &header.skip)?;
    let mut dmv = [[0i32; 2]; 2];
    let mut has_coeffs = false;
    let mut intra = false;
    let mut mvtype = BACKWARD;
    let mquant;
    intra_state.set_qscale(mbx, mby, 0);
    let set_intra = |grid: &mut MvGrid, value: bool| {
        for n in 0..4 {
            let index = grid.index(n, mbx, mby);
            grid.intra[index] = u8::from(value);
        }
        grid.chroma_intra[mby * grid.mbw + mbx] = u8::from(value);
    };
    set_intra(grid, false);
    if !direct {
        if !skipped {
            let (x, y, coeffs, is_intra) = inter::decode_mvdata_q(br, header, quarter_sample)?;
            dmv = [[x, y], [x, y]];
            has_coeffs = coeffs;
            intra = is_intra;
        }
        if skipped || !intra {
            let code = if !br.read_bool()? {
                0
            } else {
                1 + u8::from(br.read_bool()?)
            };
            let backward_first = header.bfraction >= 128;
            mvtype = match code {
                0 => {
                    if backward_first {
                        BACKWARD
                    } else {
                        FORWARD
                    }
                }
                1 => {
                    if backward_first {
                        FORWARD
                    } else {
                        BACKWARD
                    }
                }
                _ => {
                    dmv[0] = [0, 0];
                    INTERPOLATED
                }
            };
        }
    }
    set_intra(grid, intra);
    let stride = width;
    let predict = |vectors: &mut Vectors, dmv: [[i32; 2]; 2], mvtype: u8, intra: bool| {
        vectors.predict(
            next_motion,
            header,
            quarter_sample,
            first_line,
            mbx,
            mby,
            dmv,
            direct,
            mvtype,
            intra,
        );
    };
    let motion = |vectors: &Vectors, out: &mut Planes, mvtype: u8| {
        let pos = mby * vectors.mbw + mbx;
        if direct || mvtype == INTERPOLATED {
            mc.predict(&refs[0], out, stride, mbx, mby, vectors.mv[0][pos], false);
            mc.predict(&refs[1], out, stride, mbx, mby, vectors.mv[1][pos], true);
        } else if mvtype == BACKWARD {
            mc.predict(&refs[1], out, stride, mbx, mby, vectors.mv[1][pos], false);
        } else {
            mc.predict(&refs[0], out, stride, mbx, mby, vectors.mv[0][pos], false);
        }
    };
    if skipped {
        let mvtype = if direct { INTERPOLATED } else { mvtype };
        predict(vectors, dmv, mvtype, false);
        motion(vectors, out, mvtype);
        return Ok(());
    }
    let cbp;
    let mut ttmb = header.ttfrm as i32;
    let mut ac_pred = false;
    if direct {
        cbp = decode_cbp_p(br, header)?;
        mquant = mquant_of(br, header, entry, geom, mbx, mby)?;
        intra_state.set_qscale(mbx, mby, mquant as i16);
        if !header.ttmbf {
            ttmb = vlc::decode(br, &interdata::vc1_ttmb[tt_index])? as i32;
        }
        predict(vectors, [[0, 0]; 2], mvtype, false);
        motion(vectors, out, mvtype);
    } else if !has_coeffs && !intra {
        predict(vectors, dmv, mvtype, false);
        motion(vectors, out, mvtype);
        return Ok(());
    } else if intra && !has_coeffs {
        mquant = mquant_of(br, header, entry, geom, mbx, mby)?;
        intra_state.set_qscale(mbx, mby, mquant as i16);
        ac_pred = br.read_bool()?;
        cbp = 0;
        predict(vectors, dmv, mvtype, true);
    } else {
        if mvtype == INTERPOLATED {
            // The second MVDATA also sets the intra flag (GET_MVDATA).
            let (x, y, coeffs, second_intra) = inter::decode_mvdata_q(br, header, quarter_sample)?;
            dmv[0] = [x, y];
            has_coeffs = coeffs;
            intra = second_intra;
            set_intra(grid, intra);
            if !has_coeffs {
                predict(vectors, dmv, mvtype, intra);
                motion(vectors, out, mvtype);
                return Ok(());
            }
        }
        predict(vectors, dmv, mvtype, intra);
        if !intra {
            motion(vectors, out, mvtype);
        } else {
            ac_pred = br.read_bool()?;
        }
        cbp = decode_cbp_p(br, header)?;
        mquant = mquant_of(br, header, entry, geom, mbx, mby)?;
        intra_state.set_qscale(mbx, mby, mquant as i16);
        if !header.ttmbf && !intra && has_coeffs {
            ttmb = vlc::decode(br, &interdata::vc1_ttmb[tt_index])? as i32;
        }
    }
    if intra {
        intra_state.set_ac_pred(ac_pred);
        intra_state.set_y_dc_scale(mquant);
        for i in 0..6usize {
            let coded = (cbp >> (5 - i)) & 1 != 0;
            let (plane, n) = match i {
                0..=3 => (intra::Plane::Luma, i),
                4 => (intra::Plane::U, 4),
                _ => (intra::Plane::V, 4),
            };
            inter::set_block_avail(intra_state, grid, mbx, mby, i);
            let table = if i < 4 {
                intra_codingset
            } else {
                inter_codingset
            };
            intra_state.decode_block(br, plane, mbx, mby, n, coded, mquant, table)?;
            intra_state.clear_avail();
        }
        for n in 0..4usize {
            let block = intra_state.block(intra::Plane::Luma, mbx, mby, n);
            intra::put_block(
                &block,
                &mut out.y,
                width,
                mbx * 16 + (n & 1) * 8,
                mby * 16 + (n >> 1) * 8,
            );
        }
        let block = intra_state.block(intra::Plane::U, mbx, mby, 4);
        intra::put_block(&block, &mut out.u, width / 2, mbx * 8, mby * 8);
        let block = intra_state.block(intra::Plane::V, mbx, mby, 4);
        intra::put_block(&block, &mut out.v, width / 2, mbx * 8, mby * 8);
        return Ok(());
    }
    let mut first_block = true;
    for i in 0..6usize {
        if (cbp >> (5 - i)) & 1 == 0 {
            continue;
        }
        let (dst, block_stride) = match i {
            0..=3 => (
                &mut out.y[(mby * 16 + (i >> 1) * 8) * width + mbx * 16 + (i & 1) * 8..],
                width,
            ),
            4 => (&mut out.u[mby * 8 * (width / 2) + mbx * 8..], width / 2),
            _ => (&mut out.v[mby * 8 * (width / 2) + mbx * 8..], width / 2),
        };
        inter::decode_inter_block(
            br,
            false,
            false,
            header,
            &mut intra_state.esc3_level_length,
            &mut intra_state.esc3_run_length,
            mquant,
            inter_codingset,
            ttmb,
            first_block,
            dst,
            block_stride,
            tt_index,
        )?;
        if !header.ttmbf && ttmb < 8 {
            ttmb = -1;
        }
        first_block = false;
    }
    Ok(())
}

fn mquant_of(
    br: &mut BitReader,
    header: &AdvancedFrameHeader,
    entry: &EntryPoint,
    geom: MbGeometry,
    mbx: usize,
    mby: usize,
) -> Result<i32> {
    intra::get_mquant(br, header, entry, mbx, mby, geom)
}
