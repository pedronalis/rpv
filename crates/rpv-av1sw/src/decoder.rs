//! Frame-level decoding: reference slots, CDF contexts, tiles, post filters
//! and output (sections 7.4, 7.18, 7.20 and 7.21).
use crate::cdf::Cdfs;
use crate::decode::Fd;
use crate::frame::{ChunkedPlane, Plane, RefFrame, Rows};
use crate::inter::Refs;
use crate::post::LrScratch;
use crate::recon::RowOps;
use rpv_av1::{Event, Parser, Picture};
use rpv_core::{
    ColorInfo, Error, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame,
    VideoFrameParts,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Largest picture dimension accepted before any allocation.
const MAX_DIM: u32 = 16384;
/// Largest picture area accepted before any allocation (8K plus margin).
const MAX_AREA: u64 = 8192 * 4352;

/// A shown frame waiting for its reconstruction to finish.
struct Pending {
    frame: Arc<RefFrame>,
    pts: i64,
    seq: rpv_av1::Params,
    hdr: rpv_core::hdr::HdrState,
}

/// A frame reconstructed on a persistent pool worker.
struct Job {
    handle: rpv_core::pool::TaskHandle<Result<()>>,
}

/// Marks the frame failed unless reconstruction completes, so that frames
/// waiting on its rows never block (errors and panics alike).
struct FailGuard<'a>(&'a RefFrame, bool);

impl Drop for FailGuard<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.progress.fail();
        }
    }
}

#[derive(Default)]
struct Av1Pool {
    fds: Vec<Fd>,
    tile_fds: Vec<Fd>,
    plane_sets: Vec<[Plane; 3]>,
    scratches: Vec<LrScratch>,
}

impl Av1Pool {
    fn take_fd(&mut self) -> Option<Fd> {
        self.fds.pop()
    }
    fn push_fd(&mut self, fd: Fd) {
        if self.fds.len() < 8 {
            self.fds.push(fd);
        }
    }
    fn take_tile_fd(&mut self) -> Option<Fd> {
        self.tile_fds.pop()
    }
    fn push_tile_fd(&mut self, fd: Fd) {
        if self.tile_fds.len() < 8 {
            self.tile_fds.push(fd);
        }
    }
    fn take_planes(&mut self) -> [Plane; 3] {
        self.plane_sets.pop().unwrap_or_default()
    }
    fn push_planes(&mut self, planes: [Plane; 3]) {
        if self.plane_sets.len() < 8 {
            self.plane_sets.push(planes);
        }
    }
    fn take_scratch(&mut self) -> LrScratch {
        self.scratches.pop().unwrap_or_default()
    }
    fn push_scratch(&mut self, scratch: LrScratch) {
        if self.scratches.len() < 8 {
            self.scratches.push(scratch);
        }
    }
}

fn reconstruct(
    mut fd: Fd,
    ops: Vec<RowOps>,
    refs: Refs,
    frame: &RefFrame,
    pool: &Arc<Mutex<Av1Pool>>,
) -> Result<()> {
    let mut guard = FailGuard(frame, false);
    let (mut scratch, mut cdef_buf, mut lr_buf) = {
        let mut g = pool.lock().unwrap_or_else(|e| e.into_inner());
        (g.take_scratch(), g.take_planes(), g.take_planes())
    };
    fd.reconstruct_frame(&ops, &refs, frame, &mut scratch, &mut cdef_buf, &mut lr_buf)?;
    guard.1 = true;
    fd.ops = ops;
    let mut g = pool.lock().unwrap_or_else(|e| e.into_inner());
    g.push_scratch(scratch);
    g.push_planes(cdef_buf);
    g.push_planes(lr_buf);
    g.push_fd(fd);
    Ok(())
}

pub struct Decoder {
    parser: Parser,
    seq: Option<rpv_av1::Params>,
    frames: [Option<Arc<RefFrame>>; 16],
    out: VecDeque<VideoFrame>,
    pending: VecDeque<Pending>,
    jobs: VecDeque<Job>,
    threads: usize,
    pool: Option<rpv_core::pool::WorkerPool>,
    tile_pool: Option<rpv_core::pool::WorkerPool>,
    av1_pool: Arc<Mutex<Av1Pool>>,
    seek_target: Option<i64>,
    shown: bool,
    held: Option<Pending>,
}

