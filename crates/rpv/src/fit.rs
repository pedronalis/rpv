//! Automatic quality calibration by GPU, input and output size, refresh rate and HDR.
//! User preferences stay separate from measured interpolation and image ladder steps.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Playing time before each stretch is measured: the card wakes up (0.3-0.45 s), a new graph
/// settles.
const WARM: Duration = Duration::from_secs(1);
/// The stretch measured: about 120 refreshes at 60 Hz, short because the viewer waits for it.
const WINDOW: Duration = Duration::from_secs(2);
/// How long the screen shows the settings that fit before the video starts again.
const HOLD: Duration = Duration::from_millis(2400);
/// The busy share the settings fit under.
const LIMIT: f32 = 0.8;
/// A gap between refreshes this long (a minimised window, a stall) breaks the stretch.
const GAP: Duration = Duration::from_millis(250);
/// The image ladder's Basic step: the fit never goes under it.
const IMAGE_FLOOR: usize = 1;
/// The interpolation choice Camera: from it up, in-between pictures are built every `stride`
/// refreshes, so a card that cannot keep up builds them too seldom rather than late.
const STRIDED: usize = 2;
/// The longest the fit waits in all for engines being built before it measures anyway. A first run
/// compiles everything cold: the motion engine alone took 22 s on a loaded i9 (14/12), longer
/// on a laptop, and stepping it down mid-build stalls the window until the build ends.
const SETTLE: Duration = Duration::from_secs(60);
/// Stretches in a row with no reading (no timestamps, draws stopped inside the stretch) before
/// the fit gives up and keeps the choices.
const MISSES: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The interpolation choice to take, in `settings::INTERP` order.
    Interp(usize),
    /// The image ladder step to take.
    Image(usize),
    /// The settings fit the card.
    Done,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Warm(Instant),
    Measure(Instant),
}

#[derive(Default)]
pub struct Fit {
    /// The card being fitted, once checked against the marker.
    pub card: Option<String>,
    phase: Phase,
    last: Option<Instant>,
    /// Refreshes of the stretch, and those that built in-between pictures too seldom.
    refreshes: u32,
    thin: u32,
    /// Stretches in a row that gave no reading.
    misses: u32,
    /// The measuring screen was put up (see [`Screen`]): once, for the first video.
    pub screened: bool,
    /// The return position and its command generation while the audio intro is still playing.
    intro_start: Option<(u64, f64)>,
    /// Time spent waiting for engines being built, across the whole fit, and since when it waits.
    waited: Duration,
    wait_from: Option<Instant>,
}

