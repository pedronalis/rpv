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
pub(crate) struct Engine {
    ctx: Arc<DeviceContext>,
    layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipelines: [vk::Pipeline; 2],
    descriptors: vk::DescriptorPool,
    set: vk::DescriptorSet,
    commands: Option<CommandPool>,
    cmd: vk::CommandBuffer,
    timeline: Arc<Timeline>,
    value: u64,
    params: Option<Buffer>,
    scratch: Option<Buffer>,
    output: Option<Buffer>,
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
    let limits = unsafe { ctx.instance.get_physical_device_properties(ctx.pdev) }.limits;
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
fn parameter_data(f: &GpuFrame, g: &vk::native::StdVideoAV1FilmGrain) -> Vec<u8> {
    let mut p = [0i32; 180];
    let bytes = if f.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
        1
    } else {
        2
    };
    let uv = (f.width * f.height * bytes).next_multiple_of(4);
    p[..25].copy_from_slice(&[
        f.width as i32,
        f.height as i32,
        if bytes == 1 { 8 } else { 10 },
        g.grain_seed as i32,
        g.ar_coeff_lag as i32,
        g.ar_coeff_shift_minus_6 as i32 + 6,
        g.grain_scale_shift as i32,
        g.grain_scaling_minus_8 as i32 + 8,
        g.flags.overlap_flag() as i32,
        g.flags.clip_to_restricted_range() as i32,
        g.flags.chroma_scaling_from_luma() as i32,
        f.color.matrix as i32,
        g.num_y_points as i32,
        g.num_cb_points as i32,
        g.num_cr_points as i32,
        g.cb_mult as i32,
        g.cb_luma_mult as i32,
        g.cb_offset as i32,
        g.cr_mult as i32,
        g.cr_luma_mult as i32,
        g.cr_offset as i32,
        f.height.div_ceil(32) as i32,
        f.width.div_ceil(32) as i32,
        uv as i32,
        (uv + f.width.div_ceil(2) * f.height.div_ceil(2) * 2 * bytes) as i32,
    ]);
    for (start, coeffs) in [
        (32, g.ar_coeffs_y_plus_128.as_slice()),
        (56, g.ar_coeffs_cb_plus_128.as_slice()),
        (81, g.ar_coeffs_cr_plus_128.as_slice()),
    ] {
        for (i, &v) in coeffs.iter().enumerate() {
            p[start + i] = v as u8 as i32 - 128;
        }
    }
    for (start, x, y) in [
        (
            112,
            g.point_y_value.as_slice(),
            g.point_y_scaling.as_slice(),
        ),
        (
            140,
            g.point_cb_value.as_slice(),
            g.point_cb_scaling.as_slice(),
        ),
        (
            160,
            g.point_cr_value.as_slice(),
            g.point_cr_scaling.as_slice(),
        ),
    ] {
        for (i, (&x, &y)) in x.iter().zip(y).enumerate() {
            p[start + i * 2] = x as i32;
            p[start + i * 2 + 1] = y as i32;
        }
    }
    p.iter().flat_map(|v| v.to_le_bytes()).collect()
}
impl Engine {
    pub fn new(ctx: &Arc<DeviceContext>) -> Result<Self> {
        let commands = CommandPool::new(ctx, ctx.compute_family)?;
        let cmd = commands.allocate(1)?[0];
        let timeline = Timeline::new(ctx)?;
        let mut s = Self {
            ctx: ctx.clone(),
            layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipelines: [vk::Pipeline::null(); 2],
            descriptors: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            commands: Some(commands),
            cmd,
            timeline,
            value: 0,
            params: None,
            scratch: None,
            output: None,
            pool: Arc::new(Mutex::new(Vec::new())),
            uncertain: false,
        };
        let bindings: Vec<_> = (0..5)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(if i < 3 {
                        vk::DescriptorType::STORAGE_BUFFER
                    } else {
                        vk::DescriptorType::SAMPLED_IMAGE
                    })
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        unsafe {
            s.layout = ctx
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(vk_error)?;
            s.pipeline_layout = ctx
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&[s.layout]),
                    None,
                )
                .map_err(vk_error)?;
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 3,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 2,
                },
            ];
            s.descriptors = ctx
                .device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(vk_error)?;
            s.set = ctx
                .device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(s.descriptors)
                        .set_layouts(&[s.layout]),
                )
                .map_err(vk_error)?[0];
            for (i, (bytes, name)) in [
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/grain-prepare.spv")).as_slice(),
                    c"prepare",
                ),
                (
                    include_bytes!(concat!(env!("OUT_DIR"), "/grain-main.spv")).as_slice(),
                    c"main",
                ),
            ]
            .iter()
            .enumerate()
            {
                let words: Vec<_> = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|x| u32::from_le_bytes(*x))
                    .collect();
                let module = ctx
                    .device
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(vk_error)?;
                let info = vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(module)
                            .name(name),
                    )
                    .layout(s.pipeline_layout);
                let result =
                    ctx.device
                        .create_compute_pipelines(vk::PipelineCache::null(), &[info], None);
                ctx.device.destroy_shader_module(module, None);
                match result {
                    Ok(v) => s.pipelines[i] = v[0],
                    Err((v, e)) => {
                        for pipeline in v {
                            ctx.device.destroy_pipeline(pipeline, None);
                        }
                        return Err(vk_error(e));
                    }
                }
            }
        }
        Ok(s)
    }
    pub fn apply(
        &mut self,
        input: &GpuFrame,
        g: &vk::native::StdVideoAV1FilmGrain,
    ) -> Result<GpuFrame> {
        validate(
            &self.ctx,
            input.width,
            input.height,
            if input.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
                8
            } else {
                10
            },
            g,
        )?;
        self.timeline.wait(self.value)?;
        if input.crop != [0, 0]
            || !matches!(
                input.format,
                vk::Format::G8_B8R8_2PLANE_420_UNORM
                    | vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
            )
        {
            return Err(Error::Invalid("AV1 grain input layout".into()));
        }
        let data = parameter_data(input, g);
        let total = i32::from_le_bytes(data[96..100].try_into().unwrap()) as u64;
        let scratch = (10200 + input.width.div_ceil(32) * input.height.div_ceil(32)) as u64 * 4;
        if self.params.is_none() {
            self.params = Some(Buffer::new(
                &self.ctx,
                data.len() as u64,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                None,
            )?);
        }
        self.params.as_ref().unwrap().write(&data)?;
        if self.scratch.as_ref().is_none_or(|b| b.size < scratch) {
            self.scratch = Some(Buffer::device_local(
                &self.ctx,
                scratch,
                vk::BufferUsageFlags::STORAGE_BUFFER,
            )?);
        }
        if self
            .output
            .as_ref()
            .is_none_or(|b| b.size < total.next_multiple_of(4))
        {
            self.output = Some(Buffer::device_local(
                &self.ctx,
                total.next_multiple_of(4),
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            )?);
        }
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
            }) {
                i.clone()
            } else {
                reclaim_unused(&mut pool);
                if pool.len() >= 64 {
                    return Err(Error::Invalid(
                        "all grain image leases are still in use".into(),
                    ));
                }
                let i = Image::plain(
                    &self.ctx,
                    vk::Extent2D {
                        width: input.width,
                        height: input.height,
                    },
                    input.format,
                )?;
                pool.push(i.clone());
                i
            }
        };
        let buffers: [_; 3] = [
            self.params.as_ref().unwrap(),
            self.scratch.as_ref().unwrap(),
            self.output.as_ref().unwrap(),
        ]
        .map(|b| {
            [vk::DescriptorBufferInfo::default()
                .buffer(b.handle)
                .range(b.size)]
        });
        let images = [
            [vk::DescriptorImageInfo::default()
                .image_view(input.luma)
                .image_layout(vk::ImageLayout::GENERAL)],
            [vk::DescriptorImageInfo::default()
                .image_view(input.chroma)
                .image_layout(vk::ImageLayout::GENERAL)],
        ];
        let mut writes = Vec::new();
        for (i, b) in buffers.iter().enumerate() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(i as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(b),
            );
        }
        for (i, b) in images.iter().enumerate() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(i as u32 + 3)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(b),
            );
        }
        let ctx = &self.ctx;
        unsafe {
            ctx.device.update_descriptor_sets(&writes, &[]);
            ctx.device
                .reset_command_pool(
                    self.commands.as_ref().unwrap().handle,
                    vk::CommandPoolResetFlags::empty(),
                )
                .map_err(vk_error)?;
            ctx.device
                .begin_command_buffer(
                    self.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)?;
            ctx.device.cmd_bind_descriptor_sets(
                self.cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline_layout,
                0,
                &[self.set],
                &[],
            );
            ctx.device.cmd_bind_pipeline(
                self.cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines[0],
            );
            ctx.device.cmd_dispatch(self.cmd, 1, 1, 1);
            let barrier = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_READ)];
            ctx.device.cmd_pipeline_barrier2(
                self.cmd,
                &vk::DependencyInfo::default().memory_barriers(&barrier),
            );
            ctx.device.cmd_bind_pipeline(
                self.cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines[1],
            );
            ctx.device
                .cmd_dispatch(self.cmd, 256, total.div_ceil(65536) as u32, 1);
            let barrier = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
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
            ctx.device.cmd_pipeline_barrier2(
                self.cmd,
                &vk::DependencyInfo::default()
                    .memory_barriers(&barrier)
                    .image_memory_barriers(&layout),
            );
            let uv_offset = i32::from_le_bytes(data[92..96].try_into().unwrap()) as u64;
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
                self.cmd,
                self.output.as_ref().unwrap().handle,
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
                self.cmd,
                &vk::DependencyInfo::default().memory_barriers(&barrier),
            );
            ctx.device.end_command_buffer(self.cmd).map_err(vk_error)?;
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
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(self.cmd)];
        let result = (|| {
            let lock = ctx
                .submit_lock
                .lock()
                .map_err(|_| Error::Invalid("Vulkan submit lock poisoned".into()))?;
            let queue = unsafe { ctx.device.get_device_queue(ctx.compute_family, 0) };
            let r = unsafe {
                ctx.device.queue_submit2(
                    queue,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .signal_semaphore_infos(&signals)
                        .command_buffer_infos(&commands)],
                    vk::Fence::null(),
                )
            }
            .map_err(vk_error);
            drop(lock);
            r?;
            self.value = next;
            self.timeline.wait(next)
        })();
        if let Err(e) = result {
            self.uncertain = true;
            std::mem::forget(input.lease.clone());
            std::mem::forget(image);
            return Err(e);
        }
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
            std::mem::forget(self.params.take());
            std::mem::forget(self.scratch.take());
            std::mem::forget(self.output.take());
            std::mem::forget(self.pool.clone());
            std::mem::forget(self.timeline.clone());
            return;
        }
        unsafe {
            for p in self.pipelines {
                self.ctx.device.destroy_pipeline(p, None);
            }
            self.ctx
                .device
                .destroy_pipeline_layout(self.pipeline_layout, None);
            self.ctx
                .device
                .destroy_descriptor_pool(self.descriptors, None);
            self.ctx
                .device
                .destroy_descriptor_set_layout(self.layout, None);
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
