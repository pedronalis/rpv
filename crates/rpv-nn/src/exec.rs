//! The GPU executor: one set of compute dispatches per op, everything created in `Plan::new`.
use crate::{
    Activation, Error, Model, NN_BUDGET, Op, Operand, Result, coop_spv,
    int8::Forms,
    inv, pack,
    plan::tensor_bytes,
    variant::{Epi, Key},
};
use ash::vk::{self, TaggedStructure as _};
use rpv_image_vk::production::DeviceOwner;
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
};

/// Arithmetic of the convolutions: float32, or the int8 simulation of `lab/nn/FORMAT.md` (a model without an
/// `int8` header key has no int8 form).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    Fp32,
    Int8,
}

const PUSH_WORDS: usize = 24;
const BINDINGS: u32 = 6;
const SHADERS: [&[u8]; 10] = [
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-shuffle.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-unshuffle.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-elementwise.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-concat.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-quant.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-concatq.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-bundle.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv-same3.spv.z")),
    include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv-group1.spv.z")),
];
include!(concat!(env!("OUT_DIR"), "/nn-variants.rs"));
const CONV: usize = 0;
const SHUFFLE: usize = 1;
const UNSHUFFLE: usize = 2;
const ELEMENTWISE: usize = 3;
const CONCAT: usize = 4;
const QUANT: usize = 5;
const CONCATQ: usize = 6;
/// Leaky ReLU and the residual add with the int8 skip of a bundle part, outside a variant.
const BUNDLE: usize = 7;
const CONV_SAME3: usize = 8;
const CONV_GROUP1: usize = 9;

/// Row band grain: a step that costs more than this is recorded as bands of rows of its output.
pub const BAND_GRAIN_MS: f64 = 0.5;
/// The most bands one step is cut into.
pub const MAX_BANDS: u32 = 16;

/// Bands per step for the measured `costs`: `ceil(cost / grain)` capped at `cap`; a cost at or under the grain
/// (or not a number) stays whole. Whether a step can be banded at all is `Plan::split_bands`'s question.
pub fn band_counts(costs: &[f64], grain: f64, cap: u32) -> Vec<u32> {
    costs
        .iter()
        .map(|&c| {
            if c > grain {
                ((c / grain).ceil() as u32).clamp(1, cap.max(1))
            } else {
                1
            }
        })
        .collect()
}

/// One dispatch: pipeline, the buffers of bindings 0..=3 (sources), 4 (destination) and 5 (weights).
/// `base` is the first workgroup of a row band (`vkCmdDispatchBase`: the shader's global invocation id already
/// includes it, so a band runs the unchanged shader); `chain` marks a band that reads nothing the band before
/// it writes, so no barrier separates them. Both are zero/false in a plan that was never split.
#[derive(Clone)]
struct Dispatch {
    pipeline: usize,
    buffers: [usize; 6],
    push: [u8; PUSH_WORDS * 4],
    groups: [u32; 3],
    base: [u32; 3],
    chain: bool,
    sets: [vk::DescriptorSet; 2],
}

/// The pipelines that run a convolution (generic and packed variants): the ones a step is banded by.
fn is_conv(pipeline: usize) -> bool {
    matches!(pipeline, CONV | CONV_SAME3 | CONV_GROUP1) || pipeline >= SHADERS.len()
}

/// Shared compute pipeline bank across plans on the same device (e.g. RIFE's head + 5 blocks).
/// Owns one descriptor set layout, one pipeline layout, and every compiled pipeline keyed by
/// shader identity so repeated base/variant shaders compile at most once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PipelineId {
    Base(usize),
    Variant(Key, u32, bool, u8, bool),
    Fused2(u32, u32, bool, bool),
}

#[derive(Clone, Copy)]
struct GatePipeline {
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

pub struct PipelineBank {
    owner: Arc<dyn DeviceOwner>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipelines: Mutex<HashMap<PipelineId, vk::Pipeline>>,
    gate: Mutex<Option<GatePipeline>>,
}

impl PipelineBank {
    pub fn new(owner: Arc<dyn DeviceOwner>) -> Result<Self> {
        let d = owner.device();
        let bindings: Vec<_> = (0..BINDINGS)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let mut bank = Self {
            owner: owner.clone(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pipelines: Mutex::new(HashMap::new()),
            gate: Mutex::new(None),
        };
        unsafe {
            bank.set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            bank.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[bank.set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(PUSH_WORDS as u32 * 4)]),
                None,
            )?;
        }
        Ok(bank)
    }

    fn gate_pipeline(&self) -> Result<GatePipeline> {
        let mut slot = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gp) = *slot {
            return Ok(gp);
        }
        let d = self.owner.device();
        let bindings: Vec<_> = (0..3u32)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let words = crate::decode_spv(include_bytes!(concat!(env!("OUT_DIR"), "/nn-gate.spv.z")))?;
        unsafe {
            let set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let layout = match d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(8)]),
                None,
            ) {
                Ok(l) => l,
                Err(e) => {
                    d.destroy_descriptor_set_layout(set_layout, None);
                    return Err(e.into());
                }
            };
            let module = match d
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
            {
                Ok(m) => m,
                Err(e) => {
                    d.destroy_pipeline_layout(layout, None);
                    d.destroy_descriptor_set_layout(set_layout, None);
                    return Err(e.into());
                }
            };
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(c"main");
            let cache_guard = self
                .owner
                .pipeline_cache()
                .map(|c| c.write().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            let made = d.create_compute_pipelines(
                cache,
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(layout)
                    .stage(stage)],
                None,
            );
            drop(cache_guard);
            d.destroy_shader_module(module, None);
            let pipeline = match made {
                Ok(v) => v[0],
                Err((partial, e)) => {
                    for p in partial {
                        d.destroy_pipeline(p, None);
                    }
                    d.destroy_pipeline_layout(layout, None);
                    d.destroy_descriptor_set_layout(set_layout, None);
                    return Err(e.into());
                }
            };
            let gp = GatePipeline {
                set_layout,
                layout,
                pipeline,
            };
            *slot = Some(gp);
            Ok(gp)
        }
    }

    fn prepare_spv(&self, id: PipelineId) -> Result<(Vec<u32>, bool, bool)> {
        let need_sg32 = self.owner.coop_matrix_needs_subgroup_size_control();
        Ok(match id {
            PipelineId::Base(idx) => (
                crate::decode_spv(SHADERS[idx])?,
                false,
                matches!(idx, CONV | CONV_SAME3 | CONV_GROUP1),
            ),
            PipelineId::Variant(k, k_tile, prelu_neg1, grid_hint, pad_src_32) if k_tile > 0 => (
                coop_spv::emit_conv(k, k_tile, prelu_neg1, grid_hint, pad_src_32),
                need_sg32,
                true,
            ),
            PipelineId::Fused2(ch, k_tile, neg1_a, neg1_b) => (
                coop_spv::emit_conv2_fused(ch, k_tile, neg1_a, neg1_b),
                need_sg32,
                true,
            ),
            PipelineId::Variant(k, _, _, _, _) => {
                let bytes = VARIANTS
                    .iter()
                    .find(|(v, _)| *v == k)
                    .expect("a used key has a variant")
                    .1;
                (crate::decode_spv(bytes)?, false, true)
            }
        })
    }

    fn precompile(&self, ids: &[PipelineId]) -> Result<()> {
        let missing: Vec<PipelineId> = {
            let map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            let mut missing = Vec::new();
            for &id in ids {
                if !map.contains_key(&id) && !missing.contains(&id) {
                    missing.push(id);
                }
            }
            missing
        };
        if missing.is_empty() {
            return Ok(());
        }
        if missing.len() == 1 {
            self.get_or_create(missing[0])?;
            return Ok(());
        }
        let mut prepared = Vec::with_capacity(missing.len());
        for &id in &missing {
            prepared.push(self.prepare_spv(id)?);
        }
        let specs: Vec<rpv_image_vk::production::ComputePipelineSpec<'_>> = prepared
            .iter()
            .map(
                |(words, req_sg32, dispatch_base)| rpv_image_vk::production::ComputePipelineSpec {
                    layout: self.layout,
                    words,
                    entry: c"main",
                    flags: if *dispatch_base {
                        vk::PipelineCreateFlags::DISPATCH_BASE
                    } else {
                        vk::PipelineCreateFlags::empty()
                    },
                    required_subgroup_size: req_sg32.then_some(32),
                },
            )
            .collect();
        let built = unsafe {
            rpv_image_vk::production::compile_compute_pipelines_cached(&*self.owner, &specs, false)?
        };
        let d = self.owner.device();
        let mut map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        for (id, pipe) in missing.into_iter().zip(built) {
            match map.entry(id) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(pipe);
                }
                std::collections::hash_map::Entry::Occupied(_) => unsafe {
                    d.destroy_pipeline(pipe, None);
                },
            }
        }
        Ok(())
    }

    fn get_or_create(&self, id: PipelineId) -> Result<vk::Pipeline> {
        {
            let map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&p) = map.get(&id) {
                return Ok(p);
            }
        }
        let d = self.owner.device();
        let (words, req_sg32, dispatch_base) = self.prepare_spv(id)?;
        let pipeline = unsafe {
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let mut sg32_info = vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default()
                .required_subgroup_size(32);
            let mut stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(c"main");
            if req_sg32 {
                stage = stage.push(&mut sg32_info);
            }
            let cache_guard = self
                .owner
                .pipeline_cache()
                .map(|c| c.write().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            let made = d.create_compute_pipelines(
                cache,
                &[vk::ComputePipelineCreateInfo::default()
                    // The convolutions run in row bands by `vkCmdDispatchBase`.
                    .flags(if dispatch_base {
                        vk::PipelineCreateFlags::DISPATCH_BASE
                    } else {
                        vk::PipelineCreateFlags::empty()
                    })
                    .layout(self.layout)
                    .stage(stage)],
                None,
            );
            drop(cache_guard);
            d.destroy_shader_module(module, None);
            match made {
                Ok(v) => v[0],
                Err((partial, e)) => {
                    for p in partial {
                        d.destroy_pipeline(p, None);
                    }
                    return Err(e.into());
                }
            }
        };
        let mut map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = map.get(&id) {
            unsafe { d.destroy_pipeline(pipeline, None) };
            return Ok(existing);
        }
        map.insert(id, pipeline);
        Ok(pipeline)
    }

    pub(crate) fn compiled_count(&self) -> usize {
        self.pipelines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

impl Drop for PipelineBank {
    fn drop(&mut self) {
        let d = self.owner.device();
        let pipelines = self.pipelines.get_mut().unwrap_or_else(|e| e.into_inner());
        let gate = self
            .gate
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        unsafe {
            for (_, p) in pipelines.drain() {
                d.destroy_pipeline(p, None);
            }
            if let Some(gp) = gate {
                d.destroy_pipeline(gp.pipeline, None);
                d.destroy_pipeline_layout(gp.layout, None);
                d.destroy_descriptor_set_layout(gp.set_layout, None);
            }
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

/// Shared device-local activation scratch pool across multiple sequential plans (`Rife`'s head +
/// 5 blocks). Only holds intermediate buffers whose lifetimes do not extend past a single plan.
pub(crate) struct ScratchPool {
    owner: Arc<dyn DeviceOwner>,
    buffers: Vec<vk::Buffer>,
    memories: Vec<vk::DeviceMemory>,
}

impl ScratchPool {
    pub(crate) fn new_unallocated(
        owner: Arc<dyn DeviceOwner>,
        sizes: &[u64],
        max_storage_buffer_range: u32,
        total_used: &mut u64,
    ) -> Result<Self> {
        let d = owner.device();
        let mut pool = Self {
            owner: owner.clone(),
            buffers: Vec::with_capacity(sizes.len()),
            memories: Vec::new(),
        };
        for &size in sizes {
            let buf = create_buffer(d, size)?;
            pool.buffers.push(buf);
            let req = unsafe { d.get_buffer_memory_requirements(buf) };
            if req.size > u64::from(max_storage_buffer_range) {
                return Err(inv(
                    "a scratch buffer exceeds the storage buffer range of the device",
                ));
            }
            *total_used = total_used.saturating_add(req.size);
        }
        Ok(pool)
    }

    pub(crate) fn allocate(&mut self, prefs: &[vk::MemoryPropertyFlags]) -> Result<()> {
        self.memories = allocate_buffers_suballocated(&*self.owner, &self.buffers, prefs)?;
        Ok(())
    }

    pub(crate) fn buffer(&self, slot: usize) -> vk::Buffer {
        self.buffers[slot]
    }
}

impl Drop for ScratchPool {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &buffer in &self.buffers {
                d.destroy_buffer(buffer, None);
            }
            for &memory in &self.memories {
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
        }
    }
}

struct DupGate {
    gp: GatePipeline,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    template: (vk::Buffer, vk::DeviceMemory),
    indirect: (vk::Buffer, vk::DeviceMemory),
    offsets: Vec<Vec<u64>>,
    total_dispatches: u32,
    flag_word: u32,
}

/// A model bound to a device for one input size. Owns every buffer it allocated and retains
/// a shared [`PipelineBank`] (and optional shared [`ScratchPool`]) for its compute pipelines.
/// The caller keeps the device alive and idle (no submitted work using the plan) until the plan is dropped.
pub struct Plan {
    owner: Arc<dyn DeviceOwner>,
    bank: Arc<PipelineBank>,
    _scratch: Option<Arc<ScratchPool>>,
    slot: usize,
    /// Activation buffers, then the weights (only buffers owned by this `Plan`).
    buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
    /// Suballocated device-local memory blocks shared across this plan's activation buffers.
    shared_memories: Vec<vk::DeviceMemory>,
    /// Non-owning copies of handles kept alive by `bank`; unused base slots are `VK_NULL_HANDLE`.
    pipelines: Vec<vk::Pipeline>,
    pool: vk::DescriptorPool,
    steps: Vec<Vec<Dispatch>>,
    input: (vk::Buffer, u64),
    outputs: [(vk::Buffer, u64); 2],
    input_shape: [u32; 3],
    output_size: [u32; 3],
    allocated: u64,
    generic: usize,
    banded: bool,
    /// The input buffer holds packed int8 codes (an int8-codes bundle part whose first convolution runs a variant).
    input_packed: bool,
    /// The input buffer stays untouched across runs (`keep_input = true`).
    keep_input: bool,
    /// The output buffer holds tightly packed scalar luma floats (4x smaller than vec4 per pixel).
    luma_only: bool,
    dup_gate: Option<DupGate>,
}

pub(crate) struct PreparedPlan {
    pub(crate) layout: crate::plan::Layout,
    pub(crate) blob: Vec<u32>,
    steps: Vec<Vec<Dispatch>>,
    pub(crate) used: Vec<PipelineId>,
    pub(crate) weights: usize,
    pub(crate) input_shape: [u32; 3],
    pub(crate) output_size: [u32; 3],
    pub(crate) generic: usize,
    pub(crate) input_packed: bool,
    pub(crate) keep_input: bool,
    pub(crate) luma_only: bool,
    pub(crate) output_idx: usize,
    #[allow(dead_code)]
    pub(crate) coop_k_tile: u32,
    pub(crate) pad_input_32: bool,
}

impl PreparedPlan {
    /// Returns `(dst_buf_idx, [w_off, b_off, out_scale_bits, c0_bits])` for a single-dispatch variant step.
    pub(crate) fn step_pdst_and_conv_push(&self, step: usize) -> Option<(usize, [u32; 4])> {
        let [d] = self.steps.get(step)?.as_slice() else {
            return None;
        };
        let word = |i: usize| u32::from_le_bytes(d.push[i * 4..i * 4 + 4].try_into().unwrap());
        Some((d.buffers[1], [word(2), word(4), word(5), word(6)]))
    }

    /// Returns `src` buffer index for a single-dispatch variant step.
    pub(crate) fn step_src_buf(&self, step: usize) -> Option<usize> {
        let [d] = self.steps.get(step)?.as_slice() else {
            return None;
        };
        Some(d.buffers[0])
    }

    pub(crate) fn step_count(&self) -> usize {
        self.steps.len()
    }
}

pub(crate) fn memory_type(
    memory: &vk::PhysicalDeviceMemoryProperties,
    bits: u32,
    preferences: &[vk::MemoryPropertyFlags],
) -> Option<u32> {
    preferences.iter().find_map(|flags| {
        (0..memory.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && memory.memory_types[i as usize]
                    .property_flags
                    .contains(*flags)
        })
    })
}

pub(crate) fn host_flags() -> [vk::MemoryPropertyFlags; 2] {
    let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    [host | vk::MemoryPropertyFlags::DEVICE_LOCAL, host]
}

pub(crate) fn create_buffer_with_usage(
    d: &ash::Device,
    size: u64,
    usage: vk::BufferUsageFlags,
) -> Result<vk::Buffer> {
    Ok(unsafe {
        d.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(size.max(16))
                .usage(usage),
            None,
        )?
    })
}

pub(crate) fn create_buffer(d: &ash::Device, size: u64) -> Result<vk::Buffer> {
    create_buffer_with_usage(
        d,
        size,
        vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::TRANSFER_SRC
            | vk::BufferUsageFlags::TRANSFER_DST,
    )
}

/// Allocates memory for a read-only GPU buffer (`weights` or RIFE `PRM`) and fills it with
/// `bytes`. Prefers pure `DEVICE_LOCAL` uploaded via a temporary staging buffer when the owner
/// exposes a transfer queue, avoiding PCIe/BAR spillover on GPUs without ReBAR.
pub(crate) fn upload_initial(
    owner: &dyn DeviceOwner,
    buffer: vk::Buffer,
    bytes: &[u8],
) -> Result<vk::DeviceMemory> {
    let d = owner.device();
    if let Some((queue, family)) = owner.transfer_queue() {
        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        let memory = allocate_for(owner, buffer, &local)?;
        if !bytes.is_empty()
            && let Err(e) = upload(owner, queue, family, buffer, bytes)
        {
            unsafe { d.free_memory(memory, None) };
            return Err(e);
        }
        return Ok(memory);
    }
    let memory = allocate_for(owner, buffer, &host_flags())?;
    if !bytes.is_empty() {
        unsafe {
            let size = d.get_buffer_memory_requirements(buffer).size;
            let ptr = match d.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) {
                Ok(p) => p.cast::<u8>(),
                Err(e) => {
                    d.free_memory(memory, None);
                    return Err(e.into());
                }
            };
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            d.unmap_memory(memory);
        }
    }
    Ok(memory)
}

