//! What the interface shows, and how times, clocks and languages are written.

use super::episode::Episode;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub start: f64,
    pub name: String,
}

/// A wall-clock time of day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ClockTime {
    pub hour: u8,
    pub minute: u8,
}

impl ClockTime {
    /// The time `seconds` after this one, truncated to the minute.
    pub fn after(self, seconds: f64) -> ClockTime {
        let now = u64::from(self.hour) * 3600 + u64::from(self.minute) * 60;
        let then = (now + seconds.max(0.0) as u64) / 60 % (24 * 60);
        ClockTime {
            hour: (then / 60) as u8,
            minute: (then % 60) as u8,
        }
    }
    pub fn text(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
    /// Local time of day now, from the system's time zone.
    #[cfg(windows)]
    pub fn now() -> ClockTime {
        /// Win32 `SYSTEMTIME`.
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(time: *mut SystemTime);
        }
        let mut time = SystemTime::default();
        // SAFETY: GetLocalTime only writes the structure it is given.
        unsafe { GetLocalTime(&mut time) };
        ClockTime {
            hour: time.hour as u8,
            minute: time.minute as u8,
        }
    }
    /// Local time of day now. Unix reads the time zone with `localtime_r`; elsewhere it is UTC.
    #[cfg(not(windows))]
    pub fn now() -> ClockTime {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        #[cfg(unix)]
        {
            let t = since as libc::time_t;
            // SAFETY: `tm` is plain data; localtime_r writes it and touches nothing shared.
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
                return ClockTime {
                    hour: tm.tm_hour as u8,
                    minute: tm.tm_min as u8,
                };
            }
        }
        ClockTime {
            hour: (since / 3600 % 24) as u8,
            minute: (since / 60 % 60) as u8,
        }
    }
}

/// One entry of the tracks panel.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackItem {
    /// The stream index; `None` is the "Sem legenda" entry.
    pub id: Option<u32>,
    /// Language, else track title: "Português".
    pub name: String,
    /// What tells tracks of one language apart: "Forçada", "Álamo AC3 2.0".
    pub detail: Option<String>,
    pub active: bool,
    /// Currently shown as the simultaneous secondary subtitle (white dot and "2" pill).
    pub secondary: bool,
    /// The subtitle file beside the video ("Arquivo externo").
    pub external: bool,
}

/// The stats overlay (`i`): the file, then the picture's path through its stages, top to bottom.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pipeline {
    pub file: String,
    pub stages: Vec<Stage>,
}

/// One stage of the picture's path.
#[derive(Clone, Debug, PartialEq)]
pub struct Stage {
    pub label: String,
    pub node: Node,
    /// What the stage does, or would do when off.
    pub value: Option<String>,
    pub detail: Option<String>,
    /// The restoration's cost per frame.
    pub cost: Option<Cost>,
    /// Why the player turned the stage off or down, in one phrase: the engine's own words when
    /// it has some. None for what the user turned off.
    pub why: Option<String>,
    /// The connector down to the next stage; none on the last.
    pub out: Option<Connector>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    /// Working on the picture.
    On,
    /// Off: a hollow ring.
    Off,
    /// Working, but below what was asked: a lit node inside a ring.
    Stepped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cost {
    pub text: String,
    /// The part of one refresh it takes.
    pub share: Option<f32>,
}

/// The picture rate between two stages: the dots' spacing, and dim after a stage that is off.
#[derive(Clone, Debug, PartialEq)]
pub struct Connector {
    pub text: Option<String>,
    pub per_second: Option<f64>,
    pub dim: bool,
}

/// Update status shown on the home screen and in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateUi {
    #[default]
    None,
    Checking,
    UpToDate,
    Available(String),
    Downloading(String, Option<u8>),
    Installing(String),
    Failed(crate::update::UpdateErrorKind),
}

/// Everything the interface draws that comes from the player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiData {
    pub episode: Episode,
    /// Episodes of the series in the folder.
    pub total: Option<u32>,
    pub position: f64,
    pub duration: Option<f64>,
    pub chapters: Vec<Chapter>,
    /// Active tracks, as "Português · Português".
    pub tracks: String,
    /// 0 to 150 (100 is unity gain; 101..=150 uses soft-limited boost).
    pub volume: u8,
    pub muted: bool,
    pub night_mode: bool,
    pub paused: bool,
    pub clock: ClockTime,
    pub fullscreen: bool,
    pub maximized: bool,
    /// Audio streams for the tracks panel and the audio notice.
    pub audio: Vec<TrackItem>,
    /// Codec and speaker layout of the selected stream, for the fallback notice.
    pub audio_fallback_detail: Option<String>,
    /// Subtitle streams and the closing "Sem legenda" entry.
    pub subtitles: Vec<TrackItem>,
    /// The stats overlay; filled only while it is open.
    pub info: Option<Pipeline>,
    /// The settings panel; filled only while it is open.
    pub settings: Option<SettingsView>,
    /// The next episode while its countdown runs (mockup 6).
    pub next: Option<NextUp>,
    /// The start screen, shown in place of the controls when the player opens without a file.
    pub home: Option<HomeView>,
    /// A file is being dragged over the window, with its episode once its name is known.
    pub dragging: Option<Option<Episode>>,
    /// The language the interface speaks.
    pub lang: super::text::UiLang,
    /// The desktop's scale factor; the floors of text, icons and targets grow with it.
    /// Under 1 counts as 1.
    pub scale_factor: f64,
    /// Release version baked into this build (`None` on local development builds).
    pub version: Option<String>,
    /// Live auto-update state shown on the start screen and in settings.
    pub update: UpdateUi,
    /// The measuring screen over the first video on a card not fitted yet.
    pub fit: Option<FitView>,
    /// True when the open media has no video stream (Audio Mode).
    pub audio_only: bool,
    /// Metadata and optional cover art shown in Audio Mode.
    pub audio_mode: Option<AudioModeView>,
    /// Clickable amber status chips for active non-default overrides.
    pub status_chips: Vec<StatusChip>,
    /// Filename of the last saved screenshot (keeps [`Notice`] `Copy`).
    pub screenshot_name: Option<String>,
    /// The A/B curtain: how far across it stands (`0.0..=1.0`) and the name of the picture
    /// at its right.
    pub ab_split: Option<(f32, &'static str)>,
}

/// Content displayed by the dedicated Audio Mode screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioModeView {
    pub cover: Option<super::draw::Picture>,
    pub title: String,
    pub subtitle: Option<String>,
    pub detail: Option<String>,
}

/// Action triggered when clicking an active override status chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChipAction {
    ResetSpeed,
    ResetSubDelay,
    ResetAudioDelay,
    ToggleLoop,
    ToggleNightMode,
    ToggleOnTop,
    ResetAspect,
    ExitAb,
}

/// One amber status pill representing an active temporary override.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusChip {
    pub label: String,
    pub action: ChipAction,
}

/// The measuring screen: the card's load as it is measured, the settings given up where they
/// fell, and the pair that fits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FitView {
    /// Seconds since the screen came up, a whole number of ticks.
    pub t: f32,
    /// Seconds between two samples of `trace`.
    pub tick: f32,
    /// The load, a share of the card's time per picture: 0.8 is the limit.
    pub trace: Vec<f32>,
    /// The choices given up: the sample they fell at, their setting and the choice.
    pub drops: Vec<(usize, crate::settings::Key, usize)>,
    /// Movement and image that fit, once found.
    pub settled: Option<(usize, usize)>,
    /// 0 to 1 from the fit to the video's start.
    pub hold: f32,
}

/// One file left unfinished, on the start screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recent {
    pub episode: Episode,
    /// Episodes of the series in the folder.
    pub total: Option<u32>,
    /// Where it was left, in seconds.
    pub position: f64,
    /// Known once the file has been read.
    pub duration: Option<f64>,
    /// The last frame seen of it, when the player kept one.
    pub picture: Option<super::draw::Picture>,
    /// True when this entry is the next episode queued after a finished one.
    pub up_next: bool,
}

/// The start screen: the files left unfinished, newest first; the newest is the picture
/// behind it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeView {
    pub recents: Vec<Recent>,
}

/// One language of the settings panel's preference lists.
#[derive(Clone, Debug, PartialEq)]
pub struct LanguageChoice {
    /// The code `rpv.conf` gets: "jpn".
    pub code: String,
    pub name: String,
    /// In the preference list (numbered), or only among the open file's tracks.
    pub ranked: bool,
}

/// Folder-level content memory state shown beneath the neural kind selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderContentUi {
    CanRemember,
    Remembered(crate::neural::Content),
}

/// Folder-level `sub-ass-on`/`sub-ass-off` memory state shown beneath `ApplyStyled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderSubAssUi {
    CanRemember,
    Remembered(bool),
}

/// What the settings panel shows (mockup 7).
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsView {
    /// Preferred audio languages in order, then the file's other audio languages.
    pub audio: Vec<LanguageChoice>,
    pub subtitle: Vec<LanguageChoice>,
    pub values: crate::settings::Settings,
    /// The engine refuses complete motion for this file (a restoration network runs).
    pub full_refused: bool,
    /// Every subtitle look, the player's own first; the active one is `values.sub_style`.
    pub looks: Vec<crate::sub_style::SubStyle>,
    /// The system's font families for the font list: the episode's attached ones first.
    pub families: Vec<String>,
    /// A styled subtitle track is on, so its look can be copied.
    pub can_copy: bool,
    /// Optional 1-click folder memory toggle beneath the neural kind choices.
    pub folder_content: Option<FolderContentUi>,
    /// Optional 1-click folder `sub-ass-on`/`sub-ass-off` toggle beneath `ApplyStyled`.
    pub folder_sub_ass: Option<FolderSubAssUi>,
}

/// The languages of `list`, then those of the file's `kind` streams that it lacks.
fn language_choices(
    list: &[String],
    streams: &[rpv_core::StreamInfo],
    kind: rpv_core::StreamKind,
    lang: UiLang,
) -> Vec<LanguageChoice> {
    use crate::settings::group;
    let mut choices: Vec<LanguageChoice> = Vec::new();
    for code in crate::settings::languages(list) {
        if let Some(name) = language_name(&code, lang) {
            choices.push(LanguageChoice {
                code,
                name,
                ranked: true,
            });
        }
    }
    for stream in streams.iter().filter(|s| s.kind == kind) {
        let Some(code) = stream.language.as_deref().map(str::to_lowercase) else {
            continue;
        };
        let Some(name) = language_name(&code, lang) else {
            continue;
        };
        if !choices.iter().any(|c| group(&c.code) == group(&code)) {
            choices.push(LanguageChoice {
                code,
                name,
                ranked: false,
            });
        }
    }
    choices
}

impl SettingsView {
    pub fn new(
        values: &crate::settings::Settings,
        streams: &[rpv_core::StreamInfo],
        lang: UiLang,
    ) -> Self {
        use rpv_core::StreamKind;
        Self {
            audio: language_choices(&values.audio_lang, streams, StreamKind::Audio, lang),
            subtitle: language_choices(&values.sub_lang, streams, StreamKind::Subtitle, lang),
            values: values.clone(),
            full_refused: false,
            looks: Vec::new(),
            families: Vec::new(),
            can_copy: false,
            folder_content: None,
            folder_sub_ass: None,
        }
    }
    /// The active look and where it is in [`SettingsView::looks`].
    pub fn look(&self) -> Option<(usize, &crate::sub_style::SubStyle)> {
        self.looks
            .iter()
            .enumerate()
            .find(|(_, l)| l.name == self.values.sub_style)
            .or_else(|| self.looks.first().map(|l| (0, l)))
    }
}

/// The episode a countdown opens, and the seconds left in quarter seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct NextUp {
    pub episode: Episode,
    pub remaining: f32,
}

