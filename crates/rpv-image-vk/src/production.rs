//! Persistent textures recorded into the caller's command buffer. No submit/wait/readback.
use crate::{
    Error, Result,
    graph::{Packing, Plan},
};
use ash::vk::{self, TaggedStructure as _};
use std::sync::Arc;
// Append after the 256-word PQ table; the existing parameter ABI stays intact.
const COMPRESSION_WORD: usize = 832;
/// Eight floor words of the grain guard, in a gap of the legacy parameter block that no stage uses.
const GUARD_FLOOR: usize = 296;
const ANIME_SOURCE_DETAIL: usize = 304;
const ANIME_COMPRESSION: usize = 305;
/// Camera-lock sampling shift of the scaler (two floats, scaler input pixels), in the same gap.
const LOCK_SHIFT: usize = 306;
/// Linear-light `Mode::Steady` temporal oversample parameters: `[weight_b, vx_px, vy_px, flags]`.
const STEADY_MIX: usize = 292;
/// The shift the separable scaler's tables were drawn for (host only, never read by a stage).
const LOCK_TABLES: usize = 308;
/// Per-16x16-block QP map descriptor in the legacy gap: `[base_word, cols, rows]`.
/// `base_word == 0` falls back transparently to scalar `params[833]` / `params[832]`.
const BLOCK_QP_META: usize = 310;
const GRAIN_PARAMS: usize = 840;
const GRAIN_SCRATCH: usize = GRAIN_PARAMS + 180;
fn grain_scratch_words(extent: [u32; 2]) -> usize {
    10200 + extent[0].div_ceil(32) as usize * extent[1].div_ceil(32) as usize
}
fn block_qp_offset(extent: [u32; 2]) -> usize {
    GRAIN_SCRATCH + grain_scratch_words(extent)
}
fn block_qp_words(extent: [u32; 2]) -> usize {
    // 2 bytes per 16x16 block (step_q2: u8, strength_u8: u8), packed 2 blocks per u32 word.
    (extent[0].div_ceil(16) as usize * extent[1].div_ceil(16) as usize).div_ceil(2)
}
pub(crate) fn parameter_count(extent: [u32; 2]) -> usize {
    block_qp_offset(extent) + block_qp_words(extent)
}
fn host_buffer_types(memory: &vk::PhysicalDeviceMemoryProperties, bits: u32) -> Vec<u32> {
    let mut types = (0..memory.memory_type_count)
        .filter(|&i| {
            bits & (1 << i) != 0
                && memory.memory_types[i as usize].property_flags.contains(
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
        })
        .collect::<Vec<_>>();
    types.sort_by_key(|&i| {
        !memory.memory_types[i as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    });
    types
}
fn allocate_host_buffer<T>(
    types: &[u32],
    mut allocate: impl FnMut(u32) -> Result<T>,
) -> Result<(T, u32)> {
    let mut last = None;
    for &ty in types {
        match allocate(ty) {
            Ok(memory) => return Ok((memory, ty)),
            Err(Error::Vulkan(error))
                if matches!(
                    error,
                    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                        | vk::Result::ERROR_OUT_OF_HOST_MEMORY
                        | vk::Result::ERROR_MEMORY_MAP_FAILED
                ) =>
            {
                last = Some(Error::Vulkan(error))
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or(Error::Invalid("production host memory")))
}
unsafe fn allocate_mappable(device: &ash::Device, size: u64, ty: u32) -> Result<vk::DeviceMemory> {
    unsafe {
        let memory = device.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(size)
                .memory_type_index(ty),
            None,
        )?;
        match device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) {
            Ok(_) => {
                device.unmap_memory(memory);
                Ok(memory)
            }
            Err(error) => {
                device.free_memory(memory, None);
                Err(error.into())
            }
        }
    }
}
/// Owns the device for at least as long as every resource returned by this module.
/// # Safety
/// Implementations must retain the instance/device and return their actual properties.
pub unsafe trait DeviceOwner: Send + Sync {
    fn device(&self) -> &ash::Device;
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties;
    fn format(&self, format: vk::Format) -> vk::FormatProperties;
    fn limits(&self) -> vk::PhysicalDeviceLimits;
    fn fma32_enabled(&self) -> bool {
        false
    }
    fn storage16_enabled(&self) -> bool {
        false
    }
    /// The device was created with `shaderInt8` and `shaderIntegerDotProduct` (the int8 neural path needs both).
    fn int8_dot_enabled(&self) -> bool {
        false
    }
    /// The device supports INT8 16x16x32 subgroup cooperative matrix compute with Vulkan memory model.
    fn coop_matrix_int8_16x16x32(&self) -> bool {
        false
    }
    /// Cooperative matrix K-tile size in elements (32 for NVIDIA 16x16x32, 16 for RDNA3/4 16x16x16, 0 if unsupported).
    fn coop_matrix_k_tile(&self) -> u32 {
        if self.coop_matrix_int8_16x16x32() {
            32
        } else {
            0
        }
    }
    /// Whether pipelines using 16x16x32 cooperative matrix must request required_subgroup_size = 32.
    fn coop_matrix_needs_subgroup_size_control(&self) -> bool {
        false
    }
    /// Whether `VK_KHR_cooperative_matrix` `16x16x16` `FLOAT16 x FLOAT16 -> FLOAT32` is enabled.
    fn coop_matrix_fp16(&self) -> bool {
        false
    }
    /// Estimated available device-local VRAM in bytes, or None if unavailable.
    fn available_vram_bytes(&self) -> Option<u64> {
        None
    }
    fn check(&self) -> Result<()>;
    /// The lock every queue submission of this device takes, when other threads submit to the
    /// same queue. Work that runs off the presenting thread (the network's self-test and its
    /// cost measurement) holds it only around each `queue_submit`, never while waiting.
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        None
    }
    /// Optional shared `VkPipelineCache` guarded by an `RwLock`. Pipeline creation takes an
    /// exclusive write lock so the driver never sees concurrent reads/writes on one cache handle.
    fn pipeline_cache(&self) -> Option<&std::sync::RwLock<vk::PipelineCache>> {
        None
    }
    /// Whether the shared `VkPipelineCache` has already been seeded (from disk or an initial
    /// cold parallel merge). Cold multi-job compiles use per-thread temporary caches and merge.
    fn pipeline_cache_seeded(&self) -> bool {
        false
    }
    /// Records that the shared `VkPipelineCache` is now populated.
    fn mark_pipeline_cache_seeded(&self) {}
    /// Whether Vulkan 1.3 `pipelineCreationCacheControl` (`FAIL_ON_PIPELINE_COMPILE_REQUIRED`)
    /// is enabled on this logical device.
    fn pipeline_creation_cache_control(&self) -> bool {
        false
    }
    /// Optional `(queue, queue_family)` for one-shot staging-to-`DEVICE_LOCAL` uploads during
    /// initialization (weights/constants). Submissions take `submit_lock()` when present.
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        None
    }
}
unsafe impl DeviceOwner for crate::Context {
    fn device(&self) -> &ash::Device {
        self.dev()
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.instance
                .get_physical_device_format_properties(self.physical, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe { self.instance.get_physical_device_properties(self.physical) }.limits
    }
    fn fma32_enabled(&self) -> bool {
        self.fma32_enabled
    }
    fn storage16_enabled(&self) -> bool {
        unsafe { self.instance.get_physical_device_features(self.physical) }
            .shader_storage_image_extended_formats
            != 0
    }
    fn pipeline_creation_cache_control(&self) -> bool {
        self.pipeline_creation_cache_control
    }
    fn check(&self) -> Result<()> {
        self.check()
    }
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        Some(&self.queue_lock)
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        Some((
            unsafe { self.dev().get_device_queue(self.family, 0) },
            self.family,
        ))
    }
}
struct Image {
    handle: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    extent: [u32; 2],
    format: vk::Format,
    memory_type: u32,
}
struct Buffer {
    owns_memory: bool,
    handle: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    memory_type: u32,
    mapped: *mut u8,
}
/// A network run on the device between the pipeline's own passes. `rpv-nn`'s plan implements
/// it (this crate cannot depend on that one). Both buffers are float32, planar (channel, row,
/// column); a run clobbers the input.
pub trait NeuralNet {
    fn input(&self) -> (vk::Buffer, u64);
    fn output(&self) -> (vk::Buffer, u64);
    /// Two ping-pong output buffers when the network allocates paired outputs (`sliced_adopt` zero-copy swap).
    fn output_pair(&self) -> Option<[(vk::Buffer, u64); 2]> {
        None
    }
    /// Active ping-pong output buffer index written by `record`.
    fn output_slot(&self) -> usize {
        0
    }
    /// Selects which ping-pong output buffer subsequent `record` calls write.
    fn set_output_slot(&mut self, _slot: usize) {}
    /// Whether `record` leaves `input()` unmodified (allowing duplicate-frame comparison directly in `input()`).
    fn preserves_input(&self) -> bool {
        false
    }
    /// Configures GPU conditional indirect dispatch reading `flag_buf[flag_word]`.
    fn enable_dup_gate(&mut self, _flag_buf: vk::Buffer, _flag_word: u32) -> Result<()> {
        Ok(())
    }
    /// Output channels, height, width.
    fn output_size(&self) -> [u32; 3];
    /// Whether `output()` holds tightly packed scalar luma floats (`1` float per pixel, 16-byte padded).
    fn luma_only(&self) -> bool {
        false
    }
    fn steps(&self) -> usize;
    /// Records `steps` of the network into `cb`, with the barriers it needs.
    /// # Safety
    /// As `rpv_nn::Plan::record`.
    unsafe fn record(&mut self, cb: vk::CommandBuffer, steps: std::ops::Range<usize>)
    -> Result<()>;
    /// Records `steps` via GPU conditional indirect dispatch when possible, returning `Ok(true)` if handled
    /// or `Ok(false)` when caller should fall back to `record`.
    /// # Safety
    /// Same as `record`, plus `flag_buf` passed to `enable_dup_gate` remains valid and barriered.
    unsafe fn record_if_nonzero(
        &mut self,
        _cb: vk::CommandBuffer,
        _steps: std::ops::Range<usize>,
    ) -> Result<bool> {
        Ok(false)
    }
}
/// Views are borrowed; the caller retains their decode/upload leases through completion.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SourceViews {
    pub views: [vk::ImageView; 3],
    pub layout: vk::ImageLayout,
}
pub enum Input<'a> {
    /// Reuse the prior upload/views after their previous users completed.
    Retained,
    Cpu(&'a [u8]),
    /// Caller already wrote `len` canonical bytes directly into [`Pipeline::active_upload_slice_mut`].
    CpuMapped(usize),
    Gpu(SourceViews),
}
/// Parameters for linear-light `Mode::Steady` temporal oversample (`modes 28u / 29u`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteadyMix {
    pub weight_b: f32,
    pub v_eff_px: [f32; 2],
    pub pan_align: bool,
}

const GUIDED_CONVERSION: usize = 18;
const DIRECT_ENCODE_2X: usize = 19;
const DEBLOCK_PASS: usize = 20;
const NEURAL_CONVERT_SCALE_H: usize = 21;
const CONVERT_ENCODE: usize = 22;
const GUIDED_CONVERT_ENCODE: usize = 23;
const POLAR_ENCODE: usize = 24;
const SCALE_V_ENCODE: usize = 25;
const TONE_ENCODE: usize = 26;
// Slot 27 is reserved for `feat/restore2x-anime-v4`.
const STEADY_MIX_LINEAR: usize = 28;
const STEADY_MIX_ENCODE: usize = 29;
const PIPELINE_COUNT: usize = 30;
const FRAME_SLOTS: usize = 2;
const PIPELINE_SLOTS: usize = FRAME_SLOTS + 1;
const NN_HOLD1_MODES: [usize; 4] = [14, 16, DIRECT_ENCODE_2X, NEURAL_CONVERT_SCALE_H];
fn neural_hold1_index(mode: usize) -> Option<usize> {
    match mode {
        14 => Some(0),
        16 => Some(1),
        DIRECT_ENCODE_2X => Some(2),
        NEURAL_CONVERT_SCALE_H => Some(3),
        _ => None,
    }
}
/// Modes whose shaders sample bindings 1..=3 (`source.views`); all other modes read only
/// immutable internal images/buffers and never need per-frame descriptor updates.
/// Mode 16 (`neural_output`) reads source luma/chroma for anime detail preservation and chroma;
/// mode 17 (`guard`) reads source luma to restore texture below the grain floor;
/// mode 20 (`deblock`) reads source luma/chroma for block-boundary deblocking;
/// mode 21 (`neural_convert_scale_h`) reads grain/chroma for 2x neural conversion + H scale;
/// mode 22 (`convert_encode`) reads source planes directly for fused 1:1 SDR encode.
const SOURCE_MODES: [usize; 15] = [
    0,
    8,
    9,
    10,
    11,
    12,
    13,
    14,
    15,
    16,
    17,
    DIRECT_ENCODE_2X,
    DEBLOCK_PASS,
    NEURAL_CONVERT_SCALE_H,
    CONVERT_ENCODE,
];

fn linear_fp16_for(settings: &crate::graph::Settings) -> bool {
    if !settings.linear_fp16 {
        return false;
    }
    let seen = if settings.edge {
        settings.source.visible.map(|n| n * 2)
    } else {
        settings.source.visible
    };
    let dst = settings.output;
    let horizontal = seen[0] != dst[0];
    let vertical = seen[1] != dst[1];
    let polar = settings.filter == rpv_image::Filter::PolarCubic;
    let polar_scale = polar && (horizontal || vertical) && dst[0] >= seen[0] && dst[1] >= seen[1];
    let fuse_2x_h = settings.neural && settings.edge && !polar_scale && horizontal;
    let separable_2d = !polar_scale && horizontal && vertical;
    !separable_2d || fuse_2x_h
}

fn pipeline_targets_linear(settings: &crate::graph::Settings, index: usize) -> bool {
    let seen = if settings.edge {
        settings.source.visible.map(|n| n * 2)
    } else {
        settings.source.visible
    };
    let dst = settings.output;
    let horizontal = seen[0] != dst[0];
    let vertical = seen[1] != dst[1];
    let polar = settings.filter == rpv_image::Filter::PolarCubic;
    let polar_scale = polar && (horizontal || vertical) && dst[0] >= seen[0] && dst[1] >= seen[1];
    let fuse_2x_h = settings.neural && settings.edge && !polar_scale && horizontal;
    let linear_index = if fuse_2x_h {
        usize::from(vertical)
    } else if polar_scale || vertical || horizontal {
        usize::from(polar_scale || !vertical)
    } else {
        0
    };
    let mode = if index == GUIDED_CONVERSION { 0 } else { index };
    let out_index = match mode {
        0 | 8..=17 | DEBLOCK_PASS | NEURAL_CONVERT_SCALE_H => 0,
        1 => usize::from(polar_scale || horizontal || vertical),
        2 => usize::from(!horizontal || fuse_2x_h),
        3 | 5 | 6 | 7 | STEADY_MIX_LINEAR => linear_index,
        _ => usize::MAX,
    };
    out_index == linear_index
}

/// Which compute pipelines in `0..PIPELINE_COUNT` can be dispatched for `settings`.
/// Pass 5 (linear overlay) is compiled lazily in `Pipeline::set_overlay`.
pub(crate) fn required_passes(settings: &crate::graph::Settings) -> [bool; PIPELINE_COUNT] {
    let seen = if settings.edge {
        settings.source.visible.map(|n| n * 2)
    } else {
        settings.source.visible
    };
    let dst = settings.output;
    let horizontal = seen[0] != dst[0];
    let vertical = seen[1] != dst[1];
    let polar = settings.filter == rpv_image::Filter::PolarCubic;
    let polar_scale = polar && (horizontal || vertical) && dst[0] >= seen[0] && dst[1] >= seen[1];
    let fuse_2x_h = settings.edge && settings.neural && !polar_scale && horizontal;
    let tone_clamp = crate::graph::tone_is_clamp(settings);
    let has_restore = crate::graph::restore_bytes(settings) != 0;
    let dering = has_restore && settings.dering;
    // Pass 10 runs dering when neither denoise nor guard follows it; pass 12 runs when either
    // can follow. When `guard` is enabled, `guard_floor` can turn on mid-file, so keep both.
    let dering_plain = dering && !(settings.denoise && !settings.guard && !settings.neural);
    let dering_handoff = dering && (settings.denoise || settings.guard);
    let direct = crate::graph::direct_encode_kind(settings);
    let can_direct_2x = direct == Some(crate::graph::DirectEncodeKind::Neural2x);

    let fuses_peak = crate::graph::fuses_peak_histogram(settings);

    [
        !settings.edge,                                          // 0: plain conversion
        (polar_scale || horizontal) && !fuse_2x_h,               // 1: horizontal or polar scale
        !polar_scale && vertical,                                // 2: vertical scale
        !tone_clamp,                                             // 3: tone map
        true,                                                    // 4: final encode
        false,                                                   // 5: lazy in set_overlay
        settings.measure_peak && !fuses_peak,                    // 6: peak histogram
        settings.measure_peak,                                   // 7: peak reduce
        has_restore && settings.deband.enabled,                  // 8: deband
        has_restore && settings.clean,                           // 9: compression cleanup
        dering_plain,                                            // 10: dering (terminal)
        has_restore && settings.denoise,                         // 11: light denoise
        dering_handoff,                                          // 12: dering (handoff)
        settings.edge && !settings.neural,                       // 13: edge-directed 2x luma
        settings.edge && !fuse_2x_h,                             // 14: 2x conversion
        settings.neural,                                         // 15: neural input prepare
        settings.neural && !settings.edge,                       // 16: neural 1x integrate
        has_restore && settings.guard,                           // 17: grain guard
        !settings.edge && settings.guides_chroma(),              // 18: guided chroma conversion
        can_direct_2x,                                           // 19: fused 2x direct encode
        has_restore && settings.deblock && !settings.neural,     // 20: deblock
        fuse_2x_h,                                               // 21: fused 2x convert + H scale
        direct == Some(crate::graph::DirectEncodeKind::Convert), // 22: fused 1:1 convert encode
        direct == Some(crate::graph::DirectEncodeKind::Convert) && settings.guides_chroma(), // 23: fused 1:1 guided convert encode
        direct == Some(crate::graph::DirectEncodeKind::Polar), // 24: fused polar direct encode
        direct == Some(crate::graph::DirectEncodeKind::ScaleV), // 25: fused vertical scale encode
        direct == Some(crate::graph::DirectEncodeKind::Tone),  // 26: fused tone encode
        false,                                                 // 27: reserved (v4 grain guard)
        false,                                                 // 28: lazy steady mix linear
        false,                                                 // 29: lazy steady mix encode
    ]
}

/// Compiled compute pipelines and layouts. Preparing them allocates no frame buffers.
pub struct PreparedShaders {
    owner: Arc<dyn DeviceOwner>,
    settings: crate::graph::Settings,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    /// By mode, then guided conversion (`GUIDED_CONVERSION`) and 2x direct encode (`DIRECT_ENCODE_2X`).
    pipelines: [vk::Pipeline; PIPELINE_COUNT],
    overlay: std::sync::Mutex<vk::Pipeline>,
    steady_mix: std::sync::Mutex<[vk::Pipeline; 2]>,
}
impl PreparedShaders {
    fn empty(owner: Arc<dyn DeviceOwner>, settings: &crate::graph::Settings) -> Self {
        Self {
            owner,
            settings: settings.clone(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pipelines: [vk::Pipeline::null(); PIPELINE_COUNT],
            overlay: std::sync::Mutex::new(vk::Pipeline::null()),
            steady_mix: std::sync::Mutex::new([vk::Pipeline::null(); 2]),
        }
    }
    pub fn settings(&self) -> &crate::graph::Settings {
        &self.settings
    }
    pub fn new(owner: Arc<dyn DeviceOwner>, settings: &crate::graph::Settings) -> Result<Self> {
        Self::new_cancellable(owner, settings, None)
    }
    pub fn new_cancellable(
        owner: Arc<dyn DeviceOwner>,
        settings: &crate::graph::Settings,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Self> {
        if stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(Error::Cancelled);
        }
        owner.check()?;
        let mut shaders = Self::empty(owner, settings);
        shaders.compile_cancellable(stop)?;
        Ok(shaders)
    }
    fn compile_cancellable(&mut self, stop: Option<&std::sync::atomic::AtomicBool>) -> Result<()> {
        let d = self.owner.device();
        let bindings: Vec<_> = (0..13)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_count(1)
                    .descriptor_type(match i {
                        0 | 6..=12 => vk::DescriptorType::STORAGE_BUFFER,
                        5 => vk::DescriptorType::STORAGE_IMAGE,
                        _ => vk::DescriptorType::SAMPLED_IMAGE,
                    })
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        unsafe {
            self.descriptor_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            self.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[self.descriptor_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(24)]),
                None,
            )?;
            macro_rules! shader {
                ($name:expr) => {
                    if self.owner.fma32_enabled() {
                        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, "-fma.spv.z"))
                            .as_slice()
                    } else {
                        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv.z")).as_slice()
                    }
                };
            }
            macro_rules! shader_plain {
                ($name:expr) => {
                    include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv.z")).as_slice()
                };
            }
            // SMPTE 240M (code 7) decodes exactly as BT.709 (code 1), as the CPU reference.
            let transfer = match self.settings.color.transfer {
                7 => 1,
                code => code,
            };
            macro_rules! convert {
                ($kind:literal; $($t:literal),*) => {
                    match transfer {
                        $($t => shader!(concat!("production-convert-", $kind, "-", $t)),)*
                        _ => return Err(Error::Invalid("unsupported transfer")),
                    }
                };
            }
            let req = required_passes(&self.settings);
            let conversion = if req[0] {
                Some(convert!("plain"; 1, 4, 5, 6, 8, 13, 14, 15, 16, 18))
            } else {
                None
            };
            let guided = if req[GUIDED_CONVERSION] {
                Some(convert!("guided"; 1, 4, 5, 6, 8, 13, 14, 15, 16, 18))
            } else {
                None
            };
            macro_rules! convert_encode {
                ($kind:literal; $($t:literal),*) => {
                    match transfer {
                        $($t => shader!(concat!("production-convert-encode-", $kind, "-", $t)),)*
                        _ => return Err(Error::Invalid("unsupported transfer")),
                    }
                };
            }
            let convert_encode = if req[CONVERT_ENCODE] {
                Some(convert_encode!("plain"; 1, 4, 5, 6, 8, 13, 14, 15, 16, 18))
            } else {
                None
            };
            let guided_convert_encode = if req[GUIDED_CONVERT_ENCODE] {
                Some(convert_encode!("guided"; 1, 4, 5, 6, 8, 13, 14, 15, 16, 18))
            } else {
                None
            };
            let polar_encode = req[POLAR_ENCODE].then(|| shader!("production-pass-1-polar-encode"));
            let scale_v_encode = req[SCALE_V_ENCODE].then(|| shader!("production-pass-2-encode"));
            let tone_encode = req[TONE_ENCODE].then(|| shader!("production-pass-3-encode"));
            let encode = if self.settings.target.bit_depth <= 8 {
                shader!("production-encode-8")
            } else {
                shader!("production-encode-16")
            };
            macro_rules! convert_2x {
                ($($t:literal),*) => {
                    match transfer {
                        $($t => if self.settings.neural {
                            shader!(concat!("production-neural-convert-", $t))
                        } else {
                            shader!(concat!("production-edge-convert-", $t))
                        },)*
                        _ => return Err(Error::Invalid("unsupported transfer")),
                    }
                };
            }
            let edge_convert = if req[14] {
                Some(convert_2x!(1, 4, 5, 6, 8, 13, 14, 15))
            } else {
                None
            };
            let direct_encode_2x = req[DIRECT_ENCODE_2X].then(|| {
                if self.settings.target.bit_depth <= 8 {
                    match transfer {
                        1 => shader!("production-neural-convert-encode-8-1"),
                        4 => shader!("production-neural-convert-encode-8-4"),
                        5 => shader!("production-neural-convert-encode-8-5"),
                        6 => shader!("production-neural-convert-encode-8-6"),
                        8 => shader!("production-neural-convert-encode-8-8"),
                        13 => shader!("production-neural-convert-encode-8-13"),
                        14 => shader!("production-neural-convert-encode-8-14"),
                        15 => shader!("production-neural-convert-encode-8-15"),
                        _ => shader!("production-neural-convert-encode-8-1"),
                    }
                } else {
                    match transfer {
                        1 => shader!("production-neural-convert-encode-16-1"),
                        4 => shader!("production-neural-convert-encode-16-4"),
                        5 => shader!("production-neural-convert-encode-16-5"),
                        6 => shader!("production-neural-convert-encode-16-6"),
                        8 => shader!("production-neural-convert-encode-16-8"),
                        13 => shader!("production-neural-convert-encode-16-13"),
                        14 => shader!("production-neural-convert-encode-16-14"),
                        15 => shader!("production-neural-convert-encode-16-15"),
                        _ => shader!("production-neural-convert-encode-16-1"),
                    }
                }
            });
            let seen = if self.settings.edge {
                self.settings.source.visible.map(|n| n * 2)
            } else {
                self.settings.source.visible
            };
            let dst = self.settings.output;
            let horizontal = seen[0] != dst[0];
            let vertical = seen[1] != dst[1];
            let polar_scale = self.settings.filter == rpv_image::Filter::PolarCubic
                && (horizontal || vertical)
                && dst[0] >= seen[0]
                && dst[1] >= seen[1];
            let neural_scale_h = req[NEURAL_CONVERT_SCALE_H].then(|| match transfer {
                1 => shader!("production-neural-convert-scale-h-1"),
                4 => shader!("production-neural-convert-scale-h-4"),
                5 => shader!("production-neural-convert-scale-h-5"),
                6 => shader!("production-neural-convert-scale-h-6"),
                8 => shader!("production-neural-convert-scale-h-8"),
                13 => shader!("production-neural-convert-scale-h-13"),
                14 => shader!("production-neural-convert-scale-h-14"),
                15 => shader!("production-neural-convert-scale-h-15"),
                _ => shader!("production-neural-convert-scale-h-1"),
            });
            let edge_luma = req[13].then(|| shader_plain!("production-pass-13"));
            let neural_pre = req[15].then(|| shader!("production-pass-15"));
            let neural_post = req[16].then(|| shader!("production-pass-16"));
            let guard = req[17].then(|| shader_plain!("production-pass-17"));
            let deblock = req[DEBLOCK_PASS].then(|| shader_plain!("production-pass-20"));
            let passes = [
                req[1].then(|| {
                    if polar_scale {
                        shader!("production-pass-1-polar")
                    } else {
                        shader!("production-pass-1")
                    }
                }),
                req[2].then(|| shader!("production-pass-2")),
                req[3].then(|| shader!("production-pass-3")),
                Some(encode),
                None, // pass-5 compiled lazily on demand in `Pipeline::set_overlay`
                req[6].then(|| shader_plain!("production-pass-6")),
                req[7].then(|| shader!("production-pass-7")),
                req[8].then(|| shader_plain!("production-pass-8")),
                req[9].then(|| shader_plain!("production-pass-9")),
                req[10].then(|| shader_plain!("production-pass-10")),
                req[11].then(|| shader_plain!("production-pass-11")),
                req[12].then(|| shader_plain!("production-pass-12")),
            ];
            let jobs: Vec<(usize, &[u8])> = std::iter::once(conversion)
                .chain(passes)
                .chain([
                    edge_luma,
                    edge_convert,
                    neural_pre,
                    neural_post,
                    guard,
                    guided,
                    direct_encode_2x,
                    deblock,
                    neural_scale_h,
                    convert_encode,
                    guided_convert_encode,
                    polar_encode,
                    scale_v_encode,
                    tone_encode,
                ])
                .enumerate()
                .filter_map(|(index, bytes)| Some((index, bytes?)))
                .collect();
            let settings = &self.settings;
            let layout = self.layout;
            if stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(Error::Cancelled);
            }
            let prepared = prepare_quality_pipeline_jobs(settings, &jobs)?;
            let specs: Vec<ComputePipelineSpec<'_>> = prepared
                .iter()
                .map(|(_, words)| ComputePipelineSpec {
                    layout,
                    words,
                    entry: c"main",
                    flags: vk::PipelineCreateFlags::empty(),
                    required_subgroup_size: None,
                })
                .collect();
            let built =
                compile_compute_pipelines_cached_cancellable(&*self.owner, &specs, false, stop)?;
            for ((index, _), pipeline) in prepared.into_iter().zip(built) {
                self.pipelines[index] = pipeline;
            }
        }
        Ok(())
    }
    fn pipeline_for(&self, index: usize) -> vk::Pipeline {
        if index == 5 {
            let p = *self.overlay.lock().unwrap_or_else(|e| e.into_inner());
            if p != vk::Pipeline::null() {
                return p;
            }
        }
        if index == STEADY_MIX_LINEAR || index == STEADY_MIX_ENCODE {
            let p = self.steady_mix.lock().unwrap_or_else(|e| e.into_inner())
                [index - STEADY_MIX_LINEAR];
            if p != vk::Pipeline::null() {
                return p;
            }
        }
        self.pipelines[index]
    }
    fn ensure_steady_mix(&self) -> Result<()> {
        let mut guard = self.steady_mix.lock().unwrap_or_else(|e| e.into_inner());
        if guard[0] != vk::Pipeline::null() && guard[1] != vk::Pipeline::null() {
            return Ok(());
        }
        let lin_bytes = include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-28.spv.z"));
        let mut lin_words = crate::decompress_spv(lin_bytes.as_slice())?;
        if linear_fp16_for(&self.settings)
            && pipeline_targets_linear(&self.settings, STEADY_MIX_LINEAR)
        {
            crate::patch_storage_format_rgba16f(&mut lin_words);
        }
        let enc_bytes = if self.settings.target.bit_depth <= 8 {
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-encode-steady-8.spv.z"
            ))
            .as_slice()
        } else {
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-encode-steady-16.spv.z"
            ))
            .as_slice()
        };
        let enc_words = crate::decompress_spv(enc_bytes)?;
        let built = unsafe {
            compile_compute_pipelines_cached_cancellable(
                &*self.owner,
                &[
                    ComputePipelineSpec {
                        layout: self.layout,
                        words: &lin_words,
                        entry: c"main",
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    },
                    ComputePipelineSpec {
                        layout: self.layout,
                        words: &enc_words,
                        entry: c"main",
                        flags: vk::PipelineCreateFlags::empty(),
                        required_subgroup_size: None,
                    },
                ],
                false,
                None,
            )?
        };
        *guard = [built[0], built[1]];
        Ok(())
    }
    fn ensure_overlay(&self) -> Result<()> {
        self.ensure_overlay_cancellable(None)
    }
    fn ensure_overlay_cancellable(
        &self,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<()> {
        let mut guard = self.overlay.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != vk::Pipeline::null() || self.pipelines[5] != vk::Pipeline::null() {
            return Ok(());
        }
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-5.spv.z")).as_slice();
        let mut words = crate::decompress_spv(bytes)?;
        if linear_fp16_for(&self.settings) && pipeline_targets_linear(&self.settings, 5) {
            crate::patch_storage_format_rgba16f(&mut words);
        }
        let pipe = unsafe {
            compile_compute_pipelines_cached_cancellable(
                &*self.owner,
                &[ComputePipelineSpec {
                    layout: self.layout,
                    words: &words,
                    entry: c"main",
                    flags: vk::PipelineCreateFlags::empty(),
                    required_subgroup_size: None,
                }],
                false,
                stop,
            )?[0]
        };
        *guard = pipe;
        Ok(())
    }
}
impl Drop for PreparedShaders {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            let overlay = *self.overlay.get_mut().unwrap_or_else(|e| e.into_inner());
            if overlay != vk::Pipeline::null() {
                d.destroy_pipeline(overlay, None);
            }
            let steady_mix = *self.steady_mix.get_mut().unwrap_or_else(|e| e.into_inner());
            for p in steady_mix {
                if p != vk::Pipeline::null() {
                    d.destroy_pipeline(p, None);
                }
            }
            for p in self.pipelines {
                d.destroy_pipeline(p, None);
            }
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.descriptor_layout, None);
        }
    }
}

