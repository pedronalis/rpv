//! Single source of truth for the player's keys, as the `?` / `F1` panel shows them.

use super::text::{Msg, UiLang};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Playback,
    WindowPanels,
    Navigation,
    ImageMotion,
    AudioSubtitles,
}

impl Group {
    /// The groups on each of the three columns.
    pub const THREE: [&'static [Group]; 3] = [
        &[Group::Playback, Group::WindowPanels],
        &[Group::Navigation, Group::ImageMotion],
        &[Group::AudioSubtitles],
    ];
    /// On two columns, about as many keys on each.
    pub const TWO: [&'static [Group]; 2] = [
        &[Group::Playback, Group::Navigation, Group::ImageMotion],
        &[Group::AudioSubtitles, Group::WindowPanels],
    ];
    pub const ONE: [&'static [Group]; 1] = [&[
        Group::Playback,
        Group::Navigation,
        Group::AudioSubtitles,
        Group::ImageMotion,
        Group::WindowPanels,
    ]];

    pub fn label(self, lang: UiLang) -> &'static str {
        match self {
            Group::Playback => Msg::HelpGroupPlayback,
            Group::WindowPanels => Msg::HelpGroupWindow,
            Group::Navigation => Msg::HelpGroupNavigation,
            Group::ImageMotion => Msg::HelpGroupImageMotion,
            Group::AudioSubtitles => Msg::HelpGroupAudioSub,
        }
        .text(lang)
    }
}

/// The word on one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Fixed(&'static str),
    Localized(Msg),
}

impl Key {
    pub fn text(self, lang: UiLang) -> &'static str {
        match self {
            Key::Fixed(s) => s,
            Key::Localized(msg) => msg.text(lang),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub group: Group,
    /// Each on a cap of its own.
    pub keys: &'static [Key],
    pub label: Msg,
}

const fn row(group: Group, keys: &'static [Key], label: Msg) -> Shortcut {
    Shortcut { group, keys, label }
}

pub const SHORTCUTS: &[Shortcut] = {
    use Group::{AudioSubtitles, ImageMotion, Navigation, Playback, WindowPanels};
    use Key::{Fixed as K, Localized as L};
    use Msg::*;
    &[
        row(Playback, &[L(HelpKeySpace), K("P")], HelpPlayPause),
        row(Playback, &[K("["), K("]"), K("Backspace")], HelpSpeed),
        row(Playback, &[K("L")], HelpLoop),
        row(Playback, &[K("Ctrl+R")], HelpResetOverrides),
        row(WindowPanels, &[K("F"), L(HelpKeyDblClick)], HelpFullscreen),
        row(WindowPanels, &[K("Ctrl+O")], OpenFile),
        row(WindowPanels, &[K("O")], HelpHudPin),
        row(WindowPanels, &[K("T")], HelpOnTop),
        row(WindowPanels, &[K("Tab")], HelpTracks),
        row(WindowPanels, &[K("I")], HelpStats),
        row(WindowPanels, &[K("S")], HelpSettings),
        row(WindowPanels, &[K("?"), K("F1")], HelpThisModal),
        row(WindowPanels, &[K("Esc")], HelpEscape),
        row(Navigation, &[K("←"), K("→")], HelpSeekShort),
        row(Navigation, &[K("↑"), K("↓")], HelpSeekLong),
        row(Navigation, &[K(","), K(".")], HelpFrameStep),
        row(Navigation, &[K("PgUp"), K("PgDn")], HelpChapter),
        row(Navigation, &[K("<"), K(">")], HelpPrevNext),
        row(ImageMotion, &[K("U")], HelpMotion),
        row(ImageMotion, &[K("B")], HelpAbHold),
        row(ImageMotion, &[K("Shift+B")], HelpAbCurtain),
        row(ImageMotion, &[K("Shift+S")], HelpScreenshotClean),
        row(ImageMotion, &[K("Ctrl+Shift+S")], HelpScreenshotSubs),
        row(ImageMotion, &[K("A")], HelpAspect),
        row(
            AudioSubtitles,
            &[K("9"), K("0"), L(HelpKeyWheel)],
            HelpVolume,
        ),
        row(AudioSubtitles, &[K("M")], HelpMute),
        row(AudioSubtitles, &[K("#")], HelpAudioCycle),
        row(AudioSubtitles, &[K("J"), K("V")], HelpSubCycle),
        row(AudioSubtitles, &[K("Alt+J")], HelpSubSecondary),
        row(
            AudioSubtitles,
            &[K("Z"), K("X"), K("Shift+Z")],
            HelpSubDelay,
        ),
        row(AudioSubtitles, &[K("Ctrl+←"), K("Ctrl+→")], HelpSubJump),
        row(AudioSubtitles, &[K("G"), K("Shift+G")], HelpSubScale),
        row(AudioSubtitles, &[K("R"), K("Shift+R")], HelpSubOffset),
        row(
            AudioSubtitles,
            &[K("Ctrl+\u{2212}"), K("Ctrl+="), K("Ctrl+0")],
            HelpAudioDelay,
        ),
    ]
};
