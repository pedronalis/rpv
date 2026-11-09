//! Actual storage-image writes followed by explicit transfer/readback, no surface.
use crate::{
    Context, Error, Result,
    engine::{Buffer, checked_queue, finish_wait},
};
use ash::vk;
use std::sync::Arc;
#[derive(Clone, Copy)]
pub enum Precision {
    Fp16,
    Fp32,
}
impl Precision {
    fn format(self) -> vk::Format {
        match self {
            Self::Fp16 => vk::Format::R16G16B16A16_SFLOAT,
            Self::Fp32 => vk::Format::R32G32B32A32_SFLOAT,
        }
    }
    fn bytes(self) -> usize {
        match self {
            Self::Fp16 => 8,
            Self::Fp32 => 16,
        }
    }
}
struct Resources {
    ctx: Arc<Context>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pool: vk::DescriptorPool,
    commands: vk::CommandPool,
    fence: vk::Fence,
}
impl Resources {
    fn new(ctx: Arc<Context>) -> Self {
        Self {
            ctx,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            pool: vk::DescriptorPool::null(),
            commands: vk::CommandPool::null(),
            fence: vk::Fence::null(),
        }
    }
}
impl Drop for Resources {
    fn drop(&mut self) {
        unsafe {
            let d = self.ctx.dev();
            let _ = finish_wait(d.device_wait_idle(), || d.device_wait_idle());
            d.destroy_fence(self.fence, None);
            d.destroy_command_pool(self.commands, None);
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.pipeline_layout, None);
            d.destroy_descriptor_set_layout(self.layout, None);
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
        }
    }
}
fn validate(pixels: &[[f32; 4]], width: u32, height: u32) -> Result<usize> {
    let n = (width as usize)
        .checked_mul(height as usize)
        .ok_or(Error::Invalid("image extent overflow"))?;
    if width == 0
        || height == 0
        || width > 32768
        || height > 32768
        || n != pixels.len()
        || n > 1_048_576
        || pixels
            .iter()
            .flatten()
            .any(|v| !v.is_finite() || v.abs() > 65504.0)
    {
        return Err(Error::Invalid("storage-image proof dimensions/samples"));
    }
    Ok(n)
}
pub(crate) fn roundtrip(
    ctx: Arc<Context>,
    precision: Precision,
    pixels: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Result<Vec<f32>> {
    let n = validate(pixels, width, height)?;
    let _queue = checked_queue(
        || ctx.queue_lock.lock().unwrap_or_else(|p| p.into_inner()),
        || ctx.check(),
    )?;
    let mut r = Resources::new(ctx.clone());
    let d = ctx.dev();
    let dimensions = Buffer::new(ctx.clone(), 2)?;
    dimensions.write(&[width, height])?;
    let input = Buffer::new(ctx.clone(), n * 4)?;
    input.write(
        &pixels
            .iter()
            .flatten()
            .map(|v| v.to_bits())
            .collect::<Vec<u32>>(),
    )?;
    let output = Buffer::new(ctx.clone(), n * precision.bytes() / 4)?;
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1);
    unsafe {
        r.image = d.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(precision.format())
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(
                    vk::ImageUsageFlags::STORAGE
                        | vk::ImageUsageFlags::TRANSFER_SRC
                        | vk::ImageUsageFlags::SAMPLED
                        | vk::ImageUsageFlags::COLOR_ATTACHMENT,
                )
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED),
            None,
        )?;
        let req = d.get_image_memory_requirements(r.image);
        if req.size + (n * 32 + 8) as u64 > 256 * 1024 * 1024 {
            return Err(Error::Invalid("actual image allocation budget"));
        }
        let memory = ctx
            .instance
            .get_physical_device_memory_properties(ctx.physical);
        let ty = (0..memory.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && memory.memory_types[i as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or(Error::Invalid("image device memory"))?;
        r.memory = d.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(ty),
            None,
        )?;
        d.bind_image_memory(r.image, r.memory, 0)?;
        r.view = d.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(r.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(precision.format())
                .subresource_range(range),
            None,
        )?;
        let bindings = [
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_BUFFER,
            vk::DescriptorType::STORAGE_IMAGE,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(t)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        })
        .collect::<Vec<_>>();
        r.layout = d.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )?;
        r.pipeline_layout = d.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().set_layouts(&[r.layout]),
            None,
        )?;
        let code: &[u8] = match precision {
            Precision::Fp16 => include_bytes!(concat!(env!("OUT_DIR"), "/store16.spv")),
            Precision::Fp32 => include_bytes!(concat!(env!("OUT_DIR"), "/store32.spv")),
        };
        let words = ash::util::read_spv(&mut std::io::Cursor::new(code))?;
        let shader =
            d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
        let made = d.create_compute_pipelines(
            vk::PipelineCache::null(),
            &[vk::ComputePipelineCreateInfo::default()
                .layout(r.pipeline_layout)
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(shader)
                        .name(c"main"),
                )],
            None,
        );
        d.destroy_shader_module(shader, None);
        r.pipeline = match made {
            Ok(p) => p[0],
            Err((partial, e)) => {
                for p in partial {
                    d.destroy_pipeline(p, None);
                }
                return Err(e.into());
            }
        };
        r.pool = d.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(1)
                .pool_sizes(&[
                    vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(2),
                    vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_IMAGE)
                        .descriptor_count(1),
                ]),
            None,
        )?;
        let set = d.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(r.pool)
                .set_layouts(&[r.layout]),
        )?[0];
        let buffers = [dimensions.info(), input.info()];
        let image = vk::DescriptorImageInfo::default()
            .image_view(r.view)
            .image_layout(vk::ImageLayout::GENERAL);
        d.update_descriptor_sets(
            &[
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buffers[..1]),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buffers[1..]),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&[image]),
            ],
            &[],
        );
        r.commands = d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
            None,
        )?;
        let command = d.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(r.commands)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1),
        )?[0];
        d.begin_command_buffer(
            command,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;
        let barrier = vk::ImageMemoryBarrier::default()
            .image(r.image)
            .subresource_range(range)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::GENERAL)
            .dst_access_mask(vk::AccessFlags::SHADER_WRITE);
        d.cmd_pipeline_barrier(
            command,
            vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::HOST_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)],
            &[],
            &[barrier],
        );
        d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, r.pipeline);
        d.cmd_bind_descriptor_sets(
            command,
            vk::PipelineBindPoint::COMPUTE,
            r.pipeline_layout,
            0,
            &[set],
            &[],
        );
        d.cmd_dispatch(command, (n as u32).div_ceil(64), 1, 1);
        let barrier = vk::ImageMemoryBarrier::default()
            .image(r.image)
            .subresource_range(range)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        d.cmd_pipeline_barrier(
            command,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
        d.cmd_copy_image_to_buffer(
            command,
            r.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            output.info().buffer,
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
        d.cmd_pipeline_barrier(
            command,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::HOST,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)],
            &[],
            &[],
        );
        d.end_command_buffer(command)?;
        r.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        if let Err(e) = d.queue_submit(
            d.get_device_queue(ctx.family, 0),
            &[vk::SubmitInfo::default().command_buffers(&[command])],
            r.fence,
        ) {
            finish_wait(Err(e), || d.device_wait_idle())?;
        }
        finish_wait(d.wait_for_fences(&[r.fence], true, u64::MAX), || {
            d.device_wait_idle()
        })?;
    }
    ctx.check()?;
    let words = output.read()?;
    Ok(match precision {
        Precision::Fp32 => words.into_iter().map(f32::from_bits).collect(),
        Precision::Fp16 => words
            .into_iter()
            .flat_map(|w| [half(w as u16), half((w >> 16) as u16)])
            .collect(),
    })
}
fn half(bits: u16) -> f32 {
    let sign = (u32::from(bits) & 0x8000) << 16;
    let exp = (u32::from(bits) >> 10) & 31;
    let fraction = u32::from(bits) & 1023;
    if exp == 0 {
        let value = fraction as f32 / 16777216.0;
        return if sign == 0 { value } else { -value };
    }
    let exponent = if exp == 31 { 255 } else { exp + 112 };
    f32::from_bits(sign | (exponent << 23) | (fraction << 13))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_validation_happens_before_gpu() {
        assert!(validate(&[[0.0; 4]], 1, 1).is_ok());
        assert!(validate(&[[0.0; 4]], 2, 1).is_err());
        assert!(validate(&[[f32::NAN; 4]], 1, 1).is_err());
        assert!(validate(&[[65505.0; 4]], 1, 1).is_err());
    }
    #[test]
    fn half_readback_decoder_matches_literal_bits() {
        for (bits, value) in [
            (0, 0.0),
            (0x3c00, 1.0),
            (0xc000, -2.0),
            (0x7bff, 65504.0),
            (1, 1.0 / 16777216.0),
        ] {
            assert_eq!(half(bits), value);
        }
        assert!(half(0x7c00).is_infinite());
        assert!(half(0x7e00).is_nan());
    }
}
