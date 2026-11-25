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
    /// What tells tracks of one language apart: "Álamo AC3 2.0", "Dekinai · ASS".
    pub detail: Option<String>,
    pub active: bool,
}

/// One row of the information panel: "Vídeo", "H.264 High 10", "1280×720 · …".
#[derive(Clone, Debug, PartialEq)]
pub struct InfoRow {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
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
    /// 0 to 100.
    pub volume: u8,
    pub muted: bool,
    pub paused: bool,
    pub clock: ClockTime,
    pub fullscreen: bool,
    /// Audio streams for the tracks panel and the audio notice.
    pub audio: Vec<TrackItem>,
    /// Subtitle streams and the closing "Sem legenda" entry.
    pub subtitles: Vec<TrackItem>,
    /// The information panel; filled only while it is open.
    pub info: Vec<InfoRow>,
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

/// "Português · Português": the active audio and subtitle, by language, else by track title.
pub fn tracks_text(
    audio: Option<(&Option<String>, &Option<String>)>,
    subtitle: Option<(&Option<String>, &Option<String>)>,
    lang: UiLang,
) -> String {
    let name = |(language, title): (&Option<String>, &Option<String>)| {
        language
            .as_deref()
            .and_then(|code| language_name(code, lang))
            .or_else(|| title.clone())
    };
    let audio = audio.and_then(name);
    let subtitle = match subtitle {
        Some(track) => name(track).or_else(|| Some(Msg::Subtitles.text(lang).to_owned())),
        None => Some(Msg::NoSubtitles.text(lang).to_owned()),
    };
    [audio, subtitle]
        .into_iter()
        .flatten()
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
}

/// A quick notice at the right edge (mockup 3): what a key just changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Notice {
    /// Volume level, or "Mudo" while muted (`9`, `0`, `m`).
    Volume,
    /// The audio track now playing (`#`).
    Audio,
    /// The subtitle now shown, or "Sem legenda" (`j`, `v`).
    Subtitle,
    /// A jump of this many seconds (the arrows).
    Seek(i32),
    /// A changed setting could not be written to `rpv.conf`.
    NotSaved,
    /// A changed setting could not be put to work; the previous one is back.
    NotApplied,
    /// The interpolation mode `u` turned to; `None`: it cannot be built (image quality off).
    Interp(Option<crate::interp::Mode>),
}

