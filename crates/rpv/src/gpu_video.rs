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
const PARAMS: usize = 16;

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
    pipeline: vk::Pipeline,
    scaled: vk::Pipeline,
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
            pipeline: vk::Pipeline::null(),
            scaled: vk::Pipeline::null(),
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
            if self.pipeline != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if self.scaled != vk::Pipeline::null() {
                self.device.destroy_pipeline(self.scaled, None);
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
        let bindings: Vec<_> = (0..5)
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
        guard.shader = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
        guard.scaled_shader = device.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&scaled_words),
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
        let sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 2 * FRAMES_IN_FLIGHT as u32,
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
        let writes: [vk::WriteDescriptorSet<'_>; FRAMES_IN_FLIGHT] = std::array::from_fn(|i| {
            vk::WriteDescriptorSet::default()
                .dst_set(sets[i])
                .dst_binding(3)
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
        self.with_pipeline_cache(|cache| {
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

    fn prepare_classic_video(&mut self, frame: &Frame) -> Res<()> {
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
            let mut video = self.create_video(width, height)?;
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
            let composition = self.create_composition()?;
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
        let hold = std::mem::take(&mut self.hold_still);
        self.still = false;
        self.black_drawn = false;
        if self.quality_enabled && frame.rotation_degrees() == 0 {
            let drawn = self.draw_quality(frame, synth, overlay, allow_gentle_cleanup, hold);
            if drawn.is_err()
                && let Some(q) = self.quality.as_mut()
            {
                q.pipeline.forget_shift();
            }
            return drawn;
        }
        self.quality_rotated = self.quality_enabled;
        let f = self.frame;
        self.wait_slot_fence(f)?;
        self.quality_neural.camera_rife.in_flight_video[f].clear();
        if let Some(v) = self.video.as_mut() {
            v.retained[f] = None;
        }
        // A seek or an open on the classic path: "rife2x" starts over, as on the quality one.
        if self.video_pts.is_none() {
            self.paired_event(rpv::neural_slices::PairedEvent::Seek);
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
        let picture = match cr_synth {
            Some((cs, _, _)) => (cs.id, true),
            None => (frame.identity(), matches!(frame, Frame::Gpu(_))),
        };
        let upload = needs_upload(
            self.video.as_ref().unwrap().picture,
            picture,
            self.video_pts.is_none(),
        );
        let need_shifted = self.lock_shift.is_some()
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
            let shifted = self.create_shifted(v, extent)?;
            self.video
                .as_mut()
                .unwrap()
                .composition
                .as_mut()
                .unwrap()
                .shifted = Some(shifted);
        }
        let c = self.video.as_ref().unwrap().composition.as_ref().unwrap();
        let compose = needs_composition(upload, self.overlay_dirty, overlay.is_some(), c.visible)
            || c.shift != self.lock_shift;
        // Held and unchanged: the screen already shows this picture.
        if hold && !upload && !compose && !self.must_present && !self.paired_engaged() {
            self.still = true;
            self.missed.hold(self.present_id + 1);
            return Ok(vec![]);
        }
        let cpu = if upload && cr_synth.is_none() {
            match frame {
                Frame::Cpu(f_cpu) => Some(rpv::planar::layout_of(f_cpu)?),
                _ => None,
            }
        } else {
            None
        };
        if let (Frame::Cpu(f_cpu), Some((u, total))) = (frame, &cpu) {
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
                let p = self.create_planes(u, *total)?;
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
        let resolved = frame.metadata().resolve_for(depth as u8, height);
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
        ];
        if cr_synth.is_none() && (upload || (compose && self.lock_shift.is_some())) {
            let v = self.video.as_mut().unwrap();
            if upload {
                v.latest = match frame {
                    Frame::Gpu(g) => Some(g.clone()),
                    _ => None,
                };
            }
            v.retained[f] = match frame {
                Frame::Gpu(g) => Some(g.clone()),
                _ => v.latest.clone(),
            };
            let (views, layout) = match frame {
                Frame::Gpu(g) => ([g.luma, g.chroma, g.chroma], vk::ImageLayout::GENERAL),
                Frame::Cpu(_) => (
                    v.upload.as_ref().unwrap().views,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ),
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
                if upload
                    && let Some((cs, frame_a, frame_b)) = cr_synth
                {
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
                    let [x, y, w, h] =
                        rpv::display_shape::rect([e.width, e.height], [disp_w, disp_h], shape);
                    // The camera lock moves the picture by a fraction of a pixel: drawn at the
                    // rectangle by the same bilinear filter, then blitted 1:1.
                    let (source, size, filter) = match (self.lock_shift, cached.shifted.as_ref()) {
                        (Some(shift), Some(moved)) => {
                            let mut words = params;
                            words[12..].copy_from_slice(&[
                                w as u32,
                                h as u32,
                                (-shift[0]).to_bits(),
                                (-shift[1]).to_bits(),
                            ]);
                            self.draw_shifted(cb, v, f, moved, &words);
                            (moved.image, [w, h], vk::Filter::NEAREST)
                        }
                        _ => (v.image, [disp_w as i32, disp_h as i32], vk::Filter::LINEAR),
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
                                            .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                    );
                                }
                            }
                        }
                    } else if let Frame::Gpu(frame) = frame {
                        waits.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(frame.ready.0)
                                .value(frame.ready.1)
                                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                        );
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
        let c = self.video.as_mut().unwrap().composition.as_mut().unwrap();
        c.visible = Some(overlay.is_some());
        c.shift = self.lock_shift;
        self.video.as_mut().unwrap().picture = Some(picture);
        self.video_pts = Some(pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
    /// Records the `scaled` pass into `moved`'s image (TRANSFER_SRC_OPTIMAL afterwards).
    unsafe fn draw_shifted(
        &self,
        cb: vk::CommandBuffer,
        v: &VideoGpu,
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
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, v.scaled);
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
        if self.quality_enabled && !self.quality_rotated {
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

#[cfg(test)]
mod tests {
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