impl UiData {
    /// When playback reaches the end at normal speed.
    pub fn ends_at(&self) -> Option<ClockTime> {
        self.duration
            .map(|d| self.clock.after((d - self.position).max(0.0)))
    }
    /// The chapter playing at `seconds`.
    pub fn chapter_at(&self, seconds: f64) -> Option<&Chapter> {
        self.chapters.iter().rev().find(|c| c.start <= seconds)
    }
}

/// `seconds` as `m:ss`, or `h:mm:ss` when `like` (the duration) reaches an hour. Minutes get
/// as many digits as the duration's, so "05:12 / 23:17" keeps one width while it runs.
pub fn time_text(seconds: f64, like: Option<f64>) -> String {
    let s = seconds.max(0.0).floor() as u64;
    let like = like.unwrap_or(seconds).max(seconds).max(0.0) as u64;
    if like >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else if like >= 600 {
        format!("{:02}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub use super::text::language_name;
use super::text::{Msg, UiLang};

/// A track's language as a phrase writes it: Portuguese puts it in lower case.
fn language_in_phrase(code: &Option<String>, lang: UiLang) -> Option<String> {
    let name = language_name(code.as_deref()?, lang)?;
    Some(match lang {
        UiLang::Pt => name.to_lowercase(),
        _ => name,
    })
}

/// "Japanese audio"; a track without a language goes by its title.
pub fn audio_text(code: &Option<String>, title: &Option<String>, lang: UiLang) -> Option<String> {
    language_in_phrase(code, lang)
        .map(|name| Msg::AudioIn.fill(lang, name))
        .or_else(|| title.clone())
}

/// "Japanese audio · Portuguese + English subtitles": the active audio and subtitles, each
/// said to be what it is. A track without a language goes by its title.
pub fn tracks_text(
    audio: Option<(&Option<String>, &Option<String>)>,
    subtitle: Option<(&Option<String>, &Option<String>)>,
    secondary_subtitle: Option<(&Option<String>, &Option<String>)>,
    lang: UiLang,
) -> String {
    let audio = audio.and_then(|(code, title)| audio_text(code, title, lang));
    let shown: Vec<_> = subtitle.into_iter().chain(secondary_subtitle).collect();
    let languages: Option<Vec<_>> = shown
        .iter()
        .map(|(code, _)| language_in_phrase(code, lang))
        .collect();
    let subtitles = if shown.is_empty() {
        Msg::NoSubtitles.text(lang).to_owned()
    } else if let Some(languages) = languages {
        Msg::SubtitlesIn.fill(lang, languages.join(" + "))
    } else {
        let name = |(code, title): &(&Option<String>, &Option<String>)| {
            code.as_deref()
                .and_then(|code| language_name(code, lang))
                .or_else(|| (*title).clone())
                .unwrap_or_else(|| Msg::Subtitles.text(lang).to_owned())
        };
        shown.iter().map(name).collect::<Vec<_>>().join(" + ")
    };
    audio
        .into_iter()
        .chain([subtitles])
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Hides the interface after the mouse rests.
pub const IDLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Which panel is open (drawn in U3 and U4; here the matching icon is underlined).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Panel {
    #[default]
    None,
    Tracks,
    Info,
    Settings,
    Help,
}

impl Panel {
    /// A panel over the picture: it shades it, keeps the controls up and takes the clicks. The
    /// stats overlay does none of that.
    pub fn holds_controls(self) -> bool {
        !matches!(self, Panel::None | Panel::Info)
    }
}

/// A quick notice at the right edge (mockup 3): what a key just changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Notice {
    /// Volume level, or "Mudo" while muted (`9`, `0`, `m`).
    Volume,
    /// The audio track now playing (`#`).
    Audio,
    /// The compatible track now playing after a preferred track could not be used.
    AudioFallback,
    /// The subtitle now shown, or "Sem legenda" (`j`, `v`).
    Subtitle,
    /// The secondary subtitle now shown, or "Sem legenda secundária" (`Alt+J`).
    SecondarySubtitle,
    /// A jump of this many seconds (the arrows).
    Seek(i32),
    /// A changed setting could not be written to `rpv.conf`.
    NotSaved,
    /// A changed setting could not be put to work; the previous one is back.
    NotApplied,
    /// A file could not be opened; the currently playing video stays intact.
    CannotOpen,
    /// Subtitle delay adjustment in milliseconds (`z`/`x`/`Shift+Z`).
    SubDelay(i32),
    /// Subtitle continuous scale percentage (`G`/`Shift+G`).
    SubScale(u16),
    /// Subtitle vertical offset percentage (`R`/`Shift+R`).
    SubOffset(i8),
    /// Audio delay adjustment in milliseconds (`Ctrl+-`/`Ctrl+=`/`Ctrl+0`).
    AudioDelay(i32),
    /// Playback speed in hundredths (`100` = `1.0×`, `[`/`]`/`Backspace`).
    Speed(u16),
    /// The interpolation mode `u` turned to; `None`: it cannot be built (image quality off).
    Interp(Option<crate::interp::Mode>),
    /// Dolby Vision Profile 5 (IPT-PQ-C2) is not decoded natively; colors may look wrong.
    DolbyVisionProfile5,
    /// A PNG screenshot was saved (filename read from [`UiData::screenshot_name`]).
    Screenshot,
    /// Single-file EOF loop toggled (`L`).
    Loop(bool),
    /// Night Mode audio compressor toggled.
    NightMode(bool),
    /// Always-on-top window flag toggled (`T`).
    OnTop(bool),
    /// Display aspect override cycled (`A`).
    Aspect(crate::display_shape::AspectOverride),
    /// A/B comparison toggled (`B` / `Shift+B`).
    Ab(bool),
    /// Controls bar pinned open toggled (`O`).
    HudPin(bool),
    /// Temporary playback overrides reset (`Ctrl+R`).
    Reset,
}

/// How long a notice stays on screen.
pub const NOTICE: std::time::Duration = std::time::Duration::from_millis(1500);
/// How long the floating update toast stays visible during playback before tucking away.
pub const UPDATE_TOAST: std::time::Duration = std::time::Duration::from_secs(12);

impl Notice {
    /// "+5 s", "−1 min": the jump of a [`Notice::Seek`].
    pub fn seek_text(seconds: i32, lang: UiLang) -> String {
        let sign = if seconds < 0 { '\u{2212}' } else { '+' };
        let magnitude = seconds.unsigned_abs();
        if magnitude >= 60 && magnitude.is_multiple_of(60) {
            format!("{sign}{}", Msg::SeekMinutes.fill(lang, magnitude / 60))
        } else {
            format!("{sign}{}", Msg::SeekSeconds.fill(lang, magnitude))
        }
    }

    /// "+100 ms", "−50 ms", "0 ms": compact numeric text for subtitle/audio delay notices.
    pub fn delay_text(ms: i32) -> String {
        if ms == 0 {
            "0 ms".into()
        } else if ms > 0 {
            format!("+{ms} ms")
        } else {
            format!("\u{2212}{} ms", ms.unsigned_abs())
        }
    }

    /// "1,25×" in Portuguese, "1.25×" in the other languages.
    pub fn speed_text(hundredths: u16, lang: UiLang) -> String {
        format!("{}×", lang.decimal(f64::from(hundredths) / 100.0, 2))
    }
}

/// How long the next episode waits at the end of one.
pub const COUNTDOWN: std::time::Duration = std::time::Duration::from_secs(10);

/// Countdown to the next episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Countdown {
    pub until: Instant,
    /// Time left while the player is paused: the countdown waits with it.
    pub held: Option<std::time::Duration>,
}

impl Countdown {
    /// A countdown of [`COUNTDOWN`] from `now`.
    pub fn start(now: Instant) -> Self {
        Self {
            until: now + COUNTDOWN,
            held: None,
        }
    }
    /// Stops the countdown while `paused`, and runs it on from where it stopped after.
    pub fn hold(&mut self, now: Instant, paused: bool) {
        match (paused, self.held) {
            (true, None) => self.held = Some(self.until.saturating_duration_since(now)),
            (false, Some(left)) => {
                self.until = now + left;
                self.held = None;
            }
            _ => {}
        }
    }
    /// Seconds left at `now`, rounded up to a quarter second: the picture changes four times
    /// a second, and 0 only once the time is up.
    pub fn remaining(&self, now: Instant) -> f32 {
        let left = self
            .held
            .unwrap_or_else(|| self.until.saturating_duration_since(now))
            .as_secs_f32();
        (left * 4.0).ceil() / 4.0
    }
    pub fn expired(&self, now: Instant) -> bool {
        self.held.is_none() && now >= self.until
    }
}

/// Interface state owned by the player loop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub visible_until: Option<Instant>,
    /// Cursor position in window pixels.
    pub hover: Option<(f32, f32)>,
    pub panel: Panel,
    pub notice: Option<(Notice, Instant)>,
    pub next: Option<Countdown>,
    /// The section open in a one-column panel (Tall and compact windows), in its order.
    pub section: u8,
    /// How far the open panel is scrolled, in window pixels; the layout keeps it in range.
    pub scroll: f32,
    /// The settings' page of subtitle looks.
    pub looks: LooksPage,
    /// How far the font list of that page is scrolled.
    pub font_scroll: f32,
    /// Live filter text typed while the font list is open.
    pub font_query: String,
    /// Input-method preedit text for the font filter.
    pub font_preedit: String,
    /// The new name being typed for the active look.
    pub name_edit: Option<NameEdit>,
    /// The floating update toast was dismissed with `×` for the rest of this session.
    pub update_dismissed: bool,
    /// Deadline until which the floating update toast stays shown over active playback.
    pub update_toast_until: Option<Instant>,
    /// True while the user pinned the controls bar visible (`O`).
    pub hud_pinned: bool,
}

/// The settings' page of subtitle looks, open from the subtitle section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LooksPage {
    #[default]
    Closed,
    Open,
    /// With the list of fonts beside the fields.
    Fonts,
}

/// The name field of a look being renamed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameEdit {
    pub text: String,
    /// The whole name is selected: what is typed replaces it.
    pub selected: bool,
    /// Text the input method is still composing, drawn after `text`.
    pub preedit: String,
}

impl NameEdit {
    pub fn new(name: &str) -> Self {
        NameEdit {
            text: name.to_owned(),
            selected: true,
            preedit: String::new(),
        }
    }
    /// Typed or committed text; line breaks and tabs never go in a name.
    pub fn insert(&mut self, typed: &str) {
        let typed: String = typed.chars().filter(|c| !c.is_control()).collect();
        if typed.is_empty() {
            return;
        }
        if std::mem::take(&mut self.selected) {
            self.text.clear();
        }
        self.text.push_str(&typed);
    }
    pub fn backspace(&mut self) {
        if std::mem::take(&mut self.selected) {
            self.text.clear();
        } else {
            self.text.pop();
        }
    }
}

