//! Unified `RIFE-Canvas` Camera-mode state machine, 3-slot multi-format planar cache,
//! lazy 2-slot NV12/P010 `Target::Video` output, and `SharedRife` lifecycle helpers.

use super::*;
use rpv::playback::Frame;
use rpv_core::PixelFormat;
use rpv_image_vk::production::DeviceOwner;
use rpv_nn::{
    ChromaLayout, ColorMatrix, RifeCanvasTarget, RifeFrameIn, RifeOptions, RifePanParams,
    RifeYuvTarget, Transfer,
};
use rpv_vkvideo::GpuFrame;
use rpv_vkvideo::pan_detect::{CoarseCell, PanConfig, PanDetector, PanEstimate};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared RIFE runner retained across `Câmera ↔ Completa` switches at the same source size.
pub(super) struct SharedRife {
    pub(super) size: [u32; 2],
    pub(super) rife: rpv_nn::Rife,
    /// Owns the non-fused `FrameIn` buffer bound to `rife` when `RPV_RIFE2X_DUMP` is set.
    #[allow(dead_code)]
    pub(super) frame_in: Option<rpv_nn::FrameIn>,
}

impl SharedRife {
    pub(super) fn reset(&mut self) {
        self.rife.reset();
    }
}

/// Builds a `SharedRife` runner with `tmu_input: true` (no `measure_steps` stall for Camera mode).
pub(super) fn build_shared_rife(
    owner: Arc<dyn DeviceOwner>,
    manifest: &std::path::Path,
    hash: &[u8; 32],
    size: [u32; 2],
    shared_bank: Option<Arc<rpv_nn::PipelineBank>>,
    stop: &AtomicBool,
) -> Result<SharedRife, String> {
    let e = |err: rpv_nn::Error| err.to_string();
    let closing = || {
        stop.load(Ordering::Relaxed)
            .then(|| "the player is closing or the size changed".to_string())
            .map_or(Ok(()), Err)
    };
    closing()?;
    let dump_enabled = std::env::var_os("RPV_RIFE2X_DUMP").is_some();
    let fused_in = !dump_enabled;
    let frame_in = if fused_in {
        None
    } else {
        Some(rpv_nn::FrameIn::new(owner.clone(), size).map_err(e)?)
    };
    closing()?;
    let vram_budget = rpv::neural::effective_nn_budget(owner.available_vram_bytes(), 0);
    let options = RifeOptions {
        hold: rpv_nn::rife_hold(),
        keep_block4_feat: false,
        fused_frame_in: fused_in,
        fused_frame_out: true,
        tmu_input: true,
        internal_scale: 0,
        canvas_only: false,
    };
    let rife = rpv_nn::Rife::new_with_options_and_bank_cancellable(
        owner.clone(),
        manifest,
        hash,
        size,
        frame_in.as_ref().map(rpv_nn::FrameIn::buffer),
        vram_budget,
        options,
        shared_bank,
        Some(stop),
    )
    .map_err(e)?;
    closing()?;
    Ok(SharedRife {
        size,
        rife,
        frame_in,
    })
}

/// Normalized source description for `Rife::set_frame_in_ext` / `Rife::record_final_yuv`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RifeSrcSpec {
    pub extent: [u32; 2],
    pub crop: [u32; 2],
    pub chroma: ChromaLayout,
    pub plane_count: u8,
    pub bit_depth: u8,
    pub high_aligned: bool,
    pub transfer: Transfer,
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

impl RifeSrcSpec {
    pub(super) fn is_gbr(self) -> bool {
        self.chroma == ChromaLayout::Gbr
    }
}

fn transfer_from_h273(code: u16) -> Transfer {
    match code {
        16 => Transfer::Pq,
        18 => Transfer::Hlg,
        _ => Transfer::Sdr,
    }
}

pub(super) fn frame_spec(frame: &Frame) -> RifeSrcSpec {
    match frame {
        Frame::Gpu(g) => {
            let ten = g.format == vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16;
            let depth = if ten { 10 } else { 8 };
            let resolved = g
                .metadata()
                .resolve_for(depth, g.height)
                .metadata
                .color
                .value;
            RifeSrcSpec {
                extent: g.extent(),
                crop: g.crop,
                chroma: ChromaLayout::SemiPlanar420,
                plane_count: 2,
                bit_depth: depth,
                high_aligned: ten,
                transfer: transfer_from_h273(resolved.transfer),
                matrix: ColorMatrix::from_h273(resolved.matrix),
                full_range: resolved.range == rpv_core::video_metadata::Range::Full,
            }
        }
        Frame::Cpu(c) => {
            let (chroma, bit_depth, high_aligned) = match c.format {
                PixelFormat::Yuv420p => (ChromaLayout::Planar420, 8, false),
                PixelFormat::Yuv420p10 => (ChromaLayout::Planar420, 10, false),
                PixelFormat::Yuv420p12 => (ChromaLayout::Planar420, 12, false),
                PixelFormat::Yuv422p => (ChromaLayout::Planar422, 8, false),
                PixelFormat::Yuv422p10 => (ChromaLayout::Planar422, 10, false),
                PixelFormat::Yuv422p12 => (ChromaLayout::Planar422, 12, false),
                PixelFormat::Yuv440p => (ChromaLayout::Planar440, 8, false),
                PixelFormat::Yuv440p10 => (ChromaLayout::Planar440, 10, false),
                PixelFormat::Yuv440p12 => (ChromaLayout::Planar440, 12, false),
                PixelFormat::Yuv444p => (ChromaLayout::Planar444, 8, false),
                PixelFormat::Yuv444p10 => (ChromaLayout::Planar444, 10, false),
                PixelFormat::Yuv444p12 => (ChromaLayout::Planar444, 12, false),
                PixelFormat::Gbrp10 => (ChromaLayout::Gbr, 10, false),
                PixelFormat::Gbrp12 => (ChromaLayout::Gbr, 12, false),
                PixelFormat::Nv12 => (ChromaLayout::Planar420, 8, false),
                PixelFormat::P010 => (ChromaLayout::Planar420, 10, true),
            };
            let resolved = c
                .metadata()
                .resolve_for(bit_depth, c.height)
                .metadata
                .color
                .value;
            RifeSrcSpec {
                extent: [c.width, c.height],
                crop: [0, 0],
                chroma,
                plane_count: 3,
                bit_depth,
                high_aligned,
                transfer: transfer_from_h273(resolved.transfer),
                matrix: ColorMatrix::from_h273(resolved.matrix),
                full_range: resolved.range == rpv_core::video_metadata::Range::Full,
            }
        }
    }
}

/// Plane dimensions `[w, h]` for each of the 3 planar textures matching `chroma`.
fn plane_dims(chroma: ChromaLayout, [w, h]: [u32; 2]) -> [[u32; 2]; 3] {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    match chroma {
        ChromaLayout::Planar420 | ChromaLayout::SemiPlanar420 => [[w, h], [cw, ch], [cw, ch]],
        ChromaLayout::Planar422 | ChromaLayout::SemiPlanar422 => [[w, h], [cw, h], [cw, h]],
        ChromaLayout::Planar440 => [[w, h], [w, ch], [w, ch]],
        ChromaLayout::Planar444 | ChromaLayout::SemiPlanar444 | ChromaLayout::Gbr => {
            [[w, h], [w, h], [w, h]]
        }
    }
}

