mod gpu;

use rpv::timing;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

struct Opts {
    hwdec: bool,
    image_quality: bool,
    image_deband: bool,
    hdr: bool,
    log_timing: Option<String>,
    duration: Option<Duration>,
    monitor: Option<String>,
    file: Option<std::path::PathBuf>,
    dump_frame: Option<std::path::PathBuf>,
    text_test: Option<String>,
    text_font: Option<std::path::PathBuf>,
    ui_test: Option<rpv::ui::Screen>,
}

fn parse_args() -> Result<Opts, String> {
    parse_args_from(std::env::args().skip(1))
}
fn parse_args_from(args: impl Iterator<Item = String>) -> Result<Opts, String> {
    let mut opts = Opts {
        hwdec: true,
        image_quality: false,
        image_deband: false,
        hdr: false,
        log_timing: None,
        duration: None,
        monitor: None,
        file: None,
        dump_frame: None,
        text_test: None,
        text_font: None,
        ui_test: None,
    };
    let mut test_pattern = false;
    let mut args = args;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--hdr" => {
                opts.hdr = true;
                opts.image_quality = true;
            }
            "--image-quality" => opts.image_quality = true,
            "--image-deband" => {
                opts.image_quality = true;
                opts.image_deband = true;
            }
            "--hwdec=auto" => opts.hwdec = true,
            "--hwdec=no" => opts.hwdec = false,
            "--hwdec" => {
                opts.hwdec = match args.next().as_deref() {
                    Some("auto") => true,
                    Some("no") => false,
                    _ => return Err("--hwdec requires auto or no".into()),
                }
            }
            "--text-test" => opts.text_test = Some(args.next().ok_or("missing text")?),
            "--text-font" => opts.text_font = Some(args.next().ok_or("missing font")?.into()),
            "--ui-test" => {
                opts.ui_test = Some(rpv::ui::Screen::from_arg(
                    &args.next().ok_or("--ui-test precisa do nome da tela")?,
                )?)
            }
            "--test-pattern" => test_pattern = true,
            "--dump-frame" => {
                opts.dump_frame = Some(args.next().ok_or("missing dump path")?.into())
            }
            "--log-timing" => {
                opts.log_timing = Some(args.next().ok_or("--log-timing precisa de um caminho")?)
            }
            "--monitor" => {
                opts.monitor = Some(
                    args.next()
                        .ok_or("--monitor precisa do nome da saída (ex.: DP-4)")?,
                )
            }
            "--duration" => {
                let s: f64 = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--duration precisa de segundos")?;
                if !s.is_finite() || s < 0.0 || s > 1e9 {
                    return Err("duração inválida".into());
                }
                opts.duration = Some(Duration::from_secs_f64(s));
            }
            other if other.starts_with('-') => return Err(format!("opção desconhecida: {other}")),
            path if opts.file.is_none() => opts.file = Some(path.into()),
            _ => return Err("only one input file is accepted".into()),
        }
    }
    if !test_pattern && opts.file.is_none() {
        return Err("uso: rpv --test-pattern [--monitor <saída>] [--log-timing <csv>] [--duration <segundos>]".into());
    }
    Ok(opts)
}

type SubtitleRevision = ((u64, u64, bool, Option<u32>), [u32; 2], [u32; 2]);

struct App {
    opts: Opts,
    #[cfg(unix)]
    hdr_observer: Option<rpv::hdr_wayland::Observer>,
    window: Option<Window>,
    gpu: Option<gpu::Gpu>,
    log: Option<BufWriter<File>>,
    started: Option<Instant>,
    bar_x: u32,
    playback: Option<rpv::playback::Playback>,
    paused: bool,
    preroll: bool,
    preroll_start_id: u64,
    selection_clock: rpv::selection::SelectionClock,
    text_renderer: rpv::overlay::OverlayThread,
    subtitle_worker: rpv::rich_subtitle::SubtitleWorker,
    subtitle_scene: Option<std::sync::Arc<rpv::rich_subtitle::Scene>>,
    subtitle_revision: Option<SubtitleRevision>,
    subtitle_attachments: std::sync::Arc<Vec<rpv_core::Attachment>>,
    subtitle_ready: bool,
    overlay: Option<std::sync::Arc<rpv::overlay::Overlay>>,
    overlay_key: String,
    ui_fonts: Option<rpv::ui::Fonts>,
    ui: rpv::ui::UiState,
    /// Where the interface on screen answers clicks.
    hits: Vec<rpv::ui::HitRect>,
    /// Name, episode total and chapters of the open file, read once per file.
    ui_file: Option<UiFile>,
    /// Touchpad scrolling not yet worth a volume step.
    wheel_pixels: f64,
    /// Frame rate of the pictures shown, for the information panel.
    rate: rpv::ui::data::RateMeter,
    last_picture: Option<u64>,
    error: Option<String>,
}

/// Touchpad pixels that count as one wheel notch.
const WHEEL_NOTCH_PX: f64 = 40.0;

/// What the interface shows of the open file that does not change while it plays.
struct UiFile {
    episode: rpv::ui::Episode,
    total: Option<u32>,
    chapters: Vec<rpv::ui::Chapter>,
    file_name: String,
    size: Option<u64>,
    container: Option<&'static str>,
}

impl UiFile {
    fn new(path: Option<&std::path::Path>, media: &rpv::playback::Playback) -> Self {
        let name = path
            .and_then(|p| p.file_name())
            .map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let episode = rpv::ui::episode::parse(&name);
        let total = episode.serie.as_deref().and_then(|serie| {
            let files = rpv::controls::siblings(path?).ok()?;
            rpv::ui::episode::total(serie, &files)
        });
        let chapters = media
            .demux
            .chapters()
            .iter()
            .map(|c| rpv::ui::Chapter {
                start: c.start.as_secs_f64(),
                name: c.name.clone(),
            })
            .collect();
        Self {
            episode,
            total,
            chapters,
            size: path
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len()),
            container: path.and_then(rpv::playback::container_name),
            file_name: name,
        }
    }
}

/// A key the player answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyAction {
    ClosePanel,
    Quit,
    Pause,
    /// Jump by these seconds.
    Seek(i32),
    CycleAudio,
    CycleSubtitle,
    ToggleSubtitles,
    Mute,
    /// Volume up or down by this many steps of 5.
    Volume(i32),
    Next,
    Prev,
    Fullscreen,
    Panel(rpv::ui::Panel),
}

