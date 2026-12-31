//! Vulkan Video capabilities and owned, windowless device context.

use ash::vk::TaggedStructure;
use ash::{khr, vk};
use rpv_core::{Codec, Error, Result};
use std::ffi::CStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    Yuv420,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    Coincide,
    Distinct,
}

#[derive(Clone, Debug)]
pub struct CodecCaps {
    pub codec: Codec,
    pub profile: u32,
    pub max_level: Option<u32>,
    pub bit_depth: u8,
    pub chroma: Chroma,
    pub min_extent: vk::Extent2D,
    pub max_extent: vk::Extent2D,
    pub max_dpb_slots: u32,
    pub max_active_refs: u32,
    pub output: OutputMode,
    pub coincide: bool,
    pub distinct: bool,
    pub film_grain: bool,
    pub h264_layout: vk::VideoDecodeH264PictureLayoutFlagsKHR,
    pub format: vk::Format,
    pub bitstream_offset_alignment: u64,
    pub bitstream_size_alignment: u64,
    pub granularity: vk::Extent2D,
    pub std_header_version: vk::ExtensionProperties,
    pub separate_reference_images: bool,
}

#[derive(Debug)]
pub struct Requirements {
    pub extensions: Vec<&'static CStr>,
    pub decode_family: u32,
    pub codecs: Vec<CodecCaps>,
    pub query_status: bool,
    pub unified_layouts: bool,
    /// Queue family of the optical-flow accelerator, when `VK_NV_optical_flow` is usable.
    pub optical_flow: Option<u32>,
}

impl Requirements {
    /// A device context without Vulkan Video: the card still runs the image graph and the
    /// motion engine on pictures the processor decoded.
    pub fn compute_only(family: u32) -> Self {
        Self {
            extensions: Vec::new(),
            decode_family: family,
            codecs: Vec::new(),
            query_status: false,
            unified_layouts: false,
            optical_flow: None,
        }
    }
}

pub(crate) fn output_mode_override() -> Result<Option<OutputMode>> {
    parse_output_mode_override(std::env::var("RPV_VKVIDEO_OUTPUT").ok().as_deref())
}

fn parse_output_mode_override(val: Option<&str>) -> Result<Option<OutputMode>> {
    match val {
        None | Some("") | Some("auto") => Ok(None),
        Some("coincide") => Ok(Some(OutputMode::Coincide)),
        Some("distinct") => Ok(Some(OutputMode::Distinct)),
        Some(other) => Err(Error::Unsupported(format!(
            "unknown RPV_VKVIDEO_OUTPUT mode: {other}"
        ))),
    }
}

fn choose_output_with(
    flags: vk::VideoDecodeCapabilityFlagsKHR,
    coincide_format: bool,
    distinct_format: bool,
    unified_layouts: bool,
    force_mode: Option<OutputMode>,
) -> Option<OutputMode> {
    let can_coincide = unified_layouts
        && coincide_format
        && flags.contains(vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_COINCIDE);
    let can_distinct = distinct_format
        && flags.contains(vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_DISTINCT);
    match force_mode {
        Some(OutputMode::Coincide) => can_coincide.then_some(OutputMode::Coincide),
        Some(OutputMode::Distinct) => can_distinct.then_some(OutputMode::Distinct),
        None if can_coincide => Some(OutputMode::Coincide),
        None if can_distinct => Some(OutputMode::Distinct),
        None => None,
    }
}

