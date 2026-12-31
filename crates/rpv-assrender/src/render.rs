//! CPU rasterization of laid-out ASS events into libass-shaped `Image` lists.
//!
//! Each glyph becomes up to three masks (shadow, outline, fill) that follow libass's pipeline:
//! the outline is transformed with the 3D matrix, the border is stroked, both bitmaps get
//! `\blur` (Gaussian) and `\be` (box blur), the shadow is a shifted copy of the border, and the
//! border is finally thinned by half the fill coverage (`ass_fix_outline`). Mask creation is
//! cached by every transform parameter, so a static subtitle only rasterizes once; the glyphs of
//! one event are emitted shadow first, outline second and fill last, like `render_text`.

use crate::FontSelector;
use crate::drawing::{Drawing, parse_drawing};
use crate::geometry::{Transform, stroke_font_outline, stroke_signed};
use crate::layout::{
    ClipDrawing, EventLayout, GlyphLayout, LayoutEngine, LayoutFrame, Rect, Scales,
};
use crate::raster::{Mask, be_blur, blur_sigma, gaussian_blur, rasterize, shift_quantized};
use rpv_ass::{Color, Script, YcbcrMatrix};
use rpv_text::outline::{Outline, Point, Segment};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

struct LruSlot<K, V> {
    entry: Option<(K, V)>,
    bytes: usize,
    prev: usize,
    next: usize,
}

/// Fixed-head O(1) LRU map tracking both entry count and retained bitmap bytes.
struct LruMap<K, V> {
    map: HashMap<K, usize>,
    slots: Vec<LruSlot<K, V>>,
    free: Vec<usize>,
    head: usize,
    tail: usize,
    len: usize,
    bytes: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: usize::MAX,
            tail: usize::MAX,
            len: 0,
            bytes: 0,
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.len
    }

    fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    fn peek(&self, key: &K) -> Option<&V> {
        self.map
            .get(key)
            .and_then(|&idx| self.slots[idx].entry.as_ref().map(|(_, v)| v))
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        let &idx = self.map.get(key)?;
        self.move_to_front(idx);
        self.slots[idx].entry.as_ref().map(|(_, v)| v)
    }

    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    fn clear(&mut self) {
        self.map.clear();
        self.slots.clear();
        self.free.clear();
        self.head = usize::MAX;
        self.tail = usize::MAX;
        self.len = 0;
        self.bytes = 0;
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == idx {
            return;
        }
        self.unlink(idx);
        self.push_front(idx);
    }

    fn unlink(&mut self, idx: usize) {
        let prev = self.slots[idx].prev;
        let next = self.slots[idx].next;
        if prev != usize::MAX {
            self.slots[prev].next = next;
        } else {
            self.head = next;
        }
        if next != usize::MAX {
            self.slots[next].prev = prev;
        } else {
            self.tail = prev;
        }
        self.slots[idx].prev = usize::MAX;
        self.slots[idx].next = usize::MAX;
    }

    fn push_front(&mut self, idx: usize) {
        self.slots[idx].prev = usize::MAX;
        self.slots[idx].next = self.head;
        if self.head != usize::MAX {
            self.slots[self.head].prev = idx;
        } else {
            self.tail = idx;
        }
        self.head = idx;
    }

    fn pop_lru(&mut self) -> bool {
        let idx = self.tail;
        if idx == usize::MAX {
            return false;
        }
        self.unlink(idx);
        let removed_bytes = self.slots[idx].bytes;
        if let Some((key, _)) = self.slots[idx].entry.take() {
            self.map.remove(&key);
        }
        self.slots[idx].bytes = 0;
        self.free.push(idx);
        self.len -= 1;
        self.bytes = if self.len == 0 {
            0
        } else {
            self.bytes.saturating_sub(removed_bytes)
        };
        true
    }

    fn insert(&mut self, key: K, value: V, bytes: usize, max_entries: usize, max_bytes: usize) {
        if max_entries == 0 || bytes > max_bytes {
            return;
        }
        if let Some(&idx) = self.map.get(&key) {
            let old_bytes = self.slots[idx].bytes;
            self.bytes = self.bytes.saturating_sub(old_bytes).saturating_add(bytes);
            self.slots[idx].entry = Some((key, value));
            self.slots[idx].bytes = bytes;
            self.move_to_front(idx);
            while self.len > max_entries || (self.bytes > max_bytes && self.len > 1) {
                self.pop_lru();
            }
            return;
        }
        while (self.len >= max_entries || self.bytes.saturating_add(bytes) > max_bytes)
            && self.pop_lru()
        {}
        if self.len == 0 {
            self.bytes = 0;
        }
        let idx = if let Some(idx) = self.free.pop() {
            self.slots[idx] = LruSlot {
                entry: Some((key.clone(), value)),
                bytes,
                prev: usize::MAX,
                next: usize::MAX,
            };
            idx
        } else {
            let idx = self.slots.len();
            self.slots.push(LruSlot {
                entry: Some((key.clone(), value)),
                bytes,
                prev: usize::MAX,
                next: usize::MAX,
            });
            idx
        };
        self.map.insert(key, idx);
        self.push_front(idx);
        self.len += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// libass turns `\blur` into a Gaussian radius with this factor (`2 / sqrt(log(256))`).
const BLUR_RADIUS_SCALE: f64 = 0.849_321_462_650_157;

/// One libass `ASS_Image`: a mask and a colour, positioned in output pixels.
///
/// `color` is `0xRRGGBBAA`, where the alpha byte is ASS transparency (`0` opaque, `255`
/// transparent), exactly like `ASS_Image.color`.
#[derive(Clone, Debug)]
pub struct Image {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub mask: Arc<Vec<u8>>,
    pub color: u32,
}

impl Image {
    fn same(&self, other: &Image) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.w == other.w
            && self.h == other.h
            && self.stride == other.stride
            && self.color == other.color
            && (Arc::ptr_eq(&self.mask, &other.mask) || self.mask == other.mask)
    }
}

/// All images of one rendered instant, in blend order.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Shared image list. A cached frame clones only this handle, like libass returning its
    /// previous `ASS_Image` list when `detect_change` reports no change.
    pub images: Arc<Vec<Image>>,
    /// `true` when the image list differs from the previous call (libass's `detect_change`).
    pub changed: bool,
}

enum RunMasksSource {
    Ready(RunMasks),
    CachedShift { masks: RunMasks, dx: f64, dy: f64 },
}

/// One run of one event, planned before any bitmap is built.
struct RunPlan {
    event: usize,
    start: usize,
    end: usize,
    flags: u8,
    key: RunKey,
    masks: Option<RunMasksSource>,
}

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Fixed pool of raster workers, created on first use. Scoped threads cost about 0.1 ms per
/// call, which is a large fraction of a small subtitle frame; reusing workers removes that.
struct PoolState {
    queue: std::sync::Mutex<std::collections::VecDeque<Job>>,
    ready: std::sync::Condvar,
}

struct ThreadPool {
    state: std::sync::Arc<PoolState>,
    workers: usize,
}

impl ThreadPool {
    fn new(workers: usize) -> ThreadPool {
        Self::new_with_spawner(workers, |job| {
            std::thread::Builder::new()
                .name("rpv-raster".into())
                .spawn(job)
                .map(|_| ())
        })
    }

    fn new_with_spawner(
        workers: usize,
        mut spawn: impl FnMut(Job) -> std::io::Result<()>,
    ) -> ThreadPool {
        let state = std::sync::Arc::new(PoolState {
            queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
            ready: std::sync::Condvar::new(),
        });
        let mut started = 0;
        for _ in 0..workers {
            let state = std::sync::Arc::clone(&state);
            if spawn(Box::new(move || {
                loop {
                    let job = {
                        let mut queue = state.queue.lock().unwrap();
                        while queue.is_empty() {
                            queue = state.ready.wait(queue).unwrap();
                        }
                        queue.pop_front().unwrap()
                    };
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                }
            }))
            .is_err()
            {
                // Keep successful workers in this one global pool. Retrying a
                // panicked initializer would leak them and exceed the budget.
                break;
            }
            started += 1;
        }
        ThreadPool {
            state,
            workers: started,
        }
    }

    fn submit(&self, job: Job) {
        if self.workers == 0 {
            job();
            return;
        }
        self.state.queue.lock().unwrap().push_back(job);
        self.state.ready.notify_one();
    }
}

fn pool() -> &'static ThreadPool {
    static POOL: std::sync::OnceLock<ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let workers = match crate::raster::configured_threads() {
            Some(1) => 0,
            Some(n) => n.min(8),
            None => std::thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1)
                .min(8),
        };
        ThreadPool::new(workers)
    })
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn partial_spawn_failure_keeps_a_working_bounded_pool() {
        let mut attempts = 0;
        let pool = ThreadPool::new_with_spawner(8, |job| {
            attempts += 1;
            if attempts == 3 {
                Err(std::io::Error::from_raw_os_error(11))
            } else {
                std::thread::Builder::new().spawn(job).map(|_| ())
            }
        });
        assert_eq!(attempts, 3);
        assert_eq!(pool.workers, 2);
        let (tx, rx) = mpsc::channel();
        for value in 0..4 {
            let tx = tx.clone();
            pool.submit(Box::new(move || {
                tx.send(value).unwrap();
            }));
        }
        let mut values: Vec<_> = (0..4)
            .map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap())
            .collect();
        values.sort_unstable();
        assert_eq!(values, [0, 1, 2, 3]);
    }

    #[test]
    fn no_workers_executes_jobs_inline_instead_of_waiting_forever() {
        let pool = ThreadPool::new_with_spawner(8, |_| Err(std::io::Error::from_raw_os_error(11)));
        assert_eq!(pool.workers, 0);
        let (tx, rx) = mpsc::channel();
        pool.submit(Box::new(move || {
            tx.send(42).unwrap();
        }));
        assert_eq!(rx.try_recv().unwrap(), 42);
    }
}

