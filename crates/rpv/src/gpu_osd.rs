use super::video::Buffer;
use super::*;

const OSD_INITIAL_BYTES: u64 = 4 * 1024 * 1024;
const OSD_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Geometric growth from 4 MiB -> 8 -> 16 -> 32 MiB (`OSD_MAX_BYTES`).
fn osd_buffer_capacity(current: u64, required: u64) -> Option<u64> {
    if required > OSD_MAX_BYTES {
        return None;
    }
    if required <= current {
        return Some(current);
    }
    let mut cap = current.clamp(OSD_INITIAL_BYTES, OSD_MAX_BYTES);
    while cap < required {
        cap = cap.saturating_mul(2).min(OSD_MAX_BYTES);
    }
    Some(cap)
}
pub(super) struct OsdGpu {
    device: ash::Device,
    buffers: [Buffer; FRAMES_IN_FLIGHT],
    mapped: [*mut u32; FRAMES_IN_FLIGHT],
    sets: [vk::DescriptorSet; FRAMES_IN_FLIGHT],
    slot_epoch: [u64; FRAMES_IN_FLIGHT],
    epoch: u64,
    pool: vk::DescriptorPool,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    format: vk::Format,
    linear: bool,
    pipeline: vk::Pipeline,
    /// Pipelines for the other `(format, linear)` canvas combinations, kept so a switch never compiles.
    spare: Vec<((vk::Format, bool), vk::Pipeline)>,
    /// With the quality path on an SDR swapchain: the interface kinds drawn after encoding,
    /// over the swapchain image, so they blend in encoded sRGB like the mockups' CSS.
    interface: Option<(vk::Format, vk::Pipeline)>,
    count: u32,
    /// The buffer holds the current words; a new buffer starts empty.
    loaded: bool,
}

/// Overlay uploads: how many, their bytes and the time spent copying them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Uploads {
    pub count: u64,
    pub bytes: u64,
    pub total: std::time::Duration,
    pub max: std::time::Duration,
}

/// Item kinds of `osd.wgsl`: subtitle glyphs and solid quads, then interface shapes, glyphs
/// and pictures.
pub(super) const SUBTITLE_KINDS: u32 = 0b0011;
pub(super) const INTERFACE_KINDS: u32 = 0b11100;
pub(super) const ALL_KINDS: u32 = SUBTITLE_KINDS | INTERFACE_KINDS;

// The shader uses words[1] as the item count and the low byte of each item's final word as its kind.
pub(super) fn has_subtitle_items(words: &[u32]) -> bool {
    has_any_kind(words, SUBTITLE_KINDS)
}

pub(super) fn has_interface_items(words: &[u32]) -> bool {
    has_any_kind(words, INTERFACE_KINDS)
}

fn has_any_kind(words: &[u32], kinds: u32) -> bool {
    words
        .get(1)
        .and_then(|&count| {
            words.get(2..2usize.saturating_add(8usize.saturating_mul(count as usize)))
        })
        .is_none_or(|items| {
            items
                .as_chunks::<8>()
                .0
                .iter()
                .any(|item| kinds & (1 << (item[7] & 255).min(31)) != 0)
        })
}

/// The other float canvas the image path can switch to: a separable 2D scale (the 2x
/// network's plan) keeps its linear picture in fp32 where the others use fp16.
pub(super) fn other_linear(format: vk::Format) -> Option<vk::Format> {
    match format {
        vk::Format::R16G16B16A16_SFLOAT => Some(vk::Format::R32G32B32A32_SFLOAT),
        vk::Format::R32G32B32A32_SFLOAT => Some(vk::Format::R16G16B16A16_SFLOAT),
        _ => None,
    }
}

