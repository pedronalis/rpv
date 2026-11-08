use super::*;
use rpv::rich_subtitle::{Format, Frame, Image};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
const LIMIT: u64 = 128 * 1024 * 1024;
use rpv_assrender::{MAX_FRAME_MASK_BYTES, MAX_IMAGES};
type Key = (usize, u32, u32, u32, Format);
struct Packed {
    images: Vec<(Image, Vec<u8>)>,
    dropped: u64,
}
fn pack_subtitles(frame: &Frame, resident: impl Fn(&Key) -> bool) -> Packed {
    let mut packed = Packed {
        images: vec![],
        dropped: 0,
    };
    let mut used: usize = 0;
    for i in frame.images.iter() {
        let Ok(size) = i.packed_len() else {
            packed.dropped += 1;
            continue;
        };
        let end = used.next_multiple_of(4).saturating_add(size);
        if end > MAX_FRAME_MASK_BYTES || packed.images.len() >= MAX_IMAGES {
            packed.dropped += 1;
            continue;
        }
        let bytes = if resident(&key(i)) {
            Vec::new()
        } else {
            let Ok(bytes) = i.pixels() else {
                packed.dropped += 1;
                continue;
            };
            bytes
        };
        used = end;
        packed.images.push((i.clone(), bytes));
    }
    packed
}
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
    frame: Frame,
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
                frame: Frame::default(),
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
                descriptor_count: MAX_IMAGES as u32,
            }];
            out.pool = self.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(MAX_IMAGES as u32)
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .pool_sizes(&sizes),
                None,
            )?;
            let shaders = super::resources::Shaders::new(
                &self.device,
                &[
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-vertex.spv")).as_slice(),
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-fragment.spv")).as_slice(),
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
                .map_err(|(partial, error)| {
                    for pipeline in partial {
                        self.device.destroy_pipeline(pipeline, None);
                    }
                    error
                });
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
    pub(super) fn prepare_subtitles(&mut self) {
        let dropped = match self.try_prepare_subtitles() {
            Ok(dropped) => dropped,
            Err(_) => {
                // An upload may have created textures that are still UNDEFINED.
                // Discard the batch before recording any commands or drawing it.
                self.subtitles.take();
                self.subtitle_dirty = false;
                self.overlay_dirty = true;
                self.subtitle_frame.images.len() as u64
            }
        };
        if dropped > 0 {
            self.subtitle_degraded_frames = self.subtitle_degraded_frames.saturating_add(1);
            self.subtitle_dropped_images = self.subtitle_dropped_images.saturating_add(dropped);
        }
    }
    fn try_prepare_subtitles(&mut self) -> Res<u64> {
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
            return Ok(0);
        }
        self.subtitle_dirty = false;
        if self.subtitle_frame.images.is_empty() {
            if let Some(s) = &mut self.subtitles {
                s.frame = Frame::default();
            }
            return Ok(0);
        }
        // Validate every upload and the whole batch before allocating or touching GPU memory.
        let packed = pack_subtitles(&self.subtitle_frame, |k| {
            self.subtitles
                .as_ref()
                .is_some_and(|s| s.textures.contains_key(k))
        });
        let images = packed.images;
        let mut dropped = packed.dropped;
        if self.subtitles.is_none() {
            self.subtitles = Some(self.create_subtitles()?);
        }
        let mut s = self.subtitles.take().unwrap();
        // Only actual VkMemoryRequirements sizes decide eviction; tiny masks can be heavily padded.
        // All graphics readers have completed. Active textures, including this batch's uploads, stay alive.
        let active: HashSet<Key> = images.iter().map(|(i, _)| key(i)).collect();
        let result = (|| -> Res<u64> {
            let mut uploads = Vec::new();
            let mut bytes = Vec::new();
            let mut accepted = Vec::new();
            for (i, pixels) in images {
                let k = key(&i);
                if s.textures.contains_key(&k) {
                    accepted.push(i);
                    continue;
                }
                let Ok(texture) = self.subtitle_texture(&mut s, &i, &active) else {
                    dropped += 1;
                    continue;
                };
                bytes.resize(bytes.len().next_multiple_of(4), 0);
                uploads.push(Upload {
                    key: k,
                    offset: bytes.len() as u64,
                    width: i.width,
                    height: i.height,
                });
                bytes.extend(pixels);
                s.textures.insert(k, texture);
                accepted.push(i);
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
            s.frame = Frame {
                images: Arc::new(accepted),
            };
            Ok(dropped)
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
            for i in s.frame.images.iter() {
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
    pub fn subtitle_degradation(&self) -> (u64, u64) {
        (self.subtitle_degraded_frames, self.subtitle_dropped_images)
    }
}

fn needs_eviction(used: u64, required: u64, entries: usize) -> bool {
    used.saturating_add(required) > LIMIT || entries >= MAX_IMAGES
}
#[cfg(test)]
mod tests {
    use super::*;
    fn masks(count: usize) -> Frame {
        let image = Image {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            stride: 1,
            display: [1, 1],
            bytes: Arc::from([255]),
            color: 0xffffff00,
            format: Format::R8,
        };
        Frame {
            images: Arc::new(vec![image; count]),
        }
    }

    #[test]
    fn valid_raster_batches_above_2048_masks_are_accepted() {
        let packed = pack_subtitles(&masks(3000), |_| false);
        assert_eq!(packed.images.len(), 3000);
        assert_eq!(packed.dropped, 0);
    }

    #[test]
    fn resident_masks_are_not_copied_when_only_position_or_color_changes() {
        let mut frame = masks(1);
        Arc::make_mut(&mut frame.images)[0].bytes = Arc::from(vec![255; 1024 * 1024]);
        let image = &mut Arc::make_mut(&mut frame.images)[0];
        image.width = 1024;
        image.height = 1024;
        image.stride = 1024;
        image.x = 20;
        image.color = 0xff000000;
        let packed = pack_subtitles(&frame, |_| true);
        assert_eq!(packed.dropped, 0);
        assert_eq!(packed.images.len(), 1);
        assert_eq!(
            packed.images[0].1.len(),
            0,
            "cache hit copied an already uploaded mask"
        );
        assert_eq!(
            pack_subtitles(&frame, |_| false).images[0].1.len(),
            1_048_576
        );
    }

    #[test]
    fn excess_or_invalid_masks_are_counted_without_failing_video() {
        let packed = pack_subtitles(&masks(9000), |_| false);
        assert_eq!(packed.images.len(), 8192);
        assert_eq!(packed.dropped, 808);
        let mut invalid = masks(1).images[0].clone();
        invalid.stride = 0;
        let mut images = masks(1).images.as_ref().clone();
        images.insert(0, invalid);
        let packed = pack_subtitles(
            &Frame {
                images: Arc::new(images),
            },
            |_| false,
        );
        assert_eq!(packed.images.len(), 1);
        assert_eq!(packed.dropped, 1);
    }

    #[test]
    fn eviction_uses_real_vulkan_allocation_instead_of_pixel_payload() {
        assert!(
            needs_eviction(134_184_960, 65_536, 128),
            "a one-byte mask may require a 64 KiB allocation"
        );
        assert!(!needs_eviction(0, 65_536, 128));
        assert!(
            needs_eviction(0, 65_536, 8192),
            "descriptor capacity also needs eviction"
        );
    }

    #[test]
    #[ignore = "CPU-only real karaoke probe; set RPV_PACK_ASS and RPV_PACK_MKV, use release --ignored --nocapture"]
    fn measure_karaoke_pack_copying() {
        use rpv_core::Demuxer;
        use std::time::Instant;
        let path = std::env::var("RPV_PACK_ASS").expect("extracted real ASS path");
        let media = std::env::var("RPV_PACK_MKV").expect("MKV for original attached fonts");
        let script = rpv_ass::parse_script(&std::fs::read_to_string(path).unwrap());
        let demux = rpv_mkv::MkvDemuxer::open(std::path::Path::new(&media)).unwrap();
        let fonts = rpv_assrender::FontSelector::new(demux.attachments(), &script.fonts);
        let mut renderer = rpv_assrender::Renderer::new(&script, fonts);
        renderer.set_frame_size(1920, 1440, 1920, 1440);
        let mut resident = HashSet::new();
        let mut eager_ns = Vec::new();
        let mut cached_ns = Vec::new();
        let mut eager_bytes = 0u64;
        let mut cached_bytes = 0u64;
        let mut resident_hits = 0u64;
        for time in (1_290_000..1_320_000).step_by(6) {
            let raster = renderer.render(time);
            if !raster.changed {
                continue;
            }
            let frame = Frame {
                images: Arc::new(
                    raster
                        .images
                        .iter()
                        .map(|i| Image {
                            x: i.x,
                            y: i.y,
                            width: i.w,
                            height: i.h,
                            stride: i.stride,
                            display: [i.w, i.h],
                            bytes: i.mask.clone(),
                            color: i.color,
                            format: Format::R8,
                        })
                        .collect(),
                ),
            };
            let mut measure = |cached: bool| {
                let start = Instant::now();
                let packed = pack_subtitles(&frame, |k| cached && resident.contains(k));
                let elapsed = start.elapsed().as_nanos() as u64;
                let copied = packed
                    .images
                    .iter()
                    .map(|(_, b)| b.len() as u64)
                    .sum::<u64>();
                assert_eq!(packed.dropped, 0);
                if cached {
                    cached_ns.push(elapsed);
                    cached_bytes += copied;
                } else {
                    eager_ns.push(elapsed);
                    eager_bytes += copied;
                }
            };
            // Alternate order to avoid always giving the second path hot caches.
            if time % 12 == 0 {
                measure(false);
                measure(true);
            } else {
                measure(true);
                measure(false);
            }
            resident_hits += frame
                .images
                .iter()
                .filter(|i| resident.contains(&key(i)))
                .count() as u64;
            // Only the preceding frame's masks count as resident: a conservative
            // reuse bound, independent of the real GPU cache's longer retention.
            resident = frame.images.iter().map(key).collect();
        }
        assert!(!eager_ns.is_empty() && resident_hits > 0 && cached_bytes < eager_bytes);
        for (name, values, bytes) in [
            ("eager", &mut eager_ns, eager_bytes),
            ("resident", &mut cached_ns, cached_bytes),
        ] {
            values.sort_unstable();
            let mean = values.iter().sum::<u64>() as f64 / values.len() as f64;
            eprintln!(
                "karaoke_pack {name} changed_frames={} copied_bytes={bytes} mean_us={:.3} p95_us={:.3} max_us={:.3} resident_hits={resident_hits}",
                values.len(),
                mean / 1000.0,
                values[values.len() * 95 / 100] as f64 / 1000.0,
                values.last().unwrap().to_owned() as f64 / 1000.0
            );
        }
    }

    #[test]
    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[ignore = "requires guarded isolated Hyprland and real Vulkan; run --ignored --nocapture"]
    fn gpu_texture_pressure_degrades_subtitles_and_keeps_presenting_video() {
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        use winit::{
            application::ApplicationHandler,
            event::WindowEvent,
            event_loop::{ActiveEventLoop, EventLoop},
            window::{Window, WindowId},
        };
        unsafe extern "system" fn fail_map(
            _: vk::Device,
            _: vk::DeviceMemory,
            _: u64,
            _: u64,
            _: vk::MemoryMapFlags,
            _: *mut *mut std::ffi::c_void,
        ) -> vk::Result {
            vk::Result::ERROR_OUT_OF_HOST_MEMORY
        }
        #[derive(Default)]
        struct Probe {
            gpu: Option<Gpu>,
            window: Option<Window>,
            presented: u32,
        }
        impl ApplicationHandler for Probe {
            fn about_to_wait(&mut self, _: &ActiveEventLoop) {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            fn resumed(&mut self, event: &ActiveEventLoop) {
                self.window = Some(
                    event
                        .create_window(Window::default_attributes().with_title("subtitle-budget"))
                        .unwrap(),
                );
                self.window.as_ref().unwrap().request_redraw();
            }
            fn window_event(&mut self, event: &ActiveEventLoop, _: WindowId, message: WindowEvent) {
                if !matches!(message, WindowEvent::RedrawRequested) {
                    return;
                }
                if self.gpu.is_none() {
                    let mut gpu = Gpu::new(self.window.as_ref().unwrap(), false).unwrap();
                    let original = gpu.device.clone();
                    gpu.device = unsafe {
                        ash::Device::load_with(
                            |name| {
                                if name.to_bytes() == b"vkMapMemory" {
                                    fail_map as *const () as *const std::ffi::c_void
                                } else {
                                    gpu.instance
                                        .get_device_proc_addr(original.handle(), name.as_ptr())
                                        .map_or(std::ptr::null(), |f| {
                                            f as *const () as *const std::ffi::c_void
                                        })
                                }
                            },
                            original.handle(),
                        )
                    };
                    gpu.set_subtitles(masks(1));
                    gpu.prepare_subtitles();
                    assert_eq!(gpu.subtitle_degradation(), (1, 1));
                    assert!(
                        gpu.subtitles.is_none(),
                        "failed upload must discard UNDEFINED textures"
                    );
                    gpu.device = original;
                    let images: Vec<_> = (0..8192)
                        .map(|n| Image {
                            width: 129,
                            height: 65,
                            stride: 129,
                            display: [129, 65],
                            bytes: Arc::from(vec![(n % 255) as u8; 129 * 65]),
                            ..masks(1).images[0].clone()
                        })
                        .collect();
                    gpu.set_subtitles(Frame {
                        images: Arc::new(images),
                    });
                    self.gpu = Some(gpu);
                }
                let gpu = self.gpu.as_mut().unwrap();
                let uploaded = gpu.subtitle_uploaded_bytes();
                if self.presented == 1 {
                    let mut resident = gpu.subtitles.as_ref().unwrap().frame.clone();
                    Arc::make_mut(&mut resident.images)[0].color ^= 0x00ff0000;
                    gpu.set_subtitles(resident);
                }
                let frame = rpv::playback::Frame::Cpu(rpv_core::VideoFrame {
                    pts: i64::from(self.presented),
                    width: 16,
                    height: 16,
                    format: rpv_core::PixelFormat::Yuv420p,
                    color: rpv_core::ColorInfo {
                        matrix: 1,
                        primaries: 1,
                        transfer: 1,
                        full_range: false,
                    },
                    planes: vec![
                        rpv_core::Plane {
                            stride: 16,
                            data: vec![16; 256],
                        },
                        rpv_core::Plane {
                            stride: 8,
                            data: vec![128; 64],
                        },
                        rpv_core::Plane {
                            stride: 8,
                            data: vec![128; 64],
                        },
                    ],
                });
                gpu.draw_video(&frame, None).unwrap();
                if self.presented == 0 {
                    let (frames, dropped) = gpu.subtitle_degradation();
                    assert_eq!(frames, 2);
                    let dropped = dropped - 1;
                    assert!(
                        dropped > 0 && dropped < 8192,
                        "expected actual GPU padding pressure, dropped={dropped}"
                    );
                    let store = gpu.subtitles.as_ref().unwrap();
                    let allocation: u64 = store.textures.values().map(|t| t.allocation).sum();
                    assert!(allocation <= LIMIT);
                    assert_eq!(store.frame.images.len() as u64, 8192 - dropped);
                    eprintln!(
                        "GPU pressure: accepted={} dropped={dropped} allocation={allocation}",
                        store.frame.images.len()
                    );
                }
                if self.presented == 1 {
                    assert_eq!(
                        gpu.subtitle_uploaded_bytes(),
                        uploaded,
                        "resident color change uploaded masks again"
                    );
                }
                self.presented += 1;
                if self.presented == 4 {
                    event.exit();
                } else {
                    self.window.as_ref().unwrap().request_redraw();
                }
            }
        }
        let event = EventLoop::builder().with_any_thread(true).build().unwrap();
        let mut probe = Probe::default();
        event.run_app(&mut probe).unwrap();
        assert_eq!(probe.presented, 4);
    }
}
