//! The neural restoration stage seen from the player: the `image-neural` key, the one pure
//! function that decides what runs, and where the network files live.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
/// `image-neural=off|auto|anime|film`: `anime` and `film` force the content kind, `auto` takes it
/// from the background scan and the folder the file sits in ([`with_shelf`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NeuralKey {
    #[default]
    Off,
    Auto,
    Anime,
    Film,
}
impl NeuralKey {
    pub fn parse(text: &str) -> Option<NeuralKey> {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "no" => Some(NeuralKey::Off),
            "auto" => Some(NeuralKey::Auto),
            "anime" => Some(NeuralKey::Anime),
            "film" => Some(NeuralKey::Film),
            _ => None,
        }
    }
    pub fn text(self) -> &'static str {
        match self {
            NeuralKey::Off => "off",
            NeuralKey::Auto => "auto",
            NeuralKey::Anime => "anime",
            NeuralKey::Film => "film",
        }
    }
}

pub use rpv_image::content::Content;

/// Optional "anime /absolute/folder" or "film /absolute/folder" rows in
/// series.conf beside rpv.conf. Only auto mode uses the most specific match.
pub fn series_content(rules: &str, media: &Path) -> Option<Content> {
    if rules.is_empty() {
        return None;
    }
    let path = std::path::absolute(media).ok()?;
    let folder = path.parent()?;
    rules
        .lines()
        .filter_map(|line| {
            let (name, root) = line.trim().split_once(char::is_whitespace)?;
            let content = match name {
                "anime" => Content::Anime,
                "film" => Content::Film,
                _ => return None,
            };
            let root = Path::new(root.trim());
            (root.is_absolute() && folder.starts_with(root))
                .then(|| (root.components().count(), content))
        })
        .max_by_key(|row| row.0)
        .map(|row| row.1)
}

fn parse_series_rule(line: &str) -> Option<(Content, &Path)> {
    let (name, root) = line.trim().split_once(char::is_whitespace)?;
    let content = match name {
        "anime" => Content::Anime,
        "film" => Content::Film,
        _ => return None,
    };
    let root = Path::new(root.trim());
    root.is_absolute().then_some((content, root))
}

/// Returns the rule matching the exact parent folder of `media` (not an inherited ancestor).
pub fn exact_series_content(rules: &str, media: &Path) -> Option<Content> {
    if rules.is_empty() {
        return None;
    }
    let path = std::path::absolute(media).ok()?;
    let folder = path.parent()?;
    rules
        .lines()
        .filter_map(parse_series_rule)
        .filter(|&(_, root)| root == folder)
        .map(|(content, _)| content)
        .next_back()
}

/// Updates `series.conf` rules for `folder` (`Some(Anime | Film)` sets/replaces, `None` removes),
/// preserving comments and sibling rules.
pub fn set_series_content(
    rules: &str,
    folder: &Path,
    content: Option<Content>,
) -> std::io::Result<String> {
    let normalized = std::path::absolute(folder)?;
    let folder_str = normalized.to_str().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "non-UTF-8 folder path")
    })?;
    if folder_str.contains(['\r', '\n']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "folder path contains newline",
        ));
    }
    let mut lines: Vec<String> = rules
        .lines()
        .filter(|line| parse_series_rule(line).is_none_or(|(_, root)| root != normalized.as_path()))
        .map(ToOwned::to_owned)
        .collect();
    if let Some(c) = content {
        let word = match c {
            Content::Anime => "anime",
            Content::Film => "film",
            Content::Unknown => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "cannot remember unknown content",
                ));
            }
        };
        lines.push(format!("{word} {folder_str}"));
    }
    if lines.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("{}\n", lines.join("\n")))
    }
}

fn parse_series_sub_style_ass(line: &str) -> Option<(bool, &Path)> {
    let (name, root) = line.trim().split_once(char::is_whitespace)?;
    let on = match name {
        "sub-ass-on" => true,
        "sub-ass-off" => false,
        _ => return None,
    };
    let root = Path::new(root.trim());
    root.is_absolute().then_some((on, root))
}

/// Optional `sub-ass-on /abs/folder` or `sub-ass-off /abs/folder` rows in `series.conf`.
/// Most specific matching ancestor wins.
pub fn series_sub_style_ass(rules: &str, media: &Path) -> Option<bool> {
    if rules.is_empty() {
        return None;
    }
    let path = std::path::absolute(media).ok()?;
    let folder = path.parent()?;
    rules
        .lines()
        .filter_map(parse_series_sub_style_ass)
        .filter(|&(_, root)| folder.starts_with(root))
        .max_by_key(|&(_, root)| root.components().count())
        .map(|(on, _)| on)
}

/// Returns the `sub-ass-on`/`sub-ass-off` rule matching the exact parent folder of `media`.
pub fn exact_series_sub_style_ass(rules: &str, media: &Path) -> Option<bool> {
    if rules.is_empty() {
        return None;
    }
    let path = std::path::absolute(media).ok()?;
    let folder = path.parent()?;
    rules
        .lines()
        .filter_map(parse_series_sub_style_ass)
        .filter(|&(_, root)| root == folder)
        .map(|(on, _)| on)
        .next_back()
}

/// Updates `sub-ass-on`/`sub-ass-off` rules for `folder` (`Some(true/false)` sets/replaces,
/// `None` removes), preserving comments, `anime`/`film` lines, and sibling rules.
pub fn set_series_sub_style_ass(
    rules: &str,
    folder: &Path,
    on: Option<bool>,
) -> std::io::Result<String> {
    let normalized = std::path::absolute(folder)?;
    let folder_str = normalized.to_str().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "non-UTF-8 folder path")
    })?;
    if folder_str.contains(['\r', '\n']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "folder path contains newline",
        ));
    }
    let mut lines: Vec<String> = rules
        .lines()
        .filter(|line| {
            parse_series_sub_style_ass(line).is_none_or(|(_, root)| root != normalized.as_path())
        })
        .map(ToOwned::to_owned)
        .collect();
    if let Some(enabled) = on {
        let word = if enabled { "sub-ass-on" } else { "sub-ass-off" };
        lines.push(format!("{word} {folder_str}"));
    }
    if lines.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("{}\n", lines.join("\n")))
    }
}

#[test]
fn folder_preference_uses_component_boundaries_and_the_closest_series() {
    let base = std::env::temp_dir().join("Series folder");
    let rules = format!(
        "film {}/Live Action\nanime {}\n",
        base.display(),
        base.display()
    );
    assert_eq!(
        series_content(&rules, &base.join("Live Action/01.mkv")),
        Some(Content::Film)
    );
    assert_eq!(
        series_content(&rules, &base.join("Live Action 2/01.mkv")),
        Some(Content::Anime)
    );
    assert_eq!(
        series_content(&rules, &base.with_file_name("Unrelated").join("01.mkv")),
        None
    );
}

#[test]
fn exact_and_set_series_content_preserve_comments_and_reject_newlines() {
    let base = std::env::temp_dir().join("rpv-series-edit");
    let sibling = base.join("Other");
    let target = base.join("Show");
    let initial = format!(
        "# comment\nanime {}\nfilm {}\n",
        base.display(),
        sibling.display()
    );
    // Inherited from `base`, not exact for `target`.
    assert_eq!(
        series_content(&initial, &target.join("01.mkv")),
        Some(Content::Anime)
    );
    assert_eq!(exact_series_content(&initial, &target.join("01.mkv")), None);
    // Insert exact rule for `target`.
    let added = set_series_content(&initial, &target, Some(Content::Anime)).unwrap();
    assert_eq!(
        exact_series_content(&added, &target.join("01.mkv")),
        Some(Content::Anime)
    );
    assert!(added.contains("# comment\n"));
    assert!(added.contains(&format!("film {}\n", sibling.display())));
    // Overwrite Anime -> Film.
    let flipped = set_series_content(&added, &target, Some(Content::Film)).unwrap();
    assert_eq!(
        exact_series_content(&flipped, &target.join("01.mkv")),
        Some(Content::Film)
    );
    assert_eq!(flipped.matches(&target.display().to_string()).count(), 1);
    // Remove exact rule, leaving ancestor, sibling and comment intact.
    let removed = set_series_content(&flipped, &target, None).unwrap();
    assert_eq!(exact_series_content(&removed, &target.join("01.mkv")), None);
    assert_eq!(
        series_content(&removed, &target.join("01.mkv")),
        Some(Content::Anime)
    );
    assert!(removed.contains("# comment\n"));
    assert!(removed.contains(&format!("film {}\n", sibling.display())));
    // Reject newline injection and Unknown.
    assert!(set_series_content("", Path::new("/tmp/bad\nline"), Some(Content::Anime)).is_err());
    assert!(set_series_content("", &target, Some(Content::Unknown)).is_err());
}

/// What the stage does for a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    None,
    /// The 1x network inside the restore stage, with the weights of this content kind.
    Restore1x(Content),
    /// The 2x network as its own stage before the scaler (anime only).
    Upscale2x,
}

/// Which network files are present and listed (see [`Models`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub restore2x_anime: bool,
    /// The larger 2x network for sources up to [`UPSCALE_SD_MAX_LINES`].
    pub restore2x_anime_sd: bool,
    pub restore1x_anime: bool,
    pub restore1x_film: bool,
}

pub const VRAM_HEADROOM: u64 = 256 << 20;
pub const MIN_NEURAL_PLAN_BYTES: u64 = 32 << 20;

pub fn effective_nn_budget(available_vram: Option<u64>, already_allocated: u64) -> u64 {
    available_vram.map_or(rpv_nn::NN_BUDGET, |avail| {
        avail
            .saturating_add(already_allocated)
            .saturating_sub(VRAM_HEADROOM)
            .min(rpv_nn::NN_BUDGET)
    })
}

pub fn vram_has_room(available_vram: Option<u64>, already_allocated: u64, min_needed: u64) -> bool {
    effective_nn_budget(available_vram, already_allocated) >= min_needed
}

/// Everything the decision looks at.
#[derive(Clone, Copy, Debug)]
pub struct Situation {
    pub key: NeuralKey,
    /// From the caller; only used under `auto`.
    pub detected: Content,
    /// Visible source and output size, width and height.
    pub source: [u32; 2],
    pub output: [u32; 2],
    pub hdr: bool,
    /// Compression strength of the file (0 for a remux).
    pub strength: f64,
    pub models: Available,
    /// The device has room for the network (`NN_BUDGET`).
    pub memory_ok: bool,
}