/// Queries profiles and their actual image formats, without creating a device.
pub fn probe(
    entry: &ash::Entry,
    instance: &ash::Instance,
    pdev: vk::PhysicalDevice,
) -> Option<Requirements> {
    let exts = unsafe { instance.enumerate_device_extension_properties(pdev).ok()? };
    let has = |name: &CStr| {
        exts.iter()
            .any(|e| e.extension_name_as_c_str().ok() == Some(name))
    };
    if !has(khr::video_queue::NAME) || !has(khr::video_decode_queue::NAME) {
        return None;
    }
    let len = unsafe { instance.get_physical_device_queue_family_properties2_len(pdev) };
    let mut video = vec![vk::QueueFamilyVideoPropertiesKHR::default(); len];
    let mut status = vec![vk::QueueFamilyQueryResultStatusPropertiesKHR::default(); len];
    let mut families: Vec<_> = video
        .iter_mut()
        .zip(&mut status)
        .map(|(v, s)| vk::QueueFamilyProperties2::default().push(v).push(s))
        .collect();
    unsafe { instance.get_physical_device_queue_family_properties2(pdev, &mut families) };
    let flags: Vec<_> = families
        .iter()
        .map(|p| p.queue_family_properties.queue_flags)
        .collect();
    drop(families);
    let mut unified = vk::PhysicalDeviceUnifiedImageLayoutsFeaturesKHR::default();
    if has(khr::unified_image_layouts::NAME) {
        let mut features = vk::PhysicalDeviceFeatures2::default().push(&mut unified);
        unsafe { instance.get_physical_device_features2(pdev, &mut features) };
    }
    let unified_layouts = std::env::var_os("RPV_VKVIDEO_NO_UNIFIED").is_none()
        && unified.unified_image_layouts != 0
        && unified.unified_image_layouts_video != 0;
    let force_mode = output_mode_override().ok().flatten();
    let api = khr::video_queue::Instance::load(entry, instance);
    let mut best = None;
    for (family, flags) in flags.iter().enumerate() {
        if !flags.contains(vk::QueueFlags::VIDEO_DECODE_KHR) {
            continue;
        }
        let ops = video[family].video_codec_operations;
        let mut extensions = vec![khr::video_queue::NAME, khr::video_decode_queue::NAME];
        if unified_layouts {
            extensions.push(khr::unified_image_layouts::NAME);
        }
        let mut codecs = Vec::new();
        let candidates = [
            (
                Codec::H264,
                khr::video_decode_h264::NAME,
                vk::VideoCodecOperationFlagsKHR::DECODE_H264,
                vec![(66, 8), (77, 8), (100, 8)],
            ),
            (
                Codec::Hevc,
                khr::video_decode_h265::NAME,
                vk::VideoCodecOperationFlagsKHR::DECODE_H265,
                vec![(1, 8), (2, 8), (2, 10), (3, 8), (4, 8), (4, 10)],
            ),
            (
                Codec::Av1,
                khr::video_decode_av1::NAME,
                vk::VideoCodecOperationFlagsKHR::DECODE_AV1,
                vec![(0, 8), (0, 10)],
            ),
            (
                Codec::Vp9,
                khr::video_decode_vp9::NAME,
                vk::VideoCodecOperationFlagsKHR::DECODE_VP9,
                vec![(0, 8), (2, 10)],
            ),
        ];
        for (codec, ext, op, profiles) in candidates {
            if !has(ext) || !ops.contains(op) {
                continue;
            }
            if codec == Codec::Vp9 {
                let mut vp9 = vk::PhysicalDeviceVideoDecodeVP9FeaturesKHR::default();
                let mut f = vk::PhysicalDeviceFeatures2::default().push(&mut vp9);
                unsafe { instance.get_physical_device_features2(pdev, &mut f) };
                if vp9.video_decode_vp9 == 0 {
                    continue;
                }
            }
            let before = codecs.len();
            for (profile, depth) in profiles {
                let mut h264 = vk::VideoDecodeH264ProfileInfoKHR::default()
                    .std_profile_idc(profile)
                    .picture_layout(
                        vk::VideoDecodeH264PictureLayoutFlagsKHR::INTERLACED_INTERLEAVED_LINES,
                    );
                let mut h265 =
                    vk::VideoDecodeH265ProfileInfoKHR::default().std_profile_idc(profile);
                let mut av1 = vk::VideoDecodeAV1ProfileInfoKHR::default()
                    .std_profile(profile)
                    .film_grain_support(false);
                let mut vp9 = vk::VideoDecodeVP9ProfileInfoKHR::default().std_profile(profile);
                let bits = if depth == 8 {
                    vk::VideoComponentBitDepthFlagsKHR::TYPE_8
                } else {
                    vk::VideoComponentBitDepthFlagsKHR::TYPE_10
                };
                let mut p = vk::VideoProfileInfoKHR::default()
                    .video_codec_operation(op)
                    .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
                    .luma_bit_depth(bits)
                    .chroma_bit_depth(bits);
                p = match codec {
                    Codec::H264 => p.push(&mut h264),
                    Codec::Hevc => p.push(&mut h265),
                    Codec::Av1 => p.push(&mut av1),
                    _ => p.push(&mut vp9),
                };
                let mut found = query_profile(
                    &api,
                    pdev,
                    &p,
                    codec.clone(),
                    profile,
                    depth,
                    unified_layouts,
                    force_mode,
                );
                if codec == Codec::H264 && found.is_none() {
                    h264.picture_layout = vk::VideoDecodeH264PictureLayoutFlagsKHR::PROGRESSIVE;
                    let p = vk::VideoProfileInfoKHR::default()
                        .video_codec_operation(op)
                        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
                        .luma_bit_depth(bits)
                        .chroma_bit_depth(bits)
                        .push(&mut h264);
                    found = query_profile(
                        &api,
                        pdev,
                        &p,
                        codec.clone(),
                        profile,
                        depth,
                        unified_layouts,
                        force_mode,
                    );
                }
                if let Some(mut caps) = found {
                    caps.h264_layout = h264.picture_layout;
                    // Film grain is a separate AV1 profile capability, requiring distinct output.
                    if codec == Codec::Av1 {
                        av1.film_grain_support = vk::TRUE;
                        let grain = vk::VideoProfileInfoKHR::default()
                            .video_codec_operation(op)
                            .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
                            .luma_bit_depth(bits)
                            .chroma_bit_depth(bits)
                            .push(&mut av1);
                        caps.film_grain = query_profile(
                            &api,
                            pdev,
                            &grain,
                            codec.clone(),
                            profile,
                            depth,
                            unified_layouts,
                            force_mode,
                        )
                        .is_some_and(|c| c.distinct);
                    }
                    codecs.push(caps);
                }
            }
            if codecs.len() > before {
                extensions.push(ext);
            }
        }
        if !codecs.is_empty()
            && best
                .as_ref()
                .is_none_or(|r: &Requirements| r.codecs.len() < codecs.len())
        {
            best = Some(Requirements {
                extensions,
                decode_family: family as u32,
                codecs,
                query_status: status[family].query_result_status_support != 0,
                unified_layouts,
                optical_flow: None,
            });
        }
    }
    let mut best = best?;
    let mut flow = vk::PhysicalDeviceOpticalFlowFeaturesNV::default();
    if has(ash::nv::optical_flow::NAME) {
        let mut features = vk::PhysicalDeviceFeatures2::default().push(&mut flow);
        unsafe { instance.get_physical_device_features2(pdev, &mut features) };
    }
    if flow.optical_flow != 0 {
        best.optical_flow = flags
            .iter()
            .position(|f| f.contains(vk::QueueFlags::OPTICAL_FLOW_NV))
            .map(|f| f as u32);
    }
    if best.optical_flow.is_some() {
        best.extensions.push(ash::nv::optical_flow::NAME);
    }
    Some(best)
}