impl Decoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        Ok(Self {
            parser: Parser::new(info)?,
            seq: None,
            frames: std::array::from_fn(|_| None),
            out: VecDeque::new(),
            pending: VecDeque::new(),
            jobs: VecDeque::new(),
            threads: 1,
            pool: None,
            tile_pool: None,
            av1_pool: Arc::new(Mutex::new(Av1Pool::default())),
            seek_target: None,
            shown: false,
            held: None,
        })
    }

    pub fn set_seek_target(&mut self, target: Option<i64>) {
        self.seek_target = target;
        if target.is_none()
            && let Some(held) = self.held.take()
        {
            self.emit_pending(held);
        }
    }

    fn emit_pending(&mut self, p: Pending) {
        // MC_IDENTITY is matrix_coefficients 0.
        let grained = (p.frame.header.data.flags.apply_grain() != 0)
            .then(|| crate::grain::apply(&p.frame, p.seq.color.matrix_coefficients as u32 == 0));
        let video = match &grained {
            Some(planes) => to_video(&p.frame, planes, p.pts, &p.seq, p.hdr),
            None => to_video(&p.frame, &p.frame.planes, p.pts, &p.seq, p.hdr),
        };
        self.out.push_back(video);
    }

    fn filter_and_emit(&mut self, p: Pending) {
        let Some(target) = self.seek_target else {
            if let Some(held) = self.held.take() {
                self.emit_pending(held);
            }
            self.shown = true;
            self.emit_pending(p);
            return;
        };
        if !self.shown {
            self.shown = true;
            self.emit_pending(p);
        } else if p.pts < target {
            self.held = Some(p);
        } else {
            if p.pts > target
                && let Some(held) = self.held.take()
            {
                self.emit_pending(held);
            } else {
                self.held = None;
            }
            self.emit_pending(p);
        }
    }

    /// Worker threads: 1 decodes each frame completely inside `send`; with
    /// more, the tile pass stays on the caller's thread and up to `threads`
    /// frames are reconstructed concurrently, each waiting on the published
    /// rows of its references. 0 selects the available parallelism (capped at 8).
    /// The output is identical for every count.
    pub fn set_threads(&mut self, threads: usize) {
        let target = if threads == 0 {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .clamp(1, rpv_core::pool::MAX_WORKERS)
        } else {
            threads.clamp(1, rpv_core::pool::MAX_WORKERS)
        };
        if target <= 1 {
            let _ = self.join_jobs(true);
            self.pool = None;
            self.tile_pool = None;
        } else if let Some(pool) = &mut self.pool {
            let _ = pool.resize(target);
        }
        self.threads = target;
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Joins the oldest reconstruction job, converting any worker panic into `Error::Invalid`
    /// rather than unwinding across the decoder boundary.
    fn join_oldest(&mut self) -> Result<()> {
        let Some(job) = self.jobs.pop_front() else {
            return Ok(());
        };
        match job.handle.join() {
            Ok(r) => r,
            Err(panic_msg) => Err(Error::Invalid(format!("AV1 worker failed: {panic_msg}"))),
        }
    }

    /// Joins every finished job (or all of them with `all`).
    fn join_jobs(&mut self, all: bool) -> Result<()> {
        while let Some(job) = self.jobs.front() {
            if !all && !job.handle.is_finished() {
                break;
            }
            self.join_oldest()?;
        }
        Ok(())
    }

    /// Moves shown frames whose reconstruction finished to the output
    /// queue, in order; with `wait`, waits for all of them.
    fn collect(&mut self, wait: bool) -> Result<()> {
        if wait {
            self.join_jobs(true)?;
        }
        while let Some(p) = self.pending.front() {
            let n = p.frame.planes[0].chunk_count() as u32;
            match p.frame.progress.get() {
                None => {
                    self.join_jobs(true)?;
                    return Err(Error::Invalid("AV1 frame failed to decode".into()));
                }
                Some(d) if d < n => {
                    if !wait {
                        break;
                    }
                    p.frame.progress.wait(n)?;
                }
                Some(_) => {}
            }
            let p = self.pending.pop_front().expect("pending frame");
            self.filter_and_emit(p);
        }
        Ok(())
    }

    fn decode_picture(&mut self, pic: &Picture) -> Result<()> {
        let seq = self
            .seq
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 picture before sequence header".into()))?;
        let h = pic.header.clone();
        if seq.color.flags.mono_chrome() != 0 {
            return Err(Error::Unsupported(
                "AV1 software decoder: monochrome output".into(),
            ));
        }
        if h.width > MAX_DIM
            || h.height > MAX_DIM
            || h.upscaled > MAX_DIM
            || u64::from(h.upscaled) * u64::from(h.height) > MAX_AREA
        {
            return Err(Error::Unsupported(format!(
                "AV1 software decoder: {}x{} exceeds the picture limit",
                h.upscaled, h.height
            )));
        }
        let mut refs = Refs::default();
        for (i, &slot) in pic.reference_slots.iter().enumerate() {
            if slot >= 0 {
                refs.frames[i + 1] = self.frames[slot as usize].clone();
            }
        }
        let pooled_fd = self
            .av1_pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_fd();
        let mut fd = match pooled_fd {
            Some(mut existing) => {
                existing.reset_for_frame(h.clone(), seq.clone(), true, false);
                existing
            }
            None => Fd::new(h.clone(), seq.clone())?,
        };
        let primary = h.data.primary_ref_frame as usize;
        let mut frame_cdf = if primary == 7 {
            let q = match h.quant.base_q_idx {
                0..=20 => 0,
                21..=60 => 1,
                61..=120 => 2,
                _ => 3,
            };
            Cdfs::new(q)
        } else {
            let prev = refs.frames[primary + 1]
                .as_ref()
                .ok_or_else(|| Error::Invalid("AV1 primary reference frame absent".into()))?;
            let mut c = prev.cdfs.clone();
            c.reset_counters();
            if fd.seg_enabled && prev.mi_rows == fd.mi_rows && prev.mi_cols == fd.mi_cols {
                let prev_seg = Arc::make_mut(&mut fd.prev_segment_ids);
                for r in 0..fd.mi_rows {
                    for col in 0..fd.mi_cols {
                        prev_seg[r * fd.mi_stride + col] = prev.segment_ids[r * fd.mi_cols + col];
                    }
                }
            }
            c
        };
        if fd.iv.use_ref_frame_mvs {
            fd.motion_field_estimation(&refs);
        }
        let cols = h.tiles.data.TileCols as usize;
        let rows = h.tiles.data.TileRows as usize;
        let n_tiles = cols * rows;
        if pic.offsets.len() != n_tiles || pic.sizes.len() != n_tiles {
            return Err(Error::Invalid("AV1 tile count mismatch".into()));
        }
        for tile in 0..n_tiles {
            let start = pic.offsets[tile] as usize;
            let end = start + pic.sizes[tile] as usize;
            if pic.bitstream.get(start..end).is_none() {
                return Err(Error::Invalid("AV1 tile outside bitstream".into()));
            }
        }
        let update_id = h.tiles.data.context_update_tile_id as usize;
        let mut saved = None;
        if n_tiles > 1 && self.threads > 1 {
            let tile_threads = self.threads.saturating_sub(1).max(1);
            if self.tile_pool.is_none() {
                let pool = rpv_core::pool::WorkerPool::new("rpv-av1sw-tile", tile_threads)
                    .map_err(|e| Error::Invalid(format!("AV1 tile pool: {e}")))?;
                self.tile_pool = Some(pool);
            } else if let Some(pool) = &mut self.tile_pool
                && pool.len() != tile_threads
            {
                pool.resize(tile_threads)
                    .map_err(|e| Error::Invalid(format!("AV1 tile pool: {e}")))?;
            }
            let cdf_arc = Arc::new(frame_cdf.clone());
            let prev_seg_arc = fd.prev_segment_ids.clone();
            let mf_arc = fd.iv.motion_field.clone();
            let mut handles = Vec::with_capacity(n_tiles - 1);
            let tile_pool = self.tile_pool.as_ref().unwrap();
            for tile in 1..n_tiles {
                let start = pic.offsets[tile] as usize;
                let end = start + pic.sizes[tile] as usize;
                let tile_data = pic.bitstream[start..end].to_vec();
                let h_t = h.clone();
                let seq_t = seq.clone();
                let refs_t = refs.clone();
                let cdf_t = cdf_arc.clone();
                let prev_t = prev_seg_arc.clone();
                let mf_t = mf_arc.clone();
                let pool_ref = self.av1_pool.clone();
                let tr = tile / cols;
                let tc = tile % cols;
                handles.push(tile_pool.submit(move || -> Result<Fd> {
                    let pooled = {
                        let mut g = pool_ref.lock().unwrap_or_else(|e| e.into_inner());
                        g.take_tile_fd()
                    };
                    let mut tfd = match pooled {
                        Some(mut existing) => {
                            existing.reset_for_frame(h_t, seq_t, false, true);
                            existing
                        }
                        None => Fd::new_with_planes(h_t, seq_t, false, true)?,
                    };
                    *tfd.cdf = (**cdf_t).clone();
                    tfd.prev_segment_ids = prev_t;
                    tfd.iv.motion_field = mf_t;
                    tfd.decode_tile(&tile_data, tr, tc, &refs_t)?;
                    Ok(tfd)
                }));
            }
            let start0 = pic.offsets[0] as usize;
            let end0 = start0 + pic.sizes[0] as usize;
            *fd.cdf = (**cdf_arc).clone();
            fd.decode_tile(&pic.bitstream[start0..end0], 0, 0, &refs)?;
            if update_id == 0 {
                saved = Some(std::mem::replace(&mut fd.cdf, Cdfs::new(0)));
            }
            let mut tile_err = None;
            for (idx, handle) in handles.into_iter().enumerate() {
                let tile = idx + 1;
                match handle.join() {
                    Ok(Ok(mut tfd)) => {
                        if tile_err.is_none() {
                            fd.merge_tile_from(&mut tfd, tile / cols, tile % cols);
                            if tile == update_id {
                                saved = Some(std::mem::replace(&mut tfd.cdf, Cdfs::new(0)));
                            }
                        }
                        let mut g = self.av1_pool.lock().unwrap_or_else(|e| e.into_inner());
                        g.push_tile_fd(tfd);
                    }
                    Ok(Err(e)) => {
                        if tile_err.is_none() {
                            tile_err = Some(e);
                        }
                    }
                    Err(msg) => {
                        if tile_err.is_none() {
                            tile_err =
                                Some(Error::Invalid(format!("AV1 tile worker failed: {msg}")));
                        }
                    }
                }
            }
            if let Some(e) = tile_err {
                return Err(e);
            }
        } else {
            for tile in 0..n_tiles {
                let start = pic.offsets[tile] as usize;
                let end = start + pic.sizes[tile] as usize;
                let data = &pic.bitstream[start..end];
                *fd.cdf = (*frame_cdf).clone();
                fd.decode_tile(data, tile / cols, tile % cols, &refs)?;
                if tile == update_id {
                    saved = Some(std::mem::replace(&mut fd.cdf, Cdfs::new(0)));
                }
            }
        }
        if h.data.flags.disable_frame_end_update_cdf() == 0 {
            if let Some(s) = saved {
                frame_cdf = s;
            }
        }
        let (mf_ref_frames, mf_mvs) = fd.motion_field_storage();
        let n = fd.mi_rows * fd.mi_cols;
        let mut segment_ids = vec![0u8; n];
        let keep_prev = fd.seg_enabled && !fd.seg_update_map;
        for r in 0..fd.mi_rows {
            for c in 0..fd.mi_cols {
                let i = r * fd.mi_stride + c;
                segment_ids[r * fd.mi_cols + c] = if keep_prev {
                    fd.prev_segment_ids[i]
                } else {
                    fd.mi[i].segment_id
                };
            }
        }
        let planes = std::array::from_fn(|p| {
            if p >= fd.num_planes {
                return ChunkedPlane::new(0, 0, 0);
            }
            let (sx, sy) = if p == 0 { (0, 0) } else { (fd.sub_x, fd.sub_y) };
            ChunkedPlane::new(
                (fd.upscaled_width + sx) >> sx,
                (fd.frame_height + sy) >> sy,
                sy,
            )
        });
        let frame = Arc::new(RefFrame {
            planes,
            progress: Default::default(),
            bit_depth: fd.bit_depth as u8,
            sub_x: fd.sub_x as u8,
            sub_y: fd.sub_y as u8,
            num_planes: fd.num_planes,
            upscaled_width: fd.upscaled_width,
            frame_height: fd.frame_height,
            mi_rows: fd.mi_rows,
            mi_cols: fd.mi_cols,
            frame_type: h.data.frame_type as u32,
            saved_order_hints: h.data.OrderHints,
            cdfs: frame_cdf,
            mf_ref_frames,
            mf_mvs,
            segment_ids,
            header: h,
        });
        self.frames[pic.slot as usize] = Some(frame.clone());
        let ops = std::mem::take(&mut fd.ops);
        if self.threads <= 1 {
            return reconstruct(fd, ops, refs, &frame, &self.av1_pool);
        }
        while self.jobs.len() >= self.threads {
            self.join_oldest()?;
        }
        if self.pool.is_none() {
            let pool = rpv_core::pool::WorkerPool::new("rpv-av1sw", self.threads)
                .map_err(|e| Error::Invalid(format!("AV1 worker pool: {e}")))?;
            self.pool = Some(pool);
        } else if let Some(pool) = &mut self.pool
            && pool.len() != self.threads
        {
            pool.resize(self.threads)
                .map_err(|e| Error::Invalid(format!("AV1 worker pool: {e}")))?;
        }
        let av1_pool = self.av1_pool.clone();
        let handle = self
            .pool
            .as_ref()
            .unwrap()
            .submit(move || reconstruct(fd, ops, refs, &frame, &av1_pool));
        self.jobs.push_back(Job { handle });
        Ok(())
    }

    fn output(&mut self, slot: u8, pts: i64, hdr: rpv_core::hdr::HdrState) -> Result<()> {
        let frame = self.frames[slot as usize]
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 output of an empty slot".into()))?;
        let seq = self
            .seq
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 output before sequence header".into()))?;
        self.pending.push_back(Pending {
            frame,
            pts,
            seq,
            hdr,
        });
        Ok(())
    }

    /// Drains the delayed presentation at end of stream; `flush` is reserved
    /// for seek and reset.
    pub fn drain(&mut self) -> Result<()> {
        for event in self.parser.flush() {
            if let Event::Output { slot, pts, hdr } = event {
                self.output(slot, pts, hdr)?;
            }
        }
        self.collect(true)?;
        if let Some(held) = self.held.take() {
            self.emit_pending(held);
        }
        Ok(())
    }

    fn send_packet(&mut self, pkt: &Packet) -> Result<()> {
        self.join_jobs(false)?;
        self.collect(false)?;
        if self.out.len() + self.pending.len() >= 16 {
            // Frames still being reconstructed are not the caller's backlog.
            self.collect(true)?;
        }
        if self.out.len() >= 16 {
            return Err(Error::Invalid("AV1 output queue limit".into()));
        }
        for event in self.parser.push(pkt)? {
            match event {
                Event::Params(p) => self.seq = Some(p),
                Event::Decode(pic) => self.decode_picture(&pic)?,
                Event::Output { slot, pts, hdr } => self.output(slot, pts, hdr)?,
                Event::Free { slot } => self.frames[slot as usize] = None,
            }
        }
        self.collect(self.threads <= 1)
    }

    /// Waits for every job and forgets all decoding state.
    fn reset(&mut self) {
        while !self.jobs.is_empty() {
            let _ = self.join_oldest();
        }
        self.pending.clear();
        self.shown = false;
        self.held = None;
        self.parser.reset();
        self.frames = std::array::from_fn(|_| None);
    }
}

