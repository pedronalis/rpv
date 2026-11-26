//! Exact pacing: each source frame is shown on several equally spaced presents, each one
//! asked of the driver for the monotonic instant the audio clock reaches it. Within a variable
//! refresh range this removes the 6/7 refresh cadence of a fixed-rate screen.

/// What the swapchain can do about presentation times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentCaps {
    /// Presents may carry an absolute target time.
    pub absolute: bool,
    /// Target and reported times are `CLOCK_MONOTONIC`, the player's clock.
    pub monotonic: bool,
    /// The presentation engine runs in variable refresh mode (`refreshInterval == UINT64_MAX`).
    pub vrr: bool,
    /// The shortest refresh period: the minimum under VRR, the period otherwise; 0 when unknown.
    pub min_refresh_ns: u64,
}

/// `pacing=` in `rpv.conf` (`auto`, `nearest`) and `--pacing` (also `exact`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Exact pacing when the screen runs VRR and the driver takes monotonic target times.
    #[default]
    Auto,
    /// Each refresh shows the frame nearest to it, as before exact pacing.
    Nearest,
    /// Target times even on a fixed refresh, for proofs.
    Exact,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Mode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Mode::Auto),
            "nearest" => Some(Mode::Nearest),
            "exact" => Some(Mode::Exact),
            _ => None,
        }
    }

    /// The shortest refresh period to pace against, when this mode paces exactly on `caps`.
    pub fn exact(self, caps: PresentCaps) -> Option<u64> {
        let usable = caps.absolute && caps.monotonic && caps.min_refresh_ns > 0;
        match self {
            Mode::Nearest => None,
            Mode::Auto => (usable && caps.vrr).then_some(caps.min_refresh_ns),
            Mode::Exact => usable.then_some(caps.min_refresh_ns),
        }
    }
}

/// Longest spacing under VRR: past it a late present nears the panel's lowest rate (48 Hz,
/// 20.8 ms), where the panel rescans on its own and the present waits a whole scanout more.
const MAX_SPACING_NS: u64 = 16_900_000;
/// Least slack over the shortest refresh when a frame takes one more present to stay under
/// [`MAX_SPACING_NS`].
const VRR_SLACK_NS: u64 = 3_000_000;

/// How many presents show one source frame lasting `step_ns`. On a fixed refresh, the most
/// that stay `min_refresh_ns` apart. Under VRR, the most that stay two scanouts apart: an
/// extra compositor scanout (a panel ticking under the fullscreen window) then delays a present
/// by its slack instead of a whole refresh, and Hyprland's commit timing, which releases at once
/// a commit due within one refresh of the last flip, no longer moves every other present early.
pub fn slots(step_ns: u64, min_refresh_ns: u64, vrr: bool) -> u32 {
    if min_refresh_ns == 0 {
        return 1;
    }
    if !vrr {
        return (step_ns / min_refresh_ns).clamp(1, u32::MAX as u64) as u32;
    }
    let n = (step_ns / (2 * min_refresh_ns)).max(1);
    let n = if step_ns / n > MAX_SPACING_NS && step_ns / (n + 1) >= min_refresh_ns + VRR_SLACK_NS {
        n + 1
    } else {
        n
    };
    n.min(u32::MAX as u64) as u32
}

/// Whether the panel really left its fixed grid. Hyprland turns VRR on a few hundred ms before
/// the panel follows (on the M32Q ~25 presents of a 3-per-frame run still landed on the 165 Hz
/// grid): three consecutive presents spaced over 0.5 ms off the grid say it did. It stays so until
/// [`VrrSeen::reset`].
#[derive(Debug, Default)]
pub struct VrrSeen {
    last: Option<(u64, u64)>,
    off: u32,
    /// The driver's refresh period in the last report, when it gave one.
    refresh_ns: u64,
}

/// Whether two presents `delta_ns` apart are more than 0.5 ms off the `refresh_ns` grid.
fn off_grid(delta_ns: u64, refresh_ns: u64) -> bool {
    let d = delta_ns % refresh_ns;
    d.min(refresh_ns - d) > 500_000
}

