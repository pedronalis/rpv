use rpv_core::{StreamInfo, StreamKind};
use std::borrow::Cow;

/// Track languages in order of preference; `rpv.conf` sets them through
/// [`crate::settings::Settings`].
#[derive(Clone, Debug)]
pub struct Preferences {
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
}
impl Default for Preferences {
    fn default() -> Self {
        let language = crate::ui::text::system_locale().unwrap_or_else(|| "en".into());
        let language = language
            .split(['_', '.', '@', '-'])
            .next()
            .unwrap_or("en")
            .to_ascii_lowercase();
        let list = vec![language, "eng".into(), "en".into()];
        Self {
            audio: list.clone(),
            subtitle: list,
        }
    }
}

fn is_undetermined(lang: &str) -> bool {
    let trimmed = lang.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("und")
        || trimmed.eq_ignore_ascii_case("zxx")
        || trimmed.eq_ignore_ascii_case("mul")
}

/// One canonical lowercase ISO 639-2 code per language, normalizing BCP 47 subtags (`pt-BR` ->
/// `por`, `zh-Hant-TW` -> `chi`, `es-419` -> `spa`) and aliases (`pob`, `ja`, `ger`, `fre`, ...).
pub fn canonical(lang: &str) -> Cow<'_, str> {
    if let Some((codes, _)) = crate::ui::text::language_entry(lang) {
        return Cow::Borrowed(codes[0]);
    }
    let trimmed = lang.trim();
    let base = trimmed.split(['-', '_']).next().unwrap_or(trimmed);
    if base.bytes().all(|b| !b.is_ascii_uppercase()) {
        Cow::Borrowed(base)
    } else {
        Cow::Owned(base.to_ascii_lowercase())
    }
}

/// The canonical language of a track: its tag, or for an untagged one (`und`, empty or none) the
/// language its title names ("Português"). A real tag wins over a title that says otherwise.
pub fn track_language(stream: &StreamInfo) -> Option<String> {
    let tag = stream.language.as_deref().map(str::trim).unwrap_or("");
    if !is_undetermined(tag) {
        return Some(canonical(tag).into_owned());
    }
    if !(tag.is_empty() || tag.eq_ignore_ascii_case("und")) {
        // "zxx" (no speech) and "mul" (several) say what they are.
        return None;
    }
    let title = stream.title.as_deref()?;
    crate::ui::track_names::title_language(title).map(str::to_owned)
}

/// Picks the best stream of `kind` for `preferences`. For subtitles without audio context, full
/// dialogue is preferred over forced tracks; pass the chosen audio language to [`choose_subtitle`]
/// to prefer forced subtitles when audio already matches the subtitle language.
pub fn choose(streams: &[StreamInfo], kind: StreamKind, preferences: &[String]) -> Option<u32> {
    if kind == StreamKind::Subtitle {
        return choose_subtitle(streams, preferences, None);
    }
    streams
        .iter()
        .filter(|s| s.kind == kind)
        .min_by_key(|s| preference_key(s, preferences))
        .map(|s| s.index)
}

/// Includes incompatible candidates so callers can distinguish codec refusal from corruption.
pub fn ordered_audio<'a>(streams: &'a [StreamInfo], preferences: &[String]) -> Vec<&'a StreamInfo> {
    let mut candidates: Vec<_> = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .collect();
    candidates.sort_unstable_by_key(|s| preference_key(s, preferences));
    candidates
}

fn preference_key(s: &StreamInfo, preferences: &[String]) -> (usize, bool, u32) {
    let rank = track_language(s)
        .and_then(|lc| preferences.iter().position(|p| canonical(p) == lc))
        .unwrap_or(usize::MAX);
    (rank, !s.default, s.index)
}

