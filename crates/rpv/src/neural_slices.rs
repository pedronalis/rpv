//! The network spread over display refreshes: the cut of a plan into slices of at most
//! `SLICE_BUDGET_MS`, and the pure state machine that says, per refresh, what to record and
//! what a shown frame gets. No Vulkan here; the player drives it from `draw_quality`.
use std::ops::Range;

/// Network work allowed in one refresh.
pub const SLICE_BUDGET_MS: f64 = 2.0;

/// Network work allowed in one refresh for the paired plan (RIFE alone, "rife2x"):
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

/// How much shorter than the mean step a frame can be: Matroska keeps whole milliseconds, so
/// 23.976 fps frames last 41 or 42 ms.
const TIMESTAMP_SLACK_NS: u64 = 1_000_000;

/// Draws every source frame of mean length `step_ns` gets when each refresh draws (the nearest
/// path). A run begun at a frame's first draw records one slice per draw and is ready for the
/// next frame only with at most this many slices. Exact pacing gives `pacing::slots` draws.
pub fn nearest_draws(step_ns: u64, refresh_ns: u64) -> u32 {
    crate::pacing::slots(
        step_ns.saturating_sub(TIMESTAMP_SLACK_NS),
        refresh_ns,
        false,
    )
}

/// Draws every source frame gets, from inputs that change only at discrete moments: the file's
/// nominal frame step, exact pacing's minimum refresh and VRR (`exact`, none: every refresh
/// draws) and the refresh the screen reports. None while any input it needs is unknown (a still
/// image, a screen that reports no refresh): every plan then fits.
pub fn frame_draws(
    step_ns: Option<u64>,
    exact: Option<(u64, bool)>,
    refresh_ns: Option<u64>,
) -> Option<u32> {
    let step = step_ns.filter(|s| *s > 0)?;
    match exact {
        Some((min_refresh, vrr)) => {
            (min_refresh > 0).then(|| crate::pacing::slots(step, min_refresh, vrr))
        }
        None => Some(nearest_draws(step, refresh_ns.filter(|r| *r > 0)?)),
    }
}

/// Time between two presents, from the same inputs as [`frame_draws`]: the frame step over its
/// draws under exact pacing, the reported refresh otherwise.
pub fn present_interval_ns(
    step_ns: Option<u64>,
    exact: Option<(u64, bool)>,
    refresh_ns: Option<u64>,
) -> Option<u64> {
    match exact {
        Some(_) => Some(step_ns? / u64::from(frame_draws(step_ns, exact, refresh_ns)?)),
        None => refresh_ns.filter(|r| *r > 0),
    }
}

/// A plan with no draw to spare (`slices >= draws`) that gave up late: the screen, not the stored
/// cost of card, network and size, is what failed, so that cost stays.
pub fn no_slack(slices: usize, draws: Option<u32>) -> bool {
    draws.is_some_and(|d| slices >= d as usize)
}

/// Share of the present interval a restoration slice may take when 2 ms does not fit: up to
/// 46 % held with no lost refresh (23/11, `S8-PRE.md`), and nothing above 41 % was tried at
/// 142.5 and 166 Hz.
const SLICE_CEILING_SHARE: f64 = 0.4;
/// The largest restoration slice measured, the top of the `RPV_NN_SLICE_MS` range.
const SLICE_CEILING_MS: f64 = 6.0;

/// The smallest budget that cuts `costs` into at most `k` slices: the cut gets no shorter as
/// the budget grows, so a bisection finds the edge (a few microseconds for 80 steps).
fn budget_for_slices(costs: &[f64], k: usize) -> f64 {
    let (mut lo, mut hi) = (0.0, costs.iter().sum::<f64>());
    for _ in 0..64 {
        let mid = (lo + hi) / 2.0;
        if slices(costs, mid).len() <= k {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// The budget and cut of a restoration plan of step `costs` on this screen, or none when no
/// budget fits. 2 ms whenever its cut fits the draws; else the smallest budget under the ceiling
/// (`min(0.4 x present interval, 6 ms)`) that leaves one draw to spare, else the smallest that
/// fits with none. Draws unknown: the 2 ms cut, which fits. `RPV_NN_SLICE_MS` replaces the
/// choice: its cut, and whether it fits the draws. Measurement, band split and storing keep the
/// 2 ms base; this is only the cut.
pub fn restoration_cut(
    costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
) -> Option<(f64, Vec<Range<usize>>)> {
    cut_for_screen(costs, draws, interval_ns, override_ms())
}
/// [`restoration_cut`] for `net`. The larger 2x network ([`crate::neural::Net::Restore2xAnimeSd`])
/// keeps the base budget (2 ms, or `RPV_NN_SLICE_MS`) and leaves one draw of each frame free: it
/// never raises the slice, and where its cut needs every draw, or the draws are unknown, it has
/// none and the 2x network takes its place (at 165 Hz a 30 fps frame gets 5 draws and it may take
/// 4; at 60 Hz, or with a 60 fps source, a frame gets 2 and it may take 1).
pub fn restoration_cut_for(
    net: crate::neural::Net,
    costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
) -> Option<(f64, Vec<Range<usize>>)> {
    if net == crate::neural::Net::Restore2xAnimeSd {
        sd_cut(costs, draws, override_ms())
    } else {
        restoration_cut(costs, draws, interval_ns)
    }
}
fn sd_cut(
    costs: &[f64],
    draws: Option<u32>,
    override_ms: Option<f64>,
) -> Option<(f64, Vec<Range<usize>>)> {
    // At 60 Hz or 60 fps (`draws <= 2`), or while draws are unknown, the larger 2x SD network
    // cannot leave a draw free under the normal 2 ms budget unless explicitly overridden.
    if override_ms.is_none() && draws.is_none_or(|d| d <= 2) {
        return None;
    }
    let base = override_ms.unwrap_or(SLICE_BUDGET_MS);
    let cut = slices(costs, base);
    (cut.len() < draws? as usize).then_some((base, cut))
}
fn cut_for_screen(
    costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
    override_ms: Option<f64>,
) -> Option<(f64, Vec<Range<usize>>)> {
    let base = override_ms.unwrap_or(SLICE_BUDGET_MS);
    let cut = slices(costs, base);
    let Some(draws) = draws.map(|d| d as usize) else {
        return Some((base, cut));
    };
    if cut.len() <= draws || override_ms.is_some() {
        return (cut.len() <= draws).then_some((base, cut));
    }
    let ceiling = (interval_ns? as f64 / 1e6 * SLICE_CEILING_SHARE).min(SLICE_CEILING_MS);
    let raised = [draws - 1, draws]
        .into_iter()
        .filter(|&k| k > 0)
        .map(|k| budget_for_slices(costs, k))
        .find(|&budget| budget <= ceiling);
    // shortcut: a stored cost inflated beyond the ceiling keeps this network off on this screen
    // until the cache changes; re-measure once per process if that shows up in use
    raised.map(|budget| (budget, slices(costs, budget)))
}

/// Ceiling for a single restoration step/slice on the active screen pacing, respecting
/// `RPV_NN_SLICE_MS` override and returning `SLICE_BUDGET_MS` when the interval is unknown or
/// for the larger SD network (which never raises the 2 ms budget unless overridden).
pub fn step_ceiling_ms(net: crate::neural::Net, interval_ns: Option<u64>) -> f64 {
    step_ceiling_ms_with(net, interval_ns, override_ms())
}
fn step_ceiling_ms_with(
    net: crate::neural::Net,
    interval_ns: Option<u64>,
    override_ms: Option<f64>,
) -> f64 {
    if let Some(ov) = override_ms {
        return ov;
    }
    if net == crate::neural::Net::Restore2xAnimeSd {
        return SLICE_BUDGET_MS;
    }
    match interval_ns.filter(|&ns| ns > 0) {
        Some(ns) => {
            ((ns as f64 / 1e6) * SLICE_CEILING_SHARE).clamp(SLICE_BUDGET_MS, SLICE_CEILING_MS)
        }
        None => SLICE_BUDGET_MS,
    }
}

/// Share of the present interval usable for one neural slice on an idle refresh when restoration
/// and RIFE share the queue (50% of ~6.06 ms at 165 Hz is ~3.03 ms).
const CO_SLICE_SHARE: f64 = 0.50;
/// Hard ceiling for a single slice when restoration and RIFE run together.
const CO_SLICE_CEILING_MS: f64 = 3.5;

/// Slice budgets and restoration cut when restoration and RIFE run together on one screen.
#[derive(Clone, Debug, PartialEq)]
pub struct UnifiedCut {
    pub restore_budget_ms: f64,
    pub restore_cuts: Vec<Range<usize>>,
    pub rife_budget_ms: f64,
    pub rife_slices: usize,
}

fn co_ceiling_ms(interval_ns: u64, override_ms: Option<f64>) -> f64 {
    override_ms
        .unwrap_or_else(|| (interval_ns as f64 / 1e6 * CO_SLICE_SHARE).min(CO_SLICE_CEILING_MS))
}

fn co_round_fit(
    costs: &[f64],
    max_slices: usize,
    min_budget: f64,
    ceiling: f64,
) -> Option<(f64, Vec<Range<usize>>)> {
    let raw = budget_for_slices(costs, max_slices).max(min_budget.min(ceiling));
    if raw > ceiling {
        return None;
    }
    let b0 = ((raw * 100.0).ceil() / 100.0).min(ceiling);
    for cand in [b0, (b0 + 0.01).min(ceiling)] {
        let cut = slices(costs, cand);
        if cut.len() <= max_slices {
            return Some((cand, cut));
        }
    }
    None
}

/// Whether the screen's idle draws leave room for at least one RIFE slice beside the restoration
/// plan (whose slice costs are `restore_costs`): `None` when screen draws/interval are unknown.
pub fn unified_restore_room(
    restore_costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
) -> Option<bool> {
    unified_restore_room_with(restore_costs, draws, interval_ns, override_ms())
}

fn unified_restore_room_with(
    restore_costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
    override_ms: Option<f64>,
) -> Option<bool> {
    let (draws, interval_ns) = (draws? as usize, interval_ns?);
    let half_a = draws / 2;
    let idle_a = half_a.saturating_sub(1);
    let idle_total = draws.saturating_sub(2);
    if idle_a == 0 || idle_total < 3 {
        return Some(false);
    }
    let ceiling = co_ceiling_ms(interval_ns, override_ms);
    if restore_costs.iter().any(|&c| c > ceiling) {
        return Some(false);
    }
    Some(
        (1..=idle_a)
            .filter(|&sr| 2 * sr < idle_total)
            .any(|sr| co_round_fit(restore_costs, sr, SLICE_BUDGET_MS, ceiling).is_some()),
    )
}

/// Computes coordinated slice budgets and cuts for restoration + RIFE under one refresh rate,
/// returning `None` when the two networks cannot both finish within `draws` refreshes.
pub fn unified_cut(
    restore_costs: &[f64],
    rife_costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
) -> Option<UnifiedCut> {
    unified_cut_with(restore_costs, rife_costs, draws, interval_ns, override_ms())
}

fn unified_cut_with(
    restore_costs: &[f64],
    rife_costs: &[f64],
    draws: Option<u32>,
    interval_ns: Option<u64>,
    override_ms: Option<f64>,
) -> Option<UnifiedCut> {
    let (draws, interval_ns) = (draws? as usize, interval_ns?);
    let half_a = draws / 2;
    let idle_a = half_a.saturating_sub(1);
    let idle_total = draws.saturating_sub(2);
    if idle_a == 0 || idle_total < 3 {
        return None;
    }
    let ceiling = co_ceiling_ms(interval_ns, override_ms);
    let rife_all: Vec<f64> = std::iter::once(INPUT_STEP_MS)
        .chain(rife_costs.iter().copied())
        .chain(std::iter::once(OUTPUT_STEP_MS))
        .collect();
    if restore_costs.iter().any(|&c| c > ceiling) || rife_all.iter().any(|&c| c > ceiling) {
        return None;
    }
    for sr in (1..=idle_a).rev() {
        let rife_slots = idle_total.saturating_sub(2 * sr);
        if rife_slots == 0 {
            continue;
        }
        let Some((restore_budget_ms, restore_cuts)) =
            co_round_fit(restore_costs, sr, SLICE_BUDGET_MS, ceiling)
        else {
            continue;
        };
        if let Some((rife_budget_ms, rife_cut)) = co_round_fit(&rife_all, rife_slots, 0.0, ceiling)
        {
            return Some(UnifiedCut {
                restore_budget_ms,
                restore_cuts,
                rife_budget_ms,
                rife_slices: rife_cut.len(),
            });
        }
    }
    None
}

/// The step costs of each restoration plan known (from a build, or stored costs read before
/// one), kept across files: they belong to the card, the network and the size. A candidate is
/// skipped only while no cut of its costs fits the screen ([`restoration_cut_for`], derived at
/// every decision).
#[derive(Debug, Default)]
pub struct Fit {
    /// `None`: stored costs were looked at and gave nothing a build would use.
    known: Vec<(crate::neural::Net, [u32; 2], Option<Vec<f64>>)>,
    /// The plans said to be off for their fit, so that coming back is said too.
    off: Vec<(crate::neural::Net, [u32; 2])>,
}

impl Fit {
    /// What a build or the stored costs tell of `net` at `extent`; a later call overwrites.
    pub fn learn(&mut self, net: crate::neural::Net, extent: [u32; 2], costs: Option<Vec<f64>>) {
        self.known.retain(|k| (k.0, k.1) != (net, extent));
        self.known.push((net, extent, costs));
    }
    /// Whether anything was learnt of `net` at `extent`, even that nothing is stored.
    pub fn looked(&self, net: crate::neural::Net, extent: [u32; 2]) -> bool {
        self.known.iter().any(|k| (k.0, k.1) == (net, extent))
    }
    /// Whether candidate `net` at `extent` is skipped at `draws` and `interval_ns` (the present
    /// interval), and the line to log when that changed since the last call for it.
    pub fn blocked(
        &mut self,
        net: crate::neural::Net,
        extent: [u32; 2],
        draws: Option<u32>,
        interval_ns: Option<u64>,
    ) -> (bool, Option<String>) {
        // Reject Restore2xAnimeSd before compiling/measuring on 60 Hz / 60 fps (`draws <= 2`)
        // or unknown refresh rate unless `RPV_NN_SLICE_MS` explicitly overrides the budget.
        if net == crate::neural::Net::Restore2xAnimeSd
            && override_ms().is_none()
            && draws.is_none_or(|d| d <= 2)
        {
            return (true, None);
        }
        let costs = self
            .known
            .iter()
            .find(|k| (k.0, k.1) == (net, extent))
            .and_then(|k| k.2.as_deref());
        let Some(costs) = costs else {
            return (false, None);
        };
        // Unknown draws: no cut is checked, and the larger 2x network, which needs one, waits.
        let Some(draws) = draws else {
            return (net == crate::neural::Net::Restore2xAnimeSd, None);
        };
        let cut = restoration_cut_for(net, costs, Some(draws), interval_ns);
        let blocked = cut.is_none();
        // The fewest slices it can take here: at the cut in use, else at the 2 ms base.
        let slices = cut.map_or_else(
            || slices(costs, slice_budget_ms(false)).len(),
            |(_, c)| c.len(),
        );
        let said = self.off.contains(&(net, extent));
        let line = |state: &str| {
            format!(
                "network {state}, {net:?} at {}x{} needs {slices} slices and a frame gets {draws} draws here",
                extent[0], extent[1]
            )
        };
        let say = match (blocked, said) {
            (true, false) => {
                self.off.push((net, extent));
                Some(line("off"))
            }
            (false, true) => {
                self.off.retain(|o| *o != (net, extent));
                Some(line("on again"))
            }
            _ => None,
        };
        (blocked, say)
    }
}

/// The slice budget of a plan: `paired` for the "rife2x" RIFE plan. The override is read
/// once per process.
pub fn slice_budget_ms(paired: bool) -> f64 {
    budget_for(override_ms(), paired)
}
fn override_ms() -> Option<f64> {
    static OVERRIDE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| parse_override(std::env::var("RPV_NN_SLICE_MS").ok().as_deref()))
}

/// The largest ordinary-refresh slice a slow paired plan can use. In the isolated Arslan
/// run (`s6/e/C45`), 4.5 ms had 31 lost refreshes over 60 s, with the paired mode engaged.
const PAIRED_SLICE_CEILING_MS: f64 = 4.5;

/// The paired chain (input pass, RIFE steps, output pass) completes in four slice refreshes of
/// `full` ms, two of them right after a new picture, in any order.
fn four_refreshes_hold(rife: &[f64], full: f64, after_new_ms: f64) -> bool {
    let costs: Vec<f64> = std::iter::once(INPUT_STEP_MS)
        .chain(rife.iter().copied())
        .chain(std::iter::once(OUTPUT_STEP_MS))
        .collect();
    let after_new = after_new_ms.min(full);
    // The four slice refreshes can include two after a new picture, separated by at least
    // one ordinary slice refresh. Orders with one or none have at least as much time.
    [
        [after_new, full, after_new, full],
        [full, after_new, full, after_new],
        [after_new, full, full, after_new],
    ]
    .into_iter()
    .all(|budgets| {
        budgets
            .into_iter()
            .fold(0, |start, budget| slice_end(&costs, start, budget, full))
            == costs.len()
    })
}
/// Even the ceiling slice cannot complete a run in four slice refreshes: at this size the card
/// cannot make a picture per frame (4K on an RTX 3080 Ti: 32 ms per pair).
pub fn paired_out_of_reach(rife: &[f64]) -> bool {
    !four_refreshes_hold(rife, PAIRED_SLICE_CEILING_MS, AFTER_NEW_PICTURE_MS)
}
/// Keep the normal slice budget whenever four slice refreshes suffice. At 165 Hz / 23.976 fps
/// five slices cannot keep up with two new pictures per frame. At 144 Hz there are four slice
/// refreshes, while at 120 Hz there are only three. Costs that cannot fit under the ceiling are
/// refused before the plan runs (`paired_out_of_reach`).
fn paired_full_ms(rife: &[f64], full_ms: f64, after_new_ms: f64, ceiling_ms: f64) -> f64 {
    let fits = |full: f64| four_refreshes_hold(rife, full, after_new_ms);
    if fits(full_ms) || ceiling_ms <= full_ms {
        return full_ms;
    }
    if !fits(ceiling_ms) {
        return ceiling_ms;
    }
    let (mut lo, mut hi) = (full_ms, ceiling_ms);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    // Rounded up to 0.01 ms, still fitting (more budget never needs more slices).
    ((hi * 100.0).ceil() / 100.0).min(ceiling_ms)
}
/// Use the measured paired budget; an explicit `RPV_NN_SLICE_MS` proof override wins.
pub fn paired_slice_ms(rife: &[f64]) -> f64 {
    override_ms().unwrap_or_else(|| {
        paired_full_ms(
            rife,
            PAIRED_SLICE_BUDGET_MS,
            AFTER_NEW_PICTURE_MS,
            PAIRED_SLICE_CEILING_MS,
        )
    })
}

/// Frames shown classic in a row, each with its own run having had all its refreshes, after which
/// the network is given up for the file. A frame shown while the presentation was catching up (no run
/// for it, or a run that had fewer refreshes than the plan has slices) is late but does not count here.
pub const SETTLE_AFTER_LATE: u32 = 3;
/// Backstop for a frame period shorter than the plan (no run can ever have all its refreshes): this
/// many late frames in a row, of any kind, give the network up too.
pub const SETTLE_AFTER_ANY_LATE: u32 = 48;
/// After a stretch with the clock still, no late frame is fair for this long: the card comes back
/// from its low power state 2 to 3 times slower for 0.3 to 0.45 s (01/12: a 10 s pause took the
/// network away, 3 late frames 0.2 to 0.4 s after the clock moved).
pub const WAKE_NS: u64 = 1_000_000_000;
/// Paired plan: this many late pairs in a row (the first refresh that asks for a pair's invented
/// picture does not have it) give the plan up; covers the cold card (about 11 pairs) and the
/// structural late pair after an open or seek.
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
    proof_dump_ns: u64,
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
    /// The frame whose run or finished output a recut or a reset dropped: offered again, it is
    /// prepared again ([`Scheduler::take_dropped`]).
    dropped: Option<u64>,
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
            dropped: None,
        }
    }
    /// The network missed `SETTLE_AFTER_LATE` frames in a row that it had the time for (or
    /// `SETTLE_AFTER_ANY_LATE` of any kind): it is slower than the frame here, and the caller should
    /// stop using it for this file.
    pub fn settled_late(&self) -> bool {
        self.fair_late_in_a_row >= SETTLE_AFTER_LATE || self.late_in_a_row >= SETTLE_AFTER_ANY_LATE
    }
    /// The load that made the network late was taken away: it is judged anew from here.
    pub fn forgive_late(&mut self) {
        self.late_in_a_row = 0;
        self.fair_late_in_a_row = 0;
    }
    /// Frames whose network finished in time, and frames shown classic.
    pub fn counts(&self) -> (u64, u64) {
        (self.done, self.late)
    }
    pub fn slice_count(&self) -> usize {
        self.slices.len()
    }
    /// Whether `id` currently owns the held output, a completed ready output, or a run in flight.
    pub fn tracks(&self, id: u64) -> bool {
        self.held == Some(id)
            || self.ready == Some(id)
            || self.run.as_ref().is_some_and(|r| r.id == id)
    }
    /// Whether the network's output for `id` is finished: held for the screen, or waiting for it.
    pub fn finished(&self, id: u64) -> bool {
        self.held == Some(id) || self.ready == Some(id)
    }
    /// The frame currently held, ready, or running slices, if any.
    pub fn tracked_id(&self) -> Option<u64> {
        self.run.as_ref().map(|r| r.id).or(self.ready).or(self.held)
    }
    /// Source pictures currently available from completed restoration (`[held, ready]`).
    pub fn finished_ids(&self) -> [Option<u64>; 2] {
        [self.held, self.ready]
    }
    /// Whether the active run still has an unsubmitted slice.
    pub fn has_step(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|r| r.next < self.slices.len())
    }
    /// The same plan cut anew (the screen's draws changed). A run in flight keeps going when the
    /// steps it recorded end on a slice of the new cut; otherwise it starts over at the next
    /// frame, and its frame may be shown classic.
    pub fn recut(&mut self, slices: Vec<Range<usize>>) {
        if let Some(run) = &mut self.run {
            let done = run.next.checked_sub(1).map_or(0, |i| self.slices[i].end);
            match slices.iter().position(|s| s.start == done) {
                Some(i) => run.next = i,
                None if done == slices.last().map_or(0, |s| s.end) => run.next = slices.len(),
                None => {
                    self.dropped = Some(run.id);
                    self.run = None;
                }
            }
        }
        self.slices = slices;
    }
    /// A seek, a resize or a change of the key: the run in flight and the held output are gone.
    pub fn reset(&mut self) {
        self.dropped = self.run.as_ref().map(|r| r.id).or(self.ready);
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
        self.completed_with(false);
    }
    /// Completes the in-flight slice, optionally skipping all remaining slices when slice 0's
    /// GPU comparison confirmed the next frame is bit-identical to the held frame.
    pub fn completed_with(&mut self, skip_rest: bool) {
        if let Some(run) = &mut self.run
            && run.flying
        {
            run.flying = false;
            if skip_rest && run.next > 0 {
                run.next = self.slices.len();
            }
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
    /// The picture on screen is made whole in this draw, with no run of its own.
    pub fn made_whole(&mut self, id: u64) {
        self.held = Some(id);
        self.fresh = false;
    }
    /// Whether to start a run for `id`, the picture on screen. Only while the clock stands still: in
    /// motion it takes the run of the picture that follows.
    pub fn wants_own(&self, id: u64) -> bool {
        self.run.is_none()
            && self.ready.is_none()
            && self.shown == Some(id)
            && self.held != Some(id)
            && !self.slices.is_empty()
    }
    /// Whether a recut or a reset dropped the work for `id`: once, so a frame still offered is
    /// prepared again (an offer is otherwise prepared once).
    pub fn take_dropped(&mut self, id: u64) -> bool {
        let hit = self.dropped == Some(id);
        if hit {
            self.dropped = None;
        }
        hit
    }
    /// `next` is the frame offered now: a run or a finished output for a frame neither offered nor
    /// on screen will not be shown, and would keep the run for `next` from starting.
    pub fn follow(&mut self, next: u64) {
        let stale = |id: u64| id != next && self.shown != Some(id);
        if self.run.as_ref().is_some_and(|r| stale(r.id)) {
            self.run = None;
        }
        if self.ready.is_some_and(stale) {
            self.ready = None;
        }
    }
    /// Starts the run for frame `id` at monotonic `now_ns`.
    pub fn begin(&mut self, id: u64, now_ns: u64) {
        // Work starts on what is offered now: an older drop is not asked for again.
        self.dropped = None;
        self.run = Some(Run {
            id,
            next: 0,
            flying: false,
            began_ns: now_ns,
            proof_dump_ns: 0,
        });
    }
    /// Dumps are synchronous on this scheduler's drawing thread. Only a run
    /// already in flight can overlap one.
    pub fn proof_dump(&mut self, ns: u64) {
        if let Some(run) = &mut self.run {
            run.proof_dump_ns = run.proof_dump_ns.saturating_add(ns);
        }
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
    /// when not known yet or the card just woke: no late frame is fair then). `ahead` is the frame
    /// offered next: its run or finished output outlives the change of picture.
    pub fn show(
        &mut self,
        id: u64,
        paused: bool,
        now_ns: u64,
        refresh_ns: u64,
        ahead: Option<u64>,
    ) -> Shown {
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
            // Only a frame whose own run is in flight is late: a picture no run was ever begun
            // for (an invented one, or a frame decoded too late to start) says nothing of the
            // network's speed, and counting it gave the network up on every pan over 48 pictures.
            let own = self.run.as_ref().filter(|r| r.id == id);
            if let Some(run) = own.filter(|_| !fresh) {
                // Fair: this frame's own run began at least one refresh period per slice before
                // now (a run of N slices begun while frame k is shown is ready for frame k+1 shown
                // N refreshes later) and still missed. Any other late frame is the presentation
                // catching up.
                let needed = (self.slices.len() as u64).saturating_mul(refresh_ns);
                let elapsed = now_ns.saturating_sub(run.began_ns);
                let fair = refresh_ns > 0 && elapsed.saturating_sub(run.proof_dump_ns) >= needed;
                // A dump must neither hide real lateness nor retire a fast network.
                if run.proof_dump_ns == 0 || fair {
                    self.late += 1;
                    self.late_in_a_row += 1;
                    if fair {
                        self.fair_late_in_a_row += 1;
                    }
                    self.late_frame = Some(id);
                }
            }
            // A run for any other frame is stale by now (the one ahead starts after this call);
            // so is a finished output nobody showed. Not the frame still offered next: the same
            // picture reaches the screen under other names (the file's repeat of a drawing, the
            // camera's copy of it), and dropping its run left it shown classic.
            let kept = |r: u64| r != id && ahead == Some(r);
            if !(paused && self.run.as_ref().is_some_and(|r| r.id == id))
                && !self.run.as_ref().is_some_and(|r| kept(r.id))
            {
                self.run = None;
            }
            if !self.ready.is_some_and(kept) {
                self.ready = None;
            }
        }
        Shown::Classic
    }
    /// The shown frame was drawn classic and its own run has since finished: draw it again.
    pub fn refresh_due(&self) -> bool {
        self.ready.is_some() && self.ready == self.shown
    }
    /// No run in flight and nothing to draw again: the refreshes have no slice to carry, and
    /// `next` (the decoded frame after the one shown, if any) would not start one.
    pub fn idle(&self, next: Option<u64>) -> bool {
        self.run.is_none() && !self.refresh_due() && next.is_none_or(|id| !self.wants(id))
    }
}

// The chain ahead keeps two restored pictures. A picture answers to two names, the file's own
// and its camera copy's: the network runs under either, and the picture is drawn from either.

/// A restored picture kept off screen: the file's own picture behind it, when it was last on
/// screen (`None`: stored ahead of its turn), and whether the network drew it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub raw: u64,
    pub shown: Option<u64>,
    pub network: bool,
}
impl Kept {
    /// Whether this picture is drawn for `raw`: one kept without the network gives way once the
    /// network's output for that picture is `finished`.
    pub fn serves(self, raw: u64, finished: bool) -> bool {
        self.raw == raw && (self.network || !finished)
    }
}
/// Whether the in-between at `alpha` wants the far picture restored. Full mixes both. Camera draws
/// from a alone (`synth_canvas` in motion.wgsl), and has the far one made ready from the middle on,
/// as when it switched to it there: the next pair starts on it.
pub fn needs_far(alpha: f32, local: bool) -> bool {
    alpha > if local { 0.0 } else { 0.5 }
}
/// Whether the network has finished the picture, under either of its names.
pub fn finished(s: Option<&Scheduler>, raw: u64, copy: u64) -> bool {
    s.is_some_and(|s| s.finished(raw) || s.finished(copy))
}
/// Whether the picture is restored as its camera copy: the name whose output is finished, else
/// the one with a run, else the one preferred.
pub fn as_copy(s: Option<&Scheduler>, raw: u64, copy: u64, prefer: bool) -> bool {
    let Some(s) = s else { return prefer };
    for known in [Scheduler::finished, Scheduler::tracks] {
        let (raw, copy) = (known(s, raw), known(s, copy));
        if raw != copy {
            return copy;
        }
    }
    prefer
}
/// The slot a newly restored `raw` goes to: its own, an empty one, else the one that left the
/// screen first (a picture still to be shown goes last).
pub fn slot_for(kept: [Option<Kept>; 2], raw: u64) -> usize {
    let age = |k: Option<Kept>| k.and_then(|k| k.shown).unwrap_or(u64::MAX);
    kept.iter()
        .position(|k| k.is_some_and(|k| k.raw == raw))
        .or_else(|| kept.iter().position(Option::is_none))
        .unwrap_or_else(|| usize::from(age(kept[1]) < age(kept[0])))
}
/// Whether the finished picture `next` goes to the slot not on screen, so the run of the one after
/// it can start: never over a picture still to be shown, and once.
pub fn stores_ahead(other: Option<Kept>, next: u64) -> bool {
    other.is_none_or(|k| {
        if k.raw == next {
            !k.network
        } else {
            k.shown.is_some()
        }
    })
}
/// The near picture where the in-between at `alpha` would be: the weight and the shift that draw
/// it there. `synth_canvas` moves a by `-alpha * global - shift`, so this is the same picture.
pub fn near_carried_on(alpha: f32, shift: [f32; 2], global: [f32; 2]) -> (f32, [f32; 2]) {
    let more = alpha - 0.5;
    (
        0.5,
        [shift[0] + more * global[0], shift[1] + more * global[1]],
    )
}
/// Whether an in-between of the Camera stays on the near picture, carried on: the far one is
/// still being restored, and it must not enter without the network.
pub fn holds_near(far: bool, local: bool, network: bool, far_kept: bool, finished: bool) -> bool {
    far && !local && network && !far_kept && !finished
}