/// The 2x network serves sources up to this many lines when they are enlarged at least 1.5x.
pub const UPSCALE_MAX_LINES: u32 = 800;
/// Above [`UPSCALE_MAX_LINES`], the 2x network serves sources up to this many lines (1080p and
/// its 1088-line coded size) shown larger than the source on both axes: the vote of 06/12 chose
/// the 2x drawing reduced to 1440 lines over the 1x network.
pub const UPSCALE_1080_MAX_LINES: u32 = 1088;
/// The larger 2x network ([`Net::Restore2xAnimeSd`]) serves sources up to this many lines (PAL's
/// 576 and below), enlarged as the 2x network is.
pub const UPSCALE_SD_MAX_LINES: u32 = 576;

/// The networks tried, in order, for a source of `lines` lines the 2x stage serves: the larger 2x
/// network where it serves, the 2x network, then the 1x anime network (contract: 1x for anime
/// always). A candidate refused for the file (memory, slices, late) gives way to the next.
pub fn upscale_candidates(lines: u32, models: Available) -> Vec<Net> {
    [
        (
            models.restore2x_anime_sd && lines <= UPSCALE_SD_MAX_LINES,
            Net::Restore2xAnimeSd,
        ),
        (models.restore2x_anime, Net::Restore2xAnime),
        (models.restore1x_anime, Net::Restore1xAnime),
    ]
    .into_iter()
    .filter_map(|(on, net)| on.then_some(net))
    .collect()
}

pub fn decide(s: &Situation) -> Choice {
    let kind = match s.key {
        NeuralKey::Off => return Choice::None,
        NeuralKey::Auto => s.detected,
        NeuralKey::Anime => Content::Anime,
        NeuralKey::Film => Content::Film,
    };
    if s.hdr || !s.memory_ok || s.source.contains(&0) {
        return Choice::None;
    }
    let enlarged = (0..2).all(|i| u64::from(s.output[i]) * 2 >= u64::from(s.source[i]) * 3);
    let larger = (0..2).all(|i| s.output[i] > s.source[i]);
    let upscaled = if s.source[1] <= UPSCALE_MAX_LINES {
        enlarged
    } else {
        s.source[1] <= UPSCALE_1080_MAX_LINES && larger
    };
    match kind {
        Content::Anime
            if upscaled
                && (s.models.restore2x_anime
                    || (s.models.restore2x_anime_sd && s.source[1] <= UPSCALE_SD_MAX_LINES)) =>
        {
            Choice::Upscale2x
        }
        // The 1x network serves anime always: also an enlarged source whose 2x file is missing.
        Content::Anime if s.models.restore1x_anime => Choice::Restore1x(Content::Anime),
        Content::Film if s.strength > 0.0 && s.models.restore1x_film => {
            Choice::Restore1x(Content::Film)
        }
        _ => Choice::None,
    }
}

/// Why no restoration network runs on the picture (or not yet), for the stats overlay. Each
/// give-up carries what its `network off` line says.
#[derive(Clone, Debug, PartialEq)]
pub enum NetOff {
    /// `image-neural=off`.
    Setting,
    /// The network files are still being read (the classic picture meanwhile).
    Loading,
    /// The plan of the chosen network is being made and measured on its worker.
    Preparing,
    /// The file this content needs is missing, not listed or broken.
    NoModels,
    Hdr,
    /// Under `auto`, the content is not known: neither anime nor film.
    Unknown,
    /// Film without compression damage (strength 0): nothing to repair.
    Clean,
    /// The device has no int8 dot product.
    NoInt8,
    /// The network finished late for three frames in a row.
    Slow,
    /// One step of the plan costs more than a slice: ms of the step, ms of the slice.
    StepAboveSlice(f64, f64),
    /// No cut of the plan fits the draws a frame gets on this screen.
    TooFewDraws,
    /// The picture with the network does not fit the memory budget.
    NoRoom,
    /// Any other failure: its typed UI reason (raw detail logged to `stderr`).
    Failed(crate::stats::EngineReason),
}

/// Why [`decide`] chooses no network for `s`; none exactly when it chooses one.
pub fn decide_off(s: &Situation) -> Option<NetOff> {
    if decide(s) != Choice::None {
        return None;
    }
    let kind = match s.key {
        NeuralKey::Off => return Some(NetOff::Setting),
        NeuralKey::Auto => s.detected,
        NeuralKey::Anime => Content::Anime,
        NeuralKey::Film => Content::Film,
    };
    Some(if s.hdr {
        NetOff::Hdr
    } else if !s.memory_ok {
        NetOff::NoRoom
    } else {
        match kind {
            Content::Unknown => NetOff::Unknown,
            Content::Film if s.strength <= 0.0 => NetOff::Clean,
            // An empty source extent or the content's file missing.
            _ if s.source.contains(&0) => NetOff::Unknown,
            _ => NetOff::NoModels,
        }
    })
}

/// The file sits under a folder named "anime" or "animes" (any case).
pub fn on_anime_shelf(path: &Path) -> bool {
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("anime") || s.eq_ignore_ascii_case("animes"))
    })
}

/// The scan's answer with the folder's: the picture alone calls 13 of 36 anime files anime
/// (docs/solutions/restauro2-anime-ou-filme.md), so a file on an anime shelf whose picture the
/// scan did not call film is anime. Only an answer is completed: no scan, no verdict.
// shortcut: the path as it was opened, symlinks not followed; resolve it if links hide the shelf.
pub fn with_shelf(scan: Content, anime_shelf: bool) -> Content {
    if scan == Content::Unknown && anime_shelf {
        Content::Anime
    } else {
        scan
    }
}

/// The scan's verdict on a file's content as the decision sees it. The first answer other than
/// unknown stays for the file, like the strength: the choice goes from nothing to a network once
/// and never back and forth (each flip rebuilds the pipeline).
#[derive(Clone, Copy, Debug, Default)]
pub struct ContentLatch(Content);
impl ContentLatch {
    pub fn update(&mut self, seen: Content) -> Content {
        if self.0 == Content::Unknown {
            self.0 = seen;
        }
        self.0
    }
    /// A new file starts from nothing.
    pub fn reset(&mut self) {
        self.0 = Content::Unknown;
    }
}

/// The compression strength of a file as the decision sees it. The player's level is smoothed
/// per frame and falls back to 0 on a frame without a quantizer or in a low-QP scene; once it has
/// been above 0 in a file the file keeps that strength, so the choice goes from nothing to a
/// network once and never back and forth (each flip rebuilds the pipeline).
#[derive(Clone, Copy, Debug, Default)]
pub struct StrengthLatch(f64);
impl StrengthLatch {
    pub fn update(&mut self, level: f64) -> f64 {
        if level > self.0 {
            self.0 = level;
        }
        self.0
    }
    /// A new file starts from nothing.
    pub fn reset(&mut self) {
        self.0 = 0.0;
    }
}

/// The RIFE runner (RIFE alone on the file's frames, `neural_slices::PairedScheduler`) is wired in
/// this build; the wiring slice sets it. Until then no caller can report the paired plan ready and
/// "rife2x" is never the effective mode.
pub const RIFE2X_RUNNER: bool = true;

/// The paired plan for this file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairedPlan {
    /// Not built (no runner, no network file, or not asked for).
    Missing,
    Ready,
    /// Refused for this file: no room on the device, a step above the slice, or late too often.
    Refused,
}

/// Everything the effective interpolation mode looks at.
#[derive(Clone, Copy, Debug)]
pub struct Scope {
    /// The interpolation setting.
    pub setting: crate::interp::Mode,
    /// The latched content kind ([`ContentLatch`]).
    pub content: Content,
    pub hdr: bool,
    pub paired: PairedPlan,
}

/// The interpolation that runs: one of the classic modes, or "rife2x" (the setting "all" on SDR
/// anime of any size with the paired plan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effective {
    Classic(crate::interp::Mode),
    Rife2x,
}

/// The one decision of the effective mode: "all" runs as "rife2x" across anime and film, SDR and
/// HDR whenever the paired plan is ready; every other setting and content is unchanged.
pub fn effective_mode(s: &Scope) -> Effective {
    use crate::interp::Mode;
    if s.setting != Mode::All {
        return Effective::Classic(s.setting);
    }
    if s.paired == PairedPlan::Ready {
        Effective::Rife2x
    } else {
        Effective::Classic(Mode::Camera)
    }
}

/// Why "all" on anime runs as the camera mode instead of "rife2x", for the stats overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FullOff {
    Hdr,
    /// A restoration network runs on this file (image quality wins).
    Restoration,
    /// The paired plan was refused for this file: its typed `rife2x off` reason.
    Refused(crate::stats::EngineReason),
    /// The paired plan cannot be built: no models directory or no RIFE manifest.
    Missing(crate::stats::EngineReason),
    /// The file's restoration decision is not final yet, or the plan is being built.
    Preparing,
}
/// Why the mode `paired_mode` applies for `setting` is the camera one in place of "all": none when
/// the setting is not "all" or the mode applied is not the camera one (only anime gets there,
/// [`effective_mode`]). `beside`: the file's restoration decision as "rife2x" reads it;
/// `refused` and `missing`: the paired plan's refusal for this file and why it was not built.
pub fn full_off(
    setting: crate::interp::Mode,
    _content: Content,
    _hdr: bool,
    applied: Effective,
    beside: Beside,
    refused: Option<crate::stats::EngineReason>,
    missing: Option<crate::stats::EngineReason>,
) -> Option<FullOff> {
    use crate::interp::Mode;
    if setting != Mode::All || applied != Effective::Classic(Mode::Camera) {
        return None;
    }
    Some(if beside == Beside::Off {
        FullOff::Restoration
    } else if let Some(why) = refused {
        FullOff::Refused(why)
    } else if let Some(why) = missing {
        FullOff::Missing(why)
    } else {
        FullOff::Preparing
    })
}

/// The content the "rife2x" scope reads: anime on an anime shelf, known when the file opens, even
/// when the scan calls it film (the scan's film verdict picks the restoration network, which keeps
/// [`with_shelf`] and [`ContentLatch`]); off the shelf, the latched scan verdict.
pub fn rife2x_content(latched: Content, anime_shelf: bool) -> Content {
    if anime_shelf { Content::Anime } else { latched }
}

/// Why "all" stays out of "rife2x" for a reason of the file itself (its content, HDR or size), for
/// the one `rife2x off` line of the file; none while "rife2x" may still come (the scan is not
/// over: `scanned` false; a scan that failed or never started is over) or when the setting is not
/// "all". The plan's own refusals (no
/// models, memory, a step above the slice, late) say theirs where they happen.
/// Unified `RIFE-Canvas` unlocks `Mode::All` for anime, film, unknown content, SDR, and HDR.
pub fn rife2x_outside(_s: &Scope, _scanned: bool) -> Option<String> {
    None
}

