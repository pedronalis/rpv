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
/// The standing-camera lock: a still shot whose whole picture floats (Mushoku Tensei 3, 1.2 px
/// looped every 5.6 s) is pinned where it was. Arms once a picture, or one known ahead, is this far
/// (source pixels) from the shot's first picture: the measure's own noise never moves a still shot.
const ARM: f64 = 0.15;
/// Beyond this from the lock's position the camera travels: the lock lets go.
const R_OUT: f64 = 1.8;
/// After letting go, the offset is handed back at this share of each camera step.
const BLEED: f64 = 0.5;
/// Distinct pictures within `R_OUT / 2` of each other, offset handed back, before locking again.
const RELOCK: usize = 24;
/// Steps one way, up to a known distinct picture, that tell a slow pan from a float.
const RUN: usize = 14;
/// Distinct pictures known after one when its lock is decided, unless it is shown sooner.
const AHEAD: usize = 4;
/// Frames remembered for the lock: the run and the relock look this far back.
const FRAMES: usize = 160;

/// The panel's `still-lock` (one player per process); on in unit tests, which prove the lock.
static STAND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(cfg!(test));
/// Whether a standing camera is held still: `still-lock`, or `RPV_STAND=0|1` for proofs.
pub fn lock_on() -> bool {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    FORCED
        .get_or_init(|| std::env::var_os("RPV_STAND").map(|v| v != "0"))
        .unwrap_or_else(|| STAND.load(std::sync::atomic::Ordering::Relaxed))
}
pub fn set_lock(on: bool) {
    STAND.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the scaler moved the last nonzero lock shift it was given: a pinned shot is held on
/// the lock only then (one player per process).
static SCALER_MOVES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn scaler_moves() -> bool {
    SCALER_MOVES.load(std::sync::atomic::Ordering::Relaxed)
}
pub fn set_scaler_moves(moves: bool) {
    SCALER_MOVES.store(moves, std::sync::atomic::Ordering::Relaxed);
}

/// Where the lock stands at a frame of the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hold {
    /// Not yet past [`ARM`]: shown as drawn.
    #[default]
    Idle,
    /// Pinned to the lock's position.
    Locked,
    /// Let go: the offset is being handed back.
    HandBack,
    /// Travelling: shown as drawn.
    Free,
}