impl VrrSeen {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    /// A present's report: its id, when it was shown and the driver's refresh period.
    pub fn observe(&mut self, seq: u64, actual_ns: u64, refresh_ns: u64) {
        if actual_ns == 0 {
            return;
        }
        if refresh_ns > 0 && refresh_ns != u64::MAX {
            self.refresh_ns = refresh_ns;
            if let Some((s, a)) = self.last
                && !self.live()
            {
                let off = seq == s + 1 && actual_ns > a && off_grid(actual_ns - a, refresh_ns);
                self.off = if off { self.off + 1 } else { 0 };
            }
        }
        self.last = Some((seq, actual_ns));
    }
    pub fn live(&self) -> bool {
        self.off >= 3
    }
    /// Whether presents `spacing_ns` apart can ever be seen off the grid. A spacing within
    /// 0.5 ms of a whole number of refreshes (13.903 ms against 2 × 6.944 ms at 144 Hz with
    /// 23.976 fps) lands on the same times on the fixed grid: there is nothing to wait for.
    /// Unknown until a report gives the refresh period.
    pub fn can_see(&self, spacing_ns: u64) -> bool {
        self.refresh_ns == 0 || off_grid(spacing_ns, self.refresh_ns)
    }
}

/// Longest the first picture waits for the panel to follow Hyprland's VRR.
const SETTLE_MAX: std::time::Duration = std::time::Duration::from_millis(500);
/// How long the first picture waits for the Hyprland watcher to see VRR turn on, counting from
/// the first picture: it reads the window's monitor at once and every 50 ms after, while
/// Hyprland turns VRR on for the new fullscreen window.
const FIRST_READING: std::time::Duration = std::time::Duration::from_millis(150);

/// Whether the first picture, drawn `waited` ago, still waits for the panel to leave its fixed
/// grid. `vrr`: VRR is on for the window's monitor (Hyprland's watcher or the driver says so).
/// Until it is, the wait lasts until the watcher has `read` that monitor and [`FIRST_READING`]
/// has passed: on a monitor where VRR never turns on, playing starts then instead of after
/// [`SETTLE_MAX`]. `spacing_ns`: the
/// spacing of the presents planned, when paced exactly; one the panel cannot show off the grid
/// (see [`VrrSeen::can_see`]) ends the wait.
pub fn vrr_settling(
    waited: std::time::Duration,
    read: bool,
    vrr: bool,
    seen: &VrrSeen,
    spacing_ns: Option<u64>,
) -> bool {
    let awaited = if vrr {
        !seen.live() && spacing_ns.is_none_or(|s| seen.can_see(s))
    } else {
        !read || waited < FIRST_READING
    };
    waited < SETTLE_MAX && awaited
}

/// The source frame on screen: its timestamp and the next frame's, when decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub pts_ns: i64,
    pub next_ns: Option<i64>,
}

/// One present: the media instant it shows and the monotonic time asked of the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub media_ns: i64,
    pub target_ns: u64,
    /// Presents per frame of the current source frame.
    pub slots: u32,
    /// Spacing of the presents of the current source frame.
    pub step_ns: u64,
}

/// Fastest correction of the present spacing toward the audio clock (0.05 %: 0.5 ms per second).
const MAX_RATE: f64 = 0.000_5;
/// The correction changes by at most this much from one present to the next, so the spacing
/// changes by at most 0.1 %.
const RATE_SLEW: f64 = 0.000_1;
/// Weight of each new error sample in the filtered error.
const ERROR_WEIGHT: f64 = 0.02;
/// The filtered error past which the targets jump back onto the audio clock.
const REANCHOR_NS: f64 = 20_000_000.0;
/// Source frame interval used until two frames have been seen.
const DEFAULT_STEP_NS: i64 = 41_708_333;

#[derive(Clone, Copy, Debug)]
struct Last {
    media_ns: i64,
    target_ns: u64,
    interval_ns: u64,
}

/// Turns the media instant of each present into a monotonic target. The audio clock stays the
/// master; the targets follow it through a slow correction of their spacing, and jump back
/// onto it after a seek, a pause, or an error over 20 ms.
#[derive(Debug, Default)]
pub struct PaceClock {
    last: Option<Last>,
    /// The next playing present must reanchor (after a reset or a pause).
    resume: bool,
    rate: f64,
    error_ns: f64,
    step_ns: i64,
    /// Recent steps between frames: their mean is the source's own step.
    steps: std::collections::VecDeque<i64>,
    /// The last frame seen: its timestamp and where it starts on the even grid.
    seen: Option<(i64, i64)>,
    reanchors: u64,
    late: u64,
    /// The screen runs variable refresh (see [`slots`]).
    pub vrr: bool,
}

