//! Look-ahead subtitle rasterization. Presentation only exchanges immutable snapshots.
use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    thread,
};

#[derive(Clone)]
pub struct Scene {
    pub id: u64,
    pub generation: u64,
    pub header: String,
    /// A subtitle look put on one style of `header` before drawing.
    pub forced: Option<crate::sub_style::Forced>,
    pub attachments: Arc<[(String, Arc<[u8]>)]>,
    pub cues: Vec<crate::subtitle::Cue>,
    pub screen: [u32; 2],
    pub video: [u32; 2],
    /// Shape the container declares for the picture (see [`crate::display_shape`]).
    pub shape: Option<[u32; 2]>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    R8,
    Rgba,
}
#[derive(Clone, Debug)]
pub struct Image {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub display: [u32; 2],
    pub bytes: Arc<Vec<u8>>,
    /// ASS colour, 0xRRGGBBAA; AA is transparency. Ignored for RGBA.
    pub color: u32,
    pub format: Format,
}
#[derive(Debug)]
pub struct PackedMasks {
    pub bytes: Arc<Vec<u8>>,
    pub offsets: Vec<u32>,
    pub dropped: u64,
}
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub images: Arc<Vec<Image>>,
    pub packed: Option<Arc<PackedMasks>>,
}
impl Frame {
    /// Run on the raster worker, before publishing the immutable frame.
    pub fn prepare(&mut self, previous: &Self) {
        if previous.packed.is_some()
            && self.images.len() == previous.images.len()
            && self
                .images
                .iter()
                .zip(previous.images.iter())
                .all(|(a, b)| {
                    Arc::ptr_eq(&a.bytes, &b.bytes)
                        && (a.width, a.height, a.stride, a.format)
                            == (b.width, b.height, b.stride, b.format)
                })
        {
            self.packed = previous.packed.clone();
            return;
        }
        let mut bytes = Vec::new();
        let mut offsets = Vec::new();
        let mut accepted = Vec::new();
        let mut dropped = 0;
        for image in self.images.iter() {
            let Ok(size) = image.packed_len() else {
                dropped += 1;
                continue;
            };
            let start = bytes.len().next_multiple_of(4);
            let end = start.saturating_add(size).next_multiple_of(4);
            if end > rpv_assrender::MAX_FRAME_MASK_BYTES
                || accepted.len() >= rpv_assrender::MAX_IMAGES
            {
                dropped += 1;
                continue;
            }
            bytes.resize(start, 0);
            let row = size / image.height as usize;
            if image.stride as usize == row {
                bytes.extend_from_slice(&image.bytes[..size]);
            } else {
                for y in 0..image.height as usize {
                    let at = y * image.stride as usize;
                    bytes.extend_from_slice(&image.bytes[at..at + row]);
                }
            }
            offsets.push(start as u32);
            accepted.push(image.clone());
        }
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        self.images = Arc::new(accepted);
        self.packed = Some(Arc::new(PackedMasks {
            bytes: Arc::new(bytes),
            offsets,
            dropped,
        }));
    }
    pub fn same_images(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.images, &other.images)
            || (self.images.len() == other.images.len()
                && self.images.iter().zip(other.images.iter()).all(|(a, b)| {
                    Arc::ptr_eq(&a.bytes, &b.bytes)
                        && (
                            a.x, a.y, a.width, a.height, a.stride, a.display, a.color, a.format,
                        ) == (
                            b.x, b.y, b.width, b.height, b.stride, b.display, b.color, b.format,
                        )
                }))
    }
}
struct Job {
    scene: Arc<Scene>,
    time: i64,
    step: i64,
    rewind: bool,
}
#[derive(Clone)]
struct Ready {
    id: u64,
    time: i64,
    until: i64,
    static_until: bool,
    frame: Frame,
}
pub struct SubtitleWorker {
    jobs: Option<mpsc::SyncSender<Job>>,
    ready: mpsc::Receiver<Ready>,
    thread: Option<thread::JoinHandle<()>>,
    scene: Option<Arc<Scene>>,
    current: Option<Ready>,
    frames: BTreeMap<i64, Ready>,
}
impl Default for SubtitleWorker {
    fn default() -> Self {
        Self::new()
    }
}
impl SubtitleWorker {
    pub fn new() -> Self {
        let (jobs, input) = mpsc::sync_channel::<Job>(1);
        let (output, ready) = mpsc::sync_channel(64);
        let thread = thread::Builder::new()
            .name("rpv-subtitles".into())
            .spawn(move || render(input, output))
            .expect("subtitle worker");
        Self {
            jobs: Some(jobs),
            ready,
            thread: Some(thread),
            scene: None,
            current: None,
            frames: BTreeMap::new(),
        }
    }
    /// Clear the current scene and pre-rendered frames on episode switch without dropping
    /// the worker thread or its font catalog cache.
    pub fn reset(&mut self) {
        self.scene = None;
        self.current = None;
        self.frames.clear();
        while self.ready.try_recv().is_ok() {}
    }

    /// Never waits for fonts, rasterization, a lock or channel capacity.
    pub fn request(&mut self, scene: Arc<Scene>, time: i64, step: i64) -> Option<Frame> {
        self.request_ref(&scene, time, step)
    }