impl Fit {
    pub fn for_profile(
        previous: Option<Self>,
        card: String,
        initial: bool,
        use_cache: bool,
    ) -> Option<Self> {
        if use_cache {
            return None;
        }
        Some(Self {
            card: Some(card),
            screened: previous.as_ref().map_or(!initial, |fit| fit.screened),
            intro_start: previous
                .filter(|fit| !fit.screened)
                .and_then(|fit| fit.intro_start),
            ..Self::default()
        })
    }
    /// Wait for the first picture of an audio intro when playback uses the original timing.
    pub fn screen_start(
        &mut self,
        seeking: Option<f64>,
        clock: f64,
        intro_picture: Option<(u64, f64)>,
        audio_delay_ms: i32,
    ) -> Option<f64> {
        let Some((generation, picture)) =
            intro_picture.filter(|_| seeking.is_none() && audio_delay_ms == 0)
        else {
            self.intro_start = None;
            return Some(seeking.unwrap_or(clock));
        };
        // Selection runs ahead of the audible clock; keep the first picture even if a later
        // present has already selected the next one by the time the audio catches up.
        let start = self
            .intro_start
            .filter(|(owner, _)| *owner == generation)
            .map_or(clock.max(picture), |(_, start)| start);
        // Allow one 24 fps picture of clock skew before returning to the heard position.
        const MAX_INTRO_REWIND: f64 = 1.0 / 24.0;
        let start = if clock - start > MAX_INTRO_REWIND {
            clock
        } else {
            start
        };
        self.intro_start = Some((generation, start));
        (clock >= start).then_some(start)
    }
    pub fn media_closed(&mut self) {
        self.intro_start = None;
    }
    /// Whether to wait, `settling` saying an engine for the choices on is still being built: its
    /// load is not theirs, and a step now would wait for the build and hold up the window.
    /// The wait counts only while `settling`, so a paused video adds nothing to it.
    pub fn waits(&mut self, now: Instant, settling: bool) -> bool {
        if let Some(from) = self.wait_from.take() {
            self.waited += now.duration_since(from);
        }
        if !settling || self.waited >= SETTLE {
            return false;
        }
        self.wait_from = Some(now);
        true
    }
    /// One refresh. `playing`: a video plays at normal speed, not held; `thin`: in-between
    /// pictures come too seldom to add to the file's own; `interp` and `image`: the choices on
    /// now, `interp` 0 when no interpolation runs; `busy` reads the card's busy share and starts a
    /// new stretch. A stretch with a pause in it is dropped, and one with no reading is measured
    /// again. Returns the step to take and the reading behind it, for the log.
    pub fn observe(
        &mut self,
        playing: bool,
        now: Instant,
        thin: bool,
        interp: usize,
        image: usize,
        mut busy: impl FnMut() -> Option<f32>,
    ) -> Option<(Step, String)> {
        let gap = self.last.is_some_and(|l| now.duration_since(l) > GAP);
        self.last = Some(now);
        if !playing || gap {
            self.phase = Phase::Idle;
            return None;
        }
        match self.phase {
            Phase::Idle => {
                eprintln!("rpv: fit: warming up");
                self.phase = Phase::Warm(now + WARM)
            }
            Phase::Warm(until) if now >= until => {
                busy();
                self.phase = Phase::Measure(now + WINDOW);
                (self.refreshes, self.thin) = (0, 0);
            }
            Phase::Warm(_) => {}
            Phase::Measure(until) => {
                self.refreshes += 1;
                self.thin += u32::from(thin);
                if now < until {
                    return None;
                }
                self.phase = Phase::Idle;
                let share = busy();
                self.misses = if share.is_some() { 0 } else { self.misses + 1 };
                if share.is_none() && self.misses < MISSES {
                    eprintln!("rpv: fit: no reading, measuring again");
                    return None;
                }
                let over = share.is_some_and(|b| b > LIMIT);
                let thin = interp >= STRIDED && self.thin * 2 > self.refreshes;
                let reading = format!(
                    "busy {}{}",
                    share.map_or("?".into(), |b| format!("{b:.2}")),
                    if thin { " thin" } else { "" }
                );
                let step = if interp > 0 && (over || thin) {
                    Step::Interp(interp - 1)
                } else if over && image > IMAGE_FLOOR {
                    Step::Image(image - 1)
                } else {
                    Step::Done
                };
                return Some((step, reading));
            }
        }
        None
    }
}

/// The screen the first video plays under while the card is measured: the video runs muted
/// from where it opened, and starts again there once the settings fit.
pub struct Screen {
    pub since: Instant,
    /// Where the video opened, in seconds: it starts again from there.
    pub start: f64,
    /// Whether the sound was muted before the screen muted it.
    pub muted: bool,
    /// When the settings fit.
    pub settled: Option<Instant>,
    /// The load drawn on the screen, one sample per [`TICK`].
    trace: Vec<f32>,
    /// The choices given up: the sample they fell at, their setting and the choice.
    drops: Vec<(usize, crate::settings::Key, usize)>,
    /// The last busy share read, and the tick the next is read at.
    target: Option<f32>,
    read_at: usize,
}

/// Seconds between two samples of the screen's line: the screen is drawn again at this pace.
pub const TICK: Duration = Duration::from_nanos(1_000_000_000 / 30);
/// Ticks between two reads of the card for the line: about a quarter second, several pictures.
const READ_TICKS: usize = 8;