/// Memory for `buffer` from the first preferred type; mapped contents are not touched.
pub(crate) fn allocate_for(
    owner: &dyn DeviceOwner,
    buffer: vk::Buffer,
    preferences: &[vk::MemoryPropertyFlags],
) -> Result<vk::DeviceMemory> {
    let d = owner.device();
    unsafe {
        let req = d.get_buffer_memory_requirements(buffer);
        let ty = memory_type(&owner.memory(), req.memory_type_bits, preferences)
            .ok_or_else(|| inv("no suitable memory type"))?;
        let memory = d.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(ty),
            None,
        )?;
        if let Err(e) = d.bind_buffer_memory(buffer, memory, 0) {
            d.free_memory(memory, None);
            return Err(e.into());
        }
        Ok(memory)
    }
}

/// Suballocates `buffers` into one `vk::DeviceMemory` slab per compatible memory type index.
fn allocate_buffers_suballocated(
    owner: &dyn DeviceOwner,
    buffers: &[vk::Buffer],
    preferences: &[vk::MemoryPropertyFlags],
) -> Result<Vec<vk::DeviceMemory>> {
    if buffers.is_empty() {
        return Ok(Vec::new());
    }
    let d = owner.device();
    let mem_props = owner.memory();
    let mut groups: HashMap<u32, Vec<(vk::Buffer, u64, u64)>> = HashMap::new();
    for &buf in buffers {
        let req = unsafe { d.get_buffer_memory_requirements(buf) };
        let ty = memory_type(&mem_props, req.memory_type_bits, preferences)
            .ok_or_else(|| inv("no suitable memory type"))?;
        let list = groups.entry(ty).or_default();
        let tail = list.last().map_or(0, |&(_, off, sz)| off + sz);
        let off = tail.next_multiple_of(req.alignment.max(1));
        list.push((buf, off, req.size));
    }
    let mut memories = Vec::with_capacity(groups.len());
    let res = (|| -> Result<()> {
        for (ty, list) in groups {
            let total = list.last().map_or(0, |&(_, off, sz)| off + sz);
            let mem = unsafe {
                d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(total)
                        .memory_type_index(ty),
                    None,
                )?
            };
            memories.push(mem);
            for (buf, off, _) in list {
                unsafe { d.bind_buffer_memory(buf, mem, off)? };
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        unsafe {
            for mem in memories {
                d.free_memory(mem, None);
            }
        }
        return Err(e);
    }
    Ok(memories)
}

/// Stages and uploads multiple device-local buffers in one host staging allocation and one submission.
pub(crate) struct UploadBatch<'a> {
    jobs: Vec<(vk::Buffer, &'a [u8])>,
}

impl<'a> UploadBatch<'a> {
    pub(crate) fn new() -> Self {
        Self { jobs: Vec::new() }
    }

    pub(crate) fn push(&mut self, dst: vk::Buffer, bytes: &'a [u8]) {
        if !bytes.is_empty() {
            self.jobs.push((dst, bytes));
        }
    }

    pub(crate) fn execute(self, owner: &dyn DeviceOwner) -> Result<()> {
        if self.jobs.is_empty() {
            return Ok(());
        }
        let d = owner.device();
        let Some((queue, queue_family)) = owner.transfer_queue() else {
            // Host-visible fallback is already allocated by the caller when `transfer_queue()` is `None`;
            // allocate/upload via `upload_initial`-style map isn't needed here since callers only use
            // `UploadBatch` with `DEVICE_LOCAL` when `transfer_queue()` is `Some`.
            return Err(inv("UploadBatch requires a transfer queue"));
        };
        let mut offsets = Vec::with_capacity(self.jobs.len());
        let mut total = 0u64;
        for &(_, bytes) in &self.jobs {
            total = total.next_multiple_of(16);
            offsets.push(total);
            total = total
                .checked_add(bytes.len() as u64)
                .ok_or_else(|| inv("upload batch too large"))?;
        }
        let stage = create_buffer(d, total)?;
        let mut in_flight = false;
        let result = allocate_for(owner, stage, &host_flags()).and_then(|memory| {
            let r = (|| unsafe {
                let ptr = d
                    .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?
                    .cast::<u8>();
                for (&(_, bytes), &off) in self.jobs.iter().zip(&offsets) {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        ptr.add(off as usize),
                        bytes.len(),
                    );
                }
                d.unmap_memory(memory);
                let (res, still_in_flight) =
                    one_shot_tracked(owner, queue, queue_family, &mut |cb| {
                        for (&(dst, bytes), &off) in self.jobs.iter().zip(&offsets) {
                            let region = [vk::BufferCopy::default()
                                .src_offset(off)
                                .dst_offset(0)
                                .size(bytes.len() as u64)];
                            d.cmd_copy_buffer(cb, stage, dst, &region);
                        }
                        Ok(())
                    });
                in_flight = still_in_flight;
                res
            })();
            if !in_flight {
                unsafe { d.free_memory(memory, None) };
            }
            r
        });
        if !in_flight {
            unsafe { d.destroy_buffer(stage, None) };
        }
        result
    }
}

pub(crate) fn barrier(d: &ash::Device, cb: vk::CommandBuffer) {
    let stages = vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER;
    unsafe {
        d.cmd_pipeline_barrier(
            cb,
            stages,
            stages,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(
                    vk::AccessFlags::SHADER_READ
                        | vk::AccessFlags::SHADER_WRITE
                        | vk::AccessFlags::TRANSFER_READ
                        | vk::AccessFlags::TRANSFER_WRITE,
                )],
            &[],
            &[],
        );
    }
}

