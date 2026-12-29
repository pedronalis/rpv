#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn episodes_sort_numerically_without_integer_overflow() {
        let mut names = [
            "Ep 10.mkv",
            "Ep 0003.mkv",
            "Ep 2.mkv",
            "Ep 999999999999999999999.mkv",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            [
                "Ep 2.mkv",
                "Ep 0003.mkv",
                "Ep 10.mkv",
                "Ep 999999999999999999999.mkv"
            ]
        );
    }
    #[test]
    fn next_and_previous_step_through_music_files_too() {
        let dir = std::env::temp_dir().join(format!("rpv-siblings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "02 b.FLAC",
            "01 a.mp3",
            "03 c.m4a",
            "cover.jpg",
            "notes.txt",
            "04.mkv",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<_> = siblings(&dir.join("01 a.mp3"))
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["01 a.mp3", "02 b.FLAC", "03 c.m4a", "04.mkv"]);
    }
    #[test]
    fn a_drop_plays_the_first_file_or_the_first_episode_of_the_folder() {
        let dir = std::env::temp_dir().join(format!("rpv-dropped-{}", std::process::id()));
        let show = dir.join("Show");
        let seasons = dir.join("Seasons");
        for d in [&show, &seasons.join("Season 2"), &seasons.join("Season 1")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for file in [
            show.join("10.mkv"),
            show.join("2.mkv"),
            show.join("._2.mkv"),
            show.join("cover.jpg"),
            seasons.join("Season 1/01.mkv"),
            seasons.join("Season 2/01.mkv"),
            dir.join("notes.txt"),
        ] {
            std::fs::write(file, b"").unwrap();
        }
        let got = [
            dropped(&[dir.join("notes.txt"), show.join("10.mkv")]),
            dropped(std::slice::from_ref(&show)),
            dropped(std::slice::from_ref(&seasons)),
            dropped(&[dir.join("notes.txt"), dir.join("missing.mkv")]),
        ];
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            got,
            [
                Some(show.join("10.mkv")),
                Some(show.join("2.mkv")),
                Some(seasons.join("Season 1/01.mkv")),
                None,
            ]
        );
    }
    #[test]
    fn the_last_frame_is_cut_to_the_middle_kept_whole_and_read_back() {
        // Give only this test a temporary cache, without changing the environment
        // of other threads or writing a test thumbnail into the user's cache.
        let Some(dir) = std::env::var_os("RPV_PICTURE_TEST_DIR") else {
            let dir = std::env::temp_dir().join(format!("rpv-picture-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let cache = if cfg!(windows) {
                "LOCALAPPDATA"
            } else {
                "XDG_CACHE_HOME"
            };
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(
                    "controls::tests::the_last_frame_is_cut_to_the_middle_kept_whole_and_read_back",
                )
                .env("RPV_PICTURE_TEST_DIR", &dir)
                .env(cache, &dir)
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            assert!(dir.join("rpv/quadros").is_dir());
            std::fs::remove_dir_all(dir).unwrap();
            return;
        };
        let dir = PathBuf::from(dir);
        // A 4:3 frame, gray with a white middle: its 16:9 cut keeps the middle rows only.
        let (w, h) = (768u32, 576u32);
        let mut rgba = vec![128u8; (w * h * 4) as usize];
        for y in 72..504 {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                rgba[at..at + 3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let rgb = picture_of(&rgba, w, h);
        assert_eq!(rgb.len(), (PICTURE.0 * PICTURE.1 * 3) as usize);
        assert!(rgb.iter().all(|&c| c == 255));
        let video = dir.join("a.mkv");
        assert!(picture_path(&video).starts_with(dir.join("rpv/quadros")));
        assert!(load_picture(&video).is_none());
        save_picture(&video, &rgb).unwrap();
        assert!(save_picture(&video, &rgb[3..]).is_err());
        let (pw, ph, back) = load_picture(&video).unwrap();
        assert_eq!((pw, ph), PICTURE);
        assert_eq!(back, rgb);
        assert_ne!(picture_path(&video), picture_path(&dir.join("b.mkv")));
        // A cut file is not a picture.
        std::fs::write(picture_path(&video), [0u8; 20]).unwrap();
        assert!(load_picture(&video).is_none());
    }
    #[test]
    fn recent_files_come_newest_first_without_missing_files() {
        let dir = std::env::temp_dir().join(format!("rpv-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("positions.tsv");
        assert!(recent(&store, 3).unwrap().is_empty());
        for (name, seconds) in [
            ("a", 1.0),
            ("b", 2.0),
            ("gone", 3.0),
            ("c", 4.0),
            ("d", 5.0),
        ] {
            let path = dir.join(format!("{name}.mkv"));
            if name != "gone" {
                std::fs::write(&path, b"").unwrap();
            }
            let position = Position {
                path,
                seconds,
                audio_idx: -1,
                sub_idx: -1,
                up_next: false,
            };
            save_position(&store, &position, None).unwrap();
        }
        // Watching "a" again moves it to the front.
        let a = Position {
            path: dir.join("a.mkv"),
            seconds: 9.0,
            audio_idx: -1,
            sub_idx: -1,
            up_next: false,
        };
        save_position(&store, &a, None).unwrap();
        let names: Vec<_> = recent(&store, 3)
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p.path.file_stem().unwrap().to_string_lossy().into_owned(),
                    p.seconds,
                )
            })
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            names,
            [("a".into(), 9.0), ("d".into(), 5.0), ("c".into(), 4.0)]
        );
    }
    #[test]
    fn atomic_resume_preserves_other_entries_and_removes_finished_video() {
        let dir = std::env::temp_dir().join(format!("rpv-position-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("positions.tsv");
        let a = Position {
            path: dir.join("a.mkv"),
            seconds: 40.0,
            audio_idx: 2,
            sub_idx: 3,
            up_next: false,
        };
        save_position(&store, &a, Some(100.0)).unwrap();
        let b = Position {
            path: dir.join("b.mkv"),
            seconds: 60.0,
            audio_idx: 4,
            sub_idx: -1,
            up_next: false,
        };
        save_position(&store, &b, Some(100.0)).unwrap();
        assert_eq!(
            load_position(&store, &a.path).unwrap().unwrap().audio_idx,
            2
        );
        assert_eq!(
            load_position(&store, &b.path).unwrap().unwrap().seconds,
            60.0
        );
        save_position(
            &store,
            &Position {
                seconds: 96.0,
                ..a.clone()
            },
            Some(100.0),
        )
        .unwrap();
        assert!(load_position(&store, &a.path).unwrap().is_none());
        assert!(load_position(&store, &b.path).unwrap().is_some());
        assert!(
            std::fs::read_dir(&dir).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn smart_home_skips_short_promotes_finished_and_prunes_missing() {
        let dir = std::env::temp_dir().join(format!("rpv-smart-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("positions.tsv");
        let ep1 = dir.join("Show Ep 01.mkv");
        let ep2 = dir.join("Show Ep 02.mkv");
        let gone = dir.join("Gone.mkv");
        std::fs::write(&ep1, b"1").unwrap();
        std::fs::write(&ep2, b"2").unwrap();

        // < 10 s skipped.
        let p_short = Position {
            path: ep1.clone(),
            seconds: 5.0,
            audio_idx: 2,
            sub_idx: 1,
            up_next: false,
        };
        assert!(
            save_playback_position(&store, &p_short, Some(100.0))
                .unwrap()
                .is_none()
        );
        assert!(load_position(&store, &ep1).unwrap().is_none());

        // >= 10 s saved normally.
        let p_mid = Position {
            seconds: 30.0,
            ..p_short.clone()
        };
        assert!(
            save_playback_position(&store, &p_mid, Some(100.0))
                .unwrap()
                .is_none()
        );
        let mid_pos = load_position(&store, &ep1).unwrap().unwrap();
        assert!(!mid_pos.up_next);

        // >= 95% removes Ep 1 and promotes Ep 2 at 0.0 keeping tracks with up_next=true.
        let p_done = Position {
            seconds: 96.0,
            ..p_short
        };
        let promoted = save_playback_position(&store, &p_done, Some(100.0)).unwrap();
        assert_eq!(promoted.as_deref(), Some(ep2.as_path()));
        assert!(load_position(&store, &ep1).unwrap().is_none());
        let next_pos = load_position(&store, &ep2).unwrap().unwrap();
        assert_eq!(next_pos.seconds, 0.0);
        assert_eq!((next_pos.audio_idx, next_pos.sub_idx), (2, 1));
        assert!(next_pos.up_next);

        // Saving another entry preserves Ep 2's up_next flag.
        save_position(
            &store,
            &Position {
                path: gone.clone(),
                seconds: 20.0,
                audio_idx: -1,
                sub_idx: -1,
                up_next: false,
            },
            Some(100.0),
        )
        .unwrap();
        assert!(load_position(&store, &ep2).unwrap().unwrap().up_next);

        // Prune removes missing entries while keeping existing ones.
        let removed = prune_missing_positions(&store).unwrap();
        assert_eq!(removed, 1);
        assert!(load_position(&store, &gone).unwrap().is_none());
        assert!(load_position(&store, &ep2).unwrap().unwrap().up_next);

        // Legacy 4-column TSV at 0.0 parses with up_next=false.
        let legacy = dir.join("legacy.tsv");
        std::fs::write(&legacy, format!("{}\t0.000000\t-1\t-1\n", ep2.display())).unwrap();
        let leg_pos = load_position(&legacy, &ep2).unwrap().unwrap();
        assert_eq!(leg_pos.seconds, 0.0);
        assert!(!leg_pos.up_next);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_geometry_parses_formats_and_clamps() {
        let g = WindowGeometry {
            width: 1280,
            height: 720,
            x: Some(100),
            y: Some(-50),
        };
        let line = g.format();
        assert_eq!(line, "1280\t720\t100\t-50");
        assert_eq!(WindowGeometry::parse(&line), Some(g));
        let wayland = WindowGeometry {
            width: 1920,
            height: 1080,
            x: None,
            y: None,
        };
        assert_eq!(WindowGeometry::parse(&wayland.format()), Some(wayland));
        assert_eq!(
            WindowGeometry {
                width: 100,
                height: 99999,
                x: Some(0),
                y: Some(0),
            }
            .clamped()
            .width,
            320
        );
        assert_eq!(
            WindowGeometry {
                width: 100,
                height: 99999,
                x: Some(0),
                y: Some(0),
            }
            .clamped()
            .height,
            4320
        );
        let monitors = [(0, 0, 2560u32, 1440u32)];
        assert!(
            WindowGeometry {
                width: 1280,
                height: 720,
                x: Some(2490),
                y: Some(100)
            }
            .intersects_any(&monitors)
        );
        assert!(
            !WindowGeometry {
                width: 1280,
                height: 720,
                x: Some(2500),
                y: Some(100)
            }
            .intersects_any(&monitors)
        );
        assert!(
            !WindowGeometry {
                width: 1280,
                height: 720,
                x: Some(5000),
                y: Some(100)
            }
            .intersects_any(&monitors)
        );
    }
}

use rpv_core::{Error, Result};
use std::{
    cmp::Ordering,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (start_a, start_b) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let na = &a[start_a..i];
            let nb = &b[start_b..j];
            let na = &na[na.iter().position(|&c| c != b'0').unwrap_or(na.len() - 1)..];
            let nb = &nb[nb.iter().position(|&c| c != b'0').unwrap_or(nb.len() - 1)..];
            let order = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if order != Ordering::Equal {
                return order;
            }
        } else {
            let order = a[i].to_ascii_lowercase().cmp(&b[j].to_ascii_lowercase());
            if order != Ordering::Equal {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}
/// Extensions that next and previous step through: video, then audio-only music files.
pub const PLAYABLE: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "wmv",
    "asf", "flv", "ogv", "mka", "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wav",
    "ape", "wv", "tta", "dsf", "dff", "amr", "awb", "wma", "aif", "aiff", "ac3", "dts", "mp2",
    "3gp", "eac3", "f4v", "3g2",
];
/// A media file by its extension alone (no `stat` syscall); hidden names are ignored
/// (`._01.mkv` is the Mac's resource fork beside `01.mkv` on a drive it once wrote).
fn playable_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| !n.as_encoded_bytes().starts_with(b"."))
        && path
            .extension()
            .is_some_and(|e| PLAYABLE.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}
fn playable(path: &Path) -> bool {
    playable_name(path) && path.is_file()
}
/// Returns true if `path` has a supported local media extension and exists as a file.
pub fn is_playable_path(path: &Path) -> bool {
    playable(path)
}
fn by_name(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        natural_cmp(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
}
/// The playable files of `dir`, in episode order. Uses directory entry `file_type()` (`d_type`)
/// to avoid issuing a separate `statx` syscall per sibling file on slow/FUSE drives.
fn playable_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !playable_name(&path) {
            continue;
        }
        let is_file = match entry.file_type() {
            Ok(ft) if ft.is_file() => true,
            Ok(ft) if ft.is_dir() => false,
            _ => path.is_file(),
        };
        if is_file {
            files.push(path);
        }
    }
    by_name(&mut files);
    Ok(files)
}
pub fn siblings(path: &Path) -> Result<Vec<PathBuf>> {
    playable_in(
        path.parent()
            .ok_or_else(|| Error::Invalid("no parent".into()))?,
    )
}
/// Lists playable media files directly inside `dir` in natural episode order.
pub fn playable_in_dir(dir: &Path) -> Result<Vec<PathBuf>> {
    playable_in(dir)
}
/// What files dropped on the player play: the first playable file, or the first episode of
/// the first folder, looking one level into its subfolders ("Season 1") when it has none.
pub fn dropped(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find_map(|path| {
        if !path.is_dir() {
            return playable(path).then(|| path.clone());
        }
        if let Some(first) = playable_in(path).ok()?.into_iter().next() {
            return Some(first);
        }
        let mut folders: Vec<_> = fs::read_dir(path)
            .ok()?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.is_dir())
            .collect();
        by_name(&mut folders);
        folders
            .iter()
            .find_map(|f| playable_in(f).ok()?.into_iter().next())
    })
}
/// Like [`dropped`], but also accepts a local playlist (`.m3u`/`.m3u8`) or an external
/// subtitle file (`.ass`/`.ssa`/`.srt`/`.vtt`/`.idx`) so dragging onto an active video works.
pub fn dropped_any(paths: &[PathBuf]) -> Option<PathBuf> {
    dropped(paths)
        .or_else(|| {
            paths
                .iter()
                .find(|p| p.is_file() && crate::playlist::is_playlist_path(p))
                .cloned()
        })
        .or_else(|| {
            paths
                .iter()
                .find(|p| p.is_file() && crate::subtitle::is_subtitle_path(p))
                .cloned()
        })
}
#[derive(Clone, Debug)]
pub struct Position {
    pub path: PathBuf,
    pub seconds: f64,
    pub audio_idx: i32,
    pub sub_idx: i32,
    /// `true` only for an episode automatically promoted when the previous one hit `>= 95%`.
    pub up_next: bool,
}
fn read_positions(store: &Path) -> Result<Vec<Position>> {
    let bytes = match fs::read(store) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            if fields.len() != 4 && fields.len() != 5 {
                return None;
            }
            let seconds: f64 = fields[1].parse().ok()?;
            if !seconds.is_finite() || seconds < 0.0 {
                return None;
            }
            Some(Position {
                path: fields[0].into(),
                seconds,
                audio_idx: fields[2].parse().ok()?,
                sub_idx: fields[3].parse().ok()?,
                up_next: fields.get(4).is_some_and(|v| *v == "1"),
            })
        })
        .collect())
}
pub fn load_position(store: &Path, path: &Path) -> Result<Option<Position>> {
    Ok(read_positions(store)?.into_iter().find(|p| p.path == path))
}
/// The `n` files left unfinished most recently, newest first: [`save_position`] moves a
/// file to the end of the store. Files that no longer exist are left out.
pub fn recent(store: &Path, n: usize) -> Result<Vec<Position>> {
    Ok(read_positions(store)?
        .into_iter()
        .rev()
        .filter(|p| p.path.is_file())
        .take(n)
        .collect())
}
/// Fast variant of [`recent`] for interactive startup: reads only `posicoes.tsv` without
/// calling `stat()` on media drives that may be sleeping or under heavy I/O.
pub fn recent_unchecked(store: &Path, n: usize) -> Result<Vec<Position>> {
    Ok(read_positions(store)?.into_iter().rev().take(n).collect())
}
fn write_positions_atomic(store: &Path, all: &[Position]) -> Result<()> {
    let parent = store
        .parent()
        .ok_or_else(|| Error::Invalid("no state directory".into()))?;
    fs::create_dir_all(parent)?;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".positions-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        for p in all {
            if p.up_next {
                writeln!(
                    file,
                    "{}\t{:.6}\t{}\t{}\t1",
                    p.path.display(),
                    p.seconds,
                    p.audio_idx,
                    p.sub_idx
                )?;
            } else {
                writeln!(
                    file,
                    "{}\t{:.6}\t{}\t{}",
                    p.path.display(),
                    p.seconds,
                    p.audio_idx,
                    p.sub_idx
                )?;
            }
        }
        file.sync_all()?;
        drop(file);
        crate::settings::atomic_rename(&temp, store)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
        return result;
    }
    #[cfg(unix)]
    if let Err(e) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
        eprintln!(
            "rpv: {}: salvo sem confirmar a pasta no disco: {e}",
            store.display()
        );
    }
    Ok(())
}