    /// Borrowed variant of [`SubtitleWorker::request`] that only clones `Arc<Scene>` when the
    /// scene changes or the worker actually needs to be woken.
    pub fn request_ref(&mut self, scene: &Arc<Scene>, time: i64, step: i64) -> Option<Frame> {
        let same_scene = self.scene.as_ref().is_some_and(|old| old.id == scene.id);
        if !same_scene {
            let compatible = self.scene.as_ref().is_some_and(|old| {
                old.generation == scene.generation
                    && old.header == scene.header
                    && old.forced == scene.forced
                    && Arc::ptr_eq(&old.attachments, &scene.attachments)
                    && active(old, time) == active(scene, time)
            });
            if compatible {
                let until = next_boundary(scene, time);
                let old = self.scene.as_ref().unwrap();
                let from = video_rect(old);
                let to = video_rect(scene);
                if let Some(current) = &mut self.current {
                    current.until = current.until.min(until);
                    current.static_until = false;
                    if from != to {
                        let sx = to[2] as f64 / from[2].max(1) as f64;
                        let sy = to[3] as f64 / from[3].max(1) as f64;
                        current.frame.images = Arc::new(
                            current
                                .frame
                                .images
                                .iter()
                                .map(|image| {
                                    let mut image = image.clone();
                                    image.x =
                                        (to[0] as f64 + (image.x as f64 - from[0] as f64) * sx)
                                            .round() as i32;
                                    image.y =
                                        (to[1] as f64 + (image.y as f64 - from[1] as f64) * sy)
                                            .round() as i32;
                                    image.display = [
                                        (image.display[0] as f64 * sx).round() as u32,
                                        (image.display[1] as f64 * sy).round() as u32,
                                    ];
                                    image
                                })
                                .collect(),
                        );
                    }
                }
            } else {
                self.current = None;
            }
            self.frames.clear();
            self.scene = Some(Arc::clone(scene));
        }
        while let Ok(ready) = self.ready.try_recv() {
            if self.scene.as_ref().is_some_and(|s| s.id == ready.id) {
                self.frames.insert(ready.time, ready);
            }
        }
        self.frames
            .retain(|&t, _| t >= time - 50 && t <= time + 300);
        if let Some((_, ready)) = self
            .frames
            .range(..=time)
            .next_back()
            .filter(|(_, r)| time < r.until)
        {
            self.current = Some(ready.clone());
        }
        let ready_now = self
            .current
            .as_ref()
            .is_some_and(|r| r.time <= time && time < r.until);
        let skip_wake = same_scene
            && self
                .current
                .as_ref()
                .is_some_and(|r| {
                    r.id == scene.id
                        && r.static_until
                        && r.time <= time
                        && time.saturating_add(220) < r.until
                });
        if !skip_wake {
            if let Err(mpsc::TrySendError::Disconnected(_)) = self.jobs.as_ref()?.try_send(Job {
                scene: Arc::clone(scene),
                time,
                step: step.clamp(1, 50),
                rewind: !ready_now,
            }) {
                // A failed raster worker must neither show stale images nor keep
                // audio in preroll waiting forever for a subtitle snapshot.
                self.current = None;
                self.frames.clear();
                return Some(Frame::default());
            }
            while let Ok(ready) = self.ready.try_recv() {
                if self.scene.as_ref().is_some_and(|s| s.id == ready.id) {
                    self.frames.insert(ready.time, ready);
                }
            }
            self.frames
                .retain(|&t, _| t >= time - 50 && t <= time + 300);
            if let Some((_, ready)) = self
                .frames
                .range(..=time)
                .next_back()
                .filter(|(_, r)| time < r.until)
            {
                self.current = Some(ready.clone());
            }
        }
        self.current
            .as_ref()
            .filter(|r| r.time <= time && time < r.until)
            .map(|r| r.frame.clone())
    }
}
impl Drop for SubtitleWorker {
    fn drop(&mut self) {
        self.jobs.take();
        // Closing both channels cooperatively stops the CPU worker after its
        // current raster. Its owned scene/fonts outlive this nonblocking drop.
        self.thread.take();
    }
}
/// Lifts bottom-half subtitle images so none reaches below row `limit`, while leaving top-half
/// signs pinned in place so they are never pushed off the top of the screen.
pub fn lift_above(frame: Frame, limit: i32, screen_height: i32) -> Frame {
    if frame.images.is_empty() {
        return frame;
    }
    let half = screen_height / 2;
    let is_bottom = |i: &Image| {
        let bottom = i.y + i.display[1] as i32;
        bottom > limit || i.y + (i.display[1] as i32) / 2 >= half
    };
    let bottom = frame
        .images
        .iter()
        .filter(|i| is_bottom(i))
        .map(|i| i.y + i.display[1] as i32)
        .max()
        .unwrap_or(limit);
    if bottom <= limit {
        return frame;
    }
    let up = bottom - limit;
    Frame {
        images: Arc::new(
            frame
                .images
                .iter()
                .map(|i| {
                    if is_bottom(i) {
                        Image {
                            y: (i.y - up).max(0),
                            ..i.clone()
                        }
                    } else {
                        i.clone()
                    }
                })
                .collect(),
        ),
        packed: frame.packed,
    }
}
/// Fit in precisely the same rounded rectangle used by the video blit. ASS script
/// coordinates and bitmap canvases stretch with the picture (VSFilter, mpv's default).
pub fn video_rect(scene: &Scene) -> [i32; 4] {
    crate::display_shape::rect(scene.screen, scene.video, scene.shape)
}
fn render(input: mpsc::Receiver<Job>, output: mpsc::SyncSender<Ready>) {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: u32, who: u32, priority: i32) -> i32;
        }
        // Linux niceness is per-thread. Do this before first use of assrender:
        // its lazy raster pool (and scoped blur threads) inherits this niceness.
        // PRIO_PROCESS=0, who=0 addresses only the calling thread, never the player.
        // SAFETY: setpriority takes scalar arguments and retains no memory.
        if unsafe { setpriority(0, 0, 19) } != 0 {
            eprintln!(
                "rpv: could not lower subtitle raster priority (continuing at default priority): {}",
                std::io::Error::last_os_error()
            );
        }
    }
    #[cfg(windows)]
    {
        const THREAD_PRIORITY_LOWEST: i32 = -2;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        // SAFETY: addresses only the calling subtitle raster thread, never the player thread.
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) } == 0 {
            eprintln!(
                "rpv: could not lower subtitle raster priority (continuing at default priority): {}",
                std::io::Error::last_os_error()
            );
        }
    }
    let Ok(mut job) = input.recv() else { return };
    let mut renderer: Option<rpv_assrender::Renderer> = None;
    type SharedAttachments = Arc<[(String, Arc<[u8]>)]>;
    type SubtitleConfig = (String, Option<crate::sub_style::Forced>, SharedAttachments);
    type CachedFonts = (
        SharedAttachments,
        Vec<rpv_ass::Font>,
        rpv_assrender::FontSelector,
    );
    let mut config: Option<SubtitleConfig> = None;
    let mut cached_fonts: Option<CachedFonts> = None;
    let mut frame_size = None;
    let mut generation = None;
    let mut scene = None;
    let mut scene_bounds: Vec<i64> = Vec::new();
    let mut scene_has_bitmaps = false;
    let mut scene_has_webvtt = false;
    let mut cursor = job.time;
    let mut last_job_time: Option<i64> = None;
    let mut previous = Frame::default();
    let mut ruby = crate::subtitle_vtt::RubyFrames::default();
    loop {
        let s = &job.scene;
        let same_config = config.as_ref().is_some_and(|(h, f, a)| {
            *h == s.header && *f == s.forced && Arc::ptr_eq(a, &s.attachments)
        });
        if !same_config {
            let mut script = rpv_ass::parse_script(&s.header);
            if let Some(forced) = &s.forced {
                crate::sub_style::force(&mut script, forced);
            }
            let fonts = match &cached_fonts {
                Some((a, embedded, selector))
                    if Arc::ptr_eq(a, &s.attachments) && *embedded == script.fonts =>
                {
                    selector.clone()
                }
                _ => {
                    let selector =
                        rpv_assrender::FontSelector::new_shared(&s.attachments, &script.fonts);
                    cached_fonts = Some((
                        s.attachments.clone(),
                        script.fonts.clone(),
                        selector.clone(),
                    ));
                    selector
                }
            };
            renderer = Some(rpv_assrender::Renderer::new(&script, fonts));
            config = Some((s.header.clone(), s.forced.clone(), s.attachments.clone()));
            generation = None;
            frame_size = None;
        }
        let r = renderer.as_mut().unwrap();
        let [_, _, w, h] = video_rect(s);
        let size = [w.max(1) as u32, h.max(1) as u32];
        if frame_size != Some(size) {
            r.set_frame_size(size[0], size[1], size[0], size[1]);
            frame_size = Some(size);
        }
        if generation != Some(s.generation) {
            r.clear_events();
            ruby = crate::subtitle_vtt::RubyFrames::default();
            generation = Some(s.generation);
            scene = None;
        }
        if ruby.set_frame_size(size) {
            scene = None;
        }
        if scene != Some(s.id) {
            ruby.sync_events(r, &s.cues);
            scene = Some(s.id);
            scene_bounds.clear();
            scene_bounds.reserve(s.cues.len() * 2);
            scene_has_bitmaps = false;
            scene_has_webvtt = false;
            for c in &s.cues {
                let (start_ms, end_ms) = cue_bounds_ms(c);
                scene_bounds.push(start_ms);
                scene_bounds.push(end_ms);
                scene_has_bitmaps |= c.bitmap.is_some();
                scene_has_webvtt |= c.webvtt.is_some();
            }
            scene_bounds.sort_unstable();
            scene_bounds.dedup();
            let target = start_cursor_cached(s, &scene_bounds, scene_has_webvtt, job.time, job.step);
            cursor = target;
        } else {
            let target = start_cursor_cached(s, &scene_bounds, scene_has_webvtt, job.time, job.step);
            if (job.rewind && job.time < cursor)
                || last_job_time.is_some_and(|prev| job.time < prev)
            {
                // Rewind look-ahead whenever subtitle delay/clock moves backwards or the UI lacks a
                // ready frame at `time` on the same scene without looping back behind a cue boundary.
                cursor = target;
            } else {
                cursor = cursor.max(target);
            }
        }
        last_job_time = Some(job.time);
        if cursor <= job.time + 200 {
            let ass = if ruby.is_empty() {
                r.render(cursor)
            } else {
                let mut layout = r.layout(cursor);
                ruby.place(&mut layout);
                ruby.paint(&mut layout, cursor);
                r.render_layout(&layout)
            };
            let [x, y, _, _] = video_rect(s);
            let mut images: Vec<Image> = Vec::with_capacity(ass.images.len());
            images.extend(ass.images.iter().map(|i| Image {
                x: x + i.x,
                y: y + i.y,
                width: i.w,
                height: i.h,
                stride: i.stride,
                display: [i.w, i.h],
                bytes: i.mask.clone(),
                color: i.color,
                format: Format::R8,
            }));
            if scene_has_bitmaps
                && let Some(bitmap) = s
                    .cues
                    .iter()
                    .rev()
                    .find(|c| {
                        c.start * 1000.0 <= cursor as f64
                            && (cursor as f64) < c.end * 1000.0
                            && c.bitmap.is_some()
                    })
                    .and_then(|c| c.bitmap.as_ref())
            {
                let [_, _, w, h] = video_rect(s);
                let sx = w as f64 / bitmap.canvas[0].max(1) as f64;
                let sy = h as f64 / bitmap.canvas[1].max(1) as f64;
                images.extend(bitmap.images.iter().map(|i| {
                    let mut i = i.clone();
                    i.x = x + (i.x as f64 * sx).round() as i32;
                    i.y = y + (i.y as f64 * sy).round() as i32;
                    i.display = [
                        (i.width as f64 * sx).round() as u32,
                        (i.height as f64 * sy).round() as u32,
                    ];
                    i
                }));
            }
            let mut next = Frame {
                packed: None,
                images: Arc::new(images),
            };
            if !next.same_images(&previous) {
                next.prepare(&previous);
                previous = next;
            }
            // Do not hold a past image across the start/end of any event, even if the worker is late.
            let cue_until = next_boundary_cached(s, &scene_bounds, scene_has_webvtt, cursor);
            let static_until = if ruby.is_empty() {
                r.valid_until_ms()
                    .filter(|&vu| vu > cursor)
                    .map(|vu| cue_until.min(vu))
            } else {
                None
            };
            let until = static_until.unwrap_or(cue_until);
            match output.try_send(Ready {
                id: s.id,
                time: cursor,
                until,
                static_until: static_until.is_some(),
                frame: previous.clone(),
            }) {
                Ok(()) => {
                    cursor = match static_until {
                        Some(u) => u,
                        None => cursor.saturating_add(job.step).min(cue_until),
                    };
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return,
                Err(mpsc::TrySendError::Full(_)) => {
                    // Keep this boundary pending. Advancing would permanently
                    // lose readiness when the presentation clock is stopped.
                    match input.recv() {
                        Ok(next) => job = next,
                        Err(_) => return,
                    }
                    continue;
                }
            }
            match input.try_recv() {
                Ok(next) => job = next,
                Err(mpsc::TryRecvError::Disconnected) => return,
                Err(mpsc::TryRecvError::Empty) => (),
            }
        } else {
            match input.recv() {
                Ok(next) => job = next,
                Err(_) => return,
            }
        }
    }
}
impl Image {
    pub fn packed_len(&self) -> Result<usize, String> {
        let bpp = if self.format == Format::R8 { 1usize } else { 4 };
        let row = (self.width as usize)
            .checked_mul(bpp)
            .ok_or("subtitle width overflow")?;
        let size = row
            .checked_mul(self.height as usize)
            .ok_or("subtitle size overflow")?;
        if self.width == 0
            || self.height == 0
            || self.width > 8192
            || self.height > 8192
            || size > 64 * 1024 * 1024
            || (self.stride as usize) < row
        {
            return Err("invalid subtitle dimensions".into());
        }
        let required = (self.height as usize - 1)
            .checked_mul(self.stride as usize)
            .and_then(|n| n.checked_add(row))
            .ok_or("subtitle stride overflow")?;
        if required > self.bytes.len() {
            return Err("short subtitle bitmap".into());
        }
        Ok(size)
    }
    pub fn pixels(&self) -> Result<Vec<u8>, String> {
        let size = self.packed_len()?;
        let row = size / self.height as usize;
        if self.stride as usize == row {
            return Ok(self.bytes[..size].to_vec());
        }
        let mut out = Vec::with_capacity(size);
        for y in 0..self.height as usize {
            let at = y * self.stride as usize;
            out.extend_from_slice(&self.bytes[at..at + row]);
        }
        Ok(out)
    }
}

