//! Bounded media read-ahead; the presentation thread never waits for a packet or decode fence.
use super::*;
use std::{sync::mpsc, thread};

#[cfg(test)]
#[path = "playback_stall_tests.rs"]
mod stall_tests;
#[cfg(test)]
#[path = "playback_still_tests.rs"]
mod still_tests;

/// Decoded frames kept ahead: in-between pictures see the camera path 4–8 pictures ahead.
const READY: usize = 6;

pub struct Metadata {
    attachments: Vec<Attachment>,
    shared_attachments: Arc<[(String, Arc<[u8]>)]>,
    streams: Vec<StreamInfo>,
    audio_params: Vec<(u32, Option<AudioTrim>, AudioCoding)>,
    chapters: Vec<Chapter>,
    dolby_vision_profiles: Vec<(u32, u8)>,
    default_frame_step_ns: Option<u64>,
    /// Keyframe times in player seconds, kept only while the main video decodes on the CPU.
    keyframes: Option<Vec<f64>>,
    supports_live_subtitle: bool,
}
impl Metadata {
    /// Where an arrow from `from` toward `target` lands instead, on a keyframe the CPU decoder
    /// reaches without decoding a whole GOP; `None` keeps the exact seek.
    pub fn snap_keyframe(&self, from: f64, target: f64) -> Option<f64> {
        // 1 µs past the keyframe: float rounding can never put the target before its picture.
        snap(self.keyframes.as_deref()?, from, target).map(|k| k + 1e-6)
    }
    pub fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    pub fn shared_attachments(&self) -> Arc<[(String, Arc<[u8]>)]> {
        Arc::clone(&self.shared_attachments)
    }
    pub fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }
    pub fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        self.dolby_vision_profiles
            .iter()
            .find(|(idx, _)| *idx == stream)
            .map(|(_, profile)| *profile)
    }
    /// Nominal video frame step in nanoseconds from container metadata (`DefaultDuration`), if set.
    pub fn default_frame_step_ns(&self) -> Option<u64> {
        self.default_frame_step_ns
    }
    /// True when the active container supports in-place subtitle lookback without seeking video.
    pub fn supports_live_subtitle(&self) -> bool {
        self.supports_live_subtitle
    }
}

/// Like mpv's keyframe seeks: forward takes the first keyframe at or past `target`, backward the
/// last one at or before it, so each arrow moves at least its own length, however far that
/// keyframe is. None (an exact seek) only when no keyframe lies that way.
fn snap(keyframes: &[f64], from: f64, target: f64) -> Option<f64> {
    if target > from {
        keyframes.get(keyframes.partition_point(|&k| k < target))
    } else if target < from {
        keyframes[..keyframes.partition_point(|&k| k <= target)].last()
    } else {
        None
    }
    .copied()
}

/// The longest rest of a decoder with nowhere to put more. A command, a frame taken and a presenter
/// with none wake it; what it alone notices is the audio and the subtitles running down. A paused
/// file runs down nothing until it resumes, and the subtitles are read 0.2 s ahead: the rest is
/// shorter than that.
#[cfg(not(test))]
const REST: Duration = Duration::from_millis(50);
#[cfg(test)]
const REST: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const PAUSED_REST: Duration = Duration::from_millis(100);
#[cfg(test)]
const PAUSED_REST: Duration = Duration::from_secs(2);
/// A presenter with no frame asks at most this often, as a decoder that polled would.
const STARVED: Duration = Duration::from_millis(5);
/// The longest a seek decodes before the worker looks for a newer command.
const SEEK_SLICE: Duration = Duration::from_millis(10);

