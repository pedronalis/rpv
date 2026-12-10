//! Native system file picker without third-party crates.
//!
//! - Linux: XDG Desktop Portal (`org.freedesktop.portal.FileChooser.OpenFile`) over the session
//!   D-Bus Unix socket, falling back to `kdialog` and `zenity` only when the portal is unavailable
//!   (never when the user cancels).
//! - Windows: `comdlg32.dll` (`GetOpenFileNameW`).

use std::path::PathBuf;

/// Opens the system file picker with `title` and returns the chosen path, or `None` if cancelled
/// or unavailable.
pub fn pick_file(title: &str) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        match portal_open_file(title) {
            PortalOutcome::Chosen(path) => return Some(path),
            PortalOutcome::Cancelled => return None,
            PortalOutcome::Unavailable => {}
        }
        pick_file_unix_fallback(title)
    }
    #[cfg(windows)]
    {
        pick_file_windows(title)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = title;
        None
    }
}

/// Decodes a `file://` URI into a local filesystem path.
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| uri.strip_prefix("file://").map(str::to_owned))?;
    let bytes = percent_decode(rest.as_bytes());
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
        let s = s.strip_prefix('/').unwrap_or(&s);
        Some(PathBuf::from(s))
    }
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (hex(input[i + 1]), hex(input[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
enum PortalOutcome {
    Chosen(PathBuf),
    Cancelled,
    Unavailable,
}

#[cfg(any(target_os = "linux", test))]
fn parse_dbus_unix_path(address: &str) -> Option<String> {
    for entry in address.split(';') {
        let Some(rest) = entry.strip_prefix("unix:") else {
            continue;
        };
        for pair in rest.split(',') {
            if let Some(raw) = pair.strip_prefix("path=") {
                let bytes = percent_decode(raw.as_bytes());
                return String::from_utf8(bytes).ok();
            }
        }
    }
    None
}

// ---- Minimal D-Bus wire protocol (little-endian, SASL EXTERNAL) for FileChooser portal ----

#[cfg(any(target_os = "linux", test))]
mod dbus_wire {
    use super::{PortalOutcome, decode_file_uri};
    use std::io::{self, Read, Write};

    pub struct Encoder {
        pub buf: Vec<u8>,
    }

    impl Encoder {
        pub fn new() -> Self {
            Self { buf: Vec::new() }
        }
        pub fn pad(&mut self, align: usize) {
            let rem = self.buf.len() % align;
            if rem != 0 {
                self.buf.resize(self.buf.len() + (align - rem), 0);
            }
        }
        pub fn u32(&mut self, v: u32) {
            self.pad(4);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }
        pub fn string(&mut self, s: &str) {
            self.u32(s.len() as u32);
            self.buf.extend_from_slice(s.as_bytes());
            self.buf.push(0);
        }
        pub fn signature(&mut self, sig: &str) {
            self.buf.push(sig.len() as u8);
            self.buf.extend_from_slice(sig.as_bytes());
            self.buf.push(0);
        }
        pub fn header_field_string(&mut self, code: u8, sig: &str, val: &str) {
            self.pad(8);
            self.buf.push(code);
            self.signature(sig);
            self.string(val);
        }
        pub fn header_field_sig(&mut self, code: u8, val: &str) {
            self.pad(8);
            self.buf.push(code);
            self.signature("g");
            self.signature(val);
        }
        pub fn array(&mut self, elem_align: usize, f: impl FnOnce(&mut Self)) {
            self.pad(4);
            let len_pos = self.buf.len();
            self.buf.extend_from_slice(&0u32.to_le_bytes());
            self.pad(elem_align);
            let start = self.buf.len();
            f(self);
            let len = (self.buf.len() - start) as u32;
            self.buf[len_pos..len_pos + 4].copy_from_slice(&len.to_le_bytes());
        }
    }

    pub fn build_method_call(
        serial: u32,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        body_sig: Option<&str>,
        body: &[u8],
    ) -> Vec<u8> {
        let mut e = Encoder::new();
        // Fixed 12-byte header: endian 'l', METHOD_CALL (1), flags 0, version 1.
        e.buf.extend_from_slice(&[b'l', 1, 0, 1]);
        e.u32(body.len() as u32);
        e.u32(serial);
        e.array(8, |h| {
            h.header_field_string(1, "o", path);
            h.header_field_string(2, "s", iface);
            h.header_field_string(3, "s", member);
            h.header_field_string(6, "s", dest);
            if let Some(sig) = body_sig {
                h.header_field_sig(8, sig);
            }
        });
        e.pad(8);
        e.buf.extend_from_slice(body);
        e.buf
    }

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

    pub struct Decoder<'a> {
        data: &'a [u8],
        pos: usize,
        le: bool,
    }

    impl<'a> Decoder<'a> {
        pub fn new(data: &'a [u8], le: bool) -> Self {
            Self { data, pos: 0, le }
        }
        fn pad(&mut self, align: usize) -> Option<()> {
            let rem = self.pos % align;
            if rem != 0 {
                self.pos = self.pos.checked_add(align - rem)?;
            }
            (self.pos <= self.data.len()).then_some(())
        }
        pub fn u8(&mut self) -> Option<u8> {
            let b = *self.data.get(self.pos)?;
            self.pos += 1;
            Some(b)
        }
        pub fn u32(&mut self) -> Option<u32> {
            self.pad(4)?;
            let bytes: [u8; 4] = self.data.get(self.pos..self.pos + 4)?.try_into().ok()?;
            self.pos += 4;
            Some(if self.le {
                u32::from_le_bytes(bytes)
            } else {
                u32::from_be_bytes(bytes)
            })
        }
        pub fn string(&mut self) -> Option<&'a str> {
            let len = self.u32()? as usize;
            let end = self.pos.checked_add(len)?;
            let next = end.checked_add(1)?;
            if next > self.data.len() || self.data[end] != 0 {
                return None;
            }
            let s = &self.data[self.pos..end];
            self.pos = next;
            std::str::from_utf8(s).ok()
        }
        pub fn signature(&mut self) -> Option<&'a str> {
            let len = self.u8()? as usize;
            let end = self.pos.checked_add(len)?;
            let next = end.checked_add(1)?;
            if next > self.data.len() || self.data[end] != 0 {
                return None;
            }
            let s = &self.data[self.pos..end];
            self.pos = next;
            std::str::from_utf8(s).ok()
        }
        /// Skips a single complete D-Bus value of type `sig`, advancing past it.
        pub fn skip_type(&mut self, sig: &str) -> Option<()> {
            let first = sig.as_bytes().first().copied()?;
            match first {
                b'y' => {
                    self.u8()?;
                }
                b'n' | b'q' => {
                    self.pad(2)?;
                    self.pos = self.pos.checked_add(2)?;
                }
                b'b' | b'i' | b'u' | b'h' => {
                    self.u32()?;
                }
                b'x' | b't' | b'd' => {
                    self.pad(8)?;
                    self.pos = self.pos.checked_add(8)?;
                }
                b's' | b'o' => {
                    let len = self.u32()? as usize;
                    let end = self.pos.checked_add(len)?;
                    let next = end.checked_add(1)?;
                    if next > self.data.len() || self.data[end] != 0 {
                        return None;
                    }
                    self.pos = next;
                }
                b'g' => {
                    let len = self.u8()? as usize;
                    let end = self.pos.checked_add(len)?;
                    let next = end.checked_add(1)?;
                    if next > self.data.len() || self.data[end] != 0 {
                        return None;
                    }
                    self.pos = next;
                }
                b'v' => {
                    let inner = self.signature()?;
                    self.skip_type(inner)?;
                }
                b'a' => {
                    let elem = sig.get(1..)?;
                    let align = type_align(elem.as_bytes().first().copied()?);
                    let byte_len = self.u32()? as usize;
                    self.pad(align)?;
                    self.pos = self.pos.checked_add(byte_len)?;
                }
                b'(' | b'{' => {
                    self.pad(8)?;
                    let close = if first == b'(' { b')' } else { b'}' };
                    let mut rest = &sig[1..];
                    while let Some(&b) = rest.as_bytes().first() {
                        if b == close {
                            break;
                        }
                        let step = single_type_len(rest)?;
                        self.skip_type(&rest[..step])?;
                        rest = &rest[step..];
                    }
                }
                _ => return None,
            }
            (self.pos <= self.data.len()).then_some(())
        }
    }

    fn type_align(tag: u8) -> usize {
        match tag {
            b'y' | b'g' | b'v' => 1,
            b'n' | b'q' => 2,
            b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
            b'x' | b't' | b'd' | b'(' | b'{' => 8,
            _ => 1,
        }
    }

    fn single_type_len(sig: &str) -> Option<usize> {
        let bytes = sig.as_bytes();
        let first = *bytes.first()?;
        match first {
            b'a' => Some(1 + single_type_len(&sig[1..])?),
            b'(' | b'{' => {
                let close = if first == b'(' { b')' } else { b'}' };
                let mut depth = 0usize;
                for (i, &b) in bytes.iter().enumerate() {
                    if b == first {
                        depth += 1;
                    } else if b == close {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                }
                None
            }
            _ => Some(1),
        }
    }

    #[derive(Debug)]
    pub struct Message {
        pub msg_type: u8,
        pub le: bool,
        pub reply_serial: Option<u32>,
        pub path: Option<String>,
        pub iface: Option<String>,
        pub member: Option<String>,
        pub body: Vec<u8>,
    }

    pub fn read_message(r: &mut impl Read) -> io::Result<Message> {
        let mut head = [0u8; 16];
        r.read_exact(&mut head)?;
        let le = match head[0] {
            b'l' => true,
            b'B' => false,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "dbus endian")),
        };
        let u32_at = |slice: &[u8]| -> u32 {
            let b: [u8; 4] = slice.try_into().unwrap();
            if le {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }
        };
        let msg_type = head[1];
        let body_len = u32_at(&head[4..8]) as usize;
        let fields_len = u32_at(&head[12..16]) as usize;
        if fields_len > 64 * 1024 || body_len > 4 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "dbus size"));
        }
        let pad = (8 - ((16 + fields_len) % 8)) % 8;
        let mut fields = vec![0u8; fields_len + pad];
        r.read_exact(&mut fields)?;
        let mut body = vec![0u8; body_len];
        r.read_exact(&mut body)?;

        let mut d = Decoder::new(&fields[..fields_len], le);
        let (mut reply_serial, mut path, mut iface, mut member) = (None, None, None, None);
        while d.pos < fields_len {
            if d.pad(8).is_none() || d.pos >= fields_len {
                break;
            }
            let Some(code) = d.u8() else { break };
            let Some(sig) = d.signature() else { break };
            match (code, sig) {
                (1, "o") => path = d.string().map(str::to_owned),
                (2, "s") => iface = d.string().map(str::to_owned),
                (3, "s") => member = d.string().map(str::to_owned),
                (5, "u") => reply_serial = d.u32(),
                _ => {
                    if d.skip_type(sig).is_none() {
                        break;
                    }
                }
            }
        }
        Ok(Message {
            msg_type,
            le,
            reply_serial,
            path,
            iface,
            member,
            body,
        })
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

    #[cfg(target_os = "linux")]
    pub fn read_line(r: &mut impl Read) -> io::Result<String> {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while buf.len() < 4096 {
            r.read_exact(&mut byte)?;
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n") {
                return Ok(String::from_utf8_lossy(&buf).into_owned());
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sasl line too long",
        ))
    }

    #[cfg(target_os = "linux")]
    pub fn auth_external(stream: &mut (impl Read + Write)) -> io::Result<()> {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: `geteuid` takes no arguments and cannot fail.
        let uid = unsafe { geteuid() }.to_string();
        let mut hex = String::with_capacity(uid.len() * 2);
        for b in uid.bytes() {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        stream.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())?;
        stream.flush()?;
        let line = read_line(stream)?;
        if !line.starts_with("OK ") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, line));
        }
        stream.write_all(b"BEGIN\r\n")?;
        stream.flush()?;
        Ok(())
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
fn pick_file_windows(title: &str) -> Option<PathBuf> {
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

    let filter: Vec<u16> = "Media\0*.mkv;*.mp4;*.webm;*.avi;*.mov;*.m4v;*.ts;*.m2ts;*.mts;*.flv;*.wmv;*.asf;*.mpg;*.mpeg;*.vob;*.ogv;*.3gp;*.mp3;*.flac;*.opus;*.ogg;*.m4a;*.aac;*.wav;*.wma;*.ac3;*.dts\0All files\0*.*\0\0"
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
