//! The window on Windows: a borderless layered window the painter fills every frame, the Inno
//! setup run silently on a worker thread, and what follows a finished install (the player's
//! language, Settings' default-apps page, opening the player).

use crate::conf;
use crate::paint::Painter;
use crate::scene::{
    Action, EXIT_EMPTY_PAYLOAD, EXIT_EXTRACT, EXIT_INTERRUPTED, EXIT_LAUNCH, EXIT_TEMP_DIR, Frame,
    Hit, Lang, Scene, State,
};
use crate::text::Fonts;
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, GetDC, GetMonitorInfoW,
    HBITMAP, HDC, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, ReleaseDC, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// The setup's progress, `PostMessage(hwnd, WM_APP + 1, done, total)` from `rpv.iss`.
const WM_PROGRESS: u32 = WM_APP + 1;
/// In `Win32_UI_Controls`, a large feature for one constant.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// `wParam` of a mouse move while the left button is held.
const MK_LBUTTON: usize = 0x0001;
/// The setup's exit code, from the worker thread.
const WM_EXITED: u32 = WM_APP + 2;
/// Frames are paced to the display, but never faster than this.
const FRAME: Duration = Duration::from_micros(16_000);
/// `AppId` in `rpv.iss`: where the setup records the folder it installed into.
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6B0F2D4E-9A57-4C1B-8E3A-52D7C1A0F7E1}_is1";
/// Settings > Default apps, open on rpv's page.
const SETTINGS: &str = "ms-settings:defaultapps?registeredAppUser=rpv";
static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));

enum Event {
    /// Client position, and whether the left button is still held.
    Move(i32, i32, bool),
    /// Another window took the mouse (Alt+Tab, a prompt): no drag or press survives it.
    CaptureLost,
    Leave,
    Down(i32, i32),
    Up(i32, i32),
    Key(u16),
    Close,
    Dpi(u32),
    Progress(usize, isize),
    Exited(u32),
}