/// Removes entries from `posicoes.tsv` whose files no longer exist on disk.
/// Returns the number of entries removed.
pub fn prune_missing_positions(store: &Path) -> Result<usize> {
    if !store.exists() {
        return Ok(0);
    }
    let parent = store
        .parent()
        .ok_or_else(|| Error::Invalid("no state directory".into()))?;
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.with_extension("lock"))?;
    lock.lock()?;
    let all = read_positions(store)?;
    let before = all.len();
    let kept: Vec<Position> = all.into_iter().filter(|p| p.path.is_file()).collect();
    let removed = before - kept.len();
    if removed > 0 {
        write_positions_atomic(store, &kept)?;
    }
    Ok(removed)
}

/// Smart Home wrapper around [`save_position`]:
/// - skips writes when `seconds < 10.0` (unless `seconds >= 0.95 * duration`);
/// - when finishing (`>= 95%`), removes `Ep N` and promotes the next sibling (`Ep N+1`) at `0.0`
///   preserving audio and subtitle track indices.
///
/// Returns the promoted sibling path when one was added.
pub fn save_playback_position(
    store: &Path,
    position: &Position,
    duration: Option<f64>,
) -> Result<Option<PathBuf>> {
    let finished = duration.is_some_and(|d| d > 0.0 && position.seconds >= 0.95 * d);
    if !finished && position.seconds < 10.0 {
        return Ok(None);
    }
    save_position(store, position, duration)?;
    if finished
        && let Ok(list) = siblings(&position.path)
        && let Some(idx) = list.iter().position(|p| p == &position.path)
        && let Some(next_path) = list.get(idx + 1).cloned()
    {
        let next = Position {
            path: next_path.clone(),
            seconds: 0.0,
            audio_idx: position.audio_idx,
            sub_idx: position.sub_idx,
            up_next: true,
        };
        if save_position(store, &next, None).is_ok() {
            return Ok(Some(next_path));
        }
    }
    Ok(None)
}

