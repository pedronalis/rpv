//! Lightweight pyramidal global camera estimator for `Mode::Steady` and `still-lock`.
//!
//! Runs strictly in-house compute shaders with zero `VK_NV_optical_flow`, zero `shaderInt8`,
//! zero subgroup extensions, and zero `.rpvnn` model weights. Total VRAM stays `<= 12 MiB`
//! even at 4K by capping level 0 at `960x540`.

use crate::{
    DeviceContext, GpuFrame, Lease,
    resource::{Buffer, CommandPool, Timeline},
    vk_error,
};
use ash::vk;
use rpv_core::{Error, PixelFormat, Result, VideoFrame};
use std::sync::Arc;

pub const DUP_MAD_255: f32 = 0.35;
pub const CUT_MAD_255: f32 = 24.0;
const OUT_WORDS: usize = 528;
const OUT_BYTES: u64 = (OUT_WORDS * 4) as u64;
const READBACK_WORDS: usize = 8;
const READBACK_BYTES: u64 = (READBACK_WORDS * 4) as u64;
const LEVELS: usize = 4;
const MAX_L0_W: u32 = 960;
const MAX_L0_H: u32 = 540;

type BufferCopySpan = (vk::Buffer, u64, vk::Buffer, u64);
type CpuCopies = (Vec<BufferCopySpan>, bool, bool);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct PushParams {
    a: [u32; 4],
    b: [u32; 4],
}

/// Result produced for one distinct frame pair `(A, B)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraEstReport {
    pub a_id: u64,
    pub b_id: u64,
    pub a_ns: i64,
    pub b_ns: i64,
    /// Global camera translation `A -> B` in **source** pixels.
    pub global_xy: [f32; 2],
    pub is_cut: bool,
    pub is_dup: bool,
    pub follow: u32,
    pub still: u32,
}

