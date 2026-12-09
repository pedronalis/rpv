//! What a track's title says beyond its language: the region, the kind of subtitle
//! ("Forçada", "SDH"), and whatever words are left ("Original theatrical 4.0").

use super::text::{Msg, UiLang, language_entry, language_named, language_words};

/// A region or a script a track's language comes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Region {
    Brazil,
    Portugal,
    LatinAmerica,
    Spain,
    Canada,
    France,
    Uk,
    Us,
    Simplified,
    Traditional,
}

impl Region {
    pub fn msg(self) -> Msg {
        match self {
            Region::Brazil => Msg::RegionBrazil,
            Region::Portugal => Msg::RegionPortugal,
            Region::LatinAmerica => Msg::RegionLatinAmerica,
            Region::Spain => Msg::RegionSpain,
            Region::Canada => Msg::RegionCanada,
            Region::France => Msg::RegionFrance,
            Region::Uk => Msg::RegionUk,
            Region::Us => Msg::RegionUs,
            Region::Simplified => Msg::ScriptSimplified,
            Region::Traditional => Msg::ScriptTraditional,
        }
    }
    /// A script tells two Chinese tracks apart even when the file has only one of them.
    pub fn is_script(self) -> bool {
        matches!(self, Region::Simplified | Region::Traditional)
    }
}

/// What a track title says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub region: Option<Region>,
    /// "Forçada", "SDH", in the order found.
    pub tags: Vec<Msg>,
    /// The words left once language, region and tags are gone; `None` when nothing but codec
    /// and channel words remain.
    pub rest: Option<String>,
}

/// Region words; "european" and "iberian" depend on the language.
fn region_of(word: &str, base: &str) -> Option<Region> {
    Some(match word {
        "brazil" | "brasil" | "brazilian" | "brasileiro" | "br" | "ptbr" | "pob" => Region::Brazil,
        "portugal" | "pt-pt" => Region::Portugal,
        "european" | "europeu" | "iberian" if base == "por" => Region::Portugal,
        "european" | "europeo" | "iberian" | "spain" | "españa" | "espana" | "castilian"
        | "castellano" | "es-es" => Region::Spain,
        "latin" | "latino" | "latina" | "latinoamérica" | "latinoamerica" | "latam" | "419"
        | "america" | "américa" | "es-419" => Region::LatinAmerica,
        "canada" | "canadá" | "canadian" | "quebec" | "québec" | "fr-ca" => Region::Canada,
        "france" | "fr-fr" => Region::France,
        "uk" | "british" | "gb" | "en-gb" => Region::Uk,
        "us" | "usa" | "american" | "en-us" => Region::Us,
        "simplified" | "hans" | "chs" | "简体" | "簡体" | "zh-hans" | "zh-cn" => {
            Region::Simplified
        }
        "traditional" | "hant" | "cht" | "繁体" | "繁體" | "zh-hant" | "zh-tw" | "zh-hk" => {
            Region::Traditional
        }
        _ => return None,
    })
}

fn tag_of(word: &str, subtitle: bool) -> Option<Msg> {
    Some(match word {
        "forced" | "forçada" | "forcada" | "forçadas" | "forçado" | "forzada" | "forzados" => {
            Msg::TagForced
        }
        "sdh" | "cc" | "hi" | "hearing" | "impaired" | "closed" | "captions" => Msg::TagSdh,
        "stripped" => Msg::TagDialogue,
        "dubtitle" | "dubtitles" if subtitle => Msg::TagDub,
        "signs" | "songs" | "s&s" | "letreiros" | "placas" | "cartazes" => Msg::TagSigns,
        "commentary" | "comentário" | "comentario" | "commentaire" | "kommentar" => {
            Msg::TagCommentary
        }
        _ => return None,
    })
}