/// Binds a decoded source frame using `set_frame_in_ext` whenever HDR, `internal_scale > 1`, or CPU.
pub(super) fn bind_rife_frame_in(
    rife: &mut rpv_nn::Rife,
    views: [vk::ImageView; 3],
    layout: vk::ImageLayout,
    spec: RifeSrcSpec,
    is_cpu: bool,
) -> Res<()> {
    let use_ext = spec.transfer != Transfer::Sdr
        || rife.internal_scale() > 1
        || is_cpu
        || !rife.fused_frame_in();
    if use_ext {
        rife.set_frame_in_ext(&RifeFrameIn {
            planes: views,
            plane_count: spec.plane_count,
            extent: spec.extent,
            layout,
            chroma: spec.chroma,
            bit_depth: spec.bit_depth,
            high_aligned: spec.high_aligned,
            crop: spec.crop,
            transfer: spec.transfer,
            matrix: spec.matrix,
            full_range: spec.full_range,
        })
        .map_err(|e| format!("rife set_frame_in_ext: {e}").into())
    } else {
        rife.set_frame_in(
            views[0],
            views[1],
            spec.extent,
            layout,
            spec.bit_depth >= 10,
            spec.crop,
        )
        .map_err(|e| format!("rife set_frame_in: {e}").into())
    }
}

const PLANAR_SLOTS: usize = 4;

struct PlanarSlot {
    id: Option<u64>,
    extent: [u32; 2],
    chroma: ChromaLayout,
    bit_depth: u8,
    images: [vk::Image; 3],
    memories: [vk::DeviceMemory; 3],
    views: [vk::ImageView; 3],
    staging: [vk::Buffer; 3],
    staging_mem: [vk::DeviceMemory; 3],
    staging_size: [u64; 3],
    mapped: [*mut u8; 3],
    initialized: bool,
    last_used: u64,
}

impl PlanarSlot {
    fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            for i in 0..3 {
                if self.views[i] != vk::ImageView::null() {
                    device.destroy_image_view(self.views[i], None);
                    self.views[i] = vk::ImageView::null();
                }
                if self.images[i] != vk::Image::null() {
                    device.destroy_image(self.images[i], None);
                    self.images[i] = vk::Image::null();
                }
                if self.memories[i] != vk::DeviceMemory::null() {
                    device.free_memory(self.memories[i], None);
                    self.memories[i] = vk::DeviceMemory::null();
                }
                if self.staging[i] != vk::Buffer::null() {
                    if !self.mapped[i].is_null() {
                        device.unmap_memory(self.staging_mem[i]);
                        self.mapped[i] = std::ptr::null_mut();
                    }
                    device.destroy_buffer(self.staging[i], None);
                    self.staging[i] = vk::Buffer::null();
                }
                if self.staging_mem[i] != vk::DeviceMemory::null() {
                    device.free_memory(self.staging_mem[i], None);
                    self.staging_mem[i] = vk::DeviceMemory::null();
                }
            }
        }
        self.id = None;
        self.initialized = false;
    }

    fn matches(&self, spec: RifeSrcSpec) -> bool {
        self.extent == spec.extent
            && self.chroma == spec.chroma
            && (self.bit_depth > 8) == (spec.bit_depth > 8)
            && self.views[0] != vk::ImageView::null()
    }
}

/// 3-slot native-plane `R8_UNORM` / `R16_UNORM` GPU texture cache for CPU `VideoFrame` inputs.
/// Preserves native `[G, B, R]` order for `Gbrp10`/`Gbrp12` and deinterleaves CPU `Nv12`/`P010`.
pub(super) struct RifePlanarPool {
    slots: [Option<PlanarSlot>; PLANAR_SLOTS],
    tick: u64,
}

impl Default for RifePlanarPool {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            tick: 0,
        }
    }
}

impl RifePlanarPool {
    pub(super) fn destroy(&mut self, device: &ash::Device) {
        for slot in &mut self.slots {
            if let Some(mut s) = slot.take() {
                s.destroy(device);
            }
        }
    }

    pub(super) fn invalidate_all(&mut self) {
        for s in self.slots.iter_mut().flatten() {
            s.id = None;
        }
    }

    pub(super) fn lookup(&mut self, id: u64, spec: RifeSrcSpec) -> Option<[vk::ImageView; 3]> {
        self.tick = self.tick.wrapping_add(1);
        for s in self.slots.iter_mut().flatten() {
            if s.id == Some(id) && s.matches(spec) {
                s.last_used = self.tick;
                return Some(s.views);
            }
        }
        None
    }

    /// Uploads `cpu` into a free slot (never evicting IDs in `protect`) and records copies into `cb`.
    /// Returns views in `vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL`.
    pub(super) unsafe fn upload(
        &mut self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        cpu: &rpv_core::VideoFrame,
        spec: RifeSrcSpec,
        protect: [Option<u64>; 2],
        memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
    ) -> Res<[vk::ImageView; 3]> {
        if let Some(views) = self.lookup(cpu.identity(), spec) {
            return Ok(views);
        }
        let pick = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.as_ref()
                    .and_then(|s| s.id)
                    .is_none_or(|id| !protect.contains(&Some(id)))
            })
            .min_by_key(|(_, s)| s.as_ref().map_or(0, |s| s.last_used))
            .map(|(i, _)| i)
            .ok_or("rife planar pool: no free slot")?;
        if self.slots[pick].as_ref().is_none_or(|s| !s.matches(spec)) {
            if let Some(mut old) = self.slots[pick].take() {
                old.destroy(device);
            }
            self.slots[pick] = Some(create_planar_slot(device, spec, &memory_type)?);
        }
        let slot = self.slots[pick].as_mut().unwrap();
        let dims = plane_dims(spec.chroma, spec.extent);
        let bpp: usize = if spec.bit_depth > 8 { 2 } else { 1 };
        copy_cpu_frame_to_staging(cpu, dims, bpp, slot.mapped, slot.staging_size)?;

        unsafe {
            let sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let old_layout = if slot.initialized {
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            } else {
                vk::ImageLayout::UNDEFINED
            };
            let pre: [vk::ImageMemoryBarrier2<'_>; 3] = std::array::from_fn(|i| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(if slot.initialized {
                        vk::AccessFlags2::SHADER_READ
                    } else {
                        vk::AccessFlags2::NONE
                    })
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(old_layout)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(slot.images[i])
                    .subresource_range(sub)
            });
            device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&pre),
            );
            for (i, dim) in dims.iter().enumerate() {
                let region = [vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: dim[0],
                        height: dim[1],
                        depth: 1,
                    })];
                device.cmd_copy_buffer_to_image(
                    cb,
                    slot.staging[i],
                    slot.images[i],
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &region,
                );
            }
            let post: [vk::ImageMemoryBarrier2<'_>; 3] = std::array::from_fn(|i| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(slot.images[i])
                    .subresource_range(sub)
            });
            device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&post),
            );
        }
        self.tick = self.tick.wrapping_add(1);
        slot.id = Some(cpu.identity());
        slot.initialized = true;
        slot.last_used = self.tick;
        Ok(slot.views)
    }
}