/// Picks the best subtitle stream, preferring `forced` over full dialogue ONLY when the active
/// audio track is already in the same language as the subtitle.
pub fn choose_subtitle(
    streams: &[StreamInfo],
    preferences: &[String],
    audio_lang: Option<&str>,
) -> Option<u32> {
    let audio_canon = audio_lang
        .filter(|l| !is_undetermined(l))
        .map(|l| canonical(l).into_owned());
    streams
        .iter()
        .filter(|s| s.kind == StreamKind::Subtitle)
        .min_by_key(|s| {
            let sub_canon = track_language(s);
            let rank = sub_canon
                .as_deref()
                .and_then(|sc| preferences.iter().position(|p| canonical(p) == sc))
                .unwrap_or(usize::MAX);
            let same_as_audio = match (audio_canon.as_deref(), sub_canon.as_deref()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            // Prefer forced signs/foreign-dialogue tracks when audio already matches the language;
            // otherwise prefer full dialogue (`forced == false`) over signs-only forced tracks.
            let forced_penalty = if same_as_audio { !s.forced } else { s.forced };
            (rank, forced_penalty, !s.default, s.index)
        })
        .map(|s| s.index)
}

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
    fn language_preference_and_forced_follow_active_audio_language() {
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
        // Japanese audio + Portuguese subtitles: pick full dialogue (2), not forced signs (3).
        assert_eq!(
            choose_subtitle(&tracks, &prefs.subtitle, Some("jpn")),
            Some(2)
        );
        // Portuguese audio + Portuguese subtitles: prefer forced track (3).
        assert_eq!(
            choose_subtitle(&tracks, &prefs.subtitle, Some("pt-BR")),
            Some(3)
        );
        // Without audio context, prefer full dialogue (2).
        assert_eq!(
            choose(&tracks, StreamKind::Subtitle, &prefs.subtitle),
            Some(2)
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
    fn bcp47_case_and_full_iso_aliases_match_cleanly() {
        assert_eq!(canonical("pt-BR"), "por");
        assert_eq!(canonical("POB"), "por");
        assert_eq!(canonical("es-419"), "spa");
        assert_eq!(canonical("zh-Hant-TW"), "chi");
        assert_eq!(canonical("zho"), "chi");
        assert_eq!(canonical("KO"), "kor");
        assert_eq!(canonical("it-IT"), "ita");
        assert_eq!(canonical("RU"), "rus");
        assert_eq!(canonical("ger"), "ger");
        assert_eq!(canonical("deu"), "ger");
        assert_eq!(canonical("de"), "ger");
        assert_eq!(canonical("fr"), "fre");
        assert_eq!(canonical("fra"), "fre");
        let tracks = [
            track(0, StreamKind::Audio, "und", true, false),
            track(1, StreamKind::Audio, "pt-BR", false, false),
            track(2, StreamKind::Audio, "zh-Hans", false, false),
            track(3, StreamKind::Audio, "es-MX", false, false),
        ];
        assert_eq!(choose(&tracks, StreamKind::Audio, &["pob".into()]), Some(1));
        assert_eq!(choose(&tracks, StreamKind::Audio, &["zho".into()]), Some(2));
        assert_eq!(choose(&tracks, StreamKind::Audio, &["es".into()]), Some(3));
        assert_eq!(choose(&tracks, StreamKind::Audio, &["deu".into()]), Some(0));
    }
    fn titled(index: u32, kind: StreamKind, lang: Option<&str>, title: &str) -> StreamInfo {
        StreamInfo {
            language: lang.map(Into::into),
            title: Some(title.into()),
            ..track(index, kind, "und", false, false)
        }
    }
    #[test]
    fn an_untagged_track_takes_the_language_its_title_names() {
        let por = ["por".to_owned(), "pt".to_owned()];
        // Each spelling the title reader knows, on an "und", empty or missing tag.
        for (tag, title) in [
            (Some("und"), "Português"),
            (Some("UND"), "Portuguese"),
            (Some(""), "Portugues (Brasil)"),
            (None, "[PT-BR] Legendas completas"),
            (Some("und"), "Português Brasileiro SDH"),
            (Some("und"), "Brazilian Portuguese - Full"),
        ] {
            let tracks = [
                track(0, StreamKind::Subtitle, "eng", true, false),
                titled(1, StreamKind::Subtitle, tag, title),
            ];
            assert_eq!(choose_subtitle(&tracks, &por, None), Some(1), "{title}");
            let audio = [
                track(0, StreamKind::Audio, "jpn", true, false),
                titled(1, StreamKind::Audio, tag, title),
            ];
            assert_eq!(choose(&audio, StreamKind::Audio, &por), Some(1), "{title}");
        }
        // A real tag wins over a title that says otherwise.
        let tracks = [
            titled(0, StreamKind::Subtitle, Some("eng"), "Português"),
            titled(1, StreamKind::Subtitle, Some("und"), "Português"),
        ];
        assert_eq!(choose_subtitle(&tracks, &por, None), Some(1));
        assert_eq!(track_language(&tracks[0]).as_deref(), Some("eng"));
        // "zxx" and "mul" say what they are; no clue at all ranks as before.
        for (tag, title) in [
            (Some("zxx"), "Português"),
            (Some("mul"), "Português"),
            (Some("und"), "Signs & Songs"),
            (Some("und"), "Commentary"),
            (Some("und"), "E-AC-3 5.1"),
        ] {
            assert_eq!(
                track_language(&titled(0, StreamKind::Audio, tag, title)),
                None,
                "{tag:?} {title}"
            );
        }
        let tracks = [
            track(0, StreamKind::Subtitle, "und", false, false),
            track(1, StreamKind::Subtitle, "und", true, false),
        ];
        assert_eq!(choose_subtitle(&tracks, &por, None), Some(1));
        // The audio's language read from its title makes a forced subtitle of it win.
        let tracks = [
            titled(0, StreamKind::Audio, Some("und"), "Português"),
            track(1, StreamKind::Subtitle, "por", false, false),
            track(2, StreamKind::Subtitle, "por", false, true),
        ];
        let audio = track_language(&tracks[0]);
        assert_eq!(choose_subtitle(&tracks, &por, audio.as_deref()), Some(2));
        // Other languages and spellings: endonyms, region words aside, CJK names.
        for (title, code) in [
            ("Latin American Spanish", "spa"),
            ("Español (Latinoamérica)", "spa"),
            ("English SDH", "eng"),
            ("日本語", "jpn"),
            ("Japonês", "jpn"),
            ("es-419", "spa"),
        ] {
            let t = titled(0, StreamKind::Subtitle, Some("und"), title);
            assert_eq!(track_language(&t).as_deref(), Some(code), "{title}");
        }
    }
}
