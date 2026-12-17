//! Deterministic AV1 grain on the compute queue, leaving reference images untouched.
use crate::{
    DeviceContext, GpuFrame, Lease,
    frame::Pool,
    resource::{Buffer, CommandPool, Image, Timeline},
    vk_error,
};
use ash::vk;
use rpv_core::{Error, Result};
use std::sync::{Arc, Mutex, atomic::Ordering};

const RING_LEN: usize = 4;

struct GrainSlot {
    cmd: vk::CommandBuffer,
    set_ssbo: vk::DescriptorSet,
    set_storage: vk::DescriptorSet,
    value: u64,
    params: Option<Buffer>,
    scratch: Option<Buffer>,
    output: Option<Buffer>,
    kept_input: Option<Lease>,
    kept_output: Option<Arc<Image>>,
}

pub(crate) struct Engine {
    ctx: Arc<DeviceContext>,
    layout_ssbo: vk::DescriptorSetLayout,
    layout_storage: vk::DescriptorSetLayout,
    pipeline_layout_ssbo: vk::PipelineLayout,
    pipeline_layout_storage: vk::PipelineLayout,
    pipeline_ssbo: vk::Pipeline,
    pipeline_storage8: vk::Pipeline,
    pipeline_storage10: vk::Pipeline,
    storage8: bool,
    storage10: bool,
    descriptors: vk::DescriptorPool,
    commands: Option<CommandPool>,
    timeline: Arc<Timeline>,
    value: u64,
    ring: Vec<GrainSlot>,
    next_slot: usize,
    scratch_fallback: Vec<u32>,
    pool: Pool,
    uncertain: bool,
}

pub(crate) fn validate(
    ctx: &DeviceContext,
    width: u32,
    height: u32,
    depth: u8,
    g: &vk::native::StdVideoAV1FilmGrain,
) -> Result<()> {
    let invalid = || Error::Invalid("AV1 grain parameters or allocation bounds".into());
    if width == 0
        || height == 0
        || !matches!(depth, 8 | 10)
        || g.num_y_points > 14
        || g.num_cb_points > 10
        || g.num_cr_points > 10
        || g.ar_coeff_lag > 3
        || g.ar_coeff_shift_minus_6 > 3
        || g.grain_scale_shift > 3
        || g.grain_scaling_minus_8 > 3
    {
        return Err(invalid());
    }
    for (points, count) in [
        (g.point_y_value.as_slice(), g.num_y_points),
        (g.point_cb_value.as_slice(), g.num_cb_points),
        (g.point_cr_value.as_slice(), g.num_cr_points),
    ] {
        if points[..count as usize].windows(2).any(|w| w[0] >= w[1]) {
            return Err(invalid());
        }
    }
    let bytes = if depth == 8 { 1u64 } else { 2 };
    let total = (u64::from(width) * u64::from(height) * bytes).next_multiple_of(4)
        + u64::from(width.div_ceil(2)) * u64::from(height.div_ceil(2)) * 2 * bytes;
    let scratch = (10200 + u64::from(width.div_ceil(32)) * u64::from(height.div_ceil(32))) * 4;
    let limits = ctx.limits;
    if total > i32::MAX as u64
        || total.next_multiple_of(4) > u64::from(limits.max_storage_buffer_range)
        || scratch > u64::from(limits.max_storage_buffer_range)
        || limits.max_compute_work_group_count[0] < 256
        || total.div_ceil(65536) > u64::from(limits.max_compute_work_group_count[1])
    {
        return Err(Error::Unsupported(
            "AV1 grain exceeds compute buffer or dispatch capabilities".into(),
        ));
    }
    Ok(())
}

