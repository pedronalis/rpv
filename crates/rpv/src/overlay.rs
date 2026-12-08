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

/// Size and side of plain-text subtitles (`sub-size`, `sub-position`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placement {
    pub size: crate::settings::SubSize,
    pub position: crate::settings::SubPosition,
}

impl Placement {
    pub fn of(settings: &crate::settings::Settings) -> Self {
        Self {
            size: settings.sub_size,
            position: settings.sub_position,
        }
    }
}

pub struct TextRenderer {
    catalog: rpv_text::catalog::Catalog,
    override_font: Option<std::path::PathBuf>,
    ui_fonts: Option<crate::ui::Fonts>,
    pub placement: Placement,
}
impl TextRenderer {
    pub fn new(attachments: &[Attachment], override_font: Option<&std::path::Path>) -> Self {
        let attachments: Vec<_> = attachments
            .iter()
            .map(|a| (a.name.clone(), a.data.clone()))
            .collect();
        Self {
            catalog: rpv_text::catalog::Catalog::discover(&attachments, override_font),
            override_font: override_font.map(Into::into),
            ui_fonts: None,
            placement: Placement::default(),
        }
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
            let size = (video_height as f32 / 24.0).max(12.0) * self.placement.size.scale();
            let margin = (video_height / 12).max(16) as i32;
            let lines = text.lines().count().max(1);
            // The baseline of the last line: a margin over the picture's bottom edge, or the
            // first line a margin under its top edge.
            let baseline = |size: f32| match self.placement.position {
                crate::settings::SubPosition::Bottom => {
                    ((height + video_height) / 2) as i32 - margin
                }
                crate::settings::SubPosition::Top => {
                    (height.saturating_sub(video_height) / 2) as i32
                        + margin
                        + (size * 1.4 * (lines - 1) as f32).ceil() as i32
                }
            };
            let (mut words, text_width) = self.catalog.pack(text, size, width, baseline(size))?;
            if text_width > width.saturating_sub(24) {
                let size = (size * width.saturating_sub(24) as f32 / text_width as f32).max(1.0);
                words = self.catalog.pack(text, size, width, baseline(size))?.0;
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
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};
struct Job {
    key: String,
    text: String,
    width: u32,
    height: u32,
    video_height: u32,
    ui: Option<Box<UiFrame>>,
    placement: Placement,
}
type Reply = (String, Result<Arc<Overlay>, String>);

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
    cache: BTreeMap<String, Result<Arc<Overlay>, String>>,
    in_flight: BTreeSet<String>,
    /// Where the next requests set plain-text subtitles; the request key must name it.
    pub placement: Placement,
    pub times: Arc<PackTimes>,
}
impl OverlayThread {
    pub fn new(attachments: &[Attachment], font: Option<&std::path::Path>) -> Self {
        let mut renderer = TextRenderer::new(attachments, font);
        let (jobs, input) = mpsc::sync_channel::<Job>(1);
        let (output, replies) = mpsc::channel();
        let times = Arc::new(PackTimes::default());
        let worker_times = times.clone();
        let thread = thread::spawn(move || {
            while let Ok(job) = input.recv() {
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
                if output.send((job.key, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            jobs: Some(jobs),
            replies,
            thread: Some(thread),
            cache: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            placement: Placement::default(),
            times,
        }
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
        while let Ok((key, result)) = self.replies.try_recv() {
            self.in_flight.remove(&key);
            self.cache.insert(key.clone(), result);
            if self.cache.len() > 4 {
                let victim = self.cache.keys().find(|k| k.as_str() != key).cloned();
                if let Some(victim) = victim {
                    self.cache.remove(&victim);
                }
            }
        }
        if let Some(result) = self.cache.get(key) {
            return Some(result.clone());
        }
        if !self.in_flight.contains(key) {
            let job = Job {
                key: key.into(),
                text: text.into(),
                width,
                height,
                video_height,
                ui: ui.map(|u| Box::new(u.clone())),
                placement: self.placement,
            };
            if self.jobs.as_ref().unwrap().try_send(job).is_ok() {
                self.in_flight.insert(key.into());
            }
        }
        None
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
            renderer.placement = Placement { size, position };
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
}
