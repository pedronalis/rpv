//! Subtitle layout with cmap-based fallback and readable variable-font weight.
use rpv_core::Attachment;
/// One overlay: subtitle text under the interface, and where the interface answers clicks.
#[derive(Debug, Default)]
pub struct Overlay {
    pub words: Vec<u32>,
    pub hits: Vec<crate::ui::HitRect>,
    /// Target surface `(width, height)` this overlay was packed for.
    pub size: (u32, u32),
}

/// The interface of one overlay request.
#[derive(Clone, Debug)]
pub struct UiFrame {
    pub state: crate::ui::UiState,
    pub data: crate::ui::UiData,
}

/// Size and side of plain-text subtitles (`sub-size`, `sub-position`, scale, offset, margins).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub size: crate::settings::SubSize,
    pub position: crate::settings::SubPosition,
    pub scale_pct: u16,
    pub offset_pct: i8,
    pub use_margins: bool,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            size: crate::settings::SubSize::Medium,
            position: crate::settings::SubPosition::Bottom,
            scale_pct: 100,
            offset_pct: 0,
            use_margins: false,
        }
    }
}

impl Placement {
    pub fn of(settings: &crate::settings::Settings) -> Self {
        Self {
            size: settings.sub_size,
            position: settings.sub_position,
            scale_pct: settings.sub_scale,
            offset_pct: settings.sub_offset,
            use_margins: settings.sub_use_margins,
        }
    }
}

pub struct TextRenderer {
    catalog: Option<rpv_text::catalog::Catalog>,
    attachments: std::sync::Arc<[(String, std::sync::Arc<[u8]>)]>,
    override_font: Option<std::path::PathBuf>,
    ui_fonts: Option<crate::ui::Fonts>,
    pub placement: Placement,
}
impl TextRenderer {
    pub fn new(attachments: &[Attachment], override_font: Option<&std::path::Path>) -> Self {
        let attachments: std::sync::Arc<[(String, std::sync::Arc<[u8]>)]> = std::sync::Arc::from(
            attachments
                .iter()
                .map(|a| (a.name.clone(), std::sync::Arc::clone(&a.data)))
                .collect::<Vec<_>>(),
        );
        Self::new_shared(attachments, override_font)
    }
    pub fn new_shared(
        attachments: std::sync::Arc<[(String, std::sync::Arc<[u8]>)]>,
        override_font: Option<&std::path::Path>,
    ) -> Self {
        Self {
            catalog: None,
            attachments,
            override_font: override_font.map(Into::into),
            ui_fonts: None,
            placement: Placement::default(),
        }
    }
    pub fn set_attachments(
        &mut self,
        attachments: std::sync::Arc<[(String, std::sync::Arc<[u8]>)]>,
        override_font: Option<&std::path::Path>,
    ) {
        let same_attachments = std::sync::Arc::ptr_eq(&self.attachments, &attachments)
            || (self.attachments.is_empty() && attachments.is_empty());
        if same_attachments && self.override_font.as_deref() == override_font {
            return;
        }
        self.attachments = attachments;
        self.override_font = override_font.map(Into::into);
        self.catalog = None;
    }
    pub fn pack(
        &mut self,
        text: &str,
        width: u32,
        height: u32,
        video_height: u32,
        ui: Option<&UiFrame>,
    ) -> Result<Overlay, String> {
        let words = if text.is_empty() {
            None
        } else {
            let area_h = if self.placement.use_margins {
                height
            } else {
                video_height
            };
            let size = (video_height as f32 / 24.0).max(12.0)
                * self.placement.size.scale()
                * (f32::from(self.placement.scale_pct.clamp(50, 200)) / 100.0);
            let margin = (video_height / 12).max(16) as i32;
            let offset = (area_h as f32 * f32::from(self.placement.offset_pct.clamp(-20, 20))
                / 100.0)
                .round() as i32;
            let lines = text.lines().count().max(1);
            // The baseline of the last line: a margin over the picture's bottom edge (or
            // screen bottom when `use_margins` is enabled), or the first line a margin under
            // its top edge.
            let baseline = |size: f32| match self.placement.position {
                crate::settings::SubPosition::Bottom => {
                    let base = if self.placement.use_margins {
                        height as i32 - margin
                    } else {
                        ((height + video_height) / 2) as i32 - margin
                    };
                    (base - offset).clamp(size.ceil() as i32, height as i32)
                }
                crate::settings::SubPosition::Top => {
                    let base = if self.placement.use_margins {
                        margin + (size * 1.4 * (lines - 1) as f32).ceil() as i32
                    } else {
                        (height.saturating_sub(video_height) / 2) as i32
                            + margin
                            + (size * 1.4 * (lines - 1) as f32).ceil() as i32
                    };
                    (base - offset).clamp(size.ceil() as i32, height as i32)
                }
            };
            let catalog = self.catalog.get_or_insert_with(|| {
                rpv_text::catalog::Catalog::discover_shared(
                    &self.attachments,
                    self.override_font.as_deref(),
                )
            });
            let (mut words, text_width) = catalog.pack(text, size, width, baseline(size))?;
            if text_width > width.saturating_sub(24) {
                let size = (size * width.saturating_sub(24) as f32 / text_width as f32).max(1.0);
                words = catalog.pack(text, size, width, baseline(size))?.0;
            }
            Some(words)
        };
        let Some(ui) = ui else {
            return Ok(Overlay {
                words: words.unwrap_or_else(|| vec![1024, 0]),
                hits: Vec::new(),
                size: (width, height),
            });
        };
        let fonts = self
            .ui_fonts
            .get_or_insert_with(|| crate::ui::Fonts::new(self.override_font.as_deref()));
        let (interface, hits) = crate::ui::draw(&ui.state, &ui.data, (width, height), fonts)?;
        let words = match words {
            Some(below) => crate::ui::draw::merge(&below, &interface)?,
            None => interface,
        };
        Ok(Overlay {
            words,
            hits,
            size: (width, height),
        })
    }
}

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