impl UiState {
    /// The mouse moved to `at`: show the interface for [`IDLE`].
    pub fn moved(&mut self, at: (f32, f32), now: Instant) {
        self.hover = Some(at);
        self.visible_until = Some(now + IDLE);
    }
    /// Shown while the mouse moved recently, while paused, while pinned and while a panel is open.
    pub fn visible(&self, now: Instant, paused: bool) -> bool {
        paused
            || self.hud_pinned
            || self.panel.holds_controls()
            || self.visible_until.is_some_and(|t| now < t)
    }
    /// Shows `notice` for [`NOTICE`] from `now`, replacing the one on screen.
    pub fn notify(&mut self, notice: Notice, now: Instant) {
        self.notice = Some((notice, now + NOTICE));
    }
    /// The notice still on screen at `now`.
    pub fn notice_at(&self, now: Instant) -> Option<Notice> {
        self.notice
            .filter(|(_, until)| now < *until)
            .map(|(n, _)| n)
    }
    /// Reveals the floating update toast during playback for [`UPDATE_TOAST`].
    pub fn show_update_toast(&mut self, now: Instant) {
        self.update_toast_until = Some(now + UPDATE_TOAST);
    }
    /// Opens `panel`, or closes it when it is the open one.
    pub fn toggle(&mut self, panel: Panel) {
        self.panel = if self.panel == panel {
            Panel::None
        } else {
            panel
        };
        (self.section, self.scroll) = (0, 0.0);
        self.close_looks();
    }
    /// Closes any open panel and clears transient looks/font-search/rename state.
    pub fn close(&mut self) {
        self.panel = Panel::None;
        (self.section, self.scroll) = (0, 0.0);
        self.close_looks();
    }
    /// Opens section `section` of the one-column panel, at its top.
    pub fn open_section(&mut self, section: u8) {
        (self.section, self.scroll) = (section, 0.0);
        self.close_looks();
    }
    /// Opens the page of subtitle looks at its top, or the font list on it; `Closed` goes
    /// back to the settings.
    pub fn open_looks(&mut self, page: LooksPage) {
        if page == LooksPage::Closed {
            self.scroll = 0.0;
        } else if self.looks == LooksPage::Closed {
            // Below zero: the layout opens the list of looks at the active one.
            self.scroll = -1.0;
        }
        self.looks = page;
        // Below zero: the layout opens the list with the look's font in its middle.
        self.font_scroll = if page == LooksPage::Fonts { -1.0 } else { 0.0 };
        self.font_query.clear();
        self.font_preedit.clear();
        self.name_edit = None;
    }
    fn close_looks(&mut self) {
        (self.looks, self.font_scroll, self.name_edit) = (LooksPage::Closed, 0.0, None);
        self.font_query.clear();
        self.font_preedit.clear();
    }
    /// Esc on the page of looks: drops the name being typed, clears font search, closes the
    /// font list (returning straight to `Closed` on one-column layouts), then the page. `false`
    /// when there is nothing of it open.
    pub fn back_in(&mut self, one_column: bool) -> bool {
        if self.name_edit.take().is_some() {
            return true;
        }
        match self.looks {
            LooksPage::Closed => return false,
            LooksPage::Fonts if !self.font_query.is_empty() || !self.font_preedit.is_empty() => {
                self.font_query.clear();
                self.font_preedit.clear();
                self.font_scroll = -1.0;
            }
            LooksPage::Fonts if one_column => self.open_looks(LooksPage::Closed),
            LooksPage::Fonts => self.open_looks(LooksPage::Open),
            LooksPage::Open => self.open_looks(LooksPage::Closed),
        }
        true
    }
    /// Esc on the page of looks for multi-column layouts.
    pub fn back(&mut self) -> bool {
        self.back_in(false)
    }
    /// Scrolls the font list, which the layout shows scrolled by `now`, by `by` pixels
    /// within `max`.
    pub fn scroll_fonts_by(&mut self, now: f32, by: f32, max: f32) {
        let base = if self.font_scroll < 0.0 {
            now
        } else {
            self.font_scroll.min(max)
        };
        self.font_scroll = (base + by).clamp(0.0, max.max(0.0));
    }
    /// Scrolls the open panel by `by` pixels (down for more), within the `max` its layout gave.
    pub fn scroll_by(&mut self, by: f32, max: f32) {
        self.scroll = (self.scroll.min(max) + by).clamp(0.0, max.max(0.0));
    }
}

/// Short codec names: "H.264", "AC-3", "ASS".
pub fn codec_name(codec: &rpv_core::Codec) -> String {
    use rpv_core::Codec::*;
    match codec {
        H264 => "H.264",
        Hevc => "HEVC",
        Av1 => "AV1",
        Vp9 => "VP9",
        Vp8 => "VP8",
        Mpeg2 => "MPEG-2",
        Mpeg1 => "MPEG-1",
        Mpeg4Asp => "MPEG-4",
        Vc1 => "VC-1",
        Theora => "Theora",
        ProRes => "ProRes",
        Aac => "AAC",
        Ac3 => "AC-3",
        Eac3 => "E-AC-3",
        Dts => "DTS",
        TrueHd => "TrueHD",
        Flac => "FLAC",
        Opus => "Opus",
        Vorbis => "Vorbis",
        Mp2 => "MP2",
        Mp3 => "MP3",
        Alac => "ALAC",
        Pcm => "PCM",
        Ass => "ASS",
        Srt => "SRT",
        MovText => "TX3G",
        Pgs => "PGS",
        VobSub => "VobSub",
        WebVtt => "WebVTT",
        DvbSub => "DVB",
        Other(name) => return name.to_uppercase(),
    }
    .to_owned()
}

/// The video codec with the profile its configuration record names: "H.264 High 10".
pub fn video_codec(stream: &rpv_core::StreamInfo) -> String {
    use rpv_core::Codec;
    let e = &stream.extradata;
    let profile = match stream.codec {
        // avcC: version 1, then profile_idc.
        Codec::H264 if e.len() > 1 && e[0] == 1 => match e[1] {
            66 => Some("Baseline"),
            77 => Some("Main"),
            88 => Some("Extended"),
            100 => Some("High"),
            110 => Some("High 10"),
            122 => Some("High 4:2:2"),
            244 => Some("High 4:4:4"),
            _ => None,
        },
        // hvcC: version 1, then profile space, tier and profile_idc in the low five bits.
        Codec::Hevc if e.len() > 1 && e[0] == 1 => match e[1] & 0x1f {
            1 => Some("Main"),
            2 => Some("Main 10"),
            3 => Some("Main Still Picture"),
            4 => Some("RExt"),
            _ => None,
        },
        // av1C: marker and version 0x81, then seq_profile in the top three bits.
        Codec::Av1 if e.len() > 1 && e[0] == 0x81 => match e[1] >> 5 {
            0 => Some("Main"),
            1 => Some("High"),
            2 => Some("Professional"),
            _ => None,
        },
        _ => None,
    };
    let name = codec_name(&stream.codec);
    match profile {
        Some(profile) => format!("{name} {profile}"),
        None => name,
    }
}

/// Speaker layout of `channels`: "2.0", "5.1"; other counts as "3 canais".
pub fn channels_text(channels: u16, lang: UiLang) -> Option<String> {
    Some(match channels {
        0 => return None,
        1 => "1.0".to_owned(),
        2 => "2.0".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        n => Msg::Channels.fill(lang, n),
    })
}

/// The fallback notice's codec and speaker layout, such as "AC3 2.0".
pub fn audio_codec_detail(stream: &rpv_core::StreamInfo, lang: UiLang) -> String {
    let codec = if stream.codec == rpv_core::Codec::Ac3 {
        "AC3".to_owned()
    } else {
        codec_name(&stream.codec)
    };
    match channels_text(stream.channels, lang) {
        Some(layout) => format!("{codec} {layout}"),
        None => codec,
    }
}

/// The entries of the tracks panel for the streams of `kind`, with `active` marked.
///
/// Each entry reads as its language, with the region only where the file has that language in
/// two regions ("Português (Brasil)" beside "Português (Portugal)"); what the title says beyond
/// that ("Forçada", "SDH", "Original theatrical 4.0") is the detail, codec words left out.
/// Builds a concise label `(name, detail)` for an external subtitle sidecar file.
pub fn sidecar_label(
    path: &std::path::Path,
    video_stem: &str,
    lang: UiLang,
) -> (String, Option<String>) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()));
    let fstem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let suffix = if video_stem.is_empty() {
        ""
    } else {
        let lower_file = fstem.to_ascii_lowercase();
        let lower_stem = video_stem.to_ascii_lowercase();
        if lower_file.starts_with(&format!("{lower_stem}.")) {
            &fstem[video_stem.len() + 1..]
        } else {
            ""
        }
    };
    if !suffix.is_empty() {
        (suffix.to_owned(), ext)
    } else {
        (Msg::ExternalFile.text(lang).to_owned(), ext)
    }
}

/// Languages in `prefs` come first in that order, the rest alphabetically. Subtitles start with
/// discovered external sidecar files (`sidecars`: `(name, detail, active)`) and end with
/// "Sem legenda", active when no subtitle shows.
#[allow(clippy::too_many_arguments)]
pub fn track_items(
    streams: &[rpv_core::StreamInfo],
    kind: rpv_core::StreamKind,
    active: Option<u32>,
    secondary_active: Option<u32>,
    prefs: &[String],
    sidecars: &[(String, Option<String>, bool)],
    secondary_sidecar: Option<usize>,
    lang: UiLang,
) -> Vec<TrackItem> {
    let any_sidecar_active = subtitle_sidecar_active(kind, sidecars);
    use super::text::language_entry;
    use super::track_names::{Region, detail, fold, read};
    let subtitle = kind == rpv_core::StreamKind::Subtitle;
    let own: Vec<&rpv_core::StreamInfo> = streams.iter().filter(|s| s.kind == kind).collect();
    // A language's first code is its key: "pt", "por" and "pt-BR" are one language.
    let key = |code: &str| language_entry(code).map(|(codes, _)| codes[0]);
    let readings: Vec<_> = own
        .iter()
        .map(|s| {
            let title = s.title.as_deref().filter(|t| !t.trim().is_empty());
            read(s.language.as_deref(), title, s.forced, subtitle)
        })
        .collect();
    // Languages the file has in more than one region (no region counts as one).
    let mut regions: Vec<(&str, Option<Region>)> = Vec::new();
    for (s, r) in own.iter().zip(&readings) {
        if let Some(k) = s.language.as_deref().and_then(key)
            && !regions.contains(&(k, r.region))
        {
            regions.push((k, r.region));
        }
    }
    let split = |k: &str| regions.iter().filter(|(l, _)| *l == k).count() > 1;
    let mut items: Vec<(Option<usize>, TrackItem)> = own
        .iter()
        .zip(&readings)
        .enumerate()
        .map(|(n, (s, reading))| {
            let code = s.language.as_deref();
            let language = code.and_then(|c| language_name(c, lang));
            let title = s.title.clone().filter(|t| !t.trim().is_empty());
            let (name, detail) = match (language, title) {
                (Some(language), _) => {
                    let name = match reading.region {
                        Some(region)
                            if region.is_script() || code.and_then(key).is_some_and(split) =>
                        {
                            format!("{language} ({})", region.msg().text(lang))
                        }
                        _ => language,
                    };
                    (name, detail(reading, lang))
                }
                (None, Some(title)) => {
                    let title_reading = read(None, Some(&title), false, subtitle);
                    let detail = if s.forced && !title_reading.tags.contains(&Msg::TagForced) {
                        Some(Msg::TagForced.text(lang).to_owned())
                    } else {
                        None
                    };
                    (title, detail)
                }
                (None, None) => (Msg::Track.fill(lang, n + 1), detail(reading, lang)),
            };
            let rank = code
                .and_then(key)
                .and_then(|k| prefs.iter().position(|p| key(p) == Some(k)));
            let item = TrackItem {
                id: Some(s.index),
                name,
                detail,
                active: active == Some(s.index) && !any_sidecar_active,
                secondary: subtitle
                    && secondary_active == Some(s.index)
                    && secondary_sidecar.is_none(),
                external: false,
            };
            (rank, item)
        })
        .collect();
    // Every audio track says its codec and speaker layout, unless its title already does;
    // subtitles still alike are told apart by codec.
    let plain = |text: &str| -> String {
        let kept = text.chars().filter(|c| c.is_alphanumeric());
        kept.flat_map(char::to_lowercase).collect()
    };
    let alike: Vec<bool> = items
        .iter()
        .map(|(_, a)| {
            items
                .iter()
                .filter(|(_, b)| a.name == b.name && a.detail == b.detail)
                .count()
                > 1
        })
        .collect();
    for (i, ((_, item), s)) in items.iter_mut().zip(&own).enumerate() {
        let format = if !subtitle {
            audio_codec_detail(s, lang)
        } else if alike[i] {
            codec_name(&s.codec)
        } else {
            continue;
        };
        item.detail = Some(match item.detail.take() {
            Some(said) if plain(&said).contains(&plain(&format)) => said,
            Some(said) => format!("{said} · {format}"),
            None => format,
        });
    }
    // Preferred languages first, the rest by name; the sort is stable, so a language keeps
    // its tracks in file order.
    items.sort_by_cached_key(|(rank, item)| (rank.unwrap_or(usize::MAX), fold(&item.name)));
    let mut items: Vec<TrackItem> = items.into_iter().map(|(_, item)| item).collect();
    if subtitle {
        for (idx, (name, detail, shown)) in sidecars.iter().enumerate().rev() {
            items.insert(
                0,
                TrackItem {
                    id: Some(idx as u32),
                    name: name.clone(),
                    detail: detail.clone(),
                    active: *shown,
                    secondary: secondary_sidecar == Some(idx),
                    external: true,
                },
            );
        }
        items.push(TrackItem {
            id: None,
            name: Msg::NoSubtitles.text(lang).to_owned(),
            detail: None,
            active: active.is_none()
                && !any_sidecar_active
                && secondary_active.is_none()
                && secondary_sidecar.is_none(),
            secondary: false,
            external: false,
        });
    }
    items
}

