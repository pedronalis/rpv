//! Motion between decoded pictures on the optical-flow accelerator, and in-between pictures from it.
//!
//! `analyze` measures a pair once (dense flow both ways, the camera's global flow, pair statistics);
//! `synth` builds the picture at an instant of the pair, shifting only points that move with the
//! camera by the caller's camera correction. Output is a `GpuFrame` in the source layout.
use crate::{
    DeviceContext, GpuFrame, Lease,
    frame::Pool,
    resource::{Buffer, CommandPool, Image, Timeline, memory_type},
    vk_error,
};
use ash::vk::{self, TaggedStructure};
use rpv_core::{Error, Result};
use std::sync::{Arc, Mutex, atomic::Ordering};

const FLOW: vk::Format = vk::Format::R16G16_SFIXED5_NV;
const SLOTS: usize = 6;
/// Images of the module's pool at most.
const POOL_IMAGES: usize = 24;
/// Images a blend leaves free in the pool for the syntheses (and the pictures that wait for them).
const SYNTH_HEADROOM: usize = 4;
const BINS: usize = 2048;
const STATS_HDR: usize = 10;
const STATS_INDIRECT: usize = STATS_HDR + 2 * BINS;
const INDIRECT_SLOTS: usize = 17;
const STATS_PRECOMPUTED: usize = STATS_INDIRECT + INDIRECT_SLOTS * 3;
const STATS_TOTAL_WORDS: usize = STATS_PRECOMPUTED + INDIRECT_SLOTS * 3;

fn indirect_offset(slot: u32) -> u64 {
    ((STATS_INDIRECT as u32 + slot * 3) * 4) as u64
}
/// A pair whose mean luma difference between a(p) and b(p + camera) exceeds this, in 8-bit
/// levels, gets no invented picture: every in-between shows a. Measured on 26/11 from the
/// player's own pairs: clean Blu-ray pans (Mushoku) reach 1.26 at most, grainy ones that tear
/// (Arslan) start at 2.41.
const CAMERA_HOLD: f32 = 1.8;
/// The shader's unit for that sum (1/64 level per cell): cells × 255 × 64 must fit a u32.
const HOLD_UNIT: u64 = 64;

/// [`CAMERA_HOLD`], or `RPV_CAMERA_HOLD=<level>` read once per process (`0` turns the rule off,
/// for A/B runs of one build).
fn camera_hold() -> f32 {
    static LEVEL: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| parse_hold(std::env::var("RPV_CAMERA_HOLD").ok().as_deref()))
}
fn parse_hold(v: Option<&str>) -> f32 {
    v.and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|l| l.is_finite() && *l >= 0.0)
        .unwrap_or(CAMERA_HOLD)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairStats {
    /// The camera's motion from a to b, source pixels.
    pub global: [f32; 2],
    /// Share of textured points whose forward and backward flow agree within a flow pixel.
    pub consistent: f32,
    /// Share of points that agree and move with the camera.
    pub camera: f32,
    /// Mean |a − b| luma, 1/255 units.
    pub diff_mean: f32,
    /// Largest 8×8 block mean |a − b| luma, 1/255 units.
    pub diff_max: f32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairVerdict {
    Motion,
    Cut,
    Duplicate,
}
impl PairStats {
    pub fn verdict(&self) -> PairVerdict {
        let still = self.global[0].hypot(self.global[1]) < 0.3;
        if still && self.diff_mean < 0.5 && self.diff_max < 4.0 {
            PairVerdict::Duplicate
        } else if self.consistent < 0.1 || (self.consistent < 0.25 && self.diff_mean > 8.0) {
            PairVerdict::Cut
        } else {
            PairVerdict::Motion
        }
    }

    fn redraw_on_pan(&self, prev: Self, height: u32) -> bool {
        let [x, y] = self.global;
        let step = x.hypot(y);
        let drift = (x - prev.global[0]).hypot(y - prev.global[1]);
        // Stay inside the stroke gate's reach and require a steady, dominant pan.
        let steady = step >= 1.0
            && step <= 28.0 * height as f32 / 1080.0
            && drift < (0.1 * step).min(1.0)
            && self.camera > 0.5;
        // A pose change adds local motion and breaks matches at the outlines.
        // In parallax the secondary motion still agrees in both directions.
        let local = self.consistent - self.camera;
        let prev_local = prev.consistent - prev.camera;
        steady
            && local > prev_local + 0.1
            && self.consistent < prev.consistent
            && 4.0 * (1.0 - self.consistent) > 1.0 - self.camera
    }
}

/// A single-plane image the flow accelerator and the shaders share.
struct Plane {
    ctx: Arc<DeviceContext>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    native: vk::ImageView,
    shader: vk::ImageView,
}
impl Plane {
    fn new(
        ctx: &Arc<DeviceContext>,
        extent: vk::Extent2D,
        format: vk::Format,
        shader_format: vk::Format,
        flow_usage: vk::OpticalFlowUsageFlagsNV,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self> {
        let accelerated = !flow_usage.is_empty();
        let families = [
            ctx.compute_family,
            ctx.optical_flow
                .filter(|_| accelerated)
                .map_or(ctx.compute_family, |f| f.0),
        ];
        let mut of = vk::OpticalFlowImageFormatInfoNV::default().usage(flow_usage);
        let mut info = vk::ImageCreateInfo::default()
            .flags(if shader_format != format {
                vk::ImageCreateFlags::MUTABLE_FORMAT
            } else {
                vk::ImageCreateFlags::empty()
            })
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if accelerated {
            info = info.push(&mut of);
        }
        info = info.sharing_mode(vk::SharingMode::EXCLUSIVE);
        let _ = accelerated;
        let _ = families;
        let mut p = Self {
            ctx: ctx.clone(),
            image: unsafe { ctx.device.create_image(&info, None) }.map_err(vk_error)?,
            memory: vk::DeviceMemory::null(),
            native: vk::ImageView::null(),
            shader: vk::ImageView::null(),
        };
        let req = unsafe { ctx.device.get_image_memory_requirements(p.image) };
        p.memory = unsafe {
            ctx.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type(
                        ctx,
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    )?),
                None,
            )
        }
        .map_err(vk_error)?;
        unsafe { ctx.device.bind_image_memory(p.image, p.memory, 0) }.map_err(vk_error)?;
        let view = |format| unsafe {
            ctx.device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(p.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
        };
        p.native = view(format).map_err(vk_error)?;
        p.shader = if shader_format == format {
            p.native
        } else {
            view(shader_format).map_err(vk_error)?
        };
        Ok(p)
    }
}
impl Drop for Plane {
    fn drop(&mut self) {
        unsafe {
            if self.shader != self.native {
                self.ctx.device.destroy_image_view(self.shader, None);
            }
            self.ctx.device.destroy_image_view(self.native, None);
            self.ctx.device.destroy_image(self.image, None);
            self.ctx.device.free_memory(self.memory, None);
        }
    }
}

/// The flow of one analysed pair; retained by every in-between picture built from it.
pub struct PairFlow {
    fwd: Plane,
    bwd: Plane,
    evidence: Buffer,
    /// Two words per flow vector and one more (see `warp` in the shader): how much of the camera's
    /// displacement each place of the camera-only picture takes, and the ramp's length. Read only
    /// when `hold` says the classification ran.
    warp: Buffer,
    /// Eight words (see `hold` in the shader): the pair's unexplained difference and the cells it
    /// counted, whether its shot was already held, and the same words of the pair before it.
    /// The analysis zeroes them: a pair marked classified whose classification was never submitted
    /// (its command buffer dropped on a later error) reads as not held, everything carried.
    hold: Buffer,
    /// True when produced by NVOF (`R16G16_SFIXED5_NV`), false when produced by the native estimator.
    is_nvof: bool,
    /// The pair whose camera classification the evidence holds (set by `Motion::finish`).
    classified: std::sync::atomic::AtomicU64,
    /// Timeline counter value signaled when `classify` + `warp_*` finishes for this pair (0: none).
    classify_ready: std::sync::atomic::AtomicU64,
    /// Half-res bidirectional flow `rgba16f` computed by `CamFlow v1` (source pixel units).
    cam_flow: Option<Plane>,
    /// Full-internal-res metadata `rgba8unorm` (`occ_m, rigidity_r, fb_trust, fixed_stroke`).
    cam_meta: Option<Plane>,
    /// Half of `cam_meta` per side, `rgba8unorm`: stroke rim, gate, moving contour, rigid motion.
    cam_zone: Option<Plane>,
    /// True once `CamFlow` produced valid flow/meta for the current pair.
    has_camflow: std::sync::atomic::AtomicBool,
    /// Timeline counter value on `analysis_timeline` signaled when `CamFlow` finishes writing `cam_flow`/`cam_meta`.
    camflow_ready: std::sync::atomic::AtomicU64,
}
#[derive(Clone)]
pub struct Pair {
    pub a: u64,
    pub b: u64,
    pub stats: PairStats,
    flow: Option<Arc<PairFlow>>,
    /// The sampled picture agrees with one integer translation, including its edges.
    rigid: bool,
    /// The shot the analysis put the pair in ([`Motion::shot_of`]).
    shot: u64,
}

const SYNTH_PACKED: usize = 2;
const SYNTH_LUMA: usize = 24;
const SYNTH_CHROMA: usize = 25;

fn split_synth(width: u32, bytes: u32) -> bool {
    width.is_multiple_of(2) && (width * bytes).is_multiple_of(4)
}

fn synth_pipeline_required(width: u32, index: usize) -> bool {
    // The engine can receive both one- and two-byte samples at the same width.
    match index {
        SYNTH_PACKED => !split_synth(width, 1) || !split_synth(width, 2),
        SYNTH_LUMA | SYNTH_CHROMA => split_synth(width, 1) || split_synth(width, 2),
        _ => true,
    }
}

/// Pipelines + layouts + descriptor pool.
struct MotionPipelines {
    ctx: Arc<DeviceContext>,
    layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    linear_sampler: vk::Sampler,
    /// Fixed slots. Synthesis pipelines unreachable at this width are null.
    pipelines: [vk::Pipeline; 35],
    descriptors: vk::DescriptorPool,
}
impl Drop for MotionPipelines {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            for p in self.pipelines {
                if p != vk::Pipeline::null() {
                    d.destroy_pipeline(p, None);
                }
            }
            if self.pipeline_layout != vk::PipelineLayout::null() {
                d.destroy_pipeline_layout(self.pipeline_layout, None);
            }
            if self.descriptors != vk::DescriptorPool::null() {
                d.destroy_descriptor_pool(self.descriptors, None);
            }
            if self.layout != vk::DescriptorSetLayout::null() {
                d.destroy_descriptor_set_layout(self.layout, None);
            }
            if self.linear_sampler != vk::Sampler::null() {
                d.destroy_sampler(self.linear_sampler, None);
            }
        }
    }
}

/// Leases, flow buffers and pipelines kept alive across a command buffer running
/// [`Motion::record_synth_canvas`].
pub struct CanvasHold(
    #[allow(dead_code)] Arc<PairFlow>,
    #[allow(dead_code)] [Lease; 4],
    #[allow(dead_code)] Option<Arc<PairFlow>>,
    [Option<(vk::Semaphore, u64)>; 2],
    #[allow(dead_code)] Arc<MotionPipelines>,
);
impl CanvasHold {
    /// Timeline semaphore waits ensuring `CamFlow` (`analysis_timeline`) and `classify` + `warp_*`
    /// (`timeline`) finished before the canvas synthesis command buffer reads `cam_*`/`hold`/`warp`.
    pub fn waits(&self) -> impl Iterator<Item = (vk::Semaphore, u64)> {
        self.3.into_iter().flatten()
    }
}

pub struct CanvasTarget {
    pub a_view: vk::ImageView,
    pub b_view: vk::ImageView,
    pub dst_image: vk::Image,
    pub dst_view: vk::ImageView,
    pub canvas: [u32; 2],
    pub origin: [u32; 2],
    pub output: [u32; 2],
    pub black_nits: f32,
    pub dst_fp16: bool,
}

struct Slot {
    cmd: vk::CommandBuffer,
    set: vk::DescriptorSet,
    output: Option<Buffer>,
    value: u64,
    held: Vec<Lease>,
    flow: Option<Arc<PairFlow>>,
    /// The flow of the pair before, while this slot's command copies its hold words.
    earlier: Option<Arc<PairFlow>>,
}

/// Pending stage of an in-flight pair analysis.
enum AnalysisStage {
    /// Waiting for `stats` (or diff) compute pass to finish on `timeline` or `analysis_timeline`.
    Stats { on_analysis_queue: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisDetail {
    /// Full pyramid search + full classify/warp (used by tests and default `begin`).
    Full,
    /// `Mode::Camera`: coarse L3+L2 flow + full classify/warp (`match_bits` + `hold_cell`).
    CameraOnly,
    /// `Mode::Steady` (`Leve`): coarse L3+L2 flow + warp-only classify (skips `hold_cell`; skips all if still).
    SteadyOnly,
    /// `Mode::Off` + `StillLock`: coarse L3+L2 flow, skips classify/warp completely.
    LockOnly,
    /// `Mode::All` (`Completa`): full L3..L0 flow + hold-only classify (skips `match_bits` + `warp_*`).
    AllMode,
}

impl AnalysisDetail {
    fn coarse_flow(self) -> bool {
        matches!(self, Self::CameraOnly | Self::SteadyOnly | Self::LockOnly)
    }
}

/// First and second picture, flow, the timeline value awaited, and the current stage.
/// Retaining `GpuFrame`s keeps both image views and leases alive until stats finish.
struct Analysis {
    a: GpuFrame,
    b: GpuFrame,
    flow: Option<Arc<PairFlow>>,
    value: u64,
    stage: AnalysisStage,
    detail: AnalysisDetail,
    _earlier: Option<Arc<PairFlow>>,
}

/// Keeps input frame leases and flow buffers alive while the async `classify` + `warp_*`
/// submission executes on the compute queue after `Motion::finish` already returned `Some(Pair)`.
struct ClassifyInFlight {
    value: u64,
    _a: GpuFrame,
    _b: GpuFrame,
    _flow: Arc<PairFlow>,
    _earlier: Option<Arc<PairFlow>>,
    /// The meta texels `debug_override_cam_meta` copied in, alive until the copy ran.
    _debug_meta: Option<Buffer>,
}

/// Per-pass timing breakdown collected by `Motion::enable_bench_probe` + `take_bench_timings`.
#[derive(Clone, Copy, Debug, Default)]
pub struct BenchTimings {
    pub luma_ms: f64,
    pub est_down_ms: f64,
    pub est_global_ms: f64,
    pub est_pick_ms: f64,
    pub est_settle_ms: f64,
    pub est_search_ms: f64,
    pub nvof_ms: f64,
    pub pair_ms: f64,
    pub stats_read_cpu_ms: f64,
    pub classify_ms: f64,
    pub warp_seed_ms: f64,
    pub warp_rows_ms: f64,
    pub warp_cols_ms: f64,
    pub blend_align_ms: f64,
    pub blend_mean_ms: f64,
    pub blend_max_ms: f64,
    pub blend_mix_ms: f64,
    pub synth_ms: f64,
    pub synth_canvas_ms: f64,
    pub upload_pack_cpu_ms: f64,
}

const BENCH_QUERIES: u32 = 34;
const BENCH_LUMA_MASK: u32 = 1 << 0;
const BENCH_EST_MASK: u32 = 1 << 1;
const BENCH_PAIR_MASK: u32 = 1 << 2;
const BENCH_CLASSIFY_MASK: u32 = 1 << 3;
const BENCH_BLEND_MASK: u32 = 1 << 4;
const BENCH_SYNTH_MASK: u32 = 1 << 5;
const BENCH_CANVAS_MASK: u32 = 1 << 6;
const BENCH_NVOF_MASK: u32 = 1 << 7;

struct BenchProbe {
    ctx: Arc<DeviceContext>,
    pool: vk::QueryPool,
    flow_pool: Option<vk::QueryPool>,
    period_ns: f64,
    valid_bits: u32,
    flow_valid_bits: u32,
    mask: u32,
    stats_read_cpu_ms: f64,
    upload_pack_cpu_ms: f64,
}

impl BenchProbe {
    fn new(ctx: &Arc<DeviceContext>) -> Result<Self> {
        let valid_bits = ctx.queue_timestamp_valid_bits(ctx.compute_family);
        let period_ns = f64::from(ctx.timestamp_period());
        let pool = if valid_bits > 0 && period_ns > 0.0 {
            unsafe {
                ctx.device.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(BENCH_QUERIES),
                    None,
                )
            }
            .map_err(vk_error)?
        } else {
            vk::QueryPool::null()
        };
        let flow_valid_bits = ctx
            .optical_flow
            .map_or(0, |(f, _)| ctx.queue_timestamp_valid_bits(f));
        let flow_pool = if flow_valid_bits > 0 && period_ns > 0.0 {
            unsafe {
                ctx.device.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(2),
                    None,
                )
            }
            .ok()
        } else {
            None
        };
        Ok(Self {
            ctx: ctx.clone(),
            pool,
            flow_pool,
            period_ns,
            valid_bits,
            flow_valid_bits,
            mask: 0,
            stats_read_cpu_ms: 0.0,
            upload_pack_cpu_ms: 0.0,
        })
    }
    fn reset_range(&self, cmd: vk::CommandBuffer, first: u32, count: u32) {
        if self.pool != vk::QueryPool::null() {
            unsafe {
                self.ctx
                    .device
                    .cmd_reset_query_pool(cmd, self.pool, first, count)
            };
        }
    }
    fn mark(&self, cmd: vk::CommandBuffer, query: u32) {
        if self.pool != vk::QueryPool::null() {
            unsafe {
                self.ctx.device.cmd_write_timestamp2(
                    cmd,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    self.pool,
                    query,
                );
            }
        }
    }
    fn reset_flow(&self, cmd: vk::CommandBuffer) {
        if let Some(pool) = self.flow_pool {
            unsafe { self.ctx.device.cmd_reset_query_pool(cmd, pool, 0, 2) };
        }
    }
    fn mark_flow(&self, cmd: vk::CommandBuffer, query: u32) {
        if let Some(pool) = self.flow_pool {
            unsafe {
                self.ctx.device.cmd_write_timestamp2(
                    cmd,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    pool,
                    query,
                );
            }
        }
    }
    fn ticks_to_ms(&self, a: u64, b: u64, valid_bits: u32) -> f64 {
        if valid_bits == 0 || self.period_ns <= 0.0 {
            return 0.0;
        }
        let mask = if valid_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << valid_bits) - 1
        };
        ((b.wrapping_sub(a) & mask) as f64 * self.period_ns) / 1e6
    }
    fn read_range(&self, pool: vk::QueryPool, first: u32, count: u32) -> Result<Vec<u64>> {
        let mut buf = vec![0u64; count as usize];
        unsafe {
            self.ctx.device.get_query_pool_results(
                pool,
                first,
                &mut buf,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
        }
        .map_err(vk_error)?;
        Ok(buf)
    }
    fn collect(&mut self) -> Result<BenchTimings> {
        let mut out = BenchTimings {
            stats_read_cpu_ms: std::mem::take(&mut self.stats_read_cpu_ms),
            upload_pack_cpu_ms: std::mem::take(&mut self.upload_pack_cpu_ms),
            ..Default::default()
        };
        let mask = std::mem::take(&mut self.mask);
        if self.pool != vk::QueryPool::null() {
            let d = |a: u64, b: u64| self.ticks_to_ms(a, b, self.valid_bits);
            if mask & BENCH_LUMA_MASK != 0 {
                let q = self.read_range(self.pool, 0, 2)?;
                out.luma_ms = d(q[0], q[1]);
            }
            if mask & BENCH_EST_MASK != 0 {
                let q = self.read_range(self.pool, 2, 13)?;
                out.est_down_ms = d(q[0], q[1]);
                out.est_global_ms = d(q[2], q[3]) + d(q[4], q[5]) + d(q[6], q[7]);
                out.est_pick_ms = d(q[3], q[4]) + d(q[5], q[6]) + d(q[7], q[8]);
                out.est_settle_ms = d(q[9], q[10]);
                out.est_search_ms = d(q[11], q[12]);
            }
            if mask & BENCH_PAIR_MASK != 0 {
                let q = self.read_range(self.pool, 15, 2)?;
                out.pair_ms = d(q[0], q[1]);
            }
            if mask & BENCH_CLASSIFY_MASK != 0 {
                let q = self.read_range(self.pool, 17, 5)?;
                out.classify_ms = d(q[0], q[1]);
                out.warp_seed_ms = d(q[1], q[2]);
                out.warp_rows_ms = d(q[2], q[3]);
                out.warp_cols_ms = d(q[3], q[4]);
            }
            if mask & BENCH_BLEND_MASK != 0 {
                let q = self.read_range(self.pool, 22, 6)?;
                out.blend_align_ms = d(q[0], q[1]);
                out.blend_mean_ms = d(q[1], q[2]);
                out.blend_max_ms = d(q[2], q[3]);
                out.blend_mix_ms = d(q[3], q[5]);
            }
            if mask & BENCH_SYNTH_MASK != 0 {
                let q = self.read_range(self.pool, 28, 3)?;
                out.synth_ms = d(q[0], q[2]);
            }
            if mask & BENCH_CANVAS_MASK != 0 {
                let q = self.read_range(self.pool, 31, 2)?;
                out.synth_canvas_ms = d(q[0], q[1]);
            }
        }
        if mask & BENCH_NVOF_MASK != 0
            && let Some(flow_pool) = self.flow_pool
        {
            let q = self.read_range(flow_pool, 0, 2)?;
            out.nvof_ms = self.ticks_to_ms(q[0], q[1], self.flow_valid_bits);
        }
        Ok(out)
    }
}

impl Drop for BenchProbe {
    fn drop(&mut self) {
        unsafe {
            if self.pool != vk::QueryPool::null() {
                self.ctx.device.destroy_query_pool(self.pool, None);
            }
            if let Some(pool) = self.flow_pool {
                self.ctx.device.destroy_query_pool(pool, None);
            }
        }
    }
}

/// Levels of our estimator's luma pyramid: the flow resolution and three halvings.
const LEVELS: usize = 4;
/// The whole-picture camera search: (level, radius, sampling step), coarse to fine. Level 3
/// reaches 64 pixels either side of the block vote's camera (a whip pan of 40 pixels a frame
/// blurs the blocks' vote away); level 0 settles the fraction.
const GLOBAL_SEARCH: [(usize, u32, u32); 3] = [(3, 8, 1), (1, 2, 1), (0, 2, 2)];
// The largest square of candidates, and no motion after it.
const GLOBAL_CANDIDATES: u64 = 21 * 21 + 1;

fn global_search(camflow: bool) -> [(usize, u32, u32); 3] {
    if camflow {
        // At 1/8 scale, a repeated glyph one space away can align better than the
        // actual half-step. Sample at 1/4, with wider spacing past 16 px (est_offset).
        [(2, 10, 2), (1, 2, 2), (0, 2, 3)]
    } else {
        GLOBAL_SEARCH
    }
}