/// Visual-relevant projection of [`UiFrame`] used for structural `Eq` comparison without
/// formatting `UiData` into a heap `String` on every refresh.
#[derive(Clone, Debug, PartialEq)]
pub struct UiStateKey {
    pub hover: Option<(f32, f32)>,
    pub panel: crate::ui::Panel,
    pub section: u8,
    pub scroll: f32,
    pub looks: crate::ui::LooksPage,
    pub font_scroll: f32,
    pub font_query: String,
    pub font_preedit: String,
    pub name_edit: Option<crate::ui::data::NameEdit>,
    pub notice: Option<crate::ui::Notice>,
    pub visible: bool,
    pub hud_pinned: bool,
    pub update_dismissed: bool,
    pub update_toast_live: bool,
    pub data: crate::ui::UiData,
}

impl UiStateKey {
    pub fn from_frame(f: &UiFrame) -> Self {
        Self {
            hover: f.state.hover,
            panel: f.state.panel,
            section: f.state.section,
            scroll: f.state.scroll,
            looks: f.state.looks,
            font_scroll: f.state.font_scroll,
            font_query: f.state.font_query.clone(),
            font_preedit: f.state.font_preedit.clone(),
            name_edit: f.state.name_edit.clone(),
            notice: f.state.notice.map(|n| n.0),
            visible: f.state.visible_until.is_some(),
            hud_pinned: f.state.hud_pinned,
            update_dismissed: f.state.update_dismissed,
            update_toast_live: f.state.update_toast_until.is_some(),
            data: f.data.clone(),
        }
    }

    pub fn matches_frame(&self, f: &UiFrame) -> bool {
        self.hover == f.state.hover
            && self.panel == f.state.panel
            && self.section == f.state.section
            && self.scroll == f.state.scroll
            && self.looks == f.state.looks
            && self.font_scroll == f.state.font_scroll
            && self.font_query == f.state.font_query
            && self.font_preedit == f.state.font_preedit
            && self.name_edit == f.state.name_edit
            && self.notice == f.state.notice.map(|n| n.0)
            && self.visible == f.state.visible_until.is_some()
            && self.hud_pinned == f.state.hud_pinned
            && self.update_dismissed == f.state.update_dismissed
            && self.update_toast_live == f.state.update_toast_until.is_some()
            && self.data == f.data
    }
}

