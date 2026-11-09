//! Real multi-planar sampled images for the guarded oracle, not a decoder emulator.
use crate::{
    Context, Error, Result,
    engine::{Buffer, finish_wait},
    graph::{Packing, Source},
    production::SourceViews,
};
use ash::vk;
use std::sync::Arc;
pub(crate) struct Native {
    ctx: Arc<Context>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    views: [vk::ImageView; 2],
    staging: Option<Buffer>,
    source: Source,
}
impl Native {
    pub(crate) fn new(
        ctx: Arc<Context>,
        source: Source,
        bytes: &[u8],
        remaining: &mut u64,
    ) -> Result<Self> {
        validate_payload(source, bytes.len())?;
        ctx.check()?;
        if !matches!(source.packing, Packing::Nv12 | Packing::P010)
            || source.extent.iter().any(|n| n % 2 != 0)
        {
            return Err(Error::Invalid(
                "native oracle requires even coded NV12/P010 extent",
            ));
        }
        let mut out = Self {
            ctx,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            views: [vk::ImageView::null(); 2],
            staging: None,
            source,
        };
        let d = out.ctx.dev();
        let wide = source.packing == Packing::P010;
        let format = if wide {
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        } else {
            vk::Format::G8_B8R8_2PLANE_420_UNORM
        };
        unsafe {
            out.image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .flags(
                        vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE,
                    )
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: source.extent[0],
                        height: source.extent[1],
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = d.get_image_memory_requirements(out.image);
            if req.size > *remaining {
                return Err(Error::Invalid("native oracle image memory budget"));
            }
            let memory = out
                .ctx
                .instance
                .get_physical_device_memory_properties(out.ctx.physical);
            let ty = (0..memory.memory_type_count)
                .find(|&i| {
                    req.memory_type_bits & (1 << i) != 0
                        && memory.memory_types[i as usize]
                            .property_flags
                            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .ok_or(Error::Invalid("native oracle device memory"))?;
            out.memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )?;
            *remaining -= req.size;
            d.bind_image_memory(out.image, out.memory, 0)?;
            for (i, aspect) in [vk::ImageAspectFlags::PLANE_0, vk::ImageAspectFlags::PLANE_1]
                .into_iter()
                .enumerate()
            {
                let f = if wide {
                    if i == 0 {
                        vk::Format::R16_UNORM
                    } else {
                        vk::Format::R16G16_UNORM
                    }
                } else if i == 0 {
                    vk::Format::R8_UNORM
                } else {
                    vk::Format::R8G8_UNORM
                };
                out.views[i] = d.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(out.image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(f)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(aspect)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )?;
            }
        }
        let words = bytes.len().div_ceil(4);
        let staging = Buffer::new_bounded(out.ctx.clone(), words, *remaining)?;
        let req = unsafe { d.get_buffer_memory_requirements(staging.info().buffer) };
        *remaining -= req.size;
        let mut padded = bytes.to_vec();
        padded.resize(words * 4, 0);
        staging.write(
            &padded
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u32::from_le_bytes(*p))
                .collect::<Vec<_>>(),
        )?;
        out.staging = Some(staging);
        Ok(out)
    }
    /// # Safety
    /// The upload submission and all commands reading staging have completed.
    pub(crate) unsafe fn release_staging(&mut self) -> u64 {
        let Some(staging) = self.staging.take() else {
            return 0;
        };
        let bytes = unsafe {
            self.ctx
                .dev()
                .get_buffer_memory_requirements(staging.info().buffer)
                .size
        };
        drop(staging);
        bytes
    }
    pub(crate) fn views(&self) -> SourceViews {
        SourceViews {
            views: [self.views[0], self.views[1], self.views[1]],
            layout: vk::ImageLayout::GENERAL,
        }
    }
    pub(crate) unsafe fn record(&self, cb: vk::CommandBuffer) {
        unsafe {
            let d = self.ctx.dev();
            let range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let barrier = |old, new, src_stage, src_access, dst_stage, dst_access| {
                vk::ImageMemoryBarrier2::default()
                    .image(self.image)
                    .subresource_range(range)
                    .old_layout(old)
                    .new_layout(new)
                    .src_stage_mask(src_stage)
                    .src_access_mask(src_access)
                    .dst_stage_mask(dst_stage)
                    .dst_access_mask(dst_access)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            };
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default()
                    .memory_barriers(&[vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::HOST)
                        .src_access_mask(vk::AccessFlags2::HOST_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)])
                    .image_memory_barriers(&[barrier(
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    )]),
            );
            let [w, h] = self.source.extent;
            let component = if self.source.depth > 8 { 2 } else { 1 };
            let copies = [
                (vk::ImageAspectFlags::PLANE_0, 0, [w, h]),
                (
                    vk::ImageAspectFlags::PLANE_1,
                    u64::from(w) * u64::from(h) * component,
                    [w / 2, h / 2],
                ),
            ]
            .map(|(aspect, offset, extent)| {
                vk::BufferImageCopy::default()
                    .buffer_offset(offset)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(aspect)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: extent[0],
                        height: extent[1],
                        depth: 1,
                    })
            });
            d.cmd_copy_buffer_to_image(
                cb,
                self.staging.as_ref().unwrap().info().buffer,
                self.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copies,
            );
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&[barrier(
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                    vk::AccessFlags2::SHADER_SAMPLED_READ,
                )]),
            );
        }
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            let d = self.ctx.dev();
            let _ = finish_wait(d.device_wait_idle(), || d.device_wait_idle());
            for view in self.views {
                d.destroy_image_view(view, None);
            }
            d.destroy_image(self.image, None);
            d.free_memory(self.memory, None);
        }
    }
}

pub(crate) fn validate_payload(source: Source, len: usize) -> Result<()> {
    let [w, h] = source.extent;
    let component = match (source.packing, source.depth) {
        (Packing::Nv12, 8) => 1u64,
        (Packing::P010, 10) => 2,
        _ => return Err(Error::Invalid("native payload packing/depth")),
    };
    if w == 0
        || h == 0
        || w > 8192
        || h > 8192
        || w % 2 != 0
        || h % 2 != 0
        || source.subsampling != [1, 1]
    {
        return Err(Error::Invalid("native payload extent"));
    }
    let expected = u64::from(w)
        .checked_mul(u64::from(h))
        .and_then(|n| n.checked_mul(component * 3))
        .map(|n| n / 2)
        .ok_or(Error::Invalid("native payload overflow"))?;
    if len as u64 != expected {
        return Err(Error::Invalid("native payload length"));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_multiplanar_bytes_fail_before_resource_creation() {
        for (packing, depth, expected) in [(Packing::Nv12, 8, 24), (Packing::P010, 10, 48)] {
            let source = Source {
                extent: [4, 4],
                crop: [0, 0],
                visible: [4, 4],
                subsampling: [1, 1],
                packing,
                depth,
            };
            validate_payload(source, expected).unwrap();
            for len in [0, 4, expected - 1, expected + 1] {
                assert!(
                    validate_payload(source, len).is_err(),
                    "accepted {packing:?} {len}bytes"
                );
            }
        }
    }
}
