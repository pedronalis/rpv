use super::*;
#[cfg(test)]
use rpv::rich_subtitle::Image;
use rpv::rich_subtitle::{Format, Frame, PackedMasks};
#[cfg(test)]
use std::collections::HashSet;
use std::sync::Arc;
const LIMIT: u64 = rpv_assrender::MAX_FRAME_MASK_BYTES as u64;
const INITIAL_CAPACITY: u64 = 4 * 1024 * 1024;

/// Geometric growth from 0 B -> 4 MiB -> 8 -> 16 -> 32 -> 64 -> 128 MiB (`LIMIT`).
fn subtitle_buffer_capacity(current: u64, required: u64) -> Option<u64> {
    if required == 0 {
        return Some(current);
    }
    if required > LIMIT {
        return None;
    }
    if required <= current {
        return Some(current);
    }
    let mut cap = current.clamp(INITIAL_CAPACITY, LIMIT);
    while cap < required {
        cap = cap.saturating_mul(2).min(LIMIT);
    }
    Some(cap)
}
#[cfg(test)]
use rpv_assrender::{MAX_FRAME_MASK_BYTES, MAX_IMAGES};
#[cfg(test)]
type Key = (usize, u32, u32, u32, Format);
#[cfg(test)]
struct Packed {
    images: Vec<(Image, Vec<u8>)>,
    dropped: u64,
}
#[cfg(test)]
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
#[cfg(test)]
fn key(i: &Image) -> Key {
    (
        i.bytes.as_ptr() as usize,
        i.width,
        i.height,
        i.stride,
        i.format,
    )
}

fn upload_regions(frame: &Frame, previous: &Frame) -> Vec<vk::BufferCopy> {
    let packed = frame.packed.as_ref().unwrap();
    if previous
        .packed
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, packed))
    {
        return vec![];
    }
    let mut regions: Vec<vk::BufferCopy> = Vec::new();
    for (index, (image, &offset)) in frame.images.iter().zip(&packed.offsets).enumerate() {
        let resident = previous
            .packed
            .as_ref()
            .is_some_and(|old| old.offsets.get(index) == Some(&offset))
            && previous.images.get(index).is_some_and(|old| {
                Arc::ptr_eq(&old.bytes, &image.bytes)
                    && (old.width, old.height, old.stride, old.format)
                        == (image.width, image.height, image.stride, image.format)
            });
        if resident {
            continue;
        }
        let size = image.packed_len().unwrap().next_multiple_of(4) as u64;
        let offset = offset as u64;
        if let Some(last) = regions.last_mut()
            && last.src_offset + last.size == offset
        {
            last.size += size;
        } else {
            regions.push(
                vk::BufferCopy::default()
                    .src_offset(offset)
                    .dst_offset(offset)
                    .size(size),
            );
        }
    }
    regions
}

