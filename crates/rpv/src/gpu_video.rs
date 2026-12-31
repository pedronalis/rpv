use super::*;
use rpv::planar::UploadLayout;
use rpv::playback::Frame;

pub(super) struct Buffer {
    pub(super) handle: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
    pub(super) size: u64,
}
pub(super) struct VideoGpu {
    picture: Option<(u64, bool)>,
    composition: Option<Composition>,
    upload: Option<PlanarGpu>,
    latest: Option<rpv_vkvideo::GpuFrame>,
    retained: [Option<rpv_vkvideo::GpuFrame>; FRAMES_IN_FLIGHT],
    bound_views: [Option<([vk::ImageView; 3], vk::ImageLayout)>; FRAMES_IN_FLIGHT],
    output: Buffer,
    image: vk::Image,
    memory: vk::DeviceMemory,
    pipeline: vk::Pipeline,
    /// Draws the picture moved by the camera lock (`video.wgsl`, `scaled`).
    scaled: vk::Pipeline,
    /// Linear-light temporal oversample blend (`video.wgsl`, `steady_blend`).
    steady_blend: vk::Pipeline,
    steady_a: Option<Buffer>,
    steady_a_id: Option<u64>,
    layout: vk::PipelineLayout,
    descriptor_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    sets: [vk::DescriptorSet; FRAMES_IN_FLIGHT],
    pub(super) width: u32,
    pub(super) height: u32,
    /// Shape the container declares for these pictures (see `rpv::display_shape`).
    pub(super) shape: Option<[u32; 2]>,
    /// Clockwise display rotation in degrees (0, 90, 180, or 270).
    pub(super) rotation: u16,
}
impl VideoGpu {
    pub(super) fn rendered_canvas(&self) -> Option<(vk::Image, vk::Format, [u32; 2])> {
        self.composition
            .as_ref()
            .filter(|c| c.visible.is_some())
            .map(|c| (c.image, c.format, [c.extent.width, c.extent.height]))
    }
}
struct PlanarGpu {
    images: [vk::Image; 3],
    memories: [vk::DeviceMemory; 3],
    views: [vk::ImageView; 3],
    staging: [Buffer; FRAMES_IN_FLIGHT],
    mapped: [*mut u8; FRAMES_IN_FLIGHT],
    widths: [u32; 3],
    heights: [u32; 3],
    depth: u32,
    top: bool,
    gbr: bool,
}

struct Composition {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    extent: vk::Extent2D,
    format: vk::Format,
    visible: Option<bool>,
    /// The lock shift it was drawn with.
    shift: Option<[f32; 2]>,
    /// Bit pattern of the oversample blend weight last composited (`0` when unblended).
    steady_weight: u32,
    /// The picture moved by the camera lock, drawn at the display rectangle before its 1:1 blit
    /// (a blit moves only by whole pixels).
    shifted: Option<Shifted>,
}
struct Shifted {
    buffer: Buffer,
    image: vk::Image,
    memory: vk::DeviceMemory,
}

// Interpolated pictures can share a PTS. CPU pictures and their GPU copies share
// an identity, but switching between them requires different bindings and waits.
fn needs_upload(cached: Option<(u64, bool)>, picture: (u64, bool), reset: bool) -> bool {
    reset || cached != Some(picture)
}

fn needs_composition(new_frame: bool, dirty: bool, visible: bool, cached: Option<bool>) -> bool {
    new_frame || dirty || cached != Some(visible)
}
/// The `scaled` pipeline's push constants after the conversion's twelve words.
const PARAMS: usize = 20;

impl Gpu {
    fn create_composition(&self) -> Res<Composition> {
        let extent = self.sc.extent;
        let format = self.sc.format;
        unsafe {
            let image = self.device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: extent.width,
                        height: extent.height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST
                            | vk::ImageUsageFlags::COLOR_ATTACHMENT,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = self.device.get_image_memory_requirements(image);
            let memory = match (|| -> Res<vk::DeviceMemory> {
                Ok(self.device.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(self.memory_type(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        )?),
                    None,
                )?)
            })() {
                Ok(memory) => memory,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    return Err(e);
                }
            };
            let view = (|| -> Res<vk::ImageView> {
                self.device.bind_image_memory(image, memory, 0)?;
                Ok(self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(COLOR_RANGE),
                    None,
                )?)
            })();
            let view = match view {
                Ok(view) => view,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    self.device.free_memory(memory, None);
                    return Err(e);
                }
            };
            Ok(Composition {
                image,
                memory,
                view,
                extent,
                format,
                visible: None,
                shift: None,
                steady_weight: 0,
                shifted: None,
            })
        }
    }

    fn destroy_composition(&self, c: Composition) {
        unsafe {
            self.device.destroy_image_view(c.view, None);
            self.device.destroy_image(c.image, None);
            self.device.free_memory(c.memory, None);
            if let Some(s) = c.shifted {
                self.device.destroy_image(s.image, None);
                self.device.free_memory(s.memory, None);
                self.device.destroy_buffer(s.buffer.handle, None);
                self.device.free_memory(s.buffer.memory, None);
            }
        }
    }
    /// A device image of 8-bit BGRA pictures that transfers copy into and blit from.
    fn transfer_image(&self, width: u32, height: u32) -> Res<(vk::Image, vk::DeviceMemory)> {
        unsafe {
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
            let memory = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .and_then(|kind| {
                    Ok(self.device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(kind),
                        None,
                    )?)
                });
            let memory = match memory {
                Ok(memory) => memory,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    return Err(e);
                }
            };
            if let Err(e) = self.device.bind_image_memory(image, memory, 0) {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
                return Err(e.into());
            }
            Ok((image, memory))
        }
    }
    /// The composition's room for the picture moved by the camera lock, bound as `scaled_pixels`.
    fn create_shifted(&self, v: &VideoGpu, extent: vk::Extent2D) -> Res<Shifted> {
        let size = u64::from(extent.width) * u64::from(extent.height) * 4;
        let buffer = self.buffer_in(
            size,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        let (image, memory) = match self.transfer_image(extent.width, extent.height) {
            Ok(made) => made,
            Err(e) => unsafe {
                self.device.destroy_buffer(buffer.handle, None);
                self.device.free_memory(buffer.memory, None);
                return Err(e);
            },
        };
        let info = [vk::DescriptorBufferInfo {
            buffer: buffer.handle,
            offset: 0,
            range: size,
        }];
        let writes: [vk::WriteDescriptorSet<'_>; FRAMES_IN_FLIGHT] = std::array::from_fn(|i| {
            vk::WriteDescriptorSet::default()
                .dst_set(v.sets[i])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&info)
        });
        unsafe {
            self.device.update_descriptor_sets(&writes, &[]);
        }
        Ok(Shifted {
            buffer,
            image,
            memory,
        })
    }
    pub(super) fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Res<u32> {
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
        self.buffer_in(
            size,
            usage,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
    }

    fn buffer_in(
        &self,
        size: u64,
        usage: vk::BufferUsageFlags,
        flags: vk::MemoryPropertyFlags,
    ) -> Res<Buffer> {
        super::resources::buffer(&self.device, size, usage, |bits| {
            self.memory_type(bits, flags)
        })
    }
}

/// RAII guard for [`create_video_on`]: destroys every Vulkan handle allocated so far if any
/// subsequent step fails, preventing handle and VRAM leaks on partial creation errors.
struct VideoBuildGuard<'a> {
    device: &'a ash::Device,
    output: Option<Buffer>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    descriptor_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    shader: vk::ShaderModule,
    scaled_shader: vk::ShaderModule,
    steady_shader: vk::ShaderModule,
    pipeline: vk::Pipeline,
    scaled: vk::Pipeline,
    steady_blend: vk::Pipeline,
    pool: vk::DescriptorPool,
}

impl<'a> VideoBuildGuard<'a> {
    fn new(device: &'a ash::Device, output: Buffer) -> Self {
        Self {
            device,
            output: Some(output),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            shader: vk::ShaderModule::null(),
            scaled_shader: vk::ShaderModule::null(),
            steady_shader: vk::ShaderModule::null(),
            pipeline: vk::Pipeline::null(),
            scaled: vk::Pipeline::null(),
            steady_blend: vk::Pipeline::null(),
            pool: vk::DescriptorPool::null(),
        }
    }

    fn finish(
        mut self,
        sets: [vk::DescriptorSet; FRAMES_IN_FLIGHT],
        width: u32,
        height: u32,
    ) -> VideoGpu {
        let output = self.output.take().expect("video output buffer present");
        let video = VideoGpu {
            picture: None,
            composition: None,
            upload: None,
            latest: None,
            retained: std::array::from_fn(|_| None),
            bound_views: [None; FRAMES_IN_FLIGHT],
            output,
            image: std::mem::replace(&mut self.image, vk::Image::null()),
            memory: std::mem::replace(&mut self.memory, vk::DeviceMemory::null()),
            pipeline: std::mem::replace(&mut self.pipeline, vk::Pipeline::null()),
            scaled: std::mem::replace(&mut self.scaled, vk::Pipeline::null()),
            steady_blend: std::mem::replace(&mut self.steady_blend, vk::Pipeline::null()),
            steady_a: None,
            steady_a_id: None,
            layout: std::mem::replace(&mut self.layout, vk::PipelineLayout::null()),
            descriptor_layout: std::mem::replace(
                &mut self.descriptor_layout,
                vk::DescriptorSetLayout::null(),
            ),
            pool: std::mem::replace(&mut self.pool, vk::DescriptorPool::null()),
            sets,
            width,
            height,
            shape: None,
            rotation: 0,
        };
        // Destroy temporary shader modules via Drop of the disarmed guard.
        video
    }
}

impl Drop for VideoBuildGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.shader != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.shader, None);
            }
            if self.scaled_shader != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.scaled_shader, None);
            }
            if self.steady_shader != vk::ShaderModule::null() {
                self.device.destroy_shader_module(self.steady_shader, None);
            }
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if self.scaled != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.scaled, None);
            }
            if self.steady_blend != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.steady_blend, None);
            }
            if self.pool != vk::DescriptorPool::null() {
                self.device.destroy_descriptor_pool(self.pool, None);
            }
            if self.layout != vk::PipelineLayout::null() {
                self.device.destroy_pipeline_layout(self.layout, None);
            }
            if self.descriptor_layout != vk::DescriptorSetLayout::null() {
                self.device
                    .destroy_descriptor_set_layout(self.descriptor_layout, None);
            }
            if self.image != vk::Image::null() {
                self.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
            if let Some(output) = self.output.take() {
                self.device.destroy_buffer(output.handle, None);
                self.device.free_memory(output.memory, None);
            }
        }
    }
}