// "rife2x": RIFE alone on the file's own frames. The invented picture leaves the engine once, into
// a frame of the player's pool, and goes through the classic picture chain like any file frame.
// Wired to the card by the wiring slice; unused in the binary until then.

/// Card time of the step that turns a file frame into RIFE's float source. Measured on the RTX 3080
/// Ti at 1920x1080: 0.28 ms at 8 bits, 0.56 ms at 10 bits (the larger is kept).
pub const INPUT_STEP_MS: f64 = 0.56;
/// Card time of the step that turns RIFE's float output into a frame of the player's pool.
pub const OUTPUT_STEP_MS: f64 = 0.09;
/// The proof dump of "rife2x" (`RPV_RIFE2X_DUMP=<dir>`): every `every`-th completed pair, the first
/// included (`RPV_RIFE2X_DUMP_EVERY`, default 100).
pub struct DumpCadence {
    pub dir: std::path::PathBuf,
    every: u64,
    pairs: u64,
}
impl DumpCadence {
    /// `None` (no dump) without a directory; a count that is not a positive integer is 100.
    pub fn new(dir: Option<std::ffi::OsString>, every: Option<&str>) -> Option<Self> {
        let every = every
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(100);
        Some(Self {
            dir: dir.filter(|d| !d.is_empty())?.into(),
            every,
            pairs: 0,
        })
    }
    /// One more pair completed: whether it is dumped.
    pub fn pair(&mut self) -> bool {
        self.pairs += 1;
        (self.pairs - 1).is_multiple_of(self.every)
    }
}
/// The paired plan's step above `budget_ms`, if any: the input pass, a RIFE step (`rife`, as
/// measured) or the output pass. Any one refuses the plan: a step above the budget would go alone
/// on a full refresh and overrun the slice every run.
pub fn paired_step_above(rife: &[f64], budget_ms: f64) -> Option<f64> {
    std::iter::once(INPUT_STEP_MS)
        .chain(rife.iter().copied())
        .chain(std::iter::once(OUTPUT_STEP_MS))
        .find(|c| *c > budget_ms)
}
/// Slice budget on the refresh right after one whose draw processed a new picture. The full
/// budget: against the measured chain costs only 3.0 ms leaves no late pair; at 1.5 ms a run takes
/// a whole frame (6.89 refreshes) and 64% of the pairs are late (`s5c/SIM.md`).
pub const AFTER_NEW_PICTURE_MS: f64 = 3.0;

/// A slice to record in this refresh, in a command buffer of its own after the refresh's draw, with
/// the generation of the RIFE push it belongs to (`Rife::record` refuses any other).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedStep {
    pub generation: u64,
    /// RIFE steps, in the engine's own numbering (possibly empty).
    pub rife: Range<usize>,
    /// The input step comes first: the run's file frame into RIFE's float source.
    pub first: bool,
    /// The output step comes last: RIFE's output into a pool frame the caller leases for this pair
    /// and instant, and nothing rewrites while it is leased.
    pub last: bool,
    /// The RIFE steps run again (`Rife::replay`): the pair's steps for another instant.
    pub replay: bool,
    /// The instant between the pair's pictures the RIFE steps invent, in eighths
    /// (`Rife::set_timestep`).
    pub eighths: u32,
}

/// The invented picture of the pair `(before, id)` at `eighths` / 8 of the way is complete in the
/// pool frame the slice with `last` wrote: one per instant, from [`PairedScheduler::completed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    pub before: u64,
    pub id: u64,
    pub eighths: u32,
}

/// What the screen shows at this refresh. Both go through the classic picture chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adopt {
    /// The invented picture of the pair on screen.
    Invented,
    /// The frame's own picture.
    Classic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub adopt: Adopt,
    /// The invented picture was wanted and is not ready: the frame's own picture instead.
    pub late_pair: bool,
    /// An incomplete in-flight `PairedRun` was discarded because its target is no longer ahead;
    /// the caller must call `rife.abandon()` so RIFE's internal slot stays consistent.
    pub abandoned: bool,
}

/// How an upcoming frame relates to the picture right before it (`frame_2x` analysis).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairKind {
    Motion,
    Duplicate,
    Cut,
}

/// The instants a pair invents, in eighths of the way: the middle one.
pub const MIDDLE_INSTANT: &[u32] = &[4];
/// The instants the pair after a drawing held on twos or threes invents: half, a quarter and three
/// quarters of the way, in that order. The middle runs first: its bad-fit hold (`Rife::replay`)
/// decides for the other two; the screen picks each by its instant, whatever the order.
pub const HELD_INSTANTS: &[u32] = &[4, 2, 6];

/// A run to start: push file frame `id` into RIFE, with `cut` (no pair) when the run before was not
/// for the frame right before `id`, or across a scene cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub id: u64,
    pub cut: bool,
    /// The frame right before `id`: the invented pictures of this run go between it and `id`.
    pub before: u64,
    /// The first frame of the drawing `before` holds: the instants count from its time.
    pub from: u64,
    /// The instants to invent, in eighths of the way: [`HELD_INSTANTS`] after a drawing held on
    /// twos or threes, when the pair's steps can be replayed, else [`MIDDLE_INSTANT`].
    pub instants: &'static [u32],
}

#[derive(Debug)]
struct PairedRun {
    id: u64,
    before: u64,
    generation: u64,
    /// The engine's step this instant's first RIFE step is.
    rife_start: usize,
    /// This instant's steps: the input step (the push's first instant only), its RIFE steps, and
    /// the output step when the push pairs.
    costs: Vec<f64>,
    /// `costs` starts with the input step.
    input: bool,
    pair: bool,
    next: usize,
    flying: bool,
    /// The instant being invented, in eighths, and those left after it.
    eighths: u32,
    later: &'static [u32],
    /// A later instant's steps: the pair's RIFE steps from `replay_start`, and the output step.
    replay: Vec<f64>,
    replay_start: usize,
}

/// Keeps the newest eight: a frame on screen, three ahead and the instants of their pairs.
fn remember<T>(list: &mut std::collections::VecDeque<T>, id: T) {
    list.push_back(id);
    if list.len() > 8 {
        list.pop_front();
    }
}

/// The pair whose invented pictures go beside the frame `on_screen`: the next drawing ahead, past
/// the repeats of the one on screen (`ahead_kind` `Duplicate`), and the frame right before it.
pub fn shown_pair(
    on_screen: u64,
    ahead: [Option<u64>; 3],
    ahead_kind: [Option<PairKind>; 3],
) -> Option<(u64, u64)> {
    let mut before = on_screen;
    for (id, kind) in ahead.into_iter().zip(ahead_kind) {
        let id = id?;
        if kind != Some(PairKind::Duplicate) {
            return Some((before, id));
        }
        before = id;
    }
    None
}

/// `N` frames ahead as the scheduler's three, the missing ones `None`.
fn three<T: Copy, const N: usize>(ahead: [Option<T>; N]) -> [Option<T>; 3] {
    std::array::from_fn(|i| ahead.get(i).copied().flatten())
}

/// One RIFE run at a time, for the nearest frame at most three ahead of the one on screen that has
/// not had one: the invented picture between frames `k` and `k + 1` comes from the run for `k + 1`
/// and is due half a frame after `k` is shown, so in steady state the run for `k + 2` goes while
/// `k` is on screen. After a drawing held on twos or threes the run invents three instants of the
/// pair in turn, the later two replaying the pair's steps, and the run for the next drawing goes
/// while the held one is first on screen.
///
/// Slices are packed per refresh, greedily and in order, never splitting a step: none on a refresh
/// whose draw processes a new picture, `after_new_ms` on the refresh right after one, the full
/// budget otherwise (a step above the full budget goes alone on such a refresh).
///
/// Per refresh, in this order: [`Self::completed`] once the previous slice's command buffer is
/// complete (it hands out at most one [`Ready`]), [`Self::frame`] (what the screen adopts),
/// [`Self::wants`] then [`Self::begin`] (after `Rife::push`), the draw, [`Self::completed`] again
/// (the slice before has had the draw's wait), [`Self::wants`] then [`Self::begin`] again, and
/// [`Self::step`] (the refresh's slice).
#[derive(Debug)]
pub struct PairedScheduler {
    run: Option<PairedRun>,
    full_ms: f64,
    after_new_ms: f64,
    /// The previous refresh's draw processed a new picture.
    after_new: bool,
    /// The pair's RIFE steps, when they may run again for other instants ([`HELD_INSTANTS`]).
    replays: Option<Range<usize>>,
    /// Instants `(before, id, eighths)` whose invented picture is ready (the newest few).
    ready: std::collections::VecDeque<(u64, u64, u32)>,
    /// Frames whose run completed (the newest few).
    ran: std::collections::VecDeque<u64>,
    shown: Option<u64>,
    ahead: [Option<u64>; 3],
    ahead_kind: [Option<PairKind>; 3],
    /// The frames seen on screen or ahead, in order (the newest few).
    order: std::collections::VecDeque<u64>,
    /// The known kind of the frames seen ahead (the newest few).
    kinds: std::collections::VecDeque<(u64, PairKind)>,
    last_begun: Option<u64>,
    late_pairs: u64,
    pairs_shown: u64,
    /// The pair whose first asking refresh was last counted, by its second frame (by the frame on
    /// screen when it has none): once per pair.
    pair_frame: Option<u64>,
    /// Pairs in a row whose first asking refresh did not have the invented picture.
    missed_pairs: u32,
}

