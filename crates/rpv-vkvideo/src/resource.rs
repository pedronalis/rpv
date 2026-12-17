use crate::{DeviceContext, vk_error};
use ash::{vk, vk::TaggedStructure};
use rpv_core::{Error, Result};
use std::sync::Arc;

/// Bounded pool of reusable GPU buffers keyed by byte capacity.
pub(crate) struct SizedPool<T> {
    idle: Vec<T>,
    max_idle: usize,
}

impl<T> SizedPool<T> {
    pub fn new(max_idle: usize) -> Self {
        Self {
            idle: Vec::with_capacity(max_idle),
            max_idle,
        }
    }

    pub fn take_or_create(
        &mut self,
        required: u64,
        capacity: impl Fn(&T) -> u64,
        create: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let best = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, b)| capacity(b) >= required)
            .min_by_key(|(_, b)| capacity(b))
            .map(|(i, _)| i);
        if let Some(i) = best {
            return Ok(self.idle.swap_remove(i));
        }
        if let Some((smallest, _)) = self
            .idle
            .iter()
            .enumerate()
            .min_by_key(|(_, b)| capacity(b))
        {
            self.idle.swap_remove(smallest);
        }
        create()
    }

    pub fn recycle(&mut self, item: T, capacity: impl Fn(&T) -> u64) {
        if self.max_idle == 0 {
            return;
        }
        if self.idle.len() < self.max_idle {
            self.idle.push(item);
            return;
        }
        if let Some((smallest, _)) = self
            .idle
            .iter()
            .enumerate()
            .min_by_key(|(_, b)| capacity(b))
            && capacity(&item) > capacity(&self.idle[smallest])
        {
            self.idle[smallest] = item;
        }
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::*;

    #[test]
    fn completed_bitstream_reuses_capacity_and_grows_only_when_needed() {
        let mut pool = SizedPool::new(4);
        let mut allocations = 0;
        for required in [4096, 1024, 4096, 8192, 2048] {
            let allocation = pool
                .take_or_create(
                    required,
                    |b| *b,
                    || {
                        allocations += 1;
                        Ok(required)
                    },
                )
                .unwrap();
            assert!(allocation >= required);
            pool.recycle(allocation, |b| *b);
        }
        assert_eq!(
            allocations, 2,
            "completed allocations must survive smaller packets"
        );
    }

    #[test]
    fn sized_pool_caps_idle_count_and_keeps_largest_buffers() {
        let mut pool = SizedPool::new(4);
        for cap in [256u64, 512, 1024, 2048, 4096] {
            pool.recycle(cap, |b| *b);
        }
        assert_eq!(pool.idle.len(), 4);
        assert!(!pool.idle.contains(&256));
        let mut allocs = 0;
        let got = pool
            .take_or_create(
                1000,
                |b| *b,
                || {
                    allocs += 1;
                    Ok(1000)
                },
            )
            .unwrap();
        assert_eq!(got, 1024);
        assert_eq!(allocs, 0);
        // Oversized request evicts smallest undersized entry before allocating.
        let big = pool
            .take_or_create(
                16384,
                |b| *b,
                || {
                    allocs += 1;
                    Ok(16384)
                },
            )
            .unwrap();
        assert_eq!(big, 16384);
        assert_eq!(allocs, 1);
        assert_eq!(pool.idle.len(), 2);
        assert!(!pool.idle.contains(&512));
    }
}