/// Geometry is immutable after validation.
/// ```compile_fail
/// fn mutate(p: &mut rpv_image_vk::production::Pipeline) {
///     p.plan.settings.output = [8192, 8192];
/// }
/// ```
pub struct Pipeline {
    owner: Arc<dyn DeviceOwner>,
    plan: Plan,
    images: Vec<Image>,
    buffers: Vec<Buffer>,
    shaders: Arc<PreparedShaders>,
    pool: vk::DescriptorPool,
    sets: [Vec<vk::DescriptorSet>; PIPELINE_SLOTS],
    sliced_set: vk::DescriptorSet,
    encode_sets: [vk::DescriptorSet; PIPELINE_SLOTS],
    encode_views: [vk::ImageView; PIPELINE_SLOTS],
    encode_ab_views: [vk::ImageView; PIPELINE_SLOTS],
    mix_linear_sets: [vk::DescriptorSet; PIPELINE_SLOTS],
    mix_linear_views: [(vk::ImageView, vk::ImageView); PIPELINE_SLOTS],
    nn_hold1_sets: [[vk::DescriptorSet; 4]; PIPELINE_SLOTS],
    slot: usize,
    params_buffers: [usize; PIPELINE_SLOTS],
    upload_buffers: [usize; PIPELINE_SLOTS],
    /// `(slot, byte_len)` of the most recent `Input::Cpu` upload so `Input::Retained` on the
    /// alternate frame-in-flight slot copies the current picture instead of reading stale/zero bytes.
    cpu_upload_slot: Option<(usize, usize)>,
    retained_cpu: Vec<u8>,
    slot_initialized: [bool; PIPELINE_SLOTS],
    slot_sources: [Option<SourceViews>; PIPELINE_SLOTS],
    slot_params_shadow: [Vec<u32>; PIPELINE_SLOTS],
    params: Vec<u32>,
    dither_id: u64,
    nn_in_matches_held: bool,
    source: Option<SourceViews>,
    allocated: u64,
    budget: u64,
    upload_capacity: u64,
    compression: rpv_image::restore::level::State,
    /// The current input has a codec qualified for gentler high-magnification SD cleanup.
    gentle_cleanup_codec: bool,
    /// Per frame: the file has a measured grain model (narrower contour cleanup limits).
    dering_grain: bool,
    /// Per frame: the file's flat-area floor is not all zeros (the guard has work to do).
    guard_floor: bool,
    /// Per frame: at least one 16x16 block in the SW-decoder QP map has nonzero cleanup strength.
    block_qp_active: bool,
    /// The network of the neural stage and the source frame whose output it holds.
    neural: Option<Box<dyn NeuralNet>>,
    neural_valid: Option<u64>,
    neural_pending: Option<u64>,
    /// Time-sliced network state (see `enable_slicing`).
    sliced: Option<Sliced>,
    /// The compression words as the quantizer gave them, before the network's override.
    compression_words: [u32; 3],
    /// Scratch buffers reused across `record_shift` calls so lock-shift updates never allocate.
    shift_table: Vec<u32>,
    shift_low: Vec<u32>,
}
/// The network runs in slices over several refreshes for the frame after the one on screen.
struct Sliced {
    /// Buffer indices: the finished output of the frame on screen (`usize::MAX` in ping-pong mode),
    /// the next frame's upload, and its dedicated parameter block (first slice runs independently
    /// of `buffers[0]`).
    hold: usize,
    upload: usize,
    params: usize,
    /// The pending pipeline's first prepass must transition its work image.
    needs_work_image_layout: bool,
    hold_id: Option<u64>,
    /// The frame on screen is drawn without the network (1x only: the classic stages run).
    bypass: bool,
    /// Two `rpv-nn` outputs swapped on `sliced_adopt` with zero copy.
    ping_pong: bool,
    /// Index (`0` or `1`) of the output buffer currently held for screen presentation.
    hold_slot: usize,
    /// First slice armed GPU exact-dup check (`histogram[256u]`).
    dup_check_pending: bool,
    /// First slice confirmed the input was 100% bit-identical to the held frame.
    dup_reused: bool,
}
impl Pipeline {
    pub fn new(owner: Arc<dyn DeviceOwner>, plan: Plan, upload_capacity: u64) -> Result<Self> {
        let budget = plan.budget();
        Self::new_bounded(owner, plan, upload_capacity, budget)
    }
    pub(crate) fn new_bounded(
        owner: Arc<dyn DeviceOwner>,
        plan: Plan,
        upload_capacity: u64,
        budget: u64,
    ) -> Result<Self> {
        Self::build(owner, plan, upload_capacity, budget, None)
    }
    pub fn with_prepared_shaders(
        owner: Arc<dyn DeviceOwner>,
        plan: Plan,
        upload_capacity: u64,
        shaders: Option<Arc<PreparedShaders>>,
    ) -> Result<Self> {
        let budget = plan.budget();
        Self::build(owner, plan, upload_capacity, budget, shaders)
    }
    pub fn prepared_shaders(&self) -> Arc<PreparedShaders> {
        self.shaders.clone()
    }
    fn build(
        owner: Arc<dyn DeviceOwner>,
        plan: Plan,
        upload_capacity: u64,
        budget: u64,
        shaders: Option<Arc<PreparedShaders>>,
    ) -> Result<Self> {
        if budget == 0 || budget > plan.budget() {
            return Err(Error::Invalid("production external allocation budget"));
        }
        owner.check()?;
        if plan.settings.target.bit_depth > 8 && !owner.storage16_enabled() {
            return Err(Error::Invalid(
                "16-bit storage image feature was not enabled",
            ));
        }
        if upload_capacity > budget || plan.nominal_bytes > budget {
            return Err(Error::Invalid("production allocation budget"));
        }
        let parameter_count = parameter_count(plan.settings.source.extent);
        let shaders = shaders
            .filter(|compiled| {
                compiled.settings == *plan.settings()
                    && compiled.owner.device().handle() == owner.device().handle()
                    && compiled.owner.fma32_enabled() == owner.fma32_enabled()
            })
            .unwrap_or_else(|| Arc::new(PreparedShaders::empty(owner.clone(), plan.settings())));
        let mut out = Self {
            owner,
            plan,
            images: vec![],
            buffers: vec![],
            shaders,
            pool: vk::DescriptorPool::null(),
            sets: std::array::from_fn(|_| vec![]),
            sliced_set: vk::DescriptorSet::null(),
            encode_sets: [vk::DescriptorSet::null(); PIPELINE_SLOTS],
            encode_views: [vk::ImageView::null(); PIPELINE_SLOTS],
            encode_ab_views: [vk::ImageView::null(); PIPELINE_SLOTS],
            mix_linear_sets: [vk::DescriptorSet::null(); PIPELINE_SLOTS],
            mix_linear_views: [(vk::ImageView::null(), vk::ImageView::null()); PIPELINE_SLOTS],
            nn_hold1_sets: [[vk::DescriptorSet::null(); 4]; PIPELINE_SLOTS],
            slot: 0,
            params_buffers: [0; PIPELINE_SLOTS],
            upload_buffers: [2; PIPELINE_SLOTS],
            cpu_upload_slot: None,
            retained_cpu: Vec::new(),
            slot_initialized: [false; PIPELINE_SLOTS],
            slot_sources: [None; PIPELINE_SLOTS],
            slot_params_shadow: std::array::from_fn(|_| Vec::new()),
            params: vec![0; parameter_count],
            dither_id: 0,
            nn_in_matches_held: false,
            source: None,
            allocated: 0,
            budget,
            upload_capacity,
            compression: Default::default(),
            gentle_cleanup_codec: false,
            dering_grain: false,
            guard_floor: false,
            block_qp_active: false,
            neural: None,
            neural_valid: None,
            neural_pending: None,
            sliced: None,
            compression_words: [0; 3],
            shift_table: Vec::new(),
            shift_low: Vec::new(),
        };
        let alias_scratch = out.plan.restored_bytes() != 0;
        let linear_fp16 = out.plan.linear_fp16();
        let linear_index = out.plan.linear_index;
        for (i, extent) in out.plan.float_extents.clone().into_iter().enumerate() {
            let format = if i == linear_index && linear_fp16 {
                vk::Format::R16G16B16A16_SFLOAT
            } else {
                vk::Format::R32G32B32A32_SFLOAT
            };
            out.image(extent, format, alias_scratch && i == 1)?;
        }
        out.image(
            out.plan.settings.canvas,
            if out.plan.settings.target.bit_depth <= 8 {
                vk::Format::R8G8B8A8_UNORM
            } else {
                vk::Format::R16G16B16A16_UNORM
            },
            false,
        )?;
        let s = out.plan.settings.source;
        let dst = out.plan.settings.output;
        out.params[..16].copy_from_slice(&[
            s.extent[0],
            s.extent[1],
            s.crop[0],
            s.crop[1],
            out.plan.scaler_source[0],
            out.plan.scaler_source[1],
            dst[0],
            dst[1],
            u32::from(s.depth),
            match s.packing {
                Packing::Planar => 0,
                Packing::Nv12 => 1,
                Packing::P010 => 2,
                Packing::Gbr => 3,
            },
            0,
            0,
            0,
            out.plan.settings.antiring.to_bits(),
            u32::from(out.plan.settings.dither),
            u32::from(out.plan.settings.target.bit_depth),
        ]);
        out.params[43..47].copy_from_slice(&[
            out.plan.settings.canvas[0],
            out.plan.settings.canvas[1],
            out.plan.settings.origin[0],
            out.plan.settings.origin[1],
        ]);
        out.params[835] =
            u32::from(out.plan.settings.deband.enabled) | (u32::from(out.plan.settings.clean) << 1);
        out.params[837] = u32::from(out.plan.settings.guides_chroma());
        let restore = out.plan.restore_bytes() != 0;
        let db = rpv_image::restore::Deband::for_transfer(out.plan.settings.color.transfer);
        out.params[39..43].copy_from_slice(&[
            u32::from(restore),
            s.extent[0].div_ceil(2),
            s.extent[0].div_ceil(2) * s.extent[1],
            (db.grain as f32).to_bits(),
        ]);
        out.params[47..50].copy_from_slice(&out.plan.parameter_words[1][18..21]);
        out.params[320..575].copy_from_slice(&crate::Job::histogram(&[0.0], 256)?.params[3..]);
        out.params[50] = if !out.plan.settings.measure_peak {
            0
        } else if out.plan.fuses_peak_histogram() {
            2
        } else {
            1
        };
        let peak_cfg = rpv_image::tone::PeakConfig::for_target(out.plan.settings.target.peak_nits);
        out.params[52..58].copy_from_slice(&[
            0.0f32.to_bits(),
            (peak_cfg.rise_seconds as f32).to_bits(),
            (peak_cfg.fall_seconds as f32).to_bits(),
            (peak_cfg.scene_cut_ratio as f32).to_bits(),
            (peak_cfg.percentile as f32).to_bits(),
            (peak_cfg.scene_cut_avg_pq as f32).to_bits(),
        ]);
        let hdr_to_sdr = matches!(out.plan.settings.color.transfer, 16 | 18)
            && out.plan.settings.color.primaries != out.plan.settings.target.primaries
            && !matches!(
                out.plan.settings.target.transfer,
                rpv_image::OutputTransfer::H273(16 | 18)
            )
            && out.plan.settings.target.primaries == 1;
        out.params[236] = u32::from(out.plan.settings.soft_gamut && hdr_to_sdr);
        out.params[237] = u32::from(out.plan.linear_fp16());
        out.params[238] = (peak_cfg.min_peak_nits as f32).to_bits();
        out.params[239] = u32::from(s.subsampling[0]) | (u32::from(s.subsampling[1]) << 1);
        for (i, p) in out.params[576..832].iter_mut().enumerate() {
            *p = (rpv_image::color::pq_decode((i + 1) as f64 / 256.0) as f32).to_bits();
        }
        for (words, base) in out.plan.parameter_words.iter().zip([64, 128, 192, 256]) {
            if words.len() > 64 {
                return Err(Error::Invalid("production parameter ABI"));
            }
            out.params[base..base + words.len()].copy_from_slice(words);
        }
        // Precompute BT.1886 black/peak powers once on CPU so encode reduces 9 -> 3 pow() per pixel.
        if out.plan.settings.target.transfer == rpv_image::OutputTransfer::Bt1886 {
            let low = (out.plan.settings.target.black_nits as f32).powf(1.0 / 2.4);
            let high = (out.plan.settings.target.peak_nits as f32).powf(1.0 / 2.4);
            out.params[313] = low.to_bits();
            out.params[314] = (high - low).to_bits();
        }
        // Exact algebraic fma shortcut for Pass 19 SDR 709->709 when gamut is identity and tone is clamp.
        {
            let dec = &out.plan.parameter_words[1];
            let enc = &out.plan.parameter_words[3];
            let src_t = match out.plan.settings.color.transfer {
                7 => 1,
                t => t,
            };
            let id_hi = [
                1.0f32.to_bits(),
                0,
                0,
                0,
                1.0f32.to_bits(),
                0,
                0,
                0,
                1.0f32.to_bits(),
            ];
            let identity_gamut = dec[6..15] == id_hi && dec[24..33] == [0; 9];
            out.params[319] = u32::from(identity_gamut);
            let tgt_t = out.plan.settings.target.transfer;
            let tgt_pow24 = matches!(
                tgt_t,
                rpv_image::OutputTransfer::Bt1886
                    | rpv_image::OutputTransfer::H273(1 | 6 | 7 | 14 | 15)
            );
            let white_in = f64::from(f32::from_bits(dec[4])) + f64::from(f32::from_bits(dec[38]));
            let peak = f64::from(f32::from_bits(enc[23]));
            let white_clamp = f64::from(f32::from_bits(out.plan.parameter_words[2][5]));
            if out.plan.tone_is_clamp()
                && matches!(src_t, 1 | 6 | 14 | 15)
                && identity_gamut
                && tgt_pow24
                && white_in > 0.0
                && peak > 0.0
                && white_clamp >= 0.0
            {
                let (gain, bias) = if tgt_t == rpv_image::OutputTransfer::Bt1886 {
                    let low = out.plan.settings.target.black_nits.powf(1.0 / 2.4);
                    let high = out.plan.settings.target.peak_nits.powf(1.0 / 2.4);
                    let span = high - low;
                    if span > 0.0 {
                        (white_in.powf(1.0 / 2.4) / span, -low / span)
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    ((white_in / peak).powf(1.0 / 2.4), 0.0)
                };
                if gain > 0.0 {
                    out.params[315] = 1;
                    out.params[316] = (gain as f32).to_bits();
                    out.params[317] = (bias as f32).to_bits();
                    out.params[318] = ((white_clamp / white_in).powf(1.0 / 2.4) as f32).to_bits();
                }
            }
        }
        let mut tables = vec![];
        for (index, w) in [
            &out.plan.chroma_x,
            &out.plan.chroma_y,
            &out.plan.scale_x,
            &out.plan.scale_y,
        ]
        .iter()
        .enumerate()
        {
            let start = tables.len();
            out.params[30 + index] = start as u32;
            tables.extend(crate::graph::filter_table(w, out.plan.settings.antiring)?);
            // The scaler's tables are redrawn when the camera lock moves the picture.
            if index >= 2 {
                let room = start + out.plan.scale_room(index - 2)?;
                if tables.len() > room {
                    return Err(Error::Invalid("production filter room"));
                }
                tables.resize(room, 0);
            }
        }
        // Polar kernel knots, siting and tone-domain words; unused words stay zero.
        let plan = &out.plan;
        out.params[16] = u32::from(plan.polar_scale);
        out.params[17] = u32::from(plan.polar_chroma);
        let siting = plan
            .settings
            .color
            .chroma_location
            .ok_or(Error::Invalid("explicit chroma location required"))?
            .offset([1, 1])
            .map_err(|_| Error::Invalid("production chroma"))?;
        out.params[18] = (siting[0] as f32).to_bits();
        out.params[19] = (siting[1] as f32).to_bits();
        out.params[34] =
            ((rpv_image::filter::POLAR_RADIUS * rpv_image::filter::POLAR_RADIUS) as f32).to_bits();
        out.params[234] = (rpv_image::filter::ANTIRING_RADIUS as f32).to_bits();
        out.params[235] = (rpv_image::filter::ANTIRING_FULL as f32).to_bits();
        // Polar light domain (free tone-block words): 232 = 0 linear, 1 sigmoid
        // (233 = white nits), 2 signed PQ, 3 signed gamma 1/2.4 (233 = white).
        out.params[232] = match plan.scale_domain {
            rpv_image::filter::Domain::Linear => 0,
            rpv_image::filter::Domain::Sigmoid { white } => {
                out.params[233] = (white as f32).to_bits();
                1
            }
            rpv_image::filter::Domain::Pq => 2,
            rpv_image::filter::Domain::Gamma { white } => {
                out.params[233] = (white as f32).to_bits();
                3
            }
        };
        // Non-linear polar domains encode source primaries: 241..250 = the
        // inverse gamut matrix (row-major); the shader returns through 134...
        if plan.scale_domain != rpv_image::filter::Domain::Linear {
            let gamut = rpv_image::color::Transform::new(plan.settings.color, plan.settings.target)
                .map_err(|_| Error::Invalid("production color"))?
                .gamut_matrix();
            let gamut = rpv_image::color::inverse(gamut);
            for (i, v) in gamut.iter().flatten().enumerate() {
                out.params[241 + i] = (*v as f32).to_bits();
            }
        }
        // IPT tone: words 214..223 RGB->LMS, 223..232 LMS->RGB (row-major), 240 enables.
        if let Some(ipt) = plan.ipt {
            out.params[240] = 1;
            for (i, v) in ipt
                .rgb_to_lms
                .iter()
                .chain(ipt.lms_to_rgb.iter())
                .flatten()
                .enumerate()
            {
                out.params[214 + i] = (*v as f32).to_bits();
            }
        }
        out.params[62] = tables.len() as u32;
        out.params[63] = rpv_image::filter::POLAR_INTERVALS as u32;
        tables.extend(
            rpv_image::filter::Polar::default()
                .knots()
                .iter()
                .map(|v| v.to_bits()),
        );
        if crate::graph::needs_pq_table(&out.plan.settings) {
            out.params[58] = tables.len() as u32;
            out.params[59] = crate::transfer_table::INTERVALS as u32;
            tables.extend(crate::transfer_table::pq_table());
        }
        if let Some(power) = crate::transfer_table::power_table(out.plan.settings.color.transfer) {
            out.params[60] = tables.len() as u32;
            out.params[61] = crate::transfer_table::INTERVALS as u32;
            tables.extend(power);
        }
        if out.plan.edge() && !out.plan.neural() {
            // Thresholds, plane offset and weights of the edge stage; the plane follows the
            // restore planes in `restored`.
            let mut words = rpv_image::edi::shader_words();
            words[4] = (out.plan.restore_bytes() / 4) as u32;
            out.params[839] = tables.len() as u32;
            tables.extend(words);
        }
        out.buffer((out.params.len() * 4) as u64)?;
        out.buffer((tables.len() * 4) as u64)?;
        out.buffer(upload_capacity.max(4))?;
        out.buffer(257 * 4)?;
        out.buffer(64 * 4)?;
        out.write(4, &[0; 256])?;
        if out.plan.restored_bytes() != 0 {
            out.restore_buffer()?;
        }
        // Per-slot params and upload buffers (slots 0..2) when budget allows; falls back to
        // shared slot 0 when tight.
        let params_slot1 = out.try_buffer((out.params.len() * 4) as u64)?.unwrap_or(0);
        let params_slot2 = out.try_buffer((out.params.len() * 4) as u64)?.unwrap_or(0);
        let upload_slot1 = out.try_buffer(upload_capacity.max(4))?.unwrap_or(2);
        let upload_slot2 = out.try_buffer(upload_capacity.max(4))?.unwrap_or(2);
        out.params_buffers = [0, params_slot1, params_slot2];
        out.upload_buffers = [2, upload_slot1, upload_slot2];
        for shadow in &mut out.slot_params_shadow {
            *shadow = out.params.clone();
        }
        out.write_words(0, &out.params)?;
        if params_slot1 != 0 {
            out.write_words(params_slot1, &out.params)?;
        }
        if params_slot2 != 0 && params_slot2 != params_slot1 {
            out.write_words(params_slot2, &out.params)?;
        }
        out.write_words(1, &tables)?;
        if out.shaders.layout == vk::PipelineLayout::null() {
            Arc::get_mut(&mut out.shaders)
                .ok_or(Error::Invalid("shared uncompiled shaders"))?
                .compile_cancellable(None)?;
        }
        out.create_descriptors()?;
        for slot in 0..PIPELINE_SLOTS {
            out.sync_slot_descriptors(slot);
        }
        Ok(out)
    }
    /// Selects the active slot (`0`, `1`, or `2`) for subsequent `prepare_*`, `set_*`,
    /// and `record_*` calls. Caller must have waited on this slot's fence.
    pub fn set_slot(&mut self, slot: usize) {
        self.slot = slot % PIPELINE_SLOTS;
        let _ = self.flush_dirty_params();
    }
    fn publish_params(&mut self) -> Result<()> {
        self.flush_dirty_params()
    }
    fn flush_dirty_params(&mut self) -> Result<()> {
        let active_buf = self.active_params_buf();
        if self.slot_params_shadow[self.slot].len() != self.params.len() {
            self.write_words(active_buf, &self.params)?;
            for s in 0..PIPELINE_SLOTS {
                if self.params_buffers[s] == active_buf {
                    self.slot_params_shadow[s] = self.params.clone();
                }
            }
            return Ok(());
        }
        let len = self.params.len();
        let mut i = 0usize;
        while i < len {
            if self.params[i] == self.slot_params_shadow[self.slot][i] {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < len && self.params[i] != self.slot_params_shadow[self.slot][i] {
                i += 1;
            }
            self.write_words_at(active_buf, start, &self.params[start..i])?;
            for s in 0..PIPELINE_SLOTS {
                if self.params_buffers[s] == active_buf {
                    self.slot_params_shadow[s][start..i].copy_from_slice(&self.params[start..i]);
                }
            }
        }
        Ok(())
    }
    /// True when the two frame-in-flight slots share a host-written buffer (tight VRAM budget),
    /// telling the presenter to wait on all fences before preparing the next frame.
    pub fn shared_slot_buffers(&self, cpu_upload: bool) -> bool {
        self.params_buffers[0] == self.params_buffers[1]
            || (cpu_upload && self.upload_buffers[0] == self.upload_buffers[1])
    }
    /// True when the last input was uploaded on the CPU and the active slot's staging buffer is a
    /// different buffer than the one holding those bytes (so the caller should re-upload from CPU
    /// rather than triggering a host-side copy from write-combined VRAM).
    pub fn retained_cpu_needs_slot_copy(&self) -> bool {
        self.params[10] != 0
            && self.cpu_upload_slot.is_some_and(|(src, len)| {
                len > 0 && self.upload_buffers[src] != self.active_upload_buf()
            })
    }
    /// True when dual-endpoint cold-start slot `2` aliases either frame-in-flight slot.
    pub fn shared_dual_slot(&self, cpu_upload: bool) -> bool {
        self.params_buffers[2] == self.params_buffers[0]
            || self.params_buffers[2] == self.params_buffers[1]
            || (cpu_upload
                && (self.upload_buffers[2] == self.upload_buffers[0]
                    || self.upload_buffers[2] == self.upload_buffers[1]))
    }
    fn active_params_buf(&self) -> usize {
        self.params_buffers[self.slot]
    }
    fn active_upload_buf(&self) -> usize {
        self.upload_buffers[self.slot]
    }
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        let total = self
            .allocated
            .checked_add(bytes)
            .ok_or(Error::Invalid("actual allocation overflow"))?;
        if total > self.budget {
            return Err(Error::Invalid("actual production allocation budget"));
        }
        self.allocated = total;
        Ok(())
    }
    pub fn settings(&self) -> &crate::graph::Settings {
        self.plan.settings()
    }
    pub fn allocated_bytes(&self) -> u64 {
        self.allocated
    }
    pub fn linear(&self) -> (vk::Image, vk::ImageView, [u32; 2]) {
        let i = &self.images[self.plan.linear_index];
        (i.handle, i.view, self.plan.settings.canvas)
    }
    pub fn linear_format(&self) -> vk::Format {
        self.images[self.plan.linear_index].format
    }
    pub fn can_direct_encode(&self) -> bool {
        self.plan.can_direct_encode()
    }
    pub fn can_direct_encode_2x(&self) -> bool {
        self.plan.can_direct_encode_2x()
    }
    pub fn encoded(&self) -> (vk::Image, vk::Format, [u32; 2]) {
        let i = self.images.last().unwrap();
        (i.handle, i.format, i.extent)
    }
    /// Actual selected memory types for guarded allocation/performance evidence.
    pub fn buffer_memory_types(&self) -> Vec<u32> {
        self.buffers.iter().map(|b| b.memory_type).collect()
    }
    /// Compact planes for a guarded oracle. Copy before the first scaling pass:
    /// that pass may reuse the same allocation. This does not allocate or wait.
    pub fn restored_buffer(&self) -> Option<(vk::Buffer, u64)> {
        (self.plan.restored_bytes() != 0).then(|| (self.buffers[5].handle, self.buffers[5].size))
    }
    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Result<u32> {
        let m = self.owner.memory();
        (0..m.memory_type_count)
            .find(|&i| {
                bits & (1 << i) != 0 && m.memory_types[i as usize].property_flags.contains(flags)
            })
            .ok_or(Error::Invalid("production memory type"))
    }
    fn image(&mut self, extent: [u32; 2], format: vk::Format, alias: bool) -> Result<()> {
        let features = self.owner.format(format).optimal_tiling_features;
        let required = vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::STORAGE_IMAGE
            | vk::FormatFeatureFlags::TRANSFER_SRC
            | vk::FormatFeatureFlags::TRANSFER_DST
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
        if !features.contains(required)
            || extent
                .iter()
                .any(|&n| n > self.owner.limits().max_image_dimension2_d)
        {
            return Err(Error::Invalid("production image format/extent"));
        }
        let d = self.owner.device();
        let handle = unsafe {
            d.create_image(
                &vk::ImageCreateInfo::default()
                    .flags(if alias {
                        vk::ImageCreateFlags::ALIAS
                    } else {
                        vk::ImageCreateFlags::empty()
                    })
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
                        vk::ImageUsageFlags::STORAGE
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST
                            | vk::ImageUsageFlags::COLOR_ATTACHMENT,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }?;
        self.images.push(Image {
            handle,
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            extent,
            format,
            memory_type: u32::MAX,
        });
        let req = unsafe { self.owner.device().get_image_memory_requirements(handle) };
        self.reserve(req.size)?;
        let ty = self.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        let image = self.images.last_mut().unwrap();
        image.memory_type = ty;
        let d = self.owner.device();
        unsafe {
            image.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )?;
            d.bind_image_memory(handle, image.memory, 0)?;
            image.view = d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(handle)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(range()),
                None,
            )?;
        }
        Ok(())
    }
    fn buffer(&mut self, size: u64) -> Result<()> {
        let size = size.max(4).next_multiple_of(4);
        if size > u64::from(self.owner.limits().max_storage_buffer_range) {
            return Err(Error::Invalid("production storage buffer limit"));
        }
        let d = self.owner.device();
        let handle = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }?;
        self.buffers.push(Buffer {
            owns_memory: true,
            handle,
            memory: vk::DeviceMemory::null(),
            size,
            memory_type: u32::MAX,
            mapped: std::ptr::null_mut(),
        });
        let req = unsafe { self.owner.device().get_buffer_memory_requirements(handle) };
        self.reserve(req.size)?;
        let types = host_buffer_types(&self.owner.memory(), req.memory_type_bits);
        let b = self.buffers.last_mut().unwrap();
        let d = self.owner.device();
        unsafe {
            let (memory, ty) =
                allocate_host_buffer(&types, |ty| allocate_mappable(d, req.size, ty))?;
            b.memory = memory;
            b.memory_type = ty;
            d.bind_buffer_memory(handle, b.memory, 0)?;
            let ptr = d
                .map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?
                .cast::<u8>();
            std::ptr::write_bytes(ptr, 0, b.size as usize);
            b.mapped = ptr;
        }
        Ok(())
    }
    /// Allocates an optional host-visible buffer if it fits within `self.budget`, returning its
    /// index or `Ok(None)` when the budget is too tight.
    fn try_buffer(&mut self, size: u64) -> Result<Option<usize>> {
        let size = size.max(4).next_multiple_of(4);
        if size > u64::from(self.owner.limits().max_storage_buffer_range) {
            return Ok(None);
        }
        let d = self.owner.device();
        let handle = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }?;
        let req = unsafe { d.get_buffer_memory_requirements(handle) };
        if self
            .allocated
            .checked_add(req.size)
            .is_none_or(|t| t > self.budget)
        {
            unsafe { d.destroy_buffer(handle, None) };
            return Ok(None);
        }
        self.buffers.push(Buffer {
            owns_memory: true,
            handle,
            memory: vk::DeviceMemory::null(),
            size,
            memory_type: u32::MAX,
            mapped: std::ptr::null_mut(),
        });
        self.allocated += req.size;
        let types = host_buffer_types(&self.owner.memory(), req.memory_type_bits);
        let b = self.buffers.last_mut().unwrap();
        let d = self.owner.device();
        unsafe {
            let (memory, ty) =
                allocate_host_buffer(&types, |ty| allocate_mappable(d, req.size, ty))?;
            b.memory = memory;
            b.memory_type = ty;
            d.bind_buffer_memory(handle, b.memory, 0)?;
            let ptr = d
                .map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?
                .cast::<u8>();
            std::ptr::write_bytes(ptr, 0, b.size as usize);
            b.mapped = ptr;
        }
        Ok(Some(self.buffers.len() - 1))
    }
    fn restore_buffer(&mut self) -> Result<()> {
        let size = self.plan.restored_bytes();
        if size > u64::from(self.owner.limits().max_storage_buffer_range) {
            return Err(Error::Invalid("production storage buffer limit"));
        }
        // Restore is consumed entirely by mode 0, before the second float image
        // is used by scaling. Alias its allocation rather than increasing the
        // 4K peak footprint; barriers between stages order the aliased accesses.
        let scratch_bpp = if self.plan.linear_index == 1 && self.plan.linear_fp16() {
            8
        } else {
            16
        };
        if self
            .plan
            .float_extents
            .get(1)
            .is_none_or(|e| u64::from(e[0]) * u64::from(e[1]) * scratch_bpp < size)
        {
            return self.buffer(size);
        }
        let image = &self.images[1];
        let d = self.owner.device();
        let handle = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }?;
        self.buffers.push(Buffer {
            handle,
            memory: image.memory,
            size,
            memory_type: image.memory_type,
            owns_memory: false,
            mapped: std::ptr::null_mut(),
        });
        let req = unsafe { d.get_buffer_memory_requirements(handle) };
        let capacity = unsafe { d.get_image_memory_requirements(image.handle) }.size;
        if req.size > capacity || req.memory_type_bits & (1 << image.memory_type) == 0 {
            return Err(Error::Invalid("restore scratch alias requirements"));
        }
        unsafe { d.bind_buffer_memory(handle, image.memory, 0) }?;
        Ok(())
    }
    fn write(&self, index: usize, bytes: &[u8]) -> Result<()> {
        let b = &self.buffers[index];
        if bytes.len() as u64 > b.size {
            return Err(Error::Invalid("production upload bound"));
        }
        if !b.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), b.mapped, bytes.len());
            }
            return Ok(());
        }
        let d = self.owner.device();
        unsafe {
            let p = d.map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            d.unmap_memory(b.memory);
        }
        Ok(())
    }
    fn copy_buffer_host(&self, src_idx: usize, dst_idx: usize, len: usize) -> Result<()> {
        if src_idx == dst_idx || len == 0 {
            return Ok(());
        }
        let src = &self.buffers[src_idx];
        let dst = &self.buffers[dst_idx];
        if len as u64 > src.size || len as u64 > dst.size {
            return Err(Error::Invalid("production upload bound"));
        }
        if !src.mapped.is_null() && !dst.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(src.mapped, dst.mapped, len);
            }
            return Ok(());
        }
        let d = self.owner.device();
        let bytes = if !src.mapped.is_null() {
            unsafe { std::slice::from_raw_parts(src.mapped, len) }.to_vec()
        } else {
            unsafe {
                let p = d.map_memory(src.memory, 0, src.size, vk::MemoryMapFlags::empty())?;
                let copy = std::slice::from_raw_parts(p.cast::<u8>(), len).to_vec();
                d.unmap_memory(src.memory);
                copy
            }
        };
        self.write(dst_idx, &bytes)
    }
    fn write_words_at(&self, index: usize, word_offset: usize, words: &[u32]) -> Result<()> {
        if words.is_empty() {
            return Ok(());
        }
        let byte_offset = word_offset * 4;
        let bytes = words_as_le_bytes(words);
        let b = &self.buffers[index];
        if (byte_offset as u64) + (bytes.len() as u64) > b.size {
            return Err(Error::Invalid("production upload bound"));
        }
        if !b.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    b.mapped.add(byte_offset),
                    bytes.len(),
                );
            }
            return Ok(());
        }
        let d = self.owner.device();
        unsafe {
            let p = d.map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                p.cast::<u8>().add(byte_offset),
                bytes.len(),
            );
            d.unmap_memory(b.memory);
        }
        Ok(())
    }
    fn write_words(&self, index: usize, words: &[u32]) -> Result<()> {
        self.write(index, words_as_le_bytes(words))
    }
    fn create_descriptors(&mut self) -> Result<()> {
        let d = self.owner.device();
        let nn_hold1_count = PIPELINE_SLOTS * 4;
        let extra = 1 + PIPELINE_SLOTS * 2 + nn_hold1_count;
        let total = (PIPELINE_COUNT * PIPELINE_SLOTS + extra) as u32;
        unsafe {
            let sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(8 * total),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(4 * total),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(total),
            ];
            self.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(total)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = vec![self.shaders.descriptor_layout; total as usize];
            let mut allocated = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(&layouts),
            )?;
            let tail = allocated.split_off(PIPELINE_COUNT * PIPELINE_SLOTS);
            let mut rest = allocated.into_iter();
            self.sets = std::array::from_fn(|_| rest.by_ref().take(PIPELINE_COUNT).collect());
            let mut tail_iter = tail.into_iter();
            self.sliced_set = tail_iter.next().unwrap();
            self.encode_sets = std::array::from_fn(|_| tail_iter.next().unwrap());
            self.mix_linear_sets = std::array::from_fn(|_| tail_iter.next().unwrap());
            self.nn_hold1_sets =
                std::array::from_fn(|_| std::array::from_fn(|_| tail_iter.next().unwrap()));
        }
        Ok(())
    }
    /// Persistently mapped staging slice for the active upload slot (`len` bytes).
    pub fn active_upload_slice_mut(&mut self, len: usize) -> Option<&mut [u8]> {
        let buf = self.active_upload_buf();
        let b = self.buffers.get_mut(buf)?;
        if b.mapped.is_null() || (len as u64) > b.size {
            return None;
        }
        // SAFETY: `b.mapped` is mapped for `b.size` bytes and `len <= b.size`; `&mut self`
        // prevents aliasing and the caller guarantees prior GPU readers of this slot completed.
        Some(unsafe { std::slice::from_raw_parts_mut(b.mapped, len) })
    }

    /// The caller must complete all prior readers before updating staging/descriptors.
    /// # Safety
    /// GPU views must match the validated source format/extent and remain live until
    /// commands recorded with this pipeline have completed. CPU planes are tightly
    /// concatenated without row/plane padding; u16 samples are little endian
    /// (P010 uses the high ten bits). CPU bytes are copied here.
    pub unsafe fn prepare(&mut self, input: Input<'_>, source_id: u64) -> Result<()> {
        unsafe { self.prepare_frame(input, source_id, None, 0.0, false) }
    }

    /// Per-picture metadata is independent of graph settings and allocations.
    /// # Safety
    /// The same source lifetime and completed-reader requirements as `prepare` apply.
    pub unsafe fn prepare_frame(
        &mut self,
        input: Input<'_>,
        source_id: u64,
        quantizer: Option<rpv_image::restore::level::Quantizer>,
        delta_seconds: f64,
        grain_model: bool,
    ) -> Result<()> {
        self.owner.check()?;
        self.dering_grain = grain_model;
        self.dither_id = source_id;
        self.params[11] = source_id as u32;
        self.params[12] = (source_id >> 32) as u32;
        match input {
            Input::Retained => {
                if self.source.is_none() && self.params[10] == 0 {
                    return Err(Error::Invalid("no retained production input"));
                }
                if self.params[10] != 0
                    && let Some((src_slot, len)) = self.cpu_upload_slot
                {
                    let src_buf = self.upload_buffers[src_slot];
                    let dst_buf = self.active_upload_buf();
                    if src_buf != dst_buf && len > 0 {
                        if self.retained_cpu.len() >= len {
                            self.write(dst_buf, &self.retained_cpu[..len])?;
                        } else {
                            self.copy_buffer_host(src_buf, dst_buf, len)?;
                        }
                        self.cpu_upload_slot = Some((self.slot, len));
                    }
                }
            }
            Input::Gpu(views) => {
                if views.views.iter().any(|v| *v == vk::ImageView::null())
                    || !matches!(
                        views.layout,
                        vk::ImageLayout::GENERAL | vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                    )
                {
                    return Err(Error::Invalid("production source views/layout"));
                }
                self.params[10] = 0;
                self.source = Some(views);
                self.cpu_upload_slot = None;
                self.retained_cpu.clear();
            }
            Input::Cpu(bytes) => {
                let words = self.cpu_upload_words(bytes.len() as u64)?;
                self.params[20..30].copy_from_slice(&words);
                self.write(self.active_upload_buf(), bytes)?;
                self.retained_cpu.clear();
                self.params[10] = 1;
                self.source = None;
                self.cpu_upload_slot = Some((self.slot, bytes.len()));
            }
            Input::CpuMapped(len) => {
                let buf = &self.buffers[self.active_upload_buf()];
                if buf.mapped.is_null() || (len as u64) > buf.size {
                    return Err(Error::Invalid("production upload bound"));
                }
                let words = self.cpu_upload_words(len as u64)?;
                self.params[20..30].copy_from_slice(&words);
                self.retained_cpu.clear();
                self.params[10] = 1;
                self.source = None;
                self.cpu_upload_slot = Some((self.slot, len));
            }
        }
        self.prepare_compression(source_id, quantizer, delta_seconds);
        self.restore_flags();
        self.publish_params()?;
        self.descriptors();
        Ok(())
    }
    /// Add measured grain after reconstruction; no model/seed enters graph Settings.
    /// # Safety
    /// Previous readers of the parameter buffer must have completed, as for prepare.
    pub unsafe fn set_grain(
        &mut self,
        enabled: bool,
        model: Option<&rpv_image::restore::grain::Model>,
        stream_grain: bool,
    ) -> Result<()> {
        self.owner.check()?;
        self.params[836] = 0;
        // Measured/bitstream grain replaces deband's optional generic grain.
        self.params[42] = if enabled || stream_grain {
            0f32.to_bits()
        } else {
            (rpv_image::restore::Deband::for_transfer(self.plan.settings.color.transfer).grain
                as f32)
                .to_bits()
        };
        let s = self.plan.settings.source;
        if enabled
            && !stream_grain
            && s.subsampling == [1, 1]
            && matches!(s.depth, 8 | 10 | 12)
            && s.packing != Packing::Gbr
            && !matches!(self.plan.settings.color.transfer, 16 | 18)
            && let Some(model) = model
        {
            let mut g =
                rpv_image::restore::grain::decode(&rpv_image::restore::grain::encode(model))
                    .ok_or(Error::Invalid("measured grain model"))?;
            if !rpv_image::restore::grain::is_empty(&g) {
                g.grain_seed = rpv_image::restore::grain::seed(
                    u64::from(self.params[11]) | (u64::from(self.params[12]) << 32),
                );
                let p = rpv_image::av1_grain::parameters(
                    s.extent[0],
                    s.extent[1],
                    12,
                    self.plan.settings.color.matrix as u8,
                    &g,
                );
                let scratch = rpv_image::av1_grain::Templates::new(&g, 12, [1, 1], 3).words420(
                    &g,
                    s.extent[0] as usize,
                    s.extent[1] as usize,
                );
                self.params[GRAIN_PARAMS..GRAIN_SCRATCH].copy_from_slice(&p);
                self.params[GRAIN_SCRATCH..GRAIN_SCRATCH + scratch.len()].copy_from_slice(&scratch);
                self.params[836] = 1;
            }
        }
        self.restore_flags();
        self.publish_params()
    }
    pub fn set_cleanup_codec(&mut self, codec: Option<rpv_image::restore::level::Codec>) {
        use rpv_image::restore::level::Codec;
        self.gentle_cleanup_codec = matches!(codec, Some(Codec::H264 | Codec::Hevc | Codec::Vp9));
    }

    pub fn compression_strength(&self) -> f64 {
        self.compression.strength()
    }
    fn prepare_compression(
        &mut self,
        source_id: u64,
        quantizer: Option<rpv_image::restore::level::Quantizer>,
        delta_seconds: f64,
    ) {
        let strength = self.compression.update(source_id, quantizer, delta_seconds);
        if self.params[ANIME_SOURCE_DETAIL] == 1 {
            self.params[ANIME_COMPRESSION] = (strength as f32).to_bits();
        }
        self.params[COMPRESSION_WORD] = (strength as f32).to_bits();
        self.params[COMPRESSION_WORD + 1] = (quantizer.map_or(0.0, |q| q.step) as f32).to_bits();
        self.params[COMPRESSION_WORD + 2] = u32::from(quantizer.is_some());
        self.compression_words = [
            self.params[COMPRESSION_WORD],
            self.params[COMPRESSION_WORD + 1],
            self.params[COMPRESSION_WORD + 2],
        ];
        self.compression_override();
    }
    /// The words the shared reader sees: with the network on, an unreachable limit (its picture
    /// is not capped around the source like a cleanup is); otherwise the quantizer's own.
    fn compression_override(&mut self) {
        let words = if self.neural_on() {
            [1000f32.to_bits(), 1000f32.to_bits(), 1]
        } else {
            self.compression_words
        };
        self.params[COMPRESSION_WORD..COMPRESSION_WORD + 3].copy_from_slice(&words);
    }
    /// The network is part of this picture. A time-sliced 1x picture whose network did not finish
    /// takes the classic stages instead; the 2x picture has no classic stages in its graph.
    fn neural_on(&self) -> bool {
        self.plan.settings.neural
            && !(self.plan.neural()
                && !self.plan.neural_2x()
                && self.sliced.as_ref().is_some_and(|s| s.bypass))
    }
    fn clean_active(&self) -> bool {
        !self.neural_on()
            && self.plan.settings.clean
            && (self.block_qp_active
                || (self.compression.strength() > 0.0
                    && f32::from_bits(self.params[COMPRESSION_WORD + 1]) > 0.0
                    && self.params[COMPRESSION_WORD + 2] != 0))
    }
    fn restore_active(&self) -> bool {
        self.compression.strength() > 0.0 || self.params.get(836).is_some_and(|v| *v != 0)
    }
    /// Deband runs whenever enabled on a restorable source, independent of the quantizer:
    /// 8-bit Blu-rays and HW-decoded frames without QP metadata still suffer from sky banding.
    fn deband_active(&self) -> bool {
        self.plan.settings.deband.enabled && self.plan.restore_bytes() != 0
    }
    /// Content-adaptive 8x8/4x4 block-boundary deblocking, independent of slice QP.
    /// Excluded whenever the pipeline was built for a neural stage (matching `required_passes`
    /// and `restore_bytes`, so 1x slice bypass never binds an uncompiled pass 20).
    fn deblock_active(&self) -> bool {
        !self.plan.settings.neural && self.plan.settings.deblock && self.plan.restore_bytes() != 0
    }
    /// The contour cleanup runs whenever it is set and the source can be restored: it
    /// does not depend on the quantizer, so the zero-strength shortcut never skips it.
    fn dering_active(&self) -> bool {
        !self.neural_on() && self.plan.settings.dering && self.plan.restore_bytes() != 0
    }
    /// Like the contour: independent of the quantizer, so it runs at zero strength too,
    /// but never unguarded before the grain guard has a measured floor.
    fn denoise_active(&self) -> bool {
        self.plan.settings.denoise
            && self.plan.restore_bytes() != 0
            && !self.anime_detail_active()
            && (!self.plan.settings.guard || self.guard_floor)
    }
    fn anime_detail_active(&self) -> bool {
        self.params[ANIME_SOURCE_DETAIL] == 1 && self.neural_on()
    }
    /// The grain guard needs a measured floor and an earlier luma stage in this very frame:
    /// the decoded picture alone has nothing to be guarded against.
    fn guard_active(&self) -> bool {
        self.plan.settings.guard
            && self.guard_floor
            && self.plan.restore_bytes() != 0
            && (self.deblock_active()
                || self.clean_active()
                || self.neural_on()
                || self.dering_active()
                || self.denoise_active())
    }
    /// Publishes an optional 16x16 per-block QP map (from SW H.264/HEVC decoders) for bilinear
    /// per-block cleanup strength in `restore_clean`. `None` resets to scalar QP fallback.
    pub fn set_block_qp(
        &mut self,
        map: Option<(u32, u32, rpv_image::restore::level::Codec, &[u8])>,
    ) {
        self.params[BLOCK_QP_META..BLOCK_QP_META + 3].copy_from_slice(&[0, 0, 0]);
        self.block_qp_active = false;
        let Some((cols, rows, codec, step_q2)) = map else {
            return;
        };
        let count = cols as usize * rows as usize;
        if cols == 0 || rows == 0 || step_q2.len() != count {
            return;
        }
        let base = block_qp_offset(self.plan.settings.source.extent);
        let words_needed = count.div_ceil(2);
        if base + words_needed > self.params.len() {
            return;
        }
        let mut any_active = false;
        for (wi, pair) in step_q2.chunks(2).enumerate() {
            let mut pack =
                |q2: u8| -> u16 {
                    let step = f64::from(q2) * 0.25;
                    let s = rpv_image::restore::level::force(Some(
                        rpv_image::restore::level::Quantizer { codec, step },
                    ));
                    let su8 = (s * 255.0).round().clamp(0.0, 255.0) as u8;
                    if su8 > 0 && q2 > 0 {
                        any_active = true;
                    }
                    u16::from(q2) | (u16::from(su8) << 8)
                };
            let lo = u32::from(pack(pair[0]));
            let hi = if pair.len() > 1 {
                u32::from(pack(pair[1]))
            } else {
                0
            };
            self.params[base + wi] = lo | (hi << 16);
        }
        if any_active {
            self.params[BLOCK_QP_META] = base as u32;
            self.params[BLOCK_QP_META + 1] = cols;
            self.params[BLOCK_QP_META + 2] = rows;
            self.block_qp_active = true;
        }
    }

    /// The per-file flat-area texture floor of the grain guard, in eight-bit codes. Set before
    /// `prepare_frame`, which publishes it with the other parameter words; all zeros (or
    /// a key that is off) leaves the guard out of the frame.
    pub fn set_guard_floor(&mut self, floor: &[f64; 8]) {
        for (word, value) in self.params[GUARD_FLOOR..GUARD_FLOOR + 8]
            .iter_mut()
            .zip(floor)
        {
            *word = (*value as f32).to_bits();
        }
        self.guard_floor = floor.iter().any(|v| *v != 0.0);
    }
    fn restore_flags(&mut self) {
        let active = self.restore_active();
        let deblock = self.deblock_active();
        let clean_or_neural = self.clean_active() || self.neural_on();
        let dering = self.dering_active();
        let denoise = self.denoise_active();
        let guard = self.guard_active();
        let deband = self.deband_active();
        let preserve_anime = self.anime_detail_active();
        let s = self.plan.settings.source;
        self.params[835] =
            u32::from(deband) | (u32::from(self.plan.settings.clean || self.neural_on()) << 1);
        // Bit 2: the final restored picture sits in compact region 0 (deband, guard, noise
        // reducer, contour, or deblock when cleanup did not run after it).
        self.params[835] |=
            u32::from(deband || dering || denoise || guard || (deblock && !clean_or_neural)) << 2;
        self.params[837] = u32::from(
            (active || deband || deblock || dering || denoise || self.plan.edge())
                && self.plan.settings.guides_chroma(),
        );
        // Stages run deblock, cleanup/neural, contour, noise reducer, guard, deband. The last
        // active one writes region 0 and each earlier one alternates, so two regions serve all.
        let stages = [deblock, clean_or_neural, dering, denoise, guard, deband];
        let settings = &self.plan.settings;
        let [width, height] = s.visible;
        let [out_width, out_height] = settings.output;
        // The contour and noise reducer share a lighter dose when a large SD upscale
        // would magnify the loss of fine detail in their residuals.
        let gentle = self.gentle_cleanup_codec
            && stages[2]
            && stages[3]
            && height <= 576
            && out_width >= 2 * width
            && out_height >= 2 * height
            && !settings.edge
            && !settings.neural
            && self.plan.polar_scale()
            && self.plan.polar_chroma()
            && matches!(
                self.plan.scale_domain(),
                rpv_image::filter::Domain::Gamma { .. }
            )
            && settings.target.transfer == rpv_image::OutputTransfer::Bt1886
            && settings.target.black_nits == 0.0
            && settings.target.peak_nits == settings.source_peak_nits
            && settings.tone_domain == rpv_image::ToneDomain::Ipt
            && !settings.measure_peak;
        let count = stages.iter().filter(|on| **on).count();
        let region = |index: usize| {
            let before = stages[..index].iter().filter(|on| **on).count();
            u32::from((count - before) % 2 == 0)
        };
        // Bit 0: a compact stage other than cleanup directly precedes deband (contour, noise
        // reducer, guard, or deblock when cleanup did not run); bit 2 is its output region.
        // Bit 3: cleanup/neural region. Bits 4/5: contour region and active flag. Bits 6/7: noise
        // reducer region and active flag. Bit 8: preserve anime source detail. Bit 9: gentle SD
        // cleanup. Bit 10: guard floor present. Bits 11/12: deblock active flag and region.
        let (compact_before_deband, last) = if stages[4] {
            (true, 4)
        } else if stages[3] {
            (true, 3)
        } else if stages[2] {
            (true, 2)
        } else if stages[1] {
            (false, 1)
        } else if stages[0] {
            (true, 0)
        } else {
            (false, 0)
        };
        let luma_only = self.neural.as_ref().is_some_and(|n| n.luma_only());
        // Last active stage before denoise/guard that actually updates chroma (None = source UV).
        let chroma_from_clean = stages[1] && !preserve_anime && !(self.neural_on() && luma_only);
        let last_chroma_stage: Option<(u32, u32)> = if stages[2] {
            Some((2, region(2)))
        } else if chroma_from_clean {
            Some((1, region(1)))
        } else if stages[0] {
            Some((0, region(0)))
        } else {
            None
        };
        // Skip UV copies in denoise/guard unless deband follows and `last_chroma_stage` wrote to
        // region 0, which deband overwrites in the same pass.
        let skip_uv_copy =
            (stages[3] || stages[4]) && !(stages[5] && matches!(last_chroma_stage, Some((_, 0))));
        let (sample_uv_mode, deband_uv_mode) = if !skip_uv_copy {
            (0u32, 0u32)
        } else {
            let s_m = match last_chroma_stage {
                None => 0,
                Some((1, _)) => 3,
                Some((_, r)) => 1 + r,
            };
            let d_m = match last_chroma_stage {
                None => 0,
                Some((1, _)) => 2,
                Some((_, _)) => 1,
            };
            (s_m, d_m)
        };
        // Bit 14: skip UV copies in denoise/guard; bits 15..=16: sample_code_uv selector;
        // bits 17..=18: deband_source_uv selector.
        self.params[838] = u32::from(compact_before_deband)
            | (u32::from(stages[2] && self.dering_grain) << 1)
            | (u32::from(compact_before_deband && region(last) != 0) << 2)
            | (region(1) << 3)
            | (region(2) << 4)
            | (u32::from(stages[2]) << 5)
            | (region(3) << 6)
            | (u32::from(stages[3]) << 7)
            | (u32::from(preserve_anime) << 8)
            | (u32::from(gentle) << 9)
            | (u32::from(self.plan.settings.guard && self.guard_floor) << 10)
            | (u32::from(stages[0]) << 11)
            | (u32::from(stages[0] && region(0) != 0) << 12)
            | (u32::from(luma_only) << 13)
            | (u32::from(skip_uv_copy) << 14)
            | (sample_uv_mode << 15)
            | (deband_uv_mode << 17);
    }
    fn cpu_upload_words(&self, bytes_len: u64) -> Result<[u32; 10]> {
        let s = self.plan.settings.source;
        let component = if s.depth == 8 { 1u32 } else { 2 };
        let [w, h] = s.extent;
        let cw = w.div_ceil(1 << s.subsampling[0]);
        let ch = h.div_ceil(1 << s.subsampling[1]);
        let ybytes = u64::from(w) * u64::from(h) * u64::from(component);
        let uvbytes = u64::from(cw) * u64::from(ch) * u64::from(component);
        let packed = matches!(s.packing, Packing::Nv12 | Packing::P010);
        let yend = ybytes;
        let uend = yend + uvbytes;
        let required = if packed {
            yend + 2 * uvbytes
        } else {
            uend + uvbytes
        };
        if bytes_len != required || required > self.upload_capacity {
            return Err(Error::Invalid("production CPU upload geometry/budget"));
        }
        Ok([
            0,
            yend as u32,
            if packed {
                yend as u32 + component
            } else {
                uend as u32
            },
            w * component,
            cw * component * if packed { 2 } else { 1 },
            cw * component * if packed { 2 } else { 1 },
            component,
            component * if packed { 2 } else { 1 },
            component * if packed { 2 } else { 1 },
            if s.packing == Packing::P010 { 6 } else { 0 },
        ])
    }
    fn descriptors(&mut self) {
        self.sync_slot_descriptors(self.slot);
    }
    fn sync_slot_descriptors(&mut self, slot: usize) {
        let dummy = self.images[0].view;
        let source = self.source.unwrap_or(SourceViews {
            views: [dummy; 3],
            layout: vk::ImageLayout::GENERAL,
        });
        if !self.slot_initialized[slot] {
            let params_buf = self.params_buffers[slot];
            let upload_buf = self.upload_buffers[slot];
            let direct_mode = match self.plan.direct_encode_kind() {
                Some(crate::graph::DirectEncodeKind::Convert) => Some(CONVERT_ENCODE),
                Some(crate::graph::DirectEncodeKind::Polar) => Some(POLAR_ENCODE),
                Some(crate::graph::DirectEncodeKind::ScaleV) => Some(SCALE_V_ENCODE),
                Some(crate::graph::DirectEncodeKind::Tone) => Some(TONE_ENCODE),
                _ => None,
            };
            for mode in (0..if self.plan.neural() { 17 } else { 15 })
                .chain([17, DEBLOCK_PASS])
                .chain(self.plan.neural_2x().then_some(DIRECT_ENCODE_2X))
                .chain(
                    self.plan
                        .fuse_2x_scale_h()
                        .then_some(NEURAL_CONVERT_SCALE_H),
                )
                .chain(direct_mode)
            {
                self.write_set(mode, self.sets[slot][mode], source, upload_buf, params_buf);
            }
            self.write_set(4, self.encode_sets[slot], source, upload_buf, params_buf);
            self.encode_views[slot] = self.images[self.plan.bindings(4).0].view;
            self.encode_ab_views[slot] = vk::ImageView::null();
            self.write_set(
                STEADY_MIX_LINEAR,
                self.mix_linear_sets[slot],
                source,
                upload_buf,
                params_buf,
            );
            self.mix_linear_views[slot] = (
                self.images[self.plan.linear_index].view,
                vk::ImageView::null(),
            );
            if self.plan.neural() {
                for (k, &mode) in NN_HOLD1_MODES.iter().enumerate() {
                    if mode == DIRECT_ENCODE_2X && !self.plan.neural_2x() {
                        continue;
                    }
                    if mode == NEURAL_CONVERT_SCALE_H && !self.plan.fuse_2x_scale_h() {
                        continue;
                    }
                    self.write_set(
                        mode,
                        self.nn_hold1_sets[slot][k],
                        source,
                        upload_buf,
                        params_buf,
                    );
                }
            }
            self.slot_initialized[slot] = true;
            self.slot_sources[slot] = Some(source);
            return;
        }
        if self.slot_sources[slot] == Some(source) {
            return;
        }
        // Only source-reading passes depend on bindings 1..=3; all other sets are immutable.
        let d = self.owner.device();
        let image_infos = [
            vk::DescriptorImageInfo::default()
                .image_view(source.views[0])
                .image_layout(source.layout),
            vk::DescriptorImageInfo::default()
                .image_view(source.views[1])
                .image_layout(source.layout),
            vk::DescriptorImageInfo::default()
                .image_view(source.views[2])
                .image_layout(source.layout),
        ];
        let mut writes = Vec::with_capacity((SOURCE_MODES.len() + 3) * 3);
        let mut push_writes = |set: vk::DescriptorSet| {
            for (i, info) in image_infos.iter().enumerate() {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding((i + 1) as u32)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(std::slice::from_ref(info)),
                );
            }
        };
        for &mode in &SOURCE_MODES {
            if matches!(mode, 15 | 16) && !self.plan.neural() {
                continue;
            }
            if mode == DIRECT_ENCODE_2X && !self.plan.neural_2x() {
                continue;
            }
            if mode == NEURAL_CONVERT_SCALE_H && !self.plan.fuse_2x_scale_h() {
                continue;
            }
            if mode == CONVERT_ENCODE
                && self.plan.direct_encode_kind() != Some(crate::graph::DirectEncodeKind::Convert)
            {
                continue;
            }
            push_writes(self.sets[slot][mode]);
            if self.plan.neural()
                && let Some(k) = neural_hold1_index(mode)
            {
                push_writes(self.nn_hold1_sets[slot][k]);
            }
        }
        unsafe { d.update_descriptor_sets(&writes, &[]) };
        self.slot_sources[slot] = Some(source);
    }
    /// Descriptors of `set`, which runs `mode`, over `source`, `upload` and `params_buf`.
    fn write_set(
        &self,
        mode: usize,
        set: vk::DescriptorSet,
        source: SourceViews,
        upload: usize,
        params_buf: usize,
    ) {
        unsafe {
            let d = self.owner.device();
            {
                let (input, output) = self.plan.bindings(mode);
                let image_infos = [
                    vk::DescriptorImageInfo::default()
                        .image_view(source.views[0])
                        .image_layout(source.layout),
                    vk::DescriptorImageInfo::default()
                        .image_view(source.views[1])
                        .image_layout(source.layout),
                    vk::DescriptorImageInfo::default()
                        .image_view(source.views[2])
                        .image_layout(source.layout),
                    vk::DescriptorImageInfo::default()
                        .image_view(self.images[input].view)
                        .image_layout(vk::ImageLayout::GENERAL),
                    vk::DescriptorImageInfo::default()
                        .image_view(self.images[output].view)
                        .image_layout(vk::ImageLayout::GENERAL),
                ];
                let buffer_infos = [
                    params_buf,
                    1,
                    upload,
                    3,
                    4,
                    if self.plan.restored_bytes() != 0 {
                        5
                    } else {
                        2
                    },
                ]
                .map(|i| {
                    vk::DescriptorBufferInfo::default()
                        .buffer(self.buffers[i].handle)
                        .range(self.buffers[i].size)
                });
                let mut writes = vec![];
                for (i, info) in image_infos.iter().enumerate() {
                    writes.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding((i + 1) as u32)
                            .descriptor_type(if i == 4 {
                                vk::DescriptorType::STORAGE_IMAGE
                            } else {
                                vk::DescriptorType::SAMPLED_IMAGE
                            })
                            .image_info(std::slice::from_ref(info)),
                    );
                }
                for (i, binding) in [0, 6, 7, 8, 9, 10].iter().enumerate() {
                    writes.push(
                        vk::WriteDescriptorSet::default()
                            .dst_set(set)
                            .dst_binding(*binding)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(std::slice::from_ref(&buffer_infos[i])),
                    );
                }
                d.update_descriptor_sets(&writes, &[]);
            }
        }
    }
    /// Record conversion, linear scale and tone into a retained float image.
    /// # Safety
    /// `prepare` succeeded after prior GPU users completed. The command buffer is
    /// recording on a compute-capable queue; retain pipeline/input leases until its
    /// submission completes. Synchronization2 must be enabled. Every full redraw
    /// discards all image contents; an unsubmitted/reset command buffer needs no rollback.
    /// This method never submits, waits, or reads pixels.
    pub unsafe fn record_video(&mut self, cb: vk::CommandBuffer) -> Result<()> {
        unsafe { self.record_video_timed(cb, None) }
    }
    /// Same requirements as `record_video`; the optional pool must have seven
    /// timestamp slots reset by the caller and supported by this queue family.
    /// Slots 0..=4 bracket conversion, horizontal scale, vertical scale and tone.
    /// # Safety
    /// The query pool and all input/pipeline resources outlive GPU completion.
    pub unsafe fn record_video_timed(
        &mut self,
        cb: vk::CommandBuffer,
        queries: Option<vk::QueryPool>,
    ) -> Result<()> {
        self.owner.check()?;
        let owner = self.owner.clone();
        unsafe {
            let d = owner.device();
            self.entry_barrier(cb);
            let s = self.plan.settings.source;
            let dst = self.plan.settings.output;
            let seen = self.plan.scaler_source;
            let fuses_peak = self.plan.fuses_peak_histogram();
            self.stamp(cb, queries, 0);
            if seen == dst {
                self.clear_canvas_and_histogram(cb, fuses_peak);
            }
            if self.plan.neural_2x() {
                // The network's picture feeds the conversion directly; nothing at source size runs.
                self.record_neural_setup(cb)?;
            }
            self.record_restore_passes(cb)?;
            if self.plan.fuse_2x_scale_h() {
                if seen[1] == dst[1] {
                    self.clear_canvas(cb);
                }
                self.stage(cb, NEURAL_CONVERT_SCALE_H as u32, [dst[0], seen[1]]);
                self.stamp(cb, queries, 1);
                self.stamp(cb, queries, 2);
            } else {
                if self.plan.edge() {
                    if !self.plan.neural() {
                        self.stage(cb, 13, s.visible);
                    }
                    self.stage(cb, 14, seen);
                } else {
                    self.stage(cb, 0, s.visible);
                }
                self.record_restore_alias_barrier(cb);
                self.stamp(cb, queries, 1);
                if self.plan.polar_scale {
                    // One 2D pass; the vertical slot stays empty in the timestamps.
                    self.clear_canvas_and_histogram(cb, fuses_peak);
                    self.stage(cb, 1, dst);
                } else if seen[0] != dst[0] {
                    if seen[1] == dst[1] {
                        self.clear_canvas_and_histogram(cb, fuses_peak);
                    }
                    self.stage(cb, 1, [dst[0], seen[1]]);
                }
                self.stamp(cb, queries, 2);
            }
            if seen[1] != dst[1] && !self.plan.polar_scale {
                self.clear_canvas_and_histogram(cb, fuses_peak);
                self.stage(cb, 2, dst);
            }
            self.stamp(cb, queries, 3);
            if self.plan.settings.measure_peak {
                if !fuses_peak {
                    self.clear_histogram(cb);
                    self.stage(cb, 6, dst);
                }
                self.stage(cb, 7, [1, 1]);
            }
            if !self.plan.tone_is_clamp() {
                self.stage(cb, 3, dst);
            }
            compute_to_external(d, cb);
            if self.plan.settings.measure_peak {
                host_read_barrier(d, cb);
            }
            self.stamp(cb, queries, 4);
        }
        Ok(())
    }
    unsafe fn record_neural_setup(&mut self, cb: vk::CommandBuffer) -> Result<()> {
        match &self.sliced {
            None => unsafe { self.record_full_neural(cb, true)? },
            // Sliced: the picture is in the hold buffer; a stale one is shown again. Only
            // when nothing was ever held (an open or a seek) it is made whole, here.
            Some(s) if s.hold_id.is_none() => {
                let id = self.source_id();
                self.neural_valid = None;
                unsafe {
                    self.record_full_neural(cb, false)?;
                    self.sliced_adopt(cb, id)?;
                }
            }
            Some(_) => {}
        }
        Ok(())
    }
    unsafe fn record_restore_passes(&mut self, cb: vk::CommandBuffer) -> Result<()> {
        if self.plan.restore_bytes() == 0 {
            return Ok(());
        }
        let s = self.plan.settings.source;
        let extent = [s.extent[0].div_ceil(2), s.extent[1]];
        unsafe {
            if self.neural_on() {
                self.record_neural_setup(cb)?;
                self.neural_output(cb);
            }
            if self.deblock_active() {
                self.stage(cb, DEBLOCK_PASS as u32, extent);
            }
            if self.clean_active() {
                self.stage(cb, 9, extent);
            }
            if self.dering_active() {
                // Handing over to a later stage needs the contour's own output region.
                let follows = self.denoise_active() || self.guard_active();
                self.stage(cb, if follows { 12 } else { 10 }, extent);
            }
            if self.denoise_active() {
                self.stage(cb, 11, extent);
            }
            if self.guard_active() {
                self.stage(cb, 17, extent);
            }
            if self.deband_active() {
                self.stage(cb, 8, extent);
            }
        }
        Ok(())
    }
    unsafe fn record_restore_alias_barrier(&self, cb: vk::CommandBuffer) {
        if self.buffers.get(5).is_some_and(|b| !b.owns_memory) {
            // A buffer write invalidates the aliased optimal image's contents
            // and layout. Restore is now consumed; reinitialize the image
            // before scaling uses it (Vulkan resource memory aliasing rules).
            unsafe {
                image_barrier(
                    self.owner.device(),
                    cb,
                    self.images[1].handle,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                    vk::AccessFlags2::SHADER_WRITE,
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::SHADER_READ
                        | vk::AccessFlags2::SHADER_WRITE
                        | vk::AccessFlags2::TRANSFER_WRITE,
                );
            }
        }
    }
    /// Fused conversion/scale/tone directly into the encoded swapchain-ready image when no active
    /// overlays need the intermediate linear target.
    /// # Safety
    /// Same contract as [`Self::record_video`].
    pub unsafe fn record_video_direct_encode(&mut self, cb: vk::CommandBuffer) -> Result<()> {
        let Some(kind) = self.plan.direct_encode_kind() else {
            return Err(Error::Invalid("direct encode unsupported for plan"));
        };
        self.owner.check()?;
        let owner = self.owner.clone();
        let s = self.plan.settings.source;
        let dst = self.plan.settings.output;
        let seen = self.plan.scaler_source;
        unsafe {
            let d = owner.device();
            self.entry_barrier(cb);
            match kind {
                crate::graph::DirectEncodeKind::Neural2x => {
                    self.record_neural_setup(cb)?;
                    self.encoded_barrier(cb);
                    self.stage(cb, DIRECT_ENCODE_2X as u32, self.plan.settings.canvas);
                }
                crate::graph::DirectEncodeKind::Convert => {
                    self.record_restore_passes(cb)?;
                    self.encoded_barrier_and_clear(cb);
                    self.stage(cb, CONVERT_ENCODE as u32, dst);
                }
                crate::graph::DirectEncodeKind::Polar => {
                    if self.plan.neural_2x() {
                        self.record_neural_setup(cb)?;
                    }
                    self.record_restore_passes(cb)?;
                    if self.plan.edge() {
                        if !self.plan.neural() {
                            self.stage(cb, 13, s.visible);
                        }
                        self.stage(cb, 14, seen);
                    } else {
                        self.stage(cb, 0, s.visible);
                    }
                    self.record_restore_alias_barrier(cb);
                    self.encoded_barrier_and_clear(cb);
                    self.stage(cb, POLAR_ENCODE as u32, dst);
                }
                crate::graph::DirectEncodeKind::ScaleV => {
                    if self.plan.neural_2x() {
                        self.record_neural_setup(cb)?;
                    }
                    self.record_restore_passes(cb)?;
                    if self.plan.fuse_2x_scale_h() {
                        self.stage(cb, NEURAL_CONVERT_SCALE_H as u32, [dst[0], seen[1]]);
                    } else {
                        if self.plan.edge() {
                            if !self.plan.neural() {
                                self.stage(cb, 13, s.visible);
                            }
                            self.stage(cb, 14, seen);
                        } else {
                            self.stage(cb, 0, s.visible);
                        }
                        self.record_restore_alias_barrier(cb);
                        if seen[0] != dst[0] {
                            self.stage(cb, 1, [dst[0], seen[1]]);
                        }
                    }
                    self.encoded_barrier_and_clear(cb);
                    self.stage(cb, SCALE_V_ENCODE as u32, dst);
                }
                crate::graph::DirectEncodeKind::Tone => {
                    let fuses_peak = self.plan.fuses_peak_histogram();
                    if self.plan.neural_2x() {
                        self.record_neural_setup(cb)?;
                    }
                    self.record_restore_passes(cb)?;
                    if fuses_peak {
                        self.clear_histogram(cb);
                    }
                    if self.plan.fuse_2x_scale_h() {
                        self.stage(cb, NEURAL_CONVERT_SCALE_H as u32, [dst[0], seen[1]]);
                    } else {
                        if self.plan.edge() {
                            if !self.plan.neural() {
                                self.stage(cb, 13, s.visible);
                            }
                            self.stage(cb, 14, seen);
                        } else {
                            self.stage(cb, 0, s.visible);
                        }
                        self.record_restore_alias_barrier(cb);
                        if self.plan.polar_scale {
                            self.stage(cb, 1, dst);
                        } else if seen[0] != dst[0] {
                            self.stage(cb, 1, [dst[0], seen[1]]);
                        }
                    }
                    if seen[1] != dst[1] && !self.plan.polar_scale {
                        self.stage(cb, 2, dst);
                    }
                    if self.plan.settings.measure_peak {
                        if !fuses_peak {
                            self.clear_histogram(cb);
                            self.stage(cb, 6, dst);
                        }
                        self.stage(cb, 7, [1, 1]);
                    }
                    self.encoded_barrier_and_clear(cb);
                    self.stage(cb, TONE_ENCODE as u32, dst);
                }
            }
            compute_to_external(d, cb);
            if kind == crate::graph::DirectEncodeKind::Tone && self.plan.settings.measure_peak {
                host_read_barrier(d, cb);
            }
        }
        Ok(())
    }
    /// Hands the network to the neural stage. Its extent must be the source extent.
    pub fn attach_neural(&mut self, mut net: Box<dyn NeuralNet>) -> Result<()> {
        let [w, h] = self.plan.settings.source.extent;
        let luma_only = net.luma_only();
        if luma_only && self.plan.neural_2x() {
            return Err(Error::Invalid("2x neural network cannot be luma-only"));
        }
        // Activation layout: one vec4 per pixel (three channels and a pad), or tightly packed f32 luma (16 B padded).
        // The 2x network answers with twice the size on each axis.
        let scale = if self.plan.neural_2x() { 2 } else { 1 };
        let channels = if luma_only { 1 } else { 3 };
        let (input, output) = (
            16 * u64::from(w) * u64::from(h),
            if luma_only {
                (u64::from(w) * u64::from(h)).div_ceil(4) * 16
            } else {
                16 * u64::from(w * scale) * u64::from(h * scale)
            },
        );
        if !self.plan.neural()
            || net.output_size() != [channels, h * scale, w * scale]
            || net.input().1 < input
            || net.output().1 < output
        {
            return Err(Error::Invalid("neural network geometry"));
        }
        net.enable_dup_gate(self.buffers[3].handle, 256)?;
        let (out0, out1) = match net.output_pair() {
            Some([a, b]) => (a, b),
            None => (net.output(), net.output()),
        };
        let in_info = vk::DescriptorBufferInfo::default()
            .buffer(net.input().0)
            .range(input);
        let out0_info = vk::DescriptorBufferInfo::default()
            .buffer(out0.0)
            .range(output);
        let out1_info = vk::DescriptorBufferInfo::default()
            .buffer(out1.0)
            .range(output);
        for slot in 0..PIPELINE_SLOTS {
            self.sync_slot_descriptors(slot);
        }
        let mut writes = Vec::with_capacity(PIPELINE_SLOTS * 18 + 2);
        let mut push_pair = |set: vk::DescriptorSet, out_info: &vk::DescriptorBufferInfo| {
            writes.push((set, 11u32, in_info));
            writes.push((set, 12u32, *out_info));
        };
        for slot in 0..PIPELINE_SLOTS {
            for idx in (14..17)
                .chain(self.plan.neural_2x().then_some(DIRECT_ENCODE_2X))
                .chain(
                    self.plan
                        .fuse_2x_scale_h()
                        .then_some(NEURAL_CONVERT_SCALE_H),
                )
            {
                push_pair(self.sets[slot][idx], &out0_info);
            }
            for &set in &self.nn_hold1_sets[slot] {
                push_pair(set, &out1_info);
            }
        }
        push_pair(self.sliced_set, &out0_info);
        let writes: Vec<_> = writes
            .iter()
            .map(|(set, binding, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(*set)
                    .dst_binding(*binding)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(info))
            })
            .collect();
        unsafe { self.owner.device().update_descriptor_sets(&writes, &[]) };
        self.neural = Some(net);
        self.neural_valid = None;
        self.neural_pending = None;
        self.nn_in_matches_held = false;
        Ok(())
    }
    /// Selects source color and texture preservation for the 1x anime network.
    /// Call before preparing the first frame.
    pub fn preserve_anime_source_detail(&mut self) {
        self.params[ANIME_SOURCE_DETAIL] = u32::from(self.plan.neural() && !self.plan.neural_2x());
    }
    /// Steps of the attached network (0 without one).
    pub fn neural_steps(&self) -> usize {
        self.neural.as_ref().map_or(0, |n| n.steps())
    }
    fn source_id(&self) -> u64 {
        u64::from(self.params[11]) | (u64::from(self.params[12]) << 32)
    }
    /// True when the network's output already holds this source frame (a held or paused frame).
    pub fn neural_holds_frame(&self) -> bool {
        self.neural_valid == Some(self.source_id())
    }

    /// Records `neural_pre` + full network run for non-sliced or cold-start draws, skipping
    /// `rpv-nn` execution via conditional indirect dispatch when `mark_valid` is true and the
    /// input tensor is bit-identical to the prior run (`histogram[256u] == 0`).
    unsafe fn record_full_neural(&mut self, cb: vk::CommandBuffer, mark_valid: bool) -> Result<()> {
        if self.neural_holds_frame() {
            return Ok(());
        }
        if self.neural.is_none() {
            return Err(Error::Invalid("neural stage without a network"));
        }
        let id = self.source_id();
        let can_skip = mark_valid
            && self.neural_valid.is_some()
            && self.nn_in_matches_held
            && self.neural.as_ref().is_some_and(|n| n.preserves_input());
        self.nn_in_matches_held = false;
        let extent = self.plan.settings.source.extent;
        if can_skip {
            let d = self.owner.device();
            unsafe {
                compute_to_transfer(d, cb);
                d.cmd_fill_buffer(cb, self.buffers[3].handle, 256 * 4, 4, 0);
                transfer_to_compute(d, cb);
            }
        }
        unsafe { self.stage(cb, 15, extent) };
        let steps = self.neural_steps();
        let net = self
            .neural
            .as_mut()
            .ok_or(Error::Invalid("neural stage without a network"))?;
        if can_skip {
            if !unsafe { net.record_if_nonzero(cb, 0..steps)? } {
                unsafe { net.record(cb, 0..steps)? };
            }
        } else {
            unsafe { net.record(cb, 0..steps)? };
        }
        if mark_valid {
            self.neural_pending = Some(id);
        }
        self.nn_in_matches_held = net.preserves_input();
        Ok(())
    }
    unsafe fn neural_output(&self, cb: vk::CommandBuffer) {
        let [w, h] = self.plan.settings.source.extent;
        unsafe { self.stage(cb, 16, [w.div_ceil(2), h]) };
    }
    /// Call after the command buffer that recorded the network was submitted: its output now
    /// stands for the frame, and the next recording of the same frame skips the network.
    pub fn neural_committed(&mut self) {
        if let Some(id) = self.neural_pending.take() {
            self.neural_valid = Some(id);
        }
    }
    /// A device-local storage buffer, counted in the budget.
    fn device_buffer(&mut self, size: u64) -> Result<()> {
        let size = size.max(4).next_multiple_of(4);
        if size > u64::from(self.owner.limits().max_storage_buffer_range) {
            return Err(Error::Invalid("production storage buffer limit"));
        }
        let d = self.owner.device();
        let handle = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }?;
        self.buffers.push(Buffer {
            owns_memory: true,
            handle,
            memory: vk::DeviceMemory::null(),
            size,
            memory_type: u32::MAX,
            mapped: std::ptr::null_mut(),
        });
        let req = unsafe { d.get_buffer_memory_requirements(handle) };
        self.reserve(req.size)?;
        let ty = self.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        let owner = self.owner.clone();
        let d = owner.device();
        let memory = unsafe {
            d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )?
        };
        let b = self.buffers.last_mut().unwrap();
        b.memory = memory;
        b.memory_type = ty;
        unsafe { d.bind_buffer_memory(handle, memory, 0) }?;
        Ok(())
    }
    /// Lets the network run in slices over several refreshes for the frame after the one on
    /// screen (`sliced_begin`, `sliced_record`), keeping the finished output of the frame on
    /// screen in a buffer of its own (`sliced_adopt`, zero-copy ping-pong when paired outputs exist).
    /// Call once after `attach_neural`.
    pub fn enable_slicing(&mut self) -> Result<()> {
        let Some(net) = &self.neural else {
            return Err(Error::Invalid("slicing without a network"));
        };
        let [w, h] = self.plan.settings.source.extent;
        let scale = if self.plan.neural_2x() { 2 } else { 1 };
        let bytes = if net.luma_only() {
            (u64::from(w) * u64::from(h)).div_ceil(4) * 16
        } else {
            16 * u64::from(w * scale) * u64::from(h * scale)
        };
        let input = (net.input().0, 16 * u64::from(w) * u64::from(h));
        let ping_pong = net.output_pair().is_some();
        self.buffer(self.upload_capacity.max(4))?;
        let upload = self.buffers.len() - 1;
        let hold = if ping_pong {
            usize::MAX
        } else {
            self.device_buffer(bytes)?;
            self.buffers.len() - 1
        };
        self.buffer(240 * 4)?;
        let slice_params = self.buffers.len() - 1;
        self.write_words(slice_params, &self.params[..240])?;
        let input_info = vk::DescriptorBufferInfo::default()
            .buffer(input.0)
            .range(input.1);
        let dummy = self.images[0].view;
        self.write_set(
            15,
            self.sliced_set,
            SourceViews {
                views: [dummy; 3],
                layout: vk::ImageLayout::GENERAL,
            },
            upload,
            slice_params,
        );
        if ping_pong {
            let out0_info = vk::DescriptorBufferInfo::default()
                .buffer(self.neural.as_ref().unwrap().output_pair().unwrap()[0].0)
                .range(bytes);
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(self.sliced_set)
                    .dst_binding(11)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&input_info)),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.sliced_set)
                    .dst_binding(12)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&out0_info)),
            ];
            unsafe { self.owner.device().update_descriptor_sets(&writes, &[]) };
            self.neural.as_mut().unwrap().set_output_slot(0);
        } else {
            let hold_info = vk::DescriptorBufferInfo::default()
                .buffer(self.buffers[hold].handle)
                .range(bytes);
            let mut writes = Vec::with_capacity(PIPELINE_SLOTS * 5 + 2);
            for slot in 0..PIPELINE_SLOTS {
                for set in (14..17)
                    .chain(self.plan.neural_2x().then_some(DIRECT_ENCODE_2X))
                    .chain(
                        self.plan
                            .fuse_2x_scale_h()
                            .then_some(NEURAL_CONVERT_SCALE_H),
                    )
                {
                    writes.push((self.sets[slot][set], 12, &hold_info));
                }
            }
            writes.push((self.sliced_set, 12, &hold_info));
            writes.push((self.sliced_set, 11, &input_info));
            let writes: Vec<_> = writes
                .into_iter()
                .map(|(set, binding, info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(binding)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(std::slice::from_ref(info))
                })
                .collect();
            unsafe { self.owner.device().update_descriptor_sets(&writes, &[]) };
        }
        self.sliced = Some(Sliced {
            hold,
            upload,
            params: slice_params,
            needs_work_image_layout: false,
            hold_id: None,
            bypass: false,
            ping_pong,
            hold_slot: 0,
            dup_check_pending: false,
            dup_reused: false,
        });
        Ok(())
    }
    pub fn is_sliced(&self) -> bool {
        self.sliced.is_some()
    }
    pub fn sliced_is_ping_pong(&self) -> bool {
        self.sliced.as_ref().is_some_and(|s| s.ping_pong)
    }
    /// The network output held for the frame on screen is that of source frame `id`.
    pub fn sliced_holds(&self, id: u64) -> bool {
        self.sliced.as_ref().is_some_and(|s| s.hold_id == Some(id))
    }
    /// The next picture recorded is made whole by the network (1x or 2x): no output is held (an
    /// open or a seek). The 1x picture only when shown with the network (`sliced_show(true)`).
    pub fn sliced_makes_whole(&self) -> bool {
        self.sliced.as_ref().is_some_and(|s| s.hold_id.is_none())
    }
    /// Forgets the held output (a seek, a resize, a change of the key).
    pub fn sliced_reset(&mut self) {
        self.nn_in_matches_held = false;
        if let Some(s) = &mut self.sliced {
            s.hold_id = None;
            s.bypass = false;
            s.dup_check_pending = false;
            s.dup_reused = false;
        }
    }
    /// Whether the frame drawn next gets the network (its output is held or adopted at the start
    /// of the command buffer) or the classic stages. Call after `prepare_frame` and `set_grain`.
    pub fn sliced_show(&mut self, network: bool) -> Result<()> {
        let Some(s) = &mut self.sliced else {
            return Err(Error::Invalid("slicing not enabled"));
        };
        s.bypass = !network;
        self.restore_flags();
        self.compression_override();
        self.publish_params()
    }
    /// Puts the next frame's planes where the first slice reads them: CPU bytes are copied once
    /// into the next frame's upload, GPU views are bound to the slicing set. Completed readers
    /// only, as for `prepare_frame`.
    /// # Safety
    /// As `prepare_frame`; GPU views stay alive until the first slice has completed.
    pub unsafe fn sliced_begin(&mut self, input: Input<'_>) -> Result<()> {
        let Some((upload, params_buf)) = self.sliced.as_ref().map(|s| (s.upload, s.params)) else {
            return Err(Error::Invalid("slicing not enabled"));
        };
        let dummy = self.images[0].view;
        let mut slice_params = [0u32; 240];
        slice_params[..10].copy_from_slice(&self.params[..10]);
        slice_params[239] = self.params[239];
        let source = match input {
            Input::Gpu(views) => {
                if views.views.iter().any(|v| *v == vk::ImageView::null()) {
                    return Err(Error::Invalid("production source views/layout"));
                }
                slice_params[10] = 0;
                views
            }
            Input::Cpu(bytes) => {
                let words = self.cpu_upload_words(bytes.len() as u64)?;
                slice_params[20..30].copy_from_slice(&words);
                slice_params[10] = 1;
                self.write(upload, bytes)?;
                SourceViews {
                    views: [dummy; 3],
                    layout: vk::ImageLayout::GENERAL,
                }
            }
            Input::CpuMapped(_) => {
                return Err(Error::Invalid("slicing uses Input::Cpu or Input::Gpu"));
            }
            Input::Retained => return Err(Error::Invalid("slicing needs the next frame")),
        };
        self.write_words(params_buf, &slice_params)?;
        self.write_set(15, self.sliced_set, source, upload, params_buf);
        Ok(())
    }
    /// Schedules the work-image transition for the first slice of a new pipeline.
    /// Call after enabling slicing when the slice will be submitted before the first video draw.
    pub fn sliced_start_before_first_draw(&mut self) {
        if let Some(s) = &mut self.sliced {
            s.needs_work_image_layout = true;
        }
    }
    /// Records one slice of the network for the next frame; the first also converts its planes
    /// into the network input. Record it after the frame's own stages, or in a command buffer of
    /// its own submitted after theirs (the barriers here order it against everything submitted
    /// before, in the same queue): it reads and writes only the network's own buffers and, with
    /// the first slice, the parameters and the next frame's planes, never the held output. The
    /// parameters must not be rewritten until the first slice has completed. A first slice scheduled
    /// by [`Self::sliced_start_before_first_draw`] transitions the work image in this command buffer.
    /// Call [`Self::sliced_first_submitted`] after the queue accepts that command buffer.
    /// # Safety
    /// As `record_video`. When recording the transition scheduled by
    /// [`Self::sliced_start_before_first_draw`], the work image must have no earlier submitted use.
    pub unsafe fn sliced_record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: std::ops::Range<usize>,
        first: bool,
    ) -> Result<()> {
        let can_skip = if first {
            let (Some(s), Some(net)) = (&mut self.sliced, &self.neural) else {
                return Err(Error::Invalid("neural stage without a network"));
            };
            let skip = self.nn_in_matches_held && net.preserves_input() && s.hold_id.is_some();
            s.dup_check_pending = skip;
            s.dup_reused = false;
            self.nn_in_matches_held = false;
            if s.needs_work_image_layout {
                // Pass 15's descriptors include image 0 even when the source planes are GPU images.
                unsafe {
                    image_barrier(
                        self.owner.device(),
                        cb,
                        self.images[0].handle,
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::GENERAL,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                        vk::PipelineStageFlags2::COMPUTE_SHADER,
                        vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE,
                    );
                }
            }
            skip
        } else {
            self.sliced.as_ref().is_some_and(|s| s.dup_check_pending)
        };
        if first {
            if can_skip {
                let d = self.owner.device();
                unsafe {
                    compute_to_transfer(d, cb);
                    d.cmd_fill_buffer(cb, self.buffers[3].handle, 256 * 4, 4, 0);
                    transfer_to_compute(d, cb);
                }
            }
            let extent = self.plan.settings.source.extent;
            unsafe { self.stage_with(cb, 15, self.sliced_set, extent) };
            if can_skip {
                unsafe { host_read_barrier(self.owner.device(), cb) };
            }
        }
        let net = self
            .neural
            .as_mut()
            .ok_or(Error::Invalid("neural stage without a network"))?;
        if can_skip {
            if !unsafe { net.record_if_nonzero(cb, steps.clone())? } {
                unsafe { net.record(cb, steps)? };
            }
            Ok(())
        } else {
            unsafe { net.record(cb, steps) }
        }
    }
    /// Commits the work-image transition after the queue has accepted the first slice.
    pub fn sliced_first_submitted(&mut self) {
        if let Some(s) = &mut self.sliced {
            s.needs_work_image_layout = false;
        }
    }
    /// Checks after the first slice's fence completes whether the input tensor was 100%
    /// bit-identical to the held frame. When `true`, remaining slices for this frame are skipped
    /// and `sliced_adopt` reuses the already-finished output with zero compute and zero copy.
    pub fn sliced_finish_first_slice(&mut self) -> bool {
        let Some(s) = &mut self.sliced else {
            return false;
        };
        if !s.dup_check_pending {
            return false;
        }
        s.dup_check_pending = false;
        let b = &self.buffers[3];
        let diff = if !b.mapped.is_null() {
            unsafe { *b.mapped.cast::<u32>().add(256) }
        } else {
            let d = self.owner.device();
            unsafe {
                match d.map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty()) {
                    Ok(p) => {
                        let v = *p.cast::<u32>().add(256);
                        d.unmap_memory(b.memory);
                        v
                    }
                    Err(_) => 1,
                }
            }
        };
        if diff == 0 {
            s.dup_reused = true;
            self.nn_in_matches_held = true;
            true
        } else {
            false
        }
    }
    /// Adopts the finished network output for frame `id` about to be drawn (`hold` copy on legacy
    /// networks, zero-copy ping-pong slot swap when paired outputs are present, or no-op reuse on
    /// bit-exact duplicates). Record at the start of the command buffer before reading the output.
    /// # Safety
    /// As `record_video`.
    pub unsafe fn sliced_adopt(&mut self, cb: vk::CommandBuffer, id: u64) -> Result<()> {
        let _ = self.sliced_finish_first_slice();
        let (Some(s), Some(net)) = (&mut self.sliced, &mut self.neural) else {
            return Err(Error::Invalid("slicing not enabled"));
        };
        if s.dup_reused {
            s.dup_reused = false;
            s.hold_id = Some(id);
            s.bypass = false;
            self.nn_in_matches_held = true;
            return Ok(());
        }
        if s.ping_pong {
            let finished = net.output_slot();
            s.hold_slot = finished;
            net.set_output_slot(1 - finished);
            s.hold_id = Some(id);
            s.bypass = false;
            self.nn_in_matches_held = net.preserves_input();
            return Ok(());
        }
        let hold = &self.buffers[s.hold];
        unsafe {
            let d = self.owner.device();
            compute_to_transfer(d, cb);
            d.cmd_copy_buffer(
                cb,
                net.output().0,
                hold.handle,
                &[vk::BufferCopy::default().size(hold.size)],
            );
            transfer_to_compute(d, cb);
        }
        s.hold_id = Some(id);
        s.bypass = false;
        self.nn_in_matches_held = net.preserves_input();
        Ok(())
    }
    /// Adopts the completed ping-pong neural output for `id` without recording GPU commands.
    /// Returns `false` if slicing is disabled or not in ping-pong mode.
    pub fn sliced_adopt_ready(&mut self, id: u64) -> bool {
        let _ = self.sliced_finish_first_slice();
        let (Some(s), Some(net)) = (&mut self.sliced, &mut self.neural) else {
            return false;
        };
        if !s.ping_pong {
            return false;
        }
        let finished = net.output_slot();
        s.hold_slot = finished;
        net.set_output_slot(1 - finished);
        s.hold_id = Some(id);
        s.bypass = false;
        self.nn_in_matches_held = net.preserves_input();
        true
    }
    /// Set a straight-alpha, target-linear constant overlay for the oracle.
    /// # Safety
    /// All prior uniform readers have completed, as for `prepare`.
    pub unsafe fn set_overlay(&mut self, rgba: [f32; 4]) -> Result<()> {
        self.owner.check()?;
        if rgba[..3]
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=10000.0).contains(v))
            || !rgba[3].is_finite()
            || !(0.0..=1.0).contains(&rgba[3])
        {
            return Err(Error::Invalid("production linear overlay"));
        }
        self.shaders.ensure_overlay()?;
        self.params[35..39].copy_from_slice(&rgba.map(f32::to_bits));
        self.publish_params()
    }
    /// # Safety
    /// Same recording/lifetime contract as `record_video`; overlay was validated
    /// by `set_overlay` and the retained target-linear image is in GENERAL.
    pub unsafe fn record_overlay(&self, cb: vk::CommandBuffer) -> Result<()> {
        self.owner.check()?;
        if self.shaders.pipeline_for(5) == vk::Pipeline::null() {
            return Err(Error::Invalid("production linear overlay not prepared"));
        }
        unsafe {
            self.stage(cb, 5, self.plan.settings.canvas);
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    /// Update the dither seed pushed via push constants (`dither_lo`, `dither_hi`) with zero
    /// buffer update or transfer barrier.
    /// # Safety
    /// `cb` is recording on the compute/graphics queue.
    pub unsafe fn record_dither_id(&mut self, _cb: vk::CommandBuffer, id: u64) -> Result<()> {
        self.owner.check()?;
        self.dither_id = id;
        Ok(())
    }
    /// Move the picture by `shift` source pixels inside the scaler (the camera lock), inline on
    /// the command buffer like [`Self::record_dither_id`]; it holds until the next call. Only the
    /// scaler moves: subtitles and overlays are drawn after it. `false` when the move asks for an
    /// axis the scaler does not resample (the picture at its own size there): it stays as drawn.
    /// # Safety
    /// Same as [`Self::record_dither_id`].
    pub unsafe fn record_shift(&mut self, cb: vk::CommandBuffer, shift: [f32; 2]) -> Result<bool> {
        if !shift.iter().all(|v| v.is_finite()) {
            return Err(Error::Invalid("lock shift"));
        }
        let scaler = self.plan.scaler_source();
        let visible = self.plan.settings().source.visible;
        // The scaler samples where the picture comes from: against the move, in its input pixels.
        // `+ 0.0` turns -0 into 0: no shift keeps the tables drawn for it.
        let at = |i: usize| (-shift[i] * scaler[i] as f32 / visible[i] as f32 + 0.0).to_bits();
        let words = [at(0), at(1)];
        let output = self.plan.settings().output;
        let moved =
            self.plan.polar_scale() || (0..2).all(|i| scaler[i] != output[i] || shift[i] == 0.0);
        if !(self.params[LOCK_SHIFT..LOCK_SHIFT + 2] == words
            && self.slot_params_shadow[self.slot].get(LOCK_SHIFT..LOCK_SHIFT + 2) == Some(&words))
        {
            unsafe { self.record_words(cb, LOCK_SHIFT, words)? };
        }
        // The separable scaler takes the move in its weights: redraw changed axis tables only.
        if self.plan.polar_scale() || self.params[LOCK_TABLES..LOCK_TABLES + 2] == words {
            return Ok(moved);
        }
        for (i, &word) in words.iter().enumerate() {
            if scaler[i] == output[i] || self.params[LOCK_TABLES + i] == word {
                continue;
            }
            let shift_px = f64::from(f32::from_bits(word));
            self.plan
                .write_scale_table(i, shift_px, &mut self.shift_table, &mut self.shift_low)?;
            if self.shift_table.len() > self.plan.scale_room(i)? {
                return Err(Error::Invalid("lock shift table"));
            }
            let start = self.params[32 + i] as u64 * 4;
            unsafe { self.record_update(cb, 1, start, words_as_le_bytes(&self.shift_table)) };
        }
        self.params[LOCK_TABLES..LOCK_TABLES + 2].copy_from_slice(&words);
        Ok(moved)
    }
    /// The command buffer that recorded [`Self::record_shift`] was abandoned: its tables never
    /// reached the GPU, so the next shift uploads them whatever it is.
    pub fn forget_shift(&mut self) {
        // NaN bits: never the words of a finite shift.
        self.params[LOCK_TABLES..LOCK_TABLES + 2].fill(u32::MAX);
        for shadow in &mut self.slot_params_shadow {
            if shadow.len() >= LOCK_SHIFT + 2 {
                shadow[LOCK_SHIFT..LOCK_SHIFT + 2].fill(u32::MAX);
            }
        }
    }
    unsafe fn record_words(
        &mut self,
        cb: vk::CommandBuffer,
        at: usize,
        words: [u32; 2],
    ) -> Result<()> {
        self.owner.check()?;
        self.params[at..at + 2].copy_from_slice(&words);
        let buf = self.active_params_buf();
        for s in 0..PIPELINE_SLOTS {
            if self.params_buffers[s] == buf && self.slot_params_shadow[s].len() >= at + 2 {
                self.slot_params_shadow[s][at..at + 2].copy_from_slice(&words);
            }
        }
        unsafe { self.record_update(cb, buf, (at * 4) as u64, words_as_le_bytes(&words)) };
        Ok(())
    }
    /// Writes `bytes` at `offset` of buffer `index` inline on `cb`, between the reads before and
    /// the compute reads after.
    unsafe fn record_update(&self, cb: vk::CommandBuffer, index: usize, offset: u64, bytes: &[u8]) {
        let d = self.owner.device();
        unsafe {
            let before = [vk::MemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(
                    vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::TRANSFER_WRITE,
                )
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&before));
            // At most 65536 bytes per update.
            for (k, chunk) in bytes.chunks(65536).enumerate() {
                let at = offset + (k * 65536) as u64;
                d.cmd_update_buffer(cb, self.buffers[index].handle, at, chunk);
            }
            let after = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_READ)];
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&after));
        }
    }
    /// Record the final transfer/quantization after target-linear overlays.
    /// # Safety
    /// Same lifetime/command-buffer requirements as `record_video`. The float image
    /// must be in GENERAL; preceding overlay writes are ordered by the barrier.
    pub unsafe fn record_encode(&self, cb: vk::CommandBuffer) -> Result<()> {
        self.owner.check()?;
        unsafe {
            self.encoded_barrier(cb);
            self.stage(cb, 4, self.plan.settings.canvas);
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    /// Record the final transfer/quantization directly from a cached `GENERAL` linear `ImageView`
    /// (bypassing `linear` image copy when no OSD/subtitle overlay runs on top).
    /// # Safety
    /// Same requirements as `record_encode`; `linear_view` must remain valid until submission completes.
    pub unsafe fn record_encode_from(
        &mut self,
        cb: vk::CommandBuffer,
        linear_view: vk::ImageView,
    ) -> Result<()> {
        self.owner.check()?;
        let own_linear = self.images[self.plan.linear_index].view;
        let info_linear = vk::DescriptorImageInfo::default()
            .image_view(linear_view)
            .image_layout(vk::ImageLayout::GENERAL);
        let info_ab = vk::DescriptorImageInfo::default()
            .image_view(own_linear)
            .image_layout(vk::ImageLayout::GENERAL);
        let mut writes = [vk::WriteDescriptorSet::default(); 2];
        let mut n = 0usize;
        if self.encode_views[self.slot] != linear_view {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_linear));
            n += 1;
            self.encode_views[self.slot] = linear_view;
        }
        if self.encode_ab_views[self.slot] != vk::ImageView::null() {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_ab));
            n += 1;
            self.encode_ab_views[self.slot] = vk::ImageView::null();
        }
        if n > 0 {
            unsafe {
                self.owner
                    .device()
                    .update_descriptor_sets(&writes[..n], &[])
            };
        }
        unsafe {
            self.encoded_barrier(cb);
            self.stage_with(
                cb,
                4,
                self.encode_sets[self.slot],
                self.plan.settings.canvas,
            );
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    fn encode_steady_mix_words(mix: SteadyMix) -> Result<([u32; 2], [u32; 2])> {
        if !mix.weight_b.is_finite() || !mix.v_eff_px.iter().all(|v| v.is_finite()) {
            return Err(Error::Invalid("steady mix params"));
        }
        let w_lo = [
            mix.weight_b.clamp(0.0, 1.0).to_bits(),
            (mix.v_eff_px[0] + 0.0).to_bits(),
        ];
        let w_hi = [(mix.v_eff_px[1] + 0.0).to_bits(), u32::from(mix.pan_align)];
        Ok((w_lo, w_hi))
    }
    unsafe fn record_steady_mix_params(
        &mut self,
        cb: vk::CommandBuffer,
        mix: SteadyMix,
    ) -> Result<()> {
        let (w_lo, w_hi) = Self::encode_steady_mix_words(mix)?;
        if !(self.params[STEADY_MIX..STEADY_MIX + 2] == w_lo
            && self.slot_params_shadow[self.slot].get(STEADY_MIX..STEADY_MIX + 2) == Some(&w_lo))
        {
            unsafe { self.record_words(cb, STEADY_MIX, w_lo)? };
        }
        if !(self.params[STEADY_MIX + 2..STEADY_MIX + 4] == w_hi
            && self.slot_params_shadow[self.slot].get(STEADY_MIX + 2..STEADY_MIX + 4)
                == Some(&w_hi))
        {
            unsafe { self.record_words(cb, STEADY_MIX + 2, w_hi)? };
        }
        Ok(())
    }
    /// Blends cached linear canvases `view_a` (binding 4) and `view_b` (binding 1) into this
    /// pipeline's own linear target (`mode 28u`) so OSD/subtitles can draw on top before encode.
    /// # Safety
    /// Both views must be in `GENERAL` layout and stay valid until submission completes.
    pub unsafe fn record_linear_mix(
        &mut self,
        cb: vk::CommandBuffer,
        view_a: vk::ImageView,
        view_b: vk::ImageView,
        mix: SteadyMix,
    ) -> Result<()> {
        self.owner.check()?;
        self.shaders.ensure_steady_mix()?;
        unsafe { self.record_steady_mix_params(cb, mix)? };
        let info_a = vk::DescriptorImageInfo::default()
            .image_view(view_a)
            .image_layout(vk::ImageLayout::GENERAL);
        let info_b = vk::DescriptorImageInfo::default()
            .image_view(view_b)
            .image_layout(vk::ImageLayout::GENERAL);
        let mut writes = [vk::WriteDescriptorSet::default(); 2];
        let mut n = 0usize;
        if self.mix_linear_views[self.slot].0 != view_a {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.mix_linear_sets[self.slot])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_a));
            n += 1;
            self.mix_linear_views[self.slot].0 = view_a;
        }
        if self.mix_linear_views[self.slot].1 != view_b {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.mix_linear_sets[self.slot])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_b));
            n += 1;
            self.mix_linear_views[self.slot].1 = view_b;
        }
        if n > 0 {
            unsafe {
                self.owner
                    .device()
                    .update_descriptor_sets(&writes[..n], &[])
            };
        }
        unsafe {
            image_barrier(
                self.owner.device(),
                cb,
                self.linear().0,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_WRITE,
            );
            self.stage_with(
                cb,
                STEADY_MIX_LINEAR as u32,
                self.mix_linear_sets[self.slot],
                self.plan.settings.canvas,
            );
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    /// Blends cached linear canvases `view_a` (binding 4) and `view_b` (binding 1) directly into
    /// the encoded swapchain-ready output (`mode 29u`), fusing blend + transfer + dither.
    /// # Safety
    /// Both views must be in `GENERAL` layout and stay valid until submission completes.
    pub unsafe fn record_encode_mix(
        &mut self,
        cb: vk::CommandBuffer,
        view_a: vk::ImageView,
        view_b: vk::ImageView,
        mix: SteadyMix,
    ) -> Result<()> {
        self.owner.check()?;
        self.shaders.ensure_steady_mix()?;
        unsafe { self.record_steady_mix_params(cb, mix)? };
        let info_a = vk::DescriptorImageInfo::default()
            .image_view(view_a)
            .image_layout(vk::ImageLayout::GENERAL);
        let info_b = vk::DescriptorImageInfo::default()
            .image_view(view_b)
            .image_layout(vk::ImageLayout::GENERAL);
        let mut writes = [vk::WriteDescriptorSet::default(); 2];
        let mut n = 0usize;
        if self.encode_views[self.slot] != view_a {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_a));
            n += 1;
            self.encode_views[self.slot] = view_a;
        }
        if self.encode_ab_views[self.slot] != view_b {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_b));
            n += 1;
            self.encode_ab_views[self.slot] = view_b;
        }
        if n > 0 {
            unsafe {
                self.owner
                    .device()
                    .update_descriptor_sets(&writes[..n], &[])
            };
        }
        unsafe {
            self.encoded_barrier(cb);
            self.stage_with(
                cb,
                STEADY_MIX_ENCODE as u32,
                self.encode_sets[self.slot],
                self.plan.settings.canvas,
            );
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    /// Record the final transfer/quantization splitting vertically at `split_x_px`:
    /// `at.x < split_x_px` samples `baseline_view` (binding 1), `at.x >= split_x_px` samples
    /// `restored_view` (binding 4). Both share identical color encoding, dithering and quantization.
    /// # Safety
    /// Both views must be in `GENERAL` layout and stay valid until submission completes.
    pub unsafe fn record_encode_ab(
        &mut self,
        cb: vk::CommandBuffer,
        restored_view: vk::ImageView,
        baseline_view: vk::ImageView,
        split_x_px: u32,
    ) -> Result<()> {
        self.owner.check()?;
        let info_restored = vk::DescriptorImageInfo::default()
            .image_view(restored_view)
            .image_layout(vk::ImageLayout::GENERAL);
        let info_baseline = vk::DescriptorImageInfo::default()
            .image_view(baseline_view)
            .image_layout(vk::ImageLayout::GENERAL);
        let mut writes = [vk::WriteDescriptorSet::default(); 2];
        let mut n = 0usize;
        if self.encode_views[self.slot] != restored_view {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_restored));
            n += 1;
            self.encode_views[self.slot] = restored_view;
        }
        if self.encode_ab_views[self.slot] != baseline_view {
            writes[n] = vk::WriteDescriptorSet::default()
                .dst_set(self.encode_sets[self.slot])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(std::slice::from_ref(&info_baseline));
            n += 1;
            self.encode_ab_views[self.slot] = baseline_view;
        }
        if n > 0 {
            unsafe {
                self.owner
                    .device()
                    .update_descriptor_sets(&writes[..n], &[])
            };
        }
        let canvas = self.plan.settings.canvas;
        let pad = split_x_px.min(canvas[0]).saturating_add(1);
        unsafe {
            self.encoded_barrier(cb);
            self.stage_with_pad(cb, 4, self.encode_sets[self.slot], canvas, pad);
            compute_to_external(self.owner.device(), cb);
        }
        Ok(())
    }
    /// Supply source-time delta, not display-refresh time. Reset on seek/new file.
    /// # Safety
    /// All prior readers of the uniform buffer have completed.
    pub unsafe fn set_timing(&mut self, delta_seconds: f64, reset: bool) -> Result<()> {
        self.owner.check()?;
        if !delta_seconds.is_finite() || !(0.0..=86400.0).contains(&delta_seconds) {
            return Err(Error::Invalid("production peak time"));
        }
        self.params[51] = u32::from(reset);
        self.params[52] = (delta_seconds as f32).to_bits();
        self.publish_params()
    }
    /// Read only after completion of all commands that could write the histogram.
    /// This copies 1KiB of counters, never image pixels, and performs no GPU wait.
    /// # Safety
    /// Caller owns the queue admission and has completed the histogram's fence.
    pub unsafe fn histogram(&self) -> Result<[u32; 256]> {
        self.owner.check()?;
        if !self.plan.settings.measure_peak {
            return Err(Error::Invalid("peak measurement disabled"));
        }
        let b = &self.buffers[3];
        let mut bins = [0u32; 256];
        if !b.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(b.mapped.cast::<u32>(), bins.as_mut_ptr(), 256);
            }
            return Ok(bins);
        }
        let d = self.owner.device();
        unsafe {
            let p = d.map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(p.cast(), bins.as_mut_ptr(), 256);
            d.unmap_memory(b.memory);
        }
        Ok(bins)
    }
    /// Read the completed source peak for oracle/telemetry only; no wait is inserted.
    /// # Safety
    /// Same completion requirements as `histogram`.
    pub unsafe fn peak(&self) -> Result<[f32; 2]> {
        self.owner.check()?;
        if !self.plan.settings.measure_peak {
            return Err(Error::Invalid("peak measurement disabled"));
        }
        let b = &self.buffers[4];
        let mut values = [0u32; 2];
        if !b.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    b.mapped.cast::<u32>().add(3),
                    values.as_mut_ptr(),
                    2,
                );
            }
            return Ok(values.map(f32::from_bits));
        }
        let d = self.owner.device();
        unsafe {
            let p = d.map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(p.cast::<u32>().add(3), values.as_mut_ptr(), 2);
            d.unmap_memory(b.memory);
        }
        Ok(values.map(f32::from_bits))
    }
    unsafe fn encoded_barrier(&self, cb: vk::CommandBuffer) {
        unsafe {
            image_barrier(
                self.owner.device(),
                cb,
                self.encoded().0,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::TRANSFER | vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_WRITE,
            );
        }
    }
    unsafe fn encoded_barrier_and_clear(&self, cb: vk::CommandBuffer) {
        if !self.plan.has_margins() {
            unsafe { self.encoded_barrier(cb) };
            return;
        }
        let d = self.owner.device();
        unsafe {
            image_barrier(
                d,
                cb,
                self.encoded().0,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::TRANSFER | vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_WRITE,
            );
            d.cmd_clear_color_image(
                cb,
                self.encoded().0,
                vk::ImageLayout::GENERAL,
                &vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                },
                &[range()],
            );
            transfer_to_compute(d, cb);
        }
    }
    unsafe fn entry_barrier(&self, cb: vk::CommandBuffer) {
        // Every full redraw discards intermediate working images while leaving `encoded` untouched
        // until an encode pass writes it, preserving valid swapchain-ready contents when skipped.
        let d = self.owner.device();
        let mut stack = [vk::ImageMemoryBarrier2::default(); 8];
        let mut heap = Vec::new();
        let internal = &self.images[..self.images.len().saturating_sub(1)];
        let fill = |i: &Image| {
            vk::ImageMemoryBarrier2::default()
                .image(i.handle)
                .subresource_range(range())
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(
                    vk::AccessFlags2::SHADER_WRITE
                        | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE
                        | vk::AccessFlags2::TRANSFER_WRITE,
                )
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .dst_access_mask(
                    vk::AccessFlags2::SHADER_READ
                        | vk::AccessFlags2::SHADER_WRITE
                        | vk::AccessFlags2::TRANSFER_READ
                        | vk::AccessFlags2::TRANSFER_WRITE,
                )
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        };
        let images: &[vk::ImageMemoryBarrier2<'_>] = if internal.len() <= stack.len() {
            for (dst, src) in stack.iter_mut().zip(internal) {
                *dst = fill(src);
            }
            &stack[..internal.len()]
        } else {
            heap.extend(internal.iter().map(fill));
            &heap
        };
        let mem = [vk::MemoryBarrier2::default()
            .src_stage_mask(
                vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
            )
            .src_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(
                vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
            )
            .dst_access_mask(
                vk::AccessFlags2::SHADER_READ
                    | vk::AccessFlags2::SHADER_WRITE
                    | vk::AccessFlags2::TRANSFER_READ
                    | vk::AccessFlags2::TRANSFER_WRITE,
            )];
        unsafe {
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default()
                    .memory_barriers(&mem)
                    .image_memory_barriers(images),
            );
        }
    }
    unsafe fn clear_canvas(&self, cb: vk::CommandBuffer) {
        unsafe { self.clear_canvas_and_histogram(cb, false) };
    }
    unsafe fn clear_histogram(&self, cb: vk::CommandBuffer) {
        unsafe {
            let d = self.owner.device();
            compute_to_transfer(d, cb);
            d.cmd_fill_buffer(cb, self.buffers[3].handle, 0, 256 * 4, 0);
            transfer_to_compute(d, cb);
        }
    }
    unsafe fn clear_canvas_and_histogram(&self, cb: vk::CommandBuffer, clear_hist: bool) {
        let margins = self.plan.has_margins();
        if !margins && !clear_hist {
            return;
        }
        unsafe {
            let d = self.owner.device();
            compute_to_transfer(d, cb);
            if margins {
                d.cmd_clear_color_image(
                    cb,
                    self.linear().0,
                    vk::ImageLayout::GENERAL,
                    &vk::ClearColorValue {
                        float32: [
                            self.plan.settings.target.black_nits as f32,
                            self.plan.settings.target.black_nits as f32,
                            self.plan.settings.target.black_nits as f32,
                            1.0,
                        ],
                    },
                    &[range()],
                );
            }
            if clear_hist {
                d.cmd_fill_buffer(cb, self.buffers[3].handle, 0, 256 * 4, 0);
            }
            transfer_to_compute(d, cb);
        }
    }
    unsafe fn stamp(&self, cb: vk::CommandBuffer, queries: Option<vk::QueryPool>, index: u32) {
        if let Some(pool) = queries {
            unsafe {
                self.owner.device().cmd_write_timestamp2(
                    cb,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    pool,
                    index,
                );
            }
        }
    }
    unsafe fn stage(&self, cb: vk::CommandBuffer, mode: u32, extent: [u32; 2]) {
        let set = if self
            .sliced
            .as_ref()
            .is_some_and(|s| s.ping_pong && s.hold_slot == 1)
            && let Some(idx) = neural_hold1_index(mode as usize)
        {
            self.nn_hold1_sets[self.slot][idx]
        } else {
            self.sets[self.slot][mode as usize]
        };
        unsafe { self.stage_with(cb, mode, set, extent) }
    }
    unsafe fn stage_with(
        &self,
        cb: vk::CommandBuffer,
        mode: u32,
        set: vk::DescriptorSet,
        extent: [u32; 2],
    ) {
        unsafe { self.stage_with_pad(cb, mode, set, extent, 0) }
    }
    unsafe fn stage_with_pad(
        &self,
        cb: vk::CommandBuffer,
        mode: u32,
        set: vk::DescriptorSet,
        extent: [u32; 2],
        pad: u32,
    ) {
        unsafe {
            let d = self.owner.device();
            compute_barrier(d, cb);
            let guided = self.params.get(837).is_some_and(|v| *v != 0);
            let pipeline_index = match (mode, guided) {
                (0, true) => GUIDED_CONVERSION,
                (22, true) => GUIDED_CONVERT_ENCODE,
                _ => mode as usize,
            };
            d.cmd_bind_pipeline(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.shaders.pipeline_for(pipeline_index),
            );
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.shaders.layout,
                0,
                &[set],
                &[],
            );
            let push = [
                mode,
                extent[0],
                extent[1],
                pad,
                self.dither_id as u32,
                (self.dither_id >> 32) as u32,
            ];
            d.cmd_push_constants(
                cb,
                self.shaders.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                words_as_le_bytes(&push),
            );
            let (group_w, group_h) = match mode {
                0 | 2 | 6 | 22 | 25 => (8, 16),
                1 if self.plan.polar_scale => (16, 16),
                1 | 21 => (16, 8),
                15 | 24 => (16, 16),
                _ => (8, 8),
            };
            d.cmd_dispatch(
                cb,
                extent[0].div_ceil(group_w),
                extent[1].div_ceil(group_h),
                1,
            );
        }
    }
}
fn words_as_le_bytes(words: &[u32]) -> &[u8] {
    const _: () = assert!(cfg!(target_endian = "little"));
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), std::mem::size_of_val(words)) }
}
fn range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}
unsafe fn compute_barrier(d: &ash::Device, cb: vk::CommandBuffer) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE)]),
        );
    }
}
unsafe fn compute_to_transfer(d: &ash::Device, cb: vk::CommandBuffer) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(
                    vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::TRANSFER_WRITE,
                )]),
        );
    }
}
unsafe fn transfer_to_compute(d: &ash::Device, cb: vk::CommandBuffer) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE)]),
        );
    }
}
unsafe fn compute_to_external(d: &ash::Device, cb: vk::CommandBuffer) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER
                        | vk::PipelineStageFlags2::TRANSFER,
                )
                .dst_access_mask(
                    vk::AccessFlags2::SHADER_READ
                        | vk::AccessFlags2::SHADER_WRITE
                        | vk::AccessFlags2::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE
                        | vk::AccessFlags2::TRANSFER_READ
                        | vk::AccessFlags2::TRANSFER_WRITE,
                )]),
        );
    }
}
unsafe fn host_read_barrier(d: &ash::Device, cb: vk::CommandBuffer) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn image_barrier(
    d: &ash::Device,
    cb: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    src: vk::PipelineStageFlags2,
    read: vk::AccessFlags2,
    dst: vk::PipelineStageFlags2,
    write: vk::AccessFlags2,
) {
    unsafe {
        d.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().image_memory_barriers(&[
                vk::ImageMemoryBarrier2::default()
                    .image(image)
                    .subresource_range(range())
                    .old_layout(old)
                    .new_layout(new)
                    .src_stage_mask(src)
                    .src_access_mask(read)
                    .dst_stage_mask(dst)
                    .dst_access_mask(write)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED),
            ]),
        );
    }
}
/// Input descriptor for compiling one compute pipeline through [`compile_compute_pipelines_cached`].
pub struct ComputePipelineSpec<'a> {
    pub layout: vk::PipelineLayout,
    pub words: &'a [u32],
    pub entry: &'a std::ffi::CStr,
    pub flags: vk::PipelineCreateFlags,
    pub required_subgroup_size: Option<u32>,
}