/// Words that never tell a track apart on their own: codecs, channels, sources.
fn is_noise(word: &str) -> bool {
    const NOISE: &[&str] = &[
        "srt",
        "ass",
        "ssa",
        "pgs",
        "sup",
        "subrip",
        "vobsub",
        "webvtt",
        "vtt",
        "aac",
        "ac3",
        "eac3",
        "e-ac-3",
        "ac-3",
        "ac",
        "e",
        "dts",
        "dts-hd",
        "hd",
        "ma",
        "truehd",
        "atmos",
        "flac",
        "opus",
        "mp3",
        "mp2",
        "pcm",
        "lpcm",
        "ddp",
        "dd",
        "dd+",
        "dolby",
        "digital",
        "stereo",
        "mono",
        "surround",
        "ch",
        "2ch",
        "6ch",
        "8ch",
        "mp4a.40.2",
        "default",
        "full",
        "completo",
        "complete",
        "dialogue",
        "dialog",
        "diálogos",
        "dialogos",
        "ut",
        "cr",
        "sub",
        "subs",
        "subtitle",
        "subtitles",
        "legenda",
        "legendas",
        "audio",
        "áudio",
        "dual",
        "web",
        "dl",
        "bd",
        "bluray",
        "dvd",
        "tv",
        "kbps",
        "track",
        "faixa",
    ];
    NOISE.contains(&word)
        || (!word.is_empty()
            && word
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == 'x'))
}

/// Language words beyond the table's own names: endonyms and short codes, each with the code
/// of the language it names.
const MORE: &[(&str, &str)] = &[
    ("portugues", "por"),
    ("español", "spa"),
    ("espanol", "spa"),
    ("français", "fre"),
    ("francais", "fre"),
    ("deutsch", "ger"),
    ("italiano", "ita"),
    ("nederlands", "dut"),
    ("polski", "pol"),
    ("svenska", "swe"),
    ("türkçe", "tur"),
    ("norsk", "nor"),
    ("bokmål", "nor"),
    ("dansk", "dan"),
    ("suomi", "fin"),
    ("magyar", "hun"),
    ("čeština", "cze"),
    ("català", "cat"),
    ("euskara", "baq"),
    ("galego", "glg"),
    ("hrvatski", "hrv"),
    ("română", "rum"),
    ("русский", "rus"),
    ("한국어", "kor"),
    ("日本語", "jpn"),
    ("中文", "chi"),
    ("mandarin", "chi"),
    ("cantonese", "chi"),
    ("jap", "jpn"),
    ("jp", "jpn"),
    ("eng", "eng"),
    ("esp", "spa"),
    ("ger", "ger"),
    ("fre", "fre"),
    ("ita", "ita"),
    ("rus", "rus"),
    ("chi", "chi"),
    ("kor", "kor"),
    ("por", "por"),
    ("spa", "spa"),
    ("jpn", "jpn"),
];

fn is_language_word(word: &str, own_codes: &[&str]) -> bool {
    own_codes.contains(&word)
        || MORE.iter().any(|&(w, _)| w == word)
        || language_words().contains(word)
}

/// The language a track title names ("Português", "English SDH", "PT-BR", "日本語"), as the first
/// code of its [`language_entry`]: the first word, region and tag words aside, that is a language
/// name, an endonym or short code of [`MORE`], or a code with its region. `None` when none is.
pub fn title_language(title: &str) -> Option<&'static str> {
    words(title).into_iter().find_map(|(start, end)| {
        let k = key(&title[start..end]);
        let code = match k.split_once('-') {
            // "PT-BR", "es-419", "zh-Hans": a code, then its region.
            Some((code, rest)) => (region_of(&k, "").is_some()
                || rest.split('-').all(|r| region_of(r, "").is_some()))
            .then_some(code)?,
            None if region_of(&k, "").is_some() || tag_of(&k, true).is_some() => return None,
            None => MORE
                .iter()
                .find(|&&(w, _)| w == k)
                .map(|&(_, code)| code)
                .or_else(|| language_named(&k))?,
        };
        language_entry(code).map(|(codes, _)| codes[0])
    })
}

/// The words of a title with their byte spans; brackets, pipes, commas and underscores split
/// words, a lone dash or colon is kept as a separator.
fn words(title: &str) -> Vec<(usize, usize)> {
    let split = |c: char| c.is_whitespace() || "[](){}|·,_>".contains(c);
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in title.char_indices() {
        match (split(c), start) {
            (true, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, title.len()));
    }
    out
}

/// The matching form of a word: lowercase, outer punctuation off.
fn key(word: &str) -> String {
    word.trim_matches(|c: char| "-:./'\"!?;".contains(c))
        .to_lowercase()
}

