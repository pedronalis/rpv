//! The network spread over display refreshes: the cut of a plan into slices of at most
//! `SLICE_BUDGET_MS`, and the pure state machine that says, per refresh, what to record and
//! what a shown frame gets. No Vulkan here; the player drives it from `draw_quality`.
use std::ops::Range;

/// Network work allowed in one refresh.
pub const SLICE_BUDGET_MS: f64 = 2.0;

/// `RPV_NN_SLICE_MS`: a float from 0.5 to 6.0 replaces `SLICE_BUDGET_MS` (a proof knob); anything else is ignored.
fn parse_budget(value: Option<&str>) -> f64 {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| (0.5..=6.0).contains(v))
        .unwrap_or(SLICE_BUDGET_MS)
}

/// The slice budget of this process, read once.
pub fn slice_budget_ms() -> f64 {
    static BUDGET: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| parse_budget(std::env::var("RPV_NN_SLICE_MS").ok().as_deref()))
}

/// Frames shown classic in a row, each with its own run having had all its refreshes, after which
/// the network is given up for the file. A frame shown while the presentation was catching up (no run
/// for it, or a run that had fewer refreshes than the plan has slices) is late but does not count here.
pub const SETTLE_AFTER_LATE: u32 = 3;
/// Backstop for a frame period shorter than the plan (no run can ever have all its refreshes): this
/// many late frames in a row, of any kind, give the network up too.
pub const SETTLE_AFTER_ANY_LATE: u32 = 48;

/// Consecutive step ranges whose summed cost stays within `budget`; a step above it is alone.
pub fn slices(costs: &[f64], budget: f64) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut sum) = (0, 0.0);
    for (i, &c) in costs.iter().enumerate() {
        if i > start && sum + c > budget {
            out.push(start..i);
            (start, sum) = (i, 0.0);
        }
        sum += c;
    }
    if start < costs.len() {
        out.push(start..costs.len());
    }
    out
}

/// What a shown frame gets from the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The finished output (just adopted, or held from an earlier refresh).
    Network,
    /// The classic picture; the network did not finish in time.
    Classic,
}

/// One slice to record in this refresh's command buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub steps: Range<usize>,
    /// The first slice of the run: the input is converted from the frame's planes with it.
    pub first: bool,
}

#[derive(Debug)]
struct Run {
    id: u64,
    /// Slices recorded so far.
    next: usize,
    /// The last recorded slice has not been seen complete yet.
    flying: bool,
    /// Refreshes the run has been given: `step` calls since `begin`, one per presented refresh.
    /// (`completed` is not counted: it is skipped while a slice is still in flight.)
    refreshes: usize,
}

/// One run at a time, for the frame that follows the one on screen.
#[derive(Debug)]
pub struct Scheduler {
    slices: Vec<Range<usize>>,
    run: Option<Run>,
    /// A finished run waiting for its frame to be shown.
    ready: Option<u64>,
    /// The frame whose output the held buffer has.
    held: Option<u64>,
    shown: Option<u64>,
    /// Nothing was shown since the last reset: the next frame has no run to be late against.
    fresh: bool,
    done: u64,
    late: u64,
    /// Late frames of any kind since the last frame that finished in time (or the last reset).
    late_in_a_row: u32,
    /// Of those, the frames whose own run had all its refreshes and still missed.
    fair_late_in_a_row: u32,
    /// The frame last counted late: its own run finishing afterwards is not a frame in time.
    late_frame: Option<u64>,
}