fn create_planar_slot(
    device: &ash::Device,
    spec: RifeSrcSpec,
    memory_type: &impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
) -> Res<PlanarSlot> {
    let dims = plane_dims(spec.chroma, spec.extent);
    let bpp: u64 = if spec.bit_depth > 8 { 2 } else { 1 };
    let fmt = if spec.bit_depth > 8 {
        vk::Format::R16_UNORM
    } else {
        vk::Format::R8_UNORM
    };
    let mut slot = PlanarSlot {
        id: None,
        extent: spec.extent,
        chroma: spec.chroma,
        bit_depth: spec.bit_depth,
        images: [vk::Image::null(); 3],
        memories: [vk::DeviceMemory::null(); 3],
        views: [vk::ImageView::null(); 3],
        staging: [vk::Buffer::null(); 3],
        staging_mem: [vk::DeviceMemory::null(); 3],
        staging_size: [0; 3],
        mapped: [std::ptr::null_mut(); 3],
        initialized: false,
        last_used: 0,
    };
    let res: Res<()> = (|| {
        for (i, dim) in dims.iter().enumerate() {
            let bytes = u64::from(dim[0]) * u64::from(dim[1]) * bpp;
            slot.staging_size[i] = bytes.max(16);
            unsafe {
                slot.staging[i] = device.create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(slot.staging_size[i])
                        .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                    None,
                )?;
                let req = device.get_buffer_memory_requirements(slot.staging[i]);
                let mem_idx = memory_type(
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )?;
                slot.staging_mem[i] = device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(mem_idx),
                    None,
                )?;
                device.bind_buffer_memory(slot.staging[i], slot.staging_mem[i], 0)?;
                slot.mapped[i] = device
                    .map_memory(
                        slot.staging_mem[i],
                        0,
                        slot.staging_size[i],
                        vk::MemoryMapFlags::empty(),
                    )?
                    .cast::<u8>();

                slot.images[i] = device.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(fmt)
                        .extent(vk::Extent3D {
                            width: dims[i][0],
                            height: dims[i][1],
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
                let ireq = device.get_image_memory_requirements(slot.images[i]);
                let imem_idx =
                    memory_type(ireq.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
                slot.memories[i] = device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(ireq.size)
                        .memory_type_index(imem_idx),
                    None,
                )?;
                device.bind_image_memory(slot.images[i], slot.memories[i], 0)?;
                slot.views[i] = device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(slot.images[i])
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(fmt)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )?;
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        slot.destroy(device);
        return Err(e);
    }
    Ok(slot)
}

fn copy_cpu_frame_to_staging(
    cpu: &rpv_core::VideoFrame,
    dims: [[u32; 2]; 3],
    bpp: usize,
    mapped: [*mut u8; 3],
    sizes: [u64; 3],
) -> Res<()> {
    let copy_plane = |plane_idx: usize, dst_idx: usize| -> Res<()> {
        let p = cpu
            .planes
            .get(plane_idx)
            .ok_or("rife planar upload: missing plane")?;
        let row_bytes = dims[dst_idx][0] as usize * bpp;
        let rows = dims[dst_idx][1] as usize;
        if row_bytes * rows > sizes[dst_idx] as usize {
            return Err("rife planar upload: staging buffer too small".into());
        }
        if p.data.len() < rows.saturating_sub(1) * p.stride + row_bytes {
            return Err("rife planar upload: source plane truncated".into());
        }
        unsafe {
            let dst = std::slice::from_raw_parts_mut(mapped[dst_idx], row_bytes * rows);
            for y in 0..rows {
                let src_off = y * p.stride;
                let dst_off = y * row_bytes;
                dst[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&p.data[src_off..src_off + row_bytes]);
            }
        }
        Ok(())
    };
    match cpu.format {
        PixelFormat::Nv12 | PixelFormat::P010 => {
            copy_plane(0, 0)?;
            let uv = cpu
                .planes
                .get(1)
                .ok_or("rife planar upload: missing UV plane")?;
            let cw = dims[1][0] as usize;
            let ch = dims[1][1] as usize;
            let row_bytes = cw * bpp;
            let src_row_bytes = cw * 2 * bpp;
            if row_bytes * ch > sizes[1] as usize || row_bytes * ch > sizes[2] as usize {
                return Err("rife planar upload: UV staging too small".into());
            }
            if uv.data.len() < ch.saturating_sub(1) * uv.stride + src_row_bytes {
                return Err("rife planar upload: source UV plane truncated".into());
            }
            unsafe {
                let u_dst = std::slice::from_raw_parts_mut(mapped[1], row_bytes * ch);
                let v_dst = std::slice::from_raw_parts_mut(mapped[2], row_bytes * ch);
                for y in 0..ch {
                    let srow = &uv.data[y * uv.stride..y * uv.stride + src_row_bytes];
                    let doff = y * row_bytes;
                    if bpp == 1 {
                        for x in 0..cw {
                            u_dst[doff + x] = srow[x * 2];
                            v_dst[doff + x] = srow[x * 2 + 1];
                        }
                    } else {
                        for x in 0..cw {
                            let sx = x * 4;
                            let dx = doff + x * 2;
                            u_dst[dx..dx + 2].copy_from_slice(&srow[sx..sx + 2]);
                            v_dst[dx..dx + 2].copy_from_slice(&srow[sx + 2..sx + 4]);
                        }
                    }
                }
            }
        }
        // Native [G, B, R] order matches colour_general (chroma_kind == 7) and final_yuv (is_gbr).
        _ => {
            for i in 0..3 {
                copy_plane(i, i)?;
            }
        }
    }
    Ok(())
}

/// Lazy 2-slot single-plane Y + RG-UV GPU images for `Target::Video` (`Original` / rotated video).
pub(super) struct SynthYuvSlot {
    pub y_img: vk::Image,
    pub y_mem: vk::DeviceMemory,
    pub y_view: vk::ImageView,
    pub uv_img: vk::Image,
    pub uv_mem: vk::DeviceMemory,
    pub uv_view: vk::ImageView,
    pub size: [u32; 2],
    pub dst_ten: bool,
    pub initialized: bool,
}

impl SynthYuvSlot {
    fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            if self.y_view != vk::ImageView::null() {
                device.destroy_image_view(self.y_view, None);
            }
            if self.y_img != vk::Image::null() {
                device.destroy_image(self.y_img, None);
            }
            if self.y_mem != vk::DeviceMemory::null() {
                device.free_memory(self.y_mem, None);
            }
            if self.uv_view != vk::ImageView::null() {
                device.destroy_image_view(self.uv_view, None);
            }
            if self.uv_img != vk::Image::null() {
                device.destroy_image(self.uv_img, None);
            }
            if self.uv_mem != vk::DeviceMemory::null() {
                device.free_memory(self.uv_mem, None);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SynthYuvSlots {
    slots: [Option<SynthYuvSlot>; 2],
    next: usize,
    pub(super) last_synth_id: Option<u64>,
    pub(super) last_slot: Option<usize>,
}

impl SynthYuvSlots {
    pub(super) fn destroy(&mut self, device: &ash::Device) {
        for s in &mut self.slots {
            if let Some(mut slot) = s.take() {
                slot.destroy(device);
            }
        }
        self.last_synth_id = None;
        self.last_slot = None;
    }

    pub(super) fn cached_views(&self, synth_id: u64) -> Option<([vk::ImageView; 3], bool)> {
        if self.last_synth_id == Some(synth_id)
            && let Some(idx) = self.last_slot
            && let Some(s) = &self.slots[idx]
        {
            return Some(([s.y_view, s.uv_view, s.uv_view], s.dst_ten));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn record_copy_from_out(
        &mut self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        out_buf: vk::Buffer,
        size: [u32; 2],
        dst_ten: bool,
        synth_id: u64,
        memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
    ) -> Res<[vk::ImageView; 3]> {
        let idx = self.next;
        self.next ^= 1;
        if self.slots[idx]
            .as_ref()
            .is_none_or(|s| s.size != size || s.dst_ten != dst_ten)
        {
            if let Some(mut old) = self.slots[idx].take() {
                old.destroy(device);
            }
            self.slots[idx] = Some(create_synth_yuv_slot(device, size, dst_ten, memory_type)?);
        }
        let slot = self.slots[idx].as_mut().unwrap();
        let (row, uv_off, _) = rpv_nn::final_yuv_layout(size, dst_ten);
        let cw = size[0].div_ceil(2);
        let ch = size[1].div_ceil(2);
        let sub = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let layers = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let old_layout = if slot.initialized {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        } else {
            vk::ImageLayout::UNDEFINED
        };
        unsafe {
            let mem_pre = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            let pre = [slot.y_img, slot.uv_img].map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(if slot.initialized {
                        vk::AccessFlags2::SHADER_READ
                    } else {
                        vk::AccessFlags2::NONE
                    })
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(old_layout)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(img)
                    .subresource_range(sub)
            });
            device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default()
                    .memory_barriers(&mem_pre)
                    .image_memory_barriers(&pre),
            );
            device.cmd_copy_buffer_to_image(
                cb,
                out_buf,
                slot.y_img,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .buffer_offset(0)
                    .buffer_row_length(row)
                    .image_subresource(layers)
                    .image_extent(vk::Extent3D {
                        width: size[0],
                        height: size[1],
                        depth: 1,
                    })],
            );
            device.cmd_copy_buffer_to_image(
                cb,
                out_buf,
                slot.uv_img,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .buffer_offset(uv_off)
                    .buffer_row_length(row / 2)
                    .image_subresource(layers)
                    .image_extent(vk::Extent3D {
                        width: cw,
                        height: ch,
                        depth: 1,
                    })],
            );
            let post = [slot.y_img, slot.uv_img].map(|img| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(img)
                    .subresource_range(sub)
            });
            device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&post),
            );
        }
        slot.initialized = true;
        self.last_synth_id = Some(synth_id);
        self.last_slot = Some(idx);
        Ok([slot.y_view, slot.uv_view, slot.uv_view])
    }
}

