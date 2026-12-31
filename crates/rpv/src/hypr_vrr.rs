//! Whether the compositor or display pipeline runs the window's monitor in variable refresh.
//! Priority: Hyprland IPC > Sway IPC > Linux DRM KMS (`vrr_capable` + CRTC `VRR_ENABLED`, with
//! KWin `kwinoutputconfig.json` as policy hint). NVIDIA's driver never reports VRR through
//! `VK_EXT_present_timing` (its refresh interval stays fixed), while the compositor or KMS does.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::update::{Json, parse_json};

/// Quick polls (50 ms) after the window lands on a monitor: two seconds.
const QUICK_POLLS: u32 = 40;
/// Cap on Sway IPC JSON replies (4 MiB).
const SWAY_MAX_REPLY: usize = 4 * 1024 * 1024;
const SWAY_IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const SWAY_GET_OUTPUTS: u32 = 3;
const SWAY_GET_TREE: u32 = 4;

enum Backend {
    Hyprland(PathBuf),
    Sway(PathBuf),
    #[cfg(target_os = "linux")]
    Drm,
}

impl Backend {
    fn is_compositor_scoped(&self) -> bool {
        match self {
            Backend::Hyprland(_) | Backend::Sway(_) => true,
            #[cfg(target_os = "linux")]
            Backend::Drm => false,
        }
    }
}

/// Polls the active VRR backend on its own thread; the present loop only reads atomic flags.
pub struct VrrWatch {
    on: Arc<AtomicBool>,
    /// Compositor/display expects VRR for a fullscreen window (Hyprland `misc:vrr != 0`, Sway
    /// enabled output, or DRM `vrr_capable` not blocked by KWin `Never`).
    expects: Arc<AtomicBool>,
    /// The watcher has read the window's monitor since the window landed on it.
    read: Arc<AtomicBool>,
    /// True when the backend checks whether our window is on the monitor's active workspace
    /// (Hyprland/Sway). False for raw DRM KMS, where the caller also gates by `!occluded`.
    compositor_scoped: bool,
    monitor: Arc<Mutex<Option<String>>>,
    /// Wakes the watcher when the window lands on another monitor.
    wake: Arc<Condvar>,
}

