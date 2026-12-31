#[path = "camera_rife.rs"]
mod camera_rife;
#[path = "gpu_deinterlace.rs"]
mod deinterlace;
pub use deinterlace::DeintRequest;
#[path = "gpu_neural_jobs.rs"]
mod neural_jobs;
#[path = "gpu_osd.rs"]
mod osd;
#[path = "gpu_output.rs"]
mod output;
#[path = "gpu_profile.rs"]
mod profile;
#[path = "gpu_quality.rs"]
mod quality;
pub use neural_jobs::SynthDraw;
pub use quality::frame_to_yuv420_bytes;

/// Live before/after comparison mode on the image-quality path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AbMode {
    #[default]
    Off,
    HoldOriginal,
    Curtain(f32),
}

impl AbMode {
    /// Split column in canvas pixels: pixels with `x < split_px` show the un-restored baseline.
    pub fn split_px(self, canvas_width: u32) -> u32 {
        match self {
            Self::Off => 0,
            Self::HoldOriginal => canvas_width,
            Self::Curtain(frac) => if !frac.is_finite() {
                canvas_width / 2
            } else {
                (frac.clamp(0.0, 1.0) * canvas_width as f32).round() as u32
            }
            .min(canvas_width),
        }
    }
}
#[path = "gpu_resources.rs"]
mod resources;
#[path = "gpu_subtitle.rs"]
mod subtitle;
#[path = "gpu_video.rs"]
mod video;
// Vulkan device, swapchain and presentation with measured timing.

use ash::vk::TaggedStructure;
use ash::{ext, khr, vk};
use rpv::timing::Row;
use std::ffi::CStr;
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

const FRAMES_IN_FLIGHT: usize = 2;

/// `RPV_PRESENT_PROFILE=<csv>`: per present, its aimed time (bias applied), the bias, and when
/// it was handed to the queue (`seq,aim_ns,bias_ns,submit_ns,queued_ns`).
fn present_profile(seq: u64, aim: Option<u64>, bias_ns: i64, submit_ns: u64) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("RPV_PRESENT_PROFILE")?;
        let mut f = std::fs::File::create(path).ok()?;
        let _ = writeln!(f, "seq,aim_ns,bias_ns,submit_ns,queued_ns");
        Some(std::sync::Mutex::new(f))
    });
    if let Some(f) = file
        && let Ok(mut f) = f.lock()
    {
        let queued = rpv_core::clock::monotonic_ns();
        let _ = writeln!(
            f,
            "{seq},{},{bias_ns},{submit_ns},{queued}",
            aim.unwrap_or(0)
        );
    }
}
const TIMING_QUEUE: u32 = 64;
const TIMING_BATCH: usize = 16;
const MAX_STAGES: usize = 4;
const ACQUIRE_TIMEOUT_NS: u64 = 50_000_000;

/// How the actual time each image reached the screen is obtained.
enum Clock {
    /// VK_EXT_present_timing: the driver reports when the first pixel became visible.
    PresentTiming {
        fp: ext::present_timing::Device,
        stage: vk::PresentStageFlagsEXT,
        domain_id: u64,
        /// The reported times convert to `CLOCK_MONOTONIC`, the clock targets are computed in:
        /// the domain is it, or a present-stage clock calibrated against it.
        monotonic: bool,
        /// The type of the domain `domain_id` names.
        domain: vk::TimeDomainKHR,
        /// Calibrates the present-stage clock when the driver offers no monotonic domain.
        calibrated: Option<khr::calibrated_timestamps::Device>,
        /// Present-stage clock minus `CLOCK_MONOTONIC`.
        offset_ns: i64,
        /// Presents since the last calibration.
        since_calibration: u32,
        props_counter: u64,
        domains_counter: u64,
    },
    /// VK_KHR_present_wait2: wait for the previous present and stamp the CPU clock.
    Wait2(khr::present_wait2::Device),
    /// Nothing better: stamp the CPU clock right after queueing the present.
    Cpu,
}

#[path = "gpu_swapchain.rs"]
mod swapchain;
use swapchain::Swapchain;
#[path = "gpu_hdr.rs"]
mod hdr;

pub struct Gpu {
    quality: Option<quality::Quality>,
    pending_2x: Option<quality::Quality>,
    quality_requested: bool,
    quality_enabled: bool,
    quality_rotated: bool,
    deinterlacer: Option<deinterlace::Deinterlacer>,
    last_comb_result: Option<rpv::deinterlace::CombScore>,
    /// True while cold-cache `Quality` shaders compile in the background and `VideoGpu` presents frames.
    quality_progressive_active: bool,
    /// Forces synchronous `Quality` shader compilation on cold open (e.g. `--dump-frame`).
    quality_sync_open: bool,
    quality_float_ok: bool,
    /// Why the image graph does not draw (the compatibility renderer), for the stats overlay.
    quality_off: Option<rpv::stats::QualityOff>,
    quality_options: rpv::image_quality::Options,
    quality_fma: bool,
    /// The device took `shaderInt8` and `shaderIntegerDotProduct` (the neural stage's int8 path).
    quality_int8: bool,
    /// The device took `VK_KHR_cooperative_matrix` (INT8 16x16x32 or 16x16x16 Tensor Core/WMMA compute).
    quality_coop: bool,
    quality_coop_k_tile: u32,
    quality_coop_subgroup: bool,
    quality_coop_fp16: bool,
    quality_float16: bool,
    quality_storage16: bool,
    has_memory_budget: bool,
    quality_neural: neural_jobs::NeuralState,
    quality_grain_model: Option<rpv_image::restore::grain::Model>,
    quality_grain_floor: [f64; 8],
    /// The file is an upscaled master (background scan); set per file like the grain model.
    quality_upscaled_master: bool,
    /// The file's anime-or-film verdict from the background scan (unknown until it answers).
    quality_content: rpv::neural::Content,
    /// The open file sits under an anime folder (the "rife2x" scope reads it).
    quality_anime_shelf: bool,
    /// Source and canvas sizes where the edge stage did not fit and was dropped.
    quality_edge_blocked: Option<([u32; 2], [u32; 2])>,
    quality_grain_ramp: rpv_image::restore::grain::Ramp,
    quality_grain_level: rpv_image::restore::level::State,
    hdr_state: rpv::hdr_output::HdrOutput,
    hdr_metadata: Option<ext::hdr_metadata::Device>,
    surface_state: rpv::hdr_output::SurfaceState,
    hdr_support: rpv::hdr_output::SurfaceSupport,
    hdr_support_cache: rpv::hdr_output::SupportCache,
    quality_overlay_epoch: u64,
    quality_had_osd_linear: bool,
    /// The shades of the interface go on the linear canvas, under the subtitles.
    shades_below: bool,
    /// The picture last encoded has those shades in it.
    encoded_shades: bool,
    /// A screenshot waits for a clean canvas of the picture on screen (`await_clean`).
    clean_wanted: bool,
    profile: Option<profile::Profile>,
    video: Option<video::VideoGpu>,
    decode_context: Option<std::sync::Arc<rpv_vkvideo::DeviceContext>>,
    pipeline_cache: std::sync::Arc<std::sync::RwLock<vk::PipelineCache>>,
    pipeline_cache_key: rpv::pipeline_cache::CacheKey,
    pipeline_cache_path: Option<std::path::PathBuf>,
    pub uploaded_bytes: u64,
    osd: Option<osd::OsdGpu>,
    osd_degraded_frames: u64,
    subtitles: Option<subtitle::Subtitles>,
    subtitle_frame: rpv::rich_subtitle::Frame,
    subtitle_hdr_nits: f32,
    subtitle_dirty: bool,
    subtitle_degraded_frames: u64,
    subtitle_dropped_images: u64,
    pub overlay_dirty: bool,
    /// For the next `draw_video` only: the picture is held (paused, past the preroll) and nothing
    /// the caller renders elsewhere is pending, so an unchanged picture is not presented again.
    pub hold_still: bool,
    /// While the camera lock is on: the picture moved by this many source pixels, inside the
    /// scaler (subtitles and the OSD stay put).
    pub lock_shift: Option<[f32; 2]>,
    /// True while `Mode::Steady` oversample is eligible (keeps `direct_encode` off so `slot_a`
    /// stays cached for blending with the next frame).
    pub steady_mode_active: bool,
    /// Optional upcoming frame `(raw_id, shift)` so `Mode::Steady` prefetches it cleanly into a
    /// saved canvas without disabling `store_ahead` or `try_submit_restore_finalize`.
    pub steady_next: Option<(u64, [f32; 2])>,
    /// Optional linear-light oversample blend `(b_raw_id, params)` for the current `Mode::Steady` draw.
    pub steady_mix: Option<(u64, rpv_image_vk::production::SteadyMix)>,
    /// Set by the most recent draw when an oversample blend actually ran on screen.
    pub steady_mix_used: bool,
    ab_mode: AbMode,
    osd_layers: osd::OsdLayers,
    aspect_override: rpv::display_shape::AspectOverride,
    /// The last `draw_video` presented nothing: the screen already shows its picture.
    pub still: bool,
    /// The swapchain's images may not show the current picture (a new swapchain, an expose).
    must_present: bool,
    black_drawn: bool,
    black_had_overlay: bool,
    /// The overlay words changed since the last upload (see [`Gpu::overlay_changed`]).
    osd_changed: bool,
    /// Overlay uploads, for `--log-timing`.
    pub osd_uploads: osd::Uploads,
    pub video_pts: Option<i64>,
    last_actual_ns: u64,
    last_actual_seq: u64,
    observed_refresh: rpv::selection::RefreshEstimate,
    /// Refreshes that repeated an image while playing, for the information panel.
    pub missed: rpv::timing::MissedRefreshes,
    metadata: std::collections::BTreeMap<u64, (i64, u64, i64, bool)>,
    _entry: ash::Entry,
    instance: ash::Instance,
    surface_fn: khr::surface::Instance,
    caps2_fn: khr::get_surface_capabilities2::Instance,
    surface: vk::SurfaceKHR,
    extended_color_spaces: bool,
    log_image_caps: bool,
    pdev: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    queue_family: u32,
    swapchain_fn: khr::swapchain::Device,
    sc: Swapchain,
    /// Latest window size requested by the windowing system (used when Wayland reports u32::MAX).
    target_extent: vk::Extent2D,
    /// Set when `acquire_next_image` reports `SUBOPTIMAL_KHR`; triggers recreation after present.
    swapchain_suboptimal: bool,
    /// Reusable CPU planar staging scratch to avoid per-frame multi-MB allocations.
    cpu_upload_scratch: Vec<u8>,
    pool: vk::CommandPool,
    cmds: Vec<vk::CommandBuffer>,
    acquired: Vec<vk::Semaphore>,
    fences: Vec<vk::Fence>,
    /// Tracks whether each slot fence is signaled or owned by an accepted submit; prevents hanging
    /// on an unsignaled fence if a submission fails after `reset_fences`.
    fence_waitable: [std::cell::Cell<bool>; FRAMES_IN_FLIGHT],
    frame: usize,
    pub present_id: u64,
    /// Latest present accepted by the active swapchain.
    pub accepted_present_id: u64,
    clock: Clock,
    has_id2: bool,
    has_wait2: bool,
    has_timing: bool,
    /// The device took `presentAtAbsoluteTime`.
    has_absolute: bool,
    /// The swapchain takes absolute target times.
    absolute: bool,
    refresh_ns: u64,
    /// `refreshInterval` of the swapchain: `u64::MAX` under VRR, 0 when unknown.
    refresh_interval_ns: u64,
    /// The target time of the next present, when pacing exactly.
    aim: Option<u64>,
    /// Target times asked, by present id, until reported.
    aims: std::collections::BTreeMap<u64, (u64, u64)>,
    /// How late after its target an aimed present shows (filtered); the next targets are asked
    /// that much earlier.
    aim_bias_ns: i64,
    pub mode: &'static str,
    safe_mode: u8,
    #[cfg(all(unix, not(target_vendor = "apple")))]
    wayland_present: Option<rpv::wayland_present::WaylandPresent>,
    #[cfg(windows)]
    win32_output_timing: rpv::hdr_win32::OutputTiming,
    driver_id: rpv::crash_win32::DriverId,
    safe_from_env: bool,
}

