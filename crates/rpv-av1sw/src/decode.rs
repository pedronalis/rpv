//! Frame and tile decoding state with the block-level syntax of
//! specification section 5.11.
use crate::cdf::Cdfs;
use crate::frame::{LrPlane, Mi, NONE, Plane};
use crate::symbol::SymbolDecoder;
use crate::tables::*;
use rpv_av1::header::Header;
use rpv_av1::sequence::Sequence;
use rpv_core::{Error, Result};

pub(crate) fn clip3<T: PartialOrd>(lo: T, hi: T, v: T) -> T {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}
#[inline(always)]
pub(crate) fn round2(x: i32, n: u32) -> i32 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}
#[inline(always)]
pub(crate) fn round2_64(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}
#[inline(always)]
pub(crate) fn round2signed(x: i32, n: u32) -> i32 {
    if x >= 0 { round2(x, n) } else { -round2(-x, n) }
}
pub(crate) fn floor_log2(x: u32) -> u32 {
    31 - x.leading_zeros()
}
pub(crate) fn ceil_log2(x: u32) -> u32 {
    if x < 2 { 0 } else { floor_log2(x - 1) + 1 }
}

pub(crate) fn bw4(b: u8) -> usize {
    NUM_4X4_BLOCKS_WIDE[b as usize] as usize
}
pub(crate) fn bh4(b: u8) -> usize {
    NUM_4X4_BLOCKS_HIGH[b as usize] as usize
}
pub(crate) fn block_width(b: u8) -> usize {
    4 * bw4(b)
}
pub(crate) fn block_height(b: u8) -> usize {
    4 * bh4(b)
}

/// Everything needed to decode one frame. Field names follow the
/// specification's variables.
pub struct Fd {
    pub h: std::sync::Arc<Header>,
    pub bit_depth: u32,
    pub sub_x: usize,
    pub sub_y: usize,
    pub num_planes: usize,
    pub mi_rows: usize,
    pub mi_cols: usize,
    /// Stride of the 4x4 mode info arrays (aligned to superblocks + 1).
    pub mi_stride: usize,
    pub mi_alloc_rows: usize,
    pub frame_width: usize,
    pub frame_height: usize,
    pub upscaled_width: usize,
    pub sb128: bool,
    pub frame_is_intra: bool,
    pub allow_intrabc: bool,
    pub screen_content: bool,
    pub tx_mode: u32,
    pub reduced_tx_set: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_cdef: bool,
    // Segmentation.
    pub seg_enabled: bool,
    pub seg_update_map: bool,
    pub seg_temporal_update: bool,
    pub feature_enabled: [[bool; 8]; 8],
    pub feature_data: [[i32; 8]; 8],
    pub seg_id_pre_skip: bool,
    pub last_active_seg_id: usize,
    pub lossless_array: [bool; 8],
    pub seg_qm_level: [[u8; 8]; 3],
    pub coded_lossless: bool,
    pub delta_q_present: bool,
    pub delta_lf_present: bool,
    pub delta_lf_multi: bool,

    pub cur: [Plane; 3],
    pub mi: Vec<Mi>,
    pub inter_tx_sizes: Vec<u8>,
    pub tx_types: Vec<u8>,
    pub lf_tx_sizes: [Vec<u8>; 3],
    pub palette_colors: [Vec<[u16; 8]>; 2],
    pub prev_segment_ids: std::sync::Arc<Vec<u8>>,
    pub cdef_idx: Vec<i8>,
    pub lr: [LrPlane; 3],
    pub collect_lr_writes: bool,
    pub lr_written: Vec<(u8, usize)>,

    // Tile state.
    pub cdf: Box<Cdfs>,
    pub mi_row_start: usize,
    pub mi_row_end: usize,
    pub mi_col_start: usize,
    pub mi_col_end: usize,
    pub current_q_index: i32,
    pub delta_lf: [i32; 4],
    pub ref_sgr_xqd: [[i32; 2]; 3],
    pub ref_lr_wiener: [[[i32; 3]; 2]; 3],
    pub above_level: [Vec<u8>; 3],
    pub above_dc: [Vec<u8>; 3],
    pub above_seg_pred: Vec<u8>,
    pub left_level: [Vec<u8>; 3],
    pub left_dc: [Vec<u8>; 3],
    pub left_seg_pred: Vec<u8>,
    pub read_deltas: bool,
    pub block_decoded: [[[bool; 34]; 34]; 3],

    // Block state.
    pub b: Block,
    pub iv: crate::inter::InterState,
    pub quant: Vec<i32>,
    /// Dequantised coefficients (stride 64), kept all zero between blocks.
    pub dequant: Vec<i32>,
    pub residual_buf: Vec<i32>,
    pub plane_tx_type: u8,
    pub max_luma_w: usize,
    pub max_luma_h: usize,
    pub color_map_y: Vec<u8>,
    pub color_map_uv: Vec<u8>,
    /// Recorded reconstruction work per superblock row, and the row the
    /// current block belongs to.
    pub ops: Vec<crate::recon::RowOps>,
    pub op_row: usize,
}

/// Per-block syntax values.
#[derive(Clone, Copy, Default)]
pub struct Block {
    pub mi_row: usize,
    pub mi_col: usize,
    pub mi_size: u8,
    pub has_chroma: bool,
    pub avail_u: bool,
    pub avail_l: bool,
    pub avail_u_chroma: bool,
    pub avail_l_chroma: bool,
    pub segment_id: usize,
    pub skip: bool,
    pub skip_mode: bool,
    pub is_inter: bool,
    pub use_intrabc: bool,
    pub lossless: bool,
    pub y_mode: u8,
    pub uv_mode: u8,
    pub angle_delta_y: i32,
    pub angle_delta_uv: i32,
    pub use_filter_intra: bool,
    pub filter_intra_mode: u8,
    pub cfl_alpha_u: i32,
    pub cfl_alpha_v: i32,
    pub palette_size_y: usize,
    pub palette_size_uv: usize,
    pub palette_colors_y: [u16; 8],
    pub palette_colors_u: [u16; 8],
    pub palette_colors_v: [u16; 8],
    pub tx_size: u8,
    pub ref_frame: [i8; 2],
    pub mv: [[i32; 2]; 2],
    pub interp_filter: [u8; 2],
    pub motion_mode: u8,
    pub interintra: bool,
    pub interintra_mode: u8,
    pub comp_group_idx: u8,
    pub compound_idx: u8,
}

impl Fd {
    pub fn new(h: std::sync::Arc<Header>, s: std::sync::Arc<Sequence>) -> Result<Self> {
        Self::new_with_planes(h, s, true, false)
    }

    pub fn new_with_planes(
        h: std::sync::Arc<Header>,
        s: std::sync::Arc<Sequence>,
        with_cur: bool,
        collect_lr_writes: bool,
    ) -> Result<Self> {
        let mut fd = Self {
            bit_depth: 0,
            sub_x: 0,
            sub_y: 0,
            num_planes: 0,
            mi_rows: 0,
            mi_cols: 0,
            mi_stride: 0,
            mi_alloc_rows: 0,
            frame_width: 0,
            frame_height: 0,
            upscaled_width: 0,
            sb128: false,
            frame_is_intra: false,
            allow_intrabc: false,
            screen_content: false,
            tx_mode: 0,
            reduced_tx_set: false,
            enable_filter_intra: false,
            enable_intra_edge_filter: false,
            enable_cdef: false,
            seg_enabled: false,
            seg_update_map: false,
            seg_temporal_update: false,
            feature_enabled: [[false; 8]; 8],
            feature_data: [[0; 8]; 8],
            seg_id_pre_skip: false,
            last_active_seg_id: 0,
            lossless_array: [false; 8],
            seg_qm_level: [[0; 8]; 3],
            coded_lossless: true,
            delta_q_present: false,
            delta_lf_present: false,
            delta_lf_multi: false,
            cur: [Plane::default(), Plane::default(), Plane::default()],
            mi: Vec::new(),
            inter_tx_sizes: Vec::new(),
            tx_types: Vec::new(),
            lf_tx_sizes: [Vec::new(), Vec::new(), Vec::new()],
            palette_colors: [Vec::new(), Vec::new()],
            prev_segment_ids: std::sync::Arc::new(Vec::new()),
            cdef_idx: Vec::new(),
            lr: Default::default(),
            collect_lr_writes,
            lr_written: Vec::new(),
            cdf: Cdfs::new(0),
            mi_row_start: 0,
            mi_row_end: 0,
            mi_col_start: 0,
            mi_col_end: 0,
            current_q_index: 0,
            delta_lf: [0; 4],
            ref_sgr_xqd: [[0; 2]; 3],
            ref_lr_wiener: [[[0; 3]; 2]; 3],
            above_level: [Vec::new(), Vec::new(), Vec::new()],
            above_dc: [Vec::new(), Vec::new(), Vec::new()],
            above_seg_pred: Vec::new(),
            left_level: [Vec::new(), Vec::new(), Vec::new()],
            left_dc: [Vec::new(), Vec::new(), Vec::new()],
            left_seg_pred: Vec::new(),
            read_deltas: false,
            block_decoded: [[[false; 34]; 34]; 3],
            b: Block::default(),
            quant: vec![0; 1024],
            dequant: vec![0; 64 * 64],
            residual_buf: vec![0; 64 * 64],
            plane_tx_type: 0,
            max_luma_w: 0,
            max_luma_h: 0,
            color_map_y: vec![0; 64 * 64],
            color_map_uv: vec![0; 64 * 64],
            ops: Vec::new(),
            op_row: 0,
            iv: crate::inter::InterState::new(&h, &s, 0, 0),
            h: h.clone(),
        };
        fd.reset_for_frame(h, s, with_cur, collect_lr_writes);
        Ok(fd)
    }