impl CameraEstReport {
    /// Camera-motion agreement ratio among background samples (`0.0..=1.0`).
    pub fn confidence(self) -> f32 {
        let total = self.follow.saturating_add(self.still);
        if total == 0 {
            0.0
        } else {
            self.follow as f32 / total as f32
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PyramidLayout {
    pub scale: u32,
    pub sizes: [[u32; 2]; LEVELS],
    pub offsets: [u32; LEVELS],
    pub total_floats: usize,
}

impl PyramidLayout {
    pub fn for_extent(vis_w: u32, vis_h: u32) -> Self {
        let scale = choose_scale(vis_w, vis_h);
        let mut sizes = [[0u32; 2]; LEVELS];
        let mut offsets = [0u32; LEVELS];
        let mut w = vis_w.div_ceil(scale).max(1);
        let mut h = vis_h.div_ceil(scale).max(1);
        let mut off = 0u32;
        for i in 0..LEVELS {
            sizes[i] = [w, h];
            offsets[i] = off;
            off += w * h;
            w = w.div_ceil(2).max(1);
            h = h.div_ceil(2).max(1);
        }
        Self {
            scale,
            sizes,
            offsets,
            total_floats: off as usize,
        }
    }

    pub fn bytes(&self) -> u64 {
        (self.total_floats * std::mem::size_of::<f32>()) as u64
    }
}

pub fn choose_scale(vis_w: u32, vis_h: u32) -> u32 {
    if vis_w > 1920 || vis_h > 1080 {
        4
    } else if vis_w > MAX_L0_W || vis_h > MAX_L0_H {
        2
    } else {
        1
    }
}

/// Parabolic subpixel peak offset in `[-0.5, 0.5]`.
pub fn parabolic_fit(l: f32, c: f32, r: f32) -> f32 {
    (0.5 * (l - r) / (l - 2.0 * c + r).max(1e-6)).clamp(-0.5, 0.5)
}

/// 2-to-1 background settle decision matching `est_settle_finish`.
pub fn settle_rejects(follow: u32, still: u32) -> bool {
    still > 2u32.saturating_mul(follow)
}

/// Classifies mean absolute luma difference (0..255) into `(is_dup, is_cut)`.
pub fn classify_mad(mad_255: f32) -> (bool, bool) {
    (mad_255 < DUP_MAD_255, mad_255 > CUT_MAD_255)
}

/// Computes `global_xy` and flags from the 8-word readback emitted by `camera_est.wgsl`.
pub fn decode_readback(
    words: &[u32; READBACK_WORDS],
    scale: u32,
    a_id: u64,
    b_id: u64,
    a_ns: i64,
    b_ns: i64,
) -> CameraEstReport {
    let diff_sum_q = words[2];
    let diff_count = words[3];
    let mad_255 = if diff_count > 0 {
        ((diff_sum_q as f64) / 4096.0 / (diff_count as f64) * 255.0) as f32
    } else {
        0.0
    };
    let (is_dup, is_cut) = classify_mad(mad_255);
    let dx = f32::from_bits(words[0]) * scale as f32;
    let dy = f32::from_bits(words[1]) * scale as f32;
    let global_xy = if is_dup || is_cut || !dx.is_finite() || !dy.is_finite() {
        [0.0, 0.0]
    } else {
        [dx, dy]
    };
    CameraEstReport {
        a_id,
        b_id,
        a_ns,
        b_ns,
        global_xy,
        is_cut,
        is_dup,
        follow: words[4],
        still: words[5],
    }
}

/// Box-downsamples a CPU `VideoFrame` luma plane into normalized `[0.0, 1.0]` `f32` at level 0,
/// respecting visible dimensions and plane stride.
pub fn downsample_cpu_luma(frame: &VideoFrame, out: &mut Vec<f32>) -> Result<PyramidLayout> {
    let layout = PyramidLayout::for_extent(frame.width, frame.height);
    let [dst_w, dst_h] = layout.sizes[0];
    let plane = frame
        .planes
        .first()
        .ok_or_else(|| Error::Invalid("missing luma plane".into()))?;
    let is_10bit = matches!(frame.format, PixelFormat::Yuv420p10 | PixelFormat::P010);
    let is_p010 = matches!(frame.format, PixelFormat::P010);
    let sample_bytes = if is_10bit { 2usize } else { 1usize };
    let vis_w = frame.width as usize;
    let vis_h = frame.height as usize;
    let scale = layout.scale as usize;
    let inv = 1.0 / ((scale * scale) as f32);
    out.clear();
    out.resize((dst_w * dst_h) as usize, 0.0);
    for dy in 0..dst_h as usize {
        for dx in 0..dst_w as usize {
            let mut sum = 0.0f32;
            for j in 0..scale {
                let sy = (dy * scale + j).min(vis_h.saturating_sub(1));
                let row = sy * plane.stride;
                for i in 0..scale {
                    let sx = (dx * scale + i).min(vis_w.saturating_sub(1));
                    let off = row + sx * sample_bytes;
                    let v = if !is_10bit {
                        plane.data.get(off).copied().unwrap_or(0) as f32 / 255.0
                    } else {
                        let lo = plane.data.get(off).copied().unwrap_or(0);
                        let hi = plane.data.get(off + 1).copied().unwrap_or(0);
                        let raw = u16::from_le_bytes([lo, hi]);
                        if is_p010 {
                            (raw >> 6) as f32 / 1023.0
                        } else {
                            (raw & 0x03ff) as f32 / 1023.0
                        }
                    };
                    sum += v;
                }
            }
            out[dy * dst_w as usize + dx] = sum * inv;
        }
    }
    Ok(layout)
}

unsafe fn compile_entry(
    ctx: &DeviceContext,
    layout: vk::PipelineLayout,
    bytes: &[u8],
    entry: &std::ffi::CStr,
) -> Result<vk::Pipeline> {
    let words = rpv_image_vk::decompress_spv(bytes)
        .map_err(|e| Error::Invalid(format!("camera_est shader decompress: {e}")))?;
    unsafe {
        rpv_image_vk::production::compile_compute_pipelines_cached_cancellable(
            ctx,
            &[rpv_image_vk::production::ComputePipelineSpec {
                layout,
                words: &words,
                entry,
                flags: vk::PipelineCreateFlags::empty(),
                required_subgroup_size: None,
            }],
            false,
            None,
        )
    }
    .map(|v| v[0])
    .map_err(|e| match e {
        rpv_image_vk::Error::Vulkan(r) => vk_error(r),
        other => Error::Invalid(format!("camera_est shader compile: {other}")),
    })
}

struct Pipelines {
    extract: vk::Pipeline,
    down: vk::Pipeline,
    pair_stats: vk::Pipeline,
    global: vk::Pipeline,
    pick: vk::Pipeline,
    settle: vk::Pipeline,
    settle_finish: vk::Pipeline,
}

struct InFlight {
    value: u64,
    a_id: u64,
    b_id: u64,
    a_ns: i64,
    b_ns: i64,
    scale: u32,
    _kept_a: Option<Lease>,
    _kept_b: Option<Lease>,
}

/// Async, non-blocking lightweight global camera estimator.
pub struct CameraEst {
    ctx: Arc<DeviceContext>,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipelines: Pipelines,
    desc_pool: vk::DescriptorPool,
    // [0]: sa=buf0, sb=buf1; [1]: sa=buf1, sb=buf0; [2]: extract B with src_y bound when both fresh.
    sets: [vk::DescriptorSet; 3],
    commands: CommandPool,
    cmd: vk::CommandBuffer,
    timeline: Arc<Timeline>,
    next_value: u64,
    pyramids: [Buffer; 2],
    slot_id: [Option<u64>; 2],
    layout_key: Option<(u32, u32)>,
    out_buf: Buffer,
    readback_buf: Buffer,
    cpu_staging: Option<Buffer>,
    cpu_luma_scratch: Vec<f32>,
    dummy_img: vk::Image,
    dummy_mem: vk::DeviceMemory,
    dummy_view: vk::ImageView,
    dummy_initialized: bool,
    in_flight: Option<InFlight>,
    last_report: Option<CameraEstReport>,
    uncertain: bool,
    #[cfg(test)]
    test_qpool: Option<vk::QueryPool>,
}

// SAFETY: Vulkan handles are exclusively owned by `CameraEst` and synchronized via `timeline`
// and `ctx.lock_queue`.
unsafe impl Send for CameraEst {}

impl CameraEst {
    pub fn new(ctx: &Arc<DeviceContext>) -> Result<Self> {
        let max_layout = PyramidLayout::for_extent(MAX_L0_W * 4, MAX_L0_H * 4);
        let pyr_bytes = max_layout.bytes();
        let pyramids = [
            Buffer::device_local(
                ctx,
                pyr_bytes,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            )?,
            Buffer::device_local(
                ctx,
                pyr_bytes,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            )?,
        ];
        let out_buf = Buffer::device_local(
            ctx,
            OUT_BYTES,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::TRANSFER_DST,
        )?;
        let readback_buf = Buffer::new(
            ctx,
            READBACK_BYTES,
            vk::BufferUsageFlags::TRANSFER_DST,
            None,
        )?;
        let commands = CommandPool::new(ctx, ctx.compute_family)?;
        let cmd = commands.allocate(1)?[0];
        let timeline = Timeline::new(ctx)?;

        let (dummy_img, dummy_mem, dummy_view) = create_dummy_luma(ctx)?;

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
        ];
        let pc_range = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .offset(0)
            .size(std::mem::size_of::<PushParams>() as u32)];
        let (set_layout, pipeline_layout, desc_pool, sets) = unsafe {
            let set_layout = ctx
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(vk_error)?;
            let pipeline_layout = ctx
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[set_layout])
                        .push_constant_ranges(&pc_range),
                    None,
                )
                .map_err(vk_error)?;
            let pool_sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 3,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 9,
                },
            ];
            let desc_pool = ctx
                .device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(3)
                        .pool_sizes(&pool_sizes),
                    None,
                )
                .map_err(vk_error)?;
            let alloc = ctx
                .device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(desc_pool)
                        .set_layouts(&[set_layout; 3]),
                )
                .map_err(vk_error)?;
            (
                set_layout,
                pipeline_layout,
                desc_pool,
                [alloc[0], alloc[1], alloc[2]],
            )
        };

        let pipelines = Pipelines {
            extract: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-extract_luma.spv.z")),
                    c"extract_luma",
                )?
            },
            down: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-est_down.spv.z")),
                    c"est_down",
                )?
            },
            pair_stats: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-pair_stats.spv.z")),
                    c"pair_stats",
                )?
            },
            global: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-est_global.spv.z")),
                    c"est_global",
                )?
            },
            pick: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-est_pick.spv.z")),
                    c"est_pick",
                )?
            },
            settle: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(env!("OUT_DIR"), "/camera_est-est_settle.spv.z")),
                    c"est_settle",
                )?
            },
            settle_finish: unsafe {
                compile_entry(
                    ctx,
                    pipeline_layout,
                    include_bytes!(concat!(
                        env!("OUT_DIR"),
                        "/camera_est-est_settle_finish.spv.z"
                    )),
                    c"est_settle_finish",
                )?
            },
        };

        let s = Self {
            ctx: ctx.clone(),
            set_layout,
            pipeline_layout,
            pipelines,
            desc_pool,
            sets,
            commands,
            cmd,
            timeline,
            next_value: 1,
            pyramids,
            slot_id: [None, None],
            layout_key: None,
            out_buf,
            readback_buf,
            cpu_staging: None,
            cpu_luma_scratch: Vec::new(),
            dummy_img,
            dummy_mem,
            dummy_view,
            dummy_initialized: false,
            in_flight: None,
            last_report: None,
            uncertain: false,
            #[cfg(test)]
            test_qpool: if ctx.queue_timestamp_valid_bits(ctx.compute_family) > 0 {
                unsafe {
                    ctx.device
                        .create_query_pool(
                            &vk::QueryPoolCreateInfo::default()
                                .query_type(vk::QueryType::TIMESTAMP)
                                .query_count(2),
                            None,
                        )
                        .ok()
                }
            } else {
                None
            },
        };
        s.write_set(s.sets[0], dummy_view, 0, 1);
        s.write_set(s.sets[1], dummy_view, 1, 0);
        s.write_set(s.sets[2], dummy_view, 0, 1);
        Ok(s)
    }

    /// Total GPU device memory allocated by this estimator in bytes.
    pub fn vram_bytes(&self) -> u64 {
        let staging = self.cpu_staging.as_ref().map_or(0, |b| b.size);
        self.pyramids[0].size
            + self.pyramids[1].size
            + self.out_buf.size
            + self.readback_buf.size
            + staging
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn last_report(&self) -> Option<CameraEstReport> {
        self.last_report
    }

    pub fn reset(&mut self) {
        self.slot_id = [None, None];
        self.layout_key = None;
        self.last_report = None;
    }

    /// Non-blocking poll for completed estimate.
    pub fn poll(&mut self) -> Result<Option<CameraEstReport>> {
        if self.uncertain {
            return Ok(None);
        }
        let Some(ref inf) = self.in_flight else {
            return Ok(None);
        };
        let reached = unsafe {
            self.ctx
                .device
                .get_semaphore_counter_value(self.timeline.handle)
        }
        .map_err(vk_error)?;
        if reached < inf.value {
            return Ok(None);
        }
        let inf = self.in_flight.take().unwrap();
        let bytes = self.readback_buf.read()?;
        let mut words = [0u32; READBACK_WORDS];
        for (i, w) in words.iter_mut().enumerate() {
            let off = i * 4;
            *w = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        }
        let report = decode_readback(&words, inf.scale, inf.a_id, inf.b_id, inf.a_ns, inf.b_ns);
        self.last_report = Some(report);
        Ok(Some(report))
    }

    /// Blocking wait for the current in-flight estimate (for tests and shutdown).
    pub fn wait_current(&mut self) -> Result<Option<CameraEstReport>> {
        if let Some(ref inf) = self.in_flight {
            let val = inf.value;
            self.timeline
                .wait(val)
                .inspect_err(|_| self.uncertain = true)?;
        }
        self.poll()
    }

    fn write_set(&self, set: vk::DescriptorSet, view: vk::ImageView, a_slot: usize, b_slot: usize) {
        let img = [vk::DescriptorImageInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::GENERAL)];
        let sa = [vk::DescriptorBufferInfo::default()
            .buffer(self.pyramids[a_slot].handle)
            .offset(0)
            .range(vk::WHOLE_SIZE)];
        let sb = [vk::DescriptorBufferInfo::default()
            .buffer(self.pyramids[b_slot].handle)
            .offset(0)
            .range(vk::WHOLE_SIZE)];
        let out = [vk::DescriptorBufferInfo::default()
            .buffer(self.out_buf.handle)
            .offset(0)
            .range(vk::WHOLE_SIZE)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&img),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&sa),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&sb),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&out),
        ];
        unsafe { self.ctx.device.update_descriptor_sets(&writes, &[]) };
    }

    fn pick_slots(&mut self, a_id: u64, b_id: u64, vis: (u32, u32)) -> (usize, usize, bool, bool) {
        if self.layout_key != Some(vis) {
            self.slot_id = [None, None];
            self.layout_key = Some(vis);
        }
        if self.slot_id[0] == Some(a_id) {
            return (0, 1, false, self.slot_id[1] != Some(b_id));
        }
        if self.slot_id[1] == Some(a_id) {
            return (1, 0, false, self.slot_id[0] != Some(b_id));
        }
        if self.slot_id[0] == Some(b_id) {
            return (1, 0, true, false);
        }
        if self.slot_id[1] == Some(b_id) {
            return (0, 1, true, false);
        }
        (0, 1, true, true)
    }

    /// Submits a GPU frame pair `(A, B)` asynchronously. Returns `Ok(false)` if busy.
    pub fn submit_gpu_pair(
        &mut self,
        a: &GpuFrame,
        a_ns: i64,
        b: &GpuFrame,
        b_ns: i64,
    ) -> Result<bool> {
        if self.uncertain {
            return Ok(false);
        }
        let _ = self.poll()?;
        if self.in_flight.is_some() {
            return Ok(false);
        }
        let vis_w = a.width.min(b.width);
        let vis_h = a.height.min(b.height);
        if vis_w < 16 || vis_h < 16 {
            return Ok(false);
        }
        let layout = PyramidLayout::for_extent(vis_w, vis_h);
        let (a_slot, b_slot, need_a, need_b) =
            self.pick_slots(a.identity(), b.identity(), (vis_w, vis_h));
        let main_set = self.sets[a_slot];
        self.write_set(
            main_set,
            if need_a { a.luma } else { self.dummy_view },
            a_slot,
            b_slot,
        );
        let extract_b_set = self.sets[2];
        if need_b {
            self.write_set(extract_b_set, b.luma, a_slot, b_slot);
        }

        let waits = [
            vk::SemaphoreSubmitInfo::default()
                .semaphore(a.ready.0)
                .value(a.ready.1)
                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
            vk::SemaphoreSubmitInfo::default()
                .semaphore(b.ready.0)
                .value(b.ready.1)
                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
        ];
        let wait_slice: &[vk::SemaphoreSubmitInfo<'_>] = if a.ready.0 == b.ready.0 {
            if a.ready.1 >= b.ready.1 {
                &waits[..1]
            } else {
                &waits[1..2]
            }
        } else {
            &waits[..]
        };

        self.record_and_submit(
            &layout,
            (vis_w, vis_h),
            (a.crop, b.crop),
            main_set,
            need_a,
            need_b.then_some(extract_b_set),
            None,
            wait_slice,
            a.identity(),
            b.identity(),
            a_ns,
            b_ns,
            (a_slot, b_slot),
            Some(a.lease.clone()),
            Some(b.lease.clone()),
        )?;
        Ok(true)
    }

    /// Submits a CPU `VideoFrame` pair `(A, B)` asynchronously. Returns `Ok(false)` if busy.
    pub fn submit_cpu_pair(
        &mut self,
        a: &VideoFrame,
        a_id: u64,
        a_ns: i64,
        b: &VideoFrame,
        b_id: u64,
        b_ns: i64,
    ) -> Result<bool> {
        if self.uncertain {
            return Ok(false);
        }
        let _ = self.poll()?;
        if self.in_flight.is_some() {
            return Ok(false);
        }
        let vis_w = a.width.min(b.width);
        let vis_h = a.height.min(b.height);
        if vis_w < 16 || vis_h < 16 {
            return Ok(false);
        }
        let layout = PyramidLayout::for_extent(vis_w, vis_h);
        let l0_bytes = (layout.sizes[0][0] * layout.sizes[0][1]) as usize * 4;
        let max_staging = (MAX_L0_W * MAX_L0_H) as usize * 4;
        if self.cpu_staging.is_none() {
            self.cpu_staging = Some(Buffer::new(
                &self.ctx,
                (max_staging * 2) as u64,
                vk::BufferUsageFlags::TRANSFER_SRC,
                None,
            )?);
        }
        let (a_slot, b_slot, need_a, need_b) = self.pick_slots(a_id, b_id, (vis_w, vis_h));
        let mut copies = Vec::with_capacity(2);
        let staging_handle = self.cpu_staging.as_ref().unwrap().handle;
        if need_a {
            let _ = downsample_cpu_luma(a, &mut self.cpu_luma_scratch)?;
            let bytes = f32_slice_as_bytes(&self.cpu_luma_scratch[..l0_bytes / 4]);
            let dst = self
                .cpu_staging
                .as_mut()
                .unwrap()
                .as_mut_slice()
                .ok_or_else(|| Error::Invalid("camera_est staging not mapped".into()))?;
            dst[..l0_bytes].copy_from_slice(bytes);
            copies.push((
                staging_handle,
                0u64,
                self.pyramids[a_slot].handle,
                l0_bytes as u64,
            ));
        }
        if need_b {
            let _ = downsample_cpu_luma(b, &mut self.cpu_luma_scratch)?;
            let bytes = f32_slice_as_bytes(&self.cpu_luma_scratch[..l0_bytes / 4]);
            let dst = self
                .cpu_staging
                .as_mut()
                .unwrap()
                .as_mut_slice()
                .ok_or_else(|| Error::Invalid("camera_est staging not mapped".into()))?;
            dst[max_staging..max_staging + l0_bytes].copy_from_slice(bytes);
            copies.push((
                staging_handle,
                max_staging as u64,
                self.pyramids[b_slot].handle,
                l0_bytes as u64,
            ));
        }
        let main_set = self.sets[a_slot];
        self.write_set(main_set, self.dummy_view, a_slot, b_slot);
        self.record_and_submit(
            &layout,
            (vis_w, vis_h),
            ([0, 0], [0, 0]),
            main_set,
            false,
            None,
            Some((copies, need_a, need_b)),
            &[],
            a_id,
            b_id,
            a_ns,
            b_ns,
            (a_slot, b_slot),
            None,
            None,
        )?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_and_submit(
        &mut self,
        layout: &PyramidLayout,
        vis: (u32, u32),
        crops: ([u32; 2], [u32; 2]),
        main_set: vk::DescriptorSet,
        need_extract_a: bool,
        extract_b_set: Option<vk::DescriptorSet>,
        cpu_copies: Option<CpuCopies>,
        waits: &[vk::SemaphoreSubmitInfo<'_>],
        a_id: u64,
        b_id: u64,
        a_ns: i64,
        b_ns: i64,
        slots: (usize, usize),
        kept_a: Option<Lease>,
        kept_b: Option<Lease>,
    ) -> Result<()> {
        let dev = &self.ctx.device;
        let cmd = self.cmd;
        let (need_a, need_b) = if let Some((_, ca, cb)) = cpu_copies.as_ref() {
            (*ca, *cb)
        } else {
            (need_extract_a, extract_b_set.is_some())
        };
        let mask = (u32::from(need_a)) | (u32::from(need_b) << 1);
        let [w0, h0] = layout.sizes[0];

        unsafe {
            dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error)?;
            dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(vk_error)?;
            #[cfg(test)]
            if let Some(qp) = self.test_qpool {
                dev.cmd_reset_query_pool(cmd, qp, 0, 2);
                dev.cmd_write_timestamp2(cmd, vk::PipelineStageFlags2::TOP_OF_PIPE, qp, 0);
            }

            dev.cmd_fill_buffer(cmd, self.out_buf.handle, 0, OUT_BYTES, 0);
            if !self.dummy_initialized {
                let dummy_barrier = vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .src_access_mask(vk::AccessFlags2::empty())
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(self.dummy_img)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    );
                dev.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&[dummy_barrier]),
                );
                self.dummy_initialized = true;
            }
            if let Some((copies, _, _)) = &cpu_copies {
                for &(src, src_off, dst, size) in copies {
                    dev.cmd_copy_buffer(
                        cmd,
                        src,
                        dst,
                        &[vk::BufferCopy::default()
                            .src_offset(src_off)
                            .dst_offset(0)
                            .size(size)],
                    );
                }
            }
            let init_barrier = vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE);
            dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&[init_barrier]),
            );

            let compute_barrier = |cmd| {
                let b = vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(
                        vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE,
                    );
                dev.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&[b]),
                );
            };

            let push = |cmd, p: &PushParams| {
                let bytes = std::slice::from_raw_parts(
                    (p as *const PushParams).cast::<u8>(),
                    std::mem::size_of::<PushParams>(),
                );
                dev.cmd_push_constants(
                    cmd,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    bytes,
                );
            };

            // 1. Extract level 0 from GPU luma planes (if not cached or CPU-uploaded).
            if need_extract_a || extract_b_set.is_some() {
                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.extract);
                if need_extract_a {
                    dev.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.pipeline_layout,
                        0,
                        &[main_set],
                        &[],
                    );
                    push(
                        cmd,
                        &PushParams {
                            a: [vis.0, vis.1, w0, h0],
                            b: [crops.0[0], crops.0[1], layout.scale, 0],
                        },
                    );
                    dev.cmd_dispatch(cmd, w0.div_ceil(8), h0.div_ceil(8), 1);
                }
                if let Some(b_set) = extract_b_set {
                    dev.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.pipeline_layout,
                        0,
                        &[b_set],
                        &[],
                    );
                    push(
                        cmd,
                        &PushParams {
                            a: [vis.0, vis.1, w0, h0],
                            b: [crops.1[0], crops.1[1], layout.scale, 1],
                        },
                    );
                    dev.cmd_dispatch(cmd, w0.div_ceil(8), h0.div_ceil(8), 1);
                }
                compute_barrier(cmd);
            }

            // Bind main pair set for all remaining passes.
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline_layout,
                0,
                &[main_set],
                &[],
            );

            // 2. Downsample pyramid levels 1..3 for whichever frame(s) changed.
            if mask != 0 {
                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.down);
                for lvl in 1..LEVELS {
                    let [sw, sh] = layout.sizes[lvl - 1];
                    let [dw, dh] = layout.sizes[lvl];
                    push(
                        cmd,
                        &PushParams {
                            a: [sw, sh, dw, dh],
                            b: [layout.offsets[lvl - 1], layout.offsets[lvl], mask, 0],
                        },
                    );
                    dev.cmd_dispatch(cmd, dw.div_ceil(8), dh.div_ceil(8), 1);
                    compute_barrier(cmd);
                }
            }

            // 3. Pair statistics (is_dup / is_cut) on level 0.
            dev.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pair_stats,
            );
            let ps_step = if w0 > 480 { 2 } else { 1 };
            push(
                cmd,
                &PushParams {
                    a: [w0, h0, ps_step, 0],
                    b: [0, 0, 0, 0],
                },
            );
            let ps_total = w0.div_ceil(ps_step) * h0.div_ceil(ps_step);
            dev.cmd_dispatch(cmd, ps_total.div_ceil(256).clamp(1, 64), 1, 1);

            // 4. Coarse-to-fine global translation search + parabolic subpixel pick.
            for lvl in (0..LEVELS).rev() {
                let [lw, lh] = layout.sizes[lvl];
                let off = layout.offsets[lvl];
                let coarse = lvl == LEVELS - 1;
                let r: u32 = if coarse { 8 } else { 2 };
                let step: u32 = if lvl <= 1 { 2 } else { 1 };
                let side = 2 * r + 1;
                let num_cands = side * side;
                let cands_per_wg = 32u32;
                let cols = ((lw * 8 / 10) / step).max(1);
                let rows = ((lh * 8 / 10) / step).max(1);
                let flags = if coarse { 2u32 } else { 0u32 };

                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.global);
                push(
                    cmd,
                    &PushParams {
                        a: [lw, lh, step, r],
                        b: [off, lvl as u32, flags, cands_per_wg],
                    },
                );
                dev.cmd_dispatch(
                    cmd,
                    cols.div_ceil(16),
                    rows.div_ceil(16),
                    num_cands.div_ceil(cands_per_wg),
                );
                compute_barrier(cmd);

                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pick);
                push(
                    cmd,
                    &PushParams {
                        a: [lw, lh, step, r],
                        b: [off, lvl as u32, flags, 0],
                    },
                );
                dev.cmd_dispatch(cmd, 1, 1, 1);
                compute_barrier(cmd);
            }

            // 5. Background 2-to-1 settle vote against moving foreground objects.
            let grid_w = w0.div_ceil(12).max(1);
            let grid_h = h0.div_ceil(12).max(1);
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.settle);
            push(
                cmd,
                &PushParams {
                    a: [w0, h0, grid_w, grid_h],
                    b: [0, 0, 0, 0],
                },
            );
            dev.cmd_dispatch(cmd, (grid_w * grid_h).div_ceil(256).clamp(1, 64), 1, 1);
            compute_barrier(cmd);

            dev.cmd_bind_pipeline(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.settle_finish,
            );
            dev.cmd_dispatch(cmd, 1, 1, 1);

            // 6. Copy 32-byte summary to host-visible readback buffer.
            let copy_barrier = vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ);
            dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&[copy_barrier]),
            );
            dev.cmd_copy_buffer(
                cmd,
                self.out_buf.handle,
                self.readback_buf.handle,
                &[vk::BufferCopy::default().size(READBACK_BYTES)],
            );
            let host_barrier = vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(self.readback_buf.handle)
                .size(READBACK_BYTES);
            dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().buffer_memory_barriers(&[host_barrier]),
            );
            #[cfg(test)]
            if let Some(qp) = self.test_qpool {
                dev.cmd_write_timestamp2(cmd, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, qp, 1);
            }
            dev.end_command_buffer(cmd).map_err(vk_error)?;
        }

        let signal_val = self.next_value;
        self.next_value += 1;
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline.handle)
            .value(signal_val)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(waits)
            .command_buffer_infos(&cmds)
            .signal_semaphore_infos(&signals);

        let queue = self.ctx.analysis_queue;
        let lock = self.ctx.lock_queue(queue);
        let res = unsafe {
            self.ctx
                .device
                .queue_submit2(queue, &[submit], vk::Fence::null())
        }
        .map_err(vk_error);
        drop(lock);
        if let Err(e) = res {
            self.uncertain = true;
            return Err(e);
        }
        self.slot_id[slots.0] = Some(a_id);
        self.slot_id[slots.1] = Some(b_id);
        self.in_flight = Some(InFlight {
            value: signal_val,
            a_id,
            b_id,
            a_ns,
            b_ns,
            scale: layout.scale,
            _kept_a: kept_a,
            _kept_b: kept_b,
        });
        Ok(())
    }
    #[cfg(test)]
    fn last_gpu_ms(&self) -> Option<f64> {
        let qp = self.test_qpool?;
        let mut ts = [0u64; 2];
        unsafe {
            self.ctx
                .device
                .get_query_pool_results(qp, 0, &mut ts, vk::QueryResultFlags::TYPE_64)
                .ok()?;
        }
        Some((ts[1].saturating_sub(ts[0]) as f64) * f64::from(self.ctx.timestamp_period()) / 1e6)
    }
    #[cfg(test)]
    fn submit_test_r8_pair(
        &mut self,
        a: &TestR8Image,
        a_id: u64,
        b: &TestR8Image,
        b_id: u64,
        vis: (u32, u32),
        crop: [u32; 2],
    ) -> Result<bool> {
        let _ = self.poll()?;
        if self.in_flight.is_some() {
            return Ok(false);
        }
        let layout = PyramidLayout::for_extent(vis.0, vis.1);
        let (a_slot, b_slot, need_a, need_b) = self.pick_slots(a_id, b_id, vis);
        let main_set = self.sets[a_slot];
        self.write_set(
            main_set,
            if need_a { a.view } else { self.dummy_view },
            a_slot,
            b_slot,
        );
        let extract_b_set = self.sets[2];
        if need_b {
            self.write_set(extract_b_set, b.view, a_slot, b_slot);
        }
        self.record_and_submit(
            &layout,
            vis,
            (crop, crop),
            main_set,
            need_a,
            need_b.then_some(extract_b_set),
            None,
            &[],
            a_id,
            b_id,
            0,
            41_666_667,
            (a_slot, b_slot),
            None,
            None,
        )?;
        Ok(true)
    }
}