/// A frame of the file analysed: a distinct picture (`kept`) or a repeat measured against the
/// newest one. `decided`: its lock and offset, final once set.
#[derive(Clone, Copy, Debug)]
struct Frame {
    pts: i64,
    pos: [f64; 2],
    shot: u64,
    kept: bool,
    decided: Option<(Hold, [f64; 2])>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Lock {
    shot: u64,
    hold: Hold,
    reference: [f64; 2],
    /// The offset being handed back.
    off: [f64; 2],
    /// Time of the picture whose offset reached nothing: the relock counts from it.
    free_since: i64,
    /// Position and offset of the shot's previous frame decided: what is on screen before it.
    last: Option<([f64; 2], [f64; 2])>,
    /// Position of the shot's previous distinct picture: the camera step hands the offset back.
    kept: [f64; 2],
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn norm(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}

#[derive(Default)]
pub struct CameraPath {
    /// Time, camera position and shot of each distinct picture.
    points: VecDeque<(i64, [f64; 2], u64)>,
    shot: u64,
    /// Every frame analysed, repeats included, for the lock.
    frames: VecDeque<Frame>,
    lock: Lock,
    generation: u64,
}

impl CameraPath {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn reset(&mut self) {
        self.points.clear();
        self.frames.clear();
        self.lock = Lock::default();
        self.generation += 1;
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
        let &(pts, pos, shot) = self.points.back().unwrap();
        self.generation += 1;
        self.add(Frame {
            pts,
            pos,
            shot,
            kept: true,
            decided: None,
        });
    }
    /// A repeat at `pts_ns` of the newest distinct picture, `step` from it (source pixels): not a
    /// picture of the path, yet shown, so the lock places it too.
    pub fn push_repeat(&mut self, pts_ns: i64, step: [f32; 2]) {
        let Some(&(t, p, shot)) = self.points.back() else {
            return;
        };
        if pts_ns > t {
            self.generation += 1;
            self.add(Frame {
                pts: pts_ns,
                pos: [p[0] + step[0] as f64, p[1] + step[1] as f64],
                shot,
                kept: false,
                decided: None,
            });
        }
    }
    fn add(&mut self, frame: Frame) {
        if self.frames.back().is_some_and(|f| frame.pts <= f.pts) {
            self.frames.clear();
            self.lock = Lock::default();
        }
        self.frames.push_back(frame);
        // A frame is decided once [`AHEAD`] distinct pictures of its shot are known after it, or
        // its shot has ended.
        while let Some(k) = self.frames.iter().position(|f| f.decided.is_none()) {
            let shot = self.frames[k].shot;
            let after = || self.frames.iter().skip(k + 1);
            if after().filter(|f| f.kept).count() < AHEAD && after().all(|f| f.shot == shot) {
                break;
            }
            self.decide(k);
        }
        while self.frames.len() > FRAMES && self.frames[0].decided.is_some() {
            self.frames.pop_front();
        }
    }
    /// Decides every frame up to `pts_ns` with what is known now: a frame about to be shown keeps
    /// its place from then on.
    pub fn settle(&mut self, pts_ns: i64) {
        while let Some(k) = self.frames.iter().position(|f| f.decided.is_none()) {
            if self.frames[k].pts > pts_ns {
                break;
            }
            self.decide(k);
        }
    }
    /// The last frame known when frame `k` is decided: the [`AHEAD`]-th distinct picture of its
    /// shot after it, or the shot's last frame known.
    fn known(&self, k: usize) -> usize {
        let shot = self.frames[k].shot;
        let (mut kept, mut j) = (0, k);
        for (i, f) in self.frames.iter().enumerate().skip(k + 1) {
            if f.shot != shot || kept == AHEAD {
                break;
            }
            j = i;
            kept += usize::from(f.kept);
        }
        j
    }
    /// Whether the [`RUN`] steps between distinct pictures up to frame `e` all go one way.
    fn runs(&self, e: usize) -> bool {
        let shot = self.frames[e].shot;
        let mut p = [[0.0f64; 2]; RUN + 1];
        let mut n = 0usize;
        for f in self
            .frames
            .range(..=e)
            .rev()
            .take_while(|f| f.shot == shot)
            .filter(|f| f.kept)
            .take(RUN + 1)
        {
            p[n] = f.pos;
            n += 1;
        }
        if n <= RUN {
            return false;
        }
        // Newest first: the net travel from the oldest.
        let net = sub(p[0], p[RUN]);
        let m = norm(net);
        m > 1e-9
            && p[..n].windows(2).all(|w| {
                let d = sub(w[0], w[1]);
                (d[0] * net[0] + d[1] * net[1]) / m > 0.0
            })
    }
    /// The lock at frame `k`, every frame before it decided (Fable's rule, release on a run). A
    /// repeat is a frame like any other, except that only distinct pictures count as camera steps:
    /// for the run, the hand-back and the relock.
    fn decide(&mut self, k: usize) {
        let f = self.frames[k];
        let mut l = self.lock;
        let same = l.last.is_some() && l.shot == f.shot;
        if !lock_on() || !same && !f.kept {
            self.frames[k].decided = Some((Hold::Idle, [0.0; 2]));
            return;
        }
        if !same {
            self.lock = Lock {
                shot: f.shot,
                reference: f.pos,
                last: Some((f.pos, [0.0; 2])),
                kept: f.pos,
                ..Lock::default()
            };
            self.frames[k].decided = Some((Hold::Idle, [0.0; 2]));
            return;
        }
        let (last_pos, last_off) = l.last.unwrap();
        let j = self.known(k);
        // Whether a frame known from `k` on is `r` or more (`over`: past `r`) from `at`.
        let reaches = |at: [f64; 2], r: f64, over: bool| {
            self.frames.range(k..=j).any(|g| {
                let d = norm(sub(g.pos, at));
                if over { d > r } else { d >= r }
            })
        };
        let mut off = [0.0; 2];
        if l.hold == Hold::Idle && reaches(l.reference, ARM, false) {
            // Hold what is on screen: arming adds no step.
            l.hold = Hold::Locked;
            l.reference = last_pos;
        }
        if l.hold == Hold::Locked {
            let go = reaches(l.reference, R_OUT, true)
                || (k..=j).any(|e| self.frames[e].kept && self.runs(e));
            if go {
                l.hold = Hold::HandBack;
                l.off = last_off;
            } else {
                off = sub(l.reference, f.pos);
            }
        }
        if l.hold == Hold::HandBack {
            if f.kept {
                let step = norm(sub(f.pos, l.kept));
                let m = norm(l.off);
                let keep = if m > 1e-9 {
                    (1.0 - BLEED * step / m).max(0.0)
                } else {
                    0.0
                };
                l.off = [l.off[0] * keep, l.off[1] * keep];
                if norm(l.off) < 1e-3 {
                    l.off = [0.0; 2];
                    l.hold = Hold::Free;
                    l.free_since = f.pts;
                }
            }
            off = l.off;
        } else if l.hold == Hold::Free && f.kept {
            let mut near_len = 0usize;
            let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
            for g in self
                .frames
                .range(..=k)
                .rev()
                .take_while(|g| g.shot == f.shot && g.pts >= l.free_since)
                .filter(|g| g.kept)
                .take(RELOCK)
            {
                min_x = min_x.min(g.pos[0]);
                max_x = max_x.max(g.pos[0]);
                min_y = min_y.min(g.pos[1]);
                max_y = max_y.max(g.pos[1]);
                near_len += 1;
            }
            if near_len == RELOCK && (max_x - min_x).hypot(max_y - min_y) < R_OUT / 2.0 {
                l.hold = Hold::Locked;
                l.reference = f.pos;
            }
        }
        l.last = Some((f.pos, off));
        if f.kept {
            l.kept = f.pos;
        }
        self.lock = l;
        self.frames[k].decided = Some((l.hold, off));
    }
    fn decided(&self, pts_ns: i64) -> Option<(Hold, [f64; 2])> {
        self.frames
            .iter()
            .rfind(|f| f.pts == pts_ns)
            .and_then(|f| f.decided)
    }
    /// How far the lock moves the frame of the file at `pts_ns` (source pixels); zero for a frame
    /// not decided.
    pub fn offset(&self, pts_ns: i64) -> [f32; 2] {
        let o = self.decided(pts_ns).map_or([0.0; 2], |(_, o)| o);
        [o[0] as f32, o[1] as f32]
    }
    /// The offset of the frame of the file at `pts_ns` about to be shown as drawn, decided now if
    /// it is not yet. A frame newer than every frame analysed keeps the offset on screen: zero
    /// would snap a held shot by up to [`R_OUT`] whenever the analysis lags.
    pub fn hold_offset(&mut self, pts_ns: i64) -> [f32; 2] {
        self.settle(pts_ns);
        let o = match self.decided(pts_ns) {
            Some((_, o)) => o,
            None if self.frames.back().is_some_and(|f| f.pts < pts_ns) => {
                self.lock.last.map_or([0.0; 2], |(_, o)| o)
            }
            None => [0.0; 2],
        };
        [o[0] as f32, o[1] as f32]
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
    /// Whether the lock pins the picture at `a_pts` and, when given, at `b_pts` (a `b` not decided
    /// yet takes `a`'s lock, as in [`Self::shift`]): such pictures are shown as drawn, moved onto
    /// the lock by the scaler alone.
    pub fn pinned(&self, a_pts: i64, b_pts: Option<i64>) -> bool {
        self.decided(a_pts).is_some_and(|(h, _)| h == Hold::Locked)
            && b_pts
                .and_then(|b| self.decided(b))
                .is_none_or(|(h, _)| h == Hold::Locked)
    }
    /// Strict check requiring both pictures to already be decided as `Locked`.
    pub fn both_pinned(&self, a_pts: i64, b_pts: i64) -> bool {
        self.decided(a_pts).is_some_and(|(h, _)| h == Hold::Locked)
            && self.decided(b_pts).is_some_and(|(h, _)| h == Hold::Locked)
    }
    /// Whether the lock holds the camera of the picture at `a_pts` (pinned or handing back): its
    /// pictures are moved, so even a still pair may be shown moved.
    pub fn stands(&self, a_pts: i64) -> bool {
        self.decided(a_pts)
            .is_some_and(|(h, _)| matches!(h, Hold::Locked | Hold::HandBack))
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
            let mut prev: Option<f64> = None;
            let (mut turns, mut last) = (0, 0.0);
            for coord in self
                .points
                .iter()
                .filter(|(p, _, s)| *s == shot && ((p - mid) as f64).abs() < reach)
                .map(|p| p.1[k])
            {
                if let Some(p0) = prev {
                    let d = coord - p0;
                    if d.abs() >= SHAKE_STEP {
                        turns += usize::from(last * d < 0.0);
                        last = d;
                    }
                }
                prev = Some(coord);
            }
            keep_shake && turns >= 2
        };
        let shake = [shakes(0), shakes(1)];
        // Tricube-weighted least squares for a parabola in time: a straight line lags a camera that
        // speeds up or brakes (24 px behind on a braking Mushoku pan), a parabola follows it.
        let (mut sw, mut sy) = ([0.0f64; 5], [[0.0f64; 3]; 2]);
        for (p, pos, _) in self
            .points
            .iter()
            .filter(|(p, _, s)| *s == shot && ((p - t_ns) as f64).abs() < reach)
        {
            let d = (*p - t_ns) as f64 / reach;
            let w = (1.0 - d.abs().powi(3)).powi(3);
            for (i, m) in sw.iter_mut().enumerate() {
                *m += w * d.powi(i as i32);
            }
            for (row, &coord) in sy.iter_mut().zip(pos) {
                for (i, slot) in row.iter_mut().enumerate() {
                    *slot += w * d.powi(i as i32) * coord;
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
        // The lock, past the step limit and the shake rule (both judge a moving camera): pinned
        // on both sides, the picture is on the lock's position alone.
        // A `b` not decided yet is not shown (Steady shows `a` alone): it takes `a`'s lock.
        if let Some((ha, oa)) = self.decided(a_pts) {
            let (hb, ob) = self.decided(b_pts).unwrap_or((ha, oa));
            let both = ha == Hold::Locked && hb == Hold::Locked;
            for (k, o) in out.iter_mut().enumerate() {
                let lock = (1.0 - alpha) * oa[k] + alpha * ob[k];
                *o = (lock + if both { 0.0 } else { f64::from(*o) }) as f32;
            }
        }
        out
    }

    /// Shift for `Mode::Steady` at `pts_ns` (source pixels), preserving the shift of repeated
    /// drawings (`push_repeat` frames on 2s/3s) instead of snapping to zero.
    pub fn steady_shift(&self, pts_ns: i64, keep_shake: bool) -> [f32; 2] {
        self.steady_shift_with(pts_ns, keep_shake, lock_on())
    }

    pub(crate) fn steady_shift_with(
        &self,
        pts_ns: i64,
        keep_shake: bool,
        lock_on: bool,
    ) -> [f32; 2] {
        if let Some(ia) = self.points.iter().position(|&(p, ..)| p == pts_ns) {
            let shot = self.points[ia].2;
            if let Some(&(b_pts, _, b_shot)) = self.points.get(ia + 1)
                && b_shot == shot
            {
                return self.shift(pts_ns, b_pts, pts_ns, keep_shake);
            }
            return if lock_on {
                self.offset(pts_ns)
            } else {
                [0.0; 2]
            };
        }
        // Duplicate frame (`kept == false`): map to its canonical preceding distinct picture.
        if let Some(rep) = self.frames.iter().rfind(|f| f.pts == pts_ns && !f.kept)
            && let Some(ia) = self
                .points
                .iter()
                .rposition(|&(p, _, shot)| shot == rep.shot && p < pts_ns)
        {
            let (a_pts, _, shot) = self.points[ia];
            if let Some(&(b_pts, _, b_shot)) = self.points.get(ia + 1)
                && b_shot == shot
            {
                return self.shift(a_pts, b_pts, a_pts, keep_shake);
            }
        }
        if lock_on {
            self.offset(pts_ns)
        } else {
            [0.0; 2]
        }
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
            // As the player: the pair shown keeps its lock.
            path.settle(b);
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

    /// Mushoku Tensei 3 at 2:39: a still shot whose whole picture floats up and down (1.2 px,
    /// steps up to 0.6 px, looped every 5.6 s); the measured vertical steps of its first 72
    /// pictures. Standing, it is shown nearly still.
    #[test]
    fn a_standing_camera_float_stops_moving() {
        let steps = [
            -0.26, -0.03, 0.17, 0.07, 0.10, -0.05, -0.10, -0.10, 0.00, 0.00, 0.01, -0.01, -0.01,
            -0.00, -0.13, 0.00, -0.13, -0.00, 0.37, 0.00, 0.05, 0.03, 0.01, 0.05, -0.47, 0.13,
            0.00, -0.03, -0.02, -0.01, 0.01, -0.25, -0.24, -0.28, -0.00, 0.45, 0.32, 0.29, 0.01,
            -0.61, -0.10, 0.01, 0.00, 0.07, 0.32, -0.00, -0.00, 0.00, -0.18, 0.19, -0.35, 0.19,
            0.19, 0.04, -0.01, -0.00, -0.00, -0.00, 0.00, -0.00, 0.02, 0.01, 0.02, 0.01, 0.00,
            0.01, -0.02, -0.01, -0.29, 0.00, 0.25, 0.01,
        ];
        let p = shown(&steps);
        // From the third picture on (the first two have no neighbours to stand with).
        let largest = p
            .windows(2)
            .skip((2 * STEP / REFRESH) as usize)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f64::max);
        assert!(
            largest < 0.12,
            "largest shown step {largest:.3} px (drawn: 0.61)"
        );
    }

    /// A camera creeping 0.05 px a picture stands, yet keeps creeping: never backwards.
    #[test]
    fn a_creeping_standing_camera_keeps_its_direction() {
        let p = shown(&[0.05; 72]);
        assert!(p.windows(2).all(|w| w[1] >= w[0] - 1e-4));
        assert!(p[p.len() - 1] - p[0] > 2.0, "{:.2}", p[p.len() - 1] - p[0]);
    }

    /// The lock over the distinct pictures of one shot (positions from its first), then a cut so
    /// the last ones are decided too: (state, offset) per picture.
    fn locked(q: &[[f64; 2]]) -> Vec<(Hold, [f64; 2])> {
        let mut path = CameraPath::default();
        path.push(0, None);
        for k in 1..q.len() {
            let step = sub(q[k], q[k - 1]);
            path.push(k as i64 * STEP, Some([step[0] as f32, step[1] as f32]));
        }
        path.push(q.len() as i64 * STEP, None);
        (0..q.len())
            .map(|k| path.decided(k as i64 * STEP).unwrap())
            .collect()
    }

    /// Fable's rule (`ahead.py`, release on a run, four pictures ahead, armed ahead) on three real
    /// shots: a float that stays pinned, a slow pan let go and handed back, and a lock again.
    #[test]
    fn the_lock_answers_like_the_reference_rule_on_real_shots() {
        let rows: Vec<Vec<&str>> = include_str!("../tests/fixtures/camera-lock.tsv")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split('\t').collect())
            .collect();
        let num = |r: &[&str], i: usize| r[i].parse::<f64>().unwrap();
        let mut shots: Vec<&str> = rows.iter().map(|r| r[0]).collect();
        shots.dedup();
        assert_eq!(shots, ["float", "slow-pan", "relock"]);
        for shot in shots {
            let rows: Vec<_> = rows.iter().filter(|r| r[0] == shot).collect();
            let q: Vec<[f64; 2]> = rows.iter().map(|r| [num(r, 1), num(r, 2)]).collect();
            for (k, ((hold, off), r)) in locked(&q).into_iter().zip(&rows).enumerate() {
                let state = [Hold::Idle, Hold::Locked, Hold::HandBack, Hold::Free]
                    [r[5].parse::<usize>().unwrap()];
                assert_eq!(hold, state, "{shot} picture {k}");
                let want = [num(r, 3), num(r, 4)];
                assert!(
                    norm(sub(off, want)) < 1e-4,
                    "{shot} picture {k}: {off:?}, want {want:?}"
                );
            }
        }
    }

    /// `lock.py`'s own checks.
    #[test]
    fn noise_never_moves_a_float_is_cancelled_and_a_pan_is_handed_back_evenly() {
        let still: Vec<[f64; 2]> = (0..50).map(|k| [0.0, 0.02 * f64::from(k).sin()]).collect();
        assert!(locked(&still).iter().all(|(_, o)| *o == [0.0; 2]));
        let float: Vec<[f64; 2]> = (0..60)
            .map(|k| [0.0, 0.6 * (f64::from(k) / 4.0).sin()])
            .collect();
        let lock = locked(&float);
        let shown: Vec<[f64; 2]> = (0..60)
            .filter(|&k| lock[k].0 == Hold::Locked)
            .map(|k| [float[k][0] + lock[k].1[0], float[k][1] + lock[k].1[1]])
            .collect();
        assert!(shown.len() > 50);
        // The positions are sums of `f32` steps.
        assert!(
            shown
                .iter()
                .all(|p| norm(sub(*p, shown[0])) < 1e-5 && norm(*p) < ARM)
        );
        let pan: Vec<[f64; 2]> = (0..120).map(|k| [0.14 * f64::from(k), 0.0]).collect();
        let shown: Vec<f64> = locked(&pan)
            .iter()
            .zip(&pan)
            .map(|((_, o), p)| p[0] + o[0])
            .collect();
        assert!(
            shown
                .windows(2)
                .all(|w| w[1] - w[0] >= -1e-6 && w[1] - w[0] <= 0.14 * (1.0 + BLEED) + 1e-6)
        );
        assert!((shown[119] - pan[119][0]).abs() < 1e-3);
    }

    /// A repeat of the file (the drawing held for two frames) is shown where the lock holds the
    /// shot, by its own measured place; a frame shown before four pictures are known after it keeps
    /// the place it had when shown.
    #[test]
    fn repeats_are_pinned_and_a_frame_shown_early_keeps_its_place() {
        let mut path = CameraPath::default();
        path.push(0, None);
        path.push(2 * STEP, Some([0.0, 0.4]));
        path.push_repeat(3 * STEP, [0.0, 0.1]);
        // Shown now: one picture known after the repeat.
        path.settle(3 * STEP);
        let kept = path.decided(2 * STEP).unwrap();
        assert!(
            kept.0 == Hold::Locked && norm(sub(kept.1, [0.0, -0.4])) < 1e-6,
            "{kept:?}"
        );
        let repeat = path.decided(3 * STEP).unwrap();
        assert!(
            repeat.0 == Hold::Locked && norm(sub(repeat.1, [0.0, -0.5])) < 1e-6,
            "{repeat:?}"
        );
        for k in 2..8 {
            path.push(2 * k * STEP, Some([0.0, 0.0]));
        }
        assert_eq!(path.decided(3 * STEP), Some(repeat));
        // The camera leaves: once handed back, a repeat is shown as drawn.
        for k in 8..40 {
            path.push(2 * k * STEP, Some([3.0, 0.0]));
        }
        path.push_repeat(79 * STEP, [0.05, 0.0]);
        path.push(80 * STEP, None);
        assert_eq!(path.decided(79 * STEP), Some((Hold::Free, [0.0; 2])));
        // A repeat that drifts arms the lock, held where the picture before it was shown.
        let mut path = CameraPath::default();
        path.push(0, None);
        path.push_repeat(STEP, [0.0, 0.2]);
        path.settle(STEP);
        let repeat = path.decided(STEP).unwrap();
        assert!(
            repeat.0 == Hold::Locked && norm(sub(repeat.1, [0.0, -0.2])) < 1e-6,
            "{repeat:?}"
        );
    }

    #[test]
    fn a_frame_shown_before_its_analysis_keeps_the_offset_on_screen() {
        let mut path = CameraPath::default();
        path.push(0, None);
        path.push(STEP, Some([0.0, 0.4]));
        let held = path.hold_offset(STEP);
        assert!(
            norm(sub([held[0] as f64, held[1] as f64], [0.0, -0.4])) < 1e-6,
            "{held:?}"
        );
        // Not analysed yet: held where the screen is, not snapped back to the drawing.
        assert_eq!(path.hold_offset(2 * STEP), held);
        // Once analysed, its own decision.
        path.push(2 * STEP, Some([0.0, 0.1]));
        let own = path.hold_offset(2 * STEP);
        assert!(
            norm(sub([own[0] as f64, own[1] as f64], [0.0, -0.5])) < 1e-6,
            "{own:?}"
        );
        // Older than what is known and gone (a seek back): as drawn.
        path.reset();
        path.push(5 * STEP, None);
        assert_eq!(path.hold_offset(STEP), [0.0; 2]);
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

    #[test]
    fn steady_shift_preserves_shift_across_2s_and_3s_repeats() {
        // Inner uneven pan (~12 distinct steps alternating 2.0 / 8.0 px) with 2s and 3s repeats
        // in the middle of the pan, away from endpoints where the smooth line hugs F0/Fend.
        let mut path = CameraPath::default();
        path.push(0, None);
        let mut k = 1i64;
        let mut k_2s = 0i64;
        let mut k_3s = 0i64;
        for step_idx in 0..12 {
            let dx = if step_idx % 2 == 0 { 2.0 } else { 8.0 };
            path.push(k * STEP, Some([dx, 0.0]));
            if step_idx == 5 {
                k_2s = k;
                path.push_repeat((k + 1) * STEP, [0.0, 0.0]);
                k += 1;
            } else if step_idx == 7 {
                k_3s = k;
                path.push_repeat((k + 1) * STEP, [0.0, 0.0]);
                path.push_repeat((k + 2) * STEP, [0.0, 0.0]);
                k += 2;
            }
            k += 1;
        }
        path.settle((k - 1) * STEP);

        let s_2s = path.steady_shift_with(k_2s * STEP, true, false);
        let s_2s_dup = path.steady_shift_with((k_2s + 1) * STEP, true, false);
        assert!(
            s_2s[0].abs() > 0.1,
            "expected non-zero uneven-pan shift at 2s frame, got {s_2s:?}"
        );
        assert_eq!(
            s_2s_dup, s_2s,
            "2s repeat must keep preceding distinct frame's shift instead of snapping to zero"
        );

        let s_3s = path.steady_shift_with(k_3s * STEP, true, false);
        let s_3s_dup1 = path.steady_shift_with((k_3s + 1) * STEP, true, false);
        let s_3s_dup2 = path.steady_shift_with((k_3s + 2) * STEP, true, false);
        assert!(
            s_3s[0].abs() > 0.1,
            "expected non-zero uneven-pan shift at 3s frame, got {s_3s:?}"
        );
        assert_eq!(s_3s_dup1, s_3s, "3s repeat 1 must keep preceding shift");
        assert_eq!(s_3s_dup2, s_3s, "3s repeat 2 must keep preceding shift");
    }
}
