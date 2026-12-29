//! Stable-release auto-update against GitHub Releases (`pedronalis/rpv`), checking
//! `releases/latest` via web redirect first (avoiding API rate limits) with REST API fallback,
//! mandatory Ed25519 signature verification (`SHA256SUMS.txt.sig`), SHA-256 verification, and
//! native OS transport (WinHTTP on Windows, curl/wget on Linux).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const RELEASE_LATEST_URL: &str = "https://github.com/pedronalis/rpv/releases/latest";
pub const RELEASE_API_URL: &str = "https://api.github.com/repos/pedronalis/rpv/releases/latest";
const OFFICIAL_REPO_PATH: &str = "/pedronalis/rpv";
/// A release published while the player is closed shows on the next open after this much time.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(3600);

/// Pinned Ed25519 public key used to verify `SHA256SUMS.txt.sig` on official GitHub Releases.
/// Raw 32-byte hex: `73c371e22587d4103416de901f1d5bf10e1cad0c85d930ff29b06e1e301916e0`.
pub const RELEASE_SIGNING_PUBKEY: [u8; 32] = [
    0x73, 0xc3, 0x71, 0xe2, 0x25, 0x87, 0xd4, 0x10, 0x34, 0x16, 0xde, 0x90, 0x1f, 0x1d, 0x5b, 0xf1,
    0x0e, 0x1c, 0xad, 0x0c, 0x85, 0xd9, 0x30, 0xff, 0x29, 0xb0, 0x6e, 0x1e, 0x30, 0x19, 0x16, 0xe0,
];

/// Maximum accepted response body size for GitHub release JSON metadata (2 MiB).
pub const MAX_RELEASE_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Maximum accepted response body size for `SHA256SUMS.txt` (64 KiB).
pub const MAX_CHECKSUMS_BYTES: usize = 64 * 1024;
/// Maximum accepted response body size for `SHA256SUMS.txt.sig` (64 KiB; verified payload must be 64 bytes).
pub const MAX_SIGNATURE_BYTES: usize = 64 * 1024;
/// Maximum accepted release binary download size (512 MiB).
pub const MAX_ASSET_BYTES: usize = 512 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
#[cfg(not(windows))]
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const DISCOVER_MAX_ATTEMPTS: u32 = 3;
const DISCOVER_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);
const DOWNLOAD_MAX_ATTEMPTS: u32 = 4;
const DOWNLOAD_RETRY_BASE_DELAY: Duration = Duration::from_millis(300);

const CHECK_STATE_FILE: &str = "update-check.txt";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub checksums_url: Option<String>,
    pub checksums_sig_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateErrorKind {
    Network,
    Signature,
    Checksum,
    HttpStatus,
    Unsupported,
    Disk,
    Cancelled,
    Unknown,
}

#[derive(Clone, Debug)]
struct UpdateError {
    kind: UpdateErrorKind,
    detail: String,
}

impl UpdateError {
    fn new(kind: UpdateErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
    fn network(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::Network, detail)
    }
    fn signature(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::Signature, detail)
    }
    fn checksum(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::Checksum, detail)
    }
    fn http_status(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::HttpStatus, detail)
    }
    fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::Unsupported, detail)
    }
    fn disk(detail: impl Into<String>) -> Self {
        Self::new(UpdateErrorKind::Disk, detail)
    }
    fn cancelled() -> Self {
        Self::new(UpdateErrorKind::Cancelled, "update cancelled")
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading {
        version: String,
        percent: Option<u8>,
    },
    Installing {
        version: String,
    },
    Failed(UpdateErrorKind),
}

/// A locally verified replacement and its previous executable. Keep both
/// identities so a late failure cannot roll back another update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    path: PathBuf,
    previous: PathBuf,
    identities: [(u64, u64); 2],
    sha: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    ReadyToRelaunch(Replacement),
    Relaunched,
    OpenedBrowser,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    StatusChanged(Status),
    ReadyToRelaunch(Replacement),
    ReadyToExit,
}

#[derive(Clone, Default)]
struct CancelToken {
    cancelled: Arc<AtomicBool>,
    #[cfg(not(windows))]
    active_pid: Arc<Mutex<Option<u32>>>,
    #[cfg(windows)]
    active_handle: Arc<Mutex<Option<usize>>>,
}

impl CancelToken {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) -> bool {
        const SLICE: Duration = Duration::from_millis(25);
        let mut remaining = duration;
        while !remaining.is_zero() {
            if self.is_cancelled() {
                return false;
            }
            let step = remaining.min(SLICE);
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }
        !self.is_cancelled()
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        #[cfg(not(windows))]
        if let Ok(guard) = self.active_pid.lock()
            && let Some(pid) = *guard
            && pid > 0
            && pid <= i32::MAX as u32
        {
            // SAFETY: PID belongs to our un-reaped child process (zombie holds the PID until
            // cleared under this same lock before `child.wait()`). SIGKILL ensures stateless
            // curl/wget children exit immediately without hanging shutdown.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let Ok(mut guard) = self.active_handle.lock()
            && let Some(raw) = guard.take()
        {
            // Closing the active WinHTTP request handle aborts any blocking WinHttp* call immediately.
            win_http::close_raw_handle(raw as *mut std::ffi::c_void);
        }
    }

    #[cfg(not(windows))]
    fn set_pid(&self, pid: u32) {
        if let Ok(mut guard) = self.active_pid.lock() {
            *guard = Some(pid);
        }
        if self.is_cancelled() {
            self.cancel();
        }
    }

    #[cfg(not(windows))]
    fn clear_pid(&self) {
        if let Ok(mut guard) = self.active_pid.lock() {
            *guard = None;
        }
    }

    #[cfg(windows)]
    fn set_winhttp_handle(&self, handle: *mut std::ffi::c_void) -> bool {
        if let Ok(mut guard) = self.active_handle.lock() {
            if self.is_cancelled() {
                return false;
            }
            *guard = Some(handle as usize);
            true
        } else {
            false
        }
    }

    #[cfg(windows)]
    fn take_winhttp_handle(&self) -> Option<*mut std::ffi::c_void> {
        self.active_handle
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .map(|raw| raw as *mut std::ffi::c_void)
    }
}

#[cfg(any(test, debug_assertions))]
fn current_version_override() -> Option<String> {
    std::env::var("RPV_UPDATE_CURRENT")
        .ok()
        .map(|v| strip_v(&v).to_owned())
        .filter(|v| !v.is_empty())
}

#[cfg(not(any(test, debug_assertions)))]
fn current_version_override() -> Option<String> {
    None
}

/// Embedded release version (`RPV_VERSION` at build time), or `RPV_UPDATE_CURRENT` override
/// in debug/test builds. Returns `None` for local developer builds so background checks never
/// overwrite them.
pub fn current_version() -> Option<String> {
    if let Some(v) = current_version_override() {
        return Some(v);
    }
    let compiled = option_env!("RPV_RELEASE_VERSION").unwrap_or("");
    let trimmed = strip_v(compiled);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn strip_v(raw: &str) -> &str {
    raw.trim().trim_start_matches(['v', 'V'])
}

/// Parses numeric CalVer / SemVer tags (`2026.12.2`, `v2026.12.9`, `0.1.0`) and rejects
/// prerelease suffixes (`-beta`, `-rc.1`).
pub fn parse_version(raw: &str) -> Option<Vec<u32>> {
    let clean = strip_v(raw);
    if clean.is_empty() {
        return None;
    }
    let parts: Vec<&str> = clean.split('.').collect();
    if !(2..=4).contains(&parts.len()) {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for part in parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u32>().ok()?);
    }
    Some(nums)
}

fn version_epoch(parts: &[u32]) -> u8 {
    // Legacy CalVer tags used 2026+ as the major number; treat SemVer 0.x..1999.x as the newer epoch.
    if parts[0] >= 2000 { 0 } else { 1 }
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(a), Some(b)) = (parse_version(current), parse_version(candidate)) else {
        return false;
    };
    let (ea, eb) = (version_epoch(&a), version_epoch(&b));
    if eb != ea {
        return eb > ea;
    }
    let len = a.len().max(b.len());
    for i in 0..len {
        let va = *a.get(i).unwrap_or(&0);
        let vb = *b.get(i).unwrap_or(&0);
        if vb != va {
            return vb > va;
        }
    }
    false
}

/// Target release asset name for this OS.
pub fn platform_asset_name() -> &'static str {
    if cfg!(windows) {
        "rpv-setup.exe"
    } else {
        "rpv-x86_64.AppImage"
    }
}

#[cfg(any(test, debug_assertions))]
fn api_url_override() -> Option<String> {
    std::env::var("RPV_UPDATE_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(not(any(test, debug_assertions)))]
fn api_url_override() -> Option<String> {
    None
}

#[cfg(any(test, debug_assertions))]
fn decode_hex_32(hex: &str) -> Result<[u8; 32], String> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid RPV_UPDATE_PUBKEY: expected 64 hex characters".into());
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
            .map_err(|_| "invalid RPV_UPDATE_PUBKEY hex".to_owned())?;
    }
    Ok(out)
}

#[cfg(any(test, debug_assertions))]
fn signing_pubkey() -> Result<[u8; 32], String> {
    if let Ok(raw) = std::env::var("RPV_UPDATE_PUBKEY") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return decode_hex_32(trimmed);
        }
    }
    Ok(RELEASE_SIGNING_PUBKEY)
}

#[cfg(not(any(test, debug_assertions)))]
fn signing_pubkey() -> Result<[u8; 32], String> {
    Ok(RELEASE_SIGNING_PUBKEY)
}

fn latest_endpoint() -> (String, bool) {
    match api_url_override() {
        Some(url) => (url, true),
        None => (RELEASE_LATEST_URL.to_owned(), false),
    }
}

fn split_scheme_authority_path(url: &str, allow_localhost: bool) -> Option<(&str, &str, &str)> {
    if validate_url(url, allow_localhost).is_err() {
        return None;
    }
    let clean = url.split(['?', '#']).next()?;
    let (scheme, rest) = if let Some(r) = clean.strip_prefix("https://") {
        ("https", r)
    } else if allow_localhost && let Some(r) = clean.strip_prefix("http://") {
        ("http", r)
    } else {
        return None;
    };
    let (authority, path_rest) = rest.split_once('/')?;
    if !allow_localhost {
        let host = authority.split_once(':').map_or(authority, |(h, _)| h);
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
    }
    Some((scheme, authority, path_rest))
}

fn is_valid_release_tag_segment(tag: &str) -> bool {
    !tag.is_empty()
        && tag != "."
        && tag != ".."
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

fn parse_release_redirect_url(url: &str, allow_localhost: bool) -> Option<(String, String)> {
    let (scheme, authority, path_rest) = split_scheme_authority_path(url, allow_localhost)?;
    let (repo_prefix, tag) = if let Some((pfx, t)) = path_rest.split_once("/releases/tag/") {
        (format!("/{pfx}"), t)
    } else if allow_localhost && let Some(t) = path_rest.strip_prefix("releases/tag/") {
        (String::new(), t)
    } else {
        return None;
    };
    if !is_valid_release_tag_segment(tag) {
        return None;
    }
    if !allow_localhost {
        if !repo_prefix.eq_ignore_ascii_case(OFFICIAL_REPO_PATH) {
            return None;
        }
        return Some((
            format!("https://github.com{OFFICIAL_REPO_PATH}"),
            tag.to_owned(),
        ));
    }
    Some((
        format!("{scheme}://{authority}{repo_prefix}"),
        tag.to_owned(),
    ))
}

fn is_releases_index_url(url: &str, allow_localhost: bool) -> bool {
    let Some((_scheme, _authority, path_rest)) = split_scheme_authority_path(url, allow_localhost)
    else {
        return false;
    };
    let trimmed = path_rest.trim_end_matches('/');
    if !allow_localhost {
        format!("/{trimmed}").eq_ignore_ascii_case(&format!("{OFFICIAL_REPO_PATH}/releases"))
    } else {
        trimmed == "releases" || trimmed.ends_with("/releases")
    }
}

fn build_release_from_redirect(
    repo_base: &str,
    tag: &str,
    asset_name: &str,
    allow_localhost: bool,
) -> Result<Release, String> {
    if parse_version(tag).is_none() {
        return Err(format!("unsupported version tag: {tag}"));
    }
    let html_url = format!("{repo_base}/releases/tag/{tag}");
    let asset_url = format!("{repo_base}/releases/download/{tag}/{asset_name}");
    let checksums_url = format!("{repo_base}/releases/download/{tag}/SHA256SUMS.txt");
    let checksums_sig_url = format!("{repo_base}/releases/download/{tag}/SHA256SUMS.txt.sig");
    validate_url(&html_url, allow_localhost)?;
    validate_url(&asset_url, allow_localhost)?;
    validate_url(&checksums_url, allow_localhost)?;
    validate_url(&checksums_sig_url, allow_localhost)?;
    Ok(Release {
        version: strip_v(tag).to_owned(),
        tag: tag.to_owned(),
        html_url,
        asset_name: asset_name.to_owned(),
        asset_url,
        asset_size: 0,
        checksums_url: Some(checksums_url),
        checksums_sig_url: Some(checksums_sig_url),
    })
}

fn is_valid_ascii_url_chars(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| (0x21..=0x7E).contains(&b) && b != b'\\')
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
    {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// Resolves an HTTP `Location` header against `current_url`, rejecting unsupported schemes,
/// backslashes, non-ASCII, and control characters. Callers must still pass the result through `validate_url()`.
pub fn resolve_redirect_url(current_url: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if !is_valid_ascii_url_chars(loc) {
        return Err("invalid redirect Location header".into());
    }
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Ok(loc.to_owned());
    }
    let (scheme, rest) = if let Some(r) = current_url.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = current_url.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err("invalid current URL scheme".into());
    };
    if let Some(after_slashes) = loc.strip_prefix("//") {
        return Ok(format!("{scheme}://{after_slashes}"));
    }
    if loc.starts_with('/') {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('\\') {
            return Err("invalid current URL authority".into());
        }
        return Ok(format!("{scheme}://{authority}{loc}"));
    }
    Err("unsupported redirect Location".into())
}

/// Enforces HTTPS on official GitHub hosts; `http://127.0.0.1` / `localhost` / `[::1]` only under test override.
pub fn validate_url(url: &str, allow_localhost: bool) -> Result<(), String> {
    if !is_valid_ascii_url_chars(url) {
        return Err("invalid update URL".into());
    }
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if allow_localhost && let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("update URL must use https://".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid update URL host".into());
    }
    if is_https {
        if authority.contains('[') || authority.contains(']') {
            return Err("invalid HTTPS host syntax".into());
        }
        let (host_raw, port_opt) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if let Some(p) = port_opt {
            let port: u16 = p
                .parse()
                .map_err(|_| "invalid HTTPS update port".to_owned())?;
            if port != 443 {
                return Err(format!("untrusted HTTPS port: {port}"));
            }
        }
        let lower = host_raw.to_ascii_lowercase();
        if !is_valid_dns_hostname(&lower) {
            return Err(format!("invalid update host: {lower}"));
        }
        let ok = lower == "api.github.com"
            || lower == "github.com"
            || lower.ends_with(".github.com")
            || lower.ends_with(".githubusercontent.com");
        if ok {
            return Ok(());
        }
        return Err(format!("untrusted update host: {lower}"));
    }
    // Localhost test override (`http://127.0.0.1[:port]`, `http://localhost[:port]`, `http://[::1][:port]`).
    let (host_raw, port_opt) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err("invalid IPv6 host".into());
        };
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err("invalid IPv6 authority suffix".into());
        };
        (ipv6, port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return Err("invalid localhost authority".into());
        }
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(p) = port_opt {
        let port: u16 = p.parse().map_err(|_| "invalid localhost port".to_owned())?;
        if port == 0 {
            return Err("invalid localhost port".into());
        }
    }
    let lower = host_raw.to_ascii_lowercase();
    if lower == "127.0.0.1" || lower == "localhost" || lower == "::1" {
        Ok(())
    } else {
        Err(format!("http:// allowed only on localhost: {lower}"))
    }
}

// ---------------------------------------------------------------------------
// Minimal recursive-descent JSON parser for GitHub release payloads
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        let Json::Obj(entries) = self else {
            return None;
        };
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub(crate) fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

#[cfg(unix)]
pub(crate) fn parse_json(input: &str) -> Result<Json, String> {
    let mut parser = JsonParser::new(input);
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing characters in json".into());
    }
    Ok(val)
}

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            src: input,
            bytes: input.as_bytes(),
            pos: 0,
        }
    }
    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }
    fn parse_value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 64 {
            return Err("json nesting too deep".into());
        }
        match self.peek() {
            Some(b'{') => self.parse_obj(depth),
            Some(b'[') => self.parse_arr(depth),
            Some(b'"') => self.parse_str().map(Json::Str),
            Some(b't') => self.expect_lit(b"true").map(|()| Json::Bool(true)),
            Some(b'f') => self.expect_lit(b"false").map(|()| Json::Bool(false)),
            Some(b'n') => self.expect_lit(b"null").map(|()| Json::Null),
            Some(b) if b == b'-' || b.is_ascii_digit() => self.parse_num(),
            _ => Err("unexpected token in json".into()),
        }
    }
    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("invalid literal in json".into())
        }
    }
    fn parse_num(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("invalid number in json".into());
        }
        let int_end = self.pos;
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if is_float || self.bytes[start] == b'-' {
            return Ok(Json::Num(0));
        }
        Ok(Json::Num(
            self.src[start..int_end].parse::<u64>().unwrap_or(0),
        ))
    }
    fn parse_str(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let chunk_start = self.pos;
            while let Some(&b) = self.bytes.get(self.pos) {
                if b == b'"' || b == b'\\' {
                    break;
                }
                if b < 0x20 {
                    return Err("unescaped control character in json string".into());
                }
                self.pos += 1;
            }
            if self.pos > chunk_start {
                out.push_str(&self.src[chunk_start..self.pos]);
            }
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            // Escape sequence (`\`).
            self.pos += 1;
            let esc = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "unterminated escape".to_owned())?;
            self.pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let code = self.read_hex4()?;
                    if (0xD800..=0xDBFF).contains(&code) {
                        if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                            return Err("unpaired high UTF-16 surrogate in json".into());
                        }
                        self.pos += 2;
                        let low = self.read_hex4()?;
                        if !(0xDC00..=0xDFFF).contains(&low) {
                            return Err("invalid low UTF-16 surrogate in json".into());
                        }
                        let combined = 0x10000
                            + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                        let c = char::from_u32(combined)
                            .ok_or_else(|| "invalid unicode scalar in json".to_owned())?;
                        out.push(c);
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        return Err("unpaired low UTF-16 surrogate in json".into());
                    } else {
                        let c = char::from_u32(u32::from(code))
                            .ok_or_else(|| "invalid unicode escape in json".to_owned())?;
                        out.push(c);
                    }
                }
                _ => return Err("invalid escape".into()),
            }
        }
        Err("unterminated string".into())
    }
    fn read_hex4(&mut self) -> Result<u16, String> {
        let bytes = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\u escape".to_owned())?;
        if !bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err("invalid hex escape".into());
        }
        let s = &self.src[self.pos..self.pos + 4];
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| "invalid hex escape".to_owned())
    }
    fn parse_arr(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err("expected ',' or ']'".into()),
            }
        }
    }
    fn parse_obj(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_str()?;
            if self.peek() != Some(b':') {
                return Err("expected ':'".into());
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            entries.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                _ => return Err("expected ',' or '}'".into()),
            }
        }
    }
}

/// Parses a GitHub `releases/latest` JSON document for `asset_name`.
pub fn parse_release_json(json: &str, asset_name: &str) -> Result<Release, String> {
    parse_release_json_with(json, asset_name, api_url_override().is_some())
}