#[allow(clippy::too_many_arguments)]
fn query_profile(
    api: &khr::video_queue::Instance,
    pdev: vk::PhysicalDevice,
    profile: &vk::VideoProfileInfoKHR<'_>,
    codec: Codec,
    id: u32,
    depth: u8,
    unified_layouts: bool,
    force_mode: Option<OutputMode>,
) -> Option<CodecCaps> {
    let mut decode = vk::VideoDecodeCapabilitiesKHR::default();
    let mut h264 = vk::VideoDecodeH264CapabilitiesKHR::default();
    let mut h265 = vk::VideoDecodeH265CapabilitiesKHR::default();
    let mut av1 = vk::VideoDecodeAV1CapabilitiesKHR::default();
    let mut vp9 = vk::VideoDecodeVP9CapabilitiesKHR::default();
    let mut caps = vk::VideoCapabilitiesKHR::default().push(&mut decode);
    caps = match codec {
        Codec::H264 => caps.push(&mut h264),
        Codec::Hevc => caps.push(&mut h265),
        Codec::Av1 => caps.push(&mut av1),
        _ => caps.push(&mut vp9),
    };
    unsafe {
        api.get_physical_device_video_capabilities(pdev, profile, &mut caps)
            .ok()?
    };
    let format = if depth == 8 {
        vk::Format::G8_B8R8_2PLANE_420_UNORM
    } else {
        vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
    };
    let output_usage = vk::ImageUsageFlags::VIDEO_DECODE_DST_KHR
        | vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::TRANSFER_SRC;
    let dpb_usage = vk::ImageUsageFlags::VIDEO_DECODE_DPB_KHR;
    let coincide = format_supported(api, pdev, profile, format, output_usage | dpb_usage);
    let distinct = format_supported(api, pdev, profile, format, output_usage)
        && format_supported(api, pdev, profile, format, dpb_usage);
    let mut result = CodecCaps {
        codec,
        max_level: None,
        profile: id,
        bit_depth: depth,
        chroma: Chroma::Yuv420,
        min_extent: caps.min_coded_extent,
        max_extent: caps.max_coded_extent,
        max_dpb_slots: caps.max_dpb_slots,
        max_active_refs: caps.max_active_reference_pictures,
        output: OutputMode::Distinct,
        coincide: false,
        distinct: false,
        film_grain: false,
        h264_layout: vk::VideoDecodeH264PictureLayoutFlagsKHR::PROGRESSIVE,
        format,
        bitstream_offset_alignment: caps.min_bitstream_buffer_offset_alignment,
        bitstream_size_alignment: caps.min_bitstream_buffer_size_alignment,
        granularity: caps.picture_access_granularity,
        std_header_version: caps.std_header_version,
        separate_reference_images: caps
            .flags
            .contains(vk::VideoCapabilityFlagsKHR::SEPARATE_REFERENCE_IMAGES),
    };
    result.max_level = match result.codec {
        Codec::H264 => Some(h264.max_level_idc),
        Codec::Hevc => Some(h265.max_level_idc),
        Codec::Av1 => Some(av1.max_level),
        _ => None,
    };
    result.output = choose_output_with(
        decode.flags,
        coincide,
        distinct,
        unified_layouts,
        force_mode,
    )?;
    result.coincide = coincide
        && decode
            .flags
            .contains(vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_COINCIDE);
    result.distinct = distinct
        && decode
            .flags
            .contains(vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_DISTINCT);
    Some(result)
}

fn format_supported(
    api: &khr::video_queue::Instance,
    pdev: vk::PhysicalDevice,
    profile: &vk::VideoProfileInfoKHR<'_>,
    format: vk::Format,
    usage: vk::ImageUsageFlags,
) -> bool {
    let profiles = [*profile];
    let mut list = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
    let info = vk::PhysicalDeviceVideoFormatInfoKHR::default()
        .image_usage(usage)
        .push(&mut list);
    unsafe {
        let Ok(n) = api.get_physical_device_video_format_properties_len(pdev, &info) else {
            return false;
        };
        let mut formats = vec![vk::VideoFormatPropertiesKHR::default(); n];
        let ok = api
            .get_physical_device_video_format_properties(pdev, &info, &mut formats)
            .is_ok();
        ok && formats.iter().any(|f| {
            f.format == format
                && f.image_type == vk::ImageType::TYPE_2D
                && f.image_tiling == vk::ImageTiling::OPTIMAL
                && f.image_usage_flags.contains(usage)
        })
    }
}