impl Scheduler {
    pub fn new(slices: Vec<Range<usize>>) -> Self {
        Self {
            slices,
            run: None,
            ready: None,
            held: None,
            shown: None,
            fresh: true,
            done: 0,
            late: 0,
            late_in_a_row: 0,
            fair_late_in_a_row: 0,
            late_frame: None,
        }
    }
    /// The network missed `SETTLE_AFTER_LATE` frames in a row that it had the time for (or
    /// `SETTLE_AFTER_ANY_LATE` of any kind): it is slower than the frame here, and the caller should
    /// stop using it for this file.
    pub fn settled_late(&self) -> bool {
        self.fair_late_in_a_row >= SETTLE_AFTER_LATE || self.late_in_a_row >= SETTLE_AFTER_ANY_LATE
    }
    /// Frames whose network finished in time, and frames shown classic.
    pub fn counts(&self) -> (u64, u64) {
        (self.done, self.late)
    }
    pub fn slice_count(&self) -> usize {
        self.slices.len()
    }
    /// A seek, a resize or a change of the key: the run in flight and the held output are gone.
    pub fn reset(&mut self) {
        self.run = None;
        self.ready = None;
        self.held = None;
        self.shown = None;
        self.fresh = true;
        self.late_in_a_row = 0;
        self.fair_late_in_a_row = 0;
        self.late_frame = None;
    }
    /// Call at the start of a refresh, after the previous command buffers completed.
    pub fn completed(&mut self) {
        if let Some(run) = &mut self.run
            && run.flying
        {
            run.flying = false;
            if run.next == self.slices.len() {
                self.ready = Some(run.id);
                self.run = None;
            }
        }
    }
    /// Whether to start a run for `next`, the decoded frame that follows the one on screen.
    pub fn wants(&self, next: u64) -> bool {
        self.run.is_none()
            && self.ready.is_none()
            && self.shown.is_some()
            && self.shown != Some(next)
            && self.held != Some(next)
            && !self.slices.is_empty()
    }
    pub fn begin(&mut self, id: u64) {
        self.run = Some(Run {
            id,
            next: 0,
            flying: false,
            refreshes: 0,
        });
    }
    /// The slice to record in this refresh, if a run is in flight and has any left.
    pub fn step(&mut self) -> Option<Step> {
        let run = self.run.as_mut()?;
        run.refreshes += 1;
        let range = self.slices.get(run.next)?.clone();
        let first = run.next == 0;
        run.next += 1;
        run.flying = true;
        Some(Step {
            steps: range,
            first,
        })
    }
    /// What frame `id`, being drawn now, gets. A frame that is paused with its own run unfinished
    /// keeps that run: the slices go on and `refresh_due` says when to draw it again.
    pub fn show(&mut self, id: u64, paused: bool) -> Shown {
        let again = self.shown == Some(id);
        self.shown = Some(id);
        if self.held == Some(id) {
            return Shown::Network;
        }
        if self.ready == Some(id) {
            self.ready = None;
            self.held = Some(id);
            // A frame already shown classic and counted late is not also counted done when its
            // own run finishes afterwards (a pause): one frame, one count.
            if self.late_frame != Some(id) {
                self.done += 1;
                self.late_in_a_row = 0;
                self.fair_late_in_a_row = 0;
            }
            self.fresh = false;
            return Shown::Network;
        }
        let fresh = std::mem::take(&mut self.fresh);
        if !again {
            if !fresh {
                // Fair: this frame's own run had every refresh the plan needs (today a run of N
                // slices begun while frame k is shown is ready for frame k+1 shown N refreshes
                // later) and still missed. Any other late frame is the presentation catching up.
                let fair = self
                    .run
                    .as_ref()
                    .is_some_and(|r| r.id == id && r.refreshes >= self.slices.len());
                self.late += 1;
                self.late_in_a_row += 1;
                if fair {
                    self.fair_late_in_a_row += 1;
                }
                self.late_frame = Some(id);
            }
            // A run for any other frame is stale by now (the one ahead starts after this call);
            // so is a finished output nobody showed.
            if !(paused && self.run.as_ref().is_some_and(|r| r.id == id)) {
                self.run = None;
            }
            self.ready = None;
        }
        Shown::Classic
    }
    /// The shown frame was drawn classic and its own run has since finished: draw it again.
    pub fn refresh_due(&self) -> bool {
        self.ready.is_some() && self.ready == self.shown
    }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn drive(s: &mut Scheduler, next: u64) -> Option<Step> {
        s.completed();
        if s.wants(next) {
            s.begin(next);
        }
        s.step()
    }

    #[test]
    fn the_slice_budget_override_takes_only_0_5_to_6_0() {
        for (value, want) in [
            (None, 2.0),
            (Some("3.2"), 3.2),
            (Some(" 0.5 "), 0.5),
            (Some("6"), 6.0),
            (Some("6.01"), 2.0),
            (Some("0.49"), 2.0),
            (Some("-1"), 2.0),
            (Some("nan"), 2.0),
            (Some("inf"), 2.0),
            (Some("fast"), 2.0),
            (Some(""), 2.0),
        ] {
            assert_eq!(parse_budget(value), want, "{value:?}");
        }
    }

    /// The 2x network at 1280x720 as the player's log measured it (int8): one step in six carries the
    /// cost of a convolution, 9.99 ms in all over 59 steps.
    fn measured_2x() -> Vec<f64> {
        let mut costs = vec![0.0; 59];
        costs[0] = 0.26;
        for (i, c) in [1.39, 1.03, 1.04, 1.04, 1.04, 1.05, 1.05, 1.06, 1.03]
            .into_iter()
            .enumerate()
        {
            costs[6 + 6 * i] = c;
        }
        costs
    }