/// The OSD pipeline drawing into `format`; `linear` converts colors for the float canvas.
fn pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    linear: bool,
    format: vk::Format,
) -> Res<vk::Pipeline> {
    unsafe {
        let shaders = resources::Shaders::new(
            device,
            &[
                if linear {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex-linear.spv")).as_slice()
                } else {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex.spv")).as_slice()
                },
                if linear {
                    include_bytes!(concat!(env!("OUT_DIR"), "/osd-fragment-linear.spv")).as_slice()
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
        let formats = [format];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let pipeline = device.create_graphics_pipelines(
            cache,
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
        match pipeline {
            Ok(p) => Ok(p[0]),
            Err((partial, error)) => {
                for p in partial {
                    if p != vk::Pipeline::null() {
                        device.destroy_pipeline(p, None);
                    }
                }
                Err(error.into())
            }
        }
    }
}
impl OsdGpu {
    fn new(
        device: &ash::Device,
        cache: vk::PipelineCache,
        buffers: [Buffer; FRAMES_IN_FLIGHT],
        format: vk::Format,
        quality_enabled: bool,
        sc_format: vk::Format,
        interface_after_encode: bool,
    ) -> Res<Self> {
        let mut owned = Self {
            device: device.clone(),
            buffers,
            mapped: [std::ptr::null_mut(); FRAMES_IN_FLIGHT],
            sets: [vk::DescriptorSet::null(); FRAMES_IN_FLIGHT],
            slot_epoch: [0; FRAMES_IN_FLIGHT],
            epoch: 0,
            pool: vk::DescriptorPool::null(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            format,
            linear: quality_enabled,
            pipeline: vk::Pipeline::null(),
            spare: vec![],
            interface: None,
            count: 0,
            loaded: false,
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
                .size(24)];
            let layout = device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            owned.layout = layout;
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: FRAMES_IN_FLIGHT as u32,
            }];
            let pool = device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(FRAMES_IN_FLIGHT as u32)
                    .pool_sizes(&sizes),
                None,
            )?;
            owned.pool = pool;
            let set_layouts = [descriptor_layout; FRAMES_IN_FLIGHT];
            let allocated = device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&set_layouts),
            )?;
            for (slot, set) in allocated.into_iter().enumerate() {
                owned.sets[slot] = set;
            }
            let infos =
                std::array::from_fn::<_, FRAMES_IN_FLIGHT, _>(|slot| vk::DescriptorBufferInfo {
                    buffer: owned.buffers[slot].handle,
                    offset: 0,
                    range: owned.buffers[slot].size,
                });
            let writes = std::array::from_fn::<_, FRAMES_IN_FLIGHT, _>(|slot| {
                vk::WriteDescriptorSet::default()
                    .dst_set(owned.sets[slot])
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&infos[slot]))
            });
            device.update_descriptor_sets(&writes, &[]);
            owned.pipeline = pipeline(device, cache, layout, quality_enabled, format)?;
            // Built with the player, before the media clock: compiling at the switch was a pause.
            if let Some(other) = other_linear(format).filter(|_| quality_enabled) {
                owned.spare = vec![(
                    (other, quality_enabled),
                    pipeline(device, cache, layout, quality_enabled, other)?,
                )];
            }
            if quality_enabled && interface_after_encode {
                owned.interface = Some((
                    sc_format,
                    pipeline(device, cache, layout, false, sc_format)?,
                ));
            }
            Ok(owned)
        }
    }
}
impl Drop for OsdGpu {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            for (_, spare) in &self.spare {
                self.device.destroy_pipeline(*spare, None);
            }
            if let Some((_, interface)) = self.interface {
                self.device.destroy_pipeline(interface, None);
            }
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            for s in 0..FRAMES_IN_FLIGHT {
                if !self.mapped[s].is_null() {
                    self.device.unmap_memory(self.buffers[s].memory);
                    self.mapped[s] = std::ptr::null_mut();
                }
                self.device.destroy_buffer(self.buffers[s].handle, None);
                self.device.free_memory(self.buffers[s].memory, None);
            }
        }
    }
}
impl Gpu {
    pub(super) fn create_osd(&self) -> Res<OsdGpu> {
        let buf0 = self.buffer(OSD_INITIAL_BYTES, vk::BufferUsageFlags::STORAGE_BUFFER)?;
        let buf1 = match self.buffer(OSD_INITIAL_BYTES, vk::BufferUsageFlags::STORAGE_BUFFER) {
            Ok(b) => b,
            Err(e) => {
                unsafe {
                    self.device.destroy_buffer(buf0.handle, None);
                    self.device.free_memory(buf0.memory, None);
                }
                return Err(e);
            }
        };
        let format = self.overlay_format();
        let linear = self.quality_enabled;
        let sc_format = self.sc.format;
        let interface_after_encode = self.interface_after_encode();
        self.with_pipeline_cache(|cache| {
            OsdGpu::new(
                &self.device,
                cache,
                [buf0, buf1],
                format,
                linear,
                sc_format,
                interface_after_encode,
            )
        })
    }
    /// Points the OSD at the overlay format, reusing a kept pipeline. The previous one
    /// is kept too, never destroyed, so no frame in flight has to be waited for.
    pub(super) fn ensure_osd_format(&mut self) -> Res<()> {
        let wanted = self.overlay_format();
        let linear = self.quality_enabled;
        let Some(osd) = self.osd.as_mut() else {
            return Ok(());
        };
        if osd.format == wanted && osd.linear == linear {
            return Ok(());
        }
        let next = match osd.spare.iter().position(|(k, _)| *k == (wanted, linear)) {
            Some(i) => osd.spare.swap_remove(i).1,
            None => {
                let layout = osd.layout;
                let guard = self
                    .pipeline_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                pipeline(&self.device, *guard, layout, linear, wanted)?
            }
        };
        let osd = self.osd.as_mut().unwrap();
        let old = std::mem::replace(&mut osd.pipeline, next);
        osd.spare.push(((osd.format, osd.linear), old));
        osd.format = wanted;
        osd.linear = linear;
        Ok(())
    }
    pub(super) fn upload_osd(&mut self, words: Option<&[u32]>) -> Res<()> {
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameUploadOsd);
        let Some(words) = words else {
            return Ok(());
        };
        if self.osd.is_none() {
            self.osd = Some(self.create_osd()?);
        }
        // Checked every frame: an HDR round trip can bring the SDR swapchain back in another
        // format while the overlay itself is unchanged.
        if self.interface_after_encode() {
            let format = self.sc.format;
            if self
                .osd
                .as_ref()
                .unwrap()
                .interface
                .is_none_or(|(f, _)| f != format)
            {
                let spare_idx = self
                    .osd
                    .as_ref()
                    .unwrap()
                    .spare
                    .iter()
                    .position(|(k, _)| *k == (format, false));
                let next = if let Some(idx) = spare_idx {
                    self.osd.as_mut().unwrap().spare.swap_remove(idx).1
                } else {
                    let layout = self.osd.as_ref().unwrap().layout;
                    self.with_pipeline_cache(|cache| {
                        pipeline(&self.device, cache, layout, false, format)
                    })?
                };
                let osd = self.osd.as_mut().unwrap();
                if let Some((old_format, old_pipe)) = osd.interface.replace((format, next)) {
                    osd.spare.push(((old_format, false), old_pipe));
                }
            }
        }
        // Only new words are copied: a subtitle or HDR change recomposes the picture
        // (`overlay_dirty`) over the same interface, and copying its 4 to 7 MB on every
        // changing subtitle frame took half a millisecond of the loop each time.
        let f = self.frame;
        let osd = self.osd.as_mut().unwrap();
        if self.osd_changed || !osd.loaded {
            osd.epoch = osd.epoch.wrapping_add(1).max(1);
        }
        if !self.osd_changed && osd.loaded && osd.slot_epoch[f] == osd.epoch {
            return Ok(());
        }
        let needed = words.len() as u64 * 4;
        if words.len() < 2 || needed > OSD_MAX_BYTES || words[1] > 16384 {
            return Err("invalid OSD atlas size".into());
        }
        if needed > self.osd.as_ref().unwrap().buffers[f].size {
            let current = self.osd.as_ref().unwrap().buffers[f].size;
            let new_cap = osd_buffer_capacity(current, needed).ok_or("invalid OSD atlas size")?;
            self.wait_idle()?;
            let mut new_bufs: [Option<Buffer>; FRAMES_IN_FLIGHT] = Default::default();
            let mut new_mapped = [std::ptr::null_mut::<u32>(); FRAMES_IN_FLIGHT];
            for s in 0..FRAMES_IN_FLIGHT {
                let nb = match self.buffer(new_cap, vk::BufferUsageFlags::STORAGE_BUFFER) {
                    Ok(b) => b,
                    Err(e) => {
                        for j in 0..s {
                            unsafe {
                                if !new_mapped[j].is_null() {
                                    self.device
                                        .unmap_memory(new_bufs[j].as_ref().unwrap().memory);
                                }
                                let b = new_bufs[j].take().unwrap();
                                self.device.destroy_buffer(b.handle, None);
                                self.device.free_memory(b.memory, None);
                            }
                        }
                        return Err(e);
                    }
                };
                let nm = match unsafe {
                    self.device
                        .map_memory(nb.memory, 0, nb.size, vk::MemoryMapFlags::empty())
                } {
                    Ok(p) => p.cast::<u32>(),
                    Err(e) => {
                        unsafe {
                            self.device.destroy_buffer(nb.handle, None);
                            self.device.free_memory(nb.memory, None);
                            for j in 0..s {
                                if !new_mapped[j].is_null() {
                                    self.device
                                        .unmap_memory(new_bufs[j].as_ref().unwrap().memory);
                                }
                                let b = new_bufs[j].take().unwrap();
                                self.device.destroy_buffer(b.handle, None);
                                self.device.free_memory(b.memory, None);
                            }
                        }
                        return Err(e.into());
                    }
                };
                new_bufs[s] = Some(nb);
                new_mapped[s] = nm;
            }
            let osd = self.osd.as_mut().unwrap();
            let infos =
                std::array::from_fn::<_, FRAMES_IN_FLIGHT, _>(|s| vk::DescriptorBufferInfo {
                    buffer: new_bufs[s].as_ref().unwrap().handle,
                    offset: 0,
                    range: new_cap,
                });
            let writes = std::array::from_fn::<_, FRAMES_IN_FLIGHT, _>(|s| {
                vk::WriteDescriptorSet::default()
                    .dst_set(osd.sets[s])
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(std::slice::from_ref(&infos[s]))
            });
            unsafe {
                self.device.update_descriptor_sets(&writes, &[]);
                for s in 0..FRAMES_IN_FLIGHT {
                    if !osd.mapped[s].is_null() {
                        self.device.unmap_memory(osd.buffers[s].memory);
                    }
                    self.device.destroy_buffer(osd.buffers[s].handle, None);
                    self.device.free_memory(osd.buffers[s].memory, None);
                    osd.buffers[s] = new_bufs[s].take().unwrap();
                    osd.mapped[s] = new_mapped[s];
                    osd.slot_epoch[s] = 0;
                }
            }
        }
        let osd = self.osd.as_mut().unwrap();
        let started = std::time::Instant::now();
        unsafe {
            if osd.mapped[f].is_null() {
                osd.mapped[f] = self
                    .device
                    .map_memory(
                        osd.buffers[f].memory,
                        0,
                        osd.buffers[f].size,
                        vk::MemoryMapFlags::empty(),
                    )?
                    .cast::<u32>();
            }
            std::ptr::copy_nonoverlapping(words.as_ptr(), osd.mapped[f], words.len());
        }
        osd.count = words[1];
        osd.loaded = true;
        osd.slot_epoch[f] = osd.epoch;
        self.osd_changed = false;
        let took = started.elapsed();
        let u = &mut self.osd_uploads;
        u.count += 1;
        u.bytes += words.len() as u64 * 4;
        u.total += took;
        u.max = u.max.max(took);
        Ok(())
    }
    /// New overlay words: they are copied before the next frame, which is recomposed.
    pub fn overlay_changed(&mut self) {
        self.overlay_dirty = true;
        self.osd_changed = true;
    }
    /// Whether the interface items are drawn after encoding (see [`OsdGpu::interface`]). On an
    /// HDR swapchain they stay on the linear canvas, converted like subtitles.
    pub(super) fn interface_after_encode(&self) -> bool {
        self.quality_enabled && self.sc.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
    }
    pub(super) fn has_linear_overlay(&self, overlay: Option<&[u32]>) -> bool {
        !self.subtitle_frame.images.is_empty()
            || overlay
                .is_some_and(|words| !self.interface_after_encode() || has_subtitle_items(words))
    }
    fn osd_params(&self, kinds: u32) -> [f32; 6] {
        let e = self.sc.extent;
        let video_height = if let Some(q) = self.quality.as_ref().filter(|_| self.quality_enabled) {
            q.pipeline.settings().output[1] as f32
        } else {
            self.video.as_ref().map_or(e.height as f32, |v| {
                // The picture's shown height, in today's float arithmetic for square pixels.
                let [w, h] = rpv::display_shape::shape([v.width, v.height], v.shape);
                h as f32 * (e.width as f32 / w as f32).min(e.height as f32 / h as f32)
            })
        };
        let radius = (video_height / 24.0 * 0.07).clamp(1.0, 12.0);
        [
            e.width as f32,
            e.height as f32,
            radius,
            radius + 1.0,
            f32::from_bits(u32::from(self.quality_options.target.primaries)),
            f32::from_bits(kinds),
        ]
    }
    pub(super) fn draw_black_osd(&self, cb: vk::CommandBuffer) {
        let Some(osd) = self.osd.as_ref() else {
            return;
        };
        let pipeline = if let Some((_, p)) = osd.interface.filter(|(f, _)| *f == self.sc.format) {
            p
        } else if !osd.linear && osd.format == self.sc.format {
            osd.pipeline
        } else {
            return;
        };
        self.draw_osd_raw(cb, pipeline, ALL_KINDS, 0);
    }
    pub(super) fn draw_osd_raw(
        &self,
        cb: vk::CommandBuffer,
        pipeline: vk::Pipeline,
        kinds: u32,
        primaries: u32,
    ) {
        let Some(osd) = self.osd.as_ref() else {
            return;
        };
        let e = self.sc.extent;
        unsafe {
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
            self.device
                .cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.device.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::GRAPHICS,
                osd.layout,
                0,
                &[osd.sets[self.frame]],
                &[],
            );
            let mut params = self.osd_params(kinds);
            params[4] = f32::from_bits(primaries);
            self.device.cmd_push_constants(
                cb,
                osd.layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 24),
            );
            self.device.cmd_draw(cb, 6, osd.count, 0, 0);
        }
    }
    /// Draws the interface items over the encoded swapchain `image` (in TRANSFER_DST_OPTIMAL)
    /// and transitions it directly to PRESENT_SRC_KHR when drawn; returns `false` if skipped
    /// (leaving `image` in TRANSFER_DST_OPTIMAL).
    pub(super) fn draw_interface(
        &self,
        cb: vk::CommandBuffer,
        image: vk::Image,
        view: vk::ImageView,
    ) -> Res<bool> {
        let Some((osd, pipeline)) = self.osd.as_ref().and_then(|o| {
            o.interface
                .filter(|(format, _)| *format == self.sc.format)
                .map(|(_, p)| (o, p))
        }) else {
            return Ok(false);
        };
        let e = self.sc.extent;
            let attachment = (
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            );
            let transfer = (
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_WRITE,
            );
            unsafe {
                barrier(&self.device, cb, image, transfer, attachment);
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
                self.device
                    .cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
                self.device.cmd_bind_descriptor_sets(
                    cb,
                    vk::PipelineBindPoint::GRAPHICS,
                    osd.layout,
                    0,
                    &[osd.sets[self.frame]],
                    &[],
                );
                let params = self.osd_params(INTERFACE_KINDS);
                self.device.cmd_push_constants(
                    cb,
                    osd.layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 24),
                );
                self.device.cmd_draw(cb, 6, osd.count, 0, 0);
                self.device.cmd_end_rendering(cb);
                barrier(
                    &self.device,
                    cb,
                    image,
                    attachment,
                    (
                        vk::ImageLayout::PRESENT_SRC_KHR,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                    ),
                );
            }
            Ok(true)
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
                    if self.quality_enabled {
                        (
                            vk::ImageLayout::GENERAL,
                            vk::PipelineStageFlags2::COMPUTE_SHADER
                                | vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                        )
                    } else {
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::ALL_COMMANDS,
                            vk::AccessFlags2::MEMORY_WRITE,
                        )
                    },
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
                        &[osd.sets[self.frame]],
                        &[],
                    );
                    let params = self.osd_params(if self.interface_after_encode() {
                        SUBTITLE_KINDS
                    } else {
                        ALL_KINDS
                    });
                    self.device.cmd_push_constants(
                        cb,
                        osd.layout,
                        vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                        0,
                        std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), 24),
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
                    if self.quality_enabled {
                        (
                            vk::ImageLayout::GENERAL,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_READ,
                        )
                    } else {
                        (
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::PipelineStageFlags2::ALL_COMMANDS,
                            vk::AccessFlags2::MEMORY_READ,
                        )
                    },
                );
            } else if !self.quality_enabled {
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::ALL_COMMANDS,
                        vk::AccessFlags2::MEMORY_WRITE,
                    ),
                    (
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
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
        info: *const vk::DescriptorSetAllocateInfo<'_>,
        out: *mut vk::DescriptorSet,
    ) -> vk::Result {
        match alloc() {
            Ok(v) => {
                free(v);
                unsafe {
                    let count = (*info).descriptor_set_count as usize;
                    for i in 0..count {
                        *out.add(i) = vk::DescriptorSet::from_raw(500 + i as u64);
                    }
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
                    handles: BTreeSet::from([1, 2, 3, 4, 900]),
                    ..Default::default()
                }
            });
            let result = OsdGpu::new(
                &device,
                vk::PipelineCache::null(),
                [
                    Buffer {
                        handle: vk::Buffer::from_raw(1),
                        memory: vk::DeviceMemory::from_raw(2),
                        size: 4096,
                    },
                    Buffer {
                        handle: vk::Buffer::from_raw(3),
                        memory: vk::DeviceMemory::from_raw(4),
                        size: 4096,
                    },
                ],
                vk::Format::R32G32B32A32_SFLOAT,
                true,
                vk::Format::B8G8R8A8_SRGB,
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

    #[test]
    fn subtitle_detection_reads_item_kinds_and_never_atlas_pixels() {
        let mut words = [0; 2 + 8 * 3 + 1];
        words[1] = 3;
        words[2 + 7] = 2;
        words[2 + 8 + 7] = 0x1203;
        words[2 + 16 + 7] = 4;
        assert!(!has_subtitle_items(&words));
        words[2 + 8 + 7] = 0x1200;
        assert!(has_subtitle_items(&words));
        words[2 + 8 + 7] = 1;
        assert!(has_subtitle_items(&words));
        assert!(has_subtitle_items(&words[..9]));
        assert!(has_subtitle_items(&[]));

        words[2 + 7] = 0;
        words[2 + 8 + 7] = 1;
        words[2 + 16 + 7] = 0;
        assert!(!has_interface_items(&words));
        words[2 + 16 + 7] = 3;
        assert!(has_interface_items(&words));
        words[2 + 16 + 7] = 2;
        assert!(has_interface_items(&words));
        words[2 + 16 + 7] = 4;
        assert!(has_interface_items(&words));
    }

    #[test]
    fn osd_buffer_grows_geometrically_and_caps_at_32_mib() {
        assert_eq!(
            osd_buffer_capacity(OSD_INITIAL_BYTES, 1024),
            Some(OSD_INITIAL_BYTES)
        );
        assert_eq!(
            osd_buffer_capacity(OSD_INITIAL_BYTES, 5 * 1024 * 1024),
            Some(8 * 1024 * 1024)
        );
        assert_eq!(
            osd_buffer_capacity(OSD_INITIAL_BYTES, 17 * 1024 * 1024),
            Some(32 * 1024 * 1024)
        );
        assert_eq!(
            osd_buffer_capacity(OSD_INITIAL_BYTES, OSD_MAX_BYTES + 4),
            None
        );
    }
}
