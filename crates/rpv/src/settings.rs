//! The player's settings in `rpv.conf`: read at start, changed from the settings panel and
//! written back without touching anything else in the file.
//!
//! The file is `key=value` lines; `#` starts a comment. Only the keys of [`Key`] belong
//! to the player's settings. A save rewrites the line that sets each changed key (the last
//! one, which is the one that counts), appends keys the file lacked, and keeps every other
//! byte: comments, blank lines, order, unknown keys and earlier repeats.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The settings `rpv.conf` holds for the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    AudioLang,
    SubLang,
    ImageQuality,
    ImageDeband,
    ImageClean,
    ImageDering,
    ImageDenoise,
    ImageGrainGuard,
    ImageEdgeUpscale,
    ImageNeural,
    ImageGrain,
    ImageChromaGuided,
    HdrOutput,
    MeasurePeak,
    Hwdec,
    SubSize,
    SubPosition,
    SubScale,
    SubOffset,
    SubUseMargins,
    SubHdrNits,
    SubSecondaryMode,
    SubSecondaryStyle,
    SubStripSdh,
    AutoplayNext,
    KeepOpen,
    Volume,
    NightMode,
    Resume,
    ClickPause,
    Pacing,
    Interp,
    SteadyOversample,
    CadenceDedup,
    Deinterlace,
    StillLock,
    UiLang,
    SubStyle,
    SubStyleAss,
    AutoUpdate,
}

impl Key {
    pub const ALL: [Key; 40] = [
        Key::AudioLang,
        Key::SubLang,
        Key::ImageQuality,
        Key::ImageDeband,
        Key::ImageClean,
        Key::ImageDering,
        Key::ImageDenoise,
        Key::ImageGrainGuard,
        Key::ImageEdgeUpscale,
        Key::ImageNeural,
        Key::ImageGrain,
        Key::ImageChromaGuided,
        Key::HdrOutput,
        Key::MeasurePeak,
        Key::Hwdec,
        Key::SubSize,
        Key::SubPosition,
        Key::SubScale,
        Key::SubOffset,
        Key::SubUseMargins,
        Key::SubHdrNits,
        Key::SubSecondaryMode,
        Key::SubSecondaryStyle,
        Key::SubStripSdh,
        Key::AutoplayNext,
        Key::KeepOpen,
        Key::Volume,
        Key::NightMode,
        Key::Resume,
        Key::ClickPause,
        Key::Pacing,
        Key::Interp,
        Key::SteadyOversample,
        Key::CadenceDedup,
        Key::Deinterlace,
        Key::StillLock,
        Key::UiLang,
        Key::SubStyle,
        Key::SubStyleAss,
        Key::AutoUpdate,
    ];

    /// The key as written in the file.
    pub fn name(self) -> &'static str {
        match self {
            Key::AudioLang => "audio-lang",
            Key::SubLang => "sub-lang",
            Key::ImageQuality => "image-quality",
            Key::ImageDeband => "image-deband",
            Key::ImageClean => "image-clean",
            Key::ImageDering => "image-dering",
            Key::ImageDenoise => "image-denoise",
            Key::ImageGrainGuard => "image-grain-guard",
            Key::ImageEdgeUpscale => "image-edge-upscale",
            Key::ImageNeural => "image-neural",
            Key::ImageGrain => "image-grain",
            Key::ImageChromaGuided => "image-chroma-guided",
            Key::HdrOutput => "hdr-output",
            Key::MeasurePeak => "measure-peak",
            Key::Hwdec => "hwdec",
            Key::SubSize => "sub-size",
            Key::SubPosition => "sub-position",
            Key::SubScale => "sub-scale",
            Key::SubOffset => "sub-offset",
            Key::SubUseMargins => "sub-use-margins",
            Key::SubHdrNits => "sub-hdr-nits",
            Key::SubSecondaryMode => "sub-secondary-mode",
            Key::SubSecondaryStyle => "sub-secondary-style",
            Key::SubStripSdh => "sub-strip-sdh",
            Key::AutoplayNext => "autoplay-next",
            Key::KeepOpen => "keep-open",
            Key::Volume => "volume",
            Key::NightMode => "night-mode",
            Key::Resume => "resume",
            Key::ClickPause => "click-pause",
            Key::Pacing => "pacing",
            Key::Interp => "interp",
            Key::SteadyOversample => "steady-oversample",
            Key::CadenceDedup => "cadence-dedup",
            Key::Deinterlace => "deinterlace",
            Key::StillLock => "still-lock",
            Key::UiLang => "ui-lang",
            Key::SubStyle => "sub-style",
            Key::SubStyleAss => "sub-style-ass",
            Key::AutoUpdate => "auto-update",
        }
    }

    fn from_name(name: &str) -> Option<Key> {
        Key::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// Size of plain-text subtitles (SRT and the like); styled subtitles keep their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl SubSize {
    /// Text height relative to the medium size.
    pub fn scale(self) -> f32 {
        match self {
            SubSize::Small => 0.8,
            SubSize::Medium => 1.0,
            SubSize::Large => 1.25,
        }
    }
}

/// Where plain-text subtitles sit on the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubPosition {
    #[default]
    Bottom,
    Top,
}

impl SubPosition {
    pub fn opposite(self) -> Self {
        match self {
            SubPosition::Bottom => SubPosition::Top,
            SubPosition::Top => SubPosition::Bottom,
        }
    }
}

/// Visual treatment for the secondary subtitle layer (`sub-secondary-mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubSecondaryMode {
    #[default]
    Same,
    Smaller,
    Subtle,
}

impl SubSecondaryMode {
    pub fn name(self) -> &'static str {
        match self {
            SubSecondaryMode::Same => "same",
            SubSecondaryMode::Smaller => "smaller",
            SubSecondaryMode::Subtle => "subtle",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "same" => Some(Self::Same),
            "smaller" => Some(Self::Smaller),
            "subtle" => Some(Self::Subtle),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Preferred audio languages, first wins: `jpn,ja,por,pt`.
    pub audio_lang: Vec<String>,
    pub sub_lang: Vec<String>,
    pub image_quality: bool,
    /// Debanding; it works only with image quality on. The panel's restoration row sets it
    /// together with cleanup, grain, guided chroma, contour and grain guard.
    pub image_deband: bool,
    /// Compression cleanup.
    pub image_clean: bool,
    /// Stroke-contour cleanup; set by the panel's restoration row.
    pub image_dering: bool,
    /// Light noise reducer; opt-in only, kept off by default and out of the restoration presets.
    pub image_denoise: bool,
    /// Grain guard: the cleaners keep the file's own flat-area texture; set by the panel's
    /// restoration row.
    pub image_grain_guard: bool,
    /// Edge-directed 2x luma enlargement; file only, outside the panel and its restoration row.
    pub image_edge_upscale: bool,
    /// Neural restoration; file only, outside the panel and its restoration row.
    pub image_neural: crate::neural::NeuralKey,
    /// Measured grain.
    pub image_grain: bool,
    /// Luma-guided chroma.
    pub image_chroma_guided: bool,
    /// `auto`: output HDR10 on capable displays when playing PQ/HLG media with image quality on.
    pub hdr_output: bool,
    /// `auto`: dynamic HDR peak measurement with anti-pumping hysteresis (off until H10 proof passes).
    pub measure_peak: bool,
    /// Decode on the graphics card when it can.
    pub hwdec: bool,
    pub sub_size: SubSize,
    pub sub_position: SubPosition,
    /// Continuous subtitle scale percent (`50..=200`, default `100`).
    pub sub_scale: u16,
    /// Vertical offset percent of frame height (`-20..=20`, default `0`; positive moves up).
    pub sub_offset: i8,
    /// Place edge-aligned subtitles in black bars while keeping positioned signs on the video.
    pub sub_use_margins: bool,
    /// HDR diffuse white luminance for subtitles in cd/m² (`50..=400`, default `203`).
    pub sub_hdr_nits: u16,
    /// Visual treatment for the secondary subtitle track.
    pub sub_secondary_mode: SubSecondaryMode,
    /// Optional saved look name for the secondary subtitle track (`None` follows primary).
    pub sub_secondary_style: Option<String>,
    /// Strip CC/SDH cues (`[...]`, `♪`, conservative `(...)`, ALL-CAPS speaker prefixes).
    pub sub_strip_sdh: bool,
    /// Count down to the next file of the folder at the end of one.
    pub autoplay_next: bool,
    /// Hold the last frame open at EOF instead of closing the window.
    pub keep_open: bool,
    /// Software volume percent (`0..=150`, default `100`).
    pub volume: u8,
    /// Dynamic range compression for late-night listening.
    pub night_mode: bool,
    /// Open a file where it was left.
    pub resume: bool,
    /// Pause/resume when left-clicking empty video background.
    pub click_pause: bool,
    /// Hold a standing camera still (`still-lock`); off until chosen, it only pays on a few shows.
    pub still_lock: bool,
    /// Presentation pacing (`auto`, `nearest`; the command line also takes `exact`).
    pub pacing: crate::pacing::Mode,
    /// In-between pictures (`off`, `steady`, `camera`, `all`); `steady` until Pedro chooses;
    /// the last one chosen is written back.
    pub interp: crate::interp::Mode,
    /// `auto`: linear-light temporal oversample inside `Mode::Steady` on fixed-rate fractional
    /// or half-integer locks; config/CLI only.
    pub steady_oversample: bool,
    /// `auto`: drop the repeated picture of 24 fps material stored at ~29.97 and re-time the
    /// rest; file only, outside the panel.
    pub cadence_dedup: bool,
    /// `auto`: deinterlace flagged or detected combed interlaced video on the GPU.
    pub deinterlace: bool,
    /// The interface language; `None` (`auto`) follows the desktop's.
    pub ui_lang: Option<crate::ui::UiLang>,
    /// The subtitle look by name (see [`crate::sub_style`]); written escaped.
    pub sub_style: String,
    /// The look also goes on the main style of styled subtitles (ASS, WebVTT).
    pub sub_style_ass: bool,
    /// Check GitHub Releases automatically for newer stable versions.
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let languages = crate::tracks::Preferences::default();
        Self {
            audio_lang: languages.audio,
            sub_lang: languages.subtitle,
            image_quality: false,
            image_deband: false,
            image_clean: false,
            image_dering: false,
            image_denoise: false,
            image_grain_guard: false,
            image_edge_upscale: false,
            image_neural: Default::default(),
            image_grain: false,
            image_chroma_guided: false,
            hdr_output: true,
            measure_peak: true,
            hwdec: true,
            sub_size: SubSize::Medium,
            sub_position: SubPosition::Bottom,
            sub_scale: 100,
            sub_offset: 0,
            sub_use_margins: false,
            sub_hdr_nits: 203,
            sub_secondary_mode: SubSecondaryMode::Same,
            sub_secondary_style: None,
            sub_strip_sdh: false,
            autoplay_next: true,
            keep_open: true,
            volume: 100,
            night_mode: false,
            resume: true,
            click_pause: true,
            still_lock: false,
            pacing: crate::pacing::Mode::Auto,
            interp: crate::interp::Mode::Steady,
            steady_oversample: true,
            cadence_dedup: false,
            deinterlace: true,
            ui_lang: None,
            sub_style: crate::sub_style::DEFAULT.into(),
            sub_style_ass: false,
            auto_update: true,
        }
    }
}