fn create_synth_yuv_slot(
    device: &ash::Device,
    size: [u32; 2],
    dst_ten: bool,
    memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
) -> Res<SynthYuvSlot> {
    let make =
        |w: u32, h: u32, fmt: vk::Format| -> Res<(vk::Image, vk::DeviceMemory, vk::ImageView)> {
            unsafe {
                let img = device.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(fmt)
                        .extent(vk::Extent3D {
                            width: w,
                            height: h,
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
                let req = device.get_image_memory_requirements(img);
                let mem = device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(memory_type(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        )?),
                    None,
                )?;
                device.bind_image_memory(img, mem, 0)?;
                let view = device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(img)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(fmt)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )?;
                Ok((img, mem, view))
            }
        };
    let y_fmt = if dst_ten {
        vk::Format::R16_UNORM
    } else {
        vk::Format::R8_UNORM
    };
    let uv_fmt = if dst_ten {
        vk::Format::R16G16_UNORM
    } else {
        vk::Format::R8G8_UNORM
    };
    let (y_img, y_mem, y_view) = make(size[0], size[1], y_fmt)?;
    let (uv_img, uv_mem, uv_view) = match make(size[0].div_ceil(2), size[1].div_ceil(2), uv_fmt) {
        Ok(v) => v,
        Err(e) => unsafe {
            device.destroy_image_view(y_view, None);
            device.destroy_image(y_img, None);
            device.free_memory(y_mem, None);
            return Err(e);
        },
    };
    Ok(SynthYuvSlot {
        y_img,
        y_mem,
        y_view,
        uv_img,
        uv_mem,
        uv_view,
        size,
        dst_ten,
        initialized: false,
    })
}

/// Active unified `RIFE-Canvas` operating mode.
pub use rpv::interp::RifeRunMode;

/// Summary of the most recent completed pan detection pair, handed back to `Interp`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PanReport {
    pub pair: Option<(u64, u64)>,
    pub is_pan: bool,
    pub is_dup: bool,
    pub is_cut: bool,
    pub run: u32,
    pub m_cam: f32,
    pub sigma_bg: f32,
    pub h_cam: [f32; 6],
}

#[derive(Clone)]
pub(super) struct PairEp {
    pub id: u64,
    pub spec: RifeSrcSpec,
    pub views: [vk::ImageView; 3],
    pub layout: vk::ImageLayout,
    pub is_cpu: bool,
    pub gpu: Option<GpuFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PairStage {
    Idle,
    Detecting,
    NeedFinishAnchor,
    FinishingAnchor,
    Ready,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum PendingSliceKind {
    PrimeA {
        a_id: u64,
    },
    Detect {
        pair: (u64, u64),
        bundled_anchor: bool,
    },
    FinishAnchor {
        pair: (u64, u64),
    },
    InstantHalf1 {
        pair: (u64, u64),
        t: f32,
        half1_gen: u64,
    },
}

pub(super) struct CoarseReadback {
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub mapped: *mut f32,
    pub bytes: u64,
}

impl CoarseReadback {
    pub(super) fn new(
        device: &ash::Device,
        bytes: u64,
        memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
    ) -> Res<Self> {
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        unsafe {
            let buffer = device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bytes)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST),
                None,
            )?;
            let req = device.get_buffer_memory_requirements(buffer);
            let mem_idx = memory_type(
                req.memory_type_bits,
                host | vk::MemoryPropertyFlags::HOST_CACHED,
            )
            .or_else(|_| memory_type(req.memory_type_bits, host))?;
            let memory = device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mem_idx),
                None,
            )?;
            device.bind_buffer_memory(buffer, memory, 0)?;
            let mapped = device
                .map_memory(memory, 0, bytes, vk::MemoryMapFlags::empty())?
                .cast::<f32>();
            Ok(Self {
                buffer,
                memory,
                mapped,
                bytes,
            })
        }
    }

    pub(super) fn destroy(&mut self, device: &ash::Device) {
        unsafe {
            if !self.mapped.is_null() {
                device.unmap_memory(self.memory);
                self.mapped = std::ptr::null_mut();
            }
            if self.buffer != vk::Buffer::null() {
                device.destroy_buffer(self.buffer, None);
                self.buffer = vk::Buffer::null();
            }
            if self.memory != vk::DeviceMemory::null() {
                device.free_memory(self.memory, None);
                self.memory = vk::DeviceMemory::null();
            }
        }
    }

    pub(super) fn read_cells(&self, count: usize) -> Vec<CoarseCell> {
        let floats = count * 8;
        let slice = unsafe { std::slice::from_raw_parts(self.mapped, floats) };
        rpv_vkvideo::pan_detect::cells_from_f32(slice)
    }
}