    pub fn reset_for_frame(
        &mut self,
        h: std::sync::Arc<Header>,
        s: std::sync::Arc<Sequence>,
        with_cur: bool,
        collect_lr_writes: bool,
    ) {
        let mono = s.color.flags.mono_chrome() != 0;
        let sub_x = s.color.subsampling_x as usize;
        let sub_y = s.color.subsampling_y as usize;
        let frame_width = h.width as usize;
        let frame_height = h.height as usize;
        let mi_cols = 2 * frame_width.div_ceil(8);
        let mi_rows = 2 * frame_height.div_ceil(8);
        let sb128 = s.data.flags.use_128x128_superblock() != 0;
        // Superblock aligned plus one extra 4x4 column/row for the
        // neighbour reads of CDEF skip tests.
        let mi_stride = mi_cols.next_multiple_of(32) + 1;
        let mi_alloc_rows = mi_rows.next_multiple_of(32) + 1;
        let pw = (mi_stride - 1) * 4 + 160;
        let ph = (mi_alloc_rows - 1) * 4 + 160;
        let num_planes = if mono { 1 } else { 3 };
        for p in 0..3 {
            if with_cur && p == 0 {
                self.cur[p].ensure_zeroed(pw, ph);
            } else if with_cur && p < num_planes {
                self.cur[p].ensure_zeroed(pw >> sub_x, ph >> sub_y);
            } else {
                self.cur[p].clear_storage();
            }
        }
        let n = mi_stride * mi_alloc_rows;
        let d = &h.data;
        let fl = &d.flags;
        let mut fe = [[false; 8]; 8];
        let mut fdata = [[0i32; 8]; 8];
        let seg_enabled = fl.segmentation_enabled() != 0;
        let mut seg_id_pre_skip = false;
        let mut last_active = 0;
        if seg_enabled {
            for i in 0..8 {
                for j in 0..8 {
                    fe[i][j] = h.segmentation.FeatureEnabled[i] & (1 << j) != 0;
                    fdata[i][j] = h.segmentation.FeatureData[i][j] as i32;
                    if fe[i][j] {
                        last_active = i;
                        if j >= SEG_LVL_REF_FRAME as usize {
                            seg_id_pre_skip = true;
                        }
                    }
                }
            }
        }
        self.bit_depth = s.depth as u32;
        self.sub_x = sub_x;
        self.sub_y = sub_y;
        self.num_planes = num_planes;
        self.mi_rows = mi_rows;
        self.mi_cols = mi_cols;
        self.mi_stride = mi_stride;
        self.mi_alloc_rows = mi_alloc_rows;
        self.frame_width = frame_width;
        self.frame_height = frame_height;
        self.upscaled_width = h.upscaled as usize;
        self.sb128 = sb128;
        self.frame_is_intra = matches!(d.frame_type, 0 | 2);
        self.allow_intrabc = fl.allow_intrabc() != 0;
        self.screen_content = fl.allow_screen_content_tools() != 0;
        self.tx_mode = d.TxMode;
        self.reduced_tx_set = fl.reduced_tx_set() != 0;
        self.enable_filter_intra = s.data.flags.enable_filter_intra() != 0;
        self.enable_intra_edge_filter = s.data.flags.enable_intra_edge_filter() != 0;
        self.enable_cdef = s.data.flags.enable_cdef() != 0;
        self.seg_enabled = seg_enabled;
        self.seg_update_map = fl.segmentation_update_map() != 0;
        self.seg_temporal_update = fl.segmentation_temporal_update() != 0;
        self.feature_enabled = fe;
        self.feature_data = fdata;
        self.seg_id_pre_skip = seg_id_pre_skip;
        self.last_active_seg_id = last_active;
        self.lossless_array = [false; 8];
        self.seg_qm_level = [[0; 8]; 3];
        self.coded_lossless = true;
        self.delta_q_present = fl.delta_q_present() != 0;
        self.delta_lf_present = fl.delta_lf_present() != 0;
        self.delta_lf_multi = fl.delta_lf_multi() != 0;

        self.mi.resize(n, Mi::default());
        self.mi.fill(Mi::default());
        self.inter_tx_sizes.resize(n, 0);
        self.inter_tx_sizes.fill(0);
        self.tx_types.resize(n, 0);
        self.tx_types.fill(0);
        for p in 0..3 {
            self.lf_tx_sizes[p].resize(n, 0);
            self.lf_tx_sizes[p].fill(0);
        }
        for p in 0..2 {
            self.palette_colors[p].clear();
        }
        if let Some(prev) = std::sync::Arc::get_mut(&mut self.prev_segment_ids) {
            prev.resize(n, 0);
            prev.fill(0);
        } else {
            self.prev_segment_ids = std::sync::Arc::new(vec![0; n]);
        }
        self.cdef_idx.resize(n, -1);
        self.cdef_idx.fill(-1);
        self.collect_lr_writes = collect_lr_writes;
        self.lr_written.clear();
        self.mi_row_start = 0;
        self.mi_row_end = 0;
        self.mi_col_start = 0;
        self.mi_col_end = 0;
        self.current_q_index = 0;
        self.delta_lf = [0; 4];
        self.ref_sgr_xqd = [[0; 2]; 3];
        self.ref_lr_wiener = [[[0; 3]; 2]; 3];
        for p in 0..3 {
            self.above_level[p].resize(mi_stride + 32, 0);
            self.above_level[p].fill(0);
            self.above_dc[p].resize(mi_stride + 32, 0);
            self.above_dc[p].fill(0);
            self.left_level[p].resize(mi_alloc_rows + 32, 0);
            self.left_level[p].fill(0);
            self.left_dc[p].resize(mi_alloc_rows + 32, 0);
            self.left_dc[p].fill(0);
        }
        self.above_seg_pred.resize(mi_stride + 32, 0);
        self.above_seg_pred.fill(0);
        self.left_seg_pred.resize(mi_alloc_rows + 32, 0);
        self.left_seg_pred.fill(0);
        self.read_deltas = false;
        self.block_decoded = [[[false; 34]; 34]; 3];
        self.b = Block::default();
        self.quant.resize(1024, 0);
        self.quant.fill(0);
        self.dequant.resize(64 * 64, 0);
        self.dequant.fill(0);
        self.residual_buf.resize(64 * 64, 0);
        self.residual_buf.fill(0);
        self.plane_tx_type = 0;
        self.max_luma_w = 0;
        self.max_luma_h = 0;
        self.color_map_y.resize(64 * 64, 0);
        self.color_map_y.fill(0);
        self.color_map_uv.resize(64 * 64, 0);
        self.color_map_uv.fill(0);
        let op_rows = mi_rows.div_ceil(if sb128 { 32 } else { 16 });
        for row in self.ops.iter_mut().take(op_rows) {
            row.clear();
        }
        self.ops.resize_with(op_rows, Default::default);
        self.op_row = 0;
        self.iv.reset(&h, &s, mi_rows, mi_cols);
        self.h = h;

        for seg in 0..8 {
            let q = self.get_qindex(true, seg);
            let qd = &self.h.quant;
            self.lossless_array[seg] = q == 0
                && qd.DeltaQYDc == 0
                && qd.DeltaQUAc == 0
                && qd.DeltaQUDc == 0
                && qd.DeltaQVAc == 0
                && qd.DeltaQVDc == 0;
            if !self.lossless_array[seg] {
                self.coded_lossless = false;
            }
            if qd.flags.using_qmatrix() != 0 {
                if self.lossless_array[seg] {
                    self.seg_qm_level[0][seg] = 15;
                    self.seg_qm_level[1][seg] = 15;
                    self.seg_qm_level[2][seg] = 15;
                } else {
                    self.seg_qm_level[0][seg] = qd.qm_y;
                    self.seg_qm_level[1][seg] = qd.qm_u;
                    self.seg_qm_level[2][seg] = qd.qm_v;
                }
            }
        }
        self.setup_lr();
    }

