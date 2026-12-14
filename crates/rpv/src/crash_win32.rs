//! Native crash diagnostics and startup stage breadcrumbs for Windows builds.
//!
//! Pure formatting helpers live unconditionally here so unit tests run on every platform;
//! `install()` hooks `SetUnhandledExceptionFilter` on Windows without heap allocation.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};

static SENTINEL_TRACKING: AtomicBool = AtomicBool::new(false);

/// Enables or disables persistent startup sentinel and per-driver safe-mode tracking.
pub fn set_sentinel_tracking(enabled: bool) {
    SENTINEL_TRACKING.store(enabled, Ordering::Relaxed);
}

#[inline]
pub fn sentinel_tracking_enabled() -> bool {
    SENTINEL_TRACKING.load(Ordering::Relaxed)
}

/// Maximum automatic safe-mode level (`0` = normal, `1` = Vulkan 1.3 minimal, `2` = compatibility).
pub const MAX_SAFE_LEVEL: u8 = 2;

/// Embedded release version (`RPV_VERSION`), falling back to `CARGO_PKG_VERSION` for dev builds.
pub fn app_version() -> String {
    crate::update::current_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
}

/// Identifies a Vulkan GPU + driver version tuple so saved safe mode resets on driver updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverId {
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_version: u32,
}

/// Sentinel persisted while startup/first frames are in flight to detect native crashes on launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupSentinel {
    pub version: String,
    pub level: u8,
    pub stage: String,
}

impl StartupSentinel {
    pub fn format(&self) -> String {
        format!(
            "version={}\nlevel={}\nstage={}\n",
            self.version.trim(),
            self.level.min(MAX_SAFE_LEVEL),
            self.stage.trim(),
        )
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut version = None;
        let mut level = None;
        let mut stage = None;
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "version" if !v.is_empty() => version = Some(v.to_owned()),
                "level" => level = v.parse::<u8>().ok().map(|l| l.min(MAX_SAFE_LEVEL)),
                "stage" if !v.is_empty() => stage = Some(v.to_owned()),
                _ => {}
            }
        }
        Some(Self {
            version: version?,
            level: level?,
            stage: stage.unwrap_or_else(|| "startup".to_owned()),
        })
    }
}

/// Safe-mode level remembered for a specific GPU + driver version after a crash recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedSafeMode {
    pub driver: DriverId,
    pub level: u8,
}

fn parse_u32_auto(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

impl SavedSafeMode {
    pub fn format(&self) -> String {
        format!(
            "vendor=0x{:x}\ndevice=0x{:x}\ndriver=0x{:x}\nlevel={}\n",
            self.driver.vendor_id,
            self.driver.device_id,
            self.driver.driver_version,
            self.level.min(MAX_SAFE_LEVEL),
        )
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut vendor_id = None;
        let mut device_id = None;
        let mut driver_version = None;
        let mut level = None;
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "vendor" => vendor_id = parse_u32_auto(v),
                "device" => device_id = parse_u32_auto(v),
                "driver" => driver_version = parse_u32_auto(v),
                "level" => level = v.trim().parse::<u8>().ok().map(|l| l.min(MAX_SAFE_LEVEL)),
                _ => {}
            }
        }
        let level = level.filter(|&l| l > 0)?;
        Some(Self {
            driver: DriverId {
                vendor_id: vendor_id?,
                device_id: device_id?,
                driver_version: driver_version?,
            },
            level,
        })
    }
}

/// Why a Vulkan safe-mode level was chosen for the current launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeReason {
    None,
    EnvOverride,
    PreviousStartupCrash,
    SavedForDriver,
}

/// Computes the escalated safe-mode level when a prior launch left a startup sentinel behind.
pub fn startup_crash_escalation(
    sentinel: Option<&StartupSentinel>,
    current_version: &str,
) -> Option<u8> {
    let s = sentinel?;
    if s.version == current_version.trim() {
        Some(s.level.saturating_add(1).min(MAX_SAFE_LEVEL))
    } else {
        None
    }
}