/// Saved window geometry (`width`, `height`, optional `x`/`y`; Wayland stores `-`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowGeometry {
    pub width: u32,
    pub height: u32,
    pub x: Option<i32>,
    pub y: Option<i32>,
}

impl WindowGeometry {
    pub fn clamped(self) -> Self {
        Self {
            width: self.width.clamp(320, 7680),
            height: self.height.clamp(240, 4320),
            x: self.x,
            y: self.y,
        }
    }

    pub fn format(self) -> String {
        let fmt_opt = |v: Option<i32>| v.map_or_else(|| "-".into(), |n| n.to_string());
        format!(
            "{}\t{}\t{}\t{}",
            self.width,
            self.height,
            fmt_opt(self.x),
            fmt_opt(self.y)
        )
    }

    pub fn parse(text: &str) -> Option<Self> {
        let line = text.lines().find(|l| !l.trim().is_empty())?;
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 4 {
            return None;
        }
        let width: u32 = parts[0].parse().ok()?;
        let height: u32 = parts[1].parse().ok()?;
        let parse_opt = |s: &str| {
            if s == "-" {
                Some(None)
            } else {
                s.parse::<i32>().ok().map(Some)
            }
        };
        Some(
            Self {
                width,
                height,
                x: parse_opt(parts[2])?,
                y: parse_opt(parts[3])?,
            }
            .clamped(),
        )
    }

