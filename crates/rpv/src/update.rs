//! Stable-release auto-update against GitHub Releases (`pedronalis/rpv`), with mandatory
//! SHA-256 verification and native OS transport (WinHTTP on Windows, curl/wget on Linux).

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const RELEASE_API_URL: &str = "https://api.github.com/repos/pedronalis/rpv/releases/latest";
pub const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 3600);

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
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Relaunched,
    OpenedBrowser,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    StatusChanged(Status),
    ReadyToExit,
}

/// Embedded release version (`RPV_VERSION` at build time), or `RPV_UPDATE_CURRENT` override.
/// Returns `None` for local developer builds so background checks never overwrite them.
pub fn current_version() -> Option<String> {
    if let Ok(v) = std::env::var("RPV_UPDATE_CURRENT") {
        let trimmed = strip_v(&v);
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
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

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(a), Some(b)) = (parse_version(current), parse_version(candidate)) else {
        return false;
    };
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

fn api_url_override() -> Option<String> {
    std::env::var("RPV_UPDATE_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn api_endpoint() -> (String, bool) {
    match api_url_override() {
        Some(url) => (url, true),
        None => (RELEASE_API_URL.to_owned(), false),
    }
}

/// Enforces HTTPS on official GitHub hosts; `http://127.0.0.1` / `localhost` only under test override.
pub fn validate_url(url: &str, allow_localhost: bool) -> Result<(), String> {
    if url.is_empty() || url.bytes().any(|b| b.is_ascii_control() || b == b' ') {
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
    let host = if let Some(bracket) = authority.strip_prefix('[') {
        bracket
            .split(']')
            .next()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "invalid IPv6 host".to_owned())?
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let lower = host.to_ascii_lowercase();
    if is_https {
        let ok = lower == "api.github.com"
            || lower == "github.com"
            || lower.ends_with(".github.com")
            || lower.ends_with(".githubusercontent.com");
        if ok {
            return Ok(());
        }
        return Err(format!("untrusted update host: {lower}"));
    }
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
enum Json {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        let Json::Obj(entries) = self else {
            return None;
        };
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            src: input.as_bytes(),
            pos: 0,
        }
    }
    fn skip_ws(&mut self) {
        while self
            .src
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }
    fn parse_value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 32 {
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
        if self.src.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("invalid literal in json".into())
        }
    }
    fn parse_num(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.src.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("invalid number in json".into());
        }
        let int_end = self.pos;
        let mut is_float = false;
        if self.src.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if matches!(self.src.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.src.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if is_float || self.src[start] == b'-' {
            return Ok(Json::Num(0));
        }
        let s = std::str::from_utf8(&self.src[start..int_end]).map_err(|_| "utf8")?;
        Ok(Json::Num(s.parse::<u64>().unwrap_or(0)))
    }
    fn parse_str(&mut self) -> Result<String, String> {
        if self.src.get(self.pos) != Some(&b'"') {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.src.get(self.pos) {
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .src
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
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.src.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.read_hex4()?;
                            let combined =
                                0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            if let Some(c) = char::from_u32(combined) {
                                out.push(c);
                            }
                        } else if let Some(c) = char::from_u32(u32::from(code)) {
                            out.push(c);
                        }
                    }
                    _ => return Err("invalid escape".into()),
                }
            } else {
                let rest = std::str::from_utf8(&self.src[self.pos..]).map_err(|_| "invalid utf8")?;
                let ch = rest.chars().next().ok_or_else(|| "eof".to_owned())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated string".into())
    }
    fn read_hex4(&mut self) -> Result<u16, String> {
        let bytes = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\u escape".to_owned())?;
        self.pos += 4;
        let s = std::str::from_utf8(bytes).map_err(|_| "utf8")?;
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
    let root = JsonParser::new(json).parse_value(0)?;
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
        }
    }
    let (asset_url, asset_size) =
        found.ok_or_else(|| format!("release missing asset {asset_name}"))?;
    validate_url(&asset_url, allow_localhost)?;
    if let Some(url) = &checksums_url {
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
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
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

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finish_hex())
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
// Throttle state (`update-check.txt` beside `posicoes.tsv`)
// ---------------------------------------------------------------------------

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
    let Ok(last) = raw.trim().parse::<u64>() else {
        return true;
    };
    now_secs.saturating_sub(last) >= CHECK_INTERVAL.as_secs()
}

fn record_check_time(now_secs: u64) {
    let Some(path) = check_state_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, format!("{now_secs}\n"));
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