#[cfg(test)]
struct TestR8Image {
    ctx: Arc<DeviceContext>,
    image: vk::Image,
    mem: vk::DeviceMemory,
    view: vk::ImageView,
}

#[cfg(test)]
impl Drop for TestR8Image {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_image_view(self.view, None);
            self.ctx.device.destroy_image(self.image, None);
            self.ctx.device.free_memory(self.mem, None);
        }
    }
}

fn f32_slice_as_bytes(s: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
}

fn create_dummy_luma(ctx: &DeviceContext) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView)> {
    let dev = &ctx.device;
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8_UNORM)
        .extent(vk::Extent3D {
            width: 1,
            height: 1,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    let img = unsafe { dev.create_image(&info, None) }.map_err(vk_error)?;
    let req = unsafe { dev.get_image_memory_requirements(img) };
    let mem_type = crate::resource::memory_type(
        ctx,
        req.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )?;
    let mem = unsafe {
        dev.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type),
            None,
        )
    }
    .map_err(vk_error)?;
    unsafe { dev.bind_image_memory(img, mem, 0) }.map_err(vk_error)?;
    let view = unsafe {
        dev.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(img)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R8_UNORM)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                ),
            None,
        )
    }
    .map_err(vk_error)?;
    Ok((img, mem, view))
}