impl VrrWatch {
    /// Picks the highest-priority available backend (`Hyprland > Sway > DRM KMS`).
    pub fn start() -> Option<Self> {
        let backend = if let Some(s) = hypr_socket() {
            Backend::Hyprland(s)
        } else if let Some(s) = sway_socket() {
            Backend::Sway(s)
        } else {
            #[cfg(target_os = "linux")]
            {
                Path::new("/sys/class/drm")
                    .is_dir()
                    .then_some(Backend::Drm)?
            }
            #[cfg(not(target_os = "linux"))]
            {
                return None;
            }
        };
        let compositor_scoped = backend.is_compositor_scoped();
        let on = Arc::new(AtomicBool::new(false));
        let monitor: Arc<Mutex<Option<String>>> = Arc::default();
        let expects = Arc::new(AtomicBool::new(false));
        let read = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Condvar::new());
        let (flag, name, wanted_vrr) = (on.clone(), monitor.clone(), expects.clone());
        let (has_read, woken) = (read.clone(), wake.clone());
        std::thread::Builder::new()
            .name("rpv-vrr".into())
            .spawn(move || {
                let mut hypr_vrr_mode = 0i64;
                match &backend {
                    Backend::Hyprland(socket) => {
                        let option = query_hypr(socket, b"getoption misc:vrr");
                        hypr_vrr_mode = option.as_deref().and_then(vrr_option).unwrap_or(0);
                        wanted_vrr.store(hypr_vrr_mode != 0, Ordering::Relaxed);
                    }
                    Backend::Sway(socket) => {
                        let outputs = query_sway(socket, SWAY_GET_OUTPUTS);
                        wanted_vrr.store(
                            outputs.as_deref().is_some_and(sway_any_vrr_enabled),
                            Ordering::Relaxed,
                        );
                    }
                    #[cfg(target_os = "linux")]
                    Backend::Drm => {}
                }
                let (mut seen, mut quick) = (None, 0u32);
                loop {
                    let wanted = name.lock().ok().and_then(|n| n.clone());
                    if wanted != seen {
                        (seen, quick) = (wanted.clone(), QUICK_POLLS);
                    }
                    let (vrr, new_expects) = match (&backend, wanted.as_deref()) {
                        (Backend::Hyprland(socket), Some(m)) => {
                            // With `misc:vrr == 2` (fullscreen-only), check that our window on the
                            // monitor's workspace is actually fullscreen before reporting VRR active.
                            let active = query_hypr(socket, b"monitors").is_some_and(|text| {
                                monitor_vrr(&text, m) == Some(true)
                                    && query_hypr(socket, b"clients").is_some_and(|clients| {
                                        let Some(mws) = monitor_workspace(&text, m) else {
                                            return false;
                                        };
                                        let pid = std::process::id();
                                        let ours = client_workspace(&clients, pid);
                                        if ours != Some(mws) {
                                            return false;
                                        }
                                        if hypr_vrr_mode == 2 {
                                            client_fullscreen(&clients, pid, mws)
                                        } else {
                                            true
                                        }
                                    })
                            });
                            (active, None)
                        }
                        (Backend::Sway(socket), Some(m)) => {
                            let (active, exp) = query_sway(socket, SWAY_GET_OUTPUTS)
                                .and_then(|outputs| {
                                    let (enabled, ws) = sway_output_vrr(&outputs, m)?;
                                    let on_ws = enabled
                                        && ws.as_deref().is_some_and(|ws_name| {
                                            query_sway(socket, SWAY_GET_TREE).is_some_and(|tree| {
                                                sway_pid_on_workspace(
                                                    &tree,
                                                    std::process::id(),
                                                    ws_name,
                                                )
                                            })
                                        });
                                    Some((on_ws, Some(enabled)))
                                })
                                .unwrap_or((false, None));
                            (active, exp)
                        }
                        #[cfg(target_os = "linux")]
                        (Backend::Drm, Some(m)) => {
                            let status = drm_read_monitor_vrr(Path::new("/sys/class/drm"), m);
                            let policy = read_kwin_vrr_policy(m);
                            let exp = drm_expects_vrr(status.capable, policy);
                            (status.enabled, Some(exp))
                        }
                        (_, None) => (false, None),
                    };
                    let Ok(current) = name.lock() else { return };
                    // A reading counts only while the window is still on the monitor read.
                    if *current == wanted {
                        flag.store(vrr, Ordering::Relaxed);
                        if let Some(exp) = new_expects {
                            wanted_vrr.store(exp, Ordering::Relaxed);
                        }
                        has_read.store(wanted.is_some(), Ordering::Relaxed);
                    }
                    // Ends with the player: the watch is never dropped before exit.
                    if Arc::strong_count(&flag) == 1 {
                        return;
                    }
                    // Right after the window lands on a monitor, VRR is caught within 50 ms so
                    // the first presents already pace exactly; landing on one wakes the watcher.
                    quick = if vrr { 0 } else { quick.saturating_sub(1) };
                    let pause = Duration::from_millis(if quick > 0 { 50 } else { 500 });
                    if woken
                        .wait_timeout_while(current, pause, |m| *m == wanted)
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self {
            on,
            expects,
            read,
            compositor_scoped,
            monitor,
            wake,
        })
    }
    /// The monitor the window is on (its connector name, as `DP-4`).
    pub fn follow(&self, monitor: Option<String>) {
        if let Ok(mut m) = self.monitor.lock()
            && *m != monitor
        {
            *m = monitor;
            self.on.store(false, Ordering::Relaxed);
            self.read.store(false, Ordering::Relaxed);
            self.wake.notify_one();
        }
    }
    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }
    /// Whether [`Self::on`] already comes from a reading of the window's monitor.
    pub fn read(&self) -> bool {
        self.read.load(Ordering::Relaxed)
    }
    /// Whether the backend expects VRR on for the fullscreen player.
    pub fn expects(&self) -> bool {
        self.expects.load(Ordering::Relaxed)
    }
    /// True for Hyprland/Sway (workspace-scoped), false for raw DRM KMS (caller gates `!occluded`).
    pub fn is_compositor_scoped(&self) -> bool {
        self.compositor_scoped
    }
}

// ---------------------------------------------------------------------------
// Hyprland IPC backend
// ---------------------------------------------------------------------------

fn hypr_socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    path.exists().then_some(path)
}

fn query_hypr(socket: &PathBuf, command: &[u8]) -> Option<String> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    stream.write_all(command).ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    Some(text)
}