/// mpv's keys for what the player does, plus `Tab` (tracks) and `i`/`I` (information). Esc
/// closes an open panel before it closes the player.
fn key_action(key: Key<&str>, panel_open: bool) -> Option<KeyAction> {
    use KeyAction::*;
    Some(match key {
        Key::Named(NamedKey::Escape) if panel_open => ClosePanel,
        Key::Named(NamedKey::Escape) | Key::Character("q") => Quit,
        Key::Named(NamedKey::Space) | Key::Character("p") => Pause,
        Key::Named(NamedKey::ArrowLeft) => Seek(-5),
        Key::Named(NamedKey::ArrowRight) => Seek(5),
        Key::Named(NamedKey::ArrowDown) => Seek(-60),
        Key::Named(NamedKey::ArrowUp) => Seek(60),
        Key::Character("#") => CycleAudio,
        Key::Character("j") => CycleSubtitle,
        Key::Character("v") => ToggleSubtitles,
        Key::Character("m") => Mute,
        Key::Character("9") => Volume(-1),
        Key::Character("0") => Volume(1),
        Key::Character(">") => Next,
        Key::Character("<") => Prev,
        Key::Character("f") => Fullscreen,
        Key::Named(NamedKey::Tab) => Panel(rpv::ui::Panel::Tracks),
        Key::Character("i" | "I") => Panel(rpv::ui::Panel::Info),
        _ => return None,
    })
}

impl App {
    fn fail(&mut self, el: &ActiveEventLoop, e: impl std::fmt::Display) {
        self.error = Some(e.to_string());
        el.exit();
    }