/// Active `Mode::Camera` RIFE-Canvas controller owned by `NeuralState`.
pub(super) struct CameraRife {
    pub(super) detector: PanDetector,
    pub(super) planar: RifePlanarPool,
    pub(super) synth_yuv: SynthYuvSlots,
    pub(super) coarse: Option<CoarseReadback>,
    pub(super) var_b_grain: bool,
    pub(super) run_mode: RifeRunMode,
    pub(super) content: rpv::neural::Content,
    pub(super) detect_fed_ns: Option<i64>,
    pub(super) primed_id: Option<u64>,
    pub(super) pair_a: Option<PairEp>,
    pub(super) pair_b: Option<PairEp>,
    /// PTS (ns) of the start of the active held run (`pair_a`), kept across 2s/3s duplicates.
    pub(super) pair_a_ns: Option<i64>,
    /// PTS (ns) of `pair_b` when submitted for `Detect`.
    pub(super) pair_b_ns: Option<i64>,
    /// The file's nominal time between pictures (0 = unknown).
    pub(super) step_ns: i64,
    /// Consecutive late pairs observed under `RifeRunMode::All` beside restoration.
    pub(super) co_late_streak: u32,
    pub(super) generation: u64,
    pub(super) stage: PairStage,
    pub(super) pending_slice: Option<PendingSliceKind>,
    pub(super) half1_done: Option<((u64, u64), f32)>,
    pub(super) half1_gen: u64,
    /// Conservative GPU estimate for `InstantHalf1` (ns) until GPU timestamps measure it directly.
    pub(super) half1_est_ns: u64,
    pub(super) last_pan: Option<PanReport>,
    pub(super) last_est: PanEstimate,
    pub(super) last_finished_pan: bool,
    pub(super) last_was_sliced: bool,
    pub(super) retained_gpu: Vec<GpuFrame>,
    pub(super) active_coarse_size: [u32; 2],
    pub(super) active_source_size: [u32; 2],
    pub(super) active_internal_size: [u32; 2],
    /// Pending anchor finish requested on `Stride-1` warm entry (runs inline in draw CB).
    pub(super) inline_finish_anchor: bool,
    /// When `true`, caller is inside a `CameraRife` slice handover and should not clobber `(A, B)`.
    pub(super) handover_queued: bool,
    pub(super) last_drawn_synth_id: Option<u64>,
    /// Tracks whether `Câmera` is currently engaged (for clean reset on mode switch).
    pub(super) engaged: bool,
    /// Retains decoded `GpuFrame` endpoints used by `Target::Video` while their swapchain slot is in flight.
    pub(super) in_flight_video: [Vec<GpuFrame>; 2],
    /// Recent duplicate frame identities detected on 2s/3s animation holds.
    pub(super) dups: VecDeque<u64>,
    /// Last non-pan target frame `b_id` checked so `camera_rife_submit` skips re-running `Detect`
    /// on duplicate `A1, A2, A3 -> B` holds.
    pub(super) checked_non_pan_b: Option<u64>,
    /// Recent CPU frame `32x32` luma thumbnails `(id, thumb)` for fast duplicate skipping.
    pub(super) cpu_thumbs: VecDeque<(u64, [u16; 1024])>,
}

impl Default for CameraRife {
    fn default() -> Self {
        let var_b_grain = !matches!(
            std::env::var("RPV_CAMERA_RIFE_VAR_A").ok().as_deref(),
            Some("1") | Some("true") | Some("TRUE")
        );
        Self {
            detector: PanDetector::new(PanConfig::default()),
            planar: RifePlanarPool::default(),
            synth_yuv: SynthYuvSlots::default(),
            coarse: None,
            var_b_grain,
            run_mode: RifeRunMode::Off,
            content: rpv::neural::Content::Unknown,
            detect_fed_ns: None,
            primed_id: None,
            pair_a: None,
            pair_b: None,
            pair_a_ns: None,
            pair_b_ns: None,
            step_ns: 0,
            co_late_streak: 0,
            generation: 0,
            stage: PairStage::Idle,
            pending_slice: None,
            half1_done: None,
            half1_gen: 0,
            half1_est_ns: 900_000,
            last_pan: None,
            last_est: PanEstimate::default(),
            last_finished_pan: false,
            last_was_sliced: false,
            retained_gpu: Vec::new(),
            active_coarse_size: [0, 0],
            active_source_size: [0, 0],
            active_internal_size: [0, 0],
            inline_finish_anchor: false,
            handover_queued: false,
            last_drawn_synth_id: None,
            engaged: false,
            in_flight_video: [Vec::new(), Vec::new()],
            dups: VecDeque::new(),
            checked_non_pan_b: None,
            cpu_thumbs: VecDeque::new(),
        }
    }
}

const FHD_PIXELS: f64 = 1920.0 * 1080.0;

/// Conservative `Detect`/`FinishAnchor` slice floor (ns) scaled from the 1080p anchor (2.2 ms).
pub fn scaled_detect_slice_ns(source_size: [u32; 2], internal_size: [u32; 2]) -> u64 {
    if internal_size[0] == 0 || internal_size[1] == 0 {
        return 2_200_000;
    }
    let r_int = (f64::from(internal_size[0]) * f64::from(internal_size[1])) / FHD_PIXELS;
    let base = 350_000.0 + 1_850_000.0 * r_int.clamp(0.15, 1.5);
    let src_uplift = if source_size[0] > 0 && source_size[1] > 0 {
        let r_src = (f64::from(source_size[0]) * f64::from(source_size[1])) / FHD_PIXELS;
        400_000.0 * (r_src - 1.0).clamp(0.0, 3.0) / 3.0
    } else {
        0.0
    };
    (base + src_uplift).round() as u64
}

/// Conservative `InstantHalf1` GPU estimate (ns) scaled from the 1080p anchor (0.9 ms).
pub fn scaled_half1_est_ns(internal_size: [u32; 2]) -> u64 {
    if internal_size[0] == 0 || internal_size[1] == 0 {
        return 900_000;
    }
    let r_int = (f64::from(internal_size[0]) * f64::from(internal_size[1])) / FHD_PIXELS;
    (150_000.0 + 750_000.0 * r_int.clamp(0.15, 1.5)).round() as u64
}

impl CameraRife {
    pub(super) fn update_sizes(&mut self, source: [u32; 2], internal: [u32; 2]) {
        self.active_source_size = source;
        self.active_internal_size = internal;
        self.half1_est_ns = scaled_half1_est_ns(internal);
    }

    pub(super) fn destroy(&mut self, device: &ash::Device) {
        self.planar.destroy(device);
        self.synth_yuv.destroy(device);
        if let Some(mut c) = self.coarse.take() {
            c.destroy(device);
        }
        self.retained_gpu.clear();
        for slot in &mut self.in_flight_video {
            slot.clear();
        }
    }

    pub(super) fn reset_state(&mut self, shared: Option<&mut SharedRife>) {
        if let Some(s) = shared {
            s.reset();
        }
        self.detector.reset();
        self.planar.invalidate_all();
        self.synth_yuv.last_synth_id = None;
        self.primed_id = None;
        self.pair_a = None;
        self.pair_b = None;
        self.pair_a_ns = None;
        self.pair_b_ns = None;
        self.detect_fed_ns = None;
        self.co_late_streak = 0;
        self.generation = 0;
        self.stage = PairStage::Idle;
        self.pending_slice = None;
        self.half1_done = None;
        self.half1_gen = self.half1_gen.wrapping_add(1);
        self.last_pan = None;
        self.last_est = PanEstimate::default();
        self.last_finished_pan = false;
        self.last_was_sliced = false;
        self.retained_gpu.clear();
        self.inline_finish_anchor = false;
        self.handover_queued = false;
        self.last_drawn_synth_id = None;
        for slot in &mut self.in_flight_video {
            slot.clear();
        }
        self.dups.clear();
        self.checked_non_pan_b = None;
        self.cpu_thumbs.clear();
    }

    pub(super) fn record_dup(&mut self, id: u64) {
        if self.dups.contains(&id) {
            return;
        }
        self.dups.push_back(id);
        while self.dups.len() > 32 {
            self.dups.pop_front();
        }
    }

    pub(super) fn is_dup_id(&self, id: u64) -> bool {
        self.dups.contains(&id)
    }

    pub(super) fn cpu_thumb(&mut self, cpu: &rpv_core::VideoFrame) -> [u16; 1024] {
        let id = cpu.identity();
        if let Some((_, t)) = self.cpu_thumbs.iter().find(|(k, _)| *k == id) {
            return *t;
        }
        let thumb = rpv::interp::sample_luma_thumb_32x32(cpu);
        self.cpu_thumbs.push_back((id, thumb));
        while self.cpu_thumbs.len() > 8 {
            self.cpu_thumbs.pop_front();
        }
        thumb
    }