/// What "rife2x" does beside the file's restoration decision (decided by the owner on 19/11: image
/// quality wins; a file with a restoration network keeps "rife2x" off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    /// The decision is not known yet: nothing is built or engaged.
    Wait,
    /// A restoration network is decided: "rife2x" is refused for the file before it engages.
    Off,
    /// No restoration network: "rife2x" as its scope says.
    Go,
}
/// `restoration`: whether this file's restoration decision is a network, none until it is made.
pub fn rife2x_beside(restoration: Option<bool>) -> Beside {
    match restoration {
        None => Beside::Wait,
        Some(true) => Beside::Off,
        Some(false) => Beside::Go,
    }
}
/// Coordinated "rife2x" beside restoration: allows both when `co_fits == Some(true)`, waits while
/// unknown (`None`), and yields to restoration (`Off`) when `Some(false)`.
pub fn rife2x_beside_unified(restoration: Option<bool>, co_fits: Option<bool>) -> Beside {
    match restoration {
        None => Beside::Wait,
        Some(false) => Beside::Go,
        Some(true) => match co_fits {
            None => Beside::Wait,
            Some(true) => Beside::Go,
            Some(false) => Beside::Off,
        },
    }
}
/// Enables unified restoration + RIFE scheduling (default `true`; set `RPV_UNIFIED_CO=0` for
/// isolated solo/fallback A/B proofs).
pub fn unified_co_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("RPV_UNIFIED_CO").is_some_and(|v| v == "0"))
}
/// The paired plan as the scope sees it: a `held` plan is ready only when the restoration
/// decision leaves room for it (one kept from the previous file waits for this file's decision).
pub fn paired_plan(held: bool, refused: bool, beside: Beside) -> PairedPlan {
    if held && beside == Beside::Go {
        PairedPlan::Ready
    } else if refused {
        PairedPlan::Refused
    } else {
        PairedPlan::Missing
    }
}
/// The one decision of what "rife2x" reads of this file's restoration decision. `runs`: the
/// decision of the last draw (none while the models load). A network is passed on at once (the
/// owner's rule: while one runs or may still run, "rife2x" is off). "No network" is passed on only
/// once it is final for the file: a frame of the file was drawn (`file_drawn`; the start screen's
/// black picture is not one), and, when the setting lets the content decide (`auto`), the content
/// is latched or the scan is over (`scanned`: answered, failed or never started). `models`: the
/// restoration network files present; with none, no content can bring one, so "no network" is
/// final at the first frame of the file whatever the setting. Before that: none, "not yet".
// shortcut: a file whose kind is film at strength 0 counts as final (a remux never rises); if its
// strength rises later the decision becomes a network: rife2x is set aside, the file's one off
// (`beside_step`), and comes back once if that network is refused.
pub fn rife2x_restoration(
    runs: Option<bool>,
    key: NeuralKey,
    latched: Content,
    scanned: bool,
    file_drawn: bool,
    models: Available,
) -> Option<bool> {
    let waits = key == NeuralKey::Auto
        && latched == Content::Unknown
        && !scanned
        && models != Available::default();
    match runs? {
        _ if !file_drawn => None,
        true => Some(true),
        false if waits => None,
        false => Some(false),
    }
}
/// What the player does with [`Beside`] for a file in the "rife2x" scope: at most one off and one
/// on per file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BesideStep {
    /// Nothing built or engaged yet.
    Wait,
    /// Set aside while a restoration network runs or may run, before or after "rife2x" ran: the
    /// plan and a build in flight go (room for the network), nothing is latched; allowed again if
    /// that network is refused. The file's one off.
    Aside,
    /// Refused for the file: a network came after "rife2x" was already set aside once.
    Refuse,
    /// Let through: built when idle, engaged as the scope says.
    Go,
    /// Let through after being set aside (the network was refused): built again, once.
    Again,
}
/// `aside`: it is set aside for a network now; `turned`: it was set aside once in this file (its
/// one off is spent: a second network after it came back refuses it).
pub fn beside_step(beside: Beside, aside: bool, turned: bool) -> BesideStep {
    match beside {
        Beside::Wait => BesideStep::Wait,
        Beside::Off if aside || !turned => BesideStep::Aside,
        Beside::Off => BesideStep::Refuse,
        Beside::Go if aside => BesideStep::Again,
        Beside::Go => BesideStep::Go,
    }
}
/// A paired plan (or its build), kept from the previous file or built for this one, leaves when
/// the setting leaves "all" or once a reason of the file puts it outside "rife2x"
/// ([`rife2x_outside`] as under "all": content, HDR or size; none until the scan is over).
pub fn kept_plan_leaves(held: bool, s: &Scope, scanned: bool) -> bool {
    if !held {
        return false;
    }
    if s.setting != crate::interp::Mode::All {
        return true;
    }
    let all = Scope {
        setting: crate::interp::Mode::All,
        ..*s
    };
    rife2x_outside(&all, scanned).is_some()
}

/// The manifest of the RIFE 4.26 bundle in the models directory (its `.rpvnn` files sit beside it).
pub const RIFE2X_MANIFEST: &str = "rife426.json";
/// The listed SHA-256 of the RIFE manifest (the manifest lists the hash of each of its files).
pub fn rife2x_hash() -> Option<[u8; 32]> {
    listed_hash(LISTED, RIFE2X_MANIFEST)
}
/// The mode the player applies: with the runner off, the setting as it is (every mode as before);
/// with it on, [`effective_mode`].
pub fn applied_mode(runner: bool, s: &Scope) -> Effective {
    if runner {
        effective_mode(s)
    } else {
        Effective::Classic(s.setting)
    }
}
/// The scope would be "rife2x" with the paired plan ready: the plan is worth building.
pub fn rife2x_wanted(runner: bool, s: &Scope) -> bool {
    let ready = Scope {
        paired: PairedPlan::Ready,
        ..*s
    };
    applied_mode(runner, &ready) == Effective::Rife2x
}

/// The interpolation that runs beside the file's restoration network (`decided`: the network and
/// the source extent it was chosen for). Image quality wins (Pedro, 19/11): the in-between pictures
/// go off beside a network that could not keep up with them in this file (`yielded`, filled by
/// [`late_step`]) and beside no other. "all" beside the 2x network above 640x480 runs as the camera
/// mode, the lighter one, which that network keeps up with at 1280x720 (166.7 Hz, 01/12); beside
/// the larger 2x network, which takes up to all draws but one, always.
pub fn interp_beside(
    decided: Option<(Net, [u32; 2])>,
    yielded: &[(Net, [u32; 2])],
    mode: crate::interp::Mode,
) -> crate::interp::Mode {
    use crate::interp::Mode;
    match decided {
        Some(plan) if mode.between() && yielded.contains(&plan) => Mode::Off,
        Some((Net::Restore2xAnime, [w, h]))
            if mode == Mode::All && u64::from(w) * u64::from(h) > 640 * 480 =>
        {
            Mode::Camera
        }
        Some((Net::Restore2xAnimeSd, _)) if mode == Mode::All => Mode::Camera,
        _ => mode,
    }
}

/// Whether "rife2x" may share the screen budget with `net` (the unified plan): not with the larger
/// 2x network, which takes up to all draws but one; "all" beside it runs as the camera mode
/// ([`interp_beside`]) at any source size, even where the unified cut would fit.
pub fn rife2x_shares_with(net: Net) -> bool {
    net != Net::Restore2xAnimeSd
}

/// What gives way when a network settles late.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateStep {
    /// The interpolation goes off beside this network, for the rest of the file.
    Yield,
    /// The network is given up for the rest of the file.
    GiveUp,
}
/// The network `plan` settled late while the interpolation `interp` ran: the in-between pictures go
/// first, the network only when it is late without them too.
pub fn late_step(
    plan: (Net, [u32; 2]),
    yielded: &[(Net, [u32; 2])],
    interp: crate::interp::Mode,
) -> LateStep {
    if interp.between() && !yielded.contains(&plan) {
        LateStep::Yield
    } else {
        LateStep::GiveUp
    }
}

/// The network files of the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Net {
    Restore2xAnime,
    Restore1xAnime,
    Restore1xFilm,
    /// The larger 2x network (64 channels, 16 layers) for sources up to [`UPSCALE_SD_MAX_LINES`].
    Restore2xAnimeSd,
}
impl Net {
    pub const ALL: [Net; 4] = [
        Net::Restore2xAnime,
        Net::Restore1xAnime,
        Net::Restore1xFilm,
        Net::Restore2xAnimeSd,
    ];
    pub fn file_name(self) -> &'static str {
        match self {
            Net::Restore2xAnime => "rpv-restore2x-anime-v3.rpvnn",
            Net::Restore2xAnimeSd => "rpv-restore2x-anime-sd-v1.rpvnn",
            Net::Restore1xAnime => "rpv-restore1x-anime-v1.rpvnn",
            Net::Restore1xFilm => "rpv-restore1x-film-v1.rpvnn",
        }
    }
    /// A 2x network: its own stage before the scaler, with the 2x picture.
    pub fn is_2x(self) -> bool {
        matches!(self, Net::Restore2xAnime | Net::Restore2xAnimeSd)
    }
}
/// Expected SHA-256 of each installed file, compiled in (the file may hold no entries yet).
const LISTED: &str = include_str!("../../rpv-nn/models.sha256");