    /// The costs after the split: each banded step's cost shared among its bands.
    fn after_split(costs: &[f64]) -> Vec<f64> {
        let counts = rpv_nn::band_counts(costs, rpv_nn::BAND_GRAIN_MS, rpv_nn::MAX_BANDS);
        costs
            .iter()
            .zip(counts)
            .flat_map(|(&c, n)| std::iter::repeat_n(c / f64::from(n), n as usize))
            .collect()
    }

    #[test]
    fn the_measured_2x_network_packs_into_six_slices_once_split_into_bands() {
        let costs = measured_2x();
        assert!((costs.iter().sum::<f64>() - 9.99).abs() < 0.05);
        // whole steps: one convolution is 1.03 ms and two do not fit 2.0 ms
        assert!(slices(&costs, 2.0).len() >= 9);
        let split = after_split(&costs);
        assert!(split.iter().all(|c| *c <= 0.5 + 1e-9));
        assert!((split.iter().sum::<f64>() - costs.iter().sum::<f64>()).abs() < 1e-9);
        let cut = slices(&split, 2.0);
        assert!(cut.len() <= 6, "{} slices", cut.len());
        assert!(
            cut.iter()
                .all(|r| split[r.clone()].iter().sum::<f64>() <= 2.0)
        );
    }

    #[test]
    fn slicing_by_cost() {
        assert_eq!(slices(&[0.5; 8], 2.0), vec![0..4, 4..8]);
        assert_eq!(slices(&[1.0, 1.5, 0.4, 0.4], 2.0), vec![0..1, 1..3, 3..4]);
        // a step above the budget is alone
        assert_eq!(slices(&[0.5, 3.0, 0.5], 2.0), vec![0..1, 1..2, 2..3]);
        assert!(slices(&[], 2.0).is_empty());
        let costs = [0.3, 0.9, 1.1, 0.2, 0.2, 2.5, 0.1];
        let cut = slices(&costs, 2.0);
        assert_eq!(cut.first().unwrap().start, 0);
        assert_eq!(cut.last().unwrap().end, costs.len());
        assert!(cut.windows(2).all(|w| w[0].end == w[1].start));
        assert!(
            cut.iter()
                .all(|r| r.len() == 1 || costs[r.clone()].iter().sum::<f64>() <= 2.0)
        );
    }

