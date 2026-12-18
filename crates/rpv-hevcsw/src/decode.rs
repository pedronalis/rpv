//! HEVC 8-bit 4:2:0 reconstruction: intra, inter, tiles and WPP.
#![allow(clippy::too_many_arguments)]
#![allow(clippy::needless_range_loop)]

use crate::cabac::{self, Cabac, Contexts};
use crate::intra::{self, Refs};
use crate::transform;
use rpv_core::{Error, Result};
use rpv_hevc::Picture;
use rpv_hevc::slice::{Slice, Weight};
use rpv_hevc::syntax::{Pps, Sps};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

fn offset_extra() -> usize {
    static V: OnceLock<usize> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("RPV_OFFSET_EXTRA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    })
}

fn saodbg_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("RPV_SAODBG").ok().as_deref() == Some("1"))
}

/// Conformance-window crop in luma samples, applied to reference coordinates.
#[derive(Clone, Copy, Default)]
pub struct Crop {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

/// A decoded picture retained in the DPB.
#[derive(Clone)]
pub struct Stored {
    pub frame: Arc<Frame>,
    pub long: bool,
    pub crop: Crop,
}

#[derive(Clone)]
pub struct RefPic {
    pub frame: Arc<Frame>,
    pub poc: i32,
    pub long: bool,
}

pub struct PictureRefs {
    pub slots: [Option<RefPic>; 16],
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub lt: Vec<u8>,
}

pub fn build_references<F>(picture: &Picture, find: F) -> PictureRefs
where
    F: Fn(u8) -> Option<Stored>,
{
    let mut slots: [Option<RefPic>; 16] = std::array::from_fn(|_| None);
    for &(slot, info) in &picture.references {
        let Some(stored) = find(slot) else {
            continue;
        };
        slots[usize::from(slot)] = Some(RefPic {
            frame: stored.frame.clone(),
            poc: info.PicOrderCntVal,
            long: info.flags.used_for_long_term_reference() != 0,
        });
    }
    let collect = |raw: &[u8; 8]| {
        raw.iter()
            .copied()
            .take_while(|&v| v != 255)
            .collect::<Vec<_>>()
    };
    let before = collect(&picture.header.RefPicSetStCurrBefore);
    let after = collect(&picture.header.RefPicSetStCurrAfter);
    let lt = collect(&picture.header.RefPicSetLtCurr);
    PictureRefs {
        slots,
        before,
        after,
        lt,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RefEntry {
    pub slot: u8,
    pub poc: i32,
    pub long: bool,
    pub valid: bool,
}

/// Motion information of one minimum prediction unit (4x4 luma samples).
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct MvField {
    pub pred: u8, // bit 0 = L0, bit 1 = L1
    pub ref_idx: [i8; 2],
    pub mv: [(i16, i16); 2],
}

impl MvField {
    fn intra() -> Self {
        Self {
            pred: 0,
            ref_idx: [-1, -1],
            mv: [(0, 0); 2],
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SaoComp {
    pub mode: u8,     // 0 off, 1 new
    pub type_idx: u8, // 0 off, 1 band offset, 2..5 edge offset class
    pub offsets: [i32; 4],
    pub band_pos: u8,
    pub eo_class: u8,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SaoCtb {
    luma: SaoComp,
    cb: SaoComp,
    cr: SaoComp,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Cell {
    pub(crate) depth: u8,
    decoded: bool,
    parsed: bool,
    pub(crate) intra: bool,
    dir: u8,
    pub(crate) pu: u32,
    pub(crate) tu: u32,
    pub(crate) pcm: bool,
    pub(crate) lossless: bool,
    pub(crate) cbf_l: bool,
    pub(crate) cbf_c: bool,
    pub(crate) skip: bool,
    pub(crate) mv: MvField,
    /// POC of the reference picture selected by L0/L1 (`i32::MIN` when the
    /// list is not used). The deblocking filter compares POCs, like the HM,
    /// instead of reference indices.
    pub(crate) ref_poc: [i32; 2],
    /// Whether the slice that owns this unit is a B slice. The boundary
    /// strength decision picks the B branch by slice type, not by the
    /// prediction direction of the individual unit (HM xGetBoundaryStrength).
    pub(crate) b_slice: bool,
    /// Slice QP after any `cu_qp_delta` of the quantization group, used by
    /// the deblocking filter at the edge between neighbouring CUs.
    pub(crate) qp: i32,
}

#[derive(Clone, Default)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub(crate) y_off: usize,
    pub data: Vec<u16>,
}

impl Plane {
    fn prepare(&mut self, w: usize, h: usize) {
        self.prepare_band(w, h, 0, h);
    }

    fn prepare_band(&mut self, w: usize, full_h: usize, y_off: usize, band_h: usize) {
        let len = w * band_h;
        self.w = w;
        self.h = full_h;
        self.y_off = y_off;
        self.data.clear();
        self.data.resize(len, 0);
    }

    #[inline(always)]
    pub(crate) fn row(&self, y: usize) -> &[u16] {
        let ry = y - self.y_off;
        &self.data[ry * self.w..][..self.w]
    }

    #[inline(always)]
    pub(crate) fn row_mut(&mut self, y: usize) -> &mut [u16] {
        let ry = y - self.y_off;
        &mut self.data[ry * self.w..][..self.w]
    }
}

#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u8,
    /// HEVC chroma_format_idc: 1 = 4:2:0, 2 = 4:2:2, 3 = 4:4:4.
    pub chroma: u8,
    pub y: Plane,
    pub u: Plane,
    pub v: Plane,
    /// Motion field at 4x4 luma granularity, used by temporal prediction.
    pub(crate) mv: Vec<MvField>,
    pub(crate) mv_w: usize,
    pub(crate) mv_y_off: usize,
    /// Reference picture POC selected by each motion field entry. Spec
    /// 8.5.3.2.9 builds RefPicListCol from the lists of the slice that contains
    /// the collocated block, so the POC must travel with the motion field
    /// instead of being read from the last decoded slice of the picture.
    /// `i32::MIN` marks a list that the entry does not use.
    pub(crate) mv_ref_poc: Vec<[i32; 2]>,
    /// Long-term flag of the reference selected by each motion field entry,
    /// taken from the collocated slice's list (`LongTermRefPic` per slice).
    pub(crate) mv_ref_long: Vec<[bool; 2]>,
    /// Reference picture POCs of the lists used when this picture was decoded.
    /// Only same-slice neighbours read these (AMVP and merge availability
    /// already rejects every other slice), so the last decoded slice is
    /// enough here; temporal prediction uses the per-entry arrays above.
    pub(crate) ref_lists: [Vec<(i32, bool)>; 2],
    /// Per-16x16-block luma quantizer map captured at decode finish.
    pub(crate) block_qp: Option<std::sync::Arc<rpv_core::BlockQpMap>>,
}

impl Frame {
    pub(crate) fn new(w: usize, h: usize, chroma: u8, bit_depth: u8) -> Self {
        let (sx, sy) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let cw = w.div_ceil(sx);
        let ch = h.div_ceil(sy);
        Self {
            width: w,
            height: h,
            bit_depth,
            chroma,
            y: Plane {
                w,
                h,
                y_off: 0,
                data: vec![0; w * h],
            },
            u: Plane {
                w: cw,
                h: ch,
                y_off: 0,
                data: vec![0; cw * ch],
            },
            v: Plane {
                w: cw,
                h: ch,
                y_off: 0,
                data: vec![0; cw * ch],
            },
            mv: vec![MvField::intra(); w.div_ceil(4) * h.div_ceil(4)],
            mv_w: w.div_ceil(4),
            mv_y_off: 0,
            mv_ref_poc: vec![[i32::MIN; 2]; w.div_ceil(4) * h.div_ceil(4)],
            mv_ref_long: vec![[false; 2]; w.div_ceil(4) * h.div_ceil(4)],
            ref_lists: [Vec::new(), Vec::new()],
            block_qp: None,
        }
    }

    pub(crate) fn prepare(&mut self, w: usize, h: usize, chroma: u8, bit_depth: u8) {
        let (sx, sy) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let cw = w.div_ceil(sx);
        let ch = h.div_ceil(sy);
        self.width = w;
        self.height = h;
        self.bit_depth = bit_depth;
        self.chroma = chroma;
        self.y.prepare(w, h);
        self.u.prepare(cw, ch);
        self.v.prepare(cw, ch);
        let mv_w = w.div_ceil(4);
        let mv_len = mv_w * h.div_ceil(4);
        self.mv_w = mv_w;
        self.mv_y_off = 0;
        self.mv.clear();
        self.mv.resize(mv_len, MvField::intra());
        self.mv_ref_poc.clear();
        self.mv_ref_poc.resize(mv_len, [i32::MIN; 2]);
        self.mv_ref_long.clear();
        self.mv_ref_long.resize(mv_len, [false; 2]);
        self.ref_lists[0].clear();
        self.ref_lists[1].clear();
        self.block_qp = None;
    }

    pub(crate) fn prepare_band(
        &mut self,
        w: usize,
        h: usize,
        chroma: u8,
        bit_depth: u8,
        y_off: usize,
        y_band_h: usize,
        cy_off: usize,
        cy_band_h: usize,
        mv_y_off: usize,
        mv_band_h: usize,
    ) {
        let (sx, sy) = match chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        };
        let cw = w.div_ceil(sx);
        let ch = h.div_ceil(sy);
        self.width = w;
        self.height = h;
        self.bit_depth = bit_depth;
        self.chroma = chroma;
        self.y.prepare_band(w, h, y_off, y_band_h);
        self.u.prepare_band(cw, ch, cy_off, cy_band_h);
        self.v.prepare_band(cw, ch, cy_off, cy_band_h);
        let mv_w = w.div_ceil(4);
        let mv_len = mv_w * mv_band_h;
        self.mv_w = mv_w;
        self.mv_y_off = mv_y_off;
        self.mv.clear();
        self.mv.resize(mv_len, MvField::intra());
        self.mv_ref_poc.clear();
        self.mv_ref_poc.resize(mv_len, [i32::MIN; 2]);
        self.mv_ref_long.clear();
        self.mv_ref_long.resize(mv_len, [false; 2]);
        self.block_qp = None;
    }

    #[cfg(test)]
    pub(crate) fn poison_for_test(&mut self) {
        self.y.data.fill(0xDEAD);
        self.u.data.fill(0xDEAD);
        self.v.data.fill(0xDEAD);
        let bogus_mv = MvField {
            pred: 3,
            ref_idx: [12, 13],
            mv: [(0x5EADu16 as i16, -0x2153i16); 2],
        };
        self.mv.fill(bogus_mv);
        self.mv_ref_poc.fill([0xDEAD; 2]);
        self.mv_ref_long.fill([true; 2]);
    }

    pub(crate) fn max_sample(&self) -> i32 {
        (1i32 << self.bit_depth) - 1
    }

    pub(crate) fn qp_offset(&self) -> i32 {
        6 * (i32::from(self.bit_depth) - 8)
    }

    pub(crate) fn chroma_subsampling(&self) -> (usize, usize) {
        match self.chroma {
            1 => (2, 2),
            2 => (2, 1),
            _ => (1, 1),
        }
    }

    pub(crate) fn plane(&self, comp: usize) -> &Plane {
        match comp {
            0 => &self.y,
            1 => &self.u,
            _ => &self.v,
        }
    }
}

fn chroma_qp(qp: i32, offset: i32, bit_depth: u8, chroma: u8) -> i32 {
    // The non-linear QP mapping table applies to 4:2:0 only. 4:2:2 and 4:4:4
    // use the identity mapping (HM g_aucChromaScale[CHROMA_422/444]).
    const SCALE: [i32; 58] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 29, 30, 31, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37, 37, 38, 39, 40, 41,
        42, 43, 44, 45, 46, 47, 48, 49, 50, 51,
    ];
    let qp_bd = 6 * (i32::from(bit_depth) - 8);
    let v = (qp + offset).clamp(-qp_bd, 57);
    if v < 0 {
        v + qp_bd
    } else if chroma == 1 {
        SCALE[v as usize] + qp_bd
    } else {
        v + qp_bd
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanType {
    Diag,
    Hor,
    Ver,
}

fn scan_type(mode: u8, n: usize, is_chroma: bool, max_w: usize, max_h: usize) -> ScanType {
    // Directional scans are allowed up to 8x8 luma and 8x8 divided by the
    // chroma subsampling (MDCS_MAXIMUM_WIDTH/HEIGHT in HM).
    if !is_chroma {
        if n > 8 {
            return ScanType::Diag;
        }
    } else if n > max_w || n > max_h {
        return ScanType::Diag;
    }
    let m = i32::from(mode);
    if (m - 26).abs() <= 4 {
        ScanType::Hor
    } else if (m - 10).abs() <= 4 {
        ScanType::Ver
    } else {
        ScanType::Diag
    }
}

fn cached_scan_grouped(n: usize, ty: ScanType) -> &'static [u32] {
    static TABLES: OnceLock<[[Vec<u32>; 3]; 4]> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        [4usize, 8, 16, 32].map(|sz| {
            [ScanType::Diag, ScanType::Hor, ScanType::Ver].map(|t| scan_grouped(sz, sz, t))
        })
    });
    let idx_n = (n.trailing_zeros() - 2) as usize;
    let idx_t = match ty {
        ScanType::Diag => 0,
        ScanType::Hor => 1,
        ScanType::Ver => 2,
    };
    &all[idx_n][idx_t]
}

fn cached_scan_cg(cg_n: usize, ty: ScanType) -> &'static [u32] {
    static TABLES: OnceLock<[[Vec<u32>; 3]; 4]> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        [1usize, 2, 4, 8]
            .map(|sz| [ScanType::Diag, ScanType::Hor, ScanType::Ver].map(|t| scan_order(sz, sz, t)))
    });
    let idx_n = cg_n.trailing_zeros() as usize;
    let idx_t = match ty {
        ScanType::Diag => 0,
        ScanType::Hor => 1,
        ScanType::Ver => 2,
    };
    &all[idx_n][idx_t]
}

fn scan_order(w: usize, h: usize, ty: ScanType) -> Vec<u32> {
    let mut out = Vec::with_capacity(w * h);
    let (mut x, mut y) = (0usize, 0usize);
    for _ in 0..w * h {
        out.push((y * w + x) as u32);
        match ty {
            ScanType::Diag => {
                if x == w - 1 || y == 0 {
                    y += x + 1;
                    x = 0;
                    if y >= h {
                        x += y - (h - 1);
                        y = h - 1;
                    }
                } else {
                    x += 1;
                    y -= 1;
                }
            }
            ScanType::Hor => {
                if x == w - 1 {
                    y += 1;
                    x = 0;
                } else {
                    x += 1;
                }
            }
            ScanType::Ver => {
                if y == h - 1 {
                    x += 1;
                    y = 0;
                } else {
                    y += 1;
                }
            }
        }
    }
    out
}

fn scan_grouped(w: usize, h: usize, ty: ScanType) -> Vec<u32> {
    let gw = w / 4;
    let groups = scan_order(gw, h / 4, ty);
    let inner = scan_order(4, 4, ty);
    let mut out = Vec::with_capacity(w * h);
    for g in groups {
        let gx = (g as usize % gw) * 4;
        let gy = (g as usize / gw) * 4;
        for &p in &inner {
            out.push(((gy + p as usize / 4) * w + gx + p as usize % 4) as u32);
        }
    }
    out
}

fn group_idx(v: usize) -> usize {
    const G: [usize; 32] = [
        0, 1, 2, 3, 4, 4, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9, 9, 9, 9,
        9, 9,
    ];
    G[v]
}

fn min_in_group(v: usize) -> usize {
    const M: [usize; 10] = [0, 1, 2, 3, 4, 6, 8, 12, 16, 24];
    M[v]
}

fn sig_cg_ctx(flags: &[bool; 64], x: usize, y: usize, w: usize, h: usize) -> usize {
    let right = x + 1 < w && flags[y * w + x + 1];
    let below = y + 1 < h && flags[(y + 1) * w + x];
    usize::from(right || below)
}

fn pattern_sig_ctx(flags: &[bool; 64], x: usize, y: usize, w: usize, h: usize) -> usize {
    if w <= 1 && h <= 1 {
        return 0;
    }
    let right = x + 1 < w && flags[y * w + x + 1];
    let below = y + 1 < h && flags[(y + 1) * w + x];
    usize::from(right) + (usize::from(below) << 1)
}

fn sig_ctx(
    pattern: usize,
    scan: &[u32],
    scan_pos: usize,
    log2: u32,
    is_chroma: bool,
    ty: ScanType,
) -> usize {
    const CTX4: [usize; 16] = [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8, 8];
    let raster = scan[scan_pos] as usize;
    let pos_y = raster >> log2;
    let pos_x = raster - (pos_y << log2);
    if pos_x + pos_y == 0 {
        return 0;
    }
    if log2 == 2 {
        return CTX4[(4 * pos_y) + pos_x];
    }
    let cnt = match pattern {
        0 => {
            let total = (pos_x & 3) + (pos_y & 3);
            if total >= 3 {
                0
            } else if total >= 1 {
                1
            } else {
                2
            }
        }
        1 => {
            let v = pos_y & 3;
            if v >= 2 {
                0
            } else if v >= 1 {
                1
            } else {
                2
            }
        }
        2 => {
            let v = pos_x & 3;
            if v >= 2 {
                0
            } else if v >= 1 {
                1
            } else {
                2
            }
        }
        _ => 2,
    };
    let not_first = ((pos_x >> 2) + (pos_y >> 2)) > 0;
    let offset = cnt + if not_first && !is_chroma { 3 } else { 0 };
    let set = if is_chroma {
        match log2 {
            2 => 0,
            3 => 9,
            _ => 12,
        }
    } else {
        match log2 {
            2 => 0,
            3 => {
                if ty == ScanType::Diag {
                    9
                } else {
                    15
                }
            }
            _ => 21,
        }
    };
    set + offset
}

pub struct PictureDecoder {
    pub frame: Frame,
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    cells: Vec<Cell>,
    cell_w: usize,
    cell_y_off: usize,
    ctu: usize,
    max_depth: u32,
    ctu_w: usize,
    ctu_h: usize,
    pic_w: usize,
    pic_h: usize,
    slice_qp: i32,
    ref_qp: i32,
    dqp_pending: bool,
    cb_qp_offset: i32,
    cr_qp_offset: i32,
    /// `cu_chroma_qp_offset_enabled_flag` of the current slice.
    slice_cu_chroma_qp: bool,
    /// HM isChromaQpAdjCoded: the CU can still code the chroma QP adjustment.
    cu_chroma_qp_adj_coded: bool,
    cu_cb_adj: i32,
    cu_cr_adj: i32,
    sao: Vec<SaoCtb>,
    tiles: Vec<(usize, usize, usize, usize)>,
    tile_of: Vec<u8>,
    /// Context state at the end of the previous slice segment, restored by a
    /// dependent slice segment that starts inside a tile (spec 9.3.1).
    last_slice_end: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    /// Context state after the second CTB of a WPP row, loaded at the start of
    /// the following row even when that row begins a different slice segment
    /// (HM m_entropyCodingSyncContextState).
    wpp_sync: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    slice_start: usize,
    /// First CTU address of the independent slice that owns this segment; a
    /// dependent segment keeps the value of its independent slice.
    slice_cur_start: usize,
    /// The last two CTBs in decoding order, used to pick the reference QP of a
    /// new quantization group (HM TComDataCU::getRefQP).
    prev_ctb: Option<usize>,
    last_ctb: Option<usize>,
    /// QP from the slice header, used when a QG has no same-slice predecessor.
    nominal_qp: i32,
    /// QP of the last coded CU in decoding order (HM getLastCodedQP).
    last_cu_qp: i32,
    /// A quantization group just started and still needs its reference QP
    /// derived from the neighbours. It is cleared at the first leaf CU of the
    /// group, so the children of a split group do not re-derive (and clobber)
    /// the reference of the group they belong to.
    qg_fresh: bool,
    /// Reference QP of the current quantization group, used by cu_qp_delta.
    qg_ref_qp: i32,
    /// Luma residual of the current transform unit, reused by cross-component
    /// prediction (4:4:4 only, spec 8.6.6).
    luma_res: Vec<i32>,
    /// Rectangle of the coding unit being decoded, so a cu_qp_delta can set
    /// the QP of its whole CU (HM setQPSubParts(uiAbsPartIdxCU)).
    cur_cu_x: usize,
    cur_cu_y: usize,
    cur_cu_size: usize,
    next_pu: u32,
    next_tu: u32,
    tq_flag: bool,
    ctb_disabled: Vec<bool>,
    ctb_beta: Vec<i8>,
    ctb_tc: Vec<i8>,
    ctb_lf_slices: Vec<bool>,
    ctb_sao_l: Vec<bool>,
    ctb_sao_c: Vec<bool>,
    /// Independent-slice start stored per decoded CTB, so a dependent segment
    /// still counts as the same slice for context derivation.
    ctb_slice_start: Vec<u32>,
    current_poc: i32,
    refs: [Option<RefPic>; 16],
    before: Vec<u8>,
    after: Vec<u8>,
    lt: Vec<u8>,
    slice_type: u8,
    list0: Vec<RefEntry>,
    list1: Vec<RefEntry>,
    temporal_mvp: bool,
    collocated: Option<RefEntry>,
    max_merge: u32,
    weighted: bool,
    weight_l0: Weight,
    weight_l1: Weight,
    cu_skip: bool,
    last_merge: bool,
    part_mode_last: u8,
    mvd_l1_zero: bool,
    collocated_from_l0: bool,
    num_ref_l0: usize,
    num_ref_l1: usize,
    mc: McScratch,
    tu: Box<TuScratch>,
    has_unfiltered: bool,
    unfiltered_y: Vec<u16>,
    unfiltered_u: Vec<u16>,
    unfiltered_v: Vec<u16>,
    sao_src_y: Plane,
    sao_src_u: Plane,
    sao_src_v: Plane,
    sao_comps: Vec<(SaoComp, SaoComp, SaoComp)>,
    qps_scratch: Vec<i32>,
}

struct TuScratch {
    coeff: [i32; 1024],
    coeff_u: [i32; 1024],
    coeff_v: [i32; 1024],
    dq: [i32; 1024],
    res: [i32; 1024],
    res_u: [i32; 1024],
    res_v: [i32; 1024],
    pred: [i32; 1024],
    pred_u: [i32; 1024],
    pred_v: [i32; 1024],
}

impl Default for TuScratch {
    fn default() -> Self {
        Self {
            coeff: [0; 1024],
            coeff_u: [0; 1024],
            coeff_v: [0; 1024],
            dq: [0; 1024],
            res: [0; 1024],
            res_u: [0; 1024],
            res_v: [0; 1024],
            pred: [0; 1024],
            pred_u: [0; 1024],
            pred_v: [0; 1024],
        }
    }
}

#[derive(Default)]
pub(crate) struct Workspace {
    cells: Vec<Cell>,
    sao: Vec<SaoCtb>,
    tiles: Vec<(usize, usize, usize, usize)>,
    tile_of: Vec<u8>,
    ctb_disabled: Vec<bool>,
    ctb_beta: Vec<i8>,
    ctb_tc: Vec<i8>,
    ctb_lf_slices: Vec<bool>,
    ctb_sao_l: Vec<bool>,
    ctb_sao_c: Vec<bool>,
    ctb_slice_start: Vec<u32>,
    luma_res: Vec<i32>,
    mc: McScratch,
    tu: Box<TuScratch>,
    unfiltered_y: Vec<u16>,
    unfiltered_u: Vec<u16>,
    unfiltered_v: Vec<u16>,
    sao_src_y: Plane,
    sao_src_u: Plane,
    sao_src_v: Plane,
    sao_comps: Vec<(SaoComp, SaoComp, SaoComp)>,
    qps_scratch: Vec<i32>,
}

#[derive(Default)]
pub(crate) struct BandOutput {
    order: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    cx0: usize,
    cx1: usize,
    cy0: usize,
    cy1: usize,
    gx0: usize,
    gx1: usize,
    gy0: usize,
    gy1: usize,
    tx0: usize,
    tx1: usize,
    ty0: usize,
    ty1: usize,
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
    mv: Vec<MvField>,
    mv_ref_poc: Vec<[i32; 2]>,
    mv_ref_long: Vec<[bool; 2]>,
    cells: Vec<Cell>,
    sao: Vec<SaoCtb>,
    ctb_disabled: Vec<bool>,
    ctb_beta: Vec<i8>,
    ctb_tc: Vec<i8>,
    ctb_lf_slices: Vec<bool>,
    ctb_sao_l: Vec<bool>,
    ctb_sao_c: Vec<bool>,
    ctb_slice_start: Vec<u32>,
    has_unfiltered: bool,
    early_end: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    end_state: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    wpp_sync: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    prev_ctb: Option<usize>,
    last_ctb: Option<usize>,
    slice_qp: i32,
    ref_qp: i32,
    last_cu_qp: i32,
    dqp_pending: bool,
    qg_fresh: bool,
    qg_ref_qp: i32,
}

#[derive(Default)]
pub(crate) struct FramePool {
    pub(crate) frames: Vec<Frame>,
    workspaces: Vec<Workspace>,
    band_workers: Vec<(Frame, Workspace)>,
    band_outputs: Vec<BandOutput>,
}

impl FramePool {
    pub(crate) fn take(&mut self) -> (Frame, Workspace) {
        (
            self.frames.pop().unwrap_or_else(|| Frame::new(0, 0, 1, 8)),
            self.workspaces.pop().unwrap_or_default(),
        )
    }

    pub(crate) fn put_workspace(&mut self, work: Workspace) {
        if self.workspaces.len() < 8 {
            self.workspaces.push(work);
        }
    }

    pub(crate) fn put_frame(&mut self, frame: Frame) {
        if self.frames.len() < 16 {
            self.frames.push(frame);
        }
    }

    fn take_band_worker(&mut self) -> (Frame, Workspace) {
        self.band_workers
            .pop()
            .unwrap_or_else(|| (Frame::new(0, 0, 1, 8), Workspace::default()))
    }

    fn put_band_worker(&mut self, frame: Frame, work: Workspace) {
        if self.band_workers.len() < 16 {
            self.band_workers.push((frame, work));
        }
    }

    fn take_band_output(&mut self) -> BandOutput {
        self.band_outputs.pop().unwrap_or_default()
    }

    fn put_band_output(&mut self, out: BandOutput) {
        if self.band_outputs.len() < 64 {
            self.band_outputs.push(out);
        }
    }
}

/// Buffers reused by every prediction unit of a picture, so motion
/// compensation does not allocate per block.
#[derive(Default)]
struct McScratch {
    q0: Vec<i32>,
    q1: Vec<i32>,
    tmp: Vec<i16>,
    row: Vec<i32>,
    pad: Vec<u16>,
}

struct BandSliceMeta {
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    tiles: Vec<(usize, usize, usize, usize)>,
    tile_of: Vec<u8>,
    refs: [Option<RefPic>; 16],
    before: Vec<u8>,
    after: Vec<u8>,
    lt: Vec<u8>,
    list0: Vec<RefEntry>,
    list1: Vec<RefEntry>,
    collocated: Option<RefEntry>,
    current_poc: i32,
    ctu: usize,
    max_depth: u32,
    ctu_w: usize,
    ctu_h: usize,
    pic_w: usize,
    pic_h: usize,
    cell_w: usize,
    qp: i32,
    cb_qp_offset: i32,
    cr_qp_offset: i32,
    slice_cu_chroma_qp: bool,
    slice_type: u8,
    slice_start: usize,
    slice_cur_start: usize,
    mvd_l1_zero: bool,
    collocated_from_l0: bool,
    temporal_mvp: bool,
    max_merge: u32,
    weighted: bool,
    weight_l0: Weight,
    weight_l1: Weight,
    num_ref_l0: usize,
    num_ref_l1: usize,
    cabac_init: bool,
    sao_luma: bool,
    sao_chroma: bool,
    deblocking_disabled: bool,
    beta_offset_div2: i8,
    tc_offset_div2: i8,
    loop_filter_across_slices: bool,
}

struct WppRowState {
    done_ctbs: usize,
    early_stop: bool,
    wpp_sync: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    y_bot: Vec<u16>,
    u_bot: Vec<u16>,
    v_bot: Vec<u16>,
    cells_bot: Vec<Cell>,
    sao_row: Vec<SaoCtb>,
    slice_start_row: Vec<u32>,
}

struct WppAbortGuard {
    aborted: Arc<AtomicBool>,
    rows: Arc<Vec<(Mutex<WppRowState>, Condvar)>>,
    active: bool,
}

