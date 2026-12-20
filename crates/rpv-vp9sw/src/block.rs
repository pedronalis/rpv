//! VP9 tile, mode-info, coefficient and block reconstruction.
use crate::bool::RangeDecoder;
use crate::frame::{Frame, Mv, RefFrame};
use crate::inter;
use crate::intra;
use crate::probs::{Counts, Probs, coef_count_index, coef_index, eob_count_index};
use crate::scan;
use crate::tables;
use crate::transform;
use rpv_core::{Error, Result};
use std::sync::Arc;

pub(crate) const BS_8X8: u8 = 9;

pub(crate) fn bwh4(size: u8) -> [usize; 2] {
    BWH4[size as usize]
}

const BWH4: [[usize; 2]; 13] = [
    [8, 8],
    [8, 4],
    [4, 8],
    [4, 4],
    [4, 2],
    [2, 4],
    [2, 2],
    [2, 1],
    [1, 2],
    [1, 1],
    [1, 1],
    [1, 1],
    [1, 1],
];
const ABOVE_CTX: [u8; 13] = [0, 0, 8, 8, 8, 12, 12, 12, 14, 14, 14, 15, 15];
const LEFT_CTX: [u8; 13] = [0, 8, 0, 8, 12, 8, 12, 14, 12, 14, 15, 14, 15];
const MAX_TX: [u8; 13] = [3, 3, 3, 3, 2, 2, 2, 1, 1, 1, 0, 0, 0];

const PARTITION_TREE: [[i8; 2]; 3] = [[0, 1], [-1, 2], [-2, -3]];
const SEG_TREE: [[i8; 2]; 7] = [
    [1, 2],
    [3, 4],
    [5, 6],
    [0, -1],
    [-2, -3],
    [-4, -5],
    [-6, -7],
];
const INTRA_TREE: [[i8; 2]; 9] = [
    [-2, 1],
    [-9, 2],
    [0, 3],
    [4, 6],
    [-1, 5],
    [-4, -5],
    [-3, 7],
    [-7, 8],
    [-6, -8],
];
const INTER_MODE_TREE: [[i8; 2]; 3] = [[-12, 1], [-10, 2], [-11, -13]];
const FILTER_TREE: [[i8; 2]; 2] = [[0, 1], [-1, -2]];
const MV_JOINT_TREE: [[i8; 2]; 3] = [[0, 1], [-1, 2], [-2, -3]];
const MV_CLASS_TREE: [[i8; 2]; 10] = [
    [0, 1],
    [-1, 2],
    [3, 4],
    [-2, -3],
    [5, 6],
    [-4, -5],
    [-6, 7],
    [8, 9],
    [-7, -8],
    [-9, -10],
];
const MV_FP_TREE: [[i8; 2]; 3] = [[0, 1], [-1, 2], [-2, -3]];

const INTER_MODE_CTX: [[u8; 14]; 14] = [
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5],
    [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 2, 2, 1, 3],
    [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 2, 2, 1, 3],
    [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 1, 1, 0, 3],
    [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 3, 3, 3, 4],
];
const OFF: [usize; 10] = [3, 0, 0, 1, 0, 0, 0, 0, 0, 0];
const SIZE_GROUP: [usize; 10] = [3, 3, 3, 3, 2, 2, 2, 1, 1, 1];

const MV_REF_BLK_OFF: [[[i8; 2]; 8]; 13] = [
    [
        [3, -1],
        [-1, 3],
        [4, -1],
        [-1, 4],
        [-1, -1],
        [0, -1],
        [-1, 0],
        [6, -1],
    ],
    [
        [0, -1],
        [-1, 0],
        [4, -1],
        [-1, 2],
        [-1, -1],
        [0, -3],
        [-3, 0],
        [2, -1],
    ],
    [
        [-1, 0],
        [0, -1],
        [-1, 4],
        [2, -1],
        [-1, -1],
        [-3, 0],
        [0, -3],
        [-1, 2],
    ],
    [
        [1, -1],
        [-1, 1],
        [2, -1],
        [-1, 2],
        [-1, -1],
        [0, -3],
        [-3, 0],
        [-3, -3],
    ],
    [
        [0, -1],
        [-1, 0],
        [2, -1],
        [-1, -1],
        [-1, 1],
        [0, -3],
        [-3, 0],
        [-3, -3],
    ],
    [
        [-1, 0],
        [0, -1],
        [-1, 2],
        [-1, -1],
        [1, -1],
        [-3, 0],
        [0, -3],
        [-3, -3],
    ],
    [
        [0, -1],
        [-1, 0],
        [1, -1],
        [-1, 1],
        [-1, -1],
        [0, -3],
        [-3, 0],
        [-3, -3],
    ],
    [
        [0, -1],
        [-1, 0],
        [1, -1],
        [-1, -1],
        [0, -2],
        [-2, 0],
        [-2, -1],
        [-1, -2],
    ],
    [
        [-1, 0],
        [0, -1],
        [-1, 1],
        [-1, -1],
        [-2, 0],
        [0, -2],
        [-1, -2],
        [-2, -1],
    ],
    [
        [0, -1],
        [-1, 0],
        [-1, -1],
        [0, -2],
        [-2, 0],
        [-1, -2],
        [-2, -1],
        [-2, -2],
    ],
    [
        [0, -1],
        [-1, 0],
        [-1, -1],
        [0, -2],
        [-2, 0],
        [-1, -2],
        [-2, -1],
        [-2, -2],
    ],
    [
        [0, -1],
        [-1, 0],
        [-1, -1],
        [0, -2],
        [-2, 0],
        [-1, -2],
        [-2, -1],
        [-2, -2],
    ],
    [
        [0, -1],
        [-1, 0],
        [-1, -1],
        [0, -2],
        [-2, 0],
        [-1, -2],
        [-2, -1],
        [-2, -2],
    ],
];

#[derive(Clone)]
#[allow(dead_code)]
pub(crate) struct Cfg {
    pub keyframe: bool,
    pub intra: bool,
    pub errorres: bool,
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub sb_cols: usize,
    pub sb_rows: usize,
    pub seg_enabled: bool,
    pub seg_update_map: bool,
    pub seg_temporal: bool,
    pub seg_abs: bool,
    pub seg_tree: [u8; 7],
    pub seg_pred: [u8; 3],
    pub feat_enabled: [[bool; 4]; 8],
    pub feat: [[i32; 4]; 8],
    pub qmul: [[[i32; 2]; 2]; 8],
    pub lflvl: [[[u8; 2]; 4]; 8],
    pub lf_level: u8,
    pub lf_sharp: u8,
    pub lf_delta: bool,
    pub tx_mode: u8,
    pub lossless: bool,
    pub allow_hp: bool,
    pub use_prev_mvs: bool,
    pub filter_mode: u8,
    pub comp_mode: u8,
    pub fixcomp: u8,
    pub varcomp: [u8; 2],
    pub signbias: [bool; 4],
    pub ref_slot: [i32; 3],
}

#[derive(Clone, Copy, Default)]
struct Block {
    seg: u8,
    skip: bool,
    intra: bool,
    comp: bool,
    refs: [i8; 2],
    mode: [u8; 4],
    uvmode: u8,
    filter: u8,
    mv: [[Mv; 2]; 4],
    tx: u8,
    uvtx: u8,
    bs: u8,
}

pub(crate) struct TileState {
    above_part: Vec<u8>,
    above_skip: Vec<u8>,
    above_tx: Vec<u8>,
    above_mode: Vec<u8>,
    above_intra: Vec<u8>,
    above_comp: Vec<u8>,
    above_ref: Vec<u8>,
    above_filter: Vec<u8>,
    above_segpred: Vec<u8>,
    above_y_nnz: Vec<u8>,
    above_uv_nnz: [Vec<u8>; 2],
    above_mv: Vec<[Mv; 2]>,
    left_part: [u8; 8],
    left_skip: [u8; 8],
    left_tx: [u8; 8],
    left_mode: [u8; 16],
    left_intra: [u8; 8],
    left_comp: [u8; 8],
    left_ref: [u8; 8],
    left_filter: [u8; 8],
    left_segpred: [u8; 8],
    left_y_nnz: [u8; 16],
    left_uv_nnz: [[u8; 32]; 2],
    left_mv: [[Mv; 2]; 16],
    tile_col_start: usize,
    bs: u8,
    cur_refs: [i8; 2],
    row: usize,
    col: usize,
    row7: usize,
    col7: usize,
    min_mv: (i32, i32),
    max_mv: (i32, i32),
    scratch: Vec<i32>,
    /// Reused prediction buffers: zero-filling 16 KiB per block showed up as
    /// a third of the inter-prediction cost. `inter::predict` writes every
    /// sample it later reads, so reuse needs no clear.
    pred: Vec<u16>,
    pred2: Vec<u16>,
    /// Dequantized transform scratch, reused across blocks instead of a
    /// zero-filled 4 KiB stack array per call.
    tx_scratch: Vec<i32>,
    /// Reused block coefficient and EOB buffers across decode_plane -> reconstruct.
    y_coefs: Vec<i32>,
    u_coefs: Vec<i32>,
    v_coefs: Vec<i32>,
    y_eob: Vec<u8>,
    u_eob: Vec<u8>,
    v_eob: Vec<u8>,
}

impl TileState {
    pub(crate) fn new(cfg: &Cfg, frame: &Frame) -> Self {
        let sb8 = frame.sb_cols * 8;
        let sb16 = frame.sb_cols * 16;
        let sb8u = sb8 * 2;
        Self {
            above_part: vec![0; sb8],
            above_skip: vec![0; sb8],
            above_tx: vec![0; sb8],
            above_mode: vec![
                if cfg.keyframe || cfg.intra {
                    intra::DC
                } else {
                    10
                };
                sb16
            ],
            above_intra: vec![0; sb8],
            above_comp: vec![0; sb8],
            above_ref: vec![0; sb8],
            above_filter: vec![0; sb8],
            above_segpred: vec![0; sb8],
            above_y_nnz: vec![0; sb16],
            above_uv_nnz: [vec![0; sb8u], vec![0; sb8u]],
            above_mv: vec![[Mv::default(); 2]; sb16],
            left_part: [0; 8],
            left_skip: [0; 8],
            left_tx: [0; 8],
            left_mode: [0; 16],
            left_intra: [0; 8],
            left_comp: [0; 8],
            left_ref: [0; 8],
            left_filter: [0; 8],
            left_segpred: [0; 8],
            left_y_nnz: [0; 16],
            left_uv_nnz: [[0; 32]; 2],
            left_mv: [[Mv::default(); 2]; 16],
            tile_col_start: 0,
            bs: 0,
            cur_refs: [1, 1],
            row: 0,
            col: 0,
            row7: 0,
            col7: 0,
            min_mv: (0, 0),
            max_mv: (0, 0),
            scratch: vec![0; 64 * 340],
            pred: vec![0; 64 * 64],
            pred2: vec![0; 64 * 64],
            tx_scratch: vec![0; 1024],
            y_coefs: vec![0; 64 * 64],
            u_coefs: vec![0; 64 * 64],
            v_coefs: vec![0; 64 * 64],
            y_eob: vec![0; 256],
            u_eob: vec![0; 256],
            v_eob: vec![0; 256],
        }
    }

