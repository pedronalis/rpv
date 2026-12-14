//! The two passes between a decoded 4:2:0 frame and the RIFE runner (step 5d of the Completa anime plan).
//! [`FrameIn`] writes a frame's picture into the runner's source form; [`FrameOut`] turns the runner's output
//! into the 4:2:0 layout `Motion::synth` copies into a pool image. Chroma goes up by replicating each sample over
//! its 2x2 block and comes down by the 2x2 mean, so a frame that goes in and straight out returns unchanged:
//! a static coloured edge looks the same in a file frame and in an invented picture. Shaders:
//! `shaders/frame_in.wgsl`, `shaders/frame_out.wgsl`.
use crate::{
    Result,
    exec::{allocate_for, barrier, create_buffer},
    inv,
};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use std::sync::Arc;

static IN_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nn-frame_in.spv.z"));
static OUT_SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nn-frame_out.spv.z"));
/// Descriptor sets of the input pass, used in turn: at most this many recordings may be pending at once.
pub const FRAME_IN_SETS: usize = 4;

/// Pipeline, layouts, a descriptor pool with `sets` sets and one owned device-local buffer.
struct Pass {
    owner: Arc<dyn DeviceOwner>,
    pipeline: vk::Pipeline,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pool: vk::DescriptorPool,
    sets: Vec<vk::DescriptorSet>,
    buffer: (vk::Buffer, vk::DeviceMemory, u64),
}

impl Pass {
    fn new(
        owner: Arc<dyn DeviceOwner>,
        spv: &[u8],
        kinds: &[vk::DescriptorType],
        push_bytes: u32,
        sets: usize,
        bytes: u64,
    ) -> Result<Pass> {
        let d = owner.device();
        let mut pass = Pass {
            owner: owner.clone(),
            pipeline: vk::Pipeline::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            buffer: (vk::Buffer::null(), vk::DeviceMemory::null(), bytes),
        };
        unsafe {
            pass.buffer.0 = create_buffer(d, bytes)?;
            pass.buffer.1 = allocate_for(
                &*owner,
                pass.buffer.0,
                &[
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    vk::MemoryPropertyFlags::empty(),
                ],
            )?;
            let bindings: Vec<_> = kinds
                .iter()
                .enumerate()
                .map(|(i, &ty)| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i as u32)
                        .descriptor_type(ty)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            pass.set_layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            pass.layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[pass.set_layout])
                    .push_constant_ranges(&[vk::PushConstantRange::default()
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                        .size(push_bytes)]),
                None,
            )?;
            let words = crate::decode_spv(spv)?;
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let cache_guard = owner
                .pipeline_cache()
                .map(|c| c.write().unwrap_or_else(|e| e.into_inner()));
            let cache = cache_guard
                .as_deref()
                .copied()
                .unwrap_or(vk::PipelineCache::null());
            let made = d.create_compute_pipelines(
                cache,
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(pass.layout)
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(module)
                            .name(c"main"),
                    )],
                None,
            );
            drop(cache_guard);
            d.destroy_shader_module(module, None);
            pass.pipeline = made.map_err(|(_, e)| e)?[0];
            let sizes: Vec<_> = kinds
                .iter()
                .map(|&ty| {
                    vk::DescriptorPoolSize::default()
                        .ty(ty)
                        .descriptor_count(sets as u32)
                })
                .collect();
            pass.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(sets as u32)
                    .pool_sizes(&sizes),
                None,
            )?;
            pass.sets = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pass.pool)
                    .set_layouts(&vec![pass.set_layout; sets]),
            )?;
        }
        Ok(pass)
    }

    fn write_buffer(&self, set: vk::DescriptorSet, binding: u32, buffer: vk::Buffer) {
        let info = [vk::DescriptorBufferInfo::default()
            .buffer(buffer)
            .range(vk::WHOLE_SIZE)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(binding)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&info);
        unsafe { self.owner.device().update_descriptor_sets(&[write], &[]) };
    }

    /// Barrier, dispatch, barrier (the runner's own `barrier`: compute and transfer, both ways).
    unsafe fn record(
        &self,
        cb: vk::CommandBuffer,
        set: vk::DescriptorSet,
        push: &[u8],
        groups: [u32; 2],
    ) {
        let d = self.owner.device();
        unsafe {
            barrier(d, cb);
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[set],
                &[],
            );
            d.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, push);
            d.cmd_dispatch(cb, groups[0], groups[1], 1);
            barrier(d, cb);
        }
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        let d = self.owner.device();
        unsafe {
            d.destroy_buffer(self.buffer.0, None);
            if self.buffer.1 != vk::DeviceMemory::null() {
                d.free_memory(self.buffer.1, None);
            }
            if self.pipeline != vk::Pipeline::null() {
                d.destroy_pipeline(self.pipeline, None);
            }
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn check_size([w, h]: [u32; 2]) -> Result<()> {
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return Err(inv("frame pass picture size"));
    }
    Ok(())
}