fn subtitle_sidecar_active(
    kind: rpv_core::StreamKind,
    sidecars: &[(String, Option<String>, bool)],
) -> bool {
    kind == rpv_core::StreamKind::Subtitle && sidecars.iter().any(|s| s.2)
}

/// What the information panel says about the open file, the picture and the screen. Each
/// field the player does not know stays `None` and its text is left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaFacts {
    pub file_name: String,
    pub container: Option<String>,
    pub size_bytes: Option<u64>,
    pub duration: Option<f64>,
    pub video: Option<VideoFacts>,
    pub audio: Option<AudioFacts>,
    /// Codec of the subtitle on screen.
    pub subtitle: Option<String>,
    /// The file has subtitle streams (none showing reads "Sem legenda").
    pub has_subtitles: bool,
    pub screen: Option<ScreenFacts>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoFacts {
    /// "H.264 High 10".
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<f64>,
    pub bits: Option<u8>,
    /// "BT.709", "BT.2020 PQ".
    pub color: Option<String>,
    /// Decoded by the graphics card (`true`) or the processor.
    pub hardware: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioFacts {
    /// "AC-3".
    pub codec: String,
    pub channels: u16,
    pub sample_rate: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenFacts {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: Option<f64>,
    pub hdr: bool,
    /// Refreshes that repeated an image while playing this file (see
    /// [`crate::timing::MissedRefreshes`]); told only when there are some.
    pub missed: u64,
    /// Exact pacing, when on: it replaces the refresh rate.
    pub pace: Option<ScreenPace>,
    /// In-between pictures, when on (see [`crate::interp::Interp::label`]).
    pub interp: Option<Msg>,
}

/// Exact pacing on screen (see [`crate::pacing`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenPace {
    /// Presents per second.
    pub hz: f64,
    /// Presents per source frame.
    pub per_frame: u32,
    pub vrr: bool,
}

/// "1 quadro perdido", "1.204 quadros perdidos".
pub fn missed_text(count: u64, lang: UiLang) -> String {
    let msg = if count == 1 {
        Msg::MissedFrame
    } else {
        Msg::MissedFrames
    };
    msg.fill(lang, lang.grouped(count))
}

/// File size in binary units labelled as people read them: "524 MB", "1,4 GB".
pub fn size_text(bytes: u64, lang: UiLang) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mib = bytes as f64 / MIB;
    if mib >= 1024.0 {
        format!("{} GB", lang.decimal(mib / 1024.0, 1))
    } else if mib >= 1.0 {
        format!("{} MB", mib.round())
    } else {
        format!("{} KB", (bytes as f64 / 1024.0).ceil())
    }
}

/// "BT.709", "BT.2020 PQ" from H.273 colour primaries and transfer codes.
pub fn color_text(primaries: u16, transfer: u16) -> Option<String> {
    let primaries = match primaries {
        1 => "BT.709",
        4 => "BT.470M",
        5 | 6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "Film",
        9 => "BT.2020",
        11 | 12 => "P3",
        22 => "EBU 3213",
        _ => return None,
    };
    Some(match transfer {
        16 => format!("{primaries} PQ"),
        18 => format!("{primaries} HLG"),
        _ => primaries.to_owned(),
    })
}

/// The stats overlay for `facts` and the live `stats`. While `paused` the per-second rates are
/// left out: they stop counting.
pub fn pipeline(
    facts: &MediaFacts,
    stats: &crate::stats::Stats,
    paused: bool,
    lang: UiLang,
) -> Pipeline {
    use crate::interp::Mode;
    let join = |parts: Vec<Option<String>>| {
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    };
    let video = facts.video.as_ref();
    let fps = video.and_then(|v| v.frame_rate);
    let source = |dim: bool| Connector {
        text: fps.map(|r| lang.decimal(r, 3)),
        per_second: fps,
        dim,
    };
    let decoding = Stage {
        label: Msg::Decoding.text(lang).into(),
        node: Node::On,
        value: video.map(|v| {
            let bits = v.bits.map(|b| Msg::Bits.fill(lang, b));
            join(vec![Some(v.codec.clone()), bits]).unwrap_or_default()
        }),
        detail: video
            .filter(|v| v.width > 0 && v.height > 0)
            .map(|v| format!("{}×{}", v.width, v.height)),
        cost: None,
        why: None,
        out: Some(source(false)),
    };

    let screen = facts.screen.as_ref();
    let hz = screen.and_then(|s| s.pace.map(|p| p.hz).or(s.refresh_hz));
    let picture = picture_stage(stats, hz, lang);
    let picture_on = picture.node != Node::Off;
    let picture = Stage {
        out: Some(source(!picture_on)),
        ..picture
    };

    let mode_name = |mode: Mode| {
        match mode {
            Mode::Off => None,
            Mode::Steady => Some(Msg::Light),
            Mode::Camera => Some(Msg::Camera),
            Mode::All => Some(Msg::Full),
        }
        .map(|m| m.text(lang).to_owned())
    };
    let interp_on = stats.interp != Mode::Off && !stats.interp_preparing;
    let no_flow = crate::stats::InterpOff::Engine(crate::stats::EngineReason::NoOpticalFlow);
    let interpolation = if interp_on {
        let stepped_reason = match &stats.interp_off {
            Some(crate::stats::InterpOff::Full(why)) => Some(full_off_text(why, lang)),
            _ => None,
        };
        let step_label =
            (stats.interp_stride > 1).then(|| Msg::InterpStep.fill(lang, stats.interp_stride));
        let why = match (stepped_reason, step_label) {
            (Some(a), Some(b)) => Some(format!("{a}, {b}")),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let out_hz = if stats.interp == Mode::Steady {
            None
        } else {
            hz.map(|h| {
                if stats.interp_stride > 1 {
                    h / f64::from(stats.interp_stride)
                } else {
                    h
                }
            })
        };
        let detail = if stats.interp == Mode::Steady {
            let sync_pill = match stats.display_sync {
                Some(lock) => {
                    let ratio_str = if (lock.ratio - lock.ratio.round()).abs() < 0.01 {
                        format!("{}×", lock.ratio.round() as u32)
                    } else if lock.kind == crate::display_sync::LockKind::Snap {
                        format!("{}×", lang.decimal(lock.ratio, 1))
                    } else {
                        format!("{}×", lang.decimal(lock.speed, 3))
                    };
                    let pct = (lock.speed - 1.0) * 100.0;
                    let sign = if pct >= 0.0 { "+" } else { "" };
                    let mut tag = if lock.kind == crate::display_sync::LockKind::Snap {
                        format!("{ratio_str} ({sign}{}%)", lang.decimal(pct, 3))
                    } else {
                        ratio_str
                    };
                    if stats.steady_oversample_active {
                        tag.push_str(" · ");
                        tag.push_str(Msg::DisplaySyncOversample.text(lang));
                    }
                    Msg::DisplaySyncLocked.fill(lang, tag)
                }
                None if screen.is_some_and(|s| s.pace.is_some_and(|p| p.vrr)) => "VRR".to_owned(),
                None => Msg::DisplaySyncUnlocked.text(lang).to_owned(),
            };
            join(vec![Some(sync_pill)])
        } else {
            join(vec![
                (!paused).then(|| {
                    // The camera mode invents only while the camera moves; a late pair is motion.
                    if stats.interp == Mode::Camera
                        && stats.invented_per_s == 0
                        && stats.late_per_s == 0
                    {
                        Msg::OnlyInPans.text(lang).to_owned()
                    } else {
                        Msg::InventedPerSecond.fill(lang, stats.invented_per_s)
                    }
                }),
                Some(Msg::LatePairs.fill(lang, lang.grouped(stats.late))),
            ])
        };
        Stage {
            label: Msg::Motion.text(lang).into(),
            node: if why.is_some() {
                Node::Stepped
            } else {
                Node::On
            },
            value: mode_name(stats.interp),
            detail,
            cost: None,
            why,
            out: Some(Connector {
                text: out_hz.map(|hz| lang.decimal(hz, 2)),
                per_second: out_hz,
                dim: false,
            }),
        }
    } else {
        Stage {
            label: Msg::Motion.text(lang).into(),
            node: Node::Off,
            // A card without optical flow has no mode to name.
            value: if stats.interp_off == Some(no_flow) {
                Some(Msg::Unavailable.text(lang).into())
            } else {
                mode_name(stats.interp_setting).or(Some(Msg::OffMasc.text(lang).into()))
            },
            detail: None,
            cost: None,
            why: if stats.interp_preparing && stats.interp != Mode::Off {
                Some(Msg::Preparing.text(lang).into())
            } else {
                stats
                    .interp_off
                    .as_ref()
                    .and_then(|off| interp_off_text(off, lang))
            },
            out: Some(source(true)),
        }
    };

    let display = Stage {
        label: Msg::Screen.text(lang).into(),
        node: Node::On,
        value: screen.map(|s| {
            join(vec![
                Some(format!("{}×{}", s.width, s.height)),
                hz.map(|hz| format!("{} Hz", lang.decimal(hz, 2))),
                s.pace.filter(|p| p.vrr).map(|_| "VRR".to_owned()),
                Some(if s.hdr { "HDR" } else { "SDR" }.to_owned()),
            ])
            .unwrap_or_default()
        }),
        detail: Some(Msg::MissedRefreshes.fill(lang, lang.grouped(stats.missed))),
        cost: None,
        why: None,
        out: None,
    };
    Pipeline {
        file: facts.file_name.clone(),
        stages: vec![decoding, picture, interpolation, display],
    }
}

pub fn image_mode_name(mode: crate::stats::ImageMode, lang: UiLang) -> &'static str {
    use crate::stats::ImageMode;
    match mode {
        ImageMode::Original => Msg::Original,
        ImageMode::Basic => Msg::Basic,
        ImageMode::Debanded => Msg::Debanded,
        ImageMode::Restored => Msg::Restored,
        ImageMode::Redrawn => Msg::Redrawn,
    }
    .text(lang)
}