    /// Resolves the distinct `(A, B)` pair spanning any 2s/3s duplicate frames starting at `a`.
    pub(super) fn resolve_distinct_pair<'a>(
        &mut self,
        a: &'a Frame,
        upcoming: impl IntoIterator<Item = &'a Frame>,
    ) -> Option<(&'a Frame, &'a Frame)> {
        let a_id = a.identity();
        let a_thumb = match a {
            Frame::Cpu(c) => Some(self.cpu_thumb(c)),
            Frame::Gpu(_) => None,
        };
        for cand in upcoming {
            let cid = cand.identity();
            if cid == a_id || self.is_dup_id(cid) {
                continue;
            }
            if let (Some(at), Frame::Cpu(cc)) = (a_thumb.as_ref(), cand) {
                let ct = self.cpu_thumb(cc);
                if rpv::interp::cpu_frames_duplicate(at, &ct) {
                    self.record_dup(cid);
                    continue;
                }
            }
            return Some((a, cand));
        }
        None
    }

    pub(super) fn active_pair(&self) -> Option<(u64, u64)> {
        Some((self.pair_a.as_ref()?.id, self.pair_b.as_ref()?.id))
    }

    pub(super) fn matches_active_pair(&self, pair: (u64, u64)) -> bool {
        if self.active_pair() == Some(pair) {
            return true;
        }
        self.pair_b.as_ref().is_some_and(|b| b.id == pair.1) && self.is_dup_id(pair.0)
    }

    pub(super) fn pan_report_matches(&self, pair: (u64, u64)) -> Option<PanReport> {
        let rep = self.last_pan?;
        let rp = rep.pair?;
        if rp == pair || (rp.1 == pair.1 && self.is_dup_id(pair.0)) {
            Some(rep)
        } else {
            None
        }
    }

    pub(super) fn canonical_pair(&self, pair: (u64, u64)) -> (u64, u64) {
        if self.matches_active_pair(pair) {
            self.active_pair().unwrap_or(pair)
        } else {
            pair
        }
    }

    pub(super) fn canonical_a_ns(&mut self, pair: (u64, u64), fallback_a_ns: i64) -> i64 {
        if self.matches_active_pair(pair) && self.pair_a.as_ref().is_some_and(|a| a.id != pair.0) {
            return self.pair_a_ns.unwrap_or(fallback_a_ns);
        }
        if self.pair_a.as_ref().is_some_and(|a| a.id == pair.0) {
            self.pair_a_ns = Some(fallback_a_ns);
        }
        fallback_a_ns
    }

    pub(super) fn protect_ids(&self) -> [Option<u64>; 2] {
        [
            self.pair_a.as_ref().map(|e| e.id),
            self.pair_b.as_ref().map(|e| e.id),
        ]
    }

    /// Completes the pending `SliceOwner::CameraRife` slice after its fence has signaled.
    pub(super) fn finish_pending_slice(&mut self, shared: &mut SharedRife) {
        self.retained_gpu.clear();
        let Some(kind) = self.pending_slice.take() else {
            return;
        };
        match kind {
            PendingSliceKind::PrimeA { a_id } => {
                shared.rife.confirm(self.generation);
                self.primed_id = Some(a_id);
                self.stage = PairStage::Idle;
            }
            PendingSliceKind::Detect {
                pair,
                bundled_anchor,
            } => {
                shared.rife.confirm(self.generation);
                if self.active_pair() != Some(pair) {
                    return;
                }
                let [gw, gh] = self.active_coarse_size;
                let [iw, ih] = self.active_internal_size;
                let cells_len = (gw as usize) * (gh as usize);
                if let Some(coarse) = &self.coarse
                    && cells_len > 0
                {
                    let cells = coarse.read_cells(cells_len);
                    self.detector.set_step_ns(self.step_ns);
                    if self.pair_b.as_ref().is_some_and(|b| b.is_cpu) {
                        for _ in 0..skipped_repeats(self.pair_a_ns, self.pair_b_ns, self.step_ns) {
                            self.detector.note_repeat();
                        }
                    }
                    let est = self.detector.detect_pair_scaled(
                        &cells,
                        gw,
                        gh,
                        iw,
                        ih,
                        shared.rife.internal_scale(),
                    );
                    self.last_est = est;
                    self.last_finished_pan = est.is_pan;
                    self.last_pan = Some(PanReport {
                        pair: Some(pair),
                        is_pan: est.is_pan,
                        is_dup: est.is_dup,
                        is_cut: est.is_cut,
                        run: est.run,
                        m_cam: est.m_cam,
                        sigma_bg: est.sigma_bg,
                        h_cam: est.h_cam,
                    });
                    let hold_enabled = self.run_mode != RifeRunMode::Off && rpv_nn::rife_hold();
                    let lock_enabled = match self.run_mode {
                        RifeRunMode::All => self.content != rpv::neural::Content::Film,
                        _ => true,
                    };
                    shared.rife.set_pan_params(RifePanParams {
                        h_cam: if est.is_pan { est.h_cam } else { [0.0; 6] },
                        sigma_bg: if est.is_pan && est.sigma_bg > 0.0 {
                            est.sigma_bg
                        } else {
                            -1.0
                        },
                        var_b_grain: self.var_b_grain,
                        hold_enabled,
                        lock_enabled,
                    });
                    if est.is_dup {
                        self.record_dup(pair.1);
                        // `cache.newest` holds duplicate `B ≈ A`, so keeping `primed_id = Some(pair.0)` pairs cleanly with the next distinct frame `C`.
                        self.primed_id = Some(pair.0);
                        self.pair_b = None;
                        self.stage = PairStage::Idle;
                        self.half1_done = None;
                        self.half1_gen = self.half1_gen.wrapping_add(1);
                    } else {
                        self.primed_id = Some(pair.1);
                        let admit = match self.run_mode {
                            RifeRunMode::All => !est.is_cut && !est.is_dup,
                            RifeRunMode::Camera => est.is_pan,
                            _ => false,
                        };
                        if admit {
                            self.checked_non_pan_b = None;
                            self.stage = if bundled_anchor {
                                PairStage::Ready
                            } else {
                                PairStage::NeedFinishAnchor
                            };
                        } else {
                            self.checked_non_pan_b = Some(pair.1);
                            self.stage = PairStage::Idle;
                            self.half1_done = None;
                            self.half1_gen = self.half1_gen.wrapping_add(1);
                        }
                    }
                } else {
                    self.stage = PairStage::Idle;
                }
            }
            PendingSliceKind::FinishAnchor { pair } => {
                shared.rife.confirm(self.generation);
                if self.active_pair() == Some(pair) && self.stage == PairStage::FinishingAnchor {
                    self.stage = PairStage::Ready;
                }
            }
            PendingSliceKind::InstantHalf1 { pair, t, half1_gen } => {
                if half1_gen == self.half1_gen
                    && self.active_pair() == Some(pair)
                    && self.stage == PairStage::Ready
                {
                    self.half1_done = Some((pair, t));
                }
            }
        }
    }

    pub(super) fn pan_report(&self) -> Option<PanReport> {
        self.last_pan
    }

    pub(super) fn can_synth_pair(&self, pair: (u64, u64)) -> bool {
        let admitted = match self.run_mode {
            RifeRunMode::All => !self.last_est.is_cut && !self.last_est.is_dup,
            RifeRunMode::Camera => self.last_est.is_pan,
            _ => false,
        };
        self.matches_active_pair(pair) && admitted && self.stage == PairStage::Ready
    }

    /// Ensures `coarse` host buffer matches `rife.coarse_flow_buffer()`.
    pub(super) fn ensure_coarse_buffer(
        &mut self,
        device: &ash::Device,
        rife: &rpv_nn::Rife,
        memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
    ) -> Res<()> {
        let Some((_, bytes)) = rife.coarse_flow_buffer() else {
            return Err("rife missing coarse flow buffer".into());
        };
        if self.coarse.as_ref().is_some_and(|c| c.bytes >= bytes) {
            return Ok(());
        }
        if let Some(mut old) = self.coarse.take() {
            old.destroy(device);
        }
        self.coarse = Some(CoarseReadback::new(device, bytes, memory_type)?);
        Ok(())
    }

    /// Records the copy from `rife.coarse_flow_buffer()` to `self.coarse`.
    pub(super) unsafe fn record_coarse_copy(
        &self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        rife: &rpv_nn::Rife,
    ) -> Res<()> {
        let (src, bytes) = rife
            .coarse_flow_buffer()
            .ok_or("rife missing coarse flow buffer")?;
        let dst = self.coarse.as_ref().ok_or("missing coarse host buffer")?;
        let pre = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
        let post = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        let region = [vk::BufferCopy::default().size(bytes.min(dst.bytes))];
        unsafe {
            device.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&pre));
            device.cmd_copy_buffer(cb, src, dst.buffer, &region);
            device.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&post));
        }
        Ok(())
    }
}