pub fn parse_release_json_with(
    json: &str,
    asset_name: &str,
    allow_localhost: bool,
) -> Result<Release, String> {
    let mut parser = JsonParser::new(json);
    let root = parser.parse_value(0)?;
    if parser.peek().is_some() {
        return Err("trailing characters after json document".into());
    }
    if root.get("draft").and_then(Json::as_bool) == Some(true) {
        return Err("release is draft".into());
    }
    if root.get("prerelease").and_then(Json::as_bool) == Some(true) {
        return Err("release is prerelease".into());
    }
    let tag = root
        .get("tag_name")
        .and_then(Json::as_str)
        .ok_or_else(|| "missing tag_name".to_owned())?
        .trim()
        .to_owned();
    if parse_version(&tag).is_none() {
        return Err(format!("unsupported version tag: {tag}"));
    }
    let html_url = root
        .get("html_url")
        .and_then(Json::as_str)
        .ok_or_else(|| "missing html_url".to_owned())?
        .trim()
        .to_owned();
    validate_url(&html_url, allow_localhost)?;

    let assets = root
        .get("assets")
        .and_then(Json::as_array)
        .ok_or_else(|| "missing assets".to_owned())?;
    let mut found: Option<(String, u64)> = None;
    let mut checksums_url: Option<String> = None;
    let mut checksums_sig_url: Option<String> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Json::as_str) else {
            continue;
        };
        let Some(dl) = asset.get("browser_download_url").and_then(Json::as_str) else {
            continue;
        };
        if name == asset_name && found.is_none() {
            let size = asset.get("size").and_then(Json::as_u64).unwrap_or(0);
            found = Some((dl.trim().to_owned(), size));
        } else if name.eq_ignore_ascii_case("sha256sums.txt") && checksums_url.is_none() {
            checksums_url = Some(dl.trim().to_owned());
        } else if name.eq_ignore_ascii_case("sha256sums.txt.sig") && checksums_sig_url.is_none() {
            checksums_sig_url = Some(dl.trim().to_owned());
        }
    }
    let (asset_url, asset_size) =
        found.ok_or_else(|| format!("release missing asset {asset_name}"))?;
    validate_url(&asset_url, allow_localhost)?;
    if let Some(url) = &checksums_url {
        validate_url(url, allow_localhost)?;
    }
    if let Some(url) = &checksums_sig_url {
        validate_url(url, allow_localhost)?;
    }
    Ok(Release {
        version: strip_v(&tag).to_owned(),
        tag,
        html_url,
        asset_name: asset_name.to_owned(),
        asset_url,
        asset_size,
        checksums_url,
        checksums_sig_url,
    })
}

// ---------------------------------------------------------------------------
// Incremental FIPS 180-4 SHA-256 for streaming file verification
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }
    fn compress(h: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = *h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }
    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            Self::compress(&mut self.h, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }
    fn finish_hex(mut self) -> String {
        let bits = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let zeros = [0u8; 64];
            let pad = 64 - self.buf_len;
            self.buf[self.buf_len..].copy_from_slice(&zeros[..pad]);
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);
        let mut hex = String::with_capacity(64);
        for word in self.h {
            for byte in word.to_be_bytes() {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                hex.push(HEX[(byte >> 4) as usize] as char);
                hex.push(HEX[(byte & 0xf) as usize] as char);
            }
        }
        hex
    }
}

fn sha256_reader(reader: &mut impl Read) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("sha256: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish_hex())
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    sha256_reader(&mut file).map_err(|e| format!("{}: {e}", path.display()))
}

/// Optional signed version binding header (`# rpv-version: <ver>`) embedded in `SHA256SUMS.txt`.
pub fn parse_signed_checksums_version(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if let Some(rest) = line.strip_prefix("# rpv-version:") {
            let v = strip_v(rest);
            if !v.is_empty() && parse_version(v).is_some() {
                return Some(v.to_owned());
            }
        }
    }
    None
}

/// Verifies a raw 64-byte RFC 8032 Ed25519 signature (`SHA256SUMS.txt.sig`) over `sums_bytes`
/// before returning the validated UTF-8 `SHA256SUMS.txt` content.
pub fn verify_signed_checksums(
    pubkey: &[u8; 32],
    sums_bytes: &[u8],
    sig_bytes: &[u8],
) -> Result<String, String> {
    let sig: [u8; 64] = sig_bytes.try_into().map_err(|_| {
        format!(
            "invalid SHA256SUMS.txt.sig length: {} (expected 64 raw bytes)",
            sig_bytes.len()
        )
    })?;
    if !crate::ed25519::verify(pubkey, sums_bytes, &sig) {
        return Err("SHA256SUMS.txt signature verification failed".into());
    }
    String::from_utf8(sums_bytes.to_vec()).map_err(|_| "SHA256SUMS is not UTF-8".to_owned())
}

/// Parses `<sha256>  <file>` lines (also `*<file>` or `<dir>/<file>`) matching `asset_name`.
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let target = rest.trim_start().trim_start_matches('*');
        let base = target.rsplit(['/', '\\']).next().unwrap_or("");
        if base == asset_name {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Throttle & ETag state (`update-check.txt` beside `posicoes.tsv`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CheckState {
    last_secs: Option<u64>,
    etag: Option<String>,
    up_to_date_version: Option<String>,
}

fn sanitize_etag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn parse_check_state(raw: &str) -> CheckState {
    let mut state = CheckState::default();
    let mut lines = raw.lines();
    if let Some(first) = lines.next() {
        state.last_secs = first
            .trim_start_matches('\u{feff}')
            .trim()
            .parse::<u64>()
            .ok();
    }
    for line in lines {
        let line = line.trim();
        if let Some(val) = line.strip_prefix("etag=") {
            state.etag = sanitize_etag(val);
        } else if let Some(val) = line.strip_prefix("version=") {
            let v = strip_v(val);
            if !v.is_empty() && !v.bytes().any(|b| b.is_ascii_control()) {
                state.up_to_date_version = Some(v.to_owned());
            }
        }
    }
    state
}

fn format_check_state(
    now_secs: u64,
    etag: Option<&str>,
    up_to_date_version: Option<&str>,
) -> String {
    let mut out = format!("{now_secs}\n");
    if let (Some(tag), Some(ver)) = (etag.and_then(sanitize_etag), up_to_date_version) {
        let clean_ver = strip_v(ver);
        if !clean_ver.is_empty() {
            out.push_str("etag=");
            out.push_str(&tag);
            out.push('\n');
            out.push_str("version=");
            out.push_str(clean_ver);
            out.push('\n');
        }
    }
    out
}

fn check_state_path() -> Option<PathBuf> {
    crate::controls::state_path()
        .parent()
        .map(|p| p.join(CHECK_STATE_FILE))
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Returns `true` if `CHECK_INTERVAL` has elapsed since `last_secs`, or if the system clock
/// jumped backward (`now_secs < last_secs`) so auto-check never stalls indefinitely.
pub fn check_due(last_secs: u64, now_secs: u64) -> bool {
    now_secs < last_secs || now_secs - last_secs >= CHECK_INTERVAL.as_secs()
}

pub fn should_auto_check(now_secs: u64) -> bool {
    if api_url_override().is_some() {
        return true;
    }
    let Some(path) = check_state_path() else {
        return true;
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return true;
    };
    let state = parse_check_state(&raw);
    let Some(last) = state.last_secs else {
        return true;
    };
    check_due(last, now_secs)
}

fn load_check_state() -> CheckState {
    let Some(path) = check_state_path() else {
        return CheckState::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return CheckState::default();
    };
    parse_check_state(&raw)
}

fn save_check_state(now_secs: u64, etag: Option<&str>, up_to_date_version: Option<&str>) {
    let Some(path) = check_state_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".update-check-{}-{seq}.tmp", std::process::id()));
    let body = format_check_state(now_secs, etag, up_to_date_version);
    let res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        drop(f);
        crate::settings::atomic_rename(&tmp, &path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------------------
// Native OS HTTPS transport (Linux: curl/wget, Windows: winhttp.dll)
// ---------------------------------------------------------------------------

fn user_agent() -> String {
    match current_version() {
        Some(v) => format!("rpv/{v}"),
        None => "rpv/dev".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RedirectAction {
    Follow,
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpStartInfo {
    status: u16,
    content_length: Option<u64>,
    content_range: Option<String>,
    etag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResumePlan {
    ResetToZero { total: Option<u64> },
    AppendFrom { offset: u64, total: Option<u64> },
    AlreadyComplete { total: u64 },
    Reject(String),
}

fn parse_http_status_code(detail: &str) -> Option<u16> {
    let rest = detail.strip_prefix("HTTP ")?;
    rest.split_whitespace().next()?.parse::<u16>().ok()
}

fn is_retryable_error(err: &UpdateError) -> bool {
    match err.kind {
        UpdateErrorKind::Network => true,
        UpdateErrorKind::HttpStatus => matches!(
            parse_http_status_code(&err.detail),
            Some(408 | 429 | 500 | 502 | 503 | 504)
        ),
        UpdateErrorKind::Signature
        | UpdateErrorKind::Checksum
        | UpdateErrorKind::Unsupported
        | UpdateErrorKind::Disk
        | UpdateErrorKind::Cancelled
        | UpdateErrorKind::Unknown => false,
    }
}

fn retry_transient<T>(
    max_attempts: u32,
    base_delay: Duration,
    cancel: &CancelToken,
    mut op: impl FnMut(u32) -> Result<T, UpdateError>,
) -> Result<T, UpdateError> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        if cancel.is_cancelled() {
            return Err(UpdateError::cancelled());
        }
        match op(attempt) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if cancel.is_cancelled() || e.kind == UpdateErrorKind::Cancelled {
                    return Err(UpdateError::cancelled());
                }
                if attempt + 1 >= attempts || !is_retryable_error(&e) {
                    return Err(e);
                }
                let delay = base_delay.saturating_mul(1u32 << attempt.min(6));
                if !cancel.sleep(delay) {
                    return Err(UpdateError::cancelled());
                }
            }
        }
    }
    Err(UpdateError::network("retry exhausted"))
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    if let Some(t) = total
        && end >= t
    {
        return None;
    }
    Some((start, Some(end), total))
}

fn parse_unsatisfied_range_total(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    if range_part.trim() != "*" {
        return None;
    }
    total_part.trim().parse::<u64>().ok()
}

fn has_range_header(headers: &[String]) -> bool {
    headers
        .iter()
        .any(|h| h.trim_start().len() >= 6 && h.trim_start()[..6].eq_ignore_ascii_case("range:"))
}

#[cfg(not(windows))]
fn strip_range_headers(headers: &[String]) -> Vec<String> {
    headers
        .iter()
        .filter(|h| {
            let trimmed = h.trim_start();
            let is_range = trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("range:");
            let is_if_range = trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case("if-range:");
            !is_range && !is_if_range
        })
        .cloned()
        .collect()
}

fn plan_resume(
    requested_offset: u64,
    info: &HttpStartInfo,
    expected_size: u64,
    limit: usize,
) -> ResumePlan {
    let limit_u64 = limit as u64;
    if requested_offset == 0 {
        return match info.status {
            200 => {
                if let Some(cl) = info.content_length
                    && cl > limit_u64
                {
                    return ResumePlan::Reject(format!("response exceeds limit ({limit} bytes)"));
                }
                ResumePlan::ResetToZero {
                    total: info.content_length.filter(|&v| v > 0),
                }
            }
            other => ResumePlan::Reject(format!("unexpected HTTP {other}")),
        };
    }

    match info.status {
        200 => {
            if let Some(cl) = info.content_length
                && cl > limit_u64
            {
                return ResumePlan::Reject(format!("response exceeds limit ({limit} bytes)"));
            }
            ResumePlan::ResetToZero {
                total: info.content_length.filter(|&v| v > 0),
            }
        }
        206 => {
            let Some(ref raw_cr) = info.content_range else {
                return ResumePlan::Reject("HTTP 206 missing Content-Range header".to_owned());
            };
            let Some((start, Some(end), total)) = parse_content_range(raw_cr) else {
                return ResumePlan::Reject(format!("invalid Content-Range header: {raw_cr}"));
            };
            if start != requested_offset {
                return ResumePlan::Reject(format!(
                    "Content-Range start {start} does not match requested offset {requested_offset}"
                ));
            }
            let Some(end_excl) = end.checked_add(1) else {
                return ResumePlan::Reject("Content-Range end overflow".to_owned());
            };
            if end_excl > limit_u64 {
                return ResumePlan::Reject(format!("response exceeds limit ({limit} bytes)"));
            }
            let Some(slice_len) = end_excl.checked_sub(start) else {
                return ResumePlan::Reject("Content-Range length overflow".to_owned());
            };
            if let Some(cl) = info.content_length
                && cl != slice_len
            {
                return ResumePlan::Reject(format!(
                    "Content-Length {cl} does not match Content-Range length {slice_len}"
                ));
            }
            if let Some(t) = total {
                if t > limit_u64 {
                    return ResumePlan::Reject(format!("response exceeds limit ({limit} bytes)"));
                }
                if expected_size > 0 && t != expected_size {
                    return ResumePlan::Reject(format!(
                        "Content-Range total {t} does not match expected size {expected_size}"
                    ));
                }
            }
            ResumePlan::AppendFrom {
                offset: requested_offset,
                total,
            }
        }
        416 => {
            let Some(ref raw_cr) = info.content_range else {
                return ResumePlan::Reject("HTTP 416 missing Content-Range header".to_owned());
            };
            let Some(total) = parse_unsatisfied_range_total(raw_cr) else {
                return ResumePlan::Reject(format!("invalid HTTP 416 Content-Range: {raw_cr}"));
            };
            if total == 0 || total != requested_offset {
                return ResumePlan::Reject(format!(
                    "HTTP 416 total {total} does not match requested offset {requested_offset}"
                ));
            }
            if total > limit_u64 {
                return ResumePlan::Reject(format!("response exceeds limit ({limit} bytes)"));
            }
            if expected_size > 0 && total != expected_size {
                return ResumePlan::Reject(format!(
                    "HTTP 416 total {total} does not match expected size {expected_size}"
                ));
            }
            ResumePlan::AlreadyComplete { total }
        }
        other => ResumePlan::Reject(format!("HTTP {other}")),
    }
}

#[cfg(not(windows))]
#[derive(Debug)]
struct HttpHead {
    status: u16,
    reason: String,
    location: Option<String>,
    etag: Option<String>,
    content_length: Option<u64>,
    content_range: Option<String>,
}

#[cfg(not(windows))]
#[derive(Debug)]
enum HopOutcome {
    Done { etag: Option<String> },
    NotModified,
    Redirect(String),
}

#[cfg(not(windows))]
#[derive(Debug, PartialEq, Eq)]
enum UnixFetchOutcome {
    Done { etag: Option<String> },
    NotModified,
    Redirected(String),
}

enum ConditionalResponse {
    NotModified,
    Redirected(String),
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
    },
}

#[cfg(not(windows))]
fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len() {
        if buf[i..].starts_with(b"\r\n\r\n") {
            return Some((i, i + 4));
        }
        if buf[i..].starts_with(b"\n\n") {
            return Some((i, i + 2));
        }
    }
    None
}

#[cfg(not(windows))]
fn parse_http_head(raw: &[u8]) -> Result<HttpHead, String> {
    let text =
        std::str::from_utf8(raw).map_err(|_| "HTTP response header is not UTF-8".to_owned())?;
    let mut lines = text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| "missing HTTP status line".to_owned())?
        .trim();
    let mut parts = status_line.splitn(3, ' ');
    let proto = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/") {
        return Err(format!("invalid HTTP status line: {status_line}"));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid HTTP status code: {status_line}"))?;
    let reason = parts.next().unwrap_or("").trim().to_owned();

    let mut location = None;
    let mut etag = None;
    let mut content_length = None;
    let mut content_range = None;
    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("location") && location.is_none() {
            location = Some(val.to_owned());
        } else if name.eq_ignore_ascii_case("etag") && etag.is_none() {
            etag = sanitize_etag(val);
        } else if name.eq_ignore_ascii_case("content-length") && content_length.is_none() {
            content_length = val.parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("content-range") && content_range.is_none() {
            content_range = (!val.is_empty()).then(|| val.to_owned());
        }
    }
    Ok(HttpHead {
        status,
        reason,
        location,
        etag,
        content_length,
        content_range,
    })
}

#[cfg(not(windows))]
fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

#[cfg(not(windows))]
fn read_curl_headers(
    stdout: &mut impl Read,
    buf: &mut Vec<u8>,
) -> Result<(HttpHead, Vec<u8>), String> {
    let mut chunk = [0u8; 4096];
    loop {
        while let Some((head_end, body_start)) = find_header_end(buf) {
            let head = parse_http_head(&buf[..head_end])?;
            let tail = buf.split_off(body_start);
            // Skip 1xx interim responses and HTTPS proxy CONNECT tunnels.
            let is_interim = (100..200).contains(&head.status)
                || (head.status == 200
                    && head.reason.eq_ignore_ascii_case("connection established"));
            if is_interim {
                *buf = tail;
                continue;
            }
            return Ok((head, tail));
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err("HTTP response headers too large".into());
        }
        let n = stdout
            .read(&mut chunk)
            .map_err(|e| format!("curl read: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while reading HTTP headers".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(not(windows))]
fn parse_wget_stderr(stderr: &str) -> (Option<u16>, Option<String>, Option<String>) {
    let mut status: Option<u16> = None;
    let mut location: Option<String> = None;
    let mut etag: Option<String> = None;
    for raw_line in stderr.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("HTTP response ") {
            if let Some(code) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                status = Some(code);
            }
        } else if let Some(rest) = line.strip_prefix("HTTP ERROR response ") {
            if let Some(code) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                status = Some(code);
            }
        } else if line.starts_with("HTTP/") {
            if let Some(code) = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()) {
                status = Some(code);
            }
        } else if let Some(rest) = line.strip_prefix("URL '") {
            if let Some((target, after)) = rest.split_once("' not followed") {
                let _ = after;
                if !target.is_empty() {
                    location = Some(target.to_owned());
                }
            }
        } else if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("location") {
                let target = v.split_whitespace().next().unwrap_or("");
                if !target.is_empty() {
                    location = Some(target.to_owned());
                }
            } else if key.eq_ignore_ascii_case("etag") && etag.is_none() {
                etag = sanitize_etag(v);
            }
        }
    }
    (status, location, etag)
}

#[cfg(not(windows))]
fn kill_and_reap(child: &mut std::process::Child, cancel: &CancelToken) {
    let _ = child.kill();
    cancel.clear_pid();
    let _ = child.wait();
}

#[cfg(not(windows))]
fn reap_child(
    child: &mut std::process::Child,
    cancel: &CancelToken,
) -> std::io::Result<std::process::ExitStatus> {
    cancel.clear_pid();
    child.wait()
}

#[cfg(not(windows))]
enum HttpEvent<'a> {
    Start(HttpStartInfo),
    Chunk(&'a [u8]),
}