#[cfg(not(windows))]
fn http_get_bytes(url: &str, allow_localhost: bool) -> Result<Vec<u8>, String> {
    validate_url(url, allow_localhost)?;
    let ua = user_agent();
    let mut curl = Command::new("curl");
    curl.args([
        "-fsSL",
        "--connect-timeout",
        "10",
        "--max-time",
        "30",
        "-A",
        &ua,
        "-H",
        "Accept: application/vnd.github+json",
    ]);
    if !allow_localhost {
        curl.args(["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"]);
    }
    curl.arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    match curl.output() {
        Ok(out) if out.status.success() => Ok(out.stdout),
        Ok(out) => {
            let msg = String::from_utf8_lossy(&out.stderr);
            Err(format!("curl failed ({}): {}", out.status, msg.trim()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut wget = Command::new("wget");
            wget.args([
                "-qO-",
                "--timeout=30",
                "-U",
                &ua,
                "--header=Accept: application/vnd.github+json",
            ]);
            if !allow_localhost {
                wget.arg("--https-only");
            }
            wget.arg(url)
                .stdin(Stdio::null())
                .stderr(Stdio::piped())
                .stdout(Stdio::piped());
            let out = wget.output().map_err(|e| format!("wget: {e}"))?;
            if out.status.success() {
                Ok(out.stdout)
            } else {
                let msg = String::from_utf8_lossy(&out.stderr);
                Err(format!("wget failed ({}): {}", out.status, msg.trim()))
            }
        }
        Err(e) => Err(format!("curl: {e}")),
    }
}

#[cfg(not(windows))]
fn http_download_file(
    url: &str,
    dest: &Path,
    expected_size: u64,
    allow_localhost: bool,
    mut on_progress: impl FnMut(Option<u8>),
) -> Result<(), String> {
    validate_url(url, allow_localhost)?;
    let ua = user_agent();
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--connect-timeout", "10", "--max-time", "600", "-A", &ua]);
    if !allow_localhost {
        curl.args(["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"]);
    }
    curl.arg("-o")
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = match curl.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut wget = Command::new("wget");
            wget.args(["-q", "--timeout=30", "-U", &ua]);
            if !allow_localhost {
                wget.arg("--https-only");
            }
            wget.arg("-O")
                .arg(dest)
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            wget.spawn().map_err(|e| format!("wget: {e}"))?
        }
        Err(e) => return Err(format!("curl: {e}")),
    };

    let mut last_pct = None;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("wait: {e}"))? {
            if status.success() {
                on_progress(Some(100));
                return Ok(());
            }
            let mut err_buf = String::new();
            if let Some(mut se) = child.stderr.take() {
                let _ = se.read_to_string(&mut err_buf);
            }
            return Err(format!("download failed ({status}): {}", err_buf.trim()));
        }
        if expected_size > 0
            && let Ok(meta) = fs::metadata(dest)
        {
            let pct = ((meta.len().min(expected_size) * 100) / expected_size) as u8;
            if Some(pct) != last_pct {
                last_pct = Some(pct);
                on_progress(Some(pct));
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(windows)]
mod win_http {
    use super::validate_url;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::Write;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
    const WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP: u32 = 1;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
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

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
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

    fn fetch_into(
        url: &str,
        allow_localhost: bool,
        receive_ms: i32,
        accept: Option<&str>,
        mut on_total: impl FnMut(u64),
        mut on_chunk: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        validate_url(url, allow_localhost)?;
        let parts = split_url(url)?;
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
            return Err("WinHttpOpen failed".into());
        }
        let session = Handle(session);
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        unsafe {
            WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw const policy).cast(),
                size_of::<u32>() as u32,
            );
        }
        let host_w = wide(&parts.host);
        let conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), parts.port, 0) };
        if conn.is_null() {
            return Err("WinHttpConnect failed".into());
        }
        let conn = Handle(conn);
        let verb = wide("GET");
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
            return Err("WinHttpOpenRequest failed".into());
        }
        let req = Handle(req);
        unsafe { WinHttpSetTimeouts(req.0, 10_000, 10_000, 30_000, receive_ms) };
        let headers_w = accept.map(wide);
        let (headers_ptr, headers_len) = match &headers_w {
            Some(w) => (w.as_ptr(), w.len().saturating_sub(1) as u32),
            None => (null(), 0),
        };
        let ok = unsafe {
            WinHttpSendRequest(
                req.0,
                headers_ptr,
                headers_len,
                null(),
                0,
                0,
                0,
            )
        };
        if ok == 0 || unsafe { WinHttpReceiveResponse(req.0, null_mut()) } == 0 {
            return Err("HTTP request failed".into());
        }
        let mut status: u32 = 0;
        let mut status_len = size_of::<u32>() as u32;
        let mut idx: u32 = 0;
        if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &raw mut status_len,
                &raw mut idx,
            )
        } == 0
        {
            return Err("WinHttpQueryHeaders status failed".into());
        }
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let mut content_len: u32 = 0;
        let mut cl_size = size_of::<u32>() as u32;
        let mut cl_idx: u32 = 0;
        if unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut content_len).cast(),
                &raw mut cl_size,
                &raw mut cl_idx,
            )
        } != 0
        {
            on_total(u64::from(content_len));
        }

        let mut buf = [0u8; 64 * 1024];
        loop {
            let mut read: u32 = 0;
            if unsafe {
                WinHttpReadData(
                    req.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &raw mut read,
                )
            } == 0
            {
                return Err("WinHttpReadData failed".into());
            }
            if read == 0 {
                break;
            }
            on_chunk(&buf[..read as usize])?;
        }
        Ok(())
    }

    pub fn get_bytes(url: &str, allow_localhost: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        fetch_into(
            url,
            allow_localhost,
            30_000,
            Some("Accept: application/vnd.github+json\r\n"),
            |_| {},
            |chunk| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(out)
    }

    pub fn download_file(
        url: &str,
        dest: &Path,
        expected_size: u64,
        allow_localhost: bool,
        mut on_progress: impl FnMut(Option<u8>),
    ) -> Result<(), String> {
        let mut file = File::create(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let total = std::cell::Cell::new(expected_size);
        let mut done: u64 = 0;
        let mut last_pct = None;
        fetch_into(
            url,
            allow_localhost,
            600_000,
            None,
            |cl| {
                if total.get() == 0 && cl > 0 {
                    total.set(cl);
                }
            },
            |chunk| {
                file.write_all(chunk)
                    .map_err(|e| format!("{}: {e}", dest.display()))?;
                done += chunk.len() as u64;
                let total = total.get();
                if total > 0 {
                    let pct = ((done.min(total) * 100) / total) as u8;
                    if Some(pct) != last_pct {
                        last_pct = Some(pct);
                        on_progress(Some(pct));
                    }
                }
                Ok(())
            },
        )?;
        file.flush().map_err(|e| format!("{}: {e}", dest.display()))?;
        on_progress(Some(100));
        Ok(())
    }
}

#[cfg(windows)]
fn http_get_bytes(url: &str, allow_localhost: bool) -> Result<Vec<u8>, String> {
    win_http::get_bytes(url, allow_localhost)
}

#[cfg(windows)]
fn http_download_file(
    url: &str,
    dest: &Path,
    expected_size: u64,
    allow_localhost: bool,
    on_progress: impl FnMut(Option<u8>),
) -> Result<(), String> {
    win_http::download_file(url, dest, expected_size, allow_localhost, on_progress)
}

// ---------------------------------------------------------------------------
// Release checking & atomic application
// ---------------------------------------------------------------------------

pub fn check_latest(current: &str) -> Result<Option<Release>, String> {
    let (url, allow_localhost) = api_endpoint();
    let bytes = http_get_bytes(&url, allow_localhost)?;
    let text = String::from_utf8(bytes).map_err(|_| "release json is not UTF-8".to_owned())?;
    let release = parse_release_json_with(&text, platform_asset_name(), allow_localhost)?;
    Ok(is_newer(current, &release.version).then_some(release))
}

#[cfg(not(windows))]
fn open_browser(url: &str) -> Result<(), String> {
    validate_url(url, api_url_override().is_some())?;
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("xdg-open: {e}"))
}