/// The statistics word holding our estimator's camera (S10.5 pair, x low).
const CAMERA_WORD: usize = 6;
/// Our estimator's working memory: the pyramid levels below the flow resolution (one buffer per
/// picture) and the vectors of every level, both directions.
struct Estimator {
    set: vk::DescriptorSet,
    pyramid: [Buffer; 2],
    pyramid_ids: [u64; 2],
    vectors: Buffer,
    /// Per level: its extent and where it starts in `pyramid` (level 0 is the luma image).
    levels: [(vk::Extent2D, u64); LEVELS],
    /// Vectors per direction, all levels.
    per_direction: u64,
    /// True after the one-shot initial clear of `est.vectors` candidate `sums` slots.
    sums_initialized: bool,
}
impl Estimator {
    fn new(ctx: &Arc<DeviceContext>, extent: vk::Extent2D, set: vk::DescriptorSet) -> Result<Self> {
        let mut levels = [(extent, 0); LEVELS];
        let mut pixels = 0;
        for k in 1..LEVELS {
            let (e, _) = levels[k - 1];
            let e = vk::Extent2D {
                width: e.width.div_ceil(2),
                height: e.height.div_ceil(2),
            };
            levels[k] = (e, pixels);
            pixels += u64::from(e.width) * u64::from(e.height);
        }
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let mut est = Self {
            set,
            pyramid: [
                Buffer::device_local(ctx, pixels.max(1) * 4, storage)?,
                Buffer::device_local(ctx, pixels.max(1) * 4, storage)?,
            ],
            pyramid_ids: [0, 0],
            vectors: Buffer::device_local(ctx, 4, storage)?,
            levels,
            per_direction: 0,
            sums_initialized: false,
        };
        est.per_direction = est.vectors_at(0, LEVELS);
        est.vectors = Buffer::device_local(
            ctx,
            (2 * est.per_direction + 2 + GLOBAL_CANDIDATES) * 4,
            storage | vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        Ok(est)
    }
    fn choose_slots(&mut self, a_id: u64, b_id: u64) -> (usize, usize, u32) {
        let (sa, sb) = if self.pyramid_ids[0] == a_id {
            (0, 1)
        } else if self.pyramid_ids[1] == a_id {
            (1, 0)
        } else if self.pyramid_ids[1] == b_id {
            (0, 1)
        } else if self.pyramid_ids[0] == b_id {
            (1, 0)
        } else {
            (0, 1)
        };
        let mask = u32::from(self.pyramid_ids[sa] != a_id)
            | (u32::from(self.pyramid_ids[sb] != b_id) << 1);
        self.pyramid_ids[sa] = a_id;
        self.pyramid_ids[sb] = b_id;
        (sa, sb, mask)
    }
    /// Vectors of a level: one per 4x4 block.
    fn grid(e: vk::Extent2D) -> (u32, u32) {
        (e.width.div_ceil(4), e.height.div_ceil(4))
    }
    /// Where `est_global` leaves its means, in words of `vectors`.
    fn sums_at(&self) -> u64 {
        2 * self.per_direction + 2
    }
    /// The word of `vectors` holding one direction's camera (`est_pick`).
    fn camera_at(&self, direction: u32) -> u64 {
        2 * self.per_direction + direction as u64
    }
    /// Where a level's vectors of one direction start in `vectors`, in words.
    fn vectors_at(&self, direction: u32, level: usize) -> u64 {
        direction as u64 * self.per_direction
            + self.levels[..level]
                .iter()
                .map(|(e, _)| Self::grid(*e).0 as u64 * Self::grid(*e).1 as u64)
                .sum::<u64>()
    }
}

#[derive(Default)]
struct CamFlowStats {
    total: u64,
    pre_attach: u64,
    non_motion: u64,
    skip_still: u64,
    skip_held: u64,
    ran: u64,
}

pub struct Motion {
    ctx: Arc<DeviceContext>,
    of: Option<ash::nv::optical_flow::Device>,
    session: vk::OpticalFlowSessionNV,
    /// Our block-matching estimator, where the card has no flow accelerator.
    estimator: Option<Estimator>,
    width: u32,
    height: u32,
    scale: u32,
    grid: u32,
    flow_extent: vk::Extent2D,
    resources: Arc<MotionPipelines>,
    compute: CommandPool,
    _flow_commands: Option<CommandPool>,
    analysis: [vk::CommandBuffer; 3],
    analysis_set: [vk::DescriptorSet; 3],
    /// Double-buffered command buffers and descriptor sets for async `classify` + `warp_*` so
    /// consecutive pairs overlap on the GPU without stalling `Motion::finish` on the CPU.
    classify_cmds: [vk::CommandBuffer; 2],
    classify_sets: [vk::DescriptorSet; 2],
    classify_slot: usize,
    /// One per `camflow_cmds` slot: `camflow_zone`'s own, so it never shares a set in flight.
    zone_sets: [vk::DescriptorSet; 2],
    canvas_sets: [vk::DescriptorSet; 2],
    next_canvas_set: usize,
    stats_gpu: Buffer,
    stats_readback: Buffer,
    /// The pair in analysis, the value it waits for, and its statistics pass while the flow
    /// still runs: submitted only then, so the compute queue (shared with the player's drawing)
    /// never waits on the flow accelerator.
    pending: Option<Analysis>,
    classify_in_flight: [Option<ClassifyInFlight>; 2],
    lumas: Vec<(u64, Plane)>,
    flows: Vec<Arc<PairFlow>>,
    /// Keeps the last pair classified: its shot and its flow. The next classified pair of the same shot
    /// starts from it, including the recovery countdown for Camera mode.
    shot: Option<(u64, Arc<PairFlow>)>,
    /// In-house neural `CamFlow v1` runner for `Camera` / `Full` interpolation.
    camflow: Option<rpv_nn::CamFlow>,
    camflow_cmds: [vk::CommandBuffer; 2],
    camflow_slot: usize,
    camflow_in_flight: [Option<ClassifyInFlight>; 2],
    /// Last CamFlow pair's shot, end picture, timeline value and pan reference.
    camflow_history: Option<(u64, u64, u64, PairStats)>,
    dummy_cam_flow: Option<Plane>,
    dummy_cam_meta: Option<Plane>,
    camflow_stats: CamFlowStats,
    /// Test aid: meta texels the next CamFlow pair writes over its own (`debug_override_cam_meta`).
    debug_meta: Option<(Buffer, bool)>,
    /// The pictures of the last pair analysed, unless it was a cut, and the shots counted so far:
    /// every pair passes the analysis, also those no picture is built for (a stepped pan, a
    /// repeated picture), so the shot is followed there and only a cut ends it.
    analysed: Option<[u64; 2]>,
    shots: u64,
    slots: Vec<Slot>,
    next_slot: usize,
    /// Command, staging buffer and completion value of each processor-picture upload.
    uploads: Vec<(vk::CommandBuffer, Option<Buffer>, u64)>,
    next_upload: usize,
    timeline: Arc<Timeline>,
    value: u64,
    /// Dedicated counter for `analysis_queue` so out-of-order `compute_queue` work never overtakes it.
    analysis_timeline: Arc<Timeline>,
    analysis_value: u64,
    /// The flow accelerator's own completion counter: its queue finishes out of order with the
    /// compute queue, and one counter must only ever be signalled upward.
    flow_timeline: Arc<Timeline>,
    flow_value: u64,
    pool: Pool,
    /// The format and extent the pool is prepared for: what the file's pictures take
    /// ([`Motion::prepare`], [`Motion::retarget`]); none before preparation and after a failed one.
    /// Only [`Motion::settle`] drops images, and only those that do not fit it.
    target: Option<(vk::Format, vk::Extent2D)>,
    /// The pool holds, or may hold, images of another kind than `target` (still leased at a kind
    /// change, or made for a request of another kind): each fed frame checks whether they can go.
    stale: bool,
    uncertain: bool,
    /// Working images of `blend` (shared by all blends, which therefore run one after another)
    /// and the value its last submission signals.
    blend_scratch: Option<(Buffer, Buffer)>,
    blend_done: u64,
    /// The level above which a pair is held ([`camera_hold`]; 0 off).
    hold_above: f32,
    bench_probe: Option<BenchProbe>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Params {
    w: u32,
    h: u32,
    scale: u32,
    bytes: u32,
    uv_offset: u32,
    total: u32,
    alpha: f32,
    shift_x: f32,
    shift_y: f32,
    glob_x: f32,
    glob_y: f32,
    grid: u32,
    local: u32,
    /// `blend`: the neighbours (at most 4), each offset x, y in source pixels and base weight.
    count: u32,
    /// `synth`: the camera-compensated difference above which the pair is held (8-bit levels; 0 off).
    hold_above: f32,
    flags: u32,
    /// `blend`: per neighbour offset x, y and base weight; `synth`: `nb[0]` x, y, the shift at a.
    nb: [[f32; 4]; 4],
}
impl Params {
    fn bytes(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts((self as *const Self).cast(), std::mem::size_of::<Self>())
        }
    }
}

fn barrier_general(device: &ash::Device, cmd: vk::CommandBuffer, images: &[vk::Image]) {
    let barriers: Vec<_> = images
        .iter()
        .map(|&i| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(i)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )
        })
        .collect();
    unsafe {
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers),
        )
    };
}
/// A pair's first four hold words into the last four of the pair after it.
const HOLD_CARRY: vk::BufferCopy = vk::BufferCopy {
    src_offset: 0,
    dst_offset: 16,
    size: 16,
};
fn qf_transfer_barrier(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    images: &[vk::Image],
    src: (u32, vk::PipelineStageFlags2, vk::AccessFlags2),
    dst: (u32, vk::PipelineStageFlags2, vk::AccessFlags2),
) {
    let mut barriers = [vk::ImageMemoryBarrier2::default(); 4];
    assert!(images.len() <= barriers.len());
    for (slot, &img) in barriers.iter_mut().zip(images.iter()) {
        *slot = vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src.1)
            .src_access_mask(src.2)
            .dst_stage_mask(dst.1)
            .dst_access_mask(dst.2)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(src.0)
            .dst_queue_family_index(dst.0)
            .image(img)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            );
    }
    unsafe {
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&barriers[..images.len()]),
        );
    }
}
fn compute_barrier(device: &ash::Device, cmd: vk::CommandBuffer) {
    let b = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .dst_access_mask(
            vk::AccessFlags2::SHADER_STORAGE_READ
                | vk::AccessFlags2::SHADER_STORAGE_WRITE
                | vk::AccessFlags2::SHADER_SAMPLED_READ,
        )];
    unsafe {
        device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b))
    };
}
fn transfer_to_compute_barrier(device: &ash::Device, cmd: vk::CommandBuffer) {
    let b = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .dst_access_mask(
            vk::AccessFlags2::SHADER_STORAGE_READ
                | vk::AccessFlags2::SHADER_STORAGE_WRITE
                | vk::AccessFlags2::SHADER_SAMPLED_READ,
        )];
    unsafe {
        device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b))
    };
}
fn compute_to_indirect_barrier(device: &ash::Device, cmd: vk::CommandBuffer) {
    let b = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
        .dst_stage_mask(
            vk::PipelineStageFlags2::DRAW_INDIRECT | vk::PipelineStageFlags2::COMPUTE_SHADER,
        )
        .dst_access_mask(
            vk::AccessFlags2::INDIRECT_COMMAND_READ
                | vk::AccessFlags2::SHADER_STORAGE_READ
                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
        )];
    unsafe {
        device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b))
    };
}
fn compute_to_transfer_barrier(device: &ash::Device, cmd: vk::CommandBuffer) {
    let b = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
    unsafe {
        device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b))
    };
}
fn transfer_to_host_barrier(device: &ash::Device, cmd: vk::CommandBuffer) {
    let b = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::HOST)
        .dst_access_mask(vk::AccessFlags2::HOST_READ)];
    unsafe {
        device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b))
    };
}

impl Motion {
    /// The flow extent: source size up to 1080p, half above.
    pub fn scale_for(width: u32, height: u32) -> u32 {
        if width * height > 1920 * 1088 { 2 } else { 1 }
    }
    /// `interval_ns`: time between source pictures; the flow quality is chosen to use at most half.
    pub fn new(
        ctx: &Arc<DeviceContext>,
        width: u32,
        height: u32,
        interval_ns: u64,
    ) -> Result<Self> {
        Self::new_with_options(ctx, width, height, interval_ns, true, None)
    }

    /// Creates a [`Motion`] engine with explicit control over eager `CamFlow` initialization and shared [`rpv_nn::PipelineBank`].
    pub fn new_with_options(
        ctx: &Arc<DeviceContext>,
        width: u32,
        height: u32,
        interval_ns: u64,
        want_camflow: bool,
        bank: Option<Arc<rpv_nn::PipelineBank>>,
    ) -> Result<Self> {
        let scale = Self::scale_for(width, height);
        let flow_extent = Self::flow_extent(width, height, scale);
        // 4x4 vectors, bilinear between them: 6x faster than 1x1 and steadier on camera motion.
        let grid = 4;
        // Test hook: our estimator on a card that has the accelerator.
        let accelerator = ctx
            .optical_flow
            .filter(|_| std::env::var_os("RPV_TEST_NO_OPTICAL_FLOW").is_none());
        let Some((flow_family, _)) = accelerator else {
            return Self::init(
                ctx,
                width,
                height,
                scale,
                grid,
                None,
                true,
                want_camflow,
                bank,
            );
        };
        // Measured 12/11 on the 3080 Ti, both directions, per million flow pixels.
        let pixels = flow_extent.width as f64 * flow_extent.height as f64 / 1e6;
        let level = if pixels * 5.6e6 <= interval_ns as f64 * 0.5 {
            vk::OpticalFlowPerformanceLevelNV::SLOW
        } else if pixels * 4.0e6 <= interval_ns as f64 * 0.5 {
            vk::OpticalFlowPerformanceLevelNV::MEDIUM
        } else {
            vk::OpticalFlowPerformanceLevelNV::FAST
        };
        let of = ash::nv::optical_flow::Device::load(&ctx.instance, &ctx.device);
        let mut session = vk::OpticalFlowSessionNV::null();
        unsafe {
            (of.fp().create_optical_flow_session_nv)(
                ctx.device.handle(),
                &vk::OpticalFlowSessionCreateInfoNV::default()
                    .width(flow_extent.width)
                    .height(flow_extent.height)
                    .image_format(vk::Format::R8_UNORM)
                    .flow_vector_format(FLOW)
                    .output_grid_size(match grid {
                        4 => vk::OpticalFlowGridSizeFlagsNV::TYPE_4X4,
                        2 => vk::OpticalFlowGridSizeFlagsNV::TYPE_2X2,
                        _ => vk::OpticalFlowGridSizeFlagsNV::TYPE_1X1,
                    })
                    .performance_level(level)
                    .flags(vk::OpticalFlowSessionCreateFlagsNV::BOTH_DIRECTIONS),
                std::ptr::null(),
                &mut session,
            )
        }
        .result()
        .map_err(vk_error)?;
        let flow_commands = CommandPool::new(ctx, flow_family)?;
        Self::init(
            ctx,
            width,
            height,
            scale,
            grid,
            Some((of, session, flow_commands)),
            true,
            want_camflow,
            bank,
        )
    }

    /// Lightweight engine for frame-pair luma differences only (`rife2x`): requires no optical
    /// flow hardware or queue and skips vector/pyramid allocations.
    pub fn new_diff_only(ctx: &Arc<DeviceContext>, width: u32, height: u32) -> Result<Self> {
        let scale = Self::scale_for(width, height);
        Self::init(ctx, width, height, scale, 4, None, false, false, None)
    }

    fn flow_extent(width: u32, height: u32, scale: u32) -> vk::Extent2D {
        vk::Extent2D {
            width: width.div_ceil(scale).max(32),
            height: height.div_ceil(scale).max(32),
        }
    }

    /// Whether this engine measures motion vectors (`Motion::new` vs `new_diff_only`).
    pub fn has_flow(&self) -> bool {
        self.of.is_some() || self.estimator.is_some()
    }

    /// Whether `CamFlow` neural camera flow is loaded on this engine.
    pub fn has_camflow(&self) -> bool {
        self.camflow.is_some()
    }

    /// Total GPU device memory allocated by `CamFlow` (0 if not attached).
    pub fn camflow_allocated_bytes(&self) -> u64 {
        self.camflow
            .as_ref()
            .map_or(0, rpv_nn::CamFlow::allocated_bytes)
    }

    /// Attach a lazily constructed `CamFlow` runner and drop idle pre-attach `PairFlow`s lacking `cam_flow`.
    pub fn attach_camflow(&mut self, cf: rpv_nn::CamFlow) {
        self.camflow = Some(cf);
        self.camflow_history = None;
        self.flows.retain(|f| f.cam_flow.is_some());
    }

    pub fn enable_bench_probe(&mut self) -> Result<()> {
        if self.bench_probe.is_none() {
            self.bench_probe = Some(BenchProbe::new(&self.ctx)?);
        }
        Ok(())
    }