/// Structural cache/equality key for overlays; avoids per-frame `format!("{:?}", UiData)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum OverlayKey {
    #[default]
    Empty,
    Label(String),
    UiTest {
        width: u32,
        height: u32,
        screen: crate::ui::Screen,
    },
    Playback {
        width: u32,
        height: u32,
        placement: Placement,
        text: String,
        ui: Option<Box<UiStateKey>>,
    },
    Home {
        width: u32,
        height: u32,
        fullscreen: bool,
        maximized: bool,
        ui: Box<UiStateKey>,
    },
}

impl OverlayKey {
    pub fn playback(
        width: u32,
        height: u32,
        placement: Placement,
        text: &str,
        ui: Option<&UiFrame>,
    ) -> Self {
        Self::Playback {
            width,
            height,
            placement,
            text: text.to_owned(),
            ui: ui.map(|f| Box::new(UiStateKey::from_frame(f))),
        }
    }

    pub fn home(width: u32, height: u32, fullscreen: bool, maximized: bool, ui: &UiFrame) -> Self {
        Self::Home {
            width,
            height,
            fullscreen,
            maximized,
            ui: Box::new(UiStateKey::from_frame(ui)),
        }
    }

    pub fn matches_ui_test(&self, width: u32, height: u32, screen: crate::ui::Screen) -> bool {
        matches!(
            self,
            Self::UiTest {
                width: w,
                height: h,
                screen: s,
            } if *w == width && *h == height && *s == screen
        )
    }

    /// Allocation-free check against the current playback frame's overlay inputs.
    pub fn matches_playback(
        &self,
        width: u32,
        height: u32,
        placement: Placement,
        text: &str,
        ui: Option<&UiFrame>,
    ) -> bool {
        matches!(
            self,
            Self::Playback {
                width: w,
                height: h,
                placement: p,
                text: t,
                ui: u,
            } if *w == width
                && *h == height
                && *p == placement
                && t == text
                && match (u.as_deref(), ui) {
                    (None, None) => true,
                    (Some(k), Some(f)) => k.matches_frame(f),
                    _ => false,
                }
        )
    }

    /// Allocation-free check against the current start-screen overlay inputs.
    pub fn matches_home(
        &self,
        width: u32,
        height: u32,
        fullscreen: bool,
        maximized: bool,
        ui: &UiFrame,
    ) -> bool {
        matches!(
            self,
            Self::Home {
                width: w,
                height: h,
                fullscreen: fs,
                maximized: mx,
                ui: k,
            } if *w == width
                && *h == height
                && *fs == fullscreen
                && *mx == maximized
                && k.matches_frame(ui)
        )
    }
}

struct Job {
    generation: u64,
    key: OverlayKey,
    text: String,
    width: u32,
    height: u32,
    video_height: u32,
    ui: Option<Box<UiFrame>>,
    placement: Placement,
}
type Reply = (u64, OverlayKey, Result<Arc<Overlay>, String>);
type SharedAttachments = Arc<[(String, Arc<[u8]>)]>;
type PendingAttachments = (u64, SharedAttachments, Option<PathBuf>);

/// Overlay packs done by the worker: how many and the time they took, for `--log-timing`.
#[derive(Default)]
pub struct PackTimes {
    count: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
}