/// What the decoder sleeps on. Not the thread's park token: a software decoder parks its own thread
/// on the same one while it waits for its workers, and would take the wake meant for the rest.
#[derive(Default)]
struct Rest {
    woken: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
    sleeping: std::sync::atomic::AtomicBool,
}
impl Rest {
    fn wake(&self) {
        *self.woken.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_one();
    }
    /// Until a wake since the last rest, or `longest`.
    fn sleep(&self, longest: Duration) {
        let woken = self.woken.lock().unwrap_or_else(|e| e.into_inner());
        if !*woken {
            self.sleeping
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let (mut woken, _) = self
            .wake
            .wait_timeout_while(woken, longest, |woken| !*woken)
            .unwrap_or_else(|e| e.into_inner());
        self.sleeping
            .store(false, std::sync::atomic::Ordering::Release);
        *woken = false;
    }
    #[cfg(test)]
    fn wait_until_sleeping(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.sleeping.load(std::sync::atomic::Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

enum Command {
    Seek {
        time: f64,
        preview: bool,
    },
    Restore {
        position: crate::controls::Position,
        preview: bool,
    },
    /// The track and the instant it lands at, as the window read it.
    SelectAudio(u32, f64),
    SelectSubtitle(Option<u32>, f64),
    /// In-place subtitle change carrying `sub_gen` so stale updates from prior switches drop.
    SelectSubtitleLive(Option<u32>, f64, u64),
    SelectSecondarySubtitle(Option<u32>, f64),
    /// In-place secondary subtitle change carrying `sec_sub_gen` so stale updates drop.
    SelectSecondarySubtitleLive(Option<u32>, f64, u64),
}
struct Snapshot {
    current: Option<Frame>,
    leading_audio: bool,
    duration: Option<Duration>,
    eof: bool,
    audio_index: Option<u32>,
    subtitle_index: Option<u32>,
    cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
    secondary_subtitle_index: Option<u32>,
    secondary_cues: Vec<crate::subtitle::Cue>,
    secondary_cues_version: u64,
}
impl Snapshot {
    fn take(media: &mut Decoder) -> Self {
        Self {
            current: media.current.take(),
            leading_audio: media.leading_audio,
            duration: media.duration(),
            eof: media.eof,
            audio_index: media.audio_index,
            subtitle_index: media.subtitle_index,
            cues: media.subtitle_cues.clone(),
            cues_version: media.cues_version,
            secondary_subtitle_index: media.secondary_subtitle_index,
            secondary_cues: media.secondary_subtitle_cues.clone(),
            secondary_cues_version: media.secondary_cues_version,
        }
    }
}
type CueSlot = Arc<std::sync::Mutex<Option<(u64, u64, u64, Vec<crate::subtitle::Cue>)>>>;
enum StartupPicture {
    Queued,
    Probed(Frame),
}
enum Output {
    Cues(CueSlot),
    SecondaryCues(CueSlot),
    Duration(u64, Option<Duration>),
    End(u64, Option<Duration>),
    LeadingAudio(u64, Option<StartupPicture>),
    Tracks(u64, u64, u64, Option<u32>, Option<u32>, Option<u32>),
    Reply(u64, Result<Snapshot>),
    /// The first picture after a seek's reposition, sent once while it decodes to its target.
    Preview(u64, Frame),
    Error(Error),
}
struct ReadyFrame {
    generation: u64,
    frame: Frame,
}
struct Pump {
    commands: Option<mpsc::Sender<(u64, Command)>>,
    output: Option<mpsc::Receiver<Output>>,
    frames: Option<mpsc::Receiver<ReadyFrame>>,
    thread: Option<thread::JoinHandle<()>>,
    rest: Arc<Rest>,
    /// Bumped on every new command and on drop so long background I/O (pre-seek subtitle lookback)
    /// aborts immediately instead of blocking quit or a newer seek.
    cancel: Arc<std::sync::atomic::AtomicU64>,
    starved: std::cell::Cell<Option<std::time::Instant>>,
}
impl Pump {
    fn wake(&self) {
        self.rest.wake();
    }
    /// The presenter has no frame to show.
    fn starve(&self) {
        let now = std::time::Instant::now();
        if self.starved.get().is_none_or(|last| now - last >= STARVED) {
            self.starved.set(Some(now));
            self.wake();
        }
    }
}
impl Drop for Pump {
    fn drop(&mut self) {
        self.cancel
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.commands.take();
        // Unblock a full output queue before joining; old image leases stay with the renderer.
        self.output.take();
        self.frames.take();
        self.wake();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

pub struct Playback {
    grain_scan: Option<crate::grain_scan::Scan>,
    /// The scan is over for the decisions that wait on it: answered, failed (an error, a spawn
    /// that failed) or never started. False until then.
    scan_over: bool,
    /// The `cadence-dedup` verdict still measured for this file; dropping it cancels it.
    cadence_scan: Option<crate::cadence::Scan>,
    grain_model: Option<rpv_image::restore::grain::Model>,
    grain_floor: [f64; 8],
    /// The scan's mark: the file was enlarged before it was encoded.
    upscaled_master: bool,
    /// The scan's verdict on anime or film; unknown until it answers.
    content: crate::neural::Content,
    /// The open file sits under an anime folder (`neural::on_anime_shelf`).
    anime_shelf: bool,
    direct: Option<Decoder>,
    worker: Option<Pump>,
    pub demux: Metadata,
    pub audio: crate::audio::AudioControl,
    leading_audio: bool,
    startup_picture: Option<StartupPicture>,
    pub current: Option<Frame>,
    pub previous: Option<Frame>,
    pending: VecDeque<Frame>,
    pub time_base: Rational,
    pub eof: bool,
    /// The main video stream; `u32::MAX` for audio alone.
    pub video_index: u32,
    cover_picture: Option<crate::ui::draw::Picture>,
    pub alternate_video: bool,
    pub audio_fallback: bool,
    pub audio_index: Option<u32>,
    pub subtitle_index: Option<u32>,
    pub secondary_subtitle_index: Option<u32>,
    pub subtitles_visible: bool,
    duration: Option<Duration>,
    cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
    /// Monotonic UI-side revision bumped on every mutation of `cues` (including transient clears),
    /// preventing revision collisions between empty-while-seeking and landed cues.
    cues_epoch: u64,
    cue_slot: Option<CueSlot>,
    secondary_cues: Vec<crate::subtitle::Cue>,
    secondary_cues_version: u64,
    secondary_cues_epoch: u64,
    secondary_cue_slot: Option<CueSlot>,
    generation: u64,
    subtitle_generation: u64,
    subtitle_epoch: u64,
    subtitle_switching: bool,
    secondary_subtitle_generation: u64,
    secondary_subtitle_epoch: u64,
    /// The target of the seek still decoding (`seek_async`).
    seeking: Option<f64>,
    /// The old picture clock while the calibration return is decoding on the same worker.
    fit_return_clock: Option<(f64, Instant)>,
    /// What the seek in flight has shown since the window last asked.
    jump: Option<Jump>,
    sidecar: Option<crate::subtitle::SidecarTrack>,
    sidecar_paths: Vec<std::path::PathBuf>,
    sidecar_index: usize,
    sidecar_version: u64,
    secondary_sidecar: Option<crate::subtitle::SidecarTrack>,
    secondary_sidecar_index: Option<usize>,
    secondary_sidecar_version: u64,
    /// The `.srt` beside the video shows instead of any embedded track; on from the start
    /// when there is one.
    pub sidecar_shown: bool,
    /// True while playback is momentarily paused to let slow disk/network I/O refill.
    stalled: bool,
    stall_since: Option<Instant>,
}
impl Playback {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::from_decoder(Decoder::open(path)?))
    }
    /// Opens `path` with the tracks `prefs` prefers.
    pub fn open_with(path: &Path, prefs: &crate::tracks::Preferences) -> Result<Self> {
        Ok(Self::from_decoder(Decoder::open_with(path, prefs)?))
    }
    pub fn open_with_options(
        path: &Path,
        prefs: &crate::tracks::Preferences,
        defer_video: bool,
        video_device: Option<&Arc<DeviceContext>>,
    ) -> Result<Self> {
        let mut this = Self::from_decoder(Decoder::open_with_options(
            path,
            prefs,
            defer_video,
            video_device,
        )?);
        if this
            .direct
            .as_ref()
            .and_then(|m| m.video.as_ref())
            .is_some_and(|v| v.backend() == "vulkan")
        {
            this.demux.keyframes = None;
        }
        Ok(this)
    }
    pub(super) fn from_decoder(mut media: Decoder) -> Self {
        Self {
            grain_scan: None,
            scan_over: false,
            cadence_scan: None,
            grain_model: None,
            grain_floor: [0.0; 8],
            upscaled_master: false,
            content: crate::neural::Content::Unknown,
            anime_shelf: false,
            demux: Metadata {
                shared_attachments: Arc::from(
                    media
                        .demux
                        .attachments()
                        .iter()
                        .map(|a| (a.name.clone(), Arc::clone(&a.data)))
                        .collect::<Vec<_>>(),
                ),
                attachments: media.demux.attachments().to_vec(),
                // An untouched alternate track must not construct a decoder at startup.
                audio_params: media
                    .demux
                    .streams()
                    .iter()
                    .filter(|s| s.kind == StreamKind::Audio)
                    .map(|s| {
                        (
                            s.index,
                            media.demux.audio_trim(s.index),
                            media.demux.audio_coding(s.index),
                        )
                    })
                    .collect(),
                streams: media
                    .demux
                    .streams()
                    .iter()
                    .filter(|s| {
                        s.kind != StreamKind::Audio || !media.refused_audio.contains(&s.index)
                    })
                    .cloned()
                    .collect(),
                chapters: media.demux.chapters().to_vec(),
                dolby_vision_profiles: media
                    .demux
                    .streams()
                    .iter()
                    .filter_map(|s| {
                        media
                            .demux
                            .dolby_vision_profile(s.index)
                            .map(|p| (s.index, p))
                    })
                    .collect(),
                default_frame_step_ns: (media.video_index != u32::MAX)
                    .then(|| {
                        media
                            .demux
                            .default_frame_duration(media.video_index)
                            .and_then(|d| u64::try_from(d.as_nanos()).ok())
                            .filter(|&ns| ns > 0)
                    })
                    .flatten(),
                keyframes: media
                    .video
                    .as_ref()
                    .filter(|v| !media.alternate_video && v.backend() != "vulkan")
                    .and_then(|_| media.demux.keyframe_times())
                    .map(|times| times.iter().map(Duration::as_secs_f64).collect()),
                supports_live_subtitle: media.subtitle_source.is_some()
                    && media.demux.stream_byte_position().is_some(),
            },
            audio: media.audio.control(),
            leading_audio: media.leading_audio,
            startup_picture: None,
            current: media.current.take(),
            previous: None,
            pending: VecDeque::new(),
            time_base: media.time_base,
            eof: media.eof,
            video_index: media.video_index,
            cover_picture: media.cover_picture(),
            alternate_video: media.alternate_video,
            audio_fallback: !media.refused_audio.is_empty(),
            audio_index: media.audio_index,
            subtitle_index: media.subtitle_index,
            secondary_subtitle_index: media.secondary_subtitle_index,
            subtitles_visible: media.subtitles_visible,
            duration: media.duration(),
            cues: media.subtitle_cues.clone(),
            cues_version: media.cues_version,
            cues_epoch: 0,
            secondary_cues: media.secondary_subtitle_cues.clone(),
            secondary_cues_version: media.secondary_cues_version,
            secondary_cues_epoch: 0,
            secondary_cue_slot: None,
            generation: 0,
            subtitle_generation: 0,
            subtitle_epoch: 0,
            subtitle_switching: false,
            secondary_subtitle_generation: 0,
            secondary_subtitle_epoch: 0,
            seeking: None,
            fit_return_clock: None,
            jump: None,
            cue_slot: None,
            sidecar_shown: media.sidecar.is_some(),
            sidecar_version: u64::from(media.sidecar.is_some()),
            sidecar: media.sidecar.take(),
            sidecar_paths: std::mem::take(&mut media.sidecar_paths),
            sidecar_index: 0,
            secondary_sidecar: None,
            secondary_sidecar_index: None,
            secondary_sidecar_version: 0,
            stalled: false,
            stall_since: None,
            direct: Some(media),
            worker: None,
        }
    }
    /// Start after opening/preroll; all file/cache work stays on the scan worker.
    pub fn start_grain_scan(&mut self, path: &Path, cache: std::path::PathBuf) {
        self.grain_scan = None;
        self.scan_over = false;
        self.grain_model = None;
        self.grain_floor = [0.0; 8];
        self.upscaled_master = false;
        self.content = crate::neural::Content::Unknown;
        self.anime_shelf = crate::neural::on_anime_shelf(path);
        if self.alternate_video || self.video_index == u32::MAX {
            self.scan_over = true;
            return;
        }
        // A cached result is taken now, before the first picture: the mark it carries picks
        // the graph, so opening a cached marked file builds the pipeline once.
        if let Some(report) = crate::grain_scan::cached(path, cache.clone()) {
            self.upscaled_master = report.upscaled;
            self.content = crate::neural::with_shelf(report.content, self.anime_shelf);
            self.grain_model = Some(report.model);
            self.grain_floor = report.floor;
            self.scan_over = true;
            return;
        }
        self.scan_started(crate::grain_scan::Scan::spawn(path.to_owned(), cache));
    }
    /// A scan that could not start is over: nothing will answer.
    fn scan_started(&mut self, spawned: std::io::Result<crate::grain_scan::Scan>) {
        self.scan_over = spawned.is_err();
        self.grain_scan = spawned.ok();
    }
    /// No scan for this file (no cache directory): over from the start.
    pub fn no_grain_scan(&mut self) {
        self.grain_scan = None;
        self.scan_over = true;
    }
    /// Whether the scan is over: answered, failed or never started. Read after `grain_model`.
    pub fn scan_over(&self) -> bool {
        self.scan_over
    }
    /// No lock or I/O on the presentation thread. Synthesis consumes this in stage five.
    pub fn grain_model(&mut self) -> Option<&rpv_image::restore::grain::Model> {
        if let Some(result) = self.grain_scan.as_ref().and_then(|scan| scan.poll()) {
            self.grain_scan = None;
            // An error is an end too: no answer will come for this file.
            self.scan_over = true;
            if let Ok(report) = result {
                self.upscaled_master = report.upscaled;
                self.content = crate::neural::with_shelf(report.content, self.anime_shelf);
                self.grain_model = Some(report.model);
                self.grain_floor = report.floor;
            }
        }
        self.grain_model.as_ref()
    }
    /// The scan's flat-area texture floor; zeros until the scan finishes. Read after `grain_model`.
    pub fn grain_floor(&self) -> [f64; 8] {
        self.grain_floor
    }
    /// Arrives with the grain model, when the background scan finishes; false until then.
    pub fn upscaled_master(&self) -> bool {
        self.upscaled_master
    }
    /// The open file sits under an anime folder: known at open.
    pub fn anime_shelf(&self) -> bool {
        self.anime_shelf
    }
    /// Arrives with the grain model too; unknown until then.
    pub fn content(&self) -> crate::neural::Content {
        self.content
    }
    pub fn is_audio_only(&self) -> bool {
        self.video_index == u32::MAX
    }
    pub fn cover_picture(&self) -> Option<crate::ui::draw::Picture> {
        self.cover_picture.clone()
    }
    pub fn has_device(&self) -> bool {
        self.direct.as_ref().is_some_and(Decoder::has_device)
    }
    pub fn use_device(&mut self, ctx: &Arc<DeviceContext>) -> Result<()> {
        if self.current.is_some() {
            return Err(Error::Invalid(
                "cannot replace a running video decoder".into(),
            ));
        }
        let media = self.direct.as_mut().ok_or_else(disconnected)?;
        media.use_device(ctx)?;
        if media
            .video
            .as_ref()
            .is_some_and(|v| v.backend() == "vulkan")
        {
            // The GPU seeks exactly in ~0.1 s: keyframe arrows are only for CPU decoding.
            self.demux.keyframes = None;
        }
        Ok(())
    }
    /// `cadence-dedup` on this file: call at open, before the first picture and without
    /// [`Self::use_device`], whose pictures the removal cannot measure.
    pub fn set_cadence(&mut self, open: crate::cadence::Open) -> Result<()> {
        self.direct
            .as_mut()
            .ok_or_else(disconnected)?
            .set_cadence(open.state, open.step);
        self.cadence_scan = open.scan;
        Ok(())
    }
    /// Allow the worker to supply a video picture for graphics initialization before intro audio.
    pub fn start_buffering_with_intro_probe(&mut self, path: &Path) -> Result<()> {
        if let Some(media) = &mut self.direct
            && self.generation == 0
            && media.video.is_some()
            && media.audio_index.is_some()
        {
            media.startup_video_probe = Some(path.to_owned());
            self.leading_audio = false;
        }
        self.start_buffering()
    }
    /// Call after preroll/restore, while the media clock is paused.
    pub fn start_buffering(&mut self) -> Result<()> {
        let Some(media) = self.direct.take() else {
            return Ok(());
        };
        let (commands, input) = mpsc::channel();
        let (frames, ready) = mpsc::sync_channel(READY);
        // Only frames consume capacity. Caption notices share one replaceable snapshot,
        // including while video is backpressured or its demux has reached EOF.
        let (output, replies) = mpsc::channel();
        let generation = self.generation;
        let rest = Arc::<Rest>::default();
        let worker_rest = rest.clone();
        let cancel = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let worker_cancel = cancel.clone();
        let worker = thread::Builder::new()
            .name("rpv-media".into())
            .spawn(move || {
                decode(
                    media,
                    generation,
                    input,
                    frames,
                    output,
                    worker_rest,
                    worker_cancel,
                )
            })?;
        self.worker = Some(Pump {
            commands: Some(commands),
            output: Some(replies),
            frames: Some(ready),
            thread: Some(worker),
            rest,
            cancel,
            starved: Default::default(),
        });
        Ok(())
    }
    fn apply(&mut self, state: Snapshot) {
        let cues_changed =
            self.cues_version != state.cues_version || self.cues.len() != state.cues.len();
        let sec_cues_changed = self.secondary_cues_version != state.secondary_cues_version
            || self.secondary_cues.len() != state.secondary_cues.len();
        self.subtitle_switching = false;
        self.current = state.current;
        self.previous = None;
        self.leading_audio = state.leading_audio;
        self.duration = state.duration;
        self.eof = state.eof;
        self.audio_index = state.audio_index;
        self.subtitle_index = state.subtitle_index;
        self.cues = state.cues;
        self.cues_version = state.cues_version;
        if cues_changed {
            self.cues_epoch = self.cues_epoch.wrapping_add(1);
        }
        self.secondary_subtitle_index = state.secondary_subtitle_index;
        self.secondary_cues = state.secondary_cues;
        self.secondary_cues_version = state.secondary_cues_version;
        if sec_cues_changed {
            self.secondary_cues_epoch = self.secondary_cues_epoch.wrapping_add(1);
        }
    }
    fn notice(&mut self, output: Output) -> Result<()> {
        match output {
            Output::Cues(slot) => self.cue_slot = Some(slot),
            Output::SecondaryCues(slot) => self.secondary_cue_slot = Some(slot),
            Output::Duration(generation, duration) if generation == self.generation => {
                self.duration = duration;
            }
            Output::LeadingAudio(generation, startup_picture) if generation == self.generation => {
                self.leading_audio = true;
                self.startup_picture = startup_picture;
            }
            Output::End(generation, duration) if generation == self.generation => {
                self.eof = true;
                self.duration = duration;
            }
            Output::Tracks(generation, sub_gen, sec_sub_gen, audio, subtitle, secondary)
                if generation == self.generation =>
            {
                self.audio_index = audio;
                if sub_gen == self.subtitle_generation {
                    self.subtitle_index = subtitle;
                }
                if sec_sub_gen == self.secondary_subtitle_generation {
                    self.secondary_subtitle_index = secondary;
                }
            }
            Output::Error(error) => return Err(error),
            Output::Reply(generation, state) if generation == self.generation => {
                if self.seeking.take().is_none() {
                    return Err(Error::Invalid("unexpected media reply".into()));
                }
                self.apply(state?);
                self.jump = Some(Jump::Landed);
            }
            Output::Preview(generation, frame)
                if generation == self.generation && self.seeking.is_some() =>
            {
                self.current = Some(frame);
                self.previous = None;
                self.jump.get_or_insert(Jump::Preview);
            }
            // Replies and previews of a generation a newer command replaced.
            _ => (),
        }
        Ok(())
    }
    fn poll_cues(&mut self) {
        // Presentation never waits for the media worker's publication lock.
        let update = self
            .cue_slot
            .as_ref()
            .and_then(|slot| slot.try_lock().ok().and_then(|mut slot| slot.take()));
        if let Some((generation, sub_gen, version, cues)) = update
            && generation == self.generation
            && sub_gen == self.subtitle_generation
        {
            self.subtitle_switching = false;
            if version != self.cues_version {
                self.cues = cues;
                self.cues_version = version;
                self.cues_epoch = self.cues_epoch.wrapping_add(1);
            }
        }
        let sec_update = self
            .secondary_cue_slot
            .as_ref()
            .and_then(|slot| slot.try_lock().ok().and_then(|mut slot| slot.take()));
        if let Some((generation, sec_sub_gen, version, cues)) = sec_update
            && generation == self.generation
            && sec_sub_gen == self.secondary_subtitle_generation
            && version != self.secondary_cues_version
        {
            self.secondary_cues = cues;
            self.secondary_cues_version = version;
            self.secondary_cues_epoch = self.secondary_cues_epoch.wrapping_add(1);
        }
    }
    fn drain_notices(&mut self) -> Result<()> {
        // Track shortcuts also poll here. The prepared reply belongs to the next picture
        // timeline and cannot reach the current one while the calibration is still shown.
        if self.preparing_fit_return() {
            return Ok(());
        }
        loop {
            let output = self
                .worker
                .as_ref()
                .ok_or_else(disconnected)?
                .output
                .as_ref()
                .unwrap()
                .try_recv();
            match output {
                Ok(output) => self.notice(output)?,
                Err(mpsc::TryRecvError::Empty) => {
                    self.poll_cues();
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
            }
        }
    }
    fn select_current_with(&mut self, mut allow_next: impl FnMut(&Frame) -> bool) {
        while self
            .pending
            .front()
            .is_some_and(|f| (self.current.is_none() && !self.leading_audio) || allow_next(f))
        {
            let next = self.pending.pop_front();
            if let Some(prev) = self.current.replace(next.unwrap()) {
                self.previous = Some(prev);
            }
        }
    }
    /// The audio buffer is full before the first picture. Start sound against the same clock
    /// used to select video, so that demux can continue without filling unbounded memory.
    pub fn start_leading_audio<E>(
        &mut self,
        prepare: impl FnOnce(&Self, &Frame) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        if !self.leading_audio || self.seeking.is_some() || !self.audio.paused() {
            return Ok(());
        }
        if let Some(picture) = &self.startup_picture {
            let frame = match picture {
                StartupPicture::Queued => self.current.as_ref().or_else(|| self.upcoming().next()),
                StartupPicture::Probed(frame) => Some(frame),
            };
            let Some(frame) = frame else { return Ok(()) };
            prepare(self, frame)?;
            self.startup_picture = None;
        }
        self.audio.resume_after(0.0);
        Ok(())
    }
    pub fn leading_audio(&self) -> bool {
        self.leading_audio
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        let tb = self.time_base;
        self.advance_with(time, |f| seconds(f.pts(), tb) <= time)
    }
    /// Advances using de-quantized Matroska timestamps so 1 ms PTS jitter never flips frame ties
    /// when `DisplaySync` locks onto a fixed VBlank grid.
    pub fn advance_dequantized(
        &mut self,
        limit_ns: f64,
        step_ns: f64,
        even: &mut crate::display_sync::EvenPtsTracker,
    ) -> Result<()> {
        let tb = self.time_base;
        self.advance_with(limit_ns / 1e9, |f| {
            let pts_ns = (seconds(f.pts(), tb) * 1e9).round() as i64;
            even.peek(pts_ns, step_ns) <= limit_ns
        })
    }
    fn advance_with(
        &mut self,
        time: f64,
        mut allow_next: impl FnMut(&Frame) -> bool,
    ) -> Result<()> {
        if self.fit_return_clock.is_some() {
            self.select_current_with(&mut allow_next);
            return Ok(());
        }
        if let Some(media) = &mut self.direct {
            media.current = self.current.take();
            media.advance(time)?;
            let state = Snapshot::take(media);
            self.apply(state);
            return Ok(());
        }
        self.drain_notices()?;
        // While a seek is in flight or has just landed, `time` is still the caller's pre-seek
        // clock; keep draining new-generation frames into `pending`, but wait for the caller to
        // consume the landing and re-anchor the clock before advancing `self.current`.
        let mut hold_seek = self.seeking.is_some() || self.jump == Some(Jump::Landed);
        for _ in 0..READY {
            if !hold_seek {
                self.select_current_with(&mut allow_next);
            }
            if self.pending.len() >= READY {
                return Ok(());
            }
            let worker = self.worker.as_ref().ok_or_else(disconnected)?;
            match worker.frames.as_ref().unwrap().try_recv() {
                Ok(ReadyFrame { generation, frame }) => {
                    worker.wake();
                    if generation == self.generation {
                        self.pending.push_back(frame);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if !self.eof {
                        worker.starve();
                    }
                    self.update_stall_state();
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(disconnected()),
            }
            self.drain_notices()?;
            hold_seek |= self.seeking.is_some() || self.jump == Some(Jump::Landed);
        }
        if !hold_seek {
            self.select_current_with(&mut allow_next);
        }
        self.update_stall_state();
        Ok(())
    }
    pub fn stalled(&self) -> bool {
        self.stalled
    }
    fn clear_stall(&mut self) {
        self.stall_since = None;
        if self.stalled {
            self.stalled = false;
            self.audio.set_stalled(false);
        }
    }
    fn update_stall_state(&mut self) {
        if self.eof
            || self.audio.paused()
            || self.seeking.is_some()
            || self.jump == Some(Jump::Landed)
            || self.leading_audio
            || self.fit_return_clock.is_some()
        {
            self.clear_stall();
            return;
        }
        let live_audio =
            self.audio_index.is_some() && !self.audio.simulated() && self.audio.had_audio();
        let video_only = self.audio_index.is_none() && self.video_index != u32::MAX;
        if self.stalled {
            let refilled = if live_audio {
                self.audio.queued_duration() >= 0.35
                    && (self.video_index == u32::MAX || self.pending.len() >= 2)
            } else if video_only {
                self.pending.len() >= 2
            } else {
                true
            };
            if refilled {
                self.clear_stall();
            }
            return;
        }
        if live_audio {
            if self.audio.queued_duration() < 0.04
                && (self.video_index == u32::MAX
                    || (self.pending.is_empty() && self.current.is_some()))
            {
                self.stall_since = None;
                self.stalled = true;
                self.audio.set_stalled(true);
                eprintln!("rpv: io stall — buffering");
            }
        } else if video_only && self.pending.is_empty() && self.current.is_some() {
            let since = *self.stall_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(150) {
                self.stall_since = None;
                self.stalled = true;
                self.audio.set_stalled(true);
                eprintln!("rpv: io stall — buffering");
            }
        } else {
            self.stall_since = None;
        }
    }
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }
    /// The timestamp (nanoseconds) of the frame after the one on screen, when decoded.
    pub fn next_pts_ns(&self) -> Option<i64> {
        self.next_pts().map(|s| (s * 1e9).round() as i64)
    }
    /// The timestamp (seconds) of the frame after the one on screen, when decoded.
    pub fn next_pts(&self) -> Option<f64> {
        self.pending
            .front()
            .or_else(|| self.direct.as_ref().and_then(|d| d.pending.front()))
            .map(|f| seconds(f.pts(), self.time_base))
    }
    /// The decoded frames after the one on screen, in order.
    pub fn upcoming(&self) -> impl Iterator<Item = &Frame> {
        self.pending
            .iter()
            .chain(self.direct.iter().flat_map(|d| d.pending.iter()))
    }
    fn command(&mut self, command: Command) -> Result<()> {
        self.clear_stall();
        self.fit_return_clock = None;
        let was_paused = self.audio.paused();
        self.audio.hold_for_seek();
        self.leading_audio = false;
        self.startup_picture = None;
        self.pending.clear();
        self.current = None;
        self.previous = None;
        // A seek this replaces never lands: the window still settles its clock and pacing.
        self.jump = self.seeking.take().map(|_| Jump::Landed);
        self.generation = self.generation.wrapping_add(1);
        if let Some(media) = &mut self.direct {
            let res = execute(media, command);
            self.audio.pause(was_paused);
            res?;
            let state = Snapshot::take(media);
            self.apply(state);
            return Ok(());
        }
        let worker = self.worker.as_ref().ok_or_else(disconnected)?;
        worker
            .cancel
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        worker
            .commands
            .as_ref()
            .unwrap()
            .send((self.generation, command))
            .map_err(|_| disconnected())?;
        worker.wake();
        // Consume the old bounded output before awaiting the acknowledged new generation.
        loop {
            // Draining frames unblocks a producer that was already publishing the old generation.
            for _ in 0..READY {
                if self.pending.len() >= READY {
                    break;
                }
                match self
                    .worker
                    .as_ref()
                    .unwrap()
                    .frames
                    .as_ref()
                    .unwrap()
                    .try_recv()
                {
                    Ok(ReadyFrame { generation, frame }) => {
                        self.worker.as_ref().unwrap().wake();
                        if generation == self.generation {
                            self.pending.push_back(frame);
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.audio.pause(was_paused);
                        return Err(disconnected());
                    }
                }
            }
            let output = self
                .worker
                .as_ref()
                .unwrap()
                .output
                .as_ref()
                .unwrap()
                .recv_timeout(Duration::from_millis(1));
            match output {
                Ok(Output::Reply(generation, state)) if generation == self.generation => {
                    self.audio.pause(was_paused);
                    let state = state?;
                    self.apply(state);
                    self.poll_cues();
                    return Ok(());
                }
                Ok(output) => self.notice(output)?,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.audio.pause(was_paused);
                    return Err(disconnected());
                }
            }
        }
    }
    pub fn seek(&mut self, time: f64) -> Result<()> {
        self.command(Command::Seek {
            time,
            preview: false,
        })
    }
    /// Seeks without waiting: the picture on screen stays until the seek's first picture, then
    /// its target, arrive through `advance` (`take_jump` tells which). A newer seek or command
    /// replaces it. Without the read-ahead worker it waits, as `seek`.
    pub fn seek_async(&mut self, time: f64) -> Result<()> {
        self.seek_async_with_preview(time, true)
    }
    fn seek_async_with_preview(&mut self, time: f64, preview: bool) -> Result<()> {
        // As the worker clamps it, so arrows added to a pending target stay in the file.
        let time = time
            .max(0.0)
            .min(self.duration.map_or(f64::MAX, |d| d.as_secs_f64()));
        self.command_async(Command::Seek { time, preview }, time)
    }
    /// Seeks out of calibration and restores the mute setting from before it.
    pub fn seek_async_after_fit(&mut self, time: f64, was_muted: bool) -> Result<()> {
        // Holding the seek flushes the old queue. Its fade must be captured while muted.
        let result = self.seek_async(time);
        self.restore_fit_mute(was_muted);
        result
    }
    /// Starts the return on the worker while presentation continues on already decoded pictures.
    pub fn prepare_fit_return(&mut self, time: f64, keep_playing_for: Duration) -> Result<bool> {
        if self.worker.is_none() || self.seeking.is_some() || self.eof || !self.audio.level().1 {
            return Ok(false);
        }
        let clock = (self.audio.clock(), Instant::now());
        // Use only the existing read-ahead. If it cannot cover the rest of the screen,
        // keep decoding the old position and try again next redraw.
        if self.pending.back().is_none_or(|frame| {
            seconds(frame.pts(), self.time_base) < clock.0 + keep_playing_for.as_secs_f64()
        }) {
            return Ok(false);
        }
        let old_pictures = std::mem::take(&mut self.pending);
        eprintln!("rpv: fit: preparing return to {time:.3}");
        self.seek_async_with_preview(time, false)?;
        self.pending = old_pictures;
        self.fit_return_clock = Some(clock);
        Ok(true)
    }
    /// Returns to the start of calibration, using the seek already sent if it still owns playback.
    pub fn rewind_after_fit(&mut self, time: f64, was_muted: bool) -> Result<()> {
        if self.release_fit_return(was_muted) {
            return Ok(());
        }
        let result = self.seek_async_with_preview(time, false);
        self.restore_fit_mute(was_muted);
        result
    }
    /// Gives presentation access to the prepared landing without resuming the audio device.
    fn release_fit_return(&mut self, was_muted: bool) -> bool {
        if self.fit_return_clock.take().is_none() {
            return false;
        }
        self.pending.clear();
        self.previous = None;
        self.restore_fit_mute(was_muted);
        true
    }
    fn restore_fit_mute(&mut self, was_muted: bool) {
        if !was_muted && self.audio.level().1 {
            self.audio.mute();
        }
    }
    pub fn preparing_fit_return(&self) -> bool {
        self.fit_return_clock.is_some()
    }
    pub fn presentation_clock(&self) -> f64 {
        self.fit_return_clock.map_or_else(
            || self.audio.clock(),
            |(clock, started)| clock + started.elapsed().as_secs_f64(),
        )
    }
    pub fn presentation_position(&self) -> f64 {
        if self.preparing_fit_return() {
            self.presentation_clock()
        } else {
            self.seeking.unwrap_or_else(|| self.audio.clock())
        }
    }
    /// Sends `command` without waiting, as `seek_async`; `time` is where it lands.
    fn command_async(&mut self, command: Command, time: f64) -> Result<()> {
        self.clear_stall();
        self.fit_return_clock = None;
        if self.worker.is_none() {
            return self.command(command);
        }
        self.audio.hold_for_seek();
        self.leading_audio = false;
        self.startup_picture = None;
        let worker = self.worker.as_ref().unwrap();
        worker
            .cancel
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        worker
            .commands
            .as_ref()
            .unwrap()
            .send((self.generation.wrapping_add(1), command))
            .map_err(|_| disconnected())?;
        worker.wake();
        self.generation = self.generation.wrapping_add(1);
        self.subtitle_generation = 0;
        self.subtitle_switching = false;
        self.secondary_subtitle_generation = 0;
        self.pending.clear();
        self.previous = None;
        self.eof = false;
        self.seeking = Some(time);
        self.jump = None;
        Ok(())
    }
    /// The target of the seek still decoding.
    pub fn seeking(&self) -> Option<f64> {
        self.seeking
    }
    /// Token identifying the current seek or track change, excluding live subtitle updates.
    pub fn command_generation(&self) -> u64 {
        self.generation
    }
    /// True while an asynchronous live subtitle switch is waiting on the worker.
    pub fn subtitle_switching(&self) -> bool {
        self.subtitle_switching
    }
    /// What the seek in flight showed since the last call: its first picture, or its target.
    pub fn take_jump(&mut self) -> Option<Jump> {
        self.jump.take()
    }
    pub fn restore(&mut self, saved: &crate::controls::Position) -> Result<()> {
        self.command(Command::Restore {
            position: saved.clone(),
            preview: false,
        })
    }
    /// Restores saved tracks and seeks to `saved.seconds` asynchronously on the media worker,
    /// mirroring `seek_async` + track selection. Without the read-ahead worker it waits, as `restore`.
    pub fn restore_async(
        &mut self,
        saved: &crate::controls::Position,
        preview: bool,
    ) -> Result<()> {
        let time = saved
            .seconds
            .max(0.0)
            .min(self.duration.map_or(f64::MAX, |d| d.as_secs_f64()));
        let audio = self
            .demux
            .streams
            .iter()
            .find(|s| s.index as i32 == saved.audio_idx && s.kind == StreamKind::Audio)
            .map(|s| s.index)
            .filter(|&index| self.check_audio(index).is_ok());
        let subtitle = self
            .demux
            .streams
            .iter()
            .find(|s| s.index as i32 == saved.sub_idx && s.kind == StreamKind::Subtitle)
            .map(|s| s.index);
        self.command_async(
            Command::Restore {
                position: saved.clone(),
                preview,
            },
            time,
        )?;
        if let Some(index) = audio {
            self.audio_index = Some(index);
        }
        self.subtitle_index = subtitle;
        if self.seeking.is_some() && !self.cues.is_empty() {
            self.cues.clear();
            self.cues_epoch = self.cues_epoch.wrapping_add(1);
        }
        Ok(())
    }
    pub fn cycle_audio(&mut self) -> Result<()> {
        self.fresh_tracks()?;
        let indices: Vec<u32> = self.stream_indices(StreamKind::Audio).collect();
        if indices.is_empty() {
            return Ok(());
        }
        let next = self
            .audio_index
            .and_then(|id| indices.iter().position(|i| *i == id))
            .map_or(0, |i| (i + 1) % indices.len());
        for offset in 0..indices.len() {
            let index = indices[(next + offset) % indices.len()];
            if self.audio_index == Some(index) {
                return Ok(());
            }
            match self.select_audio(index) {
                Err(Error::Unsupported(_)) => continue,
                other => return other,
            }
        }
        Ok(())
    }
    /// The worker may have changed tracks on its own (a chained stream): the cycle starts
    /// from what it plays.
    fn fresh_tracks(&mut self) -> Result<()> {
        if self.worker.is_some() {
            self.drain_notices()?;
        }
        Ok(())
    }
    fn stream_indices(&self, kind: StreamKind) -> impl Iterator<Item = u32> + '_ {
        self.demux
            .streams
            .iter()
            .filter(move |s| s.kind == kind)
            .map(|s| s.index)
    }
    /// The next subtitle, as `j`: with a file beside the video, that file, then none, then
    /// each embedded track.
    pub fn cycle_subtitle(&mut self) -> Result<()> {
        self.fresh_tracks()?;
        let embedded: Vec<u32> = self.stream_indices(StreamKind::Subtitle).collect();
        if self.sidecar.is_none() {
            // None, then each embedded track.
            let next = match self.subtitle_index {
                None => embedded.first().copied(),
                Some(i) => embedded
                    .iter()
                    .position(|e| *e == i)
                    .and_then(|n| embedded.get(n + 1).copied()),
            };
            if next == self.subtitle_index {
                // No embedded track: nothing to change, nothing to reposition.
                return Ok(());
            }
            return self.select_subtitle(next);
        }
        if self.sidecar_shown {
            for i in self.sidecar_index + 1..self.sidecar_paths.len() {
                if self.activate_sidecar(i) {
                    return Ok(());
                }
            }
            if self.subtitle_index.is_none() {
                // Nothing decodes under the file: hiding it needs no seek.
                self.sidecar_shown = false;
                return Ok(());
            }
            return self.select_subtitle(None);
        }
        let next = match self.subtitle_index {
            None => embedded.first().copied(),
            Some(i) => embedded
                .iter()
                .position(|e| *e == i)
                .and_then(|n| embedded.get(n + 1).copied()),
        };
        match next {
            Some(index) => self.select_subtitle(Some(index)),
            None => {
                for i in 0..self.sidecar_paths.len() {
                    if self.activate_sidecar(i) {
                        break;
                    }
                }
                self.show_sidecar()
            }
        }
    }
    fn activate_sidecar(&mut self, i: usize) -> bool {
        if self.sidecar_index != i {
            let Ok(mut track) = crate::subtitle::load_sidecar(&self.sidecar_paths[i]) else {
                return false;
            };
            if track.cues.is_empty() {
                return false;
            }
            self.sidecar_version = self.sidecar_version.wrapping_add(1).max(1);
            track.version = self.sidecar_version;
            self.sidecar = Some(track);
            self.sidecar_index = i;
        }
        if self.secondary_sidecar_index == Some(i) {
            self.clear_secondary_sidecar();
        }
        self.sidecar_shown = true;
        true
    }
    fn clear_secondary_sidecar(&mut self) {
        if self.secondary_sidecar.take().is_some() || self.secondary_sidecar_index.take().is_some()
        {
            self.secondary_sidecar_version = self.secondary_sidecar_version.wrapping_add(1);
        }
    }
    fn activate_secondary_sidecar(&mut self, i: usize) -> bool {
        if self.sidecar_shown && self.sidecar_index == i {
            return false;
        }
        if self.secondary_sidecar_index != Some(i) {
            let Ok(mut track) = crate::subtitle::load_sidecar(&self.sidecar_paths[i]) else {
                return false;
            };
            if track.cues.is_empty() {
                return false;
            }
            self.secondary_sidecar_version = self.secondary_sidecar_version.wrapping_add(1).max(1);
            track.version = self.secondary_sidecar_version;
            self.secondary_sidecar = Some(track);
            self.secondary_sidecar_index = Some(i);
        }
        true
    }

    // Legacy rows use -1 or a nonnegative stream index. Use negative values
    // for explicit off, hidden tracks and external names. Never open a path
    // from history: match its stable FNV-1a key against discovered files.
    fn external_key(&self, path: &Path) -> i32 {
        let hash = path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(2166136261u32, |h, b| {
                (h ^ u32::from(*b)).wrapping_mul(16777619)
            });
        i32::MIN | (hash as i32 & 0x1fff_ffff)
    }
    pub fn saved_subtitle(&self) -> i32 {
        if self.sidecar_shown
            && let Some(path) = self.sidecar_paths.get(self.sidecar_index)
        {
            return self.external_key(path)
                | if self.subtitles_visible {
                    0
                } else {
                    0x2000_0000
                };
        }
        match (self.subtitle_index, self.subtitles_visible) {
            (Some(index), true) => index as i32,
            (Some(index), false) => -4 - (index.min(0x3fff_fffb) as i32),
            (None, true) => -2,
            (None, false) => -3,
        }
    }
    pub fn restore_subtitle(&mut self, code: i32) -> i32 {
        if code == -1 {
            return -1;
        }
        if code < -0x3fff_ffff {
            if let Some(i) = self
                .sidecar_paths
                .iter()
                .position(|p| self.external_key(p) == (code & !0x2000_0000))
            {
                self.activate_sidecar(i);
            }
            self.subtitles_visible = code & 0x2000_0000 == 0;
            return -1;
        }
        self.sidecar_shown = false;
        self.subtitles_visible = code >= -2;
        if code <= -4 { -code - 4 } else { code.max(-1) }
    }
    /// The external subtitle beside or dropped onto the video exists.
    pub fn has_sidecar(&self) -> bool {
        self.sidecar.is_some()
    }
    /// All discovered external subtitle paths in preferred display order.
    pub fn sidecar_paths(&self) -> &[std::path::PathBuf] {
        &self.sidecar_paths
    }
    /// Index into [`Self::sidecar_paths`] when an external subtitle is currently shown.
    pub fn active_sidecar_index(&self) -> Option<usize> {
        self.sidecar_shown
            .then_some(self.sidecar_index)
            .filter(|&i| i < self.sidecar_paths.len())
    }
    /// Loads and displays the external subtitle at `index` in [`Self::sidecar_paths`].
    pub fn select_sidecar(&mut self, index: usize) -> Result<()> {
        if index >= self.sidecar_paths.len() {
            return Err(Error::Invalid(
                "external subtitle index out of range".into(),
            ));
        }
        if !self.activate_sidecar(index) {
            return Err(Error::Invalid(
                "external subtitle could not be loaded".into(),
            ));
        }
        if self.subtitle_index.is_some() {
            self.change_subtitle(None)?;
        }
        Ok(())
    }
    /// Shows the external subtitle; the embedded track stops.
    pub fn show_sidecar(&mut self) -> Result<()> {
        if self.sidecar.is_none() {
            return Err(Error::Invalid("no subtitle file beside the video".into()));
        }
        if self.secondary_sidecar_index == Some(self.sidecar_index) {
            self.clear_secondary_sidecar();
        }
        self.sidecar_shown = true;
        if self.subtitle_index.is_some() {
            self.change_subtitle(None)?;
        }
        Ok(())
    }
    /// Loads and activates an external subtitle file dropped onto an already-open video.
    pub fn load_sidecar(&mut self, path: &std::path::Path) -> Result<()> {
        let mut track = crate::subtitle::load_sidecar(path)?;
        if track.cues.is_empty() {
            return Err(Error::Invalid("subtitle file has no cues".into()));
        }
        let prev_secondary = self
            .secondary_sidecar_index
            .and_then(|i| self.sidecar_paths.get(i).cloned());
        self.sidecar_paths.retain(|p| p != path);
        self.sidecar_paths.insert(0, path.to_owned());
        self.sidecar_index = 0;
        if let Some(prev) = prev_secondary {
            if prev == path {
                self.clear_secondary_sidecar();
            } else {
                self.secondary_sidecar_index = self.sidecar_paths.iter().position(|p| p == &prev);
            }
        }
        self.sidecar_version = self.sidecar_version.wrapping_add(1).max(1);
        track.version = self.sidecar_version;
        self.sidecar = Some(track);
        self.sidecar_shown = true;
        self.subtitles_visible = true;
        if self.subtitle_index.is_some() {
            self.change_subtitle(None)?;
        }
        Ok(())
    }
    // A rejected change must leave the command queue, video and clock intact.
    fn check_audio(&self, index: u32) -> Result<()> {
        if self.audio_index == Some(index) {
            return Ok(());
        }
        let info = self
            .demux
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Audio && s.index == index)
            .ok_or_else(|| Error::Invalid("audio stream index".into()))?;
        let &(_, trim, coding) = self
            .demux
            .audio_params
            .iter()
            .find(|v| v.0 == index)
            .ok_or_else(|| Error::Invalid("audio stream parameters".into()))?;
        AudioDecoder::with_coding(info, trim, false, coding).map(drop)
    }
    /// Plays the audio stream `index`, as `#` does when it reaches it. With the read-ahead
    /// worker it returns at once: the picture on screen holds until the new track lands
    /// (`take_jump`), and `audio_index` already names it.
    pub fn select_audio(&mut self, index: u32) -> Result<()> {
        self.check_audio(index)?;
        let time = self.track_change_time();
        self.command_async(Command::SelectAudio(index, time), time)?;
        self.audio_index = Some(index);
        Ok(())
    }
    /// Where a track change lands: the seek in flight's target, else the picture on screen,
    /// inside the file as the worker clamps a seek.
    fn track_change_time(&self) -> f64 {
        if self.preparing_fit_return() {
            return self.presentation_clock();
        }
        let now = self.seeking.unwrap_or_else(|| {
            let clock = self.audio.clock();
            if self.audio.paused()
                && let Some(frame) = &self.current
            {
                let pts = seconds(frame.pts(), self.time_base);
                // Keep an early-selected paused frame (within one frame step of the audio clock)
                // from jumping backwards by one frame, without jumping forward on sparse VFR clips.
                if pts.is_finite() && pts > clock && pts - clock <= 0.1 {
                    return pts;
                }
            }
            clock
        });
        now.max(0.0)
            .min(self.duration.map_or(f64::MAX, |d| d.as_secs_f64()))
    }
    fn has_primary_subtitle(&self) -> bool {
        self.subtitle_index.is_some() || self.sidecar_shown
    }
    /// Shows the subtitle stream `index`, or none, as `j` does when it reaches it; without
    /// waiting, as `select_audio`.
    pub fn select_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        self.check_subtitle(index)?;
        self.sidecar_shown = false;
        if index.is_none() && self.has_secondary_subtitle() {
            self.clear_secondary_subtitle()?;
        }
        if index.is_some() && self.secondary_subtitle_index == index {
            self.secondary_subtitle_index = None;
            self.secondary_subtitle_generation = self.secondary_subtitle_generation.wrapping_add(1);
            self.secondary_subtitle_epoch = self.secondary_subtitle_epoch.wrapping_add(1);
            if !self.secondary_cues.is_empty() {
                self.secondary_cues.clear();
                self.secondary_cues_epoch = self.secondary_cues_epoch.wrapping_add(1);
            }
        }
        self.change_subtitle(index)
    }
    /// True when any secondary subtitle (embedded or external sidecar) is active.
    pub fn has_secondary_subtitle(&self) -> bool {
        self.secondary_sidecar_index.is_some() && self.secondary_sidecar.is_some()
            || self.secondary_subtitle_index.is_some()
    }
    /// Index into [`Self::sidecar_paths`] when an external subtitle is shown as secondary.
    pub fn active_secondary_sidecar_index(&self) -> Option<usize> {
        self.secondary_sidecar_index
            .filter(|&i| i < self.sidecar_paths.len() && self.secondary_sidecar.is_some())
    }
    /// Selects embedded stream `index` as the secondary subtitle, or clears it with `None`.
    pub fn select_secondary_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        self.check_subtitle(index)?;
        if index.is_some() && !self.has_primary_subtitle() {
            return self.clear_secondary_subtitle();
        }
        self.clear_secondary_sidecar();
        let target = index.filter(|&i| self.sidecar_shown || Some(i) != self.subtitle_index);
        self.change_secondary_subtitle(target)
    }
    /// Loads and displays the external subtitle at `index` as the secondary subtitle.
    pub fn select_secondary_sidecar(&mut self, index: usize) -> Result<()> {
        if index >= self.sidecar_paths.len() {
            return Err(Error::Invalid(
                "external subtitle index out of range".into(),
            ));
        }
        if !self.has_primary_subtitle() {
            return self.clear_secondary_subtitle();
        }
        if self.sidecar_shown && self.sidecar_index == index {
            return self.clear_secondary_subtitle();
        }
        if !self.activate_secondary_sidecar(index) {
            return Err(Error::Invalid(
                "external subtitle could not be loaded".into(),
            ));
        }
        if self.secondary_subtitle_index.is_some() {
            self.change_secondary_subtitle(None)?;
        }
        Ok(())
    }
    /// Clears any active secondary subtitle (embedded or external sidecar).
    pub fn clear_secondary_subtitle(&mut self) -> Result<()> {
        self.clear_secondary_sidecar();
        if self.secondary_subtitle_index.is_some() {
            self.change_secondary_subtitle(None)?;
        }
        Ok(())
    }
    /// Cycles the secondary subtitle across all subtitle tracks except the active primary,
    /// wrapping back to `None`.
    pub fn cycle_secondary_subtitle(&mut self) -> Result<()> {
        self.fresh_tracks()?;
        if !self.has_primary_subtitle() {
            return self.clear_secondary_subtitle();
        }
        let primary_embedded = if self.sidecar_shown {
            None
        } else {
            self.subtitle_index
        };
        let primary_sidecar = self.active_sidecar_index();
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Choice {
            None,
            Embedded(u32),
            Sidecar(usize),
        }
        let mut choices = vec![Choice::None];
        for idx in self.stream_indices(StreamKind::Subtitle) {
            if Some(idx) != primary_embedded {
                choices.push(Choice::Embedded(idx));
            }
        }
        for i in 0..self.sidecar_paths.len() {
            if Some(i) != primary_sidecar {
                choices.push(Choice::Sidecar(i));
            }
        }
        if choices.len() <= 1 {
            return Ok(());
        }
        let current = if let Some(i) = self.active_secondary_sidecar_index() {
            Choice::Sidecar(i)
        } else if let Some(idx) = self.secondary_subtitle_index {
            Choice::Embedded(idx)
        } else {
            Choice::None
        };
        let start = choices
            .iter()
            .position(|&c| c == current)
            .map_or(0, |p| (p + 1) % choices.len());
        for offset in 0..choices.len() {
            match choices[(start + offset) % choices.len()] {
                Choice::None => return self.clear_secondary_subtitle(),
                Choice::Embedded(idx) => return self.select_secondary_subtitle(Some(idx)),
                Choice::Sidecar(i) => {
                    if self.select_secondary_sidecar(i).is_ok() {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
    fn change_secondary_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        self.check_subtitle(index)?;
        let time = self.track_change_time();
        if let Some(worker) = self.worker.as_ref()
            && self.seeking.is_none()
            && (index.is_none() || self.demux.supports_live_subtitle())
        {
            let sec_sub_gen = self.secondary_subtitle_generation.wrapping_add(1);
            worker
                .commands
                .as_ref()
                .unwrap()
                .send((
                    self.generation,
                    Command::SelectSecondarySubtitleLive(index, time, sec_sub_gen),
                ))
                .map_err(|_| disconnected())?;
            worker.wake();
            self.secondary_subtitle_generation = sec_sub_gen;
            self.secondary_subtitle_epoch = self.secondary_subtitle_epoch.wrapping_add(1);
            self.secondary_subtitle_index = index;
            if !self.secondary_cues.is_empty() {
                self.secondary_cues.clear();
                self.secondary_cues_epoch = self.secondary_cues_epoch.wrapping_add(1);
            }
            return Ok(());
        }
        if let Some(media) = &mut self.direct {
            if !media.switch_secondary_subtitle_live(index, time)? {
                media.choose_secondary_subtitle(index)?;
                media.seek(time)?;
            }
            let state = Snapshot::take(media);
            self.apply(state);
            self.secondary_subtitle_epoch = self.secondary_subtitle_epoch.wrapping_add(1);
            return Ok(());
        }
        self.command_async(Command::SelectSecondarySubtitle(index, time), time)?;
        self.secondary_subtitle_index = index;
        self.secondary_subtitle_epoch = self.secondary_subtitle_epoch.wrapping_add(1);
        if self.seeking.is_some() && !self.secondary_cues.is_empty() {
            self.secondary_cues.clear();
            self.secondary_cues_epoch = self.secondary_cues_epoch.wrapping_add(1);
        }
        Ok(())
    }
    fn check_subtitle(&self, index: Option<u32>) -> Result<()> {
        match index {
            Some(index)
                if !self
                    .stream_indices(StreamKind::Subtitle)
                    .any(|i| i == index) =>
            {
                Err(Error::Invalid("subtitle stream index".into()))
            }
            _ => Ok(()),
        }
    }
    fn change_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        self.check_subtitle(index)?;
        let time = self.track_change_time();
        if let Some(worker) = self.worker.as_ref()
            && self.seeking.is_none()
            && (index.is_none() || self.demux.supports_live_subtitle())
        {
            let sub_gen = self.subtitle_generation.wrapping_add(1);
            worker
                .commands
                .as_ref()
                .unwrap()
                .send((
                    self.generation,
                    Command::SelectSubtitleLive(index, time, sub_gen),
                ))
                .map_err(|_| disconnected())?;
            worker.wake();
            self.subtitle_generation = sub_gen;
            self.subtitle_epoch = self.subtitle_epoch.wrapping_add(1);
            self.subtitle_switching = true;
            self.subtitle_index = index;
            if !self.cues.is_empty() {
                self.cues.clear();
                self.cues_epoch = self.cues_epoch.wrapping_add(1);
            }
            return Ok(());
        }
        self.command_async(Command::SelectSubtitle(index, time), time)?;
        self.subtitle_index = index;
        if self.seeking.is_some() && !self.cues.is_empty() {
            // The old track's lines leave with it; the new track's arrive when it lands.
            self.cues.clear();
            self.cues_epoch = self.cues_epoch.wrapping_add(1);
        }
        Ok(())
    }
    pub fn subtitle_revision(&self) -> (u64, u64, bool, Option<u32>, bool) {
        (
            self.generation.wrapping_add(self.subtitle_epoch),
            // The embedded track decoding under the file beside the video changes nothing shown,
            // while dropping a new sidecar bumps `sidecar_version` so the scene rebuilds.
            if self.sidecar_shown {
                self.sidecar_version
            } else {
                self.cues_epoch
            },
            self.subtitles_visible,
            self.subtitle_index,
            self.sidecar_shown,
        )
    }
    pub fn rich_subtitles(&self) -> bool {
        if !self.subtitles_visible {
            return false;
        }
        if self.sidecar_shown {
            return self.sidecar.as_ref().is_some_and(|s| {
                matches!(
                    s.codec,
                    Codec::Ass | Codec::Pgs | Codec::VobSub | Codec::DvbSub | Codec::WebVtt
                )
            });
        }
        self.demux.streams.iter().any(|s| {
            Some(s.index) == self.subtitle_index
                && matches!(
                    s.codec,
                    Codec::Ass | Codec::Pgs | Codec::VobSub | Codec::DvbSub | Codec::WebVtt
                )
        })
    }
    /// Plain text on screen: an SRT sidecar, an SRT track, or a 3GPP/MP4 MovText track.
    pub fn plain_subtitles(&self) -> bool {
        self.subtitles_visible && matches!(self.subtitle_codec(), Some(Codec::Srt | Codec::MovText))
    }
    /// The codec of the subtitle track on screen; `None` without one.
    pub fn subtitle_codec(&self) -> Option<&Codec> {
        if self.sidecar_shown {
            return self.sidecar.as_ref().map(|s| &s.codec);
        }
        self.demux
            .streams
            .iter()
            .find(|s| Some(s.index) == self.subtitle_index)
            .map(|s| &s.codec)
    }
    /// ASS/WebVTT header for the active rich subtitle track (embedded or external sidecar).
    pub fn subtitle_header(&self) -> String {
        if self.sidecar_shown {
            return self
                .sidecar
                .as_ref()
                .map(|s| s.header.clone())
                .unwrap_or_default();
        }
        self.demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == self.subtitle_index)
            .map_or(String::new(), |s| {
                if s.codec == Codec::Ass {
                    String::from_utf8_lossy(&s.extradata).into_owned()
                } else if s.codec == Codec::WebVtt {
                    crate::subtitle_vtt::HEADER.to_owned()
                } else {
                    String::new()
                }
            })
    }
    /// Selected subtitle data, retaining rich ASS events for the compositor.
    pub fn subtitle_cues(&self) -> &[crate::subtitle::Cue] {
        if !self.subtitles_visible {
            &[]
        } else if self.sidecar_shown {
            self.sidecar.as_ref().map_or(&[], |s| s.cues.as_slice())
        } else {
            &self.cues
        }
    }
    pub fn subtitle(&self, time: f64) -> String {
        crate::subtitle::active(self.subtitle_cues(), time)
    }
    pub fn secondary_subtitle_revision(&self) -> (u64, u64, bool, Option<u32>, Option<usize>) {
        let sec_sidecar = self.active_secondary_sidecar_index();
        (
            self.generation.wrapping_add(self.secondary_subtitle_epoch),
            if sec_sidecar.is_some() {
                self.secondary_sidecar_version
            } else {
                self.secondary_cues_epoch
            },
            self.subtitles_visible,
            self.secondary_subtitle_index,
            sec_sidecar,
        )
    }
    pub fn secondary_subtitle_codec(&self) -> Option<&Codec> {
        if self.active_secondary_sidecar_index().is_some() {
            return self.secondary_sidecar.as_ref().map(|s| &s.codec);
        }
        self.demux
            .streams
            .iter()
            .find(|s| Some(s.index) == self.secondary_subtitle_index)
            .map(|s| &s.codec)
    }
    pub fn secondary_subtitle_header(&self) -> String {
        if self.active_secondary_sidecar_index().is_some() {
            return self
                .secondary_sidecar
                .as_ref()
                .map(|s| s.header.clone())
                .unwrap_or_default();
        }
        self.demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == self.secondary_subtitle_index)
            .map_or(String::new(), |s| {
                if s.codec == Codec::Ass {
                    String::from_utf8_lossy(&s.extradata).into_owned()
                } else if s.codec == Codec::WebVtt {
                    crate::subtitle_vtt::HEADER.to_owned()
                } else {
                    String::new()
                }
            })
    }
    pub fn secondary_subtitle_cues(&self) -> &[crate::subtitle::Cue] {
        if !self.subtitles_visible {
            &[]
        } else if self.active_secondary_sidecar_index().is_some() {
            self.secondary_sidecar
                .as_ref()
                .map_or(&[], |s| s.cues.as_slice())
        } else {
            &self.secondary_cues
        }
    }
    pub fn secondary_rich_subtitles(&self) -> bool {
        if !self.subtitles_visible {
            return false;
        }
        matches!(
            self.secondary_subtitle_codec(),
            Some(Codec::Ass | Codec::Pgs | Codec::VobSub | Codec::DvbSub | Codec::WebVtt)
        )
    }
    pub fn secondary_plain_subtitles(&self) -> bool {
        self.subtitles_visible
            && matches!(
                self.secondary_subtitle_codec(),
                Some(Codec::Srt | Codec::MovText)
            )
    }
}
/// A picture the window can show while the decoder keeps the original.
fn preview_of(frame: &Frame) -> Frame {
    match frame {
        Frame::Gpu(f) => Frame::Gpu(f.clone()),
        Frame::Cpu(f) => Frame::Cpu(
            VideoFrame::new(VideoFrameParts {
                pts: f.pts,
                width: f.width,
                height: f.height,
                format: f.format,
                color: f.color,
                planes: f
                    .planes
                    .iter()
                    .map(|p| Plane {
                        stride: p.stride,
                        data: p.data.clone(),
                    })
                    .collect(),
            })
            .with_metadata(f.metadata()),
        ),
    }
}
/// What a seek in flight put on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// Its first picture, before the target.
    Preview,
    /// Its target: the clock may run again.
    Landed,
}
fn disconnected() -> Error {
    Error::Invalid("media worker stopped".into())
}
fn execute(media: &mut Decoder, command: Command) -> Result<()> {
    match command {
        Command::Seek { time, .. } => media.seek(time),
        Command::Restore { position, .. } => media.restore(&position),
        Command::SelectAudio(index, time) => {
            media.choose_audio(index)?;
            media.seek(time)
        }
        Command::SelectSubtitle(index, time) => {
            media.choose_subtitle(index)?;
            media.seek(time)
        }
        Command::SelectSubtitleLive(index, time, _) => {
            if !media.switch_subtitle_live(index, time)? {
                media.choose_subtitle(index)?;
                media.seek(time)?;
            }
            Ok(())
        }
        Command::SelectSecondarySubtitle(index, time) => {
            media.choose_secondary_subtitle(index)?;
            media.seek(time)
        }
        Command::SelectSecondarySubtitleLive(index, time, _) => {
            if !media.switch_secondary_subtitle_live(index, time)? {
                media.choose_secondary_subtitle(index)?;
                media.seek(time)?;
            }
            Ok(())
        }
    }
}
/// Every command repositions: its tracks are chosen, then the seek to its target begins.
/// True when the first picture is worth a preview: a track change or synchronous seek stays off
/// previews, avoiding unnecessary 6-12 MB frame clones.
fn begin(media: &mut Decoder, command: Command) -> Result<(f64, bool)> {
    let (time, preview) = match command {
        Command::Seek { time, preview } => (time, preview),
        Command::Restore { position, preview } => {
            media.choose_saved_tracks(&position);
            (position.seconds, preview)
        }
        Command::SelectAudio(index, time) => {
            media.choose_audio(index)?;
            (time, false)
        }
        Command::SelectSubtitle(index, time) | Command::SelectSubtitleLive(index, time, _) => {
            media.choose_subtitle(index)?;
            (time, false)
        }
        Command::SelectSecondarySubtitle(index, time)
        | Command::SelectSecondarySubtitleLive(index, time, _) => {
            media.choose_secondary_subtitle(index)?;
            (time, false)
        }
    };
    Ok((media.seek_begin(time)?, preview))
}
fn decode(
    mut media: Decoder,
    mut generation: u64,
    commands: mpsc::Receiver<(u64, Command)>,
    frames: mpsc::SyncSender<ReadyFrame>,
    output: mpsc::Sender<Output>,
    rest: Arc<Rest>,
    cancel: Arc<std::sync::atomic::AtomicU64>,
) {
    media.cancel = Some(cancel.clone());
    let mut ended = false;
    let mut backpressure = false;
    let mut leading_audio_generation = None;
    let mut cues_version = None;
    let mut sec_cues_version = None;
    let mut reported_duration = media.duration();
    let mut sub_gen = 0u64;
    let mut sec_sub_gen = 0u64;
    let mut tracks = (
        media.audio_index,
        media.subtitle_index,
        media.secondary_subtitle_index,
    );
    let cue_slot: CueSlot = Arc::default();
    let sec_cue_slot: CueSlot = Arc::default();
    // The seek decoding toward its target, a slice per turn: (target, received, preview sent).
    let mut seeking: Option<(f64, std::time::Instant, bool)> = None;
    loop {
        if seeking.is_none() && !media.waiting_for_growth && (ended || backpressure) {
            // A wake since the last look at the queues is kept: this returns at once.
            rest.sleep(if media.audio.paused() {
                PAUSED_REST
            } else {
                REST
            });
        }
        let command = if media.waiting_for_growth && seeking.is_none() {
            match commands.recv_timeout(Duration::from_millis(100)) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match commands.try_recv() {
                Ok(c) => Some(c),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        };
        if let Some((next, command)) = command {
            if let Command::SelectSubtitleLive(index, time, next_sub_gen) = command {
                generation = next;
                sub_gen = next_sub_gen;
                media.cancel_epoch = cancel.load(std::sync::atomic::Ordering::Acquire);
                let live_time = media.audio.clock().max(time);
                if let Err(error) = media.switch_subtitle_live(index, live_time) {
                    let _ = output.send(Output::Error(error));
                    return;
                }
                let current_tracks = (
                    media.audio_index,
                    media.subtitle_index,
                    media.secondary_subtitle_index,
                );
                if current_tracks != tracks {
                    if output
                        .send(Output::Tracks(
                            generation,
                            sub_gen,
                            sec_sub_gen,
                            current_tracks.0,
                            current_tracks.1,
                            current_tracks.2,
                        ))
                        .is_err()
                    {
                        return;
                    }
                    tracks = current_tracks;
                }
                if cues_version != Some(media.cues_version) {
                    let update = (
                        generation,
                        sub_gen,
                        media.cues_version,
                        media.subtitle_cues.clone(),
                    );
                    let notify = {
                        let mut slot = cue_slot.lock().unwrap_or_else(|e| e.into_inner());
                        let notify = slot.is_none();
                        *slot = Some(update);
                        notify
                    };
                    if notify && output.send(Output::Cues(cue_slot.clone())).is_err() {
                        return;
                    }
                    cues_version = Some(media.cues_version);
                }
                if sec_cues_version != Some(media.secondary_cues_version) {
                    let update = (
                        generation,
                        sec_sub_gen,
                        media.secondary_cues_version,
                        media.secondary_subtitle_cues.clone(),
                    );
                    let notify = {
                        let mut slot = sec_cue_slot.lock().unwrap_or_else(|e| e.into_inner());
                        let notify = slot.is_none();
                        *slot = Some(update);
                        notify
                    };
                    if notify
                        && output
                            .send(Output::SecondaryCues(sec_cue_slot.clone()))
                            .is_err()
                    {
                        return;
                    }
                    sec_cues_version = Some(media.secondary_cues_version);
                }
                continue;
            }
            if let Command::SelectSecondarySubtitleLive(index, time, next_sec_sub_gen) = command {
                generation = next;
                sec_sub_gen = next_sec_sub_gen;
                media.cancel_epoch = cancel.load(std::sync::atomic::Ordering::Acquire);
                let live_time = media.audio.clock().max(time);
                if let Err(error) = media.switch_secondary_subtitle_live(index, live_time) {
                    let _ = output.send(Output::Error(error));
                    return;
                }
                let current_tracks = (
                    media.audio_index,
                    media.subtitle_index,
                    media.secondary_subtitle_index,
                );
                if current_tracks != tracks {
                    if output
                        .send(Output::Tracks(
                            generation,
                            sub_gen,
                            sec_sub_gen,
                            current_tracks.0,
                            current_tracks.1,
                            current_tracks.2,
                        ))
                        .is_err()
                    {
                        return;
                    }
                    tracks = current_tracks;
                }
                if sec_cues_version != Some(media.secondary_cues_version) {
                    let update = (
                        generation,
                        sec_sub_gen,
                        media.secondary_cues_version,
                        media.secondary_subtitle_cues.clone(),
                    );
                    let notify = {
                        let mut slot = sec_cue_slot.lock().unwrap_or_else(|e| e.into_inner());
                        let notify = slot.is_none();
                        *slot = Some(update);
                        notify
                    };
                    if notify
                        && output
                            .send(Output::SecondaryCues(sec_cue_slot.clone()))
                            .is_err()
                    {
                        return;
                    }
                    sec_cues_version = Some(media.secondary_cues_version);
                }
                continue;
            }
            // A newer command seeks too: it takes over the held clock.
            if let Some((_, received, _)) = seeking.take()
                && let Some(stats) = media.seek_stats.take()
            {
                eprintln!(
                    "{}",
                    stats.cancelled_line(received, std::time::Instant::now())
                );
            }
            generation = next;
            sub_gen = 0;
            sec_sub_gen = 0;
            media.cancel_epoch = cancel.load(std::sync::atomic::Ordering::Acquire);
            let received = std::time::Instant::now();
            ended = false;
            backpressure = false;
            match begin(&mut media, command) {
                // A track change sends no preview: it counts as already sent.
                Ok((time, preview)) => seeking = Some((time, received, !preview)),
                Err(error) => {
                    media.seek_end_held();
                    media.seek_stats = None;
                    if output.send(Output::Reply(generation, Err(error))).is_err() {
                        return;
                    }
                }
            }
            continue;
        }
        if let Some((time, received, previewed)) = &mut seeking {
            let step = media.seek_step(*time, SEEK_SLICE);
            if matches!(step, Ok(false)) {
                // Moved out, the landing picture would change: the window gets a copy.
                if !*previewed && let Some(frame) = media.current.as_ref() {
                    *previewed = true;
                    if output
                        .send(Output::Preview(generation, preview_of(frame)))
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            let received = *received;
            seeking = None;
            media.seek_end_held();
            let state = step.map(|_| Snapshot::take(&mut media));
            if let (Some(stats), true) = (media.seek_stats.take(), state.is_ok()) {
                eprintln!("{}", stats.line(received, std::time::Instant::now()));
            }
            cues_version = Some(media.cues_version);
            sec_cues_version = Some(media.secondary_cues_version);
            reported_duration = media.duration();
            tracks = (
                media.audio_index,
                media.subtitle_index,
                media.secondary_subtitle_index,
            );
            if output.send(Output::Reply(generation, state)).is_err() {
                return;
            }
            continue;
        }
        media.cancel_epoch = cancel.load(std::sync::atomic::Ordering::Acquire);
        if let Err(error) = media.fill_one(ended || backpressure) {
            let _ = output.send(Output::Error(error));
            return;
        }
        if media.file_grew {
            let current_duration = media.duration();
            if current_duration != reported_duration {
                reported_duration = current_duration;
                if output
                    .send(Output::Duration(generation, current_duration))
                    .is_err()
                {
                    return;
                }
            }
        }
        if media.leading_audio && leading_audio_generation != Some(generation) {
            let startup_picture = media.startup_video_probe.take().and_then(|path| {
                // A new command owns the clock and its own landing picture.
                if generation != 0 || media.current.is_some() {
                    return None;
                }
                if !media.pending.is_empty() {
                    return Some(StartupPicture::Queued);
                }
                video::startup_picture(
                    &path,
                    media.video_index,
                    media.video.as_ref().and_then(Video::cleanup_codec),
                    || cancel.load(std::sync::atomic::Ordering::Acquire) == media.cancel_epoch,
                )
                .map(StartupPicture::Probed)
            });
            if output
                .send(Output::LeadingAudio(generation, startup_picture))
                .is_err()
            {
                return;
            }
            leading_audio_generation = Some(generation);
        }
        let current_tracks = (
            media.audio_index,
            media.subtitle_index,
            media.secondary_subtitle_index,
        );
        if current_tracks != tracks {
            if output
                .send(Output::Tracks(
                    generation,
                    sub_gen,
                    sec_sub_gen,
                    current_tracks.0,
                    current_tracks.1,
                    current_tracks.2,
                ))
                .is_err()
            {
                return;
            }
            tracks = current_tracks;
        }
        if cues_version != Some(media.cues_version) {
            let update = (
                generation,
                sub_gen,
                media.cues_version,
                media.subtitle_cues.clone(),
            );
            let notify = {
                let mut slot = cue_slot.lock().unwrap_or_else(|e| e.into_inner());
                let notify = slot.is_none();
                *slot = Some(update);
                notify
            };
            if notify && output.send(Output::Cues(cue_slot.clone())).is_err() {
                return;
            }
            cues_version = Some(media.cues_version);
        }
        if sec_cues_version != Some(media.secondary_cues_version) {
            let update = (
                generation,
                sec_sub_gen,
                media.secondary_cues_version,
                media.secondary_subtitle_cues.clone(),
            );
            let notify = {
                let mut slot = sec_cue_slot.lock().unwrap_or_else(|e| e.into_inner());
                let notify = slot.is_none();
                *slot = Some(update);
                notify
            };
            if notify
                && output
                    .send(Output::SecondaryCues(sec_cue_slot.clone()))
                    .is_err()
            {
                return;
            }
            sec_cues_version = Some(media.secondary_cues_version);
        }
        if let Some(frame) = media.pending.pop_front() {
            match frames.try_send(ReadyFrame { generation, frame }) {
                Ok(()) => backpressure = false,
                Err(mpsc::TrySendError::Full(ReadyFrame { frame, .. })) => {
                    media.pending.push_front(frame);
                    backpressure = true;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return,
            }
        } else if media.eof && !ended {
            if output
                .send(Output::End(generation, media.duration()))
                .is_err()
            {
                return;
            }
            ended = true;
        } else if !media.eof {
            // Audio backpressure can return without a video frame. Keep commands
            // responsive without spinning while the output clock catches up.
            backpressure = true;
        }
    }
}

#[cfg(test)]
mod snap_tests {
    use super::snap;
    const KEYS: [f64; 6] = [0.0, 3.5, 7.0, 10.2, 12.0, 30.0];
    /// Keyframes of the 4:4:4 bench clip `target/h264-bench2/lh-444p10.mkv` (ffprobe
    /// `-skip_frame nokey`).
    const LH444_KEYS: [f64; 12] = [
        0.0, 3.17, 6.882, 12.804, 22.689, 24.107, 27.611, 33.116, 38.121, 44.127, 52.177, 59.393,
    ];
    #[test]
    fn forward_takes_the_first_keyframe_at_or_past_the_target() {
        assert_eq!(snap(&KEYS, 3.0, 8.0), Some(10.2));
        assert_eq!(snap(&KEYS, 6.0, 11.0), Some(12.0));
        assert_eq!(snap(&KEYS, 2.0, 7.0), Some(7.0));
        // Only 30.0 lies past 17, 13 s beyond a 5 s arrow's target: it is still taken.
        assert_eq!(snap(&KEYS, 12.0, 17.0), Some(30.0));
    }
    #[test]
    fn backward_takes_the_last_keyframe_at_or_before_the_target() {
        assert_eq!(snap(&KEYS, 11.0, 6.0), Some(3.5));
        assert_eq!(snap(&KEYS, 15.0, 10.0), Some(7.0));
        assert_eq!(snap(&KEYS, 0.3, -4.7), None);
    }
    #[test]
    fn repeated_back_arrows_keep_moving_back() {
        // Measured on a 4:4:4 cut: the keyframe nearest 48.4 was 52.18, 1.2 s behind the
        // playhead, so every back arrow landed on it again.
        let keys = [33.12, 38.12, 44.13, 52.18];
        assert_eq!(snap(&keys, 53.4, 48.4), Some(44.13));
        let mut at = 58.0;
        for _ in 0..3 {
            let next = snap(&keys, at, at - 5.0).unwrap_or(at - 5.0);
            assert!(next <= at - 5.0, "{at} -> {next}");
            at = next + 1.2;
        }
    }
    #[test]
    fn any_keyframe_that_way_is_taken_however_far() {
        assert_eq!(snap(&KEYS, 20.0, 25.0), Some(30.0));
        assert_eq!(snap(&KEYS, 18.0, 23.0), Some(30.0));
        assert_eq!(snap(&KEYS, 31.0, 36.0), None);
        assert_eq!(snap(&[], 5.0, 10.0), None);
        assert_eq!(snap(&KEYS, 5.0, 5.0), None);
    }
    #[test]
    fn arrows_on_the_444_bench_clip_snap_without_a_distance_limit() {
        let keys = LH444_KEYS;
        // Back from 23.90: the last keyframe at or before 18.90 is 12.804, 6.1 s short of it.
        assert_eq!(snap(&keys, 23.90, 18.90), Some(12.804));
        // Forward past the last keyframe stays an exact seek.
        let last = *keys.last().unwrap();
        assert_eq!(snap(&keys, last + 0.5, last + 5.5), None);
    }
}

#[cfg(test)]
mod scan_over_tests {
    use super::Playback;
    use std::{
        path::Path,
        time::{Duration, Instant},
    };
    fn open() -> Playback {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
        Playback::open(&path).unwrap()
    }
    #[test]
    fn a_scan_that_fails_or_never_starts_is_over_without_an_answer() {
        // A spawn that fails: over at once, no model.
        let mut playback = open();
        assert!(!playback.scan_over());
        playback.scan_started(Err(std::io::Error::other("no thread")));
        assert!(playback.scan_over());
        assert!(playback.grain_model().is_none());
        // A scan that ends with an error (a file it cannot read): over once polled, no model.
        let mut playback = open();
        let cache = std::env::temp_dir().join(format!("rpv-scan-over-{}", std::process::id()));
        playback.start_grain_scan(Path::new("/nonexistent/rpv-scan-over.mkv"), cache.clone());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !playback.scan_over() {
            assert!(playback.grain_model().is_none());
            assert!(Instant::now() < deadline, "the failed scan never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(playback.grain_model().is_none());
        // No scan at all (no cache directory): over from the start.
        let mut playback = open();
        playback.no_grain_scan();
        assert!(playback.scan_over());
        let _ = std::fs::remove_dir_all(cache);
    }
    #[test]
    fn restore_async_lands_on_saved_position_and_tracks_without_blocking() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
        let mut playback = Playback::open(&path).unwrap();
        playback.audio.pause(true);
        playback.start_buffering().unwrap();
        let saved = crate::controls::Position {
            path: path.clone(),
            seconds: 1.5,
            audio_idx: playback.audio_index.map_or(-1, |i| i as i32),
            sub_idx: -1,
            up_next: false,
        };
        playback.restore_async(&saved, true).unwrap();
        assert!(playback.seeking().is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut landed = false;
        while Instant::now() < deadline {
            playback.advance(1.5).unwrap();
            if playback.take_jump() == Some(super::Jump::Landed) {
                landed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(landed, "restore_async did not land before deadline");
        assert!(playback.seeking().is_none());
        let frame = playback.current.as_ref().expect("landed frame missing");
        let pts = crate::playback::seconds(frame.pts(), playback.time_base);
        assert!(
            (pts - 1.5).abs() < 0.25,
            "expected landed frame near 1.5s, got {pts:.3}s"
        );
    }
    #[test]
    fn paused_track_change_time_keeps_displayed_frame_pts() {
        let mut playback = open();
        playback.audio.pause(true);
        playback.advance(1.5).unwrap();
        let frame = playback.current.as_ref().expect("frame after advance");
        let frame_pts = crate::playback::seconds(frame.pts(), playback.time_base);
        // Simulate audio clock trailing the displayed frame while paused (as after a pause
        // midway through a video frame's display interval).
        let trailing = (frame_pts - 0.030).max(0.0);
        playback.audio.reset(trailing);
        playback.audio.pause(true);
        let target = playback.track_change_time();
        assert!(
            target + 1e-6 >= frame_pts,
            "paused track change jumped backwards from displayed frame {frame_pts:.3}s to {target:.3}s"
        );
        // When the displayed frame is far ahead of the clock (sparse VFR clip), stay at clock.
        playback.audio.reset(0.2);
        playback.audio.pause(true);
        let far_target = playback.track_change_time();
        assert!(
            (far_target - 0.2).abs() < 1e-6,
            "sparse VFR frame {frame_pts:.3}s must not pull track change away from clock 0.2s, got {far_target:.3}s"
        );
    }
    #[test]
    fn subtitle_revision_changes_on_clear_and_landed_cues() {
        let mut playback = open();
        let rev0 = playback.subtitle_revision();
        playback.cues.push(crate::subtitle::Cue {
            start: 0.0,
            end: 5.0,
            text: "old".into(),
            styled_text: None,
            ass: None,
            webvtt: None,
            bitmap: None,
        });
        playback.cues_epoch = playback.cues_epoch.wrapping_add(1);
        let rev1 = playback.subtitle_revision();
        assert_ne!(rev0, rev1);
        // Clearing cues on an async track switch bumps revision even if worker cues_version
        // stays identical until landing.
        playback.seeking = Some(1.0);
        playback.cues.clear();
        playback.cues_epoch = playback.cues_epoch.wrapping_add(1);
        let rev2 = playback.subtitle_revision();
        assert_ne!(rev1, rev2);
        // Landing with a snapshot that has cues again bumps revision even if cues_version matches.
        let snapshot = super::Snapshot {
            current: playback.current.take(),
            leading_audio: playback.leading_audio,
            duration: playback.duration,
            eof: playback.eof,
            audio_index: playback.audio_index,
            subtitle_index: playback.subtitle_index,
            cues: vec![crate::subtitle::Cue {
                start: 0.0,
                end: 5.0,
                text: "new".into(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: None,
            }],
            cues_version: playback.cues_version,
            secondary_subtitle_index: playback.secondary_subtitle_index,
            secondary_cues: playback.secondary_cues.clone(),
            secondary_cues_version: playback.secondary_cues_version,
        };
        playback.apply(snapshot);
        let rev3 = playback.subtitle_revision();
        assert_ne!(rev2, rev3);
    }

    #[test]
    fn live_subtitle_switch_keeps_buffered_video_and_avoids_seek() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subtitles.mkv");
        let mut playback = Playback::open(&path).unwrap();
        let sub_idx = playback
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == super::StreamKind::Subtitle)
            .map(|s| s.index)
            .expect("subtitle stream in fixture");
        assert!(playback.demux.supports_live_subtitle());
        playback.audio.pause(true);
        playback.select_subtitle(None).unwrap();
        playback.start_buffering().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while playback.pending.len() < 2 && std::time::Instant::now() < deadline {
            playback.advance(0.0).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !playback.pending.is_empty(),
            "expected buffered video frames"
        );
        let clock_before = playback.audio.clock();
        let gen_before = playback.generation;
        playback.select_subtitle(Some(sub_idx)).unwrap();
        assert!(playback.seeking().is_none(), "live enable must not seek");
        assert_eq!(playback.generation, gen_before);
        let cue_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while playback.cues.is_empty() && std::time::Instant::now() < cue_deadline {
            playback.advance(clock_before).unwrap();
            playback.poll_cues();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!playback.cues.is_empty(), "expected live subtitle cues");
        let queued_before_off = playback.pending.len();
        playback.select_subtitle(None).unwrap();
        assert!(playback.seeking().is_none(), "live disable must not seek");
        assert_eq!(playback.generation, gen_before);
        assert!(
            playback.cues.is_empty(),
            "live disable must clear cues at once"
        );
        assert_eq!(playback.pending.len(), queued_before_off);
        assert!((playback.audio.clock() - clock_before).abs() < 1e-6);
    }

    #[test]
    fn io_stall_guard_pauses_on_starvation_and_resumes_after_refill_or_eof() {
        let mut playback = open();
        let mut audio = crate::audio::Audio::new(true);
        audio.enable_test_buffer();
        // Enqueue 20 ms of audio (below the 40 ms stall threshold) so `had_audio` is true.
        audio.enqueue(
            &rpv_core::AudioFrame {
                pts: 0,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.25f32; 960 * 2],
            },
            0.0,
        );
        playback.audio = audio.control();
        playback.audio_index = Some(1);
        playback.eof = false;
        playback.seeking = None;
        playback.jump = None;
        playback.leading_audio = false;
        playback.pending.clear();
        playback.current = Some(crate::playback::Frame::Cpu(rpv_core::VideoFrame::new(
            rpv_core::VideoFrameParts {
                pts: 0,
                width: 16,
                height: 16,
                format: rpv_core::PixelFormat::Yuv420p,
                color: rpv_core::ColorInfo {
                    matrix: 1,
                    primaries: 1,
                    transfer: 1,
                    full_range: false,
                },
                planes: vec![],
            },
        )));

        playback.update_stall_state();
        assert!(playback.stalled());
        assert!(playback.audio.stalled());

        // Partial refill (150 ms audio + 1 video frame) must keep stalled (hysteresis).
        audio.enqueue(
            &rpv_core::AudioFrame {
                pts: 0,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.25f32; 7_200 * 2],
            },
            0.02,
        );
        let mk_frame = |pts| {
            crate::playback::Frame::Cpu(rpv_core::VideoFrame::new(rpv_core::VideoFrameParts {
                pts,
                width: 16,
                height: 16,
                format: rpv_core::PixelFormat::Yuv420p,
                color: rpv_core::ColorInfo {
                    matrix: 1,
                    primaries: 1,
                    transfer: 1,
                    full_range: false,
                },
                planes: vec![],
            }))
        };
        playback.pending.push_back(mk_frame(1));
        playback.update_stall_state();
        assert!(playback.stalled());

        // Full refill (>= 350 ms audio + >= 2 video frames) clears stall.
        audio.enqueue(
            &rpv_core::AudioFrame {
                pts: 0,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.25f32; 12_000 * 2],
            },
            0.17,
        );
        playback.pending.push_back(mk_frame(2));
        playback.update_stall_state();
        assert!(!playback.stalled());
        assert!(!playback.audio.stalled());

        // Reaching EOF immediately clears a stall.
        playback.stalled = true;
        playback.audio.set_stalled(true);
        playback.eof = true;
        playback.update_stall_state();
        assert!(!playback.stalled());
        assert!(!playback.audio.stalled());
    }

    #[test]
    fn dual_subtitle_cycle_skips_primary_clears_on_collision_and_hides_with_toggle() {
        let mut playback = open();
        let sub_ids: Vec<u32> = playback
            .stream_indices(rpv_core::StreamKind::Subtitle)
            .collect();
        if sub_ids.len() < 2 {
            // Fixture lacks 2 embedded subtitles: attach two synthetic streams to test invariants.
            for idx in [90u32, 91u32] {
                playback.demux.streams.push(rpv_core::StreamInfo {
                    index: idx,
                    kind: rpv_core::StreamKind::Subtitle,
                    codec: rpv_core::Codec::Srt,
                    language: Some(if idx == 90 {
                        "por".into()
                    } else {
                        "eng".into()
                    }),
                    title: None,
                    default: false,
                    forced: false,
                    extradata: vec![],
                    width: 0,
                    height: 0,
                    sample_rate: 0,
                    channels: 0,
                    time_base: rpv_core::Rational { num: 1, den: 1000 },
                });
            }
        }
        let ids: Vec<u32> = playback
            .stream_indices(rpv_core::StreamKind::Subtitle)
            .collect();
        assert!(ids.len() >= 2);
        let (a, b) = (ids[0], ids[1]);
        playback.worker = None;
        playback.subtitle_index = Some(a);
        playback.sidecar_shown = false;
        playback.secondary_subtitle_index = None;
        playback.subtitles_visible = true;

        playback.cycle_secondary_subtitle().unwrap();
        assert_eq!(playback.secondary_subtitle_index, Some(b));
        assert_ne!(playback.secondary_subtitle_index, playback.subtitle_index);

        // Selecting primary onto the active secondary clears secondary (same-track invariant).
        playback.select_subtitle(Some(b)).unwrap();
        assert_eq!(playback.subtitle_index, Some(b));
        assert_eq!(playback.secondary_subtitle_index, None);

        // Cycling when secondary is set wraps back to None.
        playback.secondary_subtitle_index = ids.last().copied().filter(|&x| x != b).or(Some(a));
        playback.cycle_secondary_subtitle().unwrap();
        assert_eq!(playback.secondary_subtitle_index, None);

        // `subtitles_visible = false` hides secondary cues and flags too.
        playback.secondary_subtitle_index = Some(a);
        playback.secondary_cues = vec![crate::subtitle::Cue {
            start: 0.0,
            end: 5.0,
            text: "hi".into(),
            styled_text: None,
            ass: None,
            webvtt: None,
            bitmap: None,
        }];
        playback.subtitles_visible = false;
        assert!(playback.secondary_subtitle_cues().is_empty());
        assert!(!playback.secondary_rich_subtitles());
        assert!(!playback.secondary_plain_subtitles());

        // Bug 10: secondary cannot activate without a primary subtitle, and clearing primary clears secondary.
        playback.subtitles_visible = true;
        playback.subtitle_index = None;
        playback.sidecar_shown = false;
        playback.secondary_subtitle_index = None;
        playback.cycle_secondary_subtitle().unwrap();
        assert_eq!(playback.secondary_subtitle_index, None);
        playback.select_secondary_subtitle(Some(a)).unwrap();
        assert_eq!(playback.secondary_subtitle_index, None);
        playback.subtitle_index = Some(a);
        playback.secondary_subtitle_index = Some(b);
        playback.select_subtitle(None).unwrap();
        assert_eq!(playback.subtitle_index, None);
        assert_eq!(playback.secondary_subtitle_index, None);
    }
}
