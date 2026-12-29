//! Native system file picker without third-party crates.
//!
//! - Linux: XDG Desktop Portal (`org.freedesktop.portal.FileChooser.OpenFile`) over the session
//!   D-Bus Unix socket, falling back to `kdialog` and `zenity` only when the portal is unavailable
//!   (never when the user cancels).
//! - Windows: `comdlg32.dll` (`GetOpenFileNameW`).

use std::path::PathBuf;

/// Opens the system file picker with `title` and returns the chosen path, or `None` if cancelled
/// or unavailable.
pub fn pick_file(title: &str, media_label: &str, all_label: &str) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let _ = (media_label, all_label);
        match portal_open_file(title) {
            PortalOutcome::Chosen(path) => return Some(path),
            PortalOutcome::Cancelled => return None,
            PortalOutcome::Unavailable => {}
        }
        pick_file_unix_fallback(title)
    }
    #[cfg(windows)]
    {
        pick_file_windows(title, media_label, all_label)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (title, media_label, all_label);
        None
    }
}

/// Decodes a `file://` URI into a local filesystem path.
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| uri.strip_prefix("file://").map(str::to_owned))?;
    let bytes = crate::dbus::percent_decode(rest.as_bytes());
    if bytes.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let s = String::from_utf8_lossy(&bytes);
        // The slash in /C:/ is URI syntax. Keep the root of other paths.
        let path = match s.as_bytes() {
            [b'/', drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => &s[1..],
            _ => &s,
        };
        Some(PathBuf::from(path))
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
enum PortalOutcome {
    Chosen(PathBuf),
    Cancelled,
    Unavailable,
}

// ---- Minimal D-Bus wire helpers for FileChooser portal ----

#[cfg(any(target_os = "linux", test))]
mod dbus_wire {
    use super::{PortalOutcome, decode_file_uri};
    pub use crate::dbus::*;

    pub fn build_open_file_body(title: &str, token: &str) -> Vec<u8> {
        let mut e = Encoder::new();
        e.string(""); // parent_window
        e.string(title);
        // a{sv}: handle_token = s(token), modal = b(true)
        e.array(8, |a| {
            a.pad(8);
            a.string("handle_token");
            a.signature("s");
            a.string(token);
            a.pad(8);
            a.string("modal");
            a.signature("b");
            a.u32(1);
        });
        e.buf
    }

    /// Parses a `org.freedesktop.portal.Request::Response` body (`u a{sv}`).
    pub fn parse_portal_response(body: &[u8], le: bool) -> PortalOutcome {
        let mut d = Decoder::new(body, le);
        let Some(code) = d.u32() else {
            return PortalOutcome::Unavailable;
        };
        if code != 0 {
            return PortalOutcome::Cancelled;
        }
        let Some(dict_len) = d.u32().map(|v| v as usize) else {
            return PortalOutcome::Cancelled;
        };
        if d.pad(8).is_none() {
            return PortalOutcome::Cancelled;
        }
        let end = d.pos.saturating_add(dict_len).min(body.len());
        while d.pos < end {
            if d.pad(8).is_none() || d.pos >= end {
                break;
            }
            let Some(key) = d.string() else { break };
            let Some(sig) = d.signature() else { break };
            if key == "uris" && sig == "as" {
                let Some(arr_bytes) = d.u32().map(|v| v as usize) else {
                    break;
                };
                if d.pad(4).is_none() {
                    break;
                }
                let arr_end = d.pos.saturating_add(arr_bytes).min(body.len());
                while d.pos < arr_end {
                    let Some(uri) = d.string() else { break };
                    if let Some(path) = decode_file_uri(uri) {
                        return PortalOutcome::Chosen(path);
                    }
                }
                return PortalOutcome::Cancelled;
            }
            if d.skip_type(sig).is_none() {
                break;
            }
        }
        PortalOutcome::Cancelled
    }
}

#[cfg(target_os = "linux")]
fn portal_open_file(title: &str) -> PortalOutcome {
    use dbus_wire::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().or_else(|| {
        std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(|dir| format!("unix:path={dir}/bus"))
    });
    let Some(sock_path) = address.as_deref().and_then(parse_dbus_unix_path) else {
        return PortalOutcome::Unavailable;
    };
    let Ok(mut stream) = UnixStream::connect(&sock_path) else {
        return PortalOutcome::Unavailable;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    if auth_external(&mut stream).is_err() {
        return PortalOutcome::Unavailable;
    }

    // 1. Hello -> get our unique bus name.
    let hello = build_method_call(
        1,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        None,
        &[],
    );
    if stream.write_all(&hello).is_err() || stream.flush().is_err() {
        return PortalOutcome::Unavailable;
    }
    let unique_name = loop {
        let Ok(msg) = read_message(&mut stream) else {
            return PortalOutcome::Unavailable;
        };
        if msg.reply_serial == Some(1) {
            if msg.msg_type == 3 {
                return PortalOutcome::Unavailable;
            }
            let mut d = Decoder::new(&msg.body, msg.le);
            let Some(name) = d.string() else {
                return PortalOutcome::Unavailable;
            };
            break name.to_owned();
        }
    };

    let sender_seg = unique_name.trim_start_matches(':').replace('.', "_");
    let token = format!(
        "rpv_{}_{}",
        std::process::id(),
        TOKEN_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let expected_handle = format!("/org/freedesktop/portal/desktop/request/{sender_seg}/{token}");

    // 2. AddMatch for the Request::Response signal before sending OpenFile.
    let rule = format!(
        "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{expected_handle}'"
    );
    let mut rule_body = Encoder::new();
    rule_body.string(&rule);
    let add_match = build_method_call(
        2,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        Some("s"),
        &rule_body.buf,
    );
    if stream.write_all(&add_match).is_err() || stream.flush().is_err() {
        return PortalOutcome::Unavailable;
    }
    loop {
        let Ok(msg) = read_message(&mut stream) else {
            return PortalOutcome::Unavailable;
        };
        if msg.reply_serial == Some(2) {
            if msg.msg_type == 3 {
                return PortalOutcome::Unavailable;
            }
            break;
        }
    }

    // 3. Call FileChooser.OpenFile.
    let open_body = build_open_file_body(title, &token);
    let open_call = build_method_call(
        3,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
        "OpenFile",
        Some("ssa{sv}"),
        &open_body,
    );
    if stream.write_all(&open_call).is_err() || stream.flush().is_err() {
        return PortalOutcome::Unavailable;
    }

    // Wait for the OpenFile reply (with 5s timeout) and the user's Response signal (no timeout).
    let mut handle = expected_handle;
    let mut got_open_reply = false;
    loop {
        let Ok(msg) = read_message(&mut stream) else {
            return PortalOutcome::Unavailable;
        };
        if msg.reply_serial == Some(3) {
            if msg.msg_type == 3 {
                return PortalOutcome::Unavailable;
            }
            let mut d = Decoder::new(&msg.body, msg.le);
            if let Some(actual) = d.string() {
                handle = actual.to_owned();
            }
            got_open_reply = true;
            // The user may take as long as they like browsing files.
            let _ = stream.set_read_timeout(None);
            continue;
        }
        if msg.msg_type == 4
            && msg.iface.as_deref() == Some("org.freedesktop.portal.Request")
            && msg.member.as_deref() == Some("Response")
            && msg.path.as_deref() == Some(handle.as_str())
        {
            return parse_portal_response(&msg.body, msg.le);
        }
        if !got_open_reply && msg.msg_type == 3 {
            return PortalOutcome::Unavailable;
        }
    }
}

#[cfg(target_os = "linux")]
fn pick_file_unix_fallback(title: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let candidates: [(&str, Vec<String>); 2] = [
        (
            "kdialog",
            vec![
                "--getopenfilename".into(),
                ".".into(),
                "--title".into(),
                title.into(),
            ],
        ),
        (
            "zenity",
            vec!["--file-selection".into(), format!("--title={title}")],
        ),
    ];
    for (bin, args) in candidates {
        match std::process::Command::new(bin).args(&args).output() {
            Ok(out) if out.status.success() => {
                let mut bytes = out.stdout;
                while matches!(bytes.last(), Some(b'\n' | b'\r')) {
                    bytes.pop();
                }
                if bytes.is_empty() {
                    return None;
                }
                return Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)));
            }
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("rpv: file picker ({bin}): {e}");
                continue;
            }
        }
    }
    eprintln!("rpv: file picker unavailable (no XDG portal, kdialog, or zenity)");
    None
}