    /// True if the saved rectangle intersects at least one monitor `(mx, my, mw, mh)` by >= 64 px.
    pub fn intersects_any(self, monitors: &[(i32, i32, u32, u32)]) -> bool {
        let (Some(x), Some(y)) = (self.x, self.y) else {
            return true;
        };
        let (x2, y2) = (
            x.saturating_add(self.width as i32),
            y.saturating_add(self.height as i32),
        );
        monitors.iter().any(|&(mx, my, mw, mh)| {
            let ox = x2.min(mx.saturating_add(mw as i32)) - x.max(mx);
            let oy = y2.min(my.saturating_add(mh as i32)) - y.max(my);
            ox >= 64 && oy >= 64
        })
    }
}

pub fn window_geometry_path() -> Option<PathBuf> {
    Some(state_path().parent()?.join("window-geometry.tsv"))
}

pub fn load_window_geometry() -> Option<WindowGeometry> {
    let path = window_geometry_path()?;
    WindowGeometry::parse(&fs::read_to_string(path).ok()?)
}

pub fn save_window_geometry(g: WindowGeometry) {
    let Some(path) = window_geometry_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".window-geometry-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let content = format!("{}\n", g.clamped().format());
    if fs::write(&temp, content).is_ok() {
        if crate::settings::atomic_rename(&temp, &path).is_err() {
            let _ = fs::remove_file(&temp);
        }
    } else {
        let _ = fs::remove_file(&temp);
    }
}