impl Drop for WppAbortGuard {
    fn drop(&mut self) {
        if self.active {
            self.aborted.store(true, Ordering::Release);
            for (lock, cvar) in self.rows.iter() {
                if let Ok(mut st) = lock.lock() {
                    st.early_stop = true;
                }
                cvar.notify_all();
            }
        }
    }
}

impl PictureDecoder {
    #[cfg(test)]
    pub fn new(sps: Arc<Sps>, pps: Arc<Pps>) -> Result<Self> {
        Self::with_workspace(sps, pps, Frame::new(0, 0, 1, 8), Workspace::default())
    }

    pub(crate) fn with_workspace(
        sps: Arc<Sps>,
        pps: Arc<Pps>,
        mut frame: Frame,
        mut work: Workspace,
    ) -> Result<Self> {
        let pic_w = sps.data.pic_width_in_luma_samples as usize;
        let pic_h = sps.data.pic_height_in_luma_samples as usize;
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "SPS maxhier_inter={} maxhier_intra={} mintr={} maxtr={} ctb={} mincb={} amp={} tmvp={} wpp={} tiles={}",
                sps.data.max_transform_hierarchy_depth_inter,
                sps.data.max_transform_hierarchy_depth_intra,
                sps.data.log2_min_luma_transform_block_size_minus2 + 2,
                sps.data.log2_min_luma_transform_block_size_minus2
                    + 2
                    + sps.data.log2_diff_max_min_luma_transform_block_size,
                sps.data.log2_min_luma_coding_block_size_minus3
                    + 3
                    + sps.data.log2_diff_max_min_luma_coding_block_size,
                sps.data.log2_min_luma_coding_block_size_minus3 + 3,
                sps.data.flags.amp_enabled_flag(),
                sps.data.flags.sps_temporal_mvp_enabled_flag(),
                pps.data.flags.entropy_coding_sync_enabled_flag(),
                pps.data.flags.tiles_enabled_flag(),
            );
        }
        if !matches!(sps.depth, 8 | 10 | 12)
            || sps.data.bit_depth_chroma_minus8 != sps.data.bit_depth_luma_minus8
        {
            return Err(Error::Unsupported(
                "HEVC sample depth has no output pixel format".into(),
            ));
        }
        if sps.separate || !(1..=3).contains(&sps.chroma) {
            return Err(Error::Unsupported(
                "HEVC separate colour planes or unknown chroma format".into(),
            ));
        }
        if pic_w == 0 || pic_h == 0 {
            return Err(Error::Invalid("HEVC picture has no samples".into()));
        }
        // A valid stream above this area (8K needs level 6.x) is a capacity
        // limit, not corruption: callers may hand it to another decoder.
        if pic_w.checked_mul(pic_h).is_none_or(|v| v > 16_777_216) {
            return Err(Error::Unsupported(
                "HEVC picture area exceeds software decoder capacity".into(),
            ));
        }
        let ctu = 1usize
            << (sps.data.log2_min_luma_coding_block_size_minus3 as u32
                + 3
                + sps.data.log2_diff_max_min_luma_coding_block_size as u32);
        let cell_w = pic_w.div_ceil(4);
        let ctu_w = pic_w.div_ceil(ctu);
        let ctu_h = pic_h.div_ceil(ctu);
        let mut tiles = std::mem::take(&mut work.tiles);
        tiles.clear();
        if pps.data.flags.tiles_enabled_flag() != 0 {
            let cols = pps.data.num_tile_columns_minus1 as usize + 1;
            let rows = pps.data.num_tile_rows_minus1 as usize + 1;
            let mut widths = Vec::new();
            let mut heights = Vec::new();
            if pps.data.flags.uniform_spacing_flag() != 0 {
                let mut last = 0;
                for i in 0..cols {
                    let next = (ctu_w * (i + 1)) / cols;
                    widths.push(next - last);
                    last = next;
                }
                let mut last = 0;
                for i in 0..rows {
                    let next = (ctu_h * (i + 1)) / rows;
                    heights.push(next - last);
                    last = next;
                }
            } else {
                let mut used = 0;
                for &w in pps.data.column_width_minus1.iter().take(cols - 1) {
                    widths.push(usize::from(w) + 1);
                    used += usize::from(w) + 1;
                }
                widths.push(ctu_w - used);
                let mut used = 0;
                for &h in pps.data.row_height_minus1.iter().take(rows - 1) {
                    heights.push(usize::from(h) + 1);
                    used += usize::from(h) + 1;
                }
                heights.push(ctu_h - used);
            }
            let mut y = 0;
            for &h in &heights {
                let mut x = 0;
                for &w in &widths {
                    tiles.push((x, y, w, h));
                    x += w;
                }
                y += h;
            }
        } else {
            tiles.push((0, 0, ctu_w, ctu_h));
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "TILES {tiles:?} ctu={ctu} grid={ctu_w}x{ctu_h} maxdqp={} lftiles={}",
                pps.data.diff_cu_qp_delta_depth,
                pps.data.flags.loop_filter_across_tiles_enabled_flag()
            );
        }
        let mut tile_of = std::mem::take(&mut work.tile_of);
        tile_of.clear();
        tile_of.resize(ctu_w * ctu_h, 0);
        for (i, &(tx, ty, tw, th)) in tiles.iter().enumerate() {
            for y in ty..ty + th {
                for x in tx..tx + tw {
                    tile_of[y * ctu_w + x] = i as u8;
                }
            }
        }
        frame.prepare(pic_w, pic_h, sps.chroma, sps.depth);
        let cell_count = cell_w * pic_h.div_ceil(4);
        work.cells.clear();
        work.cells.resize(cell_count, Cell::default());
        let ctb_count = ctu_w * ctu_h;
        work.sao.clear();
        work.sao.resize(ctb_count, SaoCtb::default());
        work.ctb_disabled.clear();
        work.ctb_disabled.resize(ctb_count, false);
        work.ctb_beta.clear();
        work.ctb_beta.resize(ctb_count, 0);
        work.ctb_tc.clear();
        work.ctb_tc.resize(ctb_count, 0);
        work.ctb_lf_slices.clear();
        work.ctb_lf_slices.resize(ctb_count, true);
        work.ctb_sao_l.clear();
        work.ctb_sao_l.resize(ctb_count, false);
        work.ctb_sao_c.clear();
        work.ctb_sao_c.resize(ctb_count, false);
        work.ctb_slice_start.clear();
        work.ctb_slice_start.resize(ctb_count, u32::MAX);
        work.luma_res.clear();
        let max_depth = sps.data.log2_diff_max_min_luma_coding_block_size as u32;
        Ok(Self {
            frame,
            sps,
            pps,
            cells: work.cells,
            cell_w,
            cell_y_off: 0,
            ctu,
            max_depth,
            ctu_w,
            ctu_h,
            pic_w,
            pic_h,
            slice_qp: 26,
            ref_qp: 26,
            dqp_pending: false,
            cb_qp_offset: 0,
            cr_qp_offset: 0,
            slice_cu_chroma_qp: false,
            cu_chroma_qp_adj_coded: false,
            cu_cb_adj: 0,
            cu_cr_adj: 0,
            sao: work.sao,
            tiles,
            tile_of,
            last_slice_end: None,
            wpp_sync: None,
            slice_start: 0,
            slice_cur_start: 0,
            prev_ctb: None,
            last_ctb: None,
            nominal_qp: 26,
            last_cu_qp: 26,
            qg_fresh: false,
            qg_ref_qp: 26,
            luma_res: work.luma_res,
            cur_cu_x: 0,
            cur_cu_y: 0,
            cur_cu_size: 0,
            next_pu: 0,
            next_tu: 0,
            tq_flag: false,
            ctb_disabled: work.ctb_disabled,
            ctb_beta: work.ctb_beta,
            ctb_tc: work.ctb_tc,
            ctb_lf_slices: work.ctb_lf_slices,
            ctb_sao_l: work.ctb_sao_l,
            ctb_sao_c: work.ctb_sao_c,
            ctb_slice_start: work.ctb_slice_start,
            current_poc: 0,
            refs: std::array::from_fn(|_| None),
            before: Vec::new(),
            after: Vec::new(),
            lt: Vec::new(),
            slice_type: 2,
            list0: Vec::new(),
            list1: Vec::new(),
            temporal_mvp: false,
            collocated: None,
            max_merge: 5,
            weighted: false,
            weight_l0: Weight::default(),
            weight_l1: Weight::default(),
            cu_skip: false,
            last_merge: false,
            part_mode_last: 0,
            mvd_l1_zero: false,
            collocated_from_l0: true,
            num_ref_l0: 1,
            num_ref_l1: 1,
            mc: work.mc,
            tu: work.tu,
            has_unfiltered: false,
            unfiltered_y: work.unfiltered_y,
            unfiltered_u: work.unfiltered_u,
            unfiltered_v: work.unfiltered_v,
            sao_src_y: work.sao_src_y,
            sao_src_u: work.sao_src_u,
            sao_src_v: work.sao_src_v,
            sao_comps: work.sao_comps,
            qps_scratch: work.qps_scratch,
        })
    }

    pub(crate) fn into_parts(self) -> (Frame, Workspace) {
        (
            self.frame,
            Workspace {
                cells: self.cells,
                sao: self.sao,
                tiles: self.tiles,
                tile_of: self.tile_of,
                ctb_disabled: self.ctb_disabled,
                ctb_beta: self.ctb_beta,
                ctb_tc: self.ctb_tc,
                ctb_lf_slices: self.ctb_lf_slices,
                ctb_sao_l: self.ctb_sao_l,
                ctb_sao_c: self.ctb_sao_c,
                ctb_slice_start: self.ctb_slice_start,
                luma_res: self.luma_res,
                mc: self.mc,
                tu: self.tu,
                unfiltered_y: self.unfiltered_y,
                unfiltered_u: self.unfiltered_u,
                unfiltered_v: self.unfiltered_v,
                sao_src_y: self.sao_src_y,
                sao_src_u: self.sao_src_u,
                sao_src_v: self.sao_src_v,
                sao_comps: self.sao_comps,
                qps_scratch: self.qps_scratch,
            },
        )
    }

    pub fn begin_picture(&mut self, poc: i32, _decoding_poc: i32) {
        self.current_poc = poc;
        self.last_slice_end = None;
        self.wpp_sync = None;
        self.prev_ctb = None;
        self.last_ctb = None;
        self.has_unfiltered = false;
    }

    pub fn set_references(&mut self, refs: PictureRefs) {
        self.refs = refs.slots;
        self.before = refs.before;
        self.after = refs.after;
        self.lt = refs.lt;
    }

    fn make_list(&self, slice: &Slice, l1: bool) -> Vec<RefEntry> {
        let mut order = Vec::with_capacity(16);
        if l1 {
            order.extend_from_slice(&self.after);
            order.extend_from_slice(&self.before);
        } else {
            order.extend_from_slice(&self.before);
            order.extend_from_slice(&self.after);
        }
        order.extend_from_slice(&self.lt);
        let temp: Vec<RefEntry> = order
            .iter()
            .map(|&slot| match &self.refs[usize::from(slot)] {
                Some(r) => RefEntry {
                    slot,
                    poc: r.poc,
                    long: r.long,
                    valid: true,
                },
                None => RefEntry {
                    slot,
                    poc: 0,
                    long: false,
                    valid: false,
                },
            })
            .collect();
        let count = if l1 {
            slice.num_ref_l1
        } else {
            slice.num_ref_l0
        } as usize;
        let modified = if l1 { &slice.list_l1 } else { &slice.list_l0 };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let entry = if modified.len() == count {
                temp.get(usize::from(modified[i])).copied()
            } else {
                temp.get(i).copied()
            };
            if let Some(entry) = entry {
                out.push(entry);
            }
        }
        out
    }

    pub(crate) fn decode_slice_with_pool(
        &mut self,
        slice: &Slice,
        data: &[u8],
        intra_pool: Option<(&rpv_core::pool::WorkerPool, usize)>,
        frame_pool: Option<&Arc<Mutex<FramePool>>>,
    ) -> Result<()> {
        let qp_bd = self.frame.qp_offset();
        let qp = (26 + i32::from(self.pps.data.init_qp_minus26) + slice.qp_delta).clamp(-qp_bd, 51);
        self.slice_qp = qp;
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "SLICEQP poc={} qp={} delta={}",
                self.current_poc, qp, slice.qp_delta
            );
        }
        self.cb_qp_offset =
            i32::from(self.pps.data.pps_cb_qp_offset) + i32::from(slice.cb_qp_offset);
        self.cr_qp_offset =
            i32::from(self.pps.data.pps_cr_qp_offset) + i32::from(slice.cr_qp_offset);
        self.slice_cu_chroma_qp = slice.cu_chroma_qp_offset;
        self.slice_type = slice.slice_type;
        // A dependent slice segment continues the previous quantization
        // group, so its reference QP is the last coded QP, not the slice QP.
        if !slice.dependent {
            self.ref_qp = qp;
            // The first quantization group of an independent slice predicts
            // its QP from the slice QP, not from the previous slice segment
            // (HM getLastCodedQP).
            self.last_cu_qp = qp;
        }
        self.dqp_pending = false;
        self.qg_fresh = false;
        self.mvd_l1_zero = slice.mvd_l1_zero;
        self.collocated_from_l0 = slice.collocated_from_l0;
        self.temporal_mvp = slice.temporal_mvp;
        self.max_merge = slice.max_merge.max(1);
        self.weighted = slice.weighted;
        self.weight_l0 = slice.weight_l0.clone();
        self.weight_l1 = slice.weight_l1.clone();
        self.num_ref_l0 = slice.num_ref_l0 as usize;
        self.num_ref_l1 = if slice.slice_type == 0 {
            slice.num_ref_l1 as usize
        } else {
            0
        };
        self.list0 = self.make_list(slice, false);
        self.list1 = if slice.slice_type == 0 {
            self.make_list(slice, true)
        } else {
            Vec::new()
        };
        self.frame.ref_lists = [
            self.list0.iter().map(|r| (r.poc, r.long)).collect(),
            self.list1.iter().map(|r| (r.poc, r.long)).collect(),
        ];
        self.collocated = if slice.temporal_mvp {
            let (list, idx) = if slice.slice_type == 0 && !slice.collocated_from_l0 {
                (&self.list1, slice.collocated_ref)
            } else {
                (&self.list0, slice.collocated_ref)
            };
            list.get(idx as usize).copied().filter(|r| r.valid)
        } else {
            None
        };
        let offset = slice.header_bits / 8 + offset_extra();
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "SLICE header_bits={} offset={} len={} addr={} type={} dep={} lf={} cbq={} crq={} maxmerge={} qpdelta={} cuqpoff={} qplist={}",
                slice.header_bits,
                offset,
                data.len(),
                slice.address,
                slice.slice_type,
                slice.dependent,
                slice.loop_filter_across_slices,
                slice.cb_qp_offset,
                slice.cr_qp_offset,
                slice.max_merge,
                slice.qp_delta,
                slice.cu_chroma_qp_offset,
                self.pps.data.chroma_qp_offset_list_len_minus1
            );
            eprintln!(
                "REFS poc={} n0={} n1={} weighted={} tmvp={} col_l0={} colref={} l0={:?} l1={:?} before={} after={} lt={}",
                self.current_poc,
                slice.num_ref_l0,
                slice.num_ref_l1,
                slice.weighted,
                slice.temporal_mvp,
                slice.collocated_from_l0,
                slice.collocated_ref,
                self.list0.iter().map(|r| r.poc).collect::<Vec<_>>(),
                self.list1.iter().map(|r| r.poc).collect::<Vec<_>>(),
                self.before.len(),
                self.after.len(),
                self.lt.len()
            );
        }
        if offset >= data.len() {
            return Err(Error::Invalid("HEVC slice has no CABAC payload".into()));
        }
        self.slice_start = slice.address as usize;
        self.nominal_qp = qp;
        if !slice.dependent {
            self.slice_cur_start = slice.address as usize;
        }
        let wpp = self.pps.data.flags.entropy_coding_sync_enabled_flag() != 0;
        if self.tiles.len() > 1 && !wpp {
            if let Some((pool, threads)) = intra_pool
                && threads > 1
                && !slice.dependent
                && slice.address == 0
                && slice.entry_points.len() == self.tiles.len() - 1
            {
                return self.decode_tiles_parallel(slice, data, offset, pool, threads, frame_pool);
            }
            // Each tile is an independent CABAC substream decoded in raster
            // order. A CTU that ends the slice segment is not followed by an
            // end-of-slice bin; a CTU that closes a tile instead is followed
            // by one more termination bin that must be 1 (spec 7.3.8.1).
            let tiles = self.tiles.clone();
            let total = self.ctu_w * self.ctu_h;
            let first = slice.address as usize;
            if first >= total {
                return Err(Error::Invalid("HEVC slice address out of range".into()));
            }
            // A slice segment can start in the middle of a tile, so the first
            // substream begins at `slice.address` rather than at the tile's
            // top-left CTU; the entry points index the remaining tiles.
            let start_tile = self.tile_of[first] as usize;
            // Spec 9.3.1: a dependent slice segment that starts inside a tile
            // continues with the context state left by the previous segment;
            // the first CTU of a tile restarts from the initialisation tables.
            let tile_first = {
                let (tx, ty, _, _) = tiles[start_tile];
                ty * self.ctu_w + tx
            };
            let inherit =
                slice.dependent && first != tile_first && (tiles[start_tile].2 >= 2 || !wpp);
            let mut entry = 0usize;
            for (ti, &(tx, ty, tw, th)) in tiles.iter().enumerate().skip(start_tile) {
                let sub = if ti == start_tile {
                    offset
                } else {
                    let v = *slice
                        .entry_points
                        .get(entry)
                        .ok_or_else(|| Error::Invalid("HEVC tile entry point missing".into()))?;
                    entry += 1;
                    offset + v as usize
                };
                if sub >= data.len() {
                    return Err(Error::Invalid("HEVC tile payload offset".into()));
                }
                let sub_end = slice
                    .entry_points
                    .get(entry)
                    .map(|v| offset + *v as usize)
                    .unwrap_or(data.len());
                let mut ctx = Contexts::new(slice.slice_type, qp, slice.cabac_init);
                if ti == start_tile
                    && inherit
                    && let Some((state, rice)) = &self.last_slice_end
                {
                    ctx.state.copy_from_slice(state);
                    ctx.rice = *rice;
                }
                let mut cabac = Cabac::new_bounded(data, sub, sub_end);
                let last_tile = ti + 1 == tiles.len();
                for yy in ty..ty + th {
                    for xx in tx..tx + tw {
                        let addr = yy * self.ctu_w + xx;
                        if addr >= total || addr < first {
                            continue;
                        }
                        self.note_ctb(addr, slice);
                        self.parse_sao(&mut cabac, &mut ctx, addr, slice)?;
                        self.decode_cu(&mut cabac, &mut ctx, xx * self.ctu, yy * self.ctu, 0)?;
                        let trm = cabac.terminate();
                        let tile_end = xx + 1 == tx + tw && yy + 1 == ty + th;
                        if trm == 1 {
                            // The slice segment ends at this CTU, possibly
                            // before the last tile.
                            self.last_slice_end = Some((ctx.state, ctx.rice));
                            return Ok(());
                        }
                        if tile_end {
                            if debug_flag!("RPV_HVCTRACE") {
                                eprintln!("TILEEND ti={ti} addr={addr} trm={trm}");
                            }
                            if last_tile {
                                return Err(Error::Invalid("HEVC slice segment terminator".into()));
                            }
                            if cabac.terminate() != 1 {
                                return Err(Error::Invalid(
                                    "HEVC tile substream terminator".into(),
                                ));
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        if wpp {
            if let Some((pool, threads)) = intra_pool
                && threads > 1
                && self.tiles.len() == 1
                && !slice.dependent
                && slice.address == 0
                && self.ctu_w >= 2
                && self.ctu_h >= 2
                && slice.entry_points.len() == self.ctu_h - 1
            {
                return self.decode_wpp_parallel(slice, data, offset, pool, threads, frame_pool);
            }
            // With WPP every CTU row of a tile is a separate CABAC substream.
            // Each row restarts the arithmetic decoder and the context tables,
            // then synchronises with the second CTU of the row above when the
            // top-right CTB belongs to the same slice and tile (spec 9.3.1).
            let tiles = self.tiles.clone();
            let total = self.ctu_w * self.ctu_h;
            let first = slice.address as usize;
            if first >= total {
                return Err(Error::Invalid("HEVC slice address out of range".into()));
            }
            let start_tile = self.tile_of[first] as usize;
            let (stx, sty, stw, _sth) = tiles[start_tile];
            let tile_first = sty * self.ctu_w + stx;
            let inherit = slice.dependent && first != tile_first && (stw >= 2 || !wpp);
            let first_row = first / self.ctu_w - sty;
            let first_col = first % self.ctu_w - stx;
            let mut entry = 0usize;
            let mut first_substream = true;
            for (ti, &(tx, ty, tw, th)) in tiles.iter().enumerate().skip(start_tile) {
                let row0 = if ti == start_tile { first_row } else { 0 };
                let col0 = if ti == start_tile { first_col } else { 0 };
                let mut ctx = Contexts::new(slice.slice_type, qp, slice.cabac_init);
                if ti == start_tile
                    && inherit
                    && let Some((state, rice)) = &self.last_slice_end
                {
                    ctx.state.copy_from_slice(state);
                    ctx.rice = *rice;
                }
                for row in row0..th {
                    let start_col = if row == row0 { col0 } else { 0 };
                    let sub = if first_substream {
                        offset
                    } else {
                        let v = *slice.entry_points.get(entry).ok_or_else(|| {
                            Error::Invalid("HEVC tile/WPP entry point missing".into())
                        })?;
                        entry += 1;
                        offset + v as usize
                    };
                    if sub >= data.len() {
                        return Err(Error::Invalid("HEVC WPP payload offset".into()));
                    }
                    let sub_end = slice
                        .entry_points
                        .get(entry)
                        .map(|v| offset + *v as usize)
                        .unwrap_or(data.len());
                    if !first_substream {
                        ctx = Contexts::new(slice.slice_type, qp, slice.cabac_init);
                    }
                    // HM loads the sync state at the first CTU of every WPP
                    // row, including a row that starts a new slice segment;
                    // the dependent-segment context above only applies when
                    // the segment starts inside a row.
                    let yy = ty + row;
                    if start_col == 0 && tx + 1 < tx + tw && yy > ty {
                        let tr = (yy - 1) * self.ctu_w + tx + 1;
                        if self.ctb_slice_start.get(tr) == Some(&(self.slice_cur_start as u32))
                            && self.tile_of.get(tr).copied() == Some(ti as u8)
                            && let Some((state, rice)) = &self.wpp_sync
                        {
                            ctx.state.copy_from_slice(state);
                            ctx.rice = *rice;
                        }
                    }
                    first_substream = false;
                    let mut cabac = Cabac::new_bounded(data, sub, sub_end);
                    let yy = ty + row;
                    for col in start_col..tw {
                        let xx = tx + col;
                        let addr = yy * self.ctu_w + xx;
                        if addr >= total {
                            continue;
                        }
                        self.note_ctb(addr, slice);
                        self.parse_sao(&mut cabac, &mut ctx, addr, slice)?;
                        self.decode_cu(&mut cabac, &mut ctx, xx * self.ctu, yy * self.ctu, 0)?;
                        // Every CTU carries an end-of-slice-segment bin.
                        let trm = cabac.terminate();
                        if xx == tx + 1 {
                            self.wpp_sync = Some((ctx.state, ctx.rice));
                        }
                        let row_end = col + 1 == tw;
                        if trm == 1 {
                            self.last_slice_end = Some((ctx.state, ctx.rice));
                            return Ok(());
                        }
                        if row_end {
                            if row + 1 == th {
                                return Err(Error::Invalid("HEVC slice segment terminator".into()));
                            }
                            // A row that continues the slice closes its
                            // substream with one more termination bin.
                            if cabac.terminate() != 1 {
                                return Err(Error::Invalid(format!(
                                    "HEVC WPP substream terminator addr={addr} row={row} col={col}"
                                )));
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        let mut ctx = Contexts::new(slice.slice_type, qp, slice.cabac_init);
        // A dependent slice segment inside a single tile continues with the
        // context state at the end of the previous segment (spec 9.3.1). The
        // tile/WPP path above has the same rule; this path had been resetting
        // the contexts, which desynchronised the first SAO/CU after the join.
        if slice.dependent
            && slice.address != 0
            && let Some((state, rice)) = &self.last_slice_end
        {
            ctx.state.copy_from_slice(state);
            ctx.rice = *rice;
        }
        let mut cabac = Cabac::new(data, offset);
        let total = self.ctu_w * self.ctu_h;
        let mut addr = slice.address as usize;
        while addr < total {
            self.note_ctb(addr, slice);
            self.parse_sao(&mut cabac, &mut ctx, addr, slice)?;
            let x = (addr % self.ctu_w) * self.ctu;
            let y = (addr / self.ctu_w) * self.ctu;
            self.decode_cu(&mut cabac, &mut ctx, x, y, 0)?;
            let trm = cabac.terminate();
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!("CTBEND addr={} trm={} total={}", addr, trm, total);
            }
            if trm == 1 {
                self.last_slice_end = Some((ctx.state, ctx.rice));
                break;
            }
            addr += 1;
        }
        Ok(())
    }

    fn band_slice_meta(&self, slice: &Slice) -> Arc<BandSliceMeta> {
        Arc::new(BandSliceMeta {
            sps: Arc::clone(&self.sps),
            pps: Arc::clone(&self.pps),
            tiles: self.tiles.clone(),
            tile_of: self.tile_of.clone(),
            refs: self.refs.clone(),
            before: self.before.clone(),
            after: self.after.clone(),
            lt: self.lt.clone(),
            list0: self.list0.clone(),
            list1: self.list1.clone(),
            collocated: self.collocated,
            current_poc: self.current_poc,
            ctu: self.ctu,
            max_depth: self.max_depth,
            ctu_w: self.ctu_w,
            ctu_h: self.ctu_h,
            pic_w: self.pic_w,
            pic_h: self.pic_h,
            cell_w: self.cell_w,
            qp: self.slice_qp,
            cb_qp_offset: self.cb_qp_offset,
            cr_qp_offset: self.cr_qp_offset,
            slice_cu_chroma_qp: self.slice_cu_chroma_qp,
            slice_type: self.slice_type,
            slice_start: self.slice_start,
            slice_cur_start: self.slice_cur_start,
            mvd_l1_zero: self.mvd_l1_zero,
            collocated_from_l0: self.collocated_from_l0,
            temporal_mvp: self.temporal_mvp,
            max_merge: self.max_merge,
            weighted: self.weighted,
            weight_l0: self.weight_l0.clone(),
            weight_l1: self.weight_l1.clone(),
            num_ref_l0: self.num_ref_l0,
            num_ref_l1: self.num_ref_l1,
            cabac_init: slice.cabac_init,
            sao_luma: slice.sao_luma,
            sao_chroma: slice.sao_chroma,
            deblocking_disabled: slice.deblocking_disabled,
            beta_offset_div2: slice.beta_offset_div2,
            tc_offset_div2: slice.tc_offset_div2,
            loop_filter_across_slices: slice.loop_filter_across_slices,
        })
    }

    fn prepare_band_decoder(
        meta: &BandSliceMeta,
        mut frame: Frame,
        mut work: Workspace,
        y_off: usize,
        y_band_h: usize,
        cy_off: usize,
        cy_band_h: usize,
        cell_y_off: usize,
        cell_band_h: usize,
        mv_y_off: usize,
        mv_band_h: usize,
        base_id: u32,
    ) -> Self {
        frame.prepare_band(
            meta.pic_w,
            meta.pic_h,
            meta.sps.chroma,
            meta.sps.depth,
            y_off,
            y_band_h,
            cy_off,
            cy_band_h,
            mv_y_off,
            mv_band_h,
        );
        frame.ref_lists[0].clear();
        frame.ref_lists[0].extend(meta.list0.iter().map(|r| (r.poc, r.long)));
        frame.ref_lists[1].clear();
        frame.ref_lists[1].extend(meta.list1.iter().map(|r| (r.poc, r.long)));
        let cell_count = meta.cell_w * cell_band_h;
        work.cells.clear();
        work.cells.resize(cell_count, Cell::default());
        let ctb_count = meta.ctu_w * meta.ctu_h;
        work.sao.clear();
        work.sao.resize(ctb_count, SaoCtb::default());
        work.tiles.clear();
        work.tiles.extend_from_slice(&meta.tiles);
        work.tile_of.clear();
        work.tile_of.extend_from_slice(&meta.tile_of);
        work.ctb_disabled.clear();
        work.ctb_disabled.resize(ctb_count, false);
        work.ctb_beta.clear();
        work.ctb_beta.resize(ctb_count, 0);
        work.ctb_tc.clear();
        work.ctb_tc.resize(ctb_count, 0);
        work.ctb_lf_slices.clear();
        work.ctb_lf_slices.resize(ctb_count, true);
        work.ctb_sao_l.clear();
        work.ctb_sao_l.resize(ctb_count, false);
        work.ctb_sao_c.clear();
        work.ctb_sao_c.resize(ctb_count, false);
        work.ctb_slice_start.clear();
        work.ctb_slice_start.resize(ctb_count, u32::MAX);
        work.luma_res.clear();
        Self {
            frame,
            sps: Arc::clone(&meta.sps),
            pps: Arc::clone(&meta.pps),
            cells: work.cells,
            cell_w: meta.cell_w,
            cell_y_off,
            ctu: meta.ctu,
            max_depth: meta.max_depth,
            ctu_w: meta.ctu_w,
            ctu_h: meta.ctu_h,
            pic_w: meta.pic_w,
            pic_h: meta.pic_h,
            slice_qp: meta.qp,
            ref_qp: meta.qp,
            dqp_pending: false,
            cb_qp_offset: meta.cb_qp_offset,
            cr_qp_offset: meta.cr_qp_offset,
            slice_cu_chroma_qp: meta.slice_cu_chroma_qp,
            cu_chroma_qp_adj_coded: false,
            cu_cb_adj: 0,
            cu_cr_adj: 0,
            sao: work.sao,
            tiles: work.tiles,
            tile_of: work.tile_of,
            last_slice_end: None,
            wpp_sync: None,
            slice_start: meta.slice_start,
            slice_cur_start: meta.slice_cur_start,
            prev_ctb: None,
            last_ctb: None,
            nominal_qp: meta.qp,
            last_cu_qp: meta.qp,
            qg_fresh: false,
            qg_ref_qp: meta.qp,
            luma_res: work.luma_res,
            cur_cu_x: 0,
            cur_cu_y: 0,
            cur_cu_size: 0,
            next_pu: base_id,
            next_tu: base_id,
            tq_flag: false,
            ctb_disabled: work.ctb_disabled,
            ctb_beta: work.ctb_beta,
            ctb_tc: work.ctb_tc,
            ctb_lf_slices: work.ctb_lf_slices,
            ctb_sao_l: work.ctb_sao_l,
            ctb_sao_c: work.ctb_sao_c,
            ctb_slice_start: work.ctb_slice_start,
            current_poc: meta.current_poc,
            refs: meta.refs.clone(),
            before: meta.before.clone(),
            after: meta.after.clone(),
            lt: meta.lt.clone(),
            slice_type: meta.slice_type,
            list0: meta.list0.clone(),
            list1: meta.list1.clone(),
            temporal_mvp: meta.temporal_mvp,
            collocated: meta.collocated,
            max_merge: meta.max_merge,
            weighted: meta.weighted,
            weight_l0: meta.weight_l0.clone(),
            weight_l1: meta.weight_l1.clone(),
            cu_skip: false,
            last_merge: false,
            part_mode_last: 0,
            mvd_l1_zero: meta.mvd_l1_zero,
            collocated_from_l0: meta.collocated_from_l0,
            num_ref_l0: meta.num_ref_l0,
            num_ref_l1: meta.num_ref_l1,
            mc: work.mc,
            tu: work.tu,
            has_unfiltered: false,
            unfiltered_y: work.unfiltered_y,
            unfiltered_u: work.unfiltered_u,
            unfiltered_v: work.unfiltered_v,
            sao_src_y: work.sao_src_y,
            sao_src_u: work.sao_src_u,
            sao_src_v: work.sao_src_v,
            sao_comps: work.sao_comps,
            qps_scratch: work.qps_scratch,
        }
    }

    fn pack_band_output(
        &self,
        out: &mut BandOutput,
        order: usize,
        x0: usize,
        x1: usize,
        y0: usize,
        y1: usize,
        tx0: usize,
        tx1: usize,
        ty0: usize,
        ty1: usize,
        early_end: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
        end_state: Option<([u8; cabac::CONTEXTS], [u32; 4])>,
    ) {
        let (sx, sy) = self.frame.chroma_subsampling();
        let cx0 = x0 / sx;
        let cx1 = x1.div_ceil(sx);
        let cy0 = y0 / sy;
        let cy1 = y1.div_ceil(sy);
        let gx0 = x0 / 4;
        let gx1 = x1.div_ceil(4);
        let gy0 = y0 / 4;
        let gy1 = y1.div_ceil(4);
        out.order = order;
        out.x0 = x0;
        out.x1 = x1;
        out.y0 = y0;
        out.y1 = y1;
        out.cx0 = cx0;
        out.cx1 = cx1;
        out.cy0 = cy0;
        out.cy1 = cy1;
        out.gx0 = gx0;
        out.gx1 = gx1;
        out.gy0 = gy0;
        out.gy1 = gy1;
        out.tx0 = tx0;
        out.tx1 = tx1;
        out.ty0 = ty0;
        out.ty1 = ty1;
        out.has_unfiltered = self.has_unfiltered;
        out.early_end = early_end;
        out.end_state = end_state;
        out.wpp_sync = self.wpp_sync;
        out.prev_ctb = self.prev_ctb;
        out.last_ctb = self.last_ctb;
        out.slice_qp = self.slice_qp;
        out.ref_qp = self.ref_qp;
        out.last_cu_qp = self.last_cu_qp;
        out.dqp_pending = self.dqp_pending;
        out.qg_fresh = self.qg_fresh;
        out.qg_ref_qp = self.qg_ref_qp;
        out.y.clear();
        for y in y0..y1 {
            out.y.extend_from_slice(&self.frame.y.row(y)[x0..x1]);
        }
        out.u.clear();
        out.v.clear();
        for cy in cy0..cy1 {
            out.u.extend_from_slice(&self.frame.u.row(cy)[cx0..cx1]);
            out.v.extend_from_slice(&self.frame.v.row(cy)[cx0..cx1]);
        }
        out.cells.clear();
        out.mv.clear();
        out.mv_ref_poc.clear();
        out.mv_ref_long.clear();
        for gy in gy0..gy1 {
            let cell_rel = (gy - self.cell_y_off) * self.cell_w;
            out.cells
                .extend_from_slice(&self.cells[cell_rel + gx0..cell_rel + gx1]);
            let mv_rel = (gy - self.frame.mv_y_off) * self.frame.mv_w;
            out.mv
                .extend_from_slice(&self.frame.mv[mv_rel + gx0..mv_rel + gx1]);
            out.mv_ref_poc
                .extend_from_slice(&self.frame.mv_ref_poc[mv_rel + gx0..mv_rel + gx1]);
            out.mv_ref_long
                .extend_from_slice(&self.frame.mv_ref_long[mv_rel + gx0..mv_rel + gx1]);
        }
        out.sao.clear();
        out.ctb_disabled.clear();
        out.ctb_beta.clear();
        out.ctb_tc.clear();
        out.ctb_lf_slices.clear();
        out.ctb_sao_l.clear();
        out.ctb_sao_c.clear();
        out.ctb_slice_start.clear();
        for ty in ty0..ty1 {
            let base = ty * self.ctu_w;
            out.sao.extend_from_slice(&self.sao[base + tx0..base + tx1]);
            out.ctb_disabled
                .extend_from_slice(&self.ctb_disabled[base + tx0..base + tx1]);
            out.ctb_beta
                .extend_from_slice(&self.ctb_beta[base + tx0..base + tx1]);
            out.ctb_tc
                .extend_from_slice(&self.ctb_tc[base + tx0..base + tx1]);
            out.ctb_lf_slices
                .extend_from_slice(&self.ctb_lf_slices[base + tx0..base + tx1]);
            out.ctb_sao_l
                .extend_from_slice(&self.ctb_sao_l[base + tx0..base + tx1]);
            out.ctb_sao_c
                .extend_from_slice(&self.ctb_sao_c[base + tx0..base + tx1]);
            out.ctb_slice_start
                .extend_from_slice(&self.ctb_slice_start[base + tx0..base + tx1]);
        }
    }

    fn merge_band_output(&mut self, band: &BandOutput) {
        let rw = band.x1 - band.x0;
        let cw = band.cx1 - band.cx0;
        let gw = band.gx1 - band.gx0;
        let tw = band.tx1 - band.tx0;
        if band.early_end.is_none() {
            for (i, y) in (band.y0..band.y1).enumerate() {
                self.frame.y.row_mut(y)[band.x0..band.x1]
                    .copy_from_slice(&band.y[i * rw..(i + 1) * rw]);
            }
            for (i, cy) in (band.cy0..band.cy1).enumerate() {
                self.frame.u.row_mut(cy)[band.cx0..band.cx1]
                    .copy_from_slice(&band.u[i * cw..(i + 1) * cw]);
                self.frame.v.row_mut(cy)[band.cx0..band.cx1]
                    .copy_from_slice(&band.v[i * cw..(i + 1) * cw]);
            }
            for (i, gy) in (band.gy0..band.gy1).enumerate() {
                let cell_rel = (gy - self.cell_y_off) * self.cell_w;
                self.cells[cell_rel + band.gx0..cell_rel + band.gx1]
                    .copy_from_slice(&band.cells[i * gw..(i + 1) * gw]);
                let mv_rel = (gy - self.frame.mv_y_off) * self.frame.mv_w;
                self.frame.mv[mv_rel + band.gx0..mv_rel + band.gx1]
                    .copy_from_slice(&band.mv[i * gw..(i + 1) * gw]);
                self.frame.mv_ref_poc[mv_rel + band.gx0..mv_rel + band.gx1]
                    .copy_from_slice(&band.mv_ref_poc[i * gw..(i + 1) * gw]);
                self.frame.mv_ref_long[mv_rel + band.gx0..mv_rel + band.gx1]
                    .copy_from_slice(&band.mv_ref_long[i * gw..(i + 1) * gw]);
            }
            for (i, ty) in (band.ty0..band.ty1).enumerate() {
                let base = ty * self.ctu_w;
                let s0 = i * tw;
                let s1 = s0 + tw;
                self.sao[base + band.tx0..base + band.tx1].copy_from_slice(&band.sao[s0..s1]);
                self.ctb_disabled[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_disabled[s0..s1]);
                self.ctb_beta[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_beta[s0..s1]);
                self.ctb_tc[base + band.tx0..base + band.tx1].copy_from_slice(&band.ctb_tc[s0..s1]);
                self.ctb_lf_slices[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_lf_slices[s0..s1]);
                self.ctb_sao_l[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_sao_l[s0..s1]);
                self.ctb_sao_c[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_sao_c[s0..s1]);
                self.ctb_slice_start[base + band.tx0..base + band.tx1]
                    .copy_from_slice(&band.ctb_slice_start[s0..s1]);
            }
        } else {
            let (sx, sy) = self.frame.chroma_subsampling();
            for (ri, ty) in (band.ty0..band.ty1).enumerate() {
                for (ci, tx) in (band.tx0..band.tx1).enumerate() {
                    let li = ri * tw + ci;
                    if band.ctb_slice_start[li] == u32::MAX {
                        continue;
                    }
                    let addr = ty * self.ctu_w + tx;
                    self.sao[addr] = band.sao[li];
                    self.ctb_disabled[addr] = band.ctb_disabled[li];
                    self.ctb_beta[addr] = band.ctb_beta[li];
                    self.ctb_tc[addr] = band.ctb_tc[li];
                    self.ctb_lf_slices[addr] = band.ctb_lf_slices[li];
                    self.ctb_sao_l[addr] = band.ctb_sao_l[li];
                    self.ctb_sao_c[addr] = band.ctb_sao_c[li];
                    self.ctb_slice_start[addr] = band.ctb_slice_start[li];
                    let px0 = (tx * self.ctu).max(band.x0);
                    let px1 = ((tx + 1) * self.ctu).min(band.x1);
                    let py0 = (ty * self.ctu).max(band.y0);
                    let py1 = ((ty + 1) * self.ctu).min(band.y1);
                    for y in py0..py1 {
                        let bi = (y - band.y0) * rw + (px0 - band.x0);
                        self.frame.y.row_mut(y)[px0..px1]
                            .copy_from_slice(&band.y[bi..bi + (px1 - px0)]);
                    }
                    let cpx0 = (px0 / sx).max(band.cx0);
                    let cpx1 = px1.div_ceil(sx).min(band.cx1);
                    let cpy0 = (py0 / sy).max(band.cy0);
                    let cpy1 = py1.div_ceil(sy).min(band.cy1);
                    for cy in cpy0..cpy1 {
                        let bi = (cy - band.cy0) * cw + (cpx0 - band.cx0);
                        self.frame.u.row_mut(cy)[cpx0..cpx1]
                            .copy_from_slice(&band.u[bi..bi + (cpx1 - cpx0)]);
                        self.frame.v.row_mut(cy)[cpx0..cpx1]
                            .copy_from_slice(&band.v[bi..bi + (cpx1 - cpx0)]);
                    }
                    let gpx0 = (px0 / 4).max(band.gx0);
                    let gpx1 = px1.div_ceil(4).min(band.gx1);
                    let gpy0 = (py0 / 4).max(band.gy0);
                    let gpy1 = py1.div_ceil(4).min(band.gy1);
                    for gy in gpy0..gpy1 {
                        let bi = (gy - band.gy0) * gw + (gpx0 - band.gx0);
                        let gn = gpx1 - gpx0;
                        let cell_rel = (gy - self.cell_y_off) * self.cell_w;
                        self.cells[cell_rel + gpx0..cell_rel + gpx1]
                            .copy_from_slice(&band.cells[bi..bi + gn]);
                        let mv_rel = (gy - self.frame.mv_y_off) * self.frame.mv_w;
                        self.frame.mv[mv_rel + gpx0..mv_rel + gpx1]
                            .copy_from_slice(&band.mv[bi..bi + gn]);
                        self.frame.mv_ref_poc[mv_rel + gpx0..mv_rel + gpx1]
                            .copy_from_slice(&band.mv_ref_poc[bi..bi + gn]);
                        self.frame.mv_ref_long[mv_rel + gpx0..mv_rel + gpx1]
                            .copy_from_slice(&band.mv_ref_long[bi..bi + gn]);
                    }
                }
            }
            self.last_slice_end = band.early_end;
            self.prev_ctb = band.prev_ctb;
            self.last_ctb = band.last_ctb;
            self.slice_qp = band.slice_qp;
            self.ref_qp = band.ref_qp;
            self.last_cu_qp = band.last_cu_qp;
            self.dqp_pending = band.dqp_pending;
            self.qg_fresh = band.qg_fresh;
            self.qg_ref_qp = band.qg_ref_qp;
        }
        if band.wpp_sync.is_some() {
            self.wpp_sync = band.wpp_sync;
        }
        self.has_unfiltered |= band.has_unfiltered;
        if let Some(end) = band.end_state {
            self.last_slice_end = Some(end);
        }
    }

    fn decode_wpp_parallel(
        &mut self,
        slice: &Slice,
        data: &[u8],
        offset: usize,
        pool: &rpv_core::pool::WorkerPool,
        threads: usize,
        frame_pool: Option<&Arc<Mutex<FramePool>>>,
    ) -> Result<()> {
        let meta = self.band_slice_meta(slice);
        let shared_data: Arc<[u8]> = Arc::from(&data[offset..]);
        let mut sub_bounds = Vec::with_capacity(self.ctu_h);
        for row in 0..self.ctu_h {
            let start = if row == 0 {
                0
            } else {
                usize::try_from(slice.entry_points[row - 1]).unwrap_or(usize::MAX)
            };
            let end = slice
                .entry_points
                .get(row)
                .map(|&v| v as usize)
                .unwrap_or(shared_data.len());
            if start >= shared_data.len() {
                return Err(Error::Invalid("HEVC WPP payload offset".into()));
            }
            sub_bounds.push((start, end.min(shared_data.len())));
        }
        let sub_bounds: Arc<[(usize, usize)]> = Arc::from(sub_bounds);
        let (sx, sy) = self.frame.chroma_subsampling();
        let cw = self.frame.u.w;
        let cell_w = self.cell_w;
        let ctu_w = self.ctu_w;
        let ctu_h = self.ctu_h;
        let pic_w = self.pic_w;
        let ctu = self.ctu;
        let row_states: Arc<Vec<(Mutex<WppRowState>, Condvar)>> = Arc::new(
            (0..ctu_h)
                .map(|_| {
                    (
                        Mutex::new(WppRowState {
                            done_ctbs: 0,
                            early_stop: false,
                            wpp_sync: None,
                            y_bot: vec![0; pic_w],
                            u_bot: vec![0; cw],
                            v_bot: vec![0; cw],
                            cells_bot: vec![Cell::default(); cell_w],
                            sao_row: vec![SaoCtb::default(); ctu_w],
                            slice_start_row: vec![u32::MAX; ctu_w],
                        }),
                        Condvar::new(),
                    )
                })
                .collect(),
        );
        let first_early = Arc::new(AtomicUsize::new(usize::MAX));
        let aborted = Arc::new(AtomicBool::new(false));
        let cells_per_ctb = (ctu / 4) * (ctu / 4);
        let span = u32::try_from(ctu_w * cells_per_ctb + 64).unwrap_or(1 << 18);
        let id_base0 = self.next_pu.max(self.next_tu);
        let nworkers = threads.min(ctu_h).max(1);
        let owned_pool;
        let active_pool = match frame_pool {
            Some(p) => Arc::clone(p),
            None => {
                owned_pool = Arc::new(Mutex::new(FramePool::default()));
                owned_pool
            }
        };

        let first_early_out = Arc::clone(&first_early);
        let active_pool_out = Arc::clone(&active_pool);

        let run_worker = move |wid: usize| -> Vec<(usize, Result<Option<BandOutput>>)> {
            let guard = WppAbortGuard {
                aborted: Arc::clone(&aborted),
                rows: Arc::clone(&row_states),
                active: true,
            };
            let assigned_count = (ctu_h - wid).div_ceil(nworkers);
            let (frame, work, mut out_pool) = {
                let mut g = active_pool.lock().unwrap_or_else(|e| e.into_inner());
                let (f, w) = g.take_band_worker();
                let outs = (0..assigned_count)
                    .map(|_| g.take_band_output())
                    .collect::<Vec<_>>();
                (f, w, outs)
            };
            let mut dec_slot = Some((frame, work));
            let mut results = Vec::with_capacity(assigned_count);
            for yy in (wid..ctu_h).step_by(nworkers) {
                if first_early.load(Ordering::Acquire) < yy || aborted.load(Ordering::Acquire) {
                    if let Ok(mut st) = row_states[yy].0.lock() {
                        st.early_stop = true;
                        row_states[yy].1.notify_all();
                    }
                    results.push((yy, Ok(None)));
                    continue;
                }
                let (f, w) = dec_slot.take().unwrap();
                let y0 = yy * ctu;
                let y1 = ((yy + 1) * ctu).min(meta.pic_h);
                let y_off = if yy == 0 { 0 } else { y0 - 1 };
                let cy0 = y0 / sy;
                let cy1 = y1.div_ceil(sy);
                let cy_off = if yy == 0 { 0 } else { cy0 - 1 };
                let gy0 = y0 / 4;
                let gy1 = y1.div_ceil(4);
                let gy_off = if yy == 0 { 0 } else { gy0 - 1 };
                let base_id = id_base0 + (yy as u32) * span;
                let mut dec = PictureDecoder::prepare_band_decoder(
                    &meta,
                    f,
                    w,
                    y_off,
                    y1 - y_off,
                    cy_off,
                    cy1 - cy_off,
                    gy_off,
                    gy1 - gy_off,
                    gy_off,
                    gy1 - gy_off,
                    base_id,
                );
                let (sub, sub_end) = sub_bounds[yy];
                let mut ctx = Contexts::new(meta.slice_type, meta.qp, meta.cabac_init);
                let mut cabac = Cabac::new_bounded(&shared_data, sub, sub_end);
                let mut copied = 0usize;
                let mut early_end = None;
                let mut end_state = None;
                let mut cancelled = false;
                let mut err: Option<Error> = None;

                for xx in 0..ctu_w {
                    if yy > 0 {
                        let need = (xx + 2).min(ctu_w);
                        if copied < need {
                            let (lock, cvar) = &row_states[yy - 1];
                            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                            while st.done_ctbs < need
                                && !st.early_stop
                                && !aborted.load(Ordering::Acquire)
                            {
                                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                            }
                            if st.early_stop || aborted.load(Ordering::Acquire) {
                                cancelled = true;
                                break;
                            }
                            let px0 = copied * ctu;
                            let px1 = (need * ctu).min(pic_w);
                            let cpx0 = px0 / sx;
                            let cpx1 = px1.div_ceil(sx);
                            let gpx0 = px0 / 4;
                            let gpx1 = px1.div_ceil(4);
                            let y_above = y0 - 1;
                            let cy_above = cy0 - 1;
                            let gy_above = gy0 - 1;
                            dec.frame.y.row_mut(y_above)[px0..px1]
                                .copy_from_slice(&st.y_bot[px0..px1]);
                            dec.frame.u.row_mut(cy_above)[cpx0..cpx1]
                                .copy_from_slice(&st.u_bot[cpx0..cpx1]);
                            dec.frame.v.row_mut(cy_above)[cpx0..cpx1]
                                .copy_from_slice(&st.v_bot[cpx0..cpx1]);
                            let cell_rel = (gy_above - dec.cell_y_off) * dec.cell_w;
                            dec.cells[cell_rel + gpx0..cell_rel + gpx1]
                                .copy_from_slice(&st.cells_bot[gpx0..gpx1]);
                            for cx in copied..need {
                                let above_addr = (yy - 1) * ctu_w + cx;
                                dec.sao[above_addr] = st.sao_row[cx];
                                dec.ctb_slice_start[above_addr] = st.slice_start_row[cx];
                            }
                            if xx == 0
                                && st.slice_start_row[1] == meta.slice_cur_start as u32
                                && let Some((state, rice)) = &st.wpp_sync
                            {
                                ctx.state.copy_from_slice(state);
                                ctx.rice = *rice;
                            }
                            copied = need;
                        }
                    }

                    let addr = yy * ctu_w + xx;
                    dec.note_ctb_attrs(
                        addr,
                        meta.deblocking_disabled,
                        meta.beta_offset_div2,
                        meta.tc_offset_div2,
                        meta.loop_filter_across_slices,
                        meta.sao_luma,
                        meta.sao_chroma,
                    );
                    if let Err(e) = dec.parse_sao_flags(
                        &mut cabac,
                        &mut ctx,
                        addr,
                        meta.sao_luma,
                        meta.sao_chroma,
                    ) {
                        err = Some(e);
                        break;
                    }
                    if let Err(e) = dec.decode_cu(&mut cabac, &mut ctx, xx * ctu, yy * ctu, 0) {
                        err = Some(e);
                        break;
                    }
                    let trm = cabac.terminate();
                    if xx == 1 {
                        dec.wpp_sync = Some((ctx.state, ctx.rice));
                    }
                    if trm == 1 {
                        if yy + 1 < ctu_h || xx + 1 < ctu_w {
                            early_end = Some((ctx.state, ctx.rice));
                            first_early.fetch_min(yy, Ordering::AcqRel);
                        } else {
                            end_state = Some((ctx.state, ctx.rice));
                        }
                        break;
                    }
                    if xx + 1 == ctu_w {
                        if yy + 1 == ctu_h {
                            err = Some(Error::Invalid("HEVC slice segment terminator".into()));
                            break;
                        }
                        if cabac.terminate() != 1 {
                            err = Some(Error::Invalid(format!(
                                "HEVC WPP substream terminator addr={addr} row={yy} col={xx}"
                            )));
                            break;
                        }
                    }

                    if yy + 1 < ctu_h {
                        let px0 = xx * ctu;
                        let px1 = ((xx + 1) * ctu).min(pic_w);
                        let cpx0 = px0 / sx;
                        let cpx1 = px1.div_ceil(sx);
                        let gpx0 = px0 / 4;
                        let gpx1 = px1.div_ceil(4);
                        let y_bot = y1 - 1;
                        let cy_bot = cy1 - 1;
                        let gy_bot = gy1 - 1;
                        let (lock, cvar) = &row_states[yy];
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        st.y_bot[px0..px1].copy_from_slice(&dec.frame.y.row(y_bot)[px0..px1]);
                        st.u_bot[cpx0..cpx1].copy_from_slice(&dec.frame.u.row(cy_bot)[cpx0..cpx1]);
                        st.v_bot[cpx0..cpx1].copy_from_slice(&dec.frame.v.row(cy_bot)[cpx0..cpx1]);
                        let cell_rel = (gy_bot - dec.cell_y_off) * dec.cell_w;
                        st.cells_bot[gpx0..gpx1]
                            .copy_from_slice(&dec.cells[cell_rel + gpx0..cell_rel + gpx1]);
                        st.sao_row[xx] = dec.sao[addr];
                        st.slice_start_row[xx] = dec.ctb_slice_start[addr];
                        if xx == 1 {
                            st.wpp_sync = dec.wpp_sync;
                        }
                        st.done_ctbs = xx + 1;
                        cvar.notify_all();
                    }
                }

                if early_end.is_some() || cancelled || err.is_some() {
                    if let Ok(mut st) = row_states[yy].0.lock() {
                        st.early_stop = true;
                        row_states[yy].1.notify_all();
                    }
                }

                let res = if let Some(e) = err {
                    Err(e)
                } else if cancelled || first_early.load(Ordering::Acquire) < yy {
                    Ok(None)
                } else {
                    let mut band = out_pool.pop().unwrap_or_default();
                    dec.pack_band_output(
                        &mut band,
                        yy,
                        0,
                        pic_w,
                        y0,
                        y1,
                        0,
                        ctu_w,
                        yy,
                        yy + 1,
                        early_end,
                        end_state,
                    );
                    Ok(Some(band))
                };
                dec_slot = Some(dec.into_parts());
                results.push((yy, res));
            }
            if let Some((f, w)) = dec_slot {
                let mut g = active_pool.lock().unwrap_or_else(|e| e.into_inner());
                g.put_band_worker(f, w);
                for b in out_pool {
                    g.put_band_output(b);
                }
            } else if !out_pool.is_empty() {
                let mut g = active_pool.lock().unwrap_or_else(|e| e.into_inner());
                for b in out_pool {
                    g.put_band_output(b);
                }
            }
            let mut guard = guard;
            guard.active = false;
            results
        };

        let mut handles = Vec::with_capacity(nworkers.saturating_sub(1));
        for wid in 1..nworkers {
            let run = run_worker.clone();
            handles.push(pool.submit(move || run(wid)));
        }
        let local_res = run_worker(0);
        let mut ordered: Vec<Option<Result<Option<BandOutput>>>> =
            (0..ctu_h).map(|_| None).collect();
        for (yy, r) in local_res {
            ordered[yy] = Some(r);
        }
        let mut panic_err = None;
        for h in handles {
            match h.join() {
                Ok(vec) => {
                    for (yy, r) in vec {
                        ordered[yy] = Some(r);
                    }
                }
                Err(msg) => {
                    if panic_err.is_none() {
                        panic_err = Some(Error::Invalid(format!("HEVC WPP worker panic: {msg}")));
                    }
                }
            }
        }
        if let Some(e) = panic_err {
            return Err(e);
        }
        let limit = first_early_out.load(Ordering::Acquire).min(ctu_h - 1);
        let mut pool_back = Vec::with_capacity(ctu_h);
        for yy in 0..=limit {
            match ordered[yy].take() {
                Some(Ok(Some(band))) => {
                    self.merge_band_output(&band);
                    pool_back.push(band);
                }
                Some(Ok(None)) => {}
                Some(Err(e)) => {
                    let mut g = active_pool_out.lock().unwrap_or_else(|e| e.into_inner());
                    for b in pool_back {
                        g.put_band_output(b);
                    }
                    return Err(e);
                }
                None => {
                    return Err(Error::Invalid("HEVC WPP worker missed row".into()));
                }
            }
        }
        self.next_pu = id_base0 + ((limit + 1) as u32) * span;
        self.next_tu = self.next_pu;
        let mut g = active_pool_out.lock().unwrap_or_else(|e| e.into_inner());
        for b in pool_back {
            g.put_band_output(b);
        }
        Ok(())
    }

    fn decode_tiles_parallel(
        &mut self,
        slice: &Slice,
        data: &[u8],
        offset: usize,
        pool: &rpv_core::pool::WorkerPool,
        threads: usize,
        frame_pool: Option<&Arc<Mutex<FramePool>>>,
    ) -> Result<()> {
        let meta = self.band_slice_meta(slice);
        let shared_data: Arc<[u8]> = Arc::from(&data[offset..]);
        let tile_count = self.tiles.len();
        let mut sub_bounds = Vec::with_capacity(tile_count);
        for ti in 0..tile_count {
            let start = if ti == 0 {
                0
            } else {
                usize::try_from(slice.entry_points[ti - 1]).unwrap_or(usize::MAX)
            };
            let end = slice
                .entry_points
                .get(ti)
                .map(|&v| v as usize)
                .unwrap_or(shared_data.len());
            if start >= shared_data.len() {
                return Err(Error::Invalid("HEVC tile payload offset".into()));
            }
            sub_bounds.push((start, end.min(shared_data.len())));
        }
        let sub_bounds: Arc<[(usize, usize)]> = Arc::from(sub_bounds);
        let (_sx, sy) = self.frame.chroma_subsampling();
        let ctu = self.ctu;
        let ctu_w = self.ctu_w;
        let cells_per_ctb = (ctu / 4) * (ctu / 4);
        let mut tile_id_base = Vec::with_capacity(tile_count);
        let mut cur_id = self.next_pu.max(self.next_tu);
        for &(_tx, _ty, tw, th) in &self.tiles {
            tile_id_base.push(cur_id);
            cur_id += u32::try_from(tw * th * cells_per_ctb + 64).unwrap_or(1 << 18);
        }
        let tile_id_base: Arc<[u32]> = Arc::from(tile_id_base);
        let next_tile = Arc::new(AtomicUsize::new(0));
        let first_early = Arc::new(AtomicUsize::new(usize::MAX));
        let nworkers = threads.min(tile_count).max(1);
        let owned_pool;
        let active_pool = match frame_pool {
            Some(p) => Arc::clone(p),
            None => {
                owned_pool = Arc::new(Mutex::new(FramePool::default()));
                owned_pool
            }
        };

        let first_early_tile_out = Arc::clone(&first_early);
        let active_pool_tile_out = Arc::clone(&active_pool);

        let run_worker = move || -> Vec<(usize, Result<Option<BandOutput>>)> {
            let (frame, work) = active_pool
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_band_worker();
            let mut dec_slot = Some((frame, work));
            let mut results = Vec::new();
            loop {
                let ti = next_tile.fetch_add(1, Ordering::Relaxed);
                if ti >= tile_count {
                    break;
                }
                if first_early.load(Ordering::Acquire) < ti {
                    results.push((ti, Ok(None)));
                    continue;
                }
                let (tx, ty, tw, th) = meta.tiles[ti];
                let x0 = tx * ctu;
                let x1 = ((tx + tw) * ctu).min(meta.pic_w);
                let y0 = ty * ctu;
                let y1 = ((ty + th) * ctu).min(meta.pic_h);
                let cy0 = y0 / sy;
                let cy1 = y1.div_ceil(sy);
                let gy0 = y0 / 4;
                let gy1 = y1.div_ceil(4);
                let (f, w) = dec_slot.take().unwrap();
                let mut dec = PictureDecoder::prepare_band_decoder(
                    &meta,
                    f,
                    w,
                    y0,
                    y1 - y0,
                    cy0,
                    cy1 - cy0,
                    gy0,
                    gy1 - gy0,
                    gy0,
                    gy1 - gy0,
                    tile_id_base[ti],
                );
                let (sub, sub_end) = sub_bounds[ti];
                let mut ctx = Contexts::new(meta.slice_type, meta.qp, meta.cabac_init);
                let mut cabac = Cabac::new_bounded(&shared_data, sub, sub_end);
                let last_ti = ti + 1 == tile_count;
                let mut early_end = None;
                let mut end_state = None;
                let mut err: Option<Error> = None;

                'tile: for row in 0..th {
                    let yy = ty + row;
                    for col in 0..tw {
                        let xx = tx + col;
                        let addr = yy * ctu_w + xx;
                        dec.note_ctb_attrs(
                            addr,
                            meta.deblocking_disabled,
                            meta.beta_offset_div2,
                            meta.tc_offset_div2,
                            meta.loop_filter_across_slices,
                            meta.sao_luma,
                            meta.sao_chroma,
                        );
                        if let Err(e) = dec.parse_sao_flags(
                            &mut cabac,
                            &mut ctx,
                            addr,
                            meta.sao_luma,
                            meta.sao_chroma,
                        ) {
                            err = Some(e);
                            break 'tile;
                        }
                        if let Err(e) = dec.decode_cu(&mut cabac, &mut ctx, xx * ctu, yy * ctu, 0) {
                            err = Some(e);
                            break 'tile;
                        }
                        let trm = cabac.terminate();
                        let tile_end = row + 1 == th && col + 1 == tw;
                        if trm == 1 {
                            if !last_ti || !tile_end {
                                early_end = Some((ctx.state, ctx.rice));
                                first_early.fetch_min(ti, Ordering::AcqRel);
                            } else {
                                end_state = Some((ctx.state, ctx.rice));
                            }
                            break 'tile;
                        }
                        if tile_end {
                            if last_ti {
                                err = Some(Error::Invalid("HEVC slice segment terminator".into()));
                                break 'tile;
                            }
                            if cabac.terminate() != 1 {
                                err = Some(Error::Invalid(format!(
                                    "HEVC tile substream terminator tile={ti} addr={addr}"
                                )));
                                break 'tile;
                            }
                        }
                    }
                }

                let res = if let Some(e) = err {
                    Err(e)
                } else if first_early.load(Ordering::Acquire) < ti {
                    Ok(None)
                } else {
                    let mut band = active_pool
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take_band_output();
                    dec.pack_band_output(
                        &mut band,
                        ti,
                        x0,
                        x1,
                        y0,
                        y1,
                        tx,
                        tx + tw,
                        ty,
                        ty + th,
                        early_end,
                        end_state,
                    );
                    Ok(Some(band))
                };
                dec_slot = Some(dec.into_parts());
                results.push((ti, res));
            }
            if let Some((f, w)) = dec_slot {
                active_pool
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put_band_worker(f, w);
            }
            results
        };

        let mut handles = Vec::with_capacity(nworkers.saturating_sub(1));
        for _ in 1..nworkers {
            let run = run_worker.clone();
            handles.push(pool.submit(move || run()));
        }
        let local_res = run_worker();
        let mut ordered: Vec<Option<Result<Option<BandOutput>>>> =
            (0..tile_count).map(|_| None).collect();
        for (ti, r) in local_res {
            ordered[ti] = Some(r);
        }
        let mut panic_err = None;
        for h in handles {
            match h.join() {
                Ok(vec) => {
                    for (ti, r) in vec {
                        ordered[ti] = Some(r);
                    }
                }
                Err(msg) => {
                    if panic_err.is_none() {
                        panic_err = Some(Error::Invalid(format!("HEVC tile worker panic: {msg}")));
                    }
                }
            }
        }
        if let Some(e) = panic_err {
            return Err(e);
        }
        let limit = first_early_tile_out
            .load(Ordering::Acquire)
            .min(tile_count - 1);
        let mut pool_back = Vec::with_capacity(tile_count);
        for ti in 0..=limit {
            match ordered[ti].take() {
                Some(Ok(Some(band))) => {
                    self.merge_band_output(&band);
                    pool_back.push(band);
                }
                Some(Ok(None)) => {}
                Some(Err(e)) => {
                    let mut g = active_pool_tile_out
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for b in pool_back {
                        g.put_band_output(b);
                    }
                    return Err(e);
                }
                None => {
                    return Err(Error::Invalid("HEVC tile worker missed tile".into()));
                }
            }
        }
        self.next_pu = cur_id;
        self.next_tu = cur_id;
        let mut g = active_pool_tile_out
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for b in pool_back {
            g.put_band_output(b);
        }
        Ok(())
    }

    /// SAO block parameters are coded before the CU quadtree of each CTB.
    fn parse_sao(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        addr: usize,
        slice: &rpv_hevc::slice::Slice,
    ) -> Result<()> {
        self.parse_sao_flags(cabac, ctx, addr, slice.sao_luma, slice.sao_chroma)
    }

    fn parse_sao_flags(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        addr: usize,
        sao_luma: bool,
        sao_chroma: bool,
    ) -> Result<()> {
        if !sao_luma && !sao_chroma {
            return Ok(());
        }
        let tile = self.tile_of[addr] as usize;
        let (tx, ty, _tw, _th) = self.tiles[tile];
        let xx = addr % self.ctu_w;
        let yy = addr / self.ctu_w;
        let left = xx > tx && addr > self.slice_cur_start;
        let above = yy > ty && addr >= self.ctu_w && addr - self.ctu_w >= self.slice_cur_start;
        let mut left_merge = false;
        let mut up_merge = false;
        if left {
            left_merge = cabac.decode(&mut ctx.state[cabac::SAO_MERGE]) != 0;
        }
        if above && !left_merge {
            up_merge = cabac.decode(&mut ctx.state[cabac::SAO_MERGE]) != 0;
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "SAO addr={} left={} up={} mergeL={} mergeU={}",
                addr, left, above, left_merge, up_merge
            );
        }
        if left_merge || up_merge {
            let src = if left_merge {
                addr - 1
            } else {
                addr - self.ctu_w
            };
            self.sao[addr] = self.sao[src];
            return Ok(());
        }
        let enabled = [sao_luma, sao_chroma, sao_chroma];
        let mut comps = [SaoComp::default(); 3];
        for comp in 0..3 {
            if !enabled[comp] {
                continue;
            }
            let mut p = SaoComp::default();
            if comp == 2 {
                // Cr shares Cb's type and edge class but codes its own offsets.
                p.type_idx = comps[1].type_idx;
                p.eo_class = comps[1].eo_class;
                p.band_pos = comps[1].band_pos;
                if p.type_idx == 0 {
                    comps[2] = p;
                    continue;
                }
                p.mode = 1;
            } else if cabac.decode(&mut ctx.state[cabac::SAO_TYPE]) != 0 {
                let eo = cabac.bypass() == 1;
                p.type_idx = if eo { 2 } else { 1 };
                p.mode = 1;
            }
            if p.mode == 1 {
                // 7.3.8.3: sao_offset_abs has Min(bitDepth, 10) - 5 bits.
                let depth = u32::from(self.sps.depth).min(10);
                let max = (1i32 << (depth - 5)) - 1;
                for i in 0..4 {
                    let mut v = 0i32;
                    if max > 0 && cabac.bypass() == 1 {
                        v = 1;
                        while v < max && cabac.bypass() == 1 {
                            v += 1;
                        }
                    }
                    p.offsets[i] = v;
                }
                if p.type_idx == 1 {
                    for v in &mut p.offsets {
                        if *v != 0 && cabac.bypass() == 1 {
                            *v = -*v;
                        }
                    }
                    let mut bp = 0u8;
                    for _ in 0..5 {
                        bp = (bp << 1) | cabac.bypass() as u8;
                    }
                    p.band_pos = bp;
                } else if comp != 2 {
                    let mut ec = 0u8;
                    for _ in 0..2 {
                        ec = (ec << 1) | cabac.bypass() as u8;
                    }
                    if debug_flag!("RPV_HVCTRACE") && saodbg_enabled() {
                        eprintln!("SAOEO addr={} comp={} class={}", addr, comp, ec);
                    }
                    p.eo_class = ec;
                }
            }
            comps[comp] = p;
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "SAONEW addr={} y={}/{} {:?} eo{} | cb={}/{} {:?} | cr={}/{} {:?}",
                addr,
                comps[0].mode,
                comps[0].type_idx,
                comps[0].offsets,
                comps[0].eo_class,
                comps[1].mode,
                comps[1].type_idx,
                comps[1].offsets,
                comps[2].mode,
                comps[2].type_idx,
                comps[2].offsets
            );
        }
        self.sao[addr] = SaoCtb {
            luma: comps[0],
            cb: comps[1],
            cr: comps[2],
        };
        Ok(())
    }

    fn tile_at(&self, x: usize, y: usize) -> usize {
        let cx = (x / self.ctu).min(self.ctu_w.saturating_sub(1));
        let cy = (y / self.ctu).min(self.ctu_h.saturating_sub(1));
        self.tile_of[cy * self.ctu_w + cx] as usize
    }

    fn note_ctb(&mut self, addr: usize, slice: &rpv_hevc::slice::Slice) {
        self.note_ctb_attrs(
            addr,
            slice.deblocking_disabled,
            slice.beta_offset_div2,
            slice.tc_offset_div2,
            slice.loop_filter_across_slices,
            slice.sao_luma,
            slice.sao_chroma,
        );
    }

    fn note_ctb_attrs(
        &mut self,
        addr: usize,
        deblocking_disabled: bool,
        beta_offset_div2: i8,
        tc_offset_div2: i8,
        loop_filter_across_slices: bool,
        sao_luma: bool,
        sao_chroma: bool,
    ) {
        self.prev_ctb = self.last_ctb;
        self.last_ctb = Some(addr);
        self.ctb_disabled[addr] = deblocking_disabled;
        self.ctb_beta[addr] = beta_offset_div2;
        self.ctb_tc[addr] = tc_offset_div2;
        self.ctb_slice_start[addr] = self.slice_cur_start as u32;
        self.ctb_lf_slices[addr] = loop_filter_across_slices;
        self.ctb_sao_l[addr] = sao_luma;
        self.ctb_sao_c[addr] = sao_chroma;
    }

    pub fn finish(&mut self) {
        let pcm_disable = self.sps.data.flags.pcm_loop_filter_disabled_flag() != 0;
        if self.has_unfiltered {
            self.unfiltered_y.clear();
            self.unfiltered_y.extend_from_slice(&self.frame.y.data);
            self.unfiltered_u.clear();
            self.unfiltered_u.extend_from_slice(&self.frame.u.data);
            self.unfiltered_v.clear();
            self.unfiltered_v.extend_from_slice(&self.frame.v.data);
        }
        let info = crate::filter::DbInfo {
            ctu: self.ctu,
            ctu_w: self.ctu_w,
            pic_w: self.pic_w,
            pic_h: self.pic_h,
            cell_w: self.cell_w,
            tile_of: &self.tile_of,
            ctb_disabled: &self.ctb_disabled,
            ctb_beta: &self.ctb_beta,
            ctb_tc: &self.ctb_tc,
            ctb_slice_start: &self.ctb_slice_start,
            ctb_lf_slices: &self.ctb_lf_slices,
            lf_tiles: self.pps.data.flags.loop_filter_across_tiles_enabled_flag() != 0,
            pps_cb_offset: i32::from(self.pps.data.pps_cb_qp_offset),
            pps_cr_offset: i32::from(self.pps.data.pps_cr_qp_offset),
            pcm_disable,
            chroma: self.frame.chroma,
            sao_scale_luma: self.pps.data.log2_sao_offset_scale_luma,
            sao_scale_chroma: self.pps.data.log2_sao_offset_scale_chroma,
        };
        let no_filters = debug_flag!("RPV_NOFILTERS");
        if !no_filters {
            if !debug_flag!("RPV_NODEBLOCK") {
                crate::filter::deblock(&mut self.frame, &self.cells, &info);
            }
            if !debug_flag!("RPV_NOSAO") {
                let (mut need_y, mut need_u, mut need_v) = (false, false, false);
                self.sao_comps.clear();
                for (ctb, s) in self.sao.iter().enumerate() {
                    self.sao_comps.push((s.luma, s.cb, s.cr));
                    if self.ctb_sao_l[ctb] && s.luma.mode == 1 {
                        need_y = true;
                    }
                    if self.ctb_sao_c[ctb] {
                        if s.cb.mode == 1 {
                            need_u = true;
                        }
                        if s.cr.mode == 1 {
                            need_v = true;
                        }
                    }
                }
                if need_y || need_u || need_v {
                    if need_y {
                        self.sao_src_y.w = self.frame.y.w;
                        self.sao_src_y.h = self.frame.y.h;
                        self.sao_src_y.data.clear();
                        self.sao_src_y.data.extend_from_slice(&self.frame.y.data);
                    }
                    if need_u {
                        self.sao_src_u.w = self.frame.u.w;
                        self.sao_src_u.h = self.frame.u.h;
                        self.sao_src_u.data.clear();
                        self.sao_src_u.data.extend_from_slice(&self.frame.u.data);
                    }
                    if need_v {
                        self.sao_src_v.w = self.frame.v.w;
                        self.sao_src_v.h = self.frame.v.h;
                        self.sao_src_v.data.clear();
                        self.sao_src_v.data.extend_from_slice(&self.frame.v.data);
                    }
                    crate::filter::sao(
                        &mut self.frame,
                        [&self.sao_src_y, &self.sao_src_u, &self.sao_src_v],
                        &self.cells,
                        &info,
                        &self.sao_comps,
                        &self.ctb_sao_l,
                        &self.ctb_sao_c,
                    );
                }
            }
        }
        if self.has_unfiltered {
            let (sx, sy) = self.frame.chroma_subsampling();
            let cw_cell = 4 / sx;
            let ch_cell = 4 / sy;
            let pw = self.frame.u.w;
            let ph = self.frame.u.h;
            for (i, c) in self.cells.iter().enumerate() {
                if !c.pcm && !c.lossless {
                    continue;
                }
                if c.pcm && !pcm_disable && !c.lossless {
                    continue;
                }
                let cx = (i % self.cell_w) * 4;
                let cy = (i / self.cell_w) * 4;
                for dy in 0..4 {
                    for dx in 0..4 {
                        let (x, y) = (cx + dx, cy + dy);
                        if x < self.pic_w && y < self.pic_h {
                            self.frame.y.data[y * self.pic_w + x] =
                                self.unfiltered_y[y * self.pic_w + x];
                        }
                    }
                }
                for dy in 0..ch_cell {
                    for dx in 0..cw_cell {
                        let (x, y) = (cx / sx + dx, cy / sy + dy);
                        if x < pw && y < ph {
                            self.frame.u.data[y * pw + x] = self.unfiltered_u[y * pw + x];
                            self.frame.v.data[y * pw + x] = self.unfiltered_v[y * pw + x];
                        }
                    }
                }
            }
        }
        // Export per-16x16-block QP map (averaging the 4x4 cell grid already maintained for deblocking).
        let cols = self.pic_w.div_ceil(16);
        let rows = self.pic_h.div_ceil(16);
        let cell_h = self.cells.len() / self.cell_w.max(1);
        self.qps_scratch.clear();
        for by in 0..rows {
            for bx in 0..cols {
                let (mut sum, mut n) = (0i64, 0i64);
                for dy in 0..4 {
                    let cy = by * 4 + dy;
                    if cy >= cell_h {
                        break;
                    }
                    for dx in 0..4 {
                        let cx = bx * 4 + dx;
                        if cx >= self.cell_w {
                            break;
                        }
                        sum += i64::from(self.cells[cy * self.cell_w + cx].qp);
                        n += 1;
                    }
                }
                self.qps_scratch.push(if n > 0 {
                    ((sum + n / 2) / n) as i32
                } else {
                    self.slice_qp
                });
            }
        }
        self.frame.block_qp = rpv_core::BlockQpMap::from_h26x_qps(
            rpv_core::video_metadata::CleanupCodec::Hevc,
            cols as u32,
            rows as u32,
            &self.qps_scratch,
        )
        .map(std::sync::Arc::new);
    }

    #[inline(always)]
    fn cell(&self, x: usize, y: usize) -> &Cell {
        let ry = (y / 4) - self.cell_y_off;
        &self.cells[ry * self.cell_w + x / 4]
    }

    #[inline(always)]
    fn try_cell(&self, x: usize, y: usize) -> Option<&Cell> {
        let ry = (y / 4).checked_sub(self.cell_y_off)?;
        self.cells.get(ry * self.cell_w + x / 4)
    }

    #[inline(always)]
    fn cell_mut_xy(&mut self, cx: usize, cy: usize) -> Option<&mut Cell> {
        let ry = cy.checked_sub(self.cell_y_off)?;
        self.cells.get_mut(ry * self.cell_w + cx)
    }

    fn mark_pu(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        depth: u8,
        dir: u8,
        intra: bool,
        mv: MvField,
    ) {
        self.next_pu += 1;
        let pu = self.next_pu;
        let ref_poc = [
            if mv.pred & 1 != 0 {
                self.poc_of(0, mv.ref_idx[0])
            } else {
                i32::MIN
            },
            if mv.pred & 2 != 0 {
                self.poc_of(1, mv.ref_idx[1])
            } else {
                i32::MIN
            },
        ];
        let ref_long = [
            mv.pred & 1 != 0
                && self
                    .list0
                    .get(mv.ref_idx[0] as usize)
                    .is_some_and(|r| r.long),
            mv.pred & 2 != 0
                && self
                    .list1
                    .get(mv.ref_idx[1] as usize)
                    .is_some_and(|r| r.long),
        ];
        let b_slice = self.slice_type == 0;
        if self.tq_flag {
            self.has_unfiltered = true;
        }
        for yy in (y / 4)..((y + h).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            let mv_rel = yy - self.frame.mv_y_off;
            for xx in (x / 4)..((x + w).div_ceil(4)) {
                let c = &mut self.cells[cy_rel * self.cell_w + xx];
                c.depth = depth;
                c.intra = intra;
                c.parsed = true;
                c.dir = dir;
                c.pu = pu;
                c.lossless = self.tq_flag;
                c.decoded = false;
                c.skip = self.cu_skip;
                c.mv = mv;
                c.ref_poc = ref_poc;
                c.b_slice = b_slice;
                let at = mv_rel * self.frame.mv_w + xx;
                self.frame.mv[at] = mv;
                self.frame.mv_ref_poc[at] = ref_poc;
                self.frame.mv_ref_long[at] = ref_long;
            }
        }
    }

    fn mark_tu(&mut self, x: usize, y: usize, w: usize, h: usize) -> u32 {
        self.next_tu += 1;
        let tu = self.next_tu;
        for yy in (y / 4)..((y + h).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            for xx in (x / 4)..((x + w).div_ceil(4)) {
                self.cells[cy_rel * self.cell_w + xx].tu = tu;
            }
        }
        tu
    }

    fn mark_cbf(&mut self, x: usize, y: usize, w: usize, h: usize, chroma: bool, on: bool) {
        for yy in (y / 4)..((y + h).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            for xx in (x / 4)..((x + w).div_ceil(4)) {
                let c = &mut self.cells[cy_rel * self.cell_w + xx];
                if chroma {
                    c.cbf_c = on;
                } else {
                    c.cbf_l = on;
                }
            }
        }
    }

    fn mark_decoded(&mut self, x: usize, y: usize, w: usize, h: usize) {
        for yy in (y / 4)..((y + h).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            for xx in (x / 4)..((x + w).div_ceil(4)) {
                let c = &mut self.cells[cy_rel * self.cell_w + xx];
                c.decoded = true;
                c.qp = self.slice_qp;
                self.last_cu_qp = self.slice_qp;
            }
        }
    }

    fn decoded_at(&self, x: usize, y: usize) -> bool {
        x < self.pic_w && y < self.pic_h && self.try_cell(x, y).is_some_and(|c| c.decoded)
    }

    /// A neighbour CTB from a previous slice segment is still in the same
    /// slice when that slice continues through a dependent segment; HM compares
    /// the independent-slice start (TComDataCU::CUIsFromSameSliceAndTile).
    fn same_slice_at(&self, x: usize, y: usize) -> bool {
        let ctu = (y / self.ctu) * self.ctu_w + x / self.ctu;
        self.ctb_slice_start.get(ctu).copied() == Some(self.slice_cur_start as u32)
    }

    fn split_ctx(&self, x: usize, y: usize, depth: u32) -> usize {
        let tile = self.tile_at(x, y);
        let left = x > 0
            && self.tile_at(x - 1, y) == tile
            && self.same_slice_at(x - 1, y)
            && self.cell(x - 1, y).depth as u32 > depth;
        let above = y > 0
            && self.tile_at(x, y - 1) == tile
            && self.same_slice_at(x, y - 1)
            && self.cell(x, y - 1).depth as u32 > depth;
        cabac::SPLIT + usize::from(left) + usize::from(above)
    }

    fn decode_cu(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        depth: u32,
    ) -> Result<()> {
        let size = self.ctu >> depth;
        if self.pps.data.flags.cu_qp_delta_enabled_flag() != 0 {
            // The first coding unit of a CTU always starts a quantization
            // group. Its reference QP is the previous CTB's QP only when that
            // CTB belongs to the same slice, tile and wavefront row; otherwise
            // the slice QP restarts the group (HM TComDataCU::getRefQP).
            if depth == 0 {
                let wpp = self.pps.data.flags.entropy_coding_sync_enabled_flag() != 0;
                let addr = (y / self.ctu) * self.ctu_w + x / self.ctu;
                let same = self.prev_ctb.is_some_and(|prev| {
                    self.tile_of.get(prev) == self.tile_of.get(addr)
                        && self.ctb_slice_start.get(prev) == Some(&(self.slice_cur_start as u32))
                        && (!wpp || prev / self.ctu_w == addr / self.ctu_w)
                });
                if !same {
                    self.ref_qp = self.nominal_qp;
                    self.last_cu_qp = self.nominal_qp;
                }
            }
            // Any coding unit at or above `diff_cu_qp_delta_depth` starts a
            // quantization group, even when it later splits; the delta is
            // read in the first transform block of the group that has
            // coefficients (HM sets the dQP flag in both the split and the
            // leaf branch of xDecodeCU).
            if depth <= u32::from(self.pps.data.diff_cu_qp_delta_depth) {
                self.dqp_pending = true;
                self.qg_fresh = true;
            }
        }
        self.cu_cb_adj = 0;
        self.cu_cr_adj = 0;
        self.cu_chroma_qp_adj_coded = self.slice_cu_chroma_qp
            && depth <= u32::from(self.pps.data.diff_cu_chroma_qp_offset_depth);
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "CUC x={} y={} d={} bn={} pos={}.{}",
                x,
                y,
                depth,
                cabac.bin_count(),
                cabac.byte_pos(),
                cabac.bits_pending()
            );
        }
        if debug_flag!("RPV_CTXDUMP") && x == 784 && y == 48 {
            eprint!("CTX poc={} ", self.current_poc);
            for v in &ctx.state {
                eprint!("{v:02x}");
            }
            eprintln!();
        }
        let boundary = x + size > self.pic_w || y + size > self.pic_h;
        let split = if boundary || depth >= self.max_depth {
            false
        } else {
            let c = self.split_ctx(x, y, depth);
            cabac.decode(&mut ctx.state[c]) != 0
        };
        if (split && depth < self.max_depth) || boundary {
            let half = size / 2;
            for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
                if x + dx < self.pic_w && y + dy < self.pic_h {
                    self.decode_cu(cabac, ctx, x + dx, y + dy, depth + 1)?;
                }
            }
            return Ok(());
        }
        self.decode_leaf(cabac, ctx, x, y, depth)
    }

    /// Reference QP of the quantization group that contains (x, y): the
    /// average of the left and above QG-level QPs inside the CTU, or the
    /// last coded QP at the CTU edges (8.5.3.3).
    fn quantization_reference(&self, x: usize, y: usize) -> i32 {
        let max_dqp = self.pps.data.diff_cu_qp_delta_depth as u32;
        let unit = (self.ctu >> max_dqp.min(self.ctu.trailing_zeros())).max(4);
        let ctu_x = (x / self.ctu) * self.ctu;
        let ctu_y = (y / self.ctu) * self.ctu;
        let ux = ctu_x + ((x - ctu_x) / unit) * unit;
        let uy = ctu_y + ((y - ctu_y) / unit) * unit;
        let cell_qp = |px: usize, py: usize| self.cell(px, py).qp;
        // A neighbour outside the CTU only predicts the QP when it belongs
        // to the same slice segment and tile; otherwise the last coded QP is
        // used instead (HM getLastCodedQP).
        let cur_ctb = (y / self.ctu) * self.ctu_w + x / self.ctu;
        let neighbour_ok = |nx: usize, ny: usize| {
            let nb = (ny / self.ctu) * self.ctu_w + nx / self.ctu;
            self.tile_of.get(nb) == self.tile_of.get(cur_ctb)
                && self.ctb_slice_start.get(nb) == Some(&(self.slice_cur_start as u32))
        };
        let left = if ux > ctu_x && neighbour_ok(ux - 1, uy) {
            cell_qp(ux - 1, uy)
        } else {
            self.last_cu_qp
        };
        let above = if uy > ctu_y && neighbour_ok(ux, uy - 1) {
            cell_qp(ux, uy - 1)
        } else {
            self.last_cu_qp
        };
        if debug_flag!("RPV_QPDEBUG") {
            eprintln!(
                "QREF poc={} x={} y={} ux={} uy={} unit={} left={} above={} ref={}",
                self.current_poc,
                x,
                y,
                ux,
                uy,
                unit,
                left,
                above,
                (left + above + 1) >> 1
            );
        }
        (left + above + 1) >> 1
    }

    fn decode_leaf(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        depth: u32,
    ) -> Result<()> {
        let size = self.ctu >> depth;
        self.cur_cu_x = x;
        self.cur_cu_y = y;
        self.cur_cu_size = size;
        if self.pps.data.flags.cu_qp_delta_enabled_flag() != 0 {
            // A coding unit at or above `diff_cu_qp_delta_depth` starts a new
            // quantization group as well.
            let max_dqp = self.pps.data.diff_cu_qp_delta_depth as u32;
            if depth <= max_dqp {
                self.dqp_pending = true;
                self.qg_fresh = true;
            }
            if self.qg_fresh {
                let reference = self.quantization_reference(x, y);
                self.slice_qp = reference;
                self.qg_ref_qp = reference;
                self.last_cu_qp = reference;
                self.qg_fresh = false;
            }
        }
        self.tq_flag = self.pps.data.flags.transquant_bypass_enabled_flag() != 0
            && cabac.decode(&mut ctx.state[cabac::CU_TRANSQUANT_BYPASS]) != 0;
        let mut skip = false;
        if self.slice_type != 2 {
            let c = cabac::SKIP + self.skip_ctx(x, y);
            skip = cabac.decode(&mut ctx.state[c]) != 0;
        }
        self.cu_skip = skip;
        self.set_skip(x, y, size, skip);
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!("STEP x={} y={} after_skip={}", x, y, cabac.bin_count());
        }
        if skip {
            self.prediction_unit(cabac, ctx, x, y, size, size, 0, size, depth, true)?;
            self.mark_decoded(x, y, size, size);
            return Ok(());
        }
        let intra = if self.slice_type == 2 {
            true
        } else {
            cabac.decode(&mut ctx.state[cabac::PRED_MODE]) != 0
        };
        let part = if !intra || depth == self.max_depth {
            self.decode_part_mode(cabac, ctx, size, intra)?
        } else {
            0
        };
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "STEP x={} y={} after_part={} part={}",
                x,
                y,
                cabac.bin_count(),
                part
            );
        }
        if intra && part == 0 && self.sps.data.flags.pcm_enabled_flag() != 0 {
            let min_pcm =
                1usize << (self.sps.data.log2_min_pcm_luma_coding_block_size_minus3 as u32 + 3);
            let max_pcm = min_pcm << self.sps.data.log2_diff_max_min_pcm_luma_coding_block_size;
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!(
                    "PCMTEST x={} y={} size={} min={} max={}",
                    x, y, size, min_pcm, max_pcm
                );
            }
            if size >= min_pcm && size <= max_pcm {
                let pcm = cabac.terminate() == 1;
                if debug_flag!("RPV_HVCTRACE") {
                    eprintln!(
                        "PCMTERM x={} y={} size={} pcm={} bn={}",
                        x,
                        y,
                        size,
                        pcm,
                        cabac.bin_count()
                    );
                }
                if pcm {
                    return self.read_pcm(cabac, x, y, size, depth);
                }
            }
        }
        if !intra {
            return self.decode_inter_cu(cabac, ctx, x, y, size, depth, part);
        }
        let part_nxn = part == 3;
        let parts = if part_nxn { 4 } else { 1 };
        let half = size / 2;
        let offsets: [(usize, usize); 4] = [(0, 0), (half, 0), (0, half), (half, half)];
        let mut prev = [false; 4];
        for p in 0..parts {
            prev[p] = cabac.decode(&mut ctx.state[cabac::INTRA_PRED]) != 0;
        }
        let mut dirs = [0u8; 4];
        for p in 0..parts {
            dirs[p] = self.decode_intra_dir(cabac, x + offsets[p].0, y + offsets[p].1, prev[p])?;
            if part_nxn {
                // The next PU of this CU uses this mode as its left/above MPM.
                self.mark_pu(
                    x + offsets[p].0,
                    y + offsets[p].1,
                    half,
                    half,
                    depth as u8,
                    dirs[p],
                    true,
                    MvField::intra(),
                );
            }
        }
        let luma_mode = dirs[0];
        // 4:2:0 and 4:2:2 code one chroma mode per CU. In 4:4:4 an intra NxN
        // CU codes one chroma mode per 4x4 PU, in PU order, using that PU's
        // luma mode as the DM candidate (H.265 7.3.8.5, HM decodePredInfo).
        let mut chroma_modes = [0u8; 4];
        let mut chroma_dms = [false; 4];
        (chroma_modes[0], chroma_dms[0]) = self.decode_chroma_dir(cabac, ctx, dirs[0])?;
        if part_nxn && self.frame.chroma == 3 {
            for p in 1..4 {
                (chroma_modes[p], chroma_dms[p]) = self.decode_chroma_dir(cabac, ctx, dirs[p])?;
            }
        } else {
            let m = chroma_modes[0];
            chroma_modes.fill(m);
            let d = chroma_dms[0];
            chroma_dms.fill(d);
        }
        let chroma_mode = chroma_modes[0];
        if debug_flag!("RPV_HVCTRACE") {
            eprint!(
                "HMPU x={} y={} w={} nxn={} dirs=",
                x, y, size, part_nxn as u8
            );
            for p in 0..parts {
                eprint!("{},", dirs[p]);
            }
            eprintln!(
                "c={} qp={} bn={}",
                chroma_mode,
                self.slice_qp,
                cabac.bin_count()
            );
        }
        if part_nxn {
            return self.transform_nxn(cabac, ctx, x, y, size, &dirs, &chroma_modes, &chroma_dms);
        }
        self.mark_pu(
            x,
            y,
            size,
            size,
            depth as u8,
            luma_mode,
            true,
            MvField::intra(),
        );
        self.transform_node(
            cabac,
            ctx,
            x,
            y,
            size,
            0,
            false,
            false,
            luma_mode,
            chroma_mode,
            chroma_dms[0],
            size,
            false,
            false,
        )?;
        Ok(())
    }

    fn set_skip(&mut self, x: usize, y: usize, size: usize, skip: bool) {
        for yy in (y / 4)..((y + size).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            for xx in (x / 4)..((x + size).div_ceil(4)) {
                self.cells[cy_rel * self.cell_w + xx].skip = skip;
            }
        }
    }

    fn skip_ctx(&self, x: usize, y: usize) -> usize {
        let tile = self.tile_at(x, y);
        let left = x > 0
            && self.tile_at(x - 1, y) == tile
            && self.same_slice_at(x - 1, y)
            && self.cell(x - 1, y).skip;
        let above = y > 0
            && self.tile_at(x, y - 1) == tile
            && self.same_slice_at(x, y - 1)
            && self.cell(x, y - 1).skip;
        usize::from(left) + usize::from(above)
    }

    fn decode_part_mode(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        size: usize,
        intra: bool,
    ) -> Result<u8> {
        if cabac.decode(&mut ctx.state[cabac::PART_SIZE]) != 0 {
            return Ok(0);
        }
        let log2 = size.trailing_zeros();
        let min_log2 = self.sps.data.log2_min_luma_coding_block_size_minus3 as u32 + 3;
        if log2 == min_log2 {
            if intra {
                return Ok(3);
            }
            if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 1]) != 0 {
                return Ok(1);
            }
            if log2 == 3 {
                return Ok(2);
            }
            if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 2]) != 0 {
                return Ok(2);
            }
            return Ok(3);
        }
        if self.sps.data.flags.amp_enabled_flag() == 0 {
            return Ok(if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 1]) != 0 {
                1
            } else {
                2
            });
        }
        if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 1]) != 0 {
            if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 3]) != 0 {
                return Ok(1);
            }
            return Ok(if cabac.bypass() == 1 { 5 } else { 4 });
        }
        if cabac.decode(&mut ctx.state[cabac::PART_SIZE + 3]) != 0 {
            return Ok(2);
        }
        Ok(if cabac.bypass() == 1 { 7 } else { 6 })
    }

    fn decode_inter_cu(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        size: usize,
        depth: u32,
        part: u8,
    ) -> Result<()> {
        let half = size / 2;
        let quarter = size / 4;
        let pus: Vec<(usize, usize, usize, usize, usize)> = match part {
            0 => vec![(0, 0, size, size, 0)],
            1 => vec![(0, 0, size, half, 0), (0, half, size, half, 1)],
            2 => vec![(0, 0, half, size, 0), (half, 0, half, size, 1)],
            3 => vec![
                (0, 0, half, half, 0),
                (half, 0, half, half, 1),
                (0, half, half, half, 2),
                (half, half, half, half, 3),
            ],
            4 => vec![
                (0, 0, size, quarter, 0),
                (0, quarter, size, size - quarter, 1),
            ],
            5 => vec![
                (0, 0, size, size - quarter, 0),
                (0, size - quarter, size, quarter, 1),
            ],
            6 => vec![
                (0, 0, quarter, size, 0),
                (quarter, 0, size - quarter, size, 1),
            ],
            _ => vec![
                (0, 0, size - quarter, size, 0),
                (size - quarter, 0, quarter, size, 1),
            ],
        };
        self.part_mode_last = part;
        let mut merge_2n = false;
        for &(dx, dy, w, h, idx) in &pus {
            self.prediction_unit(cabac, ctx, x + dx, y + dy, w, h, idx, size, depth, false)?;
            if part == 0 {
                merge_2n = self.last_merge;
            }
        }
        let root_cbf = if part == 0 && merge_2n {
            true
        } else {
            cabac.decode(&mut ctx.state[cabac::ROOT_CBF]) != 0
        };
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "STEP x={} y={} after_root={} root={}",
                x,
                y,
                cabac.bin_count(),
                root_cbf
            );
        }
        if root_cbf {
            self.transform_node(
                cabac, ctx, x, y, size, 0, false, false, 0, 0, false, size, false, true,
            )?;
        }
        self.mark_decoded(x, y, size, size);
        Ok(())
    }

    fn prediction_unit(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        part_idx: usize,
        cu_size: usize,
        depth: u32,
        skip: bool,
    ) -> Result<()> {
        let merge = skip || cabac.decode(&mut ctx.state[cabac::MERGE_FLAG]) != 0;
        self.last_merge = merge;
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "PUS x={} y={} w={} h={} merge={} bins={}",
                x,
                y,
                w,
                h,
                merge,
                cabac.bin_count()
            );
        }
        let mv = if merge {
            let idx = if self.max_merge > 1 {
                self.merge_index(cabac, ctx)
            } else {
                0
            };
            self.merge_candidate(x, y, w, h, part_idx, cu_size, idx)
        } else {
            self.mvp_candidate(cabac, ctx, x, y, w, h, part_idx, depth)?
        };
        self.mark_pu(x, y, w, h, depth as u8, 0, false, mv);
        self.motion_compensate(x, y, w, h, &mv)?;
        self.mark_decoded(x, y, w, h);
        Ok(())
    }

    fn merge_index(&mut self, cabac: &mut Cabac, ctx: &mut Contexts) -> usize {
        let mut i = cabac.decode(&mut ctx.state[cabac::MERGE_IDX]) as usize;
        if i != 0 {
            while i + 1 < self.max_merge as usize && cabac.bypass() == 1 {
                i += 1;
            }
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!("MERGEIDX idx={i}");
        }
        i
    }

    fn merge_candidate(
        &self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        part_idx: usize,
        cu_size: usize,
        merge_idx: usize,
    ) -> MvField {
        let mut list: Vec<MvField> = Vec::with_capacity(5);
        // With a parallel merge level above 8x8, every 8x8 CU is one merge
        // estimation region: all PUs derive from the CU origin and ignore the
        // second-PU neighbour restrictions (spec 8.5.3.1.1).
        let (pu_w, pu_h) = (w, h);
        let (x, y, w, h, part_idx) =
            if self.pps.data.log2_parallel_merge_level_minus2 > 0 && cu_size == 8 {
                ((x / 8) * 8, (y / 8) * 8, 8, 8, 0)
            } else {
                (x, y, w, h, part_idx)
            };
        let (bx, by) = (x, y);
        let positions = [
            (bx.wrapping_sub(1), by + h - 1),
            (bx + w - 1, by.wrapping_sub(1)),
            (bx + w, by.wrapping_sub(1)),
            (bx.wrapping_sub(1), by + h),
            (bx.wrapping_sub(1), by.wrapping_sub(1)),
        ];
        let a1 = self.candidate_pu(positions[0], x, y, w, h);
        let b1 = self.candidate_pu(positions[1], x, y, w, h);
        let a1_ok = a1.is_some()
            && !(part_idx == 1 && matches!(self.part_mode_last, 2 | 6 | 7))
            && !self.diff_mer(positions[0].0, positions[0].1, x, y);
        if a1_ok {
            list.push(a1.unwrap());
        }
        let b1_ok = b1.is_some()
            && !(part_idx == 1 && matches!(self.part_mode_last, 1 | 4 | 5))
            && !self.diff_mer(positions[1].0, positions[1].1, x, y);
        if b1_ok && !(a1_ok && self.same_mv(&b1.unwrap(), &list[0])) {
            let b1v = b1.unwrap();
            list.push(b1v);
        }
        let b0 = self.candidate_pu(positions[2], x, y, w, h);
        if let Some(v) = b0 {
            let ok = positions[2].0 < self.pic_w
                && !self.diff_mer(positions[2].0, positions[2].1, x, y)
                && !(b1_ok && self.same_mv(&v, &b1.unwrap()));
            if ok {
                list.push(v);
            }
        }
        let a0 = self.candidate_pu(positions[3], x, y, w, h);
        if let Some(v) = a0 {
            let ok = positions[3].1 < self.pic_h
                && !self.diff_mer(positions[3].0, positions[3].1, x, y)
                && !(a1_ok && self.same_mv(&v, &a1.unwrap()));
            if ok {
                list.push(v);
            }
        }
        let b2 = self.candidate_pu(positions[4], x, y, w, h);
        if let Some(v) = b2 {
            let ok = !self.diff_mer(positions[4].0, positions[4].1, x, y)
                && !(a1_ok && self.same_mv(&v, &a1.unwrap()))
                && !(b1_ok && self.same_mv(&v, &b1.unwrap()))
                && list.len() != 4;
            if ok {
                list.push(v);
            }
        }
        if self.temporal_mvp && (list.len() as u32) < self.max_merge {
            let m0 = self.list0.first().copied();
            let m1 = if self.slice_type == 0 {
                self.list1.first().copied()
            } else {
                None
            };
            let a0 = m0.and_then(|r| self.temporal_mv(x, y, w, h, 0, r).map(|mv| (0, mv)));
            let a1 = m1.and_then(|r| self.temporal_mv(x, y, w, h, 1, r).map(|mv| (1, mv)));
            if a0.is_some() || a1.is_some() {
                let mut cand = MvField {
                    pred: 0,
                    ref_idx: [0, 0],
                    mv: [(0, 0); 2],
                };
                if let Some((l, mv)) = a0 {
                    cand.pred |= 1 << l;
                    cand.mv[l] = mv;
                }
                if let Some((l, mv)) = a1 {
                    cand.pred |= 1 << l;
                    cand.mv[l] = mv;
                }
                list.push(cand);
            }
        }
        let orig = list.len();
        if self.slice_type == 0 && orig > 1 && (list.len() as u32) < self.max_merge {
            const PAIRS: [(usize, usize); 12] = [
                (0, 1),
                (1, 0),
                (0, 2),
                (2, 0),
                (1, 2),
                (2, 1),
                (0, 3),
                (3, 0),
                (1, 3),
                (3, 1),
                (2, 3),
                (3, 2),
            ];
            let mut ci = 0;
            while (list.len() as u32) < self.max_merge && ci < orig * (orig - 1) && ci < PAIRS.len()
            {
                let (i0, i1) = PAIRS[ci];
                let l0 = list.get(i0).copied();
                let l1 = list.get(i1).copied();
                if let (Some(l0), Some(l1)) = (l0, l1)
                    && l0.pred & 1 != 0
                    && l1.pred & 2 != 0
                {
                    let p0 = self.poc_of(0, l0.ref_idx[0]);
                    let p1 = self.poc_of(1, l1.ref_idx[1]);
                    if p0 != p1 || l0.mv[0] != l1.mv[1] {
                        list.push(MvField {
                            pred: 3,
                            ref_idx: [l0.ref_idx[0], l1.ref_idx[1]],
                            mv: [l0.mv[0], l1.mv[1]],
                        });
                    }
                }
                ci += 1;
            }
        }
        let nb_refs = if self.slice_type == 1 {
            self.num_ref_l0.max(1)
        } else {
            self.num_ref_l0.min(self.num_ref_l1).max(1)
        };
        let mut zero = 0usize;
        while (list.len() as u32) < self.max_merge {
            let r = if zero < nb_refs { zero } else { 0 } as i8;
            list.push(MvField {
                pred: if self.slice_type == 0 { 3 } else { 1 },
                ref_idx: [r, r],
                mv: [(0, 0); 2],
            });
            zero += 1;
        }
        let mut out = list.get(merge_idx).copied().unwrap_or(MvField::intra());
        if self.slice_type == 0 && out.pred == 3 && pu_w + pu_h == 12 {
            out.pred = 1;
        }
        // Zero and combined candidates fill both reference indices; a stored
        // block only has a reference index in the lists its direction uses.
        if out.pred & 1 == 0 {
            out.ref_idx[0] = -1;
        }
        if out.pred & 2 == 0 {
            out.ref_idx[1] = -1;
        }
        out
    }

    fn candidate_pu(
        &self,
        pos: (usize, usize),
        x: usize,
        y: usize,
        _w: usize,
        _h: usize,
    ) -> Option<MvField> {
        let (nx, ny) = pos;
        if nx >= self.pic_w || ny >= self.pic_h {
            return None;
        }
        if self.tile_at(nx, ny) != self.tile_at(x, y) || !self.same_slice_at(nx, ny) {
            return None;
        }
        let Some(c) = self.try_cell(nx, ny) else {
            return None;
        };
        if c.decoded && !c.intra {
            Some(c.mv)
        } else {
            None
        }
    }

    fn same_mv(&self, a: &MvField, b: &MvField) -> bool {
        a.pred == b.pred
            && match a.pred {
                1 => a.ref_idx[0] == b.ref_idx[0] && a.mv[0] == b.mv[0],
                2 => a.ref_idx[1] == b.ref_idx[1] && a.mv[1] == b.mv[1],
                3 => a.ref_idx == b.ref_idx && a.mv[0] == b.mv[0] && a.mv[1] == b.mv[1],
                _ => false,
            }
    }

    fn diff_mer(&self, xn: usize, yn: usize, xp: usize, yp: usize) -> bool {
        let p = self.pps.data.log2_parallel_merge_level_minus2 as u32 + 2;
        (xn >> p) == (xp >> p) && (yn >> p) == (yp >> p)
    }

    fn poc_of(&self, list: usize, idx: i8) -> i32 {
        let l = if list == 0 { &self.list0 } else { &self.list1 };
        l.get(idx as usize).map_or(i32::MIN, |r| r.poc)
    }

    fn temporal_mv(
        &self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        x_list: usize,
        current: RefEntry,
    ) -> Option<(i16, i16)> {
        let col = self.collocated?;
        let pic = self.refs[usize::from(col.slot)].as_ref()?;
        let frame = &pic.frame;
        // The collocated position is checked against the coded picture, not
        // the conformance-window rectangle: the window only crops the output.
        let cw = frame.y.w;
        let ch = frame.y.h;
        // Spec 8.5.3.2.8: the collocated position is the bottom-right sample
        // of the PU, or the PU centre when it leaves the CTB. HM also retries
        // the PU centre when that collocated block is not inter-coded.
        let mut bx = x + w;
        let mut by = y + h;
        let same_ctb = (y / self.ctu) == (by / self.ctu);
        if !(same_ctb && by < ch && bx < cw) {
            bx = x + w / 2;
            by = y + h / 2;
        }
        bx &= !15;
        by &= !15;
        if bx >= cw || by >= ch {
            return None;
        }
        // The centre fallback is also reduced to the 16x16 collocated grid
        // (spec 8.5.3.2.8); using the unrounded centre picks a different
        // motion vector inside the same block only by luck.
        let center = (((x + w / 2) >> 4) << 4, ((y + h / 2) >> 4) << 4);
        self.temporal_at(frame, col.poc, (bx, by), x_list, current)
            .or_else(|| self.temporal_at(frame, col.poc, center, x_list, current))
    }

    fn temporal_at(
        &self,
        frame: &Frame,
        col_poc: i32,
        pos: (usize, usize),
        x_list: usize,
        current: RefEntry,
    ) -> Option<(i16, i16)> {
        let (bx, by) = pos;
        let idx = (by / 4) * frame.mv_w + bx / 4;
        let temp = *frame.mv.get(idx)?;
        if temp.pred == 0 {
            return None;
        }
        let low_delay = !self
            .list0
            .iter()
            .chain(self.list1.iter())
            .any(|r| r.poc > self.current_poc);
        let mut list_col = if temp.pred & 1 == 0 {
            1usize
        } else if temp.pred == 1 {
            0usize
        } else if low_delay {
            x_list
        } else if self.collocated_from_l0 {
            1
        } else {
            0
        };
        // A stored unit only has a reference index in the lists it uses; fall
        // back to the other list like xGetColMVP does.
        if temp.ref_idx[list_col] < 0 {
            list_col ^= 1;
        }
        let col_idx = temp.ref_idx[list_col];
        if col_idx < 0 {
            return None;
        }
        let col_ref_poc = *frame.mv_ref_poc.get(idx)?.get(list_col)?;
        if col_ref_poc == i32::MIN {
            return None;
        }
        if frame.mv_ref_long[idx][list_col] != current.long {
            return None;
        }
        let col_diff = col_poc - col_ref_poc;
        let cur_diff = self.current_poc - current.poc;
        let src = temp.mv[list_col];
        if current.long || col_diff == cur_diff || col_diff == 0 {
            return Some(src);
        }
        Some(scale_mv(src, col_diff, cur_diff))
    }

    fn mvp_candidate(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        part_idx: usize,
        depth: u32,
    ) -> Result<MvField> {
        let inter = if self.slice_type == 0 {
            self.inter_pred_idc(cabac, ctx, w, h, depth)
        } else {
            0
        };
        let mut out = MvField {
            pred: 0,
            ref_idx: [-1, -1],
            mv: [(0, 0); 2],
        };
        if inter != 1 {
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!(
                    "MVS x={} y={} inter={} bins={}",
                    x,
                    y,
                    inter,
                    cabac.bin_count()
                );
            }
            let ref_idx = self.ref_idx_lx(cabac, ctx, self.num_ref_l0) as i8;
            let mvd = self.mvd_coding(cabac, ctx);
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!(
                    "MVD x={} y={} mvd={:?} bins={}",
                    x,
                    y,
                    mvd,
                    cabac.bin_count()
                );
            }
            let flag = cabac.decode(&mut ctx.state[cabac::MVP_IDX]) as usize;
            let base = self.amvp(x, y, w, h, part_idx, 0, ref_idx, flag);
            out.pred |= 1;
            out.ref_idx[0] = ref_idx;
            out.mv[0] = (base.0.wrapping_add(mvd.0), base.1.wrapping_add(mvd.1));
        }
        if inter != 0 {
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!("MVS1 x={} y={} bins={}", x, y, cabac.bin_count());
            }
            let ref_idx = self.ref_idx_lx(cabac, ctx, self.num_ref_l1) as i8;
            let mvd = if self.slice_type == 0 && self.mvd_l1_zero && inter == 2 {
                (0, 0)
            } else {
                self.mvd_coding(cabac, ctx)
            };
            let flag = cabac.decode(&mut ctx.state[cabac::MVP_IDX]) as usize;
            let base = self.amvp(x, y, w, h, part_idx, 1, ref_idx, flag);
            out.pred |= 2;
            out.ref_idx[1] = ref_idx;
            out.mv[1] = (base.0.wrapping_add(mvd.0), base.1.wrapping_add(mvd.1));
        }
        Ok(out)
    }

    fn inter_pred_idc(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        w: usize,
        h: usize,
        depth: u32,
    ) -> u8 {
        if w + h == 12 {
            return if cabac.decode(&mut ctx.state[cabac::INTER_DIR + 4]) == 0 {
                0
            } else {
                1
            };
        }
        if cabac.decode(&mut ctx.state[cabac::INTER_DIR + depth as usize]) != 0 {
            return 2;
        }
        if cabac.decode(&mut ctx.state[cabac::INTER_DIR + 4]) == 0 {
            0
        } else {
            1
        }
    }

    fn ref_idx_lx(&mut self, cabac: &mut Cabac, ctx: &mut Contexts, count: usize) -> usize {
        if count <= 1 {
            return 0;
        }
        let max = count - 1;
        let max_ctx = max.min(2);
        let mut i = 0;
        while i < max_ctx && cabac.decode(&mut ctx.state[cabac::REF_PIC + i]) == 1 {
            i += 1;
        }
        if i == 2 {
            while i < max && cabac.bypass() == 1 {
                i += 1;
            }
        }
        i
    }

    fn mvd_coding(&mut self, cabac: &mut Cabac, ctx: &mut Contexts) -> (i16, i16) {
        let mut x = cabac.decode(&mut ctx.state[cabac::MVD]);
        let mut y = cabac.decode(&mut ctx.state[cabac::MVD]);
        if x != 0 {
            x += cabac.decode(&mut ctx.state[cabac::MVD + 1]);
        }
        if y != 0 {
            y += cabac.decode(&mut ctx.state[cabac::MVD + 1]);
        }
        let dx = match x {
            0 => 0,
            1 => {
                if cabac.bypass() == 1 {
                    -1
                } else {
                    1
                }
            }
            _ => mvd_decode(cabac),
        };
        let dy = match y {
            0 => 0,
            1 => {
                if cabac.bypass() == 1 {
                    -1
                } else {
                    1
                }
            }
            _ => mvd_decode(cabac),
        };
        (dx as i16, dy as i16)
    }

    fn amvp(
        &self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        _part_idx: usize,
        lx: usize,
        ref_idx: i8,
        flag: usize,
    ) -> (i16, i16) {
        let cur = if lx == 0 {
            self.list0.get(ref_idx as usize)
        } else {
            self.list1.get(ref_idx as usize)
        };
        let Some(cur) = cur.copied() else {
            return (0, 0);
        };
        let a0 = self.amvp_neighbor(x.wrapping_sub(1), y + h, x, y, w, h);
        let a1 = self.amvp_neighbor(x.wrapping_sub(1), y + h - 1, x, y, w, h);
        let b0 = self.amvp_neighbor(x + w, y.wrapping_sub(1), x, y, w, h);
        let b1 = self.amvp_neighbor(x + w - 1, y.wrapping_sub(1), x, y, w, h);
        let b2 = self.amvp_neighbor(x.wrapping_sub(1), y.wrapping_sub(1), x, y, w, h);
        let mut cands: Vec<(i16, i16)> = Vec::new();
        let scaled = a0.is_some() || a1.is_some();
        for n in [a0, a1].into_iter().flatten() {
            if cands.is_empty() {
                if let Some(mv) = self.match_mv(&n, lx, cur) {
                    cands.push(mv);
                } else if let Some(mv) = self.match_mv(&n, 1 - lx, cur) {
                    cands.push(mv);
                }
            }
        }
        if cands.is_empty() {
            for n in [a0, a1].into_iter().flatten() {
                if cands.is_empty() {
                    if let Some(mv) = self.match_mv_lt(&n, lx, cur) {
                        cands.push(mv);
                    } else if let Some(mv) = self.match_mv_lt(&n, 1 - lx, cur) {
                        cands.push(mv);
                    }
                }
            }
        }
        let mut best_b = None;
        for n in [b0, b1, b2].into_iter().flatten() {
            if best_b.is_none() {
                if let Some(mv) = self.match_mv(&n, lx, cur) {
                    best_b = Some(mv);
                } else if let Some(mv) = self.match_mv(&n, 1 - lx, cur) {
                    best_b = Some(mv);
                }
            }
        }
        if !scaled {
            if let Some(mv) = best_b {
                cands = vec![mv];
            }
            for n in [b0, b1, b2].into_iter().flatten() {
                if cands.len() >= 2 {
                    break;
                }
                let mv = self
                    .match_mv_lt(&n, lx, cur)
                    .or_else(|| self.match_mv_lt(&n, 1 - lx, cur));
                if let Some(mv) = mv {
                    if cands.first() != Some(&mv) {
                        cands.push(mv);
                    }
                    break;
                }
            }
        } else if let Some(mv) = best_b
            && cands.len() < 2
            && !cands.contains(&mv)
        {
            cands.push(mv);
        }
        // H.265 8.5.3.2.3: two identical spatial candidates collapse to one,
        // so mvp_lx_flag = 1 selects the temporal candidate instead.
        if cands.len() == 2 && cands[0] == cands[1] {
            cands.truncate(1);
        }
        if cands.len() < 2
            && self.temporal_mvp
            && flag == cands.len()
            && let Some(mv) = self.temporal_mv(x, y, w, h, lx, cur)
        {
            cands.push(mv);
        }
        let base = cands.get(flag).copied().unwrap_or((0, 0));
        if debug_flag!("RPV_AMVPDBG") {
            eprintln!(
                "AMVP poc={} col={:?} x={} y={} lx={} ref={} flag={} a0={:?} a1={:?} b0={:?} b1={:?} b2={:?} cands={:?} base={:?}",
                self.current_poc,
                self.collocated.map(|c| c.poc),
                x,
                y,
                lx,
                ref_idx,
                flag,
                a0.as_ref().map(|n| n.mv),
                a1.as_ref().map(|n| n.mv),
                b0.as_ref().map(|n| n.mv),
                b1.as_ref().map(|n| n.mv),
                b2.as_ref().map(|n| n.mv),
                cands,
                base
            );
        }
        base
    }

    fn amvp_neighbor(
        &self,
        nx: usize,
        ny: usize,
        x: usize,
        y: usize,
        _w: usize,
        _h: usize,
    ) -> Option<MvField> {
        if nx >= self.pic_w || ny >= self.pic_h {
            return None;
        }
        if self.tile_at(nx, ny) != self.tile_at(x, y) || !self.same_slice_at(nx, ny) {
            return None;
        }
        let Some(c) = self.try_cell(nx, ny) else {
            return None;
        };
        if c.decoded && !c.intra {
            Some(c.mv)
        } else {
            None
        }
    }

    fn match_mv(&self, n: &MvField, l: usize, cur: RefEntry) -> Option<(i16, i16)> {
        if n.pred & (1 << l) == 0 {
            return None;
        }
        let idx = n.ref_idx[l];
        let poc = self.frame.ref_lists[l].get(idx as usize)?.0;
        (poc == cur.poc).then_some(n.mv[l])
    }

    fn match_mv_lt(&self, n: &MvField, l: usize, cur: RefEntry) -> Option<(i16, i16)> {
        if n.pred & (1 << l) == 0 {
            return None;
        }
        let idx = n.ref_idx[l];
        let (poc, long) = *self.frame.ref_lists[l].get(idx as usize)?;
        if long != cur.long {
            return None;
        }
        if cur.long {
            Some(n.mv[l])
        } else {
            let td = self.current_poc - poc;
            let tb = self.current_poc - cur.poc;
            if td == 0 {
                Some(n.mv[l])
            } else {
                Some(scale_mv(n.mv[l], td, tb))
            }
        }
    }

    /// Intra NxN CU: four 4x4 PUs, each with its own luma mode and transform
    /// block, while chroma is a single 4x4 block shared by the CU.
    fn transform_nxn(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        size: usize,
        dirs: &[u8; 4],
        chroma_modes: &[u8; 4],
        chroma_dms: &[bool; 4],
    ) -> Result<()> {
        // The CU's chroma CBF flags are coded once, at the CU root, before the
        // luma tree. 4:2:2 also codes the second half of each chroma component
        // when the root is 8x8 (H.265 7.3.8.8, FFmpeg hls_transform_tree).
        let mut cb = false;
        let mut cr = false;
        let mut cb1 = false;
        let mut cr1 = false;
        if size >= 8 {
            let c = cabac::CBF + 5;
            let second = self.frame.chroma == 2 && size == 8;
            cb = cabac.decode(&mut ctx.state[c]) != 0;
            if second {
                cb1 = cabac.decode(&mut ctx.state[c]) != 0;
            }
            cr = cabac.decode(&mut ctx.state[c]) != 0;
            if second {
                cr1 = cabac.decode(&mut ctx.state[c]) != 0;
            }
        }
        let chroma_any = cb || cr || cb1 || cr1;
        // HM propagates the CBF of both 4:2:2 chroma sub-TUs to all four 4x4
        // luma children (TComDataCU::bitwiseOrCbfPartRange), so a child whose
        // luma has coefficients still codes the chroma QP adjustment when only
        // the lower chroma half has residual.
        let (child_cb, child_cr) = if self.frame.chroma == 2 {
            (cb || cb1, cr || cr1)
        } else {
            (cb, cr)
        };
        let half = size / 2;
        let offsets: [(usize, usize); 4] = [(0, 0), (half, 0), (0, half), (half, half)];
        for p in 0..4 {
            self.transform_node(
                cabac,
                ctx,
                x + offsets[p].0,
                y + offsets[p].1,
                half,
                1,
                child_cb,
                child_cr,
                dirs[p],
                chroma_modes[p],
                chroma_dms[p],
                size,
                true,
                false,
            )?;
        }
        // In 4:2:0 and 4:2:2 the CU's single chroma block is coded after the
        // four luma PUs. In 4:4:4 each 4x4 PU owns its own chroma block and
        // the recursive transform node already reconstructed it.
        if size == 8 && self.frame.chroma != 3 {
            let (cw, ch) = self.chroma_dims(size);
            if chroma_any {
                self.chroma_coeffs(
                    cabac,
                    ctx,
                    x,
                    y,
                    cw,
                    ch,
                    chroma_modes[0],
                    cb,
                    cr,
                    cb1,
                    cr1,
                    false,
                    false,
                )?;
            } else {
                self.reconstruct_chroma(
                    x,
                    y,
                    cw,
                    ch,
                    chroma_modes[0],
                    false,
                    false,
                    0,
                    false,
                    false,
                    [0; 2],
                    [0; 2],
                )?;
            }
        }
        Ok(())
    }

    fn decode_intra_dir(
        &mut self,
        cabac: &mut Cabac,
        x: usize,
        y: usize,
        prev: bool,
    ) -> Result<u8> {
        let tile = self.tile_at(x, y);
        // HM getPULeft/getPUAbove enforce the slice and tile restrictions; the
        // above candidate is planar at the CTB boundary (spec 8.4.2).
        let left = if x > 0 && self.tile_at(x - 1, y) == tile && self.same_slice_at(x - 1, y) {
            let c = self.cell(x - 1, y);
            if c.parsed && c.intra { c.dir } else { 1 }
        } else {
            1
        };
        let above = if y > 0
            && !y.is_multiple_of(self.ctu)
            && self.tile_at(x, y - 1) == tile
            && self.same_slice_at(x, y - 1)
        {
            let c = self.cell(x, y - 1);
            if c.parsed && c.intra { c.dir } else { 1 }
        } else {
            1
        };
        let preds = if left == above {
            if left > 1 {
                [
                    left,
                    ((u16::from(left) + 29) % 32) as u8 + 2,
                    ((u16::from(left) + 31) % 32) as u8 + 2,
                ]
            } else {
                [0, 1, 26]
            }
        } else {
            let third = if left != 0 && above != 0 {
                0
            } else if u16::from(left) + u16::from(above) < 2 {
                26
            } else {
                1
            };
            [left, above, third]
        };
        if debug_flag!("RPV_HVCTRACE") && x == 156 && y == 136 {
            eprintln!(
                "MPMDBG x={} y={} left={} above={} preds={:?} prev={}",
                x, y, left, above, preds, prev
            );
        }
        let mode = if prev {
            let mut s = cabac.bypass();
            if s == 1 {
                s = cabac.bypass() + 1;
            }
            preds[s as usize]
        } else {
            let mut m = cabac.bins(5) as u8;
            let mut sorted = preds;
            sorted.sort_unstable();
            for p in sorted {
                if m >= p {
                    m += 1;
                }
            }
            m
        };
        if mode > 34 {
            return Err(Error::Invalid("HEVC intra mode out of range".into()));
        }
        Ok(mode)
    }

    fn decode_chroma_dir(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        luma: u8,
    ) -> Result<(u8, bool)> {
        let dm = cabac.decode(&mut ctx.state[cabac::CHROMA_PRED]) == 0;
        let mode = if dm {
            // DM_CHROMA_IDX: derived from the luma mode of the PU.
            luma
        } else {
            let idx = cabac.bins(2) as usize;
            let mut allowed = [0u8, 26, 10, 1, 34];
            for a in allowed.iter_mut().take(4) {
                if *a == luma {
                    *a = 34;
                    break;
                }
            }
            allowed[idx]
        };
        Ok((self.chroma_mode_map(mode), dm))
    }

    /// Cross-component prediction (spec 8.6.6, 4:4:4 only): the flags are
    /// read before each chroma component's residual and scale the luma
    /// residual that is added when the chroma CBF is zero.
    fn cross_component_scale(&mut self, cabac: &mut Cabac, ctx: &mut Contexts, idx: usize) -> i32 {
        let base = cabac::CROSS_COMPONENT + 4 * idx;
        let mut v = 0usize;
        while v < 4 && cabac.decode(&mut ctx.state[base + v]) != 0 {
            v += 1;
        }
        if v == 0 {
            return 0;
        }
        let neg = cabac.decode(&mut ctx.state[cabac::CROSS_COMPONENT + 8 + idx]) != 0;
        let mag = 1i32 << (v - 1);
        if neg { -mag } else { mag }
    }

    /// 4:2:2 chroma prediction uses the remapped angle table from the RExt
    /// range extension (HM g_chroma422IntraAngleMappingTable). The coded mode
    /// is stored remapped, so prediction and coefficient scans agree.
    fn chroma_mode_map(&self, mode: u8) -> u8 {
        const MAP: [u8; 35] = [
            0, 1, 2, 2, 2, 2, 3, 5, 7, 8, 10, 12, 13, 15, 17, 18, 19, 20, 21, 22, 23, 23, 24, 24,
            25, 25, 26, 27, 27, 28, 28, 29, 29, 30, 31,
        ];
        if self.frame.chroma == 2 {
            MAP[mode as usize]
        } else {
            mode
        }
    }

    fn tr_min_log2(&self, cu_size: usize, part_nxn: bool, inter: bool) -> u32 {
        let min_tr = self.sps.data.log2_min_luma_transform_block_size_minus2 as u32 + 2;
        let max_tr = min_tr + self.sps.data.log2_diff_max_min_luma_transform_block_size as u32;
        let log2_cu = cu_size.trailing_zeros();
        let hier = (if inter {
            self.sps.data.max_transform_hierarchy_depth_inter
        } else {
            self.sps.data.max_transform_hierarchy_depth_intra
        }) as i32
            + 1;
        // H.265 7.3.8.8: an inter CU whose partition is not 2Nx2N consumes one
        // level of the transform hierarchy even when the SPS allows no
        // hierarchy, so its smallest TU is one size below the CU.
        let inter_split = inter && hier == 1 && self.part_mode_last != 0;
        let split = (part_nxn || inter_split) as i32;
        let candidate = log2_cu as i32 - (hier - 1 + split);
        if (log2_cu as i32) < (min_tr as i32 + hier - 1 + split) {
            min_tr
        } else {
            (candidate.max(min_tr as i32) as u32).min(max_tr)
        }
    }

    fn chroma_dims(&self, size: usize) -> (usize, usize) {
        match self.frame.chroma {
            1 => (size / 2, size / 2),
            2 => (size / 2, size),
            _ => (size, size),
        }
    }

    fn transform_node(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        size: usize,
        tr_depth: u32,
        parent_cb: bool,
        parent_cr: bool,
        luma_mode: u8,
        chroma_mode: u8,
        chroma_dm: bool,
        cu_size: usize,
        part_nxn: bool,
        inter: bool,
    ) -> Result<()> {
        let min_tr = self.sps.data.log2_min_luma_transform_block_size_minus2 as u32 + 2;
        let max_tr = min_tr + self.sps.data.log2_diff_max_min_luma_transform_block_size as u32;
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "TRN x={} y={} size={} trd={} bn={} cu={} partnxn={}",
                x,
                y,
                size,
                tr_depth,
                cabac.bin_count(),
                cu_size,
                part_nxn
            );
        }
        let cu_min = self.tr_min_log2(cu_size, part_nxn, inter);
        let log2 = size.trailing_zeros();
        let inter_split = inter
            && self.sps.data.max_transform_hierarchy_depth_inter == 0
            && self.part_mode_last != 0
            && tr_depth == 0;
        let subdiv = if (part_nxn && tr_depth == 0) || inter_split || log2 > max_tr {
            true
        } else if log2 == min_tr || log2 == cu_min {
            false
        } else {
            let c = cabac::TRANS_SUBDIV + (5 - log2) as usize;
            cabac.decode(&mut ctx.state[c]) != 0
        };
        let mut cb = false;
        let mut cr = false;
        // 4:2:2 chroma is 4x8 for a luma 8x8 node: each component codes a
        // second CBF flag for the lower half (H.265 7.3.8.8, FFmpeg
        // hls_transform_tree). The second flag only exists at the node that
        // owns the smallest chroma block.
        let mut cb1 = false;
        let mut cr1 = false;
        // H.265 7.3.8.8: chroma CBF flags are coded when log2TrafoSize > 2,
        // and also at every node in 4:4:4, where chroma follows the luma
        // transform split down to 4x4 (FFmpeg hls_transform_tree).
        let parse_chroma_cbf = size >= 8 || self.frame.chroma == 3;
        if parse_chroma_cbf && (tr_depth == 0 || parent_cb || parent_cr) {
            let c = cabac::CBF + 5 + tr_depth as usize;
            let second = self.frame.chroma == 2 && (!subdiv || size == 8);
            if tr_depth == 0 || parent_cb {
                cb = cabac.decode(&mut ctx.state[c]) != 0;
                if second {
                    cb1 = cabac.decode(&mut ctx.state[c]) != 0;
                }
            }
            if tr_depth == 0 || parent_cr {
                cr = cabac.decode(&mut ctx.state[c]) != 0;
                if second {
                    cr1 = cabac.decode(&mut ctx.state[c]) != 0;
                }
            }
        }
        let pass_cb = if parse_chroma_cbf { cb } else { parent_cb };
        let pass_cr = if parse_chroma_cbf { cr } else { parent_cr };
        let chroma_any = cb || cr || cb1 || cr1;
        // In 4:2:0 and 4:2:2 a luma 8x8 transform node owns the smallest
        // chroma block; in 4:4:4 chroma follows the luma split down to 4x4.
        if subdiv && size == 8 && self.frame.chroma != 3 {
            let half = 4;
            // HM propagates the chroma CBF of both 4:2:2 vertical sub-TUs to
            // every 4x4 luma child (TComDataCU::bitwiseOrCbfPartRange), so a
            // child with no luma coefficients still codes the chroma QP
            // adjustment when either half has chroma residuals. Passing the
            // first half only would skip that bin and desync the CABAC state.
            let (pass_cb, pass_cr) = if self.frame.chroma == 2 {
                (cb || cb1, cr || cr1)
            } else {
                (pass_cb, pass_cr)
            };
            for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
                self.transform_node(
                    cabac,
                    ctx,
                    x + dx,
                    y + dy,
                    half,
                    tr_depth + 1,
                    pass_cb,
                    pass_cr,
                    luma_mode,
                    chroma_mode,
                    chroma_dm,
                    cu_size,
                    part_nxn,
                    inter,
                )?;
            }
            let (cw, ch) = self.chroma_dims(size);
            if chroma_any {
                self.chroma_coeffs(
                    cabac,
                    ctx,
                    x,
                    y,
                    cw,
                    ch,
                    chroma_mode,
                    cb,
                    cr,
                    cb1,
                    cr1,
                    inter,
                    false,
                )?;
            } else if !inter {
                self.reconstruct_chroma(
                    x,
                    y,
                    cw,
                    ch,
                    chroma_mode,
                    false,
                    false,
                    0,
                    false,
                    false,
                    [0; 2],
                    [0; 2],
                )?;
            }
            return Ok(());
        }
        if subdiv {
            let half = size / 2;
            for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
                self.transform_node(
                    cabac,
                    ctx,
                    x + dx,
                    y + dy,
                    half,
                    tr_depth + 1,
                    pass_cb,
                    pass_cr,
                    luma_mode,
                    chroma_mode,
                    chroma_dm,
                    cu_size,
                    part_nxn,
                    inter,
                )?;
            }
            return Ok(());
        }
        // Every transform leaf gets an identity, even without coefficients,
        // so deblocking can tell transform-block boundaries apart from
        // prediction-unit edges inside one TU.
        self.mark_tu(x, y, size, size);
        let cbf_ctx = cabac::CBF + if tr_depth == 0 { 1 } else { 0 };
        // At the root of an inter CU the luma CBF is inferred when both chroma
        // components are empty.
        let luma_cbf = if inter && tr_depth == 0 && !chroma_any {
            true
        } else {
            cabac.decode(&mut ctx.state[cbf_ctx]) != 0
        };
        let cross = self.frame.chroma == 3
            && self
                .pps
                .data
                .flags
                .cross_component_prediction_enabled_flag()
                != 0
            && luma_cbf
            && (inter || chroma_dm);
        // A chroma CBF coded at the parent is inherited only when the parent
        // chroma transform could not split, i.e. for a 4x4 luma node.
        // In 4:0:0/4:2:0/4:2:2 a 4x4 luma node inherits the parent chroma
        // residual; in 4:4:4 every 4x4 node codes its own chroma CBF.
        let inherited = size == 4 && self.frame.chroma != 3 && (parent_cb || parent_cr);
        // In 4:2:2 a node can have residuals only in the second vertical
        // chroma sub-TU (cb1/cr1); that still starts the QP delta and the
        // chroma QP adjustment of the quantization group.
        if luma_cbf || chroma_any || inherited {
            if self.dqp_pending {
                self.cu_qp_delta(cabac, ctx)?;
                self.dqp_pending = false;
            }
            // Rext cu_chroma_qp_offset_flag, coded after the QP delta and
            // before the coefficients of the first TU of the CU with chroma
            // coefficients (spec 7.3.8.8, HM xDecodeTransform).
            if self.cu_chroma_qp_adj_coded && (chroma_any || inherited) && !self.tq_flag {
                if cabac.decode(&mut ctx.state[cabac::CHROMA_QP_FLAG]) != 0 {
                    let len = usize::from(self.pps.data.chroma_qp_offset_list_len_minus1) + 1;
                    let bits = if len <= 1 {
                        0
                    } else {
                        usize::BITS - (len - 1).leading_zeros()
                    };
                    let mut idx = 0usize;
                    for _ in 0..bits {
                        idx = (idx << 1) | cabac.bypass() as usize;
                    }
                    let idx = idx.min(len - 1);
                    self.cu_cb_adj = i32::from(self.pps.data.cb_qp_offset_list[idx]);
                    self.cu_cr_adj = i32::from(self.pps.data.cr_qp_offset_list[idx]);
                }
                self.cu_chroma_qp_adj_coded = false;
            }
        }
        if luma_cbf {
            let bn0 = cabac.bin_count();
            let (skip, rdpcm) =
                self.parse_coeff_into(cabac, ctx, size, luma_mode, 0, x, y, inter, 0, 0)?;
            if debug_flag!("RPV_HVCTRACE") {
                eprintln!(
                    "LUMAC x={} y={} w={} bn0={} bn1={}",
                    x,
                    y,
                    size,
                    bn0,
                    cabac.bin_count()
                );
            }
            if inter {
                self.add_luma_residual(x, y, size, skip, !inter, rdpcm)?;
            } else {
                self.reconstruct_luma(x, y, size, true, luma_mode, skip, rdpcm)?;
            }
        } else if !inter {
            self.reconstruct_luma(x, y, size, false, luma_mode, false, 0)?;
        }
        if size < 8 && self.frame.chroma != 3 {
            return Ok(());
        }
        let (cw, ch) = self.chroma_dims(size);
        if chroma_any || cross {
            self.chroma_coeffs(
                cabac,
                ctx,
                x,
                y,
                cw,
                ch,
                chroma_mode,
                cb,
                cr,
                cb1,
                cr1,
                inter,
                cross,
            )?;
        } else if !inter {
            self.reconstruct_chroma(
                x,
                y,
                cw,
                ch,
                chroma_mode,
                false,
                false,
                0,
                false,
                false,
                [0; 2],
                [0; 2],
            )?;
        }
        Ok(())
    }

    fn tu_slice_mut(&mut self, slot: usize, off: usize, len: usize) -> &mut [i32] {
        let arr = match slot {
            0 => &mut self.tu.coeff,
            1 => &mut self.tu.coeff_u,
            _ => &mut self.tu.coeff_v,
        };
        &mut arr[off..off + len]
    }

    fn chroma_coeffs(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        x: usize,
        y: usize,
        cw: usize,
        ch: usize,
        mode: u8,
        cb: bool,
        cr: bool,
        cb1: bool,
        cr1: bool,
        inter: bool,
        cross: bool,
    ) -> Result<()> {
        let bn0 = cabac.bin_count();
        let mut res_scale = [0i32; 2];
        let mut has_comp = [false; 2];
        let mut skip = [false; 2];
        let mut rdpcm = [0u8; 2];
        // 4:2:2 chroma is coded as two square sub-TUs stacked vertically, each
        // with its own CBF, transform-skip flag and RDPCM mode.
        let mut has_h = [[false; 2]; 2];
        let mut skip_h = [[false; 2]; 2];
        let mut rdpcm_h = [[0u8; 2]; 2];
        for comp in 0..2 {
            let c0 = if comp == 0 { cb } else { cr };
            let c1 = if comp == 0 { cb1 } else { cr1 };
            if cross {
                res_scale[comp] = self.cross_component_scale(cabac, ctx, comp);
            }
            if cw == ch {
                if !c0 {
                    continue;
                }
                let bn = cabac.bin_count();
                let (s, r) = self.parse_coeff_into(
                    cabac,
                    ctx,
                    cw,
                    mode,
                    comp + 1,
                    x,
                    y,
                    inter,
                    comp + 1,
                    0,
                )?;
                if debug_flag!("RPV_HVCTRACE") {
                    let c = if comp == 0 {
                        &self.tu.coeff_u[..cw * cw]
                    } else {
                        &self.tu.coeff_v[..cw * cw]
                    };
                    eprintln!(
                        "CCOEF x={} y={} comp={} n={} bn0={} bn1={} vals={:?}",
                        x,
                        y,
                        comp + 1,
                        cw,
                        bn,
                        cabac.bin_count(),
                        &c[..c.len().min(12)]
                    );
                }
                has_comp[comp] = true;
                skip[comp] = s;
                rdpcm[comp] = r;
            } else {
                // 4:2:2 chroma: the block is cw wide and 2*cw tall, coded as
                // two square sub-TUs, one per half, each with its own CBF flag.
                for half in 0..2 {
                    if (half == 0 && !c0) || (half == 1 && !c1) {
                        continue;
                    }
                    let off = half * cw * cw;
                    let (s, r) = self.parse_coeff_into(
                        cabac,
                        ctx,
                        cw,
                        mode,
                        comp + 1,
                        x,
                        y + half * cw,
                        inter,
                        comp + 1,
                        off,
                    )?;
                    has_h[comp][half] = true;
                    skip_h[comp][half] = s;
                    rdpcm_h[comp][half] = r;
                }
            }
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "CHROMAC x={} y={} w={} h={} cb={} cr={} bn0={} bn1={}",
                x,
                y,
                cw,
                ch,
                cb,
                cr,
                bn0,
                cabac.bin_count()
            );
        }
        if cw != ch {
            let (sx, sy) = self.frame.chroma_subsampling();
            for half in 0..2 {
                let off = half * cw * cw;
                let has_u = has_h[0][half];
                let has_v = has_h[1][half];
                let on = if half == 0 { cb || cr } else { cb1 || cr1 };
                self.mark_cbf(x, y + half * cw, cw * sx, cw * sy, true, on);
                if inter {
                    self.add_chroma_residual(
                        x,
                        y + half * cw,
                        cw,
                        cw,
                        has_u,
                        has_v,
                        off,
                        skip_h[0][half],
                        skip_h[1][half],
                        !inter,
                        [rdpcm_h[0][half], rdpcm_h[1][half]],
                        [0, 0],
                    )?;
                } else {
                    self.reconstruct_chroma(
                        x,
                        y + half * cw,
                        cw,
                        cw,
                        mode,
                        has_u,
                        has_v,
                        off,
                        skip_h[0][half],
                        skip_h[1][half],
                        [rdpcm_h[0][half], rdpcm_h[1][half]],
                        [0, 0],
                    )?;
                }
            }
            return Ok(());
        }
        self.mark_cbf(
            x,
            y,
            cw * self.frame.chroma_subsampling().0,
            ch * self.frame.chroma_subsampling().1,
            true,
            cb || cr || cb1 || cr1,
        );
        if inter {
            self.add_chroma_residual(
                x,
                y,
                cw,
                ch,
                has_comp[0],
                has_comp[1],
                0,
                skip[0],
                skip[1],
                !inter,
                rdpcm,
                res_scale,
            )
        } else {
            self.reconstruct_chroma(
                x,
                y,
                cw,
                ch,
                mode,
                has_comp[0],
                has_comp[1],
                0,
                skip[0],
                skip[1],
                rdpcm,
                res_scale,
            )
        }
    }

    fn parse_coeff_into(
        &mut self,
        cabac: &mut Cabac,
        ctx: &mut Contexts,
        n: usize,
        mode: u8,
        comp: usize,
        x: usize,
        y: usize,
        inter: bool,
        dst_slot: usize,
        dst_off: usize,
    ) -> Result<(bool, u8)> {
        let is_chroma = comp != 0;
        let (md_w, md_h) = if is_chroma {
            let (sx, sy) = self.frame.chroma_subsampling();
            (8 / sx, 8 / sy)
        } else {
            (8, 8)
        };
        let ty = scan_type(mode, n, is_chroma, md_w, md_h);
        let scan = cached_scan_grouped(n, ty);
        let scan_cg = cached_scan_cg(n / 4, ty);
        let total = n * n;
        self.tu_slice_mut(dst_slot, dst_off, total).fill(0);
        let log2 = n.trailing_zeros();
        let max_ts = (self.pps.data.log2_max_transform_skip_block_size_minus2 as u32 + 2).min(5);
        let mut skip = false;
        // 7.3.8.10 with the range extension: a transform-skipped inter CU
        // signals explicit RDPCM before the coefficients. The flag turns off
        // sign data hiding for the block (HM parseExplicitRdpcmMode).
        let mut explicit_rdpcm = false;
        let mut explicit_rdpcm_dir = false;
        if !self.tq_flag
            && self.pps.data.flags.transform_skip_enabled_flag() != 0
            && n <= (1usize << max_ts)
        {
            let c = cabac::TRANSFORM_SKIP + is_chroma as usize;
            skip = cabac.decode(&mut ctx.state[c]) != 0;
            if skip && inter && self.sps.data.flags.explicit_rdpcm_enabled_flag() != 0 {
                let ch = is_chroma as usize;
                if cabac.decode(&mut ctx.state[cabac::RDPCM_FLAG + ch]) != 0 {
                    explicit_rdpcm_dir = cabac.decode(&mut ctx.state[cabac::RDPCM_DIR + ch]) != 0;
                    explicit_rdpcm = true;
                }
            }
        }
        // 8.6.2: RDPCM direction. Intra derives it from the prediction mode
        // (VER -> vertical, HOR -> horizontal); inter signals it explicitly.
        let implicit_rdpcm = !inter
            && skip
            && (mode == 10 || mode == 26)
            && self.sps.data.flags.implicit_rdpcm_enabled_flag() != 0;
        let rdpcm_mode = if explicit_rdpcm {
            if explicit_rdpcm_dir { 2 } else { 1 }
        } else if implicit_rdpcm {
            if mode == 26 { 2 } else { 1 }
        } else {
            0
        };
        let cw = (log2 - 2) as usize;
        let (offx, shx) = if is_chroma {
            (0usize, cw)
        } else {
            (cw * 3 + ((cw + 1) >> 2), (cw + 3) >> 2)
        };
        let max_group = group_idx(n - 1);
        let lbase_x = cabac::LAST_X + if is_chroma { 15 } else { 0 };
        let lbase_y = cabac::LAST_Y + if is_chroma { 15 } else { 0 };
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "HMCOEF comp={} w={} h={} x={} y={} bn={} scan={}",
                comp,
                n,
                n,
                x,
                y,
                cabac.bin_count(),
                match ty {
                    ScanType::Diag => 0,
                    ScanType::Hor => 1,
                    _ => 2,
                }
            );
        }
        let mut px = 0usize;
        while px < max_group {
            let idx = lbase_x + offx + (px >> shx);
            if cabac.decode(&mut ctx.state[idx]) == 0 {
                break;
            }
            px += 1;
        }
        let mut py = 0usize;
        while py < max_group {
            let idx = lbase_y + offx + (py >> shx);
            if cabac.decode(&mut ctx.state[idx]) == 0 {
                break;
            }
            py += 1;
        }
        if px > 3 {
            let mut temp = 0usize;
            for i in (0..(px - 2) >> 1).rev() {
                temp += (cabac.bypass() as usize) << i;
            }
            px = min_in_group(px) + temp;
        }
        if py > 3 {
            let mut temp = 0usize;
            for i in (0..(py - 2) >> 1).rev() {
                temp += (cabac.bypass() as usize) << i;
            }
            py = min_in_group(py) + temp;
        }
        // Vertical scan codes the position in transposed coordinates.
        if ty == ScanType::Ver {
            std::mem::swap(&mut px, &mut py);
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "HMLAST comp={} last=({},{}) bn={}",
                comp,
                px,
                py,
                cabac.bin_count()
            );
        }
        let last = (py * n + px) as u32;
        self.tu_slice_mut(dst_slot, dst_off, total)[last as usize] = 1;
        let mut scan_pos_last = 0usize;
        while scan_pos_last < total - 1 && scan[scan_pos_last] != last {
            scan_pos_last += 1;
        }
        let last_set = scan_pos_last >> 4;
        let mut cg_flag = [false; 64];
        let mut c1 = 1u32;
        let mut scan_pos_sig = scan_pos_last as isize;
        let base_sig = if is_chroma { 28 } else { 0 };
        for subset in (0..=last_set).rev() {
            let sub_pos = subset * 16;
            let cg = scan_cg[subset] as usize;
            let gw = n / 4;
            let cgy = cg / gw;
            let cgx = cg % gw;
            let mut num_non_zero = 0usize;
            let mut last_nz = -1isize;
            let mut first_nz = 16isize;
            let mut pos = [0u32; 16];
            if scan_pos_sig == scan_pos_last as isize {
                last_nz = scan_pos_sig;
                first_nz = scan_pos_sig;
                scan_pos_sig -= 1;
                pos[0] = last;
                num_non_zero = 1;
            }
            if subset == last_set || subset == 0 {
                cg_flag[cg] = true;
            } else {
                let c = sig_cg_ctx(&cg_flag, cgx, cgy, gw, n / 4);
                let idx = cabac::SIG_CG + if is_chroma { 2 } else { 0 } + c;
                cg_flag[cg] = cabac.decode(&mut ctx.state[idx]) != 0;
            }
            let pattern = pattern_sig_ctx(&cg_flag, cgx, cgy, gw, n / 4);
            while scan_pos_sig >= sub_pos as isize {
                let blk = scan[scan_pos_sig as usize] as usize;
                let mut sig = false;
                if cg_flag[cg] {
                    if scan_pos_sig > sub_pos as isize || subset == 0 || num_non_zero > 0 {
                        // With transform skip (and the range extension that
                        // enables a dedicated context) the significance map uses
                        // a single context per channel type (9.3.4.2.3).
                        let single_sig = self.sps.data.flags.transform_skip_context_enabled_flag()
                            != 0
                            && (self.tq_flag || skip);
                        let c = if single_sig {
                            if is_chroma { 15 } else { 27 }
                        } else {
                            sig_ctx(pattern, &scan, scan_pos_sig as usize, log2, is_chroma, ty)
                        };
                        sig = cabac.decode(&mut ctx.state[cabac::SIG + base_sig + c]) != 0;
                    } else {
                        sig = true;
                    }
                }
                self.tu_slice_mut(dst_slot, dst_off, total)[blk] = i32::from(sig);
                if sig {
                    pos[num_non_zero] = blk as u32;
                    num_non_zero += 1;
                    if last_nz == -1 {
                        last_nz = scan_pos_sig;
                    }
                    first_nz = scan_pos_sig;
                }
                scan_pos_sig -= 1;
            }
            if num_non_zero == 0 {
                continue;
            }
            // Intra transform skip with intra mode 10 (horizontal) or 26
            // (vertical) uses implicit RDPCM, whose residual is coded without
            // sign data hiding (HM xDecodeTransform: rdpcm_lossy -> beValid).
            let rdpcm_lossy = rdpcm_mode != 0;
            let sign_hidden = last_nz - first_nz >= 4
                && self.pps.data.flags.sign_data_hiding_enabled_flag() != 0
                && !self.tq_flag
                && !rdpcm_lossy;
            let ctx_set = if is_chroma { 4 } else { 0 }
                + usize::from(!is_chroma && subset > 0) * 2
                + usize::from(c1 == 0);
            c1 = 1;
            let one_base = cabac::ONE + 4 * ctx_set;
            let abs_base = cabac::ABS + ctx_set;
            let mut abs = [1i32; 16];
            let mut escape = false;
            let mut first_c2: isize = -1;
            let num_c1 = num_non_zero.min(8);
            for idx in 0..num_c1 {
                let bin = cabac.decode(&mut ctx.state[one_base + c1 as usize]);
                if bin == 1 {
                    c1 = 0;
                    if first_c2 == -1 {
                        first_c2 = idx as isize;
                    } else {
                        escape = true;
                    }
                } else if c1 > 0 && c1 < 3 {
                    c1 += 1;
                }
                abs[idx] = bin as i32 + 1;
            }
            if c1 == 0 && first_c2 != -1 {
                let bin = cabac.decode(&mut ctx.state[abs_base]);
                abs[first_c2 as usize] = bin as i32 + 2;
                if bin != 0 {
                    escape = true;
                }
            }
            escape |= num_non_zero > 8;
            // 9.3.2.2: with cabac_bypass_alignment_enabled_flag the coder is
            // byte-aligned before the bypass-coded sign bits of a group that
            // contains escape data.
            if escape && self.sps.data.flags.cabac_bypass_alignment_enabled_flag() != 0 {
                cabac.align();
            }
            let sign_count = if sign_hidden {
                num_non_zero - 1
            } else {
                num_non_zero
            };
            let mut signs = u64::from(cabac.bins(sign_count as u32));
            signs <<= 32 - sign_count;
            let mut first_coeff2 = 1i32;
            // Spec 7.3.8.11: with persistent rice adaptation the initial
            // parameter of each group comes from the statistics of the
            // picture, and the statistic is updated after the first escape
            // coefficient of the group (HM xReadCoefRemain / parseCoeffNxN).
            let rice_set = if is_chroma { 2 } else { 0 } + usize::from(skip || self.tq_flag);
            let persistent_rice = self
                .sps
                .data
                .flags
                .persistent_rice_adaptation_enabled_flag()
                != 0;
            let mut rice = ctx.rice[rice_set] / 4;
            let mut rice_update = persistent_rice;
            if escape {
                for idx in 0..num_non_zero {
                    let base_level = if idx < 8 { 2 + first_coeff2 } else { 1 };
                    if abs[idx] == base_level {
                        let level = coeff_remain(cabac, rice);
                        // Clamp rather than reject: a corrupt stream must not
                        // panic, and dequantisation clips to the 16-bit range.
                        abs[idx] =
                            (u64::from(level) + base_level as u64).min(i32::MAX as u64) as i32;
                        if abs[idx] > (3 << rice) {
                            rice = if persistent_rice {
                                rice + 1
                            } else {
                                (rice + 1).min(4)
                            };
                        }
                        if rice_update {
                            let initial = ctx.rice[rice_set] / 4;
                            if level >= (3 << initial) {
                                ctx.rice[rice_set] += 1;
                            } else if level * 2 < (1 << initial) && ctx.rice[rice_set] > 0 {
                                ctx.rice[rice_set] -= 1;
                            }
                            rice_update = false;
                        }
                    }
                    if abs[idx] >= 2 {
                        first_coeff2 = 0;
                    }
                }
            }
            let coeff = self.tu_slice_mut(dst_slot, dst_off, total);
            let mut abs_sum = 0i32;
            for idx in 0..num_non_zero {
                let blk = pos[idx] as usize;
                coeff[blk] = abs[idx];
                abs_sum = abs_sum.saturating_add(abs[idx]);
                if idx == num_non_zero - 1 && sign_hidden {
                    if abs_sum & 1 != 0 {
                        coeff[blk] = -coeff[blk];
                    }
                } else {
                    let sign = (signs as i32) >> 31;
                    coeff[blk] = (coeff[blk] ^ sign) - sign;
                    signs <<= 1;
                }
            }
        }
        if debug_flag!("RPV_HVCTRACE") {
            let coeff = self.tu_slice_mut(dst_slot, dst_off, total);
            eprint!(
                "HMCOEF comp={} w={} h={} x={} y={} last=({},{}):",
                comp, n, n, x, y, px, py
            );
            for v in &*coeff {
                eprint!(" {}", v);
            }
            eprintln!();
        }
        Ok((skip, rdpcm_mode))
    }

    fn read_pcm(
        &mut self,
        cabac: &mut Cabac,
        x: usize,
        y: usize,
        size: usize,
        depth: u32,
    ) -> Result<()> {
        let luma_bd = self.sps.data.pcm_sample_bit_depth_luma_minus1 as u32 + 1;
        let chroma_bd = self.sps.data.pcm_sample_bit_depth_chroma_minus1 as u32 + 1;
        let bit_depth = u32::from(self.sps.depth);
        if luma_bd > bit_depth || chroma_bd > bit_depth {
            return Err(Error::Invalid("HEVC PCM bit depth exceeds the SPS".into()));
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "PCM x={} y={} size={} bd={} bdc={} pos={} bits={} bin={}",
                x,
                y,
                size,
                luma_bd,
                chroma_bd,
                cabac.byte_pos(),
                cabac.bits_pending(),
                cabac.bin_count()
            );
        }
        cabac.align_pcm();
        let mut luma = vec![0u16; size * size];
        for v in &mut luma {
            *v = (cabac.read_pcm(luma_bd) << (bit_depth - luma_bd)) as u16;
        }
        let (sx, sy) = self.frame.chroma_subsampling();
        let cw = size.div_ceil(sx);
        let ch = size.div_ceil(sy);
        let mut cbc = vec![0u16; cw * ch];
        let mut crc = vec![0u16; cw * ch];
        for v in &mut cbc {
            *v = (cabac.read_pcm(chroma_bd) << (bit_depth - chroma_bd)) as u16;
        }
        for v in &mut crc {
            *v = (cabac.read_pcm(chroma_bd) << (bit_depth - chroma_bd)) as u16;
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "PCMVAL x={} y={} first={:?} pos_after={}",
                x,
                y,
                &luma[..8.min(luma.len())],
                cabac.byte_pos()
            );
        }
        cabac.restart();
        for yy in 0..size {
            self.frame.y.row_mut(y + yy)[x..x + size].copy_from_slice(&luma[yy * size..][..size]);
        }
        let (cx, cy) = (x / sx, y / sy);
        for yy in 0..ch {
            self.frame.u.row_mut(cy + yy)[cx..cx + cw].copy_from_slice(&cbc[yy * cw..][..cw]);
            self.frame.v.row_mut(cy + yy)[cx..cx + cw].copy_from_slice(&crc[yy * cw..][..cw]);
        }
        // PCM blocks keep the default DC direction for later intra predictions.
        self.mark_pu(x, y, size, size, depth as u8, 1, true, MvField::intra());
        self.mark_tu(x, y, size, size);
        self.mark_decoded(x, y, size, size);
        if self.sps.data.flags.pcm_loop_filter_disabled_flag() != 0 {
            self.has_unfiltered = true;
        }
        for yy in (y / 4)..((y + size).div_ceil(4)) {
            let cy_rel = yy - self.cell_y_off;
            for xx in (x / 4)..((x + size).div_ceil(4)) {
                self.cells[cy_rel * self.cell_w + xx].pcm = true;
            }
        }
        Ok(())
    }

    fn references(&self, x: usize, y: usize, w: usize, h: usize, plane: usize) -> Refs {
        let (sx, sy) = if plane == 0 {
            (1, 1)
        } else {
            self.frame.chroma_subsampling()
        };
        let p = self.frame.plane(plane);
        let (pw, ph) = (p.w, p.h);
        let lx = x * sx;
        let ly = y * sy;
        let tile = self.tile_at(lx, ly);
        let avail = |sx0: isize, sy0: isize| -> bool {
            if sx0 < 0 || sy0 < 0 || sx0 as usize >= pw || sy0 as usize >= ph {
                return false;
            }
            let (px, py) = (sx0 as usize * sx, sy0 as usize * sy);
            if self.tile_at(px, py) != tile || !self.decoded_at(px, py) {
                return false;
            }
            // constrained_intra_pred_flag forbids reference samples from
            // inter-coded neighbours (spec 8.4.4.2.2).
            if self.pps.data.flags.constrained_intra_pred_flag() != 0 && !self.cell(px, py).intra {
                return false;
            }
            // Intra reference samples never come from another slice: HM's
            // TComDataCU::CUIsFromSameSliceAndTile requires the same
            // independent slice start (spec 8.4.4.2.2).
            self.same_slice_at(px, py)
        };
        let mut top = [0i32; 64];
        let mut left = [0i32; 64];
        let mut top_ok = [false; 64];
        let mut left_ok = [false; 64];
        for i in 0..2 * w {
            let cx = x as isize + i as isize;
            let cy = y as isize - 1;
            top_ok[i] = avail(cx, cy);
            if top_ok[i] {
                top[i] = i32::from(p.row(cy as usize)[cx as usize]);
            }
        }
        for i in 0..2 * h {
            let cx = x as isize - 1;
            let cy = y as isize + i as isize;
            left_ok[i] = avail(cx, cy);
            if left_ok[i] {
                left[i] = i32::from(p.row(cy as usize)[cx as usize]);
            }
        }
        let tl_ok = avail(x as isize - 1, y as isize - 1);
        let tl = if tl_ok {
            i32::from(p.row(y - 1)[x - 1])
        } else {
            0
        };
        let any =
            tl_ok || top_ok[..2 * w].iter().any(|&v| v) || left_ok[..2 * h].iter().any(|&v| v);
        if !any {
            let dc = 1i32 << (self.frame.bit_depth - 1);
            return Refs {
                above: [dc; 65],
                left: [dc; 65],
            };
        }
        // 8.4.4.2.2: unavailable reference samples are substituted in the
        // reference-line scan order (bottom-left, up to the top-left corner,
        // then left to right along the top). The leading unavailable run takes
        // the first available sample; every later one copies its predecessor.
        let total_ref = 2 * h + 1 + 2 * w;
        let mut seq = [0i32; 129];
        let mut okv = [false; 129];
        let mut idx = 0usize;
        for i in (0..2 * h).rev() {
            seq[idx] = left[i];
            okv[idx] = left_ok[i];
            idx += 1;
        }
        seq[idx] = tl;
        okv[idx] = tl_ok;
        idx += 1;
        seq[idx..idx + 2 * w].copy_from_slice(&top[..2 * w]);
        okv[idx..idx + 2 * w].copy_from_slice(&top_ok[..2 * w]);
        let first = okv[..total_ref]
            .iter()
            .position(|&b| b)
            .unwrap_or(total_ref);
        let dc = 1i32 << (self.frame.bit_depth - 1);
        let mut last = if first < total_ref { seq[first] } else { dc };
        for i in 0..total_ref {
            if i < first {
                seq[i] = last;
            } else if okv[i] {
                last = seq[i];
            } else {
                seq[i] = last;
            }
        }
        let mut out = Refs {
            above: [0i32; 65],
            left: [0i32; 65],
        };
        let tl_sub = seq[2 * h];
        out.above[0] = tl_sub;
        out.above[1..1 + 2 * w].copy_from_slice(&seq[2 * h + 1..2 * h + 1 + 2 * w]);
        out.left[0] = tl_sub;
        for i in 0..2 * h {
            out.left[1 + (2 * h - 1 - i)] = seq[i];
        }
        out
    }

    fn reference(&self, list: usize, idx: i8) -> Result<RefPic> {
        let entry = if list == 0 {
            self.list0.get(idx as usize)
        } else {
            self.list1.get(idx as usize)
        }
        .copied()
        .filter(|e| e.valid)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "HEVC reference index {idx} outside list {list} (len {})",
                if list == 0 {
                    self.list0.len()
                } else {
                    self.list1.len()
                }
            ))
        })?;
        self.refs[usize::from(entry.slot)]
            .clone()
            .ok_or_else(|| Error::Invalid("HEVC reference picture is missing".into()))
    }

    fn motion_compensate(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        mv: &MvField,
    ) -> Result<()> {
        if mv.pred == 0 {
            return Ok(());
        }
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "PU poc={} x={} y={} w={} h={} pred={} r={:?} mv={:?} merge={}",
                self.current_poc, x, y, w, h, mv.pred, mv.ref_idx, mv.mv, self.last_merge
            );
        }
        let r0 = if mv.pred & 1 != 0 {
            Some(self.reference(0, mv.ref_idx[0])?)
        } else {
            None
        };
        let r1 = if mv.pred & 2 != 0 {
            Some(self.reference(1, mv.ref_idx[1])?)
        } else {
            None
        };
        match (r0, r1) {
            (Some(a), Some(b)) => self.mc_bi(x, y, w, h, &a, mv, 0, &b, mv, 1),
            (Some(a), None) => self.mc_uni(x, y, w, h, &a, mv, 0),
            (None, Some(b)) => self.mc_uni(x, y, w, h, &b, mv, 1),
            (None, None) => Ok(()),
        }
    }

    fn luma_weight(&self, list: usize, idx: i8) -> (i32, i32, u32) {
        let w = if list == 0 {
            &self.weight_l0
        } else {
            &self.weight_l1
        };
        let denom = w.luma_log2_denom;
        let (weight, offset) = w.luma.get(idx as usize).copied().unwrap_or((1 << denom, 0));
        (weight, offset, denom)
    }

    fn chroma_weight(&self, list: usize, comp: usize, idx: i8) -> (i32, i32, u32) {
        let w = if list == 0 {
            &self.weight_l0
        } else {
            &self.weight_l1
        };
        let denom = w.chroma_log2_denom;
        let (weight, offset) = w
            .chroma
            .get(idx as usize)
            .and_then(|v| v.get(comp))
            .copied()
            .unwrap_or((1 << denom, 0));
        (weight, offset, denom)
    }

    fn mc_uni(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: &RefPic,
        mv: &MvField,
        list: usize,
    ) -> Result<()> {
        let bd = self.frame.bit_depth;
        let weighted = self.weighted;
        let wt = self.luma_weight(list, mv.ref_idx[list]);
        let mut mc = std::mem::take(&mut self.mc);
        let mut q = std::mem::take(&mut mc.q0);
        luma_pred_q(r, mv.mv[list], x, y, w, h, bd, &mut q, &mut mc);
        put_uni(&mut self.frame.y, x, y, w, &q, wt, weighted, bd);
        let (sx, sy) = self.frame.chroma_subsampling();
        let (cw, ch) = (w / sx, h / sy);
        for comp in 0..2 {
            let wt = self.chroma_weight(list, comp, mv.ref_idx[list]);
            chroma_pred_q(
                r,
                mv.mv[list],
                (x / sx, y / sy, cw, ch),
                comp,
                (sx, sy),
                bd,
                &mut q,
                &mut mc,
            );
            let plane = if comp == 0 {
                &mut self.frame.u
            } else {
                &mut self.frame.v
            };
            put_uni(plane, x / sx, y / sy, cw, &q, wt, weighted, bd);
        }
        mc.q0 = q;
        self.mc = mc;
        Ok(())
    }

    fn mc_bi(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        a: &RefPic,
        ma: &MvField,
        la: usize,
        b: &RefPic,
        mb: &MvField,
        lb: usize,
    ) -> Result<()> {
        let bd = self.frame.bit_depth;
        let weighted = self.weighted;
        let wa = self.luma_weight(la, ma.ref_idx[la]);
        let wb = self.luma_weight(lb, mb.ref_idx[lb]);
        let mut mc = std::mem::take(&mut self.mc);
        let mut q0 = std::mem::take(&mut mc.q0);
        let mut q1 = std::mem::take(&mut mc.q1);
        luma_pred_q(a, ma.mv[la], x, y, w, h, bd, &mut q0, &mut mc);
        luma_pred_q(b, mb.mv[lb], x, y, w, h, bd, &mut q1, &mut mc);
        put_bi(&mut self.frame.y, x, y, w, &q0, &q1, wa, wb, weighted, bd);
        let (sx, sy) = self.frame.chroma_subsampling();
        let (cw, ch) = (w / sx, h / sy);
        let block = (x / sx, y / sy, cw, ch);
        for comp in 0..2 {
            let wa = self.chroma_weight(la, comp, ma.ref_idx[la]);
            let wb = self.chroma_weight(lb, comp, mb.ref_idx[lb]);
            chroma_pred_q(a, ma.mv[la], block, comp, (sx, sy), bd, &mut q0, &mut mc);
            chroma_pred_q(b, mb.mv[lb], block, comp, (sx, sy), bd, &mut q1, &mut mc);
            let plane = if comp == 0 {
                &mut self.frame.u
            } else {
                &mut self.frame.v
            };
            put_bi(plane, x / sx, y / sy, cw, &q0, &q1, wa, wb, weighted, bd);
        }
        mc.q0 = q0;
        mc.q1 = q1;
        self.mc = mc;
        Ok(())
    }

    /// cu_qp_delta_abs / cu_qp_delta_sign_flag: a truncated-unary prefix with
    /// two contexts, an exponential-Golomb suffix and an explicit sign.
    fn cu_qp_delta(&mut self, cabac: &mut Cabac, ctx: &mut Contexts) -> Result<()> {
        let first = cabac.decode(&mut ctx.state[cabac::DQP]);
        let mut delta = 0i32;
        if first != 0 {
            // cu_qp_delta_abs: truncated unary with at most four continuation
            // bins (CU_DQP_TU_CMAX is 5, so values 1..4 are coded directly).
            let mut symbol = 0usize;
            let mut cont;
            loop {
                cont = cabac.decode(&mut ctx.state[cabac::DQP + 1]);
                symbol += 1;
                if cont == 0 || symbol >= 4 {
                    break;
                }
            }
            let mut value = symbol as i32;
            if cont != 0 && symbol == 4 {
                value = 5;
                // Exponential-Golomb with order 0.
                let mut count = 0u32;
                let mut suffix = 0i32;
                loop {
                    let bit = cabac.bypass() as i32;
                    suffix += bit << count;
                    count += 1;
                    if bit == 0 {
                        break;
                    }
                    if count > 16 {
                        return Err(Error::Invalid("HEVC cu_qp_delta suffix".into()));
                    }
                }
                if count > 1 {
                    suffix += cabac.bins(count - 1) as i32;
                }
                value += suffix;
            }
            delta = value;
        }
        let mut signed = delta;
        if delta > 0 && cabac.bypass() == 1 {
            signed = -delta;
        }
        let bd = self.frame.qp_offset();
        let qp = (self.qg_ref_qp + signed + 52 + 2 * bd) % (52 + bd) - bd;
        if debug_flag!("RPV_HVCTRACE") {
            eprintln!(
                "DQP poc={} x={} y={} d={} ref={} delta={} qp={} bn={}",
                self.current_poc,
                self.cur_cu_x,
                self.cur_cu_y,
                self.cur_cu_size.trailing_zeros(),
                self.qg_ref_qp,
                signed,
                qp,
                cabac.bin_count()
            );
        }
        self.ref_qp = qp;
        self.last_cu_qp = qp;
        self.slice_qp = qp;
        // cu_qp_delta sets the QP of the entire CU, including CUs/TUs that
        // already finished (they may have no coefficients but feed deblocking).
        let size = self.cur_cu_size;
        for yy in (self.cur_cu_y / 4)..((self.cur_cu_y + size).div_ceil(4)) {
            for xx in (self.cur_cu_x / 4)..((self.cur_cu_x + size).div_ceil(4)) {
                if let Some(cell) = self.cell_mut_xy(xx, yy) {
                    cell.qp = qp;
                }
            }
        }
        Ok(())
    }

    /// Scaling list for one transform block, or `None` for the flat list.
    fn scaling_matrix(&self, n: usize, comp: usize, intra: bool) -> Option<([u8; 64], i32)> {
        if self.sps.data.flags.scaling_list_enabled_flag() == 0 {
            return None;
        }
        let sl = self.pps.scaling.as_ref().unwrap_or(&self.sps.scaling);
        let inter = !intra;
        // Only luma 32x32 lists are signalled (matrixId 0 and 3). Chroma
        // derives the 32x32 list from the 16x16 list of the same component,
        // including its DC coefficient (HM keeps the 32x32 chroma entries
        // copied from sizeId 2).
        let id = 3 * usize::from(inter) + comp;
        if n == 32 && comp != 0 {
            return Some((
                sl.ScalingList16x16[id],
                i32::from(sl.ScalingListDCCoef16x16[id]),
            ));
        }
        // 16x16 and 8x8/4x4 lists are per component.
        let id = if n == 32 {
            usize::from(inter)
        } else {
            3 * usize::from(inter) + comp
        };
        match n {
            4 => {
                let mut m = [0u8; 64];
                m[..16].copy_from_slice(&sl.ScalingList4x4[id]);
                Some((m, 16))
            }
            8 => Some((sl.ScalingList8x8[id], 16)),
            16 => Some((
                sl.ScalingList16x16[id],
                i32::from(sl.ScalingListDCCoef16x16[id]),
            )),
            _ => Some((
                sl.ScalingList32x32[id],
                i32::from(sl.ScalingListDCCoef32x32[id]),
            )),
        }
    }

    fn add_luma_residual(
        &mut self,
        x: usize,
        y: usize,
        size: usize,
        skip: bool,
        intra: bool,
        rdpcm: u8,
    ) -> Result<()> {
        self.mark_cbf(x, y, size, size, false, true);
        let total = size * size;
        let bd = self.frame.bit_depth;
        let qp = self.slice_qp + self.frame.qp_offset();
        let scaling = if skip && size > 4 {
            None
        } else {
            self.scaling_matrix(size, 0, intra)
        };
        let tq = self.tq_flag;
        let ccp = self
            .pps
            .data
            .flags
            .cross_component_prediction_enabled_flag()
            != 0
            && self.frame.chroma == 3;
        let tu = &mut *self.tu;
        let coeff = &tu.coeff[..total];
        let res = &mut tu.res[..total];
        if tq {
            for (d, &v) in res.iter_mut().zip(coeff) {
                *d = v.clamp(-32768, 32767);
            }
        } else {
            let dq = &mut tu.dq[..total];
            transform::dequant_into(coeff, size, size, qp, scaling, bd, dq);
            if skip {
                transform::skip_scale_into(dq, size, bd, res);
            } else {
                // Inter luma residuals always use the DCT; DST is intra-only.
                transform::inverse_into(dq, size, false, bd, res);
            }
        }
        rotate_skip_residual(
            res,
            size,
            skip || tq,
            intra,
            self.sps.data.flags.transform_skip_rotation_enabled_flag() != 0,
        );
        rdpcm_residual(res, size, rdpcm);
        if ccp {
            self.luma_res.clear();
            self.luma_res.extend_from_slice(res);
        } else {
            self.luma_res.clear();
        }
        if debug_flag!("RPV_RESIDTRACE") && self.current_poc == 0 {
            eprintln!(
                "RPVITOUT x={} y={} w={} h={} res={:?}",
                x,
                y,
                size,
                size,
                &res[..4.min(res.len())]
            );
        }
        let max = self.frame.max_sample();
        for yy in 0..size {
            let dst_row = &mut self.frame.y.row_mut(y + yy)[x..x + size];
            let res_row = &res[yy * size..][..size];
            crate::simd::add_res_inplace_row(dst_row, res_row, max);
        }
        Ok(())
    }

    fn add_chroma_residual(
        &mut self,
        x: usize,
        y: usize,
        cw: usize,
        ch: usize,
        has_u: bool,
        has_v: bool,
        off: usize,
        skip_u: bool,
        skip_v: bool,
        intra: bool,
        rdpcm: [u8; 2],
        cross: [i32; 2],
    ) -> Result<()> {
        let (sx, sy) = self.frame.chroma_subsampling();
        let cx = x / sx;
        let cy = y / sy;
        let qp_u = chroma_qp(
            self.slice_qp,
            self.cb_qp_offset + self.cu_cb_adj,
            self.frame.bit_depth,
            self.frame.chroma,
        );
        let qp_v = chroma_qp(
            self.slice_qp,
            self.cr_qp_offset + self.cu_cr_adj,
            self.frame.bit_depth,
            self.frame.chroma,
        );
        let bd = self.frame.bit_depth;
        let len = cw * ch;
        let scale_u = if !has_u || self.tq_flag || (skip_u && cw.max(ch) > 4) {
            None
        } else {
            self.scaling_matrix(cw.max(ch), 1, intra)
        };
        let scale_v = if !has_v || self.tq_flag || (skip_v && cw.max(ch) > 4) {
            None
        } else {
            self.scaling_matrix(cw.max(ch), 2, intra)
        };
        let tq = self.tq_flag;
        let rotate = self.sps.data.flags.transform_skip_rotation_enabled_flag() != 0;
        let tu = &mut *self.tu;
        let mut use_u = has_u;
        let mut use_v = has_v;
        if use_u {
            let cu = &tu.coeff_u[off..off + len];
            let ru = &mut tu.res_u[..len];
            if tq {
                for (d, &v) in ru.iter_mut().zip(cu) {
                    *d = v.clamp(-32768, 32767);
                }
            } else {
                let dq = &mut tu.dq[..len];
                transform::dequant_into(cu, cw, ch, qp_u, scale_u, bd, dq);
                if skip_u {
                    transform::skip_scale_into(dq, cw.max(ch), bd, ru);
                } else {
                    transform::inverse_rect_into(dq, cw, ch, bd, ru);
                }
            }
            if cw == ch {
                rotate_skip_residual(ru, cw, skip_u || tq, intra, rotate);
                rdpcm_residual(ru, cw, rdpcm[0]);
            }
        }
        if use_v {
            let cv = &tu.coeff_v[off..off + len];
            let rv = &mut tu.res_v[..len];
            if tq {
                for (d, &v) in rv.iter_mut().zip(cv) {
                    *d = v.clamp(-32768, 32767);
                }
            } else {
                let dq = &mut tu.dq[..len];
                transform::dequant_into(cv, cw, ch, qp_v, scale_v, bd, dq);
                if skip_v {
                    transform::skip_scale_into(dq, cw.max(ch), bd, rv);
                } else {
                    transform::inverse_rect_into(dq, cw, ch, bd, rv);
                }
            }
            if cw == ch {
                rotate_skip_residual(rv, cw, skip_v || tq, intra, rotate);
                rdpcm_residual(rv, cw, rdpcm[1]);
            }
        }
        let ru = &mut tu.res_u[..len];
        let rv = &mut tu.res_v[..len];
        if cw == ch && self.luma_res.len() == len {
            if cross[0] != 0 && !use_u {
                ru.fill(0);
                use_u = true;
            }
            if cross[1] != 0 && !use_v {
                rv.fill(0);
                use_v = true;
            }
            for i in 0..len {
                // FFmpeg keeps the luma residual in an int16_t buffer before
                // scaling it for cross-component prediction (8.6.6).
                let ly = self.luma_res[i].clamp(-32768, 32767);
                if cross[0] != 0 {
                    ru[i] += (cross[0] * ly) >> 3;
                }
                if cross[1] != 0 {
                    rv[i] += (cross[1] * ly) >> 3;
                }
            }
        }
        let max = self.frame.max_sample();
        if use_u {
            for yy in 0..ch {
                let drow = &mut self.frame.u.row_mut(cy + yy)[cx..cx + cw];
                let rrow = &ru[yy * cw..][..cw];
                crate::simd::add_res_inplace_row(drow, rrow, max);
            }
        }
        if use_v {
            for yy in 0..ch {
                let drow = &mut self.frame.v.row_mut(cy + yy)[cx..cx + cw];
                let rrow = &rv[yy * cw..][..cw];
                crate::simd::add_res_inplace_row(drow, rrow, max);
            }
        }
        Ok(())
    }

    fn reconstruct_luma(
        &mut self,
        x: usize,
        y: usize,
        size: usize,
        has_coeff: bool,
        mode: u8,
        skip: bool,
        rdpcm: u8,
    ) -> Result<()> {
        self.mark_cbf(x, y, size, size, false, has_coeff);
        let mut refs = self.references(x, y, size, size, 0);
        let filtered = intra::wants_filter(
            mode,
            size,
            size,
            true,
            self.sps.data.flags.intra_smoothing_disabled_flag() != 0,
        );
        let strong = self.sps.data.flags.strong_intra_smoothing_enabled_flag() != 0;
        if debug_flag!("RPV_HMPRED") && x == 72 && y == 8 {
            eprint!("HMRAW top:");
            for v in &refs.above[..2 * size + 1] {
                eprint!(" {}", v);
            }
            eprint!(" left:");
            for v in &refs.left[..2 * size + 1] {
                eprint!(" {}", v);
            }
            eprintln!();
        }
        if filtered {
            intra::filter_refs_in_place(&mut refs, size, size, true, strong, self.frame.bit_depth);
        }
        let max = self.frame.max_sample();
        let bd = self.frame.bit_depth;
        let total = size * size;
        let qp = self.slice_qp + self.frame.qp_offset();
        let scaling = if !has_coeff || self.tq_flag || (skip && size > 4) {
            None
        } else {
            self.scaling_matrix(size, 0, true)
        };
        let tq = self.tq_flag;
        let ccp = self
            .pps
            .data
            .flags
            .cross_component_prediction_enabled_flag()
            != 0
            && self.frame.chroma == 3;
        let rot = self.sps.data.flags.transform_skip_rotation_enabled_flag() != 0;
        let poc = self.current_poc;
        let tu = &mut *self.tu;
        let pred = &mut tu.pred[..total];
        intra::predict_into(&refs, size, size, mode, true, strong, max, pred);
        if debug_flag!("RPV_HMPRED") {
            eprint!("HMPRED comp=0 x={} y={} w={} mode={}:", x, y, size, mode);
            for v in &*pred {
                eprint!(" {}", v);
            }
            eprint!(" top:");
            for v in &refs.above[..2 * size + 1] {
                eprint!(" {}", v);
            }
            eprint!(" left:");
            for v in &refs.left[..2 * size + 1] {
                eprint!(" {}", v);
            }
            eprintln!();
        }
        if !has_coeff {
            if ccp {
                self.luma_res.clear();
                self.luma_res.resize(total, 0);
            } else {
                self.luma_res.clear();
            }
            for yy in 0..size {
                let drow = &mut self.frame.y.row_mut(y + yy)[x..x + size];
                let prow = &pred[yy * size..][..size];
                for (d, &p) in drow.iter_mut().zip(prow) {
                    *d = p.clamp(0, max) as u16;
                }
            }
            self.mark_decoded(x, y, size, size);
            return Ok(());
        }
        let coeff = &tu.coeff[..total];
        let res = &mut tu.res[..total];
        if tq {
            for (d, &v) in res.iter_mut().zip(coeff) {
                *d = v.clamp(-32768, 32767);
            }
        } else {
            let dq = &mut tu.dq[..total];
            transform::dequant_into(coeff, size, size, qp, scaling, bd, dq);
            if skip {
                transform::skip_scale_into(dq, size, bd, res);
            } else {
                transform::inverse_into(dq, size, size == 4, bd, res);
            }
        }
        rotate_skip_residual(res, size, skip || tq, true, rot);
        rdpcm_residual(res, size, rdpcm);
        if ccp {
            self.luma_res.clear();
            self.luma_res.extend_from_slice(res);
        } else {
            self.luma_res.clear();
        }
        if debug_flag!("RPV_RESIDTRACE") && poc == 0 {
            eprintln!(
                "RPVITOUT x={} y={} w={} h={} res={:?}",
                x,
                y,
                size,
                size,
                &res[..4.min(res.len())]
            );
        }
        for yy in 0..size {
            let drow = &mut self.frame.y.row_mut(y + yy)[x..x + size];
            let prow = &pred[yy * size..][..size];
            let rrow = &res[yy * size..][..size];
            crate::simd::add_pred_res_row(drow, prow, rrow, max);
        }
        self.mark_decoded(x, y, size, size);
        Ok(())
    }

    fn reconstruct_chroma(
        &mut self,
        x: usize,
        y: usize,
        cw: usize,
        ch: usize,
        mode: u8,
        has_u: bool,
        has_v: bool,
        off: usize,
        skip_u: bool,
        skip_v: bool,
        rdpcm: [u8; 2],
        cross: [i32; 2],
    ) -> Result<()> {
        // A 4:2:2 chroma block is taller than it is wide: reconstruction is
        // performed on two square sub-TUs, the lower one predicting from the
        // already reconstructed upper half (HM xIntraRecBlk vertical split).
        if cw != ch {
            let n = cw;
            for half in 0..2 {
                self.reconstruct_chroma(
                    x,
                    y + half * n,
                    n,
                    n,
                    mode,
                    false,
                    false,
                    0,
                    skip_u,
                    skip_v,
                    rdpcm,
                    [0, 0],
                )?;
            }
            return Ok(());
        }
        let (sx, sy) = self.frame.chroma_subsampling();
        let cx = x / sx;
        let cy = y / sy;
        let mut refs_u = self.references(cx, cy, cw, ch, 1);
        let mut refs_v = self.references(cx, cy, cw, ch, 2);
        let max = self.frame.max_sample();
        let bd = self.frame.bit_depth;
        // 4:4:4 chroma reference samples are filtered like luma
        // (HM filterIntraReferenceSamples: isLuma || chFmt == CHROMA_444).
        // 4:2:0/4:2:2 chroma never filters.
        let chroma_filter = self.frame.chroma == 3
            && intra::wants_filter(
                mode,
                cw,
                ch,
                true,
                self.sps.data.flags.intra_smoothing_disabled_flag() != 0,
            );
        if chroma_filter {
            intra::filter_refs_in_place(&mut refs_u, cw, ch, true, false, bd);
            intra::filter_refs_in_place(&mut refs_v, cw, ch, true, false, bd);
        }
        let qp_u = chroma_qp(
            self.slice_qp,
            self.cb_qp_offset + self.cu_cb_adj,
            self.frame.bit_depth,
            self.frame.chroma,
        );
        let qp_v = chroma_qp(
            self.slice_qp,
            self.cr_qp_offset + self.cu_cr_adj,
            self.frame.bit_depth,
            self.frame.chroma,
        );
        let scale_u = if !has_u || self.tq_flag || (skip_u && cw.max(ch) > 4) {
            None
        } else {
            self.scaling_matrix(cw.max(ch), 1, true)
        };
        let scale_v = if !has_v || self.tq_flag || (skip_v && cw.max(ch) > 4) {
            None
        } else {
            self.scaling_matrix(cw.max(ch), 2, true)
        };
        let len = cw * ch;
        let tq = self.tq_flag;
        let rotate = self.sps.data.flags.transform_skip_rotation_enabled_flag() != 0;
        let tu = &mut *self.tu;
        let pred_u = &mut tu.pred_u[..len];
        let pred_v = &mut tu.pred_v[..len];
        intra::predict_into(&refs_u, cw, ch, mode, false, false, max, pred_u);
        intra::predict_into(&refs_v, cw, ch, mode, false, false, max, pred_v);
        let ccp_here = cw == ch && self.luma_res.len() == len && (cross[0] != 0 || cross[1] != 0);
        let mut use_u = has_u;
        let mut use_v = has_v;
        if use_u {
            let cu = &tu.coeff_u[off..off + len];
            let ru = &mut tu.res_u[..len];
            if tq {
                for (d, &v) in ru.iter_mut().zip(cu) {
                    *d = v.clamp(-32768, 32767);
                }
            } else {
                let dq = &mut tu.dq[..len];
                transform::dequant_into(cu, cw, ch, qp_u, scale_u, bd, dq);
                if skip_u {
                    transform::skip_scale_into(dq, cw.max(ch), bd, ru);
                } else {
                    transform::inverse_rect_into(dq, cw, ch, bd, ru);
                }
            }
            if cw == ch {
                rotate_skip_residual(ru, cw, skip_u || tq, true, rotate);
                rdpcm_residual(ru, cw, rdpcm[0]);
            }
        }
        if use_v {
            let cv = &tu.coeff_v[off..off + len];
            let rv = &mut tu.res_v[..len];
            if tq {
                for (d, &v) in rv.iter_mut().zip(cv) {
                    *d = v.clamp(-32768, 32767);
                }
            } else {
                let dq = &mut tu.dq[..len];
                transform::dequant_into(cv, cw, ch, qp_v, scale_v, bd, dq);
                if skip_v {
                    transform::skip_scale_into(dq, cw.max(ch), bd, rv);
                } else {
                    transform::inverse_rect_into(dq, cw, ch, bd, rv);
                }
            }
            if cw == ch {
                rotate_skip_residual(rv, cw, skip_v || tq, true, rotate);
                rdpcm_residual(rv, cw, rdpcm[1]);
            }
        }
        let ru = &mut tu.res_u[..len];
        let rv = &mut tu.res_v[..len];
        if ccp_here {
            if cross[0] != 0 && !use_u {
                ru.fill(0);
                use_u = true;
            }
            if cross[1] != 0 && !use_v {
                rv.fill(0);
                use_v = true;
            }
            for i in 0..len {
                // FFmpeg keeps the luma residual in an int16_t buffer before
                // scaling it for cross-component prediction (8.6.6).
                let ly = self.luma_res[i].clamp(-32768, 32767);
                if cross[0] != 0 {
                    ru[i] += (cross[0] * ly) >> 3;
                }
                if cross[1] != 0 {
                    rv[i] += (cross[1] * ly) >> 3;
                }
            }
        }
        if !use_u && !use_v {
            for yy in 0..ch {
                let du = &mut self.frame.u.row_mut(cy + yy)[cx..cx + cw];
                let dv = &mut self.frame.v.row_mut(cy + yy)[cx..cx + cw];
                let pu = &pred_u[yy * cw..][..cw];
                let pv = &pred_v[yy * cw..][..cw];
                crate::simd::clamp_pred_row(du, pu, max);
                crate::simd::clamp_pred_row(dv, pv, max);
            }
        } else {
            for yy in 0..ch {
                let du = &mut self.frame.u.row_mut(cy + yy)[cx..cx + cw];
                let dv = &mut self.frame.v.row_mut(cy + yy)[cx..cx + cw];
                let pu = &pred_u[yy * cw..][..cw];
                let pv = &pred_v[yy * cw..][..cw];
                if use_u {
                    let rrow = &ru[yy * cw..][..cw];
                    crate::simd::add_pred_res_row(du, pu, rrow, max);
                } else {
                    crate::simd::clamp_pred_row(du, pu, max);
                }
                if use_v {
                    let rrow = &rv[yy * cw..][..cw];
                    crate::simd::add_pred_res_row(dv, pv, rrow, max);
                } else {
                    crate::simd::clamp_pred_row(dv, pv, max);
                }
            }
        }
        Ok(())
    }
}

