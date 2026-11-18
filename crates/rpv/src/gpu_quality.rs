//! Experimental float graph; the compatibility renderer remains the default.
use super::*;
use rpv::{
    image_quality::{self, Cache, Key},
    neural::{self, Choice, Content, ContentLatch, Net, NeuralKey, Situation, StrengthLatch},
    neural_slices::{self, Scheduler, Shown},
    plan_cost,
    playback::Frame,
};
use rpv_image_vk::{
    Result as ImageResult,
    graph::Plan,
    production::{DeviceOwner, Input, NeuralNet, Pipeline, SourceViews},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
struct Owner(Arc<rpv_vkvideo::DeviceContext>, bool, bool);
// The adopted context owns the same enabled synchronization2 device and queues
// as Gpu; Quality is destroyed only after the presentation fences/device idle.
unsafe impl DeviceOwner for Owner {
    fn device(&self) -> &ash::Device {
        &self.0.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.0
                .instance
                .get_physical_device_memory_properties(self.0.pdev)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.0
                .instance
                .get_physical_device_format_properties(self.0.pdev, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe { self.0.instance.get_physical_device_properties(self.0.pdev) }.limits
    }
    fn fma32_enabled(&self) -> bool {
        self.1
    }
    fn int8_dot_enabled(&self) -> bool {
        self.2
    }
    fn check(&self) -> ImageResult<()> {
        Ok(())
    }
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        Some(&self.0.submit_lock)
    }
}
/// The network side of the quality path: the models loading in the background, the one-time
/// check of the device, and the plan kept across pipeline rebuilds (its memory is the big one).
pub(super) struct NeuralState {
    models: Option<Arc<std::sync::OnceLock<neural::Models>>>,
    /// Whether the int8 path works on this device; checked the first time a network is wanted.
    device_ok: Option<bool>,
    /// Networks the memory budget refused at a source extent.
    refused: Vec<(Net, [u32; 2])>,
    /// Networks too slow for this file's frame rate (a step above the slice, or late three
    /// frames in a row): refused until the file changes.
    slow: Vec<(Net, [u32; 2])>,
    /// The file's compression strength as the decision sees it, latched.
    strength: StrengthLatch,
    /// The scan's verdict on the file, latched: unknown until it answers, then it stays.
    content: ContentLatch,
    pub(super) plans: Option<(Net, [u32; 2], Rc<RefCell<rpv_nn::Plan>>)>,
    /// The cost entry the plan above was made from, when it came from the cache: removed if the
    /// plan proves wrong for the file, so the next open measures again.
    cost_entry: Option<std::path::PathBuf>,
    /// The slices of the plan above, from the cost of each step measured when it was created.
    cuts: Vec<std::ops::Range<usize>>,
    /// Frames whose network finished in time / frames shown classic, from pipelines already gone.
    base: (u64, u64),
    /// The frame that follows the one on screen, prepared for the first slice.
    next: Option<Next>,
    next_seen: Option<u64>,
    /// The (network, extent) the picture wants and has no plan for yet.
    want: Option<(Net, [u32; 2])>,
    /// The worker creating that plan: self-test, memory and cost of each step, off the render thread.
    job: Option<Job>,
    /// Command buffers and fences of the slices, which are submitted on their own after the
    /// refresh's presenting submit; made when the first slice is recorded.
    slices: Option<SliceSlots>,
}
/// Rotating command buffers and fences for the slice submits.
struct SliceSlots {
    cmds: Vec<vk::CommandBuffer>,
    fences: Vec<vk::Fence>,
    next: usize,
    /// The last slice submitted and not yet seen complete: its slot, and whether it is the
    /// first of its run (it reads the parameter buffer the next draw rewrites).
    pending: Option<(usize, bool)>,
}
const SLICE_SLOTS: usize = 3;
/// What the worker hands back.
struct Done {
    /// Set when the worker ran the device check: whether it passed.
    device_ok: Option<bool>,
    outcome: Result<(rpv_nn::Plan, Vec<f64>), String>,
    /// The cache entry the costs were taken from (none when they were measured).
    cost_entry: Option<std::path::PathBuf>,
}
struct Job {
    net: Net,
    /// The paired plan (restoration 1x + RIFE): its own slice budget. Step 5b sets it.
    paired: bool,
    extent: [u32; 2],
    done: std::sync::mpsc::Receiver<Done>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}
/// A network plan with its slices.
type SlicedPlan = (Rc<RefCell<rpv_nn::Plan>>, Vec<std::ops::Range<usize>>);
struct Next {
    id: u64,
    cpu: Option<Vec<u8>>,
    gpu: Option<Frame>,
}
impl NeuralState {
    pub(super) fn new(key: NeuralKey) -> Self {
        Self {
            models: (key != NeuralKey::Off).then(neural::load_in_background),
            device_ok: None,
            refused: vec![],
            slow: vec![],
            strength: StrengthLatch::default(),
            content: ContentLatch::default(),
            plans: None,
            cost_entry: None,
            cuts: vec![],
            base: (0, 0),
            next: None,
            next_seen: None,
            want: None,
            job: None,
            slices: None,
        }
    }
    /// Frees the slice command buffers and fences; the device is idle.
    pub(super) fn destroy_slices(&mut self, device: &ash::Device, pool: vk::CommandPool) {
        if let Some(slots) = self.slices.take() {
            unsafe {
                device.free_command_buffers(pool, &slots.cmds);
                for f in slots.fences {
                    device.destroy_fence(f, None);
                }
            }
        }
    }
    /// Waits for the worker, if any, and drops what it made; the device must still be alive.
    pub(super) fn finish(&mut self) {
        if let Some(job) = self.job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
            drop(job.done);
        }
    }
}
/// The plan, the way a worker makes it: the device check the first time, the memory, and the
/// cost of each step. Each queue submission takes the submit lock by itself (`Owner`).
struct Request {
    ctx: Arc<rpv_vkvideo::DeviceContext>,
    fma: bool,
    queue: vk::Queue,
    queue_family: u32,
    timestamp_bits: u32,
    model: Arc<rpv_nn::Model>,
    extent: [u32; 2],
    check_device: bool,
    /// Where the costs of a plan are kept and under which key; none: measure every time.
    costs: Option<(plan_cost::Cache, plan_cost::Key)>,
    /// The paired plan: its slice budget decides what is worth storing.
    paired: bool,
}
fn build_plan(r: Request, stop: &std::sync::atomic::AtomicBool) -> Done {
    use std::sync::atomic::Ordering::Relaxed;
    let owner: Arc<dyn DeviceOwner> = Arc::new(Owner(r.ctx, r.fma, true));
    let mut device_ok = None;
    if r.check_device {
        let checked = rpv_nn::Plan::probe(&*owner).and_then(|()| {
            rpv_nn::Plan::self_test(
                owner.clone(),
                r.queue,
                r.queue_family,
                rpv_nn::Precision::Int8,
            )
            .map(|_| ())
        });
        device_ok = Some(checked.is_ok());
        if let Err(e) = checked {
            return Done {
                device_ok,
                outcome: Err(format!("network off, {e}")),
                cost_entry: None,
            };
        }
    }
    let mut cost_entry = None;
    let outcome = (|| {
        if stop.load(Relaxed) {
            return Err("network off, the player is closing".to_string());
        }
        let [w, h] = r.extent;
        let mut plan = rpv_nn::Plan::new(
            owner,
            &r.model,
            r.extent,
            rpv_nn::Precision::Int8,
            rpv_nn::NN_BUDGET,
        )
        .map_err(|e| format!("network off at {w}x{h}, {e}"))?;
        if stop.load(Relaxed) {
            return Err("network off, the player is closing".to_string());
        }
        let measure = |plan: &mut rpv_nn::Plan| {
            plan.measure_steps(r.queue, r.queue_family, r.timestamp_bits, 20, 15)
                .map_err(|e| format!("network off, steps not measured: {e}"))
        };
        let store = |counts: &[u32], costs: &[f64]| {
            if let Some((cache, key)) = &r.costs
                && plan_cost::worth_storing(costs, neural_slices::slice_budget_ms(r.paired))
            {
                let entry = plan_cost::Entry {
                    counts: counts.to_vec(),
                    costs: costs.to_vec(),
                };
                let _ = cache.save(key, &entry);
            }
        };
        // The second time a network is used at a size on this card its measured costs are read
        // back; an entry that does not fit this plan is ignored and the plan is measured.
        let found = r.costs.as_ref().and_then(|(cache, key)| cache.load(key));
        if let plan_cost::Source::Cached(entry) = plan_cost::source(found, plan.steps()) {
            let split = entry.counts.iter().any(|&n| n > 1);
            if split {
                plan.split_bands(&entry.counts)
                    .map_err(|e| format!("network off, steps not split: {e}"))?;
            }
            if plan_cost::costs_fit(&entry, plan.steps()) {
                cost_entry = r.costs.as_ref().map(|(cache, key)| cache.path(key));
                return Ok((plan, entry.costs));
            }
            if split {
                // Already split with the stored counts: the bands' own costs are measured once.
                let costs = measure(&mut plan)?;
                store(&entry.counts, &costs);
                return Ok((plan, costs));
            }
        }
        let mut costs = measure(&mut plan)?;
        // A convolution above the grain is cut into row bands so a slice can end between them;
        // the slicer then gets the bands' own measured costs.
        let counts = rpv_nn::band_counts(&costs, rpv_nn::BAND_GRAIN_MS, rpv_nn::MAX_BANDS);
        if counts.iter().any(|&n| n > 1) {
            if stop.load(Relaxed) {
                return Err("network off, the player is closing".to_string());
            }
            plan.split_bands(&counts)
                .map_err(|e| format!("network off, steps not split: {e}"))?;
            costs = measure(&mut plan)?;
        }
        store(&counts, &costs);
        Ok((plan, costs))
    })();
    Done {
        device_ok,
        outcome,
        cost_entry,
    }
}
/// One plan shared by every pipeline built over the same source extent.
struct SharedPlan(Rc<RefCell<rpv_nn::Plan>>);
impl NeuralNet for SharedPlan {
    fn input(&self) -> (vk::Buffer, u64) {
        self.0.borrow().input()
    }
    fn output(&self) -> (vk::Buffer, u64) {
        self.0.borrow().output()
    }
    fn output_size(&self) -> [u32; 3] {
        self.0.borrow().output_size()
    }
    fn steps(&self) -> usize {
        self.0.borrow().steps()
    }
    unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: std::ops::Range<usize>,
    ) -> ImageResult<()> {
        unsafe { NeuralNet::record(&mut *self.0.borrow_mut(), cb, steps) }
    }
}
pub(super) struct Quality {
    pub(super) pipeline: Pipeline,
    /// Present with a network: what to record per refresh and what a shown frame gets.
    slicer: Option<Scheduler>,
    /// The next frame's GPU planes, kept until the first slice that reads them has completed.
    lease: Option<Frame>,
    lease_armed: bool,
    cache: Cache,
    retained: Option<rpv_vkvideo::GpuFrame>,
    last_source_ns: Option<i64>,
}
impl Quality {
    fn new(
        ctx: Arc<rpv_vkvideo::DeviceContext>,
        key: &Key,
        upload: u64,
        fma_enabled: bool,
        int8_enabled: bool,
        net: Option<SlicedPlan>,
    ) -> ImageResult<Self> {
        let mut pipeline = Pipeline::new(
            Arc::new(Owner(ctx, fma_enabled, int8_enabled)),
            Plan::new(key.settings.clone(), upload)?,
            upload,
        )?;
        let mut slicer = None;
        if let Some((net, cuts)) = net.filter(|_| key.settings.neural) {
            pipeline.attach_neural(Box::new(SharedPlan(net)))?;
            pipeline.enable_slicing()?;
            slicer = Some(Scheduler::new(cuts));
        }
        Ok(Self {
            pipeline,
            slicer,
            lease: None,
            lease_armed: false,
            cache: Cache::default(),
            retained: None,
            last_source_ns: None,
        })
    }
}
impl Gpu {
    /// Takes the worker's result, if it has finished: the plan is kept (the picture switches to it
    /// at the next frame it draws) or the network is refused for that size, said once.
    fn neural_poll(&mut self) {
        let Some(job) = self.quality_neural.job.as_ref() else {
            return;
        };
        let got = match job.done.try_recv() {
            Ok(d) => Some(d),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        let job = self.quality_neural.job.take().unwrap();
        let _ = job.thread.join();
        let refuse = |me: &mut Self, message: String| {
            neural::say_once(message);
            me.quality_neural.refused.push((job.net, job.extent));
        };
        let Some(done) = got else {
            refuse(self, "network off, the plan worker failed".into());
            return;
        };
        if let Some(ok) = done.device_ok {
            self.quality_neural.device_ok = Some(ok);
        }
        match done.outcome {
            Ok((plan, costs)) => {
                // A single step above the slice cannot be spread: it would hold up every
                // refresh it runs in, so the network is not used for this file.
                let budget = neural_slices::slice_budget_ms(job.paired);
                if let Some(big) = costs.iter().find(|c| **c > budget) {
                    neural::say_once(format!(
                        "network off, a step of {big:.2} ms is above the {budget} ms slice"
                    ));
                    self.quality_neural.slow.push((job.net, job.extent));
                    // Costs that came from the cache and made the plan unusable: measure next time.
                    if let Some(path) = &done.cost_entry {
                        plan_cost::remove(path);
                    }
                    return;
                }
                let cuts = neural_slices::slices(&costs, budget);
                eprintln!(
                    "rpv: neural plan {:?} {}x{} steps={} slices={} cached={} budget_ms={} total_ms={:.2} step_ms={:.2?}",
                    job.net,
                    job.extent[0],
                    job.extent[1],
                    costs.len(),
                    cuts.len(),
                    done.cost_entry.is_some(),
                    budget,
                    costs.iter().sum::<f64>(),
                    costs,
                );
                self.quality_neural.plans =
                    Some((job.net, job.extent, Rc::new(RefCell::new(plan))));
                self.quality_neural.cuts = cuts;
                self.quality_neural.cost_entry = done.cost_entry;
            }
            Err(message) => refuse(self, message),
        }
    }
    /// Starts the worker for the plan the picture wants, once the pipeline that may hold the
    /// previous plan is gone (its memory goes first). Nothing here waits.
    fn neural_pump(&mut self) {
        if self.quality_neural.job.is_some() {
            return;
        }
        let Some((net, extent)) = self.quality_neural.want.take() else {
            return;
        };
        let Some(ctx) = self.decode_context.clone() else {
            return;
        };
        let Some(model) = self
            .quality_neural
            .models
            .as_ref()
            .and_then(|m| m.get())
            .and_then(|m| m.get(net))
            .cloned()
        else {
            return;
        };
        self.quality_neural.plans = None;
        // Step 5b builds the paired plan (restoration 1x + RIFE) and sets this.
        let paired = false;
        let timestamp_bits = unsafe {
            self.instance
                .get_physical_device_queue_family_properties(self.pdev)
        }
        .get(self.queue_family as usize)
        .map_or(0, |f| f.timestamp_valid_bits);
        let properties = unsafe { self.instance.get_physical_device_properties(self.pdev) };
        let costs = plan_cost::cache_dir()
            .zip(neural::net_hash(net))
            .map(|(dir, model)| {
                (
                    plan_cost::Cache::new(dir),
                    plan_cost::Key {
                        model,
                        extent,
                        precision: rpv_nn::Precision::Int8,
                        device: properties
                            .device_name_as_c_str()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        driver: properties.driver_version,
                        paired,
                    },
                )
            });
        let request = Request {
            ctx,
            fma: self.quality_fma,
            queue: self.queue,
            queue_family: self.queue_family,
            timestamp_bits,
            model,
            extent,
            check_device: self.quality_neural.device_ok.is_none(),
            costs,
            paired,
        };
        let (tx, done) = std::sync::mpsc::channel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        match std::thread::Builder::new()
            .name("rpv-nn-plan".into())
            .spawn(move || {
                let _ = tx.send(build_plan(request, &flag));
            }) {
            Ok(thread) => {
                self.quality_neural.job = Some(Job {
                    net,
                    paired,
                    extent,
                    done,
                    stop,
                    thread,
                });
            }
            Err(e) => {
                neural::say_once(format!("network off, no thread for the plan: {e}"));
                self.quality_neural.refused.push((net, extent));
            }
        }
    }
    /// The network this picture gets, if any: `neural::decide`, then what the device allows. While
    /// the plan is being made (or the device checked) on the worker, the answer is `None`: the
    /// classic picture is shown, and the answer changes when the plan is ready.
    fn neural_net(&mut self, key: &Key, loss: f64) -> Option<Net> {
        if self.quality_options.neural == NeuralKey::Off {
            return None;
        }
        self.quality_neural.want = None;
        self.neural_poll();
        let models = self.quality_neural.models.as_ref()?.get()?.available();
        let s = key.settings.source;
        let choice = neural::decide(&Situation {
            key: self.quality_options.neural,
            detected: self.quality_neural.content.update(self.quality_content),
            source: s.visible,
            output: key.settings.output,
            hdr: matches!(key.settings.color.transfer, 16 | 18),
            strength: self.quality_neural.strength.update(loss),
            models,
            memory_ok: true,
        });
        // The 2x network first for what it serves; where it is refused, the 1x anime network
        // (contract: 1x for anime always).
        let mut candidates = match choice {
            Choice::Restore1x(Content::Anime) => vec![Net::Restore1xAnime],
            Choice::Restore1x(Content::Film) => vec![Net::Restore1xFilm],
            Choice::Upscale2x => {
                let mut v = vec![Net::Restore2xAnime];
                if models.restore1x_anime {
                    v.push(Net::Restore1xAnime);
                }
                v
            }
            _ => return None,
        };
        let blocked = |me: &Self, net: Net| {
            // The 2x picture did not fit before for this geometry: this file takes the classic path.
            (net == Net::Restore2xAnime
                && me.quality_edge_blocked == Some((s.visible, key.settings.canvas)))
                || me.quality_neural.refused.contains(&(net, s.extent))
                || me.quality_neural.slow.contains(&(net, s.extent))
        };
        for net in &candidates {
            if blocked(self, *net) {
                // Its plan, if any, goes with the pipeline that is about to be replaced.
                if matches!(&self.quality_neural.plans, Some((n, e, _)) if (*n, *e) == (*net, s.extent))
                {
                    self.quality_neural.plans = None;
                }
            }
        }
        candidates.retain(|n| !blocked(self, *n));
        let net = *candidates.first()?;
        if self.quality_neural.device_ok.is_none()
            && (self.decode_context.is_none() || !self.quality_int8)
        {
            neural::say_once("network off, the device has no int8 dot product".into());
            self.quality_neural.device_ok = Some(false);
        }
        if self.quality_neural.device_ok == Some(false) {
            return None;
        }
        if let Some((n, e, _)) = &self.quality_neural.plans
            && (*n, *e) == (net, s.extent)
        {
            return Some(net);
        }
        self.quality_neural.want = Some((net, s.extent));
        None
    }
    /// The plan of `net` at the source extent, when the worker has made it.
    fn neural_plan(&self, net: Net, extent: [u32; 2]) -> Option<SlicedPlan> {
        let (n, e, plan) = self.quality_neural.plans.as_ref()?;
        ((*n, *e) == (net, extent)).then(|| (plan.clone(), self.quality_neural.cuts.clone()))
    }
    /// A file was closed: what was refused for being too slow for it is tried again.
    pub fn neural_new_file(&mut self) {
        self.quality_neural.slow.clear();
        self.quality_neural.strength.reset();
        self.quality_neural.content.reset();
    }
    /// Frames whose network finished in time, and frames shown with the classic picture instead.
    pub fn neural_counts(&self) -> (u64, u64) {
        let (done, late) = self
            .quality
            .as_ref()
            .and_then(|q| q.slicer.as_ref())
            .map_or((0, 0), |s| s.counts());
        (
            self.quality_neural.base.0 + done,
            self.quality_neural.base.1 + late,
        )
    }
    /// The decoded frame behind the one about to be drawn, so the network can start on it. Cheap
    /// unless a network runs: a frame is prepared once, whatever the number of refreshes.
    pub fn set_next_frame(&mut self, next: Option<&Frame>) {
        if self.quality.as_ref().is_none_or(|q| q.slicer.is_none()) {
            self.quality_neural.next = None;
            return;
        }
        let Some(f) = next else {
            self.quality_neural.next = None;
            self.quality_neural.next_seen = None;
            return;
        };
        let id = f.identity();
        if self.quality_neural.next_seen == Some(id) {
            return;
        }
        self.quality_neural.next_seen = Some(id);
        self.quality_neural.next = match f {
            Frame::Cpu(c) => image_quality::canonical(c).ok().map(|b| Next {
                id,
                cpu: Some(b),
                gpu: None,
            }),
            Frame::Gpu(g) => Some(Next {
                id,
                cpu: None,
                gpu: Some(Frame::Gpu(g.clone())),
            }),
        };
    }
    /// Whether the last slice submitted is complete (nothing submitted counts as complete).
    /// Polled, not waited for, except for the first slice of a run.
    fn slice_complete(&mut self) -> bool {
        let Some(slots) = self.quality_neural.slices.as_mut() else {
            return true;
        };
        let Some((slot, first)) = slots.pending else {
            return true;
        };
        let fence = slots.fences[slot];
        let done = if first {
            unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) }.is_ok()
        } else {
            unsafe { self.device.get_fence_status(fence) }.unwrap_or(true)
        };
        if done {
            slots.pending = None;
        }
        done
    }
    /// Waits for every slice in flight: before anything they use is replaced or destroyed.
    fn wait_slices(&mut self) {
        if let Some(slots) = self.quality_neural.slices.as_mut() {
            let _ = unsafe { self.device.wait_for_fences(&slots.fences, true, u64::MAX) };
            slots.pending = None;
        }
        if let Some(q) = self.quality.as_mut() {
            if let Some(s) = q.slicer.as_mut() {
                s.completed();
            }
            if std::mem::take(&mut q.lease_armed) {
                q.lease = None;
            }
        }
    }
    /// Records the refresh's slice, if the scheduler has one, in a command buffer of its own and
    /// submits it after the present submit. Nothing waits for it here.
    unsafe fn submit_slice(&mut self) -> Res<()> {
        let Some(q) = self.quality.as_mut() else {
            return Ok(());
        };
        let Some(step) = q.slicer.as_mut().and_then(|s| s.step()) else {
            return Ok(());
        };
        let slots = match &mut self.quality_neural.slices {
            Some(slots) => slots,
            none => {
                let cmds = unsafe {
                    self.device.allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(self.pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(SLICE_SLOTS as u32),
                    )
                }?;
                let mut fences = vec![];
                for _ in 0..SLICE_SLOTS {
                    fences.push(unsafe {
                        self.device.create_fence(
                            &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                            None,
                        )
                    }?);
                }
                none.insert(SliceSlots {
                    cmds,
                    fences,
                    next: 0,
                    pending: None,
                })
            }
        };
        let slot = slots.next;
        let (cb, fence) = (slots.cmds[slot], slots.fences[slot]);
        unsafe {
            // This slot's previous slice is SLICE_SLOTS submits old.
            self.device.wait_for_fences(&[fence], true, u64::MAX)?;
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
            self.device.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            q.pipeline.sliced_record(cb, step.steps, step.first)?;
            self.device.end_command_buffer(cb)?;
        }
        q.lease_armed |= step.first;
        // The first slice reads the next frame's planes: it waits for that frame's decode.
        let mut waits = vec![];
        if step.first
            && let Some(Frame::Gpu(g)) = &q.lease
        {
            waits.push(
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(g.ready.0)
                    .value(g.ready.1)
                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
            );
        }
        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
        let _lock = self
            .decode_context
            .as_ref()
            .map(|c| c.submit_lock.lock().unwrap_or_else(|p| p.into_inner()));
        unsafe {
            self.device.reset_fences(&[fence])?;
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .command_buffer_infos(&cbs)],
                fence,
            )?;
        }
        slots.next = (slot + 1) % SLICE_SLOTS;
        slots.pending = Some((slot, step.first));
        Ok(())
    }
    /// Starts the network on the prepared next frame when the scheduler wants one: its planes go
    /// to the next frame's own upload (or its views are bound), once. A GPU frame whose decode
    /// has not completed waits for a later refresh; presentation never waits for it.
    fn start_ahead(&mut self) {
        let Some(q) = self.quality.as_mut() else {
            return;
        };
        let (Some(s), Some(n)) = (q.slicer.as_mut(), self.quality_neural.next.as_ref()) else {
            return;
        };
        if !s.wants(n.id) {
            return;
        }
        let input = match (&n.cpu, &n.gpu) {
            (Some(bytes), _) => Input::Cpu(bytes),
            (_, Some(Frame::Gpu(g))) => {
                let done = unsafe { self.device.get_semaphore_counter_value(g.ready.0) }
                    .is_ok_and(|v| v >= g.ready.1);
                if !done {
                    return;
                }
                Input::Gpu(SourceViews {
                    views: [g.luma, g.chroma, g.chroma],
                    layout: vk::ImageLayout::GENERAL,
                })
            }
            _ => return,
        };
        let began = unsafe { q.pipeline.sliced_begin(input) }.is_ok();
        let n = self.quality_neural.next.take().unwrap();
        if began {
            s.begin(n.id, rpv_core::clock::monotonic_ns());
            q.lease = n.gpu;
            q.lease_armed = false;
        }
    }
    pub fn set_grain_model(&mut self, model: Option<rpv_image::restore::grain::Model>) {
        if model.is_none() && self.quality_grain_model.is_some() {
            self.quality_grain_ramp = Default::default();
            self.quality_grain_level = Default::default();
        }
        self.quality_grain_model = model;
    }

    pub fn set_grain_floor(&mut self, floor: [f64; 8]) {
        self.quality_grain_floor = floor;
    }

    pub fn set_upscaled_master(&mut self, marked: bool) {
        self.quality_upscaled_master = marked;
    }

    pub fn set_content(&mut self, content: Content) {
        self.quality_content = content;
    }

    fn quality_fallback(
        &mut self,
        error: rpv_image_vk::Error,
        frame: &Frame,
        overlay: Option<&[u32]>,
    ) -> Res<Vec<Row>> {
        if matches!(
            error,
            rpv_image_vk::Error::Vulkan(_) | rpv_image_vk::Error::Guard(_)
        ) {
            return Err(Box::new(error));
        }
        self.restore_hdr()?;
        eprintln!("rpv: image-quality unsupported: {error}; using compatibility renderer");
        self.wait_slices();
        self.quality.take();
        self.quality_enabled = false;
        self.subtitles.take();
        self.destroy_osd();
        self.osd = Some(self.create_osd()?);
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.video_pts = None;
        self.draw_video(frame, overlay)
    }
    pub(super) fn draw_quality(&mut self, frame: &Frame, overlay: Option<&[u32]>) -> Res<Vec<Row>> {
        unsafe {
            self.device.wait_for_fences(&self.fences, true, u64::MAX)?;
        }
        // The presenting submits are complete. A slice runs after its refresh's present and is
        // seen complete here only when its fence says so (the first slice of a run is waited
        // for: the next draw rewrites the parameters it reads).
        if self.slice_complete()
            && let Some(q) = self.quality.as_mut()
        {
            if let Some(s) = q.slicer.as_mut() {
                s.completed();
            }
            // The planes the first slice read can go back to the decoder.
            if std::mem::take(&mut q.lease_armed) {
                q.lease = None;
            }
        }
        if self.overlay_dirty || self.subtitle_dirty {
            self.quality_overlay_epoch = self.quality_overlay_epoch.wrapping_add(1);
        }
        self.prepare_subtitles();
        let mut key = match image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            self.quality_overlay_epoch.wrapping_mul(2) | u64::from(overlay.is_some()),
            self.quality_options,
        ) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        // The mark arrives per file, after playback started; the edge stage it may switch on
        // is part of the graph, so this rebuilds the pipeline once.
        key.set_upscaled_master(self.quality_upscaled_master);
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let source_ns = self
            .metadata
            .get(&(self.present_id + 1))
            .map(|m| m.0.saturating_mul(1000));
        let reset_peak = self.video_pts.is_none();
        // Grain and cleanup must reset the same compression history on seek/open.
        let delta = if reset_peak {
            0.0
        } else {
            source_ns
                .zip(self.quality.as_ref().and_then(|q| q.last_source_ns))
                .map_or(1.0 / 24.0, |(now, last)| {
                    (i128::from(now) - i128::from(last)) as f64 / 1e9
                })
        };
        let model = self
            .quality_grain_model
            .as_ref()
            .filter(|_| self.quality_options.grain);
        let ramp = self.quality_grain_ramp.update(model, key.picture, delta);
        let loss = self
            .quality_grain_level
            .update(key.picture, key.metadata.quantizer, delta);
        key.set_grain(model, loss, ramp);
        let wanted_net = self.neural_net(&key, loss);
        key.set_neural(
            wanted_net.is_some(),
            wanted_net == Some(Net::Restore2xAnime),
        );
        // The file's own grain, whatever the resynthesis key says: a scan that measured no
        // grain has nothing to protect, so the contour cleanup keeps its full limits.
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        // Zeros when the key is off, so nothing downstream sees a floor it must not use.
        key.grain_floor = if self.quality_options.grain_guard {
            self.quality_grain_floor
        } else {
            [0.0; 8]
        };
        let replace = self
            .quality
            .as_ref()
            .is_none_or(|q| key.requires_pipeline(q.pipeline.settings()));
        // A frame shown classic whose own network has since finished is drawn once more.
        let redraw = replace
            || self
                .quality
                .as_ref()
                .is_some_and(|q| q.cache.needs_redraw(&key))
            || self
                .quality
                .as_ref()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(|s| s.refresh_due());
        let mut adopt = None;
        if redraw {
            let same_picture = !replace
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache_picture() == Some(key.picture));
            let bytes = if !same_picture {
                if let Frame::Cpu(f) = frame {
                    match image_quality::canonical(f) {
                        Ok(v) => Some(v),
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if replace {
                let Some(ctx) = self.decode_context.clone() else {
                    return self.quality_fallback(
                        rpv_image_vk::Error::Invalid("owned device context unavailable"),
                        frame,
                        overlay,
                    );
                };
                let fma_enabled = self.quality_fma;
                let int8_enabled = self.quality_int8;
                let upload = bytes.as_ref().map_or(4, |b| b.len().max(4)) as u64;
                let net = match wanted_net.filter(|_| key.settings.neural) {
                    Some(n) => {
                        let plan = self.neural_plan(n, key.settings.source.extent);
                        if plan.is_none() {
                            // Not enough memory: this picture takes the classic path.
                            key.set_neural(false, false);
                        }
                        plan
                    }
                    None => None,
                };
                if let Some(s) = self.quality.as_ref().and_then(|q| q.slicer.as_ref()) {
                    let (done, late) = s.counts();
                    self.quality_neural.base.0 += done;
                    self.quality_neural.base.1 += late;
                }
                self.quality_neural.next = None;
                self.quality_neural.next_seen = None;
                // A slice in flight uses what the replacement destroys.
                self.wait_slices();
                let built = build_settled(
                    &mut key,
                    wanted_net,
                    &mut self.quality_neural.refused,
                    &mut self.quality_edge_blocked,
                    |k, with_net| {
                        replace_completed(&mut self.quality, || {
                            Quality::new(
                                ctx.clone(),
                                k,
                                upload,
                                fma_enabled,
                                int8_enabled,
                                net.clone().filter(|_| with_net),
                            )
                        })
                    },
                );
                if let Err(e) = built {
                    return self.quality_fallback(e, frame, overlay);
                }
            }
            // Display time for the fair-late rule: the monotonic clock, and the output's refresh
            // period as the presentation timing or the observed intervals know it (0: not yet).
            let now_ns = rpv_core::clock::monotonic_ns();
            let refresh_ns = self.known_refresh_ns().unwrap_or(0);
            let q = self.quality.as_mut().unwrap();
            let input = if same_picture {
                Input::Retained
            } else {
                match frame {
                    Frame::Cpu(_) => Input::Cpu(bytes.as_deref().unwrap()),
                    Frame::Gpu(f) => Input::Gpu(SourceViews {
                        views: [f.luma, f.chroma, f.chroma],
                        layout: vk::ImageLayout::GENERAL,
                    }),
                }
            };
            q.pipeline.set_guard_floor(&key.grain_floor);
            if let Err(e) = unsafe {
                q.pipeline.prepare_frame(
                    input,
                    key.picture,
                    key.metadata.quantizer,
                    delta,
                    key.grain_model,
                )
            } {
                return self.quality_fallback(e, frame, overlay);
            }
            let grain = rpv_image::restore::grain::decode(&key.grain);
            if let Err(e) = unsafe {
                q.pipeline.set_grain(
                    self.quality_options.grain,
                    grain.as_ref(),
                    key.metadata.stream_grain,
                )
            } {
                return self.quality_fallback(e, frame, overlay);
            }
            if key.settings.measure_peak {
                let delta = source_ns
                    .zip(q.last_source_ns)
                    .map(|(now, last)| (i128::from(now) - i128::from(last)) as f64 / 1e9);
                let reset = reset_peak || delta.is_none_or(|dt| !(0.0..=86400.0).contains(&dt));
                if let Err(e) = unsafe {
                    q.pipeline
                        .set_timing(if reset { 0.0 } else { delta.unwrap() }, reset)
                } {
                    return self.quality_fallback(e, frame, overlay);
                }
            }
            if let Some(s) = q.slicer.as_mut() {
                if reset_peak {
                    // An open or a seek: nothing of the old position stays.
                    s.reset();
                    q.pipeline.sliced_reset();
                    q.lease = None;
                }
                let paused = self
                    .metadata
                    .get(&(self.present_id + 1))
                    .is_some_and(|m| m.3);
                let shown = s.show(key.picture, paused, now_ns, refresh_ns);
                if s.settled_late()
                    && let Some((n, e, _)) = &self.quality_neural.plans
                {
                    // Slower than the frame here: classic for the rest of this file. The next
                    // frame drawn rebuilds without the network.
                    neural::say_once(format!(
                        "network off, it could not keep up with the frames at {}x{}",
                        e[0], e[1]
                    ));
                    self.quality_neural.slow.push((*n, *e));
                    // A plan made from cached costs that cannot keep up: measure next time.
                    if let Some(path) = self.quality_neural.cost_entry.take() {
                        plan_cost::remove(&path);
                    }
                }
                if let Err(e) = q.pipeline.sliced_show(shown == Shown::Network) {
                    return self.quality_fallback(e, frame, overlay);
                }
                if shown == Shown::Network && !q.pipeline.sliced_holds(key.picture) {
                    adopt = Some(key.picture);
                }
            }
            if !same_picture {
                q.retained = match frame {
                    Frame::Gpu(f) => Some(f.clone()),
                    _ => None,
                };
            }
            if let Some(bytes) = bytes {
                self.uploaded_bytes += bytes.len() as u64;
            }
        }
        self.neural_pump();
        self.start_ahead();
        self.upload_osd(overlay)?;
        self.overlay_dirty = false;
        let f = self.frame;
        if let Some(profile) = &mut self.profile {
            profile.collect(&self.device, f)?;
        }
        let acquired = unsafe {
            self.swapchain_fn.acquire_next_image(
                self.sc.handle,
                u64::MAX,
                self.acquired[f],
                vk::Fence::null(),
            )
        };
        // The window changed under the swapchain (a fullscreen change, something over it): rebuild
        // it and draw the next frame, as the test pattern does; the fences are still signaled.
        let (index, _) = match acquired {
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                let e = self.sc.extent;
                self.recreate(e.width, e.height)?;
                return Ok(vec![]);
            }
            other => other?,
        };
        let cb = self.cmds[f];
        let image = self.sc.images[index as usize];
        unsafe {
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
            self.device.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            self.record_subtitle_uploads(cb);
            if let Some(p) = &mut self.profile {
                p.begin(&self.device, cb, f, self.present_id + 1, redraw);
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 1);
            }
            if redraw {
                let p = &mut self.quality.as_mut().unwrap().pipeline;
                if let Some(id) = adopt {
                    p.sliced_adopt(cb, id)?;
                }
                p.record_video(cb)?;
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 2);
                p.mark(&self.device, cb, f, 3);
                p.mark(&self.device, cb, f, 4);
            }
            if redraw {
                let (linear, view, _) = self.quality.as_ref().unwrap().pipeline.linear();
                self.draw_osd(cb, linear, view, overlay.is_some())?;
                self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 5);
            }
            barrier(
                &self.device,
                cb,
                image,
                (
                    vk::ImageLayout::UNDEFINED,
                    vk::PipelineStageFlags2::NONE,
                    vk::AccessFlags2::NONE,
                ),
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
            );
            let layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            let end = vk::Offset3D {
                x: self.sc.extent.width as i32,
                y: self.sc.extent.height as i32,
                z: 1,
            };
            self.device.cmd_blit_image(
                cb,
                self.quality.as_ref().unwrap().pipeline.encoded().0,
                vk::ImageLayout::GENERAL,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::ImageBlit::default()
                    .src_subresource(layers)
                    .dst_subresource(layers)
                    .src_offsets([vk::Offset3D::default(), end])
                    .dst_offsets([vk::Offset3D::default(), end])],
                vk::Filter::NEAREST,
            );
            if overlay.is_some() && self.interface_after_encode() {
                self.draw_interface(cb, image, self.sc.views[index as usize])?;
            }
            barrier(
                &self.device,
                cb,
                image,
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                (
                    vk::ImageLayout::PRESENT_SRC_KHR,
                    vk::PipelineStageFlags2::NONE,
                    vk::AccessFlags2::NONE,
                ),
            );
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 6);
            }
            self.device.end_command_buffer(cb)?;
            let mut waits = vec![
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.acquired[f])
                    .stage_mask(vk::PipelineStageFlags2::TRANSFER),
            ];
            if redraw && let Frame::Gpu(src) = frame {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(src.ready.0)
                        .value(src.ready.1)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sc.render_done[index as usize])
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            let lock = self
                .decode_context
                .as_ref()
                .map(|c| c.submit_lock.lock().unwrap_or_else(|p| p.into_inner()));
            self.device.reset_fences(&[self.fences[f]])?;
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&cbs)],
                self.fences[f],
            )?;
            drop(lock);
            // The network's slice for this refresh goes after the present, in its own submit.
            if let Err(e) = self.submit_slice() {
                // The picture is already submitted: only the network goes, for this file.
                neural::say_once(format!("network off, a slice could not be submitted: {e}"));
                if let Some((n, x, _)) = &self.quality_neural.plans {
                    self.quality_neural.slow.push((*n, *x));
                }
            }
        }
        if redraw {
            let q = self.quality.as_mut().unwrap();
            q.last_source_ns = source_ns;
            q.pipeline.neural_committed();
            q.cache.submitted(key);
        }
        self.video_pts = Some(frame.pts());
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
}
impl Quality {
    fn cache_picture(&self) -> Option<u64> {
        self.cache.picture()
    }
}

