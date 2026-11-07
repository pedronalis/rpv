use super::*;
use rpv::planar::Upload;
use rpv::playback::Frame;

pub(super) struct Buffer {
    pub(super) handle: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
    pub(super) size: u64,
}
pub(super) struct VideoGpu {
    upload: Option<PlanarGpu>,
    retained: Option<rpv_vkvideo::GpuFrame>,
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
struct PlanarGpu {
    images: [vk::Image; 3],
    memories: [vk::DeviceMemory; 3],
    views: [vk::ImageView; 3],
    staging: Buffer,
    widths: [u32; 3],
    heights: [u32; 3],
    depth: u32,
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
            let bindings: Vec<_> = (0..4)
                .map(|i| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i)
                        .descriptor_type(if i == 3 {
                            vk::DescriptorType::STORAGE_BUFFER
                        } else {
                            vk::DescriptorType::SAMPLED_IMAGE
                        })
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
                .size(48)];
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
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: 1,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 3,
                },
            ];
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
            let out_info = [vk::DescriptorBufferInfo {
                buffer: output.handle,
                offset: 0,
                range: output.size,
            }];
            self.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&out_info)],
                &[],
            );
            Ok(VideoGpu {
                upload: None,
                retained: None,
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
    fn create_planes(&self, u: &Upload) -> Res<PlanarGpu> {
        let mut p = PlanarGpu {
            images: [vk::Image::null(); 3],
            memories: [vk::DeviceMemory::null(); 3],
            views: [vk::ImageView::null(); 3],
            staging: self.buffer(u.bytes.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC)?,
            widths: u.widths,
            heights: u.heights,
            depth: u.depth,
        };
        let result = (|| {
            unsafe {
                for i in 0..3 {
                    let format = if u.depth == 8 {
                        vk::Format::R8_UNORM
                    } else {
                        vk::Format::R16_UNORM
                    };
                    p.images[i] = self.device.create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(format)
                            .extent(vk::Extent3D {
                                width: u.widths[i],
                                height: u.heights[i],
                                depth: 1,
                            })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                            .sharing_mode(vk::SharingMode::EXCLUSIVE),
                        None,
                    )?;
                    let req = self.device.get_image_memory_requirements(p.images[i]);
                    p.memories[i] = self.device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(self.memory_type(
                                req.memory_type_bits,
                                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                            )?),
                        None,
                    )?;
                    self.device
                        .bind_image_memory(p.images[i], p.memories[i], 0)?;
                    p.views[i] = self.device.create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(p.images[i])
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(COLOR_RANGE),
                        None,
                    )?;
                }
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        })();
        if let Err(e) = result {
            self.destroy_planes(p);
            return Err(e);
        }
        Ok(p)
    }
    fn destroy_planes(&self, p: PlanarGpu) {
        unsafe {
            for i in 0..3 {
                self.device.destroy_image_view(p.views[i], None);
                self.device.destroy_image(p.images[i], None);
                self.device.free_memory(p.memories[i], None);
            }
            self.device.destroy_buffer(p.staging.handle, None);
            self.device.free_memory(p.staging.memory, None);
        }
    }
    pub fn draw_video(&mut self, frame: &Frame, overlay: Option<&[u32]>) -> Res<Vec<Row>> {
        let mut stage_start = std::time::Instant::now();
        // Retained leases, descriptors and uploads can change only after all graphics readers finish.
        unsafe {
            self.device.wait_for_fences(&self.fences, true, u64::MAX)?;
        }
        trace_latency("graphics_fences", stage_start, self.present_id + 1);
        stage_start = std::time::Instant::now();
        let (width, height, pts) = (frame.width(), frame.height(), frame.pts());
        if self
            .video
            .as_ref()
            .is_none_or(|v| v.width != width || v.height != height)
        {
            self.destroy_video();
            self.video = Some(self.create_video(width, height)?);
        }
        let upload = self.video_pts != Some(pts);
        let cpu = if upload {
            match frame {
                Frame::Cpu(f) => Some(Upload::new(f)?),
                _ => None,
            }
        } else {
            None
        };
        if let Some(u) = &cpu {
            if self
                .video
                .as_ref()
                .unwrap()
                .upload
                .as_ref()
                .is_none_or(|p| {
                    p.widths != u.widths || p.heights != u.heights || p.depth != u.depth
                })
            {
                if let Some(old) = self.video.as_mut().unwrap().upload.take() {
                    self.destroy_planes(old);
                }
                let p = self.create_planes(u)?;
                self.video.as_mut().unwrap().upload = Some(p);
            }
            let p = self.video.as_ref().unwrap().upload.as_ref().unwrap();
            unsafe {
                let mapped = self.device.map_memory(
                    p.staging.memory,
                    0,
                    p.staging.size,
                    vk::MemoryMapFlags::empty(),
                )?;
                std::ptr::copy_nonoverlapping(u.bytes.as_ptr(), mapped.cast::<u8>(), u.bytes.len());
                self.device.unmap_memory(p.staging.memory);
            }
            self.uploaded_bytes += u.payload;
        }
        let (color, cw, ch, depth, packed, crop, top) = match frame {
            Frame::Cpu(f) => {
                let p = self
                    .video
                    .as_ref()
                    .unwrap()
                    .upload
                    .as_ref()
                    .ok_or("missing software planes")?;
                (f.color, p.widths[1], p.heights[1], p.depth, 0, [0, 0], 0)
            }
            Frame::Gpu(f) => (
                f.color,
                width.div_ceil(2),
                height.div_ceil(2),
                if f.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
                    8
                } else {
                    10
                },
                1,
                f.crop,
                1,
            ),
        };
        let params = [
            width,
            height,
            cw,
            ch,
            depth,
            u32::from(color.full_range),
            color.matrix as u32,
            packed,
            crop[0],
            crop[1],
            top,
            0,
        ];
        if upload {
            let v = self.video.as_mut().unwrap();
            v.retained = match frame {
                Frame::Gpu(f) => Some(f.clone()),
                _ => None,
            };
            let (views, layout) = match frame {
                Frame::Gpu(f) => ([f.luma, f.chroma, f.chroma], vk::ImageLayout::GENERAL),
                Frame::Cpu(_) => (
                    v.upload.as_ref().unwrap().views,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ),
            };
            let infos = views.map(|view| {
                [vk::DescriptorImageInfo::default()
                    .image_view(view)
                    .image_layout(layout)]
            });
            let writes: Vec<_> = (0..3)
                .map(|i| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(v.set)
                        .dst_binding(i as u32)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&infos[i])
                })
                .collect();
            unsafe {
                self.device.update_descriptor_sets(&writes, &[]);
            }
        }
        self.upload_osd(overlay)?;
        let v = self.video.as_ref().unwrap();
        let f = self.frame;
        unsafe {
            self.device
                .wait_for_fences(&[self.fences[f]], true, u64::MAX)?;
        }
        trace_latency("prepare", stage_start, self.present_id + 1);
        stage_start = std::time::Instant::now();
        let (index, _) = unsafe {
            self.swapchain_fn.acquire_next_image(
                self.sc.handle,
                u64::MAX,
                self.acquired[f],
                vk::Fence::null(),
            )
        }?;
        trace_latency("acquire", stage_start, self.present_id + 1);
        stage_start = std::time::Instant::now();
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
            if let Some(u) = &cpu {
                let p = v.upload.as_ref().unwrap();
                for i in 0..3 {
                    barrier(
                        &self.device,
                        cb,
                        p.images[i],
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
                    let copy = [vk::BufferImageCopy::default()
                        .buffer_offset(u.offsets[i])
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: u.widths[i],
                            height: u.heights[i],
                            depth: 1,
                        })];
                    self.device.cmd_copy_buffer_to_image(
                        cb,
                        p.staging.handle,
                        p.images[i],
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &copy,
                    );
                    barrier(
                        &self.device,
                        cb,
                        p.images[i],
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                        (
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_SAMPLED_READ,
                        ),
                    );
                }
            }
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
                    std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 48),
                );
                self.device
                    .cmd_dispatch(cb, width.div_ceil(8), height.div_ceil(8), 1);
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
                    width,
                    height,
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
            let scale = (e.width as f64 / width as f64).min(e.height as f64 / height as f64);
            let w = (width as f64 * scale).round() as i32;
            let h = (height as f64 * scale).round() as i32;
            let x = (e.width as i32 - w) / 2;
            let y = (e.height as i32 - h) / 2;
            let blit = [vk::ImageBlit::default()
                .src_subresource(layers)
                .src_offsets([
                    vk::Offset3D::default(),
                    vk::Offset3D {
                        x: width as i32,
                        y: height as i32,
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
            let mut waits = vec![
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.acquired[f])
                    .stage_mask(vk::PipelineStageFlags2::TRANSFER),
            ];
            if upload && let Frame::Gpu(frame) = frame {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(frame.ready.0)
                        .value(frame.ready.1)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sc.render_done[index as usize])
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            trace_latency("record", stage_start, self.present_id + 1);
            stage_start = std::time::Instant::now();
            let _lock = self
                .decode_context
                .as_ref()
                .map(|c| c.submit_lock.lock().unwrap_or_else(|e| e.into_inner()));
            trace_latency("submit_lock", stage_start, self.present_id + 1);
            stage_start = std::time::Instant::now();
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&cbs)],
                self.fences[f],
            )?;
        }
        trace_latency("submit", stage_start, self.present_id + 1);
        self.video_pts = Some(pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
    pub fn dump_video(&self, path: &std::path::Path) -> Res<()> {
        let v = self.video.as_ref().ok_or("no video frame")?;
        unsafe {
            self.device.wait_for_fences(&self.fences, true, u64::MAX)?;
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
                if let Some(p) = v.upload {
                    self.destroy_planes(p);
                }
                self.device.destroy_buffer(v.output.handle, None);
                self.device.free_memory(v.output.memory, None);
            }
        }
    }
}