/// 8.6.2 inverse RDPCM: the transmitted coefficients are differences along
/// one axis; reconstruct them with a running sum, clipping each stored
/// residual to the 16-bit range (HM TComTrQuant::invRdpcmNxN).
fn rdpcm_residual(res: &mut [i32], size: usize, mode: u8) {
    match mode {
        1 => {
            for y in 0..size {
                let mut acc = res[y * size];
                for x in 1..size {
                    let at = y * size + x;
                    acc = acc.saturating_add(res[at]);
                    res[at] = acc.clamp(-32768, 32767);
                }
            }
        }
        2 => {
            for x in 0..size {
                let mut acc = res[x];
                for y in 1..size {
                    let at = y * size + x;
                    acc = acc.saturating_add(res[at]);
                    res[at] = acc.clamp(-32768, 32767);
                }
            }
        }
        _ => {}
    }
}

/// 8.6.3 transform-skip rotation: a 4x4 intra block with the range-extension
/// flag set stores the residual in reverse raster order (HM
/// TComTU::isNonTransformedResidualRotated / xITransformSkip).
fn rotate_skip_residual(res: &mut [i32], size: usize, skip: bool, intra: bool, enabled: bool) {
    if enabled && size == 4 && skip && intra {
        res.reverse();
    }
}