unsafe fn compile_pipeline(
    ctx: &DeviceContext,
    layout: vk::PipelineLayout,
    bytes: &[u8],
    name: &std::ffi::CStr,
) -> Result<vk::Pipeline> {
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|x| u32::from_le_bytes(*x))
        .collect();
    let module = unsafe {
        ctx.device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
    }
    .map_err(vk_error)?;
    let info = vk::ComputePipelineCreateInfo::default()
        .stage(
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(name),
        )
        .layout(layout);
    let cache_guard = ctx.pipeline_cache_write();
    let cache = cache_guard
        .as_deref()
        .copied()
        .unwrap_or(vk::PipelineCache::null());
    let result = unsafe { ctx.device.create_compute_pipelines(cache, &[info], None) };
    drop(cache_guard);
    unsafe { ctx.device.destroy_shader_module(module, None) };
    match result {
        Ok(v) => Ok(v[0]),
        Err((v, e)) => {
            for pipeline in v {
                unsafe { ctx.device.destroy_pipeline(pipeline, None) };
            }
            Err(vk_error(e))
        }
    }
}

fn write_u32_buffer(
    buf: &mut Buffer,
    fallback: &mut Vec<u32>,
    words: usize,
    fill: impl FnOnce(&mut [u32]),
) -> Result<()> {
    let byte_len = words * 4;
    if let Some(slice) = buf.as_mut_slice()
        && slice.len() >= byte_len
    {
        // SAFETY: u8 and u32 have no invalid bit patterns; alignment is checked by align_to_mut.
        let (prefix, aligned, _) = unsafe { slice[..byte_len].align_to_mut::<u32>() };
        if prefix.is_empty() && aligned.len() == words {
            fill(aligned);
            return Ok(());
        }
    }
    fallback.resize(words, 0);
    fill(&mut fallback[..words]);
    let mut bytes = Vec::with_capacity(byte_len);
    for w in &fallback[..words] {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    buf.write(&bytes)
}

impl Engine {
    pub fn new(ctx: &Arc<DeviceContext>) -> Result<Self> {
        let storage8 = Image::supports_plain_storage(ctx, vk::Format::G8_B8R8_2PLANE_420_UNORM);
        let storage10 = Image::supports_plain_storage(
            ctx,
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
        );
        let has_storage = storage8 || storage10;

        let commands = CommandPool::new(ctx, ctx.compute_family)?;
        let cmds = commands.allocate(RING_LEN as u32)?;
        let timeline = Timeline::new(ctx)?;
        let ring = cmds
            .into_iter()
            .map(|cmd| GrainSlot {
                cmd,
                set_ssbo: vk::DescriptorSet::null(),
                set_storage: vk::DescriptorSet::null(),
                value: 0,
                params: None,
                scratch: None,
                output: None,
                kept_input: None,
                kept_output: None,
            })
            .collect();
        let mut s = Self {
            ctx: ctx.clone(),
            layout_ssbo: vk::DescriptorSetLayout::null(),
            layout_storage: vk::DescriptorSetLayout::null(),
            pipeline_layout_ssbo: vk::PipelineLayout::null(),
            pipeline_layout_storage: vk::PipelineLayout::null(),
            pipeline_ssbo: vk::Pipeline::null(),
            pipeline_storage8: vk::Pipeline::null(),
            pipeline_storage10: vk::Pipeline::null(),
            storage8,
            storage10,
            descriptors: vk::DescriptorPool::null(),
            commands: Some(commands),
            timeline,
            value: 0,
            ring,
            next_slot: 0,
            scratch_fallback: Vec::new(),
            pool: Arc::new(Mutex::new(Vec::new())),
            uncertain: false,
        };

        let bindings_ssbo: [vk::DescriptorSetLayoutBinding<'_>; 5] = std::array::from_fn(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(if i < 3 {
                    vk::DescriptorType::STORAGE_BUFFER
                } else {
                    vk::DescriptorType::SAMPLED_IMAGE
                })
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        unsafe {
            s.layout_ssbo = ctx
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings_ssbo),
                    None,
                )
                .map_err(vk_error)?;
            s.pipeline_layout_ssbo = ctx
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&[s.layout_ssbo]),
                    None,
                )
                .map_err(vk_error)?;

            if has_storage {
                let bindings_storage: [vk::DescriptorSetLayoutBinding<'_>; 6] =
                    std::array::from_fn(|i| {
                        vk::DescriptorSetLayoutBinding::default()
                            .binding(i as u32)
                            .descriptor_type(match i {
                                0 | 1 => vk::DescriptorType::STORAGE_BUFFER,
                                2 | 3 => vk::DescriptorType::SAMPLED_IMAGE,
                                _ => vk::DescriptorType::STORAGE_IMAGE,
                            })
                            .descriptor_count(1)
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                    });
                s.layout_storage = ctx
                    .device
                    .create_descriptor_set_layout(
                        &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings_storage),
                        None,
                    )
                    .map_err(vk_error)?;
                s.pipeline_layout_storage = ctx
                    .device
                    .create_pipeline_layout(
                        &vk::PipelineLayoutCreateInfo::default().set_layouts(&[s.layout_storage]),
                        None,
                    )
                    .map_err(vk_error)?;
            }

            let mut pool_sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: RING_LEN as u32 * if has_storage { 5 } else { 3 },
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: RING_LEN as u32 * if has_storage { 4 } else { 2 },
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: RING_LEN as u32 * 2,
                },
            ];
            let sizes_slice = if has_storage {
                &pool_sizes[..]
            } else {
                &pool_sizes[..2]
            };
            let max_sets = RING_LEN as u32 * if has_storage { 2 } else { 1 };
            s.descriptors = ctx
                .device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(max_sets)
                        .pool_sizes(sizes_slice),
                    None,
                )
                .map_err(vk_error)?;
            let ssbo_layouts = [s.layout_ssbo; RING_LEN];
            let ssbo_sets = ctx
                .device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(s.descriptors)
                        .set_layouts(&ssbo_layouts),
                )
                .map_err(vk_error)?;
            for (slot, set) in s.ring.iter_mut().zip(ssbo_sets) {
                slot.set_ssbo = set;
            }
            if has_storage {
                let storage_layouts = [s.layout_storage; RING_LEN];
                let storage_sets = ctx
                    .device
                    .allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(s.descriptors)
                            .set_layouts(&storage_layouts),
                    )
                    .map_err(vk_error)?;
                for (slot, set) in s.ring.iter_mut().zip(storage_sets) {
                    slot.set_storage = set;
                }
            }
            let _ = &mut pool_sizes;
        }
        Ok(s)
    }

    fn reclaim_completed(&mut self) -> Result<()> {
        if self.uncertain {
            return Ok(());
        }
        let reached = unsafe {
            self.ctx
                .device
                .get_semaphore_counter_value(self.timeline.handle)
        }
        .map_err(vk_error)?;
        for slot in &mut self.ring {
            if slot.value > 0 && slot.value <= reached {
                slot.value = 0;
                slot.kept_input = None;
                slot.kept_output = None;
            }
        }
        Ok(())
    }

    pub fn apply(
        &mut self,
        input: &GpuFrame,
        g: &vk::native::StdVideoAV1FilmGrain,
    ) -> Result<GpuFrame> {
        let depth = if input.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
            8
        } else {
            10
        };
        validate(&self.ctx, input.width, input.height, depth, g)?;
        if input.crop != [0, 0]
            || !matches!(
                input.format,
                vk::Format::G8_B8R8_2PLANE_420_UNORM
                    | vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
            )
        {
            return Err(Error::Invalid("AV1 grain input layout".into()));
        }

        self.reclaim_completed()?;
        let idx = self.next_slot;
        self.next_slot = (idx + 1) % RING_LEN;
        let pending_value = self.ring[idx].value;
        if pending_value > 0 {
            self.timeline
                .wait(pending_value)
                .inspect_err(|_| self.uncertain = true)?;
            self.ring[idx].value = 0;
            self.ring[idx].kept_input = None;
            self.ring[idx].kept_output = None;
        }

        let use_storage = if depth == 8 {
            self.storage8
        } else {
            self.storage10
        };
        let storage_pipeline = if !use_storage {
            if self.pipeline_ssbo == vk::Pipeline::null() {
                self.pipeline_ssbo = unsafe {
                    compile_pipeline(
                        &self.ctx,
                        self.pipeline_layout_ssbo,
                        include_bytes!(concat!(env!("OUT_DIR"), "/grain-main.spv")),
                        c"main",
                    )
                }?;
            }
            vk::Pipeline::null()
        } else if depth == 8 {
            if self.pipeline_storage8 == vk::Pipeline::null() {
                self.pipeline_storage8 = unsafe {
                    compile_pipeline(
                        &self.ctx,
                        self.pipeline_layout_storage,
                        include_bytes!(concat!(
                            env!("OUT_DIR"),
                            "/grain-storage8-main_storage.spv"
                        )),
                        c"main_storage",
                    )
                }?;
            }
            self.pipeline_storage8
        } else {
            if self.pipeline_storage10 == vk::Pipeline::null() {
                self.pipeline_storage10 = unsafe {
                    compile_pipeline(
                        &self.ctx,
                        self.pipeline_layout_storage,
                        include_bytes!(concat!(
                            env!("OUT_DIR"),
                            "/grain-storage10-main_storage.spv"
                        )),
                        c"main_storage",
                    )
                }?;
            }
            self.pipeline_storage10
        };

        let params_arr = rpv_image::av1_grain::parameters_array(
            input.width,
            input.height,
            depth,
            input.color.matrix,
            g,
        );
        let uv_offset = params_arr[23] as u64;
        let total = params_arr[24] as u64;
        let scratch_words = rpv_image::av1_grain::Templates::words420_len(
            input.width as usize,
            input.height as usize,
        );
        let scratch_bytes = (scratch_words as u64) * 4;

        let storage_extent = crate::resource::planar_extent(
            vk::Extent2D {
                width: input.width,
                height: input.height,
            },
            input.format,
        )?;
        let image = {
            let mut pool = self
                .pool
                .lock()
                .map_err(|_| Error::Invalid("grain image pool lock poisoned".into()))?;
            if let Some(i) = pool.iter().find(|i| {
                Arc::strong_count(i) == 1
                    && i.extent.width == storage_extent.width
                    && i.extent.height == storage_extent.height
                    && i.format == input.format
                    && (!use_storage || i.luma_storage != vk::ImageView::null())
            }) {
                i.clone()
            } else {
                reclaim_unused(&mut pool);
                if pool.len() >= 64 {
                    return Err(Error::Invalid(
                        "all grain image leases are still in use".into(),
                    ));
                }
                let extent = vk::Extent2D {
                    width: input.width,
                    height: input.height,
                };
                let i = if use_storage {
                    Image::plain_storage(&self.ctx, extent, input.format)?
                } else {
                    Image::plain(&self.ctx, extent, input.format)?
                };
                pool.push(i.clone());
                i
            }
        };

        let templates = rpv_image::av1_grain::Templates::new(g, u32::from(depth), [1, 1], 3);

        let slot = &mut self.ring[idx];
        if slot.params.is_none() {
            slot.params = Some(Buffer::new(
                &self.ctx,
                (params_arr.len() * 4) as u64,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                None,
            )?);
        }
        write_u32_buffer(
            slot.params.as_mut().unwrap(),
            &mut self.scratch_fallback,
            params_arr.len(),
            |dst| dst.copy_from_slice(&params_arr),
        )?;

        if slot.scratch.as_ref().is_none_or(|b| b.size < scratch_bytes) {
            let alloc = scratch_bytes
                .max(64 * 1024)
                .checked_next_power_of_two()
                .unwrap_or(scratch_bytes);
            slot.scratch = Some(Buffer::new(
                &self.ctx,
                alloc,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                None,
            )?);
        }
        write_u32_buffer(
            slot.scratch.as_mut().unwrap(),
            &mut self.scratch_fallback,
            scratch_words,
            |dst| templates.words420_into(g, input.width as usize, input.height as usize, dst),
        )?;

        if !use_storage
            && slot
                .output
                .as_ref()
                .is_none_or(|b| b.size < total.next_multiple_of(4))
        {
            let req = total.next_multiple_of(4);
            let alloc = req.checked_next_power_of_two().unwrap_or(req);
            slot.output = Some(Buffer::device_local(
                &self.ctx,
                alloc,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            )?);
        }

        let cmd = slot.cmd;
        let ctx = &self.ctx;
        if use_storage {
            let p_info = [vk::DescriptorBufferInfo::default()
                .buffer(slot.params.as_ref().unwrap().handle)
                .range(vk::WHOLE_SIZE)];
            let s_info = [vk::DescriptorBufferInfo::default()
                .buffer(slot.scratch.as_ref().unwrap().handle)
                .range(scratch_bytes)];
            let in_y = [vk::DescriptorImageInfo::default()
                .image_view(input.luma)
                .image_layout(vk::ImageLayout::GENERAL)];
            let in_uv = [vk::DescriptorImageInfo::default()
                .image_view(input.chroma)
                .image_layout(vk::ImageLayout::GENERAL)];
            let out_y = [vk::DescriptorImageInfo::default()
                .image_view(image.luma_storage)
                .image_layout(vk::ImageLayout::GENERAL)];
            let out_uv = [vk::DescriptorImageInfo::default()
                .image_view(image.chroma_storage)
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&p_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&s_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&in_y),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&in_uv),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(4)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&out_y),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_storage)
                    .dst_binding(5)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&out_uv),
            ];
            let cw = input.width.div_ceil(2);
            let ch = input.height.div_ceil(2);
            unsafe {
                ctx.device.update_descriptor_sets(&writes, &[]);
                ctx.device
                    .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                    .map_err(vk_error)?;
                ctx.device
                    .begin_command_buffer(
                        cmd,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(vk_error)?;
                let initialized = image.initialized.load(Ordering::Acquire);
                let layout = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(if initialized {
                        vk::PipelineStageFlags2::ALL_COMMANDS
                    } else {
                        vk::PipelineStageFlags2::NONE
                    })
                    .src_access_mask(if initialized {
                        vk::AccessFlags2::MEMORY_READ
                    } else {
                        vk::AccessFlags2::empty()
                    })
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                    .old_layout(if initialized {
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
                ctx.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&layout),
                );
                ctx.device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.pipeline_layout_storage,
                    0,
                    &[slot.set_storage],
                    &[],
                );
                ctx.device
                    .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, storage_pipeline);
                ctx.device
                    .cmd_dispatch(cmd, cw.div_ceil(16), ch.div_ceil(8), 1);
                let barrier = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ)];
                ctx.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&barrier),
                );
                ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
            }
        } else {
            let p_info = [vk::DescriptorBufferInfo::default()
                .buffer(slot.params.as_ref().unwrap().handle)
                .range(vk::WHOLE_SIZE)];
            let s_info = [vk::DescriptorBufferInfo::default()
                .buffer(slot.scratch.as_ref().unwrap().handle)
                .range(scratch_bytes)];
            let o_info = [vk::DescriptorBufferInfo::default()
                .buffer(slot.output.as_ref().unwrap().handle)
                .range(total.next_multiple_of(4))];
            let in_y = [vk::DescriptorImageInfo::default()
                .image_view(input.luma)
                .image_layout(vk::ImageLayout::GENERAL)];
            let in_uv = [vk::DescriptorImageInfo::default()
                .image_view(input.chroma)
                .image_layout(vk::ImageLayout::GENERAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_ssbo)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&p_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_ssbo)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&s_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_ssbo)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&o_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_ssbo)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&in_y),
                vk::WriteDescriptorSet::default()
                    .dst_set(slot.set_ssbo)
                    .dst_binding(4)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&in_uv),
            ];
            unsafe {
                ctx.device.update_descriptor_sets(&writes, &[]);
                ctx.device
                    .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                    .map_err(vk_error)?;
                ctx.device
                    .begin_command_buffer(
                        cmd,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(vk_error)?;
                ctx.device.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.pipeline_layout_ssbo,
                    0,
                    &[slot.set_ssbo],
                    &[],
                );
                ctx.device.cmd_bind_pipeline(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.pipeline_ssbo,
                );
                ctx.device
                    .cmd_dispatch(cmd, 256, total.div_ceil(65536) as u32, 1);
                let barrier = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
                let initialized = image.initialized.load(Ordering::Acquire);
                let layout = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(if initialized {
                        vk::PipelineStageFlags2::ALL_COMMANDS
                    } else {
                        vk::PipelineStageFlags2::NONE
                    })
                    .src_access_mask(if initialized {
                        vk::AccessFlags2::MEMORY_READ
                    } else {
                        vk::AccessFlags2::empty()
                    })
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(if initialized {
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
                ctx.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default()
                        .memory_barriers(&barrier)
                        .image_memory_barriers(&layout),
                );
                let regions = [
                    vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::PLANE_0)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: input.width,
                            height: input.height,
                            depth: 1,
                        }),
                    vk::BufferImageCopy::default()
                        .buffer_offset(uv_offset)
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::PLANE_1)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: input.width.div_ceil(2),
                            height: input.height.div_ceil(2),
                            depth: 1,
                        }),
                ];
                ctx.device.cmd_copy_buffer_to_image(
                    cmd,
                    slot.output.as_ref().unwrap().handle,
                    image.handle,
                    vk::ImageLayout::GENERAL,
                    &regions,
                );
                let barrier = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ)];
                ctx.device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&barrier),
                );
                ctx.device.end_command_buffer(cmd).map_err(vk_error)?;
            }
        }

        let next = self.value + 1;
        let waits = [vk::SemaphoreSubmitInfo::default()
            .semaphore(input.ready.0)
            .value(input.ready.1)
            .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)];
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline.handle)
            .value(next)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let submitted = {
            let queue = unsafe { ctx.device.get_device_queue(ctx.compute_family, 0) };
            let _lock = ctx.lock_queue(queue);
            unsafe {
                ctx.device.queue_submit2(
                    queue,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .signal_semaphore_infos(&signals)
                        .command_buffer_infos(&commands)],
                    vk::Fence::null(),
                )
            }
            .map_err(vk_error)
        };
        if let Err(e) = submitted {
            self.uncertain = true;
            std::mem::forget(input.lease.clone());
            std::mem::forget(image);
            std::mem::forget(slot.params.take());
            std::mem::forget(slot.scratch.take());
            std::mem::forget(slot.output.take());
            return Err(e);
        }

        self.value = next;
        slot.value = next;
        slot.kept_input = Some(input.lease.clone());
        slot.kept_output = Some(image.clone());
        image.initialized.store(true, Ordering::Release);

        Ok(GpuFrame {
            identity: input.identity(),
            pts: input.pts,
            width: input.width,
            height: input.height,
            format: input.format,
            color: input.color,
            image: image.handle,
            luma: image.luma,
            chroma: image.chroma,
            ready: (self.timeline.handle, next),
            lease: Lease {
                image,
                timeline: self.timeline.clone(),
                _pool: self.pool.clone(),
            },
            crop: [0; 2],
            metadata: Box::new(input.metadata()),
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.uncertain || self.timeline.wait(self.value).is_err() {
            std::mem::forget(self.commands.take());
            std::mem::forget(std::mem::take(&mut self.ring));
            std::mem::forget(self.pool.clone());
            std::mem::forget(self.timeline.clone());
            return;
        }
        unsafe {
            for p in [
                self.pipeline_ssbo,
                self.pipeline_storage8,
                self.pipeline_storage10,
            ] {
                if p != vk::Pipeline::null() {
                    self.ctx.device.destroy_pipeline(p, None);
                }
            }
            for pl in [self.pipeline_layout_ssbo, self.pipeline_layout_storage] {
                if pl != vk::PipelineLayout::null() {
                    self.ctx.device.destroy_pipeline_layout(pl, None);
                }
            }
            if self.descriptors != vk::DescriptorPool::null() {
                self.ctx
                    .device
                    .destroy_descriptor_pool(self.descriptors, None);
            }
            for l in [self.layout_ssbo, self.layout_storage] {
                if l != vk::DescriptorSetLayout::null() {
                    self.ctx.device.destroy_descriptor_set_layout(l, None);
                }
            }
        }
    }
}

fn reclaim_unused<T>(pool: &mut Vec<Arc<T>>) {
    pool.retain(|image| Arc::strong_count(image) > 1);
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    #[test]
    fn resizing_discards_unused_cached_images_and_preserves_outstanding_leases() {
        let leased = Arc::new(1);
        let mut pool = vec![leased.clone()];
        for i in 2..100 {
            pool.push(Arc::new(i));
        }
        reclaim_unused(&mut pool);
        assert_eq!(pool.len(), 1);
        assert!(Arc::ptr_eq(&pool[0], &leased));
        drop(leased);
        reclaim_unused(&mut pool);
        assert!(pool.is_empty());
    }
}