impl Gpu {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        window: &Window,
        log_image_caps: bool,
        quality_enabled: bool,
        deband: bool,
        clean: bool,
        dering: bool,
        denoise: bool,
        grain_guard: bool,
        edge_upscale: bool,
        neural: rpv::neural::NeuralKey,
        grain: bool,
        chroma_guided: bool,
        measure_peak: bool,
        crash_escalation: Option<u8>,
        gpu_override: Option<&str>,
    ) -> Res<Gpu> {
        let entry = unsafe { ash::Entry::load()? };
        let display = window.display_handle()?.as_raw();
        let extended_color_spaces = unsafe { entry.enumerate_instance_extension_properties(None)? }
            .iter()
            .any(|extension| {
                extension.extension_name_as_c_str().ok() == Some(ext::swapchain_colorspace::NAME)
            });
        let mut inst_exts = vec![
            khr::surface::NAME.as_ptr(),
            khr::get_surface_capabilities2::NAME.as_ptr(),
        ];
        if extended_color_spaces {
            inst_exts.push(ext::swapchain_colorspace::NAME.as_ptr());
        }
        if std::env::var_os("RPV_VKVIDEO_VALIDATION").is_some() {
            inst_exts.push(ext::debug_utils::NAME.as_ptr());
        }
        inst_exts.push(match display {
            // Wayland/X11 code is only built where it can be the native display; Windows uses
            // the Win32 surface below, so the Unix loaders disappear from that binary.
            #[cfg(unix)]
            RawDisplayHandle::Wayland(_) => khr::wayland_surface::NAME.as_ptr(),
            #[cfg(unix)]
            RawDisplayHandle::Xlib(_) => khr::xlib_surface::NAME.as_ptr(),
            #[cfg(unix)]
            RawDisplayHandle::Xcb(_) => khr::xcb_surface::NAME.as_ptr(),
            RawDisplayHandle::Windows(_) => khr::win32_surface::NAME.as_ptr(),
            other => return Err(format!("unsupported windowing system: {other:?}").into()),
        });
        let app = vk::ApplicationInfo::default()
            .application_name(c"rpv")
            .api_version(vk::API_VERSION_1_3);
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_extension_names(&inst_exts),
                None,
            )?
        };
        let surface_fn = khr::surface::Instance::load(&entry, &instance);
        let caps2_fn = khr::get_surface_capabilities2::Instance::load(&entry, &instance);
        let surface = unsafe {
            create_surface(&entry, &instance, display, window.window_handle()?.as_raw())?
        };

        let env_gpu = std::env::var("RPV_GPU").ok();
        let gpu_pref = gpu_override
            .or(env_gpu.as_deref())
            .filter(|s| !s.trim().is_empty());
        let (pdev, family) = pick_device(&instance, &surface_fn, surface, gpu_pref)?;
        let available: Vec<String> =
            unsafe { instance.enumerate_device_extension_properties(pdev)? }
                .iter()
                .map(|e| {
                    e.extension_name_as_c_str()
                        .unwrap_or(c"")
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
        let has = |name: &CStr| available.iter().any(|a| a.as_bytes() == name.to_bytes());

        let has_hdr_metadata = has(ext::hdr_metadata::NAME);
        let mut q_id2 = vk::PhysicalDevicePresentId2FeaturesKHR::default();
        let mut q_wait2 = vk::PhysicalDevicePresentWait2FeaturesKHR::default();
        let mut q_timing = vk::PhysicalDevicePresentTimingFeaturesEXT::default();
        let mut q12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut q13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut q_fma = vk::PhysicalDeviceShaderFmaFeaturesKHR::default();
        let mut feats = vk::PhysicalDeviceFeatures2::default()
            .push(&mut q13)
            .push(&mut q12);
        if has(khr::shader_fma::NAME) {
            feats = feats.push(&mut q_fma);
        }
        if has(khr::present_id2::NAME) {
            feats = feats.push(&mut q_id2);
        }
        if has(khr::present_wait2::NAME) {
            feats = feats.push(&mut q_wait2);
        }
        if has(ext::present_timing::NAME) {
            feats = feats.push(&mut q_timing);
        }
        unsafe { instance.get_physical_device_features2(pdev, &mut feats) };
        let has_storage16 = feats.features.shader_storage_image_extended_formats != 0;
        let has_cache_control = q13.pipeline_creation_cache_control != 0;
        if q13.dynamic_rendering == 0 || q13.synchronization2 == 0 {
            return Err(
                "selected GPU does not support Vulkan 1.3 dynamic rendering and synchronization2"
                    .into(),
            );
        }

        let mut controls = vk::PhysicalDeviceFloatControlsProperties::default();
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default()
            .push(&mut controls)
            .push(&mut driver);
        unsafe {
            instance.get_physical_device_properties2(pdev, &mut properties);
        }
        let device_props = properties.properties;
        let driver_id = rpv::crash_win32::DriverId {
            vendor_id: device_props.vendor_id,
            device_id: device_props.device_id,
            driver_version: device_props.driver_version,
        };
        let env_safe = rpv::crash_win32::parse_safe_mode_env();
        let saved_safe = rpv::crash_win32::read_saved_safe_mode();
        let (safe_mode, safe_reason) = rpv::crash_win32::resolve_safe_level(
            env_safe,
            crash_escalation,
            saved_safe.as_ref(),
            driver_id,
        );
        let safe_from_env = env_safe.is_some();
        if safe_mode > 0 {
            if !rpv::crash_win32::is_running() {
                let app_version = rpv::crash_win32::app_version();
                rpv::crash_win32::write_startup_sentinel(&app_version, safe_mode);
            }
            eprintln!(
                "rpv: safe-vulkan active: level={safe_mode} reason={safe_reason:?} (set RPV_SAFE_MODE=0 to force normal)"
            );
        }

        let decodes = rpv_vkvideo::probe(&entry, &instance, pdev)
            // Test hook: a card without Vulkan Video (an old integrated Intel's case), or safe mode.
            .filter(|_| safe_mode == 0 && std::env::var_os("RPV_TEST_NO_VULKAN_VIDEO").is_none());
        let video_decode = decodes.is_some();
        // Without Vulkan Video the context still carries the image graph and the motion engine.
        let mut video_requirements = decodes
            .or_else(|| Some(rpv_vkvideo::Requirements::compute_only(family)))
            .filter(|_| q12.timeline_semaphore != 0);
        // Test hook: a card without the optical-flow accelerator (an RTX 2070 tester's case).
        if std::env::var_os("RPV_TEST_NO_OPTICAL_FLOW").is_some()
            && let Some(r) = video_requirements.as_mut()
        {
            r.optical_flow = None;
            r.extensions.retain(|e| *e != ash::nv::optical_flow::NAME);
        }
        let no_present_timing = std::env::var_os("RPV_NO_PRESENT_TIMING").is_some();
        let allow_present_timing = present_timing_allowed(no_present_timing);
        let has_id2 = safe_mode == 0 && q_id2.present_id2 != 0;
        let has_wait2 = has_id2 && q_wait2.present_wait2 != 0;
        let has_timing = safe_mode == 0
            && allow_present_timing
            && has_id2
            && q_timing.present_timing != 0
            && has(khr::calibrated_timestamps::NAME);
        let has_absolute = has_timing && q_timing.present_at_absolute_time != 0;
        if no_present_timing {
            eprintln!("rpv: VK_EXT_present_timing disabled via RPV_NO_PRESENT_TIMING");
        }

        // The card in a tester's log: which one, which driver, and whether interpolation can run.
        eprintln!(
            "rpv: gpu: {} driver={} {} (0x{:x}) video_decode={} optical_flow={}",
            device_props
                .device_name_as_c_str()
                .unwrap_or(c"?")
                .to_string_lossy(),
            driver
                .driver_name_as_c_str()
                .unwrap_or(c"?")
                .to_string_lossy(),
            driver
                .driver_info_as_c_str()
                .unwrap_or(c"?")
                .to_string_lossy(),
            device_props.driver_version,
            if video_decode { "yes" } else { "no" },
            if video_requirements
                .as_ref()
                .is_some_and(|r| r.optical_flow.is_some())
            {
                "yes"
            } else {
                "no"
            },
        );
        let api_version = device_props.api_version;
        // Enable optional quality/neural device features whenever the hardware supports them so
        // switching between Original and Restored/Redrawn never recreates the Vulkan device.
        let no_fma = std::env::var_os("RPV_NO_FMA").is_some();
        if no_fma {
            eprintln!("rpv: VK_KHR_shader_fma disabled via RPV_NO_FMA");
        }
        let allow_fma = if cfg!(windows) {
            std::env::var_os("RPV_ALLOW_FMA").is_some() && !no_fma
        } else {
            !no_fma
        };
        let quality_fma = safe_mode == 0
            && allow_fma
            && has(khr::shader_fma::NAME)
            && q_fma.shader_fma_float32 != 0
            && controls.shader_rounding_mode_rte_float32 != 0;
        // Test hook `RPV_TEST_NO_INT8`: a card without int8 dot products (the network's generic loop).
        let quality_int8 = std::env::var_os("RPV_TEST_NO_INT8").is_none()
            && api_version >= vk::API_VERSION_1_3
            && q12.shader_int8 != 0
            && q13.shader_integer_dot_product != 0;
        let quality_coop_support = if safe_mode == 0 {
            unsafe { rpv_nn::probe_coop_matrix_int8(&entry, &instance, pdev) }
        } else {
            rpv_nn::CoopMatrixSupport::default()
        };
        let quality_coop_k_tile = if quality_int8 {
            quality_coop_support.k_tile
        } else {
            0
        };
        let quality_coop = quality_coop_k_tile > 0;
        let quality_coop_fp16 = quality_coop_support.fp16;
        let any_coop = quality_coop || quality_coop_fp16;
        let quality_coop_subgroup = any_coop && quality_coop_support.need_subgroup_size_control;
        let quality_storage16 = has_storage16;
        let has_memory_budget = has(ext::memory_budget::NAME);
        let mut dev_exts = vec![khr::swapchain::NAME.as_ptr()];
        if quality_fma {
            dev_exts.push(khr::shader_fma::NAME.as_ptr());
        }
        if any_coop {
            dev_exts.push(khr::cooperative_matrix::NAME.as_ptr());
        }
        if has_memory_budget {
            dev_exts.push(ext::memory_budget::NAME.as_ptr());
        }
        if has_id2 {
            dev_exts.push(khr::present_id2::NAME.as_ptr());
        }
        if has_wait2 {
            dev_exts.push(khr::present_wait2::NAME.as_ptr());
        }
        if has_timing {
            dev_exts.extend([
                ext::present_timing::NAME.as_ptr(),
                khr::calibrated_timestamps::NAME.as_ptr(),
            ]);
        }
        if let Some(r) = &video_requirements {
            dev_exts.extend(r.extensions.iter().map(|e| e.as_ptr()));
        }
        if has_hdr_metadata {
            dev_exts.push(ext::hdr_metadata::NAME.as_ptr());
        }
        let queue_count = unsafe { instance.get_physical_device_queue_family_properties(pdev) }
            [family as usize]
            .queue_count;
        let compute_queue_index = u32::from(queue_count >= 2);
        let analysis_queue_index = if queue_count >= 3 {
            2
        } else {
            compute_queue_index
        };
        let main_prio = [1.0, 0.0, 0.0];
        let main_count = if queue_count >= 3 {
            3
        } else if compute_queue_index == 1 {
            2
        } else {
            1
        };
        let prio = [1.0];
        let mut qinfo = vec![
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&main_prio[..main_count]),
        ];
        if let Some(r) = &video_requirements
            && r.decode_family != family
        {
            qinfo.push(
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(r.decode_family)
                    .queue_priorities(&prio),
            );
        }
        if let Some(f) = video_requirements.as_ref().and_then(|r| r.optical_flow)
            && qinfo.iter().all(|q| q.queue_family_index != f)
        {
            qinfo.push(
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(f)
                    .queue_priorities(&prio),
            );
        }
        let mut f_flow = vk::PhysicalDeviceOpticalFlowFeaturesNV::default().optical_flow(true);
        let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
            .timeline_semaphore(video_requirements.is_some())
            .shader_int8(quality_int8)
            .shader_float16(quality_coop_fp16)
            .vulkan_memory_model(any_coop)
            .vulkan_memory_model_device_scope(any_coop);
        let mut vp9 = vk::PhysicalDeviceVideoDecodeVP9FeaturesKHR::default().video_decode_vp9(true);
        let mut unified = vk::PhysicalDeviceUnifiedImageLayoutsFeaturesKHR::default()
            .unified_image_layouts(true)
            .unified_image_layouts_video(true);
        let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true)
            .pipeline_creation_cache_control(has_cache_control)
            .shader_integer_dot_product(quality_int8)
            .subgroup_size_control(quality_coop_subgroup);
        let mut f_coop =
            vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default().cooperative_matrix(true);
        let mut f_id2 = vk::PhysicalDevicePresentId2FeaturesKHR::default().present_id2(true);
        let mut f_wait2 = vk::PhysicalDevicePresentWait2FeaturesKHR::default().present_wait2(true);
        let mut f_timing = vk::PhysicalDevicePresentTimingFeaturesEXT::default()
            .present_timing(true)
            .present_at_absolute_time(has_absolute);
        let mut f_fma = vk::PhysicalDeviceShaderFmaFeaturesKHR::default().shader_fma_float32(true);
        let enabled_features = vk::PhysicalDeviceFeatures::default()
            .shader_storage_image_extended_formats(quality_storage16);
        let mut dinfo = vk::DeviceCreateInfo::default()
            .queue_create_infos(&qinfo)
            .enabled_extension_names(&dev_exts)
            .enabled_features(&enabled_features)
            .push(&mut f13)
            .push(&mut f12);
        if quality_fma {
            dinfo = dinfo.push(&mut f_fma);
        }
        if any_coop {
            dinfo = dinfo.push(&mut f_coop);
        }
        if has_id2 {
            dinfo = dinfo.push(&mut f_id2);
        }
        if has_wait2 {
            dinfo = dinfo.push(&mut f_wait2);
        }
        if has_timing {
            dinfo = dinfo.push(&mut f_timing);
        }
        if let Some(r) = &video_requirements {
            if r.extensions.contains(&khr::video_decode_vp9::NAME) {
                dinfo = dinfo.push(&mut vp9);
            }
            if r.unified_layouts {
                dinfo = dinfo.push(&mut unified);
            }
            if r.optical_flow.is_some() {
                dinfo = dinfo.push(&mut f_flow);
            }
        }
        let device = unsafe { instance.create_device(pdev, &dinfo, None)? };
        let pipeline_cache_path = if safe_mode >= 1 {
            None
        } else {
            rpv::pipeline_cache::cache_path()
        };
        if rpv::pipeline_cache::disabled_by_env() {
            eprintln!("rpv: VkPipelineCache disabled via RPV_NO_PIPELINE_CACHE");
        }
        let (raw_cache, pipeline_cache_key, cache_seeded) =
            rpv::pipeline_cache::create_with_disabled(
                &device,
                &device_props,
                pipeline_cache_path.as_deref(),
                safe_mode >= 1,
            );
        eprintln!(
            "rpv: vk features: fma={} present_timing={} wait2={} coop={} unified={} cache={} safe={}",
            u8::from(quality_fma),
            u8::from(has_timing),
            u8::from(has_wait2),
            u8::from(quality_coop),
            u8::from(
                video_requirements
                    .as_ref()
                    .is_some_and(|r| r.unified_layouts)
            ),
            u8::from(raw_cache != vk::PipelineCache::null()),
            safe_mode,
        );
        let pipeline_cache = std::sync::Arc::new(std::sync::RwLock::new(raw_cache));
        let pipeline_cache_seeded =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(cache_seeded));
        let decode_context = match video_requirements
            .map(|r| unsafe {
                rpv_vkvideo::DeviceContext::adopt(
                    entry.clone(),
                    instance.clone(),
                    pdev,
                    device.clone(),
                    family,
                    compute_queue_index,
                    analysis_queue_index,
                    r,
                )
                .map(|c| {
                    std::sync::Arc::new(
                        c.with_pipeline_cache(pipeline_cache.clone(), pipeline_cache_seeded),
                    )
                })
            })
            .transpose()
        {
            Ok(ctx) => ctx,
            Err(e) => {
                rpv::pipeline_cache::destroy(&device, &pipeline_cache);
                return Err(e.into());
            }
        };
        let queue = unsafe { device.get_device_queue(family, 0) };
        let swapchain_fn = khr::swapchain::Device::load(&instance, &device);

        let pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?
        };
        let cmds = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(FRAMES_IN_FLIGHT as u32),
            )?
        };
        let mut acquired = Vec::new();
        let mut fences = Vec::new();
        for _ in 0..FRAMES_IN_FLIGHT {
            unsafe {
                acquired.push(device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?);
                fences.push(device.create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                )?);
            }
        }

        let quality_requested = quality_enabled && safe_mode < 2;
        let float_ok = unsafe {
            instance.get_physical_device_format_properties(pdev, vk::Format::R32G32B32A32_SFLOAT)
        }
        .optimal_tiling_features
        .contains(
            vk::FormatFeatureFlags::STORAGE_IMAGE
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND,
        );
        let fp16_ok = unsafe {
            instance.get_physical_device_format_properties(pdev, vk::Format::R16G16B16A16_SFLOAT)
        }
        .optimal_tiling_features
        .contains(
            vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::STORAGE_IMAGE
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
                | vk::FormatFeatureFlags::TRANSFER_SRC
                | vk::FormatFeatureFlags::TRANSFER_DST,
        );
        let quality_float16 =
            safe_mode == 0 && fp16_ok && std::env::var_os("RPV_LINEAR_FP32").is_none();
        let quality_off =
            rpv::stats::quality_off(quality_requested, decode_context.is_some(), float_ok);
        let quality_enabled = quality_off.is_none();
        if quality_requested {
            let (avail, budget, usage) = output::query_vram(&instance, pdev, has_memory_budget);
            eprintln!(
                "rpv: image-quality={} fp16={}",
                if quality_enabled {
                    "linear-float"
                } else {
                    "compatibility (capabilities unavailable)"
                },
                u8::from(quality_float16),
            );
            if quality_enabled {
                eprintln!(
                    "rpv: image vram_budget_ext={} vram_avail_mb={} vram_budget_mb={} vram_usage_mb={}",
                    u8::from(has_memory_budget),
                    avail.unwrap_or(budget) >> 20,
                    budget >> 20,
                    usage >> 20,
                );
            }
        }
        let size = window.inner_size();
        let profile = profile::Profile::new(&instance, &device, pdev, family)?;
        let sc = Swapchain::empty(&device, &swapchain_fn);
        let hdr_metadata =
            has_hdr_metadata.then(|| ext::hdr_metadata::Device::load(&instance, &device));
        let mut gpu = Gpu {
            quality: None,
            pending_2x: None,
            quality_requested,
            quality_enabled,
            quality_rotated: false,
            deinterlacer: None,
            last_comb_result: None,
            quality_progressive_active: false,
            quality_sync_open: false,
            quality_float_ok: float_ok,
            quality_off,
            quality_options: rpv::image_quality::Options {
                deband,
                clean,
                dering,
                denoise,
                grain_guard,
                edge_upscale,
                neural,
                grain,
                chroma_guided,
                measure_peak,
                ..Default::default()
            },
            quality_fma,
            quality_int8,
            quality_coop,
            quality_coop_k_tile,
            quality_coop_subgroup,
            quality_coop_fp16,
            quality_float16,
            quality_storage16,
            has_memory_budget,
            quality_neural: quality::NeuralState::new(neural),
            quality_grain_model: None,
            quality_grain_floor: [0.0; 8],
            quality_upscaled_master: false,
            quality_content: rpv::neural::Content::Unknown,
            quality_anime_shelf: false,
            quality_edge_blocked: None,
            quality_grain_ramp: Default::default(),
            quality_grain_level: Default::default(),
            hdr_state: Default::default(),
            hdr_metadata,
            surface_state: rpv::hdr_output::SurfaceState {
                generation: 0,
                config: Default::default(),
            },
            hdr_support: Default::default(),
            hdr_support_cache: Default::default(),
            quality_overlay_epoch: 0,
            quality_had_osd_linear: false,
            shades_below: false,
            encoded_shades: false,
            clean_wanted: false,
            profile,
            video: None,
            decode_context,
            pipeline_cache,
            pipeline_cache_key,
            pipeline_cache_path,
            uploaded_bytes: 0,
            osd: None,
            osd_degraded_frames: 0,
            subtitles: None,
            subtitle_frame: Default::default(),
            subtitle_hdr_nits: 203.0,
            subtitle_dirty: false,
            subtitle_degraded_frames: 0,
            subtitle_dropped_images: 0,
            overlay_dirty: true,
            hold_still: false,
            lock_shift: None,
            steady_mode_active: false,
            steady_next: None,
            steady_mix: None,
            steady_mix_used: false,
            ab_mode: AbMode::Off,
            osd_layers: osd::OsdLayers::default(),
            aspect_override: rpv::display_shape::AspectOverride::Auto,
            still: false,
            must_present: true,
            black_drawn: false,
            black_had_overlay: false,
            osd_changed: true,
            osd_uploads: Default::default(),
            video_pts: None,
            last_actual_ns: 0,
            last_actual_seq: 0,
            observed_refresh: Default::default(),
            missed: Default::default(),
            metadata: Default::default(),
            _entry: entry,
            instance,
            surface_fn,
            caps2_fn,
            surface,
            extended_color_spaces,
            log_image_caps,
            pdev,
            device,
            queue,
            queue_family: family,
            swapchain_fn,
            sc,
            target_extent: vk::Extent2D {
                width: size.width,
                height: size.height,
            },
            swapchain_suboptimal: false,
            cpu_upload_scratch: Vec::new(),
            pool,
            cmds,
            acquired,
            fences,
            fence_waitable: std::array::from_fn(|_| std::cell::Cell::new(true)),
            frame: 0,
            present_id: 0,
            accepted_present_id: 0,
            clock: Clock::Cpu,
            has_id2,
            has_wait2,
            has_timing,
            has_absolute,
            absolute: false,
            refresh_ns: 0,
            refresh_interval_ns: 0,
            aim: None,
            aims: Default::default(),
            aim_bias_ns: 0,
            mode: "",
            safe_mode,
            driver_id,
            safe_from_env,
            #[cfg(all(unix, not(target_vendor = "apple")))]
            wayland_present: None,
            #[cfg(windows)]
            win32_output_timing: Default::default(),
        };
        gpu.recreate(size.width, size.height)?;
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if !matches!(
            gpu.clock,
            Clock::PresentTiming {
                monotonic: true,
                ..
            }
        ) && let (Ok(d), Ok(w)) = (window.display_handle(), window.window_handle())
            && let (RawDisplayHandle::Wayland(wd), RawWindowHandle::Wayland(ws)) =
                (d.as_raw(), w.as_raw())
        {
            gpu.wayland_present = unsafe {
                rpv::wayland_present::WaylandPresent::attach(
                    wd.display.as_ptr(),
                    ws.surface.as_ptr(),
                )
            };
        }
        gpu.osd = Some(gpu.create_osd()?);
        // Prewarm the bounded mask store before the media clock starts. Failures
        // degrade subtitles, never video playback or the presentation loop.
        gpu.subtitles = gpu.create_subtitles().ok();
        Ok(gpu)
    }

    pub fn safe_mode(&self) -> u8 {
        self.safe_mode
    }

    pub fn driver_id(&self) -> rpv::crash_win32::DriverId {
        self.driver_id
    }

    pub fn safe_from_env(&self) -> bool {
        self.safe_from_env
    }

    /// Whether the image graph is enabled for video rendering.
    pub fn image_quality_enabled(&self) -> bool {
        self.quality_enabled
    }

    pub fn ab_mode(&self) -> AbMode {
        self.ab_mode
    }

    pub fn set_ab_mode(&mut self, mode: AbMode) {
        let clamped = match mode {
            AbMode::Curtain(f) if f.is_finite() => AbMode::Curtain(f.clamp(0.0, 1.0)),
            AbMode::Curtain(_) => AbMode::Curtain(0.5),
            other => other,
        };
        if self.ab_mode != clamped {
            self.ab_mode = clamped;
            if let Some(q) = self.quality.as_mut() {
                q.encoded_id = None;
            }
            self.must_present = true;
        }
    }

    pub fn set_osd_layers(&mut self, layers: osd::OsdLayers) {
        if self.osd_layers != layers {
            self.osd_layers = layers;
            // The shades under the subtitles, and in HDR every item, are part of the encoded
            // picture: it is encoded again.
            self.overlay_dirty |= if self.interface_after_encode() {
                self.encoded_shades
            } else {
                self.quality_had_osd_linear
            };
            self.must_present = true;
        }
    }

    /// Whether a screenshot has to wait for the next draw: something it leaves out is in the
    /// picture on screen, and no clean canvas is kept of it (the A/B curtain, deinterlacing), so
    /// that draw copies one aside.
    pub fn await_clean(&mut self, with_subtitles: bool, overlay: Option<&[u32]>) -> bool {
        self.clean_wanted = self.uses_linear_overlay()
            && self.has_interface(with_subtitles, overlay)
            && self
                .quality
                .as_ref()
                .is_some_and(|q| !q.saved_disabled && q.clean_slot().is_none());
        self.must_present |= self.clean_wanted;
        self.clean_wanted
    }

    pub fn aspect_override(&self) -> rpv::display_shape::AspectOverride {
        self.aspect_override
    }

    pub fn set_aspect_override(&mut self, aspect: rpv::display_shape::AspectOverride) {
        if self.aspect_override != aspect {
            self.aspect_override = aspect;
            self.quality_options.aspect = aspect;
            if let Some(q) = self.quality.as_mut() {
                q.encoded_id = None;
                q.saved_overlay = None;
            }
            self.must_present = true;
        }
    }

    /// Whether this device can toggle the float image graph on in-place without recreating Vulkan.
    pub fn quality_supported(&self) -> bool {
        self.safe_mode < 2 && self.decode_context.is_some() && self.quality_float_ok
    }

    /// Runs pipeline creation against a private temporary `VkPipelineCache` seeded from the
    /// shared cache so shader compilation never holds `self.pipeline_cache`'s write lock.
    pub(super) fn with_temp_pipeline_cache<T>(&self, f: impl FnOnce(vk::PipelineCache) -> T) -> T {
        let seed = {
            let guard = self
                .pipeline_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if *guard == vk::PipelineCache::null() {
                None
            } else {
                unsafe { self.device.get_pipeline_cache_data(*guard) }.ok()
            }
        }
        .unwrap_or_default();
        let ci = if seed.is_empty() {
            vk::PipelineCacheCreateInfo::default()
        } else {
            vk::PipelineCacheCreateInfo::default().initial_data(&seed)
        };
        let temp = unsafe { self.device.create_pipeline_cache(&ci, None) }
            .unwrap_or(vk::PipelineCache::null());
        let out = f(temp);
        if temp != vk::PipelineCache::null() {
            {
                let guard = self
                    .pipeline_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                if *guard != vk::PipelineCache::null() {
                    let _ = unsafe { self.device.merge_pipeline_caches(*guard, &[temp]) };
                }
            }
            unsafe { self.device.destroy_pipeline_cache(temp, None) };
        }
        out
    }

    pub(super) fn save_pipeline_cache(&self) {
        if let Some(path) = &self.pipeline_cache_path {
            rpv::pipeline_cache::save(
                &self.device,
                &self.pipeline_cache,
                self.pipeline_cache_key,
                path,
            );
        }
    }

    pub(super) fn try_save_pipeline_cache(&self) -> bool {
        let Some(path) = &self.pipeline_cache_path else {
            return false;
        };
        rpv::pipeline_cache::try_save(
            &self.device,
            &self.pipeline_cache,
            self.pipeline_cache_key,
            path,
        )
    }

    pub fn video_context(&self) -> Option<&std::sync::Arc<rpv_vkvideo::DeviceContext>> {
        self.decode_context.as_ref()
    }

    fn default_linear_format(&self) -> vk::Format {
        if self.quality_float16 {
            vk::Format::R16G16B16A16_SFLOAT
        } else {
            vk::Format::R32G32B32A32_SFLOAT
        }
    }

    pub(super) fn available_vram_bytes(&self) -> Option<u64> {
        output::query_vram(&self.instance, self.pdev, self.has_memory_budget).0
    }

    /// True when the active draw targets the linear float canvas rather than `VideoGpu`.
    pub(super) fn uses_linear_overlay(&self) -> bool {
        self.quality_enabled && !self.quality_rotated && !self.quality_progressive_active
    }

    /// Forces synchronous `Quality` shader compilation on cold open (used by `--dump-frame`).
    pub fn set_quality_sync_open(&mut self, sync: bool) {
        self.quality_sync_open = sync;
    }

    /// Signals background shader/plan compilation workers to stop unstarted driver compiles.
    pub fn signal_stop(&self) {
        self.quality_neural.signal_stop();
    }

    /// True while any background shader/plan/RIFE compiler worker thread is still running.
    pub fn has_compiling_workers(&self) -> bool {
        self.quality_neural.has_compiling_workers()
    }

    /// Format every overlay pass (subtitles, OSD) renders into. With the linear image
    /// path active overlays target the float intermediate, never the swapchain.
    pub(super) fn overlay_format(&self) -> vk::Format {
        if self.uses_linear_overlay() {
            self.quality.as_ref().map_or_else(
                || self.default_linear_format(),
                |q| q.pipeline.linear_format(),
            )
        } else {
            self.sc.format
        }
    }

    /// Unchanged window configurations must not destroy pending presentation reports.
    pub fn resize(&mut self, width: u32, height: u32, log_timing: bool) -> Res<()> {
        let old = self.sc.handle;
        let size = self.sc.extent;
        self.target_extent = vk::Extent2D { width, height };
        if size.width != width || size.height != height || self.swapchain_suboptimal {
            self.quality_neural.on_window_resize(
                [size.width, size.height],
                [width, height],
                std::time::Instant::now(),
            );
            self.recreate(width, height)?;
            if let Err(e) = self.ensure_subtitle_format() {
                eprintln!("rpv: subtitle pipeline format: {e}");
            }
            if !self.present_scaled_image()? {
                self.present_black()?;
            }
        }
        if log_timing {
            eprintln!(
                "rpv: resize seq={} from={}x{} to={}x{} old={old:?} new={:?}",
                self.present_id, size.width, size.height, width, height, self.sc.handle
            );
        }
        Ok(())
    }
    /// Waits for a single presentation slot fence if it is signaled or has an in-flight submit.
    pub(super) fn wait_slot_fence(&self, slot: usize) -> Result<(), vk::Result> {
        if self.fence_waitable[slot].get() {
            unsafe {
                self.device
                    .wait_for_fences(&[self.fences[slot]], true, u64::MAX)?;
            }
        }
        Ok(())
    }
    /// Waits for every in-flight presentation slot before mutating single-buffered GPU resources.
    pub(super) fn wait_all_fences(&self) -> Result<(), vk::Result> {
        let mut waitable = [vk::Fence::null(); FRAMES_IN_FLIGHT];
        let mut n = 0usize;
        for (i, &fence) in self.fences.iter().enumerate() {
            if self.fence_waitable[i].get() {
                waitable[n] = fence;
                n += 1;
            }
        }
        if n > 0 {
            unsafe {
                self.device
                    .wait_for_fences(&waitable[..n], true, u64::MAX)?;
            }
        }
        Ok(())
    }
    /// Resets slot `slot`'s fence and submits `submits`, keeping `fence_waitable[slot]` false if
    /// `queue_submit2` fails so subsequent fence waits never hang.
    pub(super) fn reset_and_submit_slot(
        &self,
        slot: usize,
        submits: &[vk::SubmitInfo2<'_>],
    ) -> Result<(), vk::Result> {
        let fence = self.fences[slot];
        let _lock = self
            .decode_context
            .as_ref()
            .map(|c| c.lock_queue(self.queue));
        self.fence_waitable[slot].set(false);
        unsafe {
            self.device.reset_fences(&[fence])?;
            self.device.queue_submit2(self.queue, submits, fence)?;
        }
        self.fence_waitable[slot].set(true);
        Ok(())
    }
    /// Replaces `self.acquired[slot]` with a fresh unsignaled binary semaphore when an error
    /// happens after `acquire_image(slot)` and before `queue_submit2` consumes the semaphore.
    pub(super) fn recycle_acquired_semaphore(&mut self, slot: usize) {
        let _ = self.wait_idle();
        if let Ok(fresh) = unsafe {
            self.device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        } {
            let old = std::mem::replace(&mut self.acquired[slot], fresh);
            unsafe { self.device.destroy_semaphore(old, None) };
        }
    }
    /// Waits until the device has finished every submitted picture, decoded ones included.
    pub fn wait_idle(&self) -> Res<()> {
        let _locks = self.decode_context.as_ref().map(|c| c.lock_all_queues());
        unsafe { self.device.device_wait_idle()? };
        Ok(())
    }
    fn recreate(&mut self, width: u32, height: u32) -> Res<()> {
        self.must_present = true;
        self.black_drawn = false;
        self.wait_all_fences()?;
        {
            let _lock = self
                .decode_context
                .as_ref()
                .map(|c| c.lock_queue(self.queue));
            unsafe { self.device.queue_wait_idle(self.queue)? };
        }
        let info = vk::PhysicalDeviceSurfaceInfo2KHR::default().surface(self.surface);
        let mut c_id2 = vk::SurfaceCapabilitiesPresentId2KHR::default();
        let mut c_wait2 = vk::SurfaceCapabilitiesPresentWait2KHR::default();
        let mut c_timing = vk::PresentTimingSurfaceCapabilitiesEXT::default();
        let mut caps2 = vk::SurfaceCapabilities2KHR::default();
        if self.has_id2 {
            caps2 = caps2.push(&mut c_id2);
        }
        if self.has_wait2 {
            caps2 = caps2.push(&mut c_wait2);
        }
        if self.has_timing {
            caps2 = caps2.push(&mut c_timing);
        }
        unsafe {
            self.caps2_fn
                .get_physical_device_surface_capabilities2(self.pdev, &info, &mut caps2)?
        };
        let caps = caps2.surface_capabilities;
        let id2 = self.has_id2 && c_id2.present_id2_supported != 0;
        let wait2 = id2 && self.has_wait2 && c_wait2.present_wait2_supported != 0;
        let timing = id2 && self.has_timing && c_timing.present_timing_supported != 0;
        let absolute =
            timing && self.has_absolute && c_timing.present_at_absolute_time_supported != 0;
        let stage = [
            vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_VISIBLE,
            vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_OUT,
        ]
        .into_iter()
        .find(|s| c_timing.present_stage_queries.contains(*s));

        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        if extent.width == 0 || extent.height == 0 {
            return Ok(());
        }
        let formats = unsafe {
            self.surface_fn
                .get_physical_device_surface_formats(self.pdev, self.surface)?
        };
        if self.log_image_caps {
            output::report(
                &self.instance,
                self.pdev,
                self.extended_color_spaces,
                self.has_memory_budget,
                &formats,
            );
        }
        self.hdr_support_cache.invalidate();
        self.hdr_support = hdr::support(
            &self.instance,
            self.pdev,
            &formats,
            self.hdr_metadata.is_some(),
            self.quality_float_ok,
            self.quality_storage16,
        );
        let format = match hdr::selection(
            self.surface_state.config.encoding,
            &formats,
            self.hdr_state.owns_surface(self.surface_state.generation),
        ) {
            hdr::Selection::Selected(format) => format,
            hdr::Selection::RestoreSdr => {
                self.restore_hdr()?;
                // The restoring transaction uses the old extent; honor this resize too.
                if self.sc.extent != extent {
                    self.recreate(width, height)?;
                }
                return Ok(());
            }
            hdr::Selection::Unsupported => {
                return Err("surface does not support the requested output encoding".into());
            }
        };
        let mut count = caps.min_image_count.max(3);
        if caps.max_image_count > 0 {
            count = count.min(caps.max_image_count);
        }
        let mut flags = vk::SwapchainCreateFlagsKHR::empty();
        if id2 {
            flags |= vk::SwapchainCreateFlagsKHR::PRESENT_ID_2;
        }
        if wait2 {
            flags |= vk::SwapchainCreateFlagsKHR::PRESENT_WAIT_2;
        }
        if timing && stage.is_some() {
            flags |= vk::SwapchainCreateFlagsKHR::PRESENT_TIMING_EXT;
        }
        // Pass oldSwapchain so the driver can reuse swapchain resources cleanly; Vulkan retires
        // a non-null oldSwapchain even if creation fails, so release it right after the call and
        // bump the surface generation so a retired handle is never passed again.
        let previous_generation = self.surface_state.generation;
        let old_swapchain = self.sc.handle;
        let created = unsafe {
            self.swapchain_fn.create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .flags(flags)
                    .surface(self.surface)
                    .min_image_count(count)
                    .image_format(format.format)
                    .image_color_space(format.color_space)
                    .image_extent(extent)
                    .image_array_layers(1)
                    .image_usage(
                        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST,
                    )
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(caps.current_transform)
                    .composite_alpha(pick_composite_alpha(caps.supported_composite_alpha))
                    .present_mode(vk::PresentModeKHR::FIFO)
                    .clipped(true)
                    .old_swapchain(old_swapchain),
                None,
            )
        };
        if old_swapchain != vk::SwapchainKHR::null() {
            self.sc.release();
            self.surface_state.generation = self.surface_state.generation.wrapping_add(1);
        }
        let handle = match created {
            Ok(h) => h,
            Err(e) if is_vk_oom_result(e) && self.shed_optional_vram() => unsafe {
                // `old_swapchain` was already retired above; retry once with a null handle.
                self.swapchain_fn.create_swapchain(
                    &vk::SwapchainCreateInfoKHR::default()
                        .flags(flags)
                        .surface(self.surface)
                        .min_image_count(count)
                        .image_format(format.format)
                        .image_color_space(format.color_space)
                        .image_extent(extent)
                        .image_array_layers(1)
                        .image_usage(
                            vk::ImageUsageFlags::COLOR_ATTACHMENT
                                | vk::ImageUsageFlags::TRANSFER_DST,
                        )
                        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .pre_transform(caps.current_transform)
                        .composite_alpha(pick_composite_alpha(caps.supported_composite_alpha))
                        .present_mode(vk::PresentModeKHR::FIFO)
                        .clipped(true)
                        .old_swapchain(vk::SwapchainKHR::null()),
                    None,
                )?
            },
            Err(e) => return Err(e.into()),
        };
        if old_swapchain == vk::SwapchainKHR::null() {
            self.surface_state.generation = self.surface_state.generation.wrapping_add(1);
        }
        let next = Swapchain::from_handle(
            &self.device,
            &self.swapchain_fn,
            handle,
            format.format,
            extent,
        )?;
        self.sc = next;
        self.sc.color_space = format.color_space;
        self.swapchain_suboptimal = false;
        if let (Some(metadata), Some(fp)) = (
            self.surface_state.config.metadata,
            self.hdr_metadata.as_ref(),
        ) {
            let xy = |p: [f32; 2]| vk::XYColorEXT { x: p[0], y: p[1] };
            let value = vk::HdrMetadataEXT::default()
                .display_primary_red(xy(metadata.primaries[0]))
                .display_primary_green(xy(metadata.primaries[1]))
                .display_primary_blue(xy(metadata.primaries[2]))
                .white_point(xy(metadata.white))
                .min_luminance(metadata.min_nits)
                .max_luminance(metadata.max_nits)
                .max_content_light_level(metadata.max_cll)
                .max_frame_average_light_level(metadata.max_fall);
            unsafe {
                fp.set_hdr_metadata(&[self.sc.handle], &[value]);
            }
        }

        self.refresh_ns = 0;
        self.refresh_interval_ns = 0;
        self.absolute = false;
        self.aim_bias_ns = 0;
        self.clock = match stage {
            Some(stage) if flags.contains(vk::SwapchainCreateFlagsKHR::PRESENT_TIMING_EXT) => {
                let fp = ext::present_timing::Device::load(&self.instance, &self.device);
                match unsafe { self.setup_timing(&fp, handle) } {
                    Ok((domain_id, domain, domains_counter)) => {
                        let qpc_freq = rpv_core::clock::qpc_frequency();
                        let native = is_native_host_domain(domain, qpc_freq);
                        self.mode = "present_timing";
                        self.absolute = absolute;
                        let calibrated = (!native).then(|| {
                            khr::calibrated_timestamps::Device::load(&self.instance, &self.device)
                        });
                        let offset_ns = calibrated
                            .as_ref()
                            .and_then(|c| calibrate(c, handle, stage, (domain, domain_id)));
                        if !native {
                            eprintln!("rpv: present clock {domain:?} offset {offset_ns:?} ns");
                        }
                        Clock::PresentTiming {
                            fp,
                            stage,
                            domain_id,
                            domain,
                            monotonic: native || offset_ns.is_some(),
                            calibrated,
                            offset_ns: offset_ns.unwrap_or(0),
                            since_calibration: 0,
                            props_counter: u64::MAX,
                            domains_counter,
                        }
                    }
                    Err(e) => {
                        eprintln!("rpv: present_timing setup failed ({e}), falling back");
                        if wait2 {
                            self.mode = "present_wait2";
                            Clock::Wait2(khr::present_wait2::Device::load(
                                &self.instance,
                                &self.device,
                            ))
                        } else {
                            self.mode = "cpu";
                            Clock::Cpu
                        }
                    }
                }
            }
            _ if wait2 => {
                self.mode = "present_wait2";
                Clock::Wait2(khr::present_wait2::Device::load(
                    &self.instance,
                    &self.device,
                ))
            }
            _ => {
                self.mode = "cpu";
                Clock::Cpu
            }
        };
        self.hdr_state
            .recreated(previous_generation, self.surface_state);
        Ok(())
    }

    /// Queries the swapchain's preferred presentation time domain and its counter.
    unsafe fn query_time_domain(
        device: vk::Device,
        fp: &ext::present_timing::Device,
        sc: vk::SwapchainKHR,
    ) -> Result<(u64, vk::TimeDomainKHR, u64), vk::Result> {
        let d = device;
        unsafe {
            let mut counter = 0;
            let mut props = vk::SwapchainTimeDomainPropertiesEXT::default();
            (fp.fp().get_swapchain_time_domain_properties_ext)(d, sc, &mut props, &mut counter)
                .result()?;
            let n = props.time_domain_count as usize;
            if n == 0 {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            let mut domains = vec![vk::TimeDomainKHR::default(); n];
            let mut ids = vec![0u64; n];
            props.p_time_domains = domains.as_mut_ptr();
            props.p_time_domain_ids = ids.as_mut_ptr();
            (fp.fp().get_swapchain_time_domain_properties_ext)(d, sc, &mut props, &mut counter)
                .result()?;
            let n = (props.time_domain_count as usize)
                .min(domains.len())
                .min(ids.len());
            if n == 0 {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            let preferred = preferred_host_time_domain();
            let pick = domains[..n]
                .iter()
                .position(|&t| t == preferred)
                .unwrap_or(0);
            ids.get(pick)
                .map(|&id| (id, domains[pick], counter))
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)
        }
    }

    /// Sizes the timing queue and picks CLOCK_MONOTONIC as the reporting domain when offered;
    /// returns `(domain_id, domain, domains_counter)`.
    unsafe fn setup_timing(
        &self,
        fp: &ext::present_timing::Device,
        sc: vk::SwapchainKHR,
    ) -> Res<(u64, vk::TimeDomainKHR, u64)> {
        let d = self.device.handle();
        unsafe {
            (fp.fp().set_swapchain_present_timing_queue_size_ext)(d, sc, TIMING_QUEUE).result()?;
            Self::query_time_domain(self.device.handle(), fp, sc)
                .map_err(|_| "o driver não informou domínio de tempo".into())
        }
    }

    pub fn extent(&self) -> vk::Extent2D {
        self.sc.extent
    }

    /// Draws one test-pattern frame (a white bar at `bar_x`), presents it and returns the timing rows
    /// that became available (they refer to earlier presents).
    pub fn draw_test_pattern(&mut self, bar_x: u32) -> Res<Vec<Row>> {
        self.black_drawn = false;
        self.draw_fill_with(0.08, Some(bar_x), None)
            .map(|(rows, _)| rows)
    }
    /// Presents one black frame at the swapchain's size. Used at Hyprland startup bootstrap before
    /// the first video frame exists (until a window gets a buffer of its new size the compositor
    /// edge-clamps the old one into streaks).
    pub fn present_black(&mut self) -> Res<()> {
        let aim = self.aim.take();
        self.draw_fill_with(0.0, None, None)?;
        // Black is not the picture: the next one is presented even if unchanged.
        self.must_present = true;
        self.black_drawn = false;
        self.aim = aim;
        Ok(())
    }
    /// Presents a black SDR frame and optional OSD overlay directly on the swapchain without
    /// instantiating the float image-quality graph.
    pub fn draw_black_with_overlay(&mut self, overlay: Option<&[u32]>) -> Res<Vec<Row>> {
        let hold = std::mem::take(&mut self.hold_still);
        self.still = false;
        if hold
            && self.black_drawn
            && !self.must_present
            && !self.overlay_dirty
            && self.black_had_overlay == overlay.is_some()
        {
            self.still = true;
            self.missed.hold(self.present_id + 1);
            return Ok(vec![]);
        }
        let (rows, presented) = self.draw_fill_with(0.0, None, overlay)?;
        if presented {
            self.overlay_dirty = false;
            self.osd_changed = false;
            self.black_drawn = true;
            self.black_had_overlay = overlay.is_some();
        }
        Ok(rows)
    }
    /// Re-presents the last rendered video canvas scaled into the new swapchain extent so live
    /// window resizing never flashes black while the next native-resolution frame renders.
    /// Returns `Ok(false)` when no rendered canvas exists yet (caller falls back to black).
    fn present_scaled_image(&mut self) -> Res<bool> {
        if self.video_pts.is_none() {
            return Ok(false);
        }
        let source =
            if self.uses_linear_overlay() {
                self.quality.as_ref().and_then(|q| q.rendered_canvas()).map(
                    |(image, format, extent)| (image, vk::ImageLayout::GENERAL, format, extent),
                )
            } else {
                self.video.as_ref().and_then(|v| v.rendered_canvas()).map(
                    |(image, format, extent)| {
                        (image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, format, extent)
                    },
                )
            };
        let Some((src_image, src_layout, src_format, src_extent)) = source else {
            return Ok(false);
        };
        if src_extent[0] == 0
            || src_extent[1] == 0
            || self.sc.extent.width == 0
            || self.sc.extent.height == 0
        {
            return Ok(false);
        }
        let src_props = unsafe {
            self.instance
                .get_physical_device_format_properties(self.pdev, src_format)
        };
        let dst_props = unsafe {
            self.instance
                .get_physical_device_format_properties(self.pdev, self.sc.format)
        };
        if !src_props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::BLIT_SRC)
            || !dst_props
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::BLIT_DST)
        {
            return Ok(false);
        }
        let filter = if src_props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)
        {
            vk::Filter::LINEAR
        } else {
            vk::Filter::NEAREST
        };
        let aim = self.aim.take();
        let f = self.frame;
        self.wait_slot_fence(f)?;
        let Some(index) = self.acquire_image(f)? else {
            self.must_present = true;
            self.aim = aim;
            return Ok(true);
        };
        let cb = self.cmds[f];
        let dst_image = self.sc.images[index as usize];
        let e = self.sc.extent;
        let layers = vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let submit_res: Res<()> = (|| {
            unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                barrier(
                    &self.device,
                    cb,
                    dst_image,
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
                let blit = [vk::ImageBlit::default()
                    .src_subresource(layers)
                    .src_offsets([
                        vk::Offset3D::default(),
                        vk::Offset3D {
                            x: src_extent[0] as i32,
                            y: src_extent[1] as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(layers)
                    .dst_offsets([
                        vk::Offset3D::default(),
                        vk::Offset3D {
                            x: e.width as i32,
                            y: e.height as i32,
                            z: 1,
                        },
                    ])];
                self.device.cmd_blit_image(
                    cb,
                    src_image,
                    src_layout,
                    dst_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &blit,
                    filter,
                );
                barrier(
                    &self.device,
                    cb,
                    dst_image,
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
                self.device.end_command_buffer(cb)?;
                let wait = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.acquired[f])
                    .stage_mask(vk::PipelineStageFlags2::TRANSFER)];
                let signal = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.sc.render_done[index as usize])
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                self.reset_and_submit_slot(
                    f,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&wait)
                        .command_buffer_infos(&cbs)
                        .signal_semaphore_infos(&signal)],
                )?;
            }
            Ok(())
        })();
        if let Err(err) = submit_res {
            self.recycle_acquired_semaphore(f);
            self.aim = aim;
            return Err(err);
        }
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        let _ = self.present(index)?;
        self.must_present = true;
        self.aim = aim;
        Ok(true)
    }
    pub(super) fn acquire_image(&mut self, slot: usize) -> Res<Option<u32>> {
        let acquired = unsafe {
            self.swapchain_fn.acquire_next_image(
                self.sc.handle,
                ACQUIRE_TIMEOUT_NS,
                self.acquired[slot],
                vk::Fence::null(),
            )
        };
        match acquired {
            Ok((index, suboptimal)) => {
                if suboptimal {
                    self.swapchain_suboptimal = true;
                }
                Ok(Some(index))
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                let e = self.target_extent;
                self.recreate(e.width, e.height)?;
                if let Err(err) = self.ensure_subtitle_format() {
                    eprintln!("rpv: subtitle pipeline format: {err}");
                }
                self.must_present = true;
                Ok(None)
            }
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                self.still = true;
                self.must_present = true;
                self.missed.hold(self.present_id + 1);
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn draw_fill_with(
        &mut self,
        background: f32,
        bar_x: Option<u32>,
        overlay: Option<&[u32]>,
    ) -> Res<(Vec<Row>, bool)> {
        let f = self.frame;
        self.wait_slot_fence(f)?;
        if let Some(words) = overlay {
            self.ensure_osd_format()?;
            self.upload_osd(Some(words))?;
        }
        let Some(index) = self.acquire_image(f)? else {
            return Ok((vec![], false));
        };
        let cb = self.cmds[f];
        let image = self.sc.images[index as usize];
        let e = self.sc.extent;
        let submit_res: Res<()> = (|| {
            unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::UNDEFINED,
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        vk::AccessFlags2::NONE,
                    ),
                    (
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    ),
                );
                let att = [vk::RenderingAttachmentInfo::default()
                    .image_view(self.sc.views[index as usize])
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .clear_value(color(background))];
                let area = vk::Rect2D {
                    offset: vk::Offset2D::default(),
                    extent: e,
                };
                self.device.cmd_begin_rendering(
                    cb,
                    &vk::RenderingInfo::default()
                        .render_area(area)
                        .layer_count(1)
                        .color_attachments(&att),
                );
                if let Some(bar_x) = bar_x {
                    let w = 32.min(e.width);
                    let x = bar_x % (e.width - w + 1);
                    self.device.cmd_clear_attachments(
                        cb,
                        &[vk::ClearAttachment {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            color_attachment: 0,
                            clear_value: color(1.0),
                        }],
                        &[vk::ClearRect {
                            rect: vk::Rect2D {
                                offset: vk::Offset2D { x: x as i32, y: 0 },
                                extent: vk::Extent2D {
                                    width: w,
                                    height: e.height,
                                },
                            },
                            base_array_layer: 0,
                            layer_count: 1,
                        }],
                    );
                }
                if overlay.is_some() {
                    self.draw_black_osd(cb);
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
                    (
                        vk::ImageLayout::PRESENT_SRC_KHR,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                    ),
                );
                self.device.end_command_buffer(cb)?;
                let wait = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.acquired[f])
                    .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
                let signal = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.sc.render_done[index as usize])
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                self.reset_and_submit_slot(
                    f,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&wait)
                        .command_buffer_infos(&cbs)
                        .signal_semaphore_infos(&signal)],
                )?;
            }
            Ok(())
        })();
        if let Err(err) = submit_res {
            self.recycle_acquired_semaphore(f);
            return Err(err);
        }
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index).map(|rows| (rows, true))
    }

    pub fn presentation_target_ns(&self) -> u64 {
        let now = rpv_core::clock::monotonic_ns();
        let refresh = self.refresh_period_ns();
        if self.last_actual_ns == 0 {
            now + refresh * 2
        } else {
            let queued = self.present_id + 1 - self.last_actual_seq;
            (self.last_actual_ns + queued * refresh).max(
                self.last_actual_ns
                    + ((now.saturating_sub(self.last_actual_ns)) / refresh + 1) * refresh,
            )
        }
    }
    pub fn refresh_period_ns(&self) -> u64 {
        self.known_refresh_ns()
            .or_else(|| self.observed_refresh.nominal_ns())
            .unwrap_or(16_666_667)
    }
    pub fn set_monitor_refresh(&mut self, millihertz: Option<u32>) {
        if self.observed_refresh.set_monitor_refresh(millihertz) {
            self.last_actual_ns = 0;
        }
    }
    /// Clears stale present calibration and refresh observations after moving to another monitor.
    pub fn on_monitor_change(&mut self) {
        self.aim_bias_ns = 0;
        self.aims.clear();
        self.last_actual_ns = 0;
        self.refresh_ns = 0;
        self.refresh_interval_ns = 0;
        self.observed_refresh.reset();
        if let Clock::PresentTiming {
            since_calibration, ..
        } = &mut self.clock
        {
            *since_calibration = 256;
        }
    }
    /// True when `VK_EXT_present_timing` lost monotonic calibration and no `wp_presentation`
    /// fallback is attached yet.
    pub fn needs_wayland_present_fallback(&self) -> bool {
        #[cfg(all(unix, not(target_vendor = "apple")))]
        {
            !matches!(
                self.clock,
                Clock::PresentTiming {
                    monotonic: true,
                    ..
                }
            ) && self.wayland_present.is_none()
        }
        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
        {
            false
        }
    }
    /// Attaches the `wp_presentation` fallback lazily when `PresentTiming` loses calibration.
    pub fn ensure_wayland_present(&mut self, window: &Window) {
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if self.needs_wayland_present_fallback()
            && let (Ok(d), Ok(w)) = (window.display_handle(), window.window_handle())
            && let (RawDisplayHandle::Wayland(wd), RawWindowHandle::Wayland(ws)) =
                (d.as_raw(), w.as_raw())
        {
            self.wayland_present = unsafe {
                rpv::wayland_present::WaylandPresent::attach(
                    wd.display.as_ptr(),
                    ws.surface.as_ptr(),
                )
            };
        }
        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
        let _ = window;
    }
    /// The refresh period the presentation timing or the monitor mode reports, never measured.
    pub fn reported_refresh_ns(&self) -> Option<u64> {
        (self.refresh_ns > 0)
            .then_some(self.refresh_ns)
            .or_else(|| self.observed_refresh.nominal_ns())
    }
    /// What drawing a new picture costs on the queue (the smoothed device time of the image
    /// graph, or the final step alone when pre-OSD picture caching is active), and the largest
    /// network slice sent after every present while the network runs.
    /// No picture cost until a warm draw of the current graph was read back, without timestamps,
    /// or while the picture is drawn without the image graph.
    pub fn picture_cost_ns(&self) -> (Option<u64>, Option<u64>, u64) {
        let chain = rpv::interp::chain_ahead();
        let picture = self
            .profile
            .as_ref()
            .and_then(|p| if chain { p.final_ns() } else { p.picture_ns() });
        let synth = self
            .profile
            .as_ref()
            .filter(|_| chain)
            .and_then(|p| p.synth_ns());
        let mut slice_ns = self.slice_peak_ns().unwrap_or(0);
        if self.camera_rife_engaged() {
            slice_ns = slice_ns.max(self.camera_rife_slice_floor_ns());
        }
        (picture, synth, slice_ns)
    }
    /// The share of the wall clock since the last call the draws kept the card busy (warm draws
    /// only; the network's slices apart); none without timestamps or while the card is cold.
    pub fn busy_share(&mut self) -> Option<f32> {
        self.profile.as_mut()?.busy_share(std::time::Instant::now())
    }
    /// [`Gpu::busy_share`] on a stretch of its own, for the fit screen's line.
    pub fn busy_glance(&mut self) -> Option<f32> {
        self.profile
            .as_mut()?
            .busy_glance(std::time::Instant::now())
    }
    /// The card's PCI `vendor:device` ids: a change of card is a new card to fit.
    pub fn card_id(&self) -> String {
        format!(
            "{:04x}:{:04x}",
            self.driver_id.vendor_id, self.driver_id.device_id
        )
    }
    /// The output refresh period when the compositor or the presentation timing told it.
    pub fn known_refresh_ns(&self) -> Option<u64> {
        (self.refresh_ns > 0)
            .then_some(self.refresh_ns)
            .or_else(|| self.observed_refresh.observed_ns())
    }
    /// True when the active scanout timestamps come from a trusted per-output monotonic clock
    /// (`VK_EXT_present_timing`, Wayland `wp_presentation` `CLOCK_MONOTONIC`, or DXGI per-output
    /// `IDXGIOutput::GetFrameStatistics`).
    pub fn scanout_timestamps_trusted(&self) -> bool {
        if matches!(
            self.clock,
            Clock::PresentTiming {
                monotonic: true,
                ..
            }
        ) {
            return true;
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if self.wayland_present.is_some() {
            return true;
        }
        #[cfg(windows)]
        if self.win32_output_timing.trusted() {
            return true;
        }
        false
    }

    /// Updates the Windows `HMONITOR` used by the per-output `IDXGIOutput::GetFrameStatistics`
    /// fallback.
    #[cfg(windows)]
    pub fn set_win32_hmonitor(&mut self, hmonitor: isize) {
        self.win32_output_timing.set_hmonitor(hmonitor);
    }

    /// What the swapchain can do about target times (see [`rpv::pacing::PresentCaps`]).
    pub fn present_caps(&self) -> rpv::pacing::PresentCaps {
        let monotonic = matches!(
            self.clock,
            Clock::PresentTiming {
                monotonic: true,
                ..
            }
        );
        let vrr = self.refresh_interval_ns == u64::MAX;
        rpv::pacing::PresentCaps {
            absolute: self.absolute,
            monotonic,
            vrr,
            // Under VRR only the driver knows the shortest refresh; the observed one is a cadence.
            min_refresh_ns: if vrr {
                self.refresh_ns
            } else {
                self.known_refresh_ns().unwrap_or(0)
            },
        }
    }
    /// Asks the next present to reach the screen at monotonic `target_ns` (absolute time).
    pub fn aim(&mut self, target_ns: u64) {
        self.aim = Some(target_ns);
    }
    /// The swapchain presents HDR10 (PQ) rather than sRGB.
    pub fn output_hdr(&self) -> bool {
        self.sc.color_space == vk::ColorSpaceKHR::HDR10_ST2084_EXT
    }
    pub fn stamp(&mut self, pts_us: i64, target: u64, audio_ns: i64, paused: bool) {
        self.neural_wake(paused);
        self.metadata
            .insert(self.present_id + 1, (pts_us, target, audio_ns, paused));
    }

    /// The window was shown again or rescaled: the next picture is presented even if unchanged.
    pub fn expose(&mut self) {
        self.must_present = true;
    }
    /// A paused draw reused the on-screen picture, with no pending retry.
    pub fn holds_presented_picture(&self) -> bool {
        self.still && !self.must_present
    }

    fn present(&mut self, index: u32) -> Res<Vec<Row>> {
        self.must_present = false;
        self.present_id += 1;
        let ids = [self.present_id];
        let waits = [self.sc.render_done[index as usize]];
        let scs = [self.sc.handle];
        let idx = [index];
        let mut id2 = vk::PresentId2KHR::default().present_ids(&ids);
        let mut info = vk::PresentInfoKHR::default()
            .wait_semaphores(&waits)
            .swapchains(&scs)
            .image_indices(&idx);
        if self.has_id2 && !matches!(self.clock, Clock::Cpu) {
            info = info.push(&mut id2);
        }
        let aim = self.aim.take().filter(|_| self.absolute);
        if let Some(target) = aim {
            let spacing = self
                .aims
                .get(&(self.present_id - 1))
                .map_or(self.refresh_period_ns(), |&(previous, _)| {
                    target.saturating_sub(previous)
                });
            self.aims.insert(self.present_id, (target, spacing));
        }
        // The compositor's steady delay; on a fixed refresh it settles at the mean rounding.
        let aim = aim.map(|t| t.saturating_add_signed(-self.aim_bias_ns));
        let qpc_freq = rpv_core::clock::qpc_frequency();
        let timing_info = match &self.clock {
            Clock::PresentTiming {
                stage,
                domain_id,
                domain,
                offset_ns,
                ..
            } => {
                let target_time = aim.map_or(0, |t| {
                    monotonic_ns_to_target_time(*domain, t, *offset_ns, qpc_freq)
                });
                Some([vk::PresentTimingInfoEXT::default()
                    .present_stage_queries(*stage)
                    .time_domain_id(*domain_id)
                    .target_time(target_time)
                    .target_time_domain_present_stage(if target_time != 0 {
                        *stage
                    } else {
                        vk::PresentStageFlagsEXT::empty()
                    })])
            }
            _ => None,
        };
        let mut timings = vk::PresentTimingsInfoEXT::default();
        if let Some(t) = &timing_info {
            timings = timings.timing_infos(t);
            info = info.push(&mut timings);
        }
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFramePresent);
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if !matches!(
            self.clock,
            Clock::PresentTiming {
                monotonic: true,
                ..
            }
        ) && let Some(wp) = self.wayland_present.as_mut()
        {
            wp.request_feedback(self.present_id);
        }
        let submit_ns = rpv_core::clock::monotonic_ns();
        let result = {
            let _lock = self
                .decode_context
                .as_ref()
                .map(|c| c.lock_queue(self.queue));
            unsafe { self.swapchain_fn.queue_present(self.queue, &info) }
        };
        match result {
            Ok(false) if !self.swapchain_suboptimal => {}
            Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                let e = self.target_extent;
                self.recreate(e.width, e.height)?;
                if let Err(err) = self.ensure_subtitle_format() {
                    eprintln!("rpv: subtitle pipeline format: {err}");
                }
                return Ok(vec![]);
            }
            Err(vk::Result::ERROR_PRESENT_TIMING_QUEUE_FULL_EXT) => {
                use std::sync::atomic::{AtomicBool, Ordering};
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    eprintln!("rpv: present_timing queue full, draining reports");
                }
                let _ = self.collect();
                self.must_present = true;
                return Ok(vec![]);
            }
            Err(e) => return Err(e.into()),
        }
        self.accepted_present_id = self.present_id;
        present_profile(self.present_id, aim, self.aim_bias_ns, submit_ns);
        let mut rows = self.collect()?;
        for row in &mut rows {
            let aimed = self.aims.remove(&row.seq);
            if let Some((target, _)) = aimed {
                let late = row.actual_ns as i64 - target as i64;
                if late.abs() < 5_000_000 {
                    self.aim_bias_ns += late / 16;
                }
            }
            if row.actual_ns > 0 && row.seq > self.last_actual_seq {
                let skip_untrusted = !row.trusted_scanout
                    && {
                        #[cfg(all(unix, not(target_vendor = "apple")))]
                        {
                            self.wayland_present.is_some()
                        }
                        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
                        {
                            false
                        }
                    };
                if !skip_untrusted {
                    // Aimed presents follow their targets, not the screen's refresh.
                    if aimed.is_none()
                        && row.seq == self.last_actual_seq + 1
                        && self.last_actual_ns > 0
                    {
                        let delta = row.actual_ns.saturating_sub(self.last_actual_ns);
                        self.observed_refresh.observe(delta);
                    }
                    self.last_actual_seq = row.seq;
                    self.last_actual_ns = row.actual_ns;
                }
            }
            let stamped = self.metadata.remove(&row.seq);
            if !matches!(self.clock, Clock::Cpu) {
                let playing = stamped.is_some_and(|(.., paused)| !paused);
                // An aimed present is due one planned spacing after the previous one.
                let due = aimed.map_or(self.refresh_period_ns(), |(_, spacing)| spacing);
                self.missed.observe(row.seq, row.actual_ns, due, playing);
            }
            if let Some((pts, target, audio, paused)) = stamped {
                row.source_pts_us = pts;
                row.target_ns = target;
                row.audio_clock_ns = audio
                    + if paused {
                        0
                    } else {
                        row.actual_ns as i64 - target as i64
                    };
            }
        }
        let cutoff = self.present_id.saturating_sub(256);
        self.metadata.retain(|&id, _| id >= cutoff);
        self.aims.retain(|&id, _| id >= cutoff);
        Ok(rows)
    }

    fn cpu_ns(&self) -> u64 {
        rpv_core::clock::monotonic_ns()
    }

    fn collect(&mut self) -> Res<Vec<Row>> {
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameCollect);
        let row = |seq, actual_ns, refresh_ns, trusted_scanout| Row {
            seq,
            source_pts_us: -1,
            target_ns: 0,
            actual_ns,
            refresh_ns,
            audio_clock_ns: -1,
            trusted_scanout,
        };
        let result: Res<Option<Vec<Row>>> = match &mut self.clock {
            Clock::Cpu => {
                #[cfg(all(unix, not(target_vendor = "apple")))]
                if let Some(wp) = self.wayland_present.as_mut() {
                    let fb = wp.poll();
                    if !fb.is_empty() {
                        let out = fb
                            .into_iter()
                            .map(|f| {
                                if f.refresh_ns > 0 {
                                    self.refresh_ns = f.refresh_ns;
                                }
                                row(f.seq, f.actual_ns, f.refresh_ns, true)
                            })
                            .collect();
                        Ok(Some(out))
                    } else {
                        Ok(Some(vec![row(self.present_id, self.cpu_ns(), 0, false)]))
                    }
                } else {
                    Ok(Some(vec![row(self.present_id, self.cpu_ns(), 0, false)]))
                }
                #[cfg(windows)]
                if let Some((_, ns)) = self.win32_output_timing.poll() {
                    Ok(Some(vec![row(
                        self.present_id.saturating_sub(1),
                        ns,
                        self.refresh_ns,
                        true,
                    )]))
                } else {
                    Ok(Some(vec![row(self.present_id, self.cpu_ns(), 0, false)]))
                }
                #[cfg(not(any(all(unix, not(target_vendor = "apple")), windows)))]
                Ok(Some(vec![row(self.present_id, self.cpu_ns(), 0, false)]))
            }
            Clock::Wait2(fp) => {
                let mut fb_rows: Option<Vec<Row>> = None;
                #[cfg(all(unix, not(target_vendor = "apple")))]
                if let Some(wp) = self.wayland_present.as_mut() {
                    let fb = wp.poll();
                    if !fb.is_empty() {
                        fb_rows = Some(
                            fb.into_iter()
                                .map(|f| {
                                    if f.refresh_ns > 0 {
                                        self.refresh_ns = f.refresh_ns;
                                    }
                                    row(f.seq, f.actual_ns, f.refresh_ns, true)
                                })
                                .collect(),
                        );
                    }
                }
                #[cfg(windows)]
                if fb_rows.is_none()
                    && let Some((_, ns)) = self.win32_output_timing.poll()
                {
                    fb_rows = Some(vec![row(
                        self.present_id.saturating_sub(1),
                        ns,
                        self.refresh_ns,
                        true,
                    )]);
                }
                if let Some(rows) = fb_rows {
                    Ok(Some(rows))
                } else {
                    let prev = self.present_id - 1;
                    if prev == 0 {
                        Ok(Some(vec![]))
                    } else {
                        let wait = vk::PresentWait2InfoKHR::default()
                            .present_id(prev)
                            .timeout(100_000_000);
                        match unsafe { fp.wait_for_present2(self.sc.handle, &wait) } {
                            Ok(()) => Ok(Some(vec![row(prev, self.cpu_ns(), 0, false)])),
                            Err(vk::Result::TIMEOUT) => Ok(Some(vec![])),
                            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(None),
                            Err(e) => Err(e.into()),
                        }
                    }
                }
            }
            Clock::PresentTiming {
                fp,
                stage,
                domain_id,
                domain,
                monotonic,
                props_counter,
                domains_counter,
                calibrated,
                offset_ns,
                since_calibration,
                ..
            } => {
                // The two clocks may drift apart: calibrate again about every 1.5 s at 165 Hz.
                *since_calibration += 1;
                if *since_calibration >= 256 {
                    *since_calibration = 0;
                    if let Some(offset) = calibrated
                        .as_ref()
                        .and_then(|c| calibrate(c, self.sc.handle, *stage, (*domain, *domain_id)))
                    {
                        if offset.abs_diff(*offset_ns) > 500_000 {
                            self.last_actual_ns = 0;
                        }
                        *offset_ns = offset;
                        *monotonic = true;
                    }
                }
                let d = self.device.handle();
                let mut stages = [[vk::PresentStageTimeEXT::default(); MAX_STAGES]; TIMING_BATCH];
                let mut past: Vec<vk::PastPresentationTimingEXT> = stages
                    .iter_mut()
                    .map(|s| vk::PastPresentationTimingEXT {
                        present_stage_count: MAX_STAGES as u32,
                        p_present_stages: s.as_mut_ptr(),
                        ..Default::default()
                    })
                    .collect();
                let mut props = vk::PastPresentationTimingPropertiesEXT {
                    presentation_timing_count: TIMING_BATCH as u32,
                    p_presentation_timings: past.as_mut_ptr(),
                    ..Default::default()
                };
                let info = vk::PastPresentationTimingInfoEXT::default()
                    .flags(vk::PastPresentationTimingFlagsEXT::ALLOW_OUT_OF_ORDER_RESULTS)
                    .swapchain(self.sc.handle);
                let r = unsafe { (fp.fp().get_past_presentation_timing_ext)(d, &info, &mut props) };
                if r == vk::Result::ERROR_OUT_OF_DATE_KHR {
                    Ok(None)
                } else if r != vk::Result::SUCCESS && r != vk::Result::INCOMPLETE {
                    Err(r.into())
                } else {
                    let mut out_of_date = false;
                    if props.timing_properties_counter != *props_counter {
                        *props_counter = props.timing_properties_counter;
                        let mut tp = vk::SwapchainTimingPropertiesEXT::default();
                        let mut c = 0;
                        let tr = unsafe {
                            (fp.fp().get_swapchain_timing_properties_ext)(
                                d,
                                self.sc.handle,
                                &mut tp,
                                &mut c,
                            )
                        };
                        if tr == vk::Result::ERROR_OUT_OF_DATE_KHR {
                            out_of_date = true;
                        } else {
                            tr.result()?;
                            let old_refresh = self.refresh_ns;
                            let old_interval = self.refresh_interval_ns;
                            // Under VRR (`refreshInterval == UINT64_MAX`) the duration is the shortest
                            // refresh; 0 means unknown, and the analysis then uses the intervals.
                            self.refresh_ns = if tp.refresh_duration == u64::MAX {
                                0
                            } else {
                                tp.refresh_duration
                            };
                            self.refresh_interval_ns = tp.refresh_interval;
                            if should_reset_aim_bias(
                                old_refresh,
                                old_interval,
                                self.refresh_ns,
                                self.refresh_interval_ns,
                            ) {
                                self.aim_bias_ns = 0;
                                self.aims.clear();
                                self.last_actual_ns = 0;
                            }
                        }
                    }
                    if out_of_date {
                        Ok(None)
                    } else if should_refresh_domains(*domains_counter, props.time_domains_counter) {
                        match unsafe { Self::query_time_domain(d, fp, self.sc.handle) } {
                            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(None),
                            Err(e) => Err(e.into()),
                            Ok((new_id, new_domain, new_counter)) => {
                                *domain_id = new_id;
                                *domain = new_domain;
                                *domains_counter = new_counter;
                                let qpc_freq = rpv_core::clock::qpc_frequency();
                                let native = is_native_host_domain(new_domain, qpc_freq);
                                if native {
                                    *calibrated = None;
                                    *offset_ns = 0;
                                    *monotonic = true;
                                } else {
                                    let cal = calibrated.get_or_insert_with(|| {
                                        khr::calibrated_timestamps::Device::load(
                                            &self.instance,
                                            &self.device,
                                        )
                                    });
                                    let new_offset = calibrate(
                                        cal,
                                        self.sc.handle,
                                        *stage,
                                        (new_domain, new_id),
                                    );
                                    *offset_ns = new_offset.unwrap_or(0);
                                    *monotonic = new_offset.is_some();
                                }
                                *since_calibration = 0;
                                self.aim_bias_ns = 0;
                                self.aims.clear();
                                self.last_actual_ns = 0;
                                Ok(Some(Vec::new()))
                            }
                        }
                    } else {
                        let mut rows = Vec::new();
                        let timing_count =
                            (props.presentation_timing_count as usize).min(past.len());
                        for (t, stage_buf) in past.iter().zip(stages.iter()).take(timing_count) {
                            if t.report_complete == 0 {
                                continue;
                            }
                            if let Some(raw_time) =
                                find_present_stage_time(stage_buf, t.present_stage_count, *stage)
                            {
                                // 0: the image never reached the screen.
                                let monotonic_ns = match raw_time {
                                    0 => 0,
                                    t => present_time_to_monotonic_ns(
                                        *domain,
                                        t,
                                        *offset_ns,
                                        rpv_core::clock::qpc_frequency(),
                                    ),
                                };
                                rows.push(row(
                                    t.present_id,
                                    monotonic_ns,
                                    self.refresh_ns,
                                    *monotonic && monotonic_ns > 0,
                                ));
                            }
                        }
                        Ok(Some(rows))
                    }
                }
            }
        };
        match result? {
            Some(rows) => Ok(rows),
            None => {
                let e = self.target_extent;
                self.recreate(e.width, e.height)?;
                if let Err(err) = self.ensure_subtitle_format() {
                    eprintln!("rpv: subtitle pipeline format: {err}");
                }
                self.must_present = true;
                Ok(vec![])
            }
        }
    }
}