/// The value of `getoption misc:vrr` (`int: 2`).
fn vrr_option(text: &str) -> Option<i64> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("int: "))
        .and_then(|v| v.trim().parse().ok())
}

/// `name`'s block in `hyprctl monitors` text.
fn monitor_block<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let header = format!("Monitor {name} ");
    text.split("\nMonitor ").find_map(|b| {
        let b = b.strip_prefix("Monitor ").unwrap_or(b);
        format!("Monitor {b}").starts_with(&header).then_some(b)
    })
}

/// The `vrr:` line of `name`'s block in `hyprctl monitors` text.
fn monitor_vrr(text: &str, name: &str) -> Option<bool> {
    monitor_block(text, name)?
        .lines()
        .find_map(|l| l.trim().strip_prefix("vrr: "))
        .map(|v| v.trim() == "true")
}

/// The workspace id `name` shows (`active workspace: 2 (2)`).
fn monitor_workspace(text: &str, name: &str) -> Option<i64> {
    let value = monitor_block(text, name)?
        .lines()
        .find_map(|l| l.trim().strip_prefix("active workspace: "))?;
    value.split_whitespace().next()?.parse().ok()
}

/// The workspace id of the first window of process `pid` in `hyprctl clients` text.
fn client_workspace(text: &str, pid: u32) -> Option<i64> {
    let pid_line = format!("pid: {pid}");
    text.split("\nWindow ").find_map(|w| {
        w.lines().any(|l| l.trim() == pid_line).then(|| {
            w.lines()
                .find_map(|l| l.trim().strip_prefix("workspace: "))?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })?
    })
}

/// True when any window of `pid` on workspace `ws` is fullscreen (`fullscreen != 0`).
fn client_fullscreen(text: &str, pid: u32, ws: i64) -> bool {
    let pid_line = format!("pid: {pid}");
    text.split("\nWindow ").any(|w| {
        if !w.lines().any(|l| l.trim() == pid_line) {
            return false;
        }
        let on_ws = w
            .lines()
            .find_map(|l| l.trim().strip_prefix("workspace: "))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse::<i64>().ok())
            == Some(ws);
        if !on_ws {
            return false;
        }
        w.lines()
            .find_map(|l| l.trim().strip_prefix("fullscreen: "))
            .and_then(|v| v.trim().parse::<i64>().ok())
            .is_some_and(|v| v != 0)
    })
}

// ---------------------------------------------------------------------------
// Sway IPC backend
// ---------------------------------------------------------------------------

fn sway_socket() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("SWAYSOCK")?);
    path.exists().then_some(path)
}

fn encode_sway_ipc(msg_type: u32, payload: &[u8]) -> [u8; 14] {
    let mut header = [0u8; 14];
    header[0..6].copy_from_slice(SWAY_IPC_MAGIC);
    header[6..10].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[10..14].copy_from_slice(&msg_type.to_le_bytes());
    header
}

fn query_sway(socket: &Path, msg_type: u32) -> Option<String> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .ok()?;
    let header = encode_sway_ipc(msg_type, &[]);
    stream.write_all(&header).ok()?;
    let mut reply_hdr = [0u8; 14];
    stream.read_exact(&mut reply_hdr).ok()?;
    if &reply_hdr[0..6] != SWAY_IPC_MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(reply_hdr[6..10].try_into().ok()?) as usize;
    if len > SWAY_MAX_REPLY {
        return None;
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn sway_any_vrr_enabled(outputs_json: &str) -> bool {
    let Ok(Json::Arr(outputs)) = parse_json(outputs_json) else {
        return false;
    };
    outputs.iter().any(|o| {
        o.get("adaptive_sync_status")
            .and_then(Json::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("enabled"))
    })
}

fn sway_output_vrr(outputs_json: &str, monitor: &str) -> Option<(bool, Option<String>)> {
    let Json::Arr(outputs) = parse_json(outputs_json).ok()? else {
        return None;
    };
    let output = outputs
        .iter()
        .find(|o| o.get("name").and_then(Json::as_str) == Some(monitor))?;
    let enabled = output
        .get("adaptive_sync_status")
        .and_then(Json::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("enabled"));
    let ws = output
        .get("current_workspace")
        .and_then(Json::as_str)
        .map(str::to_owned);
    Some((enabled, ws))
}

fn tree_contains_pid(node: &Json, pid: u64) -> bool {
    if node.get("pid").and_then(Json::as_u64) == Some(pid) {
        return true;
    }
    for field in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(field).and_then(Json::as_array)
            && children.iter().any(|c| tree_contains_pid(c, pid))
        {
            return true;
        }
    }
    false
}