/// Helper to build `PairEp` from a `Frame` (uploads CPU planes into `planar` when needed).
pub(super) unsafe fn resolve_pair_ep(
    device: &ash::Device,
    cb: vk::CommandBuffer,
    planar: &mut RifePlanarPool,
    protect: [Option<u64>; 2],
    frame: &Frame,
    memory_type: impl Fn(u32, vk::MemoryPropertyFlags) -> Res<u32>,
) -> Res<PairEp> {
    let spec = frame_spec(frame);
    match frame {
        Frame::Gpu(g) => Ok(PairEp {
            id: g.identity(),
            spec,
            views: [g.luma, g.chroma, g.chroma],
            layout: vk::ImageLayout::GENERAL,
            is_cpu: false,
            gpu: Some(g.clone()),
        }),
        Frame::Cpu(c) => {
            let views = unsafe { planar.upload(device, cb, c, spec, protect, memory_type)? };
            Ok(PairEp {
                id: c.identity(),
                spec,
                views,
                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                is_cpu: true,
                gpu: None,
            })
        }
    }
}

/// Helper to build `RifeYuvTarget` from two resolved pair endpoints.
pub(super) fn yuv_target_from_pair(a: &PairEp, b: Option<&PairEp>, dst_ten: bool) -> RifeYuvTarget {
    let (planes1, layout1, has_b) = match b {
        Some(b) => (b.views, b.layout, true),
        None => (a.views, a.layout, false),
    };
    RifeYuvTarget {
        planes0: a.views,
        planes1,
        plane_count: a.spec.plane_count,
        extent: a.spec.extent,
        layout0: a.layout,
        layout1,
        chroma: a.spec.chroma,
        src_bit_depth: a.spec.bit_depth,
        src_high_aligned: a.spec.high_aligned,
        dst_ten,
        crop: a.spec.crop,
        has_b,
    }
}

/// Helper to build `RifeCanvasTarget` for post-restoration `SavedCanvas` synthesis.
#[allow(clippy::too_many_arguments)]
pub(super) fn canvas_target(
    view_a: vk::ImageView,
    view_b: vk::ImageView,
    dst_view: vk::ImageView,
    fp16: bool,
    canvas: [u32; 2],
    origin: [u32; 2],
    output: [u32; 2],
    black_nits: f32,
    peak_nits: f32,
    has_b: bool,
) -> RifeCanvasTarget {
    RifeCanvasTarget {
        canvas0: view_a,
        canvas1: view_b,
        target: dst_view,
        layout0: vk::ImageLayout::GENERAL,
        layout1: vk::ImageLayout::GENERAL,
        target_layout: vk::ImageLayout::GENERAL,
        fp16,
        canvas,
        origin,
        output,
        black_nits,
        peak_nits,
        has_b,
    }
}

/// Decides whether `Mode::Camera` can use `SharedRife` on this hardware configuration.
pub(super) fn camera_rife_supported(quality_int8: bool) -> bool {
    quality_int8
}

/// Repeated pictures that `resolve_distinct_pair` left out between the two of a CPU-decoded pair (the
/// detector never sees them; four fill its history).
fn skipped_repeats(a_ns: Option<i64>, b_ns: Option<i64>, step_ns: i64) -> i64 {
    match (a_ns, b_ns) {
        (Some(a), Some(b)) if step_ns > 0 => ((b - a + step_ns / 2) / step_ns - 1).clamp(0, 4),
        _ => 0,
    }
}

/// Returns `true` if `pair` should be handed over to `(B, C)` on the post-present slice.
pub(super) fn should_handover(
    is_pan: bool,
    t_ns: i64,
    interval_ns: u64,
    b_ns: i64,
    stride: u8,
    built_ago: Option<u64>,
    nearest: bool,
) -> bool {
    if !is_pan {
        return true;
    }
    let switch_ns = if nearest {
        b_ns.saturating_sub((interval_ns / 2) as i64)
    } else {
        b_ns
    };
    // Never while a refresh of (A, B) is still to come: without the pair's features it would show
    // A itself and jump the pan back.
    let steps_to_next_synth = i64::from(
        stride
            .saturating_sub(built_ago.unwrap_or(0).min(255) as u8)
            .max(1),
    );
    t_ns.saturating_add(steps_to_next_synth.saturating_mul(interval_ns as i64)) >= switch_ns
}

