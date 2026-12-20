//! Inter mode info syntax (5.11.18-5.11.33), motion vector prediction
//! (7.10), motion field estimation (7.9) and inter prediction (7.11.3).
use crate::decode::{Fd, bh4, block_height, block_width, bw4, clip3, round2, round2signed};
use crate::frame::{NONE, Plane, RefFrame, Rows};
use crate::symbol::SymbolDecoder;
use crate::tables::*;
use rpv_av1::header::Header;
use rpv_av1::sequence::Sequence;
use rpv_core::Result;
use std::sync::{Arc, OnceLock};

/// The reference frames visible to the current frame, indexed by
/// `LAST_FRAME..=ALTREF_FRAME` (index 0 is unused).
#[derive(Clone, Default)]
pub struct Refs {
    pub frames: [Option<Arc<RefFrame>>; 8],
}

type Mv = [i32; 2];
const INVALID_MV: i32 = -1 << 15;

pub(crate) fn relative(a: u8, b: u8, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1 << (bits - 1);
    (diff & (m - 1)) - (diff & m)
}

/// Frame-level inter parameters and the per-block motion vector state.
pub struct InterState {
    pub order_hint: u8,
    pub order_hints: [u8; 8],
    pub order_bits: u8,
    pub sign_bias: [bool; 8],
    pub gm_type: [u8; 8],
    pub gm_params: [[i32; 6]; 8],
    pub skip_mode_frame: [i8; 2],
    pub force_integer_mv: bool,
    pub allow_hp: bool,
    pub motion_switchable: bool,
    pub use_ref_frame_mvs: bool,
    pub reference_select: bool,
    pub skip_mode_present: bool,
    pub allow_warped_motion: bool,
    pub interp_filter: u8,
    pub dual_filter: bool,
    pub jnt_comp: bool,
    pub masked_compound: bool,
    pub interintra_enabled: bool,
    pub w8: usize,
    pub h8: usize,
    /// MotionFieldMvs[ref][y8][x8].
    pub motion_field: Arc<Vec<Mv>>,

    num_mv_found: usize,
    new_mv_count: usize,
    ref_stack_mv: [[Mv; 2]; 9],
    weight_stack: [i32; 9],
    global_mvs: [Mv; 2],
    found_match: bool,
    close_matches: usize,
    total_matches: usize,
    new_mv_ctx: usize,
    ref_mv_ctx: usize,
    zero_mv_ctx: usize,
    drl_ctx_stack: [usize; 9],
    ref_mv_idx: usize,
    num_samples: usize,
    num_samples_scanned: usize,
    cand_list: [[i32; 4]; 8],
    local_warp: [i32; 6],
    local_valid: bool,
    pub compound_type: u8,
    wedge_index: usize,
    wedge_sign: usize,
    mask_type: bool,
    wedge_interintra: bool,
    mask: Vec<i32>,
    /// Inter prediction scratch: the intermediate array and the two
    /// prediction buffers, kept across blocks to avoid allocation.
    mc_tmp: Vec<i32>,
    mc_pred: [Vec<i32>; 2],
    // Neighbour summary for the current block.
    left_ref: [i8; 2],
    above_ref: [i8; 2],
    left_intra: bool,
    above_intra: bool,
    left_single: bool,
    above_single: bool,
}

/// The per-block inter state the reconstruction pass reads.
#[derive(Clone, Copy)]
pub(crate) struct InterSnap {
    compound_type: u8,
    wedge_index: usize,
    wedge_sign: usize,
    mask_type: bool,
    wedge_interintra: bool,
    num_samples: usize,
    cand_list: [[i32; 4]; 8],
}

impl InterState {
    pub(crate) fn snap(&self) -> InterSnap {
        InterSnap {
            compound_type: self.compound_type,
            wedge_index: self.wedge_index,
            wedge_sign: self.wedge_sign,
            mask_type: self.mask_type,
            wedge_interintra: self.wedge_interintra,
            num_samples: self.num_samples,
            cand_list: self.cand_list,
        }
    }

    pub(crate) fn restore(&mut self, s: &InterSnap) {
        self.compound_type = s.compound_type;
        self.wedge_index = s.wedge_index;
        self.wedge_sign = s.wedge_sign;
        self.mask_type = s.mask_type;
        self.wedge_interintra = s.wedge_interintra;
        self.num_samples = s.num_samples;
        self.cand_list = s.cand_list;
    }

    pub fn new(h: &Header, s: &Sequence, mi_rows: usize, mi_cols: usize) -> Self {
        let mut st = Self {
            order_hint: 0,
            order_hints: [0; 8],
            order_bits: 0,
            sign_bias: [false; 8],
            gm_type: [0; 8],
            gm_params: [[0; 6]; 8],
            skip_mode_frame: [0; 2],
            force_integer_mv: false,
            allow_hp: false,
            motion_switchable: false,
            use_ref_frame_mvs: false,
            reference_select: false,
            skip_mode_present: false,
            allow_warped_motion: false,
            interp_filter: 0,
            dual_filter: false,
            jnt_comp: false,
            masked_compound: false,
            interintra_enabled: false,
            w8: 0,
            h8: 0,
            motion_field: Arc::new(Vec::new()),
            num_mv_found: 0,
            new_mv_count: 0,
            ref_stack_mv: [[[0; 2]; 2]; 9],
            weight_stack: [0; 9],
            global_mvs: [[0; 2]; 2],
            found_match: false,
            close_matches: 0,
            total_matches: 0,
            new_mv_ctx: 0,
            ref_mv_ctx: 0,
            zero_mv_ctx: 0,
            drl_ctx_stack: [0; 9],
            ref_mv_idx: 0,
            num_samples: 0,
            num_samples_scanned: 0,
            cand_list: [[0; 4]; 8],
            local_warp: [0; 6],
            local_valid: false,
            compound_type: COMPOUND_AVERAGE as u8,
            wedge_index: 0,
            wedge_sign: 0,
            mask_type: false,
            wedge_interintra: false,
            mask: vec![0; 128 * 128],
            mc_tmp: vec![0; 135 * 128],
            mc_pred: [vec![0; 128 * 128], vec![0; 128 * 128]],
            left_ref: [0; 2],
            above_ref: [0; 2],
            left_intra: false,
            above_intra: false,
            left_single: false,
            above_single: false,
        };
        st.reset(h, s, mi_rows, mi_cols);
        st
    }

    pub fn reset(&mut self, h: &Header, s: &Sequence, mi_rows: usize, mi_cols: usize) {
        let d = &h.data;
        let fl = &d.flags;
        let sf = &s.data.flags;
        let order_bits = s.order_bits;
        self.order_hint = d.OrderHint;
        self.order_hints = d.OrderHints;
        self.order_bits = order_bits;
        for r in LAST_FRAME as usize..=ALTREF_FRAME as usize {
            self.sign_bias[r] = relative(d.OrderHints[r], d.OrderHint, order_bits) > 0;
        }
        for r in 0..8 {
            self.gm_type[r] = h.motion.GmType[r];
            self.gm_params[r] = h.motion.gm_params[r];
        }
        self.skip_mode_frame = [d.SkipModeFrame[0] as i8, d.SkipModeFrame[1] as i8];
        self.force_integer_mv = fl.force_integer_mv() != 0;
        self.allow_hp = fl.allow_high_precision_mv() != 0;
        self.motion_switchable = fl.is_motion_mode_switchable() != 0;
        self.use_ref_frame_mvs = fl.use_ref_frame_mvs() != 0;
        self.reference_select = fl.reference_select() != 0;
        self.skip_mode_present = fl.skip_mode_present() != 0;
        self.allow_warped_motion = fl.allow_warped_motion() != 0;
        self.interp_filter = d.interpolation_filter as u8;
        self.dual_filter = sf.enable_dual_filter() != 0;
        self.jnt_comp = sf.enable_jnt_comp() != 0;
        self.masked_compound = sf.enable_masked_compound() != 0;
        self.interintra_enabled = sf.enable_interintra_compound() != 0;
        self.w8 = mi_cols >> 1;
        self.h8 = mi_rows >> 1;
        if let Some(mf) = Arc::get_mut(&mut self.motion_field) {
            mf.clear();
        } else {
            self.motion_field = Arc::new(Vec::new());
        }
        self.num_mv_found = 0;
        self.new_mv_count = 0;
        self.ref_stack_mv = [[[0; 2]; 2]; 9];
        self.weight_stack = [0; 9];
        self.global_mvs = [[0; 2]; 2];
        self.found_match = false;
        self.close_matches = 0;
        self.total_matches = 0;
        self.new_mv_ctx = 0;
        self.ref_mv_ctx = 0;
        self.zero_mv_ctx = 0;
        self.drl_ctx_stack = [0; 9];
        self.ref_mv_idx = 0;
        self.num_samples = 0;
        self.num_samples_scanned = 0;
        self.cand_list = [[0; 4]; 8];
        self.local_warp = [0; 6];
        self.local_valid = false;
        self.compound_type = COMPOUND_AVERAGE as u8;
        self.wedge_index = 0;
        self.wedge_sign = 0;
        self.mask_type = false;
        self.wedge_interintra = false;
        self.left_ref = [0; 2];
        self.above_ref = [0; 2];
        self.left_intra = false;
        self.above_intra = false;
        self.left_single = false;
        self.above_single = false;
    }

    fn lower_precision(&self, mv: &mut Mv) {
        if self.allow_hp {
            return;
        }
        for v in mv.iter_mut() {
            if self.force_integer_mv {
                let a = v.abs();
                let a_int = (a + 3) >> 3;
                *v = if *v > 0 { a_int << 3 } else { -(a_int << 3) };
            } else if *v & 1 != 0 {
                *v += if *v > 0 { -1 } else { 1 };
            }
        }
    }

    fn dist(&self, a: u8, b: u8) -> i32 {
        relative(a, b, self.order_bits)
    }
}

fn has_newmv(mode: i32) -> bool {
    mode == NEWMV
        || mode == NEW_NEWMV
        || mode == NEAR_NEWMV
        || mode == NEW_NEARMV
        || mode == NEAREST_NEWMV
        || mode == NEW_NEARESTMV
}

fn ref_count_ctx(c0: usize, c1: usize) -> usize {
    match c0.cmp(&c1) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Equal => 1,
        std::cmp::Ordering::Greater => 2,
    }
}

fn check_backward(r: i8) -> bool {
    r >= BWDREF_FRAME as i8 && r <= ALTREF_FRAME as i8
}

fn resolve_divisor(d: i64) -> (i32, i64) {
    let a = d.unsigned_abs();
    let n = 63 - a.leading_zeros() as i32;
    let e = (a - (1u64 << n)) as i64;
    let f = if n > DIV_LUT_BITS {
        round2_64(e, (n - DIV_LUT_BITS) as u32)
    } else {
        e << (DIV_LUT_BITS - n)
    };
    let factor = DIV_LUT[f as usize] as i64;
    (n + DIV_LUT_PREC_BITS, if d < 0 { -factor } else { factor })
}

fn round2_64(x: i64, n: u32) -> i64 {
    if n == 0 {
        x
    } else {
        (x + (1i64 << (n - 1))) >> n
    }
}

fn round2signed_64(x: i64, n: u32) -> i64 {
    if x >= 0 {
        round2_64(x, n)
    } else {
        -round2_64(-x, n)
    }
}

/// Returns (warpValid, alpha, beta, gamma, delta).
fn setup_shear(p: &[i32; 6]) -> (bool, i32, i32, i32, i32) {
    let alpha0 = clip3(-32768, 32767, p[2] - (1 << WARPEDMODEL_PREC_BITS));
    let beta0 = clip3(-32768, 32767, p[3]);
    let (div_shift, div_factor) = resolve_divisor(p[2] as i64);
    let v = (p[4] as i64) << WARPEDMODEL_PREC_BITS;
    let gamma0 = clip3(
        -32768,
        32767,
        round2signed_64(v * div_factor, div_shift as u32),
    ) as i32;
    let w = p[3] as i64 * p[4] as i64;
    let delta0 = clip3(
        -32768,
        32767,
        p[5] as i64
            - round2signed_64(w * div_factor, div_shift as u32)
            - (1 << WARPEDMODEL_PREC_BITS),
    ) as i32;
    let red = |v: i32| round2signed(v, WARP_PARAM_REDUCE_BITS as u32) << WARP_PARAM_REDUCE_BITS;
    let (alpha, beta, gamma, delta) = (red(alpha0), red(beta0), red(gamma0), red(delta0));
    let valid = 4 * alpha.abs() + 7 * beta.abs() < (1 << WARPEDMODEL_PREC_BITS)
        && 4 * gamma.abs() + 4 * delta.abs() < (1 << WARPEDMODEL_PREC_BITS);
    (valid, alpha, beta, gamma, delta)
}