fn create_video_on(
    device: &ash::Device,
    cache: vk::PipelineCache,
    output: Buffer,
    (image, memory): (vk::Image, vk::DeviceMemory),
    width: u32,
    height: u32,
) -> Res<VideoGpu> {
    let mut guard = VideoBuildGuard::new(device, output);
    guard.image = image;
    guard.memory = memory;
    unsafe {
        let bindings: Vec<_> = (0..6)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(if i >= 3 {
                        vk::DescriptorType::STORAGE_BUFFER
                    } else {
                        vk::DescriptorType::SAMPLED_IMAGE
                    })
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        guard.descriptor_layout = device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )?;
        let layouts = [guard.descriptor_layout];
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(PARAMS as u32 * 4)];
        guard.layout = device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts)
                .push_constant_ranges(&ranges),
            None,
        )?;
        let words =
            rpv_image_vk::decompress_spv(include_bytes!(concat!(env!("OUT_DIR"), "/video.spv.z")))?;
        let scaled_words = rpv_image_vk::decompress_spv(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/video-scaled.spv.z"
        )))?;
        let steady_words = rpv_image_vk::decompress_spv(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/video-steady-blend.spv.z"
        )))?;
        guard.shader = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
        guard.scaled_shader = device.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&scaled_words),
            None,
        )?;
        guard.steady_shader = device.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&steady_words),
            None,
        )?;
        let stage = |module, name| {
            vk::ComputePipelineCreateInfo::default()
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(module)
                        .name(name),
                )
                .layout(guard.layout)
        };
        let result = device.create_compute_pipelines(
            cache,
            &[
                stage(guard.shader, c"main"),
                stage(guard.scaled_shader, c"scaled"),
                stage(guard.steady_shader, c"steady_blend"),
            ],
            None,
        );
        // Shader modules are no longer needed once pipeline creation returns.
        device.destroy_shader_module(
            std::mem::replace(&mut guard.shader, vk::ShaderModule::null()),
            None,
        );
        device.destroy_shader_module(
            std::mem::replace(&mut guard.scaled_shader, vk::ShaderModule::null()),
            None,
        );
        device.destroy_shader_module(
            std::mem::replace(&mut guard.steady_shader, vk::ShaderModule::null()),
            None,
        );
        let pipelines = match result {
            Ok(p) => p,
            Err((partial, e)) => {
                for p in partial {
                    if p != vk::Pipeline::null() {
                        device.destroy_pipeline(p, None);
                    }
                }
                return Err(e.into());
            }
        };
        guard.pipeline = pipelines[0];
        guard.scaled = pipelines[1];
        guard.steady_blend = pipelines[2];
        let sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 3 * FRAMES_IN_FLIGHT as u32,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                descriptor_count: 3 * FRAMES_IN_FLIGHT as u32,
            },
        ];
        guard.pool = device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .max_sets(FRAMES_IN_FLIGHT as u32)
                .pool_sizes(&sizes),
            None,
        )?;
        let set_layouts = [guard.descriptor_layout; FRAMES_IN_FLIGHT];
        let allocated = device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(guard.pool)
                .set_layouts(&set_layouts),
        )?;
        let sets = [allocated[0], allocated[1]];
        let out_buf = guard.output.as_ref().unwrap();
        let out_info = [vk::DescriptorBufferInfo {
            buffer: out_buf.handle,
            offset: 0,
            range: out_buf.size,
        }];
        let writes: [vk::WriteDescriptorSet<'_>; FRAMES_IN_FLIGHT * 2] =
            std::array::from_fn(|i| {
                vk::WriteDescriptorSet::default()
                    .dst_set(sets[i % FRAMES_IN_FLIGHT])
                    .dst_binding(if i < FRAMES_IN_FLIGHT { 3 } else { 5 })
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&out_info)
            });
        device.update_descriptor_sets(&writes, &[]);
        Ok(guard.finish(sets, width, height))
    }
}