thread_local! {
    // The window procedure only queues; the loop owns the state, so nothing it calls into
    // Windows (which may send messages back synchronously) can find it borrowed.
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static HAND: Cell<bool> = const { Cell::new(false) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn point(l: LPARAM) -> (i32, i32) {
    (
        i32::from((l & 0xffff) as u16 as i16),
        i32::from(((l >> 16) & 0xffff) as u16 as i16),
    )
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let event = match msg {
        WM_MOUSEMOVE => Some(Event::Move(point(l).0, point(l).1, w & MK_LBUTTON != 0)),
        WM_CAPTURECHANGED => Some(Event::CaptureLost),
        WM_MOUSELEAVE => Some(Event::Leave),
        WM_LBUTTONDOWN => Some(Event::Down(point(l).0, point(l).1)),
        WM_LBUTTONUP => Some(Event::Up(point(l).0, point(l).1)),
        WM_KEYDOWN => Some(Event::Key(w as u16)),
        WM_CLOSE => Some(Event::Close),
        WM_PROGRESS => Some(Event::Progress(w, l)),
        WM_EXITED => Some(Event::Exited(w as u32)),
        WM_DPICHANGED => {
            // SAFETY: Windows passes the suggested window rectangle with this message.
            let r = unsafe { &*(l as *const RECT) };
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            Some(Event::Dpi(((w >> 16) & 0xffff) as u32))
        }
        WM_SETCURSOR if (l & 0xffff) as u32 == HTCLIENT => {
            let cursor = if HAND.get() { IDC_HAND } else { IDC_ARROW };
            unsafe { SetCursor(LoadCursorW(null_mut(), cursor)) };
            return 1;
        }
        _ => None,
    };
    match event {
        Some(e) => {
            EVENTS.with_borrow_mut(|q| q.push(e));
            0
        }
        None => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

/// The 32-bit premultiplied BGRA surface the window shows.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    len: usize,
}

impl Surface {
    fn new(width: usize, height: usize) -> Option<Self> {
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };
        let mut bits = null_mut();
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(null_mut(), screen);
            if dc.is_null() {
                return None;
            }
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                windows_sys::Win32::Graphics::Gdi::DeleteDC(dc);
                return None;
            }
            SelectObject(dc, bitmap);
            Some(Self {
                dc,
                bitmap,
                bits: bits.cast(),
                len: width * height * 4,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the section is `len` bytes and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}

/// The language to start in: the player's own setting from an earlier install, else Windows'.
fn first_lang() -> Lang {
    let saved = conf::path().and_then(|p| std::fs::read_to_string(p).ok());
    if let Some(lang) = saved.as_deref().and_then(conf::ui_lang) {
        return lang;
    }
    let id = unsafe { GetUserDefaultUILanguage() };
    match (id & 0x3ff, id) {
        (0x16, _) => Lang::Pt,
        // Simplified Chinese only (China, Singapore); Traditional readers get English.
        (0x04, 0x0804 | 0x1004) => Lang::Zh,
        (0x11, _) => Lang::Ja,
        _ => Lang::En,
    }
}

#[derive(Clone, Copy, Default)]
pub struct UpdateMode {
    pub enabled: bool,
    pub wait_pid: Option<u32>,
}

fn wait_for_pid(pid: u32) {
    // SAFETY: valid PID with SYNCHRONIZE access; closed immediately when WaitForSingleObject finishes.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if !handle.is_null() {
        unsafe {
            WaitForSingleObject(handle, 10_000);
            CloseHandle(handle);
        }
    }
}

fn append_setup_log(path: &std::path::Path, msg: &str) {
    use std::io::Write;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{stamp}] rpv-setup: {msg}");
    }
}

/// One install attempt: the carried setup written to a fresh private folder, run silently,
/// then removed. Internal wrapper failures use codes `100..=104` so they never collide with
/// Inno Setup's own exit codes (`1..=8`). Diagnostic lines are recorded in `%TEMP%\rpv-setup.log`.
fn attempt(hwnd: isize, lang: &str, wait_pid: Option<u32>, update: bool) -> u32 {
    let log_path = std::env::temp_dir().join("rpv-setup.log");
    append_setup_log(
        &log_path,
        &format!(
            "start lang={lang} update={update} wait_pid={:?} payload_bytes={}",
            wait_pid,
            PAYLOAD.len()
        ),
    );
    if PAYLOAD.is_empty() {
        append_setup_log(&log_path, "error code=100 embedded payload is empty");
        return EXIT_EMPTY_PAYLOAD;
    }
    if let Some(pid) = wait_pid {
        wait_for_pid(pid);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("rpv-setup-{}-{stamp}", std::process::id()));
    // A folder that already exists is not ours: never run a setup from it.
    if let Err(e) = std::fs::create_dir(&dir) {
        append_setup_log(
            &log_path,
            &format!("error code=101 create_dir {}: {e}", dir.display()),
        );
        return EXIT_TEMP_DIR;
    }
    let exe = dir.join("rpv-inno.exe");
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&exe)
        .and_then(|mut f| std::io::Write::write_all(&mut f, PAYLOAD));
    let code = match written {
        Err(e) => {
            append_setup_log(
                &log_path,
                &format!("error code=102 extract {}: {e}", exe.display()),
            );
            EXIT_EXTRACT
        }
        Ok(()) => {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args([
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/CLOSEAPPLICATIONS",
            ])
            .arg(format!("/LANG={lang}"))
            // Inno reads it as a 32-bit Integer; window handles fit.
            .arg(format!("/RPVHWND={}", hwnd as i32))
            .arg(format!("/LOG={}", log_path.display()));
            if update {
                cmd.arg("/RPVUPDATE=1");
            }
            match cmd.status() {
                Err(e) => {
                    append_setup_log(
                        &log_path,
                        &format!("error code=103 launch {}: {e}", exe.display()),
                    );
                    EXIT_LAUNCH
                }
                Ok(status) => match status.code() {
                    Some(c) => {
                        let code = c as u32;
                        append_setup_log(
                            &log_path,
                            &format!("inno exited code={code} update={update}"),
                        );
                        code
                    }
                    None => {
                        append_setup_log(
                            &log_path,
                            "error code=104 inno terminated without exit code",
                        );
                        EXIT_INTERRUPTED
                    }
                },
            }
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    code
}

fn registry_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let (key, value) = (wide(key), wide(value));
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    buf.truncate((bytes as usize / 2).saturating_sub(1));
    Some(String::from_utf16_lossy(&buf))
}

/// The player the setup installed: the folder it recorded (an earlier install's, or the
/// machine-wide one), else its default.
fn player() -> PathBuf {
    let recorded = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| registry_string(root, UNINSTALL, "InstallLocation"))
        .filter(|dir| !dir.is_empty());
    let dir = recorded.map(PathBuf::from).or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("Programs").join("rpv"))
    });
    dir.unwrap_or_default().join("bin").join("rpv.exe")
}

fn shell_open(target: &OsStr) {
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
                unsafe { CoUninitialize() };
            }
        }
    }

    let hr = unsafe {
        CoInitializeEx(
            null_mut(),
            COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
        )
    };
    let _com = ComStaGuard(hr >= 0);

    let verb = wide("open");
    let target: Vec<u16> = target.encode_wide().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
}

/// Waits out the rest of a frame on the compositor's clock; where `DwmFlush` does not wait
/// (no composition: Wine, some remote sessions) the wait is timed, so the loop never spins.
fn pace(start: Instant) {
    while start.elapsed() < FRAME {
        let before = Instant::now();
        if unsafe { DwmFlush() } < 0 || before.elapsed() < Duration::from_micros(500) {
            let left = FRAME.saturating_sub(start.elapsed()).as_millis() as u32;
            unsafe { MsgWaitForMultipleObjects(0, null(), 0, left, QS_ALLINPUT) };
            return;
        }
    }
}

