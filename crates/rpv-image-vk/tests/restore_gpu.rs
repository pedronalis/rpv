//! Real production passes; invoked only by the dispatcher's screen/GPU guardian.
use ash::vk;
use ash::vk::TaggedStructure;
use rpv_image::{
    Filter, Target, ToneDomain, ToneMap,
    restore::{self, Deband},
};
use rpv_image_vk::{
    graph::{Packing, Plan, Settings, Source},
    production::{DeviceOwner, Input, Pipeline, SourceViews},
};
use std::{
    ffi::{CStr, c_void},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "restore/captures.rs"]
mod captures;
#[path = "restore/contour.rs"]
mod contour;
#[path = "restore/deblock.rs"]
mod deblock;
#[path = "restore/denoise.rs"]
mod denoise;
#[path = "restore/edge.rs"]
mod edge;
#[path = "restore/guard.rs"]
mod guard;
#[path = "restore/legacy.rs"]
mod legacy;
#[path = "restore/neural.rs"]
mod neural;
#[path = "restore/proofs.rs"]
mod proofs;
#[path = "restore/subsampling.rs"]
mod subsampling;

// Match the other GPU proofs' local validation runtime without mutating the
// multi-threaded Rust test harness environment. The child remains in the
// screen guardian's owned process group and executes exactly one ignored test.
fn guarded_device(test: &str) -> Option<Arc<Device>> {
    if std::env::var_os("RPV_RESTORE_GPU_CHILD").is_some() {
        return Some(Device::new());
    }
    let runtime =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/vulkan-validation/usr");
    let mut libraries = vec![runtime.join("lib64")];
    if let Some(value) = std::env::var_os("LD_LIBRARY_PATH") {
        libraries.extend(std::env::split_paths(&value));
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            test,
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("RPV_RESTORE_GPU_CHILD", "1")
        .env(
            "VK_LAYER_PATH",
            runtime.join("share/vulkan/explicit_layer.d"),
        )
        .env("LD_LIBRARY_PATH", std::env::join_paths(libraries).unwrap())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed; 0 failed"),
        "guarded GPU child failed: {}",
        output.status
    );
    None
}

struct Device {
    _entry: ash::Entry,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    family: u32,
    debug: ash::ext::debug_utils::Instance,
    messenger: vk::DebugUtilsMessengerEXT,
    errors: Arc<AtomicUsize>,
    /// shaderInt8 and shaderIntegerDotProduct were enabled (the network's int8 path).
    int8: bool,
    storage16: bool,
}
// This oracle owns the device until every pipeline and submission is retired.
unsafe impl DeviceOwner for Device {
    fn device(&self) -> &ash::Device {
        &self.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical)
        }
    }
    fn format(&self, format: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.instance
                .get_physical_device_format_properties(self.physical, format)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe {
            self.instance
                .get_physical_device_properties(self.physical)
                .limits
        }
    }
    fn int8_dot_enabled(&self) -> bool {
        self.int8
    }
    fn storage16_enabled(&self) -> bool {
        self.storage16
    }
    fn check(&self) -> rpv_image_vk::Result<()> {
        if self.errors.load(Ordering::SeqCst) == 0 {
            Ok(())
        } else {
            Err(rpv_image_vk::Error::Invalid(
                "restore oracle Vulkan validation",
            ))
        }
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        Some((
            unsafe { self.device.get_device_queue(self.family, 0) },
            self.family,
        ))
    }
}
impl Device {
    fn new() -> Arc<Self> {
        // The test binary is launched by placa.sh, never by a CPU test worker.
        assert!(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../AGENTS.md")
                .exists()
        );
        unsafe {
            let entry = ash::Entry::load().unwrap();
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default()
                        .application_info(
                            &vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3),
                        )
                        .enabled_layer_names(&[c"VK_LAYER_KHRONOS_validation".as_ptr()])
                        .enabled_extension_names(&[ash::ext::debug_utils::NAME.as_ptr()]),
                    None,
                )
                .unwrap();
            let debug = ash::ext::debug_utils::Instance::load(&entry, &instance);
            let errors = Arc::new(AtomicUsize::new(0));
            let messenger = debug
                .create_debug_utils_messenger(
                    &vk::DebugUtilsMessengerCreateInfoEXT::default()
                        .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
                        .message_type(
                            vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                                | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                                | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                        )
                        .pfn_user_callback(Some(validation))
                        .user_data(Arc::as_ptr(&errors) as *mut c_void),
                    None,
                )
                .unwrap();
            let physical = instance
                .enumerate_physical_devices()
                .unwrap()
                .into_iter()
                .find(|p| {
                    // RPV_RESTORE_CPU_DEVICE: a software renderer checks the picture (never the
                    // cost) while the card is busy; run it through the CPU guard.
                    let kind = instance.get_physical_device_properties(*p).device_type;
                    kind == vk::PhysicalDeviceType::DISCRETE_GPU
                        || (kind == vk::PhysicalDeviceType::CPU
                            && std::env::var_os("RPV_RESTORE_CPU_DEVICE").is_some())
                })
                .unwrap();
            let family = instance
                .get_physical_device_queue_family_properties(physical)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
                .unwrap() as u32;
            let storage16 = instance
                .get_physical_device_features(physical)
                .shader_storage_image_extended_formats
                != 0;
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .shader_storage_image_extended_formats(storage16);
            let mut have12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut have13 = vk::PhysicalDeviceVulkan13Features::default();
            instance.get_physical_device_features2(
                physical,
                &mut vk::PhysicalDeviceFeatures2::default()
                    .push(&mut have12)
                    .push(&mut have13),
            );
            let int8 = have12.shader_int8 != 0 && have13.shader_integer_dot_product != 0;
            let mut features = vk::PhysicalDeviceVulkan13Features::default()
                .synchronization2(true)
                .shader_integer_dot_product(int8);
            let mut features12 = vk::PhysicalDeviceVulkan12Features::default().shader_int8(int8);
            let device = instance
                .create_device(
                    physical,
                    &vk::DeviceCreateInfo::default()
                        .queue_create_infos(&[vk::DeviceQueueCreateInfo::default()
                            .queue_family_index(family)
                            .queue_priorities(&[1.0])])
                        .enabled_features(&enabled_features)
                        .push(&mut features)
                        .push(&mut features12),
                    None,
                )
                .unwrap();
            Arc::new(Self {
                _entry: entry,
                instance,
                physical,
                device,
                family,
                debug,
                messenger,
                errors,
                int8,
                storage16,
            })
        }
    }
    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> u32 {
        let m = self.memory();
        (0..m.memory_type_count)
            .find(|i| {
                bits & (1 << i) != 0 && m.memory_types[*i as usize].property_flags.contains(flags)
            })
            .unwrap()
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            self.device.device_wait_idle().unwrap();
            self.device.destroy_device(None);
            self.debug
                .destroy_debug_utils_messenger(self.messenger, None);
            self.instance.destroy_instance(None);
            assert_eq!(
                self.errors.load(Ordering::SeqCst),
                0,
                "Vulkan validation, including teardown"
            );
        }
    }
}
unsafe extern "system" fn validation(
    _: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    unsafe {
        (*(user as *const AtomicUsize)).fetch_add(1, Ordering::SeqCst);
        eprintln!("{}", CStr::from_ptr((*data).p_message).to_string_lossy());
    }
    vk::FALSE
}
struct Buffer {
    ctx: Arc<Device>,
    handle: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
}
impl Buffer {
    fn new(ctx: Arc<Device>, size: u64) -> Self {
        unsafe {
            let d = &ctx.device;
            let handle = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(
                        vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::STORAGE_BUFFER,
                    ),
                    None,
                )
                .unwrap();
            let req = d.get_buffer_memory_requirements(handle);
            let memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ctx.memory_type(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )),
                    None,
                )
                .unwrap();
            d.bind_buffer_memory(handle, memory, 0).unwrap();
            Self {
                ctx,
                handle,
                memory,
                size,
            }
        }
    }
    fn bytes(&self) -> Vec<u8> {
        unsafe {
            let d = &self.ctx.device;
            let p = d
                .map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty())
                .unwrap();
            let v = std::slice::from_raw_parts(p.cast::<u8>(), self.size as usize).to_vec();
            d.unmap_memory(self.memory);
            v
        }
    }
    fn write(&self, bytes: &[u8]) {
        unsafe {
            assert!(bytes.len() as u64 <= self.size);
            let d = &self.ctx.device;
            let p = d
                .map_memory(self.memory, 0, self.size, vk::MemoryMapFlags::empty())
                .unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            d.unmap_memory(self.memory);
        }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_buffer(self.handle, None);
            self.ctx.device.free_memory(self.memory, None);
        }
    }
}
struct Image {
    ctx: Arc<Device>,
    handle: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}
