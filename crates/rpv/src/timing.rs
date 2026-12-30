//! Per-frame presentation timing log (CSV) and its analysis.

use std::io::{self, BufRead, Write};

pub const HEADER: &str = "seq,source_pts_us,target_ns,actual_ns,refresh_ns,audio_clock_ns";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub seq: u64,
    pub source_pts_us: i64,
    pub target_ns: u64,
    pub actual_ns: u64,
    pub refresh_ns: u64,
    pub audio_clock_ns: i64,
    /// Set only in memory for live scanout timestamps (`VK_EXT_present_timing` monotonic,
    /// Wayland `wp_presentation` `CLOCK_MONOTONIC`, or DXGI per-output `GetFrameStatistics`).
    pub trusted_scanout: bool,
}

impl Row {
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        writeln!(
            w,
            "{},{},{},{},{},{}",
            self.seq,
            self.source_pts_us,
            self.target_ns,
            self.actual_ns,
            self.refresh_ns,
            self.audio_clock_ns
        )
    }

    pub fn parse(line: &str) -> Option<Row> {
        let mut f = line.trim().split(',');
        let row = Row {
            seq: f.next()?.parse().ok()?,
            source_pts_us: f.next()?.parse().ok()?,
            target_ns: f.next()?.parse().ok()?,
            actual_ns: f.next()?.parse().ok()?,
            refresh_ns: f.next()?.parse().ok()?,
            audio_clock_ns: f.next()?.parse().ok()?,
            trusted_scanout: false,
        };
        f.next().is_none().then_some(row)
    }
}

pub fn read(r: impl BufRead) -> io::Result<Vec<Row>> {
    let mut rows = Vec::new();
    for (i, line) in r.lines().enumerate() {
        let line = line?;
        if i == 0 && line.trim() == HEADER {
            continue;
        }
        let row = Row::parse(&line).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("linha {} inválida: {line}", i + 1),
            )
        })?;
        rows.push(row);
    }
    Ok(rows)
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub frames: usize,
    /// Refresh period used for the analysis (reported by the driver, else the median interval).
    pub refresh_ns: u64,
    /// Refresh cycles in which no new image reached the screen.
    pub missed: u64,
    /// Present ids that never got a timing report.
    pub unreported: u64,
    pub worst_interval_ns: u64,
}

pub fn analyze(rows: &[Row]) -> Report {
    let mut rows: Vec<Row> = rows.iter().copied().filter(|r| r.actual_ns > 0).collect();
    rows.sort_by_key(|r| r.seq);
    // Only consecutive present ids give a meaningful interval: a jump means presents whose report was
    // dropped (e.g. the swapchain was recreated), so what the screen showed in between is unknown.
    let intervals: Vec<u64> = rows
        .windows(2)
        .filter(|w| w[1].seq == w[0].seq + 1)
        .map(|w| w[1].actual_ns.saturating_sub(w[0].actual_ns))
        .collect();

    let refresh_ns = median(
        rows.iter()
            .map(|r| r.refresh_ns)
            .filter(|&r| r > 0 && r != u64::MAX),
    )
    .or_else(|| median(intervals.iter().copied()))
    .unwrap_or(0);

    let missed = if refresh_ns == 0 {
        0
    } else {
        // An interval of k refresh periods means k-1 cycles repeated the previous image.
        intervals
            .iter()
            .map(|&d| ((d + refresh_ns / 2) / refresh_ns).saturating_sub(1))
            .sum()
    };
    let unreported = rows.windows(2).map(|w| w[1].seq - w[0].seq - 1).sum();

    Report {
        frames: rows.len(),
        refresh_ns,
        missed,
        unreported,
        worst_interval_ns: intervals.iter().copied().max().unwrap_or(0),
    }
}

/// What `--exact` checks of a run paced on target times: each present on its target, and the
/// presents of each source frame evenly spaced.
#[derive(Debug, Default, PartialEq)]
pub struct ExactReport {
    /// Presents with a target and a reported time.
    pub presents: usize,
    /// |actual − target| at the 99th and 99.9th percentiles, and the largest.
    pub p99_error_ns: u64,
    pub p999_error_ns: u64,
    pub max_error_ns: u64,
    /// Presents shown before their target, and the earliest of them (negative).
    pub early: usize,
    pub most_early_ns: i64,
    /// Source frames whose spacing was measured (complete, playing runs of 2 or more presents).
    pub frames: usize,
    /// Largest spread (longest − shortest interval) within one source frame, and where.
    pub max_irregularity_ns: u64,
    pub worst_seq: u64,
}

impl ExactReport {
    /// |actual − target| ≤ 1 ms in 99.9 % of presents, never over 3 ms; spread ≤ 0.5 ms.
    pub fn passed(&self) -> bool {
        self.presents > 0
            && self.frames > 0
            && self.p999_error_ns <= 1_000_000
            && self.max_error_ns <= 3_000_000
            && self.max_irregularity_ns <= 500_000
    }
}

