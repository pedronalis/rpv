//! Native crash diagnostics and startup stage breadcrumbs for Windows builds.
//!
//! Pure formatting helpers live unconditionally here so unit tests run on every platform;
//! `install()` hooks `SetUnhandledExceptionFilter` on Windows without heap allocation.

use std::sync::atomic::{AtomicU8, Ordering};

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
}
