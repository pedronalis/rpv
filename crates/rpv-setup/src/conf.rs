//! The player's language, written into `rpv.conf` once the install ends.

use crate::scene::Lang;
use std::path::{Path, PathBuf};

/// `rpv.conf` as the player finds it on Windows.
pub fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("rpv").join("rpv.conf"))
}

/// The key and value of a setting line, as the player splits it.
fn setting(line: &str) -> Option<(&str, &str)> {
    let clean = line.trim_start_matches('\u{feff}');
    let (key, value) = clean.split('#').next()?.split_once('=')?;
    Some((key.trim(), value.trim()))
}

/// `text` with the player's language set to `code`, as the player's own settings writer does:
/// the last `ui-lang` line gets the new value (its spacing and comment stay), or one is
/// appended. Every other byte stays.
pub fn with_ui_lang(text: &str, code: &str) -> String {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let Some(last) = lines
        .iter()
        .rposition(|l| setting(l).is_some_and(|(k, _)| k == "ui-lang"))
    else {
        let mut out = text.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        return out + "ui-lang=" + code + "\n";
    };
    let line = &lines[last];
    let body = line.trim_end_matches(['\n', '\r']);
    let ending = &line[body.len()..];
    let (code_part, comment) = body.split_at(body.find('#').unwrap_or(body.len()));
    let (head, old) = code_part.split_at(code_part.find('=').expect("a setting line has '='") + 1);
    let lead = &old[..old.len() - old.trim_start().len()];
    let trail = &old[old.trim_end().len()..];
    // `key=` followed directly by a comment keeps a space before it.
    let trail = if trail.is_empty() && !comment.is_empty() {
        " "
    } else {
        trail
    };
    lines[last] = format!("{head}{lead}{code}{trail}{comment}{ending}");
    lines.concat()
}

/// The language `text` sets, read as the player reads it: later lines win, case does not
/// matter, `auto` means none, and a value it does not know is skipped.
pub fn ui_lang(text: &str) -> Option<Lang> {
    text.lines()
        .filter_map(setting)
        .filter(|(k, _)| *k == "ui-lang")
        .fold(None, |lang, (_, value)| {
            let value = value.to_ascii_lowercase();
            if value == "auto" {
                None
            } else {
                Lang::from_code(&value).or(lang)
            }
        })
}

/// Sets the language in the file at `path`, creating it when missing. The new text goes to a
/// file beside it first and then takes its place, so a failure never leaves half a config.
pub fn set_ui_lang(path: &Path, code: &str) -> std::io::Result<()> {
    let old = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension(format!("conf.new.{}", std::process::id()));
    std::fs::write(&temp, with_ui_lang(&old, code))?;
    let res = rename_with_retry(&temp, path);
    if res.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    res
}

fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..8u32 {
            match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && attempt < 7 => {
                    std::thread::sleep(std::time::Duration::from_millis(5u64 << attempt.min(5)));
                }
                Err(e) => return Err(e),
            }
        }
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_the_last_ui_lang_line() {
        let text = "image-quality=yes\nui-lang=en\ninterp=all # motion\n ui-lang = auto # mine\nsub-style=x\n";
        assert_eq!(
            with_ui_lang(text, "ja"),
            "image-quality=yes\nui-lang=en\ninterp=all # motion\n ui-lang = ja # mine\nsub-style=x\n"
        );
        assert_eq!(with_ui_lang("ui-lang=# x\n", "pt"), "ui-lang=pt # x\n");
    }

    #[test]
    fn appends_when_absent_and_keeps_line_endings() {
        assert_eq!(with_ui_lang("a=1\r\nb=2", "zh"), "a=1\r\nb=2\nui-lang=zh\n");
        assert_eq!(with_ui_lang("", "pt"), "ui-lang=pt\n");
        assert_eq!(
            with_ui_lang("# ui-lang=en\n", "pt"),
            "# ui-lang=en\nui-lang=pt\n"
        );
        assert_eq!(
            with_ui_lang("x=1\r\nui-lang=en\r\n", "pt"),
            "x=1\r\nui-lang=pt\r\n"
        );
    }

    #[test]
    fn reads_the_language_the_player_obeys() {
        assert_eq!(
            ui_lang("ui-lang=en\r\nx=1\n ui-lang = ja # mine\n"),
            Some(Lang::Ja)
        );
        assert_eq!(ui_lang("# ui-lang=en\n"), None);
        assert_eq!(ui_lang("ui-lang=ja\nui-lang=auto"), None);
        assert_eq!(ui_lang("ui-lang=JA"), Some(Lang::Ja));
        // A value the player does not know leaves the one before it.
        assert_eq!(ui_lang("ui-lang=pt\nui-lang=fr"), Some(Lang::Pt));
    }

    #[test]
    fn writes_the_file_whole_and_creates_it_when_missing() {
        let dir = std::env::temp_dir().join(format!("rpv-setup-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("rpv").join("rpv.conf");
        set_ui_lang(&path, "en").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ui-lang=en\n");
        std::fs::write(&path, "interp=all\nui-lang=en\n").unwrap();
        set_ui_lang(&path, "ja").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "interp=all\nui-lang=ja\n"
        );
        assert!(!path.with_extension("conf.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