impl Drop for CameraEst {
    fn drop(&mut self) {
        if let Some(inf) = self.in_flight.take()
            && !self.uncertain
        {
            let _ = self.timeline.wait(inf.value);
        }
        unsafe {
            let dev = &self.ctx.device;
            if self.uncertain {
                let _ = dev.device_wait_idle();
            }
            dev.destroy_image_view(self.dummy_view, None);
            dev.destroy_image(self.dummy_img, None);
            dev.free_memory(self.dummy_mem, None);
            dev.destroy_pipeline(self.pipelines.extract, None);
            dev.destroy_pipeline(self.pipelines.down, None);
            dev.destroy_pipeline(self.pipelines.pair_stats, None);
            dev.destroy_pipeline(self.pipelines.global, None);
            dev.destroy_pipeline(self.pipelines.pick, None);
            dev.destroy_pipeline(self.pipelines.settle, None);
            dev.destroy_pipeline(self.pipelines.settle_finish, None);
            dev.destroy_descriptor_pool(self.desc_pool, None);
            dev.destroy_pipeline_layout(self.pipeline_layout, None);
            dev.destroy_descriptor_set_layout(self.set_layout, None);
            #[cfg(test)]
            if let Some(qp) = self.test_qpool {
                dev.destroy_query_pool(qp, None);
            }
        }
        let _ = &self.commands;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{ColorInfo, Plane, VideoFrameParts};

    fn make_luma_frame(
        w: u32,
        h: u32,
        stride_extra: usize,
        shift_x: f32,
        shift_y: f32,
    ) -> VideoFrame {
        let stride = w as usize + stride_extra;
        let mut y = vec![0u8; stride * h as usize];
        for py in 0..h as usize {
            for px in 0..w as usize {
                let x = px as f32 - shift_x;
                let yv = py as f32 - shift_y;
                let v = 128.0
                    + 60.0 * (x * 0.09).sin() * (yv * 0.07).cos()
                    + 40.0 * ((x + yv) * 0.13).sin();
                y[py * stride + px] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
        let cw = w.div_ceil(2) as usize;
        let ch = h.div_ceil(2) as usize;
        VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: w,
            height: h,
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane { stride, data: y },
                Plane {
                    stride: cw,
                    data: vec![128; cw * ch],
                },
                Plane {
                    stride: cw,
                    data: vec![128; cw * ch],
                },
            ],
        })
    }