impl Gpu {
    fn create_video(&self, width: u32, height: u32) -> Res<VideoGpu> {
        let size = width as u64 * height as u64 * 4;
        let output = self.buffer_in(
            size,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )?;
        let (image, memory) = match self.transfer_image(width, height) {
            Ok(pair) => pair,
            Err(e) => unsafe {
                self.device.destroy_buffer(output.handle, None);
                self.device.free_memory(output.memory, None);
                return Err(e);
            },
        };
        self.with_temp_pipeline_cache(|cache| {
            create_video_on(&self.device, cache, output, (image, memory), width, height)
        })
    }
    fn create_planes(&self, u: &UploadLayout, bytes_len: usize) -> Res<PlanarGpu> {
        let s0 = self.buffer(bytes_len as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let s1 = match self.buffer(bytes_len as u64, vk::BufferUsageFlags::TRANSFER_SRC) {
            Ok(b) => b,
            Err(e) => unsafe {
                self.device.destroy_buffer(s0.handle, None);
                self.device.free_memory(s0.memory, None);
                return Err(e);
            },
        };
        let mut p = PlanarGpu {
            images: [vk::Image::null(); 3],
            memories: [vk::DeviceMemory::null(); 3],
            views: [vk::ImageView::null(); 3],
            staging: [s0, s1],
            mapped: [std::ptr::null_mut(); FRAMES_IN_FLIGHT],
            widths: u.widths,
            heights: u.heights,
            depth: u.depth,
            top: u.top,
            gbr: u.gbr,
        };
        let result = (|| {
            unsafe {
                for slot in 0..FRAMES_IN_FLIGHT {
                    p.mapped[slot] = self
                        .device
                        .map_memory(
                            p.staging[slot].memory,
                            0,
                            p.staging[slot].size,
                            vk::MemoryMapFlags::empty(),
                        )?
                        .cast::<u8>();
                }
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
            for slot in 0..FRAMES_IN_FLIGHT {
                if !p.mapped[slot].is_null() {
                    self.device.unmap_memory(p.staging[slot].memory);
                }
                self.device.destroy_buffer(p.staging[slot].handle, None);
                self.device.free_memory(p.staging[slot].memory, None);
            }
        }
    }
    /// Instantiate the first picture's pipelines without uploading or presenting that picture.
    pub fn prepare_video_start(&mut self, frame: &Frame, allow_gentle_cleanup: bool) -> Res<()> {
        if self.quality_enabled && frame.rotation_degrees() == 0 {
            if let Err(error) = self.prepare_quality_start(frame, allow_gentle_cleanup) {
                if super::quality::is_fatal_quality_error(&error) {
                    return Err(error.into());
                }
                // The ordinary draw still owns the recoverable quality fallback.
                eprintln!("rpv: intro picture preparation: {error}");
            }
            return Ok(());
        }
        self.prepare_classic_video(frame)
    }

    pub(super) fn prepare_classic_video(&mut self, frame: &Frame) -> Res<()> {
        let rotation = frame.rotation_degrees();
        let [width, height] =
            rpv::display_shape::rotated_dimensions([frame.width(), frame.height()], rotation);
        let shape = frame
            .display_shape()
            .map(|d| rpv::display_shape::rotated_dimensions(d, rotation));
        if self.video.as_ref().is_none_or(|v| {
            v.width != width || v.height != height || v.shape != shape || v.rotation != rotation
        }) {
            self.wait_all_fences()?;
            self.destroy_video();
            let mut video = self.retry_after_shed(|g| g.create_video(width, height))?;
            video.shape = shape;
            video.rotation = rotation;
            self.video = Some(video);
        }
        let video = self.video.as_mut().unwrap();
        if video
            .composition
            .as_ref()
            .is_none_or(|c| c.extent != self.sc.extent || c.format != self.sc.format)
        {
            self.wait_all_fences()?;
            if let Some(old) = self.video.as_mut().unwrap().composition.take() {
                self.destroy_composition(old);
            }
            let composition = self.retry_after_shed(Self::create_composition)?;
            self.video.as_mut().unwrap().composition = Some(composition);
        }
        Ok(())
    }
    pub fn draw_video(
        &mut self,
        frame: &Frame,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
    ) -> Res<Vec<Row>> {
        self.draw_video_with_synth(frame, None, overlay, allow_gentle_cleanup)
    }

    pub fn draw_video_with_synth(
        &mut self,
        frame: &Frame,
        synth: Option<SynthDraw<'_>>,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
    ) -> Res<Vec<Row>> {
        self.draw_video_with_synth_and_deint(
            frame,
            synth,
            None,
            None,
            overlay,
            allow_gentle_cleanup,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_video_with_synth_and_deint(
        &mut self,
        frame: &Frame,
        synth: Option<SynthDraw<'_>>,
        deint: Option<DeintRequest<'_>>,
        comb_probe: Option<Option<&Frame>>,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
        steady_next_frame: Option<&Frame>,
    ) -> Res<Vec<Row>> {
        let hold = std::mem::take(&mut self.hold_still);
        self.still = false;
        self.black_drawn = false;
        self.steady_mix_used = false;
        if self.quality_enabled && frame.rotation_degrees() == 0 {
            self.poll_quality_shader_job();
            let inspected = self
                .inspect_quality_key(frame, 0, allow_gentle_cleanup)
                .ok()
                .map(|(mut key, _)| {
                    if let Some(req) = &deint {
                        rpv::image_quality::apply_deinterlaced_source(
                            &mut key,
                            frame,
                            req.picture_id,
                        );
                    }
                    key
                });
            let progressive = match (self.quality.as_ref(), inspected.as_ref()) {
                (None, Some(key)) if self.can_compile_quality_async(&key.settings, false) => {
                    Some(key.settings.clone())
                }
                (Some(q), Some(key))
                    if key.requires_pipeline(q.pipeline.settings())
                        && !super::quality::quality_can_hold_frame(
                            q.pipeline.settings(),
                            &key.settings,
                        )
                        && self.can_compile_quality_async(&key.settings, false) =>
                {
                    Some(key.settings.clone())
                }
                _ => None,
            };
            if let (Some(q), Some(key)) = (self.quality.as_ref(), inspected.as_ref())
                && key.requires_pipeline(q.pipeline.settings())
                && super::quality::quality_can_hold_frame(q.pipeline.settings(), &key.settings)
                && self.can_compile_quality_async(&key.settings, true)
            {
                self.start_quality_shader_job(key.settings.clone());
            }
            if let Some(settings) = progressive {
                self.start_quality_shader_job(settings);
                let was_linear = self.uses_linear_overlay();
                self.quality_progressive_active = true;
                self.quality_rotated = false;
                if was_linear != self.uses_linear_overlay() {
                    self.ensure_osd_format()?;
                    if let Err(e) = self.ensure_subtitle_format() {
                        eprintln!("rpv: subtitle pipeline format: {e}");
                    }
                    self.overlay_dirty = true;
                    self.subtitle_dirty = true;
                }
            } else {
                if self.quality_progressive_active || self.quality_rotated {
                    let was_linear = self.uses_linear_overlay();
                    self.quality_progressive_active = false;
                    self.quality_rotated = false;
                    self.wait_all_fences()?;
                    self.destroy_video();
                    self.video_pts = None;
                    if was_linear != self.uses_linear_overlay() {
                        self.ensure_osd_format()?;
                        if let Err(e) = self.ensure_subtitle_format() {
                            eprintln!("rpv: subtitle pipeline format: {e}");
                        }
                        self.overlay_dirty = true;
                        self.subtitle_dirty = true;
                    }
                    self.must_present = true;
                }
                let drawn = self.draw_quality_with_deint(
                    frame,
                    synth,
                    deint,
                    comb_probe,
                    overlay,
                    allow_gentle_cleanup,
                    hold,
                    steady_next_frame,
                );
                if drawn.is_err()
                    && let Some(q) = self.quality.as_mut()
                {
                    q.pipeline.forget_shift();
                }
                return drawn;
            }
        } else {
            let was_linear = self.uses_linear_overlay();
            self.quality_rotated = self.quality_enabled && frame.rotation_degrees() != 0;
            self.quality_progressive_active = false;
            if was_linear != self.uses_linear_overlay() {
                self.ensure_osd_format()?;
                if let Err(e) = self.ensure_subtitle_format() {
                    eprintln!("rpv: subtitle pipeline format: {e}");
                }
                self.overlay_dirty = true;
                self.subtitle_dirty = true;
            }
        }
        let f = self.frame;
        self.wait_slot_fence(f)?;
        self.collect_deint_slot(f);
        self.quality_neural.camera_rife.in_flight_video[f].clear();
        if let Some(v) = self.video.as_mut() {
            v.retained[f] = None;
        }
        // A seek or an open on the classic path: "rife2x" starts over, as on the quality one.
        if self.video_pts.is_none() {
            self.camera_rife_reset();
        }
        self.overlay_dirty |= self.subtitle_dirty;
        self.prepare_subtitles();
        let cr_synth = match synth {
            Some(SynthDraw::CameraRife(cs, frame_a, frame_b))
                if self.camera_rife_can_synth((frame_a.identity(), frame_b.identity()))
                    || self
                        .quality_neural
                        .camera_rife
                        .synth_yuv
                        .cached_views(cs.id)
                        .is_some() =>
            {
                Some((cs, frame_a, frame_b))
            }
            _ => None,
        };
        let (width, height, pts) = (
            frame.width(),
            frame.height(),
            cr_synth.map_or_else(|| frame.pts(), |(cs, _, _)| cs.pts),
        );
        let rotation = frame.rotation_degrees();
        let [disp_w, disp_h] = rpv::display_shape::rotated_dimensions([width, height], rotation);
        self.prepare_classic_video(frame)?;
        let shape = self.video.as_ref().unwrap().shape;
        let deint_active = cr_synth.is_none() && deint.is_some();
        let mut active_video_mix: Option<rpv_image_vk::production::SteadyMix> = None;
        let mut copy_a_before_convert = false;
        let mut convert_frame = frame;
        if let Some((b_raw, mix)) = self.steady_mix
            && let Some(fb) = steady_next_frame.filter(|f| f.identity() == b_raw)
            && cr_synth.is_none()
            && !deint_active
            && self.video_pts.is_some()
        {
            let v = self.video.as_ref().unwrap();
            let a_id = frame.identity();
            if v.steady_a_id == Some(a_id) && v.picture.map(|(id, _)| id) == Some(b_raw) {
                active_video_mix = Some(mix);
            } else if v.picture.map(|(id, _)| id) == Some(a_id)
                && fb.width() == frame.width()
                && fb.height() == frame.height()
                && fb.rotation_degrees() == frame.rotation_degrees()
            {
                if v.steady_a.is_none() {
                    let size = v.output.size;
                    self.wait_all_fences()?;
                    if let Ok(buf) = self.buffer_in(
                        size,
                        vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                        vk::MemoryPropertyFlags::DEVICE_LOCAL,
                    ) {
                        let v = self.video.as_mut().unwrap();
                        let info = [vk::DescriptorBufferInfo {
                            buffer: buf.handle,
                            offset: 0,
                            range: buf.size,
                        }];
                        let writes: [vk::WriteDescriptorSet<'_>; FRAMES_IN_FLIGHT] =
                            std::array::from_fn(|i| {
                                vk::WriteDescriptorSet::default()
                                    .dst_set(v.sets[i])
                                    .dst_binding(5)
                                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                                    .buffer_info(&info)
                            });
                        unsafe {
                            self.device.update_descriptor_sets(&writes, &[]);
                        }
                        v.steady_a = Some(buf);
                    }
                }
                if self.video.as_ref().unwrap().steady_a.is_some() {
                    copy_a_before_convert = true;
                    convert_frame = fb;
                    active_video_mix = Some(mix);
                }
            }
        }
        let picture = if copy_a_before_convert {
            (convert_frame.identity(), matches!(convert_frame, Frame::Gpu(_)))
        } else if active_video_mix.is_some() {
            self.video.as_ref().unwrap().picture.unwrap()
        } else {
            match (cr_synth, deint.as_ref()) {
                (Some((cs, _, _)), _) => (cs.id, true),
                (None, Some(req)) => (req.picture_id, matches!(frame, Frame::Gpu(_))),
                (None, None) => (frame.identity(), matches!(frame, Frame::Gpu(_))),
            }
        };
        let upload = if active_video_mix.is_some() && !copy_a_before_convert {
            false
        } else {
            needs_upload(
                self.video.as_ref().unwrap().picture,
                picture,
                self.video_pts.is_none(),
            )
        };
        let need_shifted = (self.lock_shift.is_some() || active_video_mix.is_some())
            && self
                .video
                .as_ref()
                .unwrap()
                .composition
                .as_ref()
                .unwrap()
                .shifted
                .is_none();
        if need_shifted {
            self.wait_all_fences()?;
            let v = self.video.as_ref().unwrap();
            let extent = v.composition.as_ref().unwrap().extent;
            let shifted = match self.create_shifted(v, extent) {
                Ok(s) => Some(s),
                Err(e) if is_vk_oom(&*e) => {
                    if self.shed_optional_vram() {
                        let v = self.video.as_ref().unwrap();
                        match self.create_shifted(v, extent) {
                            Ok(s) => Some(s),
                            Err(e2) if is_vk_oom(&*e2) => None,
                            Err(e2) => return Err(e2),
                        }
                    } else {
                        None
                    }
                }
                Err(e) => return Err(e),
            };
            self.video
                .as_mut()
                .unwrap()
                .composition
                .as_mut()
                .unwrap()
                .shifted = shifted;
        }
        let active_weight_bits = active_video_mix.map_or(0, |m| m.weight_b.to_bits());
        let c = self.video.as_ref().unwrap().composition.as_ref().unwrap();
        let compose = needs_composition(upload, self.overlay_dirty, overlay.is_some(), c.visible)
            || c.shift != self.lock_shift
            || c.steady_weight != active_weight_bits;
        // Held and unchanged: the screen already shows this picture.
        if hold && !upload && !compose && !self.must_present && !self.paired_engaged() {
            self.still = true;
            self.missed.hold(self.present_id + 1);
            return Ok(vec![]);
        }
        let cpu = if upload && cr_synth.is_none() && !deint_active {
            match convert_frame {
                Frame::Cpu(f_cpu) => Some(rpv::planar::layout_of(f_cpu)?),
                _ => None,
            }
        } else {
            None
        };
        if let (Frame::Cpu(f_cpu), Some((u, total))) = (convert_frame, &cpu) {
            if self
                .video
                .as_ref()
                .unwrap()
                .upload
                .as_ref()
                .is_none_or(|p| {
                    p.widths != u.widths
                        || p.heights != u.heights
                        || p.depth != u.depth
                        || (p.staging[f].size as usize) < *total
                })
            {
                self.wait_all_fences()?;
                if let Some(old) = self.video.as_mut().unwrap().upload.take() {
                    self.destroy_planes(old);
                }
                let p = self.retry_after_shed(|g| g.create_planes(u, *total))?;
                let v = self.video.as_mut().unwrap();
                v.upload = Some(p);
                v.bound_views = [None; FRAMES_IN_FLIGHT];
            } else {
                let p = self.video.as_mut().unwrap().upload.as_mut().unwrap();
                p.top = u.top;
                p.gbr = u.gbr;
            }
            let p = self.video.as_ref().unwrap().upload.as_ref().unwrap();
            let dst = unsafe { std::slice::from_raw_parts_mut(p.mapped[f], *total) };
            let (written_layout, _) = rpv::planar::write_into_slice(f_cpu, dst)?;
            self.uploaded_bytes += written_layout.payload;
        }
        let mut prepared_deint = None;
        let mut prepared_comb = None;
        if deint_active && (upload || (compose && self.lock_shift.is_some())) {
            let req = deint.as_ref().unwrap();
            let run_comb = comb_probe.is_some();
            if self.ensure_deinterlacer().is_ok() {
                let props = unsafe {
                    self.instance
                        .get_physical_device_memory_properties(self.pdev)
                };
                let mem_fn = |bits: u32, flags: vk::MemoryPropertyFlags| -> Res<u32> {
                    (0..props.memory_type_count)
                        .find(|&i| {
                            bits & (1 << i) != 0
                                && props.memory_types[i as usize]
                                    .property_flags
                                    .contains(flags)
                        })
                        .ok_or_else(|| "no compatible Vulkan memory".into())
                };
                let d = self.deinterlacer.as_mut().unwrap();
                match d.prepare_deinterlace(&self.device, &mem_fn, f, frame, req, run_comb) {
                    Ok(p) => prepared_deint = Some(p),
                    Err(e) => eprintln!("rpv: deinterlace prepare: {e}"),
                }
            }
        } else if !deint_active
            && let Some(probe_prev) = comb_probe
            && let Frame::Gpu(g_cur) = frame
            && self.ensure_deinterlacer().is_ok()
        {
            let prev_gpu = probe_prev.and_then(|pf| match pf {
                Frame::Gpu(g) => Some(g),
                Frame::Cpu(_) => None,
            });
            let d = self.deinterlacer.as_mut().unwrap();
            if let Ok(pc) = d.prepare_comb_probe(f, g_cur, prev_gpu) {
                prepared_comb = Some(pc);
            }
        }
        let cpu = cpu.map(|(u, _)| u);
        let (cw, ch, depth, packed, crop, top, gbr) = if let Some((_, frame_a, _)) = cr_synth {
            let spec = camera_rife::frame_spec(frame_a);
            (
                width.div_ceil(2),
                height.div_ceil(2),
                if spec.bit_depth >= 10 { 10 } else { 8 },
                1,
                [0, 0],
                1,
                spec.is_gbr(),
            )
        } else if prepared_deint.is_some() || (deint_active && !upload) {
            match frame {
                Frame::Cpu(fc) => {
                    let (pk, sub, d) = rpv::image_quality::layout(fc.format);
                    (
                        width.div_ceil(1 << sub[0]),
                        height.div_ceil(1 << sub[1]),
                        u32::from(d),
                        0,
                        [0, 0],
                        0,
                        pk == rpv_image_vk::graph::Packing::Gbr,
                    )
                }
                Frame::Gpu(fg) => (
                    width.div_ceil(2),
                    height.div_ceil(2),
                    if fg.format == vk::Format::G8_B8R8_2PLANE_420_UNORM {
                        8
                    } else {
                        10
                    },
                    0,
                    [0, 0],
                    0,
                    false,
                ),
            }
        } else {
            match frame {
                Frame::Cpu(_) => {
                    let p = self
                        .video
                        .as_ref()
                        .unwrap()
                        .upload
                        .as_ref()
                        .ok_or("missing software planes")?;
                    (
                        p.widths[1],
                        p.heights[1],
                        p.depth,
                        0,
                        [0, 0],
                        u32::from(p.top),
                        p.gbr,
                    )
                }
                Frame::Gpu(f) => (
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
                    false,
                ),
            }
        };
        let resolved = convert_frame.metadata().resolve_for(depth as u8, height);
        let mut color = resolved.metadata.color.value;
        let gbr_param = if cr_synth.is_some() && gbr {
            color.matrix = 1;
            color.range = rpv_core::video_metadata::Range::Full;
            false
        } else {
            if gbr && resolved.origins.matrix == rpv_core::video_metadata::Origin::Preset {
                color.matrix = 0;
            }
            gbr
        };
        let _ = gbr_param;
        let peak_nits = resolved
            .metadata
            .light
            .and_then(|l| l.value.max_cll)
            .filter(|&v| v > 0)
            .map(f32::from)
            .or_else(|| {
                resolved
                    .metadata
                    .mastering
                    .and_then(|m| m.value.max_luminance)
                    .filter(|&v| v > 0)
                    .map(|v| v as f32 / 10_000.0)
            })
            .unwrap_or(1000.0);
        let params = [
            width,
            height,
            cw,
            ch,
            depth,
            u32::from(color.range == rpv_core::video_metadata::Range::Full),
            u32::from(color.matrix),
            packed,
            crop[0],
            crop[1],
            top,
            u32::from(rotation),
            0,
            0,
            0,
            0,
            u32::from(color.transfer),
            u32::from(color.primaries),
            peak_nits.to_bits(),
            0,
        ];
        if cr_synth.is_none() && (upload || (compose && self.lock_shift.is_some())) {
            let v = self.video.as_mut().unwrap();
            if upload {
                v.latest = match convert_frame {
                    Frame::Gpu(g) => Some(g.clone()),
                    _ => None,
                };
            }
            v.retained[f] = match convert_frame {
                Frame::Gpu(g) => Some(g.clone()),
                _ => v.latest.clone(),
            };
            let (views, layout) = if let Some(pd) = prepared_deint.as_ref() {
                (pd.views, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            } else {
                match convert_frame {
                    Frame::Gpu(g) => ([g.luma, g.chroma, g.chroma], vk::ImageLayout::GENERAL),
                    Frame::Cpu(_) => (
                        v.upload.as_ref().unwrap().views,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                }
            };
            if v.bound_views[f] != Some((views, layout)) {
                let infos = views.map(|view| {
                    [vk::DescriptorImageInfo::default()
                        .image_view(view)
                        .image_layout(layout)]
                });
                let writes: [vk::WriteDescriptorSet<'_>; 3] = std::array::from_fn(|i| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(v.sets[f])
                        .dst_binding(i as u32)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .image_info(&infos[i])
                });
                unsafe {
                    self.device.update_descriptor_sets(&writes, &[]);
                }
                v.bound_views[f] = Some((views, layout));
            }
        }
        self.upload_osd(overlay)?;
        if let Some(profile) = &mut self.profile {
            profile.collect(&self.device, f)?;
        }
        // The window changed under the swapchain (a fullscreen change, something over it): rebuild
        // it and draw the next frame, as the test pattern does; the fences are still signaled.
        let Some(index) = self.acquire_image(f)? else {
            return Ok(vec![]);
        };
        let cb = self.cmds[f];
        let e = self.sc.extent;
        let image = self.sc.images[index as usize];
        let submit_res: Res<()> = (|| {
            unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                self.record_subtitle_uploads(cb);
                if let Some(pd) = prepared_deint.as_ref() {
                    if let Some(d) = self.deinterlacer.as_mut() {
                        d.record_deinterlace(&self.device, cb, pd);
                    }
                } else if let Some(pc) = prepared_comb.as_ref()
                    && let Some(d) = self.deinterlacer.as_mut()
                {
                    d.record_comb_probe(&self.device, cb, pc);
                }
                if let Some(profile) = &mut self.profile {
                    // Its uploads wait at the stage the swapchain wait holds: no picture cost here.
                    profile.begin(
                        &self.device,
                        cb,
                        f,
                        self.present_id + 1,
                        upload,
                        false,
                        compose,
                        false,
                    );
                }
                if upload && let Some((cs, frame_a, frame_b)) = cr_synth {
                    let (views, _, _) =
                        self.camera_rife_synth_target_video(cb, cs, frame_a, frame_b)?;
                    let v = self.video.as_mut().unwrap();
                    let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                    if v.bound_views[f] != Some((views, layout)) {
                        let infos = views.map(|view| {
                            [vk::DescriptorImageInfo::default()
                                .image_view(view)
                                .image_layout(layout)]
                        });
                        let writes: [vk::WriteDescriptorSet<'_>; 3] = std::array::from_fn(|i| {
                            vk::WriteDescriptorSet::default()
                                .dst_set(v.sets[f])
                                .dst_binding(i as u32)
                                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                                .image_info(&infos[i])
                        });
                        self.device.update_descriptor_sets(&writes, &[]);
                        v.bound_views[f] = Some((views, layout));
                    }
                    v.latest = None;
                    v.retained[f] = None;
                    for ep in [frame_a, frame_b] {
                        if let Frame::Gpu(g) = ep {
                            self.quality_neural.camera_rife.in_flight_video[f].push(g.clone());
                        }
                    }
                }
                let v = self.video.as_ref().unwrap();
                if let Some(u) = &cpu {
                    let p = v.upload.as_ref().unwrap();
                    for i in 0..3 {
                        barrier(
                            &self.device,
                            cb,
                            p.images[i],
                            (
                                vk::ImageLayout::UNDEFINED,
                                vk::PipelineStageFlags2::COMPUTE_SHADER
                                    | vk::PipelineStageFlags2::TRANSFER,
                                vk::AccessFlags2::TRANSFER_WRITE,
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
                            p.staging[f].handle,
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
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 1);
                }
                if copy_a_before_convert
                    && let Some(prev_buf) = v.steady_a.as_ref()
                {
                    let copy_region = [vk::BufferCopy::default().size(v.output.size)];
                    let before_copy = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(
                            vk::AccessFlags2::SHADER_STORAGE_WRITE
                                | vk::AccessFlags2::SHADER_STORAGE_READ,
                        )
                        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .dst_access_mask(
                            vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::TRANSFER_WRITE,
                        )];
                    self.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&before_copy),
                    );
                    self.device
                        .cmd_copy_buffer(cb, v.output.handle, prev_buf.handle, &copy_region);
                    let after_copy = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(
                            vk::AccessFlags2::SHADER_STORAGE_READ
                                | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                        )];
                    self.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&after_copy),
                    );
                }
                if upload {
                    let before_compute = [vk::MemoryBarrier2::default()
                        .src_stage_mask(
                            vk::PipelineStageFlags2::COMPUTE_SHADER
                                | vk::PipelineStageFlags2::TRANSFER,
                        )
                        .src_access_mask(
                            vk::AccessFlags2::SHADER_STORAGE_WRITE
                                | vk::AccessFlags2::TRANSFER_WRITE,
                        )
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)];
                    self.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&before_compute),
                    );
                    self.device
                        .cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, v.pipeline);
                    self.device.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        v.layout,
                        0,
                        &[v.sets[f]],
                        &[],
                    );
                    self.device.cmd_push_constants(
                        cb,
                        v.layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        std::slice::from_raw_parts(params.as_ptr().cast::<u8>(), PARAMS * 4),
                    );
                    self.device
                        .cmd_dispatch(cb, width.div_ceil(8), height.div_ceil(8), 1);
                }
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 2);
                }
                let layers = vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                };
                if upload {
                    let memory = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
                    self.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&memory),
                    );
                    barrier(
                        &self.device,
                        cb,
                        v.image,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                    );
                    let copy = [vk::BufferImageCopy::default()
                        .image_subresource(layers)
                        .image_extent(vk::Extent3D {
                            width: disp_w,
                            height: disp_h,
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
                }
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 3);
                }
                let cached = v.composition.as_ref().unwrap();
                if compose {
                    barrier(
                        &self.device,
                        cb,
                        cached.image,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::PipelineStageFlags2::TRANSFER
                                | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                            vk::AccessFlags2::TRANSFER_WRITE
                                | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                        ),
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                    );
                    self.device.cmd_clear_color_image(
                        cb,
                        cached.image,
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
                    self.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&memory),
                    );
                    // Source holds the rotated pixels; only the destination takes the display shape.
                    let shape = self.aspect_override.resolve(shape);
                    let [x, y, w, h] =
                        rpv::display_shape::rect([e.width, e.height], [disp_w, disp_h], shape);
                    // The camera lock moves the picture by a fraction of a pixel: drawn at the
                    // rectangle by the same bilinear filter, then blitted 1:1. Oversample reuses
                    // the same staging surface to blend `steady_a` (A) and `output` (B) in linear light.
                    let (source, size, filter) = match (active_video_mix, cached.shifted.as_ref()) {
                        (Some(mix), Some(moved)) => {
                            let shift = self.lock_shift.unwrap_or_default();
                            let mut words = params;
                            words[12..16].copy_from_slice(&[
                                w as u32,
                                h as u32,
                                (-shift[0]).to_bits(),
                                (-shift[1]).to_bits(),
                            ]);
                            words[19] = mix.weight_b.to_bits();
                            self.draw_shifted_with(cb, v, v.steady_blend, f, moved, &words);
                            (moved.image, [w, h], vk::Filter::NEAREST)
                        }
                        _ => match (self.lock_shift, cached.shifted.as_ref()) {
                            (Some(shift), Some(moved)) => {
                                let mut words = params;
                                words[12..16].copy_from_slice(&[
                                    w as u32,
                                    h as u32,
                                    (-shift[0]).to_bits(),
                                    (-shift[1]).to_bits(),
                                ]);
                                self.draw_shifted_with(cb, v, v.scaled, f, moved, &words);
                                (moved.image, [w, h], vk::Filter::NEAREST)
                            }
                            _ => (v.image, [disp_w as i32, disp_h as i32], vk::Filter::LINEAR),
                        },
                    };
                    let blit = [vk::ImageBlit::default()
                        .src_subresource(layers)
                        .src_offsets([
                            vk::Offset3D::default(),
                            vk::Offset3D {
                                x: size[0],
                                y: size[1],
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
                        source,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        cached.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &blit,
                        filter,
                    );
                }
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 4);
                }
                if compose {
                    self.draw_osd(cb, cached.image, cached.view, overlay.is_some())?;
                }
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 5);
                }
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::UNDEFINED,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::NONE,
                    ),
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    ),
                );
                let copy = [vk::ImageCopy::default()
                    .src_subresource(layers)
                    .dst_subresource(layers)
                    .extent(vk::Extent3D {
                        width: e.width,
                        height: e.height,
                        depth: 1,
                    })];
                self.device.cmd_copy_image(
                    cb,
                    cached.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &copy,
                );
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    ),
                    (
                        vk::ImageLayout::PRESENT_SRC_KHR,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                    ),
                );
                if let Some(profile) = &self.profile {
                    profile.mark(&self.device, cb, f, 6);
                }
                self.device.end_command_buffer(cb)?;
                let mut waits = vec![
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.acquired[f])
                        .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                ];
                if let Some(pd) = prepared_deint.as_ref() {
                    for &(sem, val) in &pd.wait_sems {
                        if let Some(existing) = waits.iter_mut().find(|w| w.semaphore == sem) {
                            existing.value = existing.value.max(val);
                        } else {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(sem)
                                    .value(val)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                    }
                } else {
                    if upload {
                        if let Some((_, frame_a, frame_b)) = cr_synth {
                            for ep in [frame_a, frame_b] {
                                if let Frame::Gpu(g) = ep {
                                    if let Some(existing) =
                                        waits.iter_mut().find(|w| w.semaphore == g.ready.0)
                                    {
                                        existing.value = existing.value.max(g.ready.1);
                                    } else {
                                        waits.push(
                                            vk::SemaphoreSubmitInfo::default()
                                                .semaphore(g.ready.0)
                                                .value(g.ready.1)
                                                .stage_mask(
                                                    vk::PipelineStageFlags2::COMPUTE_SHADER,
                                                ),
                                        );
                                    }
                                }
                            }
                        } else if let Frame::Gpu(frame) = convert_frame {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(frame.ready.0)
                                    .value(frame.ready.1)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                    }
                    if let Some(pc) = prepared_comb.as_ref() {
                        for &(sem, val) in &pc.wait_sems {
                            if let Some(existing) = waits.iter_mut().find(|w| w.semaphore == sem) {
                                existing.value = existing.value.max(val);
                            } else {
                                waits.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(sem)
                                        .value(val)
                                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                );
                            }
                        }
                    }
                }
                let signals = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.sc.render_done[index as usize])
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                self.reset_and_submit_slot(
                    f,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .signal_semaphore_infos(&signals)
                        .command_buffer_infos(&cbs)],
                )?;
            }
            Ok(())
        })();
        if let Err(err) = submit_res {
            self.recycle_acquired_semaphore(f);
            return Err(err);
        }
        self.overlay_dirty = false;
        self.commit_subtitle_uploads();
        let used_video_mix = active_video_mix.is_some()
            && self
                .video
                .as_ref()
                .and_then(|v| v.composition.as_ref())
                .is_some_and(|c| c.shifted.is_some());
        self.steady_mix_used = used_video_mix;
        let v = self.video.as_mut().unwrap();
        if copy_a_before_convert {
            v.steady_a_id = Some(frame.identity());
        }
        let c = v.composition.as_mut().unwrap();
        c.visible = Some(overlay.is_some());
        c.shift = self.lock_shift;
        c.steady_weight = if used_video_mix {
            active_weight_bits
        } else {
            0
        };
        v.picture = Some(picture);
        self.video_pts = Some(pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
    /// Records `pipeline` (`scaled` or `steady_blend`) into `moved`'s image (`TRANSFER_SRC_OPTIMAL` afterwards).
    unsafe fn draw_shifted_with(
        &self,
        cb: vk::CommandBuffer,
        v: &VideoGpu,
        pipeline: vk::Pipeline,
        slot: usize,
        moved: &Shifted,
        words: &[u32; PARAMS],
    ) {
        let d = &self.device;
        unsafe {
            let memory = [vk::MemoryBarrier2::default()
                .src_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::TRANSFER,
                )
                .src_access_mask(
                    vk::AccessFlags2::SHADER_STORAGE_WRITE | vk::AccessFlags2::TRANSFER_WRITE,
                )
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(
                    vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
                )];
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&memory));
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipeline);
            d.cmd_bind_descriptor_sets(
                cb,
                vk::PipelineBindPoint::COMPUTE,
                v.layout,
                0,
                &[v.sets[slot]],
                &[],
            );
            d.cmd_push_constants(
                cb,
                v.layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), PARAMS * 4),
            );
            d.cmd_dispatch(cb, words[12].div_ceil(8), words[13].div_ceil(8), 1);
            let memory = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&memory));
            barrier(
                d,
                cb,
                moved.image,
                (
                    vk::ImageLayout::UNDEFINED,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
            );
            let copy = [vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: words[12],
                    height: words[13],
                    depth: 1,
                })];
            d.cmd_copy_buffer_to_image(
                cb,
                moved.buffer.handle,
                moved.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copy,
            );
            barrier(
                d,
                cb,
                moved.image,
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
        }
    }
    pub fn dump_video(&self, path: &std::path::Path) -> Res<()> {
        let (size, source_buffer, source_image) =
            if let Some(q) = self.quality.as_ref().filter(|_| self.quality_enabled) {
                let (image, format, extent) = q.pipeline.encoded();
                if format != vk::Format::R8G8B8A8_UNORM {
                    return Err("quality dump requires RGBA8 output".into());
                }
                (
                    u64::from(extent[0]) * u64::from(extent[1]) * 4,
                    None,
                    Some((image, extent)),
                )
            } else {
                let v = self.video.as_ref().ok_or("no video frame")?;
                (v.output.size, Some(v.output.handle), None)
            };
        std::fs::write(path, self.read_back(size, source_buffer, source_image)?)?;
        Ok(())
    }
    /// Diagnostic readback of the actual interpolation output before subtitles.
    pub fn interp_picture(&self) -> Res<Option<(Vec<u8>, [u32; 2])>> {
        if self.uses_linear_overlay() {
            return self.encoded_picture();
        }
        let Some(v) = &self.video else {
            return Ok(None);
        };
        let mut bytes = self.read_back(v.output.size, Some(v.output.handle), None)?;
        // The direct video shader writes BGRA8. The dump format is RGBA8.
        for pixel in bytes.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok(Some((bytes, [v.width, v.height])))
    }
    /// The picture last encoded for the screen, as RGBA8 rows of its size, when the
    /// image-quality path is on and encodes RGBA8; the start screen keeps it per file.
    pub fn encoded_picture(&self) -> Res<Option<(Vec<u8>, [u32; 2])>> {
        let Some(q) = self.quality.as_ref().filter(|_| self.quality_enabled) else {
            return Ok(None);
        };
        let (image, format, extent) = q.pipeline.encoded();
        if format != vk::Format::R8G8B8A8_UNORM {
            return Ok(None);
        }
        let size = u64::from(extent[0]) * u64::from(extent[1]) * 4;
        Ok(Some((
            self.read_back(size, None, Some((image, extent)))?,
            extent,
        )))
    }
    pub(super) fn has_subtitles(&self, overlay: Option<&[u32]>) -> bool {
        !self.subtitle_frame.images.is_empty()
            || overlay.is_some_and(super::osd::has_subtitle_items)
    }
    /// Whether the picture last encoded has the interface in it, or the subtitles unless
    /// `with_subtitles`: whatever of them went on the linear canvas is.
    pub(super) fn has_interface(&self, with_subtitles: bool, overlay: Option<&[u32]>) -> bool {
        self.encoded_shades
            || if with_subtitles {
                !self.interface_after_encode()
            } else {
                self.has_linear_overlay(overlay)
            }
    }
    /// The clean canvas of saved slot `slot`: as it is, or copied to `linear` with the
    /// subtitles over it.
    unsafe fn record_clean(
        &self,
        cb: vk::CommandBuffer,
        slot: usize,
        (linear, linear_view, canvas): (vk::Image, vk::ImageView, [u32; 2]),
        subtitles: bool,
        overlay: Option<&[u32]>,
    ) -> Res<vk::ImageView> {
        let saved = &self.quality.as_ref().unwrap().saved[slot];
        let c = saved.canvas.as_ref().unwrap();
        if !subtitles {
            return Ok(c.view);
        }
        unsafe {
            self.record_copy_canvas(
                cb,
                c.image,
                vk::ImageLayout::GENERAL,
                linear,
                vk::ImageLayout::UNDEFINED,
                canvas,
            );
        }
        let kinds = super::osd::SUBTITLE_KINDS;
        self.draw_osd_kinds(cb, linear, linear_view, overlay.is_some(), kinds)?;
        Ok(linear_view)
    }
    /// Takes the interface out of the picture last encoded, and the subtitles too unless
    /// `with_subtitles`. It is encoded again from its clean canvas, or left as it is when none
    /// is kept.
    pub fn clean_encoded(&mut self, with_subtitles: bool, overlay: Option<&[u32]>) -> Res<()> {
        let within = self.has_interface(with_subtitles, overlay);
        let subtitles = with_subtitles && self.has_subtitles(overlay);
        let quality = self.quality.as_ref();
        let Some(slot) = quality
            .filter(|_| self.quality_enabled && within)
            .and_then(|q| q.clean_slot())
        else {
            return Ok(());
        };
        self.wait_all_fences()?;
        let cb = self.cmds[0];
        let mut submitted = false;
        let res: Res<()> = (|| {
            unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let q = self.quality.as_ref().unwrap();
                let linear = q.pipeline.linear();
                let restored = self.record_clean(cb, slot, linear, subtitles, overlay)?;
                let curtain = q.curtain().map(|(p, split)| (p.linear(), split));
                let original = match curtain {
                    Some((linear, split)) if q.clean_copies == 2 => {
                        Some((self.record_clean(cb, 1, linear, subtitles, overlay)?, split))
                    }
                    // Nothing was drawn over it.
                    _ => curtain.map(|(linear, split)| (linear.1, split)),
                };
                let p = &mut self.quality.as_mut().unwrap().pipeline;
                match original {
                    Some((original, split)) => p.record_encode_ab(cb, restored, original, split)?,
                    None => p.record_encode_from(cb, restored)?,
                }
                self.device.end_command_buffer(cb)?;
                self.reset_and_submit_slot(
                    0,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&[
                        vk::CommandBufferSubmitInfo::default().command_buffer(cb),
                    ])],
                )?;
                submitted = true;
                self.wait_slot_fence(0)?;
            }
            Ok(())
        })();
        if submitted {
            let _ = self.wait_slot_fence(0);
        }
        if let Some(q) = self.quality.as_mut() {
            q.saved_overlay = None;
            q.ab_linear_ready = false;
            q.cache.invalidate();
        }
        self.must_present = true;
        res
    }
    /// Captures the current video picture as tightly packed RGBA8 for screenshots, without the
    /// interface, and without the subtitles unless `with_subtitles` (`clean_encoded`).
    /// Supports RGBA8, RGB10A2 and f16 linear.
    pub fn screenshot_picture(
        &mut self,
        with_subtitles: bool,
        overlay: Option<&[u32]>,
    ) -> Res<Option<(Vec<u8>, [u32; 2])>> {
        self.clean_wanted = false;
        let has_subs = with_subtitles && self.has_subtitles(overlay);
        if self.quality.as_ref().is_some_and(|_| self.quality_enabled) {
            self.clean_encoded(with_subtitles, overlay)?;
            let (image, format, extent) = self.quality.as_ref().unwrap().pipeline.encoded();
            let bpp: u64 = match format {
                vk::Format::R8G8B8A8_UNORM | vk::Format::A2B10G10R10_UNORM_PACK32 => 4,
                vk::Format::R16G16B16A16_SFLOAT => 8,
                _ => return Ok(None),
            };
            let size = u64::from(extent[0]) * u64::from(extent[1]) * bpp;
            let raw = self.read_back(size, None, Some((image, extent)))?;
            return Ok(decode_encoded_to_rgba8(&raw, format, extent).map(|px| (px, extent)));
        }
        let Some(v) = &self.video else {
            return Ok(None);
        };
        let extent = [v.width, v.height];
        let size = v.output.size;
        if has_subs
            && self
                .osd
                .as_ref()
                .is_some_and(|o| !o.linear && o.format == vk::Format::B8G8R8A8_UNORM)
        {
            self.wait_all_fences()?;
            let sc_extent = [self.sc.extent.width, self.sc.extent.height];
            let sc_size = u64::from(sc_extent[0]) * u64::from(sc_extent[1]) * 4;
            let shape = self.aspect_override.resolve(v.shape);
            let [dx, dy, dw, dh] = rpv::display_shape::rect(sc_extent, [v.width, v.height], shape);
            let make_img = |w: u32,
                            h: u32,
                            usage: vk::ImageUsageFlags|
             -> Res<(vk::Image, vk::DeviceMemory)> {
                let img = unsafe {
                    self.device.create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(vk::Format::B8G8R8A8_UNORM)
                            .extent(vk::Extent3D {
                                width: w,
                                height: h,
                                depth: 1,
                            })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(usage)
                            .sharing_mode(vk::SharingMode::EXCLUSIVE),
                        None,
                    )?
                };
                let req = unsafe { self.device.get_image_memory_requirements(img) };
                let mem = match self
                    .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    .and_then(|ty| unsafe {
                        Ok(self.device.allocate_memory(
                            &vk::MemoryAllocateInfo::default()
                                .allocation_size(req.size)
                                .memory_type_index(ty),
                            None,
                        )?)
                    }) {
                    Ok(m) => m,
                    Err(e) => {
                        unsafe { self.device.destroy_image(img, None) };
                        return Err(e);
                    }
                };
                if let Err(e) = unsafe { self.device.bind_image_memory(img, mem, 0) } {
                    unsafe {
                        self.device.destroy_image(img, None);
                        self.device.free_memory(mem, None);
                    }
                    return Err(e.into());
                }
                Ok((img, mem))
            };
            let (src_img, src_mem) = make_img(
                v.width,
                v.height,
                vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            )?;
            let (img, mem) = match make_img(
                sc_extent[0],
                sc_extent[1],
                vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::COLOR_ATTACHMENT,
            ) {
                Ok(pair) => pair,
                Err(e) => {
                    unsafe {
                        self.device.destroy_image(src_img, None);
                        self.device.free_memory(src_mem, None);
                    }
                    return Err(e);
                }
            };
            let view = unsafe {
                self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(img)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::B8G8R8A8_UNORM)
                        .subresource_range(COLOR_RANGE),
                    None,
                )
            };
            let view = match view {
                Ok(view) => view,
                Err(e) => {
                    unsafe {
                        self.device.destroy_image(img, None);
                        self.device.free_memory(mem, None);
                        self.device.destroy_image(src_img, None);
                        self.device.free_memory(src_mem, None);
                    }
                    return Err(e.into());
                }
            };
            let readback = match self.buffer(sc_size, vk::BufferUsageFlags::TRANSFER_DST) {
                Ok(buf) => buf,
                Err(e) => {
                    unsafe {
                        self.device.destroy_image_view(view, None);
                        self.device.destroy_image(img, None);
                        self.device.free_memory(mem, None);
                        self.device.destroy_image(src_img, None);
                        self.device.free_memory(src_mem, None);
                    }
                    return Err(e);
                }
            };
            let cb = self.cmds[0];
            let res: Res<Vec<u8>> = (|| unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let img_barrier = |image: vk::Image, old, new, src_s, src_a, dst_s, dst_a| {
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(src_s)
                        .src_access_mask(src_a)
                        .dst_stage_mask(dst_s)
                        .dst_access_mask(dst_a)
                        .old_layout(old)
                        .new_layout(new)
                        .image(image)
                        .subresource_range(COLOR_RANGE)
                };
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().image_memory_barriers(&[
                        img_barrier(
                            src_img,
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TOP_OF_PIPE,
                            vk::AccessFlags2::NONE,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                        img_barrier(
                            img,
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TOP_OF_PIPE,
                            vk::AccessFlags2::NONE,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                    ]),
                );
                let layers = vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1);
                self.device.cmd_copy_buffer_to_image(
                    cb,
                    v.output.handle,
                    src_img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(layers)
                        .image_extent(vk::Extent3D {
                            width: v.width,
                            height: v.height,
                            depth: 1,
                        })],
                );
                self.device.cmd_clear_color_image(
                    cb,
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue {
                        float32: [0.0, 0.0, 0.0, 1.0],
                    },
                    &[COLOR_RANGE],
                );
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().image_memory_barriers(&[
                        img_barrier(
                            src_img,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_READ,
                        ),
                        img_barrier(
                            img,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                            vk::PipelineStageFlags2::TRANSFER,
                            vk::AccessFlags2::TRANSFER_WRITE,
                        ),
                    ]),
                );
                let blit = vk::ImageBlit::default()
                    .src_subresource(layers)
                    .src_offsets([
                        vk::Offset3D::default(),
                        vk::Offset3D {
                            x: v.width as i32,
                            y: v.height as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(layers)
                    .dst_offsets([
                        vk::Offset3D { x: dx, y: dy, z: 0 },
                        vk::Offset3D {
                            x: dx + dw,
                            y: dy + dh,
                            z: 1,
                        },
                    ]);
                self.device.cmd_blit_image(
                    cb,
                    src_img,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[blit],
                    vk::Filter::LINEAR,
                );
                self.draw_osd_kinds(cb, img, view, overlay.is_some(), super::osd::SUBTITLE_KINDS)?;
                self.device.cmd_copy_image_to_buffer(
                    cb,
                    img,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    readback.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(layers)
                        .image_extent(vk::Extent3D {
                            width: sc_extent[0],
                            height: sc_extent[1],
                            depth: 1,
                        })],
                );
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
                self.device.end_command_buffer(cb)?;
                self.reset_and_submit_slot(
                    0,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&[
                        vk::CommandBufferSubmitInfo::default().command_buffer(cb),
                    ])],
                )?;
                self.wait_slot_fence(0)?;
                let mapped = self.device.map_memory(
                    readback.memory,
                    0,
                    sc_size,
                    vk::MemoryMapFlags::empty(),
                )?;
                let mut bytes =
                    std::slice::from_raw_parts(mapped.cast::<u8>(), sc_size as usize).to_vec();
                self.device.unmap_memory(readback.memory);
                for px in bytes.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                Ok(bytes)
            })();
            unsafe {
                self.device.destroy_buffer(readback.handle, None);
                self.device.free_memory(readback.memory, None);
                self.device.destroy_image_view(view, None);
                self.device.destroy_image(img, None);
                self.device.free_memory(mem, None);
                self.device.destroy_image(src_img, None);
                self.device.free_memory(src_mem, None);
            }
            return res.map(|px| Some((px, sc_extent)));
        }
        let mut bytes = self.read_back(size, Some(v.output.handle), None)?;
        for px in bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Ok(Some((bytes, extent)))
    }
    /// Hardware-scaled 16:9 center-cropped thumbnail (`384x216` tight RGB8) from the last
    /// encoded frame on the image-quality path; `Ok(None)` falls back to `encoded_picture`.
    pub fn encoded_thumbnail(&self) -> Res<Option<Vec<u8>>> {
        let Some(q) = self.quality.as_ref().filter(|_| self.quality_enabled) else {
            return Ok(None);
        };
        let (src_img, src_fmt, [src_w, src_h]) = q.pipeline.encoded();
        if src_fmt != vk::Format::R8G8B8A8_UNORM || src_w == 0 || src_h == 0 {
            return Ok(None);
        }
        let (pw, ph) = rpv::controls::PICTURE;
        let dst_fmt = vk::Format::B8G8R8A8_UNORM;
        unsafe {
            let src_props = self
                .instance
                .get_physical_device_format_properties(self.pdev, src_fmt);
            let dst_props = self
                .instance
                .get_physical_device_format_properties(self.pdev, dst_fmt);
            let need_src = vk::FormatFeatureFlags::BLIT_SRC
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
            if !src_props.optimal_tiling_features.contains(need_src)
                || !dst_props
                    .optimal_tiling_features
                    .contains(vk::FormatFeatureFlags::BLIT_DST)
            {
                return Ok(None);
            }
            let (cw, ch) = if u64::from(src_w) * u64::from(ph) > u64::from(src_h) * u64::from(pw) {
                ((src_h * pw / ph).max(1), src_h)
            } else {
                (src_w, (src_w * ph / pw).max(1))
            };
            let left = (src_w - cw) / 2;
            let top = (src_h - ch) / 2;
            self.wait_all_fences()?;
            let (dst_img, dst_mem) = self.transfer_image(pw, ph)?;
            let byte_size = u64::from(pw) * u64::from(ph) * 4;
            let readback = match self.buffer(byte_size, vk::BufferUsageFlags::TRANSFER_DST) {
                Ok(buf) => buf,
                Err(e) => {
                    self.device.destroy_image(dst_img, None);
                    self.device.free_memory(dst_mem, None);
                    return Err(e);
                }
            };
            let cb = self.cmds[0];
            let mut submitted = false;
            let result = (|| -> Res<Vec<u8>> {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let to_dst = vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .src_access_mask(vk::AccessFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(dst_img)
                    .subresource_range(COLOR_RANGE);
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().image_memory_barriers(&[to_dst]),
                );
                let layers = vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1);
                let blit = vk::ImageBlit::default()
                    .src_subresource(layers)
                    .src_offsets([
                        vk::Offset3D {
                            x: left as i32,
                            y: top as i32,
                            z: 0,
                        },
                        vk::Offset3D {
                            x: (left + cw) as i32,
                            y: (top + ch) as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(layers)
                    .dst_offsets([
                        vk::Offset3D::default(),
                        vk::Offset3D {
                            x: pw as i32,
                            y: ph as i32,
                            z: 1,
                        },
                    ]);
                self.device.cmd_blit_image(
                    cb,
                    src_img,
                    vk::ImageLayout::GENERAL,
                    dst_img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[blit],
                    vk::Filter::LINEAR,
                );
                let to_src = vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(dst_img)
                    .subresource_range(COLOR_RANGE);
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().image_memory_barriers(&[to_src]),
                );
                self.device.cmd_copy_image_to_buffer(
                    cb,
                    dst_img,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    readback.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(layers)
                        .image_extent(vk::Extent3D {
                            width: pw,
                            height: ph,
                            depth: 1,
                        })],
                );
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
                self.device.end_command_buffer(cb)?;
                self.reset_and_submit_slot(
                    0,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&[
                        vk::CommandBufferSubmitInfo::default().command_buffer(cb),
                    ])],
                )?;
                submitted = true;
                self.wait_slot_fence(0)?;
                submitted = false;
                let mapped = self.device.map_memory(
                    readback.memory,
                    0,
                    readback.size,
                    vk::MemoryMapFlags::empty(),
                )?;
                let bgra = std::slice::from_raw_parts(mapped.cast::<u8>(), byte_size as usize);
                let mut rgb = Vec::with_capacity((pw * ph * 3) as usize);
                for px in bgra.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&[px[2], px[1], px[0]]);
                }
                self.device.unmap_memory(readback.memory);
                Ok(rgb)
            })();
            if !submitted {
                self.device.destroy_image(dst_img, None);
                self.device.free_memory(dst_mem, None);
                self.device.destroy_buffer(readback.handle, None);
                self.device.free_memory(readback.memory, None);
            }
            result.map(Some)
        }
    }
    /// Copies `size` bytes of the video output buffer or of an image in `GENERAL` layout to
    /// host memory, once every frame in flight is done.
    fn read_back(
        &self,
        size: u64,
        source_buffer: Option<vk::Buffer>,
        source_image: Option<(vk::Image, [u32; 2])>,
    ) -> Res<Vec<u8>> {
        unsafe {
            self.wait_all_fences()?;
            // Readback serves --dump-frame and the start screen's frame of a file left; normal
            // rendering never crosses host RGB memory.
            let readback = self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST)?;
            let cb = self.cmds[0];
            let mut submitted = false;
            let result = (|| -> Res<Vec<u8>> {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                if let Some((image, extent)) = source_image {
                    self.device.cmd_copy_image_to_buffer(
                        cb,
                        image,
                        vk::ImageLayout::GENERAL,
                        readback.handle,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(
                                vk::ImageSubresourceLayers::default()
                                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                                    .layer_count(1),
                            )
                            .image_extent(vk::Extent3D {
                                width: extent[0],
                                height: extent[1],
                                depth: 1,
                            })],
                    );
                } else {
                    self.device.cmd_copy_buffer(
                        cb,
                        source_buffer.unwrap(),
                        readback.handle,
                        &[vk::BufferCopy::default().size(size)],
                    );
                }
                self.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
                self.device.end_command_buffer(cb)?;
                self.reset_and_submit_slot(
                    0,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&[
                        vk::CommandBufferSubmitInfo::default().command_buffer(cb),
                    ])],
                )?;
                submitted = true;
                self.wait_slot_fence(0)?;
                submitted = false;
                let mapped = self.device.map_memory(
                    readback.memory,
                    0,
                    readback.size,
                    vk::MemoryMapFlags::empty(),
                )?;
                let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), readback.size as usize)
                    .to_vec();
                self.device.unmap_memory(readback.memory);
                Ok(bytes)
            })();
            if !submitted {
                self.device.destroy_buffer(readback.handle, None);
                self.device.free_memory(readback.memory, None);
            }
            result
        }
    }
    pub(super) fn destroy_video(&mut self) {
        self.video_pts = None;
        if let Some(v) = self.video.take() {
            if let Some(c) = v.composition {
                self.destroy_composition(c);
            }
            unsafe {
                self.device.destroy_pipeline(v.pipeline, None);
                self.device.destroy_pipeline(v.scaled, None);
                self.device.destroy_pipeline(v.steady_blend, None);
                if let Some(b) = v.steady_a {
                    self.device.destroy_buffer(b.handle, None);
                    self.device.free_memory(b.memory, None);
                }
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

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = (bits >> 10) & 0x1f;
    let mant = bits & 0x3ff;
    let fbits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = -14i32;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3ff;
            sign | (((e + 127) as u32) << 23) | (u32::from(m) << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (u32::from(mant) << 13)
    } else {
        sign | ((u32::from(exp) + 112) << 23) | (u32::from(mant) << 13)
    };
    f32::from_bits(fbits)
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let x = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

fn decode_encoded_to_rgba8(bytes: &[u8], format: vk::Format, extent: [u32; 2]) -> Option<Vec<u8>> {
    let pixels = (extent[0] as usize).checked_mul(extent[1] as usize)?;
    match format {
        vk::Format::R8G8B8A8_UNORM => {
            if bytes.len() != pixels.checked_mul(4)? {
                return None;
            }
            Some(bytes.to_vec())
        }
        vk::Format::A2B10G10R10_UNORM_PACK32 => {
            if bytes.len() != pixels.checked_mul(4)? {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in bytes.as_chunks::<4>().0 {
                let px = u32::from_le_bytes(*chunk);
                let r = (((px & 0x3ff) * 255 + 511) / 1023) as u8;
                let g = ((((px >> 10) & 0x3ff) * 255 + 511) / 1023) as u8;
                let b = ((((px >> 20) & 0x3ff) * 255 + 511) / 1023) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Some(out)
        }
        vk::Format::R16G16B16A16_SFLOAT => {
            if bytes.len() != pixels.checked_mul(8)? {
                return None;
            }
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in bytes.as_chunks::<8>().0 {
                let mut r = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                let mut g = f16_to_f32(u16::from_le_bytes([chunk[2], chunk[3]]));
                let mut b = f16_to_f32(u16::from_le_bytes([chunk[4], chunk[5]]));
                let peak = r.max(g).max(b);
                if peak.is_finite() && peak > 1.0 {
                    let shoulder = 0.85 + 0.15 * (1.0 - (-(peak - 0.85) / 0.5).exp());
                    let scale = shoulder / peak;
                    r *= scale;
                    g *= scale;
                    b *= scale;
                }
                out.extend_from_slice(&[
                    linear_to_srgb_u8(r),
                    linear_to_srgb_u8(g),
                    linear_to_srgb_u8(b),
                    255,
                ]);
            }
            Some(out)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_encoded_to_rgba8, vk};

    #[test]
    fn decode_encoded_handles_rgb10a2_and_f16() {
        let rgb10: u32 = 1023 | (512 << 10) | (3 << 30);
        let out10 = decode_encoded_to_rgba8(
            &rgb10.to_le_bytes(),
            vk::Format::A2B10G10R10_UNORM_PACK32,
            [1, 1],
        )
        .unwrap();
        assert_eq!(out10, vec![255, 128, 0, 255]);

        // f16: 1.0 = 0x3c00, 0.2140 = ~0x32d6 (~0.50 sRGB), 0.0 = 0x0000
        let mut f16_px = Vec::new();
        for bits in [0x3c00u16, 0x32d6u16, 0x0000u16, 0x3c00u16] {
            f16_px.extend_from_slice(&bits.to_le_bytes());
        }
        let out16 =
            decode_encoded_to_rgba8(&f16_px, vk::Format::R16G16B16A16_SFLOAT, [1, 1]).unwrap();
        assert_eq!(out16[0], 255);
        assert!((out16[1] as i32 - 127).abs() <= 2);
        assert_eq!(out16[2], 0);
        assert_eq!(out16[3], 255);
    }
    use super::*;
    use ash::vk::Handle as _;
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::ffi::{CStr, c_void};

    #[test]
    fn only_the_same_picture_in_the_same_storage_can_skip_upload() {
        let cpu = (1, false);
        let gpu = (1, true);
        assert!(!needs_upload(Some(gpu), gpu, false));
        assert!(needs_upload(Some(gpu), (2, true), false));
        assert!(needs_upload(Some(cpu), gpu, false));
        assert!(needs_upload(Some(gpu), cpu, false));
        assert!(needs_upload(Some(cpu), cpu, true));
    }

    #[test]
    fn repeated_frame_and_unchanged_overlay_reuse_composition() {
        assert!(!needs_composition(false, false, false, Some(false)));
        assert!(!needs_composition(false, false, true, Some(true)));
    }

    #[test]
    fn frame_overlay_visibility_and_cache_invalidation_rebuild_composition() {
        assert!(needs_composition(true, false, false, Some(false)));
        assert!(needs_composition(false, true, true, Some(true)));
        assert!(needs_composition(false, false, false, Some(true)));
        assert!(needs_composition(false, false, true, Some(false)));
        assert!(needs_composition(false, false, false, None));
    }

    #[derive(Default)]
    struct Live {
        next: u64,
        fail: usize,
        creates: usize,
        handles: BTreeSet<u64>,
    }
    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }
    fn alloc_handle() -> Result<u64, vk::Result> {
        LIVE.with_borrow_mut(|s| {
            s.creates += 1;
            if s.fail == s.creates {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            s.next += 1;
            s.handles.insert(s.next);
            Ok(s.next)
        })
    }
    fn free_handle(h: u64) {
        if h != 0 {
            LIVE.with_borrow_mut(|s| {
                assert!(s.handles.remove(&h), "double or unknown destroy {h}");
            });
        }
    }
    unsafe extern "system" fn create_dsl(
        _: vk::Device,
        _: *const vk::DescriptorSetLayoutCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::DescriptorSetLayout,
    ) -> vk::Result {
        match alloc_handle() {
            Ok(h) => {
                unsafe { *out = vk::DescriptorSetLayout::from_raw(h) };
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn destroy_dsl(
        _: vk::Device,
        h: vk::DescriptorSetLayout,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn create_pl(
        _: vk::Device,
        _: *const vk::PipelineLayoutCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::PipelineLayout,
    ) -> vk::Result {
        match alloc_handle() {
            Ok(h) => {
                unsafe { *out = vk::PipelineLayout::from_raw(h) };
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn destroy_pl(
        _: vk::Device,
        h: vk::PipelineLayout,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn create_sm(
        _: vk::Device,
        _: *const vk::ShaderModuleCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::ShaderModule,
    ) -> vk::Result {
        match alloc_handle() {
            Ok(h) => {
                unsafe { *out = vk::ShaderModule::from_raw(h) };
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn destroy_sm(
        _: vk::Device,
        h: vk::ShaderModule,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn create_cp(
        _: vk::Device,
        _: vk::PipelineCache,
        count: u32,
        _: *const vk::ComputePipelineCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::Pipeline,
    ) -> vk::Result {
        let mut made = 0u32;
        for i in 0..count {
            match alloc_handle() {
                Ok(h) => {
                    unsafe { *out.add(i as usize) = vk::Pipeline::from_raw(h) };
                    made += 1;
                }
                Err(e) => {
                    for j in made..count {
                        unsafe { *out.add(j as usize) = vk::Pipeline::null() };
                    }
                    return e;
                }
            }
        }
        vk::Result::SUCCESS
    }
    unsafe extern "system" fn destroy_p(
        _: vk::Device,
        h: vk::Pipeline,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn create_dp(
        _: vk::Device,
        _: *const vk::DescriptorPoolCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::DescriptorPool,
    ) -> vk::Result {
        match alloc_handle() {
            Ok(h) => {
                unsafe { *out = vk::DescriptorPool::from_raw(h) };
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn destroy_dp(
        _: vk::Device,
        h: vk::DescriptorPool,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn alloc_ds(
        _: vk::Device,
        info: *const vk::DescriptorSetAllocateInfo<'_>,
        out: *mut vk::DescriptorSet,
    ) -> vk::Result {
        match alloc_handle() {
            Ok(h) => {
                // Descriptor sets are freed implicitly when their pool is destroyed.
                LIVE.with_borrow_mut(|s| {
                    s.handles.remove(&h);
                });
                let count = unsafe { (*info).descriptor_set_count } as usize;
                for i in 0..count {
                    unsafe { *out.add(i) = vk::DescriptorSet::from_raw(h + i as u64) };
                }
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn update_ds(
        _: vk::Device,
        _: u32,
        _: *const vk::WriteDescriptorSet<'_>,
        _: u32,
        _: *const vk::CopyDescriptorSet<'_>,
    ) {
    }
    unsafe extern "system" fn destroy_buf(
        _: vk::Device,
        h: vk::Buffer,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn destroy_img(
        _: vk::Device,
        h: vk::Image,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }
    unsafe extern "system" fn free_mem(
        _: vk::Device,
        h: vk::DeviceMemory,
        _: *const vk::AllocationCallbacks,
    ) {
        free_handle(h.as_raw());
    }

    fn fake_device() -> ash::Device {
        fn lookup(name: &CStr) -> *const c_void {
            match name.to_bytes() {
                b"vkCreateDescriptorSetLayout" => create_dsl as *const c_void,
                b"vkDestroyDescriptorSetLayout" => destroy_dsl as *const c_void,
                b"vkCreatePipelineLayout" => create_pl as *const c_void,
                b"vkDestroyPipelineLayout" => destroy_pl as *const c_void,
                b"vkCreateShaderModule" => create_sm as *const c_void,
                b"vkDestroyShaderModule" => destroy_sm as *const c_void,
                b"vkCreateComputePipelines" => create_cp as *const c_void,
                b"vkDestroyPipeline" => destroy_p as *const c_void,
                b"vkCreateDescriptorPool" => create_dp as *const c_void,
                b"vkDestroyDescriptorPool" => destroy_dp as *const c_void,
                b"vkAllocateDescriptorSets" => alloc_ds as *const c_void,
                b"vkUpdateDescriptorSets" => update_ds as *const c_void,
                b"vkDestroyBuffer" => destroy_buf as *const c_void,
                b"vkDestroyImage" => destroy_img as *const c_void,
                b"vkFreeMemory" => free_mem as *const c_void,
                _ => std::ptr::null(),
            }
        }
        unsafe { ash::Device::load_with(lookup, vk::Device::null()) }
    }

    #[test]
    fn recoverable_video_creation_failure_releases_every_partial_resource_and_preserves_foreign_handles()
     {
        let device = fake_device();
        // 8 creation steps: dsl(1), layout(2), shader1(3), shader2(4), pipeline1(5), pipeline2(6), pool(7), set(8).
        for fail in 0..=8 {
            LIVE.with_borrow_mut(|s| {
                *s = Live {
                    next: 10,
                    fail,
                    creates: 0,
                    handles: BTreeSet::from([1, 2, 3, 4, 900]),
                };
            });
            let result = create_video_on(
                &device,
                vk::PipelineCache::null(),
                Buffer {
                    handle: vk::Buffer::from_raw(1),
                    memory: vk::DeviceMemory::from_raw(2),
                    size: 4096,
                },
                (vk::Image::from_raw(3), vk::DeviceMemory::from_raw(4)),
                64,
                64,
            );
            if fail == 0 {
                let v = result.expect("create_video_on succeeds with no fault");
                unsafe {
                    device.destroy_pipeline(v.pipeline, None);
                    device.destroy_pipeline(v.scaled, None);
                    device.destroy_pipeline(v.steady_blend, None);
                    device.destroy_pipeline_layout(v.layout, None);
                    device.destroy_descriptor_pool(v.pool, None);
                    device.destroy_descriptor_set_layout(v.descriptor_layout, None);
                    device.destroy_image(v.image, None);
                    device.free_memory(v.memory, None);
                    device.destroy_buffer(v.output.handle, None);
                    device.free_memory(v.output.memory, None);
                }
            } else {
                assert!(result.is_err(), "failure injection {fail} did not fire");
            }
            LIVE.with_borrow(|s| {
                assert_eq!(
                    s.handles,
                    BTreeSet::from([900]),
                    "Vulkan handle leak at create_video step {fail}"
                );
            });
        }
    }
}