/// Resolves the effective safe-mode level and reason for `driver`.
pub fn resolve_safe_level(
    env_override: Option<u8>,
    crash_escalation: Option<u8>,
    saved: Option<&SavedSafeMode>,
    driver: DriverId,
) -> (u8, SafeReason) {
    if let Some(lvl) = env_override {
        let lvl = lvl.min(MAX_SAFE_LEVEL);
        let reason = if lvl > 0 {
            SafeReason::EnvOverride
        } else {
            SafeReason::None
        };
        return (lvl, reason);
    }
    if let Some(lvl) = crash_escalation {
        let lvl = lvl.min(MAX_SAFE_LEVEL);
        let reason = if lvl > 0 {
            SafeReason::PreviousStartupCrash
        } else {
            SafeReason::None
        };
        return (lvl, reason);
    }
    if let Some(saved) = saved
        && saved.driver == driver
    {
        let lvl = saved.level.min(MAX_SAFE_LEVEL);
        if lvl > 0 {
            return (lvl, SafeReason::SavedForDriver);
        }
    }
    (0, SafeReason::None)
}

/// Parses `RPV_SAFE_MODE` (`0`, `1`, `2`, clamped to `MAX_SAFE_LEVEL`).
pub fn parse_safe_mode_env() -> Option<u8> {
    std::env::var("RPV_SAFE_MODE")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .map(|v| v.min(MAX_SAFE_LEVEL))
}

/// Copies `dir/log.txt` to `dir/last-crash.txt` if it contains a fatal native crash line.
pub fn preserve_crash_log(dir: &Path) {
    const MAX_LOG_BYTES: u64 = 512 * 1024;
    let src = dir.join("log.txt");
    let Ok(meta) = fs::metadata(&src) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOG_BYTES {
        return;
    }
    let Ok(bytes) = fs::read(&src) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    if text.contains("rpv: FATAL native crash") {
        let _ = fs::write(dir.join("last-crash.txt"), &bytes);
    }
}

#[cfg(windows)]
pub fn state_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join(r"AppData\Local"))
        })
        .map(|d| d.join("rpv"))
}

#[cfg(not(windows))]
pub fn state_dir() -> Option<PathBuf> {
    None
}

pub fn read_startup_sentinel() -> Option<StartupSentinel> {
    if !sentinel_tracking_enabled() {
        return None;
    }
    let path = state_dir()?.join("startup-in-progress.txt");
    let raw = fs::read_to_string(path).ok()?;
    StartupSentinel::parse(&raw)
}

pub fn write_startup_sentinel(version: &str, level: u8) {
    if !sentinel_tracking_enabled() {
        return;
    }
    let Some(dir) = state_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let sentinel = StartupSentinel {
        version: version.to_owned(),
        level: level.min(MAX_SAFE_LEVEL),
        stage: stage_name(stage()).to_owned(),
    };
    let _ = fs::write(dir.join("startup-in-progress.txt"), sentinel.format());
}

pub fn clear_startup_sentinel() {
    if !sentinel_tracking_enabled() {
        return;
    }
    if let Some(dir) = state_dir() {
        let _ = fs::remove_file(dir.join("startup-in-progress.txt"));
    }
}

pub fn read_saved_safe_mode() -> Option<SavedSafeMode> {
    if !sentinel_tracking_enabled() {
        return None;
    }
    let path = state_dir()?.join("safe-mode.txt");
    let raw = fs::read_to_string(path).ok()?;
    SavedSafeMode::parse(&raw)
}

pub fn write_saved_safe_mode(driver: DriverId, level: u8) {
    if !sentinel_tracking_enabled() {
        return;
    }
    let Some(dir) = state_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let saved = SavedSafeMode {
        driver,
        level: level.min(MAX_SAFE_LEVEL),
    };
    let _ = fs::write(dir.join("safe-mode.txt"), saved.format());
}