/// Applies `f` to every item in worker-sized chunks on the shared pool, running chunk 0
/// inline on the caller thread and preserving input index order in the result.
fn parallel_run<T, R>(mut items: Vec<T>, f: impl Fn(T) -> R + Send + Sync + 'static) -> Vec<R>
where
    T: Send + 'static,
    R: Send + 'static,
{
    let count = items.len();
    if count == 0 {
        return Vec::new();
    }
    if crate::raster::force_single_thread_active() {
        return items.into_iter().map(f).collect();
    }
    let pool = pool();
    let chunks = count.min(pool.workers.max(1));
    if chunks <= 1 || pool.workers == 0 {
        return items.into_iter().map(f).collect();
    }
    let chunk_size = count.div_ceil(chunks);
    let actual_chunks = count.div_ceil(chunk_size);
    if actual_chunks <= 1 {
        return items.into_iter().map(f).collect();
    }
    let f = Arc::new(f);
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut batched = Vec::with_capacity(actual_chunks);
    while !items.is_empty() {
        let take = items.len().min(chunk_size);
        let tail = items.split_off(items.len() - take);
        batched.push(tail);
    }
    batched.reverse();
    let mut iter = batched.into_iter();
    let first_chunk = iter.next().unwrap_or_default();
    for (chunk_idx, chunk) in iter.enumerate() {
        let sender = sender.clone();
        let f = Arc::clone(&f);
        pool.submit(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                chunk.into_iter().map(|item| f(item)).collect::<Vec<R>>()
            }));
            let _ = sender.send((chunk_idx + 1, result));
        }));
    }
    drop(sender);
    let first_results: Vec<R> = first_chunk.into_iter().map(|item| f(item)).collect();
    let mut slots: Vec<Option<std::thread::Result<Vec<R>>>> =
        (0..actual_chunks).map(|_| None).collect();
    slots[0] = Some(Ok(first_results));
    for (chunk_idx, result) in receiver {
        slots[chunk_idx] = Some(result);
    }
    let mut out = Vec::with_capacity(count);
    for slot in slots {
        match slot.expect("raster worker chunk") {
            Ok(chunk_res) => out.extend(chunk_res),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
    out
}

/// Color-space correction matching libass/VSFilter `YCbCr Matrix` handling:
/// `RGB_out = ycbcr_to_rgb(video_matrix, rgb_to_ycbcr(script_matrix, RGB_in))`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColorTransform {
    /// Linear 3×3 matrix applied to normalized `[R, G, B]` in `[0, 1]`.
    m: [[f64; 3]; 3],
    /// Constant offset added after `m * [R, G, B]`.
    b: [f64; 3],
}

impl ColorTransform {
    fn params(matrix: YcbcrMatrix) -> Option<(f64, f64, bool)> {
        match matrix {
            YcbcrMatrix::Tv601 => Some((0.299, 0.114, false)),
            YcbcrMatrix::Pc601 => Some((0.299, 0.114, true)),
            YcbcrMatrix::Tv709 => Some((0.2126, 0.0722, false)),
            YcbcrMatrix::Pc709 => Some((0.2126, 0.0722, true)),
            YcbcrMatrix::Tv240m => Some((0.212, 0.087, false)),
            YcbcrMatrix::Pc240m => Some((0.212, 0.087, true)),
            YcbcrMatrix::Tv2020 => Some((0.2627, 0.0593, false)),
            YcbcrMatrix::Pc2020 => Some((0.2627, 0.0593, true)),
            YcbcrMatrix::TvFcc => Some((0.30, 0.11, false)),
            YcbcrMatrix::PcFcc => Some((0.30, 0.11, true)),
            YcbcrMatrix::None | YcbcrMatrix::Unknown => None,
        }
    }

    fn from_matrices(script: Option<YcbcrMatrix>, video: Option<YcbcrMatrix>) -> Option<Self> {
        let (s, v) = (script?, video?);
        if s == v {
            return None;
        }
        let (kr1, kb1, full1) = Self::params(s)?;
        let (kr2, kb2, full2) = Self::params(v)?;
        let kg1 = 1.0 - kr1 - kb1;
        let kg2 = 1.0 - kr2 - kb2;

        let (y1_off, y1_scale, c1_scale) = if full1 {
            (0.0, 255.0, 255.0)
        } else {
            (16.0, 219.0, 224.0)
        };
        let (y2_off, y2_scale, c2_scale) = if full2 {
            (0.0, 255.0, 255.0)
        } else {
            (16.0, 219.0, 224.0)
        };

        let ys = y1_scale / y2_scale;
        let cs = c1_scale / c2_scale;
        let y_off = (y1_off - y2_off) / y2_scale;

        let r_y = ys;
        let r_cr = 2.0 * (1.0 - kr2) * cs;
        let b_y = ys;
        let b_cb = 2.0 * (1.0 - kb2) * cs;
        let g_y = ys;
        let g_cb = -2.0 * kb2 * (1.0 - kb2) / kg2 * cs;
        let g_cr = -2.0 * kr2 * (1.0 - kr2) / kg2 * cs;

        let cb_r = -0.5 * kr1 / (1.0 - kb1);
        let cb_g = -0.5 * kg1 / (1.0 - kb1);
        let cb_b = 0.5;
        let cr_r = 0.5;
        let cr_g = -0.5 * kg1 / (1.0 - kr1);
        let cr_b = -0.5 * kb1 / (1.0 - kr1);

        let m = [
            [
                r_y * kr1 + r_cr * cr_r,
                r_y * kg1 + r_cr * cr_g,
                r_y * kb1 + r_cr * cr_b,
            ],
            [
                g_y * kr1 + g_cb * cb_r + g_cr * cr_r,
                g_y * kg1 + g_cb * cb_g + g_cr * cr_g,
                g_y * kb1 + g_cb * cb_b + g_cr * cr_b,
            ],
            [
                b_y * kr1 + b_cb * cb_r,
                b_y * kg1 + b_cb * cb_g,
                b_y * kb1 + b_cb * cb_b,
            ],
        ];
        let b = [y_off * r_y / ys, y_off * g_y / ys, y_off * b_y / ys];
        Some(Self { m, b })
    }

    fn apply(&self, color: &Color) -> [u8; 3] {
        let rgb = [
            f64::from(color.red) / 255.0,
            f64::from(color.green) / 255.0,
            f64::from(color.blue) / 255.0,
        ];
        let ch = |row: usize| -> u8 {
            let v = self.m[row][0] * rgb[0]
                + self.m[row][1] * rgb[1]
                + self.m[row][2] * rgb[2]
                + self.b[row];
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        [ch(0), ch(1), ch(2)]
    }
}

/// CPU subtitle renderer: layout plus rasterization.
pub struct Renderer {
    engine: LayoutEngine,
    cache: LruMap<GlyphKey, RawMasks>,
    run_cache: LruMap<RunKey, CachedRun>,
    clip_cache: LruMap<ClipKey, Option<Mask>>,
    previous: Arc<Vec<Image>>,
    external_layout: bool,
    valid_until: Option<i64>,
    script_matrix: Option<YcbcrMatrix>,
    video_matrix: Option<YcbcrMatrix>,
    color_transform: Option<ColorTransform>,
}

impl Renderer {
    /// Builds a renderer for one ASS script.
    pub fn new(script: &Script, fonts: FontSelector) -> Self {
        let script_matrix = script.info.ycbcr_matrix;
        Renderer {
            engine: LayoutEngine::new(script, fonts),
            cache: LruMap::new(),
            run_cache: LruMap::new(),
            clip_cache: LruMap::new(),
            previous: Arc::new(Vec::new()),
            external_layout: false,
            valid_until: None,
            script_matrix,
            video_matrix: None,
            color_transform: None,
        }
    }

    /// Sets the target video's YCbCr matrix for ASS `YCbCr Matrix` color correction.
    pub fn set_video_matrix(&mut self, matrix: Option<YcbcrMatrix>) {
        if self.video_matrix == matrix {
            return;
        }
        self.video_matrix = matrix;
        let next = ColorTransform::from_matrices(self.script_matrix, self.video_matrix);
        if self.color_transform != next {
            self.color_transform = next;
            self.previous = Arc::new(Vec::new());
            self.valid_until = None;
        }
    }

    /// Appends one timed dialogue received from the demuxer; duplicate ReadOrder is ignored.
    pub fn push_event(&mut self, event: &rpv_ass::PacketEvent) -> bool {
        let pushed = self.engine.push_event(event);
        if pushed {
            self.valid_until = None;
        }
        pushed
    }

    /// Synchronizes the retained streaming snapshot without rebuilding fonts.
    pub fn sync_events(&mut self, events: &[&rpv_ass::PacketEvent]) -> bool {
        let changed = self.engine.sync_events(events);
        if changed {
            self.valid_until = None;
        }
        changed
    }

    /// Discards dialogue state after seek while retaining the track's fonts.
    pub fn clear_events(&mut self) {
        self.engine.clear_events();
        self.valid_until = None;
    }

    /// Sets the output bitmap area and the video area used to scale the script.
    pub fn set_frame_size(&mut self, frame_w: u32, frame_h: u32, video_w: u32, video_h: u32) {
        self.engine
            .set_frame_size(frame_w, frame_h, video_w, video_h);
        self.cache.clear();
        self.run_cache.clear();
        self.clip_cache.clear();
        self.valid_until = None;
    }

    /// Renders every visible event at `time_ms`.
    pub fn render(&mut self, time_ms: i64) -> Frame {
        self.render_frame(time_ms)
    }

    /// Earliest timestamp `> time_ms` at which the last [`Renderer::render`] frame may stop
    /// being bit-exact identical, or `None` if an animation was active at that instant.
    pub fn valid_until_ms(&self) -> Option<i64> {
        self.valid_until
    }

    /// Measures glyph geometry using this track's font catalog and output size.
    pub fn layout(&mut self, time_ms: i64) -> LayoutFrame {
        self.external_layout = true;
        self.valid_until = None;
        self.engine.layout(time_ms)
    }

    /// Rasterizes caller-positioned geometry produced by this renderer's layout API.
    /// Coordinates and clips are in output pixels, as in LayoutFrame.
    pub fn render_layout(&mut self, layout: &LayoutFrame) -> Frame {
        self.external_layout = true;
        self.valid_until = None;
        self.rasterize_layout(layout)
    }

    /// Whether any events have visible layout at `time_ms` (useful for sampling).
    pub fn has_visible_events(&mut self, time_ms: i64) -> bool {
        !self.layout(time_ms).events.is_empty()
    }

    fn render_frame(&mut self, time_ms: i64) -> Frame {
        let (unchanged, valid_until) = self.engine.render_probe(time_ms);
        self.valid_until = valid_until;
        if !self.external_layout && unchanged {
            return Frame {
                images: Arc::clone(&self.previous),
                changed: false,
            };
        }
        self.external_layout = false;
        let layout = self.engine.layout(time_ms);
        self.rasterize_layout(&layout)
    }