impl PaceClock {
    /// Forget the grid after a seek or a file change: the next present reanchors.
    pub fn reset(&mut self) {
        self.resume = true;
        self.rate = 0.0;
        self.error_ns = 0.0;
        self.seen = None;
    }
    pub fn reanchors(&self) -> u64 {
        self.reanchors
    }
    /// Grid presents skipped because they could no longer be shown on time.
    pub fn late(&self) -> u64 {
        self.late
    }
    /// The target of the last present planned.
    pub fn last_target(&self) -> Option<u64> {
        self.last.map(|l| l.target_ns)
    }
    /// The media instant of the last present planned.
    pub fn last_media(&self) -> Option<i64> {
        self.last.map(|l| l.media_ns)
    }
    /// The spacing of the last present planned from the one before (paused or starting, the
    /// spacing the presents keep).
    pub fn last_spacing(&self) -> Option<u64> {
        self.last.map(|l| l.interval_ns)
    }

    /// Plans the next present. `audio_ns` is the audio clock read at `now_ns`; `earliest_ns`
    /// is the first time a new present could reach the screen; `frame` is the source frame
    /// on screen. Paused, the media instant stays at the audio clock and the presents keep
    /// their last spacing.
    pub fn next(
        &mut self,
        now_ns: u64,
        audio_ns: i64,
        earliest_ns: u64,
        frame: Option<Span>,
        min_refresh_ns: u64,
        paused: bool,
    ) -> Slot {
        let frame = frame.map(|f| self.even(f));
        if self.step_ns == 0 {
            self.step_ns = DEFAULT_STEP_NS;
        }
        let n = slots(self.step_ns as u64, min_refresh_ns, self.vrr);
        let step = self.step_ns as f64 / n as f64;
        let ideal = |media_ns: i64| (now_ns as i64 + (media_ns - audio_ns)).max(0) as u64;

        let (media_ns, mut target_ns) = match self.last {
            Some(l) if paused => {
                self.resume = true;
                (audio_ns, l.target_ns + l.interval_ns.max(min_refresh_ns))
            }
            Some(l) if !self.resume => {
                let media = match frame {
                    // Counted from the frame's own timestamp, so rounding never accumulates.
                    Some(f) if (f.pts_ns..f.pts_ns + self.step_ns).contains(&l.media_ns) => {
                        let k = ((l.media_ns - f.pts_ns) as f64 / step).round() + 1.0;
                        self.on_grid(f, k, step)
                    }
                    _ => l.media_ns + step.round() as i64,
                };
                let spacing = (media - l.media_ns) as f64 * (1.0 + self.rate);
                let target = l.target_ns + spacing.round().max(0.0) as u64;
                self.error_ns +=
                    ERROR_WEIGHT * ((ideal(media) as f64 - target as f64) - self.error_ns);
                if self.error_ns.abs() > REANCHOR_NS {
                    self.anchor(
                        now_ns,
                        audio_ns,
                        earliest_ns,
                        frame,
                        step,
                        Some(l),
                        min_refresh_ns,
                    )
                } else {
                    let wanted = (self.error_ns / 1e9).clamp(-MAX_RATE, MAX_RATE);
                    self.rate += (wanted - self.rate).clamp(-RATE_SLEW, RATE_SLEW);
                    (media, target)
                }
            }
            None if paused => {
                self.resume = true;
                (audio_ns, earliest_ns)
            }
            last => self.anchor(
                now_ns,
                audio_ns,
                earliest_ns,
                frame,
                step,
                last,
                min_refresh_ns,
            ),
        };
        let mut media_ns = media_ns;
        // A present that can no longer be on time skips its grid place rather than bunching up.
        if !paused {
            while target_ns < earliest_ns {
                media_ns += step.round() as i64;
                target_ns += (step * (1.0 + self.rate)).round() as u64;
                self.late += 1;
            }
        } else {
            let spacing = self
                .last
                .map_or(step as u64, |l| l.interval_ns.max(min_refresh_ns));
            while target_ns < earliest_ns {
                target_ns += spacing.max(1);
            }
        }
        // Paused, the spacing stays the last playing one: a stall never stretches it.
        let interval_ns = match self.last {
            Some(l) if paused => l.interval_ns,
            Some(l) => target_ns.saturating_sub(l.target_ns),
            None => step.round() as u64,
        };
        self.last = Some(Last {
            media_ns,
            target_ns,
            interval_ns,
        });
        Slot {
            media_ns,
            target_ns,
            slots: n,
            step_ns: step.round() as u64,
        }
    }