pub struct DeviceContext {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub pdev: vk::PhysicalDevice,
    pub device: ash::Device,
    pub decode: (u32, vk::Queue),
    pub compute_family: u32,
    pub compute_queue: vk::Queue,
    pub analysis_queue: vk::Queue,
    pub requirements: Requirements,
    /// The optical-flow queue; its submissions take its own entry in `queue_locks`.
    pub optical_flow: Option<(u32, vk::Queue)>,
    /// One mutex per distinct `vk::Queue` handle (sorted by raw handle) so independent queues
    /// submit concurrently and `lock_all_queues()` is deadlock-free.
    queue_locks: Vec<(u64, std::sync::Mutex<()>)>,
    fallback_lock: std::sync::Mutex<()>,
    pub pipeline_cache: Option<std::sync::Arc<std::sync::RwLock<vk::PipelineCache>>>,
    pub pipeline_cache_seeded: std::sync::Arc<std::sync::atomic::AtomicBool>,
    validation: Option<validation_layer::Validation>,
    int8_enabled: bool,
    coop_k_tile: u32,
    coop_subgroup: bool,
    coop_fp16: bool,
    storage16_enabled: bool,
    pub pipeline_creation_cache_control: bool,
    pub(crate) limits: vk::PhysicalDeviceLimits,
}

#[derive(Clone, Copy, Default)]
struct NnCaps {
    int8_enabled: bool,
    coop_k_tile: u32,
    coop_subgroup: bool,
    coop_fp16: bool,
    storage16_enabled: bool,
    pipeline_creation_cache_control: bool,
}

fn probe_nn_caps(entry: &ash::Entry, instance: &ash::Instance, pdev: vk::PhysicalDevice) -> NnCaps {
    let props = unsafe { instance.get_physical_device_properties(pdev) };
    let base = unsafe { instance.get_physical_device_features(pdev) };
    let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
    let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
    let mut q = vk::PhysicalDeviceFeatures2::default()
        .push(&mut f12)
        .push(&mut f13);
    unsafe { instance.get_physical_device_features2(pdev, &mut q) };
    let exts = unsafe { instance.enumerate_device_extension_properties(pdev) }.unwrap_or_default();
    let has_coop = exts
        .iter()
        .any(|e| e.extension_name_as_c_str().ok() == Some(ash::khr::cooperative_matrix::NAME));
    let int8_enabled = std::env::var_os("RPV_TEST_NO_INT8").is_none()
        && props.api_version >= vk::API_VERSION_1_3
        && f12.shader_int8 != 0
        && f13.shader_integer_dot_product != 0;
    let coop = if int8_enabled && has_coop {
        unsafe { rpv_nn::probe_coop_matrix_int8(entry, instance, pdev) }
    } else {
        rpv_nn::CoopMatrixSupport::default()
    };
    NnCaps {
        int8_enabled,
        coop_k_tile: coop.k_tile,
        coop_subgroup: coop.need_subgroup_size_control,
        coop_fp16: coop.fp16,
        storage16_enabled: base.shader_storage_image_extended_formats != 0,
        pipeline_creation_cache_control: props.api_version >= vk::API_VERSION_1_3
            && f13.pipeline_creation_cache_control != 0,
    }
}

fn queue_indices(queue_count: u32) -> (u32, u32, usize) {
    let compute_q_idx = u32::from(queue_count >= 2);
    let analysis_q_idx = if queue_count >= 3 { 2 } else { compute_q_idx };
    let main_count = if queue_count >= 3 {
        3
    } else if queue_count >= 2 {
        2
    } else {
        1
    };
    (compute_q_idx, analysis_q_idx, main_count)
}

fn build_queue_locks(
    device: &ash::Device,
    compute_family: u32,
    queues: &[vk::Queue],
) -> Vec<(u64, std::sync::Mutex<()>)> {
    use vk::Handle as _;
    let q0 = unsafe { device.get_device_queue(compute_family, 0) };
    let mut ids = Vec::with_capacity(queues.len() + 1);
    ids.push(q0.as_raw());
    ids.extend(queues.iter().map(|q| q.as_raw()));
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter()
        .map(|id| (id, std::sync::Mutex::new(())))
        .collect()
}