    fn rasterize_layout(&mut self, layout: &LayoutFrame) -> Frame {
        let scales = self.engine.scales();
        let (frame_w, frame_h) = self.engine.frame_size();
        let events = &layout.events;

        // Collect missed vector clip drawings in deterministic event order and rasterize in parallel.
        let mut clip_map: HashMap<ClipKey, Option<Mask>> = HashMap::new();
        let mut clip_misses: Vec<(ClipKey, ClipDrawing)> = Vec::new();
        let mut seen_clip_misses: HashSet<ClipKey> = HashSet::new();
        for event in events {
            let Some(clip) = &event.clip else {
                continue;
            };
            let Some(drawing) = &clip.drawing else {
                continue;
            };
            // The clip drawing lives in screen coordinates and does not move with its event
            // (only `\move`/`\t` move the ink box). Rasterize it once against the frame:
            // keying the cache by the event's ink box would rebuild an identical mask every
            // frame of a moving subtitle.
            let key = ClipKey {
                commands: drawing.commands.clone(),
                scale: drawing.scale,
                frame_w,
                frame_h,
            };
            if clip_map.contains_key(&key) {
                continue;
            }
            if let Some(mask) = self.clip_cache.get(&key) {
                clip_map.insert(key, mask.clone());
            } else if seen_clip_misses.insert(key.clone()) {
                clip_misses.push((key, drawing.clone()));
            }
        }
        if !clip_misses.is_empty() {
            let built_clips = parallel_run(clip_misses, move |(key, drawing)| {
                crate::raster::set_blur_threads(3);
                let mask = rasterize_clip(&drawing, scales, frame_w, frame_h);
                (key, mask)
            });
            for (key, mask) in built_clips {
                let bytes = mask.as_ref().map_or(0, |m| m.data.len());
                self.clip_cache
                    .insert(key.clone(), mask.clone(), bytes, CACHE_LIMIT, CACHE_BYTES);
                clip_map.insert(key, mask);
            }
        }
        let clips: Vec<ClipFilter> = events
            .iter()
            .map(|event| Self::resolve_clip(event, frame_w, frame_h, &clip_map))
            .collect();

        let mut runs: Vec<RunPlan> = Vec::new();
        let mut glyphs_done = 0usize;
        'plan: for (event_index, event) in events.iter().enumerate() {
            let mut start = 0usize;
            while start < event.glyphs.len() {
                let mut end = start + 1;
                while end < event.glyphs.len() && event.glyphs[end].run == event.glyphs[start].run {
                    end += 1;
                }
                glyphs_done += end - start;
                if glyphs_done > MAX_GLYPHS_PER_FRAME {
                    break 'plan;
                }
                let first = &event.glyphs[start];
                let flags = run_flags(first);
                // Blurred bitmaps are smooth, so a sub-1 px translation can resample the cached
                // run instead of rasterizing and re-blurring it. Dropping the subpixel phase from
                // the key is what lets neighbouring frames of a moving sign share one bitmap.
                let smooth = first.blur >= 4.0;
                let key = RunKey {
                    glyphs: event.glyphs[start..end]
                        .iter()
                        .map(|glyph| GlyphKey::relative(glyph, first.x, first.y))
                        .collect(),
                    flags,
                    shadow_x: first.shadow.0.to_bits(),
                    shadow_y: first.shadow.1.to_bits(),
                    blur: first.blur.to_bits(),
                    bevel: first.bevel,
                    phase_x: if smooth { 0 } else { subpixel_phase(first.x) },
                    phase_y: if smooth { 0 } else { subpixel_phase(first.y) },
                };
                let masks = self.run_cache.get(&key).map(|cached| {
                    let dx = first.x - cached.origin_x;
                    let dy = first.y - cached.origin_y;
                    if dx == 0.0 && dy == 0.0 {
                        RunMasksSource::Ready(cached.masks.clone())
                    } else {
                        RunMasksSource::CachedShift {
                            masks: cached.masks.clone(),
                            dx,
                            dy,
                        }
                    }
                });
                runs.push(RunPlan {
                    event: event_index,
                    start,
                    end,
                    flags,
                    key,
                    masks,
                });
                start = end;
            }
        }

        let misses: Vec<usize> = runs
            .iter()
            .enumerate()
            .filter(|(_, run)| run.masks.is_none())
            .map(|(index, _)| index)
            .collect();
        if !misses.is_empty() {
            // Outlines come from the layout engine's cache and must be fetched serially.
            // Preserve exact encounter order so LRU eviction is deterministic across runs.
            let mut prepared: Vec<(GlyphKey, GlyphLayout, RawPreparedGlyph)> = Vec::new();
            let mut seen_prepared: HashSet<GlyphKey> = HashSet::new();
            let mut failed_order: Vec<GlyphKey> = Vec::new();
            let mut failed: HashSet<GlyphKey> = HashSet::new();
            for &run_index in &misses {
                let run = &runs[run_index];
                let glyphs = &events[run.event].glyphs[run.start..run.end];
                for glyph in glyphs {
                    let key = GlyphKey::new(glyph);
                    if self.cache.contains_key(&key)
                        || seen_prepared.contains(&key)
                        || failed.contains(&key)
                    {
                        continue;
                    }
                    match prepare_glyph(&mut self.engine, glyph) {
                        Some(value) => {
                            seen_prepared.insert(key.clone());
                            prepared.push((key, glyph.clone(), value));
                        }
                        None => {
                            failed.insert(key.clone());
                            failed_order.push(key);
                        }
                    }
                }
            }
            let rasterized = parallel_run(prepared, move |(key, glyph, prepared)| {
                (key, rasterize_glyph(&glyph, scales, &prepared))
            });
            // Keep the new pieces locally as well: an LRU eviction during insertion below
            // must not make the runs we are about to compose lose their glyph bitmaps.
            let mut pieces: HashMap<GlyphKey, RawMasks> = HashMap::new();
            for &run_index in &misses {
                let run = &runs[run_index];
                for glyph in &events[run.event].glyphs[run.start..run.end] {
                    let key = GlyphKey::new(glyph);
                    if !pieces.contains_key(&key)
                        && let Some(piece) = self.cache.get(&key)
                    {
                        pieces.insert(key, piece.clone());
                    }
                }
            }
            for (key, piece) in rasterized {
                let bytes = piece.fill.data.len() + piece.outline.data.len();
                self.cache
                    .insert(key.clone(), piece.clone(), bytes, CACHE_LIMIT, CACHE_BYTES);
                pieces.insert(key, piece);
            }
            for key in failed_order {
                let empty = RawMasks {
                    fill: Mask::empty(),
                    outline: Mask::empty(),
                };
                self.cache
                    .insert(key.clone(), empty.clone(), 0, CACHE_LIMIT, CACHE_BYTES);
                pieces.insert(key, empty);
            }

            let builds: Vec<(usize, GlyphLayout, Vec<RawMasks>, u8)> = misses
                .iter()
                .map(|&run_index| {
                    let run = &runs[run_index];
                    let glyphs = &events[run.event].glyphs[run.start..run.end];
                    let raw: Vec<RawMasks> = glyphs
                        .iter()
                        .map(|glyph| {
                            let key = GlyphKey::new(glyph);
                            pieces
                                .get(&key)
                                .or_else(|| self.cache.peek(&key))
                                .cloned()
                                .unwrap_or_else(|| RawMasks {
                                    fill: Mask::empty(),
                                    outline: Mask::empty(),
                                })
                        })
                        .collect();
                    (run_index, glyphs[0].clone(), raw, run.flags)
                })
                .collect();
            let built = parallel_run(builds, move |(run_index, first, raw, flags)| {
                // The run pool uses worker chunks, so each blur uses at most three threads.
                crate::raster::set_blur_threads(3);
                (run_index, build_run_masks(&first, &raw, scales, flags))
            });
            for (run_index, masks) in built {
                let bytes =
                    masks.fill.data.len() + masks.outline.data.len() + masks.shadow.data.len();
                let run = &mut runs[run_index];
                let key = run.key.clone();
                let first = &events[run.event].glyphs[run.start];
                self.run_cache.insert(
                    key,
                    CachedRun {
                        masks: masks.clone(),
                        origin_x: first.x,
                        origin_y: first.y,
                    },
                    bytes,
                    CACHE_LIMIT,
                    CACHE_BYTES,
                );
                run.masks = Some(RunMasksSource::Ready(masks));
            }
        }

        // Perform cache-hit subpixel shifts, run image emission, and clip masking in parallel,
        // then concatenate in exact run order enforcing the global frame caps.
        let color_transform = self.color_transform;
        let emit_jobs: Vec<(GlyphLayout, RunMasksSource, ClipFilter)> = runs
            .into_iter()
            .filter_map(|run| {
                let source = run.masks?;
                let first = events[run.event].glyphs[run.start].clone();
                let clip = clips[run.event].clone();
                Some((first, source, clip))
            })
            .collect();
        let emit_one = move |(first, source, clip): (GlyphLayout, RunMasksSource, ClipFilter)| {
            let masks = match source {
                RunMasksSource::Ready(masks) => masks,
                RunMasksSource::CachedShift { masks, dx, dy } => shift_run_masks(&masks, dx, dy),
            };
            let mut run_images = Vec::new();
            let mut run_bytes = 0usize;
            emit_run(
                &first,
                &masks,
                &clip,
                &mut run_images,
                &mut run_bytes,
                frame_w,
                frame_h,
                color_transform.as_ref(),
            );
            run_images
        };
        let emitted: Vec<Vec<Image>> = if emit_jobs.len() >= 2 {
            parallel_run(emit_jobs, emit_one)
        } else {
            emit_jobs.into_iter().map(emit_one).collect()
        };

        let mut images = Vec::new();
        let mut frame_bytes = 0usize;
        'concat: for run_images in emitted {
            for image in run_images {
                if frame_bytes >= MAX_FRAME_MASK_BYTES || images.len() >= MAX_IMAGES {
                    break 'concat;
                }
                frame_bytes = frame_bytes.saturating_add(image.stride as usize * image.h as usize);
                images.push(image);
            }
        }
        let changed = images.len() != self.previous.len()
            || images
                .iter()
                .zip(self.previous.iter())
                .any(|(new, old)| !new.same(old));
        let images = Arc::new(images);
        self.previous = Arc::clone(&images);
        Frame { images, changed }
    }

    fn resolve_clip(
        event: &EventLayout,
        frame_w: u32,
        frame_h: u32,
        clip_map: &HashMap<ClipKey, Option<Mask>>,
    ) -> ClipFilter {
        let Some(clip) = &event.clip else {
            return ClipFilter::None;
        };
        if let Some(drawing) = &clip.drawing {
            let key = ClipKey {
                commands: drawing.commands.clone(),
                scale: drawing.scale,
                frame_w,
                frame_h,
            };
            return match clip_map.get(&key).and_then(|m| m.as_ref()) {
                Some(mask) => ClipFilter::Vector {
                    mask: mask.clone(),
                    inverse: clip.inverse,
                },
                None => ClipFilter::None,
            };
        }
        match clip.rect {
            Some(rect) if clip.inverse => ClipFilter::InverseRect(rect),
            Some(rect) => ClipFilter::Rect(rect),
            None => ClipFilter::None,
        }
    }
}

const CACHE_LIMIT: usize = 1024;
const CACHE_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_FRAME_MASK_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_IMAGES: usize = 8192;
const MAX_GLYPHS_PER_FRAME: usize = 2048;

#[derive(Clone)]
struct RawMasks {
    fill: Mask,
    outline: Mask,
}