const QPEL: [[i16; 8]; 4] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [-1, 4, -10, 58, 17, -5, 1, 0],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [0, 1, -5, 17, 58, -10, 4, -1],
];
const EPEL: [[i16; 4]; 8] = [
    [0, 64, 0, 0],
    [-2, 58, 10, -2],
    [-4, 54, 16, -2],
    [-6, 46, 28, -4],
    [-4, 36, 36, -4],
    [-4, 28, 46, -6],
    [-2, 16, 54, -4],
    [-2, 10, 58, -2],
];

/// Interpolated luma samples in HEVC's 14-bit intermediate scale
/// (`14 - BitDepth` fractional bits), matching the FFmpeg qpel pipeline:
/// the horizontal pass drops `BitDepth - 8` bits and the vertical pass six.
#[allow(clippy::too_many_arguments)]
fn luma_pred_q(
    r: &RefPic,
    mv: (i16, i16),
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bd: u8,
    out: &mut Vec<i32>,
    mc: &mut McScratch,
) {
    // Motion compensation addresses the coded picture; the conformance
    // window only crops the output frame.
    let mx = (mv.0 & 3) as usize;
    let my = (mv.1 & 3) as usize;
    let bx = x as isize + (mv.0 >> 2) as isize;
    let by = y as isize + (mv.1 >> 2) as isize;
    interpolate::<8>(
        &r.frame.y,
        (bx, by, w, h),
        (mx != 0).then(|| &QPEL[mx]),
        (my != 0).then(|| &QPEL[my]),
        bd,
        out,
        mc,
    );
}

