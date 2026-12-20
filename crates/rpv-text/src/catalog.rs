//! Discover system/attached fonts, choose fallback runs using actual cmap coverage, and select
//! faces for ASS with the same name/attribute rules as libass 0.17.
use super::*;
use skrifa::{Tag, attribute::Style, string::StringId};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path as FilePath, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
enum Source {
    File(PathBuf),
    Attached(Arc<[u8]>),
}

/// One selectable face, identified by its source and face index inside that source.
///
/// A system face has `path = Some(..)` and `attachment = None`; a face that came from Matroska
/// attachments or from an ASS `[Fonts]` section has `path = None` and the attachment/embedded
/// name in `attachment`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceRef {
    /// Primary family name (the English name when the font provides one).
    pub family: String,
    /// Primary full name.
    pub full_name: String,
    /// Primary PostScript name, when the font has one.
    pub postscript_name: Option<String>,
    /// Font file on disk, for system fonts.
    pub path: Option<PathBuf>,
    /// Attachment or embedded-file name, for fonts supplied by the user.
    pub attachment: Option<String>,
    /// Face index inside a collection (`0` for a plain font file).
    pub index: u32,
    /// OS/2 weight class, mapped through libass's legacy 1..9 rules.
    pub weight: u16,
    /// Whether the OS/2 `fsSelection` italic bit is set.
    pub italic: bool,
    /// Whether the face is flagged bold in `fsSelection` (libass's synthetic-bold test).
    pub bold: bool,
    /// Whether the face stores PostScript/CFF outlines (libass shears those by 10 degrees).
    pub postscript_outlines: bool,
    /// Stable position of the face in the catalog; distinguishes same-named attachments.
    pub order: u32,
    /// The variable font's named instance this face draws, as fontconfig lists each one;
    /// `None` is the font's default instance.
    pub instance: Option<u16>,
}

#[derive(Clone)]
struct Face {
    source: Source,
    index: u32,
    instance: Option<u16>,
    coverage: Arc<[u32]>,
    /// Primary full name, used in the renderer log.
    name: String,
    families: Vec<String>,
    fullnames: Vec<String>,
    postscript_names: Vec<String>,
    postscript: Option<String>,
    /// Actual OS/2 weight, as libass sees it.
    tt_weight: i32,
    /// Weight used when ranking fonts for the existing raster fallback.
    weight: f32,
    italic: bool,
    bold: bool,
    postscript_outlines: bool,
    variable: bool,
    score: u32,
    attachment_name: Option<String>,
}

impl Face {
    fn has_glyph(&self, c: char) -> bool {
        c == '\0' || self.coverage.binary_search(&(c as u32)).is_ok()
    }

    fn matches_family(&self, family: &str) -> bool {
        self.families.iter().any(|name| names_equal(name, family))
    }

    fn matches_full_or_postscript(&self, name: &str) -> bool {
        let full = self.fullnames.iter().any(|n| names_equal(n, name));
        let postscript = self.postscript_names.iter().any(|n| names_equal(n, name));
        if full == postscript {
            full
        } else if self.postscript_outlines {
            postscript
        } else {
            full
        }
    }

    /// libass's `font_attributes_similarity`: lower is better.
    fn similarity(&self, requested_weight: i32, requested_italic: bool) -> u32 {
        let mut score = 0;
        if requested_italic && !self.italic {
            score += 1;
        } else if !requested_italic && self.italic {
            score += 4;
        }
        let mut weight = self.tt_weight;
        if requested_weight > weight + 150 && !self.bold {
            weight += 120;
        }
        score + (73 * (weight - requested_weight).unsigned_abs()) / 256
    }

    fn new(source: Source, index: u32) -> Self {
        Self {
            source,
            index,
            instance: None,
            coverage: Arc::from([]),
            name: String::new(),
            families: vec![],
            fullnames: vec![],
            postscript_names: vec![],
            postscript: None,
            tt_weight: 400,
            weight: 400.0,
            italic: false,
            bold: false,
            postscript_outlines: false,
            variable: false,
            score: 0,
            attachment_name: None,
        }
    }

    fn face_ref(&self, order: usize) -> FaceRef {
        FaceRef {
            family: self.families.first().cloned().unwrap_or_default(),
            full_name: self.name.clone(),
            postscript_name: self.postscript.clone(),
            path: match &self.source {
                Source::File(path) => Some(path.clone()),
                Source::Attached(_) => None,
            },
            attachment: match &self.source {
                Source::File(_) => None,
                Source::Attached(_) => self.attachment_name.clone(),
            },
            index: self.index,
            weight: self.tt_weight.clamp(0, u16::MAX as i32) as u16,
            italic: self.italic,
            bold: self.bold,
            postscript_outlines: self.postscript_outlines,
            order: order as u32,
            instance: self.instance,
        }
    }
}

/// One face per named instance that differs from `base` only in weight, as fontconfig lists
/// them for libass: "Noto Sans Bold" out of `NotoSans[wght].ttf`. Instances that also move
/// another axis (a condensed width, say) are left out, since selection knows only weight.
fn weight_instances(font: &FontRef, base: &Face) -> Vec<Face> {
    let axes = font.axes();
    let Some(wght) = axes.iter().position(|a| a.tag() == "wght") else {
        return vec![];
    };
    let default = axes.get(wght).map_or(400.0, |a| a.default_value());
    let mut out = Vec::new();
    for (i, instance) in font.named_instances().iter().enumerate() {
        let coords: Vec<f32> = instance.user_coords().collect();
        let others_default = axes
            .iter()
            .enumerate()
            .all(|(n, axis)| n == wght || coords.get(n) == Some(&axis.default_value()));
        let Some(&weight) = coords.get(wght) else {
            continue;
        };
        if !others_default || weight == default || i > usize::from(u16::MAX) {
            continue;
        }
        let Some(subfamily) = localized_names(font, instance.subfamily_name_id())
            .into_iter()
            .next()
        else {
            continue;
        };
        let mut face = Face::new(base.source.clone(), base.index);
        face.coverage = base.coverage.clone();
        face.families = base.families.clone();
        face.italic = base.italic;
        face.postscript_outlines = base.postscript_outlines;
        face.variable = true;
        face.weight = base.weight;
        face.attachment_name = base.attachment_name.clone();
        face.instance = Some(i as u16);
        face.tt_weight = weight.round() as i32;
        face.bold = weight >= 700.0;
        face.fullnames = base
            .families
            .iter()
            .map(|family| format!("{family} {subfamily}"))
            .collect();
        face.name = face.fullnames.first().cloned().unwrap_or_default();
        face.postscript_names = instance
            .postscript_name_id()
            .map(|id| localized_names(font, id))
            .unwrap_or_default();
        face.postscript = face.postscript_names.first().cloned();
        // The default instance keeps first place in the fallback order.
        face.score = base.score + 500 + (weight - 650.0).abs() as u32;
        out.push(face);
    }
    out
}