impl DeviceContext {
    /// Takes ownership of the renderer's already-enabled Vulkan device and instance.
    ///
    /// # Safety
    /// The handles must be live and uniquely owned. All reported extensions, timeline
    /// semaphores, synchronization2, VP9 (when reported), and unified video layouts
    /// (when reported) must have been enabled; both queue families must be created.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn adopt(
        entry: ash::Entry,
        instance: ash::Instance,
        pdev: vk::PhysicalDevice,
        device: ash::Device,
        compute_family: u32,
        compute_queue_index: u32,
        analysis_queue_index: u32,
        requirements: Requirements,
    ) -> Result<Self> {
        let validation = validation_layer::Validation::new(&entry, &instance)?;
        let decode = (requirements.decode_family, unsafe {
            device.get_device_queue(requirements.decode_family, 0)
        });
        let compute_queue = unsafe { device.get_device_queue(compute_family, compute_queue_index) };
        let analysis_queue =
            unsafe { device.get_device_queue(compute_family, analysis_queue_index) };
        let optical_flow = requirements
            .optical_flow
            .map(|f| (f, unsafe { device.get_device_queue(f, 0) }));
        let mut tracked = vec![decode.1, compute_queue, analysis_queue];
        if let Some((_, q)) = optical_flow {
            tracked.push(q);
        }
        let queue_locks = build_queue_locks(&device, compute_family, &tracked);
        let nn_caps = probe_nn_caps(&entry, &instance, pdev);
        let limits = unsafe { instance.get_physical_device_properties(pdev) }.limits;
        Ok(Self {
            entry,
            instance,
            pdev,
            device,
            decode,
            compute_family,
            compute_queue,
            analysis_queue,
            optical_flow,
            requirements,
            queue_locks,
            fallback_lock: std::sync::Mutex::new(()),
            pipeline_cache: None,
            pipeline_cache_seeded: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            validation,
            int8_enabled: nn_caps.int8_enabled,
            coop_k_tile: nn_caps.coop_k_tile,
            coop_subgroup: nn_caps.coop_subgroup,
            coop_fp16: nn_caps.coop_fp16,
            storage16_enabled: nn_caps.storage16_enabled,
            pipeline_creation_cache_control: nn_caps.pipeline_creation_cache_control,
            limits,
        })
    }

    pub fn queue_lock(&self, queue: vk::Queue) -> &std::sync::Mutex<()> {
        use vk::Handle as _;
        let id = queue.as_raw();
        match self.queue_locks.binary_search_by_key(&id, |(k, _)| *k) {
            Ok(i) => &self.queue_locks[i].1,
            Err(_) => &self.fallback_lock,
        }
    }

    pub fn lock_queue(&self, queue: vk::Queue) -> std::sync::MutexGuard<'_, ()> {
        self.queue_lock(queue)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_all_queues(&self) -> Vec<std::sync::MutexGuard<'_, ()>> {
        let mut guards = Vec::with_capacity(self.queue_locks.len() + 1);
        for (_, m) in &self.queue_locks {
            guards.push(m.lock().unwrap_or_else(|e| e.into_inner()));
        }
        guards.push(self.fallback_lock.lock().unwrap_or_else(|e| e.into_inner()));
        guards
    }

    pub fn with_pipeline_cache(
        mut self,
        cache: std::sync::Arc<std::sync::RwLock<vk::PipelineCache>>,
        seeded: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.pipeline_cache = Some(cache);
        self.pipeline_cache_seeded = seeded;
        self
    }

    pub fn device_name(&self) -> String {
        let props = unsafe { self.instance.get_physical_device_properties(self.pdev) };
        unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn driver_version(&self) -> u32 {
        unsafe { self.instance.get_physical_device_properties(self.pdev) }.driver_version
    }

    pub fn timestamp_period(&self) -> f32 {
        self.limits.timestamp_period
    }

    pub fn queue_timestamp_valid_bits(&self, family: u32) -> u32 {
        let families = unsafe {
            self.instance
                .get_physical_device_queue_family_properties(self.pdev)
        };
        families
            .get(family as usize)
            .map_or(0, |q| q.timestamp_valid_bits)
    }

    pub fn validation_enabled(&self) -> bool {
        self.validation.is_some()
            || std::env::var("VK_INSTANCE_LAYERS")
                .is_ok_and(|v| v.contains("VK_LAYER_KHRONOS_validation"))
    }

    pub fn headless() -> Result<Self> {
        let (entry, instance) = Self::create_headless_instance()?;
        let result = Self::create_headless(entry.clone(), instance.clone());
        if result.is_err() {
            unsafe { instance.destroy_instance(None) };
        }
        result
    }

    /// Creates a windowless compute context without requiring Vulkan Video decode queues,
    /// prioritizing discrete GPUs.
    pub fn headless_compute() -> Result<Self> {
        Self::headless_compute_with_flow(true)
    }

    pub fn headless_compute_with_flow(allow_nvof: bool) -> Result<Self> {
        let (entry, instance) = Self::create_headless_instance()?;
        let result = Self::create_headless_compute(entry.clone(), instance.clone(), allow_nvof);
        if result.is_err() {
            unsafe { instance.destroy_instance(None) };
        }
        result
    }

    fn create_headless_instance() -> Result<(ash::Entry, ash::Instance)> {
        let entry = unsafe { ash::Entry::load() }.map_err(|e| Error::Unsupported(e.to_string()))?;
        let app = vk::ApplicationInfo::default()
            .application_name(c"rpv-vkvideo")
            .api_version(vk::API_VERSION_1_3);
        let extensions: Vec<_> = if std::env::var_os("RPV_VKVIDEO_VALIDATION").is_some() {
            vec![ash::ext::debug_utils::NAME.as_ptr()]
        } else {
            Vec::new()
        };
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_extension_names(&extensions),
                None,
            )
        }
        .map_err(vk_error)?;
        Ok((entry, instance))
    }

    fn create_headless_compute(
        entry: ash::Entry,
        instance: ash::Instance,
        allow_nvof: bool,
    ) -> Result<Self> {
        let validation = validation_layer::Validation::new(&entry, &instance)?;
        let mut devices = unsafe { instance.enumerate_physical_devices() }.map_err(vk_error)?;
        devices.sort_by_key(|&pdev| {
            let ty = unsafe { instance.get_physical_device_properties(pdev) }.device_type;
            match ty {
                vk::PhysicalDeviceType::DISCRETE_GPU => 0,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
                vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
                vk::PhysicalDeviceType::OTHER => 3,
                vk::PhysicalDeviceType::CPU => 4,
                _ => 5,
            }
        });
        for pdev in devices {
            let exts = match unsafe { instance.enumerate_device_extension_properties(pdev) } {
                Ok(e) => e,
                Err(_) => continue,
            };
            let has = |name: &CStr| {
                exts.iter()
                    .any(|e| e.extension_name_as_c_str().ok() == Some(name))
            };
            let families = unsafe { instance.get_physical_device_queue_family_properties(pdev) };
            let Some(compute_family) = families
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
            else {
                continue;
            };
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut supported = vk::PhysicalDeviceFeatures2::default()
                .push(&mut f12)
                .push(&mut f13);
            unsafe { instance.get_physical_device_features2(pdev, &mut supported) };
            if f12.timeline_semaphore == 0 || f13.synchronization2 == 0 {
                continue;
            }
            let mut optical_flow_family = None;
            let mut flow_features = vk::PhysicalDeviceOpticalFlowFeaturesNV::default();
            if allow_nvof
                && std::env::var_os("RPV_TEST_NO_OPTICAL_FLOW").is_none()
                && has(ash::nv::optical_flow::NAME)
            {
                let mut f = vk::PhysicalDeviceFeatures2::default().push(&mut flow_features);
                unsafe { instance.get_physical_device_features2(pdev, &mut f) };
                if flow_features.optical_flow != 0 {
                    optical_flow_family = families
                        .iter()
                        .position(|q| q.queue_flags.contains(vk::QueueFlags::OPTICAL_FLOW_NV))
                        .map(|i| i as u32);
                }
            }
            let priority_three = [1.0, 0.0, 0.0];
            let (compute_q_idx, analysis_q_idx, main_count) =
                queue_indices(families[compute_family].queue_count);
            let main_prios = &priority_three[..main_count];
            let priority = [1.0];
            let mut queues = vec![
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(compute_family as u32)
                    .queue_priorities(main_prios),
            ];
            if let Some(f) = optical_flow_family
                && f != compute_family as u32
            {
                queues.push(
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(f)
                        .queue_priorities(&priority),
                );
            }
            let mut req = Requirements::compute_only(compute_family as u32);
            req.optical_flow = optical_flow_family;
            if optical_flow_family.is_some() {
                req.extensions.push(ash::nv::optical_flow::NAME);
            }
            let nn_caps = probe_nn_caps(&entry, &instance, pdev);
            let use_coop = nn_caps.coop_k_tile > 0;
            let mut extensions: Vec<_> = req.extensions.iter().map(|e| e.as_ptr()).collect();
            if use_coop {
                extensions.push(ash::khr::cooperative_matrix::NAME.as_ptr());
            }
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .shader_storage_image_extended_formats(nn_caps.storage16_enabled);
            let mut flow = vk::PhysicalDeviceOpticalFlowFeaturesNV::default().optical_flow(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
                .timeline_semaphore(true)
                .shader_int8(nn_caps.int8_enabled)
                .shader_float16(nn_caps.coop_fp16)
                .vulkan_memory_model(use_coop)
                .vulkan_memory_model_device_scope(use_coop);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .synchronization2(true)
                .pipeline_creation_cache_control(nn_caps.pipeline_creation_cache_control)
                .shader_integer_dot_product(nn_caps.int8_enabled)
                .subgroup_size_control(nn_caps.coop_subgroup);
            let mut f_coop =
                vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default().cooperative_matrix(true);
            let mut info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&extensions)
                .enabled_features(&enabled_features)
                .push(&mut f12)
                .push(&mut f13);
            if use_coop {
                info = info.push(&mut f_coop);
            }
            if req.optical_flow.is_some() {
                info = info.push(&mut flow);
            }
            let device = match unsafe { instance.create_device(pdev, &info, None) } {
                Ok(d) => d,
                Err(_) => continue,
            };
            let decode = (req.decode_family, unsafe {
                device.get_device_queue(req.decode_family, 0)
            });
            let compute_queue =
                unsafe { device.get_device_queue(compute_family as u32, compute_q_idx) };
            let analysis_queue =
                unsafe { device.get_device_queue(compute_family as u32, analysis_q_idx) };
            let optical_flow = req
                .optical_flow
                .map(|f| (f, unsafe { device.get_device_queue(f, 0) }));
            let mut tracked = vec![decode.1, compute_queue, analysis_queue];
            if let Some((_, q)) = optical_flow {
                tracked.push(q);
            }
            let queue_locks = build_queue_locks(&device, compute_family as u32, &tracked);
            let limits = unsafe { instance.get_physical_device_properties(pdev) }.limits;
            return Ok(Self {
                entry,
                instance,
                pdev,
                device,
                decode,
                compute_family: compute_family as u32,
                compute_queue,
                analysis_queue,
                optical_flow,
                requirements: req,
                queue_locks,
                fallback_lock: std::sync::Mutex::new(()),
                pipeline_cache: None,
                pipeline_cache_seeded: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                    false,
                )),
                validation,
                int8_enabled: nn_caps.int8_enabled,
                coop_k_tile: nn_caps.coop_k_tile,
                coop_subgroup: nn_caps.coop_subgroup,
                coop_fp16: nn_caps.coop_fp16,
                storage16_enabled: nn_caps.storage16_enabled,
                pipeline_creation_cache_control: nn_caps.pipeline_creation_cache_control,
                limits,
            });
        }
        Err(Error::Unsupported(
            "no Vulkan 1.3 compute device with timeline_semaphore + synchronization2".into(),
        ))
    }

    fn create_headless(entry: ash::Entry, instance: ash::Instance) -> Result<Self> {
        let validation = validation_layer::Validation::new(&entry, &instance)?;
        let devices = unsafe { instance.enumerate_physical_devices() }.map_err(vk_error)?;
        for pdev in devices {
            let Some(requirements) = probe(&entry, &instance, pdev) else {
                continue;
            };
            let families = unsafe { instance.get_physical_device_queue_family_properties(pdev) };
            let Some(compute_family) = families
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
            else {
                continue;
            };
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut supported = vk::PhysicalDeviceFeatures2::default()
                .push(&mut f12)
                .push(&mut f13);
            unsafe { instance.get_physical_device_features2(pdev, &mut supported) };
            if f12.timeline_semaphore == 0 || f13.synchronization2 == 0 {
                continue;
            }
            let priority_three = [1.0, 0.0, 0.0];
            let (compute_q_idx, analysis_q_idx, main_count) =
                queue_indices(families[compute_family].queue_count);
            let compute_prios = &priority_three[..main_count];
            let priority = [1.0];
            let mut queues = vec![
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(requirements.decode_family)
                    .queue_priorities(if compute_family as u32 == requirements.decode_family {
                        compute_prios
                    } else {
                        &priority[..]
                    }),
            ];
            if compute_family as u32 != requirements.decode_family {
                queues.push(
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(compute_family as u32)
                        .queue_priorities(compute_prios),
                );
            }
            if let Some(f) = requirements.optical_flow
                && queues.iter().all(|q| q.queue_family_index != f)
            {
                queues.push(
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(f)
                        .queue_priorities(&priority),
                );
            }
            let nn_caps = probe_nn_caps(&entry, &instance, pdev);
            let use_coop = nn_caps.coop_k_tile > 0;
            let mut extensions: Vec<_> =
                requirements.extensions.iter().map(|e| e.as_ptr()).collect();
            if use_coop {
                extensions.push(ash::khr::cooperative_matrix::NAME.as_ptr());
            }
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .shader_storage_image_extended_formats(nn_caps.storage16_enabled);
            let mut flow = vk::PhysicalDeviceOpticalFlowFeaturesNV::default().optical_flow(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
                .timeline_semaphore(true)
                .shader_int8(nn_caps.int8_enabled)
                .shader_float16(nn_caps.coop_fp16)
                .vulkan_memory_model(use_coop)
                .vulkan_memory_model_device_scope(use_coop);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .synchronization2(true)
                .pipeline_creation_cache_control(nn_caps.pipeline_creation_cache_control)
                .shader_integer_dot_product(nn_caps.int8_enabled)
                .subgroup_size_control(nn_caps.coop_subgroup);
            let mut f_coop =
                vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default().cooperative_matrix(true);
            let mut vp9 =
                vk::PhysicalDeviceVideoDecodeVP9FeaturesKHR::default().video_decode_vp9(true);
            let mut unified = vk::PhysicalDeviceUnifiedImageLayoutsFeaturesKHR::default()
                .unified_image_layouts(true)
                .unified_image_layouts_video(true);
            let mut info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&extensions)
                .enabled_features(&enabled_features)
                .push(&mut f12)
                .push(&mut f13);
            if use_coop {
                info = info.push(&mut f_coop);
            }
            if requirements
                .extensions
                .contains(&khr::video_decode_vp9::NAME)
            {
                info = info.push(&mut vp9);
            }
            if requirements.unified_layouts {
                info = info.push(&mut unified);
            }
            if requirements.optical_flow.is_some() {
                info = info.push(&mut flow);
            }
            let device = match unsafe { instance.create_device(pdev, &info, None) } {
                Ok(d) => d,
                Err(_) => continue,
            };
            let decode = (requirements.decode_family, unsafe {
                device.get_device_queue(requirements.decode_family, 0)
            });
            let compute_queue =
                unsafe { device.get_device_queue(compute_family as u32, compute_q_idx) };
            let analysis_queue =
                unsafe { device.get_device_queue(compute_family as u32, analysis_q_idx) };
            let optical_flow = requirements
                .optical_flow
                .map(|f| (f, unsafe { device.get_device_queue(f, 0) }));
            let mut tracked = vec![decode.1, compute_queue, analysis_queue];
            if let Some((_, q)) = optical_flow {
                tracked.push(q);
            }
            let queue_locks = build_queue_locks(&device, compute_family as u32, &tracked);
            let limits = unsafe { instance.get_physical_device_properties(pdev) }.limits;
            let ctx = Self {
                entry,
                instance,
                pdev,
                device,
                decode,
                compute_family: compute_family as u32,
                compute_queue,
                analysis_queue,
                optical_flow,
                requirements,
                queue_locks,
                fallback_lock: std::sync::Mutex::new(()),
                pipeline_cache: None,
                pipeline_cache_seeded: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                    false,
                )),
                validation,
                int8_enabled: nn_caps.int8_enabled,
                coop_k_tile: nn_caps.coop_k_tile,
                coop_subgroup: nn_caps.coop_subgroup,
                coop_fp16: nn_caps.coop_fp16,
                storage16_enabled: nn_caps.storage16_enabled,
                pipeline_creation_cache_control: nn_caps.pipeline_creation_cache_control,
                limits,
            };
            return Ok(ctx);
        }
        Err(Error::Unsupported(
            "no Vulkan Video device with a supported planar output".into(),
        ))
    }
}

