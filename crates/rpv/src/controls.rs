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
            };
            save_position(&store, &position, None).unwrap();
        }
        // Watching "a" again moves it to the front.
        let a = Position {
            path: dir.join("a.mkv"),
            seconds: 9.0,
            audio_idx: -1,
            sub_idx: -1,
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
        };
        save_position(&store, &a, Some(100.0)).unwrap();
        let b = Position {
            path: dir.join("b.mkv"),
            seconds: 60.0,
            audio_idx: 4,
            sub_idx: -1,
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
const PLAYABLE: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "webm", "ts", "m2ts", "mpg", "mpeg", "wmv", "flv", "ogv",
    "mka", "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wav", "ape", "wv", "tta",
    "dsf", "dff", "amr", "awb", "wma", "aif", "aiff", "ac3", "dts", "mp2",
];
/// A media file by its extension; hidden names are not (`._01.mkv` is the Mac's resource
/// fork beside `01.mkv` on a drive it once wrote).
fn playable(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| !n.as_encoded_bytes().starts_with(b"."))
        && path.is_file()
        && path
            .extension()
            .is_some_and(|e| PLAYABLE.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}
fn by_name(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        natural_cmp(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
}
/// The playable files of `dir`, in episode order.
fn playable_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if playable(&path) {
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
#[derive(Clone, Debug)]
pub struct Position {
    pub path: PathBuf,
    pub seconds: f64,
    pub audio_idx: i32,
    pub sub_idx: i32,
}
fn read_positions(store: &Path) -> Result<Vec<Position>> {
    let text = match fs::read_to_string(store) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    Ok(text
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            if fields.len() != 4 {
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
            writeln!(
                file,
                "{}\t{:.6}\t{}\t{}",
                p.path.display(),
                p.seconds,
                p.audio_idx,
                p.sub_idx
            )?;
        }
        file.sync_all()?;
        fs::rename(&temp, store)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
pub fn state_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|profile| PathBuf::from(profile).join(r"AppData\Local"))
        })
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
        });
    base.join("rpv/posicoes.tsv")
}