/// Helper to read `RPV_NN_NO_COOP` for initial `Stride-2` floor.
pub(super) fn no_coop_mode(quality_coop: bool) -> bool {
    !quality_coop || rpv_nn::coop_disabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_repeats_come_from_the_span_of_the_pair() {
        let step = 41_708_333;
        let span = |n: i64| skipped_repeats(Some(7), Some(7 + n * step + 900_000), step);
        assert_eq!([span(1), span(2), span(3), span(40)], [0, 1, 2, 4]);
        assert_eq!(skipped_repeats(Some(0), Some(3 * step), 0), 0);
        assert_eq!(skipped_repeats(None, Some(3 * step), step), 0);
    }

    #[test]
    fn should_handover_when_not_pan_or_last_refresh() {
        assert!(should_handover(
            false, 0, 6_000_000, 41_700_000, 1, None, true
        ));
        // Stride 1 hands over only once no refresh of (A, B) is left: exact pacing switches at b_ns...
        assert!(!should_handover(
            true, 35_000_000, 6_000_000, 41_700_000, 1, None, false
        ));
        assert!(should_handover(
            true, 36_000_000, 6_000_000, 41_700_000, 1, None, false
        ));
        // ...and nearest pacing at b_ns - interval/2 (38.7 ms).
        for (t_ns, done) in [(27_000_000, false), (32_000_000, false), (33_000_000, true)] {
            let got = should_handover(true, t_ns, 6_000_000, 41_700_000, 1, Some(0), true);
            assert_eq!(got, done, "{t_ns}");
        }
        // Stride 2 with built_ago=0 hands over early since next synth is 2 refreshes away (12 ms).
        assert!(!should_handover(
            true,
            26_000_000,
            6_000_000,
            41_700_000,
            2,
            Some(0),
            true
        ));
        assert!(should_handover(
            true,
            27_000_000,
            6_000_000,
            41_700_000,
            2,
            Some(0),
            true
        ));
        // Stride 2 with built_ago=1 only waits 1 refresh.
        assert!(!should_handover(
            true,
            32_000_000,
            6_000_000,
            41_700_000,
            2,
            Some(1),
            true
        ));
    }

    #[test]
    fn plane_dims_cover_all_chroma_layouts() {
        assert_eq!(
            plane_dims(ChromaLayout::Planar420, [1920, 1080]),
            [[1920, 1080], [960, 540], [960, 540]]
        );
        assert_eq!(
            plane_dims(ChromaLayout::Planar422, [1920, 1080]),
            [[1920, 1080], [960, 1080], [960, 1080]]
        );
        assert_eq!(
            plane_dims(ChromaLayout::Planar440, [1920, 1080]),
            [[1920, 1080], [1920, 540], [1920, 540]]
        );
        assert_eq!(
            plane_dims(ChromaLayout::Planar444, [1920, 1080]),
            [[1920, 1080], [1920, 1080], [1920, 1080]]
        );
        assert_eq!(
            plane_dims(ChromaLayout::Gbr, [1920, 1080]),
            [[1920, 1080], [1920, 1080], [1920, 1080]]
        );
    }

    #[test]
    fn checked_non_pan_b_suppresses_dup_hold_re_detection() {
        let cr = CameraRife {
            checked_non_pan_b: Some(40),
            ..CameraRife::default()
        };
        // Same distinct target frame B=40 across held duplicates A1=10, A2=20, A3=30.
        assert_eq!(cr.checked_non_pan_b, Some(40));
        assert_ne!(cr.checked_non_pan_b, Some(50));
    }

    #[test]
    fn matches_active_pair_accepts_recorded_dup_source_only() {
        let dummy_ep = |id: u64| PairEp {
            id,
            views: [vk::ImageView::null(); 3],
            layout: vk::ImageLayout::GENERAL,
            spec: RifeSrcSpec {
                extent: [1920, 1080],
                crop: [0, 0],
                chroma: ChromaLayout::Planar420,
                plane_count: 3,
                bit_depth: 8,
                high_aligned: false,
                transfer: Transfer::Sdr,
                matrix: ColorMatrix::Bt709,
                full_range: false,
            },
            is_cpu: false,
            gpu: None,
        };
        let mut cr = CameraRife {
            pair_a: Some(dummy_ep(10)),
            pair_b: Some(dummy_ep(40)),
            ..CameraRife::default()
        };
        cr.record_dup(20);
        assert!(cr.matches_active_pair((10, 40)));
        assert!(cr.matches_active_pair((20, 40)));
        assert!(!cr.matches_active_pair((30, 40)));
        assert!(!cr.matches_active_pair((20, 50)));
    }

    #[test]
    fn can_synth_pair_requires_ready_stage() {
        let dummy_ep = |id: u64| PairEp {
            id,
            views: [vk::ImageView::null(); 3],
            layout: vk::ImageLayout::GENERAL,
            spec: RifeSrcSpec {
                extent: [1920, 1080],
                crop: [0, 0],
                chroma: ChromaLayout::Planar420,
                plane_count: 3,
                bit_depth: 8,
                high_aligned: false,
                transfer: Transfer::Sdr,
                matrix: ColorMatrix::Bt709,
                full_range: false,
            },
            is_cpu: false,
            gpu: None,
        };
        let mut cr = CameraRife {
            run_mode: RifeRunMode::Camera,
            pair_a: Some(dummy_ep(10)),
            pair_b: Some(dummy_ep(20)),
            ..CameraRife::default()
        };
        cr.last_est.is_pan = true;
        cr.stage = PairStage::NeedFinishAnchor;
        assert!(!cr.can_synth_pair((10, 20)));
        cr.stage = PairStage::FinishingAnchor;
        assert!(!cr.can_synth_pair((10, 20)));
        cr.stage = PairStage::Ready;
        assert!(cr.can_synth_pair((10, 20)));
    }

    #[test]
    fn dup_hold_preserves_pan_report_and_a_ns() {
        let dummy_ep = |id: u64| PairEp {
            id,
            views: [vk::ImageView::null(); 3],
            layout: vk::ImageLayout::GENERAL,
            spec: RifeSrcSpec {
                extent: [1920, 1080],
                crop: [0, 0],
                chroma: ChromaLayout::Planar420,
                plane_count: 3,
                bit_depth: 8,
                high_aligned: false,
                transfer: Transfer::Sdr,
                matrix: ColorMatrix::Bt709,
                full_range: false,
            },
            is_cpu: false,
            gpu: None,
        };
        let mut cr = CameraRife {
            pair_a: Some(dummy_ep(10)),
            pair_b: Some(dummy_ep(40)),
            pair_a_ns: Some(1_000_000_000),
            last_pan: Some(PanReport {
                pair: Some((10, 40)),
                is_pan: true,
                is_dup: false,
                is_cut: false,
                run: 4,
                m_cam: 6.0,
                sigma_bg: 1.5,
                h_cam: [0.0, 0.0, 6.0, 0.0, 0.0, 0.0],
            }),
            stage: PairStage::Ready,
            ..CameraRife::default()
        };
        cr.last_est.is_pan = true;
        cr.record_dup(20);
        cr.record_dup(30);
        // Duplicate A2=20 and A3=30 match (A1=10, B1=40) and preserve A1's timestamp.
        assert!(cr.pan_report_matches((20, 40)).is_some_and(|r| r.is_pan));
        assert!(cr.pan_report_matches((30, 40)).is_some_and(|r| r.is_pan));
        assert!(cr.pan_report_matches((30, 50)).is_none());
        assert_eq!(cr.canonical_pair((20, 40)), (10, 40));
        assert_eq!(cr.canonical_a_ns((20, 40), 1_041_708_000), 1_000_000_000);
        assert_eq!(cr.canonical_a_ns((30, 40), 1_083_416_000), 1_000_000_000);
    }

    #[test]
    fn scaled_estimates_anchor_at_1080p_and_scale_across_resolutions() {
        assert_eq!(scaled_detect_slice_ns([0, 0], [0, 0]), 2_200_000);
        assert_eq!(scaled_half1_est_ns([0, 0]), 900_000);
        assert_eq!(
            scaled_detect_slice_ns([1920, 1080], [1920, 1080]),
            2_200_000
        );
        assert_eq!(scaled_half1_est_ns([1920, 1080]), 900_000);
        // 480p (scale=1): well below 1080p anchor and below the old 400 us half1 floor.
        let s480 = scaled_detect_slice_ns([854, 480], [854, 480]);
        let h480 = scaled_half1_est_ns([854, 480]);
        assert!((680_000..750_000).contains(&s480), "s480={s480}");
        assert!((280_000..320_000).contains(&h480), "h480={h480}");
        // 720p (scale=1)
        let s720 = scaled_detect_slice_ns([1280, 720], [1280, 720]);
        let h720 = scaled_half1_est_ns([1280, 720]);
        assert!((1_150_000..1_200_000).contains(&s720), "s720={s720}");
        assert!((470_000..500_000).contains(&h720), "h720={h720}");
        // 1440p (scale=2 -> 1280x720 internal)
        let s1440 = scaled_detect_slice_ns([2560, 1440], [1280, 720]);
        assert!(s1440 > s720 && s1440 < 1_300_000, "s1440={s1440}");
        // 4K (scale=2 -> 1920x1080 internal)
        assert_eq!(
            scaled_detect_slice_ns([3840, 2160], [1920, 1080]),
            2_600_000
        );
        assert_eq!(scaled_half1_est_ns([1920, 1080]), 900_000);
    }
}