pub(crate) fn memory_type(
    ctx: &DeviceContext,
    bits: u32,
    flags: vk::MemoryPropertyFlags,
) -> Result<u32> {
    preferred_memory_type(ctx, bits, flags, vk::MemoryPropertyFlags::empty())
}
fn preferred_memory_type(
    ctx: &DeviceContext,
    bits: u32,
    required: vk::MemoryPropertyFlags,
    preferred: vk::MemoryPropertyFlags,
) -> Result<u32> {
    let properties = unsafe { ctx.instance.get_physical_device_memory_properties(ctx.pdev) };
    select_memory_type(&properties, bits, required, preferred)
        .ok_or_else(|| Error::Unsupported(format!("no Vulkan memory for {required:?}")))
}
fn select_memory_type(
    p: &vk::PhysicalDeviceMemoryProperties,
    bits: u32,
    required: vk::MemoryPropertyFlags,
    preferred: vk::MemoryPropertyFlags,
) -> Option<u32> {
    let find = |flags| {
        (0..p.memory_type_count).find(|&i| {
            bits & (1 << i) != 0 && p.memory_types[i as usize].property_flags.contains(flags)
        })
    };
    find(required | preferred).or_else(|| find(required))
}
pub(crate) struct Buffer {
    pub ctx: Arc<DeviceContext>,
    pub handle: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub size: u64,
    mapped: *mut u8,
}
// SAFETY: `mapped` points exclusively to this buffer's host-visible Vulkan allocation and is
// dereferenced only while `Buffer` is live, synchronized by the owning decoder/queue.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}
impl Buffer {
    pub fn new(
        ctx: &Arc<DeviceContext>,
        size: u64,
        usage: vk::BufferUsageFlags,
        profile: Option<&vk::VideoProfileInfoKHR<'_>>,
    ) -> Result<Self> {
        Self::allocate(ctx, size, usage, profile, false)
    }
    pub fn device_local(
        ctx: &Arc<DeviceContext>,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<Self> {
        Self::allocate(ctx, size, usage, None, true)
    }
    fn allocate(
        ctx: &Arc<DeviceContext>,
        size: u64,
        usage: vk::BufferUsageFlags,
        profile: Option<&vk::VideoProfileInfoKHR<'_>>,
        local: bool,
    ) -> Result<Self> {
        let profiles = profile.map(|p| [*p]);
        let mut list = vk::VideoProfileListInfoKHR::default();
        if let Some(p) = &profiles {
            list = list.profiles(p);
        }
        let mut info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        if profile.is_some() {
            info = info.push(&mut list);
        }
        let mut b = Self {
            ctx: ctx.clone(),
            handle: unsafe { ctx.device.create_buffer(&info, None) }.map_err(vk_error)?,
            memory: vk::DeviceMemory::null(),
            size,
            mapped: std::ptr::null_mut(),
        };
        let req = unsafe { ctx.device.get_buffer_memory_requirements(b.handle) };
        b.memory = unsafe {
            ctx.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(preferred_memory_type(
                        ctx,
                        req.memory_type_bits,
                        if local {
                            vk::MemoryPropertyFlags::DEVICE_LOCAL
                        } else {
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT
                        },
                        if !local && usage.contains(vk::BufferUsageFlags::TRANSFER_DST) {
                            vk::MemoryPropertyFlags::HOST_CACHED
                        } else {
                            vk::MemoryPropertyFlags::empty()
                        },
                    )?),
                None,
            )
        }
        .map_err(vk_error)?;
        unsafe { ctx.device.bind_buffer_memory(b.handle, b.memory, 0) }.map_err(vk_error)?;
        if !local {
            b.mapped = unsafe {
                ctx.device
                    .map_memory(b.memory, 0, b.size, vk::MemoryMapFlags::empty())
            }
            .map_err(vk_error)?
            .cast::<u8>();
        }
        Ok(b)
    }
    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.write_padded(data, data.len().next_multiple_of(256))
    }
    /// Copies `data` and zeroes trailing bytes up to `padded_len` (clamped to buffer capacity) so
    /// pooled buffers reused with larger driver alignment ranges never expose stale payload bytes.
    pub fn write_padded(&self, data: &[u8], padded_len: usize) -> Result<()> {
        if data.len() as u64 > self.size {
            return Err(Error::Invalid("bitstream exceeds buffer".into()));
        }
        let tail_end = padded_tail_end(data.len(), padded_len, self.size as usize);
        if !self.mapped.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), self.mapped, data.len());
                if tail_end > data.len() {
                    std::ptr::write_bytes(self.mapped.add(data.len()), 0, tail_end - data.len());
                }
            }
            return Ok(());
        }
        unsafe {
            let p = self
                .ctx
                .device
                .map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty())
                .map_err(vk_error)? as *mut u8;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            if tail_end > data.len() {
                std::ptr::write_bytes(p.add(data.len()), 0, tail_end - data.len());
            }
            self.ctx.device.unmap_memory(self.memory);
        }
        Ok(())
    }
    pub fn as_slice(&self) -> Option<&[u8]> {
        (!self.mapped.is_null()).then(|| unsafe {
            std::slice::from_raw_parts(self.mapped as *const u8, self.size as usize)
        })
    }
    pub fn as_mut_slice(&mut self) -> Option<&mut [u8]> {
        (!self.mapped.is_null())
            .then(|| unsafe { std::slice::from_raw_parts_mut(self.mapped, self.size as usize) })
    }
    pub fn read(&self) -> Result<Vec<u8>> {
        if !self.mapped.is_null() {
            return Ok(unsafe {
                std::slice::from_raw_parts(self.mapped as *const u8, self.size as usize)
            }
            .to_vec());
        }
        unsafe {
            let p = self
                .ctx
                .device
                .map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty())
                .map_err(vk_error)?;
            let bytes = std::slice::from_raw_parts(p as *const u8, self.size as usize).to_vec();
            self.ctx.device.unmap_memory(self.memory);
            Ok(bytes)
        }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            if !self.mapped.is_null() && self.memory != vk::DeviceMemory::null() {
                self.ctx.device.unmap_memory(self.memory);
                self.mapped = std::ptr::null_mut();
            }
            self.ctx.device.destroy_buffer(self.handle, None);
            if self.memory != vk::DeviceMemory::null() {
                self.ctx.device.free_memory(self.memory, None);
            }
        }
    }
}