impl PackTimes {
    fn add(&self, took: std::time::Duration) {
        let ns = took.as_nanos() as u64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(ns, Ordering::Relaxed);
        self.max_ns.fetch_max(ns, Ordering::Relaxed);
    }
    /// Packs, their total time and the longest, in nanoseconds.
    pub fn read(&self) -> (u64, u64, u64) {
        (
            self.count.load(Ordering::Relaxed),
            self.total_ns.load(Ordering::Relaxed),
            self.max_ns.load(Ordering::Relaxed),
        )
    }
}
/// At most one queued job plus one running job; replies cannot be dropped.
/// The producer drains replies before every submission, bounding outstanding results.
/// Bounded work queue: font rasterization never blocks the presentation thread.
pub struct OverlayThread {
    jobs: Option<mpsc::SyncSender<Job>>,
    replies: mpsc::Receiver<Reply>,
    thread: Option<thread::JoinHandle<()>>,
    cache: Vec<(OverlayKey, Result<Arc<Overlay>, String>)>,
    in_flight: Vec<OverlayKey>,
    generation: u64,
    latest_attachments: Arc<Mutex<PendingAttachments>>,
    /// Where the next requests set plain-text subtitles; the request key must name it.
    pub placement: Placement,
    pub times: Arc<PackTimes>,
}
impl OverlayThread {
    pub fn new(attachments: &[Attachment], font: Option<&std::path::Path>) -> Self {
        let shared: SharedAttachments = Arc::from(
            attachments
                .iter()
                .map(|a| (a.name.clone(), Arc::clone(&a.data)))
                .collect::<Vec<_>>(),
        );
        Self::new_shared(shared, font)
    }