    #[test]
    fn pyramid_layout_stays_under_12_mib_at_4k() {
        let l4k = PyramidLayout::for_extent(3840, 2160);
        assert_eq!(l4k.scale, 4);
        assert_eq!(l4k.sizes[0], [960, 540]);
        assert!(l4k.bytes() * 2 + OUT_BYTES + READBACK_BYTES + 4 * 1024 * 1024 <= 12 * 1024 * 1024);

        let l1088 = PyramidLayout::for_extent(1920, 1080);
        assert_eq!(l1088.scale, 2);
        assert_eq!(l1088.sizes[0], [960, 540]);

        let l710 = PyramidLayout::for_extent(710, 480);
        assert_eq!(l710.scale, 1);
        assert_eq!(l710.sizes[0], [710, 480]);
        assert_eq!(l710.sizes[1], [355, 240]);
        assert_eq!(l710.sizes[2], [178, 120]);
        assert_eq!(l710.sizes[3], [89, 60]);
    }

    #[test]
    fn parabolic_fit_and_settle_vote_match_expected_signs() {
        assert!((parabolic_fit(0.2, 0.1, 0.4) + 0.25).abs() < 1e-4);
        assert!((parabolic_fit(0.4, 0.1, 0.2) - 0.25).abs() < 1e-4);
        assert_eq!(parabolic_fit(0.3, 0.3, 0.3), 0.0);
        assert!(settle_rejects(10, 21));
        assert!(!settle_rejects(10, 20));
        assert_eq!(classify_mad(0.1), (true, false));
        assert_eq!(classify_mad(2.0), (false, false));
        assert_eq!(classify_mad(45.0), (false, true));
    }