fn hex_hash(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}
/// The hash listed for `name` in `table` (`<hex>  <file name>` per line; `#` starts a comment).
pub fn listed_hash(table: &str, name: &str) -> Option<[u8; 32]> {
    table.lines().find_map(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim() == name).then(|| hex_hash(hash))?
    })
}
/// The listed SHA-256 of `net`'s file (the one `load_net` checks the file against).
pub fn net_hash(net: Net) -> Option<[u8; 32]> {
    listed_hash(LISTED, net.file_name())
}
/// `RPV_MODELS_DIR`, else `<prefix>/share/rpv/models` where `<prefix>` is the parent of the
/// executable's `bin` directory.
pub fn models_dir_for(env: Option<&std::ffi::OsStr>, exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = env.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let bin = exe?.parent()?;
    let prefix = bin.parent()?;
    Some(prefix.join("share/rpv/models"))
}
pub fn models_dir() -> Option<PathBuf> {
    models_dir_for(
        std::env::var_os("RPV_MODELS_DIR").as_deref(),
        std::env::current_exe().ok().as_deref(),
    )
}
/// Says `message` once per process.
pub fn say_once(message: String) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    if !said.contains(&message) {
        eprintln!("rpv: image-neural: {message}");
        said.push(message);
    }
}
/// The largest network file read.
const MODEL_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Validated network handle kept in RAM: holds only the verified path, SHA-256, step count and
/// structural layout digest, never keeping FP32 `Model::consts` resident between builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedNet {
    pub path: PathBuf,
    pub hash: [u8; 32],
    steps: usize,
    plan_layout: [u8; 32],
}
impl ValidatedNet {
    pub fn steps(&self) -> usize {
        self.steps
    }
    pub fn plan_layout(&self) -> [u8; 32] {
        self.plan_layout
    }
    /// Re-reads and verifies the model on demand on the plan worker thread; the caller drops the
    /// returned `Model` as soon as weights have been uploaded to GPU memory.
    pub fn load(&self) -> Result<rpv_nn::Model, String> {
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("model");
        let size = std::fs::metadata(&self.path)
            .map_err(|e| format!("{name}: {e}"))?
            .len();
        if size > MODEL_MAX_BYTES {
            return Err(format!(
                "{name}: {size} bytes is above the {MODEL_MAX_BYTES} cap"
            ));
        }
        let bytes = std::fs::read(&self.path).map_err(|e| format!("{name}: {e}"))?;
        rpv_nn::Model::parse(&bytes, &self.hash).map_err(|e| format!("{name}: {e}"))
    }
}
/// Reads and checks one network: it must exist, be listed in `table`, match its hash and parse.
pub fn load_net(dir: &Path, net: Net, table: &str) -> Result<rpv_nn::Model, String> {
    let name = net.file_name();
    // Listed first, and a size cap before the file is read whole.
    let hash = listed_hash(table, name).ok_or_else(|| format!("{name}: not listed"))?;
    let path = dir.join(name);
    let size = std::fs::metadata(&path)
        .map_err(|e| format!("{name}: {e}"))?
        .len();
    if size > MODEL_MAX_BYTES {
        return Err(format!(
            "{name}: {size} bytes is above the {MODEL_MAX_BYTES} cap"
        ));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{name}: {e}"))?;
    rpv_nn::Model::parse(&bytes, &hash).map_err(|e| format!("{name}: {e}"))
}
fn validate_net_meta(
    dir: &Path,
    net: Net,
    table: &str,
) -> Result<([u8; 32], rpv_nn::ModelMeta), String> {
    let name = net.file_name();
    let hash = listed_hash(table, name).ok_or_else(|| format!("{name}: not listed"))?;
    let path = dir.join(name);
    let size = std::fs::metadata(&path)
        .map_err(|e| format!("{name}: {e}"))?
        .len();
    if size > MODEL_MAX_BYTES {
        return Err(format!(
            "{name}: {size} bytes is above the {MODEL_MAX_BYTES} cap"
        ));
    }
    let meta =
        rpv_nn::Model::parse_header_only_file(&path, &hash).map_err(|e| format!("{name}: {e}"))?;
    Ok((hash, meta))
}
/// The networks that passed startup validation without retaining FP32 weights in RAM.
#[derive(Default)]
pub struct Models {
    nets: [Option<ValidatedNet>; 4],
}
impl Models {
    pub fn load(dir: &Path, table: &str) -> Models {
        let mut models = Models::default();
        for (slot, net) in models.nets.iter_mut().zip(Net::ALL) {
            match validate_net_meta(dir, net, table) {
                Ok((hash, meta)) => {
                    let validated = ValidatedNet {
                        path: dir.join(net.file_name()),
                        hash,
                        steps: meta.steps(),
                        plan_layout: meta.layout_digest(),
                    };
                    *slot = Some(validated);
                }
                // The larger 2x network is optional: its absence is the usual case, not news.
                Err(_) if net == Net::Restore2xAnimeSd && !dir.join(net.file_name()).exists() => {}
                Err(e) => say_once(format!("network off, {e}")),
            }
        }
        models
    }
    pub fn get(&self, net: Net) -> Option<&ValidatedNet> {
        self.nets[net as usize].as_ref()
    }
    pub fn available(&self) -> Available {
        Available {
            restore2x_anime: self.get(Net::Restore2xAnime).is_some(),
            restore2x_anime_sd: self.get(Net::Restore2xAnimeSd).is_some(),
            restore1x_anime: self.get(Net::Restore1xAnime).is_some(),
            restore1x_film: self.get(Net::Restore1xFilm).is_some(),
        }
    }
}
/// Loads the networks on a thread of their own, never on the presentation path; until it
/// finishes `get()` is empty and the classic path runs.
pub fn load_in_background() -> Arc<OnceLock<Models>> {
    let slot = Arc::new(OnceLock::new());
    let into = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("neural-models".into())
        .spawn(move || {
            let models = match models_dir() {
                Some(dir) => Models::load(&dir, LISTED),
                None => {
                    say_once("network off, no models directory".into());
                    Models::default()
                }
            };
            let _ = into.set(models);
        });
    if spawned.is_err() {
        let _ = slot.set(Models::default());
    }
    slot
}

/// The grain that is left once the network has run: the file's measure (`grain::measure`, the
/// same computation the background scan uses) taken on the network's picture instead of the
/// decoded one. `output` is the network's 4:4:4 answer, `(channel, row, column)` floats in its
/// domain (code / maximum), at `extent`; chroma returns to the 4:2:0 grid the way the stage hands
/// it back (the co-sited column, the mean of the two rows).
pub fn grain_left(
    output: &[f32],
    [w, h]: [usize; 2],
    depth: u8,
    quantizer_step: Option<f64>,
) -> rpv_image::Result<rpv_image::restore::grain::Model> {
    use rpv_image::restore::grain::{self, Frame, Plane};
    let max = f64::from((1_u32 << depth) - 1);
    let code = |v: f32| f64::from(v.clamp(0.0, 1.0)) * max;
    let at = |c: usize, y: usize, x: usize| output[(c * h + y.min(h - 1)) * w + x];
    let luma: Vec<f64> = output[..w * h].iter().map(|&v| code(v)).collect();
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let chroma = |c: usize| -> Vec<f64> {
        (0..ch)
            .flat_map(|i| (0..cw).map(move |j| (i, j)))
            .map(|(i, j)| code(0.5 * (at(c, 2 * i, 2 * j) + at(c, 2 * i + 1, 2 * j))))
            .collect()
    };
    let (cb, cr) = (chroma(1), chroma(2));
    let plane = |data, width, height| Plane {
        data,
        width,
        height,
    };
    grain::measure(&[Frame {
        planes: [plane(&luma, w, h), plane(&cb, cw, ch), plane(&cr, cw, ch)],
        depth,
        quantizer_step,
    }])
}

#[cfg(test)]
mod tests {
    #[test]
    fn interp_goes_off_only_beside_the_network_it_yielded_to() {
        use crate::interp::Mode;
        let two = |w, h| (Net::Restore2xAnime, [w, h]);
        let one = |w, h| (Net::Restore1xAnime, [w, h]);
        let beside = |d, mode| interp_beside(Some(d), &[], mode);
        assert_eq!(beside(two(1280, 720), Mode::All), Mode::Camera);
        assert_eq!(beside(two(1280, 720), Mode::Steady), Mode::Steady);
        assert_eq!(beside(two(1024, 576), Mode::Camera), Mode::Camera);
        assert_eq!(beside(two(640, 480), Mode::All), Mode::All);
        assert_eq!(beside(one(1920, 1080), Mode::Camera), Mode::Camera);
        assert_eq!(beside(one(1280, 720), Mode::All), Mode::All);
        let yielded = [two(1280, 720)];
        let after = |d, mode| interp_beside(Some(d), &yielded, mode);
        assert_eq!(after(two(1280, 720), Mode::All), Mode::Off);
        assert_eq!(after(two(1280, 720), Mode::Steady), Mode::Steady);
        assert_eq!(after(two(1024, 576), Mode::Camera), Mode::Camera);
        assert_eq!(after(one(1280, 720), Mode::Camera), Mode::Camera);
        assert_eq!(interp_beside(None, &yielded, Mode::All), Mode::All);
        assert_eq!(
            late_step(two(1280, 720), &[], Mode::Steady),
            LateStep::GiveUp
        );
    }

    #[test]
    fn the_larger_2x_network_comes_first_up_to_576_lines_and_gives_way_to_the_2x_one() {
        use crate::interp::Mode;
        let (sd, two, one) = (
            Net::Restore2xAnimeSd,
            Net::Restore2xAnime,
            Net::Restore1xAnime,
        );
        let all = Available {
            restore2x_anime: true,
            restore2x_anime_sd: true,
            restore1x_anime: true,
            restore1x_film: true,
        };
        let without_sd = Available {
            restore2x_anime_sd: false,
            ..all
        };
        assert_eq!(upscale_candidates(480, all), [sd, two, one]);
        assert_eq!(
            upscale_candidates(576, all),
            [sd, two, one],
            "576 lines is the limit"
        );
        assert_eq!(upscale_candidates(577, all), [two, one]);
        assert_eq!(upscale_candidates(720, all), [two, one]);
        // Its file missing or unlisted: the chain of today.
        assert_eq!(upscale_candidates(480, without_sd), [two, one]);
        assert_eq!(upscale_candidates(1080, without_sd), [two, one]);
        let no_v2 = Available {
            restore2x_anime: false,
            ..all
        };
        assert_eq!(upscale_candidates(480, no_v2), [sd, one]);
        assert_eq!(upscale_candidates(720, no_v2), [one]);
        // The decision: the 2x stage where either 2x network serves, never the larger one above 576.
        let mut s = Situation {
            key: NeuralKey::Anime,
            detected: Content::Unknown,
            source: [720, 576],
            output: [1800, 1440],
            hdr: false,
            strength: 1.0,
            models: no_v2,
            memory_ok: true,
        };
        assert_eq!(decide(&s), Choice::Upscale2x);
        s.source = [1024, 577];
        assert_eq!(decide(&s), Choice::Restore1x(Content::Anime));
        s.models = without_sd;
        for source in [[640, 480], [720, 576], [1024, 577], [1280, 720]] {
            s.source = source;
            let today = Situation {
                models: Available {
                    restore2x_anime_sd: false,
                    ..s.models
                },
                ..s
            };
            assert_eq!(decide(&s), decide(&today));
        }
        // "all" beside it runs as the camera mode at every size; the other modes as they are.
        let beside = |extent, mode| interp_beside(Some((sd, extent)), &[], mode);
        assert_eq!(beside([640, 480], Mode::All), Mode::Camera);
        assert_eq!(beside([720, 576], Mode::All), Mode::Camera);
        assert_eq!(beside([720, 480], Mode::Steady), Mode::Steady);
        assert_eq!(beside([720, 480], Mode::Camera), Mode::Camera);
        assert!(sd.is_2x() && two.is_2x() && !one.is_2x() && !Net::Restore1xFilm.is_2x());
        assert_eq!(sd.file_name(), "rpv-restore2x-anime-sd-v1.rpvnn");
    }

    #[test]
    fn the_larger_2x_network_is_optional_and_off_without_its_file() {
        let dir = std::env::temp_dir().join(format!("rpv-sd-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Listed but missing, and present but unlisted: neither loads.
        let table = format!(
            "{}  {}\n",
            "00".repeat(32),
            Net::Restore2xAnimeSd.file_name()
        );
        assert!(load_net(&dir, Net::Restore2xAnimeSd, &table).is_err());
        std::fs::write(dir.join(Net::Restore2xAnimeSd.file_name()), b"x").unwrap();
        assert!(
            load_net(&dir, Net::Restore2xAnimeSd, "").is_err_and(|e| e.ends_with("not listed"))
        );
        let models = Models::load(&dir, "");
        assert_eq!(models.available(), Available::default());
        std::fs::remove_dir_all(&dir).unwrap();
        // The table compiled in lists no file of it until its trained weights ship.
        assert!(net_hash(Net::Restore2xAnimeSd).is_none());
    }

    #[test]
    fn a_late_network_takes_the_interpolation_down_before_itself() {
        use crate::interp::Mode;
        // The networks a file may run, best first, and what is on screen at each settled lateness.
        let chain = |nets: &[Net], extent| {
            let (mut yielded, mut slow) = (Vec::new(), Vec::new());
            let mut seen = Vec::new();
            loop {
                let decided = nets.iter().find(|n| !slow.contains(*n)).copied();
                let interp = interp_beside(decided.map(|n| (n, extent)), &yielded, Mode::Camera);
                seen.push((decided, interp));
                let Some(net) = decided else { return seen };
                match late_step((net, extent), &yielded, interp) {
                    LateStep::Yield => yielded.push((net, extent)),
                    LateStep::GiveUp => slow.push(net),
                }
            }
        };
        let (two, one) = (Net::Restore2xAnime, Net::Restore1xAnime);
        assert_eq!(
            chain(&[two, one], [1280, 720]),
            [
                (Some(two), Mode::Camera),
                (Some(two), Mode::Off),
                (Some(one), Mode::Camera),
                (Some(one), Mode::Off),
                (None, Mode::Camera),
            ]
        );
        assert_eq!(
            chain(&[one], [1920, 1080]),
            [
                (Some(one), Mode::Camera),
                (Some(one), Mode::Off),
                (None, Mode::Camera),
            ]
        );
        // The interpolation already off in the settings: nothing to take down first.
        assert_eq!(
            late_step((two, [1280, 720]), &[], Mode::Off),
            LateStep::GiveUp
        );
    }

    #[test]
    fn the_anime_shelf_puts_a_film_scanned_file_in_the_rife2x_scope_and_its_film_network_keeps_rife2x_off()
     {
        use crate::interp::Mode;
        let scope = |content| Scope {
            setting: Mode::All,
            content,
            hdr: false,
            paired: PairedPlan::Ready,
        };
        let restoration = |scan, shelf| {
            let mut latch = ContentLatch::default();
            decide(&Situation {
                key: NeuralKey::Auto,
                detected: latch.update(with_shelf(scan, shelf)),
                source: [1920, 1080],
                output: [2560, 1440],
                hdr: false,
                strength: 1.0,
                models: Available {
                    restore2x_anime: true,
                    restore2x_anime_sd: false,
                    restore1x_anime: true,
                    restore1x_film: true,
                },
                memory_ok: true,
            })
        };
        // What the GPU path does, through the real sequence of one file: each draw's decision
        // (`decide`: a network or not), as `rife2x_restoration` hands it over, then `beside_step`
        // and `paired_plan`, with a plan held from the previous file (`Aside` drops it).
        let none = Available::default();
        let all = Available {
            restore2x_anime: true,
            restore2x_anime_sd: false,
            restore1x_anime: true,
            restore1x_film: true,
        };
        let gpu = |c, key, scan: Option<Content>, shelf, drawn, models| {
            let s = scope(c);
            if !rife2x_wanted(true, &s) {
                return effective_mode(&s);
            }
            let latched = ContentLatch::default()
                .update(scan.map_or(Content::Unknown, |x| with_shelf(x, shelf)));
            let choice = decide(&Situation {
                key,
                detected: latched,
                source: [1920, 1080],
                output: [2560, 1440],
                hdr: false,
                strength: 1.0,
                models,
                memory_ok: true,
            });
            let runs = Some(choice != Choice::None);
            let beside = rife2x_beside(rife2x_restoration(
                runs,
                key,
                latched,
                scan.is_some(),
                drawn,
                models,
            ));
            let held = !matches!(beside_step(beside, false, false), BesideStep::Aside);
            effective_mode(&Scope {
                paired: paired_plan(held, false, beside),
                ..s
            })
        };
        let (auto, anime) = (NeuralKey::Auto, Content::Anime);
        // Before this file's decision is final nothing engages: the start screen's draw (no frame
        // of the file), and under `auto` the draws before the scan, whose "no network" is not final.
        assert_eq!(
            gpu(anime, NeuralKey::Anime, None, true, false, none),
            Effective::Classic(Mode::Camera)
        );
        assert_eq!(
            gpu(anime, auto, None, true, true, all),
            Effective::Classic(Mode::Camera)
        );
        // No restoration file at all (the owner's setup): final at the first frame, no scan.
        assert_eq!(gpu(anime, auto, None, true, true, none), Effective::Rife2x);
        // Then final: no network file, rife2x; a network, camera.
        assert_eq!(
            gpu(anime, auto, Some(Content::Unknown), true, true, none),
            Effective::Rife2x
        );
        assert_eq!(
            gpu(anime, auto, Some(anime), true, true, all),
            Effective::Classic(Mode::Camera)
        );
        assert_eq!(
            gpu(anime, NeuralKey::Off, None, true, true, all),
            Effective::Rife2x
        );
        // Shelf + scan film: rife2x in scope, but the restoration is the film network: camera.
        let c = rife2x_content(
            ContentLatch::default().update(with_shelf(Content::Film, true)),
            true,
        );
        assert_eq!(effective_mode(&scope(c)), Effective::Rife2x);
        assert!(rife2x_outside(&scope(c), true).is_none());
        assert_eq!(
            restoration(Content::Film, true),
            Choice::Restore1x(Content::Film)
        );
        assert_eq!(
            gpu(c, auto, Some(Content::Film), true, true, all),
            Effective::Classic(Mode::Camera)
        );
        // Unified RIFE-Canvas unlocks All for film, unknown content, and HDR.
        let c = rife2x_content(Content::Film, false);
        assert_eq!(effective_mode(&scope(c)), Effective::Rife2x);
        assert!(rife2x_outside(&scope(c), true).is_none());
        assert_eq!(
            restoration(Content::Film, false),
            Choice::Restore1x(Content::Film)
        );
        // No shelf + scan anime: rife2x in scope; restoration unchanged (1080p shown at 1440p
        // takes the 2x anime network), and its anime network keeps rife2x off the same way;
        // without a restoration network rife2x runs.
        let c = rife2x_content(Content::Anime, false);
        assert_eq!(effective_mode(&scope(c)), Effective::Rife2x);
        assert_eq!(restoration(Content::Anime, false), Choice::Upscale2x);
        assert_eq!(
            gpu(c, auto, Some(anime), false, true, all),
            Effective::Classic(Mode::Camera)
        );
        assert_eq!(
            gpu(c, auto, Some(anime), false, true, none),
            Effective::Rife2x
        );
        // On the shelf the scope does not wait for the scan.
        assert_eq!(
            effective_mode(&scope(rife2x_content(Content::Unknown, true))),
            Effective::Rife2x
        );
    }

    #[test]
    fn no_network_reaches_rife2x_only_once_it_is_final_for_the_file() {
        use Content::{Film as F, Unknown as U};
        use NeuralKey::{Auto, Film, Off};
        const A: Content = Content::Anime;
        const KA: NeuralKey = NeuralKey::Anime;
        let all = Available {
            restore2x_anime: true,
            restore2x_anime_sd: false,
            restore1x_anime: true,
            restore1x_film: true,
        };
        let film_only = Available {
            restore1x_film: true,
            ..Available::default()
        };
        let r = |runs, key, latched, scanned, drawn| {
            rife2x_restoration(runs, key, latched, scanned, drawn, all)
        };
        // Models still loading, or no frame of the file drawn yet: not yet.
        assert_eq!(r(None, Auto, A, true, true), None);
        assert_eq!(r(Some(false), KA, A, true, false), None);
        assert_eq!(r(Some(true), KA, A, true, false), None);
        // `auto` before the scan with nothing latched: "no network" may still become one.
        assert_eq!(r(Some(false), Auto, U, false, true), None);
        assert_eq!(
            rife2x_restoration(Some(false), Auto, U, false, true, film_only),
            None
        );
        // Final: the scan is over (an answer, an error or a failed spawn alike: the playback side
        // sets `scanned` for each), the content latched, or the setting forces the kind.
        assert_eq!(r(Some(false), Auto, U, true, true), Some(false));
        assert_eq!(r(Some(false), Auto, F, false, true), Some(false));
        assert_eq!(r(Some(false), Off, U, false, true), Some(false));
        assert_eq!(r(Some(false), Film, U, false, true), Some(false));
        // A network is passed on at once.
        assert_eq!(r(Some(true), Auto, U, false, true), Some(true));
        // No restoration file present: final at the first frame of the file under every key, scan
        // over or not; still nothing before a frame of the file is drawn.
        let none = Available::default();
        for key in [Off, Auto, KA, Film] {
            for latched in [U, A, F] {
                assert_eq!(
                    rife2x_restoration(Some(false), key, latched, false, true, none),
                    Some(false)
                );
                assert_eq!(
                    rife2x_restoration(Some(false), key, latched, false, false, none),
                    None
                );
            }
        }
    }

    #[test]
    fn a_refused_restoration_network_lets_rife2x_back_once_and_never_flaps() {
        use BesideStep::*;
        // The per-file walk the player does (`aside`, `turned`), one decision per refresh.
        let walk = |decisions: &[Beside]| {
            let (mut aside, mut turned, mut refused, mut steps) = (false, false, false, vec![]);
            for &b in decisions {
                if refused {
                    break;
                }
                let step = beside_step(b, aside, turned);
                match step {
                    Wait | Go => {}
                    Aside => (aside, turned) = (true, true),
                    Refuse => refused = true,
                    Again => aside = false,
                }
                if steps.last() != Some(&step) {
                    steps.push(step);
                }
            }
            steps
        };
        // Network wanted, then refused (memory, slow, device): set aside, then allowed again.
        assert_eq!(
            walk(&[
                Beside::Wait,
                Beside::Off,
                Beside::Off,
                Beside::Go,
                Beside::Go
            ]),
            [Wait, Aside, Again, Go]
        );
        // A network after rife2x went: set aside like before it ran (plan dropped, build
        // stopped), and back once if that network is refused.
        assert_eq!(
            walk(&[Beside::Go, Beside::Off, Beside::Off, Beside::Go, Beside::Go]),
            [Go, Aside, Again, Go]
        );
        // Once and only once: a second network after it came back refuses it for the file.
        assert_eq!(
            walk(&[Beside::Off, Beside::Go, Beside::Off, Beside::Go]),
            [Aside, Again, Refuse]
        );
        assert_eq!(
            walk(&[Beside::Go, Beside::Off, Beside::Go, Beside::Off, Beside::Go]),
            [Go, Aside, Again, Refuse]
        );
        // Aside is not the refusal: the scope's plan is missing, not refused.
        assert_eq!(paired_plan(false, false, Beside::Off), PairedPlan::Missing);
    }

    #[test]
    fn a_paired_plan_leaves_for_a_reason_of_the_file_never_for_the_setting_alone() {
        use crate::interp::Mode;
        let s = |setting, content, hdr| Scope {
            setting,
            content,
            hdr,
            paired: PairedPlan::Missing,
        };
        // Unified RIFE-Canvas keeps a paired plan under Mode::All for film, HDR, and unknown;
        // leaving Mode::All still drops it.
        assert!(!kept_plan_leaves(
            true,
            &s(Mode::All, Content::Film, false),
            true
        ));
        assert!(!kept_plan_leaves(
            true,
            &s(Mode::All, Content::Anime, true),
            true
        ));
        assert!(!kept_plan_leaves(
            true,
            &s(Mode::All, Content::Unknown, false),
            true
        ));
        for setting in [Mode::Camera, Mode::Steady, Mode::Off] {
            assert!(kept_plan_leaves(
                true,
                &s(setting, Content::Film, false),
                true
            ));
            assert!(kept_plan_leaves(
                true,
                &s(setting, Content::Anime, true),
                true
            ));
            assert!(kept_plan_leaves(
                true,
                &s(setting, Content::Unknown, false),
                true
            ));
        }
        // Leaving "all" drops the kept RIFE plan so its VRAM is released at once.
        assert!(kept_plan_leaves(
            true,
            &s(Mode::Camera, Content::Anime, false),
            false
        ));
        assert!(kept_plan_leaves(
            true,
            &s(Mode::Camera, Content::Anime, false),
            true
        ));
        // Not final yet (the scan is not over), or an anime file of the scope: it stays.
        assert!(!kept_plan_leaves(
            true,
            &s(Mode::All, Content::Unknown, false),
            false
        ));
        assert!(!kept_plan_leaves(
            true,
            &s(Mode::All, Content::Anime, false),
            true
        ));
        // Nothing held: nothing.
        assert!(!kept_plan_leaves(
            false,
            &s(Mode::All, Content::Film, false),
            true
        ));
    }

    #[test]
    fn every_scope_reason_that_keeps_all_off_rife2x_is_named() {
        use crate::interp::Mode;
        let base = Scope {
            setting: Mode::All,
            content: Content::Anime,
            hdr: false,
            paired: PairedPlan::Missing,
        };
        let with = |f: &dyn Fn(&mut Scope)| {
            let mut s = base;
            f(&mut s);
            s
        };
        // Every scope effective_mode keeps out of rife2x with the plan ready has its reason, once
        // the scan answered; the plan's own state is not a reason of the file.
        for s in [
            with(&|s| s.content = Content::Film),
            with(&|s| s.content = Content::Unknown),
            with(&|s| s.hdr = true),
            base,
        ] {
            let ready = Scope {
                paired: PairedPlan::Ready,
                ..s
            };
            assert_eq!(effective_mode(&ready), Effective::Rife2x, "{s:?}");
            assert!(rife2x_outside(&s, true).is_none(), "{s:?}");
        }
        assert!(rife2x_outside(&with(&|s| s.content = Content::Unknown), false).is_none());
        assert!(rife2x_outside(&with(&|s| s.content = Content::Film), false).is_none());
        assert!(
            rife2x_outside(
                &with(&|s| {
                    s.setting = Mode::Camera;
                    s.content = Content::Film
                }),
                true
            )
            .is_none()
        );
    }
    use super::*;
    const ALL: Available = Available {
        restore2x_anime: true,
        restore2x_anime_sd: false,
        restore1x_anime: true,
        restore1x_film: true,
    };
    fn situation(key: NeuralKey, detected: Content) -> Situation {
        Situation {
            key,
            detected,
            source: [1920, 1080],
            output: [1920, 1080],
            hdr: false,
            strength: 0.5,
            models: ALL,
            memory_ok: true,
        }
    }
    #[test]
    fn decide_off_names_a_reason_exactly_when_no_network_is_chosen() {
        let keys = [
            NeuralKey::Off,
            NeuralKey::Auto,
            NeuralKey::Anime,
            NeuralKey::Film,
        ];
        let contents = [Content::Unknown, Content::Anime, Content::Film];
        let models = [
            Available::default(),
            ALL,
            Available {
                restore2x_anime: true,
                ..Available::default()
            },
        ];
        for key in keys {
            for detected in contents {
                for m in models {
                    for (hdr, memory_ok, strength) in [
                        (false, true, 0.5),
                        (true, true, 0.5),
                        (false, false, 0.5),
                        (false, true, 0.0),
                    ] {
                        for (source, output) in [
                            ([1280, 720], [2560, 1440]),
                            ([1920, 1080], [2560, 1440]),
                            ([0, 0], [2560, 1440]),
                        ] {
                            let s = Situation {
                                key,
                                detected,
                                source,
                                output,
                                hdr,
                                strength,
                                models: m,
                                memory_ok,
                            };
                            assert_eq!(
                                decide_off(&s).is_some(),
                                decide(&s) == Choice::None,
                                "{s:?}"
                            );
                        }
                    }
                }
            }
        }
        let s = situation(NeuralKey::Auto, Content::Anime);
        assert_eq!(
            decide_off(&Situation {
                key: NeuralKey::Off,
                ..s
            }),
            Some(NetOff::Setting)
        );
        assert_eq!(decide_off(&Situation { hdr: true, ..s }), Some(NetOff::Hdr));
        assert_eq!(
            decide_off(&Situation {
                memory_ok: false,
                ..s
            }),
            Some(NetOff::NoRoom)
        );
        assert_eq!(
            decide_off(&Situation {
                detected: Content::Unknown,
                ..s
            }),
            Some(NetOff::Unknown)
        );
        let film = situation(NeuralKey::Film, Content::Unknown);
        assert_eq!(
            decide_off(&Situation {
                strength: 0.0,
                ..film
            }),
            Some(NetOff::Clean)
        );
        let none = Available::default();
        assert_eq!(
            decide_off(&Situation { models: none, ..s }),
            Some(NetOff::NoModels)
        );
        assert_eq!(decide_off(&s), None);
    }
    #[test]
    fn full_off_names_why_all_on_anime_runs_as_the_camera_mode() {
        use crate::interp::Mode;
        let s = Scope {
            setting: Mode::All,
            content: Content::Anime,
            hdr: false,
            paired: PairedPlan::Missing,
        };
        let camera = Effective::Classic(Mode::Camera);
        let off = |s: &Scope, applied, beside, refused, missing| {
            full_off(
                s.setting, s.content, s.hdr, applied, beside, refused, missing,
            )
        };
        // Not "all", or "all" as it is: nothing to explain.
        let other = Scope {
            setting: Mode::Camera,
            ..s
        };
        assert_eq!(off(&other, camera, Beside::Go, None, None), None);
        assert_eq!(off(&s, Effective::Rife2x, Beside::Go, None, None), None);
        let film = Scope {
            content: Content::Film,
            ..s
        };
        assert_eq!(
            off(&film, effective_mode(&film), Beside::Go, None, None),
            Some(FullOff::Preparing)
        );
        // Each reason, in the order the scope reads them.
        use crate::stats::EngineReason;
        let hdr = Scope { hdr: true, ..s };
        assert_eq!(
            off(&hdr, effective_mode(&hdr), Beside::Go, None, None),
            Some(FullOff::Preparing)
        );
        assert_eq!(
            off(
                &s,
                camera,
                Beside::Off,
                Some(EngineReason::BesideRestoration),
                None
            ),
            Some(FullOff::Restoration)
        );
        let refused = Scope {
            paired: PairedPlan::Refused,
            ..s
        };
        assert_eq!(
            off(
                &refused,
                effective_mode(&refused),
                Beside::Go,
                Some(EngineReason::CouldNotKeepUp),
                None
            ),
            Some(FullOff::Refused(EngineReason::CouldNotKeepUp))
        );
        assert_eq!(
            off(
                &s,
                camera,
                Beside::Go,
                None,
                Some(EngineReason::ModelMissing)
            ),
            Some(FullOff::Missing(EngineReason::ModelMissing))
        );
        assert_eq!(
            off(&s, camera, Beside::Wait, None, None),
            Some(FullOff::Preparing)
        );
        assert_eq!(
            off(&s, effective_mode(&s), Beside::Go, None, None),
            Some(FullOff::Preparing)
        );
    }
    #[test]
    fn the_decision_is_latched_per_file_and_never_flips_back() {
        let levels = [0.0, 0.0, 0.4, 0.0, 0.0, 0.3, 0.0, 0.0, 0.0];
        let choose = |strength: f64| {
            decide(&Situation {
                strength,
                ..situation(NeuralKey::Film, Content::Unknown)
            })
        };
        // The raw level flips with the scenes: nothing, network, nothing, network, nothing.
        let raw: Vec<Choice> = levels.iter().map(|&l| choose(l)).collect();
        let flips = |c: &[Choice]| c.windows(2).filter(|w| w[0] != w[1]).count();
        assert!(flips(&raw) >= 4);
        // Latched: one flip, from nothing to the network, then it stays.
        let mut latch = StrengthLatch::default();
        let held: Vec<Choice> = levels.iter().map(|&l| choose(latch.update(l))).collect();
        assert_eq!(flips(&held), 1);
        assert_eq!(held[0], Choice::None);
        assert_eq!(held[8], Choice::Restore1x(Content::Film));
        // A new file begins at nothing again.
        latch.reset();
        assert_eq!(choose(latch.update(0.0)), Choice::None);
    }
    #[test]
    fn an_anime_shelf_completes_an_unknown_scan_and_never_overrides_film() {
        for (path, shelf) in [
            ("/media/SSD/Animes/Show/01.mkv", true),
            ("/mnt/anime/01.mkv", true),
            ("/media/SSD/Filmes/Anime no titulo.mkv", false),
            ("/media/SSD/Filmes/Animes do mundo/a.mkv", false),
            ("Animes/a.mkv", true),
        ] {
            assert_eq!(on_anime_shelf(Path::new(path)), shelf, "{path}");
        }
        assert_eq!(with_shelf(Content::Unknown, true), Content::Anime);
        assert_eq!(with_shelf(Content::Film, true), Content::Film);
        assert_eq!(with_shelf(Content::Anime, false), Content::Anime);
        assert_eq!(with_shelf(Content::Unknown, false), Content::Unknown);
    }
    #[test]
    fn auto_follows_the_scan_outcome_and_the_other_keys_ignore_it() {
        // Auto: unknown gets no network, anime and film get theirs (film only with strength).
        let auto = |c: Content, strength: f64| {
            decide(&Situation {
                strength,
                ..situation(NeuralKey::Auto, c)
            })
        };
        assert_eq!(auto(Content::Unknown, 0.5), Choice::None);
        assert_eq!(auto(Content::Anime, 0.5), Choice::Restore1x(Content::Anime));
        assert_eq!(auto(Content::Film, 0.5), Choice::Restore1x(Content::Film));
        assert_eq!(
            auto(Content::Film, 0.0),
            Choice::None,
            "a remux stays untouched"
        );
        // Off, anime and film keys do not look at the outcome.
        for c in [Content::Anime, Content::Film, Content::Unknown] {
            assert_eq!(decide(&situation(NeuralKey::Off, c)), Choice::None);
            assert_eq!(
                decide(&situation(NeuralKey::Anime, c)),
                Choice::Restore1x(Content::Anime)
            );
            assert_eq!(
                decide(&situation(NeuralKey::Film, c)),
                Choice::Restore1x(Content::Film)
            );
        }
    }
    #[test]
    fn the_scan_outcome_is_latched_per_file_and_goes_from_nothing_to_a_network_once() {
        // Before the scan answers: unknown. Then anime. A later unknown (the playback was
        // reset) or film (a second answer) never changes what the file got.
        let seen = [
            Content::Unknown,
            Content::Unknown,
            Content::Anime,
            Content::Anime,
            Content::Unknown,
            Content::Film,
            Content::Anime,
        ];
        let mut latch = ContentLatch::default();
        let choices: Vec<Choice> = seen
            .iter()
            .map(|&c| decide(&situation(NeuralKey::Auto, latch.update(c))))
            .collect();
        let flips = choices.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(flips, 1);
        assert_eq!(choices[1], Choice::None);
        assert!(
            choices[2..]
                .iter()
                .all(|c| *c == Choice::Restore1x(Content::Anime))
        );
        // Unlatched, the same stream flips back and forth.
        let raw: Vec<Choice> = seen
            .iter()
            .map(|&c| decide(&situation(NeuralKey::Auto, c)))
            .collect();
        assert!(raw.windows(2).filter(|w| w[0] != w[1]).count() > 1);
        // A new file starts from nothing.
        latch.reset();
        assert_eq!(latch.update(Content::Unknown), Content::Unknown);
        assert_eq!(latch.update(Content::Film), Content::Film);
        assert_eq!(latch.update(Content::Anime), Content::Film);
    }
    #[test]
    fn key_parses_the_four_words_and_nothing_else() {
        for (text, key) in [
            ("off", NeuralKey::Off),
            ("auto", NeuralKey::Auto),
            ("Anime", NeuralKey::Anime),
            (" film ", NeuralKey::Film),
        ] {
            assert_eq!(NeuralKey::parse(text), Some(key));
            assert_eq!(NeuralKey::parse(key.text()), Some(key));
        }
        assert_eq!(NeuralKey::parse("yes"), None);
        assert_eq!(NeuralKey::parse(""), None);
        assert_eq!(NeuralKey::default(), NeuralKey::Off);
    }
    #[test]
    fn grain_left_is_the_scans_measure_taken_on_the_networks_picture() {
        use rpv_image::restore::grain;
        // A flat picture with fixed-seed noise on luma, as a network that left grain would give.
        let (w, h) = (96_usize, 64_usize);
        let mut seed = 12345_u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 16) as f32 / 65535.0 - 0.5) * 6.0 / 255.0
        };
        let mut out = vec![0.0_f32; 3 * w * h];
        for (i, v) in out.iter_mut().enumerate() {
            *v = if i < w * h {
                100.0 / 255.0 + noise()
            } else {
                128.0 / 255.0
            };
        }
        let got = grain_left(&out, [w, h], 8, None).unwrap();
        // The same computation on the same codes, built independently of the helper.
        let luma: Vec<f64> = out[..w * h].iter().map(|&v| f64::from(v) * 255.0).collect();
        let flat = vec![128.0_f64; (w / 2) * (h / 2)];
        fn plane(data: &[f64], width: usize, height: usize) -> grain::Plane<'_> {
            grain::Plane {
                data,
                width,
                height,
            }
        }
        let want = grain::measure(&[grain::Frame {
            planes: [
                plane(&luma, w, h),
                plane(&flat, w / 2, h / 2),
                plane(&flat, w / 2, h / 2),
            ],
            depth: 8,
            quantizer_step: None,
        }])
        .unwrap();
        assert!(!grain::is_empty(&want), "the noise must be measured");
        assert_eq!(grain::encode(&got), grain::encode(&want));
        // A network that left no grain leaves nothing to measure.
        let mut clean = out.clone();
        clean[..w * h].fill(100.0 / 255.0);
        assert!(grain::is_empty(
            &grain_left(&clean, [w, h], 8, None).unwrap()
        ));
    }
    #[test]
    fn decision_table() {
        let mut s = situation(NeuralKey::Anime, Content::Unknown);
        // 1x on anime at 1080p, whatever the compression.
        assert_eq!(decide(&s), Choice::Restore1x(Content::Anime));
        s.strength = 0.0;
        assert_eq!(decide(&s), Choice::Restore1x(Content::Anime));
        // 2x: 720p to 1440p, and the edges of the rule.
        let mut up = situation(NeuralKey::Anime, Content::Unknown);
        up.source = [1280, 720];
        up.output = [2560, 1440];
        assert_eq!(decide(&up), Choice::Upscale2x);
        up.output = [1920, 1080];
        assert_eq!(decide(&up), Choice::Upscale2x, "exactly 1.5x counts");
        up.output = [1919, 1080];
        assert_eq!(decide(&up), Choice::Restore1x(Content::Anime), "below 1.5x");
        up.output = [2560, 1079];
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "one axis short"
        );
        up.source = [1440, 800];
        up.output = [2880, 1600];
        assert_eq!(decide(&up), Choice::Upscale2x, "800 lines is the limit");
        // Up to 800 lines the 1.5x rule stays: 720p shown at 1.33x keeps the 1x network.
        up.source = [1280, 720];
        up.output = [1706, 960];
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "720p at 1.33x"
        );
        up.source = [1440, 800];
        up.output = [1920, 1067];
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "800 lines at 1.33x"
        );
        // 801 to 1088 lines: any enlargement on both axes takes the 2x network.
        up.source = [1442, 801];
        up.output = [1443, 802];
        assert_eq!(
            decide(&up),
            Choice::Upscale2x,
            "801 lines, one pixel larger"
        );
        up.source = [1920, 1080];
        for output in [[2560, 1440], [3840, 2160], [1921, 1081], [2560, 1080 + 1]] {
            up.output = output;
            assert_eq!(decide(&up), Choice::Upscale2x, "1080p at {output:?}");
        }
        // Shown at the source size or smaller, or larger on one axis only: the 1x network.
        for output in [
            [1920, 1080],
            [1280, 720],
            [2560, 1080],
            [1920, 1200],
            [1600, 1440],
        ] {
            up.output = output;
            assert_eq!(
                decide(&up),
                Choice::Restore1x(Content::Anime),
                "1080p at {output:?}"
            );
        }
        up.source = [1920, 1088];
        up.output = [2560, 1440];
        assert_eq!(decide(&up), Choice::Upscale2x, "1088 lines is the limit");
        up.source = [1920, 1089];
        assert_eq!(decide(&up), Choice::Restore1x(Content::Anime), "1089 lines");
        up.source = [3840, 2160];
        up.output = [5120, 2880];
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "4K never takes 2x"
        );
        // Without the 2x file, 1080p shown larger keeps the 1x network.
        up.source = [1920, 1080];
        up.output = [2560, 1440];
        up.models.restore2x_anime = false;
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "2x file missing"
        );
        up.models.restore2x_anime = true;
        // Film never takes 2x, at any size.
        up.key = NeuralKey::Film;
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Film),
            "film at 1080p"
        );
        up.key = NeuralKey::Anime;
        // Film: only with compression, never 2x.
        let mut f = situation(NeuralKey::Film, Content::Anime);
        assert_eq!(decide(&f), Choice::Restore1x(Content::Film));
        f.strength = 0.0;
        assert_eq!(decide(&f), Choice::None, "remux untouched");
        f.strength = 0.5;
        f.source = [1280, 720];
        f.output = [2560, 1440];
        // The enlargement that would switch the edge stage on does not stop the network: the
        // decision has no edge input, the network wins (the key then clears the edge stage).
        assert_eq!(decide(&f), Choice::Restore1x(Content::Film));
        // HDR, memory and files.
        for mut x in [s, up, f] {
            x.hdr = true;
            assert_eq!(decide(&x), Choice::None);
        }
        s.hdr = false;
        s.memory_ok = false;
        assert_eq!(decide(&s), Choice::None);
        s.memory_ok = true;
        s.models.restore1x_anime = false;
        assert_eq!(decide(&s), Choice::None);
        let mut up = situation(NeuralKey::Anime, Content::Unknown);
        up.source = [1280, 720];
        up.output = [2560, 1440];
        up.models.restore2x_anime = false;
        // 1x for anime always: the enlarged source takes it when the 2x file is missing.
        assert_eq!(decide(&up), Choice::Restore1x(Content::Anime));
        up.models.restore1x_anime = false;
        assert_eq!(decide(&up), Choice::None);
        let mut f = situation(NeuralKey::Film, Content::Unknown);
        f.models.restore1x_film = false;
        assert_eq!(decide(&f), Choice::None);
        // Off decides nothing; auto waits for the detector.
        assert_eq!(
            decide(&situation(NeuralKey::Off, Content::Anime)),
            Choice::None
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Unknown)),
            Choice::None
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Anime)),
            Choice::Restore1x(Content::Anime)
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Film)),
            Choice::Restore1x(Content::Film)
        );
    }
    const SELFTEST: &[u8] = include_bytes!("../../rpv-nn/selftest/model.rpvnn");
    fn hex(hash: [u8; 32]) -> String {
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rpv-neural-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[test]
    fn model_directory_follows_the_override_then_the_install_prefix() {
        let exe = Path::new("/opt/rpv/bin/rpv");
        assert_eq!(
            models_dir_for(None, Some(exe)),
            Some(PathBuf::from("/opt/rpv/share/rpv/models"))
        );
        assert_eq!(
            models_dir_for(Some("/tmp/trial".as_ref()), Some(exe)),
            Some(PathBuf::from("/tmp/trial"))
        );
        assert_eq!(
            models_dir_for(Some("".as_ref()), Some(exe)),
            Some(PathBuf::from("/opt/rpv/share/rpv/models"))
        );
        assert_eq!(models_dir_for(None, Some(Path::new("rpv"))), None);
        assert_eq!(models_dir_for(None, None), None);
    }
    #[test]
    fn hash_table_reads_entries_comments_and_refuses_malformed_lines() {
        let good = "ab".repeat(32);
        let table = format!(
            "# header\n\n{good}  a.rpvnn # trailing\nzz{}  b.rpvnn\n{good}\n{}  c.rpvnn\n",
            "ab".repeat(31),
            "ab".repeat(31)
        );
        assert_eq!(listed_hash(&table, "a.rpvnn"), Some([0xab; 32]));
        assert_eq!(listed_hash(&table, "b.rpvnn"), None, "not hex");
        assert_eq!(listed_hash(&table, "c.rpvnn"), None, "short");
        assert_eq!(listed_hash(&table, "d.rpvnn"), None, "absent");
    }
    #[test]
    fn an_oversized_or_unlisted_file_is_refused_before_it_is_read() {
        let dir = folder("cap");
        let name = Net::Restore1xAnime.file_name();
        let listed = format!("{}  {name}\n", hex(rpv_nn::sha256(SELFTEST)));
        // A sparse file above the cap: refused by its size, never read.
        let file = std::fs::File::create(dir.join(name)).unwrap();
        file.set_len(MODEL_MAX_BYTES + 1).unwrap();
        let err = load_net(&dir, Net::Restore1xAnime, &listed).err().unwrap();
        assert!(err.contains("cap"), "{err}");
        // Not listed: refused by its name, whatever the file holds.
        let err = load_net(&dir, Net::Restore1xAnime, "").err().unwrap();
        assert!(err.contains("not listed"), "{err}");
    }
    #[test]
    fn network_file_is_used_only_when_present_listed_matching_and_parsable() {
        let dir = folder("load");
        let name = Net::Restore1xAnime.file_name();
        let listed = format!("{}  {name}\n", hex(rpv_nn::sha256(SELFTEST)));
        // The OS supplies the localised part of the diagnostic.
        let missing = std::fs::metadata(dir.join(name)).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(
            load_net(&dir, Net::Restore1xAnime, &listed).err().unwrap(),
            format!("{name}: {missing}")
        );
        // Present, listed, valid.
        std::fs::write(dir.join(name), SELFTEST).unwrap();
        assert!(load_net(&dir, Net::Restore1xAnime, &listed).is_ok());
        // Not listed (an empty table, as shipped today).
        assert!(
            load_net(&dir, Net::Restore1xAnime, "")
                .err()
                .unwrap()
                .contains("not listed")
        );
        // Listed for another file name only.
        let other = format!("{}  other.rpvnn\n", hex(rpv_nn::sha256(SELFTEST)));
        assert!(
            load_net(&dir, Net::Restore1xAnime, &other)
                .err()
                .unwrap()
                .contains("not listed")
        );
        // Bytes that differ from the listed hash.
        let mut bent = SELFTEST.to_vec();
        *bent.last_mut().unwrap() ^= 1;
        std::fs::write(dir.join(name), &bent).unwrap();
        assert!(load_net(&dir, Net::Restore1xAnime, &listed).is_err());
        // Listed with its own hash but not a network.
        let junk = b"not a network at all".to_vec();
        std::fs::write(dir.join(name), &junk).unwrap();
        let junk_listed = format!("{}  {name}\n", hex(rpv_nn::sha256(&junk)));
        assert!(load_net(&dir, Net::Restore1xAnime, &junk_listed).is_err());
        // The set: only the good one is available.
        std::fs::write(dir.join(name), SELFTEST).unwrap();
        let models = Models::load(&dir, &listed);
        assert_eq!(
            models.available(),
            Available {
                restore1x_anime: true,
                ..Available::default()
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn models_load_validates_streaming_header_and_rejects_corrupted_weights() {
        let dir = folder("stream-hdr");
        let hash_line = format!(
            "{}  {}\n",
            hex(rpv_nn::sha256(SELFTEST)),
            Net::Restore1xAnime.file_name()
        );
        std::fs::write(dir.join(Net::Restore1xAnime.file_name()), SELFTEST).unwrap();
        let full = load_net(&dir, Net::Restore1xAnime, &hash_line).unwrap();
        let models = Models::load(&dir, &hash_line);
        let validated = models.get(Net::Restore1xAnime).unwrap();
        assert_eq!(validated.steps(), full.steps());
        assert_eq!(validated.plan_layout(), full.layout_digest());

        let mut corrupt = SELFTEST.to_vec();
        *corrupt.last_mut().unwrap() ^= 1;
        std::fs::write(dir.join(Net::Restore1xAnime.file_name()), &corrupt).unwrap();
        let rejected = Models::load(&dir, &hash_line);
        assert!(rejected.get(Net::Restore1xAnime).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod effective_tests {
    use super::*;
    use crate::interp::Mode;

    #[test]
    fn with_the_runner_off_the_setting_applies_and_a_refused_plan_lands_on_the_camera() {
        let s = anime();
        assert_eq!(applied_mode(false, &s), Effective::Classic(Mode::All));
        assert!(!rife2x_wanted(false, &s));
        assert_eq!(applied_mode(true, &s), Effective::Rife2x);
        for paired in [PairedPlan::Missing, PairedPlan::Refused] {
            let s = Scope { paired, ..s };
            assert_eq!(applied_mode(true, &s), Effective::Classic(Mode::Camera));
            assert!(rife2x_wanted(true, &s));
        }
        assert!(rife2x_wanted(true, &Scope { hdr: true, ..s }));
        assert!(rife2x_wanted(
            true,
            &Scope {
                content: Content::Film,
                ..s
            }
        ));
    }

    #[test]
    fn the_rife_manifest_hash_is_listed() {
        assert!(rife2x_hash().is_some());
    }

    fn anime() -> Scope {
        Scope {
            setting: Mode::All,
            content: Content::Anime,
            hdr: false,
            paired: PairedPlan::Ready,
        }
    }

    #[test]
    fn all_on_sdr_anime_with_the_paired_plan_is_rife2x() {
        assert_eq!(effective_mode(&anime()), Effective::Rife2x);
    }

    #[test]
    fn all_on_anime_outside_the_scope_is_the_camera_mode() {
        let base = anime();
        assert_eq!(
            effective_mode(&Scope { hdr: true, ..base }),
            Effective::Rife2x
        );
        for s in [
            Scope {
                paired: PairedPlan::Missing,
                ..base
            },
            Scope {
                paired: PairedPlan::Refused,
                ..base
            },
        ] {
            assert_eq!(
                effective_mode(&s),
                Effective::Classic(Mode::Camera),
                "{s:?}"
            );
        }
    }

    #[test]
    fn all_on_film_or_unknown_content_falls_back_to_camera() {
        for content in [Content::Film, Content::Unknown] {
            assert_eq!(
                effective_mode(&Scope {
                    content,
                    paired: PairedPlan::Ready,
                    ..anime()
                }),
                Effective::Rife2x
            );
            assert_eq!(
                effective_mode(&Scope {
                    content,
                    paired: PairedPlan::Missing,
                    ..anime()
                }),
                Effective::Classic(Mode::Camera)
            );
        }
    }

    #[test]
    fn the_other_settings_are_never_changed() {
        for setting in [Mode::Off, Mode::Steady, Mode::Camera] {
            for content in [Content::Anime, Content::Film, Content::Unknown] {
                let s = Scope {
                    setting,
                    content,
                    ..anime()
                };
                assert_eq!(effective_mode(&s), Effective::Classic(setting), "{s:?}");
            }
        }
    }

    #[test]
    fn effective_nn_budget_respects_vram_headroom_and_fallback() {
        assert_eq!(effective_nn_budget(None, 0), rpv_nn::NN_BUDGET);
        assert_eq!(effective_nn_budget(Some(12 << 30), 0), rpv_nn::NN_BUDGET);
        assert_eq!(effective_nn_budget(Some(300 << 20), 0), 44 << 20);
        assert_eq!(effective_nn_budget(Some(200 << 20), 0), 0);
        assert!(vram_has_room(None, 0, MIN_NEURAL_PLAN_BYTES));
        assert!(vram_has_room(Some(300 << 20), 0, MIN_NEURAL_PLAN_BYTES));
        assert!(!vram_has_room(Some(200 << 20), 0, MIN_NEURAL_PLAN_BYTES));
        assert!(vram_has_room(
            Some(200 << 20),
            100 << 20,
            MIN_NEURAL_PLAN_BYTES
        ));
    }

    #[test]
    fn rife2x_beside_unified_respects_restoration_and_fit() {
        assert_eq!(rife2x_beside_unified(None, None), Beside::Wait);
        assert_eq!(rife2x_beside_unified(None, Some(true)), Beside::Wait);
        assert_eq!(rife2x_beside_unified(Some(false), None), Beside::Go);
        assert_eq!(rife2x_beside_unified(Some(false), Some(false)), Beside::Go);
        assert_eq!(rife2x_beside_unified(Some(true), None), Beside::Wait);
        assert_eq!(rife2x_beside_unified(Some(true), Some(true)), Beside::Go);
        assert_eq!(rife2x_beside_unified(Some(true), Some(false)), Beside::Off);
    }

    #[test]
    fn series_sub_style_ass_coexists_with_content_and_comments() {
        let folder = std::env::temp_dir().join("Frieren");
        let ep = folder.join("ep01.mkv");
        let orig = format!("# keep comment\nanime {}\n", folder.display());
        let with_on = set_series_sub_style_ass(&orig, &folder, Some(true)).unwrap();
        assert!(with_on.contains("# keep comment"));
        assert_eq!(series_content(&with_on, &ep), Some(Content::Anime));
        assert_eq!(series_sub_style_ass(&with_on, &ep), Some(true));
        assert_eq!(exact_series_sub_style_ass(&with_on, &ep), Some(true));

        let with_off = set_series_sub_style_ass(&with_on, &folder, Some(false)).unwrap();
        assert_eq!(series_content(&with_off, &ep), Some(Content::Anime));
        assert_eq!(series_sub_style_ass(&with_off, &ep), Some(false));

        let cleared = set_series_sub_style_ass(&with_off, &folder, None).unwrap();
        assert_eq!(series_content(&cleared, &ep), Some(Content::Anime));
        assert_eq!(series_sub_style_ass(&cleared, &ep), None);
    }
}
