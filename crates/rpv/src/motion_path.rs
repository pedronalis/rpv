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
/// Steps under this (source pixels) have no direction: the measure's own noise.
const SHAKE_STEP: f64 = 0.25;
/// A shot with fewer pictures than this is a flash or a cycle of drawings, not a camera move.
const BRIEF: usize = 5;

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
            (Some(s), Some(&(t, p, shot))) if pts_ns > t => {
                self.points
                    .push_back((pts_ns, [p[0] + s[0] as f64, p[1] + s[1] as f64], shot))
            }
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
    /// Whether the shot of the picture at `a_pts` is known to have ended with fewer than [`BRIEF`]
    /// pictures (drawings swapped every few pictures over a moving camera): gliding between some of
    /// them and not others would stutter, so the caller shows them as drawn.
    pub fn brief(&self, a_pts: i64) -> bool {
        let Some(&(_, _, shot)) = self.points.iter().find(|p| p.0 == a_pts) else {
            return false;
        };
        let ended = self.points.back().is_some_and(|p| p.2 != shot);
        ended && self.points.iter().filter(|p| p.2 == shot).count() < BRIEF
    }
    /// How far the even path is from the file-time position at `t_ns`, between the distinct pictures
    /// `a_pts` and `b_pts` (source pixels). Zero when either picture is not on the path.
    /// With `keep_shake`, an axis whose steps go back and forth around the pair (a shake drawn on
    /// purpose) is neither evened nor glided: the correction undoes the in-between motion there, so
    /// each picture shows where it was drawn and the shake keeps its beat.
    pub fn shift(&self, a_pts: i64, b_pts: i64, t_ns: i64, keep_shake: bool) -> [f32; 2] {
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
        // In the steps the in-between picture uses, so both pick the same nearer picture.
        let alpha = ((t_ns - a_pts) as f64 / (b_pts - a_pts) as f64).clamp(0.0, 1.0);
        let alpha = (alpha * 4096.0).round() / 4096.0;
        let file = [
            pa[0] + alpha * (pb[0] - pa[0]),
            pa[1] + alpha * (pb[1] - pa[1]),
        ];
        let reach = REACH_NS.max(1.5 * (b_pts - a_pts) as f64);
        // Judged around the middle of the pair, so the answer holds for the whole pair.
        let shakes = |k: usize| {
            let mid = (a_pts + b_pts) / 2;
            let near: Vec<f64> = self
                .points
                .iter()
                .filter(|(p, _, s)| *s == shot && ((p - mid) as f64).abs() < reach)
                .map(|p| p.1[k])
                .collect();
            let (mut turns, mut last) = (0, 0.0);
            for d in near.windows(2).map(|w| w[1] - w[0]) {
                if d.abs() >= SHAKE_STEP {
                    turns += usize::from(last * d < 0.0);
                    last = d;
                }
            }
            keep_shake && turns >= 2
        };
        let shake = [shakes(0), shakes(1)];
        let window: Vec<_> = self
            .points
            .iter()
            .filter(|(p, _, s)| *s == shot && ((p - t_ns) as f64).abs() < reach)
            .collect();
        // Tricube-weighted least squares for a parabola in time: a straight line lags a camera that
        // speeds up or brakes (24 px behind on a braking Mushoku pan), a parabola follows it.
        let (mut sw, mut sy) = ([0.0f64; 5], [[0.0f64; 3]; 2]);
        for (p, pos, _) in window {
            let d = (*p - t_ns) as f64 / reach;
            let w = (1.0 - d.abs().powi(3)).powi(3);
            for (i, m) in sw.iter_mut().enumerate() {
                *m += w * d.powi(i as i32);
            }
            for k in 0..2 {
                for i in 0..3 {
                    sy[k][i] += w * d.powi(i as i32) * pos[k];
                }
            }
        }
        let det3 = |c: [[f64; 3]; 3]| {
            c[0][0] * (c[1][1] * c[2][2] - c[1][2] * c[2][1])
                - c[0][1] * (c[1][0] * c[2][2] - c[1][2] * c[2][0])
                + c[0][2] * (c[1][0] * c[2][1] - c[1][1] * c[2][0])
        };
        let normal = [
            [sw[0], sw[1], sw[2]],
            [sw[1], sw[2], sw[3]],
            [sw[2], sw[3], sw[4]],
        ];
        let det = det3(normal);
        let det2 = sw[0] * sw[2] - sw[1] * sw[1];
        let mut out = [0.0f32; 2];
        // Up to one camera step (half a picture each way, the file's own unevenness reaches ±19 ms),
        // the smaller of the steps into and out of a.
        let limit = (pb[0] - pa[0]).hypot(pb[1] - pa[1]).min(before);
        for k in (0..2).filter(|&k| !shake[k]) {
            // The curve at d = 0 (the instant itself); fewer than three pictures: a line, or their mean.
            let at = if det.abs() > 1e-12 {
                let mut c = normal;
                for (row, y) in c.iter_mut().zip(sy[k]) {
                    row[0] = y;
                }
                det3(c) / det
            } else if det2.abs() > 1e-12 {
                (sw[2] * sy[k][0] - sw[1] * sy[k][1]) / det2
            } else {
                sy[k][0] / sw[0]
            };
            out[k] = (at - file[k]) as f32;
        }
        // Never further than that from the file: acceleration and shot changes win.
        let len = (out[0] as f64).hypot(out[1] as f64);
        if len > limit {
            let k = if len > 0.0 { limit / len } else { 0.0 };
            out = [(out[0] as f64 * k) as f32, (out[1] as f64 * k) as f32];
        }
        for k in (0..2).filter(|&k| shake[k]) {
            // The nearer picture, back where it was drawn.
            let step = pb[k] - pa[k];
            out[k] = (if alpha > 0.5 { 1.0 - alpha } else { -alpha } * step) as f32;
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
            out.push(file + path.shift(a, b, t, true)[1] as f64);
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

    /// Mushoku 2 at 16:52: the camera brakes from 77 to 6 px a picture. The correction stays a few
    /// pixels, so the picture does not jump and bare its edge.
    #[test]
    fn a_braking_pan_keeps_the_correction_small() {
        let steps = [
            77.5, 75.5, 71.4, 63.8, 51.5, 41.5, 31.0, 22.0, 14.0, 8.0, 4.0, 2.0,
        ];
        let mut path = CameraPath::default();
        path.push(0, None);
        for (k, s) in steps.iter().enumerate() {
            path.push((k as i64 + 1) * STEP, Some([0.0, *s]));
        }
        for k in 1..steps.len() as i64 - 1 {
            for t in [k * STEP, k * STEP + STEP / 2] {
                let s = path.shift(k * STEP, (k + 1) * STEP, t, true);
                assert!(s[1].abs() < 4.0, "picture {k}: {s:?}");
            }
        }
    }

    #[test]
    fn still_camera_and_steady_pans_need_no_correction() {
        let mut path = CameraPath::default();
        for k in 0..12 {
            path.push(k * STEP, (k > 0).then_some([0.0, 0.0]));
        }
        assert_eq!(
            path.shift(5 * STEP, 6 * STEP, 5 * STEP + STEP / 3, true),
            [0.0, 0.0]
        );
        let mut path = CameraPath::default();
        for k in 0..12 {
            path.push(k * STEP, (k > 0).then_some([3.0, -1.0]));
        }
        let s = path.shift(5 * STEP, 6 * STEP, 5 * STEP + STEP / 3, true);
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
        let s = path.shift(6 * STEP, 7 * STEP, 6 * STEP + STEP / 2, true);
        assert!(s[1].abs() <= 20.0 + 1e-3, "{s:?}");
        // The last still picture stays put although the line already leans into the move.
        assert_eq!(path.shift(5 * STEP, 6 * STEP, 5 * STEP, true), [0.0, 0.0]);
        let before = path.shift(8 * STEP, 9 * STEP, 8 * STEP + STEP / 2, true);
        assert_ne!(before, [0.0, 0.0]);
        path.push(10 * STEP, None);
        path.push(11 * STEP, Some([5.0, 0.0]));
        // The cut is known pictures ahead: the shot's last pictures keep their correction.
        assert_eq!(
            path.shift(8 * STEP, 9 * STEP, 8 * STEP + STEP / 2, true),
            before
        );
        assert_eq!(
            path.shift(9 * STEP, 10 * STEP, 9 * STEP + 1, true),
            [0.0, 0.0]
        );
        let s = path.shift(10 * STEP, 11 * STEP, 10 * STEP + STEP / 2, true);
        assert!(s[0].abs() < 1e-3, "{s:?}");
    }

    /// The ground shake of Bokurano 18 at 20:16: a pan of about 6 px a picture sideways while the
    /// picture jumps up and down by 1 px.
    #[test]
    fn a_drawn_shake_keeps_its_beat_while_the_travel_is_evened() {
        let mut path = CameraPath::default();
        path.push(0, None);
        let step = |k: i64| [[5.0, 7.0][(k % 2) as usize], [1.0, -1.0][(k % 2) as usize]];
        for k in 1..16 {
            path.push(k * STEP, Some(step(k)));
        }
        let (a, b) = (8 * STEP, 9 * STEP);
        for (t, alpha) in [(a + STEP / 4, 0.25f32), (a + 3 * STEP / 4, 0.75)] {
            let s = path.shift(a, b, t, true);
            // Shown height = drawn height of the nearer picture: the glide (alpha * step) undone.
            let nearer = if alpha > 0.5 { 1.0 - alpha } else { -alpha };
            assert!((s[1] - nearer * step(9)[1]).abs() < 1e-3, "{s:?}");
            // Sideways the path is still evened: the correction is not the undoing of the glide.
            assert!((s[0] - nearer * step(9)[0]).abs() > 0.5, "{s:?}");
            // Without the rule (film) the shake is evened like any camera move.
            assert!((path.shift(a, b, t, false)[1] - s[1]).abs() > 0.1);
        }
        // One turn is a camera that comes back, not a shake.
        let mut path = CameraPath::default();
        path.push(0, None);
        for k in 1..16 {
            path.push(k * STEP, Some([0.0, if k < 8 { 2.0 } else { -2.0 }]));
        }
        let t = 7 * STEP + STEP / 4;
        assert_eq!(
            path.shift(7 * STEP, 8 * STEP, t, true),
            path.shift(7 * STEP, 8 * STEP, t, false)
        );
    }

    #[test]
    fn a_shot_of_a_few_pictures_is_brief_once_it_has_ended() {
        let mut path = CameraPath::default();
        path.push(0, None);
        path.push(STEP, Some([0.0, 6.0]));
        path.push(2 * STEP, Some([0.0, 6.0]));
        // Still open: it may be a long shot.
        assert!(!path.brief(0));
        path.push(3 * STEP, None);
        assert!(path.brief(0) && path.brief(2 * STEP));
        assert!(!path.brief(3 * STEP));
        for k in 4..8 {
            path.push(k * STEP, Some([0.0, 6.0]));
        }
        path.push(8 * STEP, None);
        // Five pictures: a shot.
        assert!(!path.brief(3 * STEP));
    }
}