/// Decoded frame (4:2:0, 8 or 10 bits) to the RIFE runner's source: Y'CbCr coded on the 8-bit scale / 255
/// (a 10-bit code `c` is `c / 4 / 255`), no range conversion, one float quad per pixel (the fourth zero),
/// `size` row-major, chroma replicated over its 2x2 block. Owns that buffer ([`FrameIn::buffer`]: give it to
/// `Rife::new`).
pub struct FrameIn {
    pass: Pass,
    size: [u32; 2],
    next: usize,
}

impl FrameIn {
    pub fn new(owner: Arc<dyn DeviceOwner>, size: [u32; 2]) -> Result<FrameIn> {
        check_size(size)?;
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 16;
        let image = vk::DescriptorType::SAMPLED_IMAGE;
        let kinds = [image, image, vk::DescriptorType::STORAGE_BUFFER];
        let pass = Pass::new(owner, IN_SPV, &kinds, 24, FRAME_IN_SETS, bytes)?;
        for &set in &pass.sets {
            pass.write_buffer(set, 2, pass.buffer.0);
        }
        Ok(FrameIn {
            pass,
            size,
            next: 0,
        })
    }

    /// The runner's source buffer and its size (width x height x 16 bytes).
    pub fn buffer(&self) -> (vk::Buffer, u64) {
        (self.pass.buffer.0, self.pass.buffer.2)
    }

    /// Records the pass. `luma` and `chroma`: the frame's plane views (`R8`/`R8G8` for 8-bit frames,
    /// `R16`/`R16G16` with the 10-bit code in the high bits for 10-bit ones; `ten` says which), in `layout`,
    /// sampled-image usable; `extent`: the luma view's width and height (chroma half of it, rounded up).
    /// `crop`: the picture's top-left in the frame, even (a 1088-coded frame shows 1080 rows from there);
    /// refused, nothing recorded, when the picture from there passes the views ([`frame_in_crop`]).
    ///
    /// # Safety
    /// The views stay valid and in `layout` until the command buffer completes; the frame's writes are visible
    /// (the caller waits on its ready semaphore); at most `FRAME_IN_SETS - 1` earlier recordings are pending;
    /// no pending command reads the source buffer.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        luma: vk::ImageView,
        chroma: vk::ImageView,
        extent: [u32; 2],
        layout: vk::ImageLayout,
        ten: bool,
        crop: [u32; 2],
    ) -> Result<()> {
        frame_in_crop(self.size, extent, crop)?;
        let set = self.pass.sets[self.next];
        self.next = (self.next + 1) % FRAME_IN_SETS;
        let infos = [luma, chroma].map(|v| {
            [vk::DescriptorImageInfo::default()
                .image_view(v)
                .image_layout(layout)]
        });
        let writes: Vec<_> = infos
            .iter()
            .enumerate()
            .map(|(i, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(i as u32)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(info)
            })
            .collect();
        let [w, h] = self.size;
        let (scale, unit) = if ten {
            (65535f32, 65280f32)
        } else {
            (255f32, 255f32)
        };
        let push = words(&[w, h, crop[0], crop[1], scale.to_bits(), unit.to_bits()]);
        unsafe {
            self.pass
                .owner
                .device()
                .update_descriptor_sets(&writes, &[]);
            self.pass
                .record(cb, set, &push, [w.div_ceil(8), h.div_ceil(8)]);
        }
        Ok(())
    }
}