struct App {
    hwnd: HWND,
    scene: Scene,
    fonts: Fonts,
    painter: Painter,
    surface: Surface,
    clock: Instant,
    hits: Frame,
    tracking: bool,
    pressed: Option<Option<Hit>>,
    /// Cursor offset from the window's corner while dragging it.
    drag: Option<(i32, i32)>,
    running: bool,
    hidden: bool,
    shown: bool,
    settings_due: Option<f64>,
    last_state: State,
    update: bool,
}

impl App {
    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    fn css(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.painter.scale, y as f32 / self.painter.scale)
    }

    fn spawn_install(&mut self, wait_pid: Option<u32>) {
        if self.running {
            return;
        }
        self.running = true;
        let (hwnd, lang, update) = (self.hwnd as isize, self.scene.lang.code(), self.update);
        std::thread::spawn(move || {
            let code = attempt(hwnd, lang, wait_pid, update);
            unsafe { PostMessageW(hwnd as HWND, WM_EXITED, code as usize, 0) };
        });
    }

    fn act(&mut self, action: Option<Action>) {
        match action {
            Some(Action::Install) => self.spawn_install(None),
            Some(Action::OpenPlayer) => shell_open(player().as_os_str()),
            _ => {}
        }
    }

    fn handle(&mut self, event: Event) {
        let now = self.now();
        match event {
            Event::Move(x, y, held) => {
                if !held {
                    self.drag = None;
                }
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    self.tracking = unsafe { TrackMouseEvent(&mut t) } != 0;
                }
                if let Some((dx, dy)) = self.drag {
                    let mut p = POINT { x: 0, y: 0 };
                    unsafe {
                        GetCursorPos(&mut p);
                        SetWindowPos(
                            self.hwnd,
                            null_mut(),
                            p.x - dx,
                            p.y - dy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    return;
                }
                let (cx, cy) = self.css(x, y);
                self.scene.hover = self.hits.hit(cx, cy);
            }
            Event::CaptureLost => {
                self.drag = None;
                self.pressed = None;
            }
            Event::Leave => {
                self.tracking = false;
                self.scene.hover = None;
            }
            Event::Down(x, y) => {
                let (cx, cy) = self.css(x, y);
                let hit = self.hits.hit(cx, cy);
                self.pressed = Some(hit);
                if hit.is_none() && !self.scene.menu_open {
                    let mut p = POINT { x: 0, y: 0 };
                    let mut r = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    unsafe {
                        GetCursorPos(&mut p);
                        GetWindowRect(self.hwnd, &mut r);
                    }
                    self.drag = Some((p.x - r.left, p.y - r.top));
                }
                unsafe { SetCapture(self.hwnd) };
            }
            Event::Up(x, y) => {
                unsafe { ReleaseCapture() };
                let dragged = self.drag.take().is_some();
                let (cx, cy) = self.css(x, y);
                let hit = self.hits.hit(cx, cy);
                // A click lands where it began; a drag is no click.
                if self.pressed.take() == Some(hit) && !dragged {
                    let action = self.scene.press(hit, now);
                    self.act(action);
                }
            }
            Event::Key(key) if key == VK_RETURN => {
                let action = self.scene.enter(now);
                self.act(action);
            }
            Event::Key(key) if key == VK_ESCAPE && self.scene.menu_open => {
                self.scene.press(None, now);
            }
            Event::Key(_) => {}
            Event::Close => {
                let action = self.scene.press(Some(Hit::Close), now);
                self.act(action);
            }
            Event::Dpi(dpi) => self.rescale(dpi),
            Event::Progress(done, total) => {
                if self.scene.state == State::Installing && total > 0 {
                    self.scene.target = (done as f32 / total as f32).clamp(0.0, 1.0);
                }
            }
            Event::Exited(code) => {
                self.running = false;
                // After the setup, so its tested defaults land first in a new config;
                // `--update` preserves existing user config.
                if !self.update
                    && code == 0
                    && let Some(path) = conf::path()
                {
                    let _ = conf::set_ui_lang(&path, self.scene.lang.code());
                }
                self.scene.exit = Some(code);
                if self.update && code == 0 {
                    shell_open(player().as_os_str());
                    return;
                }
                // Closed during the install and it failed: say so instead of vanishing.
                if code != 0 && self.scene.state == State::Closing {
                    self.scene.reopen_failed(now);
                    if std::mem::take(&mut self.hidden) {
                        unsafe {
                            ShowWindow(self.hwnd, SW_SHOW);
                            SetForegroundWindow(self.hwnd);
                        }
                    }
                }
            }
        }
    }

    fn rescale(&mut self, dpi: u32) {
        let s = (dpi.clamp(48, 384) as f32 / 96.0).clamp(0.5, 4.0);
        let old = self.painter.scale;
        if s == old {
            return;
        }
        self.painter.set_scale(s);
        match Surface::new(self.painter.width, self.painter.height) {
            Some(surface) => self.surface = surface,
            // No memory for the bigger surface: stay drawn at the old size.
            None => return self.painter.set_scale(old),
        }
        if let Some((dx, dy)) = &mut self.drag {
            (*dx, *dy) = ((*dx as f32 * s / old) as i32, (*dy as f32 * s / old) as i32);
        }
    }

    fn draw(&mut self) {
        let s = self.painter.scale;
        if self.surface.len != self.painter.width * self.painter.height * 4 {
            return;
        }
        let frame = self.scene.frame(self.now(), &mut self.fonts, s);
        self.painter.render(
            &frame.ops,
            &self.fonts,
            frame.opacity,
            self.surface.pixels(),
        );
        HAND.set(
            self.scene.hover.is_some() && frame.hits.iter().any(|h| Some(h.1) == self.scene.hover),
        );
        self.hits = frame;
        let size = SIZE {
            cx: self.painter.width as i32,
            cy: self.painter.height as i32,
        };
        let origin = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                null_mut(),
                null(),
                &size,
                self.surface.dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            );
            if !self.shown {
                self.shown = true;
                ShowWindow(self.hwnd, SW_SHOW);
                SetForegroundWindow(self.hwnd);
            }
        }
    }

    /// What the loop does after the frame: Settings a second after "done", and the end of the
    /// closing fade (hide while the setup still runs, else quit). `false` quits.
    fn after(&mut self) -> bool {
        let now = self.now();
        if self.scene.state != self.last_state {
            self.last_state = self.scene.state;
            if self.scene.state == State::Done && self.scene.as_default {
                self.settings_due = Some(now + 1.0);
            }
        }
        if self.settings_due.is_some_and(|due| now >= due) {
            self.settings_due = None;
            shell_open(OsStr::new(SETTINGS));
        }
        if self.update && self.scene.exit == Some(0) {
            return false;
        }
        if self.scene.state == State::Closing && now - self.scene.since >= 0.5 {
            if !self.running {
                return false;
            }
            if !self.hidden {
                self.hidden = true;
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            }
        }
        true
    }
}