/// Builds with `build(key, network)`; a failure falls back one step at a time, never to the
/// compatibility renderer while a smaller picture works. With the network set, the network is
/// cleared and refused for this (network, extent), and the classic picture is built; then, with
/// the edge stage set, the edge stage is blocked for this geometry and forbidden.
fn build_settled<T, E>(
    key: &mut Key,
    wanted: Option<Net>,
    refused: &mut Vec<(Net, [u32; 2])>,
    edge_blocked: &mut Option<([u32; 2], [u32; 2])>,
    mut build: impl FnMut(&Key, bool) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let mut built = build(key, true);
    if built.is_err() && key.settings.neural {
        if let Some(net) = wanted {
            let [w, h] = key.settings.source.extent;
            neural::say_once(format!("network off at {w}x{h}, the picture did not fit"));
            if !refused.contains(&(net, key.settings.source.extent)) {
                refused.push((net, key.settings.source.extent));
            }
        }
        key.set_neural(false, false);
        built = build(key, false);
    }
    if built.is_err() && key.settings.edge {
        // The 2x picture did not fit the budget: keep the normal path for this geometry rather
        // than the compatibility renderer.
        *edge_blocked = Some((key.settings.source.visible, key.settings.canvas));
        key.forbid_edge();
        built = build(key, false);
    }
    built
}