    pub(crate) fn merge_tile_from(&mut self, tile: &mut Fd, tr: usize, tc: usize) {
        let r0 = self.h.tiles.rows[tr] as usize;
        let r1 = (self.h.tiles.rows[tr + 1] as usize).min(self.mi_rows);
        let c0 = self.h.tiles.cols[tc] as usize;
        let c1 = (self.h.tiles.cols[tc + 1] as usize).min(self.mi_cols);
        let s = self.mi_stride;
        let len = c1.saturating_sub(c0);
        for r in r0..r1 {
            let off = r * s + c0;
            self.mi[off..off + len].copy_from_slice(&tile.mi[off..off + len]);
            self.cdef_idx[off..off + len].copy_from_slice(&tile.cdef_idx[off..off + len]);
            for p in 0..self.num_planes {
                self.lf_tx_sizes[p][off..off + len]
                    .copy_from_slice(&tile.lf_tx_sizes[p][off..off + len]);
            }
        }
        for &(p, idx) in &tile.lr_written {
            let pu = p as usize;
            self.lr[pu].kind[idx] = tile.lr[pu].kind[idx];
            self.lr[pu].wiener[idx] = tile.lr[pu].wiener[idx];
            self.lr[pu].sgr_set[idx] = tile.lr[pu].sgr_set[idx];
            self.lr[pu].sgr_xqd[idx] = tile.lr[pu].sgr_xqd[idx];
        }
        let sb4 = if self.sb128 { 32 } else { 16 };
        let op_r0 = r0 / sb4;
        let op_r1 = r1.div_ceil(sb4);
        for sb_row in op_r0..op_r1 {
            let src = &mut tile.ops[sb_row];
            let dst = &mut self.ops[sb_row];
            if src.ops.is_empty() {
                continue;
            }
            let blk_base = dst.blocks.len() as u32;
            let coef_base = dst.coefs.len() as u32;
            let pal_base = dst.palette_data.len() as u32;
            dst.coefs.extend_from_slice(&src.coefs);
            dst.palette_data.extend_from_slice(&src.palette_data);
            for mut blk in src.blocks.drain(..) {
                if let Some(off) = &mut blk.color_map_y {
                    *off += pal_base;
                }
                if let Some(off) = &mut blk.color_map_uv {
                    *off += pal_base;
                }
                dst.blocks.push(blk);
            }
            for op in src.ops.drain(..) {
                match op {
                    crate::recon::Op::Block(idx) => {
                        dst.ops.push(crate::recon::Op::Block(idx + blk_base));
                    }
                    crate::recon::Op::Recon {
                        plane,
                        tx,
                        tx_type,
                        x,
                        y,
                        qindex,
                        start,
                        end,
                    } => {
                        dst.ops.push(crate::recon::Op::Recon {
                            plane,
                            tx,
                            tx_type,
                            x,
                            y,
                            qindex,
                            start: start + coef_base,
                            end: end + coef_base,
                        });
                    }
                    other => dst.ops.push(other),
                }
            }
        }
    }

    #[inline(always)]
    pub fn mi_at(&self, row: usize, col: usize) -> &Mi {
        &self.mi[row * self.mi_stride + col]
    }

    pub fn seg_feature_active_idx(&self, idx: usize, feature: i32) -> bool {
        self.seg_enabled && self.feature_enabled[idx][feature as usize]
    }
    pub fn seg_feature_active(&self, feature: i32) -> bool {
        self.seg_feature_active_idx(self.b.segment_id, feature)
    }

    pub fn get_qindex(&self, ignore_delta_q: bool, segment_id: usize) -> i32 {
        let base = self.h.quant.base_q_idx as i32;
        if self.seg_feature_active_idx(segment_id, SEG_LVL_ALT_Q) {
            let data = self.feature_data[segment_id][SEG_LVL_ALT_Q as usize];
            let mut q = base + data;
            if !ignore_delta_q && self.delta_q_present {
                q = self.current_q_index + data;
            }
            clip3(0, 255, q)
        } else if !ignore_delta_q && self.delta_q_present {
            self.current_q_index
        } else {
            base
        }
    }

    pub(crate) fn is_inside(&self, r: isize, c: isize) -> bool {
        c >= self.mi_col_start as isize
            && c < self.mi_col_end as isize
            && r >= self.mi_row_start as isize
            && r < self.mi_row_end as isize
    }

    fn setup_lr(&mut self) {
        let h = self.h.clone();
        for plane in 0..self.num_planes {
            let t = h.restoration.FrameRestorationType[plane];
            if t == 0 {
                self.lr[plane].unit_rows = 0;
                self.lr[plane].unit_cols = 0;
                continue;
            }
            let (sx, sy) = if plane == 0 {
                (0, 0)
            } else {
                (self.sub_x, self.sub_y)
            };
            let size = h.restoration.LoopRestorationSize[plane] as usize;
            let rows = count_units(size, round2(self.frame_height as i32, sy as u32) as usize);
            let cols = count_units(size, round2(self.upscaled_width as i32, sx as u32) as usize);
            let n = rows * cols;
            let lp = &mut self.lr[plane];
            lp.unit_rows = rows;
            lp.unit_cols = cols;
            lp.kind.resize(n, 0);
            lp.kind.fill(0);
            lp.wiener.resize(n, [[0; 3]; 2]);
            lp.wiener.fill([[0; 3]; 2]);
            lp.sgr_set.resize(n, 0);
            lp.sgr_set.fill(0);
            lp.sgr_xqd.resize(n, [0; 2]);
            lp.sgr_xqd.fill([0; 2]);
        }
    }

    /// Decodes one tile (decode_tile in section 5.11.2).
    pub fn decode_tile(
        &mut self,
        data: &[u8],
        tile_row: usize,
        tile_col: usize,
        refs: &crate::inter::Refs,
    ) -> Result<()> {
        let h = self.h.clone();
        self.mi_row_start = h.tiles.rows[tile_row] as usize;
        self.mi_row_end = (h.tiles.rows[tile_row + 1] as usize).min(self.mi_rows);
        self.mi_col_start = h.tiles.cols[tile_col] as usize;
        self.mi_col_end = (h.tiles.cols[tile_col + 1] as usize).min(self.mi_cols);
        self.current_q_index = h.quant.base_q_idx as i32;
        let mut sd = SymbolDecoder::new(data, h.data.flags.disable_cdf_update() != 0)?;
        // clear_above_context
        for p in 0..3 {
            self.above_level[p].fill(0);
            self.above_dc[p].fill(0);
        }
        self.above_seg_pred.fill(0);
        self.delta_lf = [0; 4];
        for plane in 0..self.num_planes {
            for pass in 0..2 {
                self.ref_sgr_xqd[plane][pass] = SGRPROJ_XQD_MID[pass] as i32;
                for i in 0..3 {
                    self.ref_lr_wiener[plane][pass][i] = WIENER_TAPS_MID[i] as i32;
                }
            }
        }
        let sb_size = if self.sb128 {
            BLOCK_128X128
        } else {
            BLOCK_64X64
        } as u8;
        let sb4 = bw4(sb_size);
        let mut r = self.mi_row_start;
        while r < self.mi_row_end {
            // clear_left_context
            for p in 0..3 {
                self.left_level[p].fill(0);
                self.left_dc[p].fill(0);
            }
            self.left_seg_pred.fill(0);
            self.op_row = r / sb4;
            let mut c = self.mi_col_start;
            while c < self.mi_col_end {
                self.read_deltas = self.delta_q_present;
                self.clear_cdef(r, c);
                self.clear_block_decoded_flags(r, c, sb4);
                self.read_lr(&mut sd, r, c, sb_size);
                self.decode_partition(&mut sd, refs, r, c, sb_size)?;
                c += sb4;
            }
            r += sb4;
        }
        if sd.overrun() {
            return Err(Error::Invalid("AV1 tile data overrun".into()));
        }
        Ok(())
    }

    fn clear_cdef(&mut self, r: usize, c: usize) {
        let s = self.mi_stride;
        self.cdef_idx[r * s + c] = -1;
        if self.sb128 {
            self.cdef_idx[r * s + c + 16] = -1;
            if r + 16 < self.mi_alloc_rows {
                self.cdef_idx[(r + 16) * s + c] = -1;
                self.cdef_idx[(r + 16) * s + c + 16] = -1;
            }
        }
    }

    fn clear_block_decoded_flags(&mut self, r: usize, c: usize, sb4: usize) {
        for plane in 0..self.num_planes {
            let (sx, sy) = if plane > 0 {
                (self.sub_x, self.sub_y)
            } else {
                (0, 0)
            };
            let sbw4 = ((self.mi_col_end - c) >> sx) as isize;
            let sbh4 = ((self.mi_row_end - r) >> sy) as isize;
            let bd = &mut self.block_decoded[plane];
            for y in -1..=((sb4 >> sy) as isize) {
                for x in -1..=((sb4 >> sx) as isize) {
                    let v = if y < 0 && x < sbw4 {
                        true
                    } else {
                        x < 0 && y < sbh4
                    };
                    bd[(y + 1) as usize][(x + 1) as usize] = v;
                }
            }
            bd[(sb4 >> sy) + 1][0] = false;
        }
    }