impl Screen {
    pub fn new(now: Instant, start: f64, muted: bool) -> Self {
        Self {
            since: now,
            start,
            muted,
            settled: None,
            trace: Vec::new(),
            drops: Vec::new(),
            target: None,
            read_at: 0,
        }
    }
    /// The line moves on once a [`TICK`] is due, eased toward the card's busy share that `load`
    /// reads every [`READ_TICKS`] (a tick alone may hold no new picture); with no reading the
    /// line holds.
    pub fn sample(&mut self, now: Instant, load: impl FnOnce() -> Option<f32>) {
        let due =
            (now.saturating_duration_since(self.since).as_secs_f64() / TICK.as_secs_f64()) as usize;
        if self.trace.len() > due {
            return;
        }
        if due >= self.read_at {
            self.read_at = due + READ_TICKS;
            self.target = load().or(self.target);
        }
        // No reading yet: the line starts level at the first one, not climbing from zero.
        let Some(target) = self.target else {
            return;
        };
        let last = self.trace.last().copied().unwrap_or(target);
        // A step down lands at once; the jitter between steps is eased.
        let next = if (target - last).abs() > 0.15 {
            target
        } else {
            last + (target - last) * 0.25
        };
        while self.trace.len() <= due {
            self.trace.push(next);
        }
    }
    /// `key` gave up its choice `from` at this point of the line.
    pub fn dropped(&mut self, key: crate::settings::Key, from: usize) {
        self.drops
            .push((self.trace.len().saturating_sub(1), key, from));
    }
    /// What the screen draws at `now`, with `settled` the movement and image on once it fits.
    pub fn view(&self, now: Instant, settled: (usize, usize)) -> crate::ui::FitView {
        let tick = TICK.as_secs_f32();
        crate::ui::FitView {
            t: self.trace.len().saturating_sub(1) as f32 * tick,
            tick,
            trace: self.trace.clone(),
            drops: self.drops.clone(),
            settled: self.settled.map(|_| settled),
            // In whole ticks, so the screen is drawn again no faster than its line moves.
            hold: self.settled.map_or(0.0, |at| {
                let steps = (HOLD.as_secs_f32() / tick).round();
                let held = now.saturating_duration_since(at).as_secs_f32() / tick;
                held.floor().min(steps) / steps
            }),
        }
    }
    /// Whether the settings that fit were shown long enough for the video to start.
    pub fn over(&self, now: Instant) -> bool {
        self.return_due_in(now).is_some_and(|left| left.is_zero())
    }
    /// How much of the settled screen remains, once the fit is done.
    pub fn return_due_in(&self, now: Instant) -> Option<Duration> {
        self.settled
            .map(|at| (at + HOLD).saturating_duration_since(now))
    }
}

/// Whether a change of `key` is the viewer's own choice of picture or interpolation: the fit
/// stops and keeps it.
pub fn chosen_by_hand(key: crate::settings::Key) -> bool {
    use crate::settings::Key;
    matches!(
        key,
        Key::Interp
            | Key::ImageQuality
            | Key::ImageDeband
            | Key::ImageClean
            | Key::ImageDering
            | Key::ImageDenoise
            | Key::ImageGrainGuard
            | Key::ImageEdgeUpscale
            | Key::ImageNeural
            | Key::ImageGrain
            | Key::ImageChromaGuided
    )
}

/// `RPV_TEST_FIT_SCALE=<n>`: multiplies the measured share, to fit a weak card on a strong one.
/// A strong card clocks down under a light load, so its share falls less than the load does.
pub fn test_scale() -> f32 {
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("RPV_TEST_FIT_SCALE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0)
    })
}

/// The marker beside `rpv.conf` (`settings`): the card the settings were fitted to.
fn marker(settings: &Path) -> PathBuf {
    settings.with_file_name("fitted-gpu")
}