/// Narrow compute-only memory barrier between consecutive compute dispatches.
pub(crate) fn barrier_compute(d: &ash::Device, cb: vk::CommandBuffer) {
    let stage = vk::PipelineStageFlags::COMPUTE_SHADER;
    unsafe {
        d.cmd_pipeline_barrier(
            cb,
            stage,
            stage,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)],
            &[],
            &[],
        );
    }
}

/// `RPV_NN_GENERIC=1` keeps every int8 convolution on the generic loop (the checking path of the variants).
fn generic_only() -> bool {
    std::env::var_os("RPV_NN_GENERIC").is_some_and(|v| v == "1")
}

/// `RPV_NN_NO_COOP=1` disables `VK_KHR_cooperative_matrix` kernels and keeps variants on `dot4I8Packed`.
fn no_coop() -> bool {
    std::env::var_os("RPV_NN_NO_COOP").is_some_and(|v| v == "1")
}

/// The dispatches of every op, with their buffers still as indices.
#[allow(clippy::too_many_arguments)]
fn build_steps(
    model: &Model,
    layout: &crate::plan::Layout,
    offsets: &[[u32; 3]],
    in_scales: &[f32],
    forms: &Forms,
    coop_k_tile: &[u32],
    small_grid: &[u8],
    pad_input_32: bool,
    prelu_neg1: &[bool],
    used: &[PipelineId],
    weights: usize,
) -> Vec<Vec<Dispatch>> {
    let mut steps = Vec::new();
    for (i, n) in model.nodes.iter().enumerate() {
        if forms.skipped[i] {
            steps.push(Vec::new());
            continue;
        }
        let v = i + 1;
        let [oc, mut oh, mut ow] = layout.shapes[v];
        if v == model.output {
            [_, oh, ow] = layout.output_shape;
        }
        let oq = oc.div_ceil(4);
        let Operand::Value(a) = n.inputs[0] else {
            unreachable!()
        };
        let [ic, ih, iw] = layout.shapes[a];
        let iq = ic.div_ceil(4);
        let buf = |v: usize| layout.buffer_of[v];
        if forms.variant[i] {
            let e = forms.result[i];
            // A PReLU constant: word offset and stride (0 for a scalar).
            let constant = |m: usize| {
                let Operand::Const(c) = model.nodes[m].inputs[1] else {
                    unreachable!()
                };
                [offsets[m][0], u32::from(model.consts[c].shape != [1])]
            };
            if let Some((j, s1_out)) = forms.fused_pair[i] {
                let Op::Conv2d { cout: ch, .. } = model.nodes[i].op else {
                    unreachable!()
                };
                let pid = PipelineId::Fused2(ch, coop_k_tile[i], prelu_neg1[i], prelu_neg1[j]);
                let pipeline = SHADERS.len() + used.iter().position(|&id| id == pid).unwrap();
                let src = layout.packed_of[a];
                let c1 = forms.tail[i].consts.map(constant);
                let c2 = forms.tail[j].consts.map(constant);
                let words = [
                    iw,
                    ih,
                    offsets[i][0],
                    offsets[i][2],
                    offsets[i][1],
                    s1_out.to_bits(),
                    c1[0][0],
                    c1[0][1],
                    c1[1][0],
                    c1[1][1],
                    ow,
                    oh,
                    offsets[j][0],
                    offsets[j][2],
                    offsets[j][1],
                    forms.packed[e].unwrap().to_bits(),
                    c2[0][0],
                    c2[0][1],
                    c2[1][0],
                    c2[1][1],
                ];
                let mut push = [0u8; PUSH_WORDS * 4];
                for (at, word) in words.iter().enumerate() {
                    push[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
                }
                let dst = layout.packed_of[e];
                steps.push(vec![Dispatch {
                    pipeline,
                    buffers: [src, dst, src, src, src, weights],
                    push,
                    groups: coop_spv::dispatch_groups_fused2(ow, oh),
                    base: [0; 3],
                    chain: false,
                    sets: [vk::DescriptorSet::null(); 2],
                }]);
                continue;
            }
            let key = forms.key(model, i);
            let pid = PipelineId::Variant(
                key,
                coop_k_tile[i],
                prelu_neg1[i],
                small_grid[i],
                pad_input_32 && i == 0,
            );
            let pipeline = SHADERS.len() + used.iter().position(|&id| id == pid).unwrap();
            let src = if key.fin { buf(a) } else { layout.packed_of[a] };
            let tail = forms.tail[i];
            // A leaky ReLU's slope goes in c0; Shuffle2xAdd stores [w1_off, b1_off] in c0 and c1_cin in c1.
            let [c0, c1] = match tail.epi {
                Epi::Prelu => tail.consts.map(constant),
                Epi::Lrelu | Epi::ResL => [[tail.slope, 0], [0; 2]],
                Epi::Shuffle2xAdd => [
                    [offsets[tail.consts[0]][0], offsets[tail.consts[0]][1]],
                    [tail.slope, 0],
                ],
                _ => [[0; 2]; 2],
            };
            let mut push = [0u8; PUSH_WORDS * 4];
            let mut words = vec![
                iw,
                ih,
                offsets[i][0],
                offsets[i][2],
                offsets[i][1],
                forms.packed[e].unwrap_or(1.0).to_bits(),
                c0[0],
                c0[1],
                c1[0],
                c1[1],
            ];
            let groups = if coop_k_tile[i] > 0 {
                words.extend([ow, oh, forms.packed[a].unwrap_or(1.0).to_bits()]);
                coop_spv::dispatch_groups(key, coop_k_tile[i], ow, oh, small_grid[i])
            } else if key.original() {
                [iw.div_ceil(8 * key.px), ih.div_ceil(8), 1]
            } else {
                words.extend([ow, oh, forms.packed[a].unwrap_or(1.0).to_bits()]);
                let split = if key.split == 0 { oq } else { key.split };
                [ow.div_ceil(8 * key.px), oh.div_ceil(8), oq / split]
            };
            for (at, word) in words.iter().enumerate() {
                push[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            let dummy = |b: usize, used: bool| if used { b } else { src };
            // Float sources: both of Attn, first of ResF/Add/AddY/Shuffle2xAdd.
            let extra = |at: usize| {
                let used = tail.epi == Epi::Attn
                    || (matches!(
                        tail.epi,
                        Epi::ResF | Epi::Add | Epi::AddY | Epi::Shuffle2xAdd
                    ) && at == 0);
                dummy(if used { buf(tail.sources[at]) } else { 0 }, used)
            };
            steps.push(vec![Dispatch {
                pipeline,
                buffers: [
                    src,
                    dummy(layout.packed_of[e], key.pout),
                    extra(0),
                    extra(1),
                    dummy(layout.buffer_of[e], key.fout),
                    weights,
                ],
                push,
                groups,
                base: [0; 3],
                chain: false,
                sets: [vk::DescriptorSet::null(); 2],
            }]);
            continue;
        }
        if forms.concat_packed[i] {
            // Written once in packed form: the first output quad and quad count of every input.
            let mut push = [0u8; PUSH_WORDS * 4];
            let mut words = vec![ow, oh, oq, forms.packed[v].unwrap().to_bits()];
            let mut srcs = [buf(a); 4];
            let mut start = 0;
            for (j, o) in n.inputs.iter().enumerate() {
                let Operand::Value(x) = o else { unreachable!() };
                let quads = layout.shapes[*x][0] / 4;
                srcs[j] = buf(*x);
                words.extend([start, quads]);
                start += quads;
            }
            words.resize(12, 0);
            for (at, word) in words.iter().enumerate() {
                push[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            steps.push(vec![Dispatch {
                pipeline: CONCATQ,
                buffers: [
                    srcs[0],
                    srcs[1],
                    srcs[2],
                    srcs[3],
                    layout.packed_of[v],
                    weights,
                ],
                push,
                groups: [ow.div_ceil(32), oh.div_ceil(2), oq],
                base: [0; 3],
                chain: false,
                sets: [vk::DescriptorSet::null(); 2],
            }]);
            continue;
        }
        let (dst, a_buf) = (buf(v), buf(a));
        let grid = [ow.div_ceil(8), oh.div_ceil(8), oq];
        let one = |pipeline: usize, srcs: [usize; 4], words: &[u32]| {
            let mut push = [0u8; PUSH_WORDS * 4];
            for (at, word) in words.iter().enumerate() {
                push[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            Dispatch {
                pipeline,
                buffers: [srcs[0], srcs[1], srcs[2], srcs[3], dst, weights],
                push,
                groups: grid,
                base: [0; 3],
                chain: false,
                sets: [vk::DescriptorSet::null(); 2],
            }
        };
        let same = [a_buf; 4];
        let step = match n.op {
            Op::Conv2d {
                cin,
                cout,
                k,
                stride,
                pad,
                dilation,
                groups,
            } => vec![one(
                if model.bundle || groups != 1 {
                    CONV
                } else if (k, stride, pad, dilation) == (3, 1, 1, 1)
                    && cin == cout
                    && matches!(cout, 24 | 32)
                {
                    CONV_SAME3
                } else {
                    CONV_GROUP1
                },
                same,
                &[
                    iw,
                    ih,
                    iq,
                    ow,
                    oh,
                    oq,
                    cout,
                    cin / groups,
                    cout / groups,
                    k.into(),
                    stride.into(),
                    pad.into(),
                    dilation.into(),
                    offsets[i][0],
                    offsets[i][1],
                    in_scales[i].to_bits(),
                ],
            )],
            Op::PixelShuffle { r } => {
                vec![one(SHUFFLE, same, &[iw, iq, ow, oh, oq, oc, r.into()])]
            }
            Op::PixelUnshuffle { r } => {
                vec![one(
                    UNSHUFFLE,
                    same,
                    &[iw, ih, iq, ow, oh, oq, oc, r.into()],
                )]
            }
            Op::Act(Activation::Lrelu(slope)) => {
                vec![one(BUNDLE, same, &[iw, ow, oh, oq, oc, 0, slope])]
            }
            Op::Act(kind) => vec![one(
                ELEMENTWISE,
                same,
                &[
                    iw,
                    ow,
                    oh,
                    oq,
                    oc,
                    if kind == Activation::Relu { 0 } else { 1 },
                    0,
                    0,
                ],
            )],
            Op::Add if let Some(([x, y], r)) = forms.shuffle_add[i] => {
                let [sc, _, sw] = layout.shapes[x];
                let mut words = vec![sw, sc.div_ceil(4), ow, oh, oq, oc, r.into(), 1];
                // The second source computed in the pass: a 1x1 convolution of `y`.
                if let Some(c) = forms.shuffle_conv[i] {
                    let Op::Conv2d { cin, cout, .. } = model.nodes[c].op else {
                        unreachable!()
                    };
                    let yq = layout.shapes[y][0].div_ceil(4);
                    words.extend([1, cin, yq, cout.div_ceil(4), offsets[c][0], offsets[c][1]]);
                }
                vec![one(SHUFFLE, [buf(x), buf(y), buf(x), buf(x)], &words)]
            }
            Op::Add | Op::Mul => {
                let add = matches!(n.op, Op::Add);
                // The int8 skip: `h` (operand `at`) quantised with the convolution's activation scale.
                if let Some((at, scale)) = forms.skip[i] {
                    let Operand::Value(h) = n.inputs[at] else {
                        unreachable!()
                    };
                    let Operand::Value(y) = n.inputs[1 - at] else {
                        unreachable!()
                    };
                    let b = [buf(y), buf(h), buf(y), buf(y)];
                    vec![one(BUNDLE, b, &[iw, ow, oh, oq, oc, 1, scale.to_bits()])]
                } else {
                    match n.inputs[1] {
                        Operand::Value(b) => vec![one(
                            ELEMENTWISE,
                            [a_buf, buf(b), a_buf, a_buf],
                            &[iw, ow, oh, oq, oc, if add { 2 } else { 3 }, 0, 0],
                        )],
                        Operand::Const(c) => {
                            let scalar = u32::from(model.consts[c].shape == [1]);
                            vec![one(
                                ELEMENTWISE,
                                same,
                                &[
                                    iw,
                                    ow,
                                    oh,
                                    oq,
                                    oc,
                                    if add { 4 } else { 5 },
                                    scalar,
                                    offsets[i][0],
                                ],
                            )]
                        }
                    }
                }
            }
            Op::Concat => {
                let parts: Vec<(usize, u32, u32)> = n
                    .inputs
                    .iter()
                    .scan(0, |start, o| {
                        let Operand::Value(x) = o else { unreachable!() };
                        let part = (buf(*x), *start, layout.shapes[*x][0]);
                        *start += part.2;
                        Some(part)
                    })
                    .collect();
                parts
                    .chunks(4)
                    .map(|group| {
                        let mut words = vec![ow, oh, oq, oc, iw, 0];
                        let mut srcs = [group[0].0; 4];
                        for (j, &(b, start, count)) in group.iter().enumerate() {
                            srcs[j] = b;
                            words.extend([start, count, count.div_ceil(4)]);
                        }
                        let mut d = one(CONCAT, srcs, &words);
                        d.groups = [ow.div_ceil(32), oh.div_ceil(2), oq];
                        d
                    })
                    .collect()
            }
        };
        let mut step = step;
        if forms.quant_pass(v) {
            // The packed form of this value, from its float form, once its producer has run.
            let [c, h, w] = layout.shapes[v];
            let quads = u64::from(h) * u64::from(w) * u64::from(c.div_ceil(4));
            let groups = quads.div_ceil(64);
            let mut push = [0u8; PUSH_WORDS * 4];
            push[..4].copy_from_slice(&(quads as u32).to_le_bytes());
            push[4..8].copy_from_slice(&forms.packed[v].unwrap().to_bits().to_le_bytes());
            step.push(Dispatch {
                pipeline: QUANT,
                buffers: [buf(v), layout.packed_of[v], buf(v), buf(v), buf(v), weights],
                push,
                groups: [groups.min(65535) as u32, groups.div_ceil(65535) as u32, 1],
                base: [0; 3],
                chain: false,
                sets: [vk::DescriptorSet::null(); 2],
            });
        }
        steps.push(step);
    }
    steps
}

impl Plan {
    pub fn new(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
    ) -> Result<Plan> {
        let bank = Arc::new(PipelineBank::new(owner.clone())?);
        Self::new_with_bank(owner, model, input, precision, budget, bank)
    }

    /// Builds a plan with ping-pong output buffers (`output_pair()`) and preserved input (`keep_input = true`)
    /// for zero-copy sliced adoption and bit-exact duplicate-frame skipping.
    pub fn new_ping_pong(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
    ) -> Result<Plan> {
        let bank = Arc::new(PipelineBank::new(owner.clone())?);
        Self::new_with_bank_full(
            owner, model, input, precision, budget, bank, false, true, true,
        )
    }

    /// Ping-pong + luma-only variant (`Restore1xAnime`).
    pub fn new_luma_only_ping_pong(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
    ) -> Result<Plan> {
        let bank = Arc::new(PipelineBank::new(owner.clone())?);
        Self::new_with_bank_full(
            owner, model, input, precision, budget, bank, true, true, true,
        )
    }

    /// Builds a plan with packed scalar luma-only output when the model supports it (`1x` `AddY`),
    /// reducing `output()` bytes 4x and cutting final-layer compute. Falls back to 3-channel output
    /// transparently on unsupported precisions or fallback devices; check [`Plan::luma_only`].
    pub fn new_luma_only(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
    ) -> Result<Plan> {
        let bank = Arc::new(PipelineBank::new(owner.clone())?);
        Self::new_with_bank_options(owner, model, input, precision, budget, bank, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_bank_options_public(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        bank: Arc<PipelineBank>,
        luma_only: bool,
        ping_pong_output: bool,
    ) -> Result<Plan> {
        Self::new_with_bank_full(
            owner,
            model,
            input,
            precision,
            budget,
            bank,
            luma_only,
            ping_pong_output,
            ping_pong_output,
        )
    }

    pub(crate) fn prepare(
        owner: &dyn DeviceOwner,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        keep_input: bool,
    ) -> Result<PreparedPlan> {
        Self::prepare_options(
            owner, model, input, precision, budget, keep_input, false, false,
        )
    }

    pub(crate) fn prepare_pad32(
        owner: &dyn DeviceOwner,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        keep_input: bool,
    ) -> Result<PreparedPlan> {
        Self::prepare_options(
            owner, model, input, precision, budget, keep_input, false, true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_options(
        owner: &dyn DeviceOwner,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        keep_input: bool,
        luma_only: bool,
        allow_pad_32: bool,
    ) -> Result<PreparedPlan> {
        let int8 = precision == Precision::Int8;
        if int8 && !model.has_int8 {
            return Err(inv("the model has no int8 form"));
        }
        owner
            .check()
            .map_err(|e| inv(format!("device is not usable: {e}")))?;
        // A device created without shaderInt8 and shaderIntegerDotProduct never gets a packed variant (its
        // pipelines would need them); the generic loop is the same arithmetic in float, 80-300 times slower.
        let variants = !generic_only() && owner.int8_dot_enabled();
        let mut forms = if int8 {
            Forms::int8_with_luma(model, variants, luma_only)?
        } else {
            Forms::floats(model)
        };
        let coop_tile = if int8 && variants && !no_coop() {
            owner.coop_matrix_k_tile()
        } else {
            0
        };
        if coop_tile > 0 {
            let fuse = crate::fuse2_mode().unwrap_or(false);
            forms.fuse_pairs(model, fuse, fuse);
        }
        let pad_input_32 = allow_pad_32
            && coop_tile == 32
            && int8
            && variants
            && forms.variant.first().copied().unwrap_or(false)
            && !forms.fin.first().copied().unwrap_or(true)
            && !matches!(forms.key(model, 0).epi, Epi::Res | Epi::ResL)
            && matches!(
                model.nodes.first().map(|n| &n.op),
                Some(Op::Conv2d { cin, stride, k, .. })
                    if *cin > 16
                        && *cin < 32
                        && coop_spv::eligible(forms.key(model, 0))
                        && (1..=3).contains(k)
                        && (1..=2).contains(stride)
            );
        let layout =
            model.plan_with_input_pinned(input, budget, &forms, keep_input, pad_input_32)?;
        // The first convolution of a variant keeps the float layout of the weights (dequantised).
        let packed_weights: Vec<bool> = forms
            .variant
            .iter()
            .zip(&forms.fin)
            .map(|(v, f)| *v && !f)
            .collect();
        let coop_conv: Vec<u32> = (0..model.nodes.len())
            .map(|i| {
                if forms.variant[i] && coop_tile > 0 && coop_spv::eligible(forms.key(model, i)) {
                    coop_tile
                } else {
                    0
                }
            })
            .collect();
        let small_grid: Vec<u8> = (0..model.nodes.len())
            .map(|i| {
                let [_, oh, ow] = layout.shapes[i + 1];
                let area = u64::from(oh) * u64::from(ow);
                if area <= 8500 {
                    1
                } else if coop_conv[i] > 0 {
                    let key = forms.key(model, i);
                    if key.stride == 1 {
                        let [gx, gy, gz] =
                            coop_spv::dispatch_groups(key, coop_conv[i], ow, oh, 3);
                        if (!ow.is_multiple_of(32) && ow.is_multiple_of(16) && gz <= 2)
                            || u64::from(gx) * u64::from(gy) * u64::from(gz) < 320
                        {
                            4
                        } else {
                            3
                        }
                    } else {
                        3
                    }
                } else {
                    3
                }
            })
            .collect();
        let prelu_neg1: Vec<bool> = (0..model.nodes.len())
            .map(|i| {
                if coop_conv[i] > 0 && forms.tail[i].epi == Epi::Prelu {
                    let Operand::Const(c) = model.nodes[forms.tail[i].consts[0]].inputs[1] else {
                        unreachable!()
                    };
                    model.consts[c]
                        .data
                        .iter()
                        .all(|&x| x.to_bits() == (-1.0f32).to_bits())
                } else {
                    false
                }
            })
            .collect();
        let (blob, offsets) = pack::weight_blob(model, int8, &packed_weights, &coop_conv)?;
        let weights = layout.buffer_bytes.len();
        let in_scales = model.in_scales(int8);
        let mut used: Vec<PipelineId> = Vec::new();
        for i in (0..model.nodes.len()).filter(|&i| forms.variant[i] && !forms.skipped[i]) {
            let id = if let Some((j, _)) = forms.fused_pair[i] {
                let Op::Conv2d { cout: ch, .. } = model.nodes[i].op else {
                    unreachable!()
                };
                PipelineId::Fused2(ch, coop_tile, prelu_neg1[i], prelu_neg1[j])
            } else {
                PipelineId::Variant(
                    forms.key(model, i),
                    coop_conv[i],
                    prelu_neg1[i],
                    small_grid[i],
                    pad_input_32 && i == 0,
                )
            };
            if !used.contains(&id) {
                used.push(id);
            }
        }
        let steps = build_steps(
            model,
            &layout,
            &offsets,
            &in_scales,
            &forms,
            &coop_conv,
            &small_grid,
            pad_input_32,
            &prelu_neg1,
            &used,
            weights,
        );
        let max = owner.limits().max_compute_work_group_count;
        if steps
            .iter()
            .flatten()
            .any(|s| s.groups.iter().zip(max).any(|(g, m)| *g > m))
        {
            return Err(inv("a dispatch exceeds the device's workgroup count limit"));
        }
        let input_shape = layout.shapes[0];
        let output_size = layout.output_shape;
        let input_packed = layout.buffer_of[0] == usize::MAX;
        let out_luma_only = layout.luma_only;
        let output_idx = layout.buffer_of[model.output];
        Ok(PreparedPlan {
            layout,
            blob,
            steps,
            used,
            weights,
            input_shape,
            output_size,
            generic: if int8 { forms.generic_steps(model) } else { 0 },
            input_packed,
            keep_input,
            luma_only: out_luma_only,
            output_idx,
            coop_k_tile: coop_tile,
            pad_input_32,
        })
    }

    pub(crate) fn finalize(
        owner: Arc<dyn DeviceOwner>,
        bank: Arc<PipelineBank>,
        scratch: Option<Arc<ScratchPool>>,
        prepared: PreparedPlan,
        buffer_bindings: Vec<[vk::Buffer; 2]>,
        owned_buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
        allocated: u64,
    ) -> Result<Plan> {
        Self::finalize_with_shared(
            owner,
            bank,
            scratch,
            prepared,
            buffer_bindings,
            owned_buffers,
            Vec::new(),
            allocated,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_with_shared(
        owner: Arc<dyn DeviceOwner>,
        bank: Arc<PipelineBank>,
        scratch: Option<Arc<ScratchPool>>,
        mut prepared: PreparedPlan,
        buffer_bindings: Vec<[vk::Buffer; 2]>,
        owned_buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
        shared_memories: Vec<vk::DeviceMemory>,
        allocated: u64,
    ) -> Result<Plan> {
        let layout = &prepared.layout;
        let input_buf = if prepared.input_packed {
            buffer_bindings[layout.packed_of[0]][0]
        } else {
            buffer_bindings[layout.buffer_of[0]][0]
        };
        let input_bytes = if prepared.input_packed {
            let [c, h, w] = layout.shapes[0];
            let cq = if prepared.pad_input_32 {
                8
            } else {
                c.div_ceil(4)
            };
            u64::from(h) * u64::from(w) * u64::from(cq) * 4
        } else {
            tensor_bytes(layout.shapes[0])?
        };
        let output_bytes = if prepared.luma_only {
            let [_, h, w] = layout.output_shape;
            (u64::from(h) * u64::from(w)).div_ceil(4) * 16
        } else {
            tensor_bytes(layout.output_shape)?
        };
        let outputs = [
            (buffer_bindings[prepared.output_idx][0], output_bytes),
            (buffer_bindings[prepared.output_idx][1], output_bytes),
        ];
        let keep_input = prepared.keep_input;
        let mut plan = Plan {
            owner: owner.clone(),
            bank,
            _scratch: scratch,
            slot: 0,
            buffers: owned_buffers,
            shared_memories,
            pipelines: Vec::new(),
            pool: vk::DescriptorPool::null(),
            steps: Vec::new(),
            input: (input_buf, input_bytes),
            outputs,
            input_shape: prepared.input_shape,
            output_size: prepared.output_size,
            allocated,
            generic: prepared.generic,
            banded: false,
            input_packed: prepared.input_packed,
            keep_input,
            luma_only: prepared.luma_only,
            dup_gate: None,
        };
        let d = owner.device();
        let mut base_used = [false; SHADERS.len()];
        for dispatch in prepared.steps.iter().flatten() {
            if dispatch.pipeline < SHADERS.len() {
                base_used[dispatch.pipeline] = true;
            }
        }
        let mut needed_ids = Vec::with_capacity(base_used.len() + prepared.used.len());
        for (idx, &needed) in base_used.iter().enumerate() {
            if needed {
                needed_ids.push(PipelineId::Base(idx));
            }
        }
        needed_ids.extend_from_slice(&prepared.used);
        plan.bank.precompile(&needed_ids)?;
        for (idx, &needed) in base_used.iter().enumerate() {
            if needed {
                plan.pipelines
                    .push(plan.bank.get_or_create(PipelineId::Base(idx))?);
            } else {
                plan.pipelines.push(vk::Pipeline::null());
            }
        }
        for &id in &prepared.used {
            plan.pipelines.push(plan.bank.get_or_create(id)?);
        }
        let dual_slot = buffer_bindings.iter().any(|p| p[0] != p[1]);
        let slots = if dual_slot { 2usize } else { 1usize };
        unsafe {
            let mut unique_keys: Vec<([usize; 6], usize)> = Vec::new();
            let mut key_to_idx: HashMap<([usize; 6], usize), usize> = HashMap::new();
            let mut dispatch_key_idx: Vec<[usize; 2]> = Vec::new();
            for dispatch in prepared.steps.iter().flatten() {
                let mut idxs = [0usize; 2];
                for (slot_i, slot_out) in idxs.iter_mut().enumerate().take(slots) {
                    let key = (dispatch.buffers, slot_i);
                    let ui = match key_to_idx.get(&key) {
                        Some(&ui) => ui,
                        None => {
                            let ui = unique_keys.len();
                            key_to_idx.insert(key, ui);
                            unique_keys.push(key);
                            ui
                        }
                    };
                    *slot_out = ui;
                }
                if !dual_slot {
                    idxs[1] = idxs[0];
                }
                dispatch_key_idx.push(idxs);
            }
            let count = unique_keys.len() as u32;
            plan.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(count.max(1))
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count((BINDINGS * count).max(1))]),
                None,
            )?;
            let allocated_sets = if count > 0 {
                d.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(plan.pool)
                        .set_layouts(&vec![plan.bank.set_layout; count as usize]),
                )?
            } else {
                Vec::new()
            };
            let mut infos = Vec::with_capacity(unique_keys.len() * BINDINGS as usize);
            let mut targets = Vec::with_capacity(unique_keys.len() * BINDINGS as usize);
            for (&(bufs, slot_i), &set) in unique_keys.iter().zip(&allocated_sets) {
                for (binding, &b) in bufs.iter().enumerate() {
                    infos.push(
                        vk::DescriptorBufferInfo::default()
                            .buffer(buffer_bindings[b][slot_i])
                            .range(vk::WHOLE_SIZE),
                    );
                    targets.push((set, binding as u32));
                }
            }
            let writes: Vec<_> = targets
                .iter()
                .zip(&infos)
                .map(|(&(set, binding), info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(binding)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(std::slice::from_ref(info))
                })
                .collect();
            if !writes.is_empty() {
                d.update_descriptor_sets(&writes, &[]);
            }
            for (dispatch, idxs) in prepared.steps.iter_mut().flatten().zip(dispatch_key_idx) {
                dispatch.sets = [allocated_sets[idxs[0]], allocated_sets[idxs[1]]];
            }
        }
        plan.steps = prepared.steps;
        Ok(plan)
    }

    pub fn new_with_bank(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        bank: Arc<PipelineBank>,
    ) -> Result<Plan> {
        Self::new_with_bank_options(owner, model, input, precision, budget, bank, false)
    }

    pub(crate) fn new_with_bank_options(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        bank: Arc<PipelineBank>,
        luma_only: bool,
    ) -> Result<Plan> {
        Self::new_with_bank_full(
            owner, model, input, precision, budget, bank, luma_only, false, false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_bank_full(
        owner: Arc<dyn DeviceOwner>,
        model: &Model,
        input: [u32; 2],
        precision: Precision,
        budget: u64,
        bank: Arc<PipelineBank>,
        luma_only: bool,
        keep_input: bool,
        ping_pong_output: bool,
    ) -> Result<Plan> {
        let prepared = Self::prepare_options(
            &*owner, model, input, precision, budget, keep_input, luma_only, false,
        )?;
        let d = owner.device();
        let limits = owner.limits();
        let weights = prepared.weights;
        let sizes = prepared
            .layout
            .buffer_bytes
            .iter()
            .copied()
            .chain([prepared.blob.len() as u64 * 4]);
        let mut owned_buffers = Vec::new();
        let mut shared_memories = Vec::new();
        let mut allocated = 0u64;
        let check = (|| -> Result<()> {
            for size in sizes {
                let buffer = create_buffer(d, size)?;
                owned_buffers.push((buffer, vk::DeviceMemory::null()));
                let req = unsafe { d.get_buffer_memory_requirements(buffer) };
                if req.size > u64::from(limits.max_storage_buffer_range) {
                    return Err(inv(
                        "a buffer exceeds the storage buffer range of the device",
                    ));
                }
                allocated += req.size;
            }
            if ping_pong_output {
                let extra_size = prepared.layout.buffer_bytes[prepared.output_idx];
                let buffer = create_buffer(d, extra_size)?;
                owned_buffers.push((buffer, vk::DeviceMemory::null()));
                let req = unsafe { d.get_buffer_memory_requirements(buffer) };
                if req.size > u64::from(limits.max_storage_buffer_range) {
                    return Err(inv(
                        "a buffer exceeds the storage buffer range of the device",
                    ));
                }
                allocated += req.size;
            }
            debug_assert!(allocated >= prepared.layout.total_bytes);
            if allocated > budget {
                return Err(Error::TooLarge {
                    needed: allocated,
                    budget,
                });
            }
            let local = [
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::empty(),
            ];
            let mut act_bufs = Vec::with_capacity(owned_buffers.len().saturating_sub(1));
            for (i, &(buf, _)) in owned_buffers.iter().enumerate() {
                if i != weights {
                    act_bufs.push(buf);
                }
            }
            shared_memories = allocate_buffers_suballocated(&*owner, &act_bufs, &local)?;
            let blob_bytes = unsafe {
                std::slice::from_raw_parts(
                    prepared.blob.as_ptr().cast::<u8>(),
                    prepared.blob.len() * 4,
                )
            };
            owned_buffers[weights].1 =
                upload_initial(&*owner, owned_buffers[weights].0, blob_bytes)?;
            Ok(())
        })();
        if let Err(e) = check {
            unsafe {
                for &(buffer, memory) in &owned_buffers {
                    d.destroy_buffer(buffer, None);
                    if memory != vk::DeviceMemory::null() {
                        d.free_memory(memory, None);
                    }
                }
                for memory in shared_memories {
                    d.free_memory(memory, None);
                }
            }
            return Err(e);
        }
        let base_count = prepared.layout.buffer_bytes.len() + 1;
        let extra_out = ping_pong_output.then(|| owned_buffers[base_count].0);
        let bindings = owned_buffers[..base_count]
            .iter()
            .enumerate()
            .map(|(i, &(b, _))| {
                if i == prepared.output_idx
                    && let Some(ext) = extra_out
                {
                    [b, ext]
                } else {
                    [b, b]
                }
            })
            .collect();
        let mut plan = Self::finalize_with_shared(
            owner,
            bank,
            None,
            prepared,
            bindings,
            owned_buffers,
            shared_memories,
            allocated,
        )?;
        plan.keep_input = keep_input;
        Ok(plan)
    }

    pub(crate) fn set_slot(&mut self, slot: usize) {
        self.slot = slot.min(1);
    }

    /// Sum of the memory requirements of every buffer, checked against the budget before any allocation.
    pub fn allocated_bytes(&self) -> u64 {
        self.allocated
    }

    /// Whether the device was created with what the int8 path needs (`shaderInt8` and
    /// `shaderIntegerDotProduct`); an error names the missing feature. Whether it computes right is
    /// [`Plan::self_test`]'s question.
    pub fn probe(owner: &dyn DeviceOwner) -> Result<()> {
        if owner.int8_dot_enabled() {
            Ok(())
        } else {
            Err(inv(
                "the device was not created with shaderInt8 and shaderIntegerDotProduct",
            ))
        }
    }

    /// Number of unique compiled compute pipelines held in this plan's shared bank.
    pub fn compiled_pipeline_count(&self) -> usize {
        self.bank.compiled_count()
    }

    /// Convolutions of the int8 plan that run the generic loop with quantise-on-read (always 0 in fp32).
    pub fn generic_steps(&self) -> usize {
        self.generic
    }

    /// One step per op, until `split_bands` replaces a convolution step by its row bands.
    pub fn steps(&self) -> usize {
        self.steps.len()
    }

    /// Cuts each convolution step into `counts[step]` consecutive row bands of its output, each a step of its own
    /// (in order, so a slice may end between two bands); `counts` has one entry per current step (see
    /// [`band_counts`]). A band is a whole number of 8-row workgroup rows, so a count above the step's rows
    /// of workgroups is lowered to it. A step that is not a convolution dispatch (with at most the packing pass
    /// of its output) stays whole, and so does one with a count of 1. The bands run the convolution's own
    /// shader on a base-shifted grid and share its descriptor set: the output is bit for bit the unsplit one,
    /// and no buffer, set or pipeline is added. Callable once per plan; a step index of the old numbering
    /// is no longer valid afterwards (measure again).
    pub fn split_bands(&mut self, counts: &[u32]) -> Result<()> {
        if counts.len() != self.steps.len() {
            return Err(inv("one band count per step"));
        }
        if self.banded {
            return Err(inv("the plan is already split into bands"));
        }
        let old = std::mem::take(&mut self.steps);
        for (step, &count) in old.into_iter().zip(counts) {
            let tiles = step.first().map_or(0, |d| d.groups[1]);
            let bandable = step.first().is_some_and(|d| is_conv(d.pipeline))
                && step[1..].iter().all(|d| d.pipeline == QUANT);
            let bands = if bandable { count.min(tiles) } else { 1 };
            if bands <= 1 {
                self.steps.push(step);
                continue;
            }
            let [first, rest @ ..] = &step[..] else {
                unreachable!()
            };
            for b in 0..bands {
                let (t0, t1) = (tiles * b / bands, tiles * (b + 1) / bands);
                let mut band = first.clone();
                band.base = [0, t0, 0];
                band.groups[1] = t1 - t0;
                band.chain = b > 0;
                let mut dispatches = vec![band];
                if b + 1 == bands {
                    // The packing pass of the whole value waits for the last band.
                    dispatches.extend(rest.iter().cloned());
                }
                self.steps.push(dispatches);
            }
        }
        self.banded = true;
        Ok(())
    }

    /// The input buffer and the bytes the caller fills (activation layout, see `rpv-nn`'s plan; packed int8
    /// codes, one word per quad, when [`Plan::input_packed`]). A run clobbers this buffer (it is recycled for
    /// intermediate activations); refill it before every run. It is never the output buffer.
    pub fn input(&self) -> (vk::Buffer, u64) {
        self.input
    }

    /// Whether the input buffer takes packed int8 codes (four per 32-bit word, the first channel in the lowest
    /// byte): an `input_form` "int8-codes" bundle part on the int8 path whose first convolution runs a variant.
    pub fn input_packed(&self) -> bool {
        self.input_packed
    }

    /// The output buffer and its bytes, cropped to `output_size`, tightly packed in the activation layout
    /// (the active ping-pong output when paired outputs are enabled).
    pub fn output(&self) -> (vk::Buffer, u64) {
        self.outputs[self.slot]
    }

    pub fn output_pair(&self) -> Option<[(vk::Buffer, u64); 2]> {
        (self.outputs[0].0 != self.outputs[1].0).then_some(self.outputs)
    }

    pub fn output_slot(&self) -> usize {
        self.slot
    }

    pub fn set_output_slot(&mut self, slot: usize) {
        self.set_slot(slot);
    }

    pub fn preserves_input(&self) -> bool {
        self.keep_input
    }

    /// Configures conditional indirect dispatch reading `flag_buf[flag_word]` for `record_if_nonzero`.
    pub fn enable_dup_gate(&mut self, flag_buf: vk::Buffer, flag_word: u32) -> Result<()> {
        if flag_buf == vk::Buffer::null() {
            return Ok(());
        }
        if let Some(old) = self.dup_gate.take() {
            let d = self.owner.device();
            unsafe {
                d.destroy_descriptor_pool(old.pool, None);
                d.destroy_buffer(old.template.0, None);
                d.free_memory(old.template.1, None);
                d.destroy_buffer(old.indirect.0, None);
                d.free_memory(old.indirect.1, None);
            }
        }
        let gp = self.bank.gate_pipeline()?;
        let mut template_words = Vec::<u32>::new();
        let mut offsets = Vec::with_capacity(self.steps.len());
        let mut total_dispatches = 0u32;
        for step in &self.steps {
            let mut step_offs = Vec::with_capacity(step.len());
            for dispatch in step {
                step_offs.push(u64::from(total_dispatches) * 12);
                template_words.extend_from_slice(&dispatch.groups);
                total_dispatches += 1;
            }
            offsets.push(step_offs);
        }
        let buf_bytes = (u64::from(total_dispatches) * 12).max(16);
        let d = self.owner.device();
        let template_buf = create_buffer(d, buf_bytes)?;
        let template_bytes = unsafe {
            std::slice::from_raw_parts(
                template_words.as_ptr().cast::<u8>(),
                template_words.len() * 4,
            )
        };
        let template_mem = match upload_initial(&*self.owner, template_buf, template_bytes) {
            Ok(m) => m,
            Err(e) => {
                unsafe { d.destroy_buffer(template_buf, None) };
                return Err(e);
            }
        };
        let indirect_buf = match create_buffer_with_usage(
            d,
            buf_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::INDIRECT_BUFFER
                | vk::BufferUsageFlags::TRANSFER_DST,
        ) {
            Ok(b) => b,
            Err(e) => {
                unsafe {
                    d.destroy_buffer(template_buf, None);
                    d.free_memory(template_mem, None);
                }
                return Err(e);
            }
        };
        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        let indirect_mem = match allocate_for(&*self.owner, indirect_buf, &local) {
            Ok(m) => m,
            Err(e) => {
                unsafe {
                    d.destroy_buffer(indirect_buf, None);
                    d.destroy_buffer(template_buf, None);
                    d.free_memory(template_mem, None);
                }
                return Err(e);
            }
        };
        let pool = unsafe {
            d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(3)]),
                None,
            )
        };
        let pool = match pool {
            Ok(p) => p,
            Err(e) => {
                unsafe {
                    d.destroy_buffer(indirect_buf, None);
                    d.free_memory(indirect_mem, None);
                    d.destroy_buffer(template_buf, None);
                    d.free_memory(template_mem, None);
                }
                return Err(e.into());
            }
        };
        let set = match unsafe {
            d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&[gp.set_layout]),
            )
        } {
            Ok(s) => s[0],
            Err(e) => {
                unsafe {
                    d.destroy_descriptor_pool(pool, None);
                    d.destroy_buffer(indirect_buf, None);
                    d.free_memory(indirect_mem, None);
                    d.destroy_buffer(template_buf, None);
                    d.free_memory(template_mem, None);
                }
                return Err(e.into());
            }
        };
        let infos = [
            vk::DescriptorBufferInfo::default()
                .buffer(flag_buf)
                .range(vk::WHOLE_SIZE),
            vk::DescriptorBufferInfo::default()
                .buffer(template_buf)
                .range(buf_bytes),
            vk::DescriptorBufferInfo::default()
                .buffer(indirect_buf)
                .range(buf_bytes),
        ];
        let writes: Vec<_> = infos
            .iter()
            .enumerate()
            .map(|(i, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(i as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(info))
            })
            .collect();
        unsafe { d.update_descriptor_sets(&writes, &[]) };
        self.dup_gate = Some(DupGate {
            gp,
            pool,
            set,
            template: (template_buf, template_mem),
            indirect: (indirect_buf, indirect_mem),
            offsets,
            total_dispatches,
            flag_word,
        });
        Ok(())
    }

    /// Records `steps` via conditional `vkCmdDispatchIndirect` reading the gate flag; returns
    /// `Ok(false)` if no gate is attached or any step in `steps` has non-zero `dispatch.base`.
    /// # Safety
    /// Same as [`Self::record`], plus `flag_buf` passed to `enable_dup_gate` is readable on GPU.
    pub unsafe fn record_if_nonzero(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
    ) -> Result<bool> {
        if steps.start > steps.end || steps.end > self.steps.len() {
            return Err(inv("step range out of bounds"));
        }
        let Some(gate) = &self.dup_gate else {
            return Ok(false);
        };
        if self.steps[steps.clone()]
            .iter()
            .flatten()
            .any(|d| d.base != [0; 3])
        {
            return Ok(false);
        }
        let d = self.owner.device();
        unsafe {
            d.cmd_pipeline_barrier(
                cb,
                vk::PipelineStageFlags::COMPUTE_SHADER
                    | vk::PipelineStageFlags::TRANSFER
                    | vk::PipelineStageFlags::DRAW_INDIRECT,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(
                        vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
                    )
                    .dst_access_mask(
                        vk::AccessFlags::SHADER_READ
                            | vk::AccessFlags::SHADER_WRITE
                            | vk::AccessFlags::TRANSFER_READ
                            | vk::AccessFlags::TRANSFER_WRITE,
                    )],
                &[],
                &[],
            );
            if gate.total_dispatches > 0 {
                d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, gate.gp.pipeline);
                d.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    gate.gp.layout,
                    0,
                    &[gate.set],
                    &[],
                );
                let push = [gate.flag_word, gate.total_dispatches];
                let push_bytes = std::slice::from_raw_parts(push.as_ptr().cast::<u8>(), 8);
                d.cmd_push_constants(
                    cb,
                    gate.gp.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    push_bytes,
                );
                d.cmd_dispatch(cb, gate.total_dispatches.div_ceil(64), 1, 1);
                d.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::DRAW_INDIRECT | vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                        .dst_access_mask(
                            vk::AccessFlags::INDIRECT_COMMAND_READ
                                | vk::AccessFlags::SHADER_READ
                                | vk::AccessFlags::SHADER_WRITE,
                        )],
                    &[],
                    &[],
                );
            }
            let mut last_pipeline = vk::Pipeline::null();
            let mut last_set = vk::DescriptorSet::null();
            for (n, step) in steps.enumerate() {
                for (j, dispatch) in self.steps[step].iter().enumerate() {
                    if !(dispatch.chain && n > 0 && j == 0) && !(n == 0 && j == 0) {
                        barrier_compute(d, cb);
                    }
                    let pipeline = self.pipelines[dispatch.pipeline];
                    if pipeline != last_pipeline {
                        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
                        last_pipeline = pipeline;
                    }
                    let set = dispatch.sets[self.slot];
                    if set != last_set {
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.bank.layout,
                            0,
                            &[set],
                            &[],
                        );
                        last_set = set;
                    }
                    d.cmd_push_constants(
                        cb,
                        self.bank.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        &dispatch.push,
                    );
                    d.cmd_dispatch_indirect(cb, gate.indirect.0, gate.offsets[step][j]);
                }
            }
            barrier(d, cb);
        }
        Ok(true)
    }

    /// Channels, height, width of the input the plan was made for.
    pub fn input_shape(&self) -> [u32; 3] {
        self.input_shape
    }

    /// Channels, height, width of the output.
    pub fn output_size(&self) -> [u32; 3] {
        self.output_size
    }

    /// Whether the output buffer holds packed scalar luma floats (without chroma channels).
    pub fn luma_only(&self) -> bool {
        self.luma_only
    }

    /// Records the dispatches of `steps` (with the barriers between them and one after the last) into `cb`.
    /// With `queries`, writes one timestamp before the first step and one after each step, from the given
    /// query index; the caller resets the pool. No submit, wait, readback, allocation or descriptor update.
    ///
    /// # Safety
    /// `cb` must be in the recording state on this plan's device; the plan must outlive its execution.
    /// The barriers cover compute and transfer stages only: a caller that writes the input or reads the output
    /// in any other stage adds its own barrier, and one that still reads the output while a later run rewrites
    /// it waits for that read first.
    pub unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
        queries: Option<(vk::QueryPool, u32)>,
    ) -> Result<()> {
        unsafe { self.record_inner(cb, steps, queries, true, true) }
    }

    pub(crate) unsafe fn record_inner(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
        queries: Option<(vk::QueryPool, u32)>,
        entry_barrier: bool,
        exit_barrier: bool,
    ) -> Result<()> {
        if steps.start > steps.end || steps.end > self.steps.len() {
            return Err(inv("step range out of bounds"));
        }
        let d = self.owner.device();
        let mut last_pipeline = vk::Pipeline::null();
        let mut last_set = vk::DescriptorSet::null();
        unsafe {
            if let Some((pool, first)) = queries {
                d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, pool, first);
            }
            for (n, step) in steps.enumerate() {
                for (j, dispatch) in self.steps[step].iter().enumerate() {
                    // A band after another band of the same value reads only what the steps before the
                    // first band wrote; the barrier before that one covers it.
                    if !(dispatch.chain && n > 0 && j == 0) {
                        if n == 0 && j == 0 {
                            if entry_barrier {
                                barrier(d, cb);
                            }
                        } else {
                            barrier_compute(d, cb);
                        }
                    }
                    let pipeline = self.pipelines[dispatch.pipeline];
                    if pipeline != last_pipeline {
                        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
                        last_pipeline = pipeline;
                    }
                    let set = dispatch.sets[self.slot];
                    if set != last_set {
                        d.cmd_bind_descriptor_sets(
                            cb,
                            vk::PipelineBindPoint::COMPUTE,
                            self.bank.layout,
                            0,
                            &[set],
                            &[],
                        );
                        last_set = set;
                    }
                    d.cmd_push_constants(
                        cb,
                        self.bank.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        &dispatch.push,
                    );
                    let [x, y, z] = dispatch.groups;
                    if dispatch.base == [0; 3] {
                        d.cmd_dispatch(cb, x, y, z);
                    } else {
                        let [bx, by, bz] = dispatch.base;
                        d.cmd_dispatch_base(cb, bx, by, bz, x, y, z);
                    }
                }
                if let Some((pool, first)) = queries {
                    d.cmd_write_timestamp(
                        cb,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        pool,
                        first + 1 + n as u32,
                    );
                }
            }
            if exit_barrier {
                barrier(d, cb);
            }
        }
        Ok(())
    }
}

