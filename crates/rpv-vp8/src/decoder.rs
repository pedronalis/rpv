//! Full VP8 picture decoder.
use crate::bool::BoolDecoder;
use crate::filter;
use crate::frame::Frame;
use crate::header;
use crate::header::*;
use crate::idct;
use crate::predict;
use crate::tables as t;
use rpv_core::{Error, Result, VideoFrame};
use std::collections::VecDeque;
use std::sync::Arc;

const MB_SPLIT_NONE: u8 = 4;
const MB_SPLITS: [[u8; 16]; 5] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];
const MB_FIRST: [[u8; 16]; 4] = [
    [0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 8, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
];
const MB_SPLIT_COUNT: [usize; 4] = [2, 2, 4, 16];
const LEFT_CTX: [usize; 25] = [
    0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8,
];
const ABOVE_CTX: [usize; 25] = [
    0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 4, 5, 6, 7, 6, 7, 8,
];

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Mv {
    pub x: i32,
    pub y: i32,
}

impl Mv {
    fn neg(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
        }
    }

    fn clamp(self, x0: i32, x1: i32, y0: i32, y1: i32) -> Self {
        Self {
            x: self.x.clamp(x0, x1),
            y: self.y.clamp(y0, y1),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Mb {
    pub mode: u8,
    pub ref_frame: u8,
    pub segment: u8,
    pub skip: bool,
    pub has_coeffs: bool,
    pub partition: u8,
    pub mv: Mv,
    pub bmv: [Mv; 16],
    pub bmodes: [u8; 16],
    pub uv_mode: u8,
}

impl Default for Mb {
    fn default() -> Self {
        Self {
            mode: DC_PRED,
            ref_frame: 0,
            segment: 0,
            skip: false,
            has_coeffs: false,
            partition: MB_SPLIT_NONE,
            mv: Mv::default(),
            bmv: [Mv::default(); 16],
            bmodes: [0; 16],
            uv_mode: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefTarget {
    None,
    Current,
    Previous,
    Golden,
    Altref,
}

pub struct Decoder {
    visible_w: u32,
    visible_h: u32,
    mbw: usize,
    mbh: usize,
    probs: Probs,
    segmentation: Segmentation,
    loop_filter: LoopFilter,
    prev_segment_map: Vec<u8>,
    last: Option<Arc<Frame>>,
    golden: Option<Arc<Frame>>,
    altref: Option<Arc<Frame>>,
    frame_pool: Vec<Frame>,
    sign_bias: [bool; 4],
    color: (u8, bool),
    out: VecDeque<VideoFrame>,
    ready: bool,
}

fn round_div2(v: i32) -> i32 {
    (v + if v < 0 { -1 } else { 1 }) / 2
}

fn decode_block(
    bd: &mut BoolDecoder<'_>,
    probs: &Probs,
    block_type: usize,
    start: usize,
    ctx: usize,
    qmul: [i32; 2],
    out: &mut [i16; 16],
) -> usize {
    let mut n = start;
    let mut p = &probs.coeff[block_type][COEFF_BAND[n]][ctx];
    if !bd.read(p[0]) {
        return 0;
    }
    loop {
        n += 1;
        if !bd.read(p[1]) {
            if n == 16 {
                return 16;
            }
            p = &probs.coeff[block_type][COEFF_BAND[n]][0];
            continue;
        }
        let value: i32;
        if !bd.read(p[2]) {
            value = 1;
        } else if !bd.read(p[3]) {
            if !bd.read(p[4]) {
                value = 2;
            } else {
                value = 3 + i32::from(bd.read(p[5]));
            }
        } else if !bd.read(p[6]) {
            if !bd.read(p[7]) {
                value = 5 + i32::from(bd.read(159));
            } else {
                value = 7 + 2 * i32::from(bd.read(165)) + i32::from(bd.read(145));
            }
        } else {
            let a = bd.read(p[8]);
            let b = bd.read(p[9 + usize::from(a)]);
            let cat = 2 * usize::from(a) + usize::from(b);
            let table: &[u8] = match cat {
                0 => &[173, 148, 140],
                1 => &[176, 155, 140, 135],
                2 => &[180, 157, 141, 134, 130],
                _ => &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
            };
            let mut extra = 0i32;
            for &prob in table {
                extra = (extra << 1) + i32::from(bd.read(prob));
            }
            value = 3 + (8 << cat) + extra;
        }
        let signed = if bd.read(128) { -value } else { value };
        let index = n - 1;
        out[ZIGZAG[index]] = (signed * qmul[usize::from(index != 0)]) as i16;
        if n == 16 {
            return 16;
        }
        let next_ctx = if value == 1 { 1 } else { 2 };
        p = &probs.coeff[block_type][COEFF_BAND[n]][next_ctx];
        if !bd.read(p[0]) {
            return n;
        }
    }
}

fn decode_tokens(
    bd: &mut BoolDecoder<'_>,
    probs: &Probs,
    left: &mut [u8; 9],
    above: &mut [u8; 9],
    mode: u8,
    q: [[i32; 2]; 3],
    blocks: &mut [[i16; 16]; 25],
    eob: &mut [u8; 25],
) -> bool {
    let mut has = false;
    let (start, block_type) = if mode != B_PRED && mode != SPLITMV {
        let ctx = usize::from(left[8] + above[8]);
        let nnz = decode_block(bd, probs, 1, 0, ctx, q[1], &mut blocks[24]);
        eob[24] = nnz as u8;
        left[8] = u8::from(nnz != 0);
        above[8] = left[8];
        if nnz != 0 {
            has = true;
            let dc = idct::walsh(&blocks[24]);
            for i in 0..16 {
                blocks[i][0] = dc[i];
            }
        }
        (1usize, 0usize)
    } else {
        (0usize, 3usize)
    };
    for i in 0..16 {
        let lc = LEFT_CTX[i];
        let ac = ABOVE_CTX[i];
        let ctx = usize::from(left[lc] + above[ac]);
        let nnz = decode_block(bd, probs, block_type, start, ctx, q[0], &mut blocks[i]);
        eob[i] = nnz as u8;
        left[lc] = u8::from(nnz != 0);
        above[ac] = left[lc];
        has |= nnz != 0;
    }
    for i in 0..8 {
        let idx = 16 + i;
        let lc = LEFT_CTX[idx];
        let ac = ABOVE_CTX[idx];
        let ctx = usize::from(left[lc] + above[ac]);
        let nnz = decode_block(bd, probs, 2, 0, ctx, q[2], &mut blocks[idx]);
        eob[idx] = nnz as u8;
        left[lc] = u8::from(nnz != 0);
        above[ac] = left[lc];
        has |= nnz != 0;
    }
    has
}

fn read_segment_id(bd: &mut BoolDecoder<'_>, seg: &Segmentation) -> u8 {
    if bd.read(seg.tree[0]) {
        2 + u8::from(bd.read(seg.tree[2]))
    } else {
        u8::from(bd.read(seg.tree[1]))
    }
}

fn above_bmode(cur: &Mb, above: &Mb, b: usize) -> u8 {
    if b < 4 {
        match above.mode {
            DC_PRED => 0,
            V_PRED => 2,
            H_PRED => 3,
            TM_PRED => 1,
            B_PRED => above.bmodes[b + 12],
            _ => 0,
        }
    } else {
        cur.bmodes[b - 4]
    }
}

fn left_bmode(cur: &Mb, left: &Mb, b: usize) -> u8 {
    if b.is_multiple_of(4) {
        match left.mode {
            DC_PRED => 0,
            V_PRED => 2,
            H_PRED => 3,
            TM_PRED => 1,
            B_PRED => left.bmodes[b + 3],
            _ => 0,
        }
    } else {
        cur.bmodes[b - 1]
    }
}

fn find_near_mvs(
    cur_ref: u8,
    sign_bias: &[bool; 4],
    above: &Mb,
    left: &Mb,
    above_left: &Mb,
) -> ([Mv; 4], [i32; 4]) {
    let mut near = [Mv::default(); 4];
    let mut cnt = [0i32; 4];
    let mut idx = 0usize;
    let cur_bias = sign_bias[usize::from(cur_ref)];
    for (n, edge) in [above, left, above_left].iter().enumerate() {
        if edge.ref_frame == 0 {
            continue;
        }
        let mut mv = edge.mv;
        if cur_bias != sign_bias[usize::from(edge.ref_frame)] {
            mv = mv.neg();
        }
        if mv != Mv::default() {
            if n == 0 || mv != near[idx] {
                idx += 1;
                near[idx] = mv;
            }
            cnt[idx] += 1 + i32::from(n != 2);
        } else {
            cnt[0] += 1 + i32::from(n != 2);
        }
    }
    if cnt[3] > 0 && near[3] == near[1] {
        cnt[1] += 1;
    }
    if cnt[2] > cnt[1] {
        cnt.swap(1, 2);
        near.swap(1, 2);
    }
    (near, cnt)
}

fn read_mv_component(bd: &mut BoolDecoder<'_>, p: &[u8; 19]) -> i32 {
    let mut x = 0i32;
    if bd.read(p[0]) {
        for i in 0..3 {
            x += i32::from(bd.read(p[9 + i])) << i;
        }
        for i in (4..10).rev() {
            x += i32::from(bd.read(p[9 + i])) << i;
        }
        if x & 0xfff0 == 0 || bd.read(p[12]) {
            x += 8;
        }
    } else {
        x = i32::from(bd.read_tree(&SMALL_MV_TREE, &p[2..]));
    }
    if x != 0 && bd.read(p[1]) {
        x = -x;
    }
    x
}

fn read_mv(bd: &mut BoolDecoder<'_>, probs: &Probs) -> Mv {
    let y = read_mv_component(bd, &probs.mv[0]) << 1;
    let x = read_mv_component(bd, &probs.mv[1]) << 1;
    Mv { x, y }
}

fn read_bounds(mbw: usize, mbh: usize, col: usize, row: usize) -> (i32, i32, i32, i32) {
    (
        -(((col + 1) << 7) as i32),
        ((mbw - col) << 7) as i32,
        -(((row + 1) << 7) as i32),
        ((mbh - row) << 7) as i32,
    )
}

fn decode_split(
    bd: &mut BoolDecoder<'_>,
    probs: &Probs,
    mb: &mut Mb,
    left: &Mb,
    above: &Mb,
    best: Mv,
) {
    let part = usize::from(bd.read_tree(&SPLIT_MV_TREE, &t::SPLIT_MV_PROBS));
    mb.partition = part as u8;
    let splits = MB_SPLITS[part];
    let first = MB_FIRST[part];
    let left_splits = MB_SPLITS[usize::from(left.partition)];
    let above_splits = MB_SPLITS[usize::from(above.partition)];
    let num = MB_SPLIT_COUNT[part];
    let mut decoded = [Mv::default(); 16];
    for n in 0..num {
        let k = usize::from(first[n]);
        let left_mv = if k % 4 == 0 {
            left.bmv[usize::from(left_splits[k + 3])]
        } else {
            decoded[usize::from(splits[k - 1])]
        };
        let above_mv = if k <= 3 {
            above.bmv[usize::from(above_splits[k + 12])]
        } else {
            decoded[usize::from(splits[k - 4])]
        };
        let lez = left_mv == Mv::default();
        let aez = above_mv == Mv::default();
        let lea = left_mv == above_mv;
        let ctx = if lea && lez {
            4
        } else if lea {
            3
        } else if aez {
            2
        } else if lez {
            1
        } else {
            0
        };
        let sub = bd.read_tree(&SUBMV_REF_TREE, &t::SUBMV_PROBS[ctx * 3..ctx * 3 + 3]);
        let mv = match sub {
            10 => left_mv,
            11 => above_mv,
            12 => Mv::default(),
            _ => {
                let delta = read_mv(bd, probs);
                Mv {
                    x: best.x + delta.x,
                    y: best.y + delta.y,
                }
            }
        };
        decoded[n] = mv;
    }
    mb.bmv = decoded;
    mb.mv = decoded[num - 1];
}

fn decode_mode(
    bd: &mut BoolDecoder<'_>,
    probs: &Probs,
    seg: &Segmentation,
    sign_bias: &[bool; 4],
    keyframe: bool,
    grid: &[Mb],
    gstride: usize,
    mbw: usize,
    mbh: usize,
    row: usize,
    col: usize,
    segment: u8,
) -> Mb {
    let gidx = (row + 1) * gstride + col + 1;
    let above = grid[gidx - gstride];
    let left = grid[gidx - 1];
    let above_left = grid[gidx - gstride - 1];
    let mut mb = Mb {
        segment: if seg.update_map {
            read_segment_id(bd, seg)
        } else {
            segment
        },
        skip: probs.skip_enabled && bd.read(probs.skip),
        ..Mb::default()
    };
    if keyframe {
        let mode = bd.read_tree(&KF_Y_TREE, &t::KF_YMODE);
        mb.mode = mode;
        if mode == B_PRED {
            for i in 0..16 {
                let a = above_bmode(&mb, &above, i);
                let l = left_bmode(&mb, &left, i);
                let p = &t::KF_BMODE[(usize::from(a) * 10 + usize::from(l)) * 9..][..9];
                mb.bmodes[i] = bd.read_tree(&B_TREE, p);
            }
        }
        mb.uv_mode = bd.read_tree(&UV_TREE, &t::KF_UVMODE);
        mb.ref_frame = 0;
    } else if bd.read(probs.intra) {
        mb.ref_frame = if bd.read(probs.last) {
            2 + u8::from(bd.read(probs.golden))
        } else {
            1
        };
        let (near, mut cnt) = find_near_mvs(mb.ref_frame, sign_bias, &above, &left, &above_left);
        cnt[3] = (i32::from(above.mode == SPLITMV) + i32::from(left.mode == SPLITMV)) * 2
            + i32::from(above_left.mode == SPLITMV);
        let mv_probs = [
            t::MV_COUNTS_TO_PROBS[cnt[0] as usize * 4],
            t::MV_COUNTS_TO_PROBS[cnt[1] as usize * 4 + 1],
            t::MV_COUNTS_TO_PROBS[cnt[2] as usize * 4 + 2],
            t::MV_COUNTS_TO_PROBS[cnt[3] as usize * 4 + 3],
        ];
        let m = bd.read_tree(&MV_REF_TREE, &mv_probs);
        let (x0, x1, y0, y1) = read_bounds(mbw, mbh, col, row);
        match m {
            5 => {
                mb.mode = ZEROMV;
                mb.mv = Mv::default();
                mb.bmv[0] = mb.mv;
            }
            6 => {
                mb.mode = MV_MODE;
                mb.mv = near[1].clamp(x0, x1, y0, y1);
                mb.bmv[0] = mb.mv;
            }
            7 => {
                mb.mode = MV_MODE;
                mb.mv = near[2].clamp(x0, x1, y0, y1);
                mb.bmv[0] = mb.mv;
            }
            _ => {
                let best = near[usize::from(cnt[1] >= cnt[0])].clamp(x0, x1, y0, y1);
                mb.bmv[0] = best;
                if m == 9 {
                    mb.mode = SPLITMV;
                    decode_split(bd, probs, &mut mb, &left, &above, best);
                } else {
                    mb.mode = MV_MODE;
                    let d = read_mv(bd, probs);
                    mb.mv = Mv {
                        x: best.x + d.x,
                        y: best.y + d.y,
                    };
                    mb.bmv[0] = mb.mv;
                }
            }
        }
    } else {
        let mode = bd.read_tree(&Y_TREE, &probs.y_mode);
        mb.mode = mode;
        if mode == B_PRED {
            for i in 0..16 {
                mb.bmodes[i] = bd.read_tree(&B_TREE, &t::DEFAULT_BMODE);
            }
        }
        mb.uv_mode = bd.read_tree(&UV_TREE, &probs.uv_mode);
        mb.ref_frame = 0;
    }
    mb
}

const LS: usize = 32;
const LB: usize = 33;
const CS: usize = 16;
const CB: usize = 17;

fn fill_luma(frame: &Frame, s: &mut [u8; LS * LS], mbx: usize, mby: usize, mbw: usize, mode: u8) {
    let px = mbx * 16;
    let py = mby * 16;
    for i in 0..16 {
        s[LB - 1 + i * LS] = if mbx == 0 {
            129
        } else {
            frame.y[frame.offset(px - 1, py + i)]
        };
    }
    s[0] = if mbx == 0 {
        if mby == 0 { 127 } else { 129 }
    } else if mby == 0 {
        127
    } else {
        frame.y[frame.offset(px - 1, py - 1)]
    };
    for i in 0..16 {
        s[LB - LS + i] = if mby == 0 {
            127
        } else {
            frame.y[frame.offset(px + i, py - 1)]
        };
    }
    for i in 0..4 {
        s[LB - LS + 16 + i] = if mby == 0 {
            127
        } else if mbx + 1 >= mbw {
            frame.y[frame.offset(px + 15, py - 1)]
        } else {
            frame.y[frame.offset(px + 16 + i, py - 1)]
        };
    }
    if mode == DC_PRED {
        if mby == 0 && mbx > 0 {
            for i in 0..16 {
                s[LB - LS + i] = s[LB - 1 + i * LS];
            }
        } else if mbx == 0 && mby > 0 {
            for i in 0..16 {
                s[LB - 1 + i * LS] = s[LB - LS + i];
            }
        }
    }
}

fn fill_chroma(
    plane: &[u8],
    stride: usize,
    s: &mut [u8; CS * CS],
    frame: &Frame,
    mbx: usize,
    mby: usize,
    mode: u8,
) {
    let px = mbx * 8;
    let py = mby * 8;
    for i in 0..8 {
        s[CB - 1 + i * CS] = if mbx == 0 {
            129
        } else {
            plane[(py + i + frame.border) * stride + px - 1 + frame.border]
        };
    }
    s[0] = if mbx == 0 {
        if mby == 0 { 127 } else { 129 }
    } else if mby == 0 {
        127
    } else {
        plane[(py - 1 + frame.border) * stride + px - 1 + frame.border]
    };
    for i in 0..8 {
        s[CB - CS + i] = if mby == 0 {
            127
        } else {
            plane[(py - 1 + frame.border) * stride + px + i + frame.border]
        };
    }
    if mode == DC_PRED {
        if mby == 0 && mbx > 0 {
            for i in 0..8 {
                s[CB - CS + i] = s[CB - 1 + i * CS];
            }
        } else if mbx == 0 && mby > 0 {
            for i in 0..8 {
                s[CB - 1 + i * CS] = s[CB - CS + i];
            }
        }
    }
}

fn copy_luma_to_frame(frame: &mut Frame, s: &[u8; LS * LS], mbx: usize, mby: usize) {
    let off = frame.offset(mbx * 16, mby * 16);
    let (data, stride) = frame.plane_mut(0);
    for row in 0..16 {
        data[off + row * stride..off + row * stride + 16]
            .copy_from_slice(&s[LB + row * LS..LB + row * LS + 16]);
    }
}

fn copy_chroma_to_frame(
    frame: &mut Frame,
    u: &[u8; CS * CS],
    v: &[u8; CS * CS],
    mbx: usize,
    mby: usize,
) {
    let off = frame.offset_uv(mbx * 8, mby * 8);
    let (data, stride) = frame.plane_mut(1);
    for row in 0..8 {
        data[off + row * stride..off + row * stride + 8]
            .copy_from_slice(&u[CB + row * CS..CB + row * CS + 8]);
    }
    let (data, stride) = frame.plane_mut(2);
    for row in 0..8 {
        data[off + row * stride..off + row * stride + 8]
            .copy_from_slice(&v[CB + row * CS..CB + row * CS + 8]);
    }
}

fn reconstruct_intra(
    frame: &mut Frame,
    mb: &Mb,
    blocks: &[[i16; 16]; 25],
    eob: &[u8; 25],
    mbx: usize,
    mby: usize,
    mbw: usize,
) {
    let mut luma = [0u8; LS * LS];
    fill_luma(frame, &mut luma, mbx, mby, mbw, mb.mode);
    if mb.mode == B_PRED {
        // The four above-right pixels of the macroblock are reused by the
        // rightmost subblocks of every row (RFC 6386 section 20.14).
        for row in [4usize, 8, 12] {
            for i in 0..4 {
                luma[row * LS + 17 + i] = luma[17 + i];
            }
        }
        for i in 0..16 {
            let base = LB + (i % 4) * 4 + (i / 4) * 4 * LS;
            predict::predict_4(&mut luma, LS, base, mb.bmodes[i]);
            add_coeffs(&mut luma[base..], LS, &blocks[i], eob[i]);
        }
    } else {
        predict::predict_n(&mut luma, LS, LB, 16, mb.mode);
        let has_y2 = eob[24] != 0;
        for i in 0..16 {
            let base = LB + (i % 4) * 4 + (i / 4) * 4 * LS;
            add_coeffs(&mut luma[base..], LS, &blocks[i], eob[i] + u8::from(has_y2));
        }
    }
    let mut u = [0u8; CS * CS];
    let mut v = [0u8; CS * CS];
    fill_chroma(
        &frame.u,
        frame.uv_stride,
        &mut u,
        frame,
        mbx,
        mby,
        mb.uv_mode,
    );
    fill_chroma(
        &frame.v,
        frame.uv_stride,
        &mut v,
        frame,
        mbx,
        mby,
        mb.uv_mode,
    );
    predict::predict_n(&mut u, CS, CB, 8, mb.uv_mode);
    predict::predict_n(&mut v, CS, CB, 8, mb.uv_mode);
    for (plane, s) in [(&mut u, 16usize), (&mut v, 20usize)] {
        for i in 0..4 {
            let base = CB + (i % 2) * 4 + (i / 2) * 4 * CS;
            add_coeffs(&mut plane[base..], CS, &blocks[s + i], eob[s + i]);
        }
    }
    copy_luma_to_frame(frame, &luma, mbx, mby);
    copy_chroma_to_frame(frame, &u, &v, mbx, mby);
}

fn add_coeffs(dst: &mut [u8], stride: usize, block: &[i16; 16], eob: u8) {
    if eob == 1 {
        idct::dc_add(dst, stride, block);
    } else if eob > 1 {
        idct::idct_add_inplace(dst, stride, block);
    }
}

fn put_inter_block(
    frame: &mut Frame,
    plane: usize,
    x: usize,
    y: usize,
    pred: &[u8; 16],
    block: &[i16; 16],
    eob: u8,
) {
    let off = if plane == 0 {
        frame.offset(x, y)
    } else {
        frame.offset_uv(x, y)
    };
    let (data, stride) = frame.plane_mut(plane);
    for row in 0..4 {
        data[off + row * stride..off + row * stride + 4]
            .copy_from_slice(&pred[row * 4..row * 4 + 4]);
    }
    if eob == 1 {
        idct::dc_add(&mut data[off..], stride, block);
    } else if eob > 1 {
        idct::idct_add(&mut data[off..], stride, pred, 4, block);
    }
}

fn reconstruct_inter(
    frame: &mut Frame,
    mb: &Mb,
    blocks: &[[i16; 16]; 25],
    eob: &[u8; 25],
    refs: &[Option<Arc<Frame>>; 4],
    mbx: usize,
    mby: usize,
    bilinear: bool,
    profile: u8,
) -> Result<()> {
    let rf = refs[usize::from(mb.ref_frame)]
        .as_ref()
        .ok_or_else(|| Error::Invalid("VP8 missing reference frame".into()))?;
    let part = usize::from(mb.partition);
    let y2 = u8::from(mb.mode != SPLITMV && eob[24] != 0);
    for b in 0..16 {
        let mv = if mb.mode == SPLITMV {
            mb.bmv[usize::from(MB_SPLITS[part][b])]
        } else {
            mb.mv
        };
        let x = mbx * 16 + (b % 4) * 4;
        let y = mby * 16 + (b / 4) * 4;
        let mut pred = [0u8; 16];
        predict::inter_block(&mut pred, 4, rf, 0, x, y, (mv.x, mv.y), 4, 4, bilinear);
        put_inter_block(frame, 0, x, y, &pred, &blocks[b], eob[b] + y2);
    }
    let mut uvmv = [(0i32, 0i32); 4];
    for (b, slot) in uvmv.iter_mut().enumerate() {
        let mv = if mb.mode != SPLITMV {
            mb.mv
        } else if part == 3 {
            let mut sx = 0;
            let mut sy = 0;
            let base = (b / 2) * 8 + (b % 2) * 2;
            for off in [0usize, 1, 4, 5] {
                let m = mb.bmv[base + off];
                sx += m.x;
                sy += m.y;
            }
            Mv {
                x: (sx + if sx < 0 { -4 } else { 4 }) / 8,
                y: (sy + if sy < 0 { -4 } else { 4 }) / 8,
            }
        } else {
            let idx = match part {
                0 => b / 2,
                1 => b % 2,
                _ => b,
            };
            mb.bmv[idx]
        };
        let mut uv = if mb.mode == SPLITMV && part == 3 {
            mv
        } else {
            Mv {
                x: round_div2(mv.x),
                y: round_div2(mv.y),
            }
        };
        if profile == 3 {
            uv.x &= !7;
            uv.y &= !7;
        }
        *slot = (uv.x, uv.y);
    }
    for b in 0..4 {
        let x = mbx * 8 + (b % 2) * 4;
        let y = mby * 8 + (b / 2) * 4;
        let mut pred_u = [0u8; 16];
        let mut pred_v = [0u8; 16];
        predict::inter_block(&mut pred_u, 4, rf, 1, x, y, uvmv[b], 4, 4, bilinear);
        predict::inter_block(&mut pred_v, 4, rf, 2, x, y, uvmv[b], 4, 4, bilinear);
        put_inter_block(frame, 1, x, y, &pred_u, &blocks[16 + b], eob[16 + b]);
        put_inter_block(frame, 2, x, y, &pred_v, &blocks[20 + b], eob[20 + b]);
    }
    Ok(())
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            visible_w: 0,
            visible_h: 0,
            mbw: 0,
            mbh: 0,
            probs: Probs::defaults(),
            segmentation: Segmentation::default(),
            loop_filter: LoopFilter::default(),
            prev_segment_map: Vec::new(),
            last: None,
            golden: None,
            altref: None,
            frame_pool: Vec::new(),
            sign_bias: [false; 4],
            color: (5, false),
            out: VecDeque::new(),
            ready: false,
        }
    }

    pub fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    pub fn flush(&mut self) {
        *self = Self::new();
    }

    pub fn decode(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let hdr = header::parse(data, self.segmentation, self.loop_filter)?;
        let FrameHeader {
            keyframe,
            profile,
            show,
            width,
            height,
            color_space,
            full_range,
            mut header,
            partitions,
            partition_sizes,
            token_data,
            segmentation,
            loop_filter,
            quant,
            references,
        } = hdr;

        if keyframe {
            let new_mbw = width.div_ceil(16) as usize;
            let new_mbh = height.div_ceil(16) as usize;
            let frame_bytes = new_mbw
                .saturating_mul(16)
                .saturating_mul(new_mbh)
                .saturating_mul(16)
                .saturating_mul(3)
                / 2;
            if frame_bytes > 64 * 1024 * 1024 {
                return Err(Error::Unsupported(format!(
                    "VP8 frame needs {frame_bytes} bytes"
                )));
            }
            if new_mbw != self.mbw || new_mbh != self.mbh || !self.ready {
                self.last = None;
                self.golden = None;
                self.altref = None;
                self.prev_segment_map.clear();
            }
            self.visible_w = width;
            self.visible_h = height;
            self.mbw = new_mbw;
            self.mbh = new_mbh;
            self.color = (if color_space { 2 } else { 5 }, full_range);
        } else if !self.ready {
            return Err(Error::Invalid("VP8 interframe without a keyframe".into()));
        }
        self.segmentation = segmentation;
        self.loop_filter = loop_filter;
        self.sign_bias = [
            false,
            false,
            references.sign_bias_golden,
            references.sign_bias_altref,
        ];

        let mut probs = if keyframe {
            Probs::defaults()
        } else {
            self.probs.clone()
        };
        let saved = probs.clone();
        probs.read_updates(&mut header, keyframe);
        let mut modes = header;

        let mbw = self.mbw;
        let mbh = self.mbh;
        let mut seg_map = vec![0u8; mbw * mbh];
        if segmentation.enabled
            && !segmentation.update_map
            && self.prev_segment_map.len() == seg_map.len()
        {
            seg_map.copy_from_slice(&self.prev_segment_map);
        }

        let mut token_bds = Vec::with_capacity(partitions);
        let mut at = 0usize;
        for &size in &partition_sizes {
            let end = at + size;
            if end > token_data.len() {
                return Err(Error::Invalid("VP8 token partition out of range".into()));
            }
            token_bds.push(BoolDecoder::new(&token_data[at..end])?);
            at = end;
        }

        let gstride = mbw + 1;
        let mut grid = vec![Mb::default(); (mbh + 1) * gstride];
        let mut above_ctx = vec![[0u8; 9]; mbw];
        let fw = mbw * 16;
        let fh = mbh * 16;
        self.frame_pool.retain(|f| f.width == fw && f.height == fh);
        let mut frame = self.frame_pool.pop().unwrap_or_else(|| Frame::new(fw, fh));
        let bilinear = profile != 0;
        let refs = [
            None,
            self.last.clone(),
            self.golden.clone(),
            self.altref.clone(),
        ];

        for row in 0..mbh {
            let mut left_ctx = [0u8; 9];
            let token = &mut token_bds[row % partitions];
            for col in 0..mbw {
                let idx = row * mbw + col;
                let mut mb = decode_mode(
                    &mut modes,
                    &probs,
                    &segmentation,
                    &self.sign_bias,
                    keyframe,
                    &grid,
                    gstride,
                    mbw,
                    mbh,
                    row,
                    col,
                    seg_map[idx],
                );
                if segmentation.update_map {
                    seg_map[idx] = mb.segment;
                }
                let factors = idct::dequant_factors(&segmentation, &quant, usize::from(mb.segment));
                let mut blocks = [[0i16; 16]; 25];
                let mut eob = [0u8; 25];
                if mb.skip {
                    let left_y2 = left_ctx[8];
                    let above_y2 = above_ctx[col][8];
                    left_ctx = [0u8; 9];
                    above_ctx[col] = [0u8; 9];
                    if mb.mode != B_PRED && mb.mode != SPLITMV {
                        left_ctx[8] = 0;
                        above_ctx[col][8] = 0;
                    } else {
                        left_ctx[8] = left_y2;
                        above_ctx[col][8] = above_y2;
                    }
                } else {
                    mb.has_coeffs = decode_tokens(
                        token,
                        &probs,
                        &mut left_ctx,
                        &mut above_ctx[col],
                        mb.mode,
                        factors,
                        &mut blocks,
                        &mut eob,
                    );
                }
                mb.skip = mb.skip || !mb.has_coeffs;
                grid[(row + 1) * gstride + col + 1] = mb;
                if mb.mode <= B_PRED {
                    reconstruct_intra(&mut frame, &mb, &blocks, &eob, col, row, mbw);
                } else {
                    reconstruct_inter(
                        &mut frame, &mb, &blocks, &eob, &refs, col, row, bilinear, profile,
                    )?;
                }
            }
        }

        drop(refs);

        static NO_FILTER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*NO_FILTER.get_or_init(|| std::env::var("RPV_VP8_NOFILTER").is_ok())
            && self.loop_filter.level != 0
        {
            for row in 0..mbh {
                for col in 0..mbw {
                    let mb = grid[(row + 1) * gstride + col + 1];
                    let inner = !mb.skip || mb.mode == B_PRED || mb.mode == SPLITMV;
                    let f = filter::strength(
                        &self.loop_filter,
                        &segmentation,
                        usize::from(mb.segment),
                        usize::from(mb.ref_frame),
                        usize::from(mb.mode),
                        inner,
                        keyframe,
                    );
                    filter::filter_mb(&mut frame, col, row, &f, self.loop_filter.simple);
                }
            }
        }
        frame.extend_borders();

        let current = Arc::new(frame);
        let old_last = self.last.clone();
        let old_golden = self.golden.clone();
        let old_altref = self.altref.clone();
        let target = |refresh: bool, copy: u8, golden: bool| -> RefTarget {
            if refresh {
                RefTarget::Current
            } else {
                match copy {
                    1 => RefTarget::Previous,
                    2 => {
                        if golden {
                            RefTarget::Altref
                        } else {
                            RefTarget::Golden
                        }
                    }
                    _ => RefTarget::None,
                }
            }
        };
        let target_golden = if keyframe {
            RefTarget::Current
        } else {
            target(references.refresh_golden, references.copy_golden, true)
        };
        let target_altref = if keyframe {
            RefTarget::Current
        } else {
            target(references.refresh_altref, references.copy_altref, false)
        };
        let resolve = |t: RefTarget, old: &Option<Arc<Frame>>| -> Option<Arc<Frame>> {
            match t {
                RefTarget::Current => Some(current.clone()),
                RefTarget::Previous => old_last.clone(),
                RefTarget::Golden => old_golden.clone(),
                RefTarget::Altref => old_altref.clone(),
                RefTarget::None => old.clone(),
            }
        };
        let new_last = if references.refresh_last {
            Some(current.clone())
        } else {
            old_last.clone()
        };
        let new_golden = resolve(target_golden, &old_golden);
        let new_altref = resolve(target_altref, &old_altref);
        self.last = new_last;
        self.golden = new_golden;
        self.altref = new_altref;
        for old in [old_last, old_golden, old_altref].into_iter().flatten() {
            if let Ok(reclaimed) = Arc::try_unwrap(old)
                && self.frame_pool.len() < 4
            {
                self.frame_pool.push(reclaimed);
            }
        }

        if !references.refresh_entropy {
            self.probs = saved;
        } else {
            self.probs = probs;
        }
        self.prev_segment_map = seg_map;
        self.ready = true;

        if show {
            let mut vf = current.to_video(pts, self.visible_w, self.visible_h);
            vf.color.matrix = self.color.0;
            vf.color.full_range = self.color.1;
            let mut metadata = rpv_core::VideoMetadata::legacy(vf.color, 8);
            metadata.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
            metadata.decoded.presence.matrix = self.color.0 == 5;
            // RFC6386 9.2: clamping_type does not signal limited/full range.
            vf = vf.with_metadata(metadata);
            self.out.push_back(vf);
        }
        Ok(())
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    fn ivf_packets() -> Vec<(Vec<u8>, i64)> {
        let raw = include_bytes!("../tests/data/tiny.ivf");
        let mut at = 32usize;
        let mut out = Vec::new();
        while at + 12 <= raw.len() {
            let len = u32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
            let pts = i64::from_le_bytes(raw[at + 4..at + 12].try_into().unwrap());
            at += 12;
            out.push((raw[at..at + len].to_vec(), pts));
            at += len;
        }
        out
    }

    #[test]
    fn recycled_poisoned_frame_matches_fresh_and_drops_mismatched_size() {
        let frames = ivf_packets();
        let mut fresh = Decoder::new();
        let mut pooled = Decoder::new();

        let mut wrong = Frame::new(16, 16);
        wrong.y.fill(0x55);
        let mut poisoned = Frame::new(80, 64);
        poisoned.y.fill(0xAA);
        poisoned.u.fill(0xAA);
        poisoned.v.fill(0xAA);
        pooled.frame_pool.push(wrong);
        pooled.frame_pool.push(poisoned);

        for (i, (pkt, pts)) in frames.iter().enumerate() {
            fresh.decode(pkt, *pts).unwrap();
            pooled.decode(pkt, *pts).unwrap();
            if i == 0 {
                assert!(pooled.frame_pool.is_empty());
            }
            let a = fresh.receive().unwrap();
            let b = pooled.receive().unwrap();
            assert_eq!(a.width, b.width);
            assert_eq!(a.height, b.height);
            assert_eq!(a.planes.len(), b.planes.len());
            for (pa, pb) in a.planes.iter().zip(&b.planes) {
                assert_eq!(pa.data, pb.data);
            }
        }
    }
}