#[cfg(not(windows))]
fn fetch_hop_curl_strict(
    url: &str,
    max_bytes: Option<usize>,
    max_time_secs: &str,
    extra_headers: &[String],
    allow_localhost: bool,
    cancel: &CancelToken,
    on_event: &mut impl FnMut(HttpEvent<'_>) -> Result<(), UpdateError>,
) -> Result<Option<HopOutcome>, UpdateError> {
    if cancel.is_cancelled() {
        return Err(UpdateError::cancelled());
    }
    let ua = user_agent();
    let mut curl = Command::new("curl");
    curl.args([
        "-sS",
        "-g",
        "-i",
        "--max-redirs",
        "0",
        "--connect-timeout",
        "10",
        "--max-time",
        max_time_secs,
        "-A",
        &ua,
    ]);
    for hdr in extra_headers {
        curl.args(["-H", hdr]);
    }
    if !allow_localhost {
        curl.args(["--proto", "=https", "--tlsv1.2"]);
    }
    curl.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match curl.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(UpdateError::network(format!("curl: {e}"))),
    };
    cancel.set_pid(child.id());

    let mut stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            kill_and_reap(&mut child, cancel);
            return Err(UpdateError::network("curl stdout unavailable"));
        }
    };
    let mut head_buf = Vec::new();
    let (head, initial_body) = match read_curl_headers(&mut stdout, &mut head_buf) {
        Ok(v) => v,
        Err(e) => {
            kill_and_reap(&mut child, cancel);
            if cancel.is_cancelled() {
                return Err(UpdateError::cancelled());
            }
            let mut err_buf = String::new();
            if let Some(mut se) = child.stderr.take() {
                let _ = se.read_to_string(&mut err_buf);
            }
            let detail = err_buf.trim();
            return Err(UpdateError::network(if detail.is_empty() {
                e
            } else {
                format!("curl failed: {detail}")
            }));
        }
    };

    if is_redirect_status(head.status) {
        kill_and_reap(&mut child, cancel);
        let loc = head.location.ok_or_else(|| {
            UpdateError::http_status(format!("HTTP {} missing Location header", head.status))
        })?;
        return Ok(Some(HopOutcome::Redirect(loc)));
    }
    if head.status == 304 {
        kill_and_reap(&mut child, cancel);
        return Ok(Some(HopOutcome::NotModified));
    }
    let has_range = has_range_header(extra_headers);
    let accepted_status = head.status == 200 || (has_range && matches!(head.status, 206 | 416));
    if !accepted_status {
        kill_and_reap(&mut child, cancel);
        return Err(UpdateError::http_status(format!("HTTP {}", head.status)));
    }
    if head.status != 416
        && let (Some(limit), Some(cl)) = (max_bytes, head.content_length)
        && cl > limit as u64
    {
        kill_and_reap(&mut child, cancel);
        return Err(UpdateError::http_status(format!(
            "response exceeds limit ({limit} bytes)"
        )));
    }

    let start_info = HttpStartInfo {
        status: head.status,
        content_length: head.content_length,
        content_range: head.content_range.clone(),
        etag: head.etag.clone(),
    };
    if let Err(e) = on_event(HttpEvent::Start(start_info)) {
        kill_and_reap(&mut child, cancel);
        return Err(e);
    }
    if head.status == 416 {
        kill_and_reap(&mut child, cancel);
        return Ok(Some(HopOutcome::Done { etag: head.etag }));
    }
    let mut total: usize = 0;
    let mut deliver = |data: &[u8]| -> Result<(), UpdateError> {
        if cancel.is_cancelled() {
            return Err(UpdateError::cancelled());
        }
        if data.is_empty() {
            return Ok(());
        }
        let next = total
            .checked_add(data.len())
            .ok_or_else(|| UpdateError::http_status("response size overflow"))?;
        if let Some(limit) = max_bytes
            && next > limit
        {
            return Err(UpdateError::http_status(format!(
                "response exceeds limit ({limit} bytes)"
            )));
        }
        on_event(HttpEvent::Chunk(data))?;
        total = next;
        Ok(())
    };

    if let Err(e) = deliver(&initial_body) {
        kill_and_reap(&mut child, cancel);
        return Err(e);
    }

    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            kill_and_reap(&mut child, cancel);
            return Err(UpdateError::cancelled());
        }
        let n = match stdout.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                kill_and_reap(&mut child, cancel);
                if cancel.is_cancelled() {
                    return Err(UpdateError::cancelled());
                }
                return Err(UpdateError::network(format!("curl read: {e}")));
            }
        };
        if n == 0 {
            break;
        }
        if let Err(e) = deliver(&buf[..n]) {
            kill_and_reap(&mut child, cancel);
            return Err(e);
        }
    }

    let exit = reap_child(&mut child, cancel)
        .map_err(|e| UpdateError::network(format!("curl wait: {e}")))?;
    if cancel.is_cancelled() {
        return Err(UpdateError::cancelled());
    }
    if !exit.success() {
        let mut err_buf = String::new();
        if let Some(mut se) = child.stderr.take() {
            let _ = se.read_to_string(&mut err_buf);
        }
        return Err(UpdateError::network(format!(
            "curl failed ({exit}): {}",
            err_buf.trim()
        )));
    }
    Ok(Some(HopOutcome::Done { etag: head.etag }))
}

#[cfg(not(windows))]
fn fetch_hop_wget(
    url: &str,
    max_bytes: Option<usize>,
    timeout_secs: &str,
    extra_headers: &[String],
    allow_localhost: bool,
    cancel: &CancelToken,
    on_event: &mut impl FnMut(HttpEvent<'_>) -> Result<(), UpdateError>,
) -> Result<HopOutcome, UpdateError> {
    if cancel.is_cancelled() {
        return Err(UpdateError::cancelled());
    }
    let ua = user_agent();
    let mut wget = Command::new("wget");
    wget.args([
        "-S",
        "-O-",
        "--max-redirect=0",
        "--tries=1",
        &format!("--timeout={timeout_secs}"),
        "-U",
        &ua,
    ]);
    for hdr in extra_headers {
        wget.arg(format!("--header={hdr}"));
    }
    if !allow_localhost {
        wget.args(["--https-only", "--secure-protocol=TLSv1_2"]);
    }
    wget.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = wget
        .spawn()
        .map_err(|e| UpdateError::network(format!("wget: {e}")))?;
    cancel.set_pid(child.id());

    let mut stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            kill_and_reap(&mut child, cancel);
            return Err(UpdateError::network("wget stdout unavailable"));
        }
    };
    let stderr_pipe = child.stderr.take();
    let stderr_handle = std::thread::spawn(move || -> String {
        let Some(mut se) = stderr_pipe else {
            return String::new();
        };
        let mut collected = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match se.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if collected.len() < MAX_HTTP_HEADER_BYTES {
                        let take = (MAX_HTTP_HEADER_BYTES - collected.len()).min(n);
                        collected.extend_from_slice(&buf[..take]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&collected).into_owned()
    });

    let mut started = false;
    let mut total: usize = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            kill_and_reap(&mut child, cancel);
            let _ = stderr_handle.join();
            return Err(UpdateError::cancelled());
        }
        let n = match stdout.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                kill_and_reap(&mut child, cancel);
                let _ = stderr_handle.join();
                if cancel.is_cancelled() {
                    return Err(UpdateError::cancelled());
                }
                return Err(UpdateError::network(format!("wget read: {e}")));
            }
        };
        if n == 0 {
            break;
        }
        let Some(next) = total.checked_add(n) else {
            kill_and_reap(&mut child, cancel);
            let _ = stderr_handle.join();
            return Err(UpdateError::http_status("response size overflow"));
        };
        if let Some(limit) = max_bytes
            && next > limit
        {
            kill_and_reap(&mut child, cancel);
            let _ = stderr_handle.join();
            return Err(UpdateError::http_status(format!(
                "response exceeds limit ({limit} bytes)"
            )));
        }
        if !started {
            started = true;
            let start_info = HttpStartInfo {
                status: 200,
                content_length: None,
                content_range: None,
                etag: None,
            };
            if let Err(e) = on_event(HttpEvent::Start(start_info)) {
                kill_and_reap(&mut child, cancel);
                let _ = stderr_handle.join();
                return Err(e);
            }
        }
        if let Err(e) = on_event(HttpEvent::Chunk(&buf[..n])) {
            kill_and_reap(&mut child, cancel);
            let _ = stderr_handle.join();
            return Err(e);
        }
        total = next;
    }

    let exit = reap_child(&mut child, cancel)
        .map_err(|e| UpdateError::network(format!("wget wait: {e}")))?;
    let stderr_text = stderr_handle.join().unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(UpdateError::cancelled());
    }
    let (status, location, etag) = parse_wget_stderr(&stderr_text);

    if let Some(code) = status
        && is_redirect_status(code)
    {
        let loc = location.ok_or_else(|| {
            UpdateError::http_status(format!("HTTP {code} missing Location header"))
        })?;
        return Ok(HopOutcome::Redirect(loc));
    }
    if status.is_none()
        && let Some(loc) = location
    {
        return Ok(HopOutcome::Redirect(loc));
    }
    if status == Some(304) {
        return Ok(HopOutcome::NotModified);
    }
    if let Some(code) = status
        && code != 200
    {
        return Err(UpdateError::http_status(format!("HTTP {code}")));
    }
    if !exit.success() {
        return Err(UpdateError::network(format!(
            "wget failed ({exit}): {}",
            stderr_text.trim()
        )));
    }
    if !started {
        on_event(HttpEvent::Start(HttpStartInfo {
            status: 200,
            content_length: None,
            content_range: None,
            etag: etag.clone(),
        }))?;
    }
    Ok(HopOutcome::Done { etag })
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn http_fetch_unix_with_redirect(
    url: &str,
    max_bytes: Option<usize>,
    max_time_secs: &str,
    extra_headers: &[String],
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
    mut on_redirect: impl FnMut(&str) -> RedirectAction,
    mut on_event: impl FnMut(HttpEvent<'_>) -> Result<(), UpdateError>,
) -> Result<UnixFetchOutcome, UpdateError> {
    let mut current_url = url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        if cancel.is_cancelled() {
            return Err(UpdateError::cancelled());
        }
        validate_url(&current_url, allow_localhost).map_err(UpdateError::signature)?;
        let outcome = if prefer_wget_only {
            let wget_headers = strip_range_headers(extra_headers);
            fetch_hop_wget(
                &current_url,
                max_bytes,
                max_time_secs,
                &wget_headers,
                allow_localhost,
                cancel,
                &mut on_event,
            )?
        } else {
            match fetch_hop_curl_strict(
                &current_url,
                max_bytes,
                max_time_secs,
                extra_headers,
                allow_localhost,
                cancel,
                &mut on_event,
            )? {
                Some(outcome) => outcome,
                None => {
                    let wget_headers = strip_range_headers(extra_headers);
                    fetch_hop_wget(
                        &current_url,
                        max_bytes,
                        max_time_secs,
                        &wget_headers,
                        allow_localhost,
                        cancel,
                        &mut on_event,
                    )?
                }
            }
        };
        match outcome {
            HopOutcome::Done { etag } => return Ok(UnixFetchOutcome::Done { etag }),
            HopOutcome::NotModified => return Ok(UnixFetchOutcome::NotModified),
            HopOutcome::Redirect(loc) => {
                let next =
                    resolve_redirect_url(&current_url, &loc).map_err(UpdateError::signature)?;
                validate_url(&next, allow_localhost).map_err(UpdateError::signature)?;
                if on_redirect(&next) == RedirectAction::Stop {
                    return Ok(UnixFetchOutcome::Redirected(next));
                }
                if hop == MAX_REDIRECTS {
                    return Err(UpdateError::http_status(format!(
                        "too many redirects (limit {MAX_REDIRECTS})"
                    )));
                }
                current_url = next;
            }
        }
    }
    Err(UpdateError::http_status(format!(
        "too many redirects (limit {MAX_REDIRECTS})"
    )))
}