pub fn clear_saved_safe_mode() {
    if !sentinel_tracking_enabled() {
        return;
    }
    if let Some(dir) = state_dir() {
        let _ = fs::remove_file(dir.join("safe-mode.txt"));
    }
}

/// Startup and first-frame milestones recorded before entering Vulkan / UI operations.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Startup = 0,
    WindowCreate = 1,
    GpuNew = 2,
    PresentBlack = 3,
    FirstFrameStart = 4,
    FirstFrameQualityCompile = 5,
    FirstFrameQualityDraw = 6,
    FirstFrameUploadOsd = 7,
    FirstFramePresent = 8,
    FirstFrameCollect = 9,
    Running = 10,
}

static STAGE: AtomicU8 = AtomicU8::new(Stage::Startup as u8);

/// Records the active startup/runtime milestone.
#[inline]
pub fn set_stage(stage: Stage) {
    STAGE.store(stage as u8, Ordering::Relaxed);
}

/// Records a startup/first-frame milestone without overwriting `Stage::Running` later.
#[inline]
pub fn set_startup_stage(stage: Stage) {
    if !is_running() {
        set_stage(stage);
    }
}

/// Returns the current stage ordinal.
#[inline]
pub fn stage() -> u8 {
    STAGE.load(Ordering::Relaxed)
}

/// Returns whether `Stage::Running` has already been reached.
#[inline]
pub fn is_running() -> bool {
    stage() == Stage::Running as u8
}

/// Human-readable label for a recorded stage ordinal.
pub fn stage_name(code: u8) -> &'static str {
    match code {
        0 => "startup",
        1 => "window_create",
        2 => "gpu_new",
        3 => "present_black",
        4 => "first_frame_start",
        5 => "first_frame_quality_compile",
        6 => "first_frame_quality_draw",
        7 => "first_frame_upload_osd",
        8 => "first_frame_present",
        9 => "first_frame_collect",
        10 => "running",
        _ => "unknown",
    }
}

/// Short label for common Windows NT exception codes.
pub fn exception_label(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "ACCESS_VIOLATION",
        0xC000_0006 => "IN_PAGE_ERROR",
        0xC000_001D => "ILLEGAL_INSTRUCTION",
        0xC000_0094 => "INT_DIVIDE_BY_ZERO",
        0xC000_00FD => "STACK_OVERFLOW",
        0xC000_0409 => "STACK_BUFFER_OVERRUN",
        0x8000_0003 => "BREAKPOINT",
        0xE06D_7363 => "CPP_EXCEPTION",
        _ => "UNKNOWN",
    }
}

/// Strips directory components so user profile paths never leak into crash logs.
pub fn module_basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

struct StackWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> StackWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        let avail = self.buf.len().saturating_sub(self.pos);
        let n = bytes.len().min(avail);
        self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
        self.pos += n;
    }

    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_u32_dec(&mut self, mut val: u32) {
        let mut digits = [0u8; 10];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (val % 10) as u8;
            val /= 10;
            if val == 0 {
                break;
            }
        }
        self.push_bytes(&digits[i..]);
    }

    fn push_u32_hex(&mut self, val: u32) {
        self.push_bytes(b"0x");
        for shift in (0..8).rev() {
            let nibble = ((val >> (shift * 4)) & 0xf) as u8;
            self.push_bytes(&[hex_digit(nibble)]);
        }
    }

    fn push_usize_hex(&mut self, val: usize) {
        self.push_bytes(b"0x");
        let nibbles = (usize::BITS / 4) as usize;
        let mut started = false;
        for shift in (0..nibbles).rev() {
            let nibble = ((val >> (shift * 4)) & 0xf) as u8;
            if nibble != 0 || started || shift == 0 {
                started = true;
                self.push_bytes(&[hex_digit(nibble)]);
            }
        }
    }
}