fn prepare_quality_pipeline_jobs(
    settings: &crate::graph::Settings,
    jobs: &[(usize, &[u8])],
) -> Result<Vec<(usize, Vec<u32>)>> {
    let mut prepared = Vec::with_capacity(jobs.len());
    for &(index, bytes) in jobs {
        let mut words = crate::decompress_spv(bytes)?;
        if linear_fp16_for(settings) && pipeline_targets_linear(settings, index) {
            crate::patch_storage_format_rgba16f(&mut words);
        }
        if (CONVERT_ENCODE..=TONE_ENCODE).contains(&index) && settings.target.bit_depth > 8 {
            crate::patch_storage_format_rgba16(&mut words);
        }
        prepared.push((index, words));
    }
    // Start the longest expected compilations while the parallel workers are free.
    prepared.sort_by_key(|(_, words)| std::cmp::Reverse(words.len()));
    Ok(prepared)
}

pub(crate) type PipelineProbePartition =
    std::result::Result<(Vec<vk::Pipeline>, Vec<usize>), (Vec<vk::Pipeline>, vk::Result)>;

pub(crate) fn partition_probe_results(
    result: std::result::Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
    len: usize,
) -> PipelineProbePartition {
    match result {
        Ok(pipes) => Ok((pipes, Vec::new())),
        Err((pipes, vk::Result::PIPELINE_COMPILE_REQUIRED)) => {
            let mut out = vec![vk::Pipeline::null(); len];
            let mut misses = Vec::new();
            for (i, p) in pipes.into_iter().take(len).enumerate() {
                if p == vk::Pipeline::null() {
                    misses.push(i);
                } else {
                    out[i] = p;
                }
            }
            for (i, &pipe) in out.iter().enumerate() {
                if pipe == vk::Pipeline::null() && !misses.contains(&i) {
                    misses.push(i);
                }
            }
            Ok((out, misses))
        }
        Err(other) => Err(other),
    }
}

