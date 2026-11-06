use super::*;
use rpv_core::{PixelFormat, VideoFrame};

pub(super) struct Buffer {
    pub(super) handle: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
    pub(super) size: u64,
}
pub(super) struct VideoGpu {
    input: Buffer,
    output: Buffer,
    image: vk::Image,
    memory: vk::DeviceMemory,
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    descriptor_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    pub(super) width: u32,
    pub(super) height: u32,
}
impl Gpu {
    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Res<u32> {
        let props = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.pdev)
        };
        (0..props.memory_type_count)
            .find(|&i| {
                bits & (1 << i) != 0
                    && props.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .ok_or_else(|| "no compatible Vulkan memory".into())
    }
    pub(super) fn buffer(&self, size: u64, usage: vk::BufferUsageFlags) -> Res<Buffer> {
        unsafe {
            let handle = self.device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = self.device.get_buffer_memory_requirements(handle);
            let memory = self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(self.memory_type(
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::HOST_VISIBLE
                            | vk::MemoryPropertyFlags::HOST_COHERENT,
                    )?),
                None,
            )?;
            self.device.bind_buffer_memory(handle, memory, 0)?;
            Ok(Buffer {
                handle,
                memory,
                size,
            })
        }
    }
    fn create_video(&self, width: u32, height: u32) -> Res<VideoGpu> {
        unsafe {
            let size = width as u64 * height as u64 * 4;
            let input = self.buffer(size * 3, vk::BufferUsageFlags::STORAGE_BUFFER)?;
            let output = self.buffer(
                size,
                vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            )?;
            let image = self.device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::B8G8R8A8_UNORM)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = self.device.get_image_memory_requirements(image);
            let memory = self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(self.memory_type(
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    )?),
                None,
            )?;
            self.device.bind_image_memory(image, memory, 0)?;
            let bindings: Vec<_> = (0..2)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let descriptor_layout = self.device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let layouts = [descriptor_layout];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(32)];
            let layout = self.device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let words = ash::util::read_spv(&mut std::io::Cursor::new(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/video.spv"
            ))))?;
            let shader = self
                .device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let result = self.device.create_compute_pipelines(
                vk::PipelineCache::null(),
                &[vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(shader)
                            .name(c"main"),
                    )
                    .layout(layout)],
                None,
            );
            self.device.destroy_shader_module(shader, None);
            let pipeline = result.map_err(|(_, e)| e)?[0];
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 2,
            }];
            let pool = self.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            let set = self.device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )?[0];
            let in_info = [vk::DescriptorBufferInfo {
                buffer: input.handle,
                offset: 0,
                range: input.size,
            }];
            let out_info = [vk::DescriptorBufferInfo {
                buffer: output.handle,
                offset: 0,
                range: output.size,
            }];
            self.device.update_descriptor_sets(
                &[
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&in_info),
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(&out_info),
                ],
                &[],
            );
            Ok(VideoGpu {
                input,
                output,
                image,
                memory,
                pipeline,
                layout,
                descriptor_layout,
                pool,
                set,
                width,
                height,
            })
        }
    }
    pub fn draw_video(&mut self, frame: &VideoFrame, overlay: Option<&[u32]>) -> Res<Vec<Row>> {
        // One upload buffer is reused only after all previous readers have finished.
        unsafe {
            self.device.device_wait_idle()?;
        }
        if self
            .video
            .as_ref()
            .is_none_or(|v| v.width != frame.width || v.height != frame.height)
        {
            self.destroy_video();
            self.video = Some(self.create_video(frame.width, frame.height)?);
        }
        let upload = self.video_pts != Some(frame.pts);
        let (sx, sy, depth) = match frame.format {
            PixelFormat::Yuv420p => (2, 2, 8),
            PixelFormat::Yuv420p10 => (2, 2, 10),
            PixelFormat::Yuv422p => (2, 1, 8),
            PixelFormat::Yuv422p10 => (2, 1, 10),
            PixelFormat::Yuv444p => (1, 1, 8),
            PixelFormat::Yuv444p10 => (1, 1, 10),
            _ => return Err("unsupported packed YUV".into()),
        };
        let v = self.video.as_ref().unwrap();
        let cw = frame.width.div_ceil(sx);
        let ch = frame.height.div_ceil(sy);
        let mut values = Vec::with_capacity((frame.width * frame.height + 2 * cw * ch) as usize);
        if upload {
            for plane in &frame.planes {
                if depth == 8 {
                    values.extend(plane.data.iter().map(|&b| b as u32));
                } else {
                    values.extend(
                        plane
                            .data
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32),
                    );
                }
            }

            if values.len() as u64 * 4 > v.input.size {
                return Err("video upload exceeds buffer".into());
            }
        }
        let params = [
            frame.width,
            frame.height,
            cw,
            ch,
            depth,
            u32::from(frame.color.full_range),
            frame.color.matrix as u32,
            0,
        ];
        if upload {
            unsafe {
                let mapped = self.device.map_memory(
                    v.input.memory,
                    0,
                    v.input.size,
                    vk::MemoryMapFlags::empty(),
                )?;
                std::ptr::copy_nonoverlapping(values.as_ptr(), mapped.cast::<u32>(), values.len());
                self.device.unmap_memory(v.input.memory);
            }
        }
        self.upload_osd(overlay)?;
        let v = self.video.as_ref().unwrap();
        let f = self.frame;
        unsafe {
            self.device
                .wait_for_fences(&[self.fences[f]], true, u64::MAX)?;
        }
        let (index, _) = unsafe {
            self.swapchain_fn.acquire_next_image(
                self.sc.handle,
                u64::MAX,
                self.acquired[f],
                vk::Fence::null(),
            )
        }?;
        let cb = self.cmds[f];
        let e = self.sc.extent;
        let image = self.sc.images[index as usize];
        unsafe {
            self.device.reset_fences(&[self.fences[f]])?;
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
            self.device.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            if upload {
                self.device
                    .cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, v.pipeline);
                self.device.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::COMPUTE,
                    v.layout,
                    0,
                    &[v.set],
                    &[],
                );
                self.device.cmd_push_constants(
                    cb,
                    v.layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 32),
                );
                self.device
                    .cmd_dispatch(cb, frame.width.div_ceil(8), frame.height.div_ceil(8), 1);
            }
            let memory = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER | vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::HOST_READ)];
            self.device
                .cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&memory));
            barrier(
                &self.device,
                cb,
                v.image,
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
            let layers = vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            };
            let copy = [vk::BufferImageCopy::default()
                .image_subresource(layers)
                .image_extent(vk::Extent3D {
                    width: frame.width,
                    height: frame.height,
                    depth: 1,
                })];
            self.device.cmd_copy_buffer_to_image(
                cb,
                v.output.handle,
                v.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copy,
            );
            barrier(
                &self.device,
                cb,
                v.image,
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                (
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
            );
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
            self.device.cmd_clear_color_image(
                cb,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                },
                &[COLOR_RANGE],
            );
            let memory = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)];
            self.device
                .cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&memory));
            let scale =
                (e.width as f64 / frame.width as f64).min(e.height as f64 / frame.height as f64);
            let w = (frame.width as f64 * scale).round() as i32;
            let h = (frame.height as f64 * scale).round() as i32;
            let x = (e.width as i32 - w) / 2;
            let y = (e.height as i32 - h) / 2;
            let blit = [vk::ImageBlit::default()
                .src_subresource(layers)
                .src_offsets([
                    vk::Offset3D::default(),
                    vk::Offset3D {
                        x: frame.width as i32,
                        y: frame.height as i32,
                        z: 1,
                    },
                ])
                .dst_subresource(layers)
                .dst_offsets([
                    vk::Offset3D { x, y, z: 0 },
                    vk::Offset3D {
                        x: x + w,
                        y: y + h,
                        z: 1,
                    },
                ])];
            self.device.cmd_blit_image(
                cb,
                v.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &blit,
                vk::Filter::LINEAR,
            );
            self.draw_osd(cb, index, overlay.is_some())?;
            self.device.end_command_buffer(cb)?;
            let waits = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.acquired[f])
                .stage_mask(vk::PipelineStageFlags2::TRANSFER)];
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sc.render_done[index as usize])
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&cbs)],
                self.fences[f],
            )?;
        }
        self.video_pts = Some(frame.pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
    pub fn dump_video(&self, path: &std::path::Path) -> Res<()> {
        let v = self.video.as_ref().ok_or("no video frame")?;
        unsafe {
            self.device.device_wait_idle()?;
            let mapped = self.device.map_memory(
                v.output.memory,
                0,
                v.output.size,
                vk::MemoryMapFlags::empty(),
            )?;
            let result = std::fs::write(
                path,
                std::slice::from_raw_parts(mapped.cast::<u8>(), v.output.size as usize),
            );
            self.device.unmap_memory(v.output.memory);
            result?;
        }
        Ok(())
    }
    pub(super) fn destroy_video(&mut self) {
        self.video_pts = None;
        if let Some(v) = self.video.take() {
            unsafe {
                self.device.destroy_pipeline(v.pipeline, None);
                self.device.destroy_pipeline_layout(v.layout, None);
                self.device.destroy_descriptor_pool(v.pool, None);
                self.device
                    .destroy_descriptor_set_layout(v.descriptor_layout, None);
                self.device.destroy_image(v.image, None);
                self.device.free_memory(v.memory, None);
                for b in [v.input, v.output] {
                    self.device.destroy_buffer(b.handle, None);
                    self.device.free_memory(b.memory, None);
                }
            }
        }
    }
}