#[inline]
fn hex_digit(nibble: u8) -> u8 {
    match nibble {
        0..=9 => b'0' + nibble,
        _ => b'a' + (nibble - 10),
    }
}

/// Formats an allocation-free crash report line into `buf` and returns the written byte count.
pub fn format_crash_report(
    buf: &mut [u8],
    code: u32,
    addr: usize,
    av_info: Option<(usize, usize)>,
    module: Option<(&str, usize)>,
    tid: u32,
    stage: u8,
) -> usize {
    let mut w = StackWriter::new(buf);
    w.push_str("rpv: FATAL native crash code=");
    w.push_u32_hex(code);
    w.push_str(" (");
    w.push_str(exception_label(code));
    w.push_str(") addr=");
    w.push_usize_hex(addr);
    if let Some((op, target)) = av_info {
        let kind = match op {
            0 => "read",
            1 => "write",
            8 => "dep",
            _ => "access",
        };
        w.push_str(" av=");
        w.push_str(kind);
        w.push_str(":");
        w.push_usize_hex(target);
    }
    if let Some((name, rva)) = module {
        w.push_str(" module=");
        w.push_str(module_basename(name));
        w.push_str("+");
        w.push_usize_hex(rva);
    }
    w.push_str(" tid=");
    w.push_u32_dec(tid);
    w.push_str(" stage=");
    w.push_str(stage_name(stage));
    w.push_str("\n");
    w.pos
}