    pub(crate) fn reset(&mut self, cfg: &Cfg, frame: &Frame) {
        let sb8 = frame.sb_cols * 8;
        let sb16 = frame.sb_cols * 16;
        let sb8u = sb8 * 2;
        let mode_fill = if cfg.keyframe || cfg.intra {
            intra::DC
        } else {
            10
        };
        let reset_vec = |v: &mut Vec<u8>, len: usize, val: u8| {
            v.resize(len, val);
            v[..len].fill(val);
        };
        reset_vec(&mut self.above_part, sb8, 0);
        reset_vec(&mut self.above_skip, sb8, 0);
        reset_vec(&mut self.above_tx, sb8, 0);
        reset_vec(&mut self.above_mode, sb16, mode_fill);
        reset_vec(&mut self.above_intra, sb8, 0);
        reset_vec(&mut self.above_comp, sb8, 0);
        reset_vec(&mut self.above_ref, sb8, 0);
        reset_vec(&mut self.above_filter, sb8, 0);
        reset_vec(&mut self.above_segpred, sb8, 0);
        reset_vec(&mut self.above_y_nnz, sb16, 0);
        reset_vec(&mut self.above_uv_nnz[0], sb8u, 0);
        reset_vec(&mut self.above_uv_nnz[1], sb8u, 0);
        self.above_mv.resize(sb16, [Mv::default(); 2]);
        self.above_mv[..sb16].fill([Mv::default(); 2]);
        self.left_part = [0; 8];
        self.left_skip = [0; 8];
        self.left_tx = [0; 8];
        self.left_mode = [0; 16];
        self.left_intra = [0; 8];
        self.left_comp = [0; 8];
        self.left_ref = [0; 8];
        self.left_filter = [0; 8];
        self.left_segpred = [0; 8];
        self.left_y_nnz = [0; 16];
        self.left_uv_nnz = [[0; 32]; 2];
        self.left_mv = [[Mv::default(); 2]; 16];
        self.tile_col_start = 0;
        self.bs = 0;
        self.cur_refs = [1, 1];
        self.row = 0;
        self.col = 0;
        self.row7 = 0;
        self.col7 = 0;
        self.min_mv = (0, 0);
        self.max_mv = (0, 0);
    }
}

pub(crate) struct Tile<'a> {
    cfg: &'a Cfg,
    probs: &'a Probs,
    counts: &'a mut Counts,
    frame: &'a mut Frame,
    refs: &'a [Option<Arc<RefFrame>>; 16],
    prev: Option<&'a RefFrame>,
    segmap: Option<&'a [u8]>,
    state: &'a mut TileState,
}

#[inline]
fn round_mv_q2(v: i32) -> i32 {
    if v < 0 { (v - 1) / 2 } else { (v + 1) / 2 }
}

#[inline]
fn round_mv_q4(v: i32) -> i32 {
    if v < 0 { (v - 2) / 4 } else { (v + 2) / 4 }
}

fn merge_ctx(la: &mut [u8], end: usize, step: usize) {
    let mut n = 0;
    while n < end {
        let mut nz = 0;
        for v in &la[n..end.min(n + step)] {
            nz |= *v;
        }
        la[n] = nz;
        n += step;
    }
}