pub fn analyze_exact(rows: &[Row]) -> ExactReport {
    let mut rows: Vec<&Row> = rows
        .iter()
        .filter(|r| r.actual_ns > 0 && r.target_ns > 0)
        .collect();
    rows.sort_by_key(|r| r.seq);
    // Before the audio starts the player only queues the first picture: not measured.
    let start = rows
        .windows(2)
        .position(|w| w[1].audio_clock_ns != w[0].audio_clock_ns)
        .map_or(0, |i| i + 1);
    let rows = &rows[start..];
    let mut errors: Vec<u64> = rows
        .iter()
        .map(|r| r.actual_ns.abs_diff(r.target_ns))
        .collect();
    errors.sort_unstable();
    let percentile = |p: f64| {
        errors
            .get(((errors.len() as f64 * p).ceil() as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0)
    };
    let mut report = ExactReport {
        presents: rows.len(),
        p99_error_ns: percentile(0.99),
        p999_error_ns: percentile(0.999),
        max_error_ns: errors.last().copied().unwrap_or(0),
        ..Default::default()
    };
    for r in rows {
        let signed = r.actual_ns as i64 - r.target_ns as i64;
        if signed < 0 {
            report.early += 1;
            report.most_early_ns = report.most_early_ns.min(signed);
        }
    }
    // Runs of consecutive presents of one source frame; the first and the last run of the log
    // may be cut, and a paused run has no source time running.
    let mut runs: Vec<&[&Row]> = Vec::new();
    let mut start = 0;
    for i in 1..=rows.len() {
        let split = i == rows.len()
            || rows[i].seq != rows[i - 1].seq + 1
            || rows[i].source_pts_us != rows[i - 1].source_pts_us;
        if split {
            runs.push(&rows[start..i]);
            start = i;
        }
    }
    let inner = runs.len().saturating_sub(1);
    for run in runs.iter().take(inner).skip(1) {
        if run.len() < 2
            || run
                .windows(2)
                .any(|w| w[1].audio_clock_ns <= w[0].audio_clock_ns)
        {
            continue;
        }
        let intervals: Vec<u64> = run
            .windows(2)
            .map(|w| w[1].actual_ns.saturating_sub(w[0].actual_ns))
            .collect();
        let spread = intervals.iter().max().unwrap() - intervals.iter().min().unwrap();
        report.frames += 1;
        if spread > report.max_irregularity_ns {
            report.max_irregularity_ns = spread;
            report.worst_seq = run[0].seq;
        }
    }
    report
}

/// Whether the presents of a run left the fixed refresh grid: the median distance of the
/// intervals between consecutive presents from a whole number of `refresh_ns` is over 0.5 ms.
/// On a fixed screen it is the reports' jitter (microseconds); under VRR, exact pacing spaces
/// presents by the source's step (1.8 ms off the M32Q's grid at 23,976 frames/s).
pub fn variable_refresh(rows: &[Row], refresh_ns: u64) -> bool {
    if refresh_ns == 0 || refresh_ns == u64::MAX {
        return false;
    }
    let mut rows: Vec<&Row> = rows.iter().filter(|r| r.actual_ns > 0).collect();
    rows.sort_by_key(|r| r.seq);
    median(
        rows.windows(2)
            .filter(|w| w[1].seq == w[0].seq + 1)
            .map(|w| {
                let d = w[1].actual_ns.saturating_sub(w[0].actual_ns) % refresh_ns;
                d.min(refresh_ns - d)
            }),
    )
    .is_some_and(|m| m > 500_000)
}

/// What `--exact` checks under VRR, where the screen has no grid: what the eye sees, the time
/// between source frame changes against the source's step, and the same number of presents for
/// every frame.
#[derive(Debug, Default, PartialEq)]
pub struct VrrReport {
    /// Intervals between consecutive frame changes, while playing and fully reported.
    pub changes: usize,
    /// Of them, within 2 ms of the step.
    pub within: usize,
    pub max_error_ns: u64,
    pub worst_seq: u64,
    /// Changes that skipped or repeated a source frame.
    pub skipped: usize,
    /// Fewest and most presents of a complete, playing source frame.
    pub min_presents: usize,
    pub max_presents: usize,
    pub step_ns: u64,
}

impl VrrReport {
    /// Within 2 ms in 99.5 % of changes, never over 5 ms, no frame skipped, one count per frame.
    /// The driver lands each present within about ±0.8 ms of its target (M32Q, 12/11): 1 ms
    /// measured that spread, not what the eye sees (approved by Pedro, 12/11).
    pub fn passed(&self) -> bool {
        self.changes > 0
            && self.within * 1000 >= self.changes * 995
            && self.max_error_ns <= 5_000_000
            && self.skipped == 0
            && self.min_presents == self.max_presents
    }
}

/// `step_ns`: the source's frame step (`--fps`); `None` takes the median step of the log.
pub fn analyze_vrr(rows: &[Row], step_ns: Option<u64>) -> VrrReport {
    let mut rows: Vec<&Row> = rows.iter().filter(|r| r.actual_ns > 0).collect();
    rows.sort_by_key(|r| r.seq);
    // Before the audio starts the player only queues the first picture: not measured.
    let start = rows
        .windows(2)
        .position(|w| w[1].audio_clock_ns != w[0].audio_clock_ns)
        .map_or(0, |i| i + 1);
    let rows = &rows[start..];
    // Runs of consecutive presents of one source frame, as in [`analyze_exact`].
    let mut runs: Vec<&[&Row]> = Vec::new();
    let mut from = 0;
    for i in 1..=rows.len() {
        if i == rows.len()
            || rows[i].seq != rows[i - 1].seq + 1
            || rows[i].source_pts_us != rows[i - 1].source_pts_us
        {
            runs.push(&rows[from..i]);
            from = i;
        }
    }
    let playing = |run: &[&Row]| {
        run.windows(2)
            .all(|w| w[1].audio_clock_ns > w[0].audio_clock_ns)
    };
    // A run starts at a change when it follows the run before it with no report missing.
    let joined = |a: &[&Row], b: &[&Row]| b[0].seq == a[a.len() - 1].seq + 1;
    let pts_steps = runs
        .windows(2)
        .filter(|w| joined(w[0], w[1]))
        .map(|w| (w[1][0].source_pts_us - w[0][0].source_pts_us).max(0) as u64 * 1000);
    let step = step_ns.or_else(|| median(pts_steps)).unwrap_or(0);
    let mut report = VrrReport {
        step_ns: step,
        min_presents: usize::MAX,
        ..Default::default()
    };
    if step == 0 {
        report.min_presents = 0;
        return report;
    }
    // Each interval starts at a complete run: the first and the last may be cut by the log.
    for w in runs.windows(3).skip(1) {
        let (before, run, after) = (w[0], w[1], w[2]);
        // The frame before must play too: the first picture is held until VRR is seen.
        if !joined(before, run) || !joined(run, after) || !playing(before) || !playing(run) {
            continue;
        }
        report.min_presents = report.min_presents.min(run.len());
        report.max_presents = report.max_presents.max(run.len());
        let frames = (run[0].source_pts_us - before[0].source_pts_us) as f64 * 1000.0 / step as f64;
        if frames.round() != 1.0 {
            report.skipped += 1;
            continue;
        }
        let interval = run[0].actual_ns.saturating_sub(before[0].actual_ns);
        let error = interval.abs_diff(step);
        report.changes += 1;
        if error <= 2_000_000 {
            report.within += 1;
        }
        if error > report.max_error_ns {
            report.max_error_ns = error;
            report.worst_seq = run[0].seq;
        }
    }
    if report.min_presents == usize::MAX {
        report.min_presents = 0;
    }
    report
}

/// Refresh cycles that repeated the previous image while playing, counted as presentation
/// reports arrive, by the rule of [`analyze`]: consecutive present ids `k` refreshes apart
/// missed `k - 1`. It keeps two numbers and never allocates, for the presentation loop.
///
/// Reports out of order or after a gap in the ids are skipped, as the analysis does; so is an
/// interval of a second or more, where the window was off screen rather than late.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MissedRefreshes {
    last: Option<(u64, u64)>,
    count: u64,
    /// The present after a held still: the interval leading to it is the hold, not a loss.
    after_hold: u64,
}

