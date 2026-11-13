//! The camera's even path through the measured positions of distinct pictures.
//!
//! A pan drawn or shot with uneven steps (4.7, 4.7, 6.3, 9.5 px) keeps its unevenness when the
//! in-between pictures follow the file's times. Here the camera position of each distinct picture
//! (the running sum of the pair motions) gets a local weighted straight line, and each shown instant
//! asks for the line's position: `shift` is how far that is from the file-time position.
use std::collections::VecDeque;

/// Time each side of the instant that shapes the line: about four pictures at 24 per second.
/// Fixed in time so the line moves continuously as the instant moves.
const REACH_NS: f64 = 210e6;
const KEEP: usize = 24;

#[derive(Default)]
pub struct CameraPath {
    /// Time, camera position and shot of each distinct picture.
    points: VecDeque<(i64, [f64; 2], u64)>,
    shot: u64,
}

impl CameraPath {
    pub fn reset(&mut self) {
        self.points.clear();
    }
    /// A distinct picture at `pts_ns`; `step` is the camera motion from the previous one (source
    /// pixels), `None` after a cut or at the start: a new shot starts its own path.
    /// The shot that ends keeps its points: its last pictures are still to be shown when the cut is
    /// pushed, four pictures ahead.
    pub fn push(&mut self, pts_ns: i64, step: Option<[f32; 2]>) {
        match (step, self.points.back()) {
            (Some(s), Some(&(t, p, shot))) if pts_ns > t => self
                .points
                .push_back((pts_ns, [p[0] + s[0] as f64, p[1] + s[1] as f64], shot)),
            (_, last) => {
                if last.is_some_and(|&(t, ..)| pts_ns <= t) {
                    self.points.clear();
                }
                self.shot += 1;
                self.points.push_back((pts_ns, [0.0; 2], self.shot));
            }
        }
        while self.points.len() > KEEP {
            self.points.pop_front();
        }
    }
    /// How far the even path is from the file-time position at `t_ns`, between the distinct pictures
    /// `a_pts` and `b_pts` (source pixels). Zero when either picture is not on the path.
    pub fn shift(&self, a_pts: i64, b_pts: i64, t_ns: i64) -> [f32; 2] {
        let find = |t| self.points.iter().position(|&(p, ..)| p == t);
        let (Some(ia), Some(ib)) = (find(a_pts), find(b_pts)) else {
            return [0.0; 2];
        };
        let shot = self.points[ia].2;
        if ib != ia + 1 || self.points[ib].2 != shot {
            return [0.0; 2];
        }
        let (pa, pb) = (self.points[ia].1, self.points[ib].1);
        // The step into a: a picture that arrived still (a shot's first, or before the camera starts)
        // stays where it is drawn.
        let before = ia
            .checked_sub(1)
            .map(|i| self.points[i])
            .filter(|p| p.2 == shot)
            .map_or(0.0, |(_, p, _)| (pa[0] - p[0]).hypot(pa[1] - p[1]));
        let alpha = ((t_ns - a_pts) as f64 / (b_pts - a_pts) as f64).clamp(0.0, 1.0);
        let file = [
            pa[0] + alpha * (pb[0] - pa[0]),
            pa[1] + alpha * (pb[1] - pa[1]),
        ];
        let reach = REACH_NS.max(1.5 * (b_pts - a_pts) as f64);
        let window: Vec<_> = self
            .points
            .iter()
            .filter(|(p, _, s)| *s == shot && ((p - t_ns) as f64).abs() < reach)
            .collect();
        // Tricube-weighted least squares for a straight line in time.
        let (mut sw, mut st, mut stt) = (0.0, 0.0, 0.0);
        let (mut sp, mut stp) = ([0.0; 2], [0.0; 2]);
        for (p, pos, _) in window {
            let d = (*p - t_ns) as f64 / reach;
            let w = (1.0 - d.abs().powi(3)).powi(3);
            let x = d;
            sw += w;
            st += w * x;
            stt += w * x * x;
            for k in 0..2 {
                sp[k] += w * pos[k];
                stp[k] += w * x * pos[k];
            }
        }
        let det = sw * stt - st * st;
        let mut out = [0.0f32; 2];
        // Up to one camera step (half a picture each way, the file's own unevenness reaches ±19 ms),
        // the smaller of the steps into and out of a.
        let limit = (pb[0] - pa[0]).hypot(pb[1] - pa[1]).min(before);
        for k in 0..2 {
            // The line at d = 0 (the instant itself).
            let at = if det.abs() < 1e-12 {
                sp[k] / sw
            } else {
                (stt * sp[k] - st * stp[k]) / det
            };
            out[k] = (at - file[k]) as f32;
        }
        // Never further than that from the file: acceleration and shot changes win.
        let len = (out[0] as f64).hypot(out[1] as f64);
        if len > limit {
            let k = if len > 0.0 { limit / len } else { 0.0 };
            out = [(out[0] as f64 * k) as f32, (out[1] as f64 * k) as f32];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const STEP: i64 = 41_708_333;
    const REFRESH: i64 = 6_066_232;

    /// Shown positions at every refresh across a pan with the Bokurano 18 cadence of steps.
    fn shown(steps: &[f32]) -> Vec<f64> {
        let mut path = CameraPath::default();
        let mut pos = vec![0.0f64];
        for (k, s) in steps.iter().enumerate() {
            pos.push(pos[k] + *s as f64);
        }
        path.push(0, None);
        let mut pushed = 0;
        let mut out = Vec::new();
        let mut t = 0;
        while t < steps.len() as i64 * STEP {
            let k = (t / STEP) as usize;
            // The player knows four pictures ahead.
            while pushed < (k + 5).min(steps.len()) {
                pushed += 1;
                path.push(pushed as i64 * STEP, Some([0.0, steps[pushed - 1]]));
            }
            let (a, b) = (k as i64 * STEP, (k as i64 + 1) * STEP);
            let alpha = (t - a) as f64 / STEP as f64;
            let file = pos[k] + alpha * (pos[k + 1] - pos[k]);
            out.push(file + path.shift(a, b, t)[1] as f64);
            t += REFRESH;
        }
        out
    }

    #[test]
    fn uneven_pan_steps_become_an_even_glide() {
        let cadence = [2.35, 2.35, 3.15, 4.75];
        let steps: Vec<f32> = cadence.iter().cycle().take(40).copied().collect();
        let p = shown(&steps);
        // Inside the pan (away from the ends, where the line has one side only).
        let inner: Vec<f64> = p
            .windows(2)
            .map(|w| w[1] - w[0])
            .skip(60)
            .take(p.len() - 160)
            .collect();
        let mean = inner.iter().sum::<f64>() / inner.len() as f64;
        let spread = inner.iter().map(|d| (d - mean).abs()).fold(0.0, f64::max) / mean;
        // File-time in-betweens alone would swing ±34 %.
        assert!(
            spread <= 0.05,
            "per-refresh step varies {:.1} %",
            spread * 100.0
        );
    }

    #[test]
    fn still_camera_and_steady_pans_need_no_correction() {
        let mut path = CameraPath::default();
        for k in 0..12 {
            path.push(k * STEP, (k > 0).then_some([0.0, 0.0]));
        }
        assert_eq!(
            path.shift(5 * STEP, 6 * STEP, 5 * STEP + STEP / 3),
            [0.0, 0.0]
        );
        let mut path = CameraPath::default();
        for k in 0..12 {
            path.push(k * STEP, (k > 0).then_some([3.0, -1.0]));
        }
        let s = path.shift(5 * STEP, 6 * STEP, 5 * STEP + STEP / 3);
        assert!(s[0].abs() < 1e-3 && s[1].abs() < 1e-3, "{s:?}");
    }

    #[test]
    fn a_cut_starts_a_new_path_and_the_correction_stays_within_a_step() {
        let mut path = CameraPath::default();
        for k in 0..6 {
            path.push(k * STEP, (k > 0).then_some([0.0, 0.0]));
        }
        // The camera starts moving fast: the line lags, the bound keeps it near the file.
        for k in 6..10 {
            path.push(k * STEP, Some([0.0, 20.0]));
        }
        let s = path.shift(6 * STEP, 7 * STEP, 6 * STEP + STEP / 2);
        assert!(s[1].abs() <= 20.0 + 1e-3, "{s:?}");
        // The last still picture stays put although the line already leans into the move.
        assert_eq!(path.shift(5 * STEP, 6 * STEP, 5 * STEP), [0.0, 0.0]);
        let before = path.shift(8 * STEP, 9 * STEP, 8 * STEP + STEP / 2);
        assert_ne!(before, [0.0, 0.0]);
        path.push(10 * STEP, None);
        path.push(11 * STEP, Some([5.0, 0.0]));
        // The cut is known pictures ahead: the shot's last pictures keep their correction.
        assert_eq!(path.shift(8 * STEP, 9 * STEP, 8 * STEP + STEP / 2), before);
        assert_eq!(path.shift(9 * STEP, 10 * STEP, 9 * STEP + 1), [0.0, 0.0]);
        let s = path.shift(10 * STEP, 11 * STEP, 10 * STEP + STEP / 2);
        assert!(s[0].abs() < 1e-3, "{s:?}");
    }
}