#[cfg(not(windows))]
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn http_fetch_unix(
    url: &str,
    max_bytes: Option<usize>,
    max_time_secs: &str,
    extra_headers: &[String],
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
    on_event: impl FnMut(HttpEvent<'_>) -> Result<(), UpdateError>,
) -> Result<Option<Option<String>>, UpdateError> {
    match http_fetch_unix_with_redirect(
        url,
        max_bytes,
        max_time_secs,
        extra_headers,
        allow_localhost,
        prefer_wget_only,
        cancel,
        |_| RedirectAction::Follow,
        on_event,
    )? {
        UnixFetchOutcome::Done { etag } => Ok(Some(etag)),
        UnixFetchOutcome::NotModified => Ok(None),
        UnixFetchOutcome::Redirected(_) => Err(UpdateError::http_status("unexpected redirect")),
    }
}

#[cfg(not(windows))]
fn http_get_or_redirect(
    url: &str,
    max_bytes: usize,
    extra_headers: &[String],
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
    on_redirect: impl FnMut(&str) -> RedirectAction,
) -> Result<ConditionalResponse, UpdateError> {
    let mut out = Vec::new();
    match http_fetch_unix_with_redirect(
        url,
        Some(max_bytes),
        "30",
        extra_headers,
        allow_localhost,
        prefer_wget_only,
        cancel,
        on_redirect,
        |ev| {
            match ev {
                HttpEvent::Start(_) => out.clear(),
                HttpEvent::Chunk(chunk) => out.extend_from_slice(chunk),
            }
            Ok(())
        },
    )? {
        UnixFetchOutcome::NotModified => Ok(ConditionalResponse::NotModified),
        UnixFetchOutcome::Redirected(loc) => Ok(ConditionalResponse::Redirected(loc)),
        UnixFetchOutcome::Done { etag } => Ok(ConditionalResponse::Body { bytes: out, etag }),
    }
}

#[cfg(not(windows))]
fn http_get_bytes_with_backend(
    url: &str,
    max_bytes: usize,
    accept: Option<&str>,
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
) -> Result<Vec<u8>, UpdateError> {
    let headers: Vec<String> = accept.into_iter().map(str::to_owned).collect();
    match http_get_or_redirect(
        url,
        max_bytes,
        &headers,
        allow_localhost,
        prefer_wget_only,
        cancel,
        |_| RedirectAction::Follow,
    )? {
        ConditionalResponse::Body { bytes, .. } => Ok(bytes),
        ConditionalResponse::NotModified => Err(UpdateError::http_status("unexpected HTTP 304")),
        ConditionalResponse::Redirected(_) => Err(UpdateError::http_status("unexpected redirect")),
    }
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn http_download_into_file_with_delay(
    url: &str,
    file: &mut File,
    dest_label: &Path,
    expected_size: u64,
    allow_localhost: bool,
    retry_base_delay: Duration,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(Option<u8>),
) -> Result<(), UpdateError> {
    let mut total = expected_size;
    let mut done: u64 = 0;
    let mut resume_etag: Option<String> = None;
    let mut last_pct = None;
    let limit = if expected_size > 0 {
        (expected_size as usize).min(MAX_ASSET_BYTES)
    } else {
        MAX_ASSET_BYTES
    };
    let limit_u64 = limit as u64;

    for attempt in 0..DOWNLOAD_MAX_ATTEMPTS {
        if cancel.is_cancelled() {
            return Err(UpdateError::cancelled());
        }
        let attempt_offset = done;
        let mut extra_headers = Vec::new();
        if attempt_offset > 0 {
            extra_headers.push(format!("Range: bytes={attempt_offset}-"));
            if let Some(ref etag) = resume_etag {
                extra_headers.push(format!("If-Range: {etag}"));
            }
        }
        let mut skip_body = false;
        let mut reset_and_retry = false;
        let mut attempt_total = total;
        let mut attempt_done = attempt_offset;
        let mut attempt_etag = resume_etag.clone();
        let mut attempt_last_pct = last_pct;
        let remaining_limit = limit.saturating_sub(attempt_offset.min(limit_u64) as usize);
        let req_limit = if attempt_offset > 0 {
            // Allow full-size 200 fallback if the server ignores Range.
            limit
        } else {
            remaining_limit
        };

        let res = http_fetch_unix(
            url,
            Some(req_limit),
            "600",
            &extra_headers,
            allow_localhost,
            false,
            cancel,
            |ev| match ev {
                HttpEvent::Start(info) => {
                    match plan_resume(attempt_offset, &info, expected_size, limit) {
                        ResumePlan::ResetToZero { total: t } => {
                            if expected_size == 0
                                && let Some(len) = t
                                && len > 0
                            {
                                attempt_total = len;
                            }
                            attempt_done = 0;
                            attempt_last_pct = None;
                            attempt_etag = info.etag.clone();
                            skip_body = false;
                            file.seek(SeekFrom::Start(0))
                                .and_then(|_| file.set_len(0))
                                .map_err(|e| {
                                    UpdateError::disk(format!("{}: {e}", dest_label.display()))
                                })?;
                            Ok(())
                        }
                        ResumePlan::AppendFrom { offset, total: t } => {
                            if expected_size == 0
                                && let Some(len) = t
                                && len > 0
                            {
                                attempt_total = len;
                            }
                            if info.etag.is_some() {
                                attempt_etag = info.etag.clone();
                            }
                            attempt_done = offset;
                            skip_body = false;
                            file.set_len(offset)
                                .and_then(|_| file.seek(SeekFrom::Start(offset)))
                                .map_err(|e| {
                                    UpdateError::disk(format!("{}: {e}", dest_label.display()))
                                })?;
                            Ok(())
                        }
                        ResumePlan::AlreadyComplete { total: t } => {
                            attempt_total = t;
                            attempt_done = t;
                            skip_body = true;
                            file.set_len(t).map_err(|e| {
                                UpdateError::disk(format!("{}: {e}", dest_label.display()))
                            })?;
                            Ok(())
                        }
                        ResumePlan::Reject(msg) => {
                            if info.status == 416 && attempt_offset > 0 {
                                reset_and_retry = true;
                            }
                            Err(UpdateError::http_status(msg))
                        }
                    }
                }
                HttpEvent::Chunk(chunk) => {
                    if skip_body {
                        return Ok(());
                    }
                    let next = attempt_done
                        .checked_add(chunk.len() as u64)
                        .ok_or_else(|| UpdateError::http_status("response size overflow"))?;
                    if next > limit_u64 {
                        return Err(UpdateError::http_status(format!(
                            "response exceeds limit ({limit} bytes)"
                        )));
                    }
                    file.write_all(chunk)
                        .map_err(|e| UpdateError::disk(format!("{}: {e}", dest_label.display())))?;
                    attempt_done = next;
                    if let Some(pct) =
                        (attempt_done.min(attempt_total) * 100).checked_div(attempt_total)
                    {
                        let pct = pct as u8;
                        if Some(pct) != attempt_last_pct {
                            attempt_last_pct = Some(pct);
                            on_progress(Some(pct));
                        }
                    }
                    Ok(())
                }
            },
        );

        total = attempt_total;
        done = attempt_done;
        resume_etag = attempt_etag;
        last_pct = attempt_last_pct;

        match res {
            Ok(_) => {
                if !skip_body && expected_size > 0 && done < expected_size {
                    let err = UpdateError::network(format!(
                        "download truncated at {done}/{expected_size} bytes"
                    ));
                    if attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS {
                        return Err(err);
                    }
                    let delay = retry_base_delay.saturating_mul(1u32 << attempt.min(6));
                    if !cancel.sleep(delay) {
                        return Err(UpdateError::cancelled());
                    }
                    continue;
                }
                file.sync_all()
                    .map_err(|e| UpdateError::disk(format!("{}: {e}", dest_label.display())))?;
                on_progress(Some(100));
                return Ok(());
            }
            Err(e) => {
                if cancel.is_cancelled() || e.kind == UpdateErrorKind::Cancelled {
                    return Err(UpdateError::cancelled());
                }
                if reset_and_retry && attempt + 1 < DOWNLOAD_MAX_ATTEMPTS {
                    done = 0;
                    resume_etag = None;
                    last_pct = None;
                    file.seek(SeekFrom::Start(0))
                        .and_then(|_| file.set_len(0))
                        .map_err(|de| {
                            UpdateError::disk(format!("{}: {de}", dest_label.display()))
                        })?;
                    let delay = retry_base_delay.saturating_mul(1u32 << attempt.min(6));
                    if !cancel.sleep(delay) {
                        return Err(UpdateError::cancelled());
                    }
                    continue;
                }
                if attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS || !is_retryable_error(&e) {
                    return Err(e);
                }
                let delay = retry_base_delay.saturating_mul(1u32 << attempt.min(6));
                if !cancel.sleep(delay) {
                    return Err(UpdateError::cancelled());
                }
            }
        }
    }
    Err(UpdateError::network("download retries exhausted"))
}

#[cfg(not(windows))]
fn http_download_into_file(
    url: &str,
    file: &mut File,
    dest_label: &Path,
    expected_size: u64,
    allow_localhost: bool,
    cancel: &CancelToken,
    on_progress: impl FnMut(Option<u8>),
) -> Result<(), UpdateError> {
    http_download_into_file_with_delay(
        url,
        file,
        dest_label,
        expected_size,
        allow_localhost,
        DOWNLOAD_RETRY_BASE_DELAY,
        cancel,
        on_progress,
    )
}

#[cfg(windows)]
mod win_http {
    use super::{
        CancelToken, ConditionalResponse, DOWNLOAD_MAX_ATTEMPTS, DOWNLOAD_RETRY_BASE_DELAY,
        HttpStartInfo, MAX_ASSET_BYTES, MAX_REDIRECTS, RedirectAction, ResumePlan, UpdateError,
        UpdateErrorKind, has_range_header, is_retryable_error, plan_resume, resolve_redirect_url,
        sanitize_etag, validate_url,
    };
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_OPTION_SECURE_PROTOCOLS: u32 = 84;
    const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2: u32 = 0x0000_0800;
    const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3: u32 = 0x0000_2000;
    const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
    const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_LOCATION: u32 = 33;
    const WINHTTP_QUERY_ETAG: u32 = 54;
    const WINHTTP_QUERY_CUSTOM: u32 = 65535;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            proxy_bypass: *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetOption(
            handle: *mut c_void,
            option: u32,
            buffer: *const c_void,
            len: u32,
        ) -> i32;
        fn WinHttpConnect(
            session: *mut c_void,
            server_name: *const u16,
            port: u16,
            reserved: u32,
        ) -> *mut c_void;
        fn WinHttpOpenRequest(
            connect: *mut c_void,
            verb: *const u16,
            object_name: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> *mut c_void;
        fn WinHttpSetTimeouts(
            handle: *mut c_void,
            resolve_ms: i32,
            connect_ms: i32,
            send_ms: i32,
            receive_ms: i32,
        ) -> i32;
        fn WinHttpSendRequest(
            request: *mut c_void,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut c_void,
            buffer: *mut c_void,
            to_read: u32,
            read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
    }

    pub(super) fn close_raw_handle(handle: *mut c_void) {
        if !handle.is_null() {
            unsafe { WinHttpCloseHandle(handle) };
        }
    }

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    /// Request handle shared with `CancelToken` so `cancel()` closes it immediately without double-close.
    struct CancelableHandle<'a> {
        raw: *mut c_void,
        cancel: &'a CancelToken,
    }
    impl<'a> CancelableHandle<'a> {
        fn register(raw: *mut c_void, cancel: &'a CancelToken) -> Result<Self, UpdateError> {
            if !cancel.set_winhttp_handle(raw) {
                close_raw_handle(raw);
                return Err(UpdateError::cancelled());
            }
            Ok(Self { raw, cancel })
        }
    }
    impl Drop for CancelableHandle<'_> {
        fn drop(&mut self) {
            if let Some(h) = self.cancel.take_winhttp_handle() {
                close_raw_handle(h);
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Parts<'a> {
        https: bool,
        host: String,
        port: u16,
        path: &'a str,
    }

    fn split_url(url: &str) -> Result<Parts<'_>, String> {
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err("unsupported scheme".into());
        };
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let path = if path.starts_with('/') {
            path.split('#').next().unwrap_or("/")
        } else {
            "/"
        };
        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(b) = authority.strip_prefix('[') {
            let (h, tail) = b.split_once(']').ok_or_else(|| "invalid IPv6".to_owned())?;
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(default_port);
            (h.to_owned(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            let port = p.parse::<u16>().map_err(|_| "invalid port".to_owned())?;
            (h.to_owned(), port)
        } else {
            (authority.to_owned(), default_port)
        };
        Ok(Parts {
            https,
            host,
            port,
            path,
        })
    }

    fn query_header_raw(req: *mut c_void, info_level: u32, name: *const u16) -> Option<String> {
        let mut buf = vec![0u16; 4096];
        let mut byte_len = (buf.len() * 2) as u32;
        let mut idx: u32 = 0;
        let ok = unsafe {
            WinHttpQueryHeaders(
                req,
                info_level,
                name,
                buf.as_mut_ptr().cast(),
                &raw mut byte_len,
                &raw mut idx,
            )
        };
        if ok == 0 {
            return None;
        }
        let units = (byte_len as usize) / 2;
        let s = String::from_utf16_lossy(&buf[..units]);
        let trimmed = s.trim_end_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn query_string_header(req: *mut c_void, info_level: u32) -> Option<String> {
        query_header_raw(req, info_level, null())
    }

    fn query_custom_header(req: *mut c_void, header_name: &str) -> Option<String> {
        let name_w = wide(header_name);
        query_header_raw(req, WINHTTP_QUERY_CUSTOM, name_w.as_ptr())
    }

    fn query_location_header(req: *mut c_void) -> Result<String, UpdateError> {
        query_string_header(req, WINHTTP_QUERY_LOCATION)
            .ok_or_else(|| UpdateError::http_status("redirect missing Location header"))
    }

    enum StartAction {
        Continue,
        SkipBody,
    }

    enum WinHttpEvent<'a> {
        Start(&'a HttpStartInfo),
        Chunk(&'a [u8]),
    }

    enum FetchOutcome {
        NotModified,
        Redirected(String),
        Done { etag: Option<String> },
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_into(
        url: &str,
        max_bytes: Option<usize>,
        allow_localhost: bool,
        receive_ms: i32,
        extra_headers: &[String],
        cancel: &CancelToken,
        mut on_redirect: impl FnMut(&str) -> RedirectAction,
        mut on_event: impl FnMut(WinHttpEvent<'_>) -> Result<StartAction, UpdateError>,
    ) -> Result<FetchOutcome, UpdateError> {
        if cancel.is_cancelled() {
            return Err(UpdateError::cancelled());
        }
        let ua = wide(&super::user_agent());
        let session = unsafe {
            let h = WinHttpOpen(
                ua.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            );
            if h.is_null() {
                WinHttpOpen(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    null(),
                    null(),
                    0,
                )
            } else {
                h
            }
        };
        if session.is_null() {
            return Err(UpdateError::network("WinHttpOpen failed"));
        }
        let session = Handle(session);
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        unsafe {
            WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw const policy).cast(),
                size_of::<u32>() as u32,
            );
        }
        if !allow_localhost {
            let tls_12_13: u32 =
                WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
            let set = unsafe {
                WinHttpSetOption(
                    session.0,
                    WINHTTP_OPTION_SECURE_PROTOCOLS,
                    (&raw const tls_12_13).cast(),
                    size_of::<u32>() as u32,
                )
            };
            if set == 0 {
                let tls_12: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
                unsafe {
                    WinHttpSetOption(
                        session.0,
                        WINHTTP_OPTION_SECURE_PROTOCOLS,
                        (&raw const tls_12).cast(),
                        size_of::<u32>() as u32,
                    );
                }
            }
        }

        let mut current_url = url.to_owned();
        let verb = wide("GET");
        let joined_headers = if extra_headers.is_empty() {
            None
        } else {
            let mut s = extra_headers.join("\r\n");
            s.push_str("\r\n");
            Some(wide(&s))
        };
        let (headers_ptr, headers_len) = match &joined_headers {
            Some(w) => (w.as_ptr(), w.len().saturating_sub(1) as u32),
            None => (null(), 0),
        };

        for hop in 0..=MAX_REDIRECTS {
            if cancel.is_cancelled() {
                return Err(UpdateError::cancelled());
            }
            validate_url(&current_url, allow_localhost).map_err(UpdateError::signature)?;
            let parts = split_url(&current_url).map_err(UpdateError::signature)?;
            let host_w = wide(&parts.host);
            let conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), parts.port, 0) };
            if conn.is_null() {
                return Err(UpdateError::network("WinHttpConnect failed"));
            }
            let conn = Handle(conn);
            let path_w = wide(parts.path);
            let flags = if parts.https { WINHTTP_FLAG_SECURE } else { 0 };
            let req = unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    verb.as_ptr(),
                    path_w.as_ptr(),
                    null(),
                    null(),
                    null(),
                    flags,
                )
            };
            if req.is_null() {
                return Err(UpdateError::network("WinHttpOpenRequest failed"));
            }
            let req = CancelableHandle::register(req, cancel)?;
            let deadline = Instant::now() + Duration::from_secs(600);
            unsafe {
                WinHttpSetOption(
                    req.raw,
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    (&raw const policy).cast(),
                    size_of::<u32>() as u32,
                );
                WinHttpSetTimeouts(req.raw, 10_000, 10_000, 30_000, receive_ms);
            }
            let ok =
                unsafe { WinHttpSendRequest(req.raw, headers_ptr, headers_len, null(), 0, 0, 0) };
            if ok == 0 || unsafe { WinHttpReceiveResponse(req.raw, null_mut()) } == 0 {
                if cancel.is_cancelled() {
                    return Err(UpdateError::cancelled());
                }
                return Err(UpdateError::network("HTTP request failed"));
            }
            let mut status: u32 = 0;
            let mut status_len = size_of::<u32>() as u32;
            let mut idx: u32 = 0;
            if unsafe {
                WinHttpQueryHeaders(
                    req.raw,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&raw mut status).cast(),
                    &raw mut status_len,
                    &raw mut idx,
                )
            } == 0
            {
                if cancel.is_cancelled() {
                    return Err(UpdateError::cancelled());
                }
                return Err(UpdateError::network("WinHttpQueryHeaders status failed"));
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let loc = query_location_header(req.raw)?;
                let next =
                    resolve_redirect_url(&current_url, &loc).map_err(UpdateError::signature)?;
                validate_url(&next, allow_localhost).map_err(UpdateError::signature)?;
                if on_redirect(&next) == RedirectAction::Stop {
                    return Ok(FetchOutcome::Redirected(next));
                }
                if hop == MAX_REDIRECTS {
                    return Err(UpdateError::http_status(format!(
                        "too many redirects (limit {MAX_REDIRECTS})"
                    )));
                }
                current_url = next;
                continue;
            }
            if status == 304 {
                return Ok(FetchOutcome::NotModified);
            }
            let has_range = has_range_header(extra_headers);
            let accepted_status = status == 200 || (has_range && matches!(status, 206 | 416));
            if !accepted_status {
                return Err(UpdateError::http_status(format!("HTTP {status}")));
            }
            let etag =
                query_string_header(req.raw, WINHTTP_QUERY_ETAG).and_then(|v| sanitize_etag(&v));
            let content_range = query_custom_header(req.raw, "Content-Range");
            let mut content_len: u32 = 0;
            let mut cl_size = size_of::<u32>() as u32;
            let mut cl_idx: u32 = 0;
            let parsed_cl = if unsafe {
                WinHttpQueryHeaders(
                    req.raw,
                    WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&raw mut content_len).cast(),
                    &raw mut cl_size,
                    &raw mut cl_idx,
                )
            } != 0
            {
                Some(u64::from(content_len))
            } else {
                None
            };
            if status != 416
                && let (Some(limit), Some(cl)) = (max_bytes, parsed_cl)
                && cl > limit as u64
            {
                return Err(UpdateError::http_status(format!(
                    "response exceeds limit ({limit} bytes)"
                )));
            }
            let start_info = HttpStartInfo {
                status: status as u16,
                content_length: parsed_cl,
                content_range,
                etag: etag.clone(),
            };
            if matches!(
                on_event(WinHttpEvent::Start(&start_info))?,
                StartAction::SkipBody
            ) || status == 416
            {
                return Ok(FetchOutcome::Done { etag });
            }

            let mut total_read: usize = 0;
            let mut buf = [0u8; 64 * 1024];
            loop {
                if cancel.is_cancelled() {
                    return Err(UpdateError::cancelled());
                }
                if Instant::now() > deadline {
                    return Err(UpdateError::network("download timed out"));
                }
                let mut read: u32 = 0;
                if unsafe {
                    WinHttpReadData(
                        req.raw,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        &raw mut read,
                    )
                } == 0
                {
                    if cancel.is_cancelled() {
                        return Err(UpdateError::cancelled());
                    }
                    return Err(UpdateError::network("WinHttpReadData failed"));
                }
                if read == 0 {
                    break;
                }
                let n = read as usize;
                let next = total_read
                    .checked_add(n)
                    .ok_or_else(|| UpdateError::http_status("response size overflow"))?;
                if let Some(limit) = max_bytes
                    && next > limit
                {
                    return Err(UpdateError::http_status(format!(
                        "response exceeds limit ({limit} bytes)"
                    )));
                }
                let _ = on_event(WinHttpEvent::Chunk(&buf[..n]))?;
                total_read = next;
            }
            return Ok(FetchOutcome::Done { etag });
        }
        Err(UpdateError::http_status(format!(
            "too many redirects (limit {MAX_REDIRECTS})"
        )))
    }

    pub fn get_or_redirect(
        url: &str,
        max_bytes: usize,
        extra_headers: &[String],
        allow_localhost: bool,
        cancel: &CancelToken,
        on_redirect: impl FnMut(&str) -> RedirectAction,
    ) -> Result<ConditionalResponse, UpdateError> {
        let mut out = Vec::new();
        match fetch_into(
            url,
            Some(max_bytes),
            allow_localhost,
            30_000,
            extra_headers,
            cancel,
            on_redirect,
            |ev| match ev {
                WinHttpEvent::Start(_) => Ok(StartAction::Continue),
                WinHttpEvent::Chunk(chunk) => {
                    out.extend_from_slice(chunk);
                    Ok(StartAction::Continue)
                }
            },
        )? {
            FetchOutcome::NotModified => Ok(ConditionalResponse::NotModified),
            FetchOutcome::Redirected(loc) => Ok(ConditionalResponse::Redirected(loc)),
            FetchOutcome::Done { etag } => Ok(ConditionalResponse::Body { bytes: out, etag }),
        }
    }

    pub fn get_bytes(
        url: &str,
        max_bytes: usize,
        accept: Option<&str>,
        allow_localhost: bool,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, UpdateError> {
        let headers: Vec<String> = accept.into_iter().map(str::to_owned).collect();
        match get_or_redirect(url, max_bytes, &headers, allow_localhost, cancel, |_| {
            RedirectAction::Follow
        })? {
            ConditionalResponse::Body { bytes, .. } => Ok(bytes),
            ConditionalResponse::NotModified => {
                Err(UpdateError::http_status("unexpected HTTP 304"))
            }
            ConditionalResponse::Redirected(_) => {
                Err(UpdateError::http_status("unexpected redirect"))
            }
        }
    }

    pub fn download_into_file(
        url: &str,
        file: &mut File,
        dest_label: &Path,
        expected_size: u64,
        allow_localhost: bool,
        cancel: &CancelToken,
        mut on_progress: impl FnMut(Option<u8>),
    ) -> Result<(), UpdateError> {
        let mut total = expected_size;
        let mut done: u64 = 0;
        let mut resume_etag: Option<String> = None;
        let mut last_pct = None;
        let limit = if expected_size > 0 {
            (expected_size as usize).min(MAX_ASSET_BYTES)
        } else {
            MAX_ASSET_BYTES
        };
        let limit_u64 = limit as u64;

        for attempt in 0..DOWNLOAD_MAX_ATTEMPTS {
            if cancel.is_cancelled() {
                return Err(UpdateError::cancelled());
            }
            let attempt_offset = done;
            let mut extra_headers = Vec::new();
            if attempt_offset > 0 {
                extra_headers.push(format!("Range: bytes={attempt_offset}-"));
                if let Some(ref etag) = resume_etag {
                    extra_headers.push(format!("If-Range: {etag}"));
                }
            }
            let mut skip_body = false;
            let mut reset_and_retry = false;
            let mut attempt_total = total;
            let mut attempt_done = attempt_offset;
            let mut attempt_etag = resume_etag.clone();
            let mut attempt_last_pct = last_pct;

            let res = fetch_into(
                url,
                Some(limit),
                allow_localhost,
                30_000,
                &extra_headers,
                cancel,
                |_| RedirectAction::Follow,
                |ev| match ev {
                    WinHttpEvent::Start(info) => {
                        match plan_resume(attempt_offset, info, expected_size, limit) {
                            ResumePlan::ResetToZero { total: t } => {
                                if expected_size == 0
                                    && let Some(len) = t
                                    && len > 0
                                {
                                    attempt_total = len;
                                }
                                attempt_done = 0;
                                attempt_last_pct = None;
                                attempt_etag = info.etag.clone();
                                skip_body = false;
                                file.seek(SeekFrom::Start(0))
                                    .and_then(|_| file.set_len(0))
                                    .map_err(|e| {
                                        UpdateError::disk(format!("{}: {e}", dest_label.display()))
                                    })?;
                                Ok(StartAction::Continue)
                            }
                            ResumePlan::AppendFrom { offset, total: t } => {
                                if expected_size == 0
                                    && let Some(len) = t
                                    && len > 0
                                {
                                    attempt_total = len;
                                }
                                if info.etag.is_some() {
                                    attempt_etag = info.etag.clone();
                                }
                                attempt_done = offset;
                                skip_body = false;
                                file.set_len(offset)
                                    .and_then(|_| file.seek(SeekFrom::Start(offset)))
                                    .map_err(|e| {
                                        UpdateError::disk(format!("{}: {e}", dest_label.display()))
                                    })?;
                                Ok(StartAction::Continue)
                            }
                            ResumePlan::AlreadyComplete { total: t } => {
                                attempt_total = t;
                                attempt_done = t;
                                skip_body = true;
                                file.set_len(t).map_err(|e| {
                                    UpdateError::disk(format!("{}: {e}", dest_label.display()))
                                })?;
                                Ok(StartAction::SkipBody)
                            }
                            ResumePlan::Reject(msg) => {
                                if info.status == 416 && attempt_offset > 0 {
                                    reset_and_retry = true;
                                }
                                Err(UpdateError::http_status(msg))
                            }
                        }
                    }
                    WinHttpEvent::Chunk(chunk) => {
                        if skip_body {
                            return Ok(StartAction::Continue);
                        }
                        let next = attempt_done
                            .checked_add(chunk.len() as u64)
                            .ok_or_else(|| UpdateError::http_status("response size overflow"))?;
                        if next > limit_u64 {
                            return Err(UpdateError::http_status(format!(
                                "response exceeds limit ({limit} bytes)"
                            )));
                        }
                        file.write_all(chunk).map_err(|e| {
                            UpdateError::disk(format!("{}: {e}", dest_label.display()))
                        })?;
                        attempt_done = next;
                        if let Some(pct) =
                            (attempt_done.min(attempt_total) * 100).checked_div(attempt_total)
                        {
                            let pct = pct as u8;
                            if Some(pct) != attempt_last_pct {
                                attempt_last_pct = Some(pct);
                                on_progress(Some(pct));
                            }
                        }
                        Ok(StartAction::Continue)
                    }
                },
            );

            total = attempt_total;
            done = attempt_done;
            resume_etag = attempt_etag;
            last_pct = attempt_last_pct;

            match res {
                Ok(_) => {
                    if !skip_body && expected_size > 0 && done < expected_size {
                        let err = UpdateError::network(format!(
                            "download truncated at {done}/{expected_size} bytes"
                        ));
                        if attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS {
                            return Err(err);
                        }
                        let delay =
                            DOWNLOAD_RETRY_BASE_DELAY.saturating_mul(1u32 << attempt.min(6));
                        if !cancel.sleep(delay) {
                            return Err(UpdateError::cancelled());
                        }
                        continue;
                    }
                    file.sync_all()
                        .map_err(|e| UpdateError::disk(format!("{}: {e}", dest_label.display())))?;
                    on_progress(Some(100));
                    return Ok(());
                }
                Err(e) => {
                    if cancel.is_cancelled() || e.kind == UpdateErrorKind::Cancelled {
                        return Err(UpdateError::cancelled());
                    }
                    if reset_and_retry && attempt + 1 < DOWNLOAD_MAX_ATTEMPTS {
                        done = 0;
                        resume_etag = None;
                        last_pct = None;
                        file.seek(SeekFrom::Start(0))
                            .and_then(|_| file.set_len(0))
                            .map_err(|de| {
                                UpdateError::disk(format!("{}: {de}", dest_label.display()))
                            })?;
                        let delay =
                            DOWNLOAD_RETRY_BASE_DELAY.saturating_mul(1u32 << attempt.min(6));
                        if !cancel.sleep(delay) {
                            return Err(UpdateError::cancelled());
                        }
                        continue;
                    }
                    if attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS || !is_retryable_error(&e) {
                        return Err(e);
                    }
                    let delay = DOWNLOAD_RETRY_BASE_DELAY.saturating_mul(1u32 << attempt.min(6));
                    if !cancel.sleep(delay) {
                        return Err(UpdateError::cancelled());
                    }
                }
            }
        }
        Err(UpdateError::network("download retries exhausted"))
    }
}

#[cfg(windows)]
fn http_get_or_redirect(
    url: &str,
    max_bytes: usize,
    extra_headers: &[String],
    allow_localhost: bool,
    _prefer_wget_only: bool,
    cancel: &CancelToken,
    on_redirect: impl FnMut(&str) -> RedirectAction,
) -> Result<ConditionalResponse, UpdateError> {
    win_http::get_or_redirect(
        url,
        max_bytes,
        extra_headers,
        allow_localhost,
        cancel,
        on_redirect,
    )
}

#[cfg(windows)]
fn http_get_bytes_with_backend(
    url: &str,
    max_bytes: usize,
    accept: Option<&str>,
    allow_localhost: bool,
    _prefer_wget_only: bool,
    cancel: &CancelToken,
) -> Result<Vec<u8>, UpdateError> {
    win_http::get_bytes(url, max_bytes, accept, allow_localhost, cancel)
}