/// Separable `T`-tap interpolation of a `w`x`h` block whose integer position
/// is (`bx`, `by`), in the 14-bit intermediate scale: the first pass drops
/// `BitDepth - 8` bits and the second six. Out-of-picture samples repeat the
/// nearest edge sample. The tap window is gathered once (padded only at the
/// picture edge) and every pass is a plain multiply-accumulate over a row,
/// which the compiler vectorises; integer sums are exact, so the order of
/// accumulation cannot change a sample.
fn interpolate<const T: usize>(
    plane: &Plane,
    (bx, by, w, h): (isize, isize, usize, usize),
    fh: Option<&[i16; T]>,
    fv: Option<&[i16; T]>,
    bd: u8,
    out: &mut Vec<i32>,
    mc: &mut McScratch,
) {
    let before = T / 2 - 1;
    let (sw, sh) = (w + T - 1, h + T - 1);
    let ox = bx - before as isize;
    let oy = by - before as isize;
    let (pw, ph) = (plane.w as isize, plane.h as isize);
    let (src, stride): (&[u16], usize) =
        if ox >= 0 && oy >= 0 && ox + sw as isize <= pw && oy + sh as isize <= ph {
            (&plane.data[oy as usize * plane.w + ox as usize..], plane.w)
        } else {
            mc.pad.clear();
            mc.pad.resize(sw * sh, 0);
            for (j, out) in mc.pad.chunks_exact_mut(sw).enumerate() {
                let cy = (oy + j as isize).clamp(0, ph - 1) as usize;
                let row = &plane.data[cy * plane.w..cy * plane.w + plane.w];
                for (i, o) in out.iter_mut().enumerate() {
                    *o = row[(ox + i as isize).clamp(0, pw - 1) as usize];
                }
            }
            (&mc.pad[..], sw)
        };
    let drop = i32::from(bd) - 8;
    out.clear();
    out.resize(w * h, 0);
    match (fh, fv) {
        (None, None) => {
            let shift = 14 - i32::from(bd);
            for (j, o) in out.chunks_exact_mut(w).enumerate() {
                let row = &src[(j + before) * stride + before..][..w];
                for (o, &s) in o.iter_mut().zip(row) {
                    *o = i32::from(s) << shift;
                }
            }
        }
        (Some(f), None) => {
            for (j, o) in out.chunks_exact_mut(w).enumerate() {
                crate::simd::filter_h(&src[(j + before) * stride..][..sw], f, o, drop);
            }
        }
        (None, Some(f)) => {
            for (j, o) in out.chunks_exact_mut(w).enumerate() {
                let rows = std::array::from_fn(|k| &src[(j + k) * stride + before..][..w]);
                crate::simd::filter_v_u16(rows, f, o, drop);
            }
        }
        (Some(fh), Some(fv)) => {
            // The first pass fits 16 bits for every supported depth (HEVC
            // sizes its intermediate for that), so it is stored as i16.
            let row = &mut mc.row;
            row.clear();
            row.resize(w, 0);
            let tmp = &mut mc.tmp;
            tmp.clear();
            tmp.resize(sh * w, 0);
            for (j, t) in tmp.chunks_exact_mut(w).enumerate() {
                crate::simd::filter_h(&src[j * stride..][..sw], fh, row, drop);
                for (t, &v) in t.iter_mut().zip(row.iter()) {
                    *t = v as i16;
                }
            }
            for (j, o) in out.chunks_exact_mut(w).enumerate() {
                let rows = std::array::from_fn(|k| &tmp[(j + k) * w..][..w]);
                crate::simd::filter_v_i16(rows, fv, o, 6);
            }
        }
    }
}