/// Compiles a batch of compute pipelines using Vulkan 1.3 two-phase cache lookup when enabled
/// (`FAIL_ON_PIPELINE_COMPILE_REQUIRED` batch hit probe followed by parallel miss compilation into
/// per-worker temporary caches + single merge) on all platforms (Linux and Windows), falling back
/// cleanly on devices without `pipelineCreationCacheControl`.
/// # Safety
/// Every `layout` and `DeviceOwner` resource must stay valid until this call returns.
pub unsafe fn compile_compute_pipelines_cached(
    owner: &dyn DeviceOwner,
    specs: &[ComputePipelineSpec<'_>],
    lower_worker_priority: bool,
) -> Result<Vec<vk::Pipeline>> {
    unsafe {
        compile_compute_pipelines_cached_cancellable(owner, specs, lower_worker_priority, None)
    }
}

/// Same as [`compile_compute_pipelines_cached`], checking `stop` between stages/workers so a
/// shutdown or option change cancels unstarted compilations promptly. Driver calls run into
/// private temporary `VkPipelineCache` handles without holding the shared cache write lock.
/// # Safety
/// Every `layout` and `DeviceOwner` resource must stay valid until this call returns.
pub unsafe fn compile_compute_pipelines_cached_cancellable(
    owner: &dyn DeviceOwner,
    specs: &[ComputePipelineSpec<'_>],
    lower_worker_priority: bool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<vk::Pipeline>> {
    let cancelled = || stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed));
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    let d = owner.device();
    let destroy_modules = |mods: &mut [vk::ShaderModule]| unsafe {
        for m in mods {
            let handle = std::mem::replace(m, vk::ShaderModule::null());
            if handle != vk::ShaderModule::null() {
                d.destroy_shader_module(handle, None);
            }
        }
    };
    let destroy_pipes = |pipes: &[vk::Pipeline]| unsafe {
        for &p in pipes {
            if p != vk::Pipeline::null() {
                d.destroy_pipeline(p, None);
            }
        }
    };
    let mut modules = Vec::with_capacity(specs.len());
    for spec in specs {
        if cancelled() {
            destroy_modules(&mut modules);
            return Err(Error::Cancelled);
        }
        let info = vk::ShaderModuleCreateInfo::default().code(spec.words);
        match unsafe { d.create_shader_module(&info, None) } {
            Ok(m) => modules.push(m),
            Err(e) => {
                destroy_modules(&mut modules);
                return Err(e.into());
            }
        }
    }
    let cache_lock = owner.pipeline_cache();
    let has_cache = cache_lock.is_some_and(|c| {
        *c.write().unwrap_or_else(|e| e.into_inner()) != vk::PipelineCache::null()
    });

    // Compiles one pipeline into a private temp cache (optionally seeded) without holding `cache_lock`.
    let compile_single_temp = |idx: usize,
                               out: &mut [vk::Pipeline],
                               mods: &[vk::ShaderModule],
                               seed: &[u8]|
     -> Result<()> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let spec = &specs[idx];
        let mut sg_info = spec.required_subgroup_size.map(|sz| {
            vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default()
                .required_subgroup_size(sz)
        });
        let mut stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(mods[idx])
            .name(spec.entry);
        if let Some(sg) = sg_info.as_mut() {
            stage = stage.push(sg);
        }
        let info = vk::ComputePipelineCreateInfo::default()
            .flags(spec.flags)
            .layout(spec.layout)
            .stage(stage);
        let cache_ci = if seed.is_empty() {
            vk::PipelineCacheCreateInfo::default()
        } else {
            vk::PipelineCacheCreateInfo::default().initial_data(seed)
        };
        let temp = unsafe { d.create_pipeline_cache(&cache_ci, None) }
            .unwrap_or(vk::PipelineCache::null());
        let built = unsafe { d.create_compute_pipelines(temp, &[info], None) };
        let pipe = match built {
            Ok(p) => p[0],
            Err((partial, err)) => {
                destroy_pipes(&partial);
                if temp != vk::PipelineCache::null() {
                    unsafe { d.destroy_pipeline_cache(temp, None) };
                }
                return Err(err.into());
            }
        };
        if cancelled() {
            unsafe { d.destroy_pipeline(pipe, None) };
            if temp != vk::PipelineCache::null() {
                unsafe { d.destroy_pipeline_cache(temp, None) };
            }
            return Err(Error::Cancelled);
        }
        if temp != vk::PipelineCache::null() {
            if let Some(lock) = cache_lock {
                let guard = lock.write().unwrap_or_else(|e| e.into_inner());
                if *guard != vk::PipelineCache::null() {
                    let _ = unsafe { d.merge_pipeline_caches(*guard, &[temp]) };
                }
            }
            unsafe { d.destroy_pipeline_cache(temp, None) };
        }
        out[idx] = pipe;
        Ok(())
    };

    // Parallel compilation of `indices` into per-worker temporary caches (optionally seeded),
    // merged into `shared` after all workers finish.
    let compile_parallel_temps = |indices: &[usize],
                                  out: &mut [vk::Pipeline],
                                  mods: &[vk::ShaderModule],
                                  seed: &[u8]|
     -> Result<()> {
        let workers = indices.len().min(4);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Result<vk::Pipeline>>>> = (0..indices.len())
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        let temps = std::sync::Mutex::new(Vec::new());
        let aborted = std::sync::atomic::AtomicBool::new(false);
        let panicked = std::sync::atomic::AtomicBool::new(false);
        let run_worker = |is_worker: bool| {
            if is_worker && lower_worker_priority {
                lower_priority();
            }
            let cache_ci = if seed.is_empty() {
                vk::PipelineCacheCreateInfo::default()
            } else {
                vk::PipelineCacheCreateInfo::default().initial_data(seed)
            };
            let temp = unsafe { d.create_pipeline_cache(&cache_ci, None) }
                .unwrap_or(vk::PipelineCache::null());
            if temp != vk::PipelineCache::null() {
                temps.lock().unwrap_or_else(|e| e.into_inner()).push(temp);
            }
            loop {
                if cancelled() || aborted.load(std::sync::atomic::Ordering::Relaxed) {
                    aborted.store(true, std::sync::atomic::Ordering::Relaxed);
                    break;
                }
                let pos = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if pos >= indices.len() {
                    break;
                }
                let idx = indices[pos];
                let spec = &specs[idx];
                let mut sg_info = spec.required_subgroup_size.map(|sz| {
                    vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default()
                        .required_subgroup_size(sz)
                });
                let mut stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(mods[idx])
                    .name(spec.entry);
                if let Some(sg) = sg_info.as_mut() {
                    stage = stage.push(sg);
                }
                let info = vk::ComputePipelineCreateInfo::default()
                    .flags(spec.flags)
                    .layout(spec.layout)
                    .stage(stage);
                let built = unsafe { d.create_compute_pipelines(temp, &[info], None) };
                let mapped = match built {
                    Ok(p) => Ok(p[0]),
                    Err((partial, e)) => {
                        destroy_pipes(&partial);
                        aborted.store(true, std::sync::atomic::Ordering::Relaxed);
                        Err(e.into())
                    }
                };
                *slots[pos].lock().unwrap_or_else(|e| e.into_inner()) = Some(mapped);
            }
        };
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    std::thread::Builder::new()
                        .stack_size(8 << 20)
                        .spawn_scoped(scope, || run_worker(true))
                })
                .collect();
            for handle in handles {
                match handle {
                    Ok(h) => {
                        if h.join().is_err() {
                            panicked.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    Err(_) => {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_worker(false)
                        }))
                        .is_err()
                        {
                            panicked.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                }
            }
        });
        let temps = temps.into_inner().unwrap_or_else(|e| e.into_inner());
        let was_cancelled = cancelled();
        let mut first_err: Option<Error> = if was_cancelled {
            Some(Error::Cancelled)
        } else {
            None
        };
        for (pos, slot) in slots.into_iter().enumerate() {
            match slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                Some(Ok(pipe)) => {
                    if first_err.is_none() {
                        out[indices[pos]] = pipe;
                    } else if pipe != vk::Pipeline::null() {
                        unsafe { d.destroy_pipeline(pipe, None) };
                    }
                }
                Some(Err(e)) => {
                    first_err.get_or_insert(e);
                }
                None if !was_cancelled && first_err.is_none() => {
                    first_err.get_or_insert(Error::Invalid("pipeline worker incomplete"));
                }
                None => {}
            }
        }
        if panicked.load(std::sync::atomic::Ordering::Relaxed) {
            first_err.get_or_insert(Error::Invalid("pipeline build panicked"));
        }
        if let Some(err) = first_err {
            for &t in &temps {
                unsafe { d.destroy_pipeline_cache(t, None) };
            }
            return Err(err);
        }
        if !temps.is_empty() {
            if let Some(lock) = cache_lock {
                let guard = lock.write().unwrap_or_else(|e| e.into_inner());
                if *guard != vk::PipelineCache::null() {
                    let _ = unsafe { d.merge_pipeline_caches(*guard, &temps) };
                }
            }
            for t in temps {
                unsafe { d.destroy_pipeline_cache(t, None) };
            }
        }
        Ok(())
    };

    // Path 1: Vulkan 1.3 two-phase probe + lock-free temp compile (Linux and Windows).
    if has_cache && owner.pipeline_creation_cache_control() {
        if cancelled() {
            destroy_modules(&mut modules);
            return Err(Error::Cancelled);
        }
        let mut sg_infos: Vec<_> = specs
            .iter()
            .map(|s| {
                vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default()
                    .required_subgroup_size(s.required_subgroup_size.unwrap_or(0))
            })
            .collect();
        let probe_infos: Vec<_> = specs
            .iter()
            .zip(&modules)
            .zip(&mut sg_infos)
            .map(|((spec, &module), sg)| {
                let mut stage = vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(module)
                    .name(spec.entry);
                if spec.required_subgroup_size.is_some() {
                    stage = stage.push(sg);
                }
                vk::ComputePipelineCreateInfo::default()
                    .flags(spec.flags | vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED)
                    .layout(spec.layout)
                    .stage(stage)
            })
            .collect();
        let probe_res = {
            let guard = cache_lock
                .expect("has_cache requires pipeline_cache")
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if *guard == vk::PipelineCache::null() {
                Err((
                    vec![vk::Pipeline::null(); specs.len()],
                    vk::Result::PIPELINE_COMPILE_REQUIRED,
                ))
            } else {
                unsafe { d.create_compute_pipelines(*guard, &probe_infos, None) }
            }
        };
        let (mut out, misses) = match partition_probe_results(probe_res, specs.len()) {
            Ok(pair) => pair,
            Err((partial, err)) => {
                destroy_pipes(&partial);
                destroy_modules(&mut modules);
                return Err(err.into());
            }
        };
        // Destroy hit shader modules immediately.
        for (i, &pipe) in out.iter().enumerate() {
            if pipe != vk::Pipeline::null() {
                let m = std::mem::replace(&mut modules[i], vk::ShaderModule::null());
                if m != vk::ShaderModule::null() {
                    unsafe { d.destroy_shader_module(m, None) };
                }
            }
        }
        if misses.is_empty() {
            destroy_modules(&mut modules);
            owner.mark_pipeline_cache_seeded();
            return Ok(out);
        }
        if cancelled() {
            destroy_pipes(&out);
            destroy_modules(&mut modules);
            return Err(Error::Cancelled);
        }
        let compile_res = if misses.len() == 1 {
            compile_single_temp(misses[0], &mut out, &modules, &[])
        } else {
            compile_parallel_temps(&misses, &mut out, &modules, &[])
        };
        destroy_modules(&mut modules);
        if let Err(e) = compile_res {
            destroy_pipes(&out);
            return Err(e);
        }
        owner.mark_pipeline_cache_seeded();
        return Ok(out);
    }

    // Path 2: Cold without cache control — lock-free compile into private temp cache(s).
    if !has_cache || !owner.pipeline_cache_seeded() {
        if cancelled() {
            destroy_modules(&mut modules);
            return Err(Error::Cancelled);
        }
        let mut out = vec![vk::Pipeline::null(); specs.len()];
        let compile_res = if specs.len() == 1 {
            compile_single_temp(0, &mut out, &modules, &[])
        } else {
            let indices: Vec<usize> = (0..specs.len()).collect();
            compile_parallel_temps(&indices, &mut out, &modules, &[])
        };
        destroy_modules(&mut modules);
        if let Err(e) = compile_res {
            destroy_pipes(&out);
            return Err(e);
        }
        if has_cache {
            owner.mark_pipeline_cache_seeded();
        }
        return Ok(out);
    }

    // Path 3: Warm fallback on devices without `pipelineCreationCacheControl`.
    // Snapshot cache bytes under a brief lock, then compile lock-free in parallel seeded temp caches.
    if cancelled() {
        destroy_modules(&mut modules);
        return Err(Error::Cancelled);
    }
    let seed = cache_lock
        .and_then(|lock| {
            let guard = lock.write().unwrap_or_else(|e| e.into_inner());
            if *guard == vk::PipelineCache::null() {
                None
            } else {
                unsafe { d.get_pipeline_cache_data(*guard) }.ok()
            }
        })
        .unwrap_or_default();
    let mut out = vec![vk::Pipeline::null(); specs.len()];
    let compile_res = if specs.len() == 1 {
        compile_single_temp(0, &mut out, &modules, &seed)
    } else {
        let indices: Vec<usize> = (0..specs.len()).collect();
        compile_parallel_temps(&indices, &mut out, &modules, &seed)
    };
    destroy_modules(&mut modules);
    if let Err(e) = compile_res {
        destroy_pipes(&out);
        return Err(e);
    }
    owner.mark_pipeline_cache_seeded();
    Ok(out)
}