    #[test]
    fn downsample_cpu_luma_respects_visible_width_and_stride() {
        let mut f = make_luma_frame(710, 480, 18, 0.0, 0.0);
        // Poison padding bytes past visible width so any read leak would corrupt output.
        for py in 0..480usize {
            let row = py * f.planes[0].stride;
            for px in 710..f.planes[0].stride {
                f.planes[0].data[row + px] = 255;
            }
        }
        let mut out = Vec::new();
        let layout = downsample_cpu_luma(&f, &mut out).unwrap();
        assert_eq!(layout.sizes[0], [710, 480]);
        assert_eq!(out.len(), 710 * 480);
        let expected_last = f.planes[0].data[709] as f32 / 255.0;
        assert!((out[709] - expected_last).abs() < 1e-5);
    }

    #[test]
    fn decode_readback_handles_normal_dup_and_cut() {
        let words = [
            (-1.5f32).to_bits(),
            (1.0f32).to_bits(),
            (4096 * 40) / 20, // ~12.75/255 MAD: well inside normal (0.35..24.0)
            40,
            24,
            6,
            0,
            0,
        ];
        let r = decode_readback(&words, 2, 1, 2, 0, 41_666_667);
        assert!(!r.is_dup && !r.is_cut);
        assert_eq!(r.global_xy, [-3.0, 2.0]);
        assert_eq!((r.follow, r.still), (24, 6));
        assert!((r.confidence() - 0.8).abs() < 1e-6);

        let dup = [1.0f32.to_bits(), 0, 0, 100, 0, 0, 0, 0];
        let rd = decode_readback(&dup, 2, 1, 2, 0, 1);
        assert!(rd.is_dup && rd.global_xy == [0.0, 0.0]);

        let cut = [3.0f32.to_bits(), 0, 4096 * 30, 100, 0, 0, 0, 0];
        let rc = decode_readback(&cut, 2, 1, 2, 0, 1);
        assert!(rc.is_cut && rc.global_xy == [0.0, 0.0]);
    }