impl Drop for Plan {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            if let Some(gate) = self.dup_gate.take() {
                d.destroy_descriptor_pool(gate.pool, None);
                d.destroy_buffer(gate.template.0, None);
                d.free_memory(gate.template.1, None);
                d.destroy_buffer(gate.indirect.0, None);
                d.free_memory(gate.indirect.1, None);
            }
            for &(buffer, memory) in &self.buffers {
                d.destroy_buffer(buffer, None);
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
            for &memory in &self.shared_memories {
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
            d.destroy_descriptor_pool(self.pool, None);
        }
    }
}

/// Host-visible staging buffer, command pool and fence of one blocking run; freed on drop.
struct Scratch {
    owner: Arc<dyn DeviceOwner>,
    pool: vk::CommandPool,
    fence: vk::Fence,
    staging: Vec<(vk::Buffer, vk::DeviceMemory)>,
    in_flight: bool,
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if self.in_flight {
            return;
        }
        let d = self.owner.device();
        unsafe {
            for &(b, m) in &self.staging {
                d.destroy_buffer(b, None);
                if m != vk::DeviceMemory::null() {
                    d.free_memory(m, None);
                }
            }
            d.destroy_fence(self.fence, None);
            d.destroy_command_pool(self.pool, None);
        }
    }
}