pub(super) struct Subtitles {
    device: ash::Device,
    staging: [Option<super::video::Buffer>; FRAMES_IN_FLIGHT],
    storage: Option<super::video::Buffer>,
    capacity: u64,
    mapped: [*mut u8; FRAMES_IN_FLIGHT],
    upload_len: u64,
    uploads: Vec<vk::BufferCopy>,
    resident: Option<Arc<PackedMasks>>,
    pending_resident: Option<Arc<PackedMasks>>,
    set: vk::DescriptorSet,
    pool: vk::DescriptorPool,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pub(super) format: vk::Format,
    linear: bool,
    /// Pipelines for the other `(format, linear)` canvas combinations, kept so a switch never compiles.
    spare: Vec<((vk::Format, bool), vk::Pipeline)>,
    pub uploaded_bytes: u64,
    frame: Frame,
}
impl Drop for Subtitles {
    fn drop(&mut self) {
        unsafe {
            for s in 0..FRAMES_IN_FLIGHT {
                if !self.mapped[s].is_null() {
                    self.device
                        .unmap_memory(self.staging[s].as_ref().unwrap().memory);
                }
            }
            self.device.destroy_pipeline(self.pipeline, None);
            for (_, spare) in &self.spare {
                self.device.destroy_pipeline(*spare, None);
            }
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            for buffer in self
                .staging
                .iter()
                .chain(std::iter::once(&self.storage))
                .flatten()
            {
                self.device.destroy_buffer(buffer.handle, None);
                self.device.free_memory(buffer.memory, None);
            }
        }
    }
}
/// The subtitle pipeline drawing into `format`; `linear` converts colors for the float canvas.
fn pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    linear: bool,
    format: vk::Format,
) -> Res<vk::Pipeline> {
    unsafe {
        let shaders = super::resources::Shaders::new(
            device,
            &[
                if linear {
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-vertex-linear.spv"))
                        .as_slice()
                } else {
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-vertex.spv")).as_slice()
                },
                if linear {
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-fragment-linear.spv"))
                        .as_slice()
                } else {
                    include_bytes!(concat!(env!("OUT_DIR"), "/subtitle-fragment.spv")).as_slice()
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
        let pipeline = device
            .create_graphics_pipelines(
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
            )
            .map_err(|(partial, error)| {
                for pipeline in partial {
                    device.destroy_pipeline(pipeline, None);
                }
                error
            });
        Ok(pipeline?[0])
    }
}
impl Gpu {
    /// Points the subtitle pass at the overlay format, reusing a kept pipeline: the
    /// mask store stays, so nothing is reallocated or waited on.
    pub(super) fn ensure_subtitle_format(&mut self) -> Res<()> {
        let wanted = self.overlay_format();
        let linear = self.quality_enabled;
        let Some(s) = self.subtitles.as_mut() else {
            self.subtitles = Some(self.create_subtitles()?);
            self.subtitle_dirty = true;
            return Ok(());
        };
        if s.format == wanted && s.linear == linear {
            return Ok(());
        }
        let next = match s.spare.iter().position(|(k, _)| *k == (wanted, linear)) {
            Some(i) => s.spare.swap_remove(i).1,
            None => {
                let layout = s.layout;
                let guard = self
                    .pipeline_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                pipeline(&self.device, *guard, layout, linear, wanted)?
            }
        };
        let s = self.subtitles.as_mut().unwrap();
        let old = std::mem::replace(&mut s.pipeline, next);
        s.spare.push(((s.format, s.linear), old));
        s.format = wanted;
        s.linear = linear;
        self.subtitle_dirty = true;
        Ok(())
    }
    pub fn set_subtitles(&mut self, frame: Frame) {
        let new_rejection = frame.packed.as_ref().is_some_and(|p| {
            p.dropped > 0
                && self
                    .subtitle_frame
                    .packed
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, p))
        });
        if !frame.same_images(&self.subtitle_frame) || new_rejection {
            self.subtitle_frame = frame;
            self.subtitle_dirty = true;
            self.overlay_dirty = true;
        }
    }
    pub(super) fn create_subtitles(&self) -> Res<Subtitles> {
        unsafe {
            let mut out = Subtitles {
                device: self.device.clone(),
                staging: Default::default(),
                storage: None,
                capacity: 0,
                mapped: [std::ptr::null_mut(); FRAMES_IN_FLIGHT],
                upload_len: 0,
                uploads: vec![],
                resident: None,
                pending_resident: None,
                set: vk::DescriptorSet::null(),
                pool: vk::DescriptorPool::null(),
                descriptor_layout: vk::DescriptorSetLayout::null(),
                layout: vk::PipelineLayout::null(),
                pipeline: vk::Pipeline::null(),
                format: self.overlay_format(),
                linear: self.quality_enabled,
                spare: vec![],
                uploaded_bytes: 0,
                frame: Frame::default(),
            };
            let bindings = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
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
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 1,
            }];
            out.pool = self.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .pool_sizes(&sizes),
                None,
            )?;
            out.set = self.device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(out.pool)
                    .set_layouts(&[out.descriptor_layout]),
            )?[0];
            // Storage and staging buffers stay unallocated (0 B) until the first subtitle frame
            // arrives, then grow geometrically from 4 MiB up to `LIMIT` (128 MiB).
            self.with_pipeline_cache(|cache| -> Res<()> {
                out.pipeline = pipeline(
                    &self.device,
                    cache,
                    out.layout,
                    self.quality_enabled,
                    out.format,
                )?;
                // Prebuilt here, before the media clock: turning the 2x network on or off flips the
                // canvas between fp16 and fp32, and compiling then cost a visible pause.
                if let Some(other) =
                    super::osd::other_linear(out.format).filter(|_| self.quality_enabled)
                {
                    out.spare = vec![(
                        (other, self.quality_enabled),
                        pipeline(&self.device, cache, out.layout, self.quality_enabled, other)?,
                    )];
                }
                Ok(())
            })?;
            Ok(out)
        }
    }

    pub(super) fn prepare_subtitles(&mut self) {
        if !self.subtitle_dirty {
            return;
        }
        if let Some(s) = &mut self.subtitles {
            if s.pending_resident.take().is_some() {
                // Previous staging writes never made it into a submitted command buffer; force a
                // full diff against empty so VRAM never diverges from host staging.
                s.resident = None;
            }
            s.upload_len = 0;
            s.uploads.clear();
        }
        self.subtitle_dirty = false;
        let frame = &self.subtitle_frame;
        if frame.images.is_empty() {
            if let Some(s) = &mut self.subtitles {
                s.frame = Frame::default();
            }
            let dropped = frame.packed.as_ref().map_or(0, |p| p.dropped);
            if dropped > 0 {
                self.subtitle_degraded_frames = self.subtitle_degraded_frames.saturating_add(1);
                self.subtitle_dropped_images = self.subtitle_dropped_images.saturating_add(dropped);
            }
            return;
        }
        let dropped = self.prepare_packed_subtitles().unwrap_or_else(|| {
            if let Some(s) = &mut self.subtitles {
                s.frame = Frame::default();
            }
            self.subtitle_frame.images.len() as u64
        });
        if dropped > 0 {
            self.subtitle_degraded_frames = self.subtitle_degraded_frames.saturating_add(1);
            self.subtitle_dropped_images = self.subtitle_dropped_images.saturating_add(dropped);
        }
    }
    /// Marks staged subtitle copy regions as submitted to the GPU so subsequent frames do not
    /// re-upload them and incremental diffs know the masks are resident in device-local memory.
    pub(super) fn commit_subtitle_uploads(&mut self) {
        if let Some(s) = &mut self.subtitles {
            s.upload_len = 0;
            s.uploads.clear();
            if let Some(packed) = s.pending_resident.take() {
                s.resident = Some(packed);
            }
        }
    }
    /// Lazily allocates or geometrically grows the subtitle mask store to fit `required` bytes.
    /// Waits for GPU idle before retiring an existing store so in-flight draws stay valid, and
    /// rolls back cleanly if allocation or mapping fails (degrading subtitles, never video).
    fn ensure_subtitle_storage(&mut self, required: u64) -> Res<()> {
        let Some(s) = self.subtitles.as_ref() else {
            return Err("subtitle renderer unavailable".into());
        };
        let Some(new_cap) = subtitle_buffer_capacity(s.capacity, required) else {
            return Err("subtitle batch exceeds mask limit".into());
        };
        if new_cap == s.capacity {
            return Ok(());
        }
        if s.capacity > 0 {
            self.wait_idle()?;
        }
        let storage = super::resources::buffer(
            &self.device,
            new_cap,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
            |bits| self.memory_type(bits, vk::MemoryPropertyFlags::DEVICE_LOCAL),
        )?;
        let mut stagings: [Option<super::video::Buffer>; FRAMES_IN_FLIGHT] = Default::default();
        let mut mappeds = [std::ptr::null_mut::<u8>(); FRAMES_IN_FLIGHT];
        for i in 0..FRAMES_IN_FLIGHT {
            let st = match self.buffer(new_cap, vk::BufferUsageFlags::TRANSFER_SRC) {
                Ok(b) => b,
                Err(e) => {
                    unsafe {
                        for j in 0..i {
                            if !mappeds[j].is_null() {
                                self.device
                                    .unmap_memory(stagings[j].as_ref().unwrap().memory);
                            }
                            let b = stagings[j].take().unwrap();
                            self.device.destroy_buffer(b.handle, None);
                            self.device.free_memory(b.memory, None);
                        }
                        self.device.destroy_buffer(storage.handle, None);
                        self.device.free_memory(storage.memory, None);
                    }
                    return Err(e);
                }
            };
            let mp = match unsafe {
                self.device
                    .map_memory(st.memory, 0, new_cap, vk::MemoryMapFlags::empty())
            } {
                Ok(p) => p.cast::<u8>(),
                Err(e) => {
                    unsafe {
                        self.device.destroy_buffer(st.handle, None);
                        self.device.free_memory(st.memory, None);
                        for j in 0..i {
                            if !mappeds[j].is_null() {
                                self.device
                                    .unmap_memory(stagings[j].as_ref().unwrap().memory);
                            }
                            let b = stagings[j].take().unwrap();
                            self.device.destroy_buffer(b.handle, None);
                            self.device.free_memory(b.memory, None);
                        }
                        self.device.destroy_buffer(storage.handle, None);
                        self.device.free_memory(storage.memory, None);
                    }
                    return Err(e.into());
                }
            };
            stagings[i] = Some(st);
            mappeds[i] = mp;
        }
        let s = self.subtitles.as_mut().unwrap();
        let buffers = [vk::DescriptorBufferInfo::default()
            .buffer(storage.handle)
            .range(new_cap)];
        unsafe {
            self.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(s.set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buffers)],
                &[],
            );
            for i in 0..FRAMES_IN_FLIGHT {
                if !s.mapped[i].is_null() {
                    self.device
                        .unmap_memory(s.staging[i].as_ref().unwrap().memory);
                }
                if let Some(old) = s.staging[i].take() {
                    self.device.destroy_buffer(old.handle, None);
                    self.device.free_memory(old.memory, None);
                }
            }
            if let Some(old) = s.storage.take() {
                self.device.destroy_buffer(old.handle, None);
                self.device.free_memory(old.memory, None);
            }
        }
        s.storage = Some(storage);
        s.staging = stagings;
        s.mapped = mappeds;
        s.capacity = new_cap;
        s.resident = None;
        s.pending_resident = None;
        s.frame = Frame::default();
        Ok(())
    }
    fn prepare_packed_subtitles(&mut self) -> Option<u64> {
        let required = {
            let frame = &self.subtitle_frame;
            let packed = frame.packed.as_ref()?;
            let overlay = self.overlay_format();
            let s = self.subtitles.as_ref()?;
            // The store was built for the overlay target; comparing against the
            // swapchain format rejected every batch once the image path was on.
            if s.format != overlay
                || packed.bytes.len() as u64 > LIMIT
                || packed.bytes.len() % 4 != 0
                || packed.offsets.len() != frame.images.len()
                || frame.images.len() > rpv_assrender::MAX_IMAGES
            {
                return None;
            }
            for (image, &offset) in frame.images.iter().zip(&packed.offsets) {
                let size = image.packed_len().ok()?;
                if offset % 4 != 0 || (offset as usize).checked_add(size)? > packed.bytes.len() {
                    return None;
                }
            }
            packed.bytes.len() as u64
        };
        if required > 0 && self.ensure_subtitle_storage(required).is_err() {
            return None;
        }
        let frame = &self.subtitle_frame;
        let packed = frame.packed.as_ref()?;
        let s = self.subtitles.as_mut()?;
        if s.resident
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, packed))
        {
            // The raster worker packs pixels. Only ranges whose source mask or
            // offset changed cross host/GPU memory; resident masks stay untouched.
            let empty = Frame::default();
            s.uploads = upload_regions(
                frame,
                if s.resident.is_some() {
                    &s.frame
                } else {
                    &empty
                },
            );
            let dst = s.mapped[self.frame];
            for region in &s.uploads {
                let at = region.src_offset as usize;
                let size = region.size as usize;
                unsafe {
                    std::ptr::copy_nonoverlapping(packed.bytes.as_ptr().add(at), dst.add(at), size);
                }
                s.uploaded_bytes += region.size;
                s.upload_len = s.upload_len.max(region.dst_offset + region.size);
            }
            s.pending_resident = Some(packed.clone());
        }
        s.frame = frame.clone();
        Some(packed.dropped)
    }
    pub(super) fn record_subtitle_uploads(&self, cb: vk::CommandBuffer) {
        let Some(s) = &self.subtitles else { return };
        if s.upload_len == 0 {
            return;
        }
        let storage = s.storage.as_ref().unwrap().handle;
        unsafe {
            let before = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_READ)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .buffer(storage)
                .offset(0)
                .size(s.upload_len)];
            self.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().buffer_memory_barriers(&before),
            );
            self.device.cmd_copy_buffer(
                cb,
                s.staging[self.frame].as_ref().unwrap().handle,
                storage,
                &s.uploads,
            );
            let after = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_READ)
                .buffer(storage)
                .offset(0)
                .size(s.upload_len)];
            self.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().buffer_memory_barriers(&after),
            );
        }
    }
    pub(super) fn draw_subtitles(&self, cb: vk::CommandBuffer) {
        let Some(s) = &self.subtitles else { return };
        let Some(packed) = &s.frame.packed else {
            return;
        };
        if s.storage.is_none() || s.frame.images.is_empty() {
            return;
        }
        unsafe {
            self.device
                .cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, s.pipeline);
            self.device.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::GRAPHICS,
                s.layout,
                0,
                &[s.set],
                &[],
            );
            for (i, &offset) in s.frame.images.iter().zip(&packed.offsets) {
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
                    f32::from_bits(offset),
                    f32::from_bits(u32::from(self.quality_options.target.primaries)),
                    0.0,
                ];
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