/// Family substitutions fontconfig applies on this system.
///
/// libass asks fontconfig for a substitution list when a family is not present, and tries each
/// name in order. Linking fontconfig would add a dependency, so this is the fixed, documented
/// subset that real ASS scripts use. The first target of each list is what `fc-match` returns
/// here; the following entries are portable fallbacks. A requested family is always tried before
/// its aliases, so an attached or installed face with that exact name still wins.
const FONTCONFIG_ALIASES: &[(&str, &[&str])] = &[
    // fc-match Courier -> Nimbus Mono PS
    (
        "courier",
        &["Nimbus Mono PS", "Liberation Mono", "DejaVu Sans Mono"],
    ),
    // fc-match "Courier New" -> the installed Courier New, else the Courier alias.
    (
        "courier new",
        &[
            "Courier New",
            "Nimbus Mono PS",
            "Liberation Mono",
            "DejaVu Sans Mono",
        ],
    ),
    // fc-match Helvetica -> Nimbus Sans
    (
        "helvetica",
        &["Nimbus Sans", "Liberation Sans", "Arial", "DejaVu Sans"],
    ),
    // fc-match Arial -> the installed Arial, else the metric-compatible Liberation Sans.
    ("arial", &["Arial", "Liberation Sans", "DejaVu Sans"]),
    // fc-match Times -> Nimbus Roman
    (
        "times",
        &["Nimbus Roman", "Liberation Serif", "DejaVu Serif"],
    ),
    // fc-match "Times New Roman" -> the installed Times New Roman, else Liberation Serif.
    (
        "times new roman",
        &["Times New Roman", "Liberation Serif", "DejaVu Serif"],
    ),
    // fc-match sans-serif -> Inter on this machine.
    (
        "sans-serif",
        &[
            "Inter",
            "DejaVu Sans",
            "Liberation Sans",
            "Noto Sans",
            "Arial",
        ],
    ),
    // fc-match serif -> Noto Serif.
    (
        "serif",
        &[
            "Noto Serif",
            "DejaVu Serif",
            "Liberation Serif",
            "Times New Roman",
        ],
    ),
    // fc-match "Noto Sans" -> Noto Sans, else portable sans fallbacks.
    (
        "noto sans",
        &[
            "Noto Sans",
            "Inter",
            "DejaVu Sans",
            "Liberation Sans",
            "Arial",
        ],
    ),
    // Windows monospace fonts commonly used in ASS scripts.
    (
        "consolas",
        &[
            "Consolas",
            "Liberation Mono",
            "DejaVu Sans Mono",
            "Noto Sans Mono",
        ],
    ),
    (
        "lucida console",
        &[
            "Lucida Console",
            "Liberation Mono",
            "DejaVu Sans Mono",
            "Noto Sans Mono",
        ],
    ),
    // Windows CJK fonts mapped to Noto / Source Han equivalents when absent on Linux.
    (
        "ms gothic",
        &[
            "MS Gothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "VL Gothic",
            "IPAGothic",
            "DejaVu Sans",
        ],
    ),
    (
        "ｍｓ ゴシック",
        &[
            "MS Gothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "VL Gothic",
            "IPAGothic",
            "DejaVu Sans",
        ],
    ),
    (
        "ms pgothic",
        &[
            "MS PGothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "IPAPGothic",
            "DejaVu Sans",
        ],
    ),
    (
        "ｍｓ ｐゴシック",
        &[
            "MS PGothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "IPAPGothic",
            "DejaVu Sans",
        ],
    ),
    (
        "ms mincho",
        &[
            "MS Mincho",
            "Noto Serif CJK JP",
            "Source Han Serif JP",
            "IPAMincho",
            "DejaVu Serif",
        ],
    ),
    (
        "ｍｓ 明朝",
        &[
            "MS Mincho",
            "Noto Serif CJK JP",
            "Source Han Serif JP",
            "IPAMincho",
            "DejaVu Serif",
        ],
    ),
    (
        "ms pmincho",
        &[
            "MS PMincho",
            "Noto Serif CJK JP",
            "Source Han Serif JP",
            "IPAPMincho",
            "DejaVu Serif",
        ],
    ),
    (
        "ｍｓ ｐ明朝",
        &[
            "MS PMincho",
            "Noto Serif CJK JP",
            "Source Han Serif JP",
            "IPAPMincho",
            "DejaVu Serif",
        ],
    ),
    (
        "meiryo",
        &[
            "Meiryo",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "DejaVu Sans",
        ],
    ),
    (
        "メイリオ",
        &[
            "Meiryo",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "DejaVu Sans",
        ],
    ),
    (
        "yu gothic",
        &[
            "Yu Gothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "DejaVu Sans",
        ],
    ),
    (
        "游ゴシック",
        &[
            "Yu Gothic",
            "Noto Sans CJK JP",
            "Source Han Sans JP",
            "DejaVu Sans",
        ],
    ),
    (
        "microsoft yahei",
        &[
            "Microsoft YaHei",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
        ],
    ),
    (
        "微软雅黑",
        &[
            "Microsoft YaHei",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
        ],
    ),
    (
        "simhei",
        &[
            "SimHei",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Zen Hei",
        ],
    ),
    (
        "黑体",
        &[
            "SimHei",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Zen Hei",
        ],
    ),
    (
        "simsun",
        &["SimSun", "Noto Serif CJK SC", "Source Han Serif SC"],
    ),
    (
        "宋体",
        &["SimSun", "Noto Serif CJK SC", "Source Han Serif SC"],
    ),
    (
        "malgun gothic",
        &["Malgun Gothic", "Noto Sans CJK KR", "Source Han Sans KR"],
    ),
    (
        "맑은 고딕",
        &["Malgun Gothic", "Noto Sans CJK KR", "Source Han Sans KR"],
    ),
    // fc-match monospace -> JetBrainsMonoNerdFontMono-Regular.ttf. fontconfig reports its
    // typographic family (ID 16, "JetBrainsMono Nerd Font Mono"), but the catalog matches the
    // ID 1 family libass sees for embedded faces, which is "JetBrainsMono NFM".
    (
        "monospace",
        &[
            "JetBrainsMono NFM",
            "JetBrainsMono Nerd Font Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
        ],
    ),
];

fn family_candidates(family: &str) -> Vec<&str> {
    let mut candidates = vec![family];
    if let Some((_, aliases)) = FONTCONFIG_ALIASES
        .iter()
        .find(|(name, _)| names_equal(name, family))
    {
        for alias in *aliases {
            if !names_equal(alias, family) {
                candidates.push(alias);
            }
        }
    }
    candidates
}

/// A system font file as last read: its length and modification time then, and its shared faces.
type FontFile = (u64, Option<SystemTime>, Vec<Arc<Face>>);

struct FontStore {
    loaded_disk: bool,
    files: BTreeMap<PathBuf, FontFile>,
}

/// Every system font file read by this process. Reading them all takes longer than anything else
/// in opening a video, and the overlay, the subtitles and the font lists each ask for them.
static FILES: Mutex<FontStore> = Mutex::new(FontStore {
    loaded_disk: false,
    files: BTreeMap::new(),
});

static FILE_BYTES: Mutex<BTreeMap<PathBuf, std::sync::Weak<[u8]>>> = Mutex::new(BTreeMap::new());

fn shared_font_file(path: &FilePath) -> std::io::Result<Arc<[u8]>> {
    if let Ok(guard) = FILE_BYTES.lock()
        && let Some(weak) = guard.get(path)
        && let Some(arc) = weak.upgrade()
    {
        return Ok(arc);
    }
    let bytes: Arc<[u8]> = Arc::from(std::fs::read(path)?);
    if let Ok(mut guard) = FILE_BYTES.lock() {
        guard.retain(|_, weak| weak.strong_count() > 0);
        guard.insert(path.to_path_buf(), Arc::downgrade(&bytes));
    }
    Ok(bytes)
}

const DISK_CACHE_MAGIC: &[u8; 8] = b"RPVFNT01";
const DISK_CACHE_VERSION: u32 = 2;

fn font_catalog_cache_path() -> Option<PathBuf> {
    if std::env::var_os("RPV_TEST_NO_FONT_CACHE").is_some() {
        return None;
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("rpv").join("font-catalog.bin"))
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".cache"))
            })?;
        Some(base.join("rpv").join("font-catalog.bin"))
    }
}

fn write_u8(w: &mut impl Write, v: u8) -> std::io::Result<()> {
    w.write_all(&[v])
}

