//! Cross-platform tool lookup, process runner, and file helpers.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Tools {
    pub ffmpeg: String,
    pub mkvmerge: Option<String>,
    pub curl: String,
}

fn env_or(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn command_works(bin: &str, flag: &str) -> bool {
    Command::new(bin)
        .arg(flag)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn install_hint() -> &'static str {
    if cfg!(windows) {
        "Install on Windows with: winget install Gyan.FFmpeg MoritzBunkus.MKVToolNix"
    } else {
        "Install on Linux with: sudo dnf install ffmpeg mkvtoolnix curl  (or apt: sudo apt install ffmpeg mkvtoolnix curl)"
    }
}

pub fn discover_tools(no_mkvmerge: bool) -> Result<Tools, String> {
    let ffmpeg = env_or("RPV_FFMPEG", "ffmpeg");
    let ffprobe = env_or("RPV_FFPROBE", "ffprobe");
    let mkvmerge_bin = env_or("RPV_MKVMERGE", "mkvmerge");
    let curl = env_or("RPV_CURL", if cfg!(windows) { "curl.exe" } else { "curl" });

    let mut missing = Vec::new();
    if !command_works(&ffmpeg, "-version") {
        missing.push(format!(
            "ffmpeg (looked for `{ffmpeg}`; override with RPV_FFMPEG)"
        ));
    }
    if !command_works(&ffprobe, "-version") {
        missing.push(format!(
            "ffprobe (looked for `{ffprobe}`; override with RPV_FFPROBE)"
        ));
    }
    if !command_works(&curl, "--version") {
        missing.push(format!(
            "curl (looked for `{curl}`; override with RPV_CURL)"
        ));
    }
    let mkvmerge = if no_mkvmerge {
        command_works(&mkvmerge_bin, "--version").then_some(mkvmerge_bin)
    } else if command_works(&mkvmerge_bin, "--version") {
        Some(mkvmerge_bin)
    } else {
        missing.push(format!(
            "mkvmerge (looked for `{mkvmerge_bin}`; override with RPV_MKVMERGE, or pass --no-mkvmerge to skip mkvmerge-only fixtures)"
        ));
        None
    };

    if !missing.is_empty() {
        return Err(format!(
            "missing required tool(s):\n  - {}\n{}",
            missing.join("\n  - "),
            install_hint()
        ));
    }

    Ok(Tools {
        ffmpeg,
        mkvmerge,
        curl,
    })
}

pub fn find_arial_font() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("RPV_TEST_FONT") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }

    let mut candidates = Vec::new();
    if cfg!(windows) {
        if let Ok(windir) = std::env::var("WINDIR") {
            candidates.push(PathBuf::from(&windir).join("Fonts").join("arial.ttf"));
            candidates.push(PathBuf::from(&windir).join("Fonts").join("segoeui.ttf"));
            candidates.push(PathBuf::from(&windir).join("Fonts").join("calibri.ttf"));
        }
        candidates.push(PathBuf::from(r"C:\Windows\Fonts\arial.ttf"));
        candidates.push(PathBuf::from(r"C:\Windows\Fonts\segoeui.ttf"));
        candidates.push(PathBuf::from(r"C:\Windows\Fonts\calibri.ttf"));
    } else {
        candidates.extend(
            [
                "/usr/share/fonts/truetype/msttcorefonts/arial.ttf",
                "/usr/share/fonts/msttcore/arial.ttf",
                "/usr/share/fonts/msttcorefonts/arial.ttf",
                "/usr/share/fonts/TTF/arial.ttf",
                "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
                "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // Fallback recursive scan for an exact `arial.ttf` on Linux.
    if !cfg!(windows) {
        return find_file_recursive(Path::new("/usr/share/fonts"), "arial.ttf");
    }
    None
}

fn find_file_recursive(dir: &Path, target_lower: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, target_lower) {
                return Some(found);
            }
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(target_lower))
        {
            return Some(path);
        }
    }
    None
}

/// Format a file path for FFmpeg's `drawtext=fontfile=...` filter option (escaping backslashes and `:`).
#[allow(dead_code)]
pub fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    raw.replace(':', "\\:").replace('\'', "\\'")
}

pub fn non_empty(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

pub fn should_generate(path: &Path, force: bool) -> bool {
    force || !non_empty(path)
}

pub fn run_ffmpeg(tools: &Tools, out: &Path, args: &[&OsStr]) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut cmd = Command::new(&tools.ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-v", "error", "-y"])
        .args(args)
        .arg(out)
        .stdin(Stdio::null());
    let output = cmd
        .output()
        .map_err(|e| format!("run ffmpeg for {}: {e}", out.display()))?;
    if !output.status.success() {
        let _ = fs::remove_file(out);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "ffmpeg failed for {} ({}):\n{}",
            out.display(),
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

pub fn run_mkvmerge(tools: &Tools, out: &Path, args: &[&OsStr]) -> Result<(), String> {
    let Some(mkvmerge) = tools.mkvmerge.as_deref() else {
        return Err("mkvmerge is not available".to_string());
    };
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut cmd = Command::new(mkvmerge);
    cmd.args(["-q", "-o"])
        .arg(out)
        .args(args)
        .stdin(Stdio::null());
    let output = cmd
        .output()
        .map_err(|e| format!("run mkvmerge for {}: {e}", out.display()))?;
    // mkvmerge exit code 1 means warnings (output still valid); >= 2 is a hard error.
    if matches!(output.status.code(), Some(0 | 1)) && non_empty(out) {
        return Ok(());
    }
    let _ = fs::remove_file(out);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "mkvmerge failed for {} ({}):\n{}{}",
        out.display(),
        output.status,
        stdout.trim(),
        stderr.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::escape_ffmpeg_filter_path;
    use std::path::Path;

    #[test]
    fn escapes_windows_paths_for_ffmpeg_filters() {
        let p = Path::new(r"C:\Windows\Fonts\arial.ttf");
        assert_eq!(escape_ffmpeg_filter_path(p), r"C\:/Windows/Fonts/arial.ttf");
        let q = Path::new("/usr/share/fonts/It's/arial.ttf");
        assert_eq!(
            escape_ffmpeg_filter_path(q),
            r"/usr/share/fonts/It\'s/arial.ttf"
        );
    }
}