#[cfg(test)]
fn needs_eviction(used: u64, required: u64, entries: usize) -> bool {
    used.saturating_add(required) > LIMIT || entries >= MAX_IMAGES
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn subtitle_buffer_grows_geometrically_and_caps_at_limit() {
        assert_eq!(subtitle_buffer_capacity(0, 0), Some(0));
        assert_eq!(subtitle_buffer_capacity(0, 1024), Some(4 * 1024 * 1024));
        assert_eq!(
            subtitle_buffer_capacity(4 * 1024 * 1024, 4 * 1024 * 1024),
            Some(4 * 1024 * 1024)
        );
        assert_eq!(
            subtitle_buffer_capacity(4 * 1024 * 1024, 5 * 1024 * 1024),
            Some(8 * 1024 * 1024)
        );
        assert_eq!(
            subtitle_buffer_capacity(0, 17 * 1024 * 1024),
            Some(32 * 1024 * 1024)
        );
        assert_eq!(subtitle_buffer_capacity(0, LIMIT), Some(LIMIT));
        assert_eq!(subtitle_buffer_capacity(0, LIMIT + 1), None);
    }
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
            packed: None,
            images: Arc::new(vec![image; count]),
        }
    }

    #[test]
    fn changing_one_mask_does_not_recopy_resident_pixels() {
        let mut before = masks(2);
        before.prepare(&Frame::default());
        let mut after = before.clone();
        Arc::make_mut(&mut after.images)[1].bytes = Arc::from([42]);
        after.prepare(&before);
        let regions = upload_regions(&after, &before);
        assert_eq!(regions.len(), 1);
        assert_eq!(
            (
                regions[0].src_offset,
                regions[0].dst_offset,
                regions[0].size
            ),
            (4, 4, 4)
        );
        assert!(upload_regions(&before, &before).is_empty());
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
                packed: None,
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
                packed: None,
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
        unsafe extern "system" fn deny_allocation(
            _: vk::Device,
            _: *const vk::MemoryAllocateInfo<'_>,
            _: *const vk::AllocationCallbacks,
            _: *mut vk::DeviceMemory,
        ) -> vk::Result {
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
        }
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
                    let mut gpu = Gpu::new(
                        self.window.as_ref().unwrap(),
                        false,
                        false,
                        false,
                        false,
                        false,
                        false,
                        false,
                        false,
                        rpv::neural::NeuralKey::Off,
                        false,
                        false,
                        None,
                    )
                    .unwrap();
                    assert_eq!(
                        gpu.subtitles.as_ref().unwrap().capacity,
                        0,
                        "subtitle store starts unallocated until the first subtitle arrives"
                    );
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
                    let mut batch = Frame {
                        packed: None,
                        images: Arc::new(images),
                    };
                    batch.prepare(&Frame::default());
                    gpu.set_subtitles(batch.clone());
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
                    gpu.prepare_subtitles();
                    assert!(
                        gpu.subtitles.as_ref().unwrap().storage.is_none(),
                        "failed lazy storage map must roll back cleanly"
                    );
                    assert_eq!(gpu.subtitle_degradation().0, 1);
                    gpu.subtitle_degraded_frames = 0;
                    gpu.subtitle_dropped_images = 0;
                    gpu.device = original.clone();
                    // First real prepare grows the store once to cover the 8192-mask batch.
                    gpu.subtitle_dirty = true;
                    gpu.prepare_subtitles();
                    assert_eq!(gpu.subtitle_degradation(), (0, 0));
                    assert!(
                        gpu.subtitles.as_ref().unwrap().capacity
                            >= batch.packed.as_ref().unwrap().bytes.len() as u64
                    );
                    // Subsequent steady-state prepares with the same or smaller batch allocate nothing.
                    gpu.device = unsafe {
                        ash::Device::load_with(
                            |name| {
                                if name.to_bytes() == b"vkAllocateMemory" {
                                    deny_allocation as *const () as *const std::ffi::c_void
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
                    gpu.subtitles.as_mut().unwrap().resident = None;
                    gpu.subtitle_dirty = true;
                    gpu.prepare_subtitles();
                    assert_eq!(
                        gpu.subtitle_degradation(),
                        (0, 0),
                        "steady-state presentation tried allocating mask memory"
                    );
                    assert!(gpu.subtitle_uploaded_bytes() > 0);
                    gpu.device = original;
                    // The test called preparation outside draw_video. Force its
                    // first real draw to record the pending copy as usual.
                    gpu.subtitles.as_mut().unwrap().resident = None;
                    gpu.subtitle_dirty = true;

                    self.gpu = Some(gpu);
                }
                let gpu = self.gpu.as_mut().unwrap();
                let uploaded = gpu.subtitle_uploaded_bytes();
                if self.presented == 1 {
                    let mut resident = gpu.subtitles.as_ref().unwrap().frame.clone();
                    Arc::make_mut(&mut resident.images)[0].color ^= 0x00ff0000;
                    gpu.set_subtitles(resident);
                }
                let before_partial = gpu.subtitle_uploaded_bytes();
                if self.presented == 2 {
                    let previous = gpu.subtitles.as_ref().unwrap().frame.clone();
                    let mut changed = previous.clone();
                    Arc::make_mut(&mut changed.images)[0].bytes = Arc::from(vec![42; 129 * 65]);
                    changed.prepare(&previous);
                    gpu.set_subtitles(changed);
                }
                let frame = rpv::playback::Frame::Cpu(rpv_core::VideoFrame::new(
                    rpv_core::VideoFrameParts {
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
                    },
                ));
                gpu.draw_video(&frame, None, false).unwrap();
                if self.presented == 0 {
                    assert_eq!(gpu.subtitle_degradation(), (0, 0));
                    let store = gpu.subtitles.as_ref().unwrap();
                    assert_eq!(store.frame.images.len(), 8192);
                    assert_eq!(store.storage.as_ref().unwrap().size, LIMIT);
                    assert_eq!(
                        store.frame.packed.as_ref().unwrap().bytes.len(),
                        8192 * (129 * 65 + 3) / 4 * 4
                    );
                    eprintln!("GPU packed masks: accepted=8192 dropped=0 capacity={LIMIT}");
                }
                if self.presented == 2 {
                    assert_eq!(
                        gpu.subtitle_uploaded_bytes() - before_partial,
                        8_388,
                        "resident masks copied again"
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