/// Whether a picture of `size` read from `crop` (its top-left, even) lies inside views whose luma plane is
/// `extent`; the chroma plane, half of it rounded up, then holds it too.
pub(crate) fn frame_in_crop(size: [u32; 2], extent: [u32; 2], crop: [u32; 2]) -> Result<()> {
    if !crop[0].is_multiple_of(2) || !crop[1].is_multiple_of(2) {
        return Err(inv("frame crop must be even"));
    }
    let inside = (0..2).all(|i| {
        crop[i]
            .checked_add(size[i])
            .is_some_and(|end| end <= extent[i])
    });
    if inside {
        Ok(())
    } else {
        Err(inv("frame crop passes the views"))
    }
}

/// RIFE runner output (`Rife::output`) to one device-local buffer holding the picture in the 4:2:0 layout
/// `Motion::synth` copies into a pool image (see [`FrameOut::layout`]), at the frame's bit depth, rounded to
/// nearest and clamped to the code range; chroma the 2x2 mean.
pub struct FrameOut {
    pass: Pass,
    size: [u32; 2],
}

impl FrameOut {
    /// `source`: the runner's output buffer, `size` width x height x 16 bytes.
    pub fn new(
        owner: Arc<dyn DeviceOwner>,
        size: [u32; 2],
        source: (vk::Buffer, u64),
    ) -> Result<FrameOut> {
        check_size(size)?;
        if source.1 != u64::from(size[0]) * u64::from(size[1]) * 16 {
            return Err(inv("frame output source is not the picture's size"));
        }
        let storage = vk::DescriptorType::STORAGE_BUFFER;
        let pass = Pass::new(
            owner,
            OUT_SPV,
            &[storage, storage],
            20,
            1,
            Self::layout(size, true).1,
        )?;
        pass.write_buffer(pass.sets[0], 0, source.0);
        pass.write_buffer(pass.sets[0], 1, pass.buffer.0);
        Ok(FrameOut { pass, size })
    }

    /// (Chroma offset, total bytes) of the 4:2:0 layout: luma `w * h` samples of 1 (8-bit) or 2 bytes (10-bit,
    /// code in the high bits), then at the offset (luma bytes rounded up to 4) the interleaved Cb, Cr of the
    /// `w.div_ceil(2)` x `h.div_ceil(2)` grid. `Motion::packed` computes the same.
    pub fn layout([w, h]: [u32; 2], ten: bool) -> (u64, u64) {
        let bytes = if ten { 2 } else { 1 };
        let uv = (u64::from(w) * u64::from(h) * bytes).next_multiple_of(4);
        (
            uv,
            uv + u64::from(w.div_ceil(2)) * u64::from(h.div_ceil(2)) * 2 * bytes,
        )
    }

    /// The picture buffer (sized for 10 bits; an 8-bit picture uses its start).
    pub fn buffer(&self) -> (vk::Buffer, u64) {
        (self.pass.buffer.0, self.pass.buffer.2)
    }

    /// Records the pass.
    ///
    /// # Safety
    /// The runner's output holds the picture when the pass runs (record it after the runner's last step);
    /// no pending command reads the picture buffer.
    pub unsafe fn record(&mut self, cb: vk::CommandBuffer, ten: bool) -> Result<()> {
        let (uv, total) = Self::layout(self.size, ten);
        let words_out = total.div_ceil(4) as u32;
        let push = words(&[
            self.size[0],
            self.size[1],
            u32::from(ten),
            (uv / 4) as u32,
            words_out,
        ]);
        unsafe {
            self.pass
                .record(cb, self.pass.sets[0], &push, [words_out.div_ceil(256), 1]);
        }
        Ok(())
    }
}
