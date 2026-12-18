//! VP9 software decoder built on the `rpv-vp9` header parser.
use crate::block::{Cfg, Tile, TileState};
use crate::bool::RangeDecoder;
use crate::frame::{Frame, RefFrame, RowBuf};
use crate::loopfilter;
use crate::probs::{Counts, Probs};
use crate::tables;
use rpv_core::{
    Codec, ColorInfo, Error, Packet, Rational, Result, StreamInfo, StreamKind, VideoDecoder,
    VideoFrame,
};
use rpv_vp9::{Event, Parser, Picture};
use std::collections::VecDeque;
use std::sync::Arc;

struct FrameJob {
    handle: rpv_core::pool::TaskHandle<Result<(Frame, TileState)>>,
}

struct PendingOutput {
    frame: Arc<RefFrame>,
    pts: i64,
    color: ColorInfo,
}

pub struct Decoder {
    parser: Option<Parser>,
    // The parser hands out physical slots from a pool of 16; frames that
    // stay alive for long stretches (show-existing-frame vectors) use them
    // all, so the store must cover the whole pool.
    frames: [Option<Arc<RefFrame>>; 16],
    colors: [Option<ColorInfo>; 16],
    ctx: [Probs; 4],
    last_frame: Option<Arc<RefFrame>>,
    // Section 7.3.4: the segmentation map only advances on frames where
    // segmentation is enabled; otherwise the previous map stays current.
    last_segmap: Option<(usize, usize, Arc<Vec<u8>>)>,
    last_key: bool,
    /// Worker count for frame-parallel and tile-parallel decoding; output is
    /// identical for any value.
    threads: usize,
    /// Persistent pool for concurrent `frame_parallel_decoding_mode` frames.
    frame_pool_workers: Option<rpv_core::pool::WorkerPool>,
    /// Persistent pool for tile column workers and row-pipeline filter task.
    tile_pool: Option<rpv_core::pool::WorkerPool>,
    /// Separate persistent pool for plane-parallel loop filtering so nested
    /// work never shares threads with the tile/filter pool.
    lf_pool: Option<Arc<rpv_core::pool::WorkerPool>>,
    out: VecDeque<VideoFrame>,
    pending_outputs: VecDeque<PendingOutput>,
    jobs: VecDeque<FrameJob>,
    /// Frames whose last `Arc` was dropped. Their buffers are reused as-is;
    /// reconstruction overwrites every sample it later reads.
    frame_pool: Vec<Frame>,
    /// Scratch frames for independent tile-column workers.
    part_pool: Vec<Frame>,
    /// Reusable per-frame decode state buffers (`above_*`, coefs, eob).
    tile_state_pool: Vec<TileState>,
    /// Reusable `RowBuf` staging buffers for single-tile row pipelining.
    rowbuf_pool: Vec<RowBuf>,
    seek_target: Option<i64>,
    shown: bool,
    held: Option<PendingOutput>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            parser: None,
            frames: std::array::from_fn(|_| None),
            colors: [None; 16],
            ctx: std::array::from_fn(|_| Probs::defaults()),
            last_frame: None,
            last_segmap: None,
            last_key: false,
            threads: 1,
            frame_pool_workers: None,
            tile_pool: None,
            lf_pool: None,
            out: VecDeque::new(),
            pending_outputs: VecDeque::new(),
            jobs: VecDeque::new(),
            frame_pool: Vec::new(),
            part_pool: Vec::new(),
            tile_state_pool: Vec::new(),
            rowbuf_pool: Vec::new(),
            seek_target: None,
            shown: false,
            held: None,
        }
    }

    pub fn set_seek_target(&mut self, target: Option<i64>) {
        self.seek_target = target;
        if target.is_none()
            && let Some(held) = self.held.take()
            && let Ok(output) = held.frame.to_video(held.pts, held.color)
        {
            self.out.push_back(output);
        }
    }

    fn emit_video(&mut self, p: PendingOutput) -> Result<()> {
        let Ok(output) = p.frame.to_video(p.pts, p.color) else {
            return Ok(());
        };
        let queued_bytes: usize = self
            .out
            .iter()
            .flat_map(|frame| &frame.planes)
            .map(|plane| plane.data.len())
            .sum();
        let bytes: usize = output.planes.iter().map(|plane| plane.data.len()).sum();
        if self.out.len() >= 16 || queued_bytes.saturating_add(bytes) > 128 * 1024 * 1024 {
            return Err(Error::Invalid("VP9 output queue limit".into()));
        }
        self.out.push_back(output);
        Ok(())
    }

    fn filter_and_emit(&mut self, p: PendingOutput) -> Result<()> {
        let Some(target) = self.seek_target else {
            if let Some(held) = self.held.take() {
                self.emit_video(held)?;
            }
            self.shown = true;
            return self.emit_video(p);
        };
        if !self.shown {
            self.shown = true;
            return self.emit_video(p);
        }
        if p.pts < target {
            self.held = Some(p);
            return Ok(());
        }
        if p.pts > target
            && let Some(held) = self.held.take()
        {
            self.emit_video(held)?;
        } else {
            self.held = None;
        }
        self.emit_video(p)
    }

    fn take_frame(&mut self, width: usize, height: usize, depth: u8, ss_x: u8, ss_y: u8) -> Frame {
        if let Some(i) = self
            .frame_pool
            .iter()
            .position(|f| f.matches(width, height, depth, ss_x, ss_y))
        {
            let mut frame = self.frame_pool.swap_remove(i);
            // Shadow samples belong only to a partially reconstructed picture.
            frame.shadow_valid = false;
            return frame;
        }
        Frame::new(width, height, depth, ss_x, ss_y)
    }

    fn take_part(&mut self, width: usize, height: usize, depth: u8, ss_x: u8, ss_y: u8) -> Frame {
        if let Some(i) = self
            .part_pool
            .iter()
            .position(|f| f.matches(width, height, depth, ss_x, ss_y))
        {
            let mut frame = self.part_pool.swap_remove(i);
            // Shadow samples belong only to a partially reconstructed picture.
            frame.shadow_valid = false;
            return frame;
        }
        Frame::new(width, height, depth, ss_x, ss_y)
    }

    fn take_tile_state(&mut self, cfg: &Cfg, frame: &Frame) -> TileState {
        if let Some(mut state) = self.tile_state_pool.pop() {
            state.reset(cfg, frame);
            return state;
        }
        TileState::new(cfg, frame)
    }

    fn reclaim_tile_state(&mut self, state: TileState) {
        if self.tile_state_pool.len() < 8 {
            self.tile_state_pool.push(state);
        }
    }

    fn take_rowbuf(&mut self, frame: &Frame) -> RowBuf {
        if let Some(i) = self.rowbuf_pool.iter().position(|b| b.matches(frame)) {
            return self.rowbuf_pool.swap_remove(i);
        }
        RowBuf::new(frame)
    }

    fn reclaim_rowbuf(&mut self, buf: RowBuf) {
        if self.rowbuf_pool.len() < 4 {
            self.rowbuf_pool.push(buf);
        }
    }

    fn reclaim(&mut self, frame: Arc<RefFrame>) {
        if self.frame_pool.len() >= 8 {
            return;
        }
        if let Ok(rf) = Arc::try_unwrap(frame)
            && let Some(frame) = rf.into_frame()
        {
            self.frame_pool.push(frame);
        }
    }

    /// Sets the number of workers used for parallel decoding. Zero is treated as
    /// one; values above `MAX_WORKERS` are clamped.
    pub fn set_threads(&mut self, threads: usize) {
        while !self.jobs.is_empty() {
            let _ = self.join_oldest();
        }
        self.threads = threads.clamp(1, rpv_core::pool::MAX_WORKERS);
        if self.threads == 1 {
            self.frame_pool_workers = None;
            self.tile_pool = None;
            self.lf_pool = None;
        }
    }

    fn ensure_frame_pool(&mut self) -> Result<()> {
        let need = self.threads;
        match &mut self.frame_pool_workers {
            Some(pool) if pool.len() < need => {
                pool.resize(need)?;
            }
            Some(_) => {}
            None => {
                self.frame_pool_workers = Some(rpv_core::pool::WorkerPool::new("vp9-frame", need)?);
            }
        }
        Ok(())
    }

    fn ensure_pools(&mut self, tile_workers: usize, need_lf: bool) -> Result<()> {
        if tile_workers > 0 {
            match &mut self.tile_pool {
                Some(pool) if pool.len() < tile_workers => {
                    pool.resize(tile_workers)?;
                }
                Some(_) => {}
                None => {
                    self.tile_pool =
                        Some(rpv_core::pool::WorkerPool::new("vp9-tile", tile_workers)?);
                }
            }
        }
        if need_lf && self.lf_pool.is_none() {
            self.lf_pool = Some(Arc::new(rpv_core::pool::WorkerPool::new("vp9-lf", 2)?));
        }
        Ok(())
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    fn parser(&mut self) -> &mut Parser {
        self.parser.get_or_insert_with(|| {
            Parser::new(&StreamInfo {
                index: 0,
                kind: StreamKind::Video,
                codec: Codec::Vp9,
                time_base: Rational { num: 1, den: 1000 },
                language: None,
                title: None,
                default: false,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
            })
            .expect("VP9 parser")
        })
    }

    fn decode_picture(&mut self, pic: &Picture) -> Result<()> {
        let h = &pic.header;
        let depth = h.color.BitDepth;
        // Profile 1/3 may still signal RGB (color_space 7); the YUV planes
        // and the pixel format contract do not cover it.
        if !matches!(depth, 8 | 10 | 12) || h.color.color_space == 7 {
            return Err(Error::Unsupported(format!(
                "VP9 profile {} {} bit colour space {}",
                h.data.profile, depth, h.color.color_space
            )));
        }
        let (ss_x, ss_y) = (h.color.subsampling_x, h.color.subsampling_y);

        let width = h.width as usize;
        let height = h.height as usize;
        if width == 0 || height == 0 {
            return Err(Error::Invalid("VP9 empty frame".into()));
        }
        if !Frame::supported_allocation(width, height, ss_x, ss_y) {
            return Err(Error::Unsupported(
                "VP9 working picture exceeds allocation budget".into(),
            ));
        }
        let tile_cols = 1usize << h.data.tile_cols_log2;
        let tile_rows = 1usize << h.data.tile_rows_log2;
        let keyframe = h.data.frame_type == 0;
        let intra = keyframe || h.data.flags.intra_only() != 0;
        let errorres = h.data.flags.error_resilient_mode() != 0;
        let refreshctx = h.data.flags.refresh_frame_context() != 0;
        let parallel = h.data.flags.frame_parallel_decoding_mode() != 0;
        let seg_enabled = h.data.flags.segmentation_enabled() != 0;
        let frame_parallel = parallel && self.threads > 1 && !seg_enabled;
        let col_threads = if !frame_parallel && tile_cols > 1 && self.threads > 1 {
            self.threads.min(tile_cols)
        } else {
            1
        };
        let chunk = tile_cols.div_ceil(col_threads);
        let workers = tile_cols.div_ceil(chunk);
        // Ensure worker pools before draining jobs or mutating reference/context
        // state so seccomp EAGAIN leaves prior frames intact.
        if frame_parallel {
            self.ensure_frame_pool()?;
        } else if col_threads > 1 {
            self.ensure_pools(workers, true)?;
        } else if tile_rows > 1 && self.threads > 1 {
            self.ensure_pools(0, true)?;
        } else if self.threads > 1 {
            self.ensure_pools(1, true)?;
        }
        if !frame_parallel {
            self.drain_jobs()?;
        }
        // Section 7.2: every intra-only (or error-resilient) frame resets the
        // working probabilities to the defaults and forces context 0.
        let mut ctx_idx = h.data.frame_context_idx as usize;
        let mut probs;
        if intra || errorres {
            probs = Probs::defaults();
            if keyframe || errorres || h.data.reset_frame_context == 3 {
                self.ctx = std::array::from_fn(|_| Probs::defaults());
            } else if h.data.reset_frame_context == 2 {
                self.ctx[ctx_idx] = Probs::defaults();
            }
            ctx_idx = 0;
        } else {
            probs = self.ctx[ctx_idx].clone();
        }

        let seg = &h.segmentation;
        let f = &h.filter;
        let mut cfg = Cfg {
            keyframe,
            intra,
            errorres,
            mi_cols: width.div_ceil(8),
            mi_rows: height.div_ceil(8),
            sb_cols: width.div_ceil(64),
            sb_rows: height.div_ceil(64),
            seg_enabled: h.data.flags.segmentation_enabled() != 0,
            seg_update_map: seg.flags.segmentation_update_map() != 0,
            seg_temporal: seg.flags.segmentation_temporal_update() != 0,
            seg_abs: seg.flags.segmentation_abs_or_delta_update() != 0,
            seg_tree: seg.segmentation_tree_probs,
            seg_pred: seg.segmentation_pred_prob,
            feat_enabled: [[false; 4]; 8],
            feat: [[0; 4]; 8],
            qmul: [[[0; 2]; 2]; 8],
            lflvl: [[[0; 2]; 4]; 8],
            lf_level: f.loop_filter_level,
            lf_sharp: f.loop_filter_sharpness,
            lf_delta: f.flags.loop_filter_delta_enabled() != 0,
            tx_mode: 0,
            lossless: false,
            allow_hp: h.data.flags.allow_high_precision_mv() != 0,
            use_prev_mvs: h.data.flags.UsePrevFrameMvs() != 0,
            filter_mode: h.data.interpolation_filter as u8,
            comp_mode: 0,
            fixcomp: 0,
            varcomp: [1, 2],
            signbias: [false; 4],
            ref_slot: pic.reference_slots,
        };
        for s in 0..8 {
            for j in 0..4 {
                cfg.feat_enabled[s][j] = seg.FeatureEnabled[s] & (1 << j) != 0;
                cfg.feat[s][j] = i32::from(seg.FeatureData[s][j]);
            }
        }
        for i in 0..3 {
            cfg.signbias[i] = h.data.ref_frame_sign_bias_mask >> (i + 1) & 1 != 0;
        }
        let allow_comp = cfg.signbias[0] != cfg.signbias[1] || cfg.signbias[0] != cfg.signbias[2];
        if allow_comp {
            if cfg.signbias[0] == cfg.signbias[1] {
                cfg.fixcomp = 2;
                cfg.varcomp = [0, 1];
            } else if cfg.signbias[0] == cfg.signbias[2] {
                cfg.fixcomp = 1;
                cfg.varcomp = [0, 2];
            } else {
                cfg.fixcomp = 0;
                cfg.varcomp = [1, 2];
            }
        }
        cfg.lossless = h.data.base_q_idx == 0
            && h.data.delta_q_y_dc == 0
            && h.data.delta_q_uv_dc == 0
            && h.data.delta_q_uv_ac == 0;
        // Quantizer and loop-filter tables per segment.
        for i in 0..8 {
            let base = if cfg.seg_enabled && cfg.feat_enabled[i][0] {
                let v = if cfg.seg_abs {
                    cfg.feat[i][0]
                } else {
                    i32::from(h.data.base_q_idx) + cfg.feat[i][0]
                };
                v.clamp(0, 255)
            } else {
                i32::from(h.data.base_q_idx)
            };
            let ydc = (base + i32::from(h.data.delta_q_y_dc)).clamp(0, 255);
            let uvdc = (base + i32::from(h.data.delta_q_uv_dc)).clamp(0, 255);
            let uvac = (base + i32::from(h.data.delta_q_uv_ac)).clamp(0, 255);
            let (dcq, acq) = quant_tables(depth);
            cfg.qmul[i][0][0] = dcq[ydc as usize];
            cfg.qmul[i][0][1] = acq[base as usize];
            cfg.qmul[i][1][0] = dcq[uvdc as usize];
            cfg.qmul[i][1][1] = acq[uvac as usize];
            let sh = u32::from(cfg.lf_level >= 32);
            let lflvl = if cfg.seg_enabled && cfg.feat_enabled[i][1] {
                let v = if cfg.seg_abs {
                    cfg.feat[i][1]
                } else {
                    i32::from(cfg.lf_level) + cfg.feat[i][1]
                };
                v.clamp(0, 63)
            } else {
                i32::from(cfg.lf_level)
            };
            if cfg.lf_delta {
                let rd = f.loop_filter_ref_deltas;
                let md = f.loop_filter_mode_deltas;
                let v = (lflvl + i32::from(rd[0]) * (1 << sh)).clamp(0, 63) as u8;
                cfg.lflvl[i][0] = [v, v];
                for j in 1..4 {
                    cfg.lflvl[i][j][0] = (lflvl + (i32::from(rd[j]) + i32::from(md[0])) * (1 << sh))
                        .clamp(0, 63) as u8;
                    cfg.lflvl[i][j][1] = (lflvl + (i32::from(rd[j]) + i32::from(md[1])) * (1 << sh))
                        .clamp(0, 63) as u8;
                }
            } else {
                for j in 0..4 {
                    cfg.lflvl[i][j] = [lflvl as u8; 2];
                }
            }
        }

        // Compressed header.
        let cstart = h.header_bytes as usize;
        let cend = cstart + h.compressed_bytes as usize;
        if cend > pic.bitstream.len() {
            return Err(Error::Invalid("VP9 compressed header truncated".into()));
        }
        let mut dec = RangeDecoder::new(&pic.bitstream[cstart..cend])?;
        if dec.bit(128) {
            return Err(Error::Invalid("VP9 marker bit".into()));
        }
        read_compressed_header(&mut dec, &mut cfg, &mut probs, &self.ctx[ctx_idx])?;
        if refreshctx && parallel {
            self.ctx[ctx_idx] = probs.clone();
        }
        let refs = self.frames.clone();
        let prev = self.last_frame.clone();
        let mi_cols = width.div_ceil(8);
        let mi_rows = height.div_ceil(8);
        let segmap_arc = self
            .last_segmap
            .as_ref()
            .filter(|(cols, rows, _)| *cols == mi_cols && *rows == mi_rows)
            .map(|(_, _, map)| Arc::clone(map));

        if frame_parallel {
            if self.jobs.len() >= self.threads {
                self.join_oldest()?;
            }
            let mut frame = self.take_frame(width, height, depth, ss_x, ss_y);
            frame.quantizer = h.quantizer();
            let mut state = self.take_tile_state(&cfg, &frame);
            state.reset(&cfg, &frame);
            let shared = Arc::new(RefFrame::new_pending(
                width,
                height,
                depth,
                h.quantizer(),
                ss_x,
                ss_y,
            ));
            let w_shared = Arc::clone(&shared);
            let w_cfg = Arc::new(cfg);
            let w_probs = Arc::new(probs);
            let w_refs = Arc::new(refs);
            let w_prev = prev;
            let w_segmap = segmap_arc;
            let w_bitstream: Arc<[u8]> = Arc::from(pic.bitstream.as_slice());
            let w_offsets: Arc<[u32]> = Arc::from(pic.offsets.as_slice());
            let w_sizes: Arc<[u32]> = Arc::from(pic.sizes.as_slice());
            let tile_cols_log2 = h.data.tile_cols_log2;
            let tile_rows_log2 = h.data.tile_rows_log2;
            let pool = self.frame_pool_workers.as_ref().expect("VP9 frame pool");
            let handle = pool.submit(move || -> Result<(Frame, TileState)> {
                struct FailOnDrop(Arc<RefFrame>, bool);
                impl Drop for FailOnDrop {
                    fn drop(&mut self) {
                        if self.1 {
                            self.0.fail();
                        }
                    }
                }
                let mut fail_guard = FailOnDrop(Arc::clone(&w_shared), true);
                let mut w_counts = Counts::default();
                let sb_rows = mi_rows.div_ceil(8);
                let mut published_last = false;
                for tr in 0..tile_rows {
                    let row_start = tile_offset(tr, mi_rows, tile_rows_log2);
                    let row_end = tile_offset(tr + 1, mi_rows, tile_rows_log2);
                    let mut decs = Vec::with_capacity(tile_cols);
                    for tc in 0..tile_cols {
                        let idx = tr * tile_cols + tc;
                        let off = w_offsets[idx] as usize;
                        let size = w_sizes[idx] as usize;
                        if off + size > w_bitstream.len() {
                            return Err(Error::Invalid("VP9 tile outside frame".into()));
                        }
                        let mut d = RangeDecoder::new(&w_bitstream[off..off + size])?;
                        if d.bit(128) {
                            return Err(Error::Invalid("VP9 tile marker".into()));
                        }
                        decs.push(d);
                    }
                    if row_start >= row_end {
                        continue;
                    }
                    for sb_row in (row_start / 8)..row_end.div_ceil(8) {
                        {
                            let mut tile = Tile::new(
                                &w_cfg,
                                &w_probs,
                                &mut w_counts,
                                &mut frame,
                                &w_refs,
                                w_prev.as_deref(),
                                w_segmap.as_deref().map(Vec::as_slice),
                                &mut state,
                            );
                            for (tc, d) in decs.iter_mut().enumerate() {
                                let cs = tile_offset(tc, mi_cols, tile_cols_log2);
                                let ce = tile_offset(tc + 1, mi_cols, tile_cols_log2);
                                tile.decode_row(d, sb_row * 8, cs, ce)?;
                            }
                            tile.save_shadow(sb_row);
                        }
                        loopfilter::apply_row(&mut frame, &w_cfg, sb_row, None)?;
                        let is_last = sb_row + 1 == sb_rows;
                        w_shared.publish_sb_row(&frame, sb_row, is_last);
                        if is_last {
                            published_last = true;
                        }
                    }
                }
                if !published_last {
                    w_shared.publish_all(&frame);
                }
                fail_guard.1 = false;
                Ok((frame, state))
            });
            self.last_key = keyframe;
            if let Some(old) = self.frames[pic.slot as usize].replace(Arc::clone(&shared)) {
                self.reclaim(old);
            }
            self.colors[pic.slot as usize] = Some(color_info(&h.color));
            if let Some(old) = self.last_frame.replace(shared) {
                self.reclaim(old);
            }
            self.jobs.push_back(FrameJob { handle });
            return Ok(());
        }

        let mut frame = self.take_frame(width, height, depth, ss_x, ss_y);
        frame.quantizer = h.quantizer();
        let mut counts = Counts::default();
        let segmap = segmap_arc.as_deref().map(Vec::as_slice);
        if col_threads > 1 {
            let sb_rows = mi_rows.div_ceil(8);
            let mut parts: Vec<Frame> = (0..workers)
                .map(|_| self.take_part(width, height, depth, ss_x, ss_y))
                .collect();
            let mut states: Vec<TileState> = (0..workers)
                .map(|w| self.take_tile_state(&cfg, &parts[w]))
                .collect();
            let shared_bitstream: Arc<[u8]> = Arc::from(pic.bitstream.as_slice());
            let shared_offsets: Arc<[u32]> = Arc::from(pic.offsets.as_slice());
            let shared_sizes: Arc<[u32]> = Arc::from(pic.sizes.as_slice());
            let shared_cfg = Arc::new(cfg.clone());
            let shared_probs = Arc::new(probs.clone());
            let shared_refs = Arc::new(refs.clone());
            let tile_cols_log2 = h.data.tile_cols_log2;
            let tile_rows_log2 = h.data.tile_rows_log2;
            let tile_pool = self.tile_pool.as_ref().expect("VP9 tile pool");
            let mut handles = Vec::with_capacity(workers);
            for w in 0..workers {
                let tc0 = w * chunk;
                let tc1 = (tc0 + chunk).min(tile_cols);
                let col_start = tile_offset(tc0, mi_cols, tile_cols_log2);
                let col_end = tile_offset(tc1, mi_cols, tile_cols_log2);
                let mut part = parts.pop().expect("VP9 tile part frame");
                let mut w_state = states.pop().expect("VP9 tile state");
                w_state.reset(&shared_cfg, &part);
                let w_cfg = Arc::clone(&shared_cfg);
                let w_probs = Arc::clone(&shared_probs);
                let w_refs = Arc::clone(&shared_refs);
                let w_prev = prev.clone();
                let w_segmap = segmap_arc.clone();
                let w_bitstream = Arc::clone(&shared_bitstream);
                let w_offsets = Arc::clone(&shared_offsets);
                let w_sizes = Arc::clone(&shared_sizes);
                handles.push(tile_pool.submit(
                    move || -> Result<(Frame, TileState, Counts, usize, usize)> {
                        let mut part_counts = Counts::default();
                        {
                            let mut tile = Tile::new(
                                &w_cfg,
                                &w_probs,
                                &mut part_counts,
                                &mut part,
                                &w_refs,
                                w_prev.as_deref(),
                                w_segmap.as_deref().map(Vec::as_slice),
                                &mut w_state,
                            );
                            for tr in 0..tile_rows {
                                let row_start = tile_offset(tr, mi_rows, tile_rows_log2);
                                let row_end = tile_offset(tr + 1, mi_rows, tile_rows_log2);
                                for tc in tc0..tc1 {
                                    let idx = tr * tile_cols + tc;
                                    let off = w_offsets[idx] as usize;
                                    let size = w_sizes[idx] as usize;
                                    if off + size > w_bitstream.len() {
                                        return Err(Error::Invalid(
                                            "VP9 tile outside frame".into(),
                                        ));
                                    }
                                    let mut d = RangeDecoder::new(&w_bitstream[off..off + size])?;
                                    if d.bit(128) {
                                        return Err(Error::Invalid("VP9 tile marker".into()));
                                    }
                                    let cs = tile_offset(tc, mi_cols, tile_cols_log2);
                                    let ce = tile_offset(tc + 1, mi_cols, tile_cols_log2);
                                    tile.decode_tile(&mut d, row_start, row_end, cs, ce)?;
                                }
                            }
                        }
                        Ok((part, w_state, part_counts, col_start, col_end))
                    },
                ));
            }
            let mut worker_err: Option<Error> = None;
            for handle in handles {
                match handle.join() {
                    Ok(Ok((part, w_state, part_counts, col_start, col_end))) => {
                        counts.merge(&part_counts);
                        for sb_row in 0..sb_rows {
                            frame.copy_cols_from(&part, sb_row, col_start, col_end);
                        }
                        if self.part_pool.len() < 8 {
                            self.part_pool.push(part);
                        }
                        self.reclaim_tile_state(w_state);
                    }
                    Ok(Err(e)) => {
                        if worker_err.is_none() {
                            worker_err = Some(e);
                        }
                    }
                    Err(msg) => {
                        if worker_err.is_none() {
                            worker_err =
                                Some(Error::Invalid(format!("VP9 tile worker panicked: {msg}")));
                        }
                    }
                }
            }
            if let Some(e) = worker_err {
                return Err(e);
            }
            loopfilter::apply(&mut frame, &cfg, self.threads, self.lf_pool.as_deref())?;
        } else if tile_rows > 1 || self.threads == 1 {
            // Multi-row single-column tiles or single-thread decode keep the
            // whole-frame path.
            let mut state = self.take_tile_state(&cfg, &frame);
            {
                let mut tile = Tile::new(
                    &cfg,
                    &probs,
                    &mut counts,
                    &mut frame,
                    &refs,
                    prev.as_deref(),
                    segmap,
                    &mut state,
                );
                for tr in 0..tile_rows {
                    let row_start = tile_offset(tr, mi_rows, h.data.tile_rows_log2);
                    let row_end = tile_offset(tr + 1, mi_rows, h.data.tile_rows_log2);
                    let mut decs = Vec::with_capacity(tile_cols);
                    for tc in 0..tile_cols {
                        let idx = tr * tile_cols + tc;
                        let off = pic.offsets[idx] as usize;
                        let size = pic.sizes[idx] as usize;
                        if off + size > pic.bitstream.len() {
                            self.reclaim_tile_state(state);
                            return Err(Error::Invalid("VP9 tile outside frame".into()));
                        }
                        let mut d = match RangeDecoder::new(&pic.bitstream[off..off + size]) {
                            Ok(d) => d,
                            Err(e) => {
                                self.reclaim_tile_state(state);
                                return Err(e);
                            }
                        };
                        if d.bit(128) {
                            self.reclaim_tile_state(state);
                            return Err(Error::Invalid("VP9 tile marker".into()));
                        }
                        decs.push(d);
                    }
                    for tc in 0..tile_cols {
                        let col_start = tile_offset(tc, mi_cols, h.data.tile_cols_log2);
                        let col_end = tile_offset(tc + 1, mi_cols, h.data.tile_cols_log2);
                        if let Err(e) =
                            tile.decode_tile(&mut decs[tc], row_start, row_end, col_start, col_end)
                        {
                            self.reclaim_tile_state(state);
                            return Err(e);
                        }
                    }
                }
            }
            self.reclaim_tile_state(state);
            loopfilter::apply(&mut frame, &cfg, self.threads, self.lf_pool.as_deref())?;
        } else {
            // One tile: reconstruct one superblock row and hand it to the
            // filter task while the next row is decoded. Intra prediction of
            // the next row reads the saved pre-filter boundary row.
            let sb_rows = mi_rows.div_ceil(8);
            let mut scratch = self.take_frame(width, height, depth, ss_x, ss_y);
            scratch.shadow_valid = false;
            frame.shadow_valid = false;
            let mut decs = Vec::with_capacity(tile_cols);
            for tc in 0..tile_cols {
                let off = pic.offsets[tc] as usize;
                let size = pic.sizes[tc] as usize;
                if off + size > pic.bitstream.len() {
                    return Err(Error::Invalid("VP9 tile outside frame".into()));
                }
                let mut d = RangeDecoder::new(&pic.bitstream[off..off + size])?;
                if d.bit(128) {
                    return Err(Error::Invalid("VP9 tile marker".into()));
                }
                decs.push(d);
            }
            let mut rowbufs: [Option<RowBuf>; 2] = [
                Some(self.take_rowbuf(&frame)),
                Some(self.take_rowbuf(&frame)),
            ];
            let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<(RowBuf, usize)>(2);
            let (back_tx, back_rx) = std::sync::mpsc::sync_channel::<RowBuf>(2);
            let tile_pool = self.tile_pool.as_ref().expect("VP9 tile pool");
            let lf_pool = self.lf_pool.clone();
            let filter_cfg = Arc::new(cfg.clone());
            let filter = tile_pool.submit(move || -> Result<Frame> {
                while let Ok((buf, row)) = job_rx.recv() {
                    frame.copy_row_from(&buf, row);
                    loopfilter::apply_row(&mut frame, &filter_cfg, row, lf_pool.as_deref())?;
                    let _ = back_tx.send(buf);
                }
                Ok(frame)
            });
            let mut state = self.take_tile_state(&cfg, &scratch);
            let decode_res = (|| -> Result<()> {
                let mut tile = Tile::new(
                    &cfg,
                    &probs,
                    &mut counts,
                    &mut scratch,
                    &refs,
                    prev.as_deref(),
                    segmap,
                    &mut state,
                );
                for row in 0..sb_rows {
                    let slot = row % 2;
                    if row >= 2 {
                        rowbufs[slot] = Some(back_rx.recv().map_err(|_| {
                            std::io::Error::new(
                                std::io::ErrorKind::BrokenPipe,
                                "VP9 row filter gone",
                            )
                        })?);
                    }
                    for (tc, d) in decs.iter_mut().enumerate() {
                        let cs = tile_offset(tc, mi_cols, h.data.tile_cols_log2);
                        let ce = tile_offset(tc + 1, mi_cols, h.data.tile_cols_log2);
                        tile.decode_row(d, row * 8, cs, ce)?;
                    }
                    let mut buf = rowbufs[slot].take().expect("VP9 row buffer");
                    tile.save_and_copy_row(&mut buf, row);
                    job_tx.send((buf, row)).map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "VP9 row filter gone")
                    })?;
                }
                Ok(())
            })();
            drop(job_tx);
            let filter_res = filter.join();
            for buf in rowbufs.into_iter().flatten() {
                self.reclaim_rowbuf(buf);
            }
            while let Ok(buf) = back_rx.recv() {
                self.reclaim_rowbuf(buf);
            }
            self.reclaim_tile_state(state);
            if self.frame_pool.len() < 8 {
                self.frame_pool.push(scratch);
            }
            let filtered = match filter_res {
                Ok(res) => res?,
                Err(msg) => {
                    return Err(Error::Invalid(format!(
                        "VP9 loop-filter worker panicked: {msg}"
                    )));
                }
            };
            decode_res?;
            frame = filtered;
        }

        if refreshctx && !parallel {
            // Adaptation merges this frame's counts onto the *saved* frame
            // context, not onto the header-updated working copy: the saved
            // values are the prior for every merge.
            let pre = self.ctx[ctx_idx].clone();
            let mut adapted = pre;
            adapt_probs(&mut adapted, &counts, &cfg, self.last_key);
            probs.coef = adapted.coef;
            if !(cfg.keyframe || cfg.intra) {
                probs.skip = adapted.skip;
                probs.intra = adapted.intra;
                probs.comp = adapted.comp;
                probs.comp_ref = adapted.comp_ref;
                probs.single_ref = adapted.single_ref;
                probs.y_mode = adapted.y_mode;
                probs.uv_mode = adapted.uv_mode;
                probs.partition = adapted.partition;
                probs.filter = adapted.filter;
                probs.tx32p = adapted.tx32p;
                probs.tx16p = adapted.tx16p;
                probs.tx8p = adapted.tx8p;
                probs.mv_mode = adapted.mv_mode;
                probs.mv_joint = adapted.mv_joint;
                probs.mv_comp = adapted.mv_comp;
            }
            self.ctx[ctx_idx] = probs;
        }
        self.last_key = keyframe;
        if cfg.seg_enabled {
            self.last_segmap = Some((mi_cols, mi_rows, Arc::new(frame.segmap.clone())));
        }
        let frame = Arc::new(RefFrame::from_frame(frame));
        if let Some(old) = self.frames[pic.slot as usize].take() {
            self.reclaim(old);
        }
        self.frames[pic.slot as usize] = Some(frame.clone());
        self.colors[pic.slot as usize] = Some(color_info(&h.color));
        if let Some(old) = self.last_frame.replace(frame) {
            self.reclaim(old);
        }
        Ok(())
    }

    fn join_oldest(&mut self) -> Result<()> {
        let Some(job) = self.jobs.pop_front() else {
            return Ok(());
        };
        match job.handle.join() {
            Ok(Ok((frame, state))) => {
                if self.frame_pool.len() < 8 {
                    self.frame_pool.push(frame);
                }
                self.reclaim_tile_state(state);
                Ok(())
            }
            Ok(Err(e)) => {
                if matches!(e, Error::Unsupported(_) | Error::Io(_)) {
                    Err(e)
                } else {
                    Ok(())
                }
            }
            Err(msg) => Err(Error::Invalid(format!("VP9 frame worker panicked: {msg}"))),
        }
    }

    fn join_jobs(&mut self, blocking: bool) -> Result<()> {
        while let Some(front) = self.jobs.front() {
            if !blocking && !front.handle.is_finished() {
                break;
            }
            self.join_oldest()?;
        }
        Ok(())
    }

    fn drain_jobs(&mut self) -> Result<()> {
        self.join_jobs(true)
    }

    fn collect(&mut self, blocking: bool) -> Result<()> {
        self.join_jobs(blocking)?;
        while let Some(front) = self.pending_outputs.front() {
            if !blocking && !front.frame.is_done() {
                break;
            }
            let pending = self.pending_outputs.pop_front().expect("VP9 pending");
            self.filter_and_emit(pending)?;
        }
        Ok(())
    }

    /// Drains all in-flight asynchronous frame jobs into the output queue.
    pub fn drain(&mut self) -> Result<()> {
        self.collect(true)?;
        if let Some(held) = self.held.take() {
            self.emit_video(held)?;
        }
        Ok(())
    }

    fn output(&mut self, slot: u8, pts: i64) -> Result<()> {
        if let Some(frame) = &self.frames[slot as usize] {
            let color = self.colors[slot as usize].unwrap_or(ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            });
            let queued_bytes: usize = self
                .out
                .iter()
                .flat_map(|frame| &frame.planes)
                .map(|plane| plane.data.len())
                .sum();
            let pending_bytes: usize = self
                .pending_outputs
                .iter()
                .map(|p| p.frame.video_byte_len())
                .sum();
            let bytes = frame.video_byte_len();
            if self.out.len() + self.pending_outputs.len() >= 16
                || queued_bytes
                    .saturating_add(pending_bytes)
                    .saturating_add(bytes)
                    > 128 * 1024 * 1024
            {
                return Err(Error::Invalid("VP9 output queue limit".into()));
            }
            if self.pending_outputs.is_empty() && frame.is_done() {
                self.filter_and_emit(PendingOutput {
                    frame: Arc::clone(frame),
                    pts,
                    color,
                })?;
            } else {
                self.pending_outputs.push_back(PendingOutput {
                    frame: Arc::clone(frame),
                    pts,
                    color,
                });
            }
        }
        Ok(())
    }
}