/// Writes a uni-predicted `w`-wide block at (`x`, `y`).
#[allow(clippy::too_many_arguments)]
fn put_uni(
    plane: &mut Plane,
    x: usize,
    y: usize,
    w: usize,
    q: &[i32],
    (weight, offset, denom): (i32, i32, u32),
    weighted: bool,
    bd: u8,
) {
    let max = (1i32 << bd) - 1;
    let shift = 14 - i32::from(bd);
    let add = if shift > 0 { 1 << (shift - 1) } else { 0 };
    for (j, src) in q.chunks_exact(w).enumerate() {
        let row = &mut plane.row_mut(y + j)[x..x + w];
        if weighted {
            for (d, &v) in row.iter_mut().zip(src) {
                *d = uni_sample(v, weight, offset, denom, true, bd);
            }
        } else {
            crate::simd::put_uni_row(row, src, add, shift, max);
        }
    }
}

/// Writes a bi-predicted `w`-wide block at (`x`, `y`).
#[allow(clippy::too_many_arguments)]
fn put_bi(
    plane: &mut Plane,
    x: usize,
    y: usize,
    w: usize,
    q0: &[i32],
    q1: &[i32],
    (w0, o0, d0): (i32, i32, u32),
    (w1, o1, d1): (i32, i32, u32),
    weighted: bool,
    bd: u8,
) {
    let max = (1i32 << bd) - 1;
    let shift = 15 - i32::from(bd);
    let add = 1 << (shift - 1);
    for (j, (a, b)) in q0.chunks_exact(w).zip(q1.chunks_exact(w)).enumerate() {
        let row = &mut plane.row_mut(y + j)[x..x + w];
        if weighted {
            for (d, (&a, &b)) in row.iter_mut().zip(a.iter().zip(b)) {
                *d = bi_sample(a, b, w0, o0, w1, o1, d0.max(d1), true, bd);
            }
        } else {
            crate::simd::put_bi_row(row, a, b, add, shift, max);
        }
    }
}