fn write_u16(w: &mut impl Write, v: u16) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u32(w: &mut impl Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_i32(w: &mut impl Write, v: i32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64(w: &mut impl Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_f32(w: &mut impl Write, v: f32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_str(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    let len = u32::try_from(bytes.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    write_u32(w, len)?;
    w.write_all(bytes)
}

fn write_str_list(w: &mut impl Write, list: &[String]) -> std::io::Result<()> {
    let len = u32::try_from(list.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    write_u32(w, len)?;
    for s in list {
        write_str(w, s)?;
    }
    Ok(())
}

fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut buf = [0u8; 1];
    r.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u16(r: &mut impl Read) -> std::io::Result<u16> {
    let mut buf = [0u8; 2];
    r.read_exact(&mut buf)?;
    Ok(u16::from_le_bytes(buf))
}

fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_i32(r: &mut impl Read) -> std::io::Result<i32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(i32::from_le_bytes(buf))
}

fn read_u64(r: &mut impl Read) -> std::io::Result<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

fn read_f32(r: &mut impl Read) -> std::io::Result<f32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(f32::from_le_bytes(buf))
}

fn read_str(r: &mut impl Read) -> std::io::Result<String> {
    let len = read_u32(r)? as usize;
    if len > 1024 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    String::from_utf8(buf).map_err(|_| std::io::ErrorKind::InvalidData.into())
}

fn read_str_list(r: &mut impl Read) -> std::io::Result<Vec<String>> {
    let len = read_u32(r)? as usize;
    if len > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(read_str(r)?);
    }
    Ok(out)
}

fn encode_time(t: Option<SystemTime>) -> Option<(u64, u32)> {
    let dur = t?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

fn write_coverage_ranges(w: &mut impl Write, cov: &[u32]) -> std::io::Result<()> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &cp in cov {
        if let Some((start, count)) = ranges.last_mut()
            && *start + *count == cp
        {
            *count += 1;
        } else {
            ranges.push((cp, 1));
        }
    }
    let len = u32::try_from(ranges.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    write_u32(w, len)?;
    for (start, count) in ranges {
        write_u32(w, start)?;
        write_u32(w, count)?;
    }
    Ok(())
}

fn save_disk_cache(cache_path: &FilePath, files: &BTreeMap<PathBuf, FontFile>) {
    let Some(parent) = cache_path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let valid_files: Vec<(&str, &FontFile)> = files
        .iter()
        .filter_map(|(path, entry)| path.to_str().map(|s| (s, entry)))
        .collect();
    let tmp = cache_path.with_extension(format!("bin.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let file = File::create(&tmp)?;
        let mut w = BufWriter::new(file);
        w.write_all(DISK_CACHE_MAGIC)?;
        write_u32(&mut w, DISK_CACHE_VERSION)?;
        let count =
            u32::try_from(valid_files.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        write_u32(&mut w, count)?;
        for (path_str, (len, modified, faces)) in valid_files {
            write_str(&mut w, path_str)?;
            write_u64(&mut w, *len)?;
            match encode_time(*modified) {
                Some((secs, nanos)) => {
                    write_u8(&mut w, 1)?;
                    write_u64(&mut w, secs)?;
                    write_u32(&mut w, nanos)?;
                }
                None => write_u8(&mut w, 0)?,
            }
            let nfaces =
                u32::try_from(faces.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
            write_u32(&mut w, nfaces)?;
            let mut prev: Option<(u32, &Arc<[u32]>)> = None;
            for face in faces {
                write_u32(&mut w, face.index)?;
                match face.instance {
                    Some(inst) => {
                        write_u8(&mut w, 1)?;
                        write_u16(&mut w, inst)?;
                    }
                    None => write_u8(&mut w, 0)?,
                }
                if let Some((prev_idx, prev_cov)) = prev
                    && prev_idx == face.index
                    && Arc::ptr_eq(prev_cov, &face.coverage)
                {
                    write_u8(&mut w, 1)?;
                } else {
                    write_u8(&mut w, 0)?;
                    write_coverage_ranges(&mut w, &face.coverage)?;
                }
                prev = Some((face.index, &face.coverage));
                write_str(&mut w, &face.name)?;
                write_str_list(&mut w, &face.families)?;
                write_str_list(&mut w, &face.fullnames)?;
                write_str_list(&mut w, &face.postscript_names)?;
                match &face.postscript {
                    Some(ps) => {
                        write_u8(&mut w, 1)?;
                        write_str(&mut w, ps)?;
                    }
                    None => write_u8(&mut w, 0)?,
                }
                write_i32(&mut w, face.tt_weight)?;
                write_f32(&mut w, face.weight)?;
                write_u8(&mut w, u8::from(face.italic))?;
                write_u8(&mut w, u8::from(face.bold))?;
                write_u8(&mut w, u8::from(face.postscript_outlines))?;
                write_u8(&mut w, u8::from(face.variable))?;
                write_u32(&mut w, face.score)?;
            }
        }
        w.flush()
    })();
    if write_res.is_ok() {
        let _ = std::fs::rename(&tmp, cache_path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn load_disk_cache(cache_path: &FilePath) -> BTreeMap<PathBuf, FontFile> {
    let mut out = BTreeMap::new();
    let Ok(file) = File::open(cache_path) else {
        return out;
    };
    let mut r = BufReader::new(file);
    let mut magic = [0u8; 8];
    if r.read_exact(&mut magic).is_err() || &magic != DISK_CACHE_MAGIC {
        return out;
    }
    if read_u32(&mut r).ok() != Some(DISK_CACHE_VERSION) {
        return out;
    }
    let Ok(count) = read_u32(&mut r) else {
        return out;
    };
    if count > 100_000 {
        return out;
    }
    for _ in 0..count {
        let Ok(path_str) = read_str(&mut r) else {
            return BTreeMap::new();
        };
        let path = PathBuf::from(path_str);
        let Ok(len) = read_u64(&mut r) else {
            return BTreeMap::new();
        };
        let Ok(has_time) = read_u8(&mut r) else {
            return BTreeMap::new();
        };
        let modified = if has_time == 1 {
            let (Ok(secs), Ok(nanos)) = (read_u64(&mut r), read_u32(&mut r)) else {
                return BTreeMap::new();
            };
            Some(UNIX_EPOCH + Duration::new(secs, nanos))
        } else {
            None
        };
        let Ok(nfaces) = read_u32(&mut r) else {
            return BTreeMap::new();
        };
        if nfaces > 256 {
            return BTreeMap::new();
        }
        let source = Source::File(path.clone());
        let mut faces = Vec::with_capacity(nfaces as usize);
        let mut prev: Option<(u32, Arc<[u32]>)> = None;
        for _ in 0..nfaces {
            let Ok(index) = read_u32(&mut r) else {
                return BTreeMap::new();
            };
            let Ok(has_inst) = read_u8(&mut r) else {
                return BTreeMap::new();
            };
            let instance = if has_inst == 1 {
                let Ok(inst) = read_u16(&mut r) else {
                    return BTreeMap::new();
                };
                Some(inst)
            } else {
                None
            };
            let Ok(cov_mode) = read_u8(&mut r) else {
                return BTreeMap::new();
            };
            let coverage: Arc<[u32]> = match cov_mode {
                1 => {
                    let Some((prev_idx, prev_cov)) = &prev else {
                        return BTreeMap::new();
                    };
                    if *prev_idx != index {
                        return BTreeMap::new();
                    }
                    Arc::clone(prev_cov)
                }
                0 => {
                    let Ok(range_count) = read_u32(&mut r) else {
                        return BTreeMap::new();
                    };
                    if range_count > 262_144 {
                        return BTreeMap::new();
                    }
                    let mut total = 0usize;
                    let mut expanded = Vec::new();
                    for _ in 0..range_count {
                        let (Ok(start), Ok(cnt)) = (read_u32(&mut r), read_u32(&mut r)) else {
                            return BTreeMap::new();
                        };
                        let cnt_usize = cnt as usize;
                        total = total.saturating_add(cnt_usize);
                        if total > 1_200_000 || (cnt > 0 && start.checked_add(cnt - 1).is_none()) {
                            return BTreeMap::new();
                        }
                        expanded.reserve(cnt_usize);
                        for offset in 0..cnt {
                            expanded.push(start + offset);
                        }
                    }
                    Arc::from(expanded)
                }
                _ => return BTreeMap::new(),
            };
            let (Ok(name), Ok(families), Ok(fullnames), Ok(postscript_names), Ok(has_ps)) = (
                read_str(&mut r),
                read_str_list(&mut r),
                read_str_list(&mut r),
                read_str_list(&mut r),
                read_u8(&mut r),
            ) else {
                return BTreeMap::new();
            };
            let postscript = if has_ps == 1 {
                let Ok(ps) = read_str(&mut r) else {
                    return BTreeMap::new();
                };
                Some(ps)
            } else {
                None
            };
            let (
                Ok(tt_weight),
                Ok(weight),
                Ok(italic),
                Ok(bold),
                Ok(postscript_outlines),
                Ok(variable),
                Ok(score),
            ) = (
                read_i32(&mut r),
                read_f32(&mut r),
                read_u8(&mut r),
                read_u8(&mut r),
                read_u8(&mut r),
                read_u8(&mut r),
                read_u32(&mut r),
            )
            else {
                return BTreeMap::new();
            };
            let mut face = Face::new(source.clone(), index);
            face.instance = instance;
            face.coverage = coverage.clone();
            prev = Some((index, coverage));
            face.name = name;
            face.families = families;
            face.fullnames = fullnames;
            face.postscript_names = postscript_names;
            face.postscript = postscript;
            face.tt_weight = tt_weight;
            face.weight = weight;
            face.italic = italic != 0;
            face.bold = bold != 0;
            face.postscript_outlines = postscript_outlines != 0;
            face.variable = variable != 0;
            face.score = score;
            faces.push(Arc::new(face));
        }
        out.insert(path, (len, modified, faces));
    }
    out
}

#[derive(Clone)]
struct CatalogEntry {
    face: Arc<Face>,
    order: usize,
}

pub struct Catalog {
    entries: Vec<CatalogEntry>,
    /// Faces drawn so far, by their index in `entries`.
    loaded: BTreeMap<usize, Font>,
    order_to_idx: Vec<usize>,
    by_family: HashMap<String, Vec<usize>>,
    by_full_or_ps: HashMap<String, Vec<usize>>,
    pub selected: Vec<String>,
}

impl Catalog {
    /// Discovers attached fonts first and then system fonts.
    ///
    /// Attachments stay ahead of system fonts in every tie, matching libass's embedded font
    /// provider. `override_font` is still supported for the renderer's explicit font option.
    pub fn discover(attachments: &[(String, Vec<u8>)], override_font: Option<&FilePath>) -> Self {
        let shared: Vec<(String, Arc<[u8]>)> = attachments
            .iter()
            .map(|(name, data)| (name.clone(), Arc::from(data.as_slice())))
            .collect();
        Self::discover_shared(&shared, override_font)
    }

    /// Discovers attached fonts backed by shared byte slices and then system fonts.
    pub fn discover_shared(
        attachments: &[(String, Arc<[u8]>)],
        override_font: Option<&FilePath>,
    ) -> Self {
        let mut this = Self {
            entries: vec![],
            loaded: BTreeMap::new(),
            order_to_idx: vec![],
            by_family: HashMap::new(),
            by_full_or_ps: HashMap::new(),
            selected: vec![],
        };
        this.add_sources_shared(attachments, override_font);
        this.add_system_fonts();
        this.finish()
    }

    fn add_sources_shared(
        &mut self,
        attachments: &[(String, Arc<[u8]>)],
        override_font: Option<&FilePath>,
    ) {
        for (name, data) in attachments {
            self.add_owned(faces(
                data,
                &Source::Attached(data.clone()),
                Some(name),
                true,
            ));
        }
        if let Some(path) = override_font
            && let Ok(data) = std::fs::read(path)
        {
            self.add_owned(faces(&data, &Source::File(path.into()), None, true));
        }
    }

    fn add_system_fonts(&mut self) {
        #[cfg(windows)]
        let roots = windows_font_dirs();
        #[cfg(not(windows))]
        let roots = {
            let mut roots = vec![
                PathBuf::from("/usr/share/fonts"),
                PathBuf::from("/usr/local/share/fonts"),
                PathBuf::from("/run/host/fonts"),
                PathBuf::from("/run/host/user-fonts"),
            ];
            if let Some(home) = std::env::var_os("HOME") {
                roots.push(PathBuf::from(&home).join(".local/share/fonts"));
                roots.push(PathBuf::from(home).join(".fonts"));
            }
            if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
                roots.push(PathBuf::from(data).join("fonts"));
            }
            if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS") {
                for dir in std::env::split_paths(&dirs) {
                    if !dir.as_os_str().is_empty() {
                        roots.push(dir.join("fonts"));
                    }
                }
            }
            roots
        };
        let mut files = BTreeSet::new();
        let mut visited_dirs = BTreeSet::new();
        for root in &roots {
            discover(root, &mut files, &mut visited_dirs);
        }
        // Fonts installed outside the Fonts directory (per-user or custom locations) are listed
        // in the Windows Registry; read them directly via advapi32 UTF-16 APIs.
        #[cfg(windows)]
        if let Some(fonts) = roots.first() {
            for path in windows_registry_fonts(fonts) {
                files.insert(path);
            }
        }
        self.add_files(files);
    }

    fn add_files(&mut self, files: BTreeSet<PathBuf>) {
        let cache_path = font_catalog_cache_path();
        self.add_files_with_cache(files, cache_path.as_deref(), true);
    }

    fn add_files_with_cache(
        &mut self,
        files: BTreeSet<PathBuf>,
        cache_path: Option<&FilePath>,
        use_global: bool,
    ) {
        let mut local_store = FontStore {
            loaded_disk: false,
            files: BTreeMap::new(),
        };
        let mut global_guard = use_global.then(|| FILES.lock().unwrap_or_else(|e| e.into_inner()));
        let store = match global_guard.as_deref_mut() {
            Some(s) => s,
            None => &mut local_store,
        };
        let mut dirty = false;
        if !store.loaded_disk {
            if let Some(path) = cache_path {
                let disk = load_disk_cache(path);
                for (k, v) in disk {
                    store.files.entry(k).or_insert(v);
                }
            }
            store.loaded_disk = true;
        }
        let before_len = store.files.len();
        store.files.retain(|path, _| files.contains(path));
        if store.files.len() != before_len {
            dirty = true;
        }
        let mut ordered_paths = Vec::with_capacity(files.len());
        let mut misses: Vec<(PathBuf, u64, Option<SystemTime>)> = Vec::new();
        for path in files {
            let Ok(meta) = std::fs::metadata(&path) else {
                if store.files.remove(&path).is_some() {
                    dirty = true;
                }
                continue;
            };
            let (len, modified) = (meta.len(), meta.modified().ok());
            if len > 64 * 1024 * 1024 {
                continue;
            }
            if !store
                .files
                .get(&path)
                .is_some_and(|f| (f.0, f.1) == (len, modified))
            {
                misses.push((path.clone(), len, modified));
            }
            ordered_paths.push(path);
        }
        if !misses.is_empty() {
            let parsed: Vec<Option<Vec<Arc<Face>>>> = if misses.len() >= 8 {
                let threads = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
                    .clamp(1, 4)
                    .min(misses.len());
                let next = AtomicUsize::new(0);
                let out: Vec<Mutex<Option<Vec<Arc<Face>>>>> =
                    (0..misses.len()).map(|_| Mutex::new(None)).collect();
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= misses.len() {
                                    break;
                                }
                                let (ref path, len, _) = misses[idx];
                                if let Some(parsed_faces) = file_faces(path, len) {
                                    let shared: Vec<Arc<Face>> =
                                        parsed_faces.into_iter().map(Arc::new).collect();
                                    *out[idx].lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some(shared);
                                }
                            }
                        });
                    }
                });
                out.into_iter()
                    .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
                    .collect()
            } else {
                misses
                    .iter()
                    .map(|(path, len, _)| {
                        file_faces(path, *len).map(|v| v.into_iter().map(Arc::new).collect())
                    })
                    .collect()
            };
            for ((path, len, modified), faces_opt) in misses.into_iter().zip(parsed) {
                if let Some(shared) = faces_opt {
                    store.files.insert(path, (len, modified, shared));
                    dirty = true;
                } else if store.files.remove(&path).is_some() {
                    dirty = true;
                }
            }
        }
        if dirty && let Some(path) = cache_path {
            save_disk_cache(path, &store.files);
        }
        for path in ordered_paths {
            if let Some((_, _, shared)) = store.files.get(&path) {
                self.add_shared(shared);
            }
        }
    }

    fn add_owned(&mut self, faces: Vec<Face>) {
        for face in faces {
            let order = self.entries.len();
            self.entries.push(CatalogEntry {
                face: Arc::new(face),
                order,
            });
        }
    }

    fn add_shared(&mut self, faces: &[Arc<Face>]) {
        for face in faces {
            let order = self.entries.len();
            self.entries.push(CatalogEntry {
                face: face.clone(),
                order,
            });
        }
    }

    fn finish(mut self) -> Self {
        self.entries.sort_by_key(|e| e.face.score);
        self.build_indices();
        eprintln!("rpv: {} font faces discovered by cmap", self.entries.len());
        self
    }

    fn build_indices(&mut self) {
        let max_order = self.entries.iter().map(|e| e.order).max().unwrap_or(0);
        self.order_to_idx = vec![0; max_order.saturating_add(1)];
        self.by_family.clear();
        self.by_full_or_ps.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.order < self.order_to_idx.len() {
                self.order_to_idx[entry.order] = idx;
            }
            for fam in &entry.face.families {
                let key = fam.to_ascii_lowercase();
                let list = self.by_family.entry(key).or_default();
                if list.last().copied() != Some(idx) {
                    list.push(idx);
                }
            }
            for name in entry
                .face
                .fullnames
                .iter()
                .chain(entry.face.postscript_names.iter())
            {
                let key = name.to_ascii_lowercase();
                let list = self.by_full_or_ps.entry(key).or_default();
                if list.last().copied() != Some(idx) {
                    list.push(idx);
                }
            }
        }
    }

    /// The families a subtitle look can ask for, once each: the attached fonts first, in
    /// their order, then the system's in alphabetical order.
    pub fn families(&self) -> Vec<String> {
        let first = |attached: bool| {
            self.entries
                .iter()
                .filter(move |e| matches!(e.face.source, Source::Attached(_)) == attached)
                .filter_map(|e| e.face.families.first().cloned())
        };
        let mut system: Vec<String> = first(false).collect();
        system.sort_by_key(|name| name.to_lowercase());
        let mut out: Vec<String> = Vec::new();
        for name in first(true).chain(system) {
            if !out.iter().any(|known| names_equal(known, &name)) {
                out.push(name);
            }
        }
        out
    }

    /// Whether a family, full name or PostScript name matches any discovered face.
    pub fn has_family(&self, family: &str) -> bool {
        let family = family.strip_prefix('@').unwrap_or(family);
        let key = family.to_ascii_lowercase();
        if self.by_family.contains_key(&key) {
            return true;
        }
        self.by_full_or_ps.get(&key).is_some_and(|indices| {
            indices
                .iter()
                .any(|&idx| self.entries[idx].face.matches_full_or_postscript(family))
        })
    }

    /// Font bytes behind a selected face, for shaping and outline extraction.
    ///
    /// Attached faces are identified by their attachment name and face index; system faces by
    /// their path and index. The returned bytes are shared with the catalog, not copied.
    pub fn face_data(&self, face: &FaceRef) -> Option<Arc<[u8]>> {
        let idx = *self.order_to_idx.get(face.order as usize)?;
        let entry = self.entries.get(idx)?;
        if entry.order as u32 != face.order {
            return None;
        }
        match &entry.face.source {
            Source::File(path) => shared_font_file(path).ok(),
            Source::Attached(data) => Some(data.clone()),
        }
    }

    fn font_for(&self, c: char) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.face.coverage.binary_search(&(c as u32)).is_ok())
    }

    /// Chooses a face for an ASS font request, following libass 0.17's `ass_fontselect.c`.
    ///
    /// `family` is matched against every family, full and PostScript name of every face, ignoring
    /// ASCII case; a leading `@` (ASS vertical layout) is accepted and ignored for the face
    /// choice. `bold_weight` is the resolved `\b` value: `1` means 700, `0` means 400, and values
    /// of 100 or more are used verbatim. `ch` is the character that must be covered by the chosen
    /// face; pass `'\0'` when no glyph requirement applies.
    ///
    /// Fonts supplied as attachments/embedded files are tried before system fonts and win ties.
    /// If no matching family covers `ch`, the best face that covers it is used as fallback.
    /// Returns `None` when no discovered face covers `ch`.
    pub fn select(
        &self,
        family: &str,
        bold_weight: u16,
        italic: bool,
        ch: char,
    ) -> Option<FaceRef> {
        let family = family.strip_prefix('@').unwrap_or(family);
        let requested_weight = match bold_weight {
            0 => 400,
            1 => 700,
            weight if weight >= 100 => weight as i32,
            // libass resets other small values to the style weight; without a style here the
            // regular weight is the only safe choice.
            _ => 400,
        };
        let mut best: Option<(u32, usize)> = None;

        if !family.is_empty() {
            // fontconfig returns the requested name followed by its substitutions; libass tries
            // them in that order and stops at the first name that matches a face with the glyph.
            for candidate in family_candidates(family) {
                let cand_lower = candidate.to_ascii_lowercase();
                let mut candidate_best: Option<(u32, usize)> = None;
                if let Some(indices) = self.by_family.get(&cand_lower) {
                    for &idx in indices {
                        let entry = &self.entries[idx];
                        if !entry.face.has_glyph(ch) {
                            continue;
                        }
                        let score = entry.face.similarity(requested_weight, italic);
                        if candidate_best.is_none_or(|(best_score, best_order)| {
                            (score, entry.order) < (best_score, best_order)
                        }) {
                            candidate_best = Some((score, entry.order));
                        }
                    }
                }
                if let Some(indices) = self.by_full_or_ps.get(&cand_lower) {
                    for &idx in indices {
                        let entry = &self.entries[idx];
                        if entry.face.matches_family(candidate)
                            || !entry.face.matches_full_or_postscript(candidate)
                            || !entry.face.has_glyph(ch)
                        {
                            continue;
                        }
                        let score = 0u32;
                        if candidate_best.is_none_or(|(best_score, best_order)| {
                            (score, entry.order) < (best_score, best_order)
                        }) {
                            candidate_best = Some((score, entry.order));
                        }
                    }
                }
                if candidate_best.is_some() {
                    best = candidate_best;
                    break;
                }
            }
        }

        // libass asks fontconfig for a fallback family that covers the glyph. Rank every covering
        // face by attribute similarity, family preference score (attachments first, then Noto/Inter/
        // Arial/Sans before arbitrary fonts), script-region preference for CJK/Hangul, and finally
        // insertion order.
        if best.is_none() {
            let mut fallback_best: Option<(u32, u32, u8, usize)> = None;
            for entry in &self.entries {
                if !entry.face.has_glyph(ch) {
                    continue;
                }
                let key = (
                    entry.face.similarity(requested_weight, italic),
                    entry.face.score,
                    script_region_rank(&entry.face, ch),
                    entry.order,
                );
                if fallback_best.is_none_or(|best_key| key < best_key) {
                    fallback_best = Some(key);
                }
            }
            best = fallback_best.map(|(sim, _, _, order)| (sim, order));
        }

        let (_, order) = best?;
        let idx = *self.order_to_idx.get(order)?;
        let entry = self.entries.get(idx)?;
        (entry.order == order).then(|| entry.face.face_ref(entry.order))
    }

    pub fn pack(
        &mut self,
        text: &str,
        size: f32,
        width: u32,
        baseline: i32,
    ) -> Result<(Vec<u32>, u32)> {
        let mut quads = Vec::new();
        let mut used = BTreeSet::new();
        let mut maximum_width = 0;
        let lines: Vec<_> = text.lines().collect();
        for (row, line) in lines.iter().enumerate() {
            let mut runs: Vec<(usize, String)> = Vec::new();
            for c in line.chars() {
                let face = if c.is_whitespace() {
                    runs.last().map(|r| r.0).or_else(|| self.font_for(' '))
                } else {
                    self.font_for(c)
                }
                .ok_or_else(|| format!("no font for U+{:04X}", c as u32))?;
                if let Some(last) = runs.last_mut().filter(|r| r.0 == face) {
                    last.1.push(c);
                } else {
                    runs.push((face, c.to_string()));
                }
            }
            let mut line_quads = Vec::new();
            let mut x = 0;
            for (index, run) in runs {
                let face = &self.entries[index].face;
                if !self.loaded.contains_key(&index) {
                    let data = match &face.source {
                        Source::File(path) => shared_font_file(path).map_err(|e| e.to_string())?,
                        Source::Attached(data) => data.clone(),
                    };
                    let mut font = Font::new_face(data, face.index)?;
                    if face.variable {
                        font.set_weight(650.0);
                    }
                    let description = format!(
                        "{} · face {} · weight {}",
                        face.name, face.index, face.tt_weight
                    );
                    eprintln!("rpv: subtitle: {description}");
                    self.selected.push(description);
                    self.loaded.insert(index, font);
                }
                let layout = self.loaded.get_mut(&index).unwrap().layout(&run, size)?;
                let y = baseline - (size * 1.4 * (lines.len() - 1 - row) as f32).ceil() as i32;
                for mut q in layout.quads {
                    q.x += x;
                    q.y += y;
                    line_quads.push((index, q));
                }
                x += layout.width as i32;
                used.insert(index);
            }
            maximum_width = maximum_width.max(x);
            for (index, mut q) in line_quads {
                q.x += (width as i32 - x) / 2;
                quads.push((index, q));
            }
        }
        let mut offsets = BTreeMap::new();
        let mut height = 0;
        for &index in &used {
            offsets.insert(index, height);
            height += self.loaded[&index].atlas.height;
        }
        if height > 4096 {
            return Err("combined glyph atlas exceeds 4096 rows".into());
        }
        let mut atlas = Atlas {
            width: 1024,
            height,
            alpha: vec![],
            x: 0,
            y: 0,
            row_height: 0,
        };
        for &index in &used {
            atlas
                .alpha
                .extend_from_slice(&self.loaded[&index].atlas.alpha);
        }
        let quads: Vec<_> = quads
            .into_iter()
            .map(|(index, mut q)| {
                q.atlas_y += offsets[&index];
                q
            })
            .collect();
        Ok((atlas.pack(&quads), maximum_width.max(0) as u32))
    }
}