impl Image {
    fn new(ctx: Arc<Device>, extent: [u32; 2], format: vk::Format) -> Self {
        unsafe {
            let d = &ctx.device;
            let handle = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width: extent[0],
                            height: extent[1],
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(
                            vk::ImageUsageFlags::TRANSFER_DST
                                | vk::ImageUsageFlags::TRANSFER_SRC
                                | vk::ImageUsageFlags::STORAGE
                                | vk::ImageUsageFlags::SAMPLED,
                        ),
                    None,
                )
                .unwrap();
            let req = d.get_image_memory_requirements(handle);
            let memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ctx.memory_type(
                            req.memory_type_bits,
                            vk::MemoryPropertyFlags::DEVICE_LOCAL,
                        )),
                    None,
                )
                .unwrap();
            d.bind_image_memory(handle, memory, 0).unwrap();
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(handle)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(range()),
                    None,
                )
                .unwrap();
            Self {
                ctx,
                handle,
                memory,
                view,
            }
        }
    }
}
impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.handle, None);
            d.free_memory(self.memory, None);
        }
    }
}
fn range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}
fn submit(ctx: &Device, record: impl FnOnce(vk::CommandBuffer)) {
    unsafe {
        let d = &ctx.device;
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
                None,
            )
            .unwrap();
        let cb = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        record(cb);
        d.end_command_buffer(cb).unwrap();
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();
        d.queue_submit(
            d.get_device_queue(ctx.family, 0),
            &[vk::SubmitInfo::default().command_buffers(&[cb])],
            fence,
        )
        .unwrap();
        d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
    }
}
fn upload(ctx: Arc<Device>, bytes: &[u8], depth: u8, extent: [u32; 2]) -> Vec<Image> {
    let wide = depth == 10;
    let y_bytes = (extent[0] * extent[1]) as usize * if wide { 2 } else { 1 };
    let uv_offset = y_bytes.next_multiple_of(4);
    let mut staging = bytes[..y_bytes].to_vec();
    staging.resize(uv_offset, 0);
    staging.extend_from_slice(&bytes[y_bytes..]);
    let buffer = Buffer::new(ctx.clone(), staging.len() as u64);
    buffer.write(&staging);
    let images = vec![
        Image::new(
            ctx.clone(),
            extent,
            if wide {
                vk::Format::R16_UNORM
            } else {
                vk::Format::R8_UNORM
            },
        ),
        Image::new(
            ctx.clone(),
            [extent[0].div_ceil(2), extent[1].div_ceil(2)],
            if wide {
                vk::Format::R16G16_UNORM
            } else {
                vk::Format::R8G8_UNORM
            },
        ),
    ];
    submit(&ctx, |cb| unsafe {
        let d = &ctx.device;
        for (i, image) in images.iter().enumerate() {
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&[
                    vk::ImageMemoryBarrier2::default()
                        .image(image.handle)
                        .subresource_range(range())
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                        .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
                ]),
            );
            d.cmd_copy_buffer_to_image(
                cb,
                buffer.handle,
                image.handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .buffer_offset(if i == 0 { 0 } else { uv_offset as u64 })
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: if i == 0 {
                            extent[0]
                        } else {
                            extent[0].div_ceil(2)
                        },
                        height: if i == 0 {
                            extent[1]
                        } else {
                            extent[1].div_ceil(2)
                        },
                        depth: 1,
                    })],
            );
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&[
                    vk::ImageMemoryBarrier2::default()
                        .image(image.handle)
                        .subresource_range(range())
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_READ),
                ]),
            );
        }
    });
    images
}
fn settings(extent: [u32; 2], depth: u8, on: bool) -> Settings {
    Settings {
        source: Source {
            extent,
            crop: [0, 0],
            visible: extent,
            subsampling: [1, 1],
            packing: if depth == 8 {
                Packing::Nv12
            } else {
                Packing::P010
            },
            depth,
        },
        output: extent,
        canvas: extent,
        origin: [0, 0],
        color: rpv_image::metadata::sdr_preset(depth),
        target: Target::sdr(203.0),
        source_peak_nits: 203.0,
        filter: Filter::PolarCubic,
        tone: ToneMap::Bt2390,
        tone_domain: ToneDomain::Channel,
        antiring: 1.0,
        dither: false,
        deband: rpv_image::noise::Deband {
            enabled: on,
            ..Default::default()
        },
        deblock: false,
        clean: false,
        dering: false,
        denoise: false,
        guard: false,
        edge: false,
        neural: false,
        chroma_guided: false,
        measure_peak: false,
        linear_fp16: false,
        soft_gamut: false,
    }
}
fn fixture(extent: [u32; 2], depth: u8) -> ([Vec<f64>; 3], Vec<u8>) {
    let [w, h] = extent;
    let planes = std::array::from_fn(|c| {
        (0..if c == 0 {
            w * h
        } else {
            w.div_ceil(2) * h.div_ceil(2)
        })
            .map(|i| {
                let base = if c == 0 {
                    80 + (i % w / 24) % 8
                } else {
                    124 + (i % 16) / 4
                };
                f64::from(base << (depth - 8))
            })
            .collect::<Vec<_>>()
    });
    let mut bytes = vec![];
    let mut put = |v: f64| {
        if depth == 8 {
            bytes.push(v as u8)
        } else {
            bytes.extend_from_slice(&((v as u16) << 6).to_le_bytes())
        }
    };
    for &v in &planes[0] {
        put(v);
    }
    for (&cb, &cr) in planes[1].iter().zip(&planes[2]) {
        put(cb);
        put(cr);
    }
    (planes, bytes)
}
fn run(
    ctx: Arc<Device>,
    s: Settings,
    bytes: &[u8],
    seed: u64,
    native: bool,
) -> (Option<Vec<u32>>, Vec<u8>, Vec<u8>) {
    run_quantized(
        ctx,
        s,
        bytes,
        seed,
        native,
        Some(restore::level::Quantizer::h26x(
            restore::level::Codec::Hevc,
            40,
        )),
    )
}
fn run_quantized(
    ctx: Arc<Device>,
    s: Settings,
    bytes: &[u8],
    seed: u64,
    native: bool,
    quantizer: Option<restore::level::Quantizer>,
) -> (Option<Vec<u32>>, Vec<u8>, Vec<u8>) {
    run_grained(ctx, s, bytes, seed, native, quantizer, (None, false))
}
fn run_grained(
    ctx: Arc<Device>,
    s: Settings,
    bytes: &[u8],
    seed: u64,
    native: bool,
    quantizer: Option<restore::level::Quantizer>,
    grain: (Option<&restore::grain::Model>, bool),
) -> (Option<Vec<u32>>, Vec<u8>, Vec<u8>) {
    run_floored(ctx, s, bytes, seed, native, quantizer, grain, &[0.0; 8])
}
#[allow(clippy::too_many_arguments)]
fn run_floored(
    ctx: Arc<Device>,
    s: Settings,
    bytes: &[u8],
    seed: u64,
    native: bool,
    quantizer: Option<restore::level::Quantizer>,
    grain: (Option<&restore::grain::Model>, bool),
    floor: &[f64; 8],
) -> (Option<Vec<u32>>, Vec<u8>, Vec<u8>) {
    let (model, stream_grain) = grain;
    let images = if native {
        upload(ctx.clone(), bytes, s.source.depth, s.source.extent)
    } else {
        vec![]
    };
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    let output = Buffer::new(ctx.clone(), u64::from(s.canvas[0] * s.canvas[1]) * 4);
    unsafe {
        p.prepare(
            if native {
                Input::Gpu(SourceViews {
                    views: [images[0].view, images[1].view, images[1].view],
                    layout: vk::ImageLayout::GENERAL,
                })
            } else {
                Input::Cpu(bytes)
            },
            seed,
        )
        .unwrap();
    }
    assert_eq!(p.compression_strength(), 0.0);
    let allocation = p.allocated_bytes();
    p.set_guard_floor(floor);
    unsafe {
        p.prepare_frame(Input::Retained, seed, quantizer, 0.0, model.is_some())
            .unwrap();
    }
    unsafe {
        p.set_grain(model.is_some(), model, stream_grain).unwrap();
    }
    let strength = p.compression_strength();
    assert_eq!(strength > 0.0, restore::level::force(quantizer) > 0.0);
    let compact = p
        .restored_buffer()
        .filter(|_| {
            s.source.visible == s.output
                && (s.deband.enabled
                    || s.deblock
                    || s.dering
                    || s.denoise
                    || (s.clean && strength > 0.0))
        })
        .map(|(_, size)| Buffer::new(ctx.clone(), size));
    assert_eq!(p.settings(), &s);
    assert_eq!(
        p.allocated_bytes(),
        allocation,
        "quantizer changes must not allocate or rebuild the pipeline"
    );
    let draw = |p: &mut Pipeline| {
        submit(&ctx, |cb| unsafe {
            p.record_video(cb).unwrap();
            p.record_encode(cb).unwrap();
            if let Some(compact) = &compact {
                ctx.device.cmd_copy_buffer(
                    cb,
                    p.restored_buffer().unwrap().0,
                    compact.handle,
                    &[vk::BufferCopy::default().size(compact.size)],
                );
            }
            ctx.device.cmd_copy_image_to_buffer(
                cb,
                p.encoded().0,
                vk::ImageLayout::GENERAL,
                output.handle,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: s.canvas[0],
                        height: s.canvas[1],
                        depth: 1,
                    })],
            );
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
            );
        });
    };
    draw(&mut p);
    let read_compact = || {
        compact.as_ref().map(|b| {
            b.bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| u32::from_le_bytes(*v))
                .collect::<Vec<_>>()
        })
    };
    let restored = read_compact();
    let encoded = output.bytes();
    unsafe {
        p.prepare_frame(Input::Retained, seed, quantizer, 10.0, model.is_some())
            .unwrap();
    }
    assert_eq!(p.compression_strength(), strength);
    unsafe {
        p.set_grain(model.is_some(), model, stream_grain).unwrap();
    }
    draw(&mut p);
    assert_eq!(
        restored,
        read_compact(),
        "retained restore must be deterministic"
    );
    (restored, encoded, output.bytes())
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn cleanup_matches_cpu_before_deband_and_zero_strength_is_byte_exact() {
    let Some(ctx) =
        guarded_device("cleanup_matches_cpu_before_deband_and_zero_strength_is_byte_exact")
    else {
        return;
    };
    for depth in [8, 10] {
        for extent in [[192_u32, 64_u32], [193, 65]] {
            let seed = 0x123456789;
            let (planes, bytes) = fixture(extent, depth);
            for native in [false, true] {
                if native && extent.iter().any(|n| n % 2 != 0) {
                    continue;
                }
                let disabled = settings(extent, depth, false);
                let (_, legacy, _) = run(ctx.clone(), disabled.clone(), &bytes, seed, native);
                let mut s = disabled;
                s.clean = true;
                for quantizer in [
                    None,
                    Some(restore::level::Quantizer::h26x(
                        restore::level::Codec::Hevc,
                        0,
                    )),
                ] {
                    let (packed, output, retained) =
                        run_quantized(ctx.clone(), s.clone(), &bytes, seed, native, quantizer);
                    assert!(packed.is_none());
                    assert_eq!(
                        legacy, output,
                        "zero force must bypass compact-plane quantization too"
                    );
                    assert_eq!(output, retained);
                }
                for (qp, step, strength) in [(30, 20.0, 0.625), (40, 64.0, 1.0)] {
                    for deband in [false, true] {
                        s.deband.enabled = deband;
                        let (packed, output, retained) = run_quantized(
                            ctx.clone(),
                            s.clone(),
                            &bytes,
                            seed,
                            native,
                            Some(restore::level::Quantizer::h26x(
                                restore::level::Codec::Hevc,
                                qp,
                            )),
                        );
                        assert_eq!(output, retained);
                        let packed = packed.unwrap();
                        let max = f64::from((1_u32 << depth) - 1);
                        let mut deband_luma = planes[0].clone();
                        for (c, plane) in planes.iter().enumerate() {
                            let [w, h] = if c == 0 {
                                extent
                            } else {
                                extent.map(|v| v.div_ceil(2))
                            };
                            let mut reference =
                                restore::clean(plane, w, h, depth, step, strength).unwrap();
                            if deband {
                                // The second pass reads the compact UNORM16 intermediate.
                                let limit =
                                    0.25 * step * strength * f64::from(1_u32 << (depth - 8));
                                for (i, value) in reference.iter_mut().enumerate() {
                                    *value = ((*value / max * 65535.0).round() / 65535.0 * max)
                                        .clamp(plane[i] - limit, plane[i] + limit);
                                }
                                if c == 0 {
                                    deband_luma = reference.clone();
                                }
                                reference = if c == 0 {
                                    restore::deband_guarded(
                                        &reference,
                                        w,
                                        h,
                                        depth,
                                        seed,
                                        Deband::for_transfer(s.color.transfer),
                                        &[0.0; 8],
                                    )
                                } else {
                                    restore::deband_guarded_chroma_guided(
                                        &reference,
                                        w,
                                        h,
                                        &deband_luma,
                                        extent[0],
                                        extent[1],
                                        depth,
                                        seed,
                                        Deband::for_transfer(s.color.transfer),
                                        &[0.0; 8],
                                    )
                                }
                                .unwrap();
                            }
                            for (i, &expected) in reference.iter().enumerate() {
                                let (word, lane) = if c == 0 {
                                    (
                                        (i / w as usize) * w.div_ceil(2) as usize
                                            + (i % w as usize) / 2,
                                        (i % w as usize) % 2,
                                    )
                                } else {
                                    ((extent[0].div_ceil(2) * extent[1]) as usize + i, c - 1)
                                };
                                let actual = f64::from((packed[word] >> (16 * lane)) & 65535)
                                    / 65535.0
                                    * max;
                                let error = (actual - expected).abs() * 1023.0 / max;
                                assert!(
                                    error <= 0.0081,
                                    "depth {depth}, native {native}, deband {deband}, plane {c}, pixel {i}: {error} codes10"
                                );
                                if !deband {
                                    assert!(
                                        (actual - plane[i]).abs()
                                            <= 0.25
                                                * step
                                                * strength
                                                * f64::from(1_u32 << (depth - 8))
                                                + max / 131070.0
                                                + 0.0002
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn shader_matches_cpu_in_native_code_units_for_cpu_gpu_and_retained_frames() {
    let Some(ctx) =
        guarded_device("shader_matches_cpu_in_native_code_units_for_cpu_gpu_and_retained_frames")
    else {
        return;
    };
    for depth in [8, 10] {
        for transfer in [1, 16, 18] {
            for extent in [[192u32, 64u32], [193, 65]] {
                let seed = 0x123456789;
                let (planes, bytes) = fixture(extent, depth);
                let mut s = settings(extent, depth, true);
                s.color.transfer = transfer;
                for native in [false, true] {
                    if native && extent.iter().any(|n| n % 2 != 0) {
                        continue;
                    }
                    let (packed, encoded, retained) =
                        run(ctx.clone(), s.clone(), &bytes, seed, native);
                    assert_eq!(encoded, retained);
                    let packed = packed.unwrap();
                    for (c, plane) in planes.iter().enumerate() {
                        let (w, h) = if c == 0 {
                            (extent[0], extent[1])
                        } else {
                            (extent[0].div_ceil(2), extent[1].div_ceil(2))
                        };
                        let reference = if c == 0 {
                            restore::deband_guarded(
                                plane,
                                w,
                                h,
                                depth,
                                seed,
                                Deband::for_transfer(transfer),
                                &[0.0; 8],
                            )
                        } else {
                            restore::deband_guarded_chroma_guided(
                                plane,
                                w,
                                h,
                                &planes[0],
                                extent[0],
                                extent[1],
                                depth,
                                seed,
                                Deband::for_transfer(transfer),
                                &[0.0; 8],
                            )
                        }
                        .unwrap();
                        for (i, &expected) in reference.iter().enumerate() {
                            let (word, lane) = if c == 0 {
                                (
                                    (i / w as usize) * w.div_ceil(2) as usize
                                        + (i % w as usize) / 2,
                                    (i % w as usize) % 2,
                                )
                            } else {
                                ((extent[0].div_ceil(2) * extent[1]) as usize + i, c - 1)
                            };
                            let value = ((packed[word] >> (16 * lane)) & 65535) as f64 / 65535.0;
                            let codes = value * ((1u32 << depth) - 1) as f64;
                            // UNORM16 contributes <=1023/(2*65535)=0.007806 codes;
                            // FP32 adds <0.0002. Test in 10-bit codes for both depths.
                            let error =
                                (codes - expected).abs() * 1023.0 / ((1u32 << depth) - 1) as f64;
                            assert!(
                                error <= 0.0081,
                                "depth {depth}, transfer {transfer}, native {native}, plane {c}, pixel {i}: error {error} codes10"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn disabled_restore_is_byte_exact_across_upload_retention_and_frame_seed() {
    let Some(ctx) =
        guarded_device("disabled_restore_is_byte_exact_across_upload_retention_and_frame_seed")
    else {
        return;
    };
    for depth in [8, 10] {
        let extent = [192, 64];
        let (_, bytes) = fixture(extent, depth);
        let s = settings(extent, depth, false);
        let (restored, expected, retained) = run(ctx.clone(), s.clone(), &bytes, 1, false);
        assert!(restored.is_none());
        assert_eq!(expected, retained);
        let (restored, gpu, retained) = run(ctx.clone(), s, &bytes, u64::MAX, true);
        assert!(restored.is_none());
        assert_eq!(expected, gpu);
        assert_eq!(expected, retained);
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn compact_scratch_is_consumed_before_scaling_reuses_its_allocation() {
    let Some(ctx) =
        guarded_device("compact_scratch_is_consumed_before_scaling_reuses_its_allocation")
    else {
        return;
    };
    let extent = [192, 64];
    let (_, bytes) = fixture(extent, 10);
    for output in [[96, 32], [384, 128]] {
        let mut s = settings(extent, 10, true);
        s.output = output;
        s.canvas = output;
        let (_, cpu, retained) = run(ctx.clone(), s.clone(), &bytes, 42, false);
        assert_eq!(cpu, retained);
        let (_, gpu, retained) = run(ctx.clone(), s, &bytes, 42, true);
        assert_eq!(cpu, gpu);
        assert_eq!(cpu, retained);
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn disabled_matches_legacy_sdr_bytes_for_every_eight_bit_luma_code() {
    let Some(ctx) =
        guarded_device("disabled_matches_legacy_sdr_bytes_for_every_eight_bit_luma_code")
    else {
        return;
    };
    for depth in [8, 10] {
        let s = settings([16, 16], depth, false);
        // Frozen pre-restore SDR behavior: neutral limited-range BT.1886 gray,
        // no scale/tone compression/dither. All 256 luma codes, including foot-
        // and headroom, quantize to round(clamp((Y-16)/219)*255).
        let mut bytes = vec![];
        let mut put = |v: u16| {
            if depth == 8 {
                bytes.push(v as u8)
            } else {
                bytes.extend_from_slice(&(v << 8).to_le_bytes())
            }
        };
        for y in 0..256 {
            put(y);
        }
        for _ in 0..128 {
            put(128);
        }
        let expected: Vec<u8> = (0i32..256)
            .flat_map(|y| {
                let gray = ((y - 16).clamp(0, 219) * 255 + 109) / 219;
                [gray as u8, gray as u8, gray as u8, 255]
            })
            .collect();
        for native in [false, true] {
            let (restored, actual, retained) = run(ctx.clone(), s.clone(), &bytes, 7, native);
            assert!(restored.is_none());
            assert_eq!(actual, expected);
            assert_eq!(retained, expected);
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn measured_grain_matches_av1_reference_after_chroma_and_empty_is_identity() {
    let Some(ctx) =
        guarded_device("measured_grain_matches_av1_reference_after_chroma_and_empty_is_identity")
    else {
        return;
    };
    use restore::grain::{self, Frame, Plane};
    let extent = [96u32, 64u32];
    let seed = 0x123456789;
    for depth in [8, 10] {
        let scale = f64::from(1u32 << (depth - 8));
        let planes: [Vec<f64>; 3] =
            std::array::from_fn(|p| vec![128.0 * scale; if p == 0 { 96 * 64 } else { 48 * 32 }]);
        let f = Frame {
            planes: std::array::from_fn(|p| Plane {
                data: &planes[p],
                width: if p == 0 { 96 } else { 48 },
                height: if p == 0 { 64 } else { 32 },
            }),
            depth,
            quantizer_step: None,
        };
        let mut model = grain::empty();
        model.num_y_points = 2;
        model.point_y_value[..2].copy_from_slice(&[0, 255]);
        model.point_y_scaling[..2].copy_from_slice(&[24, 24]);
        model.num_cb_points = 2;
        model.point_cb_value[..2].copy_from_slice(&[0, 255]);
        model.point_cb_scaling[..2].copy_from_slice(&[16, 16]);
        model.num_cr_points = 2;
        model.point_cr_value[..2].copy_from_slice(&[0, 255]);
        model.point_cr_scaling[..2].copy_from_slice(&[20, 20]);
        model.ar_coeffs_y_plus_128[3] = 160u8 as i8;
        model.ar_coeffs_cb_plus_128[3] = 144u8 as i8;
        model.ar_coeffs_cb_plus_128[4] = 144u8 as i8;
        model.flags.set_overlap_flag(1);
        let expected = grain::synthesize(&f, &model, grain::seed(seed)).unwrap();
        // The original constant chroma reconstructs to itself. Grain is added
        // afterwards on its native 4:2:0 lattice, never filtered by polar_uv.
        let expanded: [Vec<f64>; 3] = std::array::from_fn(|p| {
            (0..64)
                .flat_map(|y| {
                    let expected = &expected;
                    (0..96).map(move |x| {
                        if p == 0 {
                            expected[0][y * 96 + x]
                        } else {
                            expected[p][(y / 2) * 48 + x / 2]
                        }
                    })
                })
                .collect()
        });
        let s = settings(extent, depth, false);
        let transform = rpv_image::color::Transform::new(s.color, s.target).unwrap();
        let curve = rpv_image::tone::Curve::new(s.tone, s.source_peak_nits, s.target).unwrap();
        let reference: Vec<u8> = (0..96 * 64)
            .flat_map(|i| {
                let signal = transform.ycbcr_to_rgb(std::array::from_fn(|p| expanded[p][i]));
                let linear = transform.decode_rgb(signal).map(|n| curve.map_nits(n));
                let rgb = transform
                    .encode_rgb(linear)
                    .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
                [rgb[0], rgb[1], rgb[2], 255]
            })
            .collect();
        let bytes: Vec<u8> = if depth == 8 {
            vec![128; 96 * 64 * 3 / 2]
        } else {
            (0..96 * 64 * 3 / 2)
                .flat_map(|_| (512u16 << 6).to_le_bytes())
                .collect()
        };
        for native in [false, true] {
            let s = settings(extent, depth, false);
            let (_, actual, retained) = run_grained(
                ctx.clone(),
                s.clone(),
                &bytes,
                seed,
                native,
                None,
                (Some(&model), false),
            );
            let maximum = actual
                .iter()
                .zip(&reference)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                maximum <= 1,
                "AV1 synthesis depth={depth}, native={native}, max RGBA error={maximum}"
            );
            assert_eq!(actual, retained, "paused grain must not scintillate");
            let (_, off, _) = run_grained(
                ctx.clone(),
                s.clone(),
                &bytes,
                seed,
                native,
                None,
                (None, false),
            );
            assert_ne!(actual, off);
            for (g, stream) in [(&grain::empty(), false), (&model, true)] {
                let (_, identity, _) = run_grained(
                    ctx.clone(),
                    s.clone(),
                    &bytes,
                    seed,
                    native,
                    None,
                    (Some(g), stream),
                );
                assert_eq!(identity, off, "empty/stream-grain identity");
            }
            for transfer in [16, 18] {
                let mut hdr = s.clone();
                hdr.color.transfer = transfer;
                let (_, off, _) = run_grained(
                    ctx.clone(),
                    hdr.clone(),
                    &bytes,
                    seed,
                    native,
                    None,
                    (None, false),
                );
                let (_, on, _) = run_grained(
                    ctx.clone(),
                    hdr,
                    &bytes,
                    seed,
                    native,
                    None,
                    (Some(&model), false),
                );
                assert_eq!(on, off, "HDR bypass");
            }
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn guided_chroma_matches_cpu_with_restored_pregrain_guide_and_flat_is_legacy_exact() {
    let Some(ctx) = guarded_device(
        "guided_chroma_matches_cpu_with_restored_pregrain_guide_and_flat_is_legacy_exact",
    ) else {
        return;
    };
    use restore::grain::{self, Frame, Plane};
    use rpv_image::ChromaLocation::*;
    let extent = [33u32, 25u32];
    let cw = 17u32;
    let seed = 0x123456789u64;
    let mut worst = 0u8;
    for depth in [8, 10] {
        let scale = f64::from(1u32 << (depth - 8));
        for (index, location) in [Left, Center, TopLeft, Top, BottomLeft, Bottom]
            .into_iter()
            .enumerate()
        {
            for mode in 0..4 {
                let planes: [Vec<f64>; 3] = std::array::from_fn(|p| {
                    let w = if p == 0 { 33 } else { 17 };
                    let h = if p == 0 { 25 } else { 13 };
                    (0..w * h)
                        .map(|i| {
                            let x = i % w;
                            let y = i / w;
                            scale
                                * f64::from(match p {
                                    0 if mode == 3 => 128,
                                    0 => 80 + if x >= 16 { 92 } else { 0 } + (x / 4 + y / 4) % 4,
                                    1 => (if x >= 8 { 166 } else { 90 }) + y % 3,
                                    _ => (if x >= 8 { 105 } else { 151 }) + x % 2,
                                })
                        })
                        .collect()
                });
                let mut bytes = vec![];
                let mut put = |v: f64| {
                    if depth == 8 {
                        bytes.push(v as u8)
                    } else {
                        bytes.extend_from_slice(&((v as u16) << 6).to_le_bytes())
                    }
                };
                for &v in &planes[0] {
                    put(v);
                }
                for (&u, &v) in planes[1].iter().zip(&planes[2]) {
                    put(u);
                    put(v);
                }
                let mut s = settings(extent, depth, mode == 1 || mode == 2);
                s.clean = mode == 1 || mode == 2;
                s.chroma_guided = true;
                s.color.chroma_location = Some(location);
                // Exercise replacement of the separable path too.
                if index % 2 == 1 && mode != 3 {
                    s.filter = Filter::CatmullRom;
                }
                s.source.crop = [1, 1];
                s.source.visible = [31, 23];
                s.output = [31, 23];
                s.canvas = s.output;
                let mut model = grain::empty();
                model.num_y_points = 2;
                model.point_y_value[..2].copy_from_slice(&[0, 255]);
                model.point_y_scaling[..2].copy_from_slice(&[24, 24]);
                let model = (mode == 2).then_some(&model);
                for native in [false, true] {
                    let (compact, actual, retained) = run_grained(
                        ctx.clone(),
                        s.clone(),
                        &bytes,
                        seed,
                        native,
                        Some(restore::level::Quantizer::h26x(
                            restore::level::Codec::Hevc,
                            40,
                        )),
                        (model, false),
                    );
                    assert_eq!(
                        actual, retained,
                        "guided chroma must survive retention byte exactly"
                    );
                    if mode == 1 {
                        let empty = grain::empty();
                        let (without_grain, _, _) = run_grained(
                            ctx.clone(),
                            s.clone(),
                            &bytes,
                            seed,
                            native,
                            Some(restore::level::Quantizer::h26x(
                                restore::level::Codec::Hevc,
                                40,
                            )),
                            (Some(&empty), false),
                        );
                        assert_eq!(
                            compact, without_grain,
                            "the guide planes must not contain generic synthetic grain"
                        );
                    }
                    // The earlier passes have their own CPU oracle. Read their compact
                    // outputs to isolate reconstruction, including UNORM16 rounding.
                    let restored: [Vec<f64>; 3] = if let Some(words) = compact {
                        std::array::from_fn(|p| {
                            let (w, h) = if p == 0 { (33, 25) } else { (17, 13) };
                            (0..w * h)
                                .map(|i| {
                                    let x = i % w;
                                    let y = i / w;
                                    let (word, lane) = if p == 0 {
                                        (words[(y * cw + x / 2) as usize], x % 2)
                                    } else {
                                        (words[(cw * 25 + y * cw + x) as usize], p as u32 - 1)
                                    };
                                    f64::from((word >> (lane * 16)) & 65535) / 65535.0
                                        * f64::from((1u32 << depth) - 1)
                                })
                                .collect()
                        })
                    } else {
                        planes.clone()
                    };
                    let uv: [Vec<f64>; 2] = std::array::from_fn(|p| {
                        restore::recon::chroma_cfl(
                            &restored[p + 1],
                            &restored[0],
                            extent,
                            location,
                            depth,
                        )
                        .unwrap()
                    });
                    let mut luma = restored[0].clone();
                    if let Some(model) = model {
                        let frame = Frame {
                            planes: std::array::from_fn(|p| Plane {
                                data: &restored[p],
                                width: if p == 0 { 33 } else { 17 },
                                height: if p == 0 { 25 } else { 13 },
                            }),
                            depth,
                            quantizer_step: None,
                        };
                        luma =
                            grain::synthesize(&frame, model, grain::seed(seed)).unwrap()[0].clone();
                    } else if mode == 1 {
                        // The unchanged deband generator supplies the deferred grain.
                        // These signals are away from clipping and above its amplitude cap.
                        let noise = restore::deband(
                            &vec![128.0 * scale; (extent[0] * extent[1]) as usize],
                            extent[0],
                            extent[1],
                            depth,
                            seed,
                            Deband::default(),
                        )
                        .unwrap()
                        .into_iter()
                        .map(|v| v - 128.0 * scale)
                        .collect::<Vec<_>>();
                        for y in 0..25 {
                            for x in 0..33 {
                                let i = (y * 33 + x) as usize;
                                luma[i] += noise[i];
                            }
                        }
                    }
                    let transform = rpv_image::color::Transform::new(s.color, s.target).unwrap();
                    let curve =
                        rpv_image::tone::Curve::new(s.tone, s.source_peak_nits, s.target).unwrap();
                    let mut expected = vec![];
                    for y in 1..24 {
                        for x in 1..32 {
                            let i = (y * 33 + x) as usize;
                            let rgb = transform.ycbcr_to_rgb([luma[i], uv[0][i], uv[1][i]]);
                            let linear = transform.decode_rgb(rgb).map(|v| curve.map_nits(v));
                            let rgb = transform
                                .encode_rgb(linear)
                                .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
                            expected.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                        }
                    }
                    let error = actual
                        .iter()
                        .zip(&expected)
                        .map(|(a, b)| a.abs_diff(*b))
                        .max()
                        .unwrap();
                    assert!(
                        error <= 1,
                        "depth={depth} location={location:?} mode={mode} native={native} error={error}"
                    );
                    worst = worst.max(error);
                    if mode == 3 {
                        let mut off = s.clone();
                        off.chroma_guided = false;
                        let (_, legacy, legacy_retained) =
                            run(ctx.clone(), off, &bytes, seed, native);
                        assert_eq!(actual, legacy, "flat luma must preserve legacy polar bytes");
                        assert_eq!(actual, legacy_retained);
                    }
                }
            }
        }
    }
    println!(
        "guided chroma: max RGBA error={worst}; 8/10-bit, six locations, odd crop, polar/separable, cleanup/deband, generic/measured grain, CPU/GPU/retained; flat legacy bytes exact"
    );
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}
/// Draws `bytes` (8-bit NV12) with each camera-lock shift through one pipeline, as the player
/// does frame after frame; returns the red channel of each canvas.
fn draw_shifted(ctx: Arc<Device>, s: &Settings, bytes: &[u8], shifts: &[[f32; 2]]) -> Vec<Vec<u8>> {
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    let output = Buffer::new(ctx.clone(), u64::from(s.canvas[0] * s.canvas[1]) * 4);
    unsafe {
        p.prepare(Input::Cpu(bytes), 1).unwrap();
        p.prepare_frame(Input::Retained, 1, None, 0.0, false)
            .unwrap();
        p.set_grain(false, None, false).unwrap();
    }
    shifts
        .iter()
        .map(|&shift| {
            submit(&ctx, |cb| unsafe {
                assert!(p.record_shift(cb, shift).unwrap());
                p.record_video(cb).unwrap();
                p.record_encode(cb).unwrap();
                ctx.device.cmd_copy_image_to_buffer(
                    cb,
                    p.encoded().0,
                    vk::ImageLayout::GENERAL,
                    output.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: s.canvas[0],
                            height: s.canvas[1],
                            depth: 1,
                        })],
                );
                ctx.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
            });
            output.bytes().iter().step_by(4).copied().collect()
        })
        .collect()
}
/// The camera lock moves the picture inside the scaler, polar or separable: 3 source pixels are
/// exactly 4 canvas pixels at 4:3, and a fractional move keeps the grain (no second resampling).
#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn lock_shift_moves_the_scaled_picture_and_keeps_its_grain() {
    let Some(ctx) = guarded_device("lock_shift_moves_the_scaled_picture_and_keeps_its_grain")
    else {
        return;
    };
    for filter in [Filter::PolarCubic, Filter::Lanczos3] {
        lock_shift_case(ctx.clone(), filter);
    }
}
fn lock_shift_case(ctx: Arc<Device>, filter: Filter) {
    let (src, out) = ([96u32, 54u32], [128u32, 72u32]);
    let mut s = settings(src, 8, false);
    (s.output, s.canvas, s.filter) = (out, out, filter);
    // Grain: hashed luma over mid grey, flat chroma.
    let mut bytes: Vec<u8> = (0..u64::from(src[0] * src[1]))
        .map(|i| (96 + (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) * 2) as u8)
        .collect();
    bytes.resize(bytes.len() * 3 / 2, 128);
    let half = [0.0, 0.125, 0.25, 0.375, 0.5].map(|d| [d, d]);
    let shifts: Vec<[f32; 2]> = [[3.0, 0.0], [0.0, 3.0]].into_iter().chain(half).collect();
    let drawn = draw_shifted(ctx, &s, &bytes, &shifts);
    let w = out[0] as usize;
    let at = |c: &[u8], x: usize, y: usize| i32::from(c[y * w + x]);
    let still = &drawn[2];
    let mut worst = 0;
    for y in 8..64 {
        for x in 8..120 {
            worst = worst
                .max((at(&drawn[0], x, y) - at(still, x - 4, y)).abs())
                .max((at(&drawn[1], x, y) - at(still, x, y - 4)).abs());
        }
    }
    assert!(
        worst <= 1,
        "{filter:?}: 3 source pixels must move the canvas by 4: worst {worst}"
    );
    // Grain: deviation from the 3x3 mean, inside the edges.
    let grain = |c: &[u8]| {
        let mut sum = 0.0;
        let mut n = 0.0;
        for y in 8..64 {
            for x in 8..120 {
                let mean = (0..9)
                    .map(|k| f64::from(at(c, x + k % 3 - 1, y + k / 3 - 1)))
                    .sum::<f64>()
                    / 9.0;
                sum += (f64::from(at(c, x, y)) - mean).powi(2);
                n += 1.0;
            }
        }
        (sum / n).sqrt()
    };
    let base = grain(still);
    let steps: Vec<f64> = drawn[2..].iter().map(|c| grain(c) / base - 1.0).collect();
    eprintln!("{filter:?} lock shift grain {base:.3}, relative change at 0..0.5 px: {steps:?}");
    assert!(
        base > 4.0 && steps.iter().all(|d| d.abs() < 0.05),
        "{filter:?}: {steps:?}"
    );
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn extended_h273_matrices_and_primaries_match_cpu_reference() {
    let Some(ctx) = guarded_device("extended_h273_matrices_and_primaries_match_cpu_reference")
    else {
        return;
    };
    let extent = [16u32, 16u32];
    let cases = [
        (4u16, 4u16, 1u16),
        (8u16, 1u16, 1u16),
        (10u16, 9u16, 14u16),
        (1u16, 7u16, 7u16),
        (1u16, 8u16, 1u16),
        (1u16, 11u16, 1u16),
        (1u16, 22u16, 1u16),
    ];
    let samples = [
        [512.0f64, 512.0, 512.0],
        [420.0, 340.0, 680.0],
        [620.0, 660.0, 380.0],
    ];
    for (matrix, primaries, transfer) in cases {
        for codes in samples {
            let mut bytes = Vec::with_capacity(16 * 16 * 2 + 8 * 8 * 4);
            let y10 = ((codes[0] as u16) << 6).to_le_bytes();
            let u10 = ((codes[1] as u16) << 6).to_le_bytes();
            let v10 = ((codes[2] as u16) << 6).to_le_bytes();
            for _ in 0..(16 * 16) {
                bytes.extend_from_slice(&y10);
            }
            for _ in 0..(8 * 8) {
                bytes.extend_from_slice(&u10);
                bytes.extend_from_slice(&v10);
            }
            let mut s = settings(extent, 10, false);
            s.color.matrix = matrix;
            s.color.primaries = primaries;
            s.color.transfer = transfer;
            s.filter = Filter::CatmullRom;
            let (_restored, out_gpu, _read) =
                run_quantized(ctx.clone(), s.clone(), &bytes, 0, false, None);
            let tr = rpv_image::color::Transform::new(s.color, s.target).unwrap();
            let linear = tr.decode_rgb(tr.ycbcr_to_rgb(codes));
            let encoded = tr.encode_rgb(linear);
            let at = (8 * 16 + 8) * 4;
            for c in 0..3 {
                let expected = (encoded[c].clamp(0.0, 1.0) * 255.0).round() as i32;
                let actual = i32::from(out_gpu[at + c]);
                assert!(
                    (actual - expected).abs() <= 1,
                    "matrix={matrix} primaries={primaries} transfer={transfer} codes={codes:?} ch={c}: gpu={actual} cpu={expected}"
                );
            }
        }
    }
    assert_eq!(ctx.errors.load(Ordering::Relaxed), 0);
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn polar_domain_source_store_covers_sdr_aperture_and_hdr_pq() {
    let Some(ctx) = guarded_device("polar_domain_source_store_covers_sdr_aperture_and_hdr_pq")
    else {
        return;
    };
    let check_case = |mut s: Settings, bytes: &[u8], label: &str| {
        s.filter = Filter::PolarCubic;
        let (_restored, actual, retained) =
            run_quantized(ctx.clone(), s.clone(), bytes, 1, false, None);
        assert_eq!(actual, retained, "{label}: retained mismatch");
        assert_eq!(
            actual.len(),
            (s.canvas[0] * s.canvas[1] * 4) as usize,
            "{label}: output length"
        );
        assert!(
            actual.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
            "{label}: expected opaque alpha"
        );
        let lo = actual
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[0])
            .min()
            .unwrap();
        let hi = actual
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[0])
            .max()
            .unwrap();
        assert!(
            hi > lo + 10,
            "{label}: expected non-trivial output range, got [{lo}, {hi}]"
        );
    };

    let mut diagonal_bytes = vec![0u8; 64 * 48 + 32 * 24 * 2];
    for y in 0..48usize {
        for x in 0..64usize {
            diagonal_bytes[y * 64 + x] = if x + y > 48 { 200 } else { 40 };
        }
    }
    diagonal_bytes[64 * 48..].fill(128);

    // SDR BT.709 (aperture_enabled shortcut), plain & guided chroma.
    for guided in [false, true] {
        let mut s = settings([64, 48], 8, false);
        s.output = [128, 96];
        s.canvas = [128, 96];
        s.chroma_guided = guided;
        check_case(s, &diagonal_bytes, &format!("sdr-709-guided={guided}"));
    }

    // SDR Gamma 2.2 & sRGB fallback paths.
    for transfer in [4u16, 13u16] {
        let mut s = settings([64, 48], 8, false);
        s.color.transfer = transfer;
        s.output = [128, 96];
        s.canvas = [128, 96];
        check_case(s, &diagonal_bytes, &format!("sdr-transfer={transfer}"));
    }

    // Edge-directed 2x luma conversion feeding PolarCubic.
    let mut edge_bytes = vec![0u8; 32 * 24 + 16 * 12 * 2];
    for y in 0..24usize {
        for x in 0..32usize {
            edge_bytes[y * 32 + x] = if x + y > 24 { 200 } else { 40 };
        }
    }
    edge_bytes[32 * 24..].fill(128);
    let mut edge_s = settings([32, 24], 8, false);
    edge_s.edge = true;
    edge_s.output = [96, 72];
    edge_s.canvas = [96, 72];
    check_case(edge_s, &edge_bytes, "edge-polar");

    // HDR PQ & HLG (Domain::Pq shortcut & HLG fallback).
    let mut pq_bytes = Vec::with_capacity(64 * 48 * 2 + 32 * 24 * 4);
    for y in 0..48u32 {
        for x in 0..64u32 {
            let luma = if x + y > 48 { 680u16 } else { 140u16 };
            pq_bytes.extend_from_slice(&(luma << 6).to_le_bytes());
        }
    }
    for _ in 0..(32 * 24 * 2) {
        pq_bytes.extend_from_slice(&(512u16 << 6).to_le_bytes());
    }
    for transfer in [16u16, 18u16] {
        let mut s = settings([64, 48], 10, false);
        s.color.matrix = 9;
        s.color.primaries = 9;
        s.color.transfer = transfer;
        s.source_peak_nits = 1000.0;
        s.tone_domain = ToneDomain::Ipt;
        s.output = [128, 96];
        s.canvas = [128, 96];
        check_case(s, &pq_bytes, &format!("hdr-transfer={transfer}"));
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn direct_encode_matches_unfused_across_convert_polar_scalev_and_tone() {
    let Some(ctx) =
        guarded_device("direct_encode_matches_unfused_across_convert_polar_scalev_and_tone")
    else {
        return;
    };
    let run_pair = |s: Settings, bytes: &[u8], label: &str| {
        let mut unfused_s = s.clone();
        unfused_s.linear_fp16 = false;
        let bpp = if s.target.bit_depth <= 8 { 4u64 } else { 8u64 };
        let byte_len = u64::from(s.canvas[0]) * u64::from(s.canvas[1]) * bpp;
        let q = Some(restore::level::Quantizer::h26x(
            restore::level::Codec::Hevc,
            36,
        ));
        let run_one = |plan_s: Settings,
                       direct: bool|
         -> (Vec<u8>, Option<[f32; 2]>, Option<[u32; 256]>) {
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(plan_s.clone(), bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            let out = Buffer::new(ctx.clone(), byte_len);
            unsafe {
                p.prepare_frame(Input::Cpu(bytes), 0x1234_5678, q, 1.0 / 24.0, false)
                    .unwrap();
                p.set_timing(1.0 / 24.0, true).unwrap();
            }
            if direct {
                assert!(p.can_direct_encode(), "{label}: expected direct encode");
            }
            submit(&ctx, |cb| unsafe {
                if direct {
                    p.record_video_direct_encode(cb).unwrap();
                } else {
                    p.record_video(cb).unwrap();
                    p.record_encode(cb).unwrap();
                }
                ctx.device.cmd_copy_image_to_buffer(
                    cb,
                    p.encoded().0,
                    vk::ImageLayout::GENERAL,
                    out.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: plan_s.canvas[0],
                            height: plan_s.canvas[1],
                            depth: 1,
                        })],
                );
                ctx.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
            });
            let (peak, hist) = if plan_s.measure_peak {
                unsafe { (Some(p.peak().unwrap()), Some(p.histogram().unwrap())) }
            } else {
                (None, None)
            };
            (out.bytes(), peak, hist)
        };
        let (want, want_peak, want_hist) = run_one(unfused_s, false);
        let (got, got_peak, got_hist) = run_one(s, true);
        assert_eq!(got, want, "{label}: fused direct encode mismatch");
        assert_eq!(got_peak, want_peak, "{label}: peak mismatch");
        assert_eq!(got_hist, want_hist, "{label}: histogram mismatch");
    };

    // Varied luma/chroma test pattern covering shadows, midtones, saturated regions and edges.
    let make_yuv = |[w, h]: [u32; 2], depth: u8| -> Vec<u8> {
        let mut bytes = vec![];
        let shift = depth - 8;
        let mut put = |v: u16| {
            if depth == 8 {
                bytes.push(v as u8);
            } else {
                bytes.extend_from_slice(&(v << 6).to_le_bytes());
            }
        };
        for y in 0..h {
            for x in 0..w {
                let code = 20 + (((x * 13 + y * 29) % 210) as u16);
                put(code << shift);
            }
        }
        for cy in 0..h.div_ceil(2) {
            for cx in 0..w.div_ceil(2) {
                let cb = 48 + (((cx * 17 + cy * 7) % 160) as u16);
                let cr = 48 + (((cx * 11 + cy * 23) % 160) as u16);
                put(cb << shift);
                put(cr << shift);
            }
        }
        bytes
    };

    let yuv_64x48_8 = make_yuv([64, 48], 8);
    let yuv_192x108_10 = make_yuv([192, 108], 10);

    // 1. Convert (1:1 SDR): 8-bit & 10-bit target, plain & guided, dither, margins, and sRGB (non-fma).
    for target_depth in [8u8, 10u8] {
        for guided in [false, true] {
            for dither in [false, true] {
                for (origin, canvas) in [([0u32, 0u32], [64u32, 48u32]), ([7, 5], [80, 60])] {
                    let mut s = settings([64, 48], 8, true);
                    s.target.bit_depth = target_depth;
                    s.chroma_guided = guided;
                    s.dither = dither;
                    s.origin = origin;
                    s.canvas = canvas;
                    run_pair(
                        s,
                        &yuv_64x48_8,
                        &format!("convert td={target_depth} g={guided} d={dither} o={origin:?}"),
                    );
                }
            }
        }
    }
    {
        let mut s = settings([64, 48], 8, false);
        s.color.transfer = 13;
        s.target.bit_depth = 10;
        s.dither = true;
        s.origin = [7, 5];
        s.canvas = [80, 60];
        run_pair(s, &yuv_64x48_8, "convert srgb non-fma td=10");
    }

    // 2. Polar (PolarCubic upscale): 64x48 -> 128x96, 8/10-bit, dither, odd margins.
    for target_depth in [8u8, 10u8] {
        for dither in [false, true] {
            let mut s = settings([64, 48], 8, false);
            s.filter = Filter::PolarCubic;
            s.output = [128, 96];
            s.origin = [7, 5];
            s.canvas = [144, 108];
            s.target.bit_depth = target_depth;
            s.dither = dither;
            run_pair(
                s,
                &yuv_64x48_8,
                &format!("polar td={target_depth} d={dither}"),
            );
        }
    }

    // 3. ScaleV (separable CatmullRom downscale 192x108 -> 128x72) with restore, margins, dither.
    for target_depth in [8u8, 10u8] {
        let mut s = settings([192, 108], 10, true);
        s.dering = true;
        s.filter = Filter::CatmullRom;
        s.output = [128, 72];
        s.origin = [8, 6];
        s.canvas = [144, 84];
        s.target.bit_depth = target_depth;
        s.dither = true;
        run_pair(s, &yuv_192x108_10, &format!("scalev td={target_depth}"));
    }

    // 4. Tone (HDR PQ -> SDR BT.2390 IPT), separable and PolarCubic, with & without measure_peak.
    for target_depth in [8u8, 10u8] {
        for measure_peak in [false, true] {
            let mut sep = settings([192, 108], 10, false);
            sep.color.matrix = 9;
            sep.color.primaries = 9;
            sep.color.transfer = 16;
            sep.source_peak_nits = 1000.0;
            sep.tone_domain = ToneDomain::Ipt;
            sep.filter = Filter::CatmullRom;
            sep.output = [128, 72];
            sep.origin = [8, 6];
            sep.canvas = [144, 84];
            sep.target.bit_depth = target_depth;
            sep.dither = true;
            sep.measure_peak = measure_peak;
            run_pair(
                sep,
                &yuv_192x108_10,
                &format!("tone-sep td={target_depth} peak={measure_peak}"),
            );

            let mut pol = settings([64, 48], 8, false);
            pol.color.matrix = 9;
            pol.color.primaries = 9;
            pol.color.transfer = 16;
            pol.source_peak_nits = 1000.0;
            pol.tone_domain = ToneDomain::Ipt;
            pol.filter = Filter::PolarCubic;
            pol.output = [128, 96];
            pol.origin = [7, 5];
            pol.canvas = [144, 108];
            pol.target.bit_depth = target_depth;
            pol.dither = true;
            pol.measure_peak = measure_peak;
            run_pair(
                pol,
                &yuv_64x48_8,
                &format!("tone-polar td={target_depth} peak={measure_peak}"),
            );
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

pub(crate) fn restored_chroma_region(stages: [bool; 6]) -> Option<usize> {
    let [deblock, clean, dering, denoise, guard, deband] = stages;
    if deband || (!denoise && !guard) {
        return Some(0);
    }
    let count = stages.iter().filter(|&&b| b).count();
    let region = |idx: usize| {
        let before = stages[..idx].iter().filter(|&&b| b).count();
        usize::from((count - before) % 2 == 0)
    };
    if dering {
        Some(region(2))
    } else if clean {
        Some(region(1))
    } else if deblock {
        Some(region(0))
    } else {
        None
    }
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn skip_uv_copy_preserves_chroma_across_multistage_restore_chains() {
    let Some(ctx) =
        guarded_device("skip_uv_copy_preserves_chroma_across_multistage_restore_chains")
    else {
        return;
    };
    let quant = Some(restore::level::Quantizer::h26x(
        restore::level::Codec::Hevc,
        40,
    ));
    let floor = [0.5; 8];
    let extent = [64u32, 48u32];
    let row_words = extent[0].div_ceil(2) as usize;
    let uv_offset = row_words * extent[1] as usize;
    let uv_words = row_words * extent[1].div_ceil(2) as usize;
    let compact_words = uv_offset + uv_words;

    let make_yuv = |depth: u8, flat_luma: bool| {
        let mut bytes = Vec::new();
        for y in 0..48u32 {
            for x in 0..64u32 {
                let code = if flat_luma {
                    if depth == 8 { 128u16 } else { 512u16 }
                } else {
                    let base = 40 + ((x * 3 + y * 5) % 140);
                    let stripe = if (x ^ y) & 1 == 0 { 10 } else { 0 };
                    let v = base + stripe;
                    if depth == 8 {
                        v as u16
                    } else {
                        (v << 2) as u16
                    }
                };
                if depth == 8 {
                    bytes.push(code as u8);
                } else {
                    bytes.extend_from_slice(&(code << 6).to_le_bytes());
                }
            }
        }
        // Colored block steps in Cb and Cr so deblock/clean/dering/deband all act on chroma.
        for plane in 0..2u32 {
            for cy in 0..24u32 {
                for cx in 0..32u32 {
                    let block = ((cx / 8) + (cy / 8) + plane) & 1;
                    let code8 = if block == 0 {
                        84 + (cx % 8) * 3 + (cy % 8) * 2
                    } else {
                        172 - (cx % 8) * 3 - (cy % 8) * 2
                    };
                    if depth == 8 {
                        bytes.push(code8 as u8);
                    } else {
                        bytes.extend_from_slice(&(((code8 << 2) as u16) << 6).to_le_bytes());
                    }
                }
            }
        }
        bytes
    };

    let configure = |depth: u8, flags: [bool; 6]| {
        let mut s = settings(extent, depth, false);
        s.filter = Filter::CatmullRom;
        s.deblock = flags[0];
        s.clean = flags[1];
        s.dering = flags[2];
        s.denoise = flags[3];
        s.guard = flags[4];
        s.deband.enabled = flags[5];
        s
    };

    for depth in [8u8, 10u8] {
        let yuv_flat = make_yuv(depth, true);
        let yuv_noisy = make_yuv(depth, false);

        let chains: [(&str, [bool; 6], [bool; 6]); 7] = [
            (
                "clean_dering_denoise_guard",
                [false, true, true, true, true, false],
                [false, true, true, false, false, false],
            ),
            (
                "clean_denoise_guard",
                [false, true, false, true, true, false],
                [false, true, false, false, false, false],
            ),
            (
                "deblock_clean_dering_denoise_guard_deband",
                [true, true, true, true, true, true],
                [true, true, true, false, false, true],
            ),
            (
                "clean_dering_denoise_guard_deband",
                [false, true, true, true, true, true],
                [false, true, true, false, false, true],
            ),
            (
                "dering_denoise",
                [false, false, true, true, false, false],
                [false, false, true, false, false, false],
            ),
            (
                "deblock_guard",
                [true, false, false, false, true, false],
                [true, false, false, false, false, false],
            ),
            (
                "denoise_guard",
                [false, false, false, true, true, false],
                [false, false, false, false, false, false],
            ),
        ];

        for (name, full_flags, base_flags) in chains {
            let mut s_full = configure(depth, full_flags);
            s_full.output = extent;
            s_full.canvas = extent;
            let mut s_base = configure(depth, base_flags);
            s_base.output = extent;
            s_base.canvas = extent;

            // Flat luma makes denoise/guard a no-op on Y while skip_uv_copy leaves chroma untouched:
            // full chain output must match the pre-denoise/guard baseline bit-for-bit.
            let (full_flat_restored, full_flat_out, full_flat_ret) = run_floored(
                ctx.clone(),
                s_full.clone(),
                &yuv_flat,
                7,
                false,
                quant,
                (None, false),
                &floor,
            );
            assert_eq!(full_flat_out, full_flat_ret, "{name} td={depth} flat ret");
            let (base_flat_restored, base_flat_out, base_flat_ret) = run_floored(
                ctx.clone(),
                s_base.clone(),
                &yuv_flat,
                7,
                false,
                quant,
                (None, false),
                &floor,
            );
            assert_eq!(base_flat_out, base_flat_ret, "{name} td={depth} base ret");
            assert_eq!(
                full_flat_out, base_flat_out,
                "{name} td={depth}: skip_uv_copy diverged from baseline on encoded RGB"
            );

            // On `[clean, dering, denoise, guard]` region 0 holds dering's UV directly.
            if name == "clean_dering_denoise_guard" {
                let fr = full_flat_restored.as_ref().unwrap();
                let br = base_flat_restored.as_ref().unwrap();
                assert_eq!(
                    &fr[uv_offset..compact_words],
                    &br[uv_offset..compact_words],
                    "{name} td={depth}: compact region 0 UV changed"
                );
            }

            // Noisy luma + colored chroma exercises active denoise/guard + chroma scaling paths.
            let (full_noisy_restored, full_noisy_out, full_noisy_ret) = run_floored(
                ctx.clone(),
                s_full.clone(),
                &yuv_noisy,
                7,
                false,
                quant,
                (None, false),
                &floor,
            );
            assert_eq!(
                full_noisy_out, full_noisy_ret,
                "{name} td={depth} noisy ret"
            );
            if name == "clean_dering_denoise_guard" {
                let (base_noisy_restored, _, _) = run_floored(
                    ctx.clone(),
                    s_base.clone(),
                    &yuv_noisy,
                    7,
                    false,
                    quant,
                    (None, false),
                    &floor,
                );
                let fr = full_noisy_restored.as_ref().unwrap();
                let br = base_noisy_restored.as_ref().unwrap();
                assert_eq!(
                    &fr[uv_offset..compact_words],
                    &br[uv_offset..compact_words],
                    "{name} td={depth}: noisy compact region 0 UV diverged from [clean, dering]"
                );
                assert_ne!(
                    &fr[..uv_offset],
                    &br[..uv_offset],
                    "{name} td={depth}: expected denoise/guard to modify noisy luma"
                );
            }

            // Also exercise non-1:1 separable scale so sample_code/sample_code_uv run on scaled path.
            let mut s_scaled = s_full;
            s_scaled.output = [96, 72];
            s_scaled.canvas = [96, 72];
            let (_, scaled_out, scaled_ret) = run_floored(
                ctx.clone(),
                s_scaled,
                &yuv_noisy,
                7,
                false,
                quant,
                (None, false),
                &floor,
            );
            assert_eq!(scaled_out, scaled_ret, "{name} td={depth} scaled ret");
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn h10_anti_pumping_hdr_fp16_and_soft_gamut() {
    use rpv_image_vk::production_proof::{HistoryFrame, run_history};
    // 1. 4K HDR PQ linear_fp16 + measure_peak + soft_gamut uses RGBA16F inside the validated child.
    let mut s4k = settings([3840, 2160], 10, false);
    s4k.color.matrix = 9;
    s4k.color.primaries = 9;
    s4k.color.transfer = 16;
    s4k.target = Target::sdr(203.0);
    s4k.source_peak_nits = 1000.0;
    s4k.tone_domain = ToneDomain::Ipt;
    s4k.filter = Filter::PolarCubic;
    s4k.output = [3840, 2160];
    s4k.canvas = [3840, 2160];
    s4k.measure_peak = true;
    s4k.linear_fp16 = true;
    s4k.soft_gamut = true;
    if let Some(dev) = guarded_device("h10_anti_pumping_hdr_fp16_and_soft_gamut") {
        let bytes4k = 3840usize * 2160 * 2 + 1920 * 1080 * 4;
        let plan4k = Plan::new(s4k, bytes4k as u64).unwrap();
        assert!(plan4k.linear_fp16());
        let pipe4k = Pipeline::new(dev.clone(), plan4k, bytes4k as u64).unwrap();
        assert_eq!(pipe4k.linear_format(), vk::Format::R16G16B16A16_SFLOAT);
        drop(pipe4k);
        assert_eq!(dev.errors.load(Ordering::SeqCst), 0);
        return;
    }

    // Parent process is owned directly by phase7-offscreen-guard.py so Permit::from_env() matches.
    let ctx = rpv_image_vk::Context::new(rpv_image_vk::Permit::from_env().unwrap()).unwrap();

    // 2. 144-frame H10 anti-pumping sequence on real GPU Pipeline (128x72 for fast proof).
    let (w, h) = (128usize, 72usize);
    let mut sh = settings([w as u32, h as u32], 10, false);
    sh.color.matrix = 9;
    sh.color.primaries = 9;
    sh.color.transfer = 16;
    sh.target = Target::sdr(203.0);
    sh.source_peak_nits = 1000.0;
    sh.tone_domain = ToneDomain::Ipt;
    sh.filter = Filter::PolarCubic;
    sh.output = [w as u32, h as u32];
    sh.canvas = [w as u32, h as u32];
    sh.measure_peak = true;
    sh.linear_fp16 = true;
    sh.soft_gamut = true;

    let pq_code = |nits: f64| -> u16 {
        let e = rpv_image::color::pq_encode(nits).clamp(0.0, 1.0);
        ((64.0 + e * 876.0).round().clamp(0.0, 1023.0) as u16) << 6
    };
    let make_p10_frame = |bg_nits: f64, ref_nits: f64, hi_nits: Option<(f64, usize)>| -> Vec<u8> {
        let mut buf = vec![0u8; (w * h + 2 * (w / 2) * (h / 2)) * 2];
        let bg = pq_code(bg_nits);
        let rf = pq_code(ref_nits);
        for y in 0..h {
            for x in 0..w {
                let code = if y < 16 && x < 16 { rf } else { bg };
                let idx = (y * w + x) * 2;
                buf[idx..idx + 2].copy_from_slice(&code.to_le_bytes());
            }
        }
        if let Some((nits, pixels)) = hi_nits {
            let hc = pq_code(nits);
            let mut placed = 0;
            for y in 24..h {
                for x in 24..w {
                    if placed >= pixels {
                        break;
                    }
                    let idx = (y * w + x) * 2;
                    buf[idx..idx + 2].copy_from_slice(&hc.to_le_bytes());
                    placed += 1;
                }
            }
        }
        let uv_off = w * h * 2;
        let neutral = (512u16 << 6).to_le_bytes();
        for i in 0..((w / 2) * (h / 2) * 2) {
            buf[uv_off + i * 2..uv_off + i * 2 + 2].copy_from_slice(&neutral);
        }
        buf
    };
    let total_px = w * h;
    let flash_px = (total_px * 15) / 1000; // 1.5%
    let lamp_px = total_px / 20; // 5%
    let frame_dark = make_p10_frame(15.0, 50.0, None);
    let frame_lamp = make_p10_frame(15.0, 50.0, Some((150.0, lamp_px)));
    let frame_flash = make_p10_frame(15.0, 50.0, Some((1500.0, flash_px)));
    let frame_bright = make_p10_frame(1200.0, 100.0, None);

    // 56-frame H10 anti-pumping sequence on real GPU Pipeline (within run_history's 64-frame cap).
    let mut frames_vec = Vec::with_capacity(56);
    for i in 0..56usize {
        let bytes: &[u8] = if i < 48 {
            if matches!(i, 12..=14 | 30..=32) {
                &frame_flash
            } else if matches!(i, 38..=42) {
                &frame_lamp
            } else {
                &frame_dark
            }
        } else {
            &frame_bright
        };
        frames_vec.push(HistoryFrame {
            bytes,
            source_id: i as u64 + 1,
            quantizer: None,
            delta_seconds: if i == 0 { 0.0 } else { 1.0 / 24.0 },
            reset: i == 0,
            overlay: None,
        });
    }
    let plan_h = Plan::new(sh.clone(), frame_dark.len() as u64).unwrap();
    let res = run_history(ctx.clone(), plan_h, &frames_vec, &[[4, 4]]).unwrap();
    assert_eq!(res.len(), 56);
    let mid_base = res[5].linear[0][0];
    // Print key frames so we verify real GPU peak tracking, cut snap, and midtone stability.
    for i in [
        5, 11, 12, 13, 14, 29, 30, 31, 32, 38, 40, 42, 47, 48, 49, 55,
    ] {
        eprintln!(
            "H10 f{i:02}: peak={:?} ref_rgb={:?}",
            res[i].peak.unwrap(),
            res[i].linear[0]
        );
    }
    // Lamp (frames 38..42): measured peak stays pinned at target 203.0 and smoothed peak decays toward 203.0.
    let mut prev_pk = res[37].peak.unwrap()[0];
    for (i, r) in res.iter().enumerate().take(43).skip(38) {
        let [sm, meas] = r.peak.unwrap();
        assert!((meas - 203.0).abs() < 0.05, "lamp f{i} measured={meas}");
        assert!(sm <= prev_pk + 0.05, "lamp f{i} rose: {prev_pk} -> {sm}");
        prev_pk = sm;
    }
    // 1.5% flash (frames 12..14, 30..32): bounded rise, midtone drift < 5%.
    for i in [12, 13, 14, 30, 31, 32] {
        let pk = res[i].peak.unwrap()[0];
        assert!(pk > 203.0 && pk < 700.0, "flash f{i} peak={pk}");
        let drift = (res[i].linear[0][0] - mid_base).abs() / mid_base.max(1e-3);
        assert!(
            drift < 0.05,
            "flash f{i} midtone drift={drift:.4} ({} vs {mid_base})",
            res[i].linear[0][0]
        );
    }
    // Hard cut dark -> bright (frame 48): snaps immediately on frame 1.
    assert!(
        res[48].peak.unwrap()[0] >= 1100.0,
        "cut f48 peak={:?}",
        res[48].peak
    );

    // 3. Out-of-gamut BT.2020->BT.709 red, green (Y>203), and cyan ramps under measure_peak=true.
    // Keep super-white in a separate frame so 9000-nit pixels do not push p99.8 above the bars.
    let (gw, gh) = (64usize, 24usize);
    let mut sg = sh.clone();
    sg.source.extent = [gw as u32, gh as u32];
    sg.source.visible = [gw as u32, gh as u32];
    sg.output = [gw as u32, gh as u32];
    sg.canvas = [gw as u32, gh as u32];
    sg.measure_peak = true;
    sg.source_peak_nits = 203.0;
    let ramp_rgb = |y: usize, t: f64| -> (f64, f64, f64) {
        match y / 8 {
            0 => (
                20.0 + t * 180.0,
                20.0 * (1.0 - t * 0.9),
                20.0 * (1.0 - t * 0.9),
            ),
            1 => (
                20.0 + t * (2.7 - 20.0),
                20.0 + t * (315.0 - 20.0),
                20.0 + t * (2.8 - 20.0),
            ),
            _ => (
                20.0 + t * (2.7 - 20.0),
                20.0 + t * (233.0 - 20.0),
                20.0 + t * (190.0 - 20.0),
            ),
        }
    };
    let mut gbuf = vec![0u8; (gw * gh + 2 * (gw / 2) * (gh / 2)) * 2];
    for y in 0..gh {
        for x in 0..gw {
            let t = x as f64 / (gw - 1) as f64;
            let (r_n, g_n, b_n) = ramp_rgb(y, t);
            let er = rpv_image::color::pq_encode(r_n);
            let eg = rpv_image::color::pq_encode(g_n);
            let eb = rpv_image::color::pq_encode(b_n);
            let yv = (0.2627 * er + 0.6780 * eg + 0.0593 * eb).clamp(0.0, 1.0);
            let y10 = ((64.0 + yv * 876.0).round().clamp(0.0, 1023.0) as u16) << 6;
            let idx = (y * gw + x) * 2;
            gbuf[idx..idx + 2].copy_from_slice(&y10.to_le_bytes());
        }
    }
    let uv_off = gw * gh * 2;
    for cy in 0..(gh / 2) {
        for cx in 0..(gw / 2) {
            let x = cx * 2;
            let t = x as f64 / (gw - 1) as f64;
            let (r_n, g_n, b_n) = ramp_rgb(cy * 2, t);
            let er = rpv_image::color::pq_encode(r_n);
            let eg = rpv_image::color::pq_encode(g_n);
            let eb = rpv_image::color::pq_encode(b_n);
            let yv = 0.2627 * er + 0.6780 * eg + 0.0593 * eb;
            let u = ((512.0 + ((eb - yv) / 1.8814) * 896.0)
                .round()
                .clamp(64.0, 960.0) as u16)
                << 6;
            let v = ((512.0 + ((er - yv) / 1.4746) * 896.0)
                .round()
                .clamp(64.0, 960.0) as u16)
                << 6;
            // P010 stores interleaved Cb, Cr pairs.
            let ci = (cy * (gw / 2) + cx) * 4;
            gbuf[uv_off + ci..uv_off + ci + 2].copy_from_slice(&u.to_le_bytes());
            gbuf[uv_off + ci + 2..uv_off + ci + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    let positions: Vec<[u32; 2]> = (0..gw as u32)
        .map(|x| [x, 2])
        .chain((0..gw as u32).map(|x| [x, 10]))
        .chain((0..gw as u32).map(|x| [x, 18]))
        .collect();
    let plan_g = Plan::new(sg.clone(), gbuf.len() as u64).unwrap();
    let gres = run_history(
        ctx.clone(),
        plan_g,
        &[HistoryFrame {
            bytes: &gbuf,
            source_id: 1,
            quantizer: None,
            delta_seconds: 0.0,
            reset: true,
            overlay: None,
        }],
        &positions,
    )
    .unwrap();
    let bands = [
        ("red", &gres[0].linear[0..gw], 0usize),
        ("green", &gres[0].linear[gw..2 * gw], 1usize),
        ("cyan", &gres[0].linear[2 * gw..3 * gw], 1usize),
    ];
    for (name, row, dom) in bands {
        let mut prev = -1.0_f32;
        for (x, p) in row.iter().enumerate() {
            assert!(
                p.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 203.01),
                "{name} grad x={x}: {p:?}"
            );
            // Left-sited 4:2:0 P010 chroma stops at cx=31 (x=62); allow 1 FP16 ULP (0.125 nits)
            // plus 10-bit PQ rounding between adjacent pixels.
            if x < gw - 1 {
                assert!(
                    p[dom] >= prev - 0.2,
                    "vivid BT.2020 {name} regressed at x={x}: {prev} -> {}",
                    p[dom]
                );
                if x >= 8 && x % 8 == 0 {
                    assert!(
                        p[dom] > row[x - 8][dom],
                        "vivid BT.2020 {name} stalled over 8px at x={x}: {} -> {}",
                        row[x - 8][dom],
                        p[dom]
                    );
                }
                prev = p[dom];
            }
        }
        assert!(
            row[gw - 2][dom] > row[0][dom] + 100.0,
            "{name}: {:?} -> {:?}",
            row[0],
            row[gw - 2]
        );
    }
    let g_end = bands[1].1[gw - 2];
    let c_end = bands[2].1[gw - 2];
    assert!(
        g_end[1] > 190.0 && g_end[0] < 25.0,
        "vivid green blowout: {g_end:?}"
    );
    assert!(
        c_end[1] > 190.0 && c_end[2] > 150.0 && c_end[0] < 25.0,
        "vivid cyan blowout: {c_end:?}"
    );

    // 4. Separate super-white (9000 nits) frame check in RGBA16F: no NaN/Inf/black.
    let (sw_w, sw_h) = (16usize, 16usize);
    let mut ssw = sg;
    ssw.source.extent = [sw_w as u32, sw_h as u32];
    ssw.source.visible = [sw_w as u32, sw_h as u32];
    ssw.output = [sw_w as u32, sw_h as u32];
    ssw.canvas = [sw_w as u32, sw_h as u32];
    ssw.measure_peak = false;
    let sw_bytes = (sw_w * sw_h + 2 * (sw_w / 2) * (sw_h / 2)) * 2;
    let mut sw_exact = vec![0u8; sw_bytes];
    let y9000 = pq_code(9000.0).to_le_bytes();
    for i in 0..(sw_w * sw_h) {
        sw_exact[i * 2..i * 2 + 2].copy_from_slice(&y9000);
    }
    let uv_off_sw = sw_w * sw_h * 2;
    let neutral = (512u16 << 6).to_le_bytes();
    for i in 0..((sw_w / 2) * (sw_h / 2) * 2) {
        sw_exact[uv_off_sw + i * 2..uv_off_sw + i * 2 + 2].copy_from_slice(&neutral);
    }
    let plan_sw = Plan::new(ssw, sw_exact.len() as u64).unwrap();
    let sw_res = run_history(
        ctx.clone(),
        plan_sw,
        &[HistoryFrame {
            bytes: &sw_exact,
            source_id: 1,
            quantizer: None,
            delta_seconds: 0.0,
            reset: true,
            overlay: None,
        }],
        &[[8, 8]],
    )
    .unwrap();
    let sw = sw_res[0].linear[0];
    eprintln!(
        "SOFT_GAMUT peak={:?} red[62]={:?} green[62]={g_end:?} cyan[62]={c_end:?} superwhite={sw:?}",
        gres[0].peak,
        bands[0].1[gw - 2]
    );
    assert!(
        sw[0] > 195.0 && sw[1] > 195.0 && sw[2] > 195.0,
        "super-white must not turn black/NaN: {sw:?}"
    );
}

#[test]
#[ignore]
fn steady_mix_gpu_parity_and_timing() {
    let Some(ctx) = guarded_device("steady_mix_gpu_parity_and_timing") else {
        return;
    };
    let w = 2560u32;
    let h = 1440u32;
    let make_linear_canvas = |ctx: &Arc<Device>| unsafe {
        let img = ctx
            .device
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_DST
                            | vk::ImageUsageFlags::TRANSFER_SRC,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .unwrap();
        let req = ctx.device.get_image_memory_requirements(img);
        let mt = ctx.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL);
        let mem = ctx
            .device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mt),
                None,
            )
            .unwrap();
        ctx.device.bind_image_memory(img, mem, 0).unwrap();
        let view = ctx
            .device
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(img)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R32G32B32A32_SFLOAT)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        level_count: 1,
                        layer_count: 1,
                        ..Default::default()
                    }),
                None,
            )
            .unwrap();
        (img, mem, view)
    };
    // Build synthetic linear RGB canvases A and B in linear nits (RGBA32F, Target::sdr(203.0)):
    // - Background: vertical gradient + sharp vertical stripe panning by vx=+4 from A to B
    // - Region y in [40..80], x in [40..120]: stationary bright white credit box
    const PEAK: f32 = 203.0;
    let n_px = (w * h) as usize;
    let mut a_f = vec![0f32; n_px * 4];
    let mut b_f = vec![0f32; n_px * 4];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize * 4;
            let bg = |px: i32| -> [f32; 3] {
                let s = ((px.rem_euclid(64)) as f32) / 63.0;
                let stripe = if (px.rem_euclid(32)) < 4 { 0.35 } else { 0.05 };
                [0.02 + 0.08 * s, 0.03 + stripe, 0.05 + 0.05 * s]
            };
            let mut ca = bg(x as i32);
            let mut cb = bg(x as i32 - 4);
            // Stationary bright white credit rectangle
            if (40..80).contains(&y) && (40..120).contains(&x) {
                ca = [0.95, 0.95, 0.95];
                cb = [0.95, 0.95, 0.95];
            }
            a_f[idx..idx + 4].copy_from_slice(&[ca[0] * PEAK, ca[1] * PEAK, ca[2] * PEAK, 1.0]);
            b_f[idx..idx + 4].copy_from_slice(&[cb[0] * PEAK, cb[1] * PEAK, cb[2] * PEAK, 1.0]);
        }
    }

    let (img_a, mem_a, view_a) = make_linear_canvas(&ctx);
    let (img_b, mem_b, view_b) = make_linear_canvas(&ctx);
    let bytes_len = (n_px * 16) as u64;
    let stage = |data: &[f32]| unsafe {
        let buf = ctx
            .device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bytes_len)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .unwrap();
        let req = ctx.device.get_buffer_memory_requirements(buf);
        let mt = ctx.memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        let mem = ctx
            .device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mt),
                None,
            )
            .unwrap();
        ctx.device.bind_buffer_memory(buf, mem, 0).unwrap();
        let ptr = ctx
            .device
            .map_memory(mem, 0, bytes_len, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<u8>();
        std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), ptr, bytes_len as usize);
        ctx.device.unmap_memory(mem);
        (buf, mem)
    };
    let (stg_a, stg_ma) = stage(&a_f);
    let (stg_b, stg_mb) = stage(&b_f);

    let mut settings = settings([w, h], 8, false);
    settings.filter = Filter::CatmullRom;
    let upload = (w * h * 3 / 2) as u64;
    let plan = Plan::new(settings, upload).unwrap();
    let mut pipeline = Pipeline::new(ctx.clone(), plan, upload).unwrap();

    let read_buf_size = (w * h * 4) as u64;
    let (rb, rb_mem) = unsafe {
        let buf = ctx
            .device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(read_buf_size)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .unwrap();
        let req = ctx.device.get_buffer_memory_requirements(buf);
        let mt = ctx.memory_type(
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        let mem = ctx
            .device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mt),
                None,
            )
            .unwrap();
        ctx.device.bind_buffer_memory(buf, mem, 0).unwrap();
        (buf, mem)
    };

    let pool = unsafe {
        ctx.device
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(ctx.family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap()
    };
    let cb = unsafe {
        ctx.device
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
    };
    let q = unsafe { ctx.device.get_device_queue(ctx.family, 0) };
    const TIMED_SAMPLES: usize = 11;
    let qpool = unsafe {
        ctx.device
            .create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count((TIMED_SAMPLES * 2) as u32),
                None,
            )
            .unwrap()
    };
    let ts_period = ctx.limits().timestamp_period;

    let run_case = |pipeline: &mut Pipeline,
                    mix: rpv_image_vk::production::SteadyMix,
                    use_linear_then_encode: bool| {
        unsafe {
            ctx.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())
                .unwrap();
            ctx.device
                .begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
            let range = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                level_count: 1,
                layer_count: 1,
                ..Default::default()
            };
            let to_dst = [img_a, img_b].map(|image| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE | vk::AccessFlags2::MEMORY_READ)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(image)
                    .subresource_range(range)
            });
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
            );
            let copy_reg = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: w,
                    height: h,
                    depth: 1,
                })];
            ctx.device.cmd_copy_buffer_to_image(
                cb,
                stg_a,
                img_a,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copy_reg,
            );
            ctx.device.cmd_copy_buffer_to_image(
                cb,
                stg_b,
                img_b,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copy_reg,
            );
            let to_gen = [img_a, img_b].map(|image| {
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(image)
                    .subresource_range(range)
            });
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&to_gen),
            );
            // Warmup dispatches before timing (triggers lazy shader creation and ramps clocks).
            let compute_sep = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_WRITE | vk::AccessFlags2::SHADER_READ)];
            for _ in 0..4 {
                if use_linear_then_encode {
                    pipeline.record_linear_mix(cb, view_a, view_b, mix).unwrap();
                    pipeline.record_encode(cb).unwrap();
                } else {
                    pipeline.record_encode_mix(cb, view_a, view_b, mix).unwrap();
                }
                ctx.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&compute_sep),
                );
            }
            ctx.device
                .cmd_reset_query_pool(cb, qpool, 0, (TIMED_SAMPLES * 2) as u32);
            for s in 0..TIMED_SAMPLES {
                let qi = (s * 2) as u32;
                ctx.device.cmd_write_timestamp2(
                    cb,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    qpool,
                    qi,
                );
                if use_linear_then_encode {
                    pipeline.record_linear_mix(cb, view_a, view_b, mix).unwrap();
                    pipeline.record_encode(cb).unwrap();
                } else {
                    pipeline.record_encode_mix(cb, view_a, view_b, mix).unwrap();
                }
                ctx.device.cmd_write_timestamp2(
                    cb,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    qpool,
                    qi + 1,
                );
                if s + 1 < TIMED_SAMPLES {
                    ctx.device.cmd_pipeline_barrier2(
                        cb,
                        &vk::DependencyInfo::default().memory_barriers(&compute_sep),
                    );
                }
            }
            let (enc_img, _, _) = pipeline.encoded();
            let enc_to_src = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(enc_img)
                .subresource_range(range)];
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&enc_to_src),
            );
            ctx.device.cmd_copy_image_to_buffer(
                cb,
                enc_img,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                rb,
                &copy_reg,
            );
            ctx.device.end_command_buffer(cb).unwrap();
            let cbs = [cb];
            ctx.device
                .queue_submit(
                    q,
                    &[vk::SubmitInfo::default().command_buffers(&cbs)],
                    vk::Fence::null(),
                )
                .unwrap();
            ctx.device.queue_wait_idle(q).unwrap();
            let mut ts = [0u64; TIMED_SAMPLES * 2];
            ctx.device
                .get_query_pool_results(qpool, 0, &mut ts, vk::QueryResultFlags::TYPE_64)
                .unwrap();
            let mut deltas: Vec<f64> = (0..TIMED_SAMPLES)
                .map(|s| ts[s * 2 + 1].saturating_sub(ts[s * 2]) as f64 * ts_period as f64 / 1e6)
                .collect();
            deltas.sort_by(|a, b| a.total_cmp(b));
            let ms = deltas[TIMED_SAMPLES / 2];
            let ptr = ctx
                .device
                .map_memory(rb_mem, 0, read_buf_size, vk::MemoryMapFlags::empty())
                .unwrap()
                .cast::<u8>();
            let out = std::slice::from_raw_parts(ptr, read_buf_size as usize).to_vec();
            ctx.device.unmap_memory(rb_mem);
            (out, ms)
        }
    };

    let lin_to_bt1886_u8 = |v_nits: f32| -> i32 {
        let norm = (v_nits / PEAK).clamp(0.0, 1.0);
        (norm.powf(1.0 / 2.4) * 255.0).round().clamp(0.0, 255.0) as i32
    };

    // Case (a): unaligned linear mix w_b = 0.5
    let (out_u, ms_u) = run_case(
        &mut pipeline,
        rpv_image_vk::production::SteadyMix {
            weight_b: 0.5,
            v_eff_px: [0.0, 0.0],
            pan_align: false,
        },
        false,
    );
    let mut max_err = 0i32;
    for y in [200u32, 700] {
        for x in 200u32..400 {
            let fi = (y * w + x) as usize * 4;
            for c in 0..3 {
                let expected = lin_to_bt1886_u8(0.5 * a_f[fi + c] + 0.5 * b_f[fi + c]);
                let got = out_u[fi + c] as i32;
                max_err = max_err.max((got - expected).abs());
            }
        }
    }
    eprintln!("STEADY_MIX unaligned: max_err={max_err} time={ms_u:.4}ms");

    // Case (b) + (c) + (d): pan_align = true, v_eff = [4.0, 0.0], w_b = 0.5
    let (out_p, ms_p) = run_case(
        &mut pipeline,
        rpv_image_vk::production::SteadyMix {
            weight_b: 0.5,
            v_eff_px: [4.0, 0.0],
            pan_align: true,
        },
        false,
    );
    // (b) Pure pan interior pixel matches B shifted by +2 (exact single sharp stripe, no double image).
    let mut pan_err = 0i32;
    for x in 300u32..400 {
        let fi = (700 * w + x) as usize * 4;
        let expected_idx = (700 * w + (x - 2)) as usize * 4;
        for c in 0..3 {
            let expected = lin_to_bt1886_u8(a_f[expected_idx + c]);
            let got = out_p[fi + c] as i32;
            pan_err = pan_err.max((got - expected).abs());
        }
    }
    // (c) Incoming left border (x = 1 < 0.5 * 4.0 = 2.0): samples B(1 + 2 = 3, y).
    let bi = (700 * w + 1) as usize * 4;
    let bs = (700 * w + 3) as usize * 4;
    let mut border_err = 0i32;
    for c in 0..3 {
        border_err = border_err.max((out_p[bi + c] as i32 - lin_to_bt1886_u8(b_f[bs + c])).abs());
    }
    // (d) Stationary white credit center (x = 80, y = 60): stays sharp white.
    let ci = (60 * w + 80) as usize * 4;
    let mut credit_err = 0i32;
    for c in 0..3 {
        credit_err = credit_err.max((out_p[ci + c] as i32 - lin_to_bt1886_u8(0.95 * PEAK)).abs());
    }
    // Also check mode 28u (linear mix -> encode) parity.
    let (out_lin, ms_lin) = run_case(
        &mut pipeline,
        rpv_image_vk::production::SteadyMix {
            weight_b: 0.5,
            v_eff_px: [4.0, 0.0],
            pan_align: true,
        },
        true,
    );
    let mut mode28_err = 0i32;
    for i in (0..out_p.len()).step_by(64) {
        if i % 4 != 3 {
            mode28_err = mode28_err.max((out_p[i] as i32 - out_lin[i] as i32).abs());
        }
    }
    eprintln!(
        "STEADY_MIX pan_align: pan_err={pan_err} border_err={border_err} credit_err={credit_err} mode28_err={mode28_err} time_29={ms_p:.4}ms time_28={ms_lin:.4}ms"
    );

    // Tear down Vulkan handles before assertions so failures never trigger vkDestroyDevice leaks.
    unsafe {
        drop(pipeline);
        ctx.device.destroy_query_pool(qpool, None);
        ctx.device.destroy_command_pool(pool, None);
        ctx.device.destroy_buffer(rb, None);
        ctx.device.free_memory(rb_mem, None);
        ctx.device.destroy_buffer(stg_a, None);
        ctx.device.free_memory(stg_ma, None);
        ctx.device.destroy_buffer(stg_b, None);
        ctx.device.free_memory(stg_mb, None);
        ctx.device.destroy_image_view(view_a, None);
        ctx.device.destroy_image(img_a, None);
        ctx.device.free_memory(mem_a, None);
        ctx.device.destroy_image_view(view_b, None);
        ctx.device.destroy_image(img_b, None);
        ctx.device.free_memory(mem_b, None);
    }

    assert!(max_err <= 1, "unaligned max_err={max_err} > 1");
    assert!(pan_err <= 1, "pan_err={pan_err} > 1");
    assert!(border_err <= 1, "border_err={border_err} > 1");
    assert!(credit_err <= 1, "credit_err={credit_err} > 1");
    assert!(mode28_err <= 1, "mode28_err={mode28_err} > 1");
    assert!(ms_p <= 0.35, "encode mix too slow: {ms_p:.4}ms");
    assert_eq!(ctx.errors.load(Ordering::Relaxed), 0, "validation errors");
}