/// Whether the settings at `settings` were fitted to `card` already.
pub fn fitted(settings: &Path, card: &str) -> bool {
    std::fs::read_to_string(marker(settings)).is_ok_and(|s| s.trim() == card)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Load {
    input: u8,
    output: u8,
    hz: u32,
    hdr: bool,
}
impl Load {
    pub fn new(input: [u32; 2], output: [u32; 2], period: u64, hdr: bool) -> Self {
        let class = |size: [u32; 2]| {
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            [409_920, 589_824, 921_600, 2_073_600, 3_686_400, 8_294_400]
                .partition_point(|&p| p < pixels) as u8
        };
        Self {
            input: class(input),
            output: class(output),
            hz: (1_000_000_000.0 / period.max(1) as f64).round() as u32,
            hdr,
        }
    }
    pub fn key(self, card: &str) -> String {
        format!(
            "{card}/{}/{}/{}/{}",
            self.input,
            self.output,
            self.hz,
            u8::from(self.hdr)
        )
    }
}

pub struct Profiles {
    pub baseline: [usize; 2],
    pub current: Option<String>,
    pub checked: Option<Instant>,
    pub overloads: u8,
    signature: String,
    rows: String,
}
impl Profiles {
    pub fn load(path: &Path, settings: &crate::settings::Settings) -> Self {
        use crate::settings::Key;
        Self {
            baseline: [
                settings.active(Key::Interp),
                settings.active(Key::ImageQuality),
            ],
            current: None,
            checked: None,
            overloads: 0,
            signature: picture_signature(path),
            rows: std::fs::read_to_string(marker(path)).unwrap_or_default(),
        }
    }
    pub fn choices(&self, key: &str) -> Option<[usize; 2]> {
        let line = self
            .rows
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(' '))?;
        let (i, q) = line.split_once(' ')?;
        let choices = [i.parse().ok()?, q.parse().ok()?];
        (choices[0] <= self.baseline[0] && choices[1] <= self.baseline[1]).then_some(choices)
    }
    pub fn record(&mut self, path: &Path, key: &str, steps: [usize; 2]) -> std::io::Result<()> {
        // A second window may have fitted another mode or saved a manual
        // preference since we started measuring. Merge under the settings lock.
        crate::settings::replace(&marker(path), |current| {
            if current.lines().next() == Some("manual") || self.signature != picture_signature(path)
            {
                self.rows = current.to_owned();
                return self.rows.clone();
            }
            let mut rows = format!("{}\n{key} {} {}\n", self.signature, steps[0], steps[1]);
            for line in current
                .lines()
                .filter(|l| l.contains('/') && l.split_whitespace().next() != Some(key))
                .take(63)
            {
                rows.push_str(line);
                rows.push('\n');
            }
            self.rows = rows.clone();
            rows
        })?;
        Ok(())
    }
}