/// The faces of a whole font file.
fn faces(
    data: &[u8],
    source: &Source,
    attached_name: Option<&String>,
    priority: bool,
) -> Vec<Face> {
    let mut out = Vec::new();
    for index in 0..64 {
        let Ok(font) = FontRef::from_index(data, index) else {
            break;
        };
        face(&font, index, source, attached_name, priority, &mut out);
    }
    out
}

/// The faces of a system font file, from the tables that name and cover them where the file can
/// be read that way: the outlines are most of a font, and nothing is drawn here.
fn file_faces(path: &FilePath, len: u64) -> Option<Vec<Face>> {
    let source = Source::File(path.into());
    if let Some(sfnts) = File::open(path).ok().and_then(|mut f| tables(&mut f, len)) {
        let mut out = Vec::new();
        for (index, sfnt) in sfnts.iter().enumerate() {
            let Ok(font) = FontRef::new(sfnt) else {
                break;
            };
            face(&font, index as u32, &source, None, false, &mut out);
        }
        return Some(out);
    }
    let data = std::fs::read(path).ok()?;
    Some(faces(&data, &source, None, false))
}

/// One small `sfnt` per face of `file`, with only the tables [`face`] reads. `None` is a file
/// this does not recognise: an unknown container, a table directory out of order or cut short,
/// or tables that together are larger than the file.
fn tables(file: &mut File, len: u64) -> Option<Vec<Vec<u8>>> {
    /// Read whole; `CFF ` and `CFF2` only have to be there.
    const READ: [&[u8; 4]; 10] = [
        b"MAXP", b"OS/2", b"avar", b"cmap", b"dmap", b"fvar", b"head", b"maxp", b"name", b"post",
    ];
    fn at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut out = vec![0; len];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut out).ok()?;
        Some(out)
    }
    let u16_at = |b: &[u8], i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let head = at(file, 0, 12)?;
    let offsets = if &head[..4] == b"ttcf" {
        let count = u32_at(&head, 8).min(64) as usize;
        let list = at(file, 12, count * 4)?;
        (0..count).map(|i| u32_at(&list, i * 4)).collect()
    } else {
        vec![0]
    };
    let mut out = Vec::with_capacity(offsets.len());
    let mut held = 0;
    for offset in offsets {
        let header = at(file, offset.into(), 12)?;
        if !matches!(&header[..4], b"\0\x01\0\0" | b"OTTO" | b"true") {
            return None;
        }
        let records = at(
            file,
            u64::from(offset) + 12,
            usize::from(u16_at(&header, 4)) * 16,
        )?;
        let mut kept = Vec::new();
        let mut last: Option<&[u8]> = None;
        for record in records.as_chunks::<16>().0 {
            let tag = &record[..4];
            if last.is_some_and(|last| last >= tag) {
                return None;
            }
            last = Some(tag);
            let (start, size) = (u32_at(record, 8), u32_at(record, 12));
            let outlines = matches!(tag, b"CFF " | b"CFF2");
            if start == 0
                || u64::from(start) + u64::from(size) > len
                || !(outlines || READ.iter().any(|t| t.as_slice() == tag))
            {
                continue;
            }
            let size = if outlines { 0 } else { size };
            held += u64::from(size);
            if held > len {
                return None;
            }
            kept.push((record, start, size));
        }
        let mut sfnt = header[..4].to_vec();
        sfnt.extend((kept.len() as u16).to_be_bytes());
        sfnt.extend(&header[6..12]);
        let mut place = 12 + kept.len() * 16;
        for &(record, _, size) in &kept {
            sfnt.extend(&record[..8]);
            sfnt.extend((place as u32).to_be_bytes());
            sfnt.extend(size.to_be_bytes());
            place += size as usize;
        }
        for (_, start, size) in kept {
            sfnt.extend(at(file, start.into(), size as usize)?);
        }
        out.push(sfnt);
    }
    Some(out)
}