/// WedgeMasks[bsize][flipSign][wedge] as 64x64 arrays (only Block_Width x
/// Block_Height entries are meaningful).
fn wedge_masks() -> &'static Vec<Vec<u8>> {
    static T: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    T.get_or_init(|| {
        let n = MASK_MASTER_SIZE as usize;
        let mut master = vec![vec![vec![0u8; n]; n]; 6];
        for j in 0..n {
            let mut shift = (n / 4) as isize;
            for i in (0..n).step_by(2) {
                master[WEDGE_OBLIQUE63 as usize][i][j] = WEDGE_MASTER_OBLIQUE_EVEN
                    [clip3(0, n as isize - 1, j as isize - shift) as usize];
                shift -= 1;
                master[WEDGE_OBLIQUE63 as usize][i + 1][j] =
                    WEDGE_MASTER_OBLIQUE_ODD[clip3(0, n as isize - 1, j as isize - shift) as usize];
                master[WEDGE_VERTICAL as usize][i][j] = WEDGE_MASTER_VERTICAL[j];
                master[WEDGE_VERTICAL as usize][i + 1][j] = WEDGE_MASTER_VERTICAL[j];
            }
        }
        for i in 0..n {
            for j in 0..n {
                let msk = master[WEDGE_OBLIQUE63 as usize][i][j];
                master[WEDGE_OBLIQUE27 as usize][j][i] = msk;
                master[WEDGE_OBLIQUE117 as usize][i][n - 1 - j] = 64 - msk;
                master[WEDGE_OBLIQUE153 as usize][n - 1 - j][i] = 64 - msk;
                master[WEDGE_HORIZONTAL as usize][j][i] = master[WEDGE_VERTICAL as usize][i][j];
            }
        }
        let mut out = vec![Vec::new(); BLOCK_SIZES as usize * 2 * 16];
        for bsize in BLOCK_8X8 as usize..BLOCK_SIZES as usize {
            if WEDGE_BITS[bsize] == 0 {
                continue;
            }
            let w = block_width(bsize as u8);
            let h = block_height(bsize as u8);
            let w4 = bw4(bsize as u8);
            let h4 = bh4(bsize as u8);
            let shape = if h4 > w4 {
                0
            } else if h4 < w4 {
                1
            } else {
                2
            };
            for wedge in 0..WEDGE_TYPES as usize {
                let cb = WEDGE_CODEBOOK[shape][wedge];
                let dir = cb[0] as usize;
                let xoff = n / 2 - ((cb[1] as usize * w) >> 3);
                let yoff = n / 2 - ((cb[2] as usize * h) >> 3);
                let mut sum = 0usize;
                for i in 0..w {
                    sum += master[dir][yoff][xoff + i] as usize;
                }
                for i in 1..h {
                    sum += master[dir][yoff + i][xoff] as usize;
                }
                let avg = (sum + (w + h - 1) / 2) / (w + h - 1);
                let flip = (avg < 32) as usize;
                let mut a = vec![0u8; w * h];
                let mut b = vec![0u8; w * h];
                for i in 0..h {
                    for j in 0..w {
                        let m = master[dir][yoff + i][xoff + j];
                        a[i * w + j] = m;
                        b[i * w + j] = 64 - m;
                    }
                }
                out[(bsize * 2 + flip) * 16 + wedge] = a;
                out[(bsize * 2 + (1 - flip)) * 16 + wedge] = b;
            }
        }
        out
    })
}

fn obmc_mask(len: usize) -> &'static [u8] {
    match len {
        2 => &OBMC_MASK_2,
        4 => &OBMC_MASK_4,
        8 => &OBMC_MASK_8,
        16 => &OBMC_MASK_16,
        _ => &OBMC_MASK_32,
    }
}

/// A reference picture for prediction: a plane plus the dimensions used for
/// scaling (RefUpscaledWidth, RefFrameHeight) and clamping (lastX, lastY).
/// A prediction source: the frame being decoded (intra block copy) or a
/// reference whose rows are published progressively.
#[derive(Clone, Copy)]
enum Planes<'a> {
    Cur(&'a [Plane; 3]),
    Ref(&'a RefFrame),
}

struct Src<'a> {
    planes: Planes<'a>,
    up_w: usize,
    h: usize,
    clamp_w: usize,
    clamp_h: usize,
}

impl Fd {
    pub(crate) fn inter_frame_mode_info(
        &mut self,
        sd: &mut SymbolDecoder,
        refs: &Refs,
    ) -> Result<()> {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        self.b.use_intrabc = false;
        let (l, a) = (self.b.avail_l, self.b.avail_u);
        let lr = if l {
            self.mi_at(r, c - 1).ref_frame
        } else {
            [INTRA_FRAME as i8, NONE]
        };
        let ar = if a {
            self.mi_at(r - 1, c).ref_frame
        } else {
            [INTRA_FRAME as i8, NONE]
        };
        let iv = &mut self.iv;
        iv.left_ref = lr;
        iv.above_ref = ar;
        iv.left_intra = lr[0] <= INTRA_FRAME as i8;
        iv.above_intra = ar[0] <= INTRA_FRAME as i8;
        iv.left_single = lr[1] <= INTRA_FRAME as i8;
        iv.above_single = ar[1] <= INTRA_FRAME as i8;
        self.b.skip = false;
        self.inter_segment_id(sd, true);
        self.read_skip_mode(sd);
        if self.b.skip_mode {
            self.b.skip = true;
        } else {
            self.read_skip(sd);
        }
        if !self.seg_id_pre_skip {
            self.inter_segment_id(sd, false);
        }
        self.b.lossless = self.lossless_array[self.b.segment_id];
        self.read_cdef(sd);
        self.read_delta_qindex(sd);
        self.read_delta_lf(sd);
        self.read_deltas = false;
        self.read_is_inter(sd);
        if self.b.is_inter {
            self.inter_block_mode_info(sd, refs)
        } else {
            self.b.ref_frame = [INTRA_FRAME as i8, NONE];
            let ctx = SIZE_GROUP[self.b.mi_size as usize] as usize;
            self.b.y_mode = sd.symbol(&mut self.cdf.y_mode[ctx]) as u8;
            self.intra_mode_tail(sd);
            Ok(())
        }
    }

    fn inter_segment_id(&mut self, sd: &mut SymbolDecoder, pre_skip: bool) {
        if !self.seg_enabled {
            self.b.segment_id = 0;
            return;
        }
        let predicted = self.get_segment_id();
        if !self.seg_update_map {
            self.b.segment_id = predicted;
            return;
        }
        if pre_skip && !self.seg_id_pre_skip {
            self.b.segment_id = 0;
            return;
        }
        let bw = bw4(self.b.mi_size);
        let bh = bh4(self.b.mi_size);
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        if !pre_skip && self.b.skip {
            for i in 0..bw {
                self.above_seg_pred[c + i] = 0;
            }
            for i in 0..bh {
                self.left_seg_pred[r + i] = 0;
            }
            self.read_segment_id(sd);
            return;
        }
        if self.seg_temporal_update {
            let ctx = (self.left_seg_pred[r] + self.above_seg_pred[c]) as usize;
            let p = sd.symbol(&mut self.cdf.segment_id_predicted[ctx]) as u8;
            if p != 0 {
                self.b.segment_id = predicted;
            } else {
                self.read_segment_id(sd);
            }
            for i in 0..bw {
                self.above_seg_pred[c + i] = p;
            }
            for i in 0..bh {
                self.left_seg_pred[r + i] = p;
            }
        } else {
            self.read_segment_id(sd);
        }
    }