/// Quantizer lookup for the coded bit depth (specification section 8.6.1).
fn quant_tables(depth: u8) -> (&'static [i32; 256], &'static [i32; 256]) {
    match depth {
        10 => (
            &crate::tables_q::DC_QLOOKUP_BD_10,
            &crate::tables_q::AC_QLOOKUP_BD_10,
        ),
        12 => (
            &crate::tables_q::DC_QLOOKUP_BD_12,
            &crate::tables_q::AC_QLOOKUP_BD_12,
        ),
        _ => (&tables::DC_QLOOKUP, &tables::AC_QLOOKUP),
    }
}

#[cfg(test)]
mod compression_table_tests {
    #[test]
    fn picture_step_uses_every_native_ac_dequantizer() {
        for depth in [8, 10, 12] {
            let (_, native) = super::quant_tables(depth);
            for index in 0..=255 {
                let q = rpv_core::Quantizer::indexed(rpv_core::QuantizerCodec::Vp9, index, depth)
                    .unwrap();
                assert_eq!(
                    q.step * f64::from(8_u32 << (depth - 8)),
                    f64::from(native[usize::from(index)])
                );
            }
        }
    }
}

fn tile_offset(tile: usize, mis: usize, log2: u8) -> usize {
    let sbs = mis.div_ceil(8);
    (((tile * sbs) >> log2) << 3).min(mis)
}

