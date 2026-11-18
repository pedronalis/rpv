//! The network spread over display refreshes: the cut of a plan into slices of at most
//! `SLICE_BUDGET_MS`, and the pure state machine that says, per refresh, what to record and
//! what a shown frame gets. No Vulkan here; the player drives it from `draw_quality`.
use std::ops::Range;

/// Network work allowed in one refresh.
pub const SLICE_BUDGET_MS: f64 = 2.0;

/// Network work allowed in one refresh for the paired plan (restoration 1x + RIFE, "rife2x"):
/// measured 18/11, 14.66 ms a frame fit 6 slices of 3.0 ms with no late frame.
pub const PAIRED_SLICE_BUDGET_MS: f64 = 3.0;

/// `RPV_NN_SLICE_MS`: a float from 0.5 to 6.0 replaces both budgets (a proof knob); anything else
/// is ignored.
fn parse_override(value: Option<&str>) -> Option<f64> {
    value
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| (0.5..=6.0).contains(v))
}
#[cfg(test)]
fn parse_budget(value: Option<&str>) -> f64 {
    parse_override(value).unwrap_or(SLICE_BUDGET_MS)
}
fn budget_for(override_ms: Option<f64>, paired: bool) -> f64 {
    override_ms.unwrap_or(if paired {
        PAIRED_SLICE_BUDGET_MS
    } else {
        SLICE_BUDGET_MS
    })
}

/// The slice budget of a plan: `paired` for the restoration 1x + RIFE plan. The override is read
/// once per process.
pub fn slice_budget_ms(paired: bool) -> f64 {
    static OVERRIDE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    budget_for(
        *OVERRIDE.get_or_init(|| parse_override(std::env::var("RPV_NN_SLICE_MS").ok().as_deref())),
        paired,
    )
}

/// Frames shown classic in a row, each with its own run having had all its refreshes, after which
/// the network is given up for the file. A frame shown while the presentation was catching up (no run
/// for it, or a run that had fewer refreshes than the plan has slices) is late but does not count here.
pub const SETTLE_AFTER_LATE: u32 = 3;
/// Backstop for a frame period shorter than the plan (no run can ever have all its refreshes): this
/// many late frames in a row, of any kind, give the network up too.
pub const SETTLE_AFTER_ANY_LATE: u32 = 48;
/// Paired plan: this many pairs in a row that wanted the invented picture and never showed it give
/// the plan up; covers the cold card (about 11 pairs) and the structural late pair after an open or seek.
pub const SETTLE_AFTER_LATE_PAIRS: u32 = 48;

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
    /// Monotonic nanoseconds when the run began. The run's age is display time, not a count of
    /// `step` calls: a card that cannot keep up loses draws (the first slice's fence is waited for and
    /// the next present sits behind the previous slice), so refreshes pass with no `step`.
    began_ns: u64,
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
    /// Starts the run for frame `id` at monotonic `now_ns`.
    pub fn begin(&mut self, id: u64, now_ns: u64) {
        self.run = Some(Run {
            id,
            next: 0,
            flying: false,
            began_ns: now_ns,
        });
    }
    /// The slice to record in this refresh, if a run is in flight and has any left.
    pub fn step(&mut self) -> Option<Step> {
        let run = self.run.as_mut()?;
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
    /// `now_ns` is the monotonic time of this draw and `refresh_ns` the output's refresh period (0
    /// when not known yet: no late frame is fair then).
    pub fn show(&mut self, id: u64, paused: bool, now_ns: u64, refresh_ns: u64) -> Shown {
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
                // Fair: this frame's own run began at least one refresh period per slice before
                // now (a run of N slices begun while frame k is shown is ready for frame k+1 shown
                // N refreshes later) and still missed. Any other late frame is the presentation
                // catching up.
                let needed = (self.slices.len() as u64).saturating_mul(refresh_ns);
                let fair = refresh_ns > 0
                    && self
                        .run
                        .as_ref()
                        .is_some_and(|r| r.id == id && now_ns.saturating_sub(r.began_ns) >= needed);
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

// "rife2x": the paired plan (restoration 1x + RIFE 4.26) with two deliveries per run. Wired to the
// card by step 5b; unused in the binary until then.

/// One slice of a paired run: `restore` steps of the restoration plan, then `rife` steps of the
/// RIFE runner (absolute step indices), recorded in this order in one command buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedSlice {
    pub restore: Range<usize>,
    pub rife: Range<usize>,
}

/// The slices of one run: the restoration's costs, then the costs of the RIFE steps `rife_steps`
/// (the range `Rife::push` returned; `rife` holds the cost of every RIFE step), cut by
/// [`slices`] as one sequence.
pub fn paired_slices(
    restore: &[f64],
    rife: &[f64],
    rife_steps: Range<usize>,
    budget: f64,
) -> Vec<PairedSlice> {
    let n = restore.len();
    let costs: Vec<f64> = restore
        .iter()
        .chain(&rife[rife_steps.clone()])
        .copied()
        .collect();
    let at = |i: usize| i.max(n) - n + rife_steps.start;
    slices(&costs, budget)
        .into_iter()
        .map(|r| PairedSlice {
            restore: r.start.min(n)..r.end.min(n),
            rife: at(r.start)..at(r.end),
        })
        .collect()
}

/// A slice to record, with the generation of the RIFE push it belongs to (`Rife::record` refuses
/// any other).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedStep {
    pub generation: u64,
    pub restore: Range<usize>,
    pub rife: Range<usize>,
    /// The first slice of the run: the input is converted from the frame's planes with it.
    pub first: bool,
}

/// A copy to record in this refresh's command buffer, before its slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copy2x {
    /// The restoration output (the restored `frame`) into restored store `store` (0 or 1).
    Restored { store: usize, frame: u64 },
    /// The RIFE output (the picture invented between `frame` and the frame after it) into the
    /// invented store.
    Invented { frame: u64 },
}

/// What the screen reads at this refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adopt {
    /// Restored store `i`.
    Store(usize),
    /// The invented store.
    Invented,
    /// The classic picture.
    Classic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub adopt: Adopt,
    /// The invented picture was wanted and is not ready: the frame's own picture instead.
    pub late_pair: bool,
}

/// A run to start: push the restored `id` into RIFE, with `cut` (no pair) when the run before was
/// not for the frame right before `id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub id: u64,
    pub cut: bool,
    /// The frame right before `id`: the invented picture of this run goes between it and `id`.
    pub before: u64,
}

