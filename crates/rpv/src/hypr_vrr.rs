//! Whether Hyprland runs the window's monitor in variable refresh. NVIDIA's driver never says so
//! through present timing (its refresh interval stays fixed), while Hyprland does: with
//! `misc:vrr = 2` it turns VRR on for a fullscreen window and off when it leaves.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Quick polls (50 ms) after the window lands on a monitor: two seconds.
const QUICK_POLLS: u32 = 40;

/// Polls Hyprland on its own thread; the present loop only reads a flag.
pub struct VrrWatch {
    on: Arc<AtomicBool>,
    /// `misc:vrr` is not 0: Hyprland turns VRR on for a fullscreen window (1 always, 2 for any
    /// fullscreen window, 3 for one marked game or video, as the player is).
    expects: Arc<AtomicBool>,
    /// The watcher has read the window's monitor since the window landed on it.
    read: Arc<AtomicBool>,
    monitor: Arc<Mutex<Option<String>>>,
    /// Wakes the watcher when the window lands on another monitor.
    wake: Arc<Condvar>,
}

impl VrrWatch {
    /// `None` outside Hyprland.
    pub fn start() -> Option<Self> {
        let socket = socket()?;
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
                let option = query(&socket, b"getoption misc:vrr");
                wanted_vrr.store(
                    option
                        .as_deref()
                        .and_then(vrr_option)
                        .is_some_and(|v| v != 0),
                    Ordering::Relaxed,
                );
                drop(wanted_vrr);
                let (mut seen, mut quick) = (None, 0u32);
                loop {
                    let wanted = name.lock().ok().and_then(|n| n.clone());
                    if wanted != seen {
                        (seen, quick) = (wanted.clone(), QUICK_POLLS);
                    }
                    // VRR counts only while the player's window is on the monitor's shown
                    // workspace: then it is the fullscreen window Hyprland turned VRR on for.
                    let vrr = wanted.as_deref().is_some_and(|m| {
                        query(&socket, b"monitors").is_some_and(|text| {
                            monitor_vrr(&text, m) == Some(true)
                                && query(&socket, b"clients").is_some_and(|clients| {
                                    let ours = client_workspace(&clients, std::process::id());
                                    ours.is_some() && ours == monitor_workspace(&text, m)
                                })
                        })
                    });
                    let Ok(current) = name.lock() else { return };
                    // A reading counts only while the window is still on the monitor read.
                    if *current == wanted {
                        flag.store(vrr, Ordering::Relaxed);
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
    /// Hyprland turns VRR on for the fullscreen player (read once, at start).
    pub fn expects(&self) -> bool {
        self.expects.load(Ordering::Relaxed)
    }
}

fn socket() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    path.exists().then_some(path)
}

fn query(socket: &PathBuf, command: &[u8]) -> Option<String> {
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
}