pub(crate) struct Image {
    pub ctx: Arc<DeviceContext>,
    pub handle: vk::Image,
    _backing: Arc<ImageBacking>,
    pub layer: u32,
    pub view: vk::ImageView,
    pub luma: vk::ImageView,
    pub chroma: vk::ImageView,
    pub luma_storage: vk::ImageView,
    pub chroma_storage: vk::ImageView,
    pub extent: vk::Extent2D,
    pub format: vk::Format,
    pub initialized: std::sync::atomic::AtomicBool,
}
impl Image {
    pub fn plane_formats(format: vk::Format) -> Option<(vk::Format, vk::Format)> {
        match format {
            vk::Format::G8_B8R8_2PLANE_420_UNORM => {
                Some((vk::Format::R8_UNORM, vk::Format::R8G8_UNORM))
            }
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 => {
                Some((vk::Format::R16_UNORM, vk::Format::R16G16_UNORM))
            }
            _ => None,
        }
    }
    pub fn supports_plain_storage(ctx: &DeviceContext, format: vk::Format) -> bool {
        if !ctx.storage16_enabled || std::env::var_os("RPV_AV1_GRAIN_SSBO").is_some() {
            return false;
        }
        let Some((luma_fmt, chroma_fmt)) = Self::plane_formats(format) else {
            return false;
        };
        let luma_ok = unsafe {
            ctx.instance
                .get_physical_device_format_properties(ctx.pdev, luma_fmt)
        }
        .optimal_tiling_features
        .contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
        let chroma_ok = unsafe {
            ctx.instance
                .get_physical_device_format_properties(ctx.pdev, chroma_fmt)
        }
        .optimal_tiling_features
        .contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
        if !luma_ok || !chroma_ok {
            return false;
        }
        let query = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::STORAGE,
            )
            .flags(vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE);
        let mut properties = vk::ImageFormatProperties2::default();
        unsafe {
            ctx.instance
                .get_physical_device_image_format_properties2(ctx.pdev, &query, &mut properties)
                .is_ok()
        }
    }
    pub fn array(
        ctx: &Arc<DeviceContext>,
        extent: vk::Extent2D,
        format: vk::Format,
        profile: &vk::VideoProfileInfoKHR<'_>,
        layers: u32,
    ) -> Result<Vec<Arc<Self>>> {
        Self::create(ctx, extent, format, Some(profile), layers, false)
    }
    pub fn plain(
        ctx: &Arc<DeviceContext>,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Arc<Self>> {
        Ok(Self::create(ctx, extent, format, None, 1, false)?.remove(0))
    }
    pub fn plain_storage(
        ctx: &Arc<DeviceContext>,
        extent: vk::Extent2D,
        format: vk::Format,
    ) -> Result<Arc<Self>> {
        Ok(Self::create(ctx, extent, format, None, 1, true)?.remove(0))
    }
    fn create(
        ctx: &Arc<DeviceContext>,
        extent: vk::Extent2D,
        format: vk::Format,
        profile: Option<&vk::VideoProfileInfoKHR<'_>>,
        layers: u32,
        storage: bool,
    ) -> Result<Vec<Arc<Self>>> {
        let extent = planar_extent(extent, format)?;
        let profiles = profile.map(|p| [*p]);
        let mut list = vk::VideoProfileListInfoKHR::default();
        if let Some(p) = &profiles {
            list = list.profiles(p);
        }
        let families = [ctx.decode.0, ctx.compute_family];
        let flags = vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;
        let usage = vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | if profile.is_some() {
                vk::ImageUsageFlags::VIDEO_DECODE_DPB_KHR
                    | vk::ImageUsageFlags::VIDEO_DECODE_DST_KHR
            } else if storage {
                vk::ImageUsageFlags::STORAGE
            } else {
                vk::ImageUsageFlags::TRANSFER_DST
            };
        let mut query = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .flags(flags);
        if profile.is_some() {
            query = query.push(&mut list);
        }
        let mut properties = vk::ImageFormatProperties2::default();
        unsafe {
            ctx.instance.get_physical_device_image_format_properties2(
                ctx.pdev,
                &query,
                &mut properties,
            )
        }
        .map_err(|e| Error::Unsupported(format!("planar mutable decode image: {e:?}")))?;
        if extent.width > properties.image_format_properties.max_extent.width
            || extent.height > properties.image_format_properties.max_extent.height
            || layers > properties.image_format_properties.max_array_layers
        {
            return Err(Error::Unsupported(
                "decode extent exceeds image limits".into(),
            ));
        }
        let mut info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if profile.is_some() {
            info = info.push(&mut list);
        }
        if families[0] != families[1] {
            info = info
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&families);
        } else {
            info = info.sharing_mode(vk::SharingMode::EXCLUSIVE);
        }
        let mut backing = ImageBacking {
            ctx: ctx.clone(),
            handle: unsafe { ctx.device.create_image(&info, None) }.map_err(vk_error)?,
            memory: vk::DeviceMemory::null(),
        };
        let req = unsafe { ctx.device.get_image_memory_requirements(backing.handle) };
        backing.memory = unsafe {
            ctx.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type(
                        ctx,
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    )?),
                None,
            )
        }
        .map_err(vk_error)?;
        unsafe {
            ctx.device
                .bind_image_memory(backing.handle, backing.memory, 0)
        }
        .map_err(vk_error)?;
        let backing = Arc::new(backing);
        let mut images = Vec::new();
        for layer in 0..layers {
            let mut i = Self {
                ctx: ctx.clone(),
                handle: backing.handle,
                _backing: backing.clone(),
                layer,
                view: vk::ImageView::null(),
                luma: vk::ImageView::null(),
                chroma: vk::ImageView::null(),
                luma_storage: vk::ImageView::null(),
                chroma_storage: vk::ImageView::null(),
                extent,
                format,
                initialized: std::sync::atomic::AtomicBool::new(false),
            };
            if profile.is_some() {
                i.view = i.create_view(
                    format,
                    vk::ImageAspectFlags::COLOR,
                    vk::ImageUsageFlags::VIDEO_DECODE_DPB_KHR
                        | vk::ImageUsageFlags::VIDEO_DECODE_DST_KHR,
                )?;
            }
            let (luma, chroma) = Self::plane_formats(format)
                .ok_or_else(|| Error::Unsupported("unsupported planar format".into()))?;
            i.luma = i.create_view(
                luma,
                vk::ImageAspectFlags::PLANE_0,
                vk::ImageUsageFlags::SAMPLED,
            )?;
            i.chroma = i.create_view(
                chroma,
                vk::ImageAspectFlags::PLANE_1,
                vk::ImageUsageFlags::SAMPLED,
            )?;
            if storage {
                i.luma_storage = i.create_view(
                    luma,
                    vk::ImageAspectFlags::PLANE_0,
                    vk::ImageUsageFlags::STORAGE,
                )?;
                i.chroma_storage = i.create_view(
                    chroma,
                    vk::ImageAspectFlags::PLANE_1,
                    vk::ImageUsageFlags::STORAGE,
                )?;
            }
            images.push(Arc::new(i));
        }
        Ok(images)
    }
    fn create_view(
        &self,
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
        usage: vk::ImageUsageFlags,
    ) -> Result<vk::ImageView> {
        let mut use_info = vk::ImageViewUsageCreateInfo::default().usage(usage);
        unsafe {
            self.ctx.device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(self.handle)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(aspect)
                            .level_count(1)
                            .base_array_layer(self.layer)
                            .layer_count(1),
                    )
                    .push(&mut use_info),
                None,
            )
        }
        .map_err(vk_error)
    }
    pub fn resource(&self) -> vk::VideoPictureResourceInfoKHR<'static> {
        vk::VideoPictureResourceInfoKHR::default()
            .coded_extent(self.extent)
            .image_view_binding(self.view)
    }
}
impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            for v in [
                self.chroma_storage,
                self.luma_storage,
                self.chroma,
                self.luma,
                self.view,
            ] {
                if v != vk::ImageView::null() {
                    self.ctx.device.destroy_image_view(v, None);
                }
            }
        }
    }
}

