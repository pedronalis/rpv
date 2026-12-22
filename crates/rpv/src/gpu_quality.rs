//! Experimental float graph; the compatibility renderer remains the default.
use super::*;
use rpv::{
    image_quality::{self, Cache, Key},
    neural::{
        self, Choice, Content, ContentLatch, Net, NetOff, NeuralKey, Situation, StrengthLatch,
    },
    neural_slices::{self, Kept, PairedScheduler, PairedStep, Scheduler, Shown},
    plan_cost,
    playback::Frame,
};
use rpv_image_vk::{
    Result as ImageResult,
    graph::{Plan, Settings},
    production::{DeviceOwner, Input, NeuralNet, Pipeline, PreparedShaders, SourceViews},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
struct Owner {
    ctx: Arc<rpv_vkvideo::DeviceContext>,
    fma: bool,
    int8: bool,
    coop: bool,
    coop_k_tile: u32,
    coop_subgroup: bool,
    storage16: bool,
    has_memory_budget: bool,
}
// The adopted context owns the same enabled synchronization2 device and queues
// as Gpu; Quality is destroyed only after the presentation fences/device idle.
unsafe impl DeviceOwner for Owner {
    fn device(&self) -> &ash::Device {
        &self.ctx.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_memory_properties(self.ctx.pdev)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_format_properties(self.ctx.pdev, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_properties(self.ctx.pdev)
        }
        .limits
    }
    fn fma32_enabled(&self) -> bool {
        self.fma
    }
    fn int8_dot_enabled(&self) -> bool {
        self.int8
    }
    fn coop_matrix_int8_16x16x32(&self) -> bool {
        self.coop_k_tile == 32
    }
    fn coop_matrix_k_tile(&self) -> u32 {
        if self.coop { self.coop_k_tile } else { 0 }
    }
    fn coop_matrix_needs_subgroup_size_control(&self) -> bool {
        self.coop_subgroup
    }
    fn storage16_enabled(&self) -> bool {
        self.storage16
    }
    fn pipeline_creation_cache_control(&self) -> bool {
        self.ctx.pipeline_creation_cache_control
    }
    fn available_vram_bytes(&self) -> Option<u64> {
        super::output::query_vram(&self.ctx.instance, self.ctx.pdev, self.has_memory_budget).0
    }
    fn check(&self) -> ImageResult<()> {
        Ok(())
    }
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        let q = unsafe { self.ctx.device.get_device_queue(self.ctx.compute_family, 0) };
        Some(self.ctx.queue_lock(q))
    }
    fn pipeline_cache(&self) -> Option<&std::sync::RwLock<vk::PipelineCache>> {
        self.ctx.pipeline_cache.as_deref()
    }
    fn pipeline_cache_seeded(&self) -> bool {
        self.ctx
            .pipeline_cache_seeded
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    fn mark_pipeline_cache_seeded(&self) {
        self.ctx
            .pipeline_cache_seeded
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        let q = unsafe { self.ctx.device.get_device_queue(self.ctx.compute_family, 0) };
        Some((q, self.ctx.compute_family))
    }
}
/// The network side of the quality path: the models loading in the background, the one-time
/// check of the device, and the plan kept across pipeline rebuilds (its memory is the big one).
pub(super) struct NeuralState {
    models: Option<Arc<std::sync::OnceLock<neural::Models>>>,
    /// Whether the int8 path works on this device; checked the first time a network is wanted.
    device_ok: Option<bool>,
    /// Networks refused for non-room errors at a source extent, with why.
    refused: Vec<(Net, [u32; 2], NetOff)>,
    /// Networks that ran out of room at a specific `(net, source_extent, canvas)` geometry.
    /// Cleared on file change or 250 ms after a window shrink settles.
    no_room: Vec<(Net, [u32; 2], [u32; 2])>,
    /// Settle deadline after a window shrink before clearing `no_room`.
    no_room_clear_at: Option<std::time::Instant>,
    /// Networks too slow for this file's frame rate (a step above the slice, or late three frames
    /// in a row): refused until the file changes. More slices than a frame gets draws is `fit`.
    slow: Vec<(Net, [u32; 2], NetOff)>,
    /// Why the last decision runs no network (or not yet): none while one runs.
    off: Option<NetOff>,
    /// The first network the last decision wanted, given up for this file, and why (the 2x one
    /// before the 1x anime network that runs in its place).
    skipped: Option<(Net, NetOff)>,
    /// The file's compression strength as the decision sees it, latched.
    strength: StrengthLatch,
    /// The scan's verdict on the file, latched: unknown until it answers, then it stays.
    content: ContentLatch,
    pub(super) plans: Option<(Net, [u32; 2], Rc<RefCell<rpv_nn::Plan>>)>,
    /// The 1x anime shaders compiled by the plan worker.
    prepared: Option<Arc<PreparedShaders>>,
    /// Persistent `rpv-nn` shader/pipeline bank shared across plans and files on this GPU.
    pub(super) nn_bank: Option<Arc<rpv_nn::PipelineBank>>,
    /// Small MRU/LRU cache (oldest at index 0) of compiled `PreparedShaders` keyed by `Settings`.
    pub(super) shader_cache: Vec<Arc<PreparedShaders>>,
    /// The cost entry the plan above was made from, when it came from the cache: removed if the
    /// plan proves wrong for the file, so the next open measures again.
    cost_entry: Option<std::path::PathBuf>,
    /// The slices of the plan above, its step costs cut for this screen
    /// ([`neural_slices::restoration_cut_for`]); cut anew when the screen changes.
    cuts: Vec<std::ops::Range<usize>>,
    /// The step costs of the plan above, measured when it was created or read from the cache.
    costs: Vec<f64>,
    /// Draws each source frame gets on this screen, from the player loop (none until known).
    frame_draws: Option<u32>,
    /// Time between two presents on this screen, from the same inputs as the draws.
    present_ns: Option<u64>,
    /// The step costs of the restoration plans known, kept across files: whether one fits.
    fit: neural_slices::Fit,
    /// Frames whose network finished in time / frames shown classic, from pipelines already gone.
    base: (u64, u64),
    /// The frame that follows the one on screen, prepared for the first slice.
    next: Option<Next>,
    next_seen: Option<u64>,
    next_cpu_scratch: Vec<u8>,
    /// The (network, extent) the picture wants and has no plan for yet.
    want: Option<(Net, [u32; 2])>,
    /// The worker creating that plan: self-test, memory and cost of each step, off the render thread.
    job: Option<Job>,
    /// Command buffers and fences of the slices, which are submitted on their own after the
    /// refresh's presenting submit; made when the first slice is recorded.
    slices: Option<SliceSlots>,
    /// "rife2x": RIFE with its passes and scheduler, the worker building them, and what was
    /// decided for this file and frame size.
    pub(super) paired: Option<Paired>,
    paired_job: Option<PairedJob>,
    paired_size: Option<[u32; 2]>,
    paired_tried: bool,
    /// The paired plan is refused for this file and frame size: its typed reason.
    paired_refused: Option<rpv::stats::EngineReason>,
    /// The paired plan could not be built: no models directory or no RIFE manifest.
    paired_missing: Option<rpv::stats::EngineReason>,
    /// Why the mode the last `paired_mode` applied is not the setting.
    pub(super) mode_off: Option<rpv::stats::InterpOff>,
    /// This file's `rife2x off` line for a reason of the file (content, HDR, size) was printed.
    paired_said: bool,
    /// This file's `rife2x plan` line was printed.
    paired_announced: bool,
    /// This file's restoration decision as "rife2x" reads it ([`neural::rife2x_restoration`]): a
    /// network, no network once final for the file, none until then.
    restoration: Option<bool>,
    /// A frame of the open file is drawn (set by `paired_mode`, which runs only for one): the start
    /// screen's black picture does not decide for the file.
    file_drawing: bool,
    /// "rife2x" is set aside for a restoration network / was set aside once in this file
    /// ([`neural::beside_step`]): at most one off and one on per file.
    paired_aside: bool,
    paired_turned: bool,
    /// The file's background scan is over: answered, failed or never started (from the playback,
    /// each refresh). Until then an unknown content may still become anime.
    scan_over: bool,
    /// `neural_net`'s answer of this refresh, handed over by its decision.
    restoration_net: Option<Net>,
    /// The network the last decision chose for the file and the source extent, its plan ready or
    /// not: what the interpolation beside it reads ([`neural::interp_beside`]).
    decided: Option<(Net, [u32; 2])>,
    /// The interpolation mode the last `paired_mode` applied.
    interp: rpv::interp::Mode,
    /// The networks of this file the interpolation went off beside, too slow with it
    /// ([`neural::late_step`]); keyed like `slow` and as long lived.
    interp_yielded: Vec<(Net, [u32; 2])>,
    /// The clock stood still at the last refresh.
    still: bool,
    /// The clock moved again a while before this instant: the card may still be slow.
    awake_ns: u64,
    /// The last draw processed a new picture: what the GPU profile writes as `new_frame=1`.
    new_picture: bool,
    /// Coexistence with restoration was refused for the current file/size (e.g. insufficient draws
    /// or live late fallback): `Completa` falls back to `Câmera` while keeping restoration on.
    paired_co_refused: bool,
    /// Cached RIFE per-step costs read from disk for `size`, so coexistence refusal avoids VRAM alloc.
    paired_cached_costs: Option<([u32; 2], Option<Vec<f64>>)>,
    /// Last logged unified `(net, size, draws)` configuration to avoid duplicate log lines.
    unified_logged: Option<(Net, [u32; 2], Option<u32>)>,
    /// Shared RIFE runner retained across `Câmera ↔ Completa` switches at the same source size.
    pub(super) shared_rife: Option<camera_rife::SharedRife>,
    /// Unified `RIFE-Canvas` Camera-mode state machine, planar cache, and `Target::Video` slots.
    pub(super) camera_rife: camera_rife::CameraRife,
    /// Background builder for `SharedRife` in `Mode::Camera` (no `measure_steps`).
    camera_rife_job: Option<CameraRifeJob>,
    /// Set if `CameraRife` fails to build or execute; triggers classic `Motion` fallback.
    pub(super) camera_rife_failed: Option<rpv::stats::EngineReason>,
    camera_rife_size: Option<[u32; 2]>,
    /// Current user interpolation setting (used to retain `shared_rife` across `Câmera ↔ Completa`).
    interp_setting: rpv::interp::Mode,
    /// In-flight post-present `RestoreFinalize` slice committed once its fence signals.
    pending_restore_finalize: Option<(Restore, Option<i64>)>,
}
pub enum SynthDraw<'a> {
    Motion(&'a rpv::interp::CanvasSynth, &'a mut rpv_vkvideo::Motion),
    CameraRife(&'a rpv::interp::CameraRifeSynth, &'a Frame, &'a Frame),
}
/// "rife2x": RIFE alone on the file's frames, its two frame passes, its scheduler and the frames
/// it leases. Built by the plan worker; lives with the GPU state.
pub(super) struct Paired {
    scheduler: PairedScheduler,
    frames: PairFrames<rpv_vkvideo::GpuFrame>,
    /// Restoration IDs ready (`[held, ready]`) polled before picking an invented frame.
    restore_ready: Option<[Option<u64>; 2]>,
    /// The run started last: its file frame (a processor one as its device copy), the frame before
    /// it, the time its instants count from and the frame before's (none: the run does not pair).
    run: Option<(rpv_vkvideo::GpuFrame, u64, Option<i64>, Option<i64>)>,
    /// `RPV_RIFE2X_DUMP`, read when the plan is built.
    dump: Option<neural_slices::DumpCadence>,
    /// The cost of every RIFE step, measured when it was built.
    costs: Vec<f64>,
    /// The cost entry those costs came from or were stored in: removed if the plan cannot keep
    /// up, so the next file measures again.
    cost_entry: Option<std::path::PathBuf>,
    /// The `rife2x plan` line for this plan.
    plan_line: String,
    /// With the dump: the runner's source after each input pass (dropped before the runner).
    inputs: Option<DumpInputs>,
    /// "rife2x" is the effective mode: the scheduler runs and slices are submitted. Out of it the
    /// run state is reset and nothing is submitted; the plan stays for when it comes back.
    engaged: bool,
    /// Set by `Invented::pick` when an in-flight paired run is abandoned; flushed onto `shared_rife`.
    pending_abandon: bool,
}
/// `RPV_RIFE2X_DUMP`: the runner's source buffer right after each input pass (width x height float
/// quads), copied in that slice into one of two host buffers tagged with the frame's identity, so a
/// dumped pair also writes the two inputs exactly as the runner received them.
struct DumpInputs {
    device: ash::Device,
    host: Vec<(vk::Buffer, vk::DeviceMemory)>,
    ids: [Option<u64>; 2],
    next: usize,
    bytes: u64,
}
impl DumpInputs {
    fn new(device: &ash::Device, bytes: u64, kind: impl Fn(u32) -> Res<u32>) -> Res<DumpInputs> {
        let mut out = DumpInputs {
            device: device.clone(),
            host: Vec::new(),
            ids: [None; 2],
            next: 0,
            bytes,
        };
        for _ in 0..2 {
            let info = vk::BufferCreateInfo::default()
                .size(bytes)
                .usage(vk::BufferUsageFlags::TRANSFER_DST);
            let buffer = unsafe { device.create_buffer(&info, None) }?;
            let req = unsafe { device.get_buffer_memory_requirements(buffer) };
            let memory = kind(req.memory_type_bits).and_then(|kind| {
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(kind);
                Ok(unsafe { device.allocate_memory(&info, None) }?)
            });
            let memory = match memory {
                Ok(m) => m,
                Err(e) => {
                    unsafe { device.destroy_buffer(buffer, None) };
                    return Err(e);
                }
            };
            out.host.push((buffer, memory));
            unsafe { device.bind_buffer_memory(buffer, memory, 0) }?;
        }
        Ok(out)
    }
    /// Records the copy of `source` (just written by the input pass of frame `id`) into the next
    /// host buffer.
    unsafe fn record(&mut self, cb: vk::CommandBuffer, source: vk::Buffer, id: u64) {
        let k = self.next;
        self.next ^= 1;
        self.ids[k] = Some(id);
        let d = &self.device;
        let before = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
        // The next input pass rewrites the source after this read; the host reads the copy.
        let after = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::HOST_READ)];
        let region = [vk::BufferCopy::default().size(self.bytes)];
        unsafe {
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&before));
            d.cmd_copy_buffer(cb, source, self.host[k].0, &region);
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&after));
        }
    }
    /// The input of frame `id`, if it is one of the last two copied (their slices have completed).
    fn read(&self, id: u64) -> Res<Option<Vec<u8>>> {
        let Some(k) = self.ids.iter().position(|&i| i == Some(id)) else {
            return Ok(None);
        };
        let memory = self.host[k].1;
        let d = &self.device;
        let at = unsafe { d.map_memory(memory, 0, self.bytes, vk::MemoryMapFlags::empty()) }?;
        let bytes =
            unsafe { std::slice::from_raw_parts(at as *const u8, self.bytes as usize) }.to_vec();
        unsafe { d.unmap_memory(memory) };
        Ok(Some(bytes))
    }
}
impl Drop for DumpInputs {
    fn drop(&mut self) {
        for &(buffer, memory) in &self.host {
            unsafe {
                self.device.destroy_buffer(buffer, None);
                self.device.free_memory(memory, None);
            }
        }
    }
}
/// Shared RIFE runner and the measured or cached step costs.
type PairedParts = (camera_rife::SharedRife, plan_cost::PairedCosts);
struct CameraRifeJob {
    size: [u32; 2],
    done: std::sync::mpsc::Receiver<Result<camera_rife::SharedRife, String>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}