fn present_timing_allowed(no_present_timing: bool) -> bool {
    !no_present_timing
}

fn should_refresh_domains(prev: u64, next: u64) -> bool {
    prev != next
}

fn should_reset_aim_bias(
    old_refresh: u64,
    old_interval: u64,
    new_refresh: u64,
    new_interval: u64,
) -> bool {
    old_refresh != new_refresh || old_interval != new_interval
}

pub(super) fn is_vk_oom_result(err: vk::Result) -> bool {
    matches!(
        err,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
    )
}

pub(super) fn is_vk_oom(err: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(r) = err.downcast_ref::<vk::Result>() {
        return is_vk_oom_result(*r);
    }
    if let Some(e) = err.downcast_ref::<rpv_image_vk::Error>() {
        return matches!(e, rpv_image_vk::Error::Vulkan(r) if is_vk_oom_result(*r));
    }
    err.source().is_some_and(is_vk_oom)
}

#[cfg(test)]
pub(super) fn retry_with_shed<T, E>(
    shed: impl FnOnce() -> bool,
    is_oom: impl Fn(&E) -> bool,
    mut op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    match op() {
        Ok(v) => Ok(v),
        Err(e) if is_oom(&e) && shed() => op(),
        Err(e) => Err(e),
    }
}

impl Gpu {
    #[allow(dead_code)]
    pub fn osd_degraded_frames(&self) -> u64 {
        self.osd_degraded_frames
    }