    pub fn new_shared(attachments: SharedAttachments, font: Option<&std::path::Path>) -> Self {
        let owned_font = font.map(std::path::Path::to_path_buf);
        let latest_attachments = Arc::new(Mutex::new((
            0u64,
            Arc::clone(&attachments),
            owned_font.clone(),
        )));
        let worker_attachments = Arc::clone(&latest_attachments);
        let (jobs, input) = mpsc::sync_channel::<Job>(1);
        let (output, replies) = mpsc::channel();
        let times = Arc::new(PackTimes::default());
        let worker_times = times.clone();
        let thread = thread::spawn(move || {
            let mut renderer = TextRenderer::new_shared(attachments, owned_font.as_deref());
            let mut current_generation = 0u64;
            while let Ok(job) = input.recv() {
                if let Ok(guard) = worker_attachments.lock()
                    && guard.0 != current_generation
                {
                    let (gen_id, next_attachments, next_font) =
                        (guard.0, Arc::clone(&guard.1), guard.2.clone());
                    drop(guard);
                    renderer.set_attachments(next_attachments, next_font.as_deref());
                    current_generation = gen_id;
                }
                renderer.placement = job.placement;
                let started = std::time::Instant::now();
                let result = renderer
                    .pack(
                        &job.text,
                        job.width,
                        job.height,
                        job.video_height,
                        job.ui.as_deref(),
                    )
                    .map(Arc::from);
                worker_times.add(started.elapsed());
                if output.send((job.generation, job.key, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            jobs: Some(jobs),
            replies,
            thread: Some(thread),
            cache: Vec::with_capacity(4),
            in_flight: Vec::with_capacity(2),
            generation: 0,
            latest_attachments,
            placement: Placement::default(),
            times,
        }
    }

    pub fn set_attachments(
        &mut self,
        attachments: SharedAttachments,
        font: Option<&std::path::Path>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        if let Ok(mut guard) = self.latest_attachments.lock() {
            *guard = (
                self.generation,
                attachments,
                font.map(std::path::Path::to_path_buf),
            );
        }
        self.cache.clear();
        self.in_flight.clear();
        while self.replies.try_recv().is_ok() {}
    }

    pub fn request_key(
        &mut self,
        key: &OverlayKey,
        text: &str,
        width: u32,
        height: u32,
        video_height: u32,
        ui: Option<&UiFrame>,
    ) -> Option<Result<Arc<Overlay>, String>> {
        while let Ok((reply_gen, done_key, result)) = self.replies.try_recv() {
            if reply_gen != self.generation {
                continue;
            }
            if let Some(pos) = self.in_flight.iter().position(|k| k == &done_key) {
                self.in_flight.swap_remove(pos);
            }
            if let Some(slot) = self.cache.iter_mut().find(|(k, _)| k == &done_key) {
                slot.1 = result;
            } else {
                if self.cache.len() >= 4 {
                    let _ = self.cache.remove(0);
                }
                self.cache.push((done_key, result));
            }
        }
        if let Some((_, result)) = self.cache.iter().find(|(k, _)| k == key) {
            return Some(result.clone());
        }
        if !self.in_flight.iter().any(|k| k == key) {
            let job = Job {
                generation: self.generation,
                key: key.clone(),
                text: text.into(),
                width,
                height,
                video_height,
                ui: ui.map(|u| Box::new(u.clone())),
                placement: self.placement,
            };
            if self.jobs.as_ref().unwrap().try_send(job).is_ok() {
                self.in_flight.push(key.clone());
            }
        }
        None
    }

    pub fn request(
        &mut self,
        key: &str,
        text: &str,
        width: u32,
        height: u32,
        video_height: u32,
        ui: Option<&UiFrame>,
    ) -> Option<Result<Arc<Overlay>, String>> {
        self.request_key(
            &OverlayKey::Label(key.to_owned()),
            text,
            width,
            height,
            video_height,
            ui,
        )
    }
}
impl Drop for OverlayThread {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
#[cfg(test)]
mod worker_tests {
    use super::*;
    #[test]
    fn worker_returns_glyph_quads_and_can_be_dropped_with_pending_work() {
        let mut worker = OverlayThread::new(&[], None);
        let started = std::time::Instant::now();
        let first = worker.request("one", "字幕 مرحبا", 640, 360, 360, None);
        assert!(first.is_none());
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        loop {
            if let Some(result) = worker.request("one", "字幕 مرحبا", 640, 360, 360, None) {
                assert!(result.unwrap().words[1] > 3);
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        }
        let _ = worker.request("two", "Ação e vídeo", 640, 360, 360, None);
    }
}

#[cfg(test)]
mod saturation_regression {
    use super::*;
    #[test]
    fn rapid_requests_and_cache_eviction_do_not_lose_the_final_caption() {
        let mut worker = OverlayThread::new(&[], None);
        for i in 0..1000 {
            let _ = worker.request(&format!("caption-{i}"), "Ação e vídeo", 640, 360, 360, None);
            std::thread::yield_now();
        }
        let started = std::time::Instant::now();
        for key in ["final", "caption-0", "final"] {
            loop {
                if let Some(result) = worker.request(key, "字幕", 640, 360, 360, None) {
                    assert!(result.unwrap().words[1] > 0);
                    break;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                std::thread::yield_now();
            }
        }
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;
    use crate::settings::{SubPosition, SubSize};

    /// The vertical extent of the glyph quads and their total width.
    fn extent(words: &[u32]) -> (i32, i32, u32) {
        let count = words[1] as usize;
        let quads = words[2..2 + 8 * count].as_chunks::<8>().0;
        let top = quads.iter().map(|q| q[1] as i32).min().unwrap();
        let bottom = quads.iter().map(|q| (q[1] + q[3]) as i32).max().unwrap();
        let width = quads.iter().map(|q| q[0] + q[2]).max().unwrap()
            - quads.iter().map(|q| q[0]).min().unwrap();
        (top, bottom, width)
    }

    #[test]
    fn plain_subtitles_grow_and_move_to_the_top_with_the_settings() {
        let mut renderer = TextRenderer::new(&[], None);
        let mut at = |size, position| {
            renderer.placement = Placement {
                size,
                position,
                scale_pct: 100,
                offset_pct: 0,
                use_margins: false,
            };
            extent(
                &renderer
                    .pack("Olá, mundo", 1280, 720, 720, None)
                    .unwrap()
                    .words,
            )
        };
        let medium = at(SubSize::Medium, SubPosition::Bottom);
        let small = at(SubSize::Small, SubPosition::Bottom);
        let large = at(SubSize::Large, SubPosition::Bottom);
        assert!(
            small.2 < medium.2 && medium.2 < large.2,
            "{small:?} {medium:?} {large:?}"
        );
        // The bottom line keeps its baseline 60 px over the picture's edge.
        assert!(medium.1 > 640 && medium.1 < 680, "{medium:?}");
        let top = at(SubSize::Medium, SubPosition::Top);
        assert!(top.0 >= 0 && top.1 < 100, "{top:?}");
        assert_eq!(top.2, medium.2);
        // Two lines at the top keep the first one where one line was.
        renderer.placement = Placement {
            size: SubSize::Medium,
            position: SubPosition::Top,
            scale_pct: 100,
            offset_pct: 0,
            use_margins: false,
        };
        let two = extent(
            &renderer
                .pack("Olá, mundo\nOlá", 1280, 720, 720, None)
                .unwrap()
                .words,
        );
        assert!(
            (two.0 - top.0).abs() <= 2 && two.1 > top.1 + 30,
            "{two:?} {top:?}"
        );
    }
}

#[cfg(test)]
mod interface_tests {
    use super::*;
    #[test]
    fn the_interface_comes_back_over_the_caption_with_its_click_areas() {
        let (state, data, _) = crate::ui::Screen::Pausa.fixture((1280, 720)).unwrap();
        let ui = UiFrame { state, data };
        let mut renderer = TextRenderer::new(&[], None);
        let alone = renderer.pack("", 1280, 720, 720, Some(&ui)).unwrap();
        let both = renderer.pack("Ação", 1280, 720, 720, Some(&ui)).unwrap();
        let caption = renderer.pack("Ação", 1280, 720, 720, None).unwrap();
        assert!(caption.hits.is_empty());
        assert_eq!(both.hits, alone.hits);
        assert!(
            alone
                .hits
                .iter()
                .any(|h| h.action == crate::ui::Action::Seek)
        );
        assert_eq!(both.words[1], alone.words[1] + caption.words[1]);
    }

    #[test]
    fn steady_165hz_overlay_key_performs_zero_rebuilds() {
        let (state, data, _) = crate::ui::Screen::Pausa.fixture((1280, 720)).unwrap();
        let ui = UiFrame { state, data };
        let placement = Placement::default();
        let mut worker = OverlayThread::new(&[], None);
        let started = std::time::Instant::now();
        let current_key = loop {
            let key = OverlayKey::playback(1280, 720, placement, "Legenda", Some(&ui));
            if let Some(res) = worker.request_key(&key, "Legenda", 1280, 720, 720, Some(&ui)) {
                assert!(res.is_ok());
                break key;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        };
        assert_eq!(worker.times.read().0, 1);
        // 165 steady refreshes at 165 Hz must perform zero overlay rebuilds.
        let mut rebuilds = 0u64;
        for _ in 0..165 {
            if !current_key.matches_playback(1280, 720, placement, "Legenda", Some(&ui)) {
                rebuilds += 1;
            }
        }
        assert_eq!(rebuilds, 0);
        assert_eq!(worker.times.read().0, 1);
    }

    #[test]
    fn set_attachments_clears_cache_and_bumps_generation() {
        let mut worker = OverlayThread::new(&[], None);
        let key = OverlayKey::Label("ep".into());
        let started = std::time::Instant::now();
        loop {
            if let Some(res) = worker.request_key(&key, "Ep 1", 640, 360, 360, None) {
                assert!(res.is_ok());
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        }
        assert_eq!(worker.times.read().0, 1);
        assert!(
            worker
                .request_key(&key, "Ep 1", 640, 360, 360, None)
                .is_some()
        );

        worker.set_attachments(Arc::default(), None);
        assert_eq!(worker.generation, 1);
        // Cache was cleared, so requesting the same key returns None until re-packed.
        assert!(
            worker
                .request_key(&key, "Ep 2", 640, 360, 360, None)
                .is_none()
        );
        loop {
            if let Some(res) = worker.request_key(&key, "Ep 2", 640, 360, 360, None) {
                assert!(res.is_ok());
                break;
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            thread::yield_now();
        }
        assert_eq!(worker.times.read().0, 2);
    }
}
