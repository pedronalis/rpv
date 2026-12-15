use super::*;
use std::io::Write;

const POINTS: usize = 7;

fn durations(ticks: [u64; POINTS], bits: u32, period: f32) -> [u64; POINTS - 1] {
    let mask = u64::MAX >> (64 - bits);
    std::array::from_fn(|i| {
        ((ticks[i + 1].wrapping_sub(ticks[i]) & mask) as f64 * period as f64).round() as u64
    })
}

#[derive(Clone, Copy)]
struct PendingFrame {
    seq: u64,
    fresh: bool,
    costed: bool,
    encoded: bool,
    synthed: bool,
}

pub(super) struct Profile {
    pool: vk::QueryPool,
    bits: u32,
    period: f32,
    pending: [Option<PendingFrame>; FRAMES_IN_FLIGHT],
    /// The stage file, only under `RPV_GPU_PROFILE`; the timer runs without it.
    output: Option<std::io::BufWriter<std::fs::File>>,
    cost: PictureCost,
    /// Device time of the final step only (OSD, subtitles and `record_encode`: point 4 -> 5).
    final_cost: PictureCost,
    /// Device time of `record_synth_canvas` + final step (`3 -> 5`), sampled only on synth draws.
    synth_cost: PictureCost,
    /// Device time of every draw (`0 -> 5`) against the wall clock.
    busy: Busy,
    /// The same, read apart by the fit screen's line, so the line shows what the fit decides on.
    glance: Busy,
}

/// The timestamps the picture cost reads: the quality draw's work, from its start through the
/// image graph, the overlay and the encode, without the copy to the swapchain image (point 5 to
/// 6), which waits for the compositor to give the image back.
const COST_FROM: usize = 0;
const SYNTH_FROM: usize = 3;
const FINAL_FROM: usize = 4;
const COST_TO: usize = 5;

/// The card is 2-3 times slower for 0.3-0.45 s after an idle stretch (AGENTS.md): draws that
/// follow a gap this long, a reset or the start stay out of the average until it has passed.
const IDLE: std::time::Duration = std::time::Duration::from_millis(250);
const WARM_UP: std::time::Duration = std::time::Duration::from_millis(500);

/// Smoothed device time of a draw that processed a new picture (the image graph's cost).
#[derive(Default)]
struct PictureCost {
    /// Warm draws only, each an eighth.
    ns: Option<u64>,
    /// The last draw of a card still waking up: what a draw costs right now, kept apart.
    cold: Option<u64>,
    last: Option<std::time::Instant>,
    warm_from: Option<std::time::Instant>,
}

impl PictureCost {
    /// A new graph or picture size: the old cost says nothing of it.
    fn reset(&mut self) {
        *self = Self::default();
    }
    /// One draw of a new picture, read at `now`. Each counts an eighth, once the card is warm.
    fn sample(&mut self, now: std::time::Instant, ns: u64) {
        if self.last.is_none_or(|l| now.duration_since(l) > IDLE) {
            self.warm_from = Some(now + WARM_UP);
        }
        self.last = Some(now);
        if self.warm_from.is_some_and(|w| now < w) {
            self.cold = Some(ns);
            return;
        }
        self.cold = None;
        self.ns = Some(self.ns.map_or(ns, |s| (s * 7 + ns) / 8));
    }
    /// The cost to plan with: while the card wakes up, its slower draws bound it from below (a
    /// stride too long for half a second rather than late pictures); never the average.
    fn value(&self) -> Option<u64> {
        self.ns.max(self.cold)
    }
}

/// Device time of every warm draw against the wall clock it spans: how much of the card the
/// draws keep busy. The network's slices, sent apart, are not in it.
#[derive(Default)]
struct Busy {
    ns: u64,
    /// Where the stretch being summed starts: once the card is warm, then at each read.
    from: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
}