    pub(super) fn retry_after_shed<T>(&mut self, mut op: impl FnMut(&Self) -> Res<T>) -> Res<T> {
        match op(self) {
            Ok(v) => Ok(v),
            Err(e) if is_vk_oom(&*e) && self.shed_optional_vram() => op(self),
            Err(e) => Err(e),
        }
    }

    /// Releases optional VRAM caches (RIFE, restoration networks, quality graph) after draining
    /// GPU work so critical swapchain/video allocations can retry once on OOM.
    pub(super) fn shed_optional_vram(&mut self) -> bool {
        let _ = self.wait_all_fences();
        let _ = self.wait_idle();
        let mut freed = false;
        freed |= self.pending_2x.take().is_some();
        freed |= self.quality_neural.shared_rife.is_some();
        freed |= self.camera_rife_ready();
        self.camera_rife_reset();
        freed |= self.quality_neural.slices.is_some();
        self.quality_neural.destroy_slices(&self.device, self.pool);
        freed |= self.quality_neural.plans.take().is_some();
        freed |= self.quality_neural.prepared.take().is_some();
        freed |= self.quality_neural.nn_bank.take().is_some();
        freed |= self.quality.take().is_some();
        if let Some(mut d) = self.deinterlacer.take() {
            d.destroy(&self.device);
            freed = true;
        }
        self.last_comb_result = None;
        if freed {
            self.overlay_dirty = true;
        }
        freed
    }