#[derive(Clone)]
struct RunMasks {
    fill: Mask,
    outline: Mask,
    shadow: Mask,
}

/// A cached run bitmap plus the position it was rasterized at. Moving text reuses the shape and
/// shifts it by the difference in 1/64 px, like libass shifts its shadow bitmaps.
#[derive(Clone)]
struct CachedRun {
    masks: RunMasks,
    origin_x: f64,
    origin_y: f64,
}

fn subpixel_phase(value: f64) -> u8 {
    ((value * 64.0).round() as i64).rem_euclid(64) as u8
}

fn shift_run_masks(masks: &RunMasks, dx: f64, dy: f64) -> RunMasks {
    if dx == 0.0 && dy == 0.0 {
        return masks.clone();
    }
    RunMasks {
        fill: shift_quantized(&masks.fill, dx, dy),
        outline: shift_quantized(&masks.outline, dx, dy),
        shadow: shift_quantized(&masks.shadow, dx, dy),
    }
}

/// Key of a combined run bitmap. Glyph keys already carry every transform parameter, so the
/// vector plus the two boolean flags libass derives from colours identifies the bitmap exactly.
#[derive(Clone, PartialEq, Eq, Hash)]
struct RunKey {
    glyphs: Vec<GlyphKey>,
    flags: u8,
    /// Run-level style. These only affect the combined bitmap (border/shadow shift, Gaussian and
    /// box blur), not the per-glyph raw masks, so they stay out of `GlyphKey`.
    shadow_x: u64,
    shadow_y: u64,
    blur: u64,
    bevel: u8,
    /// Subpixel phase of the run origin, in 1/64 px. Glyph keys are relative, but coverage
    /// depends on where the outlines land inside the pixel grid. Keeping the phase in the key
    /// means a cached bitmap is only ever reused at the same phase, and then the remaining
    /// translation is a whole number of pixels: no subpixel resampling of cached content.
    phase_x: u8,
    phase_y: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    font: u32,
    glyph: u32,
    bold_weight: u16,
    italic: bool,
    underline: bool,
    strikeout: bool,
    vertical: bool,
    size: u64,
    advance: u64,
    x: u64,
    y: u64,
    center_x: u64,
    center_y: u64,
    scale_x: u64,
    scale_y: u64,
    rotate_x: u64,
    rotate_y: u64,
    rotate_z: u64,
    shear_x: u64,
    shear_y: u64,
    asc: u64,
    border_x: u64,
    border_y: u64,
    /// Only presence matters to the raw mask: an opaque box grows its minimum border when any
    /// shadow is set.
    has_shadow: bool,
    border_style: i32,
    pbo: u64,
    drawing: u64,
    drawing_scale: u32,
}

/// Quantizes a position to 1/64 px, the precision both the rasterizer and libass use. Keying on
/// the quantized value keeps a translating glyph's key stable: `(x + dx) - (origin + dx)` is not
/// always bit-identical to `x - origin` in floating point, and the raw bit pattern made moving
/// signs miss their cache every frame.
fn position_key(value: f64) -> u64 {
    (value * 64.0).round().clamp(-1.0e12, 1.0e12) as i64 as u64
}

impl GlyphKey {
    /// Key of a glyph at a position relative to its run origin. Absolute translation then does
    /// not invalidate the combined run bitmap.
    fn relative(glyph: &GlyphLayout, origin_x: f64, origin_y: f64) -> Self {
        let mut key = GlyphKey::new(glyph);
        key.x = position_key(glyph.x - origin_x);
        key.y = position_key(glyph.y - origin_y);
        // The rotation origin moves with the event too; keep it relative for the same reason.
        key.center_x = position_key(glyph.center_x - origin_x);
        key.center_y = position_key(glyph.center_y - origin_y);
        key
    }