/// One face and its weight instances, not yet placed in a catalog.
fn face(
    font: &FontRef,
    index: u32,
    source: &Source,
    attached_name: Option<&String>,
    priority: bool,
    out: &mut Vec<Face>,
) {
    let mut families = localized_names(font, StringId::FAMILY_NAME);
    for typo in localized_names(font, StringId::TYPOGRAPHIC_FAMILY_NAME) {
        if !families.iter().any(|seen| names_equal(seen, &typo)) {
            families.push(typo);
        }
    }
    let fullnames = localized_names(font, StringId::FULL_NAME);
    let postscript_names = localized_names(font, StringId::POSTSCRIPT_NAME);
    let family = families
        .first()
        .cloned()
        .or_else(|| attached_name.cloned())
        .unwrap_or_else(|| "Unnamed font".into());
    if families.is_empty() {
        families.push(family.clone());
    }
    let name = fullnames
        .first()
        .cloned()
        .or_else(|| families.first().cloned())
        .or_else(|| attached_name.cloned())
        .unwrap_or_else(|| "Unnamed font".into());
    let postscript = postscript_names
        .iter()
        .find(|s| s.is_ascii())
        .cloned()
        .or_else(|| postscript_names.first().cloned());
    let mut coverage: Vec<_> = font
        .charmap()
        .mappings()
        .filter(|(_, id)| id.to_u32() != 0)
        .map(|(cp, _)| cp)
        .collect();
    coverage.sort_unstable();
    coverage.dedup();
    let (tt_weight, italic, bold) = os2_metrics(font);
    let variable = font.axes().iter().any(|a| a.tag() == "wght");
    // Keep the existing raster fallback ordering: variable fonts are ranked as if they
    // were at a comfortable subtitle weight.
    let weight = if variable { 650.0 } else { tt_weight as f32 };
    let lower = name.to_lowercase();
    let family_group = if lower.contains("noto sans") && !lower.contains("mono") {
        0
    } else if lower.contains("inter") {
        1
    } else if lower.contains("arial") {
        2
    } else if lower.contains("sans") {
        3
    } else {
        4
    };
    let style = if italic { 500 } else { 0 };
    let score = if priority {
        0
    } else {
        10000 + family_group * 1000 + style + (weight - 650.0).abs() as u32
    };
    let mut face = Face::new(source.clone(), index);
    face.coverage = coverage.into();
    face.name = name;
    face.families = families;
    face.fullnames = fullnames;
    face.postscript_names = postscript_names;
    face.postscript = postscript;
    face.tt_weight = tt_weight;
    face.weight = weight;
    face.italic = italic;
    face.bold = bold;
    face.postscript_outlines = postscript_outlines(font);
    face.variable = variable;
    face.score = score;
    face.attachment_name = attached_name.cloned();
    let instances = if variable {
        weight_instances(font, &face)
    } else {
        vec![]
    };
    out.push(face);
    out.extend(instances);
}

fn names_equal(a: &str, b: &str) -> bool {
    a == b || a.eq_ignore_ascii_case(b)
}

