#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::*;
    fn track(index: u32, kind: StreamKind, lang: &str, default: bool, forced: bool) -> StreamInfo {
        StreamInfo {
            index,
            kind,
            codec: Codec::Aac,
            language: Some(lang.into()),
            title: None,
            default,
            forced,
            time_base: Rational { num: 1, den: 1000 },
            extradata: vec![],
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels: 2,
        }
    }
    #[test]
    fn language_preference_overrides_default_and_forced_breaks_subtitle_ties() {
        let tracks = [
            track(0, StreamKind::Audio, "eng", true, false),
            track(1, StreamKind::Audio, "jpn", false, false),
            track(2, StreamKind::Subtitle, "por", false, false),
            track(3, StreamKind::Subtitle, "por", false, true),
        ];
        let prefs = crate::settings::Settings::parse(
            "# comment\naudio-lang=jpn,ja,por,pt,eng,en\nsub-lang=por,pt,eng,en",
        )
        .preferences();
        assert_eq!(choose(&tracks, StreamKind::Audio, &prefs.audio), Some(1));
        assert_eq!(
            choose(&tracks, StreamKind::Subtitle, &prefs.subtitle),
            Some(3)
        );
        assert_eq!(
            choose(&tracks[..1], StreamKind::Audio, &prefs.audio),
            Some(0)
        );
        assert_eq!(
            choose(&tracks[..2], StreamKind::Subtitle, &prefs.subtitle),
            None
        );
    }
    #[test]
    fn aliases_and_missing_language_fall_back_to_default() {
        let tracks = [
            track(0, StreamKind::Audio, "und", true, false),
            track(1, StreamKind::Audio, "pt", false, false),
        ];
        assert_eq!(choose(&tracks, StreamKind::Audio, &["por".into()]), Some(1));
        assert_eq!(choose(&tracks, StreamKind::Audio, &["deu".into()]), Some(0));
    }
}

use rpv_core::{StreamInfo, StreamKind};
/// Track languages in order of preference; `rpv.conf` sets them through
/// [`crate::settings::Settings`].
#[derive(Clone, Debug)]
pub struct Preferences {
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
}
impl Default for Preferences {
    fn default() -> Self {
        let language = std::env::var("LC_ALL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("LANG").ok())
            .unwrap_or_else(|| "en".into());
        let language = language
            .split(['_', '.', '-'])
            .next()
            .unwrap_or("en")
            .to_lowercase();
        let list = vec![language, "eng".into(), "en".into()];
        Self {
            audio: list.clone(),
            subtitle: list,
        }
    }
}
/// One code per language, so `ja` and `jpn` compare equal.
pub fn canonical(lang: &str) -> &str {
    match lang {
        "ja" | "jpn" => "jpn",
        "pt" | "por" => "por",
        "en" | "eng" => "eng",
        "de" | "deu" | "ger" => "deu",
        "fr" | "fra" | "fre" => "fra",
        other => other,
    }
}
pub fn choose(streams: &[StreamInfo], kind: StreamKind, preferences: &[String]) -> Option<u32> {
    streams
        .iter()
        .filter(|s| s.kind == kind)
        .min_by_key(|s| {
            let rank = s
                .language
                .as_deref()
                .and_then(|l| {
                    preferences
                        .iter()
                        .position(|p| canonical(l) == canonical(p))
                })
                .unwrap_or(usize::MAX);
            (
                rank,
                !(kind == StreamKind::Subtitle && s.forced),
                !s.default,
                s.index,
            )
        })
        .map(|s| s.index)
}