fn color_info(c: &ash::vk::native::StdVideoVP9ColorConfig) -> ColorInfo {
    let (matrix, primaries, transfer) = match c.color_space {
        1 | 3 => (6, 6, 6),
        2 => (1, 1, 1),
        4 => (7, 7, 7),
        5 => (9, 9, 2),
        7 => (0, 1, 13),
        _ => (2, 2, 2),
    };
    ColorInfo {
        matrix,
        primaries,
        transfer,
        full_range: c.color_space == 7 || c.flags.color_range() != 0,
    }
}

fn inv_recenter_nonneg(v: i32, m: i32) -> i32 {
    if v > 2 * m {
        v
    } else if v & 1 != 0 {
        m - ((v + 1) >> 1)
    } else {
        m + (v >> 1)
    }
}

fn update_prob(dec: &mut RangeDecoder, p: u8) -> u8 {
    let d;
    if !dec.bit(128) {
        d = dec.uint(4);
    } else if !dec.bit(128) {
        d = dec.uint(4) + 16;
    } else if !dec.bit(128) {
        d = dec.uint(5) + 32;
    } else {
        let mut v = dec.uint(7);
        if v >= 65 {
            v = (v << 1) - 65 + u32::from(dec.bit(128));
        }
        d = v + 64;
    }
    let v = i32::from(tables::INV_MAP[d as usize]);
    let out = if p <= 128 {
        1 + inv_recenter_nonneg(v, i32::from(p) - 1)
    } else {
        255 - inv_recenter_nonneg(v, 255 - i32::from(p))
    };
    out as u8
}