/// Steps of the image ladder (settings variant C).
const IMAGE_STEPS: usize = 5;

/// The interpolation choices in order.
pub const INTERP: [crate::interp::Mode; 4] = [
    crate::interp::Mode::Off,
    crate::interp::Mode::Steady,
    crate::interp::Mode::Camera,
    crate::interp::Mode::All,
];

/// `yes`/`no` and their usual spellings.
fn flag(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" | "on" | "1" => Some(true),
        "no" | "false" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// `auto` or `off` (and the usual spellings of yes and no).
pub fn auto(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "auto" => Some(true),
        other => flag(other),
    }
}

fn flag_text(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// A comma-separated language list, lowercased, without empty entries.
pub fn language_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect()
}

/// The setting and value of one line, if it sets one of the player's keys.
pub(crate) fn setting(line: &str) -> Option<(Key, &str)> {
    let code = line
        .trim_start_matches('\u{feff}')
        .split('#')
        .next()
        .unwrap_or("");
    let (key, value) = code.split_once('=')?;
    Some((Key::from_name(key.trim())?, value.trim()))
}

impl Settings {
    /// Reads `text` starting from `Settings::default()`.
    pub fn parse(text: &str) -> Settings {
        Self::parse_onto(Settings::default(), text)
    }

    /// Applies `text` onto `s`; a later line wins over an earlier one, and a value the player does
    /// not know leaves the previous value intact.
    pub fn parse_onto(mut s: Settings, text: &str) -> Settings {
        for line in text.lines() {
            let Some((key, value)) = setting(line) else {
                continue;
            };
            match key {
                Key::AudioLang => s.audio_lang = language_list(value),
                Key::SubLang => s.sub_lang = language_list(value),
                Key::ImageQuality => s.image_quality = flag(value).unwrap_or(s.image_quality),
                Key::ImageDeband => s.image_deband = flag(value).unwrap_or(s.image_deband),
                Key::ImageClean => s.image_clean = flag(value).unwrap_or(s.image_clean),
                Key::ImageDering => s.image_dering = flag(value).unwrap_or(s.image_dering),
                Key::ImageDenoise => s.image_denoise = flag(value).unwrap_or(s.image_denoise),
                Key::ImageGrainGuard => {
                    s.image_grain_guard = flag(value).unwrap_or(s.image_grain_guard)
                }
                Key::ImageEdgeUpscale => {
                    s.image_edge_upscale = flag(value).unwrap_or(s.image_edge_upscale)
                }
                Key::ImageNeural => {
                    s.image_neural =
                        crate::neural::NeuralKey::parse(value).unwrap_or(s.image_neural)
                }
                Key::ImageGrain => s.image_grain = flag(value).unwrap_or(s.image_grain),
                Key::ImageChromaGuided => {
                    s.image_chroma_guided = flag(value).unwrap_or(s.image_chroma_guided)
                }
                Key::HdrOutput => s.hdr_output = auto(value).unwrap_or(s.hdr_output),
                Key::MeasurePeak => s.measure_peak = auto(value).unwrap_or(s.measure_peak),
                Key::Hwdec => {
                    s.hwdec = match value.to_ascii_lowercase().as_str() {
                        "auto" => true,
                        other => flag(other).unwrap_or(s.hwdec),
                    }
                }
                Key::SubSize => {
                    s.sub_size = match value.to_ascii_lowercase().as_str() {
                        "small" => SubSize::Small,
                        "medium" => SubSize::Medium,
                        "large" => SubSize::Large,
                        _ => s.sub_size,
                    }
                }
                Key::SubPosition => {
                    s.sub_position = match value.to_ascii_lowercase().as_str() {
                        "bottom" => SubPosition::Bottom,
                        "top" => SubPosition::Top,
                        _ => s.sub_position,
                    }
                }
                Key::SubScale => {
                    if let Ok(v) = value.trim_end_matches('%').parse::<u16>() {
                        s.sub_scale = v.clamp(50, 200);
                    }
                }
                Key::SubOffset => {
                    if let Ok(v) = value.trim_end_matches('%').parse::<i16>() {
                        s.sub_offset = v.clamp(-20, 20) as i8;
                    }
                }
                Key::SubUseMargins => s.sub_use_margins = flag(value).unwrap_or(s.sub_use_margins),
                Key::SubHdrNits => {
                    if let Ok(v) = value.parse::<u16>() {
                        s.sub_hdr_nits = v.clamp(50, 400);
                    }
                }
                Key::SubSecondaryMode => {
                    s.sub_secondary_mode =
                        SubSecondaryMode::parse(value).unwrap_or(s.sub_secondary_mode);
                }
                Key::SubSecondaryStyle => {
                    if value.is_empty() || value.eq_ignore_ascii_case("same") {
                        s.sub_secondary_style = None;
                    } else {
                        let name = crate::sub_style::unescape(value);
                        if !name.trim().is_empty() {
                            s.sub_secondary_style = Some(name);
                        }
                    }
                }
                Key::SubStripSdh => s.sub_strip_sdh = flag(value).unwrap_or(s.sub_strip_sdh),
                Key::AutoplayNext => s.autoplay_next = flag(value).unwrap_or(s.autoplay_next),
                Key::KeepOpen => s.keep_open = flag(value).unwrap_or(s.keep_open),
                Key::Volume => {
                    if let Ok(v) = value.parse::<u16>() {
                        s.volume = v.min(150) as u8;
                    }
                }
                Key::NightMode => s.night_mode = flag(value).unwrap_or(s.night_mode),
                Key::Resume => s.resume = flag(value).unwrap_or(s.resume),
                Key::ClickPause => s.click_pause = flag(value).unwrap_or(s.click_pause),
                Key::StillLock => s.still_lock = flag(value).unwrap_or(s.still_lock),
                Key::Pacing => {
                    s.pacing = match crate::pacing::Mode::parse(value) {
                        Some(m @ (crate::pacing::Mode::Auto | crate::pacing::Mode::Nearest)) => m,
                        _ => s.pacing,
                    }
                }
                Key::Interp => {
                    s.interp =
                        crate::interp::Mode::parse(&value.to_ascii_lowercase()).unwrap_or(s.interp)
                }
                Key::SteadyOversample => {
                    s.steady_oversample = auto(value).unwrap_or(s.steady_oversample)
                }
                Key::CadenceDedup => s.cadence_dedup = auto(value).unwrap_or(s.cadence_dedup),
                Key::Deinterlace => s.deinterlace = auto(value).unwrap_or(s.deinterlace),
                Key::UiLang => {
                    let value = value.to_ascii_lowercase();
                    if value == "auto" {
                        s.ui_lang = None;
                    } else if let Some(lang) = crate::ui::UiLang::parse(&value) {
                        s.ui_lang = Some(lang);
                    }
                }
                Key::SubStyle => {
                    let name = crate::sub_style::unescape(value);
                    if !name.trim().is_empty() {
                        s.sub_style = name;
                    }
                }
                Key::SubStyleAss => s.sub_style_ass = flag(value).unwrap_or(s.sub_style_ass),
                Key::AutoUpdate => s.auto_update = flag(value).unwrap_or(s.auto_update),
            }
        }
        s
    }

