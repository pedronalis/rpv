#![deny(unsafe_code)]
//! Software HEVC decoder for Main, Main 10 and RExt streams.

/// Reads a debug environment variable once per process. The tracing checks
/// sit inside per-coding-unit hot paths, and a live `std::env` lookup takes
/// the process-wide environment lock on every call.
macro_rules! debug_flag {
    ($name:literal) => {{
        static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *FLAG.get_or_init(|| std::env::var_os($name).is_some())
    }};
}

mod cabac;
mod decode;
mod filter;
mod intra;
mod simd;
mod transform;
pub use decode::{Frame, Plane};

use rpv_core::{Codec, ColorInfo, Error, Packet, PixelFormat, Result, StreamInfo, VideoDecoder};
use rpv_hevc::syntax::{Pps, Sps};
use rpv_hevc::{Event, Params, Parser, Picture};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, mpsc};

/// How many pictures are decoded together before their events are applied to
/// the DPB. Pictures are independent once their references are reconstructed,
/// so a batch exposes frame-level parallelism while keeping the number of
/// decoded frames that wait for their `Output`/`Free` events bounded.
const PICTURE_BATCH: usize = 32;
/// Default bytes of decoded output the queue holds, and of u16
/// reconstruction planes one batch retains.
const BUDGET: usize = 64 * 1024 * 1024;
/// Largest single picture (reconstruction or output) this decoder accepts;
/// above it a stream is Unsupported whatever the configured budget.
const CAPACITY: usize = 64 * 1024 * 1024;

#[derive(Clone)]
pub struct Decoder {
    parser: Parser,
    params: Option<Params>,
    store: BTreeMap<u8, decode::Stored>,
    ready: VecDeque<Arc<rpv_core::VideoFrame>>,
    colors: BTreeMap<u8, (ColorInfo, rpv_core::VideoMetadata)>,
    threads: usize,
    budget: usize,
    pool: Arc<Mutex<Option<rpv_core::pool::WorkerPool>>>,
    frame_pool: Arc<Mutex<decode::FramePool>>,
    seek_target: Option<i64>,
    shown: bool,
    held: Option<Pending>,
}