    #[test]
    #[ignore = "requires Vulkan compute device (run via scripts/phase7-offscreen-guard.py)"]
    fn gpu_camera_est_accuracy_timing_and_vram() {
        let ctx = Arc::new(DeviceContext::headless_compute().expect("headless compute"));
        let mut est = CameraEst::new(&ctx).expect("CameraEst::new");
        let max_vram = 12 * 1024 * 1024u64;
        assert!(
            est.vram_bytes() <= max_vram,
            "VRAM {} exceeds 12 MiB",
            est.vram_bytes()
        );

        // 1. Shift (-3, +2) on 1920x1080 (visible crop simulation inside stride-padded frame).
        let a = make_luma_frame(1920, 1080, 0, 0.0, 0.0);
        let b = make_luma_frame(1920, 1080, 0, -3.0, 2.0);
        assert!(est.submit_cpu_pair(&a, 1, 0, &b, 2, 41_666_667).unwrap());
        let r = est.wait_current().unwrap().expect("report");
        assert!(!r.is_cut && !r.is_dup);
        assert!(
            (r.global_xy[0] - (-3.0)).abs() <= 0.25 && (r.global_xy[1] - 2.0).abs() <= 0.25,
            "expected (-3, +2) ±0.25, got {:?}",
            r.global_xy
        );

        // 2. Identical frame -> is_dup = true.
        assert!(est.submit_cpu_pair(&a, 1, 0, &a, 3, 83_333_333).unwrap());
        let r_dup = est.wait_current().unwrap().expect("dup report");
        assert!(r_dup.is_dup, "expected dup, got {r_dup:?}");

        // 3. Hard cut -> is_cut = true.
        let mut c = make_luma_frame(1920, 1080, 0, 0.0, 0.0);
        for px in &mut c.planes[0].data {
            *px = 255 - *px;
        }
        assert!(est.submit_cpu_pair(&a, 1, 0, &c, 4, 125_000_000).unwrap());
        let r_cut = est.wait_current().unwrap().expect("cut report");
        assert!(r_cut.is_cut, "expected cut, got {r_cut:?}");

        // 4. Moving box on static background -> settles to [0, 0].
        let mut box_a = make_luma_frame(960, 540, 0, 0.0, 0.0);
        let mut box_b = make_luma_frame(960, 540, 0, 0.0, 0.0);
        for y in 200..300usize {
            for x in 300..420usize {
                box_a.planes[0].data[y * 960 + x] = 240;
                box_b.planes[0].data[y * 960 + x + 8] = 240;
            }
        }
        assert!(
            est.submit_cpu_pair(&box_a, 10, 0, &box_b, 11, 41_666_667)
                .unwrap()
        );
        let r_box = est.wait_current().unwrap().expect("box report");
        assert!(
            r_box.global_xy[0].abs() <= 0.25 && r_box.global_xy[1].abs() <= 0.25,
            "moving box pulled camera: {:?}",
            r_box.global_xy
        );

        // 5. Odd width 710x480 with shift (+2, -1).
        let o_a = make_luma_frame(710, 480, 18, 0.0, 0.0);
        let o_b = make_luma_frame(710, 480, 18, 2.0, -1.0);
        assert!(
            est.submit_cpu_pair(&o_a, 20, 0, &o_b, 21, 41_666_667)
                .unwrap()
        );
        let r_odd = est.wait_current().unwrap().expect("odd report");
        assert!(
            (r_odd.global_xy[0] - 2.0).abs() <= 0.25 && (r_odd.global_xy[1] + 1.0).abs() <= 0.25,
            "expected (+2, -1) ±0.25 on 710x480, got {:?}",
            r_odd.global_xy
        );

        // 6. GPU extract_luma path: 1920x1088 coded image with visible 1920x1080 (bottom 8 rows poisoned to 255).
        let gpu_a = upload_r8_test_image(&ctx, 1920, 1088, 1920, 1080, 0.0, 0.0);
        let gpu_b = upload_r8_test_image(&ctx, 1920, 1088, 1920, 1080, -3.0, 2.0);
        assert!(
            est.submit_test_r8_pair(&gpu_a, 1, &gpu_b, 2, (1920, 1080), [0, 0])
                .unwrap()
        );
        let r_gpu = est.wait_current().unwrap().expect("gpu report");
        assert!(
            !r_gpu.is_cut && !r_gpu.is_dup,
            "unexpected gpu flags: {r_gpu:?}"
        );
        assert!(
            (r_gpu.global_xy[0] - (-3.0)).abs() <= 0.25 && (r_gpu.global_xy[1] - 2.0).abs() <= 0.25,
            "gpu extract_luma expected (-3, +2) ±0.25, got {:?}",
            r_gpu.global_xy
        );

        // 7. Warm pure-GPU timing budget (< 0.5 ms/pair after warm-up, alternating A/B IDs so no CPU downsample).
        let mut wall_us = Vec::with_capacity(20);
        let mut gpu_ms_samples = Vec::with_capacity(20);
        for i in 0..25u64 {
            let (fa, fb) = if i % 2 == 0 {
                (&gpu_a, &gpu_b)
            } else {
                (&gpu_b, &gpu_a)
            };
            let t0 = std::time::Instant::now();
            assert!(
                est.submit_test_r8_pair(fa, 100 + i * 2, fb, 101 + i * 2, (1920, 1080), [0, 0])
                    .unwrap()
            );
            let _ = est.wait_current().unwrap();
            if i >= 5 {
                wall_us.push(t0.elapsed().as_micros());
                if let Some(gm) = est.last_gpu_ms() {
                    gpu_ms_samples.push(gm);
                }
            }
        }
        wall_us.sort_unstable();
        gpu_ms_samples.sort_by(|a, b| a.total_cmp(b));
        let wall_median_ms = wall_us[wall_us.len() / 2] as f64 / 1000.0;
        let gpu_median_ms = gpu_ms_samples[gpu_ms_samples.len() / 2];
        eprintln!(
            "camera_est warm pure-GPU: gpu_median={gpu_median_ms:.3} ms, wall_median={wall_median_ms:.3} ms, validation={}, vram={} B",
            ctx.validation_enabled(),
            est.vram_bytes()
        );
        assert!(
            gpu_median_ms < 0.5,
            "warm GPU timestamp median {gpu_median_ms:.3} ms exceeds 0.5 ms budget"
        );
        if !ctx.validation_enabled() {
            assert!(
                wall_median_ms < 0.5,
                "warm wall-clock median {wall_median_ms:.3} ms exceeds 0.5 ms budget"
            );
        }
        // 8. Cold post-idle pure-GPU timing (2 s sleep to allow GPU clock drop).
        std::thread::sleep(std::time::Duration::from_secs(2));
        let t_cold = std::time::Instant::now();
        assert!(
            est.submit_test_r8_pair(&gpu_a, 900, &gpu_b, 901, (1920, 1080), [0, 0])
                .unwrap()
        );
        let _ = est.wait_current().unwrap();
        let wall_cold_ms = t_cold.elapsed().as_micros() as f64 / 1000.0;
        let gpu_cold_ms = est.last_gpu_ms().expect("gpu timestamp query pool");
        eprintln!(
            "camera_est cold (after 2s idle): gpu_cold={gpu_cold_ms:.3} ms, wall_cold={wall_cold_ms:.3} ms"
        );
        assert!(
            gpu_cold_ms < 5.0,
            "cold post-idle GPU pair {gpu_cold_ms:.3} ms exceeds 5.0 ms sanity bound"
        );
        assert!(est.vram_bytes() <= max_vram);
        drop((gpu_a, gpu_b));
    }