/// Runs `build` for every job on a scoped thread of its own and returns the values in job
/// order; a job whose thread could not start is built on the calling thread instead. On any
/// failure (an error or a panic) every value built is passed to `destroy` and the first
/// failure in job order is returned.
#[cfg(test)]
fn build_concurrently<J: Copy + Send, T: Send>(
    jobs: &[J],
    build: impl Fn(J) -> Result<T> + Sync,
    destroy: impl FnMut(T),
) -> Result<Vec<T>> {
    // The driver's shader compiler runs on these threads: give them a main-thread stack.
    build_on_threads(jobs, 8 << 20, build, destroy)
}
#[cfg(test)]
fn build_on_threads<J: Copy + Send, T: Send>(
    jobs: &[J],
    stack: usize,
    build: impl Fn(J) -> Result<T> + Sync,
    mut destroy: impl FnMut(T),
) -> Result<Vec<T>> {
    let panicked = || Err(Error::Invalid("pipeline build panicked"));
    let results: Vec<Result<T>> = std::thread::scope(|scope| {
        let build = &build;
        let handles: Vec<_> = jobs
            .iter()
            .map(|&job| {
                std::thread::Builder::new()
                    .stack_size(stack)
                    .spawn_scoped(scope, move || {
                        lower_priority();
                        build(job)
                    })
            })
            .collect();
        // Every started thread is joined here, so none is left for the scope to re-panic on.
        handles
            .into_iter()
            .zip(jobs)
            .map(|(handle, &job)| match handle {
                Ok(handle) => handle.join().unwrap_or_else(|_| panicked()),
                // Out of threads: the job still gets built, it only costs time.
                Err(_) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(job)))
                    .unwrap_or_else(|_| panicked()),
            })
            .collect()
    });
    let mut built = Vec::with_capacity(results.len());
    let mut failure = None;
    for result in results {
        match result {
            Ok(value) => built.push(value),
            Err(e) => {
                failure.get_or_insert(e);
            }
        }
    }
    match failure {
        None => Ok(built),
        Some(e) => {
            built.into_iter().for_each(&mut destroy);
            Err(e)
        }
    }
}