    pub fn take_bench_timings(&mut self) -> Result<BenchTimings> {
        self.timeline.wait(self.value)?;
        self.analysis_timeline.wait(self.analysis_value)?;
        self.flow_timeline.wait(self.flow_value)?;
        let Some(probe) = self.bench_probe.as_mut() else {
            return Ok(BenchTimings::default());
        };
        probe.collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn init(
        ctx: &Arc<DeviceContext>,
        width: u32,
        height: u32,
        scale: u32,
        grid: u32,
        flow: Option<(
            ash::nv::optical_flow::Device,
            vk::OpticalFlowSessionNV,
            CommandPool,
        )>,
        estimate: bool,
        want_camflow: bool,
        bank: Option<Arc<rpv_nn::PipelineBank>>,
    ) -> Result<Self> {
        let flow_extent = Self::flow_extent(width, height, scale);
        let compute = CommandPool::new(ctx, ctx.compute_family)?;
        let c = compute.allocate(6)?;
        let (of, session, flow_cmd, flow_commands) = match flow {
            Some((of, session, fc)) => {
                let f = fc.allocate(1)?;
                (Some(of), session, f[0], Some(fc))
            }
            None => (
                None,
                vk::OpticalFlowSessionNV::null(),
                vk::CommandBuffer::null(),
                None,
            ),
        };
        let analysis = [c[0], flow_cmd, c[1]];
        let classify_cmds = [c[2], c[3]];
        let camflow_cmds = [c[4], c[5]];
        let camflow = if estimate
            && want_camflow
            && std::env::var_os("RPV_CAMFLOW").as_deref() != Some(std::ffi::OsStr::new("0"))
        {
            let owner: Arc<dyn rpv_image_vk::production::DeviceOwner> = ctx.clone();
            match rpv_nn::CamFlow::new_with_bank(owner, [width, height], rpv_nn::NN_BUDGET, bank) {
                Ok(cf) => Some(cf),
                Err(e) => {
                    eprintln!("rpv-vkvideo: CamFlow unavailable, using legacy camera flow: {e}");
                    None
                }
            }
        } else {
            None
        };
        let dummy_extent = vk::Extent2D {
            width: 1,
            height: 1,
        };
        let dummy_cam_flow = Plane::new(
            ctx,
            dummy_extent,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::OpticalFlowUsageFlagsNV::empty(),
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
        )?;
        let dummy_cam_meta = Plane::new(
            ctx,
            dummy_extent,
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::R8G8B8A8_UNORM,
            vk::OpticalFlowUsageFlagsNV::empty(),
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
        )?;
        let stats_bytes = (STATS_TOTAL_WORDS as u64) * 4;
        let stats_gpu = Buffer::device_local(
            ctx,
            stats_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_DST
                | vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::INDIRECT_BUFFER,
        )?;
        let stats_readback =
            Buffer::new(ctx, stats_bytes, vk::BufferUsageFlags::TRANSFER_DST, None)?;
        let resources = Self::create_pipelines(ctx, width)?;
        let mut m = Self {
            ctx: ctx.clone(),
            of,
            session,
            estimator: None,
            width,
            height,
            scale,
            grid,
            flow_extent,
            resources,
            analysis,
            analysis_set: [vk::DescriptorSet::null(); 3],
            classify_cmds,
            classify_sets: [vk::DescriptorSet::null(); 2],
            classify_slot: 0,
            zone_sets: [vk::DescriptorSet::null(); 2],
            canvas_sets: [vk::DescriptorSet::null(); 2],
            next_canvas_set: 0,
            compute,
            _flow_commands: flow_commands,
            stats_gpu,
            stats_readback,
            pending: None,
            classify_in_flight: [None, None],
            lumas: Vec::new(),
            flows: Vec::new(),
            shot: None,
            camflow,
            camflow_cmds,
            camflow_slot: 0,
            camflow_in_flight: [None, None],
            camflow_history: None,
            dummy_cam_flow: Some(dummy_cam_flow),
            dummy_cam_meta: Some(dummy_cam_meta),
            camflow_stats: CamFlowStats::default(),
            debug_meta: None,
            analysed: None,
            shots: 0,
            slots: Vec::new(),
            next_slot: 0,
            uploads: Vec::new(),
            next_upload: 0,
            timeline: Timeline::new(ctx)?,
            value: 0,
            analysis_timeline: Timeline::new(ctx)?,
            analysis_value: 0,
            flow_timeline: Timeline::new(ctx)?,
            flow_value: 0,
            pool: Arc::new(Mutex::new(Vec::new())),
            target: None,
            stale: false,
            uncertain: false,
            blend_scratch: None,
            blend_done: 0,
            hold_above: 0.0,
            bench_probe: None,
        };
        m.set_hold_above(camera_hold());
        let cmds = m.compute.allocate(SLOTS as u32)?;
        let sets = m.allocate_sets(SLOTS)?;
        for (cmd, set) in cmds.into_iter().zip(sets) {
            m.slots.push(Slot {
                cmd,
                set,
                output: None,
                value: 0,
                held: Vec::new(),
                flow: None,
                earlier: None,
            });
        }
        let sets = m.allocate_sets(5)?;
        m.analysis_set.copy_from_slice(&sets[..3]);
        m.classify_sets.copy_from_slice(&sets[3..5]);
        let canvas_sets = m.allocate_sets(2)?;
        m.canvas_sets.copy_from_slice(&canvas_sets);
        let zone_sets = m.allocate_sets(2)?;
        m.zone_sets.copy_from_slice(&zone_sets);
        if estimate {
            m.estimator = Some(Estimator::new(ctx, flow_extent, m.allocate_sets(1)?[0])?);
        }
        m.uploads = m
            .compute
            .allocate(4)?
            .into_iter()
            .map(|c| (c, None, 0))
            .collect();
        {
            let init_cmd = m.analysis[0];
            m.record(init_cmd)?;
            barrier_general(
                &ctx.device,
                init_cmd,
                &[
                    m.dummy_cam_flow.as_ref().unwrap().image,
                    m.dummy_cam_meta.as_ref().unwrap().image,
                ],
            );
            unsafe { ctx.device.end_command_buffer(init_cmd) }.map_err(vk_error)?;
            let done = m.submit(ctx.compute_family, init_cmd, &[])?;
            m.timeline.wait(done)?;
        }
        Ok(m)
    }

    fn create_pipelines(ctx: &Arc<DeviceContext>, width: u32) -> Result<Arc<MotionPipelines>> {
        let linear_sampler = unsafe {
            ctx.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            )
        }
        .map_err(vk_error)?;
        let mut res = MotionPipelines {
            ctx: ctx.clone(),
            layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            linear_sampler,
            pipelines: [vk::Pipeline::null(); 35],
            descriptors: vk::DescriptorPool::null(),
        };
        let kinds = [
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLER,
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_BUFFER,
            // Bindings 11 to 16: neighbours 1 to 3 of `blend`; 17, 18: its working buffers.
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_BUFFER,
            // Binding 19: the pair's hold measure; binding 20: target linear RGB image; binding 21:
            // the camera-only picture's warp; bindings 22, 23: target native flow images;
            // bindings 24, 25: CamFlow half-res flow & metadata textures; 26, 27: the band around
            // its fixed strokes, written by `camflow_zone` and read by the synthesis.
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::SAMPLED_IMAGE,
        ];
        let immutable_sampler = [res.linear_sampler];
        let bindings: Vec<_> = kinds
            .iter()
            .enumerate()
            .map(|(i, &ty)| {
                let mut b = vk::DescriptorSetLayoutBinding::default()
                    .binding(i as u32)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE);
                if i == 7 {
                    b = b.immutable_samplers(&immutable_sampler);
                }
                b
            })
            .collect();
        let sets = (SLOTS + 11) as u32;
        unsafe {
            res.layout = ctx
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(vk_error)?;
            res.pipeline_layout = ctx
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[res.layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .size(std::mem::size_of::<Params>() as u32)]),
                    None,
                )
                .map_err(vk_error)?;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 15 * sets,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLER,
                    descriptor_count: sets,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: 5 * sets,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 7 * sets,
                },
            ];
            res.descriptors = ctx
                .device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(sets)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(vk_error)?;
            const SYNTH_CANVAS_Z: &[u8] =
                include_bytes!(concat!(env!("OUT_DIR"), "/motion-synth_canvas.spv.z"));
            let pipelines_src = [
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-luma.spv.z")).as_slice(),
                    c"luma",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-pair.spv.z")).as_slice(),
                    c"pair",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-synth.spv.z")).as_slice(),
                    c"synth",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-classify.spv.z")).as_slice(),
                    c"classify",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-blend_align.spv.z"))
                        .as_slice(),
                    c"blend_align",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-blend_mean_max.spv.z"))
                        .as_slice(),
                    c"blend_mean_max",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-blend_luma.spv.z")).as_slice(),
                    c"blend_luma",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-blend_chroma.spv.z"))
                        .as_slice(),
                    c"blend_chroma",
                ),
                (SYNTH_CANVAS_Z, c"synth_canvas"),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/motion-pair_diff.spv.z")).as_slice(),
                    c"pair_diff",
                ),
            ];
            let mut jobs: Vec<_> = pipelines_src
                .iter()
                .map(|(b, n)| (*b, *n, false))
                .chain([
                    (SYNTH_CANVAS_Z, c"synth_canvas", true),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-warp_seed.spv.z"))
                            .as_slice(),
                        c"warp_seed",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-warp_rows.spv.z"))
                            .as_slice(),
                        c"warp_rows",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-warp_cols.spv.z"))
                            .as_slice(),
                        c"warp_cols",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_down.spv.z"))
                            .as_slice(),
                        c"est_down",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_search.spv.z"))
                            .as_slice(),
                        c"est_search",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_global.spv.z"))
                            .as_slice(),
                        c"est_global",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_pick.spv.z"))
                            .as_slice(),
                        c"est_pick",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_settle.spv.z"))
                            .as_slice(),
                        c"est_settle",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_settle_finish.spv.z"))
                            .as_slice(),
                        c"est_settle_finish",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_upsample_l2.spv.z"))
                            .as_slice(),
                        c"est_upsample_l2",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-blend.spv.z")).as_slice(),
                        c"blend",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_search_coarse.spv.z"))
                            .as_slice(),
                        c"est_search_coarse",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-est_search_l0.spv.z"))
                            .as_slice(),
                        c"est_search_l0",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-synth_luma.spv.z"))
                            .as_slice(),
                        c"synth_luma",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-synth_chroma.spv.z"))
                            .as_slice(),
                        c"synth_chroma",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-synth_canvas_cam.spv.z"))
                            .as_slice(),
                        c"synth_canvas_cam",
                        false,
                    ),
                    (
                        include_bytes!(concat!(
                            env!("OUT_DIR"),
                            "/motion-synth_canvas_cam_f16.spv.z"
                        ))
                        .as_slice(),
                        c"synth_canvas_cam_f16",
                        true,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-luma_exact_diff.spv.z"))
                            .as_slice(),
                        c"luma_exact_diff",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-dup_gate.spv.z"))
                            .as_slice(),
                        c"dup_gate",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-dup_gate_l2.spv.z"))
                            .as_slice(),
                        c"dup_gate_l2",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-pair_peak.spv.z"))
                            .as_slice(),
                        c"pair_peak",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-classify_gate.spv.z"))
                            .as_slice(),
                        c"classify_gate",
                        false,
                    ),
                    (
                        include_bytes!(concat!(
                            env!("OUT_DIR"),
                            "/motion-blend_mean_max_luma.spv.z"
                        ))
                        .as_slice(),
                        c"blend_mean_max_luma",
                        false,
                    ),
                    (
                        include_bytes!(concat!(env!("OUT_DIR"), "/motion-camflow_zone.spv.z"))
                            .as_slice(),
                        c"camflow_zone",
                        false,
                    ),
                ])
                .enumerate()
                .filter(|&(index, _)| synth_pipeline_required(width, index))
                .collect();
            // These take the longest on a cold driver. Keep their dispatch slots unchanged.
            jobs.sort_by_key(|&(index, _)| !matches!(index, SYNTH_LUMA | SYNTH_CHROMA));
            let mut decoded_words = Vec::with_capacity(jobs.len());
            for &(_, (bytes, _, patch_fp16)) in &jobs {
                let mut words = rpv_image_vk::decompress_spv(bytes)
                    .map_err(|e| Error::Invalid(format!("motion shader decompress: {e}")))?;
                if patch_fp16 {
                    rpv_image_vk::patch_storage_format_rgba16f(&mut words);
                }
                decoded_words.push(words);
            }
            let specs: Vec<rpv_image_vk::production::ComputePipelineSpec<'_>> = jobs
                .iter()
                .zip(&decoded_words)
                .map(
                    |(&(_, (_, name, _)), words)| rpv_image_vk::production::ComputePipelineSpec {
                        layout: res.pipeline_layout,
                        words,
                        entry: name,
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    },
                )
                .collect();
            let built = rpv_image_vk::production::compile_compute_pipelines_cached(
                ctx.as_ref(),
                &specs,
                true,
            )
            .map_err(|e| Error::Invalid(format!("motion pipeline build: {e}")))?;
            for (&(index, _), pipeline) in jobs.iter().zip(built) {
                res.pipelines[index] = pipeline;
            }
        }
        Ok(Arc::new(res))
    }
    fn allocate_sets(&self, n: usize) -> Result<Vec<vk::DescriptorSet>> {
        let layouts = vec![self.resources.layout; n];
        unsafe {
            self.ctx.device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.resources.descriptors)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vk_error)
    }
    /// Where the chroma rows start and the size of a packed picture with `bytes` per sample.
    fn packed(&self, bytes: u32) -> (u32, u32) {
        let uv_offset = (self.width * self.height * bytes).next_multiple_of(4);
        let total = uv_offset + self.width.div_ceil(2) * self.height.div_ceil(2) * 2 * bytes;
        (uv_offset, total)
    }
    fn params(&self, frame: &GpuFrame) -> Params {
        let bytes = if frame.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            1
        } else {
            2
        };
        let (uv_offset, total) = self.packed(bytes);
        Params {
            w: self.width,
            h: self.height,
            scale: self.scale,
            grid: self.grid,
            bytes,
            uv_offset,
            total: total.next_multiple_of(4),
            ..Default::default()
        }
    }
    /// Writes bindings: images (binding, view), buffers (binding, buffer) without heap allocations.
    fn bind(
        &self,
        set: vk::DescriptorSet,
        images: &[(u32, vk::ImageView)],
        buffers: &[(u32, &Buffer)],
    ) {
        assert!(images.len() <= 18 && buffers.len() <= 8);
        let mut infos = [vk::DescriptorImageInfo::default(); 18];
        for (slot, &(_, v)) in infos.iter_mut().zip(images.iter()) {
            *slot = vk::DescriptorImageInfo::default()
                .image_view(v)
                .image_layout(vk::ImageLayout::GENERAL);
        }
        let mut binfos = [vk::DescriptorBufferInfo::default(); 8];
        for (slot, &(_, b)) in binfos.iter_mut().zip(buffers.iter()) {
            *slot = vk::DescriptorBufferInfo::default()
                .buffer(b.handle)
                .range(b.size);
        }
        let mut writes = [vk::WriteDescriptorSet::default(); 26];
        let mut count = 0usize;
        for (i, &(binding, _)) in images.iter().enumerate() {
            writes[count] = vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(binding)
                .descriptor_type(if matches!(binding, 4 | 20 | 22 | 23 | 26) {
                    vk::DescriptorType::STORAGE_IMAGE
                } else {
                    vk::DescriptorType::SAMPLED_IMAGE
                })
                .image_info(std::slice::from_ref(&infos[i]));
            count += 1;
        }
        for (i, &(binding, _)) in buffers.iter().enumerate() {
            writes[count] = vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(binding)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(&binfos[i]));
            count += 1;
        }
        unsafe {
            self.ctx
                .device
                .update_descriptor_sets(&writes[..count], &[])
        };
    }
    fn submit(
        &mut self,
        family: u32,
        cmd: vk::CommandBuffer,
        waits: &[(vk::Semaphore, u64)],
    ) -> Result<u64> {
        self.submit_counted(family, cmd, waits, false)
    }
    fn submit_analysis(
        &mut self,
        cmd: vk::CommandBuffer,
        waits: &[(vk::Semaphore, u64)],
    ) -> Result<u64> {
        let timeline = self.analysis_timeline.handle;
        let next = self.analysis_value + 1;
        let waits_info: Vec<_> = waits
            .iter()
            .map(|&(s, v)| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(s)
                    .value(v)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            })
            .collect();
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(timeline)
            .value(next)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let ctx = &self.ctx;
        let queue = ctx.analysis_queue;
        let lock = ctx.lock_queue(queue);
        let r = unsafe {
            ctx.device.queue_submit2(
                queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits_info)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&commands)],
                vk::Fence::null(),
            )
        };
        drop(lock);
        if let Err(e) = r {
            self.uncertain = true;
            return Err(vk_error(e));
        }
        self.analysis_value = next;
        Ok(next)
    }
    /// `flow`: signals the flow accelerator's counter instead of the compute one.
    fn submit_counted(
        &mut self,
        family: u32,
        cmd: vk::CommandBuffer,
        waits: &[(vk::Semaphore, u64)],
        flow: bool,
    ) -> Result<u64> {
        let (timeline, next) = if flow {
            (self.flow_timeline.handle, self.flow_value + 1)
        } else {
            (self.timeline.handle, self.value + 1)
        };
        let waits: Vec<_> = waits
            .iter()
            .map(|&(s, v)| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(s)
                    .value(v)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            })
            .collect();
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(timeline)
            .value(next)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let ctx = &self.ctx;
        let queue = if flow || family != ctx.compute_family {
            unsafe { ctx.device.get_device_queue(family, 0) }
        } else {
            ctx.compute_queue
        };
        let lock = ctx.lock_queue(queue);
        let r = unsafe {
            ctx.device.queue_submit2(
                queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&commands)],
                vk::Fence::null(),
            )
        };
        drop(lock);
        if let Err(e) = r {
            self.uncertain = true;
            return Err(vk_error(e));
        }
        if flow {
            self.flow_value = next;
        } else {
            self.value = next;
        }
        Ok(next)
    }
    fn record(&self, cmd: vk::CommandBuffer) -> Result<()> {
        unsafe {
            self.ctx
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error)?;
            self.ctx
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)
        }
    }
    fn check(&self, f: &GpuFrame) -> Result<()> {
        if f.width != self.width
            || f.height != self.height
            || f.crop != [0, 0]
            || !matches!(
                f.format,
                vk::Format::G8_B8R8_2PLANE_420_UNORM
                    | vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
            )
        {
            return Err(Error::Invalid("motion input layout".into()));
        }
        Ok(())
    }

    /// Measures the pair a → b, waiting for the accelerator (a few milliseconds at 1080p).
    pub fn analyze(&mut self, a: &GpuFrame, b: &GpuFrame) -> Result<Pair> {
        self.analyze_with_detail(a, b, AnalysisDetail::Full)
    }
    pub fn analyze_with_detail(
        &mut self,
        a: &GpuFrame,
        b: &GpuFrame,
        detail: AnalysisDetail,
    ) -> Result<Pair> {
        self.begin_with_detail(a, b, detail)?;
        let pending = self.pending.as_ref().unwrap();
        let timeline = match pending.stage {
            AnalysisStage::Stats {
                on_analysis_queue: true,
            } => &self.analysis_timeline,
            AnalysisStage::Stats {
                on_analysis_queue: false,
            } => &self.timeline,
        };
        timeline
            .wait(pending.value)
            .inspect_err(|_| self.uncertain = true)?;
        let pair = self.poll()?.expect("timeline signaled stats completion");
        for slot in &mut self.classify_in_flight {
            if let Some(c) = slot.take() {
                self.timeline
                    .wait(c.value)
                    .inspect_err(|_| self.uncertain = true)?;
            }
        }
        for slot in &mut self.camflow_in_flight {
            if let Some(c) = slot.take() {
                self.analysis_timeline
                    .wait(c.value)
                    .inspect_err(|_| self.uncertain = true)?;
            }
        }
        Ok(pair)
    }
    /// Whether an analysis is in flight; one at a time, since the session's bindings are shared.
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    /// Gives back the source pictures of the syntheses the device finished. A slot otherwise
    /// holds them until its reuse six syntheses later: with one in-between picture per source
    /// picture, six pictures the player has dropped, out of the decoder's own pool (32 layers
    /// for VP9). Never waits; a lost submission keeps them, as the drop does.
    fn release_finished(&mut self) {
        if self.uncertain {
            return;
        }
        let Ok(reached) = (unsafe {
            self.ctx
                .device
                .get_semaphore_counter_value(self.timeline.handle)
        }) else {
            return;
        };
        for slot in &mut self.slots {
            if slot.value <= reached {
                slot.held.clear();
            }
        }
        for slot in &mut self.classify_in_flight {
            if slot.as_ref().is_some_and(|c| c.value <= reached) {
                *slot = None;
            }
        }
        if let Ok(a_reached) = unsafe {
            self.ctx
                .device
                .get_semaphore_counter_value(self.analysis_timeline.handle)
        } {
            for slot in &mut self.camflow_in_flight {
                if slot.as_ref().is_some_and(|c| c.value <= a_reached) {
                    *slot = None;
                }
            }
        }
    }
    /// The analysis begun last, once the device finished it; never waits.
    pub fn poll(&mut self) -> Result<Option<Pair>> {
        self.release_finished();
        let Some(pending) = &self.pending else {
            return Ok(None);
        };
        let timeline = match pending.stage {
            AnalysisStage::Stats {
                on_analysis_queue: true,
            } => &self.analysis_timeline,
            AnalysisStage::Stats {
                on_analysis_queue: false,
            } => &self.timeline,
        };
        let reached = unsafe { self.ctx.device.get_semaphore_counter_value(timeline.handle) }
            .map_err(vk_error)?;
        if reached < pending.value {
            return Ok(None);
        }
        let analysis = self.pending.take().unwrap();
        match analysis.flow {
            Some(flow) => self.finish(analysis.a, analysis.b, flow, analysis.detail),
            None => Ok(Some(
                self.finish_diff(analysis.a.identity(), analysis.b.identity())?,
            )),
        }
    }
    /// Starts measuring luma difference between `a` and `b` via compute shader only (no NVOF).
    pub fn begin_diff(&mut self, a: &GpuFrame, b: &GpuFrame) -> Result<()> {
        self.check(a)?;
        self.check(b)?;
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        if self.pending.is_some() {
            return Err(Error::Invalid("motion analysis already in flight".into()));
        }
        for slot in &mut self.classify_in_flight {
            if let Some(prev) = slot.take() {
                self.timeline
                    .wait(prev.value)
                    .inspect_err(|_| self.uncertain = true)?;
            }
        }
        let d = self.ctx.device.clone();
        let p = self.params(a);
        let cmd = self.analysis[2];
        let set = self.analysis_set[2];
        self.bind(set, &[(0, a.luma), (2, b.luma)], &[(8, &self.stats_gpu)]);
        self.record(cmd)?;
        if let Some(bp) = self.bench_probe.as_mut() {
            bp.reset_range(cmd, 15, 2);
            bp.mark(cmd, 15);
            bp.mask |= BENCH_PAIR_MASK;
        }
        unsafe {
            d.cmd_fill_buffer(cmd, self.stats_gpu.handle, 0, vk::WHOLE_SIZE, 0);
            transfer_to_compute_barrier(&d, cmd);
            d.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipelines[9],
            );
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipeline_layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(
                cmd,
                self.resources.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                p.bytes(),
            );
            let step = self.scale * self.grid;
            d.cmd_dispatch(
                cmd,
                self.width.div_ceil(step).div_ceil(8),
                self.height.div_ceil(step).div_ceil(8),
                1,
            );
            let to_copy = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&to_copy),
            );
            d.cmd_copy_buffer(
                cmd,
                self.stats_gpu.handle,
                self.stats_readback.handle,
                &[vk::BufferCopy::default().size((10 + 32) * 4)],
            );
            let to_host = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&to_host),
            );
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 16);
            }
            d.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let compute_family = self.ctx.compute_family;
        match self.submit(compute_family, cmd, &[a.ready, b.ready]) {
            Ok(done) => {
                self.pending = Some(Analysis {
                    a: a.clone(),
                    b: b.clone(),
                    flow: None,
                    value: done,
                    stage: AnalysisStage::Stats {
                        on_analysis_queue: false,
                    },
                    detail: AnalysisDetail::Full,
                    _earlier: None,
                });
                Ok(())
            }
            Err(e) => {
                let compute = self.value;
                self.release_after([a.lease.clone(), b.lease.clone()], compute, 0, 0);
                Err(e)
            }
        }
    }
    /// Starts measuring the pair a → b without waiting; `poll` returns it.
    pub fn begin(&mut self, a: &GpuFrame, b: &GpuFrame) -> Result<()> {
        self.begin_with_detail(a, b, AnalysisDetail::Full)
    }
    pub fn begin_with_detail(
        &mut self,
        a: &GpuFrame,
        b: &GpuFrame,
        detail: AnalysisDetail,
    ) -> Result<()> {
        if !self.has_flow() {
            return self.begin_diff(a, b);
        }
        self.check(a)?;
        self.check(b)?;
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        if self.pending.is_some() {
            return Err(Error::Invalid("motion analysis already in flight".into()));
        }
        let want_nvof = self.of.is_some() && !detail.coarse_flow() && a.identity() != b.identity();
        let skip_luma = !want_nvof
            && self.scale == 1
            && a.format == vk::Format::G8_B8R8_2PLANE_420_UNORM
            && b.format == vk::Format::G8_B8R8_2PLANE_420_UNORM
            && self.width >= 32
            && self.height >= 32;
        let mut fresh = Vec::new();
        if !skip_luma {
            // Lumas: keep the two most recent, so a chain of pairs converts each picture once; the
            // device finished with the others (no analysis in flight).
            let (keep, spare): (Vec<_>, Vec<_>) = std::mem::take(&mut self.lumas)
                .into_iter()
                .partition(|(id, _)| *id == a.identity() || *id == b.identity());
            self.lumas = keep;
            let mut spare: Vec<Plane> = spare.into_iter().map(|(_, p)| p).collect();
            for f in [a, b] {
                if !self.lumas.iter().any(|(id, _)| *id == f.identity()) {
                    let p = match spare.pop() {
                        Some(p) => p,
                        None => Plane::new(
                            &self.ctx,
                            self.flow_extent,
                            vk::Format::R8_UNORM,
                            vk::Format::R8_UNORM,
                            if self.of.is_some() {
                                vk::OpticalFlowUsageFlagsNV::INPUT
                            } else {
                                vk::OpticalFlowUsageFlagsNV::empty()
                            },
                            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
                        )?,
                    };
                    fresh.push((f, p.image, p.native));
                    self.lumas.push((f.identity(), p));
                }
            }
        }
        keep_two_idle(&mut self.flows);
        let flow = match self.flows.iter().find(|f| {
            f.is_nvof == want_nvof
                && Arc::strong_count(f) == 1
                && (self.camflow.is_none() || f.cam_flow.is_some())
        }) {
            Some(f) => {
                f.classify_ready.store(0, Ordering::Release);
                f.camflow_ready.store(0, Ordering::Release);
                f.has_camflow.store(false, Ordering::Release);
                f.clone()
            }
            None => {
                // Our estimator writes vectors directly as storage images in `R16G16_SINT`.
                let (format, nv, usage) = if want_nvof {
                    (
                        FLOW,
                        vk::OpticalFlowUsageFlagsNV::OUTPUT,
                        vk::ImageUsageFlags::empty(),
                    )
                } else {
                    (
                        vk::Format::R16G16_SINT,
                        vk::OpticalFlowUsageFlagsNV::empty(),
                        vk::ImageUsageFlags::STORAGE,
                    )
                };
                let usage =
                    usage | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
                let mk = || {
                    Plane::new(
                        &self.ctx,
                        self.vectors(),
                        format,
                        vk::Format::R16G16_SINT,
                        nv,
                        usage,
                    )
                };
                let (cam_flow, cam_meta, cam_zone) = if let Some(cf) = &self.camflow {
                    let [fw, fh] = cf.flow_extent();
                    let [mw, mh] = cf.meta_extent();
                    let cf_plane = Plane::new(
                        &self.ctx,
                        vk::Extent2D {
                            width: fw,
                            height: fh,
                        },
                        vk::Format::R16G16B16A16_SFLOAT,
                        vk::Format::R16G16B16A16_SFLOAT,
                        vk::OpticalFlowUsageFlagsNV::empty(),
                        vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
                    )?;
                    let cm_plane = Plane::new(
                        &self.ctx,
                        vk::Extent2D {
                            width: mw,
                            height: mh,
                        },
                        vk::Format::R8G8B8A8_UNORM,
                        vk::Format::R8G8B8A8_UNORM,
                        vk::OpticalFlowUsageFlagsNV::empty(),
                        // `debug_cam_meta` copies it out, `debug_override_cam_meta` in.
                        vk::ImageUsageFlags::STORAGE
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST,
                    )?;
                    let cz_plane = Plane::new(
                        &self.ctx,
                        vk::Extent2D {
                            width: mw.div_ceil(2),
                            height: mh.div_ceil(2),
                        },
                        vk::Format::R8G8B8A8_UNORM,
                        vk::Format::R8G8B8A8_UNORM,
                        vk::OpticalFlowUsageFlagsNV::empty(),
                        // `debug_cam_meta` copies it out.
                        vk::ImageUsageFlags::STORAGE
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC,
                    )?;
                    (Some(cf_plane), Some(cm_plane), Some(cz_plane))
                } else {
                    (None, None, None)
                };
                let f = Arc::new(PairFlow {
                    fwd: mk()?,
                    bwd: mk()?,
                    evidence: Buffer::device_local(
                        &self.ctx,
                        self.vectors().width as u64 * self.vectors().height as u64 * 4,
                        vk::BufferUsageFlags::STORAGE_BUFFER,
                    )?,
                    warp: Buffer::device_local(
                        &self.ctx,
                        self.vectors().width as u64 * self.vectors().height as u64 * 8 + 4,
                        vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
                    )?,
                    hold: Buffer::device_local(
                        &self.ctx,
                        32,
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                    )?,
                    is_nvof: want_nvof,
                    classified: std::sync::atomic::AtomicU64::new(0),
                    classify_ready: std::sync::atomic::AtomicU64::new(0),
                    cam_flow,
                    cam_meta,
                    cam_zone,
                    has_camflow: std::sync::atomic::AtomicBool::new(false),
                    camflow_ready: std::sync::atomic::AtomicU64::new(0),
                });
                self.flows.push(f.clone());
                f
            }
        };
        let (luma_a, luma_b) = if skip_luma {
            (a.luma, b.luma)
        } else {
            (self.luma_view(a.identity()), self.luma_view(b.identity()))
        };
        let d = self.ctx.device.clone();
        let p = self.params(a);
        let cmd = self.analysis[0];
        self.record(cmd)?;
        if let Some(bp) = self.bench_probe.as_mut() {
            bp.reset_range(cmd, 0, 2);
            bp.mark(cmd, 0);
            bp.mask |= BENCH_LUMA_MASK;
        }
        unsafe {
            barrier_general(&d, cmd, &[flow.fwd.image, flow.bwd.image]);
            if !fresh.is_empty() {
                barrier_general(&d, cmd, &fresh.iter().map(|f| f.1).collect::<Vec<_>>());
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[0],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p.bytes(),
                );
            }
        }
        // One luma per descriptor set; at most two fresh pictures.
        for (i, (f, _, view)) in fresh.iter().enumerate() {
            let set = self.analysis_set[i];
            self.bind(set, &[(0, f.luma), (4, *view)], &[]);
            unsafe {
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_dispatch(
                    cmd,
                    self.flow_extent.width.div_ceil(8),
                    self.flow_extent.height.div_ceil(8),
                    1,
                );
            }
        }
        if let Some(bp) = self.bench_probe.as_ref() {
            bp.mark(cmd, 1);
        }
        if !want_nvof {
            // Native estimator (or NVOF CameraOnly/SteadyOnly/LockOnly): single submit with
            // 2-level indirect duplicate gate and fused indirect `classify` + `warp_*`.
            let earlier = if detail != AnalysisDetail::LockOnly
                && self
                    .analysed
                    .is_some_and(|last| last.contains(&a.identity()))
            {
                self.shot.as_ref().and_then(|(s, f)| {
                    (*s == self.shots && !Arc::ptr_eq(f, &flow)).then(|| f.clone())
                })
            } else {
                None
            };
            let camflow_only = detail == AnalysisDetail::CameraOnly && self.camflow.is_some();
            let precomputed = self.native_indirect_table(detail.coarse_flow(), camflow_only);
            let pre_bytes: &[u8] = unsafe {
                std::slice::from_raw_parts(precomputed.as_ptr().cast(), precomputed.len() * 4)
            };
            let set_stats = self.analysis_set[2];
            self.bind(
                set_stats,
                &[
                    (0, a.luma),
                    (2, b.luma),
                    (5, flow.fwd.shader),
                    (6, flow.bwd.shader),
                    (11, a.luma),
                    (12, a.chroma),
                    (13, b.luma),
                    (14, b.chroma),
                ],
                &[
                    (8, &self.stats_gpu),
                    (10, &flow.evidence),
                    (19, &flow.hold),
                    (21, &flow.warp),
                ],
            );
            let est_handle = self.estimator.as_ref().unwrap().vectors.handle;
            let est_cam_off = self.estimator.as_ref().unwrap().camera_at(0) * 4;
            unsafe {
                d.cmd_fill_buffer(
                    cmd,
                    self.stats_gpu.handle,
                    0,
                    (STATS_PRECOMPUTED * 4) as u64,
                    0,
                );
                d.cmd_update_buffer(
                    cmd,
                    self.stats_gpu.handle,
                    (STATS_PRECOMPUTED * 4) as u64,
                    pre_bytes,
                );
                d.cmd_fill_buffer(cmd, est_handle, est_cam_off, 8, 0);
                let hold_fill = if earlier.is_some() {
                    16
                } else {
                    vk::WHOLE_SIZE
                };
                d.cmd_fill_buffer(cmd, flow.hold.handle, 0, hold_fill, 0);
                if let Some(e) = &earlier {
                    d.cmd_copy_buffer(cmd, e.hold.handle, flow.hold.handle, &[HOLD_CARRY]);
                }
                transfer_to_compute_barrier(&d, cmd);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set_stats],
                    &[],
                );
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[28],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p.bytes(),
                );
                d.cmd_dispatch(cmd, self.width.div_ceil(32), self.height.div_ceil(8), 1);
                compute_barrier(&d, cmd);
                let mut p_gate = p;
                p_gate.count = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 12);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[29],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p_gate.bytes(),
                );
                d.cmd_dispatch(cmd, 1, 1, 1);
                compute_to_indirect_barrier(&d, cmd);
            }
            let init_sums = self.record_estimated_flow_into(
                cmd,
                a.identity(),
                b.identity(),
                &flow,
                [luma_a, luma_b],
                &p,
                detail,
            );
            self.record_stats_into(cmd, a, b, &flow, &p, true);
            if detail != AnalysisDetail::LockOnly {
                let layout = self.resources.pipeline_layout;
                let mut p_cg = p;
                p_cg.count = 1 << 11;
                p_cg.local = if camflow_only {
                    0
                } else {
                    (1 << 13) | (1 << 14) | (1 << 15)
                };
                p_cg.flags = match detail {
                    AnalysisDetail::AllMode => 1,
                    AnalysisDetail::SteadyOnly => 2,
                    AnalysisDetail::Full
                    | AnalysisDetail::CameraOnly
                    | AnalysisDetail::LockOnly => 0,
                };
                let mut p_cls = p;
                p_cls.hold_above = self.hold_above;
                p_cls.flags = if camflow_only {
                    64
                } else {
                    match detail {
                        AnalysisDetail::AllMode => 5,
                        AnalysisDetail::Full => 4,
                        AnalysisDetail::SteadyOnly => 2,
                        AnalysisDetail::CameraOnly | AnalysisDetail::LockOnly => 0,
                    }
                } | 8;
                unsafe {
                    compute_barrier(&d, cmd);
                    d.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        layout,
                        0,
                        &[set_stats],
                        &[],
                    );
                    d.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.resources.pipelines[32],
                    );
                    d.cmd_push_constants(
                        cmd,
                        layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        p_cg.bytes(),
                    );
                    d.cmd_dispatch(cmd, 1, 1, 1);
                    compute_to_indirect_barrier(&d, cmd);
                    if !camflow_only && let Some(bp) = self.bench_probe.as_mut() {
                        bp.reset_range(cmd, 17, 5);
                        bp.mark(cmd, 17);
                        bp.mask |= BENCH_CLASSIFY_MASK;
                    }
                    d.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.resources.pipelines[3],
                    );
                    d.cmd_push_constants(
                        cmd,
                        layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        p_cls.bytes(),
                    );
                    d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(11));
                    compute_barrier(&d, cmd);
                    if camflow_only {
                        compute_to_transfer_barrier(&d, cmd);
                        d.cmd_copy_buffer(
                            cmd,
                            flow.hold.handle,
                            self.stats_readback.handle,
                            &[vk::BufferCopy {
                                src_offset: 0,
                                dst_offset: 40,
                                size: 32,
                            }],
                        );
                        transfer_to_host_barrier(&d, cmd);
                    }
                    if !camflow_only {
                        let warp_slots = [13u32, 14, 15];
                        for (idx, (&pipeline, slot_id)) in self.resources.pipelines[11..14]
                            .iter()
                            .zip(warp_slots)
                            .enumerate()
                        {
                            if let Some(bp) = self.bench_probe.as_ref() {
                                bp.mark(cmd, 18 + idx as u32);
                            }
                            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                            d.cmd_dispatch_indirect(
                                cmd,
                                self.stats_gpu.handle,
                                indirect_offset(slot_id),
                            );
                            compute_barrier(&d, cmd);
                        }
                        if let Some(bp) = self.bench_probe.as_ref() {
                            bp.mark(cmd, 21);
                        }
                    }
                }
            }
            unsafe { d.end_command_buffer(cmd) }.map_err(vk_error)?;
            let compute_family = self.ctx.compute_family;
            let mut waits = vec![a.ready, b.ready];
            if earlier.is_some() {
                for slot in self.classify_in_flight.iter().flatten() {
                    waits.push((self.timeline.handle, slot.value));
                }
            }
            match self.submit(compute_family, cmd, &waits) {
                Ok(done) => {
                    if init_sums && let Some(est) = self.estimator.as_mut() {
                        est.sums_initialized = true;
                    }
                    flow.classified.store(0, Ordering::Release);
                    self.pending = Some(Analysis {
                        a: a.clone(),
                        b: b.clone(),
                        flow: Some(flow),
                        value: done,
                        stage: AnalysisStage::Stats {
                            on_analysis_queue: false,
                        },
                        detail,
                        _earlier: earlier,
                    });
                    return Ok(());
                }
                Err(e) => {
                    let (compute, analysis, flowed) =
                        (self.value, self.analysis_value, self.flow_value);
                    self.release_after(
                        [a.lease.clone(), b.lease.clone()],
                        compute,
                        analysis,
                        flowed,
                    );
                    return Err(e);
                }
            }
        }
        let luma_a_img = self.luma_image(a.identity());
        let luma_b_img = self.luma_image(b.identity());
        let flow_family = self.ctx.optical_flow.unwrap().0;
        if flow_family != self.ctx.compute_family {
            qf_transfer_barrier(
                &d,
                cmd,
                &[luma_a_img, luma_b_img, flow.fwd.image, flow.bwd.image],
                (
                    self.ctx.compute_family,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_WRITE,
                ),
                (
                    flow_family,
                    vk::PipelineStageFlags2::NONE,
                    vk::AccessFlags2::NONE,
                ),
            );
        }
        unsafe { d.end_command_buffer(cmd) }.map_err(vk_error)?;
        let compute_family = self.ctx.compute_family;
        let run = self
            .submit(compute_family, cmd, &[a.ready, b.ready])
            .and_then(|lumas_done| {
                let flowed = self.accelerated_flow(
                    &flow,
                    [luma_a, luma_b],
                    [luma_a_img, luma_b_img],
                    lumas_done,
                )?;
                let stats_cmd = self.record_stats(a, b, &flow, &p)?;
                self.submit_analysis(stats_cmd, &[(self.flow_timeline.handle, flowed)])
            });
        match run {
            Ok(stats_done) => {
                flow.classified.store(0, Ordering::Release);
                self.pending = Some(Analysis {
                    a: a.clone(),
                    b: b.clone(),
                    flow: Some(flow),
                    value: stats_done,
                    stage: AnalysisStage::Stats {
                        on_analysis_queue: true,
                    },
                    detail,
                    _earlier: None,
                });
                Ok(())
            }
            Err(e) => {
                // Everything submitted so far, this analysis's passes included.
                let (compute, analysis, flowed) =
                    (self.value, self.analysis_value, self.flow_value);
                self.release_after(
                    [a.lease.clone(), b.lease.clone()],
                    compute,
                    analysis,
                    flowed,
                );
                Err(e)
            }
        }
    }
    /// The accelerator's flow both ways; returns the flow counter's value.
    fn accelerated_flow(
        &mut self,
        flow: &Arc<PairFlow>,
        [luma_a, luma_b]: [vk::ImageView; 2],
        [luma_a_img, luma_b_img]: [vk::Image; 2],
        lumas_done: u64,
    ) -> Result<u64> {
        let d = self.ctx.device.clone();
        let Some(of) = self.of.as_ref() else {
            return Err(Error::Unsupported("optical flow unavailable".into()));
        };
        let fp = of.fp();
        let bind = |point, view| unsafe {
            (fp.bind_optical_flow_session_image_nv)(
                d.handle(),
                self.session,
                point,
                view,
                vk::ImageLayout::GENERAL,
            )
            .result()
            .map_err(vk_error)
        };
        use vk::OpticalFlowSessionBindingPointNV as B;
        bind(B::INPUT, luma_a)?;
        bind(B::REFERENCE, luma_b)?;
        bind(B::FLOW_VECTOR, flow.fwd.native)?;
        bind(B::BACKWARD_FLOW_VECTOR, flow.bwd.native)?;
        let cmd = self.analysis[1];
        self.record(cmd)?;
        if let Some(p) = self.bench_probe.as_mut() {
            p.reset_flow(cmd);
            p.mark_flow(cmd, 0);
            p.mask |= BENCH_NVOF_MASK;
        }
        let flow_family = self.ctx.optical_flow.unwrap().0;
        let qf_imgs = [luma_a_img, luma_b_img, flow.fwd.image, flow.bwd.image];
        if flow_family != self.ctx.compute_family {
            qf_transfer_barrier(
                &d,
                cmd,
                &qf_imgs,
                (
                    self.ctx.compute_family,
                    vk::PipelineStageFlags2::NONE,
                    vk::AccessFlags2::NONE,
                ),
                (
                    flow_family,
                    vk::PipelineStageFlags2::OPTICAL_FLOW_NV,
                    vk::AccessFlags2::OPTICAL_FLOW_READ_NV
                        | vk::AccessFlags2::OPTICAL_FLOW_WRITE_NV,
                ),
            );
        }
        unsafe {
            (fp.cmd_optical_flow_execute_nv)(
                cmd,
                self.session,
                &vk::OpticalFlowExecuteInfoNV::default(),
            );
            if let Some(p) = self.bench_probe.as_ref() {
                p.mark_flow(cmd, 1);
            }
            if flow_family != self.ctx.compute_family {
                qf_transfer_barrier(
                    &d,
                    cmd,
                    &qf_imgs,
                    (
                        flow_family,
                        vk::PipelineStageFlags2::OPTICAL_FLOW_NV,
                        vk::AccessFlags2::OPTICAL_FLOW_READ_NV
                            | vk::AccessFlags2::OPTICAL_FLOW_WRITE_NV,
                    ),
                    (
                        self.ctx.compute_family,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                    ),
                );
            }
            d.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let flowed = self.submit_counted(
            flow_family,
            cmd,
            &[(self.timeline.handle, lumas_done)],
            true,
        )?;
        Ok(flowed)
    }
    fn native_indirect_table(&self, coarse_only: bool, camflow: bool) -> [u32; INDIRECT_SLOTS * 3] {
        let est = self.estimator.as_ref().unwrap();
        let mut table = [0u32; INDIRECT_SLOTS * 3];
        let mut set_slot = |slot: usize, x: u32, y: u32, z: u32| {
            table[slot * 3] = x;
            table[slot * 3 + 1] = y;
            table[slot * 3 + 2] = z;
        };
        for (n, (level, radius, step)) in global_search(camflow).into_iter().enumerate() {
            let e = est.levels[level].0;
            let num_cands = (2 * radius + 1).pow(2) + u32::from(n == 0);
            let cands_per_wg = if num_cands <= 32 { 32 } else { 16 };
            let samples = |n: u32| {
                if camflow {
                    n.div_ceil(step)
                } else {
                    (n / 2 / step).max(1)
                }
            };
            let cols = samples(e.width);
            let rows = samples(e.height);
            let slot = match n {
                0 => 0,
                1 => 3,
                _ => 4,
            };
            set_slot(
                slot,
                cols.div_ceil(16),
                rows.div_ceil(16),
                num_cands.div_ceil(cands_per_wg),
            );
        }
        set_slot(1, 1, 1, 1);
        set_slot(2, 64, 1, 1);
        for k in (if coarse_only { 2 } else { 0 })..LEVELS {
            let g = Estimator::grid(est.levels[k].0);
            match k {
                3 => set_slot(5, g.0.div_ceil(4), g.1.div_ceil(4), 1),
                2 => set_slot(6, g.0.div_ceil(8), g.1.div_ceil(8), 1),
                1 => set_slot(7, g.0.div_ceil(8), g.1.div_ceil(8), 1),
                0 => set_slot(8, g.0.div_ceil(16), g.1.div_ceil(8), 1),
                _ => {}
            }
        }
        if coarse_only {
            let g0 = Estimator::grid(est.levels[0].0);
            set_slot(9, g0.0.div_ceil(8), g0.1.div_ceil(8), 1);
        }
        let v = self.vectors();
        set_slot(10, v.width.div_ceil(8), v.height.div_ceil(8), 1);
        set_slot(11, v.width.div_ceil(8), v.height.div_ceil(8), 1);
        let step = self.scale * self.grid;
        set_slot(
            12,
            self.width.div_ceil(step).div_ceil(8),
            self.height.div_ceil(step).div_ceil(8),
            1,
        );
        set_slot(13, v.width.div_ceil(8), v.height.div_ceil(8), 1);
        set_slot(14, v.height, 1, 1);
        set_slot(15, v.width, 1, 1);
        table
    }
    #[allow(clippy::too_many_arguments)]
    fn record_estimated_flow_into(
        &mut self,
        cmd: vk::CommandBuffer,
        a_id: u64,
        b_id: u64,
        flow: &Arc<PairFlow>,
        [luma_a, luma_b]: [vk::ImageView; 2],
        base: &Params,
        detail: AnalysisDetail,
    ) -> bool {
        let coarse_only = detail.coarse_flow();
        let d = self.ctx.device.clone();
        let (slot_a, slot_b, rebuild_mask) =
            self.estimator.as_mut().unwrap().choose_slots(a_id, b_id);
        let est = self.estimator.as_ref().unwrap();
        let set = est.set;
        self.bind(
            set,
            &[
                (11, luma_a),
                (13, luma_b),
                (22, flow.fwd.shader),
                (23, flow.bwd.shader),
            ],
            &[
                (17, &est.pyramid[slot_a]),
                (18, &est.pyramid[slot_b]),
                (8, &self.stats_gpu),
                (9, &est.vectors),
            ],
        );
        if let Some(p) = self.bench_probe.as_mut() {
            p.reset_range(cmd, 2, 13);
            p.mark(cmd, 2);
            p.mask |= BENCH_EST_MASK;
        }
        let need_init_sums = !self.estimator.as_ref().unwrap().sums_initialized;
        let est = self.estimator.as_ref().unwrap();
        let size = |e: vk::Extent2D| [e.width as f32, e.height as f32];
        let layout = self.resources.pipeline_layout;
        let push = |p: &Params| unsafe {
            d.cmd_push_constants(cmd, layout, vk::ShaderStageFlags::COMPUTE, 0, p.bytes())
        };
        unsafe {
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[set], &[]);
            if rebuild_mask != 0 {
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[14],
                );
                for k in 0..LEVELS - 1 {
                    let ((src, src_at), (dst, dst_at)) = (est.levels[k], est.levels[k + 1]);
                    let mut p = *base;
                    p.count = k as u32;
                    let [sw, sh] = size(src);
                    let [dw, dh] = size(dst);
                    p.nb[0] = [sw, sh, dw, dh];
                    p.nb[1] = [src_at as f32, dst_at as f32, rebuild_mask as f32, 0.0];
                    push(&p);
                    d.cmd_dispatch(cmd, dst.width.div_ceil(8), dst.height.div_ceil(8), 1);
                    compute_barrier(&d, cmd);
                }
            }
            if let Some(p) = self.bench_probe.as_ref() {
                p.mark(cmd, 3);
                p.mark(cmd, 4);
            }
            if need_init_sums {
                d.cmd_fill_buffer(
                    cmd,
                    est.vectors.handle,
                    est.sums_at() * 4,
                    GLOBAL_CANDIDATES * 4,
                    0,
                );
                transfer_to_compute_barrier(&d, cmd);
            }
            let camflow = detail == AnalysisDetail::CameraOnly && self.camflow.is_some();
            for (n, (level, radius, step)) in global_search(camflow).into_iter().enumerate() {
                let (e, at) = est.levels[level];
                let num_cands = (2 * radius + 1).pow(2) + u32::from(n == 0);
                let mut p = *base;
                p.count = level as u32;
                let [w, h] = size(e);
                p.nb[0] = [w, h, f32::from(camflow), 0.0];
                p.nb[1] = [
                    at as f32,
                    est.camera_at(0) as f32,
                    est.sums_at() as f32,
                    0.0,
                ];
                let cands_per_wg = if num_cands <= 32 { 32 } else { 16 };
                p.nb[2] = [
                    radius as f32,
                    step as f32,
                    f32::from(n == 0),
                    cands_per_wg as f32,
                ];
                push(&p);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[16],
                );
                let global_slot = match n {
                    0 => 0,
                    1 => 3,
                    _ => 4,
                };
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(global_slot));
                compute_barrier(&d, cmd);
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 5 + (n as u32) * 2);
                }
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[17],
                );
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(1));
                compute_barrier(&d, cmd);
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 6 + (n as u32) * 2);
                }
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 11);
            }
            // Blocks vote on the camera, across 64 parallel workgroups + 1-thread finish.
            {
                let mut p = *base;
                p.count = 0;
                let grid = Estimator::grid(est.levels[0].0);
                let [w, h] = size(est.levels[0].0);
                p.nb[0] = [w, h, 0.0, 0.0];
                p.nb[1] = [0.0, est.camera_at(0) as f32, est.sums_at() as f32, 0.0];
                p.nb[2] = [grid.0 as f32, grid.1 as f32, f32::from(camflow), 0.0];
                push(&p);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[18],
                );
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(2));
                compute_barrier(&d, cmd);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[19],
                );
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(1));
                compute_barrier(&d, cmd);
            }
            // Copy camera word into stats[6] and run Level-2 exact duplicate gate before L3..L0 search.
            {
                let copy_bar = [vk::MemoryBarrier2::default()
                    .src_stage_mask(
                        vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                    )
                    .src_access_mask(
                        vk::AccessFlags2::SHADER_STORAGE_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                    )
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(
                        vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::TRANSFER_WRITE,
                    )];
                d.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&copy_bar),
                );
                d.cmd_copy_buffer(
                    cmd,
                    est.vectors.handle,
                    self.stats_gpu.handle,
                    &[vk::BufferCopy {
                        src_offset: est.camera_at(0) * 4,
                        dst_offset: CAMERA_WORD as u64 * 4,
                        size: 4,
                    }],
                );
                transfer_to_compute_barrier(&d, cmd);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    layout,
                    0,
                    &[self.analysis_set[2]],
                    &[],
                );
                let mut p_diff = *base;
                p_diff.local = 1;
                push(&p_diff);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[9],
                );
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(12));
                compute_barrier(&d, cmd);
                let mut p_l2 = *base;
                p_l2.count = (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10);
                push(&p_l2);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[30],
                );
                d.cmd_dispatch(cmd, 1, 1, 1);
                compute_to_indirect_barrier(&d, cmd);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    layout,
                    0,
                    &[set],
                    &[],
                );
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 12);
                bp.mark(cmd, 13);
            }
            let min_level = if coarse_only { 2 } else { 0 };
            for k in (min_level..LEVELS).rev() {
                let (e, at) = est.levels[k];
                let grid = Estimator::grid(e);
                let coarsest = k + 1 == LEVELS;
                let parent = Estimator::grid(est.levels[(k + 1).min(LEVELS - 1)].0);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    if coarsest {
                        self.resources.pipelines[22]
                    } else if k == 0 {
                        self.resources.pipelines[23]
                    } else {
                        self.resources.pipelines[15]
                    },
                );
                let search_slot = match k {
                    3 => 5,
                    2 => 6,
                    1 => 7,
                    _ => 8,
                };
                for direction in 0..2 {
                    let mut p = *base;
                    p.count = k as u32;
                    p.local = direction;
                    let [w, h] = size(e);
                    p.nb[0] = [w, h, 0.0, 0.0];
                    let parent_at = if coarsest {
                        0
                    } else {
                        est.vectors_at(direction, k + 1)
                    };
                    p.nb[1] = [
                        at as f32,
                        parent_at as f32,
                        est.vectors_at(direction, k) as f32,
                        0.0,
                    ];
                    p.nb[2] = [
                        grid.0 as f32,
                        grid.1 as f32,
                        parent.0 as f32,
                        parent.1 as f32,
                    ];
                    p.nb[3] = [
                        if coarsest { 8.0 } else { 0.0 },
                        est.camera_at(direction) as f32,
                        0.0,
                        0.0,
                    ];
                    push(&p);
                    d.cmd_dispatch_indirect(
                        cmd,
                        self.stats_gpu.handle,
                        indirect_offset(search_slot),
                    );
                }
                compute_barrier(&d, cmd);
            }
            if coarse_only {
                let grid0 = Estimator::grid(est.levels[0].0);
                let grid2 = Estimator::grid(est.levels[2].0);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[20],
                );
                let mut p = *base;
                p.nb[1] = [
                    0.0,
                    est.vectors_at(0, 2) as f32,
                    est.vectors_at(1, 2) as f32,
                    0.0,
                ];
                p.nb[2] = [
                    grid0.0 as f32,
                    grid0.1 as f32,
                    grid2.0 as f32,
                    grid2.1 as f32,
                ];
                push(&p);
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(9));
                compute_barrier(&d, cmd);
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 14);
            }
        }
        need_init_sums
    }
    fn record_stats_into(
        &mut self,
        cmd: vk::CommandBuffer,
        a: &GpuFrame,
        b: &GpuFrame,
        flow: &Arc<PairFlow>,
        p: &Params,
        native: bool,
    ) {
        let d = self.ctx.device.clone();
        let set = self.analysis_set[2];
        if !native {
            self.bind(
                set,
                &[
                    (0, a.luma),
                    (2, b.luma),
                    (5, flow.fwd.shader),
                    (6, flow.bwd.shader),
                ],
                &[(8, &self.stats_gpu), (10, &flow.evidence)],
            );
        }
        if let Some(bp) = self.bench_probe.as_mut() {
            bp.reset_range(cmd, 15, 2);
            bp.mark(cmd, 15);
            bp.mask |= BENCH_PAIR_MASK;
        }
        let mut p_pair = *p;
        p_pair.local = u32::from(native);
        let v = self.vectors();
        unsafe {
            if native {
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[1],
                );
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p_pair.bytes(),
                );
                d.cmd_dispatch_indirect(cmd, self.stats_gpu.handle, indirect_offset(10));
            } else {
                let flow_family = self.ctx.optical_flow.unwrap().0;
                if flow_family != self.ctx.compute_family {
                    let qf_imgs = [
                        self.luma_image(a.identity()),
                        self.luma_image(b.identity()),
                        flow.fwd.image,
                        flow.bwd.image,
                    ];
                    qf_transfer_barrier(
                        &d,
                        cmd,
                        &qf_imgs,
                        (
                            flow_family,
                            vk::PipelineStageFlags2::NONE,
                            vk::AccessFlags2::NONE,
                        ),
                        (
                            self.ctx.compute_family,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_SAMPLED_READ,
                        ),
                    );
                }
                d.cmd_fill_buffer(
                    cmd,
                    self.stats_gpu.handle,
                    0,
                    (STATS_INDIRECT * 4) as u64,
                    0,
                );
                d.cmd_fill_buffer(cmd, flow.hold.handle, 0, vk::WHOLE_SIZE, 0);
                transfer_to_compute_barrier(&d, cmd);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[1],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p_pair.bytes(),
                );
                d.cmd_dispatch(cmd, v.width.div_ceil(8), v.height.div_ceil(8), 1);
                compute_barrier(&d, cmd);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[31],
                );
                d.cmd_dispatch(cmd, 2, 1, 1);
            }
            let to_copy = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&to_copy),
            );
            d.cmd_copy_buffer(
                cmd,
                self.stats_gpu.handle,
                self.stats_readback.handle,
                &[vk::BufferCopy::default().size(40)],
            );
            let to_host = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&to_host),
            );
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 16);
            }
        }
    }
    /// Step 3 of [`Motion::begin`], recorded only: the pair statistics (NVOF path).
    fn record_stats(
        &mut self,
        a: &GpuFrame,
        b: &GpuFrame,
        flow: &Arc<PairFlow>,
        p: &Params,
    ) -> Result<vk::CommandBuffer> {
        let cmd = self.analysis[2];
        self.record(cmd)?;
        self.record_stats_into(cmd, a, b, flow, p, false);
        unsafe { self.ctx.device.end_command_buffer(cmd) }.map_err(vk_error)?;
        Ok(cmd)
    }
    /// Drops `leases` once the compute, analysis and flow counters reach their completed values.
    fn release_after(&mut self, leases: [Lease; 2], compute: u64, analysis: u64, flow: u64) {
        let done = !self.uncertain
            && self.timeline.wait(compute).is_ok()
            && self.analysis_timeline.wait(analysis).is_ok()
            && self.flow_timeline.wait(flow).is_ok();
        if !done {
            self.uncertain = true;
            std::mem::forget(leases);
        }
    }
    /// Abandons the analysis in flight: waits for active GPU work to drain, then releases leases.
    pub fn cancel(&mut self) {
        if let Some(analysis) = self.pending.take() {
            let (compute, analysis_val) = match analysis.stage {
                AnalysisStage::Stats {
                    on_analysis_queue: true,
                } => (0, analysis.value),
                AnalysisStage::Stats {
                    on_analysis_queue: false,
                } => (analysis.value, 0),
            };
            self.release_after(
                [analysis.a.lease, analysis.b.lease],
                compute,
                analysis_val,
                self.flow_value,
            );
        }
        for c in std::mem::take(&mut self.classify_in_flight)
            .into_iter()
            .flatten()
        {
            self.release_after([c._a.lease, c._b.lease], c.value, 0, 0);
        }
        for c in std::mem::take(&mut self.camflow_in_flight)
            .into_iter()
            .flatten()
        {
            self.release_after([c._a.lease, c._b.lease], 0, c.value, 0);
        }
        self.camflow_history = None;
        if let Some(est) = self.estimator.as_mut() {
            est.pyramid_ids = [0, 0];
        }
    }
    fn finish(
        &mut self,
        a: GpuFrame,
        b: GpuFrame,
        flow: Arc<PairFlow>,
        detail: AnalysisDetail,
    ) -> Result<Option<Pair>> {
        let stats_t0 = self.bench_probe.is_some().then(std::time::Instant::now);
        let mapped_vec;
        let raw: &[u8] = match self.stats_readback.as_slice() {
            Some(s) => s,
            None => {
                mapped_vec = self.stats_readback.read()?;
                &mapped_vec
            }
        };
        let word = |i: usize| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
        let s = self.scale as f32;
        let consistent = word(0) as f32 / word(2).max(1) as f32;
        let (gx, gy, camera) = if !flow.is_nvof {
            let w = word(CAMERA_WORD);
            let gx = (w as u16 as i16) as f32 / 32.0;
            let gy = ((w >> 16) as u16 as i16) as f32 / 32.0;
            let cam = word(7).min(word(8)) as f32 / word(1).max(1) as f32 * consistent;
            (gx, gy, cam)
        } else {
            let gx = f32::from_bits(word(6));
            let gy = f32::from_bits(word(9));
            let cam = word(7).min(word(8)) as f32 / word(1).max(1) as f32 * consistent;
            (gx, gy, cam)
        };
        let stats = PairStats {
            global: [gx * s, gy * s],
            consistent,
            camera,
            diff_mean: word(3) as f32 / word(5).max(1) as f32 / 4.0,
            diff_max: word(4) as f32 / 4.0,
        };
        let (h0, h1, h2) = (word(10), word(11), word(12));
        if let (Some(t0), Some(bp)) = (stats_t0, self.bench_probe.as_mut()) {
            bp.stats_read_cpu_ms += t0.elapsed().as_secs_f64() * 1000.0;
        }
        let (a_id, b_id) = (a.identity(), b.identity());
        let pair = Pair {
            a: a_id,
            b: b_id,
            stats,
            flow: Some(flow.clone()),
            rigid: !flow.is_nvof && word(9) != 0,
            shot: self.shot_of(a_id, b_id, &stats),
        };
        if detail == AnalysisDetail::CameraOnly {
            if self.camflow.is_none() {
                self.camflow_stats.pre_attach += 1;
            } else {
                self.camflow_stats.total += 1;
            }
        }
        if stats.verdict() != PairVerdict::Motion {
            if stats.verdict() == PairVerdict::Cut {
                self.camflow_history = None;
            }
            if detail == AnalysisDetail::CameraOnly && self.camflow.is_some() {
                self.camflow_stats.non_motion += 1;
            }
            return Ok(Some(pair));
        }
        if detail == AnalysisDetail::CameraOnly && self.camflow.is_some() && !flow.is_nvof {
            let camera_still = stats.global[0].hypot(stats.global[1]) < 0.3;
            let pair_held = self.hold_above > 0.0
                && (h2 != 0
                    || (h1 > 0
                        && (h0 as f32) > self.hold_above * (HOLD_UNIT as f32) * (h1 as f32)));
            if camera_still || pair_held {
                if camera_still {
                    self.camflow_stats.skip_still += 1;
                } else {
                    self.camflow_stats.skip_held += 1;
                }
                self.camflow_history = None;
                flow.has_camflow.store(false, Ordering::Release);
                let _ = self.same_shot(&pair, &flow);
                flow.classify_ready.store(0, Ordering::Release);
                flow.classified.store(pair.a, Ordering::Release);
                return Ok(Some(pair));
            }
        }
        if matches!(detail, AnalysisDetail::CameraOnly | AnalysisDetail::Full)
            && self.camflow.is_some()
            && let (Some(flow_img), Some(meta_img), Some(zone_img)) = (
                flow.cam_flow.as_ref(),
                flow.cam_meta.as_ref(),
                flow.cam_zone.as_ref(),
            )
        {
            if detail == AnalysisDetail::CameraOnly {
                self.camflow_stats.ran += 1;
            }
            let cslot = self.camflow_slot;
            self.camflow_slot ^= 1;
            if let Some(prev) = self.camflow_in_flight[cslot].take() {
                self.analysis_timeline
                    .wait(prev.value)
                    .inspect_err(|_| self.uncertain = true)?;
            }
            let run_hold_classify = detail == AnalysisDetail::CameraOnly && flow.is_nvof;
            let earlier = if detail == AnalysisDetail::CameraOnly {
                self.same_shot(&pair, &flow)
            } else {
                None
            };
            let p_cls = if run_hold_classify {
                let mut p_cls = self.params(&a);
                p_cls.glob_x = stats.global[0] / self.scale as f32;
                p_cls.glob_y = stats.global[1] / self.scale as f32;
                p_cls.hold_above = self.hold_above;
                p_cls.flags = 64;
                self.bind(
                    self.classify_sets[cslot],
                    &[
                        (5, flow.fwd.shader),
                        (6, flow.bwd.shader),
                        (11, a.luma),
                        (12, a.chroma),
                        (13, b.luma),
                        (14, b.chroma),
                    ],
                    &[
                        (8, &self.stats_gpu),
                        (10, &flow.evidence),
                        (19, &flow.hold),
                        (21, &flow.warp),
                    ],
                );
                Some(p_cls)
            } else {
                None
            };
            // `camflow_zone`: the band around the fixed strokes, once per pair from the meta.
            // Only an adjacent pair can corroborate a fixed stroke. The timeline value
            // distinguishes it from a previously classified pair after a pool reuse.
            let prev_cam_val = earlier
                .as_ref()
                .map(|e| e.camflow_ready.load(Ordering::Acquire));
            let previous = earlier.as_ref().and_then(|e| {
                let ready = prev_cam_val?;
                let (shot, b, value, stats) = self.camflow_history?;
                (ready != 0 && (shot, b, value) == (pair.shot, pair.a, ready))
                    .then_some((e.cam_meta.as_ref()?.shader, stats))
            });
            let prev_meta = previous.map(|(meta, _)| meta);
            self.bind(
                self.zone_sets[cslot],
                &[
                    (11, a.luma),
                    (13, b.luma),
                    (25, meta_img.shader),
                    (26, zone_img.native),
                    (27, prev_meta.unwrap_or(meta_img.shader)),
                ],
                &[],
            );
            let mut p_zone = self.params(&a);
            p_zone.flags = 16;
            // Only the probe can supply a learned mask. Never trust the hand rule on a redraw.
            if matches!(self.debug_meta, Some((_, true))) {
                p_zone.flags |= 128;
            }
            p_zone.count = u32::from(prev_meta.is_some());
            // Consecutive redraws all break matches against the same pan. Comparing
            // against the last redraw would protect only the first change of pose.
            let reference = if let Some((_, pan)) = previous
                && stats.redraw_on_pan(pan, self.height)
            {
                p_zone.flags |= 64;
                // Slowly absorb sustained local motion so a new layer of parallax
                // cannot keep the old pan reference indefinitely.
                PairStats {
                    camera: pan.camera + (stats.camera - pan.camera) / 16.0,
                    consistent: pan.consistent + (stats.consistent - pan.consistent) / 16.0,
                    ..pan
                }
            } else {
                stats
            };
            // The gate grows with the camera step.
            p_zone.glob_x = stats.global[0] / self.scale as f32;
            p_zone.glob_y = stats.global[1] / self.scale as f32;
            let cam_scale = self.camflow.as_ref().map_or(1, rpv_nn::CamFlow::cam_scale);
            if cam_scale == 2 {
                p_zone.flags |= 32;
            }
            let zone_extent = self
                .camflow
                .as_ref()
                .map_or([1, 1], |cf| cf.meta_extent().map(|v| v.div_ceil(2)));
            let cam_cmd = self.camflow_cmds[cslot];
            self.record(cam_cmd)?;
            if detail == AnalysisDetail::CameraOnly
                && let Some(bp) = self.bench_probe.as_mut()
            {
                bp.reset_range(cam_cmd, 17, 5);
                bp.mark(cam_cmd, 17);
                bp.mask |= BENCH_CLASSIFY_MASK;
            }
            barrier_general(
                &self.ctx.device,
                cam_cmd,
                &[flow_img.image, meta_img.image, zone_img.image],
            );
            let reset_prev = self
                .camflow_history
                .is_none_or(|(shot, _, _, _)| shot != pair.shot);
            let to_cam_in = |f: &GpuFrame| rpv_nn::CamFrameIn {
                id: f.identity(),
                luma: f.luma,
                chroma: f.chroma,
                extent: f.extent(),
                layout: vk::ImageLayout::GENERAL,
                ten: f.format != vk::Format::G8_B8R8_2PLANE_420_UNORM,
                crop: f.crop,
                matrix: rpv_nn::ColorMatrix::from_h273(u16::from(f.color.matrix)),
                full_range: f.color.full_range,
            };
            let a_in = to_cam_in(&a);
            let b_in = to_cam_in(&b);
            let out = rpv_nn::CamOutput {
                flow_view: flow_img.native,
                meta_view: meta_img.native,
                global_cam: Some(stats.global),
            };
            let debug_meta = self.debug_meta.take().map(|(buf, _)| buf);
            unsafe {
                self.camflow
                    .as_mut()
                    .unwrap()
                    .record_yuv(cam_cmd, &a_in, &b_in, reset_prev, out)
                    .map_err(|e| Error::Invalid(format!("camflow record_yuv: {e}")))?;
                let d = &self.ctx.device;
                if let Some(texels) = &debug_meta {
                    let [mw, mh] = self.camflow.as_ref().unwrap().meta_extent();
                    let written = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
                    d.cmd_pipeline_barrier2(
                        cam_cmd,
                        &vk::DependencyInfo::default().memory_barriers(&written),
                    );
                    d.cmd_copy_buffer_to_image(
                        cam_cmd,
                        texels.handle,
                        meta_img.image,
                        vk::ImageLayout::GENERAL,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(
                                vk::ImageSubresourceLayers::default()
                                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                                    .layer_count(1),
                            )
                            .image_extent(vk::Extent3D {
                                width: mw,
                                height: mh,
                                depth: 1,
                            })],
                    );
                    transfer_to_compute_barrier(d, cam_cmd);
                }
                d.cmd_bind_pipeline(
                    cam_cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[34],
                );
                d.cmd_bind_descriptor_sets(
                    cam_cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[self.zone_sets[cslot]],
                    &[],
                );
                d.cmd_push_constants(
                    cam_cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p_zone.bytes(),
                );
                d.cmd_dispatch(
                    cam_cmd,
                    zone_extent[0].div_ceil(8),
                    zone_extent[1].div_ceil(8),
                    1,
                );
                compute_barrier(d, cam_cmd);
                if let Some(p_cls) = p_cls {
                    let d = &self.ctx.device;
                    let hold_fill = if earlier.is_some() {
                        16
                    } else {
                        vk::WHOLE_SIZE
                    };
                    d.cmd_fill_buffer(cam_cmd, flow.hold.handle, 0, hold_fill, 0);
                    if let Some(e) = &earlier {
                        d.cmd_copy_buffer(cam_cmd, e.hold.handle, flow.hold.handle, &[HOLD_CARRY]);
                    }
                    transfer_to_compute_barrier(d, cam_cmd);
                    d.cmd_bind_pipeline(
                        cam_cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.resources.pipelines[3],
                    );
                    d.cmd_bind_descriptor_sets(
                        cam_cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.resources.pipeline_layout,
                        0,
                        &[self.classify_sets[cslot]],
                        &[],
                    );
                    d.cmd_push_constants(
                        cam_cmd,
                        self.resources.pipeline_layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        p_cls.bytes(),
                    );
                    let v = self.vectors();
                    d.cmd_dispatch(cam_cmd, v.width.div_ceil(8), v.height.div_ceil(8), 1);
                    compute_barrier(d, cam_cmd);
                }
                if detail == AnalysisDetail::CameraOnly
                    && let Some(bp) = self.bench_probe.as_ref()
                {
                    for q in 18..=21 {
                        bp.mark(cam_cmd, q);
                    }
                }
                self.ctx
                    .device
                    .end_command_buffer(cam_cmd)
                    .map_err(vk_error)?;
            }
            let mut waits = vec![a.ready, b.ready];
            if let Some(val) = prev_cam_val.filter(|&value| value != 0) {
                waits.push((self.analysis_timeline.handle, val));
            }
            let cam_done = self.submit_analysis(cam_cmd, &waits)?;
            self.camflow_history = Some((pair.shot, pair.b, cam_done, reference));
            flow.camflow_ready.store(cam_done, Ordering::Release);
            flow.has_camflow.store(true, Ordering::Release);
            self.camflow_in_flight[cslot] = Some(ClassifyInFlight {
                value: cam_done,
                _a: a.clone(),
                _b: b.clone(),
                _flow: flow.clone(),
                _earlier: earlier,
                _debug_meta: debug_meta,
            });
            if detail == AnalysisDetail::CameraOnly {
                flow.classify_ready.store(0, Ordering::Release);
                flow.classified.store(pair.a, Ordering::Release);
                return Ok(Some(pair));
            }
        }
        let camera_still = stats.global[0].hypot(stats.global[1]) < 0.5;
        if detail == AnalysisDetail::LockOnly
            || (detail == AnalysisDetail::SteadyOnly && camera_still)
        {
            // Prevent on-demand `classify` inside `record_synth_canvas`; `flow.hold` was zeroed.
            flow.classified.store(pair.a, Ordering::Release);
            return Ok(Some(pair));
        }
        if !flow.is_nvof {
            let _ = self.same_shot(&pair, &flow);
            flow.classify_ready.store(0, Ordering::Release);
            flow.classified.store(pair.a, Ordering::Release);
            return Ok(Some(pair));
        }
        let slot = self.classify_slot;
        self.classify_slot ^= 1;
        if let Some(prev) = self.classify_in_flight[slot].take() {
            self.timeline
                .wait(prev.value)
                .inspect_err(|_| self.uncertain = true)?;
        }
        let earlier = self.same_shot(&pair, &flow);
        let prev_classify_val = self.classify_in_flight[slot ^ 1].as_ref().map(|c| c.value);
        let mut p = self.params(&a);
        p.glob_x = stats.global[0] / self.scale as f32;
        p.glob_y = stats.global[1] / self.scale as f32;
        p.hold_above = self.hold_above;
        p.flags = match detail {
            AnalysisDetail::AllMode => 5,
            AnalysisDetail::Full => 4,
            AnalysisDetail::SteadyOnly => 2,
            AnalysisDetail::CameraOnly | AnalysisDetail::LockOnly => 0,
        };
        let cmd = self.classify_cmds[slot];
        let set = self.classify_sets[slot];
        self.bind(
            set,
            &[
                (5, flow.fwd.shader),
                (6, flow.bwd.shader),
                (11, a.luma),
                (12, a.chroma),
                (13, b.luma),
                (14, b.chroma),
            ],
            &[
                (8, &self.stats_gpu),
                (10, &flow.evidence),
                (19, &flow.hold),
                (21, &flow.warp),
            ],
        );
        self.record(cmd)?;
        if let Some(bp) = self.bench_probe.as_mut() {
            bp.reset_range(cmd, 17, 5);
            bp.mark(cmd, 17);
            bp.mask |= BENCH_CLASSIFY_MASK;
        }
        let d = self.ctx.device.clone();
        let v = self.vectors();
        let run_warp =
            detail != AnalysisDetail::AllMode && stats.global[0].hypot(stats.global[1]) >= 0.499;
        unsafe {
            let hold_fill = if earlier.is_some() {
                16
            } else {
                vk::WHOLE_SIZE
            };
            d.cmd_fill_buffer(cmd, flow.hold.handle, 0, hold_fill, 0);
            if let Some(e) = &earlier {
                d.cmd_copy_buffer(cmd, e.hold.handle, flow.hold.handle, &[HOLD_CARRY]);
            }
            transfer_to_compute_barrier(&d, cmd);
            d.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipelines[3],
            );
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipeline_layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(
                cmd,
                self.resources.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                p.bytes(),
            );
            d.cmd_dispatch(cmd, v.width.div_ceil(8), v.height.div_ceil(8), 1);
            compute_barrier(&d, cmd);
            let dispatches = [
                (v.width.div_ceil(8), v.height.div_ceil(8)),
                (v.height, 1),
                (v.width, 1),
            ];
            for (idx, (&pipeline, (gx, gy))) in self.resources.pipelines[11..14]
                .iter()
                .zip(dispatches)
                .enumerate()
            {
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 18 + idx as u32);
                }
                if run_warp {
                    d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                    d.cmd_dispatch(cmd, gx, gy, 1);
                    compute_barrier(&d, cmd);
                }
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 21);
            }
            d.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let mut waits = vec![a.ready, b.ready];
        if earlier.is_some()
            && let Some(val) = prev_classify_val
        {
            waits.push((self.timeline.handle, val));
        }
        let done = self.submit(self.ctx.compute_family, cmd, &waits)?;
        flow.classify_ready.store(done, Ordering::Release);
        flow.classified.store(pair.a, Ordering::Release);
        self.classify_in_flight[slot] = Some(ClassifyInFlight {
            value: done,
            _a: a,
            _b: b,
            _flow: flow,
            _earlier: earlier,
            _debug_meta: None,
        });
        Ok(Some(pair))
    }
    fn finish_diff(&mut self, a: u64, b: u64) -> Result<Pair> {
        let mapped_vec;
        let raw: &[u8] = match self.stats_readback.as_slice() {
            Some(s) => s,
            None => {
                mapped_vec = self.stats_readback.read()?;
                &mapped_vec
            }
        };
        let word = |i: usize| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
        let overlap: u32 = (0..16).map(|i| word(10 + i).min(word(26 + i))).sum();
        let total = word(5).max(1) as f32;
        let stats = PairStats {
            global: [0.0, 0.0],
            consistent: overlap as f32 / total,
            camera: 0.0,
            diff_mean: word(3) as f32 / total / 4.0,
            diff_max: word(4) as f32 / 4.0,
        };
        Ok(Pair {
            a,
            b,
            stats,
            flow: None,
            rigid: false,
            shot: self.shot_of(a, b, &stats),
        })
    }
    /// Test aid: the raw forward (0), backward (1) or global (2) flow words of a pair.
    #[doc(hidden)]
    pub fn debug_flow(&mut self, pair: &Pair, which: u32) -> Result<Vec<[i16; 2]>> {
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        let (plane, extent) = match which {
            0 => (&flow.fwd, self.vectors()),
            _ => (&flow.bwd, self.vectors()),
        };
        let image = plane.image;
        let size = extent.width as u64 * extent.height as u64 * 4;
        let buffer = Buffer::new(&self.ctx, size, vk::BufferUsageFlags::TRANSFER_DST, None)?;
        let cmd = self.analysis[0];
        self.record(cmd)?;
        unsafe {
            compute_barrier(&self.ctx.device, cmd);
            self.ctx.device.cmd_copy_image_to_buffer(
                cmd,
                image,
                vk::ImageLayout::GENERAL,
                buffer.handle,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: extent.width,
                        height: extent.height,
                        depth: 1,
                    })],
            );
            compute_barrier(&self.ctx.device, cmd);
            self.ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let family = self.ctx.compute_family;
        let done = self.submit(family, cmd, &[])?;
        self.timeline.wait(done)?;
        Ok(buffer
            .read()?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| {
                [
                    i16::from_le_bytes([w[0], w[1]]),
                    i16::from_le_bytes([w[2], w[3]]),
                ]
            })
            .collect())
    }
    /// Test aid: CamFlow's meta picture of a pair (occlusion, rigidity, trust, fixed stroke), or
    /// with `zone` the band around its fixed strokes at half size, and its width, read back after
    /// a synthesis has waited on it.
    #[doc(hidden)]
    pub fn debug_cam_meta(&mut self, pair: &Pair, zone: bool) -> Result<(Vec<[u8; 4]>, u32)> {
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        let (meta, cf) = if zone { &flow.cam_zone } else { &flow.cam_meta }
            .as_ref()
            .zip(self.camflow.as_ref())
            .ok_or_else(|| Error::Invalid("pair has no CamFlow meta".into()))?;
        let [width, height] = cf
            .meta_extent()
            .map(|n| if zone { n.div_ceil(2) } else { n });
        let image = meta.image;
        let buffer = Buffer::new(
            &self.ctx,
            width as u64 * height as u64 * 4,
            vk::BufferUsageFlags::TRANSFER_DST,
            None,
        )?;
        let cmd = self.analysis[0];
        self.record(cmd)?;
        unsafe {
            compute_barrier(&self.ctx.device, cmd);
            self.ctx.device.cmd_copy_image_to_buffer(
                cmd,
                image,
                vk::ImageLayout::GENERAL,
                buffer.handle,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })],
            );
            compute_barrier(&self.ctx.device, cmd);
            self.ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let family = self.ctx.compute_family;
        let done = self.submit(family, cmd, &[])?;
        self.timeline.wait(done)?;
        let texels = buffer.read()?.as_chunks::<4>().0.to_vec();
        Ok((texels, width))
    }
    /// Test aid: the meta picture (`meta_extent` texels of occlusion, rigidity, trust and fixed
    /// stroke) the next pair CamFlow runs on writes over its own right after CamFlow, so its zone
    /// and syntheses read these instead. `None` drops a pending one; set or drop it before each
    /// analysis, since a pair CamFlow skips leaves it pending. In learned mode,
    /// a strong injected lock can also confirm a stroke on a changing pose.
    #[doc(hidden)]
    pub fn debug_override_cam_meta(
        &mut self,
        texels: Option<&[[u8; 4]]>,
        learned: bool,
    ) -> Result<()> {
        self.debug_meta = None;
        let Some(texels) = texels else {
            return Ok(());
        };
        let [w, h] = self
            .camflow
            .as_ref()
            .ok_or_else(|| Error::Invalid("CamFlow is off".into()))?
            .meta_extent();
        if texels.len() != w as usize * h as usize {
            return Err(Error::Invalid(format!(
                "{} meta texels for a {w}x{h} meta picture",
                texels.len()
            )));
        }
        let buffer = Buffer::new(
            &self.ctx,
            texels.len() as u64 * 4,
            vk::BufferUsageFlags::TRANSFER_SRC,
            None,
        )?;
        buffer.write(texels.as_flattened())?;
        self.debug_meta = Some((buffer, learned));
        Ok(())
    }
    #[doc(hidden)]
    pub fn debug_warp(&mut self, pair: &Pair) -> Result<Vec<u8>> {
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        let buffer = Buffer::new(
            &self.ctx,
            flow.warp.size,
            vk::BufferUsageFlags::TRANSFER_DST,
            None,
        )?;
        let cmd = self.analysis[0];
        self.record(cmd)?;
        let copy = [vk::BufferCopy::default().size(flow.warp.size)];
        unsafe {
            compute_to_transfer_barrier(&self.ctx.device, cmd);
            self.ctx
                .device
                .cmd_copy_buffer(cmd, flow.warp.handle, buffer.handle, &copy);
            transfer_to_host_barrier(&self.ctx.device, cmd);
            self.ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let family = self.ctx.compute_family;
        let done = self.submit(family, cmd, &[])?;
        self.timeline.wait(done)?;
        buffer.read()
    }
    /// Test aid: the eight hold words of a pair some synthesis has classified (see `hold` in the
    /// shader), read back once the device has finished them.
    #[doc(hidden)]
    pub fn debug_hold(&mut self, pair: &Pair) -> Result<[u32; 8]> {
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        let buffer = Buffer::new(&self.ctx, 32, vk::BufferUsageFlags::TRANSFER_DST, None)?;
        let cmd = self.analysis[0];
        self.record(cmd)?;
        let copy = [vk::BufferCopy::default().size(32)];
        unsafe {
            compute_to_transfer_barrier(&self.ctx.device, cmd);
            self.ctx
                .device
                .cmd_copy_buffer(cmd, flow.hold.handle, buffer.handle, &copy);
            transfer_to_host_barrier(&self.ctx.device, cmd);
            self.ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let family = self.ctx.compute_family;
        let done = self.submit(family, cmd, &[])?;
        self.timeline.wait(done)?;
        let raw = buffer.read()?;
        Ok(std::array::from_fn(|i| {
            u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
        }))
    }
    /// Whether `CamFlow` produced flow/meta maps for `pair`.
    #[doc(hidden)]
    pub fn camflow_ran(&self, pair: &Pair) -> bool {
        pair.flow
            .as_ref()
            .is_some_and(|f| f.has_camflow.load(Ordering::Acquire))
    }
    #[doc(hidden)]
    pub fn set_camflow_unfused_head(&mut self, unfused: bool) -> Result<()> {
        if let Some(cf) = self.camflow.as_mut() {
            cf.set_unfused_head(unfused)
                .map_err(|e| crate::Error::Unsupported(e.to_string()))?;
        }
        Ok(())
    }
    fn vectors(&self) -> vk::Extent2D {
        vk::Extent2D {
            width: self.flow_extent.width.div_ceil(self.grid),
            height: self.flow_extent.height.div_ceil(self.grid),
        }
    }
    fn luma_view(&self, id: u64) -> vk::ImageView {
        self.lumas.iter().find(|(i, _)| *i == id).unwrap().1.native
    }
    fn luma_image(&self, id: u64) -> vk::Image {
        self.lumas.iter().find(|(i, _)| *i == id).unwrap().1.image
    }

    /// The level above which [`Motion::synth`] holds a pair (8-bit levels; 0 turns the rule
    /// off). Starts at [`camera_hold`].
    /// The flow of the pair classified before `pair` when both belong to one shot, whatever was
    /// analysed between them; `pair` becomes the last classified.
    fn same_shot(&mut self, pair: &Pair, flow: &Arc<PairFlow>) -> Option<Arc<PairFlow>> {
        let last = self.shot.replace((pair.shot, flow.clone()));
        last.filter(|(shot, f)| *shot == pair.shot && !Arc::ptr_eq(f, flow))
            .map(|(_, f)| f)
    }
    /// The shot of the pair a → b just analysed: that of the pair analysed before it when this
    /// one starts at either of its pictures (after a repeated picture the player keeps the first)
    /// and neither is a cut; a new one otherwise (a cut, a seek, another file).
    fn shot_of(&mut self, a: u64, b: u64, stats: &PairStats) -> u64 {
        let cut = stats.verdict() == PairVerdict::Cut;
        if cut || !self.analysed.is_some_and(|last| last.contains(&a)) {
            self.shots += 1;
        }
        self.analysed = (!cut).then_some([a, b]);
        self.shots
    }
    pub fn set_hold_above(&mut self, level: f32) {
        // A flow grid too large for the shader's u32 sum leaves the rule off rather than wrapping.
        let v = self.vectors();
        let fits = v.width as u64 * v.height as u64 * 255 * HOLD_UNIT <= u32::MAX as u64;
        self.hold_above = if fits { level } else { 0.0 };
    }
    /// The picture at `alpha` between a and b; points that move with the camera move `shift` more.
    /// `shift_at_a`: the camera correction at a's own instant, where a held pair shows a.
    /// `local`: also interpolate motion that is not the camera's (live action); drawn animation
    /// holds it, so a new pose replaces the old one at once instead of morphing.
    /// `shown_a`, `shown_b`: the pictures that are sampled in place of a and b (their blends; a and
    /// b themselves when nothing is blended); `pair`, a and b keep identity, readiness and metadata.
    #[allow(clippy::too_many_arguments)] // the pair, its pictures and the pictures shown
    pub fn synth(
        &mut self,
        pair: &Pair,
        a: &GpuFrame,
        b: &GpuFrame,
        shown_a: &GpuFrame,
        shown_b: &GpuFrame,
        alpha: f32,
        shift: [f32; 2],
        shift_at_a: [f32; 2],
        local: bool,
    ) -> Result<GpuFrame> {
        if pair.a != a.identity() || pair.b != b.identity() {
            return Err(Error::Invalid(
                "motion pair does not match its pictures".into(),
            ));
        }
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        self.check(a)?;
        self.check(b)?;
        for shown in [shown_a, shown_b] {
            self.check(shown)?;
            if shown.format != a.format {
                return Err(Error::Invalid("motion shown picture format".into()));
            }
        }
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        let mut p = self.params(a);
        p.alpha = alpha.clamp(0.0, 1.0);
        p.glob_x = pair.stats.global[0] / self.scale as f32;
        p.glob_y = pair.stats.global[1] / self.scale as f32;
        p.local = local.into();
        p.shift_x = shift[0];
        p.shift_y = shift[1];
        p.hold_above = self.hold_above;
        p.nb[0] = [shift_at_a[0], shift_at_a[1], f32::from(pair.rigid), 0.0];
        let use_camflow = !local
            && alpha > 0.0
            && flow.has_camflow.load(Ordering::Acquire)
            && pair.stats.verdict() == PairVerdict::Motion
            && flow.cam_flow.is_some()
            && flow.cam_meta.is_some()
            && flow.cam_zone.is_some();
        if use_camflow {
            p.flags |= 16;
            if self.camflow.as_ref().is_some_and(|c| c.cam_scale() == 2) {
                p.flags |= 32;
            }
        }
        // Without CamFlow the band takes the dummy meta: only flag 16 reads it.
        let (cam_flow_view, cam_meta_view, cam_zone_view) = if use_camflow {
            (
                flow.cam_flow.as_ref().unwrap().shader,
                flow.cam_meta.as_ref().unwrap().shader,
                flow.cam_zone.as_ref().unwrap().shader,
            )
        } else {
            (
                self.dummy_cam_flow.as_ref().unwrap().shader,
                self.dummy_cam_meta.as_ref().unwrap().shader,
                self.dummy_cam_meta.as_ref().unwrap().shader,
            )
        };
        let i = self.next_slot;
        self.next_slot = (i + 1) % SLOTS;
        self.timeline
            .wait(self.slots[i].value)
            .inspect_err(|_| self.uncertain = true)?;
        self.slots[i].held.clear();
        self.slots[i].flow = None;
        if self.slots[i]
            .output
            .as_ref()
            .is_none_or(|o| o.size < p.total as u64)
        {
            self.slots[i].output = Some(Buffer::device_local(
                &self.ctx,
                p.total as u64,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            )?);
        }
        let image = self.output_image(a.format, a.extent())?;
        let (cmd, set) = (self.slots[i].cmd, self.slots[i].set);
        let output = self.slots[i].output.as_ref().unwrap();
        self.bind(
            set,
            &[
                (0, shown_a.luma),
                (1, shown_a.chroma),
                (2, shown_b.luma),
                (3, shown_b.chroma),
                (5, flow.fwd.shader),
                (6, flow.bwd.shader),
                // The pair itself for the hold measure, whatever is shown in its place.
                (11, a.luma),
                (12, a.chroma),
                (13, b.luma),
                (14, b.chroma),
                (24, cam_flow_view),
                (25, cam_meta_view),
                (27, cam_zone_view),
            ],
            &[
                (8, &self.stats_gpu),
                (9, output),
                (10, &flow.evidence),
                (19, &flow.hold),
                (21, &flow.warp),
            ],
        );
        let d = self.ctx.device.clone();
        let output = output.handle;
        self.record(cmd)?;
        // The camera classification needs the pair's camera motion: once, before its first picture.
        let classify = flow.classified.swap(pair.a, Ordering::AcqRel) != pair.a;
        let earlier = if classify {
            self.same_shot(pair, flow)
        } else {
            None
        };
        unsafe {
            if classify {
                let mut cp = p;
                cp.flags = if local {
                    5
                } else if use_camflow {
                    64
                } else {
                    0
                };
                let hold_fill = if earlier.is_some() {
                    16
                } else {
                    vk::WHOLE_SIZE
                };
                d.cmd_fill_buffer(cmd, flow.hold.handle, 0, hold_fill, 0);
                if let Some(e) = &earlier {
                    d.cmd_copy_buffer(cmd, e.hold.handle, flow.hold.handle, &[HOLD_CARRY]);
                }
                transfer_to_compute_barrier(&d, cmd);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[3],
                );
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    cp.bytes(),
                );
                let v = self.vectors();
                d.cmd_dispatch(cmd, v.width.div_ceil(8), v.height.div_ceil(8), 1);
                compute_barrier(&d, cmd);
                if !local
                    && !use_camflow
                    && pair.stats.global[0].hypot(pair.stats.global[1]) >= 0.499
                {
                    let dispatches = [
                        (v.width.div_ceil(8), v.height.div_ceil(8)),
                        (v.height, 1),
                        (v.width, 1),
                    ];
                    for (&pipeline, (gx, gy)) in
                        self.resources.pipelines[11..14].iter().zip(dispatches)
                    {
                        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                        d.cmd_dispatch(cmd, gx, gy, 1);
                        compute_barrier(&d, cmd);
                    }
                }
            }
            if split_synth(self.width, p.bytes) {
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[SYNTH_LUMA],
                );
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p.bytes(),
                );
                if let Some(bp) = self.bench_probe.as_mut() {
                    bp.reset_range(cmd, 28, 3);
                    bp.mark(cmd, 28);
                    bp.mask |= BENCH_SYNTH_MASK;
                }
                d.cmd_dispatch(cmd, self.width.div_ceil(32), self.height.div_ceil(16), 1);
                let cw = self.width / 2;
                let ch = self.height.div_ceil(2);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[SYNTH_CHROMA],
                );
                d.cmd_dispatch(cmd, cw.div_ceil(16), ch.div_ceil(16), 1);
            } else {
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[SYNTH_PACKED],
                );
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cmd,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    p.bytes(),
                );
                if let Some(bp) = self.bench_probe.as_mut() {
                    bp.reset_range(cmd, 28, 3);
                    bp.mark(cmd, 28);
                    bp.mask |= BENCH_SYNTH_MASK;
                }
                d.cmd_dispatch(cmd, 256, (p.total as u64).div_ceil(65536) as u32, 1);
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 29);
            }
            self.record_copy(cmd, output, &image, p.uv_offset as u64);
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 30);
            }
            d.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let compute_family = self.ctx.compute_family;
        let mut waits = vec![a.ready, b.ready, shown_a.ready, shown_b.ready];
        if use_camflow {
            let cam_val = flow.camflow_ready.load(Ordering::Acquire);
            if cam_val > 0 {
                waits.push((self.analysis_timeline.handle, cam_val));
            }
        }
        let classify_val = flow.classify_ready.load(Ordering::Acquire);
        if classify_val > 0 {
            waits.push((self.timeline.handle, classify_val));
        }
        let value = self.submit(compute_family, cmd, &waits)?;
        let slot = &mut self.slots[i];
        slot.value = value;
        slot.held = vec![
            a.lease.clone(),
            b.lease.clone(),
            shown_a.lease.clone(),
            shown_b.lease.clone(),
        ];
        slot.flow = Some(flow.clone());
        slot.earlier = earlier;
        image.initialized.store(true, Ordering::Release);
        // The camera-only picture is frame a alone.
        let near = if local && alpha > 0.5 { b } else { a };
        let pts = a.pts + ((b.pts - a.pts) as f64 * alpha as f64).round() as i64;
        Ok(GpuFrame {
            identity: rpv_core::next_picture_id(),
            pts,
            width: self.width,
            height: self.height,
            format: a.format,
            color: near.color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, value),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [0; 2],
            metadata: Box::new(near.metadata()),
        })
    }
    /// Records screen-space synthesis from already-restored `CanvasTarget` images into `cb`
    /// without allocating from the NV12 pool or submitting a separate command buffer.
    /// # Safety
    /// `cb` is recording on the compute/graphics queue; `target` and `a`/`b`/`shown_a`/`shown_b`
    /// stay valid until the submission completes (`CanvasHold` keeps flow buffers and frame leases).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_synth_canvas(
        &mut self,
        cb: vk::CommandBuffer,
        pair: &Pair,
        a: &GpuFrame,
        b: &GpuFrame,
        shown_a: &GpuFrame,
        shown_b: &GpuFrame,
        target: CanvasTarget,
        alpha: f32,
        shift: [f32; 2],
        shift_at_a: [f32; 2],
        local: bool,
    ) -> Result<CanvasHold> {
        if pair.a != a.identity() || pair.b != b.identity() {
            return Err(Error::Invalid(
                "motion pair does not match its pictures".into(),
            ));
        }
        let flow = pair
            .flow
            .as_ref()
            .ok_or_else(|| Error::Invalid("pair built without optical flow".into()))?;
        for frame in [a, b, shown_a, shown_b] {
            self.check(frame)?;
            if frame.format != a.format {
                return Err(Error::Invalid("motion shown picture format".into()));
            }
        }
        if target.canvas.contains(&0) || target.output.contains(&0) {
            return Err(Error::Invalid("motion canvas target extent".into()));
        }
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        let mut p = self.params(a);
        p.alpha = alpha;
        p.glob_x = pair.stats.global[0] / self.scale as f32;
        p.glob_y = pair.stats.global[1] / self.scale as f32;
        p.local = local.into();
        p.shift_x = shift[0];
        p.shift_y = shift[1];
        p.hold_above = self.hold_above;
        p.nb[0] = [shift_at_a[0], shift_at_a[1], f32::from(pair.rigid), 0.0];
        p.nb[1] = [
            f32::from_bits(target.canvas[0]),
            f32::from_bits(target.canvas[1]),
            f32::from_bits(target.origin[0]),
            f32::from_bits(target.origin[1]),
        ];
        p.nb[2] = [
            f32::from_bits(target.output[0]),
            f32::from_bits(target.output[1]),
            target.black_nits,
            f32::from(target.b_view != target.a_view),
        ];
        let use_camflow = !local
            && alpha > 0.0
            && flow.has_camflow.load(Ordering::Acquire)
            && pair.stats.verdict() == PairVerdict::Motion
            && flow.cam_flow.is_some()
            && flow.cam_meta.is_some()
            && flow.cam_zone.is_some();
        if use_camflow {
            p.flags |= 16;
            if self.camflow.as_ref().is_some_and(|c| c.cam_scale() == 2) {
                p.flags |= 32;
            }
        }
        // Without CamFlow the band takes the dummy meta: only flag 16 reads it.
        let (cam_flow_view, cam_meta_view, cam_zone_view) = if use_camflow {
            (
                flow.cam_flow.as_ref().unwrap().shader,
                flow.cam_meta.as_ref().unwrap().shader,
                flow.cam_zone.as_ref().unwrap().shader,
            )
        } else {
            (
                self.dummy_cam_flow.as_ref().unwrap().shader,
                self.dummy_cam_meta.as_ref().unwrap().shader,
                self.dummy_cam_meta.as_ref().unwrap().shader,
            )
        };
        let set = self.canvas_sets[self.next_canvas_set];
        self.next_canvas_set ^= 1;
        let classify = flow.classified.swap(pair.a, Ordering::AcqRel) != pair.a;
        if classify {
            self.bind(
                set,
                &[
                    (0, target.a_view),
                    (2, target.b_view),
                    (5, flow.fwd.shader),
                    (6, flow.bwd.shader),
                    (11, a.luma),
                    (12, a.chroma),
                    (13, b.luma),
                    (14, b.chroma),
                    (20, target.dst_view),
                    (24, cam_flow_view),
                    (25, cam_meta_view),
                    (27, cam_zone_view),
                ],
                &[
                    (8, &self.stats_gpu),
                    (10, &flow.evidence),
                    (19, &flow.hold),
                    (21, &flow.warp),
                ],
            );
        } else if local {
            self.bind(
                set,
                &[
                    (0, target.a_view),
                    (2, target.b_view),
                    (5, flow.fwd.shader),
                    (6, flow.bwd.shader),
                    (11, a.luma),
                    (13, b.luma),
                    (20, target.dst_view),
                    (24, cam_flow_view),
                    (25, cam_meta_view),
                    (27, cam_zone_view),
                ],
                &[
                    (8, &self.stats_gpu),
                    (10, &flow.evidence),
                    (19, &flow.hold),
                    (21, &flow.warp),
                ],
            );
        } else {
            self.bind(
                set,
                &[
                    (0, target.a_view),
                    (2, target.b_view),
                    (5, flow.fwd.shader),
                    // CamFlow's gate reads how still the pair itself stands.
                    (11, a.luma),
                    (13, b.luma),
                    (20, target.dst_view),
                    (24, cam_flow_view),
                    (25, cam_meta_view),
                    (27, cam_zone_view),
                ],
                &[(8, &self.stats_gpu), (19, &flow.hold), (21, &flow.warp)],
            );
        }
        let earlier = if classify {
            self.same_shot(pair, flow)
        } else {
            None
        };
        let d = &self.ctx.device;
        unsafe {
            let mem_in = [vk::MemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(
                    vk::AccessFlags2::SHADER_STORAGE_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                )
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
            let dst_barrier = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(vk::AccessFlags2::empty())
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(target.dst_image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default()
                    .memory_barriers(&mem_in)
                    .image_memory_barriers(&dst_barrier),
            );
            if classify {
                let mut cp = p;
                cp.flags = if local {
                    5
                } else if use_camflow {
                    64
                } else {
                    0
                };
                let hold_fill = if earlier.is_some() {
                    16
                } else {
                    vk::WHOLE_SIZE
                };
                d.cmd_fill_buffer(cb, flow.hold.handle, 0, hold_fill, 0);
                if let Some(e) = &earlier {
                    d.cmd_copy_buffer(cb, e.hold.handle, flow.hold.handle, &[HOLD_CARRY]);
                }
                transfer_to_compute_barrier(d, cb);
                d.cmd_bind_pipeline(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[3],
                );
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                d.cmd_push_constants(
                    cb,
                    self.resources.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    cp.bytes(),
                );
                let v = self.vectors();
                d.cmd_dispatch(cb, v.width.div_ceil(8), v.height.div_ceil(8), 1);
                compute_barrier(d, cb);
                if !local
                    && !use_camflow
                    && pair.stats.global[0].hypot(pair.stats.global[1]) >= 0.499
                {
                    let dispatches = [
                        (v.width.div_ceil(8), v.height.div_ceil(8)),
                        (v.height, 1),
                        (v.width, 1),
                    ];
                    for (&pipeline, (gx, gy)) in
                        self.resources.pipelines[11..14].iter().zip(dispatches)
                    {
                        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
                        d.cmd_dispatch(cb, gx, gy, 1);
                        compute_barrier(d, cb);
                    }
                }
            }
            let (pipe, tile) = if local {
                (
                    self.resources.pipelines[if target.dst_fp16 { 10 } else { 8 }],
                    8u32,
                )
            } else {
                (
                    self.resources.pipelines[if target.dst_fp16 { 27 } else { 26 }],
                    if target.dst_fp16 { 32u32 } else { 16u32 },
                )
            };
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipe);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipeline_layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(
                cb,
                self.resources.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                p.bytes(),
            );
            if let Some(bp) = self.bench_probe.as_mut() {
                bp.reset_range(cb, 31, 2);
                bp.mark(cb, 31);
                bp.mask |= BENCH_CANVAS_MASK;
            }
            d.cmd_dispatch(
                cb,
                target.canvas[0].div_ceil(tile),
                target.canvas[1].div_ceil(tile),
                1,
            );
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cb, 32);
            }
            let mem_out = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::TRANSFER,
                )
                .dst_access_mask(
                    vk::AccessFlags2::SHADER_SAMPLED_READ
                        | vk::AccessFlags2::SHADER_STORAGE_READ
                        | vk::AccessFlags2::TRANSFER_READ,
                )];
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mem_out));
        }
        let cam_wait = use_camflow
            .then(|| flow.camflow_ready.load(Ordering::Acquire))
            .filter(|&v| v > 0)
            .map(|v| (self.analysis_timeline.handle, v));
        let classify_val = flow.classify_ready.load(Ordering::Acquire);
        let classify_wait = (classify_val > 0).then_some((self.timeline.handle, classify_val));
        Ok(CanvasHold(
            flow.clone(),
            [
                a.lease.clone(),
                b.lease.clone(),
                shown_a.lease.clone(),
                shown_b.lease.clone(),
            ],
            earlier,
            [cam_wait, classify_wait],
            self.resources.clone(),
        ))
    }

    /// `centre` mixed with `others` (picture, offset in source px, base weight). Returns a picture in
    /// the source layout from the module's pool.
    ///
    /// The offset is where the content of the centre's pixel p sits in that neighbour, p + offset
    /// (the sum of the pairs' camera motion from the centre to it); the picture is resampled like
    /// `synth` does, by a Lanczos-4 whose weights are computed once for the whole picture. The
    /// centre weighs 3. At each pixel a neighbour counts by its base weight times a guard, 0 where
    /// the aligned neighbour still differs from the centre by 20 levels of 256 (8-bit levels at
    /// either depth) within 4 px of the pixel, 1 where it stays below 16: what moved on its own
    /// does not smear. The weights are renormalised per pixel; chroma takes those of the luma pixel
    /// at its top left. One to four neighbours (a weight of 0 skips one); with none, the caller
    /// should not call. Refused (`Unsupported`) when fewer than `SYNTH_HEADROOM` pool images are free.
    pub fn blend(
        &mut self,
        centre: &GpuFrame,
        others: &[(&GpuFrame, [f32; 2], f32)],
    ) -> Result<GpuFrame> {
        // shortcut: blend off above 1080p, upgrade when a 4K anime pan needs it
        if self.scale > 1 {
            return Err(Error::Unsupported("blend above 1080p".into()));
        }
        if others.is_empty() || others.len() > 4 {
            return Err(Error::Invalid("blend takes one to four neighbours".into()));
        }
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        // A blend never takes an image a synthesis needs.
        if self.free_images()? < SYNTH_HEADROOM {
            return Err(Error::Unsupported(
                "blend: motion image pool is nearly full".into(),
            ));
        }
        for f in std::iter::once(centre).chain(others.iter().map(|o| o.0)) {
            self.check(f)?;
            if f.format != centre.format {
                return Err(Error::Invalid("blend pictures differ in format".into()));
            }
        }
        let mut p = self.params(centre);
        p.count = others.len() as u32;
        for (k, (_, offset, weight)) in others.iter().enumerate() {
            p.nb[k] = [offset[0], offset[1], *weight, 0.0];
        }
        let i = self.next_slot;
        self.next_slot = (i + 1) % SLOTS;
        self.timeline
            .wait(self.slots[i].value)
            .inspect_err(|_| self.uncertain = true)?;
        self.slots[i].held.clear();
        self.slots[i].flow = None;
        if self.slots[i]
            .output
            .as_ref()
            .is_none_or(|o| o.size < p.total as u64)
        {
            self.slots[i].output = Some(Buffer::device_local(
                &self.ctx,
                p.total as u64,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            )?);
        }
        self.blend_buffers()?;
        let image = self.output_image(centre.format, centre.extent())?;
        let (cmd, set) = (self.slots[i].cmd, self.slots[i].set);
        let output = self.slots[i].output.as_ref().unwrap();
        let (sa, sb) = self.blend_scratch.as_ref().unwrap();
        // Neighbours 0 to 3 on bindings 2, 3 and 11 to 16; unused ones repeat the centre.
        let neighbour = |k: usize| others.get(k).map_or(centre, |o| o.0);
        self.bind(
            set,
            &[
                (0, centre.luma),
                (1, centre.chroma),
                (2, neighbour(0).luma),
                (3, neighbour(0).chroma),
                (11, neighbour(1).luma),
                (12, neighbour(1).chroma),
                (13, neighbour(2).luma),
                (14, neighbour(2).chroma),
                (15, neighbour(3).luma),
                (16, neighbour(3).chroma),
            ],
            &[(9, output), (17, sa), (18, sb)],
        );
        let d = self.ctx.device.clone();
        let output = output.handle;
        self.record(cmd)?;
        if let Some(bp) = self.bench_probe.as_mut() {
            bp.reset_range(cmd, 22, 6);
            bp.mark(cmd, 22);
            bp.mask |= BENCH_BLEND_MASK;
        }
        unsafe {
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipeline_layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(
                cmd,
                self.resources.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                p.bytes(),
            );
            // Align + fused 3x3 mean & 9x9 max + 2D luma mix with 1/4-res `sb` + chroma mix.
            d.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.resources.pipelines[4],
            );
            d.cmd_dispatch(cmd, self.width.div_ceil(16), self.height.div_ceil(16), 1);
            compute_barrier(&d, cmd);
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 23);
            }
            if (self.width * p.bytes).is_multiple_of(4) && self.width.div_ceil(2) * 2 == self.width
            {
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 24);
                }
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[33],
                );
                d.cmd_dispatch(cmd, self.width.div_ceil(32), self.height.div_ceil(16), 1);
                compute_barrier(&d, cmd);
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 25);
                }
                let cw = self.width / 2;
                let ch = self.height.div_ceil(2);
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[7],
                );
                d.cmd_dispatch(cmd, cw.div_ceil(16), ch.div_ceil(16), 1);
            } else {
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[5],
                );
                d.cmd_dispatch(cmd, self.width.div_ceil(16), self.height.div_ceil(16), 1);
                compute_barrier(&d, cmd);
                if let Some(bp) = self.bench_probe.as_ref() {
                    bp.mark(cmd, 24);
                    bp.mark(cmd, 25);
                }
                d.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.resources.pipelines[21],
                );
                d.cmd_dispatch(cmd, 256, (p.total as u64).div_ceil(65536) as u32, 1);
            }
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 26);
            }
            self.record_copy(cmd, output, &image, p.uv_offset as u64);
            if let Some(bp) = self.bench_probe.as_ref() {
                bp.mark(cmd, 27);
            }
            d.end_command_buffer(cmd).map_err(vk_error)?;
        }
        let compute_family = self.ctx.compute_family;
        // The working buffers are shared: after the previous blend.
        let mut waits = vec![centre.ready];
        waits.extend(others.iter().map(|o| o.0.ready));
        if self.blend_done > 0 {
            waits.push((self.timeline.handle, self.blend_done));
        }
        let value = self.submit(compute_family, cmd, &waits)?;
        self.blend_done = value;
        let slot = &mut self.slots[i];
        slot.value = value;
        slot.held = std::iter::once(centre)
            .chain(others.iter().map(|o| o.0))
            .map(|f| f.lease.clone())
            .collect();
        image.initialized.store(true, Ordering::Release);
        Ok(GpuFrame {
            identity: rpv_core::next_picture_id(),
            pts: centre.pts,
            width: self.width,
            height: self.height,
            format: centre.format,
            color: centre.color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, value),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [0; 2],
            metadata: Box::new(centre.metadata()),
        })
    }
    /// Copies a packed picture (`synth`'s layout: luma rows, then interleaved chroma rows at
    /// `uv_offset`) from `src` into `image`, readable by any stage when the commands finish.
    fn record_copy(&self, cmd: vk::CommandBuffer, src: vk::Buffer, image: &Image, uv_offset: u64) {
        let d = &self.ctx.device;
        unsafe {
            let layout = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_READ)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(if image.initialized.load(Ordering::Acquire) {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::UNDEFINED
                })
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image.handle)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )];
            let written = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            d.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default()
                    .memory_barriers(&written)
                    .image_memory_barriers(&layout),
            );
            let regions = copy_regions(
                image.format,
                [self.width, self.height],
                [image.extent.width, image.extent.height],
                uv_offset,
            );
            d.cmd_copy_buffer_to_image(cmd, src, image.handle, vk::ImageLayout::GENERAL, &regions);
            let done = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ)];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&done));
        }
    }

    /// As [`Motion::prepare`], for pictures made from `model`'s file frames (`None`: frames
    /// copied to the device): the pool is preallocated at the extent those pictures will have.
    pub fn prepare_like(&mut self, ten: bool, model: Option<&GpuFrame>) -> Result<()> {
        self.prepare(ten, model.map(GpuFrame::extent))
    }
    /// Allocates now what the first pictures of a file would (pictures, upload and output
    /// buffers), so its first refreshes do not pay for allocations.
    /// `decoded`: the storage extent of the decoder's pictures ([`GpuFrame::extent`]); `None` when
    /// the pictures come from the processor (see [`Motion::upload`]).
    pub fn prepare(&mut self, ten: bool, decoded: Option<[u32; 2]>) -> Result<()> {
        let uploads = decoded.is_none();
        let kind = self.pool_target(ten, decoded)?;
        let (_, total) = self.packed(if ten { 2 } else { 1 });
        let total = u64::from(total.next_multiple_of(4));
        for slot in &mut self.slots {
            if slot.output.as_ref().is_none_or(|o| o.size < total) {
                slot.output = Some(Buffer::device_local(
                    &self.ctx,
                    total,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
                )?);
            }
        }
        for upload in self.uploads.iter_mut().filter(|_| uploads) {
            if upload.1.as_ref().is_none_or(|b| b.size < total) {
                upload.1 = Some(Buffer::new(
                    &self.ctx,
                    total,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                    None,
                )?);
            }
        }
        // One analysis and one picture of a flat pair: the driver finishes building the
        // pipelines and the flow session at their first use, which costs several refreshes.
        let size = if ten { 2 } else { 1 };
        let (w, h) = (self.width as usize, self.height as usize);
        let plane = |pw: usize, ph: usize| rpv_core::Plane {
            stride: pw * size,
            data: vec![0x20; pw * ph * size],
        };
        let flat = rpv_core::VideoFrame::new(rpv_core::VideoFrameParts {
            pts: 0,
            width: self.width,
            height: self.height,
            format: if ten {
                rpv_core::PixelFormat::Yuv420p10
            } else {
                rpv_core::PixelFormat::Yuv420p
            },
            color: rpv_core::ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                plane(w, h),
                plane(w.div_ceil(2), h.div_ceil(2)),
                plane(w.div_ceil(2), h.div_ceil(2)),
            ],
        });
        // Taken before any target is set: every request fits, none drops anything.
        let (a, b) = (self.upload(&flat)?, self.upload(&flat)?);
        let pair = self.analyze(&a, &b)?;
        // A diff-only engine (no optical flow) never synthesizes: rife2x invents the pictures.
        let picture = match self.has_flow() {
            true => Some(self.synth(&pair, &a, &b, &a, &b, 0.5, [0.0; 2], [0.0; 2], false)?),
            false => None,
        };
        drop((pair, picture, a, b));
        // The flat pair is stored at the module's own extent: where the file's pictures are stored
        // otherwise, its images leave here (after the card finished them), and the pool is
        // preallocated for the file. Where they fit, they count towards the preallocation.
        self.settle(kind, prepared_count(uploads))
    }

    /// A picture decoded on the processor, copied to the device in the layout `synth` writes, so
    /// analysis and synthesis take it like a decoded one. 4:2:0 at 8 or 10 bits only.
    pub fn upload(&mut self, frame: &rpv_core::VideoFrame) -> Result<GpuFrame> {
        use rpv_core::PixelFormat as F;
        let (ten, interleaved) = match frame.format {
            F::Yuv420p => (false, false),
            F::Yuv420p10 => (true, false),
            F::Nv12 => (false, true),
            F::P010 => (true, true),
            _ => return Err(Error::Invalid("motion upload format".into())),
        };
        if frame.width != self.width || frame.height != self.height {
            return Err(Error::Invalid("motion upload extent".into()));
        }
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        let (w, h) = (frame.width as usize, frame.height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let size = if ten { 2 } else { 1 };
        let planes = if interleaved { 2 } else { 3 };
        if frame.planes.len() != planes {
            return Err(Error::Invalid("motion upload plane count".into()));
        }
        let fits = |p: &rpv_core::Plane, row: usize, rows: usize| {
            p.stride >= row && p.stride * (rows - 1) + row <= p.data.len()
        };
        let luma_row = w * size;
        let chroma_row = if interleaved { cw * 2 } else { cw } * size;
        if !fits(&frame.planes[0], luma_row, h)
            || frame.planes[1..].iter().any(|p| !fits(p, chroma_row, ch))
        {
            return Err(Error::Invalid("motion upload truncated plane".into()));
        }
        let (uv_offset, _) = self.packed(if ten { 2 } else { 1 });
        let uv_offset_us = uv_offset as usize;
        let total_bytes = uv_offset_us + ch * cw * 2 * size;
        let uv_offset = u64::from(uv_offset);
        let i = self.next_upload;
        self.next_upload = (i + 1) % self.uploads.len();
        self.timeline
            .wait(self.uploads[i].2)
            .inspect_err(|_| self.uncertain = true)?;
        if self.uploads[i]
            .1
            .as_ref()
            .is_none_or(|b| b.size < total_bytes as u64)
        {
            self.uploads[i].1 = Some(Buffer::new(
                &self.ctx,
                total_bytes as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
                None,
            )?);
        }
        let pack_t0 = self.bench_probe.is_some().then(std::time::Instant::now);
        let src = {
            let staging = self.uploads[i].1.as_mut().unwrap();
            let dst = staging
                .as_mut_slice()
                .ok_or_else(|| Error::Invalid("motion upload staging not mapped".into()))?;
            dst[h * luma_row..uv_offset_us].fill(0);
            pack_into(
                frame,
                ten,
                interleaved,
                uv_offset_us,
                &mut dst[..total_bytes],
            );
            staging.handle
        };
        if let (Some(t0), Some(bp)) = (pack_t0, self.bench_probe.as_mut()) {
            bp.upload_pack_cpu_ms += t0.elapsed().as_secs_f64() * 1000.0;
        }
        let cmd = self.uploads[i].0;
        let format = if ten {
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        } else {
            vk::Format::G8_B8R8_2PLANE_420_UNORM
        };
        let own = self.own_extent(format)?;
        let image = self.output_image(format, [own.width, own.height])?;
        self.record(cmd)?;
        self.record_copy(cmd, src, &image, uv_offset);
        unsafe { self.ctx.device.end_command_buffer(cmd) }.map_err(vk_error)?;
        let value = self.submit(self.ctx.compute_family, cmd, &[])?;
        self.uploads[i].2 = value;
        image.initialized.store(true, Ordering::Release);
        Ok(GpuFrame {
            identity: frame.identity(),
            pts: frame.pts,
            width: self.width,
            height: self.height,
            format,
            color: frame.color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, value),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [0; 2],
            metadata: Box::new(frame.metadata()),
        })
    }

    /// Records into `cmd` the copy of a picture in the layout `synth` writes (luma, then Cb, Cr
    /// interleaved at `packed`'s offset; bytes, or 16-bit words with the 10-bit code in the high
    /// bits, as `model.format`) into a free image of the pool, and returns it as a frame like
    /// `synth`'s: format, colour and metadata of `model` (which must have the engine's size), no
    /// crop, `pts`, a fresh identity. The pool does not hand the image out again while the frame
    /// or a clone of it lives. `ready` names value 0 of the engine's timeline, always reached:
    /// readiness is the caller's fence.
    ///
    /// # Safety
    /// `cmd` is recording and is submitted; `src` holds the picture when the copy runs (its writer
    /// recorded before it in `cmd`, or in an earlier completed submission); the frame is handed to
    /// anything that reads it only after `cmd`'s fence has signaled.
    pub unsafe fn frame_from_buffer(
        &mut self,
        cmd: vk::CommandBuffer,
        src: vk::Buffer,
        model: &GpuFrame,
        pts: i64,
    ) -> Result<GpuFrame> {
        let ten = match model.format {
            vk::Format::G8_B8R8_2PLANE_420_UNORM => false,
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 => true,
            _ => return Err(Error::Invalid("motion buffer frame format".into())),
        };
        if model.width != self.width || model.height != self.height {
            return Err(Error::Invalid("motion buffer frame extent".into()));
        }
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        let (uv_offset, _) = self.packed(if ten { 2 } else { 1 });
        let image = self.output_image(model.format, model.extent())?;
        // Its layout is known only once `cmd` is submitted: [`Motion::buffer_frame_submitted`].
        self.record_copy(cmd, src, &image, u64::from(uv_offset));
        Ok(GpuFrame {
            identity: rpv_core::next_picture_id(),
            pts,
            width: self.width,
            height: self.height,
            format: model.format,
            color: model.color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, 0),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [0; 2],
            metadata: Box::new(model.metadata()),
        })
    }

    /// The command buffer that recorded `frame`'s copy ([`Motion::frame_from_buffer`]) was
    /// submitted: its pool image is in the general layout from now on. Not called when the submit
    /// failed, so the image returns to the pool with its layout unknown (a later copy discards it).
    pub fn buffer_frame_submitted(frame: &GpuFrame) {
        frame.lease.image.initialized.store(true, Ordering::Release);
    }
    /// Whether `frame`'s pool image has a known layout (for the card tests).
    pub fn buffer_frame_written(frame: &GpuFrame) -> bool {
        frame.lease.image.initialized.load(Ordering::Acquire)
    }
    /// Images an output of the file's pictures can take: every one not leased. Idle ones of the
    /// prepared kind are taken, room is allocated, and at the cap idle ones of another kind leave
    /// through [`Motion::settle`] first ([`Motion::output_image`]).
    fn free_images(&self) -> Result<usize> {
        let pool = self
            .pool
            .lock()
            .map_err(|_| Error::Invalid("motion image pool lock poisoned".into()))?;
        Ok(free_count(&pool, POOL_IMAGES))
    }
    /// The format and stored extent of the file's pictures (`decoded`: the decoder's storage,
    /// none for processor copies), as `output_image` stores them.
    fn pool_target(
        &self,
        ten: bool,
        decoded: Option<[u32; 2]>,
    ) -> Result<(vk::Format, vk::Extent2D)> {
        let format = if ten {
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        } else {
            vk::Format::G8_B8R8_2PLANE_420_UNORM
        };
        let own = self.own_extent(format)?;
        let storage = decoded.unwrap_or([own.width, own.height]);
        Ok((format, self.stored_planar(format, storage)?))
    }
    /// The planar extent an output of `format` made from pictures stored at `storage` takes.
    fn stored_planar(&self, format: vk::Format, storage: [u32; 2]) -> Result<vk::Extent2D> {
        let own = self.own_extent(format)?;
        let [width, height] = stored_extent([own.width, own.height], storage);
        crate::resource::planar_extent(vk::Extent2D { width, height }, format)
    }
    /// As [`Motion::retarget`], for pictures made from `model`'s file frames.
    pub fn retarget_like(&mut self, ten: bool, model: Option<&GpuFrame>) -> Result<()> {
        self.retarget(ten, model.map(GpuFrame::extent))
    }
    /// Every fed frame. A new file, or a new frame source, on a prepared engine: when its pictures
    /// take another format or stored extent (1088 lines for card-decoded H.264, 1080 for HEVC or
    /// processor copies), the pool settles for the new kind ([`Motion::settle`]: the card
    /// finishes, idle images of the old kind leave, the new kind is preallocated). No warm-up (the
    /// pipelines are built). Same kind: nothing, unless images of another kind are left
    /// (`stale`), which leave once none of them is leased.
    pub fn retarget(&mut self, ten: bool, decoded: Option<[u32; 2]>) -> Result<()> {
        let kind = self.pool_target(ten, decoded)?;
        if self.target != Some(kind) {
            return self.settle(kind, prepared_count(decoded.is_none()));
        }
        if !self.stale {
            return Ok(());
        }
        let due = {
            let pool = self
                .pool
                .lock()
                .map_err(|_| Error::Invalid("motion image pool lock poisoned".into()))?;
            sweep(&pool, |i: &Image| fits(i, kind))
        };
        match due {
            Sweep::Wait => Ok(()),
            Sweep::Clear => {
                self.stale = false;
                Ok(())
            }
            Sweep::Drop => self.settle(kind, 0),
        }
    }
    /// The card finished everything this engine submitted or still holds to submit: the
    /// statistics pass of an analysis in flight is submitted (it reads the pair's pictures, which
    /// the analysis leases until it is polled), then the compute counter reaches the last value,
    /// then the syntheses' sources are given back. An engine that lost a submission never gets
    /// here.
    fn idle(&mut self) -> Result<()> {
        if self.uncertain {
            return Err(Error::Invalid("motion engine lost a submission".into()));
        }
        self.analysis_timeline
            .wait(self.analysis_value)
            .inspect_err(|_| self.uncertain = true)?;
        self.timeline
            .wait(self.value)
            .inspect_err(|_| self.uncertain = true)?;
        self.release_finished();
        Ok(())
    }
    /// The one place a live engine drops pool images: [`Motion::idle`] first, then idle images not
    /// of `kind` leave, then images of `kind` are made until `count` are idle, leaving a free slot
    /// for each leased image not of `kind` (at least one of `kind` is made).
    /// `target` is `kind` only once that succeeded; after a failure it is none (no claim), so the
    /// next fed frame settles again and keeps what was made.
    fn settle(&mut self, kind: (vk::Format, vk::Extent2D), count: usize) -> Result<()> {
        self.target = None;
        self.stale = false;
        let (pool, ctx) = (self.pool.clone(), self.ctx.clone());
        let left = settle_pool(
            &pool,
            || self.idle(),
            |i: &Image| fits(i, kind),
            count,
            POOL_IMAGES,
            || Image::plain(&ctx, kind.1, kind.0),
        )?;
        self.target = Some(kind);
        self.stale = left;
        Ok(())
    }
    /// The blend's f16 working buffers (16 bytes per pixel total), up to 1080p.
    fn blend_buffers(&mut self) -> Result<()> {
        if self.scale == 1 && self.blend_scratch.is_none() {
            let pixels = self.width as u64 * self.height as u64;
            let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
            self.blend_scratch = Some((
                Buffer::device_local(&self.ctx, 2 * 4 * pixels, storage)?,
                Buffer::device_local(&self.ctx, 2 * 4 * pixels, storage)?,
            ));
        }
        Ok(())
    }

    /// The picture's own extent, as the processor's pictures are stored.
    fn own_extent(&self, format: vk::Format) -> Result<vk::Extent2D> {
        crate::resource::planar_extent(
            vk::Extent2D {
                width: self.width,
                height: self.height,
            },
            format,
        )
    }
    /// `storage`: the extent of the source pictures' images. An output stored like its sources
    /// has the same image-chain geometry, so a switch between them does not rebuild the chain.
    /// Drops nothing itself: an idle image of the kind asked for, else a new one under the cap;
    /// at the cap, a request of the pool's kind lets idle images of other kinds go through
    /// [`Motion::settle`] first. A new image of another kind marks the pool `stale`.
    fn output_image(&mut self, format: vk::Format, storage: [u32; 2]) -> Result<Arc<Image>> {
        let kind = (format, self.stored_planar(format, storage)?);
        let ours = self.target.is_none_or(|t| t == kind);
        for settled in [false, true] {
            let mut pool = self
                .pool
                .lock()
                .map_err(|_| Error::Invalid("motion image pool lock poisoned".into()))?;
            match take(&pool, |i: &Image| fits(i, kind), POOL_IMAGES) {
                Take::Idle(k) => return Ok(pool[k].clone()),
                Take::Room => {
                    let i = Image::plain(&self.ctx, kind.1, kind.0)?;
                    pool.push(i.clone());
                    self.stale |= !ours;
                    return Ok(i);
                }
                Take::Full { idle_other } if ours && idle_other && !settled => {
                    drop(pool);
                    self.settle(kind, 0)?;
                }
                // Pictures kept for analysis (uploaded ones too), in-between ring, the one on screen.
                Take::Full { .. } => break,
            }
        }
        Err(Error::Invalid(
            "all motion image leases are still in use".into(),
        ))
    }
}
impl Drop for Motion {
    fn drop(&mut self) {
        if std::env::var_os("RPV_CAMFLOW_STATS").is_some()
            && (self.camflow_stats.total > 0 || self.camflow_stats.pre_attach > 0)
        {
            let s = &self.camflow_stats;
            let motion = s.ran + s.skip_still + s.skip_held;
            let skipped = s.skip_still + s.skip_held;
            let skip_motion_pct = if motion > 0 {
                (skipped as f64) * 100.0 / (motion as f64)
            } else {
                0.0
            };
            let ran_total_pct = if s.total > 0 {
                (s.ran as f64) * 100.0 / (s.total as f64)
            } else {
                0.0
            };
            eprintln!(
                "camflow_stats: total={} pre_attach={} non_motion={} motion={} ran={} skipped={} skip_still={} skip_held={} skip_of_motion={:.1}% ran_of_total={:.1}%",
                s.total,
                s.pre_attach,
                s.non_motion,
                motion,
                s.ran,
                skipped,
                s.skip_still,
                s.skip_held,
                skip_motion_pct,
                ran_total_pct
            );
        }
        if self.uncertain
            || self.timeline.wait(self.value).is_err()
            || self.analysis_timeline.wait(self.analysis_value).is_err()
            || self.flow_timeline.wait(self.flow_value).is_err()
        {
            // The device may still read these; leaking beats a use-after-free.
            std::mem::forget(Arc::clone(&self.resources));
            std::mem::forget(std::mem::take(&mut self.lumas));
            std::mem::forget(self.pending.take());
            for slot in &mut self.classify_in_flight {
                std::mem::forget(slot.take());
            }
            for slot in &mut self.camflow_in_flight {
                std::mem::forget(slot.take());
            }
            std::mem::forget(self.camflow.take());
            std::mem::forget(self.dummy_cam_flow.take());
            std::mem::forget(self.dummy_cam_meta.take());
            std::mem::forget(std::mem::take(&mut self.flows));
            std::mem::forget(std::mem::take(&mut self.slots));
            std::mem::forget(std::mem::take(&mut self.uploads));
            std::mem::forget(self.estimator.take());
            std::mem::forget(self.bench_probe.take());
            // Idle pool images too: only the pool owns them, and the card may still use them.
            if let Ok(mut pool) = self.pool.lock() {
                std::mem::forget(std::mem::take(&mut *pool));
            }
            return;
        }
        unsafe {
            let d = &self.ctx.device;
            if let Some(of) = &self.of {
                (of.fp().destroy_optical_flow_session_nv)(
                    d.handle(),
                    self.session,
                    std::ptr::null(),
                );
            }
        }
    }
}
/// The dominant motion of a 1/8-pixel histogram: the busiest half-pixel window, refined to the
/// mean inside it; flow pixels. A large still layer does not drag a pan towards zero.
#[cfg(test)]
fn peak(h: &[u32]) -> f32 {
    let window = |c: usize| -> u64 {
        h[c.saturating_sub(4)..(c + 5).min(h.len())]
            .iter()
            .map(|&v| v as u64)
            .sum()
    };
    let Some(c) = (0..h.len())
        .filter(|&c| h[c] > 0)
        .max_by_key(|&c| window(c))
    else {
        return 0.0;
    };
    let (mut n, mut sum) = (0.0, 0.0);
    for i in c.saturating_sub(6)..(c + 7).min(h.len()) {
        n += h[i] as f64;
        sum += h[i] as f64 * (i as f64 - (h.len() / 2) as f64);
    }
    (sum / n / 8.0) as f32
}
/// Points within a flow pixel of `at`.
#[cfg(test)]
fn near(h: &[u32], at: f32) -> u32 {
    let centre = (at * 8.0).round() as i64 + (h.len() / 2) as i64;
    (centre - 8..=centre + 8)
        .filter(|&i| i >= 0 && (i as usize) < h.len())
        .map(|i| h[i as usize])
        .sum()
}
/// The copy of a picture packed as `synth` writes it (luma, then Cb/Cr interleaved at `uv_offset`;
/// `size`: the picture's own size) into an image of `extent`, padding included: every texel past
/// the picture's own rows and columns repeats the last one (an odd width or height stored one
/// column or row wider, and codec block padding, 1088 lines for 1080).
fn copy_regions(
    format: vk::Format,
    [w, h]: [u32; 2],
    [ew, eh]: [u32; 2],
    uv_offset: u64,
) -> Vec<vk::BufferImageCopy> {
    let plane = |aspect, offset, size: [u32; 2]| {
        vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(aspect)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: size[0],
                height: size[1],
                depth: 1,
            })
    };
    let chroma = [w.div_ceil(2), h.div_ceil(2)];
    let mut regions = vec![
        plane(vk::ImageAspectFlags::PLANE_0, 0, [w, h]),
        plane(vk::ImageAspectFlags::PLANE_1, uv_offset, chroma),
    ];
    let bytes = if format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
        1
    } else {
        2
    };
    // The image's padding, from the real picture size (none where they are equal).
    padding_regions(
        &mut regions,
        vk::ImageAspectFlags::PLANE_0,
        0,
        bytes,
        [w, h],
        [ew, eh],
    );
    padding_regions(
        &mut regions,
        vk::ImageAspectFlags::PLANE_1,
        uv_offset,
        2 * bytes,
        chroma,
        [ew / 2, eh / 2],
    );
    regions
}
/// Copies of a packed plane's last row and column (`base`: its offset in the buffer, `texel`: its
/// bytes per texel, rows `w` texels long) into the plane's padding up to `storage`.
fn padding_regions(
    regions: &mut Vec<vk::BufferImageCopy>,
    aspect: vk::ImageAspectFlags,
    base: u64,
    texel: u32,
    [w, h]: [u32; 2],
    [sw, sh]: [u32; 2],
) {
    let region = |offset: u64, row: u32, at: [u32; 2], size: [u32; 2]| {
        vk::BufferImageCopy::default()
            .buffer_offset(base + offset * u64::from(texel))
            .buffer_row_length(row)
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(aspect)
                    .layer_count(1),
            )
            .image_offset(vk::Offset3D {
                x: at[0] as i32,
                y: at[1] as i32,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: size[0],
                height: size[1],
                depth: 1,
            })
    };
    let last_row = u64::from(h - 1) * u64::from(w);
    for y in h..sh {
        regions.push(region(last_row, 0, [0, y], [w, 1]));
    }
    for x in w..sw {
        // Rows `w` texels apart from the last texel of the first: the last column.
        regions.push(region(u64::from(w - 1), w, [x, 0], [1, h]));
        for y in h..sh {
            regions.push(region(last_row + u64::from(w - 1), 0, [x, y], [1, 1]));
        }
    }
}

