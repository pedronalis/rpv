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
    /// Local time of day now. Unix reads the time zone with `localtime_r`; elsewhere it is UTC.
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

/// Everything the interface draws that comes from the player.
#[derive(Clone, Debug, PartialEq)]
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

/// The Portuguese name of an ISO 639 language code; unknown codes stay as written.
pub fn language_name(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_lowercase();
    let name = match code.as_str() {
        "" | "und" | "zxx" | "mul" => return None,
        "por" | "pt" | "pt-br" | "pob" => "Português",
        "jpn" | "ja" => "Japonês",
        "eng" | "en" => "Inglês",
        "spa" | "es" => "Espanhol",
        "fre" | "fra" | "fr" => "Francês",
        "ger" | "deu" | "de" => "Alemão",
        "ita" | "it" => "Italiano",
        "chi" | "zho" | "zh" => "Chinês",
        "kor" | "ko" => "Coreano",
        "rus" | "ru" => "Russo",
        "ara" | "ar" => "Árabe",
        "hin" | "hi" => "Hindi",
        "pol" | "pl" => "Polonês",
        "dut" | "nld" | "nl" => "Holandês",
        "swe" | "sv" => "Sueco",
        "tur" | "tr" => "Turco",
        "ukr" | "uk" => "Ucraniano",
        "tha" | "th" => "Tailandês",
        "vie" | "vi" => "Vietnamita",
        "ind" | "id" => "Indonésio",
        "heb" | "he" => "Hebraico",
        "gre" | "ell" | "el" => "Grego",
        "cze" | "ces" | "cs" => "Tcheco",
        "hun" | "hu" => "Húngaro",
        "fin" | "fi" => "Finlandês",
        "nor" | "nob" | "no" => "Norueguês",
        "dan" | "da" => "Dinamarquês",
        "cat" | "ca" => "Catalão",
        "lat" | "la" => "Latim",
        _ => return Some(code),
    };
    Some(name.to_owned())
}

/// "Português · Português": the active audio and subtitle, by language, else by track title.
pub fn tracks_text(
    audio: Option<(&Option<String>, &Option<String>)>,
    subtitle: Option<(&Option<String>, &Option<String>)>,
) -> String {
    let name = |(language, title): (&Option<String>, &Option<String>)| {
        language
            .as_deref()
            .and_then(language_name)
            .or_else(|| title.clone())
    };
    let audio = audio.and_then(name);
    let subtitle = match subtitle {
        Some(track) => name(track).or_else(|| Some("Legenda".to_owned())),
        None => Some("Sem legenda".to_owned()),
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

/// A quick notice at the right edge (U3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Notice {
    Volume,
    Audio,
    Subtitle,
    Seek,
}

/// Countdown to the next episode (U4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Countdown {
    pub until: Instant,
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
            tracks_text(Some((&por, &none)), Some((&por, &title))),
            "Português · Português"
        );
        assert_eq!(
            tracks_text(Some((&jpn, &none)), None),
            "Japonês · Sem legenda"
        );
        assert_eq!(tracks_text(None, Some((&none, &title))), "Dekinai");
        assert_eq!(tracks_text(None, Some((&none, &none))), "Legenda");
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
}
