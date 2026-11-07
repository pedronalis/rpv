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

fn median(values: impl Iterator<Item = u64>) -> Option<u64> {
    let mut v: Vec<u64> = values.collect();
    v.sort_unstable();
    v.get(v.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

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
pub struct MediaReport {
    pub bad_cadence: usize,
    pub transitions: usize,
    pub max_av_error_ns: i64,
    pub min_repeats: usize,
    pub max_repeats: usize,
}
pub fn analyze_media(rows: &[Row], fps: f64) -> MediaReport {
    let mut rows: Vec<_> = rows
        .iter()
        .filter(|r| r.source_pts_us >= 0 && r.audio_clock_ns >= 0 && r.actual_ns > 0)
        .collect();
    rows.sort_by_key(|r| r.seq);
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
    };
    let mut run = 1;
    for pair in rows.windows(2) {
        if pair[1].seq != pair[0].seq + 1 {
            run = 1;
            continue;
        }
        if pair[1].source_pts_us == pair[0].source_pts_us {
            run += 1;
            continue;
        }
        let step = (pair[1].source_pts_us - pair[0].source_pts_us) as f64 / 1e6;
        if result.transitions > 0 {
            result.min_repeats = result.min_repeats.min(run);
            result.max_repeats = result.max_repeats.max(run);
            if (step - 1.0 / fps).abs() > 0.002
                || run < ratio.floor() as usize
                || run > ratio.ceil() as usize
            {
                result.bad_cadence += 1;
            }
        }
        let drift = pair[1].audio_clock_ns - pair[1].source_pts_us * 1000;
        result.max_av_error_ns = result.max_av_error_ns.max(drift.abs());
        result.transitions += 1;
        run = 1;
    }
    if result.min_repeats == usize::MAX {
        result.min_repeats = 0;
    }
    result
}

/// Bounded feedback for the presentation prediction, independent of the refresh estimate.
#[derive(Default)]
pub struct PredictionBias(i64);
impl PredictionBias {
    pub fn target(&self, base: u64) -> u64 {
        base.saturating_add_signed(self.0)
    }
    pub fn observe(&mut self, target: u64, actual: u64) {
        // Correct persistent phase error without letting one delayed report move the clock.
        self.0 = ((self.0 as i128 + actual as i128 - target as i128) / 2)
            .clamp(-1_000_000, 1_000_000) as i64;
    }
}

#[cfg(test)]
#[path = "timing_prediction_tests.rs"]
mod prediction_tests;