    /// The settings in `path`; a missing file is the defaults.
    pub fn load(path: &Path) -> io::Result<Settings> {
        Self::load_with_base(None, path)
    }

    /// Loads an optional packaged base config (`<prefix>/share/rpv/rpv.conf`) and overlays the
    /// user's `path` on top. Missing files fall back cleanly to the previous layer.
    pub fn load_with_base(base: Option<&Path>, path: &Path) -> io::Result<Settings> {
        let mut s = Settings::default();
        if let Some(base) = base {
            match fs::read_to_string(base) {
                Ok(text) => s = Self::parse_onto(s, &camera_defaults(&text)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        match fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse_onto(s, &camera_defaults(&text))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(s),
            Err(e) => Err(e),
        }
    }

    /// `key`'s value as the file writes it.
    pub fn value(&self, key: Key) -> String {
        match key {
            Key::AudioLang => self.audio_lang.join(","),
            Key::SubLang => self.sub_lang.join(","),
            Key::ImageQuality => flag_text(self.image_quality).into(),
            Key::ImageDeband => flag_text(self.image_deband).into(),
            Key::ImageClean => flag_text(self.image_clean).into(),
            Key::ImageDering => flag_text(self.image_dering).into(),
            Key::ImageDenoise => flag_text(self.image_denoise).into(),
            Key::ImageGrainGuard => flag_text(self.image_grain_guard).into(),
            Key::ImageEdgeUpscale => flag_text(self.image_edge_upscale).into(),
            Key::ImageNeural => self.image_neural.text().into(),
            Key::ImageGrain => flag_text(self.image_grain).into(),
            Key::ImageChromaGuided => flag_text(self.image_chroma_guided).into(),
            Key::HdrOutput => if self.hdr_output { "auto" } else { "off" }.into(),
            Key::MeasurePeak => if self.measure_peak { "auto" } else { "off" }.into(),
            Key::Hwdec => if self.hwdec { "auto" } else { "no" }.into(),
            Key::SubSize => match self.sub_size {
                SubSize::Small => "small",
                SubSize::Medium => "medium",
                SubSize::Large => "large",
            }
            .into(),
            Key::SubPosition => match self.sub_position {
                SubPosition::Bottom => "bottom",
                SubPosition::Top => "top",
            }
            .into(),
            Key::SubScale => self.sub_scale.to_string(),
            Key::SubOffset => self.sub_offset.to_string(),
            Key::SubUseMargins => flag_text(self.sub_use_margins).into(),
            Key::SubHdrNits => self.sub_hdr_nits.to_string(),
            Key::SubSecondaryMode => self.sub_secondary_mode.name().into(),
            Key::SubSecondaryStyle => self
                .sub_secondary_style
                .as_deref()
                .map_or_else(String::new, crate::sub_style::escape),
            Key::SubStripSdh => flag_text(self.sub_strip_sdh).into(),
            Key::AutoplayNext => flag_text(self.autoplay_next).into(),
            Key::KeepOpen => flag_text(self.keep_open).into(),
            Key::Volume => self.volume.to_string(),
            Key::NightMode => flag_text(self.night_mode).into(),
            Key::Resume => flag_text(self.resume).into(),
            Key::ClickPause => flag_text(self.click_pause).into(),
            Key::StillLock => flag_text(self.still_lock).into(),
            Key::Pacing => match self.pacing {
                crate::pacing::Mode::Auto => "auto",
                crate::pacing::Mode::Nearest => "nearest",
                crate::pacing::Mode::Exact => "exact",
            }
            .into(),
            Key::Interp => self.interp.name().into(),
            Key::SteadyOversample => if self.steady_oversample {
                "auto"
            } else {
                "off"
            }
            .into(),
            Key::CadenceDedup => if self.cadence_dedup { "auto" } else { "off" }.into(),
            Key::Deinterlace => if self.deinterlace { "auto" } else { "off" }.into(),
            Key::UiLang => self.ui_lang.map_or("auto", |l| l.code()).into(),
            Key::SubStyle => crate::sub_style::escape(&self.sub_style),
            Key::SubStyleAss => if self.sub_style_ass { "on" } else { "off" }.into(),
            Key::AutoUpdate => flag_text(self.auto_update).into(),
        }
    }

    /// How many choices `key` offers in the panel, in its order; 0 for the language lists.
    pub fn choices(key: Key) -> usize {
        match key {
            Key::AudioLang
            | Key::SubLang
            | Key::SubStyle
            | Key::SubSecondaryStyle
            | Key::SubScale
            | Key::SubOffset
            | Key::Volume => 0,
            Key::SubSize | Key::ImageDeband | Key::SubHdrNits | Key::SubSecondaryMode => 3,
            Key::Interp | Key::ImageNeural | Key::UiLang => 4,
            Key::ImageQuality => IMAGE_STEPS,
            _ => 2,
        }
    }

    /// The choice of `key` now on, in the panel's order (on before off, auto before never,
    /// small to large, bottom before top).
    pub fn active(&self, key: Key) -> usize {
        let off = |on: bool| usize::from(!on);
        match key {
            Key::AudioLang
            | Key::SubLang
            | Key::SubStyle
            | Key::SubSecondaryStyle
            | Key::SubScale
            | Key::SubOffset
            | Key::Volume => 0,
            // The image ladder: Original, Basic, Without bands, Restored, Redrawn. A hand-edited
            // mix lands on the step its network and debanding say.
            Key::ImageQuality => match (self.image_quality, self.image_neural) {
                (false, _) => 0,
                (true, crate::neural::NeuralKey::Off) => [3, 2, 1][self.active(Key::ImageDeband)],
                (true, _) => 4,
            },
            // Complete, bands only, off. shortcut: a hand-edited mix shows as bands only (with
            // debanding) or off (without), until the panel sets the row again.
            Key::ImageDeband => match (self.image_deband, self.restore_extras()) {
                (true, true) => 0,
                (true, false) => 1,
                (false, _) => 2,
            },
            Key::ImageClean => off(self.image_clean),
            Key::ImageDering => off(self.image_dering),
            Key::ImageDenoise => off(self.image_denoise),
            Key::ImageGrainGuard => off(self.image_grain_guard),
            Key::ImageEdgeUpscale => off(self.image_edge_upscale),
            Key::ImageNeural => self.image_neural as usize,
            Key::ImageGrain => off(self.image_grain),
            Key::ImageChromaGuided => off(self.image_chroma_guided),
            Key::HdrOutput => off(self.hdr_output),
            Key::MeasurePeak => off(self.measure_peak),
            Key::Hwdec => off(self.hwdec),
            Key::SubSize => self.sub_size as usize,
            Key::SubPosition => self.sub_position as usize,
            Key::SubUseMargins => off(self.sub_use_margins),
            Key::SubHdrNits => match self.sub_hdr_nits {
                ..=124 => 0,
                125..=176 => 1,
                _ => 2,
            },
            Key::SubSecondaryMode => self.sub_secondary_mode as usize,
            Key::SubStripSdh => off(self.sub_strip_sdh),
            Key::AutoplayNext => off(self.autoplay_next),
            Key::KeepOpen => off(self.keep_open),
            Key::NightMode => off(self.night_mode),
            Key::Resume => off(self.resume),
            Key::ClickPause => off(self.click_pause),
            Key::StillLock => off(self.still_lock),
            Key::Pacing => usize::from(self.pacing != crate::pacing::Mode::Auto),
            Key::Interp => INTERP.iter().position(|m| *m == self.interp).unwrap_or(0),
            Key::SteadyOversample => off(self.steady_oversample),
            Key::CadenceDedup => off(self.cadence_dedup),
            Key::Deinterlace => off(self.deinterlace),
            Key::UiLang => self.ui_lang.unwrap_or_else(crate::ui::UiLang::from_env) as usize,
            Key::SubStyleAss => off(self.sub_style_ass),
            Key::AutoUpdate => off(self.auto_update),
        }
    }

    /// Sets `key` to its choice `index`, in the order of [`Settings::active`]. Out of range
    /// and the language lists change nothing.
    pub fn choose(&mut self, key: Key, index: usize) {
        if index >= Settings::choices(key) {
            return;
        }
        let on = index == 0;
        match key {
            Key::AudioLang
            | Key::SubLang
            | Key::SubStyle
            | Key::SubSecondaryStyle
            | Key::SubScale
            | Key::SubOffset
            | Key::Volume => {}
            Key::ImageQuality => {
                // Original only turns the image graph off: going back keeps the rest.
                self.image_quality = index > 0;
                if index > 0 {
                    self.choose(Key::ImageDeband, [2, 1, 0, 0][index - 1]);
                    use crate::neural::NeuralKey;
                    self.image_neural = match (index, self.image_neural) {
                        (4, NeuralKey::Off) => NeuralKey::Auto,
                        (4, kept) => kept,
                        _ => NeuralKey::Off,
                    };
                }
            }
            Key::ImageDeband => {
                self.image_deband = index < 2;
                self.image_clean = index == 0;
                self.image_grain = index == 0;
                self.image_chroma_guided = index == 0;
                self.image_dering = index == 0;
                self.image_grain_guard = index == 0;
            }
            Key::ImageClean => self.image_clean = on,
            Key::ImageDering => self.image_dering = on,
            Key::ImageDenoise => self.image_denoise = on,
            Key::ImageGrainGuard => self.image_grain_guard = on,
            Key::ImageEdgeUpscale => self.image_edge_upscale = on,
            Key::ImageNeural => {
                use crate::neural::NeuralKey::*;
                self.image_neural = [Off, Auto, Anime, Film][index]
            }
            Key::ImageGrain => self.image_grain = on,
            Key::ImageChromaGuided => self.image_chroma_guided = on,
            Key::HdrOutput => self.hdr_output = on,
            Key::MeasurePeak => self.measure_peak = on,
            Key::Hwdec => self.hwdec = on,
            Key::SubSize => {
                self.sub_size = [SubSize::Small, SubSize::Medium, SubSize::Large][index]
            }
            Key::SubPosition => self.sub_position = [SubPosition::Bottom, SubPosition::Top][index],
            Key::SubUseMargins => self.sub_use_margins = on,
            Key::SubHdrNits => self.sub_hdr_nits = [100, 150, 203][index],
            Key::SubSecondaryMode => {
                use SubSecondaryMode::*;
                self.sub_secondary_mode = [Same, Smaller, Subtle][index];
            }
            Key::SubStripSdh => self.sub_strip_sdh = on,
            Key::AutoplayNext => self.autoplay_next = on,
            Key::KeepOpen => self.keep_open = on,
            Key::NightMode => self.night_mode = on,
            Key::Resume => self.resume = on,
            Key::ClickPause => self.click_pause = on,
            Key::StillLock => self.still_lock = on,
            Key::Pacing => {
                self.pacing = [crate::pacing::Mode::Auto, crate::pacing::Mode::Nearest][index]
            }
            Key::Interp => self.interp = INTERP[index],
            Key::SteadyOversample => self.steady_oversample = on,
            Key::CadenceDedup => self.cadence_dedup = on,
            Key::Deinterlace => self.deinterlace = on,
            Key::UiLang => self.ui_lang = Some(crate::ui::UiLang::ALL[index]),
            Key::SubStyleAss => self.sub_style_ass = on,
            Key::AutoUpdate => self.auto_update = on,
        }
    }

    /// Cleanup, grain, guided chroma, contour and grain guard all on: the complete restoration.
    fn restore_extras(&self) -> bool {
        self.image_clean
            && self.image_grain
            && self.image_chroma_guided
            && self.image_dering
            && self.image_grain_guard
    }

    /// The keys a change of `key` in the panel writes: the restoration row writes all six, the
    /// image ladder those and the image graph and network.
    pub fn written(key: Key) -> Vec<Key> {
        match key {
            Key::ImageQuality => [Key::ImageQuality, Key::ImageNeural]
                .into_iter()
                .chain(Settings::written(Key::ImageDeband))
                .collect(),
            Key::ImageDeband => vec![
                Key::ImageDeband,
                Key::ImageClean,
                Key::ImageGrain,
                Key::ImageChromaGuided,
                Key::ImageDering,
                Key::ImageGrainGuard,
            ],
            _ => vec![key],
        }
    }

    /// Puts language `code` first in the audio or subtitle list, with every code that names
    /// the same language, keeping the rest in order.
    /// The track languages a file opens with.
    pub fn preferences(&self) -> crate::tracks::Preferences {
        crate::tracks::Preferences {
            audio: self.audio_lang.clone(),
            subtitle: self.sub_lang.clone(),
        }
    }
    pub fn prefer(&mut self, key: Key, code: &str) {
        let list = match key {
            Key::AudioLang => &mut self.audio_lang,
            Key::SubLang => &mut self.sub_lang,
            _ => return,
        };
        *list = promote(list, code);
    }
}

/// What a language code stands for, the one grouping of the panel and the saved order: its
/// name (`pob`, `pt` and `por` are all Português), or the code when the player has no name.
pub fn group(code: &str) -> String {
    let code = code.trim().to_lowercase();
    // The Portuguese name is only the grouping's identity: it does not follow the interface.
    crate::ui::data::language_name(&code, crate::ui::UiLang::Pt)
        .unwrap_or_else(|| crate::tracks::canonical(&code).into_owned())
}

/// `list` with the codes of `code`'s language moved to the front, in their order; a language
/// not in the list goes in first.
pub fn promote(list: &[String], code: &str) -> Vec<String> {
    let language = group(code);
    let (mut first, rest): (Vec<String>, Vec<String>) =
        list.iter().cloned().partition(|c| group(c) == language);
    if first.is_empty() {
        first.push(code.to_lowercase());
    }
    first.extend(rest);
    first
}

/// The languages of a preference list in order, once each, by their first code.
pub fn languages(list: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for code in list {
        let language = group(code);
        if !seen.contains(&language) {
            seen.push(language);
            out.push(code.clone());
        }
    }
    out
}

/// `<prefix>/share/rpv/rpv.conf` beside the executable's `bin` directory.
pub fn packaged_path_for(exe: Option<&Path>) -> Option<PathBuf> {
    let bin = exe?.parent()?;
    let prefix = bin.parent()?;
    Some(prefix.join("share/rpv/rpv.conf"))
}

/// Optional packaged base configuration beside the running binary.
pub fn packaged_path() -> Option<PathBuf> {
    packaged_path_for(std::env::current_exe().ok().as_deref())
}

/// `rpv.conf` in the user's configuration folder.
pub fn path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|profile| PathBuf::from(profile).join(r"AppData\Roaming"))
        })
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("rpv/rpv.conf")
}