/// Installs an allocation-free Windows unhandled-exception logger writing to `STD_ERROR_HANDLE`.
#[cfg(windows)]
pub fn install() {
    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *const ExceptionRecord,
        exception_address: *mut std::ffi::c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *const ExceptionRecord,
        context_record: *mut std::ffi::c_void,
    }

    type UnhandledExceptionFilter =
        Option<unsafe extern "system" fn(*const ExceptionPointers) -> i32>;

    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadStackGuarantee(stack_size_in_bytes: *mut u32) -> i32;
        fn SetUnhandledExceptionFilter(
            filter: UnhandledExceptionFilter,
        ) -> UnhandledExceptionFilter;
        fn GetCurrentThreadId() -> u32;
        fn GetStdHandle(id: u32) -> *mut std::ffi::c_void;
        fn WriteFile(
            file: *mut std::ffi::c_void,
            buffer: *const u8,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
        fn FlushFileBuffers(file: *mut std::ffi::c_void) -> i32;
        fn GetModuleHandleExW(
            flags: u32,
            module_name: *const std::ffi::c_void,
            ph_module: *mut *mut std::ffi::c_void,
        ) -> i32;
        fn GetModuleFileNameW(
            h_module: *mut std::ffi::c_void,
            filename: *mut u16,
            size: u32,
        ) -> u32;
    }

    unsafe extern "system" fn handler(info: *const ExceptionPointers) -> i32 {
        unsafe {
            let mut code = 0u32;
            let mut addr = 0usize;
            let mut av_info = None;
            if !info.is_null() {
                let rec = (*info).exception_record;
                if !rec.is_null() {
                    code = (*rec).exception_code;
                    addr = (*rec).exception_address as usize;
                    if code == 0xC000_0005 && (*rec).number_parameters >= 2 {
                        av_info = Some((
                            (*rec).exception_information[0],
                            (*rec).exception_information[1],
                        ));
                    }
                }
            }

            let mut mod_buf = [0u8; 260];
            let mut mod_len = 0usize;
            let mut mod_rva = 0usize;
            let mut hmod: *mut std::ffi::c_void = std::ptr::null_mut();
            if addr != 0
                && GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    addr as *const std::ffi::c_void,
                    &mut hmod,
                ) != 0
                && !hmod.is_null()
            {
                mod_rva = addr.saturating_sub(hmod as usize);
                let mut wide = [0u16; 260];
                let wlen = GetModuleFileNameW(hmod, wide.as_mut_ptr(), wide.len() as u32) as usize;
                let capped = wlen.min(wide.len());
                for &u in &wide[..capped] {
                    if mod_len >= mod_buf.len() {
                        break;
                    }
                    mod_buf[mod_len] = if (0x20..=0x7e).contains(&u) {
                        u as u8
                    } else {
                        b'?'
                    };
                    mod_len += 1;
                }
            }
            let module = (mod_len > 0).then(|| {
                let s = std::str::from_utf8(&mod_buf[..mod_len]).unwrap_or("?");
                (s, mod_rva)
            });

            let mut report = [0u8; 1024];
            let len = format_crash_report(
                &mut report,
                code,
                addr,
                av_info,
                module,
                GetCurrentThreadId(),
                stage(),
            );
            let handle = GetStdHandle(STD_ERROR_HANDLE);
            if !handle.is_null() && handle as isize != -1 {
                let mut written = 0u32;
                let _ = WriteFile(
                    handle,
                    report.as_ptr(),
                    len as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
                let _ = FlushFileBuffers(handle);
            }
            EXCEPTION_CONTINUE_SEARCH
        }
    }

    unsafe {
        let mut stack_guarantee = 32 * 1024u32;
        let _ = SetThreadStackGuarantee(&mut stack_guarantee);
        let _ = SetUnhandledExceptionFilter(Some(handler));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exception_labels_cover_expected_codes() {
        assert_eq!(exception_label(0xC000_0005), "ACCESS_VIOLATION");
        assert_eq!(exception_label(0xC000_00FD), "STACK_OVERFLOW");
        assert_eq!(exception_label(0xC000_001D), "ILLEGAL_INSTRUCTION");
        assert_eq!(exception_label(0x1234_5678), "UNKNOWN");
    }

    #[test]
    fn module_basename_strips_windows_and_unix_dirs() {
        assert_eq!(
            module_basename(r"C:\Users\alice\AppData\Local\Programs\rpv\bin\rpv.exe"),
            "rpv.exe"
        );
        assert_eq!(
            module_basename(r"C:\Windows\System32\DriverStore\FileRepository\nvoglv64.dll"),
            "nvoglv64.dll"
        );
        assert_eq!(module_basename("/home/alice/bin/rpv"), "rpv");
        assert_eq!(module_basename("nvoglv64.dll"), "nvoglv64.dll");
    }

    #[test]
    fn format_crash_report_av_with_module_strips_path_and_formats_rva() {
        let mut buf = [0u8; 512];
        let n = format_crash_report(
            &mut buf,
            0xC000_0005,
            0x7ff8_1234_5678,
            Some((0, 0x18)),
            Some((r"C:\Users\bob\nvoglv64.dll", 0x1a_2b3c)),
            4242,
            Stage::FirstFrameQualityCompile as u8,
        );
        let text = std::str::from_utf8(&buf[..n]).unwrap();
        assert_eq!(
            text,
            "rpv: FATAL native crash code=0xc0000005 (ACCESS_VIOLATION) addr=0x7ff812345678 av=read:0x18 module=nvoglv64.dll+0x1a2b3c tid=4242 stage=first_frame_quality_compile\n"
        );
    }

    #[test]
    fn format_crash_report_stack_overflow_without_module_truncates_safely() {
        let mut buf = [0u8; 512];
        let n = format_crash_report(
            &mut buf,
            0xC000_00FD,
            0x1000,
            None,
            None,
            7,
            Stage::FirstFrameUploadOsd as u8,
        );
        let text = std::str::from_utf8(&buf[..n]).unwrap();
        assert_eq!(
            text,
            "rpv: FATAL native crash code=0xc00000fd (STACK_OVERFLOW) addr=0x1000 tid=7 stage=first_frame_upload_osd\n"
        );

        let mut tiny = [0u8; 24];
        let m = format_crash_report(&mut tiny, 0xC000_0005, 0x1234, None, None, 1, 0);
        assert_eq!(m, 24);
        assert_eq!(
            std::str::from_utf8(&tiny[..m]).unwrap(),
            "rpv: FATAL native crash "
        );
    }

    #[test]
    fn startup_sentinel_roundtrip_and_version_mismatch() {
        let sentinel = StartupSentinel {
            version: "2026.12.11".into(),
            level: 1,
            stage: "first_frame_quality_compile".into(),
        };
        let parsed = StartupSentinel::parse(&sentinel.format()).unwrap();
        assert_eq!(parsed, sentinel);
        assert_eq!(
            startup_crash_escalation(Some(&parsed), "2026.12.11"),
            Some(2)
        );
        assert_eq!(startup_crash_escalation(Some(&parsed), "2026.12.12"), None);
        assert_eq!(startup_crash_escalation(None, "2026.12.11"), None);

        let maxed = StartupSentinel {
            version: "2026.12.11".into(),
            level: 2,
            stage: "present_black".into(),
        };
        assert_eq!(
            startup_crash_escalation(Some(&maxed), "2026.12.11"),
            Some(2)
        );
    }

    #[test]
    fn saved_safe_mode_roundtrip_and_driver_reset() {
        let driver = DriverId {
            vendor_id: 0x10de,
            device_id: 0x2c05,
            driver_version: 0x9a4a_8000,
        };
        let saved = SavedSafeMode { driver, level: 1 };
        let parsed = SavedSafeMode::parse(&saved.format()).unwrap();
        assert_eq!(parsed, saved);

        let newer_driver = DriverId {
            driver_version: 0x9b00_0000,
            ..driver
        };
        assert_eq!(
            resolve_safe_level(None, None, Some(&parsed), driver),
            (1, SafeReason::SavedForDriver)
        );
        assert_eq!(
            resolve_safe_level(None, None, Some(&parsed), newer_driver),
            (0, SafeReason::None)
        );
        assert!(
            SavedSafeMode::parse("vendor=0x10de\ndevice=0x2c05\ndriver=0x1\nlevel=0\n").is_none()
        );
    }

    #[test]
    fn resolve_safe_level_precedence() {
        let driver = DriverId {
            vendor_id: 0x10de,
            device_id: 0x2c05,
            driver_version: 0x9a4a_8000,
        };
        let saved = SavedSafeMode { driver, level: 1 };
        assert_eq!(
            resolve_safe_level(Some(0), Some(2), Some(&saved), driver),
            (0, SafeReason::None)
        );
        assert_eq!(
            resolve_safe_level(Some(1), Some(2), Some(&saved), driver),
            (1, SafeReason::EnvOverride)
        );
        assert_eq!(
            resolve_safe_level(Some(9), Some(1), Some(&saved), driver),
            (2, SafeReason::EnvOverride)
        );
        assert_eq!(
            resolve_safe_level(None, Some(2), Some(&saved), driver),
            (2, SafeReason::PreviousStartupCrash)
        );
        assert_eq!(
            resolve_safe_level(None, None, Some(&saved), driver),
            (1, SafeReason::SavedForDriver)
        );
        assert_eq!(
            resolve_safe_level(None, None, None, driver),
            (0, SafeReason::None)
        );
    }

    #[test]
    fn preserve_crash_log_copies_only_fatal_logs() {
        let base = std::env::temp_dir().join(format!("rpv-crash-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        fs::write(base.join("log.txt"), "rpv: startup ok\n").unwrap();
        preserve_crash_log(&base);
        assert!(!base.join("last-crash.txt").exists());

        let fatal = "rpv: gpu: RTX 5060 Ti\nrpv: FATAL native crash code=0xc0000005\n";
        fs::write(base.join("log.txt"), fatal).unwrap();
        preserve_crash_log(&base);
        assert_eq!(
            fs::read_to_string(base.join("last-crash.txt")).unwrap(),
            fatal
        );

        let _ = fs::remove_dir_all(&base);
    }
}