fn format(f: &RefFrame) -> PixelFormat {
    use PixelFormat::*;
    match (f.sub_x, f.sub_y, f.bit_depth) {
        (1, 1, 8) => Yuv420p,
        (1, 1, 10) => Yuv420p10,
        (1, 1, _) => Yuv420p12,
        (1, 0, 8) => Yuv422p,
        (1, 0, 10) => Yuv422p10,
        (1, 0, _) => Yuv422p12,
        (_, _, 8) => Yuv444p,
        (_, _, 10) => Yuv444p10,
        _ => Yuv444p12,
    }
}

#[allow(clippy::too_many_arguments)]
fn av1_color_metadata(
    described: bool,
    matrix: u8,
    primaries: u8,
    transfer: u8,
    full_range: bool,
    chroma_sample_position: u32,
    depth: u8,
    hdr: rpv_core::hdr::HdrState,
) -> (ColorInfo, rpv_core::VideoMetadata) {
    let (matrix, primaries, transfer) = if described {
        (matrix, primaries, transfer)
    } else {
        (2, 2, 2)
    };
    let color = ColorInfo {
        matrix,
        primaries,
        transfer,
        full_range,
    };
    let mut m = rpv_core::VideoMetadata::decoded(color, depth);
    m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
    m.decoded.presence.matrix = described && matrix != 2;
    m.decoded.presence.primaries = described && primaries != 2;
    m.decoded.presence.transfer = described && transfer != 2;
    m.decoded.presence.range = described || color.full_range;
    m.decoded.color.value.chroma_location = match chroma_sample_position {
        1 => Some(rpv_core::video_metadata::ChromaLocation::Left),
        2 => Some(rpv_core::video_metadata::ChromaLocation::TopLeft),
        3 => Some(rpv_core::video_metadata::ChromaLocation::Unknown(3)),
        _ => None,
    };
    m.decoded.presence.chroma_location = m.decoded.color.value.chroma_location.is_some();
    hdr.apply_to(&mut m.decoded, rpv_core::video_metadata::Origin::Bitstream);
    (color, m)
}