fn find_workspace_with_pid(node: &Json, pid: u64, workspace: &str) -> bool {
    if node.get("type").and_then(Json::as_str) == Some("workspace")
        && node.get("name").and_then(Json::as_str) == Some(workspace)
    {
        return tree_contains_pid(node, pid);
    }
    for field in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(field).and_then(Json::as_array)
            && children
                .iter()
                .any(|c| find_workspace_with_pid(c, pid, workspace))
        {
            return true;
        }
    }
    false
}

fn sway_pid_on_workspace(tree_json: &str, pid: u32, workspace: &str) -> bool {
    let Ok(root) = parse_json(tree_json) else {
        return false;
    };
    find_workspace_with_pid(&root, u64::from(pid), workspace)
}

// ---------------------------------------------------------------------------
// Universal Linux DRM KMS backend + KWin policy hint
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KwinVrrPolicy {
    Never,
    Always,
    Automatic,
}

#[cfg(any(target_os = "linux", test))]
fn drm_expects_vrr(vrr_capable: bool, policy: Option<KwinVrrPolicy>) -> bool {
    !matches!(policy, Some(KwinVrrPolicy::Never)) && vrr_capable
}

#[cfg(any(target_os = "linux", test))]
fn kwin_policy_from_entry(entry: &Json) -> Option<KwinVrrPolicy> {
    let raw = entry.get("vrrPolicy")?;
    if let Some(s) = raw.as_str() {
        return match s.trim().to_ascii_lowercase().as_str() {
            "never" => Some(KwinVrrPolicy::Never),
            "always" => Some(KwinVrrPolicy::Always),
            "automatic" => Some(KwinVrrPolicy::Automatic),
            _ => None,
        };
    }
    match raw.as_u64()? {
        0 => Some(KwinVrrPolicy::Never),
        1 => Some(KwinVrrPolicy::Always),
        2 => Some(KwinVrrPolicy::Automatic),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn kwin_vrr_policy(json: &str, monitor: &str) -> Option<KwinVrrPolicy> {
    let root = parse_json(json).ok()?;
    let matches_monitor = |entry: &Json| {
        entry.get("connectorName").and_then(Json::as_str) == Some(monitor)
            || entry.get("name").and_then(Json::as_str) == Some(monitor)
    };
    if let Some(sections) = root.as_array() {
        for sec in sections {
            if sec.get("name").and_then(Json::as_str) == Some("outputs")
                && let Some(data) = sec.get("data").and_then(Json::as_array)
                && let Some(entry) = data.iter().find(|e| matches_monitor(e))
            {
                return kwin_policy_from_entry(entry);
            }
        }
    } else if let Some(outputs) = root.get("outputs").and_then(Json::as_array)
        && let Some(entry) = outputs.iter().find(|e| matches_monitor(e))
    {
        return kwin_policy_from_entry(entry);
    }
    None
}

#[cfg(target_os = "linux")]
fn read_kwin_vrr_policy(monitor: &str) -> Option<KwinVrrPolicy> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let text = std::fs::read_to_string(base.join("kwinoutputconfig.json")).ok()?;
    kwin_vrr_policy(&text, monitor)
}

#[cfg(any(target_os = "linux", test))]
fn drm_connector_for_name(sysfs_root: &Path, monitor: &str) -> Option<(PathBuf, u32)> {
    let entries = std::fs::read_dir(sysfs_root).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_str()?;
        let rest = name.strip_prefix("card")?;
        let (card_num, connector) = rest.split_once('-')?;
        if card_num.is_empty()
            || !card_num.bytes().all(|b| b.is_ascii_digit())
            || connector != monitor
        {
            continue;
        }
        let raw_id = std::fs::read_to_string(entry.path().join("connector_id")).ok()?;
        let connector_id: u32 = raw_id.trim().parse().ok()?;
        return Some((
            PathBuf::from(format!("/dev/dri/card{card_num}")),
            connector_id,
        ));
    }
    None
}