/// Replaces `to` with `from`, retrying transient Windows sharing/access violations caused by
/// antivirus scanners or concurrent readers briefly holding the file open.
pub fn atomic_rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..8u32 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && attempt < 7 => {
                    std::thread::sleep(std::time::Duration::from_millis(5u64 << attempt.min(5)));
                }
                Err(e) => return Err(e),
            }
        }
    }
    fs::rename(from, to)
}

/// `original` with each `(key, value)` set: the last line setting the key gets the new value
/// (its spacing and trailing comment stay), a key no line sets is appended. Every other byte
/// is kept.
pub fn rewrite(original: &str, changes: &[(Key, String)]) -> String {
    let lines: Vec<&str> = original.split_inclusive('\n').collect();
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    let mut missing = Vec::new();
    for (key, value) in changes {
        let last = lines
            .iter()
            .rposition(|l| setting(l).is_some_and(|(k, _)| k == *key));
        match last {
            Some(i) => out[i] = replace_value(lines[i], value),
            None => missing.push(format!("{}={value}", key.name())),
        }
    }
    let mut text = out.concat();
    if !missing.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        for line in missing {
            text.push_str(&line);
            text.push('\n');
        }
    }
    text
}

/// `line` (a `key=value` line, with its line ending) with `value` in place of its value.
fn replace_value(line: &str, value: &str) -> String {
    let body = line.trim_end_matches(['\n', '\r']);
    let ending = &line[body.len()..];
    let code_end = body.find('#').unwrap_or(body.len());
    let (code, comment) = body.split_at(code_end);
    let equals = code.find('=').expect("a setting line has '='");
    let (head, old) = code.split_at(equals + 1);
    let lead = &old[..old.len() - old.trim_start().len()];
    let trail = &old[old.trim_end().len()..];
    // `key=` followed directly by a comment keeps a space before it.
    let trail = if trail.is_empty() && !comment.is_empty() {
        " "
    } else {
        trail
    };
    format!("{head}{lead}{value}{trail}{comment}{ending}")
}