    pub fn reset_deinterlacer(&mut self) {
        if let Some(d) = self.deinterlacer.as_mut() {
            d.cancel_pending_comb();
        }
        self.last_comb_result = None;
    }

    pub fn take_comb_result(&mut self) -> Option<rpv::deinterlace::CombScore> {
        self.last_comb_result.take()
    }

    pub(super) fn collect_deint_slot(&mut self, slot: usize) {
        if let Some(d) = self.deinterlacer.as_mut() {
            d.clear_retained(slot);
            if let Some(score) = d.collect_comb(slot) {
                self.last_comb_result = Some(score);
            }
        }
    }

    fn ensure_deinterlacer(&mut self) -> Res<&mut deinterlace::Deinterlacer> {
        if self.deinterlacer.is_none() {
            let cache = self
                .pipeline_cache
                .read()
                .map(|c| *c)
                .unwrap_or(vk::PipelineCache::null());
            let d = deinterlace::Deinterlacer::new(&self.device, cache, &|bits, flags| {
                self.memory_type(bits, flags)
            })?;
            self.deinterlacer = Some(d);
        }
        Ok(self.deinterlacer.as_mut().unwrap())
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // The plan worker uses the device and the queue: it ends first.
        self.quality_neural.finish();
        unsafe {
            let idle = {
                let _locks = self.decode_context.as_ref().map(|c| c.lock_all_queues());
                self.device.device_wait_idle()
            };
            if idle.is_err() {
                self.sc.abandon();
                std::mem::forget(self.osd.take());
                std::mem::forget(self.subtitles.take());
                std::mem::forget(self.video.take());
                std::mem::forget(self.quality.take());
                std::mem::forget(self.deinterlacer.take());
                std::mem::forget(self.pending_2x.take());
                std::mem::forget(self.quality_neural.plans.take());
                // RIFE, its passes, the dump copies and the frames it leases.
                std::mem::forget(self.quality_neural.shared_rife.take());
                std::mem::forget(self.quality_neural.prepared.take());
                std::mem::forget(self.quality_neural.slices.take());
                std::mem::forget(self.profile.take());
                std::mem::forget(std::mem::take(&mut self.quality_neural.camera_rife));
                std::mem::forget(self.quality_neural.nn_bank.take());
                std::mem::forget(std::mem::take(&mut self.quality_neural.shader_cache));
                std::mem::forget(self.quality_neural.quality_shader_job.take());
                std::mem::forget(std::mem::take(&mut self.quality_neural.stale_shader_jobs));
                std::mem::forget(self.decode_context.take());
                return;
            }
            self.subtitles.take();
            self.destroy_osd();
            if let Some(profile) = self.profile.take() {
                profile.destroy(&self.device);
            }
            self.destroy_video();
            self.quality.take();
            if let Some(mut d) = self.deinterlacer.take() {
                d.destroy(&self.device);
            }
            self.pending_2x.take();
            self.quality_neural.prepared.take();
            self.quality_neural.plans.take();
            self.quality_neural.destroy_slices(&self.device, self.pool);
            self.quality_neural.shader_cache.clear();
            self.quality_neural.nn_bank.take();
            self.sc.release();
            for (&s, &f) in self.acquired.iter().zip(&self.fences) {
                self.device.destroy_semaphore(s, None);
                self.device.destroy_fence(f, None);
            }
            self.device.destroy_command_pool(self.pool, None);
            self.save_pipeline_cache();
            rpv::pipeline_cache::destroy(&self.device, &self.pipeline_cache);
            if self.decode_context.is_none() {
                self.device.destroy_device(None);
            }
            self.surface_fn.destroy_surface(self.surface, None);
            if self.decode_context.is_none() {
                self.instance.destroy_instance(None);
            }
        }
    }
}