fn read_compressed_header(
    dec: &mut RangeDecoder,
    cfg: &mut Cfg,
    probs: &mut Probs,
    reference: &Probs,
) -> Result<()> {
    if cfg.lossless {
        cfg.tx_mode = 0;
    } else {
        let t = dec.uint(2) as u8;
        cfg.tx_mode = if t == 3 {
            3 + u8::from(dec.bit(128))
        } else {
            t
        };
        if cfg.tx_mode == 4 {
            for i in 0..2 {
                if dec.bit(252) {
                    probs.tx8p[i] = update_prob(dec, probs.tx8p[i]);
                }
            }
            for i in 0..2 {
                for j in 0..2 {
                    if dec.bit(252) {
                        probs.tx16p[i][j] = update_prob(dec, probs.tx16p[i][j]);
                    }
                }
            }
            for i in 0..2 {
                for j in 0..3 {
                    if dec.bit(252) {
                        probs.tx32p[i][j] = update_prob(dec, probs.tx32p[i][j]);
                    }
                }
            }
        }
    }
    let max_tx = usize::from(cfg.tx_mode.min(3));
    for tx in 0..=max_tx {
        let update = dec.bit(128);
        for p in 0..2 {
            for r in 0..2 {
                for b in 0..6 {
                    for cx in 0..6 {
                        if b == 0 && cx >= 3 {
                            continue;
                        }
                        let i = ((((tx * 2 + p) * 2 + r) * 6 + b) * 6 + cx) * 11;
                        if update {
                            for n in 0..3 {
                                if dec.bit(252) {
                                    probs.coef[i + n] = update_prob(dec, reference.coef[i + n]);
                                } else {
                                    probs.coef[i + n] = reference.coef[i + n];
                                }
                            }
                        } else {
                            probs.coef[i..i + 3].copy_from_slice(&reference.coef[i..i + 3]);
                        }
                        let ti = probs.coef[i + 2] as usize * 8;
                        let tail = &tables::MODEL_PARETO8[ti..ti + 8];
                        probs.coef[i + 3..i + 11].copy_from_slice(tail);
                    }
                }
            }
        }
        if cfg.tx_mode == tx as u8 {
            break;
        }
    }
    for i in 0..3 {
        if dec.bit(252) {
            probs.skip[i] = update_prob(dec, probs.skip[i]);
        }
    }
    if !cfg.keyframe && !cfg.intra {
        for i in 0..7 {
            for j in 0..3 {
                if dec.bit(252) {
                    probs.mv_mode[i][j] = update_prob(dec, probs.mv_mode[i][j]);
                }
            }
        }
        if cfg.filter_mode == 4 {
            for i in 0..4 {
                for j in 0..2 {
                    if dec.bit(252) {
                        probs.filter[i][j] = update_prob(dec, probs.filter[i][j]);
                    }
                }
            }
        }
        for i in 0..4 {
            if dec.bit(252) {
                probs.intra[i] = update_prob(dec, probs.intra[i]);
            }
        }
        let allow_comp = cfg.signbias[0] != cfg.signbias[1] || cfg.signbias[0] != cfg.signbias[2];
        cfg.comp_mode = if allow_comp {
            let mut m = u8::from(dec.bit(128));
            if m != 0 {
                m += u8::from(dec.bit(128));
            }
            m
        } else {
            0
        };
        if cfg.comp_mode == 2 {
            for i in 0..5 {
                if dec.bit(252) {
                    probs.comp[i] = update_prob(dec, probs.comp[i]);
                }
            }
        }
        if cfg.comp_mode != 1 {
            for i in 0..5 {
                for j in 0..2 {
                    if dec.bit(252) {
                        probs.single_ref[i][j] = update_prob(dec, probs.single_ref[i][j]);
                    }
                }
            }
        }
        if cfg.comp_mode != 0 {
            for i in 0..5 {
                if dec.bit(252) {
                    probs.comp_ref[i] = update_prob(dec, probs.comp_ref[i]);
                }
            }
        }
        for i in 0..4 {
            for j in 0..9 {
                if dec.bit(252) {
                    probs.y_mode[i][j] = update_prob(dec, probs.y_mode[i][j]);
                }
            }
        }
        for i in 0..4 {
            for j in 0..4 {
                for k in 0..3 {
                    if dec.bit(252) {
                        probs.partition[3 - i][j][k] =
                            update_prob(dec, probs.partition[3 - i][j][k]);
                    }
                }
            }
        }
        for i in 0..3 {
            if dec.bit(252) {
                probs.mv_joint[i] = ((dec.uint(7) << 1) | 1) as u8;
            }
        }
        for i in 0..2 {
            if dec.bit(252) {
                probs.mv_comp[i].sign = ((dec.uint(7) << 1) | 1) as u8;
            }
            for j in 0..10 {
                if dec.bit(252) {
                    probs.mv_comp[i].classes[j] = ((dec.uint(7) << 1) | 1) as u8;
                }
            }
            if dec.bit(252) {
                probs.mv_comp[i].class0 = ((dec.uint(7) << 1) | 1) as u8;
            }
            for j in 0..10 {
                if dec.bit(252) {
                    probs.mv_comp[i].bits[j] = ((dec.uint(7) << 1) | 1) as u8;
                }
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                for k in 0..3 {
                    if dec.bit(252) {
                        probs.mv_comp[i].class0_fp[j][k] = ((dec.uint(7) << 1) | 1) as u8;
                    }
                }
            }
            for j in 0..3 {
                if dec.bit(252) {
                    probs.mv_comp[i].fp[j] = ((dec.uint(7) << 1) | 1) as u8;
                }
            }
        }
        if cfg.allow_hp {
            for i in 0..2 {
                if dec.bit(252) {
                    probs.mv_comp[i].class0_hp = ((dec.uint(7) << 1) | 1) as u8;
                }
                if dec.bit(252) {
                    probs.mv_comp[i].hp = ((dec.uint(7) << 1) | 1) as u8;
                }
            }
        }
    }
    Ok(())
}