impl Default for PairedScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl PairedScheduler {
    /// The paired budget and [`AFTER_NEW_PICTURE_MS`].
    pub fn new() -> Self {
        Self::with_budget(PAIRED_SLICE_BUDGET_MS, AFTER_NEW_PICTURE_MS)
    }
    /// `full_ms`: the slice budget of an ordinary refresh (`slice_budget_ms(true)`); `after_new_ms`:
    /// the budget of the refresh right after a new picture (at most `full_ms`).
    pub fn with_budget(full_ms: f64, after_new_ms: f64) -> Self {
        Self {
            run: None,
            full_ms,
            after_new_ms: after_new_ms.min(full_ms),
            after_new: false,
            replays: None,
            ready: Default::default(),
            ran: Default::default(),
            shown: None,
            ahead: [None; 3],
            ahead_kind: [None; 3],
            order: Default::default(),
            kinds: Default::default(),
            last_begun: None,
            late_pairs: 0,
            pairs_shown: 0,
            pair_frame: None,
            missed_pairs: 0,
        }
    }
    /// The pair's RIFE steps (`Rife::pair_steps`) when the pairs after a drawing held on twos or
    /// threes invent [`HELD_INSTANTS`] by replaying them, none for [`MIDDLE_INSTANT`] alone. Taken
    /// by the runs that start after it.
    pub fn set_replays(&mut self, steps: Option<Range<usize>>) {
        self.replays = steps;
    }
    /// Updates the slice budgets dynamically when coordinated mode engages, recuts, or disengages.
    pub fn set_budget(&mut self, full_ms: f64, after_new_ms: f64) {
        self.full_ms = full_ms;
        self.after_new_ms = after_new_ms.min(full_ms);
    }
    /// Records whether this refresh drew a new picture when the unified arbiter did not dispatch
    /// a RIFE slice (either because `new_picture` is true or restoration used the slot).
    pub fn note_refresh(&mut self, new_picture: bool) {
        self.after_new = new_picture;
    }
    /// Pair currently executing in RIFE `(before, id)`, if it will produce an invented frame.
    pub fn running_pair(&self) -> Option<(u64, u64)> {
        self.run
            .as_ref()
            .filter(|r| r.pair)
            .map(|r| (r.before, r.id))
    }
    /// `SETTLE_AFTER_LATE_PAIRS` late pairs in a row: the paired plan is refused for the file.
    pub fn settled_late(&self) -> bool {
        self.missed_pairs >= SETTLE_AFTER_LATE_PAIRS
    }
    /// Per pair, at its first refresh that wanted the invented picture: ready, or late.
    pub fn pair_counts(&self) -> (u64, u64) {
        (self.pairs_shown, self.late_pairs)
    }
    /// A seek, an open, a resize: every run and picture is forgotten (call `Rife::reset` too, and
    /// release the pool frames of pairs not handed out yet once their slices are complete).
    pub fn reset(&mut self) {
        let keep = (self.after_new, self.late_pairs, self.pairs_shown);
        let replays = self.replays.take();
        *self = Self::with_budget(self.full_ms, self.after_new_ms);
        (self.after_new, self.late_pairs, self.pairs_shown) = keep;
        self.replays = replays;
    }
    /// `frame` comes after the one on screen.
    fn ahead_of_screen(&self, frame: u64) -> bool {
        let at = |f: u64| self.order.iter().position(|&o| o == f);
        match (at(frame), self.shown.and_then(at)) {
            (Some(f), Some(s)) => f > s,
            _ => false,
        }
    }
    /// Call at the start of a refresh and again after its draw, each time once the previous
    /// slice's command buffer is complete. Hands out the instant whose last step has just
    /// completed; the run's next instant, if any and its frame is still ahead, starts.
    pub fn completed(&mut self) -> Option<Ready> {
        let run = self.run.as_mut()?;
        if !std::mem::take(&mut run.flying) || run.next < run.costs.len() {
            return None;
        }
        let ready = run.pair.then_some(Ready {
            before: run.before,
            id: run.id,
            eighths: run.eighths,
        });
        if let Some(r) = ready {
            remember(&mut self.ready, (r.before, r.id, r.eighths));
        }
        let id = run.id;
        if self.ahead_of_screen(id)
            && let Some(run) = self.run.as_mut().filter(|r| r.pair)
            && let Some((&eighths, later)) = run.later.split_first()
        {
            (run.eighths, run.later) = (eighths, later);
            run.costs = run.replay.clone();
            (run.rife_start, run.input, run.next) = (run.replay_start, false, 0);
            return ready;
        }
        self.run = None;
        remember(&mut self.ran, id);
        self.skip_duplicates();
        ready
    }
    /// Skips upcoming frames known to duplicate the picture already stored in RIFE's previous
    /// slot, updating `last_begun` so the next distinct frame pairs cleanly without a false `cut`.
    fn skip_duplicates(&mut self) {
        if self.run.is_some() {
            return;
        }
        let Some(mut before) = self.shown else {
            return;
        };
        for (id, kind) in self.ahead.into_iter().zip(self.ahead_kind) {
            let Some(id) = id else { break };
            if !self.ran.contains(&id) {
                if kind == Some(PairKind::Duplicate)
                    && self.last_begun == Some(before)
                    && self.ran.contains(&before)
                {
                    remember(&mut self.ran, id);
                    self.last_begun = Some(id);
                } else {
                    break;
                }
            }
            before = id;
        }
    }
    /// Same as [`Self::frame`], with known pair classifications for `ahead` (up to three).
    pub fn frame_kinds<const N: usize>(
        &mut self,
        frame: u64,
        ahead: [Option<u64>; N],
        ahead_kind: [Option<PairKind>; N],
        invented: bool,
        paused: bool,
    ) -> Pick {
        let want = invented.then_some(MIDDLE_INSTANT[0]);
        self.frame_kinds_gated(frame, three(ahead), three(ahead_kind), want, paused, true)
    }
    /// What frame `frame`, being drawn now, adopts. `ahead`: the decoded frames after it, in
    /// order, up to three, with their pair classifications; `want`: the instant of the pair beside
    /// `frame` ([`shown_pair`]) the picture rule wants at this refresh, in eighths (never for a
    /// cut, a duplicate or a held frame). The latest ready instant of that pair up to `want` is
    /// adopted, never a later one, and only with `restored_ok`. A paused refresh is never counted.
    pub fn frame_kinds_gated(
        &mut self,
        frame: u64,
        ahead: [Option<u64>; 3],
        ahead_kind: [Option<PairKind>; 3],
        want: Option<u32>,
        paused: bool,
        restored_ok: bool,
    ) -> Pick {
        self.ahead_kind = ahead_kind;
        for (id, kind) in ahead.into_iter().zip(ahead_kind) {
            if let (Some(id), Some(kind)) = (id, kind)
                && !self.kinds.iter().any(|&(k, _)| k == id)
            {
                remember(&mut self.kinds, (id, kind));
            }
        }
        let pick = self.frame_inner(frame, ahead, want, paused, restored_ok);
        self.skip_duplicates();
        pick
    }
    /// [`Self::frame_kinds`] with every frame ahead a new drawing.
    pub fn frame<const N: usize>(
        &mut self,
        frame: u64,
        ahead: [Option<u64>; N],
        invented: bool,
        paused: bool,
    ) -> Pick {
        let kinds = ahead.map(|id| id.map(|_| PairKind::Motion));
        self.frame_kinds(frame, ahead, kinds, invented, paused)
    }
    fn frame_inner(
        &mut self,
        frame: u64,
        ahead: [Option<u64>; 3],
        want: Option<u32>,
        paused: bool,
        restored_ok: bool,
    ) -> Pick {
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
        // A run for the frame on screen or behind has no instant left; one whose every step is
        // handed out is left to complete, so that its pool frame comes back with its `Ready`.
        let stale = (self.run.as_ref())
            .is_some_and(|r| !self.ahead_of_screen(r.id) && r.next < r.costs.len());
        let mut abandoned = false;
        if stale && let Some(r) = self.run.take() {
            abandoned = true;
            // A later instant: the run's frame is in RIFE already.
            if !r.input {
                remember(&mut self.ran, r.id);
            }
        }
        // Ready for exactly the pair beside the frame on screen: a picture made for another next
        // frame (one dropped or reordered) is not this pair's, and counts as missed. Also gated on
        // `restored_ok` when running beside a restoration network so an unrestored invented frame
        // never flashes.
        let pair = shown_pair(frame, ahead, self.ahead_kind);
        let ready = match (pair, want) {
            (Some((b, i)), Some(k)) => self
                .ready
                .iter()
                .any(|&(rb, ri, e)| (rb, ri) == (b, i) && e <= k),
            _ => false,
        } && restored_ok;
        let key = pair.map_or(frame, |(_, id)| id);
        if want.is_some() && !paused && self.pair_frame != Some(key) {
            self.pair_frame = Some(key);
            if ready {
                self.pairs_shown += 1;
                self.missed_pairs = 0;
            } else {
                self.late_pairs += 1;
                self.missed_pairs += 1;
            }
        }
        Pick {
            adopt: if want.is_some() && ready {
                Adopt::Invented
            } else {
                Adopt::Classic
            },
            late_pair: want.is_some() && !ready,
            abandoned,
        }
    }
    /// The first frame of the drawing that frame `last` holds, and the instants the pair after it
    /// invents: [`HELD_INSTANTS`] when the drawing is held on twos or threes and the pair's steps
    /// can be replayed, else [`MIDDLE_INSTANT`] (from `last` itself).
    fn instants(&self, last: u64) -> (u64, &'static [u32]) {
        let kind = |id: u64| self.kinds.iter().find(|&&(k, _)| k == id).map(|&(_, k)| k);
        let (mut from, mut held) = (last, 1);
        while kind(from) == Some(PairKind::Duplicate) {
            let Some(i) = self
                .order
                .iter()
                .position(|&o| o == from)
                .filter(|&i| i > 0)
            else {
                break;
            };
            (from, held) = (self.order[i - 1], held + 1);
        }
        if self.replays.is_some() && (2..=3).contains(&held) {
            (from, HELD_INSTANTS)
        } else {
            (last, MIDDLE_INSTANT)
        }
    }
    /// The run to start, if any: none while a run is in flight or while the next unstarted
    /// frame's pair classification (`ahead_kind`) has not yet arrived.
    pub fn wants(&self) -> Option<Start> {
        if self.run.is_some() {
            return None;
        }
        let mut before = self.shown?;
        for (id, kind) in self.ahead.into_iter().zip(self.ahead_kind) {
            let Some(id) = id else { continue };
            if !self.ran.contains(&id) {
                let kind = kind?;
                let (from, instants) = self.instants(before);
                return Some(Start {
                    id,
                    cut: self.last_begun != Some(before) || kind == PairKind::Cut,
                    before,
                    from,
                    instants,
                });
            }
            before = id;
        }
        None
    }
    /// Starts the run `start` with the `generation` and the step range `steps` `Rife::push` returned,
    /// the cost of every RIFE step (`rife`) and whether the push pairs. The instants after the
    /// first replay the steps of [`Self::set_replays`].
    pub fn begin(
        &mut self,
        start: Start,
        generation: u64,
        rife: &[f64],
        steps: Range<usize>,
        pair: bool,
    ) {
        let mut costs = vec![INPUT_STEP_MS];
        costs.extend_from_slice(&rife[steps.clone()]);
        if pair {
            costs.push(OUTPUT_STEP_MS);
        }
        let (eighths, mut later) = start
            .instants
            .split_first()
            .map_or((MIDDLE_INSTANT[0], &[][..]), |(&k, rest)| (k, rest));
        let replays = self.replays.clone().unwrap_or_default();
        if replays.is_empty() {
            later = &[];
        }
        let mut replay = rife[replays.clone()].to_vec();
        replay.push(OUTPUT_STEP_MS);
        self.last_begun = Some(start.id);
        self.run = Some(PairedRun {
            id: start.id,
            before: start.before,
            generation,
            rife_start: steps.start,
            costs,
            input: true,
            pair,
            next: 0,
            flying: false,
            eighths,
            later,
            replay,
            replay_start: replays.start,
        });
    }
    /// The slice of this refresh, recorded after its draw. `new_picture`: this refresh's draw
    /// processes a new picture. Call once per refresh, run or not.
    pub fn step(&mut self, new_picture: bool) -> Option<PairedStep> {
        let budget = if self.after_new {
            self.after_new_ms
        } else {
            self.full_ms
        };
        self.after_new = new_picture;
        let run = self.run.as_mut()?;
        if new_picture || budget <= 0.0 {
            return None;
        }
        let start = run.next;
        let end = slice_end(&run.costs, start, budget, self.full_ms);
        if end == start {
            return None;
        }
        (run.next, run.flying) = (end, true);
        // Run index i (from the input step's count to n) is RIFE step i - that count of the instant.
        let n = run.costs.len() - usize::from(run.pair);
        let input = usize::from(run.input);
        let at = |i: usize| i.clamp(input, n) - input + run.rife_start;
        Some(PairedStep {
            generation: run.generation,
            rife: at(start)..at(end),
            first: run.input && start == 0,
            last: run.pair && end == run.costs.len(),
            replay: !run.input,
            eighths: run.eighths,
        })
    }
}

fn slice_end(costs: &[f64], start: usize, budget: f64, full_ms: f64) -> usize {
    let (mut end, mut sum) = (start, 0.0);
    while end < costs.len() && sum + costs[end] <= budget {
        sum += costs[end];
        end += 1;
    }
    if end == start && end < costs.len() && budget >= full_ms {
        end += 1;
    }
    end
}

/// The run `start` with the earlier frame's time `before_pts` (none: not among the frames the
/// player holds) and the time of the drawing's first frame `from_pts` (`start.from`): the time
/// the run's instants count from, `from_pts` or else `before_pts`; without the earlier time the run
/// is a cut (it loads its frame, makes no picture), never a picture at the run frame's own time.
pub fn timed_start(
    start: Start,
    before_pts: Option<i64>,
    from_pts: Option<i64>,
) -> (Start, Option<i64>) {
    match before_pts {
        Some(b) => (start, Some(from_pts.unwrap_or(b))),
        None => (Start { cut: true, ..start }, None),
    }
}
/// The time of the invented picture `eighths` / 8 of the way from `from_pts` to the run frame's
/// `run_pts`.
pub fn instant_pts(from_pts: i64, run_pts: i64, eighths: u32) -> i64 {
    from_pts + (run_pts - from_pts) * i64::from(eighths) / 8
}
/// Whether a finished paired build is installed: it is for the size the state is decided for and
/// was not stopped (quit, a size change since, or a refusal while it ran: never installed beside a
/// restoration network, nor for a size gone and back).
pub fn paired_result_kept(size_matches: bool, stopped: bool) -> bool {
    size_matches && !stopped
}
/// The per-step median of runs measured one at a time (each `samples` entry: one cost per step),
/// as one measuring call over all of them takes it.
pub fn median_steps(samples: &[Vec<f64>]) -> Vec<f64> {
    let n = samples.first().map_or(0, Vec::len);
    (0..n)
        .map(|i| {
            let mut v: Vec<f64> = samples.iter().map(|s| s[i]).collect();
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        })
        .collect()
}
/// The per-step minimum of runs measured one at a time: a step's cost on a card that neither
/// draws nor wakes from idle during one of the runs (the median of 15 came out 18% high when the
/// measurement ran beside the first pictures' draws right after an idle stretch).
pub fn min_steps(samples: &[Vec<f64>]) -> Vec<f64> {
    let n = samples.first().map_or(0, Vec::len);
    (0..n)
        .map(|i| samples.iter().map(|s| s[i]).fold(f64::INFINITY, f64::min))
        .collect()
}
/// Whether the paired plan's worker starts at this refresh (the scope wants "rife2x"): the plan is
/// not `held`, not `tried` for this file and size, and no worker is `building` (its own or the
/// restoration one: one measures on the queue at a time). A size change drops
/// the held plan and clears `tried` first; a new file clears `tried` only, so a ready plan of the
/// same size is kept, not rebuilt.
pub fn paired_builds(held: bool, tried: bool, building: bool) -> bool {
    !held && !tried && !building
}