const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

fn preferred_host_time_domain() -> vk::TimeDomainKHR {
    #[cfg(windows)]
    {
        vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER
    }
    #[cfg(not(windows))]
    {
        vk::TimeDomainKHR::CLOCK_MONOTONIC
    }
}

fn is_native_host_domain(domain: vk::TimeDomainKHR, qpc_freq: Option<i64>) -> bool {
    if domain == vk::TimeDomainKHR::CLOCK_MONOTONIC {
        cfg!(not(windows))
    } else if domain == vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER {
        qpc_freq.is_some_and(|f| f > 0)
    } else {
        false
    }
}

fn present_time_to_monotonic_ns(
    domain: vk::TimeDomainKHR,
    raw_time: u64,
    offset_ns: i64,
    qpc_freq: Option<i64>,
) -> u64 {
    if domain == vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER
        && let Some(freq) = qpc_freq
    {
        return rpv_core::clock::qpc_to_ns(raw_time as i64, freq);
    }
    raw_time.saturating_add_signed(-offset_ns)
}

fn monotonic_ns_to_target_time(
    domain: vk::TimeDomainKHR,
    target_ns: u64,
    offset_ns: i64,
    qpc_freq: Option<i64>,
) -> u64 {
    if domain == vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER
        && let Some(freq) = qpc_freq
    {
        return rpv_core::clock::ns_to_qpc(target_ns, freq);
    }
    target_ns.saturating_add_signed(offset_ns)
}

