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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LockKind {
    #[default]
    Snap,
    Fractional,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CadenceLock {
    pub kind: LockKind,
    pub ratio: f64,
    pub base_speed: f64,
    pub speed: f64,
    pub refresh_hz: f64,
    pub period_ns: f64,
    pub reanchors: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StepResult {
    pub phase_ns: i64,
    pub media_step_ns: f64,
    pub speed: f64,
    pub lock: CadenceLock,
}

/// Exact temporal box-area overlap weight for frame `B` starting at `boundary_ns` inside the
/// VBlank exposure window `[t0_ns, t1_ns)`.
pub fn oversample_weight(t0_ns: f64, t1_ns: f64, boundary_ns: f64) -> f32 {
    if !t0_ns.is_finite()
        || !t1_ns.is_finite()
        || !boundary_ns.is_finite()
        || t1_ns <= t0_ns
        || boundary_ns >= t1_ns
    {
        return 0.0;
    }
    if boundary_ns <= t0_ns {
        return 1.0;
    }
    let w = ((t1_ns - boundary_ns) / (t1_ns - t0_ns)) as f32;
    if w <= 1e-3 {
        0.0
    } else if w >= 0.999 {
        1.0
    } else {
        w
    }
}

/// De-quantizes 1 ms Matroska PTS timestamps onto a smooth frame grid (matching `PaceClock::even`).
#[derive(Clone, Debug, Default)]
pub struct EvenPtsTracker {
    anchor_ns: Option<f64>,
    step_ns: f64,
    last_even_ns: Option<f64>,
}

impl EvenPtsTracker {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Maps a raw source timestamp `pts_ns` onto the smooth `step_ns` grid if within 2 ms;
    /// otherwise re-anchors (seek, gap, cut, or VFR cadence change).
    pub fn map(&mut self, pts_ns: i64, step_ns: f64) -> f64 {
        let raw = pts_ns as f64;
        if !step_ns.is_finite() || step_ns <= 1e6 {
            self.anchor_ns = Some(raw);
            self.step_ns = 0.0;
            self.last_even_ns = Some(raw);
            return raw;
        }
        let (Some(anchor), true) = (self.anchor_ns, (self.step_ns - step_ns).abs() <= 50_000.0)
        else {
            self.anchor_ns = Some(raw);
            self.step_ns = step_ns;
            self.last_even_ns = Some(raw);
            return raw;
        };
        let n = ((raw - anchor) / step_ns).round();
        let grid = anchor + n * step_ns;
        if (raw - grid).abs() <= 2_000_000.0 && n >= 0.0 {
            self.last_even_ns = Some(grid);
            grid
        } else {
            self.anchor_ns = Some(raw);
            self.step_ns = step_ns;
            self.last_even_ns = Some(raw);
            raw
        }
    }

    /// Non-mutating lookup for an upcoming frame timestamp (`pending.front()`).
    pub fn peek(&self, pts_ns: i64, step_ns: f64) -> f64 {
        let raw = pts_ns as f64;
        let Some(anchor) = self.anchor_ns else {
            return raw;
        };
        if !step_ns.is_finite() || step_ns <= 1e6 || (self.step_ns - step_ns).abs() > 50_000.0 {
            return raw;
        }
        let n = ((raw - anchor) / step_ns).round();
        let grid = anchor + n * step_ns;
        if (raw - grid).abs() <= 2_000_000.0 && n >= 0.0 {
            grid
        } else {
            raw
        }
    }
}

/// Rolling post-dedup frame step estimator for live VFR and `cadence-dedup=auto` playback.
#[derive(Clone, Debug, Default)]
pub struct LiveStepTracker {
    last_pts_ns: Option<i64>,
    deltas: VecDeque<u64>,
}

impl LiveStepTracker {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records the timestamp of a newly displayed source frame.
    pub fn observe(&mut self, pts_ns: i64) {
        if let Some(prev) = self.last_pts_ns.replace(pts_ns) {
            let dt = pts_ns.saturating_sub(prev);
            if (1_000_000..=200_000_000).contains(&dt) {
                if self.deltas.len() >= 16 {
                    self.deltas.pop_front();
                }
                self.deltas.push_back(dt as u64);
            }
        }
    }

    /// Returns the median frame step in nanoseconds once at least 8 deltas agree (`IQR < 2 ms`).
    pub fn median_step_ns(&self) -> Option<u64> {
        if self.deltas.len() < 8 {
            return None;
        }
        let mut sorted: Vec<u64> = self.deltas.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        let q1 = sorted[n / 4];
        let q3 = sorted[(n * 3) / 4];
        if q3.saturating_sub(q1) >= 2_000_000 {
            return None;
        }
        Some(sorted[n / 2])
    }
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
        let kstep = ((delta + expected_period_ns / 2) / expected_period_ns).clamp(1, 4);
        let expected_span = kstep.saturating_mul(expected_period_ns);
        let residual = delta.abs_diff(expected_span);
        let norm_delta = (delta + kstep / 2) / kstep;
        if residual > MAX_IQR_NS {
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
            if residual <= MAX_IQR_NS {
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
        // Push the period-normalized delta when on-grid so a single missed VBlank (`2*T`)
        // never blows up `sigma` and unlocks `DisplaySync` for 32 presents.
        self.deltas.push_back(if residual <= MAX_IQR_NS {
            norm_delta
        } else {
            delta
        });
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
        self.step_window(seq, clock_ns, inputs, None, false)
            .map(|r| (r.phase_ns, r.speed))
    }

    /// Updates lock state across both `Snap` (integer/half-integer within `±0.15%`) and universal
    /// `Fractional` (`1.000×` VBlank PLL anywhere else), returning the full exposure window.
    pub fn step_window(
        &mut self,
        seq: u64,
        clock_ns: i64,
        inputs: DisplaySyncInputs,
        anchor_frame_ns: Option<i64>,
        oversample_on: bool,
    ) -> Option<StepResult> {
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
        let frac_ratio = refresh_hz / src_fps;
        let mut reanchor_phase = false;
        let (kind, ratio, base_speed) = match self.locked {
            Some(prev) if prev.kind == LockKind::Snap => {
                let kept_speed = (refresh_hz / prev.ratio) / src_fps;
                if kept_speed.is_finite() && (kept_speed - 1.0).abs() <= MAX_SLEW_DEV {
                    (LockKind::Snap, prev.ratio, kept_speed)
                } else if let Some((r, s)) = choose_target_ratio(src_fps, refresh_hz) {
                    reanchor_phase = true;
                    (LockKind::Snap, r, s)
                } else {
                    reanchor_phase = true;
                    (LockKind::Fractional, frac_ratio, 1.0)
                }
            }
            Some(_) => {
                if let Some((r, s)) = choose_target_ratio(src_fps, refresh_hz) {
                    reanchor_phase = true;
                    (LockKind::Snap, r, s)
                } else {
                    (LockKind::Fractional, frac_ratio, 1.0)
                }
            }
            None => {
                if let Some((r, s)) = choose_target_ratio(src_fps, refresh_hz) {
                    (LockKind::Snap, r, s)
                } else {
                    (LockKind::Fractional, frac_ratio, 1.0)
                }
            }
        };
        if reanchor_phase {
            self.phase_ns = None;
            self.last_seq = None;
            self.err_integral = 0.0;
        }
        let media_step_ns = period_ns * base_speed;
        let clock_f = clock_ns as f64;
        let initial_anchor = |clock_f: f64| -> f64 {
            if kind == LockKind::Snap
                && let Some(even_a) = anchor_frame_ns
            {
                let a_f = even_a as f64;
                let frac_r = (ratio - ratio.round()).abs();
                let target = if frac_r > 0.25 && !oversample_on {
                    // Offset slightly past the boundary so half-integer 3:2 never sits on a tie.
                    a_f + 0.1 * media_step_ns
                } else {
                    a_f
                };
                if (target - clock_f).abs() <= REANCHOR_JUMP_NS as f64 {
                    return target;
                }
            }
            clock_f
        };
        let phase = match (self.phase_ns, self.last_seq) {
            (Some(prev_phase), Some(prev_seq)) if seq == prev_seq.saturating_add(1) => {
                let predicted = prev_phase + media_step_ns;
                if (clock_f - predicted).abs() > REANCHOR_JUMP_NS as f64 {
                    self.reanchors = self.reanchors.saturating_add(1);
                    self.err_integral = 0.0;
                    self.current_speed = base_speed;
                    initial_anchor(clock_f)
                } else {
                    predicted
                }
            }
            _ => {
                self.err_integral = 0.0;
                self.current_speed = base_speed;
                initial_anchor(clock_f)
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
        let lock = CadenceLock {
            kind,
            ratio,
            base_speed,
            speed: self.current_speed,
            refresh_hz,
            period_ns,
            reanchors: self.reanchors,
        };
        self.locked = Some(lock);
        Some(StepResult {
            phase_ns: phase.round() as i64,
            media_step_ns,
            speed: self.current_speed,
            lock,
        })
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

    #[test]
    fn fractional_lock_engages_at_164_847hz_and_25fps_with_zero_reanchors() {
        let period = (1e9 / 164.847_f64).round() as u64;
        let src_fps = 24_000.0 / 1001.0;
        let mut ds = DisplaySync::default();
        feed_stable(&mut ds, period, 24);
        let inputs = base_inputs(src_fps, period);
        let mut media_ns = 0.0f64;
        let mut max_err_ns = 0u64;
        let mut seen_blends = 0u32;
        let mut last_kind = LockKind::Snap;
        let frame_ns = 1e9 / src_fps;
        for seq in 1u64..=1000 {
            let res = ds
                .step_window(seq, media_ns.round() as i64, inputs, None, true)
                .expect("fractional lock must engage at 164.847 Hz");
            last_kind = res.lock.kind;
            assert!((res.lock.base_speed - 1.0).abs() < 1e-12);
            let t0 = res.phase_ns as f64;
            let t1 = t0 + res.media_step_ns;
            let next_boundary = ((t0 / frame_ns).floor() + 1.0) * frame_ns;
            let w = oversample_weight(t0, t1, next_boundary);
            if w > 0.0 && w < 1.0 {
                seen_blends += 1;
            }
            if seq > 240 {
                max_err_ns =
                    max_err_ns.max((res.phase_ns - media_ns.round() as i64).unsigned_abs());
            }
            media_ns += period as f64 * res.speed;
        }
        assert_eq!(last_kind, LockKind::Fractional);
        assert_eq!(ds.reanchors(), 0);
        assert!(max_err_ns <= 1_000_000, "drift {max_err_ns} ns > 1 ms");
        assert!(
            (110..=180).contains(&seen_blends),
            "expected ~145 boundary blends in 1000 VBlanks, got {seen_blends}"
        );

        // 25 fps @ 60 Hz also locks fractionally at 1.000x.
        let mut ds25 = DisplaySync::default();
        feed_stable(&mut ds25, 16_666_667, 24);
        let r25 = ds25
            .step_window(1, 0, base_inputs(25.0, 16_666_667), None, true)
            .expect("25 fps @ 60 Hz must lock fractionally");
        assert_eq!(r25.lock.kind, LockKind::Fractional);
        assert!((r25.lock.base_speed - 1.0).abs() < 1e-12);
    }

    #[test]
    fn single_missed_vblank_keeps_lock_and_does_not_trip_vrr() {
        let period = 6_066_231u64; // 164.847 Hz
        let mut ds = DisplaySync::default();
        let mut t = feed_stable(&mut ds, period, 24);
        let inputs = base_inputs(24_000.0 / 1001.0, period);
        assert!(ds.step(1, 0, inputs).is_some());
        // Simulate a single compositor drop (2*T).
        t += period * 2;
        ds.observe_present(t, period);
        assert!(!ds.vrr_tripped());
        assert!(ds.step(2, period as i64 * 2, inputs).is_some());
        // Simulate 3 consecutive missed VBlanks (still on-grid at 2*T).
        for i in 0..3u64 {
            t += period * 2;
            ds.observe_present(t, period);
            assert!(!ds.vrr_tripped());
            assert!(
                ds.step(3 + i, (period as i64) * (4 + 2 * i as i64), inputs)
                    .is_some()
            );
        }
    }

    #[test]
    fn even_pts_tracker_and_live_step_stabilize_mkv_1ms_jitter() {
        let mut even = EvenPtsTracker::default();
        let step_ns = 1e9 / (24_000.0 / 1001.0);
        let mut live = LiveStepTracker::default();
        for i in 0..20i64 {
            let raw_ms = (i as f64 * step_ns / 1e6).round() as i64;
            let raw_ns = raw_ms * 1_000_000;
            let mapped = even.map(raw_ns, step_ns);
            assert!((mapped - i as f64 * step_ns).abs() < 1.0);
            live.observe(raw_ns);
        }
        let med = live.median_step_ns().expect("median ready");
        assert!((med as f64 - step_ns).abs() <= 1_000_000.0);
        // Oversample boundaries
        assert_eq!(oversample_weight(0.0, 10.0, 10.0), 0.0);
        assert_eq!(oversample_weight(0.0, 10.0, 0.0), 1.0);
        assert!((oversample_weight(0.0, 10.0, 5.0) - 0.5).abs() < 1e-6);
        assert_eq!(oversample_weight(0.0, 10.0, 9.995), 0.0);
        assert_eq!(oversample_weight(0.0, 10.0, 0.005), 1.0);
    }

    #[test]
    fn snap_half_integer_anchors_cleanly_with_and_without_oversample() {
        let period = 16_666_667u64; // 60 Hz
        let fps = 24_000.0 / 1001.0;
        let step_ns = 1e9 / fps;
        let mut ds_on = DisplaySync::default();
        feed_stable(&mut ds_on, period, 24);
        let r_on = ds_on
            .step_window(1, 5_000_000, base_inputs(fps, period), Some(0), true)
            .unwrap();
        assert_eq!(r_on.lock.kind, LockKind::Snap);
        assert_eq!(r_on.phase_ns, 0);
        // At 60 Hz (2.5x), 3rd VBlank crosses frame 1 at exactly 0.5 weight.
        let t0 = r_on.phase_ns as f64 + 2.0 * r_on.media_step_ns;
        let t1 = t0 + r_on.media_step_ns;
        assert!((oversample_weight(t0, t1, step_ns) - 0.5).abs() < 0.005);

        let mut ds_off = DisplaySync::default();
        feed_stable(&mut ds_off, period, 24);
        let r_off = ds_off
            .step_window(1, 5_000_000, base_inputs(fps, period), Some(0), false)
            .unwrap();
        assert!(r_off.phase_ns > 1_000_000, "offset avoids boundary tie");
    }
}