pub fn save_position(store: &Path, position: &Position, duration: Option<f64>) -> Result<()> {
    let path = position
        .path
        .to_str()
        .ok_or_else(|| Error::Invalid("TSV requires a UTF-8 path".into()))?;
    if !position.path.is_absolute()
        || path.contains(['\t', '\n', '\r'])
        || !position.seconds.is_finite()
        || position.seconds < 0.0
    {
        return Err(Error::Invalid("invalid resume position".into()));
    }
    let parent = store
        .parent()
        .ok_or_else(|| Error::Invalid("no state directory".into()))?;
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.with_extension("lock"))?;
    lock.lock()?;
    let mut all = read_positions(store)?;
    all.retain(|p| p.path != position.path);
    if !duration.is_some_and(|d| d > 0.0 && position.seconds >= 0.95 * d) {
        all.push(position.clone());
    }
    write_positions_atomic(store, &all)
}
/// Size of the last frame kept of each recent file, for the start screen's cards.
pub const PICTURE: (u32, u32) = (384, 216);

/// Where the last frame seen of `video` is kept: `$XDG_CACHE_HOME/rpv/quadros/<digest>.rgb`.
pub fn picture_path(video: &Path) -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join(r"AppData\Local"))
        })
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .unwrap_or_default(),
            )
            .join(".cache")
        });
    // FNV-1a: the same name for the same path in every build.
    let digest = video
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
    base.join(format!("rpv/quadros/{digest:016x}.rgb"))
}