    fn new(glyph: &GlyphLayout) -> Self {
        GlyphKey {
            font: glyph.font.order,
            glyph: glyph.glyph_id,
            bold_weight: glyph.bold_weight,
            italic: glyph.italic,
            underline: glyph.underline,
            strikeout: glyph.strikeout,
            vertical: glyph.vertical,
            size: glyph.size.to_bits(),
            advance: glyph.advance.to_bits(),
            x: position_key(glyph.x),
            y: position_key(glyph.y),
            center_x: position_key(glyph.center_x),
            center_y: position_key(glyph.center_y),
            scale_x: glyph.scale_x.to_bits(),
            scale_y: glyph.scale_y.to_bits(),
            rotate_x: glyph.rotate_x.to_bits(),
            rotate_y: glyph.rotate_y.to_bits(),
            rotate_z: glyph.rotate_z.to_bits(),
            shear_x: glyph.shear_x.to_bits(),
            shear_y: glyph.shear_y.to_bits(),
            asc: glyph.asc.to_bits(),
            border_x: glyph.border.0.to_bits(),
            border_y: glyph.border.1.to_bits(),
            has_shadow: glyph.shadow.0 != 0.0 || glyph.shadow.1 != 0.0,
            border_style: glyph.border_style,
            pbo: glyph.pbo.to_bits(),
            drawing: glyph
                .drawing
                .as_ref()
                .map_or(0, |drawing| Arc::as_ptr(drawing) as usize as u64),
            drawing_scale: glyph.drawing_scale,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ClipKey {
    commands: String,
    scale: u32,
    frame_w: u32,
    frame_h: u32,
}

/// Reproduces `FT_Outline_Embolden`, the routine libass uses for synthetic bold.
///
/// FreeType walks each contour, normalizes the incoming and outgoing segment directions and
/// shifts the run of points between every pair of corners along the lateral bisector, restricted
/// so that collapsing segments cannot overshoot. `strength` is the per-side displacement in output
/// pixels: libass passes `floor(em_size)` in 26.6 units, FreeType halves that with integer
/// truncation, and the result is `floor(floor(em_size) / 2) / 64` pixels.
fn embolden_outline(outline: &mut Outline, strength: f64) {
    if !strength.is_finite() || strength <= 0.0 {
        return;
    }
    let xstrength = strength;
    let ystrength = strength;
    let mut points: Vec<Point> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for contour in &outline.contours {
        let first = points.len();
        // Work in the font's y-up space, exactly like `FT_Outline_Embolden`.
        points.push(Point::new(contour.start.x, -contour.start.y));
        for segment in &contour.segments {
            let mut push = |point: Point| points.push(Point::new(point.x, -point.y));
            match *segment {
                Segment::Line { to } => push(to),
                Segment::Quad { control, to } => {
                    push(control);
                    push(to);
                }
                Segment::Cubic {
                    control1,
                    control2,
                    to,
                } => {
                    push(control1);
                    push(control2);
                    push(to);
                }
            }
        }
        if points.len() > first {
            ranges.push((first, points.len() - 1));
        }
    }
    if ranges.is_empty() {
        return;
    }
    // `FT_Outline_Get_Orientation`: negative area is TrueType winding, positive PostScript.
    let mut area = 0.0f64;
    for &(first, last) in &ranges {
        let mut previous = last;
        for index in first..=last {
            area += (points[index].y - points[previous].y) * (points[index].x + points[previous].x);
            previous = index;
        }
    }
    if area == 0.0 || !area.is_finite() {
        return;
    }
    let truetype = area < 0.0;
    for &(first, last) in &ranges {
        let next = |index: usize| if index < last { index + 1 } else { first };
        let (mut in_x, mut in_y) = (0.0f64, 0.0f64);
        let mut l_in = 0.0f64;
        let (mut anchor_x, mut anchor_y, mut l_anchor) = (0.0f64, 0.0f64, 0.0f64);
        let mut i = last;
        let mut j = first;
        let mut k: i64 = -1;
        while j != i && i as i64 != k {
            let (out_x, out_y, l_out);
            if j as i64 != k {
                let dx = points[j].x - points[i].x;
                let dy = points[j].y - points[i].y;
                let length = (dx * dx + dy * dy).sqrt();
                if length == 0.0 {
                    j = next(j);
                    continue;
                }
                out_x = dx / length;
                out_y = dy / length;
                l_out = length;
            } else {
                out_x = anchor_x;
                out_y = anchor_y;
                l_out = l_anchor;
            }
            if l_in != 0.0 {
                if k < 0 {
                    k = i as i64;
                    anchor_x = in_x;
                    anchor_y = in_y;
                    l_anchor = l_in;
                }
                let d = in_x * out_x + in_y * out_y;
                let (mut shift_x, mut shift_y);
                if d > -0.9375 {
                    let d = d + 1.0;
                    shift_x = in_y + out_y;
                    shift_y = in_x + out_x;
                    if truetype {
                        shift_x = -shift_x;
                    } else {
                        shift_y = -shift_y;
                    }
                    let mut q = out_x * in_y - out_y * in_x;
                    if truetype {
                        q = -q;
                    }
                    let l = l_in.min(l_out);
                    if xstrength * q <= l * d {
                        shift_x = shift_x * xstrength / d;
                    } else {
                        shift_x = shift_x * l / q;
                    }
                    if ystrength * q <= l * d {
                        shift_y = shift_y * ystrength / d;
                    } else {
                        shift_y = shift_y * l / q;
                    }
                } else {
                    shift_x = 0.0;
                    shift_y = 0.0;
                }
                let mut index = i;
                while index != j {
                    points[index].x += xstrength + shift_x;
                    points[index].y += ystrength + shift_y;
                    index = next(index);
                }
                i = j;
            } else {
                i = j;
            }
            in_x = out_x;
            in_y = out_y;
            l_in = l_out;
            j = next(j);
        }
    }
    let mut index = 0usize;
    let restore = |point: Point| Point::new(point.x, -point.y);
    for contour in &mut outline.contours {
        contour.start = restore(points[index]);
        index += 1;
        for segment in &mut contour.segments {
            match segment {
                Segment::Line { to } => {
                    *to = restore(points[index]);
                    index += 1;
                }
                Segment::Quad { control, to } => {
                    *control = restore(points[index]);
                    *to = restore(points[index + 1]);
                    index += 2;
                }
                Segment::Cubic {
                    control1,
                    control2,
                    to,
                } => {
                    *control1 = restore(points[index]);
                    *control2 = restore(points[index + 1]);
                    *to = restore(points[index + 2]);
                    index += 3;
                }
            }
        }
    }
}

fn synthetic_bold(glyph: &GlyphLayout) -> bool {
    !glyph.font.bold && i32::from(glyph.bold_weight) > i32::from(glyph.font.weight) + 150
}

fn synthetic_italic(glyph: &GlyphLayout) -> bool {
    glyph.italic && !glyph.font.italic
}

fn shear_outline(outline: &mut Outline, slant: f64) {
    let shift = |point: &mut Point| point.x += slant * point.y;
    for contour in &mut outline.contours {
        shift(&mut contour.start);
        for segment in &mut contour.segments {
            match segment {
                Segment::Line { to } => shift(to),
                Segment::Quad { control, to } => {
                    shift(control);
                    shift(to);
                }
                Segment::Cubic {
                    control1,
                    control2,
                    to,
                } => {
                    shift(control1);
                    shift(control2);
                    shift(to);
                }
            }
        }
    }
}

enum RawOutline {
    Font(Arc<Outline>),
    Drawing(Arc<Drawing>),
}

/// Shared outline reference fetched serially from the layout engine's cache. All cloning,
/// synthetic bold/italic, rotation, underline/strikeout, and matrix computation run on workers.
struct RawPreparedGlyph {
    outline: RawOutline,
    em_ratio: Option<f64>,
}

fn prepare_glyph(engine: &mut LayoutEngine, glyph: &GlyphLayout) -> Option<RawPreparedGlyph> {
    if !glyph.size.is_finite() || glyph.size > 1024.0 {
        return None;
    }
    if let Some(drawing) = &glyph.drawing {
        return Some(RawPreparedGlyph {
            outline: RawOutline::Drawing(Arc::clone(drawing)),
            em_ratio: None,
        });
    }
    if glyph.size <= 0.0 {
        return None;
    }
    let outline = engine.glyph_outline(&glyph.font, glyph.glyph_id, glyph.size)?;
    let em_ratio = if synthetic_bold(glyph) {
        Some(engine.em_ratio(&glyph.font).unwrap_or(1.0))
    } else {
        None
    };
    Some(RawPreparedGlyph {
        outline: RawOutline::Font(outline),
        em_ratio,
    })
}

fn rasterize_glyph(glyph: &GlyphLayout, scales: Scales, raw: &RawPreparedGlyph) -> RawMasks {
    let empty = RawMasks {
        fill: Mask::empty(),
        outline: Mask::empty(),
    };
    let distance = 20000.0 * scales.blur_y;
    let (mut outline, transform) = match &raw.outline {
        RawOutline::Drawing(drawing) => {
            let shift = glyph.drawing_scale.saturating_sub(1).min(60);
            let unit = 1.0 / (1u64 << shift) as f64;
            let scale_x = glyph.scale_x * unit * scales.screen_x;
            let scale_y = glyph.scale_y * unit * scales.screen_y;
            let asc_units = drawing.height - glyph.pbo;
            let transform = Transform {
                scale_x,
                scale_y,
                offset_y: -asc_units * scale_y,
                x: glyph.x,
                y: glyph.y,
                center_x: glyph.center_x,
                center_y: glyph.center_y,
                ascender: glyph.asc,
                frx: glyph.rotate_x,
                fry: glyph.rotate_y,
                frz: glyph.rotate_z,
                fax: glyph.shear_x,
                fay: glyph.shear_y,
                distance,
            };
            (drawing.outline.clone(), transform)
        }
        RawOutline::Font(font_outline) => {
            let transform = Transform {
                scale_x: glyph.scale_x,
                scale_y: glyph.scale_y,
                offset_y: 0.0,
                x: glyph.x,
                y: glyph.y,
                center_x: glyph.center_x,
                center_y: glyph.center_y,
                ascender: glyph.asc,
                frx: glyph.rotate_x,
                fry: glyph.rotate_y,
                frz: glyph.rotate_z,
                fax: glyph.shear_x,
                fay: glyph.shear_y,
                distance,
            };
            ((**font_outline).clone(), transform)
        }
    };
    let matrix = transform.matrix();
    if matrix.iter().flatten().any(|value| !value.is_finite()) {
        return empty;
    }
    if glyph.drawing.is_none() && synthetic_italic(glyph) {
        // libass shears a face without an italic style: 10 degrees for PostScript outlines and
        // the GDI-matching 18.77 degrees otherwise.
        let slant = if glyph.font.postscript_outlines {
            0.176_326_97
        } else {
            0.339_292_6
        };
        shear_outline(&mut outline, slant);
    }
    if glyph.drawing.is_none() && synthetic_bold(glyph) {
        // libass calls `FT_Outline_Embolden` with `FT_MulFix(upem, y_scale) / 64`, i.e. one
        // pixel of total width per 64 pixels of em size. The em is `size * upem / (asc - desc)`,
        // not the requested size.
        let ratio = raw.em_ratio.unwrap_or(1.0);
        let strength = (glyph.size * ratio).floor();
        let per_side = (strength / 2.0).floor() / 64.0;
        embolden_outline(&mut outline, per_side);
    }
    if glyph.drawing.is_none() && glyph.vertical {
        let adv_local = glyph.advance / glyph.scale_x.abs().max(1e-4);
        let asc_local = glyph.asc / glyph.scale_y.abs().max(1e-4);
        let desc_local = glyph.desc / glyph.scale_y.abs().max(1e-4);
        rotate_outline_ccw90(
            &mut outline,
            adv_local * 0.5,
            (desc_local - asc_local) * 0.5,
        );
    }
    if glyph.drawing.is_none() && (glyph.underline || glyph.strikeout) {
        let adv_local = glyph.advance / glyph.scale_x.abs().max(1e-4);
        let asc_local = glyph.asc / glyph.scale_y.abs().max(1e-4);
        let desc_local = glyph.desc / glyph.scale_y.abs().max(1e-4);
        let thickness = (glyph.size / 18.0).max(1.0);
        if adv_local > 0.0 {
            if glyph.underline {
                let y0 = desc_local * 0.35;
                push_rect_contour(&mut outline, 0.0, y0, adv_local, y0 + thickness);
            }
            if glyph.strikeout {
                let y0 = -asc_local * 0.30 - thickness * 0.5;
                push_rect_contour(&mut outline, 0.0, y0, adv_local, y0 + thickness);
            }
        }
    }
    // libass's `RASTERIZER_PRECISION` is 16/64 px, so a spline error of 0.25 is the reference
    // tessellation. Finer points only added edges and made the exact area pass slower.
    let polylines = outline.transform_and_flatten(&matrix, 0.25);
    // A space has no ink but still carries its part of the opaque box.
    if polylines.is_empty() && glyph.border_style != 3 {
        return empty;
    }
    let border_x = glyph.border.0.max(0.0) * scales.border_x;
    let border_y = glyph.border.1.max(0.0) * scales.border_y;
    let has_border = border_x > 0.0 || border_y > 0.0;
    let has_shadow = glyph.shadow.0 != 0.0 || glyph.shadow.1 != 0.0;
    if glyph.border_style == 3 {
        // libass's `draw_opaque_box`: the glyph keeps its own fill and the box is its border,
        // transformed by the glyph's 3D/rotation/shear matrix.
        let fill = if polylines.is_empty() {
            Mask::empty()
        } else {
            rasterize(&polylines, 0)
        };
        // VSFilter double-scales the opaque box border and never lets it fall below 1 px.
        let bx = if has_border || has_shadow {
            (border_x * glyph.scale_x).max(1.0)
        } else {
            0.0
        };
        let by = if has_border || has_shadow {
            (border_y * glyph.scale_y).max(1.0)
        } else {
            0.0
        };
        let outline = if bx > 0.0 || by > 0.0 {
            let rotated_or_sheared = glyph.rotate_x != 0.0
                || glyph.rotate_y != 0.0
                || glyph.rotate_z != 0.0
                || glyph.shear_x != 0.0
                || glyph.shear_y != 0.0;
            if rotated_or_sheared && glyph.scale_x.abs() > 1e-4 && glyph.scale_y.abs() > 1e-4 {
                let bx_local = bx / glyph.scale_x.abs();
                let by_local = by / glyph.scale_y.abs();
                let adv_local = glyph.advance.max(1.0) / glyph.scale_x.abs();
                let asc_local = glyph.asc / glyph.scale_y.abs();
                let desc_local = glyph.desc / glyph.scale_y.abs();
                let mut box_outline = Outline {
                    contours: Vec::new(),
                };
                push_rect_contour(
                    &mut box_outline,
                    -bx_local,
                    -asc_local - by_local,
                    adv_local + bx_local,
                    desc_local + by_local,
                );
                let box_poly = box_outline.transform_and_flatten(&matrix, 0.25);
                rasterize(&box_poly, 0)
            } else {
                let x0 = glyph.x;
                let x1 = glyph.x + glyph.advance.max(1.0);
                let y0 = glyph.y - glyph.asc;
                let y1 = glyph.y + glyph.desc;
                rect_mask(x0 - bx, y0 - by, x1 + bx, y1 + by)
            }
        } else {
            Mask::empty()
        };
        return RawMasks { fill, outline };
    }
    let fill = rasterize(&polylines, 0);
    let outline = if has_border {
        // libass rasterizes the outward and inward stroke in one nonzero-winding pass. The
        // inward contour has the same winding and lies inside the outward one, so the result is
        // the solid dilated glyph; `ass_fix_outline` later removes the half of the border that
        // overlaps the fill when the fill is not already part of the border.
        let stroke = if glyph.drawing.is_none() {
            stroke_font_outline
        } else {
            stroke_signed
        };
        rasterize(&stroke(&polylines, border_x, border_y, 1.0), 0)
    } else {
        fill.clone()
    };
    RawMasks { fill, outline }
}

const FILL_IN_BORDER: u8 = 1;
const FILL_IN_SHADOW: u8 = 2;
const NONZERO_SHADOW: u8 = 4;
const NONZERO_BORDER: u8 = 8;

/// The filter flags of libass's `render_and_combine_glyphs`.
///
/// They use the colours *before* the fade multiplier and also look at `fade == 0`; keying them on
/// the faded alpha (as an earlier version did) rebuilt every run bitmap on every fade frame.
fn run_flags(glyph: &GlyphLayout) -> u8 {
    let style_3 = glyph.border_style == 3;
    let has_border = glyph.border.0 > 0.0 || glyph.border.1 > 0.0;
    let has_shadow = glyph.shadow.0 != 0.0 || glyph.shadow.1 != 0.0;
    let karaoke = matches!(
        glyph.karaoke.kind,
        Some(rpv_ass::KaraokeKind::Sweep) | Some(rpv_ass::KaraokeKind::Outline)
    );
    let mut flags = 0u8;
    if has_border {
        flags |= NONZERO_BORDER;
    }
    if has_shadow {
        flags |= NONZERO_SHADOW;
    }
    if has_shadow && (karaoke || glyph.pre_fade_alpha[0] != 0xFF || style_3) {
        flags |= FILL_IN_SHADOW;
    }
    if (has_border
        && glyph.pre_fade_alpha[0] == 0
        && glyph.pre_fade_alpha[1] == 0
        && glyph.fade == 0)
        || style_3
    {
        flags |= FILL_IN_BORDER;
    }
    if !has_border && flags & FILL_IN_SHADOW == 0 {
        flags &= !NONZERO_SHADOW;
    }
    flags
}

/// Adds same-position masks with saturation, like libass's `ass_add_bitmaps`.
fn combine_masks(masks: &[&Mask]) -> Mask {
    let mut x0 = i32::MAX;
    let mut y0 = i32::MAX;
    let mut x1 = i32::MIN;
    let mut y1 = i32::MIN;
    for mask in masks {
        if mask.is_empty() {
            continue;
        }
        x0 = x0.min(mask.x);
        y0 = y0.min(mask.y);
        x1 = x1.max(mask.right());
        y1 = y1.max(mask.bottom());
    }
    if x0 >= x1 || y0 >= y1 {
        return Mask::empty();
    }
    let w = (x1 - x0) as u32;
    let h = (y1 - y0) as u32;
    if u64::from(w) * u64::from(h) > 16 * 1024 * 1024 {
        return Mask::empty();
    }
    let mut data = vec![0u8; w as usize * h as usize];
    for mask in masks {
        if mask.is_empty() {
            continue;
        }
        for row in 0..mask.h as usize {
            let dst = (mask.y + row as i32 - y0) as usize * w as usize + (mask.x - x0) as usize;
            let src = row * mask.stride as usize;
            for col in 0..mask.w as usize {
                let value = data[dst + col].saturating_add(mask.data[src + col]);
                data[dst + col] = value;
            }
        }
    }
    Mask::from_vec(x0, y0, w, h, data)
}

/// Combines every glyph of a run into one fill and one outline bitmap, then applies `\blur`,
/// `\be`, the shadow and `ass_fix_outline` once, exactly where libass does it.
fn build_run_masks(first: &GlyphLayout, raw: &[RawMasks], scales: Scales, flags: u8) -> RunMasks {
    let fills: Vec<&Mask> = raw.iter().map(|piece| &piece.fill).collect();
    let outlines: Vec<&Mask> = raw.iter().map(|piece| &piece.outline).collect();
    let mut fill = combine_masks(&fills);
    let mut outline = combine_masks(&outlines);

    let has_border = flags & NONZERO_BORDER != 0;
    let blur_fill = !has_border || first.border_style == 3;
    // Without a border libass sets the outline bitmap to the fill bitmap. Blurring and beveling
    // are deterministic, so one pass produces both. Running the second pass over an identical
    // copy was pure duplicate work on every borderless sign and dialogue line.
    let shared_masks = !has_border && first.border_style != 3;
    let blur = first.blur.min(100.0);
    if blur > 0.0 {
        let radius_x = blur * scales.blur_x * BLUR_RADIUS_SCALE;
        let radius_y = blur * scales.blur_y * BLUR_RADIUS_SCALE;
        let sigma_x = blur_sigma(radius_x);
        let sigma_y = blur_sigma(radius_y);
        // libass blurs the border bitmap always but the fill only when there is no border
        // (or the opaque box already replaced it). A border provides the soft edge; blurring
        // the fill too would fatten and dim every glyph.
        if blur_fill {
            fill = gaussian_blur(&fill, sigma_x, sigma_y);
        }
        outline = if shared_masks {
            fill.clone()
        } else {
            gaussian_blur(&outline, sigma_x, sigma_y)
        };
    }
    let bevel = first.bevel.min(127);
    if bevel > 0 {
        if blur_fill {
            fill = be_blur(&fill, bevel);
        }
        outline = if shared_masks {
            fill.clone()
        } else {
            be_blur(&outline, bevel)
        };
    }

    let fill_in_border = flags & FILL_IN_BORDER != 0;
    let fill_in_shadow = flags & FILL_IN_SHADOW != 0;
    let has_shadow = flags & NONZERO_SHADOW != 0;
    let mut shadow = Mask::empty();
    if has_shadow {
        // An opaque box casts its shadow even with a zero border.
        let base = if has_border || first.border_style == 3 {
            &outline
        } else {
            &fill
        };
        shadow = shift_quantized(
            base,
            first.shadow.0 * scales.border_x,
            first.shadow.1 * scales.border_y,
        );
    }
    // libass runs `ass_fix_outline` whenever neither bitmap already contains the fill. With a
    // zero-width border the outline bitmap is the fill bitmap, so it still becomes half of it;
    // skipping this left a dark halo exactly one fill wide behind borderless text.
    if first.border_style != 3 && !fill_in_border && !fill_in_shadow {
        outline.subtract_half(&fill);
    }
    // An opaque box stays the outline image, in the outline colour; its shadow, in the back
    // colour, is the same box shifted (checked against libass 0.17.4). With a zero border
    // libass draws the box only as that shadow.
    if first.border_style == 3 && !has_border {
        outline = Mask::empty();
    }
    RunMasks {
        fill,
        outline,
        shadow,
    }
}

fn rotate_outline_ccw90(outline: &mut Outline, cx: f64, cy: f64) {
    let rot = |p: &mut Point| {
        let dx = p.x - cx;
        let dy = p.y - cy;
        p.x = cx + dy;
        p.y = cy - dx;
    };
    for contour in &mut outline.contours {
        rot(&mut contour.start);
        for segment in &mut contour.segments {
            match segment {
                Segment::Line { to } => rot(to),
                Segment::Quad { control, to } => {
                    rot(control);
                    rot(to);
                }
                Segment::Cubic {
                    control1,
                    control2,
                    to,
                } => {
                    rot(control1);
                    rot(control2);
                    rot(to);
                }
            }
        }
    }
}

fn push_rect_contour(outline: &mut Outline, x0: f64, y0: f64, x1: f64, y1: f64) {
    outline.contours.push(rpv_text::outline::Contour {
        start: Point::new(x0, y0),
        segments: vec![
            Segment::Line {
                to: Point::new(x1, y0),
            },
            Segment::Line {
                to: Point::new(x1, y1),
            },
            Segment::Line {
                to: Point::new(x0, y1),
            },
            Segment::Line {
                to: Point::new(x0, y0),
            },
        ],
    });
}

fn rect_mask(x0: f64, y0: f64, x1: f64, y1: f64) -> Mask {
    let points = vec![
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x1, y1),
        Point::new(x0, y1),
    ];
    rasterize(&[points], 0)
}

#[derive(Clone)]
enum ClipFilter {
    None,
    Rect(Rect),
    InverseRect(Rect),
    Vector { mask: Mask, inverse: bool },
}

impl ClipFilter {
    fn apply(&self, mask: &mut Mask, frame_w: u32, frame_h: u32) -> bool {
        if mask.is_empty() {
            return false;
        }
        let inside_frame = mask.x >= 0
            && mask.y >= 0
            && mask.right() <= frame_w as i32
            && mask.bottom() <= frame_h as i32;
        // Most subtitle bitmaps are already inside the frame and carry no clip. Copying every
        // one of them only to discover that was the common case dominated dynamic frames.
        match self {
            ClipFilter::None => {
                if !inside_frame {
                    let Some(cropped) = mask.crop(0, 0, frame_w as i32, frame_h as i32) else {
                        return false;
                    };
                    *mask = cropped;
                }
            }
            ClipFilter::Rect(rect) => {
                if inside_frame
                    && mask.x >= rect.x
                    && mask.y >= rect.y
                    && mask.right() <= rect.right()
                    && mask.bottom() <= rect.bottom()
                {
                    return true;
                }
                let Some(cropped) = mask.crop(
                    rect.x.max(0),
                    rect.y.max(0),
                    rect.right().min(frame_w as i32),
                    rect.bottom().min(frame_h as i32),
                ) else {
                    return false;
                };
                *mask = cropped;
            }
            ClipFilter::InverseRect(rect) => {
                if !inside_frame {
                    let Some(cropped) = mask.crop(0, 0, frame_w as i32, frame_h as i32) else {
                        return false;
                    };
                    *mask = cropped;
                }
                zero_rect(mask, *rect);
            }
            ClipFilter::Vector {
                mask: clip,
                inverse,
            } => {
                if !inside_frame {
                    let Some(cropped) = mask.crop(0, 0, frame_w as i32, frame_h as i32) else {
                        return false;
                    };
                    *mask = cropped;
                }
                if *inverse {
                    mask.apply_inverse_clip(clip);
                } else {
                    mask.apply_clip(clip);
                }
            }
        }
        !mask.is_empty()
    }
}

fn zero_rect(mask: &mut Mask, rect: Rect) {
    let x0 = mask.x.max(rect.x);
    let y0 = mask.y.max(rect.y);
    let x1 = mask.right().min(rect.right());
    let y1 = mask.bottom().min(rect.bottom());
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mask_x = mask.x;
    let mask_y = mask.y;
    let stride = mask.stride as usize;
    let data = Arc::make_mut(&mut mask.data);
    for y in y0..y1 {
        let row = (y - mask_y) as usize * stride + (x0 - mask_x) as usize;
        data[row..row + (x1 - x0) as usize].fill(0);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_run(
    glyph: &GlyphLayout,
    masks: &RunMasks,
    clip: &ClipFilter,
    images: &mut Vec<Image>,
    frame_bytes: &mut usize,
    frame_w: u32,
    frame_h: u32,
    transform: Option<&ColorTransform>,
) {
    let karaoke = glyph.karaoke;
    let started = karaoke.progress >= 0.5;

    if !masks.shadow.is_empty() {
        let color = color_value(&glyph.colors[3], transform);
        push_image(
            &masks.shadow,
            color,
            clip,
            images,
            frame_bytes,
            frame_w,
            frame_h,
        );
    }
    let outline_visible = match karaoke.kind {
        Some(rpv_ass::KaraokeKind::Outline) => started,
        _ => true,
    };
    if outline_visible && !masks.outline.is_empty() {
        let color = color_value(&glyph.colors[2], transform);
        push_image(
            &masks.outline,
            color,
            clip,
            images,
            frame_bytes,
            frame_w,
            frame_h,
        );
    }
    if masks.fill.is_empty() {
        return;
    }
    match karaoke.kind {
        Some(rpv_ass::KaraokeKind::Sweep) => {
            let width = karaoke.word_right - karaoke.word_left;
            let fraction = if karaoke.reversed {
                1.0 - karaoke.progress
            } else {
                karaoke.progress
            };
            let break_x = (karaoke.word_left + width * fraction).round() as i32;
            let (left_color, right_color) = if karaoke.reversed {
                (&glyph.colors[1], &glyph.colors[0])
            } else {
                (&glyph.colors[0], &glyph.colors[1])
            };
            if let Some(left) = masks.fill.crop(i32::MIN, i32::MIN, break_x, i32::MAX) {
                push_image(
                    &left,
                    color_value(left_color, transform),
                    clip,
                    images,
                    frame_bytes,
                    frame_w,
                    frame_h,
                );
            }
            if let Some(right) = masks.fill.crop(break_x, i32::MIN, i32::MAX, i32::MAX) {
                push_image(
                    &right,
                    color_value(right_color, transform),
                    clip,
                    images,
                    frame_bytes,
                    frame_w,
                    frame_h,
                );
            }
        }
        Some(rpv_ass::KaraokeKind::Instant) | Some(rpv_ass::KaraokeKind::Outline) => {
            let color = if started {
                &glyph.colors[0]
            } else {
                &glyph.colors[1]
            };
            push_image(
                &masks.fill,
                color_value(color, transform),
                clip,
                images,
                frame_bytes,
                frame_w,
                frame_h,
            );
        }
        None => {
            push_image(
                &masks.fill,
                color_value(&glyph.colors[0], transform),
                clip,
                images,
                frame_bytes,
                frame_w,
                frame_h,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_image(
    mask: &Mask,
    color: u32,
    clip: &ClipFilter,
    images: &mut Vec<Image>,
    frame_bytes: &mut usize,
    frame_w: u32,
    frame_h: u32,
) {
    if mask.is_empty()
        || color & 0xff == 0xff
        || *frame_bytes >= MAX_FRAME_MASK_BYTES
        || images.len() >= MAX_IMAGES
    {
        return;
    }
    let mut clipped = mask.clone();
    if !clip.apply(&mut clipped, frame_w, frame_h) {
        return;
    }
    *frame_bytes = frame_bytes.saturating_add(clipped.stride as usize * clipped.h as usize);
    images.push(Image {
        x: clipped.x,
        y: clipped.y,
        w: clipped.w,
        h: clipped.h,
        stride: clipped.stride,
        mask: clipped.data.clone(),
        color,
    });
}

fn color_value(color: &Color, transform: Option<&ColorTransform>) -> u32 {
    let [r, g, b] = match transform {
        Some(t) => t.apply(color),
        None => [color.red, color.green, color.blue],
    };
    (u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | u32::from(color.alpha)
}

fn rasterize_clip(
    drawing: &crate::layout::ClipDrawing,
    scales: Scales,
    frame_w: u32,
    frame_h: u32,
) -> Option<Mask> {
    let parsed = parse_drawing(&drawing.commands)?;
    let shift = drawing.scale.saturating_sub(1).min(60);
    let unit = 1.0 / (1u64 << shift) as f64;
    let matrix = [
        [scales.screen_x * unit, 0.0, scales.offset_x],
        [0.0, scales.screen_y * unit, scales.offset_y],
        [0.0, 0.0, 1.0],
    ];
    let transformed = parsed.outline.transform(&matrix);
    // Same 1/64 px spline tolerance as glyph outlines and libass.
    let mut polylines = transformed.flatten(0.25);
    polylines.retain(|points| points.len() >= 3);
    if polylines.is_empty() {
        return None;
    }
    // Clamp the rasterizer to the frame; the drawing's own control box bounds the rest.
    let mask = crate::raster::rasterize_within(
        &polylines,
        0,
        Some((0, 0, frame_w as i32, frame_h as i32)),
    );
    // libass clips the raster to the frame; crop here so the clip lookup below is cheap.
    mask.crop(0, 0, frame_w as i32, frame_h as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FontSelector;
    use rpv_ass::parse_script;
    use std::path::Path;

    const ARIAL: &str = "/usr/share/fonts/msttcore/arial.ttf";

    fn renderer(ass: &str, width: u32, height: u32) -> Renderer {
        let script = parse_script(ass);
        let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
        renderer.set_frame_size(width, height, width, height);
        renderer
    }

    const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,32,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

    fn has_arial() -> bool {
        Path::new(ARIAL).exists()
    }

    fn assert_cache_flush_preserves_resident_glyphs(byte_limit: bool) {
        let ass = format!(
            "{HEADER}Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{{\\an7\\pos(10,10)}}A\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{{\\an7\\pos(10,10)}}AB\n"
        );
        let mut warm = renderer(&ass, 384, 288);
        assert!(!warm.render(100).images.is_empty());
        if byte_limit {
            // Model other cached glyphs filling the budget without allocating 256 MiB in a test.
            warm.cache.bytes = CACHE_BYTES;
        } else {
            let mut key = warm.cache.keys().next().unwrap().clone();
            for glyph in 10000..10000 + CACHE_LIMIT as u32 {
                key.glyph = glyph;
                if warm.cache.len() == CACHE_LIMIT {
                    break;
                }
                warm.cache.insert(
                    key.clone(),
                    RawMasks {
                        fill: Mask::empty(),
                        outline: Mask::empty(),
                    },
                    0,
                    CACHE_LIMIT,
                    CACHE_BYTES,
                );
            }
        }
        let expected = renderer(&ass, 384, 288).render(1100);
        let actual = warm.render(1100);
        assert_eq!(actual.images.len(), expected.images.len());
        assert!(
            actual
                .images
                .iter()
                .zip(expected.images.iter())
                .all(|(a, b)| a.same(b)),
            "a resident glyph disappeared when the cache was flushed"
        );
        assert!(warm.cache.len() <= CACHE_LIMIT);
        assert!(warm.cache.bytes <= CACHE_BYTES);
    }
    #[test]
    fn cache_byte_eviction_preserves_glyphs_needed_by_the_current_run() {
        assert_cache_flush_preserves_resident_glyphs(true);
    }
    #[test]
    fn cache_count_eviction_preserves_glyphs_needed_by_the_current_run() {
        assert_cache_flush_preserves_resident_glyphs(false);
    }

    #[test]
    fn one_large_frame_cannot_overfill_the_raw_glyph_cache() {
        let ass = format!(
            "{HEADER}Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{{\\an7\\q2\\pos(10,10)}}{}\n",
            "A".repeat(2048)
        );
        let mut r = renderer(&ass, 384, 288);
        assert!(!r.render(100).images.is_empty());
        assert!(
            r.cache.len() <= CACHE_LIMIT,
            "{} cached glyphs",
            r.cache.len()
        );
        assert!(r.cache.bytes <= CACHE_BYTES);
    }

    #[test]
    fn clip_cache_bounds_entries_and_bytes_with_lru_eviction() {
        let mut clips = LruMap::new();
        for idx in 0..=CACHE_LIMIT {
            clips.insert(idx, Some(idx), 1024, CACHE_LIMIT, CACHE_BYTES);
        }
        assert_eq!(clips.len(), CACHE_LIMIT);
        assert!(!clips.contains_key(&0));
        assert!(clips.get(&1).is_some());
        clips.insert(CACHE_LIMIT + 1, Some(0), 1024, CACHE_LIMIT, CACHE_BYTES);
        assert!(clips.contains_key(&1));
        assert!(!clips.contains_key(&2));
        assert!(clips.bytes <= CACHE_BYTES);
    }

    #[test]
    fn parallel_run_with_nested_gaussian_blur_does_not_deadlock() {
        let src = Arc::new(
            (0..600 * 200)
                .map(|i| {
                    if (i % 600) > 50 && (i % 600) < 550 {
                        200u8
                    } else {
                        0u8
                    }
                })
                .collect::<Vec<_>>(),
        );
        let mask = Mask {
            x: 0,
            y: 0,
            w: 600,
            h: 200,
            stride: 600,
            data: src,
        };
        let items: Vec<_> = (0..12).map(|i| (i, mask.clone())).collect();
        let results = parallel_run(items, |(i, m)| {
            crate::raster::set_blur_threads(3);
            let blurred = gaussian_blur(&m, 6.0, 6.0);
            (i, blurred.w, blurred.h)
        });
        assert_eq!(results.len(), 12);
        for (idx, (got_idx, w, h)) in results.into_iter().enumerate() {
            assert_eq!(idx, got_idx);
            assert!(w > 600 && h > 200);
        }
    }

    #[test]
    fn a_white_glyph_produces_a_white_fill_image() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(!frame.images.is_empty());
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .expect("white fill image");
        assert!(fill.w > 4 && fill.h > 4);
        assert!(fill.mask.contains(&255));
    }

    #[test]
    fn the_border_adds_a_black_image_behind_the_fill() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(
            frame.images.iter().any(|image| image.color == 0),
            "expected the black outline image"
        );
    }

    #[test]
    fn a_shadow_is_a_shifted_copy_of_the_border() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\shad5}}A"),
            384,
            288,
        );
        let frame = renderer.render(1500);
        let shadow = frame
            .images
            .iter()
            .find(|image| image.color == 0x0000_0080)
            .expect("shadow image");
        let outline = frame
            .images
            .iter()
            .find(|image| image.color == 0)
            .expect("outline image");
        assert!(shadow.x > outline.x && shadow.y > outline.y);
    }

    #[test]
    fn a_vector_drawing_renders_without_a_font_glyph() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!(
                "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\p1\\an7\\pos(10,10)}}m 0 0 l 60 0 60 40 0 40"
            ),
            384,
            288,
        );
        let frame = renderer.render(1500);
        assert!(!frame.images.is_empty(), "the rectangle must be drawn");
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .unwrap();
        assert!(fill.w > 40 && fill.h > 20, "{fill:?}");
    }

    #[test]
    fn karaoke_sweep_splits_the_fill_and_changes_colour() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{{\\kf200}}ab"),
            384,
            288,
        );
        let at_start = renderer.render(1000);
        assert!(
            at_start
                .images
                .iter()
                .all(|image| image.color != 0xffff_ff00)
        );
        let half = renderer.render(2000);
        let primary = half
            .images
            .iter()
            .filter(|image| image.color == 0xffff_ff00)
            .count();
        let secondary = half
            .images
            .iter()
            .filter(|image| image.color == 0xff00_0000)
            .count();
        assert_eq!(primary, 1, "{:?}", half.images);
        assert_eq!(secondary, 1, "{:?}", half.images);
    }