fn adapt_prob(p: &mut u8, c0: u32, c1: u32, max_count: u32, update_factor: u32) {
    let ct = c0 + c1;
    if ct == 0 {
        return;
    }
    let uf = (update_factor * ct.min(max_count)) / max_count;
    let p1 = i32::from(*p);
    let p2 = (((i64::from(c0) << 8) + i64::from(ct >> 1)) / i64::from(ct)) as i32;
    let p2 = p2.clamp(1, 255);
    *p = (p1 + (((p2 - p1) * uf as i32 + 128) >> 8)) as u8;
}

fn adapt_probs(ctx: &mut Probs, counts: &Counts, cfg: &Cfg, last_key: bool) {
    let uf = if cfg.keyframe || cfg.intra || !last_key {
        112
    } else {
        128
    };
    for tx in 0..4 {
        for p in 0..2 {
            for r in 0..2 {
                for b in 0..6 {
                    for cx in 0..6 {
                        if b == 0 && cx >= 3 {
                            continue;
                        }
                        let i = ((((tx * 2 + p) * 2 + r) * 6 + b) * 6 + cx) * 11;
                        let ci = ((((tx * 2 + p) * 2 + r) * 6 + b) * 6 + cx) * 3;
                        let ei = ((((tx * 2 + p) * 2 + r) * 6 + b) * 6 + cx) * 2;
                        adapt_prob(&mut ctx.coef[i], counts.eob[ei], counts.eob[ei + 1], 24, uf);
                        adapt_prob(
                            &mut ctx.coef[i + 1],
                            counts.coef[ci],
                            counts.coef[ci + 1] + counts.coef[ci + 2],
                            24,
                            uf,
                        );
                        adapt_prob(
                            &mut ctx.coef[i + 2],
                            counts.coef[ci + 1],
                            counts.coef[ci + 2],
                            24,
                            uf,
                        );
                    }
                }
            }
        }
    }
    if cfg.keyframe || cfg.intra {
        // Only the coefficient probabilities adapt on intra frames; the mode
        // probabilities keep the values signalled (or reset) above.
        return;
    }
    for i in 0..3 {
        adapt_prob(
            &mut ctx.skip[i],
            counts.skip[i][0],
            counts.skip[i][1],
            20,
            128,
        );
    }
    for i in 0..4 {
        adapt_prob(
            &mut ctx.intra[i],
            counts.intra[i][0],
            counts.intra[i][1],
            20,
            128,
        );
    }
    if cfg.comp_mode == 2 {
        for i in 0..5 {
            adapt_prob(
                &mut ctx.comp[i],
                counts.comp[i][0],
                counts.comp[i][1],
                20,
                128,
            );
        }
    }
    if cfg.comp_mode != 0 {
        for i in 0..5 {
            adapt_prob(
                &mut ctx.comp_ref[i],
                counts.comp_ref[i][0],
                counts.comp_ref[i][1],
                20,
                128,
            );
        }
    }
    if cfg.comp_mode != 1 {
        for i in 0..5 {
            adapt_prob(
                &mut ctx.single_ref[i][0],
                counts.single_ref[i][0][0],
                counts.single_ref[i][0][1],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.single_ref[i][1],
                counts.single_ref[i][1][0],
                counts.single_ref[i][1][1],
                20,
                128,
            );
        }
    }
    for i in 0..4 {
        for j in 0..4 {
            let c = counts.partition[i][j];
            adapt_prob(
                &mut ctx.partition[i][j][0],
                c[0],
                c[1] + c[2] + c[3],
                20,
                128,
            );
            adapt_prob(&mut ctx.partition[i][j][1], c[1], c[2] + c[3], 20, 128);
            adapt_prob(&mut ctx.partition[i][j][2], c[2], c[3], 20, 128);
        }
    }
    if cfg.tx_mode == 4 {
        for i in 0..2 {
            adapt_prob(
                &mut ctx.tx8p[i],
                counts.tx8p[i][0],
                counts.tx8p[i][1],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.tx16p[i][0],
                counts.tx16p[i][0],
                counts.tx16p[i][1] + counts.tx16p[i][2],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.tx16p[i][1],
                counts.tx16p[i][1],
                counts.tx16p[i][2],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.tx32p[i][0],
                counts.tx32p[i][0],
                counts.tx32p[i][1] + counts.tx32p[i][2] + counts.tx32p[i][3],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.tx32p[i][1],
                counts.tx32p[i][1],
                counts.tx32p[i][2] + counts.tx32p[i][3],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.tx32p[i][2],
                counts.tx32p[i][2],
                counts.tx32p[i][3],
                20,
                128,
            );
        }
    }
    if cfg.filter_mode == 4 {
        for i in 0..4 {
            let c = counts.filter[i];
            adapt_prob(&mut ctx.filter[i][0], c[0], c[1] + c[2], 20, 128);
            adapt_prob(&mut ctx.filter[i][1], c[1], c[2], 20, 128);
        }
    }
    for i in 0..7 {
        let c = counts.mv_mode[i];
        adapt_prob(&mut ctx.mv_mode[i][0], c[2], c[1] + c[0] + c[3], 20, 128);
        adapt_prob(&mut ctx.mv_mode[i][1], c[0], c[1] + c[3], 20, 128);
        adapt_prob(&mut ctx.mv_mode[i][2], c[1], c[3], 20, 128);
    }
    {
        let c = counts.mv_joint;
        adapt_prob(&mut ctx.mv_joint[0], c[0], c[1] + c[2] + c[3], 20, 128);
        adapt_prob(&mut ctx.mv_joint[1], c[1], c[2] + c[3], 20, 128);
        adapt_prob(&mut ctx.mv_joint[2], c[2], c[3], 20, 128);
    }
    for i in 0..2 {
        let c = &counts.mv_comp[i];
        adapt_prob(&mut ctx.mv_comp[i].sign, c.sign[0], c.sign[1], 20, 128);
        let sum = c.classes[1..11].iter().sum::<u32>();
        adapt_prob(&mut ctx.mv_comp[i].classes[0], c.classes[0], sum, 20, 128);
        let mut rest = sum - c.classes[1];
        adapt_prob(&mut ctx.mv_comp[i].classes[1], c.classes[1], rest, 20, 128);
        rest -= c.classes[2] + c.classes[3];
        adapt_prob(
            &mut ctx.mv_comp[i].classes[2],
            c.classes[2] + c.classes[3],
            rest,
            20,
            128,
        );
        adapt_prob(
            &mut ctx.mv_comp[i].classes[3],
            c.classes[2],
            c.classes[3],
            20,
            128,
        );
        rest -= c.classes[4] + c.classes[5];
        adapt_prob(
            &mut ctx.mv_comp[i].classes[4],
            c.classes[4] + c.classes[5],
            rest,
            20,
            128,
        );
        adapt_prob(
            &mut ctx.mv_comp[i].classes[5],
            c.classes[4],
            c.classes[5],
            20,
            128,
        );
        rest -= c.classes[6];
        adapt_prob(&mut ctx.mv_comp[i].classes[6], c.classes[6], rest, 20, 128);
        adapt_prob(
            &mut ctx.mv_comp[i].classes[7],
            c.classes[7] + c.classes[8],
            c.classes[9] + c.classes[10],
            20,
            128,
        );
        adapt_prob(
            &mut ctx.mv_comp[i].classes[8],
            c.classes[7],
            c.classes[8],
            20,
            128,
        );
        adapt_prob(
            &mut ctx.mv_comp[i].classes[9],
            c.classes[9],
            c.classes[10],
            20,
            128,
        );
        adapt_prob(
            &mut ctx.mv_comp[i].class0,
            c.class0[0],
            c.class0[1],
            20,
            128,
        );
        for j in 0..10 {
            adapt_prob(
                &mut ctx.mv_comp[i].bits[j],
                c.bits[j][0],
                c.bits[j][1],
                20,
                128,
            );
        }
        for j in 0..2 {
            let cc = c.class0_fp[j];
            adapt_prob(
                &mut ctx.mv_comp[i].class0_fp[j][0],
                cc[0],
                cc[1] + cc[2] + cc[3],
                20,
                128,
            );
            adapt_prob(
                &mut ctx.mv_comp[i].class0_fp[j][1],
                cc[1],
                cc[2] + cc[3],
                20,
                128,
            );
            adapt_prob(&mut ctx.mv_comp[i].class0_fp[j][2], cc[2], cc[3], 20, 128);
        }
        let cc = c.fp;
        adapt_prob(
            &mut ctx.mv_comp[i].fp[0],
            cc[0],
            cc[1] + cc[2] + cc[3],
            20,
            128,
        );
        adapt_prob(&mut ctx.mv_comp[i].fp[1], cc[1], cc[2] + cc[3], 20, 128);
        adapt_prob(&mut ctx.mv_comp[i].fp[2], cc[2], cc[3], 20, 128);
        if cfg.allow_hp {
            adapt_prob(
                &mut ctx.mv_comp[i].class0_hp,
                c.class0_hp[0],
                c.class0_hp[1],
                20,
                128,
            );
            adapt_prob(&mut ctx.mv_comp[i].hp, c.hp[0], c.hp[1], 20, 128);
        }
    }
    for i in 0..4 {
        let c = counts.y_mode[i];
        let mut sum = c[0] + c[1] + c[3] + c[4] + c[5] + c[6] + c[7] + c[8] + c[9];
        adapt_prob(&mut ctx.y_mode[i][0], c[2], sum, 20, 128);
        sum -= c[9];
        adapt_prob(&mut ctx.y_mode[i][1], c[9], sum, 20, 128);
        sum -= c[0];
        adapt_prob(&mut ctx.y_mode[i][2], c[0], sum, 20, 128);
        let s2 = c[1] + c[4] + c[5];
        sum -= s2;
        adapt_prob(&mut ctx.y_mode[i][3], s2, sum, 20, 128);
        let s2 = s2.saturating_sub(c[1]);
        adapt_prob(&mut ctx.y_mode[i][4], c[1], s2, 20, 128);
        adapt_prob(&mut ctx.y_mode[i][5], c[4], c[5], 20, 128);
        sum -= c[3];
        adapt_prob(&mut ctx.y_mode[i][6], c[3], sum, 20, 128);
        sum -= c[7];
        adapt_prob(&mut ctx.y_mode[i][7], c[7], sum, 20, 128);
        adapt_prob(&mut ctx.y_mode[i][8], c[6], c[8], 20, 128);
    }
    for i in 0..10 {
        let c = counts.uv_mode[i];
        let mut sum = c[0] + c[1] + c[3] + c[4] + c[5] + c[6] + c[7] + c[8] + c[9];
        adapt_prob(&mut ctx.uv_mode[i][0], c[2], sum, 20, 128);
        sum -= c[9];
        adapt_prob(&mut ctx.uv_mode[i][1], c[9], sum, 20, 128);
        sum -= c[0];
        adapt_prob(&mut ctx.uv_mode[i][2], c[0], sum, 20, 128);
        let s2 = c[1] + c[4] + c[5];
        sum -= s2;
        adapt_prob(&mut ctx.uv_mode[i][3], s2, sum, 20, 128);
        let s2 = s2.saturating_sub(c[1]);
        adapt_prob(&mut ctx.uv_mode[i][4], c[1], s2, 20, 128);
        adapt_prob(&mut ctx.uv_mode[i][5], c[4], c[5], 20, 128);
        sum -= c[3];
        adapt_prob(&mut ctx.uv_mode[i][6], c[3], sum, 20, 128);
        sum -= c[7];
        adapt_prob(&mut ctx.uv_mode[i][7], c[7], sum, 20, 128);
        adapt_prob(&mut ctx.uv_mode[i][8], c[6], c[8], 20, 128);
    }
}