#[cfg(windows)]
fn pick_file_windows(title: &str, media_label: &str, all_label: &str) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut core::ffi::c_void,
        h_instance: *mut core::ffi::c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: usize,
        lpfn_hook: *const core::ffi::c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut core::ffi::c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;

    let patterns = crate::controls::PLAYABLE.join(";*.");
    let filter: Vec<u16> = format!("{media_label}\0*.{patterns}\0{all_label}\0*.*\0\0")
        .encode_utf16()
        .collect();
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let mut file_buf = vec![0u16; 32768];

    let mut ofn = OpenFileNameW {
        l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
        hwnd_owner: core::ptr::null_mut(),
        h_instance: core::ptr::null_mut(),
        lpstr_filter: filter.as_ptr(),
        lpstr_custom_filter: core::ptr::null_mut(),
        n_max_cust_filter: 0,
        n_filter_index: 1,
        lpstr_file: file_buf.as_mut_ptr(),
        n_max_file: file_buf.len() as u32,
        lpstr_file_title: core::ptr::null_mut(),
        n_max_file_title: 0,
        lpstr_initial_dir: core::ptr::null(),
        lpstr_title: title_w.as_ptr(),
        flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        n_file_offset: 0,
        n_file_extension: 0,
        lpstr_def_ext: core::ptr::null(),
        l_cust_data: 0,
        lpfn_hook: core::ptr::null(),
        lp_template_name: core::ptr::null(),
        pv_reserved: core::ptr::null_mut(),
        dw_reserved: 0,
        flags_ex: 0,
    };

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut core::ffi::c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }

    struct ComStaGuard(bool);
    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: balances a succeeding `CoInitializeEx` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }
    let com_hr = unsafe {
        CoInitializeEx(
            core::ptr::null_mut(),
            COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
        )
    };
    let _com_guard = ComStaGuard(com_hr >= 0);

    // SAFETY: All pointers in `ofn` remain live and valid for the duration of the modal dialog.
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&file_buf[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::parse_dbus_unix_path;

    #[test]
    fn file_uri_decodes_utf8_and_percent_escapes() {
        let p = decode_file_uri(
            "file:///home/pedro/Animes/Ep%2001%20-%20S%C3%A3o%20Paulo%20%5B1080p%5D.mkv",
        )
        .unwrap();
        assert_eq!(
            p,
            PathBuf::from("/home/pedro/Animes/Ep 01 - São Paulo [1080p].mkv")
        );
        let p2 = decode_file_uri("file://localhost/tmp/test.mp4").unwrap();
        assert_eq!(p2, PathBuf::from("/tmp/test.mp4"));
        assert_eq!(decode_file_uri("https://example.com/a.mkv"), None);
    }

    #[cfg(windows)]
    #[test]
    fn file_uri_keeps_windows_drives_and_rooted_paths() {
        for uri in [
            "file:///C:/Films/Test%201.mkv",
            "file://localhost/C%3A/Films/Test%201.mkv",
        ] {
            assert_eq!(
                decode_file_uri(uri),
                Some(PathBuf::from(r"C:\Films\Test 1.mkv"))
            );
        }
        assert!(decode_file_uri("file:///").unwrap().has_root());
    }

    #[test]
    fn dbus_address_extracts_unix_path() {
        assert_eq!(
            parse_dbus_unix_path("unix:path=/run/user/1000/bus"),
            Some("/run/user/1000/bus".into())
        );
        assert_eq!(
            parse_dbus_unix_path("tcp:host=127.0.0.1;unix:abstract=x,path=/tmp/my%20bus"),
            Some("/tmp/my bus".into())
        );
        assert_eq!(parse_dbus_unix_path("tcp:host=127.0.0.1"), None);
    }

    #[test]
    fn portal_response_decodes_chosen_uri_and_cancel() {
        use dbus_wire::*;
        // Build a synthetic Response(0, {"other": u(7), "uris": as(["file:///tmp/video%201.mkv"])})
        let mut e = Encoder::new();
        e.u32(0);
        e.array(8, |a| {
            a.pad(8);
            a.string("other");
            a.signature("u");
            a.u32(7);
            a.pad(8);
            a.string("uris");
            a.signature("as");
            a.array(4, |uris| {
                uris.string("file:///tmp/video%201.mkv");
            });
        });
        assert_eq!(
            parse_portal_response(&e.buf, true),
            PortalOutcome::Chosen(PathBuf::from("/tmp/video 1.mkv"))
        );

        let mut cancel = Encoder::new();
        cancel.u32(1);
        cancel.array(8, |_| {});
        assert_eq!(
            parse_portal_response(&cancel.buf, true),
            PortalOutcome::Cancelled
        );
    }

    #[test]
    fn dbus_message_round_trips_header_and_body() {
        use dbus_wire::*;
        let body = build_open_file_body("Abrir arquivo", "rpv_1");
        let wire = build_method_call(
            3,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.FileChooser",
            "OpenFile",
            Some("ssa{sv}"),
            &body,
        );
        let mut slice: &[u8] = &wire;
        let msg = read_message(&mut slice).unwrap();
        assert_eq!(msg.msg_type, 1);
        assert_eq!(msg.path.as_deref(), Some("/org/freedesktop/portal/desktop"));
        assert_eq!(
            msg.iface.as_deref(),
            Some("org.freedesktop.portal.FileChooser")
        );
        assert_eq!(msg.member.as_deref(), Some("OpenFile"));
        assert_eq!(msg.body, body);
    }
}