impl Drop for DeviceContext {
    fn drop(&mut self) {
        let locks = self.lock_all_queues();
        unsafe {
            if self.device.device_wait_idle().is_err() {
                return;
            }
            self.device.destroy_device(None);
            drop(locks);
            drop(self.validation.take());
            self.instance.destroy_instance(None);
        }
    }
}

unsafe impl rpv_image_vk::production::DeviceOwner for DeviceContext {
    fn device(&self) -> &ash::Device {
        &self.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.instance
                .get_physical_device_memory_properties(self.pdev)
        }
    }
    fn format(&self, format: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.instance
                .get_physical_device_format_properties(self.pdev, format)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe { self.instance.get_physical_device_properties(self.pdev) }.limits
    }
    fn storage16_enabled(&self) -> bool {
        self.storage16_enabled
    }
    fn pipeline_creation_cache_control(&self) -> bool {
        self.pipeline_creation_cache_control
    }
    fn int8_dot_enabled(&self) -> bool {
        self.int8_enabled
    }
    fn coop_matrix_int8_16x16x32(&self) -> bool {
        self.coop_k_tile == 32
    }
    fn coop_matrix_k_tile(&self) -> u32 {
        self.coop_k_tile
    }
    fn coop_matrix_needs_subgroup_size_control(&self) -> bool {
        self.coop_subgroup
    }
    fn coop_matrix_fp16(&self) -> bool {
        self.coop_fp16
    }
    fn check(&self) -> rpv_image_vk::Result<()> {
        Ok(())
    }
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        Some(self.queue_lock(self.analysis_queue))
    }
    fn pipeline_cache(&self) -> Option<&std::sync::RwLock<vk::PipelineCache>> {
        self.pipeline_cache.as_deref()
    }
    fn pipeline_cache_seeded(&self) -> bool {
        self.pipeline_cache_seeded
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    fn mark_pipeline_cache_seeded(&self) {
        self.pipeline_cache_seeded
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        Some((self.analysis_queue, self.compute_family))
    }
}