impl Decoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        let threads = std::env::var("RPV_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
            })
            .min(8);
        Self::with_threads(info, threads)
    }

    /// Decode pictures with at most `threads` worker threads. Every picture is
    /// reconstructed independently from already decoded references, so the
    /// output is bit-identical for any thread count.
    pub fn with_threads(info: &StreamInfo, threads: usize) -> Result<Self> {
        if info.codec != Codec::Hevc {
            return Err(Error::Unsupported("rpv-hevcsw needs HEVC".into()));
        }
        Ok(Self {
            parser: Parser::new(info)?,
            params: None,
            store: BTreeMap::new(),
            ready: VecDeque::new(),
            colors: BTreeMap::new(),
            threads: threads.clamp(1, 8),
            budget: BUDGET,
            pool: Arc::new(Mutex::new(None)),
            frame_pool: Arc::new(Mutex::new(decode::FramePool::default())),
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
            let _ = self.queue_frame(held.convert());
        }
    }

    fn filter_pending<I>(&mut self, items: I) -> Vec<Pending>
    where
        I: IntoIterator<Item = Pending>,
    {
        let mut out = Vec::new();
        for item in items {
            let Some(target) = self.seek_target else {
                if let Some(held) = self.held.take() {
                    out.push(held);
                }
                self.shown = true;
                out.push(item);
                continue;
            };
            if !self.shown {
                self.shown = true;
                out.push(item);
            } else if item.pts < target {
                self.held = Some(item);
            } else {
                if item.pts > target
                    && let Some(held) = self.held.take()
                {
                    out.push(held);
                } else {
                    self.held = None;
                }
                out.push(item);
            }
        }
        out
    }

    /// Updates the worker count (1..=8), resizing the persistent pool when already created.
    pub fn set_threads(&mut self, threads: usize) -> Result<()> {
        let target = threads.clamp(1, 8);
        self.threads = target;
        let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if target <= 1 {
            *guard = None;
        } else if let Some(pool) = guard.as_mut() {
            pool.resize(target).map_err(Error::Io)?;
        }
        Ok(())
    }

    /// Raises (or lowers) the bytes the output queue and one parallel batch
    /// may hold, from the 64 MiB default; at least 64 MiB is kept. Larger
    /// budgets let `send_batch` decode more pictures between barriers. The
    /// largest single picture stays 64 MiB.
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes.max(BUDGET);
    }

    pub fn drain(&mut self) -> Result<()> {
        let mut next = self.clone();
        let events = next.parser.flush();
        next.handle(events)?;
        if let Some(held) = next.held.take() {
            next.queue_frame(held.convert())?;
        }
        let mut old = std::mem::replace(self, next);
        old.recycle_store();
        Ok(())
    }

    fn recycle_store(&mut self) {
        if self.store.is_empty() {
            return;
        }
        let mut fp = self.frame_pool.lock().unwrap_or_else(|e| e.into_inner());
        for (_, stored) in std::mem::take(&mut self.store) {
            if let Ok(frame) = Arc::try_unwrap(stored.frame) {
                fp.put_frame(frame);
            }
        }
    }

    fn queue_frame(&mut self, frame: rpv_core::VideoFrame) -> Result<()> {
        let bytes: usize = frame.planes.iter().map(|p| p.data.len()).sum();
        let queued: usize = self
            .ready
            .iter()
            .flat_map(|f| &f.planes)
            .map(|p| p.data.len())
            .sum();
        if bytes > CAPACITY {
            // One picture alone can never fit: a capacity limit, not corruption.
            return Err(Error::Unsupported(
                "HEVC picture exceeds software output capacity".into(),
            ));
        }
        if self.ready.len() >= 64 || queued.saturating_add(bytes) > self.budget {
            return Err(Error::Invalid("HEVC software output queue limit".into()));
        }
        self.ready.push_back(Arc::new(frame));
        Ok(())
    }

    fn handle(&mut self, events: Vec<Event>) -> Result<()> {
        // A batch closes before the picture that would exceed either the
        // picture count or the retained-plane budget, so a sequence of
        // pictures that individually fit is never rejected for being sent
        // together.
        let mut batch = Vec::new();
        let mut pictures = 0usize;
        let mut bytes = 0u64;
        let mut sps = self.params.as_ref().map(|p| p.sps.clone());
        for event in events {
            match &event {
                Event::Params(p) => sps = Some(p.sps.clone()),
                Event::Decode(_) => {
                    let need = sps.as_deref().and_then(retained_bytes).unwrap_or(0);
                    if pictures > 0
                        && (pictures == PICTURE_BATCH
                            || bytes.saturating_add(need) > self.budget as u64)
                    {
                        self.handle_batch(std::mem::take(&mut batch))?;
                        pictures = 0;
                        bytes = 0;
                    }
                    pictures += 1;
                    bytes = bytes.saturating_add(need);
                }
                _ => {}
            }
            batch.push(event);
        }
        if !batch.is_empty() {
            self.handle_batch(batch)?;
        }
        Ok(())
    }

    /// Decodes several access units as one transaction, so pictures that do
    /// not depend on each other are reconstructed in parallel. Either every
    /// packet is applied or none is.
    pub fn send_batch(&mut self, packets: &[Packet]) -> Result<()> {
        let mut next = self.clone();
        let mut events = Vec::new();
        for pkt in packets {
            if pkt.data.len() > 64 * 1024 * 1024 {
                return Err(Error::Invalid("HEVC input exceeds limit".into()));
            }
            events.extend(next.parser.push(pkt)?);
        }
        next.handle(events)?;
        let mut old = std::mem::replace(self, next);
        old.recycle_store();
        Ok(())
    }

    fn handle_batch(&mut self, events: Vec<Event>) -> Result<()> {
        if self.threads == 1 {
            return self.handle_sequential(events);
        }
        let mut jobs: Vec<Job> = Vec::new();
        let mut meta: Vec<JobMeta> = Vec::new();
        let mut actions: Vec<Action> = Vec::new();
        let mut slot_job: BTreeMap<u8, usize> = BTreeMap::new();
        for event in events {
            match event {
                Event::Params(p) => {
                    self.params = Some(prepare_params(p));
                }
                Event::Decode(picture) => {
                    let params = self
                        .params
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("HEVC picture before parameters".into()))?;
                    let sps = params.sps.clone();
                    let pps = params.pps.clone();
                    let crop = crop_of(&sps);
                    let mut deps = Vec::new();
                    let mut ref_jobs = Vec::new();
                    for &(slot, _) in &picture.references {
                        if let Some(&id) = slot_job.get(&slot) {
                            deps.push(id);
                            ref_jobs.push((slot, id));
                        }
                    }
                    let refs_long = picture
                        .references
                        .iter()
                        .map(|&(slot, info)| (slot, info.flags.used_for_long_term_reference() != 0))
                        .collect();
                    let id = jobs.len();
                    slot_job.insert(picture.slot, id);
                    meta.push(JobMeta {
                        slot: picture.slot,
                        crop,
                        refs_long,
                        color: color_of(&sps),
                        metadata: picture_metadata(&sps, &pps, &picture),
                    });
                    jobs.push(Job {
                        picture,
                        sps,
                        pps,
                        deps,
                        ref_jobs,
                        crop,
                    });
                    actions.push(Action::Insert(id));
                }
                Event::Output { slot, pts } => {
                    let sps = self
                        .params
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("HEVC output before parameters".into()))?
                        .sps
                        .clone();
                    actions.push(Action::Output { slot, pts, sps });
                }
                Event::Free { slot } => actions.push(Action::Free(slot)),
            }
        }
        let completed = self.run_jobs(jobs, CAPACITY, self.budget)?;
        let mut outputs = Vec::new();
        let mut freed_frames = Vec::new();
        for action in actions {
            match action {
                Action::Insert(id) => {
                    for &(ref_slot, long) in &meta[id].refs_long {
                        if let Some(stored) = self.store.get_mut(&ref_slot) {
                            stored.long = long;
                        }
                    }
                    let Some(frame) = completed.get(&id) else {
                        return Err(Error::Invalid("HEVC picture was not decoded".into()));
                    };
                    self.colors
                        .insert(meta[id].slot, (meta[id].color, meta[id].metadata));
                    self.store.insert(
                        meta[id].slot,
                        decode::Stored {
                            frame: frame.clone(),
                            long: false,
                            crop: meta[id].crop,
                        },
                    );
                }
                Action::Output { slot, pts, sps } => {
                    let Some(stored) = self.store.get(&slot) else {
                        continue;
                    };
                    outputs.push(Pending {
                        frame: stored.frame.clone(),
                        sps,
                        crop: stored.crop,
                        pts,
                        color: self.colors.get(&slot).copied(),
                    });
                }
                Action::Free(slot) => {
                    if let Some(stored) = self.store.remove(&slot) {
                        freed_frames.push(stored.frame);
                    }
                    self.colors.remove(&slot);
                }
            }
        }
        drop(completed);
        // Output conversion is independent per picture: spread it over the
        // persistent workers instead of spawning new threads after each batch.
        let outputs = self.filter_pending(outputs);
        for out in convert_outputs(outputs, self.threads, &self.pool)? {
            self.queue_frame(out)?;
        }
        if !freed_frames.is_empty() {
            let mut fp = self.frame_pool.lock().unwrap_or_else(|e| e.into_inner());
            for arc in freed_frames {
                if let Ok(frame) = Arc::try_unwrap(arc) {
                    fp.put_frame(frame);
                }
            }
        }
        Ok(())
    }

    fn handle_sequential(&mut self, events: Vec<Event>) -> Result<()> {
        for event in events {
            match event {
                Event::Params(p) => {
                    self.params = Some(prepare_params(p));
                }
                Event::Decode(picture) => {
                    let params = self
                        .params
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("HEVC picture before parameters".into()))?;
                    let sps = params.sps.clone();
                    let pps = params.pps.clone();
                    let crop = crop_of(&sps);
                    let refs =
                        decode::build_references(&picture, |slot| self.store.get(&slot).cloned());
                    let frame = decode_picture(&sps, &pps, &picture, refs, Some(&self.frame_pool))?;
                    for &(ref_slot, info) in &picture.references {
                        if let Some(stored) = self.store.get_mut(&ref_slot) {
                            stored.long = info.flags.used_for_long_term_reference() != 0;
                        }
                    }
                    self.colors.insert(
                        picture.slot,
                        (color_of(&sps), picture_metadata(&sps, &pps, &picture)),
                    );
                    self.store.insert(
                        picture.slot,
                        decode::Stored {
                            frame: Arc::new(frame),
                            long: false,
                            crop,
                        },
                    );
                }
                Event::Output { slot, pts } => {
                    let Some(stored) = self.store.get(&slot) else {
                        continue;
                    };
                    let sps = self.params.as_ref().unwrap().sps.clone();
                    let pending = Pending {
                        frame: stored.frame.clone(),
                        sps,
                        crop: stored.crop,
                        pts,
                        color: self.colors.get(&slot).copied(),
                    };
                    for item in self.filter_pending(std::iter::once(pending)) {
                        self.queue_frame(item.convert())?;
                    }
                }
                Event::Free { slot } => {
                    if let Some(stored) = self.store.remove(&slot)
                        && let Ok(frame) = Arc::try_unwrap(stored.frame)
                    {
                        self.frame_pool
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .put_frame(frame);
                    }
                    self.colors.remove(&slot);
                }
            }
        }
        Ok(())
    }

    /// Decode every job, honouring reference dependencies. Runs at most
    /// `self.threads` pictures concurrently and returns their frames.
    fn run_jobs(
        &self,
        jobs: Vec<Job>,
        picture_limit: usize,
        byte_limit: usize,
    ) -> Result<BTreeMap<usize, Arc<decode::Frame>>> {
        let mut retained = 0u64;
        for job in &jobs {
            let bytes = retained_bytes(&job.sps);
            if bytes.is_none_or(|v| v > picture_limit.min(byte_limit) as u64) {
                // One picture alone can never fit: a capacity limit, not corruption.
                return Err(Error::Unsupported(
                    "HEVC picture exceeds software reconstruction capacity".into(),
                ));
            }
            retained = bytes
                .and_then(|v| retained.checked_add(v))
                .ok_or_else(|| Error::Invalid("HEVC batch dimensions overflow".into()))?;
            if retained > byte_limit as u64 {
                return Err(Error::Invalid(
                    "HEVC reconstructed batch exceeds limit".into(),
                ));
            }
        }
        let total = jobs.len();
        let mut dep_count: Vec<usize> = jobs.iter().map(|j| j.deps.len()).collect();
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); total];
        for (id, job) in jobs.iter().enumerate() {
            for &dep in &job.deps {
                dependents[dep].push(id);
            }
        }
        // Longest chain of in-batch dependents below each picture. Starting
        // the longest chain first keeps reference pictures moving while the
        // pictures nobody waits for fill the remaining workers.
        let mut height = vec![1usize; total];
        for id in (0..total).rev() {
            for &child in &dependents[id] {
                height[id] = height[id].max(height[child] + 1);
            }
        }
        let mut ready: Vec<usize> = (0..total).filter(|&id| dep_count[id] == 0).collect();
        let mut jobs: Vec<Option<Job>> = jobs.into_iter().map(Some).collect();
        let mut completed: BTreeMap<usize, Arc<decode::Frame>> = BTreeMap::new();
        let (tx, rx) = mpsc::channel();
        let workers = self.threads.min(total.max(1));
        let mut pool_guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        match pool_guard.as_mut() {
            Some(pool) if pool.len() < workers => pool.resize(workers).map_err(Error::Io)?,
            Some(_) => {}
            None => {
                *pool_guard = Some(
                    rpv_core::pool::WorkerPool::new("hevcsw", self.threads.clamp(1, 8))
                        .map_err(Error::Io)?,
                );
            }
        }
        let pool = pool_guard.as_ref().unwrap();
        let mut running = 0usize;
        let mut finished = 0usize;
        let mut failure: Option<Error> = None;
        while finished < total {
            if running == 0 && ready.len() == 1 && self.threads > 1 {
                let id = ready.pop().unwrap();
                if let Some(job) = jobs[id].take() {
                    let refs = build_refs(
                        &job.picture,
                        &job.ref_jobs,
                        job.crop,
                        &completed,
                        &self.store,
                    );
                    let intra_threads = pool.len().min(self.threads.clamp(1, 8));
                    let result = decode_picture_with_pool(
                        &job.sps,
                        &job.pps,
                        &job.picture,
                        refs,
                        Some(&self.frame_pool),
                        (intra_threads > 1).then_some((pool, intra_threads)),
                    );
                    finished += 1;
                    match result {
                        Ok(frame) => {
                            completed.insert(id, Arc::new(frame));
                            for &child in &dependents[id] {
                                dep_count[child] -= 1;
                                if dep_count[child] == 0 {
                                    ready.push(child);
                                }
                            }
                            continue;
                        }
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
            }
            while running < workers {
                let Some(at) = (0..ready.len())
                    .max_by_key(|&i| (height[ready[i]], std::cmp::Reverse(ready[i])))
                else {
                    break;
                };
                let id = ready.swap_remove(at);
                let Some(job) = jobs[id].take() else { continue };
                let refs = build_refs(
                    &job.picture,
                    &job.ref_jobs,
                    job.crop,
                    &completed,
                    &self.store,
                );
                let tx = tx.clone();
                let frame_pool = self.frame_pool.clone();
                let _ = pool.submit(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        decode_picture(&job.sps, &job.pps, &job.picture, refs, Some(&frame_pool))
                    }));
                    let mapped = match result {
                        Ok(r) => r,
                        Err(_) => Err(Error::Invalid("HEVC worker panicked".into())),
                    };
                    let _ = tx.send((id, mapped));
                });
                running += 1;
            }
            if running == 0 {
                break;
            }
            let Some((id, result)) = rx.recv().ok() else {
                break;
            };
            running -= 1;
            finished += 1;
            match result {
                Ok(frame) => {
                    completed.insert(id, Arc::new(frame));
                    for &child in &dependents[id] {
                        dep_count[child] -= 1;
                        if dep_count[child] == 0 {
                            ready.push(child);
                        }
                    }
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // Drain every submitted worker before returning so no job outlives the batch.
        while running > 0 {
            let _ = rx.recv();
            running -= 1;
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if finished < total {
            return Err(Error::Invalid("HEVC picture dependencies stalled".into()));
        }
        Ok(completed)
    }
}

/// A picture whose output conversion was deferred until its batch finished.
#[derive(Clone)]
struct Pending {
    frame: Arc<decode::Frame>,
    sps: Arc<Sps>,
    crop: decode::Crop,
    pts: i64,
    color: Option<(ColorInfo, rpv_core::VideoMetadata)>,
}

impl Pending {
    fn convert(&self) -> rpv_core::VideoFrame {
        let mut out = frame_from(&self.frame, &self.sps, self.crop);
        out.pts = self.pts;
        if let Some(color) = self.color {
            out.color = color.0;
            out = out.with_metadata(color.1);
        }
        out
    }
}

/// Converts deferred outputs in their original order on the persistent pool.
fn convert_outputs(
    outputs: Vec<Pending>,
    threads: usize,
    pool_slot: &Arc<Mutex<Option<rpv_core::pool::WorkerPool>>>,
) -> Result<Vec<rpv_core::VideoFrame>> {
    if threads <= 1 || outputs.len() <= 1 {
        return Ok(outputs.iter().map(Pending::convert).collect());
    }
    let workers = threads.min(outputs.len());
    let mut guard = pool_slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none()
        && let Ok(pool) = rpv_core::pool::WorkerPool::new("hevcsw", threads.clamp(1, 8))
    {
        *guard = Some(pool);
    }
    let Some(pool) = guard.as_ref() else {
        return Ok(outputs.iter().map(Pending::convert).collect());
    };
    let per = outputs.len().div_ceil(workers);
    let mut handles = Vec::new();
    let mut iter = outputs.into_iter();
    loop {
        let chunk: Vec<Pending> = iter.by_ref().take(per).collect();
        if chunk.is_empty() {
            break;
        }
        handles.push(pool.submit(move || chunk.iter().map(Pending::convert).collect::<Vec<_>>()));
    }
    let mut frames = Vec::new();
    for handle in handles {
        let part = handle.join().map_err(Error::Invalid)?;
        frames.extend(part);
    }
    Ok(frames)
}

/// Bytes of the u16 reconstruction planes one picture of `sps` retains.
fn retained_bytes(sps: &Sps) -> Option<u64> {
    let w = u64::from(sps.data.pic_width_in_luma_samples);
    let h = u64::from(sps.data.pic_height_in_luma_samples);
    let (sx, sy) = match sps.chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    w.checked_mul(h).and_then(|y| {
        w.div_ceil(sx)
            .checked_mul(h.div_ceil(sy))
            .and_then(|c| c.checked_mul(2)?.checked_add(y)?.checked_mul(2))
    })
}

struct Job {
    picture: Picture,
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    deps: Vec<usize>,
    /// Reference slot to the batch job that decoded it, so the frame is taken
    /// from the batch instead of the (not yet updated) DPB store.
    ref_jobs: Vec<(u8, usize)>,
    crop: decode::Crop,
}

struct JobMeta {
    metadata: rpv_core::VideoMetadata,
    slot: u8,
    crop: decode::Crop,
    refs_long: Vec<(u8, bool)>,
    color: ColorInfo,
}

enum Action {
    Insert(usize),
    Output { slot: u8, pts: i64, sps: Arc<Sps> },
    Free(u8),
}

fn build_refs(
    picture: &Picture,
    ref_jobs: &[(u8, usize)],
    crop: decode::Crop,
    completed: &BTreeMap<usize, Arc<decode::Frame>>,
    store: &BTreeMap<u8, decode::Stored>,
) -> decode::PictureRefs {
    decode::build_references(picture, |slot| {
        if let Some(&(_, id)) = ref_jobs.iter().find(|(s, _)| *s == slot) {
            return completed.get(&id).map(|frame| decode::Stored {
                frame: frame.clone(),
                long: false,
                crop,
            });
        }
        store.get(&slot).cloned()
    })
}

fn prepare_params(mut p: Params) -> Params {
    let sps = Arc::make_mut(&mut p.sps);
    let pps = Arc::make_mut(&mut p.pps);
    for lists in std::iter::once(&mut sps.scaling).chain(pps.scaling.iter_mut()) {
        for list in &mut lists.ScalingList4x4 {
            *list = raster(*list, 4);
        }
        for list in lists
            .ScalingList8x8
            .iter_mut()
            .chain(lists.ScalingList16x16.iter_mut())
            .chain(lists.ScalingList32x32.iter_mut())
        {
            *list = raster(*list, 8);
        }
    }

    log_params(&p);
    p
}

fn raster<const N: usize>(input: [u8; N], n: usize) -> [u8; N] {
    let mut output = [0; N];
    let mut index = 0;
    for sum in 0..2 * n - 1 {
        for x in 0..=sum.min(n - 1) {
            let y = sum - x;
            if y < n {
                output[y * n + x] = input[index];
                index += 1;
            }
        }
    }
    output
}

fn log_params(p: &Params) {
    if debug_flag!("RPV_HVCTRACE") {
        eprintln!(
            "PPS useDQP={} dqp={} usets={} maxts={} tq={} cip={}",
            p.pps.data.flags.cu_qp_delta_enabled_flag(),
            p.pps.data.diff_cu_qp_delta_depth,
            p.pps.data.flags.transform_skip_enabled_flag(),
            p.pps.data.log2_max_transform_skip_block_size_minus2,
            p.pps.data.flags.transquant_bypass_enabled_flag(),
            p.pps.data.flags.constrained_intra_pred_flag()
        );
    }
}

fn decode_picture(
    sps: &Arc<Sps>,
    pps: &Arc<Pps>,
    picture: &Picture,
    refs: decode::PictureRefs,
    frame_pool: Option<&Arc<Mutex<decode::FramePool>>>,
) -> Result<decode::Frame> {
    decode_picture_with_pool(sps, pps, picture, refs, frame_pool, None)
}

fn decode_picture_with_pool(
    sps: &Arc<Sps>,
    pps: &Arc<Pps>,
    picture: &Picture,
    refs: decode::PictureRefs,
    frame_pool: Option<&Arc<Mutex<decode::FramePool>>>,
    intra_pool: Option<(&rpv_core::pool::WorkerPool, usize)>,
) -> Result<decode::Frame> {
    let (frame, work) = match frame_pool {
        Some(pool) => pool.lock().unwrap_or_else(|e| e.into_inner()).take(),
        None => (decode::Frame::new(0, 0, 1, 8), decode::Workspace::default()),
    };
    let mut dec =
        decode::PictureDecoder::with_workspace(Arc::clone(sps), Arc::clone(pps), frame, work)?;
    dec.begin_picture(picture.header.PicOrderCntVal, picture.header.PicOrderCntVal);
    dec.set_references(refs);
    let bytes = &picture.bitstream;
    let mut previous: Option<rpv_hevc::slice::Slice> = None;
    for (i, &offset) in picture.offsets.iter().enumerate() {
        let start = offset as usize + 3;
        let end = picture
            .offsets
            .get(i + 1)
            .map(|&v| v as usize)
            .unwrap_or(bytes.len());
        if start >= end || start >= bytes.len() {
            return Err(Error::Invalid("HEVC slice offset".into()));
        }
        let nal = &bytes[start..end.min(bytes.len())];
        let mut slice = rpv_hevc::slice::parse(nal, sps, pps)?;
        rpv_hevc::slice::unescape_entry_points(&mut slice, nal)?;
        if slice.dependent {
            let inherited = previous.as_ref().ok_or_else(|| {
                Error::Invalid("HEVC dependent slice without independent slice".into())
            })?;
            let (address, entry_points, header_bits) =
                (slice.address, slice.entry_points, slice.header_bits);
            slice = inherited.clone();
            slice.first = false;
            slice.dependent = true;
            slice.address = address;
            slice.entry_points = entry_points;
            slice.header_bits = header_bits;
        } else {
            previous = Some(slice.clone());
        }
        let rbsp = rpv_core::bits::unescape(&nal[2..]);
        dec.decode_slice_with_pool(&slice, &rbsp, intra_pool, frame_pool)?;
    }
    dec.finish();
    let (frame, work) = dec.into_parts();
    if let Some(pool) = frame_pool {
        pool.lock()
            .unwrap_or_else(|e| e.into_inner())
            .put_workspace(work);
    }
    Ok(frame)
}

fn crop_of(sps: &Sps) -> decode::Crop {
    let (sx, sy) = match sps.chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let left = sps.crop[0] as usize * sx;
    let right = sps.crop[1] as usize * sx;
    let top = sps.crop[2] as usize * sy;
    let bottom = sps.crop[3] as usize * sy;
    decode::Crop {
        left,
        top,
        width: (sps.data.pic_width_in_luma_samples as usize).saturating_sub(left + right),
        height: (sps.data.pic_height_in_luma_samples as usize).saturating_sub(top + bottom),
    }
}

fn color_of(sps: &rpv_hevc::syntax::Sps) -> ColorInfo {
    sps.vui.as_ref().map_or(
        ColorInfo {
            matrix: 2,
            primaries: 2,
            transfer: 2,
            full_range: false,
        },
        |v| {
            let described = v.data.flags.colour_description_present_flag() != 0;
            ColorInfo {
                matrix: if described { v.data.matrix_coeffs } else { 2 },
                primaries: if described {
                    v.data.colour_primaries
                } else {
                    2
                },
                transfer: if described {
                    v.data.transfer_characteristics
                } else {
                    2
                },
                full_range: v.data.flags.video_signal_type_present_flag() != 0
                    && v.data.flags.video_full_range_flag() != 0,
            }
        },
    )
}

fn picture_metadata(sps: &Sps, pps: &Pps, picture: &rpv_hevc::Picture) -> rpv_core::VideoMetadata {
    let mut metadata = metadata_of(sps, picture.hdr);
    metadata.quantizer = picture.quantizer(sps, pps);
    metadata
}

fn metadata_of(sps: &Sps, hdr: rpv_core::hdr::HdrState) -> rpv_core::VideoMetadata {
    let v = sps.vui.as_ref().map(|v| &v.data);
    rpv_core::VideoMetadata::h26x(
        color_of(sps),
        8 + sps.data.bit_depth_luma_minus8,
        v.is_some_and(|v| v.flags.colour_description_present_flag() != 0),
        v.is_some_and(|v| v.flags.video_signal_type_present_flag() != 0),
        v.filter(|v| v.flags.chroma_loc_info_present_flag() != 0)
            .map(|v| {
                [
                    v.chroma_sample_loc_type_top_field,
                    v.chroma_sample_loc_type_bottom_field,
                ]
            }),
        hdr,
    )
}

fn frame_from(decoded: &Frame, sps: &Sps, crop: decode::Crop) -> rpv_core::VideoFrame {
    let cw = crop.width;
    let ch = crop.height;
    let (sx, sy) = decoded.chroma_subsampling();
    let bytes = usize::from(decoded.bit_depth.div_ceil(8));
    let mut planes = Vec::with_capacity(3);
    for p in 0..3 {
        let src = match p {
            0 => &decoded.y,
            1 => &decoded.u,
            _ => &decoded.v,
        };
        let ox = if p == 0 { crop.left } else { crop.left / sx };
        let oy = if p == 0 { crop.top } else { crop.top / sy };
        let w = if p == 0 { cw } else { cw / sx };
        let h = if p == 0 { ch } else { ch / sy };
        let mut data = Vec::with_capacity(w * h * bytes);
        if ox == 0 && w == src.w {
            let total = &src.data[oy * src.w..(oy + h) * src.w];
            if bytes == 1 {
                simd::pack_u16_to_u8(total, &mut data);
            } else {
                simd::pack_u16_le(total, &mut data);
            }
        } else {
            for y in 0..h {
                let row = oy + y;
                let line = &src.data[row * src.w + ox..row * src.w + ox + w];
                if bytes == 1 {
                    simd::pack_u16_to_u8(line, &mut data);
                } else {
                    simd::pack_u16_le(line, &mut data);
                }
            }
        }
        planes.push(rpv_core::Plane {
            stride: w * bytes,
            data,
        });
    }
    let color = color_of(sps);
    let format = match (decoded.chroma, decoded.bit_depth) {
        (1, 8) => PixelFormat::Yuv420p,
        (1, 10) => PixelFormat::Yuv420p10,
        (1, 12) => PixelFormat::Yuv420p12,
        (2, 8) => PixelFormat::Yuv422p,
        (2, 10) => PixelFormat::Yuv422p10,
        (2, 12) => PixelFormat::Yuv422p12,
        (3, 8) => PixelFormat::Yuv444p,
        (3, 10) => PixelFormat::Yuv444p10,
        (3, 12) => PixelFormat::Yuv444p12,
        _ => PixelFormat::Yuv420p,
    };
    let mut vf = rpv_core::VideoFrame::new(rpv_core::VideoFrameParts {
        pts: 0,
        width: cw as u32,
        height: ch as u32,
        format,
        color,
        planes,
    });
    if let Some(map) = decoded
        .block_qp
        .as_ref()
        .and_then(|m| m.crop_luma(crop.left, crop.top, cw, ch))
    {
        vf.set_block_qp(Some(std::sync::Arc::new(map)));
    }
    vf
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        if pkt.data.len() > 64 * 1024 * 1024 {
            return Err(Error::Invalid("HEVC input exceeds limit".into()));
        }
        let mut next = self.clone();
        let events = next.parser.push(pkt)?;
        next.handle(events)?;
        let mut old = std::mem::replace(self, next);
        old.recycle_store();
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<rpv_core::VideoFrame>> {
        Ok(self.ready.pop_front().map(|frame| {
            Arc::try_unwrap(frame).unwrap_or_else(|frame| {
                rpv_core::VideoFrame::new(rpv_core::VideoFrameParts {
                    pts: frame.pts,
                    width: frame.width,
                    height: frame.height,
                    format: frame.format,
                    color: frame.color,
                    planes: frame
                        .planes
                        .iter()
                        .map(|p| rpv_core::Plane {
                            stride: p.stride,
                            data: p.data.clone(),
                        })
                        .collect(),
                })
                .with_metadata(frame.metadata())
            })
        }))
    }

    fn flush(&mut self) {
        self.parser.reset();
        self.params = None;
        self.ready.clear();
        self.recycle_store();
        self.colors.clear();
        self.shown = false;
        self.held = None;
    }
}

#[cfg(test)]
mod contracts {
    use super::*;
    fn info() -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: Codec::Hevc,
            time_base: rpv_core::Rational { num: 1, den: 24 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: 64,
            height: 64,
            sample_rate: 0,
            channels: 0,
        }
    }
    fn packet() -> Packet {
        Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: true,
            data: include_bytes!("../tests/data/tiny.hevc").to_vec(),
        }
    }
    fn frame() -> rpv_core::VideoFrame {
        rpv_core::VideoFrame::new(rpv_core::VideoFrameParts {
            pts: 0,
            width: 2,
            height: 2,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                rpv_core::Plane {
                    stride: 2,
                    data: vec![0; 4],
                },
                rpv_core::Plane {
                    stride: 1,
                    data: vec![0],
                },
                rpv_core::Plane {
                    stride: 1,
                    data: vec![0],
                },
            ],
        })
    }
    #[test]
    fn flush_discards_queued_output_and_reference_pictures() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        assert!(!decoder.ready.is_empty());
        decoder.flush();
        assert!(decoder.receive().unwrap().is_none());
        assert!(decoder.store.is_empty());
        decoder.send(&packet()).unwrap();
        decoder.drain().unwrap();
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 4);
    }
    #[test]
    fn output_frame_count_is_bounded_without_losing_prior_frames() {
        let mut decoder = Decoder::new(&info()).unwrap();
        for _ in 0..64 {
            decoder.queue_frame(frame()).unwrap();
        }
        assert!(decoder.queue_frame(frame()).is_err());
        assert_eq!(decoder.ready.len(), 64);
    }
    #[test]
    fn output_byte_limit_is_independent_of_frame_count() {
        let mut decoder = Decoder::new(&info()).unwrap();
        let mut big = frame();
        big.planes[0].data.resize(64 * 1024 * 1024 - 2, 0);
        decoder.queue_frame(big).unwrap();
        assert!(decoder.queue_frame(frame()).is_err());
        assert_eq!(decoder.ready.len(), 1);
    }
    #[test]
    fn full_range_metadata_is_preserved() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        let stored = decoder.store.values().next().unwrap();
        let mut sps = decoder.params.as_ref().unwrap().sps.as_ref().clone();
        sps.vui
            .as_mut()
            .unwrap()
            .data
            .flags
            .set_video_full_range_flag(1);
        assert!(
            frame_from(&stored.frame, &sps, stored.crop)
                .color
                .full_range
        );
    }
    #[test]
    fn delayed_output_keeps_its_original_picture_color() {
        for threads in [1, 2] {
            let mut decoder = Decoder::with_threads(&info(), threads).unwrap();
            let mut pkt = packet();
            pkt.data = [vec![0, 0, 1, 78, 1, 144, 4, 3, 232, 0, 0, 128], pkt.data].concat();
            decoder.send(&pkt).unwrap();
            decoder.ready.clear();
            let slot = *decoder.store.keys().next().unwrap();
            let original = decoder
                .params
                .as_ref()
                .unwrap()
                .sps
                .vui
                .as_ref()
                .unwrap()
                .data
                .matrix_coeffs;
            Arc::make_mut(&mut decoder.params.as_mut().unwrap().sps)
                .vui
                .as_mut()
                .unwrap()
                .data
                .matrix_coeffs = 9;
            decoder
                .handle(vec![Event::Output { slot, pts: 77 }])
                .unwrap();
            let frame = decoder.receive().unwrap().unwrap();
            assert_eq!(frame.pts, 77);
            assert_eq!(frame.color.matrix, original);
            assert_eq!(
                frame.metadata().decoded.color.value.matrix,
                u16::from(original),
                "metadata followed a newer SPS"
            );
            assert_eq!(
                frame.metadata().decoded.light.unwrap().value.max_cll,
                Some(1000)
            );
            assert_eq!(
                frame.metadata().decoded.light.unwrap().value.max_fall,
                Some(0)
            );
        }
    }

    #[test]
    fn software_scaling_lists_convert_diagonal_scan_without_changing_shared_lists() {
        assert_eq!(
            raster(std::array::from_fn::<_, 16, _>(|i| (i + 1) as u8), 4),
            [1, 3, 6, 10, 2, 5, 9, 13, 4, 8, 12, 15, 7, 11, 14, 16]
        );
        let shared = rpv_hevc::scaling::defaults();
        assert_eq!(
            &raster(shared.ScalingList8x8[0], 8)[..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
        assert_eq!(&shared.ScalingList8x8[0][..8], &[16; 8]);
    }
    #[test]
    fn overflowing_send_rolls_back_all_new_output() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        while decoder.ready.len() < 63 {
            decoder.queue_frame(frame()).unwrap();
        }
        let mut batch = packet();
        batch.data = batch.data.repeat(8);
        assert!(decoder.send(&batch).is_err());
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 63, "failed send leaked partially produced frames");
    }
    #[test]
    fn failed_drain_can_be_retried_after_consuming_the_full_queue() {
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.send(&packet()).unwrap();
        let pending = 4 - decoder.ready.len();
        while decoder.ready.len() < 64 {
            decoder.queue_frame(frame()).unwrap();
        }
        assert!(decoder.drain().is_err());
        let mut count = 0;
        while decoder.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 64);
        decoder.drain().unwrap();
        let mut tail = 0;
        while decoder.receive().unwrap().is_some() {
            tail += 1;
        }
        assert_eq!(tail, pending, "failed drain lost pending pictures");
    }
    #[test]
    fn params_convert_only_owned_copies_of_shared_scaling_lists() {
        let mut parser = Parser::new(&info()).unwrap();
        let mut params = parser
            .push(&packet())
            .unwrap()
            .into_iter()
            .find_map(|event| match event {
                Event::Params(p) => Some(p),
                _ => None,
            })
            .unwrap();
        Arc::make_mut(&mut params.pps).scaling = Some(rpv_hevc::scaling::defaults());
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.handle(vec![Event::Params(params.clone())]).unwrap();
        assert_eq!(&params.sps.scaling.ScalingList8x8[0][..8], &[16; 8]);
        assert_eq!(
            &params.pps.scaling.as_ref().unwrap().ScalingList8x8[0][..8],
            &[16; 8]
        );
        let owned = decoder.params.as_ref().unwrap();
        assert_eq!(
            &owned.sps.scaling.ScalingList8x8[0][..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
        assert_eq!(
            &owned.pps.scaling.as_ref().unwrap().ScalingList8x8[0][..8],
            &[16, 16, 16, 16, 17, 18, 21, 24]
        );
    }
    #[test]
    fn unsupported_sample_depth_is_rejected_before_reconstruction() {
        let mut parser = Parser::new(&info()).unwrap();
        let params = parser
            .push(&packet())
            .unwrap()
            .into_iter()
            .find_map(|e| {
                if let Event::Params(p) = e {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        for depth in [9, 11, 13, 14, 15, 16] {
            let mut sps = params.sps.as_ref().clone();
            sps.depth = depth;
            sps.data.bit_depth_luma_minus8 = depth - 8;
            sps.data.bit_depth_chroma_minus8 = depth - 8;
            assert!(
                matches!(
                    decode::PictureDecoder::new(Arc::new(sps), Arc::clone(&params.pps)),
                    Err(Error::Unsupported(_))
                ),
                "depth {depth}"
            );
        }
    }
    #[test]
    fn parallel_batch_rejects_retained_planes_above_budget_before_decoding() {
        let mut parser = Parser::new(&info()).unwrap();
        let mut params = None;
        let mut picture = None;
        for event in parser.push(&packet()).unwrap() {
            match event {
                Event::Params(p) => params = Some(p),
                Event::Decode(p) if picture.is_none() => picture = Some(p),
                _ => {}
            }
        }
        let p = prepare_params(params.unwrap());
        let picture = picture.unwrap();
        let make_job = || Job {
            picture: picture.clone(),
            sps: p.sps.clone(),
            pps: p.pps.clone(),
            deps: vec![],
            ref_jobs: vec![],
            crop: crop_of(&p.sps),
        };
        let decoder = Decoder::with_threads(&info(), 2).unwrap();
        // Each 64x64 4:2:0 reconstruction retains 12288 bytes of u16 planes.
        assert!(
            decoder
                .run_jobs(vec![make_job(), make_job()], 12288, 12288)
                .is_err()
        );
    }
    fn tiny_params() -> (Params, Picture) {
        let mut parser = Parser::new(&info()).unwrap();
        let mut params = None;
        let mut picture = None;
        for event in parser.push(&packet()).unwrap() {
            match event {
                Event::Params(p) => params = Some(p),
                Event::Decode(p) if picture.is_none() => picture = Some(p),
                _ => {}
            }
        }
        (prepare_params(params.unwrap()), picture.unwrap())
    }
    /// Valid HEVC above the software capacity (8K needs level 6.x) is not a
    /// corrupt stream: the player must hand it to another decoder instead of
    /// waiting forever for a keyframe this decoder will never accept.
    #[test]
    fn picture_area_above_capacity_is_unsupported_not_invalid() {
        let (params, _) = tiny_params();
        let mut sps = params.sps.as_ref().clone();
        sps.data.pic_width_in_luma_samples = 8192;
        sps.data.pic_height_in_luma_samples = 2064;
        assert!(matches!(
            decode::PictureDecoder::new(Arc::new(sps.clone()), Arc::clone(&params.pps)),
            Err(Error::Unsupported(_))
        ));
        sps.data.pic_width_in_luma_samples = 0;
        assert!(matches!(
            decode::PictureDecoder::new(Arc::new(sps), Arc::clone(&params.pps)),
            Err(Error::Invalid(_))
        ));
    }
    #[test]
    fn one_picture_above_the_batch_budget_is_unsupported() {
        let (p, picture) = tiny_params();
        let job = Job {
            picture,
            sps: p.sps.clone(),
            pps: p.pps.clone(),
            deps: vec![],
            ref_jobs: vec![],
            crop: crop_of(&p.sps),
        };
        let decoder = Decoder::with_threads(&info(), 2).unwrap();
        // One 64x64 4:2:0 reconstruction retains 12288 bytes of u16 planes.
        assert!(matches!(
            decoder.run_jobs(vec![job], 12287, 12287),
            Err(Error::Unsupported(_))
        ));
    }
    #[test]
    fn raised_budget_holds_more_output_but_not_a_larger_picture() {
        let big = || {
            let mut f = frame();
            f.planes[0].data.resize(40 * 1024 * 1024, 0);
            f
        };
        let mut decoder = Decoder::new(&info()).unwrap();
        decoder.queue_frame(big()).unwrap();
        assert!(matches!(decoder.queue_frame(big()), Err(Error::Invalid(_))));
        decoder.set_budget(1);
        assert_eq!(decoder.budget, 64 * 1024 * 1024, "budget never shrinks");
        decoder.set_budget(128 * 1024 * 1024);
        decoder.queue_frame(big()).unwrap();
        assert_eq!(decoder.ready.len(), 2);
        let mut huge = frame();
        huge.planes[0].data.resize(64 * 1024 * 1024 + 1, 0);
        assert!(matches!(
            decoder.queue_frame(huge),
            Err(Error::Unsupported(_))
        ));
    }
    #[test]
    fn one_output_frame_above_the_queue_budget_is_unsupported() {
        let mut decoder = Decoder::new(&info()).unwrap();
        let mut huge = frame();
        huge.planes[0].data.resize(64 * 1024 * 1024 + 1, 0);
        assert!(matches!(
            decoder.queue_frame(huge),
            Err(Error::Unsupported(_))
        ));
        assert!(decoder.ready.is_empty());
    }
    #[test]
    fn mismatched_luma_chroma_depths_are_rejected_before_reconstruction() {
        let mut parser = Parser::new(&info()).unwrap();
        let params = parser
            .push(&packet())
            .unwrap()
            .into_iter()
            .find_map(|e| {
                if let Event::Params(p) = e {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        for (luma, chroma) in [(8, 9), (8, 10), (10, 8), (10, 12), (12, 8), (12, 16)] {
            let mut sps = params.sps.as_ref().clone();
            sps.depth = luma;
            sps.data.bit_depth_luma_minus8 = luma - 8;
            sps.data.bit_depth_chroma_minus8 = chroma - 8;
            assert!(
                matches!(
                    decode::PictureDecoder::new(Arc::new(sps), Arc::clone(&params.pps)),
                    Err(Error::Unsupported(_))
                ),
                "luma {luma}/chroma {chroma}"
            );
        }
    }
    #[test]
    fn missing_vui_reports_unspecified_color_codes() {
        let mut parser = Parser::new(&info()).unwrap();
        let params = parser
            .push(&packet())
            .unwrap()
            .into_iter()
            .find_map(|e| {
                if let Event::Params(p) = e {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        let mut sps = params.sps.as_ref().clone();
        sps.vui = None;
        let c = color_of(&sps);
        assert_eq!(
            (c.matrix, c.primaries, c.transfer, c.full_range),
            (2, 2, 2, false)
        );
    }

    #[test]
    fn recycled_pool_frames_with_dead_sentinel_match_fresh_decode() {
        let pkt = packet();
        let mut fresh = Decoder::with_threads(&info(), 1).unwrap();
        fresh.send(&pkt).unwrap();
        fresh.drain().unwrap();
        let mut expected = Vec::new();
        while let Some(f) = fresh.receive().unwrap() {
            expected.push(f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>());
        }
        assert_eq!(expected.len(), 4);

        let mut pooled = Decoder::with_threads(&info(), 1).unwrap();
        pooled.send(&pkt).unwrap();
        pooled.drain().unwrap();
        while pooled.receive().unwrap().is_some() {}
        pooled.flush();

        let poisoned_ptr = {
            let mut fp = pooled.frame_pool.lock().unwrap();
            let f = fp.frames.last_mut().expect("flush must recycle DPB frames");
            f.poison_for_test();
            f.y.data.as_ptr()
        };

        pooled.send(&pkt).unwrap();
        pooled.drain().unwrap();
        let mut actual = Vec::new();
        while let Some(f) = pooled.receive().unwrap() {
            actual.push(f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>());
        }
        assert_eq!(actual, expected);
        // Confirm the poisoned buffer was actually popped and reused.
        assert!(
            pooled
                .store
                .values()
                .any(|s| s.frame.y.data.as_ptr() == poisoned_ptr)
                || pooled
                    .frame_pool
                    .lock()
                    .unwrap()
                    .frames
                    .iter()
                    .any(|f| f.y.data.as_ptr() == poisoned_ptr)
        );
    }

    #[test]
    fn seek_target_keeps_preview_and_matches_exact_frames() {
        use rpv_core::Demuxer;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.hevc");
        let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let mut packets = Vec::new();
        while let Some(mut pkt) = demux.read_packet().unwrap() {
            if pkt.stream == 0 {
                pkt.pts = Some(packets.len() as i64);
                packets.push(pkt);
            }
        }
        let mut order = Decoder::with_threads(&info(), 1).unwrap();
        for pkt in &packets {
            order.send(pkt).unwrap();
        }
        order.drain().unwrap();
        let mut decode_rank = vec![0i64; packets.len()];
        let mut rank = 0i64;
        while let Some(f) = order.receive().unwrap() {
            decode_rank[f.pts as usize] = rank * 10;
            rank += 1;
        }
        assert_eq!(rank, 4);
        for (idx, pkt) in packets.iter_mut().enumerate() {
            pkt.pts = Some(decode_rank[idx]);
        }

        let mut baseline = Decoder::with_threads(&info(), 1).unwrap();
        for pkt in &packets {
            baseline.send(pkt).unwrap();
        }
        baseline.drain().unwrap();
        let mut all = Vec::new();
        while let Some(f) = baseline.receive().unwrap() {
            all.push((
                f.pts,
                f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
            ));
        }
        assert_eq!(all.len(), 4);
        let target = all[2].0;

        for threads in [1usize, 4] {
            let mut dec = Decoder::with_threads(&info(), threads).unwrap();
            dec.set_seek_target(Some(target));
            if threads == 1 {
                for pkt in &packets {
                    dec.send(pkt).unwrap();
                }
            } else {
                dec.send_batch(&packets).unwrap();
            }
            dec.drain().unwrap();
            let mut got = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                got.push((
                    f.pts,
                    f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
                ));
            }
            // Preview frame (idx 0) + target frame (idx 2) + post-target frame (idx 3); idx 1 skipped.
            assert_eq!(
                got,
                vec![all[0].clone(), all[2].clone(), all[3].clone()],
                "threads={threads}"
            );

            // Target past all frames holds last frame until drain().
            dec.flush();
            dec.set_seek_target(Some(all.last().unwrap().0 + 10));
            if threads == 1 {
                for pkt in &packets {
                    dec.send(pkt).unwrap();
                }
            } else {
                dec.send_batch(&packets).unwrap();
            }
            dec.drain().unwrap();
            let mut held_out = Vec::new();
            while let Some(f) = dec.receive().unwrap() {
                held_out.push((
                    f.pts,
                    f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
                ));
            }
            assert_eq!(
                held_out,
                vec![all[0].clone(), all[3].clone()],
                "threads={threads}"
            );
        }

        // Without drain(), set_seek_target(None) releases a currently held frame.
        let mut dec = Decoder::with_threads(&info(), 1).unwrap();
        dec.set_seek_target(Some(all.last().unwrap().0 + 10));
        for pkt in packets.iter().chain(std::iter::once(&packets[0])) {
            dec.send(pkt).unwrap();
            if dec.held.is_some() {
                break;
            }
        }
        assert!(
            dec.held.is_some(),
            "expected a held pre-target frame before drain"
        );
        let mut pre_release = Vec::new();
        while let Some(f) = dec.receive().unwrap() {
            pre_release.push(f.pts);
        }
        assert_eq!(pre_release, vec![all[0].0]);
        dec.set_seek_target(None);
        let released = dec
            .receive()
            .unwrap()
            .expect("set_seek_target(None) must release held frame");
        assert_eq!(released.pts, all[1].0);
    }
}
