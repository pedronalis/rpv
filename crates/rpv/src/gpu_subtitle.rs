use super::*;
use rpv::rich_subtitle::{Format, Frame, Image};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
const LIMIT: u64 = 128 * 1024 * 1024;
type Key = (usize, u32, u32, u32, Format);
fn key(i: &Image) -> Key {
    (
        i.bytes.as_ptr() as usize,
        i.width,
        i.height,
        i.stride,
        i.format,
    )
}
struct Texture {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    set: vk::DescriptorSet,
    _bytes: Arc<[u8]>,
    allocation: u64,
    pool: vk::DescriptorPool,
}
impl Drop for Texture {
    fn drop(&mut self) {
        unsafe {
            if self.set != vk::DescriptorSet::null() {
                let _ = self.device.free_descriptor_sets(self.pool, &[self.set]);
            }
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}
struct Upload {
    key: Key,
    offset: u64,
    width: u32,
    height: u32,
}
pub(super) struct Subtitles {
    device: ash::Device,
    textures: HashMap<Key, Texture>,
    uploads: Vec<Upload>,
    staging: Option<super::video::Buffer>,
    pool: vk::DescriptorPool,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    format: vk::Format,
    pub uploaded_bytes: u64,
}
impl Drop for Subtitles {
    fn drop(&mut self) {
        self.textures.clear();
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            if let Some(b) = self.staging.take() {
                self.device.destroy_buffer(b.handle, None);
                self.device.free_memory(b.memory, None);
            }
        }
    }
}
impl Gpu {
    pub fn set_subtitles(&mut self, frame: Frame) {
        if !frame.same_images(&self.subtitle_frame) {
            self.subtitle_frame = frame;
            self.subtitle_dirty = true;
            self.overlay_dirty = true;
        }
    }
    fn create_subtitles(&self) -> Res<Subtitles> {
        unsafe {
            let mut out = Subtitles {
                device: self.device.clone(),
                textures: HashMap::new(),
                uploads: vec![],
                staging: None,
                pool: vk::DescriptorPool::null(),
                descriptor_layout: vk::DescriptorSetLayout::null(),
                layout: vk::PipelineLayout::null(),
                pipeline: vk::Pipeline::null(),
                format: self.sc.format,
                uploaded_bytes: 0,
            };
            let bindings = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
            out.descriptor_layout = self.device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let layouts = [out.descriptor_layout];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(64)];
            out.layout = self.device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                descriptor_count: 4096,
            }];
            out.pool = self.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(4096)
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .pool_sizes(&sizes),
                None,
            )?;
            let mut shaders = Vec::new();
            for bytes in [
                include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-vertex.spv")).as_slice(),
                include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-fragment.spv")).as_slice(),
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
            let formats = [self.sc.format];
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
                        .layout(out.layout)
                        .push(&mut rendering)],
                    None,
                )
                .map_err(|(_, e)| e);
            for shader in shaders {
                self.device.destroy_shader_module(shader, None);
            }
            out.pipeline = pipeline?[0];
            Ok(out)
        }
    }
    fn subtitle_texture(
        &self,
        s: &mut Subtitles,
        i: &Image,
        active: &HashSet<Key>,
    ) -> Res<Texture> {
        unsafe {
            let mut t = Texture {
                device: self.device.clone(),
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                set: vk::DescriptorSet::null(),
                _bytes: i.bytes.clone(),
                allocation: 0,
                pool: s.pool,
            };
            let format = if i.format == Format::R8 {
                vk::Format::R8_UNORM
            } else {
                vk::Format::R8G8B8A8_UNORM
            };
            t.image = self.device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: i.width,
                        height: i.height,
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
            let req = self.device.get_image_memory_requirements(t.image);
            t.allocation = req.size;
            let allocated = s.textures.values().map(|t| t.allocation).sum();
            if needs_eviction(allocated, req.size, s.textures.len()) {
                s.textures.retain(|key, _| active.contains(key));
            }
            if needs_eviction(
                s.textures.values().map(|t| t.allocation).sum(),
                req.size,
                s.textures.len(),
            ) {
                return Err("active subtitle textures exceed GPU budget".into());
            }

            if req.size > LIMIT {
                return Err("subtitle texture allocation exceeds limit".into());
            }
            t.memory = self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(self.memory_type(
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    )?),
                None,
            )?;
            self.device.bind_image_memory(t.image, t.memory, 0)?;
            t.view = self.device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(t.image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(COLOR_RANGE),
                None,
            )?;
            t.set = self.device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(s.pool)
                    .set_layouts(&[s.descriptor_layout]),
            )?[0];
            let infos = [vk::DescriptorImageInfo::default()
                .image_view(t.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            self.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(t.set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&infos)],
                &[],
            );
            Ok(t)
        }
    }
    pub(super) fn prepare_subtitles(&mut self) -> Res<()> {
        if self
            .subtitles
            .as_ref()
            .is_some_and(|s| s.format != self.sc.format)
        {
            self.subtitles.take();
            self.subtitle_dirty = true;
        }
        if let Some(s) = &mut self.subtitles {
            s.uploads.clear();
        }
        if !self.subtitle_dirty {
            return Ok(());
        }
        self.subtitle_dirty = false;
        if self.subtitle_frame.images.is_empty() {
            return Ok(());
        }
        // Validate every upload and the whole batch before allocating or touching GPU memory.
        let mut packed = Vec::new();
        let mut images = Vec::new();
        for i in self.subtitle_frame.images.iter() {
            let bytes = i.pixels()?;
            if packed.len() + bytes.len() + 3 > 64 * 1024 * 1024 || images.len() >= 2048 {
                return Err("subtitle frame exceeds upload budget".into());
            }
            packed.resize(packed.len().next_multiple_of(4), 0);
            images.push((i.clone(), packed.len() as u64));
            packed.extend(bytes);
        }
        if self.subtitles.is_none() {
            self.subtitles = Some(self.create_subtitles()?);
        }
        let mut s = self.subtitles.take().unwrap();
        // Only actual VkMemoryRequirements sizes decide eviction; tiny masks can be heavily padded.
        // All graphics readers have completed. Active textures, including this batch's uploads, stay alive.
        let active: HashSet<Key> = images.iter().map(|(i, _)| key(i)).collect();
        let result = (|| -> Res<()> {
            let mut uploads = Vec::new();
            let mut bytes = Vec::new();
            for (i, _) in images {
                let k = key(&i);
                if s.textures.contains_key(&k) {
                    continue;
                }
                let pixels = i.pixels()?;
                bytes.resize(bytes.len().next_multiple_of(4), 0);
                uploads.push(Upload {
                    key: k,
                    offset: bytes.len() as u64,
                    width: i.width,
                    height: i.height,
                });
                bytes.extend(pixels);
                let texture = self.subtitle_texture(&mut s, &i, &active)?;
                s.textures.insert(k, texture);
            }
            if !bytes.is_empty() {
                if s.staging
                    .as_ref()
                    .is_none_or(|b| b.size < bytes.len() as u64)
                {
                    let new =
                        self.buffer(bytes.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
                    if let Some(old) = s.staging.replace(new) {
                        unsafe {
                            self.device.destroy_buffer(old.handle, None);
                            self.device.free_memory(old.memory, None);
                        }
                    }
                }
                let b = s.staging.as_ref().unwrap();
                unsafe {
                    let mapped =
                        self.device
                            .map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())?;
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
                    self.device.unmap_memory(b.memory);
                }
                s.uploaded_bytes += bytes.len() as u64;
            }
            s.uploads = uploads;
            Ok(())
        })();
        self.subtitles = Some(s);
        result
    }
    pub(super) fn record_subtitle_uploads(&self, cb: vk::CommandBuffer) {
        let Some(s) = &self.subtitles else { return };
        for u in &s.uploads {
            let t = &s.textures[&u.key];
            unsafe {
                barrier(
                    &self.device,
                    cb,
                    t.image,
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
                    .buffer_offset(u.offset)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: u.width,
                        height: u.height,
                        depth: 1,
                    })];
                self.device.cmd_copy_buffer_to_image(
                    cb,
                    s.staging.as_ref().unwrap().handle,
                    t.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &copy,
                );
                barrier(
                    &self.device,
                    cb,
                    t.image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    ),
                    (
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        vk::PipelineStageFlags2::FRAGMENT_SHADER,
                        vk::AccessFlags2::SHADER_SAMPLED_READ,
                    ),
                );
            }
        }
    }
    pub(super) fn draw_subtitles(&self, cb: vk::CommandBuffer) {
        let Some(s) = &self.subtitles else { return };
        unsafe {
            self.device
                .cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, s.pipeline);
            for i in self.subtitle_frame.images.iter() {
                let Some(t) = s.textures.get(&key(i)) else {
                    continue;
                };
                let p = [
                    self.sc.extent.width as f32,
                    self.sc.extent.height as f32,
                    i.x as f32,
                    i.y as f32,
                    i.display[0] as f32,
                    i.display[1] as f32,
                    i.width as f32,
                    i.height as f32,
                    ((i.color >> 24) & 255) as f32 / 255.0,
                    ((i.color >> 16) & 255) as f32 / 255.0,
                    ((i.color >> 8) & 255) as f32 / 255.0,
                    1.0 - (i.color & 255) as f32 / 255.0,
                    f32::from_bits(u32::from(i.format == Format::Rgba)),
                    0.0,
                    0.0,
                    0.0,
                ];
                self.device.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::GRAPHICS,
                    s.layout,
                    0,
                    &[t.set],
                    &[],
                );
                self.device.cmd_push_constants(
                    cb,
                    s.layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    std::slice::from_raw_parts(p.as_ptr().cast::<u8>(), 64),
                );
                self.device.cmd_draw(cb, 6, 1, 0, 0);
            }
        }
    }
    pub fn subtitle_uploaded_bytes(&self) -> u64 {
        self.subtitles.as_ref().map_or(0, |s| s.uploaded_bytes)
    }
}

fn needs_eviction(used: u64, required: u64, entries: usize) -> bool {
    used.saturating_add(required) > LIMIT || entries >= 4096
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eviction_uses_real_vulkan_allocation_instead_of_pixel_payload() {
        assert!(
            needs_eviction(134_184_960, 65_536, 128),
            "a one-byte mask may require a 64 KiB allocation"
        );
        assert!(!needs_eviction(0, 65_536, 128));
        assert!(
            needs_eviction(0, 65_536, 4096),
            "descriptor capacity also needs eviction"
        );
    }
}