    /// Timestamps are rounded to the file's time base (41 and 42 ms at 23.976 in Matroska): the
    /// step is their recent mean, and each frame starts on that even grid, so the presents keep
    /// one spacing (6.951 ms) instead of alternating 7.00 and 6.83 ms. A step far from the mean
    /// (a variable-rate file) is taken as it is.
    fn even(&mut self, f: Span) -> Span {
        const KEEP: usize = 24;
        const QUANTUM_NS: i64 = 1_500_000;
        let measured = f
            .next_ns
            .map(|n| n - f.pts_ns)
            .filter(|d| (1_000_000..=1_000_000_000).contains(d));
        let mean = |steps: &std::collections::VecDeque<i64>| {
            (!steps.is_empty()).then(|| steps.iter().sum::<i64>() / steps.len() as i64)
        };
        let changed = self.seen.is_none_or(|(pts, _)| pts != f.pts_ns);
        if changed && let Some(d) = measured {
            if mean(&self.steps).is_some_and(|m| (d - m).abs() > 2 * QUANTUM_NS) {
                self.steps.clear();
            }
            self.steps.push_back(d);
            if self.steps.len() > KEEP {
                self.steps.pop_front();
            }
        }
        self.step_ns = match (measured, mean(&self.steps)) {
            (Some(d), Some(m)) if (d - m).abs() <= QUANTUM_NS => m,
            (Some(d), _) => d,
            (None, Some(m)) => m,
            (None, None) => self.step_ns,
        };
        let step = if self.step_ns > 0 {
            self.step_ns
        } else {
            DEFAULT_STEP_NS
        };
        let start = match self.seen {
            Some((pts, start)) if pts == f.pts_ns => start,
            Some((pts, start)) if f.pts_ns > pts => {
                let n = ((f.pts_ns - start) as f64 / step as f64).round();
                let even = start + (n * step as f64).round() as i64;
                if n >= 1.0 && (f.pts_ns - even).abs() <= QUANTUM_NS {
                    even
                } else {
                    f.pts_ns
                }
            }
            _ => f.pts_ns,
        };
        self.seen = Some((f.pts_ns, start));
        Span {
            pts_ns: start,
            next_ns: Some(start + step),
        }
    }

    /// Puts the next present on the audio clock, on the grid of the frame on screen.
    #[allow(clippy::too_many_arguments)]
    fn anchor(
        &mut self,
        now_ns: u64,
        audio_ns: i64,
        earliest_ns: u64,
        frame: Option<Span>,
        step: f64,
        last: Option<Last>,
        min_refresh_ns: u64,
    ) -> (i64, u64) {
        self.reanchors += 1;
        self.resume = false;
        self.rate = 0.0;
        self.error_ns = 0.0;
        // Never before the presents already queued.
        let start = earliest_ns.max(last.map_or(0, |l| l.target_ns + min_refresh_ns));
        let raw = audio_ns + start as i64 - now_ns as i64;
        let media = match frame {
            // The queued presents can put the start a few frames past the one on screen; the
            // grid is extended at the same spacing.
            Some(f) if raw > f.pts_ns && raw - f.pts_ns < 4 * self.step_ns => {
                let k = ((raw - f.pts_ns) as f64 / step).ceil();
                if raw < f.pts_ns + self.step_ns {
                    self.on_grid(f, k, step)
                } else {
                    f.pts_ns + (k * step).round() as i64
                }
            }
            _ => raw,
        };
        (media, (now_ns as i64 + (media - audio_ns)).max(0) as u64)
    }

    /// The `k`-th present of frame `f`; the last place snaps to the next frame's timestamp.
    fn on_grid(&self, f: Span, k: f64, step: f64) -> i64 {
        let boundary = f.pts_ns + self.step_ns;
        let media = f.pts_ns + (k * step).round() as i64;
        if media as f64 >= boundary as f64 - step / 2.0 {
            boundary
        } else {
            media
        }
    }
}