/// Reads `title` of a track in `language` (an ISO 639 code).
pub fn read(language: Option<&str>, title: Option<&str>, forced: bool, subtitle: bool) -> Reading {
    let entry = language.and_then(language_entry);
    let own_codes: &[&str] = entry.map_or(&[], |(codes, _)| codes);
    let base = own_codes.first().copied().unwrap_or("");
    let mut reading = Reading::default();
    if let Some(code) = language {
        // "pt-BR", "es-419", "zh-Hans": the region rides after the base code.
        let code = code.trim().to_ascii_lowercase();
        reading.region = code
            .split(['-', '_'])
            .skip(1)
            .find_map(|part| region_of(part, base));
    }
    let title = title.map(str::trim).unwrap_or("");
    // Each word: kept, or dropped as language, region or tag.
    let mut kept: Vec<(usize, usize)> = Vec::new();
    let mut commentary_end = None;
    for (start, end) in words(title) {
        let word = &title[start..end];
        let k = key(word);
        let parts: Vec<&str> = k.split('-').filter(|p| !p.is_empty()).collect();
        let tag = tag_of(&k, subtitle);
        let region = region_of(&k, base).or_else(|| {
            // "PT-BR": every part a language or region word.
            (parts.len() > 1
                && parts
                    .iter()
                    .all(|p| region_of(p, base).is_some() || is_language_word(p, own_codes)))
            .then(|| parts.iter().find_map(|p| region_of(p, base)))
            .flatten()
        });
        if let Some(tag) = tag {
            if !reading.tags.contains(&tag) {
                reading.tags.push(tag);
            }
            if tag == Msg::TagCommentary && commentary_end.is_none() {
                commentary_end = Some(end);
            }
        } else if let Some(region) = region {
            reading.region.get_or_insert(region);
        } else if k.is_empty() || !is_language_word(&k, own_codes) {
            kept.push((start, end));
        }
    }
    if forced && subtitle && !reading.tags.contains(&Msg::TagForced) {
        reading.tags.insert(0, Msg::TagForced);
    }
    let signs = reading.tags.contains(&Msg::TagSigns);
    let rest = if let Some(end) = commentary_end {
        // Who comments, as written: "by director John Doe, actor Jane Roe".
        let mut tail = title[end..].trim_start_matches(|c: char| " :-–—".contains(c));
        for lead in [
            "track ", "with ", "by ", "com ", "de ", "por ", "avec ", "mit ",
        ] {
            if tail
                .as_bytes()
                .get(..lead.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(lead.as_bytes()))
            {
                tail = &tail[lead.len()..];
            }
        }
        tail.trim().to_owned()
    } else {
        // The kept words with the text between them; separators at the ends go.
        let kept: Vec<(usize, usize)> = kept
            .into_iter()
            .filter(|&(s, e)| {
                let k = key(&title[s..e]);
                !(signs && matches!(k.as_str(), "and" | "&" | "e" | "y"))
            })
            .collect();
        let mut text = String::new();
        for (n, &(s, e)) in kept.iter().enumerate() {
            if n > 0 {
                let gap = &title[kept[n - 1].1..s];
                let joined = gap
                    .chars()
                    .any(|c| !c.is_whitespace() && !"[](){}|_".contains(c));
                text.push_str(if joined { gap.trim() } else { "" });
                text.push(' ');
            }
            text.push_str(&title[s..e]);
        }
        let text = text.replace(" ,", ",");
        text.trim_matches(|c: char| c.is_whitespace() || "-:|/·,".contains(c))
            .to_owned()
    };
    let meaningful = words(&rest).iter().any(|&(s, e)| {
        let k = key(&rest[s..e]);
        !k.is_empty() && !is_noise(&k) && k != "&"
    });
    reading.rest = meaningful.then_some(rest);
    reading
}

