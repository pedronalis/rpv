//! VP9 software decoder built on the `rpv-vp9` header parser.
use crate::block::{Cfg, Tile, TileState};
use crate::bool::RangeDecoder;
use crate::frame::Frame;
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

enum RowMsg {
    Row(usize, Box<crate::frame::Stripe>),
    Failed(Error),
}

pub struct Decoder {
    parser: Option<Parser>,
    // The parser hands out physical slots from a pool of 16; frames that
    // stay alive for long stretches (show-existing-frame vectors) use them
    // all, so the store must cover the whole pool.
    frames: [Option<Arc<Frame>>; 16],
    colors: [Option<ColorInfo>; 16],
    ctx: [Probs; 4],
    last_frame: Option<Arc<Frame>>,
    // Section 7.3.4: the segmentation map only advances on frames where
    // segmentation is enabled; otherwise the previous map stays current.
    last_segmap: Option<(usize, usize, Arc<Vec<u8>>)>,
    last_key: bool,
    /// Worker count for independent tile columns; output is identical for any
    /// value.
    threads: usize,
    /// Persistent pool for tile column workers and row-pipeline filter task.
    tile_pool: Option<rpv_core::pool::WorkerPool>,
    /// Separate persistent pool for plane-parallel loop filtering so nested
    /// work never shares threads with the tile/filter pool.
    lf_pool: Option<Arc<rpv_core::pool::WorkerPool>>,
    out: VecDeque<VideoFrame>,
    /// Frames whose last `Arc` was dropped. Their buffers are reused as-is;
    /// reconstruction overwrites every sample it later reads.
    frame_pool: Vec<Frame>,
    /// Scratch frames for independent tile-column workers.
    part_pool: Vec<Frame>,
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
            tile_pool: None,
            lf_pool: None,
            out: VecDeque::new(),
            frame_pool: Vec::new(),
            part_pool: Vec::new(),
        }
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

    fn reclaim(&mut self, frame: Arc<Frame>) {
        if self.frame_pool.len() >= 8 {
            return;
        }
        if let Ok(frame) = Arc::try_unwrap(frame) {
            self.frame_pool.push(frame);
        }
    }

    /// Sets the number of workers used for independent tile columns. Zero is
    /// treated as one; values above `MAX_WORKERS` are clamped.
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = threads.clamp(1, rpv_core::pool::MAX_WORKERS);
        if self.threads == 1 {
            self.tile_pool = None;
            self.lf_pool = None;
        }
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
        let threads = if tile_cols > 1 && tile_rows == 1 {
            self.threads
                .min(tile_cols)
                .min(rpv_core::pool::MAX_WORKERS - 1)
        } else {
            1
        };
        let chunk = tile_cols.div_ceil(threads);
        let workers = tile_cols.div_ceil(chunk);
        if threads > 1 {
            self.ensure_pools(workers + 1, true)?;
        } else if tile_rows > 1 && self.threads > 1 {
            self.ensure_pools(0, true)?;
        } else if self.threads > 1 {
            self.ensure_pools(1, true)?;
        }
        let keyframe = h.data.frame_type == 0;
        let intra = keyframe || h.data.flags.intra_only() != 0;
        let errorres = h.data.flags.error_resilient_mode() != 0;
        let refreshctx = h.data.flags.refresh_frame_context() != 0;
        let parallel = h.data.flags.frame_parallel_decoding_mode() != 0;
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
        let mut frame = self.take_frame(width, height, depth, ss_x, ss_y);
        frame.quantizer = h.quantizer();
        let refs = self.frames.clone();
        let prev = self.last_frame.clone();
        let mut counts = Counts::default();
        let mi_cols = frame.mi_cols;
        let mi_rows = frame.mi_rows;
        let mut parts: Vec<Frame> = if threads > 1 {
            (0..workers)
                .map(|_| self.take_part(width, height, depth, ss_x, ss_y))
                .collect()
        } else {
            Vec::new()
        };
        let mut pipeline_scratch = if threads == 1 && tile_rows == 1 && self.threads > 1 {
            Some(self.take_frame(width, height, depth, ss_x, ss_y))
        } else {
            None
        };
        let segmap_arc = self
            .last_segmap
            .as_ref()
            .filter(|(cols, rows, _)| *cols == mi_cols && *rows == mi_rows)
            .map(|(_, _, map)| Arc::clone(map));
        let segmap = segmap_arc.as_deref().map(Vec::as_slice);
        if threads > 1 {
            // Row pipeline over tile columns: every worker reconstructs one
            // superblock row of its stripe and the filter task stitches and
            // filters the row while the workers advance to the next one.
            let sb_rows = mi_rows.div_ceil(8);
            frame.shadow_valid = false;
            let shared_bitstream: Arc<[u8]> = Arc::from(pic.bitstream.as_slice());
            let offsets = &pic.offsets;
            let sizes = &pic.sizes;
            let log2 = h.data.tile_cols_log2;
            let (row_tx, row_rx) =
                std::sync::mpsc::sync_channel::<(usize, Vec<(usize, crate::frame::Stripe)>)>(2);
            let (stripe_tx, stripe_rx) = std::sync::mpsc::channel::<RowMsg>();
            let mut back_txs = Vec::new();
            let mut back_rxs: Vec<Option<std::sync::mpsc::Receiver<crate::frame::Stripe>>> =
                Vec::new();
            for _ in 0..workers {
                let (tx, rx) = std::sync::mpsc::sync_channel::<crate::frame::Stripe>(2);
                back_txs.push(tx);
                back_rxs.push(Some(rx));
            }
            let shared_cfg = Arc::new(cfg.clone());
            let shared_probs = Arc::new(probs.clone());
            let shared_refs = Arc::new(refs);
            let tile_pool = self.tile_pool.as_ref().expect("VP9 tile pool");
            let lf_pool = self.lf_pool.clone();
            let filter_cfg = Arc::clone(&shared_cfg);
            let filter = tile_pool.submit(move || -> Result<Frame> {
                while let Ok((row, stripes)) = row_rx.recv() {
                    for (w, s) in stripes {
                        frame.merge_stripe(&s);
                        let _ = back_txs[w].send(s);
                    }
                    loopfilter::apply_row(&mut frame, &filter_cfg, row, lf_pool.as_deref())?;
                }
                Ok(frame)
            });
            let mut handles = Vec::with_capacity(workers);
            for w in 0..workers {
                let tc0 = w * chunk;
                let tc1 = (tc0 + chunk).min(tile_cols);
                let col_start = tile_offset(tc0, mi_cols, log2);
                let col_end = tile_offset(tc1, mi_cols, log2);
                let tile_spans: Vec<(usize, usize)> = (tc0..tc1)
                    .map(|tc| (offsets[tc] as usize, sizes[tc] as usize))
                    .collect();
                let stripe_tx = stripe_tx.clone();
                let back_rx = back_rxs[w].take().expect("VP9 stripe channel");
                let mut part = parts.pop().expect("VP9 tile part frame");
                let w_cfg = Arc::clone(&shared_cfg);
                let w_probs = Arc::clone(&shared_probs);
                let w_refs = Arc::clone(&shared_refs);
                let w_prev = prev.clone();
                let w_segmap = segmap_arc.clone();
                let w_bitstream = Arc::clone(&shared_bitstream);
                handles.push(tile_pool.submit(move || -> Result<(Frame, Counts)> {
                    // Notify the coordinator if this worker unwinds so sibling workers and the
                    // filter thread are unblocked instead of deadlocking on channel recv.
                    struct PanicNotify<'a> {
                        tx: &'a std::sync::mpsc::Sender<RowMsg>,
                        armed: bool,
                    }
                    impl Drop for PanicNotify<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let _ = self.tx.send(RowMsg::Failed(Error::Invalid(
                                    "VP9 tile worker panicked".into(),
                                )));
                            }
                        }
                    }
                    let mut panic_guard = PanicNotify {
                        tx: &stripe_tx,
                        armed: true,
                    };
                    let mut part_counts = Counts::default();
                    let miw = col_end - col_start;
                    let wpx = miw * 8;
                    let uw = wpx >> ss_x;
                    let mut bufs = [
                        Some(crate::frame::Stripe::new(wpx, uw, miw)),
                        Some(crate::frame::Stripe::new(wpx, uw, miw)),
                    ];
                    let result = (|| -> Result<()> {
                        let mut decs = Vec::with_capacity(tile_spans.len());
                        for &(off, size) in &tile_spans {
                            if off + size > w_bitstream.len() {
                                return Err(Error::Invalid("VP9 tile outside frame".into()));
                            }
                            let mut d = RangeDecoder::new(&w_bitstream[off..off + size])?;
                            if d.bit(128) {
                                return Err(Error::Invalid("VP9 tile marker".into()));
                            }
                            decs.push(d);
                        }
                        {
                            let mut state = TileState::new(&w_cfg, &part);
                            let mut tile = Tile::new(
                                &w_cfg,
                                &w_probs,
                                &mut part_counts,
                                &mut part,
                                &w_refs,
                                w_prev.as_deref(),
                                w_segmap.as_deref().map(Vec::as_slice),
                                &mut state,
                            );
                            for row in 0..sb_rows {
                                let slot = row % 2;
                                if row >= 2 {
                                    match back_rx.recv() {
                                        Ok(s) => bufs[slot] = Some(s),
                                        Err(_) => return Ok(()),
                                    }
                                }
                                for (j, tc) in (tc0..tc1).enumerate() {
                                    let cs = tile_offset(tc, mi_cols, log2);
                                    let ce = tile_offset(tc + 1, mi_cols, log2);
                                    tile.decode_row(&mut decs[j], row * 8, cs, ce)?;
                                }
                                tile.save_shadow(row);
                                let mut buf = bufs[slot].take().expect("VP9 stripe buffer");
                                tile.copy_stripe(&mut buf, row, col_start, col_end);
                                if stripe_tx.send(RowMsg::Row(w, Box::new(buf))).is_err() {
                                    return Ok(());
                                }
                            }
                        }
                        Ok(())
                    })();
                    panic_guard.armed = false;
                    if let Err(e) = result {
                        let _ = stripe_tx.send(RowMsg::Failed(e));
                    }
                    Ok((part, part_counts))
                }));
            }
            drop(stripe_tx);
            let mut failure: Option<Error> = None;
            let mut pending: Vec<Vec<Option<crate::frame::Stripe>>> = (0..sb_rows)
                .map(|_| (0..workers).map(|_| None).collect())
                .collect();
            let mut next = 0usize;
            while next < sb_rows && failure.is_none() {
                match stripe_rx.recv() {
                    Ok(RowMsg::Row(w, buf)) => {
                        let row = buf.row;
                        pending[row][w] = Some(*buf);
                    }
                    Ok(RowMsg::Failed(e)) => {
                        failure = Some(e);
                        break;
                    }
                    Err(_) => break,
                }
                while next < sb_rows
                    && pending[next].iter().all(|slot| slot.is_some())
                    && failure.is_none()
                {
                    let mut stripes = Vec::with_capacity(workers);
                    for w in 0..workers {
                        stripes.push((w, pending[next][w].take().expect("VP9 stripe")));
                    }
                    if row_tx.send((next, stripes)).is_err() {
                        failure = Some(Error::Invalid("VP9 filter thread gone".into()));
                        break;
                    }
                    next += 1;
                }
            }
            drop(stripe_rx);
            drop(row_tx);
            let filter_res = filter.join();
            let mut worker_err: Option<Error> = None;
            for handle in handles {
                match handle.join() {
                    Ok(Ok((part, part_counts))) => {
                        counts.merge(&part_counts);
                        if self.part_pool.len() < 8 {
                            self.part_pool.push(part);
                        }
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
            let filtered = match filter_res {
                Ok(res) => res?,
                Err(msg) => {
                    return Err(Error::Invalid(format!(
                        "VP9 loop-filter worker panicked: {msg}"
                    )));
                }
            };
            if let Some(e) = failure.or(worker_err) {
                return Err(e);
            }
            frame = filtered;
        } else if tile_rows > 1 || self.threads == 1 {
            // Multi-row tiles keep the whole-frame path.
            let mut state = TileState::new(&cfg, &frame);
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
                        return Err(Error::Invalid("VP9 tile outside frame".into()));
                    }
                    let mut d = RangeDecoder::new(&pic.bitstream[off..off + size])?;
                    if d.bit(128) {
                        return Err(Error::Invalid("VP9 tile marker".into()));
                    }
                    decs.push(d);
                }
                for tc in 0..tile_cols {
                    let col_start = tile_offset(tc, mi_cols, h.data.tile_cols_log2);
                    let col_end = tile_offset(tc + 1, mi_cols, h.data.tile_cols_log2);
                    tile.decode_tile(&mut decs[tc], row_start, row_end, col_start, col_end)?;
                }
            }
            loopfilter::apply(&mut frame, &cfg, self.threads, self.lf_pool.as_deref())?;
        } else {
            // One tile: reconstruct one superblock row and hand it to the
            // filter task while the next row is decoded. Intra prediction of
            // the next row reads the saved pre-filter boundary row.
            let sb_rows = mi_rows.div_ceil(8);
            let mut scratch = pipeline_scratch.take().expect("pipeline scratch frame");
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
            let mut rowbufs: [Option<crate::frame::RowBuf>; 2] = [
                Some(crate::frame::RowBuf::new(&frame)),
                Some(crate::frame::RowBuf::new(&frame)),
            ];
            let (job_tx, job_rx) =
                std::sync::mpsc::sync_channel::<(crate::frame::RowBuf, usize)>(2);
            let (back_tx, back_rx) = std::sync::mpsc::sync_channel::<crate::frame::RowBuf>(2);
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
            let decode_res = (|| -> Result<()> {
                let mut state = TileState::new(&cfg, &scratch);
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
        let frame = Arc::new(frame);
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

    fn output(&mut self, slot: u8, pts: i64) -> Result<()> {
        if let Some(frame) = &self.frames[slot as usize] {
            let color = self.colors[slot as usize].unwrap_or(ColorInfo {
                matrix: 2,
                primaries: 2,
                transfer: 2,
                full_range: false,
            });
            let output = frame.to_video(pts, color);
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
    fn send_packet(&mut self, pkt: &Packet) -> Result<()> {
        if self.out.len() >= 16 {
            return Err(Error::Invalid("VP9 packet or output queue limit".into()));
        }
        let events = self.parser().push(pkt)?;
        for event in events {
            match event {
                // FFmpeg drops pictures that fail to decode instead of
                // aborting the stream; keep the same behaviour, but still
                // report unsupported profiles so callers can tell them apart.
                Event::Decode(pic) => {
                    if let Err(e) = self.decode_picture(&pic) {
                        if matches!(e, Error::Unsupported(_) | Error::Io(_)) {
                            return Err(e);
                        }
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
        Ok(())
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        let queued = self.out.len();
        match self.send_packet(pkt) {
            Ok(()) => Ok(()),
            Err(error) => {
                // Parser state covers the whole superframe; reset all reference
                // state together while retaining only previously queued output.
                self.out.truncate(queued);
                let output = std::mem::take(&mut self.out);
                self.flush();
                self.out = output;
                Err(error)
            }
        }
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        let threads = self.threads;
        let tile_pool = self.tile_pool.take();
        let lf_pool = self.lf_pool.take();
        *self = Self::new();
        self.threads = threads;
        self.tile_pool = tile_pool;
        self.lf_pool = lf_pool;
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
}