struct ImageBacking {
    ctx: Arc<DeviceContext>,
    handle: vk::Image,
    memory: vk::DeviceMemory,
}
impl Drop for ImageBacking {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_image(self.handle, None);
            if self.memory != vk::DeviceMemory::null() {
                self.ctx.device.free_memory(self.memory, None);
            }
        }
    }
}

pub(crate) struct Timeline {
    pub ctx: Arc<DeviceContext>,
    pub handle: vk::Semaphore,
}
impl Timeline {
    pub fn new(ctx: &Arc<DeviceContext>) -> Result<Arc<Self>> {
        let mut ty =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let handle = unsafe {
            ctx.device
                .create_semaphore(&vk::SemaphoreCreateInfo::default().push(&mut ty), None)
        }
        .map_err(vk_error)?;
        Ok(Arc::new(Self {
            ctx: ctx.clone(),
            handle,
        }))
    }
    pub fn wait(&self, value: u64) -> Result<()> {
        let sems = [self.handle];
        let values = [value];
        unsafe {
            self.ctx.device.wait_semaphores(
                &vk::SemaphoreWaitInfo::default()
                    .semaphores(&sems)
                    .values(&values),
                30_000_000_000,
            )
        }
        .map_err(vk_error)
    }
}
impl Drop for Timeline {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_semaphore(self.handle, None);
        }
    }
}