#[cfg(windows)]
fn http_download_into_file(
    url: &str,
    file: &mut File,
    dest_label: &Path,
    expected_size: u64,
    allow_localhost: bool,
    cancel: &CancelToken,
    on_progress: impl FnMut(Option<u8>),
) -> Result<(), UpdateError> {
    win_http::download_into_file(
        url,
        file,
        dest_label,
        expected_size,
        allow_localhost,
        cancel,
        on_progress,
    )
}

// ---------------------------------------------------------------------------
// Release checking, stale temp cleanup & atomic application
// ---------------------------------------------------------------------------

enum CheckOutcome {
    NotModified,
    UpToDate { etag: Option<String> },
    Available(Release),
}

enum DiscoveredLatest {
    NotModified,
    NoStableRelease,
    RedirectTag {
        repo_base: String,
        tag: String,
    },
    JsonBody {
        bytes: Vec<u8>,
        etag: Option<String>,
    },
}

fn fetch_and_verify_expected_sha(
    release: &Release,
    pubkey: &[u8; 32],
    allow_localhost: bool,
    prefer_wget_only: bool,
    missing_as_unsupported: bool,
    cancel: &CancelToken,
) -> Result<String, UpdateError> {
    let checksums_url = release
        .checksums_url
        .as_deref()
        .ok_or_else(|| UpdateError::checksum("release missing SHA256SUMS.txt"))?;
    let checksums_sig_url = release
        .checksums_sig_url
        .as_deref()
        .ok_or_else(|| UpdateError::signature("release missing SHA256SUMS.txt.sig"))?;
    let fetch_meta = |url: &str, max_bytes: usize| -> Result<Vec<u8>, UpdateError> {
        retry_transient(
            DISCOVER_MAX_ATTEMPTS,
            DISCOVER_RETRY_BASE_DELAY,
            cancel,
            |_| match http_get_bytes_with_backend(
                url,
                max_bytes,
                None,
                allow_localhost,
                prefer_wget_only,
                cancel,
            ) {
                Ok(bytes) => Ok(bytes),
                Err(e)
                    if missing_as_unsupported
                        && e.kind == UpdateErrorKind::HttpStatus
                        && e.detail == "HTTP 404" =>
                {
                    Err(UpdateError::unsupported(
                        "release checksums unavailable (HTTP 404)",
                    ))
                }
                Err(e) => Err(e),
            },
        )
    };
    let sums_bytes = fetch_meta(checksums_url, MAX_CHECKSUMS_BYTES)?;
    let sig_bytes = fetch_meta(checksums_sig_url, MAX_SIGNATURE_BYTES)?;
    let sums_text =
        verify_signed_checksums(pubkey, &sums_bytes, &sig_bytes).map_err(UpdateError::signature)?;
    if let Some(signed_ver) = parse_signed_checksums_version(&sums_text)
        && strip_v(&signed_ver) != strip_v(&release.version)
    {
        return Err(UpdateError::signature(format!(
            "SHA256SUMS version {signed_ver} does not match release {}",
            release.version
        )));
    }
    parse_sha256sums(&sums_text, &release.asset_name).ok_or_else(|| {
        let msg = format!("SHA256SUMS missing entry for {}", release.asset_name);
        if missing_as_unsupported {
            UpdateError::unsupported(msg)
        } else {
            UpdateError::checksum(msg)
        }
    })
}

fn discover_request_headers(
    url: &str,
    if_none_match: Option<&str>,
    allow_localhost: bool,
) -> Vec<String> {
    let mut headers = Vec::new();
    if allow_localhost || url != RELEASE_LATEST_URL {
        headers.push("Accept: application/vnd.github+json".to_owned());
        if let Some(etag) = if_none_match.and_then(sanitize_etag) {
            headers.push(format!("If-None-Match: {etag}"));
        }
    }
    headers
}

fn classify_discovered_response(
    response: ConditionalResponse,
    allow_localhost: bool,
) -> Result<DiscoveredLatest, UpdateError> {
    match response {
        ConditionalResponse::NotModified => Ok(DiscoveredLatest::NotModified),
        ConditionalResponse::Redirected(next) => {
            if let Some((repo_base, tag)) = parse_release_redirect_url(&next, allow_localhost) {
                Ok(DiscoveredLatest::RedirectTag { repo_base, tag })
            } else if is_releases_index_url(&next, allow_localhost) {
                Ok(DiscoveredLatest::NoStableRelease)
            } else {
                Err(UpdateError::unsupported(format!(
                    "unexpected release redirect: {next}"
                )))
            }
        }
        ConditionalResponse::Body { bytes, etag } => {
            let trimmed = bytes
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .map(|i| &bytes[i..])
                .unwrap_or(&[]);
            if trimmed.starts_with(b"{") {
                Ok(DiscoveredLatest::JsonBody { bytes, etag })
            } else {
                Err(UpdateError::unsupported(
                    "unexpected non-redirect release response",
                ))
            }
        }
    }
}

fn discover_latest_once(
    url: &str,
    if_none_match: Option<&str>,
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
) -> Result<DiscoveredLatest, UpdateError> {
    let headers = discover_request_headers(url, if_none_match, allow_localhost);
    let response = http_get_or_redirect(
        url,
        MAX_RELEASE_JSON_BYTES,
        &headers,
        allow_localhost,
        prefer_wget_only,
        cancel,
        |next| {
            if parse_release_redirect_url(next, allow_localhost).is_some()
                || is_releases_index_url(next, allow_localhost)
            {
                RedirectAction::Stop
            } else {
                RedirectAction::Follow
            }
        },
    )?;
    classify_discovered_response(response, allow_localhost)
}

fn discover_latest_from_url_with_delay(
    url: &str,
    if_none_match: Option<&str>,
    allow_localhost: bool,
    prefer_wget_only: bool,
    retry_base_delay: Duration,
    cancel: &CancelToken,
) -> Result<DiscoveredLatest, UpdateError> {
    retry_transient(DISCOVER_MAX_ATTEMPTS, retry_base_delay, cancel, |_| {
        discover_latest_once(
            url,
            if_none_match,
            allow_localhost,
            prefer_wget_only,
            cancel,
        )
    })
}

fn discover_latest_from_url(
    url: &str,
    if_none_match: Option<&str>,
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
) -> Result<DiscoveredLatest, UpdateError> {
    discover_latest_from_url_with_delay(
        url,
        if_none_match,
        allow_localhost,
        prefer_wget_only,
        DISCOVER_RETRY_BASE_DELAY,
        cancel,
    )
}

fn resolve_discovered_latest(
    discovered: DiscoveredLatest,
    current: &str,
    pubkey: &[u8; 32],
    allow_localhost: bool,
    prefer_wget_only: bool,
    cancel: &CancelToken,
) -> Result<CheckOutcome, UpdateError> {
    match discovered {
        DiscoveredLatest::NotModified => Ok(CheckOutcome::NotModified),
        DiscoveredLatest::NoStableRelease => Ok(CheckOutcome::UpToDate { etag: None }),
        DiscoveredLatest::RedirectTag { repo_base, tag } => {
            let release = build_release_from_redirect(
                &repo_base,
                &tag,
                platform_asset_name(),
                allow_localhost,
            )
            .map_err(UpdateError::unsupported)?;
            if !is_newer(current, &release.version) {
                return Ok(CheckOutcome::UpToDate { etag: None });
            }
            fetch_and_verify_expected_sha(
                &release,
                pubkey,
                allow_localhost,
                prefer_wget_only,
                true,
                cancel,
            )?;
            Ok(CheckOutcome::Available(release))
        }
        DiscoveredLatest::JsonBody { bytes, etag } => {
            let text = String::from_utf8(bytes)
                .map_err(|_| UpdateError::unsupported("release json is not UTF-8"))?;
            let release = parse_release_json_with(&text, platform_asset_name(), allow_localhost)
                .map_err(UpdateError::unsupported)?;
            if is_newer(current, &release.version) {
                Ok(CheckOutcome::Available(release))
            } else {
                Ok(CheckOutcome::UpToDate { etag })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_latest_with_endpoints(
    primary_url: &str,
    fallback_url: Option<&str>,
    current: &str,
    if_none_match: Option<&str>,
    allow_localhost: bool,
    prefer_wget_only: bool,
    pubkey: &[u8; 32],
    cancel: &CancelToken,
) -> Result<CheckOutcome, UpdateError> {
    let discovered = match discover_latest_from_url(
        primary_url,
        if_none_match,
        allow_localhost,
        prefer_wget_only,
        cancel,
    ) {
        Ok(d) => d,
        Err(e)
            if matches!(
                e.kind,
                UpdateErrorKind::HttpStatus | UpdateErrorKind::Unsupported
            ) =>
        {
            if let Some(fb) = fallback_url {
                eprintln!("rpv: update check: web redirect failed ({e}); trying GitHub API");
                discover_latest_from_url(
                    fb,
                    if_none_match,
                    allow_localhost,
                    prefer_wget_only,
                    cancel,
                )?
            } else {
                return Err(e);
            }
        }
        Err(e) => return Err(e),
    };
    resolve_discovered_latest(
        discovered,
        current,
        pubkey,
        allow_localhost,
        prefer_wget_only,
        cancel,
    )
}

fn check_latest_inner(
    current: &str,
    if_none_match: Option<&str>,
    cancel: &CancelToken,
) -> Result<CheckOutcome, UpdateError> {
    let (url, allow_localhost) = latest_endpoint();
    let fallback = (!allow_localhost).then_some(RELEASE_API_URL);
    let pubkey = signing_pubkey().map_err(UpdateError::signature)?;
    check_latest_with_endpoints(
        &url,
        fallback,
        current,
        if_none_match,
        allow_localhost,
        false,
        &pubkey,
        cancel,
    )
}

pub fn check_latest(current: &str) -> Result<Option<Release>, String> {
    let cancel = CancelToken::default();
    match check_latest_inner(current, None, &cancel) {
        Ok(CheckOutcome::Available(r)) => Ok(Some(r)),
        Ok(CheckOutcome::UpToDate { .. } | CheckOutcome::NotModified) => Ok(None),
        Err(e) => Err(e.detail),
    }
}

/// Normalizes a Windows or Unix directory path string for case-insensitive comparison.
fn normalize_install_dir(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .strip_prefix(r"\\?\")
        .unwrap_or(raw.trim().trim_matches('"'));
    trimmed
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Returns the package manager owning this install (`"flatpak"`, `"msix"`, `"aur"`, or
/// `"package"`), disabling self-update when updates must come from a store or distro package.
pub fn managed_package() -> Option<&'static str> {
    static MANAGED: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *MANAGED.get_or_init(|| {
        let exe = std::env::current_exe().ok();
        let flatpak_id = std::env::var("FLATPAK_ID").ok();
        let has_flatpak_info = Path::new("/.flatpak-info").exists();
        managed_package_from(
            exe.as_deref(),
            flatpak_id.as_deref(),
            has_flatpak_info,
            has_msix_identity(),
        )
    })
}

fn managed_package_from(
    exe: Option<&Path>,
    flatpak_id: Option<&str>,
    has_flatpak_info: bool,
    has_msix_identity: bool,
) -> Option<&'static str> {
    if flatpak_id.is_some_and(|v| !v.trim().is_empty()) || has_flatpak_info {
        return Some("flatpak");
    }
    if has_msix_identity {
        return Some("msix");
    }
    let marker = exe?.parent()?.parent()?.join("share/rpv/managed-package");
    let raw = fs::read_to_string(marker).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some("package");
    }
    if trimmed.eq_ignore_ascii_case("flatpak") {
        Some("flatpak")
    } else if trimmed.eq_ignore_ascii_case("msix") || trimmed.eq_ignore_ascii_case("store") {
        Some("msix")
    } else if trimmed.eq_ignore_ascii_case("aur") {
        Some("aur")
    } else {
        Some("package")
    }
}

#[cfg(windows)]
fn has_msix_identity() -> bool {
    const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentPackageFullName(package_full_name_length: *mut u32, buffer: *mut u16) -> i32;
    }
    let mut len: u32 = 0;
    // SAFETY: passing null buffer with length 0 queries the required size and returns
    // APPMODEL_ERROR_NO_PACKAGE when the process has no MSIX package identity.
    let rc = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
    rc != APPMODEL_ERROR_NO_PACKAGE
}

#[cfg(not(windows))]
fn has_msix_identity() -> bool {
    false
}

/// Returns `true` when `exe_path` resides inside the Inno Setup `InstallLocation` directory
/// (`{app}\rpv.exe` or `{app}\bin\rpv.exe`, as installed by `packaging/windows/rpv.iss`).
pub fn install_location_matches(reg_location: &str, exe_path: &Path) -> bool {
    let reg = normalize_install_dir(reg_location);
    let exe_norm = normalize_install_dir(&exe_path.to_string_lossy());
    let Some((exe_dir, _)) = exe_norm.rsplit_once('\\') else {
        return false;
    };
    !reg.is_empty() && (exe_dir == reg || exe_dir == format!("{reg}\\bin"))
}

#[cfg(windows)]
pub fn is_inno_install() -> bool {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6B0F2D4E-9A57-4C1B-8E3A-52D7C1A0F7E1}_is1";

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let subkey_w = wide(SUBKEY);

    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for value_name in ["InstallLocation", "Inno Setup: App Path"] {
            let val_w = wide(value_name);
            let mut buf = vec![0u16; 1024];
            let mut bytes = (buf.len() * 2) as u32;
            let status = unsafe {
                RegGetValueW(
                    root,
                    subkey_w.as_ptr(),
                    val_w.as_ptr(),
                    RRF_RT_REG_SZ,
                    null_mut(),
                    buf.as_mut_ptr().cast(),
                    &raw mut bytes,
                )
            };
            if status == 0 && bytes >= 2 {
                let units = ((bytes as usize) / 2).min(buf.len());
                let text = String::from_utf16_lossy(&buf[..units]);
                let clean = text.trim_end_matches('\0');
                if install_location_matches(clean, &exe) {
                    return true;
                }
            }
        }
    }
    false
}

fn parse_stale_update_dir(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("rpv-update-")?;
    let mut parts = rest.split('-');
    let pid_str = parts.next()?;
    let stamp_str = parts.next()?;
    let seq_ok = match parts.next() {
        None => true,
        Some(seq) => {
            !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit()) && parts.next().is_none()
        }
    };
    if !seq_ok
        || pid_str.is_empty()
        || !pid_str.bytes().all(|b| b.is_ascii_digit())
        || stamp_str.is_empty()
        || !stamp_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    pid_str.parse().ok()
}

fn parse_stale_part_file(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(".rpv-update-")?.strip_suffix(".part")?;
    let mut parts = rest.split('-');
    let pid_str = parts.next()?;
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    for extra in parts {
        if extra.is_empty() || !extra.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    pid_str.parse().ok()
}

fn cleanup_stale_temp_in_with(dir: &Path, my_pid: u32, clean_dirs: bool, min_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !min_age.is_zero() {
            let old_enough = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age >= min_age);
            if !old_enough {
                continue;
            }
        }
        if clean_dirs
            && meta.is_dir()
            && let Some(pid) = parse_stale_update_dir(name_str)
            && pid != my_pid
        {
            let _ = fs::remove_dir_all(&path);
        } else if meta.is_file()
            && let Some(pid) = parse_stale_part_file(name_str)
            && pid != my_pid
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Removes stale `rpv-update-<other_pid>-<stamp>` temp directories and stale
/// `.rpv-update-<other_pid>*.part` files left over by previous updates.
pub fn cleanup_stale_temp_in(dir: &Path, my_pid: u32) {
    cleanup_stale_temp_in_with(dir, my_pid, true, Duration::ZERO);
}

/// Best-effort startup cleanup for stale update temp folders and partial AppImage downloads.
pub fn cleanup_stale_temp() {
    const STALE_AGE: Duration = Duration::from_secs(3600);
    let pid = std::process::id();
    cleanup_stale_temp_in_with(&std::env::temp_dir(), pid, true, STALE_AGE);
    #[cfg(not(windows))]
    if let Some(appimage) = writable_appimage_path()
        && let Some(parent) = appimage.parent()
    {
        // Never remove directories inside the AppImage parent folder (e.g. `~/Downloads`).
        cleanup_stale_temp_in_with(parent, pid, false, STALE_AGE);
    }
}

#[cfg(not(windows))]
fn open_browser(url: &str) -> Result<(), UpdateError> {
    validate_url(url, api_url_override().is_some()).map_err(UpdateError::signature)?;
    Command::new("xdg-open")
        .arg(url)
        .env_remove("APPDIR")
        .env_remove("APPIMAGE")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::disk(format!("xdg-open: {e}")))
}

#[cfg(windows)]
fn open_browser(url: &str) -> Result<(), UpdateError> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    const SW_SHOWNORMAL: i32 = 1;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_coinit: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }

    struct ComStaGuard(bool);
    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    validate_url(url, api_url_override().is_some()).map_err(UpdateError::signature)?;
    let _com = ComStaGuard(unsafe {
        CoInitializeEx(
            null_mut(),
            COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
        ) >= 0
    });
    let op: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let target: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let rc = unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if rc <= 32 {
        return Err(UpdateError::disk(format!("ShellExecuteW failed ({rc})")));
    }
    Ok(())
}

#[cfg(not(windows))]
fn identity(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() {
        return Err(std::io::Error::other("not a regular AppImage"));
    }
    Ok((m.dev(), m.ino()))
}

#[cfg(not(windows))]
fn replacement_lock(path: &Path) -> std::io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no AppImage parent"))?;
    let file = File::open(parent)?;
    file.lock()?;
    Ok(file)
}
#[cfg(not(windows))]
fn replace_verified(
    path: &Path,
    part: &Path,
    sha: &str,
    original: (u64, u64),
) -> std::io::Result<Replacement> {
    let _lock = replacement_lock(path)?;
    use std::os::unix::fs::OpenOptionsExt;
    let previous = part.with_extension("rollback");
    let candidate = identity(part)?;
    let old = identity(path)?;
    if old != original {
        return Err(std::io::Error::other("AppImage changed during download"));
    }
    if sha256_reader(&mut File::open(part)?).map_err(std::io::Error::other)? != sha {
        return Err(std::io::Error::other(
            "download changed before installation",
        ));
    }
    // A hard link costs no extra copy. Removable drives may not support it.
    if let Err(e) = fs::hard_link(path, &previous) {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        let mut src = File::open(path)?;
        let mut dst = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(&previous)?;
        if let Err(e) = std::io::copy(&mut src, &mut dst).and_then(|_| dst.sync_all()) {
            let _ = fs::remove_file(&previous);
            return Err(e);
        }
    }
    let backup = identity(&previous)?;
    if identity(path).ok() != Some(old) || identity(part).ok() != Some(candidate) {
        if identity(&previous).ok() == Some(backup) {
            let _ = fs::remove_file(&previous);
        }
        return Err(std::io::Error::other("AppImage changed during update"));
    }
    if let Err(e) = fs::rename(part, path) {
        let _ = fs::remove_file(&previous);
        return Err(e);
    }
    Ok(Replacement {
        path: path.to_owned(),
        previous,
        identities: [candidate, backup],
        sha: sha.to_owned(),
    })
}

#[cfg(not(windows))]
fn unchanged(r: &Replacement) -> bool {
    identity(&r.path).ok() == Some(r.identities[0])
        && identity(&r.previous).ok() == Some(r.identities[1])
        && File::open(&r.path)
            .ok()
            .and_then(|mut file| sha256_reader(&mut file).ok())
            .as_ref()
            == Some(&r.sha)
}