    fn upload_r8_test_image(
        ctx: &Arc<DeviceContext>,
        coded_w: u32,
        coded_h: u32,
        vis_w: u32,
        vis_h: u32,
        shift_x: f32,
        shift_y: f32,
    ) -> TestR8Image {
        let mut data = vec![255u8; (coded_w * coded_h) as usize];
        for py in 0..vis_h as usize {
            for px in 0..vis_w as usize {
                let x = px as f32 - shift_x;
                let yv = py as f32 - shift_y;
                let v = 128.0
                    + 60.0 * (x * 0.09).sin() * (yv * 0.07).cos()
                    + 40.0 * ((x + yv) * 0.13).sin();
                data[py * coded_w as usize + px] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
        let dev = &ctx.device;
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8_UNORM)
            .extent(vk::Extent3D {
                width: coded_w,
                height: coded_h,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = unsafe { dev.create_image(&info, None) }.expect("test image");
        let req = unsafe { dev.get_image_memory_requirements(image) };
        let mem_type = crate::resource::memory_type(
            ctx,
            req.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .expect("mem type");
        let mem = unsafe {
            dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mem_type),
                None,
            )
        }
        .expect("alloc mem");
        unsafe { dev.bind_image_memory(image, mem, 0) }.expect("bind");
        let view = unsafe {
            dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R8_UNORM)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
        }
        .expect("view");
        let staging = Buffer::new(
            ctx,
            data.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            None,
        )
        .expect("staging");
        staging.write(&data).expect("write staging");
        let timeline = Timeline::new(ctx).expect("timeline");
        let pool = CommandPool::new(ctx, ctx.compute_family).expect("pool");
        let cmd = pool.allocate(1).expect("cmd")[0];
        unsafe {
            dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            let to_dst = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                );
            dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&[to_dst]),
            );
            dev.cmd_copy_buffer_to_image(
                cmd,
                staging.handle,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: coded_w,
                        height: coded_h,
                        depth: 1,
                    })],
            );
            let to_general = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                );
            dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&[to_general]),
            );
            dev.end_command_buffer(cmd).unwrap();
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let sigs = [vk::SemaphoreSubmitInfo::default()
                .semaphore(timeline.handle)
                .value(1)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let lock = ctx.lock_queue(ctx.compute_queue);
            dev.queue_submit2(
                ctx.compute_queue,
                &[vk::SubmitInfo2::default()
                    .command_buffer_infos(&cmds)
                    .signal_semaphore_infos(&sigs)],
                vk::Fence::null(),
            )
            .unwrap();
            drop(lock);
        }
        timeline.wait(1).unwrap();
        TestR8Image {
            ctx: ctx.clone(),
            image,
            mem,
            view,
        }
    }
}