fn splat_ctx(la: &mut [u8], end: usize, step: usize, full: bool) {
    match step {
        2 => {
            let mut n = 1;
            while n < end {
                la[n] = la[n - 1];
                n += 2;
            }
        }
        4 => {
            let mut n = 0;
            while n < end {
                if full {
                    let v = la[n];
                    let last = (n + 4).min(end);
                    for x in &mut la[n..last] {
                        *x = v;
                    }
                } else {
                    let v = la[n];
                    let last = (n + 4).min(end);
                    for x in &mut la[n + 1..last] {
                        *x = v;
                    }
                }
                n += 4;
            }
        }
        _ => {
            let mut n = 0;
            while n < end {
                let v = la[n];
                let last = (n + 8).min(end);
                if full {
                    for x in &mut la[n..last] {
                        *x = v;
                    }
                } else {
                    for x in &mut la[n + 1..last] {
                        *x = v;
                    }
                }
                n += 8;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_tokens(
    dec: &mut RangeDecoder,
    probs: &Probs,
    counts: &mut Counts,
    tx: usize,
    plane: usize,
    intra: bool,
    qmul: [i32; 2],
    nnz0: usize,
    scan: &[u16],
    nb: &[u16],
    bands: &[u16; 6],
    bpp: u8,
    _dbg: bool,
    coef: &mut [i32],
) -> usize {
    let n = 1usize << (2 * tx + 4);
    coef[..n].fill(0);
    let mut cache = [0u8; 1024];
    let mut i = 0usize;
    let mut band = 0usize;
    let mut band_left = bands[0] as usize;
    let mut nnz = nnz0;
    let mut tp = &probs.coef[coef_index(tx, plane, intra, band, nnz)..][..11];
    let ci = coef_count_index(tx, plane, intra, 0, 0);
    let _ = ci;
    let mut done = false;
    while !done {
        let v = dec.bit(tp[0]) as usize;
        let ei = eob_count_index(tx, plane, intra, band, nnz);
        counts.eob[ei + v] += 1;
        if v == 0 {
            break;
        }
        loop {
            if !dec.bit(tp[1]) {
                counts.coef[coef_count_index(tx, plane, intra, band, nnz)] += 1;
                band_left -= 1;
                let mut last = false;
                if band_left == 0 {
                    band += 1;
                    if band == 6 {
                        last = true;
                    } else {
                        band_left = bands[band] as usize;
                    }
                }
                cache[usize::from(scan[i])] = 0;
                nnz = (1
                    + usize::from(cache[usize::from(nb[i * 2])])
                    + usize::from(cache[usize::from(nb[i * 2 + 1])]))
                    >> 1;
                i += 1;
                if i == n || last {
                    // `band` is 6 after the last band: there is no
                    // coefficient probability left to index.
                    return i;
                }
                tp = &probs.coef[coef_index(tx, plane, intra, band, nnz)..][..11];
                continue;
            }
            let rc = usize::from(scan[i]);
            let val: i32;
            if !dec.bit(tp[2]) {
                counts.coef[coef_count_index(tx, plane, intra, band, nnz) + 1] += 1;
                val = 1;
                cache[rc] = 1;
            } else {
                counts.coef[coef_count_index(tx, plane, intra, band, nnz) + 2] += 1;
                if !dec.bit(tp[3]) {
                    if !dec.bit(tp[4]) {
                        val = 2;
                        cache[rc] = 2;
                    } else {
                        val = 3 + i32::from(dec.bit(tp[5]));
                        cache[rc] = 3;
                    }
                } else if !dec.bit(tp[6]) {
                    cache[rc] = 4;
                    if !dec.bit(tp[7]) {
                        val = i32::from(dec.bit(159)) + 5;
                    } else {
                        val = (i32::from(dec.bit(165)) << 1) + 7 + i32::from(dec.bit(145));
                    }
                } else {
                    cache[rc] = 5;
                    if !dec.bit(tp[8]) {
                        if !dec.bit(tp[9]) {
                            val = 11
                                + (i32::from(dec.bit(173)) << 2)
                                + (i32::from(dec.bit(148)) << 1)
                                + i32::from(dec.bit(140));
                        } else {
                            val = 19
                                + (i32::from(dec.bit(176)) << 3)
                                + (i32::from(dec.bit(155)) << 2)
                                + (i32::from(dec.bit(140)) << 1)
                                + i32::from(dec.bit(135));
                        }
                    } else if !dec.bit(tp[10]) {
                        val = (i32::from(dec.bit(180)) << 4)
                            + 35
                            + (i32::from(dec.bit(157)) << 3)
                            + (i32::from(dec.bit(141)) << 2)
                            + (i32::from(dec.bit(134)) << 1)
                            + i32::from(dec.bit(130));
                    } else {
                        // High bit depths code up to four extra magnitude bits
                        // before category 6 (section 9.3 of the bitstream
                        // specification, matching libavcodec's 16-bpp path).
                        let mut extra = 0i32;
                        if bpp > 8 {
                            if bpp == 12 {
                                extra += (i32::from(dec.bit(255)) << 17)
                                    + (i32::from(dec.bit(255)) << 16);
                            }
                            extra +=
                                (i32::from(dec.bit(255)) << 15) + (i32::from(dec.bit(255)) << 14);
                        }
                        val = 67
                            + extra
                            + (i32::from(dec.bit(254)) << 13)
                            + (i32::from(dec.bit(254)) << 12)
                            + (i32::from(dec.bit(254)) << 11)
                            + (i32::from(dec.bit(252)) << 10)
                            + (i32::from(dec.bit(249)) << 9)
                            + (i32::from(dec.bit(243)) << 8)
                            + (i32::from(dec.bit(230)) << 7)
                            + (i32::from(dec.bit(196)) << 6)
                            + (i32::from(dec.bit(177)) << 5)
                            + (i32::from(dec.bit(153)) << 4)
                            + (i32::from(dec.bit(140)) << 3)
                            + (i32::from(dec.bit(133)) << 2)
                            + (i32::from(dec.bit(130)) << 1)
                            + i32::from(dec.bit(129));
                    }
                }
            }
            band_left -= 1;
            let mut last = false;
            if band_left == 0 {
                band += 1;
                if band == 6 {
                    last = true;
                } else {
                    band_left = bands[band] as usize;
                }
            }
            let sign = dec.bit(128);
            let v = if sign { -val } else { val };
            let q = qmul[usize::from(i != 0)];
            // 8-bit dequantized coefficients are stored as int16_t by the
            // reference decoder, so values outside that range wrap; high bit
            // depths keep the full 32-bit value.
            let dequant = if tx == 3 { v * q / 2 } else { v * q };
            coef[rc] = if bpp == 8 {
                i32::from(dequant as i16)
            } else {
                dequant
            };
            nnz = (1
                + usize::from(cache[usize::from(nb[i * 2])])
                + usize::from(cache[usize::from(nb[i * 2 + 1])]))
                >> 1;
            i += 1;
            if i == n || last {
                done = true;
            } else {
                tp = &probs.coef[coef_index(tx, plane, intra, band, nnz)..][..11];
            }
            break;
        }
    }
    i
}

impl<'a> Tile<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        cfg: &'a Cfg,
        probs: &'a Probs,
        counts: &'a mut Counts,
        frame: &'a mut Frame,
        refs: &'a [Option<Arc<RefFrame>>; 16],
        prev: Option<&'a RefFrame>,
        segmap: Option<&'a [u8]>,
        state: &'a mut TileState,
    ) -> Self {
        Self {
            cfg,
            probs,
            counts,
            frame,
            refs,
            prev,
            segmap,
            state,
        }
    }

    pub(crate) fn decode_tile(
        &mut self,
        dec: &mut RangeDecoder,
        row_start: usize,
        row_end: usize,
        col_start: usize,
        col_end: usize,
    ) -> Result<()> {
        let mut row = row_start;
        while row < row_end {
            self.decode_row(dec, row, col_start, col_end)?;
            row += 8;
        }
        Ok(())
    }

    /// Decodes one superblock row of a tile column, keeping the above entropy
    /// contexts. Resuming at a row boundary is what lets the loop filter run
    /// behind the reconstruction.
    pub(crate) fn decode_row(
        &mut self,
        dec: &mut RangeDecoder,
        row: usize,
        col_start: usize,
        col_end: usize,
    ) -> Result<()> {
        self.state.tile_col_start = col_start;
        self.state.left_part = [0; 8];
        self.state.left_skip = [0; 8];
        self.state.left_tx = [0; 8];
        self.state.left_mode = if self.cfg.keyframe || self.cfg.intra {
            [intra::DC; 16]
        } else {
            [10; 16]
        };
        self.state.left_intra = [0; 8];
        self.state.left_comp = [0; 8];
        self.state.left_ref = [0; 8];
        self.state.left_filter = [0; 8];
        self.state.left_segpred = [0; 8];
        self.state.left_y_nnz = [0; 16];
        self.state.left_uv_nnz = [[0; 32]; 2];
        self.state.left_mv = [[Mv::default(); 2]; 16];
        let mut col = col_start;
        while col < col_end {
            if dec.at_end() {
                return Err(Error::Invalid("VP9 tile truncated".into()));
            }
            self.decode_sb(dec, row, col, 0)?;
            col += 8;
        }
        Ok(())
    }

    /// Saves the pre-filter boundary row for the next row's intra prediction.
    pub(crate) fn save_shadow(&mut self, sb_row: usize) {
        self.frame.save_shadow_row(sb_row);
    }

    /// Saves the pre-filter boundary row and copies the reconstructed
    /// superblock row out for the loop-filter thread.
    pub(crate) fn save_and_copy_row(&mut self, buf: &mut crate::frame::RowBuf, sb_row: usize) {
        self.frame.save_shadow_row(sb_row);
        buf.copy_from(self.frame, sb_row);
    }

    fn decode_sb(&mut self, dec: &mut RangeDecoder, row: usize, col: usize, bl: u8) -> Result<()> {
        let c = usize::from(
            ((self.state.above_part[col] >> (3 - bl)) & 1)
                | (((self.state.left_part[row & 7] >> (3 - bl)) & 1) << 1),
        );
        let p = if self.cfg.keyframe || self.cfg.intra {
            &tables::KF_PARTITION_PROBS[bl as usize][c]
        } else {
            &self.probs.partition[bl as usize][c]
        };
        let hbs = 4usize >> bl;
        let bp;
        if bl == 3 {
            let t = dec.tree(&PARTITION_TREE, p);
            bp = t;
            self.decode_block(dec, row, col, bl, bp)?;
        } else if col + hbs < self.frame.mi_cols {
            if row + hbs < self.frame.mi_rows {
                let t = dec.tree(&PARTITION_TREE, p);
                bp = t;
                match bp {
                    0 => self.decode_block(dec, row, col, bl, 0)?,
                    1 => {
                        self.decode_block(dec, row, col, bl, 1)?;
                        self.decode_block(dec, row + hbs, col, bl, 1)?;
                    }
                    2 => {
                        self.decode_block(dec, row, col, bl, 2)?;
                        self.decode_block(dec, row, col + hbs, bl, 2)?;
                    }
                    _ => {
                        self.decode_sb(dec, row, col, bl + 1)?;
                        self.decode_sb(dec, row, col + hbs, bl + 1)?;
                        self.decode_sb(dec, row + hbs, col, bl + 1)?;
                        self.decode_sb(dec, row + hbs, col + hbs, bl + 1)?;
                    }
                }
            } else if dec.bit(p[1]) {
                bp = 3;
                self.decode_sb(dec, row, col, bl + 1)?;
                self.decode_sb(dec, row, col + hbs, bl + 1)?;
            } else {
                bp = 1;
                self.decode_block(dec, row, col, bl, 1)?;
            }
        } else if row + hbs < self.frame.mi_rows {
            if dec.bit(p[2]) {
                bp = 3;
                self.decode_sb(dec, row, col, bl + 1)?;
                self.decode_sb(dec, row + hbs, col, bl + 1)?;
            } else {
                bp = 2;
                self.decode_block(dec, row, col, bl, 2)?;
            }
        } else {
            bp = 3;
            self.decode_sb(dec, row, col, bl + 1)?;
        }
        self.counts.partition[bl as usize][c][bp as usize] += 1;
        Ok(())
    }

    fn decode_block(
        &mut self,
        dec: &mut RangeDecoder,
        row: usize,
        col: usize,
        bl: u8,
        bp: u8,
    ) -> Result<()> {
        let bs = bl * 3 + bp;
        self.state.bs = bs;
        let w4 = BWH4[bs as usize][0];
        let h4 = BWH4[bs as usize][1];
        self.state.row = row;
        self.state.col = col;
        self.state.row7 = row & 7;
        self.state.col7 = col & 7;
        self.state.min_mv = (-(128 + (col * 64) as i32), -(128 + (row * 64) as i32));
        // libvpx allows the block to overhang the frame by up to
        // MV_BORDER (16 pixels); overhanging blocks therefore get a
        // negative right/bottom margin instead of zero.
        self.state.max_mv = (
            (self.frame.mi_cols as i32 - col as i32 - w4 as i32) * 64 + 128,
            (self.frame.mi_rows as i32 - row as i32 - h4 as i32) * 64 + 128,
        );
        let mut b = self.decode_mode(dec, bs)?;
        b.bs = bs;
        // Section 6.4.22: the chroma transform shrinks only on the axes
        // that are actually subsampled.
        b.uvtx = b.tx.saturating_sub(u8::from(
            (self.frame.ss_x == 1 && w4 * 2 == (1usize << b.tx))
                || (self.frame.ss_y == 1 && h4 * 2 == (1usize << b.tx)),
        ));
        let mut has = false;
        if !b.skip {
            let yh = self.decode_plane(dec, &b, 0)?;
            let uh = self.decode_plane(dec, &b, 1)?;
            let vh = self.decode_plane(dec, &b, 2)?;
            has = yh || uh || vh;
        }
        if !has && !b.intra && bs <= BS_8X8 {
            b.skip = true;
        }
        if b.skip {
            self.zero_nnz(w4, h4);
        }
        self.reconstruct(&b)?;
        self.update_contexts(&b, w4, h4);
        Ok(())
    }

    fn zero_nnz(&mut self, w4: usize, h4: usize) {
        let col = self.state.col;
        let row7 = self.state.row7;
        let (ssx, ssy) = (usize::from(self.frame.ss_x), usize::from(self.frame.ss_y));
        for i in 0..w4 * 2 {
            self.state.above_y_nnz[col * 2 + i] = 0;
        }
        let cu = w4 << (1 - ssx);
        let base_col = col << (1 - ssx);

        for i in 0..cu {
            self.state.above_uv_nnz[0][base_col + i] = 0;
            self.state.above_uv_nnz[1][base_col + i] = 0;
        }
        for i in 0..h4 * 2 {
            self.state.left_y_nnz[row7 * 2 + i] = 0;
        }
        let cv = h4 << (1 - ssy);
        let base_row = row7 << (1 - ssy);
        for i in 0..cv {
            self.state.left_uv_nnz[0][base_row + i] = 0;
            self.state.left_uv_nnz[1][base_row + i] = 0;
        }
    }

    fn update_contexts(&mut self, b: &Block, w4: usize, h4: usize) {
        let col = self.state.col;
        let row7 = self.state.row7;
        for i in 0..w4 {
            self.state.above_skip[col + i] = b.skip as u8;
            self.state.above_tx[col + i] = b.tx;
            self.state.above_part[col + i] = ABOVE_CTX[b.bs as usize];
            if !self.cfg.keyframe && !self.cfg.intra {
                self.state.above_intra[col + i] = b.intra as u8;
                self.state.above_comp[col + i] = b.comp as u8;
                self.state.above_mode[col + i] = b.mode[3];
                if !b.intra {
                    let vref = b.refs[if b.comp {
                        usize::from(self.cfg.signbias[self.cfg.varcomp[0] as usize])
                    } else {
                        0
                    }];
                    self.state.above_ref[col + i] = vref.max(1) as u8 - 1;
                    if self.cfg.filter_mode == 4 {
                        self.state.above_filter[col + i] = b.filter;
                    }
                }
            }
        }
        for i in 0..h4 {
            self.state.left_skip[row7 + i] = b.skip as u8;
            self.state.left_tx[row7 + i] = b.tx;
            self.state.left_part[row7 + i] = LEFT_CTX[b.bs as usize];
            if !self.cfg.keyframe && !self.cfg.intra {
                self.state.left_intra[row7 + i] = b.intra as u8;
                self.state.left_comp[row7 + i] = b.comp as u8;
                self.state.left_mode[row7 + i] = b.mode[3];
                if !b.intra {
                    let vref = b.refs[if b.comp {
                        usize::from(self.cfg.signbias[self.cfg.varcomp[0] as usize])
                    } else {
                        0
                    }];
                    self.state.left_ref[row7 + i] = vref.max(1) as u8 - 1;
                    if self.cfg.filter_mode == 4 {
                        self.state.left_filter[row7 + i] = b.filter;
                    }
                }
            }
        }
        if !self.cfg.keyframe && !self.cfg.intra {
            if b.bs > BS_8X8 {
                self.state.left_mv[row7 * 2] = b.mv[1];
                self.state.left_mv[row7 * 2 + 1] = b.mv[3];
                self.state.above_mv[col * 2] = b.mv[2];
                self.state.above_mv[col * 2 + 1] = b.mv[3];
            } else {
                for n in 0..w4 * 2 {
                    self.state.above_mv[col * 2 + n] = b.mv[3];
                }
                for n in 0..h4 * 2 {
                    self.state.left_mv[row7 * 2 + n] = b.mv[3];
                }
            }
        }
        let bw = w4.min(self.frame.mi_cols.saturating_sub(self.state.col));
        let bh = h4.min(self.frame.mi_rows.saturating_sub(self.state.row));
        for y in 0..bh {
            for x in 0..bw {
                let idx = (self.state.row + y) * self.frame.mi_cols + self.state.col + x;
                let m = &mut std::sync::Arc::make_mut(&mut self.frame.mi)[idx];
                m.skip = b.skip as u8;
                m.tx = b.tx;
                m.size = b.bs;
                m.mode = b.mode[3];
                m.seg = b.seg;
                m.refs = if b.intra {
                    [-1, -1]
                } else if b.comp {
                    [b.refs[0], b.refs[1]]
                } else {
                    [b.refs[0], -1]
                };
                self.frame.mv[idx] = b.mv[3];
                self.frame.sub_mv[idx][0] = [b.mv[0][0], b.mv[1][0], b.mv[2][0], b.mv[3][0]];
                self.frame.sub_mv[idx][1] = [b.mv[0][1], b.mv[1][1], b.mv[2][1], b.mv[3][1]];
                self.frame.sub_mode[idx] = b.mode;
            }
        }
    }

    fn seg_id(&mut self, dec: &mut RangeDecoder, w4: usize, h4: usize) -> u8 {
        let col = self.state.col;
        let row = self.state.row;
        if !self.cfg.seg_enabled {
            return 0;
        }
        let bw = w4.min(self.frame.mi_cols.saturating_sub(col));
        let bh = h4.min(self.frame.mi_rows.saturating_sub(row));
        let predicted = |map: Option<&[u8]>, mi_cols: usize| {
            let mut pred = 7u8;
            if let Some(map) = map {
                for y in 0..bh {
                    for x in 0..bw {
                        pred = pred.min(map[(row + y) * mi_cols + col + x]);
                    }
                }
            }
            if pred == 7 { 0 } else { pred }
        };
        // Section 7.3.4: when the map is not updated it is copied from the
        // last *segmented* frame byte for byte; the block's segment id is
        // the minimum over the copied area.
        let copy_map = |dst: &mut [u8], src: Option<&[u8]>, mi_cols: usize| {
            for y in 0..bh {
                for x in 0..bw {
                    let v = src.map(|m| m[(row + y) * mi_cols + col + x]).unwrap_or(0);
                    dst[(row + y) * mi_cols + col + x] = v;
                }
            }
        };
        let seg;
        if self.cfg.keyframe || self.cfg.intra {
            if !self.cfg.seg_update_map {
                let src = self.segmap;
                let mi_cols = self.frame.mi_cols;
                copy_map(&mut self.frame.segmap, src, mi_cols);
                return 0;
            }
            seg = dec.tree(&SEG_TREE, &self.cfg.seg_tree);
        } else {
            let pred = if self.cfg.errorres {
                0
            } else {
                predicted(self.segmap, self.frame.mi_cols)
            };
            if !self.cfg.seg_update_map {
                let src = self.segmap;
                let mi_cols = self.frame.mi_cols;
                copy_map(&mut self.frame.segmap, src, mi_cols);
                return pred;
            }
            if self.cfg.seg_temporal
                && dec.bit(
                    self.cfg.seg_pred[(self.state.above_segpred[col]
                        + self.state.left_segpred[self.state.row7])
                        as usize],
                )
            {
                for i in 0..w4 {
                    self.state.above_segpred[col + i] = 1;
                }
                for i in 0..h4 {
                    self.state.left_segpred[self.state.row7 + i] = 1;
                }
                seg = pred;
            } else {
                seg = dec.tree(&SEG_TREE, &self.cfg.seg_tree);
                for i in 0..w4 {
                    self.state.above_segpred[col + i] = 0;
                }
                for i in 0..h4 {
                    self.state.left_segpred[self.state.row7 + i] = 0;
                }
            }
        }
        let mi_cols = self.frame.mi_cols;
        for y in 0..bh {
            for x in 0..bw {
                self.frame.segmap[(row + y) * mi_cols + col + x] = seg;
            }
        }
        seg
    }

    fn decode_mode(&mut self, dec: &mut RangeDecoder, bs: u8) -> Result<Block> {
        let mut b = Block {
            bs,
            ..Block::default()
        };
        let w4 = BWH4[bs as usize][0];
        let h4 = BWH4[bs as usize][1];
        let have_a = self.state.row > 0;
        let have_l = self.state.col > self.state.tile_col_start;
        b.seg = self.seg_id(dec, w4, h4);
        b.skip = self.cfg.seg_enabled && self.cfg.feat_enabled[b.seg as usize][3];
        if !b.skip {
            let c = self.state.left_skip[self.state.row7] + self.state.above_skip[self.state.col];
            let bit = dec.bit(self.probs.skip[c as usize]);
            self.counts.skip[c as usize][bit as usize] += 1;
            b.skip = bit;
        }
        if self.cfg.keyframe || self.cfg.intra {
            b.intra = true;
        } else if self.cfg.seg_enabled && self.cfg.feat_enabled[b.seg as usize][2] {
            b.intra = self.cfg.feat[b.seg as usize][2] == 0;
        } else {
            let c = if have_a && have_l {
                let mut c =
                    self.state.above_intra[self.state.col] + self.state.left_intra[self.state.row7];
                if c == 2 {
                    c += 1;
                }
                c
            } else if have_a {
                2 * self.state.above_intra[self.state.col]
            } else if have_l {
                2 * self.state.left_intra[self.state.row7]
            } else {
                0
            };
            let bit = dec.bit(self.probs.intra[c as usize]);
            self.counts.intra[c as usize][bit as usize] += 1;
            b.intra = !bit;
        }
        let max_tx = MAX_TX[bs as usize];
        if (b.intra || !b.skip) && self.cfg.tx_mode == 4 {
            let c = if have_a {
                if have_l {
                    ((if self.state.above_skip[self.state.col] != 0 {
                        max_tx
                    } else {
                        self.state.above_tx[self.state.col]
                    }) + (if self.state.left_skip[self.state.row7] != 0 {
                        max_tx
                    } else {
                        self.state.left_tx[self.state.row7]
                    })) > max_tx
                } else if self.state.above_skip[self.state.col] != 0 {
                    true
                } else {
                    self.state.above_tx[self.state.col] * 2 > max_tx
                }
            } else if have_l {
                if self.state.left_skip[self.state.row7] != 0 {
                    true
                } else {
                    self.state.left_tx[self.state.row7] * 2 > max_tx
                }
            } else {
                true
            };
            let c = usize::from(c);
            b.tx = match max_tx {
                3 => {
                    let mut t = dec.bit(self.probs.tx32p[c][0]) as u8;
                    if t != 0 {
                        t += dec.bit(self.probs.tx32p[c][1]) as u8;
                        if t == 2 {
                            t += dec.bit(self.probs.tx32p[c][2]) as u8;
                        }
                    }
                    self.counts.tx32p[c][t as usize] += 1;
                    t
                }
                2 => {
                    let mut t = dec.bit(self.probs.tx16p[c][0]) as u8;
                    if t != 0 {
                        t += dec.bit(self.probs.tx16p[c][1]) as u8;
                    }
                    self.counts.tx16p[c][t as usize] += 1;
                    t
                }
                1 => {
                    let t = dec.bit(self.probs.tx8p[c]) as u8;
                    self.counts.tx8p[c][t as usize] += 1;
                    t
                }
                _ => 0,
            };
        } else {
            b.tx = max_tx.min(self.cfg.tx_mode);
        }
        if self.cfg.keyframe || self.cfg.intra {
            b.comp = false;
            if bs > BS_8X8 {
                let mut a = [
                    self.state.above_mode[self.state.col * 2],
                    self.state.above_mode[self.state.col * 2 + 1],
                ];
                let mut l = [
                    self.state.left_mode[self.state.row7 * 2],
                    self.state.left_mode[self.state.row7 * 2 + 1],
                ];
                b.mode[0] = dec.tree(
                    &INTRA_TREE,
                    &tables::KF_YMODE_PROBS[a[0] as usize][l[0] as usize][..9],
                );
                a[0] = b.mode[0];
                if bs != 10 {
                    b.mode[1] = dec.tree(
                        &INTRA_TREE,
                        &tables::KF_YMODE_PROBS[a[1] as usize][b.mode[0] as usize][..9],
                    );
                    l[0] = b.mode[1];
                    a[1] = b.mode[1];
                } else {
                    l[0] = b.mode[0];
                    a[1] = b.mode[0];
                    b.mode[1] = b.mode[0];
                }
                if bs != 11 {
                    b.mode[2] = dec.tree(
                        &INTRA_TREE,
                        &tables::KF_YMODE_PROBS[a[0] as usize][l[1] as usize][..9],
                    );
                    a[0] = b.mode[2];
                    if bs != 10 {
                        b.mode[3] = dec.tree(
                            &INTRA_TREE,
                            &tables::KF_YMODE_PROBS[a[1] as usize][b.mode[2] as usize][..9],
                        );
                        l[1] = b.mode[3];
                        a[1] = b.mode[3];
                    } else {
                        l[1] = b.mode[2];
                        a[1] = b.mode[2];
                        b.mode[3] = b.mode[2];
                    }
                } else {
                    b.mode[2] = b.mode[0];
                    l[1] = b.mode[1];
                    a[1] = b.mode[1];
                    b.mode[3] = b.mode[1];
                }
                self.state.above_mode[self.state.col * 2] = a[0];
                self.state.above_mode[self.state.col * 2 + 1] = a[1];
                self.state.left_mode[self.state.row7 * 2] = l[0];
                self.state.left_mode[self.state.row7 * 2 + 1] = l[1];
            } else {
                let a = self.state.above_mode[self.state.col * 2];
                let l = self.state.left_mode[self.state.row7 * 2];
                b.mode[0] = dec.tree(
                    &INTRA_TREE,
                    &tables::KF_YMODE_PROBS[a as usize][l as usize][..9],
                );
                b.mode[1] = b.mode[0];
                b.mode[2] = b.mode[0];
                b.mode[3] = b.mode[0];
                for i in 0..BWH4[bs as usize][0] * 2 {
                    self.state.above_mode[self.state.col * 2 + i] = b.mode[0];
                }
                for i in 0..BWH4[bs as usize][1] * 2 {
                    self.state.left_mode[self.state.row7 * 2 + i] = b.mode[0];
                }
            }
            b.uvmode = dec.tree(
                &INTRA_TREE,
                &tables::KF_UVMODE_PROBS[b.mode[3] as usize][..9],
            );
        } else if b.intra {
            b.comp = false;
            if bs > BS_8X8 {
                for i in 0..4 {
                    if i == 1 && bs == 10 {
                        b.mode[1] = b.mode[0];
                        continue;
                    }
                    if i >= 2 && bs == 11 {
                        if i == 2 {
                            b.mode[2] = b.mode[0];
                            b.mode[3] = b.mode[1];
                        }
                        continue;
                    }
                    if i == 3 && bs == 10 {
                        b.mode[3] = b.mode[2];
                        continue;
                    }
                    b.mode[i] = dec.tree(&INTRA_TREE, &self.probs.y_mode[0]);
                    self.counts.y_mode[0][b.mode[i] as usize] += 1;
                }
            } else {
                let sz = SIZE_GROUP[bs as usize];
                b.mode[0] = dec.tree(&INTRA_TREE, &self.probs.y_mode[sz]);
                b.mode[1] = b.mode[0];
                b.mode[2] = b.mode[0];
                b.mode[3] = b.mode[0];
                self.counts.y_mode[sz][b.mode[3] as usize] += 1;
            }
            b.uvmode = dec.tree(&INTRA_TREE, &self.probs.uv_mode[b.mode[3] as usize]);
            self.counts.uv_mode[b.mode[3] as usize][b.uvmode as usize] += 1;
        } else {
            self.decode_inter(dec, &mut b, bs, have_a, have_l)?;
        }
        Ok(b)
    }

    // The remaining functions are implemented below.
}

impl<'a> Tile<'a> {
    fn decode_plane(&mut self, dec: &mut RangeDecoder, b: &Block, plane: usize) -> Result<bool> {
        let (tx, w4, h4, end_x, end_y, base_col, base_row);
        if plane == 0 {
            tx = b.tx as usize;
            w4 = BWH4[b.bs as usize][0] * 2;
            h4 = BWH4[b.bs as usize][1] * 2;
            end_x = (2 * (self.frame.mi_cols - self.state.col)).min(w4);
            end_y = (2 * (self.frame.mi_rows - self.state.row)).min(h4);
            base_col = self.state.col * 2;
            base_row = self.state.row7 * 2;
        } else {
            let (ssx, ssy) = (usize::from(self.frame.ss_x), usize::from(self.frame.ss_y));
            tx = b.uvtx as usize;
            w4 = (BWH4[b.bs as usize][0] * 2) >> ssx;
            h4 = (BWH4[b.bs as usize][1] * 2) >> ssy;
            end_x =
                (2 * (self.frame.mi_cols - self.state.col)).min(BWH4[b.bs as usize][0] * 2) >> ssx;
            end_y =
                (2 * (self.frame.mi_rows - self.state.row)).min(BWH4[b.bs as usize][1] * 2) >> ssy;
            base_col = self.state.col << (1 - ssx);
            base_row = self.state.row7 << (1 - ssy);
        }
        let step = 1usize << tx;
        let nblocks = end_y.div_ceil(step) * end_x.div_ceil(step);
        let area = 1usize << (2 * tx + 4);
        let bands = &scan::BAND_COUNTS[tx];
        let intra = b.intra;
        let lossless = self.cfg.lossless;
        let qmul = self.cfg.qmul[b.seg as usize][usize::from(plane > 0)];
        let depth = self.frame.depth;
        let origin_block = plane == 0 && self.state.row == 0 && self.state.col == 0;
        let mut a_buf = [0u8; 32];
        let mut l_buf = [0u8; 32];
        let (a_len, l_len);
        {
            let (a_src, l_src): (&[u8], &[u8]) = if plane == 0 {
                (
                    &self.state.above_y_nnz[base_col..],
                    &self.state.left_y_nnz[base_row..],
                )
            } else {
                let p = plane - 1;
                (
                    &self.state.above_uv_nnz[p][base_col..],
                    &self.state.left_uv_nnz[p][base_row..],
                )
            };
            a_len = end_x.min(a_src.len());
            l_len = end_y.min(l_src.len());
            a_buf[..a_len].copy_from_slice(&a_src[..a_len]);
            l_buf[..l_len].copy_from_slice(&l_src[..l_len]);
        }
        if tx != 0 {
            merge_ctx(&mut a_buf, end_x, step);
            merge_ctx(&mut l_buf, end_y, step);
        }
        let (probs, counts, state) = (self.probs, &mut *self.counts, &mut *self.state);
        let (coefs, eobs) = match plane {
            0 => (&mut state.y_coefs, &mut state.y_eob),
            1 => (&mut state.u_coefs, &mut state.u_eob),
            _ => (&mut state.v_coefs, &mut state.v_eob),
        };
        if coefs.len() < nblocks * area {
            coefs.resize(nblocks * area, 0);
        }
        if eobs.len() < nblocks {
            eobs.resize(nblocks, 0);
        }
        let mut has = false;
        let mut n = 0usize;
        let mut y = 0;
        while y < end_y {
            let mut x = 0;
            while x < end_x {
                let ttype = if plane == 0 {
                    if tx == 0 {
                        if lossless || !intra {
                            0
                        } else if b.bs > BS_8X8 {
                            scan::intra_type(b.mode[y * 2 + x])
                        } else {
                            scan::intra_type(b.mode[0])
                        }
                    } else if tx == 3 {
                        0
                    } else {
                        scan::intra_type(b.mode[0])
                    }
                } else {
                    0
                };
                let sc = scan::scan(tx, ttype);
                let nb = scan::neighbors(tx, ttype);
                let nnz = a_buf[x] + l_buf[y];
                let ptype = usize::from(plane > 0);
                let eob = decode_tokens(
                    dec,
                    probs,
                    counts,
                    tx,
                    ptype,
                    intra,
                    qmul,
                    nnz as usize,
                    sc,
                    nb,
                    bands,
                    depth,
                    origin_block && n == 0,
                    &mut coefs[n * area..(n + 1) * area],
                );
                a_buf[x] = u8::from(eob != 0);
                l_buf[y] = u8::from(eob != 0);
                eobs[n] = eob.min(255) as u8;
                has |= eob != 0;
                n += 1;
                x += step;
            }
            y += step;
        }
        if tx != 0 {
            splat_ctx(&mut a_buf, end_x, step, end_x == w4);
            splat_ctx(&mut l_buf, end_y, step, end_y == h4);
        }
        if plane == 0 {
            self.state.above_y_nnz[base_col..base_col + a_len].copy_from_slice(&a_buf[..a_len]);
            self.state.left_y_nnz[base_row..base_row + l_len].copy_from_slice(&l_buf[..l_len]);
        } else {
            let p = plane - 1;
            self.state.above_uv_nnz[p][base_col..base_col + a_len].copy_from_slice(&a_buf[..a_len]);
            self.state.left_uv_nnz[p][base_row..base_row + l_len].copy_from_slice(&l_buf[..l_len]);
        }
        Ok(has)
    }

    fn reconstruct(&mut self, b: &Block) -> Result<()> {
        let base_col = self.state.col;
        let base_row = self.state.row;
        let tile_col_start = self.state.tile_col_start;
        let base_x = base_col * 8;
        let base_y = base_row * 8;
        let max = self.frame.max;
        let w4 = BWH4[b.bs as usize][0] * 2;
        let h4 = BWH4[b.bs as usize][1] * 2;
        let end_x = (2 * (self.frame.mi_cols - base_col)).min(w4);
        let end_y = (2 * (self.frame.mi_rows - base_row)).min(h4);
        let lossless = self.cfg.lossless;
        if b.intra {
            let step = 1usize << b.tx;
            let area = 1usize << (2 * b.tx as usize + 4);
            let mut n = 0;
            let mut y = 0;
            while y < end_y {
                let mut x = 0;
                while x < end_x {
                    let mode = if b.bs > BS_8X8 && b.tx == 0 {
                        b.mode[y * 2 + x]
                    } else {
                        b.mode[0]
                    };
                    let have_left = base_col > tile_col_start || x > 0;
                    let have_above = base_row > 0 || y > 0;
                    let not_right = x + step < end_x;
                    let block_y = base_y + 4 * y;
                    let above_shadow = block_y.is_multiple_of(64) && block_y > 0;
                    intra::predict(
                        self.frame,
                        0,
                        base_x + 4 * x,
                        base_y + 4 * y,
                        1 << (b.tx + 2),
                        b.tx,
                        mode,
                        have_left,
                        have_above,
                        not_right,
                        above_shadow,
                    );
                    if !b.skip {
                        let eob = self.state.y_eob.get(n).copied().unwrap_or(0);
                        if eob != 0 {
                            let block = &self.state.y_coefs[n * area..(n + 1) * area];
                            let stride = self.frame.stride;
                            let off = (base_y + 4 * y) * stride + base_x + 4 * x;
                            let tx_type = if b.tx == 3 { 0 } else { scan::intra_type(mode) };
                            if eob == 1 && !lossless && tx_type == 0 {
                                transform::add_block_dc(
                                    &mut self.frame.y[off..],
                                    stride,
                                    1 << (b.tx + 2),
                                    block[0],
                                    max,
                                );
                            } else {
                                transform::add_block(
                                    &mut self.frame.y[off..],
                                    stride,
                                    block,
                                    b.tx as u32 + 2,
                                    tx_type,
                                    lossless,
                                    max,
                                    &mut self.state.tx_scratch,
                                );
                            }
                        }
                    }
                    n += 1;
                    x += step;
                }
                y += step;
            }
            let uvtx = b.uvtx;
            let step = 1usize << uvtx;
            let area = 1usize << (2 * uvtx as usize + 4);
            let (ssx, ssy) = (usize::from(self.frame.ss_x), usize::from(self.frame.ss_y));
            let end_x =
                (2 * (self.frame.mi_cols - base_col)).min(BWH4[b.bs as usize][0] * 2) >> ssx;
            let end_y =
                (2 * (self.frame.mi_rows - base_row)).min(BWH4[b.bs as usize][1] * 2) >> ssy;
            let uv_base_x = (base_col * 8) >> ssx;
            let uv_base_y = (base_row * 8) >> ssy;
            for plane in 1..3 {
                let mut n = 0;
                let mut y = 0;
                while y < end_y {
                    let mut x = 0;
                    while x < end_x {
                        let have_left = base_col > tile_col_start || x > 0;
                        let have_above = base_row > 0 || y > 0;
                        let csb = 64usize >> ssy;
                        let block_y = uv_base_y + 4 * y;
                        let above_shadow = block_y.is_multiple_of(csb) && block_y > 0;
                        intra::predict(
                            self.frame,
                            plane,
                            uv_base_x + 4 * x,
                            uv_base_y + 4 * y,
                            1 << (uvtx + 2),
                            uvtx,
                            b.uvmode,
                            have_left,
                            have_above,
                            x + step < end_x,
                            above_shadow,
                        );
                        if !b.skip {
                            let (coefs, eobs) = if plane == 1 {
                                (&self.state.u_coefs, &self.state.u_eob)
                            } else {
                                (&self.state.v_coefs, &self.state.v_eob)
                            };
                            let eob = eobs.get(n).copied().unwrap_or(0);
                            if eob != 0 {
                                let block = &coefs[n * area..(n + 1) * area];
                                let stride = self.frame.pstride(plane);
                                let off = (uv_base_y + 4 * y) * stride + uv_base_x + 4 * x;
                                if eob == 1 && !lossless {
                                    transform::add_block_dc(
                                        &mut self.frame.plane_mut(plane)[off..],
                                        stride,
                                        1 << (uvtx + 2),
                                        block[0],
                                        max,
                                    );
                                } else {
                                    transform::add_block(
                                        &mut self.frame.plane_mut(plane)[off..],
                                        stride,
                                        block,
                                        uvtx as u32 + 2,
                                        0,
                                        lossless,
                                        max,
                                        &mut self.state.tx_scratch,
                                    );
                                }
                            }
                        }
                        n += 1;
                        x += step;
                    }
                    y += step;
                }
            }
        } else {
            self.predict_inter(b, base_x, base_y, w4, h4)?;
            if !b.skip {
                let step = 1usize << b.tx;
                let area = 1usize << (2 * b.tx as usize + 4);
                let mut n = 0;
                let mut y = 0;
                while y < end_y {
                    let mut x = 0;
                    while x < end_x {
                        let eob = self.state.y_eob.get(n).copied().unwrap_or(0);
                        if eob != 0 {
                            let block = &self.state.y_coefs[n * area..(n + 1) * area];
                            let stride = self.frame.stride;
                            let off = (base_y + 4 * y) * stride + base_x + 4 * x;
                            if eob == 1 && !lossless {
                                transform::add_block_dc(
                                    &mut self.frame.y[off..],
                                    stride,
                                    1 << (b.tx + 2),
                                    block[0],
                                    max,
                                );
                            } else {
                                transform::add_block(
                                    &mut self.frame.y[off..],
                                    stride,
                                    block,
                                    b.tx as u32 + 2,
                                    0,
                                    lossless,
                                    max,
                                    &mut self.state.tx_scratch,
                                );
                            }
                        }
                        n += 1;
                        x += step;
                    }
                    y += step;
                }
                let uvtx = b.uvtx;
                let step = 1usize << uvtx;
                let area = 1usize << (2 * uvtx as usize + 4);
                let (ssx, ssy) = (usize::from(self.frame.ss_x), usize::from(self.frame.ss_y));
                let end_x =
                    (2 * (self.frame.mi_cols - base_col)).min(BWH4[b.bs as usize][0] * 2) >> ssx;
                let end_y =
                    (2 * (self.frame.mi_rows - base_row)).min(BWH4[b.bs as usize][1] * 2) >> ssy;
                let uv_base_x = (base_col * 8) >> ssx;
                let uv_base_y = (base_row * 8) >> ssy;
                for plane in 1..3 {
                    let (coefs, eobs) = if plane == 1 {
                        (&self.state.u_coefs, &self.state.u_eob)
                    } else {
                        (&self.state.v_coefs, &self.state.v_eob)
                    };
                    let mut n = 0;
                    let mut y = 0;
                    while y < end_y {
                        let mut x = 0;
                        while x < end_x {
                            let eob = eobs.get(n).copied().unwrap_or(0);
                            if eob != 0 {
                                let block = &coefs[n * area..(n + 1) * area];
                                let stride = self.frame.pstride(plane);
                                let off = (uv_base_y + 4 * y) * stride + uv_base_x + 4 * x;
                                if eob == 1 && !lossless {
                                    transform::add_block_dc(
                                        &mut self.frame.plane_mut(plane)[off..],
                                        stride,
                                        1 << (uvtx + 2),
                                        block[0],
                                        max,
                                    );
                                } else {
                                    transform::add_block(
                                        &mut self.frame.plane_mut(plane)[off..],
                                        stride,
                                        block,
                                        uvtx as u32 + 2,
                                        0,
                                        lossless,
                                        max,
                                        &mut self.state.tx_scratch,
                                    );
                                }
                            }
                            n += 1;
                            x += step;
                        }
                        y += step;
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a> Tile<'a> {
    /// Inter-mode probability context from the available neighbours.
    fn mode_context(&self, have_a: bool, have_l: bool, above: u8, left: u8) -> usize {
        const ONE: [u8; 14] = [5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 2, 2, 1, 3];
        match (have_a, have_l) {
            (true, true) => INTER_MODE_CTX[above as usize][left as usize] as usize,
            (true, false) => ONE[above as usize] as usize,
            (false, true) => ONE[left as usize] as usize,
            (false, false) => 2,
        }
    }

    fn decode_inter(
        &mut self,
        dec: &mut RangeDecoder,
        b: &mut Block,
        bs: u8,
        have_a: bool,
        have_l: bool,
    ) -> Result<()> {
        self.decode_refs(dec, b, have_a, have_l);
        if bs <= BS_8X8 {
            if self.cfg.seg_enabled && self.cfg.feat_enabled[b.seg as usize][3] {
                b.mode[0] = 12;
                b.mode[1] = 12;
                b.mode[2] = 12;
                b.mode[3] = 12;
            } else {
                let c = self.mode_context(
                    have_a,
                    have_l,
                    self.state.above_mode[self.state.col + OFF[bs as usize]],
                    self.state.left_mode[self.state.row7 + OFF[bs as usize]],
                );
                b.mode[0] = dec.tree(&INTER_MODE_TREE, &self.probs.mv_mode[c as usize]);
                b.mode[1] = b.mode[0];
                b.mode[2] = b.mode[0];
                b.mode[3] = b.mode[0];
                self.counts.mv_mode[c as usize][b.mode[0] as usize - 10] += 1;
            }
        }
        if self.cfg.filter_mode == 4 {
            let c = if have_a && self.state.above_mode[self.state.col] >= 10 {
                if have_l && self.state.left_mode[self.state.row7] >= 10 {
                    if self.state.above_filter[self.state.col]
                        == self.state.left_filter[self.state.row7]
                    {
                        self.state.left_filter[self.state.row7]
                    } else {
                        3
                    }
                } else {
                    self.state.above_filter[self.state.col]
                }
            } else if have_l && self.state.left_mode[self.state.row7] >= 10 {
                self.state.left_filter[self.state.row7]
            } else {
                3
            };
            let id = dec.tree(&FILTER_TREE, &self.probs.filter[c as usize]);
            self.counts.filter[c as usize][id as usize] += 1;
            b.filter = id;
        } else {
            b.filter = self.cfg.filter_mode;
        }
        if bs > BS_8X8 {
            // Sub-8x8 blocks code one mode and one motion vector per 4x4
            // sub-block, in the same order as the reference decoder.
            let c = self.mode_context(
                have_a,
                have_l,
                self.state.above_mode[self.state.col],
                self.state.left_mode[self.state.row7],
            );
            for i in 0..4usize {
                if i == 1 && bs == 10 {
                    b.mode[1] = b.mode[0];
                    b.mv[1] = b.mv[0];
                    continue;
                }
                if i >= 2 && bs == 11 {
                    if i == 2 {
                        b.mode[2] = b.mode[0];
                        b.mode[3] = b.mode[1];
                        b.mv[2] = b.mv[0];
                        b.mv[3] = b.mv[1];
                    }
                    continue;
                }
                if i == 3 && bs == 10 {
                    b.mode[3] = b.mode[2];
                    b.mv[3] = b.mv[2];
                    continue;
                }
                let mode = dec.tree(&INTER_MODE_TREE, &self.probs.mv_mode[c as usize]);
                self.counts.mv_mode[c as usize][mode as usize - 10] += 1;
                b.mode[i] = mode;
                self.fill_mv(dec, b, i, mode, i as i32)?;
            }
        } else {
            self.fill_mv(dec, b, 0, b.mode[0], -1)?;
            for i in 1..4 {
                b.mv[i] = b.mv[0];
            }
        }
        Ok(())
    }

    fn decode_refs(&mut self, dec: &mut RangeDecoder, b: &mut Block, have_a: bool, have_l: bool) {
        if self.cfg.seg_enabled && self.cfg.feat_enabled[b.seg as usize][2] {
            b.comp = false;
            b.refs[0] = self.cfg.feat[b.seg as usize][2] as i8;
            b.refs[1] = -1;
            return;
        }
        if self.cfg.comp_mode != 2 {
            b.comp = self.cfg.comp_mode == 1;
        } else {
            let c = if have_a {
                if have_l {
                    if self.state.above_comp[self.state.col] != 0
                        && self.state.left_comp[self.state.row7] != 0
                    {
                        4
                    } else if self.state.above_comp[self.state.col] != 0 {
                        2 + usize::from(
                            self.state.left_intra[self.state.row7] != 0
                                || i32::from(self.state.left_ref[self.state.row7])
                                    == i32::from(self.cfg.fixcomp),
                        )
                    } else if self.state.left_comp[self.state.row7] != 0 {
                        2 + usize::from(
                            self.state.above_intra[self.state.col] != 0
                                || i32::from(self.state.above_ref[self.state.col])
                                    == i32::from(self.cfg.fixcomp),
                        )
                    } else {
                        usize::from(
                            (self.state.above_intra[self.state.col] == 0
                                && i32::from(self.state.above_ref[self.state.col])
                                    == i32::from(self.cfg.fixcomp))
                                ^ (self.state.left_intra[self.state.row7] == 0
                                    && i32::from(self.state.left_ref[self.state.row7])
                                        == i32::from(self.cfg.fixcomp)),
                        )
                    }
                } else if self.state.above_comp[self.state.col] != 0 {
                    3
                } else {
                    usize::from(
                        self.state.above_intra[self.state.col] == 0
                            && i32::from(self.state.above_ref[self.state.col])
                                == i32::from(self.cfg.fixcomp),
                    )
                }
            } else if have_l {
                if self.state.left_comp[self.state.row7] != 0 {
                    3
                } else {
                    usize::from(
                        self.state.left_intra[self.state.row7] == 0
                            && i32::from(self.state.left_ref[self.state.row7])
                                == i32::from(self.cfg.fixcomp),
                    )
                }
            } else {
                1
            };
            let bit = dec.bit(self.probs.comp[c]);
            self.counts.comp[c][bit as usize] += 1;
            b.comp = bit;
        }
        if b.comp {
            let fix_idx = usize::from(self.cfg.signbias[self.cfg.fixcomp as usize]);
            let var_idx = 1 - fix_idx;
            b.refs[fix_idx] = self.cfg.fixcomp as i8 + 1;
            let v0 = self.cfg.varcomp[0];
            let v1 = self.cfg.varcomp[1];
            let c = if have_a {
                if have_l {
                    if self.state.above_intra[self.state.col] != 0 {
                        if self.state.left_intra[self.state.row7] != 0 {
                            2
                        } else {
                            1 + 2 * usize::from(self.state.left_ref[self.state.row7] != v1)
                        }
                    } else if self.state.left_intra[self.state.row7] != 0 {
                        1 + 2 * usize::from(self.state.above_ref[self.state.col] != v1)
                    } else {
                        let refl = self.state.left_ref[self.state.row7];
                        let refa = self.state.above_ref[self.state.col];
                        if refl == refa && refl == v1 {
                            0
                        } else if self.state.left_comp[self.state.row7] == 0
                            && self.state.above_comp[self.state.col] == 0
                        {
                            if (refa == self.cfg.fixcomp && refl == v0)
                                || (refl == self.cfg.fixcomp && refa == v0)
                            {
                                4
                            } else if refa == refl {
                                3
                            } else {
                                1
                            }
                        } else if self.state.left_comp[self.state.row7] == 0 {
                            if refa == v1 && refl != v1 {
                                1
                            } else if refl == v1 && refa != v1 {
                                2
                            } else {
                                4
                            }
                        } else if self.state.above_comp[self.state.col] == 0 {
                            if refl == v1 && refa != v1 {
                                1
                            } else if refa == v1 && refl != v1 {
                                2
                            } else {
                                4
                            }
                        } else if refl == refa {
                            4
                        } else {
                            2
                        }
                    }
                } else if self.state.above_intra[self.state.col] != 0 {
                    2
                } else if self.state.above_comp[self.state.col] != 0 {
                    4 * usize::from(self.state.above_ref[self.state.col] != v1)
                } else {
                    3 * usize::from(self.state.above_ref[self.state.col] != v1)
                }
            } else if have_l {
                if self.state.left_intra[self.state.row7] != 0 {
                    2
                } else if self.state.left_comp[self.state.row7] != 0 {
                    4 * usize::from(self.state.left_ref[self.state.row7] != v1)
                } else {
                    3 * usize::from(self.state.left_ref[self.state.row7] != v1)
                }
            } else {
                2
            };
            let bit = dec.bit(self.probs.comp_ref[c]);
            self.counts.comp_ref[c][bit as usize] += 1;
            b.refs[var_idx] = self.cfg.varcomp[usize::from(bit)] as i8 + 1;
        } else {
            let c = if have_a && self.state.above_intra[self.state.col] == 0 {
                if have_l && self.state.left_intra[self.state.row7] == 0 {
                    if self.state.left_comp[self.state.row7] != 0 {
                        if self.state.above_comp[self.state.col] != 0 {
                            1 + usize::from(
                                self.cfg.fixcomp == 0
                                    || self.state.left_ref[self.state.row7] == 0
                                    || self.state.above_ref[self.state.col] == 0,
                            )
                        } else {
                            3 * usize::from(self.state.above_ref[self.state.col] == 0)
                                + usize::from(
                                    self.cfg.fixcomp == 0
                                        || self.state.left_ref[self.state.row7] == 0,
                                )
                        }
                    } else if self.state.above_comp[self.state.col] != 0 {
                        3 * usize::from(self.state.left_ref[self.state.row7] == 0)
                            + usize::from(
                                self.cfg.fixcomp == 0 || self.state.above_ref[self.state.col] == 0,
                            )
                    } else {
                        2 * usize::from(self.state.left_ref[self.state.row7] == 0)
                            + 2 * usize::from(self.state.above_ref[self.state.col] == 0)
                    }
                } else if self.state.above_intra[self.state.col] != 0 {
                    2
                } else if self.state.above_comp[self.state.col] != 0 {
                    1 + usize::from(
                        self.cfg.fixcomp == 0 || self.state.above_ref[self.state.col] == 0,
                    )
                } else {
                    4 * usize::from(self.state.above_ref[self.state.col] == 0)
                }
            } else if have_l && self.state.left_intra[self.state.row7] == 0 {
                if self.state.left_comp[self.state.row7] != 0 {
                    1 + usize::from(
                        self.cfg.fixcomp == 0 || self.state.left_ref[self.state.row7] == 0,
                    )
                } else {
                    4 * usize::from(self.state.left_ref[self.state.row7] == 0)
                }
            } else {
                2
            };
            let bit = dec.bit(self.probs.single_ref[c][0]);
            self.counts.single_ref[c][0][bit as usize] += 1;
            if !bit {
                b.refs[0] = 1;
                b.refs[1] = -1;
            } else {
                let c = self.single_ref2_ctx(have_a, have_l);
                let bit = dec.bit(self.probs.single_ref[c][1]);
                self.counts.single_ref[c][1][bit as usize] += 1;
                b.refs[0] = 2 + bit as i8;
                b.refs[1] = -1;
            }
        }
    }

    fn single_ref2_ctx(&self, have_a: bool, have_l: bool) -> usize {
        let fix = i32::from(self.cfg.fixcomp) == 1;
        if have_a {
            if have_l {
                if self.state.left_intra[self.state.row7] != 0 {
                    if self.state.above_intra[self.state.col] != 0 {
                        2
                    } else if self.state.above_comp[self.state.col] != 0 {
                        1 + 2 * usize::from(fix || self.state.above_ref[self.state.col] == 1)
                    } else if self.state.above_ref[self.state.col] == 0 {
                        3
                    } else {
                        4 * usize::from(self.state.above_ref[self.state.col] == 1)
                    }
                } else if self.state.above_intra[self.state.col] != 0 {
                    if self.state.left_comp[self.state.row7] != 0 {
                        1 + 2 * usize::from(fix || self.state.left_ref[self.state.row7] == 1)
                    } else if self.state.left_ref[self.state.row7] == 0 {
                        3
                    } else {
                        4 * usize::from(self.state.left_ref[self.state.row7] == 1)
                    }
                } else if self.state.above_comp[self.state.col] != 0 {
                    if self.state.left_comp[self.state.row7] != 0 {
                        if self.state.left_ref[self.state.row7]
                            == self.state.above_ref[self.state.col]
                        {
                            3 * usize::from(fix || self.state.left_ref[self.state.row7] == 1)
                        } else {
                            2
                        }
                    } else if self.state.left_ref[self.state.row7] == 0 {
                        1 + 2 * usize::from(fix || self.state.above_ref[self.state.col] == 1)
                    } else {
                        3 * usize::from(self.state.left_ref[self.state.row7] == 1)
                            + usize::from(fix || self.state.above_ref[self.state.col] == 1)
                    }
                } else if self.state.left_comp[self.state.row7] != 0 {
                    if self.state.above_ref[self.state.col] == 0 {
                        1 + 2 * usize::from(fix || self.state.left_ref[self.state.row7] == 1)
                    } else {
                        3 * usize::from(self.state.above_ref[self.state.col] == 1)
                            + usize::from(fix || self.state.left_ref[self.state.row7] == 1)
                    }
                } else if self.state.above_ref[self.state.col] == 0 {
                    if self.state.left_ref[self.state.row7] == 0 {
                        3
                    } else {
                        4 * usize::from(self.state.left_ref[self.state.row7] == 1)
                    }
                } else if self.state.left_ref[self.state.row7] == 0 {
                    4 * usize::from(self.state.above_ref[self.state.col] == 1)
                } else {
                    2 * usize::from(self.state.left_ref[self.state.row7] == 1)
                        + 2 * usize::from(self.state.above_ref[self.state.col] == 1)
                }
            } else if self.state.above_intra[self.state.col] != 0
                || (self.state.above_comp[self.state.col] == 0
                    && self.state.above_ref[self.state.col] == 0)
            {
                2
            } else if self.state.above_comp[self.state.col] != 0 {
                3 * usize::from(fix || self.state.above_ref[self.state.col] == 1)
            } else {
                4 * usize::from(self.state.above_ref[self.state.col] == 1)
            }
        } else if have_l {
            if self.state.left_intra[self.state.row7] != 0
                || (self.state.left_comp[self.state.row7] == 0
                    && self.state.left_ref[self.state.row7] == 0)
            {
                2
            } else if self.state.left_comp[self.state.row7] != 0 {
                3 * usize::from(fix || self.state.left_ref[self.state.row7] == 1)
            } else {
                4 * usize::from(self.state.left_ref[self.state.row7] == 1)
            }
        } else {
            2
        }
    }

    fn clamp_mv(&self, mv: Mv) -> Mv {
        Mv {
            x: mv.x.clamp(self.state.min_mv.0, self.state.max_mv.0),
            y: mv.y.clamp(self.state.min_mv.1, self.state.max_mv.1),
        }
    }

    fn fill_mv(
        &mut self,
        dec: &mut RangeDecoder,
        b: &mut Block,
        block: usize,
        mode: u8,
        sb: i32,
    ) -> Result<()> {
        if mode == 12 {
            b.mv[block] = [Mv::default(); 2];
            return Ok(());
        }
        let refs = b.refs;
        let comp = b.comp;
        let bmv = b.mv;
        for j in 0..1 + usize::from(comp) {
            // NEWMV always predicts from the regular spatial candidate list;
            // NEAREST/NEAR use the sub-8x8 specific list of coded neighbours.
            let search = if mode == 13 { -1 } else { sb };
            let mut mv = self.find_ref_mvs(refs[j], j, mode == 11, search, &bmv)?;
            let hp;
            if (mode == 13 || sb == -1)
                && !(self.cfg.allow_hp && mv.x.abs() < 64 && mv.y.abs() < 64)
            {
                hp = false;
                if mv.y & 1 != 0 {
                    mv.y += if mv.y < 0 { 1 } else { -1 };
                }
                if mv.x & 1 != 0 {
                    mv.x += if mv.x < 0 { 1 } else { -1 };
                }
            } else {
                hp = self.cfg.allow_hp && mv.x.abs() < 64 && mv.y.abs() < 64;
            }
            if mode == 13 {
                let joint = dec.tree(&MV_JOINT_TREE, &self.probs.mv_joint);
                self.counts.mv_joint[joint as usize] += 1;
                if joint >= 2 {
                    mv.y += self.read_mv_component(dec, 0, hp);
                }
                if joint & 1 != 0 {
                    mv.x += self.read_mv_component(dec, 1, hp);
                }
            }
            b.mv[block][j] = mv;
        }
        Ok(())
    }

    fn read_mv_component(&mut self, dec: &mut RangeDecoder, idx: usize, hp: bool) -> i32 {
        let p = &self.probs.mv_comp[idx];
        let sign = dec.bit(p.sign);
        self.counts.mv_comp[idx].sign[usize::from(sign)] += 1;
        let c = dec.tree(&MV_CLASS_TREE, &p.classes);
        self.counts.mv_comp[idx].classes[c as usize] += 1;
        let n: i32;
        if c != 0 {
            let mut v = 0i32;
            for m in 0..c as usize {
                let bit = dec.bit(p.bits[m]);
                v |= i32::from(bit) << m;
                self.counts.mv_comp[idx].bits[m][usize::from(bit)] += 1;
            }
            v <<= 3;
            let bit = dec.tree(&MV_FP_TREE, &p.fp);
            self.counts.mv_comp[idx].fp[bit as usize] += 1;
            v |= i32::from(bit) << 1;
            if hp {
                let b = dec.bit(p.hp);
                self.counts.mv_comp[idx].hp[usize::from(b)] += 1;
                v |= i32::from(b);
            } else {
                v |= 1;
                self.counts.mv_comp[idx].hp[1] += 1;
            }
            n = v + (8 << c);
        } else {
            let b0 = dec.bit(p.class0);
            self.counts.mv_comp[idx].class0[usize::from(b0)] += 1;
            let bit = dec.tree(&MV_FP_TREE, &p.class0_fp[usize::from(b0)]);
            self.counts.mv_comp[idx].class0_fp[usize::from(b0)][bit as usize] += 1;
            let mut v = (i32::from(b0) << 3) | (i32::from(bit) << 1);
            if hp {
                let b = dec.bit(p.class0_hp);
                self.counts.mv_comp[idx].class0_hp[usize::from(b)] += 1;
                v |= i32::from(b);
            } else {
                v |= 1;
                self.counts.mv_comp[idx].class0_hp[1] += 1;
            }
            n = v;
        }
        if sign { -(n + 1) } else { n + 1 }
    }

    fn find_ref_mvs(
        &self,
        ref_frame: i8,
        z: usize,
        idx: bool,
        sb: i32,
        bmv: &[[Mv; 2]; 4],
    ) -> Result<Mv> {
        let mut mem: Option<Mv> = None;
        let mut mem_sub: Option<Mv> = None;
        let return_direct = |mv: Mv, mem: &mut Option<Mv>| -> Option<Mv> {
            if !idx {
                Some(mv)
            } else if mem.is_none() {
                *mem = Some(mv);
                None
            } else if Some(mv) != *mem {
                Some(mv)
            } else {
                None
            }
        };
        let return_mv = |mv: Mv, mem: &mut Option<Mv>, mem_sub: &mut Option<Mv>| -> Option<Mv> {
            if sb > 0 {
                if mem_sub.is_none() {
                    let c = self.clamp_mv(mv);
                    if Some(c) != *mem {
                        return Some(c);
                    }
                    *mem_sub = Some(mv);
                } else if *mem_sub != Some(mv) {
                    let c = self.clamp_mv(mv);
                    return Some(if Some(c) != *mem { c } else { Mv::default() });
                }
            } else if !idx {
                return Some(self.clamp_mv(mv));
            } else if mem.is_none() {
                *mem = Some(mv);
            } else if Some(mv) != *mem {
                return Some(self.clamp_mv(mv));
            }
            None
        };
        let return_scale = |mv: Mv, mem: &mut Option<Mv>, mem_sub: &mut Option<Mv>| -> Option<Mv> {
            let neg = Mv { x: -mv.x, y: -mv.y };
            return_mv(neg, mem, mem_sub)
        };
        if sb >= 0 {
            if sb == 2 || sb == 1 {
                if let Some(r) = return_direct(bmv[0][z], &mut mem) {
                    return Ok(r);
                }
            } else if sb == 3 {
                if let Some(r) = return_direct(bmv[2][z], &mut mem) {
                    return Ok(r);
                }
                if let Some(r) = return_direct(bmv[1][z], &mut mem) {
                    return Ok(r);
                }
                if let Some(r) = return_direct(bmv[0][z], &mut mem) {
                    return Ok(r);
                }
            }
            if self.state.row > 0 {
                let i = (self.state.row - 1) * self.frame.mi_cols + self.state.col;
                let rf = self.frame.mi[i].refs;
                if rf[0] == ref_frame {
                    if let Some(r) = return_mv(
                        self.state.above_mv[2 * self.state.col + (sb as usize & 1)][0],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(r);
                    }
                } else if rf[1] == ref_frame {
                    if let Some(r) = return_mv(
                        self.state.above_mv[2 * self.state.col + (sb as usize & 1)][1],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(r);
                    }
                }
            }
            if self.state.col > self.state.tile_col_start {
                let i = self.state.row * self.frame.mi_cols + self.state.col - 1;
                let rf = self.frame.mi[i].refs;
                if rf[0] == ref_frame {
                    if let Some(r) = return_mv(
                        self.state.left_mv[2 * self.state.row7 + ((sb as usize) >> 1)][0],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(r);
                    }
                } else if rf[1] == ref_frame {
                    if let Some(r) = return_mv(
                        self.state.left_mv[2 * self.state.row7 + ((sb as usize) >> 1)][1],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(r);
                    }
                }
            }
        }
        let cand = &MV_REF_BLK_OFF[0]; // replaced below by bs-specific table
        let _ = cand;
        let offs = &MV_REF_BLK_OFF[self.state.bs as usize];
        let start = if sb >= 0 { 2 } else { 0 };
        for i in start..8 {
            let c = offs[i][0] as i32 + self.state.col as i32;
            let r = offs[i][1] as i32 + self.state.row as i32;
            if c >= self.state.tile_col_start as i32
                && c < self.frame.mi_cols as i32
                && r >= 0
                && r < self.frame.mi_rows as i32
            {
                let mi = self.frame.mi[(r as usize) * self.frame.mi_cols + c as usize];
                if mi.refs[0] == ref_frame {
                    if let Some(v) = return_mv(
                        self.frame.mv[(r as usize) * self.frame.mi_cols + c as usize][0],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(v);
                    }
                } else if mi.refs[1] == ref_frame {
                    if let Some(v) = return_mv(
                        self.frame.mv[(r as usize) * self.frame.mi_cols + c as usize][1],
                        &mut mem,
                        &mut mem_sub,
                    ) {
                        return Ok(v);
                    }
                }
            }
        }
        if self.cfg.use_prev_mvs {
            if let Some(prev) = self.prev {
                prev.wait_mi_row(self.state.row)?;
                if let Some((mi, mvs)) = prev.mi_mv_at(self.state.row, self.state.col) {
                    let rf = mi.refs;
                    if rf[0] == ref_frame {
                        if let Some(v) = return_mv(mvs[0], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    } else if rf[1] == ref_frame {
                        if let Some(v) = return_mv(mvs[1], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    }
                }
            }
        }
        let bias = |r: i8| -> bool {
            if (1..=3).contains(&r) {
                self.cfg.signbias[r as usize - 1]
            } else {
                false
            }
        };
        let cur_bias = bias(ref_frame);
        for i in 0..8 {
            let c = offs[i][0] as i32 + self.state.col as i32;
            let r = offs[i][1] as i32 + self.state.row as i32;
            if c >= self.state.tile_col_start as i32
                && c < self.frame.mi_cols as i32
                && r >= 0
                && r < self.frame.mi_rows as i32
            {
                let i2 = (r as usize) * self.frame.mi_cols + c as usize;
                let rf = self.frame.mi[i2].refs;
                let mvs = self.frame.mv[i2];
                if rf[0] != ref_frame && rf[0] >= 0 {
                    if bias(rf[0]) != cur_bias {
                        if let Some(v) = return_scale(mvs[0], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    } else if let Some(v) = return_mv(mvs[0], &mut mem, &mut mem_sub) {
                        return Ok(v);
                    }
                }
                if rf[1] != ref_frame && rf[1] >= 0 && mvs[0] != mvs[1] {
                    if bias(rf[1]) != cur_bias {
                        if let Some(v) = return_scale(mvs[1], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    } else if let Some(v) = return_mv(mvs[1], &mut mem, &mut mem_sub) {
                        return Ok(v);
                    }
                }
            }
        }
        if self.cfg.use_prev_mvs {
            if let Some(prev) = self.prev {
                prev.wait_mi_row(self.state.row)?;
                if let Some((mi, mvs)) = prev.mi_mv_at(self.state.row, self.state.col) {
                    let rf = mi.refs;
                    if rf[0] != ref_frame && rf[0] >= 0 {
                        if bias(rf[0]) != cur_bias {
                            if let Some(v) = return_scale(mvs[0], &mut mem, &mut mem_sub) {
                                return Ok(v);
                            }
                        } else if let Some(v) = return_mv(mvs[0], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    }
                    if rf[1] != ref_frame && rf[1] >= 0 && mvs[0] != mvs[1] {
                        if bias(rf[1]) != cur_bias {
                            if let Some(v) = return_scale(mvs[1], &mut mem, &mut mem_sub) {
                                return Ok(v);
                            }
                        } else if let Some(v) = return_mv(mvs[1], &mut mem, &mut mem_sub) {
                            return Ok(v);
                        }
                    }
                }
            }
        }
        Ok(self.clamp_mv(Mv::default()))
    }

    fn predict_inter(
        &mut self,
        b: &Block,
        bx: usize,
        by: usize,
        _w4: usize,
        _h4: usize,
    ) -> Result<()> {
        let mut regions: [(usize, usize, usize, usize, usize); 4] = [(0, 0, 0, 0, 0); 4];
        let count;
        let (ssx, ssy) = (usize::from(self.frame.ss_x), usize::from(self.frame.ss_y));
        self.state.cur_refs = b.refs;
        let mut cregions: [(usize, usize, usize, usize, Mv, Mv); 4] =
            [(0, 0, 0, 0, Mv::default(), Mv::default()); 4];
        let mut ccount = 1;
        if b.bs <= BS_8X8 {
            let lw = BWH4[b.bs as usize][0] * 8;
            let lh = BWH4[b.bs as usize][1] * 8;
            regions[0] = (bx, by, lw, lh, 3);
            count = 1;
            cregions[0] = (
                bx >> ssx,
                by >> ssy,
                lw >> ssx,
                lh >> ssy,
                b.mv[3][0],
                b.mv[3][1],
            );
        } else {
            match b.bs {
                10 => {
                    regions[0] = (bx, by, 8, 4, 0);
                    regions[1] = (bx, by + 4, 8, 4, 2);
                    count = 2;
                    let avg = Mv {
                        x: round_mv_q2(b.mv[0][0].x + b.mv[2][0].x),
                        y: round_mv_q2(b.mv[0][0].y + b.mv[2][0].y),
                    };
                    let avg1 = Mv {
                        x: round_mv_q2(b.mv[0][1].x + b.mv[2][1].x),
                        y: round_mv_q2(b.mv[0][1].y + b.mv[2][1].y),
                    };
                    if ssy == 1 {
                        cregions[0] = (bx >> ssx, by >> 1, 8 >> ssx, 4, avg, avg1);
                    } else {
                        cregions[0] = (bx >> ssx, by, 8 >> ssx, 4, b.mv[0][0], b.mv[0][1]);
                        let (mv0, mv1) = if ssx == 0 {
                            (b.mv[2][0], b.mv[2][1])
                        } else {
                            (avg, avg1)
                        };
                        cregions[1] = (bx >> ssx, by + 4, 8 >> ssx, 4, mv0, mv1);
                        ccount = 2;
                    }
                }
                11 => {
                    regions[0] = (bx, by, 4, 8, 0);
                    regions[1] = (bx + 4, by, 4, 8, 1);
                    count = 2;
                    let avg = Mv {
                        x: round_mv_q2(b.mv[0][0].x + b.mv[1][0].x),
                        y: round_mv_q2(b.mv[0][0].y + b.mv[1][0].y),
                    };
                    let avg1 = Mv {
                        x: round_mv_q2(b.mv[0][1].x + b.mv[1][1].x),
                        y: round_mv_q2(b.mv[0][1].y + b.mv[1][1].y),
                    };
                    if ssx == 1 {
                        cregions[0] = (bx >> 1, by >> ssy, 4, 8 >> ssy, avg, avg1);
                    } else {
                        cregions[0] = (bx, by >> ssy, 4, 8 >> ssy, b.mv[0][0], b.mv[0][1]);
                        cregions[1] = (bx + 4, by >> ssy, 4, 8 >> ssy, b.mv[1][0], b.mv[1][1]);
                        ccount = 2;
                    }
                }
                _ => {
                    regions[0] = (bx, by, 4, 4, 0);
                    regions[1] = (bx + 4, by, 4, 4, 1);
                    regions[2] = (bx, by + 4, 4, 4, 2);
                    regions[3] = (bx + 4, by + 4, 4, 4, 3);
                    count = 4;
                    let avg = Mv {
                        x: round_mv_q4(b.mv[0][0].x + b.mv[1][0].x + b.mv[2][0].x + b.mv[3][0].x),
                        y: round_mv_q4(b.mv[0][0].y + b.mv[1][0].y + b.mv[2][0].y + b.mv[3][0].y),
                    };
                    let avg1 = Mv {
                        x: round_mv_q4(b.mv[0][1].x + b.mv[1][1].x + b.mv[2][1].x + b.mv[3][1].x),
                        y: round_mv_q4(b.mv[0][1].y + b.mv[1][1].y + b.mv[2][1].y + b.mv[3][1].y),
                    };
                    if ssx == 1 && ssy == 1 {
                        // 4:2:0: one averaging call over the whole chroma mi.
                        cregions[0] = (bx >> 1, by >> 1, 4, 4, avg, avg1);
                    } else if ssx == 1 {
                        // 4:2:2: two vertical halves; libvpx's second half
                        // averages mv[1] and mv[2].
                        let a = Mv {
                            x: round_mv_q2(b.mv[0][0].x + b.mv[1][0].x),
                            y: round_mv_q2(b.mv[0][0].y + b.mv[1][0].y),
                        };
                        let a1 = Mv {
                            x: round_mv_q2(b.mv[0][1].x + b.mv[1][1].x),
                            y: round_mv_q2(b.mv[0][1].y + b.mv[1][1].y),
                        };
                        let c = Mv {
                            x: round_mv_q2(b.mv[1][0].x + b.mv[2][0].x),
                            y: round_mv_q2(b.mv[1][0].y + b.mv[2][0].y),
                        };
                        let c1 = Mv {
                            x: round_mv_q2(b.mv[1][1].x + b.mv[2][1].x),
                            y: round_mv_q2(b.mv[1][1].y + b.mv[2][1].y),
                        };
                        cregions[0] = (bx >> 1, by, 4, 4, a, a1);
                        cregions[1] = (bx >> 1, by + 4, 4, 4, c, c1);
                        ccount = 2;
                    } else if ssy == 1 {
                        // 4:4:0: two horizontal halves.
                        let a = Mv {
                            x: round_mv_q2(b.mv[0][0].x + b.mv[2][0].x),
                            y: round_mv_q2(b.mv[0][0].y + b.mv[2][0].y),
                        };
                        let a1 = Mv {
                            x: round_mv_q2(b.mv[0][1].x + b.mv[2][1].x),
                            y: round_mv_q2(b.mv[0][1].y + b.mv[2][1].y),
                        };
                        let c = Mv {
                            x: round_mv_q2(b.mv[1][0].x + b.mv[3][0].x),
                            y: round_mv_q2(b.mv[1][0].y + b.mv[3][0].y),
                        };
                        let c1 = Mv {
                            x: round_mv_q2(b.mv[1][1].x + b.mv[3][1].x),
                            y: round_mv_q2(b.mv[1][1].y + b.mv[3][1].y),
                        };
                        cregions[0] = (bx, by >> 1, 4, 4, a, a1);
                        cregions[1] = (bx + 4, by >> 1, 4, 4, c, c1);
                        ccount = 2;
                    } else {
                        cregions[0] = (bx, by, 4, 4, b.mv[0][0], b.mv[0][1]);
                        cregions[1] = (bx + 4, by, 4, 4, b.mv[1][0], b.mv[1][1]);
                        cregions[2] = (bx, by + 4, 4, 4, b.mv[2][0], b.mv[2][1]);
                        cregions[3] = (bx + 4, by + 4, 4, 4, b.mv[3][0], b.mv[3][1]);
                        ccount = 4;
                    }
                }
            }
        }
        let mut buf = std::mem::take(&mut self.state.pred);
        let mut buf2 = std::mem::take(&mut self.state.pred2);
        let result = (|| -> Result<()> {
            for (x, y, w, h, bi) in regions[..count].iter().copied() {
                self.mc_ref(0, 0, x, y, w, h, b.mv[bi][0], b.filter, &mut buf[..w * h])?;
                if b.comp {
                    self.mc_ref(1, 0, x, y, w, h, b.mv[bi][1], b.filter, &mut buf2[..w * h])?;
                    inter::average(&mut buf[..w * h], &buf2[..w * h], w * h);
                }
                inter::put(self.frame, 0, x, y, w, h, &buf[..w * h]);
            }
            for (x, y, w, h, mv0, mv1) in cregions[..ccount].iter().copied() {
                for plane in 1..3 {
                    self.mc_ref(0, plane, x, y, w, h, mv0, b.filter, &mut buf[..w * h])?;
                    if b.comp {
                        self.mc_ref(1, plane, x, y, w, h, mv1, b.filter, &mut buf2[..w * h])?;
                        inter::average(&mut buf[..w * h], &buf2[..w * h], w * h);
                    }
                    inter::put(self.frame, plane, x, y, w, h, &buf[..w * h]);
                }
            }
            Ok(())
        })();
        self.state.pred = buf;
        self.state.pred2 = buf2;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn mc_ref(
        &mut self,
        j: usize,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        mv: Mv,
        filter: u8,
        out: &mut [u16],
    ) -> Result<()> {
        let slot = self.cfg.ref_slot[(self.state.cur_refs[j] - 1) as usize];
        if slot < 0 {
            return Err(Error::Invalid("VP9 missing reference".into()));
        }
        let rf = self.refs[slot as usize]
            .as_ref()
            .ok_or_else(|| Error::Invalid("VP9 missing reference frame".into()))?;
        let scaled = rf.width != self.frame.width || rf.height != self.frame.height;
        let scale = [
            ((rf.width << 14) / self.frame.width) as i32,
            ((rf.height << 14) / self.frame.height) as i32,
        ];
        inter::predict(
            rf,
            plane,
            x,
            y,
            w,
            h,
            mv,
            filter,
            scaled,
            scale,
            [16, 16],
            out,
            &mut self.state.scratch,
            [self.frame.mi_cols, self.frame.mi_rows],
        )
    }
}