impl Busy {
    fn sample(&mut self, now: std::time::Instant, ns: u64) {
        // A cold card (the start, after a pause) draws slower: its draws and their time stay out.
        if self.last.is_none_or(|l| now.duration_since(l) > IDLE) {
            self.from = Some(now + WARM_UP);
            self.ns = 0;
        }
        self.last = Some(now);
        if self.from.is_some_and(|f| now >= f) {
            self.ns += ns;
        }
    }
    /// The busy share since the last read, then a new stretch; none while the card is cold.
    fn take(&mut self, now: std::time::Instant) -> Option<f32> {
        let from = self.from.filter(|&f| now > f)?;
        let share = self.ns as f64 / now.duration_since(from).as_nanos() as f64;
        self.from = Some(now);
        self.ns = 0;
        Some(share as f32)
    }
}

impl Profile {
    pub(super) fn new(
        instance: &ash::Instance,
        device: &ash::Device,
        pdev: vk::PhysicalDevice,
        family: u32,
    ) -> Res<Option<Self>> {
        let path = std::env::var_os("RPV_GPU_PROFILE");
        let bits = unsafe { instance.get_physical_device_queue_family_properties(pdev) }
            [family as usize]
            .timestamp_valid_bits;
        if bits == 0 {
            if path.is_none() {
                return Ok(None);
            }
            return Err("graphics queue has no timestamp support".into());
        }
        let period = unsafe { instance.get_physical_device_properties(pdev) }
            .limits
            .timestamp_period;
        let output = match path {
            Some(path) => {
                let mut output = std::io::BufWriter::new(std::fs::File::create(path)?);
                writeln!(
                    output,
                    "seq,new_frame,upload_ns,yuv_ns,source_copy_ns,scale_ns,overlay_ns,present_copy_ns,total_ns"
                )?;
                Some(output)
            }
            None => None,
        };
        let pool = match unsafe {
            device.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count((FRAMES_IN_FLIGHT * POINTS) as u32),
                None,
            )
        } {
            Ok(pool) => pool,
            // Only a profile asked for may stop the start; the timer alone is optional.
            Err(_) if output.is_none() => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Ok(Some(Self {
            pool,
            bits,
            period,
            pending: [None; FRAMES_IN_FLIGHT],
            output,
            cost: PictureCost::default(),
            final_cost: PictureCost::default(),
            synth_cost: PictureCost::default(),
            busy: Busy::default(),
            glance: Busy::default(),
        }))
    }

    // The caller has waited for this slot's fence; never wait on a query in the frame loop.
    pub(super) fn collect(&mut self, device: &ash::Device, slot: usize) -> Res<()> {
        if let Some(PendingFrame {
            seq,
            fresh,
            costed,
            encoded,
            synthed,
        }) = self.pending[slot].take()
        {
            let now = std::time::Instant::now();
            // A draw without the image graph (image quality off, a fallback): old graph costs no longer apply.
            if (fresh || encoded) && !costed {
                self.cost.reset();
                self.final_cost.reset();
                self.synth_cost.reset();
            }
            let Some(output) = self.output.as_mut() else {
                // The timer alone writes only points 0 and 3..=5 (see `mark`): a read over the
                // unwritten 1 and 2 is never ready. Two reads, and it never stalls.
                let mut start = [0u64; 1];
                let mut tail = [0u64; COST_TO - SYNTH_FROM + 1];
                let read = |point: usize, data: &mut [u64]| {
                    unsafe {
                        device.get_query_pool_results(
                            self.pool,
                            (slot * POINTS + point) as u32,
                            data,
                            vk::QueryResultFlags::TYPE_64,
                        )
                    }
                    .is_ok()
                };
                if !read(COST_FROM, &mut start) || !read(SYNTH_FROM, &mut tail) {
                    return Ok(());
                }
                let mask = u64::MAX >> (64 - self.bits);
                let span = |from: u64| {
                    let d = tail[COST_TO - SYNTH_FROM].wrapping_sub(from) & mask;
                    (d as f64 * self.period as f64).round() as u64
                };
                let whole = span(start[0]);
                // A draw outside the image graph may hold the swapchain wait in its span: no load.
                let load = if costed { whole } else { 0 };
                self.busy.sample(now, load);
                self.glance.sample(now, load);
                if costed {
                    if fresh {
                        self.cost.sample(now, whole);
                    }
                    if encoded {
                        self.final_cost
                            .sample(now, span(tail[FINAL_FROM - SYNTH_FROM]));
                    }
                    if synthed {
                        self.synth_cost.sample(now, span(tail[0]));
                    }
                }
                return Ok(());
            };
            let mut ticks = [0u64; POINTS];
            unsafe {
                device.get_query_pool_results(
                    self.pool,
                    (slot * POINTS) as u32,
                    &mut ticks,
                    vk::QueryResultFlags::TYPE_64,
                )?;
            }
            let d = durations(ticks, self.bits, self.period);
            let load = if costed {
                d[COST_FROM..COST_TO].iter().sum()
            } else {
                0
            };
            self.busy.sample(now, load);
            self.glance.sample(now, load);
            if fresh && costed {
                self.cost.sample(now, d[COST_FROM..COST_TO].iter().sum());
            }
            if encoded && costed {
                self.final_cost
                    .sample(now, d[FINAL_FROM..COST_TO].iter().sum());
            }
            if synthed && costed {
                self.synth_cost
                    .sample(now, d[SYNTH_FROM..COST_TO].iter().sum());
            }
            writeln!(
                output,
                "{seq},{},{},{},{},{},{},{},{}",
                u8::from(fresh),
                d[0],
                d[1],
                d[2],
                d[3],
                d[4],
                d[5],
                d.iter().sum::<u64>()
            )?;
            output.flush()?;
        }
        Ok(())
    }

