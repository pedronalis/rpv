//! Keep frame selection on the previous vblank phase across clock noise.
#[derive(Default)]
pub struct RefreshEstimate {
    nominal_ns: Option<u64>,
    observed_ns: u64,
}

impl RefreshEstimate {
    pub fn set_monitor_refresh(&mut self, millihertz: Option<u32>) -> bool {
        let period = millihertz
            .filter(|&hz| hz > 0)
            .map(|hz| 1_000_000_000_000 / u64::from(hz));
        if self.nominal_ns == period {
            return false;
        }
        self.nominal_ns = period;
        self.observed_ns = 0;
        true
    }

    pub fn observe(&mut self, delta: u64) {
        // A delayed report or a missed retrace can resemble a slower display during startup.
        let plausible = if let Some(nominal_ns) = self.nominal_ns {
            delta.abs_diff(nominal_ns) <= nominal_ns / 8
        } else {
            (2_000_000..25_000_000).contains(&delta)
        };
        if plausible {
            self.observed_ns = self
                .observed_ns()
                .map_or(delta, |previous| (previous * 7 + delta) / 8);
        }
    }

    pub fn observed_ns(&self) -> Option<u64> {
        (self.observed_ns > 0).then_some(self.observed_ns)
    }

    pub fn nominal_ns(&self) -> Option<u64> {
        self.nominal_ns
    }
}

#[derive(Default)]
pub struct SelectionClock {
    previous: Option<(u64, i64, u64)>,
    reanchors: u64,
}

impl SelectionClock {
    pub fn reset(&mut self) {
        self.previous = None;
    }

    pub fn reanchors(&self) -> u64 {
        self.reanchors
    }

    pub fn at(&mut self, seq: u64, clock_ns: i64, refresh_ns: u64) -> i64 {
        let predicted = self.previous.and_then(|(previous_seq, phase, period)| {
            if seq != previous_seq.checked_add(1)?
                || refresh_ns == 0
                || refresh_ns > i64::MAX as u64
                || period.abs_diff(refresh_ns) > period / 10
            {
                return None;
            }
            let predicted = phase.checked_add(refresh_ns as i64)?;
            // Keep the vblank lattice at a midpoint tie; reanchor only on a real phase change.
            (clock_ns.abs_diff(predicted) <= refresh_ns / 2 + 500_000).then_some(predicted)
        });
        if self.previous.is_some() && predicted.is_none() {
            self.reanchors = self.reanchors.saturating_add(1);
        }
        let selected = predicted.unwrap_or(clock_ns);
        self.previous = Some((seq, selected, refresh_ns));
        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_refresh_ignores_delayed_present_on_a_known_monitor() {
        let mut estimate = RefreshEstimate::default();
        estimate.set_monitor_refresh(Some(166_280));
        // Gintama's first reported delta on Pedro's 166 Hz output.
        estimate.observe(7_682_089);
        assert_eq!(estimate.observed_ns(), None);
        estimate.observe(6_017_115);
        assert_eq!(estimate.observed_ns(), Some(6_017_115));
        estimate.observe(12_029_981);
        assert_eq!(estimate.observed_ns(), Some(6_017_115));
    }

    #[test]
    fn monitor_loss_and_mode_change_clear_observations_from_the_previous_output() {
        let mut estimate = RefreshEstimate::default();
        assert!(estimate.set_monitor_refresh(Some(166_280)));
        estimate.observe(6_017_115);
        assert!(!estimate.set_monitor_refresh(Some(166_280)));
        assert_eq!(estimate.observed_ns(), Some(6_017_115));
        assert!(estimate.set_monitor_refresh(None));
        assert_eq!(estimate.nominal_ns(), None);
        assert_eq!(estimate.observed_ns(), None);
        estimate.observe(16_666_667);
        assert_eq!(estimate.observed_ns(), Some(16_666_667));
        assert!(estimate.set_monitor_refresh(Some(60_000)));
        assert_eq!(estimate.nominal_ns(), Some(16_666_666));
        assert_eq!(estimate.observed_ns(), None);
        estimate.observe(6_017_115);
        assert_eq!(estimate.observed_ns(), None);
        estimate.observe(16_666_667);
        assert_eq!(estimate.observed_ns(), Some(16_666_667));
    }

    #[test]
    fn tie_noise_does_not_turn_six_seven_cadence_into_six_eight_six() {
        // Recorded 166.348 Hz / 23.976 fps: seq 241848 switched one vblank early.
        let samples: Vec<Vec<i64>> = include_str!("../tests/fixtures/selection-tie.csv")
            .lines()
            .skip(1)
            .map(|line| line.split(',').map(|n| n.parse().unwrap()).collect())
            .collect();
        let mut pts: Vec<_> = samples.iter().map(|s| s[3]).collect();
        pts.dedup();
        let mut phase = SelectionClock::default();
        let mut runs: Vec<(i64, usize)> = vec![];
        for s in samples {
            let cutoff = phase.at(s[0] as u64, s[1], 6_011_509) + 3_005_754;
            let chosen = pts
                .iter()
                .rev()
                .find(|&&p| p * 1000 <= cutoff)
                .copied()
                .unwrap_or(pts[0]);
            if let Some((_, count)) = runs.last_mut().filter(|(p, _)| *p == chosen) {
                *count += 1;
            } else {
                if !runs.is_empty() {
                    assert!((s[2] - chosen * 1000).abs() <= 10_000_000);
                }
                runs.push((chosen, 1));
            }
        }
        let complete = &runs[1..runs.len() - 1];
        assert!(
            complete.iter().all(|&(_, count)| (6..=7).contains(&count)),
            "{runs:?}"
        );
    }

    #[test]
    fn phase_reanchors_after_discontinuity_instead_of_hiding_clock_drift() {
        let mut phase = SelectionClock::default();
        assert_eq!(phase.at(1, 0, 6_000_000), 0);
        assert_eq!(phase.at(2, 6_040_000, 6_000_000), 6_000_000);
        assert_eq!(phase.at(3, 15_500_000, 6_000_000), 12_000_000);
        assert_eq!(phase.at(4, 21_500_001, 6_000_000), 21_500_001);
        assert_eq!(phase.at(6, 90_000_000, 6_000_000), 90_000_000);
        assert_eq!(phase.at(7, 106_000_000, 16_000_000), 106_000_000);
        phase = SelectionClock::default();
        assert_eq!(phase.at(8, 0, 16_000_000), 0);
    }

    #[test]
    fn reanchor_count_excludes_initialization_noise_and_explicit_resets() {
        let mut phase = SelectionClock::default();
        phase.at(1, 0, 6_000_000);
        phase.at(2, 6_040_000, 6_000_000);
        assert_eq!(phase.reanchors(), 0);
        phase.at(3, 15_500_001, 6_000_000);
        assert_eq!(phase.reanchors(), 1);
        phase.reset();
        phase.at(90, 5_000_000_000, 16_000_000);
        assert_eq!(phase.reanchors(), 1);
        phase.at(92, 6_000_000_000, 16_000_000);
        assert_eq!(phase.reanchors(), 2);
    }
}
