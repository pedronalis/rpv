//! Subtitle layout with cmap-based fallback and readable variable-font weight.
use rpv_core::Attachment;
pub struct TextRenderer {
    catalog: rpv_text::catalog::Catalog,
}
impl TextRenderer {
    pub fn new(attachments: &[Attachment], override_font: Option<&std::path::Path>) -> Self {
        let attachments: Vec<_> = attachments
            .iter()
            .map(|a| (a.name.clone(), a.data.clone()))
            .collect();
        Self {
            catalog: rpv_text::catalog::Catalog::discover(&attachments, override_font),
        }
    }
    pub fn pack(
        &mut self,
        text: &str,
        width: u32,
        height: u32,
        video_height: u32,
        progress: Option<f64>,
    ) -> Result<Vec<u32>, String> {
        let size = (video_height as f32 / 24.0).max(12.0);
        let baseline = ((height + video_height) / 2) as i32 - (video_height / 12).max(16) as i32;
        let (mut words, text_width) = self.catalog.pack(text, size, width, baseline)?;
        if text_width > width.saturating_sub(24) {
            let size = (size * width.saturating_sub(24) as f32 / text_width as f32).max(1.0);
            words = self.catalog.pack(text, size, width, baseline)?.0;
        }
        if let Some(progress) = progress {
            let x = width / 16;
            let w = width - width / 8;
            let y = height - (height / 24).max(8);
            let h = (height / 180).max(2);
            let count = words[1];
            let at = 2 + 8 * count as usize;
            words.splice(
                at..at,
                [
                    x,
                    y,
                    w,
                    h,
                    0,
                    0,
                    0xcc555555,
                    1,
                    x,
                    y,
                    (w as f64 * progress.clamp(0.0, 1.0)) as u32,
                    h,
                    0,
                    0,
                    0xffeeeeee,
                    1,
                ],
            );
            words[1] += 2;
        }
        Ok(words)
    }
}

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, mpsc},
    thread,
};
struct Job {
    key: String,
    text: String,
    width: u32,
    height: u32,
    video_height: u32,
    progress: Option<f64>,
}
type Reply = (String, Result<Arc<[u32]>, String>);
/// At most one queued job plus one running job; replies cannot be dropped.
/// The producer drains replies before every submission, bounding outstanding results.
/// Bounded work queue: font rasterization never blocks the presentation thread.
pub struct OverlayThread {
    jobs: Option<mpsc::SyncSender<Job>>,
    replies: mpsc::Receiver<Reply>,
    thread: Option<thread::JoinHandle<()>>,
    cache: BTreeMap<String, Result<Arc<[u32]>, String>>,
    in_flight: BTreeSet<String>,
}
impl OverlayThread {
    pub fn new(attachments: &[Attachment], font: Option<&std::path::Path>) -> Self {
        let mut renderer = TextRenderer::new(attachments, font);
        let (jobs, input) = mpsc::sync_channel::<Job>(1);
        let (output, replies) = mpsc::channel();
        let thread = thread::spawn(move || {
            while let Ok(job) = input.recv() {
                let result = renderer
                    .pack(
                        &job.text,
                        job.width,
                        job.height,
                        job.video_height,
                        job.progress,
                    )
                    .map(Arc::from);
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
        }
    }
    pub fn request(
        &mut self,
        key: &str,
        text: &str,
        width: u32,
        height: u32,
        video_height: u32,
        progress: Option<f64>,
    ) -> Option<Result<Arc<[u32]>, String>> {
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
                progress,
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
                assert!(result.unwrap()[1] > 3);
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
                    assert!(result.unwrap()[1] > 0);
                    break;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                std::thread::yield_now();
            }
        }
    }
}