impl MissedRefreshes {
    /// Takes the report of present `seq`, shown at `actual_ns`; `playing` is false while paused
    /// or starting, when a repeated image is not a loss.
    pub fn observe(&mut self, seq: u64, actual_ns: u64, refresh_ns: u64, playing: bool) {
        if actual_ns == 0 || self.last.is_some_and(|(last, _)| seq <= last) {
            return;
        }
        if let Some((last, at)) = self.last
            && playing
            && seq == last + 1
            && seq != self.after_hold
            && refresh_ns > 0
        {
            let interval = actual_ns.saturating_sub(at);
            if interval < 1_000_000_000 {
                self.count += ((interval + refresh_ns / 2) / refresh_ns).saturating_sub(1);
            }
        }
        self.last = Some((seq, actual_ns));
    }
    pub fn count(&self) -> u64 {
        self.count
    }
    /// The picture is held and present `next_seq` will be the first after the hold.
    pub fn hold(&mut self, next_seq: u64) {
        self.after_hold = next_seq;
    }
}

/// What `--interp` checks of a run with in-between pictures (`RPV_INTERP_PROFILE` joined by
/// `seq`): each shown instant on the audio clock, advancing with the presents, and no pair
/// missing its instant once the first one is in.
#[derive(Debug, Default, PartialEq)]
pub struct InterpReport {
    /// Profiled presents, and how many showed a built picture.
    pub shown: usize,
    pub built: usize,
    /// `late_pair` after the first instant that had its pair.
    pub late: usize,
    /// Largest |audio clock − shown instant| over built pictures.
    pub max_av_error_ns: i64,
    /// Largest |instant step − refreshes between them| for consecutive built pictures: the
    /// instant moves by whole refreshes; a late present from the compositor is not the player's.
    pub max_step_error_ns: i64,
}
impl InterpReport {
    pub fn passed(&self) -> bool {
        self.built > 0
            && self.late == 0
            && self.max_av_error_ns <= 10_000_000
            && self.max_step_error_ns <= 1_000_000
    }
}