    #[test]
    fn a_frame_that_finishes_in_time_is_shown_with_the_network() {
        let mut s = Scheduler::new(vec![0..2, 2..4, 4..6]);
        assert_eq!(
            s.show(1, false),
            Shown::Classic,
            "the first frame has nothing ahead"
        );
        assert_eq!(s.counts(), (0, 0));
        assert!(drive(&mut s, 2).unwrap().first);
        assert!(!drive(&mut s, 2).unwrap().first);
        assert_eq!(drive(&mut s, 2).unwrap().steps, 4..6);
        s.completed();
        assert_eq!(s.show(2, false), Shown::Network);
        assert_eq!(s.counts(), (1, 0));
        // held over many refreshes: no recomputation, no counting
        for _ in 0..50 {
            s.completed();
            assert_eq!(s.show(2, false), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn a_frame_that_does_not_finish_is_classic_counted_and_its_run_dropped() {
        let mut s = Scheduler::new(vec![0..2, 2..4, 4..6]);
        s.show(1, false);
        drive(&mut s, 2);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, false), Shown::Classic);
        assert_eq!(s.counts(), (0, 1));
        assert!(s.step().is_none(), "the run is gone, never finished late");
        s.completed();
        assert!(!s.refresh_due());
        // the next frame starts clean
        assert!(s.wants(3));
    }

    #[test]
    fn pause_with_a_finished_run_keeps_the_output_and_never_recomputes() {
        let mut s = Scheduler::new(Vec::from([0..3]));
        s.show(1, false);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true), Shown::Network);
        for _ in 0..20 {
            s.completed();
            assert!(!s.wants(2) && s.step().is_none());
            assert_eq!(s.show(2, true), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn pause_with_an_unfinished_run_goes_on_and_updates_once() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        s.show(1, false);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true), Shown::Classic);
        assert_eq!(s.counts(), (0, 1));
        assert!(!s.refresh_due());
        assert_eq!(s.step().unwrap().steps, 1..2);
        s.completed();
        assert_eq!(s.show(2, true), Shown::Classic);
        assert_eq!(s.step().unwrap().steps, 2..3);
        s.completed();
        assert!(s.refresh_due(), "the last slice finished: draw once more");
        assert_eq!(s.show(2, true), Shown::Network);
        assert!(!s.refresh_due());
        // counted late once and never also done; nothing more runs
        assert_eq!(s.counts(), (0, 1));
        assert!(s.step().is_none());
    }

    /// One frame: the shown frame changes, a run for the next one gets `slices_per_frame` slices.
    fn play(s: &mut Scheduler, frame: u64, slices_per_frame: usize) -> Shown {
        s.completed();
        let shown = s.show(frame, false);
        for _ in 0..slices_per_frame {
            s.completed();
            if s.wants(frame + 1) {
                s.begin(frame + 1);
            }
            s.step();
        }
        shown
    }

    #[test]
    fn a_plan_with_more_slices_than_the_frame_has_refreshes_settles_at_the_48th_late_frame() {
        // 6 slices but 4 refreshes a frame: no run can ever have all its refreshes, so no late
        // frame is a fair one; the backstop of any late frame in a row ends it.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4, 4..5, 5..6]);
        assert_eq!(play(&mut s, 1, 4), Shown::Classic);
        for frame in 2..=48 {
            assert_eq!(play(&mut s, frame, 4), Shown::Classic);
            assert!(!s.settled_late(), "settled early, at frame {frame}");
        }
        assert_eq!(s.counts(), (0, 47), "the first frame is not counted");
        assert_eq!(play(&mut s, 49, 4), Shown::Classic);
        assert_eq!(s.counts(), (0, 48));
        assert!(s.settled_late());
    }

    #[test]
    fn a_network_slower_than_the_frame_settles_after_three_fair_late_frames() {
        // Every frame's run is given all its refreshes (4 slices, 4 refreshes) and its last slice is
        // never seen complete in time: late each time, and each time a fair one.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
        s.show(1, false);
        let mut frame = 1;
        for late in 1..=3u32 {
            s.begin(frame + 1);
            for _ in 0..4 {
                s.step();
            }
            frame += 1;
            assert_eq!(s.show(frame, false), Shown::Classic);
            assert_eq!(s.counts(), (0, u64::from(late)));
            assert_eq!(s.settled_late(), late == 3, "after {late} late frames");
        }
    }

    /// Refreshes of a card where each slice takes `per_slice` refreshes and the queue is serial; a
    /// frame is shown every `period` refreshes. The order is the player's: completed (only when the
    /// last slice submitted is done), show, begin, step.
    fn slow_card(s: &mut Scheduler, period: usize, per_slice: usize, frames: usize) -> Vec<bool> {
        let (mut gpu_free, mut last_done) = (0usize, 0usize);
        let mut settled = vec![];
        for t in 0..period * frames {
            if last_done <= t {
                s.completed();
            }
            if t % period == 0 {
                s.show((t / period) as u64 + 1, false);
                settled.push(s.settled_late());
            }
            let next = (t / period) as u64 + 2;
            if s.wants(next) {
                s.begin(next);
            }
            if s.step().is_some() {
                gpu_free = gpu_free.max(t) + per_slice;
                last_done = gpu_free;
            }
        }
        settled
    }

    #[test]
    fn a_card_that_takes_two_refreshes_a_slice_settles_after_three_frames_at_the_normal_period() {
        // 3 slices, a frame every 4 refreshes: every run is given its 3 refreshes (and a fourth) and
        // the card is still busy.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        let settled = slow_card(&mut s, 4, 2, 12);
        let first = settled.iter().position(|&x| x).expect("never settled");
        // frame 1 is not counted; frames 2, 3 and 4 are the three fair late ones
        assert_eq!(
            first,
            3,
            "settled at the {}th frame: {settled:?}",
            first + 1
        );
        assert_eq!(s.counts().0, 0);
        // the same card with a frame every 8 refreshes keeps up
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        let settled = slow_card(&mut s, 8, 2, 40);
        assert!(settled.iter().all(|&x| !x));
        let (done, late) = s.counts();
        assert!(done >= 38 && late <= 1, "{done} done, {late} late");
    }

    /// After a stall the frames that queued up are shown one refresh apart: late, but the network never had its refreshes.
    #[test]
    fn frames_shown_one_refresh_apart_after_a_stall_are_late_and_never_settle() {
        for stalled in [3u64, 10] {
            let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
            assert_eq!(play(&mut s, 1, 6), Shown::Classic);
            for frame in 2..=3 {
                assert_eq!(play(&mut s, frame, 6), Shown::Network, "frame {frame}");
            }
            assert_eq!(s.counts(), (2, 0));
            // the stall: the frames that were queued are shown one refresh apart
            let mut late = 0;
            let mut frame = 4;
            while late < stalled {
                if play(&mut s, frame, 1) == Shown::Classic {
                    late += 1;
                }
                assert!(!s.settled_late(), "settled at frame {frame}");
                frame += 1;
            }
            assert_eq!(s.counts().1, stalled, "every late frame is still counted");
            // then the normal period: the first of them still has only the refresh it was given,
            // the next ones are done and nothing was given up
            let late_before = s.counts().1;
            for _ in 0..2 {
                play(&mut s, frame, 6);
                frame += 1;
            }
            assert!(!s.settled_late());
            assert!(s.counts().1 <= late_before + 1);
            for _ in 0..5 {
                assert_eq!(play(&mut s, frame, 6), Shown::Network, "frame {frame}");
                frame += 1;
            }
            assert!(!s.settled_late());
        }
    }

    #[test]
    fn one_late_frame_among_good_ones_never_settles() {
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        play(&mut s, 1, 2);
        // frames 2.. get enough slices, except every fourth
        for frame in 2..=40u64 {
            let given = if frame % 4 == 1 { 1 } else { 2 };
            play(&mut s, frame, given);
            assert!(!s.settled_late(), "settled at frame {frame}");
        }
        let (done, late) = s.counts();
        assert!(done > 20 && late > 5, "{done} done, {late} late");
        // two late in a row, then a good frame, resets the run: four late in all, never settled
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        for (frame, given) in [
            (1, 2),
            (2, 1),
            (3, 1),
            (4, 2),
            (5, 2),
            (6, 1),
            (7, 1),
            (8, 1),
        ] {
            play(&mut s, frame, given);
            assert!(!s.settled_late(), "settled at frame {frame}");
        }
        assert_eq!(s.counts(), (3, 4));
    }

    #[test]
    fn a_seek_resets_the_late_run() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        for frame in 1..=3 {
            play(&mut s, frame, 1);
        }
        assert!(!s.settled_late());
        s.reset();
        for frame in 10..=12 {
            play(&mut s, frame, 1);
        }
        assert!(!s.settled_late(), "the frame after a seek is not late");
    }

    #[test]
    fn a_seek_in_the_middle_of_a_run_leaves_nothing_of_the_old_position() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        s.show(1, false);
        drive(&mut s, 2);
        s.completed();
        s.reset();
        assert!(s.step().is_none());
        // frame 2 arrives as the first frame at the new position: classic, not counted
        assert_eq!(s.show(2, false), Shown::Classic);
        assert_eq!(s.counts(), (0, 0));
        // an old finished run never matches a frame of the new position
        let mut t = Scheduler::new(Vec::from([0..1]));
        t.show(1, false);
        drive(&mut t, 2);
        t.completed();
        t.reset();
        assert_eq!(t.show(2, false), Shown::Classic);
    }

    #[test]
    fn a_source_at_23_976_on_165_hz_finishes_every_frame_with_slack() {
        // The network cost spread over 20 steps; refresh and frame times simulated.
        for (total, expect_all) in [(9.6, true), (11.4, false)] {
            let cut = slices(&[total / 20.0; 20], SLICE_BUDGET_MS);
            let mut s = Scheduler::new(cut.clone());
            let (refresh, frame) = (1000.0 / 165.0, 1001.0 / 24.0);
            let mut shown_frame = 0u64;
            let mut least_slack = i64::MAX;
            let mut finished_at: Option<usize> = None;
            for k in 0..4000usize {
                let t = k as f64 * refresh;
                // the frame on screen at refresh k, and the one decoded behind it
                let on_screen = (t / frame).floor() as u64 + 1;
                s.completed();
                if on_screen != shown_frame {
                    if let Some(f) = finished_at.take() {
                        least_slack = least_slack.min(k as i64 - f as i64 - 1);
                    }
                    shown_frame = on_screen;
                    s.show(on_screen, false);
                }
                if s.wants(on_screen + 1) {
                    s.begin(on_screen + 1);
                }
                if s.step().is_some() && s.run.as_ref().is_none_or(|r| r.next == cut.len()) {
                    finished_at = Some(k);
                }
            }
            let (done, late) = s.counts();
            if expect_all {
                assert!(late <= 1, "9.6 ms: {late} late of {done}");
                assert!(least_slack >= 1, "9.6 ms: spare {least_slack} refreshes");
            }
            eprintln!(
                "{total} ms: {} slices, finished {done}, late {late}, least spare {least_slack} refresh(es) = {:.1} ms",
                cut.len(),
                least_slack as f64 * refresh
            );
        }
    }
}
