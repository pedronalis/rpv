use super::video::Buffer;
use super::*;
pub(super) struct OsdGpu {
    device: ash::Device,
    buffer: Buffer,
    set: vk::DescriptorSet,
    pool: vk::DescriptorPool,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    count: u32,
}
impl OsdGpu {
    fn new(
        device: &ash::Device,
        buffer: Buffer,
        format: vk::Format,
        quality_enabled: bool,
    ) -> Res<Self> {
        let mut owned = Self {
            device: device.clone(),
            buffer,
            set: vk::DescriptorSet::null(),
            pool: vk::DescriptorPool::null(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            count: 0,
        };
        unsafe {
            let bindings = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)];
            let descriptor_layout = device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            owned.descriptor_layout = descriptor_layout;
            let layouts = [descriptor_layout];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(20)];
            let layout = device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            owned.layout = layout;
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 1,
            }];
            let pool = device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            owned.pool = pool;
            let set = device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )?[0];
            owned.set = set;
            let info = [vk::DescriptorBufferInfo {
                buffer: owned.buffer.handle,
                offset: 0,
                range: owned.buffer.size,
            }];
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&info)],
                &[],
            );
            let shaders = resources::Shaders::new(
                device,
                &[
                    if quality_enabled {
                        include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex-linear.spv"))
                            .as_slice()
                    } else {
                        include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex.spv")).as_slice()
                    },
                    if quality_enabled {
                        include_bytes!(concat!(env!("OUT_DIR"), "/osd-fragment-linear.spv"))
                            .as_slice()
                    } else {
                        include_bytes!(concat!(env!("OUT_DIR"), "/osd-fragment.spv")).as_slice()
                    },
                ],
            )?;
            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(shaders.handles[0])
                    .name(c"vertex"),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(shaders.handles[1])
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
            let formats = [output::overlay_format(quality_enabled, format)];
            let mut rendering =
                vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            let pipeline = device.create_graphics_pipelines(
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
            );
            owned.pipeline = match pipeline {
                Ok(p) => p[0],
                Err((partial, error)) => {
                    for p in partial {
                        if p != vk::Pipeline::null() {
                            device.destroy_pipeline(p, None);
                        }
                    }
                    return Err(error.into());
                }
            };
            Ok(owned)
        }
    }
}
impl Drop for OsdGpu {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            self.device.destroy_buffer(self.buffer.handle, None);
            self.device.free_memory(self.buffer.memory, None);
        }
    }
}
impl Gpu {
    pub(super) fn create_osd(&self) -> Res<OsdGpu> {
        OsdGpu::new(
            &self.device,
            self.buffer(32 * 1024 * 1024, vk::BufferUsageFlags::STORAGE_BUFFER)?,
            self.sc.format,
            self.quality_enabled,
        )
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
                    let params = [
                        e.width as f32,
                        e.height as f32,
                        radius,
                        radius + 1.0,
                        f32::from_bits(u32::from(self.quality_options.target.primaries)),
                    ];
                    self.device.cmd_push_constants(
                        cb,
                        osd.layout,
                        vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                        0,
                        std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 20),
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
        self.osd.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        collections::BTreeSet,
        ffi::{CStr, c_void},
    };
    use vk::Handle;
    #[derive(Default)]
    struct Live {
        next: u64,
        step: u32,
        fail: u32,
        handles: BTreeSet<u64>,
    }
    thread_local! {static LIVE:RefCell<Live>=RefCell::default();}
    fn alloc() -> Result<u64, vk::Result> {
        LIVE.with_borrow_mut(|s| {
            s.step += 1;
            if s.step == s.fail {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            s.next += 1;
            s.handles.insert(s.next);
            Ok(s.next)
        })
    }
    fn free(v: u64) {
        if v != 0 {
            LIVE.with_borrow_mut(|s| assert!(s.handles.remove(&v), "foreign/double free: {v}"));
        }
    }
    macro_rules! create {
        ($name:ident,$info:ty,$handle:ty) => {
            unsafe extern "system" fn $name(
                _: vk::Device,
                _: *const $info,
                _: *const vk::AllocationCallbacks,
                out: *mut $handle,
            ) -> vk::Result {
                match alloc() {
                    Ok(id) => {
                        unsafe {
                            *out = <$handle>::from_raw(id);
                        }
                        vk::Result::SUCCESS
                    }
                    Err(e) => e,
                }
            }
        };
    }
    macro_rules! destroy {
        ($name:ident,$handle:ty) => {
            unsafe extern "system" fn $name(
                _: vk::Device,
                id: $handle,
                _: *const vk::AllocationCallbacks,
            ) {
                free(id.as_raw());
            }
        };
    }
    create!(
        descriptor,
        vk::DescriptorSetLayoutCreateInfo<'_>,
        vk::DescriptorSetLayout
    );
    create!(layout, vk::PipelineLayoutCreateInfo<'_>, vk::PipelineLayout);
    create!(pool, vk::DescriptorPoolCreateInfo<'_>, vk::DescriptorPool);
    create!(shader, vk::ShaderModuleCreateInfo<'_>, vk::ShaderModule);
    destroy!(destroy_descriptor, vk::DescriptorSetLayout);
    destroy!(destroy_layout, vk::PipelineLayout);
    destroy!(destroy_pool, vk::DescriptorPool);
    destroy!(destroy_shader, vk::ShaderModule);
    destroy!(destroy_pipeline, vk::Pipeline);
    destroy!(destroy_buffer, vk::Buffer);
    destroy!(destroy_memory, vk::DeviceMemory);
    unsafe extern "system" fn sets(
        _: vk::Device,
        _: *const vk::DescriptorSetAllocateInfo<'_>,
        out: *mut vk::DescriptorSet,
    ) -> vk::Result {
        match alloc() {
            Ok(v) => {
                free(v);
                unsafe {
                    *out = vk::DescriptorSet::from_raw(500);
                }
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn update(
        _: vk::Device,
        _: u32,
        _: *const vk::WriteDescriptorSet<'_>,
        _: u32,
        _: *const vk::CopyDescriptorSet<'_>,
    ) {
    }
    unsafe extern "system" fn pipelines(
        _: vk::Device,
        _: vk::PipelineCache,
        _: u32,
        _: *const vk::GraphicsPipelineCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::Pipeline,
    ) -> vk::Result {
        match alloc() {
            Ok(v) => {
                unsafe {
                    *out = vk::Pipeline::from_raw(v);
                }
                vk::Result::SUCCESS
            }
            Err(e) => {
                LIVE.with_borrow_mut(|s| {
                    s.handles.insert(800);
                });
                unsafe {
                    *out = vk::Pipeline::from_raw(800);
                }
                e
            }
        }
    }
    fn device() -> ash::Device {
        unsafe {
            ash::Device::load_with(
                |name: &CStr| {
                    match name.to_bytes() {
                        b"vkCreateDescriptorSetLayout" => descriptor as *const (),
                        b"vkCreatePipelineLayout" => layout as *const (),
                        b"vkCreateDescriptorPool" => pool as *const (),
                        b"vkCreateShaderModule" => shader as *const (),
                        b"vkAllocateDescriptorSets" => sets as *const (),
                        b"vkUpdateDescriptorSets" => update as *const (),
                        b"vkCreateGraphicsPipelines" => pipelines as *const (),
                        b"vkDestroyDescriptorSetLayout" => destroy_descriptor as *const (),
                        b"vkDestroyPipelineLayout" => destroy_layout as *const (),
                        b"vkDestroyDescriptorPool" => destroy_pool as *const (),
                        b"vkDestroyShaderModule" => destroy_shader as *const (),
                        b"vkDestroyPipeline" => destroy_pipeline as *const (),
                        b"vkDestroyBuffer" => destroy_buffer as *const (),
                        b"vkFreeMemory" => destroy_memory as *const (),
                        _ => std::ptr::null(),
                    }
                    .cast::<c_void>()
                },
                vk::Device::null(),
            )
        }
    }
    #[test]
    fn recoverable_osd_failure_releases_every_partial_resource_and_preserves_foreign_handles() {
        let device = device();
        for fail in 0..=7 {
            LIVE.with_borrow_mut(|s| {
                *s = Live {
                    next: 10,
                    fail,
                    handles: BTreeSet::from([1, 2, 900]),
                    ..Default::default()
                }
            });
            let result = OsdGpu::new(
                &device,
                Buffer {
                    handle: vk::Buffer::from_raw(1),
                    memory: vk::DeviceMemory::from_raw(2),
                    size: 4096,
                },
                vk::Format::R32G32B32A32_SFLOAT,
                true,
            );
            if fail == 0 {
                assert!(result.is_ok());
                drop(result);
            } else {
                assert!(result.is_err(), "failure injection {fail} did not fire");
            }
            LIVE.with_borrow(|s| {
                assert_eq!(
                    s.handles,
                    BTreeSet::from([900]),
                    "resource leak at creation {fail}"
                )
            });
        }
    }
}