/// The extent an output is stored at: its sources' storage when that only adds codec block
/// padding (under 32 texels each way: H.264 frame 16, field-coded 32), never below its own
/// extent (an odd source stores one column or row fewer). A picture far smaller than its
/// storage (AV1 at the sequence maximum, VP9 at the reservation) keeps its own extent: its
/// padding would take one copy region per texel column.
fn stored_extent(own: [u32; 2], storage: [u32; 2]) -> [u32; 2] {
    if (0..2).all(|i| storage[i].saturating_sub(own[i]) < 32) {
        [storage[0].max(own[0]), storage[1].max(own[1])]
    } else {
        own
    }
}

/// Idle entries beyond six leave (the flow pool: any idle one serves the next pair).
fn keep_two_idle<T>(pool: &mut Vec<Arc<T>>) {
    let mut seen = 0;
    pool.retain(|i| {
        let keep = Arc::strong_count(i) > 1 || seen < 6;
        seen += usize::from(Arc::strong_count(i) == 1);
        keep
    });
}
/// Entries a request of the pool's kind can take: every one not leased (idle ones of its kind are
/// taken, room is allocated, idle ones of another kind leave first at the cap).
fn free_count<T>(pool: &[Arc<T>], cap: usize) -> usize {
    cap.saturating_sub(pool.iter().filter(|i| Arc::strong_count(i) > 1).count())
}
/// What a request for an entry that `fit`s finds; it drops nothing.
#[derive(Debug, PartialEq, Eq)]
enum Take {
    /// This idle entry fits.
    Idle(usize),
    /// None fits; there is room for a new one under the cap.
    Room,
    /// None fits and the pool is at its cap; `idle_other`: idle entries that do not fit exist.
    Full { idle_other: bool },
}
fn take<T>(pool: &[Arc<T>], fit: impl Fn(&T) -> bool, cap: usize) -> Take {
    let idle = |i: &Arc<T>| Arc::strong_count(i) == 1;
    if let Some(k) = pool.iter().position(|i| idle(i) && fit(&**i)) {
        Take::Idle(k)
    } else if pool.len() < cap {
        Take::Room
    } else {
        Take::Full {
            idle_other: pool.iter().any(|i| idle(i) && !fit(&**i)),
        }
    }
}
/// What a fed frame of the pool's kind does with entries of another kind (`stale`).
#[derive(Debug, PartialEq, Eq)]
enum Sweep {
    /// None left: the flag clears.
    Clear,
    /// Some still leased: an output of their kind may still be asked for (its sources are those
    /// leases), so the idle ones stay to serve it.
    Wait,
    /// All idle: none can be asked for again; they leave through the safe drop.
    Drop,
}
fn sweep<T>(pool: &[Arc<T>], fit: impl Fn(&T) -> bool) -> Sweep {
    let (mut leased, mut idle) = (0, 0);
    for i in pool.iter().filter(|i| !fit(&***i)) {
        if Arc::strong_count(i) > 1 {
            leased += 1;
        } else {
            idle += 1;
        }
    }
    match (leased, idle) {
        (0, 0) => Sweep::Clear,
        (0, _) => Sweep::Drop,
        _ => Sweep::Wait,
    }
}
/// The safe drop, in its order: `idle` (the card finished every submission; on failure nothing is
/// touched), then idle entries that do not `fit` leave, then entries are made by `make` until
/// `count` fitting ones are idle, leaving one free slot per leased entry that does not fit (the
/// old kind's pictures still to be made from those leases), but at least one fitting entry.
/// The preallocation skipped is not made later: the new kind allocates as it needs under the cap.
/// Returns whether entries that do not fit remain (leased). A failed `make` keeps what was made
/// (it fits) and returns the error.
fn settle_pool<T>(
    pool: &Mutex<Vec<Arc<T>>>,
    idle: impl FnOnce() -> Result<()>,
    fit: impl Fn(&T) -> bool,
    count: usize,
    cap: usize,
    mut make: impl FnMut() -> Result<Arc<T>>,
) -> Result<bool> {
    idle()?;
    let mut pool = pool
        .lock()
        .map_err(|_| Error::Invalid("motion image pool lock poisoned".into()))?;
    pool.retain(|i| Arc::strong_count(i) > 1 || fit(&**i));
    let ready = pool
        .iter()
        .filter(|i| Arc::strong_count(i) == 1 && fit(&***i))
        .count();
    let leased_other = pool.iter().filter(|i| !fit(&***i)).count();
    let room = cap.saturating_sub(pool.len());
    let floor = usize::from(ready == 0);
    let new = count
        .saturating_sub(ready)
        .min(room.saturating_sub(leased_other).max(floor))
        .min(room);
    for _ in 0..new {
        pool.push(make()?);
    }
    Ok(pool.iter().any(|i| !fit(&**i)))
}
/// Whether an image is of `kind` (format, stored planar extent).
fn fits(i: &Image, kind: (vk::Format, vk::Extent2D)) -> bool {
    i.format == kind.0 && i.extent == kind.1
}
/// Images preallocated for a file: in-between ring and the picture on screen, plus the uploaded
/// read-ahead when the processor decodes.
fn prepared_count(uploads: bool) -> usize {
    if uploads { 14 } else { 8 }
}