#[cfg(target_os = "linux")]
mod drm_ioctl {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const DRM_IOCTL_BASE: u32 = b'd' as u32;
    const DRM_IOC_WRITE: u32 = 1;
    const DRM_IOC_READ: u32 = 2;
    pub const DRM_CLIENT_CAP_ATOMIC: u64 = 3;
    pub const DRM_MODE_OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
    pub const DRM_MODE_OBJECT_CRTC: u32 = 0xcccc_cccc;

    const fn drm_ioc(dir: u32, nr: u8, size: usize) -> libc::Ioctl {
        ((dir << 30) | ((size as u32) << 16) | (DRM_IOCTL_BASE << 8) | (nr as u32)) as libc::Ioctl
    }

    pub const DRM_IOCTL_SET_CLIENT_CAP: libc::Ioctl =
        drm_ioc(DRM_IOC_WRITE, 0x0d, std::mem::size_of::<DrmSetClientCap>());
    pub const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::Ioctl = drm_ioc(
        DRM_IOC_READ | DRM_IOC_WRITE,
        0xb9,
        std::mem::size_of::<DrmModeObjGetProperties>(),
    );
    pub const DRM_IOCTL_MODE_GETPROPERTY: libc::Ioctl = drm_ioc(
        DRM_IOC_READ | DRM_IOC_WRITE,
        0xaa,
        std::mem::size_of::<DrmModeGetProperty>(),
    );

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmSetClientCap {
        pub capability: u64,
        pub value: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeObjGetProperties {
        pub props_ptr: u64,
        pub prop_values_ptr: u64,
        pub count_props: u32,
        pub obj_id: u32,
        pub obj_type: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeGetProperty {
        pub values_ptr: u64,
        pub enum_blob_ptr: u64,
        pub prop_id: u32,
        pub flags: u32,
        pub name: [u8; 32],
        pub count_values: u32,
        pub count_enum_blobs: u32,
    }

    struct Fd(libc::c_int);

    impl Drop for Fd {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.0);
            }
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct DrmVrrStatus {
        pub capable: bool,
        pub enabled: bool,
    }

    fn prop_name(raw: &[u8; 32]) -> &str {
        let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        std::str::from_utf8(&raw[..len]).unwrap_or("")
    }

    fn obj_properties(fd: libc::c_int, obj_id: u32, obj_type: u32) -> Option<(Vec<u32>, Vec<u64>)> {
        let mut req = DrmModeObjGetProperties {
            obj_id,
            obj_type,
            ..Default::default()
        };
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut req) } != 0 {
            return None;
        }
        let count = (req.count_props as usize).min(256);
        if count == 0 {
            return Some((Vec::new(), Vec::new()));
        }
        let mut ids = vec![0u32; count];
        let mut vals = vec![0u64; count];
        req.props_ptr = ids.as_mut_ptr() as u64;
        req.prop_values_ptr = vals.as_mut_ptr() as u64;
        req.count_props = count as u32;
        if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut req) } != 0 {
            return None;
        }
        let got = (req.count_props as usize).min(count);
        ids.truncate(got);
        vals.truncate(got);
        Some((ids, vals))
    }

    fn find_prop_value(fd: libc::c_int, ids: &[u32], vals: &[u64], wanted: &str) -> Option<u64> {
        for (&prop_id, &val) in ids.iter().zip(vals) {
            let mut prop = DrmModeGetProperty {
                prop_id,
                ..Default::default()
            };
            if unsafe { libc::ioctl(fd, DRM_IOCTL_MODE_GETPROPERTY, &mut prop) } != 0 {
                continue;
            }
            if prop_name(&prop.name) == wanted {
                return Some(val);
            }
        }
        None
    }

    /// Reads `vrr_capable` and active CRTC `VRR_ENABLED` using `OBJ_GETPROPERTIES` + `GETPROPERTY`
    /// only (never calls `GETCONNECTOR`, avoiding DDC/EDID reprobes).
    pub fn read_monitor_vrr(sysfs_root: &Path, monitor: &str) -> DrmVrrStatus {
        let Some((dev_path, connector_id)) = super::drm_connector_for_name(sysfs_root, monitor)
        else {
            return DrmVrrStatus::default();
        };
        let Ok(c_path) = CString::new(dev_path.as_os_str().as_bytes()) else {
            return DrmVrrStatus::default();
        };
        let raw_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if raw_fd < 0 {
            return DrmVrrStatus::default();
        }
        let fd = Fd(raw_fd);
        let mut cap = DrmSetClientCap {
            capability: DRM_CLIENT_CAP_ATOMIC,
            value: 1,
        };
        let _ = unsafe { libc::ioctl(fd.0, DRM_IOCTL_SET_CLIENT_CAP, &mut cap) };
        let Some((conn_ids, conn_vals)) =
            obj_properties(fd.0, connector_id, DRM_MODE_OBJECT_CONNECTOR)
        else {
            return DrmVrrStatus::default();
        };
        let capable =
            find_prop_value(fd.0, &conn_ids, &conn_vals, "vrr_capable").is_some_and(|v| v != 0);
        let Some(crtc_id) = find_prop_value(fd.0, &conn_ids, &conn_vals, "CRTC_ID")
            .filter(|&id| id > 0 && id <= u32::MAX as u64)
            .map(|id| id as u32)
        else {
            return DrmVrrStatus {
                capable,
                enabled: false,
            };
        };
        let enabled = obj_properties(fd.0, crtc_id, DRM_MODE_OBJECT_CRTC)
            .and_then(|(ids, vals)| find_prop_value(fd.0, &ids, &vals, "VRR_ENABLED"))
            .is_some_and(|v| v != 0);
        DrmVrrStatus { capable, enabled }
    }
}