fn next_boundary_cached(s: &Scene, bounds: &[i64], has_webvtt: bool, time: i64) -> i64 {
    let idx = bounds.partition_point(|&t| t <= time);
    let mut best = bounds.get(idx).copied().unwrap_or(i64::MAX);
    if has_webvtt {
        for c in &s.cues {
            if let Some(vtt) = c.webvtt.as_ref()
                && let Some(t) = vtt.next_boundary(time)
                && t > time
            {
                best = best.min(t);
            }
        }
    }
    best
}

fn start_cursor_cached(
    s: &Scene,
    bounds: &[i64],
    has_webvtt: bool,
    time: i64,
    step: i64,
) -> i64 {
    let mut cursor = time.div_euclid(step) * step;
    loop {
        let next = next_boundary_cached(s, bounds, has_webvtt, cursor);
        if next > cursor && next <= time {
            cursor = next;
        } else {
            return cursor;
        }
    }
}

fn cue_bounds_ms(c: &crate::subtitle::Cue) -> (i64, i64) {
    if let Some(ass) = c.ass.as_ref() {
        (ass.start_ms, ass.end_ms)
    } else {
        (
            (c.start * 1000.0).ceil() as i64,
            (c.end * 1000.0).ceil() as i64,
        )
    }
}

fn next_boundary(s: &Scene, time: i64) -> i64 {
    s.cues
        .iter()
        .flat_map(|c| {
            let (start_ms, end_ms) = cue_bounds_ms(c);
            [start_ms, end_ms]
        })
        .chain(
            s.cues
                .iter()
                .filter_map(|c| c.webvtt.as_ref()?.next_boundary(time)),
        )
        .filter(|&t| t > time)
        .min()
        .unwrap_or(i64::MAX)
}
fn active(s: &Scene, time: i64) -> Vec<(u64, usize, usize)> {
    s.cues
        .iter()
        .filter(|c| {
            let (start_ms, end_ms) = cue_bounds_ms(c);
            start_ms <= time && time < end_ms
        })
        .map(|c| {
            (
                c.start.to_bits(),
                c.ass.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize),
                c.bitmap
                    .as_ref()
                    .map_or(0, |b| Arc::as_ptr(&b.images) as usize),
            )
        })
        .collect()
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    #[test]
    fn pending_resize_keeps_and_reprojects_the_resident_mask() {
        let old = Arc::new(Scene {
            id: 1,
            generation: 1,
            header: String::new(),
            forced: None,
            attachments: Arc::default(),
            cues: vec![crate::subtitle::Cue {
                start: 1.0,
                end: 2.0,
                text: "caption".into(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: None,
            }],
            screen: [1152, 864],
            video: [384, 288],
            shape: None,
        });
        let mask: Arc<Vec<u8>> = Arc::new(vec![255; 180 * 120]);
        let (jobs, _blocked_input) = mpsc::sync_channel(1);
        let (_output, ready) = mpsc::sync_channel(1);
        let mut worker = SubtitleWorker {
            jobs: Some(jobs),
            ready,
            thread: None,
            scene: Some(old.clone()),
            frames: BTreeMap::new(),
            current: Some(Ready {
                id: 1,
                time: 1000,
                until: 2000,
                static_until: false,
                frame: Frame {
                    packed: None,
                    images: Arc::new(vec![Image {
                        x: 30,
                        y: 720,
                        width: 180,
                        height: 120,
                        stride: 180,
                        display: [180, 120],
                        bytes: mask.clone(),
                        color: 0xffffff00,
                        format: Format::R8,
                    }]),
                },
            }),
        };
        let mut resized = (*old).clone();
        resized.id = 2;
        resized.screen = [384, 288];
        let frame = worker
            .request(Arc::new(resized), 1100, 6)
            .expect("pending resize blanked subtitle");
        let image = &frame.images[0];
        assert_eq!((image.x, image.y, image.display), (10, 240, [60, 40]));
        assert!(
            Arc::ptr_eq(&mask, &image.bytes),
            "resize copied a resident mask"
        );
    }

    #[test]
    fn dropping_a_busy_worker_does_not_wait_on_the_presentation_thread() {
        let (release, wait) = mpsc::channel();
        let thread = thread::spawn(move || {
            let _ = wait.recv();
        });
        let (jobs, _input) = mpsc::sync_channel(1);
        let (_output, ready) = mpsc::sync_channel(1);
        let worker = SubtitleWorker {
            jobs: Some(jobs),
            ready,
            thread: Some(thread),
            scene: None,
            current: None,
            frames: BTreeMap::new(),
        };
        let (done, ack) = mpsc::channel();
        let dropper = thread::spawn(move || {
            drop(worker);
            done.send(()).unwrap();
        });
        let returned = ack
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_ok();
        release.send(()).unwrap();
        dropper.join().unwrap();
        assert!(
            returned,
            "presentation waited for a busy low-priority raster worker"
        );
    }

    #[test]
    fn fractional_bitmap_end_cannot_be_held_past_the_next_integer_ms() {
        let image = Image {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            stride: 4,
            display: [1, 1],
            bytes: Arc::new(vec![255; 4]),
            color: 0,
            format: Format::Rgba,
        };
        let frame = Frame {
            packed: None,
            images: Arc::new(vec![image]),
        };
        let s = Arc::new(Scene {
            id: 1,
            generation: 1,
            header: String::new(),
            forced: None,
            attachments: Arc::default(),
            screen: [100, 100],
            video: [100, 100],
            shape: None,
            cues: vec![crate::subtitle::Cue {
                start: 1.0,
                end: 1.1004,
                text: String::new(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: Some(crate::subtitle::Bitmap {
                    canvas: [100, 100],
                    images: frame.images.clone(),
                }),
            }],
        });
        let (jobs, _input) = mpsc::sync_channel(1);
        let (output, ready) = mpsc::sync_channel(1);
        let mut worker = SubtitleWorker {
            jobs: Some(jobs),
            ready,
            thread: None,
            scene: Some(s.clone()),
            current: None,
            frames: BTreeMap::new(),
        };
        output
            .send(Ready {
                id: 1,
                time: 1100,
                until: next_boundary(&s, 1100),
                static_until: false,
                frame,
            })
            .unwrap();
        assert!(
            worker
                .request(s.clone(), 1100, 1)
                .is_some_and(|f| !f.images.is_empty())
        );
        assert!(
            worker.request(s, 1101, 1).is_none(),
            "a delayed rasterizer must not hold an expired bitmap"
        );
    }

    #[test]
    fn paused_worker_updates_on_backward_time_delay_and_look_changes() {
        use std::time::{Duration, Instant};

        const HEADER: &str = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
ScaledBorderAndShadow: yes
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Noto Sans,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Noto Sans,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let mk_cue =
            |order: u32, start_ms: i64, dur_ms: i64, style: &str, actor: &str, text: &str| {
                crate::subtitle::ass_packet(
                    &rpv_core::Packet {
                        stream: 0,
                        pts: Some(start_ms),
                        dts: None,
                        duration: Some(dur_ms),
                        keyframe: true,
                        data: format!("{order},0,{style},{actor},0,0,0,,{text}").into_bytes(),
                    },
                    rpv_core::Rational { num: 1, den: 1000 },
                )
                .unwrap()
            };
        let cues = vec![
            mk_cue(
                1,
                12_500,
                9_500,
                "italics",
                "Maomao (Ｍ) ",
                "Não quero participar.",
            ),
            mk_cue(2, 23_000, 4_000, "Default", "Lahan", "Fique tranquila."),
        ];
        let mut worker = SubtitleWorker::new();
        let poll = |worker: &mut SubtitleWorker, scene: &Arc<Scene>, time: i64| -> Frame {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(frame) = worker.request(scene.clone(), time, 16) {
                    return frame;
                }
                assert!(
                    Instant::now() < deadline,
                    "subtitle worker timed out at {time}ms on scene {}",
                    scene.id
                );
                thread::sleep(Duration::from_millis(5));
            }
        };

        // 1. Paused at 18_400ms on Maomao (Ｍ) (`italics`) with native white style.
        let scene1 = Arc::new(Scene {
            id: 1,
            generation: 1,
            header: HEADER.into(),
            forced: None,
            attachments: Arc::default(),
            cues: cues.clone(),
            screen: [1920, 1080],
            video: [1920, 1080],
            shape: None,
        });
        let f_initial = poll(&mut worker, &scene1, 18_400);
        assert!(
            f_initial.images.iter().any(|i| i.color == 0xFFFF_FF00),
            "initial paused frame should render white text"
        );

        // 2. While paused on the SAME scene, shift subtitle delay +3500ms (time moves backwards
        //    to 14_900ms, still inside 12_500..22_000): must render immediately instead of stalling.
        let f_delayed = poll(&mut worker, &scene1, 14_900);
        assert!(
            f_delayed.images.iter().any(|i| i.color == 0xFFFF_FF00),
            "paused backward delay must still render active cue"
        );

        // 3. Shift delay forward into the gap (22_500ms -> empty) and back to 14_900ms (visible).
        let f_gap = poll(&mut worker, &scene1, 22_500);
        assert!(
            f_gap.images.is_empty(),
            "gap between cues must clear subtitle"
        );
        let f_back = poll(&mut worker, &scene1, 14_900);
        assert!(
            f_back.images.iter().any(|i| i.color == 0xFFFF_FF00),
            "returning from gap via backward delay must render again"
        );

        // 4. While paused on `italics` (`Maomao (Ｍ)`), enable forced yellow look: must update
        //    immediately to yellow without unpausing.
        let yellow = crate::sub_style::find(&[], crate::settings::SubSize::Medium, "yellow");
        let scene2 = Arc::new(Scene {
            id: 2,
            generation: 1,
            header: HEADER.into(),
            forced: Some(crate::sub_style::Forced {
                style: "Default".into(),
                look: yellow,
            }),
            attachments: scene1.attachments.clone(),
            cues,
            screen: [1920, 1080],
            video: [1920, 1080],
            shape: None,
        });
        let f_yellow = poll(&mut worker, &scene2, 18_400);
        assert!(
            f_yellow.images.iter().any(|i| i.color == 0xFFE1_4D00),
            "paused look change on italics line must render forced yellow immediately"
        );

        // 5. Paused on an off-grid cue boundary (João's exact 0:03:56.77 = 236_770ms start,
        //    paused 5ms later at 236_775ms on a 60Hz 16ms grid where aligned=236_768 < 236_770)
        //    must never livelock when changing look or hitting the end boundary (238_750ms).
        let boundary_cues = vec![
            mk_cue(
                10,
                236_770,
                1_980,
                "italics",
                "Maomao (Ｍ) ",
                "Não quero participar\\Nde jeito nenhum.",
            ),
            mk_cue(11, 239_460, 2_840, "Default", "Lahan", "Fique tranquila."),
        ];
        let scene3 = Arc::new(Scene {
            id: 3,
            generation: 2,
            header: HEADER.into(),
            forced: Some(crate::sub_style::Forced {
                style: "Default".into(),
                look: crate::sub_style::find(&[], crate::settings::SubSize::Medium, "yellow"),
            }),
            attachments: scene1.attachments.clone(),
            cues: boundary_cues.clone(),
            screen: [1920, 1080],
            video: [1920, 1080],
            shape: None,
        });
        let f_start = poll(&mut worker, &scene3, 236_775);
        assert!(
            f_start.images.iter().any(|i| i.color == 0xFFE1_4D00),
            "off-grid cue start boundary while paused must render immediately without livelock"
        );
        let f_end = poll(&mut worker, &scene3, 238_751);
        assert!(
            f_end.images.is_empty(),
            "off-grid cue end boundary while paused must clear immediately without livelock"
        );

        // 6. Switching source generation on identical header & overlapping read_orders (e.g.
        //    toggling sidecar <-> embedded without seek) must clear old events and show new text.
        let replacement_cues = vec![mk_cue(
            10,
            236_770,
            1_980,
            "Default",
            "Other",
            "Texto substituto muito mais comprido para alterar os glifos.",
        )];
        let scene4 = Arc::new(Scene {
            id: 4,
            generation: 3,
            header: HEADER.into(),
            forced: scene3.forced.clone(),
            attachments: scene1.attachments.clone(),
            cues: replacement_cues,
            screen: [1920, 1080],
            video: [1920, 1080],
            shape: None,
        });
        let f_replaced = poll(&mut worker, &scene4, 237_500);
        assert!(
            !f_replaced.same_images(&f_start)
                && f_replaced.images.iter().any(|i| i.color == 0xFFE1_4D00),
            "generation change with identical header and read_order must replace rendered events"
        );
    }

    #[test]
    fn exact_ass_start_and_end_boundaries_avoid_f64_ceil_drift() {
        use std::time::{Duration, Instant};

        const HEADER: &str = "\
[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
ScaledBorderAndShadow: yes
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Noto Sans,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,3,1,2,100,100,50,1
Style: italics,Noto Sans,62,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,-1,0,0,100,100,0,0,1,3,1,2,100,100,50,1
[Events]
";
        let mk_cue =
            |order: u32, start_ms: i64, dur_ms: i64, style: &str, actor: &str, text: &str| {
                crate::subtitle::ass_packet(
                    &rpv_core::Packet {
                        stream: 0,
                        pts: Some(start_ms),
                        dts: None,
                        duration: Some(dur_ms),
                        keyframe: true,
                        data: format!("{order},0,{style},{actor},0,0,0,,{text}").into_bytes(),
                    },
                    rpv_core::Rational { num: 1, den: 1000 },
                )
                .unwrap()
            };
        // Timestamps like 0:00:04.03 = 4_030 ms and 0:00:08.05 = 8_050 ms round up by 1 ms
        // under `(f64 * 1000.0).ceil()` in IEEE-754, which would miss the exact start and hold
        // past the exact end unless integer `ass.start_ms`/`ass.end_ms` are used.
        let scene = Arc::new(Scene {
            id: 1,
            generation: 1,
            header: HEADER.into(),
            forced: Some(crate::sub_style::Forced {
                style: "Default".into(),
                look: crate::sub_style::find(&[], crate::settings::SubSize::Medium, "yellow"),
            }),
            attachments: Arc::default(),
            cues: vec![
                mk_cue(
                    1,
                    4_030,
                    4_020,
                    "italics",
                    "Maomao (Ｍ) ",
                    "Não quero participar\\Nde jeito nenhum.",
                ),
                mk_cue(2, 239_460, 2_840, "Default", "Lahan", "Fique tranquila."),
            ],
            screen: [1920, 1080],
            video: [1920, 1080],
            shape: None,
        });
        let start_cursor = |s: &Scene, time: i64, step: i64| -> i64 {
            let mut bounds = Vec::with_capacity(s.cues.len() * 2);
            let mut has_webvtt = false;
            for c in &s.cues {
                let (a, b) = cue_bounds_ms(c);
                bounds.push(a);
                bounds.push(b);
                has_webvtt |= c.webvtt.is_some();
            }
            bounds.sort_unstable();
            bounds.dedup();
            start_cursor_cached(s, &bounds, has_webvtt, time, step)
        };
        assert_eq!(next_boundary(&scene, 4_016), 4_030);
        assert_eq!(start_cursor(&scene, 4_030, 16), 4_030);
        assert!(!active(&scene, 4_030).is_empty());
        assert_eq!(next_boundary(&scene, 8_048), 8_050);
        assert_eq!(start_cursor(&scene, 8_050, 16), 8_050);
        assert!(active(&scene, 8_050).is_empty());

        let mut worker = SubtitleWorker::new();
        let poll = |worker: &mut SubtitleWorker, scene: &Arc<Scene>, time: i64| -> Frame {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(frame) = worker.request(scene.clone(), time, 16) {
                    return frame;
                }
                assert!(Instant::now() < deadline, "timed out at {time}ms");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let at_start = poll(&mut worker, &scene, 4_030);
        assert!(
            at_start.images.iter().any(|i| i.color == 0xFFE1_4D00),
            "paused at exact cue start 4_030ms must render immediately"
        );
        let at_end = poll(&mut worker, &scene, 8_050);
        assert!(
            at_end.images.is_empty(),
            "paused at exact cue end 8_050ms must clear immediately"
        );
    }
}

#[cfg(test)]
mod packing_tests {
    use super::*;
    fn image(bytes: &[u8], stride: u32, format: Format) -> Image {
        Image {
            x: -3,
            y: 7,
            width: 1,
            height: 2,
            stride,
            display: [4, 8],
            bytes: Arc::new(bytes.to_vec()),
            color: 0x10203040,
            format,
        }
    }
    #[test]
    fn packed_r8_and_rgba_strip_padding_and_keep_exact_draw_order() {
        let mut frame = Frame {
            images: Arc::new(vec![
                image(&[17, 99, 88, 77, 255], 4, Format::R8),
                image(
                    &[10, 20, 30, 40, 0, 0, 0, 0, 50, 60, 70, 80],
                    8,
                    Format::Rgba,
                ),
            ]),
            ..Default::default()
        };
        frame.prepare(&Frame::default());
        let p = frame.packed.as_ref().unwrap();
        assert_eq!(p.offsets, [0, 4]);
        assert_eq!(&*p.bytes, &[17, 255, 0, 0, 10, 20, 30, 40, 50, 60, 70, 80]);
        assert_eq!((frame.images[0].x, frame.images[0].display), (-3, [4, 8]));
        let mut moved = frame.clone();
        let images = Arc::make_mut(&mut moved.images);
        images[0].x = 50;
        images[0].color = 0xff0000ff;
        moved.prepare(&frame);
        assert!(
            Arc::ptr_eq(moved.packed.as_ref().unwrap(), p),
            "color/position copied pixels again"
        );
        let images = Arc::make_mut(&mut moved.images);
        images[0].bytes = Arc::new(vec![0, 0, 0, 0, 0]);
        moved.prepare(&frame);
        assert!(!Arc::ptr_eq(moved.packed.as_ref().unwrap(), p));
        assert_eq!(moved.packed.as_ref().unwrap().bytes[0], 0);
    }
    #[test]
    fn real_128_mib_limit_counts_alignment_before_accepting_a_mask() {
        let large = Image {
            width: 8191,
            height: 8191,
            stride: 8191,
            display: [8191, 8191],
            bytes: Arc::new(vec![17; 8191 * 8191]),
            ..image(&[255, 255], 1, Format::R8)
        };
        let tail = Image {
            width: 8190,
            height: 4,
            stride: 8190,
            display: [8190, 4],
            bytes: Arc::new(vec![33; 8190 * 4]),
            ..large.clone()
        };
        let extra = Image {
            width: 1,
            height: 1,
            stride: 1,
            display: [1, 1],
            bytes: Arc::new(vec![44]),
            ..large.clone()
        };
        let mut frame = Frame {
            images: Arc::new(vec![large.clone(), large, tail, extra]),
            ..Default::default()
        };
        frame.prepare(&Frame::default());
        let p = frame.packed.as_ref().unwrap();
        assert_eq!(frame.images.len(), 3);
        assert_eq!(p.offsets, [0, 67_092_484, 134_184_968]);
        assert_eq!(p.bytes.len(), 128 * 1024 * 1024);
        assert_eq!(&p.bytes[67_092_481..67_092_484], &[0, 0, 0]);
        assert_eq!(*p.bytes.last().unwrap(), 33);
        assert_eq!(p.dropped, 1);
    }
    #[test]
    fn packed_batches_keep_8192_masks_and_count_all_invalid_excess() {
        let i = image(&[255, 255], 1, Format::R8);
        let mut frame = Frame {
            images: Arc::new(vec![i; 9000]),
            ..Default::default()
        };
        frame.prepare(&Frame::default());
        assert_eq!(frame.images.len(), 8192);
        assert_eq!(frame.packed.as_ref().unwrap().dropped, 808);
        let mut bad = frame.images[0].clone();
        bad.stride = 0;
        let mut invalid = Frame {
            images: Arc::new(vec![bad]),
            ..Default::default()
        };
        invalid.prepare(&Frame::default());
        assert!(invalid.images.is_empty());
        assert_eq!(invalid.packed.as_ref().unwrap().dropped, 1);
    }

    #[test]
    fn lift_above_moves_bottom_dialogue_and_keeps_top_signs_pinned() {
        let mut top_sign = image(&[255], 1, Format::R8);
        top_sign.y = 40;
        top_sign.display = [200, 40];
        let mut bottom_line = image(&[255], 1, Format::R8);
        bottom_line.y = 980;
        bottom_line.display = [400, 60];
        let frame = Frame {
            images: Arc::new(vec![top_sign, bottom_line]),
            ..Default::default()
        };
        let lifted = lift_above(frame, 920, 1080);
        assert_eq!(lifted.images[0].y, 40, "top sign must stay pinned");
        assert_eq!(
            lifted.images[1].y + lifted.images[1].display[1] as i32,
            920,
            "bottom dialogue lifts above the bar"
        );
    }

    #[test]
    fn reset_clears_cached_frames_and_switches_scene_without_leaking() {
        let mut worker = SubtitleWorker::new();
        let make_scene = |id: u64, generation: u64, text: &str| {
            let cues = if text.is_empty() {
                vec![]
            } else {
                vec![
                    crate::subtitle::ass_packet(
                        &rpv_core::Packet {
                            stream: 0,
                            pts: Some(1000),
                            dts: None,
                            duration: Some(4000),
                            keyframe: true,
                            data: format!("1,0,Default,,0,0,0,,{text}").into_bytes(),
                        },
                        rpv_core::Rational { num: 1, den: 1000 },
                    )
                    .unwrap(),
                ]
            };
            Arc::new(Scene {
                id,
                generation,
                header: "[Script Info]\nPlayResX: 640\nPlayResY: 360\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,DejaVu Sans,28,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n[Events]\n".into(),
                forced: None,
                attachments: Arc::default(),
                cues,
                screen: [640, 360],
                video: [640, 360],
                shape: None,
            })
        };
        let scene1 = make_scene(1, 1, "First episode line");
        let started = std::time::Instant::now();
        let first = loop {
            if let Some(frame) = worker.request(scene1.clone(), 1500, 16)
                && !frame.images.is_empty()
            {
                break frame;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        };
        assert!(!first.images.is_empty());

        worker.reset();
        let scene2 = make_scene(2, 2, "");
        assert!(worker.request(scene2.clone(), 1500, 16).is_none());
        let cleared = loop {
            if let Some(frame) = worker.request(scene2.clone(), 1500, 16) {
                break frame;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        };
        assert!(cleared.images.is_empty());
    }
}
