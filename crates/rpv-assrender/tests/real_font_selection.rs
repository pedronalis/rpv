//! Compares `rpv-assrender`'s ASS font selection with libass 0.17 on real anime episodes.
//!
//! For five episodes under `/media/SSD/Animes` the test extracts Matroska attachments through the
//! repository's demuxer, reads every ASS subtitle track through `rpv-ass`, and collects the
//! family/weight/italic combinations used by styles and override tags. The C oracle in
//! `font-oracle.c` renders one character per combination with libass and reports the selected
//! face from its high-level logs; the test checks the same file/PostScript name and face index.

use rpv_ass::{Span, Style, Tag, parse_script, parse_text};
use rpv_assrender::FontSelector;
use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
    str,
};

const EPISODES: &[&str] = &[
    "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv",
    "/media/SSD/Animes/One Pace/[One Pace][8-21] Orange Town [1080p]/[One Pace][19-21] Orange Town 03 [1080p][9C115EE6].mkv",
    "/media/SSD/Animes/Ghost in the Shell SAC/[OZC]Ghost in the Shell Stand Alone Complex E11 'Portraitz'.mkv",
    "/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E14.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv",
    "/media/SSD/Animes/[Erai-raws] Ashita no Joe - 01 ~ 79 [1080p CR WEB-DL AVC EAC3][MultiSub]/[Erai-raws] Ashita no Joe - 44 [1080p CR WEB-DL AVC EAC3][MultiSub][74781C02].mkv",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Combo {
    family: String,
    weight: u16,
    italic: bool,
}

#[derive(Default)]
struct Usage {
    chars: BTreeMap<char, usize>,
}

struct Track {
    stream: u32,
    styles: Vec<Style>,
    style_index: HashMap<String, usize>,
    usage: BTreeMap<Combo, Usage>,
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn real_anime_font_selection_matches_libass() {
    let episodes: Vec<&str> = EPISODES
        .iter()
        .copied()
        .filter(|path| Path::new(path).exists())
        .collect();
    if episodes.is_empty() {
        eprintln!("skipping: real episodes not present under /media/SSD/Animes");
        return;
    }
    if !has_libass_dev() || !has_cc() {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/font-oracle");
    fs::create_dir_all(&root).unwrap();
    let oracle = root.join("font-oracle");
    compile_oracle(&oracle).expect("libass oracle compiles");

    let mut total = 0usize;
    let mut matched = 0usize;
    let mut explained = 0usize;
    let mut differences = Vec::new();

    for (episode_index, path) in episodes.iter().enumerate() {
        let episode_dir = root.join(format!("episode-{episode_index}"));
        fs::create_dir_all(&episode_dir).unwrap();

        let mut demuxer = MkvDemuxer::open(Path::new(path)).expect("episode opens");
        let attachments = demuxer.attachments().to_vec();

        let mut tracks: Vec<Track> = Vec::new();
        let mut embedded = Vec::new();
        for stream in demuxer.streams() {
            if stream.kind != StreamKind::Subtitle || stream.codec != Codec::Ass {
                continue;
            }
            let text = String::from_utf8_lossy(&stream.extradata);
            let script = parse_script(&text);
            embedded.extend(script.fonts.clone());
            let style_index = script
                .styles
                .iter()
                .enumerate()
                .map(|(index, style)| (style.name.clone(), index))
                .collect();
            tracks.push(Track {
                stream: stream.index,
                styles: script.styles,
                style_index,
                usage: BTreeMap::new(),
            });
        }
        if tracks.is_empty() {
            eprintln!("{path}: no ASS subtitle track, skipping");
            continue;
        }

        while let Some(packet) = demuxer.read_packet().expect("packet reads") {
            let Some(track) = tracks
                .iter_mut()
                .find(|track| track.stream == packet.stream)
            else {
                continue;
            };
            let Ok(data) = str::from_utf8(&packet.data) else {
                continue;
            };
            let data = data.trim_end_matches(['\r', '\n']);
            // Matroska ASS packets carry `ReadOrder, Layer, Style, Name, MarginL, MarginR,
            // MarginV, Effect, Text`; styles and fonts live in CodecPrivate.
            let fields: Vec<_> = data.splitn(9, ',').collect();
            if fields.len() != 9 {
                continue;
            }
            let (style_name, text) = (fields[2], fields[8]);
            let style = track
                .style_index
                .get(style_name)
                .map(|&index| &track.styles[index])
                .or_else(|| track.styles.first());
            let Some(style) = style else {
                continue;
            };
            collect_event(style, &track.styles, text, &mut track.usage);
        }

        let mut plan = Vec::new();
        for combo in tracks.iter().flat_map(|track| track.usage.keys()) {
            if !plan.contains(combo) {
                plan.push(combo.clone());
            }
        }
        plan.sort();

        let mut manifest = String::new();
        for (index, attachment) in attachments.iter().enumerate() {
            let file = episode_dir.join(format!("a{index:03}-{}", safe_name(&attachment.name)));
            fs::write(&file, &attachment.data).unwrap();
            writeln!(manifest, "{}", file.display()).unwrap();
        }
        for (index, font) in embedded.iter().enumerate() {
            let file = episode_dir.join(format!("e{index:03}-{}", safe_name(&font.name)));
            fs::write(&file, &font.data).unwrap();
            writeln!(manifest, "{}", file.display()).unwrap();
        }

        let mut plan_text = String::new();
        for combo in &plan {
            let ch = tracks
                .iter()
                .find_map(|track| track.usage.get(combo))
                .and_then(representative_char)
                .unwrap_or('A');
            writeln!(
                plan_text,
                "{}\t{}\t{}\t{}",
                clean(&combo.family),
                combo.weight,
                u8::from(combo.italic),
                ch as u32
            )
            .unwrap();
        }

        let manifest_path = episode_dir.join("fonts.txt");
        let plan_path = episode_dir.join("plan.txt");
        let output_path = episode_dir.join("oracle.txt");
        fs::write(&manifest_path, manifest).unwrap();
        fs::write(&plan_path, plan_text).unwrap();
        let output = Command::new(&oracle)
            .arg(&manifest_path)
            .arg(&plan_path)
            .arg(&output_path)
            .output()
            .expect("oracle runs");
        assert!(
            output.status.success(),
            "{path}: oracle failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let oracle_text = fs::read_to_string(&output_path).unwrap();
        let oracle_faces: HashMap<usize, String> = oracle_text
            .lines()
            .filter_map(|line| {
                let (index, rest) = line.split_once('\t')?;
                Some((index.parse().ok()?, rest.to_string()))
            })
            .collect();

        let selector = FontSelector::new(&attachments, &embedded);
        let mut episode_total = 0usize;
        let mut episode_exact = 0usize;
        let mut episode_explained = 0usize;
        for (index, combo) in plan.iter().enumerate() {
            let ch = tracks
                .iter()
                .find_map(|track| track.usage.get(combo))
                .and_then(representative_char)
                .unwrap_or('A');
            let ours = selector.select(&combo.family, combo.weight, combo.italic, ch);
            let oracle_line = oracle_faces
                .get(&index)
                .expect("oracle emits one line per plan");
            let theirs = parse_oracle(oracle_line);
            episode_total += 1;
            let expected_weight = match combo.weight {
                0 => 400,
                1 => 700,
                weight => weight,
            };
            let expected_family = combo.family.strip_prefix('@').unwrap_or(&combo.family);
            let request_mismatch = theirs.as_ref().is_some_and(|theirs| {
                !theirs.family.eq_ignore_ascii_case(expected_family)
                    || theirs.weight != expected_weight
                    || theirs.italic != combo.italic
            });
            if request_mismatch {
                differences.push(format!(
                    "{path}: oracle request mismatch for {:?}: wanted {expected_weight}/{} got {theirs:?}",
                    combo.family, combo.italic
                ));
            } else if face_matches(ours.as_ref(), theirs.as_ref()) {
                episode_exact += 1;
            } else if let Some(reason) = explained_difference(combo, theirs.as_ref()) {
                eprintln!(
                    "{path}: explained difference for {:?} {} {} U+{:04X}: {reason}",
                    combo.family, combo.weight, combo.italic, ch as u32
                );
                explained += 1;
                episode_explained += 1;
            } else {
                differences.push(format!(
                    "{path}: family={:?} weight={} italic={} char=U+{:04X}: ours={:?}, libass={:?}",
                    combo.family, combo.weight, combo.italic, ch as u32, ours, theirs
                ));
            }
        }
        eprintln!(
            "{path}: {episode_exact}/{episode_total} exact, {episode_explained} explained ({} attachments, {} embedded fonts)",
            attachments.len(),
            embedded.len()
        );
        total += episode_total;
        matched += episode_exact;
    }

    eprintln!(
        "total: {matched}/{total} font selections matched libass 0.17.4 ({explained} explained fontconfig substitution)"
    );
    if !differences.is_empty() {
        for difference in &differences {
            eprintln!("difference: {difference}");
        }
    }
    assert_eq!(
        matched + explained,
        total,
        "{} of {total} font selections differ from libass without an explanation",
        total - matched - explained
    );
}

fn collect_event(style: &Style, styles: &[Style], text: &str, usage: &mut BTreeMap<Combo, Usage>) {
    let base = state_of(style);
    let mut state = base.clone();
    for span in parse_text(text) {
        match span {
            Span::Text(text) => {
                for ch in text.chars() {
                    if !is_candidate(ch) {
                        continue;
                    }
                    *usage
                        .entry(state.clone())
                        .or_default()
                        .chars
                        .entry(ch)
                        .or_default() += 1;
                }
            }
            Span::Tags(tags) => {
                for tag in tags {
                    match tag {
                        Tag::Bold(value) => {
                            state.weight = match value {
                                None => base.weight,
                                Some(0) => 400,
                                Some(1) => 700,
                                Some(weight) if weight >= 100 => weight as u16,
                                Some(_) => base.weight,
                            };
                        }
                        Tag::Italic(value) => {
                            state.italic = value.unwrap_or(base.italic);
                        }
                        Tag::FontName(value) => {
                            state.family = value.unwrap_or_else(|| base.family.clone());
                        }
                        Tag::Reset(name) => {
                            let target = name
                                .as_deref()
                                .and_then(|name| styles.iter().find(|style| style.name == name))
                                .unwrap_or(style);
                            state = state_of(target);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn state_of(style: &Style) -> Combo {
    Combo {
        family: style.font_name.trim_end().to_string(),
        weight: if style.bold { 700 } else { 400 },
        italic: style.italic,
    }
}

fn is_candidate(ch: char) -> bool {
    !ch.is_whitespace() && !ch.is_control() && !matches!(ch, '{' | '}' | '\\') && ch != '\u{feff}'
}

fn representative_char(usage: &Usage) -> Option<char> {
    usage
        .chars
        .iter()
        .max_by_key(|(ch, count)| (**count, **ch))
        .map(|(&ch, _)| ch)
}

#[derive(Debug)]
struct OracleFace {
    family: String,
    weight: u16,
    italic: bool,
    path: String,
    index: u32,
}

fn parse_oracle(line: &str) -> Option<OracleFace> {
    if line == "NONE" || line.contains("failed to find any fallback") {
        return None;
    }
    let line = line.strip_prefix("fontselect: ")?;
    let (left, right) = line.rsplit_once(") -> ")?;
    let left = left.strip_prefix('(')?;
    let (family_weight, italic) = left.rsplit_once(", ")?;
    let (family, weight) = family_weight.rsplit_once(", ")?;
    let mut parts = right.rsplitn(3, ", ");
    let _postscript = parts.next()?;
    let index = parts.next()?.trim().parse().ok()?;
    let path = parts.next()?.trim().to_string();
    Some(OracleFace {
        family: family.to_string(),
        weight: weight.trim().parse().ok()?,
        italic: italic.trim() != "0",
        path,
        index,
    })
}

fn face_matches(ours: Option<&rpv_assrender::FaceRef>, theirs: Option<&OracleFace>) -> bool {
    match (ours, theirs) {
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
        (Some(ours), Some(theirs)) => {
            if ours.index != theirs.index {
                return false;
            }
            if theirs.path.starts_with('/') {
                ours.path
                    .as_deref()
                    .is_some_and(|path| canonical(path) == canonical(Path::new(&theirs.path)))
            } else {
                ours.attachment.is_some()
                    && (identifier_eq(ours.postscript_name.as_deref(), &theirs.path)
                        || identifier_eq(Some(&ours.full_name), &theirs.path)
                        || identifier_eq(Some(&ours.family), &theirs.path))
            }
        }
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Fonts sometimes spell the same PostScript name with or without spaces, hyphens or casing
/// (`McGareyRegular` versus `McGarey Regular`). Compare the letters and digits only.
fn identifier_eq(ours: Option<&str>, oracle: &str) -> bool {
    fn normalized(text: &str) -> String {
        text.chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }
    ours.is_some_and(|ours| normalized(ours) == normalized(oracle))
}

/// rpv deliberately does not link fontconfig. Its metric/family aliases are the one system-font
/// rule this selector cannot reproduce; list them with their cause instead of hiding them.
fn explained_difference(combo: &Combo, theirs: Option<&OracleFace>) -> Option<&'static str> {
    let theirs = theirs?;
    if combo.family.eq_ignore_ascii_case("Courier") && theirs.path.starts_with('/') {
        Some("Courier alias target is not installed; rpv used the cmap fallback")
    } else {
        None
    }
}

fn clean(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], " ")
}

fn safe_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    out.truncate(96);
    if out.is_empty() {
        out.push_str("font");
    }
    out
}

fn has_libass_dev() -> bool {
    Command::new("pkg-config")
        .args(["--exists", "libass"])
        .status()
        .is_ok_and(|status| status.success())
}

fn has_cc() -> bool {
    Command::new("cc")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn compile_oracle(binary: &Path) -> Result<(), String> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/font-oracle.c");
    let output = Command::new("cc")
        .arg("-O2")
        .arg("-o")
        .arg(binary)
        .arg(&source)
        .arg("-lass")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(())
}