/// One queue submission, under the device's submit lock when it has one; the wait for the fence
/// is the caller's, outside the lock.
pub(crate) unsafe fn submit(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    infos: &[vk::SubmitInfo<'_>],
    fence: vk::Fence,
) -> Result<()> {
    let _lock = owner
        .submit_lock()
        .map(|m| m.lock().unwrap_or_else(|p| p.into_inner()));
    unsafe { owner.device().queue_submit(queue, infos, fence) }?;
    Ok(())
}

/// Records one command buffer with `record`, submits it and waits.
pub(crate) fn one_shot(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    queue_family: u32,
    record: &mut dyn FnMut(vk::CommandBuffer) -> Result<()>,
) -> Result<()> {
    one_shot_tracked(owner, queue, queue_family, record).0
}

fn one_shot_tracked(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    queue_family: u32,
    record: &mut dyn FnMut(vk::CommandBuffer) -> Result<()>,
) -> (Result<()>, bool) {
    let d = owner.device();
    let mut in_flight = false;
    unsafe {
        let pool = match d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family),
            None,
        ) {
            Ok(p) => p,
            Err(e) => return (Err(Error::Vulkan(e)), false),
        };
        let fence = d.create_fence(&vk::FenceCreateInfo::default(), None);
        let result = (|| -> Result<()> {
            let fence = *fence.as_ref().map_err(|e| Error::Vulkan(*e))?;
            let cb = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            d.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            record(cb)?;
            d.end_command_buffer(cb)?;
            submit(
                owner,
                queue,
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                fence,
            )?;
            in_flight = true;
            d.wait_for_fences(&[fence], true, u64::MAX)?;
            in_flight = false;
            Ok(())
        })();
        if !in_flight {
            if let Ok(fence) = fence {
                d.destroy_fence(fence, None);
            }
            d.destroy_command_pool(pool, None);
        }
        (result, in_flight)
    }
}