    fn read_lr(&mut self, sd: &mut SymbolDecoder, r: usize, c: usize, bsize: u8) {
        if self.allow_intrabc {
            return;
        }
        let w = bw4(bsize);
        let hh = bh4(bsize);
        let h = self.h.clone();
        for plane in 0..self.num_planes {
            if h.restoration.FrameRestorationType[plane] == 0 {
                continue;
            }
            let (sx, sy) = if plane == 0 {
                (0, 0)
            } else {
                (self.sub_x, self.sub_y)
            };
            let unit_size = h.restoration.LoopRestorationSize[plane] as usize;
            let unit_rows = self.lr[plane].unit_rows;
            let unit_cols = self.lr[plane].unit_cols;
            let row_start = (r * (4 >> sy) + unit_size - 1) / unit_size;
            let row_end = unit_rows.min(((r + hh) * (4 >> sy) + unit_size - 1) / unit_size);
            let (num, den) = if h.data.flags.use_superres() != 0 {
                ((4 >> sx) * (h.data.coded_denom as usize + 9), unit_size * 8)
            } else {
                (4 >> sx, unit_size)
            };
            let col_start = (c * num + den - 1) / den;
            let col_end = unit_cols.min(((c + w) * num + den - 1) / den);
            for ur in row_start..row_end {
                for uc in col_start..col_end {
                    self.read_lr_unit(sd, plane, ur, uc);
                }
            }
        }
    }

    fn read_lr_unit(&mut self, sd: &mut SymbolDecoder, plane: usize, ur: usize, uc: usize) {
        let frt = self.h.restoration.FrameRestorationType[plane] as i32;
        let rt = if frt == RESTORE_WIENER {
            if sd.symbol(&mut self.cdf.use_wiener) == 1 {
                RESTORE_WIENER
            } else {
                RESTORE_NONE
            }
        } else if frt == RESTORE_SGRPROJ {
            if sd.symbol(&mut self.cdf.use_sgrproj) == 1 {
                RESTORE_SGRPROJ
            } else {
                RESTORE_NONE
            }
        } else {
            sd.symbol(&mut self.cdf.restoration_type) as i32
        };
        let idx = ur * self.lr[plane].unit_cols + uc;
        if self.collect_lr_writes {
            self.lr_written.push((plane as u8, idx));
        }
        self.lr[plane].kind[idx] = rt as u8;
        if rt == RESTORE_WIENER {
            for pass in 0..2 {
                let first = if plane > 0 {
                    self.lr[plane].wiener[idx][pass][0] = 0;
                    1
                } else {
                    0
                };
                for j in first..3 {
                    let min = WIENER_TAPS_MIN[j] as i32;
                    let max = WIENER_TAPS_MAX[j] as i32;
                    let k = WIENER_TAPS_K[j] as u32;
                    let v =
                        signed_subexp_bool(sd, min, max + 1, k, self.ref_lr_wiener[plane][pass][j]);
                    self.lr[plane].wiener[idx][pass][j] = v;
                    self.ref_lr_wiener[plane][pass][j] = v;
                }
            }
        } else if rt == RESTORE_SGRPROJ {
            let set = sd.literal(SGRPROJ_PARAMS_BITS as u32) as usize;
            self.lr[plane].sgr_set[idx] = set as u8;
            for i in 0..2 {
                let radius = SGR_PARAMS[set][i * 2];
                let min = SGRPROJ_XQD_MIN[i] as i32;
                let max = SGRPROJ_XQD_MAX[i] as i32;
                let v = if radius != 0 {
                    signed_subexp_bool(
                        sd,
                        min,
                        max + 1,
                        SGRPROJ_PRJ_SUBEXP_K as u32,
                        self.ref_sgr_xqd[plane][i],
                    )
                } else if i == 1 {
                    clip3(
                        min,
                        max,
                        (1 << SGRPROJ_PRJ_BITS) - self.ref_sgr_xqd[plane][0],
                    )
                } else {
                    0
                };
                self.lr[plane].sgr_xqd[idx][i] = v;
                self.ref_sgr_xqd[plane][i] = v;
            }
        }
    }

    fn partition_cdf(&mut self, bsl: u8, ctx: usize) -> &mut [u16] {
        match bsl {
            1 => &mut self.cdf.partition_w8[ctx][..],
            2 => &mut self.cdf.partition_w16[ctx][..],
            3 => &mut self.cdf.partition_w32[ctx][..],
            4 => &mut self.cdf.partition_w64[ctx][..],
            _ => &mut self.cdf.partition_w128[ctx][..],
        }
    }