/// The middle of a `width` x `height` RGBA8 frame, cut to 16:9 and averaged down to
/// [`PICTURE`], as RGB.
pub fn picture_of(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    picture_from(width, height, |x, y| {
        let at = ((y as usize * width as usize) + x as usize) * 4;
        [0, 1, 2].map(|c| rgba.get(at + c).copied().unwrap_or(0))
    })
}

/// The middle of a `width` x `height` picture whose pixel `(x, y)` is `rgb(x, y)`, cut to
/// 16:9 and averaged down to [`PICTURE`], as RGB.
pub fn picture_from(width: u32, height: u32, rgb: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let (pw, ph) = (PICTURE.0 as u64, PICTURE.1 as u64);
    let (w, h) = (u64::from(width), u64::from(height));
    let (cw, ch) = if w * ph > h * pw {
        (h * pw / ph, h)
    } else {
        (w, w * ph / pw)
    };
    let (left, top) = ((w - cw) / 2, (h - ch) / 2);
    let mut out = Vec::with_capacity((pw * ph * 3) as usize);
    for y in 0..ph {
        let (y0, y1) = (
            top + y * ch / ph,
            (top + (y + 1) * ch / ph).max(top + y * ch / ph + 1),
        );
        for x in 0..pw {
            let (x0, x1) = (
                left + x * cw / pw,
                (left + (x + 1) * cw / pw).max(left + x * cw / pw + 1),
            );
            let mut sum = [0u64; 3];
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let color = rgb(sx as u32, sy as u32);
                    for (total, c) in sum.iter_mut().zip(color) {
                        *total += u64::from(c);
                    }
                }
            }
            let count = ((y1.min(h) - y0) * (x1.min(w) - x0)).max(1);
            out.extend(sum.map(|s| ((s + count / 2) / count) as u8));
        }
    }
    out
}