fn to_video<R: Rows>(
    f: &RefFrame,
    src_planes: &[R; 3],
    pts: i64,
    seq: &rpv_av1::sequence::Sequence,
    hdr: rpv_core::hdr::HdrState,
) -> VideoFrame {
    let bytes = if f.bit_depth > 8 { 2 } else { 1 };
    let mut planes = Vec::with_capacity(3);
    for (p, src) in src_planes.iter().enumerate().take(f.num_planes) {
        let (sx, sy) = if p == 0 {
            (0, 0)
        } else {
            (f.sub_x as usize, f.sub_y as usize)
        };
        let w = (f.upscaled_width + sx) >> sx;
        let h = (f.frame_height + sy) >> sy;
        planes.push(pack(src, w, h, bytes));
    }
    let c = &seq.color;
    let (color, mut m) = av1_color_metadata(
        c.flags.color_description_present_flag() != 0,
        c.matrix_coefficients as u8,
        c.color_primaries as u8,
        c.transfer_characteristics as u8,
        c.flags.color_range() != 0,
        c.chroma_sample_position,
        f.bit_depth,
        hdr,
    );
    m.quantizer = f.header.quantizer(f.bit_depth);
    m.stream_grain = f.header.data.flags.apply_grain() != 0;
    VideoFrame::new(VideoFrameParts {
        pts,
        width: f.upscaled_width as u32,
        height: f.frame_height as u32,
        format: format(f),
        color,
        planes,
    })
    .with_metadata(m)
}