struct PairedJob {
    size: [u32; 2],
    done: std::sync::mpsc::Receiver<Result<PairedParts, String>>,
    /// Checked between the build's stages and its measured runs: quit, close and a size change
    /// do not wait for the whole build.
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}
/// The frames "rife2x" leases: the pool frame being written for an instant `(before, id,
/// eighths)` of a pair, the instants ready, and the file frame the last input pass read (held until
/// its slice completes).
struct PairFrames<T> {
    writing: Option<(u64, u64, u32, T)>,
    ready: std::collections::VecDeque<(u64, u64, u32, T)>,
    input: Option<T>,
}
impl<T> Default for PairFrames<T> {
    fn default() -> Self {
        Self {
            writing: None,
            ready: Default::default(),
            input: None,
        }
    }
}
impl<T: Clone> PairFrames<T> {
    /// Every slice submitted is complete; `ready` is what the scheduler handed out then.
    fn completed(&mut self, ready: Option<neural_slices::Ready>) {
        self.input = None;
        let Some(r) = ready else {
            return;
        };
        if let Some((b, i, e, f)) = self.writing.take()
            && (b, i, e) == (r.before, r.id, r.eighths)
        {
            self.ready.push_back((b, i, e, f));
            // The scheduler remembers eight ready instants.
            while self.ready.len() > 8 {
                self.ready.pop_front();
            }
        }
    }
    /// Releases the ready instants whose pair's first frame is neither on screen nor ahead, and
    /// returns the frame of the latest instant up to `want` of the pair beside `on_screen`
    /// ([`neural_slices::shown_pair`]).
    fn shown(
        &mut self,
        on_screen: u64,
        ahead: [Option<u64>; 3],
        ahead_kind: [Option<neural_slices::PairKind>; 3],
        want: Option<u32>,
    ) -> Option<T> {
        self.ready
            .retain(|(b, ..)| *b == on_screen || ahead.contains(&Some(*b)));
        let pair = neural_slices::shown_pair(on_screen, ahead, ahead_kind)?;
        let want = want?;
        self.ready
            .iter()
            .filter(|&&(b, i, e, _)| (b, i) == pair && e <= want)
            .max_by_key(|&&(_, _, e, _)| e)
            .map(|(.., f)| f.clone())
    }
}
impl rpv::interp::Invented for Paired {
    /// Beside a restoration network every pair gets only its middle instant: the invented picture
    /// ahead is restored as one frame.
    fn phased(&self) -> bool {
        self.restore_ready.is_none()
    }
    fn pick(
        &mut self,
        on_screen: u64,
        ahead: [Option<u64>; 3],
        ahead_kind: [Option<neural_slices::PairKind>; 3],
        want: Option<u32>,
        paused: bool,
    ) -> Option<rpv_vkvideo::GpuFrame> {
        let frame = self.frames.shown(on_screen, ahead, ahead_kind, want);
        let restored_ok = match (self.restore_ready, &frame) {
            (Some(ids), Some(f)) => ids.contains(&Some(f.identity())),
            (Some(_), None) => false,
            (None, _) => true,
        };
        let pick = self.scheduler.frame_kinds_gated(
            on_screen,
            ahead,
            ahead_kind,
            want,
            paused,
            restored_ok,
        );
        if pick.abandoned {
            self.pending_abandon = true;
            self.frames.writing = None;
            self.frames.input = None;
        }
        frame.filter(|_| pick.adopt == neural_slices::Adopt::Invented)
    }
}
/// The decode of `g` completes before a slice reads its planes.
fn decode_wait(g: &rpv_vkvideo::GpuFrame) -> vk::SemaphoreSubmitInfo<'static> {
    vk::SemaphoreSubmitInfo::default()
        .semaphore(g.ready.0)
        .value(g.ready.1)
        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
}
/// The paired plan, the way the worker makes it: RIFE from the bundle (or an existing `SharedRife`
/// reused from `Mode::Camera`), its two frame passes, and the cost of each RIFE step.
#[allow(clippy::too_many_arguments)]
fn build_paired(
    owner: Arc<dyn DeviceOwner>,
    queue: vk::Queue,
    family: u32,
    bits: u32,
    manifest: &std::path::Path,
    hash: &[u8; 32],
    size: [u32; 2],
    costs: Option<(plan_cost::Cache, plan_cost::Key)>,
    shared_bank: Option<Arc<rpv_nn::PipelineBank>>,
    existing: Option<camera_rife::SharedRife>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<PairedParts, String> {
    use std::sync::atomic::Ordering::Relaxed;
    let e = |e: rpv_nn::Error| e.to_string();
    let closing = || {
        stop.load(Relaxed)
            .then(|| "the player is closing or the size changed".to_string())
            .map_or(Ok(()), Err)
    };
    closing()?;
    let mut shared = match existing {
        Some(mut s) if s.size == size => {
            s.reset();
            s
        }
        _ => camera_rife::build_shared_rife(owner, manifest, hash, size, shared_bank, stop)?,
    };
    let steps = shared.rife.steps();
    let budget = neural_slices::slice_budget_ms(true);
    let rife = std::cell::RefCell::new(&mut shared.rife);
    let costs = plan_cost::paired_costs_banded(
        costs.as_ref(),
        steps,
        budget,
        |counts| {
            let mut r = rife.borrow_mut();
            r.split_bands(counts).map_err(e)?;
            Ok(r.steps())
        },
        || {
            closing()?;
            let mut r = rife.borrow_mut();
            r.push(true);
            for _ in 0..10 {
                closing()?;
                r.measure_steps(queue, family, bits, 1, 1).map_err(e)?;
            }
            let mut samples = Vec::with_capacity(15);
            for _ in 0..15 {
                closing()?;
                samples.push(r.measure_steps(queue, family, bits, 0, 1).map_err(e)?);
            }
            r.reset();
            let minimum = neural_slices::min_steps(&samples);
            if tracing() {
                let total = |v: &[f64]| v.iter().sum::<f64>();
                let runs: Vec<String> =
                    samples.iter().map(|s| format!("{:.2}", total(s))).collect();
                eprintln!(
                    "rpv: rife2x measure {}x{} min_ms={:.2} median_ms={:.2} runs_ms={}",
                    size[0],
                    size[1],
                    total(&minimum),
                    total(&neural_slices::median_steps(&samples)),
                    runs.join(","),
                );
            }
            Ok::<_, String>(minimum)
        },
    )?;
    let _ = rife;
    Ok((shared, costs))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SliceOwner {
    Restore,
    RestoreFinalize,
    Paired,
    CameraRife,
}
/// Rotating command buffers and fences for the slice submits.
struct SliceSlots {
    cmds: Vec<vk::CommandBuffer>,
    fences: Vec<vk::Fence>,
    next: usize,
    /// The last slice slot submitted and its owner, not yet seen complete.
    pending: Option<(usize, SliceOwner)>,
    /// Per slot: its fence is signaled or belongs to a submit that was accepted. A fence reset for a
    /// submit that then failed is never signaled: no wait may block on it.
    waitable: [bool; SLICE_SLOTS],
}
impl SliceSlots {
    /// The fences a wait may block on (see `waitable`).
    fn waitable_fences(&self) -> Vec<vk::Fence> {
        self.fences
            .iter()
            .zip(self.waitable)
            .filter_map(|(&f, ok)| ok.then_some(f))
            .collect()
    }

    fn wait_then_take(
        &mut self,
        fail_on_error: bool,
        wait: impl FnOnce(&[vk::Fence]) -> Result<(), vk::Result>,
    ) -> Result<Option<(usize, SliceOwner)>, vk::Result> {
        let fences = self.waitable_fences();
        if !fences.is_empty()
            && let Err(error) = wait(&fences)
            && fail_on_error
        {
            return Err(error);
        }
        Ok(self.pending.take())
    }
}
const SLICE_SLOTS: usize = 3;
// `FrameIn` rewrites one of its `FRAME_IN_SETS` descriptor sets per recording, in turn, so the set it
// rewrites was last used `FRAME_IN_SETS` recordings ago. It records only in a paired slice, at most once
// per slice command buffer, and `slice_begin` waits for a slot's last submit before reusing it (a fence
// also covers every earlier submit on the queue); a failed submit drops the runner. A recording that old
// is in a slice at least `FRAME_IN_SETS` slices back, complete once `SLICE_SLOTS <= FRAME_IN_SETS`: at
// most `SLICE_SLOTS - 1` recordings are pending, never a set in use.
const _: () = assert!(SLICE_SLOTS <= rpv_nn::FRAME_IN_SETS);
/// What the worker hands back.
struct Done {
    /// Set when the worker ran the device check: whether it passed.
    device_ok: Option<bool>,
    outcome: Result<(rpv_nn::Plan, Vec<f64>), String>,
    /// The cache entry the costs were taken from (none when they were measured).
    cost_entry: Option<std::path::PathBuf>,
    prepared: Option<Arc<PreparedShaders>>,
}
struct Job {
    net: Net,
    extent: [u32; 2],
    done: Option<std::sync::mpsc::Receiver<Done>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
    accept_prepared: bool,
}
/// A network plan with its slices.
type SlicedPlan = (Rc<RefCell<rpv_nn::Plan>>, Vec<std::ops::Range<usize>>);
struct Next {
    id: u64,
    /// The decoded picture behind it, with interpolation on.
    raw: Option<u64>,
    cpu: Option<Vec<u8>>,
    gpu: Option<Frame>,
    /// The picture on screen itself, held without the network's output.
    own: bool,
}
impl NeuralState {
    pub(super) fn new(key: NeuralKey) -> Self {
        Self {
            models: (key != NeuralKey::Off).then(neural::load_in_background),
            device_ok: None,
            refused: vec![],
            no_room: vec![],
            no_room_clear_at: None,
            slow: vec![],
            off: None,
            skipped: None,
            strength: StrengthLatch::default(),
            content: ContentLatch::default(),
            plans: None,
            prepared: None,
            nn_bank: None,
            shader_cache: vec![],
            cost_entry: None,
            cuts: vec![],
            costs: vec![],
            frame_draws: None,
            present_ns: None,
            fit: neural_slices::Fit::default(),
            base: (0, 0),
            next: None,
            next_seen: None,
            next_cpu_scratch: Vec::new(),
            want: None,
            job: None,
            slices: None,
            paired: None,
            paired_job: None,
            paired_size: None,
            paired_tried: false,
            paired_refused: None,
            paired_missing: None,
            mode_off: None,
            paired_said: false,
            paired_announced: false,
            restoration: None,
            file_drawing: false,
            paired_aside: false,
            paired_turned: false,
            scan_over: false,
            restoration_net: None,
            decided: None,
            interp: rpv::interp::Mode::Off,
            interp_yielded: vec![],
            still: false,
            awake_ns: 0,
            new_picture: false,
            paired_co_refused: false,
            paired_cached_costs: None,
            unified_logged: None,
            shared_rife: None,
            camera_rife: camera_rife::CameraRife::default(),
            camera_rife_job: None,
            camera_rife_failed: None,
            camera_rife_size: None,
            interp_setting: rpv::interp::Mode::Off,
            pending_restore_finalize: None,
        }
    }
    /// Frees the slice command buffers and fences; the device is idle.
    pub(super) fn destroy_slices(&mut self, device: &ash::Device, pool: vk::CommandPool) {
        self.paired = None;
        self.camera_rife.destroy(device);
        self.shared_rife = None;
        if let Some(slots) = self.slices.take() {
            unsafe {
                device.free_command_buffers(pool, &slots.cmds);
                for f in slots.fences {
                    device.destroy_fence(f, None);
                }
            }
        }
    }
    fn take_next_cpu_scratch(&mut self) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.next_cpu_scratch);
        buf.clear();
        buf
    }
    fn recycle_next_cpu_scratch(&mut self, cpu: Option<Vec<u8>>) {
        if let Some(mut buf) = cpu
            && buf.capacity() >= self.next_cpu_scratch.capacity()
        {
            buf.clear();
            self.next_cpu_scratch = buf;
        }
    }
    fn set_next(&mut self, next: Option<Next>) {
        if let Some(old) = self.next.take() {
            self.recycle_next_cpu_scratch(old.cpu);
        }
        self.next = next;
    }
    fn discard_prepared(&mut self) {
        self.prepared = None;
        if let Some(job) = &mut self.job {
            job.accept_prepared = false;
        }
    }
    pub(super) fn note_no_room(&mut self, net: Net, source: [u32; 2], canvas: [u32; 2]) {
        if !self.no_room.contains(&(net, source, canvas)) {
            self.no_room.push((net, source, canvas));
        }
    }
    pub(super) fn is_no_room(&self, net: Net, source: [u32; 2], canvas: [u32; 2]) -> bool {
        self.no_room.contains(&(net, source, canvas))
    }
    /// Schedules a 250 ms debounced clear of `no_room` whenever the window shrinks.
    pub(super) fn on_window_resize(
        &mut self,
        old: [u32; 2],
        new: [u32; 2],
        now: std::time::Instant,
    ) {
        let old_area = u64::from(old[0]) * u64::from(old[1]);
        let new_area = u64::from(new[0]) * u64::from(new[1]);
        if new_area < old_area && !self.no_room.is_empty() {
            self.no_room_clear_at = Some(now + std::time::Duration::from_millis(250));
        }
    }
    pub(super) fn poll_no_room_debounce(&mut self, now: std::time::Instant) -> bool {
        if self.no_room_clear_at.is_some_and(|at| now >= at) {
            self.no_room_clear_at = None;
            self.no_room.clear();
            return true;
        }
        false
    }
    fn cancel_plan(&mut self) {
        self.discard_prepared();
        if let Some(job) = &mut self.job {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            job.done.take();
        }
    }
    /// Waits for the worker, if any, and drops what it made; the device must still be alive.
    pub(super) fn finish(&mut self) {
        if let Some(job) = self.job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
            drop(job.done);
        }
        if let Some(job) = self.paired_job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
        }
        if let Some(job) = self.camera_rife_job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
        }
        self.prepared.take();
    }
    fn cache_prepared_shaders(&mut self, shaders: Arc<PreparedShaders>) {
        lru_insert(&mut self.shader_cache, 8, shaders, |a, b| {
            a.settings() == b.settings()
        });
    }
    fn take_cached_shaders(&mut self, settings: &Settings) -> Option<Arc<PreparedShaders>> {
        lru_touch(&mut self.shader_cache, |s| s.settings() == settings).map(Arc::clone)
    }
    fn has_cached_shaders(&self, settings: &Settings) -> bool {
        self.shader_cache.iter().any(|s| s.settings() == settings)
    }
}
fn lru_insert<T>(entries: &mut Vec<T>, cap: usize, item: T, same: impl Fn(&T, &T) -> bool) {
    entries.retain(|existing| !same(existing, &item));
    entries.push(item);
    while entries.len() > cap {
        entries.remove(0);
    }
}
fn lru_touch<T>(entries: &mut Vec<T>, matches: impl Fn(&T) -> bool) -> Option<&T> {
    let idx = entries.iter().position(matches)?;
    let hit = entries.remove(idx);
    entries.push(hit);
    entries.last()
}
/// The plan, the way a worker makes it: the device check the first time, the memory, and the
/// cost of each step. Each queue submission takes the submit lock by itself (`Owner`).
struct Request {
    ctx: Arc<rpv_vkvideo::DeviceContext>,
    bank: Arc<rpv_nn::PipelineBank>,
    net: Net,
    fma: bool,
    coop: bool,
    coop_k_tile: u32,
    coop_subgroup: bool,
    storage16: bool,
    has_memory_budget: bool,
    queue: vk::Queue,
    queue_family: u32,
    timestamp_bits: u32,
    model: neural::ValidatedNet,
    extent: [u32; 2],
    present_ns: Option<u64>,
    check_device: bool,
    /// Where the costs of a plan are kept and under which key; none: measure every time.
    costs: Option<(plan_cost::Cache, plan_cost::Key)>,
    prepare_render: Option<Settings>,
}
fn build_plan(r: Request, stop: &std::sync::atomic::AtomicBool) -> Done {
    use std::sync::atomic::Ordering::Relaxed;
    let owner: Arc<dyn DeviceOwner> = Arc::new(Owner {
        ctx: r.ctx,
        fma: r.fma,
        int8: true,
        coop: r.coop,
        coop_k_tile: r.coop_k_tile,
        coop_subgroup: r.coop_subgroup,
        storage16: r.storage16,
        has_memory_budget: r.has_memory_budget,
    });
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
                prepared: None,
            };
        }
    }
    let mut cost_entry = None;
    let outcome = (|| {
        if stop.load(Relaxed) {
            return Err("network off, the player is closing".to_string());
        }
        let [w, h] = r.extent;
        // `RPV_PROOF_NN_BUDGET_MIB`: a smaller budget, to prove what follows a plan that does not fit.
        let proof_cap = std::env::var("RPV_PROOF_NN_BUDGET_MIB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mib| mib << 20);
        let nn_budget = neural::effective_nn_budget(owner.available_vram_bytes(), 0).min(proof_cap);
        let parsed = r
            .model
            .load()
            .map_err(|e| format!("network off at {w}x{h}, {e}"))?;
        let mut plan = rpv_nn::Plan::new_with_bank_options_public(
            owner.clone(),
            &parsed,
            r.extent,
            rpv_nn::Precision::Int8,
            nn_budget,
            r.bank,
            r.net == Net::Restore1xAnime,
            true,
        )
        .map_err(|e| format!("network off at {w}x{h}, {e}"))?;
        // Free FP32 `Model::consts` from RAM as soon as weights are uploaded to GPU memory.
        drop(parsed);
        if stop.load(Relaxed) {
            return Err("network off, the player is closing".to_string());
        }
        let measure = |plan: &mut rpv_nn::Plan| {
            // An uncached pass can exceed a display refresh period; batch calibration polls `stop`
            // and yields between small runs while keeping the per-step median.
            plan.measure_step_batches(r.queue, r.queue_family, r.timestamp_bits, 20, 15, 2, || {
                stop.load(Relaxed)
            })
            .map_err(|e| format!("network off, steps not measured: {e}"))
        };
        let store = |counts: &[u32], costs: &[f64]| {
            if !stop.load(Relaxed)
                && let Some((cache, key)) = &r.costs
                && plan_cost::worth_storing(
                    costs,
                    neural_slices::step_ceiling_ms(r.net, r.present_ns),
                )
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
        // The decision reads stored costs with the model's steps before any plan exists.
        debug_assert_eq!(plan.steps(), r.model.steps());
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
    let prepared = r.prepare_render.and_then(|settings| {
        if outcome.is_err() || stop.load(Relaxed) {
            return None;
        }
        PreparedShaders::new(owner, &settings).ok().map(Arc::new)
    });
    Done {
        device_ok,
        outcome,
        cost_entry,
        prepared,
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
    fn output_pair(&self) -> Option<[(vk::Buffer, u64); 2]> {
        self.0.borrow().output_pair()
    }
    fn output_slot(&self) -> usize {
        self.0.borrow().output_slot()
    }
    fn set_output_slot(&mut self, slot: usize) {
        self.0.borrow_mut().set_output_slot(slot);
    }
    fn preserves_input(&self) -> bool {
        self.0.borrow().preserves_input()
    }
    fn enable_dup_gate(&mut self, flag_buf: vk::Buffer, flag_word: u32) -> ImageResult<()> {
        NeuralNet::enable_dup_gate(&mut *self.0.borrow_mut(), flag_buf, flag_word)
    }
    fn output_size(&self) -> [u32; 3] {
        self.0.borrow().output_size()
    }
    fn luma_only(&self) -> bool {
        self.0.borrow().luma_only()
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
    unsafe fn record_if_nonzero(
        &mut self,
        cb: vk::CommandBuffer,
        steps: std::ops::Range<usize>,
    ) -> ImageResult<bool> {
        unsafe { NeuralNet::record_if_nonzero(&mut *self.0.borrow_mut(), cb, steps) }
    }
}
struct SavedCanvas {
    device: ash::Device,
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
    extent: [u32; 2],
    format: vk::Format,
    initialized: bool,
}
impl Drop for SavedCanvas {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}
/// Says once when the camera lock asks to move the picture on an axis the scaler does not
/// resample (shown at its own size there): that axis stays as drawn.
fn lock_moved(shift: [f32; 2], moved: bool) {
    static SAID: std::sync::Once = std::sync::Once::new();
    if shift != [0.0; 2] {
        rpv::motion_path::set_scaler_moves(moved);
    }
    if !moved {
        SAID.call_once(|| eprintln!("rpv: camera lock: an axis at its own size stays as drawn"));
    }
}
#[derive(Default)]
struct SavedSlot {
    canvas: Option<SavedCanvas>,
    key: Option<Key>,
    kept: Kept,
    grain_opt: bool,
}
impl SavedSlot {
    fn invalidate(&mut self) {
        self.key = None;
        self.grain_opt = false;
    }
    fn kept(&self) -> Option<Kept> {
        self.key.as_ref().map(|_| self.kept)
    }
    /// Restored with the same choices, whatever the picture.
    fn matches(&self, candidate: &Key, grain_opt: bool) -> bool {
        self.key.as_ref().is_some_and(|saved| {
            saved.grain_model == candidate.grain_model
                && saved.grain_floor == candidate.grain_floor
                && saved.upscaled_master == candidate.upscaled_master
        }) && self.matches_but_scans(candidate, grain_opt)
    }
    /// Restored with the same choices, whatever the background scans told of the file.
    fn matches_but_scans(&self, candidate: &Key, grain_opt: bool) -> bool {
        let Some(saved) = &self.key else {
            return false;
        };
        self.grain_opt == grain_opt
            && saved.settings == candidate.settings
            && saved.metadata == candidate.metadata
            && saved.edge_upscale == candidate.edge_upscale
            && saved.shift == candidate.shift
    }
}
/// A picture the command buffer of this refresh restores into `slot`.
struct Restore {
    slot: usize,
    key: Key,
    /// The decoded picture behind `key.picture`.
    raw: u64,
    adopt: Option<u64>,
    wait: Option<rpv_vkvideo::GpuFrame>,
}
pub(super) struct Quality {
    synth_hold: [Option<rpv_vkvideo::CanvasHold>; FRAMES_IN_FLIGHT],
    in_flight_gpu: [Vec<rpv_vkvideo::GpuFrame>; FRAMES_IN_FLIGHT],
    saved: [SavedSlot; 3],
    saved_tick: u64,
    saved_disabled: bool,
    saved_overlay: Option<u64>,
    encoded_id: Option<u64>,
    last_synth_id: Option<u64>,
    pub(super) pipeline: Pipeline,
    /// Present with a network: what to record per refresh and what a shown frame gets.
    slicer: Option<Scheduler>,
    /// The plan the slicer cuts: only that plan's new cut reaches it.
    sliced: Option<Rc<RefCell<rpv_nn::Plan>>>,
    /// The next frame's GPU planes, kept until the first slice that reads them has completed.
    lease: Option<Frame>,
    lease_armed: bool,
    /// The picture of the last run begun with interpolation on, and the decoded one behind it.
    begun: Option<(rpv_vkvideo::GpuFrame, u64)>,
    cache: Cache,
    retained: Option<rpv_vkvideo::GpuFrame>,
    last_source_ns: Option<i64>,
    dual_slot_frame: Option<usize>,
}
impl Quality {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ctx: Arc<rpv_vkvideo::DeviceContext>,
        key: &Key,
        upload: u64,
        fma_enabled: bool,
        int8_enabled: bool,
        coop_enabled: bool,
        coop_k_tile: u32,
        coop_subgroup: bool,
        storage16: bool,
        has_memory_budget: bool,
        net: Option<(Net, SlicedPlan)>,
        prepared: Option<Arc<PreparedShaders>>,
    ) -> ImageResult<Self> {
        let mut pipeline = {
            rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameQualityCompile);
            Pipeline::with_prepared_shaders(
                Arc::new(Owner {
                    ctx,
                    fma: fma_enabled,
                    int8: int8_enabled,
                    coop: coop_enabled,
                    coop_k_tile,
                    coop_subgroup,
                    storage16,
                    has_memory_budget,
                }),
                Plan::new(key.settings.clone(), upload)?,
                upload,
                prepared,
            )?
        };
        let (mut slicer, mut sliced) = (None, None);
        if let Some((kind, (net, cuts))) = net.filter(|_| key.settings.neural) {
            sliced = Some(net.clone());
            pipeline.attach_neural(Box::new(SharedPlan(net)))?;
            if kind == Net::Restore1xAnime {
                pipeline.preserve_anime_source_detail();
            }
            pipeline.enable_slicing()?;
            slicer = Some(Scheduler::new(cuts));
        }
        Ok(Self {
            synth_hold: std::array::from_fn(|_| None),
            in_flight_gpu: std::array::from_fn(|_| Vec::new()),
            saved: Default::default(),
            saved_tick: 0,
            saved_disabled: false,
            saved_overlay: None,
            encoded_id: None,
            last_synth_id: None,
            pipeline,
            slicer,
            sliced,
            lease: None,
            lease_armed: false,
            begun: None,
            cache: Cache::default(),
            retained: None,
            last_source_ns: None,
            dual_slot_frame: None,
        })
    }
    fn kept(&self) -> [Option<Kept>; 2] {
        [self.saved[0].kept(), self.saved[1].kept()]
    }
    fn saved_ids_all(&self) -> [Option<u64>; 3] {
        [
            self.saved[0].kept().map(|k| k.raw),
            self.saved[1].kept().map(|k| k.raw),
            self.saved[2].kept().map(|k| k.raw),
        ]
    }
    fn pick_saved_slot(&self, raw: u64, exclude: &[usize], allow_third: bool) -> usize {
        pick_saved_slot_for(
            [
                self.saved[0].kept(),
                self.saved[1].kept(),
                self.saved[2].kept(),
            ],
            raw,
            exclude,
            allow_third,
        )
    }
    /// The slot of the picture whose names are `raw` and `copy`, restored with the choices of `key`.
    /// When a scan of the file ends meanwhile, the network's picture stays: its output is gone, and
    /// drawing it again would take the network away.
    fn find_saved(&self, key: &Key, raw: u64, copy: u64, grain_opt: bool) -> Option<usize> {
        let finished = neural_slices::finished(self.slicer.as_ref(), raw, copy);
        let serves = |s: &SavedSlot| {
            !self.saved_disabled && s.canvas.is_some() && s.kept.serves(raw, finished)
        };
        self.saved
            .iter()
            .position(|s| serves(s) && s.matches(key, grain_opt))
            .or_else(|| {
                self.saved.iter().position(|s| {
                    serves(s) && s.kept.network && !finished && s.matches_but_scans(key, grain_opt)
                })
            })
    }
    /// Forgets the pictures kept ahead of their turn: a seek, or a picture restored at its turn
    /// without them (they were skipped).
    fn drop_unshown(&mut self) {
        for s in &mut self.saved {
            if s.kept().is_some_and(|k| k.shown.is_none()) {
                s.invalidate();
            }
        }
    }
    /// The picture of `slot` is on screen at this refresh.
    fn show_saved(&mut self, slot: usize) {
        self.saved_tick += 1;
        self.saved[slot].kept.shown = Some(self.saved_tick);
    }
    /// `slot` holds `raw`, drawn as `key` by the command buffer just submitted.
    fn keep(&mut self, slot: usize, key: &Key, raw: u64, grain_opt: bool) {
        let network = self.pipeline.sliced_holds(key.picture);
        let s = &mut self.saved[slot];
        if let Some(c) = &mut s.canvas {
            c.initialized = true;
        }
        s.key = Some(key.clone());
        s.grain_opt = grain_opt;
        s.kept = Kept {
            raw,
            shown: None,
            network,
        };
        // Its planes are free: it is drawn from the slot from now on.
        self.begun.take_if(|(_, begun)| *begun == raw);
    }
}
impl Gpu {
    /// Complete motion is refused for the open file: its restoration decision is a network that
    /// cannot share the screen budget with "rife2x" (`Completa` struck through). Not yet decided: no.
    pub fn full_motion_refused(&self) -> bool {
        self.rife2x_beside_ro() == neural::Beside::Off
    }
    /// True only when `n.plans` belongs to the exact `(Net, extent)` currently decided for the file.
    fn plan_matches_decided(n: &NeuralState) -> bool {
        plan_entry_matches_decided(
            n.plans.as_ref().map(|(net, ext, _)| (*net, *ext)),
            n.decided,
        )
    }
    /// The network whose plan the unified cut shares the screen with: only a plan that matches the
    /// current decision, else the network decided for the file (its plan not built yet).
    fn co_net(n: &NeuralState) -> Option<Net> {
        if Self::plan_matches_decided(n) {
            n.plans.as_ref().map(|(net, ..)| *net)
        } else {
            n.decided.map(|(net, _)| net)
        }
    }
    /// The unified cut of restoration and "rife2x" (`rife`: RIFE's step costs), every caller's:
    /// none beside a network "rife2x" never shares the screen with ([`neural::rife2x_shares_with`]).
    fn co_cut(
        n: &NeuralState,
        rife: &[f64],
        draws: Option<u32>,
        interval_ns: Option<u64>,
    ) -> Option<neural_slices::UnifiedCut> {
        if !Self::co_net(n).is_none_or(neural::rife2x_shares_with) {
            return None;
        }
        neural_slices::unified_cut(&n.costs, rife, draws, interval_ns)
    }
    fn co_fits_from_state(n: &NeuralState) -> Option<bool> {
        if n.paired_co_refused || !Self::co_net(n).is_none_or(neural::rife2x_shares_with) {
            return Some(false);
        }
        if !Self::plan_matches_decided(n) {
            return None;
        }
        let (draws, interval) = (n.frame_draws?, n.present_ns?);
        if let Some(p) = &n.paired {
            return Some(Self::co_cut(n, &p.costs, Some(draws), Some(interval)).is_some());
        }
        let room = neural_slices::unified_restore_room(&n.costs, Some(draws), Some(interval))?;
        if !room {
            return Some(false);
        }
        if let Some(sz) = n.paired_size
            && let Some((cached_sz, Some(cached))) = &n.paired_cached_costs
            && *cached_sz == sz
            && Self::co_cut(n, cached, Some(draws), Some(interval)).is_none()
        {
            return Some(false);
        }
        Some(true)
    }
    fn rife2x_beside_ro(&self) -> neural::Beside {
        let n = &self.quality_neural;
        if !neural::unified_co_enabled() {
            return neural::rife2x_beside(n.restoration);
        }
        neural::rife2x_beside_unified(n.restoration, Self::co_fits_from_state(n))
    }
    fn rife2x_beside(&mut self, size: Option<[u32; 2]>) -> neural::Beside {
        if !neural::unified_co_enabled() || self.quality_neural.restoration != Some(true) {
            return neural::rife2x_beside(self.quality_neural.restoration);
        }
        if let Some(sz) = size
            && self
                .quality_neural
                .paired_cached_costs
                .as_ref()
                .is_none_or(|(s, _)| *s != sz)
        {
            let cached = self
                .cost_key(neural::rife2x_hash(), sz, true, [0; 32])
                .and_then(|(c, k)| c.load(&k))
                .map(|e| e.costs);
            self.quality_neural.paired_cached_costs = Some((sz, cached));
        }
        self.rife2x_beside_ro()
    }
    /// Recomputes restoration and paired slice budgets/cuts after unified engagement changes or
    /// frame draws change, falling back cleanly if they no longer fit together.
    fn sync_unified_cuts(&mut self) {
        let plan_current = Self::plan_matches_decided(&self.quality_neural);
        let can_co = neural::unified_co_enabled()
            && self.paired_engaged()
            && plan_current
            && self.quality_neural.paired.is_some();
        if can_co {
            let cut = {
                let n = &self.quality_neural;
                let p = n.paired.as_ref().unwrap();
                Self::co_cut(n, &p.costs, n.frame_draws, n.present_ns)
            };
            if let Some(cut) = cut {
                let n = &mut self.quality_neural;
                let (net, extent, plan) = n.plans.as_ref().unwrap();
                let (net, extent, plan) = (*net, *extent, plan.clone());
                if let Some(q) = self.pending_2x.as_mut().or(self.quality.as_mut())
                    && q.sliced.as_ref().is_some_and(|p| Rc::ptr_eq(p, &plan))
                    && let Some(s) = q.slicer.as_mut()
                    && n.cuts != cut.restore_cuts
                {
                    s.recut(cut.restore_cuts.clone());
                }
                n.cuts = cut.restore_cuts.clone();
                if let Some(p) = n.paired.as_mut() {
                    p.scheduler
                        .set_budget(cut.rife_budget_ms, cut.rife_budget_ms);
                    let log_key = (net, extent, n.frame_draws);
                    if n.unified_logged != Some(log_key) {
                        eprintln!(
                            "rpv: unified plan {net:?}+rife2x {}x{} draws={:?} restore_slices={} ({:.2} ms) rife_slices={} ({:.2} ms) total_ms={:.2}+{:.2}",
                            extent[0],
                            extent[1],
                            n.frame_draws,
                            n.cuts.len(),
                            cut.restore_budget_ms,
                            cut.rife_slices,
                            cut.rife_budget_ms,
                            n.costs.iter().sum::<f64>(),
                            p.costs.iter().sum::<f64>(),
                        );
                        n.unified_logged = Some(log_key);
                    }
                }
                return;
            }
            self.paired_event(neural_slices::PairedEvent::Mode { rife2x: false });
        }
        if !Self::plan_matches_decided(&self.quality_neural) {
            return;
        }
        let Some((net, extent, plan)) = &self.quality_neural.plans else {
            return;
        };
        let (net, extent, plan) = (*net, *extent, plan.clone());
        let (budget, cuts, old_cuts_len) = {
            let n = &self.quality_neural;
            let Some((budget, cuts)) =
                neural_slices::restoration_cut_for(net, &n.costs, n.frame_draws, n.present_ns)
            else {
                return;
            };
            if cuts == n.cuts {
                return;
            }
            (budget, cuts, n.cuts.len())
        };
        eprintln!(
            "rpv: neural plan {net:?} {}x{} cut anew slices={} budget_ms={budget:.2} (was {}), no rebuild",
            extent[0],
            extent[1],
            cuts.len(),
            old_cuts_len
        );
        if let Some(q) = self.restore_quality_mut()
            && q.sliced.as_ref().is_some_and(|p| Rc::ptr_eq(p, &plan))
            && let Some(s) = q.slicer.as_mut()
        {
            s.recut(cuts.clone());
        }
        self.quality_neural.cuts = cuts;
    }
    /// Takes the worker's result, if it has finished: the plan is kept (the picture switches to it
    /// at the next frame it draws) or the network is refused for that size, said once.
    fn neural_poll(&mut self) {
        let Some(job) = self.quality_neural.job.as_ref() else {
            return;
        };
        let Some(done) = job.done.as_ref() else {
            if job.thread.is_finished() {
                let _ = self.quality_neural.job.take().unwrap().thread.join();
            }
            return;
        };
        let got = match done.try_recv() {
            Ok(d) => Some(d),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        let job = self.quality_neural.job.take().unwrap();
        let _ = job.thread.join();
        let refuse = |me: &mut Self, message: String| {
            let why = NetOff::Failed(rpv::stats::EngineReason::classify(&message));
            neural::say_once(message);
            me.quality_neural.refused.push((job.net, job.extent, why));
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
                let budget =
                    neural_slices::step_ceiling_ms(job.net, self.quality_neural.present_ns);
                if let Some(big) = costs.iter().find(|c| **c > budget) {
                    neural::say_once(format!(
                        "network off, a step of {big:.2} ms is above the {budget} ms slice"
                    ));
                    let why = NetOff::StepAboveSlice(*big, budget);
                    self.quality_neural.slow.push((job.net, job.extent, why));
                    // Costs that came from the cache and made the plan unusable: measure next time.
                    if let Some(path) = &done.cost_entry {
                        plan_cost::remove(path);
                    }
                    return;
                }
                // The cut for this screen; none fits: the 2 ms cut, and the next decision skips
                // the plan for the candidate that fits.
                let n = &self.quality_neural;
                let (budget, cuts) = neural_slices::restoration_cut_for(
                    job.net,
                    &costs,
                    n.frame_draws,
                    n.present_ns,
                )
                .unwrap_or_else(|| (budget, neural_slices::slices(&costs, budget)));
                eprintln!(
                    "rpv: neural plan {:?} {}x{} steps={} slices={} cached={} budget_ms={:.2} total_ms={:.2} step_ms={:.2?}",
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
                let prepared = done.prepared.filter(|_| job.accept_prepared);
                if let Some(ref shaders) = prepared {
                    self.quality_neural
                        .cache_prepared_shaders(Arc::clone(shaders));
                }
                self.quality_neural.prepared = prepared;
                let n = &mut self.quality_neural;
                n.fit.learn(job.net, job.extent, Some(costs.clone()));
                n.cuts = cuts;
                n.costs = costs;
                self.quality_neural.cost_entry = done.cost_entry;
            }
            Err(message) => refuse(self, message),
        }
    }
    /// Starts the worker for the plan the picture wants, once the pipeline that may hold the
    /// previous plan is gone (its memory goes first). Nothing here waits.
    fn neural_pump(&mut self, key: &Key) {
        // One worker measures on the queue at a time: this one waits for the paired build.
        if self.quality_neural.job.is_some() || self.quality_neural.paired_job.is_some() {
            return;
        }
        let Some((net, extent)) = self.quality_neural.want.take() else {
            return;
        };
        // Quality beats interpolation: free RIFE VRAM first if free device memory is tight.
        if self.quality_neural.paired.is_some()
            && !neural::vram_has_room(self.available_vram_bytes(), 0, 256 << 20)
        {
            self.paired_drop();
        }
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
        let bank = match self.ensure_nn_bank() {
            Ok(b) => b,
            Err(message) => {
                let why = NetOff::Failed(rpv::stats::EngineReason::classify(&message));
                neural::say_once(message);
                self.quality_neural.refused.push((net, extent, why));
                return;
            }
        };
        self.quality_neural.plans = None;
        self.quality_neural.prepared = None;
        let timestamp_bits = self.timestamp_bits();
        let costs = self.cost_key(neural::net_hash(net), extent, false, model.plan_layout());
        let prepare_render = {
            let mut k = key.clone();
            k.set_neural(true, net.is_2x())
                .then_some(k.settings)
                .filter(|cand| !self.quality_neural.has_cached_shaders(cand))
        };
        let request = Request {
            ctx,
            bank,
            net,
            fma: self.quality_fma,
            coop: self.quality_coop,
            coop_k_tile: self.quality_coop_k_tile,
            coop_subgroup: self.quality_coop_subgroup,
            storage16: self.quality_storage16,
            has_memory_budget: self.has_memory_budget,
            queue: self.queue,
            queue_family: self.queue_family,
            timestamp_bits,
            model,
            extent,
            present_ns: self.quality_neural.present_ns,
            check_device: self.quality_neural.device_ok.is_none(),
            costs,
            prepare_render,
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
                    extent,
                    done: Some(done),
                    stop,
                    thread,
                    accept_prepared: true,
                });
            }
            Err(e) => {
                let message = format!("network off, no thread for the plan: {e}");
                let why = NetOff::Failed(rpv::stats::EngineReason::classify(&message));
                neural::say_once(message);
                self.quality_neural.refused.push((net, extent, why));
            }
        }
    }
    fn timestamp_bits(&self) -> u32 {
        unsafe {
            self.instance
                .get_physical_device_queue_family_properties(self.pdev)
        }
        .get(self.queue_family as usize)
        .map_or(0, |f| f.timestamp_valid_bits)
    }
    /// The plan-cost cache and the key of `model` at `extent` on this card; `paired`: the "rife2x"
    /// plan's entry (another file than any restoration plan's).
    fn cost_key(
        &self,
        model: Option<[u8; 32]>,
        extent: [u32; 2],
        paired: bool,
        plan_layout: [u8; 32],
    ) -> Option<(plan_cost::Cache, plan_cost::Key)> {
        let properties = unsafe { self.instance.get_physical_device_properties(self.pdev) };
        plan_cost::cache_dir().zip(model).map(|(dir, model)| {
            let cache = plan_cost::Cache::new(dir);
            static PRUNED: std::sync::Once = std::sync::Once::new();
            PRUNED.call_once(|| {
                let _ = cache.prune_stale();
            });
            (
                cache,
                plan_cost::Key {
                    model,
                    extent,
                    precision: rpv_nn::Precision::Int8,
                    device: properties
                        .device_name_as_c_str()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    driver: properties.driver_version,
                    shaders: rpv_nn::shaders_digest(
                        self.quality_coop && !rpv_nn::coop_disabled(),
                        rpv_nn::generic_forced(),
                        paired,
                    ),
                    plan_layout,
                    paired,
                },
            )
        })
    }
    /// The network this picture gets, if any: `neural::decide`, then what the device allows. While
    /// the plan is being made (or the device checked) on the worker, the answer is `None`: the
    /// classic picture is shown, and the answer changes when the plan is ready.
    fn neural_net(&mut self, key: &Key, loss: f64) -> Option<Net> {
        let runs = self.neural_net_decided(key, loss);
        // Reads the latch as the decision left it (an unknown verdict never latches).
        let latched = self.quality_neural.content.update(Content::Unknown);
        // The restoration files present: none without a loader; a loader still loading leaves
        // `runs` none, so its answer is not read.
        let models = self
            .quality_neural
            .models
            .as_ref()
            .and_then(|l| l.get())
            .map(neural::Models::available)
            .unwrap_or_default();
        self.quality_neural.restoration = neural::rife2x_restoration(
            runs,
            self.quality_options.neural,
            latched,
            self.quality_neural.scan_over,
            self.quality_neural.file_drawing,
            models,
        );
        self.quality_neural.restoration_net.take()
    }
    /// [`Self::neural_net`]'s decision: whether a restoration network is decided for the file (none
    /// while the models load), the network in `restoration_net` when its plan is ready.
    fn neural_net_decided(&mut self, key: &Key, loss: f64) -> Option<bool> {
        self.quality_neural
            .poll_no_room_debounce(std::time::Instant::now());
        let plan_matches_prev = Self::plan_matches_decided(&self.quality_neural);
        self.quality_neural.restoration_net = None;
        self.quality_neural.decided = None;
        self.quality_neural.skipped = None;
        if self.quality_options.neural == NeuralKey::Off {
            self.quality_neural.off = Some(NetOff::Setting);
            return Some(false);
        }
        self.quality_neural.want = None;
        self.neural_poll();
        // No loader: no network for this file; a loader still loading: not decided yet.
        let Some(loader) = self.quality_neural.models.as_ref() else {
            self.quality_neural.off = Some(NetOff::NoModels);
            return Some(false);
        };
        let Some(loaded) = loader.get() else {
            self.quality_neural.off = Some(NetOff::Loading);
            return None;
        };
        let models = loaded.available();
        let s = key.settings.source;
        let memory_ok = (plan_matches_prev
            && self
                .quality_neural
                .plans
                .as_ref()
                .is_some_and(|(_, e, _)| *e == s.extent))
            || neural::vram_has_room(
                self.available_vram_bytes(),
                0,
                neural::MIN_NEURAL_PLAN_BYTES,
            );
        let situation = Situation {
            key: self.quality_options.neural,
            detected: self.quality_neural.content.update(self.quality_content),
            source: s.visible,
            output: key.settings.output,
            hdr: matches!(key.settings.color.transfer, 16 | 18),
            strength: self.quality_neural.strength.update(loss),
            models,
            memory_ok,
        };
        let choice = neural::decide(&situation);
        // The larger 2x network where it serves, the 2x network, then the 1x anime network
        // (contract: 1x for anime always): each refused one gives way to the next.
        let mut candidates = match choice {
            Choice::Restore1x(Content::Anime) => vec![Net::Restore1xAnime],
            Choice::Restore1x(Content::Film) => vec![Net::Restore1xFilm],
            Choice::Upscale2x => neural::upscale_candidates(situation.source[1], models),
            _ => {
                self.quality_neural.off = neural::decide_off(&situation);
                return Some(false);
            }
        };
        // A candidate with no cut that fits the draws a frame gets, at any budget under the
        // ceiling ([`neural_slices::restoration_cut_for`]), would show some frames classic: skipped
        // while that holds, and the next candidate is tried. Derived at every decision from
        // stable inputs, never latched, so a refresh, monitor or pacing change reaches it both
        // ways. Costs unknown yet are read from stored costs first, so a plan that does not fit
        // is never built; stored costs stay: the fit belongs to the screen, not the card.
        // The "rife2x" plan is deliberately not covered: it sizes its own budget for four slice
        // refreshes and has its own late fallback, outside this stage's approved scope.
        let mut unfit = vec![];
        for &net in &candidates {
            let info = loader
                .get()
                .and_then(|m| m.get(net))
                .map(|m| (m.steps(), m.plan_layout()));
            if !self.quality_neural.fit.looked(net, s.extent)
                && let Some((steps, plan_layout)) = info
            {
                let stored = self
                    .cost_key(neural::net_hash(net), s.extent, false, plan_layout)
                    .and_then(|(cache, key)| cache.load(&key));
                // The check `build_plan` makes before it uses an entry.
                let costs = match plan_cost::source(stored, steps) {
                    plan_cost::Source::Cached(entry) => Some(entry.costs),
                    plan_cost::Source::Measure => None,
                };
                self.quality_neural.fit.learn(net, s.extent, costs);
            }
            let (draws, at) = (
                self.quality_neural.frame_draws,
                self.quality_neural.present_ns,
            );
            let (skip, say) = self.quality_neural.fit.blocked(net, s.extent, draws, at);
            if let Some(line) = say {
                eprintln!("rpv: image-neural: {line}");
            }
            if skip {
                unfit.push(net);
            }
        }
        let canvas = key.settings.canvas;
        let blocked = |me: &Self, net: Net| {
            // The 2x picture did not fit before for this geometry: this file takes the classic path.
            (net.is_2x() && me.quality_edge_blocked == Some((s.visible, canvas)))
                || me.quality_neural.is_no_room(net, s.extent, canvas)
                || me
                    .quality_neural
                    .refused
                    .iter()
                    .any(|r| (r.0, r.1) == (net, s.extent))
                || me
                    .quality_neural
                    .slow
                    .iter()
                    .any(|r| (r.0, r.1) == (net, s.extent))
                || unfit.contains(&net)
        };
        // Why a blocked candidate is: its refusal, else no room for this geometry, else no cut fits.
        let why = |me: &Self, net: Net| {
            let n = &me.quality_neural;
            if n.is_no_room(net, s.extent, canvas) {
                return NetOff::NoRoom;
            }
            match n
                .refused
                .iter()
                .chain(&n.slow)
                .find(|r| (r.0, r.1) == (net, s.extent))
            {
                Some(r) => r.2.clone(),
                None if unfit.contains(&net) => NetOff::TooFewDraws,
                None => NetOff::NoRoom,
            }
        };
        // The first choice given up for the file, kept beside the network that runs in its place.
        // The larger 2x network is a try in front of the 2x one: passing it over is no skip to
        // report (the picture is the 2x one either way), so the report reads as without it.
        let reported: Vec<Net> = candidates
            .iter()
            .copied()
            .filter(|n| *n != Net::Restore2xAnimeSd)
            .collect();
        let reported = if reported.is_empty() {
            &candidates[..]
        } else {
            &reported[..]
        };
        let (first, last) = (reported[0], reported[reported.len() - 1]);
        let first_off = blocked(self, first).then(|| why(self, first));
        let last_off = blocked(self, last).then(|| why(self, last));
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
        // One candidate, refused: its reason is `off`, not a skip.
        if first != last || !candidates.is_empty() {
            self.quality_neural.skipped = first_off.map(|w| (first, w));
        }
        let Some(&net) = candidates.first() else {
            self.quality_neural.off = last_off;
            return Some(false);
        };
        if self.quality_neural.device_ok.is_none()
            && (self.decode_context.is_none() || !self.quality_int8)
        {
            neural::say_once("network off, the device has no int8 dot product".into());
            self.quality_neural.device_ok = Some(false);
        }
        if self.quality_neural.device_ok == Some(false) {
            // No int8 path at all, or the worker's self-test of it failed.
            self.quality_neural.off =
                Some(if self.decode_context.is_none() || !self.quality_int8 {
                    NetOff::NoInt8
                } else {
                    NetOff::Failed(rpv::stats::EngineReason::SelfTestFailed)
                });
            return Some(false);
        }
        if let Some((n, e, _)) = &self.quality_neural.plans
            && (*n, *e) == (net, s.extent)
        {
            self.quality_neural.restoration_net = Some(net);
            self.quality_neural.decided = Some((net, s.extent));
            self.quality_neural.off = None;
            return Some(true);
        }
        self.quality_neural.off = Some(NetOff::Preparing);
        self.quality_neural.want = Some((net, s.extent));
        self.quality_neural.decided = Some((net, s.extent));
        Some(true)
    }
    /// The plan of `net` at the source extent, when the worker has made it.
    fn neural_plan(&self, net: Net, extent: [u32; 2]) -> Option<SlicedPlan> {
        let (n, e, plan) = self.quality_neural.plans.as_ref()?;
        ((*n, *e) == (net, extent)).then(|| (plan.clone(), self.quality_neural.cuts.clone()))
    }
    /// A file was closed: what was refused for being too slow for it is tried again.
    pub fn neural_new_file(&mut self) {
        if self.pending_2x.is_some() {
            self.wait_slices();
            self.pending_2x.take();
        }
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.discard_prepared();
        self.quality_neural.no_room.clear();
        self.quality_neural.no_room_clear_at = None;
        self.quality_neural.slow.clear();
        self.quality_neural.interp_yielded.clear();
        self.quality_neural.strength.reset();
        self.quality_neural.content.reset();
        self.quality_neural.paired_tried = false;
        self.quality_neural.paired_refused = None;
        self.quality_neural.paired_missing = None;
        self.quality_neural.paired_said = false;
        self.quality_neural.paired_announced = false;
        self.quality_neural.restoration = None;
        self.quality_neural.file_drawing = false;
        self.quality_neural.paired_aside = false;
        self.quality_neural.paired_turned = false;
        self.quality_neural.paired_co_refused = false;
        self.quality_neural.paired_cached_costs = None;
        self.quality_neural.unified_logged = None;
        self.quality_neural.scan_over = false;
        self.quality_neural.decided = None;
        self.quality_rotated = false;
        // A plan of the next file's size is kept; the old file's run state is not.
        self.paired_event(neural_slices::PairedEvent::Seek);
        self.camera_rife_reset();
    }
    /// The picture is still being put together: the image graph not built yet, the network still
    /// read or planned, or the content not known before the file's scan ends. A load measured
    /// now is not the load of the choice on.
    pub fn image_settling(&self) -> bool {
        if !self.quality_enabled || self.quality_rotated {
            return false;
        }
        let n = &self.quality_neural;
        let running = self.quality.as_ref().is_some_and(|q| q.slicer.is_some());
        match &n.off {
            _ if self.quality.is_none() => true,
            None => !running,
            Some(NetOff::Loading | NetOff::Preparing) => true,
            Some(NetOff::Unknown) => !n.scan_over,
            Some(_) => false,
        }
    }
    /// The GPU side of the stats overlay: why the image graph is off, the active picture mode,
    /// the restoration network and why none runs, and the missed refreshes.
    pub fn fill_stats(&self, s: &mut rpv::stats::Stats) {
        let n = &self.quality_neural;
        s.quality_off = self.quality_off.clone();
        s.image_mode =
            rpv::stats::ImageMode::from_options(self.quality_requested, &self.quality_options);
        s.image_rotated = self.quality_enabled && self.quality_rotated;
        s.image_active = self.quality_enabled && !self.quality_rotated && self.quality.is_some();
        s.image_restore_active = s.image_active
            && self
                .quality
                .as_ref()
                .is_some_and(|q| q.pipeline.restored_buffer().is_some());
        s.missed = self.missed.count();
        if !self.quality_enabled || self.quality_rotated {
            // `quality_off` (or rotation bypass) says it for both.
            (s.net, s.net_off, s.net_skipped, s.net_ms) = (None, None, None, None);
            return;
        }
        // The network is in the pipeline once the draw after its decision rebuilt it.
        let running = n.off.is_none() && self.quality.as_ref().is_some_and(|q| q.slicer.is_some());
        s.net = n.decided;
        s.net_skipped = n.skipped.clone();
        s.net_off = match &n.off {
            None if !running => Some(NetOff::Preparing),
            off => off.clone(),
        };
        s.net_ms = match &n.plans {
            Some((net, extent, _)) if running && n.decided == Some((*net, *extent)) => {
                Some(n.costs.iter().sum::<f64>()).filter(|ms| *ms > 0.0)
            }
            _ => None,
        };
    }
    /// Why the interpolation mode the last `paired_mode` applied is not the setting.
    pub fn interp_mode_off(&self) -> Option<&rpv::stats::InterpOff> {
        self.quality_neural.mode_off.as_ref()
    }
    pub fn interp_target(
        &self,
        setting: rpv::interp::Mode,
    ) -> Result<rpv::interp::Target, &rpv::stats::QualityOff> {
        rpv::interp::Target::for_image(setting, self.quality_off.as_ref(), self.quality_supported())
    }
    pub fn proof_dump(&mut self, elapsed: std::time::Duration) {
        if let Some(s) = self.quality.as_mut().and_then(|q| q.slicer.as_mut()) {
            s.proof_dump(elapsed.as_nanos() as u64);
        }
    }
    /// Slices in the active restoration network plan (0 without one).
    pub fn restoration_slice_count(&self) -> usize {
        self.quality
            .as_ref()
            .and_then(|q| q.slicer.as_ref())
            .map_or(0, Scheduler::slice_count)
    }
    /// Decoded pictures whose restored picture is cached pre-OSD on device.
    pub fn saved_picture_ids(&self) -> [Option<u64>; 2] {
        self.quality
            .as_ref()
            .map_or([None, None], |q| q.kept().map(|k| k.map(|k| k.raw)))
    }
    /// Decoded pictures cached across all three pre-OSD slots (used by `CameraRife`).
    pub fn saved_picture_ids_all(&self) -> [Option<u64>; 3] {
        self.quality
            .as_ref()
            .map_or([None; 3], Quality::saved_ids_all)
    }
    /// Source picture currently held, ready, or sliced in the restoration scheduler.
    pub fn neural_tracked_id(&self) -> Option<u64> {
        self.quality
            .as_ref()
            .and_then(|q| q.slicer.as_ref())
            .and_then(Scheduler::tracked_id)
    }
    /// Told at every refresh whether the clock stands still. A card that rested is slow for a while,
    /// and the frames it makes late then say nothing of the network's speed.
    pub(super) fn neural_wake(&mut self, still: bool) {
        let n = &mut self.quality_neural;
        if std::mem::replace(&mut n.still, still) && !still {
            n.awake_ns = rpv_core::clock::monotonic_ns() + neural_slices::WAKE_NS;
        }
    }
    /// Whether the network's picture for source picture `id` is at hand: held by the pipeline, or
    /// saved restored.
    pub fn neural_holds(&self, id: u64) -> bool {
        self.quality.as_ref().is_some_and(|q| {
            q.pipeline.sliced_holds(id)
                || q.saved
                    .iter()
                    .filter_map(SavedSlot::kept)
                    .any(|k| k.network && k.raw == id)
        })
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
    /// unless a network runs: a frame is prepared once per offer, whatever the number of
    /// refreshes, and again when a recut or a reset dropped its work.
    /// `raw` is the decoded picture behind it: kept with the run when `interpolating`, so the picture
    /// is also drawn and stored under its other name.
    pub fn set_next_frame(&mut self, next: Option<(&Frame, u64)>, interpolating: bool) {
        if self.restore_quality().is_none_or(|q| q.slicer.is_none()) {
            self.quality_neural.set_next(None);
            return;
        }
        // The picture held on screen goes first; what follows it stays offered.
        if self.neural_wants_own() {
            return;
        }
        let Some((f, raw)) = next else {
            self.quality_neural.set_next(None);
            self.quality_neural.next_seen = None;
            return;
        };
        let id = f.identity();
        // Offered once; again only when a recut or a reset dropped its work.
        let dropped = self
            .restore_quality_mut()
            .and_then(|q| q.slicer.as_mut())
            .is_some_and(|s| s.take_dropped(id));
        if self.quality_neural.next_seen == Some(id) && !dropped {
            return;
        }
        self.quality_neural.next_seen = Some(id);
        let raw = interpolating.then_some(raw);
        let next = match f {
            Frame::Cpu(c) => {
                let mut scratch = self.quality_neural.take_next_cpu_scratch();
                if image_quality::canonical_into(c, &mut scratch).is_ok() {
                    Some(Next {
                        id,
                        raw,
                        cpu: Some(scratch),
                        gpu: None,
                        own: false,
                    })
                } else {
                    self.quality_neural.recycle_next_cpu_scratch(Some(scratch));
                    None
                }
            }
            Frame::Gpu(g) => Some(Next {
                id,
                raw,
                cpu: None,
                gpu: Some(Frame::Gpu(g.clone())),
                own: false,
            }),
        };
        self.quality_neural.set_next(next);
    }
    /// Polls any pending slice command buffer and completes it under its owner.
    fn poll_slices(&mut self, seq: u64, when: &str) {
        let Some((slot, owner)) = self.quality_neural.slices.as_ref().and_then(|s| s.pending)
        else {
            return;
        };
        let fence = self.quality_neural.slices.as_ref().unwrap().fences[slot];
        let done = unsafe { self.device.get_fence_status(fence) }.unwrap_or(true);
        if !done {
            return;
        }
        self.quality_neural.slices.as_mut().unwrap().pending = None;
        self.finish_slice(owner, seq, when);
    }
    fn restore_quality(&self) -> Option<&quality::Quality> {
        self.pending_2x.as_ref().or(self.quality.as_ref())
    }
    fn restore_quality_mut(&mut self) -> Option<&mut quality::Quality> {
        self.pending_2x.as_mut().or(self.quality.as_mut())
    }
    fn ensure_nn_bank(&mut self) -> Result<Arc<rpv_nn::PipelineBank>, String> {
        if let Some(bank) = &self.quality_neural.nn_bank {
            return Ok(Arc::clone(bank));
        }
        let Some(ctx) = self.decode_context.clone() else {
            return Err("network off, device context unavailable".to_string());
        };
        let owner: Arc<dyn DeviceOwner> = Arc::new(Owner {
            ctx,
            fma: self.quality_fma,
            int8: true,
            coop: self.quality_coop,
            coop_k_tile: self.quality_coop_k_tile,
            coop_subgroup: self.quality_coop_subgroup,
            storage16: self.quality_storage16,
            has_memory_budget: self.has_memory_budget,
        });
        let bank =
            Arc::new(rpv_nn::PipelineBank::new(owner).map_err(|e| format!("network off, {e}"))?);
        self.quality_neural.nn_bank = Some(Arc::clone(&bank));
        Ok(bank)
    }
    fn finish_slice(&mut self, owner: SliceOwner, seq: u64, when: &str) {
        match owner {
            SliceOwner::Restore => {
                if let Some(q) = self.restore_quality_mut() {
                    let dup = q.pipeline.sliced_finish_first_slice();
                    if let Some(s) = q.slicer.as_mut() {
                        s.completed_with(dup);
                    }
                    if std::mem::take(&mut q.lease_armed) {
                        q.lease = None;
                    }
                }
            }
            SliceOwner::RestoreFinalize => {
                if let Some((r, source_ns)) = self.quality_neural.pending_restore_finalize.take() {
                    let grain_opt = self.quality_options.grain;
                    if let Some(q) = self.quality.as_mut() {
                        q.last_source_ns = source_ns;
                        q.pipeline.neural_committed();
                        if r.slot < q.saved.len() && q.saved[r.slot].canvas.is_some() {
                            q.keep(r.slot, &r.key, r.raw, grain_opt);
                        }
                    }
                }
            }
            SliceOwner::Paired => self.paired_collect_done(seq, when),
            SliceOwner::CameraRife => {
                if let Some(shared) = self.quality_neural.shared_rife.as_mut() {
                    self.quality_neural.camera_rife.finish_pending_slice(shared);
                }
            }
        }
    }
    /// Waits for every slice in flight: before anything they use is replaced or destroyed.
    fn wait_slices(&mut self) {
        let _ = self.wait_slices_with(false);
    }

    fn wait_slices_with(&mut self, fail_on_error: bool) -> Result<(), vk::Result> {
        let was = if let Some(slots) = self.quality_neural.slices.as_mut() {
            slots.wait_then_take(fail_on_error, |fences| unsafe {
                self.device.wait_for_fences(fences, true, u64::MAX)
            })?
        } else {
            None
        };
        self.finish_slice(SliceOwner::Restore, self.present_id, "wait");
        match was {
            Some((_, SliceOwner::RestoreFinalize)) => {
                self.finish_slice(SliceOwner::RestoreFinalize, self.present_id, "wait");
            }
            Some((_, SliceOwner::Paired)) => {
                self.finish_slice(SliceOwner::Paired, self.present_id, "wait");
            }
            Some((_, SliceOwner::CameraRife)) => {
                self.finish_slice(SliceOwner::CameraRife, self.present_id, "wait");
            }
            _ => {}
        }
        Ok(())
    }
    fn wait_pending_restore_finalize(&mut self) {
        let Some((slot, SliceOwner::RestoreFinalize)) =
            self.quality_neural.slices.as_ref().and_then(|s| s.pending)
        else {
            return;
        };
        let fence = self.quality_neural.slices.as_ref().unwrap().fences[slot];
        let _ = unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) };
        self.quality_neural.slices.as_mut().unwrap().pending = None;
        self.finish_slice(SliceOwner::RestoreFinalize, self.present_id + 1, "wait_rf");
    }
    /// Records the refresh's slice, if the scheduler has one, in a command buffer of its own and
    /// submits it after the present submit. Nothing waits for it here.
    unsafe fn submit_slice(&mut self) -> Res<()> {
        let Some(step) = self
            .restore_quality_mut()
            .and_then(|q| q.slicer.as_mut())
            .and_then(|s| s.step())
        else {
            return Ok(());
        };
        let (slot, cb, fence) = unsafe { self.slice_begin() }?;
        let q = self.restore_quality_mut().unwrap();
        unsafe { q.pipeline.sliced_record(cb, step.steps, step.first)? };
        q.lease_armed |= step.first;
        // The first slice reads the next frame's planes: it waits for that frame's decode.
        let mut waits = vec![];
        if step.first
            && let Some(Frame::Gpu(g)) = &q.lease
        {
            waits.push(decode_wait(g));
        }
        unsafe { self.slice_send(slot, cb, fence, &waits, SliceOwner::Restore)? };
        if step.first
            && let Some(q) = &mut self.pending_2x
        {
            q.pipeline.sliced_first_submitted();
        }
        Ok(())
    }
    /// A slice slot with its command buffer reset and begun (the slots are made on first use).
    unsafe fn slice_begin(&mut self) -> Res<(usize, vk::CommandBuffer, vk::Fence)> {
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
                    waitable: [true; SLICE_SLOTS],
                })
            }
        };
        let slot = slots.next;
        let (cb, fence) = (slots.cmds[slot], slots.fences[slot]);
        unsafe {
            // This slot's previous slice is SLICE_SLOTS submits old (none if its submit failed).
            if slots.waitable[slot] {
                self.device.wait_for_fences(&[fence], true, u64::MAX)?;
            }
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
            self.device.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
        }
        Ok((slot, cb, fence))
    }
    /// Ends and submits the slice begun in `slot`; its fence is polled on the next refresh.
    unsafe fn slice_send(
        &mut self,
        slot: usize,
        cb: vk::CommandBuffer,
        fence: vk::Fence,
        waits: &[vk::SemaphoreSubmitInfo],
        owner: SliceOwner,
    ) -> Res<()> {
        unsafe { self.device.end_command_buffer(cb)? };
        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
        let _lock = self
            .decode_context
            .as_ref()
            .map(|c| c.lock_queue(self.queue));
        let slots = self.quality_neural.slices.as_mut().unwrap();
        // Until the submit is accepted nothing will signal the fence once it is reset.
        slots.waitable[slot] = false;
        unsafe {
            self.device.reset_fences(&[fence])?;
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(waits)
                    .command_buffer_infos(&cbs)],
                fence,
            )?;
        }
        let slots = self.quality_neural.slices.as_mut().unwrap();
        slots.waitable[slot] = true;
        slots.next = (slot + 1) % SLICE_SLOTS;
        slots.pending = Some((slot, owner));
        Ok(())
    }
    /// "rife2x" for this refresh on `frame`, the file frame on screen: the interpolation mode to
    /// apply for `setting` and whether it is "rife2x". Starts the paired plan when the scope wants it.
    /// When `interp_available` is false (motion engine failed), releases any paired plan and reports
    /// `Mode::Off` so stats and pacing never treat interpolation as active.
    pub fn paired_mode(
        &mut self,
        setting: rpv::interp::Mode,
        hdr: bool,
        frame: &Frame,
        interp_available: bool,
    ) -> (rpv::interp::Mode, bool) {
        use rpv::stats::InterpOff;
        if let Some(off) = paired_mode_unavailable_guard(interp_available) {
            self.paired_drop();
            let n = &mut self.quality_neural;
            n.interp = off.0;
            n.mode_off = None;
            return off;
        }
        let (mode, rife2x) = self.paired_mode_of(setting, hdr, frame);
        let beside_state = self.rife2x_beside_ro();
        let n = &mut self.quality_neural;
        if rife2x {
            n.mode_off = None;
            n.interp = mode;
            return (mode, true);
        }
        // Every classic answer, early returns included, goes through what the network beside it
        // can take, and says why it is not the setting.
        let beside = neural::interp_beside(n.decided, &n.interp_yielded, mode);
        n.interp = beside;
        n.mode_off = if beside == mode {
            neural::full_off(
                setting,
                hdr,
                neural::Effective::Classic(mode),
                beside_state,
                n.paired_refused,
                n.paired_missing,
            )
            .map(InterpOff::Full)
        } else if beside == rpv::interp::Mode::Off {
            Some(InterpOff::BesideNetwork)
        } else {
            Some(InterpOff::Full(neural::FullOff::Restoration))
        };
        (beside, false)
    }
    fn paired_mode_of(
        &mut self,
        setting: rpv::interp::Mode,
        hdr: bool,
        frame: &Frame,
    ) -> (rpv::interp::Mode, bool) {
        self.paired_poll_job();
        // This refresh draws a frame of the file: its draws decide the file's restoration.
        self.quality_neural.file_drawing = true;
        // A processor frame runs on its device copy, of the frame's size.
        let size = Some([frame.width(), frame.height()]);
        if self.quality_neural.paired_size != size {
            self.quality_neural.paired_size = size;
            self.quality_neural.paired_tried = false;
            self.quality_neural.paired_refused = None;
            self.quality_neural.paired_missing = None;
            self.quality_neural.paired_co_refused = false;
            self.quality_neural.paired_cached_costs = None;
            self.quality_neural.unified_logged = None;
            // A build for the old size ends at its next check; its result is discarded.
            self.paired_drop();
        }
        let latched = self.quality_neural.content.update(self.quality_content);
        let scanned = self.quality_neural.scan_over;
        let beside = self.rife2x_beside(size);
        let n = &self.quality_neural;
        let mut scope = neural::Scope {
            setting,
            content: neural::rife2x_content(latched, self.quality_anime_shelf),
            hdr,
            // A plan kept from the previous file engages only once this file's restoration
            // decision leaves room for it.
            paired: neural::paired_plan(n.paired.is_some(), n.paired_refused.is_some(), beside),
        };
        // Before the scan is over (an answer, an error or no scan at all), an unknown content may
        // still become anime.
        if neural::RIFE2X_RUNNER
            && !n.paired_said
            && let Some(why) = neural::rife2x_outside(&scope, scanned)
        {
            eprintln!("rpv: image-neural: rife2x off, {why}");
            self.quality_neural.paired_said = true;
        }
        // A plan (or its build, still running) leaves when the user leaves "all" or when a reason
        // of the file puts it outside "rife2x", freeing its VRAM immediately.
        let n = &self.quality_neural;
        let kept = n.paired.is_some()
            || n.paired_job
                .as_ref()
                .is_some_and(|j| !j.stop.load(std::sync::atomic::Ordering::Relaxed));
        if neural::kept_plan_leaves(kept, &scope, scanned) {
            if scope.setting != rpv::interp::Mode::All {
                eprintln!(
                    "rpv: image-neural: rife2x plan released, interp={:?}",
                    scope.setting
                );
            } else {
                eprintln!("rpv: image-neural: rife2x plan released, this file is outside rife2x");
            }
            self.paired_drop();
            self.quality_neural.paired_tried = false;
            self.quality_neural.paired_announced = false;
            let refused = self.quality_neural.paired_refused.is_some();
            scope.paired = neural::paired_plan(false, refused, beside);
        }
        let n = &self.quality_neural;
        if neural::rife2x_wanted(neural::RIFE2X_RUNNER, &scope) && n.paired_refused.is_none() {
            use neural::BesideStep as B;
            let mut build = false;
            match neural::beside_step(beside, n.paired_aside, n.paired_turned) {
                // Before this file's restoration decision is final nothing is built or engaged.
                B::Wait => {}
                // A restoration network would compete with RIFE for the slices (decided by the
                // owner: image quality wins), whether rife2x already ran or not. The plan and a
                // build go; if that network is refused for the file, rife2x comes back once.
                B::Aside => {
                    if !self.quality_neural.paired_aside {
                        eprintln!(
                            "rpv: image-neural: rife2x set aside, a restoration network runs on this file"
                        );
                        let n = &mut self.quality_neural;
                        (n.paired_aside, n.paired_turned) = (true, true);
                    }
                    self.paired_drop();
                    return (rpv::interp::Mode::Camera, false);
                }
                // A second network after rife2x came back: refused for the file, no more switches.
                B::Refuse => {
                    self.paired_refuse("a restoration network runs on this file".into());
                    return (rpv::interp::Mode::Camera, false);
                }
                B::Again => {
                    eprintln!(
                        "rpv: image-neural: rife2x allowed again, this file's restoration network was refused"
                    );
                    let n = &mut self.quality_neural;
                    (n.paired_aside, n.paired_tried) = (false, false);
                    build = true;
                }
                B::Go => build = true,
            }
            let n = &self.quality_neural;
            // One worker measures on the queue at a time: the paired build waits for the
            // restoration one.
            let idle = neural_slices::paired_builds(
                n.paired.is_some(),
                n.paired_tried,
                n.paired_job.is_some() || n.job.is_some(),
            );
            if let (Some(size), true, true) = (size, build, idle) {
                self.paired_build(size);
            }
        }
        let applied = match neural::applied_mode(neural::RIFE2X_RUNNER, &scope) {
            neural::Effective::Rife2x => (rpv::interp::Mode::All, true),
            neural::Effective::Classic(m) => (m, false),
        };
        self.paired_event(neural_slices::PairedEvent::Mode { rife2x: applied.1 });
        self.sync_unified_cuts();
        let n = &mut self.quality_neural;
        if !n.paired_announced
            && let Some(p) = n.paired.as_ref().filter(|p| p.engaged)
        {
            eprintln!("{}", p.plan_line);
            n.paired_announced = true;
        }
        applied
    }
    /// Applies `event` to the paired plan, if any ([`neural_slices::paired_action`]): every reset and
    /// drop waits for the slices in flight first.
    pub(super) fn paired_event(&mut self, event: neural_slices::PairedEvent) {
        use neural_slices::PairedAction as A;
        let plan = self.quality_neural.paired.as_ref().map(|p| p.engaged);
        match neural_slices::paired_event_action(plan, event) {
            A::Keep => {}
            A::Engage => {
                self.paired_drain_abandon();
                if let Some(p) = self.quality_neural.paired.as_mut() {
                    p.engaged = true;
                }
            }
            A::Reset { engaged } => {
                self.paired_reset();
                if let Some(p) = self.quality_neural.paired.as_mut() {
                    p.engaged = engaged;
                }
            }
            A::Drop => self.paired_drop(),
        }
    }
    /// Starts the worker for the paired plan. No models directory, no listed hash or no manifest:
    /// the plan stays missing for this file and the mode is the camera one.
    fn paired_build(&mut self, size: [u32; 2]) {
        let Some(ctx) = self.decode_context.clone() else {
            return;
        };
        self.quality_neural.paired_tried = true;
        let (Some(dir), Some(hash)) = (neural::models_dir(), neural::rife2x_hash()) else {
            eprintln!("rpv: rife2x off, no models directory");
            self.quality_neural.paired_missing = Some(rpv::stats::EngineReason::ModelMissing);
            return;
        };
        let manifest = dir.join(neural::RIFE2X_MANIFEST);
        if !manifest.is_file() {
            let why = format!("no {} in {}", neural::RIFE2X_MANIFEST, dir.display());
            eprintln!("rpv: rife2x off, {why}");
            self.quality_neural.paired_missing = Some(rpv::stats::EngineReason::ModelMissing);
            return;
        }
        let bits = self.timestamp_bits();
        let costs = self.cost_key(Some(hash), size, true, [0; 32]);
        let shared_bank = if self.quality_int8 {
            self.ensure_nn_bank().ok()
        } else {
            None
        };
        let (
            fma,
            int8,
            coop,
            coop_k_tile,
            coop_subgroup,
            storage16,
            has_memory_budget,
            queue,
            family,
        ) = (
            self.quality_fma,
            self.quality_int8,
            self.quality_coop,
            self.quality_coop_k_tile,
            self.quality_coop_subgroup,
            self.quality_storage16,
            self.has_memory_budget,
            self.queue,
            self.queue_family,
        );
        if let Some(job) = &self.quality_neural.camera_rife_job {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let existing = if self
            .quality_neural
            .shared_rife
            .as_ref()
            .is_some_and(|s| s.size == size)
            && self.quality_neural.camera_rife_job.is_none()
        {
            self.wait_slices();
            self.quality_neural.camera_rife.reset_state(None);
            self.quality_neural.shared_rife.take()
        } else {
            None
        };
        let (tx, done) = std::sync::mpsc::channel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        match std::thread::Builder::new()
            .name("rpv-nn-plan".into())
            .spawn(move || {
                let owner: Arc<dyn DeviceOwner> = Arc::new(Owner {
                    ctx,
                    fma,
                    int8,
                    coop,
                    coop_k_tile,
                    coop_subgroup,
                    storage16,
                    has_memory_budget,
                });
                let _ = tx.send(build_paired(
                    owner,
                    queue,
                    family,
                    bits,
                    &manifest,
                    &hash,
                    size,
                    costs,
                    shared_bank,
                    existing,
                    &flag,
                ));
            }) {
            Ok(thread) => {
                self.quality_neural.paired_job = Some(PairedJob {
                    size,
                    done,
                    stop,
                    thread,
                });
            }
            Err(e) => self.paired_refuse(format!("no thread for its plan: {e}")),
        }
    }
    /// Takes the paired plan from its worker: memory refused, a step above the slice or any error
    /// refuse it for the file, the one refusal path (the mode is then the camera one).
    fn paired_poll_job(&mut self) {
        let Some(job) = self.quality_neural.paired_job.as_ref() else {
            return;
        };
        let got = match job.done.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the plan worker failed".into())
            }
        };
        let job = self.quality_neural.paired_job.take().unwrap();
        let _ = job.thread.join();
        let stopped = job.stop.load(std::sync::atomic::Ordering::Relaxed);
        if !neural_slices::paired_result_kept(
            Some(job.size) == self.quality_neural.paired_size,
            stopped,
        ) {
            return;
        }
        let budget = neural_slices::slice_budget_ms(true);
        let restoring = Self::plan_matches_decided(&self.quality_neural);
        match got {
            Err(e) => self.paired_refuse(e),
            Ok((shared, receipt)) => {
                let keep_shared = matches!(
                    self.quality_neural.interp_setting,
                    rpv::interp::Mode::Camera | rpv::interp::Mode::All
                );
                let plan_cost::PairedCosts {
                    steps: costs,
                    path: mut entry,
                    cached,
                } = receipt;
                let (full_ms, after_new_ms, co_tag) = if restoring && neural::unified_co_enabled() {
                    let cut = {
                        let n = &self.quality_neural;
                        Self::co_cut(n, &costs, n.frame_draws, n.present_ns)
                    };
                    let Some(cut) = cut else {
                        if keep_shared {
                            self.replace_shared_rife(Some(shared));
                            self.quality_neural.camera_rife_size = Some(job.size);
                        }
                        self.quality_neural.paired_co_refused = true;
                        self.paired_refuse("does not fit beside restoration".into());
                        return;
                    };
                    (cut.rife_budget_ms, cut.rife_budget_ms, true)
                } else {
                    if let Some(big) = neural_slices::paired_step_above(&costs, budget) {
                        if keep_shared {
                            self.replace_shared_rife(Some(shared));
                            self.quality_neural.camera_rife_size = Some(job.size);
                        }
                        // Costs from the cache that refuse the plan (another budget): measured next time.
                        forget_costs(&mut entry);
                        let why = format!("a step of {big:.2} ms is above the {budget} ms slice");
                        self.paired_refuse(why);
                        return;
                    }
                    if neural_slices::paired_out_of_reach(&costs) {
                        if keep_shared {
                            self.replace_shared_rife(Some(shared));
                            self.quality_neural.camera_rife_size = Some(job.size);
                        }
                        forget_costs(&mut entry);
                        let total: f64 = costs.iter().sum();
                        let why = format!("{total:.1} ms per pair do not fit four slice refreshes");
                        self.paired_refuse(why);
                        return;
                    }
                    // A plan slower than normal gets larger ordinary slices, so a run still fits
                    // four slice refreshes (up to the ceiling).
                    (
                        neural_slices::paired_slice_ms(&costs),
                        neural_slices::AFTER_NEW_PICTURE_MS,
                        false,
                    )
                };
                // Proof dump of the invented pictures, off unless RPV_RIFE2X_DUMP names a directory.
                let dump = neural_slices::DumpCadence::new(
                    std::env::var_os("RPV_RIFE2X_DUMP"),
                    std::env::var("RPV_RIFE2X_DUMP_EVERY").ok().as_deref(),
                );
                let inputs = dump.as_ref().and(shared.frame_in.as_ref()).and_then(|fi| {
                    let host = vk::MemoryPropertyFlags::HOST_VISIBLE
                        | vk::MemoryPropertyFlags::HOST_COHERENT;
                    let kind = |bits| {
                        self.memory_type(bits, host | vk::MemoryPropertyFlags::HOST_CACHED)
                            .or_else(|_| self.memory_type(bits, host))
                    };
                    DumpInputs::new(&self.device, fi.buffer().1, kind)
                        .map_err(|e| eprintln!("rpv: rife2x dump: no input copies: {e}"))
                        .ok()
                });
                self.replace_shared_rife(Some(shared));
                self.quality_neural.camera_rife_size = Some(job.size);
                self.paired_replace(Some(Paired {
                    scheduler: PairedScheduler::with_budget(full_ms, after_new_ms),
                    plan_line: format!(
                        "rpv: rife2x plan {}x{} steps={} cached={cached} budget_ms={budget} total_ms={:.2} slice_ms={full_ms:.2} unified={co_tag}",
                        job.size[0],
                        job.size[1],
                        costs.len(),
                        costs.iter().sum::<f64>(),
                    ),
                    frames: PairFrames::default(),
                    restore_ready: None,
                    run: None,
                    dump,
                    costs,
                    // A give-up forgets the costs it was made from, cached or just measured.
                    cost_entry: entry,
                    inputs,
                    // Engaged by the next `paired_mode` when the mode is "rife2x".
                    engaged: false,
                    pending_abandon: false,
                }));
            }
        }
    }
    fn paired_refuse(&mut self, why: String) {
        // Said at each refusal: every path here runs once per file and frame size (the latch
        // below, cleared by a new file or size), so the next one that gives up says so too.
        if self.quality_neural.paired_refused.is_none() {
            eprintln!("rpv: image-neural: rife2x off, {why}");
            self.quality_neural.paired_refused = Some(rpv::stats::EngineReason::classify(&why));
        }
        if matches!(
            self.quality_neural.paired_refused,
            Some(rpv::stats::EngineReason::OutOfMemory)
        ) {
            self.replace_shared_rife(None);
            self.quality_neural.camera_rife_size = None;
        }
        self.paired_drop();
    }
    /// Replaces or clears `shared_rife` safely: drains any in-flight neural/RIFE slice first
    /// so no live GPU command buffer can access freed `SharedRife` buffers or descriptors,
    /// and resets `CameraRife`'s runner-coupled state when an existing `SharedRife` is replaced.
    fn replace_shared_rife(&mut self, next: Option<camera_rife::SharedRife>) {
        if self.quality_neural.shared_rife.is_some()
            || self
                .quality_neural
                .slices
                .as_ref()
                .is_some_and(|s| s.pending.is_some())
        {
            self.wait_slices();
        }
        if self.quality_neural.shared_rife.is_some() {
            self.quality_neural.camera_rife.reset_state(None);
        }
        self.quality_neural.shared_rife = next;
    }
    /// Drops the paired state once no slice in flight uses it. A build in flight ends at its next
    /// check and is discarded when it arrives (`paired_poll_job`), never installed.
    fn paired_drop(&mut self) {
        if let Some(job) = &self.quality_neural.paired_job {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.paired_replace(None);
    }
    /// The one place the paired plan is replaced or dropped on a live device: the slices in flight,
    /// which use it, complete first.
    fn paired_replace(&mut self, new: Option<Paired>) {
        let dropping = new.is_none();
        let has_rife_pending = self.quality_neural.slices.as_ref().is_some_and(|s| {
            matches!(
                s.pending,
                Some((_, SliceOwner::Paired | SliceOwner::CameraRife))
            )
        });
        if self.quality_neural.paired.is_some() || has_rife_pending {
            self.wait_slices();
        }
        self.quality_neural.paired = new;
        let mut drop_shared = false;
        if dropping && let Some(shared) = self.quality_neural.shared_rife.as_mut() {
            let keep = matches!(
                self.quality_neural.interp_setting,
                rpv::interp::Mode::Camera | rpv::interp::Mode::All
            ) && self.quality_neural.paired_size == Some(shared.size)
                && !self.quality_neural.camera_rife.engaged;
            if keep {
                shared.reset();
            } else if !self.quality_neural.camera_rife.engaged {
                drop_shared = true;
            }
        }
        if drop_shared {
            self.replace_shared_rife(None);
            self.quality_neural.camera_rife_size = None;
        }
    }
    /// Seek or open: RIFE starts over, and the frames leased go back once no slice uses them.
    fn paired_reset(&mut self) {
        if self.quality_neural.paired.is_none() {
            return;
        }
        self.wait_slices();
        if let Some(p) = self.quality_neural.paired.as_mut() {
            p.scheduler.reset();
            p.pending_abandon = false;
            p.frames = PairFrames::default();
            p.run = None;
        }
        if let Some(shared) = self.quality_neural.shared_rife.as_mut() {
            shared.reset();
        }
    }
    /// Already-synthesized invented frame ready for `(on_screen, next)`, if any.
    pub fn paired_ready_for(&self, on_screen: u64, next: u64) -> Option<rpv_vkvideo::GpuFrame> {
        let p = self.quality_neural.paired.as_ref().filter(|p| p.engaged)?;
        p.frames
            .ready
            .iter()
            .find(|(b, i, ..)| (*b, *i) == (on_screen, next))
            .map(|(.., f)| f.clone())
    }
    /// Pair currently executing in RIFE `(before, id)`, if any.
    pub fn paired_running_pair(&self) -> Option<(u64, u64)> {
        self.quality_neural
            .paired
            .as_ref()
            .filter(|p| p.engaged)
            .and_then(|p| p.scheduler.running_pair())
    }
    /// Applies any pending RIFE abandonment queued by `Paired::pick` before starting or
    /// advancing a new push so an old abandonment can never poison a newly pushed generation.
    fn paired_drain_abandon(&mut self) {
        if let Some(p) = self.quality_neural.paired.as_mut()
            && let Some(shared) = self.quality_neural.shared_rife.as_mut()
        {
            apply_pending_abandon(&mut p.pending_abandon, || shared.rife.abandon());
        }
    }
    /// Before `Interp::frame`: the slice in flight, polled (never waited for: the input pass reads
    /// only the decoded frame, held until its slice completes, and the passes' own buffers); then
    /// the paired side, while "rife2x" runs.
    pub fn paired_source(&mut self) -> Option<&mut dyn rpv::interp::Invented> {
        self.quality_neural.paired.as_ref().filter(|p| p.engaged)?;
        self.poll_slices(self.present_id + 1, "pre");
        let plan_active = Self::plan_matches_decided(&self.quality_neural);
        if let Some(p) = self
            .quality_neural
            .paired
            .as_mut()
            .filter(|p| p.scheduler.settled_late())
        {
            if plan_active {
                self.quality_neural.paired_co_refused = true;
                self.paired_refuse("it could not keep up with the frames".into());
                self.sync_unified_cuts();
            } else {
                // Re-measure at the next open even if this open wrote the entry.
                forget_costs(&mut p.cost_entry);
                self.paired_refuse("it could not keep up with the frames".into());
            }
        }
        let restore_ready = self
            .quality
            .as_ref()
            .and_then(|q| q.slicer.as_ref())
            .map(neural_slices::Scheduler::finished_ids);
        self.paired_drain_abandon();
        let p = self.quality_neural.paired.as_mut()?;
        p.restore_ready = restore_ready;
        // Alone, the pairs after a drawing held on twos or threes invent three instants.
        let replays = restore_ready
            .is_none()
            .then(|| {
                self.quality_neural
                    .shared_rife
                    .as_ref()
                    .map(|s| s.rife.pair_steps())
            })
            .flatten();
        p.scheduler.set_replays(replays);
        Some(p as &mut dyn rpv::interp::Invented)
    }
    /// After the refresh's draw, before its slice: the slice of the refresh before has had the
    /// draw's wait for the screen to complete, so its pair is handed out here and the next run
    /// begins in this refresh. Polled only at the next refresh's start, a run's last slice cost a
    /// whole refresh more: 7 refreshes a run where every frame wants its invented picture, against
    /// 6.9 a frame at 165 Hz, so a scheduler that began one frame behind (an open) never caught up.
    pub fn paired_after_draw<'a>(
        &mut self,
        frames: impl Iterator<Item = &'a Frame>,
        device: impl FnMut(&Frame) -> Option<rpv_vkvideo::GpuFrame>,
    ) {
        if self
            .quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged)
        {
            self.paired_drain_abandon();
        }
        if !self
            .quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged)
        {
            return;
        }
        // The draw of this refresh is presented: `present_id` is this refresh.
        let seq = self.present_id;
        self.poll_slices(seq, "post");
        self.paired_start_at(seq, frames, device);
    }
    /// Handles a completed `SliceOwner::Paired` slice once its fence has signaled (`when`:
    /// "pre" before the refresh's draw, "post" after it, "draw" or "wait" during draw/reset).
    fn paired_collect_done(&mut self, seq: u64, when: &str) {
        let mut dump = None;
        if let Some(p) = self.quality_neural.paired.as_mut() {
            let ready = p.scheduler.completed();
            if let Some(r) = &ready {
                trace_at(
                    seq,
                    format_args!("ready {} {} {}/8 {when}", r.before, r.id, r.eighths),
                );
            }
            let pair = ready.and_then(|r| {
                let writing = p.frames.writing.as_ref()?;
                let run = p.run.as_ref().filter(|run| run.0.identity() == r.id)?;
                let before_pts = run.3?;
                ((writing.0, writing.1, writing.2) == (r.before, r.id, r.eighths))
                    .then(|| (r.before, run.0.clone(), before_pts, r.eighths))
            });
            if pair.is_some() && p.dump.as_mut().is_some_and(|d| d.pair()) {
                dump = pair;
            }
            p.frames.completed(ready);
        }
        if let Some((before, run, before_pts, eighths)) = dump
            && let Err(e) = unsafe { self.paired_dump(before, &run, before_pts, eighths) }
        {
            eprintln!("rpv: rife2x dump failed: {e}");
        }
    }
    /// `RPV_RIFE2X_DUMP`: the invented picture of the pair (`before`, `run`), as `FrameOut` wrote it,
    /// to `<dir>/<pts a>-<pts b>.yuv` (the middle instant, the picture the reference makes) or
    /// `<pts a>-<pts b>-<eighths>.yuv`, and its line in `<dir>/index.tsv`. Copied to the host in its
    /// own command after the slice fence, waited for (a dump may cost a late pair).
    unsafe fn paired_dump(
        &mut self,
        before: u64,
        run: &rpv_vkvideo::GpuFrame,
        before_pts: i64,
        eighths: u32,
    ) -> Res<()> {
        let Some(ctx) = self.decode_context.clone() else {
            return Ok(());
        };
        let p = self.quality_neural.paired.as_ref().unwrap();
        let dir = p.dump.as_ref().unwrap().dir.clone();
        let ten = run.format == vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16;
        let (uv_offset, total) = rpv_nn::FrameOut::layout([run.width, run.height], ten);
        let d = &self.device;
        let host = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(total)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST),
                None,
            )
        }?;
        let req = unsafe { d.get_buffer_memory_requirements(host) };
        let memory = self
            .memory_type(
                req.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
            .and_then(|kind| {
                Ok(unsafe {
                    d.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(kind),
                        None,
                    )
                }?)
            });
        let memory = match memory {
            Ok(m) => m,
            Err(e) => {
                unsafe { d.destroy_buffer(host, None) };
                return Err(e);
            }
        };
        let mut in_flight = false;
        let read = unsafe { self.paired_dump_copy(&ctx, host, memory, total, &mut in_flight) };
        if !in_flight {
            unsafe {
                d.destroy_buffer(host, None);
                d.free_memory(memory, None);
            }
        }
        let bytes = read?;
        let bits = if ten { 10 } else { 8 };
        std::fs::create_dir_all(&dir)?;
        let middle = eighths == neural_slices::MIDDLE_INSTANT[0];
        let name = match middle {
            true => format!("{before_pts}-{}.yuv", run.pts),
            false => format!("{before_pts}-{}-{eighths}.yuv", run.pts),
        };
        std::fs::write(dir.join(name), &bytes)?;
        use std::io::Write;
        let mut index = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("index.tsv"))?;
        writeln!(
            index,
            "{before_pts}\t{}\t{before}\t{}\t{}\t{}\t{bits}\t{uv_offset}\t{total}\t{eighths}",
            run.pts,
            run.identity(),
            run.width,
            run.height,
        )?;
        if !middle {
            return Ok(());
        }
        // The two inputs of the pair as the runner received them: float quads, width x height.
        let inputs = self
            .quality_neural
            .paired
            .as_ref()
            .and_then(|p| p.inputs.as_ref());
        for (tag, id) in [("a", before), ("b", run.identity())] {
            match inputs.map(|i| i.read(id)).transpose()?.flatten() {
                Some(bytes) => std::fs::write(
                    dir.join(format!("{before_pts}-{}.in-{tag}.f32", run.pts)),
                    bytes,
                )?,
                None => eprintln!("rpv: rife2x dump: no input of frame {tag} ({id})"),
            }
        }
        Ok(())
    }
    /// The dump's copy of `FrameOut`'s buffer into `host` (bound here to `memory`), submitted and
    /// waited for; its bytes.
    unsafe fn paired_dump_copy(
        &self,
        ctx: &Arc<rpv_vkvideo::DeviceContext>,
        host: vk::Buffer,
        memory: vk::DeviceMemory,
        total: u64,
        in_flight: &mut bool,
    ) -> Res<Vec<u8>> {
        let d = &self.device;
        let _p = self.quality_neural.paired.as_ref().unwrap();
        unsafe { d.bind_buffer_memory(host, memory, 0) }?;
        let cb = unsafe {
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }?[0];
        let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }?;
        let done = (|| -> Res<()> {
            unsafe {
                d.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let before_copy = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
                d.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&before_copy),
                );
                let region = [vk::BufferCopy::default().size(total)];
                let shared = self.quality_neural.shared_rife.as_ref().unwrap();
                let out_buf = shared
                    .frame_out
                    .as_ref()
                    .map_or_else(|| shared.rife.output().0, |fo| fo.buffer().0);
                d.cmd_copy_buffer(cb, out_buf, host, &region);
                let to_host = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)];
                d.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&to_host),
                );
                d.end_command_buffer(cb)?;
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                {
                    let _lock = ctx.lock_queue(self.queue);
                    d.queue_submit2(
                        self.queue,
                        &[vk::SubmitInfo2::default().command_buffer_infos(&cbs)],
                        fence,
                    )?;
                }
                *in_flight = true;
                d.wait_for_fences(&[fence], true, 2_000_000_000)?;
                *in_flight = false;
            }
            Ok(())
        })();
        if !*in_flight {
            unsafe {
                d.destroy_fence(fence, None);
                d.free_command_buffers(self.pool, &[cb]);
            }
        }
        done?;
        let bytes = unsafe {
            let at = d.map_memory(memory, 0, total, vk::MemoryMapFlags::empty())?;
            let bytes = std::slice::from_raw_parts(at as *const u8, total as usize).to_vec();
            d.unmap_memory(memory);
            bytes
        };
        Ok(bytes)
    }
    /// After `Interp::frame`: the run the scheduler wants, on one of the `frames` (the one on
    /// screen first); `device` gives the device frame a run reads (a processor frame's copy,
    /// uploaded on this refresh at the latest; `None`: no run this refresh).
    pub fn paired_start<'a>(
        &mut self,
        frames: impl Iterator<Item = &'a Frame>,
        device: impl FnMut(&Frame) -> Option<rpv_vkvideo::GpuFrame>,
    ) {
        self.paired_start_at(self.present_id + 1, frames, device);
    }
    fn paired_start_at<'a>(
        &mut self,
        seq: u64,
        frames: impl Iterator<Item = &'a Frame>,
        mut device: impl FnMut(&Frame) -> Option<rpv_vkvideo::GpuFrame>,
    ) {
        if !self
            .quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged)
        {
            return;
        }
        self.paired_drain_abandon();
        let Some(p) = self.quality_neural.paired.as_mut().filter(|p| p.engaged) else {
            return;
        };
        let Some(start) = p.scheduler.wants() else {
            return;
        };
        let (run, before_pts, from_pts) =
            find_paired_frames(frames, [start.id, start.before, start.from], |f| {
                (f.identity(), f.pts())
            });
        let Some(run) = run.and_then(&mut device) else {
            trace(seq, format_args!("nostart {} device", start.id));
            return;
        };
        let Some(p) = self.quality_neural.paired.as_mut() else {
            return;
        };
        // A frame whose decode (or upload: its own `ready`) has not completed waits for a later
        // refresh, as `start_ahead`.
        let decoded = unsafe { self.device.get_semaphore_counter_value(run.ready.0) }
            .is_ok_and(|v| v >= run.ready.1);
        if !decoded {
            trace(seq, format_args!("nostart {} decode", start.id));
            return;
        }
        // Without the earlier frame's time there is no instant for the pair: the run only loads
        // its frame (a cut), never a picture stamped with the run frame's own time.
        let (start, pts) = neural_slices::timed_start(start, before_pts, from_pts);
        let depth = if run.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            8
        } else {
            10
        };
        let resolved = run
            .metadata()
            .resolve_for(depth, run.height)
            .metadata
            .color
            .value;
        let Some(shared) = self.quality_neural.shared_rife.as_mut() else {
            return;
        };
        shared.rife.set_color(
            rpv_nn::ColorMatrix::from_h273(resolved.matrix),
            resolved.range == rpv_core::video_metadata::Range::Full,
        );
        let (generation, steps) = shared.rife.push(start.cut);
        let pair = steps.end == shared.rife.steps();
        trace(
            seq,
            format_args!(
                "begin {} before {} from {} instants {:?} cut {} steps {:?} pair {pair}",
                start.id, start.before, start.from, start.instants, start.cut, steps
            ),
        );
        p.scheduler.begin(start, generation, &p.costs, steps, pair);
        p.run = Some((run, start.before, pts, before_pts));
    }
    /// After the refresh's draw: unified arbiter when restoration and RIFE are both active
    /// (priority 1: restoration slice; priority 2: RIFE slice, never on `new_picture` and never
    /// overlapping fences), or solo RIFE submission when restoration slicing is inactive.
    pub fn paired_submit(&mut self, motion: Option<&mut rpv_vkvideo::Motion>, motion_failed: bool) {
        // A stopped build is collected and discarded here too: after quality falls back nothing
        // calls `paired_mode`, and its result would hold its memory until exit.
        if self
            .quality_neural
            .paired_job
            .as_ref()
            .is_some_and(|j| j.stop.load(std::sync::atomic::Ordering::Relaxed))
        {
            self.paired_poll_job();
        }
        let new_picture = std::mem::take(&mut self.quality_neural.new_picture);
        let seq = self.present_id;
        let pending = self
            .quality_neural
            .slices
            .as_ref()
            .is_some_and(|s| s.pending.is_some());
        match paired_submit_gate(motion_failed, pending) {
            PairedSubmitGate::ReleaseMotionFailed => {
                if self.quality_neural.paired.is_some() || self.quality_neural.paired_job.is_some()
                {
                    self.paired_refuse("motion engine unavailable".into());
                }
                return;
            }
            PairedSubmitGate::WaitPending => {
                if let Some(p) = self.quality_neural.paired.as_mut().filter(|p| p.engaged) {
                    p.scheduler.note_refresh(new_picture);
                }
                return;
            }
            PairedSubmitGate::Proceed => {}
        }
        let restoring = self
            .restore_quality()
            .and_then(|q| q.slicer.as_ref())
            .is_some();
        if restoring && self.paired_engaged() {
            if new_picture {
                if let Some(p) = self.quality_neural.paired.as_mut() {
                    p.scheduler.note_refresh(true);
                }
                return;
            }
            self.start_ahead();
            if self
                .restore_quality()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(neural_slices::Scheduler::has_step)
            {
                if let Some(p) = self.quality_neural.paired.as_mut() {
                    p.scheduler.note_refresh(false);
                }
                unsafe { self.submit_slice_checked() };
                return;
            }
        }
        // The plan can be ready before the motion engine (cold shader cache): no RIFE slice until
        // it is in, so the pair is not refused for the file.
        if neural_slices::paired_waits_for_motion(motion.is_some(), motion_failed) {
            if self.paired_engaged() {
                trace(seq, format_args!("nomotion new {new_picture}"));
            }
            return;
        }
        if !self
            .quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged)
        {
            return;
        }
        self.paired_drain_abandon();
        let Some(p) = self.quality_neural.paired.as_mut().filter(|p| p.engaged) else {
            return;
        };
        let Some(step) = p.scheduler.step(new_picture) else {
            if self
                .quality_neural
                .paired
                .as_ref()
                .is_some_and(|p| p.engaged)
            {
                trace(seq, format_args!("noslice new {new_picture}"));
            }
            return;
        };
        trace_at(
            seq,
            format_args!(
                "slice {:?} first {} last {} new {new_picture}",
                step.rife, step.first, step.last
            ),
        );
        if let Err(e) = unsafe { self.paired_record(step, motion) } {
            // Whatever was recorded into the slice never runs (its command buffer is reset unsubmitted
            // at the slot's next use): the runner forgets it before the plan is dropped.
            if let Some(shared) = self.quality_neural.shared_rife.as_mut() {
                shared.rife.abandon();
            }
            self.paired_refuse(format!("a slice could not be submitted: {e}"));
        }
    }
    unsafe fn paired_record(
        &mut self,
        step: PairedStep,
        motion: Option<&mut rpv_vkvideo::Motion>,
    ) -> Res<()> {
        let Some((run, before, from_pts, _)) = self
            .quality_neural
            .paired
            .as_ref()
            .and_then(|p| p.run.clone())
        else {
            return Err("a slice without its run".into());
        };
        let (slot, cb, fence) = unsafe { self.slice_begin() }?;
        let p = self.quality_neural.paired.as_mut().unwrap();
        let shared = self
            .quality_neural
            .shared_rife
            .as_mut()
            .ok_or("paired slice without shared rife")?;
        let ten = run.format == vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16;
        let mut waits = vec![];
        unsafe {
            if step.first {
                if let Some(frame_in) = shared.frame_in.as_mut() {
                    frame_in.record(
                        cb,
                        run.luma,
                        run.chroma,
                        run.extent(),
                        vk::ImageLayout::GENERAL,
                        ten,
                        run.crop,
                    )?;
                    if let Some(inputs) = p.inputs.as_mut() {
                        inputs.record(cb, frame_in.buffer().0, run.identity());
                    }
                } else {
                    shared.rife.set_frame_in(
                        run.luma,
                        run.chroma,
                        run.extent(),
                        vk::ImageLayout::GENERAL,
                        ten,
                        run.crop,
                    )?;
                }
                waits.push(decode_wait(&run));
                p.frames.input = Some(run.clone());
            }
            if step.last && shared.frame_out.is_none() {
                shared.rife.set_output_ten(ten);
            }
            shared.rife.set_timestep(step.eighths)?;
            if step.replay {
                shared.rife.replay(step.generation, cb, step.rife.clone())?;
            } else {
                shared
                    .rife
                    .record(step.generation, cb, step.rife.clone(), None)?;
            }
            if step.last {
                let out_buf = if let Some(frame_out) = shared.frame_out.as_mut() {
                    frame_out.record(cb, ten)?;
                    frame_out.buffer().0
                } else {
                    shared.rife.output().0
                };
                let motion = motion.ok_or("no motion engine for the invented frame")?;
                let from =
                    from_pts.ok_or("an invented picture without the earlier frame's time")?;
                let pts = neural_slices::instant_pts(from, run.pts, step.eighths);
                let made = motion.frame_from_buffer(cb, out_buf, &run, pts)?;
                p.frames.writing = Some((before, run.identity(), step.eighths, made));
            }
        }
        let generation = step.generation;
        unsafe { self.slice_send(slot, cb, fence, &waits, SliceOwner::Paired) }?;
        // Submitted: the picture whose features copy it carries is stored, and the pool image the
        // invented picture is copied into has a known layout from now on.
        if let Some(shared) = self.quality_neural.shared_rife.as_mut() {
            shared.rife.confirm(generation);
        }
        if let Some(p) = self.quality_neural.paired.as_mut()
            && step.last
            && let Some((.., made)) = &p.frames.writing
        {
            rpv_vkvideo::Motion::buffer_frame_submitted(made);
        }
        Ok(())
    }
    /// The largest network slice this pipeline sends after a present, from its plan's step costs;
    /// none without a network attached.
    pub(super) fn slice_peak_ns(&self) -> Option<u64> {
        let n = &self.quality_neural;
        self.quality.as_ref().and_then(|q| q.slicer.as_ref())?;
        let ms = n
            .cuts
            .iter()
            .filter_map(|r| n.costs.get(r.clone()))
            .map(|c| c.iter().sum::<f64>())
            .fold(0.0, f64::max);
        Some((ms * 1e6).round() as u64)
    }
    /// The picture held on screen waits to start its own run.
    fn neural_wants_own(&self) -> bool {
        let own = self.quality_neural.next.as_ref().filter(|n| n.own);
        let slicer = self.restore_quality().and_then(|q| q.slicer.as_ref());
        own.zip(slicer).is_some_and(|(n, s)| s.wants_own(n.id))
    }
    /// No network work that needs the refreshes: no slice run or slice in flight, no frame waiting
    /// to start one, no plan being made, no paired interpolation engaged.
    pub fn neural_idle(&self) -> bool {
        let n = &self.quality_neural;
        let next = n.next.as_ref().map(|next| next.id);
        self.pending_2x.is_none()
            && self
                .quality
                .as_ref()
                .and_then(|q| q.slicer.as_ref())
                .is_none_or(|s| s.idle(next))
            && n.slices.as_ref().is_none_or(|s| s.pending.is_none())
            && n.job.is_none()
            && n.paired_job.is_none()
            && n.camera_rife_job.is_none()
            && n.want.is_none()
            && !self.paired_engaged()
            && !self.neural_wants_own()
    }
    pub(super) fn paired_engaged(&self) -> bool {
        self.quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged)
    }

    pub fn camera_rife_ready(&self) -> bool {
        self.quality_neural.shared_rife.is_some()
            && self.quality_neural.camera_rife_failed.is_none()
    }

    pub fn camera_rife_no_coop(&self) -> bool {
        camera_rife::no_coop_mode(self.quality_coop)
    }

    pub fn camera_rife_last_was_sliced(&mut self) -> bool {
        std::mem::take(&mut self.quality_neural.camera_rife.last_was_sliced)
    }

    pub fn camera_rife_pan_report(&self) -> Option<camera_rife::PanReport> {
        self.quality_neural.camera_rife.pan_report()
    }

    pub fn camera_rife_engaged(&self) -> bool {
        self.quality_neural.camera_rife.engaged
    }

    pub fn camera_rife_preparing(&self) -> bool {
        self.quality_neural.camera_rife_job.is_some()
    }

    pub fn camera_rife_resolve_distinct_pair<'a>(
        &mut self,
        a: &'a Frame,
        upcoming: impl IntoIterator<Item = &'a Frame>,
    ) -> Option<(&'a Frame, &'a Frame)> {
        self.quality_neural
            .camera_rife
            .resolve_distinct_pair(a, upcoming)
    }

    /// Synthesizes and downloads raw 8-bit 4:2:0 bytes at `t` for `RPV_INTERP_DEBUG` dumps.
    pub fn camera_rife_dump_pair(
        &mut self,
        frame_a: &Frame,
        frame_b: &Frame,
        t: f32,
    ) -> Res<(Vec<u8>, u32, u32)> {
        let pair = (frame_a.identity(), frame_b.identity());
        if !self.camera_rife_can_synth(pair) {
            return Err("camera-rife pair not ready for dump".into());
        }
        let mem_props = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.pdev)
        };
        let mem_type = move |bits: u32, flags: vk::MemoryPropertyFlags| -> Res<u32> {
            mem_props
                .memory_types
                .iter()
                .enumerate()
                .take(mem_props.memory_type_count as usize)
                .find(|(i, mt)| (bits & (1 << i)) != 0 && mt.property_flags.contains(flags))
                .map(|(i, _)| i as u32)
                .ok_or_else(|| "no matching memory type".into())
        };
        let (slot, cb, fence) = unsafe { self.slice_begin()? };
        let dst_ten = false;
        let (shared_size, run_gen, finished_anchor, total_bytes, host_buf, host_mem, ptr) = {
            let shared = self
                .quality_neural
                .shared_rife
                .as_mut()
                .ok_or("missing shared rife")?;
            let cr = &mut self.quality_neural.camera_rife;
            let ep_a = cr.pair_a.as_ref().ok_or("missing pair_a")?.clone();
            let ep_b = cr.pair_b.as_ref().ok_or("missing pair_b")?.clone();
            let shared_size = shared.size;
            let (_, total_bytes) = rpv_nn::FrameOut::layout(shared_size, dst_ten);
            let device = self.device.clone();
            let res: Res<(u64, bool, vk::Buffer, vk::DeviceMemory, *mut u8)> = (|| unsafe {
                let run_gen = cr.generation;
                let mut finished_anchor = false;
                if cr.stage == camera_rife::PairStage::NeedFinishAnchor {
                    shared.rife.set_timestep_f32(0.5)?;
                    shared.rife.record_finish_anchor(run_gen, cb)?;
                    cr.stage = camera_rife::PairStage::Ready;
                    finished_anchor = true;
                }
                shared.rife.record_instant(run_gen, cb, t)?;
                let out_buf = if camera_rife::can_use_final_yuv(shared_size) {
                    let yuv_target = camera_rife::yuv_target_from_pair(&ep_a, Some(&ep_b), dst_ten);
                    shared.rife.record_final_yuv(run_gen, cb, &yuv_target)?;
                    shared.rife.output().0
                } else {
                    shared.rife.record_final_legacy(run_gen, cb)?;
                    if let Some(frame_out) = shared.frame_out.as_mut() {
                        frame_out.record(cb, dst_ten)?;
                        frame_out.buffer().0
                    } else {
                        shared.rife.output().0
                    }
                };
                let host_buf = device.create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(total_bytes)
                        .usage(vk::BufferUsageFlags::TRANSFER_DST),
                    None,
                )?;
                let req = device.get_buffer_memory_requirements(host_buf);
                let mem_idx = match mem_type(
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                ) {
                    Ok(i) => i,
                    Err(e) => {
                        device.destroy_buffer(host_buf, None);
                        return Err(e);
                    }
                };
                let host_mem = match device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(mem_idx),
                    None,
                ) {
                    Ok(m) => m,
                    Err(e) => {
                        device.destroy_buffer(host_buf, None);
                        return Err(e.into());
                    }
                };
                if let Err(e) = device.bind_buffer_memory(host_buf, host_mem, 0) {
                    device.destroy_buffer(host_buf, None);
                    device.free_memory(host_mem, None);
                    return Err(e.into());
                }
                let ptr = match device.map_memory(
                    host_mem,
                    0,
                    total_bytes,
                    vk::MemoryMapFlags::empty(),
                ) {
                    Ok(p) => p.cast::<u8>(),
                    Err(e) => {
                        device.destroy_buffer(host_buf, None);
                        device.free_memory(host_mem, None);
                        return Err(e.into());
                    }
                };
                let pre = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
                let post = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)];
                device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&pre),
                );
                device.cmd_copy_buffer(
                    cb,
                    out_buf,
                    host_buf,
                    &[vk::BufferCopy::default().size(total_bytes)],
                );
                device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&post),
                );
                Ok((run_gen, finished_anchor, host_buf, host_mem, ptr))
            })();
            match res {
                Ok((run_gen, finished_anchor, host_buf, host_mem, ptr)) => (
                    shared_size,
                    run_gen,
                    finished_anchor,
                    total_bytes,
                    host_buf,
                    host_mem,
                    ptr,
                ),
                Err(e) => {
                    unsafe {
                        let _ = device.end_command_buffer(cb);
                    }
                    return Err(e);
                }
            }
        };
        let mut waits = Vec::new();
        for f in [frame_a, frame_b] {
            if let Frame::Gpu(g) = f {
                waits.push(decode_wait(g));
            }
        }
        if let Err(e) = unsafe { self.slice_send(slot, cb, fence, &waits, SliceOwner::CameraRife) }
        {
            unsafe {
                self.device.unmap_memory(host_mem);
                self.device.destroy_buffer(host_buf, None);
                self.device.free_memory(host_mem, None);
            }
            return Err(e);
        }
        if finished_anchor && let Some(shared) = self.quality_neural.shared_rife.as_mut() {
            shared.rife.confirm(run_gen);
        }
        self.wait_slices();
        let [w, h] = shared_size;
        let (uv_off, _) = rpv_nn::FrameOut::layout(shared_size, dst_ten);
        let cw = w.div_ceil(2) as usize;
        let ch = h.div_ceil(2) as usize;
        let mut yuv420 = Vec::with_capacity((w as usize) * (h as usize) + cw * ch * 2);
        unsafe {
            let src = std::slice::from_raw_parts(ptr, total_bytes as usize);
            let y_len = (w as usize) * (h as usize);
            yuv420.extend_from_slice(&src[..y_len]);
            let uv = &src[uv_off as usize..];
            for i in 0..cw * ch {
                yuv420.push(uv[i * 2]);
            }
            for i in 0..cw * ch {
                yuv420.push(uv[i * 2 + 1]);
            }
            self.device.unmap_memory(host_mem);
            self.device.destroy_buffer(host_buf, None);
            self.device.free_memory(host_mem, None);
        }
        Ok((yuv420, w, h))
    }

    pub fn camera_rife_in_flight_pair(&self, pair: (u64, u64)) -> bool {
        let cr = &self.quality_neural.camera_rife;
        cr.matches_active_pair(pair)
            && matches!(
                cr.stage,
                camera_rife::PairStage::Detecting | camera_rife::PairStage::FinishingAnchor
            )
    }

    /// Bounded (<= 3 ms) wait for an in-flight `Detect`/`FinishingAnchor` slice matching `pair`
    /// so `Stride-1` pair boundaries do not drop a refresh to `late_pair`.
    pub fn camera_rife_wait_pending_pair(&mut self, pair: (u64, u64)) {
        let Some((slot, SliceOwner::CameraRife)) =
            self.quality_neural.slices.as_ref().and_then(|s| s.pending)
        else {
            return;
        };
        let cr = &self.quality_neural.camera_rife;
        if !cr.matches_active_pair(pair)
            || !matches!(
                cr.stage,
                camera_rife::PairStage::Detecting | camera_rife::PairStage::FinishingAnchor
            )
        {
            return;
        }
        let fence = self.quality_neural.slices.as_ref().unwrap().fences[slot];
        if unsafe { self.device.wait_for_fences(&[fence], true, 4_500_000) }.is_ok() {
            self.quality_neural.slices.as_mut().unwrap().pending = None;
            self.finish_slice(SliceOwner::CameraRife, self.present_id + 1, "wait_pair");
        }
    }

    pub fn camera_rife_has_cached_synth(&self, synth_id: u64) -> bool {
        self.quality_neural.camera_rife.last_drawn_synth_id == Some(synth_id)
            || self
                .quality_neural
                .camera_rife
                .synth_yuv
                .cached_views(synth_id)
                .is_some()
    }

    pub fn camera_rife_can_synth(&self, pair: (u64, u64)) -> bool {
        self.camera_rife_ready() && self.quality_neural.camera_rife.can_synth_pair(pair)
    }

    pub fn camera_rife_reset(&mut self) {
        let has_pending = self
            .quality_neural
            .slices
            .as_ref()
            .is_some_and(|s| matches!(s.pending, Some((_, SliceOwner::CameraRife))));
        if has_pending {
            self.wait_slices();
        }
        let shared = self.quality_neural.shared_rife.as_mut();
        self.quality_neural.camera_rife.reset_state(shared);
    }

    fn camera_rife_poll_job(&mut self) {
        let Some(job) = self.quality_neural.camera_rife_job.as_ref() else {
            return;
        };
        let got = match job.done.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the camera RIFE worker failed".into())
            }
        };
        let job = self.quality_neural.camera_rife_job.take().unwrap();
        let _ = job.thread.join();
        if job.stop.load(std::sync::atomic::Ordering::Relaxed)
            || Some(job.size) != self.quality_neural.camera_rife_size
        {
            return;
        }
        match got {
            Ok(shared) => {
                self.replace_shared_rife(Some(shared));
                self.quality_neural.camera_rife_failed = None;
            }
            Err(e) => {
                eprintln!("rpv: camera-rife off, {e}");
                self.quality_neural.camera_rife_failed =
                    Some(rpv::stats::EngineReason::classify(&e));
            }
        }
    }

    /// Pre-draw hook for `Mode::Camera`: manages `SharedRife` lifecycle (reusing across
    /// `Câmera ↔ Completa` at the same source size) and polls completed slices.
    pub fn camera_rife_pre_draw(
        &mut self,
        setting: rpv::interp::Mode,
        effective: rpv::interp::Mode,
        rife2x: bool,
        frame: &Frame,
    ) -> bool {
        self.quality_neural.interp_setting = setting;
        self.camera_rife_poll_job();
        self.poll_slices(self.present_id + 1, "pre");

        if effective != rpv::interp::Mode::Camera || rife2x {
            if self.quality_neural.camera_rife.engaged {
                if let Some(job) = &self.quality_neural.camera_rife_job {
                    job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.quality_neural.camera_rife.engaged = false;
                if self.paired_engaged() || rife2x || setting == rpv::interp::Mode::All {
                    // Retain `shared_rife` for `Completa` when same size.
                    let has_pending =
                        self.quality_neural.slices.as_ref().is_some_and(|s| {
                            matches!(s.pending, Some((_, SliceOwner::CameraRife)))
                        });
                    if has_pending {
                        self.wait_slices();
                    }
                    let shared = self.quality_neural.shared_rife.as_mut();
                    self.quality_neural.camera_rife.reset_state(shared);
                } else {
                    self.camera_rife_reset();
                    self.replace_shared_rife(None);
                    self.quality_neural.camera_rife_size = None;
                }
            }
            return false;
        }

        if !camera_rife::camera_rife_supported(self.quality_int8) {
            return false;
        }

        let size = [frame.width(), frame.height()];
        if self.quality_neural.camera_rife_size != Some(size) {
            if let Some(job) = &self.quality_neural.camera_rife_job {
                job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            self.camera_rife_reset();
            self.quality_neural.camera_rife_size = Some(size);
            self.quality_neural.camera_rife_failed = None;
            if self
                .quality_neural
                .shared_rife
                .as_ref()
                .is_some_and(|s| s.size != size)
            {
                self.replace_shared_rife(None);
            }
        }
        self.quality_neural.camera_rife.engaged = true;
        if self.quality_neural.camera_rife_failed.is_some() {
            return false;
        }
        if let Some(shared) = self.quality_neural.shared_rife.as_ref()
            && shared.size == size
        {
            return true;
        }
        if self.quality_neural.camera_rife_job.is_some()
            || self.quality_neural.paired_job.is_some()
            || self.quality_neural.job.is_some()
        {
            return true;
        }
        let Some(ctx) = self.decode_context.clone() else {
            return true;
        };
        let (Some(dir), Some(hash)) = (neural::models_dir(), neural::rife2x_hash()) else {
            self.quality_neural.camera_rife_failed = Some(rpv::stats::EngineReason::ModelMissing);
            return false;
        };
        let manifest = dir.join(neural::RIFE2X_MANIFEST);
        if !manifest.is_file() {
            self.quality_neural.camera_rife_failed = Some(rpv::stats::EngineReason::ModelMissing);
            return false;
        }
        let shared_bank = if self.quality_int8 {
            self.ensure_nn_bank().ok()
        } else {
            None
        };
        let (fma, int8, coop, coop_k_tile, coop_subgroup, storage16, has_memory_budget) = (
            self.quality_fma,
            self.quality_int8,
            self.quality_coop,
            self.quality_coop_k_tile,
            self.quality_coop_subgroup,
            self.quality_storage16,
            self.has_memory_budget,
        );
        let (tx, done) = std::sync::mpsc::channel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        match std::thread::Builder::new()
            .name("rpv-camera-rife-build".into())
            .spawn(move || {
                let owner: Arc<dyn DeviceOwner> = Arc::new(Owner {
                    ctx,
                    fma,
                    int8,
                    coop,
                    coop_k_tile,
                    coop_subgroup,
                    storage16,
                    has_memory_budget,
                });
                let _ = tx.send(camera_rife::build_shared_rife(
                    owner,
                    &manifest,
                    &hash,
                    size,
                    shared_bank,
                    &flag,
                ));
            }) {
            Ok(thread) => {
                self.quality_neural.camera_rife_job = Some(CameraRifeJob {
                    size,
                    done,
                    stop,
                    thread,
                });
            }
            Err(e) => {
                eprintln!("rpv: camera-rife off, no builder thread: {e}");
                self.quality_neural.camera_rife_failed =
                    Some(rpv::stats::EngineReason::classify(&e.to_string()));
                return false;
            }
        }
        true
    }

    /// Post-present arbiter for `Mode::Camera` (`RIFE-Canvas`): Priority 1 is `Restore`,
    /// Priority 2 is `CameraRife` (`PrimeA -> Detect -> FinishAnchor -> InstantHalf1`).
    /// Pumps pending `Restore2xAnime` slices on refreshes where `camera_rife` is engaged
    /// (so `draw_quality` deferred slice submission) but no distinct `(A, B)` pair exists
    /// in the lookahead queue (e.g., duplicate-frame runs or end-of-stream).
    pub fn camera_rife_pump_restore(&mut self) {
        let _new_picture = std::mem::take(&mut self.quality_neural.new_picture);
        let seq = self.present_id;
        self.poll_slices(seq, "post");
        if self
            .quality_neural
            .slices
            .as_ref()
            .is_some_and(|s| s.pending.is_some())
        {
            return;
        }
        let restoring = self
            .restore_quality()
            .and_then(|q| q.slicer.as_ref())
            .is_some();
        if restoring && self.quality_neural.camera_rife.engaged {
            self.start_ahead();
            if self
                .restore_quality()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(neural_slices::Scheduler::has_step)
            {
                unsafe { self.submit_slice_checked() };
            }
        }
    }

    fn try_submit_restore_finalize(
        &mut self,
        cand: &Frame,
        cand_ns: Option<i64>,
        protect_ids: [u64; 2],
        allow_gentle_cleanup: bool,
    ) -> bool {
        if self.pending_2x.is_some()
            || self.quality_neural.pending_restore_finalize.is_some()
            || self.lock_shift.is_some()
        {
            return false;
        }
        let cpu = matches!(cand, Frame::Cpu(_));
        let Some(q) = self.quality.as_ref() else {
            return false;
        };
        if q.saved_disabled || q.dual_slot_frame.is_some() || q.pipeline.shared_dual_slot(cpu) {
            return false;
        }
        if let Frame::Gpu(g) = cand {
            let done = unsafe { self.device.get_semaphore_counter_value(g.ready.0) }
                .is_ok_and(|v| v >= g.ready.1);
            if !done {
                return false;
            }
        }
        let raw = cand.identity();
        if let Some(s) = q.slicer.as_ref()
            && !s.finished(raw)
        {
            return false;
        }
        let Ok((base_key, _)) = self.inspect_quality_key(cand, 0, allow_gentle_cleanup) else {
            return false;
        };
        let (dst_slot, canvas) = {
            let q = self.quality.as_ref().unwrap();
            if base_key.requires_pipeline(q.pipeline.settings())
                || q.find_saved(&base_key, raw, raw, self.quality_options.grain)
                    .is_some()
            {
                return false;
            }
            let mut exclude = Vec::with_capacity(2);
            for pid in protect_ids {
                if let Some(idx) = q
                    .saved
                    .iter()
                    .position(|s| s.kept().is_some_and(|k| k.raw == pid))
                    && !exclude.contains(&idx)
                {
                    exclude.push(idx);
                }
            }
            (
                q.pick_saved_slot(raw, &exclude, true),
                base_key.settings.canvas,
            )
        };
        if !self.ensure_saved_slot(dst_slot, canvas) {
            return false;
        }
        let Ok((key, _, _)) =
            self.prepare_quality_key(cand, 0, allow_gentle_cleanup, cand_ns, false)
        else {
            return false;
        };
        if key.requires_pipeline(self.quality.as_ref().unwrap().pipeline.settings()) {
            return false;
        }
        // Leave `pipeline` on slot 2 after submitting: `set_slot` immediately flushes dirty params
        // to its target, and the next `draw_quality` waits `wait_slot_fence(f)` before calling it.
        self.quality.as_mut().unwrap().pipeline.set_slot(2);
        let Ok(r) = self.prepare_saved_restore(cand, raw, dst_slot, key, cand_ns, false) else {
            return false;
        };
        let submit_res: Res<()> = (|| unsafe {
            let (slot, cb, fence) = self.slice_begin()?;
            self.record_restore(cb, &r)?;
            let mut waits = Vec::new();
            if let Some(g) = &r.wait {
                waits.push(decode_wait(g));
            }
            self.slice_send(slot, cb, fence, &waits, SliceOwner::RestoreFinalize)?;
            Ok(())
        })();
        match submit_res {
            Ok(()) => {
                self.quality_neural.pending_restore_finalize = Some((r, cand_ns));
                true
            }
            Err(e) => {
                eprintln!("rpv: restore-finalize slice failed: {e}");
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn camera_rife_submit(
        &mut self,
        frame_a: &Frame,
        frame_b: &Frame,
        b_ns: i64,
        t_ns: i64,
        interval_ns: u64,
        next_t: Option<f32>,
        stride: u8,
        built_ago: Option<u64>,
        nearest: bool,
        is_cut: bool,
        next_a: Option<&Frame>,
        next_b: Option<&Frame>,
        allow_gentle_cleanup: bool,
        next_b_ns: Option<i64>,
    ) {
        let new_picture = std::mem::take(&mut self.quality_neural.new_picture);
        let seq = self.present_id;
        self.poll_slices(seq, "post");
        if self
            .quality_neural
            .slices
            .as_ref()
            .is_some_and(|s| s.pending.is_some())
        {
            return;
        }
        let restoring = self
            .restore_quality()
            .and_then(|q| q.slicer.as_ref())
            .is_some();
        if restoring && self.quality_neural.camera_rife.engaged {
            self.start_ahead();
            if self
                .restore_quality()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(neural_slices::Scheduler::has_step)
            {
                unsafe { self.submit_slice_checked() };
                return;
            }
            if new_picture {
                return;
            }
        }
        let cur_pair = (frame_a.identity(), frame_b.identity());
        if !new_picture && self.quality_neural.camera_rife.engaged {
            if self.try_submit_restore_finalize(
                frame_b,
                Some(b_ns),
                [cur_pair.0, cur_pair.1],
                allow_gentle_cleanup,
            ) {
                return;
            }
            let cur_decided = {
                let cr = &self.quality_neural.camera_rife;
                (cr.matches_active_pair(cur_pair) && cr.stage == camera_rife::PairStage::Ready)
                    || cr.checked_non_pan_b == Some(cur_pair.1)
            };
            if cur_decided
                && let Some(nb) = next_b
                && self.try_submit_restore_finalize(
                    nb,
                    next_b_ns,
                    [cur_pair.0, cur_pair.1],
                    allow_gentle_cleanup,
                )
            {
                return;
            }
        }
        if !self.quality_neural.camera_rife.engaged || !self.camera_rife_ready() {
            return;
        }
        if is_cut {
            self.quality_neural.camera_rife.detector.reset();
            self.quality_neural.camera_rife.primed_id = None;
            self.quality_neural.camera_rife.checked_non_pan_b = None;
            self.quality_neural.camera_rife.stage = camera_rife::PairStage::Idle;
            self.quality_neural.camera_rife.half1_done = None;
        }
        let next_pair_frames = next_a
            .zip(next_b)
            .filter(|(na, nb)| (na.identity(), nb.identity()) != cur_pair);
        let already_handed_over = next_pair_frames.is_some_and(|(na, nb)| {
            self.quality_neural
                .camera_rife
                .matches_active_pair((na.identity(), nb.identity()))
        });
        let (target_a, target_b) = if already_handed_over {
            next_pair_frames.unwrap()
        } else if self
            .quality_neural
            .camera_rife
            .matches_active_pair(cur_pair)
            && camera_rife::should_handover(
                self.quality_neural.camera_rife.last_est.is_pan,
                t_ns,
                interval_ns,
                b_ns,
                stride,
                built_ago,
                nearest,
            )
            && let Some((na, nb)) = next_pair_frames
        {
            (na, nb)
        } else {
            (frame_a, frame_b)
        };
        let target_pair = (target_a.identity(), target_b.identity());
        let cr = &self.quality_neural.camera_rife;
        let matches_active = cr.matches_active_pair(target_pair);
        let active_or_target = cr
            .active_pair()
            .filter(|_| matches_active)
            .unwrap_or(target_pair);
        let already_non_pan = cr.checked_non_pan_b == Some(target_pair.1);
        let want_prime_or_detect = !already_non_pan
            && (!matches_active
                || (cr.stage == camera_rife::PairStage::Idle
                    && cr
                        .last_pan
                        .is_none_or(|r| r.pair.map(|p| p.1) != Some(target_pair.1))));
        let want_finish =
            !want_prime_or_detect && cr.stage == camera_rife::PairStage::NeedFinishAnchor;
        let want_half1 = !want_prime_or_detect
            && !want_finish
            && cr.stage == camera_rife::PairStage::Ready
            && stride >= 2
            && next_t.is_some_and(|t| {
                !cr.half1_done
                    .is_some_and(|(p, tp)| p == active_or_target && (tp - t).abs() <= 0.03)
            });

        if !want_prime_or_detect && !want_finish && !want_half1 {
            return;
        }

        // Check decode readiness for GPU frames before submitting the slice.
        let need_prime = want_prime_or_detect
            && self.quality_neural.camera_rife.primed_id != Some(target_a.identity());
        if need_prime {
            if let Frame::Gpu(g) = target_a {
                let done = unsafe { self.device.get_semaphore_counter_value(g.ready.0) }
                    .is_ok_and(|v| v >= g.ready.1);
                if !done {
                    return;
                }
            }
        } else {
            for f in [target_a, target_b] {
                if let Frame::Gpu(g) = f {
                    let done = unsafe { self.device.get_semaphore_counter_value(g.ready.0) }
                        .is_ok_and(|v| v >= g.ready.1);
                    if !done {
                        return;
                    }
                }
            }
        }

        let res: Res<Option<(camera_rife::PendingSliceKind, u64, bool)>> = (|| {
            let (slot, cb, fence) = unsafe { self.slice_begin() }?;
            let device = self.device.clone();
            let mem_props = unsafe {
                self.instance
                    .get_physical_device_memory_properties(self.pdev)
            };
            let mem_type = move |bits: u32, flags: vk::MemoryPropertyFlags| -> Res<u32> {
                mem_props
                    .memory_types
                    .iter()
                    .enumerate()
                    .take(mem_props.memory_type_count as usize)
                    .find(|(i, mt)| (bits & (1 << i)) != 0 && mt.property_flags.contains(flags))
                    .map(|(i, _)| i as u32)
                    .ok_or_else(|| "no matching memory type".into())
            };
            let mut waits = Vec::new();
            let (kind, generation, needs_confirm) = {
                let shared = self
                    .quality_neural
                    .shared_rife
                    .as_mut()
                    .ok_or("missing shared rife")?;
                let cr = &mut self.quality_neural.camera_rife;
                if want_prime_or_detect {
                    let protect = cr.protect_ids();
                    let ep_a = unsafe {
                        camera_rife::resolve_pair_ep(
                            &device,
                            cb,
                            &mut cr.planar,
                            protect,
                            target_a,
                            mem_type,
                        )?
                    };
                    let need_prime = cr.primed_id != Some(ep_a.id);
                    if need_prime {
                        if let Some(g) = &ep_a.gpu {
                            waits.push(decode_wait(g));
                            cr.retained_gpu.push(g.clone());
                        }
                        shared
                            .rife
                            .set_color(ep_a.spec.matrix, ep_a.spec.full_range);
                        camera_rife::bind_rife_frame_in(
                            &mut shared.rife,
                            ep_a.views,
                            ep_a.layout,
                            ep_a.spec,
                            ep_a.is_cpu,
                        )?;
                        let (run_gen, steps) = shared.rife.push(true);
                        let push_end = steps.start + shared.rife.pair_steps().start;
                        unsafe {
                            shared
                                .rife
                                .record(run_gen, cb, steps.start..push_end, None)?;
                        }
                        cr.generation = run_gen;
                        cr.pair_a = Some(ep_a.clone());
                        cr.pair_b = None;
                        cr.stage = camera_rife::PairStage::Idle;
                        cr.half1_done = None;
                        (
                            camera_rife::PendingSliceKind::PrimeA { a_id: ep_a.id },
                            run_gen,
                            true,
                        )
                    } else {
                        let ep_b = unsafe {
                            camera_rife::resolve_pair_ep(
                                &device,
                                cb,
                                &mut cr.planar,
                                [Some(ep_a.id), Some(target_b.identity())],
                                target_b,
                                mem_type,
                            )?
                        };
                        if let Some(g) = &ep_b.gpu {
                            waits.push(decode_wait(g));
                            cr.retained_gpu.push(g.clone());
                        }
                        cr.ensure_coarse_buffer(&device, &shared.rife, mem_type)?;
                        cr.active_coarse_size = shared.rife.coarse_flow_size();
                        cr.active_internal_size = shared.rife.internal_size();
                        shared
                            .rife
                            .set_color(ep_b.spec.matrix, ep_b.spec.full_range);
                        camera_rife::bind_rife_frame_in(
                            &mut shared.rife,
                            ep_b.views,
                            ep_b.layout,
                            ep_b.spec,
                            ep_b.is_cpu,
                        )?;
                        let (run_gen, _) = shared.rife.push(false);
                        let switch_ns = if nearest {
                            b_ns.saturating_sub((interval_ns / 2) as i64)
                        } else {
                            b_ns
                        };
                        let last_before_switch = target_pair == cur_pair
                            || t_ns.saturating_add(interval_ns as i64) >= switch_ns;
                        let bundle = !camera_rife::no_coop_mode(self.quality_coop)
                            && cr.last_est.is_pan
                            && (stride == 1 || last_before_switch);
                        unsafe {
                            shared.rife.record_detect(run_gen, cb)?;
                            cr.record_coarse_copy(&device, cb, &shared.rife)?;
                            if bundle {
                                shared.rife.set_pan_params(rpv_nn::RifePanParams {
                                    h_cam: cr.last_est.h_cam,
                                    sigma_bg: -1.0,
                                    var_b_grain: cr.var_b_grain,
                                });
                                shared.rife.set_timestep_f32(0.5)?;
                                shared.rife.record_finish_anchor(run_gen, cb)?;
                            }
                        }
                        cr.generation = run_gen;
                        cr.pair_a = Some(ep_a);
                        cr.pair_b = Some(ep_b);
                        cr.stage = camera_rife::PairStage::Detecting;
                        cr.half1_done = None;
                        (
                            camera_rife::PendingSliceKind::Detect {
                                pair: target_pair,
                                bundled_anchor: bundle,
                            },
                            run_gen,
                            true,
                        )
                    }
                } else if want_finish {
                    let active = cr.active_pair().unwrap_or(target_pair);
                    let run_gen = cr.generation;
                    shared.rife.set_timestep_f32(0.5)?;
                    unsafe {
                        shared.rife.record_finish_anchor(run_gen, cb)?;
                    }
                    cr.stage = camera_rife::PairStage::FinishingAnchor;
                    (
                        camera_rife::PendingSliceKind::FinishAnchor { pair: active },
                        run_gen,
                        true,
                    )
                } else {
                    let active = cr.active_pair().unwrap_or(target_pair);
                    let t = next_t.unwrap();
                    let run_gen = cr.generation;
                    let (half1, _) = shared.rife.instant_flow_split_steps();
                    unsafe {
                        shared.rife.record_instant_range(run_gen, cb, t, half1)?;
                    }
                    (
                        camera_rife::PendingSliceKind::InstantHalf1 { pair: active, t },
                        run_gen,
                        false,
                    )
                }
            };
            unsafe { self.slice_send(slot, cb, fence, &waits, SliceOwner::CameraRife)? };
            Ok(Some((kind, generation, needs_confirm)))
        })();

        match res {
            Ok(Some((kind, generation, needs_confirm))) => {
                if needs_confirm && let Some(shared) = self.quality_neural.shared_rife.as_mut() {
                    shared.rife.confirm(generation);
                }
                self.quality_neural.camera_rife.pending_slice = Some(kind);
            }
            Ok(None) => {}
            Err(e) => {
                if let Some(shared) = self.quality_neural.shared_rife.as_mut() {
                    shared.rife.abandon();
                }
                self.quality_neural.camera_rife.planar.invalidate_all();
                eprintln!("rpv: camera-rife slice failed: {e}");
                self.quality_neural.camera_rife_failed =
                    Some(rpv::stats::EngineReason::classify(&e.to_string()));
            }
        }
    }

    /// Synthesizes a `Target::Video` output frame for the classic/rotated `video.wgsl` path.
    pub(super) unsafe fn camera_rife_synth_target_video(
        &mut self,
        cb: vk::CommandBuffer,
        cs: &rpv::interp::CameraRifeSynth,
        frame_a: &Frame,
        frame_b: &Frame,
    ) -> Res<([vk::ImageView; 3], bool, camera_rife::RifeSrcSpec)> {
        let device = self.device.clone();
        let mem_props = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.pdev)
        };
        let mem_type = move |bits: u32, flags: vk::MemoryPropertyFlags| -> Res<u32> {
            mem_props
                .memory_types
                .iter()
                .enumerate()
                .take(mem_props.memory_type_count as usize)
                .find(|(i, mt)| (bits & (1 << i)) != 0 && mt.property_flags.contains(flags))
                .map(|(i, _)| i as u32)
                .ok_or_else(|| "no matching memory type".into())
        };
        let shared = self
            .quality_neural
            .shared_rife
            .as_mut()
            .ok_or("missing shared rife")?;
        let cr = &mut self.quality_neural.camera_rife;
        if let Some((views, ten)) = cr.synth_yuv.cached_views(cs.id) {
            return Ok((views, ten, camera_rife::frame_spec(frame_a)));
        }
        let pair = (frame_a.identity(), frame_b.identity());
        if !cr.matches_active_pair(pair) {
            return Err("camera-rife pair mismatch".into());
        }
        let ep_a = cr.pair_a.as_ref().ok_or("missing pair_a")?.clone();
        let ep_b = cr.pair_b.as_ref().ok_or("missing pair_b")?.clone();
        let dst_ten = ep_a.spec.bit_depth >= 10;
        let spec = ep_a.spec;
        let run_gen = cr.generation;
        unsafe {
            if let Some((p, t_pred)) = cr.half1_done.take()
                && Some(p) == cr.active_pair()
                && (t_pred - cs.t).abs() <= 0.03
            {
                let (_, half2) = shared.rife.instant_flow_split_steps();
                shared
                    .rife
                    .record_instant_range(run_gen, cb, t_pred, half2)?;
            } else {
                shared.rife.record_instant(run_gen, cb, cs.t)?;
            }
        }
        let out_buf = if camera_rife::can_use_final_yuv(shared.size) {
            let yuv_target = camera_rife::yuv_target_from_pair(&ep_a, Some(&ep_b), dst_ten);
            unsafe {
                shared.rife.record_final_yuv(run_gen, cb, &yuv_target)?;
            }
            shared.rife.output().0
        } else {
            unsafe {
                shared.rife.record_final_legacy(run_gen, cb)?;
            }
            if let Some(frame_out) = shared.frame_out.as_mut() {
                unsafe {
                    frame_out.record(cb, dst_ten)?;
                }
                frame_out.buffer().0
            } else {
                shared.rife.output().0
            }
        };
        let views = unsafe {
            cr.synth_yuv.record_copy_from_out(
                &device,
                cb,
                out_buf,
                shared.size,
                dst_ten,
                cs.id,
                mem_type,
            )?
        };
        cr.last_drawn_synth_id = Some(cs.id);
        Ok((views, dst_ten, spec))
    }
    /// Starts the network on the prepared next frame when the scheduler wants one: its planes go
    /// to the next frame's own upload (or its views are bound), once. A GPU frame whose decode
    /// has not completed waits for a later refresh; presentation never waits for it.
    fn start_ahead(&mut self) {
        if self.quality_neural.slices.as_ref().is_some_and(|s| {
            s.pending.is_some_and(|(_, owner)| {
                matches!(owner, SliceOwner::Restore | SliceOwner::RestoreFinalize)
            })
        }) {
            return;
        }
        let warming_2x = self.pending_2x.is_some();
        let Some(q) = self.pending_2x.as_mut().or(self.quality.as_mut()) else {
            return;
        };
        let (Some(s), Some(n)) = (q.slicer.as_mut(), self.quality_neural.next.as_ref()) else {
            return;
        };
        // A warming `pending_2x` scheduler has never had `show()` called, so `wants()`/`wants_own()`
        // are false and `follow()` would drop completed output; start the first slice once idle.
        let wants = if warming_2x {
            s.tracked_id().is_none()
        } else {
            s.follow(n.id);
            if n.own {
                s.wants_own(n.id)
            } else {
                s.wants(n.id)
            }
        };
        if !wants {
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
        let began = unsafe { q.pipeline.sliced_begin(input) };
        let n = self.quality_neural.next.take().unwrap();
        let Next {
            id,
            raw,
            cpu,
            gpu,
            own: _,
        } = n;
        self.quality_neural.recycle_next_cpu_scratch(cpu);
        match began {
            Ok(_) => {
                s.begin(id, rpv_core::clock::monotonic_ns());
                q.begun = match (&gpu, raw) {
                    (Some(Frame::Gpu(g)), Some(raw)) => Some((g.clone(), raw)),
                    _ => None,
                };
                q.lease = gpu;
                q.lease_armed = false;
            }
            // The picture is shown classic when its turn comes.
            Err(e) => neural::say_once(format!("a picture could not be restored ahead: {e}")),
        }
    }
    /// Draws each source frame gets at the current refresh, frame rate and pacing
    /// ([`neural_slices::frame_draws`]) and the time between presents
    /// ([`neural_slices::present_interval_ns`]). A change cuts the plan in use anew, with no
    /// rebuild and no measurement; when no cut fits, the next decision leaves it for the
    /// candidate that fits.
    pub fn set_frame_draws(&mut self, draws: Option<u32>, present_ns: Option<u64>) {
        let n = &mut self.quality_neural;
        if (n.frame_draws, n.present_ns) == (draws, present_ns) {
            return;
        }
        (n.frame_draws, n.present_ns) = (draws, present_ns);
        self.sync_unified_cuts();
    }
    /// Whether the file's background scan is over (answered, failed or never started).
    pub fn set_scan_over(&mut self, over: bool) {
        self.quality_neural.scan_over = over;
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
    pub fn set_anime_shelf(&mut self, shelf: bool) {
        self.quality_anime_shelf = shelf;
    }

    /// Applies image-quality and restoration options in place without tearing down the Vulkan
    /// device, audio stream, or demuxer. Waits for work that uses the active graph before the
    /// next frame builds the passes needed for the new mode.
    pub fn apply_image_options(
        &mut self,
        requested: bool,
        opts: rpv::image_quality::Options,
    ) -> Res<()> {
        let started = std::time::Instant::now();
        let new_off = rpv::stats::quality_off(
            requested,
            self.decode_context.is_some(),
            self.quality_float_ok,
        );
        let new_enabled = new_off.is_none();
        let was_enabled = self.quality_enabled;
        let old_neural = self.quality_options.neural;
        let old_edge = self.quality_options.edge_upscale;

        if was_enabled && new_enabled && self.quality_neural.paired.is_none() {
            // Presentation and slice slots retain the restoration graphs; the decode and
            // motion queues and plan workers own separate resources.
            self.wait_all_fences()?;
            self.wait_slices_with(true)?;
        } else {
            self.wait_slices();
            self.wait_idle()?;
        }

        if was_enabled && !new_enabled {
            self.restore_hdr()?;
            self.paired_event(neural_slices::PairedEvent::QualityOff);
        }
        if !was_enabled && new_enabled {
            // Leaving compatibility renderer: free its staging/output buffers immediately.
            self.destroy_video();
        }
        if was_enabled != new_enabled {
            self.hdr_support_cache.invalidate();
        }

        // Preserve active HDR target when staying on the float path; `restore_hdr()` already
        // reset `surface_state.config.target` to SDR when turning quality off.
        let target = self.surface_state.config.target;
        self.quality_requested = requested;
        self.quality_enabled = new_enabled;
        self.quality_rotated = false;
        self.quality_off = new_off;
        self.quality_options = rpv::image_quality::Options { target, ..opts };

        // Preserve the live graph when staying on the float path without changing neural/edge;
        // `draw_quality` reuses it if `Settings` match and rebuilds automatically if not.
        let keep_quality = was_enabled
            && new_enabled
            && old_neural == opts.neural
            && old_edge == opts.edge_upscale
            && self.quality_neural.paired.is_none()
            && self.quality.is_some();
        if let Some(q) = self.quality.as_mut().filter(|_| keep_quality) {
            q.cache.invalidate();
            for slot in &mut q.saved {
                slot.invalidate();
            }
            q.saved_overlay = None;
            q.encoded_id = None;
            q.last_synth_id = None;
            self.pending_2x.take();
        } else {
            if let Some(s) = self.quality.as_ref().and_then(|q| q.slicer.as_ref()) {
                let (done, late) = s.counts();
                self.quality_neural.base.0 += done;
                self.quality_neural.base.1 += late;
            }
            self.quality.take();
            self.pending_2x.take();
        }
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.discard_prepared();
        if old_edge != opts.edge_upscale {
            self.quality_edge_blocked = None;
        }

        // Switching to or from Auto changes the source of the content verdict.
        if (old_neural == NeuralKey::Auto) != (opts.neural == NeuralKey::Auto) {
            self.quality_neural.content.reset();
        }
        if !new_enabled || opts.neural == NeuralKey::Off {
            self.quality_neural.cancel_plan();
            self.quality_neural.plans = None;
            self.quality_neural.costs.clear();
            self.quality_neural.cuts.clear();
            self.quality_neural.cost_entry = None;
            self.quality_neural.want = None;
            self.quality_neural.off = None;
            self.quality_neural.skipped = None;
            self.quality_neural.decided = None;
            self.quality_neural.restoration = None;
            self.quality_neural.restoration_net = None;
            self.quality_neural.unified_logged = None;
            if old_neural != opts.neural {
                self.quality_neural.paired_aside = false;
                self.quality_neural.paired_turned = false;
                self.quality_neural.paired_said = false;
                self.quality_neural.paired_co_refused = false;
            }
        } else {
            if self.quality_neural.models.is_none() {
                self.quality_neural.models = Some(neural::load_in_background());
            }
            if old_neural != opts.neural {
                self.quality_neural.cancel_plan();
                self.quality_neural.paired_aside = false;
                self.quality_neural.paired_turned = false;
                self.quality_neural.paired_said = false;
                self.quality_neural.paired_co_refused = false;
            }
            self.quality_neural.off = None;
            self.quality_neural.skipped = None;
            self.quality_neural.decided = None;
            self.quality_neural.restoration = None;
            self.quality_neural.restoration_net = None;
            self.quality_neural.unified_logged = None;
        }

        self.ensure_osd_format()?;
        if let Err(e) = self.ensure_subtitle_format() {
            eprintln!("rpv: subtitle pipeline format: {e}");
        }
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.must_present = true;
        self.video_pts = None;
        if let Some(p) = &mut self.profile {
            p.forget_cost();
        }
        eprintln!(
            "rpv: image-mode switch {:.1} ms enabled={} deband={} clean={} dering={} neural={:?}",
            started.elapsed().as_secs_f64() * 1e3,
            self.quality_enabled,
            self.quality_options.deband,
            self.quality_options.clean,
            self.quality_options.dering,
            self.quality_options.neural,
        );
        Ok(())
    }

    fn release_paired_for_oom(&mut self) {
        eprintln!("rpv: VRAM OOM — releasing RIFE (Completa -> Câmera) to keep image restoration");
        self.wait_slices();
        self.paired_event(neural_slices::PairedEvent::QualityOff);
        if let Some(job) = self.quality_neural.paired_job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
        }
        self.quality_neural.paired_refused = Some(rpv::stats::EngineReason::OutOfMemory);
        self.quality_neural.paired_co_refused = true;
    }

    fn release_neural_for_oom(&mut self, wanted: Option<Net>, extent: [u32; 2], canvas: [u32; 2]) {
        eprintln!(
            "rpv: VRAM OOM — releasing neural restoration plan at {}x{}, keeping classic restoration",
            extent[0], extent[1]
        );
        self.wait_slices();
        self.pending_2x.take();
        self.quality_neural.cancel_plan();
        if let Some(job) = self.quality_neural.job.take() {
            job.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = job.thread.join();
            drop(job.done);
        }
        for net in [
            wanted,
            self.quality_neural.plans.as_ref().map(|(n, ..)| *n),
            self.quality_neural.decided.map(|(n, _)| n),
        ]
        .into_iter()
        .flatten()
        {
            self.quality_neural.note_no_room(net, extent, canvas);
        }
        self.quality_neural.plans = None;
        self.quality_neural.prepared = None;
        self.quality_neural.costs.clear();
        self.quality_neural.cuts.clear();
        self.quality_neural.cost_entry = None;
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.decided = None;
        self.quality_neural.restoration = Some(false);
        self.quality_neural.restoration_net = None;
    }

    fn quality_fallback(
        &mut self,
        error: rpv_image_vk::Error,
        frame: &Frame,
        overlay: Option<&[u32]>,
    ) -> Res<Vec<Row>> {
        if is_fatal_quality_error(&error) {
            return Err(Box::new(error));
        }
        let _ = self.wait_all_fences();
        if is_oom(&error) {
            let has_paired =
                self.quality_neural.paired.is_some() || self.quality_neural.paired_job.is_some();
            let has_neural = self.quality_neural.plans.is_some()
                || self.quality_neural.job.is_some()
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.pipeline.settings().neural);
            match next_oom_step(has_paired, has_neural) {
                OomStep::DropPaired => {
                    self.release_paired_for_oom();
                    return self.draw_video(frame, overlay, false);
                }
                OomStep::DropNeural => {
                    let wanted = self
                        .quality_neural
                        .decided
                        .map(|(n, _)| n)
                        .or_else(|| self.quality_neural.plans.as_ref().map(|(n, ..)| *n));
                    let canvas = [self.sc.extent.width, self.sc.extent.height];
                    self.release_neural_for_oom(wanted, [frame.width(), frame.height()], canvas);
                    self.quality.take();
                    return self.draw_video(frame, overlay, false);
                }
                OomStep::CompatibilityFallback => {}
            }
        }
        self.restore_hdr()?;
        eprintln!("rpv: image-quality unsupported: {error}; using compatibility renderer");
        self.wait_slices();
        self.paired_event(neural_slices::PairedEvent::QualityOff);
        self.quality.take();
        self.pending_2x.take();
        self.quality_neural.cancel_plan();
        self.quality_neural.plans = None;
        self.quality_neural.prepared = None;
        self.quality_neural.costs.clear();
        self.quality_neural.cuts.clear();
        self.quality_neural.cost_entry = None;
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.decided = None;
        self.quality_neural.restoration = None;
        self.quality_neural.restoration_net = None;
        self.quality_enabled = false;
        self.quality_off = Some(rpv::stats::QualityOff::Failed(
            rpv::stats::EngineReason::classify(&error.to_string()),
        ));
        if self.subtitles.is_some() {
            let _ = self.ensure_subtitle_format();
        } else {
            self.subtitles = self.create_subtitles().ok();
        }
        if self.osd.is_some() {
            self.ensure_osd_format()?;
        } else {
            self.osd = Some(self.create_osd()?);
        }
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.video_pts = None;
        self.draw_video(frame, overlay, false)
    }
    fn create_saved_canvas(&self, extent: [u32; 2], format: vk::Format) -> Res<SavedCanvas> {
        unsafe {
            let image = self.device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: extent[0],
                        height: extent[1],
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = self.device.get_image_memory_requirements(image);
            let memory = match self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .and_then(|ty| {
                    Ok(self.device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(ty),
                        None,
                    )?)
                }) {
                Ok(m) => m,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    return Err(e);
                }
            };
            let view = (|| -> Res<vk::ImageView> {
                self.device.bind_image_memory(image, memory, 0)?;
                Ok(self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(COLOR_RANGE),
                    None,
                )?)
            })();
            let view = match view {
                Ok(v) => v,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    self.device.free_memory(memory, None);
                    return Err(e);
                }
            };
            Ok(SavedCanvas {
                device: self.device.clone(),
                image,
                view,
                memory,
                extent,
                format,
                initialized: false,
            })
        }
    }
    /// Allocates or resizes pre-OSD slot `slot` to `extent` and `linear_format`; disables saving cleanly on OOM.
    fn ensure_saved_slot(&mut self, slot: usize, extent: [u32; 2]) -> bool {
        let (needs, format) = {
            let Some(q) = self.quality.as_ref() else {
                return false;
            };
            if q.saved_disabled {
                return false;
            }
            let format = q.pipeline.linear_format();
            let needs = q.saved[slot]
                .canvas
                .as_ref()
                .is_none_or(|c| c.extent != extent || c.format != format);
            (needs, format)
        };
        if !needs {
            return true;
        }
        let _ = self.wait_all_fences();
        self.wait_pending_restore_finalize();
        if let Some(q) = self.quality.as_mut() {
            q.saved[slot].invalidate();
            q.saved[slot].canvas = None;
        }
        match self.create_saved_canvas(extent, format) {
            Ok(canvas) => {
                if let Some(q) = self.quality.as_mut() {
                    q.saved[slot].canvas = Some(canvas);
                }
                true
            }
            Err(_) => {
                if let Some(q) = self.quality.as_mut() {
                    q.saved_disabled = true;
                    for s in &mut q.saved {
                        s.invalidate();
                        s.canvas = None;
                    }
                }
                false
            }
        }
    }
    /// Records an exact `R32G32B32A32_SFLOAT` image copy from `src` to `dst` in `cb`.
    unsafe fn record_copy_canvas(
        &self,
        cb: vk::CommandBuffer,
        src: vk::Image,
        src_old_layout: vk::ImageLayout,
        dst: vk::Image,
        dst_old_layout: vk::ImageLayout,
        extent: [u32; 2],
    ) {
        unsafe {
            barrier(
                &self.device,
                cb,
                src,
                (
                    src_old_layout,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
            );
            barrier(
                &self.device,
                cb,
                dst,
                (
                    dst_old_layout,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
            );
            let region = [vk::ImageCopy::default()
                .src_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .dst_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })];
            self.device.cmd_copy_image(
                cb,
                src,
                vk::ImageLayout::GENERAL,
                dst,
                vk::ImageLayout::GENERAL,
                &region,
            );
            barrier(
                &self.device,
                cb,
                dst,
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
            );
            barrier(
                &self.device,
                cb,
                src,
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
            );
        }
    }
    /// Pure read-only lookup of the active restoration network for `key` (zero side effects).
    fn peek_neural_net(&self, key: &Key) -> Option<Net> {
        peek_active_net(
            self.quality_options.neural,
            self.quality_neural.plans.as_ref().map(|(n, e, _)| (*n, *e)),
            self.quality_neural.decided,
            key.settings.source.visible,
            key.settings.source.extent,
            key.settings.canvas,
            self.quality_edge_blocked,
            &self.quality_neural.no_room,
            &self.quality_neural.refused,
            &self.quality_neural.slow,
        )
    }
    /// Computes a key for `frame` purely without mutating ramps, latches or neural state.
    fn inspect_quality_key(
        &self,
        frame: &Frame,
        overlay_token: u64,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<(Key, Option<Net>)> {
        let mut key = image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            overlay_token,
            self.quality_options,
        )?;
        key.set_upscaled_master(self.quality_upscaled_master);
        key.restrict_gentle_cleanup(allow_gentle_cleanup);
        key.shift = self.lock_shift.unwrap_or_default();
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let wanted_net = self.peek_neural_net(&key);
        key.set_neural(wanted_net.is_some(), wanted_net.is_some_and(Net::is_2x));
        key.settings.linear_fp16 =
            self.quality_float16 && !matches!(key.settings.color.transfer, 16 | 18);
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        key.grain_floor = if self.quality_options.grain_guard {
            self.quality_grain_floor
        } else {
            [0.0; 8]
        };
        Ok((key, wanted_net))
    }
    pub(super) fn prepare_quality_start(
        &mut self,
        frame: &Frame,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<()> {
        let (mut key, net) = self.inspect_quality_key(frame, 0, allow_gentle_cleanup)?;
        if self
            .quality
            .as_ref()
            .is_some_and(|q| !key.requires_pipeline(q.pipeline.settings()))
        {
            return Ok(());
        }
        let upload = match frame {
            Frame::Cpu(frame) => image_quality::canonical_len(frame)?,
            Frame::Gpu(_) => 0,
        };
        self.rebuild_quality_for(&mut key, net, upload)
    }
    /// Computes a full key for `frame`, advancing compression/grain ramps in display order.
    fn prepare_quality_key(
        &mut self,
        frame: &Frame,
        overlay_token: u64,
        allow_gentle_cleanup: bool,
        source_ns: Option<i64>,
        reset_peak: bool,
    ) -> ImageResult<(Key, Option<Net>, Option<i64>)> {
        let mut key = image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            overlay_token,
            self.quality_options,
        )?;
        key.set_upscaled_master(self.quality_upscaled_master);
        key.restrict_gentle_cleanup(allow_gentle_cleanup);
        key.shift = self.lock_shift.unwrap_or_default();
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let wanted_net = self.update_quality_key(&mut key, source_ns, reset_peak, false);
        key.settings.linear_fp16 =
            self.quality_float16 && !matches!(key.settings.color.transfer, 16 | 18);
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        key.grain_floor = if self.quality_options.grain_guard {
            self.quality_grain_floor
        } else {
            [0.0; 8]
        };
        Ok((key, wanted_net, source_ns))
    }
    // A dual draw already checked both keys against one pipeline. Advance grain and the next
    // neural decision without changing the pipeline selected for either endpoint.
    fn update_quality_key(
        &mut self,
        key: &mut Key,
        source_ns: Option<i64>,
        reset_peak: bool,
        pipeline_selected: bool,
    ) -> Option<Net> {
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
        let wanted_net = self.neural_net(key, loss);
        apply_neural_decision(key, wanted_net, pipeline_selected);
        wanted_net
    }
    /// Starts warming up a sliced 2x `Quality` pipeline behind an active classic pipeline.
    fn try_start_pending_2x(&mut self, key: &Key, wanted_net: Option<Net>, frame: &Frame) {
        let Some(ctx) = self.decode_context.clone() else {
            return;
        };
        let Some(net) = wanted_net.filter(|_| key.settings.neural && key.settings.edge) else {
            return;
        };
        let Some(plan) = self.neural_plan(net, key.settings.source.extent) else {
            return;
        };
        let upload = match frame {
            Frame::Cpu(f) => image_quality::canonical_len(f).unwrap_or(0).max(4),
            Frame::Gpu(_) => 4,
        };
        let prepared = self
            .quality_neural
            .prepared
            .take()
            .filter(|s| s.settings() == &key.settings)
            .or_else(|| self.quality_neural.take_cached_shaders(&key.settings));
        if let Ok(mut q) = Quality::new(
            ctx,
            key,
            upload,
            self.quality_fma,
            self.quality_int8,
            self.quality_coop,
            self.quality_coop_k_tile,
            self.quality_coop_subgroup,
            self.quality_storage16,
            self.has_memory_budget,
            Some((net, plan)),
            prepared,
        ) && q.pipeline.sliced_is_ping_pong()
        {
            q.pipeline.sliced_start_before_first_draw();
            self.quality_neural
                .cache_prepared_shaders(q.pipeline.prepared_shaders());
            q.pipeline.set_slot(self.frame);
            self.pending_2x = Some(q);
        }
    }
    /// Swaps a warmed `pending_2x` pipeline into `self.quality` once its first neural frame is ready.
    fn promote_pending_2x(&mut self) -> ImageResult<()> {
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        self.wait_slices();
        let Some(mut warm) = self.pending_2x.take() else {
            return Ok(());
        };
        if let Some(ready_id) = warm.slicer.as_ref().and_then(|s| s.finished_ids()[1]) {
            let adopted = warm.pipeline.sliced_adopt_ready(ready_id);
            debug_assert!(adopted);
        }
        warm.pipeline.set_slot(self.frame);
        self.quality = Some(warm);
        self.ensure_osd_format()
            .map_err(|_| rpv_image_vk::Error::Invalid("osd pipeline format"))?;
        if let Err(e) = self.ensure_subtitle_format() {
            eprintln!("rpv: subtitle pipeline format: {e}");
        }
        Ok(())
    }
    /// Tight canonical CPU upload byte length for `frame` (`0` for GPU frames).
    fn frame_upload_len(frame: &Frame) -> ImageResult<u64> {
        match frame {
            Frame::Cpu(f) => image_quality::canonical_len(f),
            Frame::Gpu(_) => Ok(0),
        }
    }

    /// Replaces or builds `self.quality` for `key` after waiting for any slice in flight.
    fn rebuild_quality_for(
        &mut self,
        key: &mut Key,
        wanted_net: Option<Net>,
        bytes_len: u64,
    ) -> ImageResult<()> {
        let Some(ctx) = self.decode_context.clone() else {
            return Err(rpv_image_vk::Error::Invalid(
                "owned device context unavailable",
            ));
        };
        let fma_enabled = self.quality_fma;
        let int8_enabled = self.quality_int8;
        let coop_enabled = self.quality_coop;
        let coop_k_tile = self.quality_coop_k_tile;
        let coop_subgroup = self.quality_coop_subgroup;
        let has_memory_budget = self.has_memory_budget;
        let upload = bytes_len.max(4);
        let mut net = match wanted_net.filter(|_| key.settings.neural) {
            Some(n) => {
                let plan = self.neural_plan(n, key.settings.source.extent);
                if plan.is_none() {
                    key.set_neural(false, false);
                }
                plan.map(|plan| (n, plan))
            }
            None => None,
        };
        if let Some(s) = self.quality.as_ref().and_then(|q| q.slicer.as_ref()) {
            let (done, late) = s.counts();
            self.quality_neural.base.0 += done;
            self.quality_neural.base.1 += late;
        }
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        self.wait_slices();
        self.pending_2x.take();
        let (old_source, began) = (
            self.quality.as_ref().map(|q| q.pipeline.settings().source),
            std::time::Instant::now(),
        );
        let mut prepared = self
            .quality_neural
            .prepared
            .take()
            .filter(|s| s.settings() == &key.settings)
            .or_else(|| self.quality_neural.take_cached_shaders(&key.settings));
        let built = loop {
            let attempt = build_settled(
                key,
                wanted_net,
                &mut self.quality_neural.no_room,
                &mut self.quality_edge_blocked,
                is_fatal_quality_error,
                |k, with_net| {
                    replace_completed(&mut self.quality, is_oom, || {
                        Quality::new(
                            ctx.clone(),
                            k,
                            upload,
                            fma_enabled,
                            int8_enabled,
                            coop_enabled,
                            coop_k_tile,
                            coop_subgroup,
                            self.quality_storage16,
                            has_memory_budget,
                            net.clone().filter(|_| with_net),
                            prepared.take().filter(|s| s.settings() == &k.settings),
                        )
                    })
                },
            );
            match attempt {
                Err(ref e) if is_oom(e) => {
                    let has_paired = self.quality_neural.paired.is_some()
                        || self.quality_neural.paired_job.is_some();
                    let has_neural = net.is_some()
                        || self.quality_neural.plans.is_some()
                        || self.quality_neural.job.is_some()
                        || key.settings.neural;
                    match next_oom_step(has_paired, has_neural) {
                        OomStep::DropPaired => {
                            self.release_paired_for_oom();
                            continue;
                        }
                        OomStep::DropNeural => {
                            net = None;
                            prepared = None;
                            self.release_neural_for_oom(
                                wanted_net,
                                key.settings.source.extent,
                                key.settings.canvas,
                            );
                            key.set_neural(false, false);
                            continue;
                        }
                        OomStep::CompatibilityFallback => break attempt,
                    }
                }
                other => break other,
            }
        };
        if let Some(p) = &mut self.profile {
            p.forget_cost();
        }
        if built.is_ok() {
            if let Some(q) = self.quality.as_mut() {
                q.pipeline.set_slot(self.frame);
                self.quality_neural
                    .cache_prepared_shaders(q.pipeline.prepared_shaders());
            }
            self.ensure_osd_format()
                .map_err(|_| rpv_image_vk::Error::Invalid("osd pipeline format"))?;
            if let Err(e) = self.ensure_subtitle_format() {
                eprintln!("rpv: subtitle pipeline format: {e}");
            }
            trace(
                self.present_id + 1,
                format_args!(
                    "pipeline {:.1} ms from {old_source:?} to {:?}",
                    began.elapsed().as_secs_f64() * 1e3,
                    key.settings.source
                ),
            );
        }
        built
    }
    /// Prepares `q.pipeline` and `slicer` to restore `frame` (`key`) on the GPU.
    /// Returns `(adopt_id, uploaded_bytes, gpu_wait)`.
    fn prepare_restore_endpoint(
        &mut self,
        frame: &Frame,
        key: &Key,
        same_picture: bool,
        source_ns: Option<i64>,
        reset_peak: bool,
        allow_slicer_show: bool,
    ) -> ImageResult<(Option<u64>, u64, Option<rpv_vkvideo::GpuFrame>)> {
        let is_cpu = !same_picture && matches!(frame, Frame::Cpu(_));
        if self
            .quality
            .as_ref()
            .is_some_and(|q| q.pipeline.shared_slot_buffers(is_cpu))
        {
            self.wait_all_fences()
                .map_err(rpv_image_vk::Error::Vulkan)?;
        }
        let need_cpu_upload = matches!(frame, Frame::Cpu(_))
            && (!same_picture
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.pipeline.retained_cpu_needs_slot_copy()));
        let cpu_upload_len = if need_cpu_upload && let Frame::Cpu(f) = frame {
            let len = image_quality::canonical_len(f)? as usize;
            let mapped = self
                .quality
                .as_mut()
                .unwrap()
                .pipeline
                .active_upload_slice_mut(len);
            if let Some(dst) = mapped {
                image_quality::write_canonical_into(f, dst)?;
                Some((len, true))
            } else {
                image_quality::canonical_into(f, &mut self.cpu_upload_scratch)?;
                Some((self.cpu_upload_scratch.len(), false))
            }
        } else {
            None
        };
        let now_ns = rpv_core::clock::monotonic_ns();
        let refresh_ns = match self.known_refresh_ns() {
            Some(ns) if now_ns >= self.quality_neural.awake_ns => ns,
            _ => 0,
        };
        let paused = self
            .metadata
            .get(&(self.present_id + 1))
            .is_some_and(|m| m.3);
        let q = self.quality.as_mut().unwrap();
        let input = if let Some((len, mapped)) = cpu_upload_len {
            if mapped {
                Input::CpuMapped(len)
            } else {
                Input::Cpu(&self.cpu_upload_scratch)
            }
        } else if same_picture {
            Input::Retained
        } else {
            match frame {
                Frame::Cpu(_) => unreachable!("CPU frame without upload length"),
                Frame::Gpu(f) => Input::Gpu(SourceViews {
                    views: [f.luma, f.chroma, f.chroma],
                    layout: vk::ImageLayout::GENERAL,
                }),
            }
        };
        q.pipeline.set_guard_floor(&key.grain_floor);
        q.pipeline.set_block_qp(
            frame
                .block_qp()
                .map(|m| (m.cols, m.rows, m.codec, m.step_q2.as_slice())),
        );
        q.pipeline.set_cleanup_codec(key.metadata.cleanup_codec);
        unsafe {
            q.pipeline.prepare_frame(
                input,
                key.picture,
                key.metadata.quantizer,
                if reset_peak {
                    0.0
                } else {
                    source_ns
                        .zip(q.last_source_ns)
                        .map_or(1.0 / 24.0, |(now, last)| {
                            (i128::from(now) - i128::from(last)) as f64 / 1e9
                        })
                },
                key.grain_model,
            )?;
        }
        let grain = rpv_image::restore::grain::decode(&key.grain);
        unsafe {
            q.pipeline.set_grain(
                self.quality_options.grain,
                grain.as_ref(),
                key.metadata.stream_grain,
            )?;
        }
        if key.settings.measure_peak {
            let delta = source_ns
                .zip(q.last_source_ns)
                .map(|(now, last)| (i128::from(now) - i128::from(last)) as f64 / 1e9);
            let reset = reset_peak || delta.is_none_or(|dt| !(0.0..=86400.0).contains(&dt));
            unsafe {
                q.pipeline
                    .set_timing(if reset { 0.0 } else { delta.unwrap() }, reset)?;
            }
        }
        if !same_picture {
            // The pipeline's input is this picture's now, not that of the last one drawn as decoded.
            q.cache.invalidate();
        }
        let need_reset = q.slicer.as_ref().is_some_and(|s| {
            let held_ahead = !s.tracks(key.picture)
                && q.saved.iter().any(|kept| {
                    kept.kept().is_some_and(|k| k.shown.is_none())
                        && kept.key.as_ref().is_some_and(|k| {
                            k.picture != key.picture && q.pipeline.sliced_holds(k.picture)
                        })
                });
            reset_peak || held_ahead
        });
        if need_reset {
            self.wait_all_fences()
                .map_err(rpv_image_vk::Error::Vulkan)?;
            self.wait_slices();
        }
        let q = self.quality.as_mut().unwrap();
        let mut adopt = None;
        let mut co_late_yield = false;
        let paired_engaged = self
            .quality_neural
            .paired
            .as_ref()
            .is_some_and(|p| p.engaged);
        if let Some(s) = q.slicer.as_mut() {
            if need_reset {
                s.reset();
                q.pipeline.sliced_reset();
                q.lease = None;
                q.begun = None;
            }
            if allow_slicer_show {
                let shown = s.show(
                    key.picture,
                    paused,
                    now_ns,
                    refresh_ns,
                    self.quality_neural.next_seen,
                );
                let whole = q.pipeline.sliced_makes_whole();
                if shown == Shown::Classic && whole {
                    s.made_whole(key.picture);
                } else if shown == Shown::Classic && paused && s.wants_own(key.picture) {
                    let (cpu, gpu) = match frame {
                        Frame::Gpu(g) => (None, Some(Frame::Gpu(g.clone()))),
                        Frame::Cpu(_) if matches!(cpu_upload_len, Some((_, false))) => {
                            (Some(self.cpu_upload_scratch.clone()), None)
                        }
                        Frame::Cpu(f) => {
                            let mut scratch = self.quality_neural.take_next_cpu_scratch();
                            image_quality::canonical_into(f, &mut scratch)?;
                            (Some(scratch), None)
                        }
                    };
                    self.quality_neural.set_next(Some(Next {
                        id: key.picture,
                        raw: None,
                        cpu,
                        gpu,
                        own: true,
                    }));
                    // What follows it is offered again once its run began.
                    self.quality_neural.next_seen = None;
                }
                if shown == Shown::Classic && !whole {
                    let next = self.quality_neural.next.as_ref().map(|n| n.id);
                    let kept = [q.saved[0].kept(), q.saved[1].kept(), q.saved[2].kept()];
                    let begun = q.begun.as_ref().map(|(g, raw)| (g.identity(), *raw));
                    trace_at(
                        self.present_id + 1,
                        format_args!(
                            "nn classic {} next={next:?} {s:?} begun={begun:?} {kept:?}",
                            key.picture
                        ),
                    );
                }
                if s.settled_late()
                    && let Some((net, e, _)) = &self.quality_neural.plans
                {
                    let plan = (*net, *e);
                    let n = &mut self.quality_neural;
                    if paired_engaged {
                        neural::say_once(format!(
                            "rife2x off beside {:?}, restoration could not keep up at {}x{}",
                            plan.0, plan.1[0], plan.1[1]
                        ));
                        n.paired_co_refused = true;
                        s.forgive_late();
                        co_late_yield = true;
                    } else {
                        match neural::late_step(plan, &n.interp_yielded, n.interp) {
                            // The network stays and is judged anew without the in-between pictures.
                            neural::LateStep::Yield => {
                                neural::say_once(format!(
                                    "interpolation off beside {:?}, they did not keep up with the frames at {}x{}",
                                    plan.0, plan.1[0], plan.1[1]
                                ));
                                n.interp_yielded.push(plan);
                                s.forgive_late();
                            }
                            neural::LateStep::GiveUp => {
                                neural::say_once(format!(
                                    "network off, it could not keep up with the frames at {}x{}",
                                    plan.1[0], plan.1[1]
                                ));
                                n.slow.push((plan.0, plan.1, NetOff::Slow));
                                if !neural_slices::no_slack(n.cuts.len(), n.frame_draws) {
                                    forget_costs(&mut n.cost_entry);
                                }
                            }
                        }
                    }
                }
                q.pipeline.sliced_show(shown == Shown::Network)?;
                if shown == Shown::Network && !whole && !q.pipeline.sliced_holds(key.picture) {
                    adopt = Some(key.picture);
                }
            } else {
                let ready_or_held = q.pipeline.sliced_holds(key.picture);
                q.pipeline.sliced_show(ready_or_held)?;
            }
        }
        if !same_picture {
            q.retained = match frame {
                Frame::Gpu(f) => Some(f.clone()),
                _ => None,
            };
        }
        let gpu_wait = match frame {
            Frame::Gpu(g) => Some(g.clone()),
            _ => None,
        };
        if co_late_yield {
            self.paired_refuse("it could not keep up beside restoration".into());
            self.sync_unified_cuts();
        }
        Ok((
            adopt,
            cpu_upload_len.map_or(0, |(len, _)| len as u64),
            gpu_wait,
        ))
    }
    /// Restores a missing endpoint into `saved[slot]` immediately when both `(A, B)` miss on
    /// a cold start, so the main command buffer can prepare the second endpoint cleanly.
    #[allow(clippy::too_many_arguments)]
    fn restore_saved_sync(
        &mut self,
        frame: &Frame,
        raw: u64,
        key: &Key,
        slot: usize,
        source_ns: Option<i64>,
        reset_peak: bool,
        allow_slicer_show: bool,
    ) -> ImageResult<()> {
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        if !self.ensure_saved_slot(slot, key.settings.canvas) {
            return Err(rpv_image_vk::Error::Invalid(
                "saved canvas allocation failed",
            ));
        }
        let (adopt, uploaded, gpu_wait) = self.prepare_restore_endpoint(
            frame,
            key,
            false,
            source_ns,
            reset_peak,
            allow_slicer_show,
        )?;
        self.uploaded_bytes += uploaded;
        let f = self.frame;
        let cb = self.cmds[f];
        let (linear, _, _) = self.quality.as_ref().unwrap().pipeline.linear();
        let (dst_img, dst_init) = {
            let s = &mut self.quality.as_mut().unwrap().saved[slot];
            s.invalidate();
            let c = s.canvas.as_ref().unwrap();
            (c.image, c.initialized)
        };
        unsafe {
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())
                .map_err(rpv_image_vk::Error::Vulkan)?;
            self.device
                .begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(rpv_image_vk::Error::Vulkan)?;
            let p = &mut self.quality.as_mut().unwrap().pipeline;
            if let Some(id) = adopt {
                p.sliced_adopt(cb, id)?;
            }
            lock_moved(key.shift, p.record_shift(cb, key.shift)?);
            p.record_video(cb)?;
            self.record_copy_canvas(
                cb,
                linear,
                vk::ImageLayout::GENERAL,
                dst_img,
                if dst_init {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::UNDEFINED
                },
                key.settings.canvas,
            );
            self.device
                .end_command_buffer(cb)
                .map_err(rpv_image_vk::Error::Vulkan)?;
            let mut waits = Vec::new();
            if let Some(g) = &gpu_wait {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(g.ready.0)
                        .value(g.ready.1)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            self.reset_and_submit_slot(
                f,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .command_buffer_infos(&cbs)],
            )
            .map_err(rpv_image_vk::Error::Vulkan)?;
            self.wait_slot_fence(f)
                .map_err(rpv_image_vk::Error::Vulkan)?;
        }
        let q = self.quality.as_mut().unwrap();
        q.last_source_ns = source_ns;
        q.pipeline.neural_committed();
        q.keep(slot, key, raw, self.quality_options.grain);
        Ok(())
    }
    /// Prepares `frame` (behind it, the decoded `raw`) to be restored into `slot` by this refresh's
    /// command buffer, beside what it shows. `None` when that needs another pipeline or the memory
    /// is not there: nothing was touched, the picture is restored at its turn.
    fn prepare_store(
        &mut self,
        frame: &Frame,
        raw: u64,
        slot: usize,
        source_ns: Option<i64>,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<Option<Restore>> {
        let (key, _, _) =
            self.prepare_quality_key(frame, 0, allow_gentle_cleanup, source_ns, false)?;
        let fits = self
            .quality
            .as_ref()
            .is_some_and(|q| !key.requires_pipeline(q.pipeline.settings()));
        if !fits || !self.ensure_saved_slot(slot, key.settings.canvas) {
            return Ok(None);
        }
        self.prepare_saved_restore(frame, raw, slot, key, source_ns, false)
            .map(Some)
    }
    fn prepare_saved_restore(
        &mut self,
        frame: &Frame,
        raw: u64,
        slot: usize,
        key: Key,
        source_ns: Option<i64>,
        reset_peak: bool,
    ) -> ImageResult<Restore> {
        let (adopt, uploaded, wait) =
            self.prepare_restore_endpoint(frame, &key, false, source_ns, reset_peak, true)?;
        self.uploaded_bytes += uploaded;
        self.quality.as_mut().unwrap().saved[slot].invalidate();
        trace_at(
            self.present_id + 1,
            format_args!("nn stored {} of {raw}", key.picture),
        );
        Ok(Restore {
            slot,
            key,
            raw,
            adopt,
            wait,
        })
    }
    /// With the picture on screen (`on_screen`) drawn from `slot`: the finished picture that
    /// follows it goes to the other slot now, so the run of the one after it can start.
    fn store_ahead(
        &mut self,
        slot: usize,
        on_screen: u64,
        source_ns: Option<i64>,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<Option<Restore>> {
        // With the camera lock each picture has a place of its own, known at its turn.
        if self.lock_shift.is_some() {
            return Ok(None);
        }
        let offered = self.quality_neural.next_seen;
        let allow_third = self.camera_rife_engaged();
        let Some((next, raw, other)) = self.quality.as_ref().and_then(|q| {
            let (g, raw) = q.begun.as_ref()?;
            let other = q.pick_saved_slot(*raw, &[slot], allow_third);
            let due = *raw != on_screen
                && offered == Some(g.identity())
                && q.slicer.as_ref()?.finished(g.identity())
                && neural_slices::stores_ahead(q.saved[other].kept(), *raw);
            due.then(|| (g.clone(), *raw, other))
        }) else {
            return Ok(None);
        };
        self.prepare_store(
            &Frame::Gpu(next),
            raw,
            other,
            source_ns,
            allow_gentle_cleanup,
        )
    }
    /// Records the restoration of `r` and its copy to the slot.
    unsafe fn record_restore(&mut self, cb: vk::CommandBuffer, r: &Restore) -> ImageResult<()> {
        let q = self.quality.as_mut().unwrap();
        let p = &mut q.pipeline;
        unsafe {
            if let Some(id) = r.adopt {
                p.sliced_adopt(cb, id)?;
            }
            lock_moved(r.key.shift, p.record_shift(cb, r.key.shift)?);
            p.record_video(cb)?;
            let (linear, _, canvas) = p.linear();
            let c = q.saved[r.slot].canvas.as_ref().unwrap();
            let (image, layout) = (
                c.image,
                if c.initialized {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::UNDEFINED
                },
            );
            self.record_copy_canvas(cb, linear, vk::ImageLayout::GENERAL, image, layout, canvas);
        }
        Ok(())
    }
    /// The command buffer that records `r` was submitted on slot `slot`.
    fn commit_restore(&mut self, slot: usize, r: Restore, source_ns: Option<i64>) {
        let grain_opt = self.quality_options.grain;
        let q = self.quality.as_mut().unwrap();
        q.last_source_ns = source_ns;
        q.pipeline.neural_committed();
        q.in_flight_gpu[slot].extend(r.wait);
        q.keep(r.slot, &r.key, r.raw, grain_opt);
    }

    pub(super) fn draw_quality(
        &mut self,
        frame: &Frame,
        synth: Option<SynthDraw<'_>>,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
        hold: bool,
    ) -> Res<Vec<Row>> {
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameQualityDraw);
        self.quality_rotated = false;
        let f = self.frame;
        self.wait_slot_fence(f)?;
        if let Some(q) = self.quality.as_mut() {
            q.synth_hold[f] = None;
            q.in_flight_gpu[f].clear();
            if q.dual_slot_frame == Some(f) {
                q.dual_slot_frame = None;
            }
            q.pipeline.set_slot(f);
        }
        // A seek or an open: "rife2x" starts over (the classic path does the same).
        if self.video_pts.is_none() {
            self.paired_event(neural_slices::PairedEvent::Seek);
            self.camera_rife_reset();
        }
        // The presenting submits are complete. A slice runs after its refresh's present and is
        // seen complete here only when its fence says so (the first slice of a run is waited
        // for: the next draw rewrites the parameters it reads).
        self.poll_slices(self.present_id + 1, "draw");
        self.neural_poll();
        let osd_linear = overlay
            .is_some_and(|w| !self.interface_after_encode() || super::osd::has_subtitle_items(w));
        if self.subtitle_dirty
            || (self.overlay_dirty && (osd_linear || self.quality_had_osd_linear))
        {
            self.quality_overlay_epoch = self.quality_overlay_epoch.wrapping_add(1);
        }
        self.quality_had_osd_linear = osd_linear;
        self.prepare_subtitles();
        let linear_overlay = !self.subtitle_frame.images.is_empty() || osd_linear;
        let has_interface =
            self.interface_after_encode() && overlay.is_some_and(super::osd::has_interface_items);
        let overlay_token = self.quality_overlay_epoch.wrapping_mul(2) | u64::from(linear_overlay);
        let ahead = rpv::interp::chain_ahead() && !self.paired_engaged();
        let source_ns = self
            .metadata
            .get(&(self.present_id + 1))
            .map(|m| m.0.saturating_mul(1000));
        let reset_peak = self.video_pts.is_none();
        // A picture stored ahead of a seek is not shown any more.
        if reset_peak {
            self.wait_pending_restore_finalize();
            if let Some(q) = self.quality.as_mut() {
                q.drop_unshown();
            }
        }

        if !ahead || synth.is_none() {
            let key_overlay = if ahead { 0 } else { overlay_token };
            let (base_key, _) =
                match self.inspect_quality_key(frame, key_overlay, allow_gentle_cleanup) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
            let replace = self
                .quality
                .as_ref()
                .is_none_or(|q| base_key.requires_pipeline(q.pipeline.settings()));
            let raw = frame.identity();
            // The name the network ran this picture under, when it is not the file's own.
            let copy = self
                .quality
                .as_ref()
                .filter(|q| ahead && !replace && !q.saved_disabled)
                .and_then(|q| q.begun.as_ref())
                .filter(|(_, of)| *of == raw)
                .map(|(g, _)| g.clone());
            let copy_id = copy.as_ref().map_or(raw, |g| g.identity());
            if self
                .quality_neural
                .pending_restore_finalize
                .as_ref()
                .is_some_and(|(r, _)| r.raw == raw)
            {
                self.wait_pending_restore_finalize();
            }
            let saved_hit = self
                .quality
                .as_ref()
                .filter(|_| ahead && !replace)
                .and_then(|q| q.find_saved(&base_key, raw, copy_id, self.quality_options.grain));
            let mut store = None;
            if let Some(slot_idx) = saved_hit {
                store = match self.store_ahead(slot_idx, raw, source_ns, allow_gentle_cleanup) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                if store.is_some() {
                    self.wait_pending_restore_finalize();
                }
            }
            // No memory for the next picture drops every canvas kept: this one is restored again.
            let saved_hit = saved_hit.filter(|_| !self.quality.as_ref().unwrap().saved_disabled);
            if let Some(slot_idx) = saved_hit {
                let need_encode = {
                    let q = self.quality.as_mut().unwrap();
                    q.last_synth_id = None;
                    q.show_saved(slot_idx);
                    q.saved_overlay != Some(overlay_token) || q.encoded_id != Some(base_key.picture)
                };
                self.quality_neural.new_picture = store.is_some();
                self.neural_pump(&base_key);
                self.start_ahead();
                if hold
                    && store.is_none()
                    && !need_encode
                    && !self.must_present
                    && !self.overlay_dirty
                    && self.neural_idle()
                {
                    self.still = true;
                    self.missed.hold(self.present_id + 1);
                    return Ok(vec![]);
                }
                self.upload_osd(overlay)?;
                let f = self.frame;
                if let Some(profile) = &mut self.profile {
                    profile.collect(&self.device, f)?;
                }
                let Some(index) = self.acquire_image(f)? else {
                    return Ok(vec![]);
                };
                let cb = self.cmds[f];
                let image = self.sc.images[index as usize];
                let submit_res: Res<()> = (|| {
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
                            p.begin(
                                &self.device,
                                cb,
                                f,
                                self.present_id + 1,
                                store.is_some(),
                                true,
                                need_encode,
                                false,
                            );
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 1);
                        }
                        if let Some(r) = &store {
                            self.record_restore(cb, r)?;
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 2);
                        }
                        if need_encode {
                            if !self.has_linear_overlay(overlay) {
                                if let Some(p) = &self.profile {
                                    p.mark(&self.device, cb, f, 3);
                                    p.mark(&self.device, cb, f, 4);
                                }
                                let q = self.quality.as_mut().unwrap();
                                let saved_view = q.saved[slot_idx].canvas.as_ref().unwrap().view;
                                q.pipeline.record_dither_id(cb, base_key.picture)?;
                                q.pipeline.record_encode_from(cb, saved_view)?;
                            } else {
                                let q = self.quality.as_mut().unwrap();
                                let saved_img = q.saved[slot_idx].canvas.as_ref().unwrap().image;
                                let (linear, view, canvas) = q.pipeline.linear();
                                self.record_copy_canvas(
                                    cb,
                                    saved_img,
                                    vk::ImageLayout::GENERAL,
                                    linear,
                                    vk::ImageLayout::UNDEFINED,
                                    canvas,
                                );
                                if let Some(p) = &self.profile {
                                    p.mark(&self.device, cb, f, 3);
                                    p.mark(&self.device, cb, f, 4);
                                }
                                self.quality
                                    .as_mut()
                                    .unwrap()
                                    .pipeline
                                    .record_dither_id(cb, base_key.picture)?;
                                self.draw_osd(cb, linear, view, overlay.is_some())?;
                                self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                            }
                        } else if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 3);
                            p.mark(&self.device, cb, f, 4);
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 5);
                        }
                        self.blit_and_present_setup(cb, image, index, has_interface)?;
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 6);
                        }
                        self.device.end_command_buffer(cb)?;
                        let mut waits = vec![
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(self.acquired[f])
                                .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                        ];
                        if let Some(g) = store.as_ref().and_then(|r| r.wait.as_ref()) {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(g.ready.0)
                                    .value(g.ready.1)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                        let signals = [vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.sc.render_done[index as usize])
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                        self.reset_and_submit_slot(
                            f,
                            &[vk::SubmitInfo2::default()
                                .wait_semaphore_infos(&waits)
                                .signal_semaphore_infos(&signals)
                                .command_buffer_infos(&cbs)],
                        )?;
                        if !self.paired_engaged() && !self.camera_rife_engaged() {
                            self.submit_slice_checked();
                        }
                    }
                    Ok(())
                })();
                if let Err(err) = submit_res {
                    self.recycle_acquired_semaphore(f);
                    return Err(err);
                }
                self.overlay_dirty = false;
                self.commit_subtitle_uploads();
                if let Some(r) = store {
                    self.commit_restore(f, r, source_ns);
                }
                if need_encode {
                    let q = self.quality.as_mut().unwrap();
                    q.saved_overlay = Some(overlay_token);
                    q.encoded_id = Some(base_key.picture);
                }
                self.video_pts = Some(frame.pts());
                self.frame = (f + 1) % FRAMES_IN_FLIGHT;
                return self.present(index);
            }

            // Restored under the name its run has.
            self.wait_pending_restore_finalize();
            let restored = copy
                .filter(|_| {
                    let s = self.quality.as_ref().and_then(|q| q.slicer.as_ref());
                    neural_slices::as_copy(s, raw, copy_id, false)
                })
                .map(Frame::Gpu);
            let source = restored.as_ref().unwrap_or(frame);
            let (mut key, wanted_net, source_ns) = match self.prepare_quality_key(
                source,
                key_overlay,
                allow_gentle_cleanup,
                source_ns,
                reset_peak,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            if let Some(ref p) = self.pending_2x {
                let valid = !reset_peak
                    && !key.requires_pipeline(p.pipeline.settings())
                    && self
                        .quality_neural
                        .plans
                        .as_ref()
                        .zip(p.sliced.as_ref())
                        .is_some_and(|((_, _, plan), s)| Rc::ptr_eq(plan, s));
                if !valid {
                    self.wait_slices();
                    self.pending_2x.take();
                } else if let Some(s) = p.slicer.as_ref() {
                    match pending_2x_action(
                        s.finished_ids(),
                        key.picture,
                        self.quality_neural.next_seen,
                        None,
                    ) {
                        Pending2xAction::Promote => {
                            if let Err(e) = self.promote_pending_2x() {
                                return self.quality_fallback(e, frame, overlay);
                            }
                        }
                        Pending2xAction::Discard => {
                            self.wait_slices();
                            self.pending_2x.take();
                        }
                        Pending2xAction::KeepWarming => {}
                    }
                }
            }
            if self.pending_2x.is_none()
                && let Some(old) = self.quality.as_ref()
                && key.requires_pipeline(old.pipeline.settings())
                && !old.pipeline.settings().neural
                && key.settings.neural
                && key.settings.edge
                && old.pipeline.settings().source == key.settings.source
                && !reset_peak
                && self.quality_neural.cuts.len() > 1
                && self.quality_neural.costs.iter().sum::<f64>() > neural_slices::SLICE_BUDGET_MS
                && self.available_vram_bytes().is_none_or(|v| v >= 128 << 20)
            {
                self.try_start_pending_2x(&key, wanted_net, source);
            }
            if self.pending_2x.is_some() {
                key.set_neural(false, false);
                if self.quality_neural.next.is_none()
                    && self
                        .pending_2x
                        .as_ref()
                        .and_then(|p| p.slicer.as_ref())
                        .is_some_and(|s| s.tracked_id().is_none())
                {
                    let next = match source {
                        Frame::Gpu(g) => Some((None, Some(Frame::Gpu(g.clone())))),
                        Frame::Cpu(f) => {
                            let mut scratch = self.quality_neural.take_next_cpu_scratch();
                            if image_quality::canonical_into(f, &mut scratch).is_ok() {
                                Some((Some(scratch), None))
                            } else {
                                self.quality_neural.recycle_next_cpu_scratch(Some(scratch));
                                None
                            }
                        }
                    };
                    if let Some((cpu, gpu)) = next {
                        self.quality_neural.set_next(Some(Next {
                            id: key.picture,
                            raw: None,
                            cpu,
                            gpu,
                            own: true,
                        }));
                    }
                }
            }
            let replace = self
                .quality
                .as_ref()
                .is_none_or(|q| key.requires_pipeline(q.pipeline.settings()));
            let refresh_due = self
                .quality
                .as_ref()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(|s| s.refresh_due());
            let same_picture = !replace
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache_picture() == Some(key.picture));
            let redraw = replace
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache.needs_redraw(&key))
                || (ahead
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.saved_overlay != Some(overlay_token)))
                || refresh_due;
            // Subtitle/OSD animations on the same video picture must not starve the
            // unified neural/RIFE slice scheduler across consecutive refreshes.
            self.quality_neural.new_picture = redraw && (!same_picture || replace || refresh_due);
            let mut adopt = None;
            let mut save_slot = None;
            if redraw {
                if let Some(q) = self.quality.as_mut() {
                    q.last_synth_id = None;
                }
                let upload_len = if !same_picture && let Frame::Cpu(f) = source {
                    match image_quality::canonical_len(f) {
                        Ok(len) => len,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    }
                } else {
                    0
                };
                if replace
                    && let Err(e) = self.rebuild_quality_for(&mut key, wanted_net, upload_len)
                {
                    return self.quality_fallback(e, frame, overlay);
                }
                let (ad, uploaded, _) = match self.prepare_restore_endpoint(
                    source,
                    &key,
                    same_picture,
                    source_ns,
                    reset_peak,
                    true,
                ) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                adopt = ad;
                self.uploaded_bytes += uploaded;
                let direct_eligible = allow_gentle_cleanup
                    && !self.camera_rife_engaged()
                    && !linear_overlay
                    && self.lock_shift.is_none()
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.pipeline.can_direct_encode());
                if ahead && !direct_eligible {
                    let allow_third = self.camera_rife_engaged();
                    let q = self.quality.as_mut().unwrap();
                    q.drop_unshown();
                    let pick = q.pick_saved_slot(raw, &[], allow_third);
                    if self.ensure_saved_slot(pick, key.settings.canvas) {
                        self.quality.as_mut().unwrap().saved[pick].invalidate();
                        save_slot = Some(pick);
                    }
                }
            }
            self.neural_pump(&key);
            self.start_ahead();
            if hold && !redraw && !self.must_present && !self.overlay_dirty && self.neural_idle() {
                self.still = true;
                self.missed.hold(self.present_id + 1);
                return Ok(vec![]);
            }
            self.upload_osd(overlay)?;
            let f = self.frame;
            if let Some(profile) = &mut self.profile {
                profile.collect(&self.device, f)?;
            }
            let Some(index) = self.acquire_image(f)? else {
                return Ok(vec![]);
            };
            let cb = self.cmds[f];
            let image = self.sc.images[index as usize];
            let submit_res: Res<()> = (|| {
                unsafe {
                    self.device
                        .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                    self.device.begin_command_buffer(
                        cb,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )?;
                    self.record_subtitle_uploads(cb);
                    let direct_encode = redraw
                        && save_slot.is_none()
                        && !linear_overlay
                        && self.lock_shift.is_none()
                        && self
                            .quality
                            .as_ref()
                            .is_some_and(|q| q.pipeline.can_direct_encode());
                    if let Some(p) = &mut self.profile {
                        p.begin(
                            &self.device,
                            cb,
                            f,
                            self.present_id + 1,
                            redraw,
                            true,
                            redraw && !direct_encode,
                            false,
                        );
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 1);
                    }
                    if redraw {
                        let p = &mut self.quality.as_mut().unwrap().pipeline;
                        if let Some(id) = adopt {
                            p.sliced_adopt(cb, id)?;
                        }
                        lock_moved(key.shift, p.record_shift(cb, key.shift)?);
                        if direct_encode {
                            p.record_video_direct_encode(cb)?;
                        } else {
                            p.record_video(cb)?;
                        }
                        if let Some(slot) = save_slot {
                            let q = self.quality.as_ref().unwrap();
                            let (linear, _, canvas) = q.pipeline.linear();
                            let c = q.saved[slot].canvas.as_ref().unwrap();
                            self.record_copy_canvas(
                                cb,
                                linear,
                                vk::ImageLayout::GENERAL,
                                c.image,
                                if c.initialized {
                                    vk::ImageLayout::GENERAL
                                } else {
                                    vk::ImageLayout::UNDEFINED
                                },
                                canvas,
                            );
                        }
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 2);
                        p.mark(&self.device, cb, f, 3);
                        p.mark(&self.device, cb, f, 4);
                    }
                    if redraw && !direct_encode {
                        let (linear, view, _) = self.quality.as_ref().unwrap().pipeline.linear();
                        if self.has_linear_overlay(overlay) {
                            self.draw_osd(cb, linear, view, overlay.is_some())?;
                        }
                        self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 5);
                    }
                    self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 6);
                    }
                    self.device.end_command_buffer(cb)?;
                    let mut waits = vec![
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.acquired[f])
                            .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                    ];
                    if redraw && let Frame::Gpu(src) = source {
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
                    self.reset_and_submit_slot(
                        f,
                        &[vk::SubmitInfo2::default()
                            .wait_semaphore_infos(&waits)
                            .signal_semaphore_infos(&signals)
                            .command_buffer_infos(&cbs)],
                    )?;
                    if !self.paired_engaged() && !self.camera_rife_engaged() {
                        self.submit_slice_checked();
                    }
                }
                Ok(())
            })();
            if let Err(err) = submit_res {
                self.recycle_acquired_semaphore(f);
                return Err(err);
            }
            self.overlay_dirty = false;
            self.commit_subtitle_uploads();
            if redraw {
                let q = self.quality.as_mut().unwrap();
                q.last_source_ns = source_ns;
                q.pipeline.neural_committed();
                if let Frame::Gpu(src) = source {
                    q.in_flight_gpu[f].push(src.clone());
                } else if same_picture && let Some(ret) = &q.retained {
                    q.in_flight_gpu[f].push(ret.clone());
                }
                if ahead {
                    if let Some(slot) = save_slot {
                        q.keep(slot, &key, raw, self.quality_options.grain);
                        q.show_saved(slot);
                    }
                    q.saved_overlay = Some(overlay_token);
                    q.encoded_id = Some(raw);
                    q.cache.submitted(key);
                } else {
                    q.cache.submitted(key);
                }
            }
            self.video_pts = Some(frame.pts());
            self.frame = (f + 1) % FRAMES_IN_FLIGHT;
            return self.present(index);
        }

        // Screen-space synthesis (`CanvasSynth` or `CameraRifeSynth`) over pre-OSD saved canvas endpoints.
        let (synth, motion) = match synth.unwrap() {
            SynthDraw::Motion(s, m) => (s, m),
            SynthDraw::CameraRife(cs, frame_a, frame_b) => {
                if self.quality.as_ref().is_some_and(|q| q.saved_disabled) {
                    return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                }
                let can_reuse_blit = !reset_peak
                    && self.pending_2x.is_none()
                    && self.quality_neural.camera_rife.last_drawn_synth_id == Some(cs.id)
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.saved_overlay == Some(overlay_token));
                if can_reuse_blit {
                    self.quality_neural.new_picture = false;
                    self.start_ahead();
                    self.upload_osd(overlay)?;
                    let f = self.frame;
                    if let Some(profile) = &mut self.profile {
                        profile.collect(&self.device, f)?;
                    }
                    let Some(index) = self.acquire_image(f)? else {
                        return Ok(vec![]);
                    };
                    let cb = self.cmds[f];
                    let image = self.sc.images[index as usize];
                    let submit_res: Res<()> = (|| {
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
                                p.begin(
                                    &self.device,
                                    cb,
                                    f,
                                    self.present_id + 1,
                                    false,
                                    true,
                                    false,
                                    false,
                                );
                            }
                            if let Some(p) = &self.profile {
                                p.mark(&self.device, cb, f, 1);
                                p.mark(&self.device, cb, f, 2);
                                p.mark(&self.device, cb, f, 3);
                                p.mark(&self.device, cb, f, 4);
                                p.mark(&self.device, cb, f, 5);
                            }
                            self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                            if let Some(p) = &self.profile {
                                p.mark(&self.device, cb, f, 6);
                            }
                            self.device.end_command_buffer(cb)?;
                            let waits = [vk::SemaphoreSubmitInfo::default()
                                .semaphore(self.acquired[f])
                                .stage_mask(vk::PipelineStageFlags2::TRANSFER)];
                            let signals = [vk::SemaphoreSubmitInfo::default()
                                .semaphore(self.sc.render_done[index as usize])
                                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                            self.reset_and_submit_slot(
                                f,
                                &[vk::SubmitInfo2::default()
                                    .wait_semaphore_infos(&waits)
                                    .signal_semaphore_infos(&signals)
                                    .command_buffer_infos(&cbs)],
                            )?;
                        }
                        Ok(())
                    })();
                    if let Err(err) = submit_res {
                        self.recycle_acquired_semaphore(f);
                        return Err(err);
                    }
                    self.overlay_dirty = false;
                    self.commit_subtitle_uploads();
                    self.video_pts = Some(cs.pts);
                    self.frame = (f + 1) % FRAMES_IN_FLIGHT;
                    return self.present(index);
                }
                let pair = (frame_a.identity(), frame_b.identity());
                if !self.camera_rife_can_synth(pair) {
                    return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                }
                let (raw_a, raw_b) = (frame_a.identity(), frame_b.identity());
                let (mut base_a, _) =
                    match self.inspect_quality_key(frame_a, 0, allow_gentle_cleanup) {
                        Ok(v) => v,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                let (mut base_b, _) =
                    match self.inspect_quality_key(frame_b, 0, allow_gentle_cleanup) {
                        Ok(v) => v,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                if let Some(ref p) = self.pending_2x {
                    let matches = !reset_peak
                        && !base_a.requires_pipeline(p.pipeline.settings())
                        && !base_b.requires_pipeline(p.pipeline.settings())
                        && self
                            .quality_neural
                            .plans
                            .as_ref()
                            .zip(p.sliced.as_ref())
                            .is_some_and(|((_, _, plan), s)| Rc::ptr_eq(plan, s));
                    if !matches {
                        self.wait_slices();
                        self.pending_2x.take();
                    } else {
                        let action = p.slicer.as_ref().map_or(Pending2xAction::KeepWarming, |s| {
                            pending_2x_action(
                                s.finished_ids(),
                                raw_a,
                                Some(raw_b),
                                self.quality_neural.next_seen,
                            )
                        });
                        match action {
                            Pending2xAction::Promote => {
                                if let Err(e) = self.promote_pending_2x() {
                                    return self.quality_fallback(e, frame, overlay);
                                }
                            }
                            Pending2xAction::Discard => {
                                self.wait_slices();
                                self.pending_2x.take();
                            }
                            Pending2xAction::KeepWarming => {
                                if self
                                    .quality
                                    .as_ref()
                                    .is_some_and(|q| !q.pipeline.settings().neural)
                                {
                                    base_a.set_neural(false, false);
                                    base_b.set_neural(false, false);
                                }
                            }
                        }
                    }
                }
                let replace = self.quality.as_ref().is_none_or(|q| {
                    base_a.requires_pipeline(q.pipeline.settings())
                        || base_b.requires_pipeline(q.pipeline.settings())
                });
                if replace {
                    self.wait_pending_restore_finalize();
                    let (mut k, wanted_net, _) = match self.prepare_quality_key(
                        frame_a,
                        0,
                        allow_gentle_cleanup,
                        source_ns,
                        reset_peak,
                    ) {
                        Ok(v) => v,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                    let upload_len = match Self::frame_upload_len(frame_a) {
                        Ok(n) => n,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                    if let Err(e) = self.rebuild_quality_for(&mut k, wanted_net, upload_len) {
                        return self.quality_fallback(e, frame, overlay);
                    }
                }
                if self
                    .quality_neural
                    .pending_restore_finalize
                    .as_ref()
                    .is_some_and(|(r, _)| r.raw == raw_a || r.raw == raw_b)
                {
                    self.wait_pending_restore_finalize();
                }
                let grain_opt = self.quality_options.grain;
                let (mut slot_a, mut slot_b, held, stores) = {
                    let q = self.quality.as_ref().unwrap();
                    let slot_a = q.find_saved(&base_a, raw_a, raw_a, grain_opt);
                    let slot_b = q.find_saved(&base_b, raw_b, raw_b, grain_opt);
                    let s = q.slicer.as_ref();
                    let finished = neural_slices::finished(s, raw_b, raw_b);
                    (
                        slot_a,
                        slot_b,
                        neural_slices::holds_near(
                            true,
                            false,
                            s.is_some(),
                            slot_b.is_some(),
                            finished,
                        ),
                        finished
                            && slot_b.is_none()
                            && slot_a.is_some_and(|a| {
                                let other = q.pick_saved_slot(raw_b, &[a], true);
                                neural_slices::stores_ahead(q.saved[other].kept(), raw_b)
                            }),
                    )
                };
                let need_b = !held;
                if slot_a.is_none() || (slot_b.is_none() && (need_b || stores)) {
                    self.wait_pending_restore_finalize();
                }
                let mut dual_cold = false;
                let mut prepared_miss: Option<Restore> = None;
                let f = self.frame;
                if slot_a.is_none() && slot_b.is_none() && need_b {
                    let dual_cpu =
                        matches!(frame_a, Frame::Cpu(_)) || matches!(frame_b, Frame::Cpu(_));
                    let can_dual = self.quality.as_ref().is_some_and(|q| {
                        q.slicer.is_none()
                            && !q.pipeline.shared_dual_slot(dual_cpu)
                            && !base_a.requires_pipeline(q.pipeline.settings())
                            && !base_b.requires_pipeline(q.pipeline.settings())
                    });
                    if can_dual {
                        if let Some(other) = self
                            .quality
                            .as_ref()
                            .unwrap()
                            .dual_slot_frame
                            .filter(|&o| o != f)
                            && let Err(e) = self.wait_slot_fence(other)
                        {
                            return self.quality_fallback(
                                rpv_image_vk::Error::Vulkan(e),
                                frame,
                                overlay,
                            );
                        }
                        if let Some(q) = self.quality.as_mut() {
                            q.dual_slot_frame = None;
                        }
                        if !self.ensure_saved_slot(0, base_a.settings.canvas)
                            || !self.ensure_saved_slot(1, base_a.settings.canvas)
                        {
                            return self.draw_quality(
                                frame,
                                None,
                                overlay,
                                allow_gentle_cleanup,
                                hold,
                            );
                        }
                        dual_cold = true;
                        slot_a = Some(0);
                        slot_b = Some(1);
                    } else {
                        let (key_a, _, _) = match self.prepare_quality_key(
                            frame_a,
                            0,
                            allow_gentle_cleanup,
                            source_ns,
                            reset_peak,
                        ) {
                            Ok(v) => v,
                            Err(e) => return self.quality_fallback(e, frame, overlay),
                        };
                        let allow_a = self
                            .quality
                            .as_ref()
                            .and_then(|q| q.slicer.as_ref())
                            .is_none_or(|s| s.tracks(raw_a) || !s.tracks(raw_b));
                        if let Err(e) = self.restore_saved_sync(
                            frame_a, raw_a, &key_a, 0, source_ns, reset_peak, allow_a,
                        ) {
                            return self.quality_fallback(e, frame, overlay);
                        }
                        slot_a = Some(0);
                    }
                }
                let miss_endpoint = if dual_cold {
                    None
                } else {
                    let q = self.quality.as_ref().unwrap();
                    match (slot_a, slot_b) {
                        (None, Some(sb)) => {
                            Some((frame_a, raw_a, q.pick_saved_slot(raw_a, &[sb], true)))
                        }
                        (None, None) => Some((frame_a, raw_a, q.pick_saved_slot(raw_a, &[], true))),
                        (Some(sa), None) if need_b || stores => {
                            Some((frame_b, raw_b, q.pick_saved_slot(raw_b, &[sa], true)))
                        }
                        _ => None,
                    }
                };
                if let Some((ep_frame, raw, slot_miss)) = miss_endpoint {
                    if !self.ensure_saved_slot(slot_miss, base_a.settings.canvas) {
                        return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                    }
                    let (mut key_m, wanted_m, _) = match self.prepare_quality_key(
                        ep_frame,
                        0,
                        allow_gentle_cleanup,
                        source_ns,
                        reset_peak && slot_a.is_none(),
                    ) {
                        Ok(v) => v,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                    if self
                        .quality
                        .as_ref()
                        .is_some_and(|q| key_m.requires_pipeline(q.pipeline.settings()))
                    {
                        let upload_len = match Self::frame_upload_len(ep_frame) {
                            Ok(n) => n,
                            Err(e) => return self.quality_fallback(e, frame, overlay),
                        };
                        if let Err(e) = self.rebuild_quality_for(&mut key_m, wanted_m, upload_len) {
                            return self.quality_fallback(e, frame, overlay);
                        }
                        return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                    }
                    let (ad, uploaded, gpu_wait) = match self.prepare_restore_endpoint(
                        ep_frame,
                        &key_m,
                        false,
                        source_ns,
                        reset_peak && slot_a.is_none(),
                        true,
                    ) {
                        Ok(v) => v,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                    self.uploaded_bytes += uploaded;
                    self.quality.as_mut().unwrap().saved[slot_miss].invalidate();
                    prepared_miss = Some(Restore {
                        slot: slot_miss,
                        key: key_m,
                        raw,
                        adopt: ad,
                        wait: gpu_wait,
                    });
                    if slot_a.is_none() {
                        slot_a = Some(slot_miss);
                    } else {
                        slot_b = Some(slot_miss);
                    }
                }
                let fresh = dual_cold || prepared_miss.is_some();
                let reused_synth =
                    !fresh && self.quality_neural.camera_rife.last_drawn_synth_id == Some(cs.id);
                let need_encode = !reused_synth
                    || self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.saved_overlay != Some(overlay_token));
                let inline_restore =
                    dual_cold || prepared_miss.as_ref().is_some_and(|r| r.adopt.is_none());
                self.quality_neural.new_picture = inline_restore;
                self.neural_pump(&base_a);
                self.start_ahead();
                self.upload_osd(overlay)?;
                let f = self.frame;
                if let Some(profile) = &mut self.profile {
                    profile.collect(&self.device, f)?;
                }
                let Some(index) = self.acquire_image(f)? else {
                    return Ok(vec![]);
                };
                let cb = self.cmds[f];
                let image = self.sc.images[index as usize];
                let sa = slot_a.unwrap();
                let sb = if held { sa } else { slot_b.unwrap_or(sa) };
                let mut dual_restored: Option<(Restore, Restore)> = None;
                let submit_res: Res<()> = (|| {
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
                            p.begin(
                                &self.device,
                                cb,
                                f,
                                self.present_id + 1,
                                fresh,
                                true,
                                need_encode,
                                need_encode,
                            );
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 1);
                        }
                        if dual_cold {
                            self.quality.as_mut().unwrap().pipeline.set_slot(2);
                            self.update_quality_key(&mut base_a, source_ns, reset_peak, true);
                            let r_a = self
                                .prepare_saved_restore(
                                    frame_a, raw_a, 0, base_a, source_ns, reset_peak,
                                )
                                .map_err(|e| format!("dual endpoint A prepare: {e}"))?;
                            self.record_restore(cb, &r_a)?;
                            self.quality.as_mut().unwrap().pipeline.set_slot(f);
                            self.update_quality_key(&mut base_b, source_ns, false, true);
                            let r_b = self
                                .prepare_saved_restore(frame_b, raw_b, 1, base_b, source_ns, false)
                                .map_err(|e| format!("dual endpoint B prepare: {e}"))?;
                            self.record_restore(cb, &r_b)?;
                            dual_restored = Some((r_a, r_b));
                        } else if let Some(r) = &prepared_miss {
                            self.record_restore(cb, r)?;
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 2);
                            p.mark(&self.device, cb, f, 3);
                        }
                        if need_encode {
                            let q = self.quality.as_ref().unwrap();
                            let (linear, view, canvas) = q.pipeline.linear();
                            let settings = q.pipeline.settings();
                            let view_a = q.saved[sa].canvas.as_ref().unwrap().view;
                            let view_b = q.saved[sb].canvas.as_ref().unwrap().view;
                            let fp16 =
                                q.pipeline.linear_format() == vk::Format::R16G16B16A16_SFLOAT;
                            barrier(
                                &self.device,
                                cb,
                                linear,
                                (
                                    vk::ImageLayout::UNDEFINED,
                                    vk::PipelineStageFlags2::ALL_COMMANDS,
                                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                                ),
                                (
                                    vk::ImageLayout::GENERAL,
                                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                                    vk::AccessFlags2::SHADER_WRITE,
                                ),
                            );
                            let shared = self
                                .quality_neural
                                .shared_rife
                                .as_mut()
                                .ok_or("missing shared rife")?;
                            let cr = &mut self.quality_neural.camera_rife;
                            let run_gen = cr.generation;
                            if let Some((p, t_pred)) = cr.half1_done.take()
                                && p == pair
                                && (t_pred - cs.t).abs() <= 0.03
                            {
                                let (_, half2) = shared.rife.instant_flow_split_steps();
                                shared
                                    .rife
                                    .record_instant_range(run_gen, cb, t_pred, half2)?;
                                cr.last_was_sliced = true;
                            } else {
                                shared.rife.record_instant(run_gen, cb, cs.t)?;
                            }
                            let target = camera_rife::canvas_target(
                                view_a,
                                view_b,
                                view,
                                fp16,
                                canvas,
                                settings.origin,
                                settings.output,
                                settings.target.black_nits as f32,
                                settings.target.peak_nits as f32,
                                !held,
                            );
                            shared.rife.record_final_canvas(run_gen, cb, &target)?;
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 4);
                        }
                        if need_encode {
                            let q = self.quality.as_mut().unwrap();
                            let (linear, view, _) = q.pipeline.linear();
                            q.pipeline.record_dither_id(cb, cs.id)?;
                            if self.has_linear_overlay(overlay) {
                                self.draw_osd(cb, linear, view, overlay.is_some())?;
                            }
                            self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 5);
                        }
                        self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 6);
                        }
                        self.device.end_command_buffer(cb)?;
                        let mut waits = vec![
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(self.acquired[f])
                                .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                        ];
                        if let Some((r_a, r_b)) = &dual_restored {
                            if let Some(g) = &r_a.wait {
                                waits.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(g.ready.0)
                                        .value(g.ready.1)
                                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                );
                            }
                            if let Some(g) = &r_b.wait {
                                waits.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(g.ready.0)
                                        .value(g.ready.1)
                                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                );
                            }
                        }
                        if let Some(g) = prepared_miss.as_ref().and_then(|r| r.wait.as_ref()) {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(g.ready.0)
                                    .value(g.ready.1)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                        let signals = [vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.sc.render_done[index as usize])
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                        self.reset_and_submit_slot(
                            f,
                            &[vk::SubmitInfo2::default()
                                .wait_semaphore_infos(&waits)
                                .signal_semaphore_infos(&signals)
                                .command_buffer_infos(&cbs)],
                        )?;
                    }
                    Ok(())
                })();
                if let Err(err) = submit_res {
                    self.recycle_acquired_semaphore(f);
                    return Err(err);
                }
                self.overlay_dirty = false;
                self.commit_subtitle_uploads();
                if let Some((r_a, r_b)) = dual_restored {
                    self.commit_restore(f, r_a, source_ns);
                    self.commit_restore(f, r_b, source_ns);
                    self.quality.as_mut().unwrap().dual_slot_frame = Some(f);
                }
                if let Some(r) = prepared_miss {
                    self.commit_restore(f, r, source_ns);
                }
                let q = self.quality.as_mut().unwrap();
                q.show_saved(sa);
                if !held {
                    q.show_saved(sb);
                }
                q.encoded_id = None;
                if need_encode {
                    q.saved_overlay = Some(overlay_token);
                    q.last_synth_id = None;
                    self.quality_neural.camera_rife.last_drawn_synth_id = Some(cs.id);
                }
                self.video_pts = Some(cs.pts);
                self.frame = (f + 1) % FRAMES_IN_FLIGHT;
                return self.present(index);
            }
        };
        self.wait_pending_restore_finalize();
        if self.quality.as_ref().is_some_and(|q| q.saved_disabled) {
            return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
        }
        let (raw_a, raw_b) = (synth.raw_a.identity(), synth.raw_b.identity());
        let slicer_active = self.quality.as_ref().is_some_and(|q| q.slicer.is_some());
        let far = if !slicer_active {
            synth.alpha > 0.0
        } else {
            neural_slices::needs_far(synth.alpha, synth.local)
        };
        let pick_endpoint = |raw: &rpv_vkvideo::GpuFrame, pic: &rpv_vkvideo::GpuFrame| {
            let s = self.quality.as_ref().and_then(|q| q.slicer.as_ref());
            if neural_slices::as_copy(s, raw.identity(), pic.identity(), true) {
                pic.clone()
            } else {
                raw.clone()
            }
        };
        let ep_a_pref = pick_endpoint(&synth.raw_a, &synth.pic_a);
        let ep_b_pref = pick_endpoint(&synth.raw_b, &synth.pic_b);
        let ep_a_frame = Frame::Gpu(ep_a_pref.clone());
        let ep_b_frame = Frame::Gpu(ep_b_pref.clone());
        let (mut base_a, _) = match self.inspect_quality_key(&ep_a_frame, 0, allow_gentle_cleanup) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        let (mut base_b, _) = match self.inspect_quality_key(&ep_b_frame, 0, allow_gentle_cleanup) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        if let Some(ref p) = self.pending_2x {
            let matches = !reset_peak
                && !base_a.requires_pipeline(p.pipeline.settings())
                && (!far || !base_b.requires_pipeline(p.pipeline.settings()))
                && self
                    .quality_neural
                    .plans
                    .as_ref()
                    .zip(p.sliced.as_ref())
                    .is_some_and(|((_, _, plan), s)| Rc::ptr_eq(plan, s));
            if !matches {
                self.wait_slices();
                self.pending_2x.take();
            } else {
                let action = p.slicer.as_ref().map_or(Pending2xAction::KeepWarming, |s| {
                    pending_2x_action(
                        s.finished_ids(),
                        ep_a_pref.identity(),
                        Some(ep_b_pref.identity()),
                        self.quality_neural.next_seen,
                    )
                });
                match action {
                    Pending2xAction::Promote => {
                        if let Err(e) = self.promote_pending_2x() {
                            return self.quality_fallback(e, frame, overlay);
                        }
                    }
                    Pending2xAction::Discard => {
                        self.wait_slices();
                        self.pending_2x.take();
                    }
                    Pending2xAction::KeepWarming => {
                        if self
                            .quality
                            .as_ref()
                            .is_some_and(|q| !q.pipeline.settings().neural)
                        {
                            base_a.set_neural(false, false);
                            base_b.set_neural(false, false);
                        }
                    }
                }
            }
        }
        let replace = self.quality.as_ref().is_none_or(|q| {
            base_a.requires_pipeline(q.pipeline.settings())
                || (far && base_b.requires_pipeline(q.pipeline.settings()))
        });
        if replace {
            let (mut k, wanted_net, _) = match self.prepare_quality_key(
                &ep_a_frame,
                0,
                allow_gentle_cleanup,
                source_ns,
                reset_peak,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            let upload_len = match Self::frame_upload_len(&ep_a_frame) {
                Ok(n) => n,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            if let Err(e) = self.rebuild_quality_for(&mut k, wanted_net, upload_len) {
                return self.quality_fallback(e, frame, overlay);
            }
        }
        let grain_opt = self.quality_options.grain;
        let (mut slot_a, mut slot_b, held, stores) = {
            let q = self.quality.as_ref().unwrap();
            let slot_a = q.find_saved(&base_a, raw_a, synth.pic_a.identity(), grain_opt);
            let slot_b = q.find_saved(&base_b, raw_b, synth.pic_b.identity(), grain_opt);
            let s = q.slicer.as_ref();
            let finished = neural_slices::finished(s, raw_b, synth.pic_b.identity());
            (
                slot_a,
                slot_b,
                neural_slices::holds_near(
                    far,
                    synth.local,
                    s.is_some(),
                    slot_b.is_some(),
                    finished,
                ),
                // The far picture is stored as soon as its run is finished, for the next to start.
                finished
                    && slot_b.is_none()
                    && slot_a.is_some_and(|a| {
                        let other = q.pick_saved_slot(raw_b, &[a], false);
                        neural_slices::stores_ahead(q.saved[other].kept(), raw_b)
                    }),
            )
        };
        let need_b = far && !held;
        if held {
            trace_at(
                self.present_id + 1,
                format_args!("nn held {raw_a} for {raw_b}"),
            );
        }
        // Avoid evicting the other hit endpoint or re-restoring when already in saved.
        let mut dual_cold = false;
        let f = self.frame;
        if slot_a.is_none() && slot_b.is_none() && need_b {
            let dual_cpu =
                matches!(ep_a_frame, Frame::Cpu(_)) || matches!(ep_b_frame, Frame::Cpu(_));
            let can_dual = self.quality.as_ref().is_some_and(|q| {
                q.slicer.is_none()
                    && !q.pipeline.shared_dual_slot(dual_cpu)
                    && !base_a.requires_pipeline(q.pipeline.settings())
                    && !base_b.requires_pipeline(q.pipeline.settings())
            });
            if can_dual {
                if let Some(other) = self
                    .quality
                    .as_ref()
                    .unwrap()
                    .dual_slot_frame
                    .filter(|&o| o != f)
                    && let Err(e) = self.wait_slot_fence(other)
                {
                    return self.quality_fallback(rpv_image_vk::Error::Vulkan(e), frame, overlay);
                }
                if let Some(q) = self.quality.as_mut() {
                    q.dual_slot_frame = None;
                }
                if !self.ensure_saved_slot(0, base_a.settings.canvas)
                    || !self.ensure_saved_slot(1, base_a.settings.canvas)
                {
                    return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                }
                dual_cold = true;
                slot_a = Some(0);
                slot_b = Some(1);
            } else {
                // Cold start fallback when tight VRAM aliases slot 2 or slicer is active.
                let (key_a, _, _) = match self.prepare_quality_key(
                    &ep_a_frame,
                    0,
                    allow_gentle_cleanup,
                    source_ns,
                    reset_peak,
                ) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                let allow_a = self
                    .quality
                    .as_ref()
                    .and_then(|q| q.slicer.as_ref())
                    .is_none_or(|s| {
                        s.tracks(ep_a_pref.identity()) || !s.tracks(ep_b_pref.identity())
                    });
                if let Err(e) = self.restore_saved_sync(
                    &ep_a_frame,
                    raw_a,
                    &key_a,
                    0,
                    source_ns,
                    reset_peak,
                    allow_a,
                ) {
                    return self.quality_fallback(e, frame, overlay);
                }
                slot_a = Some(0);
            }
        }
        // After ensuring at most one missing endpoint needs recording in this command buffer:
        let miss_endpoint = if dual_cold {
            None
        } else {
            let q = self.quality.as_ref().unwrap();
            match (slot_a, slot_b) {
                (None, Some(sb)) => Some((
                    ep_a_pref.clone(),
                    raw_a,
                    q.pick_saved_slot(raw_a, &[sb], false),
                )),
                (None, None) => {
                    let kept = q.kept();
                    Some((
                        ep_a_pref.clone(),
                        raw_a,
                        neural_slices::slot_for(kept, raw_a),
                    ))
                }
                (Some(sa), None) if need_b || stores => Some((
                    ep_b_pref.clone(),
                    raw_b,
                    q.pick_saved_slot(raw_b, &[sa], false),
                )),
                _ => None,
            }
        };
        let fresh = dual_cold || miss_endpoint.is_some();
        // A restoration discards the encoded image too.
        let reused_synth = !fresh
            && self
                .quality
                .as_ref()
                .is_some_and(|q| q.last_synth_id == Some(synth.id));
        let need_encode = !reused_synth
            || self
                .quality
                .as_ref()
                .is_some_and(|q| q.saved_overlay != Some(overlay_token));

        let mut prepared_miss: Option<Restore> = None;
        if let Some((ep_gpu, raw, slot_miss)) = miss_endpoint {
            if !self.ensure_saved_slot(slot_miss, base_a.settings.canvas) {
                return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
            }
            let ep_frame = Frame::Gpu(ep_gpu);
            let (mut key_m, wanted_m, _) = match self.prepare_quality_key(
                &ep_frame,
                0,
                allow_gentle_cleanup,
                source_ns,
                reset_peak && slot_a.is_none(),
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            if self
                .quality
                .as_ref()
                .is_some_and(|q| key_m.requires_pipeline(q.pipeline.settings()))
            {
                // Rebuild edge case (rare mid-pair setting change): fall back to synchronous frame.
                let upload_len = match Self::frame_upload_len(&ep_frame) {
                    Ok(n) => n,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                if let Err(e) = self.rebuild_quality_for(&mut key_m, wanted_m, upload_len) {
                    return self.quality_fallback(e, frame, overlay);
                }
                return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
            }
            let (ad, uploaded, gpu_wait) = match self.prepare_restore_endpoint(
                &ep_frame,
                &key_m,
                false,
                source_ns,
                reset_peak && slot_a.is_none(),
                true,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            self.uploaded_bytes += uploaded;
            self.quality.as_mut().unwrap().saved[slot_miss].invalidate();
            prepared_miss = Some(Restore {
                slot: slot_miss,
                key: key_m,
                raw,
                adopt: ad,
                wait: gpu_wait,
            });
            if slot_a.is_none() {
                slot_a = Some(slot_miss);
            } else {
                slot_b = Some(slot_miss);
            }
        }
        self.quality_neural.new_picture = fresh;
        self.neural_pump(&base_a);
        self.start_ahead();
        if hold
            && !fresh
            && !need_encode
            && !self.must_present
            && !self.overlay_dirty
            && self.neural_idle()
        {
            self.still = true;
            self.missed.hold(self.present_id + 1);
            return Ok(vec![]);
        }
        self.upload_osd(overlay)?;
        let f = self.frame;
        if let Some(profile) = &mut self.profile {
            profile.collect(&self.device, f)?;
        }
        let Some(index) = self.acquire_image(f)? else {
            return Ok(vec![]);
        };
        let cb = self.cmds[f];
        let image = self.sc.images[index as usize];
        let sa = slot_a.unwrap();
        let sb = slot_b.unwrap_or(sa);
        let (alpha, shift) = if held {
            neural_slices::near_carried_on(synth.alpha, synth.shift, synth.pair.stats.global)
        } else {
            (synth.alpha, synth.shift)
        };
        let mut synth_hold = None;
        let mut dual_restored: Option<(Restore, Restore)> = None;
        let submit_res: Res<()> = (|| {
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
                    p.begin(
                        &self.device,
                        cb,
                        f,
                        self.present_id + 1,
                        fresh,
                        true,
                        need_encode,
                        need_encode,
                    );
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 1);
                }
                if dual_cold {
                    self.quality.as_mut().unwrap().pipeline.set_slot(2);
                    self.update_quality_key(&mut base_a, source_ns, reset_peak, true);
                    let r_a = self
                        .prepare_saved_restore(&ep_a_frame, raw_a, 0, base_a, source_ns, reset_peak)
                        .map_err(|e| format!("dual endpoint A prepare: {e}"))?;
                    self.record_restore(cb, &r_a)?;
                    self.quality.as_mut().unwrap().pipeline.set_slot(f);
                    self.update_quality_key(&mut base_b, source_ns, false, true);
                    let r_b = self
                        .prepare_saved_restore(&ep_b_frame, raw_b, 1, base_b, source_ns, false)
                        .map_err(|e| format!("dual endpoint B prepare: {e}"))?;
                    self.record_restore(cb, &r_b)?;
                    dual_restored = Some((r_a, r_b));
                } else if let Some(r) = &prepared_miss {
                    self.record_restore(cb, r)?;
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 2);
                    p.mark(&self.device, cb, f, 3);
                }
                if need_encode {
                    let q = self.quality.as_ref().unwrap();
                    let (linear, view, canvas) = q.pipeline.linear();
                    let settings = q.pipeline.settings();
                    let view_a = q.saved[sa].canvas.as_ref().unwrap().view;
                    let view_b = q.saved[sb].canvas.as_ref().unwrap().view;
                    synth_hold = Some(
                        motion
                            .record_synth_canvas(
                                cb,
                                &synth.pair,
                                &synth.raw_a,
                                &synth.raw_b,
                                &synth.pic_a,
                                &synth.pic_b,
                                rpv_vkvideo::CanvasTarget {
                                    a_view: view_a,
                                    b_view: view_b,
                                    dst_image: linear,
                                    dst_view: view,
                                    canvas,
                                    origin: settings.origin,
                                    output: settings.output,
                                    black_nits: settings.target.black_nits as f32,
                                    dst_fp16: q.pipeline.linear_format()
                                        == vk::Format::R16G16B16A16_SFLOAT,
                                },
                                alpha,
                                shift,
                                synth.shift_at_a,
                                synth.local,
                            )
                            .map_err(|e| format!("motion synth_canvas: {e}"))?,
                    );
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 4);
                }
                if need_encode {
                    let q = self.quality.as_mut().unwrap();
                    let (linear, view, _) = q.pipeline.linear();
                    q.pipeline.record_dither_id(cb, synth.id)?;
                    if self.has_linear_overlay(overlay) {
                        self.draw_osd(cb, linear, view, overlay.is_some())?;
                    }
                    self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 5);
                }
                self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 6);
                }
                self.device.end_command_buffer(cb)?;
                let mut waits = vec![
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.acquired[f])
                        .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                ];
                let mut push_ready = |sem: vk::Semaphore, val: u64| {
                    if let Some(existing) = waits.iter_mut().find(|w| w.semaphore == sem) {
                        existing.value = existing.value.max(val);
                    } else {
                        waits.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(sem)
                                .value(val)
                                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                        );
                    }
                };
                if let Some((r_a, r_b)) = &dual_restored {
                    if let Some(g) = &r_a.wait {
                        push_ready(g.ready.0, g.ready.1);
                    }
                    if let Some(g) = &r_b.wait {
                        push_ready(g.ready.0, g.ready.1);
                    }
                }
                if let Some(g) = prepared_miss.as_ref().and_then(|r| r.wait.as_ref()) {
                    push_ready(g.ready.0, g.ready.1);
                }
                if need_encode {
                    for src in [&synth.raw_a, &synth.raw_b, &synth.pic_a, &synth.pic_b] {
                        push_ready(src.ready.0, src.ready.1);
                    }
                    if let Some(hold) = synth_hold.as_ref() {
                        for (sem, val) in hold.waits() {
                            push_ready(sem, val);
                        }
                    }
                }
                let signals = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.sc.render_done[index as usize])
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                self.reset_and_submit_slot(
                    f,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .signal_semaphore_infos(&signals)
                        .command_buffer_infos(&cbs)],
                )?;
                if !self.paired_engaged() && !self.camera_rife_engaged() {
                    self.submit_slice_checked();
                }
            }
            Ok(())
        })();
        if let Err(err) = submit_res {
            self.recycle_acquired_semaphore(f);
            return Err(err);
        }
        self.overlay_dirty = false;
        self.commit_subtitle_uploads();
        if let Some((r_a, r_b)) = dual_restored {
            self.commit_restore(f, r_a, source_ns);
            self.commit_restore(f, r_b, source_ns);
            self.quality.as_mut().unwrap().dual_slot_frame = Some(f);
        }
        if let Some(r) = prepared_miss {
            self.commit_restore(f, r, source_ns);
        }
        let q = self.quality.as_mut().unwrap();
        q.synth_hold[f] = synth_hold;
        // A first and B second: A is the one overwritten when (B, C) arrives next.
        q.show_saved(sa);
        if need_b {
            q.show_saved(sb);
        }
        q.encoded_id = None;
        if need_encode {
            q.saved_overlay = Some(overlay_token);
            q.last_synth_id = Some(synth.id);
        }
        self.video_pts = Some(synth.pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }

    unsafe fn blit_and_present_setup(
        &self,
        cb: vk::CommandBuffer,
        image: vk::Image,
        index: u32,
        has_interface: bool,
    ) -> Res<()> {
        unsafe {
            barrier(
                &self.device,
                cb,
                image,
                (
                    vk::ImageLayout::UNDEFINED,
                    vk::PipelineStageFlags2::TRANSFER,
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
            let (enc_img, enc_fmt, enc_ext) = self.quality.as_ref().unwrap().pipeline.encoded();
            if enc_fmt == self.sc.format && enc_ext == [self.sc.extent.width, self.sc.extent.height]
            {
                self.device.cmd_copy_image(
                    cb,
                    enc_img,
                    vk::ImageLayout::GENERAL,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::ImageCopy::default()
                        .src_subresource(layers)
                        .dst_subresource(layers)
                        .extent(vk::Extent3D {
                            width: self.sc.extent.width,
                            height: self.sc.extent.height,
                            depth: 1,
                        })],
                );
            } else {
                self.device.cmd_blit_image(
                    cb,
                    enc_img,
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
            }
            let transitioned = has_interface
                && self.interface_after_encode()
                && self.draw_interface(cb, image, self.sc.views[index as usize])?;
            if !transitioned {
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
            }
        }
        Ok(())
    }

    unsafe fn submit_slice_checked(&mut self) {
        if let Err(e) = unsafe { self.submit_slice() } {
            let message = format!("network off, a slice could not be submitted: {e}");
            let why = NetOff::Failed(rpv::stats::EngineReason::classify(&message));
            neural::say_once(message);
            if let Some((n, x, _)) = &self.quality_neural.plans {
                self.quality_neural.slow.push((*n, *x, why));
            }
        }
    }
}
impl Quality {
    fn cache_picture(&self) -> Option<u64> {
        self.cache.picture()
    }
    pub(super) fn rendered_canvas(&self) -> Option<(vk::Image, vk::Format, [u32; 2])> {
        (self.encoded_id.is_some()
            || self.last_synth_id.is_some()
            || self.cache.picture().is_some())
        .then(|| self.pipeline.encoded())
    }
}

/// Drop the cost entry after a slow plan gives up so the next open measures again.
fn forget_costs(entry: &mut Option<std::path::PathBuf>) {
    if let Some(path) = entry.take() {
        plan_cost::remove(&path);
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OomStep {
    /// Step 1: release RIFE (`Completa` -> `Câmera`), keeping restoration on.
    DropPaired,
    /// Step 2: release neural restoration plan, falling back to classic restoration.
    DropNeural,
    /// Step 3: fall back to the compatibility renderer (never exit on OOM).
    CompatibilityFallback,
}

fn is_oom(error: &rpv_image_vk::Error) -> bool {
    matches!(
        error,
        rpv_image_vk::Error::Vulkan(
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
        )
    )
}

/// Fatal Vulkan/guard errors (`ERROR_DEVICE_LOST`, etc.) still propagate; OOM degrades gracefully.
pub(super) fn is_fatal_quality_error(error: &rpv_image_vk::Error) -> bool {
    matches!(error, rpv_image_vk::Error::Guard(_))
        || (matches!(error, rpv_image_vk::Error::Vulkan(_)) && !is_oom(error))
}

fn next_oom_step(has_paired: bool, has_neural: bool) -> OomStep {
    if has_paired {
        OomStep::DropPaired
    } else if has_neural {
        OomStep::DropNeural
    } else {
        OomStep::CompatibilityFallback
    }
}

fn paired_mode_unavailable_guard(interp_available: bool) -> Option<(rpv::interp::Mode, bool)> {
    (!interp_available).then_some((rpv::interp::Mode::Off, false))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairedSubmitGate {
    ReleaseMotionFailed,
    WaitPending,
    Proceed,
}

fn paired_submit_gate(motion_failed: bool, pending: bool) -> PairedSubmitGate {
    if motion_failed {
        PairedSubmitGate::ReleaseMotionFailed
    } else if pending {
        PairedSubmitGate::WaitPending
    } else {
        PairedSubmitGate::Proceed
    }
}

fn apply_pending_abandon(pending_abandon: &mut bool, abandon: impl FnOnce()) {
    if std::mem::take(pending_abandon) {
        abandon();
    }
}

fn apply_neural_decision(key: &mut Key, wanted: Option<Net>, pipeline_selected: bool) {
    if !pipeline_selected {
        key.set_neural(wanted.is_some(), wanted.is_some_and(Net::is_2x));
    }
}

fn plan_entry_matches_decided(
    plan: Option<(Net, [u32; 2])>,
    decided: Option<(Net, [u32; 2])>,
) -> bool {
    matches!((plan, decided), (Some(p), Some(d)) if p == d)
}

#[allow(clippy::too_many_arguments)]
fn peek_active_net(
    option: NeuralKey,
    plan: Option<(Net, [u32; 2])>,
    decided: Option<(Net, [u32; 2])>,
    visible: [u32; 2],
    extent: [u32; 2],
    canvas: [u32; 2],
    edge_blocked: Option<([u32; 2], [u32; 2])>,
    no_room: &[(Net, [u32; 2], [u32; 2])],
    refused: &[(Net, [u32; 2], NetOff)],
    slow: &[(Net, [u32; 2], NetOff)],
) -> Option<Net> {
    if option == NeuralKey::Off {
        return None;
    }
    let (net, plan_extent) = plan?;
    if plan_extent != extent || decided != Some((net, extent)) {
        return None;
    }
    if (net.is_2x() && edge_blocked == Some((visible, canvas)))
        || no_room.contains(&(net, extent, canvas))
        || refused.iter().any(|r| (r.0, r.1) == (net, extent))
        || slow.iter().any(|r| (r.0, r.1) == (net, extent))
    {
        return None;
    }
    Some(net)
}

/// Among `frames`, the run's frame `id` and the times of the frames `before` and `from`
/// (`[id, before, from]`).
fn find_paired_frames<'a, T>(
    frames: impl Iterator<Item = &'a T>,
    [id, before, from]: [u64; 3],
    info: impl Fn(&'a T) -> (u64, i64),
) -> (Option<&'a T>, Option<i64>, Option<i64>) {
    let (mut run, mut before_pts, mut from_pts) = (None, None, None);
    for f in frames {
        let (fid, pts) = info(f);
        if fid == id {
            run = Some(f);
        }
        if fid == before {
            before_pts = Some(pts);
        }
        if fid == from {
            from_pts = Some(pts);
        }
        if run.is_some() && before_pts.is_some() && from_pts.is_some() {
            break;
        }
    }
    (run, before_pts, from_pts)
}

fn build_settled<T, E>(
    key: &mut Key,
    wanted: Option<Net>,
    no_room: &mut Vec<(Net, [u32; 2], [u32; 2])>,
    edge_blocked: &mut Option<([u32; 2], [u32; 2])>,
    is_fatal: impl Fn(&E) -> bool,
    mut build: impl FnMut(&Key, bool) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let mut built = build(key, true);
    if built.as_ref().is_err_and(&is_fatal) {
        return built;
    }
    if built.is_err() && key.settings.neural {
        if let Some(net) = wanted {
            let [w, h] = key.settings.source.extent;
            neural::say_once(format!("network off at {w}x{h}, the picture did not fit"));
            let entry = (net, key.settings.source.extent, key.settings.canvas);
            if !no_room.contains(&entry) {
                no_room.push(entry);
            }
        }
        key.set_neural(false, false);
        built = build(key, false);
        if built.as_ref().is_err_and(&is_fatal) {
            return built;
        }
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
// Build the new graph before discarding a valid previous one so non-OOM failures leave `slot`
// intact; only on OOM while an old graph holds VRAM do we release it first and retry once.
fn replace_completed<T, E>(
    slot: &mut Option<T>,
    is_oom_err: impl Fn(&E) -> bool,
    mut create: impl FnMut() -> std::result::Result<T, E>,
) -> std::result::Result<(), E> {
    match create() {
        Ok(new) => {
            *slot = Some(new);
            Ok(())
        }
        Err(e) if is_oom_err(&e) && slot.is_some() => {
            drop(slot.take());
            *slot = Some(create()?);
            Ok(())
        }
        Err(e) => Err(e),
    }
}
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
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
    fn frame_upload_len_returns_exact_10bit_yuv420_bytes() {
        use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame, VideoFrameParts};
        let (w, h) = (1920usize, 1080usize);
        let cw = w / 2;
        let ch = h / 2;
        let f = Frame::Cpu(VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    data: vec![0u8; w * 2 * h],
                    stride: w * 2,
                },
                Plane {
                    data: vec![0u8; cw * 2 * ch],
                    stride: cw * 2,
                },
                Plane {
                    data: vec![0u8; cw * 2 * ch],
                    stride: cw * 2,
                },
            ],
        }));
        assert_eq!(Gpu::frame_upload_len(&f).unwrap(), 6_220_800);
    }
    #[test]
    fn pick_saved_slot_for_respects_exclusions_and_three_slot_ring() {
        let k = |raw: u64, shown: Option<u64>| {
            Some(Kept {
                raw,
                shown,
                network: true,
            })
        };
        // Prefers matching raw when unexcluded.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(1)), k(2, Some(2)), k(3, Some(3))], 2, &[0], true),
            1
        );
        // Prefers empty slot over evicting shown ones.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(1)), k(2, Some(2)), None], 9, &[0, 1], true),
            2
        );
        // Evicts oldest shown slot among unexcluded slots, never an unshown picture.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(5)), k(2, None), k(3, Some(2))], 9, &[0], true),
            2
        );
        // Respects allow_third=false and never underflows when exclude contains 2.
        assert_eq!(
            pick_saved_slot_for(
                [k(1, Some(5)), k(2, Some(3)), k(3, Some(1))],
                9,
                &[2],
                false
            ),
            1
        );
    }
    #[test]
    fn dual_endpoints_keep_the_selected_pipeline_when_a_2x_plan_arrives() {
        let a = big_key([1920, 1080], [2560, 1440]);
        let b = big_key([1920, 1080], [2560, 1440]);
        assert!(!a.settings.neural && !a.settings.edge);
        let ready = Some(Net::Restore2xAnime);
        let mut a_now = a.clone();
        let mut b_now = b;
        apply_neural_decision(&mut a_now, None, true);
        apply_neural_decision(&mut b_now, ready, true);
        assert!(!a_now.requires_pipeline(&a.settings));
        assert!(!b_now.requires_pipeline(&a.settings));
        apply_neural_decision(&mut b_now, ready, false);
        assert!(b_now.settings.neural && b_now.settings.edge);
        assert!(b_now.requires_pipeline(&a.settings));
    }

    #[test]
    fn a_plan_that_cannot_keep_up_forgets_its_cached_costs() {
        // The restoration and the paired refusals on "could not keep up" share this helper.
        let dir = std::env::temp_dir().join(format!("rpv-forget-costs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("entry");
        std::fs::write(&path, b"costs").unwrap();
        let mut entry = Some(path.clone());
        forget_costs(&mut entry);
        assert!(entry.is_none());
        assert!(!path.exists());
        // Measured, not cached: nothing to remove.
        let mut measured = None;
        forget_costs(&mut measured);
        assert!(measured.is_none());
        let _ = std::fs::remove_dir(&dir);
    }
    #[test]
    fn complete_motion_beside_the_larger_2x_network_runs_as_camera_mode_even_when_it_fits() {
        // 640x360 anime at 24 fps on 165 Hz: the larger 2x network (~2.8 ms) and RIFE fit one
        // unified cut, yet "all" beside that network runs as the camera mode.
        let (draws, present) = (Some(6), Some(6_060_606));
        let rife = vec![1.9 / 162.0; 162];
        let state = |net| {
            let mut n = NeuralState::new(neural::NeuralKey::Off);
            n.restoration = Some(true);
            n.decided = Some((net, [640, 360]));
            n.costs = vec![2.8 / 18.0; 18];
            (n.frame_draws, n.present_ns) = (draws, present);
            n
        };
        let fits =
            neural_slices::unified_cut(&state(Net::Restore2xAnime).costs, &rife, draws, present);
        assert!(fits.is_some(), "the scenario fits a unified cut");
        // The larger 2x network: no unified cut, Completa struck through, camera mode beside it.
        let sd = state(Net::Restore2xAnimeSd);
        assert_eq!(Gpu::co_cut(&sd, &rife, draws, present), None);
        assert_eq!(Gpu::co_fits_from_state(&sd), Some(false));
        let beside = neural::rife2x_beside_unified(sd.restoration, Gpu::co_fits_from_state(&sd));
        assert_eq!(beside, neural::Beside::Off);
        assert_eq!(
            neural::interp_beside(sd.decided, &[], rpv::interp::Mode::All),
            rpv::interp::Mode::Camera
        );
        // The 2x and 1x networks: the unified cut as before, bit for bit.
        for net in [Net::Restore2xAnime, Net::Restore1xAnime] {
            let n = state(net);
            assert_eq!(Gpu::co_cut(&n, &rife, draws, present), fits);
            assert_eq!(
                Gpu::co_fits_from_state(&n),
                None,
                "no plan yet: waits, as before"
            );
        }
    }

    #[test]
    fn a_fresh_paired_measurement_is_measured_again_after_give_up() {
        let root = std::env::temp_dir().join(format!("rpv-forget-fresh-{}", std::process::id()));
        let pair = (
            plan_cost::Cache::new(root.clone()),
            plan_cost::Key {
                model: [0; 32],
                extent: [1920, 1080],
                precision: rpv_nn::Precision::Int8,
                device: "test".into(),
                driver: 0,
                shaders: [0; 32],
                plan_layout: [0; 32],
                paired: true,
            },
        );
        let measure =
            |ms| plan_cost::paired_costs(Some(&pair), 1, 3.0, || Ok::<_, ()>(vec![ms])).unwrap();
        let mut fresh = measure(1.0);
        assert!(!fresh.cached && fresh.path.is_some());
        forget_costs(&mut fresh.path);
        let again = measure(2.0);
        assert!(!again.cached);
        assert_eq!(again.steps, vec![2.0]);
        std::fs::remove_dir_all(root).unwrap();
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
            is_fatal_quality_error,
            |k, with_net| {
                tries.push((k.settings.neural, with_net));
                Plan::new(k.settings.clone(), upload)
            },
        );
        let plan = built.expect("image-quality survives");
        assert!(!plan.settings().neural && !key.settings.neural);
        assert_eq!(tries, vec![(true, true), (false, false)]);
        assert_eq!(
            refused,
            vec![(Net::Restore1xAnime, [3840, 2160], [2560, 1440])]
        );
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
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 3_110_400),
        )
        .unwrap();
        assert!(plan.settings().neural && refused.is_empty());
    }
    #[test]
    fn the_2x_network_at_1080_lines_builds_and_a_refused_allocation_falls_to_the_1x() {
        // 1080p on 1440p and 4K: the 2x plan fits its ceiling and builds at once.
        for canvas in [[2560, 1440], [3840, 2160]] {
            let mut key = big_key([1920, 1080], canvas);
            assert!(key.set_neural(true, true));
            let (mut refused, mut blocked) = (vec![], None);
            let plan = build_settled(
                &mut key,
                Some(Net::Restore2xAnime),
                &mut refused,
                &mut blocked,
                is_fatal_quality_error,
                |k, _| Plan::new(k.settings.clone(), 6_220_800),
            )
            .unwrap();
            assert!(plan.neural_2x(), "{canvas:?}");
            assert!(refused.is_empty() && blocked.is_none());
        }
        // A card that cannot allocate the 2x picture: the network is refused for this size
        // (the next decision takes the 1x candidate), the picture goes on classic meanwhile,
        // and the edge stage is not blocked for the geometry.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let mut tries = vec![];
        let built = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, with_net| {
                tries.push((k.settings.neural, k.settings.edge, with_net));
                if with_net {
                    Err(rpv_image_vk::Error::Invalid("out of device memory"))
                } else {
                    Plan::new(k.settings.clone(), 6_220_800)
                }
            },
        );
        let plan = built.expect("image-quality survives");
        assert!(!plan.neural());
        assert_eq!(tries[0], (true, true, true));
        assert_eq!(tries.len(), 2);
        assert_eq!(
            refused,
            vec![(Net::Restore2xAnime, [1920, 1080], [2560, 1440])]
        );
        assert_eq!(blocked, None);
        // Fused Pass 14 + Pass 1 H fits 1080p 2x onto a 3440x1935 canvas; above 4K (4096x2304)
        // exceeds the neural ceiling and falls back cleanly to classic (`1x` on the next choice).
        let mut key = big_key([1920, 1080], [3440, 1935]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(plan.neural_2x());
        assert!(refused.is_empty());

        let mut key = big_key([1920, 1080], [4096, 2304]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(!plan.neural());
        assert_eq!(
            refused,
            vec![(Net::Restore2xAnime, [1920, 1080], [4096, 2304])]
        );
    }
    #[test]
    fn the_overlays_keep_a_pipeline_for_both_canvases_the_2x_switches_between() {
        // Fused Pass 14 + Pass 1 H keeps 2x `linear_index == 1` in fp16 alongside classic 1440p;
        // separable 2D downscaling stays fp32, so the OSD/subtitle prebuilt pair still covers both.
        let fmt = |p: &Plan| {
            if p.linear_fp16() {
                vk::Format::R16G16B16A16_SFLOAT
            } else {
                vk::Format::R32G32B32A32_SFLOAT
            }
        };
        let mut key = big_key([1920, 1080], [2560, 1440]);
        key.settings.linear_fp16 = true;
        let classic = Plan::new(key.settings.clone(), 6_220_800).unwrap();
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let two = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(two.neural_2x());
        assert_eq!(fmt(&classic), vk::Format::R16G16B16A16_SFLOAT);
        assert_eq!(fmt(&two), vk::Format::R16G16B16A16_SFLOAT);

        let mut down_key = big_key([1920, 1080], [1280, 720]);
        down_key.settings.linear_fp16 = true;
        let down = Plan::new(down_key.settings.clone(), 6_220_800).unwrap();
        assert_eq!(fmt(&down), vk::Format::R32G32B32A32_SFLOAT);
        assert_eq!(super::super::osd::other_linear(fmt(&two)), Some(fmt(&down)));
        assert_eq!(super::super::osd::other_linear(fmt(&down)), Some(fmt(&two)));
    }
    #[test]
    fn resize_never_coexists_with_the_previous_full_budget_graph() {
        struct Allocation<'a>(&'a Cell<u64>, u32);
        impl Drop for Allocation<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 256);
            }
        }
        let used = Cell::new(256);
        let mut slot = Some(Allocation(&used, 1));
        // Non-OOM failure preserves the existing valid graph intact.
        let err = replace_completed(
            &mut slot,
            is_oom,
            || -> std::result::Result<Allocation<'_>, rpv_image_vk::Error> {
                Err(rpv_image_vk::Error::Invalid("bad format"))
            },
        );
        assert!(err.is_err());
        assert_eq!(slot.as_ref().map(|a| a.1), Some(1));
        assert_eq!(used.get(), 256);

        // Tight-VRAM OOM drops the old graph before retrying so full-budget graphs never coexist.
        replace_completed(&mut slot, is_oom, || {
            if used.get() + 256 > 256 {
                return Err(rpv_image_vk::Error::Vulkan(
                    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
                ));
            }
            used.set(used.get() + 256);
            Ok(Allocation(&used, 2))
        })
        .unwrap();
        assert_eq!(slot.as_ref().map(|a| a.1), Some(2));
        assert_eq!(used.get(), 256);
        drop(slot);
        assert_eq!(used.get(), 0);
    }

    #[test]
    fn oom_ladder_drops_paired_then_neural_then_compat_while_device_lost_is_fatal() {
        let oom = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        let host_oom = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        let lost = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST);
        assert!(is_oom(&oom) && !is_fatal_quality_error(&oom));
        assert!(is_oom(&host_oom) && !is_fatal_quality_error(&host_oom));
        assert!(!is_oom(&lost) && is_fatal_quality_error(&lost));

        // 3-step ladder priority: restoration always beats interpolation.
        let (mut has_paired, mut has_neural) = (true, true);
        let mut steps = Vec::new();
        loop {
            let step = next_oom_step(has_paired, has_neural);
            steps.push(step);
            match step {
                OomStep::DropPaired => has_paired = false,
                OomStep::DropNeural => has_neural = false,
                OomStep::CompatibilityFallback => break,
            }
        }
        assert_eq!(
            steps,
            vec![
                OomStep::DropPaired,
                OomStep::DropNeural,
                OomStep::CompatibilityFallback,
            ]
        );

        // ERROR_DEVICE_LOST short-circuits `build_settled` immediately without retry.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let mut calls = 0usize;
        let res: ImageResult<()> = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |_, _| {
                calls += 1;
                Err(rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            },
        );
        assert!(matches!(
            res,
            Err(rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert_eq!(calls, 1, "DEVICE_LOST must never be retried or downgraded");
        assert!(refused.is_empty() && blocked.is_none());
    }

    #[test]
    fn rife2x_frames_go_back_once_behind_the_screen_or_on_reset() {
        use neural_slices::Ready;
        let frame = Rc::new(());
        let mut f = PairFrames {
            input: Some(frame.clone()),
            writing: Some((1, 2, 4, frame.clone())),
            ..Default::default()
        };
        let ready = |before, id, eighths| {
            Some(Ready {
                before,
                id,
                eighths,
            })
        };
        // The slice is complete and its pair not yet: the input goes back, the pair stays leased.
        f.completed(None);
        assert!(f.input.is_none() && f.writing.is_some());
        f.completed(ready(1, 2, 4));
        let (dup, motion) = (
            Some(neural_slices::PairKind::Duplicate),
            Some(neural_slices::PairKind::Motion),
        );
        let m3 = [motion, motion, motion];
        let want = Some(4);
        assert!(f.shown(1, [Some(2), Some(3), None], m3, want).is_some());
        assert!(f.shown(1, [Some(2), Some(3), None], m3, None).is_none());
        assert!(f.shown(1, [Some(3), None, None], m3, want).is_none());
        // Repeats of the drawing on screen come before the pair: its picture shows already.
        assert!(
            f.shown(0, [Some(1), Some(2), None], [dup, motion, None], want)
                .is_some()
        );
        assert!(
            f.shown(9, [Some(0), Some(1), Some(2)], [dup, dup, motion], want)
                .is_some()
        );
        assert!(f.shown(0, [Some(1), Some(2), None], m3, want).is_none());
        // Frame 1 is behind the screen: its pair goes back.
        assert!(f.shown(2, [Some(3), None, None], m3, want).is_none());
        assert_eq!(Rc::strong_count(&frame), 1);
        // A pair whose Ready never comes goes back on reset; one named otherwise, at once.
        f.writing = Some((3, 4, 4, frame.clone()));
        f.input = Some(frame.clone());
        f = PairFrames::default();
        assert_eq!(Rc::strong_count(&frame), 1);
        f.writing = Some((3, 4, 4, frame.clone()));
        f.completed(ready(5, 6, 4));
        assert_eq!(Rc::strong_count(&frame), 1);
        // Another instant of the same pair is not the one written.
        f.writing = Some((3, 4, 2, frame.clone()));
        f.completed(ready(3, 4, 4));
        assert_eq!(Rc::strong_count(&frame), 1);
    }

    #[test]
    fn rife2x_frames_show_the_latest_instant_up_to_the_wanted_one() {
        use neural_slices::{PairKind::Duplicate as D, PairKind::Motion as M, Ready};
        let mut f = PairFrames::default();
        // Pair (11, 12) after a drawing held on threes (10, 11 repeating it), its instants in order.
        for e in [2, 4, 6] {
            f.writing = Some((11, 12, e, e));
            f.completed(Some(Ready {
                before: 11,
                id: 12,
                eighths: e,
            }));
        }
        let (ahead, kinds) = ([Some(11), Some(12), Some(13)], [Some(D), Some(M), Some(M)]);
        let at = |f: &mut PairFrames<u32>, on, want| {
            let (ahead, kinds) = if on == 10 {
                (ahead, kinds)
            } else {
                ([Some(12), Some(13), None], [Some(M), Some(M), None])
            };
            f.shown(on, ahead, kinds, want)
        };
        assert_eq!(at(&mut f, 10, Some(2)), Some(2));
        assert_eq!(at(&mut f, 10, Some(4)), Some(4));
        assert_eq!(at(&mut f, 10, Some(6)), Some(6));
        assert_eq!(at(&mut f, 11, Some(6)), Some(6));
        // Never a later instant early.
        assert_eq!(at(&mut f, 10, Some(1)), None);
        // Only 2 ready: wanted 6 shows 2, the latest ready.
        let mut late = PairFrames {
            writing: Some((11, 12, 2, 2)),
            ..Default::default()
        };
        late.completed(Some(Ready {
            before: 11,
            id: 12,
            eighths: 2,
        }));
        assert_eq!(at(&mut late, 10, Some(6)), Some(2));
        // The drawing after them on screen: the three go back.
        f.shown(12, [Some(13), None, None], [Some(M), None, None], None);
        assert!(f.ready.is_empty());
    }

    #[test]
    fn etapa32_plan_matches_decided_rejects_stale_plan() {
        let p = Some((Net::Restore1xAnime, [1280, 720]));
        assert!(plan_entry_matches_decided(
            p,
            Some((Net::Restore1xAnime, [1280, 720]))
        ));
        assert!(!plan_entry_matches_decided(p, None));
        assert!(!plan_entry_matches_decided(
            p,
            Some((Net::Restore2xAnime, [1280, 720]))
        ));
        assert!(!plan_entry_matches_decided(
            p,
            Some((Net::Restore1xAnime, [1920, 1080]))
        ));
        assert!(!plan_entry_matches_decided(
            None,
            Some((Net::Restore1xAnime, [1280, 720]))
        ));
        // `co_fits_from_state` waits (`None`) when `plans` is missing or mismatched.
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        n.decided = Some((Net::Restore1xAnime, [1280, 720]));
        n.frame_draws = Some(6);
        n.present_ns = Some(6_060_606);
        assert_eq!(Gpu::co_fits_from_state(&n), None);
        assert_eq!(Gpu::co_net(&n), Some(Net::Restore1xAnime));
    }

    #[test]
    fn failed_slice_wait_preserves_the_graph_only_for_a_cancelled_mode_change() {
        let pending = Some((0, SliceOwner::Restore));
        let mut slots = SliceSlots {
            cmds: Vec::new(),
            fences: vec![vk::Fence::null(); SLICE_SLOTS],
            next: 1,
            pending,
            waitable: [true, false, false],
        };
        let fail = |fences: &[vk::Fence]| {
            assert_eq!(fences.len(), 1);
            Err(vk::Result::ERROR_DEVICE_LOST)
        };
        assert_eq!(
            slots.wait_then_take(true, fail),
            Err(vk::Result::ERROR_DEVICE_LOST)
        );
        assert_eq!(slots.pending, pending);
        assert_eq!(slots.wait_then_take(false, fail), Ok(pending));
        assert_eq!(slots.pending, None);
    }

    #[test]
    fn etapa32_paired_submit_gate_covers_motion_failed_and_pending() {
        assert_eq!(
            paired_submit_gate(true, false),
            PairedSubmitGate::ReleaseMotionFailed
        );
        assert_eq!(
            paired_submit_gate(true, true),
            PairedSubmitGate::ReleaseMotionFailed
        );
        assert_eq!(
            paired_submit_gate(false, true),
            PairedSubmitGate::WaitPending
        );
        assert_eq!(paired_submit_gate(false, false), PairedSubmitGate::Proceed);
    }

    #[test]
    fn paired_pending_abandon_drains_before_next_push() {
        let mut pending_abandon = true;
        let mut generation = 1u64;
        let mut admitted = true;
        let mut abandons_before_push = 0u32;
        let mut abandons_after_push = 0u32;

        // paired_start_at drains before pushing the next generation.
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_before_push += 1;
        });
        assert!(!pending_abandon);
        assert!(!admitted);
        assert_eq!(abandons_before_push, 1);

        // Next push starts a new admitted generation.
        generation += 1;
        admitted = true;

        // Subsequent drains in paired_after_draw / paired_submit are no-ops.
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_after_push += 1;
        });
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_after_push += 1;
        });

        assert_eq!(generation, 2);
        assert!(admitted);
        assert_eq!(abandons_after_push, 0);
    }

    #[test]
    fn etapa32_no_room_scoped_by_canvas_and_debounced_on_shrink() {
        use std::time::{Duration, Instant};
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let src = [1920, 1080];
        n.note_no_room(Net::Restore2xAnime, src, [3840, 2160]);
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        assert!(
            !n.is_no_room(Net::Restore2xAnime, src, [2560, 1440]),
            "smaller canvas is not blocked by 4K NoRoom"
        );
        assert!(!n.is_no_room(Net::Restore1xAnime, src, [3840, 2160]));
        let t0 = Instant::now();
        // Growing never schedules a clear.
        n.on_window_resize([2560, 1440], [3840, 2160], t0);
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(500)));
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        // Shrinking schedules a 250 ms settle debounce.
        n.on_window_resize([3840, 2160], [2560, 1440], t0);
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(249)));
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        // A second shrink pushes the deadline forward.
        n.on_window_resize([2560, 1440], [1920, 1080], t0 + Duration::from_millis(200));
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(400)));
        assert!(n.poll_no_room_debounce(t0 + Duration::from_millis(450)));
        assert!(n.no_room.is_empty());
    }

    #[test]
    fn etapa32_peek_active_net_is_pure_and_respects_no_room() {
        let src = [1920, 1080];
        let canvas = [3840, 2160];
        let plan = Some((Net::Restore2xAnime, src));
        let decided = Some((Net::Restore2xAnime, src));
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                canvas,
                None,
                &[],
                &[],
                &[],
            ),
            Some(Net::Restore2xAnime)
        );
        // Blocked for this canvas only:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                canvas,
                None,
                &[(Net::Restore2xAnime, src, canvas)],
                &[],
                &[],
            ),
            None
        );
        // Unblocked at a smaller canvas:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                [2560, 1440],
                None,
                &[(Net::Restore2xAnime, src, canvas)],
                &[],
                &[],
            ),
            Some(Net::Restore2xAnime)
        );
        // Mismatched plan/decided yields None:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                Some((Net::Restore1xAnime, src)),
                decided,
                src,
                src,
                canvas,
                None,
                &[],
                &[],
                &[],
            ),
            None
        );
    }

    #[test]
    fn etapa32_paired_mode_unavailable_reports_off() {
        assert_eq!(
            paired_mode_unavailable_guard(false),
            Some((rpv::interp::Mode::Off, false))
        );
        assert_eq!(paired_mode_unavailable_guard(true), None);
    }

    #[test]
    fn etapa32_find_paired_frames_scans_beyond_first_three() {
        let queue = [(10u64, 100i64), (11, 200), (12, 300), (13, 400), (14, 500)];
        let (run, before_pts, from_pts) =
            find_paired_frames(queue.iter(), [14, 13, 11], |&(id, pts)| (id, pts));
        assert_eq!(run, Some(&(14, 500)));
        assert_eq!((before_pts, from_pts), (Some(400), Some(200)));
        // The held drawing's first frame already behind the queue: no time for it.
        let (_, _, from_pts) =
            find_paired_frames(queue.iter(), [14, 13, 9], |&(id, pts)| (id, pts));
        assert_eq!(from_pts, None);
    }

    #[test]
    fn pending_2x_action_covers_warming_promote_wait_and_discard() {
        assert_eq!(
            pending_2x_action([None, None], 10, Some(11), None),
            Pending2xAction::KeepWarming
        );
        assert_eq!(
            pending_2x_action([None, Some(11)], 10, Some(11), None),
            Pending2xAction::KeepWarming
        );
        assert_eq!(
            pending_2x_action([None, Some(11)], 10, Some(11), Some(12)),
            Pending2xAction::KeepWarming
        );
        assert_eq!(
            pending_2x_action([None, Some(11)], 11, Some(12), None),
            Pending2xAction::Promote
        );
        assert_eq!(
            pending_2x_action([None, Some(11)], 12, Some(13), None),
            Pending2xAction::Discard
        );
    }

    #[test]
    fn shader_cache_lru_evicts_least_recently_used() {
        let mut entries = Vec::new();
        for v in 1u32..=8 {
            lru_insert(&mut entries, 8, v, |a, b| a == b);
        }
        assert_eq!(lru_touch(&mut entries, |&v| v == 2).copied(), Some(2));
        lru_insert(&mut entries, 8, 9, |a, b| a == b);
        assert_eq!(entries, vec![3, 4, 5, 6, 7, 8, 2, 9]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending2xAction {
    KeepWarming,
    Promote,
    Discard,
}

/// Converts a decoded `Frame` (GPU or CPU) into packed 8-bit 4:2:0 bytes for `RPV_INTERP_DEBUG`.
pub fn frame_to_yuv420_bytes(frame: &Frame) -> (Vec<u8>, u32, u32) {
    let owned;
    let v = match frame {
        Frame::Gpu(g) => {
            owned = g.download();
            &owned
        }
        Frame::Cpu(c) => c,
    };
    let (w, h) = (v.width as usize, v.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::with_capacity(w * h + cw * ch * 2);
    let bd = v.format.bit_depth();
    let max_val = ((1u32 << bd) - 1) as f32;
    let is_16 = bd > 8;
    let high_shift = if matches!(v.format, rpv_core::PixelFormat::P010) {
        6u32
    } else {
        0u32
    };
    let sample = |plane: &rpv_core::Plane, x: usize, y: usize, pw: usize, ph: usize| -> u8 {
        let sx = x.min(pw.saturating_sub(1));
        let sy = y.min(ph.saturating_sub(1));
        if is_16 {
            let at = sy * plane.stride + sx * 2;
            let raw = u16::from_le_bytes([plane.data[at], plane.data[at + 1]]) >> high_shift;
            ((f32::from(raw) * 255.0 / max_val).round()).clamp(0.0, 255.0) as u8
        } else {
            plane.data[sy * plane.stride + sx]
        }
    };
    let y_plane = &v.planes[0];
    for y in 0..h {
        for x in 0..w {
            out.push(sample(y_plane, x, y, w, h));
        }
    }
    match v.format {
        rpv_core::PixelFormat::Nv12 | rpv_core::PixelFormat::P010 => {
            let uv = &v.planes[1];
            for ch_idx in 0..2 {
                for y in 0..ch {
                    for x in 0..cw {
                        let px = if is_16 {
                            let at = y * uv.stride + (x * 2 + ch_idx) * 2;
                            let raw =
                                u16::from_le_bytes([uv.data[at], uv.data[at + 1]]) >> high_shift;
                            ((f32::from(raw) * 255.0 / max_val).round()).clamp(0.0, 255.0) as u8
                        } else {
                            uv.data[y * uv.stride + x * 2 + ch_idx]
                        };
                        out.push(px);
                    }
                }
            }
        }
        _ => {
            let (pw, ph) = match v.format {
                rpv_core::PixelFormat::Yuv422p
                | rpv_core::PixelFormat::Yuv422p10
                | rpv_core::PixelFormat::Yuv422p12 => (cw, h),
                rpv_core::PixelFormat::Yuv440p
                | rpv_core::PixelFormat::Yuv440p10
                | rpv_core::PixelFormat::Yuv440p12 => (w, ch),
                rpv_core::PixelFormat::Yuv444p
                | rpv_core::PixelFormat::Yuv444p10
                | rpv_core::PixelFormat::Yuv444p12
                | rpv_core::PixelFormat::Gbrp10
                | rpv_core::PixelFormat::Gbrp12 => (w, h),
                _ => (cw, ch),
            };
            for plane_idx in 1..=2 {
                let p = &v.planes[plane_idx];
                for y in 0..ch {
                    let sy = if ph == h { (y * 2).min(h - 1) } else { y };
                    for x in 0..cw {
                        let sx = if pw == w { (x * 2).min(w - 1) } else { x };
                        out.push(sample(p, sx, sy, pw, ph));
                    }
                }
            }
        }
    }
    (out, v.width, v.height)
}

fn pick_saved_slot_for(
    kept: [Option<Kept>; 3],
    raw: u64,
    exclude: &[usize],
    allow_third: bool,
) -> usize {
    let limit = if allow_third { kept.len() } else { 2 };
    if let Some(i) = (0..limit)
        .filter(|i| !exclude.contains(i))
        .find(|&i| kept[i].is_some_and(|k| k.raw == raw))
    {
        return i;
    }
    if let Some(i) = (0..limit)
        .filter(|i| !exclude.contains(i))
        .find(|&i| kept[i].is_none())
    {
        return i;
    }
    let age = |i: usize| kept[i].and_then(|k| k.shown).unwrap_or(u64::MAX);
    (0..limit)
        .filter(|i| !exclude.contains(i))
        .min_by_key(|&i| age(i))
        .unwrap_or(0)
}

fn pending_2x_action(
    finished_ids: [Option<u64>; 2],
    target: u64,
    keep_waiting_a: Option<u64>,
    keep_waiting_b: Option<u64>,
) -> Pending2xAction {
    let Some(ready_id) = finished_ids[1] else {
        return Pending2xAction::KeepWarming;
    };
    if ready_id == target {
        Pending2xAction::Promote
    } else if keep_waiting_a == Some(ready_id) || keep_waiting_b == Some(ready_id) {
        Pending2xAction::KeepWarming
    } else {
        Pending2xAction::Discard
    }
}

fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RPV_RIFE2X_TRACE").is_some())
}
/// Proof trace (`RPV_RIFE2X_TRACE=1`): one stderr line per paired event, by refresh.
fn trace(seq: u64, what: std::fmt::Arguments) {
    if tracing() {
        eprintln!("rpv: rife2x trace {seq} {what}");
    }
}
/// [`trace`] with the monotonic time in milliseconds appended (` at <ms>`); the clock is read
/// only while tracing.
fn trace_at(seq: u64, what: std::fmt::Arguments) {
    if tracing() {
        let ms = rpv_core::clock::monotonic_ns() as f64 / 1e6;
        eprintln!("rpv: rife2x trace {seq} {what} at {ms:.3}");
    }
}