impl Decoder {
    fn prepare_queue(&mut self) -> Result<()> {
        self.collect(false)?;
        if self.out.len() + self.pending_outputs.len() >= 16 {
            self.collect(true)?;
        }
        if self.out.len() + self.pending_outputs.len() >= 16 {
            return Err(Error::Invalid("VP9 packet or output queue limit".into()));
        }
        Ok(())
    }

    fn send_packet(&mut self, pkt: &Packet) -> Result<()> {
        let events = self.parser().push(pkt)?;
        for event in events {
            match event {
                // FFmpeg drops pictures that fail to decode instead of
                // aborting the stream; keep the same behaviour, but still
                // report unsupported profiles so callers can tell them apart.
                Event::Decode(pic) => {
                    if let Err(e) = self.decode_picture(&pic)
                        && matches!(e, Error::Unsupported(_) | Error::Io(_))
                    {
                        return Err(e);
                    }
                }
                Event::Output { slot, pts } => self.output(slot, pts)?,
                Event::Free { slot } => {
                    if let Some(old) = self.frames[slot as usize].take() {
                        self.reclaim(old);
                    }
                    self.colors[slot as usize] = None;
                }
                Event::Params(_) => {}
            }
        }
        self.collect(self.threads <= 1)
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if let Err(error) = self.prepare_queue() {
            let output = std::mem::take(&mut self.out);
            self.flush();
            self.out = output;
            return Err(error);
        }
        let queued = self.out.len();
        let queued_pending = self.pending_outputs.len();
        match self.send_packet(pkt) {
            Ok(()) => Ok(()),
            Err(error) => {
                // Parser state covers the whole superframe; reset all reference
                // state together while retaining only previously queued output.
                self.out.truncate(queued);
                self.pending_outputs.truncate(queued_pending);
                if queued_pending > 0 {
                    let _ = self.collect(true);
                }
                let output = std::mem::take(&mut self.out);
                self.flush();
                self.out = output;
                Err(error)
            }
        }
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        if let Some(frame) = self.out.pop_front() {
            return Ok(Some(frame));
        }
        self.collect(false)?;
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        while !self.jobs.is_empty() {
            let _ = self.join_oldest();
        }
        let threads = self.threads;
        let frame_pool_workers = self.frame_pool_workers.take();
        let tile_pool = self.tile_pool.take();
        let lf_pool = self.lf_pool.take();
        let frame_pool = std::mem::take(&mut self.frame_pool);
        let part_pool = std::mem::take(&mut self.part_pool);
        let tile_state_pool = std::mem::take(&mut self.tile_state_pool);
        let rowbuf_pool = std::mem::take(&mut self.rowbuf_pool);
        let seek_target = self.seek_target;
        *self = Self::new();
        self.threads = threads;
        self.frame_pool_workers = frame_pool_workers;
        self.tile_pool = tile_pool;
        self.lf_pool = lf_pool;
        self.frame_pool = frame_pool;
        self.part_pool = part_pool;
        self.tile_state_pool = tile_state_pool;
        self.rowbuf_pool = rowbuf_pool;
        self.seek_target = seek_target;
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn oversized_picture_is_rejected_before_compressed_header_parsing() {
        use rpv_core::Demuxer;
        let mut demux = rpv_bridge::BridgeDemuxer::open(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm"),
        )
        .unwrap();
        let packet = demux.read_packet().unwrap().unwrap();
        for (width, height) in [(8192, 8192), (65536, 65536)] {
            let mut decoder = Decoder::new();
            let mut picture = decoder
                .parser()
                .push(&packet)
                .unwrap()
                .into_iter()
                .find_map(|e| match e {
                    Event::Decode(p) => Some(p),
                    _ => None,
                })
                .unwrap();
            let header = Arc::make_mut(&mut picture.header);
            header.width = width;
            header.height = height;
            // This malformed compressed payload must never be inspected for
            // an unsupported working-picture allocation. No large allocation
            // is attempted even by the old implementation during this test.
            picture.bitstream.clear();
            let result = decoder.decode_picture(&picture);
            assert!(
                matches!(result, Err(Error::Unsupported(_))),
                "picture {width}x{height} reached the compressed header: {result:?}"
            );
            assert!(decoder.receive().unwrap().is_none());
            decoder.send(&packet).unwrap();
            assert!(decoder.receive().unwrap().is_some());
        }
    }

    #[test]
    fn output_byte_limit_is_independent_of_frame_count() {
        let mut demux = rpv_bridge::BridgeDemuxer::open(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm"),
        )
        .unwrap();
        use rpv_core::Demuxer;
        let packet = demux.read_packet().unwrap().unwrap();
        let mut decoder = Decoder::new();
        decoder.send(&packet).unwrap();
        let slot = decoder.frames.iter().position(Option::is_some).unwrap() as u8;
        let mut frame = decoder.receive().unwrap().unwrap();
        frame.planes[0].data.resize(128 * 1024 * 1024, 0);
        decoder.out.push_back(frame);
        assert!(decoder.output(slot, 0).is_err());
        assert_eq!(decoder.out.len(), 1);
        decoder.flush();
        decoder.send(&packet).unwrap();
        assert!(decoder.receive().unwrap().is_some());
    }

    #[test]
    fn vp9_color_info_maps_unknown_to_unspecified_and_bt2020_transfer_to_unspecified() {
        let mut c = rpv_vp9::data::color();
        c.color_space = 0;
        let unk = color_info(&c);
        assert_eq!(
            (unk.matrix, unk.primaries, unk.transfer, unk.full_range),
            (2, 2, 2, false)
        );
        c.color_space = 5;
        let bt2020 = color_info(&c);
        assert_eq!(
            (bt2020.matrix, bt2020.primaries, bt2020.transfer),
            (9, 9, 2)
        );
        c.color_space = 2;
        c.flags.set_color_range(1);
        let bt709 = color_info(&c);
        assert_eq!(
            (
                bt709.matrix,
                bt709.primaries,
                bt709.transfer,
                bt709.full_range
            ),
            (1, 1, 1, true)
        );
    }

    #[test]
    fn poisoned_pooled_frame_reuse_stays_bit_identical() {
        use rpv_core::Demuxer;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let mut packets = Vec::new();
        while let Some(pkt) = demux.read_packet().unwrap() {
            if pkt.stream == 0 {
                packets.push(pkt);
            }
        }
        for threads in [1usize, 4] {
            let mut clean = Decoder::new();
            clean.set_threads(threads);
            for pkt in &packets {
                clean.send(pkt).unwrap();
            }
            clean.drain().unwrap();
            let mut expected = Vec::new();
            while let Some(vf) = clean.receive().unwrap() {
                expected.push(vf.planes);
            }

            let mut poisoned = Decoder::new();
            poisoned.set_threads(threads);
            poisoned.send(&packets[0]).unwrap();
            poisoned.drain().unwrap();
            while poisoned.receive().unwrap().is_some() {}
            poisoned.flush();
            for frame in &mut poisoned.frame_pool {
                frame.poison();
            }
            for pkt in &packets {
                poisoned.send(pkt).unwrap();
            }
            poisoned.drain().unwrap();
            let mut actual = Vec::new();
            while let Some(vf) = poisoned.receive().unwrap() {
                actual.push(vf.planes);
            }
            assert_eq!(actual.len(), expected.len());
            for (i, (a, b)) in actual.iter().zip(expected.iter()).enumerate() {
                assert_eq!(a.len(), b.len(), "frame {i} plane count mismatch");
                for (p, (pa, pb)) in a.iter().zip(b.iter()).enumerate() {
                    assert_eq!(pa.stride, pb.stride, "frame {i} plane {p} stride mismatch");
                    assert_eq!(
                        pa.data, pb.data,
                        "threads={threads} frame {i} plane {p} poison mismatch"
                    );
                }
            }
        }
    }

    #[test]
    fn vp9_seek_target_skips_superseded_and_matches_exact_frames() {
        use rpv_core::Demuxer;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let mut packets = Vec::new();
        while let Some(pkt) = demux.read_packet().unwrap() {
            if pkt.stream == 0 {
                packets.push(pkt);
            }
        }
        let mut base = Decoder::new();
        for pkt in &packets {
            base.send(pkt).unwrap();
        }
        base.drain().unwrap();
        let mut all = Vec::new();
        while let Some(f) = base.receive().unwrap() {
            all.push((
                f.pts,
                f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
            ));
        }
        assert!(all.len() >= 3);
        let target = all[2].0;

        for threads in [1usize, 4] {
            let mut dec = Decoder::new();
            dec.set_threads(threads);
            dec.set_seek_target(Some(target));
            for pkt in &packets {
                dec.send(pkt).unwrap();
            }
            dec.drain().unwrap();
            let mut got = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                got.push((
                    f.pts,
                    f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
                ));
            }
            assert_eq!(got[0], all[0], "preview threads={threads}");
            assert_eq!(got[1], all[2], "target threads={threads}");
            assert_eq!(got.len(), all.len() - 1);

            dec.flush();
            dec.set_seek_target(Some(all.last().unwrap().0 + 10));
            for pkt in &packets {
                dec.send(pkt).unwrap();
            }
            dec.drain().unwrap();
            let mut held_out = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                held_out.push((
                    f.pts,
                    f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
                ));
            }
            assert_eq!(held_out, vec![all[0].clone(), all.last().unwrap().clone()]);
        }

        // Under 1 thread, set_seek_target(None) without drain() releases a held frame.
        let mut dec = Decoder::new();
        dec.set_seek_target(Some(all.last().unwrap().0 + 10));
        for pkt in &packets {
            dec.send(pkt).unwrap();
        }
        assert!(dec.held.is_some());
        let mut pre_release = Vec::new();
        while let Some(f) = dec.receive().unwrap() {
            pre_release.push((
                f.pts,
                f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
            ));
        }
        assert_eq!(pre_release, vec![all[0].clone()]);
        dec.set_seek_target(None);
        let released = dec.receive().unwrap().unwrap();
        let released_planes = released
            .planes
            .into_iter()
            .map(|p| p.data)
            .collect::<Vec<_>>();
        assert_eq!((released.pts, released_planes), all.last().unwrap().clone());
    }
}