/// The picture stage, its connector left to the caller.
fn picture_stage(stats: &crate::stats::Stats, hz: Option<f64>, lang: UiLang) -> Stage {
    use crate::{
        neural::Net,
        stats::{ImageMode, QualityOff},
    };
    let net_name = |net: Net| {
        let (kind, scale) = match net {
            Net::Restore2xAnime | Net::Restore2xAnimeSd => (Msg::Anime, "2x"),
            Net::Restore1xAnime => (Msg::Anime, "1x"),
            Net::Restore1xFilm => (Msg::Film, "1x"),
        };
        format!("{} {scale}", kind.text(lang))
    };
    let net = stats.net.map(|(net, _)| net);
    let (node, value, detail, cost, why) = if let Some(off) = &stats.quality_off {
        match off {
            QualityOff::Setting => (
                Node::Off,
                Some(Msg::Original.text(lang).into()),
                None,
                None,
                None,
            ),
            _ => (
                Node::Off,
                Some(image_mode_name(stats.image_mode, lang).into()),
                None,
                None,
                Some(quality_off_text(off, lang)),
            ),
        }
    } else if stats.image_rotated {
        (
            Node::Off,
            Some(image_mode_name(stats.image_mode, lang).into()),
            None,
            None,
            Some(Msg::RotatedVideo.text(lang).into()),
        )
    } else {
        match stats.image_mode {
            ImageMode::Original => (
                Node::Off,
                Some(Msg::Original.text(lang).into()),
                None,
                None,
                None,
            ),
            ImageMode::Basic => {
                if stats.image_active {
                    (
                        Node::On,
                        Some(Msg::Basic.text(lang).into()),
                        Some(Msg::Active.text(lang).into()),
                        None,
                        None,
                    )
                } else {
                    (
                        Node::Off,
                        Some(Msg::Basic.text(lang).into()),
                        None,
                        None,
                        Some(Msg::Preparing.text(lang).into()),
                    )
                }
            }
            ImageMode::Debanded | ImageMode::Restored => {
                let mode = image_mode_name(stats.image_mode, lang);
                if !stats.image_active {
                    (
                        Node::Off,
                        Some(mode.into()),
                        None,
                        None,
                        Some(Msg::Preparing.text(lang).into()),
                    )
                } else if stats.image_restore_active {
                    (
                        Node::On,
                        Some(mode.into()),
                        Some(Msg::Active.text(lang).into()),
                        None,
                        None,
                    )
                } else {
                    (
                        Node::Stepped,
                        Some(mode.into()),
                        Some(Msg::UsingMode.fill(lang, Msg::Basic.text(lang))),
                        None,
                        Some(Msg::UnsupportedFormat.text(lang).into()),
                    )
                }
            }
            ImageMode::Redrawn => {
                let net_value = |n| format!("{} · {}", Msg::Redrawn.text(lang), net_name(n));
                let fallback_detail = || {
                    stats.image_active.then(|| {
                        let base = if stats.image_restore_active {
                            Msg::Restored
                        } else {
                            Msg::Basic
                        };
                        Msg::UsingMode.fill(lang, base.text(lang))
                    })
                };
                match (net, &stats.net_off) {
                    (Some(n), None) => {
                        let cost = stats.net_ms.map(|ms| Cost {
                            text: format!("{} ms", lang.decimal(ms, 1)),
                            share: hz
                                .filter(|hz| *hz > 0.0)
                                .map(|hz| (ms * hz / 1000.0) as f32),
                        });
                        match &stats.net_skipped {
                            Some((skipped, why)) => (
                                Node::Stepped,
                                Some(net_value(n)),
                                None,
                                cost,
                                net_off_text(why, Some(*skipped), lang),
                            ),
                            None => (Node::On, Some(net_value(n)), None, cost, None),
                        }
                    }
                    (_, Some(off)) => {
                        let why = net_off_text(off, net, lang);
                        (
                            match (stats.image_active, &why) {
                                (false, _) => Node::Off,
                                (true, Some(_)) => Node::Stepped,
                                (true, None) => Node::On,
                            },
                            Some(
                                net.map(net_value)
                                    .unwrap_or_else(|| Msg::Redrawn.text(lang).into()),
                            ),
                            fallback_detail(),
                            None,
                            why,
                        )
                    }
                    (None, None) => (
                        if stats.image_active {
                            Node::Stepped
                        } else {
                            Node::Off
                        },
                        Some(Msg::Redrawn.text(lang).into()),
                        fallback_detail(),
                        None,
                        Some(Msg::Preparing.text(lang).into()),
                    ),
                }
            }
        }
    };
    Stage {
        label: Msg::Picture.text(lang).into(),
        node,
        value,
        detail,
        cost,
        why,
        out: None,
    }
}

/// Localized UI text for a typed engine failure/refusal reason.
fn engine_reason_text(reason: crate::stats::EngineReason, lang: UiLang) -> String {
    use crate::stats::EngineReason;
    match reason {
        EngineReason::OutOfMemory => Msg::NoVideoMemory.text(lang).into(),
        EngineReason::ModelMissing => Msg::ModelMissing.text(lang).into(),
        EngineReason::SelfTestFailed => Msg::SelfTestFailed.text(lang).into(),
        EngineReason::CouldNotKeepUp => Msg::CouldNotKeepUpPlain.text(lang).into(),
        EngineReason::BesideRestoration => {
            Msg::YieldsToRestoration.fill(lang, Msg::Full.text(lang))
        }
        EngineReason::MotionUnavailable => Msg::InterpUnavailable.text(lang).into(),
        EngineReason::NoOpticalFlow => Msg::NoOpticalFlow.text(lang).into(),
        EngineReason::Unsupported => Msg::EngineUnsupported.text(lang).into(),
        EngineReason::Failed => Msg::EngineFailed.text(lang).into(),
    }
}

/// Why the image graph is off, in the overlay's words.
fn quality_off_text(off: &crate::stats::QualityOff, lang: UiLang) -> String {
    use crate::stats::QualityOff;
    match off {
        QualityOff::Setting => Msg::ImageQualityOff.text(lang).into(),
        QualityOff::NoVideoDecode => Msg::NoVideoDecode.text(lang).into(),
        QualityOff::NoFloat => Msg::NoFloatImages.text(lang).into(),
        QualityOff::Failed(reason) => engine_reason_text(*reason, lang),
    }
}

/// Why `net` (the network wanted, when known) does not run; none when the user turned it off.
fn net_off_text(
    off: &crate::neural::NetOff,
    net: Option<crate::neural::Net>,
    lang: UiLang,
) -> Option<String> {
    use crate::neural::{Net, NetOff};
    let msg = match off {
        NetOff::Setting => return None,
        NetOff::Loading | NetOff::Preparing => Msg::Preparing,
        NetOff::NoModels => Msg::ModelMissing,
        NetOff::Hdr => Msg::HdrVideo,
        NetOff::Unknown => Msg::ContentUnknown,
        NetOff::Clean => Msg::NoDamage,
        NetOff::NoInt8 => Msg::NoInt8,
        NetOff::NoRoom => Msg::NoVideoMemory,
        NetOff::Slow | NetOff::StepAboveSlice(..) | NetOff::TooFewDraws => {
            return Some(match net {
                Some(Net::Restore2xAnime | Net::Restore2xAnimeSd) => {
                    Msg::CouldNotKeepUp.fill(lang, "2x")
                }
                Some(Net::Restore1xAnime | Net::Restore1xFilm) => {
                    Msg::CouldNotKeepUp.fill(lang, "1x")
                }
                None => Msg::CouldNotKeepUpPlain.text(lang).to_owned(),
            });
        }
        NetOff::Failed(reason) => return Some(engine_reason_text(*reason, lang)),
    };
    Some(msg.text(lang).into())
}

/// Why the interpolation that runs is not the one set; none when the user turned it off.
fn interp_off_text(off: &crate::stats::InterpOff, lang: UiLang) -> Option<String> {
    use crate::stats::InterpOff;
    Some(match off {
        InterpOff::Setting => return None,
        InterpOff::Quality(q) => quality_off_text(q, lang),
        InterpOff::Engine(reason) => engine_reason_text(*reason, lang),
        InterpOff::BesideNetwork => Msg::YieldsToNetwork.text(lang).into(),
        InterpOff::Full(why) => full_off_text(why, lang),
    })
}

/// Why "Completa" runs as the camera mode.
fn full_off_text(off: &crate::neural::FullOff, lang: UiLang) -> String {
    use crate::neural::FullOff;
    match off {
        FullOff::Hdr => Msg::HdrVideo.text(lang).into(),
        FullOff::Restoration => Msg::YieldsToRestoration.fill(lang, Msg::Full.text(lang)),
        FullOff::Refused(reason) | FullOff::Missing(reason) => engine_reason_text(*reason, lang),
        FullOff::Preparing => Msg::Preparing.text(lang).into(),
    }
}

/// Frame rate measured from the pictures on screen: the mean of the steps between them,
/// leaving out steps where the player skipped a picture (over 1.5 times the shortest), snapped
/// to the broadcast rate it is within 0.2 % of. Timestamps in whole milliseconds alternate
/// 41 and 42 ms at 23.976, so a single step cannot tell the rate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateMeter {
    last: Option<f64>,
    steps: std::collections::VecDeque<f64>,
}

impl RateMeter {
    /// Steps needed before the rate is told, and the most kept.
    const ENOUGH: usize = 24;
    const KEPT: usize = 240;