/// Relaunch only after the caller has persisted playback position and released the GPU.
#[cfg(not(windows))]
pub fn relaunch_appimage(r: &Replacement) -> Result<(), String> {
    let _lock = replacement_lock(&r.path).map_err(|e| e.to_string())?;
    if !unchanged(r) {
        return Err("AppImage changed before relaunch".into());
    }
    let result = (|| -> Result<(), String> {
        let mut child = Command::new(&r.path)
            .env_remove("APPDIR")
            .env_remove("APPIMAGE")
            .env_remove("ARGV0")
            .env_remove("OWD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("relaunch: {e}"))?;
        // Catch loader and early initialization failures. A clean quick exit is valid.
        for _ in 0..60 {
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => {
                    return Err(format!("early exit: {status}"));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Ok(Some(_)) => break,
                Err(e) => return Err(format!("waiting for relaunch: {e}")),
            }
        }
        Ok(())
    })();
    if unchanged(r) {
        if result.is_err() {
            fs::rename(&r.previous, &r.path)
                .map_err(|e| format!("rollback {}: {e}", r.previous.display()))?;
        } else {
            let _ = fs::remove_file(&r.previous);
        }
    }
    result
}
#[cfg(windows)]
pub fn relaunch_appimage(_r: &Replacement) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
fn writable_appimage_path() -> Option<PathBuf> {
    let raw = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    // Verify the running binary actually lives inside the mounted APPDIR so an inherited
    // or spoofed APPIMAGE variable cannot redirect self-update writes elsewhere.
    let appdir = std::env::var_os("APPDIR").filter(|v| !v.is_empty())?;
    let exe = fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    let appdir_canon = fs::canonicalize(appdir).ok()?;
    if !exe.starts_with(&appdir_canon) {
        return None;
    }
    let parent = path.parent()?;
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
    let probe = parent.join(format!(
        ".rpv-write-probe-{}-{}",
        std::process::id(),
        PROBE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let ok = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = fs::remove_file(&probe);
    ok.then_some(path)
}

fn download_and_apply_inner(
    release: &Release,
    cancel: &CancelToken,
    mut on_progress: impl FnMut(Option<u8>),
    on_installing: impl FnOnce(),
) -> Result<ApplyOutcome, UpdateError> {
    let allow_localhost = api_url_override().is_some();

    #[cfg(not(windows))]
    let target = match writable_appimage_path() {
        Some(path) => path,
        None => {
            open_browser(&release.html_url)?;
            return Ok(ApplyOutcome::OpenedBrowser);
        }
    };

    #[cfg(windows)]
    if !is_inno_install() {
        open_browser(&release.html_url)?;
        return Ok(ApplyOutcome::OpenedBrowser);
    }

    #[cfg(not(windows))]
    let original = identity(&target).map_err(|e| UpdateError::disk(e.to_string()))?;
    let pubkey = signing_pubkey().map_err(UpdateError::signature)?;
    let expected_sha =
        fetch_and_verify_expected_sha(release, &pubkey, allow_localhost, false, false, cancel)?;

    static APPLY_SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = APPLY_SEQ.fetch_add(1, Ordering::Relaxed);

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let parent = target
            .parent()
            .ok_or_else(|| UpdateError::disk("AppImage missing parent directory"))?;
        let part = parent.join(format!(
            ".rpv-update-{}-{stamp}-{seq}.part",
            std::process::id()
        ));
        let result = (|| -> Result<ApplyOutcome, UpdateError> {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&part)
                .map_err(|e| UpdateError::disk(format!("{}: {e}", part.display())))?;
            http_download_into_file(
                &release.asset_url,
                &mut file,
                &part,
                release.asset_size,
                allow_localhost,
                cancel,
                &mut on_progress,
            )?;
            file.seek(SeekFrom::Start(0))
                .map_err(|e| UpdateError::disk(format!("{}: {e}", part.display())))?;
            let got_sha = sha256_reader(&mut file).map_err(UpdateError::disk)?;
            if got_sha != expected_sha {
                return Err(UpdateError::checksum(format!(
                    "checksum mismatch for {}",
                    release.asset_name
                )));
            }
            file.set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(|e| UpdateError::disk(format!("chmod: {e}")))?;
            file.sync_all()
                .map_err(|e| UpdateError::disk(format!("sync: {e}")))?;
            drop(file);
            on_installing();
            if cancel.is_cancelled() {
                return Err(UpdateError::cancelled());
            }
            let replacement = replace_verified(&target, &part, &expected_sha, original)
                .map_err(|e| UpdateError::disk(format!("replace AppImage: {e}")))?;
            Ok(ApplyOutcome::ReadyToRelaunch(replacement))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result
    }

    #[cfg(windows)]
    {
        let dir =
            std::env::temp_dir().join(format!("rpv-update-{}-{stamp}-{seq}", std::process::id()));
        fs::create_dir(&dir).map_err(|e| UpdateError::disk(format!("temp dir: {e}")))?;
        let setup = dir.join("rpv-setup.exe");
        let result = (|| -> Result<ApplyOutcome, UpdateError> {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&setup)
                .map_err(|e| UpdateError::disk(format!("{}: {e}", setup.display())))?;
            http_download_into_file(
                &release.asset_url,
                &mut file,
                &setup,
                release.asset_size,
                allow_localhost,
                cancel,
                &mut on_progress,
            )?;
            file.seek(SeekFrom::Start(0))
                .map_err(|e| UpdateError::disk(format!("{}: {e}", setup.display())))?;
            let got_sha = sha256_reader(&mut file).map_err(UpdateError::disk)?;
            if got_sha != expected_sha {
                return Err(UpdateError::checksum(format!(
                    "checksum mismatch for {}",
                    release.asset_name
                )));
            }
            file.sync_all()
                .map_err(|e| UpdateError::disk(format!("sync: {e}")))?;
            drop(file);
            on_installing();
            Command::new(&setup)
                .args(["--update", "--wait-pid", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| UpdateError::disk(format!("launch setup: {e}")))?;
            Ok(ApplyOutcome::Relaunched)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result
    }
}

pub fn download_and_apply(
    release: &Release,
    on_progress: impl FnMut(Option<u8>),
    on_installing: impl FnOnce(),
) -> Result<ApplyOutcome, String> {
    let cancel = CancelToken::default();
    download_and_apply_inner(release, &cancel, on_progress, on_installing).map_err(|e| e.detail)
}

// ---------------------------------------------------------------------------
// Async worker coordinator driven from the player event loop
// ---------------------------------------------------------------------------

pub struct Updater {
    status: Status,
    last_release: Option<Release>,
    in_flight: bool,
    cancel: CancelToken,
    worker: Option<std::thread::JoinHandle<()>>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Updater {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            status: Status::Idle,
            last_release: None,
            in_flight: false,
            cancel: CancelToken::default(),
            worker: None,
            tx,
            rx,
        }
    }

    pub fn cancel(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        // The rename can win the race against exit. The UI did not claim
        // these replacements, so there will be no relaunch to validate them.
        #[cfg(not(windows))]
        for event in self.poll() {
            if let Event::ReadyToRelaunch(r) = event
                && let Ok(_lock) = replacement_lock(&r.path)
                && unchanged(&r)
                && let Err(e) = fs::rename(&r.previous, &r.path)
            {
                eprintln!("rpv: rollback {}: {e}", r.previous.display());
            }
        }
        self.in_flight = false;
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight
    }

    pub fn maybe_check_background(&mut self, enabled: bool) {
        if !enabled || self.in_flight || managed_package().is_some() {
            return;
        }
        let Some(current) = current_version() else {
            return;
        };
        let now = unix_now_secs();
        if !should_auto_check(now) {
            eprintln!("rpv: auto-update check: skipped, checked less than an hour ago");
            return;
        }
        self.spawn_check(current, now, true);
    }

    /// A check that bypasses the interval and keeps errors quiet: opening the settings asks for
    /// one, so the panel's update row is current.
    pub fn check_quietly(&mut self) {
        if self.in_flight || !matches!(self.status, Status::Idle) || managed_package().is_some() {
            return;
        }
        if let Some(current) = current_version() {
            self.spawn_check(current, unix_now_secs(), true);
        }
    }

    pub fn check_now(&mut self) {
        if self.in_flight || managed_package().is_some() {
            return;
        }
        let current = current_version().unwrap_or_else(|| "0.0.0".to_owned());
        self.spawn_check(current, unix_now_secs(), false);
    }

    fn spawn_check(&mut self, current: String, now_secs: u64, quiet_errors: bool) {
        if let Some(prev) = self.worker.take() {
            let _ = prev.join();
        }
        self.cancel = CancelToken::default();
        self.in_flight = true;
        self.status = Status::Checking;
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        self.worker = Some(std::thread::spawn(move || {
            let state = if api_url_override().is_none() {
                load_check_state()
            } else {
                CheckState::default()
            };
            let if_none_match = if state.up_to_date_version.as_deref() == Some(strip_v(&current)) {
                state.etag.as_deref()
            } else {
                None
            };
            let res = check_latest_inner(&current, if_none_match, &cancel);
            if api_url_override().is_none() {
                match &res {
                    Ok(CheckOutcome::NotModified) => {
                        save_check_state(now_secs, if_none_match, Some(&current));
                    }
                    Ok(CheckOutcome::UpToDate { etag }) => {
                        save_check_state(now_secs, etag.as_deref(), Some(&current));
                    }
                    Ok(CheckOutcome::Available(_)) => {
                        // Neither the ETag nor the time is kept while a newer version is
                        // pending: every open checks again and shows the notice until installed.
                        save_check_state(0, None, None);
                    }
                    Err(e) if e.kind != UpdateErrorKind::Cancelled => {
                        save_check_state(
                            now_secs,
                            if_none_match,
                            state.up_to_date_version.as_deref(),
                        );
                    }
                    Err(_) => {}
                }
            }
            let next = match res {
                Ok(CheckOutcome::Available(release)) => {
                    eprintln!("rpv: update check: {} available", release.version);
                    Status::Available(release)
                }
                Ok(CheckOutcome::UpToDate { .. } | CheckOutcome::NotModified) => {
                    eprintln!("rpv: update check: up to date ({current})");
                    Status::UpToDate
                }
                Err(e) if e.kind == UpdateErrorKind::Cancelled => Status::Idle,
                Err(e) if quiet_errors => {
                    eprintln!("rpv: auto-update check: {e}");
                    Status::Idle
                }
                Err(e) => {
                    eprintln!("rpv: update check: {e}");
                    Status::Failed(e.kind)
                }
            };
            let _ = tx.send(Event::StatusChanged(next));
        }));
    }

    pub fn start_install(&mut self) {
        if self.in_flight || managed_package().is_some() {
            return;
        }
        let release = match (&self.status, &self.last_release) {
            (Status::Available(release), _) => release.clone(),
            (Status::Failed(_), Some(release)) => release.clone(),
            (Status::Failed(_), None) => {
                self.check_now();
                return;
            }
            _ => return,
        };
        if let Some(prev) = self.worker.take() {
            let _ = prev.join();
        }
        self.cancel = CancelToken::default();
        self.in_flight = true;
        let version = release.version.clone();
        self.status = Status::Downloading {
            version: version.clone(),
            percent: None,
        };
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        self.worker = Some(std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let v_prog = version.clone();
            let res = download_and_apply_inner(
                &release,
                &cancel,
                move |percent| {
                    let _ = tx_prog.send(Event::StatusChanged(Status::Downloading {
                        version: v_prog.clone(),
                        percent,
                    }));
                },
                || {
                    let _ = tx.send(Event::StatusChanged(Status::Installing {
                        version: version.clone(),
                    }));
                },
            );
            match res {
                Ok(ApplyOutcome::ReadyToRelaunch(path)) => {
                    let _ = tx.send(Event::ReadyToRelaunch(path));
                }
                Ok(ApplyOutcome::Relaunched) => {
                    let _ = tx.send(Event::ReadyToExit);
                }
                Ok(ApplyOutcome::OpenedBrowser) => {
                    let _ = tx.send(Event::StatusChanged(Status::Available(release)));
                }
                Err(e) if e.kind == UpdateErrorKind::Cancelled => {
                    let _ = tx.send(Event::StatusChanged(Status::Available(release)));
                }
                Err(e) => {
                    eprintln!("rpv: update install: {e}");
                    let _ = tx.send(Event::StatusChanged(Status::Failed(e.kind)));
                }
            }
        }));
    }

    /// Drains pending background events into `self.status` and returns them for the caller.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            match &ev {
                Event::StatusChanged(next) => {
                    self.in_flight = matches!(
                        next,
                        Status::Checking | Status::Downloading { .. } | Status::Installing { .. }
                    );
                    match next {
                        Status::Available(r) => self.last_release = Some(r.clone()),
                        Status::UpToDate => self.last_release = None,
                        _ => {}
                    }
                    self.status = next.clone();
                }
                Event::ReadyToRelaunch(_) | Event::ReadyToExit => {
                    self.in_flight = false;
                }
            }
            events.push(ev);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn appimage_relaunch_recovers_only_the_failed_candidate() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rpv-update-proof-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let target = dir.join("rpv.AppImage");
        let part = dir.join("verified.part");
        fs::write(&target, b"previous").unwrap();
        let original = identity(&target).unwrap();
        assert!(replace_verified(&target, &part, "", original).is_err());
        fs::write(&part, b"changed").unwrap();
        assert!(replace_verified(&target, &part, "", original).is_err());
        let sha = sha256_reader(&mut File::open(&part).unwrap()).unwrap();
        assert!(replace_verified(&target, &part, &sha, (0, 0)).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"previous");
        for body in [
            "bad executable",
            "#!/bin/sh\nexit 1\n",
            "#!/bin/sh\nexit 0\n",
        ] {
            fs::write(&part, body).unwrap();
            fs::set_permissions(&part, fs::Permissions::from_mode(0o700)).unwrap();
            let r = replace_verified(
                &target,
                &part,
                &sha256_reader(&mut File::open(&part).unwrap()).unwrap(),
                identity(&target).unwrap(),
            )
            .unwrap();
            let succeeds = body.contains("exit 0");
            assert_eq!(relaunch_appimage(&r).is_ok(), succeeds);
            assert_eq!(
                fs::read_to_string(&target).unwrap(),
                if succeeds { body } else { "previous" }
            );
            assert!(!r.previous.exists());
        }
        fs::write(&part, b"bad").unwrap();
        let r = replace_verified(
            &target,
            &part,
            &sha256_reader(&mut File::open(&part).unwrap()).unwrap(),
            identity(&target).unwrap(),
        )
        .unwrap();
        fs::write(&part, b"newer").unwrap();
        fs::rename(&part, &target).unwrap();
        assert!(relaunch_appimage(&r).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"newer");
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn parses_calver_and_semver_and_rejects_prereleases() {
        assert_eq!(parse_version("v2026.12.2"), Some(vec![2026, 12, 2]));
        assert_eq!(parse_version("V2026.12.10"), Some(vec![2026, 12, 10]));
        assert_eq!(parse_version("0.1.0"), Some(vec![0, 1, 0]));
        assert_eq!(parse_version("2026.12.2-beta"), None);
        assert_eq!(parse_version("2026.12.2-rc.1"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("2026"), None);

        assert!(is_newer("2026.12.2", "v2026.12.3"));
        assert!(is_newer("2026.12.9", "2026.12.10"));
        assert!(is_newer("2026.12.99", "2027.1.1"));
        assert!(!is_newer("2026.12.2", "2026.12.2"));
        assert!(!is_newer("2026.12.3", "2026.12.2"));
        assert!(!is_newer("2026.12.2", "2026.12.9-rc1"));

        // CalVer 2026.x -> SemVer 0.x transition epoch.
        assert!(is_newer("2026.12.12", "0.2.0"));
        assert!(is_newer("2026.12.12", "v0.2.0"));
        assert!(!is_newer("0.2.0", "2026.12.12"));
        assert!(is_newer("0.2.0", "0.2.1"));
        assert!(is_newer("0.2.0", "0.3.0"));
        assert!(!is_newer("0.2.1", "0.2.0"));
    }

    #[test]
    fn json_parser_accepts_stable_release_and_rejects_draft_or_prerelease() {
        let sample = r#"{
            "tag_name": "v2026.12.3",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/pedronalis/rpv/releases/tag/v2026.12.3",
            "body": "Notes with \"quotes\" and unicode \u00e9.",
            "assets": [
                {
                    "name": "rpv-setup.exe",
                    "size": 40156160,
                    "browser_download_url": "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/rpv-setup.exe"
                },
                {
                    "name": "rpv-x86_64.AppImage",
                    "size": 33376760,
                    "browser_download_url": "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/rpv-x86_64.AppImage"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": 190,
                    "browser_download_url": "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/SHA256SUMS.txt"
                },
                {
                    "name": "SHA256SUMS.txt.sig",
                    "size": 64,
                    "browser_download_url": "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/SHA256SUMS.txt.sig"
                }
            ]
        }"#;
        let win = parse_release_json_with(sample, "rpv-setup.exe", false).unwrap();
        assert_eq!(win.version, "2026.12.3");
        assert_eq!(win.asset_size, 40_156_160);
        assert!(win.checksums_url.is_some());
        assert!(win.checksums_sig_url.is_some());

        let lin = parse_release_json_with(sample, "rpv-x86_64.AppImage", false).unwrap();
        assert_eq!(lin.asset_size, 33_376_760);

        let pre = sample.replace("\"prerelease\": false", "\"prerelease\": true");
        assert!(parse_release_json_with(&pre, "rpv-setup.exe", false).is_err());

        let draft = sample.replace("\"draft\": false", "\"draft\": true");
        assert!(parse_release_json_with(&draft, "rpv-setup.exe", false).is_err());

        let untrusted = sample.replace(
            "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/rpv-setup.exe",
            "https://evil.example/rpv-setup.exe",
        );
        assert!(parse_release_json_with(&untrusted, "rpv-setup.exe", false).is_err());

        let untrusted_sig = sample.replace(
            "https://github.com/pedronalis/rpv/releases/download/v2026.12.3/SHA256SUMS.txt.sig",
            "https://evil.example/SHA256SUMS.txt.sig",
        );
        assert!(parse_release_json_with(&untrusted_sig, "rpv-setup.exe", false).is_err());
    }

    #[test]
    fn redirect_resolution_handles_relative_and_rejects_bad_schemes() {
        assert_eq!(
            resolve_redirect_url("https://github.com/a/b", "/c/d").unwrap(),
            "https://github.com/c/d"
        );
        assert_eq!(
            resolve_redirect_url(
                "https://github.com/a/b",
                "//objects.githubusercontent.com/x"
            )
            .unwrap(),
            "https://objects.githubusercontent.com/x"
        );
        assert_eq!(
            resolve_redirect_url("https://github.com/a/b", "https://evil.example/x").unwrap(),
            "https://evil.example/x"
        );
        assert!(resolve_redirect_url("https://github.com/a/b", "file:///etc/passwd").is_err());
        assert!(resolve_redirect_url("https://github.com/a/b", "relative/no-slash").is_err());
        assert!(resolve_redirect_url("https://github.com/a/b", "").is_err());
    }

    #[test]
    fn signed_checksums_verification_accepts_valid_and_rejects_tampered() {
        let dir = std::env::temp_dir().join(format!("rpv-sig-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("release.pem");
        let sums_path = dir.join("SHA256SUMS.txt");
        let sig_path = dir.join("SHA256SUMS.txt.sig");

        let sums = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  rpv-x86_64.AppImage\n";
        fs::write(&sums_path, sums).unwrap();

        if Command::new("openssl").arg("version").output().is_ok() {
            assert!(
                Command::new("openssl")
                    .args(["genpkey", "-algorithm", "ED25519", "-out"])
                    .arg(&pem)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            let pub_der = Command::new("openssl")
                .args(["pkey", "-in"])
                .arg(&pem)
                .args(["-pubout", "-outform", "DER"])
                .output()
                .unwrap();
            assert_eq!(pub_der.stdout.len(), 44);
            let pubkey: [u8; 32] = pub_der.stdout[12..44].try_into().unwrap();
            assert!(
                Command::new("openssl")
                    .args(["pkeyutl", "-sign", "-inkey"])
                    .arg(&pem)
                    .args(["-rawin", "-in"])
                    .arg(&sums_path)
                    .args(["-out"])
                    .arg(&sig_path)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            let sig = fs::read(&sig_path).unwrap();
            let verified = verify_signed_checksums(&pubkey, sums, &sig).unwrap();
            assert_eq!(
                parse_sha256sums(&verified, "rpv-x86_64.AppImage").as_deref(),
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            );
            // Tampered sums must fail before hash parsing.
            let mut tampered = sums.to_vec();
            tampered[0] = b'b';
            assert!(verify_signed_checksums(&pubkey, &tampered, &sig).is_err());
            // Tampered signature must fail.
            let mut bad_sig = sig.clone();
            bad_sig[0] ^= 0x01;
            assert!(verify_signed_checksums(&pubkey, sums, &bad_sig).is_err());
            // Wrong length signature must fail.
            assert!(verify_signed_checksums(&pubkey, sums, &sig[..63]).is_err());
            // Wrong pubkey (pinned key vs random test key) must fail.
            assert!(verify_signed_checksums(&RELEASE_SIGNING_PUBKEY, sums, &sig).is_err());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn http_transport_enforces_redirect_allowlist_hop_limit_and_max_bytes() {
        use std::io::{BufRead, BufReader, Write as IoWrite};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).is_err() || hdr.trim().is_empty() {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let resp: Vec<u8> = match path {
                    "/ok" => b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
                    "/redir-evil" => b"HTTP/1.1 302 Found\r\nLocation: https://evil.example/pwn\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/redir-http-evil" => b"HTTP/1.1 302 Found\r\nLocation: http://evil.example/pwn\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/5" => b"HTTP/1.1 302 Found\r\nLocation: /hop/4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/4" => b"HTTP/1.1 302 Found\r\nLocation: /hop/3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/3" => b"HTTP/1.1 302 Found\r\nLocation: /hop/2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/2" => b"HTTP/1.1 302 Found\r\nLocation: /hop/1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/1" => b"HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/hop/6" => b"HTTP/1.1 302 Found\r\nLocation: /hop/5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/big-cl" => {
                        let body = vec![b'A'; 4096];
                        let mut r = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        r.extend_from_slice(&body);
                        r
                    }
                    "/big-stream" => {
                        let body = vec![b'B'; 4096];
                        let mut r = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
                        r.extend_from_slice(&body);
                        r
                    }
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
        });

        let base = format!("http://{addr}");
        let backends = [false, true]; // false = curl (default), true = wget fallback
        for prefer_wget in backends {
            if prefer_wget && Command::new("wget").arg("--version").output().is_err() {
                continue;
            }
            if !prefer_wget && Command::new("curl").arg("--version").output().is_err() {
                continue;
            }
            let fetch = |path: &str, max_bytes: usize| -> Result<Vec<u8>, String> {
                let mut out = Vec::new();
                let cancel = CancelToken::default();
                http_fetch_unix(
                    &format!("{base}{path}"),
                    Some(max_bytes),
                    "10",
                    &[],
                    true,
                    prefer_wget,
                    &cancel,
                    |ev| {
                        match ev {
                            HttpEvent::Start(_) => out.clear(),
                            HttpEvent::Chunk(chunk) => out.extend_from_slice(chunk),
                        }
                        Ok(())
                    },
                )
                .map_err(|e| e.detail)?;
                Ok(out)
            };

            // 5 hops is within MAX_REDIRECTS=5.
            assert_eq!(fetch("/hop/5", 1024).unwrap(), b"ok");
            // 6 hops exceeds MAX_REDIRECTS=5.
            let err_hops = fetch("/hop/6", 1024).unwrap_err();
            assert!(
                err_hops.contains("too many redirects"),
                "backend wget={prefer_wget}: {err_hops}"
            );
            // Redirect to untrusted HTTPS host must be blocked.
            let err_evil = fetch("/redir-evil", 1024).unwrap_err();
            assert!(
                err_evil.contains("untrusted"),
                "backend wget={prefer_wget}: {err_evil}"
            );
            // Redirect to untrusted HTTP host must be blocked.
            let err_http = fetch("/redir-http-evil", 1024).unwrap_err();
            assert!(
                err_http.contains("localhost"),
                "backend wget={prefer_wget}: {err_http}"
            );
            // Body exceeding max_bytes (both with and without Content-Length) must be rejected.
            let err_cl = fetch("/big-cl", 512).unwrap_err();
            assert!(
                err_cl.contains("exceeds limit"),
                "backend wget={prefer_wget}: {err_cl}"
            );
            let err_stream = fetch("/big-stream", 512).unwrap_err();
            assert!(
                err_stream.contains("exceeds limit"),
                "backend wget={prefer_wget}: {err_stream}"
            );
        }

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }

    #[test]
    fn url_validation_blocks_spoofing_and_untrusted_hosts() {
        assert!(
            validate_url(
                "https://api.github.com/repos/pedronalis/rpv/releases/latest",
                false
            )
            .is_ok()
        );
        assert!(
            validate_url(
                "https://objects.githubusercontent.com/github-production-release-asset/1",
                false
            )
            .is_ok()
        );
        assert!(validate_url("https://github.com@evil.com/a", false).is_err());
        assert!(validate_url("https://evil.com\\.github.com/a", false).is_err());
        assert!(validate_url("https://[github.com].evil.com/a", false).is_err());
        assert!(validate_url("https://github.com:8443/pedronalis/rpv", false).is_err());
        assert!(validate_url("https://github.com:443/pedronalis/rpv", false).is_ok());
        assert!(validate_url("https://g\u{00ed}thub.com/pedronalis/rpv", false).is_err());
        assert!(validate_url("http://github.com/pedronalis/rpv", false).is_err());
        assert!(validate_url("http://127.0.0.1:8080/latest", false).is_err());
        assert!(validate_url("http://127.0.0.1:8080/latest", true).is_ok());
        assert!(validate_url("http://evil.com/latest", true).is_err());
        assert_eq!(
            parse_signed_checksums_version("# rpv-version: v2026.12.9\nabc  rpv\n").as_deref(),
            Some("2026.12.9")
        );
        assert_eq!(parse_signed_checksums_version("abc  rpv\n"), None);
    }

    #[test]
    fn sha256_streaming_and_sums_parser_verify_or_reject_corruption() {
        let dir = std::env::temp_dir().join(format!("rpv-sha-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("payload.bin");
        let data = vec![0x5a_u8; 200_000];
        fs::write(&file, &data).unwrap();
        let digest = sha256_file(&file).unwrap();
        let expected_sums = format!(
            "{}  rpv-setup.exe\n{digest}  target/appimage/rpv-x86_64.AppImage\n",
            "0".repeat(64)
        );
        assert_eq!(
            parse_sha256sums(&expected_sums, "rpv-x86_64.AppImage").as_deref(),
            Some(digest.as_str())
        );
        assert_eq!(
            parse_sha256sums(&expected_sums, "rpv-setup.exe").as_deref(),
            Some("0000000000000000000000000000000000000000000000000000000000000000")
        );
        // Flip one byte and confirm hash mismatch.
        let mut corrupted = data;
        corrupted[12345] ^= 0xff;
        fs::write(&file, &corrupted).unwrap();
        assert_ne!(sha256_file(&file).unwrap(), digest);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_parser_validates_surrogates_and_runs_linearly_on_large_strings() {
        // Valid surrogate pair -> 😀 (U+1F600).
        let ok = JsonParser::new(r#"{"s":"\uD83D\uDE00"}"#)
            .parse_value(0)
            .unwrap();
        assert_eq!(ok.get("s").and_then(Json::as_str), Some("😀"));

        // High surrogate followed by non-low escape must error (never underflow).
        assert!(
            JsonParser::new(r#"{"s":"\uD83D\u0041"}"#)
                .parse_value(0)
                .is_err()
        );
        // High surrogate without following \u escape must error.
        assert!(
            JsonParser::new(r#"{"s":"\uD83Dabc"}"#)
                .parse_value(0)
                .is_err()
        );
        // Lone low surrogate must error.
        assert!(JsonParser::new(r#"{"s":"\uDC00"}"#).parse_value(0).is_err());
        // Unescaped control character must error.
        assert!(JsonParser::new("{\"s\":\"a\nb\"}").parse_value(0).is_err());

        // Large 512 KiB string parses linearly well under 250 ms even in debug builds.
        let big_payload = "é".repeat(256 * 1024);
        let big_json = format!(r#"{{"body":"{big_payload}"}}"#);
        let t0 = std::time::Instant::now();
        let parsed = JsonParser::new(&big_json).parse_value(0).unwrap();
        assert_eq!(
            parsed.get("body").and_then(Json::as_str),
            Some(big_payload.as_str())
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "linear JSON string parse took {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn clock_rollback_and_etag_state_roundtrip() {
        let interval = CHECK_INTERVAL.as_secs();
        assert!(!check_due(100_000, 100_000 + interval - 1));
        assert!(check_due(100_000, 100_000 + interval));
        // Clock jumped backward -> due immediately instead of stalling forever.
        assert!(check_due(200_000, 100_000));
        // A pending release is saved with time 0: the next open checks again.
        let pending = parse_check_state(&format_check_state(0, None, None));
        assert!(check_due(pending.last_secs.unwrap(), 1_700_000_000));

        // Legacy 1-line timestamp file still parses cleanly.
        let legacy = parse_check_state("1700000000\n");
        assert_eq!(legacy.last_secs, Some(1_700_000_000));
        assert_eq!(legacy.etag, None);

        // Full ETag + version state round-trips.
        let formatted = format_check_state(1_700_000_000, Some("W/\"abc123\""), Some("v2026.12.3"));
        let parsed = parse_check_state(&formatted);
        assert_eq!(parsed.last_secs, Some(1_700_000_000));
        assert_eq!(parsed.etag.as_deref(), Some("W/\"abc123\""));
        assert_eq!(parsed.up_to_date_version.as_deref(), Some("2026.12.3"));
    }

    #[test]
    fn install_location_matching_and_stale_temp_cleanup() {
        // Inno Setup installs to `{app}\bin\rpv.exe` while `InstallLocation` stores `{app}`.
        assert!(install_location_matches(
            r"C:\Users\Pedro\AppData\Local\Programs\rpv\",
            Path::new(r"\\?\c:\users\pedro\appdata\local\programs\rpv\bin\rpv.exe")
        ));
        assert!(install_location_matches(
            r"C:\Users\Pedro\AppData\Local\Programs\rpv\",
            Path::new(r"\\?\c:\users\pedro\appdata\local\programs\rpv\rpv.exe")
        ));
        assert!(!install_location_matches(
            r"C:\Users\Pedro\AppData\Local\Programs\rpv",
            Path::new(r"D:\Downloads\rpv-portable\bin\rpv.exe")
        ));
        assert!(!install_location_matches(
            r"C:\Users\Pedro\AppData\Local\Programs\rpv",
            Path::new(r"D:\Downloads\rpv-portable\rpv.exe")
        ));

        let dir = std::env::temp_dir().join(format!("rpv-stale-cleanup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("rpv-update-11111-999")).unwrap();
        fs::write(dir.join("rpv-update-11111-999/rpv-setup.exe"), b"old").unwrap();
        fs::create_dir_all(dir.join("rpv-update-22222-999")).unwrap();
        fs::create_dir_all(dir.join("rpv-update-backup")).unwrap();
        fs::write(dir.join("rpv-update-backup/keep.txt"), b"user").unwrap();
        fs::write(dir.join(".rpv-update-11111-999-0.part"), b"partial").unwrap();
        fs::write(dir.join(".rpv-update-22222.part"), b"active").unwrap();
        fs::write(dir.join("keep-me.txt"), b"ok").unwrap();

        // With `clean_dirs = false` (AppImage parent dir), directories are never deleted.
        cleanup_stale_temp_in_with(&dir, 22222, false, Duration::ZERO);
        assert!(dir.join("rpv-update-11111-999").exists());
        assert!(dir.join("rpv-update-backup").exists());
        assert!(!dir.join(".rpv-update-11111-999-0.part").exists());
        assert!(dir.join(".rpv-update-22222.part").exists());

        // With `clean_dirs = true` (temp dir), only strict `rpv-update-<pid>-<stamp>` dirs are removed;
        // user directories like `rpv-update-backup` are preserved.
        cleanup_stale_temp_in(&dir, 22222);

        assert!(!dir.join("rpv-update-11111-999").exists());
        assert!(dir.join("rpv-update-22222-999").exists());
        assert!(dir.join("rpv-update-backup/keep.txt").exists());
        assert!(dir.join(".rpv-update-22222.part").exists());
        assert!(dir.join("keep-me.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(not(windows))]
    #[test]
    fn http_transport_handles_etag_304_and_cancellation_cleans_part_file() {
        use std::io::{BufRead, BufReader, Write as IoWrite};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicBool;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                let mut if_none_match = None;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).is_err() || hdr.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = hdr.split_once(':')
                        && k.trim().eq_ignore_ascii_case("if-none-match")
                    {
                        if_none_match = Some(v.trim().to_owned());
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                match path {
                    "/release" => {
                        if if_none_match.as_deref() == Some("\"v1-tag\"") {
                            let _ = stream.write_all(
                                b"HTTP/1.1 304 Not Modified\r\nETag: \"v1-tag\"\r\nConnection: close\r\n\r\n",
                            );
                        } else {
                            let body = b"{\"ok\":true}";
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nETag: \"v1-tag\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(body);
                        }
                        let _ = stream.flush();
                    }
                    "/slow" => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n",
                        );
                        let _ = stream.write_all(&[b'x'; 4096]);
                        let _ = stream.flush();
                        // Drip slowly until client cancels and closes.
                        for _ in 0..100 {
                            if stop_srv.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                            if stream.write_all(&[b'y'; 64]).is_err() {
                                break;
                            }
                            let _ = stream.flush();
                        }
                    }
                    _ => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            }
        });

        let base = format!("http://{addr}");
        let cancel = CancelToken::default();
        for prefer_wget in [false, true] {
            if prefer_wget && Command::new("wget").arg("--version").output().is_err() {
                continue;
            }
            if !prefer_wget && Command::new("curl").arg("--version").output().is_err() {
                continue;
            }
            // Initial fetch gets 200 + ETag.
            let mut body = Vec::new();
            let got = http_fetch_unix(
                &format!("{base}/release"),
                Some(4096),
                "10",
                &[],
                true,
                prefer_wget,
                &cancel,
                |ev| {
                    if let HttpEvent::Chunk(c) = ev {
                        body.extend_from_slice(c);
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(body, b"{\"ok\":true}");
            let etag = got.flatten().expect("ETag should be parsed");
            assert_eq!(etag, "\"v1-tag\"");

            // Conditional fetch with If-None-Match gets None (304 Not Modified).
            let cond = http_fetch_unix(
                &format!("{base}/release"),
                Some(4096),
                "10",
                &[format!("If-None-Match: {etag}")],
                true,
                prefer_wget,
                &cancel,
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(cond, None, "backend wget={prefer_wget} should report 304");
        }

        // Cancel mid-download kills curl and cleans up the `.part` file promptly.
        let part_dir = std::env::temp_dir().join(format!("rpv-cancel-test-{}", std::process::id()));
        fs::create_dir_all(&part_dir).unwrap();
        let part = part_dir.join(".rpv-update-cancel.part");
        let cancel_dl = CancelToken::default();
        let cancel_trigger = cancel_dl.clone();
        let part_dl = part.clone();
        let url_slow = format!("{base}/slow");
        let worker = std::thread::spawn(move || {
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&part_dl)
                .unwrap();
            let res = http_download_into_file(
                &url_slow,
                &mut file,
                &part_dl,
                1_048_576,
                true,
                &cancel_dl,
                |_| {},
            );
            drop(file);
            if res.is_err() {
                let _ = fs::remove_file(&part_dl);
            }
            res
        });
        // Wait briefly until partial bytes hit disk, then cancel.
        for _ in 0..40 {
            if part.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        cancel_trigger.cancel();
        let err = worker.join().unwrap().unwrap_err();
        assert_eq!(err.kind, UpdateErrorKind::Cancelled);
        assert!(!part.exists(), "cancelled download must remove .part file");
        let _ = fs::remove_dir_all(&part_dir);

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }

    #[test]
    fn redirect_tag_parser_accepts_official_repo_and_rejects_spoofing() {
        assert_eq!(
            parse_release_redirect_url(
                "https://github.com/pedronalis/rpv/releases/tag/v0.2.1",
                false
            ),
            Some((
                "https://github.com/pedronalis/rpv".to_owned(),
                "v0.2.1".to_owned()
            ))
        );
        assert_eq!(
            parse_release_redirect_url(
                "https://GITHUB.COM:443/pedronalis/rpv/releases/tag/v0.2.1?x=1#top",
                false
            ),
            Some((
                "https://github.com/pedronalis/rpv".to_owned(),
                "v0.2.1".to_owned()
            ))
        );

        // Spoofed owners, hosts, extra path segments, invalid tags, and http:// must be rejected.
        for bad in [
            "https://github.com/evil/rpv/releases/tag/v9.9.9",
            "https://evil.example/pedronalis/rpv/releases/tag/v9.9.9",
            "https://github.com/pedronalis/rpv/releases/tag/v0.2.1/extra",
            "https://github.com/pedronalis/rpv/releases/tag/",
            "https://github.com/pedronalis/rpv/releases/tag/.",
            "https://github.com/pedronalis/rpv/releases/tag/..",
            "https://github.com/pedronalis/rpv/releases/tag/v0.2.1%2fpwn",
            "https://github.com/pedronalis/rpv/releases/tag/v0.2.1 pwn",
            "http://github.com/pedronalis/rpv/releases/tag/v0.2.1",
            "http://127.0.0.1:8080/releases/tag/v0.2.1",
        ] {
            assert_eq!(
                parse_release_redirect_url(bad, false),
                None,
                "should reject {bad}"
            );
        }

        // Localhost override URLs.
        assert_eq!(
            parse_release_redirect_url("http://127.0.0.1:8080/releases/tag/v0.2.1", true),
            Some(("http://127.0.0.1:8080".to_owned(), "v0.2.1".to_owned()))
        );
        assert_eq!(
            parse_release_redirect_url(
                "http://127.0.0.1:8080/pedronalis/rpv/releases/tag/v0.2.1",
                true
            ),
            Some((
                "http://127.0.0.1:8080/pedronalis/rpv".to_owned(),
                "v0.2.1".to_owned()
            ))
        );

        // Releases index URLs (no stable release published yet).
        assert!(is_releases_index_url(
            "https://github.com/pedronalis/rpv/releases",
            false
        ));
        assert!(is_releases_index_url(
            "https://github.com/pedronalis/rpv/releases/",
            false
        ));
        assert!(!is_releases_index_url(
            "https://github.com/evil/rpv/releases",
            false
        ));
        assert!(is_releases_index_url(
            "http://127.0.0.1:8080/releases",
            true
        ));

        // Release construction from tag.
        assert!(
            build_release_from_redirect(
                "https://github.com/pedronalis/rpv",
                "v0.2.2-rc.1",
                "rpv-x86_64.AppImage",
                false
            )
            .is_err()
        );
        let rel = build_release_from_redirect(
            "https://github.com/pedronalis/rpv",
            "v0.2.2",
            "rpv-x86_64.AppImage",
            false,
        )
        .unwrap();
        assert_eq!(rel.version, "0.2.2");
        assert_eq!(rel.tag, "v0.2.2");
        assert_eq!(
            rel.html_url,
            "https://github.com/pedronalis/rpv/releases/tag/v0.2.2"
        );
        assert_eq!(
            rel.asset_url,
            "https://github.com/pedronalis/rpv/releases/download/v0.2.2/rpv-x86_64.AppImage"
        );
        assert_eq!(rel.asset_size, 0);
        assert_eq!(
            rel.checksums_url.as_deref(),
            Some("https://github.com/pedronalis/rpv/releases/download/v0.2.2/SHA256SUMS.txt")
        );
        assert_eq!(
            rel.checksums_sig_url.as_deref(),
            Some("https://github.com/pedronalis/rpv/releases/download/v0.2.2/SHA256SUMS.txt.sig")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn web_redirect_check_covers_up_to_date_signed_newer_failures_and_fallback_backends() {
        use std::io::{BufRead, BufReader, Write as IoWrite};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        if Command::new("openssl").arg("version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rpv-redir-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("release.pem");
        assert!(
            Command::new("openssl")
                .args(["genpkey", "-algorithm", "ED25519", "-out"])
                .arg(&pem)
                .output()
                .unwrap()
                .status
                .success()
        );
        let pub_der = Command::new("openssl")
            .args(["pkey", "-in"])
            .arg(&pem)
            .args(["-pubout", "-outform", "DER"])
            .output()
            .unwrap();
        let pubkey: [u8; 32] = pub_der.stdout[12..44].try_into().unwrap();

        let sign_payload = |name: &str, contents: &[u8]| -> (Vec<u8>, Vec<u8>) {
            let p = dir.join(name);
            let s = dir.join(format!("{name}.sig"));
            fs::write(&p, contents).unwrap();
            assert!(
                Command::new("openssl")
                    .args(["pkeyutl", "-sign", "-inkey"])
                    .arg(&pem)
                    .args(["-rawin", "-in"])
                    .arg(&p)
                    .args(["-out"])
                    .arg(&s)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            (contents.to_vec(), fs::read(&s).unwrap())
        };

        let asset = platform_asset_name();
        let valid_sums_str = format!("# rpv-version: 0.2.2\n{}  {asset}\n", "a".repeat(64));
        let (sums_ok, sig_ok) = sign_payload("sums_ok.txt", valid_sums_str.as_bytes());
        let mut sig_bad = sig_ok.clone();
        sig_bad[0] ^= 0xff;
        let (sums_no_asset, sig_no_asset) = sign_payload(
            "sums_no_asset.txt",
            format!("# rpv-version: 0.2.2\n{}  other-file.bin\n", "b".repeat(64)).as_bytes(),
        );
        let (sums_wrong_ver, sig_wrong_ver) = sign_payload(
            "sums_wrong_ver.txt",
            format!("# rpv-version: 0.2.0\n{}  {asset}\n", "c".repeat(64)).as_bytes(),
        );
        let download_payload = vec![0x42_u8; 4096];

        let tag_html_hits = Arc::new(AtomicUsize::new(0));
        let sums_hits = Arc::new(AtomicUsize::new(0));
        let releases_index_hits = Arc::new(AtomicUsize::new(0));
        let fallback_hits = Arc::new(AtomicUsize::new(0));

        let tag_html_hits_srv = Arc::clone(&tag_html_hits);
        let sums_hits_srv = Arc::clone(&sums_hits);
        let releases_index_hits_srv = Arc::clone(&releases_index_hits);
        let fallback_hits_srv = Arc::clone(&fallback_hits);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let json_body = format!(
            r#"{{"tag_name":"v0.2.3","draft":false,"prerelease":false,"html_url":"{base}/releases/tag/v0.2.3","assets":[{{"name":"{asset}","size":1234,"browser_download_url":"{base}/releases/download/v0.2.3/{asset}"}}]}}"#
        );

        let download_payload_srv = download_payload.clone();
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).is_err() || hdr.trim().is_empty() {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let resp: Vec<u8> = match path {
                    "/latest-same" => b"HTTP/1.1 302 Found\r\nLocation: /releases/tag/v0.2.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-chain" => b"HTTP/1.1 302 Found\r\nLocation: /latest-same\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-none" => b"HTTP/1.1 302 Found\r\nLocation: /releases\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/releases" => {
                        releases_index_hits_srv.fetch_add(1, Ordering::Relaxed);
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhtml".to_vec()
                    }
                    "/releases/tag/v0.2.1" | "/releases/tag/v0.2.2-rc.1" => {
                        tag_html_hits_srv.fetch_add(1, Ordering::Relaxed);
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhtml".to_vec()
                    }
                    "/latest-new" => b"HTTP/1.1 302 Found\r\nLocation: /ok-signed/releases/tag/v0.2.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/ok-signed/releases/download/v0.2.2/SHA256SUMS.txt" => {
                        sums_hits_srv.fetch_add(1, Ordering::Relaxed);
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sums_ok.len()).into_bytes();
                        r.extend_from_slice(&sums_ok);
                        r
                    }
                    "/ok-signed/releases/download/v0.2.2/SHA256SUMS.txt.sig" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sig_ok.len()).into_bytes();
                        r.extend_from_slice(&sig_ok);
                        r
                    }
                    "/latest-no-asset" => b"HTTP/1.1 302 Found\r\nLocation: /no-asset/releases/tag/v0.2.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/no-asset/releases/download/v0.2.2/SHA256SUMS.txt" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sums_no_asset.len()).into_bytes();
                        r.extend_from_slice(&sums_no_asset);
                        r
                    }
                    "/no-asset/releases/download/v0.2.2/SHA256SUMS.txt.sig" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sig_no_asset.len()).into_bytes();
                        r.extend_from_slice(&sig_no_asset);
                        r
                    }
                    "/latest-bad-sig" => b"HTTP/1.1 302 Found\r\nLocation: /bad-sig/releases/tag/v0.2.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/bad-sig/releases/download/v0.2.2/SHA256SUMS.txt" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sums_ok.len()).into_bytes();
                        r.extend_from_slice(&sums_ok);
                        r
                    }
                    "/bad-sig/releases/download/v0.2.2/SHA256SUMS.txt.sig" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sig_bad.len()).into_bytes();
                        r.extend_from_slice(&sig_bad);
                        r
                    }
                    "/latest-wrong-ver" => b"HTTP/1.1 302 Found\r\nLocation: /wrong-ver/releases/tag/v0.2.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/wrong-ver/releases/download/v0.2.2/SHA256SUMS.txt" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sums_wrong_ver.len()).into_bytes();
                        r.extend_from_slice(&sums_wrong_ver);
                        r
                    }
                    "/wrong-ver/releases/download/v0.2.2/SHA256SUMS.txt.sig" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sig_wrong_ver.len()).into_bytes();
                        r.extend_from_slice(&sig_wrong_ver);
                        r
                    }
                    "/latest-missing-sums" => b"HTTP/1.1 302 Found\r\nLocation: /missing-sums/releases/tag/v0.2.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-pre" => b"HTTP/1.1 302 Found\r\nLocation: /releases/tag/v0.2.2-rc.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-evil" => b"HTTP/1.1 302 Found\r\nLocation: https://evil.example/releases/tag/v9.9.9\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-403" => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/latest-html" => b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<html></html>".to_vec(),
                    "/latest-json" => {
                        fallback_hits_srv.fetch_add(1, Ordering::Relaxed);
                        let mut r = format!("HTTP/1.1 200 OK\r\nETag: \"j1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", json_body.len()).into_bytes();
                        r.extend_from_slice(json_body.as_bytes());
                        r
                    }
                    "/dl-redir" => b"HTTP/1.1 302 Found\r\nLocation: /dl-bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/dl-bin" => {
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", download_payload_srv.len()).into_bytes();
                        r.extend_from_slice(&download_payload_srv);
                        r
                    }
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
        });

        let cancel = CancelToken::default();
        for prefer_wget in [false, true] {
            if prefer_wget && Command::new("wget").arg("--version").output().is_err() {
                continue;
            }
            if !prefer_wget && Command::new("curl").arg("--version").output().is_err() {
                continue;
            }

            let run = |path: &str, current: &str| {
                check_latest_with_endpoints(
                    &format!("{base}{path}"),
                    None,
                    current,
                    None,
                    true,
                    prefer_wget,
                    &pubkey,
                    &cancel,
                )
            };

            let tag_hits_before = tag_html_hits.load(Ordering::Relaxed);
            let sums_hits_before = sums_hits.load(Ordering::Relaxed);
            assert!(matches!(
                run("/latest-same", "0.2.1").unwrap(),
                CheckOutcome::UpToDate { etag: None }
            ));
            assert!(matches!(
                run("/latest-chain", "0.2.1").unwrap(),
                CheckOutcome::UpToDate { etag: None }
            ));
            assert!(matches!(
                run("/latest-none", "0.2.1").unwrap(),
                CheckOutcome::UpToDate { etag: None }
            ));
            assert_eq!(tag_html_hits.load(Ordering::Relaxed), tag_hits_before);
            assert_eq!(sums_hits.load(Ordering::Relaxed), sums_hits_before);
            assert_eq!(releases_index_hits.load(Ordering::Relaxed), 0);

            let CheckOutcome::Available(rel) = run("/latest-new", "0.2.1").unwrap() else {
                panic!("expected Available for signed redirect release");
            };
            assert_eq!(rel.version, "0.2.2");
            assert_eq!(rel.tag, "v0.2.2");
            assert_eq!(rel.asset_size, 0);
            assert_eq!(
                rel.asset_url,
                format!("{base}/ok-signed/releases/download/v0.2.2/{asset}")
            );

            assert_eq!(
                run("/latest-no-asset", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Unsupported)
            );
            assert_eq!(
                run("/latest-bad-sig", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Signature)
            );
            assert_eq!(
                run("/latest-wrong-ver", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Signature)
            );
            assert_eq!(
                run("/latest-missing-sums", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Unsupported)
            );
            assert_eq!(
                run("/latest-pre", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Unsupported)
            );
            assert_eq!(tag_html_hits.load(Ordering::Relaxed), tag_hits_before);
            assert_eq!(
                run("/latest-evil", "0.2.1").err().map(|e| e.kind),
                Some(UpdateErrorKind::Signature)
            );

            // JSON response compatibility (mock API).
            let CheckOutcome::Available(rel_json) = run("/latest-json", "0.2.1").unwrap() else {
                panic!("expected Available for JSON response");
            };
            assert_eq!(rel_json.version, "0.2.3");
            assert_eq!(rel_json.asset_size, 1234);

            // Fallback triggers on Phase A HttpStatus/Unsupported, never on Phase B Signature error.
            let fb_before = fallback_hits.load(Ordering::Relaxed);
            let CheckOutcome::Available(fb_rel) = check_latest_with_endpoints(
                &format!("{base}/latest-403"),
                Some(&format!("{base}/latest-json")),
                "0.2.1",
                None,
                true,
                prefer_wget,
                &pubkey,
                &cancel,
            )
            .unwrap() else {
                panic!("expected fallback Available after 403");
            };
            assert_eq!(fb_rel.version, "0.2.3");
            assert_eq!(fallback_hits.load(Ordering::Relaxed), fb_before + 1);

            let CheckOutcome::Available(fb_html) = check_latest_with_endpoints(
                &format!("{base}/latest-html"),
                Some(&format!("{base}/latest-json")),
                "0.2.1",
                None,
                true,
                prefer_wget,
                &pubkey,
                &cancel,
            )
            .unwrap() else {
                panic!("expected fallback Available after non-JSON 200");
            };
            assert_eq!(fb_html.version, "0.2.3");
            assert_eq!(fallback_hits.load(Ordering::Relaxed), fb_before + 2);

            let sig_err = check_latest_with_endpoints(
                &format!("{base}/latest-bad-sig"),
                Some(&format!("{base}/latest-json")),
                "0.2.1",
                None,
                true,
                prefer_wget,
                &pubkey,
                &cancel,
            )
            .err()
            .unwrap();
            assert_eq!(sig_err.kind, UpdateErrorKind::Signature);
            assert_eq!(fallback_hits.load(Ordering::Relaxed), fb_before + 2);
        }

        // Download with expected_size = 0 still derives total from Content-Length and reaches 100%.
        let dl_path = dir.join("downloaded.bin");
        let mut dl_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&dl_path)
            .unwrap();
        let mut progresses = Vec::new();
        http_download_into_file(
            &format!("{base}/dl-redir"),
            &mut dl_file,
            &dl_path,
            0,
            true,
            &cancel,
            |pct| progresses.push(pct),
        )
        .unwrap();
        assert_eq!(progresses.last().copied(), Some(Some(100)));
        assert_eq!(fs::read(&dl_path).unwrap(), download_payload);

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "hits live github.com/pedronalis/rpv/releases/latest"]
    fn live_github_web_redirect_check() {
        assert_eq!(check_latest("0.2.1").unwrap(), None);
        let rel = check_latest("0.2.0")
            .unwrap()
            .expect("expected newer release than 0.2.0");
        assert!(is_newer("0.2.0", &rel.version));
        assert!(
            rel.html_url
                .starts_with("https://github.com/pedronalis/rpv/releases/tag/")
        );
        assert!(rel.asset_url.ends_with(platform_asset_name()));
        assert!(rel.checksums_url.is_some());
        assert!(rel.checksums_sig_url.is_some());
    }

    #[test]
    fn managed_package_detects_flatpak_msix_and_marker() {
        let dir = std::env::temp_dir().join(format!("rpv-managed-test-{}", std::process::id()));
        let bin = dir.join("bin");
        let share = dir.join("share/rpv");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&share).unwrap();
        let exe = bin.join("rpv");

        assert_eq!(managed_package_from(Some(&exe), None, false, false), None);
        assert_eq!(
            managed_package_from(Some(&exe), Some("io.github.pedronalis.rpv"), false, false),
            Some("flatpak")
        );
        assert_eq!(
            managed_package_from(Some(&exe), None, true, false),
            Some("flatpak")
        );
        assert_eq!(
            managed_package_from(Some(&exe), None, false, true),
            Some("msix")
        );

        let marker = share.join("managed-package");
        fs::write(&marker, "msix\n").unwrap();
        assert_eq!(
            managed_package_from(Some(&exe), None, false, false),
            Some("msix")
        );
        fs::write(&marker, "aur\n").unwrap();
        assert_eq!(
            managed_package_from(Some(&exe), None, false, false),
            Some("aur")
        );
        fs::write(&marker, "snap\n").unwrap();
        assert_eq!(
            managed_package_from(Some(&exe), None, false, false),
            Some("package")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_policy_retries_transient_errors_and_skips_fatal_or_4xx() {
        assert!(is_retryable_error(&UpdateError::network("reset")));
        for code in [408, 429, 500, 502, 503, 504] {
            assert!(
                is_retryable_error(&UpdateError::http_status(format!("HTTP {code}"))),
                "expected HTTP {code} to be retryable"
            );
        }
        for code in [400, 401, 403, 404, 410] {
            assert!(
                !is_retryable_error(&UpdateError::http_status(format!("HTTP {code}"))),
                "expected HTTP {code} NOT to be retryable"
            );
        }
        for err in [
            UpdateError::signature("bad sig"),
            UpdateError::checksum("bad sha"),
            UpdateError::cancelled(),
            UpdateError::unsupported("unsupported"),
            UpdateError::disk("full"),
            UpdateError::new(UpdateErrorKind::Unknown, "unknown"),
        ] {
            assert!(!is_retryable_error(&err), "unexpected retry for {err}");
        }

        let cancel = CancelToken::default();
        let mut calls = 0u32;
        let ok = retry_transient(3, Duration::ZERO, &cancel, |n| {
            calls += 1;
            if n < 2 {
                Err(UpdateError::http_status("HTTP 503"))
            } else {
                Ok(42)
            }
        });
        assert_eq!(ok.unwrap(), 42);
        assert_eq!(calls, 3);

        let mut fatal_calls = 0u32;
        let err = retry_transient::<()>(3, Duration::ZERO, &cancel, |_| {
            fatal_calls += 1;
            Err(UpdateError::http_status("HTTP 403"))
        });
        assert_eq!(err.unwrap_err().detail, "HTTP 403");
        assert_eq!(fatal_calls, 1);
    }

    #[test]
    fn content_range_parser_and_resume_plan_cover_206_200_416_and_overflow() {
        assert_eq!(
            parse_content_range("bytes 10-19/100"),
            Some((10, Some(19), Some(100)))
        );
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((0, Some(9), None)));
        assert_eq!(parse_content_range("bytes 20-10/100"), None);
        assert_eq!(parse_content_range("bytes 90-100/100"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_unsatisfied_range_total("bytes */1024"), Some(1024));
        assert_eq!(parse_unsatisfied_range_total("bytes 0-9/1024"), None);

        let p206 = plan_resume(
            10,
            &HttpStartInfo {
                status: 206,
                content_length: Some(90),
                content_range: Some("bytes 10-99/100".to_owned()),
                etag: Some("\"v1\"".to_owned()),
            },
            100,
            1024,
        );
        assert_eq!(
            p206,
            ResumePlan::AppendFrom {
                offset: 10,
                total: Some(100)
            }
        );

        let p200 = plan_resume(
            10,
            &HttpStartInfo {
                status: 200,
                content_length: Some(100),
                content_range: None,
                etag: None,
            },
            100,
            1024,
        );
        assert_eq!(p200, ResumePlan::ResetToZero { total: Some(100) });

        let p416_done = plan_resume(
            100,
            &HttpStartInfo {
                status: 416,
                content_length: None,
                content_range: Some("bytes */100".to_owned()),
                etag: None,
            },
            100,
            1024,
        );
        assert_eq!(p416_done, ResumePlan::AlreadyComplete { total: 100 });

        let p416_bad = plan_resume(
            50,
            &HttpStartInfo {
                status: 416,
                content_length: None,
                content_range: Some("bytes */100".to_owned()),
                etag: None,
            },
            100,
            1024,
        );
        assert!(matches!(p416_bad, ResumePlan::Reject(_)));

        let p_overflow = plan_resume(
            u64::MAX - 1,
            &HttpStartInfo {
                status: 206,
                content_length: None,
                content_range: Some(format!("bytes {}-{}/{}", u64::MAX - 1, u64::MAX, u64::MAX)),
                etag: None,
            },
            0,
            1024,
        );
        assert!(matches!(p_overflow, ResumePlan::Reject(_)));
    }

    #[cfg(not(windows))]
    #[test]
    fn discover_latest_retries_transient_503_before_succeeding() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_srv = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                let resp = if n < 2 {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                } else {
                    let body = r#"{"tag_name":"v1.0.0"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"abc\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let cancel = CancelToken::default();
        let url = format!("http://{addr}/releases/latest");
        let got = discover_latest_from_url_with_delay(
            &url,
            None,
            true,
            false,
            Duration::from_millis(10),
            &cancel,
        )
        .unwrap();
        let _ = handle.join();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(matches!(got, DiscoveredLatest::JsonBody { .. }));
    }

    #[cfg(not(windows))]
    #[test]
    fn http_download_resumes_after_mid_stream_drop_with_206_and_falls_back_on_200() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        use std::io::{BufRead, BufReader};
        let payload: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(37) % 251) as u8)
            .collect();
        let run_case = |support_range: bool| {
            let payload_srv = payload.clone();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let saw_range = Arc::new(AtomicBool::new(false));
            let saw_range_srv = Arc::clone(&saw_range);
            let req_count = Arc::new(AtomicU64::new(0));
            let req_count_srv = Arc::clone(&req_count);
            let handle = std::thread::spawn(move || {
                for _ in 0..2 {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut req_headers = Vec::new();
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            break;
                        }
                        req_headers.push(trimmed.to_owned());
                        line.clear();
                    }
                    let range_hdr = req_headers.iter().find_map(|h| {
                        h.strip_prefix("Range: ")
                            .or_else(|| h.strip_prefix("range: "))
                    });
                    let attempt = req_count_srv.fetch_add(1, Ordering::SeqCst);
                    if attempt == 0 {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nETag: \"pkg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload_srv.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&payload_srv[..1500]);
                        let _ = stream.flush();
                        continue;
                    }
                    if let Some(r) = range_hdr {
                        saw_range_srv.store(true, Ordering::SeqCst);
                        if support_range
                            && let Some(start_s) =
                                r.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-'))
                            && let Ok(start) = start_s.parse::<usize>()
                            && start < payload_srv.len()
                        {
                            let slice = &payload_srv[start..];
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nETag: \"pkg-v1\"\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                payload_srv.len() - 1,
                                payload_srv.len(),
                                slice.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes());
                            let _ = stream.write_all(slice);
                            let _ = stream.flush();
                            continue;
                        }
                    }
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"pkg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_srv.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&payload_srv);
                    let _ = stream.flush();
                }
            });

            let path = std::env::temp_dir().join(format!(
                "rpv-resume-test-{}-{support_range}.bin",
                std::process::id()
            ));
            let _ = fs::remove_file(&path);
            let mut file = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            let cancel = CancelToken::default();
            let mut last_pct = None;
            http_download_into_file_with_delay(
                &format!("http://{addr}/asset.tar.gz"),
                &mut file,
                &path,
                payload.len() as u64,
                true,
                Duration::from_millis(10),
                &cancel,
                |p| last_pct = p,
            )
            .unwrap();
            let _ = handle.join();
            let got = fs::read(&path).unwrap();
            let _ = fs::remove_file(&path);
            assert_eq!(got, payload, "support_range={support_range}");
            assert_eq!(last_pct, Some(100));
            assert!(saw_range.load(Ordering::SeqCst), "expected Range header");
            assert_eq!(req_count.load(Ordering::SeqCst), 2);
        };

        run_case(true);
        run_case(false);
    }

    #[test]
    fn http_download_retry_aborts_immediately_on_cancel() {
        let cancel = CancelToken::default();
        let cancel_bg = cancel.clone();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel_bg.cancel();
        });
        let started = std::time::Instant::now();
        let err = retry_transient::<()>(5, Duration::from_secs(10), &cancel, |_| {
            Err(UpdateError::network("temporary failure"))
        });
        let _ = killer.join();
        assert_eq!(err.unwrap_err().kind, UpdateErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