/// Copies `bytes` to the start of `buffer` (one usable as a transfer destination) through a host-visible
/// staging buffer, and waits. For tools and tests.
pub fn upload(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    queue_family: u32,
    buffer: vk::Buffer,
    bytes: &[u8],
) -> Result<()> {
    staged(
        owner,
        queue,
        queue_family,
        buffer,
        bytes.len() as u64,
        Some(bytes),
    )
    .map(|_| ())
}

/// Reads the first `len` bytes of `buffer` back through a host-visible staging buffer. For tools and tests.
pub fn download(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    queue_family: u32,
    buffer: vk::Buffer,
    len: u64,
) -> Result<Vec<u8>> {
    staged(owner, queue, queue_family, buffer, len, None)
}

fn staged(
    owner: &dyn DeviceOwner,
    queue: vk::Queue,
    queue_family: u32,
    buffer: vk::Buffer,
    len: u64,
    up: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let d = owner.device();
    let stage = create_buffer(d, len)?;
    let mut in_flight = false;
    let result = allocate_for(owner, stage, &host_flags()).and_then(|memory| {
        let r = (|| unsafe {
            let ptr = d
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?
                .cast::<u8>();
            if let Some(bytes) = up {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            }
            let region = [vk::BufferCopy::default().size(len)];
            let (copied, still_in_flight) =
                one_shot_tracked(owner, queue, queue_family, &mut |cb| {
                    let (from, to) = if up.is_some() {
                        (stage, buffer)
                    } else {
                        (buffer, stage)
                    };
                    d.cmd_copy_buffer(cb, from, to, &region);
                    Ok(())
                });
            in_flight = still_in_flight;
            if in_flight {
                return copied.map(|_| Vec::new());
            }
            let out = if up.is_none() {
                std::slice::from_raw_parts(ptr, len as usize).to_vec()
            } else {
                Vec::new()
            };
            d.unmap_memory(memory);
            copied.map(|_| out)
        })();
        if !in_flight {
            unsafe { d.free_memory(memory, None) };
        }
        r
    });
    if !in_flight {
        unsafe { d.destroy_buffer(stage, None) };
    }
    result
}