pub(crate) struct CommandPool {
    pub ctx: Arc<DeviceContext>,
    pub handle: vk::CommandPool,
}
impl CommandPool {
    pub fn new(ctx: &Arc<DeviceContext>, family: u32) -> Result<Self> {
        let handle = unsafe {
            ctx.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
        }
        .map_err(vk_error)?;
        Ok(Self {
            ctx: ctx.clone(),
            handle,
        })
    }
    pub fn allocate(&self, n: u32) -> Result<Vec<vk::CommandBuffer>> {
        unsafe {
            self.ctx.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.handle)
                    .command_buffer_count(n),
            )
        }
        .map_err(vk_error)
    }
}
impl Drop for CommandPool {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_command_pool(self.handle, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readback_prefers_cached_coherent_host_memory_without_violating_the_mask() {
        let required =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let cached = vk::MemoryPropertyFlags::HOST_CACHED;
        let mut p = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 2,
            ..Default::default()
        };
        p.memory_types[0].property_flags = required;
        p.memory_types[1].property_flags = required | cached;
        assert_eq!(select_memory_type(&p, 3, required, cached), Some(1));
        assert_eq!(select_memory_type(&p, 1, required, cached), Some(0));
        assert_eq!(select_memory_type(&p, 2, required, cached), Some(1));
        assert_eq!(select_memory_type(&p, 0, required, cached), None);
        assert_eq!(
            select_memory_type(&p, 3, required, vk::MemoryPropertyFlags::empty()),
            Some(0)
        );
    }
}

fn padded_tail_end(data_len: usize, padded_len: usize, capacity: usize) -> usize {
    padded_len.max(data_len).min(capacity)
}

pub(crate) fn planar_extent(extent: vk::Extent2D, format: vk::Format) -> Result<vk::Extent2D> {
    if extent.width == 0 || extent.height == 0 {
        return Err(Error::Invalid("zero image extent".into()));
    }
    if matches!(
        format,
        vk::Format::G8_B8R8_2PLANE_420_UNORM
            | vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
    ) {
        let even = |v: u32| {
            v.checked_add(v & 1)
                .ok_or_else(|| Error::Invalid("planar image extent overflow".into()))
        };
        Ok(vk::Extent2D {
            width: even(extent.width)?,
            height: even(extent.height)?,
        })
    } else {
        Ok(extent)
    }
}
#[cfg(test)]
mod planar_tests {
    use super::*;
    #[test]
    fn odd_420_allocations_cover_the_last_chroma_sample_without_changing_crop() {
        for format in [
            vk::Format::G8_B8R8_2PLANE_420_UNORM,
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
        ] {
            let r = planar_extent(
                vk::Extent2D {
                    width: 1919,
                    height: 817,
                },
                format,
            )
            .unwrap();
            assert_eq!(
                r,
                vk::Extent2D {
                    width: 1920,
                    height: 818
                }
            );
        }
    }
    #[test]
    fn padded_tail_end_covers_driver_alignment_past_256() {
        assert_eq!(padded_tail_end(300, 512, 262_144), 512);
        assert_eq!(padded_tail_end(300, 4096, 262_144), 4096);
        assert_eq!(padded_tail_end(4096, 4096, 262_144), 4096);
        assert_eq!(padded_tail_end(500, 4096, 1024), 1024);
    }
}