pub fn analyze_interp(rows: &[Row], profile: &[(u64, String)], refresh_ns: u64) -> InterpReport {
    let kinds: std::collections::HashMap<u64, &str> =
        profile.iter().map(|(seq, k)| (*seq, k.as_str())).collect();
    let mut report = InterpReport {
        shown: profile.len(),
        ..Default::default()
    };
    // A pair is in once an instant needed one (built, or held on its verdict); a hold while
    // paused or starting begins again.
    let mut started = false;
    for (_, kind) in profile {
        match kind.as_str() {
            "late_pair" if started => report.late += 1,
            "hold_off" => started = false,
            "interp" | "source" | "hold_cut" | "hold_gap" => started = true,
            _ => {}
        }
    }
    let mut rows: Vec<&Row> = rows.iter().filter(|r| r.actual_ns > 0).collect();
    rows.sort_by_key(|r| r.seq);
    let built = |r: &Row| kinds.get(&r.seq) == Some(&"interp");
    for r in rows.iter().filter(|r| built(r)) {
        report.built += 1;
        let error = r.audio_clock_ns - r.source_pts_us * 1000;
        report.max_av_error_ns = report.max_av_error_ns.max(error.abs());
    }
    for w in rows.windows(2) {
        if w[1].seq == w[0].seq + 1 && built(w[0]) && built(w[1]) {
            let shown = (w[1].source_pts_us - w[0].source_pts_us) * 1000;
            let gap = w[1].actual_ns - w[0].actual_ns;
            let refreshes = (gap + refresh_ns / 2) / refresh_ns.max(1);
            let presented = (refreshes * refresh_ns) as i64;
            // A reused picture (4K builds every few refreshes) does not advance.
            if shown != 0 {
                report.max_step_error_ns = report.max_step_error_ns.max((shown - presented).abs());
            }
        }
    }
    report
}