/// Writes `frame`'s 4:2:0 planes directly into `out` in `synth`'s layout: luma rows, then U/V
/// interleaved; 10-bit samples in the high bits of 16 (P010). Caller has already verified `frame`
/// plane counts/extents and `out.len() == uv_offset + ch * cw * 2 * size`.
fn pack_into(
    frame: &rpv_core::VideoFrame,
    ten: bool,
    interleaved: bool,
    uv_offset: usize,
    out: &mut [u8],
) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let size = if ten { 2 } else { 1 };
    // Low-aligned 10-bit planar samples move to the high bits; P010 already is.
    let shift = if ten && !interleaved { 6 } else { 0 };
    let put = |dst: &mut [u8], src: &[u8]| {
        if shift == 0 {
            dst.copy_from_slice(src);
        } else {
            for (d, s) in dst
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<2>().0)
            {
                *d = (u16::from_le_bytes(*s) << shift).to_le_bytes();
            }
        }
    };
    let luma_row = w * size;
    let (luma, chroma) = out.split_at_mut(uv_offset);
    let luma = &mut luma[..h * luma_row];
    let y = &frame.planes[0];
    if shift == 0 && y.stride == luma_row {
        luma.copy_from_slice(&y.data[..h * luma_row]);
    } else {
        for (r, dst) in luma.chunks_exact_mut(luma_row).enumerate() {
            put(dst, &y.data[r * y.stride..r * y.stride + luma_row]);
        }
    }
    let uv_row = cw * 2 * size;
    if interleaved {
        let uv = &frame.planes[1];
        if shift == 0 && uv.stride == uv_row {
            chroma.copy_from_slice(&uv.data[..ch * uv_row]);
        } else {
            for (r, dst) in chroma.chunks_exact_mut(uv_row).enumerate() {
                put(dst, &uv.data[r * uv.stride..r * uv.stride + uv_row]);
            }
        }
    } else {
        let (u, v) = (&frame.planes[1], &frame.planes[2]);
        let mut stage = [0u8; 64];
        for (r, dst) in chroma.chunks_exact_mut(uv_row).enumerate() {
            let ur = &u.data[r * u.stride..r * u.stride + cw * size];
            let vr = &v.data[r * v.stride..r * v.stride + cw * size];
            let chunk_samples = 64 / (2 * size);
            let mut dst_off = 0usize;
            for (uchunk, vchunk) in ur
                .chunks(chunk_samples * size)
                .zip(vr.chunks(chunk_samples * size))
            {
                let mut soff = 0usize;
                for (us, vs) in uchunk.chunks_exact(size).zip(vchunk.chunks_exact(size)) {
                    put(&mut stage[soff..soff + size], us);
                    put(&mut stage[soff + size..soff + 2 * size], vs);
                    soff += 2 * size;
                }
                dst[dst_off..dst_off + soff].copy_from_slice(&stage[..soff]);
                dst_off += soff;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn synth_pipelines_cover_both_sample_sizes_for_each_width() {
        use super::{SYNTH_CHROMA, SYNTH_LUMA, SYNTH_PACKED, split_synth, synth_pipeline_required};

        for (width, nv12, p010) in [
            (1919, false, false),
            (1920, true, true),
            (1922, false, true),
        ] {
            assert_eq!(split_synth(width, 1), nv12);
            assert_eq!(split_synth(width, 2), p010);
            assert_eq!(synth_pipeline_required(width, SYNTH_PACKED), !nv12 || !p010);
            assert_eq!(synth_pipeline_required(width, SYNTH_LUMA), nv12 || p010);
            assert_eq!(synth_pipeline_required(width, SYNTH_CHROMA), nv12 || p010);
            assert!(synth_pipeline_required(width, 9)); // pair_diff, also needed by new_diff_only
        }
    }

    #[test]
    fn redraw_requires_a_steady_pan_and_broken_matches() {
        let stats = |x, consistent, camera| super::PairStats {
            global: [x, 0.0],
            consistent,
            camera,
            diff_mean: 8.0,
            diff_max: 60.0,
        };
        let prev = stats(10.56, 0.929, 0.854);
        let pose = stats(10.16, 0.907, 0.688);
        assert!(pose.redraw_on_pan(prev, 480));
        assert!(!pose.redraw_on_pan(pose, 480));
        assert!(!pose.redraw_on_pan(stats(-10.56, 0.929, 0.854), 480));
        assert!(!stats(20.0, 0.907, 0.688).redraw_on_pan(stats(20.0, 0.929, 0.854), 480));
        // A band slows from 8 to 4 px while the rest of the frame keeps moving at 8.
        assert!(!stats(7.91, 0.986, 0.826).redraw_on_pan(stats(8.0, 1.0, 1.0), 720));
    }

    #[test]
    fn camera_hold_reads_a_level_or_keeps_the_default() {
        use super::{CAMERA_HOLD, parse_hold};
        assert_eq!(parse_hold(None), CAMERA_HOLD);
        assert_eq!(parse_hold(Some("0")), 0.0);
        assert_eq!(parse_hold(Some(" 2.5 ")), 2.5);
        for bad in ["", "x", "-1", "nan", "inf"] {
            assert_eq!(parse_hold(Some(bad)), CAMERA_HOLD, "{bad:?}");
        }
    }
    #[test]
    fn every_pool_picture_takes_block_padded_storage_and_keeps_its_own_extent_otherwise() {
        use super::{copy_regions, stored_extent};
        // 1080p H.264 decodes into 1920x1088: in-between, blend, preallocation and the picture
        // made from a buffer (`frame_from_buffer` passes its model's storage to the same
        // `output_image`) key the image chain as the file frames do.
        assert_eq!(stored_extent([1920, 1080], [1920, 1088]), [1920, 1088]);
        // A cropped origin no longer matters: the storage alone decides (installed rule).
        // A storage far larger than the picture (AV1, VP9 reservations) keeps its own extent.
        assert_eq!(stored_extent([1280, 720], [1920, 1080]), [1280, 720]);
        // Processor copies and HEVC 1080p: already the picture's own extent.
        assert_eq!(stored_extent([1920, 1080], [1920, 1080]), [1920, 1080]);
        // Through the call `record_copy` makes: the picture, then its padding from the packed
        // buffer. 1080p in 1088 storage: 8 luma rows and 4 chroma rows, each the last row.
        let nv12 = vk::Format::G8_B8R8_2PLANE_420_UNORM;
        let uv = 1920 * 1080;
        let regions = copy_regions(nv12, [1920, 1080], [1920, 1088], uv);
        assert_eq!(regions.len(), 2 + 8 + 4);
        assert_eq!(regions[0].image_extent.width, 1920);
        assert_eq!(regions[0].image_extent.height, 1080);
        assert_eq!(regions[1].buffer_offset, uv);
        assert_eq!(regions[2].buffer_offset, 1079 * 1920);
        assert_eq!(
            (regions[2].image_offset.y, regions[9].image_offset.y),
            (1080, 1087)
        );
        assert_eq!(regions[2].image_extent.width, 1920);
        assert_eq!(regions[10].buffer_offset, uv + 539 * 960 * 2);
        assert_eq!(regions[10].image_offset.y, 540);
        // An odd width stored at its own (even) extent, one column wider: that column repeats the
        // last one, row by row. The picture's own extent is no reason to skip it.
        let columns = copy_regions(nv12, [1919, 1080], [1920, 1080], uv);
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0].image_extent.width, 1919);
        assert_eq!(
            (columns[2].buffer_offset, columns[2].buffer_row_length),
            (1918, 1919)
        );
        assert_eq!(columns[2].image_offset.x, 1919);
        assert_eq!(columns[2].image_extent.height, 1080);
        // An odd height: its extra row; 10 bits: offsets in 16-bit words.
        let rows = copy_regions(
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
            [1920, 1079],
            [1920, 1080],
            2 * uv,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].buffer_offset, 1078 * 1920 * 2);
        assert_eq!(rows[2].image_offset.y, 1079);
        // Equal: the picture alone.
        assert_eq!(copy_regions(nv12, [1920, 1080], [1920, 1080], uv).len(), 2);
    }
    #[test]
    fn a_file_stored_otherwise_leaves_no_dead_slot_in_the_pool() {
        use super::{Sweep, Take, free_count, keep_two_idle, settle_pool, sweep, take};
        use rpv_core::{Error, Result};
        use std::{
            cell::RefCell,
            sync::{Arc, Mutex},
        };
        let images = |kind: u32, n: usize| (0..n).map(move |_| Arc::new(kind)).collect::<Vec<_>>();
        let (h264, hevc) = (|k: &u32| *k == 1088, |k: &u32| *k == 1080);
        let make = |kind: u32| move || -> Result<Arc<u32>> { Ok(Arc::new(kind)) };
        // A card-decoded H.264 file: ten 1088-line pictures, two still leased (on screen) when the
        // next file, HEVC at the same size (1080 lines), is fed.
        let pool = Mutex::new(images(1088, 10));
        let leased: Vec<_> = pool.lock().unwrap()[..2].to_vec();
        // The kind change: the wait comes first and sees the pool untouched; idle images of the
        // old kind leave only after it; eight of the new kind are made; the leased two remain.
        let order = RefCell::new(vec![]);
        let wait = || {
            order
                .borrow_mut()
                .push(pool.try_lock().map(|p| p.len()).unwrap_or(0));
            Ok(())
        };
        let left = settle_pool(&pool, wait, hevc, 8, 24, make(1080)).unwrap();
        assert_eq!(*order.borrow(), [10], "waited before anything left");
        assert!(left, "the leased old-kind images remain");
        assert_eq!(pool.lock().unwrap().len(), 2 + 8);
        // A wait that fails (a lost submission) drops nothing and makes nothing.
        let failed = || Err(Error::Invalid("lost".into()));
        assert!(settle_pool(&pool, failed, h264, 8, 24, make(1088)).is_err());
        assert_eq!(pool.lock().unwrap().len(), 10);
        let mut p = pool.into_inner().unwrap();
        // A request of the old kind (an in-between of a picture still queued): it drops nothing,
        // takes room, and the new kind's eight preallocated images are still there after it.
        assert_eq!(take(&p, h264, 24), Take::Room);
        p.push(Arc::new(1088));
        let tail = p.last().unwrap().clone();
        assert_eq!(p.len(), 11);
        assert!(matches!(take(&p, hevc, 24), Take::Idle(k) if *p[k] == 1080));
        // Given back, that image serves the next request of its kind instead of a new one: the
        // old kind's tail costs the images it needs, once.
        drop(tail);
        assert!(matches!(take(&p, h264, 24), Take::Idle(10)));
        // While an old-kind image is leased, its idle ones wait; once none is, they go, through
        // the same safe drop, at a later fed frame.
        assert_eq!(sweep(&p, hevc), Sweep::Wait);
        drop(leased);
        assert_eq!(sweep(&p, hevc), Sweep::Drop);
        let pool = Mutex::new(p);
        assert!(!settle_pool(&pool, || Ok(()), hevc, 0, 24, make(1080)).unwrap());
        let p = pool.into_inner().unwrap();
        assert!(p.iter().all(|k| **k == 1080));
        assert_eq!(sweep(&p, hevc), Sweep::Clear);
        // The fast path of a fed frame of the same kind: settling again finds nothing to drop and
        // nothing to make (`retarget` does not even get here: `target` unchanged, `stale` false).
        let pool = Mutex::new(p);
        let made = RefCell::new(0);
        let count = || {
            *made.borrow_mut() += 1;
            Ok(Arc::new(1080))
        };
        assert!(!settle_pool(&pool, || Ok(()), hevc, 8, 24, count).unwrap());
        assert_eq!((*made.borrow(), pool.lock().unwrap().len()), (0, 8));
        // An allocation that fails half-way keeps what it made (it fits) and reports the error;
        // the next try makes only the rest.
        let pool = Mutex::new(images(1088, 3));
        let budget = RefCell::new(2);
        let scarce = || {
            let mut b = budget.borrow_mut();
            if *b == 0 {
                return Err(Error::Invalid("out of memory".into()));
            }
            *b -= 1;
            Ok(Arc::new(1080))
        };
        assert!(settle_pool(&pool, || Ok(()), hevc, 8, 24, scarce).is_err());
        assert_eq!(*pool.lock().unwrap(), images(1080, 2));
        assert!(!settle_pool(&pool, || Ok(()), hevc, 8, 24, make(1080)).unwrap());
        assert_eq!(pool.lock().unwrap().len(), 8);
        // A card-to-software hand-over with ten old-kind pictures still leased: the preallocation
        // leaves them ten free slots (14 asked, 4 made), so the ten in-betweens still to come from
        // them all find room, and the new kind's requests after them all succeed.
        let pool = Mutex::new(images(1088, 10));
        let old_leased: Vec<_> = pool.lock().unwrap().to_vec();
        assert!(settle_pool(&pool, || Ok(()), hevc, 14, 24, make(1080)).unwrap());
        let mut p = pool.into_inner().unwrap();
        assert_eq!(p.len(), 14);
        let mut tail = vec![];
        for _ in 0..10 {
            assert_eq!(take(&p, h264, 24), Take::Room);
            p.push(Arc::new(1088));
            tail.push(p.last().unwrap().clone());
        }
        // Shown and given back; the screen moved on to the new kind.
        drop((tail, old_leased));
        let mut new_kind = vec![];
        for _ in 0..12 {
            let k = match take(&p, hevc, 24) {
                Take::Idle(k) => k,
                Take::Room => {
                    p.push(Arc::new(1080));
                    p.len() - 1
                }
                // `output_image` at the cap for the pool's kind: the safe drop, then room.
                Take::Full { idle_other: true } => {
                    let pool = Mutex::new(std::mem::take(&mut p));
                    assert!(!settle_pool(&pool, || Ok(()), hevc, 0, 24, make(1080)).unwrap());
                    p = pool.into_inner().unwrap();
                    assert_eq!(take(&p, hevc, 24), Take::Room);
                    p.push(Arc::new(1080));
                    p.len() - 1
                }
                full => panic!("a new-kind request failed: {full:?}"),
            };
            new_kind.push(p[k].clone());
        }
        assert!(p.iter().all(|k| **k == 1080));
        assert_eq!(sweep(&p, hevc), Sweep::Clear);
        // Every slot leased by the old kind: the new kind still gets one image.
        let pool = Mutex::new(images(1088, 24));
        let all_leased: Vec<_> = pool.lock().unwrap().to_vec();
        settle_pool(&pool, || Ok(()), hevc, 14, 24, make(1080)).unwrap();
        assert_eq!(pool.lock().unwrap().len(), 24, "no room: nothing made");
        drop(all_leased);
        let pool = Mutex::new(images(1088, 20));
        let leased: Vec<_> = pool.lock().unwrap().to_vec();
        settle_pool(&pool, || Ok(()), hevc, 14, 24, make(1080)).unwrap();
        assert_eq!(
            pool.lock().unwrap().len(),
            21,
            "the floor: one image of the new kind"
        );
        drop(leased);
        // At the cap: room only through the safe drop, for a request of the pool's kind.
        let mut full = images(1080, 22);
        full.extend(images(1088, 2));
        let busy: Vec<_> = full[..22].to_vec();
        assert_eq!(take(&full, hevc, 24), Take::Full { idle_other: true });
        // Every image not leased is free for the pool's kind, whatever its kind.
        assert_eq!(free_count(&full, 24), 2);
        drop(busy);
        assert_eq!(free_count(&full, 24), 24);
        assert_eq!(free_count(&full[..3], 24), 24);
        // The flow pool keeps six idle entries.
        keep_two_idle(&mut full);
        assert_eq!(full.len(), 6);
    }
    use super::*;
    #[test]
    fn outputs_follow_block_padding_but_not_a_larger_reservation() {
        assert_eq!(stored_extent([1920, 1080], [1920, 1088]), [1920, 1088]);
        assert_eq!(stored_extent([1440, 1080], [1440, 1088]), [1440, 1088]);
        assert_eq!(stored_extent([1920, 1080], [1920, 1080]), [1920, 1080]);
        assert_eq!(stored_extent([1280, 720], [1920, 1080]), [1280, 720]);
        assert_eq!(stored_extent([1920, 1081], [1920, 1080]), [1920, 1081]);
        assert_eq!(stored_extent([1921, 1080], [1920, 1088]), [1921, 1088]);
    }
    fn stats(diff_mean: f32, diff_max: f32, consistent: f32) -> PairStats {
        PairStats {
            global: [0.0; 2],
            consistent,
            camera: 0.0,
            diff_mean,
            diff_max,
        }
    }
    #[test]
    fn peak_finds_the_pan_past_a_still_layer() {
        let mut h = vec![0u32; BINS];
        h[BINS / 2 - 24] = 10; // −3 px
        h[BINS / 2 + 40] = 3; // an outlier at +5 px
        h[BINS / 2] = 8; // a still layer, smaller than the pan
        assert!((peak(&h) + 3.0).abs() < 0.07, "{}", peak(&h));
        assert_eq!(near(&h, -3.0), 10);
    }
    #[test]
    fn verdict_holds_repeated_drawings_and_cuts() {
        assert_eq!(stats(0.2, 3.0, 1.0).verdict(), PairVerdict::Duplicate);
        let mut panning = stats(0.2, 3.0, 1.0);
        panning.global = [0.0, 1.0];
        assert_eq!(panning.verdict(), PairVerdict::Motion);
        assert_eq!(stats(0.2, 9.0, 1.0).verdict(), PairVerdict::Motion);
        assert_eq!(stats(20.0, 60.0, 0.2).verdict(), PairVerdict::Cut);
        assert_eq!(stats(6.0, 40.0, 0.2).verdict(), PairVerdict::Motion); // fast blurred pan
        assert_eq!(stats(3.0, 12.0, 0.9).verdict(), PairVerdict::Motion);
    }
}