    /// A new picture at `seconds`. A step back or a jump over a second (a seek) starts over.
    pub fn picture(&mut self, seconds: f64) {
        match self.last {
            Some(last) if seconds > last && seconds - last <= 1.0 => {
                if self.steps.len() == Self::KEPT {
                    self.steps.pop_front();
                }
                self.steps.push_back(seconds - last);
            }
            Some(last) if seconds == last => return,
            _ => self.steps.clear(),
        }
        self.last = Some(seconds);
    }
    pub fn rate(&self) -> Option<f64> {
        let shortest = self.steps.iter().copied().fold(f64::INFINITY, f64::min);
        let kept: Vec<f64> = self
            .steps
            .iter()
            .copied()
            .filter(|s| *s <= shortest * 1.5)
            .collect();
        if kept.len() < Self::ENOUGH {
            return None;
        }
        let rate = kept.len() as f64 / kept.iter().sum::<f64>();
        const STANDARD: [f64; 12] = [
            24000.0 / 1001.0,
            24.0,
            25.0,
            30000.0 / 1001.0,
            30.0,
            48.0,
            50.0,
            60000.0 / 1001.0,
            60.0,
            100.0,
            120000.0 / 1001.0,
            120.0,
        ];
        Some(
            STANDARD
                .into_iter()
                .find(|s| (rate / s - 1.0).abs() < 0.002)
                .unwrap_or(rate),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_follow_the_duration_width() {
        assert_eq!(time_text(655.0, Some(1397.0)), "10:55");
        assert_eq!(time_text(312.9, Some(1397.0)), "05:12");
        assert_eq!(time_text(1397.0, Some(1397.0)), "23:17");
        assert_eq!(time_text(65.0, Some(222.0)), "1:05");
        assert_eq!(time_text(0.0, Some(59.0)), "0:00");
        assert_eq!(time_text(312.0, Some(5025.0)), "0:05:12");
        assert_eq!(time_text(5025.0, Some(5025.0)), "1:23:45");
        assert_eq!(time_text(36_000.0, None), "10:00:00");
        assert_eq!(time_text(-3.0, Some(100.0)), "0:00");
    }

    #[test]
    fn the_end_time_adds_what_remains_to_the_clock() {
        let data = |position: f64, hour, minute| UiData {
            episode: Episode::default(),
            total: None,
            position,
            duration: Some(1397.0),
            chapters: vec![],
            tracks: String::new(),
            volume: 65,
            muted: false,
            paused: false,
            clock: ClockTime { hour, minute },
            fullscreen: true,
            ..Default::default()
        };
        // The two mockups: 10:55 of 23:17 at 11:32, and 05:12 of 23:17 at 11:20.
        assert_eq!(data(655.0, 11, 32).ends_at().unwrap().text(), "11:44");
        assert_eq!(data(312.0, 11, 20).ends_at().unwrap().text(), "11:38");
        // Past midnight.
        assert_eq!(data(0.0, 23, 50).ends_at().unwrap().text(), "00:13");
        let mut none = data(0.0, 9, 5);
        assert_eq!(none.clock.text(), "09:05");
        none.duration = None;
        assert_eq!(none.ends_at(), None);
    }

    #[test]
    fn local_clock_is_a_valid_time_of_day() {
        let now = ClockTime::now();
        assert!(now.hour < 24 && now.minute < 60);
    }

    #[test]
    fn active_tracks_are_named_by_language() {
        let (por, jpn, none) = (Some("por".to_owned()), Some("jpn".to_owned()), None);
        let title = Some("Dekinai".to_owned());
        assert_eq!(
            tracks_text(Some((&por, &none)), Some((&por, &title)), None, UiLang::Pt),
            "Áudio em português · Legenda em português"
        );
        assert_eq!(
            tracks_text(Some((&jpn, &none)), None, None, UiLang::Pt),
            "Áudio em japonês · Sem legenda"
        );
        assert_eq!(
            tracks_text(None, Some((&none, &title)), None, UiLang::Pt),
            "Dekinai"
        );
        assert_eq!(
            tracks_text(None, Some((&none, &none)), None, UiLang::Pt),
            "Legenda"
        );
    }

    #[test]
    fn the_interface_hides_after_the_mouse_rests_unless_paused() {
        let start = Instant::now();
        let mut state = UiState::default();
        assert!(!state.visible(start, false));
        assert!(state.visible(start, true));
        state.moved((10.0, 10.0), start);
        assert!(state.visible(start + IDLE / 2, false));
        assert!(!state.visible(start + IDLE, false));
        state.panel = Panel::Tracks;
        assert!(state.visible(start + IDLE * 3, false));
        // The stats overlay leaves the controls to the mouse.
        state.panel = Panel::Info;
        assert!(!state.visible(start + IDLE * 3, false));
    }

    #[test]
    fn the_countdown_starts_at_ten_steps_in_quarter_seconds_and_expires() {
        let now = Instant::now();
        let countdown = Countdown::start(now);
        assert_eq!(countdown.remaining(now), 10.0);
        assert!(!countdown.expired(now));
        let ms = std::time::Duration::from_millis;
        assert_eq!(countdown.remaining(now + ms(1)), 10.0);
        assert_eq!(countdown.remaining(now + ms(250)), 9.75);
        assert_eq!(countdown.remaining(now + ms(2100)), 8.0);
        assert_eq!(countdown.remaining(now + ms(9999)), 0.25);
        assert_eq!(countdown.remaining(now + COUNTDOWN), 0.0);
        assert!(countdown.expired(now + COUNTDOWN));
        assert_eq!(countdown.remaining(now + ms(20_000)), 0.0);
    }

    #[test]
    fn the_countdown_waits_while_the_player_is_paused() {
        let now = Instant::now();
        let s = std::time::Duration::from_secs;
        let mut countdown = Countdown::start(now);
        countdown.hold(now + s(3), true);
        // Paused for a minute: still 7 s left, and never over.
        assert_eq!(countdown.remaining(now + s(63)), 7.0);
        assert!(!countdown.expired(now + s(63)));
        countdown.hold(now + s(63), true);
        countdown.hold(now + s(63), false);
        assert_eq!(countdown.remaining(now + s(64)), 6.0);
        assert!(!countdown.expired(now + s(69)));
        assert!(countdown.expired(now + s(70)));
    }

    #[test]
    fn the_settings_view_lists_preferred_languages_then_the_files_others() {
        let values = crate::settings::Settings {
            audio_lang: crate::settings::language_list("por,pt,eng"),
            sub_lang: crate::settings::language_list("pob,pt,eng,en"),
            ..Default::default()
        };
        let view = SettingsView::new(&values, &bokurano(), UiLang::Pt);
        fn names(list: &[LanguageChoice]) -> Vec<(&str, bool)> {
            list.iter().map(|l| (l.name.as_str(), l.ranked)).collect()
        }
        assert_eq!(
            names(&view.audio),
            [("Português", true), ("Inglês", true), ("Japonês", false)]
        );
        // "pob" and "pt" both read Português: once.
        assert_eq!(
            names(&view.subtitle),
            [("Português", true), ("Inglês", true)]
        );
        assert_eq!(view.audio[2].code, "jpn");
    }

    #[test]
    fn a_notice_shows_for_its_time_and_the_next_one_replaces_it() {
        let start = Instant::now();
        let mut state = UiState::default();
        assert_eq!(state.notice_at(start), None);
        state.notify(Notice::Volume, start);
        assert_eq!(state.notice_at(start), Some(Notice::Volume));
        assert_eq!(state.notice_at(start + NOTICE / 2), Some(Notice::Volume));
        assert_eq!(state.notice_at(start + NOTICE), None);
        // A notice does not show the controls by itself.
        assert!(!state.visible(start, false));
        state.notify(Notice::Seek(5), start + NOTICE / 2);
        assert_eq!(state.notice_at(start + NOTICE), Some(Notice::Seek(5)));
        assert_eq!(state.notice_at(start + NOTICE / 2 + NOTICE), None);
        assert_eq!(Notice::seek_text(5, UiLang::Pt), "+5 s");
        assert_eq!(Notice::seek_text(-5, UiLang::Pt), "\u{2212}5 s");
        assert_eq!(Notice::seek_text(60, UiLang::Pt), "+1 min");
        assert_eq!(Notice::seek_text(-60, UiLang::Pt), "\u{2212}1 min");
        state.toggle(Panel::Tracks);
        assert_eq!(state.panel, Panel::Tracks);
        state.toggle(Panel::Info);
        assert_eq!(state.panel, Panel::Info);
        state.toggle(Panel::Info);
        assert_eq!(state.panel, Panel::None);
    }

    fn stream(
        index: u32,
        kind: rpv_core::StreamKind,
        codec: rpv_core::Codec,
        language: Option<&str>,
        title: Option<&str>,
    ) -> rpv_core::StreamInfo {
        rpv_core::StreamInfo {
            index,
            kind,
            codec,
            time_base: rpv_core::Rational { num: 1, den: 1000 },
            language: language.map(Into::into),
            title: title.map(Into::into),
            default: false,
            forced: false,
            extradata: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels: 2,
        }
    }

    /// Bokurano 18's streams as ffprobe lists them.
    fn bokurano() -> Vec<rpv_core::StreamInfo> {
        use rpv_core::{Codec, StreamKind};
        let mut video = stream(0, StreamKind::Video, Codec::H264, None, Some("Yurasyk"));
        // avcC: version 1, profile 110 (High 10), compatibility, level 5.1.
        video.extradata = vec![1, 110, 0, 51, 0xff, 0xe1];
        vec![
            video,
            stream(
                1,
                StreamKind::Audio,
                Codec::Ac3,
                Some("por"),
                Some("Álamo AC3 2.0"),
            ),
            stream(
                2,
                StreamKind::Audio,
                Codec::Ac3,
                Some("jpn"),
                Some("Japonês AC3 2.0"),
            ),
            stream(
                3,
                StreamKind::Subtitle,
                Codec::Ass,
                Some("por"),
                Some("Joseph, Hakamatsu & markubex"),
            ),
            stream(
                4,
                StreamKind::Subtitle,
                Codec::Ass,
                Some("eng"),
                Some("Dekinai"),
            ),
        ]
    }

    #[test]
    fn tracks_read_like_mockup_four() {
        use rpv_core::StreamKind;
        let streams = bokurano();
        let (_, fixture, _) = crate::ui::Screen::Faixas.fixture((2560, 1440)).unwrap();
        assert_eq!(
            track_items(
                &streams,
                StreamKind::Audio,
                Some(1),
                None,
                &["por".into()],
                &[],
                None,
                UiLang::Pt
            ),
            fixture.audio
        );
        assert_eq!(
            track_items(
                &streams,
                StreamKind::Subtitle,
                Some(3),
                None,
                &["por".into()],
                &[],
                None,
                UiLang::Pt
            ),
            fixture.subtitles
        );
        let off = track_items(
            &streams,
            StreamKind::Subtitle,
            None,
            None,
            &[],
            &[],
            None,
            UiLang::Pt,
        );
        assert_eq!(
            off.iter()
                .filter(|t| t.active)
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            [None]
        );
        // What the title says of the format is not said twice.
        let titled = |title: &str| {
            let named = stream(
                7,
                StreamKind::Audio,
                rpv_core::Codec::Ac3,
                Some("jpn"),
                Some(title),
            );
            let audio = StreamKind::Audio;
            let mut items = track_items(&[named], audio, None, None, &[], &[], None, UiLang::Pt);
            items.remove(0).detail
        };
        assert_eq!(titled("Álamo AC-3 2.0").as_deref(), Some("Álamo AC-3 2.0"));
        assert_eq!(titled("Álamo").as_deref(), Some("Álamo · AC3 2.0"));
        // Without language or title: numbered, with the codec and layout.
        let bare = vec![stream(
            7,
            StreamKind::Audio,
            rpv_core::Codec::Opus,
            None,
            None,
        )];
        let items = track_items(
            &bare,
            StreamKind::Audio,
            None,
            None,
            &[],
            &[],
            None,
            UiLang::Pt,
        );
        assert_eq!(items[0].name, "Faixa 1");
        assert_eq!(items[0].detail.as_deref(), Some("Opus 2.0"));
        assert!(!items[0].active);
    }

    /// The three states of the v2 mock: all working at 1080p, the interpolation off beside the
    /// 2x network at 720p, and the 2x network fallen back to 1x.
    #[test]
    fn a_card_without_optical_flow_shows_interpolation_unavailable_with_its_reason() {
        use crate::stats::{EngineReason, InterpOff};
        let (facts, mut stats) = overlay_case(1);
        stats.interp_setting = crate::interp::Mode::Camera;
        stats.interp = crate::interp::Mode::Off;
        stats.interp_off = Some(InterpOff::Engine(EngineReason::NoOpticalFlow));
        let mut reasons = Vec::new();
        for lang in UiLang::ALL {
            let p = pipeline(&facts, &stats, false, lang);
            let stage = &p.stages[2];
            assert_eq!(stage.label, Msg::Motion.text(lang));
            assert_eq!(stage.node, Node::Off);
            assert_eq!(stage.value.as_deref(), Some(Msg::Unavailable.text(lang)));
            assert_eq!(stage.why.as_deref(), Some(Msg::NoOpticalFlow.text(lang)));
            reasons.push(Msg::NoOpticalFlow.text(lang));
        }
        assert_eq!(
            reasons,
            [
                "placa sem fluxo óptico",
                "no optical flow on this card",
                "显卡不支持光流",
                "GPU がオプティカルフロー非対応",
            ]
        );
        // The interpolation the card can run names its mode, as before.
        stats.interp_off = Some(InterpOff::Engine(EngineReason::Failed));
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[2].value.as_deref(), Some("Câmera"));
    }

    fn overlay_case(state: u8) -> (MediaFacts, crate::stats::Stats) {
        use crate::{interp::Mode, neural::Net, neural::NetOff, stats::InterpOff};
        let (w, h, bits) = if state == 1 {
            (1920, 1080, 8)
        } else {
            (1280, 720, 10)
        };
        let facts = MediaFacts {
            file_name: "anime.mkv".into(),
            video: Some(VideoFacts {
                codec: "H.264".into(),
                width: w,
                height: h,
                frame_rate: Some(24000.0 / 1001.0),
                bits: Some(bits),
                ..Default::default()
            }),
            screen: Some(ScreenFacts {
                width: 2560,
                height: 1440,
                refresh_hz: Some(165.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut s = crate::stats::Stats::default();
        s.interp_setting = Mode::Camera;
        s.interp = Mode::Camera;
        s.invented_per_s = 7;
        s.image_mode = crate::stats::ImageMode::Redrawn;
        s.image_active = true;
        s.image_restore_active = true;
        match state {
            1 => {
                s.net = Some((Net::Restore1xAnime, [w, h]));
                s.net_ms = Some(3.7);
            }
            2 => {
                s.net = Some((Net::Restore2xAnime, [w, h]));
                s.net_ms = Some(4.4);
                s.interp = Mode::Off;
                s.interp_off = Some(InterpOff::BesideNetwork);
            }
            _ => {
                s.net = Some((Net::Restore1xAnime, [w, h]));
                s.net_ms = Some(1.8);
                s.net_skipped = Some((Net::Restore2xAnime, NetOff::Slow));
            }
        }
        (facts, s)
    }

    #[test]
    fn the_2x_network_on_a_1080p_file_reads_2x_in_every_language() {
        use crate::neural::Net;
        let (mut facts, mut stats) = overlay_case(1);
        stats.net = Some((Net::Restore2xAnime, [1920, 1080]));
        stats.net_ms = Some(4.35);
        facts.video.as_mut().unwrap().bits = Some(10);
        for (lang, name, cost) in [
            (UiLang::Pt, "Redesenhada · Anime 2x", "4,3 ms"),
            (UiLang::En, "Redrawn · Anime 2x", "4.3 ms"),
            (UiLang::Zh, "重绘 · 动画 2x", "4.3 ms"),
            (UiLang::Ja, "超解像 · アニメ 2x", "4.3 ms"),
        ] {
            let p = pipeline(&facts, &stats, false, lang);
            assert_eq!(p.stages[0].detail.as_deref(), Some("1920×1080"), "{lang:?}");
            assert_eq!(p.stages[1].node, Node::On, "{lang:?}");
            assert_eq!(p.stages[1].value.as_deref(), Some(name), "{lang:?}");
            assert_eq!(p.stages[1].cost.as_ref().unwrap().text, cost, "{lang:?}");
        }
    }
    #[test]
    fn the_overlay_reads_each_stage_and_why_it_is_off() {
        use crate::stats::{InterpOff, QualityOff};
        let (facts, stats) = overlay_case(1);
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        let labels: Vec<&str> = p.stages.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Decodificação", "Imagem", "Movimento", "Tela"]);
        let nodes: Vec<Node> = p.stages.iter().map(|s| s.node).collect();
        assert_eq!(nodes, [Node::On; 4]);
        assert_eq!(p.stages[0].value.as_deref(), Some("H.264 · 8 bits"));
        assert_eq!(p.stages[0].detail.as_deref(), Some("1920×1080"));
        let rates: Vec<_> = p
            .stages
            .iter()
            .map(|s| s.out.as_ref().map(|c| (c.text.clone().unwrap(), c.dim)))
            .collect();
        assert_eq!(
            rates,
            [
                Some(("23,976".into(), false)),
                Some(("23,976".into(), false)),
                Some(("165".into(), false)),
                None
            ]
        );
        assert_eq!(p.stages[1].value.as_deref(), Some("Redesenhada · Anime 1x"));
        let cost = p.stages[1].cost.as_ref().unwrap();
        assert_eq!(cost.text, "3,7 ms");
        // 3.7 of the 6.06 ms a refresh lasts at 165 Hz.
        assert!((cost.share.unwrap() - 0.6105).abs() < 0.001);
        assert_eq!(p.stages[2].value.as_deref(), Some("Câmera"));
        assert_eq!(
            p.stages[2].detail.as_deref(),
            Some("7 inventados/s · 0 atrasados")
        );
        assert_eq!(
            p.stages[3].value.as_deref(),
            Some("2560×1440 · 165 Hz · SDR")
        );
        assert_eq!(p.stages[3].detail.as_deref(), Some("0 perdidas"));
        // Paused, the per-second rate stops counting and is left out.
        let paused = pipeline(&facts, &stats, true, UiLang::Pt);
        assert_eq!(paused.stages[2].detail.as_deref(), Some("0 atrasados"));
        // The camera mode with nothing invented nor late: the camera is still.
        let mut still = stats.clone();
        still.invented_per_s = 0;
        assert_eq!(
            pipeline(&facts, &still, false, UiLang::Pt).stages[2]
                .detail
                .as_deref(),
            Some("só em panorâmica · 0 atrasados")
        );
        // Each language writes its own numbers and words.
        let ja = pipeline(&facts, &stats, false, UiLang::Ja);
        assert_eq!(
            ja.stages[0].out.as_ref().unwrap().text.as_deref(),
            Some("23.976")
        );
        assert_eq!(
            ja.stages[2].detail.as_deref(),
            Some("生成 7 枚/秒 · 遅延 0")
        );
        assert_eq!(ja.stages[1].cost.as_ref().unwrap().text, "3.7 ms");

        // The interpolation yields to the network: hollow, its setting dimmed, its reason.
        let (facts, stats) = overlay_case(2);
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[1].value.as_deref(), Some("Redesenhada · Anime 2x"));
        let i = &p.stages[2];
        assert_eq!(i.node, Node::Off);
        assert_eq!(i.value.as_deref(), Some("Câmera"));
        assert_eq!(i.why.as_deref(), Some("a placa não aguentou as duas"));
        let out = i.out.as_ref().unwrap();
        assert_eq!((out.text.as_deref(), out.dim), (Some("23,976"), true));

        // The 2x network gave up for 1x: lit inside a ring, with the reason of the one skipped.
        let (facts, stats) = overlay_case(3);
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[1].node, Node::Stepped);
        assert_eq!(p.stages[1].value.as_deref(), Some("Redesenhada · Anime 1x"));
        assert_eq!(p.stages[1].why.as_deref(), Some("2x não deu conta"));
        let en = pipeline(&facts, &stats, false, UiLang::En);
        assert_eq!(en.stages[1].why.as_deref(), Some("2x couldn’t keep up"));

        // Original leaves camera interpolation running independently of the image graph.
        let (facts, mut stats) = overlay_case(1);
        stats.image_mode = crate::stats::ImageMode::Original;
        stats.image_active = false;
        stats.image_restore_active = false;
        stats.quality_off = Some(QualityOff::Setting);
        (stats.net, stats.net_ms) = (None, None);
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[1].node, Node::Off);
        assert_eq!(p.stages[1].value.as_deref(), Some("Original"));
        assert_eq!(p.stages[1].why, None);
        assert_eq!(p.stages[2].node, Node::On);
        assert_eq!(p.stages[2].value.as_deref(), Some("Câmera"));
        assert!(p.stages[1].cost.is_none());
        // Full mode still requires the image graph.
        stats.interp_setting = crate::interp::Mode::All;
        stats.interp = crate::interp::Mode::Off;
        stats.interp_off = Some(InterpOff::Quality(QualityOff::Setting));
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[2].node, Node::Off);
        assert_eq!(
            p.stages[2].why.as_deref(),
            Some("qualidade de imagem desligada")
        );
        // Turned off by the user: "off", and nothing to explain.
        stats.interp_setting = crate::interp::Mode::Off;
        stats.interp_off = Some(InterpOff::Setting);
        let p = pipeline(&facts, &stats, false, UiLang::Pt);
        assert_eq!(p.stages[2].node, Node::Off);
        assert_eq!(p.stages[2].value.as_deref(), Some("Desligado"));
        assert_eq!(p.stages[2].why, None);
        // Typed engine reasons are localized in every interface language.
        stats.interp_off = Some(InterpOff::Engine(crate::stats::EngineReason::NoOpticalFlow));
        let p = pipeline(&facts, &stats, false, UiLang::Zh);
        assert_eq!(p.stages[2].why.as_deref(), Some("显卡不支持光流"));

        // NetOff::Slow without a known network uses CouldNotKeepUpPlain (never "は追いつけず").
        assert_eq!(
            net_off_text(&crate::neural::NetOff::Slow, None, UiLang::Ja).as_deref(),
            Some("追いつけず")
        );
        // No raw English engine reason leaks into Pt/Zh/Ja.
        for reason in crate::stats::EngineReason::ALL {
            let en = engine_reason_text(*reason, UiLang::En);
            for lang in [UiLang::Pt, UiLang::Zh, UiLang::Ja] {
                let localized = engine_reason_text(*reason, lang);
                assert!(!localized.is_empty());
                assert_ne!(
                    localized, en,
                    "EngineReason::{reason:?} leaked English into {lang:?}"
                );
            }
        }
        // `und` + forced track never duplicates title tags and still surfaces Forced when unnamed.
        let mut und_unnamed = stream(
            10,
            rpv_core::StreamKind::Subtitle,
            rpv_core::Codec::Srt,
            Some("und"),
            None,
        );
        und_unnamed.forced = true;
        let mut und_titled = stream(
            11,
            rpv_core::StreamKind::Subtitle,
            rpv_core::Codec::Srt,
            Some("und"),
            Some("Signs"),
        );
        und_titled.forced = true;
        let mut und_forced_title = stream(
            12,
            rpv_core::StreamKind::Subtitle,
            rpv_core::Codec::Srt,
            Some("und"),
            Some("Forced"),
        );
        und_forced_title.forced = true;
        let und_items = track_items(
            &[und_unnamed, und_titled.clone(), und_forced_title],
            rpv_core::StreamKind::Subtitle,
            None,
            None,
            &[],
            &[],
            None,
            UiLang::Pt,
        );
        let find = |id| und_items.iter().find(|it| it.id == Some(id)).unwrap();
        assert_eq!(find(10).name, "Faixa 1");
        assert_eq!(find(10).detail.as_deref(), Some("Forçada"));
        assert_eq!(find(11).name, "Signs");
        assert_eq!(find(11).detail.as_deref(), Some("Forçada"));
        assert_eq!(find(12).name, "Forced");
        assert_eq!(find(12).detail, None);

        // Multiple external sidecars preserve distinct indices, suffixes, and extensions.
        let sidecars = [
            ("en".into(), Some(".ass".into()), false),
            ("pt-BR".into(), Some(".sup".into()), true),
            ("Arquivo externo".into(), Some(".srt".into()), false),
        ];
        let with_ext = track_items(
            &[und_titled],
            rpv_core::StreamKind::Subtitle,
            Some(11),
            None,
            &[],
            &sidecars,
            None,
            UiLang::Pt,
        );
        assert_eq!(with_ext.len(), 5);
        assert!(with_ext[0].external && with_ext[0].id == Some(0) && !with_ext[0].active);
        assert_eq!(with_ext[0].detail.as_deref(), Some(".ass"));
        assert!(with_ext[1].external && with_ext[1].id == Some(1) && with_ext[1].active);
        assert_eq!(with_ext[1].name, "pt-BR");
        assert_eq!(with_ext[1].detail.as_deref(), Some(".sup"));
        assert!(with_ext[2].external && with_ext[2].id == Some(2) && !with_ext[2].active);
        assert_eq!(with_ext[2].detail.as_deref(), Some(".srt"));
        assert!(!with_ext[3].active && !with_ext[4].active);
        let (lbl_name, lbl_ext) = sidecar_label(
            std::path::Path::new("/tmp/movie.pt-BR.sup"),
            "movie",
            UiLang::Pt,
        );
        assert_eq!(
            (lbl_name.as_str(), lbl_ext.as_deref()),
            ("pt-BR", Some(".sup"))
        );
        let (exact_name, exact_ext) =
            sidecar_label(std::path::Path::new("/tmp/movie.sup"), "movie", UiLang::Pt);
        assert_eq!(
            (exact_name.as_str(), exact_ext.as_deref()),
            ("Arquivo externo", Some(".sup"))
        );

        assert_eq!(missed_text(1204, UiLang::Pt), "1.204 quadros perdidos");
        assert_eq!(color_text(9, 16).as_deref(), Some("BT.2020 PQ"));
        assert_eq!(color_text(2, 2), None);
        assert_eq!(size_text(1_500_000_000, UiLang::Pt), "1,4 GB");
        assert_eq!(UiLang::Pt.decimal(44.1, 1), "44,1");
    }

    #[test]
    fn data_texts_follow_the_interface_language() {
        let (por, jpn, none) = (Some("por".to_owned()), Some("jpn".to_owned()), None);
        assert_eq!(
            tracks_text(Some((&jpn, &none)), None, None, UiLang::En),
            "Japanese audio · No subtitles"
        );
        assert_eq!(
            tracks_text(Some((&por, &none)), Some((&por, &none)), None, UiLang::Ja),
            "ポルトガル語音声 · ポルトガル語字幕"
        );
        assert_eq!(Notice::seek_text(-60, UiLang::Zh), "\u{2212}1 分钟");
        assert_eq!(missed_text(1204, UiLang::En), "1,204 missed frames");
        assert_eq!(size_text(1_500_000_000, UiLang::En), "1.4 GB");
    }

    #[test]
    fn the_frame_rate_is_the_mean_step_snapped_to_a_broadcast_rate() {
        let mut meter = RateMeter::default();
        // Matroska timestamps in whole milliseconds: 41 or 42 ms apart.
        for n in 0..23 {
            meter.picture((n as f64 * 1001.0 / 24.0).round() / 1000.0);
        }
        assert_eq!(meter.rate(), None);
        for n in 23..120 {
            meter.picture((n as f64 * 1001.0 / 24.0).round() / 1000.0);
        }
        assert_eq!(meter.rate(), Some(24000.0 / 1001.0));
        // A seek starts over.
        meter.picture(600.0);
        assert_eq!(meter.rate(), None);
        // Pictures the player skipped under load do not slow the rate down.
        let mut busy = RateMeter::default();
        for n in (0..200).filter(|n| n % 3 != 1) {
            busy.picture((n as f64 * 1001.0 / 24.0).round() / 1000.0);
        }
        assert_eq!(busy.rate(), Some(24000.0 / 1001.0));
        let mut odd = RateMeter::default();
        for n in 0..50 {
            odd.picture(n as f64 / 17.0);
        }
        assert!((odd.rate().unwrap() - 17.0).abs() < 1e-9);
    }

    #[test]
    fn picture_stage_shows_every_image_mode_and_fallback_in_every_language() {
        use crate::{
            neural::NetOff,
            stats::{EngineReason, ImageMode, QualityOff},
        };
        let (facts, base) = overlay_case(1);
        let empty_stats = || {
            let mut s = crate::stats::Stats::default();
            s.interp_setting = base.interp_setting;
            s.interp = base.interp;
            s.invented_per_s = base.invented_per_s;
            s
        };

        // Original in all 4 languages: the user's choice, with nothing to explain.
        for (lang, label, value) in [
            (UiLang::Pt, "Imagem", "Original"),
            (UiLang::En, "Picture", "Original"),
            (UiLang::Zh, "画面", "原始"),
            (UiLang::Ja, "映像", "オリジナル"),
        ] {
            let mut s = empty_stats();
            s.image_mode = ImageMode::Original;
            s.quality_off = Some(QualityOff::Setting);
            let st = &pipeline(&facts, &s, false, lang).stages[1];
            assert_eq!(st.label, label, "{lang:?}");
            assert_eq!(st.node, Node::Off, "{lang:?}");
            assert_eq!(st.value.as_deref(), Some(value), "{lang:?}");
            assert_eq!(st.why, None, "{lang:?}");
        }

        // Basic active vs preparing.
        let mut s = empty_stats();
        s.image_mode = ImageMode::Basic;
        let prep = &pipeline(&facts, &s, false, UiLang::Pt).stages[1];
        assert_eq!(prep.node, Node::Off);
        assert_eq!(prep.value.as_deref(), Some("Básica"));
        assert_eq!(prep.why.as_deref(), Some("preparando"));
        s.image_active = true;
        let on = &pipeline(&facts, &s, false, UiLang::Pt).stages[1];
        assert_eq!(on.node, Node::On);
        assert_eq!(on.value.as_deref(), Some("Básica"));
        assert_eq!(on.detail.as_deref(), Some("ativa"));
        assert_eq!(on.why, None);

        // Debanded and Restored: preparing, active, and unsupported-format stepped fallback.
        for (mode, pt_name) in [
            (ImageMode::Debanded, "Sem faixas"),
            (ImageMode::Restored, "Restaurada"),
        ] {
            let mut s = empty_stats();
            s.image_mode = mode;
            let prep = &pipeline(&facts, &s, false, UiLang::Pt).stages[1];
            assert_eq!(prep.node, Node::Off);
            assert_eq!(prep.value.as_deref(), Some(pt_name));
            assert_eq!(prep.why.as_deref(), Some("preparando"));

            s.image_active = true;
            let fb = &pipeline(&facts, &s, false, UiLang::Pt).stages[1];
            assert_eq!(fb.node, Node::Stepped);
            assert_eq!(fb.value.as_deref(), Some(pt_name));
            assert_eq!(fb.detail.as_deref(), Some("usando Básica"));
            assert_eq!(fb.why.as_deref(), Some("formato sem limpeza"));

            s.image_restore_active = true;
            let on = &pipeline(&facts, &s, false, UiLang::Pt).stages[1];
            assert_eq!(on.node, Node::On);
            assert_eq!(on.value.as_deref(), Some(pt_name));
            assert_eq!(on.detail.as_deref(), Some("ativa"));
            assert_eq!(on.why, None);
        }

        // Rotated video bypasses quality graph while preserving requested mode name.
        let mut rot = empty_stats();
        rot.image_mode = ImageMode::Restored;
        rot.image_rotated = true;
        let st = &pipeline(&facts, &rot, false, UiLang::Pt).stages[1];
        assert_eq!(st.node, Node::Off);
        assert_eq!(st.value.as_deref(), Some("Restaurada"));
        assert_eq!(st.why.as_deref(), Some("vídeo girado"));

        // QualityOff::NoFloat / Failed preserves requested mode name.
        for (off, pt_why) in [
            (QualityOff::NoFloat, "placa sem imagem de ponto flutuante"),
            (
                QualityOff::Failed(EngineReason::OutOfMemory),
                "sem memória de vídeo",
            ),
        ] {
            let mut qoff = empty_stats();
            qoff.image_mode = ImageMode::Restored;
            qoff.quality_off = Some(off);
            let st = &pipeline(&facts, &qoff, false, UiLang::Pt).stages[1];
            assert_eq!(st.node, Node::Off);
            assert_eq!(st.value.as_deref(), Some("Restaurada"));
            assert_eq!(st.why.as_deref(), Some(pt_why));
        }

        // Redrawn falling back to Restored on Hdr, NoRoom, Preparing.
        for (net_off, pt_why) in [
            (Some(NetOff::Hdr), "vídeo HDR"),
            (Some(NetOff::NoRoom), "sem memória de vídeo"),
            (None, "preparando"),
        ] {
            let mut rd = empty_stats();
            rd.image_mode = ImageMode::Redrawn;
            rd.image_active = true;
            rd.image_restore_active = true;
            rd.net_off = net_off;
            let st = &pipeline(&facts, &rd, false, UiLang::Pt).stages[1];
            assert_eq!(st.node, Node::Stepped);
            assert_eq!(st.value.as_deref(), Some("Redesenhada"));
            assert_eq!(st.detail.as_deref(), Some("usando Restaurada"));
            assert_eq!(st.why.as_deref(), Some(pt_why));
        }

        // Check all new UI strings differ from English in Pt/Zh/Ja (no untranslated leaks).
        for msg in [Msg::Active, Msg::RotatedVideo, Msg::UnsupportedFormat] {
            let en = msg.text(UiLang::En);
            for lang in [UiLang::Pt, UiLang::Zh, UiLang::Ja] {
                assert_ne!(msg.text(lang), en, "{msg:?} leaked English into {lang:?}");
            }
        }
        let en_using = Msg::UsingMode.fill(UiLang::En, Msg::Basic.text(UiLang::En));
        for lang in [UiLang::Pt, UiLang::Zh, UiLang::Ja] {
            assert_ne!(
                Msg::UsingMode.fill(lang, Msg::Basic.text(lang)),
                en_using,
                "UsingMode leaked English into {lang:?}"
            );
        }
    }

    #[test]
    fn interp_stride_steps_stage_and_scales_output_in_all_languages() {
        let (mut facts, base) = overlay_case(1);
        facts.screen.as_mut().unwrap().refresh_hz = Some(165.0);
        let en_step = Msg::InterpStep.fill(UiLang::En, 2);
        for lang in [UiLang::Pt, UiLang::En, UiLang::Zh, UiLang::Ja] {
            let mut s = base.clone();
            s.interp_setting = crate::interp::Mode::Camera;
            s.interp = crate::interp::Mode::Camera;
            s.interp_off = None;
            s.interp_preparing = false;
            s.interp_stride = 2;
            let p = pipeline(&facts, &s, false, lang);
            let st = &p.stages[2];
            assert_eq!(st.node, Node::Stepped);
            let expected = Msg::InterpStep.fill(lang, 2);
            assert_eq!(st.why.as_deref(), Some(expected.as_str()));
            if lang != UiLang::En {
                assert_ne!(expected, en_step, "InterpStep leaked English into {lang:?}");
            }
            let out_hz = st.out.as_ref().and_then(|c| c.per_second).unwrap();
            assert!(
                (out_hz - 82.5).abs() < 0.01,
                "expected 82.5 Hz, got {out_hz}"
            );
        }
    }

    #[test]
    fn dual_tracks_text_and_track_items_mark_secondary_in_all_languages() {
        let (por, eng, none) = (
            Some("por".to_owned()),
            Some("eng".to_owned()),
            None::<String>,
        );
        assert_eq!(
            tracks_text(
                Some((&por, &none)),
                Some((&por, &none)),
                Some((&eng, &none)),
                UiLang::Pt
            ),
            "Áudio em português · Legenda em português + inglês"
        );
        assert_eq!(
            tracks_text(
                Some((&por, &none)),
                Some((&por, &none)),
                Some((&eng, &none)),
                UiLang::En
            ),
            "Portuguese audio · Portuguese + English subtitles"
        );
        let streams = bokurano();
        let items = track_items(
            &streams,
            rpv_core::StreamKind::Subtitle,
            Some(3),
            Some(4),
            &["por".into()],
            &[],
            None,
            UiLang::Pt,
        );
        assert!(items.iter().find(|t| t.id == Some(3)).unwrap().active);
        assert!(!items.iter().find(|t| t.id == Some(3)).unwrap().secondary);
        assert!(!items.iter().find(|t| t.id == Some(4)).unwrap().active);
        assert!(items.iter().find(|t| t.id == Some(4)).unwrap().secondary);
        assert!(!items.iter().find(|t| t.id.is_none()).unwrap().secondary);

        let en_sec = Msg::HelpSubSecondary.text(UiLang::En);
        for lang in [UiLang::Pt, UiLang::Zh, UiLang::Ja] {
            assert_ne!(Msg::HelpSubSecondary.text(lang), en_sec);
            assert_ne!(
                Msg::SecondarySubtitle.text(lang),
                Msg::SecondarySubtitle.text(UiLang::En)
            );
        }
    }

    #[test]
    fn back_in_one_column_closes_fonts_directly_after_clearing_query() {
        let mut state = UiState {
            panel: Panel::Settings,
            section: 3,
            looks: LooksPage::Fonts,
            font_query: "noto".into(),
            ..Default::default()
        };
        assert!(state.back_in(true));
        assert!(state.font_query.is_empty());
        assert_eq!(state.looks, LooksPage::Fonts);
        assert!(state.back_in(true));
        assert_eq!(state.looks, LooksPage::Closed);
        assert!(!state.back_in(true));

        state.open_looks(LooksPage::Fonts);
        assert!(state.back_in(false));
        assert_eq!(state.looks, LooksPage::Open);
        assert!(state.back_in(false));
        assert_eq!(state.looks, LooksPage::Closed);
    }
}