impl Plan {
    /// Uploads `input` (`(c, h, w)` floats), runs every step, reads the output back (`(c, h, w)` floats) and
    /// waits. With `split` the steps go in two submissions at the middle step. For tests and tools; the player
    /// records into its own command buffer.
    pub fn run_once(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        input: &[f32],
        split: bool,
    ) -> Result<Vec<f32>> {
        let [c, h, w] = self.input_shape;
        if input.len() != (c * h * w) as usize {
            return Err(inv("input length does not match the plan"));
        }
        let owner = self.owner.clone();
        let d = owner.device();
        let mut words: Vec<u32> = pack::pack_quads(input, self.input_shape)
            .iter()
            .map(|x| x.to_bits())
            .collect();
        if self.input_packed {
            // Int8 codes, four per word (the first in the lowest byte).
            words = words
                .chunks(4)
                .map(|q| {
                    q.iter().enumerate().fold(0u32, |w, (i, &b)| {
                        let code = f32::from_bits(b).round_ties_even().clamp(-127.0, 127.0) as i8;
                        w | (u32::from(code as u8) << (8 * i))
                    })
                })
                .collect();
        }
        let mut scratch = Scratch {
            owner: owner.clone(),
            pool: vk::CommandPool::null(),
            fence: vk::Fence::null(),
            staging: Vec::new(),
            in_flight: false,
        };
        unsafe {
            scratch.pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family),
                None,
            )?;
            scratch.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
            for size in [self.input.1, self.output().1] {
                let buffer = create_buffer(d, size)?;
                scratch.staging.push((buffer, vk::DeviceMemory::null()));
                let memory = allocate_for(&*owner, buffer, &host_flags())?;
                scratch.staging.last_mut().unwrap().1 = memory;
            }
            let (stage_in, stage_out) = (scratch.staging[0], scratch.staging[1]);
            let ptr = d
                .map_memory(stage_in.1, 0, self.input.1, vk::MemoryMapFlags::empty())?
                .cast::<u32>();
            std::ptr::copy_nonoverlapping(words.as_ptr(), ptr, words.len());
            d.unmap_memory(stage_in.1);

            let n = self.steps();
            let parts: Vec<Range<usize>> = if split {
                vec![0..n / 2, n / 2..n]
            } else {
                std::iter::once(0..n).collect()
            };
            let last = parts.len() - 1;
            let mut cbs = Vec::new();
            for (i, part) in parts.into_iter().enumerate() {
                let cb = d.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(scratch.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )?[0];
                d.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                if i == 0 {
                    d.cmd_copy_buffer(
                        cb,
                        stage_in.0,
                        self.input.0,
                        &[vk::BufferCopy::default().size(self.input.1)],
                    );
                }
                self.record(cb, part, None)?;
                if i == last {
                    d.cmd_copy_buffer(
                        cb,
                        self.output().0,
                        stage_out.0,
                        &[vk::BufferCopy::default().size(self.output().1)],
                    );
                }
                d.end_command_buffer(cb)?;
                cbs.push(cb);
            }
            // Back to back, one fence after the last: the barrier at the end of the first half is what orders
            // the second one.
            for (i, cb) in cbs.iter().enumerate() {
                let fence = if i == last {
                    scratch.fence
                } else {
                    vk::Fence::null()
                };
                submit(
                    &*owner,
                    queue,
                    &[vk::SubmitInfo::default().command_buffers(&[*cb])],
                    fence,
                )?;
                scratch.in_flight = true;
            }
            d.wait_for_fences(&[scratch.fence], true, u64::MAX)?;
            scratch.in_flight = false;
            let ptr = d
                .map_memory(stage_out.1, 0, self.output().1, vk::MemoryMapFlags::empty())?
                .cast::<f32>();
            let mut out = vec![0.0f32; self.output().1 as usize / 4];
            std::ptr::copy_nonoverlapping(ptr, out.as_mut_ptr(), out.len());
            d.unmap_memory(stage_out.1);
            if self.luma_only {
                out.truncate((self.output_size[1] * self.output_size[2]) as usize);
                return Ok(out);
            }
            Ok(pack::unpack_quads(&out, self.output_size))
        }
    }

    /// Runs the embedded model and input of `precision` (a small convolution network with shuffles and a crop
    /// in fp32; a chain of convolutions with a fused ReLU, packing passes and residual adds in int8) and
    /// returns the largest absolute error against the embedded reference; a value outside `1e-4 * |want| + 1e-5`
    /// (int8: `1e-3 * |want| + 1e-3`, the simulation and the GPU round a few values apart) is an error.
    /// Submits to `queue` (of `queue_family`) and waits.
    pub fn self_test(
        owner: Arc<dyn DeviceOwner>,
        queue: vk::Queue,
        queue_family: u32,
        precision: Precision,
    ) -> Result<f64> {
        let (model_bytes, input_bytes, output_bytes, rel, abs, size) = match precision {
            Precision::Fp32 => (
                &include_bytes!("../selftest/model.rpvnn")[..],
                &include_bytes!("../selftest/input.f32")[..],
                &include_bytes!("../selftest/output.f32")[..],
                1e-4,
                1e-5,
                [5, 7],
            ),
            Precision::Int8 => (
                &include_bytes!("../selftest/model_int8.rpvnn")[..],
                &include_bytes!("../selftest/input_int8.f32")[..],
                &include_bytes!("../selftest/output_int8.f32")[..],
                1e-3,
                1e-3,
                [5, 7],
            ),
        };
        let floats = |b: &[u8]| -> Vec<f32> {
            b.as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect()
        };
        let input = floats(input_bytes);
        let want = floats(output_bytes);
        let model = Model::parse(model_bytes, &crate::sha256(model_bytes))?;
        let mut plan = Plan::new(owner, &model, size, precision, NN_BUDGET)?;
        let got = plan.run_once(queue, queue_family, &input, false)?;
        if got.len() != want.len() {
            return Err(inv("self test: output size differs"));
        }
        let mut worst = 0.0f64;
        for (g, w) in got.iter().zip(&want) {
            let e = f64::from((g - w).abs());
            if e > rel * f64::from(w.abs()) + abs {
                return Err(inv(format!("self test: got {g}, want {w}")));
            }
            worst = worst.max(e);
        }
        Ok(worst)
    }
}

impl Plan {
    /// The median cost of each step on this device, in milliseconds: a warm-up, then `runs` timed
    /// runs of the whole plan with timestamp queries (`valid_bits` is the queue family's
    /// `timestamp_valid_bits`, the clock period comes from the device limits). Run it where the
    /// plan is created, never on the presentation path. Each submission takes the owner's submit
    /// lock (when it has one) and the wait for its fence is outside it, so other threads keep
    /// submitting to the queue meanwhile (and the measured cost includes their work).
    pub fn measure_steps(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
    ) -> Result<Vec<f64>> {
        self.measure_step_batches(
            queue,
            queue_family,
            valid_bits,
            warmup,
            runs,
            self.steps(),
            || false,
        )
    }