// Earlier versions wrote automatic choices to the same file as manual ones.
// After the first migration, changing a picture key disables automatic fits.
fn picture_signature(settings: &Path) -> String {
    let text = std::fs::read_to_string(settings).unwrap_or_default();
    let select = |text: &str| {
        text.lines()
            .filter(|line| {
                crate::settings::setting(line).is_some_and(|(key, _)| chosen_by_hand(key))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let lines = select(&text);
    if lines.is_empty() || lines == select(include_str!("../../../packaging/rpv.conf")) {
        return "default".into();
    }
    format!("settings-{:02x?}", rpv_nn::sha256(lines.as_bytes()))
}

pub fn may_fit(settings: &Path) -> bool {
    let marker = std::fs::read_to_string(marker(settings)).unwrap_or_default();
    let signature = picture_signature(settings);
    match marker.lines().next() {
        None => signature == "default",
        Some("manual") => false,
        Some(line) if line.contains(':') && !line.contains('/') => true,
        Some(line) => line == signature,
    }
}

/// Marks a fit under way on `card`: the steps it saves are not the viewer's, so a run closed
/// before the end fits again rather than keeping them as chosen (see [`may_fit`]).
pub fn mark_started(settings: &Path, card: &str) -> std::io::Result<()> {
    if marker(settings).exists() {
        return Ok(());
    }
    mark(settings, &format!("{card} fitting"))
}

/// Marks the settings at `settings` fitted to `card`, replacing the file whole.
pub fn mark(settings: &Path, card: &str) -> std::io::Result<()> {
    crate::settings::replace(&marker(settings), |_| format!("{card}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAMERA: usize = 2;
    const REDRAWN: usize = 4;

    /// Warm-up and window, in milliseconds.
    const WHOLE: u64 = (WARM.as_millis() + WINDOW.as_millis()) as u64;

    /// Feeds refreshes every 10 ms for `ms` milliseconds; the first step it returns, if any.
    fn play(
        fit: &mut Fit,
        at: &mut Instant,
        ms: u64,
        thin: bool,
        (interp, image): (usize, usize),
        share: f32,
    ) -> Option<(Step, String)> {
        let end = *at + Duration::from_millis(ms);
        while *at < end {
            *at += Duration::from_millis(10);
            if let Some(step) = fit.observe(true, *at, thin, interp, image, || Some(share)) {
                return Some(step);
            }
        }
        None
    }

    /// A busy card walks interpolation down to off, then the image ladder down to Basic, one
    /// step per measured stretch, and stops there.
    #[test]
    fn steps_interpolation_first_then_the_image_and_never_under_basic() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        let mut on = (CAMERA, REDRAWN);
        let mut steps = vec![];
        for _ in 0..8 {
            let (step, reading) = play(&mut fit, &mut at, 2 * WHOLE, false, on, 0.95).unwrap();
            assert_eq!(reading, "busy 0.95");
            match step {
                Step::Interp(i) => on.0 = i,
                Step::Image(i) => on.1 = i,
                Step::Done => break,
            }
            steps.push(step);
        }
        assert_eq!(
            steps,
            [
                Step::Interp(1),
                Step::Interp(0),
                Step::Image(3),
                Step::Image(2),
                Step::Image(1),
            ]
        );
        assert_eq!(on, (0, 1));
    }

    /// A card under the limit keeps everything; each stretch waits for the warm-up first.
    #[test]
    fn a_card_that_keeps_up_changes_nothing_after_warm_up_and_one_stretch() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        assert_eq!(
            play(
                &mut fit,
                &mut at,
                WHOLE - 100,
                false,
                (CAMERA, REDRAWN),
                0.5
            ),
            None
        );
        let (step, reading) = play(&mut fit, &mut at, 200, false, (CAMERA, REDRAWN), 0.5).unwrap();
        assert_eq!((step, reading.as_str()), (Step::Done, "busy 0.50"));
    }

    /// A pause inside the stretch drops it: no step until a whole stretch played after it.
    #[test]
    fn a_pause_drops_the_stretch_and_the_warm_up_starts_over() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        assert_eq!(
            play(
                &mut fit,
                &mut at,
                WHOLE - 500,
                false,
                (CAMERA, REDRAWN),
                0.95
            ),
            None
        );
        at += Duration::from_millis(10);
        assert_eq!(
            fit.observe(false, at, false, CAMERA, REDRAWN, || Some(0.95)),
            None
        );
        assert_eq!(
            play(
                &mut fit,
                &mut at,
                WHOLE - 100,
                false,
                (CAMERA, REDRAWN),
                0.95
            ),
            None
        );
        assert!(play(&mut fit, &mut at, 200, false, (CAMERA, REDRAWN), 0.95).is_some());
        // A minimised window (no refreshes) breaks it the same way.
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        assert_eq!(
            play(
                &mut fit,
                &mut at,
                WHOLE - 500,
                false,
                (CAMERA, REDRAWN),
                0.95
            ),
            None
        );
        at += Duration::from_secs(1);
        assert_eq!(
            play(
                &mut fit,
                &mut at,
                WHOLE - 100,
                false,
                (CAMERA, REDRAWN),
                0.95
            ),
            None
        );
    }

    /// In-between pictures built too seldom step Camera down even when the card looks idle;
    /// steady interpolation builds none, so it never counts there.
    #[test]
    fn camera_built_too_seldom_steps_down_but_steady_does_not() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        let (step, reading) =
            play(&mut fit, &mut at, 2 * WHOLE, true, (CAMERA, REDRAWN), 0.6).unwrap();
        assert_eq!(
            (step, reading.as_str()),
            (Step::Interp(1), "busy 0.60 thin")
        );
        let (step, _) = play(&mut fit, &mut at, 2 * WHOLE, true, (1, REDRAWN), 0.6).unwrap();
        assert_eq!(step, Step::Done);
    }

    /// Without timestamps nothing reads busy: the choices stay.
    #[test]
    fn no_reading_keeps_the_choices() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        let start = at;
        let mut step = None;
        while step.is_none() {
            at += Duration::from_millis(10);
            step = fit.observe(true, at, false, CAMERA, REDRAWN, || None);
        }
        let (step, reading) = step.unwrap();
        assert_eq!((step, reading.as_str()), (Step::Done, "busy ?"));
        // Three stretches, each warm-up and window long: one reading lost to a still shot does not end it.
        assert!(at.duration_since(start) >= 3 * (WARM + WINDOW));
    }

    /// The screen lets the video start a hold after the settings fit, never before.
    #[test]
    fn the_line_starts_level_and_a_step_down_lands_at_once() {
        let at = Instant::now();
        let mut screen = Screen::new(at, 0.0, false);
        let tick = |n: u32| at + TICK * n;
        let r = READ_TICKS as u32;
        screen.sample(tick(0), || None);
        assert!(screen.trace.is_empty());
        // Between reads the card is not read again.
        screen.sample(tick(r - 1), || unreachable!());
        screen.sample(tick(r), || Some(1.2));
        assert!(screen.trace.iter().all(|&l| l == 1.2));
        screen.sample(tick(2 * r), || Some(1.22));
        assert!((screen.trace[2 * r as usize] - 1.205).abs() < 1e-4);
        // Eased toward the reading on the ticks between.
        screen.sample(tick(2 * r + 1), || unreachable!());
        assert!(screen.trace[2 * r as usize + 1] > 1.205);
        screen.sample(tick(3 * r), || Some(0.5));
        assert_eq!(screen.trace[3 * r as usize], 0.5);
        // No reading: the line holds.
        screen.sample(tick(4 * r), || None);
        assert_eq!(screen.trace[4 * r as usize], 0.5);
    }

    #[test]
    fn the_fit_waits_for_an_engine_being_built_but_not_forever() {
        let at = Instant::now();
        let mut fit = Fit::default();
        assert!(!fit.waits(at, false));
        assert!(fit.waits(at, true));
        assert!(fit.waits(at + SETTLE / 2, true));
        // A build that ended and a new one: the budget is shared, not started again.
        assert!(!fit.waits(at + SETTLE / 2, false));
        assert!(fit.waits(at + SETTLE * 3, true));
        assert!(fit.waits(at + SETTLE * 3 + SETTLE / 4, true));
        assert!(!fit.waits(at + SETTLE * 3 + SETTLE / 2, true));
        assert!(!fit.waits(at + SETTLE * 5, true));
    }

    #[test]
    fn the_screen_holds_the_settled_choices_before_the_video_starts() {
        let at = Instant::now();
        let mut screen = Screen::new(at, 12.5, false);
        assert!(!screen.over(at + Duration::from_secs(30)));
        screen.settled = Some(at + Duration::from_secs(3));
        assert!(!screen.over(at + Duration::from_secs(3) + HOLD / 2));
        assert!(screen.over(at + Duration::from_secs(3) + HOLD));
    }

    #[test]
    fn the_viewers_picture_and_interpolation_choices_stop_the_fit() {
        use crate::settings::Key;
        for key in Key::ALL {
            let own = key == Key::Interp || key.name().starts_with("image-");
            assert_eq!(chosen_by_hand(key), own, "{}", key.name());
        }
    }

    #[test]
    fn profile_key_covers_card_size_refresh_and_hdr_in_both_orders() {
        let sizes = [
            [854, 480],
            [720, 576],
            [1280, 720],
            [1920, 1080],
            [3840, 2160],
        ];
        let mut keys = std::collections::BTreeSet::new();
        for card in ["10de:1", "10de:2"] {
            for period in [16_666_667, 6_060_606] {
                for hdr in [false, true] {
                    for size in sizes {
                        for output in [[2560, 1440], [3840, 2160]] {
                            assert!(keys.insert(Load::new(size, output, period, hdr).key(card)));
                        }
                    }
                    for size in sizes.into_iter().rev() {
                        assert!(
                            keys.contains(&Load::new(size, [2560, 1440], period, hdr).key(card))
                        );
                    }
                }
            }
        }
        assert_eq!(keys.len(), 80);
    }
    #[test]
    fn profiles_keep_light_and_heavy_playback_separate() {
        let dir = std::env::temp_dir().join(format!("rpv-fit-profiles-{}", std::process::id()));
        let path = dir.join("rpv.conf");
        let mut p = Profiles::load(&path, &crate::settings::Settings::default());
        p.baseline = [3, 4];
        let hd = Load::new([1280, 720], [2560, 1440], 16_666_667, false).key("10de:1");
        let uhd = Load::new([3840, 2160], [3840, 2160], 8_333_333, true).key("10de:1");
        let mut other = Profiles::load(&path, &crate::settings::Settings::default());
        other.record(&path, &hd, [3, 4]).unwrap();
        p.record(&path, &uhd, [1, 3]).unwrap();
        assert_eq!(p.choices(&hd), Some([3, 4]));
        assert_eq!(p.choices(&uhd), Some([1, 3]));
        assert!(may_fit(&path));
        let crlf = include_str!("../../../packaging/rpv.conf")
            .replace("\r\n", "\n")
            .replace('\n', "\r\n");
        std::fs::write(&path, crlf).unwrap();
        assert!(may_fit(&path));
        std::fs::write(&path, "interp=camera\n").unwrap();
        assert!(!may_fit(&path));
        p.record(&path, &hd, [1, 2]).unwrap();
        assert!(!may_fit(&path));
        mark(&path, "10de:2208").unwrap();
        assert!(may_fit(&path));
        let mut p = Profiles::load(&path, &crate::settings::Settings::default());
        p.record(&path, &hd, [2, 3]).unwrap();
        assert!(may_fit(&path));
        mark(&path, "manual").unwrap();
        p.record(&path, &uhd, [1, 2]).unwrap();
        assert_eq!(std::fs::read_to_string(marker(&path)).unwrap(), "manual\n");
        std::fs::write(&path, "interp=off\n").unwrap();
        assert!(!may_fit(&path));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn the_marker_names_the_card_and_a_new_card_is_not_fitted() {
        let dir = std::env::temp_dir().join(format!("rpv-fit-{}", std::process::id()));
        let conf = dir.join("rpv.conf");
        assert!(!fitted(&conf, "8086:8a52"));
        mark(&conf, "8086:8a52").unwrap();
        assert!(fitted(&conf, "8086:8a52"));
        assert!(!fitted(&conf, "10de:2208"));
        mark(&conf, "10de:2208").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("fitted-gpu")).unwrap(),
            "10de:2208\n"
        );
        assert!(!conf.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_saved_choice_from_before_the_fit_stays_but_a_fit_cut_short_resumes() {
        let dir = std::env::temp_dir().join(format!("rpv-fit-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("rpv.conf");
        assert!(may_fit(&conf));
        std::fs::write(&conf, "sub-size=large\n# interp=off\n").unwrap();
        assert!(may_fit(&conf));
        std::fs::write(&conf, "sub-size=large\ninterp=all\n").unwrap();
        assert!(!may_fit(&conf));
        // Any picture key the viewer saved counts, not only the ladder's own.
        std::fs::write(&conf, "image-neural=anime\n").unwrap();
        assert!(!may_fit(&conf));
        // The fit's own steps saved before it was cut short: it resumes on the next run.
        mark_started(&conf, "8086:8a52").unwrap();
        assert!(may_fit(&conf) && !fitted(&conf, "8086:8a52"));
        mark(&conf, "8086:8a52").unwrap();
        mark_started(&conf, "8086:8a52").unwrap();
        assert!(fitted(&conf, "8086:8a52"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fit_return_waits_for_the_audio_intro_and_restarts_on_its_first_picture() {
        let mut fit = Fit::default();
        let generation = 0;
        let first_picture = 2.591;

        assert_eq!(
            fit.screen_start(None, 2.539, Some((generation, first_picture)), 0),
            None,
            "the audio intro must keep playing after the first picture is queued"
        );
        assert_eq!(
            fit.screen_start(None, 2.590, Some((generation, 2.632)), 0),
            None
        );
        assert_eq!(
            fit.screen_start(None, 2.594, Some((generation, 2.632)), 0),
            Some(first_picture),
            "the return must land on the first picture"
        );
    }

    #[test]
    fn fit_return_tracks_the_new_position_after_seeks_and_file_changes() {
        let mut fit = Fit::default();
        assert_eq!(fit.screen_start(None, 0.0, None, 0), Some(0.0));
        assert_eq!(fit.screen_start(None, 2.54, Some((0, 2.59)), 0), None);
        assert_eq!(fit.screen_start(None, 0.95, Some((1, 1.0)), 0), None);
        assert_eq!(fit.screen_start(None, 1.01, Some((1, 1.04)), 0), Some(1.0));
        fit.media_closed();
        assert_eq!(fit.screen_start(None, 0.5, Some((1, 0.5)), 0), Some(0.5));
        assert_eq!(
            fit.screen_start(Some(12.5), 0.4, Some((1, 0.5)), 0),
            Some(12.5)
        );
        assert_eq!(fit.screen_start(None, 12.6, None, 0), Some(12.6));
    }

    #[test]
    fn fit_return_preserves_the_clock_when_manual_audio_delay_is_set() {
        for delay in [-500, -1, 1, 500] {
            let mut fit = Fit::default();
            assert_eq!(fit.screen_start(None, 2.539, Some((0, 2.591)), 0), None);
            assert_eq!(
                fit.screen_start(None, 2.545, Some((0, 2.632)), delay),
                Some(2.545)
            );
        }
    }

    #[test]
    fn fit_return_keeps_the_pending_screen_during_an_uncached_profile_change() {
        let mut fit = Fit::for_profile(None, "initial".into(), true, false).unwrap();
        assert_eq!(fit.screen_start(None, 2.539, Some((0, 2.591)), 0), None);
        let mut fit = Fit::for_profile(Some(fit), "new".into(), false, false).unwrap();
        assert_eq!(fit.card.as_deref(), Some("new"));
        assert!(!fit.screened, "calibration has yet to show its screen");
        assert_eq!(
            fit.screen_start(None, 2.594, Some((0, 2.632)), 0),
            Some(2.591)
        );
        fit.screened = true;
        assert!(
            Fit::for_profile(Some(fit), "another".into(), false, false)
                .unwrap()
                .screened
        );

        let mut waiting = Fit::for_profile(None, "initial".into(), true, false).unwrap();
        assert_eq!(waiting.screen_start(None, 2.539, Some((0, 2.591)), 0), None);
        assert!(Fit::for_profile(Some(waiting), "cached".into(), false, true).is_none());
    }

    #[test]
    fn fit_return_uses_the_current_clock_when_redraws_stop_through_the_intro() {
        let mut fit = Fit::default();
        assert_eq!(fit.screen_start(None, 2.539, Some((0, 2.591)), 0), None);
        assert_eq!(
            fit.screen_start(None, 12.0, Some((0, 12.032)), 0),
            Some(12.0)
        );
    }

    #[test]
    fn fit_return_uses_the_current_clock_after_a_redraw_gap_across_the_first_picture() {
        let mut fit = Fit::default();
        assert_eq!(fit.screen_start(None, 2.539, Some((0, 2.591)), 0), None);
        assert_eq!(
            fit.screen_start(None, 2.790, Some((0, 2.799)), 0),
            Some(2.790)
        );
    }
}