fn pack<R: Rows>(src: &R, w: usize, h: usize, bytes: usize) -> rpv_core::Plane {
    let mut data = vec![0u8; w * h * bytes];
    for row in 0..h {
        let line = &src.row(row)[..w];
        let out = &mut data[row * w * bytes..(row + 1) * w * bytes];
        if bytes == 1 {
            crate::simd::pack_u16_to_u8(line, out);
        } else {
            crate::simd::pack_u16_le(line, out);
        }
    }
    rpv_core::Plane {
        stride: w * bytes,
        data,
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // Workers only wait on older frames, which finish or fail, so
        // joining never blocks forever.
        while let Some(job) = self.jobs.pop_front() {
            let _ = job.handle.join();
        }
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        let queued = self.out.len();
        match self.send_packet(pkt) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.out.truncate(queued);
                self.reset();
                Err(e)
            }
        }
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        if self.out.is_empty() {
            if let Err(e) = self.join_jobs(false).and_then(|()| self.collect(false)) {
                self.reset();
                return Err(e);
            }
        }
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn av1sw_propagates_hdr_chroma_and_honors_missing_color_description_flag() {
        let mut c = rpv_av1::data::color();
        c.color_primaries = 9;
        c.transfer_characteristics = 16;
        c.matrix_coefficients = 9;
        c.chroma_sample_position = 2;
        c.flags.set_color_description_present_flag(0);
        c.flags.set_color_range(0);
        let hdr = rpv_core::hdr::HdrState {
            light: Some(rpv_core::video_metadata::ContentLight {
                max_cll: Some(1000),
                max_fall: Some(400),
            }),
            ..Default::default()
        };
        let (color, m) = av1_color_metadata(
            c.flags.color_description_present_flag() != 0,
            c.matrix_coefficients as u8,
            c.color_primaries as u8,
            c.transfer_characteristics as u8,
            c.flags.color_range() != 0,
            c.chroma_sample_position,
            10,
            hdr,
        );
        assert_eq!((color.matrix, color.primaries, color.transfer), (2, 2, 2));
        assert!(!m.decoded.presence.matrix);
        assert!(!m.decoded.presence.primaries);
        assert!(!m.decoded.presence.transfer);
        assert!(!m.decoded.presence.range);
        assert_eq!(
            m.decoded.color.value.chroma_location,
            Some(rpv_core::video_metadata::ChromaLocation::TopLeft)
        );
        assert_eq!(m.decoded.light.unwrap().value.max_cll, Some(1000));
    }

    #[test]
    fn av1_pool_reuse_ignores_poisoned_0xdead_buffers() {
        let raw = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ivf"),
        )
        .unwrap();
        assert_eq!(&raw[0..4], b"DKIF");
        let w = u16::from_le_bytes([raw[12], raw[13]]) as u32;
        let h = u16::from_le_bytes([raw[14], raw[15]]) as u32;
        let mut packets = Vec::new();
        let mut pos = 32usize;
        while pos + 12 <= raw.len() {
            let sz = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
            let pts = u64::from_le_bytes(raw[pos + 4..pos + 12].try_into().unwrap()) as i64;
            pos += 12;
            packets.push(Packet {
                stream: 0,
                pts: Some(pts),
                dts: Some(pts),
                duration: Some(1),
                keyframe: packets.is_empty(),
                data: raw[pos..pos + sz].to_vec(),
            });
            pos += sz;
        }
        let info = StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: rpv_core::Codec::Av1,
            time_base: rpv_core::Rational { num: 1, den: 25 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: w,
            height: h,
            sample_rate: 0,
            channels: 0,
        };
        let decode_all = |dec: &mut Decoder| -> Vec<Vec<Vec<u8>>> {
            let mut frames = Vec::new();
            for p in &packets {
                dec.send(p).unwrap();
                while let Some(f) = dec.receive().unwrap() {
                    frames.push(f.planes.iter().map(|pl| pl.data.clone()).collect());
                }
            }
            dec.drain().unwrap();
            while let Some(f) = dec.receive().unwrap() {
                frames.push(f.planes.iter().map(|pl| pl.data.clone()).collect());
            }
            frames
        };

        let mut fresh = Decoder::new(&info).unwrap();
        let expected = decode_all(&mut fresh);

        let mut pooled = Decoder::new(&info).unwrap();
        // Run once to populate the internal pool, then reset and poison every buffer.
        assert_eq!(decode_all(&mut pooled), expected);
        pooled.flush();
        {
            let mut g = pooled.av1_pool.lock().unwrap();
            for fd in &mut g.fds {
                for p in &mut fd.cur {
                    p.data.fill(0xDEAD);
                }
                fd.inter_tx_sizes.fill(0x7F);
                fd.tx_types.fill(0x7F);
                for l in &mut fd.lf_tx_sizes {
                    l.fill(0x7F);
                }
                fd.cdef_idx.fill(77);
                fd.quant.fill(0xDEAD);
                fd.dequant.fill(0xDEAD);
                fd.residual_buf.fill(0xDEAD);
                fd.color_map_y.fill(0x7F);
                fd.color_map_uv.fill(0x7F);
                for l in &mut fd.lr {
                    l.kind.fill(0x7F);
                    l.sgr_set.fill(0x7F);
                }
            }
            for planes in &mut g.plane_sets {
                for p in planes {
                    p.data.fill(0xDEAD);
                }
            }
            for s in &mut g.scratches {
                s.poison();
            }
        }
        assert_eq!(decode_all(&mut pooled), expected);
    }

    #[test]
    fn av1_seek_target_skips_superseded_and_matches_exact_frames() {
        let raw = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ivf"),
        )
        .unwrap();
        let w = u16::from_le_bytes([raw[12], raw[13]]) as u32;
        let h = u16::from_le_bytes([raw[14], raw[15]]) as u32;
        let mut packets = Vec::new();
        let mut pos = 32usize;
        while pos + 12 <= raw.len() {
            let sz = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
            let pts = u64::from_le_bytes(raw[pos + 4..pos + 12].try_into().unwrap()) as i64;
            pos += 12;
            packets.push(Packet {
                stream: 0,
                pts: Some(pts),
                dts: Some(pts),
                duration: Some(1),
                keyframe: packets.is_empty(),
                data: raw[pos..pos + sz].to_vec(),
            });
            pos += sz;
        }
        let info = StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: rpv_core::Codec::Av1,
            time_base: rpv_core::Rational { num: 1, den: 25 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: w,
            height: h,
            sample_rate: 0,
            channels: 0,
        };
        let mut base = Decoder::new(&info).unwrap();
        for p in &packets {
            base.send(p).unwrap();
        }
        base.drain().unwrap();
        let mut all = Vec::new();
        while let Some(f) = base.receive().unwrap() {
            all.push((
                f.pts,
                f.planes.into_iter().map(|pl| pl.data).collect::<Vec<_>>(),
            ));
        }
        assert!(all.len() >= 3);
        let target = all[2].0;

        for threads in [1usize, 4] {
            let mut dec = Decoder::new(&info).unwrap();
            dec.set_threads(threads);
            dec.set_seek_target(Some(target));
            for p in &packets {
                dec.send(p).unwrap();
            }
            dec.drain().unwrap();
            let mut got = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                got.push((
                    f.pts,
                    f.planes.into_iter().map(|pl| pl.data).collect::<Vec<_>>(),
                ));
            }
            assert_eq!(got[0], all[0], "preview threads={threads}");
            assert_eq!(got[1], all[2], "target threads={threads}");
            assert_eq!(got.len(), all.len() - 1);

            dec.flush();
            dec.set_seek_target(Some(all.last().unwrap().0 + 10));
            for p in &packets {
                dec.send(p).unwrap();
            }
            dec.drain().unwrap();
            let mut tail = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                tail.push((
                    f.pts,
                    f.planes.into_iter().map(|pl| pl.data).collect::<Vec<_>>(),
                ));
            }
            assert_eq!(tail, vec![all[0].clone(), all.last().unwrap().clone()]);
        }
    }
}