    fn decode_partition(
        &mut self,
        sd: &mut SymbolDecoder,
        refs: &crate::inter::Refs,
        r: usize,
        c: usize,
        bsize: u8,
    ) -> Result<()> {
        if r >= self.mi_rows || c >= self.mi_cols {
            return Ok(());
        }
        let avail_u = self.is_inside(r as isize - 1, c as isize);
        let avail_l = self.is_inside(r as isize, c as isize - 1);
        let num4 = bw4(bsize);
        let half = num4 >> 1;
        let quarter = half >> 1;
        let has_rows = (r + half) < self.mi_rows;
        let has_cols = (c + half) < self.mi_cols;
        let partition = if bsize < BLOCK_8X8 as u8 {
            PARTITION_NONE
        } else {
            let bsl = MI_WIDTH_LOG2[bsize as usize];
            let above = avail_u && MI_WIDTH_LOG2[self.mi_at(r - 1, c).mi_size as usize] < bsl;
            let left = avail_l && MI_HEIGHT_LOG2[self.mi_at(r, c - 1).mi_size as usize] < bsl;
            let ctx = left as usize * 2 + above as usize;
            if has_rows && has_cols {
                let cdf = self.partition_cdf(bsl, ctx);
                sd.symbol(cdf) as i32
            } else if has_cols {
                let pc = self.partition_cdf(bsl, ctx);
                let p = |i: i32| -> i32 {
                    let prev = if i == 0 { 0 } else { pc[i as usize - 1] as i32 };
                    pc[i as usize] as i32 - prev
                };
                let mut psum = p(PARTITION_VERT)
                    + p(PARTITION_SPLIT)
                    + p(PARTITION_HORZ_A)
                    + p(PARTITION_VERT_A)
                    + p(PARTITION_VERT_B);
                if bsize != BLOCK_128X128 as u8 {
                    psum += p(PARTITION_VERT_4);
                }
                let mut cdf = [((1 << 15) - psum) as u16, 1 << 15, 0];
                let save = sd.disable_update;
                sd.disable_update = true;
                let v = sd.symbol(&mut cdf);
                sd.disable_update = save;
                if v == 1 {
                    PARTITION_SPLIT
                } else {
                    PARTITION_HORZ
                }
            } else if has_rows {
                let pc = self.partition_cdf(bsl, ctx);
                let p = |i: i32| -> i32 {
                    let prev = if i == 0 { 0 } else { pc[i as usize - 1] as i32 };
                    pc[i as usize] as i32 - prev
                };
                let mut psum = p(PARTITION_HORZ)
                    + p(PARTITION_SPLIT)
                    + p(PARTITION_HORZ_A)
                    + p(PARTITION_HORZ_B)
                    + p(PARTITION_VERT_A);
                if bsize != BLOCK_128X128 as u8 {
                    psum += p(PARTITION_HORZ_4);
                }
                let mut cdf = [((1 << 15) - psum) as u16, 1 << 15, 0];
                let save = sd.disable_update;
                sd.disable_update = true;
                let v = sd.symbol(&mut cdf);
                sd.disable_update = save;
                if v == 1 {
                    PARTITION_SPLIT
                } else {
                    PARTITION_VERT
                }
            } else {
                PARTITION_SPLIT
            }
        };
        let sub = PARTITION_SUBSIZE[partition as usize][bsize as usize];
        let split = PARTITION_SUBSIZE[PARTITION_SPLIT as usize][bsize as usize];
        if sub == BLOCK_INVALID as u8 {
            return Err(Error::Invalid("AV1 invalid partition".into()));
        }
        match partition {
            PARTITION_NONE => self.decode_block(sd, refs, r, c, sub)?,
            PARTITION_HORZ => {
                self.decode_block(sd, refs, r, c, sub)?;
                if has_rows {
                    self.decode_block(sd, refs, r + half, c, sub)?;
                }
            }
            PARTITION_VERT => {
                self.decode_block(sd, refs, r, c, sub)?;
                if has_cols {
                    self.decode_block(sd, refs, r, c + half, sub)?;
                }
            }
            PARTITION_SPLIT => {
                self.decode_partition(sd, refs, r, c, sub)?;
                self.decode_partition(sd, refs, r, c + half, sub)?;
                self.decode_partition(sd, refs, r + half, c, sub)?;
                self.decode_partition(sd, refs, r + half, c + half, sub)?;
            }
            PARTITION_HORZ_A => {
                self.decode_block(sd, refs, r, c, split)?;
                self.decode_block(sd, refs, r, c + half, split)?;
                self.decode_block(sd, refs, r + half, c, sub)?;
            }
            PARTITION_HORZ_B => {
                self.decode_block(sd, refs, r, c, sub)?;
                self.decode_block(sd, refs, r + half, c, split)?;
                self.decode_block(sd, refs, r + half, c + half, split)?;
            }
            PARTITION_VERT_A => {
                self.decode_block(sd, refs, r, c, split)?;
                self.decode_block(sd, refs, r + half, c, split)?;
                self.decode_block(sd, refs, r, c + half, sub)?;
            }
            PARTITION_VERT_B => {
                self.decode_block(sd, refs, r, c, sub)?;
                self.decode_block(sd, refs, r, c + half, split)?;
                self.decode_block(sd, refs, r + half, c + half, split)?;
            }
            PARTITION_HORZ_4 => {
                for i in 0..4 {
                    if i < 3 || r + quarter * 3 < self.mi_rows {
                        self.decode_block(sd, refs, r + quarter * i, c, sub)?;
                    }
                }
            }
            _ => {
                for i in 0..4 {
                    if i < 3 || c + quarter * 3 < self.mi_cols {
                        self.decode_block(sd, refs, r, c + quarter * i, sub)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn decode_block(
        &mut self,
        sd: &mut SymbolDecoder,
        refs: &crate::inter::Refs,
        r: usize,
        c: usize,
        sub: u8,
    ) -> Result<()> {
        let bw = bw4(sub);
        let bh = bh4(sub);
        let mut b = Block {
            mi_row: r,
            mi_col: c,
            mi_size: sub,
            ..Default::default()
        };
        b.has_chroma = if bh == 1 && self.sub_y != 0 && (r & 1) == 0 {
            false
        } else if bw == 1 && self.sub_x != 0 && (c & 1) == 0 {
            false
        } else {
            self.num_planes > 1
        };
        b.avail_u = self.is_inside(r as isize - 1, c as isize);
        b.avail_l = self.is_inside(r as isize, c as isize - 1);
        b.avail_u_chroma = b.avail_u;
        b.avail_l_chroma = b.avail_l;
        if b.has_chroma {
            if self.sub_y != 0 && bh == 1 {
                b.avail_u_chroma = self.is_inside(r as isize - 2, c as isize);
            }
            if self.sub_x != 0 && bw == 1 {
                b.avail_l_chroma = self.is_inside(r as isize, c as isize - 2);
            }
        } else {
            b.avail_u_chroma = false;
            b.avail_l_chroma = false;
        }
        self.b = b;
        if self.frame_is_intra {
            self.intra_frame_mode_info(sd, refs)?;
        } else {
            self.inter_frame_mode_info(sd, refs)?;
        }
        self.palette_tokens(sd);
        self.read_block_tx_size(sd);
        if self.b.skip {
            self.reset_block_context(bw, bh);
        }
        let is_compound = self.b.ref_frame[1] > INTRA_FRAME as i8;
        let rows = bh.min(self.mi_alloc_rows - r);
        let cols = bw.min(self.mi_stride - c);
        for y in 0..rows {
            for x in 0..cols {
                let b = &self.b;
                let m = &mut self.mi[(r + y) * self.mi_stride + c + x];
                m.y_mode = b.y_mode;
                if b.ref_frame[0] == INTRA_FRAME as i8 && b.has_chroma {
                    m.uv_mode = b.uv_mode;
                }
                m.ref_frame = b.ref_frame;
                m.written = true;
                if b.is_inter {
                    if !b.use_intrabc {
                        m.comp_group_idx = b.comp_group_idx;
                        m.compound_idx = b.compound_idx;
                    }
                    m.interp_filter = b.interp_filter;
                    m.mv[0] = b.mv[0];
                    if is_compound {
                        m.mv[1] = b.mv[1];
                    }
                }
                m.motion_mode = b.motion_mode;
                m.interintra = b.interintra;
            }
        }
        self.record_block();
        if self.b.is_inter {
            let avail = self.interintra_avail();
            self.push_op(crate::recon::Op::Inter(avail));
        }
        self.residual(sd)?;
        if self.b.palette_size_y > 0 && self.palette_colors[0].len() < self.mi.len() {
            self.palette_colors[0].resize(self.mi.len(), [0; 8]);
        }
        if self.b.palette_size_uv > 0 && self.palette_colors[1].len() < self.mi.len() {
            self.palette_colors[1].resize(self.mi.len(), [0; 8]);
        }
        for y in 0..rows {
            for x in 0..cols {
                let idx = (r + y) * self.mi_stride + c + x;
                let b = &self.b;
                let m = &mut self.mi[idx];
                m.is_inter = b.is_inter;
                m.skip_mode = b.skip_mode;
                m.skip = b.skip;
                m.tx_size = b.tx_size;
                m.mi_size = b.mi_size;
                m.segment_id = b.segment_id as u8;
                m.palette_size = [b.palette_size_y as u8, b.palette_size_uv as u8];
                for i in 0..4 {
                    m.delta_lf[i] = self.delta_lf[i] as i8;
                }
                if b.palette_size_y > 0 {
                    self.palette_colors[0][idx] = b.palette_colors_y;
                }
                if b.palette_size_uv > 0 {
                    self.palette_colors[1][idx] = b.palette_colors_u;
                }
            }
        }
        Ok(())
    }

    fn reset_block_context(&mut self, bw: usize, bh: usize) {
        let b = &self.b;
        for plane in 0..1 + 2 * b.has_chroma as usize {
            let (sx, sy) = if plane > 0 {
                (self.sub_x, self.sub_y)
            } else {
                (0, 0)
            };
            for i in (b.mi_col >> sx)..((b.mi_col + bw) >> sx) {
                self.above_level[plane][i] = 0;
                self.above_dc[plane][i] = 0;
            }
            for i in (b.mi_row >> sy)..((b.mi_row + bh) >> sy) {
                self.left_level[plane][i] = 0;
                self.left_dc[plane][i] = 0;
            }
        }
    }

    fn intra_frame_mode_info(
        &mut self,
        sd: &mut SymbolDecoder,
        refs: &crate::inter::Refs,
    ) -> Result<()> {
        self.b.skip = false;
        if self.seg_id_pre_skip {
            self.intra_segment_id(sd);
        }
        self.b.skip_mode = false;
        self.read_skip(sd);
        if !self.seg_id_pre_skip {
            self.intra_segment_id(sd);
        }
        self.read_cdef(sd);
        self.read_delta_qindex(sd);
        self.read_delta_lf(sd);
        self.read_deltas = false;
        self.b.ref_frame = [INTRA_FRAME as i8, NONE];
        self.b.use_intrabc = if self.allow_intrabc {
            sd.symbol(&mut self.cdf.intrabc) == 1
        } else {
            false
        };
        if self.b.use_intrabc {
            self.b.is_inter = true;
            self.b.y_mode = DC_PRED as u8;
            self.b.uv_mode = DC_PRED as u8;
            self.b.motion_mode = SIMPLE as u8;
            self.b.palette_size_y = 0;
            self.b.palette_size_uv = 0;
            self.b.interp_filter = [BILINEAR as u8; 2];
            self.intrabc_mv(sd, refs)?;
        } else {
            self.b.is_inter = false;
            let above = if self.b.avail_u {
                self.mi_at(self.b.mi_row - 1, self.b.mi_col).y_mode
            } else {
                DC_PRED as u8
            };
            let left = if self.b.avail_l {
                self.mi_at(self.b.mi_row, self.b.mi_col - 1).y_mode
            } else {
                DC_PRED as u8
            };
            let a = INTRA_MODE_CONTEXT[above as usize] as usize;
            let l = INTRA_MODE_CONTEXT[left as usize] as usize;
            self.b.y_mode = sd.symbol(&mut self.cdf.intra_frame_y_mode[a][l]) as u8;
            self.intra_mode_tail(sd);
        }
        Ok(())
    }

    /// Shared tail of intra_frame_mode_info and intra_block_mode_info.
    pub(crate) fn intra_mode_tail(&mut self, sd: &mut SymbolDecoder) {
        self.intra_angle_info_y(sd);
        if self.b.has_chroma {
            let ms = self.b.mi_size;
            let cfl_allowed = if self.b.lossless
                && SUBSAMPLED_SIZE[ms as usize][self.sub_x][self.sub_y] == BLOCK_4X4 as u8
            {
                true
            } else {
                !self.b.lossless && block_width(ms).max(block_height(ms)) <= 32
            };
            let y = self.b.y_mode as usize;
            self.b.uv_mode = if cfl_allowed {
                sd.symbol(&mut self.cdf.uv_mode_cfl_allowed[y]) as u8
            } else {
                sd.symbol(&mut self.cdf.uv_mode_cfl_not_allowed[y]) as u8
            };
            if self.b.uv_mode == UV_CFL_PRED as u8 {
                self.read_cfl_alphas(sd);
            }
            self.intra_angle_info_uv(sd);
        }
        self.b.palette_size_y = 0;
        self.b.palette_size_uv = 0;
        let ms = self.b.mi_size;
        if ms >= BLOCK_8X8 as u8
            && block_width(ms) <= 64
            && block_height(ms) <= 64
            && self.screen_content
        {
            self.palette_mode_info(sd);
        }
        self.filter_intra_mode_info(sd);
    }

    fn intra_segment_id(&mut self, sd: &mut SymbolDecoder) {
        if self.seg_enabled {
            self.read_segment_id(sd);
        } else {
            self.b.segment_id = 0;
        }
        self.b.lossless = self.lossless_array[self.b.segment_id];
    }

    pub(crate) fn read_segment_id(&mut self, sd: &mut SymbolDecoder) {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let seg = |s: &Self, rr: usize, cc: usize| s.mi_at(rr, cc).segment_id as i32;
        let prev_ul = if self.b.avail_u && self.b.avail_l {
            seg(self, r - 1, c - 1)
        } else {
            -1
        };
        let prev_u = if self.b.avail_u {
            seg(self, r - 1, c)
        } else {
            -1
        };
        let prev_l = if self.b.avail_l {
            seg(self, r, c - 1)
        } else {
            -1
        };
        let pred = if prev_u == -1 {
            if prev_l == -1 { 0 } else { prev_l }
        } else if prev_l == -1 {
            prev_u
        } else if prev_ul == prev_u {
            prev_u
        } else {
            prev_l
        };
        if self.b.skip {
            self.b.segment_id = pred as usize;
        } else {
            let ctx = if prev_ul < 0 {
                0
            } else if prev_ul == prev_u && prev_ul == prev_l {
                2
            } else if prev_ul == prev_u || prev_ul == prev_l || prev_u == prev_l {
                1
            } else {
                0
            };
            let v = sd.symbol(&mut self.cdf.segment_id[ctx]) as i32;
            let max = self.last_active_seg_id as i32 + 1;
            self.b.segment_id = clip3(0, 7, neg_deinterleave(v, pred, max)) as usize;
        }
    }

    pub(crate) fn read_skip(&mut self, sd: &mut SymbolDecoder) {
        if self.seg_id_pre_skip && self.seg_feature_active(SEG_LVL_SKIP) {
            self.b.skip = true;
        } else {
            let mut ctx = 0;
            if self.b.avail_u {
                ctx += self.mi_at(self.b.mi_row - 1, self.b.mi_col).skip as usize;
            }
            if self.b.avail_l {
                ctx += self.mi_at(self.b.mi_row, self.b.mi_col - 1).skip as usize;
            }
            self.b.skip = sd.symbol(&mut self.cdf.skip[ctx]) == 1;
        }
    }

    pub(crate) fn read_cdef(&mut self, sd: &mut SymbolDecoder) {
        if self.b.skip || self.coded_lossless || !self.enable_cdef || self.allow_intrabc {
            return;
        }
        let r = self.b.mi_row & !15;
        let c = self.b.mi_col & !15;
        let s = self.mi_stride;
        if self.cdef_idx[r * s + c] == -1 {
            let v = sd.literal(self.h.cdef.cdef_bits as u32) as i8;
            self.cdef_idx[r * s + c] = v;
            let w4 = bw4(self.b.mi_size);
            let h4 = bh4(self.b.mi_size);
            let mut i = r;
            while i < r + h4 {
                let mut j = c;
                while j < c + w4 {
                    self.cdef_idx[i * s + j] = v;
                    j += 16;
                }
                i += 16;
            }
        }
    }

    pub(crate) fn read_delta_qindex(&mut self, sd: &mut SymbolDecoder) {
        let sb = if self.sb128 {
            BLOCK_128X128
        } else {
            BLOCK_64X64
        } as u8;
        if self.b.mi_size == sb && self.b.skip {
            return;
        }
        if self.read_deltas {
            let mut abs = sd.symbol(&mut self.cdf.delta_q) as i32;
            if abs == DELTA_Q_SMALL {
                let rem = sd.literal(3) + 1;
                let bits = sd.literal(rem) as i32;
                abs = bits + (1 << rem) + 1;
            }
            if abs != 0 {
                let sign = sd.literal(1) != 0;
                let reduced = if sign { -abs } else { abs };
                self.current_q_index = clip3(
                    1,
                    255,
                    self.current_q_index + (reduced << self.h.data.delta_q_res),
                );
            }
        }
    }

    pub(crate) fn read_delta_lf(&mut self, sd: &mut SymbolDecoder) {
        let sb = if self.sb128 {
            BLOCK_128X128
        } else {
            BLOCK_64X64
        } as u8;
        if self.b.mi_size == sb && self.b.skip {
            return;
        }
        if self.read_deltas && self.delta_lf_present {
            let count = if self.delta_lf_multi {
                if self.num_planes > 1 { 4 } else { 2 }
            } else {
                1
            };
            for i in 0..count {
                let abs = if self.delta_lf_multi {
                    sd.symbol(&mut self.cdf.delta_lf_multi[i])
                } else {
                    sd.symbol(&mut self.cdf.delta_lf)
                } as i32;
                let abs = if abs == DELTA_LF_SMALL {
                    let n = sd.literal(3) + 1;
                    let bits = sd.literal(n) as i32;
                    bits + (1 << n) + 1
                } else {
                    abs
                };
                if abs != 0 {
                    let sign = sd.literal(1) != 0;
                    let reduced = if sign { -abs } else { abs };
                    self.delta_lf[i] = clip3(
                        -MAX_LOOP_FILTER,
                        MAX_LOOP_FILTER,
                        self.delta_lf[i] + (reduced << self.h.data.delta_lf_res),
                    );
                }
            }
        }
    }

    fn get_above_tx_width(&self, row: usize, col: usize) -> usize {
        if row == self.b.mi_row {
            if !self.b.avail_u {
                return 64;
            }
            let m = self.mi_at(row - 1, col);
            if m.skip && m.is_inter {
                return block_width(m.mi_size);
            }
        }
        TX_WIDTH[self.inter_tx_sizes[(row - 1) * self.mi_stride + col] as usize] as usize
    }

    fn get_left_tx_height(&self, row: usize, col: usize) -> usize {
        if col == self.b.mi_col {
            if !self.b.avail_l {
                return 64;
            }
            let m = self.mi_at(row, col - 1);
            if m.skip && m.is_inter {
                return block_height(m.mi_size);
            }
        }
        TX_HEIGHT[self.inter_tx_sizes[row * self.mi_stride + col - 1] as usize] as usize
    }

    fn read_tx_size(&mut self, sd: &mut SymbolDecoder, allow_select: bool) {
        if self.b.lossless {
            self.b.tx_size = TX_4X4 as u8;
            return;
        }
        let ms = self.b.mi_size as usize;
        let max_rect = MAX_TX_SIZE_RECT[ms];
        let max_depth = MAX_TX_DEPTH_TABLE[ms];
        self.b.tx_size = max_rect;
        if ms > BLOCK_4X4 as usize && allow_select && self.tx_mode == TX_MODE_SELECT as u32 {
            let (r, c) = (self.b.mi_row, self.b.mi_col);
            let max_w = TX_WIDTH[max_rect as usize] as usize;
            let max_h = TX_HEIGHT[max_rect as usize] as usize;
            let above_w = if self.b.avail_u && self.mi_at(r - 1, c).is_inter {
                block_width(self.mi_at(r - 1, c).mi_size)
            } else if self.b.avail_u {
                self.get_above_tx_width(r, c)
            } else {
                0
            };
            let left_h = if self.b.avail_l && self.mi_at(r, c - 1).is_inter {
                block_height(self.mi_at(r, c - 1).mi_size)
            } else if self.b.avail_l {
                self.get_left_tx_height(r, c)
            } else {
                0
            };
            let ctx = (above_w >= max_w) as usize + (left_h >= max_h) as usize;
            let depth = match max_depth {
                4 => sd.symbol(&mut self.cdf.tx_64x64[ctx]),
                3 => sd.symbol(&mut self.cdf.tx_32x32[ctx]),
                2 => sd.symbol(&mut self.cdf.tx_16x16[ctx]),
                _ => sd.symbol(&mut self.cdf.tx_8x8[ctx]),
            };
            for _ in 0..depth {
                self.b.tx_size = SPLIT_TX_SIZE[self.b.tx_size as usize];
            }
        }
    }

    fn read_block_tx_size(&mut self, sd: &mut SymbolDecoder) {
        let ms = self.b.mi_size;
        let bw = bw4(ms);
        let bh = bh4(ms);
        let (r0, c0) = (self.b.mi_row, self.b.mi_col);
        if self.tx_mode == TX_MODE_SELECT as u32
            && ms > BLOCK_4X4 as u8
            && self.b.is_inter
            && !self.b.skip
            && !self.b.lossless
        {
            let max = MAX_TX_SIZE_RECT[ms as usize];
            let tw = TX_WIDTH[max as usize] as usize / 4;
            let th = TX_HEIGHT[max as usize] as usize / 4;
            let mut row = r0;
            while row < r0 + bh {
                let mut col = c0;
                while col < c0 + bw {
                    self.read_var_tx_size(sd, row, col, max, 0);
                    col += tw;
                }
                row += th;
            }
        } else {
            self.read_tx_size(sd, !self.b.skip || !self.b.is_inter);
            let rows = bh.min(self.mi_alloc_rows - r0);
            let cols = bw.min(self.mi_stride - c0);
            for row in r0..r0 + rows {
                for col in c0..c0 + cols {
                    self.inter_tx_sizes[row * self.mi_stride + col] = self.b.tx_size;
                }
            }
        }
    }

    fn read_var_tx_size(
        &mut self,
        sd: &mut SymbolDecoder,
        row: usize,
        col: usize,
        tx: u8,
        depth: u32,
    ) {
        if row >= self.mi_rows || col >= self.mi_cols {
            return;
        }
        let split = if tx == TX_4X4 as u8 || depth == MAX_VARTX_DEPTH as u32 {
            false
        } else {
            let above = self.get_above_tx_width(row, col) < TX_WIDTH[tx as usize] as usize;
            let left = self.get_left_tx_height(row, col) < TX_HEIGHT[tx as usize] as usize;
            let ms = self.b.mi_size;
            let size = 64.min(block_width(ms).max(block_height(ms)));
            let max_tx = find_tx_size(size, size);
            let sqr_up = TX_SIZE_SQR_UP[tx as usize] as usize;
            let ctx = (sqr_up != max_tx) as usize * 3
                + (TX_SIZES as usize - 1 - max_tx) * 6
                + above as usize
                + left as usize;
            sd.symbol(&mut self.cdf.txfm_split[ctx]) == 1
        };
        let w4 = TX_WIDTH[tx as usize] as usize / 4;
        let h4 = TX_HEIGHT[tx as usize] as usize / 4;
        if split {
            let sub = SPLIT_TX_SIZE[tx as usize];
            let sw = TX_WIDTH[sub as usize] as usize / 4;
            let sh = TX_HEIGHT[sub as usize] as usize / 4;
            let mut i = 0;
            while i < h4 {
                let mut j = 0;
                while j < w4 {
                    self.read_var_tx_size(sd, row + i, col + j, sub, depth + 1);
                    j += sw;
                }
                i += sh;
            }
        } else {
            for i in 0..h4 {
                for j in 0..w4 {
                    if row + i < self.mi_alloc_rows && col + j < self.mi_stride {
                        self.inter_tx_sizes[(row + i) * self.mi_stride + col + j] = tx;
                    }
                }
            }
            self.b.tx_size = tx;
        }
    }

    fn intra_angle_info_y(&mut self, sd: &mut SymbolDecoder) {
        self.b.angle_delta_y = 0;
        if self.b.mi_size >= BLOCK_8X8 as u8 && is_directional(self.b.y_mode) {
            let v = sd.symbol(&mut self.cdf.angle_delta[self.b.y_mode as usize - V_PRED as usize])
                as i32;
            self.b.angle_delta_y = v - MAX_ANGLE_DELTA;
        }
    }

    fn intra_angle_info_uv(&mut self, sd: &mut SymbolDecoder) {
        self.b.angle_delta_uv = 0;
        if self.b.mi_size >= BLOCK_8X8 as u8 && is_directional(self.b.uv_mode) {
            let v = sd.symbol(&mut self.cdf.angle_delta[self.b.uv_mode as usize - V_PRED as usize])
                as i32;
            self.b.angle_delta_uv = v - MAX_ANGLE_DELTA;
        }
    }

    fn read_cfl_alphas(&mut self, sd: &mut SymbolDecoder) {
        let signs = sd.symbol(&mut self.cdf.cfl_sign) as i32;
        let sign_u = (signs + 1) / 3;
        let sign_v = (signs + 1) % 3;
        // CFL_SIGN_ZERO = 0, CFL_SIGN_NEG = 1, CFL_SIGN_POS = 2.
        self.b.cfl_alpha_u = if sign_u != 0 {
            let ctx = ((sign_u - 1) * 3 + sign_v) as usize;
            let a = 1 + sd.symbol(&mut self.cdf.cfl_alpha[ctx]) as i32;
            if sign_u == 1 { -a } else { a }
        } else {
            0
        };
        self.b.cfl_alpha_v = if sign_v != 0 {
            let ctx = ((sign_v - 1) * 3 + sign_u) as usize;
            let a = 1 + sd.symbol(&mut self.cdf.cfl_alpha[ctx]) as i32;
            if sign_v == 1 { -a } else { a }
        } else {
            0
        };
    }

    fn get_palette_cache(&self, plane: usize) -> Vec<u16> {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let above_n = if (r * 4) % 64 != 0 {
            self.mi_at(r - 1, c).palette_size[plane] as usize
        } else {
            0
        };
        let left_n = if self.b.avail_l {
            self.mi_at(r, c - 1).palette_size[plane] as usize
        } else {
            0
        };
        let above = if above_n > 0 {
            self.palette_colors[plane][(r - 1) * self.mi_stride + c]
        } else {
            [0; 8]
        };
        let left = if left_n > 0 {
            self.palette_colors[plane][r * self.mi_stride + c - 1]
        } else {
            [0; 8]
        };
        let (mut ai, mut li) = (0, 0);
        let mut cache: Vec<u16> = Vec::with_capacity(16);
        while ai < above_n && li < left_n {
            let a = above[ai];
            let l = left[li];
            if l < a {
                if cache.last() != Some(&l) {
                    cache.push(l);
                }
                li += 1;
            } else {
                if cache.last() != Some(&a) {
                    cache.push(a);
                }
                ai += 1;
                if l == a {
                    li += 1;
                }
            }
        }
        while ai < above_n {
            let v = above[ai];
            ai += 1;
            if cache.last() != Some(&v) {
                cache.push(v);
            }
        }
        while li < left_n {
            let v = left[li];
            li += 1;
            if cache.last() != Some(&v) {
                cache.push(v);
            }
        }
        cache
    }

    fn palette_mode_info(&mut self, sd: &mut SymbolDecoder) {
        let ms = self.b.mi_size as usize;
        let bsize_ctx = (MI_WIDTH_LOG2[ms] + MI_HEIGHT_LOG2[ms]) as usize - 2;
        let bd = self.bit_depth;
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        if self.b.y_mode == DC_PRED as u8 {
            let mut ctx = 0;
            if self.b.avail_u && self.mi_at(r - 1, c).palette_size[0] > 0 {
                ctx += 1;
            }
            if self.b.avail_l && self.mi_at(r, c - 1).palette_size[0] > 0 {
                ctx += 1;
            }
            if sd.symbol(&mut self.cdf.palette_y_mode[bsize_ctx][ctx]) == 1 {
                let n = sd.symbol(&mut self.cdf.palette_y_size[bsize_ctx]) + 2;
                self.b.palette_size_y = n;
                let colors = self.read_palette_colors(sd, 0, n, bd);
                self.b.palette_colors_y = colors;
            }
        }
        if self.b.has_chroma && self.b.uv_mode == DC_PRED as u8 {
            let ctx = (self.b.palette_size_y > 0) as usize;
            if sd.symbol(&mut self.cdf.palette_uv_mode[ctx]) == 1 {
                let n = sd.symbol(&mut self.cdf.palette_uv_size[bsize_ctx]) + 2;
                self.b.palette_size_uv = n;
                let colors = self.read_palette_colors(sd, 1, n, bd);
                self.b.palette_colors_u = colors;
                let mut v = [0u16; 8];
                if sd.literal(1) != 0 {
                    let min_bits = bd - 4;
                    let max_val = 1i32 << bd;
                    let bits = min_bits + sd.literal(2);
                    v[0] = sd.literal(bd) as u16;
                    for idx in 1..n {
                        let mut delta = sd.literal(bits) as i32;
                        if delta != 0 && sd.literal(1) != 0 {
                            delta = -delta;
                        }
                        let mut val = v[idx - 1] as i32 + delta;
                        if val < 0 {
                            val += max_val;
                        }
                        if val >= max_val {
                            val -= max_val;
                        }
                        v[idx] = clip3(0, max_val - 1, val) as u16;
                    }
                } else {
                    for item in v.iter_mut().take(n) {
                        *item = sd.literal(bd) as u16;
                    }
                }
                self.b.palette_colors_v = v;
            }
        }
    }

    fn read_palette_colors(
        &mut self,
        sd: &mut SymbolDecoder,
        plane: usize,
        n: usize,
        bd: u32,
    ) -> [u16; 8] {
        let cache = self.get_palette_cache(plane);
        let mut colors = [0u16; 8];
        let mut idx = 0;
        let mut i = 0;
        while i < cache.len() && idx < n {
            if sd.literal(1) != 0 {
                colors[idx] = cache[i];
                idx += 1;
            }
            i += 1;
        }
        if idx < n {
            colors[idx] = sd.literal(bd) as u16;
            idx += 1;
        }
        let mut bits = 0;
        if idx < n {
            bits = bd - 3 + sd.literal(2);
        }
        let max = (1i32 << bd) - 1;
        while idx < n {
            let mut delta = sd.literal(bits) as i32;
            if plane == 0 {
                delta += 1;
            }
            colors[idx] = clip3(0, max, colors[idx - 1] as i32 + delta) as u16;
            let range = (1i32 << bd) - colors[idx] as i32 - if plane == 0 { 1 } else { 0 };
            bits = bits.min(ceil_log2(range.max(0) as u32));
            idx += 1;
        }
        colors[..n].sort_unstable();
        colors
    }

    fn filter_intra_mode_info(&mut self, sd: &mut SymbolDecoder) {
        self.b.use_filter_intra = false;
        let ms = self.b.mi_size;
        if self.enable_filter_intra
            && self.b.y_mode == DC_PRED as u8
            && self.b.palette_size_y == 0
            && block_width(ms).max(block_height(ms)) <= 32
        {
            self.b.use_filter_intra = sd.symbol(&mut self.cdf.filter_intra[ms as usize]) == 1;
            if self.b.use_filter_intra {
                self.b.filter_intra_mode = sd.symbol(&mut self.cdf.filter_intra_mode) as u8;
            }
        }
    }

    fn palette_tokens(&mut self, sd: &mut SymbolDecoder) {
        let ms = self.b.mi_size;
        let mut bh = block_height(ms);
        let mut bw = block_width(ms);
        let mut on_h = bh.min((self.mi_rows - self.b.mi_row) * 4);
        let mut on_w = bw.min((self.mi_cols - self.b.mi_col) * 4);
        if self.b.palette_size_y > 0 {
            let n = self.b.palette_size_y;
            let mut map = std::mem::take(&mut self.color_map_y);
            self.read_color_map(sd, &mut map, 0, n, bw, bh, on_w, on_h);
            self.color_map_y = map;
        }
        if self.b.palette_size_uv > 0 {
            let n = self.b.palette_size_uv;
            bh >>= self.sub_y;
            bw >>= self.sub_x;
            on_h >>= self.sub_y;
            on_w >>= self.sub_x;
            if bw < 4 {
                bw += 2;
                on_w += 2;
            }
            if bh < 4 {
                bh += 2;
                on_h += 2;
            }
            let mut map = std::mem::take(&mut self.color_map_uv);
            self.read_color_map(sd, &mut map, 1, n, bw, bh, on_w, on_h);
            self.color_map_uv = map;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read_color_map(
        &mut self,
        sd: &mut SymbolDecoder,
        map: &mut [u8],
        plane: usize,
        n: usize,
        bw: usize,
        bh: usize,
        on_w: usize,
        on_h: usize,
    ) {
        // Stride 64 is enough: palette blocks are at most 64x64.
        map[0] = sd.ns(n as u32) as u8;
        for i in 1..on_h + on_w - 1 {
            let jmax = i.min(on_w - 1);
            let jmin = (i as isize - on_h as isize + 1).max(0) as usize;
            let mut j = jmax as isize;
            while j >= jmin as isize {
                let (r, c) = (i - j as usize, j as usize);
                let (order, hash) = palette_color_context(map, r, c, n);
                let ctx = PALETTE_COLOR_CONTEXT[hash] as usize;
                let cdf = &mut self.cdf;
                let v = match (plane, n) {
                    (0, 2) => sd.symbol(&mut cdf.palette_size_2_y_color[ctx]),
                    (0, 3) => sd.symbol(&mut cdf.palette_size_3_y_color[ctx]),
                    (0, 4) => sd.symbol(&mut cdf.palette_size_4_y_color[ctx]),
                    (0, 5) => sd.symbol(&mut cdf.palette_size_5_y_color[ctx]),
                    (0, 6) => sd.symbol(&mut cdf.palette_size_6_y_color[ctx]),
                    (0, 7) => sd.symbol(&mut cdf.palette_size_7_y_color[ctx]),
                    (0, _) => sd.symbol(&mut cdf.palette_size_8_y_color[ctx]),
                    (_, 2) => sd.symbol(&mut cdf.palette_size_2_uv_color[ctx]),
                    (_, 3) => sd.symbol(&mut cdf.palette_size_3_uv_color[ctx]),
                    (_, 4) => sd.symbol(&mut cdf.palette_size_4_uv_color[ctx]),
                    (_, 5) => sd.symbol(&mut cdf.palette_size_5_uv_color[ctx]),
                    (_, 6) => sd.symbol(&mut cdf.palette_size_6_uv_color[ctx]),
                    (_, 7) => sd.symbol(&mut cdf.palette_size_7_uv_color[ctx]),
                    _ => sd.symbol(&mut cdf.palette_size_8_uv_color[ctx]),
                };
                map[r * 64 + c] = order[v];
                j -= 1;
            }
        }
        for i in 0..on_h {
            for j in on_w..bw {
                map[i * 64 + j] = map[i * 64 + on_w - 1];
            }
        }
        for i in on_h..bh {
            for j in 0..bw {
                map[i * 64 + j] = map[(on_h - 1) * 64 + j];
            }
        }
    }
}

pub(crate) fn is_directional(mode: u8) -> bool {
    mode >= V_PRED as u8 && mode <= D67_PRED as u8
}

pub(crate) fn find_tx_size(w: usize, h: usize) -> usize {
    (0..TX_SIZES_ALL as usize)
        .find(|&t| TX_WIDTH[t] as usize == w && TX_HEIGHT[t] as usize == h)
        .unwrap_or(0)
}

fn neg_deinterleave(diff: i32, r: i32, max: i32) -> i32 {
    if r == 0 {
        return diff;
    }
    if r >= max - 1 {
        return max - diff - 1;
    }
    if 2 * r < max {
        if diff <= 2 * r {
            if diff & 1 != 0 {
                return r + ((diff + 1) >> 1);
            } else {
                return r - (diff >> 1);
            }
        }
        diff
    } else {
        if diff <= 2 * (max - r - 1) {
            if diff & 1 != 0 {
                return r + ((diff + 1) >> 1);
            } else {
                return r - (diff >> 1);
            }
        }
        max - (diff + 1)
    }
}

fn palette_color_context(map: &[u8], r: usize, c: usize, n: usize) -> ([u8; 8], usize) {
    let mut scores = [0i32; 8];
    let mut order: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
    if c > 0 {
        scores[map[r * 64 + c - 1] as usize] += 2;
    }
    if r > 0 && c > 0 {
        scores[map[(r - 1) * 64 + c - 1] as usize] += 1;
    }
    if r > 0 {
        scores[map[(r - 1) * 64 + c] as usize] += 2;
    }
    for i in 0..3 {
        let mut max_score = scores[i];
        let mut max_idx = i;
        for j in i + 1..n {
            if scores[j] > max_score {
                max_score = scores[j];
                max_idx = j;
            }
        }
        if max_idx != i {
            let max_score = scores[max_idx];
            let max_order = order[max_idx];
            for k in (i + 1..=max_idx).rev() {
                scores[k] = scores[k - 1];
                order[k] = order[k - 1];
            }
            scores[i] = max_score;
            order[i] = max_order;
        }
    }
    let mut hash = 0;
    for i in 0..3 {
        hash += scores[i] as usize * PALETTE_COLOR_HASH_MULTIPLIERS[i] as usize;
    }
    (order, hash)
}

pub(crate) fn count_units(unit: usize, size: usize) -> usize {
    ((size + (unit >> 1)) / unit).max(1)
}

fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 != 0 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

fn subexp_bool(sd: &mut SymbolDecoder, num_syms: i32, k: u32) -> i32 {
    let mut i = 0;
    let mut mk = 0;
    loop {
        let b2 = if i > 0 { k + i - 1 } else { k };
        let a = 1 << b2;
        if num_syms <= mk + 3 * a {
            return sd.ns((num_syms - mk) as u32) as i32 + mk;
        } else if sd.literal(1) != 0 {
            i += 1;
            mk += a;
        } else {
            return sd.literal(b2) as i32 + mk;
        }
    }
}

fn signed_subexp_bool(sd: &mut SymbolDecoder, low: i32, high: i32, k: u32, r: i32) -> i32 {
    let mx = high - low;
    let r = r - low;
    let v = subexp_bool(sd, mx, k);
    let x = if (r << 1) <= mx {
        inverse_recenter(r, v)
    } else {
        mx - 1 - inverse_recenter(mx - 1 - r, v)
    };
    x + low
}