// Versions 0.4.0 to 1.0.0 seeded these four lines, and the player only rewrites a line whose
// setting changes, so finding them together means Camera with both settings never touched.
// Today's file has the two in the other order: Nearest and Off chosen there stay. Reading
// never writes the file.
fn camera_defaults(text: &str) -> std::borrow::Cow<'_, str> {
    for end in ["\n", "\r\n"] {
        let old = [
            "interp=camera",
            "pacing=nearest",
            "cadence-dedup=off",
            "sub-style=",
        ]
        .join(end);
        let new = [
            "interp=camera",
            "cadence-dedup=auto",
            "pacing=auto",
            "sub-style=",
        ]
        .join(end);
        if text.contains(&old) {
            return text.replacen(&old, &new, 1).into();
        }
    }
    text.into()
}

/// Writes `changes` into the file at `path`, creating it and its folder if needed. The file
/// is replaced atomically (a temporary file in the same folder, synced, then renamed over
/// it); on any failure the file on disk is left exactly as it was.
pub fn save(path: &Path, changes: &[(Key, String)]) -> io::Result<()> {
    replace(path, |original| {
        rewrite(&camera_defaults(original), changes)
    })
}

/// Replaces the file at `path` with `edit` of its text, atomically and in turn with other
/// players, as [`save`] does.
pub fn replace(path: &Path, edit: impl FnOnce(&str) -> String) -> io::Result<()> {
    replace_with(path, edit, atomic_rename, |dir| File::open(dir)?.sync_all())
}

/// Where a write to `path` lands: the end of its chain of links, even one that points at a
/// file not made yet, so a link (a dotfiles checkout) keeps pointing where it points.
fn link_target(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_owned();
    for _ in 0..40 {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => {
                let to = fs::read_link(&path)?;
                path = match path.parent() {
                    Some(dir) => dir.join(to),
                    None => to,
                };
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => return Ok(path),
        }
    }
    Err(io::Error::other("too many levels of links"))
}

#[cfg(test)]
fn save_with(
    path: &Path,
    changes: &[(Key, String)],
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    replace_with(
        path,
        |original| rewrite(original, changes),
        rename,
        sync_dir,
    )
}