    /// Measure complete passes through the plan, allowing other work between batches.
    #[allow(clippy::too_many_arguments)]
    pub fn measure_step_batches(
        &mut self,
        queue: vk::Queue,
        queue_family: u32,
        valid_bits: u32,
        warmup: usize,
        runs: usize,
        steps_per_submit: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<f64>> {
        let owner = self.owner.clone();
        measure(
            &*owner,
            self.steps(),
            queue,
            queue_family,
            valid_bits,
            warmup,
            runs,
            steps_per_submit,
            cancelled,
            &mut |cb, q, steps| unsafe { self.record(cb, steps, Some((q, 0))) },
        )
    }
}

/// Measure `n` steps with timestamps from query 0 of the pool in each submission.
#[allow(clippy::too_many_arguments)]
pub(crate) fn measure(
    owner: &dyn DeviceOwner,
    n: usize,
    queue: vk::Queue,
    queue_family: u32,
    valid_bits: u32,
    warmup: usize,
    runs: usize,
    steps_per_submit: usize,
    cancelled: impl Fn() -> bool,
    record: &mut dyn FnMut(vk::CommandBuffer, vk::QueryPool, Range<usize>) -> Result<()>,
) -> Result<Vec<f64>> {
    {
        if valid_bits == 0 || n == 0 || runs == 0 || steps_per_submit == 0 {
            return Err(inv("no timestamps to measure the steps with"));
        }
        let batch = steps_per_submit.min(n);
        let ranges = || {
            (0..n)
                .step_by(batch)
                .map(|start| start..(start + batch).min(n))
        };
        let mask = if valid_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << valid_bits) - 1
        };
        let ms_per_tick = f64::from(owner.limits().timestamp_period) / 1e6;
        let d = owner.device();
        let mut samples: Vec<Vec<f64>> = Vec::new();
        unsafe {
            let queries = d.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(batch as u32 + 1),
                None,
            )?;
            let pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family),
                None,
            );
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None);
            let result =
                (|| -> Result<()> {
                    let (pool, fence) = (pool?, fence?);
                    let commands = d.allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(n.div_ceil(batch) as u32),
                    )?;
                    for (&cb, steps) in commands.iter().zip(ranges()) {
                        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())?;
                        d.cmd_reset_query_pool(cb, queries, 0, steps.len() as u32 + 1);
                        record(cb, queries, steps)?;
                        d.end_command_buffer(cb)?;
                    }
                    let mut ticks = vec![0u64; batch + 1];
                    for run in 0..warmup + runs {
                        let mut times = Vec::new();
                        for (&cb, steps) in commands.iter().zip(ranges()) {
                            if cancelled() {
                                return Err(inv("step measurement cancelled"));
                            }
                            submit(
                                owner,
                                queue,
                                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                                fence,
                            )?;
                            d.wait_for_fences(&[fence], true, u64::MAX)?;
                            d.reset_fences(&[fence])?;
                            if run >= warmup {
                                let ticks = &mut ticks[..=steps.len()];
                                d.get_query_pool_results(
                                    queries,
                                    0,
                                    ticks,
                                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                                )?;
                                times.extend(ticks.windows(2).map(|t| {
                                    (t[1].wrapping_sub(t[0]) & mask) as f64 * ms_per_tick
                                }));
                            }
                        }
                        if run >= warmup {
                            samples.push(times);
                        }
                    }
                    Ok(())
                })();
            if let Ok(fence) = fence {
                d.destroy_fence(fence, None);
            }
            if let Ok(pool) = pool {
                d.destroy_command_pool(pool, None);
            }
            d.destroy_query_pool(queries, None);
            result?;
        }
        Ok((0..n)
            .map(|i| {
                let mut v: Vec<f64> = samples.iter().map(|s| s[i]).collect();
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            })
            .collect())
    }
}

impl rpv_image_vk::production::NeuralNet for Plan {
    fn input(&self) -> (vk::Buffer, u64) {
        Plan::input(self)
    }
    fn output(&self) -> (vk::Buffer, u64) {
        Plan::output(self)
    }
    fn output_pair(&self) -> Option<[(vk::Buffer, u64); 2]> {
        Plan::output_pair(self)
    }
    fn output_slot(&self) -> usize {
        Plan::output_slot(self)
    }
    fn set_output_slot(&mut self, slot: usize) {
        Plan::set_output_slot(self, slot)
    }
    fn preserves_input(&self) -> bool {
        Plan::preserves_input(self)
    }
    fn enable_dup_gate(
        &mut self,
        flag_buf: vk::Buffer,
        flag_word: u32,
    ) -> rpv_image_vk::Result<()> {
        Plan::enable_dup_gate(self, flag_buf, flag_word).map_err(|e| match e {
            Error::Vulkan(v) => rpv_image_vk::Error::Vulkan(v),
            _ => rpv_image_vk::Error::Invalid("neural duplicate gate"),
        })
    }
    fn output_size(&self) -> [u32; 3] {
        Plan::output_size(self)
    }
    fn luma_only(&self) -> bool {
        Plan::luma_only(self)
    }
    fn steps(&self) -> usize {
        Plan::steps(self)
    }
    unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
    ) -> rpv_image_vk::Result<()> {
        unsafe { Plan::record(self, cb, steps, None) }.map_err(|e| match e {
            Error::Vulkan(v) => rpv_image_vk::Error::Vulkan(v),
            _ => rpv_image_vk::Error::Invalid("neural network step range"),
        })
    }
    unsafe fn record_if_nonzero(
        &mut self,
        cb: vk::CommandBuffer,
        steps: Range<usize>,
    ) -> rpv_image_vk::Result<bool> {
        unsafe { Plan::record_if_nonzero(self, cb, steps) }.map_err(|e| match e {
            Error::Vulkan(v) => rpv_image_vk::Error::Vulkan(v),
            _ => rpv_image_vk::Error::Invalid("neural network indirect step range"),
        })
    }
}

include!(concat!(env!("OUT_DIR"), "/nn-samples.rs"));

/// The timing stand-in of RIFE's fused block-input pass (`sample.rs`): one dispatch with buffers, pipeline and
/// descriptor set of its own. It reproduces the fetches and writes of the pass, not its values.
pub struct SampleProbe {
    owner: Arc<dyn DeviceOwner>,
    buffers: Vec<(vk::Buffer, vk::DeviceMemory)>,
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    push: [u8; PUSH_WORDS * 4],
    groups: [u32; 3],
    /// Zero the device-side inputs before the pass (the conversion and the final pass read no host data).
    zero: bool,
}

impl SampleProbe {
    /// `key`: `(fetches, output quads, half the fetches from the previous grid, packed output)`, one of the
    /// compiled passes. `grid`: the block grid; `source`: the full-size grid of the pictures and features;
    /// `previous`: the previous block's input grid (read only with `key.2`).
    pub fn new(
        owner: Arc<dyn DeviceOwner>,
        key: (u32, u32, bool, bool),
        grid: [u32; 2],
        source: [u32; 2],
        previous: [u32; 2],
    ) -> Result<SampleProbe> {
        let code = SAMPLES
            .iter()
            .find(|(k, _)| *k == key)
            .ok_or_else(|| inv("no compiled sample pass for this key"))?
            .1;
        let d = owner.device();
        let mut probe = SampleProbe {
            owner: owner.clone(),
            buffers: Vec::new(),
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            push: [0; PUSH_WORDS * 4],
            groups: [grid[0].div_ceil(8), grid[1].div_ceil(8), 1],
            zero: !(key.0 > 0 && key.0 < 900),
        };
        let pixels = |g: [u32; 2]| u64::from(g[0]) * u64::from(g[1]);
        let quad = if key.3 { 4 } else { 16 };
        // Block pass: source (four quads per pixel), offsets (one vec2 per grid pixel, filled), destination.
        // Colour conversion (0): picture, unused, picture. Final pass (900 + n): the five coarse outputs (13
        // quads per texel of grid `w >> (4 - b)`), `n` pictures, destination; all on the device.
        let block = key.0 > 0 && key.0 < 900;
        let coarse: u64 = (0..5)
            .map(|b| pixels([grid[0] >> (4 - b), grid[1] >> (4 - b)]) * 13 * 16)
            .sum();
        let sizes = match key.0 {
            0 => [pixels(grid) * 16, 16, pixels(grid) * 16],
            900.. => [
                coarse,
                pixels(grid) * 16 * u64::from(key.0 - 900),
                pixels(grid) * 16,
            ],
            _ => [
                pixels(source) * 64,
                pixels(grid) * 8,
                pixels(grid) * u64::from(key.1) * quad,
            ],
        };
        let local = [
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::empty(),
        ];
        for (i, size) in sizes.into_iter().enumerate() {
            let buffer = create_buffer(d, size)?;
            probe.buffers.push((buffer, vk::DeviceMemory::null()));
            let prefs: &[vk::MemoryPropertyFlags] = if i == 1 && block {
                &host_flags()
            } else {
                &local
            };
            probe.buffers[i].1 = allocate_for(&*owner, buffer, prefs)?;
        }
        unsafe {
            if block {
                // A smooth flow of up to 8 px that varies across the picture, as an optical flow does.
                let (buffer, memory) = probe.buffers[1];
                let size = d.get_buffer_memory_requirements(buffer).size;
                let ptr = d
                    .map_memory(memory, 0, size, vk::MemoryMapFlags::empty())?
                    .cast::<f32>();
                let tau = std::f32::consts::TAU;
                for i in 0..pixels(grid) as usize {
                    let u = (i % grid[0] as usize) as f32 / grid[0] as f32;
                    let v = (i / grid[0] as usize) as f32 / grid[1] as f32;
                    *ptr.add(2 * i) = 8.0 * (tau * (1.5 * u + 0.7 * v)).sin();
                    *ptr.add(2 * i + 1) = 6.0 * (tau * (1.1 * u - 0.9 * v)).cos();
                }
                d.unmap_memory(memory);
            }
            let bindings: Vec<_> = (0..BINDINGS)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            probe.set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            probe.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[probe.set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(PUSH_WORDS as u32 * 4)]),
                None,
            )?;
            let words = crate::decode_spv(code)?;
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let cache_guard = owner
                .pipeline_cache()
                .map(|c| c.write().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            let made = d.create_compute_pipelines(
                cache,
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(probe.layout)
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(module)
                            .name(c"main"),
                    )],
                None,
            );
            drop(cache_guard);
            d.destroy_shader_module(module, None);
            probe.pipeline = made.map_err(|(_, e)| e)?[0];
            probe.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(BINDINGS)]),
                None,
            )?;
            probe.set = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(probe.pool)
                    .set_layouts(&[probe.set_layout]),
            )?[0];
            // Bindings 0..=5: source, (source), offsets, (source), destination, (source).
            let of = [0, 0, 1, 0, 2, 0];
            let infos: Vec<_> = of
                .iter()
                .map(|&b| {
                    vk::DescriptorBufferInfo::default()
                        .buffer(probe.buffers[b].0)
                        .range(vk::WHOLE_SIZE)
                })
                .collect();
            let writes: Vec<_> = infos
                .iter()
                .enumerate()
                .map(|(binding, info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(probe.set)
                        .dst_binding(binding as u32)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(std::slice::from_ref(info))
                })
                .collect();
            d.update_descriptor_sets(&writes, &[]);
        }
        let words = [
            grid[0],
            grid[1],
            source[0],
            source[1],
            previous[0],
            previous[1],
            0.05f32.to_bits(),
        ];
        for (at, word) in words.iter().enumerate() {
            probe.push[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        Ok(probe)
    }

    /// Records the pass with a barrier before and after it; with `queries`, a timestamp before and one after.
    ///
    /// # Safety
    /// As [`Plan::record`].
    pub unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        queries: Option<(vk::QueryPool, u32)>,
    ) -> Result<()> {
        let d = self.owner.device();
        unsafe {
            if self.zero {
                barrier(d, cb);
                for &(buffer, _) in &self.buffers[..2] {
                    d.cmd_fill_buffer(cb, buffer, 0, vk::WHOLE_SIZE, 0);
                }
            }
            if let Some((pool, first)) = queries {
                d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, pool, first);
            }
            barrier(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            d.cmd_push_constants(
                cb,
                self.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                &self.push,
            );
            let [x, y, z] = self.groups;
            d.cmd_dispatch(cb, x, y, z);
            if let Some((pool, first)) = queries {
                d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, pool, first + 1);
            }
            barrier(d, cb);
        }
        Ok(())
    }
}

impl Drop for SampleProbe {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            for &(buffer, memory) in &self.buffers {
                d.destroy_buffer(buffer, None);
                if memory != vk::DeviceMemory::null() {
                    d.free_memory(memory, None);
                }
            }
            if self.pipeline != vk::Pipeline::null() {
                d.destroy_pipeline(self.pipeline, None);
            }
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}