/// What a store holds: a picture whose copy is recorded but not seen complete, or complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Empty,
    Writing(u64),
    Ready(u64),
}
impl Held {
    fn frame(self) -> Option<u64> {
        match self {
            Held::Empty => None,
            Held::Writing(f) | Held::Ready(f) => Some(f),
        }
    }
}

#[derive(Debug)]
struct PairedRun {
    id: u64,
    before: u64,
    generation: u64,
    slices: Vec<PairedSlice>,
    /// The run hands out the pair (before, id): its last step writes the RIFE output.
    pair: bool,
    next: usize,
    flying: bool,
    /// The slice that ends the restoration (its output is complete when it is).
    restore_end: usize,
    began_ns: u64,
}

/// One paired run at a time, for the nearest frame at most two ahead of the one on screen that has
/// no restored picture: the invented picture between frames `k` and `k + 1` is due half a frame
/// before `k + 1`, so in steady state the run for `k + 1` runs while `k - 1` is on screen.
///
/// Each run delivers twice: the restored frame (due when that frame is shown; a miss is classic and
/// drops the run, as [`Scheduler`]) and the invented picture (due at its instant; a miss is a late
/// pair, the run goes on and the late frame counters do not move). Restored pictures go through two
/// alternating stores and the invented one through a store of its own, each written only by a copy
/// this scheduler orders and only while no shown or coming instant reads it.
///
/// Per refresh, in this order: [`Self::completed`] (the previous command buffers are complete),
/// [`Self::frame`] (what the screen adopts), [`Self::copies`] (recorded first), [`Self::wants`]
/// then [`Self::begin`] (after `Rife::push`), [`Self::step`] (recorded after the copies).
#[derive(Debug)]
pub struct PairedScheduler {
    run: Option<PairedRun>,
    stores: [Held; 2],
    invented: Held,
    /// The restoration output holds this frame, complete and not copied yet.
    restored_out: Option<u64>,
    /// The RIFE output holds the picture after this frame, complete and not copied yet.
    invented_out: Option<u64>,
    shown: Option<u64>,
    ahead: [Option<u64>; 2],
    /// The frames seen on screen or ahead, in order (the newest few): what is behind the one on
    /// screen is never read again.
    order: std::collections::VecDeque<u64>,
    adopted: Adopt,
    last_begun: Option<u64>,
    fresh: bool,
    done: u64,
    late: u64,
    late_pairs: u64,
    pairs_shown: u64,
    late_in_a_row: u32,
    fair_late_in_a_row: u32,
    late_frame: Option<u64>,
    /// The frame whose invented instant was last counted (shown or late): once per frame.
    pair_frame: Option<u64>,
    /// The pair of the frame on screen: a refresh wanted the invented picture, one adopted it.
    pair_asked: bool,
    pair_got: bool,
    /// Pairs in a row that wanted the invented picture and never showed it.
    missed_pairs: u32,
}