/// When a loop holding a still picture (one that presented nothing) draws next: `None` now, else
/// the instant to look again. A window event draws at once; with no still picture the loop draws
/// every refresh.
pub fn still_wait(
    still_until: Option<std::time::Instant>,
    woken: bool,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    still_until.filter(|&t| !woken && now < t)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_still_picture_waits_for_an_event_or_its_poll_and_a_moving_one_never_waits() {
        use super::still_wait;
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_millis(50);
        assert_eq!(still_wait(None, false, now), None);
        assert_eq!(still_wait(Some(later), false, now), Some(later));
        assert_eq!(still_wait(Some(later), true, now), None);
        assert_eq!(still_wait(Some(now), false, now), None);
        assert_eq!(still_wait(Some(later), false, later), None);
    }

    use super::*;

    #[test]
    fn vrr_is_seen_once_three_presents_leave_the_grid() {
        const R: u64 = 6_066_231;
        let mut seen = VrrSeen::default();
        let mut at = 1_000_000_000;
        // The M32Q's first presents of a 13.9 ms run: still 12.1 and 18.2 ms, on the grid.
        for (seq, d) in [
            (1, 0),
            (2, 2 * R),
            (3, 3 * R),
            (4, 2 * R),
            (5, 13_400_000),
            (6, 14_155_000),
        ] {
            at += d;
            seen.observe(seq, at, R);
        }
        assert!(!seen.live());
        // A missing report breaks the run.
        seen.observe(8, at + 27_800_000, R);
        assert!(!seen.live());
        for seq in 9..11 {
            seen.observe(seq, at + 27_800_000 + (seq - 8) * 13_900_000, R);
        }
        assert!(!seen.live());
        seen.observe(11, at + 27_800_000 + 3 * 13_900_000, R);
        assert!(seen.live());
        // It stays seen through a present that lands on the grid.
        seen.observe(12, at + 27_800_000 + 3 * 13_900_000 + 2 * R, R);
        assert!(seen.live());
        seen.reset();
        assert!(!seen.live());
    }

    #[test]
    fn the_first_picture_waits_for_vrr_only_where_it_turns_on() {
        use std::time::Duration;
        let ms = Duration::from_millis;
        let mut seen = VrrSeen::default();
        // A monitor where VRR never turns on (HDMI-A-4): only the first reading is awaited.
        assert!(vrr_settling(ms(0), true, false, &seen, None));
        assert!(vrr_settling(ms(149), true, false, &seen, None));
        assert!(!vrr_settling(ms(150), true, false, &seen, None));
        assert!(!vrr_settling(ms(400), true, false, &seen, None));
        // VRR on (DP-4): the wait lasts until the panel leaves the grid, at most 500 ms.
        assert!(vrr_settling(ms(149), true, true, &seen, None));
        assert!(vrr_settling(ms(499), true, true, &seen, None));
        assert!(!vrr_settling(ms(500), true, true, &seen, None));
        const R: u64 = 6_066_231;
        for seq in 0..4 {
            seen.observe(seq, 1_000_000_000 + seq * 13_902_778, R);
        }
        assert!(seen.live());
        assert!(!vrr_settling(ms(300), true, true, &seen, None));
        // VRR turning off again ends the wait past the first reading.
        seen.reset();
        assert!(!vrr_settling(ms(300), true, false, &seen, None));
        // Until the watcher has read the window's monitor (just after the player starts or the
        // window moves), the wait goes on, at most 500 ms.
        assert!(vrr_settling(ms(149), false, false, &seen, None));
        assert!(vrr_settling(ms(400), false, false, &seen, None));
        assert!(!vrr_settling(ms(500), false, false, &seen, None));
    }

    #[test]
    fn a_spacing_on_the_grid_has_nothing_to_wait_for() {
        let at = std::time::Duration::from_millis(100);
        const STEP: u64 = 41_708_333;
        let spacing = |r: u64| STEP / u64::from(slots(STEP, r, true));
        // 144 Hz (exact and the XG32V) and 240 Hz with 23.976 fps: 13.903 ms and 8.342 ms, within
        // 0.014 ms of two refreshes.
        for r in [6_944_444, XG32V, 4_166_667] {
            let s = spacing(r);
            let mut seen = VrrSeen::default();
            // Before a report gives the refresh period, the wait goes on.
            assert!(vrr_settling(at, true, true, &seen, Some(s)));
            // Under VRR the presents land exactly `s` apart and are never seen off the grid.
            for seq in 0..40 {
                seen.observe(seq, 1_000_000_000 + seq * s, r);
            }
            assert!(!seen.live(), "{r}");
            assert!(!seen.can_see(s), "{r}");
            assert!(!vrr_settling(at, true, true, &seen, Some(s)), "{r}");
        }
        // The M32Q's 13.903 ms is 1.77 ms off its 6.066 ms grid: the wait lasts until it is seen.
        let s = spacing(M32Q);
        let mut seen = VrrSeen::default();
        seen.observe(0, 1_000_000_000, M32Q);
        assert!(seen.can_see(s));
        assert!(vrr_settling(at, true, true, &seen, Some(s)));
        for seq in 1..4 {
            seen.observe(seq, 1_000_000_000 + seq * s, M32Q);
        }
        assert!(!vrr_settling(at, true, true, &seen, Some(s)));
    }

    const M32Q: u64 = 6_066_232;
    const XG32V: u64 = 6_945_796;

    fn ns(fps: f64) -> u64 {
        (1e9 / fps).round() as u64
    }

    #[test]
    fn slots_match_the_table() {
        let fps = |n: f64, d: f64| ((1e9 * d / n).round()) as u64;
        // Fixed refresh: the most presents a refresh apart.
        let fixed = [
            (fps(24000.0, 1001.0), 6, 6),
            (ns(25.0), 6, 5),
            (fps(30000.0, 1001.0), 5, 4),
            (ns(50.0), 3, 2),
            (fps(60000.0, 1001.0), 2, 2),
            (55_000_000, 9, 7),
        ];
        for (step, m32q, xg32v) in fixed {
            assert_eq!(slots(step, M32Q, false), m32q, "{step} M32Q");
            assert_eq!(slots(step, XG32V, false), xg32v, "{step} XG32V");
        }
        // VRR: two scanouts apart, never spaced past 16.9 ms when one more present fits.
        let vrr = [
            (fps(24000.0, 1001.0), 3, 3),
            (ns(24.0), 3, 3),
            (ns(25.0), 3, 3),
            (fps(30000.0, 1001.0), 2, 2),
            (ns(50.0), 2, 2),
            (fps(60000.0, 1001.0), 1, 1),
            (ns(120.0), 1, 1),
            (55_000_000, 4, 4),
            (22_000_000, 2, 2),
        ];
        for (step, m32q, xg32v) in vrr {
            assert_eq!(slots(step, M32Q, true), m32q, "{step} M32Q VRR");
            assert_eq!(slots(step, XG32V, true), xg32v, "{step} XG32V VRR");
            for (min, n) in [(M32Q, m32q), (XG32V, xg32v)] {
                let spacing = step / n as u64;
                assert!(spacing <= MAX_SPACING_NS || step < 2 * min, "{step} {min}");
                assert!(n == 1 || spacing >= min + VRR_SLACK_NS, "{step} {min}");
            }
        }
        let hz = |step: u64, min| slots(step, min, true) as f64 * 1e9 / step as f64;
        assert!((hz(fps(24000.0, 1001.0), M32Q) - 71.928).abs() < 0.01);
        assert!((hz(ns(50.0), XG32V) - 100.0).abs() < 0.01);
        assert_eq!(slots(1_000, 0, true), 1);
        assert_eq!(slots(1_000, 2_000, false), 1);
    }

    #[test]
    fn auto_paces_only_on_vrr_with_monotonic_absolute_times() {
        let caps = PresentCaps {
            absolute: true,
            monotonic: true,
            vrr: true,
            min_refresh_ns: M32Q,
        };
        assert_eq!(Mode::Auto.exact(caps), Some(M32Q));
        assert_eq!(Mode::Nearest.exact(caps), None);
        let fixed = PresentCaps { vrr: false, ..caps };
        assert_eq!(Mode::Auto.exact(fixed), None);
        assert_eq!(Mode::Exact.exact(fixed), Some(M32Q));
        for broken in [
            PresentCaps {
                absolute: false,
                ..caps
            },
            PresentCaps {
                monotonic: false,
                ..caps
            },
            PresentCaps {
                min_refresh_ns: 0,
                ..caps
            },
        ] {
            assert_eq!(Mode::Auto.exact(broken), None);
            assert_eq!(Mode::Exact.exact(broken), None);
        }
        assert_eq!(Mode::parse(" Nearest"), Some(Mode::Nearest));
        assert_eq!(Mode::parse("vrr"), None);
    }

    /// A player driving the clock: source frames `step` apart, the audio clock running with
    /// the monotonic clock plus `noise(i)`, presents queued `lead` ahead of the screen.
    struct Run {
        pace: PaceClock,
        now: u64,
        audio_offset: i64,
        step: i64,
        shown: Vec<(i64, i64, u64)>,
    }

    impl Run {
        fn new(step: i64) -> Run {
            Run {
                pace: PaceClock::default(),
                now: 1_000_000_000_000,
                audio_offset: 5_000_000_000 - 1_000_000_000_000,
                step,
                shown: Vec::new(),
            }
        }
        fn frame_at(&self, media: i64) -> Span {
            let pts = media.div_euclid(self.step) * self.step;
            Span {
                pts_ns: pts,
                next_ns: Some(pts + self.step),
            }
        }
        /// One present; returns the slot. The frame on screen is the one of the last slot.
        fn present(&mut self, noise: i64, paused: bool, min: u64) -> Slot {
            let media = match self.pace.last {
                Some(l) if !self.pace.resume => l.media_ns,
                _ => self.audio(),
            };
            let frame = self.frame_at(media);
            let audio = self.audio() + noise;
            let slot = self.pace.next(
                self.now,
                audio,
                self.now + 2_000_000,
                Some(frame),
                min,
                paused,
            );
            let pts = self.frame_at(slot.media_ns).pts_ns;
            self.shown.push((pts, slot.media_ns, slot.target_ns));
            // The loop blocks until the present two places back has been shown.
            if self.shown.len() >= 3 {
                self.now = self.now.max(self.shown[self.shown.len() - 3].2);
            }
            slot
        }
        fn audio(&self) -> i64 {
            self.now as i64 + self.audio_offset
        }
    }

    #[test]
    fn millisecond_timestamps_keep_one_spacing_and_six_presents_per_frame() {
        // 23.976 in Matroska: true starts every 41.708 ms, written rounded to the millisecond.
        let pts = |k: i64| ((k as f64 * 1001.0 / 24.0).round() as i64) * 1_000_000;
        let span = |k: i64| Span {
            pts_ns: pts(k),
            next_ns: Some(pts(k + 1)),
        };
        let mut pace = PaceClock::default();
        let (mut now, offset) = (1_000_000_000_000u64, 5_000_000_000 - 1_000_000_000_000i64);
        let mut frame = (5_000_000_000f64 / (1001.0 / 24.0 * 1e6)).floor() as i64;
        let mut shown: Vec<(i64, u64)> = Vec::new();
        for _ in 0..1500 {
            let slot = pace.next(
                now,
                now as i64 + offset,
                now + 2_000_000,
                Some(span(frame)),
                M32Q,
                false,
            );
            // The player's choice: the newest frame whose timestamp is within half a spacing.
            while pts(frame + 1) <= slot.media_ns + slot.step_ns as i64 / 2 {
                frame += 1;
            }
            shown.push((frame, slot.target_ns));
            if shown.len() >= 3 {
                now = now.max(shown[shown.len() - 3].1);
            }
        }
        let inner = &shown[100..1400];
        let gaps: Vec<i64> = inner
            .windows(2)
            .map(|w| w[1].1 as i64 - w[0].1 as i64)
            .collect();
        let (lo, hi) = (gaps.iter().min().unwrap(), gaps.iter().max().unwrap());
        assert!(hi - lo <= 100_000, "spacing {lo}..{hi} ns");
        let mut runs = std::collections::BTreeMap::<i64, u32>::new();
        for (f, _) in inner {
            *runs.entry(*f).or_default() += 1;
        }
        let counts: Vec<u32> = runs.values().copied().collect();
        assert!(
            counts[1..counts.len() - 1].iter().all(|&c| c == 6),
            "presents per frame {:?}",
            counts
        );
    }

    fn noise(i: u64) -> i64 {
        // Deterministic ±1 ms jitter.
        let x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        (x % 2_000_001) as i64 - 1_000_000
    }

    #[test]
    fn spacing_is_even_within_each_frame_and_follows_the_audio_clock() {
        let step = (1e9_f64 * 1001.0 / 24000.0).round() as i64;
        let mut run = Run::new(step);
        for i in 0..3_000 {
            let slot = run.present(noise(i), false, M32Q);
            assert_eq!(slot.slots, 6);
        }
        let shown = &run.shown[60..];
        // Six presents per source frame.
        let mut runs = Vec::new();
        let mut count = 1;
        for w in shown.windows(2) {
            if w[1].0 == w[0].0 {
                count += 1;
            } else {
                runs.push(count);
                count = 1;
            }
        }
        assert!(runs[1..].iter().all(|&c| c == 6), "{runs:?}");
        // Even spacing: within a frame and from one present to the next.
        for w in shown.windows(3) {
            let a = w[1].2 - w[0].2;
            let b = w[2].2 - w[1].2;
            assert!(a.abs_diff(b) as f64 <= a as f64 * 0.001 + 2.0, "{a} {b}");
        }
        // Each target is where the true audio clock reaches the media instant.
        for &(_, media, target) in shown {
            let truth = media - run.audio_offset;
            assert!(
                (target as i64 - truth).abs() <= 2_000_000,
                "{}",
                target as i64 - truth
            );
        }
        assert_eq!(run.pace.reanchors(), 1);
        assert_eq!(run.pace.late(), 0);
    }

    #[test]
    fn a_real_55ms_interval_gets_nine_presents() {
        let mut pace = PaceClock::default();
        let frame = Span {
            pts_ns: 0,
            next_ns: Some(55_000_000),
        };
        let first = pace.next(1_000, 0, 1_000, Some(frame), M32Q, false);
        assert_eq!((first.slots, first.media_ns), (9, 0));
        let mut last = first;
        for i in 1..9 {
            last = pace.next(1_000, 0, 1_000, Some(frame), M32Q, false);
            assert_eq!(
                last.media_ns,
                (55_000_000.0 * i as f64 / 9.0).round() as i64
            );
        }
        let next = Span {
            pts_ns: 55_000_000,
            next_ns: Some(97_000_000),
        };
        let boundary = pace.next(1_000, 0, 1_000, Some(frame), M32Q, false);
        assert_eq!(boundary.media_ns, 55_000_000);
        assert!(boundary.target_ns > last.target_ns);
        let after = pace.next(1_000, 0, 1_000, Some(next), M32Q, false);
        assert_eq!((after.slots, after.media_ns), (6, 62_000_000));
    }

    #[test]
    fn seek_and_pause_reanchor_on_the_audio_clock() {
        let step = 40_000_000;
        let mut run = Run::new(step);
        for _ in 0..200 {
            run.present(0, false, XG32V);
        }
        // A seek: the audio jumps 10 s ahead and the clock forgets its grid.
        run.audio_offset += 10_000_000_000;
        run.pace.reset();
        let slot = run.present(0, false, XG32V);
        assert_eq!(run.pace.reanchors(), 2);
        assert_eq!((slot.media_ns - run.audio_offset) as u64, slot.target_ns);
        assert!(slot.target_ns >= run.now + 2_000_000);
        // On the frame's grid of 5 presents.
        assert_eq!((slot.media_ns % step) % (step / 5), 0);

        // Paused: the picture holds, presents keep their spacing.
        let n = run.shown.len();
        let spacing = run.shown[n - 1].2 - run.shown[n - 2].2;
        let held = run.audio();
        let mut prev = run.shown[n - 1].2;
        for _ in 0..20 {
            // The loop runs two presents ahead of the screen.
            run.now = prev - 2 * spacing;
            let frame = run.frame_at(held);
            let s = run
                .pace
                .next(run.now, held, run.now + 2_000_000, Some(frame), XG32V, true);
            assert_eq!(s.media_ns, held);
            assert_eq!(s.target_ns - prev, spacing);
            prev = s.target_ns;
        }
        // A stall while paused does not stretch the spacing.
        run.now = prev + 2_000_000_000;
        let frame = run.frame_at(held);
        let late = run
            .pace
            .next(run.now, held, run.now + 2_000_000, Some(frame), XG32V, true);
        let after = run
            .pace
            .next(run.now, held, run.now + 2_000_000, Some(frame), XG32V, true);
        assert_eq!(after.target_ns - late.target_ns, spacing);
        prev = after.target_ns;
        // Playing again: one reanchor after the queued presents, on the audio clock.
        run.now = prev - 2 * spacing;
        run.audio_offset = held - run.now as i64;
        let resumed = run.present(0, false, XG32V);
        assert_eq!(run.pace.reanchors(), 3);
        assert!(resumed.target_ns >= prev + XG32V);
        assert_eq!(
            (resumed.media_ns - run.audio_offset) as u64,
            resumed.target_ns
        );
    }

    #[test]
    fn a_late_present_skips_its_place_without_a_burst() {
        let step = 40_000_000;
        let mut run = Run::new(step);
        for _ in 0..100 {
            run.present(0, false, XG32V);
        }
        // The loop stalls for 50 ms.
        run.now += 50_000_000;
        let last = run.shown.last().unwrap().2;
        let slot = run.present(0, false, XG32V);
        assert!(slot.target_ns >= run.now + 2_000_000);
        assert!(slot.target_ns - last >= 8_000_000);
        assert!(run.pace.late() > 0);
        assert_eq!(run.pace.reanchors(), 1);
        let next = run.present(0, false, XG32V);
        assert_eq!(next.target_ns - slot.target_ns, 8_000_000);
    }

    #[test]
    fn an_error_over_20ms_reanchors() {
        let step = 40_000_000;
        let mut run = Run::new(step);
        for _ in 0..100 {
            run.present(0, false, XG32V);
        }
        run.audio_offset -= 200_000_000;
        for _ in 0..100 {
            run.present(0, false, XG32V);
        }
        assert_eq!(run.pace.reanchors(), 2);
        let &(_, media, target) = run.shown.last().unwrap();
        assert!((target as i64 - (media - run.audio_offset)).abs() <= 2_000_000);
    }
}