/// Converts a 14-bit-scale prediction into the final sample. Weighted
/// uni-prediction applies the weight before the final rounding shift, as HM
/// `weightUnidir` does.
fn uni_sample(q: i32, weight: i32, offset: i32, denom: u32, weighted: bool, bit_depth: u8) -> u16 {
    let max = (1i32 << bit_depth) - 1;
    let bd = i32::from(bit_depth);
    if !weighted {
        let shift = 14 - bd;
        let add = if shift > 0 { 1 << (shift - 1) } else { 0 };
        return ((q + add) >> shift).clamp(0, max) as u16;
    }
    let shift = denom as i32 + 14 - bd;
    let add = if shift > 0 { 1i64 << (shift - 1) } else { 0 };
    let v =
        ((i64::from(q) * i64::from(weight) + add) >> shift) + i64::from(offset << (bit_depth - 8));
    v.clamp(0, i64::from(max)) as u16
}

/// Interpolated chroma samples in the same 14-bit intermediate scale.
#[allow(clippy::too_many_arguments)]
fn chroma_pred_q(
    r: &RefPic,
    mv: (i16, i16),
    (cx0, cy0, w, h): (usize, usize, usize, usize),
    comp: usize,
    sub: (usize, usize),
    bd: u8,
    out: &mut Vec<i32>,
    mc: &mut McScratch,
) {
    let plane = if comp == 0 { &r.frame.u } else { &r.frame.v };
    let fx = if sub.0 == 2 { 3 } else { 2 };
    let fy = if sub.1 == 2 { 3 } else { 2 };
    let mx = (mv.0 & ((1 << fx) - 1)) as usize;
    let my = (mv.1 & ((1 << fy) - 1)) as usize;
    // The 4-tap chroma filter bank is indexed in eighth-sample units. When
    // chroma is not subsampled on an axis (4:4:4 both, 4:2:2 vertical) the
    // quarter-sample fraction selects the even phases (HM filterHor/filterVer:
    // `frac << (1 - csx)`).
    let (px, py) = (mx << (3 - fx), my << (3 - fy));
    let bx = cx0 as isize + (mv.0 >> fx) as isize;
    let by = cy0 as isize + (mv.1 >> fy) as isize;
    interpolate::<4>(
        plane,
        (bx, by, w, h),
        (mx != 0).then(|| &EPEL[px]),
        (my != 0).then(|| &EPEL[py]),
        bd,
        out,
        mc,
    );
}