fn script_region_rank(face: &Face, ch: char) -> u8 {
    let cp = ch as u32;
    let is_hangul = matches!(cp, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF);
    let is_cjk = matches!(
        cp,
        0x3000..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FA1F
    );
    if !is_hangul && !is_cjk {
        return 0;
    }
    let lower = face.name.to_ascii_lowercase();
    let has_any = |needles: &[&str]| {
        needles.iter().any(|n| {
            lower.contains(n)
                || face
                    .families
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(n))
        })
    };
    if is_hangul {
        if has_any(&[" kr", "korean", "malgun", "nanum", "batang", "gulim"]) {
            0
        } else {
            1
        }
    } else if has_any(&[
        " jp",
        "japanese",
        "hiragino",
        "yu gothic",
        "meiryo",
        "ms gothic",
        "ms mincho",
        "ipa",
    ]) {
        0
    } else if has_any(&[
        " sc", " tc", " hk", "cjk", "han ", "yahei", "simhei", "simsun",
    ]) {
        1
    } else if has_any(&[" kr", "korean", "malgun"]) {
        2
    } else {
        3
    }
}

/// All localized values of one `name` table ID, preserving table order and dropping duplicates.
fn localized_names(font: &FontRef, id: StringId) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in font.localized_strings(id) {
        let name = name.to_string();
        if !name.is_empty() && !names.iter().any(|seen| names_equal(seen, &name)) {
            names.push(name);
        }
    }
    names
}

/// Reads OS/2 weight and style bits exactly as libass's `ass_face_get_weight` and
/// `ass_face_get_style_flags`, falling back to `head.macStyle` and then to skrifa's attributes.
fn os2_metrics(font: &FontRef) -> (i32, bool, bool) {
    if let Some(data) = font.table_data(Tag::new(b"OS/2")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 64 {
            let class = u16::from_be_bytes([bytes[4], bytes[5]]) as i32;
            let selection = u16::from_be_bytes([bytes[62], bytes[63]]);
            let bold = selection & (1 << 5) != 0;
            let weight = match class {
                0 => 300 * i32::from(bold) + 400,
                1 => 100,
                2 => 200,
                3 => 300,
                4 => 350,
                5 => 400,
                6 => 600,
                7 => 700,
                8 => 800,
                9 => 900,
                class => class,
            };
            return (weight, selection & 1 != 0, bold);
        }
    }
    if let Some(data) = font.table_data(Tag::new(b"head")) {
        let bytes = data.as_bytes();
        if bytes.len() >= 46 {
            let style = u16::from_be_bytes([bytes[44], bytes[45]]);
            let bold = style & 1 != 0;
            return (if bold { 700 } else { 400 }, style & 2 != 0, bold);
        }
    }
    let attributes = font.attributes();
    let weight = attributes.weight.value() as i32;
    (weight, attributes.style != Style::Normal, weight >= 700)
}

fn postscript_outlines(font: &FontRef) -> bool {
    font.table_data(Tag::new(b"CFF ")).is_some() || font.table_data(Tag::new(b"CFF2")).is_some()
}

fn is_font_file(path: &FilePath) -> bool {
    path.extension().is_some_and(|e| {
        ["ttf", "otf", "ttc", "otc"].contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

/// Standard Windows font roots: the machine Fonts directory and the per-user one.
#[cfg(windows)]
fn windows_font_dirs() -> Vec<PathBuf> {
    let windir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut roots = vec![windir.join("Fonts")];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
    } else if let Some(profile) = std::env::var_os("USERPROFILE") {
        roots.push(PathBuf::from(profile).join(r"AppData\Local\Microsoft\Windows\Fonts"));
    }
    roots
}

#[cfg(any(windows, test))]
fn decode_utf16_reg_string(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    let s = String::from_utf16_lossy(&units);
    let trimmed = s.trim().trim_matches('"');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod windows_registry_tests {
    #[test]
    fn utf16_registry_value_decodes_unicode_and_spaces_intact() {
        let wide: Vec<u8> = "C:\\Fonts\\日本語    Font.ttf\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            super::decode_utf16_reg_string(&wide).as_deref(),
            Some("C:\\Fonts\\日本語    Font.ttf")
        );
    }
}

/// Reads the machine and per-user font registry keys directly through `advapi32.dll` UTF-16 APIs.
#[cfg(windows)]
fn windows_registry_fonts(fonts: &FilePath) -> Vec<PathBuf> {
    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = -2147483647; // 0x80000001
    const HKEY_LOCAL_MACHINE: Hkey = -2147483646; // 0x80000002
    const KEY_READ: u32 = 0x0002_0019;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_NO_MORE_ITEMS: u32 = 259;
    const ERROR_MORE_DATA: u32 = 234;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            options: u32,
            sam_desired: u32,
            result: *mut Hkey,
        ) -> u32;
        fn RegEnumValueW(
            hkey: Hkey,
            index: u32,
            value_name: *mut u16,
            value_name_len: *mut u32,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> u32;
        fn RegCloseKey(hkey: Hkey) -> u32;
    }

    struct RegKey(Hkey);
    impl Drop for RegKey {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `self.0` was successfully opened by `RegOpenKeyExW`.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts\0"
        .encode_utf16()
        .collect();
    let mut found = vec![];
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let mut handle: Hkey = 0;
        // SAFETY: `subkey` is NUL-terminated UTF-16 and `handle` is valid out-storage.
        let opened = unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ, &mut handle) };
        if opened != ERROR_SUCCESS || handle == 0 {
            continue;
        }
        let key = RegKey(handle);
        let mut name_buf = vec![0u16; 512];
        let mut data_buf = vec![0u8; 2048];
        let mut index = 0u32;
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut ty = 0u32;
            // SAFETY: buffers are valid for `name_len` u16s and `data_len` bytes respectively.
            let status = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    &mut ty,
                    data_buf.as_mut_ptr(),
                    &mut data_len,
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status == ERROR_MORE_DATA {
                let mut grew = false;
                if (data_len as usize) > data_buf.len() && data_buf.len() < 65536 {
                    data_buf.resize((data_len as usize).min(65536), 0);
                    grew = true;
                } else if name_buf.len() < 16384 {
                    name_buf.resize((name_buf.len() * 2).min(16384), 0);
                    grew = true;
                }
                if !grew {
                    index += 1;
                }
                continue;
            }
            if status != ERROR_SUCCESS {
                break;
            }
            index += 1;
            if !matches!(ty, REG_SZ | REG_EXPAND_SZ) {
                continue;
            }
            let Some(value) =
                decode_utf16_reg_string(&data_buf[..(data_len as usize).min(data_buf.len())])
            else {
                continue;
            };
            let path = if ty == REG_EXPAND_SZ {
                expand_windows_env(&value)
            } else {
                PathBuf::from(&value)
            };
            let path = if path.is_absolute() {
                path
            } else {
                fonts.join(path)
            };
            if is_font_file(&path) {
                found.push(path);
            }
        }
    }
    found
}

#[cfg(windows)]
fn expand_windows_env(value: &str) -> PathBuf {
    let mut out = String::new();
    let mut rest = value;
    loop {
        let Some(start) = rest.find('%') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let Some(offset) = rest[start + 1..].find('%') else {
            out.push_str(&rest[start..]);
            break;
        };
        let end = start + 1 + offset;
        match std::env::var(&rest[start + 1..end]) {
            Ok(expanded) => out.push_str(&expanded),
            Err(_) => out.push_str(&rest[start..=end]),
        }
        rest = &rest[end + 1..];
    }
    PathBuf::from(out)
}