pub fn run(update: UpdateMode) {
    let class = wide("rpv-setup");
    let title = wide("rpv");
    let hwnd = unsafe {
        let module = GetModuleHandleW(null());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: LoadIconW(module, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: LoadIconW(module, 1 as _),
        };
        RegisterClassExW(&wc);
        // Born on the cursor's monitor, so its DPI is the one the window starts with.
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            cursor.x,
            cursor.y,
            1,
            1,
            null_mut(),
            null_mut(),
            module,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let s = (unsafe { GetDpiForWindow(hwnd) }.clamp(48, 384) as f32 / 96.0).clamp(0.5, 4.0);
    let painter = Painter::new(s);
    let Some(surface) = Surface::new(painter.width, painter.height) else {
        return;
    };
    unsafe {
        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(
            MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        );
        let work = info.rcWork;
        let (w, h) = (painter.width as i32, painter.height as i32);
        let x = work.left + (work.right - work.left - w) / 2;
        let y = work.top + (work.bottom - work.top - h) / 2;
        SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    let mut scene = Scene::new(first_lang(), 0.0);
    if update.enabled {
        scene.as_default = false;
        scene.state = State::Installing;
        scene.since = 0.0;
    }
    let last_state = scene.state;
    let clock = Instant::now();
    let mut app = App {
        hwnd,
        scene,
        fonts: Fonts::new(),
        painter,
        surface,
        clock,
        hits: Frame {
            ops: Vec::new(),
            opacity: 0.0,
            hits: Vec::new(),
        },
        tracking: false,
        pressed: None,
        drag: None,
        running: false,
        hidden: false,
        shown: false,
        settings_due: None,
        last_state,
        update: update.enabled,
    };
    if update.enabled {
        app.spawn_install(update.wait_pid);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let start = Instant::now();
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        for event in EVENTS.with_borrow_mut(std::mem::take) {
            app.handle(event);
        }
        if !app.after() {
            break;
        }
        if app.hidden || unsafe { IsIconic(hwnd) } != 0 {
            // Nothing to draw: sleep until the setup or Windows has something to say.
            unsafe { WaitMessage() };
            continue;
        }
        app.draw();
        pace(start);
    }
    // Closed before the second passed: the page the person asked for still opens.
    if app.settings_due.is_some() {
        shell_open(OsStr::new(SETTINGS));
    }
}
