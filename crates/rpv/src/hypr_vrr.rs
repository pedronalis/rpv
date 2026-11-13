//! Whether Hyprland runs the window's monitor in variable refresh. NVIDIA's driver never says so
//! through present timing (its refresh interval stays fixed), while Hyprland does: with
//! `misc:vrr = 2` it turns VRR on for a fullscreen window and off when it leaves.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc, Mutex,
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
    monitor: Arc<Mutex<Option<String>>>,
}

impl VrrWatch {
    /// `None` outside Hyprland.
    pub fn start() -> Option<Self> {
        let socket = socket()?;
        let on = Arc::new(AtomicBool::new(false));
        let monitor: Arc<Mutex<Option<String>>> = Arc::default();
        let expects = Arc::new(AtomicBool::new(false));
        let (flag, name, wanted_vrr) = (on.clone(), monitor.clone(), expects.clone());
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
                    let vrr = wanted.is_some_and(|m| {
                        query(&socket, b"monitors")
                            .is_some_and(|text| monitor_vrr(&text, &m) == Some(true))
                    });
                    flag.store(vrr, Ordering::Relaxed);
                    // Ends with the player: the watch is never dropped before exit.
                    if Arc::strong_count(&flag) == 1 {
                        return;
                    }
                    // Right after the window lands on a monitor, VRR is caught within 50 ms so
                    // the first presents already pace exactly.
                    quick = if vrr { 0 } else { quick.saturating_sub(1) };
                    std::thread::sleep(Duration::from_millis(if quick > 0 { 50 } else { 500 }));
                }
            })
            .ok()?;
        Some(Self {
            on,
            expects,
            monitor,
        })
    }
    /// The monitor the window is on (its connector name, as `DP-4`).
    pub fn follow(&self, monitor: Option<String>) {
        if let Ok(mut m) = self.monitor.lock()
            && *m != monitor
        {
            *m = monitor;
            self.on.store(false, Ordering::Relaxed);
        }
    }
    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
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

/// The `vrr:` line of `name`'s block in `hyprctl monitors` text.
fn monitor_vrr(text: &str, name: &str) -> Option<bool> {
    let header = format!("Monitor {name} ");
    let block = text.split("\nMonitor ").find_map(|b| {
        let b = b.strip_prefix("Monitor ").unwrap_or(b);
        format!("Monitor {b}").starts_with(&header).then_some(b)
    })?;
    block
        .lines()
        .find_map(|l| l.trim().strip_prefix("vrr: "))
        .map(|v| v.trim() == "true")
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
    fn reads_the_vrr_option() {
        assert_eq!(vrr_option("int: 2\nset: true\n"), Some(2));
        assert_eq!(vrr_option("int: 0\nset: false\n"), Some(0));
        assert_eq!(vrr_option("no such option"), None);
    }
}