/// The second line of an entry: tags, then the rest.
pub fn detail(reading: &Reading, lang: UiLang) -> Option<String> {
    let parts: Vec<String> = reading
        .tags
        .iter()
        .map(|t| t.text(lang).to_owned())
        .chain(reading.rest.clone())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `name` with accents folded and lowercased, for ordering.
pub fn fold(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(language: &str, title: &str, subtitle: bool) -> (Option<Region>, Option<String>) {
        let r = read(Some(language), Some(title), false, subtitle);
        (r.region, detail(&r, UiLang::Pt))
    }

    #[test]
    fn real_titles_read_as_region_tags_and_what_is_left() {
        use Region::*;
        let s = |x: &str| Some(x.to_owned());
        // Devil May Cry, 42 subtitles.
        assert_eq!(
            d("por", "Portuguese (Brazil) [Forced]", true),
            (Some(Brazil), s("Forçada"))
        );
        assert_eq!(d("por", "Portuguese (Brazil)", true), (Some(Brazil), None));
        assert_eq!(
            d("por", "Portuguese (Brazil) [Dubtitle]", true),
            (Some(Brazil), s("Da dublagem"))
        );
        assert_eq!(d("eng", "English [Stripped]", true), (None, s("Só falas")));
        assert_eq!(d("eng", "English [SDH]", true), (None, s("SDH")));
        assert_eq!(
            d("spa", "Spanish (Latin America) [SDH]", true),
            (Some(LatinAmerica), s("SDH"))
        );
        assert_eq!(d("spa", "Spanish (Spain)", true), (Some(Spain), None));
        assert_eq!(
            d("chi", "Chinese (Traditional)", true),
            (Some(Traditional), None)
        );
        assert_eq!(d("nob", "Norwegian Bokmål", true), (None, None));
        // From Beyond.
        assert_eq!(
            d("eng", "Original theatrical 4.0", false),
            (None, s("Original theatrical 4.0"))
        );
        assert_eq!(
            d("eng", "Commentary with screenwriter Dennis Paoli", false),
            (None, s("Comentário · screenwriter Dennis Paoli"))
        );
        // The Bob Lazar Story, and other names of the library.
        assert_eq!(
            d("spa", "Español (Latinoamérica) [CC]", true),
            (Some(LatinAmerica), s("SDH"))
        );
        assert_eq!(
            d("fre", "Français (Canada) [CC]", true),
            (Some(Canada), s("SDH"))
        );
        assert_eq!(d("ger", "Deutsch [UT]", true), (None, None));
        assert_eq!(d("eng", "English mp4a.40.2", false), (None, None));
        assert_eq!(d("por", "BR - Álamo", false), (Some(Brazil), s("Álamo")));
        assert_eq!(d("por", "PT-BR AAC 2.0", false), (Some(Brazil), None));
        assert_eq!(
            d("por", "PTBR @Tontom", false),
            (Some(Brazil), s("@Tontom"))
        );
        assert_eq!(d("jpn", "Japanese Stereo", false), (None, None));
        assert_eq!(
            d("spa", "Spanish(Latin_America)", true),
            (Some(LatinAmerica), None)
        );
        assert_eq!(
            d("eng", "Signs & Songs", true),
            (None, s("Placas e músicas"))
        );
        assert_eq!(
            d("por", "Brazilian (Forced)", true),
            (Some(Brazil), s("Forçada"))
        );
        assert_eq!(d("eng", "English [CC]", true), (None, s("SDH")));
        assert_eq!(
            d("por", "ShaKaw - Estilização e Karaokês: YusukeFLA", true),
            (None, s("ShaKaw - Estilização e Karaokês: YusukeFLA"))
        );
        assert_eq!(d("eng", "SRT", true), (None, None));
    }

    #[test]
    fn the_forced_flag_and_a_tagged_code_count_too() {
        let r = read(Some("pt-BR"), None, true, true);
        assert_eq!(
            (r.region, r.tags),
            (Some(Region::Brazil), vec![Msg::TagForced])
        );
        assert_eq!(
            read(Some("es-419"), None, false, true).region,
            Some(Region::LatinAmerica)
        );
        // A forced audio track is no "Forçada".
        assert!(read(Some("eng"), None, true, false).tags.is_empty());
    }

    #[test]
    fn multibyte_commentary_tail_never_panics() {
        let a = read(Some("por"), Some("Comentário: Ação"), false, false);
        assert_eq!(a.tags, vec![Msg::TagCommentary]);
        assert_eq!(a.rest.as_deref(), Some("Ação"));

        let b = read(Some("jpn"), Some("Commentary: 監督 山田"), false, false);
        assert_eq!(b.tags, vec![Msg::TagCommentary]);
        assert_eq!(b.rest.as_deref(), Some("監督 山田"));

        let c = read(Some("por"), Some("Comentário - Édouard"), false, false);
        assert_eq!(c.tags, vec![Msg::TagCommentary]);
        assert_eq!(c.rest.as_deref(), Some("Édouard"));
    }

    #[test]
    fn names_fold_for_ordering() {
        let mut names = vec!["Árabe", "Alemão", "Basco", "Chinês", "Croata"];
        names.sort_by_key(|n| fold(n));
        assert_eq!(names, ["Alemão", "Árabe", "Basco", "Chinês", "Croata"]);
    }
}