fn replace_with(
    path: &Path,
    edit: impl FnOnce(&str) -> String,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let path = link_target(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no configuration folder"))?;
    fs::create_dir_all(parent)?;
    // Two players saving at once take turns on both Unix and Windows via a dedicated lock file.
    let lock_path = parent.join(".rpv-settings.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    lock.lock()?;
    let (original, permissions) = match fs::read(&path) {
        Ok(bytes) => (
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            Some(fs::metadata(&path)?.permissions()),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (String::new(), None),
        Err(e) => return Err(e),
    };
    let text = edit(&original);
    if text == original {
        return Ok(());
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".{}-{}-{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| -> io::Result<()> {
        file.write_all(text.as_bytes())?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return result;
    }
    // The new file is in place and whole; the folder's flush only makes the rename survive
    // a power cut, and the settings already hold.
    #[cfg(unix)]
    if let Err(e) = sync_dir(parent) {
        eprintln!(
            "rpv: {}: salvo sem confirmar a pasta no disco: {e}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = sync_dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cleanup_flag_defaults_off_and_preserves_file_syntax() {
        assert!(!super::Settings::default().image_clean);
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-clean = {value} # opt in\nimage-quality=yes\n");
            assert!(super::Settings::parse(&text).image_clean);
            let saved = super::rewrite(&text, &[(super::Key::ImageQuality, "no".into())]);
            assert!(saved.contains(&format!("image-clean = {value} # opt in\n")));
            assert!(super::Settings::parse(&saved).image_clean);
        }
        let s = super::Settings::parse("image-clean=yes\nimage-clean=no\nimage-clean=invalid");
        assert!(!s.image_clean);
    }
    #[test]
    fn cadence_dedup_defaults_off_and_reads_auto() {
        assert!(!super::Settings::default().cadence_dedup);
        assert!(super::Settings::parse("cadence-dedup = auto # 24 in 30").cadence_dedup);
        let s = super::Settings::parse("cadence-dedup=auto\ncadence-dedup=off\ncadence-dedup=x");
        assert!(!s.cadence_dedup);
        assert_eq!(
            super::Settings::default().value(super::Key::CadenceDedup),
            "off"
        );
    }
    #[test]
    fn deinterlace_defaults_auto_and_round_trips() {
        let mut s = super::Settings::default();
        assert!(s.deinterlace);
        assert_eq!(s.value(super::Key::Deinterlace), "auto");
        assert_eq!(s.active(super::Key::Deinterlace), 0);
        s.choose(super::Key::Deinterlace, 1);
        assert!(!s.deinterlace);
        assert_eq!(s.value(super::Key::Deinterlace), "off");
        assert_eq!(s.active(super::Key::Deinterlace), 1);
        let parsed = super::Settings::parse("deinterlace=off\ndeinterlace=bogus");
        assert!(!parsed.deinterlace);
        let parsed_on = super::Settings::parse("deinterlace = auto");
        assert!(parsed_on.deinterlace);
    }
    #[test]
    fn hdr_output_and_measure_peak_round_trip() {
        let mut s = super::Settings::default();
        assert!(s.hdr_output);
        assert_eq!(s.value(super::Key::HdrOutput), "auto");
        assert_eq!(s.active(super::Key::HdrOutput), 0);
        s.choose(super::Key::HdrOutput, 1);
        assert!(!s.hdr_output);
        assert_eq!(s.value(super::Key::HdrOutput), "off");
        assert_eq!(s.active(super::Key::HdrOutput), 1);
        assert!(!super::Settings::parse("hdr-output=off\nhdr-output=bogus").hdr_output);
        assert!(super::Settings::parse("hdr-output = auto").hdr_output);

        assert_eq!(super::Key::MeasurePeak.name(), "measure-peak");
        assert!(s.measure_peak);
        assert_eq!(s.value(super::Key::MeasurePeak), "auto");
        s.choose(super::Key::MeasurePeak, 1);
        assert!(!s.measure_peak);
        assert_eq!(s.value(super::Key::MeasurePeak), "off");
        s.choose(super::Key::MeasurePeak, 0);
        assert!(s.measure_peak);
        assert_eq!(s.value(super::Key::MeasurePeak), "auto");
    }
    #[test]
    fn dering_flag_defaults_off_and_preserves_file_syntax() {
        use super::{Key, Settings};
        assert!(!Settings::default().image_dering);
        assert_eq!(Key::from_name("image-dering"), Some(Key::ImageDering));
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-dering = {value} # opt in\nimage-quality=yes\n");
            assert!(Settings::parse(&text).image_dering);
            let saved = super::rewrite(&text, &[(Key::ImageQuality, "no".into())]);
            assert!(saved.contains(&format!("image-dering = {value} # opt in\n")));
            assert!(Settings::parse(&saved).image_dering);
        }
        assert!(
            !Settings::parse("image-dering=yes\nimage-dering=no\nimage-dering=invalid")
                .image_dering
        );
    }
    #[test]
    fn edge_upscale_flag_defaults_off_is_file_only_and_stays_out_of_the_restoration_row() {
        use super::{Key, Settings};
        assert!(!Settings::default().image_edge_upscale);
        assert_eq!(
            Key::from_name("image-edge-upscale"),
            Some(Key::ImageEdgeUpscale)
        );
        let text = "image-edge-upscale = yes # sharper\nimage-quality=yes\n";
        assert!(Settings::parse(text).image_edge_upscale);
        let saved = super::rewrite(text, &[(Key::ImageQuality, "no".into())]);
        assert!(saved.contains("image-edge-upscale = yes # sharper\n"));
        assert!(Settings::parse(&saved).image_edge_upscale);
        assert!(!Settings::written(Key::ImageDeband).contains(&Key::ImageEdgeUpscale));
    }
    #[test]
    fn denoise_flag_defaults_off_and_preserves_file_syntax() {
        use super::{Key, Settings};
        assert!(!Settings::default().image_denoise);
        assert_eq!(Key::from_name("image-denoise"), Some(Key::ImageDenoise));
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-denoise = {value} # opt in\nimage-quality=yes\n");
            assert!(Settings::parse(&text).image_denoise);
            let saved = super::rewrite(&text, &[(Key::ImageQuality, "no".into())]);
            assert!(saved.contains(&format!("image-denoise = {value} # opt in\n")));
            assert!(Settings::parse(&saved).image_denoise);
        }
        assert!(
            !Settings::parse("image-denoise=yes\nimage-denoise=no\nimage-denoise=invalid")
                .image_denoise
        );
    }
    #[test]
    fn grain_guard_flag_defaults_off_and_preserves_file_syntax() {
        use super::{Key, Settings};
        assert!(!Settings::default().image_grain_guard);
        assert_eq!(
            Key::from_name("image-grain-guard"),
            Some(Key::ImageGrainGuard)
        );
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-grain-guard = {value} # opt in\nimage-quality=yes\n");
            assert!(Settings::parse(&text).image_grain_guard);
            let saved = super::rewrite(&text, &[(Key::ImageQuality, "no".into())]);
            assert!(saved.contains(&format!("image-grain-guard = {value} # opt in\n")));
            assert!(Settings::parse(&saved).image_grain_guard);
        }
        assert!(
            !Settings::parse(
                "image-grain-guard=yes\nimage-grain-guard=no\nimage-grain-guard=invalid"
            )
            .image_grain_guard
        );
    }
    #[test]
    fn grain_flag_is_opt_in_and_preserves_file_syntax() {
        assert!(!super::Settings::default().image_grain);
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-grain={value} # opt in\n");
            assert!(super::Settings::parse(&text).image_grain);
            assert!(
                super::Settings::parse(&super::rewrite(
                    &text,
                    &[(super::Key::ImageQuality, "yes".into())]
                ))
                .image_grain
            );
        }
        assert!(!super::Settings::parse("image-grain=yes\nimage-grain=no").image_grain);
        assert_eq!(
            super::Key::from_name("image-grain"),
            Some(super::Key::ImageGrain)
        );
    }
    #[test]
    fn guided_chroma_is_opt_in_and_preserves_file_syntax() {
        assert!(!super::Settings::default().image_chroma_guided);
        assert_eq!(
            super::Key::from_name("image-chroma-guided"),
            Some(super::Key::ImageChromaGuided)
        );
        for value in ["yes", "true", "on", "1"] {
            let text = format!("image-chroma-guided = {value} # opt in\n");
            assert!(super::Settings::parse(&text).image_chroma_guided);
            let saved = super::rewrite(&text, &[(super::Key::ImageQuality, "yes".into())]);
            assert!(saved.contains(&text));
            assert!(super::Settings::parse(&saved).image_chroma_guided);
        }
        assert!(
            !super::Settings::parse(
                "image-chroma-guided=yes\nimage-chroma-guided=no\nimage-chroma-guided=invalid"
            )
            .image_chroma_guided
        );
    }
    #[test]
    fn the_image_ladder_is_one_choice_over_quality_restoration_and_network() {
        use crate::neural::NeuralKey;
        // Pedro's rpv.conf (24/11): the complete restoration, no network.
        let mine = Settings::parse(
            "image-quality=yes\nimage-deband=yes\nimage-clean=yes\nimage-grain=yes\n\
             image-chroma-guided=yes\nimage-dering=yes\nimage-denoise=yes\n\
             image-grain-guard=yes\naudio-lang=jpn,pt,eng,en\ninterp=all\n",
        );
        assert_eq!(mine.active(Key::ImageQuality), 3);
        let mut again = mine.clone();
        again.choose(Key::ImageQuality, 3);
        assert_eq!(again, mine);
        for step in 0..Settings::choices(Key::ImageQuality) {
            let mut s = mine.clone();
            s.choose(Key::ImageQuality, step);
            assert_eq!(s.active(Key::ImageQuality), step);
            let mut same = s.clone();
            same.choose(Key::ImageQuality, s.active(Key::ImageQuality));
            assert_eq!(same, s, "step {step}");
        }
        let mut s = mine.clone();
        s.choose(Key::ImageQuality, 4);
        assert_eq!(s.image_neural, NeuralKey::Auto);
        s.choose(Key::ImageNeural, 2);
        s.choose(Key::ImageQuality, 4);
        assert_eq!(
            s.image_neural,
            NeuralKey::Anime,
            "Redrawn keeps the chosen kind"
        );
        s.choose(Key::ImageQuality, 1);
        assert!(s.image_quality && !s.image_deband && s.image_neural == NeuralKey::Off);
        s.choose(Key::ImageQuality, 0);
        assert!(!s.image_quality && s.active(Key::ImageQuality) == 0);
        let written = Settings::written(Key::ImageQuality);
        assert_eq!(written.len(), 8);
        assert!(written.contains(&Key::ImageNeural) && written.contains(&Key::ImageGrainGuard));
        assert!(!written.contains(&Key::ImageDenoise));
    }
    #[test]
    fn restoration_presets_keep_image_denoise_opt_in_and_packaged_conf_is_clean() {
        let mut s = Settings::default();
        assert!(!s.image_denoise);
        s.choose(Key::ImageQuality, 3);
        assert!(!s.image_denoise);
        assert_eq!(s.active(Key::ImageQuality), 3);
        s.choose(Key::ImageQuality, 4);
        assert!(!s.image_denoise);
        assert_eq!(s.active(Key::ImageQuality), 4);
        s.choose(Key::ImageDeband, 0);
        assert!(!s.image_denoise);
        assert_eq!(s.active(Key::ImageDeband), 0);

        let packaged = Settings::parse(include_str!("../../../packaging/rpv.conf"));
        assert!(!packaged.image_denoise);
        assert!(!packaged.image_edge_upscale);
        assert!(packaged.image_quality && packaged.image_grain_guard);
        assert_eq!(packaged.active(Key::ImageQuality), 4);
        assert_eq!(packaged.interp, crate::interp::Mode::Camera);
        assert_eq!(packaged.audio_lang, Settings::default().audio_lang);
        assert!(packaged.auto_update);
    }
    #[test]
    fn camera_defaults_survive_install_and_upgrade_without_overriding_manual_choices() {
        let dir = folder("camera-defaults");
        let base = dir.join("base.conf");
        let user = dir.join("rpv.conf");
        let packaged_lf = include_str!("../../../packaging/rpv.conf").replace("\r\n", "\n");
        let packaged = packaged_lf.as_str();
        // The files seeded by 1.0.0 (0.4.0 differs only in the subtitle style) and by 0.3.0.
        let old = packaged.replace(
            "cadence-dedup=auto\npacing=auto\n",
            "pacing=nearest\ncadence-dedup=off\n",
        );
        let oldest = packaged.replace("pacing=auto\n", "");
        assert!(old != packaged && oldest != packaged);
        fs::write(&base, packaged).unwrap();
        let load = || Settings::load_with_base(Some(&base), &user).unwrap();
        let pair = |s: &Settings| (s.value(Key::Pacing), s.value(Key::CadenceDedup));
        let both = |pacing: &str, dedup: &str| (pacing.to_owned(), dedup.to_owned());

        assert_eq!(load().interp, crate::interp::Mode::Camera);
        assert_eq!(pair(&load()), both("auto", "auto"));
        for text in [
            packaged.to_owned(),
            oldest,
            old.clone(),
            old.replace("sub-style=Default", "sub-style=Crunchyroll"),
            old.replace('\n', "\r\n") + "ui-lang=en\n",
            old.replace("image-neural=auto", "image-neural=off") + "volume=80\n",
        ] {
            fs::write(&user, &text).unwrap();
            assert_eq!(pair(&load()), both("auto", "auto"), "{text}");
            assert_eq!(fs::read_to_string(&user).unwrap(), text);
            save(&user, &[(Key::Resume, "no".into())]).unwrap();
            assert_eq!(pair(&load()), both("auto", "auto"), "{text}");
            assert_eq!(text.contains("ui-lang=en"), load().ui_lang.is_some());

            // Going back to Nearest and Off by hand stays, in a new file or an upgraded one.
            save(&user, &[(Key::Pacing, "nearest".into())]).unwrap();
            save(&user, &[(Key::CadenceDedup, "off".into())]).unwrap();
            assert_eq!(pair(&load()), both("nearest", "off"), "{text}");
        }
        // One of the two already changed, or another motion mode: nothing moves.
        for (from, to, want) in [
            (
                "cadence-dedup=off",
                "cadence-dedup=auto",
                both("nearest", "auto"),
            ),
            ("pacing=nearest", "pacing=auto", both("auto", "off")),
            ("interp=camera", "interp=steady", both("nearest", "off")),
        ] {
            fs::write(&user, old.replace(from, to)).unwrap();
            assert_eq!(pair(&load()), want, "{to}");
        }
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn packaged_base_config_overlays_cleanly_under_user_config() {
        let dir = folder("base-overlay");
        let base = dir.join("base.conf");
        let user = dir.join("user.conf");
        fs::write(&base, "image-quality=yes\nauto-update=no\ninterp=camera\n").unwrap();

        // Missing user config inherits the packaged base (e.g. AUR auto-update=no).
        let inherited = Settings::load_with_base(Some(&base), &user).unwrap();
        assert!(inherited.image_quality);
        assert!(!inherited.auto_update);
        assert_eq!(inherited.interp, crate::interp::Mode::Camera);

        // User config overrides only the keys it mentions.
        fs::write(&user, "auto-update=yes\n").unwrap();
        let overlaid = Settings::load_with_base(Some(&base), &user).unwrap();
        assert!(overlaid.image_quality);
        assert!(overlaid.auto_update);
        assert_eq!(overlaid.interp, crate::interp::Mode::Camera);

        assert_eq!(
            packaged_path_for(Some(Path::new("/usr/bin/rpv"))),
            Some(PathBuf::from("/usr/share/rpv/rpv.conf"))
        );
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn restoration_row_sets_and_writes_all_its_keys() {
        use super::{Key, Settings};
        let mut s = Settings::parse("image-quality=yes\nimage-deband=yes\n");
        assert_eq!(s.active(Key::ImageDeband), 1);
        s.choose(Key::ImageDeband, 0);
        assert!(s.image_deband && s.image_clean && s.image_grain && s.image_chroma_guided);
        assert!(s.image_dering && s.image_grain_guard);
        assert!(!s.image_denoise && !s.image_edge_upscale);
        assert_eq!(s.active(Key::ImageDeband), 0);
        assert_eq!(Settings::written(Key::ImageDeband).len(), 6);
        // One of the row's keys turned off by hand: the row shows bands only.
        for key in [Key::ImageDering, Key::ImageGrainGuard] {
            let mut mixed = s.clone();
            mixed.choose(key, 1);
            assert_eq!(mixed.active(Key::ImageDeband), 1);
        }
        let mut bands = s.clone();
        bands.choose(Key::ImageDeband, 1);
        assert!(bands.image_deband);
        assert!(!bands.image_dering && !bands.image_denoise && !bands.image_grain_guard);
        let changes: Vec<_> = Settings::written(Key::ImageDeband)
            .into_iter()
            .map(|k| (k, s.value(k)))
            .collect();
        let saved = super::rewrite("image-quality=yes\nimage-deband=yes\n", &changes);
        assert_eq!(Settings::parse(&saved), s);
        s.choose(Key::ImageDeband, 2);
        assert!(!s.image_deband && !s.image_clean && !s.image_grain && !s.image_chroma_guided);
        assert!(!s.image_dering && !s.image_denoise && !s.image_grain_guard);
        assert_eq!(s.active(Key::ImageDeband), 2);
        assert_eq!(Settings::written(Key::Resume), [Key::Resume]);
        assert_eq!(Settings::written(Key::AutoUpdate), [Key::AutoUpdate]);
        assert!(Settings::default().auto_update);
        assert!(Settings::parse("").auto_update);
        assert!(Settings::parse("image-quality=yes\n").auto_update);
        let off = Settings::parse("auto-update=no\n");
        assert!(!off.auto_update);
        assert_eq!(off.value(Key::AutoUpdate), "no");
        assert_eq!(off.active(Key::AutoUpdate), 1);
    }
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rpv-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const FILE: &str = "# rpv\n\
        audio-lang=jpn,ja,por,pt  # first wins\n\
        \n\
        osd-font = Newsreader\n\
        sub-size=small\r\n\
        sub-size = large # the one that counts\n\
        \tunknown=1\n\
        hwdec=auto";

    #[test]
    fn reading_takes_the_last_line_and_ignores_unknown_values_and_keys() {
        let s = Settings::parse(FILE);
        assert_eq!(s.audio_lang, ["jpn", "ja", "por", "pt"]);
        assert_eq!(s.sub_size, SubSize::Large);
        assert!(s.hwdec && !s.image_quality && s.autoplay_next && s.resume);
        let s = Settings::parse("image-quality=on\nresume=0\nautoplay-next=maybe\nhwdec=no");
        assert!(s.image_quality && !s.resume && s.autoplay_next && !s.hwdec);
        assert!(s.click_pause);
        let mut s = Settings::parse("click-pause=no");
        assert!(!s.click_pause);
        assert_eq!(s.active(Key::ClickPause), 1);
        assert_eq!(s.value(Key::ClickPause), "no");
        s.choose(Key::ClickPause, 0);
        assert!(s.click_pause);
        assert_eq!(s.active(Key::ClickPause), 0);
        assert_eq!(s.value(Key::ClickPause), "yes");
        assert_eq!(Settings::written(Key::ClickPause), [Key::ClickPause]);
    }

    #[test]
    fn a_save_changes_only_the_lines_of_the_changed_keys_byte_for_byte() {
        let changes = [
            (Key::SubSize, "medium".to_owned()),
            (Key::AudioLang, "por,pt,jpn,ja".to_owned()),
            (Key::Hwdec, "no".to_owned()),
        ];
        let text = rewrite(FILE, &changes);
        let before: Vec<&str> = FILE.split_inclusive('\n').collect();
        let after: Vec<&str> = text.split_inclusive('\n').collect();
        assert_eq!(after.len(), before.len());
        // Only the last sub-size line, the audio line and hwdec changed; the earlier repeat,
        // comments, the blank line, unknown keys and the CRLF ending stay as they were.
        let changed: Vec<usize> = (0..before.len())
            .filter(|&i| before[i] != after[i])
            .collect();
        assert_eq!(changed, [1, 5, 7]);
        assert_eq!(after[1], "audio-lang=por,pt,jpn,ja  # first wins\n");
        assert_eq!(after[4], "sub-size=small\r\n");
        assert_eq!(after[5], "sub-size = medium # the one that counts\n");
        assert_eq!(after[7], "hwdec=no");
        assert_eq!(Settings::parse(&text).sub_size, SubSize::Medium);
        // Writing what is already there is the same file.
        assert_eq!(rewrite(&text, &changes), text);
    }

    #[test]
    fn a_key_the_file_lacks_is_appended_on_its_own_line() {
        assert_eq!(
            rewrite("hwdec=auto", &[(Key::Resume, "no".into())]),
            "hwdec=auto\nresume=no\n"
        );
        assert_eq!(
            rewrite("# only a comment\n", &[(Key::SubPosition, "top".into())]),
            "# only a comment\nsub-position=top\n"
        );
        assert_eq!(rewrite("", &[(Key::Resume, "no".into())]), "resume=no\n");
        // A commented-out setting is a comment, not the key.
        assert_eq!(
            rewrite("#resume=yes\n", &[(Key::Resume, "no".into())]),
            "#resume=yes\nresume=no\n"
        );
        assert_eq!(
            rewrite("resume=# empty\n", &[(Key::Resume, "no".into())]),
            "resume=no # empty\n"
        );
    }

    #[test]
    fn saving_round_trips_and_creates_a_missing_file_and_folder() {
        let dir = folder("roundtrip");
        let path = dir.join("rpv/rpv.conf");
        save(&path, &[(Key::SubSize, "large".into())]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "sub-size=large\n");
        fs::write(&path, FILE).unwrap();
        save(
            &path,
            &[
                (Key::AutoplayNext, "no".into()),
                (Key::SubSize, "small".into()),
            ],
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&FILE[..FILE.rfind("sub-size = large").unwrap()]));
        assert!(text.contains("sub-size = small # the one that counts\n\tunknown=1\nhwdec=auto\n"));
        assert!(text.ends_with("hwdec=auto\nautoplay-next=no\n"));
        let s = Settings::load(&path).unwrap();
        assert!(!s.autoplay_next && s.sub_size == SubSize::Small);
        // No temporary file is left behind (only rpv.conf and the portable lock file).
        let names: Vec<_> = fs::read_dir(dir.join("rpv"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != ".rpv-settings.lock")
            .collect();
        assert_eq!(names, ["rpv.conf"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_file_stays_a_link() {
        let dir = folder("link");
        let real = dir.join("dotfiles.conf");
        fs::write(&real, "# mine\n").unwrap();
        let link = dir.join("rpv.conf");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save(&link, &[(Key::Resume, "no".into())]).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "# mine\nresume=no\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_rename_leaves_the_file_whole_and_no_temporary_behind() {
        let dir = folder("rename");
        let path = dir.join("rpv.conf");
        fs::write(&path, FILE).unwrap();
        let error = save_with(
            &path,
            &[(Key::Resume, "no".into())],
            |_, _| Err(io::Error::other("disk full")),
            |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "disk full");
        assert_eq!(fs::read_to_string(&path).unwrap(), FILE);
        assert_eq!(
            fs::read_dir(&dir)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name() != ".rpv-settings.lock")
                .count(),
            1
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_write_permission_leaves_the_file_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("readonly");
        let path = dir.join("rpv.conf");
        fs::write(&path, FILE).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        // Root writes anyway; the check means something only for a normal user.
        let writable = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("probe"))
            .is_ok();
        let result = save(&path, &[(Key::Resume, "no".into())]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read_to_string(&path).unwrap(), FILE);
            assert_eq!(
                fs::read_dir(&dir)
                    .unwrap()
                    .filter(|e| e.as_ref().unwrap().file_name() != ".rpv-settings.lock")
                    .count(),
                1
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn neural_key_defaults_off_parses_its_four_words_and_round_trips() {
        use crate::neural::NeuralKey;
        assert_eq!(Settings::default().image_neural, NeuralKey::Off);
        assert_eq!(Key::from_name("image-neural"), Some(Key::ImageNeural));
        for (word, key) in [
            ("off", NeuralKey::Off),
            ("auto", NeuralKey::Auto),
            ("anime", NeuralKey::Anime),
            ("film", NeuralKey::Film),
        ] {
            let s = Settings::parse(&format!(
                "image-neural = {word} # opt in\nimage-quality=yes\n"
            ));
            assert_eq!(s.image_neural, key);
            assert_eq!(s.active(Key::ImageNeural), key as usize);
            assert_eq!(
                Settings::parse(&format!("image-neural={}", s.value(Key::ImageNeural)))
                    .image_neural,
                key
            );
        }
        // A word the player does not know keeps the earlier value.
        let s = Settings::parse("image-neural=anime\nimage-neural=loud");
        assert_eq!(s.image_neural, NeuralKey::Anime);
        assert_eq!(Settings::choices(Key::ImageNeural), 4);
    }

    #[test]
    fn interp_defaults_to_steady_and_the_key_order_round_trips() {
        use crate::interp::Mode;
        let mut s = Settings::default();
        assert_eq!(s.interp, Mode::Steady);
        // The `u` key picks the next choice: steady, camera, all, off, steady.
        for want in [Mode::Camera, Mode::All, Mode::Off, Mode::Steady] {
            s.choose(
                Key::Interp,
                (s.active(Key::Interp) + 1) % Settings::choices(Key::Interp),
            );
            assert_eq!(s.interp, want);
            let read = Settings::parse(&format!("interp={}", s.value(Key::Interp)));
            assert_eq!(read.interp, want);
        }
        assert_eq!(Settings::parse("interp=off").interp, Mode::Off);
    }

    #[test]
    fn the_interface_language_is_auto_until_chosen_and_round_trips() {
        use crate::ui::UiLang;
        assert_eq!(Settings::default().ui_lang, None);
        assert_eq!(Settings::default().value(Key::UiLang), "auto");
        for lang in UiLang::ALL {
            let mut s = Settings::default();
            s.choose(Key::UiLang, lang as usize);
            assert_eq!(s.ui_lang, Some(lang));
            assert_eq!(s.active(Key::UiLang), lang as usize);
            let read = Settings::parse(&format!("ui-lang = {}", s.value(Key::UiLang)));
            assert_eq!(read.ui_lang, Some(lang));
        }
        assert_eq!(Settings::parse("ui-lang=ja\nui-lang=auto").ui_lang, None);
        assert_eq!(Settings::parse("ui-lang=JA").ui_lang, Some(UiLang::Ja));
        // An unknown value leaves what was there.
        assert_eq!(
            Settings::parse("ui-lang=ja\nui-lang=klingon").ui_lang,
            Some(UiLang::Ja)
        );
        let text = rewrite("hwdec=auto\n", &[(Key::UiLang, "en".into())]);
        assert_eq!(text, "hwdec=auto\nui-lang=en\n");
        // The grouping of language codes does not change with the interface.
        assert_eq!(group("pob"), group("por"));
        assert_eq!(promote(&["eng".into(), "pt".into()], "pob"), ["pt", "eng"]);
    }

    #[test]
    fn choices_follow_the_panel_order_and_languages_move_first_with_their_aliases() {
        let mut s = Settings::default();
        assert_eq!(s.active(Key::SubSize), 1);
        s.choose(Key::SubSize, 2);
        assert_eq!(s.sub_size, SubSize::Large);
        s.choose(Key::ImageQuality, 0);
        assert!(!s.image_quality);
        s.choose(Key::Hwdec, 1);
        assert!(!s.hwdec && s.active(Key::Hwdec) == 1);
        s.choose(Key::Hwdec, 5);
        assert!(!s.hwdec);
        s.audio_lang = language_list("jpn,ja,por,pt,eng,en");
        s.prefer(Key::AudioLang, "pt");
        assert_eq!(s.value(Key::AudioLang), "por,pt,jpn,ja,eng,en");
        assert_eq!(languages(&s.audio_lang), ["por", "jpn", "eng"]);
        s.prefer(Key::AudioLang, "deu");
        assert_eq!(s.audio_lang[..2], ["deu", "por"]);
        assert_eq!(
            Settings::parse(&format!("audio-lang={}", s.value(Key::AudioLang))).audio_lang,
            s.audio_lang
        );
        for key in Key::ALL {
            let written = Settings::parse(&format!("{}={}", key.name(), s.value(key)));
            assert_eq!(written.value(key), s.value(key), "{key:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_not_made_yet_stays_a_link_and_makes_the_file() {
        let dir = folder("dangling");
        let link = dir.join("rpv.conf");
        std::os::unix::fs::symlink("dotfiles/rpv.conf", &link).unwrap();
        fs::create_dir(dir.join("dotfiles")).unwrap();
        save(&link, &[(Key::Resume, "no".into())]).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(dir.join("dotfiles/rpv.conf")).unwrap(),
            "resume=no\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_that_will_not_flush_after_the_rename_still_counts_as_saved() {
        let dir = folder("dirsync");
        let path = dir.join("rpv.conf");
        fs::write(&path, "# mine\n").unwrap();
        save_with(
            &path,
            &[(Key::Resume, "no".into())],
            |from, to| fs::rename(from, to),
            |_| Err(io::Error::other("EIO")),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "# mine\nresume=no\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_language_moves_first_with_every_code_the_panel_shows_under_its_name() {
        let list = language_list("eng,en,spa,es,pob,pt");
        assert_eq!(
            promote(&list, "es"),
            ["spa", "es", "eng", "en", "pob", "pt"]
        );
        assert_eq!(
            promote(&list, "pt"),
            ["pob", "pt", "eng", "en", "spa", "es"]
        );
        assert_eq!(languages(&list), ["eng", "spa", "pob"]);
        // A code without a name groups by itself.
        assert_eq!(promote(&language_list("eng,tlh"), "tlh"), ["tlh", "eng"]);
    }

    #[test]
    fn utf8_bom_is_stripped_and_portable_lock_file_is_created() {
        let parsed = Settings::parse("\u{feff}resume=no\nhwdec=no\n");
        assert!(!parsed.resume);
        assert!(!parsed.hwdec);
        let dir = folder("bom-lock");
        let path = dir.join("rpv.conf");
        fs::write(&path, "\u{feff}resume=yes\n").unwrap();
        save_with(
            &path,
            &[(Key::Resume, "no".into())],
            |from, to| fs::rename(from, to),
            |_| Ok(()),
        )
        .unwrap();
        assert!(dir.join(".rpv-settings.lock").exists());
        assert!(!Settings::parse(&fs::read_to_string(&path).unwrap()).resume);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn night_mode_defaults_off_and_round_trips() {
        let defaults = Settings::default();
        assert!(!defaults.night_mode);
        let parsed = Settings::parse("night-mode=yes\n");
        assert!(parsed.night_mode);
        assert_eq!(parsed.value(Key::NightMode), "yes");
        let off = Settings::parse(&format!("night-mode={}", defaults.value(Key::NightMode)));
        assert!(!off.night_mode);
    }

    #[test]
    fn subtitle_polish_keys_parse_clamp_and_round_trip() {
        assert_eq!(Key::ALL.len(), 40);
        let parsed = Settings::parse(
            "sub-scale=999\nsub-offset=-99\nsub-use-margins=yes\nsub-hdr-nits=900\nsub-secondary-mode=subtle\nsub-secondary-style=Classic\nsub-strip-sdh=yes\n",
        );
        assert_eq!(parsed.sub_scale, 200);
        assert_eq!(parsed.sub_offset, -20);
        assert!(parsed.sub_use_margins);
        assert_eq!(parsed.sub_hdr_nits, 400);
        assert_eq!(parsed.sub_secondary_mode, SubSecondaryMode::Subtle);
        assert_eq!(parsed.sub_secondary_style.as_deref(), Some("Classic"));
        assert!(parsed.sub_strip_sdh);
        for key in [
            Key::SubScale,
            Key::SubOffset,
            Key::SubUseMargins,
            Key::SubHdrNits,
            Key::SubSecondaryMode,
            Key::SubSecondaryStyle,
            Key::SubStripSdh,
        ] {
            let round = Settings::parse(&format!("{}={}", key.name(), parsed.value(key)));
            assert_eq!(round.value(key), parsed.value(key), "{key:?}");
        }
    }
}