/// Combines two 14-bit-scale predictions. Weighted bi-prediction follows
/// HM/FFmpeg `put_hevc_qpel_bi_w_*`.
fn bi_sample(
    q0: i32,
    q1: i32,
    w0: i32,
    o0: i32,
    w1: i32,
    o1: i32,
    denom: u32,
    weighted: bool,
    bit_depth: u8,
) -> u16 {
    let max = (1i32 << bit_depth) - 1;
    let bd = i32::from(bit_depth);
    let shift = 15 - bd;
    if !weighted {
        let add = 1 << (shift - 1);
        return ((q0 + q1 + add) >> shift).clamp(0, max) as u16;
    }
    let log2_wd = denom as i32 + shift - 1;
    let ox0 = o0 << (bit_depth - 8);
    let ox1 = o1 << (bit_depth - 8);
    let num = i64::from(q0) * i64::from(w0)
        + i64::from(q1) * i64::from(w1)
        + (i64::from(ox0) + i64::from(ox1) + 1) * (1i64 << log2_wd);
    (num >> (log2_wd + 1)).clamp(0, i64::from(max)) as u16
}

fn scale_mv(mv: (i16, i16), td: i32, tb: i32) -> (i16, i16) {
    let clip8 = |v: i32| v.clamp(-128, 127);
    let td = clip8(td);
    let tb = clip8(tb);
    if td == 0 {
        return mv;
    }
    let tx = (0x4000 + (td.abs() / 2)) / td;
    let scale = ((tb * tx + 32) >> 6).clamp(-4096, 4095);
    let map = |v: i16| -> i16 {
        let p = scale * i32::from(v);
        ((p + 127 + i32::from(p < 0)) >> 8).clamp(-32768, 32767) as i16
    };
    (map(mv.0), map(mv.1))
}

fn mvd_decode(cabac: &mut Cabac) -> i32 {
    let mut ret = 2i32;
    let mut k = 1u32;
    while k < 16 && cabac.bypass() == 1 {
        ret += 1 << k;
        k += 1;
    }
    while k > 0 {
        k -= 1;
        ret += (cabac.bypass() as i32) << k;
    }
    if cabac.bypass() == 1 { -ret } else { ret }
}

fn coeff_remain(cabac: &mut Cabac, rice: u32) -> u32 {
    // `coeff_abs_level_remaining` is bounded by the 16-bit coefficient range
    // of 8-bit HEVC; malformed input must not overflow the prefix or shifts.
    let mut prefix = 0u32;
    while prefix < 24 && cabac.bypass() == 1 {
        prefix += 1;
    }
    if prefix >= 24 {
        return u32::MAX;
    }
    let value = if prefix < 3 {
        ((prefix as u64) << rice) + u64::from(cabac.bins(rice))
    } else {
        let n = prefix - 3 + rice;
        (((1u64 << (prefix - 3)) + 3 - 1) << rice) + u64::from(cabac.bins(n))
    };
    value.min(u64::from(u32::MAX)) as u32
}