    fn save_position(&self) {
        if let (Some(path), Some(p)) = (&self.opts.file, &self.playback) {
            let position = rpv::controls::Position {
                path: path.clone(),
                seconds: p.audio.clock().max(0.0),
                audio_idx: p.audio_index.map_or(-1, |i| i as i32),
                sub_idx: p.subtitle_index.map_or(-1, |i| i as i32),
            };
            if let Err(e) = rpv::controls::save_position(
                &rpv::controls::state_path(),
                &position,
                p.duration().map(|d| d.as_secs_f64()),
            ) {
                eprintln!("rpv: salvando posição: {e}");
            }
        }
    }
    fn seek_by(&mut self, el: &ActiveEventLoop, delta: f64) {
        let Some(clock) = self.playback.as_ref().map(|p| p.audio.clock()) else {
            return;
        };
        self.seek_to(el, clock + delta);
    }
    fn seek_to(&mut self, el: &ActiveEventLoop, time: f64) {
        self.selection_clock.reset();
        if let Some(p) = &mut self.playback {
            let time = time.max(0.0);
            if let Err(e) = p.seek(time) {
                self.fail(el, e);
            } else {
                eprintln!("rpv: busca={time:.3}");
            }
        }
        if let Some(g) = &mut self.gpu {
            g.video_pts = None;
        }
    }
    fn toggle_pause(&mut self) {
        self.selection_clock.reset();
        self.paused = !self.paused;
        if let Some(media) = &mut self.playback {
            media.audio.pause(self.paused);
        }
        eprintln!("rpv: pausa={}", self.paused);
    }
    fn toggle_fullscreen(&self) {
        if let Some(w) = &self.window {
            w.set_fullscreen(if w.fullscreen().is_some() {
                None
            } else {
                Some(Fullscreen::Borderless(None))
            });
        }
    }
    /// A left click at `(x, y)`: the interface control there, if it is showing.
    fn click(&mut self, el: &ActiveEventLoop, x: f32, y: f32) {
        use rpv::ui::{Action, Panel};
        let Some(hit) = rpv::ui::layout::hit(&self.hits, x, y) else {
            return;
        };
        match hit.action {
            Action::Seek => {
                if let Some(d) = self.playback.as_ref().and_then(|p| p.duration()) {
                    self.seek_to(el, hit.fraction(x) * d.as_secs_f64());
                }
            }
            Action::Prev => self.adjacent(el, -1),
            Action::Next => self.adjacent(el, 1),
            Action::PlayPause => self.toggle_pause(),
            Action::Mute => {
                if let Some(p) = &mut self.playback {
                    p.audio.mute();
                }
            }
            Action::Volume => {
                if let Some(p) = &mut self.playback {
                    p.audio.set_volume(hit.fraction(x) as f32);
                }
            }
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Tracks => self.ui.toggle(Panel::Tracks),
            Action::Info => self.ui.toggle(Panel::Info),
            // The settings panel is drawn in U4; the state already follows the click.
            Action::Settings => self.ui.toggle(Panel::Settings),
            Action::Audio(index) => self.select_audio(el, index),
            Action::Subtitle(index) => self.select_subtitle(el, index),
            Action::ClosePanel => self.ui.panel = Panel::None,
            Action::Inside => {}
        }
    }
    /// Plays audio stream `index`, through the same media command as `#`.
    fn select_audio(&mut self, el: &ActiveEventLoop, index: u32) {
        let Some(p) = &mut self.playback else { return };
        if p.audio_index == Some(index) {
            return;
        }
        self.selection_clock.reset();
        if let Err(e) = p.select_audio(index) {
            return self.fail(el, e);
        }
        self.log_tracks();
    }
    /// Shows subtitle stream `index`, or none, through the same media command as `j`.
    fn select_subtitle(&mut self, el: &ActiveEventLoop, index: Option<u32>) {
        let Some(p) = &mut self.playback else { return };
        if p.subtitle_index == index && (p.subtitles_visible || index.is_none()) {
            return;
        }
        p.subtitles_visible = true;
        if p.subtitle_index != index
            && let Err(e) = p.select_subtitle(index)
        {
            return self.fail(el, e);
        }
        self.log_tracks();
    }
    /// The tracks now playing, for logs and proofs.
    fn log_tracks(&self) {
        if let Some(p) = &self.playback {
            let name = |index: Option<u32>| {
                index
                    .and_then(|i| p.demux.streams().iter().find(|s| s.index == i))
                    .map_or("nenhuma".to_owned(), |s| {
                        format!(
                            "{} ({})",
                            s.index,
                            [s.language.clone(), s.title.clone()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
            };
            let subtitle = p.subtitles_visible.then_some(p.subtitle_index).flatten();
            eprintln!(
                "rpv: faixas áudio={} legenda={}",
                name(p.audio_index),
                name(subtitle)
            );
        }
    }
    /// What a key does, and the quick notice it leaves on screen.
    fn key(&mut self, el: &ActiveEventLoop, action: KeyAction) {
        use rpv::ui::Notice;
        let notice = match action {
            KeyAction::ClosePanel => {
                self.ui.panel = rpv::ui::Panel::None;
                None
            }
            KeyAction::Quit => {
                el.exit();
                None
            }
            KeyAction::Pause => {
                self.toggle_pause();
                None
            }
            KeyAction::Seek(seconds) => {
                self.seek_by(el, f64::from(seconds));
                Some(Notice::Seek(seconds))
            }
            KeyAction::CycleAudio => {
                self.selection_clock.reset();
                if let Some(p) = &mut self.playback
                    && let Err(e) = p.cycle_audio()
                {
                    return self.fail(el, e);
                }
                self.log_tracks();
                Some(Notice::Audio)
            }
            KeyAction::CycleSubtitle => {
                if let Some(p) = &mut self.playback
                    && let Err(e) = p.cycle_subtitle()
                {
                    return self.fail(el, e);
                }
                self.log_tracks();
                Some(Notice::Subtitle)
            }
            KeyAction::ToggleSubtitles => {
                if let Some(p) = &mut self.playback {
                    p.subtitles_visible = !p.subtitles_visible;
                }
                self.log_tracks();
                Some(Notice::Subtitle)
            }
            KeyAction::Mute => {
                if let Some(p) = &mut self.playback {
                    p.audio.mute();
                }
                Some(Notice::Volume)
            }
            KeyAction::Volume(steps) => {
                if let Some(p) = &mut self.playback {
                    p.audio.volume(0.05 * steps as f32);
                }
                Some(Notice::Volume)
            }
            KeyAction::Next => {
                self.adjacent(el, 1);
                None
            }
            KeyAction::Prev => {
                self.adjacent(el, -1);
                None
            }
            KeyAction::Fullscreen => {
                self.toggle_fullscreen();
                None
            }
            KeyAction::Panel(panel) => {
                self.ui.toggle(panel);
                None
            }
        };
        if let Some(notice) = notice {
            self.ui.notify(notice, Instant::now());
        }
    }
    fn adjacent(&mut self, el: &ActiveEventLoop, delta: isize) {
        let Some(path) = &self.opts.file else {
            return;
        };
        let files = match rpv::controls::siblings(path) {
            Ok(f) => f,
            Err(e) => return self.fail(el, e),
        };
        let Some(index) = files.iter().position(|f| f == path) else {
            return;
        };
        let Some(next) = index
            .checked_add_signed(delta)
            .and_then(|i| files.get(i))
            .cloned()
        else {
            return;
        };
        self.save_position();
        match rpv::playback::Playback::open(&next) {
            Ok(mut p) => {
                if self.opts.hwdec
                    && let Some(ctx) = self.gpu.as_ref().and_then(|g| g.video_context())
                    && let Err(e) = p.use_device(ctx)
                {
                    return self.fail(el, e);
                }
                p.audio.pause(true);
                p.audio.reset(0.0);
                if let Err(e) = p.advance(0.0) {
                    return self.fail(el, e);
                }
                if let Ok(Some(saved)) =
                    rpv::controls::load_position(&rpv::controls::state_path(), &next)
                    && let Err(e) = p.restore(&saved)
                {
                    return self.fail(el, e);
                }
                self.text_renderer = rpv::overlay::OverlayThread::new(
                    p.demux.attachments(),
                    self.opts.text_font.as_deref(),
                );
                self.subtitle_worker = Default::default();
                self.subtitle_scene = None;
                self.subtitle_revision = None;
                self.subtitle_attachments = std::sync::Arc::new(p.demux.attachments().to_vec());
                self.overlay_key.clear();
                self.ui_file = None;
                self.rate = Default::default();
                self.last_picture = None;
                if let Err(e) = p.start_buffering() {
                    return self.fail(el, e);
                }
                if let Some(gpu) = &mut self.gpu
                    && let Err(e) = gpu.update_hdr(false, false, None, Default::default())
                {
                    return self.fail(el, e);
                }
                self.playback = Some(p);
                self.selection_clock.reset();
                self.opts.file = Some(next);
                self.paused = false;
                self.preroll = true;
                if let Some(g) = &mut self.gpu {
                    g.video_pts = None;
                    g.missed = Default::default();
                    self.preroll_start_id = g.present_id + 1;
                }
            }
            Err(e) => self.fail(el, e),
        }
    }
    fn frame(&mut self, el: &ActiveEventLoop) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let step = (gpu.extent().width / 240).max(1);
        let t0 = Instant::now();
        let mut decode_took = Duration::ZERO;
        let mut presentation_took = Duration::ZERO;
        self.started.get_or_insert_with(Instant::now);
        let drawn = if let Some(media) = self.playback.as_mut() {
            let target = gpu.presentation_target_ns();
            let clock = media.audio.clock();
            let position = clock
                + if self.paused || self.preroll {
                    0.0
                } else {
                    target.saturating_sub(rpv_core::clock::monotonic_ns()) as f64 / 1e9
                };
            let selection_position = if self.paused || self.preroll {
                self.selection_clock.reset();
                position
            } else {
                let before = self.selection_clock.reanchors();
                let phase = self.selection_clock.at(
                    gpu.present_id + 1,
                    (position * 1e9) as i64,
                    gpu.refresh_period_ns(),
                );
                if self.opts.log_timing.is_some() && self.selection_clock.reanchors() != before {
                    eprintln!(
                        "rpv: selection_reanchor seq={} count={}",
                        gpu.present_id + 1,
                        self.selection_clock.reanchors(),
                    );
                }
                phase as f64 / 1e9
            };
            if let Err(e) = media.advance(
                selection_position
                    + if self.paused || self.preroll {
                        0.0
                    } else {
                        gpu.refresh_period_ns() as f64 / 2e9
                    },
            ) {
                return self.fail(el, e);
            }
            decode_took = t0.elapsed();
            if let Some(frame) = &media.current {
                let (source_pts_us, subtitle_ms) =
                    frame_times(frame.pts(), media.time_base, position);
                gpu.stamp(
                    source_pts_us,
                    target,
                    (position * 1e9) as i64,
                    self.paused || self.preroll,
                );
                if self.last_picture != Some(frame.identity()) {
                    self.last_picture = Some(frame.identity());
                    self.rate
                        .picture(rpv::playback::seconds(frame.pts(), media.time_base));
                }
                let fixture = self
                    .opts
                    .ui_test
                    .and_then(|ui| ui.fixture((gpu.extent().width, gpu.extent().height)));
                let text = self.opts.text_test.clone().unwrap_or_else(|| {
                    if media.rich_subtitles() || fixture.is_some() {
                        String::new()
                    } else {
                        media.subtitle(position)
                    }
                });
                let now = Instant::now();
                let visible = self.ui.visible(now, self.paused);
                let screen = gpu.extent();
                let fullscreen = self
                    .window
                    .as_ref()
                    .is_some_and(|w| w.fullscreen().is_some());
                let ui_frame = if let Some((state, data, _)) = fixture.clone() {
                    Some(rpv::overlay::UiFrame { state, data })
                } else if visible || self.ui.notice_at(now).is_some() {
                    let file = self
                        .ui_file
                        .get_or_insert_with(|| UiFile::new(self.opts.file.as_deref(), media));
                    let facts = (self.ui.panel == rpv::ui::Panel::Info).then(|| {
                        media_facts(
                            file,
                            media,
                            frame,
                            self.rate.rate(),
                            rpv::ui::data::ScreenFacts {
                                width: screen.width,
                                height: screen.height,
                                refresh_hz: gpu
                                    .known_refresh_ns()
                                    .map(|ns| (1e11 / ns as f64).round() / 100.0),
                                hdr: gpu.output_hdr(),
                                missed: gpu.missed.count(),
                            },
                        )
                    });
                    Some(ui_frame(
                        &self.ui,
                        &self.hits,
                        file,
                        media,
                        facts.as_ref(),
                        position,
                        (screen.width, screen.height),
                        (now, self.paused),
                        fullscreen,
                    ))
                } else {
                    None
                };
                if let Some(window) = &self.window {
                    window.set_cursor_visible(visible && fixture.is_none());
                }
                if media.rich_subtitles() && self.opts.text_test.is_none() {
                    let revision = (
                        media.subtitle_revision(),
                        [screen.width, screen.height],
                        [frame.width(), frame.height()],
                    );
                    if self.subtitle_revision != Some(revision) {
                        let id = self
                            .subtitle_scene
                            .as_ref()
                            .map_or(1, |s| s.id.wrapping_add(1));
                        let header = media
                            .demux
                            .streams()
                            .iter()
                            .find(|s| Some(s.index) == media.subtitle_index)
                            .map_or(String::new(), |s| {
                                if s.codec == rpv_core::Codec::Ass {
                                    String::from_utf8_lossy(&s.extradata).into_owned()
                                } else if s.codec == rpv_core::Codec::WebVtt {
                                    rpv::subtitle_vtt::HEADER.to_owned()
                                } else {
                                    String::new()
                                }
                            });
                        self.subtitle_scene =
                            Some(std::sync::Arc::new(rpv::rich_subtitle::Scene {
                                id,
                                generation: revision.0.0,
                                header,
                                attachments: self.subtitle_attachments.clone(),
                                cues: media.subtitle_cues().to_vec(),
                                screen: revision.1,
                                video: revision.2,
                            }));
                        self.subtitle_revision = Some(revision);
                    }
                    let ready = self.subtitle_worker.request(
                        self.subtitle_scene.as_ref().unwrap().clone(),
                        subtitle_ms,
                        (gpu.refresh_period_ns() / 1_000_000).max(1) as i64,
                    );
                    self.subtitle_ready = ready.is_some();
                    gpu.set_subtitles(ready.unwrap_or_default());
                } else {
                    self.subtitle_ready = true;
                    gpu.set_subtitles(Default::default());
                }
                // Everything the overlay draws; the interface parts are already quantized (1 px,
                // a quarter second), so an unchanged picture is never packed again.
                let key = format!(
                    "{}x{}:{text}:{:?}",
                    screen.width,
                    screen.height,
                    ui_frame.as_ref().map(|f| (
                        f.state.hover,
                        f.state.panel,
                        f.state.notice.map(|n| n.0),
                        f.state.visible_until.is_some(),
                        &f.data
                    ))
                );
                let video_height = (frame.height() as f64
                    * (screen.width as f64 / frame.width() as f64)
                        .min(screen.height as f64 / frame.height() as f64))
                .round() as u32;
                if let Some(ui) = self.opts.ui_test.filter(|_| fixture.is_none()) {
                    // The test card replaces the subtitle and the interface, for captures.
                    let key = format!("ui:{}x{}:{ui:?}", screen.width, screen.height);
                    if key != self.overlay_key {
                        let fonts = self.ui_fonts.get_or_insert_with(|| {
                            rpv::ui::Fonts::new(self.opts.text_font.as_deref())
                        });
                        self.overlay = match rpv::ui::render(ui, screen.width, screen.height, fonts)
                        {
                            Ok(words) => Some(std::sync::Arc::new(rpv::overlay::Overlay {
                                words,
                                hits: Vec::new(),
                            })),
                            Err(e) => {
                                eprintln!("rpv: interface: {e}");
                                None
                            }
                        };
                        self.overlay_key = key;
                        gpu.overlay_changed();
                    }
                } else if key != self.overlay_key {
                    if text.is_empty() && ui_frame.is_none() {
                        self.overlay = None;
                        self.hits.clear();
                        self.overlay_key = key.clone();
                        gpu.overlay_changed();
                    } else if let Some(result) = self.text_renderer.request(
                        &key,
                        &text,
                        screen.width,
                        screen.height,
                        video_height,
                        ui_frame.as_ref(),
                    ) {
                        self.overlay = match result {
                            Ok(overlay) => Some(overlay),
                            Err(e) => {
                                eprintln!("rpv: legenda: {e}");
                                None
                            }
                        };
                        self.hits = self.overlay.as_ref().map_or(Vec::new(), |o| o.hits.clone());
                        self.overlay_key = key.clone();
                        gpu.overlay_changed();
                    }
                }
                if ui_frame.is_none() && !media.rich_subtitles() {
                    let future = media.subtitle(position + 0.25);
                    if !future.is_empty() && future != text {
                        let key = format!(
                            "{}x{}:{:?}:{future}",
                            screen.width, screen.height, None::<u32>
                        );
                        let _ = self.text_renderer.request(
                            &key,
                            &future,
                            screen.width,
                            screen.height,
                            video_height,
                            None,
                        );
                    }
                }
                // Warm the graphics path while the media clock is still stopped.
                let warmup = [1u32, 1, 0, 0, 1, 1, 0, 0, 0, 1];
                let presentation_start = Instant::now();
                let hdr_result = if self.opts.hdr {
                    let hdr_output = {
                        #[cfg(unix)]
                        {
                            use winit::platform::wayland::MonitorHandleExtWayland;
                            self.window
                                .as_ref()
                                .and_then(|w| w.current_monitor())
                                .and_then(|m| {
                                    self.hdr_observer
                                        .as_ref()
                                        .and_then(|o| o.output(m.native_id()))
                                })
                        }
                        #[cfg(not(unix))]
                        {
                            None
                        }
                    };
                    let metadata = frame.metadata().resolve(frame_bits(frame)).metadata;
                    let source = rpv::hdr_output::Source {
                        transfer: metadata.color.value.transfer,
                        max_cll: metadata.light.and_then(|l| l.value.max_cll).map(u32::from),
                        max_fall: metadata.light.and_then(|l| l.value.max_fall).map(u32::from),
                    };
                    gpu.update_hdr(
                        true,
                        self.window
                            .as_ref()
                            .is_some_and(|w| w.fullscreen().is_some()),
                        hdr_output,
                        source,
                    )
                } else {
                    Ok(())
                };
                let result = hdr_result.and_then(|()| {
                    gpu.draw_video(
                        frame,
                        self.overlay
                            .as_deref()
                            .map(|o| o.words.as_slice())
                            .or_else(|| self.preroll.then_some(warmup.as_slice())),
                    )
                });
                presentation_took = presentation_start.elapsed();
                result
            } else {
                gpu.draw_test_pattern(self.bar_x)
            }
        } else {
            gpu.draw_test_pattern(self.bar_x)
        };
        if let Some(path) = self.opts.dump_frame.take()
            && let Err(e) = gpu.dump_video(&path)
        {
            return self.fail(el, e);
        }
        let took = t0.elapsed();
        if self.opts.log_timing.is_some() && took > Duration::from_millis(50) {
            // Separate media work from presentation before attributing a stall to the driver.
            eprintln!(
                "rpv: quadro {} levou {:.1} ms (media {:.1}, presentation {:.1}, other {:.1})",
                gpu.present_id,
                took.as_secs_f64() * 1e3,
                decode_took.as_secs_f64() * 1e3,
                presentation_took.as_secs_f64() * 1e3,
                took.saturating_sub(decode_took + presentation_took)
                    .as_secs_f64()
                    * 1e3
            );
        }
        match drawn {
            Ok(rows) => {
                if self.preroll
                    && self.subtitle_ready
                    && rows.iter().any(|r| r.seq >= self.preroll_start_id)
                {
                    self.preroll = false;
                    if let Some(media) = &mut self.playback {
                        if self.paused {
                            media.audio.pause(true);
                        } else {
                            // Frames queued during preroll still show the first image; FIFO shows them one
                            // refresh apart after the last reported present.
                            let until = rows
                                .iter()
                                .filter(|r| r.actual_ns > 0)
                                .max_by_key(|r| r.seq)
                                .map_or(0, |r| {
                                    let queued = gpu.present_id.saturating_sub(r.seq);
                                    (r.actual_ns + queued * gpu.refresh_period_ns())
                                        .saturating_sub(rpv_core::clock::monotonic_ns())
                                });
                            media.audio.resume_after(until as f64 / 1e9);
                        }
                    }
                }
                if let Some(log) = self.log.as_mut() {
                    for r in rows {
                        if let Err(e) = r.write(log) {
                            return self.fail(el, format!("gravando o log de tempo: {e}"));
                        }
                    }
                }
            }
            Err(e) => return self.fail(el, e),
        }
        self.bar_x = self.bar_x.wrapping_add(step);
        if self.playback.as_ref().is_some_and(|p| {
            p.eof
                && p.duration()
                    .is_some_and(|d| p.audio.clock() >= d.as_secs_f64())
        }) {
            el.exit();
        }
        let started = *self.started.get_or_insert_with(Instant::now);
        if self.opts.duration.is_some_and(|d| started.elapsed() >= d) {
            el.exit();
        }
    }
}

/// Bit depth of a decoded picture.
fn frame_bits(frame: &rpv::playback::Frame) -> u8 {
    match frame {
        rpv::playback::Frame::Cpu(f) => f.format.bit_depth(),
        rpv::playback::Frame::Gpu(f) => {
            if f.format == ash::vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 {
                10
            } else {
                8
            }
        }
    }
}

/// What the information panel says about the file, the picture on screen and the output.
fn media_facts(
    file: &UiFile,
    media: &rpv::playback::Playback,
    frame: &rpv::playback::Frame,
    frame_rate: Option<f64>,
    screen: rpv::ui::data::ScreenFacts,
) -> rpv::ui::data::MediaFacts {
    use rpv::ui::data::{AudioFacts, MediaFacts, VideoFacts, codec_name, color_text, video_codec};
    let streams = media.demux.streams();
    let stream = |index: Option<u32>| index.and_then(|i| streams.iter().find(|s| s.index == i));
    let video = stream(Some(media.video_index)).map(|s| {
        let bits = frame_bits(frame);
        let color = frame.metadata().resolve(bits).metadata.color.value;
        VideoFacts {
            codec: video_codec(s),
            width: frame.width(),
            height: frame.height(),
            frame_rate,
            bits: Some(bits),
            color: color_text(color.primaries, color.transfer),
            hardware: Some(matches!(frame, rpv::playback::Frame::Gpu(_))),
        }
    });
    let audio = stream(media.audio_index).map(|s| AudioFacts {
        codec: codec_name(&s.codec),
        channels: s.channels,
        sample_rate: s.sample_rate,
    });
    let subtitle = media
        .subtitles_visible
        .then(|| stream(media.subtitle_index))
        .flatten()
        .map(|s| codec_name(&s.codec));
    MediaFacts {
        file_name: file.file_name.clone(),
        container: file.container.map(str::to_owned),
        size_bytes: file.size,
        duration: media.duration().map(|d| d.as_secs_f64()),
        video,
        audio,
        subtitle,
        has_subtitles: streams
            .iter()
            .any(|s| s.kind == rpv_core::StreamKind::Subtitle),
        screen: Some(screen),
    }
}

/// The interface over the playing file at `position`. `hits` are the click areas on screen,
/// which snap the cursor over a panel entry to that entry.
#[allow(clippy::too_many_arguments)]
fn ui_frame(
    state: &rpv::ui::UiState,
    hits: &[rpv::ui::HitRect],
    file: &UiFile,
    media: &rpv::playback::Playback,
    facts: Option<&rpv::ui::data::MediaFacts>,
    position: f64,
    screen: (u32, u32),
    (now, paused): (Instant, bool),
    fullscreen: bool,
) -> rpv::overlay::UiFrame {
    use rpv::ui::Action;
    let duration = media.duration().map(|d| d.as_secs_f64());
    let streams = media.demux.streams();
    let track = |index: Option<u32>| {
        index
            .and_then(|i| streams.iter().find(|s| s.index == i))
            .map(|s| (&s.language, &s.title))
    };
    let shown_subtitle = media
        .subtitles_visible
        .then_some(media.subtitle_index)
        .flatten();
    let subtitle = track(shown_subtitle);
    let (volume, muted) = media.audio.level();
    // The line moves in steps of a pixel and a quarter second, the clock in whole seconds:
    // the larger of the two never shows a second early nor moves the line between steps.
    let seconds = position.max(0.0).floor();
    let position = match duration {
        Some(d) => (bar_progress(position, Some(d), screen.0) * d).max(seconds.min(d)),
        None => seconds,
    };
    // Only the cursor over the line or over a panel entry changes the picture: keep the
    // line's column, or the entry's center.
    let hover = state.hover.and_then(|at| {
        if rpv::ui::layout::over_progress(screen, at) {
            return Some((at.0.floor() + 0.5, screen.1 as f32 - 1.0));
        }
        let hit = rpv::ui::layout::hit(hits, at.0, at.1)?;
        matches!(hit.action, Action::Audio(_) | Action::Subtitle(_)).then(|| {
            let r = hit.rect;
            (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
        })
    });
    rpv::overlay::UiFrame {
        state: rpv::ui::UiState {
            visible_until: state.visible_until.filter(|t| now < *t),
            hover,
            panel: state.panel,
            notice: state.notice.filter(|(_, until)| now < *until),
            next: None,
        },
        data: rpv::ui::UiData {
            episode: file.episode.clone(),
            total: file.total,
            position,
            duration,
            chapters: file.chapters.clone(),
            tracks: rpv::ui::data::tracks_text(track(media.audio_index), subtitle),
            volume: (volume * 100.0).round() as u8,
            muted,
            paused,
            clock: rpv::ui::ClockTime::now(),
            fullscreen,
            audio: rpv::ui::data::track_items(
                streams,
                rpv_core::StreamKind::Audio,
                media.audio_index,
            ),
            subtitles: rpv::ui::data::track_items(
                streams,
                rpv_core::StreamKind::Subtitle,
                shown_subtitle,
            ),
            info: facts.map_or(Vec::new(), rpv::ui::data::info_rows),
        },
    }
}

/// Time-bar fill, in steps of at least one pixel and a quarter second. Each step is a new
/// overlay request; on a short file (a song clip) per-pixel steps change faster than the
/// overlay worker answers, and the bar would never appear.
fn bar_progress(position: f64, duration: Option<f64>, width: u32) -> f64 {
    let Some(duration) = duration.filter(|d| *d > 0.0) else {
        return 0.0;
    };
    let steps = f64::from(width.max(1))
        .min((duration * 4.0).ceil())
        .max(1.0);
    ((position / duration).clamp(0.0, 1.0) * steps).floor() / steps
}

fn frame_times(pts: i64, time_base: rpv_core::Rational, position: f64) -> (i64, i64) {
    let source_us = (rpv::playback::seconds(pts, time_base) * 1e6).round() as i64;
    // An early-selected video frame may lead audio by half a refresh. Once
    // audio catches up, keep cues moving through VFR holds/stills/video EOF.
    (
        source_us,
        source_us
            .div_euclid(1000)
            .max((position * 1000.0).floor() as i64),
    )
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let monitor = match &self.opts.monitor {
            None => None,
            Some(want) => match el
                .available_monitors()
                .find(|m| m.name().is_some_and(|n| n.contains(want.as_str())))
            {
                Some(m) => Some(m),
                None => {
                    let names: Vec<String> =
                        el.available_monitors().filter_map(|m| m.name()).collect();
                    return self.fail(
                        el,
                        format!(
                            "monitor \"{want}\" não encontrado; disponíveis: {}",
                            names.join(", ")
                        ),
                    );
                }
            },
        };
        let attrs = Window::default_attributes()
            .with_title("rpv")
            .with_fullscreen(Some(Fullscreen::Borderless(monitor)));
        // Window class / app id "rpv", so compositor rules can target the player (sets X11 WM_CLASS too).
        // On Windows this is a documented no-op: Win32 uses winit's default window class and has
        // no per-window application id.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs =
            winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, "rpv", "rpv");
        let window = match el.create_window(attrs) {
            Ok(w) => w,
            Err(e) => return self.fail(el, e),
        };
        window.set_cursor_visible(false);
        match gpu::Gpu::new(
            &window,
            self.opts.log_timing.is_some(),
            self.opts.image_quality,
            self.opts.image_deband,
        ) {
            Ok(g) => {
                eprintln!("rpv: tempo de apresentação via {}", g.mode);
                self.gpu = Some(g);
                if let Some(media) = &mut self.playback {
                    if self.opts.hwdec
                        && let Some(ctx) = self.gpu.as_ref().and_then(|g| g.video_context())
                        && let Err(e) = media.use_device(ctx)
                    {
                        return self.fail(el, e);
                    }
                    media.audio.pause(true);
                    media.audio.reset(0.0);
                    if let Err(e) = media.advance(0.0) {
                        return self.fail(el, e);
                    }
                    let fixture = self.opts.ui_test.and_then(|ui| ui.fixture((1, 1)));
                    let resume = self
                        .opts
                        .file
                        .as_deref()
                        .filter(|_| fixture.is_none())
                        .map(|path| {
                            rpv::controls::load_position(&rpv::controls::state_path(), path)
                        })
                        .transpose();
                    if let Some((_, _, instant)) = fixture {
                        // A mockup screen: its background frame, still, without subtitles.
                        if let Err(e) = media.seek(instant) {
                            return self.fail(el, e);
                        }
                        media.subtitles_visible = false;
                        self.paused = true;
                    }
                    match resume {
                        Ok(Some(Some(position))) => {
                            if let Err(e) = media.restore(&position) {
                                return self.fail(el, e);
                            }
                            eprintln!("rpv: retomada={:.3}", position.seconds);
                        }
                        Err(e) => eprintln!("rpv: posição anterior indisponível: {e}"),
                        _ => (),
                    }
                    if let Err(e) = media.start_buffering() {
                        return self.fail(el, e);
                    }
                    // Start the media clock only after presentation has actually begun.
                }
            }
            Err(e) => return self.fail(el, e),
        }
        self.window = Some(window);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::CursorMoved { position, .. } => {
                self.ui
                    .moved((position.x as f32, position.y as f32), Instant::now());
                if let Some(w) = &self.window {
                    w.set_cursor_visible(true);
                }
            }
            WindowEvent::CursorLeft { .. } => self.ui.hover = None,
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                if self.ui.visible(now, self.paused)
                    && let Some((x, y)) = self.ui.hover
                {
                    self.ui.moved((x, y), now);
                    self.click(el, x, y);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // A wheel notch is one step of 5; touchpads add up pixels to the same notch.
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y.round() as i32,
                    MouseScrollDelta::PixelDelta(p) => {
                        self.wheel_pixels += p.y;
                        let steps = (self.wheel_pixels / WHEEL_NOTCH_PX).trunc();
                        self.wheel_pixels -= steps * WHEEL_NOTCH_PX;
                        steps as i32
                    }
                };
                if steps != 0
                    && let Some(p) = &mut self.playback
                {
                    p.audio.volume(0.05 * steps as f32);
                    if let Some(at) = self.ui.hover {
                        self.ui.moved(at, Instant::now());
                    }
                }
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some(Err(e)) = self
                    .gpu
                    .as_mut()
                    .map(|g| g.resize(size.width, size.height, self.opts.log_timing.is_some()))
                {
                    self.fail(el, e);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let Some(action) = key_action(
                    event.logical_key.as_ref(),
                    self.ui.panel != rpv::ui::Panel::None,
                ) {
                    self.key(el, action);
                }
            }
            WindowEvent::RedrawRequested => self.frame(el),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}

fn main() -> ExitCode {
    let mut opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(path) = &opts.file {
        match path.canonicalize() {
            Ok(path) => opts.file = Some(path),
            Err(e) => {
                eprintln!("rpv: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let log = match opts.log_timing.as_deref().map(File::create).transpose() {
        Ok(f) => f.map(BufWriter::new),
        Err(e) => {
            eprintln!("rpv: criando o log de tempo: {e}");
            return ExitCode::from(2);
        }
    };
    let playback = match opts
        .file
        .as_deref()
        .map(rpv::playback::Playback::open)
        .transpose()
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut app = App {
        text_renderer: rpv::overlay::OverlayThread::new(
            playback.as_ref().map_or(&[], |p| p.demux.attachments()),
            opts.text_font.as_deref(),
        ),
        subtitle_worker: Default::default(),
        subtitle_scene: None,
        subtitle_revision: None,
        subtitle_attachments: std::sync::Arc::new(
            playback
                .as_ref()
                .map_or(vec![], |p| p.demux.attachments().to_vec()),
        ),
        subtitle_ready: false,
        overlay: None,
        overlay_key: String::new(),
        ui_fonts: None,
        ui: Default::default(),
        hits: Vec::new(),
        ui_file: None,
        wheel_pixels: 0.0,
        rate: Default::default(),
        last_picture: None,
        paused: false,
        preroll: playback.is_some(),
        preroll_start_id: 1,
        selection_clock: Default::default(),
        playback,
        #[cfg(unix)]
        hdr_observer: opts.hdr.then(rpv::hdr_wayland::Observer::start),
        opts,
        window: None,
        gpu: None,
        log,
        started: None,
        bar_x: 0,
        error: None,
    };
    if let Some(log) = app.log.as_mut()
        && let Err(e) = writeln!(log, "{}", timing::HEADER)
    {
        eprintln!("rpv: gravando o log de tempo: {e}");
        return ExitCode::from(2);
    }
    let result = EventLoop::new()
        .map_err(|e| e.to_string())
        .and_then(|el| el.run_app(&mut app).map_err(|e| e.to_string()));
    if app.opts.ui_test.is_none() {
        app.save_position();
    }
    if app.opts.log_timing.is_some() {
        eprintln!(
            "rpv: selection_reanchors={}",
            app.selection_clock.reanchors()
        );
    }
    if let Some(gpu) = &app.gpu {
        if app.opts.log_timing.is_some() {
            let (frames, images) = gpu.subtitle_degradation();
            eprintln!("rpv: subtitle degraded_frames={frames} dropped_images={images}");
        }
        if app.opts.log_timing.is_some() {
            let (packs, total, max) = app.text_renderer.times.read();
            let u = gpu.osd_uploads;
            let ms = |ns: f64| ns / 1e6;
            eprintln!(
                "rpv: overlay packs={packs} pack_ms_mean={:.3} pack_ms_max={:.3} uploads={} upload_bytes={} upload_ms_mean={:.3} upload_ms_max={:.3}",
                ms(total as f64 / packs.max(1) as f64),
                ms(max as f64),
                u.count,
                u.bytes,
                ms(u.total.as_nanos() as f64 / u.count.max(1) as f64),
                ms(u.max.as_nanos() as f64),
            );
        }
        eprintln!("rpv: video uploaded_bytes={}", gpu.uploaded_bytes);
        eprintln!(
            "rpv: subtitle uploaded_bytes={}",
            gpu.subtitle_uploaded_bytes()
        );
    }
    if let Some(gpu) = &mut app.gpu
        && let Err(e) = gpu.update_hdr(false, false, None, Default::default())
    {
        app.error
            .get_or_insert_with(|| format!("HDR restoration failed: {e}"));
    }
    app.gpu = None; // drain the GPU before the window goes away
    let flushed = app.log.as_mut().map_or(Ok(()), |l| l.flush());
    match (result, app.error, flushed) {
        (Err(e), _, _) | (_, Some(e), _) => {
            eprintln!("rpv: {e}");
            ExitCode::FAILURE
        }
        (_, _, Err(e)) => {
            eprintln!("rpv: gravando o log de tempo: {e}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod subtitle_clock_tests {
    use super::*;
    #[test]
    fn hdr_is_explicit_and_implies_the_float_pipeline_without_enabling_deband() {
        let opts =
            parse_args_from(["--hdr".to_owned(), "movie.mkv".to_owned()].into_iter()).unwrap();
        assert!(opts.hdr && opts.image_quality && !opts.image_deband);
        assert!(
            !parse_args_from(["movie.mkv".to_owned()].into_iter())
                .unwrap()
                .hdr
        );
    }
    #[test]
    fn image_options_default_to_compatibility_and_deband_is_explicit() {
        let opts = parse_args_from(["--test-pattern"].into_iter().map(str::to_owned)).unwrap();
        assert!(!opts.image_quality && !opts.image_deband);
        let opts = parse_args_from(
            ["--test-pattern", "--image-deband"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(opts.image_quality && opts.image_deband);
        let opts = parse_args_from(
            ["--test-pattern", "--image-quality"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(opts.image_quality && !opts.image_deband);
    }
    #[test]
    fn ui_test_takes_a_drawn_screen_and_refuses_the_rest_at_startup() {
        let args = |list: &[&str]| parse_args_from(list.iter().map(|s| s.to_string()));
        let opts = args(&["--ui-test", "card", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Card));
        assert!(args(&["movie.mkv"]).unwrap().ui_test.is_none());
        let opts = args(&["--ui-test", "pausa", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Pausa));
        let opts = args(&["--ui-test", "faixas", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Faixas));
        assert!(args(&["--ui-test", "config", "movie.mkv"]).is_err());
        assert!(args(&["--ui-test", "x", "movie.mkv"]).is_err());
        assert!(args(&["movie.mkv", "--ui-test"]).is_err());
    }
    #[test]
    fn mpv_keys_keep_their_meaning_and_the_panels_get_tab_and_i() {
        use KeyAction::*;
        use rpv::ui::Panel as P;
        let k = |key: Key<&str>| key_action(key, false);
        let named = |n| Key::Named(n);
        let ch = Key::Character;
        // The mpv keys the player already had.
        assert_eq!(k(named(NamedKey::Escape)), Some(Quit));
        assert_eq!(k(ch("q")), Some(Quit));
        assert_eq!(k(named(NamedKey::Space)), Some(Pause));
        assert_eq!(k(ch("p")), Some(Pause));
        assert_eq!(k(named(NamedKey::ArrowLeft)), Some(Seek(-5)));
        assert_eq!(k(named(NamedKey::ArrowRight)), Some(Seek(5)));
        assert_eq!(k(named(NamedKey::ArrowDown)), Some(Seek(-60)));
        assert_eq!(k(named(NamedKey::ArrowUp)), Some(Seek(60)));
        assert_eq!(k(ch("#")), Some(CycleAudio));
        assert_eq!(k(ch("j")), Some(CycleSubtitle));
        assert_eq!(k(ch("v")), Some(ToggleSubtitles));
        assert_eq!(k(ch("m")), Some(Mute));
        assert_eq!(k(ch("9")), Some(Volume(-1)));
        assert_eq!(k(ch("0")), Some(Volume(1)));
        assert_eq!(k(ch(">")), Some(Next));
        assert_eq!(k(ch("<")), Some(Prev));
        assert_eq!(k(ch("f")), Some(Fullscreen));
        // The new ones, and Esc closing a panel before the player.
        assert_eq!(k(named(NamedKey::Tab)), Some(Panel(P::Tracks)));
        assert_eq!(k(ch("I")), Some(Panel(P::Info)));
        assert_eq!(k(ch("i")), Some(Panel(P::Info)));
        assert_eq!(key_action(named(NamedKey::Escape), true), Some(ClosePanel));
        assert_eq!(key_action(ch("q"), true), Some(Quit));
        assert_eq!(k(ch("x")), None);
    }
    #[test]
    fn subtitles_follow_the_selected_frame_across_the_half_refresh_cutoff() {
        let time_base = rpv_core::Rational {
            num: 1,
            den: 1_000_000,
        };
        assert_eq!(frame_times(1_001_000, time_base, 0.998), (1_001_000, 1001));
        assert_eq!(frame_times(41_708, time_base, 0.040), (41_708, 41));
        assert_eq!(frame_times(-1, time_base, -0.001), (-1, -1));
    }
    #[test]
    fn the_time_bar_steps_at_most_four_times_a_second() {
        // A 25 s song clip on a 1920 px screen: 100 steps, not 1920.
        let steps: std::collections::BTreeSet<_> = (0..2500)
            .map(|cs| (super::bar_progress(cs as f64 / 100.0, Some(25.0), 1920) * 1e6) as i64)
            .collect();
        assert_eq!(steps.len(), 100);
        // A long episode keeps per-pixel steps.
        assert_eq!(super::bar_progress(700.0, Some(1400.0), 1920), 0.5);
        assert_eq!(super::bar_progress(1.0, None, 1920), 0.0);
        assert_eq!(super::bar_progress(99.0, Some(10.0), 1920), 1.0);
    }
    #[test]
    fn subtitles_keep_audio_time_for_vfr_still_images_and_audio_after_video_eof() {
        let tb = rpv_core::Rational { num: 1, den: 1000 };
        assert_eq!(frame_times(1000, tb, 1.5), (1_000_000, 1500));
        assert_eq!(frame_times(0, tb, 120.0), (0, 120000));
        assert_eq!(frame_times(2000, tb, 4.25), (2_000_000, 4250));
        assert_eq!(frame_times(1001, tb, 0.998), (1_001_000, 1001));
    }
}
