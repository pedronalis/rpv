use super::video::Buffer;
use super::*;
pub(super) struct OsdGpu {
    buffer: Buffer,
    set: vk::DescriptorSet,
    pool: vk::DescriptorPool,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    count: u32,
}
impl Gpu {
    pub(super) fn create_osd(&self) -> Res<OsdGpu> {
        unsafe {
            let buffer = self.buffer(32 * 1024 * 1024, vk::BufferUsageFlags::STORAGE_BUFFER)?;
            let bindings = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)];
            let descriptor_layout = self.device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let layouts = [descriptor_layout];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(16)];
            let layout = self.device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 1,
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
            let info = [vk::DescriptorBufferInfo {
                buffer: buffer.handle,
                offset: 0,
                range: buffer.size,
            }];
            self.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&info)],
                &[],
            );
            let mut shaders = Vec::new();
            for bytes in [
                if self.quality_enabled {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex-linear.spv")).as_slice()
                } else {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex.spv")).as_slice()
                },
                if self.quality_enabled {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-fragment-linear.spv")).as_slice()
                } else {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-fragment.spv")).as_slice()
                },
            ] {
                let words = ash::util::read_spv(&mut std::io::Cursor::new(bytes))?;
                shaders.push(self.device.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&words),
                    None,
                )?);
            }
            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(shaders[0])
                    .name(c"vertex"),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(shaders[1])
                    .name(c"fragment"),
            ];
            let vertex = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .line_width(1.0);
            let ms = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let attachments = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
            let dynamic = vk::PipelineDynamicStateCreateInfo::default()
                .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
            let formats = [if self.quality_enabled {
                vk::Format::R32G32B32A32_SFLOAT
            } else {
                self.sc.format
            }];
            let mut rendering =
                vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            let pipeline = self
                .device
                .create_graphics_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::GraphicsPipelineCreateInfo::default()
                        .stages(&stages)
                        .vertex_input_state(&vertex)
                        .input_assembly_state(&assembly)
                        .viewport_state(&viewport)
                        .rasterization_state(&raster)
                        .multisample_state(&ms)
                        .color_blend_state(&blend)
                        .dynamic_state(&dynamic)
                        .layout(layout)
                        .push(&mut rendering)],
                    None,
                )
                .map_err(|(_, e)| e);
            for shader in shaders {
                self.device.destroy_shader_module(shader, None);
            }
            Ok(OsdGpu {
                buffer,
                set,
                pool,
                descriptor_layout,
                layout,
                pipeline: pipeline?[0],
                count: 0,
            })
        }
    }
    pub(super) fn upload_osd(&mut self, words: Option<&[u32]>) -> Res<()> {
        let Some(words) = words else {
            return Ok(());
        };
        if self.osd.is_none() {
            self.osd = Some(self.create_osd()?);
            self.overlay_dirty = true;
        }
        if !self.overlay_dirty {
            return Ok(());
        }
        let osd = self.osd.as_mut().unwrap();
        if words.len() < 2 || words.len() as u64 * 4 > osd.buffer.size || words[1] > 16384 {
            return Err("invalid OSD atlas size".into());
        }
        unsafe {
            let mapped = self.device.map_memory(
                osd.buffer.memory,
                0,
                osd.buffer.size,
                vk::MemoryMapFlags::empty(),
            )?;
            std::ptr::copy_nonoverlapping(words.as_ptr(), mapped.cast::<u32>(), words.len());
            self.device.unmap_memory(osd.buffer.memory);
        }
        osd.count = words[1];
        self.overlay_dirty = false;
        Ok(())
    }
    pub(super) fn draw_osd(
        &self,
        cb: vk::CommandBuffer,
        image: vk::Image,
        view: vk::ImageView,
        visible: bool,
    ) -> Res<()> {
        let e = self.sc.extent;
        unsafe {
            if visible || !self.subtitle_frame.images.is_empty() {
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        if self.quality_enabled {
                            vk::ImageLayout::GENERAL
                        } else {
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL
                        },
                        vk::PipelineStageFlags2::ALL_COMMANDS,
                        vk::AccessFlags2::MEMORY_WRITE,
                    ),
                    (
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        vk::AccessFlags2::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    ),
                );
                let att = [vk::RenderingAttachmentInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)];
                self.device.cmd_begin_rendering(
                    cb,
                    &vk::RenderingInfo::default()
                        .render_area(vk::Rect2D {
                            offset: Default::default(),
                            extent: e,
                        })
                        .layer_count(1)
                        .color_attachments(&att),
                );
                self.device.cmd_set_viewport(
                    cb,
                    0,
                    &[vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: e.width as f32,
                        height: e.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }],
                );
                self.device.cmd_set_scissor(
                    cb,
                    0,
                    &[vk::Rect2D {
                        offset: Default::default(),
                        extent: e,
                    }],
                );
                self.draw_subtitles(cb);
                if let Some(osd) = self.osd.as_ref().filter(|_| visible) {
                    self.device.cmd_bind_pipeline(
                        cb,
                        vk::PipelineBindPoint::GRAPHICS,
                        osd.pipeline,
                    );
                    self.device.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::GRAPHICS,
                        osd.layout,
                        0,
                        &[osd.set],
                        &[],
                    );
                    let video_height =
                        if let Some(q) = self.quality.as_ref().filter(|_| self.quality_enabled) {
                            q.pipeline.settings().output[1] as f32
                        } else {
                            self.video.as_ref().map_or(e.height as f32, |v| {
                                v.height as f32
                                    * (e.width as f32 / v.width as f32)
                                        .min(e.height as f32 / v.height as f32)
                            })
                        };
                    let radius = (video_height / 24.0 * 0.07).clamp(1.0, 12.0);
                    let params = [e.width as f32, e.height as f32, radius, radius + 1.0];
                    self.device.cmd_push_constants(
                        cb,
                        osd.layout,
                        vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                        0,
                        std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 16),
                    );
                    self.device.cmd_draw(cb, 6, osd.count, 0, 0);
                }
                self.device.cmd_end_rendering(cb);
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    ),
                    (
                        if self.quality_enabled {
                            vk::ImageLayout::GENERAL
                        } else {
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                        },
                        vk::PipelineStageFlags2::ALL_COMMANDS,
                        vk::AccessFlags2::MEMORY_READ,
                    ),
                );
            } else {
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        if self.quality_enabled {
                            vk::ImageLayout::GENERAL
                        } else {
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL
                        },
                        vk::PipelineStageFlags2::ALL_COMMANDS,
                        vk::AccessFlags2::MEMORY_WRITE,
                    ),
                    (
                        if self.quality_enabled {
                            vk::ImageLayout::GENERAL
                        } else {
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                        },
                        vk::PipelineStageFlags2::ALL_COMMANDS,
                        vk::AccessFlags2::MEMORY_READ,
                    ),
                );
            }
        }
        Ok(())
    }
    pub(super) fn destroy_osd(&mut self) {
        if let Some(o) = self.osd.take() {
            unsafe {
                self.device.destroy_pipeline(o.pipeline, None);
                self.device.destroy_pipeline_layout(o.layout, None);
                self.device.destroy_descriptor_pool(o.pool, None);
                self.device
                    .destroy_descriptor_set_layout(o.descriptor_layout, None);
                self.device.destroy_buffer(o.buffer.handle, None);
                self.device.free_memory(o.buffer.memory, None);
            }
        }
    }
}