/// How long a notice stays on screen.
pub const NOTICE: std::time::Duration = std::time::Duration::from_millis(1500);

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
    /// The new name being typed for the active look.
    pub name_edit: Option<NameEdit>,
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
    /// Shown while the mouse moved recently, while paused and while a panel is open.
    pub fn visible(&self, now: Instant, paused: bool) -> bool {
        paused || self.panel != Panel::None || self.visible_until.is_some_and(|t| now < t)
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
    /// Opens section `section` of the one-column panel, at its top.
    pub fn open_section(&mut self, section: u8) {
        (self.section, self.scroll) = (section, 0.0);
        self.close_looks();
    }
    /// Opens the page of subtitle looks at its top, or the font list on it; `Closed` goes
    /// back to the settings.
    pub fn open_looks(&mut self, page: LooksPage) {
        if self.looks == LooksPage::Closed || page == LooksPage::Closed {
            self.scroll = 0.0;
        }
        self.looks = page;
        // Below zero: the layout opens the list with the look's font in its middle.
        self.font_scroll = if page == LooksPage::Fonts { -1.0 } else { 0.0 };
        self.name_edit = None;
    }
    fn close_looks(&mut self) {
        (self.looks, self.font_scroll, self.name_edit) = (LooksPage::Closed, 0.0, None);
    }
    /// Esc on the page of looks: drops the name being typed, closes the font list, then the
    /// page. `false` when there is nothing of it open.
    pub fn back(&mut self) -> bool {
        if self.name_edit.take().is_some() {
            return true;
        }
        match self.looks {
            LooksPage::Closed => return false,
            LooksPage::Fonts => self.open_looks(LooksPage::Open),
            LooksPage::Open => self.open_looks(LooksPage::Closed),
        }
        true
    }
    /// Scrolls the font list, which the layout shows scrolled by `now`, by `by` pixels
    /// within `max`.
    pub fn scroll_fonts_by(&mut self, now: f32, by: f32, max: f32) {
        self.font_scroll = (now + by).clamp(0.0, max.max(0.0));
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

/// The entries of the tracks panel for the streams of `kind`, with `active` marked. Subtitles
/// end with "Sem legenda", active when no subtitle shows.
pub fn track_items(
    streams: &[rpv_core::StreamInfo],
    kind: rpv_core::StreamKind,
    active: Option<u32>,
    lang: UiLang,
) -> Vec<TrackItem> {
    let subtitle = kind == rpv_core::StreamKind::Subtitle;
    let mut items: Vec<TrackItem> = streams
        .iter()
        .filter(|s| s.kind == kind)
        .enumerate()
        .map(|(n, s)| {
            let language = s
                .language
                .as_deref()
                .and_then(|code| language_name(code, lang));
            let codec = codec_name(&s.codec);
            let title = s.title.clone().filter(|t| !t.trim().is_empty());
            let (name, title) = match (language, title) {
                (Some(language), title) => (language, title),
                (None, Some(title)) => (title, None),
                (None, None) => (Msg::Track.fill(lang, n + 1), None),
            };
            let detail = if subtitle {
                Some(title.map_or(codec.clone(), |t| format!("{t} · {codec}")))
            } else {
                title.or_else(|| {
                    Some(match channels_text(s.channels, lang) {
                        Some(layout) => format!("{codec} {layout}"),
                        None => codec,
                    })
                })
            };
            TrackItem {
                id: Some(s.index),
                name,
                detail,
                active: active == Some(s.index),
            }
        })
        .collect();
    if subtitle {
        items.push(TrackItem {
            id: None,
            name: Msg::NoSubtitles.text(lang).to_owned(),
            detail: None,
            active: active.is_none(),
        });
    }
    items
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
        5 | 6 => "BT.601",
        9 => "BT.2020",
        11 | 12 => "P3",
        _ => return None,
    };
    Some(match transfer {
        16 => format!("{primaries} PQ"),
        18 => format!("{primaries} HLG"),
        _ => primaries.to_owned(),
    })
}

/// The rows of the information panel (mockup 5).
pub fn info_rows(facts: &MediaFacts, lang: UiLang) -> Vec<InfoRow> {
    let join = |parts: Vec<Option<String>>| {
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    };
    let mut rows = vec![InfoRow {
        label: Msg::File.text(lang).into(),
        value: facts.file_name.clone(),
        detail: join(vec![
            facts.container.clone(),
            facts.size_bytes.map(|b| size_text(b, lang)),
            facts.duration.map(|d| time_text(d, Some(d))),
        ]),
    }];
    if let Some(v) = &facts.video {
        rows.push(InfoRow {
            label: Msg::Video.text(lang).into(),
            value: v.codec.clone(),
            detail: join(vec![
                (v.width > 0 && v.height > 0).then(|| format!("{}×{}", v.width, v.height)),
                v.frame_rate
                    .map(|r| Msg::FramesPerSecond.fill(lang, lang.decimal(r, 3))),
                v.bits.map(|b| Msg::Bits.fill(lang, b)),
                v.color.clone(),
                v.hardware.map(|gpu| {
                    if gpu {
                        Msg::DecodedOnCard
                    } else {
                        Msg::DecodedOnProcessor
                    }
                    .text(lang)
                    .to_owned()
                }),
            ]),
        });
    }
    if let Some(a) = &facts.audio {
        let value = match channels_text(a.channels, lang) {
            Some(layout) => format!("{} {layout}", a.codec),
            None => a.codec.clone(),
        };
        rows.push(InfoRow {
            label: Msg::Audio.text(lang).into(),
            value,
            detail: (a.sample_rate > 0)
                .then(|| format!("{} kHz", lang.decimal(f64::from(a.sample_rate) / 1000.0, 1))),
        });
    }
    match (&facts.subtitle, facts.has_subtitles) {
        (Some(codec), _) => rows.push(InfoRow {
            label: Msg::Subtitles.text(lang).into(),
            value: codec.clone(),
            detail: None,
        }),
        (None, true) => rows.push(InfoRow {
            label: Msg::Subtitles.text(lang).into(),
            value: Msg::NoSubtitles.text(lang).into(),
            detail: None,
        }),
        (None, false) => {}
    }
    if let Some(s) = &facts.screen {
        rows.push(InfoRow {
            label: Msg::Screen.text(lang).into(),
            value: format!("{}×{}", s.width, s.height),
            detail: join(vec![
                s.pace
                    .map(|p| p.hz)
                    .or(s.refresh_hz)
                    .map(|hz| format!("{} Hz", lang.decimal(hz, 2))),
                s.pace.filter(|p| p.vrr).map(|_| "VRR".to_owned()),
                s.pace.map(|p| Msg::PerFrame.fill(lang, p.per_frame)),
                s.interp.map(|m| m.text(lang).to_owned()),
                Some(if s.hdr { "HDR" } else { "SDR" }.to_owned()),
                (s.missed > 0).then(|| missed_text(s.missed, lang)),
            ]),
        });
    }
    rows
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
            tracks_text(Some((&por, &none)), Some((&por, &title)), UiLang::Pt),
            "Português · Português"
        );
        assert_eq!(
            tracks_text(Some((&jpn, &none)), None, UiLang::Pt),
            "Japonês · Sem legenda"
        );
        assert_eq!(
            tracks_text(None, Some((&none, &title)), UiLang::Pt),
            "Dekinai"
        );
        assert_eq!(
            tracks_text(None, Some((&none, &none)), UiLang::Pt),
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
        state.panel = Panel::Info;
        assert!(state.visible(start + IDLE * 3, false));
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
            track_items(&streams, StreamKind::Audio, Some(1), UiLang::Pt),
            fixture.audio
        );
        assert_eq!(
            track_items(&streams, StreamKind::Subtitle, Some(3), UiLang::Pt),
            fixture.subtitles
        );
        let off = track_items(&streams, StreamKind::Subtitle, None, UiLang::Pt);
        assert_eq!(
            off.iter()
                .filter(|t| t.active)
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            [None]
        );
        // Without language or title: numbered, with the codec and layout.
        let bare = vec![stream(
            7,
            StreamKind::Audio,
            rpv_core::Codec::Opus,
            None,
            None,
        )];
        let items = track_items(&bare, StreamKind::Audio, None, UiLang::Pt);
        assert_eq!(items[0].name, "Faixa 1");
        assert_eq!(items[0].detail.as_deref(), Some("Opus 2.0"));
        assert!(!items[0].active);
    }

    #[test]
    fn information_reads_like_mockup_five_with_what_the_player_knows() {
        let streams = bokurano();
        let facts = MediaFacts {
            file_name: "Bokurano 18 - Realidade.mkv".into(),
            container: None,
            size_bytes: Some(548_928_626),
            duration: Some(1397.984),
            video: Some(VideoFacts {
                codec: video_codec(&streams[0]),
                width: 1280,
                height: 720,
                frame_rate: Some(24000.0 / 1001.0),
                bits: None,
                color: None,
                hardware: Some(false),
            }),
            audio: Some(AudioFacts {
                codec: codec_name(&streams[1].codec),
                channels: 2,
                sample_rate: 48000,
            }),
            subtitle: Some(codec_name(&streams[3].codec)),
            has_subtitles: true,
            screen: Some(ScreenFacts {
                width: 2560,
                height: 1440,
                refresh_hz: Some(165.0),
                hdr: false,
                missed: 0,
                pace: None,
                interp: None,
            }),
        };
        // The mockup rounded the size up; the file has 548 928 626 bytes, 523.5 MiB.
        let (_, fixture, _) = crate::ui::Screen::Info.fixture((2560, 1440)).unwrap();
        let mut rows = info_rows(&facts, UiLang::Pt);
        assert_eq!(rows[0].detail.as_deref(), Some("523 MB · 23:17"));
        rows[0].detail = Some("524 MB · 23:17".into());
        assert_eq!(rows, fixture.info);
        // What the mockup leaves out is added when known, and dropped when not.
        let mut more = facts.clone();
        more.container = Some("Matroska".into());
        let video = more.video.as_mut().unwrap();
        video.bits = Some(10);
        video.color = color_text(1, 1);
        video.hardware = Some(true);
        let rows = info_rows(&more, UiLang::Pt);
        assert_eq!(rows[0].detail.as_deref(), Some("Matroska · 523 MB · 23:17"));
        assert_eq!(
            rows[1].detail.as_deref(),
            Some("1280×720 · 23,976 quadros/s · 10 bits · BT.709 · decodificado na placa de vídeo")
        );
        let mut less = facts.clone();
        less.video.as_mut().unwrap().frame_rate = None;
        less.screen.as_mut().unwrap().refresh_hz = None;
        less.subtitle = None;
        less.size_bytes = None;
        let rows = info_rows(&less, UiLang::Pt);
        assert_eq!(rows[0].detail.as_deref(), Some("23:17"));
        assert_eq!(
            rows[1].detail.as_deref(),
            Some("1280×720 · decodificado no processador")
        );
        assert_eq!(rows[3].value, "Sem legenda");
        assert_eq!(rows[4].detail.as_deref(), Some("SDR"));
        // Frames that missed their refresh are told after the screen, only when there are some.
        less.screen.as_mut().unwrap().missed = 3;
        assert_eq!(
            info_rows(&less, UiLang::Pt)[4].detail.as_deref(),
            Some("SDR · 3 quadros perdidos")
        );
        more.screen.as_mut().unwrap().missed = 1;
        assert_eq!(
            info_rows(&more, UiLang::Pt)[4].detail.as_deref(),
            Some("165 Hz · SDR · 1 quadro perdido")
        );
        // Exact pacing tells its own rate and presents per source frame.
        more.screen.as_mut().unwrap().pace = Some(ScreenPace {
            hz: 143.856,
            per_frame: 6,
            vrr: true,
        });
        assert_eq!(
            info_rows(&more, UiLang::Pt)[4].detail.as_deref(),
            Some("143,86 Hz · VRR · 6 por quadro · SDR · 1 quadro perdido")
        );
        more.screen.as_mut().unwrap().interp = Some(Msg::InterpCamera);
        assert_eq!(
            info_rows(&more, UiLang::Pt)[4].detail.as_deref(),
            Some(
                "143,86 Hz · VRR · 6 por quadro · interpolação da câmera · SDR · 1 quadro perdido"
            )
        );
        assert_eq!(missed_text(1204, UiLang::Pt), "1.204 quadros perdidos");
        assert_eq!(
            missed_text(1_000_000, UiLang::Pt),
            "1.000.000 quadros perdidos"
        );
        less.has_subtitles = false;
        assert!(
            info_rows(&less, UiLang::Pt)
                .iter()
                .all(|r| r.label != "Legenda")
        );
        assert_eq!(color_text(9, 16).as_deref(), Some("BT.2020 PQ"));
        assert_eq!(color_text(2, 2), None);
        assert_eq!(size_text(1_500_000_000, UiLang::Pt), "1,4 GB");
        assert_eq!(UiLang::Pt.decimal(44.1, 1), "44,1");
        assert_eq!(UiLang::Pt.decimal(59.94, 2), "59,94");
    }

    #[test]
    fn data_texts_follow_the_interface_language() {
        let (por, jpn, none) = (Some("por".to_owned()), Some("jpn".to_owned()), None);
        assert_eq!(
            tracks_text(Some((&jpn, &none)), None, UiLang::En),
            "Japanese · No subtitles"
        );
        assert_eq!(
            tracks_text(Some((&por, &none)), Some((&por, &none)), UiLang::Ja),
            "ポルトガル語 · ポルトガル語"
        );
        assert_eq!(Notice::seek_text(-60, UiLang::Zh), "\u{2212}1 分钟");
        assert_eq!(missed_text(1204, UiLang::En), "1,204 missed frames");
        assert_eq!(size_text(1_500_000_000, UiLang::En), "1.4 GB");
        let facts = MediaFacts {
            file_name: "a.mkv".into(),
            video: Some(VideoFacts {
                codec: "HEVC".into(),
                frame_rate: Some(23.976),
                hardware: Some(true),
                ..Default::default()
            }),
            has_subtitles: true,
            ..Default::default()
        };
        let rows = info_rows(&facts, UiLang::En);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["File", "Video", "Subtitles"]);
        assert_eq!(
            rows[1].detail.as_deref(),
            Some("23.976 fps · decoded on the graphics card")
        );
        assert_eq!(rows[2].value, "No subtitles");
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
}
