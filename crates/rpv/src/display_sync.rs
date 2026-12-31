//! Isolated fixed-rate VBlank clock lock (`DisplaySync`) for `Mode::Steady`.
//!
//! Engages only in `Mode::Steady`, `pacing=auto`, fixed-rate display (`!vrr`), normal speed,
//! and trusted per-output scanout timestamps with stable refresh statistics (`IQR <= 0.5 ms`,
//! `sigma <= 0.8 ms`). Leaves `Mode::Off` and `pacing=nearest` untouched.

use crate::{interp, pacing};
use std::collections::VecDeque;

/// Maximum static snap-to-cadence speed deviation (±0.15%).
pub const MAX_SNAP_DEV: f64 = 0.0015;
/// Maximum closed-loop PI slew deviation (±0.25%).
pub const MAX_SLEW_DEV: f64 = 0.0025;
/// Maximum speed step per refresh.
pub const MAX_RATE_STEP: f64 = 5e-5;
/// Maximum IQR of refresh deltas before disengaging (0.5 ms).
pub const MAX_IQR_NS: u64 = 500_000;
/// Maximum standard deviation of refresh deltas before engaging (0.8 ms).
pub const MAX_SIGMA_NS: f64 = 800_000.0;
/// Consecutive off-grid deltas (> 0.5 ms) that trigger the hidden-VRR guard.
pub const VRR_TRIP_COUNT: u32 = 3;
/// Consecutive stable deltas (<= 0.5 ms) required to re-arm after a hidden-VRR trip.
pub const VRR_RECOVER_COUNT: u32 = 30;
/// Jump threshold triggering immediate phase reanchor (20 ms).
pub const REANCHOR_JUMP_NS: u64 = 20_000_000;
/// Minimum observed deltas before locking.
pub const MIN_DELTAS: usize = 16;
const WINDOW_CAP: usize = 32;
const STAMPS_CAP: usize = 256;