fn median(values: impl Iterator<Item = u64>) -> Option<u64> {
    let mut v: Vec<u64> = values.collect();
    v.sort_unstable();
    v.get(v.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interp_checks_audio_steps_and_late_pairs() {
        const R: u64 = 6_944_444;
        let rows: Vec<Row> = (0..6u64)
            .map(|k| Row {
                seq: k + 1,
                source_pts_us: (k * R / 1000) as i64,
                target_ns: 0,
                actual_ns: 1_000_000_000 + k * R,
                refresh_ns: R,
                audio_clock_ns: (k * R) as i64 + 2_000_000,
                trusted_scanout: false,
            })
            .collect();
        let kinds = [
            "late_pair",
            "interp",
            "interp",
            "source",
            "interp",
            "interp",
        ];
        let profile: Vec<_> = kinds
            .iter()
            .enumerate()
            .map(|(i, k)| (i as u64 + 1, k.to_string()))
            .collect();
        let r = analyze_interp(&rows, &profile, R);
        assert_eq!((r.built, r.late), (4, 0));
        assert!(
            r.max_av_error_ns <= 2_001_000 && r.max_step_error_ns <= 1_000,
            "{r:?}"
        );
        assert!(r.passed());
        let mut late = profile.clone();
        late[3].1 = "late_pair".into();
        assert_eq!(analyze_interp(&rows, &late, R).late, 1);
        let mut jump = rows;
        jump[2].source_pts_us += 3_000;
        assert!(!analyze_interp(&jump, &profile, R).passed());
    }

    fn rows(times: &[u64], refresh: u64) -> Vec<Row> {
        times
            .iter()
            .enumerate()
            .map(|(i, &t)| Row {
                seq: i as u64 + 1,
                source_pts_us: -1,
                target_ns: 0,
                actual_ns: t,
                refresh_ns: refresh,
                audio_clock_ns: -1,
                trusted_scanout: false,
            })
            .collect()
    }

    #[test]
    fn steady_cadence_has_no_misses() {
        let r = analyze(&rows(&[1000, 2000, 3000, 4000], 1000));
        assert_eq!((r.frames, r.missed, r.refresh_ns), (4, 0, 1000));
    }

    #[test]
    fn a_skipped_refresh_counts_once_even_with_jitter() {
        let r = analyze(&rows(&[1000, 2010, 4005, 4990], 1000));
        assert_eq!(r.missed, 1);
        assert_eq!(r.worst_interval_ns, 1995);
    }

    #[test]
    fn refresh_falls_back_to_median_interval() {
        let r = analyze(&rows(&[0, 6944, 13888, 20832], 0)[1..]);
        assert_eq!((r.refresh_ns, r.missed), (6944, 0));
    }

    #[test]
    fn csv_round_trip_and_gaps() {
        let mut buf = format!("{HEADER}\n").into_bytes();
        for r in rows(&[10, 20], 10) {
            r.write(&mut buf).unwrap();
        }
        let mut back = read(&buf[..]).unwrap();
        assert_eq!(back.len(), 2);
        back[1].seq = 5;
        back[1].actual_ns = 64;
        let r = analyze(&back);
        assert_eq!((r.unreported, r.missed, r.worst_interval_ns), (3, 0, 0));
        assert!(Row::parse("1,2,3").is_none());
    }

    #[test]
    fn the_running_count_agrees_with_the_analysis() {
        let count = |rows: &[Row], playing: &dyn Fn(u64) -> bool| {
            let mut missed = MissedRefreshes::default();
            for r in rows {
                missed.observe(r.seq, r.actual_ns, r.refresh_ns, playing(r.seq));
            }
            missed.count()
        };
        let always = |_| true;
        // Steady, jittered, one skipped refresh, three skipped at once.
        for times in [
            vec![1000, 2000, 3000, 4000],
            vec![1000, 2010, 4005, 4990],
            vec![1000, 2000, 6000, 7000, 7990],
        ] {
            let rows = rows(&times, 1000);
            assert_eq!(count(&rows, &always), analyze(&rows).missed, "{times:?}");
        }
        // 165 Hz with a 31 ms stall: four refreshes repeated the image.
        let period = 6_060_606;
        let mut times: Vec<u64> = (1..=10).map(|i| i * period).collect();
        times.extend((0..5).map(|i| 10 * period + 31_000_000 + i * period));
        let rows = rows(&times, period);
        assert_eq!(analyze(&rows).missed, 4);
        assert_eq!(count(&rows, &always), 4);
        // Paused or starting presents do not count; a gap in the ids or a report out of order
        // is skipped; a second away (window off screen) is not a stall.
        assert_eq!(count(&rows, &|seq| seq != 11), 0);
        let mut gap = rows.clone();
        gap.remove(10);
        assert_eq!(count(&gap, &always), 0);
        let mut late = rows.clone();
        late.swap(9, 10);
        assert_eq!(count(&late, &always), 0);
        let away = self::rows(&[1000, 2_000_000_000, 2_000_001_000], 1000);
        assert_eq!(count(&away, &always), 0);
        assert_eq!(count(&self::rows(&[0, 3000], 1000), &always), 0);
    }
}

#[cfg(test)]
mod exact_tests {
    use super::*;

    /// Six presents per 23,976 frame, `spacing` apart, shown `late(i)` after their target.
    fn run(late: impl Fn(u64) -> i64) -> Vec<Row> {
        let spacing = 6_951_389u64;
        (0..600u64)
            .map(|i| {
                let target = 1_000_000_000 + i * spacing;
                Row {
                    seq: i + 1,
                    source_pts_us: (i / 6) as i64 * 41_708,
                    target_ns: target,
                    actual_ns: (target as i64 + late(i)) as u64,
                    refresh_ns: 6_066_232,
                    audio_clock_ns: (i * spacing) as i64,
                    trusted_scanout: false,
                }
            })
            .collect()
    }

    #[test]
    fn a_held_still_is_not_counted_as_missed_refreshes() {
        let mut missed = MissedRefreshes::default();
        missed.observe(1, 1000, 1000, true);
        missed.observe(2, 2000, 1000, true);
        // Paused 0.5 s with nothing presented, then playing again.
        missed.hold(3);
        missed.observe(3, 502_000, 1000, true);
        missed.observe(4, 503_000, 1000, true);
        missed.observe(5, 505_000, 1000, true);
        assert_eq!(missed.count(), 1);
    }

    #[test]
    fn presents_on_their_targets_pass() {
        let mut held = run(|i| (i % 3) as i64 * 100_000);
        // The preroll before the audio starts is left out.
        for r in held.iter_mut().take(4) {
            r.audio_clock_ns = 0;
            r.actual_ns -= 40_000_000;
        }
        let r = analyze_exact(&held);
        assert_eq!((r.presents, r.early, r.frames), (596, 0, 98));
        assert_eq!(r.max_error_ns, 200_000);
        assert_eq!(r.max_irregularity_ns, 300_000);
        assert!(r.passed());
    }

    #[test]
    fn one_present_a_refresh_late_breaks_the_frame_spacing() {
        // The 6/7 judder: one present of a frame waits a whole refresh.
        let r = analyze_exact(&run(|i| if i == 302 { 6_066_232 } else { 0 }));
        assert!(r.max_error_ns > 3_000_000);
        assert!(r.max_irregularity_ns > 500_000);
        assert_eq!(r.worst_seq, 301);
        assert!(!r.passed());
        let early = analyze_exact(&run(|i| if i == 10 { -50_000 } else { 0 }));
        assert_eq!((early.early, early.most_early_ns), (1, -50_000));
        // A paused frame is not measured.
        let mut paused = run(|i| if i == 302 { 2_000_000 } else { 0 });
        for r in paused.iter_mut().filter(|r| (300..306).contains(&r.seq)) {
            r.audio_clock_ns = 0;
        }
        assert_eq!(analyze_exact(&paused).max_irregularity_ns, 0);
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;
    #[test]
    fn cadence_rejects_skipped_source_frames_and_detects_av_offset() {
        let rows: Vec<_> = (0..1650)
            .map(|i| {
                let ns = i * 1_000_000_000u64 / 165;
                let frame = (ns as f64 / 1e9 * 24000.0 / 1001.0).floor() as i64;
                Row {
                    seq: i + 1,
                    actual_ns: ns + 1,
                    target_ns: ns + 1,
                    refresh_ns: 1_000_000_000 / 165,
                    source_pts_us: (frame as f64 * 1001.0 / 24000.0 * 1e6).round() as i64,
                    audio_clock_ns: ns as i64,
                    trusted_scanout: false,
                }
            })
            .collect();
        let good = analyze_media(&rows, 24000.0 / 1001.0);
        assert_eq!(good.bad_cadence, 0);
        assert!(good.max_av_error_ns < 10_000_000);
        let shifted: Vec<_> = rows
            .into_iter()
            .map(|mut row| {
                row.audio_clock_ns += 100_000_000;
                row
            })
            .collect();
        assert!(analyze_media(&shifted, 24000.0 / 1001.0).max_av_error_ns > 90_000_000);
    }
}

#[derive(Debug)]
pub struct PhaseExcess {
    pub seq: u64,
    pub source_pts_us: i64,
    pub total_ns: i64,
    pub jitter_ns: i64,
    pub residual_ns: i64,
}

impl PhaseExcess {
    pub fn explained(&self) -> bool {
        self.residual_ns.abs() <= 10_000_000
    }
}

#[derive(Debug)]
pub struct MediaReport {
    pub bad_cadence: usize,
    pub transitions: usize,
    pub max_av_error_ns: i64,
    pub min_repeats: usize,
    pub max_repeats: usize,
    /// Median of measured intervals between consecutive presentation ids (not target_ns).
    pub vblank_interval_ns: u64,
    pub vblank_jitter_over_ms: [usize; 3],
    /// Transition phase after removing only that presentation's measured interval jitter.
    pub max_residual_phase_ns: i64,
    /// Every presentation, including repeats: distance outside the selected frame's exposure window.
    pub max_choice_error_ns: i64,
    pub choice_presentations: usize,
    pub total_excesses: Vec<PhaseExcess>,
}
/// Validate VFR cadence against independently decoded source timestamps.
/// The reference must never be derived from the presentations under test.
pub fn analyze_media_with_source_pts(
    rows: &[Row],
    fps: f64,
    source: &[i64],
) -> Result<MediaReport, &'static str> {
    if source.len() < 2
        || source[0] < 0
        || source.last().is_some_and(|p| *p > i64::MAX / 1000)
        || source.windows(2).any(|w| w[0] >= w[1])
    {
        return Err("source PTS must be nonnegative and strictly increasing");
    }
    Ok(analyze_media_impl(rows, fps, Some(source)))
}
pub fn analyze_media(rows: &[Row], fps: f64) -> MediaReport {
    analyze_media_impl(rows, fps, None)
}
fn analyze_media_impl(rows: &[Row], fps: f64, reference: Option<&[i64]>) -> MediaReport {
    let mut rows: Vec<_> = rows
        .iter()
        .filter(|r| r.source_pts_us >= 0 && r.audio_clock_ns >= 0 && r.actual_ns > 0)
        .collect();
    rows.sort_by_key(|r| r.seq);
    let vblank_interval_ns = median(
        rows.windows(2)
            .filter(|w| w[1].seq == w[0].seq + 1 && w[1].actual_ns > w[0].actual_ns)
            .map(|w| w[1].actual_ns - w[0].actual_ns),
    )
    .unwrap_or(0);
    let refresh = analyze(&rows.iter().map(|r| **r).collect::<Vec<_>>()).refresh_ns;
    let ratio = if refresh > 0 {
        1e9 / refresh as f64 / fps
    } else {
        0.0
    };
    let mut result = MediaReport {
        bad_cadence: 0,
        transitions: 0,
        max_av_error_ns: 0,
        min_repeats: usize::MAX,
        max_repeats: 0,
        vblank_interval_ns,
        vblank_jitter_over_ms: [0; 3],
        max_residual_phase_ns: 0,
        max_choice_error_ns: 0,
        choice_presentations: 0,
        total_excesses: Vec::new(),
    };
    let half_refresh = (vblank_interval_ns / 2) as i64;
    let mut source_pts: Vec<_> = reference.map_or_else(
        || rows.iter().map(|r| r.source_pts_us).collect(),
        |r| r.to_vec(),
    );
    source_pts.sort_unstable();
    source_pts.dedup();
    for row in &rows {
        // The player selects the latest PTS <= presentation clock + half a refresh.
        // Repeated frames legitimately age for a whole source period; their raw phase is not an error.
        let phase = row.audio_clock_ns - row.source_pts_us * 1000 + half_refresh;
        let Ok(at) = source_pts.binary_search(&row.source_pts_us) else {
            result.bad_cadence += 1;
            continue;
        };
        let early = if at > 0 { (-phase).max(0) } else { 0 };
        // At EOF the final frame has no successor; holding it is the only available choice.
        let late = source_pts.get(at + 1).map_or(0, |&next| {
            (row.audio_clock_ns - next * 1000 + half_refresh).max(0)
        });
        let error = early.max(late);
        result.max_choice_error_ns = result.max_choice_error_ns.max(error);
        result.choice_presentations += 1;
    }
    let mut run = 1;
    for pair in rows.windows(2) {
        if pair[1].seq != pair[0].seq + 1 {
            run = 1;
            continue;
        }
        let predicted = pair[0].actual_ns as i64 + vblank_interval_ns as i64;
        let jitter = pair[1].actual_ns as i64 - predicted;
        for (i, count) in result.vblank_jitter_over_ms.iter_mut().enumerate() {
            *count += usize::from(jitter.abs() > (i as i64 + 1) * 1_000_000);
        }
        if pair[1].source_pts_us == pair[0].source_pts_us {
            run += 1;
            continue;
        }
        let step = (pair[1].source_pts_us - pair[0].source_pts_us) as f64 / 1e6;
        let (valid_step, expected_ratio) = if let Some(source) = reference {
            let next = source
                .binary_search(&pair[0].source_pts_us)
                .ok()
                .and_then(|i| source.get(i + 1));
            (
                next == Some(&pair[1].source_pts_us),
                step * 1e9 / refresh.max(1) as f64,
            )
        } else {
            ((step - 1.0 / fps).abs() <= 0.002, ratio)
        };
        let invalid_step = !valid_step && (reference.is_some() || result.transitions > 0);
        let invalid_run = result.transitions > 0
            && (run < expected_ratio.floor() as usize || run > expected_ratio.ceil() as usize);
        if invalid_step || invalid_run {
            result.bad_cadence += 1;
        }
        if result.transitions > 0 {
            result.min_repeats = result.min_repeats.min(run);
            result.max_repeats = result.max_repeats.max(run);
        }
        let drift = pair[1].audio_clock_ns - pair[1].source_pts_us * 1000;
        let residual = drift - jitter;
        result.max_av_error_ns = result.max_av_error_ns.max(drift.abs());
        result.max_residual_phase_ns = result.max_residual_phase_ns.max(residual.abs());
        if drift.abs() > 10_000_000 {
            result.total_excesses.push(PhaseExcess {
                seq: pair[1].seq,
                source_pts_us: pair[1].source_pts_us,
                total_ns: drift,
                jitter_ns: jitter,
                residual_ns: residual,
            });
        }
        result.transitions += 1;
        run = 1;
    }
    if reference.is_some() && result.max_choice_error_ns > 10_000_000 {
        result.bad_cadence += 1;
    }
    if result.min_repeats == usize::MAX {
        result.min_repeats = 0;
    }
    result
}

#[cfg(test)]
mod source_cadence_tests {
    use super::*;
    fn omitted_edge_rows(first: bool) -> (Vec<Row>, Vec<i64>) {
        let source = vec![0, 42_000, 84_000, 126_000, 168_000, 210_000];
        let rows = (0..if first { 35u64 } else { 41u64 })
            .map(|i| {
                let index = if first && i < 14 {
                    0
                } else {
                    (i / 7).min(4) as usize
                };
                Row {
                    seq: i + 1,
                    source_pts_us: source[index],
                    target_ns: 1 + i * 6_000_000,
                    actual_ns: 1 + i * 6_000_000,
                    refresh_ns: 6_000_000,
                    audio_clock_ns: (i * 6_000_000) as i64,
                    trusted_scanout: false,
                }
            })
            .collect();
        (rows, source)
    }
    #[test]
    fn source_oracle_detects_omission_at_first_transition() {
        let (rows, source) = omitted_edge_rows(true);
        assert!(
            analyze_media_with_source_pts(&rows, 1000.0 / 42.0, &source)
                .unwrap()
                .bad_cadence
                > 0
        );
    }
    #[test]
    fn source_oracle_detects_a_last_frame_that_never_arrives() {
        let (rows, source) = omitted_edge_rows(false);
        assert!(
            analyze_media_with_source_pts(&rows, 1000.0 / 42.0, &source)
                .unwrap()
                .bad_cadence
                > 0
        );
    }
    #[test]
    fn invalid_source_timestamp_oracles_are_rejected() {
        for source in [
            vec![],
            vec![0],
            vec![-1, 0],
            vec![0, 0],
            vec![2, 1],
            vec![0, i64::MAX],
        ] {
            assert!(analyze_media_with_source_pts(&[], 24.0, &source).is_err());
        }
    }
    #[test]
    fn real_55ms_source_interval_is_valid_but_a_skipped_source_frame_is_not() {
        let source = [
            90_882_000, 90_924_000, 90_966_000, 91_021_000, 91_063_000, 91_104_000,
        ];
        let period = 6_041_688u64;
        let rows: Vec<_> = (0..45)
            .map(|i| {
                let clock = source[0] * 1000 + (i * period) as i64;
                let at = source
                    .partition_point(|pts| *pts * 1000 <= clock + (period / 2) as i64)
                    .saturating_sub(1);
                Row {
                    seq: i + 1,
                    source_pts_us: source[at],
                    target_ns: 10_000_000_000 + i * period,
                    actual_ns: 10_000_000_000 + i * period,
                    refresh_ns: period,
                    audio_clock_ns: clock,
                    trusted_scanout: false,
                }
            })
            .collect();
        assert_eq!(
            analyze_media_with_source_pts(&rows, 24000.0 / 1001.0, &source)
                .unwrap()
                .bad_cadence,
            0
        );
        let bad: Vec<_> = rows
            .into_iter()
            .map(|mut r| {
                if r.source_pts_us == 90_966_000 {
                    r.source_pts_us = 90_924_000;
                }
                r
            })
            .collect();
        assert!(
            analyze_media_with_source_pts(&bad, 24000.0 / 1001.0, &source)
                .unwrap()
                .bad_cadence
                > 0
        );
    }
}

#[cfg(test)]
mod vrr_tests {
    use super::*;

    const STEP: u64 = 41_708_333;
    const REFRESH: u64 = 6_066_231;

    /// Three presents per 23,976 frame under VRR, the change of frame `k` shown `late(k)` late.
    fn run(late: impl Fn(u64) -> i64) -> Vec<Row> {
        (0..900u64)
            .map(|i| {
                let k = i / 3;
                let at = 1_000_000_000 + k * STEP + (i % 3) * (STEP / 3);
                Row {
                    seq: i + 1,
                    // Matroska rounds timestamps to the millisecond.
                    source_pts_us: ((k * STEP) as f64 / 1e6).round() as i64 * 1000,
                    target_ns: at,
                    actual_ns: (at as i64 + if i % 3 == 0 { late(k) } else { 0 }) as u64,
                    refresh_ns: REFRESH,
                    audio_clock_ns: (k * STEP + (i % 3) * (STEP / 3)) as i64,
                    trusted_scanout: false,
                }
            })
            .collect()
    }

    #[test]
    fn vrr_is_told_from_a_fixed_grid() {
        assert!(variable_refresh(&run(|_| 0), REFRESH));
        let fixed: Vec<Row> = (0..600u64)
            .map(|i| Row {
                seq: i + 1,
                source_pts_us: (i / 7) as i64 * 41_708,
                target_ns: 0,
                actual_ns: 1_000_000_000 + i * REFRESH + (i % 5) * 20_000,
                refresh_ns: REFRESH,
                audio_clock_ns: (i * REFRESH) as i64,
                trusted_scanout: false,
            })
            .collect();
        assert!(!variable_refresh(&fixed, REFRESH));
    }

    #[test]
    fn even_changes_pass_and_one_late_change_counts_twice() {
        let r = analyze_vrr(&run(|_| 0), Some(STEP));
        assert!(r.passed(), "{r:?}");
        assert_eq!((r.min_presents, r.max_presents), (3, 3));
        assert_eq!(r.changes, 297);
        // The rounded timestamps alone never fail it: the step comes from the frame rate.
        assert_eq!(analyze_vrr(&run(|_| 0), None).within, 297);
        // The first picture held 400 ms before playing is not an interval.
        let mut held = run(|_| 0);
        for r in &mut held[..12] {
            r.audio_clock_ns = 0;
        }
        for r in &mut held[3..12] {
            r.source_pts_us = 41_000;
        }
        let r = analyze_vrr(&held, Some(STEP));
        assert!(r.passed(), "{r:?}");
        // One change 2.5 ms late: the interval before it is long, the one after short.
        let late = analyze_vrr(&run(|k| if k == 100 { 2_500_000 } else { 0 }), Some(STEP));
        assert!(analyze_vrr(&run(|k| if k == 100 { 1_500_000 } else { 0 }), Some(STEP)).passed());
        assert_eq!(late.changes - late.within, 2);
        assert!(!late.passed(), "2 of 297 is under 99.5 %");
        let worst = analyze_vrr(&run(|k| if k == 100 { 6_000_000 } else { 0 }), Some(STEP));
        assert_eq!(worst.max_error_ns, 6_000_000);
        assert!(!worst.passed());
    }

    #[test]
    fn a_skipped_frame_or_a_changed_count_fails() {
        let mut rows = run(|_| 0);
        // Frame 100 never shows: frame 99 stays three more presents.
        let held = rows[297].source_pts_us;
        for r in &mut rows[300..303] {
            r.source_pts_us = held;
        }
        let r = analyze_vrr(&rows, Some(STEP));
        assert_eq!(r.skipped, 1);
        assert_eq!(r.max_presents, 6);
        assert!(!r.passed());
    }
}
