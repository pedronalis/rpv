// Opened from Explorer or a shortcut, the player shows no console window; messages go to a log.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod gpu;
#[cfg(windows)]
mod window_placement;

use rpv::timing;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

enum AppEvent {
    Ipc(rpv::ipc::IpcCommand),
    Media(rpv::media_control::MediaCommand),
}

fn resolve_cli_path(path: &std::path::Path) -> std::path::PathBuf {
    path.canonicalize().unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map_or_else(|_| path.to_path_buf(), |d| d.join(path))
        }
    })
}

/// Command-line options. The image and decoding switches are `None` when the command line
/// leaves them to `rpv.conf`.
struct Opts {
    hwdec: Option<bool>,
    image_quality: Option<bool>,
    image_deband: Option<bool>,
    image_clean: Option<bool>,
    image_dering: Option<bool>,
    image_denoise: Option<bool>,
    image_grain_guard: Option<bool>,
    image_edge_upscale: Option<bool>,
    image_neural: Option<rpv::neural::NeuralKey>,
    image_grain: Option<bool>,
    image_chroma_guided: Option<bool>,
    hdr: bool,
    hdr_output: Option<bool>,
    measure_peak: Option<bool>,
    log_timing: Option<String>,
    duration: Option<Duration>,
    monitor: Option<String>,
    file: Option<std::path::PathBuf>,
    extra_files: Vec<std::path::PathBuf>,
    new_window: bool,
    dump_frame: Option<std::path::PathBuf>,
    text_test: Option<String>,
    text_font: Option<std::path::PathBuf>,
    ui_test: Option<rpv::ui::Screen>,
    /// `--ui-lang`: the interface language, over the desktop's.
    ui_lang: Option<rpv::ui::UiLang>,
    test_pattern: bool,
    /// `--pacing`, over `rpv.conf`'s `pacing=`.
    pacing: Option<rpv::pacing::Mode>,
    /// `--interp`: in-between pictures (off until Pedro chooses the default on his screen).
    interp: Option<rpv::interp::Mode>,
    /// `--cadence-dedup auto|off`, over `rpv.conf`'s `cadence-dedup=`.
    cadence_dedup: Option<bool>,
    /// `--steady-oversample auto|off`, over `rpv.conf`'s `steady-oversample=`.
    steady_oversample: Option<bool>,
    /// `--deinterlace auto|off`, over `rpv.conf`'s `deinterlace=`.
    deinterlace: Option<bool>,
    /// `--fullscreen`: open in fullscreen rather than windowed.
    fullscreen: bool,
    help: bool,
    version: bool,
    gpu: Option<String>,
}

impl Opts {
    /// A run a script drives (timing, captures, dumps, test screens): `rpv.conf` does not
    /// steer its picture, decoding or end, and it closes at the end as it always did.
    /// Whether a script or automated proof env var drives this run.
    fn automated(&self) -> bool {
        self.log_timing.is_some()
            || self.duration.is_some()
            || self.dump_frame.is_some()
            || self.ui_test.is_some()
            || self.text_test.is_some()
            || self.test_pattern
            || std::env::var_os("RPV_PROOF_DUMP").is_some()
            || std::env::var_os("RPV_STEADY_DUMP").is_some()
    }
    /// Whether the first video may fit the settings to the card (see [`rpv::fit`]): not in a
    /// scripted run, nor when the command line sets the picture or the interpolation.
    fn fits_card(&self) -> bool {
        !self.automated()
            && self.interp.is_none()
            && self.image_quality.is_none()
            && self.image_deband.is_none()
            && self.image_clean.is_none()
            && self.image_dering.is_none()
            && self.image_denoise.is_none()
            && self.image_grain_guard.is_none()
            && self.image_edge_upscale.is_none()
            && self.image_neural.is_none()
            && self.image_grain.is_none()
            && self.image_chroma_guided.is_none()
    }
}

/// The settings a run uses: `rpv.conf` under the command line's switches. A scripted run
/// keeps only the file's track languages, which it always followed. The image switches set
/// deband as well, so `--image-quality` or `--hdr` never turn it on from the file.
fn run_settings(file: rpv::settings::Settings, opts: &Opts) -> rpv::settings::Settings {
    let mut settings = if opts.automated() {
        rpv::settings::Settings {
            audio_lang: file.audio_lang,
            sub_lang: file.sub_lang,
            ..Default::default()
        }
    } else {
        file
    };
    if let Some(on) = opts.hwdec {
        settings.hwdec = on;
    }
    if let Some(mode) = opts.pacing {
        settings.pacing = mode;
    }
    if let Some(mode) = opts.interp {
        settings.interp = mode;
    }
    if let Some(on) = opts.cadence_dedup {
        settings.cadence_dedup = on;
    }
    if let Some(on) = opts.steady_oversample {
        settings.steady_oversample = on;
    }
    if let Some(on) = opts.deinterlace {
        settings.deinterlace = on;
    }
    if let Some(on) = opts.hdr_output {
        settings.hdr_output = on;
    } else if opts.automated() && !opts.hdr {
        settings.hdr_output = false;
    }
    if opts.hdr {
        settings.hdr_output = true;
    }
    if let Some(on) = opts.measure_peak {
        settings.measure_peak = on;
    }
    if let Some(on) = opts.image_quality {
        settings.image_quality = on;
        settings.image_deband = opts.image_deband.unwrap_or(false);
        settings.image_clean = opts.image_clean.unwrap_or(false);
        settings.image_dering = opts.image_dering.unwrap_or(false);
        settings.image_denoise = opts.image_denoise.unwrap_or(false);
        settings.image_grain_guard = opts.image_grain_guard.unwrap_or(false);
        settings.image_edge_upscale = opts.image_edge_upscale.unwrap_or(false);
        settings.image_neural = opts.image_neural.unwrap_or_default();
        settings.image_grain = opts.image_grain.unwrap_or(false);
        settings.image_chroma_guided = opts.image_chroma_guided.unwrap_or(false);
    }
    if rpv::update::managed_package().is_some() {
        settings.auto_update = false;
    }
    settings
}

fn parse_args() -> Result<Opts, String> {
    parse_args_from(std::env::args().skip(1))
}
fn parse_args_from(args: impl Iterator<Item = String>) -> Result<Opts, String> {
    let mut opts = Opts {
        hwdec: None,
        image_quality: None,
        image_deband: None,
        image_clean: None,
        image_dering: None,
        image_denoise: None,
        image_grain_guard: None,
        image_edge_upscale: None,
        image_neural: None,
        image_grain: None,
        image_chroma_guided: None,
        hdr: false,
        hdr_output: None,
        measure_peak: None,
        log_timing: None,
        duration: None,
        monitor: None,
        file: None,
        extra_files: Vec::new(),
        new_window: false,
        dump_frame: None,
        text_test: None,
        text_font: None,
        ui_test: None,
        ui_lang: None,
        test_pattern: false,
        pacing: None,
        interp: None,
        cadence_dedup: None,
        steady_oversample: None,
        deinterlace: None,
        fullscreen: false,
        help: false,
        version: false,
        gpu: None,
    };
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => opts.help = true,
            "-V" | "--version" => opts.version = true,
            "--gpu" => {
                opts.gpu = Some(
                    args.next()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or("--gpu requires an adapter index or name")?,
                );
            }
            "--fullscreen" => opts.fullscreen = true,
            "--new-window" => opts.new_window = true,
            "--hdr" => {
                opts.hdr = true;
                opts.hdr_output = Some(true);
                opts.image_quality = Some(true);
            }
            "--hdr-output" => {
                opts.hdr_output = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::settings::auto)
                        .ok_or("--hdr-output requires auto or off")?,
                )
            }
            "--measure-peak" => {
                opts.measure_peak = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::settings::auto)
                        .ok_or("--measure-peak requires auto or off")?,
                )
            }
            "--image-quality" => opts.image_quality = Some(true),
            "--image-deband" => {
                opts.image_quality = Some(true);
                opts.image_deband = Some(true);
            }
            "--image-chroma-guided" => {
                opts.image_quality = Some(true);
                opts.image_chroma_guided = Some(true);
            }
            "--image-grain" => {
                opts.image_quality = Some(true);
                opts.image_grain = Some(true);
            }
            "--image-clean" => {
                opts.image_quality = Some(true);
                opts.image_clean = Some(true);
            }
            "--image-dering" => {
                opts.image_quality = Some(true);
                opts.image_dering = Some(true);
            }
            "--image-edge-upscale" => {
                opts.image_quality = Some(true);
                opts.image_edge_upscale = Some(true);
            }
            "--image-neural" => {
                opts.image_quality = Some(true);
                opts.image_neural = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::neural::NeuralKey::parse)
                        .ok_or("--image-neural requires off, auto, anime, or film")?,
                )
            }
            "--image-denoise" => {
                opts.image_quality = Some(true);
                opts.image_denoise = Some(true);
            }
            "--image-grain-guard" => {
                opts.image_quality = Some(true);
                opts.image_grain_guard = Some(true);
            }
            "--hwdec=auto" => opts.hwdec = Some(true),
            "--hwdec=no" => opts.hwdec = Some(false),
            "--hwdec" => {
                opts.hwdec = match args.next().as_deref() {
                    Some("auto") => Some(true),
                    Some("no") => Some(false),
                    _ => return Err("--hwdec requires auto or no".into()),
                }
            }
            "--text-test" => opts.text_test = Some(args.next().ok_or("missing text")?),
            "--text-font" => opts.text_font = Some(args.next().ok_or("missing font")?.into()),
            "--ui-test" => {
                opts.ui_test = Some(rpv::ui::Screen::from_arg(
                    &args.next().ok_or("--ui-test requires a screen name")?,
                )?)
            }
            "--ui-lang" => {
                opts.ui_lang = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::ui::UiLang::parse)
                        .ok_or("--ui-lang requires pt, en, zh, or ja")?,
                )
            }
            "--test-pattern" => opts.test_pattern = true,
            "--cadence-dedup" => {
                opts.cadence_dedup = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::settings::auto)
                        .ok_or("--cadence-dedup requires auto or off")?,
                )
            }
            "--steady-oversample" => {
                opts.steady_oversample = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::settings::auto)
                        .ok_or("--steady-oversample requires auto or off")?,
                )
            }
            "--deinterlace" => {
                opts.deinterlace = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::settings::auto)
                        .ok_or("--deinterlace requires auto or off")?,
                )
            }
            "--pacing" => {
                opts.pacing = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::pacing::Mode::parse)
                        .ok_or("--pacing requires auto, nearest, or exact")?,
                )
            }
            "--interp" => {
                opts.interp = Some(
                    args.next()
                        .as_deref()
                        .and_then(rpv::interp::Mode::parse)
                        .ok_or("--interp requires off, steady, camera, or all")?,
                )
            }
            "--dump-frame" => {
                opts.dump_frame = Some(args.next().ok_or("missing dump path")?.into())
            }
            "--log-timing" => {
                opts.log_timing = Some(args.next().ok_or("--log-timing requires a path")?)
            }
            "--monitor" => {
                opts.monitor = Some(
                    args.next()
                        .ok_or("--monitor requires an output name (e.g. DP-4)")?,
                )
            }
            "--duration" => {
                let s: f64 = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--duration requires seconds")?;
                if !s.is_finite() || s < 0.0 || s > 1e9 {
                    return Err("invalid duration".into());
                }
                opts.duration = Some(Duration::from_secs_f64(s));
            }
            other if other.starts_with('-') => return Err(format!("unknown option: {other}")),
            path if opts.file.is_none() => opts.file = Some(path.into()),
            path => opts.extra_files.push(path.into()),
        }
    }
    Ok(opts)
}

#[derive(PartialEq)]
struct SubtitleRevision {
    primary: (u64, u64, bool, Option<u32>, bool),
    secondary: (u64, u64, bool, Option<u32>, Option<usize>),
    screen: [u32; 2],
    video: [u32; 2],
    shape: Option<[u32; 2]>,
    // The look drawn with, when it is not the plain path, and where plain text sits.
    forced_look: Option<rpv::sub_style::SubStyle>,
    secondary_forced_look: Option<rpv::sub_style::SubStyle>,
    sub_position: rpv::settings::SubPosition,
    video_matrix: Option<rpv_ass::YcbcrMatrix>,
    primary_adjust: rpv::sub_style::SubAdjust,
    sec_adjust: rpv::sub_style::SubAdjust,
    use_margins: bool,
    strip_sdh: bool,
    effective_sub_style_ass: bool,
    preview_text: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProofOsdMode {
    Flip,
    Clear,
    Keep,
}

struct ProofDump {
    path: std::path::PathBuf,
    target_pts_us: i64,
    mode: ProofOsdMode,
    /// 0: waiting for target PTS, 1: froze picture with initial OSD, 2: switched/cleared OSD ready to dump.
    stage: u8,
    wait_refreshes: u32,
}

impl ProofDump {
    fn from_env() -> Option<Self> {
        let path = std::path::PathBuf::from(std::env::var_os("RPV_PROOF_DUMP")?);
        let pts_ms = std::env::var("RPV_PROOF_PTS_MS")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&v| v >= 0)
            .unwrap_or(1500);
        let mode = match std::env::var("RPV_PROOF_OSD_MODE").ok().as_deref() {
            Some("clear") => ProofOsdMode::Clear,
            Some("none") => ProofOsdMode::Keep,
            _ => ProofOsdMode::Flip,
        };
        Some(Self {
            path,
            target_pts_us: pts_ms.saturating_mul(1000),
            mode,
            stage: 0,
            wait_refreshes: 0,
        })
    }
}

struct SteadyDump {
    dir: std::path::PathBuf,
    wb_override: Option<f32>,
    pts_ms: Vec<i64>,
    dumped_ids: std::collections::HashSet<u64>,
}

impl SteadyDump {
    fn from_env() -> Option<Self> {
        let dir = std::path::PathBuf::from(std::env::var_os("RPV_STEADY_DUMP")?);
        let _ = std::fs::create_dir_all(&dir);
        let wb_override = std::env::var("RPV_STEADY_DUMP_WB")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.05, 0.95));
        let pts_ms = std::env::var("RPV_STEADY_DUMP_PTS")
            .ok()
            .map(|s| {
                s.split(',')
                    .filter_map(|t| t.trim().parse::<i64>().ok())
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            dir,
            wb_override,
            pts_ms,
            dumped_ids: std::collections::HashSet::new(),
        })
    }

    fn matches_target(&self, a_id: u64, a_ms: i64, raw_w_b: f32) -> bool {
        if self.dumped_ids.contains(&a_id) {
            return false;
        }
        if self.pts_ms.is_empty() {
            self.dumped_ids.len() < 8 && (0.20..=0.80).contains(&raw_w_b)
        } else {
            self.pts_ms.iter().any(|&t| (a_ms - t).abs() <= 25)
        }
    }
}

struct App {
    opts: Opts,
    #[cfg(unix)]
    hdr_observer: Option<rpv::hdr_wayland::Observer>,
    #[cfg(windows)]
    hdr_win32: rpv::hdr_win32::Observer,
    window: Option<Window>,
    gpu: Option<gpu::Gpu>,
    log: Option<BufWriter<File>>,
    started: Option<Instant>,
    bar_x: u32,
    playback: Option<rpv::playback::Playback>,
    /// Background file open in flight so the event loop stays responsive during slow disk I/O.
    pending_open: Option<PendingOpen>,
    open_gen: u64,
    /// Precomputed `(file_size, container)` for the open file, populated off the UI thread.
    prefetched_file_meta: Option<(Option<u64>, Option<&'static str>)>,
    paused: bool,
    preroll: bool,
    seek_resume_pending: bool,
    fit_return_generation: Option<u64>,
    preroll_start_id: u64,
    /// When the first picture of the file was first presented, for the VRR wait.
    preroll_since: Option<Instant>,
    /// Until when the first picture waits for the fullscreen asked at window creation.
    settle_until: Option<Instant>,
    /// Whether the panel left its fixed grid since the file opened.
    vrr_seen: rpv::pacing::VrrSeen,
    /// Last observed monitor identity, used to reset pacing/VRR state across monitors (incl. Wayland).
    current_monitor: Option<MonitorKey>,
    last_caps_vrr: bool,
    selection_clock: rpv::selection::SelectionClock,
    display_sync: rpv::display_sync::DisplaySync,
    display_sync_logged: Option<(bool, u64)>,
    even_pts: rpv::display_sync::EvenPtsTracker,
    live_step: rpv::display_sync::LiveStepTracker,
    last_live_step_id: Option<u64>,
    steady_oversample_seen: bool,
    /// Target times of the presents when pacing exactly.
    pace: rpv::pacing::PaceClock,
    /// The last frame paced exactly; a change of mode starts both clocks again.
    pace_exact: bool,
    /// What the information panel tells of exact pacing.
    pace_screen: Option<rpv::ui::data::ScreenPace>,
    /// The capabilities last logged with `--log-timing`.
    pace_caps: Option<rpv::pacing::PresentCaps>,
    /// The open file's nominal frame step, from its first packets (none: a still image).
    frame_step_ns: Option<u64>,
    interp: rpv::interp::Interp,
    comb_tracker: rpv::deinterlace::CombTracker,
    deint_second_field: bool,
    deint_was_bob: bool,
    deint_last_frame_id: Option<u64>,
    deint_gpu_probe_seq: u64,
    deint_env_override: Option<rpv::deinterlace::BobMode>,
    /// The first video's fit of the settings to the card, until it ends (see [`rpv::fit`]).
    fit: Option<rpv::fit::Fit>,
    profiles: Option<rpv::fit::Profiles>,
    /// The screen the first video plays under, muted, while the card is measured.
    fit_screen: Option<rpv::fit::Screen>,
    /// Hyprland's VRR state for the window's monitor.
    #[cfg(unix)]
    vrr_watch: Option<rpv::hypr_vrr::VrrWatch>,
    /// `RPV_INTERP_PROFILE`: what each shown instant got.
    interp_profile: Option<std::io::BufWriter<std::fs::File>>,
    /// What the stats overlay reads, and its state line last said in the log.
    stats: rpv::stats::Stats,
    stats_said: Option<rpv::stats::StateKey>,
    text_renderer: rpv::overlay::OverlayThread,
    subtitle_worker: rpv::rich_subtitle::SubtitleWorker,
    subtitle_scene: Option<std::sync::Arc<rpv::rich_subtitle::Scene>>,
    /// Monotonic scene id across sidecar drops while keeping the subtitle worker's font cache warm.
    subtitle_scene_id: u64,
    /// Active subtitle source `(media_generation, track, sidecar_shown, sidecar_version)` so
    /// switching sidecar <-> embedded without a seek still bumps `Scene.generation`.
    subtitle_source: Option<(u64, Option<u32>, bool, u64)>,
    subtitle_source_gen: u64,
    /// The dialogue style of the subtitle track, for a look forced over ASS.
    main_style: rpv::sub_style::MainStyle,
    secondary_subtitle_source: Option<(u64, Option<u32>, Option<usize>, u64)>,
    secondary_subtitle_source_gen: u64,
    secondary_main_style: rpv::sub_style::MainStyle,
    subtitle_revision: Option<SubtitleRevision>,
    subtitle_attachments: std::sync::Arc<[(String, std::sync::Arc<[u8]>)]>,
    subtitle_ready: bool,
    overlay: Option<std::sync::Arc<rpv::overlay::Overlay>>,
    overlay_key: rpv::overlay::OverlayKey,
    ui_fonts: Option<rpv::ui::Fonts>,
    /// The language the interface speaks: `--ui-lang`, else the desktop's.
    ui_lang: rpv::ui::UiLang,
    ui: rpv::ui::UiState,
    /// Where the interface on screen answers clicks.
    hits: Vec<rpv::ui::HitRect>,
    /// Name, episode total and chapters of the open file, read once per file.
    ui_file: Option<UiFile>,
    /// Throttled info-panel snapshot (`4 Hz` during steady playback) to avoid rebuilding the
    /// overlay key and re-packing strings at 165 Hz.
    #[allow(clippy::type_complexity)]
    info_panel: Option<(
        std::time::Instant,
        (
            bool,
            rpv::ui::UiLang,
            (u32, u32),
            Option<rpv::ui::Msg>,
            bool,
            Option<u32>,
            Option<u32>,
            (
                rpv::stats::ImageMode,
                bool,
                bool,
                bool,
                bool,
                Option<rpv::neural::Net>,
                bool,
                u8,
                bool,
            ),
        ),
        rpv::ui::data::Pipeline,
    )>,
    /// Touchpad scrolling not yet worth a volume step.
    wheel_pixels: f64,
    /// Frame rate of the pictures shown, for the information panel.
    rate: rpv::ui::data::RateMeter,
    last_picture: Option<u64>,
    /// `rpv.conf` as the player uses it: the file's settings, with the command line's
    /// switches over them.
    settings: rpv::settings::Settings,
    settings_path: std::path::PathBuf,
    series_rules: String,
    series_content: Option<rpv::neural::Content>,
    series_sub_style_ass: Option<bool>,
    sub_save_due: Option<std::time::Instant>,
    home_preview_rev: Option<(
        u32,
        u32,
        rpv::sub_style::SubStyle,
        rpv::sub_style::SubAdjust,
        rpv::ui::UiLang,
    )>,
    /// The subtitle looks saved in `sub-styles.conf`.
    sub_styles: Vec<rpv::sub_style::SubStyle>,
    /// The fonts a look can take, the episode's first; read on a background thread when the font list opens.
    font_families: Option<Vec<String>>,
    font_scan: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    #[allow(clippy::type_complexity)]
    hover_scan: Option<(
        u64,
        std::sync::mpsc::Receiver<(u64, Option<std::path::PathBuf>)>,
    )>,
    hover_scan_gen: u64,
    /// Text input is on for the name being typed, and an input method is composing it.
    ime: (bool, bool),
    /// Active keyboard modifiers, so Ctrl/Alt/Super shortcuts are not typed into font search.
    modifiers: winit::keyboard::ModifiersState,
    /// Scrollbar drag state when dragging the font-list thumb (`(track_rect, max)`).
    font_drag: Option<(rpv::ui::draw::Rect, f32)>,
    /// Drag state on the volume gauge (`gauge_rect`).
    volume_drag: Option<rpv::ui::draw::Rect>,
    /// Consolidated per-file playback state and temporary overrides.
    session: rpv::session::PlaybackSession,
    /// Smooth GPU-side OSD layer opacity/slide animator.
    osd_anim: rpv::session::OsdAnim,
    /// Always-on-top window flag (`T`).
    on_top: bool,
    /// Previous A/B mode while holding `B` for temporary original preview.
    ab_before_hold: Option<gpu::AbMode>,
    /// Debounced deadline for persisting `settings.volume` to `rpv.conf`.
    volume_save_due: Option<Instant>,
    /// Debounced deadline for persisting window geometry.
    geometry_save_due: Option<Instant>,
    /// A screenshot, with the subtitles or not, taken once a draw kept a clean canvas of the
    /// picture; at the instant, taken as the picture is.
    screenshot_due: Option<(bool, Instant)>,
    /// Background PNG screenshot encoder completion channel.
    screenshot_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Current cursor shape over the frameless window, to skip redundant updates.
    cursor_icon: CursorIcon,
    bg_click: BgClickState,
    /// Volume and mute of the last file closed, for the next one to open with.
    level: Option<(f32, bool)>,
    /// The start screen, while the player opened without a file shows it.
    home: Option<Home>,
    /// The black picture behind the start screen when no file is open.
    black: Option<rpv::playback::Frame>,
    /// The file picker's answer while it is open, and whether the player was in full screen
    /// when it opened: Hyprland takes the full screen away for the picker's window.
    picker: Option<(std::sync::mpsc::Receiver<Option<std::path::PathBuf>>, bool)>,
    /// Files dropped on the window on Wayland; winit takes them on X11 and Windows.
    #[cfg(all(unix, not(target_vendor = "apple")))]
    drops: Option<rpv::dnd::Drops>,
    #[cfg(all(unix, not(target_vendor = "apple")))]
    content_type: Option<rpv::content_type::ContentType>,
    /// Files are being dragged over the window, with the episode a drop would open once the
    /// source has said which files they are.
    dragging: Option<Option<rpv::ui::Episode>>,
    /// The files winit has said are over the window (X11, Windows): it names them one event
    /// each, and drops them one event each.
    hovered: Option<Vec<std::path::PathBuf>>,
    error: Option<String>,
    /// The last frame presented nothing (a held picture, unchanged): when to look again.
    still_until: Option<Instant>,
    /// Whether the window currently has compositor focus.
    focused: bool,
    /// Whether the compositor reports the window is fully occluded.
    occluded: bool,
    /// Wall-clock snapshot held while unfocused and paused so minute ticks do not redraw off-screen.
    paused_clock: Option<rpv::ui::ClockTime>,
    /// A window event arrived since the last frame.
    woken: bool,
    /// The redraw winit delivers next was asked for by the loop; one it did not ask for is an
    /// expose, which presents even an unchanged picture.
    asked_redraw: bool,
    /// `RPV_PROOF_DUMP`: automated OSD-change + byte-exact parity dump on a held picture.
    proof_dump: Option<ProofDump>,
    /// `RPV_STEADY_DUMP`: exact paired `Mode::Steady` engine dumps for blind A/B votes.
    steady_dump: Option<SteadyDump>,
    /// Background GitHub Releases update checker and downloader.
    updater: rpv::update::Updater,
    /// Newly replaced AppImage to spawn only after position, HDR and Vulkan teardown complete.
    relaunch_on_exit: Option<rpv::update::Replacement>,
    /// OS display/system sleep inhibition across active playback.
    keep_awake: rpv::keep_awake::KeepAwake,
    queue: rpv::playlist::Queue,
    ipc_server: Option<rpv::ipc::IpcServer>,
    media_control: Option<rpv::media_control::MediaControl>,
    last_media_snapshot: Option<rpv::media_control::MediaSnapshot>,
    last_media_sync: Instant,
    event_proxy: Option<winit::event_loop::EventLoopProxy<AppEvent>>,
    startup_frames: u8,
    startup_gpu_error: bool,
    startup_crash_escalation: Option<u8>,
    thumbnail_save: ThumbnailWorker,
    exit_requested_at: Option<Instant>,
    checkpoint: Checkpoint,
    opened_at: Option<Instant>,
    stable_seek_us: Option<i64>,
    arrow_seek: Option<ArrowSeek>,
}

#[derive(Clone, Copy)]
struct ArrowSeek {
    generation: u64,
    from_us: i64,
    landed: bool,
}

impl ArrowSeek {
    fn origin(previous: Option<Self>, generation: u64, shown_us: Option<i64>) -> Option<i64> {
        previous
            .filter(|s| s.generation == generation)
            .map(|s| s.from_us)
            .or(shown_us)
    }

    fn observe(mut self, generation: u64, jump: Option<rpv::playback::Jump>) -> Option<Self> {
        self.landed |= jump == Some(rpv::playback::Jump::Landed);
        (self.generation == generation).then_some(self)
    }

    fn landed_delta(self, landed_us: i64) -> i32 {
        ((landed_us as f64 - self.from_us as f64) / 1e6).round() as i32
    }
}

fn stable_seek_position(
    media: &rpv::playback::Playback,
    shown_video_us: Option<i64>,
) -> Option<i64> {
    if media.seeking().is_some() && !media.preparing_fit_return() {
        None
    } else if media.video_index == u32::MAX || (media.current.is_none() && media.leading_audio()) {
        Some((media.audio.clock() * 1e6).round() as i64)
    } else {
        shown_video_us
    }
}

fn choose_preferred_audio(
    indices: Vec<u32>,
    mut select: impl FnMut(u32) -> rpv_core::Result<()>,
) -> rpv_core::Result<bool> {
    let mut refused = false;
    for index in indices {
        match select(index) {
            Err(rpv_core::Error::Unsupported(_)) => refused = true,
            result => return result.map(|()| refused),
        }
    }
    Ok(false)
}

fn notify_audio_fallback(
    pending: &mut bool,
    ui: &mut rpv::ui::UiState,
    audio_index: Option<u32>,
    now: Instant,
    uncovered: bool,
) {
    if *pending && uncovered && ui.notice_at(now).is_none() {
        *pending = false;
        if audio_index.is_some() {
            ui.notify(rpv::ui::Notice::AudioFallback, now);
        }
    }
}

#[derive(Default)]
struct Checkpoint {
    last: Option<Instant>,
    pending: Option<std::thread::JoinHandle<()>>,
    pause_due: bool,
}
impl Checkpoint {
    fn due(&mut self, now: Instant) -> bool {
        let last = *self.last.get_or_insert(now);
        (self.pause_due || now.saturating_duration_since(last) >= Duration::from_secs(30))
            && self.pending.as_ref().is_none_or(|h| h.is_finished())
    }
    fn flush(&mut self) {
        if let Some(job) = self.pending.take() {
            let _ = job.join();
        }
        self.last = None;
        self.pause_due = false;
    }
    fn submit(
        &mut self,
        store: std::path::PathBuf,
        position: rpv::controls::Position,
        duration: Option<f64>,
        now: Instant,
    ) {
        let handle = std::thread::Builder::new()
            .name("rpv-position".into())
            .spawn(move || {
                if let Err(e) = rpv::controls::save_position(&store, &position, duration) {
                    eprintln!("rpv: checkpoint: {e}");
                }
            });
        match handle {
            Ok(job) => self.pending = Some(job),
            Err(e) => eprintln!("rpv: checkpoint worker: {e}"),
        }
        self.last = Some(now);
        self.pause_due = false;
    }
}
impl Drop for Checkpoint {
    fn drop(&mut self) {
        self.flush()
    }
}
#[cfg(test)]
#[test]
fn checkpoint_on_pause_and_every_thirty_seconds() {
    let dir = std::env::temp_dir().join(format!("rpv-checkpoint-{}", std::process::id()));
    let store = dir.join("positions.tsv");
    let mut writer = Checkpoint::default();
    let now = Instant::now();
    assert!(!writer.due(now));
    assert!(!writer.due(now + Duration::from_secs(29)));
    assert!(writer.due(now + Duration::from_secs(30)));
    let mut pos = rpv::controls::Position {
        path: dir.join("episode"),
        seconds: 30.0,
        audio_idx: 1,
        sub_idx: -3,
        up_next: false,
    };
    writer.submit(store.clone(), pos.clone(), Some(100.0), now);
    writer.flush();
    let saved = rpv::controls::load_position(&store, &pos.path)
        .unwrap()
        .unwrap();
    assert_eq!((saved.seconds, saved.sub_idx), (30.0, -3));
    writer.pause_due = true;
    assert!(writer.due(now));
    pos.seconds = 95.0;
    writer.submit(store.clone(), pos.clone(), Some(100.0), now);
    writer.flush();
    assert!(
        rpv::controls::load_position(&store, &pos.path)
            .unwrap()
            .is_none()
    );
    std::fs::remove_dir_all(dir).unwrap();
}
#[derive(Default)]
struct ThumbnailWorker(Option<std::thread::JoinHandle<()>>);

impl ThumbnailWorker {
    fn join(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ThumbnailWorker {
    fn drop(&mut self) {
        self.join();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BgReleaseAction {
    None,
    ToggleFullscreen,
    UndoPauseAndFullscreen,
}

#[derive(Default)]
struct BgClickState {
    /// Drag start anchor while holding left mouse button on empty background before threshold.
    pending_drag: Option<(f32, f32)>,
    /// Active left-button press on video background `(press_time, pos, was_paused)`.
    bg_press: Option<(Instant, (f32, f32), bool)>,
    /// Last click on empty background `(press_time, pos, pre_click_paused, armed_click_pause)`.
    last_bg_click: Option<(Instant, (f32, f32), bool, bool)>,
    /// A single click on the video pauses once the click-pause delay passes without a second
    /// one, so a double click only toggles fullscreen.
    pending_pause: Option<Instant>,
}

impl BgClickState {
    fn clear_pending_pause(&mut self) {
        self.pending_pause = None;
    }

    fn cancel_drag_and_clicks(&mut self) {
        self.pending_drag = None;
        self.bg_press = None;
        self.last_bg_click = None;
        self.pending_pause = None;
    }

    fn press_video(
        &mut self,
        now: Instant,
        pos: (f32, f32),
        paused: bool,
        can_drag: bool,
        interval: Duration,
        scale: f32,
    ) {
        self.bg_press = Some((now, pos, paused));
        if self.last_bg_click.is_some_and(|(t0, p0, _, _)| {
            is_double_click((t0, p0), (now, pos), interval, 6.0 * scale)
        }) {
            self.pending_pause = None;
        }
        if can_drag {
            self.pending_drag = Some(pos);
        }
    }

    fn release_video(
        &mut self,
        now: Instant,
        paused_now: bool,
        click_pause: bool,
        interval: Duration,
        scale: f32,
    ) -> BgReleaseAction {
        self.pending_drag = None;
        let Some((press_time, pos, was_paused)) = self.bg_press.take() else {
            return BgReleaseAction::None;
        };
        if let Some((t0, p0, pre_paused, armed)) = self.last_bg_click
            && is_double_click((t0, p0), (press_time, pos), interval, 6.0 * scale)
        {
            self.last_bg_click = None;
            // The first click's pause never happens; if it already fired, undo it.
            return if armed && self.pending_pause.take().is_none() && paused_now != pre_paused {
                BgReleaseAction::UndoPauseAndFullscreen
            } else {
                BgReleaseAction::ToggleFullscreen
            };
        }
        self.last_bg_click = Some((press_time, pos, was_paused, click_pause));
        self.pending_pause = if click_pause {
            Some((press_time + interval.min(Duration::from_millis(220))).max(now))
        } else {
            None
        };
        BgReleaseAction::None
    }

    fn poll_pending_pause(&mut self, now: Instant) -> bool {
        if self.pending_pause.is_some_and(|t| now >= t) {
            self.pending_pause = None;
            true
        } else {
            false
        }
    }
}

fn idle_wait_until(
    now: Instant,
    pending_pause: Option<Instant>,
    updater_busy: bool,
) -> Option<Instant> {
    let mut deadline = pending_pause;
    if updater_busy {
        let update = now + Duration::from_millis(80);
        deadline = Some(deadline.map_or(update, |d| d.min(update)));
    }
    deadline
}

fn clamp_wait_until(
    mut until: Instant,
    now: Instant,
    pending_pause: Option<Instant>,
    updater_busy: bool,
) -> Instant {
    if let Some(pending) = pending_pause {
        until = until.min(pending);
    }
    if updater_busy {
        until = until.min(now + Duration::from_millis(80));
    }
    until
}

/// The start screen: the files left unfinished, newest first. Their episode totals and
/// lengths are read in the background, and show once known.
struct Home {
    entries: std::sync::Arc<std::sync::Mutex<Vec<(rpv::controls::Position, rpv::ui::Recent)>>>,
    pruned: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Home {
    fn new(positions: Vec<rpv::controls::Position>) -> Self {
        Self::new_with_store(positions, rpv::controls::state_path())
    }
    fn new_with_store(positions: Vec<rpv::controls::Position>, store: std::path::PathBuf) -> Self {
        let picture = |w, h, rgb: Vec<u8>| rpv::ui::draw::Picture::from_rgb(w, h, &rgb);
        let entries: Vec<(rpv::controls::Position, rpv::ui::Recent)> = positions
            .into_iter()
            .map(|p| {
                let recent = rpv::ui::Recent {
                    episode: rpv::ui::episode::of_path(&p.path),
                    total: None,
                    position: p.seconds,
                    duration: None,
                    // Cached cards live on local NVMe (~248 KiB each), so frame 1 shows them at once.
                    picture: rpv::controls::load_picture(&p.path)
                        .and_then(|(w, h, rgb)| picture(w, h, rgb)),
                    up_next: p.up_next,
                };
                (p, recent)
            })
            .collect();
        let entries = std::sync::Arc::new(std::sync::Mutex::new(entries));
        let pruned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = entries.clone();
        let pruned_flag = pruned.clone();
        // A file on a sleeping external disk can take seconds to read.
        std::thread::spawn(move || {
            let picture = |w, h, rgb: Vec<u8>| rpv::ui::draw::Picture::from_rgb(w, h, &rgb);
            let removed = rpv::controls::prune_missing_positions(&store).unwrap_or(0);
            let surviving: Vec<rpv::controls::Position> = if removed > 0 {
                rpv::controls::recent(&store, 3).unwrap_or_default()
            } else {
                let existing = shared.lock().map_or_else(
                    |_| Vec::new(),
                    |es| es.iter().map(|(p, _)| p.clone()).collect(),
                );
                existing
                    .into_iter()
                    .filter(|p| p.path.is_file())
                    .take(3)
                    .collect()
            };
            if let Ok(mut es) = shared.lock() {
                let mut cached_pics: Vec<(std::path::PathBuf, Option<rpv::ui::draw::Picture>)> = es
                    .iter()
                    .map(|(p, r)| (p.path.clone(), r.picture.clone()))
                    .collect();
                *es = surviving
                    .iter()
                    .map(|p| {
                        let pic = cached_pics
                            .iter_mut()
                            .find(|(cp, _)| cp == &p.path)
                            .and_then(|(_, pic)| pic.take())
                            .or_else(|| {
                                rpv::controls::load_picture(&p.path)
                                    .and_then(|(w, h, rgb)| picture(w, h, rgb))
                            });
                        (
                            p.clone(),
                            rpv::ui::Recent {
                                episode: rpv::ui::episode::of_path(&p.path),
                                total: None,
                                position: p.seconds,
                                duration: None,
                                picture: pic,
                                up_next: p.up_next,
                            },
                        )
                    })
                    .collect();
            }
            pruned_flag.store(true, std::sync::atomic::Ordering::Release);
            let paths: Vec<std::path::PathBuf> = surviving.iter().map(|p| p.path.clone()).collect();
            let seconds: Vec<f64> = surviving.iter().map(|p| p.seconds).collect();
            for path in &paths {
                let total = series_total(path, &rpv::ui::episode::of_path(path));
                let duration = rpv::playback::duration_of(path);
                if let Ok(mut es) = shared.lock()
                    && let Some((_, rec)) = es.iter_mut().find(|(p, _)| p.path == *path)
                {
                    rec.total = total;
                    rec.duration = duration;
                }
            }
            // Files watched before the player kept their frame: decode it where they were
            // left, once, at low priority. The newest one is the picture behind the screen.
            #[cfg(target_os = "linux")]
            // SAFETY: setpriority on this thread's own id; the decoders' threads inherit it.
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10);
            }
            #[cfg(windows)]
            {
                const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn GetCurrentThread() -> isize;
                    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
                }
                // SAFETY: lowers only this background thumbnail worker's priority.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
            }
            for (path, secs) in paths.iter().zip(seconds.iter()).skip(1) {
                let (missing, duration) = shared.lock().map_or((false, None), |es| {
                    es.iter()
                        .find(|(p, _)| p.path == *path)
                        .map_or((false, None), |(_, r)| (r.picture.is_none(), r.duration))
                });
                let at = if *secs == 0.0 {
                    duration.map_or(0.0, |d| (d * 0.1).min(30.0))
                } else {
                    *secs
                };
                let Some(rgb) = missing
                    .then(|| rpv::playback::picture_at(path, at))
                    .flatten()
                else {
                    continue;
                };
                if let Err(e) = rpv::controls::save_picture(path, &rgb) {
                    eprintln!("rpv: quadro para a tela inicial: {e}");
                }
                let (w, h) = rpv::controls::PICTURE;
                if let Ok(mut es) = shared.lock()
                    && let Some((_, rec)) = es.iter_mut().find(|(p, _)| p.path == *path)
                {
                    rec.picture = picture(w, h, rgb);
                }
            }
        });
        Self { entries, pruned }
    }
    fn position_at(&self, i: usize) -> Option<rpv::controls::Position> {
        self.entries
            .lock()
            .ok()
            .and_then(|es| es.get(i).map(|(p, _)| p.clone()))
    }
    fn first_position(&self) -> Option<rpv::controls::Position> {
        self.position_at(0)
    }
    fn is_pruning(&self) -> bool {
        !self.pruned.load(std::sync::atomic::Ordering::Acquire)
    }
    fn view(&self) -> rpv::ui::HomeView {
        rpv::ui::HomeView {
            recents: self
                .entries
                .lock()
                .map_or(Vec::new(), |es| es.iter().map(|(_, r)| r.clone()).collect()),
        }
    }
}

/// Episodes of `episode`'s series in the folder of `path`.
fn series_total(path: &std::path::Path, episode: &rpv::ui::Episode) -> Option<u32> {
    let files = rpv::controls::siblings(path).ok()?;
    // A lone file reads "1", not "1 de 1".
    rpv::ui::episode::total(episode.serie.as_deref()?, &files).filter(|&n| n > 1)
}

/// A 16:9 black picture, for the start screen with no file behind it.
fn black_frame() -> rpv::playback::Frame {
    use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame, VideoFrameParts, VideoMetadata};
    let (width, height) = (64, 36);
    let color = ColorInfo {
        matrix: 6,
        primaries: 1,
        transfer: 13,
        full_range: true,
    };
    let plane = |value: u8| Plane {
        stride: width as usize,
        data: vec![value; (width * height) as usize],
    };
    rpv::playback::Frame::Cpu(
        VideoFrame::new(VideoFrameParts {
            pts: 0,
            width,
            height,
            format: PixelFormat::Yuv444p,
            color,
            planes: vec![plane(0), plane(128), plane(128)],
        })
        .with_metadata(VideoMetadata::decoded(color, 8)),
    )
}

/// The file the system's picker chooses; `None` when it is closed without one.
fn pick_file(title: &str, media_label: &str, all_label: &str) -> Option<std::path::PathBuf> {
    rpv::file_picker::pick_file(title, media_label, all_label)
}

/// Dynamic window title for an open media file.
fn window_title(path: &std::path::Path) -> String {
    let ep = rpv::ui::episode::of_path(path);
    match (&ep.serie, ep.numero, &ep.titulo) {
        (Some(s), Some(n), Some(t)) => format!("{s} {n:02} — {t} · rpv"),
        (Some(s), Some(n), None) => format!("{s} {n:02} · rpv"),
        (_, _, Some(t)) if !t.is_empty() => format!("{t} · rpv"),
        _ => path
            .file_name()
            .map(|n| format!("{} · rpv", n.to_string_lossy()))
            .unwrap_or_else(|| "rpv".into()),
    }
}

/// How a file opens: where it was left (if `resume` is on), at a given place in a given
/// state when the same file opens again, or still at a mockup's instant (`--ui-test`).
#[derive(Clone)]
enum Start {
    Saved,
    At {
        position: rpv::controls::Position,
        paused: bool,
        subtitles: bool,
        /// Whether the file beside the video shows, when reopening the same file; `None` opens
        /// it as a new file does.
        sidecar: Option<bool>,
    },
    Still(f64),
}

/// Media opened off the UI thread, ready to attach to the window without blocking Wayland/Win32.
struct OpenedMedia {
    path: std::path::PathBuf,
    playback: rpv::playback::Playback,
    frame_step_ns: Option<u64>,
    removal: bool,
    start: Start,
    resolved_saved: Option<rpv::controls::Position>,
    file_size: Option<u64>,
    container: Option<&'static str>,
}

/// An asynchronous open running on `rpv-open`.
struct PendingOpen {
    generation: u64,
    path: std::path::PathBuf,
    saved_home: Option<Home>,
    exit_on_error: bool,
    override_start: Option<Start>,
    receiver: std::sync::mpsc::Receiver<Result<OpenedMedia, String>>,
}

/// Opens `path`, probes cadence/frame step, starts grain scan, and reads resume metadata
/// completely off the UI thread (never touching Vulkan `Gpu` / `DeviceContext` or sibling dir scans).
fn open_in_background(
    path: std::path::PathBuf,
    start: Start,
    prefs: rpv::tracks::Preferences,
    cadence_dedup: bool,
    resume: bool,
    hwdec: bool,
    video_ctx: Option<std::sync::Arc<rpv_vkvideo::DeviceContext>>,
) -> Result<OpenedMedia, String> {
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    let e = |e: rpv_core::Error| e.to_string();
    let cache = cadence_dedup.then(rpv::grain_scan::cache_dir).flatten();
    let cadence = cache
        .clone()
        .and_then(|cache| rpv::cadence::open(&path, cache));
    let mut removal = cadence.is_some();
    let defer_video = !removal && hwdec && video_ctx.is_none();
    let device_ctx = (!removal && hwdec).then_some(video_ctx.as_ref()).flatten();
    let mut p = rpv::playback::Playback::open_with_options(&path, &prefs, defer_video, device_ctx)
        .map_err(e)?;
    let cadence = cadence.filter(|_| !p.alternate_video);
    removal = cadence.is_some();
    let frame_step_ns = cadence
        .as_ref()
        .map(|c| (c.step * 1e9) as u64)
        .or_else(|| p.demux.default_frame_step_ns())
        .or_else(|| {
            (!p.alternate_video)
                .then(|| rpv::cadence::nominal_step(&path))
                .flatten()
                .map(|step| (step * 1e9) as u64)
        });
    if let Some(cadence) = cadence {
        p.set_cadence(cadence).map_err(e)?;
        p.audio.pause(true);
        p.audio.reset(0.0);
        if let Err(error) = p.advance(0.0) {
            match cache {
                Some(cache) if rpv::cadence::refuse(&path, &cache) => {
                    drop(p);
                    let device_ctx = hwdec.then_some(video_ctx.as_ref()).flatten();
                    p = rpv::playback::Playback::open_with_options(
                        &path,
                        &prefs,
                        hwdec && device_ctx.is_none(),
                        device_ctx,
                    )
                    .map_err(e)?;
                    removal = false;
                }
                _ => return Err(e(error)),
            }
        }
    }
    let resolved_saved = if matches!(start, Start::Saved) && resume {
        match rpv::controls::load_position(&rpv::controls::state_path(), &path) {
            Ok(saved) => saved,
            Err(err) => {
                eprintln!("rpv: posição anterior indisponível: {err}");
                None
            }
        }
    } else {
        None
    };
    if let Some(cache) = rpv::grain_scan::cache_dir() {
        p.start_grain_scan(&path, cache);
    } else {
        p.no_grain_scan();
    }
    let size = std::fs::metadata(&path).ok().map(|m| m.len());
    let container = rpv::playback::container_name(&path);
    Ok(OpenedMedia {
        path,
        playback: p,
        frame_step_ns,
        removal,
        start,
        resolved_saved,
        file_size: size,
        container,
    })
}

/// A panel that opened at its own place (below zero: the page of looks at the active one)
/// stays where it was drawn; after a resize, clamp any over-scrolled offset back into range.
fn settle_scroll(ui: &mut rpv::ui::UiState, hits: &[rpv::ui::layout::HitRect]) {
    if ui.scroll < 0.0
        && let Some(now) = rpv::ui::layout::scroll_shown(hits)
    {
        ui.scroll = now;
    } else if ui.scroll > 0.0 {
        let max = rpv::ui::layout::scroll_room(hits, None).unwrap_or(0.0);
        if ui.scroll > max {
            ui.scroll = max;
        }
    }
    if ui.font_scroll < 0.0
        && let Some((_, now)) = rpv::ui::layout::font_room(hits, None)
    {
        ui.font_scroll = now;
    }
}

/// Touchpad pixels that count as one wheel notch.
const WHEEL_NOTCH_PX: f64 = 40.0;
/// A wheel notch or an arrow press scrolls an open panel by this many window pixels.
const PANEL_STEP_PX: f32 = 64.0;
/// Time a present needs from queueing to the compositor under VRR (render and commit).
const VRR_LEAD_NS: u64 = 1_500_000;
/// How often a loop holding a still picture looks for a change no window event announces (a
/// worker's result, a notice running out, a paused seek's frame).
const STILL_POLL: Duration = Duration::from_millis(50);
/// The longest the first picture waits for a compositor to grant the fullscreen it was asked.
const SETTLE_WAIT: Duration = Duration::from_millis(500);

/// What the interface shows of the open file that does not change while it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackCacheKey {
    lang: rpv::ui::UiLang,
    audio_index: Option<u32>,
    shown_subtitle: Option<u32>,
    secondary_subtitle: Option<u32>,
    secondary_sidecar: Option<usize>,
    video_stem: String,
    sidecars: Vec<(std::path::PathBuf, bool)>,
}

#[derive(Default)]
struct TrackCache {
    key: Option<TrackCacheKey>,
    audio: Vec<rpv::ui::TrackItem>,
    subtitles: Vec<rpv::ui::TrackItem>,
    tracks_text: String,
    #[cfg(test)]
    builds: u64,
}

impl TrackCache {
    fn ensure(
        &mut self,
        streams: &[rpv_core::StreamInfo],
        prefs: &[Vec<String>; 2],
        key: TrackCacheKey,
    ) {
        if self.key.as_ref() == Some(&key) {
            return;
        }
        let track = |index: Option<u32>| {
            index
                .and_then(|i| streams.iter().find(|s| s.index == i))
                .map(|s| (&s.language, &s.title))
        };
        let sidecar_items: Vec<(String, Option<String>, bool)> = key
            .sidecars
            .iter()
            .map(|(path, active)| {
                let (name, detail) = rpv::ui::data::sidecar_label(path, &key.video_stem, key.lang);
                (name, detail, *active)
            })
            .collect();
        let active_sidecar = sidecar_items
            .iter()
            .find(|(_, _, active)| *active)
            .map(|(name, _, _)| (None, Some(name.clone())));
        let subtitle = active_sidecar
            .as_ref()
            .map(|(l, t)| (l, t))
            .or_else(|| track(key.shown_subtitle));
        let sec_sidecar = key
            .secondary_sidecar
            .and_then(|idx| sidecar_items.get(idx))
            .map(|(name, _, _)| (None, Some(name.clone())));
        let secondary_subtitle = sec_sidecar
            .as_ref()
            .map(|(l, t)| (l, t))
            .or_else(|| track(key.secondary_subtitle));
        self.tracks_text = rpv::ui::data::tracks_text(
            track(key.audio_index),
            subtitle,
            secondary_subtitle,
            key.lang,
        );
        self.audio = rpv::ui::data::track_items(
            streams,
            rpv_core::StreamKind::Audio,
            key.audio_index,
            None,
            &prefs[0],
            &[],
            None,
            key.lang,
        );
        self.subtitles = rpv::ui::data::track_items(
            streams,
            rpv_core::StreamKind::Subtitle,
            key.shown_subtitle,
            key.secondary_subtitle,
            &prefs[1],
            &sidecar_items,
            key.secondary_sidecar,
            key.lang,
        );
        self.key = Some(key);
        #[cfg(test)]
        {
            self.builds += 1;
        }
    }
}

struct UiFile {
    episode: rpv::ui::Episode,
    total: Option<u32>,
    total_rx: Option<std::sync::mpsc::Receiver<Option<u32>>>,
    chapters: Vec<rpv::ui::Chapter>,
    file_name: String,
    size: Option<u64>,
    container: Option<&'static str>,
    /// Languages listed first in the tracks panel, audio then subtitles, fixed while the file
    /// is open so the lists never reorder under the pointer.
    prefs: [Vec<String>; 2],
    track_cache: TrackCache,
}

impl UiFile {
    fn new(
        path: Option<&std::path::Path>,
        media: &rpv::playback::Playback,
        prefs: rpv::tracks::Preferences,
        prefetched: Option<(Option<u64>, Option<&'static str>)>,
    ) -> Self {
        let name = path
            .and_then(|p| p.file_name())
            .map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let episode = path.map_or_else(Default::default, rpv::ui::episode::of_path);
        let (size, container) = match prefetched {
            Some((size, container)) => (size, container),
            None => (
                path.and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.len()),
                path.and_then(rpv::playback::container_name),
            ),
        };
        let total_rx = path.and_then(|p| {
            let owned = p.to_path_buf();
            let ep = episode.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("rpv-siblings".into())
                .spawn(move || {
                    let _ = tx.send(series_total(&owned, &ep));
                })
                .ok()
                .map(|_| rx)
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
            total: None,
            total_rx,
            chapters,
            size,
            container,
            file_name: name,
            prefs: [
                [prefs.audio.clone(), prefs.subtitle.clone()].concat(),
                [prefs.subtitle, prefs.audio].concat(),
            ],
            track_cache: TrackCache::default(),
        }
    }
    fn poll_total(&mut self) {
        let Some(rx) = &self.total_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(total) => {
                self.total = total;
                self.total_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.total_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

/// A key the player answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyAction {
    ClosePanel,
    ExitFullscreen,
    Quit,
    Pause,
    /// Jump by these seconds.
    Seek(i32),
    CycleAudio,
    CycleSubtitle,
    CycleSecondarySubtitle,
    ToggleSubtitles,
    /// In-between pictures on or off (`u`; `i` is the information panel, as in mpv).
    ToggleInterp,
    Mute,
    /// Volume up or down by this many steps of 5.
    Volume(i32),
    Next,
    Prev,
    Fullscreen,
    Panel(rpv::ui::Panel),
    /// Scroll the open panel by this many steps (down for more).
    Scroll(i32),
    /// Stop the countdown to the next episode and stay at the end.
    CancelNext,
    /// The start screen: play the newest unfinished file.
    Continue,
    /// Choose a file to open (`Ctrl+O`).
    OpenPicker,
    /// Adjust subtitle delay by delta ms (`z`/`x`).
    SubDelay(i32),
    /// Reset subtitle delay to 0 ms (`Shift+Z`).
    SubDelayReset,
    /// Jump to previous (`-1`) or next (`1`) subtitle cue (`Ctrl+←`/`Ctrl+→`).
    SubSeek(i8),
    /// Adjust subtitle scale by delta percent (`G`/`Shift+G`).
    SubScale(i16),
    /// Adjust subtitle vertical offset by delta percent (`R`/`Shift+R`).
    SubOffset(i8),
    /// Adjust audio delay by delta ms (`Ctrl+-`/`Ctrl+=`).
    AudioDelay(i32),
    /// Reset audio delay to 0 ms (`Ctrl+0`).
    AudioDelayReset,
    /// Step one video frame forward (`1`, `.`) or backward (`-1`, `,`) while paused.
    FrameStep(i32),
    /// Step playback speed by delta hundredths (`[`/`]`, `-10`/`+10`).
    SpeedStep(i32),
    /// Reset playback speed to `1.0×` (`Backspace`).
    SpeedReset,
    /// Jump to next (`1`, `PageUp`) or previous (`-1`, `PageDown`) chapter.
    Chapter(i32),
    /// Save PNG screenshot (`false` = clean, `true` = with subtitles).
    Screenshot(bool),
    /// Reset temporary playback overrides (`Ctrl+R`).
    ResetOverrides,
    /// Toggle A/B split curtain (`Shift+B`).
    AbCurtain,
    /// Toggle pinned HUD controls (`O`).
    HudPin,
    /// Toggle always-on-top window level (`T`).
    OnTop,
    /// Toggle single-file EOF loop (`L`).
    Loop,
    /// Cycle display aspect ratio override (`A`).
    CycleAspect,
}

/// Output directory for PNG screenshots: `RPV_SCREENSHOT_DIR`, then `$XDG_PICTURES_DIR/rpv`,
/// then `$HOME/Pictures/rpv`.
fn screenshot_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("RPV_SCREENSHOT_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    if let Some(pics) = std::env::var_os("XDG_PICTURES_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(pics).join("rpv");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(home).join("Pictures").join("rpv");
    }
    std::env::temp_dir().join("rpv-screenshots")
}

/// The start screen's keys: Enter or space continues, `Ctrl+O` opens the picker, `s`/`,` opens
/// Settings, `?`/`F1` opens shortcuts, `f` and Esc as while playing; the others wait for a file.
#[cfg(test)]
fn home_key_action(key: Key<&str>) -> Option<KeyAction> {
    home_key_action_with(
        key,
        winit::keyboard::ModifiersState::empty(),
        rpv::ui::Panel::None,
    )
}

fn home_key_action_with(
    key: Key<&str>,
    mods: winit::keyboard::ModifiersState,
    panel: rpv::ui::Panel,
) -> Option<KeyAction> {
    use KeyAction::*;
    let panel_open = panel != rpv::ui::Panel::None;
    Some(match key {
        Key::Named(NamedKey::Escape) if panel_open => ClosePanel,
        Key::Named(NamedKey::F1) => Panel(rpv::ui::Panel::Help),
        Key::Named(NamedKey::ArrowDown) if panel.holds_controls() => Scroll(1),
        Key::Named(NamedKey::ArrowUp) if panel.holds_controls() => Scroll(-1),
        Key::Named(NamedKey::Enter | NamedKey::Space) if !panel_open => Continue,
        Key::Named(NamedKey::Escape) => ExitFullscreen,
        Key::Character("?") => Panel(rpv::ui::Panel::Help),
        Key::Character(c) => match c.to_ascii_lowercase().as_str() {
            "o" if mods.control_key() => OpenPicker,
            "s" | "," => Panel(rpv::ui::Panel::Settings),
            "q" => Quit,
            "f" => Fullscreen,
            _ => return None,
        },
        _ => return None,
    })
}

/// mpv's keys for what the player does, plus `Tab` (tracks), `i`/`I` (information), `s`
/// (settings), `z`/`x`/`Shift+Z` (subtitle delay), `Ctrl+-`/`=`/`0` (audio delay), `.`/`,`
/// (frame step), `[`/`]`/`Backspace` (speed), `PageUp`/`PageDown` (chapters), `?`/`F1`
/// (shortcuts), `Shift+S`/`Ctrl+Shift+S` (screenshots), `Shift+B` (A/B curtain), `o`/`t`/`l`/`a`,
/// `Ctrl+O` (open a file) and `Ctrl+R` (reset overrides).
#[cfg(test)]
fn key_action(key: Key<&str>, panel: rpv::ui::Panel, counting_down: bool) -> Option<KeyAction> {
    key_action_with(
        key,
        winit::keyboard::ModifiersState::empty(),
        panel,
        counting_down,
    )
}

fn key_action_with(
    key: Key<&str>,
    mods: winit::keyboard::ModifiersState,
    panel: rpv::ui::Panel,
    counting_down: bool,
) -> Option<KeyAction> {
    use KeyAction::*;
    let panel_open = panel != rpv::ui::Panel::None;
    if mods.control_key() {
        match key {
            Key::Named(NamedKey::ArrowLeft) => return Some(SubSeek(-1)),
            Key::Named(NamedKey::ArrowRight) => return Some(SubSeek(1)),
            Key::Character(c) => {
                return match c.to_ascii_lowercase().as_str() {
                    "-" | "_" => Some(AudioDelay(-50)),
                    "=" | "+" => Some(AudioDelay(50)),
                    "0" => Some(AudioDelayReset),
                    "s" if mods.shift_key() => Some(Screenshot(true)),
                    "o" => Some(OpenPicker),
                    "r" if !mods.shift_key() => Some(ResetOverrides),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    if mods.alt_key() && !mods.control_key() {
        return match key {
            Key::Character(c) if c.to_ascii_lowercase().as_str() == "j" => {
                Some(CycleSecondarySubtitle)
            }
            _ => None,
        };
    }
    Some(match key {
        Key::Named(NamedKey::Escape) if panel_open => ClosePanel,
        Key::Named(NamedKey::F1) => Panel(rpv::ui::Panel::Help),
        Key::Named(NamedKey::ArrowDown) if panel.holds_controls() => Scroll(1),
        Key::Named(NamedKey::ArrowUp) if panel.holds_controls() => Scroll(-1),
        Key::Named(NamedKey::Escape) if counting_down => CancelNext,
        Key::Named(NamedKey::Escape) => ExitFullscreen,
        Key::Named(NamedKey::Space) => Pause,
        Key::Named(NamedKey::ArrowLeft) => Seek(-5),
        Key::Named(NamedKey::ArrowRight) => Seek(5),
        Key::Named(NamedKey::ArrowDown) => Seek(-60),
        Key::Named(NamedKey::ArrowUp) => Seek(60),
        Key::Named(NamedKey::Tab) => Panel(rpv::ui::Panel::Tracks),
        Key::Named(NamedKey::Backspace) => SpeedReset,
        Key::Named(NamedKey::PageUp) => Chapter(1),
        Key::Named(NamedKey::PageDown) => Chapter(-1),
        Key::Character("?") => Panel(rpv::ui::Panel::Help),
        Key::Character(c) => match c.to_ascii_lowercase().as_str() {
            "q" => Quit,
            "p" => Pause,
            "#" => CycleAudio,
            "j" => CycleSubtitle,
            "v" => ToggleSubtitles,
            "u" => ToggleInterp,
            "m" => Mute,
            "9" => Volume(-1),
            "0" => Volume(1),
            ">" => Next,
            "<" => Prev,
            "f" => Fullscreen,
            "i" => Panel(rpv::ui::Panel::Info),
            "s" if mods.shift_key() => Screenshot(false),
            "s" => Panel(rpv::ui::Panel::Settings),
            "b" if mods.shift_key() => AbCurtain,
            "o" => HudPin,
            "t" => OnTop,
            "l" => Loop,
            "a" => CycleAspect,
            "z" if mods.shift_key() => SubDelayReset,
            "z" => SubDelay(-100),
            "x" => SubDelay(100),
            "g" if mods.shift_key() => SubScale(-5),
            "g" => SubScale(5),
            "r" if mods.shift_key() => SubOffset(-2),
            "r" => SubOffset(2),
            "." => FrameStep(1),
            "," => FrameStep(-1),
            "[" => SpeedStep(-10),
            "]" => SpeedStep(10),
            _ => return None,
        },
        _ => return None,
    })
}

/// Resize edge/corner hit zone inside a frameless non-maximized window (physical pixels).
fn resize_direction((x, y): (f32, f32), (w, h): (u32, u32), scale: f64) -> Option<ResizeDirection> {
    if w == 0 || h == 0 {
        return None;
    }
    let scale = scale.max(1.0) as f32;
    let edge = 7.0 * scale;
    let corner = 14.0 * scale;
    let (w, h) = (w as f32, h as f32);
    let on_edge = x < edge || x >= w - edge || y < edge || y >= h - edge;
    if !on_edge {
        return None;
    }
    let left = x < corner;
    let right = x >= w - corner;
    let top = y < corner;
    let bottom = y >= h - corner;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        _ => ResizeDirection::South,
    })
}

fn resize_cursor(dir: Option<ResizeDirection>) -> CursorIcon {
    match dir {
        Some(ResizeDirection::North) => CursorIcon::NResize,
        Some(ResizeDirection::South) => CursorIcon::SResize,
        Some(ResizeDirection::East) => CursorIcon::EResize,
        Some(ResizeDirection::West) => CursorIcon::WResize,
        Some(ResizeDirection::NorthEast) => CursorIcon::NeResize,
        Some(ResizeDirection::NorthWest) => CursorIcon::NwResize,
        Some(ResizeDirection::SouthEast) => CursorIcon::SeResize,
        Some(ResizeDirection::SouthWest) => CursorIcon::SwResize,
        None => CursorIcon::Default,
    }
}

/// Whether a window's physical size fills its monitor (accounting for panels/gaps and 90° rotation).
#[cfg_attr(windows, allow(dead_code))]
fn fills_monitor(inner: (u32, u32), monitor: (u32, u32)) -> bool {
    let (iw, ih) = (u64::from(inner.0), u64::from(inner.1));
    let (mw, mh) = (u64::from(monitor.0), u64::from(monitor.1));
    if mw == 0 || mh == 0 {
        return true;
    }
    let normal = iw * 100 >= mw * 90 && ih * 100 >= mh * 85;
    let rotated = iw * 100 >= mh * 90 && ih * 100 >= mw * 85;
    normal || rotated
}

/// Whether a window is actually maximized (Hyprland sends MAXIMIZED state on small floating windows too).
fn window_is_maximized(w: &Window) -> bool {
    #[cfg(windows)]
    {
        w.is_maximized()
    }
    #[cfg(not(windows))]
    {
        if !w.is_maximized() {
            return false;
        }
        let Some(mon) = w
            .current_monitor()
            .or_else(|| w.available_monitors().next())
        else {
            return true;
        };
        let inner = w.inner_size();
        let m = mon.size();
        fills_monitor((inner.width, inner.height), (m.width, m.height))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MonitorKey {
    name: Option<String>,
    refresh_mhz: Option<u32>,
    size: (u32, u32),
    position: (i32, i32),
    #[cfg(windows)]
    hmonitor: isize,
}

impl MonitorKey {
    fn from_handle(m: &winit::monitor::MonitorHandle) -> Self {
        #[cfg(windows)]
        use winit::platform::windows::MonitorHandleExtWindows;
        let sz = m.size();
        let pos = m.position();
        Self {
            name: m.name(),
            refresh_mhz: m.refresh_rate_millihertz(),
            size: (sz.width, sz.height),
            position: (pos.x, pos.y),
            #[cfg(windows)]
            hmonitor: m.hmonitor(),
        }
    }
}

/// Returns true only when transitioning from one known monitor to a different one
/// (never on initial `None -> Some` setup).
fn monitor_changed(prev: &mut Option<MonitorKey>, next: Option<MonitorKey>) -> bool {
    let changed = matches!((prev.as_ref(), next.as_ref()), (Some(a), Some(b)) if a != b);
    if next.is_some() {
        *prev = next;
    }
    changed
}

/// Whether a paused frame may skip presentation: a panel under VRR still needs refreshes so it
/// does not drop to its floor and blink black, focused or not (with the mouse on the other
/// monitor the fullscreen player is unfocused yet shown, and Hyprland keeps VRR on).
fn paused_hold_still(paused: bool, vrr: bool) -> bool {
    paused && !vrr
}

/// The items of `overlay` when it was packed for the window `gpu` draws.
fn overlay_on<'a>(gpu: &gpu::Gpu, overlay: Option<&'a rpv::overlay::Overlay>) -> Option<&'a [u32]> {
    overlay
        .filter(|o| o.size == (gpu.extent().width, gpu.extent().height))
        .map(|o| o.words.as_slice())
}

/// Whether `about_to_wait` can sleep indefinitely until the next window event without requesting
/// a redraw.
#[allow(clippy::too_many_arguments)]
fn should_sleep_idle(
    minimized: bool,
    occluded: bool,
    paused: bool,
    focused: bool,
    on_home: bool,
    gpu_still: bool,
    pending_work: bool,
    woken: bool,
) -> bool {
    if minimized || (occluded && paused) {
        return true;
    }
    !woken && gpu_still && !focused && (paused || on_home) && !pending_work
}

fn sub_style_ass_choice(choice: Option<u8>, current: bool) -> bool {
    match choice {
        Some(i) => i == 0,
        None => !current,
    }
}

fn sub_adjusts_for(
    settings: &rpv::settings::Settings,
) -> (rpv::sub_style::SubAdjust, rpv::sub_style::SubAdjust) {
    let primary = rpv::sub_style::SubAdjust {
        scale_pct: settings.sub_scale,
        offset_pct: settings.sub_offset,
        alpha_scale: 255,
        subtle_tint: false,
    };
    let secondary = match settings.sub_secondary_mode {
        rpv::settings::SubSecondaryMode::Same => primary,
        rpv::settings::SubSecondaryMode::Smaller => rpv::sub_style::SubAdjust {
            scale_pct: ((u32::from(settings.sub_scale) * 85 + 50) / 100).clamp(50, 200) as u16,
            ..primary
        },
        rpv::settings::SubSecondaryMode::Subtle => rpv::sub_style::SubAdjust {
            scale_pct: ((u32::from(settings.sub_scale) * 82 + 50) / 100).clamp(50, 200) as u16,
            alpha_scale: 204,
            subtle_tint: true,
            ..primary
        },
    };
    (primary, secondary)
}

impl App {
    fn fail(&mut self, el: &ActiveEventLoop, e: impl std::fmt::Display) {
        self.error = Some(e.to_string());
        self.exit_requested_at.get_or_insert_with(Instant::now);
        el.exit();
    }

    /// Where the open file is: its time and tracks.
    fn position(&self) -> Option<rpv::controls::Position> {
        let (path, p) = (self.opts.file.as_ref()?, self.playback.as_ref()?);
        Some(rpv::controls::Position {
            path: path.clone(),
            seconds: p.presentation_position().max(0.0),
            audio_idx: p.audio_index.map_or(-1, |i| i as i32),
            sub_idx: p.saved_subtitle(),
            up_next: false,
        })
    }
    /// The open file, and how to open it again just as it is now.
    fn here(&self) -> Option<(std::path::PathBuf, Start)> {
        let position = self.position()?;
        Some((
            position.path.clone(),
            Start::At {
                paused: self.paused,
                subtitles: self.playback.as_ref()?.subtitles_visible,
                sidecar: Some(self.playback.as_ref()?.sidecar_shown),
                position,
            },
        ))
    }
    fn checkpoint_position(&mut self) {
        let now = Instant::now();
        if self.opts.automated()
            || self.home.is_some()
            || self.fit_screen.is_some()
            || self.pending_open.is_some()
            || self.preroll
            || (self.paused && !self.checkpoint.pause_due)
            || self
                .playback
                .as_ref()
                .is_none_or(|p| p.seeking().is_some() || p.current.is_none())
            || !self.checkpoint.due(now)
        {
            return;
        }
        if let (Some(position), Some(p)) = (self.position(), &self.playback) {
            self.checkpoint.submit(
                rpv::controls::state_path(),
                position,
                p.duration().map(|d| d.as_secs_f64()),
                now,
            );
        }
    }
    fn save_position(&mut self) {
        self.checkpoint.flush();
        if self.opts.automated()
            || self.home.is_some()
            || self.fit_screen.is_some()
            || self.pending_open.is_some()
        {
            return;
        }
        let (Some(position), Some(p)) = (self.position(), &self.playback) else {
            return;
        };
        let duration = p.duration().map(|d| d.as_secs_f64());
        if let Err(e) =
            rpv::controls::save_playback_position(&rpv::controls::state_path(), &position, duration)
        {
            eprintln!("rpv: salvando posição: {e}");
            return;
        }
        // The intro has no picture to save, and a finished file leaves the start screen.
        if p.current.is_some() && !duration.is_some_and(|d| position.seconds >= 0.95 * d) {
            self.keep_picture(&position.path);
        }
    }
    /// Keeps the picture on screen as the last frame seen of `video`, for its card on the
    /// start screen. Only the image-quality path has the picture in host-readable RGBA8.
    fn keep_picture(&mut self, video: &std::path::Path) {
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let overlay = overlay_on(gpu, self.overlay.as_deref());
        let cleaned = gpu.clean_encoded(true, overlay);
        let rgb = match cleaned.and_then(|()| gpu.encoded_thumbnail()) {
            Ok(Some(rgb)) => rgb,
            Ok(None) => match gpu.encoded_picture() {
                Ok(Some((rgba, [width, height]))) => {
                    rpv::controls::picture_of(&rgba, width, height)
                }
                Ok(None) => return,
                Err(e) => return eprintln!("rpv: quadro para a tela inicial: {e}"),
            },
            Err(e) => return eprintln!("rpv: quadro para a tela inicial: {e}"),
        };
        self.thumbnail_save.join();
        let path = video.to_path_buf();
        if let Ok(handle) = std::thread::Builder::new()
            .name("rpv-thumb".into())
            .spawn(move || {
                if let Err(e) = rpv::controls::save_picture(&path, &rgb) {
                    eprintln!("rpv: quadro para a tela inicial: {e}");
                }
            })
        {
            self.thumbnail_save.0 = Some(handle);
        }
    }
    fn seek_by(&mut self, el: &ActiveEventLoop, delta: f64) {
        // Repeated arrows add up from the target still decoding, not from the old picture.
        let Some((origin, target)) = self.playback.as_ref().map(|p| {
            let from = p.presentation_position();
            // Like mpv's arrows: a CPU-decoded file lands on a keyframe instead of decoding a GOP.
            let target = p
                .demux
                .snap_keyframe(from, from + delta)
                .unwrap_or(from + delta);
            let stable = stable_seek_position(p, None).or(self.stable_seek_us);
            let origin = ArrowSeek::origin(self.arrow_seek, p.command_generation(), stable);
            (origin, target)
        }) else {
            return;
        };
        self.seek_to(el, target);
        if let (Some(from_us), Some(p)) = (origin, &self.playback)
            && self.pending_open.is_none()
            && p.seeking().is_some()
        {
            self.arrow_seek = Some(ArrowSeek {
                generation: p.command_generation(),
                from_us,
                landed: false,
            });
        }
    }
    fn clear_arrow_seek(&mut self) {
        self.arrow_seek = None;
        if matches!(self.ui.notice, Some((rpv::ui::Notice::Seek(_), _))) {
            self.ui.notice = None;
        }
    }
    fn clear_audio_fallback(&mut self) {
        self.session.audio_fallback_pending = false;
        if matches!(self.ui.notice, Some((rpv::ui::Notice::AudioFallback, _))) {
            self.ui.notice = None;
        }
    }
    fn reset_deinterlace(&mut self) {
        self.comb_tracker.reset();
        self.deint_second_field = false;
        self.deint_was_bob = false;
        self.deint_last_frame_id = None;
        self.deint_gpu_probe_seq = 0;
        if let Some(gpu) = &mut self.gpu {
            gpu.reset_deinterlacer();
        }
    }
    fn seek_to(&mut self, el: &ActiveEventLoop, time: f64) {
        self.seek_to_inner(el, time, false);
    }
    fn seek_to_inner(&mut self, el: &ActiveEventLoop, time: f64, use_prepared_fit_return: bool) {
        self.clear_arrow_seek();
        // The viewer's own seek ends the measuring screen where they chose.
        let screen = self.fit_screen.take();
        self.bg_click.clear_pending_pause();
        self.selection_clock.reset();
        self.pace.reset();
        self.interp.reset();
        self.reset_deinterlace();
        self.info_panel = None;
        self.seek_resume_pending = false;
        self.fit_return_generation = None;
        let time = time.max(0.0);
        let seek = self.playback.as_mut().map(|p| {
            // An audio seek resets its clock before landing, while the cover keeps the same PTS.
            self.stable_seek_us = stable_seek_position(p, None).or(self.stable_seek_us);
            if let Some(screen) = &screen {
                if use_prepared_fit_return {
                    let result = p.rewind_after_fit(time, screen.muted);
                    if result.is_ok() && p.seeking().is_some() {
                        self.fit_return_generation = Some(p.command_generation());
                    }
                    result
                } else {
                    p.seek_async_after_fit(time, screen.muted)
                }
            } else {
                p.seek_async(time)
            }
        });
        if let Some(screen) = screen {
            eprintln!(
                "rpv: fit: screen off at {:.1} s, muted={}",
                screen.since.elapsed().as_secs_f64(),
                self.playback.as_ref().is_some_and(|p| p.audio.level().1)
            );
        }
        if let Some(seek) = seek {
            if let Err(e) = seek {
                self.fail(el, e);
            } else {
                eprintln!("rpv: busca={time:.3}");
                if let Some(mc) = &self.media_control {
                    mc.notify_seeked((time.max(0.0) * 1e6).round() as i64);
                }
            }
        }
        if let Some(g) = &mut self.gpu {
            g.video_pts = None;
        }
    }
    fn toggle_pause(&mut self) {
        self.bg_click.clear_pending_pause();
        self.selection_clock.reset();
        self.pace.reset();
        self.paused = !self.paused;
        if self.paused {
            self.seek_resume_pending = false;
        }
        // The redraw also prepares the first picture before resuming a paused introduction.
        if let Some(media) = &mut self.playback
            && media.seeking().is_none()
            && (!self.preroll || self.paused && media.leading_audio())
        {
            media.audio.pause(self.paused);
        }
        if self.paused {
            self.checkpoint.pause_due = true;
            self.checkpoint_position();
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
    fn is_maximized(&self) -> bool {
        self.window.as_ref().is_some_and(window_is_maximized)
    }
    fn window_resize_dir(&self, pos: (f32, f32)) -> Option<ResizeDirection> {
        let w = self.window.as_ref()?;
        if w.fullscreen().is_some() || self.is_maximized() {
            return None;
        }
        let size = w.inner_size();
        resize_direction(pos, (size.width, size.height), w.scale_factor())
    }
    fn set_cursor_icon(&mut self, icon: CursorIcon) {
        if icon != self.cursor_icon
            && let Some(w) = &self.window
        {
            w.set_cursor(icon);
            self.cursor_icon = icon;
        }
    }
    fn is_minimized(&self) -> bool {
        self.window.as_ref().is_some_and(|w| {
            w.is_minimized() == Some(true)
                || w.inner_size().width == 0
                || w.inner_size().height == 0
        })
    }
    fn toggle_night_mode(&mut self) {
        self.settings.night_mode = !self.settings.night_mode;
        if let Some(p) = &mut self.playback {
            p.audio.set_night_mode(self.settings.night_mode);
        }
        if !self.opts.automated()
            && let Err(e) = rpv::settings::save(
                &self.settings_path,
                &[(
                    rpv::settings::Key::NightMode,
                    self.settings.value(rpv::settings::Key::NightMode),
                )],
            )
        {
            eprintln!("rpv: salvando modo noite: {e}");
        }
        self.ui.notify(
            rpv::ui::Notice::NightMode(self.settings.night_mode),
            Instant::now(),
        );
        self.woken = true;
    }
    fn sync_media_control(&mut self, now: Instant) {
        let Some(mc) = &self.media_control else {
            return;
        };
        let status = if self.home.is_some() || self.playback.is_none() {
            rpv::media_control::PlaybackStatus::Stopped
        } else if self.paused {
            rpv::media_control::PlaybackStatus::Paused
        } else {
            rpv::media_control::PlaybackStatus::Playing
        };
        let (title, subtitle) = if let Some(file) = &self.ui_file {
            if let Some(t) = file.episode.titulo.clone() {
                (t, file.episode.serie.clone())
            } else if let Some(s) = file.episode.serie.clone() {
                (s, None)
            } else {
                (
                    self.opts
                        .file
                        .as_deref()
                        .and_then(|p| p.file_stem())
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "rpv".into()),
                    None,
                )
            }
        } else {
            (
                self.opts
                    .file
                    .as_deref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "rpv".into()),
                None,
            )
        };
        let track_id = if self.playback.is_some() {
            format!("/org/mpris/MediaPlayer2/Track/{}", self.open_gen)
        } else {
            "/org/mpris/MediaPlayer2/TrackList/NoTrack".into()
        };
        let duration_us = self
            .playback
            .as_ref()
            .and_then(|p| p.duration())
            .map_or(0, |d| (d.as_secs_f64().max(0.0) * 1e6).round() as i64);
        let position_us = self
            .position()
            .map_or(0, |p| (p.seconds.max(0.0) * 1e6).round() as i64);
        let volume = self
            .playback
            .as_ref()
            .map(|p| p.audio.level())
            .or(self.level)
            .map_or(1.0, |(v, muted)| if muted { 0.0 } else { f64::from(v) });
        let (can_go_next, can_go_previous) = if self.queue.is_multi() {
            (
                self.queue.adjacent(1).is_some(),
                self.queue.adjacent(-1).is_some(),
            )
        } else {
            let has = self.playback.is_some();
            (has, has)
        };
        let can_seek = self.playback.as_ref().and_then(|p| p.duration()).is_some();
        let is_audio = self
            .playback
            .as_ref()
            .is_some_and(rpv::playback::Playback::is_audio_only);
        let snapshot = rpv::media_control::MediaSnapshot {
            status,
            title,
            subtitle,
            track_id,
            duration_us,
            position_us,
            volume,
            rate: self.session.speed,
            can_go_next,
            can_go_previous,
            can_seek,
            is_audio,
        };
        let should_send = match &self.last_media_snapshot {
            None => true,
            Some(prev) => {
                let meta_changed = prev.status != snapshot.status
                    || prev.title != snapshot.title
                    || prev.subtitle != snapshot.subtitle
                    || prev.track_id != snapshot.track_id
                    || prev.duration_us != snapshot.duration_us
                    || (prev.volume - snapshot.volume).abs() > 1e-4
                    || (prev.rate - snapshot.rate).abs() > 1e-4
                    || prev.can_go_next != snapshot.can_go_next
                    || prev.can_go_previous != snapshot.can_go_previous
                    || prev.can_seek != snapshot.can_seek
                    || prev.is_audio != snapshot.is_audio;
                let pos_jumped = (prev.position_us - snapshot.position_us).abs() >= 500_000;
                let tick_due = status == rpv::media_control::PlaybackStatus::Playing
                    && now.duration_since(self.last_media_sync) >= Duration::from_millis(250);
                meta_changed || pos_jumped || tick_due
            }
        };
        if should_send {
            mc.update(&snapshot);
            self.last_media_snapshot = Some(snapshot);
            self.last_media_sync = now;
        }
    }
    fn sync_keep_awake(&mut self) {
        let level = rpv::keep_awake::desired_keep_awake(
            self.opts.automated(),
            self.home.is_some(),
            self.pending_open.is_some(),
            self.playback.is_some(),
            self.playback
                .as_ref()
                .is_some_and(|p| p.video_index == u32::MAX),
            self.paused,
            self.session.stopped_at_end,
            self.is_minimized(),
        );
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if let Some(surface) = &mut self.content_type {
            surface.inhibit(level == rpv::keep_awake::KeepAwakeLevel::DisplayAndSystem);
        }
        self.keep_awake.set(level);
    }
    /// A left click at `(x, y)`: returns whether an interface target handled it.
    fn click(&mut self, el: &ActiveEventLoop, x: f32, y: f32) -> bool {
        use rpv::ui::{Action, LooksPage, Panel};
        let hit = rpv::ui::layout::hit(&self.hits, x, y);
        if self.ui.name_edit.is_some() {
            // A click in the name being typed keeps typing; any other click takes the name.
            let active = self.active_look_index();
            if hit.is_some_and(|h| h.action == Action::Look(active as u8)) {
                return true;
            }
            self.commit_name();
            if hit.is_none() {
                return true;
            }
        }
        let Some(hit) = hit else {
            return false;
        };
        match hit.action {
            Action::Seek => {
                if let Some(d) = self.playback.as_ref().and_then(|p| p.duration()) {
                    let scale = self
                        .window
                        .as_ref()
                        .map_or(1.0, |w| w.scale_factor().max(1.0))
                        as f32;
                    let chapters = self
                        .ui_file
                        .as_ref()
                        .map_or(&[][..], |f| f.chapters.as_slice());
                    let target = self.session.seek_drag.begin(
                        hit.rect,
                        x,
                        d.as_secs_f64(),
                        chapters,
                        scale,
                        Instant::now(),
                    );
                    self.seek_to(el, target);
                }
            }
            Action::Prev => self.adjacent(el, -1),
            Action::Next => self.adjacent(el, 1),
            Action::NextEpisode => self.play_next(el),
            Action::PlayPause => self.toggle_pause(),
            Action::Mute => {
                if let Some(p) = &mut self.playback {
                    p.audio.mute();
                }
            }
            Action::Volume => {
                if let Some(p) = &mut self.playback {
                    let level = rpv::ui::layout::volume_fraction_to_level(hit.fraction(x));
                    p.audio.set_volume(level);
                    self.volume_drag = Some(hit.rect);
                    self.schedule_volume_save(Instant::now());
                    self.ui.notify(rpv::ui::Notice::Volume, Instant::now());
                }
            }
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Tracks => self.ui.toggle(Panel::Tracks),
            Action::Info => self.ui.toggle(Panel::Info),
            Action::Help => self.toggle_panel(Panel::Help),
            Action::Chip(chip) => {
                use rpv::ui::ChipAction;
                match chip {
                    ChipAction::ResetSpeed => {
                        self.set_speed(1.0);
                        self.ui.notify(rpv::ui::Notice::Speed(100), Instant::now());
                    }
                    ChipAction::ResetSubDelay => {
                        self.session.sub_delay_ms = 0;
                        self.ui.notify(rpv::ui::Notice::SubDelay(0), Instant::now());
                    }
                    ChipAction::ResetAudioDelay => {
                        self.session.audio_delay_ms = 0;
                        self.ui
                            .notify(rpv::ui::Notice::AudioDelay(0), Instant::now());
                    }
                    ChipAction::ToggleLoop => {
                        self.session.loop_file = false;
                        self.ui.notify(rpv::ui::Notice::Loop(false), Instant::now());
                    }
                    ChipAction::ToggleOnTop => {
                        self.set_on_top(false);
                        self.ui
                            .notify(rpv::ui::Notice::OnTop(false), Instant::now());
                    }
                    ChipAction::ResetAspect => {
                        self.set_aspect_override(rpv::display_shape::AspectOverride::Auto);
                        self.ui.notify(
                            rpv::ui::Notice::Aspect(rpv::display_shape::AspectOverride::Auto),
                            Instant::now(),
                        );
                    }
                    ChipAction::ExitAb => {
                        self.ab_before_hold = None;
                        if let Some(gpu) = &mut self.gpu {
                            gpu.set_ab_mode(gpu::AbMode::Off);
                        }
                        self.ui.notify(rpv::ui::Notice::Ab(false), Instant::now());
                    }
                    ChipAction::ToggleNightMode => self.toggle_night_mode(),
                }
            }
            Action::ToggleNightMode => self.toggle_night_mode(),
            Action::Settings => self.toggle_panel(Panel::Settings),
            Action::Setting(key, choice) => self.change_setting(el, key, choice),
            Action::Step(key, delta) => self.step_setting(key, delta),
            Action::RememberFolderContent => self.remember_folder_content(el),
            Action::RememberFolderSubAss => self.remember_folder_sub_ass(),
            Action::Audio(index) => {
                if let Err(e) = self.select_audio(index) {
                    eprintln!("rpv: áudio: {e}");
                    self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                }
            }
            Action::Subtitle(index) => {
                if let Err(e) = self.select_subtitle(index) {
                    eprintln!("rpv: legenda: {e}");
                    self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                }
            }
            Action::Sidecar(index) => {
                if let Err(e) = self.select_sidecar(index) {
                    eprintln!("rpv: legenda externa: {e}");
                    self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                }
            }
            Action::SecondarySubtitle(index) => {
                if let Err(e) = self.toggle_secondary_subtitle(index) {
                    eprintln!("rpv: legenda secundária: {e}");
                    self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                } else {
                    self.ui
                        .notify(rpv::ui::Notice::SecondarySubtitle, Instant::now());
                }
            }
            Action::SecondarySidecar(index) => {
                if let Err(e) = self.toggle_secondary_sidecar(index) {
                    eprintln!("rpv: legenda secundária: {e}");
                    self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                } else {
                    self.ui
                        .notify(rpv::ui::Notice::SecondarySubtitle, Instant::now());
                }
            }
            Action::ClosePanel => self.ui.close(),
            Action::Minimize => {
                if let Some(w) = &self.window {
                    w.set_minimized(true);
                }
            }
            Action::Maximize => {
                let max = self.is_maximized();
                if let Some(w) = &self.window {
                    if w.fullscreen().is_some() {
                        w.set_fullscreen(None);
                    } else {
                        w.set_maximized(!max);
                    }
                }
            }
            Action::Close => {
                self.exit_requested_at.get_or_insert_with(Instant::now);
                el.exit();
            }
            Action::Section(i) => self.ui.open_section(i),
            Action::UpdateCheck => self.updater.check_now(),
            Action::UpdateApply => self.updater.start_install(),
            Action::UpdateDismiss => self.ui.update_dismissed = true,
            Action::Inside | Action::Scroll(..) | Action::ScrollFonts(..) => {}
            Action::ScrollFontsTrack(max) => {
                let frac = ((y - hit.rect.y as f32) / hit.rect.h.max(1) as f32).clamp(0.0, 1.0);
                self.ui.font_scroll = (frac * max as f32).round();
                self.font_drag = Some((hit.rect, max as f32));
            }
            Action::Looks => self.ui.open_looks(LooksPage::Open),
            Action::LooksBack => self.ui.open_looks(LooksPage::Closed),
            Action::Fonts if self.ui.looks == LooksPage::Fonts => {
                let next = if self.is_one_column() {
                    LooksPage::Closed
                } else {
                    LooksPage::Open
                };
                self.ui.open_looks(next);
            }
            Action::Fonts => {
                if self.font_families.is_none() && self.font_scan.is_none() {
                    let attachments = self.subtitle_attachments.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    let _ = std::thread::Builder::new()
                        .name("rpv-font-scan".into())
                        .spawn(move || {
                            let started = Instant::now();
                            let families =
                                rpv_text::catalog::Catalog::discover_shared(&attachments, None)
                                    .families();
                            eprintln!(
                                "rpv: {} fontes lidas em {:.0} ms",
                                families.len(),
                                started.elapsed().as_secs_f64() * 1000.0
                            );
                            let _ = tx.send(families);
                        });
                    self.font_scan = Some(rx);
                }
                self.ui.open_looks(LooksPage::Fonts);
            }
            Action::Look(i) => {
                if let Some(look) = self.looks().get(usize::from(i)) {
                    let name = look.name.clone();
                    self.activate_look(&name);
                }
            }
            Action::Field(field, i) => self.change_field(el, field, i),
            Action::Family(i) => {
                // The list stays where it is, not centred on the new font.
                if let Some((_, now)) = rpv::ui::layout::font_room(&self.hits, None) {
                    self.ui.font_scroll = now;
                }
                let Some(family) = self
                    .font_families
                    .as_ref()
                    .and_then(|f| f.get(usize::from(i)))
                    .cloned()
                else {
                    return true;
                };
                self.select_font_family(family);
            }
            Action::LookOp(op) => self.look_op(op),
            Action::Continue => self.open_recent(0),
            Action::OpenRecent(i) => self.open_recent(i),
            Action::OpenPicker => self.open_picker(),
        }
        true
    }
    /// Opens unfinished file `i` of the start screen where it was left; the newest one is
    /// already open (or opening) behind the screen and only starts playing.
    fn open_recent(&mut self, i: usize) {
        self.queue = rpv::playlist::Queue::default();
        let Some(home) = &self.home else {
            return;
        };
        let Some(position) = home.position_at(i) else {
            return;
        };
        if i == 0
            && let Some(pending) = &mut self.pending_open
            && pending.path == position.path
        {
            pending.saved_home = self.home.take();
            pending.override_start = Some(Start::At {
                position: position.clone(),
                paused: false,
                subtitles: true,
                sidecar: None,
            });
            self.overlay = None;
            self.hits.clear();
            self.overlay_key = rpv::overlay::OverlayKey::Empty;
            if let Some(gpu) = &mut self.gpu {
                gpu.overlay_changed();
            }
            if let Some(w) = &self.window {
                w.set_title(&window_title(&position.path));
            }
            eprintln!("rpv: continuar {}", position.path.display());
            return;
        }
        if i == 0 && self.playback.is_some() && self.opts.file.as_ref() == Some(&position.path) {
            self.home = None;
            self.overlay = None;
            self.hits.clear();
            self.overlay_key = rpv::overlay::OverlayKey::Empty;
            if let Some(gpu) = &mut self.gpu {
                gpu.overlay_changed();
            }
            if let Some(w) = &self.window {
                w.set_title(&window_title(&position.path));
            }
            if let Some(p) = &mut self.playback {
                p.restore_subtitle(position.sub_idx);
                if position.sub_idx == -1 {
                    p.subtitles_visible = true;
                }
            }
            if self.paused {
                self.toggle_pause();
            }
            eprintln!("rpv: continuar {}", position.path.display());
            return;
        }
        let start = Start::At {
            position: position.clone(),
            paused: false,
            subtitles: true,
            sidecar: None,
        };
        self.open_from_home(position.path, start);
    }
    /// Opens `path` from the start screen; if it fails, the screen stays.
    fn open_from_home(&mut self, path: std::path::PathBuf, start: Start) {
        let home = self.home.take();
        self.overlay = None;
        self.hits.clear();
        self.overlay_key = rpv::overlay::OverlayKey::Empty;
        if let Some(gpu) = &mut self.gpu {
            gpu.overlay_changed();
        }
        if !self.opts.automated() {
            if let Some(w) = &self.window {
                w.set_title(&window_title(&path));
            }
            self.spawn_open(path, start, home, false);
            return;
        }
        if let Err(e) = self.open(path, start) {
            eprintln!("rpv: {e}");
            self.home = home;
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
        }
    }
    /// Opens the system's file picker without stopping the player; the chosen file opens when
    /// the answer comes.
    fn open_picker(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let (send, receive) = std::sync::mpsc::channel();
        let title = rpv::ui::Msg::OpenFile.text(self.ui_lang);
        let media_label = rpv::ui::Msg::FileFilterMedia.text(self.ui_lang);
        let all_label = rpv::ui::Msg::FileFilterAll.text(self.ui_lang);
        std::thread::spawn(move || {
            let _ = send.send(pick_file(title, media_label, all_label));
        });
        let fullscreen = self
            .window
            .as_ref()
            .is_some_and(|w| w.fullscreen().is_some());
        self.picker = Some((receive, fullscreen));
    }
    /// The picker's answer, once it comes.
    fn picked_file(&mut self) {
        let Some((receive, fullscreen)) = &self.picker else {
            return;
        };
        let path = match receive.try_recv() {
            Ok(path) => path,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        if *fullscreen && let Some(w) = &self.window {
            w.set_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        self.picker = None;
        if let Some(path) = path {
            // `Ctrl+O` works over an open panel too, which would stay over the new file.
            self.ui.close();
            if rpv::playlist::is_playlist_path(&path) {
                self.open_playlist_path(&path);
            } else {
                self.queue = rpv::playlist::Queue::default();
                self.play_chosen(path);
            }
        }
    }
    fn open_playlist_path(&mut self, path: &std::path::Path) {
        let resolved = resolve_cli_path(path);
        let q = rpv::playlist::Queue::from_inputs(&[resolved]);
        let Some(first) = q.current().map(std::path::Path::to_path_buf) else {
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
            return;
        };
        self.queue = q;
        self.play_chosen_keep_queue(first);
    }
    /// Files dragged over the window: the drop screen names the episode a drop would open,
    /// once known.
    fn drag_over(&mut self, file: Option<&std::path::Path>) {
        self.dragging = Some(file.map(rpv::ui::episode::of_path));
    }
    /// Files let go over the window: a subtitle file loads onto the playing video without
    /// reopening it; otherwise `file` (playable file or first episode of a folder) opens.
    fn drop_file(&mut self, file: Option<std::path::PathBuf>) {
        self.dragging = None;
        if let Some(path) = file {
            if rpv::subtitle::is_subtitle_path(&path) {
                if let Some(p) = &mut self.playback {
                    match p.load_sidecar(&path) {
                        Ok(()) => {
                            self.subtitle_revision = None;
                            self.subtitle_scene = None;
                            self.subtitle_source = None;
                            self.main_style = Default::default();
                            self.secondary_subtitle_source = None;
                            self.secondary_main_style = Default::default();
                            self.subtitle_ready = false;
                            self.ui_file = None;
                            self.overlay_key = rpv::overlay::OverlayKey::Empty;
                            self.woken = true;
                            self.ui.notify(rpv::ui::Notice::Subtitle, Instant::now());
                        }
                        Err(e) => {
                            eprintln!("rpv: dropped subtitle ignored ({}): {e}", path.display());
                            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
                        }
                    }
                }
                return;
            }
            if rpv::playlist::is_playlist_path(&path) {
                self.open_playlist_path(&path);
                return;
            }
            self.queue = rpv::playlist::Queue::default();
            self.play_chosen(path);
        }
    }
    /// Opens a file the user chose with the picker or a drop.
    fn play_chosen(&mut self, path: std::path::PathBuf) {
        self.play_chosen_keep_queue(path);
    }
    fn play_chosen_keep_queue(&mut self, path: std::path::PathBuf) {
        let Ok(path) = path.canonicalize() else {
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
            return;
        };
        if self.home.is_some() {
            self.open_from_home(path, Start::Saved);
        } else {
            self.save_position();
            if !self.opts.automated() {
                self.spawn_open(path, Start::Saved, None, false);
            } else if let Err(e) = self.open(path, Start::Saved) {
                eprintln!("rpv: {e}");
                self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
            }
        }
    }
    /// Plays audio stream `index`, through the same media command as `#`.
    fn select_audio(&mut self, index: u32) -> rpv_core::Result<()> {
        let Some(p) = &mut self.playback else {
            return Ok(());
        };
        if p.audio_index == Some(index) {
            return Ok(());
        }
        p.select_audio(index)?;
        self.clear_audio_fallback();
        self.selection_clock.reset();
        self.pace.reset();
        self.interp.reset();
        self.reset_deinterlace();
        self.log_tracks();
        Ok(())
    }
    /// Shows subtitle stream `index`, or none, through the same media command as `j`.
    fn select_subtitle(&mut self, index: Option<u32>) -> rpv_core::Result<()> {
        let Some(p) = &mut self.playback else {
            return Ok(());
        };
        if index.is_none() && p.has_secondary_subtitle() {
            p.clear_secondary_subtitle()?;
        }
        let same = p.subtitle_index == index;
        if same && !p.sidecar_shown && (p.subtitles_visible || index.is_none()) {
            self.log_tracks();
            return Ok(());
        }
        p.subtitles_visible = true;
        // Right after opening, the preferred track still decodes under the file beside the
        // video: going back to it flips the flag alone.
        p.sidecar_shown = false;
        if !same {
            p.select_subtitle(index)?;
        }
        self.log_tracks();
        Ok(())
    }
    /// Toggles embedded subtitle `index` as the secondary subtitle.
    fn toggle_secondary_subtitle(&mut self, index: Option<u32>) -> rpv_core::Result<()> {
        let Some(p) = &mut self.playback else {
            return Ok(());
        };
        let is_same = index.is_some()
            && p.secondary_subtitle_index == index
            && p.active_secondary_sidecar_index().is_none();
        if index.is_none() || is_same {
            p.clear_secondary_subtitle()?;
        } else {
            p.select_secondary_subtitle(index)?;
            if p.has_secondary_subtitle() {
                p.subtitles_visible = true;
            }
        }
        self.log_tracks();
        Ok(())
    }
    /// Toggles external sidecar `index` as the secondary subtitle.
    fn toggle_secondary_sidecar(&mut self, index: usize) -> rpv_core::Result<()> {
        let Some(p) = &mut self.playback else {
            return Ok(());
        };
        if p.active_secondary_sidecar_index() == Some(index) {
            p.clear_secondary_subtitle()?;
        } else {
            p.select_secondary_sidecar(index)?;
            if p.has_secondary_subtitle() {
                p.subtitles_visible = true;
            }
        }
        self.log_tracks();
        Ok(())
    }
    /// Shows the external subtitle file at `index` beside the video.
    fn select_sidecar(&mut self, index: usize) -> rpv_core::Result<()> {
        let Some(p) = &mut self.playback else {
            return Ok(());
        };
        p.subtitles_visible = true;
        p.select_sidecar(index)?;
        self.log_tracks();
        Ok(())
    }
    fn is_one_column(&self) -> bool {
        let Some(gpu) = &self.gpu else {
            return false;
        };
        let ext = gpu.extent();
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        rpv::ui::layout::is_one_column((ext.width, ext.height), scale)
    }
    fn subtitle_editor_open(&self) -> bool {
        let Some(gpu) = &self.gpu else {
            return self.ui.panel == rpv::ui::Panel::Settings
                && self.ui.looks != rpv::ui::LooksPage::Closed;
        };
        let ext = gpu.extent();
        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        rpv::ui::layout::subtitle_editor_open(&self.ui, (ext.width, ext.height), scale)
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
            let subtitle = if p.subtitles_visible && p.sidecar_shown {
                "arquivo externo".to_owned()
            } else {
                name(p.subtitles_visible.then_some(p.subtitle_index).flatten())
            };
            if p.has_secondary_subtitle() {
                let secondary = if p.active_secondary_sidecar_index().is_some() {
                    "arquivo externo".to_owned()
                } else {
                    name(p.secondary_subtitle_index)
                };
                eprintln!(
                    "rpv: faixas áudio={} legenda={} secundaria={}",
                    name(p.audio_index),
                    subtitle,
                    secondary
                );
            } else {
                eprintln!(
                    "rpv: faixas áudio={} legenda={}",
                    name(p.audio_index),
                    subtitle
                );
            }
        }
    }
    /// What a key does, and the quick notice it leaves on screen.
    fn key(&mut self, el: &ActiveEventLoop, action: KeyAction) {
        use rpv::ui::Notice;
        let notice = match action {
            KeyAction::ClosePanel => {
                if !self.ui.back_in(self.is_one_column()) {
                    self.ui.close();
                }
                None
            }
            KeyAction::ExitFullscreen => {
                if self
                    .gpu
                    .as_ref()
                    .is_some_and(|g| g.ab_mode() != gpu::AbMode::Off)
                {
                    self.ab_before_hold = None;
                    if let Some(gpu) = &mut self.gpu {
                        gpu.set_ab_mode(gpu::AbMode::Off);
                    }
                    return self.ui.notify(Notice::Ab(false), Instant::now());
                }
                if let Some(w) = &self.window
                    && w.fullscreen().is_some()
                {
                    w.set_fullscreen(None);
                }
                None
            }
            KeyAction::Scroll(steps) => {
                if self.ui.looks == rpv::ui::LooksPage::Fonts
                    && let Some((max, now)) = rpv::ui::layout::font_room(&self.hits, None)
                {
                    self.ui
                        .scroll_fonts_by(now, steps as f32 * PANEL_STEP_PX, max);
                } else if let Some(max) = rpv::ui::layout::scroll_room(&self.hits, None) {
                    self.ui.scroll_by(steps as f32 * PANEL_STEP_PX, max);
                }
                None
            }
            KeyAction::Quit => {
                self.exit_requested_at.get_or_insert_with(Instant::now);
                el.exit();
                None
            }
            KeyAction::Pause => {
                self.toggle_pause();
                None
            }
            KeyAction::Seek(seconds) => {
                self.seek_by(el, f64::from(seconds));
                None
            }
            KeyAction::CycleAudio => {
                self.selection_clock.reset();
                self.pace.reset();
                self.interp.reset();
                if let Some(p) = &mut self.playback
                    && let Err(e) = p.cycle_audio()
                {
                    eprintln!("rpv: áudio: {e}");
                    return self.ui.notify(Notice::NotApplied, Instant::now());
                }
                self.clear_audio_fallback();
                self.log_tracks();
                Some(Notice::Audio)
            }
            KeyAction::CycleSubtitle => {
                if let Some(p) = &mut self.playback {
                    if let Err(e) = p.cycle_subtitle() {
                        eprintln!("rpv: legenda: {e}");
                        return self.ui.notify(Notice::NotApplied, Instant::now());
                    }
                    if p.subtitle_index.is_some() || p.sidecar_shown {
                        p.subtitles_visible = true;
                    }
                }
                self.log_tracks();
                Some(Notice::Subtitle)
            }
            KeyAction::CycleSecondarySubtitle => {
                if let Some(p) = &mut self.playback {
                    if let Err(e) = p.cycle_secondary_subtitle() {
                        eprintln!("rpv: legenda secundária: {e}");
                        return self.ui.notify(Notice::NotApplied, Instant::now());
                    }
                    if p.has_secondary_subtitle() {
                        p.subtitles_visible = true;
                    }
                }
                self.log_tracks();
                Some(Notice::SecondarySubtitle)
            }
            KeyAction::ToggleSubtitles => {
                if let Some(p) = &mut self.playback {
                    p.subtitles_visible = !p.subtitles_visible;
                }
                self.log_tracks();
                Some(Notice::Subtitle)
            }
            KeyAction::ToggleInterp => {
                // The panel's path: the engine changes and the choice is written to `rpv.conf`.
                self.change_setting(el, rpv::settings::Key::Interp, None);
                let supported = self
                    .gpu
                    .as_ref()
                    .is_some_and(|g| g.interp_target(self.settings.interp).is_ok());
                Some(Notice::Interp(interp_notice(
                    self.settings.interp,
                    supported,
                    self.interp.unavailable.is_some(),
                )))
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
                    self.schedule_volume_save(Instant::now());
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
                self.toggle_panel(panel);
                None
            }
            KeyAction::CancelNext => {
                self.stop_at_end();
                None
            }
            KeyAction::Continue => {
                self.open_recent(0);
                None
            }
            KeyAction::OpenPicker => {
                self.open_picker();
                None
            }
            KeyAction::SubDelay(delta) => {
                self.session.sub_delay_ms =
                    (self.session.sub_delay_ms + delta).clamp(-30_000, 30_000);
                Some(Notice::SubDelay(self.session.sub_delay_ms))
            }
            KeyAction::SubDelayReset => {
                self.session.sub_delay_ms = 0;
                Some(Notice::SubDelay(0))
            }
            KeyAction::SubSeek(dir) => {
                if let Some(p) = &self.playback {
                    let base_pos = p.seeking().unwrap_or_else(|| p.presentation_position());
                    let sub_pos =
                        (base_pos - f64::from(self.session.sub_delay_ms) / 1000.0).max(0.0);
                    let cue_start =
                        rpv::subtitle::adjacent_cue_start(p.subtitle_cues(), sub_pos, dir).or_else(
                            || {
                                if p.sidecar_shown || !p.subtitles_visible {
                                    return None;
                                }
                                let idx = p.subtitle_index?;
                                let path = self.opts.file.as_deref()?;
                                rpv::subtitle_decode::find_adjacent_cue(path, idx, sub_pos, dir)
                            },
                        );
                    if let Some(cue_start) = cue_start {
                        let target =
                            (cue_start + f64::from(self.session.sub_delay_ms) / 1000.0).max(0.0);
                        self.seek_to(el, target);
                    }
                }
                None
            }
            KeyAction::SubScale(delta) => {
                let next =
                    (i32::from(self.settings.sub_scale) + i32::from(delta)).clamp(50, 200) as u16;
                self.settings.sub_scale = next;
                self.sub_save_due = Some(Instant::now() + std::time::Duration::from_millis(500));
                Some(Notice::SubScale(next))
            }
            KeyAction::SubOffset(delta) => {
                let next =
                    (i32::from(self.settings.sub_offset) + i32::from(delta)).clamp(-20, 20) as i8;
                self.settings.sub_offset = next;
                self.sub_save_due = Some(Instant::now() + std::time::Duration::from_millis(500));
                Some(Notice::SubOffset(next))
            }
            KeyAction::AudioDelay(delta) => {
                self.session.audio_delay_ms =
                    (self.session.audio_delay_ms + delta).clamp(-5_000, 5_000);
                Some(Notice::AudioDelay(self.session.audio_delay_ms))
            }
            KeyAction::AudioDelayReset => {
                self.session.audio_delay_ms = 0;
                Some(Notice::AudioDelay(0))
            }
            KeyAction::FrameStep(dir) => {
                self.step_frame(el, dir);
                None
            }
            KeyAction::SpeedStep(delta_pct) => {
                let current = (self.session.speed * 100.0).round() as i32;
                let next = (current + delta_pct).clamp(25, 400);
                self.set_speed(f64::from(next) / 100.0);
                Some(Notice::Speed(next as u16))
            }
            KeyAction::SpeedReset => {
                self.set_speed(1.0);
                Some(Notice::Speed(100))
            }
            KeyAction::Chapter(dir) => {
                self.jump_chapter(el, dir);
                None
            }
            KeyAction::Screenshot(with_subtitles) => {
                self.take_screenshot(with_subtitles);
                None
            }
            KeyAction::ResetOverrides => {
                self.session.reset_overrides();
                self.set_speed(1.0);
                self.set_aspect_override(rpv::display_shape::AspectOverride::Auto);
                self.ab_before_hold = None;
                if let Some(gpu) = &mut self.gpu {
                    gpu.set_ab_mode(gpu::AbMode::Off);
                }
                Some(Notice::Reset)
            }
            KeyAction::AbCurtain => {
                if self.session.audio_only {
                    None
                } else {
                    let next = match self.gpu.as_ref().map(|g| g.ab_mode()) {
                        Some(gpu::AbMode::Curtain(_)) => gpu::AbMode::Off,
                        _ => gpu::AbMode::Curtain(0.5),
                    };
                    self.ab_before_hold = None;
                    if let Some(gpu) = &mut self.gpu {
                        gpu.set_ab_mode(next);
                    }
                    Some(Notice::Ab(next != gpu::AbMode::Off))
                }
            }
            KeyAction::HudPin => {
                self.ui.hud_pinned = !self.ui.hud_pinned;
                if self.ui.hud_pinned {
                    self.ui.visible_until = Some(Instant::now() + rpv::ui::data::IDLE);
                }
                Some(Notice::HudPin(self.ui.hud_pinned))
            }
            KeyAction::OnTop => {
                self.set_on_top(!self.on_top);
                Some(Notice::OnTop(self.on_top))
            }
            KeyAction::Loop => {
                self.session.loop_file = !self.session.loop_file;
                Some(Notice::Loop(self.session.loop_file))
            }
            KeyAction::CycleAspect => {
                let next = self.session.aspect_override.next();
                self.set_aspect_override(next);
                Some(Notice::Aspect(next))
            }
        };
        if let Some(notice) = notice {
            self.ui.notify(notice, Instant::now());
        }
    }
    fn set_on_top(&mut self, on_top: bool) {
        self.on_top = on_top;
        if let Some(w) = &self.window {
            w.set_window_level(if on_top {
                winit::window::WindowLevel::AlwaysOnTop
            } else {
                winit::window::WindowLevel::Normal
            });
        }
    }
    fn set_aspect_override(&mut self, aspect: rpv::display_shape::AspectOverride) {
        self.session.aspect_override = aspect;
        if let Some(gpu) = &mut self.gpu {
            gpu.set_aspect_override(aspect);
        }
    }
    fn schedule_volume_save(&mut self, now: Instant) {
        if self.opts.automated() {
            return;
        }
        self.volume_save_due = Some(now + Duration::from_millis(500));
    }
    fn flush_volume_save(&mut self) {
        self.volume_save_due = None;
        if self.opts.automated() {
            return;
        }
        let Some((vol, _)) = self
            .playback
            .as_ref()
            .map(|p| p.audio.level())
            .or(self.level)
        else {
            return;
        };
        let vol_u8 = (vol * 100.0).round().clamp(0.0, 150.0) as u8;
        if self.settings.volume == vol_u8 {
            return;
        }
        self.settings.volume = vol_u8;
        if let Err(e) = rpv::settings::save(
            &self.settings_path,
            &[(rpv::settings::Key::Volume, vol_u8.to_string())],
        ) {
            eprintln!("rpv: salvando volume: {e}");
        }
    }
    fn schedule_geometry_save(&mut self, now: Instant) {
        if self.opts.automated() || self.opts.ui_test.is_some() || self.is_minimized() {
            return;
        }
        if let Some(w) = &self.window
            && (w.fullscreen().is_some() || self.is_maximized())
        {
            return;
        }
        self.geometry_save_due = Some(now + Duration::from_millis(500));
    }
    fn flush_geometry_save(&mut self) {
        self.geometry_save_due = None;
        if self.opts.automated() || self.opts.ui_test.is_some() || self.is_minimized() {
            return;
        }
        let Some(w) = &self.window else {
            return;
        };
        if w.fullscreen().is_some() || self.is_maximized() {
            return;
        }
        let size = w.inner_size();
        if size.width < 320 || size.height < 240 {
            return;
        }
        let pos = w.outer_position().ok();
        let geom = rpv::controls::WindowGeometry {
            width: size.width,
            height: size.height,
            x: pos.map(|p| p.x),
            y: pos.map(|p| p.y),
        }
        .clamped();
        rpv::controls::save_window_geometry(geom);
    }
    fn take_screenshot(&mut self, with_subtitles: bool) {
        if self.screenshot_rx.is_some() {
            return;
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let overlay = overlay_on(gpu, self.overlay.as_deref());
        let now = Instant::now();
        let due = self.screenshot_due.take();
        let until = due.map_or(now + Duration::from_millis(500), |(_, until)| until);
        if gpu.await_clean(with_subtitles, overlay) && now < until {
            self.screenshot_due = Some((with_subtitles, until));
            self.woken = true;
            return;
        }
        let captured = match gpu.screenshot_picture(with_subtitles, overlay) {
            Ok(Some((rgba, [w, h]))) => (rgba, w, h),
            Ok(None) => return self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now()),
            Err(e) => {
                eprintln!("rpv: captura: {e}");
                return self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            }
        };
        let dir = screenshot_dir();
        let stem = self
            .opts
            .file
            .as_deref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rpv".into());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_millis()));
        let suffix = if with_subtitles { "-sub" } else { "" };
        let name = format!("{stem}-{}-{:03}{suffix}.png", stamp.0, stamp.1);
        let (tx, rx) = std::sync::mpsc::channel();
        self.screenshot_rx = Some(rx);
        static SHOT_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let shot_seq = SHOT_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = std::thread::Builder::new()
            .name("rpv-screenshot".into())
            .spawn(move || {
                let res = (|| -> Result<String, String> {
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    let (rgba, w, h) = captured;
                    let png = rpv_still::encode_png_rgba(w, h, &rgba).map_err(|e| e.to_string())?;
                    let target = dir.join(&name);
                    let tmp = dir.join(format!(".{name}-{shot_seq}.tmp"));
                    std::fs::write(&tmp, &png).map_err(|e| e.to_string())?;
                    if let Err(e) = rpv::settings::atomic_rename(&tmp, &target) {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(e.to_string());
                    }
                    eprintln!("rpv: captura salva {}", target.display());
                    Ok(name)
                })();
                let _ = tx.send(res);
            });
    }
    /// Sets playback speed (`0.25..=4.0`), suspending exact pacing/interpolation outside `1.0×`.
    fn set_speed(&mut self, speed: f64) {
        let mut s = speed.clamp(0.25, 4.0);
        if (s - 1.0).abs() < 1e-4 {
            s = 1.0;
        }
        self.session.speed = s;
        self.selection_clock.reset();
        self.pace.reset();
        self.interp.reset();
        self.reset_deinterlace();
        if let Some(p) = &mut self.playback {
            p.audio.set_speed(s);
        }
    }
    /// Steps one frame forward (`dir > 0`) or backward (`dir < 0`), pausing playback first.
    fn step_frame(&mut self, el: &ActiveEventLoop, dir: i32) {
        if !self.paused {
            self.toggle_pause();
        }
        let step_s = self
            .frame_step_ns
            .map_or(1.0 / 24.0, |ns| (ns as f64 / 1e9).clamp(0.005, 0.25));
        let Some(p) = &mut self.playback else {
            return;
        };
        let current_pts = p.current.as_ref().map_or_else(
            || p.presentation_clock(),
            |f| rpv::playback::seconds(f.pts(), p.time_base),
        );
        if dir > 0 {
            if let Some(next_pts) = p.next_pts() {
                if p.preparing_fit_return() {
                    self.seek_to(el, next_pts);
                    return;
                }
                if let Err(e) = p.advance(next_pts + 0.0005) {
                    eprintln!("rpv: passo de quadro: {e}");
                } else {
                    p.audio.reset(next_pts);
                    p.audio.pause(true);
                    self.selection_clock.reset();
                    self.pace.reset();
                    self.interp.reset();
                }
            } else {
                self.seek_to(el, current_pts + step_s);
            }
        } else {
            self.seek_to(el, (current_pts - step_s * 1.1).max(0.0));
        }
    }
    /// Jumps to the next (`dir > 0`) or previous (`dir < 0`) chapter boundary.
    fn jump_chapter(&mut self, el: &ActiveEventLoop, dir: i32) {
        let Some(p) = &self.playback else {
            return;
        };
        let pos = p.presentation_position();
        let target = if dir > 0 {
            p.demux
                .chapters()
                .iter()
                .map(|c| c.start.as_secs_f64())
                .find(|&t| t > pos + 0.5)
        } else {
            p.demux
                .chapters()
                .iter()
                .map(|c| c.start.as_secs_f64())
                .rfind(|&t| t < pos - 2.0)
                .or_else(|| (pos > 2.0).then_some(0.0))
        };
        if let Some(target) = target {
            self.seek_to(el, target);
        }
    }
    /// The file `delta` places from the open one in its queue or folder.
    fn sibling(&self, delta: isize) -> Result<Option<std::path::PathBuf>, rpv_core::Error> {
        if self.queue.is_multi() {
            return Ok(self.queue.adjacent(delta));
        }
        let Some(path) = &self.opts.file else {
            return Ok(None);
        };
        let files = rpv::controls::siblings(path)?;
        Ok(files
            .iter()
            .position(|f| f == path)
            .and_then(|index| index.checked_add_signed(delta))
            .and_then(|i| files.get(i))
            .cloned())
    }
    fn adjacent(&mut self, _el: &ActiveEventLoop, delta: isize) {
        match self.sibling(delta) {
            Ok(Some(next)) => {
                self.save_position();
                if !self.opts.automated() {
                    self.spawn_open(next, Start::Saved, None, false);
                } else if let Err(e) = self.open(next, Start::Saved) {
                    eprintln!("rpv: {e}");
                    self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("rpv: {e}");
                self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
            }
        }
    }
    /// Closes the open file: the GPU finishes with its pictures before its decoder goes, and
    /// its volume and mute stay for the next file.
    fn close_media(&mut self) {
        self.clear_arrow_seek();
        self.clear_audio_fallback();
        self.stable_seek_us = None;
        self.fit_return_generation = None;
        if let Some(fit) = &mut self.fit {
            fit.media_closed();
        }
        self.bg_click.clear_pending_pause();
        if let Some(gpu) = &mut self.gpu {
            gpu.set_grain_model(None);
            gpu.set_grain_floor([0.0; 8]);
            gpu.set_upscaled_master(false);
            gpu.set_content(rpv::neural::Content::Unknown);
            gpu.set_anime_shelf(false);
            gpu.neural_new_file();
        }
        let fit_screen = self.fit_screen.take();
        let Some(p) = self.playback.take() else {
            return;
        };
        let (volume, muted) = p.audio.level();
        // Carry the viewer's setting forward while the old calibration audio stays silent.
        let muted = muted && fit_screen.is_none_or(|screen| screen.muted);
        self.level = Some((volume, muted));
        if let Some(gpu) = &self.gpu
            && let Err(e) = gpu.wait_idle()
        {
            eprintln!("rpv: esperando a GPU: {e}");
        }
        drop(p);
    }
    /// Starts opening `path` on a background thread so the Wayland/Win32 event loop never blocks.
    fn spawn_open(
        &mut self,
        path: std::path::PathBuf,
        start: Start,
        saved_home: Option<Home>,
        exit_on_error: bool,
    ) {
        if !exit_on_error {
            self.opened_at = std::env::var_os("RPV_TRACE_OPEN").map(|_| Instant::now());
        }
        self.open_gen = self.open_gen.wrapping_add(1);
        let generation = self.open_gen;
        let prefs = self.settings.preferences();
        let cadence_dedup = self.settings.cadence_dedup;
        let resume = self.settings.resume;
        let hwdec = self.settings.hwdec;
        let video_ctx = hwdec
            .then(|| self.gpu.as_ref().and_then(|g| g.video_context().cloned()))
            .flatten();
        let worker_path = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rpv-open".into())
            .spawn(move || {
                let res = open_in_background(
                    worker_path,
                    start,
                    prefs,
                    cadence_dedup,
                    resume,
                    hwdec,
                    video_ctx,
                );
                let _ = tx.send(res);
            });
        if let Err(e) = spawned {
            self.opened_at = None;
            eprintln!("rpv: thread de abertura: {e}");
            if let Some(home) = saved_home {
                self.home = Some(home);
            }
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
            return;
        }
        self.clear_arrow_seek();
        self.pending_open = Some(PendingOpen {
            generation,
            path,
            saved_home,
            exit_on_error,
            override_start: None,
            receiver: rx,
        });
        self.woken = true;
    }
    /// Non-blocking poll for `pending_open`; attaches finished media or restores UI on error.
    fn poll_pending_open(&mut self, el: &ActiveEventLoop) {
        let Some(pending) = &self.pending_open else {
            return;
        };
        let result = match pending.receiver.try_recv() {
            Ok(res) => res,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("abertura interrompida".into()),
        };
        let pending = self.pending_open.take().unwrap();
        if pending.generation != self.open_gen {
            return;
        }
        self.woken = true;
        match result {
            Ok(opened) => {
                if let Err(e) = self.finish_open(opened, pending.override_start) {
                    self.handle_open_error(el, e, pending.saved_home, pending.exit_on_error);
                }
            }
            Err(e) => self.handle_open_error(el, e, pending.saved_home, pending.exit_on_error),
        }
    }
    fn handle_open_error(
        &mut self,
        el: &ActiveEventLoop,
        e: String,
        saved_home: Option<Home>,
        exit_on_error: bool,
    ) {
        self.opened_at = None;
        if self.home.is_some() {
            eprintln!("rpv: fundo da tela inicial: {e}");
            self.playback = None;
            self.opts.file = None;
        } else if let Some(home) = saved_home {
            eprintln!("rpv: {e}");
            self.home = Some(home);
            if let Some(w) = &self.window {
                w.set_title("rpv");
            }
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
        } else if exit_on_error {
            self.fail(el, e);
        } else {
            eprintln!("rpv: {e}");
            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
        }
    }
    /// Finishes attaching an asynchronously opened `OpenedMedia` without blocking the UI thread:
    /// starts the media worker first and dispatches resume via `restore_async`.
    fn finish_open(
        &mut self,
        opened: OpenedMedia,
        override_start: Option<Start>,
    ) -> Result<(), String> {
        let e = |e: rpv_core::Error| e.to_string();
        let OpenedMedia {
            path,
            mut playback,
            frame_step_ns,
            removal,
            start,
            resolved_saved,
            file_size,
            container,
        } = opened;
        self.close_media();
        if let Some(gpu) = &mut self.gpu {
            gpu.update_hdr(false, false, None, Default::default())
                .map_err(|err| err.to_string())?;
        }
        self.frame_step_ns = frame_step_ns;
        self.prefetched_file_meta = Some((file_size, container));
        if !removal
            && self.settings.hwdec
            && !playback.has_device()
            && let Some(ctx) = self.gpu.as_ref().and_then(|g| g.video_context())
        {
            playback.use_device(ctx).map_err(e)?;
        }
        playback.audio.pause(true);
        if !removal {
            // The cadence probe has already anchored the clock and queued audio from the start.
            playback.audio.reset(0.0);
        }
        playback.audio.set_speed(1.0);
        playback.audio.set_night_mode(self.settings.night_mode);
        let keep_stop = keeps_stop(
            self.session.stopped_at_end,
            self.opts.file.as_deref(),
            &path,
        );
        self.session.reset_for_new_file(keep_stop);
        self.ab_before_hold = None;
        if let Some(gpu) = &mut self.gpu {
            gpu.set_ab_mode(gpu::AbMode::Off);
            gpu.set_aspect_override(rpv::display_shape::AspectOverride::Auto);
        }
        if let Some((volume, muted)) = self.level {
            playback.audio.set_volume(volume);
            if playback.audio.level().1 != muted {
                playback.audio.mute();
            }
            eprintln!("rpv: volume={volume:.2} mudo={muted}");
        }
        let start = override_start.unwrap_or(start);
        let is_still = matches!(start, Start::Still(_));
        let sidecar = match &start {
            Start::At { sidecar, .. } => *sidecar,
            _ => None,
        };
        let (position, paused, subtitles) = match start {
            Start::Saved => (resolved_saved, false, true),
            Start::At {
                position,
                paused,
                subtitles,
                ..
            } => (Some(position), paused, subtitles),
            Start::Still(instant) => {
                playback.seek(instant).map_err(e)?;
                (None, true, false)
            }
        };
        playback.subtitles_visible = subtitles;
        if sidecar == Some(false) && playback.sidecar_shown {
            playback.sidecar_shown = false;
        }
        let attachments = playback.demux.shared_attachments();
        self.text_renderer
            .set_attachments(attachments.clone(), self.opts.text_font.as_deref());
        self.subtitle_worker.reset();
        self.subtitle_scene = None;
        self.subtitle_source = None;
        self.subtitle_source_gen = self.subtitle_source_gen.wrapping_add(1).max(1);
        self.main_style = Default::default();
        self.secondary_subtitle_source = None;
        self.secondary_subtitle_source_gen =
            self.secondary_subtitle_source_gen.wrapping_add(1).max(1);
        self.secondary_main_style = Default::default();
        self.bg_click.clear_pending_pause();
        self.subtitle_revision = None;
        self.subtitle_ready = false;
        self.subtitle_attachments = attachments;
        self.font_families = None;
        self.font_scan = None;
        self.overlay_key = rpv::overlay::OverlayKey::Empty;
        self.ui_file = None;
        self.info_panel = None;
        self.rate = Default::default();
        self.last_picture = None;
        if position.is_none() && !is_still {
            playback
                .start_buffering_with_intro_probe(&path)
                .map_err(e)?;
        } else {
            playback.start_buffering().map_err(e)?;
        }
        if let Some(mut saved) = position {
            saved.sub_idx = playback.restore_subtitle(saved.sub_idx);
            playback.subtitles_visible &= subtitles;
            playback.restore_async(&saved, true).map_err(e)?;
            eprintln!("rpv: retomada={:.3}", saved.seconds);
        }
        let dv_profile = playback.demux.dolby_vision_profile(playback.video_index);
        self.session.audio_fallback_pending = playback.audio_fallback && !is_still;
        if self.session.audio_fallback_pending {
            eprintln!(
                "rpv: preferred audio unavailable, selected={:?}",
                playback.audio_index
            );
        }
        self.session.audio_only = playback.is_audio_only();
        self.session.cover_picture = playback.cover_picture();
        self.playback = Some(playback);
        self.interp.unavailable = None;
        self.selection_clock.reset();
        self.display_sync.reset();
        self.even_pts.reset();
        self.live_step.reset();
        self.last_live_step_id = None;
        self.steady_oversample_seen = false;
        self.pace.reset();
        self.interp.reset();
        self.reset_deinterlace();
        eprintln!("rpv: aberto {}", path.display());
        if dv_profile == Some(5) && !is_still {
            eprintln!("rpv: aviso: Dolby Vision Profile 5 (IPT-PQ-C2) não suportado");
            self.ui.notice = Some((
                rpv::ui::Notice::DolbyVisionProfile5,
                Instant::now() + std::time::Duration::from_secs(5),
            ));
        }
        self.log_tracks();
        if self.home.is_none()
            && let Some(w) = &self.window
        {
            w.set_title(&window_title(&path));
        }
        self.series_content = rpv::neural::series_content(&self.series_rules, &path);
        self.series_sub_style_ass = rpv::neural::series_sub_style_ass(&self.series_rules, &path);
        if !self.queue.is_empty()
            && !self.queue.advance_to(&path)
            && let Ok(canon) = path.canonicalize()
        {
            self.queue.advance_to(&canon);
        }
        self.opts.file = Some(path);
        self.paused = paused;
        self.preroll = true;
        self.seek_resume_pending = false;
        self.preroll_since = None;
        self.vrr_seen.reset();
        self.ui.next = None;
        self.session.next_file = None;
        if let Some(g) = &mut self.gpu {
            g.video_pts = None;
            g.missed = Default::default();
            self.preroll_start_id = g.present_id + 1;
        }
        self.stats.reset();
        Ok(())
    }
    /// Opens `path` in place of the playing file: next, previous, the countdown and a
    /// setting that needs the file opened again. Opens the new media BEFORE closing the current
    /// one so an unreadable/corrupt file preserves active playback.
    fn open(&mut self, path: std::path::PathBuf, start: Start) -> Result<(), String> {
        let p = rpv::playback::Playback::open_with(&path, &self.settings.preferences())
            .map_err(|e| e.to_string())?;
        self.close_media();
        if let Some(gpu) = &mut self.gpu {
            gpu.update_hdr(false, false, None, Default::default())
                .map_err(|e| e.to_string())?;
        }
        self.start(p, path, start)
    }
    /// Starts playing `p`, opened from `path`: synchronous path used by automated runs and
    /// setting reopens.
    fn start(
        &mut self,
        mut p: rpv::playback::Playback,
        path: std::path::PathBuf,
        start: Start,
    ) -> Result<(), String> {
        let e = |e: rpv_core::Error| e.to_string();
        // A file the removal may fix decodes in software: the decoder is chosen once, here.
        let cache = self
            .settings
            .cadence_dedup
            .then(rpv::grain_scan::cache_dir)
            .flatten();
        let cadence = cache
            .clone()
            .and_then(|cache| rpv::cadence::open(&path, cache));
        let cadence = cadence.filter(|_| !p.alternate_video);
        // The gate read the step already; otherwise container DefaultDuration, else first packets.
        self.frame_step_ns = cadence
            .as_ref()
            .map(|c| (c.step * 1e9) as u64)
            .or_else(|| p.demux.default_frame_step_ns())
            .or_else(|| {
                (!p.alternate_video)
                    .then(|| rpv::cadence::nominal_step(&path))
                    .flatten()
                    .map(|step| (step * 1e9) as u64)
            });
        self.prefetched_file_meta = None;
        let removal = cadence.is_some();
        if let Some(cadence) = cadence {
            p.set_cadence(cadence).map_err(e)?;
        } else if self.settings.hwdec
            && let Some(ctx) = self.gpu.as_ref().and_then(|g| g.video_context())
        {
            p.use_device(ctx).map_err(e)?;
        }
        p.audio.pause(true);
        p.audio.reset(0.0);
        p.audio.set_speed(1.0);
        p.audio.set_night_mode(self.settings.night_mode);
        let keep_stop = keeps_stop(
            self.session.stopped_at_end,
            self.opts.file.as_deref(),
            &path,
        );
        self.session.reset_for_new_file(keep_stop);
        self.ab_before_hold = None;
        if let Some(gpu) = &mut self.gpu {
            gpu.set_ab_mode(gpu::AbMode::Off);
            gpu.set_aspect_override(rpv::display_shape::AspectOverride::Auto);
        }
        if let Some((volume, muted)) = self.level {
            p.audio.set_volume(volume);
            if p.audio.level().1 != muted {
                p.audio.mute();
            }
            eprintln!("rpv: volume={volume:.2} mudo={muted}");
        }
        let is_still = matches!(start, Start::Still(_));
        let sidecar = match &start {
            Start::At { sidecar, .. } => *sidecar,
            _ => None,
        };
        let (position, paused, subtitles, still_instant) = match start.clone() {
            Start::Saved if self.settings.resume => {
                match rpv::controls::load_position(&rpv::controls::state_path(), &path) {
                    Ok(saved) => (saved, false, true, None),
                    Err(e) => {
                        eprintln!("rpv: posição anterior indisponível: {e}");
                        (None, false, true, None)
                    }
                }
            }
            Start::Saved => (None, false, true, None),
            Start::At {
                position,
                paused,
                subtitles,
                ..
            } => (Some(position), paused, subtitles, None),
            Start::Still(instant) => (None, true, false, Some(instant)),
        };
        // Skip decoding t=0 when an immediate seek/restore will discard it, unless cadence removal
        // needs the software-decoder probe on frame 0.
        if (removal || (position.is_none() && still_instant.is_none()))
            && let Err(error) = p.advance(0.0)
        {
            // The software decoder refused the first picture: cache `no` and open as today.
            return match cache {
                Some(cache) if removal && rpv::cadence::refuse(&path, &cache) => {
                    drop(p);
                    let p = rpv::playback::Playback::open_with(&path, &self.settings.preferences())
                        .map_err(e)?;
                    self.start(p, path, start)
                }
                _ => Err(e(error)),
            };
        }
        if let Some(instant) = still_instant {
            // A mockup screen: its background frame, still, without subtitles.
            p.seek(instant).map_err(e)?;
        }
        if let Some(saved) = position.clone() {
            let mut saved = saved;
            saved.sub_idx = p.restore_subtitle(saved.sub_idx);
            p.restore(&saved).map_err(e)?;
            eprintln!("rpv: retomada={:.3}", saved.seconds);
        }
        if position.is_none() || sidecar.is_some() || !subtitles {
            p.subtitles_visible = subtitles;
        }
        if sidecar == Some(false) && p.sidecar_shown {
            // The viewer had left the file beside the video for a track or for none.
            p.sidecar_shown = false;
        }
        let attachments = p.demux.shared_attachments();
        self.text_renderer
            .set_attachments(attachments.clone(), self.opts.text_font.as_deref());
        self.subtitle_worker.reset();
        self.subtitle_scene = None;
        self.subtitle_source = None;
        self.subtitle_source_gen = self.subtitle_source_gen.wrapping_add(1).max(1);
        self.main_style = Default::default();
        self.secondary_subtitle_source = None;
        self.secondary_subtitle_source_gen =
            self.secondary_subtitle_source_gen.wrapping_add(1).max(1);
        self.secondary_main_style = Default::default();
        self.bg_click.clear_pending_pause();
        self.subtitle_revision = None;
        self.subtitle_ready = false;
        self.subtitle_attachments = attachments;
        self.font_families = None;
        self.font_scan = None;
        self.overlay_key = rpv::overlay::OverlayKey::Empty;
        self.ui_file = None;
        self.info_panel = None;
        self.rate = Default::default();
        self.last_picture = None;
        if position.is_none() && !is_still {
            p.start_buffering_with_intro_probe(&path).map_err(e)?;
        } else {
            p.start_buffering().map_err(e)?;
        }
        if let Some(cache) = rpv::grain_scan::cache_dir() {
            p.start_grain_scan(&path, cache);
        } else {
            p.no_grain_scan();
        }
        let dv_profile = p.demux.dolby_vision_profile(p.video_index);
        self.session.audio_fallback_pending = p.audio_fallback && !is_still;
        if self.session.audio_fallback_pending {
            eprintln!(
                "rpv: preferred audio unavailable, selected={:?}",
                p.audio_index
            );
        }
        self.session.audio_only = p.is_audio_only();
        self.session.cover_picture = p.cover_picture();
        self.playback = Some(p);
        self.interp.unavailable = None;
        self.selection_clock.reset();
        self.display_sync.reset();
        self.even_pts.reset();
        self.live_step.reset();
        self.last_live_step_id = None;
        self.steady_oversample_seen = false;
        self.pace.reset();
        self.interp.reset();
        self.reset_deinterlace();
        eprintln!("rpv: aberto {}", path.display());
        if dv_profile == Some(5) && !is_still {
            eprintln!("rpv: aviso: Dolby Vision Profile 5 (IPT-PQ-C2) não suportado");
            self.ui.notice = Some((
                rpv::ui::Notice::DolbyVisionProfile5,
                Instant::now() + std::time::Duration::from_secs(5),
            ));
        }
        self.log_tracks();
        if self.home.is_none()
            && let Some(w) = &self.window
        {
            w.set_title(&window_title(&path));
        }
        self.series_content = rpv::neural::series_content(&self.series_rules, &path);
        self.series_sub_style_ass = rpv::neural::series_sub_style_ass(&self.series_rules, &path);
        if !self.queue.is_empty()
            && !self.queue.advance_to(&path)
            && let Ok(canon) = path.canonicalize()
        {
            self.queue.advance_to(&canon);
        }
        self.opts.file = Some(path);
        self.paused = paused;
        self.preroll = true;
        self.seek_resume_pending = false;
        self.preroll_since = None;
        self.vrr_seen.reset();
        self.ui.next = None;
        self.session.next_file = None;
        if let Some(g) = &mut self.gpu {
            g.video_pts = None;
            g.missed = Default::default();
            self.preroll_start_id = g.present_id + 1;
        }
        self.stats.reset();
        Ok(())
    }
    /// Opens the file at `at` again, after a change of decoding (`hwdec`) or, with `new_gpu`,
    /// of the image pipeline, which needs a new device.
    fn reopen(&mut self, new_gpu: bool, at: (std::path::PathBuf, Start)) -> Result<(), String> {
        let fallback_pending = self.session.audio_fallback_pending;
        self.pending_open = None;
        if new_gpu {
            // Drain any in-flight presentation command buffers before dropping the decoder and
            // motion engine (which share the old Vulkan device).
            if let Some(gpu) = &self.gpu {
                let _ = gpu.wait_idle();
            }
            self.close_media();
            self.interp.release();
            if let Some(gpu) = &mut self.gpu {
                gpu.update_hdr(false, false, None, Default::default())
                    .map_err(|e| e.to_string())?;
            }
            self.gpu = None;
            let Some(window) = &self.window else {
                return Err("sem janela".into());
            };
            let mut new_gpu_obj = gpu::Gpu::new(
                window,
                self.opts.log_timing.is_some(),
                self.settings.image_quality,
                self.settings.image_deband,
                self.settings.image_clean,
                self.settings.image_dering,
                self.settings.image_denoise,
                self.settings.image_grain_guard,
                self.settings.image_edge_upscale,
                self.settings.image_neural,
                self.settings.image_grain,
                self.settings.image_chroma_guided,
                self.settings.measure_peak,
                None,
                self.opts.gpu.as_deref(),
            )
            .map_err(|e| e.to_string())?;
            new_gpu_obj.set_subtitle_hdr_nits(f32::from(self.settings.sub_hdr_nits));
            self.gpu = Some(new_gpu_obj);
        }
        let (path, start) = at;
        if let Start::At { position, .. } = &start {
            eprintln!(
                "rpv: reabrindo em {:.3} (hwdec={} image-quality={} image-deband={})",
                position.seconds,
                self.settings.value(rpv::settings::Key::Hwdec),
                self.settings.value(rpv::settings::Key::ImageQuality),
                self.settings.value(rpv::settings::Key::ImageDeband),
            );
        }
        if simulated_failure() {
            self.close_media();
            return Err("falha simulada (RPV_TEST_FAIL_APPLY)".into());
        }
        self.open(path, start)?;
        self.session.audio_fallback_pending &= fallback_pending;
        Ok(())
    }
    /// Puts `key`'s value in `self.settings` to work on what is playing; `at` is where the
    /// file reopens if the setting needs it.
    fn apply_setting(
        &mut self,
        key: rpv::settings::Key,
        at: Option<(std::path::PathBuf, Start)>,
    ) -> Result<(), String> {
        use rpv::settings::Key;
        let reopen = match key {
            Key::AudioLang | Key::SubLang => {
                let Some(p) = &self.playback else {
                    return Ok(());
                };
                if key == Key::AudioLang {
                    let indices: Vec<u32> =
                        rpv::tracks::ordered_audio(p.demux.streams(), &self.settings.audio_lang)
                            .into_iter()
                            .map(|s| s.index)
                            .collect();
                    let fallback =
                        choose_preferred_audio(indices, |index| self.select_audio(index))
                            .map_err(|e| e.to_string())?;
                    self.clear_audio_fallback();
                    self.session.audio_fallback_pending = fallback;
                    return Ok(());
                }
                let audio_lang = p
                    .audio_index
                    .and_then(|i| p.demux.streams().iter().find(|s| s.index == i))
                    .and_then(rpv::tracks::track_language);
                let index = rpv::tracks::choose_subtitle(
                    p.demux.streams(),
                    &self.settings.sub_lang,
                    audio_lang.as_deref(),
                );
                if p.subtitles_visible
                    && !p.sidecar_shown
                    && let Some(index) = index
                {
                    return self.select_subtitle(Some(index)).map_err(|e| e.to_string());
                }
                return Ok(());
            }
            Key::ImageQuality
            | Key::ImageDeband
            | Key::ImageClean
            | Key::ImageDering
            | Key::ImageDenoise
            | Key::ImageGrainGuard
            | Key::ImageEdgeUpscale
            | Key::ImageNeural
            | Key::ImageGrain
            | Key::ImageChromaGuided
            | Key::MeasurePeak => {
                if simulated_failure() {
                    return Err("falha simulada (RPV_TEST_FAIL_APPLY)".into());
                }
                if let Some(gpu) = &mut self.gpu
                    && (gpu.quality_supported() || !self.settings.image_quality)
                {
                    let opts = rpv::image_quality::Options {
                        deband: self.settings.image_deband,
                        clean: self.settings.image_clean,
                        dering: self.settings.image_dering,
                        denoise: self.settings.image_denoise,
                        grain_guard: self.settings.image_grain_guard,
                        edge_upscale: self.settings.image_edge_upscale,
                        neural: self.settings.image_neural,
                        grain: self.settings.image_grain,
                        chroma_guided: self.settings.image_chroma_guided,
                        measure_peak: self.settings.measure_peak,
                        aspect: gpu.aspect_override(),
                        ..Default::default()
                    };
                    let previous = gpu.interp_target(self.settings.interp).ok();
                    gpu.apply_image_options(self.settings.image_quality, opts)
                        .map_err(|e| e.to_string())?;
                    self.info_panel = None;
                    if previous != gpu.interp_target(self.settings.interp).ok() {
                        self.interp.reset();
                    }
                    return Ok(());
                }
                if key == Key::ImageQuality || self.settings.image_quality {
                    Some(true)
                } else {
                    None
                }
            }
            Key::HdrOutput => {
                if self.settings.hdr_output {
                    #[cfg(unix)]
                    if self.hdr_observer.is_none() {
                        self.hdr_observer = Some(rpv::hdr_wayland::Observer::start());
                    }
                    if let Some(gpu) = &mut self.gpu {
                        gpu.video_pts = None;
                    }
                } else if let Some(gpu) = &mut self.gpu {
                    gpu.update_hdr(false, false, None, Default::default())
                        .map_err(|e| e.to_string())?;
                    gpu.video_pts = None;
                }
                return Ok(());
            }
            // Read once, when the file opens.
            Key::Hwdec | Key::CadenceDedup => Some(false),
            Key::Deinterlace => {
                self.reset_deinterlace();
                if let Some(gpu) = &mut self.gpu {
                    gpu.video_pts = None;
                }
                return Ok(());
            }
            Key::Interp => {
                self.interp.mode = self.settings.interp;
                if let Some(gpu) = &mut self.gpu {
                    gpu.camera_rife_reset();
                }
                self.interp.reset();
                return Ok(());
            }
            Key::StillLock => {
                rpv::motion_path::set_lock(self.settings.still_lock);
                self.interp.reset();
                return Ok(());
            }
            // A choice in the panel wins over `--ui-lang` for the rest of the run.
            Key::UiLang => {
                self.ui_lang = self
                    .settings
                    .ui_lang
                    .unwrap_or_else(rpv::ui::UiLang::from_env);
                return Ok(());
            }
            Key::SubHdrNits => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.set_subtitle_hdr_nits(f32::from(self.settings.sub_hdr_nits));
                }
                return Ok(());
            }
            // Read where they act: the subtitle placement every frame, the countdown at the
            // end, the saved position when a file opens.
            _ => None,
        };
        match (reopen, at) {
            (Some(new_gpu), Some(at)) => self.reopen(new_gpu, at),
            _ => Ok(()),
        }
    }
    /// Saves or removes the open file's folder rule in `series.conf` and applies it live.
    fn remember_folder_content(&mut self, el: &ActiveEventLoop) {
        use rpv::neural::{Content, NeuralKey};
        let Some(media_path) = self.opts.file.clone() else {
            return;
        };
        let Some(folder) = media_path.parent().map(std::path::Path::to_path_buf) else {
            return;
        };
        let (target, switch_to_auto) = match self.settings.image_neural {
            NeuralKey::Anime => (Some(Content::Anime), true),
            NeuralKey::Film => (Some(Content::Film), true),
            NeuralKey::Auto => {
                if rpv::neural::exact_series_content(&self.series_rules, &media_path).is_some() {
                    (None, false)
                } else {
                    let active = self.series_content.or_else(|| {
                        self.playback.as_ref().and_then(|media| {
                            let c = rpv::neural::with_shelf(media.content(), media.anime_shelf());
                            (c != Content::Unknown).then_some(c)
                        })
                    });
                    let Some(c) = active else {
                        return;
                    };
                    (Some(c), false)
                }
            }
            NeuralKey::Off => return,
        };
        if let Err(e) = rpv::neural::set_series_content(&self.series_rules, &folder, target) {
            eprintln!("rpv: series.conf: {e}");
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return;
        }
        let series_path = self.settings_path.with_file_name("series.conf");
        let mut updated_rules = String::new();
        let mut edit_err: Option<std::io::Error> = None;
        let write_res = rpv::settings::replace(&series_path, |orig| {
            match rpv::neural::set_series_content(orig, &folder, target) {
                Ok(next) => {
                    updated_rules = next.clone();
                    next
                }
                Err(e) => {
                    edit_err = Some(e);
                    orig.to_owned()
                }
            }
        });
        if let Some(e) = edit_err.or_else(|| write_res.err()) {
            eprintln!("rpv: series.conf: {e}");
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return;
        }
        self.series_rules = updated_rules;
        self.series_content = rpv::neural::series_content(&self.series_rules, &media_path);
        if switch_to_auto {
            self.change_setting(
                el,
                rpv::settings::Key::ImageNeural,
                Some(NeuralKey::Auto as u8),
            );
        }
        if let Some(gpu) = &mut self.gpu {
            let previous = gpu.interp_target(self.settings.interp).ok();
            gpu.reset_content_override();
            if self.settings.image_neural == NeuralKey::Auto
                && let Some(content) = self.series_content
            {
                gpu.set_content(content);
                gpu.set_anime_shelf(content == Content::Anime);
            } else if let Some(media) = &self.playback {
                gpu.set_content(media.content());
                gpu.set_anime_shelf(media.anime_shelf());
            }
            if previous != gpu.interp_target(self.settings.interp).ok() {
                self.interp.reset();
            }
        }
        self.info_panel = None;
    }
    fn effective_sub_style_ass(&self) -> bool {
        self.series_sub_style_ass
            .unwrap_or(self.settings.sub_style_ass)
    }
    fn sync_folder_sub_ass_if_exact(&mut self, value: bool) -> bool {
        let Some(media_path) = self.opts.file.clone() else {
            return false;
        };
        if rpv::neural::exact_series_sub_style_ass(&self.series_rules, &media_path).is_none() {
            return false;
        }
        let Some(folder) = media_path.parent().map(std::path::Path::to_path_buf) else {
            return false;
        };
        let series_path = self.settings_path.with_file_name("series.conf");
        let mut updated_rules = String::new();
        let mut edit_err: Option<std::io::Error> = None;
        let write_res =
            rpv::settings::replace(
                &series_path,
                |orig| match rpv::neural::set_series_sub_style_ass(orig, &folder, Some(value)) {
                    Ok(next) => {
                        updated_rules = next.clone();
                        next
                    }
                    Err(e) => {
                        edit_err = Some(e);
                        orig.to_owned()
                    }
                },
            );
        if let Some(e) = edit_err.or_else(|| write_res.err()) {
            eprintln!("rpv: series.conf: {e}");
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return false;
        }
        self.series_rules = updated_rules;
        self.series_sub_style_ass =
            rpv::neural::series_sub_style_ass(&self.series_rules, &media_path);
        true
    }
    fn remember_folder_sub_ass(&mut self) {
        let Some(media_path) = self.opts.file.clone() else {
            return;
        };
        let Some(folder) = media_path.parent().map(std::path::Path::to_path_buf) else {
            return;
        };
        let target =
            if rpv::neural::exact_series_sub_style_ass(&self.series_rules, &media_path).is_some() {
                None
            } else {
                Some(self.effective_sub_style_ass())
            };
        if let Err(e) = rpv::neural::set_series_sub_style_ass(&self.series_rules, &folder, target) {
            eprintln!("rpv: series.conf: {e}");
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return;
        }
        let series_path = self.settings_path.with_file_name("series.conf");
        let mut updated_rules = String::new();
        let mut edit_err: Option<std::io::Error> = None;
        let write_res =
            rpv::settings::replace(
                &series_path,
                |orig| match rpv::neural::set_series_sub_style_ass(orig, &folder, target) {
                    Ok(next) => {
                        updated_rules = next.clone();
                        next
                    }
                    Err(e) => {
                        edit_err = Some(e);
                        orig.to_owned()
                    }
                },
            );
        if let Some(e) = edit_err.or_else(|| write_res.err()) {
            eprintln!("rpv: series.conf: {e}");
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return;
        }
        self.series_rules = updated_rules;
        self.series_sub_style_ass =
            rpv::neural::series_sub_style_ass(&self.series_rules, &media_path);
    }
    fn step_setting(&mut self, key: rpv::settings::Key, delta: i8) {
        use rpv::settings::Key;
        let now = Instant::now();
        match key {
            Key::SubScale => {
                let next = if delta == 0 {
                    100
                } else {
                    (i32::from(self.settings.sub_scale) + i32::from(delta) * 5).clamp(50, 200)
                        as u16
                };
                self.settings.sub_scale = next;
                self.sub_save_due = Some(now + std::time::Duration::from_millis(500));
                self.ui.notify(rpv::ui::Notice::SubScale(next), now);
            }
            Key::SubOffset => {
                let next = if delta == 0 {
                    0
                } else {
                    (i32::from(self.settings.sub_offset) + i32::from(delta) * 2).clamp(-20, 20)
                        as i8
                };
                self.settings.sub_offset = next;
                self.sub_save_due = Some(now + std::time::Duration::from_millis(500));
                self.ui.notify(rpv::ui::Notice::SubOffset(next), now);
            }
            _ => {}
        }
    }
    fn flush_sub_save(&mut self) {
        if self.sub_save_due.take().is_none() {
            return;
        }
        if self.opts.automated() {
            return;
        }
        let changes = [
            (
                rpv::settings::Key::SubScale,
                self.settings.sub_scale.to_string(),
            ),
            (
                rpv::settings::Key::SubOffset,
                self.settings.sub_offset.to_string(),
            ),
        ];
        if let Err(e) = rpv::settings::save(&self.settings_path, &changes) {
            eprintln!("rpv: salvando escala/deslocamento da legenda: {e}");
        }
    }
    /// A click on a setting of the panel: picks choice `choice` (the next one for `None`), or
    /// puts a language first. It is put to work first and written to `rpv.conf` once it
    /// works; if it does not, the previous value comes back and the file stays as it was.
    fn change_setting(
        &mut self,
        el: &ActiveEventLoop,
        key: rpv::settings::Key,
        choice: Option<u8>,
    ) {
        use rpv::settings::{Key, Settings};
        if key == Key::AutoUpdate && rpv::update::managed_package().is_some() {
            return;
        }
        let by_hand = rpv::fit::chosen_by_hand(key) && self.profiles.is_some();
        let before = self.settings.clone();
        match key {
            Key::AudioLang | Key::SubLang => {
                let (Some(i), Some(p)) = (choice, &self.playback) else {
                    return;
                };
                let view =
                    rpv::ui::SettingsView::new(&self.settings, p.demux.streams(), self.ui_lang);
                let list = if key == Key::AudioLang {
                    view.audio
                } else {
                    view.subtitle
                };
                let Some(language) = list.get(usize::from(i)) else {
                    return;
                };
                self.settings.prefer(key, &language.code);
            }
            Key::SubStyleAss => {
                let desired = sub_style_ass_choice(choice, self.effective_sub_style_ass());
                self.settings.sub_style_ass = desired;
                let had_override = self.series_sub_style_ass.is_some();
                let synced_folder = self.sync_folder_sub_ass_if_exact(desired);
                if had_override && !synced_folder {
                    self.series_sub_style_ass = Some(desired);
                }
                if self.settings == before && !had_override {
                    return;
                }
            }
            _ => {
                let active = self.settings.active(key);
                let Some(index) = picked(active, choice.map(usize::from), Settings::choices(key))
                else {
                    return;
                };
                self.settings.choose(key, index);
            }
        }
        if self.settings == before && key != Key::SubStyleAss {
            return;
        }
        let value = self.settings.value(key);
        let here = self.here();
        if let Err(e) = self.apply_setting(key, here.clone()) {
            eprintln!(
                "rpv: configuração {}={value} não aplicada: {e}; volta {}",
                key.name(),
                before.value(key)
            );
            self.settings = before;
            if let Err(e) = self.apply_setting(key, here) {
                return self.fail(el, e);
            }
            self.ui.notify(rpv::ui::Notice::NotApplied, Instant::now());
            return;
        }
        // Only a change that took: a click on the choice already on leaves the fit going.
        if by_hand {
            eprintln!("rpv: fit: the viewer chose {}; keeping it", key.name());
            self.fit = None;
            self.profiles = None;
            if let Err(e) = rpv::fit::mark(&self.settings_path, "manual") {
                eprintln!("rpv: fit: {e}");
            }
        }
        let changes: Vec<_> = Settings::written(key)
            .into_iter()
            .map(|k| (k, self.settings.value(k)))
            .collect();
        match rpv::settings::save(&self.settings_path, &changes) {
            Ok(()) => eprintln!("rpv: configuração {}={value}", key.name()),
            Err(e) => {
                // The change still holds until the player closes.
                eprintln!(
                    "rpv: configuração {}={value} não salva em {}: {e}",
                    key.name(),
                    self.settings_path.display()
                );
                self.ui.notify(rpv::ui::Notice::NotSaved, Instant::now());
            }
        }
        if key == Key::AutoUpdate && self.settings.auto_update {
            self.updater.maybe_check_background(true);
        }
    }
    fn automatic_step(
        &mut self,
        el: &ActiveEventLoop,
        key: rpv::settings::Key,
        index: usize,
    ) -> bool {
        if self.settings.active(key) == index {
            return true;
        }
        let previous = self.settings.clone();
        self.settings.choose(key, index);
        let here = self.here();
        if let Err(e) = self.apply_setting(key, here.clone()) {
            self.settings = previous;
            if let Err(error) = self.apply_setting(key, here) {
                self.fail(el, error);
            }
            eprintln!("rpv: fit: {e}");
            return false;
        }
        true
    }
    fn check_profile(&mut self, el: &ActiveEventLoop) {
        use rpv::settings::Key;
        let Some(profiles) = &mut self.profiles else {
            return;
        };
        let now = Instant::now();
        if self.fit.is_none()
            && profiles
                .checked
                .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        let (Some(gpu), Some(frame)) = (
            &mut self.gpu,
            self.playback.as_ref().and_then(|p| p.current.as_ref()),
        ) else {
            return;
        };
        profiles.checked = Some(now);
        let target = gpu.extent();
        let load = rpv::fit::Load::new(
            [frame.width(), frame.height()],
            [target.width, target.height],
            gpu.refresh_period_ns(),
            gpu.output_hdr(),
        );
        let key = load.key(&gpu.card_id());
        let same = profiles.current.as_ref() == Some(&key);
        if same {
            if self.fit.is_some() {
                return;
            }
            profiles.overloads = if gpu.busy_glance().is_some_and(|b| b > 0.9) {
                profiles.overloads.saturating_add(1)
            } else {
                0
            };
            if profiles.overloads < 3 {
                return;
            }
        }
        let cached = profiles.choices(&key);
        let initial = profiles.current.is_none();
        profiles.overloads = 0;
        let choices = cached.unwrap_or(profiles.baseline);
        let previous = self.settings.active(Key::Interp);
        if !same
            && (!self.automatic_step(el, Key::Interp, choices[0])
                || !self.automatic_step(el, Key::ImageQuality, choices[1]))
        {
            self.automatic_step(el, Key::Interp, previous);
            self.fit = None;
            self.profiles = None;
            return;
        }
        if let Some(profiles) = &mut self.profiles {
            profiles.current = Some(key.clone());
        }
        self.fit =
            rpv::fit::Fit::for_profile(self.fit.take(), key, initial, !same && cached.is_some());
    }
    /// One refresh of the first video's fit (see [`rpv::fit`]): measures, steps a setting down
    /// the way the panel does, and marks the card once the settings fit.
    fn fit_refresh(&mut self, el: &ActiveEventLoop, playing: bool) {
        use rpv::fit::Step;
        use rpv::settings::Key;
        // A pause, another speed or the viewer's own choice ends the screen early; the fit, if
        // still on, goes on under the video.
        if self.fit_screen.as_ref().is_some_and(|screen| {
            screen.over(Instant::now())
                || (self.fit.is_none() && screen.settled.is_none())
                || self.paused
                || (self.session.speed - 1.0).abs() > 1e-3
        }) {
            self.fit_screen_rewind(el);
        }
        if let (Some(screen), Some(gpu)) = (&mut self.fit_screen, &mut self.gpu) {
            screen.sample(Instant::now(), || {
                gpu.busy_glance().map(|b| b * rpv::fit::test_scale())
            });
        }
        if self
            .playback
            .as_ref()
            .is_none_or(|p| p.video_index == u32::MAX)
        {
            return;
        }
        if playing && !self.paused {
            self.check_profile(el);
        }
        let (Some(fit), Some(gpu)) = (self.fit.as_mut(), self.gpu.as_mut()) else {
            return;
        };
        // The card shows before the file opens: the screen comes with the first video.
        // Only a moving picture: an audio file or a still never measures, so it never settles.
        if !fit.screened
            && playing
            && let Some(p) = &mut self.playback
            && !self.paused
        {
            let intro_picture = p.current.as_ref().filter(|_| p.leading_audio()).map(|f| {
                (
                    p.command_generation(),
                    rpv::playback::seconds(f.pts(), p.time_base),
                )
            });
            let Some(start) = fit.screen_start(
                p.seeking(),
                p.audio.clock(),
                intro_picture,
                self.session.audio_delay_ms,
            ) else {
                return;
            };
            fit.screened = true;
            let muted = p.audio.level().1;
            if !muted {
                p.audio.mute();
            }
            self.fit_screen = Some(rpv::fit::Screen::new(Instant::now(), start, muted));
            eprintln!("rpv: fit: screen on at {start:.3}");
        }
        // In-between pictures built less than twice per file picture add nothing but judder.
        let stride = self.interp.stride();
        let interpolating =
            gpu.interp_target(self.settings.interp).is_ok() && self.interp.unavailable.is_none();
        let thin = interpolating
            && self.interp.mode.between()
            && stride > 1
            && self
                .frame_step_ns
                .is_some_and(|step| 2 * stride * gpu.refresh_period_ns() > step);
        let playing = playing && (self.session.speed - 1.0).abs() < 1e-3;
        let settling = self.interp.building() || gpu.image_settling();
        let playing = playing && !fit.waits(Instant::now(), settling && playing);
        // Interpolation that does not run costs nothing: stepping it down would only lose the choice.
        let interp = if interpolating {
            self.settings.active(Key::Interp)
        } else {
            0
        };
        // Nor does an image graph that is off: a step would only reopen the file for nothing.
        let image = if gpu.image_quality_enabled() {
            self.settings.active(Key::ImageQuality)
        } else {
            0
        };
        // shortcut: the reading holds the screen's own overlay and not the subtitles it hides;
        // both take the same overlay pass, so a file without subtitles reads a little high.
        // Measure without the overlay step if a card lands a step lower than it should.
        let Some((step, reading)) =
            fit.observe(playing, Instant::now(), thin, interp, image, || {
                gpu.busy_share().map(|b| b * rpv::fit::test_scale())
            })
        else {
            return;
        };
        let (key, index, from, to) = match step {
            Step::Interp(i) => (Key::Interp, i, INTERP_NAMES[interp], INTERP_NAMES[i]),
            Step::Image(i) => (Key::ImageQuality, i, IMAGE_NAMES[image], IMAGE_NAMES[i]),
            Step::Done => {
                eprintln!("rpv: fit: {reading} fits");
                if let Some(screen) = &mut self.fit_screen {
                    screen.settled = Some(Instant::now());
                }
                return self.fit_done();
            }
        };
        eprintln!("rpv: fit: {reading} {} {from} -> {to}", key.name());
        if let Some(screen) = &mut self.fit_screen {
            screen.dropped(key, if key == Key::Interp { interp } else { image });
        }
        if !self.automatic_step(el, key, index) {
            // Left unmarked: the next run measures again.
            eprintln!("rpv: fit: {} {to} did not take; stopping", key.name());
            self.fit = None;
        }
    }
    /// Ends calibration by seeking back to where the file opened.
    fn fit_screen_rewind(&mut self, el: &ActiveEventLoop) {
        let Some(start) = self.fit_screen.as_ref().map(|s| s.start) else {
            return;
        };
        self.seek_to_inner(el, start, true);
        // The line fell onto the seek bar: the bar stays a moment where it landed.
        self.ui.visible_until = Some(Instant::now() + rpv::ui::data::IDLE);
    }
    fn prepare_fit_return(&mut self, el: &ActiveEventLoop, now: Instant) {
        let Some(screen) = &self.fit_screen else {
            return;
        };
        let Some(left) = screen.return_due_in(now) else {
            return;
        };
        if left.is_zero() {
            self.fit_screen_rewind(el);
        } else if left <= Duration::from_millis(100)
            && !self.paused
            && (self.session.speed - 1.0).abs() <= 1e-3
            && !self.preroll
            && self.pending_open.is_none()
            && let Some(media) = &mut self.playback
        {
            let start = screen.start;
            let video_lead = self.gpu.as_ref().map_or(Duration::ZERO, |gpu| {
                let queued = gpu
                    .presentation_target_ns()
                    .saturating_sub(rpv_core::clock::monotonic_ns());
                Duration::from_nanos(queued.max(VRR_LEAD_NS) + gpu.refresh_period_ns() / 2)
            });
            let audio_delay = Duration::from_millis(self.session.audio_delay_ms.max(0) as u64);
            if let Err(error) = media.prepare_fit_return(start, left + video_lead + audio_delay) {
                self.fail(el, error);
            }
        }
    }
    /// Ends the fit and marks the card: the settings on now are the ones it keeps.
    fn fit_done(&mut self) {
        let Some(fit) = self.fit.take() else { return };
        let (Some(card), Some(profiles)) = (fit.card, &mut self.profiles) else {
            return;
        };
        use rpv::settings::Key;
        let choices = [
            self.settings.active(Key::Interp),
            self.settings.active(Key::ImageQuality),
        ];
        if let Err(e) = profiles.record(&self.settings_path, &card, choices) {
            eprintln!("rpv: fit: marking {card}: {e}");
        }
    }
    /// Opens or closes `panel`; opening the settings checks for an update, so its row is current.
    fn toggle_panel(&mut self, panel: rpv::ui::Panel) {
        self.ui.toggle(panel);
        if self.ui.panel == rpv::ui::Panel::Settings && self.settings.auto_update {
            self.updater.check_quietly();
        }
    }
    /// Every subtitle look, the player's first.
    fn looks(&self) -> Vec<rpv::sub_style::SubStyle> {
        rpv::sub_style::all(&self.sub_styles, self.settings.sub_size)
    }
    fn active_look_index(&self) -> usize {
        self.looks()
            .iter()
            .position(|l| l.name == self.settings.sub_style)
            .unwrap_or(0)
    }
    fn active_look(&self) -> rpv::sub_style::SubStyle {
        rpv::sub_style::find(
            &self.sub_styles,
            self.settings.sub_size,
            &self.settings.sub_style,
        )
    }
    /// `base`, or with the next free number: no two looks show the same name, in any
    /// language of the interface. Look `except` (being renamed) does not count.
    fn free_name(&self, base: &str, except: Option<&str>) -> String {
        let looks = self.looks();
        rpv::sub_style::unique_name(base, |name| {
            looks
                .iter()
                .filter(|l| Some(l.name.as_str()) != except)
                .any(|l| {
                    l.name == name
                        || rpv::ui::UiLang::ALL
                            .iter()
                            .any(|&lang| rpv::ui::text::look_name(&l.name, lang) == name)
                })
        })
    }
    /// Makes look `name` the one subtitles are drawn in, and writes it to `rpv.conf`.
    fn activate_look(&mut self, name: &str) {
        use rpv::settings::Key;
        if self.settings.sub_style == name {
            return;
        }
        self.settings.sub_style = name.to_owned();
        let changes = [(Key::SubStyle, self.settings.value(Key::SubStyle))];
        match rpv::settings::save(&self.settings_path, &changes) {
            Ok(()) => eprintln!("rpv: estilo de legenda {name}"),
            Err(e) => {
                // The look still holds until the player closes.
                eprintln!(
                    "rpv: estilo de legenda {name} não salvo em {}: {e}",
                    self.settings_path.display()
                );
                self.ui.notify(rpv::ui::Notice::NotSaved, Instant::now());
            }
        }
    }
    /// Writes `new` in place of saved look `old` (as a new one for `None`; `new` `None`
    /// deletes it) and reads the file back. `false`, with a notice, when it was not written.
    fn put_look(&mut self, old: Option<&str>, new: Option<&rpv::sub_style::SubStyle>) -> bool {
        let path = rpv::sub_style::path();
        let written = rpv::sub_style::put(&path, old, new);
        if let Err(e) = &written {
            eprintln!(
                "rpv: estilo de legenda não salvo em {}: {e}",
                path.display()
            );
            self.ui.notify(rpv::ui::Notice::NotSaved, Instant::now());
        }
        match rpv::sub_style::load(&path) {
            // Refused or not, the list now shows what the file holds.
            Ok(saved) => self.sub_styles = saved,
            Err(e) => {
                eprintln!(
                    "rpv: estilos de legenda não lidos de {}: {e}",
                    path.display()
                );
                if written.is_ok() {
                    // Written but not read back: the list takes the change itself.
                    self.sub_styles.retain(|l| {
                        Some(l.name.as_str()) != old && new.is_none_or(|n| n.name != l.name)
                    });
                    self.sub_styles.extend(new.cloned());
                }
            }
        }
        written.is_ok()
    }
    /// Saves `look`, changed from `before`. The player's own looks stay as they ship: a
    /// change to one is a new look, named after it, that becomes the active one.
    fn save_look(&mut self, before: &rpv::sub_style::SubStyle, mut look: rpv::sub_style::SubStyle) {
        if before.is_factory() {
            look.name = self.free_name(rpv::ui::text::look_name(&before.name, self.ui_lang), None);
            if self.put_look(None, Some(&look)) {
                self.activate_look(&look.name);
            }
        } else {
            self.put_look(Some(&before.name), Some(&look));
        }
    }
    /// A click on choice `i` of a field of the active look. The size of the player's own
    /// looks is `sub-size`, shared by them all.
    fn change_field(&mut self, el: &ActiveEventLoop, field: rpv::sub_style::Field, i: u8) {
        let before = self.active_look();
        if before.is_factory() && field == rpv::sub_style::Field::Size {
            return self.change_setting(el, rpv::settings::Key::SubSize, Some(i));
        }
        let mut look = before.clone();
        field.set(&mut look, usize::from(i));
        if look != before {
            self.save_look(&before, look);
        }
    }
    /// New, Duplicate, Rename, Delete and Copy on the page of looks.
    fn look_op(&mut self, op: rpv::ui::LookOp) {
        use rpv::ui::{LookOp, Msg};
        let active = self.active_look();
        let lang = self.ui_lang;
        match op {
            LookOp::New => {
                let look = rpv::sub_style::SubStyle {
                    name: self.free_name(Msg::NewStyle.text(lang), None),
                    ..rpv::sub_style::factory(self.settings.sub_size).swap_remove(0)
                };
                if self.put_look(None, Some(&look)) {
                    self.activate_look(&look.name);
                    self.edit_name(&look.name);
                }
            }
            LookOp::Duplicate => {
                let look = rpv::sub_style::SubStyle {
                    name: self.free_name(rpv::ui::text::look_name(&active.name, lang), None),
                    ..active
                };
                if self.put_look(None, Some(&look)) {
                    self.activate_look(&look.name);
                }
            }
            LookOp::Rename if !active.is_factory() => self.edit_name(&active.name),
            LookOp::Delete if !active.is_factory() => {
                let at = self.active_look_index();
                if self.put_look(Some(&active.name), None) {
                    // The one before it in the list as read back.
                    let looks = self.looks();
                    let previous = looks[at.saturating_sub(1).min(looks.len() - 1)]
                        .name
                        .clone();
                    self.activate_look(&previous);
                }
            }
            LookOp::Rename | LookOp::Delete => {}
            LookOp::Copy => {
                let Some(media) = &self.playback else {
                    return;
                };
                let header = (media.subtitle_codec() == Some(&rpv_core::Codec::Ass))
                    .then(|| media.subtitle_header())
                    .filter(|h| !h.is_empty());
                let style_track = if media.sidecar_shown {
                    Some(u32::MAX)
                } else {
                    media.subtitle_index
                };
                let series = self.opts.file.as_deref().map(rpv::ui::episode::of_path);
                let base = series
                    .and_then(|e| e.serie.or(e.titulo))
                    .unwrap_or_else(|| Msg::NewStyle.text(lang).to_owned());
                let name = self.free_name(&base, None);
                let copied = header.and_then(|h| {
                    let tracked = self
                        .main_style
                        .update(style_track, &h, media.subtitle_cues());
                    rpv::sub_style::copy_with_detected(
                        &h,
                        tracked.as_deref(),
                        media.subtitle_cues(),
                        &name,
                    )
                });
                match copied {
                    Some(look) => {
                        if self.put_look(None, Some(&look)) {
                            self.activate_look(&look.name);
                        }
                    }
                    None => eprintln!("rpv: nenhum estilo de diálogo para copiar"),
                }
            }
        }
    }
    /// The name typed for the active look: renames it (a free name; an empty or unchanged
    /// one keeps the old). Text the input method is still composing is left out.
    fn commit_name(&mut self) {
        let Some(edit) = self.ui.name_edit.take() else {
            return;
        };
        let look = self.active_look();
        let typed = edit.text.trim();
        if look.is_factory() || typed.is_empty() || typed == look.name {
            return;
        }
        let renamed = rpv::sub_style::SubStyle {
            name: self.free_name(typed, Some(&look.name)),
            ..look.clone()
        };
        if self.put_look(Some(&look.name), Some(&renamed)) {
            self.activate_look(&renamed.name);
        }
    }
    /// A key while a name is typed: Enter takes it, Esc drops it, the rest types (through
    /// the input method when one composes).
    fn name_key(&mut self, event: &winit::event::KeyEvent) {
        if self.ime.1 {
            // The input method owns every key while it composes.
            return;
        }
        let Some(edit) = &mut self.ui.name_edit else {
            return;
        };
        match event.logical_key.as_ref() {
            Key::Named(NamedKey::Enter) => self.commit_name(),
            Key::Named(NamedKey::Escape) => self.ui.name_edit = None,
            Key::Named(NamedKey::Backspace) => edit.backspace(),
            _ => {
                if let Some(text) = &event.text {
                    edit.insert(text);
                }
            }
        }
    }
    /// Starts typing a new name for look `name`, with nothing composed yet.
    fn edit_name(&mut self, name: &str) {
        self.ui.name_edit = Some(rpv::ui::NameEdit::new(name));
        self.ime.1 = false;
    }
    /// Applies `family` to the active look and saves it.
    fn select_font_family(&mut self, family: String) {
        let before = self.active_look();
        let look = rpv::sub_style::SubStyle {
            family,
            ..before.clone()
        };
        if look != before {
            self.save_look(&before, look);
        }
    }
    /// A key while the font list is open: live search, arrows/PgUp/PgDn scroll, Enter picks
    /// the first match, Esc clears search before closing the list.
    fn font_key(&mut self, event: &winit::event::KeyEvent) {
        if self.ime.1 {
            return;
        }
        match event.logical_key.as_ref() {
            Key::Named(NamedKey::Escape) => {
                self.ui.back_in(self.is_one_column());
            }
            Key::Named(NamedKey::Backspace) => {
                if self.ui.font_query.pop().is_some() {
                    self.ui.font_scroll = if self.ui.font_query.is_empty() {
                        -1.0
                    } else {
                        0.0
                    };
                }
            }
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowUp) => {
                let dir = if matches!(event.logical_key.as_ref(), Key::Named(NamedKey::ArrowDown)) {
                    1.0
                } else {
                    -1.0
                };
                if let Some((max, now)) = rpv::ui::layout::font_room(&self.hits, None) {
                    self.ui.scroll_fonts_by(now, dir * PANEL_STEP_PX, max);
                }
            }
            Key::Named(NamedKey::PageDown | NamedKey::PageUp) => {
                let dir = if matches!(event.logical_key.as_ref(), Key::Named(NamedKey::PageDown)) {
                    1.0
                } else {
                    -1.0
                };
                if let Some((max, now)) = rpv::ui::layout::font_room(&self.hits, None) {
                    self.ui.scroll_fonts_by(now, dir * 6.0 * PANEL_STEP_PX, max);
                }
            }
            Key::Named(NamedKey::Enter) => {
                let q = self.ui.font_query.trim().to_lowercase();
                if !q.is_empty()
                    && let Some(family) = self
                        .font_families
                        .as_ref()
                        .and_then(|fs| fs.iter().find(|f| f.to_lowercase().contains(&q)))
                        .cloned()
                {
                    self.select_font_family(family);
                }
            }
            Key::Named(NamedKey::Space) if self.ui.font_query.is_empty() => {
                self.toggle_pause();
            }
            _ => {
                if !self.modifiers.control_key()
                    && !self.modifiers.alt_key()
                    && !self.modifiers.super_key()
                    && let Some(text) = &event.text
                {
                    let typed: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !typed.is_empty() {
                        self.ui.font_query.push_str(&typed);
                        self.ui.font_scroll = 0.0;
                    }
                }
            }
        }
    }
    /// Text input is on while a name is typed or the font list is open for live search.
    fn sync_ime(&mut self) {
        let typing = self.subtitle_editor_open();
        if !typing {
            self.ui.name_edit = None;
        }
        if self.ui.panel != rpv::ui::Panel::Settings || self.ui.looks != rpv::ui::LooksPage::Fonts {
            self.ui.font_query.clear();
            self.ui.font_preedit.clear();
            self.font_drag = None;
        }
        let wanted = self.ui.name_edit.is_some()
            || (self.ui.panel == rpv::ui::Panel::Settings
                && self.ui.looks == rpv::ui::LooksPage::Fonts);
        if wanted != self.ime.0 {
            if let Some(w) = &self.window {
                w.set_ime_allowed(wanted);
            }
            self.ime = (wanted, false);
        }
    }
    /// Esc on the countdown, or autoplay turned off during it: no next file; the player
    /// stays on the last picture, paused, until another file opens.
    fn stop_at_end(&mut self) {
        self.bg_click.clear_pending_pause();
        self.ui.next = None;
        self.session.next_file = None;
        self.session.stopped_at_end = true;
        self.paused = true;
        if let Some(p) = &mut self.playback {
            p.audio.pause(true);
        }
        eprintln!("rpv: próximo cancelado; parado no fim");
    }
    /// At the end of the file: loop, count down to the next one, stay paused, or close.
    fn at_end(&mut self, el: &ActiveEventLoop) {
        // A file shorter than the measure ended under the screen: unseen, it starts over.
        if self.fit_screen.is_some() {
            return self.fit_screen_rewind(el);
        }
        if self.session.loop_file {
            self.ui.next = None;
            self.session.next_file = None;
            self.session.stopped_at_end = false;
            self.seek_to(el, 0.0);
            if self.paused {
                self.paused = false;
                if let Some(p) = &mut self.playback {
                    p.audio.pause(false);
                }
            }
            return;
        }
        let now = Instant::now();
        if let Some(countdown) = &mut self.ui.next {
            countdown.hold(now, self.paused);
        }
        let mut next = None;
        let automated = self.opts.automated();
        let autoplay = self.settings.autoplay_next && !automated;
        let step = end_step(
            self.ui.next,
            self.session.stopped_at_end,
            autoplay,
            self.settings.keep_open,
            automated,
            now,
            || {
                next = self.sibling(1).ok().flatten();
                next.is_some()
            },
        );
        match step {
            EndStep::Wait => {}
            EndStep::Stay => {
                if !self.paused {
                    self.paused = true;
                    if let Some(p) = &mut self.playback {
                        p.audio.pause(true);
                    }
                }
            }
            EndStep::Stop => self.stop_at_end(),
            EndStep::OpenNext => {
                eprintln!("rpv: próximo automático");
                self.play_next(el);
            }
            EndStep::Start => {
                let next = next.expect("Start comes with the next file");
                eprintln!(
                    "rpv: próximo em {} s: {}",
                    rpv::ui::data::COUNTDOWN.as_secs(),
                    next.display()
                );
                self.ui.next = Some(rpv::ui::Countdown::start(now));
                self.session.next_file = Some(next);
                // The countdown screen stands alone, and Esc goes to it.
                self.ui.panel = rpv::ui::Panel::None;
            }
            EndStep::Close => {
                self.exit_requested_at.get_or_insert_with(Instant::now);
                el.exit();
            }
        }
    }
    /// Opens the file the countdown names, now.
    fn play_next(&mut self, el: &ActiveEventLoop) {
        self.ui.next = None;
        if let Some(next) = self.session.next_file.take() {
            self.save_position();
            if !self.opts.automated() {
                self.spawn_open(next, Start::Saved, None, false);
            } else if let Err(e) = self.open(next, Start::Saved) {
                self.fail(el, e);
            }
        }
    }
    fn check_monitor_change(&mut self) {
        let next = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .map(|m| MonitorKey::from_handle(&m));
        if monitor_changed(&mut self.current_monitor, next) {
            self.vrr_seen.reset();
            self.pace.reset();
            self.selection_clock.reset();
            self.display_sync.reset();
            self.even_pts.reset();
            self.live_step.reset();
            self.last_live_step_id = None;
            self.steady_oversample_seen = false;
            if let Some(media) = self.playback.as_ref() {
                media.audio.set_display_sync_speed(1.0);
            }
            self.interp.reset();
            self.pace_caps = None;
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.on_monitor_change();
            }
            #[cfg(unix)]
            if let Some(watch) = self.vrr_watch.as_ref() {
                watch.follow(self.current_monitor.as_ref().and_then(|m| m.name.clone()));
            }
            if self.opts.log_timing.is_some() {
                eprintln!("rpv: monitor changed to {:?}", self.current_monitor);
            }
        }
    }

    fn frame(&mut self, el: &ActiveEventLoop) {
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameStart);
        if self.is_minimized() {
            return;
        }
        // Hyprland grants the fullscreen only after the first (black) buffer: a picture drawn
        // before then is built, seconds on a cold shader cache, for the passing tiled size.
        if let Some(until) = self.settle_until {
            let granted = self
                .window
                .as_ref()
                .is_none_or(|w| w.fullscreen().is_some());
            if !granted && Instant::now() < until {
                return;
            }
            self.settle_until = None;
        }
        self.prepare_fit_return(el, Instant::now());
        if self.gpu.is_none() {
            return;
        }
        self.check_monitor_change();
        let Some(gpu) = self.gpu.as_mut() else { return };
        let accepted_before = gpu.accepted_present_id;
        let step = (gpu.extent().width / 240).max(1);
        let t0 = Instant::now();
        if self.ui.notice.is_some_and(|(_, until)| t0 >= until) {
            self.ui.notice = None;
        }
        let mut decode_took = Duration::ZERO;
        let mut presentation_took = Duration::ZERO;
        self.started.get_or_insert_with(Instant::now);
        #[allow(unused_mut)]
        let mut caps = gpu.present_caps();
        // The window's monitor mode, for the network's fit before the swapchain reports a refresh.
        #[allow(unused_mut)]
        let mut mode_refresh_ns = None;
        #[cfg(unix)]
        if let Some(window) = &self.window {
            let monitor = window.current_monitor();
            mode_refresh_ns = monitor
                .as_ref()
                .and_then(|m| m.refresh_rate_millihertz())
                .filter(|&mhz| mhz > 0)
                .map(|mhz| 1_000_000_000_000 / u64::from(mhz));
            // Compositor IPC or DRM KMS reports VRR even when NVIDIA's presentation timing does not.
            // Raw DRM KMS is CRTC-scoped, so gate it by `!self.occluded` to avoid disabling idle hold.
            let watched_vrr = self.vrr_watch.as_ref().is_some_and(|watch| {
                watch.follow(monitor.as_ref().and_then(|m| m.name()));
                watch.on() && (watch.is_compositor_scoped() || !self.occluded)
            });
            use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
            let wayland = window
                .display_handle()
                .is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)));
            // A fixed Wayland fullscreen window has one unambiguous output mode.
            if wayland && window.fullscreen().is_some() && !caps.vrr && !watched_vrr {
                gpu.set_monitor_refresh(monitor.and_then(|m| m.refresh_rate_millihertz()));
            } else {
                gpu.set_monitor_refresh(None);
            }
            caps = gpu.present_caps();
            caps.vrr |= watched_vrr;
        }
        #[cfg(windows)]
        if let Some(window) = &self.window {
            use winit::platform::windows::MonitorHandleExtWindows;
            let mon = window.current_monitor();
            gpu.set_win32_hmonitor(mon.as_ref().map_or(0, |m| m.hmonitor()));
            let refresh = mon
                .and_then(|m| m.refresh_rate_millihertz())
                .filter(|&mhz| mhz > 0);
            mode_refresh_ns = refresh.map(|mhz| 1_000_000_000_000 / u64::from(mhz));
            // DWM composes a fullscreen window at the monitor's mode unless VRR drives it.
            let fixed = window.fullscreen().is_some() && !caps.vrr;
            gpu.set_monitor_refresh(refresh.filter(|_| fixed));
            caps = gpu.present_caps();
        }
        if caps.vrr && caps.min_refresh_ns == 0 {
            caps.min_refresh_ns = mode_refresh_ns.unwrap_or(0);
        }
        if caps.vrr != self.last_caps_vrr {
            self.last_caps_vrr = caps.vrr;
            self.vrr_seen.reset();
        }
        let flags =
            |c: rpv::pacing::PresentCaps| (c.absolute, c.monotonic, c.vrr, c.min_refresh_ns > 0);
        if self.opts.log_timing.is_some() && self.pace_caps.map(flags) != Some(flags(caps)) {
            eprintln!("rpv: present caps {caps:?}");
            self.pace_caps = Some(caps);
        }
        // In-between pictures take every refresh at the screen's top rate (the nearest path,
        // proven in I3); everything else paces exactly when the screen allows it.
        // Non-1.0x playback speed suspends exact pacing and frame interpolation.
        let normal_speed = (self.session.speed - 1.0).abs() < 1e-3;
        match gpu.retry_after_full_vram() {
            Ok(false) => {}
            Ok(true) => self.interp.reset(),
            Err(e) => return self.fail(el, e),
        }
        let interp_target = gpu.interp_target(self.settings.interp).ok();
        let building = normal_speed
            && self.interp.mode.between()
            && self.interp.unavailable.is_none()
            && interp_target.is_some();
        let exact = if building || !normal_speed {
            None
        } else {
            self.settings
                .pacing
                .exact_for_step(caps, self.frame_step_ns)
        };
        // Hyprland turns VRR on a few hundred ms before the panel follows: the first picture
        // waits for the panel, at most 500 ms, so playing starts on the even spacing. A monitor
        // where VRR never turns on only waits for the watcher to read it (and 150 ms).
        #[cfg(unix)]
        let (vrr_expected, vrr_read) = if let Some(watch) = &self.vrr_watch {
            (
                watch.expects()
                    && self
                        .window
                        .as_ref()
                        .is_some_and(|w| w.fullscreen().is_some())
                    && !building
                    && self.settings.pacing != rpv::pacing::Mode::Nearest,
                watch.read(),
            )
        } else {
            (false, true)
        };
        #[cfg(windows)]
        let (vrr_expected, vrr_read) = {
            let fullscreen = self
                .window
                .as_ref()
                .is_some_and(|w| w.fullscreen().is_some());
            (
                rpv::hdr_win32::windows_vrr_expects(
                    self.hdr_win32.allow_tearing(),
                    gpu.safe_mode(),
                    fullscreen,
                ) && !building
                    && self.settings.pacing != rpv::pacing::Mode::Nearest,
                true,
            )
        };
        #[cfg(not(any(unix, windows)))]
        let (vrr_expected, vrr_read) = (false, true);
        let media_ready_before = self.playback.as_ref().is_some_and(|m| {
            m.seeking().is_none() && (m.current.is_some() || m.video_index == u32::MAX)
        });
        if self.preroll && media_ready_before {
            self.preroll_since.get_or_insert_with(Instant::now);
        }
        // The spacing of the presents paced so far (the last frame's): one the panel shows on
        // the same times with or without VRR has nothing to wait for.
        let spacing = self.pace_exact.then(|| self.pace.last_spacing()).flatten();
        let vrr_settling = self.preroll
            && vrr_expected
            && self.preroll_since.is_some_and(|t| {
                rpv::pacing::vrr_settling(t.elapsed(), vrr_read, caps.vrr, &self.vrr_seen, spacing)
            });
        if exact.is_some() != self.pace_exact {
            self.pace_exact = exact.is_some();
            self.pace.reset();
            self.interp.reset();
            self.selection_clock.reset();
            self.display_sync.reset();
            self.even_pts.reset();
            self.live_step.reset();
            self.last_live_step_id = None;
            self.steady_oversample_seen = false;
            if let Some(media) = self.playback.as_ref() {
                media.audio.set_display_sync_speed(1.0);
            }
            if self.opts.log_timing.is_some() {
                eprintln!("rpv: pacing exact={} caps={caps:?}", self.pace_exact);
            }
        }
        if let Some(w) = self.window.as_ref()
            && gpu.needs_wayland_present_fallback()
        {
            gpu.ensure_wayland_present(w);
        }
        self.pace_screen = None;
        gpu.still = false;
        let media_step = if let Some(media) = self.playback.as_mut() {
            let fit_return = self.fit_return_generation == Some(media.command_generation());
            let held = self.paused
                || media.stalled()
                || (self.preroll && !media.leading_audio())
                || (self.seek_resume_pending && fit_return)
                || (media.seeking().is_some() && !media.preparing_fit_return());
            let clock = media.presentation_clock();
            // At a file's start the clock reads 0 until the audio, still behind the queued
            // presents, reaches it: holding then keeps the anchor off a clamped clock.
            let held_exact = held || clock <= 0.0;
            // The present's target, the media instant it shows, the audio clock then, the
            // instant whose frame it shows, and the steady instant an in-between picture shows.
            let (target, position, audio_at, select_at, shown_at, ds_step, steady_window) =
                if let Some(min) = exact {
                    let now = rpv_core::clock::monotonic_ns();
                    let to_ns = |seconds: f64| (seconds * 1e9).round() as i64;
                    let frame = media.current.as_ref().map(|f| {
                        let pts_ns = to_ns(rpv::playback::seconds(f.pts(), media.time_base));
                        let next_ns = media.next_pts().map(to_ns);
                        if self.deint_was_bob
                            && let Some(nx) = next_ns
                            && (25_000_000..=100_000_000).contains(&(nx - pts_ns))
                        {
                            let mid = pts_ns + (nx - pts_ns) / 2;
                            if self.deint_second_field {
                                rpv::pacing::Span {
                                    pts_ns: mid,
                                    next_ns: Some(nx),
                                }
                            } else {
                                rpv::pacing::Span {
                                    pts_ns,
                                    next_ns: Some(mid),
                                }
                            }
                        } else {
                            rpv::pacing::Span { pts_ns, next_ns }
                        }
                    });
                    // Under VRR the screen has no grid: a present misses only when its time has
                    // passed, not when the one before it landed a little late.
                    let earliest = if caps.vrr {
                        now + VRR_LEAD_NS
                    } else {
                        gpu.presentation_target_ns()
                    };
                    self.pace.vrr = caps.vrr;
                    let slot = self
                        .pace
                        .next(now, to_ns(clock), earliest, frame, min, held_exact);
                    gpu.aim(slot.target_ns);
                    self.pace_screen = Some(rpv::ui::data::ScreenPace {
                        hz: 1e9 / slot.step_ns.max(1) as f64,
                        per_frame: slot.slots,
                        vrr: caps.vrr,
                    });
                    let position = slot.media_ns as f64 / 1e9;
                    let audio_at = clock
                        + if held_exact {
                            0.0
                        } else {
                            (slot.target_ns as f64 - now as f64) / 1e9
                        };
                    // Frames start on the even grid, their timestamps up to a time-base quantum away:
                    // half a present's spacing keeps each present on its own frame.
                    media.audio.set_display_sync_speed(1.0);
                    let select = position + slot.step_ns as f64 / 2e9;
                    (
                        slot.target_ns,
                        position,
                        audio_at,
                        select,
                        position,
                        None,
                        None,
                    )
                } else {
                    let target = gpu.presentation_target_ns();
                    let lead_speed = if self.display_sync.is_locked() {
                        self.display_sync.current_speed()
                    } else {
                        self.session.speed
                    };
                    let position = clock
                        + if held {
                            0.0
                        } else {
                            target.saturating_sub(rpv_core::clock::monotonic_ns()) as f64 / 1e9
                                * lead_speed
                        };
                    let effective_step_ns = self.live_step.median_step_ns().or(self.frame_step_ns);
                    let want_oversample = self.settings.interp == rpv::interp::Mode::Steady
                        && self.settings.steady_oversample;
                    let anchor_frame_ns = media.current.as_ref().map(|f| {
                        (rpv::playback::seconds(f.pts(), media.time_base) * 1e9).round() as i64
                    });
                    let ds_inputs = rpv::display_sync::DisplaySyncInputs {
                        interp_mode: self.interp.mode,
                        pacing_mode: self.settings.pacing,
                        vrr: caps.vrr,
                        normal_speed,
                        paused: self.paused,
                        stalled: media.stalled(),
                        trusted_scanout: gpu.scanout_timestamps_trusted(),
                        source_fps: effective_step_ns.filter(|&s| s > 0).map(|s| 1e9 / s as f64),
                        refresh_ns: gpu.refresh_period_ns(),
                    };
                    let prev_ds = (self.display_sync.is_locked(), self.display_sync.reanchors());
                    let (selection_position, ds_step, steady_window) =
                        if held || !normal_speed || self.deint_was_bob {
                            self.selection_clock.reset();
                            self.display_sync.step_window(
                                gpu.present_id + 1,
                                (position * 1e9).round() as i64,
                                rpv::display_sync::DisplaySyncInputs {
                                    paused: true,
                                    ..ds_inputs
                                },
                                anchor_frame_ns,
                                want_oversample,
                            );
                            self.steady_oversample_seen = false;
                            media.audio.set_display_sync_speed(1.0);
                            (position, None, None)
                        } else if let Some(step_res) = self.display_sync.step_window(
                            gpu.present_id + 1,
                            (position * 1e9).round() as i64,
                            ds_inputs,
                            anchor_frame_ns,
                            want_oversample,
                        ) {
                            self.selection_clock.reset();
                            media.audio.set_display_sync_speed(step_res.speed);
                            let oversample_cadence = want_oversample
                                && (step_res.lock.kind == rpv::display_sync::LockKind::Fractional
                                    || (step_res.lock.ratio - step_res.lock.ratio.round()).abs()
                                        > 1e-3);
                            if !oversample_cadence {
                                self.steady_oversample_seen = false;
                            }
                            let step_ns = effective_step_ns.unwrap_or(41_708_333) as f64;
                            let audio_delay_ns = f64::from(self.session.audio_delay_ms) * 1e6;
                            let window = oversample_cadence.then_some((
                                step_res.phase_ns as f64 + audio_delay_ns,
                                step_res.phase_ns as f64 + audio_delay_ns + step_res.media_step_ns,
                                step_ns,
                            ));
                            (
                                step_res.phase_ns as f64 / 1e9,
                                Some((step_res, oversample_cadence, step_ns, audio_delay_ns)),
                                window,
                            )
                        } else {
                            self.steady_oversample_seen = false;
                            media.audio.set_display_sync_speed(1.0);
                            let before = self.selection_clock.reanchors();
                            let phase = self.selection_clock.at(
                                gpu.present_id + 1,
                                (position * 1e9).round() as i64,
                                gpu.refresh_period_ns(),
                            );
                            if self.opts.log_timing.is_some()
                                && self.selection_clock.reanchors() != before
                            {
                                eprintln!(
                                    "rpv: selection_reanchor seq={} count={}",
                                    gpu.present_id + 1,
                                    self.selection_clock.reanchors(),
                                );
                            }
                            (phase as f64 / 1e9, None, None)
                        };
                    let cur_ds = (self.display_sync.is_locked(), self.display_sync.reanchors());
                    if self.opts.log_timing.is_some()
                        && (cur_ds != prev_ds || self.display_sync_logged != Some(cur_ds))
                    {
                        self.display_sync_logged = Some(cur_ds);
                        let (kind, ratio, speed, refresh_hz) = self
                            .display_sync
                            .status()
                            .map_or((None, 0.0, 1.0, 0.0), |l| {
                                (Some(l.kind), l.ratio, l.speed, l.refresh_hz)
                            });
                        eprintln!(
                            "rpv: display_sync locked={} kind={kind:?} ratio={ratio:.4} speed={speed:.6} refresh_hz={refresh_hz:.3} reanchors={} oversample={}",
                            cur_ds.0,
                            cur_ds.1,
                            steady_window.is_some()
                        );
                    }
                    let select_at = selection_position
                        + if held || self.interp.camera_rife {
                            0.0
                        } else {
                            gpu.refresh_period_ns() as f64 / 2e9 * lead_speed
                        };
                    (
                        target,
                        position,
                        position,
                        select_at,
                        selection_position,
                        ds_step,
                        steady_window,
                    )
                };
            let audio_delay_s = f64::from(self.session.audio_delay_ms) / 1000.0;
            let select_at = (select_at + audio_delay_s).max(0.0);
            let shown_at = if self.interp.camera_rife {
                (shown_at + audio_delay_s).max(0.0)
            } else {
                shown_at
            };
            let had_current = media.current.is_some();
            if let Some((step_res, oversample_cadence, step_ns, audio_delay_ns)) = ds_step {
                let limit_ns = (step_res.phase_ns as f64
                    + audio_delay_ns
                    + if oversample_cadence {
                        0.001 * step_res.media_step_ns
                    } else {
                        0.5 * step_res.media_step_ns
                    })
                .max(0.0);
                if let Err(e) = media.advance_dequantized(limit_ns, step_ns, &mut self.even_pts) {
                    return self.fail(el, e);
                }
            } else if let Err(e) = media.advance(select_at) {
                return self.fail(el, e);
            }
            if let Some(cur) = media.current.as_ref()
                && self.last_live_step_id != Some(cur.identity())
            {
                let cur_pts_ns =
                    (rpv::playback::seconds(cur.pts(), media.time_base) * 1e9).round() as i64;
                self.last_live_step_id = Some(cur.identity());
                self.live_step.observe(cur_pts_ns);
                let step_ns = self
                    .live_step
                    .median_step_ns()
                    .or(self.frame_step_ns)
                    .unwrap_or(41_708_333) as f64;
                self.even_pts.map(cur_pts_ns, step_ns);
            }
            if !had_current && media.current.is_some() && self.preroll {
                self.preroll_start_id = gpu.present_id + 1;
                self.preroll_since = None;
            }
            // A seek in flight put its first picture or its target on screen: pacing and
            // in-between pictures start over from it; at the target, defer audio resume until
            // after this landed frame is submitted via `resume_after(until)`.
            let jump = media.take_jump();
            self.arrow_seek = self
                .arrow_seek
                .and_then(|seek| seek.observe(media.command_generation(), jump));
            if let Some(jump) = jump {
                self.selection_clock.reset();
                self.display_sync.reset();
                self.even_pts.reset();
                self.live_step.reset();
                self.last_live_step_id = None;
                self.steady_oversample_seen = false;
                media.audio.set_display_sync_speed(1.0);
                self.pace.reset();
                self.interp.reset();
                self.comb_tracker.reset();
                self.deint_second_field = false;
                self.deint_was_bob = false;
                self.deint_last_frame_id = None;
                self.deint_gpu_probe_seq = 0;
                gpu.reset_deinterlacer();
                gpu.video_pts = None;
                if jump == rpv::playback::Jump::Landed {
                    if self.preroll {
                        self.preroll_start_id = gpu.present_id + 1;
                        self.preroll_since = None;
                    } else {
                        self.seek_resume_pending = !self.paused && !media.leading_audio();
                    }
                    if !self.seek_resume_pending && !media.leading_audio() && !media.audio.paused()
                    {
                        media.audio.pause(true);
                    }
                }
            }
            if !self.paused
                && !self.seek_resume_pending
                && let Err(error) = media.start_leading_audio(|media, picture| {
                    gpu.set_upscaled_master(media.upscaled_master());
                    gpu.prepare_video_start(picture, self.settings.interp == rpv::interp::Mode::Off)
                })
            {
                return self.fail(el, error);
            }
            let held = self.paused
                || media.stalled()
                || (self.preroll && !media.leading_audio())
                || (self.seek_resume_pending && fit_return)
                || (media.seeking().is_some() && !media.preparing_fit_return());
            decode_took = t0.elapsed();
            // Draws each source frame gets and the time between presents, for the network's
            // fit, from inputs that change only at discrete moments: the file's nominal step, the
            // pacing mode, the reported refresh (the monitor mode's until the swapchain reports).
            let pace = exact.map(|min_refresh| (min_refresh, caps.vrr));
            let refresh = gpu.reported_refresh_ns().or(mode_refresh_ns);
            gpu.set_file_step(self.frame_step_ns);
            gpu.set_frame_draws(
                rpv::neural_slices::frame_draws(self.frame_step_ns, pace, refresh),
                rpv::neural_slices::present_interval_ns(self.frame_step_ns, pace, refresh),
            );
            Some((target, position, audio_at, shown_at, held, steady_window))
        } else {
            None
        };
        let has_current = self.playback.as_ref().is_some_and(|m| m.current.is_some());
        let playing = has_current && media_step.as_ref().is_some_and(|s| !s.4);
        let mut media_visible = false;
        let mut stable_position = None;
        let drawn = if let (
            Some(media),
            Some((target, position, audio_at, shown_at, held, steady_window)),
        ) = (self.playback.as_mut(), media_step)
            && (has_current
                || (media.leading_audio() && self.home.is_none() && self.pending_open.is_none()))
        {
            if has_current {
                gpu.set_grain_model(media.grain_model().copied());
                gpu.set_scan_over(media.scan_over());
                gpu.set_grain_floor(media.grain_floor());
                gpu.set_upscaled_master(media.upscaled_master());
                if self.settings.image_neural == rpv::neural::NeuralKey::Auto
                    && let Some(content) = self.series_content
                {
                    gpu.set_content(content);
                    gpu.set_anime_shelf(content == rpv::neural::Content::Anime);
                } else {
                    gpu.set_content(media.content());
                    gpu.set_anime_shelf(media.anime_shelf());
                }
            }
            let source = media.current.as_ref();
            let mut deint_comb_probe: Option<Option<&rpv::playback::Frame>> = None;
            let mut deint_request_data: Option<(u8, bool, u64, i64)> = None;
            if let Some(score) = gpu.take_comb_result() {
                self.comb_tracker.observe(score);
            }
            if let Some(cur) = source {
                let cur_id = cur.identity();
                if self.deint_last_frame_id != Some(cur_id) {
                    self.deint_last_frame_id = Some(cur_id);
                    self.deint_second_field = false;
                    if cur.scan_mode() == rpv_core::ScanMode::Unknown && self.settings.deinterlace {
                        match cur {
                            rpv::playback::Frame::Cpu(fc) => {
                                let prev_cpu = media.previous.as_ref().and_then(|pf| match pf {
                                    rpv::playback::Frame::Cpu(p) => Some(p),
                                    rpv::playback::Frame::Gpu(_) => None,
                                });
                                let score = rpv::deinterlace::comb_metric_cpu(fc, prev_cpu);
                                self.comb_tracker.observe(score);
                            }
                            rpv::playback::Frame::Gpu(_) => {
                                if self.comb_tracker.should_probe_gpu(self.deint_gpu_probe_seq) {
                                    deint_comb_probe = Some(media.previous.as_ref());
                                }
                                self.deint_gpu_probe_seq =
                                    self.deint_gpu_probe_seq.saturating_add(1);
                            }
                        }
                    }
                }
                let effective_scan = self
                    .comb_tracker
                    .resolve_scan_mode(cur.scan_mode(), self.settings.deinterlace);
                let cur_pts_s = rpv::playback::seconds(cur.pts(), media.time_base);
                let frame_dur_s = media
                    .next_pts()
                    .map(|nx| (nx - cur_pts_s).max(0.0))
                    .filter(|&d| d > 0.001 && d < 1.0)
                    .or_else(|| self.frame_step_ns.map(|ns| ns as f64 / 1e9))
                    .unwrap_or(1.0 / 30.0);
                let bob_mode = rpv::deinterlace::BobPolicy::select(
                    effective_scan,
                    frame_dur_s,
                    self.session.speed,
                    0.0,
                    self.deint_env_override,
                );
                let is_bob = bob_mode == rpv::deinterlace::BobMode::Bob2x;
                self.deint_was_bob = is_bob;
                if is_bob && !held {
                    let half = cur_pts_s + frame_dur_s * 0.45;
                    if shown_at >= half {
                        self.deint_second_field = true;
                    }
                }
                if let Some(scan) = effective_scan {
                    let (parity, is_first_field) =
                        rpv::deinterlace::field_params(scan, is_bob && self.deint_second_field);
                    let pic_id = rpv::deinterlace::deinterlaced_picture_id(cur_id, parity);
                    let pts_shift_us = if is_bob && self.deint_second_field {
                        (frame_dur_s * 0.5e6).round() as i64
                    } else {
                        0
                    };
                    deint_request_data = Some((parity, is_first_field, pic_id, pts_shift_us));
                }
            } else {
                self.deint_was_bob = false;
                self.deint_second_field = false;
            }
            'draw_media: {
                let interp_start = Instant::now();
                let interp_period = gpu.refresh_period_ns();
                let active = interp_target.filter(|_| normal_speed && deint_request_data.is_none());
                let mut post_steady_est = false;
                let (cr_synth, kind, post_run_mode) = if let (Some(source), Some(output)) =
                    (source, active)
                {
                    let _ = output;
                    let interp_avail = if self.settings.interp == rpv::interp::Mode::Steady {
                        gpu.steady_est_failure().is_none()
                    } else {
                        gpu.camera_rife_failure().is_none()
                    };
                    // Rotated pictures bypass the image graph even when filters are enabled.
                    let (mode, rife2x) = if rpv::neural::RIFE2X_RUNNER {
                        let metadata = source
                            .metadata()
                            .resolve_for(frame_bits(source), source.height())
                            .metadata;
                        // PQ or HLG.
                        let hdr = matches!(metadata.color.value.transfer, 16 | 18);
                        gpu.paired_mode(self.settings.interp, hdr, source, interp_avail)
                    } else {
                        (self.settings.interp, false)
                    };
                    let run_mode = gpu.camera_rife_pre_draw(
                        self.settings.interp,
                        mode,
                        rife2x,
                        rpv::motion_path::lock_on(),
                        source,
                    );
                    let use_steady_est = mode == rpv::interp::Mode::Steady
                        || (mode == rpv::interp::Mode::Off && rpv::motion_path::lock_on());
                    gpu.steady_est_pre_draw(use_steady_est);
                    self.interp.unavailable = if self.settings.interp == rpv::interp::Mode::Steady {
                        gpu.steady_est_failure()
                    } else {
                        gpu.camera_rife_failure()
                    };
                    let camera_rife = matches!(
                        run_mode,
                        rpv::interp::RifeRunMode::Camera | rpv::interp::RifeRunMode::All
                    );
                    if (mode, rife2x, camera_rife, run_mode)
                        != (
                            self.interp.mode,
                            self.interp.rife2x,
                            self.interp.camera_rife,
                            self.interp.run_mode,
                        )
                    {
                        self.interp.mode = mode;
                        self.interp.rife2x = rife2x;
                        self.interp.camera_rife = camera_rife;
                        self.interp.run_mode = run_mode;
                        self.interp.reset();
                    }
                    let (picture, synth, slice) = gpu.picture_cost_ns();
                    self.interp.set_picture_cost(picture, synth, slice);
                    match run_mode {
                        rpv::interp::RifeRunMode::Off => {
                            if mode == rpv::interp::Mode::Steady {
                                post_steady_est = true;
                                let reports = gpu.take_steady_est_detections();
                                if !reports.is_empty() {
                                    self.interp.ingest_rife_detections(&reports);
                                }
                                let (cs, kind) = self.interp.poll_and_pick_steady(
                                    media,
                                    shown_at,
                                    interp_period,
                                    held,
                                );
                                (cs, kind, run_mode)
                            } else if rpv::motion_path::lock_on() {
                                post_steady_est = true;
                                let reports = gpu.take_steady_est_detections();
                                if !reports.is_empty() {
                                    self.interp.ingest_rife_detections(&reports);
                                }
                                self.interp.hold_lock_only(media);
                                (None, rpv::interp::Kind::HoldOff, run_mode)
                            } else {
                                self.interp.lock_shift = None;
                                (None, rpv::interp::Kind::HoldOff, run_mode)
                            }
                        }
                        rpv::interp::RifeRunMode::Camera | rpv::interp::RifeRunMode::All => {
                            let all_motion = run_mode == rpv::interp::RifeRunMode::All;
                            self.interp
                                .set_camera_rife_half1_ns(gpu.camera_rife_half1_est_ns());
                            let to_ns = |f: &rpv::playback::Frame| {
                                (rpv::playback::seconds(f.pts(), media.time_base) * 1e9).round()
                                    as i64
                            };
                            let dist_ids = gpu
                                .camera_rife_resolve_distinct_pair(source, media.upcoming())
                                .map(|(fa, fb)| {
                                    let raw_pair = (fa.identity(), fb.identity());
                                    let a_ns = gpu.camera_rife_canonical_a_ns(raw_pair, to_ns(fa));
                                    (fa.identity(), fb.identity(), a_ns, to_ns(fb))
                                });
                            let pair_ids = dist_ids.map(|(a, b, _, _)| (a, b));
                            let canon_pair_a =
                                pair_ids.map(|p| gpu.camera_rife_canonical_pair(p).0);
                            let cur_rep = pair_ids.and_then(|p| gpu.camera_rife_pan_report_for(p));
                            let cur_admitted = cur_rep.is_some_and(|r| {
                                if all_motion {
                                    !r.is_cut && !r.is_dup
                                } else {
                                    r.is_pan
                                }
                            });
                            if let Some(p) = pair_ids
                                && !self.interp.will_reuse_camera_rife(
                                    canon_pair_a.unwrap_or(p.0),
                                    cur_rep.is_some(),
                                    cur_admitted,
                                    cur_rep.is_some_and(|r| r.is_cut),
                                    cur_rep.is_some_and(|r| r.is_dup),
                                )
                            {
                                gpu.camera_rife_wait_pending_pair(p);
                            }
                            let rep = pair_ids.and_then(|p| gpu.camera_rife_pan_report_for(p));
                            let span = dist_ids.map(|(_, _, a_ns, b_ns)| (a_ns, b_ns));
                            let pair_ready = pair_ids.is_some_and(|p| gpu.camera_rife_can_synth(p));
                            if let (Some((a_id, b_id, a_ns, b_ns)), Some(r)) = (dist_ids, rep)
                                && (all_motion || r.is_pan)
                                && !r.is_cut
                                && !r.is_dup
                                && pair_ready
                                && self.interp.want_camera_rife_dump(a_ns, b_ns)
                            {
                                let find_f = |id| {
                                    media
                                        .current
                                        .iter()
                                        .chain(media.upcoming())
                                        .find(|f| f.identity() == id)
                                };
                                if let (Some(fa), Some(fb)) = (find_f(a_id), find_f(b_id)) {
                                    let mut do_dump = || {
                                        let (ayuv, aw, ah) = gpu::frame_to_yuv420_bytes(fa);
                                        let (byuv, bw, bh) = gpu::frame_to_yuv420_bytes(fb);
                                        if let Some(d) = self.interp.debug_mut() {
                                            d.save_yuv420_bytes(
                                                &format!("{a_ns}-a"),
                                                &ayuv,
                                                a_ns,
                                                b_ns,
                                                -1,
                                                [0.0, 0.0],
                                                aw,
                                                ah,
                                            );
                                            d.save_yuv420_bytes(
                                                &format!("{a_ns}-b"),
                                                &byuv,
                                                a_ns,
                                                b_ns,
                                                4097,
                                                [0.0, 0.0],
                                                bw,
                                                bh,
                                            );
                                        }
                                        for &alpha in &rpv::interp_debug::DUMP_ALPHAS {
                                            if let Ok((yuv, w, h)) =
                                                gpu.camera_rife_dump_pair(fa, fb, alpha)
                                                && let Some(d) = self.interp.debug_mut()
                                            {
                                                let q12 = (alpha * 4096.0).round() as i64;
                                                let name = format!("{a_ns}-{q12}");
                                                d.save_yuv420_bytes(
                                                    &name,
                                                    &yuv,
                                                    a_ns,
                                                    b_ns,
                                                    q12,
                                                    [r.h_cam[2], r.h_cam[5]],
                                                    w,
                                                    h,
                                                );
                                            }
                                        }
                                    };
                                    if std::env::var_os("RPV_TEST_AUDIO_CLOCK").is_some() {
                                        let paused = media.audio.proof_dump(do_dump);
                                        if let Some(start) = &mut self.started {
                                            *start += paused;
                                        }
                                        gpu.proof_dump(paused);
                                    } else {
                                        do_dump();
                                    }
                                }
                            }
                            let rep_matches = rep;
                            let canon_pair_a = rep_matches
                                .and_then(|r| r.pair.map(|p| p.0))
                                .or(canon_pair_a);
                            let in_flight_pan = rep_matches.is_none()
                                && gpu.camera_rife_pan_report().is_some_and(|r| r.is_pan)
                                && pair_ids.is_some_and(|p| gpu.camera_rife_in_flight_pair(p));
                            let input = rpv::interp::CameraRifeInput {
                                pan_pair: pair_ids,
                                is_pan: rep_matches.is_some_and(|r| r.is_pan) || in_flight_pan,
                                is_dup: rep_matches.is_some_and(|r| r.is_dup),
                                is_cut: rep_matches.is_some_and(|r| r.is_cut),
                                run: rep_matches
                                    .or_else(|| gpu.camera_rife_pan_report())
                                    .map_or(0, |r| r.run),
                                m_cam: rep_matches.map_or(0.0, |r| r.m_cam),
                                sigma_bg: rep_matches.map_or(0.0, |r| r.sigma_bg),
                                h_cam_xy: rep_matches
                                    .map_or([0.0, 0.0], |r| [r.h_cam[2], r.h_cam[5]]),
                                rep_ready: rep_matches.is_some(),
                                no_coop: gpu.camera_rife_no_coop(),
                                last_was_sliced: gpu.camera_rife_last_was_sliced(),
                                pair_ready,
                                span,
                                canon_pair_a,
                                all_motion,
                            };
                            let (cs, kind) = self.interp.poll_and_pick_camera_rife(
                                media,
                                shown_at,
                                interp_period,
                                held,
                                input,
                            );
                            if all_motion && !held {
                                gpu.note_completa_late(kind == rpv::interp::Kind::LatePair);
                            }
                            (cs, kind, run_mode)
                        }
                    }
                } else {
                    let want_lock =
                        has_current && rpv::motion_path::lock_on() && deint_request_data.is_none();
                    gpu.steady_est_pre_draw(want_lock);
                    if want_lock {
                        post_steady_est = true;
                        let reports = gpu.take_steady_est_detections();
                        if !reports.is_empty() {
                            self.interp.ingest_rife_detections(&reports);
                        }
                        self.interp.hold_lock_only(media);
                    }
                    (
                        None,
                        rpv::interp::Kind::HoldOff,
                        rpv::interp::RifeRunMode::Off,
                    )
                };
                let frame = source;
                let (mut source_pts_us, raw_subtitle_ms) = frame_times(
                    frame.map(rpv::playback::Frame::pts),
                    media.time_base,
                    position,
                );
                let dump_tag = if let Some(source) = source {
                    let dump_tag = self.interp.encoded_dump_tag.take();
                    gpu.lock_shift = self.interp.lock_shift;
                    if !held {
                        self.stats.count(kind, Instant::now(), gpu.neural_counts());
                    }
                    let interp = (&self.interp, self.settings.interp);
                    self.stats.display_sync = self.display_sync.status();
                    self.stats.steady_oversample_active = self.interp.mode
                        == rpv::interp::Mode::Steady
                        && self.settings.steady_oversample
                        && steady_window.is_some()
                        && self.steady_oversample_seen;
                    fill_stats(&mut self.stats, &mut self.stats_said, interp, gpu);
                    if let Some(profile) = &mut self.interp_profile
                        && self.interp.mode != rpv::interp::Mode::Off
                    {
                        use std::io::Write;
                        let (alpha, shift) = self.interp.last_step;
                        let _ = writeln!(
                            profile,
                            "{},{},{},{:.3},{:.3},{},{}",
                            gpu.present_id + 1,
                            kind.name(),
                            (alpha * 4096.0).round() as u32,
                            shift[0],
                            shift[1],
                            interp_start.elapsed().as_nanos(),
                            self.interp.last_taps,
                        );
                    }
                    if kind == rpv::interp::Kind::Interp
                        && let Some(ns) = self.interp.last_instant_ns
                    {
                        source_pts_us = ns / 1000;
                    }
                    if let Some((_, _, _, pts_shift_us)) = deint_request_data {
                        source_pts_us = source_pts_us.saturating_add(pts_shift_us);
                    }
                    if let Some(proof) = self.proof_dump.as_mut()
                        && !self.preroll
                        && proof.stage == 0
                        && source_pts_us >= proof.target_pts_us
                    {
                        proof.stage = 1;
                        self.paused = true;
                        media.audio.pause(true);
                    }
                    gpu.stamp(source_pts_us, target, (audio_at * 1e9) as i64, held);
                    if self.last_picture != Some(source.identity()) {
                        self.last_picture = Some(source.identity());
                        self.rate
                            .picture(rpv::playback::seconds(source.pts(), media.time_base));
                    }
                    dump_tag
                } else {
                    None
                };
                let subtitle_ms = raw_subtitle_ms - i64::from(self.session.sub_delay_ms);
                let sub_position =
                    (position - f64::from(self.session.sub_delay_ms) / 1000.0).max(0.0);
                let fixture = self.opts.ui_test.and_then(|ui| {
                    ui.fixture_in((gpu.extent().width, gpu.extent().height), self.ui_lang)
                });
                // Plain text in any look but "Default", and styled subtitles when the look is
                // forced on them, go through the subtitle renderer.
                let secondary_active = media.has_secondary_subtitle() && media.subtitles_visible;
                let secondary_synthetic =
                    self.opts.text_test.is_none() && media.secondary_plain_subtitles();
                let secondary_rich = (media.secondary_rich_subtitles() || secondary_synthetic)
                    && self.fit_screen.is_none();
                let synthetic = self.opts.text_test.is_none() && media.plain_subtitles();
                // The measuring screen covers the video: no subtitles under it.
                let rich = (media.rich_subtitles() || synthetic || secondary_rich)
                    && self.fit_screen.is_none();
                let effective_sub_style_ass = self
                    .series_sub_style_ass
                    .unwrap_or(self.settings.sub_style_ass);
                let (primary_adjust, sec_adjust) = sub_adjusts_for(&self.settings);
                let scale_factor = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                let looks_open = rpv::ui::layout::subtitle_editor_open(
                    &self.ui,
                    (gpu.extent().width, gpu.extent().height),
                    scale_factor,
                );
                let secondary_style_name = self
                    .settings
                    .sub_secondary_style
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.settings.sub_style);
                let need_look = synthetic
                    || (effective_sub_style_ass
                        && rich
                        && matches!(
                            media.subtitle_codec(),
                            Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                        ));
                let forced_look = need_look.then(|| {
                    rpv::sub_style::find(
                        &self.sub_styles,
                        self.settings.sub_size,
                        &self.settings.sub_style,
                    )
                });
                let need_sec_look = secondary_synthetic
                    || (effective_sub_style_ass
                        && secondary_rich
                        && matches!(
                            media.secondary_subtitle_codec(),
                            Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                        ));
                let secondary_forced_look = need_sec_look.then(|| {
                    rpv::sub_style::find(
                        &self.sub_styles,
                        self.settings.sub_size,
                        secondary_style_name,
                    )
                });
                let preview_text = (looks_open
                    && self.fit_screen.is_none()
                    && self.opts.text_test.is_none())
                .then(|| {
                    if self.home.is_some() {
                        return rpv::ui::Msg::SubPreviewSample.text(self.ui_lang).to_owned();
                    }
                    let cues = media.subtitle_cues();
                    let dialogue = |c: &&rpv::subtitle::Cue| {
                        c.bitmap.is_none()
                            && c.ass
                                .as_ref()
                                .is_none_or(|a| !rpv::sub_style::is_sign(&a.event))
                    };
                    let extract = |c: &rpv::subtitle::Cue| -> Option<String> {
                        let raw = c.plain_text();
                        if raw.trim().is_empty() {
                            return None;
                        }
                        let cleaned = if self.settings.sub_strip_sdh {
                            rpv::subtitle::strip_sdh_text(&raw)
                        } else {
                            raw.into_owned()
                        };
                        (!cleaned.trim().is_empty()).then_some(cleaned)
                    };
                    let active = cues
                        .iter()
                        .filter(dialogue)
                        .filter(|c| c.start <= sub_position && sub_position < c.end)
                        .find_map(extract);
                    let nearest = active.or_else(|| {
                        cues.iter()
                            .filter(dialogue)
                            .min_by(|a, b| {
                                (a.start - sub_position)
                                    .abs()
                                    .total_cmp(&(b.start - sub_position).abs())
                            })
                            .and_then(extract)
                    });
                    nearest.unwrap_or_else(|| {
                        rpv::ui::Msg::SubPreviewSample.text(self.ui_lang).to_owned()
                    })
                });
                let proof_text = self.proof_dump.as_ref().map(|p| match (p.stage, p.mode) {
                    (0 | 1, _) => "Prova 2.1 antes".to_string(),
                    (_, ProofOsdMode::Flip) => "Prova 2.1 depois".to_string(),
                    (_, ProofOsdMode::Clear) => String::new(),
                    (_, ProofOsdMode::Keep) => "Prova 2.1 antes".to_string(),
                });
                let text = if dump_tag.is_some() {
                    String::new()
                } else if let Some(t) = proof_text {
                    t
                } else {
                    self.opts.text_test.clone().unwrap_or_else(|| {
                        if rich
                            || preview_text.is_some()
                            || fixture.is_some()
                            || self.home.is_some()
                            || self.fit_screen.is_some()
                        {
                            String::new()
                        } else {
                            let raw = media.subtitle(sub_position);
                            if self.settings.sub_strip_sdh {
                                rpv::subtitle::strip_sdh_text(&raw)
                            } else {
                                raw
                            }
                        }
                    })
                };
                let now = Instant::now();
                let visible = self.ui.visible(now, self.paused) || self.session.audio_only;
                let screen = gpu.extent();
                let geometry_frame = frame.or_else(|| media.upcoming().next());
                let (video_size, video_shape) = geometry_frame.map_or_else(
                    || {
                        let size = media
                            .demux
                            .streams()
                            .iter()
                            .find(|s| s.index == media.video_index && s.width > 0 && s.height > 0)
                            .map_or([screen.width, screen.height], |s| [s.width, s.height]);
                        (size, None)
                    },
                    |frame| ([frame.width(), frame.height()], frame.display_shape()),
                );
                let fullscreen = self
                    .window
                    .as_ref()
                    .is_some_and(|w| w.fullscreen().is_some());
                let maximized = self.window.as_ref().is_some_and(window_is_maximized);
                let scale_factor = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                let update_status = update_ui(self.updater.status());
                let update_toast_live = update_toast_live(&self.ui, &update_status, now);
                let ui_frame = if let Some((state, data, _)) = fixture.clone() {
                    Some(rpv::overlay::UiFrame { state, data })
                } else if let Some(home) = &self.home {
                    let home_settings = (self.ui.panel == rpv::ui::Panel::Settings).then(|| {
                        rpv::ui::SettingsView {
                            full_refused: false,
                            looks: rpv::sub_style::all(&self.sub_styles, self.settings.sub_size),
                            families: if self.ui.looks == rpv::ui::LooksPage::Fonts {
                                self.font_families.clone().unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                            can_copy: false,
                            ..rpv::ui::SettingsView::new(&self.settings, &[], self.ui_lang)
                        }
                    });
                    Some(home_frame(
                        home,
                        &self.ui,
                        home_settings,
                        self.dragging.as_ref(),
                        &self.hits,
                        now,
                        self.ui_lang,
                        fullscreen,
                        maximized,
                        scale_factor,
                        rpv::update::current_version(),
                        update_status,
                    ))
                } else if let Some(file) = &self.dragging {
                    Some(rpv::overlay::UiFrame {
                        state: Default::default(),
                        data: rpv::ui::UiData {
                            dragging: Some(file.clone()),
                            ..Default::default()
                        },
                    })
                } else if visible
                    || self.fit_screen.is_some()
                    || self.ui.panel == rpv::ui::Panel::Info
                    || self.ui.notice_at(now).is_some()
                    || self.ui.next.is_some()
                    || update_toast_live
                {
                    let file = self.ui_file.get_or_insert_with(|| {
                        UiFile::new(
                            self.opts.file.as_deref(),
                            media,
                            self.settings.preferences(),
                            self.prefetched_file_meta,
                        )
                    });
                    file.poll_total();
                    let info_pipeline = if self.ui.panel == rpv::ui::Panel::Info {
                        let interp = self.interp.label(interp_target.is_some());
                        let sig = (
                            self.paused,
                            self.ui_lang,
                            (screen.width, screen.height),
                            interp,
                            gpu.output_hdr(),
                            media.audio_index,
                            media.subtitle_index,
                            (
                                self.stats.image_mode,
                                self.stats.image_active,
                                self.stats.image_restore_active,
                                self.stats.image_rotated,
                                self.stats.quality_off.is_some(),
                                self.stats.net.map(|(n, _)| n),
                                self.stats.net_off.is_some(),
                                self.stats.interp_stride,
                                self.stats.interp_preparing,
                            ),
                        );
                        let fresh = self.info_panel.as_ref().is_some_and(|(at, prev, _)| {
                            *prev == sig
                                && now.saturating_duration_since(*at)
                                    < std::time::Duration::from_millis(250)
                        });
                        if !fresh {
                            let facts = media_facts(
                                file,
                                media,
                                source,
                                self.rate.rate(),
                                rpv::ui::data::ScreenFacts {
                                    width: screen.width,
                                    height: screen.height,
                                    refresh_hz: gpu
                                        .known_refresh_ns()
                                        .map(|ns| (1e11 / ns as f64).round() / 100.0),
                                    hdr: gpu.output_hdr(),
                                    missed: gpu.missed.count(),
                                    pace: self.pace_screen,
                                    interp,
                                },
                            );
                            let built = rpv::ui::data::pipeline(
                                &facts,
                                &self.stats,
                                self.paused,
                                self.ui_lang,
                            );
                            self.info_panel = Some((now, sig, built));
                        }
                        self.info_panel.as_ref().map(|(_, _, p)| p.clone())
                    } else {
                        self.info_panel = None;
                        None
                    };
                    let settings = (self.ui.panel == rpv::ui::Panel::Settings).then(|| {
                        let folder_content = self.opts.file.as_deref().and_then(|path| {
                            use rpv::neural::{Content, NeuralKey};
                            use rpv::ui::data::FolderContentUi;
                            match self.settings.image_neural {
                                NeuralKey::Anime | NeuralKey::Film => {
                                    Some(FolderContentUi::CanRemember)
                                }
                                NeuralKey::Auto => {
                                    if let Some(c) =
                                        rpv::neural::exact_series_content(&self.series_rules, path)
                                    {
                                        Some(FolderContentUi::Remembered(c))
                                    } else {
                                        let active = self.series_content.or_else(|| {
                                            let c = rpv::neural::with_shelf(
                                                media.content(),
                                                media.anime_shelf(),
                                            );
                                            (c != Content::Unknown).then_some(c)
                                        });
                                        active.map(|_| FolderContentUi::CanRemember)
                                    }
                                }
                                NeuralKey::Off => None,
                            }
                        });
                        let folder_sub_ass = self.opts.file.as_deref().map(|path| {
                            use rpv::ui::data::FolderSubAssUi;
                            match rpv::neural::exact_series_sub_style_ass(&self.series_rules, path)
                            {
                                Some(v) => FolderSubAssUi::Remembered(v),
                                None => FolderSubAssUi::CanRemember,
                            }
                        });
                        let mut view_settings = self.settings.clone();
                        view_settings.sub_style_ass = effective_sub_style_ass;
                        rpv::ui::SettingsView {
                            full_refused: gpu.full_motion_refused(),
                            looks: rpv::sub_style::all(&self.sub_styles, self.settings.sub_size),
                            families: if self.ui.looks == rpv::ui::LooksPage::Fonts {
                                self.font_families.clone().unwrap_or_default()
                            } else {
                                Vec::new()
                            },
                            can_copy: media.rich_subtitles()
                                && media.subtitle_codec() == Some(&rpv_core::Codec::Ass),
                            folder_content,
                            folder_sub_ass,
                            ..rpv::ui::SettingsView::new(
                                &view_settings,
                                media.demux.streams(),
                                self.ui_lang,
                            )
                        }
                    });
                    let next = self.ui.next.map(|countdown| rpv::ui::NextUp {
                        episode: self
                            .session
                            .next_file
                            .as_deref()
                            .map(rpv::ui::episode::of_path)
                            .unwrap_or_default(),
                        remaining: countdown.remaining(now),
                    });
                    let ui_clock = if self.paused && !self.focused {
                        *self
                            .paused_clock
                            .get_or_insert_with(rpv::ui::ClockTime::now)
                    } else {
                        self.paused_clock = None;
                        rpv::ui::ClockTime::now()
                    };
                    let ab_active = gpu.ab_mode() != gpu::AbMode::Off;
                    let ab_split = match gpu.ab_mode() {
                        gpu::AbMode::Curtain(f) => Some((
                            f,
                            rpv::ui::data::image_mode_name(self.stats.image_mode, self.ui_lang),
                        )),
                        _ => None,
                    };
                    let mut interface = ui_frame(
                        &self.ui,
                        &self.hits,
                        file,
                        media,
                        info_pipeline,
                        position,
                        (screen.width, screen.height),
                        (now, self.paused),
                        fullscreen,
                        maximized,
                        self.ui_lang,
                        rpv::update::current_version(),
                        update_status,
                        ui_clock,
                        &self.session,
                        ab_active,
                        self.on_top,
                        self.settings.night_mode,
                        ab_split,
                    );
                    interface.data.settings = settings;
                    interface.data.next = next;
                    interface.data.fit = self.fit_screen.as_ref().map(|screen| {
                        use rpv::settings::Key;
                        let settled = (
                            self.settings.active(Key::Interp),
                            self.settings.active(Key::ImageQuality),
                        );
                        screen.view(now, settled)
                    });
                    Some(interface)
                } else {
                    None
                };
                let scale_factor = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                let ui_frame = ui_frame.map(|mut frame| {
                    frame.data.lang = self.ui_lang;
                    frame.data.scale_factor = scale_factor;
                    frame
                });
                let instant_osd = self.opts.ui_test.is_some()
                    || fixture.is_some()
                    || self.home.is_some()
                    || self.fit_screen.is_some()
                    || self.proof_dump.is_some()
                    || self.opts.automated();
                let mut skip_fade_repack = false;
                let mut osd_repacked = false;
                let mut osd_layers = None;
                if instant_osd {
                    self.osd_anim.snap(true, true, true);
                    gpu.set_osd_layers(rpv::session::OsdLayers::default());
                } else {
                    let want_hud = visible
                        || self.session.audio_only
                        || self.ui.hud_pinned
                        || self.ui.panel.holds_controls()
                        || self.ui.next.is_some()
                        || update_toast_live;
                    let want_panel = self.ui.panel != rpv::ui::Panel::None;
                    let want_notice = self.ui.notice_at(now).is_some();
                    self.osd_anim
                        .set_targets(want_hud, want_panel, want_notice, now);
                    let layers = self.osd_anim.advance(now, scale_factor as f32);
                    gpu.set_osd_layers(layers);
                    osd_layers = Some(layers);
                    skip_fade_repack = self.osd_anim.pure_fade_out()
                        && self
                            .overlay
                            .as_ref()
                            .is_some_and(|o| o.size == (screen.width, screen.height))
                        && matches!(
                            &self.overlay_key,
                            rpv::overlay::OverlayKey::Playback { text: prev, .. }
                                if prev == &text
                        );
                }
                if let Some(window) = &self.window {
                    window
                        .set_cursor_visible((visible || self.home.is_some()) && fixture.is_none());
                }
                let placement = rpv::overlay::Placement::of(&self.settings);
                self.text_renderer.placement = placement;
                let subtitle_images = if (rich || preview_text.is_some())
                    && self.opts.text_test.is_none()
                {
                    let video_matrix = media.current.as_ref().map(|f| {
                        let meta = f.metadata();
                        let depth = meta.decoded.color.value.bit_depth.max(8);
                        rpv::rich_subtitle::video_ycbcr_matrix(
                            meta.resolve_for(depth, video_size[1]).metadata.color.value,
                            video_size,
                        )
                    });
                    let effective_forced_look = if preview_text.is_some() {
                        Some(rpv::sub_style::find(
                            &self.sub_styles,
                            self.settings.sub_size,
                            &self.settings.sub_style,
                        ))
                    } else {
                        forced_look
                    };
                    let revision = SubtitleRevision {
                        primary: media.subtitle_revision(),
                        secondary: media.secondary_subtitle_revision(),
                        screen: [screen.width, screen.height],
                        video: video_size,
                        shape: video_shape,
                        forced_look: effective_forced_look,
                        secondary_forced_look,
                        sub_position: self.settings.sub_position,
                        video_matrix,
                        primary_adjust,
                        sec_adjust,
                        use_margins: self.settings.sub_use_margins,
                        strip_sdh: self.settings.sub_strip_sdh,
                        effective_sub_style_ass,
                        preview_text: preview_text.clone(),
                    };
                    if self.subtitle_revision.as_ref() != Some(&revision) {
                        if let Some(sample) = &revision.preview_text {
                            self.subtitle_scene_id = self.subtitle_scene_id.wrapping_add(1).max(1);
                            let id = self.subtitle_scene_id;
                            let own_ass = self.home.is_none()
                                && !revision.effective_sub_style_ass
                                && matches!(
                                    media.subtitle_codec(),
                                    Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                                )
                                && !media.subtitle_header().is_empty();
                            if own_ass {
                                let header = media.subtitle_header();
                                let cues = media.subtitle_cues();
                                let dialogue = |c: &&rpv::subtitle::Cue| {
                                    c.bitmap.is_none()
                                        && c.ass
                                            .as_ref()
                                            .is_none_or(|a| !rpv::sub_style::is_sign(&a.event))
                                };
                                let picked_cue = cues
                                    .iter()
                                    .filter(dialogue)
                                    .filter(|c| c.start <= sub_position && sub_position < c.end)
                                    .find(|c| c.ass.is_some())
                                    .or_else(|| {
                                        cues.iter()
                                            .filter(dialogue)
                                            .filter(|c| c.ass.is_some())
                                            .min_by(|a, b| {
                                                (a.start - sub_position)
                                                    .abs()
                                                    .total_cmp(&(b.start - sub_position).abs())
                                            })
                                    });
                                let preview_cues = if let Some(cue) = picked_cue {
                                    let mut cloned = cue.clone();
                                    cloned.start = 0.0;
                                    cloned.end = 10.0;
                                    if let Some(rich) = cloned.ass.as_mut() {
                                        let event = &mut std::sync::Arc::make_mut(rich).event;
                                        event.start_cs = 0;
                                        event.end_cs = 1000;
                                    }
                                    let list = vec![cloned];
                                    if revision.strip_sdh {
                                        let stripped = rpv::subtitle::strip_sdh_cues(&list);
                                        if stripped.is_empty() { list } else { stripped }
                                    } else {
                                        list
                                    }
                                } else {
                                    let style_track = if media.sidecar_shown {
                                        Some(u32::MAX)
                                    } else {
                                        media.subtitle_index
                                    };
                                    let detected = self
                                        .main_style
                                        .update(style_track, &header, cues)
                                        .unwrap_or_else(|| "Default".to_owned());
                                    let cue = rpv::subtitle::Cue {
                                        start: 0.0,
                                        end: 10.0,
                                        text: sample.clone(),
                                        styled_text: None,
                                        ass: None,
                                        webvtt: None,
                                        bitmap: None,
                                    };
                                    let mut list = rpv::sub_style::plain_as_ass(&[cue], &[]);
                                    for c in &mut list {
                                        if let Some(rich) = c.ass.as_mut() {
                                            std::sync::Arc::make_mut(rich).event.style =
                                                detected.clone();
                                        }
                                    }
                                    list
                                };
                                self.subtitle_scene =
                                    Some(std::sync::Arc::new(rpv::rich_subtitle::Scene {
                                        id,
                                        generation: self.subtitle_source_gen.wrapping_add(1).max(1),
                                        header,
                                        forced: None,
                                        adjust: revision.primary_adjust,
                                        use_margins: false,
                                        attachments: self.subtitle_attachments.clone(),
                                        cues: preview_cues,
                                        screen: revision.screen,
                                        video: revision.screen,
                                        shape: None,
                                        video_matrix: revision.video_matrix,
                                        reposition: Some(rpv::settings::SubPosition::Bottom),
                                        secondary: None,
                                    }));
                            } else {
                                let cue = rpv::subtitle::Cue {
                                    start: 0.0,
                                    end: 10.0,
                                    text: sample.clone(),
                                    styled_text: None,
                                    ass: None,
                                    webvtt: None,
                                    bitmap: None,
                                };
                                let aspect = f64::from(revision.screen[0].max(1))
                                    / f64::from(revision.screen[1].max(1));
                                let header = rpv::sub_style::header(
                                    rpv::settings::SubPosition::Bottom,
                                    aspect,
                                );
                                let cues = rpv::sub_style::plain_as_ass(&[cue], &[]);
                                let look = revision.forced_look.clone().unwrap_or_else(|| {
                                    rpv::sub_style::find(
                                        &self.sub_styles,
                                        self.settings.sub_size,
                                        &self.settings.sub_style,
                                    )
                                });
                                self.subtitle_scene =
                                    Some(std::sync::Arc::new(rpv::rich_subtitle::Scene {
                                        id,
                                        generation: self.subtitle_source_gen.wrapping_add(1).max(1),
                                        header,
                                        forced: Some(rpv::sub_style::Forced {
                                            style: "Default".to_owned(),
                                            look,
                                        }),
                                        adjust: revision.primary_adjust,
                                        use_margins: false,
                                        attachments: self.subtitle_attachments.clone(),
                                        cues,
                                        screen: revision.screen,
                                        video: revision.screen,
                                        shape: None,
                                        video_matrix: None,
                                        reposition: None,
                                        secondary: None,
                                    }));
                            }
                            self.subtitle_revision = Some(revision);
                        } else {
                            let source_key = (
                                revision.primary.0,
                                revision.primary.3,
                                revision.primary.4,
                                if revision.primary.4 {
                                    revision.primary.1
                                } else {
                                    0
                                },
                            );
                            let source_changed = self.subtitle_source != Some(source_key);
                            if source_changed {
                                self.subtitle_source = Some(source_key);
                                self.subtitle_source_gen =
                                    self.subtitle_source_gen.wrapping_add(1).max(1);
                            }
                            self.subtitle_scene_id = self.subtitle_scene_id.wrapping_add(1).max(1);
                            let id = self.subtitle_scene_id;
                            let previous = if source_changed {
                                &[][..]
                            } else {
                                self.subtitle_scene.as_ref().map_or(&[][..], |s| &s.cues)
                            };
                            let raw_primary_cues;
                            let primary_cues_ref: &[rpv::subtitle::Cue] = if revision.strip_sdh {
                                raw_primary_cues =
                                    rpv::subtitle::strip_sdh_cues(media.subtitle_cues());
                                &raw_primary_cues
                            } else {
                                media.subtitle_cues()
                            };
                            let (header, forced, cues) = if !media.rich_subtitles() && !synthetic {
                                (String::new(), None, Vec::new())
                            } else if synthetic {
                                let rect = rpv::display_shape::rect(
                                    revision.screen,
                                    revision.video,
                                    revision.shape,
                                );
                                (
                                    rpv::sub_style::header(
                                        revision.sub_position,
                                        f64::from(rect[2].max(1)) / f64::from(rect[3].max(1)),
                                    ),
                                    Some("Default".to_owned()),
                                    rpv::sub_style::plain_as_ass(primary_cues_ref, previous),
                                )
                            } else {
                                let header = media.subtitle_header();
                                // Always track the dialogue style of ASS/WebVTT tracks so pausing
                                // and toggling `sub-style-ass` on already knows the episode's style
                                // family.
                                let style_track = if media.sidecar_shown {
                                    Some(u32::MAX)
                                } else {
                                    media.subtitle_index
                                };
                                let detected = if matches!(
                                    media.subtitle_codec(),
                                    Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                                ) {
                                    self.main_style
                                        .update(style_track, &header, primary_cues_ref)
                                } else {
                                    None
                                };
                                if revision.forced_look.is_some() {
                                    let (base, cues) = rpv::sub_style::resolve_forced_for(
                                        &header,
                                        detected.as_deref(),
                                        primary_cues_ref,
                                        previous,
                                        media.subtitle_codec() == Some(&rpv_core::Codec::Ass),
                                    );
                                    (header, Some(base), cues)
                                } else {
                                    (header, None, primary_cues_ref.to_vec())
                                }
                            };
                            let forced = forced
                                .zip(revision.forced_look.clone())
                                .map(|(style, look)| rpv::sub_style::Forced { style, look });
                            let secondary = if secondary_rich {
                                let sec_source_key = (
                                    revision.secondary.0,
                                    revision.secondary.3,
                                    revision.secondary.4,
                                    if revision.secondary.4.is_some() {
                                        revision.secondary.1
                                    } else {
                                        0
                                    },
                                );
                                let sec_source_changed =
                                    self.secondary_subtitle_source != Some(sec_source_key);
                                if sec_source_changed {
                                    self.secondary_subtitle_source = Some(sec_source_key);
                                    self.secondary_subtitle_source_gen =
                                        self.secondary_subtitle_source_gen.wrapping_add(1).max(1);
                                }
                                let sec_previous = if sec_source_changed {
                                    &[][..]
                                } else {
                                    self.subtitle_scene
                                        .as_ref()
                                        .and_then(|s| s.secondary.as_deref())
                                        .map_or(&[][..], |s| &s.cues)
                                };
                                let raw_sec_cues;
                                let sec_cues_ref: &[rpv::subtitle::Cue] = if revision.strip_sdh {
                                    raw_sec_cues = rpv::subtitle::strip_sdh_cues(
                                        media.secondary_subtitle_cues(),
                                    );
                                    &raw_sec_cues
                                } else {
                                    media.secondary_subtitle_cues()
                                };
                                let sec_pos = revision.sub_position.opposite();
                                let (sec_header, sec_forced, sec_cues) = if secondary_synthetic {
                                    let rect = rpv::display_shape::rect(
                                        revision.screen,
                                        revision.video,
                                        revision.shape,
                                    );
                                    (
                                        rpv::sub_style::header(
                                            sec_pos,
                                            f64::from(rect[2].max(1)) / f64::from(rect[3].max(1)),
                                        ),
                                        Some("Default".to_owned()),
                                        rpv::sub_style::plain_as_ass(sec_cues_ref, sec_previous),
                                    )
                                } else {
                                    let sec_header = media.secondary_subtitle_header();
                                    let sec_style_track = media
                                        .active_secondary_sidecar_index()
                                        .map(|_| u32::MAX - 1)
                                        .or(media.secondary_subtitle_index);
                                    let sec_detected = if matches!(
                                        media.secondary_subtitle_codec(),
                                        Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                                    ) {
                                        self.secondary_main_style.update(
                                            sec_style_track,
                                            &sec_header,
                                            sec_cues_ref,
                                        )
                                    } else {
                                        None
                                    };
                                    if revision.secondary_forced_look.is_some() {
                                        let (base, cues) = rpv::sub_style::resolve_forced_for(
                                            &sec_header,
                                            sec_detected.as_deref(),
                                            sec_cues_ref,
                                            sec_previous,
                                            media.secondary_subtitle_codec()
                                                == Some(&rpv_core::Codec::Ass),
                                        );
                                        let cues = rpv::sub_style::reposition_cues(
                                            &cues,
                                            sec_pos,
                                            sec_previous,
                                        );
                                        (sec_header, Some(base), cues)
                                    } else {
                                        let cues = rpv::sub_style::reposition_cues(
                                            sec_cues_ref,
                                            sec_pos,
                                            sec_previous,
                                        );
                                        (sec_header, None, cues)
                                    }
                                };
                                let sec_forced = sec_forced
                                    .zip(revision.secondary_forced_look.clone())
                                    .map(|(style, look)| rpv::sub_style::Forced { style, look });
                                Some(Box::new(rpv::rich_subtitle::SecondaryScene {
                                    generation: self.secondary_subtitle_source_gen,
                                    header: sec_header,
                                    forced: sec_forced,
                                    adjust: revision.sec_adjust,
                                    cues: sec_cues,
                                    position: sec_pos,
                                }))
                            } else {
                                None
                            };
                            let primary_reposition = if revision.sub_position
                                == rpv::settings::SubPosition::Top
                                && (forced.is_some()
                                    || matches!(
                                        media.subtitle_codec(),
                                        Some(
                                            rpv_core::Codec::Pgs
                                                | rpv_core::Codec::VobSub
                                                | rpv_core::Codec::DvbSub
                                        )
                                    )) {
                                Some(rpv::settings::SubPosition::Top)
                            } else {
                                None
                            };
                            let cues = if primary_reposition.is_some()
                                && forced.is_some()
                                && matches!(
                                    media.subtitle_codec(),
                                    Some(rpv_core::Codec::Ass | rpv_core::Codec::WebVtt)
                                ) {
                                rpv::sub_style::reposition_cues(
                                    &cues,
                                    rpv::settings::SubPosition::Top,
                                    previous,
                                )
                            } else {
                                cues
                            };
                            self.subtitle_scene =
                                Some(std::sync::Arc::new(rpv::rich_subtitle::Scene {
                                    id,
                                    generation: self.subtitle_source_gen,
                                    header,
                                    forced,
                                    adjust: revision.primary_adjust,
                                    use_margins: revision.use_margins,
                                    attachments: self.subtitle_attachments.clone(),
                                    cues,
                                    screen: revision.screen,
                                    video: revision.video,
                                    shape: revision.shape,
                                    video_matrix: revision.video_matrix,
                                    reposition: primary_reposition,
                                    secondary,
                                }));
                            self.subtitle_revision = Some(revision);
                        }
                    }
                    let req_ms = if preview_text.is_some() {
                        500
                    } else {
                        subtitle_ms
                    };
                    let ready = self.subtitle_worker.request_ref(
                        self.subtitle_scene.as_ref().unwrap(),
                        req_ms,
                        (gpu.refresh_period_ns() / 1_000_000).max(1) as i64,
                    );
                    self.subtitle_ready = ready.is_some();
                    // Over a shown bar, bottom subtitles (including LooksPage live previews) lift
                    // above it.
                    let bar_top = self
                        .hits
                        .iter()
                        .filter(|h| {
                            use rpv::ui::Action::*;
                            matches!(
                                h.action,
                                Seek | Prev
                                    | PlayPause
                                    | Next
                                    | Mute
                                    | Volume
                                    | Tracks
                                    | Info
                                    | Settings
                                    | Fullscreen
                            )
                        })
                        .map(|h| h.rect.y)
                        .min()
                        .filter(|_| {
                            self.home.is_none()
                                && visible
                                && (self.settings.sub_position
                                    == rpv::settings::SubPosition::Bottom
                                    || secondary_active
                                    || preview_text.is_some())
                        });
                    let ready = if preview_text.is_some() {
                        let strip_bottom = bar_top.unwrap_or(screen.height as i32)
                            - (16.0 * scale_factor).round() as i32;
                        let has_folder_row = self.home.is_none() && self.opts.file.is_some();
                        let strip_top = rpv::ui::layout::subtitle_preview_top(
                            &self.ui,
                            (screen.width, screen.height),
                            scale_factor,
                            bar_top,
                            has_folder_row,
                        )
                        .unwrap_or(0);
                        ready.map(|frame| {
                            rpv::rich_subtitle::clamp_to_band(frame, strip_top, strip_bottom)
                        })
                    } else {
                        match bar_top {
                            Some(top) => ready.map(|frame| {
                                rpv::rich_subtitle::lift_above(
                                    frame,
                                    top - (16.0 * scale_factor).round() as i32,
                                    screen.height as i32,
                                )
                            }),
                            None => ready,
                        }
                    };
                    let ready = ready.unwrap_or_default();
                    let has_images = !ready.images.is_empty();
                    gpu.set_subtitles(ready);
                    has_images
                } else {
                    self.subtitle_ready = true;
                    gpu.set_subtitles(Default::default());
                    false
                };
                // Structural overlay comparison without formatting `UiData` into a String at 165 Hz.
                let video_height = rpv::display_shape::rect(
                    [screen.width, screen.height],
                    video_size,
                    video_shape,
                )[3] as u32;
                let overlay_matches = if let Some(ui) =
                    self.opts.ui_test.filter(|_| fixture.is_none())
                {
                    if !self
                        .overlay_key
                        .matches_ui_test(screen.width, screen.height, ui)
                    {
                        let fonts = self.ui_fonts.get_or_insert_with(|| {
                            rpv::ui::Fonts::new(self.opts.text_font.as_deref())
                        });
                        fonts.set_lang(self.ui_lang);
                        self.overlay = match rpv::ui::render(ui, screen.width, screen.height, fonts)
                        {
                            Ok(words) => Some(std::sync::Arc::new(rpv::overlay::Overlay {
                                words,
                                hits: Vec::new(),
                                size: (screen.width, screen.height),
                            })),
                            Err(e) => {
                                eprintln!("rpv: interface: {e}");
                                None
                            }
                        };
                        self.overlay_key = rpv::overlay::OverlayKey::UiTest {
                            width: screen.width,
                            height: screen.height,
                            screen: ui,
                        };
                        gpu.overlay_changed();
                    }
                    true
                } else if skip_fade_repack
                    || self.overlay_key.matches_playback(
                        screen.width,
                        screen.height,
                        placement,
                        &text,
                        ui_frame.as_ref(),
                    )
                {
                    true
                } else {
                    let key = rpv::overlay::OverlayKey::playback(
                        screen.width,
                        screen.height,
                        placement,
                        &text,
                        ui_frame.as_ref(),
                    );
                    if text.is_empty() && ui_frame.is_none() {
                        self.overlay = None;
                        self.hits.clear();
                        self.overlay_key = key;
                        gpu.overlay_changed();
                        true
                    } else if let Some(result) = self.text_renderer.request_key(
                        &key,
                        &text,
                        screen.width,
                        screen.height,
                        video_height,
                        ui_frame.as_ref(),
                    ) {
                        osd_repacked = true;
                        match result {
                            Ok(overlay) => {
                                self.overlay = Some(overlay);
                                self.hits =
                                    self.overlay.as_ref().map_or(Vec::new(), |o| o.hits.clone());
                                settle_scroll(&mut self.ui, &self.hits);
                                self.overlay_key = key;
                                gpu.overlay_changed();
                            }
                            Err(e) => {
                                eprintln!("rpv: legenda: {e}");
                                self.overlay_key = key;
                            }
                        }
                        true
                    } else {
                        false
                    }
                };
                if let Some(layers) = osd_layers {
                    self.osd_anim.log_tick(layers, osd_repacked);
                }
                if ui_frame.is_none() && !rich {
                    let future = media.subtitle(sub_position + 0.25);
                    if !future.is_empty() && future != text {
                        let key = rpv::overlay::OverlayKey::playback(
                            screen.width,
                            screen.height,
                            placement,
                            &future,
                            None,
                        );
                        let _ = self.text_renderer.request_key(
                            &key,
                            &future,
                            screen.width,
                            screen.height,
                            video_height,
                            None,
                        );
                    }
                }
                let (Some(source), Some(frame)) = (source, frame) else {
                    gpu.hold_still = paused_hold_still(self.paused, caps.vrr)
                        && !self.osd_anim.is_animating()
                        && self.subtitle_ready
                        && overlay_matches
                        && self.opts.ui_test.is_none()
                        && self.opts.dump_frame.is_none()
                        && self.proof_dump.is_none();
                    gpu.lock_shift = None;
                    gpu.steady_mode_active = false;
                    gpu.steady_next = None;
                    gpu.steady_mix = None;
                    let overlay = self
                        .overlay
                        .as_deref()
                        .filter(|o| o.size == (screen.width, screen.height))
                        .map(|o| o.words.as_slice());
                    let presentation_start = Instant::now();
                    let before_present = gpu.accepted_present_id;
                    // Only video composition also draws the rich subtitle layer.
                    let result = if subtitle_images
                        || gpu.output_hdr()
                        || self.opts.dump_frame.is_some()
                        || self.proof_dump.is_some()
                    {
                        let black = self.black.get_or_insert_with(black_frame);
                        gpu.draw_video(black, overlay, false)
                    } else {
                        gpu.draw_black_with_overlay(overlay)
                    };
                    presentation_took = presentation_start.elapsed();
                    if result.is_ok()
                        && (gpu.accepted_present_id != before_present
                            || gpu.holds_presented_picture())
                    {
                        stable_position = stable_seek_position(media, None);
                    }
                    break 'draw_media result;
                };
                // The chain ahead restores the picture that enters the screen next.
                let next_ahead = if self.interp.camera_rife && gpu.image_quality_enabled() {
                    let saved_ids = gpu.saved_picture_ids_all();
                    let fb_id = gpu
                        .camera_rife_resolve_distinct_pair(source, media.upcoming())
                        .map(|(_, fb)| fb.identity());
                    let next_id = if let Some(fb_id) = fb_id {
                        if !saved_ids.contains(&Some(fb_id)) {
                            Some(fb_id)
                        } else if let Some(fb) = media.upcoming().find(|f| f.identity() == fb_id) {
                            let mut after = media
                                .upcoming()
                                .skip_while(|f| f.identity() != fb_id)
                                .skip(1);
                            gpu.camera_rife_resolve_distinct_pair(fb, &mut after)
                                .map(|(_, nb)| nb.identity())
                                .filter(|nb_id| !saved_ids.contains(&Some(*nb_id)))
                                .or_else(|| {
                                    media
                                        .upcoming()
                                        .find(|f| {
                                            !saved_ids.contains(&Some(f.identity()))
                                                && !gpu.camera_rife_is_dup_id(f.identity())
                                        })
                                        .map(rpv::playback::Frame::identity)
                                })
                        } else {
                            None
                        }
                    } else {
                        media
                            .upcoming()
                            .find(|f| {
                                !saved_ids.contains(&Some(f.identity()))
                                    && !gpu.camera_rife_is_dup_id(f.identity())
                            })
                            .map(rpv::playback::Frame::identity)
                    };
                    next_id
                        .and_then(|id| media.upcoming().find(|f| f.identity() == id))
                        .map(rpv::interp::NextAhead::Borrowed)
                } else {
                    media
                        .upcoming()
                        .next()
                        .map(rpv::interp::NextAhead::Borrowed)
                };
                let ab_active = gpu.ab_mode() != gpu::AbMode::Off;
                let steady_oversample_mode = self.interp.mode == rpv::interp::Mode::Steady
                    && self.settings.steady_oversample
                    && !held
                    && !ab_active
                    && deint_request_data.is_none();
                gpu.steady_mode_active = steady_oversample_mode && steady_window.is_some();
                gpu.steady_next = None;
                gpu.steady_mix = None;
                let steady_next_candidate = media
                    .upcoming()
                    .next()
                    .filter(|fb| fb.identity() != source.identity());
                let mut steady_dump_tag: Option<(u64, i64, i64)> = None;
                if steady_oversample_mode && let Some(fb) = steady_next_candidate {
                    let a_ms = (rpv::playback::seconds(source.pts(), media.time_base) * 1e3).round()
                        as i64;
                    let b_ns =
                        (rpv::playback::seconds(fb.pts(), media.time_base) * 1e9).round() as i64;
                    let b_ms = (b_ns as f64 / 1e6).round() as i64;
                    let b_shift = self.interp.steady_shift_for_frame(fb.identity(), b_ns);
                    gpu.steady_next = Some((fb.identity(), b_shift));
                    if let Some((t0_ns, t1_ns, step_ns)) = steady_window {
                        let boundary_ns = self.even_pts.peek(b_ns, step_ns);
                        let raw_w_b =
                            rpv::display_sync::oversample_weight(t0_ns, t1_ns, boundary_ns);
                        let dump_hit = self
                            .steady_dump
                            .as_ref()
                            .is_some_and(|sd| sd.matches_target(source.identity(), a_ms, raw_w_b));
                        let w_b = if dump_hit {
                            steady_dump_tag = Some((source.identity(), a_ms, b_ms));
                            self.steady_dump
                                .as_ref()
                                .and_then(|sd| sd.wb_override)
                                .unwrap_or(raw_w_b)
                        } else {
                            raw_w_b
                        };
                        if w_b > 1e-3 && w_b < 0.999 {
                            let env_pan =
                                std::env::var_os("RPV_STEADY_PAN_ALIGN").is_none_or(|v| v != "0");
                            let (mut pan_align, mut v_eff_px) = (false, [0.0f32; 2]);
                            if env_pan
                                && let Some(rep) = self
                                    .interp
                                    .steady_pair_info(source.identity(), fb.identity())
                                && !rep.is_cut
                                && !rep.is_dup
                                && rep.confidence() >= 0.70
                                && rep.follow >= 16
                            {
                                let shift_a = self.interp.lock_shift.unwrap_or_default();
                                let v_eff_src = [
                                    rep.global_xy[0] + b_shift[0] - shift_a[0],
                                    rep.global_xy[1] + b_shift[1] - shift_a[1],
                                ];
                                let cam_mag = v_eff_src[0].hypot(v_eff_src[1]);
                                if (0.25..=24.0).contains(&cam_mag) {
                                    let [disp_w, disp_h] = rpv::display_shape::rotated_dimensions(
                                        [source.width(), source.height()],
                                        source.rotation_degrees(),
                                    );
                                    let shape = source.display_shape();
                                    let [_, _, w_out, h_out] = rpv::display_shape::rect(
                                        [screen.width, screen.height],
                                        [disp_w, disp_h],
                                        shape,
                                    );
                                    v_eff_px = [
                                        v_eff_src[0] * w_out.max(1) as f32 / disp_w.max(1) as f32,
                                        v_eff_src[1] * h_out.max(1) as f32 / disp_h.max(1) as f32,
                                    ];
                                    pan_align = true;
                                }
                            }
                            gpu.steady_mix = Some((
                                fb.identity(),
                                rpv_image_vk::production::SteadyMix {
                                    weight_b: w_b,
                                    v_eff_px,
                                    pan_align,
                                },
                            ));
                        }
                    }
                }
                gpu.set_next_frame(
                    if deint_request_data.is_some() {
                        None
                    } else {
                        next_ahead.as_ref().map(|n| (n.as_frame(), n.raw()))
                    },
                    gpu.steady_mode_active,
                );
                // A held picture whose overlay and subtitles are what was asked for need not be
                // presented again while nothing changes; anything still rendering keeps drawing.
                // A VRR monitor left without presents drops to its floor and blinks black; VRR
                // reads off while the player's workspace is not shown, which then holds.
                gpu.hold_still = paused_hold_still(self.paused, caps.vrr)
                    && !self.osd_anim.is_animating()
                    && !self.preroll
                    && self.subtitle_ready
                    && overlay_matches
                    && self.opts.ui_test.is_none()
                    && self.opts.dump_frame.is_none()
                    && self.proof_dump.is_none();
                if dump_tag.is_some() {
                    gpu.set_subtitles(Default::default());
                }
                // Warm the graphics path while the media clock is still stopped.
                let warmup = [1u32, 1, 0, 0, 1, 1, 0, 0, 0, 1];
                let presentation_start = Instant::now();
                let hdr_enabled = self.settings.hdr_output;
                let hdr_result = if hdr_enabled {
                    #[cfg(unix)]
                    if self.hdr_observer.is_none() {
                        self.hdr_observer = Some(rpv::hdr_wayland::Observer::start());
                    }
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
                        #[cfg(windows)]
                        {
                            use winit::platform::windows::MonitorHandleExtWindows;
                            self.window
                                .as_ref()
                                .and_then(|w| w.current_monitor())
                                .and_then(|m| self.hdr_win32.output(m.hmonitor()))
                        }
                        #[cfg(not(any(unix, windows)))]
                        {
                            None
                        }
                    };
                    let metadata = frame
                        .metadata()
                        .resolve_for(frame_bits(source), frame.height())
                        .metadata;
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
                } else if gpu.output_hdr() {
                    gpu.update_hdr(false, false, None, Default::default())
                } else {
                    Ok(())
                };
                let overlay_slice = if dump_tag.is_some() {
                    None
                } else {
                    self.overlay
                        .as_deref()
                        .filter(|o| o.size == (screen.width, screen.height))
                        .map(|o| o.words.as_slice())
                        .or_else(|| self.preroll.then_some(warmup.as_slice()))
                };
                let before_present = gpu.accepted_present_id;
                let result = hdr_result.and_then(|()| {
                    let find_frame = |id: u64| {
                        media
                            .current
                            .iter()
                            .chain(media.upcoming())
                            .find(|f| f.identity() == id)
                    };
                    let synth_ref = if ab_active {
                        None
                    } else if let Some(cs) = cr_synth.as_ref() {
                        let fa = find_frame(cs.pair.0);
                        let fb = find_frame(cs.pair.1);
                        fa.zip(fb)
                            .or_else(|| {
                                gpu.camera_rife_has_cached_synth(cs.id).then(|| {
                                    (
                                        find_frame(cs.pair.0).unwrap_or(frame),
                                        find_frame(cs.pair.1).unwrap_or(frame),
                                    )
                                })
                            })
                            .map(|(fa, fb)| gpu::SynthDraw::CameraRife(cs, fa, fb))
                    } else {
                        None
                    };
                    let deint_req =
                        deint_request_data.map(|(parity, is_first_field, picture_id, _)| {
                            gpu::DeintRequest {
                                prev: media.previous.as_ref(),
                                next: media.upcoming().next(),
                                parity,
                                is_first_field,
                                picture_id,
                            }
                        });
                    let steady_next_ref = gpu.steady_mix.and_then(|(b_raw, _)| {
                        steady_next_candidate.filter(|f| f.identity() == b_raw)
                    });
                    gpu.draw_video_with_synth_and_deint(
                        frame,
                        synth_ref,
                        deint_req,
                        deint_comb_probe,
                        overlay_slice,
                        self.settings.interp == rpv::interp::Mode::Off,
                        steady_next_ref,
                    )
                });
                presentation_took = presentation_start.elapsed();
                if result.is_ok() && gpu.steady_mix_used {
                    self.steady_oversample_seen = true;
                }
                if result.is_ok() && self.opts.log_timing.is_some() && gpu.steady_mode_active {
                    let w_b = gpu.steady_mix.map_or(0.0, |(_, m)| m.weight_b);
                    let pan = gpu.steady_mix.is_some_and(|(_, m)| m.pan_align);
                    if gpu.steady_mix.is_some() || self.steady_oversample_seen {
                        eprintln!(
                            "rpv: steady_mix seq={} w_b={w_b:.4} used={} pan_align={pan}",
                            gpu.present_id, gpu.steady_mix_used
                        );
                    }
                }
                if result.is_ok() && self.home.is_none() {
                    let presented = gpu.accepted_present_id != before_present;
                    media_visible = presented || gpu.holds_presented_picture();
                    if media_visible {
                        stable_position =
                            stable_seek_position(media, presented.then_some(source_pts_us));
                    }
                }
                if result.is_ok()
                    && gpu.steady_mix_used
                    && let Some((a_id, a_ms, b_ms)) = steady_dump_tag
                    && let Some((_, mix)) = gpu.steady_mix
                    && let Some(sd) = self.steady_dump.as_mut()
                    && !sd.dumped_ids.contains(&a_id)
                    && let Ok(Some((bytes, extent))) = gpu.interp_picture()
                {
                    let raw_path = sd
                        .dir
                        .join(format!("steady_{a_ms}_{}x{}.rgba", extent[0], extent[1]));
                    if let Err(e) = std::fs::write(&raw_path, &bytes) {
                        eprintln!("rpv: steady dump write: {e}");
                    } else {
                        sd.dumped_ids.insert(a_id);
                        let csv_path = sd.dir.join("steady_dumps.csv");
                        let need_hdr = !csv_path.exists();
                        if let Ok(mut csv) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(csv_path)
                        {
                            if need_hdr {
                                let _ =
                                    writeln!(csv, "a_ms,b_ms,w,h,w_b,pan_align,v_eff_x,v_eff_y");
                            }
                            let _ = writeln!(
                                csv,
                                "{a_ms},{b_ms},{},{},{:.4},{},{:.4},{:.4}",
                                extent[0],
                                extent[1],
                                mix.weight_b,
                                mix.pan_align,
                                mix.v_eff_px[0],
                                mix.v_eff_px[1]
                            );
                        }
                    }
                }
                if result.is_ok()
                    && let Some((a_ns, b_ns, global, shift, taps_a, taps_b)) = dump_tag
                    && let Some(dir) = self.interp.encoded_dump_dir()
                    && let Ok(Some((bytes, extent))) = gpu.interp_picture()
                {
                    let _ = std::fs::create_dir_all(dir);
                    let raw_path = dir.join(format!("{a_ns}-2048.rgba"));
                    if let Err(e) = std::fs::write(&raw_path, &bytes) {
                        eprintln!("rpv: encoded dump write: {e}");
                    } else if let Ok(mut idx) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(dir.join("index.tsv"))
                    {
                        let (done, late) = gpu.neural_counts();
                        let _ = writeln!(
                            idx,
                            "{a_ns}\t{b_ns}\t{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{done}\t{late}\t{taps_a}\t{taps_b}",
                            extent[0], extent[1], global[0], global[1], shift[0], shift[1]
                        );
                    }
                }
                if result.is_ok()
                    && let Some(proof) = self.proof_dump.as_mut()
                {
                    let neural_wanted = self.settings.image_neural != rpv::neural::NeuralKey::Off
                        && gpu.image_quality_enabled();
                    let osd_ready = overlay_matches;
                    if proof.stage == 1 {
                        proof.wait_refreshes += 1;
                        let ready = !neural_wanted
                            || gpu.neural_holds(source.identity())
                            || proof.wait_refreshes >= 120;
                        if osd_ready && ready {
                            proof.stage = 2;
                        }
                    } else if proof.stage == 2 && osd_ready {
                        match gpu.dump_video(&proof.path) {
                            Ok(()) => {
                                eprintln!(
                                    "rpv: proof_dump ok path={} pts_us={} picture={} neural={:?}",
                                    proof.path.display(),
                                    source_pts_us,
                                    source.identity(),
                                    gpu.neural_counts(),
                                );
                                self.exit_requested_at.get_or_insert_with(Instant::now);
                                el.exit();
                            }
                            Err(e) => return self.fail(el, e),
                        }
                    }
                }
                if result.is_ok() {
                    match post_run_mode {
                        rpv::interp::RifeRunMode::Camera | rpv::interp::RifeRunMode::All => {
                            if let Some(cur) = media.current.as_ref() {
                                let to_ns = |f: &rpv::playback::Frame| {
                                    (rpv::playback::seconds(f.pts(), media.time_base) * 1e9).round()
                                        as i64
                                };
                                let dist = gpu
                                    .camera_rife_resolve_distinct_pair(cur, media.upcoming())
                                    .map(|(fa, fb)| (fa.identity(), fb.identity()));
                                let find_frame = |id: u64| {
                                    media
                                        .current
                                        .iter()
                                        .chain(media.upcoming())
                                        .find(|f| f.identity() == id)
                                };
                                if let Some((a_id, b_id)) = dist
                                    && let (Some(fa), Some(fb)) =
                                        (find_frame(a_id), find_frame(b_id))
                                {
                                    let mut after = media
                                        .upcoming()
                                        .skip_while(|f| f.identity() != b_id)
                                        .skip(1);
                                    let next_pair = gpu
                                        .camera_rife_resolve_distinct_pair(fb, &mut after)
                                        .map(|(na, nb)| (na.identity(), nb.identity()));
                                    let (na, nb) = next_pair
                                        .and_then(|(na_id, nb_id)| {
                                            find_frame(na_id).zip(find_frame(nb_id))
                                        })
                                        .unzip();
                                    let b_ns = to_ns(fb);
                                    let t_ns = (shown_at * 1e9).round() as i64;
                                    let next_t_ns = t_ns.saturating_add(interp_period as i64);
                                    let a_ns =
                                        gpu.camera_rife_canonical_a_ns((a_id, b_id), to_ns(fa));
                                    let stride = self.interp.stride().min(255) as u8;
                                    let next_t = (stride >= 2
                                        && self.interp.next_refresh_will_synth()
                                        && next_t_ns < b_ns)
                                        .then(|| {
                                            ((next_t_ns - a_ns) as f64
                                                / (b_ns - a_ns).max(1) as f64)
                                                .clamp(1.0 / 128.0, 127.0 / 128.0)
                                                as f32
                                        });
                                    let is_cut = kind == rpv::interp::Kind::HoldCut;
                                    let built_ago = self.interp.built_ago();
                                    let nearest = false;
                                    let next_b_ns = nb.map(to_ns);
                                    gpu.camera_rife_submit(
                                        fa,
                                        fb,
                                        b_ns,
                                        t_ns,
                                        interp_period,
                                        next_t,
                                        stride,
                                        built_ago,
                                        nearest,
                                        is_cut,
                                        na,
                                        nb,
                                        self.settings.interp == rpv::interp::Mode::Off,
                                        next_b_ns,
                                    );
                                } else {
                                    gpu.camera_rife_pump_restore();
                                }
                            } else {
                                gpu.camera_rife_pump_restore();
                            }
                        }
                        rpv::interp::RifeRunMode::Off => {
                            if post_steady_est && let Some(cur) = media.current.as_ref() {
                                gpu.steady_est_submit(cur, media.upcoming(), media.time_base);
                                let next_info = media.upcoming().next().and_then(|fb| {
                                    (fb.identity() != cur.identity()).then(|| {
                                        let b_ns =
                                            (rpv::playback::seconds(fb.pts(), media.time_base)
                                                * 1e9)
                                                .round()
                                                as i64;
                                        (fb, b_ns)
                                    })
                                });
                                gpu.steady_post_finalize(cur, next_info);
                            }
                            gpu.camera_rife_pump_restore();
                        }
                    }
                }
                result
            }
        } else if let Some(home) = &self.home {
            // Nothing open behind the start screen: it draws over a black picture.
            let screen = gpu.extent();
            let fullscreen = self
                .window
                .as_ref()
                .is_some_and(|w| w.fullscreen().is_some());
            let maximized = self.window.as_ref().is_some_and(window_is_maximized);
            let scale_factor = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
            let now = Instant::now();
            let home_settings =
                (self.ui.panel == rpv::ui::Panel::Settings).then(|| rpv::ui::SettingsView {
                    full_refused: false,
                    looks: rpv::sub_style::all(&self.sub_styles, self.settings.sub_size),
                    families: if self.ui.looks == rpv::ui::LooksPage::Fonts {
                        self.font_families.clone().unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                    can_copy: false,
                    ..rpv::ui::SettingsView::new(&self.settings, &[], self.ui_lang)
                });
            let interface = home_frame(
                home,
                &self.ui,
                home_settings,
                self.dragging.as_ref(),
                &self.hits,
                now,
                self.ui_lang,
                fullscreen,
                maximized,
                scale_factor,
                rpv::update::current_version(),
                update_ui(self.updater.status()),
            );
            let mut current = self.overlay_key.matches_home(
                screen.width,
                screen.height,
                fullscreen,
                maximized,
                &interface,
            );
            if !current {
                let key = rpv::overlay::OverlayKey::home(
                    screen.width,
                    screen.height,
                    fullscreen,
                    maximized,
                    &interface,
                );
                if let Some(result) = self.text_renderer.request_key(
                    &key,
                    "",
                    screen.width,
                    screen.height,
                    screen.height,
                    Some(&interface),
                ) {
                    self.overlay = result
                        .inspect_err(|e| eprintln!("rpv: interface: {e}"))
                        .ok();
                    self.hits = self.overlay.as_ref().map_or(Vec::new(), |o| o.hits.clone());
                    settle_scroll(&mut self.ui, &self.hits);
                    self.overlay_key = key;
                    current = true;
                    gpu.overlay_changed();
                }
            }
            let looks_open = rpv::ui::layout::subtitle_editor_open(
                &self.ui,
                (screen.width, screen.height),
                scale_factor,
            );
            if looks_open {
                let look = rpv::sub_style::find(
                    &self.sub_styles,
                    self.settings.sub_size,
                    &self.settings.sub_style,
                );
                let (primary_adjust, _) = sub_adjusts_for(&self.settings);
                let rev = (
                    screen.width,
                    screen.height,
                    look.clone(),
                    primary_adjust,
                    self.ui_lang,
                );
                if self.home_preview_rev.as_ref() != Some(&rev) {
                    self.subtitle_scene_id = self.subtitle_scene_id.wrapping_add(1).max(1);
                    let id = self.subtitle_scene_id;
                    let sample = rpv::ui::Msg::SubPreviewSample.text(self.ui_lang).to_owned();
                    let cue = rpv::subtitle::Cue {
                        start: 0.0,
                        end: 10.0,
                        text: sample,
                        styled_text: None,
                        ass: None,
                        webvtt: None,
                        bitmap: None,
                    };
                    let aspect = f64::from(screen.width.max(1)) / f64::from(screen.height.max(1));
                    let header = rpv::sub_style::header(rpv::settings::SubPosition::Bottom, aspect);
                    let cues = rpv::sub_style::plain_as_ass(&[cue], &[]);
                    self.subtitle_scene = Some(std::sync::Arc::new(rpv::rich_subtitle::Scene {
                        id,
                        generation: self.subtitle_source_gen.wrapping_add(1).max(1),
                        header,
                        forced: Some(rpv::sub_style::Forced {
                            style: "Default".to_owned(),
                            look,
                        }),
                        adjust: primary_adjust,
                        use_margins: false,
                        attachments: self.subtitle_attachments.clone(),
                        cues,
                        screen: [screen.width, screen.height],
                        video: [screen.width, screen.height],
                        shape: None,
                        video_matrix: None,
                        reposition: None,
                        secondary: None,
                    }));
                    self.subtitle_revision = None;
                    self.home_preview_rev = Some(rev);
                }
                let ready = self.subtitle_worker.request_ref(
                    self.subtitle_scene.as_ref().unwrap(),
                    500,
                    (gpu.refresh_period_ns() / 1_000_000).max(1) as i64,
                );
                self.subtitle_ready = ready.is_some();
                let strip_bottom = screen.height as i32 - (16.0 * scale_factor).round() as i32;
                let strip_top = rpv::ui::layout::subtitle_preview_top(
                    &self.ui,
                    (screen.width, screen.height),
                    scale_factor,
                    None,
                    false,
                )
                .unwrap_or(0);
                let ready = ready
                    .map(|frame| rpv::rich_subtitle::clamp_to_band(frame, strip_top, strip_bottom));
                gpu.set_subtitles(ready.unwrap_or_default());
            } else if self.home_preview_rev.take().is_some() {
                self.subtitle_ready = true;
                gpu.set_subtitles(Default::default());
            }
            // As a paused picture: nothing to present again until the screen asked for changes.
            gpu.hold_still = !caps.vrr
                && current
                && (!looks_open || self.subtitle_ready)
                && self.opts.ui_test.is_none()
                && self.opts.dump_frame.is_none()
                && self.proof_dump.is_none();
            if let Some(window) = &self.window {
                window.set_cursor_visible(true);
            }
            let overlay_words = self
                .overlay
                .as_deref()
                .filter(|o| o.size == (screen.width, screen.height))
                .map(|o| o.words.as_slice());
            if !looks_open
                && !gpu.output_hdr()
                && self.opts.dump_frame.is_none()
                && self.proof_dump.is_none()
            {
                gpu.lock_shift = None;
                gpu.steady_mode_active = false;
                gpu.steady_next = None;
                gpu.steady_mix = None;
                gpu.draw_black_with_overlay(overlay_words)
            } else {
                let black = self.black.get_or_insert_with(black_frame);
                gpu.lock_shift = None;
                gpu.steady_mode_active = false;
                gpu.steady_next = None;
                gpu.steady_mix = None;
                gpu.draw_video(black, overlay_words, false)
            }
        } else if self.playback.is_some() || self.pending_open.is_some() {
            // File opening or first frame/resume decoding asynchronously: keep the window alive
            // on a clean black canvas (never test-pattern color bars).
            if self
                .playback
                .as_ref()
                .is_some_and(|m| m.video_index == u32::MAX)
            {
                self.subtitle_ready = true;
            }
            gpu.hold_still = !caps.vrr
                && self.opts.ui_test.is_none()
                && self.opts.dump_frame.is_none()
                && self.proof_dump.is_none();
            if let Some(window) = &self.window {
                window.set_cursor_visible(true);
            }
            if !gpu.output_hdr() && self.opts.dump_frame.is_none() && self.proof_dump.is_none() {
                gpu.lock_shift = None;
                gpu.steady_mode_active = false;
                gpu.steady_next = None;
                gpu.steady_mix = None;
                gpu.draw_black_with_overlay(None)
            } else {
                let black = self.black.get_or_insert_with(black_frame);
                gpu.lock_shift = None;
                gpu.steady_mode_active = false;
                gpu.steady_next = None;
                gpu.steady_mix = None;
                gpu.draw_video(black, None, false)
            }
        } else {
            if let Some(min) = exact {
                // A 23,976 frames/s source on the monotonic clock: only the driver's target times.
                const STEP: i64 = 41_708_333;
                let now = rpv_core::clock::monotonic_ns();
                let frame = |at: i64| rpv::pacing::Span {
                    pts_ns: at.div_euclid(STEP) * STEP,
                    next_ns: Some(at.div_euclid(STEP) * STEP + STEP),
                };
                let on = self.pace.last_media().unwrap_or(now as i64);
                let slot = self.pace.next(
                    now,
                    now as i64,
                    gpu.presentation_target_ns(),
                    Some(frame(on)),
                    min,
                    false,
                );
                gpu.aim(slot.target_ns);
                gpu.stamp(
                    frame(slot.media_ns).pts_ns / 1000,
                    slot.target_ns,
                    slot.media_ns,
                    false,
                );
            }
            gpu.draw_test_pattern(self.bar_x)
        };
        if let Some(landed_us) = stable_position {
            self.stable_seek_us = Some(landed_us);
            if let Some(seek) = self.arrow_seek.filter(|seek| seek.landed) {
                self.arrow_seek = None;
                let from = seek.from_us as f64 / 1e6;
                let landed = landed_us as f64 / 1e6;
                eprintln!(
                    "rpv: arrow from={from:.3} landed={landed:.3} delta={:+.3}",
                    landed - from
                );
                self.ui.notify(
                    rpv::ui::Notice::Seek(seek.landed_delta(landed_us)),
                    Instant::now(),
                );
                self.woken = true;
            }
        }
        if let Some(path) = self.opts.dump_frame.take()
            && let Err(e) = gpu.dump_video(&path)
        {
            return self.fail(el, e);
        }
        let now_after = Instant::now();
        let loading_media = self.pending_open.is_some()
            || self.playback.as_ref().is_some_and(|p| {
                p.seeking().is_some()
                    || p.subtitle_switching()
                    || (p.current.is_none() && p.video_index != u32::MAX)
            });
        let poll_interval = if loading_media {
            Duration::from_millis(16)
        } else {
            STILL_POLL
        };
        let poll_until = gpu.still.then_some(now_after + poll_interval);
        let toast_until = (!self.ui.update_dismissed)
            .then_some(self.ui.update_toast_until)
            .flatten()
            .filter(|&t| now_after < t);
        self.still_until = if self.osd_anim.is_animating() {
            None
        } else {
            poll_until.map(|poll| {
                let poll = toast_until.map_or(poll, |until| poll.min(until));
                self.ui.notice.map_or(poll, |(_, until)| poll.min(until))
            })
        };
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
                if self.home.is_none()
                    && self.pending_open.is_none()
                    && self.playback.as_ref().is_some_and(|p| p.current.is_some())
                    && let Some(start) = self.opened_at.take()
                {
                    eprintln!(
                        "rpv: first_media_ms={:.2} automated={} hwdec={} hdr={} refresh_ns={} seq={}",
                        start.elapsed().as_secs_f64() * 1000.0,
                        self.opts.automated(),
                        self.settings.hwdec,
                        gpu.output_hdr(),
                        gpu.refresh_period_ns(),
                        gpu.present_id
                    );
                }
                self.startup_frames = self.startup_frames.saturating_add(1);
                if self.startup_frames == 1 {
                    #[cfg(windows)]
                    eprintln!("rpv: first frame rendered");
                }
                if !rpv::crash_win32::is_running() && self.startup_frames >= 3 {
                    rpv::crash_win32::set_stage(rpv::crash_win32::Stage::Running);
                    if !self.opts.automated() {
                        rpv::crash_win32::clear_startup_sentinel();
                        if gpu.safe_mode() > 0 && !gpu.safe_from_env() {
                            rpv::crash_win32::write_saved_safe_mode(
                                gpu.driver_id(),
                                gpu.safe_mode(),
                            );
                        } else if gpu.safe_mode() == 0 && !gpu.safe_from_env() {
                            rpv::crash_win32::clear_saved_safe_mode();
                        }
                    }
                    #[cfg(windows)]
                    eprintln!("rpv: startup ok (safe={})", gpu.safe_mode());
                }
                for r in &rows {
                    self.vrr_seen.observe(r.seq, r.actual_ns, r.refresh_ns);
                    if r.trusted_scanout && !self.pace_exact {
                        self.display_sync
                            .observe_present(r.actual_ns, gpu.refresh_period_ns());
                    }
                }
                let media_ready = self.playback.as_ref().is_some_and(|m| {
                    m.seeking().is_none() && (m.current.is_some() || m.video_index == u32::MAX)
                });
                if self.preroll
                    && media_ready
                    && self.subtitle_ready
                    && !vrr_settling
                    && rows.iter().any(|r| r.seq >= self.preroll_start_id)
                {
                    self.preroll = false;
                    if self.opts.log_timing.is_some()
                        || std::env::var_os("RPV_TRACE_OPEN").is_some()
                    {
                        eprintln!(
                            "rpv: playing after {:.0} ms of first picture · vrr seen={}",
                            self.preroll_since
                                .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3),
                            self.vrr_seen.live()
                        );
                    }
                    if let Some(media) = &mut self.playback {
                        if self.paused {
                            media.audio.pause(true);
                        } else if !media.leading_audio() {
                            // Frames queued during preroll still show the first image; FIFO shows them one
                            // refresh apart after the last reported present.
                            let now = rpv_core::clock::monotonic_ns();
                            let until = match self.pace.last_target().filter(|_| self.pace_exact) {
                                // Paced exactly, the last present queued shows at its target.
                                Some(target) => target.saturating_sub(now),
                                None => rows
                                    .iter()
                                    .filter(|r| r.actual_ns > 0)
                                    .max_by_key(|r| r.seq)
                                    .map_or(0, |r| {
                                        let queued = gpu.present_id.saturating_sub(r.seq);
                                        (r.actual_ns + queued * gpu.refresh_period_ns())
                                            .saturating_sub(now)
                                    }),
                            };
                            media.audio.resume_after(until as f64 / 1e9);
                        }
                    }
                }
                if self.seek_resume_pending
                    && (gpu.accepted_present_id != accepted_before
                        || !has_current
                        || self.playback.as_ref().is_none_or(|media| {
                            self.fit_return_generation != Some(media.command_generation())
                        }))
                {
                    self.seek_resume_pending = false;
                    self.fit_return_generation = None;
                    if let Some(media) = &mut self.playback
                        && !self.paused
                        && !self.preroll
                        && media.seeking().is_none()
                    {
                        let now = rpv_core::clock::monotonic_ns();
                        let until = match self.pace.last_target().filter(|_| self.pace_exact) {
                            Some(target) => target.saturating_sub(now),
                            None => rows
                                .iter()
                                .filter(|r| r.actual_ns > 0)
                                .max_by_key(|r| r.seq)
                                .map_or(0, |r| {
                                    let queued = gpu.present_id.saturating_sub(r.seq);
                                    (r.actual_ns + queued * gpu.refresh_period_ns())
                                        .saturating_sub(now)
                                }),
                        };
                        media.audio.resume_after(until as f64 / 1e9);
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
            Err(e) => {
                if self.startup_frames == 0 {
                    self.startup_gpu_error = true;
                }
                return self.fail(el, e);
            }
        }
        self.fit_refresh(el, playing);
        if self.session.audio_fallback_pending
            && let Some(media) = &self.playback
        {
            // The first moving frame can bring up the calibration screen. Its return seek
            // must land before the fallback notice starts, too.
            let uncovered = media_visible
                && self.pending_open.is_none()
                && !self.preroll
                && self.fit_screen.is_none()
                && media.seeking().is_none()
                && (playing || self.paused || media.video_index == u32::MAX);
            notify_audio_fallback(
                &mut self.session.audio_fallback_pending,
                &mut self.ui,
                media.audio_index,
                Instant::now(),
                uncovered,
            );
            self.woken |= !self.session.audio_fallback_pending;
        }
        self.bar_x = self.bar_x.wrapping_add(step);
        if self.playback.as_ref().is_some_and(|p| {
            p.eof
                && match p.duration() {
                    Some(d) => p.audio.clock() >= d.as_secs_f64(),
                    None => p.next_pts().is_none() && p.audio.queued_duration() <= 0.05,
                }
        }) {
            self.at_end(el);
        } else if self.ui.next.is_some() {
            // A seek back leaves the end: the countdown ends with it. Esc's stop holds until
            // another file opens.
            self.ui.next = None;
            self.session.next_file = None;
        }
        let started = *self.started.get_or_insert_with(Instant::now);
        if self.opts.duration.is_some_and(|d| started.elapsed() >= d) {
            self.exit_requested_at.get_or_insert_with(Instant::now);
            el.exit();
        }
    }
}

/// What the player does on a frame at the end of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndStep {
    /// The countdown runs.
    Wait,
    /// The countdown is over: open the next file.
    OpenNext,
    /// Esc stopped the countdown: stay on the last picture.
    Stay,
    /// Autoplay was turned off while counting down: stop the countdown as Esc does.
    Stop,
    /// Start counting down to the next file.
    Start,
    /// No next file, or the option is off: close, as before the countdown existed.
    Close,
}

/// The step at the end of a file. `has_next` looks for the next file in the folder; it runs
/// only when the answer matters.
fn end_step(
    countdown: Option<rpv::ui::Countdown>,
    stopped: bool,
    autoplay: bool,
    keep_open: bool,
    automated: bool,
    now: Instant,
    has_next: impl FnOnce() -> bool,
) -> EndStep {
    match countdown {
        Some(_) if !autoplay => EndStep::Stop,
        Some(c) if c.expired(now) => EndStep::OpenNext,
        Some(_) => EndStep::Wait,
        None if stopped => EndStep::Stay,
        None if automated => EndStep::Close,
        None if autoplay && has_next() => EndStep::Start,
        None if keep_open => EndStep::Stay,
        None => EndStep::Close,
    }
}

/// The choice a click on a setting picks: choice `clicked`, or the one after `active` for a
/// click on the setting's name; `None` for the choice already active.
/// The system's double-click time: Windows' setting, 350 ms elsewhere.
fn double_click_time() -> Duration {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetDoubleClickTime() -> u32;
        }
        // SAFETY: reads a system setting, no arguments.
        let ms = unsafe { GetDoubleClickTime() };
        Duration::from_millis(u64::from(ms.clamp(100, 900)))
    }
    #[cfg(not(windows))]
    Duration::from_millis(350)
}

/// A second click on the video, within the double-click time and close to the first.
fn is_double_click(
    (t0, p0): (Instant, (f32, f32)),
    (t, p): (Instant, (f32, f32)),
    interval: Duration,
    slop: f32,
) -> bool {
    t.duration_since(t0) <= interval && (p.0 - p0.0).hypot(p.1 - p0.1) <= slop
}

/// The mode the interpolation notice names after a key press: the one asked for, not the one
/// the engine runs yet (it catches up a few frames later); `None` when it cannot run here.
fn interp_notice(
    asked: rpv::interp::Mode,
    supported: bool,
    unavailable: bool,
) -> Option<rpv::interp::Mode> {
    use rpv::interp::Mode;
    let runs = supported && !unavailable;
    (asked == Mode::Off || runs).then_some(asked)
}

/// The interpolation choices and the image ladder's steps, in the panel's order, for the log.
const INTERP_NAMES: [&str; 4] = ["off", "steady", "camera", "all"];
const IMAGE_NAMES: [&str; 5] = ["original", "basic", "no-bands", "restored", "redrawn"];

fn picked(active: usize, clicked: Option<usize>, count: usize) -> Option<usize> {
    match clicked {
        Some(i) if i == active => None,
        Some(i) => Some(i),
        // A setting with no fixed choices (a look by name) has no next one.
        None => (count > 0).then(|| (active + 1) % count),
    }
}

/// Whether Esc's stop at the end survives opening `path`: only when it is the same file.
fn keeps_stop(stopped: bool, open: Option<&std::path::Path>, path: &std::path::Path) -> bool {
    stopped && open == Some(path)
}

/// With `RPV_TEST_FAIL_APPLY` set, the first setting that reopens the file fails once after
/// closing it, so a proof can watch the player put the previous value back.
fn simulated_failure() -> bool {
    static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    std::env::var_os("RPV_TEST_FAIL_APPLY").is_some()
        && !USED.swap(true, std::sync::atomic::Ordering::Relaxed)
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
    frame: Option<&rpv::playback::Frame>,
    frame_rate: Option<f64>,
    screen: rpv::ui::data::ScreenFacts,
) -> rpv::ui::data::MediaFacts {
    use rpv::ui::data::{AudioFacts, MediaFacts, VideoFacts, codec_name, color_text, video_codec};
    let streams = media.demux.streams();
    let stream = |index: Option<u32>| index.and_then(|i| streams.iter().find(|s| s.index == i));
    let video = stream(Some(media.video_index)).map(|s| {
        let bits = frame.map(frame_bits);
        let color = frame.zip(bits).and_then(|(frame, bits)| {
            let color = frame
                .metadata()
                .resolve_for(bits, frame.height())
                .metadata
                .color
                .value;
            color_text(color.primaries, color.transfer)
        });
        VideoFacts {
            codec: video_codec(s),
            width: frame.map_or(s.width, rpv::playback::Frame::width),
            height: frame.map_or(s.height, rpv::playback::Frame::height),
            frame_rate,
            bits,
            color,
            hardware: frame.map(|frame| matches!(frame, rpv::playback::Frame::Gpu(_))),
        }
    });
    let audio = stream(media.audio_index).map(|s| AudioFacts {
        codec: codec_name(&s.codec),
        channels: s.channels,
        sample_rate: s.sample_rate,
    });
    let subtitle = media
        .subtitles_visible
        .then(|| media.subtitle_codec())
        .flatten()
        .map(codec_name);
    MediaFacts {
        file_name: file.file_name.clone(),
        container: file.container.map(str::to_owned),
        size_bytes: file.size,
        duration: media.duration().map(|d| d.as_secs_f64()),
        video,
        audio,
        subtitle,
        has_subtitles: media.has_sidecar()
            || streams
                .iter()
                .any(|s| s.kind == rpv_core::StreamKind::Subtitle),
        screen: Some(screen),
    }
}

fn update_toast_live(
    ui: &rpv::ui::UiState,
    update_status: &rpv::ui::UpdateUi,
    now: Instant,
) -> bool {
    !ui.update_dismissed
        && ui.panel == rpv::ui::Panel::None
        && ui.next.is_none()
        && (matches!(
            update_status,
            rpv::ui::UpdateUi::Downloading(..) | rpv::ui::UpdateUi::Installing(_)
        ) || (matches!(
            update_status,
            rpv::ui::UpdateUi::Available(_) | rpv::ui::UpdateUi::Failed(_)
        ) && ui.update_toast_until.is_some_and(|t| now < t)))
}

fn update_ui(status: &rpv::update::Status) -> rpv::ui::UpdateUi {
    use rpv::ui::UpdateUi;
    use rpv::update::Status;
    match status {
        Status::Idle => UpdateUi::None,
        Status::Checking => UpdateUi::Checking,
        Status::UpToDate => UpdateUi::UpToDate,
        Status::Available(r) => UpdateUi::Available(r.version.clone()),
        Status::Downloading { version, percent } => {
            UpdateUi::Downloading(version.clone(), *percent)
        }
        Status::Installing { version } => UpdateUi::Installing(version.clone()),
        Status::Failed(kind) => UpdateUi::Failed(*kind),
    }
}

/// The interface over the playing file at `position`. `hits` are the click areas on screen,
/// which snap the cursor over a panel entry to that entry.
#[allow(clippy::too_many_arguments)]
fn ui_frame(
    state: &rpv::ui::UiState,
    hits: &[rpv::ui::HitRect],
    file: &mut UiFile,
    media: &rpv::playback::Playback,
    info: Option<rpv::ui::data::Pipeline>,
    position: f64,
    screen: (u32, u32),
    (now, paused): (Instant, bool),
    fullscreen: bool,
    maximized: bool,
    lang: rpv::ui::UiLang,
    version: Option<String>,
    update: rpv::ui::UpdateUi,
    clock: rpv::ui::ClockTime,
    session: &rpv::session::PlaybackSession,
    ab_active: bool,
    on_top: bool,
    night_mode: bool,
    ab_split: Option<(f32, &'static str)>,
) -> rpv::overlay::UiFrame {
    use rpv::ui::Action;
    let duration = media.duration().map(|d| d.as_secs_f64());
    let streams = media.demux.streams();
    let active_sidecar = media
        .subtitles_visible
        .then(|| media.active_sidecar_index())
        .flatten();
    let video_stem = std::path::Path::new(&file.file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let sidecars = media
        .sidecar_paths()
        .iter()
        .enumerate()
        .map(|(idx, path)| (path.clone(), active_sidecar == Some(idx)))
        .collect();
    let shown_subtitle = (media.subtitles_visible && !media.sidecar_shown)
        .then_some(media.subtitle_index)
        .flatten();
    let secondary_sidecar = media
        .subtitles_visible
        .then(|| media.active_secondary_sidecar_index())
        .flatten();
    let secondary_subtitle = (media.subtitles_visible && secondary_sidecar.is_none())
        .then_some(media.secondary_subtitle_index)
        .flatten();
    file.track_cache.ensure(
        streams,
        &file.prefs,
        TrackCacheKey {
            lang,
            audio_index: media.audio_index,
            shown_subtitle,
            secondary_subtitle,
            secondary_sidecar,
            video_stem,
            sidecars,
        },
    );
    let audio_fallback_detail = match (state.notice_at(now), media.audio_index) {
        (Some(rpv::ui::Notice::AudioFallback), Some(index)) => media
            .demux
            .streams()
            .iter()
            .find(|stream| stream.index == index)
            .map(|stream| rpv::ui::data::audio_codec_detail(stream, lang)),
        _ => None,
    };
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
        if let Some(band) = rpv::ui::layout::over_progress(hits, at) {
            return Some((at.0.floor() + 0.5, band.y as f32 + band.h as f32 / 2.0));
        }
        let hit = rpv::ui::layout::hit(hits, at.0, at.1)?;
        matches!(
            hit.action,
            Action::Audio(_)
                | Action::Subtitle(_)
                | Action::Sidecar(_)
                | Action::SecondarySubtitle(_)
                | Action::SecondarySidecar(_)
                | Action::Setting(..)
                | Action::Step(..)
                | Action::RememberFolderContent
                | Action::RememberFolderSubAss
                | Action::Section(_)
                | Action::Looks
                | Action::LooksBack
                | Action::Look(_)
                | Action::LookOp(_)
                | Action::Field(..)
                | Action::Fonts
                | Action::Family(_)
                | Action::ScrollFontsTrack(_)
                | Action::Minimize
                | Action::Maximize
                | Action::Close
                | Action::UpdateCheck
                | Action::UpdateApply
                | Action::UpdateDismiss
                | Action::Help
                | Action::Chip(_)
                | Action::ToggleNightMode
        )
        .then(|| {
            let r = hit.rect;
            (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
        })
    });
    let audio_mode = session.audio_only.then(|| {
        let title = file
            .episode
            .titulo
            .clone()
            .or_else(|| file.episode.serie.clone())
            .unwrap_or_default();
        let detail = media.audio_index.and_then(|idx| {
            streams
                .iter()
                .find(|s| s.index == idx)
                .map(|s| rpv::ui::data::audio_codec_detail(s, lang))
        });
        rpv::ui::AudioModeView {
            cover: session.cover_picture.clone(),
            title,
            subtitle: Some(rpv::ui::Msg::AudioOnly.text(lang).into()),
            detail,
        }
    });
    let tracks = if session.audio_only {
        streams
            .iter()
            .find(|s| Some(s.index) == media.audio_index)
            .and_then(|s| rpv::ui::data::audio_text(&s.language, &s.title, lang))
            .or_else(|| {
                let playing = file.track_cache.audio.iter().find(|t| t.active)?;
                Some(playing.name.clone())
            })
            .unwrap_or_default()
    } else {
        file.track_cache.tracks_text.clone()
    };
    let subtitles = if session.audio_only {
        Vec::new()
    } else {
        file.track_cache.subtitles.clone()
    };
    rpv::overlay::UiFrame {
        state: rpv::ui::UiState {
            visible_until: state.visible_until.filter(|t| now < *t),
            hover,
            panel: state.panel,
            notice: state.notice.filter(|(_, until)| now < *until),
            next: state.next,
            section: state.section,
            scroll: state.scroll,
            looks: state.looks,
            font_scroll: state.font_scroll,
            font_query: state.font_query.clone(),
            font_preedit: state.font_preedit.clone(),
            name_edit: state.name_edit.clone(),
            update_dismissed: state.update_dismissed,
            update_toast_until: state.update_toast_until.filter(|t| now < *t),
            hud_pinned: state.hud_pinned,
        },
        data: rpv::ui::UiData {
            episode: file.episode.clone(),
            total: file.total,
            position,
            duration,
            chapters: file.chapters.clone(),
            tracks,
            volume: (volume * 100.0).round().clamp(0.0, 150.0) as u8,
            muted,
            paused,
            clock,
            fullscreen,
            maximized,
            audio: file.track_cache.audio.clone(),
            audio_fallback_detail,
            subtitles,
            info,
            settings: None,
            next: None,
            home: None,
            dragging: None,
            version,
            update,
            fit: None,
            audio_only: session.audio_only,
            audio_mode,
            night_mode,
            status_chips: session.status_chips(ab_active, on_top, night_mode, lang),
            screenshot_name: session.screenshot_name.clone(),
            ab_split,
            lang,
            scale_factor: 1.0,
        },
    }
}

/// The start screen as the interface draws it (with optional Settings panel overlay).
#[allow(clippy::too_many_arguments)]
fn home_frame(
    home: &Home,
    state: &rpv::ui::UiState,
    settings: Option<rpv::ui::SettingsView>,
    dragging: Option<&Option<rpv::ui::Episode>>,
    hits: &[rpv::ui::HitRect],
    now: Instant,
    lang: rpv::ui::UiLang,
    fullscreen: bool,
    maximized: bool,
    scale_factor: f64,
    version: Option<String>,
    update: rpv::ui::UpdateUi,
) -> rpv::overlay::UiFrame {
    use rpv::ui::Action;
    let hover = state.hover.and_then(|at| {
        let hit = rpv::ui::layout::hit(hits, at.0, at.1)?;
        matches!(
            hit.action,
            Action::Minimize
                | Action::Maximize
                | Action::Close
                | Action::Settings
                | Action::Setting(..)
                | Action::Step(..)
                | Action::RememberFolderContent
                | Action::RememberFolderSubAss
                | Action::Section(_)
                | Action::Looks
                | Action::LooksBack
                | Action::Look(_)
                | Action::LookOp(_)
                | Action::Field(..)
                | Action::Fonts
                | Action::Family(_)
                | Action::ScrollFontsTrack(_)
                | Action::UpdateCheck
                | Action::UpdateApply
                | Action::UpdateDismiss
                | Action::Help
                | Action::Chip(_)
                | Action::ToggleNightMode
        )
        .then(|| {
            let r = hit.rect;
            (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
        })
    });
    rpv::overlay::UiFrame {
        state: rpv::ui::UiState {
            hover,
            panel: state.panel,
            notice: state.notice.filter(|(_, until)| now < *until),
            section: state.section,
            scroll: state.scroll,
            looks: state.looks,
            font_scroll: state.font_scroll,
            font_query: state.font_query.clone(),
            font_preedit: state.font_preedit.clone(),
            name_edit: state.name_edit.clone(),
            update_dismissed: state.update_dismissed,
            ..Default::default()
        },
        data: rpv::ui::UiData {
            home: Some(home.view()),
            settings,
            dragging: dragging.cloned(),
            fullscreen,
            maximized,
            scale_factor,
            version,
            update,
            lang,
            ..Default::default()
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

/// The stats overlay's snapshot for this refresh: the interpolation as it runs and why it is not
/// `setting`, then the GPU side. Its state line goes to the log when it changes.
fn fill_stats(
    stats: &mut rpv::stats::Stats,
    said: &mut Option<rpv::stats::StateKey>,
    (interp, setting): (&rpv::interp::Interp, rpv::interp::Mode),
    gpu: &gpu::Gpu,
) {
    let target = gpu.interp_target(setting);
    let off = rpv::stats::interp_off(
        setting,
        target.err(),
        interp.unavailable,
        gpu.interp_mode_off(),
    );
    let runs = target.is_ok() && interp.unavailable.is_none();
    stats.interp_setting = setting;
    stats.interp = if runs {
        interp.mode
    } else {
        rpv::interp::Mode::Off
    };
    stats.rife2x = runs && interp.rife2x;
    stats.interp_stride = if runs && interp.camera_rife {
        interp.stride().min(255) as u8
    } else {
        1
    };
    stats.interp_off = off;
    stats.interp_preparing = setting != rpv::interp::Mode::Off && gpu.camera_rife_preparing();
    gpu.fill_stats(stats);
    if !said
        .as_ref()
        .is_some_and(|prev| stats.matches_state_key(prev))
    {
        let state = stats.state();
        eprintln!("rpv: stats {state}");
        *said = Some(stats.state_key());
    }
}

fn frame_times(pts: Option<i64>, time_base: rpv_core::Rational, position: f64) -> (i64, i64) {
    let playback_ms = (position * 1000.0).floor() as i64;
    let Some(pts) = pts else {
        return (0, playback_ms);
    };
    let source_us = (rpv::playback::seconds(pts, time_base) * 1e6).round() as i64;
    // An early-selected video frame may lead audio by half a refresh. Once
    // audio catches up, keep cues moving through VFR holds/stills/video EOF.
    (source_us, source_us.div_euclid(1000).max(playback_ms))
}

impl ApplicationHandler<AppEvent> for App {
    fn user_event(&mut self, el: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Ipc(cmd) => {
                match cmd {
                    rpv::ipc::IpcCommand::Focus => {
                        if let Some(w) = &self.window {
                            w.set_minimized(false);
                            w.focus_window();
                        }
                    }
                    rpv::ipc::IpcCommand::OpenReplace(paths) => {
                        let q = rpv::playlist::Queue::from_inputs(&paths);
                        if let Some(first) = q.current().map(std::path::Path::to_path_buf) {
                            self.queue = q;
                            self.play_chosen_keep_queue(first);
                            if let Some(w) = &self.window {
                                w.set_minimized(false);
                                w.focus_window();
                            }
                        } else {
                            self.ui.notify(rpv::ui::Notice::CannotOpen, Instant::now());
                        }
                    }
                    rpv::ipc::IpcCommand::Enqueue(paths) => {
                        let added = rpv::playlist::Queue::from_inputs(&paths);
                        if !added.is_empty() {
                            if self.queue.is_empty()
                                && self.home.is_none()
                                && let Some(cur) = self.opts.file.clone()
                            {
                                self.queue.replace(vec![cur]);
                            }
                            self.queue.append(added.items().to_vec());
                            if (self.home.is_some() || self.playback.is_none())
                                && let Some(first) =
                                    self.queue.current().map(std::path::Path::to_path_buf)
                            {
                                self.play_chosen_keep_queue(first);
                            }
                        }
                    }
                }
                self.woken = true;
            }
            AppEvent::Media(cmd) => {
                match cmd {
                    rpv::media_control::MediaCommand::Raise => {
                        if let Some(w) = &self.window {
                            w.set_minimized(false);
                            w.focus_window();
                        }
                    }
                    rpv::media_control::MediaCommand::Quit => {
                        self.exit_requested_at.get_or_insert_with(Instant::now);
                        el.exit();
                        return;
                    }
                    rpv::media_control::MediaCommand::Play => {
                        if self.paused && self.playback.is_some() {
                            self.toggle_pause();
                        }
                    }
                    rpv::media_control::MediaCommand::Pause => {
                        if !self.paused && self.playback.is_some() {
                            self.toggle_pause();
                        }
                    }
                    rpv::media_control::MediaCommand::PlayPause => {
                        if self.playback.is_some() {
                            self.toggle_pause();
                        }
                    }
                    rpv::media_control::MediaCommand::Stop => {
                        if self.playback.is_some() {
                            if !self.paused {
                                self.toggle_pause();
                            }
                            self.seek_to(el, 0.0);
                        }
                    }
                    rpv::media_control::MediaCommand::Next => {
                        self.adjacent(el, 1);
                    }
                    rpv::media_control::MediaCommand::Previous => {
                        self.adjacent(el, -1);
                    }
                    rpv::media_control::MediaCommand::SeekRelativeUs(delta_us) => {
                        if let Some(pos) = self.position() {
                            self.seek_to(el, (pos.seconds + delta_us as f64 / 1e6).max(0.0));
                        }
                    }
                    rpv::media_control::MediaCommand::SetPositionUs(pos_us) => {
                        self.seek_to(el, (pos_us as f64 / 1e6).max(0.0));
                    }
                    rpv::media_control::MediaCommand::SetVolume(vol) => {
                        if let Some(p) = &mut self.playback {
                            let clamped = (vol as f32).clamp(0.0, rpv::audio::MAX_VOLUME);
                            p.audio.set_volume(clamped);
                            self.schedule_volume_save(Instant::now());
                        }
                    }
                    rpv::media_control::MediaCommand::SetRate(rate) => {
                        self.set_speed(rate);
                    }
                }
                self.woken = true;
                self.sync_media_control(Instant::now());
            }
        }
    }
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
        let start_fullscreen =
            self.opts.fullscreen || self.opts.monitor.is_some() || self.opts.automated();
        let initial_title = if self.home.is_none() {
            self.opts
                .file
                .as_deref()
                .map(window_title)
                .unwrap_or_else(|| "rpv".into())
        } else {
            "rpv".into()
        };
        let saved_geom =
            if !start_fullscreen && !self.opts.automated() && self.opts.ui_test.is_none() {
                rpv::controls::load_window_geometry()
            } else {
                None
            };
        #[cfg(not(windows))]
        let initial_size = saved_geom.map_or(winit::dpi::LogicalSize::new(1280.0, 720.0), |g| {
            winit::dpi::LogicalSize::new(f64::from(g.width), f64::from(g.height))
        });
        #[cfg(windows)]
        let placement = if !start_fullscreen && self.opts.ui_test.is_none() {
            window_placement::initial(el, saved_geom)
        } else {
            None
        };
        #[cfg(windows)]
        let initial_size = placement.map_or_else(
            || winit::dpi::Size::from(winit::dpi::LogicalSize::new(1280, 720)),
            |p| p.size.into(),
        );
        #[cfg(windows)]
        let minimum = window_placement::minimum_size(el);
        #[cfg(not(windows))]
        let minimum = winit::dpi::LogicalSize::new(640.0, 360.0);
        let attrs = Window::default_attributes()
            .with_title(initial_title)
            .with_decorations(false)
            .with_resizable(true)
            .with_inner_size(initial_size)
            .with_min_inner_size(minimum);
        #[cfg(windows)]
        let attrs = if let Some(p) = placement {
            attrs.with_position(p.position).with_visible(false)
        } else {
            attrs
        };
        #[cfg(not(windows))]
        let attrs = if let Some(g) = saved_geom
            && let (Some(x), Some(y)) = (g.x, g.y)
        {
            let monitors: Vec<_> = el
                .available_monitors()
                .map(|m| {
                    let p = m.position();
                    let s = m.size();
                    (p.x, p.y, s.width, s.height)
                })
                .collect();
            if g.intersects_any(&monitors) {
                attrs.with_position(winit::dpi::PhysicalPosition::new(x, y))
            } else {
                attrs
            }
        } else {
            attrs
        };
        let attrs = if start_fullscreen {
            attrs.with_fullscreen(Some(Fullscreen::Borderless(monitor)))
        } else {
            attrs
        };
        // Window class / app id "rpv", so compositor rules can target the player (sets X11 WM_CLASS too).
        // On Windows this is a documented no-op: Win32 uses winit's default window class and has
        // no per-window application id.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs =
            winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, "rpv", "rpv");
        // The executable's own icon (resource 1) for the taskbar and Alt+Tab.
        #[cfg(windows)]
        let attrs = {
            use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
            let icon = || winit::window::Icon::from_resource(1, None).ok();
            attrs.with_window_icon(icon()).with_taskbar_icon(icon())
        };
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::WindowCreate);
        let window = match el.create_window(attrs) {
            Ok(w) => w,
            Err(e) => return self.fail(el, e),
        };
        #[cfg(windows)]
        if let Some(p) = placement {
            p.apply(&window);
            window.set_visible(true);
        }
        window.set_cursor_visible(false);
        #[cfg(windows)]
        let hwnd = winit::raw_window_handle::HasWindowHandle::window_handle(&window)
            .ok()
            .and_then(|h| match h.as_raw() {
                winit::raw_window_handle::RawWindowHandle::Win32(win) => Some(win.hwnd.get()),
                _ => None,
            });
        #[cfg(not(windows))]
        let hwnd: Option<isize> = None;
        if let Some(proxy) = &self.event_proxy {
            let media_proxy = proxy.clone();
            self.media_control = Some(rpv::media_control::MediaControl::start(
                self.opts.automated(),
                hwnd,
                move |cmd| {
                    let _ = media_proxy.send_event(AppEvent::Media(cmd));
                },
            ));
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if let Ok(display) = winit::raw_window_handle::HasDisplayHandle::display_handle(&window)
            && let winit::raw_window_handle::RawDisplayHandle::Wayland(wayland) = display.as_raw()
        {
            // SAFETY: winit's display lives until the event loop ends; `exiting` drops the
            // listener first.
            self.drops = Some(unsafe { rpv::dnd::Drops::new(wayland.display.as_ptr()) });
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if let (Ok(display), Ok(handle)) = (
            winit::raw_window_handle::HasDisplayHandle::display_handle(&window),
            winit::raw_window_handle::HasWindowHandle::window_handle(&window),
        ) && let (
            winit::raw_window_handle::RawDisplayHandle::Wayland(display),
            winit::raw_window_handle::RawWindowHandle::Wayland(surface),
        ) = (display.as_raw(), handle.as_raw())
        {
            // SAFETY: both live until the event loop ends; `exiting` drops the hint first.
            self.content_type = unsafe {
                rpv::content_type::mark_game(display.display.as_ptr(), surface.surface.as_ptr())
            };
        }
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::GpuNew);
        if !self.opts.automated() {
            let app_version = rpv::crash_win32::app_version();
            let sentinel = rpv::crash_win32::read_startup_sentinel();
            self.startup_crash_escalation =
                rpv::crash_win32::startup_crash_escalation(sentinel.as_ref(), &app_version);
            rpv::crash_win32::write_startup_sentinel(
                &app_version,
                self.startup_crash_escalation.unwrap_or(0),
            );
        }
        match gpu::Gpu::new(
            &window,
            self.opts.log_timing.is_some(),
            self.settings.image_quality,
            self.settings.image_deband,
            self.settings.image_clean,
            self.settings.image_dering,
            self.settings.image_denoise,
            self.settings.image_grain_guard,
            self.settings.image_edge_upscale,
            self.settings.image_neural,
            self.settings.image_grain,
            self.settings.image_chroma_guided,
            self.settings.measure_peak,
            self.startup_crash_escalation,
            self.opts.gpu.as_deref(),
        ) {
            Ok(mut g) => {
                g.set_quality_sync_open(self.opts.dump_frame.is_some());
                g.set_subtitle_hdr_nits(f32::from(self.settings.sub_hdr_nits));
                eprintln!("rpv: tempo de apresentação via {}", g.mode);
                // Hyprland maps a fullscreen request tiled and sends the fullscreen size only
                // after the first buffer: a black one, so the first picture is built at that size.
                rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::PresentBlack);
                if let Err(e) = g.present_black() {
                    self.startup_gpu_error = true;
                    return self.fail(el, e);
                }
                if start_fullscreen {
                    self.settle_until = Some(Instant::now() + SETTLE_WAIT);
                }
                self.gpu = Some(g);
                if let (Some(media), Some(path)) = (self.playback.take(), self.opts.file.clone()) {
                    let newest = self.home.as_ref().and_then(Home::first_position);
                    let start = match (newest, self.opts.ui_test.and_then(|ui| ui.fixture((1, 1))))
                    {
                        // The start screen's picture: the newest file, still, where it was left.
                        (Some(position), _) => Start::At {
                            position,
                            paused: true,
                            subtitles: false,
                            sidecar: None,
                        },
                        (None, Some((_, _, instant))) => Start::Still(instant),
                        (None, None) => Start::Saved,
                    };
                    // Start the media clock only after presentation has actually begun.
                    if let Err(e) = self.start(media, path, start) {
                        if self.home.is_none() {
                            return self.fail(el, e);
                        }
                        eprintln!("rpv: fundo da tela inicial: {e}");
                        self.playback = None;
                        self.opts.file = None;
                    }
                } else if self.pending_open.is_none()
                    && let Some(path) = self.opts.file.clone()
                {
                    // Interactive startup: the window is already mapped and responsive while the
                    // file opens and seeks off the UI thread.
                    let start = match self.home.as_ref().and_then(Home::first_position) {
                        Some(position) => Start::At {
                            position,
                            paused: true,
                            subtitles: false,
                            sidecar: None,
                        },
                        None => Start::Saved,
                    };
                    let exit_on_error = self.home.is_none();
                    self.spawn_open(path, start, None, exit_on_error);
                }
            }
            Err(e) => {
                self.startup_gpu_error = true;
                return self.fail(el, e);
            }
        }
        self.window = Some(window);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        // Any event may change what the screen shows: the next frame draws at once.
        self.woken |= !matches!(event, WindowEvent::RedrawRequested);
        match event {
            WindowEvent::CloseRequested => {
                self.exit_requested_at.get_or_insert_with(Instant::now);
                el.exit();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = (position.x as f32, position.y as f32);
                let now = Instant::now();
                self.ui.moved(pos, now);
                if self.ui.panel == rpv::ui::Panel::Settings
                    && self.ui.looks == rpv::ui::LooksPage::Fonts
                    && let Some((rect, max)) = self.font_drag
                {
                    let frac = ((pos.1 - rect.y as f32) / rect.h.max(1) as f32).clamp(0.0, 1.0);
                    self.ui.font_scroll = (frac * max).round();
                } else if self.session.ab_drag {
                    if let Some(gpu) = &mut self.gpu {
                        let w = gpu.extent().width.max(1) as f32;
                        gpu.set_ab_mode(gpu::AbMode::Curtain((pos.0 / w).clamp(0.0, 1.0)));
                    }
                } else if self.session.seek_drag.active() {
                    if let Some(d) = self.playback.as_ref().and_then(|p| p.duration()) {
                        let scale = self
                            .window
                            .as_ref()
                            .map_or(1.0, |w| w.scale_factor().max(1.0))
                            as f32;
                        let chapters = self
                            .ui_file
                            .as_ref()
                            .map_or(&[][..], |f| f.chapters.as_slice());
                        if let Some(target) = self.session.seek_drag.update(
                            pos.0,
                            d.as_secs_f64(),
                            chapters,
                            scale,
                            now,
                        ) {
                            self.seek_to(el, target);
                        }
                    }
                } else if let Some(rect) = self.volume_drag {
                    if let Some(p) = &mut self.playback {
                        let frac = f64::from(
                            ((pos.0 - rect.x as f32) / rect.w.max(1) as f32).clamp(0.0, 1.0),
                        );
                        let level = rpv::ui::layout::volume_fraction_to_level(frac);
                        p.audio.set_volume(level);
                        self.schedule_volume_save(now);
                        self.ui.notify(rpv::ui::Notice::Volume, now);
                    }
                } else if let Some((sx, sy)) = self.bg_click.pending_drag {
                    let scale = self
                        .window
                        .as_ref()
                        .map_or(1.0, |w| w.scale_factor().max(1.0))
                        as f32;
                    if (pos.0 - sx).hypot(pos.1 - sy) >= 4.0 * scale {
                        self.bg_click.cancel_drag_and_clicks();
                        self.set_cursor_icon(CursorIcon::Default);
                        if let Some(w) = &self.window
                            && w.fullscreen().is_none()
                            && !self.is_maximized()
                        {
                            let _ = w.drag_window();
                        }
                    }
                }
                if let Some(w) = &self.window {
                    w.set_cursor_visible(true);
                }
                if self.font_drag.is_none()
                    && !self.session.seek_drag.active()
                    && !self.session.ab_drag
                    && self.volume_drag.is_none()
                {
                    let scale = self
                        .window
                        .as_ref()
                        .map_or(1.0, |w| w.scale_factor().max(1.0))
                        as f32;
                    let on_curtain = !self.ui.panel.holds_controls()
                        && self.gpu.as_ref().is_some_and(|g| {
                            if let gpu::AbMode::Curtain(frac) = g.ab_mode() {
                                (pos.0 - frac * g.extent().width as f32).abs() <= 14.0 * scale
                            } else {
                                false
                            }
                        });
                    let resize_dir = self.window_resize_dir(pos);
                    let icon = if on_curtain {
                        CursorIcon::ColResize
                    } else if resize_dir.is_some() {
                        resize_cursor(resize_dir)
                    } else if rpv::ui::layout::hit(&self.hits, pos.0, pos.1).is_some_and(|h| {
                        !matches!(
                            h.action,
                            rpv::ui::Action::Inside | rpv::ui::Action::Scroll(_, _)
                        )
                    }) {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    };
                    self.set_cursor_icon(icon);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.ui.hover = None;
                self.bg_click.pending_drag = None;
                self.bg_click.bg_press = None;
                self.set_cursor_icon(CursorIcon::Default);
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    self.bg_click.pending_drag = None;
                    self.bg_click.bg_press = None;
                    if let Some(target) = self.session.seek_drag.finish() {
                        self.seek_to(el, target);
                    }
                    self.session.ab_drag = false;
                    self.volume_drag = None;
                    if let Some(prev) = self.ab_before_hold.take()
                        && let Some(gpu) = &mut self.gpu
                    {
                        gpu.set_ab_mode(prev);
                    }
                    self.set_cursor_icon(CursorIcon::Default);
                }
            }
            WindowEvent::ModifiersChanged(mods) => self.modifiers = mods.state(),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } => {
                if self.ui.panel == rpv::ui::Panel::Tracks
                    && let Some((x, y)) = self.ui.hover
                    && let Some(hit) = rpv::ui::layout::hit(&self.hits, x, y)
                {
                    let res = match hit.action {
                        rpv::ui::Action::Subtitle(Some(idx))
                        | rpv::ui::Action::SecondarySubtitle(Some(idx)) => {
                            Some(self.toggle_secondary_subtitle(Some(idx)))
                        }
                        rpv::ui::Action::Sidecar(idx) | rpv::ui::Action::SecondarySidecar(idx) => {
                            Some(self.toggle_secondary_sidecar(idx))
                        }
                        rpv::ui::Action::Subtitle(None)
                            if self
                                .playback
                                .as_ref()
                                .is_some_and(|p| p.has_secondary_subtitle()) =>
                        {
                            Some(self.toggle_secondary_subtitle(None))
                        }
                        _ => None,
                    };
                    if let Some(res) = res {
                        let now = Instant::now();
                        match res {
                            Ok(()) => {
                                self.ui.notify(rpv::ui::Notice::SecondarySubtitle, now);
                            }
                            Err(e) => {
                                eprintln!("rpv: legenda secundária: {e}");
                                self.ui.notify(rpv::ui::Notice::NotApplied, now);
                            }
                        }
                        self.woken = true;
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                self.font_drag = None;
                if let Some(target) = self.session.seek_drag.finish() {
                    self.seek_to(el, target);
                }
                self.session.ab_drag = false;
                self.volume_drag = None;
                let now = Instant::now();
                let scale = self
                    .window
                    .as_ref()
                    .map_or(1.0, |w| w.scale_factor().max(1.0)) as f32;
                let interval = double_click_time();
                match self.bg_click.release_video(
                    now,
                    self.paused,
                    self.settings.click_pause,
                    interval,
                    scale,
                ) {
                    BgReleaseAction::None => {}
                    BgReleaseAction::ToggleFullscreen => self.toggle_fullscreen(),
                    BgReleaseAction::UndoPauseAndFullscreen => {
                        self.toggle_pause();
                        self.toggle_fullscreen();
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                if let Some((x, y)) = self.ui.hover {
                    if self.font_drag.is_none()
                        && self.ui.name_edit.is_none()
                        && let Some(dir) = self.window_resize_dir((x, y))
                    {
                        self.bg_click.pending_drag = None;
                        self.bg_click.bg_press = None;
                        self.bg_click.last_bg_click = None;
                        if let Some(w) = &self.window {
                            let _ = w.drag_resize_window(dir);
                        }
                        return;
                    }
                    let toast_live =
                        update_toast_live(&self.ui, &update_ui(self.updater.status()), now);
                    let scale = self
                        .window
                        .as_ref()
                        .map_or(1.0, |w| w.scale_factor().max(1.0))
                        as f32;
                    let on_curtain = !self.ui.panel.holds_controls()
                        && self.home.is_none()
                        && self.gpu.as_ref().is_some_and(|g| {
                            if let gpu::AbMode::Curtain(frac) = g.ab_mode() {
                                (x - frac * g.extent().width as f32).abs() <= 14.0 * scale
                            } else {
                                false
                            }
                        });
                    if on_curtain {
                        self.session.ab_drag = true;
                        self.set_cursor_icon(CursorIcon::ColResize);
                        return;
                    }
                    let handled = if self.ui.visible(now, self.paused)
                        || self.session.audio_only
                        || self.ui.next.is_some()
                        || self.home.is_some()
                        || toast_live
                    {
                        self.ui.moved((x, y), now);
                        self.click(el, x, y)
                    } else {
                        false
                    };
                    if !handled {
                        let scale = self
                            .window
                            .as_ref()
                            .map_or(1.0, |w| w.scale_factor().max(1.0))
                            as f32;
                        let can_drag = self
                            .window
                            .as_ref()
                            .is_some_and(|w| w.fullscreen().is_none())
                            && !self.is_maximized();
                        if self.home.is_none() && self.playback.is_some() {
                            self.bg_click.press_video(
                                now,
                                (x, y),
                                self.paused,
                                can_drag,
                                double_click_time(),
                                scale,
                            );
                        } else if self.window.is_some() {
                            // Double-click toggles fullscreen here too, as on the video.
                            if self
                                .bg_click
                                .last_bg_click
                                .is_some_and(|(t, (px, py), _, _)| {
                                    now.duration_since(t) <= Duration::from_millis(400)
                                        && (x - px).hypot(y - py) <= 6.0 * scale
                                })
                            {
                                self.bg_click.last_bg_click = None;
                                self.bg_click.pending_drag = None;
                                self.toggle_fullscreen();
                            } else {
                                self.bg_click.last_bg_click =
                                    Some((now, (x, y), self.paused, false));
                                if can_drag {
                                    self.bg_click.pending_drag = Some((x, y));
                                }
                            }
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let screen_h = self
                    .gpu
                    .as_ref()
                    .map_or(1440.0, |g| g.extent().height.max(1) as f32);
                let font_step = (PANEL_STEP_PX * 3.0 * (screen_h / 1440.0).clamp(0.6, 1.5)).round();
                let delta_px = |step: f32| match delta {
                    MouseScrollDelta::LineDelta(_, y) => -y * step,
                    MouseScrollDelta::PixelDelta(p) => -p.y as f32,
                };
                if let Some((max, now)) = self
                    .ui
                    .hover
                    .and_then(|at| rpv::ui::layout::font_room(&self.hits, Some(at)))
                {
                    self.ui.scroll_fonts_by(now, delta_px(font_step), max);
                    if let Some(at) = self.ui.hover {
                        self.ui.moved(at, Instant::now());
                    }
                } else if let Some(max) = self
                    .ui
                    .hover
                    .and_then(|at| rpv::ui::layout::scroll_room(&self.hits, Some(at)))
                {
                    // Over a panel that scrolls, the wheel scrolls it.
                    self.ui.scroll_by(delta_px(PANEL_STEP_PX), max);
                    if let Some(at) = self.ui.hover {
                        self.ui.moved(at, Instant::now());
                    }
                } else if self.ui.panel.holds_controls() {
                    // Never leak wheel events to audio volume while a modal panel is open.
                    if self.ui.looks == rpv::ui::LooksPage::Fonts
                        && let Some((max, now)) = rpv::ui::layout::font_room(&self.hits, None)
                    {
                        self.ui.scroll_fonts_by(now, delta_px(font_step), max);
                    } else if let Some(max) = rpv::ui::layout::scroll_room(&self.hits, None) {
                        self.ui.scroll_by(delta_px(PANEL_STEP_PX), max);
                    }
                    if let Some(at) = self.ui.hover {
                        self.ui.moved(at, Instant::now());
                    }
                } else {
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
                        && self.home.is_none()
                        && let Some(p) = &mut self.playback
                    {
                        p.audio.volume(0.05 * steps as f32);
                        let now = Instant::now();
                        self.schedule_volume_save(now);
                        self.ui.notify(rpv::ui::Notice::Volume, now);
                        if let Some(at) = self.ui.hover {
                            self.ui.moved(at, now);
                        }
                    }
                }
            }
            // Win32 emits non-zero WM_SIZE and a move to (-32000, -32000)
            // while iconic. Keep the active monitor and the last usable swapchain.
            #[cfg(windows)]
            WindowEvent::Moved(_) | WindowEvent::Resized(_) if self.is_minimized() => {}
            WindowEvent::Moved(_) => {
                self.schedule_geometry_save(Instant::now());
                self.check_monitor_change();
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                self.schedule_geometry_save(Instant::now());
                #[cfg(windows)]
                log_window_geometry(self.window.as_ref(), "resized", None, Some(size));
                #[cfg(windows)]
                let target = self
                    .window
                    .as_ref()
                    .map(|w| w.inner_size())
                    .filter(|s| s.width > 0 && s.height > 0)
                    .unwrap_or(size);
                #[cfg(not(windows))]
                let target = size;
                let log = self.opts.log_timing.is_some();
                let resized = self.gpu.as_mut().map(|g| {
                    let before = g.present_id;
                    g.resize(target.width, target.height, log).map(|()| {
                        // The temporary scaled video lacks the window controls.
                        #[cfg(windows)]
                        g.expose();
                        (before, g.present_id)
                    })
                });
                match resized {
                    Some(Err(e)) => {
                        if self.startup_frames == 0 {
                            self.startup_gpu_error = true;
                        }
                        self.fail(el, e);
                    }
                    // The new size's black frame is no picture: preroll waits for one after it.
                    Some(Ok((before, after))) if self.preroll && after != before => {
                        self.preroll_start_id = after + 1;
                    }
                    _ => {}
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && self.ui.name_edit.is_some() =>
            {
                self.name_key(&event);
            }
            WindowEvent::Ime(ime) => match ime {
                winit::event::Ime::Enabled => self.ime.1 = false,
                winit::event::Ime::Disabled => {
                    self.ime.1 = false;
                    if let Some(edit) = &mut self.ui.name_edit {
                        edit.preedit.clear();
                    }
                    self.ui.font_preedit.clear();
                }
                winit::event::Ime::Preedit(text, _) => {
                    self.ime.1 = !text.is_empty();
                    if let Some(edit) = &mut self.ui.name_edit {
                        edit.preedit = text;
                    } else if self.ui.panel == rpv::ui::Panel::Settings
                        && self.ui.looks == rpv::ui::LooksPage::Fonts
                    {
                        self.ui.font_preedit = text;
                    }
                }
                winit::event::Ime::Commit(text) => {
                    self.ime.1 = false;
                    if let Some(edit) = &mut self.ui.name_edit {
                        edit.preedit.clear();
                        edit.insert(&text);
                    } else if self.ui.panel == rpv::ui::Panel::Settings
                        && self.ui.looks == rpv::ui::LooksPage::Fonts
                    {
                        self.ui.font_preedit.clear();
                        let typed: String = text.chars().filter(|c| !c.is_control()).collect();
                        if !typed.is_empty() {
                            self.ui.font_query.push_str(&typed);
                            self.ui.font_scroll = 0.0;
                        }
                    }
                }
            },
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && self.ui.panel == rpv::ui::Panel::Settings
                    && self.ui.looks == rpv::ui::LooksPage::Fonts =>
            {
                self.font_key(&event);
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Released
                    && matches!(event.logical_key.as_ref(), Key::Character(c) if c.eq_ignore_ascii_case("b")) =>
            {
                if let Some(prev) = self.ab_before_hold.take()
                    && let Some(gpu) = &mut self.gpu
                {
                    gpu.set_ab_mode(prev);
                    self.woken = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if self.home.is_some() {
                    if let Some(action) = home_key_action_with(
                        event.logical_key.as_ref(),
                        self.modifiers,
                        self.ui.panel,
                    ) {
                        self.key(el, action);
                    }
                } else if !self.session.audio_only
                    && !self.modifiers.control_key()
                    && !self.modifiers.shift_key()
                    && !self.modifiers.alt_key()
                    && !self.modifiers.super_key()
                    && matches!(event.logical_key.as_ref(), Key::Character(c) if c.eq_ignore_ascii_case("b"))
                {
                    if !event.repeat
                        && self.ab_before_hold.is_none()
                        && let Some(gpu) = &mut self.gpu
                    {
                        self.ab_before_hold = Some(gpu.ab_mode());
                        gpu.set_ab_mode(gpu::AbMode::HoldOriginal);
                        self.woken = true;
                    }
                } else if let Some(action) = key_action_with(
                    event.logical_key.as_ref(),
                    self.modifiers,
                    self.ui.panel,
                    self.ui.next.is_some(),
                ) {
                    self.key(el, action);
                }
            }
            WindowEvent::RedrawRequested => {
                if !std::mem::take(&mut self.asked_redraw)
                    && let Some(gpu) = &mut self.gpu
                {
                    gpu.expose();
                }
                self.frame(el)
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if !occluded && let Some(gpu) = &mut self.gpu {
                    gpu.expose();
                }
            }
            #[cfg(windows)]
            WindowEvent::Resized(size) => {
                log_window_geometry(self.window.as_ref(), "resized", None, Some(size))
            }
            WindowEvent::ScaleFactorChanged {
                #[cfg(windows)]
                scale_factor,
                ..
            } => {
                #[cfg(windows)]
                log_window_geometry(
                    self.window.as_ref(),
                    "scale changed",
                    Some(scale_factor),
                    None,
                );
                if let Some(gpu) = &mut self.gpu {
                    gpu.expose();
                }
                self.check_monitor_change();
            }
            WindowEvent::HoveredFile(path) => {
                let hovered = self.hovered.get_or_insert_default();
                hovered.push(path);
                self.hover_scan_gen = self.hover_scan_gen.wrapping_add(1);
                let scan_gen = self.hover_scan_gen;
                if hovered.iter().any(|p| p.is_dir()) {
                    let paths = hovered.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    let _ = std::thread::Builder::new()
                        .name("rpv-hover-scan".into())
                        .spawn(move || {
                            let _ = tx.send((scan_gen, rpv::controls::dropped_any(&paths)));
                        });
                    self.hover_scan = Some((scan_gen, rx));
                } else {
                    self.hover_scan = None;
                    match rpv::controls::dropped_any(hovered) {
                        Some(file) => self.drag_over(Some(&file)),
                        None => self.dragging = None,
                    }
                }
            }
            WindowEvent::HoveredFileCancelled => {
                self.hover_scan_gen = self.hover_scan_gen.wrapping_add(1);
                self.hover_scan = None;
                self.hovered = None;
                self.dragging = None;
            }
            // The first drop takes the files named over the window; if the platform skipped
            // `HoveredFile` (Wayland/Windows direct drop), still open the dropped path directly.
            WindowEvent::DroppedFile(path) => {
                self.hover_scan_gen = self.hover_scan_gen.wrapping_add(1);
                self.hover_scan = None;
                let mut files = self.hovered.take().unwrap_or_default();
                if !files.contains(&path) {
                    files.push(path);
                }
                let non_subs: Vec<_> = files
                    .iter()
                    .filter(|p| !rpv::subtitle::is_subtitle_path(p))
                    .cloned()
                    .collect();
                if non_subs.len() > 1 {
                    let q = rpv::playlist::Queue::from_inputs(&non_subs);
                    if let Some(first) = q.current().map(std::path::Path::to_path_buf) {
                        self.dragging = None;
                        self.queue = q;
                        self.play_chosen_keep_queue(first);
                        return;
                    }
                }
                self.drop_file(rpv::controls::dropped_any(&files));
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now_wait = Instant::now();
        if self.bg_click.poll_pending_pause(now_wait) {
            self.toggle_pause();
            self.woken = true;
        }
        if let Some(target) = self.session.seek_drag.poll_flush(now_wait) {
            self.seek_to(el, target);
            self.woken = true;
        }
        if self.volume_save_due.is_some_and(|due| now_wait >= due) {
            self.flush_volume_save();
        }
        if self.sub_save_due.is_some_and(|due| now_wait >= due) {
            self.flush_sub_save();
        }
        if self.geometry_save_due.is_some_and(|due| now_wait >= due) {
            #[cfg(windows)]
            if window_placement::dragging() {
                self.geometry_save_due = Some(now_wait + Duration::from_millis(500));
            } else {
                if let Some(w) = &self.window
                    && !self.is_minimized()
                    && !self.is_maximized()
                    && w.fullscreen().is_none()
                {
                    window_placement::recover(w);
                }
                self.flush_geometry_save();
            }
            #[cfg(not(windows))]
            self.flush_geometry_save();
        }
        if let Some((with_subtitles, _)) = self.screenshot_due {
            self.take_screenshot(with_subtitles);
        }
        if let Some(rx) = &self.screenshot_rx {
            match rx.try_recv() {
                Ok(Ok(name)) => {
                    self.session.screenshot_name = Some(name);
                    self.screenshot_rx = None;
                    self.ui.notify(rpv::ui::Notice::Screenshot, now_wait);
                    self.woken = true;
                }
                Ok(Err(e)) => {
                    eprintln!("rpv: captura falhou: {e}");
                    self.screenshot_rx = None;
                    self.ui.notify(rpv::ui::Notice::NotApplied, now_wait);
                    self.woken = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.screenshot_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        self.poll_pending_open(el);
        self.checkpoint_position();
        self.sync_keep_awake();
        self.sync_media_control(now_wait);
        self.sync_ime();
        self.picked_file();
        if let Some(rx) = &self.font_scan {
            match rx.try_recv() {
                Ok(families) => {
                    self.font_families = Some(families);
                    self.font_scan = None;
                    self.woken = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.font_scan = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((expected, rx)) = &self.hover_scan {
            match rx.try_recv() {
                Ok((scan_gen, found)) => {
                    let keep = scan_gen == *expected && scan_gen == self.hover_scan_gen;
                    self.hover_scan = None;
                    if keep {
                        match found {
                            Some(file) => self.drag_over(Some(&file)),
                            None => self.dragging = None,
                        }
                        self.woken = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.hover_scan = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        for drag in self.drops.as_mut().map_or(Vec::new(), |d| d.poll()) {
            match drag {
                rpv::dnd::Drag::Over(file) => self.drag_over(file.as_deref()),
                rpv::dnd::Drag::Left => self.dragging = None,
                rpv::dnd::Drag::Dropped(file) => self.drop_file(file),
            }
            self.woken = true;
        }
        for ev in self.updater.poll() {
            match ev {
                rpv::update::Event::StatusChanged(status) => {
                    match status {
                        rpv::update::Status::Available(_) => {
                            self.ui.show_update_toast(Instant::now());
                        }
                        rpv::update::Status::Failed(_) => {
                            self.ui.update_dismissed = false;
                            self.ui.show_update_toast(Instant::now());
                        }
                        _ => {}
                    }
                    self.woken = true;
                }
                rpv::update::Event::ReadyToRelaunch(path) => {
                    self.relaunch_on_exit = Some(path);
                    self.exit_requested_at.get_or_insert_with(Instant::now);
                    el.exit();
                    return;
                }
                rpv::update::Event::ReadyToExit => {
                    self.exit_requested_at.get_or_insert_with(Instant::now);
                    el.exit();
                    return;
                }
            }
        }
        // An active seek with a picture on screen draws preview/landed frames immediately; initial
        // background open/restore polls at 16 ms via `still_until` without busy-spinning.
        let gpu_still = self.gpu.as_ref().is_some_and(|g| g.still);
        let active_seek = self
            .playback
            .as_ref()
            .is_some_and(|p| p.seeking().is_some() && p.current.is_some());
        let woken = std::mem::take(&mut self.woken) || (active_seek && !gpu_still);
        let now = Instant::now();
        let loading_media = self.pending_open.is_some()
            || self.playback.as_ref().is_some_and(|p| {
                p.seeking().is_some()
                    || p.subtitle_switching()
                    || (p.current.is_none() && p.video_index != u32::MAX)
            });
        // Even an expired notice needs a redraw to remove it from a paused, unfocused window.
        let retrying_fallback = self.session.audio_fallback_pending
            && self.home.is_none()
            && self.fit_screen.is_none()
            && self
                .gpu
                .as_ref()
                .is_some_and(|g| g.still && !g.holds_presented_picture());
        let pending_work = loading_media
            || self.home.as_ref().is_some_and(Home::is_pruning)
            || self.osd_anim.is_animating()
            || self.session.seek_drag.pending_s.is_some()
            || self.screenshot_rx.is_some()
            || self.arrow_seek.is_some_and(|seek| seek.landed)
            || retrying_fallback
            || self.ui.notice.is_some()
            || self.ui.next.is_some()
            || (self.playback.is_some() && !self.subtitle_ready)
            || self.gpu.as_ref().is_some_and(|g| !g.neural_idle())
            || self.hover_scan.is_some()
            || self.font_scan.is_some()
            || self.picker.is_some()
            || self.bg_click.pending_pause.is_some()
            || (!self.ui.update_dismissed && self.ui.update_toast_until.is_some_and(|t| now < t));
        if should_sleep_idle(
            self.is_minimized(),
            self.occluded,
            self.paused,
            self.focused,
            self.home.is_some(),
            gpu_still,
            pending_work,
            woken,
        ) {
            let until = [
                idle_wait_until(now, self.bg_click.pending_pause, self.updater.is_busy()),
                self.volume_save_due,
                self.geometry_save_due,
            ]
            .into_iter()
            .flatten()
            .min();
            match until {
                Some(until) => el.set_control_flow(ControlFlow::WaitUntil(until)),
                None => el.set_control_flow(ControlFlow::Wait),
            }
            return;
        }
        if let Some(w) = &self.window {
            match rpv::pacing::still_wait(self.still_until, woken, now) {
                Some(until) => {
                    let until = clamp_wait_until(
                        until,
                        now,
                        self.bg_click.pending_pause,
                        self.updater.is_busy(),
                    );
                    let until = [Some(until), self.volume_save_due, self.geometry_save_due]
                        .into_iter()
                        .flatten()
                        .min()
                        .unwrap();
                    el.set_control_flow(ControlFlow::WaitUntil(until));
                }
                None => {
                    el.set_control_flow(ControlFlow::Wait);
                    self.asked_redraw = true;
                    w.request_redraw();
                }
            }
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.flush_volume_save();
        self.flush_sub_save();
        self.flush_geometry_save();
        self.thumbnail_save.join();
        if rpv::crash_win32::should_clear_startup_sentinel_on_exit(
            self.startup_gpu_error,
            self.opts.automated(),
        ) {
            rpv::crash_win32::clear_startup_sentinel();
        }
        self.keep_awake.set(rpv::keep_awake::KeepAwakeLevel::None);
        self.media_control = None;
        self.ipc_server = None;
        // The listener shares winit's display, which closes with the event loop.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        {
            self.content_type = None;
            self.drops = None;
        }
    }
}

fn print_help() {
    println!(
        "rpv {} - local Vulkan 1.3 video player

Usage:
  rpv [OPTIONS] [FILE...]

Options:
  -h, --help                Show this help and exit
  -V, --version             Show version and exit
      --gpu <INDEX|NAME>    Select Vulkan GPU by index or substring (or RPV_GPU)
      --fullscreen          Start in fullscreen
      --new-window          Open a separate window instead of reusing the running instance
      --hwdec <auto|no>     Hardware decoding mode
      --image-quality       Enable image restoration pipeline
      --image-neural <off|auto|anime|film>
      --interp <off|steady|camera|all>
      --pacing <auto|nearest|exact>
      --cadence-dedup <auto|off>
      --steady-oversample <auto|off>
      --deinterlace <auto|off>
      --hdr                 Enable HDR test/pipeline mode
      --hdr-output <auto|off>
      --measure-peak <auto|off>
      --ui-lang <pt|en|zh|ja>
      --monitor <NAME>      Target monitor output
      --duration <SECS>     Stop after SECS seconds
      --log-timing <PATH>   Write frame timing CSV
      --dump-frame <PATH>   Dump frame image
      --test-pattern        Render test pattern",
        rpv::update::current_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
    );
}

#[cfg(windows)]
fn attach_parent_console_for_cli() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
        fn GetStdHandle(id: u32) -> *mut std::ffi::c_void;
    }
    let has_cli_flag = std::env::args()
        .skip(1)
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"));
    if !has_cli_flag {
        return;
    }
    // SAFETY: attaching to the launching console only when stdout/stderr are unset.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let err = GetStdHandle(STD_ERROR_HANDLE);
        if (out.is_null() || out as isize == -1) && (err.is_null() || err as isize == -1) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(windows)]
fn show_startup_error_box(msg: &str) {
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_OK: u32 = 0x0000_0000;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> i32;
    }
    let caption: Vec<u16> = "rpv\0".encode_utf16().collect();
    let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated UTF-16 buffers outlive the modal MessageBoxW call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Without a console (opened from Explorer, a shortcut or "Open with") the player's messages go to
/// `%LOCALAPPDATA%\rpv\log.txt`, the file testers send back; the previous one becomes
/// `log-anterior.txt`.
#[cfg(windows)]
fn log_without_console() {
    use std::os::windows::io::IntoRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(id: u32) -> *mut std::ffi::c_void;
        fn SetStdHandle(id: u32, handle: *mut std::ffi::c_void) -> i32;
    }
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    // SAFETY: plain Win32 calls on this process's standard handles; the file's handle is handed
    // over for the life of the process, so it is never closed under the standard streams.
    unsafe {
        let current = GetStdHandle(STD_ERROR_HANDLE);
        if !current.is_null() && current as isize != -1 {
            return;
        }
        let Some(dir) =
            std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("rpv"))
        else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        rpv::crash_win32::preserve_crash_log(&dir);
        // The previous session's log stays beside it: a tester often reopens before sending it.
        let _ = std::fs::rename(dir.join("log.txt"), dir.join("log-anterior.txt"));
        let Ok(file) = File::create(dir.join("log.txt")) else {
            return;
        };
        let handle = file.into_raw_handle();
        SetStdHandle(STD_ERROR_HANDLE, handle);
        SetStdHandle(STD_OUTPUT_HANDLE, handle);
    }
}

/// One line per window resize or scale change, so a tester's `log.txt` shows how the window moved
/// between monitors. A drag sends a resize per mouse move, so resize lines stop after 500 per
/// session; scale changes are always written.
#[cfg(windows)]
fn log_window_geometry(
    window: Option<&Window>,
    event: &str,
    scale: Option<f64>,
    event_size: Option<winit::dpi::PhysicalSize<u32>>,
) {
    use std::sync::atomic::{AtomicU32, Ordering};
    const RESIZE_LINES_MAX: u32 = 500;
    static RESIZE_LINES: AtomicU32 = AtomicU32::new(0);
    let Some(w) = window else {
        return;
    };
    let resize_line = scale
        .is_none()
        .then(|| RESIZE_LINES.fetch_add(1, Ordering::Relaxed) + 1);
    if resize_line.is_some_and(|n| n > RESIZE_LINES_MAX) {
        return;
    }
    let size = w.inner_size();
    let pos = w
        .outer_position()
        .map_or_else(|_| "unknown".to_owned(), |p| format!("{},{}", p.x, p.y));
    let event_tag =
        event_size.map_or_else(String::new, |s| format!(" event={}x{}", s.width, s.height));
    eprintln!(
        "rpv: window {event}: scale={:.3}{event_tag} inner={}x{} outer_pos={pos}",
        scale.unwrap_or_else(|| w.scale_factor()),
        size.width,
        size.height
    );
    if resize_line == Some(RESIZE_LINES_MAX) {
        eprintln!("rpv: window: resize lines stop here ({RESIZE_LINES_MAX} per session)");
    }
}

fn main() -> ExitCode {
    let opened_at = std::env::var_os("RPV_TRACE_OPEN").map(|_| Instant::now());
    #[cfg(windows)]
    {
        attach_parent_console_for_cli();
        log_without_console();
        rpv::crash_win32::install();
    }
    #[cfg(unix)]
    rpv::crash_win32::install();
    // A decoded picture stays resident in the heap of the thread that allocated it after another
    // thread frees it; mapped on its own it goes back to the system, and with few heaps the rest is
    // reused.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt takes plain integers, and no other thread exists yet.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20);
        libc::mallopt(libc::M_ARENA_MAX, 4);
    }
    let mut opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::from(2);
        }
    };
    if opts.help {
        print_help();
        return ExitCode::SUCCESS;
    }
    if opts.version {
        let ver =
            rpv::update::current_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        println!("rpv {ver}");
        return ExitCode::SUCCESS;
    }
    let mut raw_inputs = Vec::new();
    if let Some(f) = opts.file.clone() {
        raw_inputs.push(f);
    }
    raw_inputs.extend(opts.extra_files.iter().cloned());
    let resolved_inputs: Vec<_> = raw_inputs.iter().map(|p| resolve_cli_path(p)).collect();
    let ipc_enabled =
        !opts.automated() && !opts.new_window && std::env::var_os("RPV_NO_IPC").is_none();
    if ipc_enabled {
        let cmd = if resolved_inputs.is_empty() {
            rpv::ipc::IpcCommand::Focus
        } else {
            rpv::ipc::IpcCommand::OpenReplace(resolved_inputs.clone())
        };
        if rpv::ipc::try_send_to_existing(&cmd) {
            return ExitCode::SUCCESS;
        }
    }
    let initial_queue = if resolved_inputs.len() > 1
        || resolved_inputs
            .iter()
            .any(|p| rpv::playlist::is_playlist_path(p) || p.is_dir())
    {
        let q = rpv::playlist::Queue::from_inputs(&resolved_inputs);
        if q.is_empty() {
            eprintln!("rpv: no playable media found in input");
            return ExitCode::FAILURE;
        }
        opts.file = q.current().map(std::path::Path::to_path_buf);
        q
    } else {
        rpv::playlist::Queue::default()
    };
    if opts.automated()
        && let Some(path) = &opts.file
    {
        match path.canonicalize() {
            Ok(path) => opts.file = Some(path),
            Err(e) => {
                eprintln!("rpv: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    // Without a file the player opens on the start screen, over the newest unfinished file.
    // Interactive startup skips `stat()` on media drives here so a sleeping/busy HDD never
    // delays creating the window.
    let home = (opts.file.is_none() && !opts.test_pattern).then(|| {
        let state = rpv::controls::state_path();
        let recents = if opts.automated() {
            rpv::controls::recent(&state, 3)
        } else {
            rpv::controls::recent_unchecked(&state, 3)
        };
        Home::new(recents.unwrap_or_else(|e| {
            eprintln!("rpv: arquivos recentes: {e}");
            Vec::new()
        }))
    });
    if let Some(newest) = home.as_ref().and_then(Home::first_position) {
        opts.file = Some(newest.path);
    }
    let settings_path = rpv::settings::path();
    let settings = run_settings(
        rpv::settings::Settings::load_with_base(
            rpv::settings::packaged_path().as_deref(),
            &settings_path,
        )
        .unwrap_or_else(|e| {
            eprintln!("rpv: {}: {e}", settings_path.display());
            Default::default()
        }),
        &opts,
    );
    let series_rules = if opts.automated() {
        String::new()
    } else {
        std::fs::read_to_string(settings_path.with_file_name("series.conf")).unwrap_or_default()
    };
    let profiles = (opts.fits_card() && rpv::fit::may_fit(&settings_path))
        .then(|| rpv::fit::Profiles::load(&settings_path, &settings));
    // An absolute trace path opts into timing the real profile without
    // --log-timing's automation settings. Never truncate an existing file.
    let trace = std::env::var_os("RPV_TRACE_OPEN")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.extension().is_some_and(|e| e == "csv"));
    let log_file = opts
        .log_timing
        .as_deref()
        .map(File::create)
        .or_else(|| trace.as_deref().map(File::create_new));
    let log = match log_file.transpose() {
        Ok(f) => f.map(BufWriter::new),
        Err(e) => {
            eprintln!("rpv: criando o log de tempo: {e}");
            return ExitCode::from(2);
        }
    };
    let mut playback = if opts.automated() {
        match opts
            .file
            .as_deref()
            .map(|path| rpv::playback::Playback::open_with(path, &settings.preferences()))
            .transpose()
        {
            Ok(p) => p,
            Err(e) if home.is_some() => {
                eprintln!("rpv: fundo da tela inicial: {e}");
                opts.file = None;
                None
            }
            Err(e) => {
                eprintln!("rpv: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let interp_mode = settings.interp;
    #[cfg(unix)]
    let start_hdr_observer = settings.hdr_output;
    rpv::motion_path::set_lock(settings.still_lock);
    let initial_attachments = playback
        .as_ref()
        .map_or_else(std::sync::Arc::default, |p| p.demux.shared_attachments());
    let initial_volume = ((settings.volume as f32) / 100.0).clamp(0.0, rpv::audio::MAX_VOLUME);
    if let Some(p) = &mut playback {
        p.audio.set_volume(initial_volume);
        p.audio.set_night_mode(settings.night_mode);
    }
    let initial_session = rpv::session::PlaybackSession {
        audio_only: playback.as_ref().is_some_and(|p| p.is_audio_only()),
        cover_picture: playback.as_ref().and_then(|p| p.cover_picture()),
        ..Default::default()
    };
    let mut app = App {
        text_renderer: rpv::overlay::OverlayThread::new_shared(
            initial_attachments.clone(),
            opts.text_font.as_deref(),
        ),
        subtitle_worker: Default::default(),
        subtitle_scene: None,
        subtitle_scene_id: 0,
        subtitle_source: None,
        subtitle_source_gen: 0,
        main_style: Default::default(),
        secondary_subtitle_source: None,
        secondary_subtitle_source_gen: 0,
        secondary_main_style: Default::default(),
        subtitle_revision: None,
        subtitle_attachments: initial_attachments,
        subtitle_ready: false,
        overlay: None,
        overlay_key: rpv::overlay::OverlayKey::Empty,
        ui_fonts: None,
        ui_lang: opts
            .ui_lang
            .or(settings.ui_lang)
            .unwrap_or_else(rpv::ui::UiLang::from_env),
        ui: Default::default(),
        hits: Vec::new(),
        ui_file: None,
        info_panel: None,
        wheel_pixels: 0.0,
        rate: Default::default(),
        last_picture: None,
        settings,
        series_content: opts
            .file
            .as_deref()
            .and_then(|p| rpv::neural::series_content(&series_rules, p)),
        series_sub_style_ass: opts
            .file
            .as_deref()
            .and_then(|p| rpv::neural::series_sub_style_ass(&series_rules, p)),
        sub_save_due: None,
        home_preview_rev: None,
        series_rules,
        settings_path,
        sub_styles: rpv::sub_style::load(&rpv::sub_style::path()).unwrap_or_else(|e| {
            eprintln!("rpv: {}: {e}", rpv::sub_style::path().display());
            Vec::new()
        }),
        font_families: None,
        font_scan: None,
        hover_scan: None,
        hover_scan_gen: 0,
        ime: (false, false),
        modifiers: Default::default(),
        font_drag: None,
        volume_drag: None,
        session: initial_session,
        osd_anim: rpv::session::OsdAnim::new(),
        on_top: false,
        ab_before_hold: None,
        volume_save_due: None,
        geometry_save_due: None,
        screenshot_due: None,
        screenshot_rx: None,
        cursor_icon: CursorIcon::Default,
        bg_click: Default::default(),
        level: Some((initial_volume, false)),
        home,
        black: None,
        picker: None,
        #[cfg(all(unix, not(target_vendor = "apple")))]
        drops: None,
        #[cfg(all(unix, not(target_vendor = "apple")))]
        content_type: None,
        dragging: None,
        hovered: None,
        paused: false,
        preroll: playback.is_some(),
        seek_resume_pending: false,
        fit_return_generation: None,
        preroll_start_id: 1,
        preroll_since: None,
        settle_until: None,
        vrr_seen: Default::default(),
        selection_clock: Default::default(),
        display_sync: Default::default(),
        display_sync_logged: None,
        even_pts: Default::default(),
        live_step: Default::default(),
        last_live_step_id: None,
        steady_oversample_seen: false,
        pace: Default::default(),
        pace_exact: false,
        pace_screen: None,
        frame_step_ns: None,
        pace_caps: None,
        current_monitor: None,
        last_caps_vrr: false,
        interp: rpv::interp::Interp::new(interp_mode),
        comb_tracker: rpv::deinterlace::CombTracker::new(),
        deint_second_field: false,
        deint_was_bob: false,
        deint_last_frame_id: None,
        deint_gpu_probe_seq: 0,
        deint_env_override: rpv::deinterlace::BobPolicy::env_override(),
        #[cfg(unix)]
        vrr_watch: rpv::hypr_vrr::VrrWatch::start(),
        stats: Default::default(),
        stats_said: None,
        interp_profile: std::env::var_os("RPV_INTERP_PROFILE").and_then(|path| {
            use std::io::Write;
            let mut f = std::io::BufWriter::new(std::fs::File::create(path).ok()?);
            writeln!(f, "seq,kind,alpha_q12,shift_x,shift_y,cpu_ns,taps").ok()?;
            Some(f)
        }),
        playback,
        pending_open: None,
        open_gen: 0,
        prefetched_file_meta: None,
        #[cfg(unix)]
        hdr_observer: start_hdr_observer.then(rpv::hdr_wayland::Observer::start),
        #[cfg(windows)]
        hdr_win32: rpv::hdr_win32::Observer::default(),
        fit: None,
        profiles,
        fit_screen: None,
        opts,
        window: None,
        gpu: None,
        log,
        started: None,
        bar_x: 0,
        error: None,
        still_until: None,
        focused: true,
        occluded: false,
        paused_clock: None,
        woken: false,
        asked_redraw: false,
        proof_dump: ProofDump::from_env(),
        steady_dump: SteadyDump::from_env(),
        updater: rpv::update::Updater::new(),
        relaunch_on_exit: None,
        keep_awake: Default::default(),
        queue: initial_queue,
        ipc_server: None,
        media_control: None,
        last_media_snapshot: None,
        last_media_sync: Instant::now(),
        event_proxy: None,
        startup_frames: 0,
        startup_gpu_error: false,
        startup_crash_escalation: None,
        thumbnail_save: ThumbnailWorker::default(),
        exit_requested_at: None,
        checkpoint: Checkpoint::default(),
        opened_at,
        stable_seek_us: None,
        arrow_seek: None,
    };
    rpv::crash_win32::set_sentinel_tracking(!app.opts.automated());
    if !app.opts.automated() {
        rpv::update::cleanup_stale_temp();
        app.updater.maybe_check_background(app.settings.auto_update);
    }
    if let Some(log) = app.log.as_mut()
        && let Err(e) = writeln!(log, "{}", timing::HEADER)
    {
        eprintln!("rpv: gravando o log de tempo: {e}");
        return ExitCode::from(2);
    }
    if !app.opts.automated()
        && app.playback.is_none()
        && let Some(path) = app.opts.file.clone()
    {
        let start = match app.home.as_ref().and_then(Home::first_position) {
            Some(position) => Start::At {
                position,
                paused: true,
                subtitles: false,
                sidecar: None,
            },
            None => Start::Saved,
        };
        let exit_on_error = app.home.is_none();
        app.spawn_open(path, start, None, exit_on_error);
    }
    let event_loop = match EventLoop::<AppEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy = event_loop.create_proxy();
    if ipc_enabled {
        let ipc_proxy = proxy.clone();
        app.ipc_server = rpv::ipc::IpcServer::bind(move |cmd| {
            let _ = ipc_proxy.send_event(AppEvent::Ipc(cmd));
        })
        .ok();
    }
    app.event_proxy = Some(proxy);
    let result = event_loop.run_app(&mut app).map_err(|e| e.to_string());
    app.updater.cancel();
    // The start screen's picture was not watched: its place stays as it was.
    if app.opts.ui_test.is_none() && app.home.is_none() {
        app.save_position();
    }
    // Wait for any thumbnail worker spawned by `save_position` so fast exit never leaves `.tmp`.
    app.thumbnail_save.join();
    if app.opts.log_timing.is_some() {
        eprintln!(
            "rpv: selection_reanchors={} pace_reanchors={} pace_late={}",
            app.selection_clock.reanchors(),
            app.pace.reanchors(),
            app.pace.late()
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
        if app.opts.log_timing.is_some() {
            let (done, late) = gpu.neural_counts();
            eprintln!("rpv: neural frames_done={done} nn_late={late}");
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
    app.pending_open = None;
    app.playback = None;
    app.interp.signal_stop();
    if let Some(gpu) = &app.gpu {
        gpu.signal_stop();
    }
    let exit_started = Instant::now();
    // The sound fades out instead of being cut when the process ends.
    rpv::audio::wait_for_stopped_outputs();
    let flushed = app.log.as_mut().map_or(Ok(()), |l| l.flush());
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let exit_budget = Duration::from_millis(80);
    while (app.interp.building()
        || app
            .gpu
            .as_ref()
            .is_some_and(gpu::Gpu::has_compiling_workers))
        && exit_started.elapsed() < exit_budget
    {
        std::thread::sleep(Duration::from_millis(2));
    }
    let workers_stuck = app.interp.building()
        || app
            .gpu
            .as_ref()
            .is_some_and(gpu::Gpu::has_compiling_workers);
    let has_error = result.is_err() || app.error.is_some() || flushed.is_err();
    let fast_exit = should_fast_exit(workers_stuck, app.relaunch_on_exit.is_some(), has_error);
    let log_exit_ms = std::env::var_os("RPV_LOG_EXIT_MS").is_some();
    let exit_origin = app.exit_requested_at.unwrap_or(exit_started);
    if fast_exit {
        let cache_saved = app
            .gpu
            .as_ref()
            .is_some_and(gpu::Gpu::try_save_pipeline_cache);
        if log_exit_ms {
            eprintln!(
                "rpv: exit_ms={:.2} workers_stuck={workers_stuck} fast_exit=true cache_saved={cache_saved}",
                exit_origin.elapsed().as_secs_f64() * 1e3
            );
        }
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let _ = std::io::Write::flush(&mut std::io::stderr());
        fast_exit_process(0);
    }
    app.interp.release();
    app.gpu = None; // drain the GPU before the window goes away
    if log_exit_ms {
        eprintln!(
            "rpv: exit_ms={:.2} workers_stuck={workers_stuck} fast_exit=false",
            exit_origin.elapsed().as_secs_f64() * 1e3
        );
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    if let Some(path) = app.relaunch_on_exit.take()
        && let Err(e) = rpv::update::relaunch_appimage(&path)
    {
        eprintln!("rpv: update relaunch: {e}");
    }
    match (result, app.error, flushed) {
        (Err(e), _, _) | (_, Some(e), _) => {
            eprintln!("rpv: {e}");
            #[cfg(windows)]
            if app.gpu.is_none() && !app.opts.automated() {
                show_startup_error_box(&e);
            }
            ExitCode::FAILURE
        }
        (_, _, Err(e)) => {
            eprintln!("rpv: gravando o log de tempo: {e}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}

fn should_fast_exit(workers_stuck: bool, has_relaunch: bool, has_error: bool) -> bool {
    workers_stuck && !has_relaunch && !has_error
}

fn fast_exit_process(code: i32) -> ! {
    #[cfg(unix)]
    unsafe {
        libc::_exit(code);
    }
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn TerminateProcess(handle: isize, exit_code: u32) -> i32;
        }
        TerminateProcess(GetCurrentProcess(), code as u32);
        std::process::exit(code);
    }
}

#[cfg(test)]
mod fast_exit_tests {
    use super::should_fast_exit;

    #[test]
    fn fast_exit_only_triggers_when_workers_stuck_without_relaunch_or_error() {
        assert!(should_fast_exit(true, false, false));
        assert!(!should_fast_exit(false, false, false));
        assert!(!should_fast_exit(true, true, false));
        assert!(!should_fast_exit(true, false, true));
        assert!(!should_fast_exit(true, true, true));
    }
}

#[cfg(test)]
mod notice_flow_tests {
    use super::*;
    use rpv::ui::Notice;

    #[test]
    fn a_preview_keeps_the_previous_stable_picture_for_the_next_arrow() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/start-offset/sync-10.mkv");
        let mut media = rpv::playback::Playback::open(&path).unwrap();
        assert_ne!(media.video_index, u32::MAX);
        media.audio.pause(true);
        media.start_buffering().unwrap();
        let stable = stable_seek_position(&media, Some(2_000_000));

        media.seek_async(4.0).unwrap();
        let after_preview = stable_seek_position(&media, Some(3_500_000)).or(stable);
        assert_eq!(
            ArrowSeek::origin(None, media.command_generation(), after_preview),
            stable
        );
        assert_eq!(stable, Some(2_000_000));
    }

    #[test]
    fn audio_arrow_lands_on_the_clock_even_without_a_new_cover_present() {
        use rpv::playback::Jump;

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpv-vorbis/tests/data/six.ogg");
        let mut media = rpv::playback::Playback::open(&path).unwrap();
        assert_eq!(media.video_index, u32::MAX);
        media.audio.pause(true);
        media.audio.reset(0.15);
        media.advance(0.15).unwrap();
        assert_eq!(media.current.as_ref().unwrap().pts(), 0);
        media.start_buffering().unwrap();

        let from = stable_seek_position(&media, None);
        assert_eq!(from, Some(150_000));
        media.seek_async(2.15).unwrap();
        let pending = ArrowSeek {
            generation: media.command_generation(),
            from_us: from.unwrap(),
            landed: false,
        };

        // A repeated arrow uses the queued target for movement and keeps the original origin.
        let next = media.seeking().unwrap() + 5.0;
        let from_us = ArrowSeek::origin(
            Some(pending),
            media.command_generation(),
            stable_seek_position(&media, None),
        )
        .unwrap();
        media.seek_async(next).unwrap();
        let arrow = ArrowSeek {
            generation: media.command_generation(),
            from_us,
            landed: false,
        };
        let wait_for_landing = |media: &mut rpv::playback::Playback, at: f64, arrow: ArrowSeek| {
            let limit = Instant::now() + Duration::from_secs(3);
            loop {
                media.advance(at).unwrap();
                let jump = media.take_jump();
                if jump == Some(Jump::Landed) {
                    assert!(
                        arrow
                            .observe(media.command_generation(), jump)
                            .unwrap()
                            .landed
                    );
                    break;
                }
                assert!(Instant::now() < limit, "audio worker did not land");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(media.current.as_ref().unwrap().pts(), 0);
        };
        wait_for_landing(&mut media, next, arrow);
        let landed = stable_seek_position(&media, None).unwrap();
        let duration_us = (media.duration().unwrap().as_secs_f64() * 1e6).round() as i64;
        assert_eq!(landed, duration_us);
        assert_eq!(arrow.landed_delta(landed), 6);

        media.seek(0.6).unwrap();
        let from_us = stable_seek_position(&media, None).unwrap();
        media.seek_async(-4.4).unwrap();
        let arrow = ArrowSeek {
            generation: media.command_generation(),
            from_us,
            landed: false,
        };
        wait_for_landing(&mut media, 0.0, arrow);
        let landed = stable_seek_position(&media, None).unwrap();
        assert_eq!(landed, 0);
        assert_eq!(arrow.landed_delta(landed), -1);
    }

    #[test]
    fn arrow_notice_uses_the_displayed_landing_in_both_directions() {
        let arrow = |from_us| ArrowSeek {
            generation: 1,
            from_us,
            landed: true,
        };
        assert_eq!(arrow(8_025_000).landed_delta(16_000_000), 8);
        assert_eq!(arrow(16_002_000).landed_delta(8_000_000), -8);
    }

    #[test]
    fn repeated_arrows_keep_the_origin_but_a_replacement_uses_the_current_picture() {
        let first = ArrowSeek {
            generation: 3,
            from_us: 2_000_000,
            landed: false,
        };
        assert_eq!(
            ArrowSeek::origin(Some(first), 3, Some(8_000_000)),
            Some(2_000_000),
        );
        assert_eq!(
            ArrowSeek::origin(Some(first), 4, Some(8_000_000)),
            Some(8_000_000),
        );
        assert_eq!(ArrowSeek::origin(None, 4, None), None);
    }

    #[test]
    fn only_the_matching_command_can_mark_an_arrow_as_landed() {
        use rpv::playback::Jump;
        let arrow = ArrowSeek {
            generation: 7,
            from_us: 1_000_000,
            landed: false,
        };
        assert!(!arrow.observe(7, Some(Jump::Preview)).unwrap().landed);
        assert!(arrow.observe(8, Some(Jump::Landed)).is_none());
        assert!(arrow.observe(7, Some(Jump::Landed)).unwrap().landed);
    }

    #[test]
    fn changing_audio_preference_only_announces_an_accepted_alternative_after_refusal() {
        let unsupported = || rpv_core::Error::Unsupported("test audio stream".into());
        assert!(!choose_preferred_audio(vec![1], |_| Ok(())).unwrap());
        assert!(!choose_preferred_audio(vec![1], |_| Err(unsupported())).unwrap());
        let mut attempted = Vec::new();
        assert!(
            choose_preferred_audio(vec![1, 2, 3], |index| {
                attempted.push(index);
                if index == 1 {
                    Err(unsupported())
                } else {
                    Ok(())
                }
            })
            .unwrap()
        );
        assert_eq!(attempted, [1, 2]);
    }

    #[test]
    fn audio_fallback_stays_pending_until_the_calibration_and_return_are_over() {
        let start = Instant::now();
        let mut ui = rpv::ui::UiState::default();
        let mut pending = true;
        notify_audio_fallback(&mut pending, &mut ui, Some(2), start, false);
        assert!(pending);
        assert_eq!(ui.notice_at(start), None);

        let returned = start + Duration::from_secs(6);
        notify_audio_fallback(&mut pending, &mut ui, Some(2), returned, true);
        assert!(!pending);
        assert_eq!(ui.notice_at(returned), Some(Notice::AudioFallback));
    }

    #[test]
    fn audio_fallback_waits_for_other_notices_and_is_shown_once_with_a_track() {
        let start = Instant::now();
        let mut ui = rpv::ui::UiState::default();
        let mut pending = true;
        ui.notify(Notice::CannotOpen, start);
        notify_audio_fallback(&mut pending, &mut ui, Some(2), start, true);
        assert!(pending);
        assert_eq!(ui.notice_at(start), Some(Notice::CannotOpen));

        let expired = start + rpv::ui::data::NOTICE;
        notify_audio_fallback(&mut pending, &mut ui, Some(2), expired, true);
        assert!(!pending);
        assert_eq!(ui.notice_at(expired), Some(Notice::AudioFallback));

        let expired = expired + rpv::ui::data::NOTICE;
        notify_audio_fallback(&mut pending, &mut ui, Some(2), expired, true);
        assert_eq!(ui.notice_at(expired), None);

        pending = true;
        notify_audio_fallback(&mut pending, &mut ui, None, expired, true);
        assert!(!pending);
        assert_eq!(ui.notice_at(expired), None);
    }
}

#[cfg(test)]
mod interp_notice_tests {
    use super::interp_notice;
    use rpv::interp::Mode;

    #[test]
    fn a_double_click_needs_the_system_time_and_a_close_second_click() {
        use super::is_double_click;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let i = ms(500);
        assert!(is_double_click(
            (t0, (10.0, 10.0)),
            (t0 + ms(420), (13.0, 12.0)),
            i,
            6.0
        ));
        assert!(!is_double_click(
            (t0, (10.0, 10.0)),
            (t0 + ms(520), (10.0, 10.0)),
            i,
            6.0
        ));
        assert!(!is_double_click(
            (t0, (10.0, 10.0)),
            (t0 + ms(100), (20.0, 10.0)),
            i,
            6.0
        ));
    }

    #[test]
    fn the_notice_names_the_mode_asked_for_or_unavailable() {
        // The asked mode, whatever the engine still runs.
        assert_eq!(interp_notice(Mode::Camera, true, false), Some(Mode::Camera));
        assert_eq!(interp_notice(Mode::Off, true, false), Some(Mode::Off));
        // An engine that failed on this file: unavailable, except "off".
        assert_eq!(interp_notice(Mode::All, true, true), None);
        assert_eq!(interp_notice(Mode::Off, true, true), Some(Mode::Off));
        // Full interpolation still requires the image graph.
        assert_eq!(interp_notice(Mode::All, false, false), None);
    }
}

#[cfg(test)]
mod subtitle_clock_tests {
    use super::*;
    #[test]
    fn guided_chroma_cli_enables_quality_and_is_not_inherited_by_automated_runs() {
        let opts = parse_args_from(["--image-chroma-guided".to_owned()].into_iter()).unwrap();
        let settings = run_settings(Default::default(), &opts);
        assert!(settings.image_chroma_guided && settings.image_quality);
        let file = rpv::settings::Settings::parse("image-chroma-guided=yes\nimage-quality=yes");
        let opts = parse_args_from(["--duration", "1"].map(str::to_owned).into_iter()).unwrap();
        assert!(!run_settings(file.clone(), &opts).image_chroma_guided);
        let opts = parse_args_from(std::iter::empty()).unwrap();
        assert!(run_settings(file.clone(), &opts).image_chroma_guided);
        let opts = parse_args_from(["--image-quality".to_owned()].into_iter()).unwrap();
        assert!(!run_settings(file, &opts).image_chroma_guided);
    }
    #[test]
    fn measured_grain_cli_opts_in_and_automated_quality_does_not_inherit_it() {
        let opts = parse_args_from(["--image-grain".to_owned()].into_iter()).unwrap();
        let settings = run_settings(rpv::settings::Settings::default(), &opts);
        assert!(settings.image_grain && settings.image_quality);
        let file = rpv::settings::Settings::parse("image-grain=yes\nimage-quality=yes");
        let quality = parse_args_from(["--image-quality".to_owned()].into_iter()).unwrap();
        assert!(!run_settings(file, &quality).image_grain);
    }
    #[test]
    fn cleanup_cli_enables_quality_and_is_off_in_automated_runs_without_the_flag() {
        let opts =
            parse_args_from(["--image-clean", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        let s = run_settings(Default::default(), &opts);
        assert!(s.image_quality && s.image_clean && !s.image_deband);
        let file = rpv::settings::Settings::parse("image-clean=yes\nimage-quality=yes");
        let opts =
            parse_args_from(["--duration", "1", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(!run_settings(file.clone(), &opts).image_clean);
        let opts = parse_args_from(["m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(run_settings(file, &opts).image_clean);
    }
    #[test]
    fn cadence_cli_overrides_the_file_and_leaves_the_image_settings_alone() {
        let args = |a: &[&str]| parse_args_from(a.iter().map(|s| s.to_string())).unwrap();
        let s = run_settings(
            Default::default(),
            &args(&["--duration", "1", "--cadence-dedup", "auto", "m.mkv"]),
        );
        assert!(s.cadence_dedup && !s.image_quality);
        let file = rpv::settings::Settings::parse("cadence-dedup=auto");
        assert!(!run_settings(file.clone(), &args(&["--duration", "1", "m.mkv"])).cadence_dedup);
        assert!(run_settings(file.clone(), &args(&["m.mkv"])).cadence_dedup);
        assert!(!run_settings(file, &args(&["--cadence-dedup", "off", "m.mkv"])).cadence_dedup);
        assert!(parse_args_from(["--cadence-dedup", "x"].map(str::to_owned).into_iter()).is_err());
    }
    #[test]
    fn steady_oversample_cli_defaults_auto_and_overrides_file() {
        let args = |a: &[&str]| parse_args_from(a.iter().map(|s| s.to_string())).unwrap();
        assert!(
            run_settings(Default::default(), &args(&["--duration", "1", "m.mkv"]))
                .steady_oversample
        );
        let file = rpv::settings::Settings::parse("steady-oversample=off");
        assert!(!run_settings(file.clone(), &args(&["m.mkv"])).steady_oversample);
        assert!(
            run_settings(
                file.clone(),
                &args(&["--steady-oversample", "auto", "m.mkv"])
            )
            .steady_oversample
        );
        assert!(
            !run_settings(file, &args(&["--steady-oversample", "off", "m.mkv"])).steady_oversample
        );
        assert!(
            parse_args_from(["--steady-oversample", "x"].map(str::to_owned).into_iter()).is_err()
        );
    }
    #[test]
    fn deinterlace_cli_defaults_auto_and_overrides_file() {
        let args = |a: &[&str]| parse_args_from(a.iter().map(|s| s.to_string())).unwrap();
        assert!(run_settings(Default::default(), &args(&["--duration", "1", "m.mkv"])).deinterlace);
        let file = rpv::settings::Settings::parse("deinterlace=off");
        assert!(!run_settings(file.clone(), &args(&["m.mkv"])).deinterlace);
        assert!(run_settings(file.clone(), &args(&["--deinterlace", "auto", "m.mkv"])).deinterlace);
        assert!(
            !run_settings(
                Default::default(),
                &args(&["--deinterlace", "off", "m.mkv"])
            )
            .deinterlace
        );
        assert!(parse_args_from(["--deinterlace", "x"].map(str::to_owned).into_iter()).is_err());
    }
    #[test]
    fn dering_cli_enables_quality_and_is_off_in_automated_runs_without_the_flag() {
        let opts =
            parse_args_from(["--image-dering", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        let s = run_settings(Default::default(), &opts);
        assert!(s.image_quality && s.image_dering && !s.image_clean && !s.image_deband);
        let file = rpv::settings::Settings::parse("image-dering=yes\nimage-quality=yes");
        let opts =
            parse_args_from(["--duration", "1", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(!run_settings(file.clone(), &opts).image_dering);
        let opts = parse_args_from(["m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(run_settings(file, &opts).image_dering);
    }
    #[test]
    fn denoise_cli_enables_quality_and_is_off_in_automated_runs_without_the_flag() {
        let opts =
            parse_args_from(["--image-denoise", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        let s = run_settings(Default::default(), &opts);
        assert!(s.image_quality && s.image_denoise && !s.image_dering && !s.image_deband);
        let file = rpv::settings::Settings::parse("image-denoise=yes\nimage-quality=yes");
        let opts =
            parse_args_from(["--duration", "1", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(!run_settings(file.clone(), &opts).image_denoise);
        let opts = parse_args_from(["m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(run_settings(file, &opts).image_denoise);
    }
    #[test]
    fn grain_guard_cli_enables_quality_and_is_off_in_automated_runs_without_the_flag() {
        let opts = parse_args_from(
            ["--image-grain-guard", "m.mkv"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap();
        let s = run_settings(Default::default(), &opts);
        assert!(s.image_quality && s.image_grain_guard && !s.image_denoise && !s.image_deband);
        let file = rpv::settings::Settings::parse("image-grain-guard=yes\nimage-quality=yes");
        let opts =
            parse_args_from(["--duration", "1", "m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(!run_settings(file.clone(), &opts).image_grain_guard);
        let opts = parse_args_from(["m.mkv"].map(str::to_owned).into_iter()).unwrap();
        assert!(run_settings(file, &opts).image_grain_guard);
    }
    #[test]
    fn without_a_file_the_player_opens_on_the_start_screen_and_its_keys() {
        let opts = parse_args_from(std::iter::empty()).unwrap();
        assert!(opts.file.is_none() && !opts.test_pattern && !opts.fullscreen && !opts.automated());
        let fs_opts = parse_args_from(["--fullscreen"].map(str::to_owned).into_iter()).unwrap();
        assert!(fs_opts.fullscreen && !fs_opts.automated());
        use KeyAction::*;
        let key = |k: Key<&str>| home_key_action(k);
        assert_eq!(key(Key::Named(NamedKey::Enter)), Some(Continue));
        assert_eq!(key(Key::Named(NamedKey::Space)), Some(Continue));
        assert_eq!(key(Key::Named(NamedKey::Escape)), Some(ExitFullscreen));
        assert_eq!(key(Key::Character("q")), Some(Quit));
        assert_eq!(key(Key::Character("f")), Some(Fullscreen));
        // Seeking, volume and tracks wait for a file.
        for other in [
            Key::Named(NamedKey::ArrowRight),
            Key::Character("m"),
            Key::Character("9"),
            Key::Character("j"),
            Key::Named(NamedKey::Tab),
        ] {
            assert_eq!(key(other), None);
        }
        // `o` has one meaning: it pins the controls. `Ctrl+O` opens a file everywhere, over the
        // panel that lists it too.
        assert_eq!(key(Key::Character("o")), None);
        assert_eq!(
            key_action(Key::Character("o"), rpv::ui::Panel::None, false),
            Some(HudPin)
        );
        let ctrl = winit::keyboard::ModifiersState::CONTROL;
        for panel in [rpv::ui::Panel::None, rpv::ui::Panel::Help] {
            let o = || Key::Character("o");
            assert_eq!(home_key_action_with(o(), ctrl, panel), Some(OpenPicker));
            assert_eq!(key_action_with(o(), ctrl, panel, false), Some(OpenPicker));
        }
        // Caps Lock uppercase shortcuts still trigger the same actions.
        assert_eq!(key(Key::Character("Q")), Some(Quit));
        assert_eq!(key(Key::Character("F")), Some(Fullscreen));
        assert_eq!(
            key_action(Key::Character("P"), rpv::ui::Panel::None, false),
            Some(Pause)
        );
        assert_eq!(
            key_action(Key::Character("J"), rpv::ui::Panel::None, false),
            Some(CycleSubtitle)
        );
        assert_eq!(
            key_action(Key::Character("V"), rpv::ui::Panel::None, false),
            Some(ToggleSubtitles)
        );
        assert_eq!(
            key_action(Key::Character("U"), rpv::ui::Panel::None, false),
            Some(ToggleInterp)
        );
        assert_eq!(
            key_action(Key::Character("M"), rpv::ui::Panel::None, false),
            Some(Mute)
        );
        assert_eq!(
            window_title(std::path::Path::new("Bokurano 18 - Realidade.mkv")),
            "Bokurano 18 — Realidade · rpv"
        );
        // Etapa 5.7 ergonomics shortcuts: Home Settings, subtitle/audio delay, frame step, speed, chapters.
        assert_eq!(
            home_key_action_with(
                Key::Character("s"),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(rpv::ui::Panel::Settings))
        );
        assert_eq!(
            home_key_action_with(
                Key::Character(","),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(rpv::ui::Panel::Settings))
        );
        assert_eq!(
            home_key_action_with(
                Key::Named(NamedKey::Escape),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::Settings
            ),
            Some(ClosePanel)
        );
        let ctrl = winit::keyboard::ModifiersState::CONTROL;
        let shift = winit::keyboard::ModifiersState::SHIFT;
        let none = winit::keyboard::ModifiersState::empty();
        assert_eq!(
            key_action_with(Key::Character("z"), none, rpv::ui::Panel::None, false),
            Some(SubDelay(-100))
        );
        assert_eq!(
            key_action_with(Key::Character("x"), none, rpv::ui::Panel::None, false),
            Some(SubDelay(100))
        );
        assert_eq!(
            key_action_with(Key::Character("Z"), shift, rpv::ui::Panel::None, false),
            Some(SubDelayReset)
        );
        assert_eq!(
            key_action_with(Key::Character("-"), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelay(-50))
        );
        assert_eq!(
            key_action_with(Key::Character("="), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelay(50))
        );
        assert_eq!(
            key_action_with(Key::Character("0"), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelayReset)
        );
        assert_eq!(
            key_action_with(Key::Character("."), none, rpv::ui::Panel::None, false),
            Some(FrameStep(1))
        );
        assert_eq!(
            key_action_with(Key::Character(","), none, rpv::ui::Panel::None, false),
            Some(FrameStep(-1))
        );
        assert_eq!(
            key_action_with(Key::Character("["), none, rpv::ui::Panel::None, false),
            Some(SpeedStep(-10))
        );
        assert_eq!(
            key_action_with(Key::Character("]"), none, rpv::ui::Panel::None, false),
            Some(SpeedStep(10))
        );
        assert_eq!(
            key_action_with(
                Key::Named(NamedKey::Backspace),
                none,
                rpv::ui::Panel::None,
                false
            ),
            Some(SpeedReset)
        );
        assert_eq!(
            key_action_with(
                Key::Named(NamedKey::PageUp),
                none,
                rpv::ui::Panel::None,
                false
            ),
            Some(Chapter(1))
        );
        assert_eq!(
            key_action_with(
                Key::Named(NamedKey::PageDown),
                none,
                rpv::ui::Panel::None,
                false
            ),
            Some(Chapter(-1))
        );
    }
    #[test]
    fn hdr_is_explicit_and_implies_the_float_pipeline_without_enabling_deband() {
        let opts =
            parse_args_from(["--hdr".to_owned(), "movie.mkv".to_owned()].into_iter()).unwrap();
        assert!(
            opts.hdr
                && opts.hdr_output == Some(true)
                && opts.image_quality == Some(true)
                && opts.image_deband.is_none()
        );
        assert!(
            !parse_args_from(["movie.mkv".to_owned()].into_iter())
                .unwrap()
                .hdr
        );
        let auto = parse_args_from(
            [
                "--hdr-output",
                "auto",
                "--measure-peak",
                "auto",
                "movie.mkv",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(auto.hdr_output, Some(true));
        assert_eq!(auto.measure_peak, Some(true));
        let off = parse_args_from(
            ["--hdr-output", "off", "--measure-peak", "off", "movie.mkv"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(off.hdr_output, Some(false));
        assert_eq!(off.measure_peak, Some(false));
    }
    #[test]
    fn image_options_default_to_compatibility_and_deband_is_explicit() {
        // Without switches the file decides (off unless `rpv.conf` says otherwise).
        let opts = parse_args_from(["--test-pattern"].into_iter().map(str::to_owned)).unwrap();
        assert!(opts.image_quality.is_none() && opts.image_deband.is_none());
        assert!(opts.hwdec.is_none());
        assert!(!rpv::settings::Settings::default().image_quality);
        let opts = parse_args_from(
            ["--test-pattern", "--image-deband"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(opts.image_quality == Some(true) && opts.image_deband == Some(true));
        let opts = parse_args_from(
            ["--test-pattern", "--image-quality"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(opts.image_quality == Some(true) && opts.image_deband.is_none());
        let opts = parse_args_from(
            ["--test-pattern", "--hwdec=no"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(opts.hwdec, Some(false));
    }
    #[test]
    fn scripted_runs_ignore_the_files_picture_decoding_and_end_and_switches_still_count() {
        let args = |list: &[&str]| parse_args_from(list.iter().map(|s| s.to_string())).unwrap();
        let mine = rpv::settings::Settings::parse(
            "image-quality=yes\nimage-deband=yes\nhwdec=no\nautoplay-next=yes\n\
             sub-size=large\nsub-position=top\nresume=no\naudio-lang=jpn\nsub-lang=por",
        );
        let builtin = rpv::settings::Settings::default();
        for flags in [
            &["--log-timing", "t.csv"][..],
            &["--duration", "8"],
            &["--dump-frame", "f.raw"],
            &["--ui-test", "config"],
            &["--text-test", "abc"],
            &["--test-pattern"],
        ] {
            let opts = args(&[flags, &["movie.mkv"]].concat());
            assert!(opts.automated(), "{flags:?}");
            let s = run_settings(mine.clone(), &opts);
            assert_eq!(
                (s.image_quality, s.image_deband, s.hwdec, s.autoplay_next),
                (false, false, true, true),
                "{flags:?}"
            );
            assert_eq!(
                (s.sub_size, s.sub_position, s.resume),
                (builtin.sub_size, builtin.sub_position, true)
            );
            assert_eq!(
                (s.audio_lang, s.sub_lang),
                (mine.audio_lang.clone(), mine.sub_lang.clone())
            );
        }
        // The command line still counts in a scripted run.
        let s = run_settings(
            mine.clone(),
            &args(&["--duration", "8", "--hwdec=no", "--image-deband", "m.mkv"]),
        );
        assert!(!s.hwdec && s.image_quality && s.image_deband);
        // `--image-quality` and `--hdr` never bring deband in, not even from the file.
        for flag in ["--image-quality", "--hdr"] {
            let opts = args(&[flag, "movie.mkv"]);
            assert!(!opts.automated());
            let s = run_settings(mine.clone(), &opts);
            assert!(s.image_quality && !s.image_deband, "{flag}");
        }
        // A plain run follows the file.
        let opts = args(&["movie.mkv"]);
        assert!(!opts.automated());
        assert_eq!(run_settings(mine.clone(), &opts), mine);
        // Help, version, GPU selector and English error strings.
        assert!(args(&["-h"]).help);
        assert!(args(&["--help"]).help);
        assert!(args(&["-V"]).version);
        assert!(args(&["--version"]).version);
        assert_eq!(args(&["--gpu", "1"]).gpu.as_deref(), Some("1"));
        assert!(
            parse_args_from(["--bogus".to_owned()].into_iter())
                .err()
                .is_some_and(|e| e.contains("unknown option"))
        );
    }
    #[test]
    fn a_click_on_the_active_choice_does_nothing_and_the_name_cycles() {
        assert_eq!(picked(1, Some(1), 3), None);
        assert_eq!(picked(1, Some(2), 3), Some(2));
        assert_eq!(picked(2, None, 3), Some(0));
        assert_eq!(picked(0, None, 2), Some(1));
    }
    #[test]
    fn esc_at_the_end_holds_until_another_file_opens() {
        let here = std::path::Path::new("/a/18.mkv");
        assert!(keeps_stop(true, Some(here), here));
        assert!(!keeps_stop(
            true,
            Some(here),
            std::path::Path::new("/a/19.mkv")
        ));
        assert!(!keeps_stop(false, Some(here), here));
    }
    #[test]
    fn ui_test_takes_each_screen_and_refuses_unknown_ones_at_startup() {
        let args = |list: &[&str]| parse_args_from(list.iter().map(|s| s.to_string()));
        let opts = args(&["--ui-test", "card", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Card));
        assert!(args(&["movie.mkv"]).unwrap().ui_test.is_none());
        let opts = args(&["--ui-test", "pausa", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Pausa));
        let opts = args(&["--ui-test", "faixas", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Faixas));
        let opts = args(&["--ui-test", "config", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Config));
        let opts = args(&["--ui-test", "proximo", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Proximo));
        assert!(args(&["--ui-test", "x", "movie.mkv"]).is_err());
        assert!(args(&["movie.mkv", "--ui-test"]).is_err());
        let opts = args(&["--ui-test", "leg", "--ui-lang", "ja", "movie.mkv"]).unwrap();
        assert_eq!(opts.ui_test, Some(rpv::ui::Screen::Leg));
        assert_eq!(opts.ui_lang, Some(rpv::ui::UiLang::Ja));
        assert!(args(&["--ui-lang", "jp", "movie.mkv"]).is_err());
    }
    #[test]
    fn cli_accepts_multiple_files_and_new_window() {
        let opts = parse_args_from(
            ["--new-window", "a.mkv", "b.mkv", "c.m3u8"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap();
        assert!(opts.new_window);
        assert_eq!(opts.file.as_deref(), Some(std::path::Path::new("a.mkv")));
        assert_eq!(
            opts.extra_files,
            vec![
                std::path::PathBuf::from("b.mkv"),
                std::path::PathBuf::from("c.m3u8"),
            ]
        );
    }
    #[test]
    fn mpv_keys_keep_their_meaning_and_the_panels_get_tab_and_i() {
        use KeyAction::*;
        use rpv::ui::Panel as P;
        let k = |key: Key<&str>| key_action(key, rpv::ui::Panel::None, false);
        let named = |n| Key::Named(n);
        let ch = Key::Character;
        // The mpv keys the player already had (Esc exits fullscreen instead of quitting).
        assert_eq!(k(named(NamedKey::Escape)), Some(ExitFullscreen));
        assert_eq!(k(ch("q")), Some(Quit));
        assert_eq!(k(named(NamedKey::Space)), Some(Pause));
        assert_eq!(k(ch("p")), Some(Pause));
        assert_eq!(k(named(NamedKey::ArrowLeft)), Some(Seek(-5)));
        assert_eq!(k(named(NamedKey::ArrowRight)), Some(Seek(5)));
        assert_eq!(k(named(NamedKey::ArrowDown)), Some(Seek(-60)));
        assert_eq!(k(named(NamedKey::ArrowUp)), Some(Seek(60)));
        assert_eq!(k(ch("#")), Some(CycleAudio));
        assert_eq!(k(ch("j")), Some(CycleSubtitle));
        assert_eq!(k(ch("u")), Some(ToggleInterp));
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
        assert_eq!(
            key_action(named(NamedKey::Escape), rpv::ui::Panel::Tracks, false),
            Some(ClosePanel)
        );
        assert_eq!(
            key_action(ch("q"), rpv::ui::Panel::Tracks, false),
            Some(Quit)
        );
        // An open panel takes the up and down arrows to scroll; left and right still seek.
        assert_eq!(
            key_action(named(NamedKey::ArrowDown), rpv::ui::Panel::Tracks, false),
            Some(Scroll(1))
        );
        assert_eq!(
            key_action(named(NamedKey::ArrowUp), rpv::ui::Panel::Tracks, false),
            Some(Scroll(-1))
        );
        assert_eq!(
            key_action(named(NamedKey::ArrowLeft), rpv::ui::Panel::Tracks, false),
            Some(Seek(-5))
        );
        // The stats overlay leaves the arrows seeking; Esc still closes it.
        assert_eq!(
            key_action(named(NamedKey::ArrowDown), rpv::ui::Panel::Info, false),
            Some(Seek(-60))
        );
        assert_eq!(
            key_action(named(NamedKey::Escape), rpv::ui::Panel::Info, false),
            Some(ClosePanel)
        );
        // Esc stops the countdown to the next episode, after a panel and before quitting.
        assert_eq!(
            key_action(named(NamedKey::Escape), rpv::ui::Panel::None, true),
            Some(CancelNext)
        );
        assert_eq!(
            key_action(named(NamedKey::Escape), rpv::ui::Panel::Tracks, true),
            Some(ClosePanel)
        );
        assert_eq!(key_action(ch("q"), rpv::ui::Panel::None, true), Some(Quit));
        // Etapa 5.7 ergonomics: subtitle delay, audio delay, frame step, speed, chapters, settings.
        let ctrl = winit::keyboard::ModifiersState::CONTROL;
        let shift = winit::keyboard::ModifiersState::SHIFT;
        assert_eq!(k(ch("s")), Some(Panel(P::Settings)));
        assert_eq!(k(ch("z")), Some(SubDelay(-100)));
        assert_eq!(k(ch("x")), Some(SubDelay(100)));
        assert_eq!(
            key_action_with(ch("Z"), shift, rpv::ui::Panel::None, false),
            Some(SubDelayReset)
        );
        assert_eq!(
            key_action_with(ch("-"), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelay(-50))
        );
        assert_eq!(
            key_action_with(ch("="), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelay(50))
        );
        assert_eq!(
            key_action_with(ch("0"), ctrl, rpv::ui::Panel::None, false),
            Some(AudioDelayReset)
        );
        assert_eq!(k(ch(".")), Some(FrameStep(1)));
        assert_eq!(k(ch(",")), Some(FrameStep(-1)));
        assert_eq!(k(ch("[")), Some(SpeedStep(-10)));
        assert_eq!(k(ch("]")), Some(SpeedStep(10)));
        assert_eq!(k(named(NamedKey::Backspace)), Some(SpeedReset));
        assert_eq!(k(named(NamedKey::PageUp)), Some(Chapter(1)));
        assert_eq!(k(named(NamedKey::PageDown)), Some(Chapter(-1)));
        assert_eq!(
            home_key_action_with(
                ch("s"),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(P::Settings))
        );
        assert_eq!(
            home_key_action_with(
                ch(","),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(P::Settings))
        );
        assert_eq!(
            home_key_action_with(
                named(NamedKey::Escape),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::Settings
            ),
            Some(ClosePanel)
        );
        assert_eq!(
            home_key_action_with(
                ch("?"),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(P::Help))
        );
        assert_eq!(
            home_key_action_with(
                named(NamedKey::F1),
                winit::keyboard::ModifiersState::empty(),
                rpv::ui::Panel::None
            ),
            Some(Panel(P::Help))
        );
        assert_eq!(
            key_action_with(ch("S"), shift, rpv::ui::Panel::None, false),
            Some(Screenshot(false))
        );
        assert_eq!(
            key_action_with(ch("S"), ctrl | shift, rpv::ui::Panel::None, false),
            Some(Screenshot(true))
        );
        assert_eq!(
            key_action_with(ch("r"), ctrl, rpv::ui::Panel::None, false),
            Some(ResetOverrides)
        );
        assert_eq!(
            key_action_with(ch("B"), shift, rpv::ui::Panel::None, false),
            Some(AbCurtain)
        );
        assert_eq!(k(ch("?")), Some(Panel(P::Help)));
        assert_eq!(k(named(NamedKey::F1)), Some(Panel(P::Help)));
        assert_eq!(k(ch("o")), Some(HudPin));
        assert_eq!(k(ch("t")), Some(OnTop));
        assert_eq!(k(ch("l")), Some(Loop));
        assert_eq!(k(ch("a")), Some(CycleAspect));
        assert_eq!(k(ch("w")), None);
    }
    #[test]
    fn the_end_counts_down_to_the_next_file_or_closes_as_before() {
        use rpv::ui::Countdown;
        let now = Instant::now();
        let looked = std::cell::Cell::new(0);
        let next = |found: bool| {
            let looked = &looked;
            move || {
                looked.set(looked.get() + 1);
                found
            }
        };
        // Start: the option on and a next file.
        assert_eq!(
            end_step(None, false, true, false, false, now, next(true)),
            EndStep::Start
        );
        // The countdown runs, then opens the next file when it is over.
        let countdown = Some(Countdown::start(now));
        let later = now + rpv::ui::data::COUNTDOWN;
        assert_eq!(
            end_step(countdown, false, true, false, false, now, next(true)),
            EndStep::Wait
        );
        assert_eq!(
            end_step(
                countdown,
                false,
                true,
                false,
                false,
                later - Duration::from_millis(1),
                next(true)
            ),
            EndStep::Wait
        );
        assert_eq!(
            end_step(countdown, false, true, false, false, later, next(true)),
            EndStep::OpenNext
        );
        // Esc stopped it: the player stays, and nothing looks for the next file again.
        looked.set(0);
        assert_eq!(
            end_step(None, true, true, false, false, later, next(true)),
            EndStep::Stay
        );
        assert_eq!(looked.get(), 0);
        // Automated runs close even when keep_open is true or autoplay has a sibling.
        assert_eq!(
            end_step(None, false, true, true, true, now, next(true)),
            EndStep::Close
        );
        // keep_open keeps the player open when there is no next file or autoplay is off.
        assert_eq!(
            end_step(None, false, true, true, false, now, next(false)),
            EndStep::Stay
        );
        assert_eq!(
            end_step(None, false, false, true, false, now, next(true)),
            EndStep::Stay
        );
        // Autoplay with a next file still beats keep_open.
        assert_eq!(
            end_step(None, false, true, true, false, now, next(true)),
            EndStep::Start
        );
        // The last file of the folder, or the option off with keep_open off: close.
        assert_eq!(
            end_step(None, false, true, false, false, now, next(false)),
            EndStep::Close
        );
        assert_eq!(
            end_step(None, false, false, false, false, now, next(true)),
            EndStep::Close
        );
        // Autoplay turned off during the countdown stops it, as Esc does.
        assert_eq!(
            end_step(countdown, false, false, false, false, now, next(true)),
            EndStep::Stop
        );
        // Paused, the countdown never runs out.
        let mut held = Countdown::start(now);
        held.hold(now, true);
        assert_eq!(
            end_step(Some(held), false, true, false, false, later, next(true)),
            EndStep::Wait
        );
    }
    #[test]
    fn subtitles_follow_the_selected_frame_across_the_half_refresh_cutoff() {
        let time_base = rpv_core::Rational {
            num: 1,
            den: 1_000_000,
        };
        assert_eq!(
            frame_times(Some(1_001_000), time_base, 0.998),
            (1_001_000, 1001)
        );
        assert_eq!(frame_times(Some(41_708), time_base, 0.040), (41_708, 41));
        assert_eq!(frame_times(Some(-1), time_base, -0.001), (-1, -1));
    }
    #[test]
    fn subtitles_follow_audio_while_waiting_for_the_first_picture() {
        let time_base = rpv_core::Rational { num: 1, den: 1000 };
        assert_eq!(frame_times(None, time_base, 1.2345).1, 1234);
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
        assert_eq!(frame_times(Some(1000), tb, 1.5), (1_000_000, 1500));
        assert_eq!(frame_times(Some(0), tb, 120.0), (0, 120000));
        assert_eq!(frame_times(Some(2000), tb, 4.25), (2_000_000, 4250));
        assert_eq!(frame_times(Some(1001), tb, 0.998), (1_001_000, 1001));
    }
    #[test]
    fn frameless_resize_borders_cover_edges_and_corners() {
        use super::{ResizeDirection::*, resize_cursor, resize_direction};
        use winit::window::CursorIcon;
        let size = (1280, 720);
        assert_eq!(resize_direction((640.0, 360.0), size, 1.0), None);
        assert_eq!(resize_direction((20.0, 20.0), size, 1.0), None);
        assert_eq!(resize_direction((3.0, 360.0), size, 1.0), Some(West));
        assert_eq!(resize_direction((1276.0, 360.0), size, 1.0), Some(East));
        assert_eq!(resize_direction((640.0, 3.0), size, 1.0), Some(North));
        assert_eq!(resize_direction((640.0, 716.0), size, 1.0), Some(South));
        assert_eq!(resize_direction((2.0, 10.0), size, 1.0), Some(NorthWest));
        assert_eq!(resize_direction((10.0, 2.0), size, 1.0), Some(NorthWest));
        assert_eq!(resize_direction((1277.0, 10.0), size, 1.0), Some(NorthEast));
        assert_eq!(resize_direction((2.0, 710.0), size, 1.0), Some(SouthWest));
        assert_eq!(
            resize_direction((1270.0, 717.0), size, 1.0),
            Some(SouthEast)
        );
        assert_eq!(resize_direction((10.0, 360.0), size, 2.0), Some(West));
        assert_eq!(resize_direction((16.0, 360.0), size, 2.0), None);
        assert_eq!(resize_cursor(None), CursorIcon::Default);
        assert_eq!(resize_cursor(Some(NorthWest)), CursorIcon::NwResize);
        assert_eq!(resize_cursor(Some(SouthEast)), CursorIcon::SeResize);
    }
    #[test]
    fn fills_monitor_distinguishes_floating_and_half_tiled_from_maximized() {
        use super::fills_monitor;
        let mon = (1920, 1080);
        assert!(!fills_monitor((1280, 720), mon));
        assert!(!fills_monitor((960, 1038), mon));
        assert!(fills_monitor((1878, 1038), mon));
        assert!(fills_monitor((1920, 1040), mon));
        assert!(fills_monitor((1040, 1878), mon));
    }

    #[test]
    fn monitor_changed_ignores_initial_and_detects_real_switch() {
        use super::{MonitorKey, monitor_changed};
        let dp3 = MonitorKey {
            name: Some("DP-3".into()),
            refresh_mhz: Some(165_000),
            size: (2560, 1440),
            position: (0, 0),
            #[cfg(windows)]
            hmonitor: 1,
        };
        let hdmi = MonitorKey {
            name: Some("HDMI-A-4".into()),
            refresh_mhz: Some(60_000),
            size: (2560, 1440),
            position: (2560, 0),
            #[cfg(windows)]
            hmonitor: 2,
        };
        let mut cur = None;
        assert!(!monitor_changed(&mut cur, Some(dp3.clone())));
        assert!(!monitor_changed(&mut cur, Some(dp3.clone())));
        assert!(!monitor_changed(&mut cur, None));
        assert!(monitor_changed(&mut cur, Some(hdmi)));
        assert!(monitor_changed(&mut cur, Some(dp3)));
    }
    #[test]
    fn unfocused_or_occluded_paused_window_holds_still_and_sleeps_idle() {
        use super::{paused_hold_still, should_sleep_idle};
        // Focused under VRR keeps presenting to hold panel refresh; unfocused holds immediately.
        // Under VRR a shown player keeps presenting even unfocused (mouse on the other monitor).
        assert!(!paused_hold_still(true, true));
        assert!(paused_hold_still(true, false));
        assert!(!paused_hold_still(false, false));

        // Occluded + paused sleeps regardless of woken/focus.
        assert!(should_sleep_idle(
            false, true, true, true, false, false, false, true
        ));
        assert!(!should_sleep_idle(
            false, true, false, true, false, false, false, true
        ));
        // Unfocused + paused + still with no pending work sleeps until woken.
        assert!(should_sleep_idle(
            false, false, true, false, false, true, false, false
        ));
        assert!(!should_sleep_idle(
            false, false, true, false, false, true, true, false
        ));
        assert!(!should_sleep_idle(
            false, false, true, false, false, true, false, true
        ));
        // Unfocused on home screen + still also sleeps until woken.
        assert!(should_sleep_idle(
            false, false, false, false, true, true, false, false
        ));
    }

    #[test]
    fn track_cache_performs_zero_rebuilds_over_165_steady_iterations() {
        let streams = vec![
            rpv_core::StreamInfo {
                index: 1,
                kind: rpv_core::StreamKind::Audio,
                codec: rpv_core::Codec::Aac,
                time_base: rpv_core::Rational { num: 1, den: 1000 },
                language: Some("jpn".into()),
                title: Some("Japanese Stereo".into()),
                default: true,
                forced: false,
                extradata: vec![],
                width: 0,
                height: 0,
                sample_rate: 48000,
                channels: 2,
            },
            rpv_core::StreamInfo {
                index: 2,
                kind: rpv_core::StreamKind::Subtitle,
                codec: rpv_core::Codec::Ass,
                time_base: rpv_core::Rational { num: 1, den: 1000 },
                language: Some("por".into()),
                title: Some("Português (Brasil)".into()),
                default: true,
                forced: false,
                extradata: vec![],
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
            },
        ];
        let prefs = [vec!["jpn".into()], vec!["por".into()]];
        let mut cache = TrackCache::default();
        let key = TrackCacheKey {
            lang: rpv::ui::UiLang::Pt,
            audio_index: Some(1),
            shown_subtitle: Some(2),
            secondary_subtitle: None,
            secondary_sidecar: None,
            video_stem: String::new(),
            sidecars: Vec::new(),
        };
        for _ in 0..165 {
            cache.ensure(&streams, &prefs, key.clone());
        }
        assert_eq!(cache.builds, 1);
        cache.ensure(
            &streams,
            &prefs,
            TrackCacheKey {
                lang: rpv::ui::UiLang::En,
                ..key
            },
        );
        assert_eq!(cache.builds, 2);
    }

    #[test]
    fn bg_click_state_handles_fast_click_long_press_space_race_double_clicks_and_maximized_jitter()
    {
        use super::{BgClickState, BgReleaseAction, clamp_wait_until, idle_wait_until};
        let win_interval = Duration::from_millis(500);
        let pos = (500.0, 400.0);
        let ms = Duration::from_millis;

        // 1. Fast single click schedules pause at press_time + 220 ms (even when OS interval is 500 ms).
        let t0 = Instant::now();
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(40), false, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        assert!(!s.poll_pending_pause(t0 + ms(219)));
        assert!(s.poll_pending_pause(t0 + ms(220)));

        // 2. Long press >220 ms fires immediately upon release (clamped to now).
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(310), false, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        assert!(s.poll_pending_pause(t0 + ms(310)));

        // 3. Click + Space race: external toggle clears pending_pause so click does not undo Space.
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(40), false, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        s.clear_pending_pause();
        assert!(!s.poll_pending_pause(t0 + ms(250)));

        // 4. Fast double click <220 ms cancels pending_pause on 2nd Pressed with zero pause toggle,
        // even if 2nd Released lands after 220 ms.
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(40), false, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        s.press_video(t0 + ms(160), pos, false, true, win_interval, 1.0);
        assert!(!s.poll_pending_pause(t0 + ms(230)));
        assert_eq!(
            s.release_video(t0 + ms(240), false, true, win_interval, 1.0),
            BgReleaseAction::ToggleFullscreen
        );

        // 5. Slow double click (420..=520 ms) undoes first click's pause and toggles fullscreen.
        let mut s = BgClickState::default();
        let mut paused = false;
        s.press_video(t0, pos, paused, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(40), paused, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        assert!(s.poll_pending_pause(t0 + ms(220)));
        paused = true;
        s.press_video(t0 + ms(450), pos, paused, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(520), paused, true, win_interval, 1.0),
            BgReleaseAction::UndoPauseAndFullscreen
        );

        // 6. click_pause = false never pauses on single click, but double click still toggles fullscreen.
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(40), false, false, win_interval, 1.0),
            BgReleaseAction::None
        );
        assert!(!s.poll_pending_pause(t0 + ms(300)));
        s.press_video(t0 + ms(320), pos, false, true, win_interval, 1.0);
        assert_eq!(
            s.release_video(t0 + ms(360), false, false, win_interval, 1.0),
            BgReleaseAction::ToggleFullscreen
        );

        // 7. Maximized 6 px jitter: can_drag = false leaves pending_drag None and still fires pause.
        let mut s = BgClickState::default();
        s.press_video(t0, pos, false, false, win_interval, 1.0);
        assert!(s.pending_drag.is_none());
        if let Some((sx, sy)) = s.pending_drag
            && (506.0 - sx).hypot(400.0 - sy) >= 4.0
        {
            s.cancel_drag_and_clicks();
        }
        assert_eq!(
            s.release_video(t0 + ms(50), false, true, win_interval, 1.0),
            BgReleaseAction::None
        );
        assert!(s.poll_pending_pause(t0 + ms(220)));

        // 8. WaitUntil clamping when idle or paused keeps pending_pause deadline intact.
        let deadline = t0 + ms(180);
        assert_eq!(idle_wait_until(t0, Some(deadline), false), Some(deadline));
        assert_eq!(idle_wait_until(t0, Some(deadline), true), Some(t0 + ms(80)));
        assert_eq!(idle_wait_until(t0, None, false), None);
        assert_eq!(
            clamp_wait_until(t0 + ms(500), t0, Some(deadline), false),
            deadline
        );
        assert_eq!(
            clamp_wait_until(t0 + ms(20), t0, Some(deadline), false),
            t0 + ms(20)
        );
    }

    #[test]
    fn home_prunes_missing_entries_and_honors_explicit_up_next() {
        let dir = std::env::temp_dir().join(format!("rpv-home-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("posicoes.tsv");
        let live = dir.join("live.mkv");
        let dead = dir.join("dead.mkv");
        std::fs::write(&live, b"x").unwrap();
        // Save live at 0.0 manually (up_next=false) and dead at 20.0 (will be pruned).
        rpv::controls::save_position(
            &store,
            &rpv::controls::Position {
                path: live.clone(),
                seconds: 0.0,
                audio_idx: -1,
                sub_idx: -1,
                up_next: false,
            },
            None,
        )
        .unwrap();
        rpv::controls::save_position(
            &store,
            &rpv::controls::Position {
                path: dead.clone(),
                seconds: 20.0,
                audio_idx: -1,
                sub_idx: -1,
                up_next: true,
            },
            None,
        )
        .unwrap();
        let unchecked = rpv::controls::recent_unchecked(&store, 3).unwrap();
        assert_eq!(unchecked.len(), 2);
        let home = Home::new_with_store(unchecked, store.clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while home.is_pruning() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!home.is_pruning(), "pruning thread timed out");
        let recents = home.view().recents;
        assert_eq!(recents.len(), 1);
        assert!(!recents[0].up_next);
        assert_eq!(home.position_at(0).map(|p| p.path), Some(live.clone()));
        assert!(
            rpv::controls::load_position(&store, &dead)
                .unwrap()
                .is_none()
        );
        assert!(
            rpv::controls::load_position(&store, &live)
                .unwrap()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alt_j_cycles_secondary_subtitle_without_hijacking_plain_keys_or_ctrl_alt() {
        use winit::keyboard::{Key, ModifiersState};
        let panel = rpv::ui::Panel::None;
        let alt = ModifiersState::ALT;
        let ctrl_alt = ModifiersState::ALT | ModifiersState::CONTROL;
        assert_eq!(
            key_action_with(Key::Character("j"), alt, panel, false),
            Some(KeyAction::CycleSecondarySubtitle)
        );
        assert_eq!(
            key_action_with(Key::Character("J"), alt, panel, false),
            Some(KeyAction::CycleSecondarySubtitle)
        );
        assert_eq!(
            key_action_with(Key::Character("j"), ModifiersState::empty(), panel, false),
            Some(KeyAction::CycleSubtitle)
        );
        assert_eq!(
            key_action_with(Key::Character("s"), alt, panel, false),
            None
        );
        assert_eq!(
            key_action_with(Key::Character("j"), ctrl_alt, panel, false),
            None
        );
    }

    #[test]
    fn subtitle_polish_shortcuts_bind_without_conflicting_with_ctrl_r() {
        use winit::keyboard::{Key, ModifiersState, NamedKey};
        let panel = rpv::ui::Panel::None;
        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(
            key_action_with(Key::Named(NamedKey::ArrowLeft), ctrl, panel, false),
            Some(KeyAction::SubSeek(-1))
        );
        assert_eq!(
            key_action_with(Key::Named(NamedKey::ArrowRight), ctrl, panel, false),
            Some(KeyAction::SubSeek(1))
        );
        assert_eq!(
            key_action_with(Key::Character("g"), none, panel, false),
            Some(KeyAction::SubScale(5))
        );
        assert_eq!(
            key_action_with(Key::Character("G"), shift, panel, false),
            Some(KeyAction::SubScale(-5))
        );
        assert_eq!(
            key_action_with(Key::Character("r"), none, panel, false),
            Some(KeyAction::SubOffset(2))
        );
        assert_eq!(
            key_action_with(Key::Character("R"), shift, panel, false),
            Some(KeyAction::SubOffset(-2))
        );
        assert_eq!(
            key_action_with(Key::Character("r"), ctrl, panel, false),
            Some(KeyAction::ResetOverrides)
        );
    }

    #[test]
    fn sub_style_ass_choice_maps_zero_to_on_and_one_to_off() {
        assert!(sub_style_ass_choice(Some(0), false));
        assert!(!sub_style_ass_choice(Some(1), true));
        assert!(!sub_style_ass_choice(None, true));
        assert!(sub_style_ass_choice(None, false));
    }
}