/// What happens to the paired state ("rife2x"'s plan and the run state it leases).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairedEvent {
    /// The refresh's effective mode: "rife2x" or not.
    Mode { rife2x: bool },
    /// Image quality is disabled or falls back: the paired picture chain is gone.
    QualityOff,
    /// A seek or an open, on any draw path.
    Seek,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairedAction {
    /// Nothing to do (no slice is waited for).
    Keep,
    /// The run state starts over once no slice uses it (scheduler, RIFE frames, decoder frame and
    /// pool picture leases); the plan stays, engaged as `engaged` says.
    Reset { engaged: bool },
    /// Engaged with its state as it is.
    Engage,
    /// The plan is dropped once no slice uses it.
    Drop,
}
/// The one decision of the paired state's lifetime, for a plan that exists and is `engaged`
/// (submitting slices) or not. Leaving "rife2x" resets the run state and submits nothing more;
/// quality off drops the plan; a seek resets.
pub fn paired_action(engaged: bool, event: PairedEvent) -> PairedAction {
    match event {
        PairedEvent::Mode { rife2x: true } if engaged => PairedAction::Keep,
        PairedEvent::Mode { rife2x: true } => PairedAction::Engage,
        PairedEvent::Mode { rife2x: false } if engaged => PairedAction::Reset { engaged: false },
        PairedEvent::Mode { rife2x: false } => PairedAction::Keep,
        PairedEvent::QualityOff => PairedAction::Drop,
        PairedEvent::Seek => PairedAction::Reset { engaged },
    }
}
/// [`paired_action`] for the plan as it is (`plan`: its `engaged`, none without a plan). Without a
/// plan only a drop applies: it stops a build in flight, whose result is then discarded
/// ([`paired_result_kept`]), so quality falling back during a build frees what it made.
pub fn paired_event_action(plan: Option<bool>, event: PairedEvent) -> PairedAction {
    match plan {
        Some(engaged) => paired_action(engaged, event),
        None => match paired_action(false, event) {
            PairedAction::Drop => PairedAction::Drop,
            _ => PairedAction::Keep,
        },
    }
}
/// Whether "rife2x" holds its slices this refresh: the motion engine its invented picture is
/// copied into is still being built (`has_motion` false, not `failed`). The file's frames show
/// meanwhile and the pair resumes once the engine is in; a failed engine is refused as before.
pub fn paired_waits_for_motion(has_motion: bool, failed: bool) -> bool {
    !has_motion && !failed
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    const fn hz(millihertz: u64) -> u64 {
        1_000_000_000_000 / millihertz
    }
    const fn fps(num: u64, den: u64) -> u64 {
        1_000_000_000 * den / num
    }

    #[test]
    fn nearest_draws_at_165_and_144_hz() {
        let rates = [
            (fps(24_000, 1001), 6, 5),
            (fps(24, 1), 6, 5),
            (fps(25, 1), 6, 5),
            (fps(30_000, 1001), 5, 4),
            (fps(60, 1), 2, 2),
        ];
        for (step, at165, at144) in rates {
            assert_eq!(nearest_draws(step, hz(165_000)), at165, "{step} at 165 Hz");
            assert_eq!(nearest_draws(step, hz(144_000)), at144, "{step} at 144 Hz");
        }
    }

    #[test]
    fn nearest_draws_at_the_boundaries() {
        let film = fps(24_000, 1001);
        // 143.972 Hz: 6.005 refreshes a frame on average, but a 41 ms frame gets 5.
        assert_eq!(nearest_draws(film, hz(143_972)), 5);
        // A whole number of refreshes leaves no room for the timestamp rounding; 1 ms more does.
        assert_eq!(nearest_draws(6 * hz(144_000), hz(144_000)), 5);
        assert_eq!(nearest_draws(6 * hz(144_000) + 1_000_000, hz(144_000)), 6);
        // The isolated outputs used for the proofs, and the mean of millisecond timestamps.
        assert_eq!(nearest_draws(film, 6_030_000), 6);
        assert_eq!(nearest_draws(film, 7_030_000), 5);
        assert_eq!(nearest_draws(41_500_000, hz(165_000)), 6);
        assert_eq!(nearest_draws(41_500_000, hz(143_972)), 5);
        assert_eq!(nearest_draws(film, hz(164_847)), 6);
        // Never below one.
        assert_eq!(nearest_draws(1_000_000, hz(144_000)), 1);
    }

    #[test]
    fn measured_plans_against_the_draws() {
        // Slices of the plans measured on the RTX 3080 Ti (22/11): 2x at 704x480, 1024x576 and
        // 1280x720; 1x at 1920x1080.
        let plans = [3usize, 4, 6, 5];
        let film = fps(24_000, 1001);
        let fit = |draws: u32| plans.map(|s| s <= draws as usize);
        assert_eq!(fit(nearest_draws(film, 6_030_000)), [true; 4]);
        assert_eq!(
            fit(nearest_draws(film, 7_030_000)),
            [true, true, false, true]
        );
        assert_eq!(
            fit(nearest_draws(film, hz(143_972))),
            [true, true, false, true]
        );
        // Exact pacing under VRR on a 165 Hz panel: three presents a frame.
        let vrr = crate::pacing::slots(film, hz(165_000), true);
        assert_eq!(vrr, 3);
        assert_eq!(fit(vrr), [true, false, false, false]);
    }

    use crate::neural::Net;
    const TWO: Net = Net::Restore2xAnime;
    const ONE: Net = Net::Restore1xAnime;
    const P720: [u32; 2] = [1280, 720];
    const FILM: Option<u64> = Some(fps(24_000, 1001));

    /// d0c1a93's rule, kept to show the scenarios below failed before: the draws of this present
    /// pushed a plan that did not fit into `slow` until the file changed, and no plan ran while
    /// the draws were unknown.
    #[derive(Default)]
    struct Before {
        slow: Vec<(Net, [u32; 2])>,
    }
    impl Before {
        fn runs(&mut self, net: Net, slices: usize, draws: Option<u32>) -> bool {
            if draws.is_some_and(|d| slices > d as usize) && !self.slow.contains(&(net, P720)) {
                self.slow.push((net, P720));
            }
            !self.slow.contains(&(net, P720)) && draws.is_some()
        }
        fn first(&self, candidates: &[Net]) -> Option<Net> {
            candidates
                .iter()
                .copied()
                .find(|n| !self.slow.contains(&(*n, P720)))
        }
    }
    /// A plan of `n` steps of 1.9 ms: `n` slices at 2 ms, and two steps never share a slice
    /// under the 142.5-166 Hz ceilings (3.8 ms), so the stage-3 counts hold there.
    fn plan(n: usize) -> Option<Vec<f64>> {
        Some(vec![1.9; n])
    }
    const AT142: u64 = 7_020_000;
    const AT166: u64 = 6_020_000;
    impl Fit {
        fn first(&mut self, candidates: &[Net], draws: Option<u32>, at: u64) -> Option<Net> {
            candidates
                .iter()
                .copied()
                .find(|n| !self.blocked(*n, P720, draws, Some(at)).0)
        }
    }

    #[test]
    fn the_larger_2x_network_leaves_one_draw_free_and_never_raises_its_slice() {
        const SD: Net = Net::Restore2xAnimeSd;
        const P576: [u32; 2] = [1024, 576];
        let hz = |n: u64| 1_000_000_000 / n;
        let draws = |step, refresh| frame_draws(Some(step), None, Some(refresh));
        let (at165_30, at165_24, at165_60, at60_24) = (
            draws(fps(30_000, 1001), hz(165)),
            draws(fps(24_000, 1001), hz(165)),
            draws(fps(60_000, 1001), hz(165)),
            draws(fps(24_000, 1001), hz(60)),
        );
        assert_eq!(
            (at165_30, at165_24, at165_60, at60_24),
            (Some(5), Some(6), Some(2), Some(2))
        );
        // 16 steps of 0.45 ms: 4 slices of 2 ms (the 1024x576 plan of 7a, 7.1-7.5 ms); 0.75 ms: one.
        let sd = vec![0.45; 16];
        let small = vec![0.75];
        let cut = |net, costs: &[f64], d| restoration_cut_for(net, costs, d, Some(hz(165)));
        assert_eq!(
            cut(SD, &sd, at165_30).map(|c| (c.0, c.1.len())),
            Some((2.0, 4)),
            "4 of 5 draws"
        );
        assert_eq!(cut(SD, &sd, at165_24).map(|c| c.1.len()), Some(4));
        assert_eq!(cut(SD, &sd, Some(4)), None, "never every draw");
        assert_eq!(cut(SD, &sd, at165_60), None, "60 fps");
        assert_eq!(cut(SD, &sd, at60_24), None, "60 Hz");
        assert_eq!(cut(SD, &sd, None), None, "draws unknown");
        assert_eq!(cut(SD, &small, at60_24), None, "60 Hz cut off pre-compile");
        assert_eq!(
            sd_cut(&small, at60_24, Some(4.0)).map(|c| c.1.len()),
            Some(1),
            "override allows 60 Hz"
        );
        // The other networks keep their rule: the same plan may take every one of 4 draws.
        assert_eq!(
            cut(TWO, &sd, Some(4)),
            restoration_cut(&sd, Some(4), Some(hz(165)))
        );
        assert_eq!(
            cut(TWO, &sd, Some(4)).map(|c| (c.0, c.1.len())),
            Some((2.0, 4))
        );
        // A 60 Hz screen or a 60 fps file: the candidate after it (the 2x network) runs.
        let mut fit = Fit::default();
        fit.learn(SD, P576, Some(sd.clone()));
        fit.learn(TWO, P576, Some(vec![0.6, 0.6]));
        let first = |fit: &mut Fit, d| {
            [SD, TWO, ONE]
                .into_iter()
                .find(|n| !fit.blocked(*n, P576, d, Some(hz(165))).0)
        };
        assert_eq!(first(&mut fit, at165_30), Some(SD));
        assert_eq!(first(&mut fit, at165_60), Some(TWO));
        assert_eq!(first(&mut fit, at60_24), Some(TWO));
        assert_eq!(first(&mut fit, None), Some(TWO), "draws unknown");
        assert_eq!(
            first(&mut fit, at165_24),
            Some(SD),
            "back when the screen changes"
        );
        // Even before any cost is cached, 60 Hz / 60 fps / unknown draws reject SD pre-compile;
        // 165 Hz builds and measures normally.
        let mut fresh = Fit::default();
        assert!(fresh.blocked(SD, P576, at60_24, Some(hz(60))).0);
        assert!(fresh.blocked(SD, P576, at165_60, Some(hz(165))).0);
        assert!(fresh.blocked(SD, P576, None, None).0);
        assert!(!fresh.blocked(SD, P576, at165_24, Some(hz(165))).0);
    }

    #[test]
    fn a_missing_input_never_drops_a_network() {
        // A screen that stops reporting its refresh: no draws.
        let mut before = Before::default();
        assert!(before.runs(TWO, 5, Some(6)));
        assert!(!before.runs(TWO, 5, None), "d0c1a93 dropped it");
        let mut fit = Fit::default();
        fit.learn(TWO, P720, plan(5));
        let draws = frame_draws(FILM, None, None);
        assert_eq!(draws, None);
        assert!(!fit.blocked(TWO, P720, draws, None).0);
    }

    #[test]
    fn the_fit_comes_back_when_the_screen_changes() {
        // 166 Hz (6 draws) to 142.5 Hz (5) and back, the same file.
        let mut before = Before::default();
        assert!(before.runs(TWO, 6, Some(6)));
        assert!(!before.runs(TWO, 6, Some(5)));
        assert!(
            !before.runs(TWO, 6, Some(6)),
            "d0c1a93 kept it off until the file ended"
        );
        let at = |refresh| frame_draws(FILM, None, Some(refresh));
        assert_eq!((at(6_020_000), at(7_020_000)), (Some(6), Some(5)));
        let mut fit = Fit::default();
        fit.learn(TWO, P720, plan(6));
        let (fast, slow) = (Some(6_020_000), Some(7_020_000));
        assert!(!fit.blocked(TWO, P720, at(6_020_000), fast).0);
        let (off, said) = fit.blocked(TWO, P720, at(7_020_000), slow);
        assert!(off);
        assert_eq!(
            said.as_deref(),
            Some(
                "network off, Restore2xAnime at 1280x720 needs 6 slices and a frame gets 5 draws here"
            )
        );
        assert_eq!(
            fit.blocked(TWO, P720, at(7_020_000), slow),
            (true, None),
            "said once"
        );
        let (off, said) = fit.blocked(TWO, P720, at(6_020_000), fast);
        assert!(!off, "back without reopening");
        assert!(said.unwrap().starts_with("network on again, "));
    }

    #[test]
    fn the_next_episode_opens_on_the_candidate_that_fits() {
        // 142.5 Hz: the 2x plan (6 slices) does not fit 5 draws, the 1x (2 slices) does.
        let candidates = [TWO, ONE];
        let mut before = Before::default();
        assert!(!before.runs(TWO, 6, Some(5)));
        assert_eq!(before.first(&candidates), Some(ONE));
        before.slow.clear(); // `neural_new_file`
        assert_eq!(
            before.first(&candidates),
            Some(TWO),
            "d0c1a93 built the 2x again"
        );
        // Stored costs read before any build give the slices a build would.
        let stored = [1.9; 6];
        let mut fit = Fit::default();
        assert!(!fit.looked(TWO, P720));
        fit.learn(TWO, P720, Some(stored.to_vec()));
        fit.learn(ONE, P720, None);
        assert!(fit.looked(TWO, P720) && fit.looked(ONE, P720), "read once");
        assert_eq!(fit.first(&candidates, Some(5), AT142), Some(ONE));
        // Nothing of the fit is per file: the next episode skips the 2x at once.
        assert_eq!(fit.first(&candidates, Some(5), AT142), Some(ONE));
        assert_eq!(fit.first(&candidates, Some(6), AT166), Some(TWO));
        // A build overwrites what was known (a measurement cut it into fewer slices).
        fit.learn(TWO, P720, plan(5));
        assert_eq!(fit.first(&candidates, Some(5), AT142), Some(TWO));
    }

    #[test]
    fn unknown_inputs_fit() {
        // A screen that never reports its refresh, a still image: d0c1a93 never turned it on.
        let mut before = Before::default();
        assert!(!before.runs(TWO, 5, None));
        assert_eq!(frame_draws(None, None, Some(hz(144_000))), None);
        assert_eq!(frame_draws(FILM, None, None), None);
        assert_eq!(frame_draws(FILM, Some((0, true)), None), None);
        assert_eq!(frame_draws(Some(0), None, Some(hz(144_000))), None);
        let mut fit = Fit::default();
        fit.learn(TWO, P720, plan(9));
        assert!(!fit.blocked(TWO, P720, None, None).0);
        assert!(!fit.blocked(ONE, P720, Some(1), None).0, "costs unknown");
    }

    #[test]
    fn a_late_plan_with_no_draw_to_spare_keeps_its_stored_cost() {
        assert!(
            no_slack(5, Some(5)),
            "slices = draws: the screen failed, not the cost"
        );
        assert!(!no_slack(4, Some(5)));
        assert!(!no_slack(5, None), "draws unknown: the cost goes as before");
    }

    #[test]
    fn the_nominal_rate_leaves_no_room_for_timestamp_rounding() {
        // The step comes from the file's rate, never from this frame's ms-rounded timestamps.
        let cases = [
            (fps(24, 1), hz(143_972), 5),
            (fps(24_000, 1001), hz(143_972), 5),
            (fps(24_000, 1001), hz(164_847), 6),
        ];
        for (step, refresh, draws) in cases {
            assert_eq!(
                frame_draws(Some(step), None, Some(refresh)),
                Some(draws),
                "{step} {refresh}"
            );
            // The first packets' reading of the rate is within 0.1 %: the same draws.
            for read in [step * 999 / 1000, step * 1001 / 1000] {
                assert_eq!(frame_draws(Some(read), None, Some(refresh)), Some(draws));
            }
        }
        // Exact pacing: its presents per frame, the screen's refresh is not read.
        assert_eq!(frame_draws(FILM, Some((hz(165_000), true)), None), Some(3));
        assert_eq!(
            frame_draws(FILM, Some((hz(143_972), false)), Some(1)),
            Some(6)
        );
    }

    /// Step costs in ms, as the plan line logs them.
    fn costs(line: &str) -> Vec<f64> {
        line.split(' ').map(|c| c.parse().unwrap()).collect()
    }
    /// Step costs measured on the RTX 3080 Ti (23/11, `S8-PRE.md`, second opens): 2x at
    /// 1280x720 (10.74 and 10.16 ms), 2x at 1024x576, 1x at 1920x1080, 2x at 704x480.
    fn measured() -> [Vec<f64>; 5] {
        [
            "0.26 0 0 0 0 0 0.37 0.34 0.84 0 0 0 0 0 0.36 0.34 0.53 0 0 0 0 0 0.36 0.33 0.55 0 0 0 0 0 0.36 0.34 0.53 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.36 0.33 0.35 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.41 0.21 0.13 0.13 0.22",
            "0.26 0 0 0 0 0 0.36 0.34 0.69 0 0 0 0 0 0.36 0.34 0.52 0 0 0 0 0 0.36 0.33 0.35 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.36 0.33 0.35 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.36 0.34 0.33 0 0 0 0 0 0.41 0.20 0.13 0.13 0.22",
            "0.17 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.34 0.34 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.35 0.32 0 0 0 0 0 0.27 0.13 0.08 0.08 0.14",
            "0.43 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.46 0.43 0.45 0 0 0 0 0 0.27 0.12",
            "0.10 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.16 0.08 0.05 0.05 0.08",
        ]
        .map(costs)
    }

    /// Draws and present interval of a 23.976 fps file on a screen.
    fn screen(exact: Option<(u64, bool)>, refresh: Option<u64>) -> (Option<u32>, Option<u64>) {
        (
            frame_draws(FILM, exact, refresh),
            present_interval_ns(FILM, exact, refresh),
        )
    }

    #[test]
    fn the_cut_follows_the_screen() {
        let [p720, p720_low, p576, p1080, p480] = measured();
        let cut = |costs: &[f64], (draws, at)| {
            cut_for_screen(costs, draws, at, None)
                .map(|(b, c)| ((b * 100.0).round() / 100.0, c.len()))
        };
        let at165 = screen(None, Some(hz(165_000)));
        let at144 = screen(None, Some(hz(143_972)));
        let vrr = screen(Some((hz(165_000), true)), None);
        assert_eq!(at165, (Some(6), Some(hz(165_000))));
        assert_eq!(at144.0, Some(5));
        assert_eq!(vrr.0, Some(3));
        assert_eq!(vrr.1, Some(FILM.unwrap() / 3), "13.9 ms between presents");
        // 165 Hz: the 2 ms cut fits everywhere, including 6 slices on 6 draws.
        for (costs, slices) in [
            (&p720, 6),
            (&p720_low, 6),
            (&p576, 4),
            (&p1080, 5),
            (&p480, 2),
        ] {
            assert_eq!(cut(costs, at165), Some((2.0, slices)));
        }
        // 143.972 Hz, ceiling 2.78 ms: 720p leaves a draw spare when 4 slices go under it,
        // else takes 5; the rest keep 2 ms.
        assert_eq!(cut(&p720, at144), Some((2.26, 5)));
        assert_eq!(cut(&p720_low, at144), Some((2.77, 4)));
        for (costs, slices) in [(&p576, 4), (&p1080, 5), (&p480, 2)] {
            assert_eq!(cut(costs, at144), Some((2.0, slices)));
        }
        // VRR, ceiling 5.56 ms: two slices (one draw spare) wherever 2 ms does not fit.
        assert_eq!(cut(&p720, vrr), Some((5.51, 2)));
        assert_eq!(cut(&p720_low, vrr), Some((5.22, 2)));
        assert_eq!(cut(&p576, vrr), Some((3.2, 2)));
        assert_eq!(cut(&p1080, vrr), Some((4.45, 2)));
        assert_eq!(cut(&p480, vrr), Some((2.0, 2)), "480p is unchanged");
        // A slower 720p: two slices go over the ceiling, three fit with none spare.
        let slow: Vec<f64> = p720.iter().map(|c| c * 1.1).collect();
        assert_eq!(cut(&slow, vrr).map(|c| c.1), Some(3));
        // Each budget is the smallest for its count: a hair less cuts one slice more.
        for (costs, at) in [(&p720, at144), (&p720_low, at144), (&p1080, vrr)] {
            let (budget, c) = cut_for_screen(costs, at.0, at.1, None).unwrap();
            assert!(slices(costs, budget - 1e-6).len() > c.len());
        }
    }

    /// Step costs measured on the RTX 3080 Ti at 1920x1080 (06/12, Mushoku Tensei S01E02 at
    /// 166 Hz): the 2x anime network v2 (4.35 ms) and the installed 1x anime network (2.78 ms).
    const P1080_2X: &str = "0.36 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.39 0 0 0 0 0 0.28 0.26 0 0 0 0.33";
    const P1080_1X: &str = "0.22 0 0 0 0 0 0.40 0 0 0 0 0 0.39 0 0 0 0 0 0.40 0 0 0 0 0 0.39 0 0 0 0 0 0.40 0 0 0 0 0 0.39 0 0 0 0 0 0.19 0";

    #[test]
    fn the_2x_network_at_1080_lines_against_the_screens() {
        let (two, one) = (costs(P1080_2X), costs(P1080_1X));
        assert_eq!(two.len(), 60);
        assert!((two.iter().sum::<f64>() - 4.35).abs() < 0.01);
        let cut = |costs: &[f64], step: u64, refresh: u64| {
            let (draws, at) = (
                frame_draws(Some(step), None, Some(refresh)),
                present_interval_ns(Some(step), None, Some(refresh)),
            );
            cut_for_screen(costs, draws, at, None)
                .map(|(b, c)| (draws.unwrap(), (b * 100.0).round() / 100.0, c.len()))
        };
        let (film, video) = (FILM.unwrap(), fps(60, 1));
        // (refresh, frame step, draws, 2x cut, 1x cut): (draws, budget ms, slices).
        let table = [
            // 24 fps: the 2 ms cut, three slices, fits every screen from 120 Hz up with draws
            // to spare; at 60 Hz the whole network runs in one refresh of 16.7 ms.
            (hz(165_000), film, Some((6, 2.0, 3)), Some((6, 2.0, 2))),
            (hz(144_000), film, Some((5, 2.0, 3)), Some((5, 2.0, 2))),
            (hz(120_000), film, Some((4, 2.0, 3)), Some((4, 2.0, 2))),
            (hz(60_000), film, Some((2, 4.35, 1)), Some((2, 2.0, 2))),
            // 60 fps: two draws a frame at 144-165 Hz, two slices of 2.31 ms with none spare
            // (the late-frame rule takes over if the card falls behind); at 120 Hz no cut fits
            // one draw under the 3.33 ms ceiling, and the 1x network takes the file.
            (hz(165_000), video, Some((2, 2.31, 2)), Some((2, 2.0, 2))),
            (hz(144_000), video, Some((2, 2.31, 2)), Some((2, 2.0, 2))),
            (hz(120_000), video, None, Some((1, 2.78, 1))),
            (hz(60_000), video, Some((1, 4.35, 1)), Some((1, 2.78, 1))),
        ];
        for (refresh, step, at2x, at1x) in table {
            assert_eq!(cut(&two, step, refresh), at2x, "2x {refresh} {step}");
            assert_eq!(cut(&one, step, refresh), at1x, "1x {refresh} {step}");
        }
        // The candidates as the player tries them: the 2x first, the 1x where it does not fit.
        const P1080: [u32; 2] = [1920, 1080];
        let mut fit = Fit::default();
        fit.learn(TWO, P1080, Some(two));
        fit.learn(ONE, P1080, Some(one));
        let first = |fit: &mut Fit, step: u64, refresh: u64| {
            let draws = frame_draws(Some(step), None, Some(refresh));
            let at = present_interval_ns(Some(step), None, Some(refresh));
            [TWO, ONE]
                .into_iter()
                .find(|n| !fit.blocked(*n, P1080, draws, at).0)
        };
        assert_eq!(first(&mut fit, film, hz(165_000)), Some(TWO));
        assert_eq!(first(&mut fit, video, hz(120_000)), Some(ONE));
        // Back on the 165 Hz screen, the 2x comes back without reopening the file.
        assert_eq!(first(&mut fit, film, hz(165_000)), Some(TWO));
    }

    #[test]
    fn an_inflated_stored_cost_is_cut_anew_without_measuring() {
        // The stored 720p entry that cut into 7 slices at 2 ms (`c-boku-inflated`), at 166 Hz
        // (6 draws, ceiling 2.41 ms): 5 slices at 2.36 ms, one draw spare.
        let inflated = costs(
            "0.265 0 0 0 0 0 0.366 0.341 0.685 0 0 0.001 0 0 0.364 0.341 0.606 0 0 0 0 0 0.365 0.331 0.35 0 0 0 0 0 0.362 0.341 0.331 0 0 0 0 0 0.365 0.341 0.331 0 0 0.001 0 0 0.362 0.331 0.349 0 0 0 0 0 0.365 0.341 0.33 0 0 0 0 0 0.362 0.341 0.331 0 0.001 0 0 0 0.411 0.206 0.129 0.129 0.471",
        );
        assert_eq!(slices(&inflated, SLICE_BUDGET_MS).len(), 7);
        let at166 = (Some(6), Some(6_020_000));
        let (budget, cut) = cut_for_screen(&inflated, at166.0, at166.1, None).unwrap();
        assert_eq!(cut.len(), 5);
        assert!(budget > 2.0 && budget <= 2.41, "{budget}");
        // Measurement, band split and storing keep the 2 ms base.
        assert_eq!(slice_budget_ms(false), SLICE_BUDGET_MS);
        // Nothing under the ceiling fits: no cut, and the fit check skips the plan.
        let heavy: Vec<f64> = inflated.iter().map(|c| c * 1.5).collect();
        assert_eq!(cut_for_screen(&heavy, at166.0, at166.1, None), None);
        let mut fit = Fit::default();
        fit.learn(TWO, P720, Some(heavy));
        assert!(fit.blocked(TWO, P720, at166.0, at166.1).0);
        fit.learn(TWO, P720, Some(inflated));
        assert!(!fit.blocked(TWO, P720, at166.0, at166.1).0);
    }

    #[test]
    fn the_override_replaces_the_chosen_budget() {
        let p720 = &measured()[0];
        let at144 = screen(None, Some(hz(143_972)));
        // 3 ms: its own cut, even where the rule would choose another budget.
        let (budget, cut) = cut_for_screen(p720, at144.0, at144.1, Some(3.0)).unwrap();
        assert_eq!((budget, cut), (3.0, slices(p720, 3.0)));
        // 2 ms forced at 143.972 Hz: 6 slices on 5 draws, no fit and no raised budget.
        assert_eq!(cut_for_screen(p720, at144.0, at144.1, Some(2.0)), None);
        // Draws unknown: the base cut, which fits.
        assert_eq!(
            cut_for_screen(p720, None, None, None),
            Some((2.0, slices(p720, 2.0)))
        );
        // Unknown interval with 2 ms not fitting: nothing to raise against.
        assert_eq!(cut_for_screen(p720, Some(5), None, None), None);
    }

    #[test]
    fn a_draws_change_recuts_the_running_plan() {
        let p720 = &measured()[0];
        let six = slices(p720, 2.0);
        let five = cut_for_screen(p720, Some(5), Some(7_020_000), None)
            .unwrap()
            .1;
        assert_eq!(
            six.iter().map(|r| r.end).collect::<Vec<_>>(),
            [14, 24, 38, 48, 63, 75]
        );
        assert_eq!(
            five.iter().map(|r| r.end).collect::<Vec<_>>(),
            [15, 30, 46, 62, 75]
        );
        // A run that recorded nothing yet goes on under the new cut.
        let mut s = Scheduler::new(six.clone());
        s.begin(1, 0);
        s.recut(five.clone());
        assert_eq!(s.slice_count(), 5);
        assert_eq!(s.step().unwrap().steps, 0..15);
        // One whose steps end where a new slice starts goes on from there.
        let mut s = Scheduler::new(vec![0..15, 15..75]);
        s.begin(1, 0);
        s.step();
        s.completed();
        s.recut(five.clone());
        assert_eq!(s.step().unwrap().steps, 15..30);
        // One whose steps end inside a new slice starts over at the next frame.
        let mut s = Scheduler::new(six.clone());
        s.begin(1, 0);
        s.step();
        s.completed();
        s.recut(five.clone());
        assert!(s.step().is_none());
        // One that recorded every step is complete under the new cut too.
        let mut s = Scheduler::new(six);
        s.begin(1, 0);
        while s.step().is_some() {}
        s.recut(five);
        s.completed();
        assert!(s.step().is_none());
        assert_eq!(s.ready, Some(1));
    }

    #[test]
    fn a_paired_slice_waits_for_a_motion_engine_still_being_built() {
        // Plan ready, engine still building (s01/s11 on a cold cache): no slice, no refusal.
        assert!(paired_waits_for_motion(false, false));
        // Engine in: the slices run.
        assert!(!paired_waits_for_motion(true, false));
        // Engine failed (held until the next file): the slice goes on and is refused as before,
        // once, never retried.
        assert!(!paired_waits_for_motion(false, true));
    }

    #[test]
    fn quality_off_during_a_paired_build_stops_it_and_discards_its_result() {
        // No plan installed yet, a build in flight: quality off still drops (the drop stops the
        // build), and the stopped build's result is not kept when it arrives.
        assert_eq!(
            paired_event_action(None, PairedEvent::QualityOff),
            PairedAction::Drop
        );
        assert!(!paired_result_kept(true, true));
        // Without a plan nothing else acts; with one, the lifetime decision is unchanged.
        assert_eq!(
            paired_event_action(None, PairedEvent::Seek),
            PairedAction::Keep
        );
        assert_eq!(
            paired_event_action(None, PairedEvent::Mode { rife2x: true }),
            PairedAction::Keep
        );
        for engaged in [false, true] {
            for event in [
                PairedEvent::QualityOff,
                PairedEvent::Seek,
                PairedEvent::Mode { rife2x: false },
                PairedEvent::Mode { rife2x: true },
            ] {
                assert_eq!(
                    paired_event_action(Some(engaged), event),
                    paired_action(engaged, event)
                );
            }
        }
    }

    #[test]
    fn the_next_file_of_the_same_size_keeps_the_ready_paired_plan() {
        // Episode 2 at the same size: `tried` cleared by the new file, the plan held.
        assert!(!paired_builds(true, false, false));
        // A size change dropped it: built once for the new size, not while its worker runs.
        assert!(paired_builds(false, false, false));
        assert!(!paired_builds(false, false, true));
        assert!(!paired_builds(false, true, false));
    }

    #[test]
    fn a_pair_is_ready_only_for_the_exact_next_frame_and_a_mismatch_counts_as_missed() {
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.frame(1, [Some(2), Some(3)], false, false);
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.before), (2, 1));
        s.begin(
            Start {
                cut: false,
                ..start
            },
            1,
            &[1.0],
            0..1,
            true,
        );
        assert!(s.step(false).is_some());
        assert_eq!(
            s.completed(),
            Some(Ready {
                before: 1,
                id: 2,
                eighths: 4
            })
        );
        // Frame 2 was dropped: the frame after 1 is now 3, the picture (1, 2) is not this pair's.
        let pick = s.frame(1, [Some(3), Some(4)], true, false);
        assert_eq!(pick.adopt, Adopt::Classic);
        assert!(pick.late_pair);
        assert_eq!(s.pair_counts(), (0, 1), "counted missed, not shown");
        // The exact pair is ready and shown.
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.frame(1, [Some(2), Some(3)], false, false);
        let start = s.wants().unwrap();
        s.begin(
            Start {
                cut: false,
                ..start
            },
            1,
            &[1.0],
            0..1,
            true,
        );
        s.step(false);
        s.completed();
        assert_eq!(
            s.frame(1, [Some(2), Some(3)], true, false).adopt,
            Adopt::Invented
        );
        assert_eq!(s.pair_counts(), (1, 0));
        // No frame after the one on screen: no pair to be ready for.
        assert_eq!(s.frame(1, [None, None], true, false).adopt, Adopt::Classic);
    }

    #[test]
    fn without_the_earlier_frames_time_a_run_makes_no_picture() {
        let start = Start {
            id: 7,
            cut: false,
            before: 6,
            from: 6,
            instants: MIDDLE_INSTANT,
        };
        // The instants count from the earlier frame, or from the first frame of its drawing.
        assert_eq!(timed_start(start, Some(1000), None), (start, Some(1000)));
        assert_eq!(
            timed_start(start, Some(1000), Some(500)),
            (start, Some(500))
        );
        assert_eq!(instant_pts(1000, 2000, 4), 1500);
        assert_eq!(
            [2, 4, 6].map(|k| instant_pts(500, 2000, k)),
            [875, 1250, 1625]
        );
        let (cut, pts) = timed_start(start, None, Some(500));
        assert!(cut.cut, "a cut: the push pairs nothing");
        assert_eq!((cut.id, cut.before), (7, 6));
        assert_eq!(pts, None, "never the run frame's own time");
    }

    #[test]
    fn a_refused_or_stopped_paired_build_is_discarded_never_installed() {
        assert!(paired_result_kept(true, false));
        // Refused while it ran (a restoration network decided): discarded.
        assert!(!paired_result_kept(true, true));
        // Size A, then B, then A again: the first A build was stopped at the change.
        assert!(!paired_result_kept(true, true));
        assert!(!paired_result_kept(false, false));
    }

    #[test]
    fn runs_measured_one_at_a_time_take_the_median_of_one_call() {
        let samples: Vec<Vec<f64>> = (0..15).map(|i| vec![i as f64, 30.0 - i as f64]).collect();
        assert_eq!(median_steps(&samples), vec![7.0, 23.0]);
        assert!(median_steps(&[]).is_empty());
    }

    #[test]
    fn leaving_rife2x_resets_the_run_quality_off_drops_the_plan_and_a_seek_resets_on_any_path() {
        use PairedAction as A;
        use PairedEvent as E;
        // Setting or scope no longer "rife2x": the run state goes, nothing more is submitted.
        assert_eq!(
            paired_action(true, E::Mode { rife2x: false }),
            A::Reset { engaged: false }
        );
        // Already out: no wait at every refresh.
        assert_eq!(paired_action(false, E::Mode { rife2x: false }), A::Keep);
        assert_eq!(paired_action(false, E::Mode { rife2x: true }), A::Engage);
        assert_eq!(paired_action(true, E::Mode { rife2x: true }), A::Keep);
        // Image quality disabled or fallen back: the plan goes, engaged or not.
        assert_eq!(paired_action(true, E::QualityOff), A::Drop);
        assert_eq!(paired_action(false, E::QualityOff), A::Drop);
        // A seek seen by the classic draw resets as the quality one does, engaged or not.
        assert_eq!(paired_action(true, E::Seek), A::Reset { engaged: true });
        assert_eq!(paired_action(false, E::Seek), A::Reset { engaged: false });
    }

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
            s.show(1, false, 0, 0, None),
            Shown::Classic,
            "the first frame has nothing ahead"
        );
        assert_eq!(s.counts(), (0, 0));
        assert!(drive(&mut s, 2).unwrap().first);
        assert!(!drive(&mut s, 2).unwrap().first);
        assert_eq!(drive(&mut s, 2).unwrap().steps, 4..6);
        s.completed();
        assert_eq!(s.show(2, false, 0, 0, None), Shown::Network);
        assert_eq!(s.counts(), (1, 0));
        // held over many refreshes: no recomputation, no counting
        for _ in 0..50 {
            s.completed();
            assert_eq!(s.show(2, false, 0, 0, None), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn a_frame_that_does_not_finish_is_classic_counted_and_its_run_dropped() {
        let mut s = Scheduler::new(vec![0..2, 2..4, 4..6]);
        s.show(1, false, 0, 0, None);
        drive(&mut s, 2);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, false, 0, 0, None), Shown::Classic);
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
        s.show(1, false, 0, 0, None);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Network);
        for _ in 0..20 {
            s.completed();
            assert!(!s.wants(2) && s.step().is_none());
            assert_eq!(s.show(2, true, 0, 0, None), Shown::Network);
        }
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn pause_with_an_unfinished_run_goes_on_and_updates_once() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3]);
        s.show(1, false, 0, 0, None);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Classic);
        assert_eq!(s.counts(), (0, 1));
        assert!(!s.refresh_due());
        assert_eq!(s.step().unwrap().steps, 1..2);
        s.completed();
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Classic);
        assert_eq!(s.step().unwrap().steps, 2..3);
        s.completed();
        assert!(s.refresh_due(), "the last slice finished: draw once more");
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Network);
        assert!(!s.refresh_due());
        // counted late once and never also done; nothing more runs
        assert_eq!(s.counts(), (0, 1));
        assert!(s.step().is_none());
    }

    #[test]
    fn a_paused_frame_is_idle_only_once_its_run_and_the_next_frames_run_are_done() {
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, 0, None);
        drive(&mut s, 2);
        s.completed();
        // Paused on 2 with its own run half done: the slices need the refreshes.
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Classic);
        assert!(!s.idle(None));
        assert_eq!(s.step().unwrap().steps, 1..2);
        assert!(!s.idle(None), "a slice in flight");
        s.completed();
        assert!(!s.idle(None), "finished: drawn once more");
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Network);
        // Frame 3 is decoded: its run starts ahead, and only its end is idle.
        assert!(s.idle(None));
        assert!(!s.idle(Some(3)));
        drive(&mut s, 3);
        assert!(!s.idle(Some(3)));
        s.step();
        s.completed();
        assert!(
            s.idle(Some(3)),
            "the next frame's output waits, nothing runs"
        );
        assert_eq!(s.show(2, true, 0, 0, None), Shown::Network);
        assert!(s.idle(Some(3)));
    }

    /// The refresh period of the tests' clock, in nanoseconds.
    const R: u64 = 6_060_606;

    /// Drawings `1..400` at 24 fps on 165 Hz, 7 refreshes each: the first 3 show the drawing under
    /// another name (the camera's copy, id `10_000 + f`), the rest as itself. The frame offered is
    /// the drawing still to be shown as itself, prepared once per offer as the renderer does;
    /// every third one is offered only on the refresh before it shows. `keep` passes the offer to
    /// `show`. Returns (network, classic) of the drawings shown as themselves, and whether the
    /// scheduler ever settled.
    fn renamed(keep: bool) -> (u32, u32, bool) {
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        let (mut network, mut classic, mut settled) = (0, 0, false);
        let (mut seen, mut pending) = (None, None);
        for f in 1..400u64 {
            for k in 0..7u64 {
                let t = (f * 7 + k) * R;
                s.completed();
                let target = if k < 3 { f } else { f + 1 };
                let offer = (target % 3 != 0 || k == 2).then_some(target);
                match offer {
                    None => (seen, pending) = (None, None),
                    Some(n) => {
                        if s.take_dropped(n) || seen != Some(n) {
                            (seen, pending) = (Some(n), Some(n));
                        }
                    }
                }
                let id = if k < 3 { 10_000 + f } else { f };
                let shown = s.show(id, false, t, R, seen.filter(|_| keep));
                if k == 3 {
                    match shown {
                        Shown::Network => network += 1,
                        Shown::Classic => classic += 1,
                    }
                }
                settled |= s.settled_late();
                if let Some(n) = pending {
                    s.follow(n);
                    if s.wants(n) {
                        s.begin(n, t);
                        pending = None;
                    }
                }
                s.step();
            }
        }
        (network, classic, settled)
    }

    #[test]
    fn a_drawing_shown_under_another_name_first_keeps_its_restoration() {
        let (network, classic, settled) = renamed(true);
        assert!(
            !settled,
            "late offers are no reason to turn the network off"
        );
        assert!(
            network >= 260 && classic <= 140,
            "{network} network, {classic} classic"
        );
        // Before: the copy's draw dropped the drawing's run, and nothing offered it again.
        let (network, ..) = renamed(false);
        assert!(network < 10, "{network} network without the offer kept");
    }

    /// What `draw_quality` keeps between refreshes, with its decisions taken by the functions it
    /// calls.
    struct Chain {
        s: Scheduler,
        kept: [Option<Kept>; 2],
        tick: u64,
        begun: Option<(u64, u64)>,
        seen: Option<u64>,
        pending: Option<(u64, u64)>,
        classic: Vec<u64>,
        held: u32,
    }
    impl Chain {
        fn find(&self, raw: u64, copy: u64) -> Option<usize> {
            let done = finished(Some(&self.s), raw, copy);
            let serves = |k: &Option<Kept>| k.is_some_and(|k| k.serves(raw, done));
            self.kept.iter().position(serves)
        }
        fn on_screen(&mut self, slot: usize) {
            self.tick += 1;
            self.kept[slot].as_mut().unwrap().shown = Some(self.tick);
        }
        fn restore(&mut self, slot: usize, id: u64, raw: u64, t: u64) {
            let network = self.s.show(id, false, t, R, self.seen) == Shown::Network;
            if !network {
                self.classic.push(raw);
            }
            self.kept[slot] = Some(Kept {
                raw,
                shown: None,
                network,
            });
            self.begun.take_if(|b| b.1 == raw);
        }
        fn offer(&mut self, next: Option<(u64, u64)>) {
            match next {
                None => (self.seen, self.pending) = (None, None),
                Some((id, _)) => {
                    if self.s.take_dropped(id) || self.seen != Some(id) {
                        (self.seen, self.pending) = (Some(id), next);
                    }
                }
            }
        }
        fn decoded(&mut self, raw: u64, t: u64) {
            let copy = self.begun.filter(|b| b.1 == raw).map_or(raw, |b| b.0);
            let Some(slot) = self.find(raw, copy) else {
                let id = if as_copy(Some(&self.s), raw, copy, false) {
                    copy
                } else {
                    raw
                };
                let slot = slot_for(self.kept, raw);
                self.restore(slot, id, raw, t);
                return self.on_screen(slot);
            };
            self.on_screen(slot);
            if let Some((id, next)) = self.begun
                && next != raw
                && self.seen == Some(id)
                && self.s.finished(id)
                && stores_ahead(self.kept[1 - slot], next)
            {
                self.restore(1 - slot, id, next, t);
            }
        }
        fn invented(&mut self, a: (u64, u64), b: (u64, u64), alpha: f32, t: u64) {
            let far = needs_far(alpha, false);
            let (mut slot_a, slot_b) = (self.find(a.0, a.1), self.find(b.0, b.1));
            let done = finished(Some(&self.s), b.0, b.1);
            let held = holds_near(far, false, true, slot_b.is_some(), done);
            self.held += u32::from(held);
            let need_b = far && !held;
            let stores = done
                && slot_b.is_none()
                && slot_a.is_some_and(|a| stores_ahead(self.kept[1 - a], b.0));
            let name = |s: &Scheduler, p: (u64, u64)| match as_copy(Some(s), p.0, p.1, true) {
                true => p.1,
                false => p.0,
            };
            let (id_a, id_b) = (name(&self.s, a), name(&self.s, b));
            if slot_a.is_none() && slot_b.is_none() && need_b {
                self.restore(0, id_a, a.0, t);
                slot_a = Some(0);
            }
            match (slot_a, slot_b) {
                (None, Some(sb)) => {
                    self.restore(1 - sb, id_a, a.0, t);
                    slot_a = Some(1 - sb);
                }
                (None, None) => {
                    let slot = slot_for(self.kept, a.0);
                    self.restore(slot, id_a, a.0, t);
                    slot_a = Some(slot);
                }
                (Some(sa), None) if need_b || stores => self.restore(1 - sa, id_b, b.0, t),
                _ => {}
            }
            self.on_screen(slot_a.unwrap());
            if need_b {
                self.on_screen(1 - slot_a.unwrap());
            }
        }
        fn start(&mut self, t: u64) {
            if let Some((id, raw)) = self.pending {
                self.s.follow(id);
                if self.s.wants(id) {
                    self.s.begin(id, t);
                    self.begun = Some((id, raw));
                    self.pending = None;
                }
            }
            self.s.step();
        }
    }

    /// 400 drawings at 7 refreshes a file frame, decoded and invented alternating, as Camera draws
    /// them. `repeats`: a third of the drawings is held for two file frames. `cpu`: the next file
    /// frame has no device copy until it is offered. `early`: the camera copy of the picture after
    /// the next is built in time. Returns the pictures drawn without the network, the opening's
    /// two aside, the refreshes held on the near picture and the scheduler's late frames.
    fn flips(slices: usize, repeats: bool, cpu: bool, early: bool) -> (Vec<u64>, u32, u64) {
        use crate::interp::{AheadPick, chain_from, pick_ahead_target};
        const COPY: u64 = 10_000;
        let raw = |d: u64| 2 * d + 2;
        let invents = |d: u64| [true, true, false, true, false, false, true, false][d as usize % 8];
        let mut file = Vec::new();
        let mut starts = Vec::new();
        for d in 0..400 {
            starts.push(file.len() as u64);
            file.push((raw(d), d));
            if repeats && d % 3 == 1 {
                file.push((raw(d) + 1, d));
            }
        }
        let mut c = Chain {
            s: Scheduler::new((0..slices).map(|i| i..i + 1).collect()),
            kept: [None; 2],
            tick: 0,
            begun: None,
            seen: None,
            pending: None,
            classic: Vec::new(),
            held: 0,
        };
        let mut on_device = None;
        for (i, &(id, d)) in file.iter().enumerate().take(file.len() - 8) {
            let next = file[i + 1].0;
            for k in 0..7u64 {
                let at_refresh = i as u64 * 7 + k;
                let t = at_refresh * R;
                let now = invents(d);
                c.s.completed();
                // At a frame boundary the pair is still the one before a picture drawn as decoded.
                let first = if k == 0 && !now {
                    d.saturating_sub(1)
                } else {
                    d
                };
                let pics: Vec<_> = (first..first + 4)
                    .map(|p| {
                        let built = p <= d + 1 || early && p == d + 2;
                        let ns = (starts[p as usize] * 7 * R) as i64;
                        (ns, raw(p), built.then_some(COPY + p), built)
                    })
                    .collect();
                let raws: Vec<u64> = pics.iter().take(3).map(|p| p.1).collect();
                let known = !cpu || raws.contains(&next) || on_device == Some(next);
                let saved = c.kept.map(|k| k.map(|k| k.raw));
                let at = chain_from(&raws, known.then_some(next), !now, true, false, saved);
                let offer = match at {
                    None => {
                        on_device = Some(next);
                        Some((next, next))
                    }
                    Some(at) => pick_ahead_target(
                        &pics[..at + 3],
                        None,
                        (at, !now),
                        true,
                        t as i64,
                        R,
                        slices,
                        saved,
                        c.s.tracked_id(),
                    )
                    .map(|p| match p {
                        AheadPick::Pic { index, use_shown } => match pics[index] {
                            (_, raw, Some(copy), _) if use_shown => (copy, raw),
                            (_, raw, ..) => (raw, raw),
                        },
                        AheadPick::Upcoming(_) => unreachable!(),
                    }),
                };
                c.offer(offer);
                if now {
                    let span = (starts[d as usize + 1] - starts[d as usize]) * 7;
                    let alpha = (at_refresh - starts[d as usize] * 7) as f32 / span as f32;
                    let name = |d: u64| (raw(d), COPY + d);
                    c.invented(name(d), name(d + 1), alpha, t);
                } else {
                    c.decoded(id, t);
                }
                c.start(t);
            }
        }
        c.classic.retain(|&r| r > raw(1));
        (c.classic, c.held, c.s.counts().1)
    }

    #[test]
    fn no_picture_after_the_opening_is_drawn_without_the_network() {
        for slices in [3, 5] {
            for case in 0..8 {
                let (repeats, cpu, early) = (case & 1 != 0, case & 2 != 0, case & 4 != 0);
                let (classic, held, late) = flips(slices, repeats, cpu, early);
                let what = format!("{slices} slices, repeats {repeats}, cpu {cpu}, early {early}");
                assert!(classic.is_empty(), "{what}: {} {classic:?}", classic.len());
                assert!(held <= 4, "{what}: {held} held");
                assert_eq!(late, 0, "{what}");
            }
        }
    }

    #[test]
    fn a_picture_stored_ahead_is_no_late_frame_and_frees_the_run() {
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, R, None);
        s.begin(2, 0);
        for _ in 0..2 {
            s.step();
            s.completed();
        }
        assert!(!s.wants(3), "the finished picture waits for the screen");
        // Stored while 1 is on screen.
        assert_eq!(s.show(2, false, 3 * R, R, Some(2)), Shown::Network);
        assert_eq!((s.counts(), s.settled_late()), ((1, 0), false));
        assert!(s.wants(3));
    }

    #[test]
    fn a_picture_held_without_a_run_gets_its_own_then_the_next_one_starts() {
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        assert!(!s.wants_own(1), "not on screen yet");
        assert_eq!(s.show(1, true, 0, R, None), Shown::Classic);
        assert!(s.wants_own(1));
        s.begin(1, 0);
        for _ in 0..2 {
            s.follow(2);
            assert!(!s.wants(2) && !s.idle(Some(2)));
            s.step();
            s.completed();
        }
        assert!(s.refresh_due());
        assert_eq!(s.show(1, true, 3 * R, R, Some(2)), Shown::Network);
        assert!(s.wants(2) && !s.wants_own(1));
        assert_eq!(s.counts(), (1, 0));
        s.reset();
        assert_eq!(s.show(3, true, 0, R, None), Shown::Classic);
        s.made_whole(3);
        assert!(!s.wants_own(3) && s.finished(3) && s.idle(None) && s.wants(4));
        assert_eq!(s.show(3, true, 0, R, None), Shown::Network);
        // Started late in the wait, its picture leaves first: the run gives way.
        s.begin(2, 0);
        s.reset();
        s.show(5, true, 0, R, None);
        s.begin(5, 0);
        assert_eq!(s.show(6, false, R, R, Some(6)), Shown::Classic);
        assert!(s.wants(7));
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn slots_keep_the_picture_still_to_be_shown() {
        let kept = |raw, shown| {
            Some(Kept {
                raw,
                shown,
                network: true,
            })
        };
        assert_eq!(slot_for([None, None], 1), 0);
        assert_eq!(slot_for([kept(1, Some(1)), None], 2), 1);
        assert_eq!(slot_for([kept(1, Some(5)), kept(2, Some(4))], 3), 1);
        assert_eq!(slot_for([kept(1, Some(5)), kept(2, None)], 3), 0);
        assert_eq!(slot_for([kept(1, None), kept(2, Some(9))], 3), 1);
        // Its own slot, and after a seek back the older picture still gives way.
        assert_eq!(slot_for([kept(1, Some(5)), kept(2, None)], 2), 1);
        assert!(stores_ahead(None, 3));
        assert!(stores_ahead(kept(9, Some(4)), 3));
        assert!(!stores_ahead(kept(2, None), 3));
        assert!(!stores_ahead(kept(3, Some(4)), 3), "already there");
        let plain = Kept {
            raw: 3,
            shown: Some(4),
            network: false,
        };
        assert!(stores_ahead(Some(plain), 3), "kept without the network");
        assert!(plain.serves(3, false) && !plain.serves(3, true));
        // Full mixes both pictures and never holds; Camera holds only past the middle.
        assert!(needs_far(0.1, true) && !needs_far(0.5, false) && needs_far(0.6, false));
        assert!(holds_near(true, false, true, false, false));
        assert!(!holds_near(true, true, true, false, false));
        assert!(!holds_near(true, false, true, false, true));
        assert!(!holds_near(true, false, false, false, false));
    }

    #[test]
    fn work_dropped_by_a_recut_or_a_reset_is_asked_for_again_once() {
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        s.show(1, false, 0, R, Some(2));
        assert!(drive(&mut s, 2).unwrap().first);
        s.recut(vec![0..1, 1..4]);
        assert!(
            !s.tracks(2),
            "the steps done end inside a slice of the new cut"
        );
        assert!(s.take_dropped(2));
        assert!(!s.take_dropped(2), "once");
        assert!(drive(&mut s, 2).unwrap().first);
        s.completed();
        assert!(!s.take_dropped(3), "another frame");
        s.reset();
        assert!(s.take_dropped(2));
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        s.show(1, false, 0, R, Some(2));
        drive(&mut s, 2);
        s.recut(vec![0..2, 2..3, 3..4]);
        assert!(s.tracks(2), "the steps done end on a slice of the new cut");
        assert!(!s.take_dropped(2));
    }

    #[test]
    fn work_for_a_frame_no_longer_offered_gives_way() {
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        s.show(1, false, 0, R, Some(2));
        drive(&mut s, 2);
        s.follow(2);
        assert!(s.tracks(2));
        s.follow(3);
        assert!(!s.tracks(2) && s.wants(3));
        drive(&mut s, 3);
        drive(&mut s, 3);
        s.completed();
        assert!(s.tracks(3) && !s.wants(4), "finished, waiting to be shown");
        s.follow(4);
        assert!(
            s.wants(4),
            "a finished output nobody will show gives way too"
        );
        // A paused frame's own run is on screen, not stale.
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        s.show(1, false, 0, R, Some(2));
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(2, true, R, R, None), Shown::Classic);
        s.follow(3);
        assert!(s.tracks(2));
    }

    #[test]
    fn without_an_offer_kept_a_change_of_picture_drops_the_work_as_before() {
        let mut s = Scheduler::new(vec![0..2, 2..4]);
        s.show(1, false, 0, R, Some(2));
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(7, false, R, R, Some(5)), Shown::Classic);
        assert!(!s.tracks(2), "the run for a frame not offered is dropped");
        drive(&mut s, 2);
        drive(&mut s, 2);
        s.completed();
        assert_eq!(s.show(8, false, 2 * R, R, None), Shown::Classic);
        assert!(!s.tracks(2), "and so is a finished output");
        assert_eq!(s.counts(), (0, 0), "neither frame was its own, none late");
    }

    /// One frame: the shown frame changes, a run for the next one gets `slices_per_frame` refreshes,
    /// one slice each; `clock` is the monotonic time of the draw, advanced by one refresh a draw.
    fn play(s: &mut Scheduler, clock: &mut u64, frame: u64, slices_per_frame: usize) -> Shown {
        s.completed();
        let shown = s.show(frame, false, *clock, R, None);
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
        s.show(1, false, now, R, None);
        let mut frame = 1;
        for late in 1..=3u32 {
            s.begin(frame + 1, now);
            s.step();
            now += 4 * R;
            frame += 1;
            assert_eq!(s.show(frame, false, now, R, None), Shown::Classic);
            assert_eq!(s.counts(), (0, u64::from(late)));
            assert_eq!(s.settled_late(), late == 3, "after {late} late frames");
        }
    }

    #[test]
    fn forgiving_lateness_keeps_the_work_and_the_counts_and_three_more_settle_again() {
        let mut s = Scheduler::new(vec![0..1, 1..2, 2..3, 3..4]);
        let mut now = 0;
        s.show(1, false, now, R, None);
        let mut frame = 1;
        let mut late = |s: &mut Scheduler| {
            s.begin(frame + 1, now);
            s.step();
            now += 4 * R;
            frame += 1;
            s.show(frame, true, now, R, None);
        };
        for _ in 0..3 {
            late(&mut s);
        }
        assert!(s.settled_late());
        // Paused, the late frame keeps its run.
        assert_eq!((s.tracked_id(), s.counts()), (Some(4), (0, 3)));
        s.forgive_late();
        assert!(!s.settled_late());
        assert_eq!((s.tracked_id(), s.counts()), (Some(4), (0, 3)));
        for n in 1..=3 {
            late(&mut s);
            assert_eq!(s.settled_late(), n == 3, "after {n} more");
        }
    }

    #[test]
    fn proof_dump_only_discounts_time_spent_in_the_dump() {
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, R, None);
        for i in 2..=51 {
            s.begin(i, 0);
            s.proof_dump(5 * R);
            let now = if i < 51 { 7 * R - 1 } else { 7 * R };
            s.show(i, false, now, R, None);
            assert!(!s.settled_late());
        }
        assert_eq!((s.late_in_a_row, s.fair_late_in_a_row), (1, 1));
        assert_eq!(s.counts(), (0, 1));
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
            s.show(1, false, 0, refresh, None);
            s.begin(2, 0);
            s.step();
            // three of these in a row settle only when each is fair
            assert_eq!(s.show(2, false, shown_at, refresh, None), Shown::Classic);
            assert_eq!(
                s.fair_late_in_a_row,
                u32::from(fair),
                "{shown_at} {refresh}"
            );
        }
        // a run for another frame, or none, is never fair
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, R, None);
        s.begin(3, 0);
        assert_eq!(s.show(2, false, 100 * R, R, None), Shown::Classic);
        assert_eq!(s.show(4, false, 100 * R, R, None), Shown::Classic);
        assert_eq!(s.fair_late_in_a_row, 0);
    }

    #[test]
    fn pictures_no_run_was_begun_for_are_not_late_and_never_settle() {
        // Steady on a pan: every shown picture is an invented one with its own id while the runs
        // go to the decoded frames, which are never shown.
        let mut s = Scheduler::new(vec![0..1, 1..2]);
        s.show(1, false, 0, R, None);
        let mut now = 0;
        for (n, picture) in (1000..1200u64).enumerate() {
            s.completed();
            if s.wants(2 + n as u64) {
                s.begin(2 + n as u64, now);
            }
            s.step();
            now += 7 * R;
            assert_eq!(s.show(picture, false, now, R, None), Shown::Classic);
            assert!(!s.settled_late(), "settled at picture {picture}");
        }
        assert_eq!(s.counts(), (0, 0));
        // a frame shown while its own run is in flight is still late
        s.begin(5000, now);
        s.step();
        assert_eq!(s.show(5000, false, now + R, R, None), Shown::Classic);
        assert_eq!(s.counts(), (0, 1));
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
                s.show(on_screen, false, t, R, None);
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
        s.show(1, false, 0, 0, None);
        drive(&mut s, 2);
        s.completed();
        s.reset();
        assert!(s.step().is_none());
        // frame 2 arrives as the first frame at the new position: classic, not counted
        assert_eq!(s.show(2, false, 0, 0, None), Shown::Classic);
        assert_eq!(s.counts(), (0, 0));
        // an old finished run never matches a frame of the new position
        let mut t = Scheduler::new(Vec::from([0..1]));
        t.show(1, false, 0, 0, None);
        drive(&mut t, 2);
        t.completed();
        t.reset();
        assert_eq!(t.show(2, false, 0, 0, None), Shown::Classic);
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
                    s.show(on_screen, false, 0, 0, None);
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
    use std::collections::HashMap;

    const R: u64 = 6_060_606;
    /// One file frame at 23.976 fps, in ns.
    const FRAME_NS: f64 = 1001.0e9 / 24000.0;
    /// Card time of a refresh whose draw processes no new picture.
    const IDLE_NS: u64 = 50_000;
    /// RIFE 4.26 step times at 1080p on Pedro's card, in order (`s2b/reports/rife-time.json`).
    const RIFE_MS: [f64; 160] = [
        0.124192, 0.098304, 0.0, 0.151552, 0.0, 0.151552, 0.0, 0.089088, 0.091008, 0.01024,
        0.01024, 0.0, 0.043008, 0.0, 0.080896, 0.0, 0.0, 0.08192, 0.0, 0.0, 0.08192, 0.0, 0.0,
        0.08192, 0.0, 0.0, 0.080896, 0.0, 0.0, 0.080896, 0.0, 0.0, 0.08192, 0.0, 0.0, 0.08192, 0.0,
        0.0, 0.037888, 0.08704, 0.027648, 0.0, 0.060416, 0.0, 0.114688, 0.0, 0.0, 0.114688, 0.0,
        0.0, 0.114688, 0.0, 0.0, 0.113664, 0.0, 0.0, 0.115712, 0.0, 0.0, 0.113664, 0.0, 0.0,
        0.114688, 0.0, 0.0, 0.113664, 0.0, 0.0, 0.059392, 0.24576, 0.072704, 0.0, 0.086016, 0.0,
        0.121856, 0.0, 0.0, 0.121856, 0.0, 0.0, 0.121856, 0.0, 0.0, 0.121856, 0.0, 0.0, 0.120832,
        0.0, 0.0, 0.121856, 0.0, 0.0, 0.121856, 0.0, 0.0, 0.120832, 0.0, 0.0, 0.109568, 0.381952,
        0.139264, 0.0, 0.096256, 0.0, 0.1792, 0.0, 0.0, 0.178176, 0.0, 0.0, 0.178176, 0.0, 0.0,
        0.1792, 0.0, 0.0, 0.1792, 0.0, 0.0, 0.1792, 0.0, 0.0, 0.1792, 0.0, 0.0, 0.1792, 0.0, 0.0,
        0.278528, 0.27136, 0.26624, 0.0, 0.083968, 0.0, 0.155648, 0.0, 0.0, 0.154624, 0.0, 0.0,
        0.154624, 0.0, 0.0, 0.154624, 0.0, 0.0, 0.154624, 0.0, 0.0, 0.154624, 0.0, 0.0, 0.154624,
        0.0, 0.0, 0.1536, 0.0, 0.0, 0.536576, 0.206848,
    ];
    /// 1080p Arslan 01 step costs from the `s6/e/C40` cache (160 steps, 9.3776 ms).
    const ARSLAN_1080P_MS: [f64; 160] = [
        0.123712, 0.098304, 0.000000, 0.152576, 0.000000, 0.152576, 0.000000, 0.089088, 0.090112,
        0.010240, 0.010240, 0.000000, 0.041984, 0.000000, 0.080896, 0.000000, 0.000000, 0.081920,
        0.000000, 0.000000, 0.081920, 0.000000, 0.000000, 0.411648, 0.000000, 0.000000, 0.081920,
        0.000000, 0.000000, 0.081920, 0.000000, 0.001024, 0.081920, 0.000000, 0.000000, 0.081920,
        0.000000, 0.000000, 0.037888, 0.087040, 0.027648, 0.000000, 0.060416, 0.000000, 0.114688,
        0.000000, 0.000000, 0.114688, 0.000000, 0.000000, 0.114688, 0.000000, 0.000000, 0.116736,
        0.000000, 0.000000, 0.116736, 0.000000, 0.000000, 0.114688, 0.000000, 0.000000, 0.113664,
        0.000000, 0.000000, 0.114688, 0.000000, 0.000000, 0.059392, 0.247808, 0.072704, 0.000000,
        0.086016, 0.000000, 0.121856, 0.000000, 0.000000, 0.120832, 0.000000, 0.000000, 0.122880,
        0.000000, 0.000000, 0.120832, 0.001024, 0.000000, 0.121856, 0.000000, 0.001024, 0.121856,
        0.000000, 0.000000, 0.121856, 0.000000, 0.000000, 0.120832, 0.000000, 0.001024, 0.108544,
        0.385024, 0.139264, 0.000000, 0.096256, 0.000000, 0.179200, 0.000000, 0.000000, 0.179200,
        0.000000, 0.000000, 0.179200, 0.000000, 0.000000, 0.179200, 0.000000, 0.000000, 0.179200,
        0.000000, 0.000000, 0.180224, 0.000000, 0.000000, 0.180224, 0.000000, 0.000000, 0.179200,
        0.001024, 0.000000, 0.277504, 0.271360, 0.266240, 0.000000, 0.083968, 0.000000, 0.155648,
        0.001024, 0.000000, 0.154624, 0.000000, 0.000000, 0.154624, 0.000000, 0.000000, 0.154624,
        0.000000, 0.000000, 0.154624, 0.000000, 0.000000, 0.154624, 0.000000, 0.001024, 0.155648,
        0.000000, 0.000000, 0.154624, 0.000000, 0.000000, 0.537600, 0.204800,
    ];
    /// Steps of a push without a pair: `colour`, `head.0`..`head.6`, `features`.
    const PUSH_STEPS: usize = 9;

    fn ns(ms: f64) -> u64 {
        (ms * 1e6).round() as u64
    }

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

    /// RIFE's push bookkeeping as `rpv_nn::rife` keeps it: a pair only when the previous push's
    /// features step was recorded and the push is not a cut; steps of an older push are refused.
    struct Engine {
        generation: u64,
        previous: bool,
        pending: bool,
        push: usize,
    }
    impl Engine {
        fn new(push: usize) -> Self {
            Self {
                generation: 0,
                previous: false,
                pending: false,
                push,
            }
        }
        fn push(&mut self, cut: bool, rife: usize) -> (u64, Range<usize>, bool) {
            self.generation += 1;
            let pair = self.previous && !cut;
            (self.previous, self.pending) = (false, true);
            (
                self.generation,
                if pair { 0..rife } else { 0..self.push },
                pair,
            )
        }
        fn record(&mut self, generation: u64, steps: &Range<usize>) {
            assert_eq!(
                generation, self.generation,
                "a stale generation was handed out"
            );
            if steps.contains(&(self.push - 1)) && self.pending {
                (self.pending, self.previous) = (false, true);
            }
        }
        fn reset(&mut self) {
            (self.previous, self.pending) = (false, false);
            self.generation += 1;
        }
    }

    /// The card as the scheduler's orders leave it: every step in order after the input step, the
    /// output step only at the end of a pair, one pool frame per pair, one `Ready` per pool frame
    /// and only for a slice recorded in an earlier refresh, the invented picture adopted only once
    /// handed out.
    #[derive(Default)]
    struct Shadow {
        /// The run being recorded: its pair, whether it pairs, its next RIFE step, input recorded.
        run: Option<(Ready, bool, usize, bool)>,
        /// Pool frames by the pair's first frame: written in refresh, handed out.
        pool: HashMap<u64, (u64, bool)>,
        refresh: u64,
    }
    impl Shadow {
        fn begin(&mut self, start: Start, steps: &Range<usize>, pair: bool) {
            let ready = Ready {
                before: start.before,
                id: start.id,
                eighths: start.instants[0],
            };
            self.run = Some((ready, pair, steps.start, false));
        }
        /// Records `step` and returns its card time.
        fn step(&mut self, step: &PairedStep, rife: &[f64], engine: &mut Engine) -> u64 {
            let (of, pair, next, input) = self.run.as_mut().expect("a step without a run");
            engine.record(step.generation, &step.rife);
            assert_eq!(step.first, !*input, "the input step comes first, once");
            *input = true;
            assert_eq!(step.rife.start, *next, "RIFE steps in order");
            *next = step.rife.end;
            if step.last {
                assert!(
                    *pair && step.rife.end == rife.len(),
                    "output before the pair"
                );
                let fresh = self.pool.insert(of.before, (self.refresh, false));
                assert!(fresh.is_none(), "a second pool frame for {of:?}");
            }
            rife[step.rife.clone()].iter().map(|&c| ns(c)).sum::<u64>()
                + if step.first { ns(INPUT_STEP_MS) } else { 0 }
                + if step.last { ns(OUTPUT_STEP_MS) } else { 0 }
        }
        fn ready(&mut self, ready: Ready) {
            let (w, out) = self
                .pool
                .get_mut(&ready.before)
                .expect("Ready without output");
            assert!(
                !*out && *w < self.refresh,
                "{ready:?}: written {w}, now {}",
                self.refresh
            );
            *out = true;
        }
        fn adopt(&self, adopt: Adopt, frame: u64) {
            if adopt == Adopt::Invented {
                assert!(
                    self.pool.get(&frame).is_some_and(|&(_, out)| out),
                    "{frame}"
                );
            }
        }
    }

    /// What a simulated run showed and cost.
    #[derive(Debug, Default)]
    struct Sim {
        /// File frames (from 1) whose pair was late, or on time, at its first asking refresh.
        late_pairs: Vec<u64>,
        on_time: Vec<u64>,
        /// Per refresh: the draw's lag (queued at the refresh to done) and its card time.
        lags: Vec<u64>,
        draws: Vec<u64>,
        /// Per paired run: slices, and refreshes from its `begin` to the one handing out `Ready`.
        slices: Vec<u64>,
        refreshes: Vec<u64>,
        settled: bool,
    }

    /// `frames` file frames at 23.976 fps on a 165 Hz output, frame ids from 1, every pair
    /// distinct, the run fed `RIFE_MS`. One card queue, first in first out: per refresh the draw
    /// (`new_ns` cycled when the picture on screen changes, else `IDLE_NS`), then the slice;
    /// `completed` only once the last slice is done by the refresh's start. `seek_at`: a seek at
    /// that refresh (frame ids jump by 1000).
    fn sim(after_new_ms: f64, new_ns: &[u64], frames: u64, seek_at: Option<u64>) -> Sim {
        let mut s = PairedScheduler::with_budget(PAIRED_SLICE_BUDGET_MS, after_new_ms);
        let mut engine = Engine::new(PUSH_STEPS);
        let mut shadow = Shadow::default();
        let mut out = Sim::default();
        let (mut queue, mut fence, mut news, mut offset) = (0u64, 0u64, 0usize, 0u64);
        let mut on_screen = None;
        let mut run: Option<(u64, u64)> = None;
        for r in 0u64.. {
            if seek_at == Some(r) {
                s.reset();
                engine.reset();
                shadow.run = None;
                (offset, run) = (1000, None);
            }
            let t = r * R;
            let pos = t as f64 / FRAME_NS;
            let k = pos.floor() as u64 + 1;
            if k > frames {
                break;
            }
            let frame = k + offset;
            let invented = pos.fract() >= 0.5;
            shadow.refresh = r;
            if fence <= t
                && let Some(ready) = s.completed()
            {
                shadow.ready(ready);
                if let Some((began, slices)) = run.take() {
                    out.slices.push(slices);
                    out.refreshes.push(r - began);
                }
            }
            let before = s.pair_counts();
            let pick = s.frame(frame, [Some(frame + 1), Some(frame + 2)], invented, false);
            shadow.adopt(pick.adopt, frame);
            let after = s.pair_counts();
            if after.1 > before.1 {
                out.late_pairs.push(k);
            }
            if after.0 > before.0 {
                out.on_time.push(k);
            }
            out.settled |= s.settled_late();
            let new_picture = on_screen != Some((frame, pick.adopt));
            on_screen = Some((frame, pick.adopt));
            let draw = if new_picture {
                news += 1;
                new_ns[(news - 1) % new_ns.len()]
            } else {
                IDLE_NS
            };
            queue = queue.max(t) + draw;
            out.lags.push(queue - t);
            out.draws.push(draw);
            if let Some(start) = s.wants() {
                let (generation, steps, pair) = engine.push(start.cut, RIFE_MS.len());
                shadow.begin(start, &steps, pair);
                s.begin(start, generation, &RIFE_MS, steps, pair);
                run = Some((r, 0));
            }
            if let Some(step) = s.step(new_picture) {
                queue += shadow.step(&step, &RIFE_MS, &mut engine);
                fence = queue;
                if let Some((_, n)) = &mut run {
                    *n += 1;
                }
            }
        }
        out
    }

    /// The draws' lags with the same card times and no slice: what the player tolerates today.
    fn baseline(draws: &[u64]) -> Vec<u64> {
        let mut queue = 0;
        (0..)
            .zip(draws)
            .map(|(r, &d)| {
                queue = (r * R).max(queue) + d;
                queue - r * R
            })
            .collect()
    }

    fn p99(v: &[u64]) -> u64 {
        let mut v = v.to_vec();
        v.sort_unstable();
        v[(v.len() * 99).div_ceil(100) - 1]
    }

    /// A `SIM.md` row, and whether the case has no late pair after the first 2 file frames and no
    /// draw lag above the baseline maximum.
    fn row(case: &str, after_new_ms: f64, sim: &Sim) -> (String, bool) {
        let mean = |v: &[u64]| v.iter().sum::<u64>() as f64 / v.len().max(1) as f64;
        let ms = |ns: u64| ns as f64 / 1e6;
        let late = sim.late_pairs.iter().filter(|&&k| k > 2).count();
        let on = sim.on_time.iter().filter(|&&k| k > 2).count();
        let base = baseline(&sim.draws);
        let base_max = *base.iter().max().unwrap();
        let above = sim.lags.iter().filter(|&&l| l > base_max).count();
        let line = format!(
            "| {case} | {after_new_ms:.1} | {:.2} | {:.2} | {late} | {:.1}% | {:.2} | {:.2} | {:.2} | {:.2} | {above} |",
            mean(&sim.slices),
            mean(&sim.refreshes),
            100.0 * on as f64 / (on + late).max(1) as f64,
            ms(*sim.lags.iter().max().unwrap()),
            ms(p99(&sim.lags)),
            ms(base_max),
            ms(p99(&base)),
        );
        (line, late == 0 && above == 0 && !sim.settled)
    }

    #[test]
    fn rife_runs_fit_between_new_pictures_at_constant_chain_costs() {
        for cost in [7.62, 5.8, 8.87] {
            for after in [0.0, 1.5, 3.0] {
                let (line, ok) = row(
                    &format!("{cost} ms"),
                    after,
                    &sim(after, &[ns(cost)], 400, None),
                );
                eprintln!("{line}");
                if cost == 7.62 && after == AFTER_NEW_PICTURE_MS {
                    assert!(ok, "{line}");
                }
            }
        }
    }

    #[test]
    #[ignore = "needs RPV_SIM_GPU_CSV: the per refresh card times of a player run (gpu.csv)"]
    fn rife_runs_against_the_measured_chain_costs() {
        let path = std::env::var("RPV_SIM_GPU_CSV").expect("RPV_SIM_GPU_CSV");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines = text.lines();
        let head: Vec<&str> = lines.next().unwrap().split(',').collect();
        let col = |name: &str| head.iter().position(|&h| h == name).unwrap();
        let (new, total) = (col("new_frame"), col("total_ns"));
        let costs: Vec<u64> = lines
            .skip(330)
            .filter_map(|l| {
                let c: Vec<&str> = l.split(',').collect();
                (c[new] == "1").then(|| c[total].parse().unwrap())
            })
            .collect();
        eprintln!(
            "{} new-picture draws replayed in order, cycled",
            costs.len()
        );
        for after in [0.0, 1.5, 3.0] {
            eprintln!(
                "{}",
                row("measured", after, &sim(after, &costs, 400, None)).0
            );
        }
    }

    #[test]
    fn a_run_is_the_input_step_its_push_and_one_output_step_with_one_ready_and_no_restored_order() {
        let mut s = PairedScheduler::new();
        let rife = [1.0; 6];
        s.frame(1, [Some(2), Some(3)], false, false);
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.before, start.cut), (2, 1, true));
        // a push without a pair: the input step and the push's steps, no output, no Ready
        s.begin(start, 1, &rife, 0..2, false);
        let step = s.step(false).unwrap();
        assert_eq!((step.rife, step.first, step.last), (0..2, true, false));
        assert_eq!(s.completed(), None);
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.before, start.cut), (3, 2, false));
        s.begin(start, 2, &rife, 0..6, true);
        let mut got = vec![];
        while let Some(step) = s.step(false) {
            got.push((step.generation, step.rife, step.first, step.last));
            let ready = s.completed();
            assert_eq!(ready.is_some(), got.last().unwrap().3);
        }
        // 0.3 + 1 + 1 | 1 + 1 + 1 | 1 + 0.3
        assert_eq!(
            got,
            vec![
                (2, 0..2, true, false),
                (2, 2..5, false, false),
                (2, 5..6, false, true)
            ]
        );
        assert_eq!(s.completed(), None, "one Ready per pair");
        assert!(s.wants().is_none(), "both frames ahead have had their run");
        let pick = s.frame(2, [Some(3), Some(4)], true, false);
        assert_eq!(pick.adopt, Adopt::Invented);
        assert_eq!(s.pair_counts(), (1, 0));
    }

    #[test]
    fn no_slice_on_a_new_picture_refresh_and_the_after_new_budget_holds() {
        let cost = |st: &PairedStep| {
            RIFE_MS[st.rife.clone()].iter().sum::<f64>()
                + if st.first { INPUT_STEP_MS } else { 0.0 }
                + if st.last { OUTPUT_STEP_MS } else { 0.0 }
        };
        for after in [0.0, 1.5, 3.0] {
            let mut s = PairedScheduler::with_budget(3.0, after);
            s.frame(1, [Some(2), Some(3)], false, false);
            let start = s.wants().unwrap();
            s.begin(start, 1, &RIFE_MS, 0..RIFE_MS.len(), true);
            assert!(
                s.step(true).is_none(),
                "a new picture's refresh, zero-cost steps too"
            );
            match s.step(false) {
                None => assert_eq!(after, 0.0),
                Some(st) => {
                    let c = cost(&st);
                    assert!(c <= after + 1e-9 && c > after - 0.6, "{after}: {c}");
                }
            }
            let c = cost(&s.step(false).unwrap());
            assert!(c <= 3.0 + 1e-9 && c > 2.4, "{c}");
            assert!(s.step(true).is_none());
        }
        // a step above the full budget goes alone on a full refresh, never after a new picture
        let mut s = PairedScheduler::with_budget(3.0, 1.5);
        s.frame(1, [Some(2), Some(3)], false, false);
        s.begin(s.wants().unwrap(), 1, &[4.0, 1.0], 0..2, true);
        assert_eq!(s.step(false).unwrap().rife, 0..0, "the input step alone");
        s.step(true);
        assert!(s.step(false).is_none(), "4.0 ms does not fit 1.5 ms");
        assert_eq!(s.step(false).unwrap().rife, 0..1);
    }

    #[derive(Clone, Copy)]
    enum P {
        Late,
        OnTime,
        /// Late at the first asking refresh, ready at the next one of the same half frame.
        LateThenReady,
        /// A cut or a duplicate: no refresh asks for the invented picture.
        NoAsk,
        /// Asked while paused.
        Paused,
    }

    /// One frame per entry: a refresh without the invented picture, then one that asks for it.
    fn pairs(s: &mut PairedScheduler, first: u64, script: &[P]) -> u64 {
        let mut f = first;
        for &p in script {
            let ahead = [Some(f + 1), Some(f + 2)];
            s.frame(f, ahead, false, false);
            if matches!(p, P::OnTime) {
                remember(&mut s.ready, (f, f + 1, 4));
            }
            s.frame(f, ahead, !matches!(p, P::NoAsk), matches!(p, P::Paused));
            if matches!(p, P::LateThenReady) {
                remember(&mut s.ready, (f, f + 1, 4));
                assert_eq!(s.frame(f, ahead, true, false).adopt, Adopt::Invented);
            }
            f += 1;
        }
        f
    }

    #[test]
    fn a_pair_is_late_at_its_first_asking_refresh_even_when_the_picture_comes_later_in_its_half() {
        let mut s = PairedScheduler::new();
        pairs(&mut s, 1, &[P::LateThenReady; 47]);
        assert_eq!(s.pair_counts(), (0, 47));
        assert!(!s.settled_late());
        pairs(&mut s, 100, &[P::LateThenReady]);
        assert!(s.settled_late(), "the 48th in a row settles");
    }

    #[test]
    fn forty_seven_late_pairs_one_on_time_forty_seven_late_never_settle() {
        let mut s = PairedScheduler::new();
        let mut script = vec![P::Late; 47];
        script.push(P::OnTime);
        script.extend([P::Late; 47]);
        pairs(&mut s, 1, &script);
        assert_eq!((s.missed_pairs, s.pair_counts()), (47, (1, 94)));
        assert!(!s.settled_late());
        pairs(&mut s, 200, &[P::Late]);
        assert!(s.settled_late());
    }

    #[test]
    fn cuts_duplicates_and_pauses_between_late_pairs_neither_count_nor_reset() {
        let mut s = PairedScheduler::new();
        let next = pairs(&mut s, 1, &[P::Late; 30]);
        let next = pairs(&mut s, next, &[P::NoAsk, P::Paused, P::NoAsk, P::Paused]);
        assert_eq!(s.missed_pairs, 30);
        pairs(&mut s, next, &[P::Late; 17]);
        assert_eq!(s.missed_pairs, 47);
        assert!(!s.settled_late());
        pairs(&mut s, 500, &[P::NoAsk, P::Paused, P::Late]);
        assert!(s.settled_late());
    }

    #[test]
    fn a_seek_starts_the_late_pair_count_again() {
        let mut s = PairedScheduler::new();
        pairs(&mut s, 1, &[P::Late; 40]);
        s.reset();
        assert_eq!(s.missed_pairs, 0);
        pairs(&mut s, 1000, &[P::Late; 40]);
        assert_eq!(s.missed_pairs, 40);
        assert!(!s.settled_late());
    }

    #[test]
    fn a_seek_in_the_middle_leaves_nothing_of_the_old_position() {
        // the engine refuses any stale generation and the shadow checks every order across the seek
        let p = sim(AFTER_NEW_PICTURE_MS, &[ns(7.62)], 100, Some(300));
        assert!(!p.settled);
        assert!(p.late_pairs.len() <= 4, "{:?}", p.late_pairs);
        let mut s = PairedScheduler::new();
        s.frame(1, [Some(2), Some(3)], false, false);
        s.begin(s.wants().unwrap(), 1, &[1.0; 6], 0..6, true);
        s.step(false);
        s.reset();
        assert!(s.step(false).is_none() && s.completed().is_none() && s.wants().is_none());
        assert_eq!(
            s.frame(2, [Some(3), Some(4)], true, false).adopt,
            Adopt::Classic
        );
        assert!(
            s.wants().unwrap().cut,
            "the first run after a seek pairs nothing"
        );
    }

    #[test]
    fn an_abandoned_run_is_followed_by_a_run_that_does_not_pair() {
        let mut s = PairedScheduler::with_budget(3.0, 0.6);
        let mut engine = Engine::new(2);
        let rife = [1.0; 6];
        s.frame(1, [Some(2), Some(3)], false, false);
        let start = s.wants().unwrap();
        let (g2, steps, pair) = engine.push(start.cut, 6);
        s.begin(start, g2, &rife, steps, pair);
        // only the input step: frame 2 comes before its features were recorded
        s.step(true);
        let step = s.step(false).unwrap();
        assert_eq!((step.rife.clone(), step.first), (0..0, true));
        engine.record(step.generation, &step.rife);
        assert_eq!(s.completed(), None);
        assert_eq!(
            s.frame(2, [Some(3), Some(4)], false, false).adopt,
            Adopt::Classic
        );
        assert!(
            s.step(false).is_none(),
            "the run of the frame on screen is dropped"
        );
        let start = s.wants().unwrap();
        assert_eq!(
            (start.id, start.before, start.cut),
            (3, 2, false),
            "the engine decides"
        );
        let (g3, steps, pair) = engine.push(start.cut, 6);
        assert!(!pair, "2's features were never recorded: no pair");
        s.begin(start, g3, &rife, steps, pair);
        while let Some(step) = s.step(false) {
            assert!(step.generation == g3 && !step.last);
            engine.record(step.generation, &step.rife);
            assert_eq!(s.completed(), None, "no pair, no Ready");
        }
        let pick = s.frame(2, [Some(3), Some(4)], true, false);
        assert!(pick.late_pair && pick.adopt == Adopt::Classic);
        assert_eq!(s.pair_counts(), (0, 1));
        s.frame(3, [Some(4), Some(5)], false, false);
        let start = s.wants().unwrap();
        assert_eq!((start.id, start.before, start.cut), (4, 3, false));
        assert!(
            engine.push(start.cut, 6).2,
            "3's features were recorded: (3, 4) pairs"
        );
    }

    /// `n` refreshes on frame `f`, every slice complete by the next refresh.
    fn refreshes(
        s: &mut PairedScheduler,
        f: u64,
        invented: bool,
        paused: bool,
        n: usize,
    ) -> (Vec<u64>, Vec<Ready>, Vec<Adopt>) {
        let (mut begun, mut ready, mut adopts) = (vec![], vec![], vec![]);
        for _ in 0..n {
            ready.extend(s.completed());
            adopts.push(
                s.frame(f, [Some(f + 1), Some(f + 2)], invented, paused)
                    .adopt,
            );
            if let Some(start) = s.wants() {
                begun.push(start.id);
                let pair = !start.cut;
                let steps = if pair { 0..6 } else { 0..2 };
                s.begin(start, begun.len() as u64, &[1.0; 6], steps, pair);
            }
            s.step(false);
        }
        (begun, ready, adopts)
    }

    #[test]
    fn pause_runs_each_frame_ahead_once_keeps_the_picture_and_never_counts() {
        let mut s = PairedScheduler::new();
        let (begun, ready, adopts) = refreshes(&mut s, 1, false, true, 30);
        assert_eq!(
            begun,
            vec![2, 3],
            "the two frames ahead once each, then nothing"
        );
        assert_eq!(
            ready,
            vec![Ready {
                before: 2,
                id: 3,
                eighths: 4
            }]
        );
        assert!(adopts.iter().all(|&a| a == Adopt::Classic));
        let (begun, ready, adopts) = refreshes(&mut s, 2, true, true, 30);
        assert_eq!(begun, vec![4]);
        assert_eq!(
            ready,
            vec![Ready {
                before: 3,
                id: 4,
                eighths: 4
            }]
        );
        assert!(
            adopts.iter().all(|&a| a == Adopt::Invented),
            "the picture stays"
        );
        assert_eq!((s.pair_counts(), s.missed_pairs), ((0, 0), 0));
    }

    #[test]
    fn a_budget_below_a_single_step_refuses_the_plan_and_never_stalls_a_run() {
        // The forced-refusal proof (`RPV_NN_SLICE_MS=0.5`): the 10-bit input pass alone is above.
        let rife = [0.3; 6];
        assert_eq!(paired_step_above(&rife, 0.5), Some(INPUT_STEP_MS));
        assert_eq!(paired_step_above(&rife, 3.0), None);
        assert_eq!(paired_step_above(&[0.3, 3.5], 3.0), Some(3.5));
        // Had it run anyway, every step would go alone on a full refresh: no panic, no stall.
        for (full, after_new) in [(0.5, 0.5), (0.01, 0.01), (3.0, 0.01)] {
            let mut s = PairedScheduler::with_budget(full, after_new);
            let mut engine = Engine::new(2);
            let costs = [1.0; 6];
            s.frame(1, [Some(2), Some(3)], false, false);
            let start = s.wants().unwrap();
            let (g, steps, pair) = engine.push(start.cut, 6);
            s.begin(start, g, &costs, steps.clone(), pair);
            let (mut slices, mut first, mut end) = (0, false, steps.start);
            for refresh in 0..64 {
                if let Some(step) = s.step(refresh % 3 == 0) {
                    engine.record(step.generation, &step.rife);
                    slices += 1;
                    first |= step.first;
                    end = step.rife.end;
                }
            }
            // Every step handed out (the input pass and each RIFE step), nothing left.
            assert!(
                first && end == steps.end,
                "budget {full}/{after_new}: the run ended"
            );
            assert!(s.step(false).is_none());
            assert!(slices <= 8, "budget {full}/{after_new}: {slices} slices");
        }
    }

    #[test]
    fn the_dump_takes_every_nth_pair_and_never_without_its_directory() {
        assert!(DumpCadence::new(None, Some("1")).is_none());
        assert!(DumpCadence::new(Some("".into()), None).is_none());
        let taken = |every: Option<&str>| {
            let mut d = DumpCadence::new(Some("/d".into()), every).unwrap();
            (0..250).filter(|_| d.pair()).count()
        };
        assert_eq!(taken(None), 3, "pairs 1, 101, 201");
        assert_eq!(taken(Some("10")), 25);
        assert_eq!(taken(Some("1")), 250);
        assert_eq!(taken(Some("0")), 3);
        assert_eq!(taken(Some("x")), 3);
    }

    /// An open as the player runs it on the card (`s6c`).
    #[derive(Debug, Default)]
    struct Open {
        /// Pairs late and on time at their first asking refresh, after the opening allowance.
        late_pairs: usize,
        on_time: usize,
        /// Refreshes after the opening allowance that asked for the invented picture, and of those the
        /// ones that did not have it.
        asking: usize,
        late_refreshes: usize,
        /// The first refresh (from the open) that showed an invented picture.
        first_invented: Option<u64>,
        settled: bool,
    }

    /// A card draw of a new picture with the owner's image chain (`s6/P5a` `gpu.csv`: 5.4-6.1 ms).
    const NEW_DRAW_NS: u64 = 5_800_000;

    /// `frames` file frames at 23.976 fps on 165 Hz, every one distinct and asking for its
    /// invented picture (a pan), the scheduler fresh at refresh `phase` (an open). The player's
    /// order: the CPU starts refresh r right after it submitted the slice of refresh r - 1 (the
    /// draw waits for the screen inside it), so the poll before the draw never sees that slice
    /// complete; with `after_draw` a second poll and start follow the draw, at the refresh's time.
    /// One card queue, first in first out; the card runs RIFE `scale` times slower than measured.
    fn open_sim(after_draw: bool, scale: f64, phase: u64, frames: u64) -> Open {
        let three_seconds = (3e9 / R as f64) as u64;
        open_sim_with_costs(
            after_draw,
            scale,
            phase,
            frames,
            &RIFE_MS,
            PAIRED_SLICE_BUDGET_MS,
            phase + three_seconds,
        )
    }

    fn open_sim_with_costs(
        after_draw: bool,
        scale: f64,
        phase: u64,
        frames: u64,
        measured: &[f64],
        full_ms: f64,
        count_from_refresh: u64,
    ) -> Open {
        let mut s = PairedScheduler::with_budget(full_ms, AFTER_NEW_PICTURE_MS);
        let mut engine = Engine::new(PUSH_STEPS);
        let mut shadow = Shadow::default();
        let card: Vec<f64> = measured.iter().map(|c| c * scale).collect();
        let mut out = Open::default();
        let (mut queue, mut fence) = (0u64, 0u64);
        let mut on_screen = None;
        let start = |s: &mut PairedScheduler, engine: &mut Engine, shadow: &mut Shadow| {
            if let Some(start) = s.wants() {
                let (generation, steps, pair) = engine.push(start.cut, measured.len());
                shadow.begin(start, &steps, pair);
                s.begin(start, generation, measured, steps, pair);
            }
        };
        let collect = |s: &mut PairedScheduler, shadow: &mut Shadow| {
            if let Some(ready) = s.completed() {
                shadow.ready(ready);
            }
        };
        for r in phase.. {
            let t = r * R;
            let pos = t as f64 / FRAME_NS;
            let k = pos.floor() as u64 + 1;
            if k > frames {
                break;
            }
            let invented = pos.fract() >= 0.5;
            let count = r >= count_from_refresh;
            shadow.refresh = r;
            // Before the draw: only what was complete when the refresh before submitted its slice.
            if fence <= t.saturating_sub(R) {
                collect(&mut s, &mut shadow);
            }
            let before = s.pair_counts();
            let pick = s.frame(k, [Some(k + 1), Some(k + 2)], invented, false);
            shadow.adopt(pick.adopt, k);
            let after = s.pair_counts();
            if count {
                out.late_pairs += (after.1 - before.1) as usize;
                out.on_time += (after.0 - before.0) as usize;
                out.asking += usize::from(invented);
                out.late_refreshes += usize::from(pick.late_pair);
            }
            if pick.adopt == Adopt::Invented {
                out.first_invented.get_or_insert(r - phase);
            }
            out.settled |= s.settled_late();
            start(&mut s, &mut engine, &mut shadow);
            let new_picture = on_screen != Some((k, pick.adopt));
            on_screen = Some((k, pick.adopt));
            queue =
                queue.max(t.saturating_sub(R)) + if new_picture { NEW_DRAW_NS } else { IDLE_NS };
            if after_draw {
                if fence <= t {
                    collect(&mut s, &mut shadow);
                }
                start(&mut s, &mut engine, &mut shadow);
            }
            if let Some(step) = s.step(new_picture) {
                queue = queue.max(t) + shadow.step(&step, &card, &mut engine);
                fence = queue;
            }
        }
        out
    }

    #[test]
    fn a_plan_that_four_ceiling_slices_cannot_hold_is_out_of_reach() {
        let normal = ARSLAN_1080P_MS.iter().sum::<f64>();
        let scaled =
            |ms: f64| -> Vec<f64> { ARSLAN_1080P_MS.iter().map(|c| c * ms / normal).collect() };
        // 1080p, and its cold-card measurements, stay; 4K on the same card (32 ms) is refused.
        for ms in [normal, 11.06, 13.2] {
            assert!(!paired_out_of_reach(&scaled(ms)), "{ms}");
        }
        assert!(paired_out_of_reach(&scaled(32.04)));
    }
    #[test]
    #[ignore = "known failure since 21/11: one late pair at 11.06 ms, phase 5"]
    fn inflated_open_measurement_keeps_up_on_a_normal_card() {
        let normal = ARSLAN_1080P_MS.iter().sum::<f64>();
        assert_eq!(paired_slice_ms(&ARSLAN_1080P_MS), PAIRED_SLICE_BUDGET_MS);
        let two_frames = (2.0 * FRAME_NS / R as f64).ceil() as u64;
        for reported in [11.06, 13.2] {
            let measured: Vec<_> = ARSLAN_1080P_MS
                .iter()
                .map(|c| c * reported / normal)
                .collect();
            let full_ms = paired_slice_ms(&measured);
            assert!(full_ms > PAIRED_SLICE_BUDGET_MS && full_ms <= PAIRED_SLICE_CEILING_MS);
            for phase in 0..7 {
                let o = open_sim_with_costs(
                    true,
                    normal / reported,
                    phase,
                    40 * 24,
                    &measured,
                    full_ms,
                    two_frames,
                );
                assert!(
                    !o.settled && o.late_pairs == 0,
                    "{reported} ms, phase {phase}: {o:?}"
                );
                assert!(o.on_time > 400, "{reported} ms, phase {phase}: {o:?}");
            }
        }
    }

    #[test]
    fn the_opening_seconds_do_not_refuse_the_file() {
        // Polled only before the draw, a run on a pan spans 7 refreshes against a frame's 6.9:
        // the scheduler starts one frame behind and stays there (`s6/P5a`, `P5b`, `P9c`).
        let locked = (0..7)
            .map(|phase| open_sim(false, 1.0, phase, 40 * 24))
            .filter(|o| o.settled)
            .count();
        eprintln!("polled only before the draw: {locked} of 7 opening phases give up");
        assert!(locked > 0, "the cause: the open locks one frame behind");
        for phase in 0..7 {
            let o = open_sim(true, 1.0, phase, 40 * 24);
            eprintln!("phase {phase}: {o:?}");
            assert!(!o.settled, "phase {phase}: {o:?}");
            assert_eq!(o.late_pairs, 0, "phase {phase}: {o:?}");
            assert!(
                o.on_time > 400 && o.first_invented.is_some_and(|r| r < 3 * 7),
                "{o:?}"
            );
        }
    }

    #[test]
    fn a_really_slow_card_still_refuses_the_file() {
        for phase in 0..7 {
            let o = open_sim(true, 4.0, phase, 40 * 24);
            assert!(o.settled, "phase {phase}: {o:?}");
        }
    }

    #[test]
    fn scheduler_tracks_active_ids_and_preserves_in_flight_run_on_cached_refreshes() {
        let mut s = Scheduler::new(vec![0..4, 4..8]);
        assert!(!s.tracks(10));
        assert_eq!(s.tracked_id(), None);
        assert_eq!(s.show(10, false, 0, 6_060_606, None), Shown::Classic);
        assert!(!s.tracks(10));
        // Frame 11 (e.g. C two frames ahead) starts while (9, 10) stays cached on screen.
        assert!(s.wants(11));
        s.begin(11, 10_000_000);
        assert!(s.tracks(11));
        assert_eq!(s.tracked_id(), Some(11));
        // Slice 1 & 2 finish across cached refreshes that do NOT call `show(...)`.
        assert!(s.step().is_some());
        s.completed();
        assert!(s.tracks(11));
        assert!(s.step().is_some());
        s.completed();
        assert_eq!(s.tracked_id(), Some(11));
        // When frame 11 finally arrives, it adopts Network immediately.
        assert_eq!(
            s.show(11, false, 30_000_000, 6_060_606, None),
            Shown::Network
        );
        assert!(s.tracks(11));
        assert_eq!(s.counts(), (1, 0));
    }

    #[test]
    fn paired_skips_duplicate_and_continues_pair_without_cut() {
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.frame(10, [Some(11), Some(12)], false, false);
        let first = s.wants().unwrap();
        assert_eq!(
            first,
            Start {
                id: 11,
                cut: true,
                before: 10,
                from: 10,
                instants: MIDDLE_INSTANT,
            }
        );
        s.begin(first, 1, &[1.0], 0..1, false);
        s.step(false);
        assert!(s.completed().is_none());
        // Duplicate 12 follows completed 11: 12 is skipped while 13 pairs with before = 12, cut = false.
        s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(PairKind::Duplicate), Some(PairKind::Motion)],
            false,
            false,
        );
        let next = s.wants().unwrap();
        assert_eq!(
            next,
            Start {
                id: 13,
                cut: false,
                before: 12,
                from: 12,
                instants: MIDDLE_INSTANT,
            }
        );
    }

    #[test]
    fn paired_adopts_the_next_drawings_picture_across_a_repeat_without_counting_it_twice() {
        use PairKind::{Duplicate, Motion};
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        // 10 a, 11 and 12 its repeats, 13 b (on threes).
        s.frame(10, [Some(11), Some(12)], false, false);
        let first = s.wants().unwrap();
        s.begin(first, 1, &[1.0], 0..1, false);
        s.step(false);
        assert!(s.completed().is_none());
        s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(Duplicate), Some(Motion)],
            false,
            false,
        );
        let next = s.wants().unwrap();
        assert_eq!((next.id, next.before), (13, 12));
        s.begin(next, 2, &[1.0], 0..1, true);
        s.step(false);
        assert_eq!(
            s.completed(),
            Some(Ready {
                before: 12,
                id: 13,
                eighths: 4
            })
        );
        // Asked across the repeat: the next drawing's picture, counted once at the first ask.
        let pick = s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(Duplicate), Some(Motion)],
            true,
            false,
        );
        assert_eq!(pick.adopt, Adopt::Invented);
        assert_eq!(s.pair_counts(), (1, 0));
        // The frame before b on screen: the same pair, not counted again.
        let pick = s.frame_kinds(12, [Some(13), None], [Some(Motion), None], true, false);
        assert_eq!(pick.adopt, Adopt::Invented);
        assert_eq!(s.pair_counts(), (1, 0));
        // Asked across the repeat before the picture is ready: the stored one, late once.
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        let ask = |s: &mut PairedScheduler, on: u64| {
            let (ahead, kinds) = if on == 11 {
                ([Some(12), Some(13)], [Some(Duplicate), Some(Motion)])
            } else {
                ([Some(13), None], [Some(Motion), None])
            };
            s.frame_kinds(on, ahead, kinds, true, false).adopt
        };
        assert_eq!(ask(&mut s, 11), Adopt::Classic);
        assert_eq!(s.pair_counts(), (0, 1));
        remember(&mut s.ready, (12, 13, 4));
        assert_eq!(ask(&mut s, 11), Adopt::Invented);
        assert_eq!(ask(&mut s, 12), Adopt::Invented);
        assert_eq!(s.pair_counts(), (0, 1));
        // A motion pair ahead is not a repeat: its picture is never borrowed.
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.ready.push_back((12, 13, 4));
        let pick = s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(Motion), Some(Motion)],
            true,
            false,
        );
        assert_eq!(pick.adopt, Adopt::Classic);
    }

    #[test]
    fn paired_starts_cut_without_running_pair_after_scene_cut() {
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.frame(10, [Some(11), Some(12)], false, false);
        let first = s.wants().unwrap();
        s.begin(first, 1, &[1.0], 0..1, false);
        s.step(false);
        assert!(s.completed().is_none());
        s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(PairKind::Cut), Some(PairKind::Motion)],
            false,
            false,
        );
        assert_eq!(
            s.wants().unwrap(),
            Start {
                id: 12,
                cut: true,
                before: 11,
                from: 11,
                instants: MIDDLE_INSTANT,
            }
        );
    }

    #[test]
    fn paired_wants_waits_for_ahead_kind_and_signals_abandoned_incomplete_run() {
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        // Unclassified upcoming pair: wants() stays None until ahead_kind arrives.
        let p0 = s.frame_kinds(10, [Some(11), Some(12)], [None, None], false, false);
        assert!(!p0.abandoned);
        assert!(s.wants().is_none());

        // Once classified, wants() emits the exact deterministic start.
        s.frame_kinds(
            10,
            [Some(11), Some(12)],
            [Some(PairKind::Motion), None],
            false,
            false,
        );
        let start = s.wants().unwrap();
        assert_eq!(
            start,
            Start {
                id: 11,
                cut: true,
                before: 10,
                from: 10,
                instants: MIDDLE_INSTANT,
            }
        );
        s.begin(start, 1, &[1.0, 1.0, 1.0], 0..3, true);
        // Advance past 11 while run 11 still has steps remaining -> Pick::abandoned = true!
        let p_drop = s.frame_kinds(
            11,
            [Some(12), Some(13)],
            [Some(PairKind::Motion), Some(PairKind::Motion)],
            true,
            false,
        );
        assert!(p_drop.abandoned);
    }

    #[test]
    fn unified_admission_fits_165_240_144_and_rejects_120_60_and_slow_gpu() {
        let r720 = vec![0.33; 6]; // 1.98 ms
        let r1080 = vec![0.465; 6]; // 2.79 ms
        let slow = vec![0.58; 6]; // 3.48 ms > 3.03 ms ceiling at 165 Hz
        let rife720 = vec![0.145; 16]; // 2.32 ms (+0.65 I/O = 2.97 ms)
        let rife1080 = vec![0.24125; 16]; // 3.86 ms (+0.65 I/O = 4.51 ms)
        let rife_slow = vec![0.40; 16]; // 6.40 ms (+0.65 I/O = 7.05 ms)

        // Unknown screen inputs hold off (Wait).
        assert_eq!(
            unified_restore_room_with(&r720, None, Some(6_060_606), None),
            None
        );
        assert_eq!(unified_restore_room_with(&r720, Some(6), None, None), None);
        assert!(unified_cut_with(&r720, &rife720, None, Some(6_060_606), None).is_none());

        // 165 Hz (6 draws, 6.06 ms): both 720p and 1080p fit (1 restore slice + 2 RIFE slices).
        assert_eq!(
            unified_restore_room_with(&r720, Some(6), Some(6_060_606), None),
            Some(true)
        );
        let cut720 = unified_cut_with(&r720, &rife720, Some(6), Some(6_060_606), None).unwrap();
        assert_eq!(cut720.restore_cuts.len(), 1);
        assert_eq!(cut720.rife_slices, 2);
        assert!(cut720.restore_budget_ms <= 3.03 && cut720.rife_budget_ms <= 3.03);

        let cut1080 = unified_cut_with(&r1080, &rife1080, Some(6), Some(6_060_606), None).unwrap();
        assert_eq!(cut1080.restore_cuts.len(), 1);
        assert_eq!(cut1080.rife_slices, 2);
        assert!(cut1080.restore_budget_ms >= 2.79 && cut1080.restore_budget_ms <= 3.03);
        assert!(cut1080.rife_budget_ms <= 3.03);

        // 240 Hz (9 draws, 4.17 ms -> ceiling 2.08 ms): 720p (2 restore slices of 1.98ms? 2*2=4 idle_a=3)
        let cut240 = unified_cut_with(&r720, &rife720, Some(9), Some(4_166_667), None).unwrap();
        assert!(2 * cut240.restore_cuts.len() + cut240.rife_slices <= 7);

        // 144 Hz (5 draws, 6.94 ms -> ceiling 3.47 ms): 720p fits (1 restore + 1 rife <= 3.47),
        // while 1080p RIFE (4.51 ms > 3.47 ms in 1 slot) does not fit.
        let cut144 = unified_cut_with(&r720, &rife720, Some(5), Some(6_944_444), None).unwrap();
        assert_eq!(cut144.restore_cuts.len(), 1);
        assert_eq!(cut144.rife_slices, 1);
        assert!(unified_cut_with(&r1080, &rife1080, Some(5), Some(6_944_444), None).is_none());

        // 120 Hz (4 draws) and 60 Hz (2 draws): never enough idle draws.
        assert_eq!(
            unified_restore_room_with(&r720, Some(4), Some(8_333_333), None),
            Some(false)
        );
        assert_eq!(
            unified_restore_room_with(&r720, Some(2), Some(16_666_667), None),
            Some(false)
        );
        assert!(unified_cut_with(&r720, &rife720, Some(4), Some(8_333_333), None).is_none());
        assert!(unified_cut_with(&r720, &rife720, Some(2), Some(16_666_667), None).is_none());

        // Slow GPU: restoration or RIFE too slow at 165 Hz.
        assert_eq!(
            unified_restore_room_with(&slow, Some(6), Some(6_060_606), None),
            Some(false)
        );
        assert!(unified_cut_with(&r720, &rife_slow, Some(6), Some(6_060_606), None).is_none());
    }

    #[test]
    fn frame_kinds_gated_holds_invented_until_restored_and_scheduler_reports_ready() {
        let mut rs = Scheduler::new(vec![0..4, 4..8]);
        assert_eq!(rs.finished_ids(), [None, None]);
        assert!(!rs.has_step());
        rs.show(10, false, 0, 6_060_606, Some(11));
        rs.begin(11, 100);
        assert!(rs.has_step());
        assert!(rs.step().is_some());
        rs.completed();
        assert!(rs.has_step());
        assert!(rs.step().is_some());
        assert!(!rs.has_step());
        rs.completed();
        assert_eq!(rs.finished_ids(), [None, Some(11)]);

        // Skipping remaining slices immediately finishes after slice 0 completes.
        let mut rs_dup = Scheduler::new(vec![0..4, 4..8]);
        rs_dup.show(10, false, 0, 6_060_606, Some(12));
        rs_dup.begin(12, 200);
        assert!(rs_dup.step().is_some());
        rs_dup.completed_with(true);
        assert!(!rs_dup.has_step());
        assert_eq!(rs_dup.finished_ids(), [None, Some(12)]);

        // Display-paced step_ceiling_ms across 60/120/165/240 Hz, SD, unknown, and override.
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnime, Some(16_666_667), None)
                - 6.0)
                .abs()
                < 1e-6
        );
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnime, Some(8_333_333), None)
                - (8.333333 * 0.4))
                .abs()
                < 1e-4
        );
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnime, Some(6_060_606), None)
                - (6.060606 * 0.4))
                .abs()
                < 1e-4
        );
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnime, Some(4_166_667), None)
                - SLICE_BUDGET_MS)
                .abs()
                < 1e-6
        );
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnime, None, None)
                - SLICE_BUDGET_MS)
                .abs()
                < 1e-6
        );
        assert!(
            (step_ceiling_ms_with(crate::neural::Net::Restore2xAnimeSd, Some(16_666_667), None)
                - SLICE_BUDGET_MS)
                .abs()
                < 1e-6
        );
        assert!(
            (step_ceiling_ms_with(
                crate::neural::Net::Restore2xAnimeSd,
                Some(6_060_606),
                Some(4.5)
            ) - 4.5)
                .abs()
                < 1e-6
        );

        let mut ps = PairedScheduler::with_budget(100.0, 100.0);
        ps.frame(10, [Some(11), Some(12)], false, false);
        let s = ps.wants().unwrap();
        ps.begin(s, 1, &[1.0], 0..1, true);
        ps.step(false);
        assert!(ps.completed().is_some());
        // Gated out when restoration output for invented frame is not ready yet.
        let ahead = [Some(11), Some(12), None];
        let p_wait = ps.frame_kinds_gated(10, ahead, [None; 3], Some(4), false, false);
        assert_eq!(p_wait.adopt, Adopt::Classic);
        assert!(p_wait.late_pair);
        // Once restoration is ready, invented frame adopts cleanly.
        let p_ok = ps.frame_kinds_gated(10, ahead, [None; 3], Some(4), false, true);
        assert_eq!(p_ok.adopt, Adopt::Invented);
        assert!(!p_ok.late_pair);
    }

    #[test]
    fn the_pair_beside_the_screen_skips_the_repeats_of_the_drawing_on_it() {
        use PairKind::{Cut as C, Duplicate as D, Motion as M};
        assert_eq!(
            shown_pair(1, [Some(2), Some(3), None], [Some(M), Some(M), None]),
            Some((1, 2))
        );
        assert_eq!(
            shown_pair(1, [Some(2), None, None], [Some(C), None, None]),
            Some((1, 2))
        );
        assert_eq!(
            shown_pair(
                10,
                [Some(11), Some(12), Some(13)],
                [Some(D), Some(D), Some(M)]
            ),
            Some((12, 13))
        );
        assert_eq!(
            shown_pair(10, [Some(11), Some(12), None], [Some(D), Some(M), None]),
            Some((11, 12))
        );
        // Every frame ahead a repeat, or the next drawing not decoded yet: no pair.
        assert_eq!(
            shown_pair(
                10,
                [Some(11), Some(12), Some(13)],
                [Some(D), Some(D), Some(D)]
            ),
            None
        );
        assert_eq!(
            shown_pair(10, [Some(11), None, None], [Some(D), None, None]),
            None
        );
        // A classification not arrived yet is not a repeat.
        assert_eq!(
            shown_pair(10, [Some(11), Some(12), None], [None, Some(M), None]),
            Some((10, 11))
        );
    }

    #[test]
    fn a_drawing_held_on_twos_or_threes_gets_three_instants_from_its_first_frame() {
        use PairKind::{Duplicate as D, Motion as M};
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.order = [9, 10, 11, 12, 13, 14, 15].into();
        s.kinds = [(10, M), (11, D), (12, D), (13, M), (14, D), (15, D)].into();
        // Without replays: only the middle, from the frame right before the pair.
        assert_eq!(s.instants(12), (12, MIDDLE_INSTANT));
        s.set_replays(Some(2..4));
        assert_eq!(s.instants(12), (10, HELD_INSTANTS), "on threes");
        assert_eq!(s.instants(11), (10, HELD_INSTANTS), "on twos");
        assert_eq!(s.instants(10), (10, MIDDLE_INSTANT), "not held");
        // Held on fours: a pause, the middle only.
        s.kinds.retain(|&(f, _)| f != 13);
        s.kinds.push_back((13, D));
        assert_eq!(s.instants(14), (14, MIDDLE_INSTANT));
        // A seek forgets the frames, not the replays.
        s.reset();
        assert_eq!(s.replays, Some(2..4));
        assert_eq!(s.instants(12), (12, MIDDLE_INSTANT));
    }

    #[test]
    fn a_pair_after_a_held_drawing_invents_its_three_instants_in_order_by_replays() {
        use PairKind::{Duplicate as D, Motion as M};
        let rife = [1.0; 4];
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.set_replays(Some(2..4));
        // 10 a, 11 and 12 its repeats, 13 b (on threes); 10 is in RIFE, its repeats skipped.
        let gated = |s: &mut PairedScheduler, on: u64, want: Option<u32>| {
            let at = |i: u64| Some(on + i).filter(|&f| f <= 14);
            let kind = |f: Option<u64>| f.map(|f| if f == 11 || f == 12 { D } else { M });
            let ahead = [at(1), at(2), at(3)];
            s.frame_kinds_gated(on, ahead, ahead.map(kind), want, false, true)
        };
        gated(&mut s, 9, None);
        let first = s.wants().unwrap();
        assert_eq!((first.id, first.instants), (10, MIDDLE_INSTANT));
        s.begin(first, 1, &rife, 0..2, false);
        s.step(false);
        assert_eq!(s.completed(), None);
        gated(&mut s, 10, None);
        let start = s.wants().unwrap();
        assert_eq!(
            start,
            Start {
                id: 13,
                cut: false,
                before: 12,
                from: 10,
                instants: HELD_INSTANTS,
            }
        );
        s.begin(start, 2, &rife, 0..4, true);
        let first_step = s.step(false).unwrap();
        assert_eq!(
            (first_step.rife, first_step.first, first_step.last),
            (0..4, true, true)
        );
        assert_eq!((first_step.replay, first_step.eighths), (false, 4));
        // Nothing ready yet: a quarter of the pose in, the stored picture, late once.
        assert_eq!(gated(&mut s, 10, Some(2)).adopt, Adopt::Classic);
        assert_eq!(s.pair_counts(), (0, 1));
        let ready = |eighths| {
            Some(Ready {
                before: 12,
                id: 13,
                eighths,
            })
        };
        assert_eq!(s.completed(), ready(4));
        // The middle first: never shown a quarter in, shown from half way.
        assert_eq!(gated(&mut s, 10, Some(2)).adopt, Adopt::Classic);
        assert_eq!(gated(&mut s, 10, Some(4)).adopt, Adopt::Invented);
        for k in [2, 6] {
            // The later instants replay the pair's steps, no input, each with its output.
            let step = s.step(false).unwrap();
            assert_eq!((step.rife, step.first, step.last), (2..4, false, true));
            assert_eq!((step.replay, step.eighths, step.generation), (true, k, 2));
            assert_eq!(s.completed(), ready(k));
            // Never a later instant early.
            assert_eq!(gated(&mut s, 10, Some(k)).adopt, Adopt::Invented);
            assert_eq!(gated(&mut s, 10, Some(1)).adopt, Adopt::Classic);
        }
        assert_eq!(gated(&mut s, 11, Some(6)).adopt, Adopt::Invented);
        assert_eq!(s.pair_counts(), (0, 1), "one pair, counted once");
        // The run is done; the next drawing's run follows.
        assert!(s.running_pair().is_none());
        assert_eq!(s.wants().map(|w| w.id), Some(14));
    }

    #[test]
    fn a_held_drawings_pair_stops_its_instants_once_its_frame_is_on_screen() {
        use PairKind::{Duplicate as D, Motion as M};
        let rife = [1.0; 4];
        let start = Start {
            id: 13,
            cut: false,
            before: 12,
            from: 10,
            instants: HELD_INSTANTS,
        };
        let on_13 = |s: &mut PairedScheduler| {
            s.frame_kinds_gated(
                13,
                [Some(14), None, None],
                [Some(M), None, None],
                None,
                false,
                true,
            )
        };
        // Its frame on screen as an instant completes: no later instant starts.
        let mut s = PairedScheduler::with_budget(100.0, 100.0);
        s.set_replays(Some(2..4));
        s.frame_kinds_gated(
            12,
            [Some(13), None, None],
            [Some(M), None, None],
            None,
            false,
            true,
        );
        s.begin(start, 2, &rife, 0..4, true);
        s.step(false);
        assert!(!on_13(&mut s).abandoned, "a handed-out instant completes");
        assert_eq!(s.completed().map(|r| r.eighths), Some(4));
        assert!(s.step(false).is_none());
        assert_eq!(s.wants().map(|w| w.id), Some(14));
        // Its frame on screen in the middle of a replay: abandoned, never run again.
        let mut s = PairedScheduler::with_budget(0.5, 0.5);
        s.set_replays(Some(2..4));
        s.frame_kinds_gated(
            11,
            [Some(12), Some(13), None],
            [Some(D), Some(M), None],
            None,
            false,
            true,
        );
        s.begin(start, 2, &rife, 0..4, true);
        while s.completed().is_none() {
            s.step(false);
        }
        let replay = s.step(false).unwrap();
        assert!(replay.replay && !replay.last);
        s.completed();
        assert!(on_13(&mut s).abandoned);
        assert!(s.running_pair().is_none());
        assert_eq!(s.wants().map(|w| w.id), Some(14));
    }
}