/// Nice +5 for a build worker, which otherwise inherits the render thread's priority and
/// competes with presentation while a cold driver cache compiles.
/// Lowers the calling thread's priority, so a compile never takes the CPU from playback.
pub fn lower_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: get/setpriority on this thread's own id take scalars and retain no memory.
    unsafe {
        let tid = libc::gettid() as libc::id_t;
        let nice = libc::getpriority(libc::PRIO_PROCESS, tid);
        libc::setpriority(libc::PRIO_PROCESS, tid, (nice + 5).min(19));
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        unsafe {
            // Completion belongs to the caller of the unsafe recording API. The Arc keeps
            // the device alive; destruction does not insert a wait into presentation.
            let d = self.owner.device();
            d.destroy_descriptor_pool(self.pool, None);
            for b in self.buffers.drain(..) {
                d.destroy_buffer(b.handle, None);
                if b.owns_memory {
                    if !b.mapped.is_null() {
                        d.unmap_memory(b.memory);
                    }
                    d.free_memory(b.memory, None);
                }
            }
            for i in self.images.drain(..) {
                d.destroy_image_view(i.view, None);
                d.destroy_image(i.handle, None);
                d.free_memory(i.memory, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::BUDGET;
    use std::{
        cell::{Cell, RefCell},
        ffi::c_void,
        mem::ManuallyDrop,
        sync::atomic::{AtomicBool, Ordering},
    };
    thread_local! { static TRANSITIONS: Cell<usize> = const { Cell::new(0) }; }
    thread_local! { static BAD_STAGES: Cell<usize> = const { Cell::new(0) }; }
    thread_local! { static BINDS: RefCell<Vec<vk::Pipeline>> = const { RefCell::new(Vec::new()) }; }
    thread_local! { static CLEARS: Cell<usize> = const { Cell::new(0) }; }

    #[test]
    fn quality_prepares_large_shaders_first_with_their_pass_indices() {
        let settings = crate::graph::tests::settings([8, 8], [8, 8]);
        let encode = include_bytes!(concat!(env!("OUT_DIR"), "/production-encode-8.spv.z"));
        let edge = include_bytes!(concat!(env!("OUT_DIR"), "/production-edge-convert-1.spv.z"));
        let prepared = prepare_quality_pipeline_jobs(
            &settings,
            &[(4, encode.as_slice()), (14, edge.as_slice())],
        )
        .unwrap();
        assert_eq!([prepared[0].0, prepared[1].0], [14, 4]);
        assert!(prepared[0].1.len() > prepared[1].1.len());
    }

    unsafe extern "system" fn barrier(_: vk::CommandBuffer, info: *const vk::DependencyInfo<'_>) {
        let info = unsafe { &*info };
        let forbidden = vk::PipelineStageFlags2::ALL_COMMANDS | vk::PipelineStageFlags2::HOST;
        if info.memory_barrier_count > 0 && !info.p_memory_barriers.is_null() {
            for m in unsafe {
                std::slice::from_raw_parts(
                    info.p_memory_barriers,
                    info.memory_barrier_count as usize,
                )
            } {
                if m.src_stage_mask.intersects(forbidden) || m.dst_stage_mask.intersects(forbidden)
                {
                    BAD_STAGES.with(|n| n.set(n.get() + 1));
                }
            }
        }
        if info.image_memory_barrier_count == 0 {
            return;
        }
        for b in unsafe {
            std::slice::from_raw_parts(
                info.p_image_memory_barriers,
                info.image_memory_barrier_count as usize,
            )
        } {
            if b.src_stage_mask.intersects(forbidden) || b.dst_stage_mask.intersects(forbidden) {
                BAD_STAGES.with(|n| n.set(n.get() + 1));
            }
            if b.old_layout == vk::ImageLayout::UNDEFINED {
                TRANSITIONS.with(|n| n.set(n.get() + 1));
            }
        }
    }
    unsafe extern "system" fn clear(
        _: vk::CommandBuffer,
        _: vk::Image,
        _: vk::ImageLayout,
        _: *const vk::ClearColorValue,
        _: u32,
        _: *const vk::ImageSubresourceRange,
    ) {
        CLEARS.with(|n| n.set(n.get() + 1));
    }
    unsafe extern "system" fn bind(
        _: vk::CommandBuffer,
        _: vk::PipelineBindPoint,
        pipeline: vk::Pipeline,
    ) {
        BINDS.with(|calls| calls.borrow_mut().push(pipeline));
    }
    unsafe extern "system" fn descriptors(
        _: vk::CommandBuffer,
        _: vk::PipelineBindPoint,
        _: vk::PipelineLayout,
        _: u32,
        _: u32,
        _: *const vk::DescriptorSet,
        _: u32,
        _: *const u32,
    ) {
    }
    unsafe extern "system" fn push(
        _: vk::CommandBuffer,
        _: vk::PipelineLayout,
        _: vk::ShaderStageFlags,
        _: u32,
        _: u32,
        _: *const c_void,
    ) {
    }
    thread_local! { static GROUPS: RefCell<Vec<[u32; 3]>> = const { RefCell::new(Vec::new()) }; }
    unsafe extern "system" fn dispatch(_: vk::CommandBuffer, x: u32, y: u32, z: u32) {
        GROUPS.with(|v| v.borrow_mut().push([x, y, z]));
    }
    struct Owner {
        device: ash::Device,
        admitted: AtomicBool,
    }
    unsafe impl DeviceOwner for Owner {
        fn device(&self) -> &ash::Device {
            assert!(
                self.admitted.load(Ordering::Relaxed),
                "Vulkan accessed after admission expired"
            );
            &self.device
        }
        fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
            unreachable!()
        }
        fn format(&self, _: vk::Format) -> vk::FormatProperties {
            unreachable!()
        }
        fn limits(&self) -> vk::PhysicalDeviceLimits {
            unreachable!()
        }
        fn check(&self) -> Result<()> {
            if self.admitted.load(Ordering::Relaxed) {
                Ok(())
            } else {
                Err(Error::Guard("expired".into()))
            }
        }
    }
    fn fixture() -> (Arc<Owner>, ManuallyDrop<Pipeline>) {
        let owner = Arc::new(Owner {
            admitted: AtomicBool::new(true),
            device: unsafe {
                ash::Device::load_with(
                    |name| match name.to_bytes() {
                        b"vkCmdClearColorImage" => clear as *const () as _,
                        b"vkCmdPipelineBarrier2" => barrier as *const () as _,
                        b"vkCmdBindPipeline" => bind as *const () as _,
                        b"vkCmdBindDescriptorSets" => descriptors as *const () as _,
                        b"vkCmdPushConstants" => push as *const () as _,
                        b"vkCmdDispatch" => dispatch as *const () as _,
                        _ => std::ptr::null(),
                    },
                    vk::Device::null(),
                )
            },
        });
        let plan = Plan::new(crate::graph::tests::settings([8, 8], [8, 8]), 0).unwrap();
        // Fake dispatch table only: no Vulkan loader, device or allocation exists.
        let images = (0..2)
            .map(|_| Image {
                handle: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                extent: [8, 8],
                format: vk::Format::R32G32B32A32_SFLOAT,
                memory_type: 0,
            })
            .collect();
        let pipeline = ManuallyDrop::new(Pipeline {
            shaders: Arc::new(PreparedShaders::empty(owner.clone(), plan.settings())),
            owner: owner.clone(),
            plan,
            images,
            buffers: vec![],
            pool: vk::DescriptorPool::null(),
            sets: std::array::from_fn(|_| vec![vk::DescriptorSet::null(); PIPELINE_COUNT]),
            sliced_set: vk::DescriptorSet::null(),
            encode_sets: [vk::DescriptorSet::null(); PIPELINE_SLOTS],
            encode_views: [vk::ImageView::null(); PIPELINE_SLOTS],
            encode_ab_views: [vk::ImageView::null(); PIPELINE_SLOTS],
            mix_linear_sets: [vk::DescriptorSet::null(); PIPELINE_SLOTS],
            mix_linear_views: [(vk::ImageView::null(), vk::ImageView::null()); PIPELINE_SLOTS],
            nn_hold1_sets: [[vk::DescriptorSet::null(); 4]; PIPELINE_SLOTS],
            slot: 0,
            params_buffers: [0; PIPELINE_SLOTS],
            upload_buffers: [2; PIPELINE_SLOTS],
            cpu_upload_slot: None,
            retained_cpu: Vec::new(),
            slot_initialized: [false; PIPELINE_SLOTS],
            slot_sources: [None; PIPELINE_SLOTS],
            slot_params_shadow: std::array::from_fn(|_| Vec::new()),
            params: vec![],
            dither_id: 0,
            nn_in_matches_held: false,
            source: None,
            allocated: 0,
            budget: BUDGET,
            upload_capacity: 0,
            compression: Default::default(),
            gentle_cleanup_codec: false,
            dering_grain: false,
            guard_floor: false,
            block_qp_active: false,
            neural: None,
            neural_valid: None,
            neural_pending: None,
            sliced: None,
            compression_words: [0; 3],
            shift_table: Vec::new(),
            shift_low: Vec::new(),
        });
        (owner, pipeline)
    }
    #[test]
    fn cleanup_dispatch_is_proportional_bypassed_at_zero_and_before_deband() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        p.params = vec![0; 836];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        for deband in [false, true] {
            let mut settings = p.plan.settings.clone();
            settings.clean = true;
            settings.deband.enabled = deband;
            p.plan = Plan::new(settings, 0).unwrap();
            for q in [
                None,
                Some(rpv_image::restore::level::Quantizer::h26x(
                    rpv_image::restore::level::Codec::Hevc,
                    0,
                )),
                Some(rpv_image::restore::level::Quantizer::h26x(
                    rpv_image::restore::level::Codec::Hevc,
                    40,
                )),
            ] {
                p.prepare_compression(1, q, 0.0);
                let mut expected = vec![];
                if p.compression_strength() > 0.0 {
                    expected.push(vk::Pipeline::from_raw(10));
                }
                if deband {
                    expected.push(vk::Pipeline::from_raw(9));
                }
                expected.push(vk::Pipeline::from_raw(1));
                BINDS.with(|v| v.borrow_mut().clear());
                unsafe {
                    p.record_video(vk::CommandBuffer::null()).unwrap();
                }
                BINDS.with(|v| assert_eq!(*v.borrow(), expected));
            }
        }
    }
    #[test]
    fn zero_compression_and_no_model_omit_cleanup_and_guidance_when_deband_is_off() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        let mut s = p.plan.settings.clone();
        s.deband.enabled = false;
        s.clean = true;
        s.chroma_guided = true;
        p.plan = Plan::new(s, 0).unwrap();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        for q in [
            None,
            Some(rpv_image::restore::level::Quantizer::h26x(
                rpv_image::restore::level::Codec::Hevc,
                0,
            )),
        ] {
            p.prepare_compression(1, q, 0.0);
            p.restore_flags();
            assert_eq!(p.params[835] & 1, 0);
            assert_eq!(p.params[836], 0);
            assert_eq!(p.params[837], 0);
            BINDS.with(|v| v.borrow_mut().clear());
            unsafe {
                p.record_video(vk::CommandBuffer::null()).unwrap();
            }
            BINDS.with(|v| assert_eq!(*v.borrow(), [vk::Pipeline::from_raw(1)]));
        }
    }
    #[test]
    fn deband_runs_without_quantizer_while_cleanup_stays_bypassed() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        let mut s = p.plan.settings.clone();
        s.deband.enabled = true;
        s.clean = true;
        s.chroma_guided = true;
        p.plan = Plan::new(s, 0).unwrap();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        p.prepare_compression(1, None, 0.0);
        p.restore_flags();
        assert!(!p.clean_active());
        assert!(p.deband_active());
        assert_eq!(p.params[835] & 1, 1);
        assert_eq!(p.params[837], 1);
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        // Deband (pipeline 8 -> raw 9) + guided conversion (GUIDED_CONVERSION=18 -> raw 19).
        BINDS.with(|v| {
            assert_eq!(
                *v.borrow(),
                [vk::Pipeline::from_raw(9), vk::Pipeline::from_raw(19)]
            )
        });
    }
    #[test]
    fn contour_runs_at_zero_compression_and_orders_between_cleanup_and_deband() {
        use ash::vk::Handle;
        let quantizer = |qp| {
            Some(rpv_image::restore::level::Quantizer::h26x(
                rpv_image::restore::level::Codec::Hevc,
                qp,
            ))
        };
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        for (clean, deband) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut s = p.plan.settings.clone();
            s.dering = true;
            s.clean = clean;
            s.deband.enabled = deband;
            p.plan = Plan::new(s, 0).unwrap();
            for q in [None, quantizer(0), quantizer(40)] {
                for grain_model in [false, true] {
                    p.dering_grain = grain_model;
                    p.prepare_compression(1, q, 0.0);
                    p.restore_flags();
                    let c = p.clean_active();
                    let d = p.deband_active();
                    assert_eq!(p.params[838] & 3, 1 | (u32::from(grain_model) << 1));
                    // The last active stage writes region 0; each earlier one alternates.
                    let after = u32::from(d);
                    assert_eq!(p.params[838] >> 2 & 1, after);
                    if c {
                        assert_eq!(p.params[838] >> 3 & 1, 1 - after);
                    }
                    let mut expected = vec![];
                    if c {
                        expected.push(vk::Pipeline::from_raw(10));
                    }
                    expected.push(vk::Pipeline::from_raw(11));
                    if d {
                        expected.push(vk::Pipeline::from_raw(9));
                    }
                    expected.push(vk::Pipeline::from_raw(1));
                    BINDS.with(|v| v.borrow_mut().clear());
                    unsafe {
                        p.record_video(vk::CommandBuffer::null()).unwrap();
                    }
                    BINDS.with(|v| assert_eq!(*v.borrow(), expected));
                }
            }
        }
        // The grain-model contour cap stays active even when the luma grain guard follows:
        // guard does not protect chroma or high-variance thin strokes around outlines.
        let mut s = p.plan.settings.clone();
        s.dering = true;
        s.guard = true;
        p.plan = Plan::new(s, 0).unwrap();
        p.dering_grain = true;
        p.set_guard_floor(&[1.0; 8]);
        p.restore_flags();
        assert_eq!((p.params[838] >> 1) & 1, 1);
        p.set_guard_floor(&[0.0; 8]);
        p.restore_flags();
        assert_eq!((p.params[838] >> 1) & 1, 1);
        // Switched off, the flag word stays zero and nothing extra is recorded.
        let mut s = p.plan.settings.clone();
        s.dering = false;
        s.guard = false;
        p.plan = Plan::new(s, 0).unwrap();
        p.dering_grain = true;
        p.restore_flags();
        assert_eq!(p.params[838] & 0b111, 0);
    }
    #[test]
    fn noise_reducer_runs_at_zero_compression_after_contour_and_before_deband() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        for mask in 0..8_u32 {
            let (clean, dering, deband) = (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
            let mut s = p.plan.settings.clone();
            s.denoise = true;
            s.clean = clean;
            s.dering = dering;
            s.deband.enabled = deband;
            p.plan = Plan::new(s, 0).unwrap();
            for q in [
                None,
                Some(rpv_image::restore::level::Quantizer::h26x(
                    rpv_image::restore::level::Codec::Hevc,
                    40,
                )),
            ] {
                p.prepare_compression(1, q, 0.0);
                p.restore_flags();
                let c = p.clean_active();
                let d = p.deband_active();
                // (stage, mode) in order; the contour takes mode 12 when the reducer follows.
                let mut chain = vec![];
                if c {
                    chain.push(9);
                }
                if dering {
                    chain.push(12);
                }
                chain.push(11);
                if d {
                    chain.push(8);
                }
                // The last stage writes region 0 and neighbours alternate.
                let region = |mode: u32| {
                    let at = chain.iter().position(|m| *m == mode).unwrap();
                    u32::from((chain.len() - 1 - at) % 2 == 1)
                };
                let word = p.params[838];
                assert_eq!(word & 1, 1);
                assert_eq!(word >> 2 & 1, region(11));
                assert_eq!(word >> 5 & 1, u32::from(dering));
                if c {
                    assert_eq!(word >> 3 & 1, region(9));
                }
                if dering {
                    assert_eq!(word >> 4 & 1, region(12));
                }
                // The restored luma is read from region 0 by the conversion.
                assert_eq!(p.params[835] >> 2 & 1, 1);
                let mut expected: Vec<_> = chain
                    .iter()
                    .map(|m| vk::Pipeline::from_raw(u64::from(*m) + 1))
                    .collect();
                expected.push(vk::Pipeline::from_raw(1));
                BINDS.with(|v| v.borrow_mut().clear());
                unsafe {
                    p.record_video(vk::CommandBuffer::null()).unwrap();
                }
                BINDS.with(|v| assert_eq!(*v.borrow(), expected, "mask {mask} q {}", q.is_some()));
            }
        }
        // Switched off, no extra stage is recorded and the contour keeps mode 10.
        let mut s = p.plan.settings.clone();
        s.denoise = false;
        s.dering = true;
        s.clean = false;
        s.deband.enabled = false;
        p.plan = Plan::new(s, 0).unwrap();
        p.prepare_compression(1, None, 0.0);
        p.restore_flags();
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| assert_eq!(*v.borrow(), [11, 1].map(vk::Pipeline::from_raw).to_vec()));
    }
    #[test]
    fn unclassified_pictures_keep_full_cleanup_on_large_sd_upscales() {
        use crate::graph::tests::settings;
        use rpv_image::{Filter, ToneDomain};

        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        let mut sd = settings([854, 480], [2560, 1440]);
        sd.filter = Filter::PolarCubic;
        sd.tone_domain = ToneDomain::Ipt;
        sd.dering = true;
        sd.denoise = true;
        p.plan = Plan::new(sd, 0).unwrap();
        p.prepare_compression(1, None, 0.0);
        p.restore_flags();
        assert_eq!(
            p.params[838] & 512,
            0,
            "unclassified input must retain the full dose"
        );

        use rpv_image::restore::level::{Codec, Quantizer};
        for codec in [
            Some(Codec::Av1),
            Some(Codec::H264),
            Some(Codec::Hevc),
            Some(Codec::Vp9),
            None,
        ] {
            p.set_cleanup_codec(codec);
            let light = matches!(codec, Some(Codec::H264 | Codec::Hevc | Codec::Vp9));
            for q in [None, Some(Quantizer::h26x(Codec::H264, 27))] {
                p.prepare_compression(2, q, 1.0 / 24.0);
                p.restore_flags();
                assert_eq!(p.params[838] & 512 != 0, light, "{codec:?} {q:?}");
            }
        }
    }
    #[test]
    fn gentle_cleanup_is_selected_only_for_substantial_polar_sd_upscales() {
        use crate::graph::tests::settings;
        use rpv_image::{Filter, OutputTransfer, ToneDomain};

        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        let mut sd = settings([854, 480], [2560, 1440]);
        sd.filter = Filter::PolarCubic;
        sd.tone_domain = ToneDomain::Ipt;
        sd.dering = true;
        sd.denoise = true;
        let verify = |p: &mut Pipeline, s, wanted| {
            p.plan = Plan::new(s, 0).unwrap();
            p.restore_flags();
            assert_eq!(p.params[838] & 512 != 0, wanted);
        };
        p.set_cleanup_codec(Some(rpv_image::restore::level::Codec::H264));
        verify(&mut p, sd.clone(), true);

        let mut single = sd.clone();
        single.dering = false;
        verify(&mut p, single, false);
        let mut single = sd.clone();
        single.denoise = false;
        verify(&mut p, single, false);
        let mut disabled = sd.clone();
        disabled.dering = false;
        disabled.denoise = false;
        verify(&mut p, disabled, false);

        let mut native = sd.clone();
        native.output = native.source.visible;
        verify(&mut p, native, false);
        let mut narrow = sd.clone();
        narrow.output[0] = 1600;
        verify(&mut p, narrow, false);
        let mut downscale = sd.clone();
        downscale.output = [640, 360];
        verify(&mut p, downscale, false);
        let mut hd = sd.clone();
        hd.source.extent = [1280, 720];
        hd.source.visible = hd.source.extent;
        verify(&mut p, hd, false);

        let mut separable = sd.clone();
        separable.filter = Filter::CatmullRom;
        verify(&mut p, separable, false);
        let mut pre_enlarged = sd.clone();
        pre_enlarged.edge = true;
        verify(&mut p, pre_enlarged, false);
        let mut neural = sd.clone();
        neural.neural = true;
        verify(&mut p, neural, false);
        let mut hdr = sd.clone();
        hdr.target.transfer = OutputTransfer::H273(16);
        verify(&mut p, hdr, false);
        let mut channel = sd.clone();
        channel.tone_domain = ToneDomain::Channel;
        verify(&mut p, channel, false);
        sd.source_peak_nits = 300.0;
        verify(&mut p, sd, false);
    }
    #[test]
    fn guard_follows_the_noise_reducer_and_needs_the_key_a_floor_and_an_earlier_luma_stage() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        let q = Some(rpv_image::restore::level::Quantizer::h26x(
            rpv_image::restore::level::Codec::Hevc,
            40,
        ));
        for (key, floor) in [(true, true), (true, false), (false, true), (false, false)] {
            p.set_guard_floor(&if floor { [1.5; 8] } else { [0.0; 8] });
            for mask in 0..16_u32 {
                let (clean, dering, denoise, deband) =
                    (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
                let mut s = p.plan.settings.clone();
                s.guard = key;
                s.clean = clean;
                s.dering = dering;
                s.denoise = denoise;
                s.deband.enabled = deband;
                p.plan = Plan::new(s, 0).unwrap();
                for q in [None, q] {
                    p.prepare_compression(1, q, 0.0);
                    p.restore_flags();
                    let c = p.clean_active();
                    let d = p.deband_active();
                    let denoise = denoise && (!key || floor);
                    assert_eq!(p.denoise_active(), denoise, "mask {mask}");
                    let guard = key && floor && (c || dering || denoise);
                    assert_eq!(p.guard_active(), guard, "mask {mask}");
                    // (stage, mode) in order; the contour takes mode 12 when a stage follows it.
                    let mut chain = vec![];
                    if c {
                        chain.push(9);
                    }
                    if dering {
                        chain.push(if denoise || guard { 12 } else { 10 });
                    }
                    if denoise {
                        chain.push(11);
                    }
                    if guard {
                        chain.push(17);
                    }
                    if d {
                        chain.push(8);
                    }
                    // The last stage writes region 0 and neighbours alternate.
                    let region = |mode: u32| {
                        let at = chain.iter().position(|m| *m == mode).unwrap();
                        u32::from((chain.len() - 1 - at) % 2 == 1)
                    };
                    let word = p.params[838];
                    assert_eq!(word & 1, u32::from(dering || denoise || guard));
                    assert_eq!(word >> 5 & 1, u32::from(dering));
                    assert_eq!(word >> 7 & 1, u32::from(denoise));
                    if guard {
                        // Deband and the conversion read the guard, the last stage before them.
                        assert_eq!(word >> 2 & 1, region(17));
                    } else if denoise {
                        assert_eq!(word >> 2 & 1, region(11));
                    }
                    if denoise {
                        assert_eq!(word >> 6 & 1, region(11));
                    }
                    if c {
                        assert_eq!(word >> 3 & 1, region(9));
                    }
                    if dering {
                        assert_eq!(
                            word >> 4 & 1,
                            region(if denoise || guard { 12 } else { 10 })
                        );
                    }
                    // The guard reads the stage before it and writes a region of its own.
                    if guard && chain.len() > 1 {
                        let at = chain.iter().position(|m| *m == 17).unwrap();
                        assert_ne!(region(17), region(chain[at - 1]));
                    }
                    assert_eq!(
                        p.params[835] >> 2 & 1,
                        u32::from(!chain.is_empty() && (d || dering || denoise || guard))
                    );
                    let mut expected: Vec<_> = chain
                        .iter()
                        .map(|m| vk::Pipeline::from_raw(u64::from(*m) + 1))
                        .collect();
                    expected.push(vk::Pipeline::from_raw(1));
                    BINDS.with(|v| v.borrow_mut().clear());
                    unsafe {
                        p.record_video(vk::CommandBuffer::null()).unwrap();
                    }
                    BINDS.with(|v| {
                        assert_eq!(*v.borrow(), expected, "mask {mask} q {}", q.is_some())
                    });
                }
            }
        }
        // The floor words are the eight values as single floats, in the gap after word 295.
        p.set_guard_floor(&[0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0]);
        for (i, v) in [0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0].iter().enumerate() {
            assert_eq!(f32::from_bits(p.params[GUARD_FLOOR + i]), *v);
        }
        assert!(
            p.params[GUARD_FLOOR + 8..GUARD_FLOOR + 40]
                .iter()
                .all(|w| *w == 0)
        );
    }
    #[test]
    fn denoise_waits_for_guard_floor_when_grain_guard_is_enabled() {
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        let mut s = p.plan.settings.clone();
        s.denoise = true;
        s.guard = true;
        p.plan = Plan::new(s, 0).unwrap();
        p.set_guard_floor(&[0.0; 8]);
        assert!(!p.denoise_active());
        assert!(!p.guard_active());
        p.set_guard_floor(&[1.5; 8]);
        assert!(p.denoise_active());
        assert!(p.guard_active());
    }
    #[test]
    fn edge_stage_replaces_the_conversion_and_the_scaler_reads_twice_the_source() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        let mut s = p.plan.settings.clone();
        s.edge = true;
        p.plan = Plan::new(s.clone(), 0).unwrap();
        assert_eq!(p.plan.scaler_source(), [16, 16]);
        // Luma plane, conversion at 2x, then the unchanged reduction passes and tone.
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| {
            assert_eq!(
                *v.borrow(),
                [14, 15, 2, 3].map(vk::Pipeline::from_raw).to_vec()
            )
        });
        // Exactly twice the output: one pass, straight into the canvas.
        s.output = [16, 16];
        s.canvas = [16, 16];
        p.plan = Plan::new(s.clone(), 0).unwrap();
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| assert_eq!(*v.borrow(), [14, 15].map(vk::Pipeline::from_raw).to_vec()));
        // Off: the pass list of today.
        s.edge = false;
        s.output = [8, 8];
        s.canvas = [8, 8];
        p.plan = Plan::new(s, 0).unwrap();
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| assert_eq!(*v.borrow(), [1].map(vk::Pipeline::from_raw).to_vec()));
    }
    #[test]
    fn changing_compression_preserves_color_dither_and_all_legacy_parameter_words() {
        let (_, mut pipeline) = fixture();
        pipeline.params = (0..835).collect();
        let before = pipeline.params[..832].to_vec();
        pipeline.prepare_compression(
            7,
            Some(rpv_image::restore::level::Quantizer::h26x(
                rpv_image::restore::level::Codec::Hevc,
                40,
            )),
            0.0,
        );
        assert!(pipeline.compression_strength() > 0.0);
        for (word, expected) in before.iter().enumerate() {
            assert_eq!(pipeline.params[word], *expected, "legacy word {word}");
        }
        assert_eq!(f32::from_bits(pipeline.params[832]), 1.0);
        assert_eq!(f32::from_bits(pipeline.params[833]), 64.0);
        assert_eq!(pipeline.params[834], 1);
        pipeline.prepare_compression(8, None, 0.04);
        assert_eq!(pipeline.params[..832], before);
        assert_eq!(pipeline.params[832..], [0; 3]);
    }
    #[test]
    fn external_source_allocation_reduces_every_production_reservation() {
        let (_owner, mut p) = fixture();
        p.budget = 64;
        assert!(p.reserve(65).is_err());
        assert_eq!(p.allocated, 0);
        p.reserve(64).unwrap();
        assert!(p.reserve(1).is_err());
        assert_eq!(p.allocated, 64);
    }
    #[test]
    fn failed_map_is_freed_before_publishing_the_fallback_allocation() {
        use ash::vk::Handle;
        thread_local! {static EVENTS:RefCell<Vec<(&'static str,u64)>>=const {RefCell::new(Vec::new())};}
        unsafe extern "system" fn allocation(
            _: vk::Device,
            info: *const vk::MemoryAllocateInfo<'_>,
            _: *const vk::AllocationCallbacks,
            out: *mut vk::DeviceMemory,
        ) -> vk::Result {
            let id = u64::from(unsafe { (*info).memory_type_index }) + 1;
            EVENTS.with(|calls| calls.borrow_mut().push(("allocate", id)));
            unsafe {
                *out = vk::DeviceMemory::from_raw(id);
            }
            vk::Result::SUCCESS
        }
        unsafe extern "system" fn map(
            _: vk::Device,
            memory: vk::DeviceMemory,
            _: u64,
            _: u64,
            _: vk::MemoryMapFlags,
            out: *mut *mut c_void,
        ) -> vk::Result {
            EVENTS.with(|calls| calls.borrow_mut().push(("map", memory.as_raw())));
            if memory.as_raw() == 6 {
                return vk::Result::ERROR_MEMORY_MAP_FAILED;
            }
            unsafe {
                *out = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();
            }
            vk::Result::SUCCESS
        }
        unsafe extern "system" fn free(
            _: vk::Device,
            memory: vk::DeviceMemory,
            _: *const vk::AllocationCallbacks,
        ) {
            EVENTS.with(|calls| calls.borrow_mut().push(("free", memory.as_raw())));
        }
        unsafe extern "system" fn unmap(_: vk::Device, memory: vk::DeviceMemory) {
            EVENTS.with(|calls| calls.borrow_mut().push(("unmap", memory.as_raw())));
        }
        let device = unsafe {
            ash::Device::load_with(
                |name| match name.to_bytes() {
                    b"vkAllocateMemory" => allocation as *const () as _,
                    b"vkMapMemory" => map as *const () as _,
                    b"vkUnmapMemory" => unmap as *const () as _,
                    b"vkFreeMemory" => free as *const () as _,
                    _ => std::ptr::null(),
                },
                vk::Device::null(),
            )
        };
        EVENTS.with(|calls| calls.borrow_mut().clear());
        let (memory, ty) =
            allocate_host_buffer(&[5, 3], |ty| unsafe { allocate_mappable(&device, 256, ty) })
                .unwrap();
        assert_eq!((memory.as_raw(), ty), (4, 3));
        EVENTS.with(|calls| {
            assert_eq!(
                *calls.borrow(),
                vec![
                    ("allocate", 6),
                    ("map", 6),
                    ("free", 6),
                    ("allocate", 4),
                    ("map", 4),
                    ("unmap", 4)
                ]
            )
        });
    }
    #[test]
    fn recoverable_local_allocation_or_map_failure_retries_host_memory_but_device_loss_is_terminal()
    {
        for failure in [
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY,
            vk::Result::ERROR_MEMORY_MAP_FAILED,
        ] {
            let mut calls = vec![];
            let result = allocate_host_buffer(&[5, 3, 4], |ty| {
                calls.push(ty);
                if ty == 5 {
                    Err(Error::Vulkan(failure))
                } else {
                    Ok(73u32)
                }
            });
            assert_eq!(result.unwrap(), (73, 3));
            assert_eq!(calls, vec![5, 3]);
        }
        let mut calls = vec![];
        assert!(matches!(
            allocate_host_buffer::<u32>(&[5, 3], |ty| {
                calls.push(ty);
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            }),
            Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert_eq!(calls, vec![5]);
        assert!(
            allocate_host_buffer::<u32>(&[], |_| panic!("unsupported heap allocated")).is_err()
        );
    }
    #[test]
    fn shader_buffers_prefer_local_coherent_memory_and_keep_legacy_fallbacks() {
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 6,
            ..Default::default()
        };
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        memory.memory_types[0].property_flags =
            vk::MemoryPropertyFlags::DEVICE_LOCAL | vk::MemoryPropertyFlags::HOST_VISIBLE;
        memory.memory_types[3].property_flags = host;
        memory.memory_types[4].property_flags = host | vk::MemoryPropertyFlags::HOST_CACHED;
        memory.memory_types[5].property_flags = host | vk::MemoryPropertyFlags::DEVICE_LOCAL;
        assert_eq!(host_buffer_types(&memory, u32::MAX), vec![5, 3, 4]);
        assert_eq!(host_buffer_types(&memory, 0b11000), vec![3, 4]);
        assert_eq!(host_buffer_types(&memory, 1), Vec::<u32>::new());
    }
    #[test]
    fn conversion_and_histogram_128_threads_cover_odd_edges() {
        let (_, pipeline) = fixture();
        GROUPS.with(|v| v.borrow_mut().clear());
        for mode in (0..18).chain(std::iter::once(NEURAL_CONVERT_SCALE_H as u32)) {
            unsafe {
                pipeline.stage(vk::CommandBuffer::null(), mode, [132, 67]);
            }
        }
        GROUPS.with(|v| {
            let polar = pipeline.plan.polar_scale;
            for (idx, groups) in v.borrow().iter().enumerate() {
                let mode = if idx < 18 {
                    idx as u32
                } else {
                    NEURAL_CONVERT_SCALE_H as u32
                };
                let (width, height) = match mode {
                    0 | 2 | 6 => (8, 16),
                    1 if polar => (16, 16),
                    1 | 21 => (16, 8),
                    15 => (16, 16),
                    _ => (8, 8),
                };
                assert_eq!(
                    *groups,
                    [132_u32.div_ceil(width), 67_u32.div_ceil(height), 1],
                    "mode={mode}"
                );
                let mut hits = vec![0u8; 132 * 67];
                for y in 0..groups[1] * height {
                    for x in 0..groups[0] * width {
                        if x < 132 && y < 67 {
                            hits[(y * 132 + x) as usize] += 1;
                        }
                    }
                }
                assert!(hits.iter().all(|n| *n == 1));
            }
        });
    }
    #[test]
    fn each_pass_binds_its_specialized_pipeline() {
        use ash::vk::Handle;
        let (_, mut pipeline) = fixture();
        for (i, slot) in Arc::get_mut(&mut pipeline.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *slot = vk::Pipeline::from_raw(i as u64 + 1);
        }
        BINDS.with(|calls| calls.borrow_mut().clear());
        for mode in 0..18 {
            unsafe {
                pipeline.stage(vk::CommandBuffer::null(), mode, [8, 8]);
            }
        }
        BINDS.with(|calls| {
            assert_eq!(
                *calls.borrow(),
                (1..=18).map(vk::Pipeline::from_raw).collect::<Vec<_>>()
            )
        });
    }
    #[test]
    fn a_picture_with_guided_chroma_binds_its_own_conversion() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        for (i, slot) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *slot = vk::Pipeline::from_raw(i as u64 + 1);
        }
        p.params = vec![0; 840];
        for (guided, bound) in [(1, GUIDED_CONVERSION), (0, 0)] {
            p.params[837] = guided;
            BINDS.with(|v| v.borrow_mut().clear());
            unsafe {
                p.record_video(vk::CommandBuffer::null()).unwrap();
            }
            BINDS.with(|v| assert_eq!(v.borrow()[0], vk::Pipeline::from_raw(bound as u64 + 1)));
        }
    }
    #[test]
    fn restore_dispatch_precedes_conversion_and_disabled_records_the_legacy_sequence() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| assert_eq!(*v.borrow(), vec![vk::Pipeline::from_raw(1)]));
        let mut settings = p.plan.settings.clone();
        settings.deband.enabled = true;
        p.plan = Plan::new(settings, 0).unwrap();
        p.params = vec![0; 840];
        p.prepare_compression(
            1,
            Some(rpv_image::restore::level::Quantizer::h26x(
                rpv_image::restore::level::Codec::Hevc,
                40,
            )),
            0.0,
        );
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| {
            assert_eq!(
                *v.borrow(),
                vec![vk::Pipeline::from_raw(9), vk::Pipeline::from_raw(1),]
            )
        });
    }
    #[test]
    fn abandoned_recording_does_not_omit_initial_transitions() {
        TRANSITIONS.with(|n| n.set(0));
        let (_, mut pipeline) = fixture();
        unsafe {
            pipeline.record_video(vk::CommandBuffer::null()).unwrap();
            // CB-A was reset without submission: no layout transition actually ran.
            pipeline.record_video(vk::CommandBuffer::null()).unwrap();
        }
        TRANSITIONS.with(|n| {
            assert_eq!(
                n.get(),
                (pipeline.images.len() - 1) * 2,
                "every full redraw must safely discard prior internal working images while preserving encoded"
            )
        });
    }
    #[test]
    fn expired_admission_is_rechecked_before_each_recording() {
        let (owner, mut pipeline) = fixture();
        owner.check().unwrap(); // Admission when the caller prepared the frame.
        owner.admitted.store(false, Ordering::Relaxed);
        unsafe {
            assert!(matches!(
                pipeline.record_video(vk::CommandBuffer::null()),
                Err(Error::Guard(_))
            ));
            assert!(matches!(
                pipeline.record_encode(vk::CommandBuffer::null()),
                Err(Error::Guard(_))
            ));
        }
    }
    #[test]
    fn concurrent_build_returns_in_order_and_destroys_everything_on_failure() {
        let jobs: Vec<usize> = (0..18).collect();
        let built = build_concurrently(&jobs, |j| Ok(j * 10), |_| panic!("nothing to destroy"));
        assert_eq!(
            built.unwrap(),
            jobs.iter().map(|j| j * 10).collect::<Vec<_>>()
        );
        for failing in [0, 7, 17] {
            for panics in [false, true] {
                let mut destroyed = vec![];
                let result = build_concurrently(
                    &jobs,
                    |j| {
                        if j == failing && panics {
                            panic!("simulated driver panic");
                        } else if j == failing || j == 3 {
                            Err(Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))
                        } else {
                            Ok(j)
                        }
                    },
                    |j| destroyed.push(j),
                );
                destroyed.sort_unstable();
                let survivors: Vec<usize> = jobs
                    .iter()
                    .copied()
                    .filter(|&j| j != failing && j != 3)
                    .collect();
                assert_eq!(destroyed, survivors);
                let first = failing.min(3);
                match result {
                    Err(Error::Invalid("pipeline build panicked")) => {
                        assert!(panics && first == failing)
                    }
                    Err(Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)) => {
                        assert!(!panics || first == 3)
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
        // A stack larger than the address space: no worker can start, so every job is
        // built on the calling thread, in order, and a panic there is still an error.
        let caller = std::thread::current().id();
        let built = build_on_threads(
            &jobs,
            1 << 62,
            |j| {
                assert_eq!(std::thread::current().id(), caller);
                Ok(j * 10)
            },
            |_| panic!("nothing to destroy"),
        );
        assert_eq!(
            built.unwrap(),
            jobs.iter().map(|j| j * 10).collect::<Vec<_>>()
        );
        let mut destroyed = vec![];
        let result = build_on_threads(
            &jobs,
            1 << 62,
            |j| {
                if j == 5 {
                    panic!("simulated driver panic")
                } else {
                    Ok(j)
                }
            },
            |j| destroyed.push(j),
        );
        assert!(matches!(
            result,
            Err(Error::Invalid("pipeline build panicked"))
        ));
        assert_eq!(destroyed.len(), jobs.len() - 1);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn build_workers_run_five_nice_steps_below_the_caller() {
        let nice =
            || unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t) };
        let caller = nice();
        let build = build_concurrently(&[0, 1], |_| Ok(nice()), |_| {}).unwrap();
        assert_eq!(build, [(caller + 5).min(19); 2]);
        assert_eq!(nice(), caller);
    }
    #[test]
    fn identity_tone_and_marginless_clear_are_skipped_while_non_identity_dispatches() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        for (i, slot) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *slot = vk::Pipeline::from_raw(i as u64 + 1);
        }
        // Identity tone + no margins: neither clear_canvas nor stage 3 runs.
        assert!(p.plan.tone_is_clamp());
        assert!(!p.plan.has_margins());
        CLEARS.with(|c| c.set(0));
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        assert_eq!(CLEARS.with(|c| c.get()), 0);
        BINDS.with(|v| assert_eq!(*v.borrow(), vec![vk::Pipeline::from_raw(1)]));

        // Margins present -> clear_canvas runs.
        let mut s = p.plan.settings.clone();
        s.canvas = [16, 16];
        s.origin = [4, 4];
        p.plan = Plan::new(s.clone(), 0).unwrap();
        assert!(p.plan.has_margins());
        CLEARS.with(|c| c.set(0));
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        assert_eq!(CLEARS.with(|c| c.get()), 1);

        // Non-identity tone cases (measure_peak / black_nits > 0 / source != target peak) -> stage 3 runs.
        let mut mp = p.plan.settings.clone();
        mp.measure_peak = true;
        assert!(!Plan::new(mp, 0).unwrap().tone_is_clamp());

        for mutate in [
            |x: &mut crate::graph::Settings| x.target.black_nits = 0.05,
            |x: &mut crate::graph::Settings| x.source_peak_nits = 400.0,
        ] {
            let mut m = p.plan.settings.clone();
            mutate(&mut m);
            p.plan = Plan::new(m, 0).unwrap();
            assert!(!p.plan.tone_is_clamp());
            BINDS.with(|v| v.borrow_mut().clear());
            unsafe {
                p.record_video(vk::CommandBuffer::null()).unwrap();
            }
            BINDS.with(|v| assert!(v.borrow().contains(&vk::Pipeline::from_raw(4))));
        }

        // linear_fp16 stays enabled for polar / 1D / 1x, and disables on separable 2D scale.
        let mut sep = crate::graph::tests::settings([64, 48], [128, 96]);
        sep.linear_fp16 = true;
        sep.filter = rpv_image::Filter::CatmullRom;
        let sep_plan = Plan::new(sep, 0).unwrap();
        assert!(sep_plan.separable_2d());
        assert!(!sep_plan.linear_fp16());

        let mut pol = crate::graph::tests::settings([64, 48], [128, 96]);
        pol.linear_fp16 = true;
        pol.filter = rpv_image::Filter::PolarCubic;
        let pol_plan = Plan::new(pol, 0).unwrap();
        assert!(!pol_plan.separable_2d());
        assert!(pol_plan.linear_fp16());
    }

    #[test]
    fn required_passes_skips_inactive_stages_and_lazy_overlay() {
        // Basic polar SDR upscale: only conversion (0), polar scale (1), and encode (4).
        let mut basic = crate::graph::tests::settings([1920, 1080], [2560, 1440]);
        basic.filter = rpv_image::Filter::PolarCubic;
        basic.deband.enabled = false;
        basic.clean = false;
        basic.dering = false;
        basic.denoise = false;
        basic.guard = false;
        basic.edge = false;
        basic.neural = false;
        basic.chroma_guided = false;
        basic.measure_peak = false;
        let r = required_passes(&basic);
        assert!(r[0] && r[1] && r[4] && r[POLAR_ENCODE]);
        assert!(!r[2] && !r[3] && !r[5] && !r[6] && !r[7]);
        assert!(!r[8] && !r[9] && !r[10] && !r[11] && !r[12] && !r[17]);
        assert_eq!(r.iter().filter(|&&b| b).count(), 4);

        // HDR peak measurement fuses pass 6 for both FP32 and FP16 linear canvases and keeps pass 7 + 26; pass 5 stays lazy.
        let mut hdr = basic.clone();
        hdr.measure_peak = true;
        hdr.source_peak_nits = 1000.0;
        let r_hdr = required_passes(&hdr);
        assert!(r_hdr[3] && !r_hdr[6] && r_hdr[7] && r_hdr[TONE_ENCODE] && !r_hdr[5]);
        let mut hdr_fp16 = hdr.clone();
        hdr_fp16.linear_fp16 = true;
        let r_hdr_fp16 = required_passes(&hdr_fp16);
        assert!(r_hdr_fp16[3] && !r_hdr_fp16[6] && r_hdr_fp16[7] && r_hdr_fp16[TONE_ENCODE]);

        // 1:1 SDR enables CONVERT_ENCODE (+ GUIDED_CONVERT_ENCODE when chroma guided).
        let mut conv = basic.clone();
        conv.output = [1920, 1080];
        conv.canvas = [1920, 1080];
        conv.chroma_guided = true;
        let r_conv = required_passes(&conv);
        assert!(r_conv[CONVERT_ENCODE] && r_conv[GUIDED_CONVERT_ENCODE]);

        // Separable downscale enables SCALE_V_ENCODE.
        let mut down = basic.clone();
        down.filter = rpv_image::Filter::CatmullRom;
        down.output = [1280, 720];
        down.canvas = [1280, 720];
        let r_down = required_passes(&down);
        assert!(r_down[SCALE_V_ENCODE] && !r_down[POLAR_ENCODE]);

        // Restored without denoise skips pass 11, keeps 8, 9, 10, 12, 17, 18, 20.
        let mut restored = basic.clone();
        restored.deband.enabled = true;
        restored.deblock = true;
        restored.clean = true;
        restored.dering = true;
        restored.guard = true;
        restored.chroma_guided = true;
        let r_res = required_passes(&restored);
        assert!(
            r_res[8]
                && r_res[9]
                && r_res[10]
                && r_res[12]
                && r_res[17]
                && r_res[18]
                && r_res[DEBLOCK_PASS]
        );
        assert!(!r_res[11] && !r_res[5] && !r_res[6] && !r_res[7]);

        // 1x neural keeps classic restore passes for slice-bypass frames but skips deblock (pass 20).
        let mut n1x = restored.clone();
        n1x.neural = true;
        n1x.edge = false;
        let r_1x = required_passes(&n1x);
        assert!(r_1x[15] && r_1x[16] && !r_1x[DEBLOCK_PASS] && r_1x[9] && r_1x[10] && r_1x[12]);

        // 2x neural skips all classic restore passes (8..13, 16, 17, 20).
        let mut n2x = restored.clone();
        n2x.source.extent = [1280, 720];
        n2x.source.visible = [1280, 720];
        n2x.output = [2560, 1440];
        n2x.canvas = [2560, 1440];
        n2x.edge = true;
        n2x.neural = true;
        let r_2x = required_passes(&n2x);
        assert!(r_2x[4] && r_2x[14] && r_2x[15] && r_2x[DIRECT_ENCODE_2X]);
        assert!(!r_2x[0] && !r_2x[1] && !r_2x[2] && !r_2x[3] && !r_2x[5]);
        assert!(!r_2x[8] && !r_2x[9] && !r_2x[10] && !r_2x[11] && !r_2x[12] && !r_2x[13]);
        assert!(!r_2x[16] && !r_2x[17] && !r_2x[GUIDED_CONVERSION] && !r_2x[DEBLOCK_PASS]);
        assert!(!r_2x[NEURAL_CONVERT_SCALE_H]);

        // 1080p 2x -> 1440p separable downscale fuses Pass 14 + Pass 1 H into pass 21.
        let mut n2x_1080 = restored.clone();
        n2x_1080.filter = rpv_image::Filter::CatmullRom;
        n2x_1080.source.extent = [1920, 1080];
        n2x_1080.source.visible = [1920, 1080];
        n2x_1080.output = [2560, 1440];
        n2x_1080.canvas = [2560, 1440];
        n2x_1080.edge = true;
        n2x_1080.neural = true;
        let r_fused = required_passes(&n2x_1080);
        assert!(r_fused[NEURAL_CONVERT_SCALE_H] && r_fused[2] && !r_fused[14] && !r_fused[1]);
    }

    #[test]
    fn normal_sdr_recording_emits_no_all_commands_or_host_barriers() {
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        BAD_STAGES.with(|n| n.set(0));
        TRANSITIONS.with(|n| n.set(0));
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
            p.record_encode(vk::CommandBuffer::null()).unwrap();
        }
        assert_eq!(BAD_STAGES.with(|n| n.get()), 0);
        assert_eq!(TRANSITIONS.with(|n| n.get()), p.images.len());
        assert!(p.shared_slot_buffers(false));
        p.params_buffers = [0, 6, 7];
        assert!(!p.shared_slot_buffers(false));
        assert!(p.shared_slot_buffers(true));
        p.upload_buffers = [2, 8, 9];
        assert!(!p.shared_slot_buffers(true));
        assert!(!p.shared_dual_slot(true));
    }

    #[test]
    fn block_qp_map_packs_per_block_step_and_strength_and_activates_clean() {
        let (_, mut p) = fixture();
        p.plan.settings.clean = true;
        p.plan.settings.source.extent = [32, 16];
        let extent = p.plan.settings.source.extent;
        p.params = vec![0; parameter_count(extent)];
        let cols = extent[0].div_ceil(16);
        let rows = extent[1].div_ceil(16);
        let mut qps = vec![16_i32; (cols * rows) as usize];
        qps[0] = 40; // strong compression
        qps[1] = 10; // below threshold (0 strength)
        let codec = rpv_image::restore::level::Codec::Hevc;
        let step_q2: Vec<u8> = qps
            .iter()
            .map(|&qp| {
                (rpv_image::restore::level::Quantizer::h26x(codec, qp).step * 4.0)
                    .round()
                    .clamp(0.0, 255.0) as u8
            })
            .collect();
        p.set_block_qp(Some((cols, rows, codec, &step_q2)));
        assert!(
            p.clean_active(),
            "block QP map with strong blocks activates clean"
        );
        let off = block_qp_offset(extent);
        assert_eq!(p.params[BLOCK_QP_META], off as u32);
        assert_eq!(p.params[BLOCK_QP_META + 1], cols);
        assert_eq!(p.params[BLOCK_QP_META + 2], rows);
        let w0 = p.params[off];
        let (step0, str0) = (w0 & 0xff, (w0 >> 8) & 0xff);
        let (step1, str1) = ((w0 >> 16) & 0xff, (w0 >> 24) & 0xff);
        assert_eq!(step0, 255);
        assert_eq!(str0, 255);
        assert!(step1 < step0);
        assert_eq!(str1, 0);
        p.set_block_qp(None);
        assert_eq!(p.params[BLOCK_QP_META], 0);
        assert!(
            !p.clean_active(),
            "clearing block QP map without scalar quantizer deactivates clean"
        );
    }

    #[test]
    fn source_modes_include_every_source_sampling_pass() {
        for mode in [
            0,
            8,
            9,
            10,
            11,
            12,
            13,
            14,
            15,
            16,
            17,
            DIRECT_ENCODE_2X,
            DEBLOCK_PASS,
            NEURAL_CONVERT_SCALE_H,
            CONVERT_ENCODE,
        ] {
            assert!(
                SOURCE_MODES.contains(&mode),
                "mode {mode} samples bindings 1..=3 and must be updated on Input::Gpu switches"
            );
        }
        // Modes 1..=7 and 24..=26 only read internal rgb_input/buffers and must not be in SOURCE_MODES.
        for mode in (1..=7).chain(POLAR_ENCODE..=TONE_ENCODE) {
            assert!(
                !SOURCE_MODES.contains(&mode),
                "mode {mode} does not sample source views"
            );
        }
    }

    #[test]
    fn retained_cpu_upload_syncs_across_frame_in_flight_slots() {
        let (_, mut p) = fixture();
        let mut slot0_mem = vec![0u8; 64];
        let mut slot1_mem = vec![0u8; 64];
        let make_buf = |ptr: *mut u8, size: u64| Buffer {
            handle: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            owns_memory: false,
            size,
            memory_type: 0,
            mapped: ptr,
        };
        p.buffers = vec![
            make_buf(slot0_mem.as_mut_ptr(), 64),
            make_buf(slot1_mem.as_mut_ptr(), 64),
        ];
        p.upload_buffers = [0, 1, 1];
        let payload: Vec<u8> = (0u8..48).map(|i| i.wrapping_add(128)).collect();
        p.write(0, &payload).unwrap();
        p.cpu_upload_slot = Some((0, payload.len()));
        assert!(slot1_mem.iter().all(|&b| b == 0));

        // Switching to slot 1 and syncing via copy_buffer_host copies slot 0's payload into slot 1.
        p.slot = 1;
        let (src_slot, len) = p.cpu_upload_slot.unwrap();
        p.copy_buffer_host(p.upload_buffers[src_slot], p.active_upload_buf(), len)
            .unwrap();
        assert_eq!(&slot1_mem[..payload.len()], payload.as_slice());
    }

    #[test]
    fn deblock_orders_first_and_alternates_regions_across_every_combination() {
        use ash::vk::Handle;
        let q = Some(rpv_image::restore::level::Quantizer::h26x(
            rpv_image::restore::level::Codec::Hevc,
            40,
        ));
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = vk::Pipeline::from_raw(i as u64 + 1);
        }
        p.set_guard_floor(&[1.2; 8]);
        for mask in 0..32_u32 {
            let (clean, dering, denoise, guard, deband) = (
                mask & 1 != 0,
                mask & 2 != 0,
                mask & 4 != 0,
                mask & 8 != 0,
                mask & 16 != 0,
            );
            let mut s = p.plan.settings.clone();
            s.deblock = true;
            s.clean = clean;
            s.dering = dering;
            s.denoise = denoise;
            s.guard = guard;
            s.deband.enabled = deband;
            p.plan = Plan::new(s, 0).unwrap();
            p.prepare_compression(1, if clean { q } else { None }, 0.0);
            p.restore_flags();
            assert!(p.deblock_active());
            assert_eq!(p.params[838] & 2048, 2048);
            let active = [true, clean, dering, denoise, guard, deband];
            let count = active.iter().filter(|on| **on).count();
            // Deblock is stage 0: writes region 0 iff total active stages is odd.
            assert_eq!((p.params[838] >> 12) & 1, u32::from(count % 2 == 0));
            // Bit 2 of params[835] is 0 only when `clean` is the sole stage after deblock.
            let clean_last = clean && !dering && !denoise && !guard && !deband;
            assert_eq!((p.params[835] >> 2) & 1, u32::from(!clean_last));
            let mut expected = vec![vk::Pipeline::from_raw(DEBLOCK_PASS as u64 + 1)];
            if clean {
                expected.push(vk::Pipeline::from_raw(10));
            }
            if dering {
                expected.push(vk::Pipeline::from_raw(if denoise || guard {
                    13
                } else {
                    11
                }));
            }
            if denoise {
                expected.push(vk::Pipeline::from_raw(12));
            }
            if guard {
                expected.push(vk::Pipeline::from_raw(18));
            }
            if deband {
                expected.push(vk::Pipeline::from_raw(9));
            }
            expected.push(vk::Pipeline::from_raw(1));
            BINDS.with(|v| v.borrow_mut().clear());
            unsafe {
                p.record_video(vk::CommandBuffer::null()).unwrap();
            }
            BINDS.with(|v| assert_eq!(*v.borrow(), expected, "mask={mask}"));
        }
    }

    #[test]
    fn neural_1x_slice_bypass_never_binds_uncompiled_deblock_pass() {
        use ash::vk::Handle;
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        let mut s = p.plan.settings.clone();
        s.neural = true;
        s.edge = false;
        s.deblock = true;
        s.clean = true;
        s.dering = true;
        s.guard = true;
        s.deband.enabled = true;
        let req = required_passes(&s);
        assert!(!req[DEBLOCK_PASS]);
        p.plan = Plan::new(s, 0).unwrap();
        // Populate ONLY passes marked required by `required_passes`; any missing pass stays null.
        for (i, pipeline) in Arc::get_mut(&mut p.shaders)
            .unwrap()
            .pipelines
            .iter_mut()
            .enumerate()
        {
            *pipeline = if req[i] {
                vk::Pipeline::from_raw(i as u64 + 1)
            } else {
                vk::Pipeline::null()
            };
        }
        p.sliced = Some(Sliced {
            hold: 0,
            upload: 0,
            params: 0,
            needs_work_image_layout: false,
            hold_id: None,
            bypass: true,
            ping_pong: false,
            hold_slot: 0,
            dup_check_pending: false,
            dup_reused: false,
        });
        p.restore_flags();
        assert!(!p.deblock_active());
        assert!(p.dering_active());
        BINDS.with(|v| v.borrow_mut().clear());
        unsafe {
            p.record_video(vk::CommandBuffer::null()).unwrap();
        }
        BINDS.with(|v| {
            let binds = v.borrow();
            assert!(!binds.is_empty());
            assert!(
                binds.iter().all(|h| *h != vk::Pipeline::null()),
                "bypass bound an uncompiled VK_NULL_HANDLE pipeline: {binds:?}"
            );
            assert!(!binds.contains(&vk::Pipeline::from_raw(DEBLOCK_PASS as u64 + 1)));
        });
    }

    #[test]
    fn sliced_adopt_ready_swaps_ping_pong_slot_and_rejects_non_ping_pong() {
        struct MockNet {
            slot: usize,
        }
        impl NeuralNet for MockNet {
            fn input(&self) -> (vk::Buffer, u64) {
                (vk::Buffer::null(), 0)
            }
            fn output(&self) -> (vk::Buffer, u64) {
                (vk::Buffer::null(), 0)
            }
            fn output_slot(&self) -> usize {
                self.slot
            }
            fn set_output_slot(&mut self, slot: usize) {
                self.slot = slot;
            }
            fn preserves_input(&self) -> bool {
                true
            }
            fn output_size(&self) -> [u32; 3] {
                [3, 16, 16]
            }
            fn steps(&self) -> usize {
                1
            }
            unsafe fn record(
                &mut self,
                _cb: vk::CommandBuffer,
                _steps: std::ops::Range<usize>,
            ) -> Result<()> {
                Ok(())
            }
        }
        let (_, mut p) = fixture();
        p.neural = Some(Box::new(MockNet { slot: 0 }));
        p.sliced = Some(Sliced {
            hold: 0,
            upload: 0,
            params: 0,
            needs_work_image_layout: false,
            hold_id: None,
            bypass: true,
            ping_pong: false,
            hold_slot: 0,
            dup_check_pending: false,
            dup_reused: false,
        });
        assert!(!p.sliced_is_ping_pong());
        assert!(!p.sliced_adopt_ready(42));
        assert!(!p.sliced_holds(42));

        p.sliced.as_mut().unwrap().ping_pong = true;
        assert!(p.sliced_is_ping_pong());
        assert!(p.sliced_adopt_ready(42));
        assert!(p.sliced_holds(42));
        assert!(!p.sliced_makes_whole());
        assert_eq!(p.neural.as_ref().unwrap().output_slot(), 1);
        assert_eq!(p.sliced.as_ref().unwrap().hold_slot, 0);
        assert!(!p.sliced.as_ref().unwrap().bypass);
    }

    #[test]
    fn probe_partition_handles_hits_partial_misses_full_misses_and_errors() {
        use ash::vk::Handle as _;
        let p1 = vk::Pipeline::from_raw(101);
        let p3 = vk::Pipeline::from_raw(303);

        let (hits, misses) = partition_probe_results(Ok(vec![p1, p3]), 2).unwrap();
        assert_eq!(hits, vec![p1, p3]);
        assert!(misses.is_empty());

        let (hits, misses) = partition_probe_results(
            Err((
                vec![p1, vk::Pipeline::null(), p3],
                vk::Result::PIPELINE_COMPILE_REQUIRED,
            )),
            3,
        )
        .unwrap();
        assert_eq!(hits, vec![p1, vk::Pipeline::null(), p3]);
        assert_eq!(misses, vec![1]);

        let (hits, misses) = partition_probe_results(
            Err((
                vec![vk::Pipeline::null(), vk::Pipeline::null()],
                vk::Result::PIPELINE_COMPILE_REQUIRED,
            )),
            2,
        )
        .unwrap();
        assert_eq!(hits, vec![vk::Pipeline::null(), vk::Pipeline::null()]);
        assert_eq!(misses, vec![0, 1]);

        let err = partition_probe_results(
            Err((
                vec![p1, vk::Pipeline::null()],
                vk::Result::ERROR_OUT_OF_HOST_MEMORY,
            )),
            2,
        )
        .unwrap_err();
        assert_eq!(err.0, vec![p1, vk::Pipeline::null()]);
        assert_eq!(err.1, vk::Result::ERROR_OUT_OF_HOST_MEMORY);
    }

    #[test]
    fn skip_uv_copy_decouples_inert_denoise_and_guard_chroma_without_hazards() {
        let (_, mut p) = fixture();
        p.params = vec![0; 840];
        for mask in 0..64_u32 {
            let (deblock, clean, dering, denoise, guard, deband) = (
                mask & 1 != 0,
                mask & 2 != 0,
                mask & 4 != 0,
                mask & 8 != 0,
                mask & 16 != 0,
                mask & 32 != 0,
            );
            let mut s = p.plan.settings.clone();
            s.deblock = deblock;
            s.clean = clean;
            s.dering = dering;
            s.denoise = denoise;
            s.guard = guard;
            s.deband.enabled = deband;
            p.plan = Plan::new(s, 0).unwrap();
            p.set_guard_floor(&[0.5; 8]);
            p.prepare_compression(
                1,
                Some(rpv_image::restore::level::Quantizer::h26x(
                    rpv_image::restore::level::Codec::Hevc,
                    40,
                )),
                0.5,
            );
            p.restore_flags();

            let guard_ran = p.guard_active();
            assert_eq!(
                guard_ran,
                guard && (deblock || clean || dering || denoise),
                "unexpected guard_active for mask {mask:#08b}"
            );
            let skip = (p.params[838] & (1 << 14)) != 0;
            let sample_m = (p.params[838] >> 15) & 3;
            let deband_m = (p.params[838] >> 17) & 3;
            if !denoise && !guard_ran {
                assert!(
                    !skip,
                    "skip_uv set with neither denoise nor guard on mask {mask:#08b}"
                );
                continue;
            }
            let stages = [deblock, clean, dering, denoise, guard_ran, deband];
            let count = stages.iter().filter(|&&b| b).count();
            let region = |idx: usize| {
                let before = stages[..idx].iter().filter(|&&b| b).count();
                u32::from((count - before) % 2 == 0)
            };
            let last_chroma = if dering {
                Some((2, region(2)))
            } else if clean {
                Some((1, region(1)))
            } else if deblock {
                Some((0, region(0)))
            } else {
                None
            };
            let hazard = deband && matches!(last_chroma, Some((_, 0)));
            assert_eq!(
                skip, !hazard,
                "mask {mask:#08b}: skip={skip}, hazard={hazard}"
            );
            if skip {
                if deband {
                    let expected_dm = match last_chroma {
                        None => 0,
                        Some((1, 1)) => 2,
                        Some((_, 1)) => 1,
                        Some(_) => unreachable!(),
                    };
                    assert_eq!(deband_m, expected_dm, "mask {mask:#08b} deband_m");
                } else {
                    let expected_sm = match last_chroma {
                        None => 0,
                        Some((1, _)) => 3,
                        Some((_, r)) => 1 + r,
                    };
                    assert_eq!(sample_m, expected_sm, "mask {mask:#08b} sample_m");
                }
            }
        }
    }

    #[test]
    fn compile_compute_pipelines_returns_cancelled_before_touching_device() {
        let owner = NullOwner {
            device: vk::Device::null(),
        };
        struct NullOwner {
            device: vk::Device,
        }
        unsafe impl DeviceOwner for NullOwner {
            fn device(&self) -> &ash::Device {
                unreachable!("cancelled call must not touch Vulkan device");
            }
            fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
                unreachable!()
            }
            fn format(&self, _format: vk::Format) -> vk::FormatProperties {
                unreachable!()
            }
            fn limits(&self) -> vk::PhysicalDeviceLimits {
                unreachable!()
            }
            fn check(&self) -> Result<()> {
                let _ = self.device;
                Ok(())
            }
        }
        let stop = AtomicBool::new(true);
        let words = [0x0723_0203u32, 0, 0, 0, 0];
        let spec = ComputePipelineSpec {
            layout: vk::PipelineLayout::null(),
            words: &words,
            entry: c"main",
            flags: vk::PipelineCreateFlags::empty(),
            required_subgroup_size: None,
        };
        let res = unsafe {
            compile_compute_pipelines_cached_cancellable(&owner, &[spec], false, Some(&stop))
        };
        assert!(matches!(res, Err(Error::Cancelled)));
        let empty_res = unsafe {
            compile_compute_pipelines_cached_cancellable(&owner, &[], false, Some(&stop))
        };
        assert!(empty_res.unwrap().is_empty());
    }

    #[test]
    fn steady_mix_params_and_plan_binding_are_valid() {
        let (_, p) = fixture();
        let mut s = p.plan.settings.clone();
        let r = required_passes(&s);
        assert!(!r[27], "slot 27 stays reserved for restore2x-anime-v4");
        s.canvas = [1280, 720];
        let plan = Plan::new(s, 0).unwrap();
        assert_eq!(
            plan.bindings(STEADY_MIX_LINEAR),
            (plan.linear_index, plan.linear_index)
        );

        // Verify encode_steady_mix_words encodes words 292..296 and rejects NaN.
        let mix = SteadyMix {
            weight_b: 0.5,
            v_eff_px: [4.0, -0.0],
            pan_align: true,
        };
        let (w_lo, w_hi) = Pipeline::encode_steady_mix_words(mix).unwrap();
        assert_eq!(f32::from_bits(w_lo[0]), 0.5);
        assert_eq!(f32::from_bits(w_lo[1]), 4.0);
        assert_eq!(f32::from_bits(w_hi[0]), 0.0);
        assert_eq!(w_hi[0], 0, "-0.0 normalized to +0.0");
        assert_eq!(w_hi[1], 1);

        let bad = SteadyMix {
            weight_b: f32::NAN,
            v_eff_px: [0.0, 0.0],
            pan_align: false,
        };
        assert!(Pipeline::encode_steady_mix_words(bad).is_err());

        // Verify weight clamping and pan_align = false encoding.
        let clamped = SteadyMix {
            weight_b: 1.5,
            v_eff_px: [-2.0, 3.0],
            pan_align: false,
        };
        let (c_lo, c_hi) = Pipeline::encode_steady_mix_words(clamped).unwrap();
        assert_eq!(f32::from_bits(c_lo[0]), 1.0);
        assert_eq!(c_hi[1], 0);
    }
}