fn vk_error(error: vk::Result) -> Error {
    match error {
        vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => {
            Error::Unsupported(format!("Vulkan allocation: {error:?}"))
        }
        _ => Error::Invalid(format!("Vulkan: {error:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allocation_exhaustion_allows_opening_the_software_bridge() {
        for error in [
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY,
        ] {
            assert!(matches!(vk_error(error), Error::Unsupported(_)));
        }
        assert!(matches!(
            vk_error(vk::Result::ERROR_DEVICE_LOST),
            Error::Invalid(_)
        ));
    }
    #[test]
    fn output_requires_both_capability_and_matching_format() {
        let coincide = vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_COINCIDE;
        let distinct = vk::VideoDecodeCapabilityFlagsKHR::DPB_AND_OUTPUT_DISTINCT;
        // Auto mode prefers Coincide when unified_layouts is enabled.
        assert_eq!(
            choose_output_with(coincide | distinct, true, true, true, None),
            Some(OutputMode::Coincide)
        );
        assert_eq!(
            choose_output_with(coincide | distinct, true, false, true, None),
            Some(OutputMode::Coincide)
        );
        assert_eq!(
            choose_output_with(coincide, true, true, true, None),
            Some(OutputMode::Coincide)
        );
        // Without unified_layouts, auto falls back to Distinct when supported.
        assert_eq!(
            choose_output_with(coincide | distinct, true, true, false, None),
            Some(OutputMode::Distinct)
        );
        assert_eq!(choose_output_with(coincide, true, false, false, None), None);
        // Distinct-only hardware works even with unified_layouts enabled.
        assert_eq!(
            choose_output_with(distinct, false, true, true, None),
            Some(OutputMode::Distinct)
        );
        assert_eq!(choose_output_with(coincide, false, true, true, None), None);
        assert_eq!(choose_output_with(distinct, true, false, true, None), None);
        // Forced overrides strictly enforce the requested mode.
        assert_eq!(
            choose_output_with(
                coincide | distinct,
                true,
                true,
                true,
                Some(OutputMode::Distinct)
            ),
            Some(OutputMode::Distinct)
        );
        assert_eq!(
            choose_output_with(
                coincide | distinct,
                true,
                true,
                false,
                Some(OutputMode::Coincide)
            ),
            None
        );
    }

    #[test]
    fn parse_output_mode_override_handles_all_cases() {
        assert_eq!(parse_output_mode_override(None).unwrap(), None);
        assert_eq!(parse_output_mode_override(Some("")).unwrap(), None);
        assert_eq!(parse_output_mode_override(Some("auto")).unwrap(), None);
        assert_eq!(
            parse_output_mode_override(Some("coincide")).unwrap(),
            Some(OutputMode::Coincide)
        );
        assert_eq!(
            parse_output_mode_override(Some("distinct")).unwrap(),
            Some(OutputMode::Distinct)
        );
        assert!(matches!(
            parse_output_mode_override(Some("bogus")),
            Err(Error::Unsupported(_))
        ));
    }
}

mod decoder;
pub use decoder::VkDecoder;

mod validate;

mod resource;

mod frame;
pub use frame::{GpuFrame, Lease};

mod session;

mod validation_layer;

mod missing;

mod recovery;

mod av1_session;
mod av1_validate;
mod hevc_decoder;
mod hevc_session;
mod hevc_validate;
mod video_session;

mod av1_decoder;
pub mod camera_est;
mod grain;
pub mod pan_detect;

mod vp9_validate;

mod vp9_session;

mod vp9_decoder;

#[cfg(test)]
mod av1_fuzz;

#[cfg(test)]
mod recovery_policy_tests;

mod compression;