#[cfg(not(windows))]
fn writable_appimage_path() -> Option<PathBuf> {
    let raw = std::env::var_os("APPIMAGE")?;
    let path = PathBuf::from(raw);
    if !path.is_file() {
        return None;
    }
    let parent = path.parent()?;
    let probe = parent.join(format!(".rpv-write-probe-{}", std::process::id()));
    let ok = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = fs::remove_file(&probe);
    ok.then_some(path)
}

pub fn download_and_apply(
    release: &Release,
    mut on_progress: impl FnMut(Option<u8>),
    on_installing: impl FnOnce(),
) -> Result<ApplyOutcome, String> {
    let allow_localhost = api_url_override().is_some();

    #[cfg(not(windows))]
    let target = match writable_appimage_path() {
        Some(path) => path,
        None => {
            open_browser(&release.html_url)?;
            return Ok(ApplyOutcome::OpenedBrowser);
        }
    };

    let checksums_url = release
        .checksums_url
        .as_deref()
        .ok_or_else(|| "release missing SHA256SUMS.txt".to_owned())?;
    let sums_bytes = http_get_bytes(checksums_url, allow_localhost)?;
    let sums_text = String::from_utf8(sums_bytes).map_err(|_| "SHA256SUMS is not UTF-8".to_owned())?;
    let expected_sha = parse_sha256sums(&sums_text, &release.asset_name)
        .ok_or_else(|| format!("SHA256SUMS missing entry for {}", release.asset_name))?;

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent = target
            .parent()
            .ok_or_else(|| "AppImage missing parent directory".to_owned())?;
        let part = parent.join(format!(".rpv-update-{}.part", std::process::id()));
        let result = (|| -> Result<ApplyOutcome, String> {
            http_download_file(
                &release.asset_url,
                &part,
                release.asset_size,
                allow_localhost,
                &mut on_progress,
            )?;
            let got_sha = sha256_file(&part)?;
            if got_sha != expected_sha {
                return Err(format!("checksum mismatch for {}", release.asset_name));
            }
            fs::set_permissions(&part, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod: {e}"))?;
            on_installing();
            fs::rename(&part, &target).map_err(|e| format!("replace AppImage: {e}"))?;
            Command::new(&target)
                .env_remove("APPDIR")
                .env_remove("APPIMAGE")
                .env_remove("ARGV0")
                .env_remove("OWD")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("relaunch: {e}"))?;
            Ok(ApplyOutcome::Relaunched)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result
    }

    #[cfg(windows)]
    {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("rpv-update-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).map_err(|e| format!("temp dir: {e}"))?;
        let setup = dir.join("rpv-setup.exe");
        let result = (|| -> Result<ApplyOutcome, String> {
            http_download_file(
                &release.asset_url,
                &setup,
                release.asset_size,
                allow_localhost,
                &mut on_progress,
            )?;
            let got_sha = sha256_file(&setup)?;
            if got_sha != expected_sha {
                return Err(format!("checksum mismatch for {}", release.asset_name));
            }
            on_installing();
            Command::new(&setup)
                .args(["--update", "--wait-pid", &std::process::id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("launch setup: {e}"))?;
            Ok(ApplyOutcome::Relaunched)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Async worker coordinator driven from the player event loop
// ---------------------------------------------------------------------------

pub struct Updater {
    status: Status,
    last_release: Option<Release>,
    in_flight: bool,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            status: Status::Idle,
            last_release: None,
            in_flight: false,
            tx,
            rx,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight
    }

    pub fn maybe_check_background(&mut self, enabled: bool) {
        if !enabled || self.in_flight {
            return;
        }
        let Some(current) = current_version() else {
            return;
        };
        let now = unix_now_secs();
        if !should_auto_check(now) {
            return;
        }
        self.spawn_check(current, now, true);
    }

    pub fn check_now(&mut self) {
        if self.in_flight {
            return;
        }
        let current = current_version().unwrap_or_else(|| "0.0.0".to_owned());
        self.spawn_check(current, unix_now_secs(), false);
    }

    fn spawn_check(&mut self, current: String, now_secs: u64, quiet_errors: bool) {
        self.in_flight = true;
        self.status = Status::Checking;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = check_latest(&current);
            if api_url_override().is_none() {
                record_check_time(now_secs);
            }
            let next = match res {
                Ok(Some(release)) => Status::Available(release),
                Ok(None) => Status::UpToDate,
                Err(e) if quiet_errors => {
                    eprintln!("rpv: auto-update check: {e}");
                    Status::Idle
                }
                Err(e) => {
                    eprintln!("rpv: update check: {e}");
                    Status::Failed(e)
                }
            };
            let _ = tx.send(Event::StatusChanged(next));
        });
    }

    pub fn start_install(&mut self) {
        if self.in_flight {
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
        self.in_flight = true;
        let version = release.version.clone();
        self.status = Status::Downloading {
            version: version.clone(),
            percent: None,
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let v_prog = version.clone();
            let res = download_and_apply(
                &release,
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
                Ok(ApplyOutcome::Relaunched) => {
                    let _ = tx.send(Event::ReadyToExit);
                }
                Ok(ApplyOutcome::OpenedBrowser) => {
                    let _ = tx.send(Event::StatusChanged(Status::Available(release)));
                }
                Err(e) => {
                    eprintln!("rpv: update install: {e}");
                    let _ = tx.send(Event::StatusChanged(Status::Failed(e)));
                }
            }
        });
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
                Event::ReadyToExit => {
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
                }
            ]
        }"#;
        let win = parse_release_json_with(sample, "rpv-setup.exe", false).unwrap();
        assert_eq!(win.version, "2026.12.3");
        assert_eq!(win.asset_size, 40_156_160);
        assert!(win.checksums_url.is_some());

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
    }

    #[test]
    fn url_validation_blocks_spoofing_and_untrusted_hosts() {
        assert!(validate_url("https://api.github.com/repos/pedronalis/rpv/releases/latest", false).is_ok());
        assert!(validate_url("https://objects.githubusercontent.com/github-production-release-asset/1", false).is_ok());
        assert!(validate_url("https://github.com@evil.com/a", false).is_err());
        assert!(validate_url("http://github.com/pedronalis/rpv", false).is_err());
        assert!(validate_url("http://127.0.0.1:8080/latest", false).is_err());
        assert!(validate_url("http://127.0.0.1:8080/latest", true).is_ok());
        assert!(validate_url("http://evil.com/latest", true).is_err());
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
}