fn calibration_offset_ns(
    stage_ns: u64,
    host_raw: u64,
    host_domain: vk::TimeDomainKHR,
    qpc_freq: Option<i64>,
) -> Option<i64> {
    let host_ns = if host_domain == vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER {
        let freq = qpc_freq.filter(|&f| f > 0)?;
        rpv_core::clock::qpc_to_ns(host_raw as i64, freq)
    } else {
        host_raw
    };
    Some(stage_ns as i64 - host_ns as i64)
}

/// Present-stage clock minus host monotonic clock (`CLOCK_MONOTONIC` on Unix,
/// `QUERY_PERFORMANCE_COUNTER` converted to ns on Windows), read together by the driver.
fn calibrate(
    fp: &khr::calibrated_timestamps::Device,
    swapchain: vk::SwapchainKHR,
    stage: vk::PresentStageFlagsEXT,
    (domain, domain_id): (vk::TimeDomainKHR, u64),
) -> Option<i64> {
    let mut local = vk::SwapchainCalibratedTimestampInfoEXT::default()
        .swapchain(swapchain)
        .present_stage(stage)
        .time_domain_id(domain_id);
    let mut clock = vk::CalibratedTimestampInfoKHR::default().time_domain(domain);
    // Swapchain clocks name their swapchain; device and host clocks stand alone.
    if matches!(
        domain,
        vk::TimeDomainKHR::PRESENT_STAGE_LOCAL_EXT | vk::TimeDomainKHR::SWAPCHAIN_LOCAL_EXT
    ) {
        clock = clock.push(&mut local);
    }
    let host_domain = preferred_host_time_domain();
    let info = [
        clock,
        vk::CalibratedTimestampInfoKHR::default().time_domain(host_domain),
    ];
    let (times, _deviation) = unsafe { fp.get_calibrated_timestamps(&info) }.ok()?;
    calibration_offset_ns(
        times[0],
        times[1],
        host_domain,
        rpv_core::clock::qpc_frequency(),
    )
}