    fn get_segment_id(&self) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let xm = (self.mi_cols - c).min(bw4(self.b.mi_size));
        let ym = (self.mi_rows - r).min(bh4(self.b.mi_size));
        let mut seg = 7;
        for y in 0..ym {
            for x in 0..xm {
                seg = seg.min(self.prev_segment_ids[(r + y) * self.mi_stride + c + x] as usize);
            }
        }
        seg
    }

    fn read_skip_mode(&mut self, sd: &mut SymbolDecoder) {
        let ms = self.b.mi_size;
        if self.seg_feature_active(SEG_LVL_SKIP)
            || self.seg_feature_active(SEG_LVL_REF_FRAME)
            || self.seg_feature_active(SEG_LVL_GLOBALMV)
            || !self.iv.skip_mode_present
            || block_width(ms) < 8
            || block_height(ms) < 8
        {
            self.b.skip_mode = false;
            return;
        }
        let mut ctx = 0;
        if self.b.avail_u {
            ctx += self.mi_at(self.b.mi_row - 1, self.b.mi_col).skip_mode as usize;
        }
        if self.b.avail_l {
            ctx += self.mi_at(self.b.mi_row, self.b.mi_col - 1).skip_mode as usize;
        }
        self.b.skip_mode = sd.symbol(&mut self.cdf.skip_mode[ctx]) == 1;
    }

    fn read_is_inter(&mut self, sd: &mut SymbolDecoder) {
        self.b.is_inter = if self.b.skip_mode {
            true
        } else if self.seg_feature_active(SEG_LVL_REF_FRAME) {
            self.feature_data[self.b.segment_id][SEG_LVL_REF_FRAME as usize] != INTRA_FRAME
        } else if self.seg_feature_active(SEG_LVL_GLOBALMV) {
            true
        } else {
            let iv = &self.iv;
            let (u, l) = (self.b.avail_u, self.b.avail_l);
            let ctx = if u && l {
                if iv.left_intra && iv.above_intra {
                    3
                } else {
                    (iv.left_intra || iv.above_intra) as usize
                }
            } else if u || l {
                2 * (if u { iv.above_intra } else { iv.left_intra }) as usize
            } else {
                0
            };
            sd.symbol(&mut self.cdf.is_inter[ctx]) == 1
        };
    }

    fn count_refs(&self, frame: i32) -> usize {
        let f = frame as i8;
        let iv = &self.iv;
        let mut c = 0;
        if self.b.avail_u {
            c += (iv.above_ref[0] == f) as usize + (iv.above_ref[1] == f) as usize;
        }
        if self.b.avail_l {
            c += (iv.left_ref[0] == f) as usize + (iv.left_ref[1] == f) as usize;
        }
        c
    }

    fn ctx_comp_ref(&self) -> usize {
        ref_count_ctx(
            self.count_refs(LAST_FRAME) + self.count_refs(LAST2_FRAME),
            self.count_refs(LAST3_FRAME) + self.count_refs(GOLDEN_FRAME),
        )
    }
    fn ctx_comp_ref_p1(&self) -> usize {
        ref_count_ctx(self.count_refs(LAST_FRAME), self.count_refs(LAST2_FRAME))
    }
    fn ctx_comp_ref_p2(&self) -> usize {
        ref_count_ctx(self.count_refs(LAST3_FRAME), self.count_refs(GOLDEN_FRAME))
    }
    fn ctx_comp_bwdref(&self) -> usize {
        ref_count_ctx(
            self.count_refs(BWDREF_FRAME) + self.count_refs(ALTREF2_FRAME),
            self.count_refs(ALTREF_FRAME),
        )
    }
    fn ctx_comp_bwdref_p1(&self) -> usize {
        ref_count_ctx(
            self.count_refs(BWDREF_FRAME),
            self.count_refs(ALTREF2_FRAME),
        )
    }
    fn ctx_single_ref_p1(&self) -> usize {
        let fwd = self.count_refs(LAST_FRAME)
            + self.count_refs(LAST2_FRAME)
            + self.count_refs(LAST3_FRAME)
            + self.count_refs(GOLDEN_FRAME);
        let bwd = self.count_refs(BWDREF_FRAME)
            + self.count_refs(ALTREF2_FRAME)
            + self.count_refs(ALTREF_FRAME);
        ref_count_ctx(fwd, bwd)
    }
    fn ctx_uni_comp_ref_p1(&self) -> usize {
        ref_count_ctx(
            self.count_refs(LAST2_FRAME),
            self.count_refs(LAST3_FRAME) + self.count_refs(GOLDEN_FRAME),
        )
    }

    fn ctx_comp_mode(&self) -> usize {
        let iv = &self.iv;
        let (u, l) = (self.b.avail_u, self.b.avail_l);
        if u && l {
            if iv.above_single && iv.left_single {
                (check_backward(iv.above_ref[0]) ^ check_backward(iv.left_ref[0])) as usize
            } else if iv.above_single {
                2 + (check_backward(iv.above_ref[0]) || iv.above_intra) as usize
            } else if iv.left_single {
                2 + (check_backward(iv.left_ref[0]) || iv.left_intra) as usize
            } else {
                4
            }
        } else if u {
            if iv.above_single {
                check_backward(iv.above_ref[0]) as usize
            } else {
                3
            }
        } else if l {
            if iv.left_single {
                check_backward(iv.left_ref[0]) as usize
            } else {
                3
            }
        } else {
            1
        }
    }

    fn ctx_comp_ref_type(&self) -> usize {
        let iv = &self.iv;
        let (u, l) = (self.b.avail_u, self.b.avail_l);
        let (a0, a1, l0, l1) = (
            iv.above_ref[0],
            iv.above_ref[1],
            iv.left_ref[0],
            iv.left_ref[1],
        );
        let samedir = |x: i8, y: i8| (x >= BWDREF_FRAME as i8) == (y >= BWDREF_FRAME as i8);
        let above_comp = u && !iv.above_intra && !iv.above_single;
        let left_comp = l && !iv.left_intra && !iv.left_single;
        let above_uni = above_comp && samedir(a0, a1);
        let left_uni = left_comp && samedir(l0, l1);
        if u && !iv.above_intra && l && !iv.left_intra {
            let sd = samedir(a0, l0) as usize;
            if !above_comp && !left_comp {
                1 + 2 * sd
            } else if !above_comp {
                if !left_uni { 1 } else { 3 + sd }
            } else if !left_comp {
                if !above_uni { 1 } else { 3 + sd }
            } else if !above_uni && !left_uni {
                0
            } else if !above_uni || !left_uni {
                2
            } else {
                3 + ((a0 == BWDREF_FRAME as i8) == (l0 == BWDREF_FRAME as i8)) as usize
            }
        } else if u && l {
            if above_comp {
                1 + 2 * above_uni as usize
            } else if left_comp {
                1 + 2 * left_uni as usize
            } else {
                2
            }
        } else if above_comp {
            4 * above_uni as usize
        } else if left_comp {
            4 * left_uni as usize
        } else {
            2
        }
    }

    fn read_ref_frames(&mut self, sd: &mut SymbolDecoder) {
        let b = &self.b;
        if b.skip_mode {
            self.b.ref_frame = self.iv.skip_mode_frame;
            return;
        }
        if self.seg_feature_active(SEG_LVL_REF_FRAME) {
            self.b.ref_frame = [
                self.feature_data[b.segment_id][SEG_LVL_REF_FRAME as usize] as i8,
                NONE,
            ];
            return;
        }
        if self.seg_feature_active(SEG_LVL_SKIP) || self.seg_feature_active(SEG_LVL_GLOBALMV) {
            self.b.ref_frame = [LAST_FRAME as i8, NONE];
            return;
        }
        let comp = if self.iv.reference_select && bw4(b.mi_size).min(bh4(b.mi_size)) >= 2 {
            let ctx = self.ctx_comp_mode();
            sd.symbol(&mut self.cdf.comp_mode[ctx]) as i32
        } else {
            SINGLE_REFERENCE
        };
        let rf = if comp == COMPOUND_REFERENCE {
            let ctx = self.ctx_comp_ref_type();
            let t = sd.symbol(&mut self.cdf.comp_ref_type[ctx]) as i32;
            if t == UNIDIR_COMP_REFERENCE {
                let ctx = self.ctx_single_ref_p1();
                if sd.symbol(&mut self.cdf.uni_comp_ref[ctx][0]) == 1 {
                    [BWDREF_FRAME, ALTREF_FRAME]
                } else {
                    let ctx = self.ctx_uni_comp_ref_p1();
                    if sd.symbol(&mut self.cdf.uni_comp_ref[ctx][1]) == 1 {
                        let ctx = self.ctx_comp_ref_p2();
                        if sd.symbol(&mut self.cdf.uni_comp_ref[ctx][2]) == 1 {
                            [LAST_FRAME, GOLDEN_FRAME]
                        } else {
                            [LAST_FRAME, LAST3_FRAME]
                        }
                    } else {
                        [LAST_FRAME, LAST2_FRAME]
                    }
                }
            } else {
                let ctx = self.ctx_comp_ref();
                let r0 = if sd.symbol(&mut self.cdf.comp_ref[ctx][0]) == 0 {
                    let ctx = self.ctx_comp_ref_p1();
                    if sd.symbol(&mut self.cdf.comp_ref[ctx][1]) == 1 {
                        LAST2_FRAME
                    } else {
                        LAST_FRAME
                    }
                } else {
                    let ctx = self.ctx_comp_ref_p2();
                    if sd.symbol(&mut self.cdf.comp_ref[ctx][2]) == 1 {
                        GOLDEN_FRAME
                    } else {
                        LAST3_FRAME
                    }
                };
                let ctx = self.ctx_comp_bwdref();
                let r1 = if sd.symbol(&mut self.cdf.comp_bwd_ref[ctx][0]) == 0 {
                    let ctx = self.ctx_comp_bwdref_p1();
                    if sd.symbol(&mut self.cdf.comp_bwd_ref[ctx][1]) == 1 {
                        ALTREF2_FRAME
                    } else {
                        BWDREF_FRAME
                    }
                } else {
                    ALTREF_FRAME
                };
                [r0, r1]
            }
        } else {
            let ctx = self.ctx_single_ref_p1();
            let r0 = if sd.symbol(&mut self.cdf.single_ref[ctx][0]) == 1 {
                let ctx = self.ctx_comp_bwdref();
                if sd.symbol(&mut self.cdf.single_ref[ctx][1]) == 0 {
                    let ctx = self.ctx_comp_bwdref_p1();
                    if sd.symbol(&mut self.cdf.single_ref[ctx][5]) == 1 {
                        ALTREF2_FRAME
                    } else {
                        BWDREF_FRAME
                    }
                } else {
                    ALTREF_FRAME
                }
            } else {
                let ctx = self.ctx_comp_ref();
                if sd.symbol(&mut self.cdf.single_ref[ctx][2]) == 1 {
                    let ctx = self.ctx_comp_ref_p2();
                    if sd.symbol(&mut self.cdf.single_ref[ctx][4]) == 1 {
                        GOLDEN_FRAME
                    } else {
                        LAST3_FRAME
                    }
                } else {
                    let ctx = self.ctx_comp_ref_p1();
                    if sd.symbol(&mut self.cdf.single_ref[ctx][3]) == 1 {
                        LAST2_FRAME
                    } else {
                        LAST_FRAME
                    }
                }
            };
            [r0, NONE as i32]
        };
        self.b.ref_frame = [rf[0] as i8, rf[1] as i8];
    }

    fn inter_block_mode_info(&mut self, sd: &mut SymbolDecoder, refs: &Refs) -> Result<()> {
        self.b.palette_size_y = 0;
        self.b.palette_size_uv = 0;
        self.read_ref_frames(sd);
        let is_compound = self.b.ref_frame[1] > INTRA_FRAME as i8;
        self.find_mv_stack(is_compound);
        let y_mode = if self.b.skip_mode {
            NEAREST_NEARESTMV
        } else if self.seg_feature_active(SEG_LVL_SKIP) || self.seg_feature_active(SEG_LVL_GLOBALMV)
        {
            GLOBALMV
        } else if is_compound {
            let iv = &self.iv;
            let ctx = COMPOUND_MODE_CTX_MAP[iv.ref_mv_ctx >> 1]
                [iv.new_mv_ctx.min(COMP_NEWMV_CTXS as usize - 1)];
            NEAREST_NEARESTMV + sd.symbol(&mut self.cdf.compound_mode[ctx as usize]) as i32
        } else if sd.symbol(&mut self.cdf.new_mv[self.iv.new_mv_ctx]) == 0 {
            NEWMV
        } else if sd.symbol(&mut self.cdf.zero_mv[self.iv.zero_mv_ctx]) == 0 {
            GLOBALMV
        } else if sd.symbol(&mut self.cdf.ref_mv[self.iv.ref_mv_ctx]) == 0 {
            NEARESTMV
        } else {
            NEARMV
        };
        self.b.y_mode = y_mode as u8;
        let mut idx_mv = 0;
        let found = self.iv.num_mv_found;
        if y_mode == NEWMV || y_mode == NEW_NEWMV {
            for idx in 0..2 {
                if found > idx + 1 {
                    let ctx = self.iv.drl_ctx_stack[idx];
                    if sd.symbol(&mut self.cdf.drl_mode[ctx]) == 0 {
                        idx_mv = idx;
                        break;
                    }
                    idx_mv = idx + 1;
                }
            }
        } else if y_mode == NEARMV
            || y_mode == NEAR_NEARMV
            || y_mode == NEAR_NEWMV
            || y_mode == NEW_NEARMV
        {
            idx_mv = 1;
            for idx in 1..3 {
                if found > idx + 1 {
                    let ctx = self.iv.drl_ctx_stack[idx];
                    if sd.symbol(&mut self.cdf.drl_mode[ctx]) == 0 {
                        idx_mv = idx;
                        break;
                    }
                    idx_mv = idx + 1;
                }
            }
        }
        self.iv.ref_mv_idx = idx_mv;
        self.assign_mv(sd, is_compound);
        self.read_interintra_mode(sd, is_compound);
        self.read_motion_mode(sd, is_compound, refs);
        self.read_compound_type(sd, is_compound);
        if self.iv.interp_filter == SWITCHABLE as u8 {
            let dirs = if self.iv.dual_filter { 2 } else { 1 };
            for dir in 0..dirs {
                self.b.interp_filter[dir] = if self.needs_interp_filter() {
                    let ctx = self.interp_filter_ctx(dir);
                    sd.symbol(&mut self.cdf.interp_filter[ctx]) as u8
                } else {
                    EIGHTTAP as u8
                };
            }
            if !self.iv.dual_filter {
                self.b.interp_filter[1] = self.b.interp_filter[0];
            }
        } else {
            self.b.interp_filter = [self.iv.interp_filter; 2];
        }
        Ok(())
    }

    fn needs_interp_filter(&self) -> bool {
        let ms = self.b.mi_size;
        let large = block_width(ms).min(block_height(ms)) >= 8;
        let y = self.b.y_mode as i32;
        let gt = |r: i8| self.iv.gm_type[r as usize] as i32;
        if self.b.skip_mode || self.b.motion_mode as i32 == LOCALWARP {
            false
        } else if large && y == GLOBALMV {
            gt(self.b.ref_frame[0]) == TRANSLATION
        } else if large && y == GLOBAL_GLOBALMV {
            gt(self.b.ref_frame[0]) == TRANSLATION || gt(self.b.ref_frame[1]) == TRANSLATION
        } else {
            true
        }
    }

    fn interp_filter_ctx(&self, dir: usize) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let rf0 = self.b.ref_frame[0];
        let mut ctx = ((dir & 1) * 2 + (self.b.ref_frame[1] > INTRA_FRAME as i8) as usize) * 4;
        let mut left = 3;
        let mut above = 3;
        if self.b.avail_l {
            let m = self.mi_at(r, c - 1);
            if m.ref_frame[0] == rf0 || m.ref_frame[1] == rf0 {
                left = m.interp_filter[dir] as usize;
            }
        }
        if self.b.avail_u {
            let m = self.mi_at(r - 1, c);
            if m.ref_frame[0] == rf0 || m.ref_frame[1] == rf0 {
                above = m.interp_filter[dir] as usize;
            }
        }
        ctx += if left == above {
            left
        } else if left == 3 {
            above
        } else if above == 3 {
            left
        } else {
            3
        };
        ctx
    }

    fn get_mode(&self, list: usize) -> i32 {
        let y = self.b.y_mode as i32;
        if list == 0 {
            if y < NEAREST_NEARESTMV {
                y
            } else if y == NEW_NEWMV || y == NEW_NEARESTMV || y == NEW_NEARMV {
                NEWMV
            } else if y == NEAREST_NEARESTMV || y == NEAREST_NEWMV {
                NEARESTMV
            } else if y == NEAR_NEARMV || y == NEAR_NEWMV {
                NEARMV
            } else {
                GLOBALMV
            }
        } else if y == NEW_NEWMV || y == NEAREST_NEWMV || y == NEAR_NEWMV {
            NEWMV
        } else if y == NEAREST_NEARESTMV || y == NEW_NEARESTMV {
            NEARESTMV
        } else if y == NEAR_NEARMV || y == NEW_NEARMV {
            NEARMV
        } else {
            GLOBALMV
        }
    }

    fn assign_mv(&mut self, sd: &mut SymbolDecoder, is_compound: bool) {
        for i in 0..1 + is_compound as usize {
            let comp_mode = if self.b.use_intrabc {
                NEWMV
            } else {
                self.get_mode(i)
            };
            let iv = &self.iv;
            let pred = if self.b.use_intrabc {
                let mut p = iv.ref_stack_mv[0][0];
                if p == [0, 0] {
                    p = iv.ref_stack_mv[1][0];
                }
                if p == [0, 0] {
                    let sb = if self.sb128 {
                        BLOCK_128X128
                    } else {
                        BLOCK_64X64
                    } as u8;
                    let sb4 = bh4(sb) as i32;
                    if (self.b.mi_row as i32) - sb4 < self.mi_row_start as i32 {
                        p = [0, -(sb4 * 4 + INTRABC_DELAY_PIXELS) * 8];
                    } else {
                        p = [-(sb4 * 4 * 8), 0];
                    }
                }
                p
            } else if comp_mode == GLOBALMV {
                iv.global_mvs[i]
            } else {
                let mut pos = if comp_mode == NEARESTMV {
                    0
                } else {
                    iv.ref_mv_idx
                };
                if comp_mode == NEWMV && iv.num_mv_found <= 1 {
                    pos = 0;
                }
                iv.ref_stack_mv[pos][i]
            };
            self.b.mv[i] = if comp_mode == NEWMV {
                self.read_mv(sd, pred)
            } else {
                pred
            };
        }
    }

    fn read_mv(&mut self, sd: &mut SymbolDecoder, pred: Mv) -> Mv {
        let ctx = if self.b.use_intrabc {
            MV_INTRABC_CONTEXT as usize
        } else {
            0
        };
        let joint = sd.symbol(&mut self.cdf.mv_joint[ctx]) as i32;
        let mut diff = [0, 0];
        if joint == MV_JOINT_HZVNZ || joint == MV_JOINT_HNZVNZ {
            diff[0] = self.read_mv_component(sd, ctx, 0);
        }
        if joint == MV_JOINT_HNZVZ || joint == MV_JOINT_HNZVNZ {
            diff[1] = self.read_mv_component(sd, ctx, 1);
        }
        [pred[0] + diff[0], pred[1] + diff[1]]
    }

    fn read_mv_component(&mut self, sd: &mut SymbolDecoder, ctx: usize, comp: usize) -> i32 {
        let force_int = self.iv.force_integer_mv;
        let hp = self.iv.allow_hp;
        let c = &mut self.cdf;
        let sign = sd.symbol(&mut c.mv_sign[ctx][comp]) == 1;
        let class = sd.symbol(&mut c.mv_class[ctx][comp]) as i32;
        let mag = if class == MV_CLASS_0 {
            let b0 = sd.symbol(&mut c.mv_class0_bit[ctx][comp]) as i32;
            let fr = if force_int {
                3
            } else {
                sd.symbol(&mut c.mv_class0_fr[ctx][comp][b0 as usize]) as i32
            };
            let hpv = if hp {
                sd.symbol(&mut c.mv_class0_hp[ctx][comp]) as i32
            } else {
                1
            };
            ((b0 << 3) | (fr << 1) | hpv) + 1
        } else {
            let mut d = 0;
            for i in 0..class as usize {
                d |= (sd.symbol(&mut c.mv_bit[ctx][comp][i]) as i32) << i;
            }
            let mut mag = CLASS0_SIZE << (class + 2);
            let fr = if force_int {
                3
            } else {
                sd.symbol(&mut c.mv_fr[ctx][comp]) as i32
            };
            let hpv = if hp {
                sd.symbol(&mut c.mv_hp[ctx][comp]) as i32
            } else {
                1
            };
            mag += ((d << 3) | (fr << 1) | hpv) + 1;
            mag
        };
        if sign { -mag } else { mag }
    }

    pub(crate) fn intrabc_mv(&mut self, sd: &mut SymbolDecoder, _refs: &Refs) -> Result<()> {
        self.iv.compound_type = COMPOUND_AVERAGE as u8;
        self.find_mv_stack(false);
        self.assign_mv(sd, false);
        Ok(())
    }

    fn read_interintra_mode(&mut self, sd: &mut SymbolDecoder, is_compound: bool) {
        let ms = self.b.mi_size;
        self.b.interintra = false;
        self.iv.wedge_interintra = false;
        if !self.b.skip_mode
            && self.iv.interintra_enabled
            && !is_compound
            && ms >= BLOCK_8X8 as u8
            && ms <= BLOCK_32X32 as u8
        {
            let ctx = SIZE_GROUP[ms as usize] as usize - 1;
            self.b.interintra = sd.symbol(&mut self.cdf.inter_intra[ctx]) == 1;
            if self.b.interintra {
                self.b.interintra_mode = sd.symbol(&mut self.cdf.inter_intra_mode[ctx]) as u8;
                self.b.ref_frame[1] = INTRA_FRAME as i8;
                self.b.angle_delta_y = 0;
                self.b.angle_delta_uv = 0;
                self.b.use_filter_intra = false;
                self.iv.wedge_interintra =
                    sd.symbol(&mut self.cdf.wedge_inter_intra[ms as usize]) == 1;
                if self.iv.wedge_interintra {
                    self.iv.wedge_index = sd.symbol(&mut self.cdf.wedge_index[ms as usize]);
                    self.iv.wedge_sign = 0;
                }
            }
        }
    }

    fn is_scaled(&self, refs: &Refs, rf: i8) -> bool {
        let Some(f) = refs.frames[rf as usize].as_ref() else {
            return false;
        };
        let xs = ((f.upscaled_width << REF_SCALE_SHIFT) + self.frame_width / 2) / self.frame_width;
        let ys = ((f.frame_height << REF_SCALE_SHIFT) + self.frame_height / 2) / self.frame_height;
        xs != 1 << REF_SCALE_SHIFT || ys != 1 << REF_SCALE_SHIFT
    }

    fn read_motion_mode(&mut self, sd: &mut SymbolDecoder, is_compound: bool, refs: &Refs) {
        self.b.motion_mode = SIMPLE as u8;
        let ms = self.b.mi_size;
        if self.b.skip_mode
            || !self.iv.motion_switchable
            || block_width(ms).min(block_height(ms)) < 8
        {
            return;
        }
        let y = self.b.y_mode as i32;
        if !self.iv.force_integer_mv
            && (y == GLOBALMV || y == GLOBAL_GLOBALMV)
            && self.iv.gm_type[self.b.ref_frame[0] as usize] as i32 > TRANSLATION
        {
            return;
        }
        if is_compound
            || self.b.ref_frame[1] == INTRA_FRAME as i8
            || !self.has_overlappable_candidates()
        {
            return;
        }
        self.find_warp_samples();
        if self.iv.force_integer_mv
            || self.iv.num_samples == 0
            || !self.iv.allow_warped_motion
            || self.is_scaled(refs, self.b.ref_frame[0])
        {
            if sd.symbol(&mut self.cdf.use_obmc[ms as usize]) == 1 {
                self.b.motion_mode = OBMC as u8;
            }
        } else {
            self.b.motion_mode = sd.symbol(&mut self.cdf.motion_mode[ms as usize]) as u8;
        }
    }

    fn read_compound_type(&mut self, sd: &mut SymbolDecoder, is_compound: bool) {
        self.b.comp_group_idx = 0;
        self.b.compound_idx = 1;
        if self.b.skip_mode {
            self.iv.compound_type = COMPOUND_AVERAGE as u8;
            return;
        }
        let ms = self.b.mi_size as usize;
        if is_compound {
            let n = WEDGE_BITS[ms];
            if self.iv.masked_compound {
                let ctx = self.comp_group_idx_ctx();
                self.b.comp_group_idx = sd.symbol(&mut self.cdf.comp_group_idx[ctx]) as u8;
            }
            let ct = if self.b.comp_group_idx == 0 {
                if self.iv.jnt_comp {
                    let ctx = self.compound_idx_ctx();
                    self.b.compound_idx = sd.symbol(&mut self.cdf.compound_idx[ctx]) as u8;
                    if self.b.compound_idx != 0 {
                        COMPOUND_AVERAGE
                    } else {
                        COMPOUND_DISTANCE
                    }
                } else {
                    COMPOUND_AVERAGE
                }
            } else if n == 0 {
                COMPOUND_DIFFWTD
            } else {
                sd.symbol(&mut self.cdf.compound_type[ms]) as i32
            };
            self.iv.compound_type = ct as u8;
            if ct == COMPOUND_WEDGE {
                self.iv.wedge_index = sd.symbol(&mut self.cdf.wedge_index[ms]);
                self.iv.wedge_sign = sd.literal(1) as usize;
            } else if ct == COMPOUND_DIFFWTD {
                self.iv.mask_type = sd.literal(1) == 1;
            }
        } else if self.b.interintra {
            self.iv.compound_type = if self.iv.wedge_interintra {
                COMPOUND_WEDGE
            } else {
                COMPOUND_INTRA
            } as u8;
        } else {
            self.iv.compound_type = COMPOUND_AVERAGE as u8;
        }
    }

    fn comp_group_idx_ctx(&self) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let iv = &self.iv;
        let mut ctx = 0;
        if self.b.avail_u {
            if !iv.above_single {
                ctx += self.mi_at(r - 1, c).comp_group_idx as usize;
            } else if iv.above_ref[0] == ALTREF_FRAME as i8 {
                ctx += 3;
            }
        }
        if self.b.avail_l {
            if !iv.left_single {
                ctx += self.mi_at(r, c - 1).comp_group_idx as usize;
            } else if iv.left_ref[0] == ALTREF_FRAME as i8 {
                ctx += 3;
            }
        }
        ctx.min(5)
    }

    fn compound_idx_ctx(&self) -> usize {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let iv = &self.iv;
        let fwd = iv
            .dist(iv.order_hints[self.b.ref_frame[0] as usize], iv.order_hint)
            .abs();
        let bck = iv
            .dist(iv.order_hints[self.b.ref_frame[1] as usize], iv.order_hint)
            .abs();
        let mut ctx = if fwd == bck { 3 } else { 0 };
        if self.b.avail_u {
            if !iv.above_single {
                ctx += self.mi_at(r - 1, c).compound_idx as usize;
            } else if iv.above_ref[0] == ALTREF_FRAME as i8 {
                ctx += 1;
            }
        }
        if self.b.avail_l {
            if !iv.left_single {
                ctx += self.mi_at(r, c - 1).compound_idx as usize;
            } else if iv.left_ref[0] == ALTREF_FRAME as i8 {
                ctx += 1;
            }
        }
        ctx
    }

    // ---- 7.10.2 find MV stack ----

    fn find_mv_stack(&mut self, is_compound: bool) {
        let bw = bw4(self.b.mi_size);
        let bh = bh4(self.b.mi_size);
        self.iv.num_mv_found = 0;
        self.iv.new_mv_count = 0;
        self.iv.global_mvs[0] = self.setup_global_mv(0);
        if is_compound {
            self.iv.global_mvs[1] = self.setup_global_mv(1);
        }
        self.iv.found_match = false;
        self.scan_row(-1, is_compound);
        let mut found_above = self.iv.found_match;
        self.iv.found_match = false;
        self.scan_col(-1, is_compound);
        let mut found_left = self.iv.found_match;
        self.iv.found_match = false;
        if bw.max(bh) <= 16 {
            self.scan_point(-1, bw as isize, is_compound);
        }
        if self.iv.found_match {
            found_above = true;
        }
        self.iv.close_matches = found_above as usize + found_left as usize;
        let num_nearest = self.iv.num_mv_found;
        let num_new = self.iv.new_mv_count;
        for idx in 0..num_nearest {
            self.iv.weight_stack[idx] += REF_CAT_LEVEL;
        }
        self.iv.zero_mv_ctx = 0;
        if self.iv.use_ref_frame_mvs {
            self.temporal_scan(is_compound);
        }
        self.scan_point(-1, -1, is_compound);
        if self.iv.found_match {
            found_above = true;
        }
        self.iv.found_match = false;
        self.scan_row(-3, is_compound);
        if self.iv.found_match {
            found_above = true;
        }
        self.iv.found_match = false;
        self.scan_col(-3, is_compound);
        if self.iv.found_match {
            found_left = true;
        }
        self.iv.found_match = false;
        if bh > 1 {
            self.scan_row(-5, is_compound);
        }
        if self.iv.found_match {
            found_above = true;
        }
        self.iv.found_match = false;
        if bw > 1 {
            self.scan_col(-5, is_compound);
        }
        if self.iv.found_match {
            found_left = true;
        }
        self.iv.total_matches = found_above as usize + found_left as usize;
        self.sort_stack(0, num_nearest, is_compound);
        self.sort_stack(num_nearest, self.iv.num_mv_found, is_compound);
        if self.iv.num_mv_found < 2 {
            self.extra_search(is_compound);
        }
        self.context_and_clamping(is_compound, num_new);
    }

    fn setup_global_mv(&self, list: usize) -> Mv {
        let rf = self.b.ref_frame[list];
        let mut mv = [0, 0];
        let typ = if rf != INTRA_FRAME as i8 {
            self.iv.gm_type[rf as usize] as i32
        } else {
            IDENTITY
        };
        if rf != INTRA_FRAME as i8 && typ != IDENTITY {
            let gm = &self.iv.gm_params[rf as usize];
            if typ == TRANSLATION {
                mv = [
                    gm[0] >> (WARPEDMODEL_PREC_BITS - 3),
                    gm[1] >> (WARPEDMODEL_PREC_BITS - 3),
                ];
            } else {
                let x = (self.b.mi_col * 4 + block_width(self.b.mi_size) / 2) as i64 - 1;
                let y = (self.b.mi_row * 4 + block_height(self.b.mi_size) / 2) as i64 - 1;
                let xc = (gm[2] as i64 - (1 << WARPEDMODEL_PREC_BITS)) * x
                    + gm[3] as i64 * y
                    + gm[0] as i64;
                let yc = gm[4] as i64 * x
                    + (gm[5] as i64 - (1 << WARPEDMODEL_PREC_BITS)) * y
                    + gm[1] as i64;
                if self.iv.allow_hp {
                    mv = [
                        round2signed_64(yc, (WARPEDMODEL_PREC_BITS - 3) as u32) as i32,
                        round2signed_64(xc, (WARPEDMODEL_PREC_BITS - 3) as u32) as i32,
                    ];
                } else {
                    mv = [
                        round2signed_64(yc, (WARPEDMODEL_PREC_BITS - 2) as u32) as i32 * 2,
                        round2signed_64(xc, (WARPEDMODEL_PREC_BITS - 2) as u32) as i32 * 2,
                    ];
                }
            }
        }
        self.iv.lower_precision(&mut mv);
        mv
    }

    fn scan_row(&mut self, delta_row: isize, is_compound: bool) {
        let bw = bw4(self.b.mi_size);
        let end4 = bw.min(self.mi_cols - self.b.mi_col).min(16);
        let mut delta_col = 0isize;
        let use_step16 = bw >= 16;
        let mut delta_row = delta_row;
        if delta_row.abs() > 1 {
            delta_row += (self.b.mi_row & 1) as isize;
            delta_col = 1 - (self.b.mi_col & 1) as isize;
        }
        let mut i = 0;
        while i < end4 {
            let mv_row = self.b.mi_row as isize + delta_row;
            let mv_col = self.b.mi_col as isize + delta_col + i as isize;
            if !self.is_inside(mv_row, mv_col) {
                break;
            }
            let mut len = bw.min(bw4(self.mi_at(mv_row as usize, mv_col as usize).mi_size));
            if delta_row.abs() > 1 {
                len = len.max(2);
            }
            if use_step16 {
                len = len.max(4);
            }
            self.add_ref_mv_candidate(
                mv_row as usize,
                mv_col as usize,
                is_compound,
                len as i32 * 2,
            );
            i += len;
        }
    }

    fn scan_col(&mut self, delta_col: isize, is_compound: bool) {
        let bh = bh4(self.b.mi_size);
        let end4 = bh.min(self.mi_rows - self.b.mi_row).min(16);
        let mut delta_row = 0isize;
        let use_step16 = bh >= 16;
        let mut delta_col = delta_col;
        if delta_col.abs() > 1 {
            delta_row = 1 - (self.b.mi_row & 1) as isize;
            delta_col += (self.b.mi_col & 1) as isize;
        }
        let mut i = 0;
        while i < end4 {
            let mv_row = self.b.mi_row as isize + delta_row + i as isize;
            let mv_col = self.b.mi_col as isize + delta_col;
            if !self.is_inside(mv_row, mv_col) {
                break;
            }
            let mut len = bh.min(bh4(self.mi_at(mv_row as usize, mv_col as usize).mi_size));
            if delta_col.abs() > 1 {
                len = len.max(2);
            }
            if use_step16 {
                len = len.max(4);
            }
            self.add_ref_mv_candidate(
                mv_row as usize,
                mv_col as usize,
                is_compound,
                len as i32 * 2,
            );
            i += len;
        }
    }

    fn scan_point(&mut self, delta_row: isize, delta_col: isize, is_compound: bool) {
        let mv_row = self.b.mi_row as isize + delta_row;
        let mv_col = self.b.mi_col as isize + delta_col;
        if self.is_inside(mv_row, mv_col) && self.mi_at(mv_row as usize, mv_col as usize).written {
            self.add_ref_mv_candidate(mv_row as usize, mv_col as usize, is_compound, 4);
        }
    }

    fn temporal_scan(&mut self, is_compound: bool) {
        let bw = bw4(self.b.mi_size) as isize;
        let bh = bh4(self.b.mi_size) as isize;
        let step_w = if bw >= 16 { 4 } else { 2 };
        let step_h = if bh >= 16 { 4 } else { 2 };
        let mut dr = 0;
        while dr < bh.min(16) {
            let mut dc = 0;
            while dc < bw.min(16) {
                self.add_tpl_ref_mv(dr, dc, is_compound);
                dc += step_w;
            }
            dr += step_h;
        }
        let allow = (2..16).contains(&bh) && (2..16).contains(&bw);
        if allow {
            for (dr, dc) in [(bh, -2), (bh, bw), (bh - 2, bw)] {
                let row = (self.b.mi_row & 15) as isize + dr;
                let col = (self.b.mi_col & 15) as isize + dc;
                if (0..16).contains(&row) && (0..16).contains(&col) {
                    self.add_tpl_ref_mv(dr, dc, is_compound);
                }
            }
        }
    }

    fn add_tpl_ref_mv(&mut self, dr: isize, dc: isize, is_compound: bool) {
        let mv_row = (self.b.mi_row as isize + dr) | 1;
        let mv_col = (self.b.mi_col as isize + dc) | 1;
        if !self.is_inside(mv_row, mv_col) {
            return;
        }
        let x8 = (mv_col >> 1) as usize;
        let y8 = (mv_row >> 1) as usize;
        if dr == 0 && dc == 0 {
            self.iv.zero_mv_ctx = 1;
        }
        let iv = &mut self.iv;
        let field =
            |iv: &InterState, rf: i8| iv.motion_field[(rf as usize * iv.h8 + y8) * iv.w8 + x8];
        if !is_compound {
            let mut cand = field(iv, self.b.ref_frame[0]);
            if cand[0] == INVALID_MV {
                return;
            }
            iv.lower_precision(&mut cand);
            if dr == 0 && dc == 0 {
                let g = iv.global_mvs[0];
                iv.zero_mv_ctx =
                    ((cand[0] - g[0]).abs() >= 16 || (cand[1] - g[1]).abs() >= 16) as usize;
            }
            let n = iv.num_mv_found;
            if let Some(idx) = (0..n).find(|&i| iv.ref_stack_mv[i][0] == cand) {
                iv.weight_stack[idx] += 2;
            } else if n < MAX_REF_MV_STACK_SIZE as usize {
                iv.ref_stack_mv[n][0] = cand;
                iv.weight_stack[n] = 2;
                iv.num_mv_found += 1;
            }
        } else {
            let mut c0 = field(iv, self.b.ref_frame[0]);
            if c0[0] == INVALID_MV {
                return;
            }
            let mut c1 = field(iv, self.b.ref_frame[1]);
            if c1[0] == INVALID_MV {
                return;
            }
            iv.lower_precision(&mut c0);
            iv.lower_precision(&mut c1);
            if dr == 0 && dc == 0 {
                let g = iv.global_mvs;
                iv.zero_mv_ctx = ((c0[0] - g[0][0]).abs() >= 16
                    || (c0[1] - g[0][1]).abs() >= 16
                    || (c1[0] - g[1][0]).abs() >= 16
                    || (c1[1] - g[1][1]).abs() >= 16) as usize;
            }
            let n = iv.num_mv_found;
            if let Some(idx) =
                (0..n).find(|&i| iv.ref_stack_mv[i][0] == c0 && iv.ref_stack_mv[i][1] == c1)
            {
                iv.weight_stack[idx] += 2;
            } else if n < MAX_REF_MV_STACK_SIZE as usize {
                iv.ref_stack_mv[n] = [c0, c1];
                iv.weight_stack[n] = 2;
                iv.num_mv_found += 1;
            }
        }
    }

    fn add_ref_mv_candidate(&mut self, row: usize, col: usize, is_compound: bool, weight: i32) {
        let m = *self.mi_at(row, col);
        if !m.is_inter {
            return;
        }
        if !is_compound {
            for list in 0..2 {
                if m.ref_frame[list] == self.b.ref_frame[0] {
                    self.search_stack(&m, list, weight);
                }
            }
        } else if m.ref_frame[0] == self.b.ref_frame[0] && m.ref_frame[1] == self.b.ref_frame[1] {
            self.compound_search_stack(&m, weight);
        }
    }

    fn search_stack(&mut self, m: &crate::frame::Mi, list: usize, weight: i32) {
        let mode = m.y_mode as i32;
        let large = block_width(m.mi_size).min(block_height(m.mi_size)) >= 8;
        let iv = &mut self.iv;
        let mut cand = if (mode == GLOBALMV || mode == GLOBAL_GLOBALMV)
            && iv.gm_type[self.b.ref_frame[0] as usize] as i32 > TRANSLATION
            && large
        {
            iv.global_mvs[0]
        } else {
            m.mv[list]
        };
        iv.lower_precision(&mut cand);
        if has_newmv(mode) {
            iv.new_mv_count += 1;
        }
        iv.found_match = true;
        let n = iv.num_mv_found;
        if let Some(idx) = (0..n).find(|&i| iv.ref_stack_mv[i][0] == cand) {
            iv.weight_stack[idx] += weight;
        } else if n < MAX_REF_MV_STACK_SIZE as usize {
            iv.ref_stack_mv[n][0] = cand;
            iv.weight_stack[n] = weight;
            iv.num_mv_found += 1;
        }
    }

    fn compound_search_stack(&mut self, m: &crate::frame::Mi, weight: i32) {
        let mut cands = m.mv;
        let mode = m.y_mode as i32;
        let iv = &mut self.iv;
        if mode == GLOBAL_GLOBALMV {
            for list in 0..2 {
                if iv.gm_type[self.b.ref_frame[list] as usize] as i32 > TRANSLATION {
                    cands[list] = iv.global_mvs[list];
                }
            }
        }
        iv.lower_precision(&mut cands[0]);
        iv.lower_precision(&mut cands[1]);
        iv.found_match = true;
        let n = iv.num_mv_found;
        if let Some(idx) = (0..n).find(|&i| iv.ref_stack_mv[i] == cands) {
            iv.weight_stack[idx] += weight;
        } else if n < MAX_REF_MV_STACK_SIZE as usize {
            iv.ref_stack_mv[n] = cands;
            iv.weight_stack[n] = weight;
            iv.num_mv_found += 1;
        }
        if has_newmv(mode) {
            iv.new_mv_count += 1;
        }
    }

    fn sort_stack(&mut self, start: usize, end: usize, _is_compound: bool) {
        let iv = &mut self.iv;
        let mut end = end;
        while end > start {
            let mut new_end = start;
            for idx in start + 1..end {
                if iv.weight_stack[idx - 1] < iv.weight_stack[idx] {
                    iv.weight_stack.swap(idx - 1, idx);
                    iv.ref_stack_mv.swap(idx - 1, idx);
                    new_end = idx;
                }
            }
            end = new_end;
        }
    }

    fn extra_search(&mut self, is_compound: bool) {
        let mut id_count = [0usize; 2];
        let mut diff_count = [0usize; 2];
        let mut id_mvs = [[[0i32; 2]; 2]; 2];
        let mut diff_mvs = [[[0i32; 2]; 2]; 2];
        let w4 = bw4(self.b.mi_size)
            .min(16)
            .min(self.mi_cols - self.b.mi_col);
        let h4 = bh4(self.b.mi_size)
            .min(16)
            .min(self.mi_rows - self.b.mi_row);
        let num4x4 = w4.min(h4);
        for pass in 0..2 {
            let mut idx = 0;
            while idx < num4x4 && self.iv.num_mv_found < 2 {
                let (mv_row, mv_col) = if pass == 0 {
                    (self.b.mi_row as isize - 1, (self.b.mi_col + idx) as isize)
                } else {
                    ((self.b.mi_row + idx) as isize, self.b.mi_col as isize - 1)
                };
                if !self.is_inside(mv_row, mv_col) {
                    break;
                }
                let m = *self.mi_at(mv_row as usize, mv_col as usize);
                // add_extra_mv_candidate
                if is_compound {
                    for cand_list in 0..2 {
                        let cand_ref = m.ref_frame[cand_list];
                        if cand_ref > INTRA_FRAME as i8 {
                            for list in 0..2 {
                                let mut cand = m.mv[cand_list];
                                if cand_ref == self.b.ref_frame[list] && id_count[list] < 2 {
                                    id_mvs[list][id_count[list]] = cand;
                                    id_count[list] += 1;
                                } else if diff_count[list] < 2 {
                                    if self.iv.sign_bias[cand_ref as usize]
                                        != self.iv.sign_bias[self.b.ref_frame[list] as usize]
                                    {
                                        cand = [-cand[0], -cand[1]];
                                    }
                                    diff_mvs[list][diff_count[list]] = cand;
                                    diff_count[list] += 1;
                                }
                            }
                        }
                    }
                } else {
                    for cand_list in 0..2 {
                        let cand_ref = m.ref_frame[cand_list];
                        if cand_ref > INTRA_FRAME as i8 {
                            let mut cand = m.mv[cand_list];
                            if self.iv.sign_bias[cand_ref as usize]
                                != self.iv.sign_bias[self.b.ref_frame[0] as usize]
                            {
                                cand = [-cand[0], -cand[1]];
                            }
                            let iv = &mut self.iv;
                            let n = iv.num_mv_found;
                            if !(0..n).any(|i| iv.ref_stack_mv[i][0] == cand) {
                                iv.ref_stack_mv[n][0] = cand;
                                iv.weight_stack[n] = 2;
                                iv.num_mv_found += 1;
                            }
                        }
                    }
                }
                idx += if pass == 0 {
                    bw4(m.mi_size)
                } else {
                    bh4(m.mi_size)
                };
            }
        }
        let iv = &mut self.iv;
        if is_compound {
            let mut combined = [[[0i32; 2]; 2]; 2];
            for list in 0..2 {
                let mut cc = 0;
                for idx in 0..id_count[list] {
                    combined[cc][list] = id_mvs[list][idx];
                    cc += 1;
                }
                let mut idx = 0;
                while idx < diff_count[list] && cc < 2 {
                    combined[cc][list] = diff_mvs[list][idx];
                    cc += 1;
                    idx += 1;
                }
                while cc < 2 {
                    combined[cc][list] = iv.global_mvs[list];
                    cc += 1;
                }
            }
            let n = iv.num_mv_found;
            if n == 1 {
                if combined[0][0] == iv.ref_stack_mv[0][0]
                    && combined[0][1] == iv.ref_stack_mv[0][1]
                {
                    iv.ref_stack_mv[n] = combined[1];
                } else {
                    iv.ref_stack_mv[n] = combined[0];
                }
                iv.weight_stack[n] = 2;
                iv.num_mv_found += 1;
            } else {
                for c in combined {
                    let n = iv.num_mv_found;
                    iv.ref_stack_mv[n] = c;
                    iv.weight_stack[n] = 2;
                    iv.num_mv_found += 1;
                }
            }
        } else {
            for idx in iv.num_mv_found..2 {
                iv.ref_stack_mv[idx][0] = iv.global_mvs[0];
            }
        }
    }

    fn clamp_mv_row(&self, v: i32, border: i32) -> i32 {
        let bh = bh4(self.b.mi_size) as i32;
        let to_top = -((self.b.mi_row as i32 * 4) * 8);
        let to_bottom = ((self.mi_rows as i32 - bh - self.b.mi_row as i32) * 4) * 8;
        clip3(to_top - border, to_bottom + border, v)
    }

    fn clamp_mv_col(&self, v: i32, border: i32) -> i32 {
        let bw = bw4(self.b.mi_size) as i32;
        let to_left = -((self.b.mi_col as i32 * 4) * 8);
        let to_right = ((self.mi_cols as i32 - bw - self.b.mi_col as i32) * 4) * 8;
        clip3(to_left - border, to_right + border, v)
    }

    fn context_and_clamping(&mut self, is_compound: bool, num_new: usize) {
        let bw = block_width(self.b.mi_size) as i32;
        let bh = block_height(self.b.mi_size) as i32;
        let n = self.iv.num_mv_found;
        for idx in 0..n {
            let mut z = 0;
            if idx + 1 < n {
                let w0 = self.iv.weight_stack[idx];
                let w1 = self.iv.weight_stack[idx + 1];
                if w0 >= REF_CAT_LEVEL {
                    if w1 < REF_CAT_LEVEL {
                        z = 1;
                    }
                } else {
                    z = 2;
                }
            }
            self.iv.drl_ctx_stack[idx] = z;
        }
        for list in 0..1 + is_compound as usize {
            for idx in 0..n {
                let mv = self.iv.ref_stack_mv[idx][list];
                let r = self.clamp_mv_row(mv[0], MV_BORDER + bh * 8);
                let c = self.clamp_mv_col(mv[1], MV_BORDER + bw * 8);
                self.iv.ref_stack_mv[idx][list] = [r, c];
            }
        }
        let iv = &mut self.iv;
        match iv.close_matches {
            0 => {
                iv.new_mv_ctx = iv.total_matches.min(1);
                iv.ref_mv_ctx = iv.total_matches;
            }
            1 => {
                iv.new_mv_ctx = 3 - num_new.min(1);
                iv.ref_mv_ctx = 2 + iv.total_matches;
            }
            _ => {
                iv.new_mv_ctx = 5 - num_new.min(1);
                iv.ref_mv_ctx = 5;
            }
        }
    }

    fn has_overlappable_candidates(&self) -> bool {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        if self.b.avail_u {
            let w4 = bw4(self.b.mi_size);
            let mut x4 = c;
            while x4 < self.mi_cols.min(c + w4) {
                if self.mi_at(r - 1, x4 | 1).ref_frame[0] > INTRA_FRAME as i8 {
                    return true;
                }
                x4 += 2;
            }
        }
        if self.b.avail_l {
            let h4 = bh4(self.b.mi_size);
            let mut y4 = r;
            while y4 < self.mi_rows.min(r + h4) {
                if self.mi_at(y4 | 1, c - 1).ref_frame[0] > INTRA_FRAME as i8 {
                    return true;
                }
                y4 += 2;
            }
        }
        false
    }

    fn find_warp_samples(&mut self) {
        self.iv.num_samples = 0;
        self.iv.num_samples_scanned = 0;
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        let w4 = bw4(self.b.mi_size);
        let h4 = bh4(self.b.mi_size);
        let mut do_top_left = true;
        let mut do_top_right = true;
        if self.b.avail_u {
            let src_w = bw4(self.mi_at(r - 1, c).mi_size);
            if w4 <= src_w {
                let col_offset = -((c & (src_w - 1)) as isize);
                if col_offset < 0 {
                    do_top_left = false;
                }
                if col_offset + src_w as isize > w4 as isize {
                    do_top_right = false;
                }
                self.add_sample(-1, 0);
            } else {
                let mut i = 0;
                while i < w4.min(self.mi_cols - c) {
                    let src_w = bw4(self.mi_at(r - 1, c + i).mi_size);
                    let step = w4.min(src_w);
                    self.add_sample(-1, i as isize);
                    i += step;
                }
            }
        }
        if self.b.avail_l {
            let src_h = bh4(self.mi_at(r, c - 1).mi_size);
            if h4 <= src_h {
                let row_offset = -((r & (src_h - 1)) as isize);
                if row_offset < 0 {
                    do_top_left = false;
                }
                self.add_sample(0, -1);
            } else {
                let mut i = 0;
                while i < h4.min(self.mi_rows - r) {
                    let src_h = bh4(self.mi_at(r + i, c - 1).mi_size);
                    let step = h4.min(src_h);
                    self.add_sample(i as isize, -1);
                    i += step;
                }
            }
        }
        if do_top_left {
            self.add_sample(-1, -1);
        }
        if do_top_right && w4.max(h4) <= 16 {
            self.add_sample(-1, w4 as isize);
        }
        if self.iv.num_samples == 0 && self.iv.num_samples_scanned > 0 {
            self.iv.num_samples = 1;
        }
    }

    fn add_sample(&mut self, dr: isize, dc: isize) {
        if self.iv.num_samples_scanned >= LEAST_SQUARES_SAMPLES_MAX as usize {
            return;
        }
        let mv_row = self.b.mi_row as isize + dr;
        let mv_col = self.b.mi_col as isize + dc;
        if !self.is_inside(mv_row, mv_col) {
            return;
        }
        let m = *self.mi_at(mv_row as usize, mv_col as usize);
        if !m.written || m.ref_frame[0] != self.b.ref_frame[0] || m.ref_frame[1] != NONE {
            return;
        }
        let cw4 = bw4(m.mi_size);
        let ch4 = bh4(m.mi_size);
        let cand_row = mv_row as usize & !(ch4 - 1);
        let cand_col = mv_col as usize & !(cw4 - 1);
        let mid_y = (cand_row * 4 + ch4 * 2) as i32 - 1;
        let mid_x = (cand_col * 4 + cw4 * 2) as i32 - 1;
        let threshold = clip3(
            16,
            112,
            block_width(self.b.mi_size).max(block_height(self.b.mi_size)) as i32,
        );
        let cmv = self.mi_at(cand_row, cand_col).mv[0];
        let mvd_row = (cmv[0] - self.b.mv[0][0]).abs();
        let mvd_col = (cmv[1] - self.b.mv[0][1]).abs();
        let valid = mvd_row + mvd_col <= threshold;
        let cand = [mid_y * 8, mid_x * 8, mid_y * 8 + cmv[0], mid_x * 8 + cmv[1]];
        let iv = &mut self.iv;
        iv.num_samples_scanned += 1;
        if !valid && iv.num_samples_scanned > 1 {
            return;
        }
        iv.cand_list[iv.num_samples] = cand;
        if valid {
            iv.num_samples += 1;
        }
    }

    // ---- 7.9 motion field estimation (frame level) ----

    pub(crate) fn motion_field_estimation(&mut self, refs: &Refs) {
        let (w8, h8) = (self.iv.w8, self.iv.h8);
        let len = 8 * w8 * h8;
        let mut mf_arc = std::mem::replace(&mut self.iv.motion_field, Arc::new(Vec::new()));
        let mf_vec = Arc::get_mut(&mut mf_arc);
        let mut mf = if let Some(v) = mf_vec {
            v.resize(len, [INVALID_MV, INVALID_MV]);
            v.fill([INVALID_MV, INVALID_MV]);
            std::mem::take(v)
        } else {
            vec![[INVALID_MV, INVALID_MV]; len]
        };
        let Some(last) = refs.frames[LAST_FRAME as usize].as_ref() else {
            self.iv.motion_field = Arc::new(mf);
            return;
        };
        let cur_gold = self.iv.order_hints[GOLDEN_FRAME as usize];
        let last_alt = last.saved_order_hints[ALTREF_FRAME as usize];
        if last_alt != cur_gold {
            self.projection(refs, LAST_FRAME as usize, -1, &mut mf);
        }
        let mut ref_stamp = MFMV_STACK_SIZE - 2;
        let oh = self.iv.order_hint;
        let dist = |s: &Self, r: i32| s.iv.dist(s.iv.order_hints[r as usize], oh);
        if dist(self, BWDREF_FRAME) > 0 && self.projection(refs, BWDREF_FRAME as usize, 1, &mut mf)
        {
            ref_stamp -= 1;
        }
        if dist(self, ALTREF2_FRAME) > 0
            && self.projection(refs, ALTREF2_FRAME as usize, 1, &mut mf)
        {
            ref_stamp -= 1;
        }
        if dist(self, ALTREF_FRAME) > 0
            && ref_stamp >= 0
            && self.projection(refs, ALTREF_FRAME as usize, 1, &mut mf)
        {
            ref_stamp -= 1;
        }
        if ref_stamp >= 0 {
            self.projection(refs, LAST2_FRAME as usize, -1, &mut mf);
        }
        self.iv.motion_field = Arc::new(mf);
    }

    fn projection(&mut self, refs: &Refs, src: usize, dst_sign: i32, mf: &mut [Mv]) -> bool {
        let Some(f) = refs.frames[src].as_ref() else {
            return false;
        };
        if f.mi_rows != self.mi_rows || f.mi_cols != self.mi_cols || matches!(f.frame_type, 0 | 2) {
            return false;
        }
        if f.mf_ref_frames.is_empty() {
            return false;
        }
        let (w8, h8) = (self.iv.w8, self.iv.h8);
        let iv = &mut self.iv;
        let ref_to_cur = iv.dist(iv.order_hints[src], iv.order_hint);
        for y8 in 0..h8 {
            for x8 in 0..w8 {
                let row = 2 * y8 + 1;
                let col = 2 * x8 + 1;
                let src_ref = f.mf_ref_frames[row * f.mi_cols + col];
                if src_ref <= INTRA_FRAME as i8 {
                    continue;
                }
                let ref_offset =
                    iv.dist(iv.order_hints[src], f.saved_order_hints[src_ref as usize]);
                let pos_valid = ref_to_cur.abs() <= MAX_FRAME_DISTANCE
                    && ref_offset.abs() <= MAX_FRAME_DISTANCE
                    && ref_offset > 0;
                if !pos_valid {
                    continue;
                }
                let mv = f.mf_mvs[row * f.mi_cols + col];
                let proj = mv_projection(mv, ref_to_cur * dst_sign, ref_offset);
                let (py, vy) = project(
                    y8 as i32,
                    proj[0],
                    dst_sign,
                    (self.mi_rows >> 1) as i32,
                    MAX_OFFSET_HEIGHT,
                );
                let (px, vx) = project(
                    x8 as i32,
                    proj[1],
                    dst_sign,
                    (self.mi_cols >> 1) as i32,
                    MAX_OFFSET_WIDTH,
                );
                if !(vy && vx) {
                    continue;
                }
                for dst in LAST_FRAME as usize..=ALTREF_FRAME as usize {
                    let ref_to_dst = iv.dist(iv.order_hint, iv.order_hints[dst]);
                    let p = mv_projection(mv, ref_to_dst, ref_offset);
                    mf[(dst * h8 + py as usize) * w8 + px as usize] = p;
                }
            }
        }
        true
    }

    /// Motion field motion vector storage (7.19): (MfRefFrames, MfMvs).
    pub(crate) fn motion_field_storage(&self) -> (Vec<i8>, Vec<Mv>) {
        let n = self.mi_rows * self.mi_cols;
        let mut refs = vec![NONE; n];
        let mut mvs = vec![[0, 0]; n];
        if self.frame_is_intra {
            return (refs, mvs);
        }
        for row in 0..self.mi_rows {
            for col in 0..self.mi_cols {
                let m = self.mi_at(row, col);
                let i = row * self.mi_cols + col;
                for list in 0..2 {
                    let r = m.ref_frame[list];
                    if r > INTRA_FRAME as i8 {
                        let dist = self
                            .iv
                            .dist(self.iv.order_hints[r as usize], self.iv.order_hint);
                        if dist < 0 {
                            let mv = m.mv[list];
                            if mv[0].abs() <= REFMVS_LIMIT && mv[1].abs() <= REFMVS_LIMIT {
                                refs[i] = r;
                                mvs[i] = mv;
                            }
                        }
                    }
                }
            }
        }
        (refs, mvs)
    }

    // ---- 7.11.3 inter prediction ----

    fn rounding(&self, is_compound: bool) -> (u32, u32, u32) {
        let mut r0 = 3;
        let mut r1 = if is_compound { 7 } else { 11 };
        if self.bit_depth == 12 {
            r0 += 2;
            if !is_compound {
                r1 -= 2;
            }
        }
        (r0, r1, 2 * FILTER_BITS as u32 - (r0 + r1))
    }

    /// Motion vector scaling (7.11.3.3): (startX, startY, stepX, stepY).
    fn scale_mv(
        &self,
        plane: usize,
        ref_w: usize,
        ref_h: usize,
        x: usize,
        y: usize,
        mv: Mv,
    ) -> (i64, i64, i64, i64) {
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let fw = self.frame_width as i64;
        let fh = self.frame_height as i64;
        let x_scale = ((ref_w as i64) << REF_SCALE_SHIFT) + fw / 2;
        let x_scale = x_scale / fw;
        let y_scale = (((ref_h as i64) << REF_SCALE_SHIFT) + fh / 2) / fh;
        let half = 1i64 << (SUBPEL_BITS - 1);
        let orig_x = ((x as i64) << SUBPEL_BITS) + ((2 * mv[1] as i64) >> sx) + half;
        let orig_y = ((y as i64) << SUBPEL_BITS) + ((2 * mv[0] as i64) >> sy) + half;
        let base_x = orig_x * x_scale - (half << REF_SCALE_SHIFT);
        let base_y = orig_y * y_scale - (half << REF_SCALE_SHIFT);
        let off = (1i64 << (SCALE_SUBPEL_BITS - SUBPEL_BITS)) / 2;
        let sh = (REF_SCALE_SHIFT + SUBPEL_BITS - SCALE_SUBPEL_BITS) as u32;
        (
            round2signed_64(base_x, sh) + off,
            round2signed_64(base_y, sh) + off,
            round2signed_64(x_scale, (REF_SCALE_SHIFT - SCALE_SUBPEL_BITS) as u32),
            round2signed_64(y_scale, (REF_SCALE_SHIFT - SCALE_SUBPEL_BITS) as u32),
        )
    }

    /// Block inter prediction process (7.11.3.4) into `pred` (`w * h`,
    /// row stride `w`), with `tmp` as the intermediate buffer.
    #[allow(clippy::too_many_arguments)]
    fn block_inter(
        &self,
        src: &Src,
        plane: usize,
        x: i64,
        y: i64,
        step_x: i64,
        step_y: i64,
        w: usize,
        h: usize,
        filters: [u8; 2],
        r0: u32,
        r1: u32,
        tmp: &mut Vec<i32>,
        pred: &mut [i32],
    ) -> Result<()> {
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let last_x = ((src.clamp_w + sx) >> sx) as i64 - 1;
        let last_y = ((src.clamp_h + sy) >> sy) as i64 - 1;
        match src.planes {
            Planes::Cur(planes) => mc_block(
                &planes[plane],
                last_x,
                last_y,
                x,
                y,
                step_x,
                step_y,
                w,
                h,
                filters,
                r0,
                r1,
                tmp,
                pred,
            ),
            Planes::Ref(f) => {
                let ih = (((h as i64 - 1) * step_y + (1 << SCALE_SUBPEL_BITS) - 1)
                    >> SCALE_SUBPEL_BITS)
                    + 8;
                let max_row = clip3(0, last_y, (y >> SCALE_SUBPEL_BITS) - 3 + ih - 1);
                wait_rows(f, plane, max_row as usize)?;
                mc_block(
                    &f.planes[plane],
                    last_x,
                    last_y,
                    x,
                    y,
                    step_x,
                    step_y,
                    w,
                    h,
                    filters,
                    r0,
                    r1,
                    tmp,
                    pred,
                )
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn block_warp(
        &self,
        src: &Src,
        params: &[i32; 6],
        plane: usize,
        x: usize,
        y: usize,
        i8: usize,
        j8: usize,
        w: usize,
        h: usize,
        r0: u32,
        r1: u32,
        pred: &mut [i32],
    ) -> Result<()> {
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let last_x = ((src.clamp_w + sx) >> sx) as i64 - 1;
        let last_y = ((src.clamp_h + sy) >> sy) as i64 - 1;
        let src_x = ((x + j8 * 8 + 4) << sx) as i64;
        let src_y = ((y + i8 * 8 + 4) << sy) as i64;
        let dst_x = params[2] as i64 * src_x + params[3] as i64 * src_y + params[0] as i64;
        let dst_y = params[4] as i64 * src_x + params[5] as i64 * src_y + params[1] as i64;
        let (_, alpha, beta, gamma, delta) = setup_shear(params);
        let x4 = dst_x >> sx;
        let y4 = dst_y >> sy;
        let ix4 = x4 >> WARPEDMODEL_PREC_BITS;
        let sx4 = (x4 & ((1 << WARPEDMODEL_PREC_BITS) - 1)) as i32;
        let iy4 = y4 >> WARPEDMODEL_PREC_BITS;
        let sy4 = (y4 & ((1 << WARPEDMODEL_PREC_BITS) - 1)) as i32;
        let h_pass = |p: &dyn Rows| {
            let mut inter = [[0i32; 8]; 15];
            for i1 in -7i32..8 {
                let yy = clip3(0, last_y, iy4 + i1 as i64) as usize;
                let row = p.row(yy);
                for i2 in -4i32..4 {
                    let sxv = sx4 + alpha * i2 + beta * i1;
                    let offs = (round2(sxv, WARPEDDIFF_PREC_BITS as u32) + WARPEDPIXEL_PREC_SHIFTS)
                        as usize;
                    let mut s = 0i32;
                    for i3 in 0..8 {
                        let xx = clip3(0, last_x, ix4 + i2 as i64 - 3 + i3 as i64) as usize;
                        s += WARPED_FILTERS[offs][i3] as i32 * row[xx] as i32;
                    }
                    inter[(i1 + 7) as usize][(i2 + 4) as usize] = round2(s, r0);
                }
            }
            inter
        };
        let inter = match src.planes {
            Planes::Cur(planes) => h_pass(&planes[plane]),
            Planes::Ref(f) => {
                wait_rows(f, plane, clip3(0, last_y, iy4 + 7) as usize)?;
                h_pass(&f.planes[plane])
            }
        };
        let lim_i = 4.min(h as i32 - i8 as i32 * 8 - 4);
        let lim_j = 4.min(w as i32 - j8 as i32 * 8 - 4);
        for i1 in -4..lim_i {
            for i2 in -4..lim_j {
                let syv = sy4 + gamma * i2 + delta * i1;
                let offs =
                    (round2(syv, WARPEDDIFF_PREC_BITS as u32) + WARPEDPIXEL_PREC_SHIFTS) as usize;
                let mut s = 0i32;
                for i3 in 0..8 {
                    s += WARPED_FILTERS[offs][i3] as i32
                        * inter[(i1 + i3 as i32 + 4) as usize][(i2 + 4) as usize];
                }
                let py = (i8 as i32 * 8 + i1 + 4) as usize;
                let px = (j8 as i32 * 8 + i2 + 4) as usize;
                pred[py * w + px] = round2(s, r1);
            }
        }
        Ok(())
    }

    fn warp_estimation(&mut self) {
        let mut a = [[0i64; 2]; 2];
        let mut bx = [0i64; 2];
        let mut by = [0i64; 2];
        let w4 = bw4(self.b.mi_size) as i64;
        let h4 = bh4(self.b.mi_size) as i64;
        let mid_y = self.b.mi_row as i64 * 4 + h4 * 2 - 1;
        let mid_x = self.b.mi_col as i64 * 4 + w4 * 2 - 1;
        let suy = mid_y * 8;
        let sux = mid_x * 8;
        let mv = self.b.mv[0];
        let duy = suy + mv[0] as i64;
        let dux = sux + mv[1] as i64;
        let ls = |a: i64, b: i64| ((a * b) >> 2) + (a + b);
        let iv = &mut self.iv;
        for i in 0..iv.num_samples {
            let c = iv.cand_list[i];
            let sy = c[0] as i64 - suy;
            let sx = c[1] as i64 - sux;
            let dy = c[2] as i64 - duy;
            let dx = c[3] as i64 - dux;
            if (sx - dx).abs() < LS_MV_MAX as i64 && (sy - dy).abs() < LS_MV_MAX as i64 {
                a[0][0] += ls(sx, sx) + 8;
                a[0][1] += ls(sx, sy) + 4;
                a[1][1] += ls(sy, sy) + 8;
                bx[0] += ls(sx, dx) + 8;
                bx[1] += ls(sy, dx) + 4;
                by[0] += ls(sx, dy) + 4;
                by[1] += ls(sy, dy) + 8;
            }
        }
        let det = a[0][0] * a[1][1] - a[0][1] * a[0][1];
        iv.local_valid = det != 0;
        if det == 0 {
            return;
        }
        let (mut div_shift, mut div_factor) = resolve_divisor(det);
        div_shift -= WARPEDMODEL_PREC_BITS;
        if div_shift < 0 {
            div_factor <<= -div_shift;
            div_shift = 0;
        }
        let nondiag = |v: i64| -> i32 {
            clip3(
                -WARPEDMODEL_NONDIAGAFFINE_CLAMP as i64 + 1,
                WARPEDMODEL_NONDIAGAFFINE_CLAMP as i64 - 1,
                round2signed_128(v as i128 * div_factor as i128, div_shift as u32),
            ) as i32
        };
        let diag = |v: i64| -> i32 {
            clip3(
                (1i64 << WARPEDMODEL_PREC_BITS) - WARPEDMODEL_NONDIAGAFFINE_CLAMP as i64 + 1,
                (1i64 << WARPEDMODEL_PREC_BITS) + WARPEDMODEL_NONDIAGAFFINE_CLAMP as i64 - 1,
                round2signed_128(v as i128 * div_factor as i128, div_shift as u32),
            ) as i32
        };
        let mut p = [0i32; 6];
        p[2] = diag(a[1][1] * bx[0] - a[0][1] * bx[1]);
        p[3] = nondiag(-a[0][1] * bx[0] + a[0][0] * bx[1]);
        p[4] = nondiag(a[1][1] * by[0] - a[0][1] * by[1]);
        p[5] = diag(-a[0][1] * by[0] + a[0][0] * by[1]);
        let vx = mv[1] as i64 * (1 << (WARPEDMODEL_PREC_BITS - 3))
            - (mid_x * (p[2] as i64 - (1 << WARPEDMODEL_PREC_BITS)) + mid_y * p[3] as i64);
        let vy = mv[0] as i64 * (1 << (WARPEDMODEL_PREC_BITS - 3))
            - (mid_x * p[4] as i64 + mid_y * (p[5] as i64 - (1 << WARPEDMODEL_PREC_BITS)));
        let clamp = WARPEDMODEL_TRANS_CLAMP as i64;
        p[0] = clip3(-clamp, clamp - 1, vx) as i32;
        p[1] = clip3(-clamp, clamp - 1, vy) as i32;
        iv.local_warp = p;
    }

    fn ref_src<'a>(&'a self, refs: &'a Refs, rf: i8, intrabc: bool) -> Option<Src<'a>> {
        if intrabc {
            return Some(Src {
                planes: Planes::Cur(&self.cur),
                up_w: self.upscaled_width,
                h: self.frame_height,
                clamp_w: self.mi_cols * 4,
                clamp_h: self.mi_rows * 4,
            });
        }
        let f = refs.frames[rf as usize].as_ref()?;
        Some(Src {
            planes: Planes::Ref(f),
            up_w: f.upscaled_width,
            h: f.frame_height,
            clamp_w: f.upscaled_width,
            clamp_h: f.frame_height,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn predict_inter(
        &mut self,
        refs: &Refs,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        cand_row: usize,
        cand_col: usize,
    ) -> Result<()> {
        let cand = *self.mi_at(cand_row, cand_col);
        let is_compound = cand.ref_frame[1] > INTRA_FRAME as i8;
        let (r0, r1, post) = self.rounding(is_compound);
        let motion_mode = self.b.motion_mode as i32;
        if plane == 0 && motion_mode == LOCALWARP {
            self.warp_estimation();
            if self.iv.local_valid {
                self.iv.local_valid = setup_shear(&self.iv.local_warp).0;
            }
        }
        let y_mode = self.b.y_mode as i32;
        let intrabc = self.b.use_intrabc;
        let mut preds = std::mem::take(&mut self.iv.mc_pred);
        let mut tmp = std::mem::take(&mut self.iv.mc_tmp);
        for list in 0..1 + is_compound as usize {
            let rf = cand.ref_frame[list];
            let global_valid = if (y_mode == GLOBALMV || y_mode == GLOBAL_GLOBALMV)
                && self.iv.gm_type[rf.max(0) as usize] as i32 > TRANSLATION
            {
                setup_shear(&self.iv.gm_params[rf as usize]).0
            } else {
                false
            };
            let use_warp = if w < 8 || h < 8 || self.iv.force_integer_mv {
                0
            } else if motion_mode == LOCALWARP && self.iv.local_valid {
                1
            } else if (y_mode == GLOBALMV || y_mode == GLOBAL_GLOBALMV)
                && self.iv.gm_type[rf.max(0) as usize] as i32 > TRANSLATION
                && !self.is_scaled(refs, rf)
                && global_valid
            {
                2
            } else {
                0
            };
            let src = self
                .ref_src(refs, rf, intrabc)
                .ok_or_else(|| rpv_core::Error::Invalid("AV1 inter reference absent".into()))?;
            let (ref_w, ref_h) = if intrabc {
                (self.upscaled_width, self.frame_height)
            } else {
                (src.up_w, src.h)
            };
            if use_warp != 0 {
                let params = if use_warp == 1 {
                    self.iv.local_warp
                } else {
                    self.iv.gm_params[rf as usize]
                };
                let pred = &mut preds[list][..w * h];
                for i8 in 0..=((h - 1) >> 3) {
                    for j8 in 0..=((w - 1) >> 3) {
                        self.block_warp(&src, &params, plane, x, y, i8, j8, w, h, r0, r1, pred)?;
                    }
                }
            } else {
                let (sx0, sy0, stx, sty) = self.scale_mv(plane, ref_w, ref_h, x, y, cand.mv[list]);
                self.block_inter(
                    &src,
                    plane,
                    sx0,
                    sy0,
                    stx,
                    sty,
                    w,
                    h,
                    cand.interp_filter,
                    r0,
                    r1,
                    &mut tmp,
                    &mut preds[list],
                )?;
            }
        }
        let ct = self.iv.compound_type as i32;
        if ct == COMPOUND_WEDGE && plane == 0 {
            let m = &wedge_masks()
                [(self.b.mi_size as usize * 2 + self.iv.wedge_sign) * 16 + self.iv.wedge_index];
            for i in 0..h {
                for j in 0..w {
                    self.iv.mask[i * 128 + j] = m[i * w + j] as i32;
                }
            }
        } else if ct == COMPOUND_INTRA {
            let size_scale = MAX_SB_SIZE as usize / h.max(w);
            let mode = self.b.interintra_mode as i32;
            for i in 0..h {
                for j in 0..w {
                    self.iv.mask[i * 128 + j] = if mode == II_V_PRED {
                        II_WEIGHTS_1D[i * size_scale] as i32
                    } else if mode == II_H_PRED {
                        II_WEIGHTS_1D[j * size_scale] as i32
                    } else if mode == II_SMOOTH_PRED {
                        II_WEIGHTS_1D[i.min(j) * size_scale] as i32
                    } else {
                        32
                    };
                }
            }
        } else if ct == COMPOUND_DIFFWTD && plane == 0 {
            for i in 0..h {
                for j in 0..w {
                    let diff = (preds[0][i * w + j] - preds[1][i * w + j]).abs();
                    let diff = round2(diff, (self.bit_depth - 8) + post);
                    let m = clip3(0, 64, 38 + diff / 16);
                    self.iv.mask[i * 128 + j] = if self.iv.mask_type { 64 - m } else { m };
                }
            }
        }
        let (mut fwd, mut bck) = (0, 0);
        if ct == COMPOUND_DISTANCE {
            let mut dist = [0i32; 2];
            for (list, d) in dist.iter_mut().enumerate() {
                let hh = self.iv.order_hints[cand.ref_frame[list] as usize];
                *d = clip3(
                    0,
                    MAX_FRAME_DISTANCE,
                    self.iv.dist(hh, self.iv.order_hint).abs(),
                );
            }
            let d0 = dist[1];
            let d1 = dist[0];
            let order = (d0 <= d1) as usize;
            if d0 == 0 || d1 == 0 {
                fwd = QUANT_DIST_LOOKUP[3][order] as i32;
                bck = QUANT_DIST_LOOKUP[3][1 - order] as i32;
            } else {
                let mut i = 0;
                while i < 3 {
                    let c0 = QUANT_DIST_WEIGHT[i][order] as i32;
                    let c1 = QUANT_DIST_WEIGHT[i][1 - order] as i32;
                    if order == 1 {
                        if d0 * c0 > d1 * c1 {
                            break;
                        }
                    } else if d0 * c0 < d1 * c1 {
                        break;
                    }
                    i += 1;
                }
                fwd = QUANT_DIST_LOOKUP[i][order] as i32;
                bck = QUANT_DIST_LOOKUP[i][1 - order] as i32;
            }
        }
        let maxv = (1i32 << self.bit_depth) - 1;
        let interintra = self.b.interintra;
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let wedge_ii = self.iv.wedge_interintra;
        let mask = &self.iv.mask;
        let p = &mut self.cur[plane];
        let (p0, p1) = (&preds[0], &preds[1]);
        if !is_compound && !interintra {
            for i in 0..h {
                let out = &mut p.data[(y + i) * p.stride + x..][..w];
                crate::simd::store_pred_clamped(&p0[i * w..(i + 1) * w], out, maxv);
            }
        } else if ct == COMPOUND_AVERAGE {
            let sh = 1 + post;
            let rnd = 1 << (sh - 1);
            for i in 0..h {
                let out = &mut p.data[(y + i) * p.stride + x..][..w];
                let a = &p0[i * w..(i + 1) * w];
                let b = &p1[i * w..(i + 1) * w];
                crate::simd::compound_avg_store(a, b, out, sh, rnd, maxv);
            }
        } else if ct == COMPOUND_DISTANCE {
            let sh = 4 + post;
            let rnd = 1 << (sh - 1);
            for i in 0..h {
                let out = &mut p.data[(y + i) * p.stride + x..][..w];
                let a = &p0[i * w..(i + 1) * w];
                let b = &p1[i * w..(i + 1) * w];
                for ((o, &u), &v) in out.iter_mut().zip(a).zip(b) {
                    *o = ((fwd * u + bck * v + rnd) >> sh).clamp(0, maxv) as u16;
                }
            }
        } else {
            for i in 0..h {
                for j in 0..w {
                    let idx = (y + i) * p.stride + x + j;
                    let m = if (sx == 0 && sy == 0) || (interintra && !wedge_ii) {
                        mask[i * 128 + j]
                    } else if sx != 0 && sy == 0 {
                        round2(mask[i * 128 + 2 * j] + mask[i * 128 + 2 * j + 1], 1)
                    } else {
                        round2(
                            mask[2 * i * 128 + 2 * j]
                                + mask[2 * i * 128 + 2 * j + 1]
                                + mask[(2 * i + 1) * 128 + 2 * j]
                                + mask[(2 * i + 1) * 128 + 2 * j + 1],
                            2,
                        )
                    };
                    let v = if interintra {
                        let q0 = clip3(0, maxv, round2(p0[i * w + j], post));
                        let q1 = p.data[idx] as i32;
                        round2(m * q1 + (64 - m) * q0, 6)
                    } else {
                        clip3(
                            0,
                            maxv,
                            round2(m * p0[i * w + j] + (64 - m) * p1[i * w + j], 6 + post),
                        )
                    };
                    p.data[idx] = v as u16;
                }
            }
        }
        self.iv.mc_pred = preds;
        self.iv.mc_tmp = tmp;
        if motion_mode == OBMC {
            self.overlapped(refs, plane, w, h)?;
        }
        Ok(())
    }

    fn overlapped(&mut self, refs: &Refs, plane: usize, w: usize, h: usize) -> Result<()> {
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let (mr, mc) = (self.b.mi_row, self.b.mi_col);
        let ms = self.b.mi_size;
        let maxv = (1i32 << self.bit_depth) - 1;
        let (r0, r1, _) = self.rounding(false);
        let mut jobs = Vec::new();
        if self.b.avail_u && self.plane_residual_size(ms, plane) >= BLOCK_8X8 as u8 {
            let w4 = bw4(ms);
            let mut x4 = mc;
            let mut count = 0;
            let limit = 4.min(MI_WIDTH_LOG2[ms as usize] as usize);
            while count < limit && x4 < self.mi_cols.min(mc + w4) {
                let cand_row = mr - 1;
                let cand_col = x4 | 1;
                let cs = self.mi_at(cand_row, cand_col).mi_size;
                let step4 = clip3(2, 16, bw4(cs));
                if self.mi_at(cand_row, cand_col).ref_frame[0] > INTRA_FRAME as i8 {
                    count += 1;
                    let pw = w.min((step4 * 4) >> sx);
                    let ph = (h >> 1).min(32 >> sy);
                    jobs.push((0, cand_row, cand_col, x4, mr, pw, ph));
                }
                x4 += step4;
            }
        }
        if self.b.avail_l {
            let h4 = bh4(ms);
            let mut y4 = mr;
            let mut count = 0;
            let limit = 4.min(MI_HEIGHT_LOG2[ms as usize] as usize);
            while count < limit && y4 < self.mi_rows.min(mr + h4) {
                let cand_col = mc - 1;
                let cand_row = y4 | 1;
                let cs = self.mi_at(cand_row, cand_col).mi_size;
                let step4 = clip3(2, 16, bh4(cs));
                if self.mi_at(cand_row, cand_col).ref_frame[0] > INTRA_FRAME as i8 {
                    count += 1;
                    let pw = (w >> 1).min(32 >> sx);
                    let ph = h.min((step4 * 4) >> sy);
                    jobs.push((1, cand_row, cand_col, mc, y4, pw, ph));
                }
                y4 += step4;
            }
        }
        for (pass, cand_row, cand_col, x4, y4, pw, ph) in jobs {
            let mut obmc = std::mem::take(&mut self.iv.mc_pred[0]);
            let mut tmp = std::mem::take(&mut self.iv.mc_tmp);
            let cand = *self.mi_at(cand_row, cand_col);
            let pred_x = (x4 * 4) >> sx;
            let pred_y = (y4 * 4) >> sy;
            let src = self
                .ref_src(refs, cand.ref_frame[0], false)
                .ok_or_else(|| rpv_core::Error::Invalid("AV1 OBMC reference absent".into()))?;
            let (a, b, c, d) = self.scale_mv(plane, src.up_w, src.h, pred_x, pred_y, cand.mv[0]);
            self.block_inter(
                &src,
                plane,
                a,
                b,
                c,
                d,
                pw,
                ph,
                cand.interp_filter,
                r0,
                r1,
                &mut tmp,
                &mut obmc,
            )?;
            self.iv.mc_tmp = tmp;
            let mask = obmc_mask(if pass == 0 { ph } else { pw });
            let p = &mut self.cur[plane];
            for i in 0..ph {
                for j in 0..pw {
                    let m = if pass == 0 { mask[i] } else { mask[j] } as i32;
                    let o = clip3(0, maxv, obmc[i * pw + j]);
                    let idx = (pred_y + i) * p.stride + pred_x + j;
                    p.data[idx] = round2(m * p.data[idx] as i32 + (64 - m) * o, 6) as u16;
                }
            }
            self.iv.mc_pred[0] = obmc;
        }
        Ok(())
    }
}

/// Waits until plane row `y` of reference `f` is published.
#[inline]
fn wait_rows(f: &RefFrame, plane: usize, y: usize) -> Result<()> {
    let sy = if plane == 0 { 0 } else { f.sub_y as usize };
    f.progress.wait((((y + (8 >> sy)) / (64 >> sy)) + 1) as u32)
}

/// Filter index for a block dimension (4-tap variants for 4-wide blocks).
#[inline(always)]
fn small_filter(f: u8, n: usize) -> usize {
    let f = f as i32;
    if n <= 4 {
        if f == EIGHTTAP || f == EIGHTTAP_SHARP {
            return 4;
        } else if f == EIGHTTAP_SMOOTH {
            return 5;
        }
    }
    f as usize
}

/// The window `x0..x0 + n` of one reference row with the column clamp of
/// 7.11.3.4 applied; borrows the row directly when no clamp is needed.
#[inline(always)]
fn clamped_row<'a>(
    row: &'a [u16],
    x0: i64,
    n: usize,
    last_x: i64,
    buf: &'a mut [u16],
) -> &'a [u16] {
    if x0 >= 0 && x0 + n as i64 - 1 <= last_x {
        &row[x0 as usize..x0 as usize + n]
    } else {
        for (i, v) in buf[..n].iter_mut().enumerate() {
            *v = row[clip3(0, last_x, x0 + i as i64) as usize];
        }
        &buf[..n]
    }
}

/// Horizontal 8-tap pass over one row window of `w + 7` samples.
#[inline(always)]
fn filter_row(win: &[u16], f: &[i16; 8], r0: u32, out: &mut [i32]) {
    crate::simd::mc_filter_h(win, f, r0, out);
}

/// Block inter prediction process (7.11.3.4) for one plane of a reference.
/// The unscaled case (steps of exactly one sample) keeps the filter phase
/// constant across the block, so it runs as separable row passes; scaled
/// references take the general per-sample path. Both compute exactly the
/// specification's sums and roundings.
#[allow(clippy::too_many_arguments)]
fn mc_block<R: Rows>(
    p: &R,
    last_x: i64,
    last_y: i64,
    x: i64,
    y: i64,
    step_x: i64,
    step_y: i64,
    w: usize,
    h: usize,
    filters: [u8; 2],
    r0: u32,
    r1: u32,
    tmp: &mut Vec<i32>,
    pred: &mut [i32],
) {
    let fh = small_filter(filters[1], w);
    let fv = small_filter(filters[0], h);
    let pred = &mut pred[..w * h];
    let unit = 1i64 << SCALE_SUBPEL_BITS;
    if step_x == unit && step_y == unit {
        let fx = ((x >> 6) & SUBPEL_MASK as i64) as usize;
        let fy = ((y >> 6) & SUBPEL_MASK as i64) as usize;
        let x0 = (x >> SCALE_SUBPEL_BITS) - 3;
        let y0 = (y >> SCALE_SUBPEL_BITS) - 3;
        if fx == 0 && fy == 0 && r0 <= 7 && r1 >= 1 && r0 + r1 <= 14 {
            let mut ebuf = [0u16; 136];
            let sh = 14 - r0 - r1;
            for r in 0..h {
                let yy = clip3(0, last_y, y0 + (3 + r) as i64) as usize;
                let row = p.row(yy);
                let win = clamped_row(row, x0 + 3, w, last_x, &mut ebuf);
                let out = &mut pred[r * w..(r + 1) * w];
                if sh == 0 {
                    for (o, &s) in out.iter_mut().zip(win) {
                        *o = s as i32;
                    }
                } else {
                    for (o, &s) in out.iter_mut().zip(win) {
                        *o = (s as i32) << sh;
                    }
                }
            }
            return;
        }
        // With a zero vertical phase only the centre tap is non-zero, so
        // only intermediate rows 3..3 + h contribute.
        let (row_start, rows) = if fy == 0 { (3, h) } else { (0, h + 7) };
        if tmp.len() < rows * w {
            tmp.resize(rows * w, 0);
        }
        let mut ebuf = [0u16; 136];
        let hf = &SUBPEL_FILTERS[fh][fx];
        for r in 0..rows {
            let yy = clip3(0, last_y, y0 + (row_start + r) as i64) as usize;
            let row = p.row(yy);
            let out = &mut tmp[r * w..(r + 1) * w];
            if fx == 0 {
                // Identity phase: 128 * s rounded by r0 is exact.
                let win = clamped_row(row, x0 + 3, w, last_x, &mut ebuf);
                let sh = 7 - r0;
                for (o, &s) in out.iter_mut().zip(win) {
                    *o = (s as i32) << sh;
                }
            } else {
                let win = clamped_row(row, x0, w + 7, last_x, &mut ebuf);
                filter_row(win, hf, r0, out);
            }
        }
        let rnd = 1 << (r1 - 1);
        if fy == 0 {
            crate::simd::mc_identity_v(&tmp[..w * h], rnd, r1, pred);
        } else {
            let vf = &SUBPEL_FILTERS[fv][fy];
            for r in 0..h {
                let rows = [
                    &tmp[r * w..(r + 1) * w],
                    &tmp[(r + 1) * w..(r + 2) * w],
                    &tmp[(r + 2) * w..(r + 3) * w],
                    &tmp[(r + 3) * w..(r + 4) * w],
                    &tmp[(r + 4) * w..(r + 5) * w],
                    &tmp[(r + 5) * w..(r + 6) * w],
                    &tmp[(r + 6) * w..(r + 7) * w],
                    &tmp[(r + 7) * w..(r + 8) * w],
                ];
                crate::simd::mc_filter_v(rows, vf, r1, &mut pred[r * w..(r + 1) * w]);
            }
        }
        return;
    }
    let ih = ((((h as i64 - 1) * step_y + (1 << SCALE_SUBPEL_BITS) - 1) >> SCALE_SUBPEL_BITS) + 8)
        as usize;
    if tmp.len() < ih * w {
        tmp.resize(ih * w, 0);
    }
    for r in 0..ih {
        let yy = clip3(0, last_y, (y >> 10) + r as i64 - 3) as usize;
        let row = p.row(yy);
        for c in 0..w {
            let pos = x + step_x * c as i64;
            let f = &SUBPEL_FILTERS[fh][((pos >> 6) & SUBPEL_MASK as i64) as usize];
            let mut s = 0i32;
            for t in 0..8 {
                let xx = clip3(0, last_x, (pos >> 10) + t as i64 - 3) as usize;
                s += f[t] as i32 * row[xx] as i32;
            }
            tmp[r * w + c] = round2(s, r0);
        }
    }
    for r in 0..h {
        let pos = (y & 1023) + step_y * r as i64;
        let f = &SUBPEL_FILTERS[fv][((pos >> 6) & SUBPEL_MASK as i64) as usize];
        let base = (pos >> 10) as usize;
        for c in 0..w {
            let mut s = 0i32;
            for t in 0..8 {
                s += f[t] as i32 * tmp[(base + t) * w + c];
            }
            pred[r * w + c] = round2(s, r1);
        }
    }
}

fn round2signed_128(x: i128, n: u32) -> i64 {
    let r = |v: i128| {
        if n == 0 {
            v
        } else {
            (v + (1i128 << (n - 1))) >> n
        }
    };
    (if x >= 0 { r(x) } else { -r(-x) }) as i64
}

fn mv_projection(mv: Mv, numerator: i32, denominator: i32) -> Mv {
    let den = denominator.min(MAX_FRAME_DISTANCE);
    let num = clip3(-MAX_FRAME_DISTANCE, MAX_FRAME_DISTANCE, numerator);
    let mut out = [0; 2];
    for i in 0..2 {
        let scaled = round2signed(mv[i] * num * DIV_MULT[den as usize] as i32, 14);
        out[i] = clip3(-(1 << 14) + 1, (1 << 14) - 1, scaled);
    }
    out
}

fn project(v8: i32, delta: i32, dst_sign: i32, max8: i32, max_off8: i32) -> (i32, bool) {
    let base8 = (v8 >> 3) << 3;
    let offset8 = if delta >= 0 {
        delta >> (3 + 1 + 2)
    } else {
        -((-delta) >> (3 + 1 + 2))
    };
    let v = v8 + dst_sign * offset8;
    let valid = !(v < 0 || v >= max8 || v < base8 - max_off8 || v >= base8 + 8 + max_off8);
    (v, valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_distance_wraps_around_the_order_hint_range() {
        assert_eq!(relative(1, 255, 8), 2);
        assert_eq!(relative(255, 1, 8), -2);
        assert_eq!(relative(5, 3, 0), 0);
    }

    #[test]
    fn identity_warp_has_zero_shear_and_is_valid() {
        let p = [
            0,
            0,
            1 << WARPEDMODEL_PREC_BITS,
            0,
            0,
            1 << WARPEDMODEL_PREC_BITS,
        ];
        assert_eq!(setup_shear(&p), (true, 0, 0, 0, 0));
    }

    #[test]
    fn subpel_phase_zero_is_identity() {
        for f in &SUBPEL_FILTERS {
            assert_eq!(f[0], [0, 0, 0, 128, 0, 0, 0, 0]);
        }
    }

    #[test]
    fn wedge_masks_are_complementary() {
        let t = wedge_masks();
        let b = BLOCK_16X16 as usize;
        for wedge in 0..16 {
            let a = &t[(b * 2) * 16 + wedge];
            let c = &t[(b * 2 + 1) * 16 + wedge];
            assert_eq!(a.len(), 256);
            assert!(a.iter().zip(c).all(|(x, y)| x + y == 64));
        }
    }
}