    #[test]
    fn changed_is_false_for_a_repeated_instant_and_true_for_a_new_one() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let mut renderer = renderer(
            &format!("{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A"),
            384,
            288,
        );
        let first = renderer.render(1500);
        assert!(first.changed);
        let second = renderer.render(1500);
        assert!(!second.changed);
        let third = renderer.render(4000);
        assert!(third.changed);
        assert!(third.images.is_empty());
    }

    #[test]
    fn border_style_three_draws_a_box_around_the_glyph() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let script = HEADER.replace(
            "100,100,0,0,1,2,0,2,10,10,10,1",
            "100,100,0,0,3,4,0,2,10,10,10,1",
        ) + "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,A";
        let mut renderer = renderer(&script, 384, 288);
        let frame = renderer.render(1500);
        let fill = frame
            .images
            .iter()
            .find(|image| image.color == 0xffff_ff00)
            .expect("glyph fill");
        // libass 0.17 draws the box as the outline image, in the outline colour; with no
        // shadow offset there is no shadow box.
        let box_border = frame
            .images
            .iter()
            .find(|image| image.color == 0x0000_0000)
            .expect("box in the outline colour");
        assert!(!frame.images.iter().any(|image| image.color == 0x0000_0080));
        assert!(
            box_border.w > fill.w + 2 && box_border.h > fill.h + 2,
            "the box border must surround the fill: {box_border:?} vs {fill:?}"
        );
    }

    #[test]
    fn a_rectangle_clip_removes_pixels_outside_it() {
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let script = format!(
            "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\an7\\pos(10,10)\\clip(20,20,40,60)}}MMMM"
        );
        let mut renderer = renderer(&script, 384, 288);
        let frame = renderer.render(1500);
        for image in frame.images.iter() {
            assert!(image.x >= 20 && image.x + image.w as i32 <= 40, "{image:?}");
            assert!(image.y >= 20 && image.y + image.h as i32 <= 60, "{image:?}");
        }
    }

    #[test]
    fn glyph_key_distinguishes_bold_italic_underline_strikeout_and_vertical() {
        if !has_arial() {
            return;
        }
        let script = format!(
            "{HEADER}\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\an7\\pos(10,10)}}A\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\an7\\pos(10,10)\\b1\\i1\\u1\\s1}}A\n"
        );
        let mut engine =
            LayoutEngine::new(&rpv_ass::parse_script(&script), FontSelector::new(&[], &[]));
        let frame = engine.layout(1500);
        let k0 = GlyphKey::new(&frame.events[0].glyphs[0]);
        let k1 = GlyphKey::new(&frame.events[1].glyphs[0]);
        assert_ne!(k0, k1);
    }

    #[test]
    fn high_bevel_spreads_beyond_eight_and_rotated_opaque_box_transforms() {
        let box_mask = rect_mask(50.0, 50.0, 60.0, 60.0);
        let be8 = be_blur(&box_mask, 8);
        let be24 = be_blur(&box_mask, 24);
        assert!(
            be24.w > be8.w && be24.h > be8.h,
            "\\be24 must spread wider than \\be8: {}x{} vs {}x{}",
            be24.w,
            be24.h,
            be8.w,
            be8.h
        );
        if has_arial() {
            let script = format!(
                "{HEADER}Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{{\\an7\\pos(100,100)\\bord4\\frz45}}MMM"
            )
            .replace(",1,2,0,2,", ",3,4,0,2,");
            let mut r = renderer(&script, 384, 288);
            let frame = r.render(1500);
            let box_img = frame
                .images
                .iter()
                .find(|img| img.color == 0x0000_0000)
                .expect("rotated opaque box");
            // A 45-degree rotated wide box grows significantly taller than an unrotated line.
            assert!(box_img.h > 35, "rotated box too flat: {box_img:?}");
        }
    }

    #[test]
    fn ycbcr_matrix_transforms_mismatched_colors_and_preserves_identity_and_alpha() {
        let red = Color {
            red: 255,
            green: 0,
            blue: 0,
            alpha: 0x34,
        };
        let green = Color {
            red: 0,
            green: 255,
            blue: 0,
            alpha: 0x12,
        };
        assert!(
            ColorTransform::from_matrices(Some(YcbcrMatrix::Tv709), Some(YcbcrMatrix::Tv709))
                .is_none()
        );
        assert!(
            ColorTransform::from_matrices(Some(YcbcrMatrix::None), Some(YcbcrMatrix::Tv709))
                .is_none()
        );
        assert!(ColorTransform::from_matrices(None, Some(YcbcrMatrix::Tv709)).is_none());
        assert!(
            ColorTransform::from_matrices(Some(YcbcrMatrix::Tv601), Some(YcbcrMatrix::Unknown))
                .is_none()
        );
        assert_eq!(color_value(&red, None), 0xFF00_0034);

        let t601_709 =
            ColorTransform::from_matrices(Some(YcbcrMatrix::Tv601), Some(YcbcrMatrix::Tv709))
                .expect("TV.601 -> TV.709 transform");
        let shifted_red = color_value(&red, Some(&t601_709));
        let sr = (shifted_red >> 24) & 0xff;
        let sg = (shifted_red >> 16) & 0xff;
        let sb = (shifted_red >> 8) & 0xff;
        let sa = shifted_red & 0xff;
        assert_eq!(sr, 255);
        assert!((20..=30).contains(&sg), "unexpected shifted red G={sg}");
        assert!(sb <= 10, "unexpected shifted red B={sb}");
        assert_eq!(sa, 0x34);

        let shifted_green = color_value(&green, Some(&t601_709));
        let gg = (shifted_green >> 16) & 0xff;
        assert!(
            gg < 255,
            "TV.601 -> TV.709 green should shift down, got {gg}"
        );
        assert_eq!(shifted_green & 0xff, 0x12);

        let tpc_tv =
            ColorTransform::from_matrices(Some(YcbcrMatrix::Pc601), Some(YcbcrMatrix::Tv709))
                .expect("PC.601 -> TV.709 transform");
        let black = Color {
            red: 0,
            green: 0,
            blue: 0,
            alpha: 0,
        };
        assert_eq!(color_value(&black, Some(&tpc_tv)), 0x0000_0000);
        let mid_gray = Color {
            red: 128,
            green: 128,
            blue: 128,
            alpha: 0x05,
        };
        let shifted_gray = color_value(&mid_gray, Some(&tpc_tv));
        let gr = (shifted_gray >> 24) & 0xff;
        assert!(
            gr > 128 && gr < 145,
            "PC -> TV mid-gray should brighten slightly, got {gr}"
        );
        assert_eq!(shifted_gray & 0xff, 0x05);
    }

    #[test]
    fn parallel_render_is_bit_exact_with_single_threaded_across_dense_script() {
        let script_text = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 1280
PlayResY: 720
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans,42,&H00FFFFFF,&H0000FFFF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,2,2,20,20,20,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(320,100)\\blur2.0\\kf20}Ka{\\kf25}ra{\\kf30}oke {\\kf20}test
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(320,160)\\be3\\b1\\i1}Synthetic bold italic line
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\move(100,220,220,260,0,2000)\\blur1.5}Moving blurred sign
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\move(600,220,760,240,0,2000)\\clip(m 550 180 l 820 180 820 310 550 310)}Vector clipped sign
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(640,340)\\iclip(m 610 310 l 670 310 670 370 610 370)}Inverse clip line
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(640,410)}שלום (world) 12:30 כאן
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(640,470)}مرحبا {\\c&H0000FF&}بالعالم 1,000
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(220,520)\\u1\\s1}Underlined strikeout
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(640,560)\\p1}m 0 0 l 120 0 120 40 0 40{\\p0}
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(950,120)\\frz15}Rotated text A
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(950,200)\\blur5.0\\move(950,200,980,210,0,2000)}Smooth blur move
Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{\\pos(950,300)}Dense overlapping 12
";
        let script = rpv_ass::parse_script(script_text);
        let fonts = FontSelector::new(&[], &script.fonts);
        let mut serial_renderer = Renderer::new(&script, fonts.clone());
        serial_renderer.set_frame_size(1280, 720, 1280, 720);
        let mut parallel_renderer = Renderer::new(&script, fonts);
        parallel_renderer.set_frame_size(1280, 720, 1280, 720);

        // Render 3 timestamps to cover cold miss, cache-hit shift_run_masks, and karaoke progress.
        for time_ms in [100i64, 500, 1200] {
            let expected = crate::raster::with_single_thread(|| serial_renderer.render(time_ms));
            let actual = parallel_renderer.render(time_ms);
            assert!(
                !expected.images.is_empty(),
                "expected visible images at {time_ms} ms"
            );
            assert_eq!(
                expected.images.len(),
                actual.images.len(),
                "image count mismatch at {time_ms} ms"
            );
            for (idx, (a, b)) in expected.images.iter().zip(actual.images.iter()).enumerate() {
                assert_eq!(
                    (a.x, a.y, a.w, a.h, a.stride, a.color),
                    (b.x, b.y, b.w, b.h, b.stride, b.color),
                    "image {idx} metadata mismatch at {time_ms} ms"
                );
                assert_eq!(
                    a.mask.as_slice(),
                    b.mask.as_slice(),
                    "image {idx} mask bytes mismatch at {time_ms} ms"
                );
            }
        }
    }

    #[test]
    fn letterbox_margins_drop_dialogue_into_bar_while_keeping_pos_on_video() {
        let ass = format!(
            "{HEADER}\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,Dialogue\n\
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{{\\an7\\pos(10,10)}}Sign\n"
        );
        let script = parse_script(&ass);
        let fonts = FontSelector::new(&[], &script.fonts);

        let mut plain = Renderer::new(&script, fonts.clone());
        plain.set_frame_size(1280, 536, 1280, 536);
        let plain_frame = plain.render(500);
        let plain_max_y = plain_frame
            .images
            .iter()
            .map(|i| i.y + i.h as i32)
            .max()
            .unwrap();
        let plain_sign_y = plain_frame.images.iter().map(|i| i.y).min().unwrap();

        let mut margined = Renderer::new(&script, fonts);
        margined.set_frame_size(1280, 720, 1280, 536);
        let margined_frame = margined.render(500);
        let margined_max_y = margined_frame
            .images
            .iter()
            .map(|i| i.y + i.h as i32)
            .max()
            .unwrap();
        let margined_sign_y = margined_frame.images.iter().map(|i| i.y).min().unwrap();

        let expected_bar_offset = (720 - 536) / 2;
        assert!(
            margined_max_y > 536 + expected_bar_offset,
            "edge dialogue should drop into bottom black bar: max_y={margined_max_y}, plain_max_y={plain_max_y}"
        );
        assert!(
            (margined_sign_y - (plain_sign_y + expected_bar_offset)).abs() <= 2,
            "positioned sign should stay anchored to video: got {margined_sign_y}, expected ~{}",
            plain_sign_y + expected_bar_offset
        );
    }

    #[test]
    fn style_level_blur_widens_rendered_mask() {
        let mut plain = parse_script(&format!(
            "{HEADER}Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,Hello\n"
        ));
        let mut blurred = plain.clone();
        blurred.styles[0].blur = 1.6;
        plain.styles[0].blur = 0.0;
        let fonts = FontSelector::new(&[], &plain.fonts);
        let mut r_plain = Renderer::new(&plain, fonts.clone());
        r_plain.set_frame_size(640, 360, 640, 360);
        let mut r_blur = Renderer::new(&blurred, fonts);
        r_blur.set_frame_size(640, 360, 640, 360);
        let f_plain = r_plain.render(500);
        let f_blur = r_blur.render(500);
        let area = |f: &Frame| f.images.iter().map(|i| i.w * i.h).sum::<u32>();
        assert!(
            area(&f_blur) > area(&f_plain),
            "style blur should enlarge raster bounds: {} vs {}",
            area(&f_blur),
            area(&f_plain)
        );
    }
}