impl Default for PairedScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl PairedScheduler {
    pub fn new() -> Self {
        Self {
            run: None,
            stores: [Held::Empty; 2],
            invented: Held::Empty,
            restored_out: None,
            invented_out: None,
            shown: None,
            ahead: [None; 2],
            order: std::collections::VecDeque::new(),
            adopted: Adopt::Classic,
            last_begun: None,
            fresh: true,
            done: 0,
            late: 0,
            late_pairs: 0,
            pairs_shown: 0,
            late_in_a_row: 0,
            fair_late_in_a_row: 0,
            late_frame: None,
            pair_frame: None,
            pair_asked: false,
            pair_got: false,
            missed_pairs: 0,
        }
    }
    /// As [`Scheduler::settled_late`] from restored deadlines (late pairs never feed those), or
    /// `SETTLE_AFTER_LATE_PAIRS` missed pairs in a row: the paired plan is refused for the file.
    pub fn settled_late(&self) -> bool {
        self.fair_late_in_a_row >= SETTLE_AFTER_LATE
            || self.late_in_a_row >= SETTLE_AFTER_ANY_LATE
            || self.missed_pairs >= SETTLE_AFTER_LATE_PAIRS
    }
    /// Frames whose restored picture was shown in time, and frames shown classic.
    pub fn counts(&self) -> (u64, u64) {
        (self.done, self.late)
    }
    /// Per pair, at its first refresh that wanted the invented picture: shown, or late (a later
    /// refresh of the same pair may still show it).
    pub fn pair_counts(&self) -> (u64, u64) {
        (self.pairs_shown, self.late_pairs)
    }
    /// A seek, an open, a resize: every run, output and store is forgotten (call `Rife::reset` too).
    pub fn reset(&mut self) {
        let counts = (self.done, self.late, self.late_pairs, self.pairs_shown);
        *self = Self::new();
        (self.done, self.late, self.late_pairs, self.pairs_shown) = counts;
    }
    /// `frame` is on screen or still to come: what it is stored in may be read.
    fn busy(&self, frame: u64) -> bool {
        let at = |f: u64| self.order.iter().position(|&o| o == f);
        match (at(frame), self.shown.and_then(at)) {
            (Some(f), Some(s)) => f >= s,
            _ => false,
        }
    }
    /// Call at the start of a refresh, after the previous command buffers completed.
    pub fn completed(&mut self) {
        for held in self.stores.iter_mut().chain([&mut self.invented]) {
            if let Held::Writing(f) = *held {
                *held = Held::Ready(f);
            }
        }
        let Some(run) = &mut self.run else { return };
        if !run.flying {
            return;
        }
        run.flying = false;
        if run.next == run.restore_end + 1 {
            self.restored_out = Some(run.id);
        }
        if run.next == run.slices.len() {
            if run.pair {
                self.invented_out = Some(run.before);
            }
            self.run = None;
        }
    }
    /// What frame `frame`, being drawn now, adopts. `ahead`: the two decoded frames after it, in
    /// order. `invented`: the picture rule wants the picture between `frame` and the next one at this
    /// instant. `paused`, `now_ns`, `refresh_ns` as [`Scheduler::show`].
    pub fn frame(
        &mut self,
        frame: u64,
        ahead: [Option<u64>; 2],
        invented: bool,
        paused: bool,
        now_ns: u64,
        refresh_ns: u64,
    ) -> Pick {
        let again = self.shown == Some(frame);
        self.shown = Some(frame);
        for id in std::iter::once(frame).chain(ahead.into_iter().flatten()) {
            if !self.order.contains(&id) {
                self.order.push_back(id);
            }
        }
        while self.order.len() > 8 {
            self.order.pop_front();
        }
        self.ahead = ahead;
        let mut store = self.stores.iter().position(|h| *h == Held::Ready(frame));
        if !again {
            // The pair of the frame before has ended: a pair that never asked leaves the count.
            if std::mem::take(&mut self.pair_got) {
                self.missed_pairs = 0;
            } else if self.pair_asked {
                self.missed_pairs += 1;
            }
            self.pair_asked = false;
            let fresh = std::mem::take(&mut self.fresh);
            if store.is_some() {
                if self.late_frame != Some(frame) {
                    self.done += 1;
                    self.late_in_a_row = 0;
                    self.fair_late_in_a_row = 0;
                }
            } else {
                if !fresh {
                    let fair = refresh_ns > 0
                        && self.run.as_ref().is_some_and(|r| {
                            let needed = (r.slices.len() as u64).saturating_mul(refresh_ns);
                            r.id == frame && now_ns.saturating_sub(r.began_ns) >= needed
                        });
                    self.late += 1;
                    self.late_in_a_row += 1;
                    if fair {
                        self.fair_late_in_a_row += 1;
                    }
                    self.late_frame = Some(frame);
                }
                // Classic for the whole frame, as `Scheduler`: its restoration is forgotten unless
                // paused on it (then the run goes on and `refresh_due` says when to draw again).
                if !paused {
                    if self.run.as_ref().is_some_and(|r| r.id == frame) {
                        self.run = None;
                    }
                    if self.restored_out == Some(frame) {
                        self.restored_out = None;
                    }
                    for held in &mut self.stores {
                        if held.frame() == Some(frame) {
                            *held = Held::Empty;
                        }
                    }
                }
            }
        } else if store.is_some() && !paused && self.adopted == Adopt::Classic {
            // Shown classic once: classic until the next frame.
            store = None;
        }
        // A run for a frame behind the one on screen is stale.
        if self.run.as_ref().is_some_and(|r| !self.busy(r.id)) {
            self.run = None;
        }
        let own = store.map_or(Adopt::Classic, Adopt::Store);
        let pick = if invented {
            let ready = self.invented == Held::Ready(frame);
            if self.pair_frame != Some(frame) {
                self.pair_frame = Some(frame);
                if ready {
                    self.pairs_shown += 1;
                } else {
                    self.late_pairs += 1;
                }
            }
            if ready {
                Pick {
                    adopt: Adopt::Invented,
                    late_pair: false,
                }
            } else {
                Pick {
                    adopt: own,
                    late_pair: true,
                }
            }
        } else {
            Pick {
                adopt: own,
                late_pair: false,
            }
        };
        self.pair_asked |= invented;
        self.pair_got |= pick.adopt == Adopt::Invented;
        self.adopted = pick.adopt;
        pick
    }
    /// Paused on a frame drawn classic whose restored picture has since been stored: draw again.
    pub fn refresh_due(&self) -> bool {
        self.adopted == Adopt::Classic
            && self
                .shown
                .is_some_and(|f| self.stores.contains(&Held::Ready(f)))
    }
    /// The copies to record first in this refresh: finished outputs into stores no shown or coming
    /// instant reads. Outputs of frames no longer on screen or ahead are dropped.
    pub fn copies(&mut self) -> Vec<Copy2x> {
        let mut out = Vec::new();
        if self.restored_out.is_some_and(|f| !self.busy(f)) {
            self.restored_out = None;
        }
        if self.invented_out.is_some_and(|f| !self.busy(f)) {
            self.invented_out = None;
        }
        if let Some(frame) = self.restored_out
            && let Some(store) =
                (0..2).find(|&i| self.stores[i].frame().is_none_or(|f| !self.busy(f)))
        {
            self.stores[store] = Held::Writing(frame);
            self.restored_out = None;
            out.push(Copy2x::Restored { store, frame });
        }
        // The invented store shows its picture while its first frame is on screen.
        if let Some(frame) = self.invented_out
            && self.invented.frame().is_none_or(|f| !self.busy(f))
        {
            self.invented = Held::Writing(frame);
            self.invented_out = None;
            out.push(Copy2x::Invented { frame });
        }
        out
    }
    /// The run to start, if any: none while a run is in flight or an output waits for its store.
    pub fn wants(&self) -> Option<Start> {
        if self.run.is_some() || self.restored_out.is_some() || self.invented_out.is_some() {
            return None;
        }
        let mut before = self.shown?;
        for id in self.ahead.into_iter().flatten() {
            if self.stores.iter().any(|h| h.frame() == Some(id)) {
                before = id;
                continue;
            }
            return Some(Start {
                id,
                cut: self.last_begun != Some(before),
                before,
            });
        }
        None
    }
    /// Starts the run `start` at monotonic `now_ns`, with the `generation` `Rife::push` returned,
    /// its `slices` ([`paired_slices`]) and whether the push handed out the pair.
    pub fn begin(
        &mut self,
        start: Start,
        generation: u64,
        slices: Vec<PairedSlice>,
        pair: bool,
        now_ns: u64,
    ) {
        let Some(restore_end) = slices.iter().rposition(|s| !s.restore.is_empty()) else {
            return;
        };
        self.last_begun = Some(start.id);
        self.run = Some(PairedRun {
            id: start.id,
            before: start.before,
            generation,
            slices,
            pair,
            next: 0,
            flying: false,
            restore_end,
            began_ns: now_ns,
        });
    }
    /// The slice to record in this refresh, after [`Self::copies`].
    pub fn step(&mut self) -> Option<PairedStep> {
        let run = self.run.as_mut()?;
        let slice = run.slices.get(run.next)?.clone();
        let first = run.next == 0;
        run.next += 1;
        run.flying = true;
        Some(PairedStep {
            generation: run.generation,
            restore: slice.restore,
            rife: slice.rife,
            first,
        })
    }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn drive(s: &mut Scheduler, next: u64) -> Option<Step> {
        s.completed();
        if s.wants(next) {
            s.begin(next, 0);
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
            s.show(1, false, 0, 0),
            Shown::Classic,
            "the first frame has nothing ahead"
        );
        assert_eq!(s.counts(), (0, 0));
        assert!(drive(&mut s, 2).unwrap().first);
        assert!(!drive(&mut s, 2).unwrap().first);
        assert_eq!(drive(&mut s, 2).unwrap().steps, 4..6);
        s.completed();
        assert_eq!(s.show(2, false, 0, 0), Shown::Network);
        assert_eq!(s.counts(), (1, 0));
        // held over many refreshes: no recomputation, no counting
        for _ in 0..50 {
            s.completed();
            assert_eq!(s.show(2, false, 0, 0), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn a_frame_that_does_not_finish_is_classic_counted_and_its_run_dropped() {
        let mut s = Scheduler::new(vec![0..2, 2..4, 4..6]);
        s.show(1, false, 0, 0);
        drive(&mut s, 2);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, false, 0, 0), Shown::Classic);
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
        s.show(1, false, 0, 0);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0), Shown::Network);
        for _ in 0..20 {
            s.completed();
            assert!(!s.wants(2) && s.step().is_none());
            assert_eq!(s.show(2, true, 0, 0), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn pause_with_an_unfinished_run_goes_on_and_updates_once() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        s.show(1, false, 0, 0);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0), Shown::Classic);
        assert_eq!(s.counts(), (0, 1));
        assert!(!s.refresh_due());
        assert_eq!(s.step().unwrap().steps, 1..2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0), Shown::Classic);
        assert_eq!(s.step().unwrap().steps, 2..3);
        s.completed();
        assert!(s.refresh_due(), "the last slice finished: draw once more");
        assert_eq!(s.show(2, true, 0, 0), Shown::Network);
        assert!(!s.refresh_due());
        // counted late once and never also done; nothing more runs
        assert_eq!(s.counts(), (0, 1));
        assert!(s.step().is_none());
    }

    /// The refresh period of the tests' clock, in nanoseconds.
    const R: u64 = 6_060_606;

    /// One frame: the shown frame changes, a run for the next one gets `slices_per_frame` refreshes,
    /// one slice each; `clock` is the monotonic time of the draw, advanced by one refresh a draw.
    fn play(s: &mut Scheduler, clock: &mut u64, frame: u64, slices_per_frame: usize) -> Shown {
        s.completed();
        let shown = s.show(frame, false, *clock, R);
        for _ in 0..slices_per_frame {
            s.completed();
            if s.wants(frame + 1) {
                s.begin(frame + 1, *clock);
            }
            s.step();
            *clock += R;
        }
        shown
    }

    #[test]
    fn a_plan_with_more_slices_than_the_frame_has_refreshes_settles_at_the_48th_late_frame() {
        let mut clock = 0u64;
        // 6 slices but 4 refreshes a frame: no run can ever have all its refreshes, so no late
        // frame is a fair one; the backstop of any late frame in a row ends it.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4, 4..5, 5..6]);
        assert_eq!(play(&mut s, &mut clock, 1, 4), Shown::Classic);
        for frame in 2..=48 {
            assert_eq!(play(&mut s, &mut clock, frame, 4), Shown::Classic);
            assert!(!s.settled_late(), "settled early, at frame {frame}");
        }
        assert_eq!(s.counts(), (0, 47), "the first frame is not counted");
        assert_eq!(play(&mut s, &mut clock, 49, 4), Shown::Classic);
        assert_eq!(s.counts(), (0, 48));
        assert!(s.settled_late());
    }

    #[test]
    fn a_network_slower_than_the_frame_settles_after_three_fair_late_frames() {
        // Every frame's run began four refresh periods before its frame is shown (4 slices) and
        // its last slice is never seen complete in time: late each time, and each time a fair one.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
        let mut now = 0;
        s.show(1, false, now, R);
        let mut frame = 1;
        for late in 1..=3u32 {
            s.begin(frame + 1, now);
            s.step();
            now += 4 * R;
            frame += 1;
            assert_eq!(s.show(frame, false, now, R), Shown::Classic);
            assert_eq!(s.counts(), (0, u64::from(late)));
            assert_eq!(s.settled_late(), late == 3, "after {late} late frames");
        }
    }

    #[test]
    fn the_fairness_boundary_is_one_refresh_period_per_slice_and_needs_a_known_period() {
        // a run of 4 slices begun at t = 0: frame shown 4 periods later is fair, 4 periods less
        // 1 ns is not, and with no refresh period known (0) nothing is
        for (shown_at, refresh, fair) in [
            (4 * R, R, true),
            (4 * R - 1, R, false),
            (10 * R, R, true),
            (R, R, false),
            (10 * R, 0, false),
        ] {
            let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
            s.show(1, false, 0, refresh);
            s.begin(2, 0);
            s.step();
            // three of these in a row settle only when each is fair
            assert_eq!(s.show(2, false, shown_at, refresh), Shown::Classic);
            assert_eq!(
                s.fair_late_in_a_row,
                u32::from(fair),
                "{shown_at} {refresh}"
            );
        }
        // a run for another frame, or none, is never fair
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, R);
        s.begin(3, 0);
        assert_eq!(s.show(2, false, 100 * R, R), Shown::Classic);
        assert_eq!(s.show(4, false, 100 * R, R), Shown::Classic);
        assert_eq!(s.fair_late_in_a_row, 0);
    }

    /// A card whose slices take `per_slice` refresh periods each on a serial queue, with the draws
    /// the real loop loses: a draw waits for the slice in flight (the first slice's fence, and the
    /// present that sits behind it), so the next draw is at the later of one refresh on and the end
    /// of the last slice submitted. A frame is due every `period` refreshes and is shown by the first
    /// draw at or after its time. Order in a draw: completed (when the last slice is done), show,
    /// begin, step. Stops when the scheduler settles. Returns, per frame shown, whether it had settled,
    /// the draws made and the refreshes that passed.
    fn slow_card(
        s: &mut Scheduler,
        period: u64,
        per_slice: u64,
        frames: u64,
    ) -> (Vec<bool>, u64, u64) {
        let (mut t, mut gpu_free, mut last_done) = (0u64, 0u64, 0u64);
        let (mut shown_frame, mut draws) = (0u64, 0u64);
        let mut settled = vec![];
        while shown_frame < frames {
            draws += 1;
            if last_done <= t {
                s.completed();
            }
            let on_screen = t / (period * R) + 1;
            if on_screen != shown_frame {
                shown_frame = on_screen;
                s.show(on_screen, false, t, R);
                settled.push(s.settled_late());
                if s.settled_late() {
                    break;
                }
            }
            if s.wants(on_screen + 1) {
                s.begin(on_screen + 1, t);
            }
            if s.step().is_some() {
                gpu_free = gpu_free.max(t) + per_slice * R;
                last_done = gpu_free;
            }
            t = (t + R).max(last_done);
        }
        (settled, draws, t / R)
    }

    #[test]
    fn a_card_that_loses_draws_to_its_slices_settles_after_three_late_frames() {
        // 3 slices of 3 refresh periods each, a frame every 4: the draw waits for the slice in
        // flight, so there are far fewer draws (and steps) than refreshes, and each run is still
        // 3 periods old and unfinished when its frame is shown.
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        let (settled, draws, refreshes) = slow_card(&mut s, 4, 3, 12);
        assert!(
            draws * 2 <= refreshes,
            "{draws} draws in {refreshes} refreshes"
        );
        let first = settled.iter().position(|&x| x).expect("never settled");
        // frame 1 is not counted: frames 2, 3 and 4 are the three fair late ones
        assert_eq!(first, 3, "settled at frame {}: {settled:?}", first + 1);
        assert_eq!(s.counts(), (0, 3));
        // the same card with a frame every 8 refreshes keeps up
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        let (settled, _, _) = slow_card(&mut s, 8, 2, 40);
        assert!(settled.iter().all(|&x| !x));
        let (done, late) = s.counts();
        assert!(done >= 38 && late <= 1, "{done} done, {late} late");
    }

    /// After a stall the frames that queued up are shown one refresh apart: late, but the network never had its refreshes.
    #[test]
    fn frames_shown_one_refresh_apart_after_a_stall_are_late_and_never_settle() {
        let mut clock = 0u64;
        for stalled in [3u64, 10] {
            let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
            assert_eq!(play(&mut s, &mut clock, 1, 6), Shown::Classic);
            for frame in 2..=3 {
                assert_eq!(
                    play(&mut s, &mut clock, frame, 6),
                    Shown::Network,
                    "frame {frame}"
                );
            }
            assert_eq!(s.counts(), (2, 0));
            // the stall: the frames that were queued are shown one refresh apart
            let mut late = 0;
            let mut frame = 4;
            while late < stalled {
                if play(&mut s, &mut clock, frame, 1) == Shown::Classic {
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
                play(&mut s, &mut clock, frame, 6);
                frame += 1;
            }
            assert!(!s.settled_late());
            assert!(s.counts().1 <= late_before + 1);
            for _ in 0..5 {
                assert_eq!(
                    play(&mut s, &mut clock, frame, 6),
                    Shown::Network,
                    "frame {frame}"
                );
                frame += 1;
            }
            assert!(!s.settled_late());
        }
    }

    #[test]
    fn one_late_frame_among_good_ones_never_settles() {
        let mut clock = 0u64;
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        play(&mut s, &mut clock, 1, 2);
        // frames 2.. get enough slices, except every fourth
        for frame in 2..=40u64 {
            let given = if frame % 4 == 1 { 1 } else { 2 };
            play(&mut s, &mut clock, frame, given);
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
            play(&mut s, &mut clock, frame, given);
            assert!(!s.settled_late(), "settled at frame {frame}");
        }
        assert_eq!(s.counts(), (3, 4));
    }

    #[test]
    fn a_seek_resets_the_late_run() {
        let mut clock = 0u64;
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        for frame in 1..=3 {
            play(&mut s, &mut clock, frame, 1);
        }
        assert!(!s.settled_late());
        s.reset();
        for frame in 10..=12 {
            play(&mut s, &mut clock, frame, 1);
        }
        assert!(!s.settled_late(), "the frame after a seek is not late");
    }

    #[test]
    fn a_seek_in_the_middle_of_a_run_leaves_nothing_of_the_old_position() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        s.show(1, false, 0, 0);
        drive(&mut s, 2);
        s.completed();
        s.reset();
        assert!(s.step().is_none());
        // frame 2 arrives as the first frame at the new position: classic, not counted
        assert_eq!(s.show(2, false, 0, 0), Shown::Classic);
        assert_eq!(s.counts(), (0, 0));
        // an old finished run never matches a frame of the new position
        let mut t = Scheduler::new(Vec::from([0..1]));
        t.show(1, false, 0, 0);
        drive(&mut t, 2);
        t.completed();
        t.reset();
        assert_eq!(t.show(2, false, 0, 0), Shown::Classic);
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
                    s.show(on_screen, false, 0, 0);
                }
                if s.wants(on_screen + 1) {
                    s.begin(on_screen + 1, (t * 1e6) as u64);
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

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod paired_tests {
    use super::*;

    const R: u64 = 6_060_606;

    #[test]
    fn the_paired_plan_gets_3_0_ms_the_others_2_0_and_the_override_wins() {
        assert_eq!(budget_for(None, true), 3.0);
        assert_eq!(budget_for(None, false), 2.0);
        assert_eq!(budget_for(None, false), SLICE_BUDGET_MS);
        assert_eq!(budget_for(Some(2.5), true), 2.5);
        assert_eq!(budget_for(Some(2.5), false), 2.5);
        assert_eq!(budget_for(parse_override(Some("4")), false), 4.0);
        assert_eq!(budget_for(parse_override(Some("9")), true), 3.0);
    }

    #[test]
    fn a_paired_run_is_cut_as_one_sequence_with_the_rife_steps_in_their_own_numbering() {
        let restore = [1.0, 1.0, 1.5];
        let rife = [0.5, 1.0, 1.0, 2.0, 0.5];
        let cut = paired_slices(&restore, &rife, 0..5, 3.0);
        assert_eq!(
            cut,
            vec![
                PairedSlice {
                    restore: 0..2,
                    rife: 0..0
                },
                PairedSlice {
                    restore: 2..3,
                    rife: 0..2
                },
                PairedSlice {
                    restore: 3..3,
                    rife: 2..4
                },
                PairedSlice {
                    restore: 3..3,
                    rife: 4..5
                },
            ]
        );
        // the push alone: only its steps
        let cut = paired_slices(&restore, &rife, 0..2, 3.0);
        assert_eq!(cut.last().unwrap().rife.end, 2);
    }

    /// RIFE's push bookkeeping as `rpv_nn::rife` keeps it: a pair only when the previous push's
    /// features step was recorded and the push is not a cut; steps of an older push are refused.
    struct Engine {
        generation: u64,
        previous: bool,
        pending: bool,
    }
    /// Every step costs one slice: restoration 2 steps, RIFE `PUSH` steps alone, `rife` in all.
    const RESTORE: usize = 2;
    const PUSH: usize = 1;
    impl Engine {
        fn new() -> Self {
            Self {
                generation: 0,
                previous: false,
                pending: false,
            }
        }
        fn push(&mut self, cut: bool, rife: usize) -> (u64, Range<usize>, bool) {
            self.generation += 1;
            let pair = self.previous && !cut;
            (self.previous, self.pending) = (false, true);
            (self.generation, if pair { 0..rife } else { 0..PUSH }, pair)
        }
        fn record(&mut self, generation: u64, steps: &Range<usize>) {
            assert_eq!(
                generation, self.generation,
                "a stale generation was handed out"
            );
            if steps.contains(&(PUSH - 1)) && self.pending {
                (self.pending, self.previous) = (false, true);
            }
        }
        fn reset(&mut self) {
            (self.previous, self.pending) = (false, false);
            self.generation += 1;
        }
    }

    /// A buffer's content: the frame it holds, the refresh it was written in, complete or not.
    type Tag = Option<(u64, u64, bool)>;

    /// The buffers as the card would hold them, written only by executing the scheduler's orders.
    /// Every read checks the content is the one wanted and was written in an earlier refresh.
    #[derive(Default)]
    struct Shadow {
        restore_out: Tag,
        rife_out: Tag,
        stores: [Tag; 2],
        invented: Tag,
        /// The run being recorded: its frame and the frame before it.
        run: Option<(u64, u64)>,
        adopted: Option<Adopt>,
        refresh: u64,
    }
    impl Shadow {
        fn adopt(&mut self, adopt: Adopt, frame: u64) {
            let r = self.refresh;
            match adopt {
                Adopt::Store(i) => {
                    let (f, w, done) = self.stores[i].expect("adopted an empty store");
                    assert!(
                        f == frame && done && w < r,
                        "store {i}: {f} at {w}, wanted {frame} at {r}"
                    );
                }
                Adopt::Invented => {
                    let (f, w, done) = self.invented.expect("adopted an empty invented store");
                    assert!(
                        f == frame && done && w < r,
                        "invented: {f} at {w}, wanted {frame} at {r}"
                    );
                }
                Adopt::Classic => {}
            }
            self.adopted = Some(adopt);
        }
        fn copy(&mut self, copy: Copy2x) {
            let r = self.refresh;
            match copy {
                Copy2x::Restored { store, frame } => {
                    assert_ne!(
                        self.adopted,
                        Some(Adopt::Store(store)),
                        "wrote the store on screen"
                    );
                    let (f, w, done) = self
                        .restore_out
                        .expect("copied an empty restoration output");
                    assert!(
                        f == frame && done && w < r,
                        "restoration output {f} at {w}, copy of {frame}"
                    );
                    self.stores[store] = Some((frame, r, true));
                }
                Copy2x::Invented { frame } => {
                    assert_ne!(
                        self.adopted,
                        Some(Adopt::Invented),
                        "wrote the invented store on screen"
                    );
                    let (f, w, done) = self.rife_out.expect("copied an empty RIFE output");
                    assert!(
                        f == frame && done && w < r,
                        "RIFE output {f} at {w}, copy of {frame}"
                    );
                    self.invented = Some((frame, r, true));
                }
            }
        }
        fn step(&mut self, step: &PairedStep, rife: usize, engine: &mut Engine) {
            let r = self.refresh;
            let (id, before) = self.run.expect("a step without a run");
            if !step.restore.is_empty() {
                self.restore_out = Some((id, r, step.restore.end == RESTORE));
            }
            if !step.rife.is_empty() {
                engine.record(step.generation, &step.rife);
                if step.rife.start == 0 {
                    // the colour pass reads the restored picture (same command buffer: in order)
                    let (f, _, done) = self.restore_out.expect("RIFE read no restored picture");
                    assert!(f == id && done, "RIFE read {f}, wanted {id} complete");
                }
                if step.rife.end == rife {
                    self.rife_out = Some((before, r, true));
                }
            }
        }
    }

    /// What a run of the scheduler showed, per file frame and per refresh.
    #[derive(Debug, Default)]
    struct Played {
        /// Frames shown classic, by frame.
        late: Vec<u64>,
        /// Frames whose invented instant showed their own picture.
        late_pairs: Vec<u64>,
        invented_shown: u64,
        settled_at: Option<u64>,
        /// The most missed pairs in a row seen.
        most_missed: u32,
    }

    /// `frames` file frames at 23.976 fps on a 165 Hz output, frame ids from 1, every pair distinct:
    /// per refresh the frame on screen and, in its second half, the invented picture. `rife`: RIFE
    /// steps of a paired run (one slice each, after the 2 restoration slices); `lost(r)`: no slice
    /// in refresh `r`; `seek_at`: a seek at that refresh.
    fn play(
        rife: usize,
        frames: u64,
        lost: impl Fn(u64) -> bool,
        seek_at: Option<u64>,
    ) -> (PairedScheduler, Played) {
        let mut s = PairedScheduler::new();
        let mut engine = Engine::new();
        let mut shadow = Shadow::default();
        let mut played = Played::default();
        let restore_costs = [3.0; RESTORE];
        let rife_costs = vec![3.0; rife];
        let (refresh_s, frame_s) = (1.0 / 165.0, 1001.0 / 24000.0);
        let mut offset = 0u64;
        let mut last_new = 0u64;
        for r in 0.. {
            if seek_at == Some(r) {
                s.reset();
                engine.reset();
                shadow.run = None;
                offset = 1000;
            }
            let t = r as f64 * refresh_s;
            let pos = t / frame_s;
            let k = pos.floor() as u64 + 1;
            if k > frames {
                break;
            }
            let frame = k + offset;
            let invented = pos.fract() >= 0.5;
            let now = r * R;
            shadow.refresh = r;
            s.completed();
            let pick = s.frame(
                frame,
                [Some(frame + 1), Some(frame + 2)],
                invented,
                false,
                now,
                R,
            );
            shadow.adopt(pick.adopt, frame);
            if frame != last_new {
                last_new = frame;
                if !matches!(pick.adopt, Adopt::Store(_) | Adopt::Invented) {
                    played.late.push(frame);
                }
            }
            if pick.late_pair && played.late_pairs.last() != Some(&frame) {
                played.late_pairs.push(frame);
            }
            if pick.adopt == Adopt::Invented {
                played.invented_shown += 1;
            }
            played.most_missed = played.most_missed.max(s.missed_pairs);
            if s.settled_late() && played.settled_at.is_none() {
                played.settled_at = Some(k);
            }
            for c in s.copies() {
                shadow.copy(c);
            }
            if let Some(start) = s.wants() {
                let (generation, steps, pair) = engine.push(start.cut, rife);
                let slices = paired_slices(&restore_costs, &rife_costs, steps, 3.0);
                s.begin(start, generation, slices, pair, now);
                shadow.run = Some((start.id, start.before));
            }
            if !lost(r)
                && let Some(step) = s.step()
            {
                shadow.step(&step, rife, &mut engine);
            }
        }
        (s, played)
    }

    #[test]
    fn five_or_six_slices_a_run_show_every_restored_and_invented_picture_in_time() {
        for rife in [3, 4] {
            let (s, p) = play(rife, 200, |_| false, None);
            eprintln!(
                "{} slices: {:?} counts {:?} pairs {:?}",
                RESTORE + rife,
                p.late,
                s.counts(),
                s.pair_counts()
            );
            assert!(
                p.late.iter().all(|&f| f <= 2),
                "{} slices: late {:?}",
                RESTORE + rife,
                p.late
            );
            assert!(
                p.late_pairs.iter().all(|&f| f <= 2),
                "{} slices: late pairs {:?}",
                RESTORE + rife,
                p.late_pairs
            );
            assert!(
                s.counts().0 >= 197 && s.pair_counts().0 >= 197,
                "{:?} {:?}",
                s.counts(),
                s.pair_counts()
            );
            assert!(!s.settled_late());
        }
    }

    #[test]
    fn a_slice_lost_every_ten_refreshes_makes_late_pairs_but_never_settles() {
        for rife in [3, 4] {
            let (s, p) = play(rife, 200, |r| r % 10 == 9, None);
            eprintln!(
                "{} slices, one lost in 10: late {:?}, late pairs {} {:?}",
                RESTORE + rife,
                p.late,
                p.late_pairs.len(),
                s.pair_counts()
            );
            assert!(!s.settled_late(), "{} slices settled", RESTORE + rife);
            assert_eq!(p.settled_at, None);
            // the slack absorbs it: no late pair after the first frame
            assert!(p.late_pairs.iter().all(|&f| f <= 2), "{:?}", p.late_pairs);
        }
    }

    #[test]
    fn a_slice_lost_every_five_refreshes_is_late_at_every_first_refresh_and_does_not_settle() {
        // 0.80 slices a refresh, 0.87 needed: the restored counters never settle; the invented
        // picture is late at each pair's first asking refresh but often adopted later in the half
        let (s, p) = play(4, 200, |r| r % 5 == 4, None);
        eprintln!(
            "6 slices, one lost in 5: most missed {}, invented refreshes {}, late {:?}, late pairs {}, settled {:?}",
            p.most_missed,
            p.invented_shown,
            p.late,
            p.late_pairs.len(),
            p.settled_at
        );
        assert!(p.late_pairs.len() > 10, "{:?}", s.pair_counts());
        assert!(
            s.fair_late_in_a_row < SETTLE_AFTER_LATE && s.late_in_a_row < SETTLE_AFTER_ANY_LATE
        );
        assert!(
            p.invented_shown > 0 && p.most_missed < SETTLE_AFTER_LATE_PAIRS,
            "{}",
            p.most_missed
        );
        assert!(!s.settled_late());
    }

    #[test]
    fn a_cold_stretch_of_eleven_late_pairs_never_settles_and_the_count_goes_back_to_0() {
        // a slice lost in five over the first 11 frames, then a warm card
        let cold = (11.0 * 1001.0 / 24000.0 * 165.0) as u64;
        let (s, p) = play(4, 200, |r| r < cold && r % 5 == 4, None);
        eprintln!(
            "cold: most missed {}, now {}",
            p.most_missed, s.missed_pairs
        );
        assert!(p.most_missed >= 9, "{}", p.most_missed);
        assert_eq!(p.settled_at, None);
        assert_eq!(s.missed_pairs, 0);
    }

    #[test]
    fn a_run_slower_than_a_frame_shows_some_invented_pictures_late_in_their_half_and_does_not_settle()
     {
        // 8 slices a run against 6.88 refreshes a frame: the restored counters never settle (a
        // miss falls back to one frame ahead). The first asking refresh of every pair is late, but
        // the invented picture often lands before the half frame ends and is adopted there, which
        // sets the missed pair count back to 0: it never passes 9. The shadow checks every read.
        let (s, p) = play(6, 200, |_| false, None);
        eprintln!(
            "8 slices: settled at {:?}, most missed {}, invented refreshes {}, counts {:?}, pairs {:?}",
            p.settled_at,
            p.most_missed,
            p.invented_shown,
            s.counts(),
            s.pair_counts()
        );
        assert_eq!(p.settled_at, None);
        assert!(p.most_missed < SETTLE_AFTER_LATE_PAIRS, "{}", p.most_missed);
        assert!(p.invented_shown > 0);
        assert!(
            s.fair_late_in_a_row < SETTLE_AFTER_LATE && s.late_in_a_row < SETTLE_AFTER_ANY_LATE
        );
        let (done, late) = s.counts();
        assert!(done > 150 && late > 10, "{done} done, {late} late");
        assert_eq!(
            s.pair_counts().0,
            0,
            "no invented picture is in time at its first refresh"
        );
    }

    #[derive(Clone, Copy)]
    enum P {
        Missed,
        Shown,
        /// A cut or a duplicate: no refresh asks for the invented picture.
        NoAsk,
    }

    /// One frame per entry, its restored picture always in time (the restored counters stay 0):
    /// a refresh without the invented picture, then one that asks for it.
    fn pairs(s: &mut PairedScheduler, first: u64, script: &[P]) -> u64 {
        let mut f = first;
        for &p in script {
            s.stores[0] = Held::Ready(f);
            s.frame(f, [Some(f + 1), Some(f + 2)], false, false, 0, R);
            if matches!(p, P::Shown) {
                s.invented = Held::Ready(f);
            }
            s.frame(
                f,
                [Some(f + 1), Some(f + 2)],
                !matches!(p, P::NoAsk),
                false,
                0,
                R,
            );
            f += 1;
        }
        // the next frame ends the last pair
        s.stores[0] = Held::Ready(f);
        s.frame(f, [Some(f + 1), Some(f + 2)], false, false, 0, R);
        f
    }

    #[test]
    fn forty_seven_missed_pairs_one_shown_forty_seven_missed_never_settle() {
        let mut s = PairedScheduler::new();
        let mut script = vec![P::Missed; 47];
        script.push(P::Shown);
        script.extend([P::Missed; 47]);
        pairs(&mut s, 1, &script);
        assert_eq!(s.missed_pairs, 47);
        assert!(!s.settled_late());
        pairs(&mut s, 200, &[P::Missed]);
        assert!(s.settled_late(), "the 48th in a row settles");
    }

    #[test]
    fn cuts_and_duplicates_between_missed_pairs_neither_count_nor_reset() {
        let mut s = PairedScheduler::new();
        let next = pairs(&mut s, 1, &[P::Missed; 30]);
        let next = pairs(&mut s, next, &[P::NoAsk; 20]);
        assert_eq!(s.missed_pairs, 30);
        pairs(&mut s, next, &[P::Missed; 17]);
        assert_eq!(s.missed_pairs, 47);
        assert!(!s.settled_late());
        pairs(&mut s, 500, &[P::NoAsk, P::Missed]);
        assert!(s.settled_late());
    }

    #[test]
    fn a_seek_starts_the_missed_pair_count_again() {
        let mut s = PairedScheduler::new();
        pairs(&mut s, 1, &[P::Missed; 40]);
        assert_eq!(s.missed_pairs, 40);
        s.reset();
        assert_eq!(s.missed_pairs, 0);
        pairs(&mut s, 1000, &[P::Missed; 40]);
        assert_eq!(s.missed_pairs, 40);
        assert!(!s.settled_late());
    }

    #[test]
    fn a_seek_in_the_middle_leaves_nothing_of_the_old_position() {
        // the shadow checks every read after the seek too; frame ids jump by 1000
        let (s, p) = play(4, 100, |_| false, Some(300));
        assert!(!s.settled_late());
        let after: Vec<_> = p.late.iter().filter(|&&f| f > 1000).collect();
        assert!(after.len() <= 2, "late after the seek: {after:?}");
        let mut s = PairedScheduler::new();
        s.frame(1, [Some(2), Some(3)], false, false, 0, R);
        let start = s.wants().unwrap();
        s.begin(
            start,
            1,
            vec![PairedSlice {
                restore: 0..2,
                rife: 0..1,
            }],
            false,
            0,
        );
        s.step();
        s.completed();
        s.reset();
        assert!(s.step().is_none() && s.copies().is_empty() && s.wants().is_none());
        let pick = s.frame(2, [Some(3), Some(4)], false, false, 10 * R, R);
        assert_eq!(pick.adopt, Adopt::Classic);
        assert_eq!(s.counts().1, 0, "the first frame after a seek is not late");
        let start = s.wants().unwrap();
        assert!(start.cut, "the first run after a seek pairs nothing");
    }

    #[test]
    fn an_abandoned_run_is_followed_by_a_run_that_does_not_pair() {
        let mut s = PairedScheduler::new();
        let mut engine = Engine::new();
        let slices_for = |steps: Range<usize>| paired_slices(&[3.0; 2], &[3.0; 4], steps, 3.0);
        s.frame(1, [Some(2), Some(3)], false, false, 0, R);
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.cut), (2, true));
        let (g2, steps, pair) = engine.push(start.cut, 4);
        s.begin(start, g2, slices_for(steps), pair, 0);
        // one restoration slice only: frame 2 comes before the features were recorded
        let step = s.step().unwrap();
        engine.record(step.generation, &step.rife);
        s.completed();
        assert_eq!(
            s.frame(2, [Some(3), Some(4)], false, false, 7 * R, R).adopt,
            Adopt::Classic
        );
        assert!(
            s.step().is_none(),
            "the run of the frame shown classic is dropped"
        );
        let start = s.wants().unwrap();
        assert_eq!(start.id, 3);
        assert!(!start.cut, "3 follows 2: the engine decides");
        let (g3, steps, pair) = engine.push(start.cut, 4);
        assert!(!pair, "2's features were never recorded: no pair");
        s.begin(start, g3, slices_for(steps), pair, 7 * R);
        while let Some(step) = s.step() {
            assert_eq!(step.generation, g3);
            engine.record(step.generation, &step.rife);
            s.completed();
            s.copies();
        }
        // the instant between 2 and 3 has no invented picture: a late pair, not a late frame
        let pick = s.frame(2, [Some(3), Some(4)], true, false, 10 * R, R);
        assert!(pick.late_pair);
        assert_eq!(s.pair_counts(), (0, 1));
        assert_eq!(s.counts(), (0, 1));
        // 3 is restored and shown; the run for 4 pairs (3, 4)
        s.completed();
        assert!(matches!(
            s.frame(3, [Some(4), Some(5)], false, false, 14 * R, R)
                .adopt,
            Adopt::Store(_)
        ));
        s.copies();
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.before, start.cut), (4, 3, false));
        assert!(engine.push(start.cut, 4).2);
    }

    #[test]
    fn pause_on_a_stored_instant_keeps_the_picture_and_never_recomputes() {
        let mut s = PairedScheduler::new();
        let one = || {
            vec![PairedSlice {
                restore: 0..2,
                rife: 0..1,
            }]
        };
        s.frame(1, [Some(2), Some(3)], false, false, 0, R);
        let start = s.wants().unwrap();
        s.begin(start, 1, one(), false, 0);
        s.step();
        s.completed();
        assert_eq!(s.copies(), vec![Copy2x::Restored { store: 0, frame: 2 }]);
        s.completed();
        let pick = s.frame(2, [Some(3), Some(4)], false, true, 7 * R, R);
        assert_eq!(pick.adopt, Adopt::Store(0));
        // the frames ahead are restored once each, then nothing runs
        let mut steps = 0;
        for i in 0..30 {
            s.completed();
            assert_eq!(
                s.frame(2, [Some(3), Some(4)], false, true, (8 + i) * R, R)
                    .adopt,
                Adopt::Store(0)
            );
            for c in s.copies() {
                assert!(
                    !matches!(c, Copy2x::Restored { store: 0, .. }),
                    "wrote the store on screen"
                );
            }
            if let Some(start) = s.wants() {
                s.begin(start, 2 + i, one(), false, 0);
            }
            steps += usize::from(s.step().is_some());
        }
        assert_eq!(steps, 2, "the two frames ahead once each, then nothing");
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn pause_with_an_unfinished_run_goes_on_and_updates_once() {
        let mut s = PairedScheduler::new();
        s.frame(1, [Some(2), Some(3)], false, false, 0, R);
        let start = s.wants().unwrap();
        s.begin(
            start,
            1,
            vec![
                PairedSlice {
                    restore: 0..1,
                    rife: 0..0,
                },
                PairedSlice {
                    restore: 1..2,
                    rife: 0..1,
                },
            ],
            false,
            0,
        );
        s.step();
        s.completed();
        assert_eq!(
            s.frame(2, [Some(3), Some(4)], false, true, R, R).adopt,
            Adopt::Classic
        );
        assert_eq!(s.counts(), (0, 1));
        assert!(s.step().is_some(), "the paused frame's run goes on");
        s.completed();
        s.frame(2, [Some(3), Some(4)], false, true, 2 * R, R);
        assert_eq!(s.copies(), vec![Copy2x::Restored { store: 0, frame: 2 }]);
        s.completed();
        assert!(s.refresh_due());
        assert_eq!(
            s.frame(2, [Some(3), Some(4)], false, true, 3 * R, R).adopt,
            Adopt::Store(0)
        );
        assert!(!s.refresh_due());
        assert_eq!(s.counts(), (0, 1), "counted late once, never also done");
    }
}