    /// The smoothed device time of a draw that processed a new picture, once one was read.
    pub(super) fn picture_ns(&self) -> Option<u64> {
        self.cost.value()
    }
    /// The smoothed device time of the final step only (OSD, subtitles and `record_encode`).
    pub(super) fn final_ns(&self) -> Option<u64> {
        self.final_cost.value()
    }
    /// The smoothed device time of `record_synth_canvas` + final step (`3 -> 5`).
    pub(super) fn synth_ns(&self) -> Option<u64> {
        self.synth_cost.value()
    }
    /// The share of the wall clock since the last read the draws kept the card busy, warm draws
    /// only; none while the card is cold.
    pub(super) fn busy_share(&mut self, now: std::time::Instant) -> Option<f32> {
        self.busy.take(now)
    }
    /// [`Profile::busy_share`] on a stretch of its own: reading it leaves the fit's stretch whole.
    pub(super) fn busy_glance(&mut self, now: std::time::Instant) -> Option<f32> {
        self.glance.take(now)
    }
    /// The image graph or the picture size changed: measure anew.
    pub(super) fn forget_cost(&mut self) {
        self.cost.reset();
        self.final_cost.reset();
        self.synth_cost.reset();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin(
        &mut self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        slot: usize,
        seq: u64,
        fresh: bool,
        costed: bool,
        encoded: bool,
        synthed: bool,
    ) {
        unsafe {
            device.cmd_reset_query_pool(cb, self.pool, (slot * POINTS) as u32, POINTS as u32);
        }
        self.pending[slot] = Some(PendingFrame {
            seq,
            fresh,
            costed,
            encoded,
            synthed,
        });
        self.mark(device, cb, slot, 0);
    }

    pub(super) fn mark(
        &self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        slot: usize,
        point: usize,
    ) {
        // Without a stage file only the points the cost reads are written.
        if self.output.is_none()
            && point != COST_FROM
            && point != SYNTH_FROM
            && point != FINAL_FROM
            && point != COST_TO
        {
            return;
        }
        unsafe {
            device.cmd_write_timestamp2(
                cb,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                self.pool,
                (slot * POINTS + point) as u32,
            );
        }
    }

    pub(super) fn destroy(mut self, device: &ash::Device) {
        for slot in 0..FRAMES_IN_FLIGHT {
            if let Err(e) = self.collect(device, slot) {
                eprintln!("rpv: GPU profile: {e}");
            }
        }
        unsafe {
            device.destroy_query_pool(self.pool, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cold card's first draws, the draws after an idle stretch and a 4K cost before a new
    /// graph never reach the average; warm draws move it an eighth at a time.
    #[test]
    fn picture_cost_keeps_cold_draws_out_of_the_average_and_starts_over_on_reset() {
        let ms = std::time::Duration::from_millis;
        let t0 = std::time::Instant::now();
        let mut c = PictureCost::default();
        // Start: half a second of cold draws at 25 ms only bound the cost while they last.
        for k in 0..12 {
            c.sample(t0 + ms(k * 40), 25_000_000);
        }
        assert_eq!((c.ns, c.value()), (None, Some(25_000_000)));
        c.sample(t0 + ms(520), 8_000_000);
        assert_eq!(c.value(), Some(8_000_000));
        c.sample(t0 + ms(560), 16_000_000);
        assert_eq!(c.value(), Some(9_000_000));
        // A pause: the slow draws after it bound the cost, then the warm estimate is back.
        c.sample(t0 + ms(5_000), 24_000_000);
        assert_eq!(c.value(), Some(24_000_000));
        c.sample(t0 + ms(5_520), 9_000_000);
        assert_eq!(c.value(), Some(9_000_000));
        // A 4K graph's cost does not carry into the next file's.
        c.sample(t0 + ms(5_560), 30_000_000);
        c.reset();
        assert_eq!(c.value(), None);
    }

    #[test]
    fn final_step_cost_tracks_cold_and_warm_draws_separately_and_resets() {
        let ms = std::time::Duration::from_millis;
        let t0 = std::time::Instant::now();
        let mut final_c = PictureCost::default();
        for k in 0..13 {
            final_c.sample(t0 + ms(k * 40), 600_000);
        }
        assert_eq!(final_c.value(), Some(600_000));
        final_c.sample(t0 + ms(520), 120_000);
        assert_eq!(final_c.value(), Some(120_000));
        final_c.sample(t0 + ms(530), 200_000);
        assert_eq!(final_c.value(), Some(130_000));
        final_c.reset();
        assert_eq!(final_c.value(), None);
    }

    /// Draws in the card's first half second and after a pause count neither their time nor
    /// the wall clock; each read starts a new stretch.
    #[test]
    fn busy_share_sums_warm_draws_only_and_restarts_at_each_read() {
        let ms = std::time::Duration::from_millis;
        let t0 = std::time::Instant::now();
        let mut b = Busy::default();
        assert_eq!(b.take(t0), None);
        // Cold start: 25 ms draws every 40 ms count nothing until 500 ms have passed.
        for k in 0..12 {
            b.sample(t0 + ms(k * 40), 25_000_000);
        }
        assert_eq!(b.take(t0 + ms(460)), None);
        // Warm: 10 ms of every 40 ms, read over 400 ms.
        for k in 13..=22 {
            b.sample(t0 + ms(k * 40), 10_000_000);
        }
        let share = b.take(t0 + ms(900)).unwrap();
        assert!((share - 0.25).abs() < 0.01, "{share}");
        // Nothing drawn since the read: an idle card.
        assert_eq!(b.take(t0 + ms(1_000)), Some(0.0));
        // A pause: the stretch starts again once the card is warm.
        for k in 0..3 {
            b.sample(t0 + ms(5_000 + k * 200), 40_000_000);
        }
        assert_eq!(b.take(t0 + ms(5_450)), None);
        b.sample(t0 + ms(5_520), 40_000_000);
        let share = b.take(t0 + ms(5_540)).unwrap();
        assert!((share - 1.0).abs() < 0.01, "{share}");
    }

    #[test]
    fn stage_durations_respect_counter_wrap_and_timestamp_period() {
        assert_eq!(durations([250, 254, 2, 6, 10, 14, 18], 8, 2.5), [10; 6]);
    }

    #[test]
    fn full_width_counter_does_not_overflow_mask() {
        assert_eq!(durations([u64::MAX, 1, 3, 5, 7, 9, 11], 64, 1.0), [2; 6]);
    }

    #[test]
    fn synth_span_measures_synth_plus_final_stages() {
        let d = durations([0, 10, 20, 30, 100, 140, 150], 64, 1.0);
        let synth_plus_final: u64 = d[SYNTH_FROM..COST_TO].iter().sum();
        assert_eq!(synth_plus_final, 110);
    }
}
