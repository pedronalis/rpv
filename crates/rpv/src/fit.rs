//! The first video on a card measures how busy the draws keep it and steps the settings down
//! until they fit: interpolation first, then the image ladder (the picture wins over in-between
//! pictures), never under Basic. The result is written like a choice in the panel, and a marker
//! beside `rpv.conf` names the card, so the next videos are not measured again.
//!
//! shortcut: fitted once, on the first video's size; a 4K file after a 1080p one can weigh more.
//! Measure per resolution if that shows up in use.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Playing time before each stretch is measured: the card wakes up, a new graph settles.
const WARM: Duration = Duration::from_secs(2);
/// The stretch measured.
const WINDOW: Duration = Duration::from_secs(3);
/// The busy share the settings fit under.
const LIMIT: f32 = 0.8;
/// A gap between refreshes this long (a minimised window, a stall) breaks the stretch.
const GAP: Duration = Duration::from_millis(250);
/// The image ladder's Basic step: the fit never goes under it.
const IMAGE_FLOOR: usize = 1;
/// The interpolation choice Camera: from it up, in-between pictures are built every `stride`
/// refreshes, so a card that cannot keep up builds them too seldom rather than late.
const STRIDED: usize = 2;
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
}

impl Fit {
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
            Phase::Idle => self.phase = Phase::Warm(now + WARM),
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

/// Whether the first video may fit the settings at `settings`. With no marker yet (a first run,
/// or an update from before the fit), a picture or interpolation choice already saved there is
/// the viewer's own and stays. Once a marker exists, its card decides (see [`fitted`]).
pub fn may_fit(settings: &Path) -> bool {
    use crate::settings::{Key, setting};
    marker(settings).exists()
        || !std::fs::read_to_string(settings).is_ok_and(|text| {
            text.lines().any(|line| {
                setting(line).is_some_and(|(key, _)| matches!(key, Key::Interp | Key::ImageQuality))
            })
        })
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
            let (step, reading) = play(&mut fit, &mut at, 6_000, false, on, 0.95).unwrap();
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
            play(&mut fit, &mut at, 4_900, false, (CAMERA, REDRAWN), 0.5),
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
            play(&mut fit, &mut at, 4_000, false, (CAMERA, REDRAWN), 0.95),
            None
        );
        at += Duration::from_millis(10);
        assert_eq!(
            fit.observe(false, at, false, CAMERA, REDRAWN, || Some(0.95)),
            None
        );
        assert_eq!(
            play(&mut fit, &mut at, 4_900, false, (CAMERA, REDRAWN), 0.95),
            None
        );
        assert!(play(&mut fit, &mut at, 200, false, (CAMERA, REDRAWN), 0.95).is_some());
        // A minimised window (no refreshes) breaks it the same way.
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        assert_eq!(
            play(&mut fit, &mut at, 4_000, false, (CAMERA, REDRAWN), 0.95),
            None
        );
        at += Duration::from_secs(1);
        assert_eq!(
            play(&mut fit, &mut at, 4_900, false, (CAMERA, REDRAWN), 0.95),
            None
        );
    }

    /// In-between pictures built too seldom step Camera down even when the card looks idle;
    /// steady interpolation builds none, so it never counts there.
    #[test]
    fn camera_built_too_seldom_steps_down_but_steady_does_not() {
        let (mut fit, mut at) = (Fit::default(), Instant::now());
        let (step, reading) = play(&mut fit, &mut at, 6_000, true, (CAMERA, REDRAWN), 0.6).unwrap();
        assert_eq!(
            (step, reading.as_str()),
            (Step::Interp(1), "busy 0.60 thin")
        );
        let (step, _) = play(&mut fit, &mut at, 6_000, true, (1, REDRAWN), 0.6).unwrap();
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

    #[test]
    fn the_viewers_picture_and_interpolation_choices_stop_the_fit() {
        use crate::settings::Key;
        for key in Key::ALL {
            let own = key == Key::Interp || key.name().starts_with("image-");
            assert_eq!(chosen_by_hand(key), own, "{}", key.name());
        }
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
        // The fit's own steps saved before it was cut short: it resumes on the next run.
        mark_started(&conf, "8086:8a52").unwrap();
        assert!(may_fit(&conf) && !fitted(&conf, "8086:8a52"));
        mark(&conf, "8086:8a52").unwrap();
        mark_started(&conf, "8086:8a52").unwrap();
        assert!(fitted(&conf, "8086:8a52"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