#[cfg(target_os = "linux")]
use drm_ioctl::read_monitor_vrr as drm_read_monitor_vrr;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_window_monitors_vrr_line() {
        let text = "Monitor DP-4 (ID 1):\n\t2560x1440@164.84700 at 2560x0\n\tvrr: true\n\n\
                    Monitor HDMI-A-4 (ID 0):\n\tvrr: false\n";
        assert_eq!(monitor_vrr(text, "DP-4"), Some(true));
        assert_eq!(monitor_vrr(text, "HDMI-A-4"), Some(false));
        assert_eq!(monitor_vrr(text, "DP-1"), None);
        // A name that only starts like another one is not it.
        assert_eq!(
            monitor_vrr("Monitor DP-40 (ID 2):\n\tvrr: true\n", "DP-4"),
            None
        );
    }

    #[test]
    fn reads_the_shown_workspace_and_the_players_workspace() {
        let monitors = "Monitor DP-3 (ID 2):\n\tvrr: true\n\tactive workspace: 2 (2)\n\n\
                        Monitor HDMI-A-4 (ID 0):\n\tactive workspace: 6 (6)\n";
        assert_eq!(monitor_workspace(monitors, "DP-3"), Some(2));
        assert_eq!(monitor_workspace(monitors, "HDMI-A-4"), Some(6));
        let clients = "Window 55aa -> chat:\n\tworkspace: 6 (6)\n\tclass: ostler\n\tpid: 10\n\n\
                       Window 55bb -> Ep 01 · rpv:\n\tworkspace: 2 (2)\n\tclass: rpv\n\tpid: 42\n\n\
                       Window 55cc -> other:\n\tworkspace: 3 (3)\n\tpid: 420\n";
        assert_eq!(client_workspace(clients, 42), Some(2));
        assert_eq!(client_workspace(clients, 10), Some(6));
        // A pid that only starts like another one is not it.
        assert_eq!(client_workspace(clients, 4), None);
    }

    #[test]
    fn reads_the_vrr_option() {
        assert_eq!(vrr_option("int: 2\nset: true\n"), Some(2));
        assert_eq!(vrr_option("int: 0\nset: false\n"), Some(0));
        assert_eq!(vrr_option("no such option"), None);
    }

    #[test]
    fn sway_ipc_framing_outputs_and_workspace_tree() {
        let hdr = encode_sway_ipc(SWAY_GET_OUTPUTS, b"");
        assert_eq!(&hdr[0..6], b"i3-ipc");
        assert_eq!(u32::from_le_bytes(hdr[6..10].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(hdr[10..14].try_into().unwrap()),
            SWAY_GET_OUTPUTS
        );

        let outputs = r#"[
            {"name":"DP-3","adaptive_sync_status":"enabled","current_workspace":"2"},
            {"name":"HDMI-A-4","adaptive_sync_status":"disabled","current_workspace":"6"}
        ]"#;
        assert!(sway_any_vrr_enabled(outputs));
        assert_eq!(
            sway_output_vrr(outputs, "DP-3"),
            Some((true, Some("2".into())))
        );
        assert_eq!(
            sway_output_vrr(outputs, "HDMI-A-4"),
            Some((false, Some("6".into())))
        );
        assert_eq!(sway_output_vrr(outputs, "DP-30"), None);

        let tree = r#"{"type":"root","nodes":[
            {"type":"workspace","name":"2","nodes":[
                {"type":"con","pid":42,"nodes":[],"floating_nodes":[]}
            ],"floating_nodes":[]},
            {"type":"workspace","name":"6","nodes":[],"floating_nodes":[
                {"type":"floating_con","pid":99,"nodes":[],"floating_nodes":[]}
            ]}
        ],"floating_nodes":[]}"#;
        assert!(sway_pid_on_workspace(tree, 42, "2"));
        assert!(!sway_pid_on_workspace(tree, 42, "6"));
        assert!(sway_pid_on_workspace(tree, 99, "6"));
    }

    #[test]
    fn kwin_vrr_policy_and_drm_expects() {
        let plasma6 = r#"[
            {"name":"outputs","data":[
                {"connectorName":"DP-3","vrrPolicy":"Automatic"},
                {"connectorName":"HDMI-A-4","vrrPolicy":"Never"},
                {"name":"DP-1","vrrPolicy":1}
            ]}
        ]"#;
        assert_eq!(
            kwin_vrr_policy(plasma6, "DP-3"),
            Some(KwinVrrPolicy::Automatic)
        );
        assert_eq!(
            kwin_vrr_policy(plasma6, "HDMI-A-4"),
            Some(KwinVrrPolicy::Never)
        );
        assert_eq!(
            kwin_vrr_policy(plasma6, "DP-1"),
            Some(KwinVrrPolicy::Always)
        );
        assert_eq!(kwin_vrr_policy(plasma6, "DP-30"), None);

        let obj_shape = r#"{"outputs":[{"connectorName":"DP-4","vrrPolicy":"Never"}]}"#;
        assert_eq!(
            kwin_vrr_policy(obj_shape, "DP-4"),
            Some(KwinVrrPolicy::Never)
        );

        assert!(drm_expects_vrr(true, None));
        assert!(drm_expects_vrr(true, Some(KwinVrrPolicy::Automatic)));
        assert!(drm_expects_vrr(true, Some(KwinVrrPolicy::Always)));
        assert!(!drm_expects_vrr(true, Some(KwinVrrPolicy::Never)));
        assert!(!drm_expects_vrr(false, Some(KwinVrrPolicy::Always)));
    }

    #[test]
    fn drm_connector_lookup_matches_exact_name_only() {
        let dir = std::env::temp_dir().join(format!("rpv-drm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c1_dp40 = dir.join("card1-DP-40");
        let c1_dp4 = dir.join("card1-DP-4");
        std::fs::create_dir_all(&c1_dp40).unwrap();
        std::fs::create_dir_all(&c1_dp4).unwrap();
        std::fs::write(c1_dp40.join("connector_id"), "800\n").unwrap();
        std::fs::write(c1_dp4.join("connector_id"), "783\n").unwrap();

        assert_eq!(
            drm_connector_for_name(&dir, "DP-4"),
            Some((PathBuf::from("/dev/dri/card1"), 783))
        );
        assert_eq!(
            drm_connector_for_name(&dir, "DP-40"),
            Some((PathBuf::from("/dev/dri/card1"), 800))
        );
        assert_eq!(drm_connector_for_name(&dir, "HEADLESS-1"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn drm_ioctl_struct_sizes_and_codes_match_kernel_abi() {
        assert_eq!(std::mem::size_of::<drm_ioctl::DrmSetClientCap>(), 16);
        assert_eq!(
            std::mem::size_of::<drm_ioctl::DrmModeObjGetProperties>(),
            32
        );
        assert_eq!(std::mem::size_of::<drm_ioctl::DrmModeGetProperty>(), 64);
        assert_eq!(drm_ioctl::DRM_IOCTL_SET_CLIENT_CAP, 0x4010_640d);
        assert_eq!(drm_ioctl::DRM_IOCTL_MODE_OBJ_GETPROPERTIES, 0xc020_64b9);
        assert_eq!(drm_ioctl::DRM_IOCTL_MODE_GETPROPERTY, 0xc040_64aa);
    }
}