fn discover(path: &FilePath, files: &mut BTreeSet<PathBuf>, visited: &mut BTreeSet<PathBuf>) {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return;
    };
    if !visited.insert(canonical) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Ok(meta) = std::fs::metadata(&entry_path) else {
            continue;
        };
        if meta.is_dir() {
            discover(&entry_path, files, visited);
        } else if meta.is_file() && is_font_file(&entry_path) {
            files.insert(entry_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn load(path: &str) -> (String, Vec<u8>) {
        (
            Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            std::fs::read(path).unwrap(),
        )
    }

    fn fonts(paths: &[&str]) -> Vec<(String, Vec<u8>)> {
        paths.iter().map(|path| load(path)).collect()
    }

    fn attachment_catalog(paths: &[&str]) -> Catalog {
        let mut catalog = Catalog {
            entries: vec![],
            loaded: BTreeMap::new(),
            order_to_idx: vec![],
            by_family: HashMap::new(),
            by_full_or_ps: HashMap::new(),
            selected: vec![],
        };
        let shared: Vec<(String, Arc<[u8]>)> = fonts(paths)
            .into_iter()
            .map(|(n, d)| (n, Arc::from(d)))
            .collect();
        catalog.add_sources_shared(&shared, None);
        catalog.finish()
    }

    const ARIAL: &str = "/usr/share/fonts/msttcore/arial.ttf";
    const ARIAL_BOLD: &str = "/usr/share/fonts/msttcore/arialbd.ttf";
    const ARIAL_ITALIC: &str = "/usr/share/fonts/msttcore/ariali.ttf";
    const ARIAL_BOLD_ITALIC: &str = "/usr/share/fonts/msttcore/arialbi.ttf";
    const CJK: &str = "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc";

    fn has_arial() -> bool {
        [ARIAL, ARIAL_BOLD, ARIAL_ITALIC, ARIAL_BOLD_ITALIC]
            .iter()
            .all(|path| Path::new(path).exists())
    }

    #[test]
    fn system_discovery_falls_back_by_cmap_for_japanese_and_arabic() {
        if !has_arial() || !Path::new(CJK).exists() {
            eprintln!("skipping: Arial or Noto Sans CJK not installed");
            return;
        }
        let mut catalog = Catalog::discover(&[], None);
        let (packed, width) = catalog.pack("字幕 مرحبا", 48.0, 1200, 80).unwrap();
        assert!(width > 100);
        assert!(packed[1] > 3);
        assert!(catalog.selected.len() >= 2, "{:?}", catalog.selected);
    }

    #[test]
    fn family_full_name_and_postscript_name_all_match_ignoring_case() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL, ARIAL_BOLD]);
        for name in ["Arial", "arial", "ARIAL"] {
            let face = catalog.select(name, 400, false, 'A').unwrap();
            assert_eq!(face.full_name, "Arial");
            assert_eq!(face.index, 0);
        }
        let by_full = catalog.select("Arial Bold", 400, false, 'A').unwrap();
        assert_eq!(by_full.full_name, "Arial Bold");
        let by_postscript = catalog.select("ArialMT", 400, false, 'A').unwrap();
        assert_eq!(by_postscript.full_name, "Arial");
    }

    #[test]
    fn bold_weight_one_means_700_and_exact_weights_are_kept() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL, ARIAL_BOLD]);
        assert_eq!(
            catalog.select("Arial", 1, false, 'A').unwrap().full_name,
            "Arial Bold"
        );
        assert_eq!(
            catalog.select("Arial", 700, false, 'A').unwrap().full_name,
            "Arial Bold"
        );
        assert_eq!(
            catalog.select("Arial", 400, false, 'A').unwrap().full_name,
            "Arial"
        );
        // Neither face is 500; the closer regular face wins.
        assert_eq!(
            catalog.select("Arial", 500, false, 'A').unwrap().full_name,
            "Arial"
        );
        // Values 2..99 are invalid in libass and fall back to the style weight.
        assert_eq!(
            catalog.select("Arial", 2, false, 'A').unwrap().full_name,
            "Arial"
        );
    }

    #[test]
    fn italic_requests_italic_faces_and_upright_requests_avoid_them() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL, ARIAL_ITALIC, ARIAL_BOLD_ITALIC]);
        assert_eq!(
            catalog.select("Arial", 400, true, 'A').unwrap().full_name,
            "Arial Italic"
        );
        assert_eq!(
            catalog.select("Arial", 700, true, 'A').unwrap().full_name,
            "Arial Bold Italic"
        );
        assert_eq!(
            catalog.select("Arial", 400, false, 'A').unwrap().full_name,
            "Arial"
        );
    }

    #[test]
    fn leading_at_sign_is_vertical_and_ignored_for_face_choice() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL, ARIAL_BOLD]);
        let plain = catalog.select("Arial", 400, false, 'A').unwrap();
        let vertical = catalog.select("@Arial", 400, false, 'A').unwrap();
        assert_eq!(plain, vertical);
    }

    #[test]
    fn attached_faces_win_ties_against_identical_system_faces() {
        if !has_arial() || !Path::new(CJK).exists() {
            eprintln!("skipping: test fonts not installed");
            return;
        }
        let catalog = Catalog::discover(&fonts(&[CJK]), None);
        let face = catalog
            .select("Noto Sans CJK JP", 400, false, 'あ')
            .unwrap();
        assert!(
            face.attachment.is_some(),
            "the attached copy must win: {face:?}"
        );
        assert_eq!(face.path, None);

        let system = catalog
            .select("Arial", 400, false, 'A')
            .expect("system Arial remains available");
        assert!(system.attachment.is_none());
        assert!(system.path.is_some());
    }

    #[test]
    fn fallback_by_cmap_picks_a_face_that_covers_the_character() {
        if !has_arial() || !Path::new(CJK).exists() {
            eprintln!("skipping: test fonts not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL, CJK]);
        let face = catalog.select("Arial", 400, false, 'あ').unwrap();
        assert!(face.full_name.contains("Noto Sans CJK"), "{face:?}");
        assert!(face.index < 10);
        assert_eq!(catalog.select("Arial", 400, false, '\u{10FFFF}'), None);
    }

    #[test]
    fn collection_faces_are_selected_by_their_index() {
        let cambria = "/usr/share/fonts/msttcore/cambria.ttc";
        if !Path::new(cambria).exists() {
            eprintln!("skipping: Cambria collection not installed");
            return;
        }
        let catalog = attachment_catalog(&[cambria]);
        let regular = catalog.select("Cambria", 400, false, 'A').unwrap();
        assert_eq!((regular.index, regular.full_name.as_str()), (0, "Cambria"));
        let math = catalog.select("Cambria Math", 400, false, 'A').unwrap();
        assert_eq!((math.index, math.full_name.as_str()), (1, "Cambria Math"));
    }

    #[test]
    fn variable_cjk_face_is_still_found_by_family_and_reports_its_face() {
        if !Path::new(CJK).exists() {
            eprintln!("skipping: Noto CJK not installed");
            return;
        }
        let catalog = attachment_catalog(&[CJK]);
        let face = catalog
            .select("Noto Sans CJK JP", 400, false, 'あ')
            .unwrap();
        assert_eq!(face.index, 0, "{face:?}");
        assert_eq!(face.family, "Noto Sans CJK JP");
    }

    #[test]
    fn bold_from_a_variable_font_picks_its_bold_named_instance() {
        let noto = "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf";
        if !Path::new(noto).exists() {
            eprintln!("skipping: variable Noto Sans not installed");
            return;
        }
        let catalog = attachment_catalog(&[noto]);
        let regular = catalog.select("Noto Sans", 0, false, 'A').unwrap();
        assert_eq!(regular.instance, None, "{regular:?}");
        let bold = catalog.select("Noto Sans", 1, false, 'A').unwrap();
        assert!(bold.instance.is_some() && bold.bold, "{bold:?}");
        assert_eq!(
            (bold.weight, bold.full_name.as_str()),
            (700, "Noto Sans Bold")
        );
        assert_eq!(catalog.families(), ["Noto Sans"]);
    }

    #[test]
    fn missing_family_falls_back_to_coverage_and_never_invents_a_face() {
        if !Path::new(CJK).exists() {
            eprintln!("skipping: Noto CJK not installed");
            return;
        }
        let catalog = attachment_catalog(&[CJK]);
        let face = catalog
            .select("Family That Does Not Exist", 400, false, 'あ')
            .unwrap();
        assert!(face.full_name.contains("Noto Sans CJK"), "{face:?}");
        assert_eq!(
            catalog.select("Family That Does Not Exist", 400, false, '\u{10FFFF}'),
            None
        );
    }

    #[test]
    fn fontconfig_aliases_resolve_to_the_same_face_as_their_targets() {
        let catalog = Catalog::discover(&[], None);
        // The first target of every fixed alias; the rest of each list is portable fallback.
        for (alias, target) in [
            ("Courier", "Nimbus Mono PS"),
            ("Courier New", "Courier New"),
            ("Helvetica", "Nimbus Sans"),
            ("Arial", "Arial"),
            ("Times", "Nimbus Roman"),
            ("Times New Roman", "Times New Roman"),
            ("sans-serif", "Inter"),
            ("serif", "Noto Serif"),
            ("monospace", "JetBrainsMono NFM"),
        ] {
            let Some(expected) = catalog
                .select(target, 400, false, 'A')
                .filter(|face| face.family.eq_ignore_ascii_case(target))
            else {
                eprintln!("skipping alias {alias}: target family {target} not installed");
                continue;
            };
            assert_eq!(
                catalog.select(alias, 400, false, 'A'),
                Some(expected),
                "alias {alias} should resolve to {target}"
            );
        }
    }

    #[test]
    fn requested_family_is_tried_before_its_alias() {
        // A face named `Arial` exists, so the Arial alias list must not jump to Liberation Sans.
        if !has_arial() {
            eprintln!("skipping: Arial not installed");
            return;
        }
        let catalog = Catalog::discover(&[], None);
        let Some(face) = catalog.select("Arial", 400, false, 'A') else {
            eprintln!("skipping: Arial not installed");
            return;
        };
        assert_eq!(face.family, "Arial", "{face:?}");
    }

    #[test]
    fn zero_char_means_no_glyph_requirement() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = attachment_catalog(&[ARIAL]);
        assert!(catalog.select("Arial", 400, false, '\0').is_some());
        assert_eq!(catalog.select("Arial", 400, false, '\u{10FFFF}'), None);
    }

    /// Every font installed here reads the same from its tables alone as from the whole file,
    /// cut short or not.
    #[test]
    fn the_tables_of_a_font_file_give_the_faces_of_the_whole_file() {
        let mut files = BTreeSet::new();
        let mut visited = BTreeSet::new();
        discover(Path::new("/usr/share/fonts"), &mut files, &mut visited);
        if let Some(home) = std::env::var_os("HOME") {
            discover(
                &Path::new(&home).join(".local/share/fonts"),
                &mut files,
                &mut visited,
            );
        }
        let dir = std::env::temp_dir().join(format!("rpv-fonts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let show = |faces: Vec<Face>| {
            faces
                .iter()
                .enumerate()
                .map(|(idx, f)| {
                    format!(
                        "{:?} {:?} {:?} {:?} {:?} {} {} {} {}",
                        f.face_ref(idx),
                        f.families,
                        f.fullnames,
                        f.postscript_names,
                        f.coverage,
                        f.weight,
                        f.variable,
                        f.score,
                        f.name,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut faces_seen = 0;
        for (n, path) in files.iter().enumerate() {
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            if data.len() > 64 * 1024 * 1024 {
                continue;
            }
            let source = Source::File(path.clone());
            let whole = show(faces(&data, &source, None, false));
            let read = file_faces(path, data.len() as u64).unwrap();
            faces_seen += read.len();
            assert!(show(read) == whole, "{}", path.display());
            if n % 25 == 0 {
                for cut in [8, 40, 300, data.len() / 2, data.len() - 1] {
                    let copy = dir.join("cut.ttf");
                    std::fs::write(&copy, &data[..cut.min(data.len())]).unwrap();
                    let source = Source::File(copy.clone());
                    let len = cut.min(data.len());
                    assert!(
                        show(file_faces(&copy, len as u64).unwrap())
                            == show(faces(&data[..len], &source, None, false)),
                        "{} cut at {cut}",
                        path.display()
                    );
                }
            }
        }
        std::fs::remove_dir_all(dir).ok();
        eprintln!("{faces_seen} faces in {} files", files.len());
    }

    /// A collection whose faces all point at the same bytes is read whole, not copied per face.
    #[test]
    fn tables_larger_than_their_file_are_not_copied() {
        let path = std::env::temp_dir().join(format!("rpv-fonts-ttc-{}", std::process::id()));
        let size = 4096_u32;
        let faces = 4_u32;
        for (shared, kept) in [(size / 2, false), (size / 8, true)] {
            let mut data = b"ttcf\0\x01\0\0".to_vec();
            data.extend(faces.to_be_bytes());
            for _ in 0..faces {
                data.extend((12 + faces * 4).to_be_bytes());
            }
            data.extend(b"\0\x01\0\0\0\x01\0\0\0\0\0\0cmap\0\0\0\0");
            data.extend((size - shared).to_be_bytes());
            data.extend(shared.to_be_bytes());
            data.resize(size as usize, 0);
            std::fs::write(&path, &data).unwrap();
            let read = tables(&mut File::open(&path).unwrap(), size.into());
            assert_eq!(read.is_some(), kept, "{shared}");
        }
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_font_file_replaced_while_running_is_read_again() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("rpv-fonts-again-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replaced.ttf");
        let names = |path: &Path| {
            let mut catalog = Catalog {
                entries: vec![],
                loaded: BTreeMap::new(),
                order_to_idx: vec![],
                by_family: HashMap::new(),
                by_full_or_ps: HashMap::new(),
                selected: vec![],
            };
            catalog.add_files(BTreeSet::from([path.to_path_buf()]));
            catalog.build_indices();
            catalog
                .families()
                .into_iter()
                .chain(catalog.entries.iter().map(|e| e.face.name.clone()))
                .collect::<Vec<_>>()
        };
        std::fs::copy(ARIAL, &path).unwrap();
        assert_eq!(names(&path), ["Arial", "Arial"]);
        std::fs::copy(ARIAL_BOLD, &path).unwrap();
        assert_eq!(names(&path), ["Arial", "Arial Bold"]);
        std::fs::remove_file(&path).unwrap();
        assert!(names(&path).is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn discover_follows_symlinked_dirs_and_breaks_cycles() {
        let base = std::env::temp_dir().join(format!("rpv-fonts-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        let root = base.join("root");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let font = real.join("fake.ttf");
        std::fs::write(&font, b"dummy").unwrap();
        std::os::unix::fs::symlink(&real, root.join("link_to_real")).unwrap();
        std::os::unix::fs::symlink(&root, real.join("cycle_to_root")).unwrap();

        let mut files = BTreeSet::new();
        let mut visited = BTreeSet::new();
        discover(&root, &mut files, &mut visited);
        assert_eq!(files.len(), 1, "expected 1 font via symlink: {files:?}");
        assert!(files.iter().any(|p| p.ends_with("fake.ttf")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cmap_fallback_prefers_score_and_region_over_alphabetical_order() {
        let mut a = Face::new(Source::File(PathBuf::from("a.ttf")), 0);
        a.name = "A030-Regular".into();
        a.families = vec!["A030".into()];
        a.coverage = Arc::from([b'A' as u32, '漢' as u32]);
        a.score = 14000;

        let mut noto_kr = Face::new(Source::File(PathBuf::from("z_kr.ttf")), 0);
        noto_kr.name = "Noto Sans CJK KR".into();
        noto_kr.families = vec!["Noto Sans CJK KR".into()];
        noto_kr.coverage = Arc::from([b'A' as u32, '漢' as u32, '한' as u32]);
        noto_kr.score = 10000;

        let mut noto_jp = Face::new(Source::File(PathBuf::from("z_jp.ttf")), 0);
        noto_jp.name = "Noto Sans CJK JP".into();
        noto_jp.families = vec!["Noto Sans CJK JP".into()];
        noto_jp.coverage = Arc::from([b'A' as u32, '漢' as u32]);
        noto_jp.score = 10000;

        let mut catalog = Catalog {
            entries: [a, noto_kr, noto_jp]
                .into_iter()
                .enumerate()
                .map(|(order, face)| CatalogEntry {
                    face: Arc::new(face),
                    order,
                })
                .collect(),
            loaded: BTreeMap::new(),
            order_to_idx: vec![],
            by_family: HashMap::new(),
            by_full_or_ps: HashMap::new(),
            selected: vec![],
        };
        catalog.build_indices();
        let jp = catalog
            .select("NonExistentFamily", 400, false, '漢')
            .unwrap();
        assert_eq!(jp.full_name, "Noto Sans CJK JP");
        let kr = catalog
            .select("NonExistentFamily", 400, false, '한')
            .unwrap();
        assert_eq!(kr.full_name, "Noto Sans CJK KR");
        assert!(family_candidates("MS Gothic").contains(&"Noto Sans CJK JP"));
        assert!(family_candidates("Consolas").contains(&"Liberation Mono"));
    }

    fn linear_select_oracle(
        catalog: &Catalog,
        family: &str,
        bold_weight: u16,
        italic: bool,
        ch: char,
    ) -> Option<FaceRef> {
        let family = family.strip_prefix('@').unwrap_or(family);
        let requested_weight = match bold_weight {
            0 => 400,
            1 => 700,
            weight if weight >= 100 => weight as i32,
            _ => 400,
        };
        let mut best: Option<(u32, usize)> = None;
        if !family.is_empty() {
            for candidate in family_candidates(family) {
                let mut candidate_best: Option<(u32, usize)> = None;
                for entry in &catalog.entries {
                    let score = if entry.face.matches_family(candidate) {
                        entry.face.similarity(requested_weight, italic)
                    } else if entry.face.matches_full_or_postscript(candidate) {
                        0
                    } else {
                        continue;
                    };
                    if !entry.face.has_glyph(ch) {
                        continue;
                    }
                    if candidate_best.is_none_or(|(best_score, best_order)| {
                        (score, entry.order) < (best_score, best_order)
                    }) {
                        candidate_best = Some((score, entry.order));
                    }
                }
                if candidate_best.is_some() {
                    best = candidate_best;
                    break;
                }
            }
        }
        if best.is_none() {
            let mut fallback_best: Option<(u32, u32, u8, usize)> = None;
            for entry in &catalog.entries {
                if !entry.face.has_glyph(ch) {
                    continue;
                }
                let key = (
                    entry.face.similarity(requested_weight, italic),
                    entry.face.score,
                    script_region_rank(&entry.face, ch),
                    entry.order,
                );
                if fallback_best.is_none_or(|best_key| key < best_key) {
                    fallback_best = Some(key);
                }
            }
            best = fallback_best.map(|(sim, _, _, order)| (sim, order));
        }
        let (_, order) = best?;
        catalog
            .entries
            .iter()
            .find(|entry| entry.order == order)
            .map(|entry| entry.face.face_ref(entry.order))
    }

    #[test]
    fn indexed_select_and_has_family_match_linear_scan() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let catalog = Catalog::discover(&fonts(&[ARIAL, ARIAL_BOLD, CJK]), None);
        let queries = [
            ("Arial", 400, false, 'A'),
            ("@Arial", 700, false, 'A'),
            ("Arial Bold", 400, false, 'A'),
            ("MS Gothic", 400, false, 'A'),
            ("MS Gothic", 400, false, '漢'),
            ("NonExistentFamily", 400, false, 'A'),
            ("NonExistentFamily", 400, true, '漢'),
            ("", 400, false, 'A'),
        ];
        for (fam, w, it, ch) in queries {
            assert_eq!(
                catalog.select(fam, w, it, ch),
                linear_select_oracle(&catalog, fam, w, it, ch),
                "select mismatch for ({fam}, {w}, {it}, {ch})"
            );
            assert_eq!(
                catalog.has_family(fam),
                catalog.entries.iter().any(|e| {
                    let f = fam.strip_prefix('@').unwrap_or(fam);
                    e.face.matches_family(f) || e.face.matches_full_or_postscript(f)
                }),
                "has_family mismatch for {fam}"
            );
        }
    }

    #[test]
    fn disk_cache_round_trips_invalidates_and_recovers_from_corruption() {
        if !has_arial() {
            eprintln!("skipping: Arial faces not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("rpv-font-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let font_a = dir.join("a.ttf");
        let cache_bin = dir.join("font-catalog.bin");
        std::fs::copy(ARIAL, &font_a).unwrap();

        let load_with = |files: BTreeSet<PathBuf>| {
            let mut cat = Catalog {
                entries: vec![],
                loaded: BTreeMap::new(),
                order_to_idx: vec![],
                by_family: HashMap::new(),
                by_full_or_ps: HashMap::new(),
                selected: vec![],
            };
            cat.add_files_with_cache(files, Some(&cache_bin), false);
            cat.finish()
        };

        let c1 = load_with(BTreeSet::from([font_a.clone()]));
        assert!(cache_bin.exists());
        assert!(c1.has_family("Arial"));
        assert!(!c1.has_family("Arial Bold"));

        std::fs::write(&cache_bin, b"corrupted-font-cache").unwrap();
        let c2 = load_with(BTreeSet::from([font_a.clone()]));
        assert!(c2.has_family("Arial"));

        std::fs::copy(ARIAL_BOLD, &font_a).unwrap();
        let c3 = load_with(BTreeSet::from([font_a.clone()]));
        assert!(c3.entries.iter().any(|e| e.face.name == "Arial Bold"));

        std::fs::remove_file(&font_a).unwrap();
        let c4 = load_with(BTreeSet::new());
        assert!(c4.entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