fn color(v: f32) -> vk::ClearValue {
    vk::ClearValue {
        color: vk::ClearColorValue {
            float32: [v, v, v, 1.0],
        },
    }
}

type Sync = (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2);

unsafe fn barrier(
    device: &ash::Device,
    cb: vk::CommandBuffer,
    image: vk::Image,
    src: Sync,
    dst: Sync,
) {
    let b = [vk::ImageMemoryBarrier2::default()
        .old_layout(src.0)
        .src_stage_mask(src.1)
        .src_access_mask(src.2)
        .new_layout(dst.0)
        .dst_stage_mask(dst.1)
        .dst_access_mask(dst.2)
        .image(image)
        .subresource_range(COLOR_RANGE)];
    unsafe {
        device.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().image_memory_barriers(&b))
    };
}

fn pick_device(
    instance: &ash::Instance,
    surface_fn: &khr::surface::Instance,
    surface: vk::SurfaceKHR,
    gpu_override: Option<&str>,
) -> Res<(vk::PhysicalDevice, u32)> {
    let want_idx = gpu_override.and_then(|s| s.trim().parse::<usize>().ok());
    let want_name = gpu_override
        .map(str::trim)
        .filter(|s| !s.is_empty() && want_idx.is_none())
        .map(str::to_ascii_lowercase);
    let mut best = None;
    for (idx, pdev) in unsafe { instance.enumerate_physical_devices()? }
        .into_iter()
        .enumerate()
    {
        let props = unsafe { instance.get_physical_device_properties(pdev) };
        if props.api_version < vk::API_VERSION_1_3 {
            continue;
        }
        let dev_name = props
            .device_name_as_c_str()
            .unwrap_or(c"")
            .to_string_lossy()
            .to_ascii_lowercase();
        let explicit_match = match (want_idx, want_name.as_deref()) {
            (Some(target), _) => idx == target,
            (None, Some(substr)) => dev_name.contains(substr),
            (None, None) => false,
        };
        if gpu_override.is_some() && !explicit_match {
            continue;
        }
        let is_software = props.device_type == vk::PhysicalDeviceType::CPU
            || dev_name.contains("llvmpipe")
            || dev_name.contains("lavapipe")
            || dev_name.contains("swiftshader");
        // Never fall back silently to a software rasterizer unless explicitly requested.
        if is_software && gpu_override.is_none() {
            continue;
        }
        let mut q12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut q13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut feats = vk::PhysicalDeviceFeatures2::default()
            .push(&mut q13)
            .push(&mut q12);
        unsafe { instance.get_physical_device_features2(pdev, &mut feats) };
        if q13.dynamic_rendering == 0 || q13.synchronization2 == 0 || q12.timeline_semaphore == 0 {
            continue;
        }
        let families = unsafe { instance.get_physical_device_queue_family_properties(pdev) };
        let family = (0..families.len() as u32).find(|&i| {
            families[i as usize]
                .queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                && unsafe {
                    surface_fn
                        .get_physical_device_surface_support(pdev, i, surface)
                        .unwrap_or(false)
                }
        });
        let Some(family) = family else { continue };
        let score = match props.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 3,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
            vk::PhysicalDeviceType::CPU => 0,
            _ => 1,
        };
        if best.as_ref().is_none_or(|&(s, _, _)| score > s) {
            best = Some((score, pdev, family));
        }
    }
    best.map(|(_, p, f)| (p, f)).ok_or_else(|| {
        match gpu_override {
            Some(sel) => format!(
                "no Vulkan 1.3 GPU matching '{sel}' supports dynamic rendering, synchronization2, timeline semaphores, and this window"
            )
            .into(),
            None => "no hardware Vulkan 1.3 GPU supports dynamic rendering, synchronization2, timeline semaphores, and this window"
                .into(),
        }
    })
}

unsafe fn create_surface(
    entry: &ash::Entry,
    instance: &ash::Instance,
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> Res<vk::SurfaceKHR> {
    unsafe {
        Ok(match (display, window) {
            // Wayland/X11 branches are compiled only on Unix; on Windows the Win32 arm below is
            // the only native path and the Unix loaders are a documented no-op (absent).
            #[cfg(unix)]
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                khr::wayland_surface::Instance::load(entry, instance).create_wayland_surface(
                    &vk::WaylandSurfaceCreateInfoKHR::default()
                        .display(d.display.as_ptr())
                        .surface(w.surface.as_ptr()),
                    None,
                )?
            }
            #[cfg(unix)]
            (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => {
                let dpy = d.display.ok_or("Xlib sem display")?.as_ptr();
                khr::xlib_surface::Instance::load(entry, instance).create_xlib_surface(
                    &vk::XlibSurfaceCreateInfoKHR::default()
                        .dpy(dpy.cast())
                        .window(w.window),
                    None,
                )?
            }
            #[cfg(unix)]
            (RawDisplayHandle::Xcb(d), RawWindowHandle::Xcb(w)) => {
                let conn = d.connection.ok_or("XCB sem conexão")?.as_ptr();
                khr::xcb_surface::Instance::load(entry, instance).create_xcb_surface(
                    &vk::XcbSurfaceCreateInfoKHR::default()
                        .connection(conn)
                        .window(w.window.get()),
                    None,
                )?
            }
            (RawDisplayHandle::Windows(_), RawWindowHandle::Win32(w)) => {
                khr::win32_surface::Instance::load(entry, instance).create_win32_surface(
                    &vk::Win32SurfaceCreateInfoKHR::default()
                        .hinstance(w.hinstance.map_or(0, |h| h.get()))
                        .hwnd(w.hwnd.get()),
                    None,
                )?
            }
            (d, w) => {
                return Err(format!("combinação de janela não suportada: {d:?} / {w:?}").into());
            }
        })
    }
}

fn find_present_stage_time(
    stage_buf: &[vk::PresentStageTimeEXT],
    reported_count: u32,
    wanted: vk::PresentStageFlagsEXT,
) -> Option<u64> {
    let stage_count = (reported_count as usize).min(stage_buf.len());
    stage_buf[..stage_count]
        .iter()
        .find(|s| s.stage == wanted)
        .map(|s| s.time)
}

fn pick_composite_alpha(supported: vk::CompositeAlphaFlagsKHR) -> vk::CompositeAlphaFlagsKHR {
    for mode in [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::INHERIT,
    ] {
        if supported.contains(mode) {
            return mode;
        }
    }
    vk::CompositeAlphaFlagsKHR::OPAQUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_alpha_falls_back_to_supported_surface_flag() {
        assert_eq!(
            pick_composite_alpha(
                vk::CompositeAlphaFlagsKHR::OPAQUE | vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
            ),
            vk::CompositeAlphaFlagsKHR::OPAQUE
        );
        assert_eq!(
            pick_composite_alpha(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED),
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
        );
        assert_eq!(
            pick_composite_alpha(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED),
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED
        );
        assert_eq!(
            pick_composite_alpha(vk::CompositeAlphaFlagsKHR::INHERIT),
            vk::CompositeAlphaFlagsKHR::INHERIT
        );
        assert_eq!(
            pick_composite_alpha(vk::CompositeAlphaFlagsKHR::empty()),
            vk::CompositeAlphaFlagsKHR::OPAQUE
        );
    }

    #[test]
    fn qpc_domain_and_calibration_convert_between_ticks_and_monotonic_ns() {
        let freq = Some(10_000_000_i64); // 10 MHz -> 100 ns/tick
        assert!(is_native_host_domain(
            vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER,
            freq
        ));
        assert!(!is_native_host_domain(
            vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER,
            None
        ));

        // Direct QPC domain converts raw ticks <-> monotonic ns without extra offset.
        let ns = present_time_to_monotonic_ns(
            vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER,
            25_000_000,
            0,
            freq,
        );
        assert_eq!(ns, 2_500_000_000);
        assert_eq!(
            monotonic_ns_to_target_time(vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER, ns, 0, freq),
            25_000_000
        );

        // Local swapchain domain (ns) calibrated against Windows QPC ticks.
        let offset = calibration_offset_ns(
            5_000_000_000,
            25_000_000,
            vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER,
            freq,
        )
        .unwrap();
        assert_eq!(offset, 2_500_000_000);
        assert_eq!(
            present_time_to_monotonic_ns(
                vk::TimeDomainKHR::PRESENT_STAGE_LOCAL_EXT,
                5_016_666_000,
                offset,
                freq
            ),
            2_516_666_000
        );
        assert_eq!(
            monotonic_ns_to_target_time(
                vk::TimeDomainKHR::PRESENT_STAGE_LOCAL_EXT,
                2_516_666_000,
                offset,
                freq
            ),
            5_016_666_000
        );
    }

    #[test]
    fn find_present_stage_time_clamps_driver_stage_count() {
        let mut buf = [vk::PresentStageTimeEXT::default(); MAX_STAGES];
        buf[0].stage = vk::PresentStageFlagsEXT::QUEUE_OPERATIONS_END;
        buf[0].time = 10;
        buf[1].stage = vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_VISIBLE;
        buf[1].time = 42_000;

        assert_eq!(
            find_present_stage_time(&buf, 0, vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_VISIBLE),
            None
        );
        assert_eq!(
            find_present_stage_time(&buf, 1, vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_VISIBLE),
            None
        );
        assert_eq!(
            find_present_stage_time(
                &buf,
                u32::MAX,
                vk::PresentStageFlagsEXT::IMAGE_FIRST_PIXEL_VISIBLE
            ),
            Some(42_000)
        );
    }

    #[test]
    fn oom_classifier_and_retry_with_shed_distinguish_oom_from_device_lost() {
        let dev_oom: Box<dyn std::error::Error + 'static> =
            Box::new(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        let host_oom: Box<dyn std::error::Error + 'static> =
            Box::new(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        let lost: Box<dyn std::error::Error + 'static> = Box::new(vk::Result::ERROR_DEVICE_LOST);
        let img_oom: Box<dyn std::error::Error + 'static> = Box::new(rpv_image_vk::Error::Vulkan(
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
        ));
        assert!(is_vk_oom(&*dev_oom));
        assert!(is_vk_oom(&*host_oom));
        assert!(is_vk_oom(&*img_oom));
        assert!(!is_vk_oom(&*lost));

        let mut calls = 0u32;
        let mut shed_calls = 0u32;
        let recovered = retry_with_shed(
            || {
                shed_calls += 1;
                true
            },
            |err| is_vk_oom_result(*err),
            || {
                calls += 1;
                if calls == 1 {
                    Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
                } else {
                    Ok(42)
                }
            },
        );
        assert_eq!(recovered, Ok(42));
        assert_eq!(calls, 2);
        assert_eq!(shed_calls, 1);

        let mut lost_shed = 0u32;
        let fatal = retry_with_shed(
            || {
                lost_shed += 1;
                true
            },
            |err| is_vk_oom_result(*err),
            || Err::<u32, _>(vk::Result::ERROR_DEVICE_LOST),
        );
        assert_eq!(fatal, Err(vk::Result::ERROR_DEVICE_LOST));
        assert_eq!(lost_shed, 0);
    }

    #[test]
    fn present_timing_default_and_calibration_reset_guards() {
        assert!(present_timing_allowed(false));
        assert!(!present_timing_allowed(true));
        assert!(!should_refresh_domains(3, 3));
        assert!(should_refresh_domains(3, 4));
        assert!(!should_reset_aim_bias(
            6_060_606, 6_060_606, 6_060_606, 6_060_606
        ));
        assert!(should_reset_aim_bias(
            6_060_606, 6_060_606, 16_666_667, 16_666_667
        ));
        assert!(should_reset_aim_bias(
            6_060_606,
            6_060_606,
            6_060_606,
            u64::MAX
        ));
    }
}