/// Keeps `rgb` ([`PICTURE`], 3 bytes a pixel) as the last frame seen of `video`: an 8-byte
/// header (width, height, u32 little-endian), then the rows. Written whole or not at all.
pub fn save_picture(video: &Path, rgb: &[u8]) -> Result<()> {
    let (w, h) = PICTURE;
    if rgb.len() != (w * h * 3) as usize {
        return Err(Error::Invalid("picture of another size".into()));
    }
    let path = picture_path(video);
    let parent = path
        .parent()
        .ok_or_else(|| Error::Invalid("no cache directory".into()))?;
    fs::create_dir_all(parent)?;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&w.to_le_bytes())?;
        file.write_all(&h.to_le_bytes())?;
        file.write_all(rgb)?;
        file.sync_all()?;
        drop(file);
        crate::settings::atomic_rename(&temp, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// The last frame kept of `video`: width, height and RGB rows, if a whole one is there.
pub fn load_picture(video: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let data = fs::read(picture_path(video)).ok()?;
    let w = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
    let h = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    let rgb = data.get(8..)?;
    (w > 0 && h > 0 && w <= 4096 && h <= 4096 && rgb.len() == (w * h * 3) as usize)
        .then(|| (w, h, rgb.to_vec()))
}

pub fn state_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("APPDATA").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|profile| PathBuf::from(profile).join(r"AppData\Local"))
        })
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .unwrap_or_default(),
            )
            .join(".local/state")
        });
    base.join("rpv/posicoes.tsv")
}

#[cfg(test)]
mod playable_tests {
    use super::*;

    #[test]
    fn playable_includes_asf_mts_and_vob() {
        let dir = std::env::temp_dir().join(format!("rpv-playable-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for name in ["ep01.asf", "ep02.MTS", "ep03.vob", "notes.txt"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let found = playable_in(&dir).unwrap();
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["ep01.asf", "ep02.MTS", "ep03.vob"]);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn all_navigation_formats_are_in_the_picker() {
    let installer = include_str!("../../../packaging/windows/rpv.iss");
    for ext in PLAYABLE {
        assert!(installer.contains(&format!("Ext(\".{ext}\")")), "{ext}");
    }
    for ext in ["3gp", "3g2", "f4v", "eac3", "mka", "aiff"] {
        assert!(playable_name(Path::new(&format!("test.{ext}"))), "{ext}");
    }
}