// All presentation fences have completed before reaching this replacement.
fn replace_completed<T, E>(
    slot: &mut Option<T>,
    create: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<(), E> {
    drop(slot.take());
    *slot = Some(create()?);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn big_key(source: [u32; 2], canvas: [u32; 2]) -> Key {
        use rpv_core::{ColorInfo, PixelFormat, VideoFrame, VideoFrameParts};
        let f = Frame::Cpu(VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: source[0],
            height: source[1],
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![],
        }));
        image_quality::request(&f, canvas, 0).unwrap()
    }
    #[test]
    fn a_network_plan_that_does_not_fit_ends_classic_with_image_quality_on() {
        // 4K to 1440p with the 1x network: the hold buffer and the second upload do not fit
        // the 256 MiB budget; the build must end in the classic plan, not an error.
        let mut key = big_key([3840, 2160], [2560, 1440]);
        let upload = 24_883_200u64;
        assert!(key.set_neural(true, false));
        let (mut refused, mut blocked) = (vec![], None);
        let mut tries = vec![];
        let built = build_settled(
            &mut key,
            Some(Net::Restore1xAnime),
            &mut refused,
            &mut blocked,
            |k, with_net| {
                tries.push((k.settings.neural, with_net));
                Plan::new(k.settings.clone(), upload)
            },
        );
        let plan = built.expect("image-quality survives");
        assert!(!plan.settings().neural && !key.settings.neural);
        assert_eq!(tries, vec![(true, true), (false, false)]);
        assert_eq!(refused, vec![(Net::Restore1xAnime, [3840, 2160])]);
        assert_eq!(blocked, None, "the edge stage was never the problem");
        // A network that fits builds at once and refuses nothing.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, false));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore1xAnime),
            &mut refused,
            &mut blocked,
            |k, _| Plan::new(k.settings.clone(), 3_110_400),
        )
        .unwrap();
        assert!(plan.settings().neural && refused.is_empty());
    }
    #[test]
    fn resize_never_coexists_with_the_previous_full_budget_graph() {
        struct Allocation<'a>(&'a Cell<u64>);
        impl Drop for Allocation<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 256);
            }
        }
        let used = Cell::new(256);
        let mut slot = Some(Allocation(&used));
        replace_completed::<_, ()>(&mut slot, || {
            assert_eq!(
                used.get(),
                0,
                "new graph allocated while old memory still exists"
            );
            used.set(256);
            Ok(Allocation(&used))
        })
        .unwrap();
        assert_eq!(used.get(), 256);
        drop(slot);
        assert_eq!(used.get(), 0);
    }
}