const KP: f64 = 0.08;
const KI: f64 = 0.004;
const INTEGRAL_CLAMP: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplaySyncInputs {
    pub interp_mode: interp::Mode,
    pub pacing_mode: pacing::Mode,
    pub vrr: bool,
    pub normal_speed: bool,
    pub paused: bool,
    pub stalled: bool,
    pub trusted_scanout: bool,
    pub source_fps: Option<f64>,
    pub refresh_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CadenceLock {
    pub ratio: f64,
    pub base_speed: f64,
    pub speed: f64,
    pub refresh_hz: f64,
    pub reanchors: u64,
}

/// Finds the closest integer (`1..=12`) or half-integer (`p/2`, odd `p` in `3..=23`) refresh
/// ratio whose implied playback speed lies within `±0.15%` of `1.0`.
pub fn choose_target_ratio(source_fps: f64, refresh_hz: f64) -> Option<(f64, f64)> {
    if !source_fps.is_finite() || !refresh_hz.is_finite() || source_fps <= 1.0 || refresh_hz <= 1.0
    {
        return None;
    }
    let mut best: Option<(f64, f64, f64, bool)> = None; // (abs_err, ratio, speed, is_int)
    for k in 1..=12u32 {
        let ratio = f64::from(k);
        let speed = (refresh_hz / ratio) / source_fps;
        let err = (speed - 1.0).abs();
        if err <= MAX_SNAP_DEV {
            let better = best.is_none_or(|(be, _, _, bi)| {
                err < be - 1e-12 || (!bi && (err - be).abs() <= 1e-12)
            });
            if better {
                best = Some((err, ratio, speed, true));
            }
        }
    }
    for p in (3..=23u32).step_by(2) {
        let ratio = f64::from(p) * 0.5;
        let speed = (refresh_hz / ratio) / source_fps;
        let err = (speed - 1.0).abs();
        if err <= MAX_SNAP_DEV {
            let better = best.is_none_or(
                |(be, _, _, bi)| {
                    if bi { err < be - 1e-12 } else { err < be }
                },
            );
            if better {
                best = Some((err, ratio, speed, false));
            }
        }
    }
    best.map(|(_, ratio, speed, _)| (ratio, speed))
}

fn stats_of(deltas: &VecDeque<u64>) -> Option<(f64, u64, f64)> {
    if deltas.len() < MIN_DELTAS {
        return None;
    }
    let mut sorted: Vec<u64> = deltas.iter().copied().collect();
    sorted.sort_unstable();
    let n = sorted.len();
    let median = sorted[n / 2] as f64;
    let q1 = sorted[n / 4] as f64;
    let q3 = sorted[(n * 3) / 4] as f64;
    let iqr = (q3 - q1).max(0.0) as u64;
    let mean = sorted.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let var = sorted
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n as f64;
    Some((median, iqr, var.sqrt()))
}

pub struct DisplaySync {
    deltas: VecDeque<u64>,
    stamps: VecDeque<(u64, u64)>,
    tick: u64,
    last_actual_ns: Option<u64>,
    off_grid_streak: u32,
    stable_streak: u32,
    vrr_tripped: bool,
    locked: Option<CadenceLock>,
    phase_ns: Option<f64>,
    last_seq: Option<u64>,
    err_integral: f64,
    current_speed: f64,
    reanchors: u64,
}

impl Default for DisplaySync {
    fn default() -> Self {
        Self {
            deltas: VecDeque::with_capacity(WINDOW_CAP),
            stamps: VecDeque::with_capacity(STAMPS_CAP),
            tick: 0,
            last_actual_ns: None,
            off_grid_streak: 0,
            stable_streak: 0,
            vrr_tripped: false,
            locked: None,
            phase_ns: None,
            last_seq: None,
            err_integral: 0.0,
            current_speed: 1.0,
            reanchors: 0,
        }
    }
}

impl DisplaySync {
    pub fn reset(&mut self) {
        let reanchors = self.reanchors;
        *self = Self::default();
        self.reanchors = reanchors;
    }

    pub fn reanchor(&mut self) {
        self.phase_ns = None;
        self.last_seq = None;
        self.err_integral = 0.0;
        self.current_speed = self.locked.map_or(1.0, |l| l.base_speed);
        self.reanchors = self.reanchors.saturating_add(1);
    }

    pub fn reanchors(&self) -> u64 {
        self.reanchors
    }

    pub fn is_locked(&self) -> bool {
        self.locked.is_some()
    }

    pub fn current_speed(&self) -> f64 {
        self.locked.map_or(1.0, |l| l.speed)
    }

    pub fn status(&self) -> Option<CadenceLock> {
        self.locked
    }

    pub fn vrr_tripped(&self) -> bool {
        self.vrr_tripped
    }

    fn unlock(&mut self) {
        self.locked = None;
        self.phase_ns = None;
        self.last_seq = None;
        self.err_integral = 0.0;
        self.current_speed = 1.0;
    }

    fn telescoped_period_ns(&self) -> Option<f64> {
        if self.stamps.len() < MIN_DELTAS {
            return None;
        }
        let (k0, t0) = *self.stamps.front()?;
        let (k1, t1) = *self.stamps.back()?;
        let dk = k1.saturating_sub(k0);
        let dt = t1.saturating_sub(t0);
        if dk < MIN_DELTAS as u64 || dt == 0 {
            return None;
        }
        Some(dt as f64 / dk as f64)
    }

    /// Feeds one trusted per-output scanout timestamp in monotonic nanoseconds.
    pub fn observe_present(&mut self, actual_ns: u64, expected_period_ns: u64) {
        if actual_ns == 0 || expected_period_ns == 0 {
            return;
        }
        let Some(prev) = self.last_actual_ns.replace(actual_ns) else {
            self.stamps.clear();
            self.tick = 0;
            self.stamps.push_back((0, actual_ns));
            return;
        };
        let delta = actual_ns.saturating_sub(prev);
        if delta == 0 || delta > expected_period_ns.saturating_mul(4) {
            self.stamps.clear();
            self.tick = 0;
            self.stamps.push_back((0, actual_ns));
            return;
        }
        if delta.abs_diff(expected_period_ns) > MAX_IQR_NS {
            self.off_grid_streak = self.off_grid_streak.saturating_add(1);
            self.stable_streak = 0;
            if self.off_grid_streak >= VRR_TRIP_COUNT {
                self.vrr_tripped = true;
                self.unlock();
                self.stamps.clear();
                self.tick = 0;
            }
        } else {
            self.off_grid_streak = 0;
            self.stable_streak = self.stable_streak.saturating_add(1);
            if self.vrr_tripped && self.stable_streak >= VRR_RECOVER_COUNT {
                self.vrr_tripped = false;
            }
        }
        if !self.vrr_tripped {
            let kstep = ((delta + expected_period_ns / 2) / expected_period_ns).clamp(1, 4);
            if delta.abs_diff(kstep.saturating_mul(expected_period_ns)) <= MAX_IQR_NS {
                if self.stamps.is_empty() {
                    self.tick = 0;
                    self.stamps.push_back((0, prev));
                }
                self.tick = self.tick.saturating_add(kstep);
                if self.stamps.len() >= STAMPS_CAP {
                    self.stamps.pop_front();
                }
                self.stamps.push_back((self.tick, actual_ns));
            } else {
                self.stamps.clear();
                self.tick = 0;
                self.stamps.push_back((0, actual_ns));
            }
        }
        if self.deltas.len() >= WINDOW_CAP {
            self.deltas.pop_front();
        }
        self.deltas.push_back(delta);
        if let Some((_, iqr, _)) = stats_of(&self.deltas)
            && iqr > MAX_IQR_NS
        {
            self.vrr_tripped = true;
            self.unlock();
            self.stamps.clear();
            self.tick = 0;
        }
    }

    /// Updates lock state and returns `Some((selected_phase_ns, playback_speed))` when locked.
    pub fn step(
        &mut self,
        seq: u64,
        clock_ns: i64,
        inputs: DisplaySyncInputs,
    ) -> Option<(i64, f64)> {
        let eligible = inputs.interp_mode == interp::Mode::Steady
            && inputs.pacing_mode == pacing::Mode::Auto
            && !inputs.vrr
            && inputs.normal_speed
            && !inputs.paused
            && !inputs.stalled
            && inputs.trusted_scanout
            && !self.vrr_tripped
            && inputs.refresh_ns > 0;
        if !eligible {
            self.unlock();
            return None;
        }
        let Some(src_fps) = inputs.source_fps else {
            self.unlock();
            return None;
        };
        let Some((median_ns, iqr_ns, sigma_ns)) = stats_of(&self.deltas) else {
            self.unlock();
            return None;
        };
        if iqr_ns > MAX_IQR_NS || sigma_ns > MAX_SIGMA_NS {
            self.unlock();
            return None;
        }
        let period_ns = self.telescoped_period_ns().unwrap_or(median_ns);
        let refresh_hz = 1e9 / period_ns.max(1.0);
        let (ratio, base_speed) = if let Some(prev) = self.locked {
            let kept_speed = (refresh_hz / prev.ratio) / src_fps;
            if kept_speed.is_finite() && (kept_speed - 1.0).abs() <= MAX_SLEW_DEV {
                (prev.ratio, kept_speed)
            } else {
                let Some(pair) = choose_target_ratio(src_fps, refresh_hz) else {
                    self.unlock();
                    return None;
                };
                self.phase_ns = None;
                self.last_seq = None;
                self.err_integral = 0.0;
                pair
            }
        } else {
            let Some(pair) = choose_target_ratio(src_fps, refresh_hz) else {
                self.unlock();
                return None;
            };
            pair
        };
        let media_step_ns = period_ns * base_speed;
        let clock_f = clock_ns as f64;
        let phase = match (self.phase_ns, self.last_seq) {
            (Some(prev_phase), Some(prev_seq)) if seq == prev_seq.saturating_add(1) => {
                let predicted = prev_phase + media_step_ns;
                if (clock_f - predicted).abs() > REANCHOR_JUMP_NS as f64 {
                    self.reanchors = self.reanchors.saturating_add(1);
                    self.err_integral = 0.0;
                    self.current_speed = base_speed;
                    clock_f
                } else {
                    predicted
                }
            }
            _ => {
                self.err_integral = 0.0;
                self.current_speed = base_speed;
                clock_f
            }
        };
        let err_s = (phase - clock_f) / 1e9;
        self.err_integral = (self.err_integral + err_s * (media_step_ns / 1e9))
            .clamp(-INTEGRAL_CLAMP, INTEGRAL_CLAMP);
        let target_speed = (base_speed + KP * err_s + KI * self.err_integral)
            .clamp(1.0 - MAX_SLEW_DEV, 1.0 + MAX_SLEW_DEV);
        let delta_speed = (target_speed - self.current_speed).clamp(-MAX_RATE_STEP, MAX_RATE_STEP);
        self.current_speed =
            (self.current_speed + delta_speed).clamp(1.0 - MAX_SLEW_DEV, 1.0 + MAX_SLEW_DEV);
        self.phase_ns = Some(phase);
        self.last_seq = Some(seq);
        self.locked = Some(CadenceLock {
            ratio,
            base_speed,
            speed: self.current_speed,
            refresh_hz,
            reanchors: self.reanchors,
        });
        Some((phase.round() as i64, self.current_speed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_inputs(source_fps: f64, refresh_ns: u64) -> DisplaySyncInputs {
        DisplaySyncInputs {
            interp_mode: interp::Mode::Steady,
            pacing_mode: pacing::Mode::Auto,
            vrr: false,
            normal_speed: true,
            paused: false,
            stalled: false,
            trusted_scanout: true,
            source_fps: Some(source_fps),
            refresh_ns,
        }
    }

    fn feed_stable(ds: &mut DisplaySync, period_ns: u64, count: u64) -> u64 {
        let mut t = 1_000_000_000u64;
        ds.observe_present(t, period_ns);
        for _ in 0..count {
            t += period_ns;
            ds.observe_present(t, period_ns);
        }
        t
    }

    #[test]
    fn cadence_ratio_locks_valid_rates_and_rejects_out_of_range() {
        let fps = 24_000.0 / 1001.0;
        let (r60, s60) = choose_target_ratio(fps, 60.0).unwrap();
        assert_eq!(r60, 2.5);
        assert!((s60 - 1.001).abs() < 1e-5);

        let (r120, s120) = choose_target_ratio(fps, 120.0).unwrap();
        assert_eq!(r120, 5.0);
        assert!((s120 - 1.001).abs() < 1e-5);

        let (r144, s144) = choose_target_ratio(fps, 144.0).unwrap();
        assert_eq!(r144, 6.0);
        assert!((s144 - 1.001).abs() < 1e-5);

        // 29.97 @ 164.847 Hz matches 5.5 within ±0.15%.
        let (r165, _) = choose_target_ratio(30_000.0 / 1001.0, 164.847).unwrap();
        assert_eq!(r165, 5.5);

        // Must reject large speedups/slowdowns.
        assert!(choose_target_ratio(fps, 25.0).is_none());
        assert!(choose_target_ratio(24.0, 165.0).is_none());
        assert!(choose_target_ratio(25.0, 60.0).is_none());
    }

    #[test]
    fn only_engages_in_steady_auto_fixed_rate_with_trusted_timestamps() {
        let period = 8_333_333u64;
        let mut ds = DisplaySync::default();
        feed_stable(&mut ds, period, 20);
        let ok = base_inputs(24_000.0 / 1001.0, period);
        assert!(ds.step(1, 0, ok).is_some());
        for bad in [
            DisplaySyncInputs {
                interp_mode: interp::Mode::Off,
                ..ok
            },
            DisplaySyncInputs {
                interp_mode: interp::Mode::Camera,
                ..ok
            },
            DisplaySyncInputs {
                interp_mode: interp::Mode::All,
                ..ok
            },
            DisplaySyncInputs {
                pacing_mode: pacing::Mode::Nearest,
                ..ok
            },
            DisplaySyncInputs { vrr: true, ..ok },
            DisplaySyncInputs {
                normal_speed: false,
                ..ok
            },
            DisplaySyncInputs { paused: true, ..ok },
            DisplaySyncInputs {
                stalled: true,
                ..ok
            },
            DisplaySyncInputs {
                trusted_scanout: false,
                ..ok
            },
        ] {
            assert!(ds.step(2, 0, bad).is_none(), "must stay off for {bad:?}");
            assert_eq!(ds.current_speed(), 1.0);
        }
    }

    #[test]
    fn hidden_vrr_guard_disengages_under_100ms_and_requires_30_stable_presents() {
        let period = 8_333_333u64; // 120 Hz (8.33 ms/present)
        let mut ds = DisplaySync::default();
        let mut t = feed_stable(&mut ds, period, 20);
        let inputs = base_inputs(24_000.0 / 1001.0, period);
        assert!(ds.step(1, 0, inputs).is_some());
        // 3 consecutive off-grid presents (> 0.5 ms) = 25 ms << 100 ms.
        for _ in 0..3 {
            t += period + 900_000;
            ds.observe_present(t, period);
        }
        assert!(ds.vrr_tripped());
        assert!(!ds.is_locked());
        assert_eq!(ds.current_speed(), 1.0);
        // 29 stable presents keep it disarmed.
        for _ in 0..29 {
            t += period;
            ds.observe_present(t, period);
        }
        assert!(ds.vrr_tripped());
        // 30th stable present re-arms.
        t += period;
        ds.observe_present(t, period);
        assert!(!ds.vrr_tripped());
        assert!(ds.step(2, 0, inputs).is_some());
    }

    #[test]
    fn one_hour_closed_loop_simulation_keeps_drift_under_1ms_and_reanchors_on_jump() {
        let period = 8_333_333u64; // 120 Hz
        let src_fps = 24_000.0 / 1001.0;
        let mut ds = DisplaySync::default();
        feed_stable(&mut ds, period, 24);
        let inputs = base_inputs(src_fps, period);
        let mut media_ns = 0.0f64;
        let mut seq = 1u64;
        let total_refreshes = 3600u64 * 120;
        let mut max_err_ns = 0u64;
        let mut final_speed = 1.0;
        let mut sample_phases = Vec::new();
        for _ in 0..total_refreshes {
            let (phase, speed) = ds.step(seq, media_ns.round() as i64, inputs).unwrap();
            let err = (phase - media_ns.round() as i64).unsigned_abs();
            if seq > 240 {
                max_err_ns = max_err_ns.max(err);
            }
            if (1000..=1005).contains(&seq) {
                sample_phases.push(phase);
            }
            final_speed = speed;
            media_ns += period as f64 * speed;
            seq += 1;
        }
        assert_eq!(ds.reanchors(), 0);
        assert!(
            (final_speed - 1.001).abs() < 1e-5,
            "expected locked speed ~1.001, got {final_speed}"
        );
        let five_step_ns = (sample_phases[5] - sample_phases[0]) as f64;
        let expected_frame_ns = 1e9 / src_fps;
        assert!(
            (five_step_ns - expected_frame_ns).abs() <= 1_000.0,
            "5 refreshes advanced {five_step_ns} ns vs expected {expected_frame_ns} ns"
        );
        assert!(
            max_err_ns <= 1_000_000,
            "1h max |drift| {} ns exceeds 1 ms",
            max_err_ns
        );
        // Jump > 20 ms forces a clean reanchor.
        let jumped = media_ns.round() as i64 + 35_000_000;
        let (re_phase, _) = ds.step(seq, jumped, inputs).unwrap();
        assert_eq!(ds.reanchors(), 1);
        assert_eq!(re_phase, jumped);
    }

    #[test]
    fn jittery_fixed_rate_deltas_stay_locked_without_flapping() {
        let period = 8_333_333u64; // 120 Hz
        let src_fps = 24_000.0 / 1001.0;
        let mut ds = DisplaySync::default();
        let inputs = base_inputs(src_fps, period);
        let mut prev_actual = 1_000_000_000u64;
        ds.observe_present(prev_actual, period);
        let mut clock_ns = 0.0f64;
        let mut speed = 1.0f64;
        let mut locks = 0u32;
        let mut unlocks = 0u32;
        let mut was_locked = false;
        let mut max_err_ns = 0u64;
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for seq in 1u64..=500 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let jitter = ((state >> 32) as i64 % 70_001) - 35_000; // ±35 µs
            let actual = (1_000_000_000i64 + (seq as i64) * (period as i64) + jitter) as u64;
            let actual_dt = actual - prev_actual;
            prev_actual = actual;
            ds.observe_present(actual, period);
            clock_ns += actual_dt as f64 * speed;
            if let Some((phase, next_speed)) = ds.step(seq, clock_ns.round() as i64, inputs) {
                if !was_locked {
                    locks += 1;
                    was_locked = true;
                }
                let err = (phase - clock_ns.round() as i64).unsigned_abs();
                max_err_ns = max_err_ns.max(err);
                speed = next_speed;
            } else {
                if was_locked {
                    unlocks += 1;
                    was_locked = false;
                }
                speed = 1.0;
            }
        }
        assert_eq!(locks, 1, "expected exactly 1 lock, got {locks}");
        assert_eq!(unlocks, 0, "expected 0 unlocks, got {unlocks}");
        assert_eq!(ds.reanchors(), 0);
        assert!(
            max_err_ns <= 1_500_000,
            "max |phase - clock| {max_err_ns} ns exceeds 1.5 ms"
        );
    }
}
