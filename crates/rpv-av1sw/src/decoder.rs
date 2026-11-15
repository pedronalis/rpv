//! Frame-level decoding: reference slots, CDF contexts, tiles, post filters
//! and output (sections 7.4, 7.18, 7.20 and 7.21).
use crate::cdf::Cdfs;
use crate::decode::Fd;
use crate::frame::{ChunkedPlane, RefFrame, Rows};
use crate::inter::Refs;
use crate::recon::RowOps;
use rpv_av1::{Event, Parser, Picture};
use rpv_core::{
    ColorInfo, Error, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame,
    VideoFrameParts,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// Largest picture dimension accepted before any allocation.
const MAX_DIM: u32 = 16384;
/// Largest picture area accepted before any allocation (8K plus margin).
const MAX_AREA: u64 = 8192 * 4352;

/// A shown frame waiting for its reconstruction to finish.
struct Pending {
    frame: Arc<RefFrame>,
    pts: i64,
    seq: rpv_av1::Params,
}

/// A frame reconstructed on its own thread.
struct Job {
    handle: std::thread::JoinHandle<Result<()>>,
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

fn reconstruct(mut fd: Fd, ops: Vec<RowOps>, refs: Refs, frame: &RefFrame) -> Result<()> {
    let mut guard = FailGuard(frame, false);
    fd.reconstruct_frame(&ops, &refs, frame)?;
    guard.1 = true;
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
        })
    }

    /// Worker threads: 1 decodes each frame completely inside `send`; with
    /// more, the tile pass stays on the caller's thread and up to `threads`
    /// frames are reconstructed concurrently, each waiting on the published
    /// rows of its references. 0 selects the available parallelism. The
    /// output is identical for every count.
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = if threads == 0 {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        } else {
            threads
        };
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Joins the oldest reconstruction job, surfacing its error or panic.
    fn join_oldest(&mut self) -> Result<()> {
        let Some(job) = self.jobs.pop_front() else {
            return Ok(());
        };
        match job.handle.join() {
            Ok(r) => r,
            Err(panic) => std::panic::resume_unwind(panic),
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
            // MC_IDENTITY is matrix_coefficients 0.
            let grained = (p.frame.header.data.flags.apply_grain() != 0).then(|| {
                crate::grain::apply(&p.frame, p.seq.color.matrix_coefficients as u32 == 0)
            });
            let video = match &grained {
                Some(planes) => to_video(&p.frame, planes, p.pts, &p.seq),
                None => to_video(&p.frame, &p.frame.planes, p.pts, &p.seq),
            };
            self.out.push_back(video);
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
        let mut fd = Fd::new(h.clone(), seq.clone())?;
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
                for r in 0..fd.mi_rows {
                    for col in 0..fd.mi_cols {
                        fd.prev_segment_ids[r * fd.mi_stride + col] =
                            prev.segment_ids[r * fd.mi_cols + col];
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
        if pic.offsets.len() != cols * rows || pic.sizes.len() != cols * rows {
            return Err(Error::Invalid("AV1 tile count mismatch".into()));
        }
        let update_id = h.tiles.data.context_update_tile_id as usize;
        let mut saved = None;
        for tile in 0..cols * rows {
            let start = pic.offsets[tile] as usize;
            let end = start + pic.sizes[tile] as usize;
            let data = pic
                .bitstream
                .get(start..end)
                .ok_or_else(|| Error::Invalid("AV1 tile outside bitstream".into()))?;
            fd.cdf = frame_cdf.clone();
            fd.decode_tile(data, tile / cols, tile % cols, &refs)?;
            if tile == update_id {
                saved = Some(std::mem::replace(&mut fd.cdf, Cdfs::new(0)));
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
            return reconstruct(fd, ops, refs, &frame);
        }
        while self.jobs.len() >= self.threads {
            self.join_oldest()?;
        }
        let handle = std::thread::Builder::new()
            .name("rpv-av1sw".into())
            .spawn(move || reconstruct(fd, ops, refs, &frame))
            .map_err(|e| Error::Invalid(format!("AV1 worker thread: {e}")))?;
        self.jobs.push_back(Job { handle });
        Ok(())
    }

    fn output(&mut self, slot: u8, pts: i64) -> Result<()> {
        let frame = self.frames[slot as usize]
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 output of an empty slot".into()))?;
        let seq = self
            .seq
            .clone()
            .ok_or_else(|| Error::Invalid("AV1 output before sequence header".into()))?;
        self.pending.push_back(Pending { frame, pts, seq });
        Ok(())
    }

    /// Drains the delayed presentation at end of stream; `flush` is reserved
    /// for seek and reset.
    pub fn drain(&mut self) -> Result<()> {
        for event in self.parser.flush() {
            if let Event::Output { slot, pts, .. } = event {
                self.output(slot, pts)?;
            }
        }
        self.collect(true)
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
                Event::Output { slot, pts, .. } => self.output(slot, pts)?,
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

fn to_video<R: Rows>(
    f: &RefFrame,
    src_planes: &[R; 3],
    pts: i64,
    seq: &rpv_av1::sequence::Sequence,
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
    let color = ColorInfo {
        matrix: c.matrix_coefficients as u8,
        primaries: c.color_primaries as u8,
        transfer: c.transfer_characteristics as u8,
        full_range: c.flags.color_range() != 0,
    };
    VideoFrame::new(VideoFrameParts {
        pts,
        width: f.upscaled_width as u32,
        height: f.frame_height as u32,
        format: format(f),
        color,
        planes,
    })
    .with_metadata({
        let mut m = rpv_core::VideoMetadata::decoded(color, f.bit_depth);
        m.quantizer = f.header.quantizer(f.bit_depth);
        m.stream_grain = f.header.data.flags.apply_grain() != 0;
        m.decoded.color.origin = rpv_core::video_metadata::Origin::Bitstream;
        m
    })
}

fn pack<R: Rows>(src: &R, w: usize, h: usize, bytes: usize) -> rpv_core::Plane {
    let mut data = vec![0u8; w * h * bytes];
    for row in 0..h {
        let line = &src.row(row)[..w];
        let out = &mut data[row * w * bytes..(row + 1) * w * bytes];
        if bytes == 1 {
            for (d, &s) in out.iter_mut().zip(line) {
                *d = s as u8;
            }
        } else {
            for (d, &s) in out.as_chunks_mut::<2>().0.iter_mut().zip(line) {
                d.copy_from_slice(&s.to_le_bytes());
            }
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
