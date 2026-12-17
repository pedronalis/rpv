//! Windowless Vulkan image kernels. Standalone execution requires a guarded lease.
mod engine;
pub mod graph;
mod image;
mod jobs;
mod native_proof;
pub mod production;
pub mod production_proof;
mod transfer_table;
pub use image::Precision;
mod permit;
use ash::vk;
use ash::vk::TaggedStructure;
pub use engine::Engine;
pub use jobs::{Job, Plane};
pub use permit::Permit;
use std::{
    ffi::CStr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Debug)]
pub enum Error {
    Guard(String),
    Invalid(&'static str),
    Vulkan(vk::Result),
    Io(std::io::Error),
    Json(serde_json::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
impl From<vk::Result> for Error {
    fn from(e: vk::Result) -> Self {
        Self::Vulkan(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn decompress_spv_bytes(compressed: &[u8]) -> Result<Vec<u8>> {
    let bytes = miniz_oxide::inflate::decompress_to_vec(compressed)
        .map_err(|_| Error::Invalid("invalid shader stream"))?;
    if bytes.len() < 20 || bytes.len() % 4 != 0 || bytes[..4] != 0x0723_0203u32.to_le_bytes() {
        return Err(Error::Invalid("invalid shader SPIR-V header"));
    }
    Ok(bytes)
}

pub(crate) fn decompress_spv(compressed: &[u8]) -> Result<Vec<u32>> {
    let bytes = decompress_spv_bytes(compressed)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect())
}

pub fn patch_storage_format_rgba16f(words: &mut [u32]) -> usize {
    let mut patched = 0;
    let mut at = 5;
    while at < words.len() {
        let wc = (words[at] >> 16) as usize;
        if wc == 0 || at + wc > words.len() {
            break;
        }
        // OpTypeImage = 25: [hdr, id, sampled_ty, dim, depth, arrayed, ms, sampled, img_fmt, ...]
        if (words[at] & 0xffff) == 25 && wc >= 9 && words[at + 7] == 2 && words[at + 8] == 1 {
            words[at + 8] = 2; // ImageFormat::Rgba16f
            patched += 1;
        }
        at += wc;
    }
    patched
}

/// Rewrites `Rgba8` storage image declarations (format `4`) to `Rgba16` (`10`) and ensures
/// `OpCapability StorageImageExtendedFormats` (`49`) is present so one compiled SPIR-V module
/// serves both 8-bit and >8-bit output targets.
pub fn patch_storage_format_rgba16(words: &mut Vec<u32>) -> usize {
    let mut patched = 0;
    let mut has_ext_formats = false;
    let mut cap_insert = None;
    let mut at = 5;
    while at < words.len() {
        let wc = (words[at] >> 16) as usize;
        if wc == 0 || at + wc > words.len() {
            break;
        }
        let op = words[at] & 0xffff;
        if op == 17 {
            if wc >= 2 && words[at + 1] == 49 {
                has_ext_formats = true;
            }
        } else if cap_insert.is_none() {
            cap_insert = Some(at);
        }
        // OpTypeImage = 25: img_fmt 4 = Rgba8 -> 10 = Rgba16.
        if op == 25 && wc >= 9 && words[at + 7] == 2 && words[at + 8] == 4 {
            words[at + 8] = 10;
            patched += 1;
        }
        at += wc;
    }
    if patched > 0 && !has_ext_formats {
        let pos = cap_insert.unwrap_or(words.len());
        words.splice(pos..pos, [(2 << 16) | 17, 49]);
    }
    patched
}

pub struct Context {
    _entry: ash::Entry,
    pub(crate) instance: ash::Instance,
    pub(crate) physical: vk::PhysicalDevice,
    pub(crate) device: Option<ash::Device>,
    pub(crate) family: u32,
    pub(crate) fma32_enabled: bool,
    pub(crate) pipeline_creation_cache_control: bool,
    debug: ash::ext::debug_utils::Instance,
    messenger: vk::DebugUtilsMessengerEXT,
    errors: Arc<AtomicUsize>,
    permit: Permit,
    pub(crate) queue_lock: std::sync::Mutex<()>,
}
impl Context {
    pub fn new(permit: Permit) -> Result<Arc<Self>> {
        Self::new_options(permit, true)
    }
    /// Force the portable shader path for guarded negative-control proofs.
    pub fn new_without_fma(permit: Permit) -> Result<Arc<Self>> {
        Self::new_options(permit, false)
    }
    fn new_options(permit: Permit, allow_fma: bool) -> Result<Arc<Self>> {
        permit.check()?;
        let entry = unsafe { ash::Entry::load() }.map_err(|e| Error::Guard(e.to_string()))?;
        let layers = unsafe { entry.enumerate_instance_layer_properties() }?;
        if !layers.iter().any(|p| {
            p.layer_name_as_c_str()
                .is_ok_and(|s| s == c"VK_LAYER_KHRONOS_validation")
        }) {
            return Err(Error::Invalid("validation layer required"));
        }
        let app = vk::ApplicationInfo::default()
            .application_name(c"rpv-image-offscreen")
            .api_version(vk::API_VERSION_1_3);
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_layer_names(&[c"VK_LAYER_KHRONOS_validation".as_ptr()])
                    .enabled_extension_names(&[ash::ext::debug_utils::NAME.as_ptr()]),
                None,
            )
        }?;
        let debug = ash::ext::debug_utils::Instance::load(&entry, &instance);
        let mut ctx = Self {
            _entry: entry,
            instance,
            physical: vk::PhysicalDevice::null(),
            device: None,
            family: 0,
            fma32_enabled: false,
            pipeline_creation_cache_control: false,
            debug,
            messenger: vk::DebugUtilsMessengerEXT::null(),
            errors: Arc::new(AtomicUsize::new(0)),
            permit,
            queue_lock: std::sync::Mutex::new(()),
        };
        let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
            .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
            .message_type(
                vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                    | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                    | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
            )
            .pfn_user_callback(Some(validation))
            .user_data(Arc::as_ptr(&ctx.errors) as *mut std::ffi::c_void);
        ctx.messenger = unsafe { ctx.debug.create_debug_utils_messenger(&info, None) }?;
        let mut devices = unsafe { ctx.instance.enumerate_physical_devices() }?;
        devices.sort_by_key(|&p| unsafe { ctx.instance.get_physical_device_properties(p) }.device_type != vk::PhysicalDeviceType::DISCRETE_GPU);
        for physical in devices {
            if unsafe { ctx.instance.get_physical_device_properties(physical) }.device_type
                == vk::PhysicalDeviceType::CPU
            {
                continue;
            }
            let families = unsafe {
                ctx.instance
                    .get_physical_device_queue_family_properties(physical)
            };
            if let Some(family) = families
                .iter()
                .position(|f| f.queue_count > 0 && f.queue_flags.contains(vk::QueueFlags::COMPUTE))
            {
                ctx.physical = physical;
                ctx.family = family as u32;
                break;
            }
        }
        if ctx.physical == vk::PhysicalDevice::null() {
            return Err(Error::Invalid("no compute queue"));
        }
        let supported = unsafe { ctx.instance.get_physical_device_features(ctx.physical) };
        let features = vk::PhysicalDeviceFeatures::default().shader_storage_image_extended_formats(
            supported.shader_storage_image_extended_formats != 0,
        );
        let priority = [1.0];
        let queue = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(ctx.family)
            .queue_priorities(&priority);
        let mut supported13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut feature_query = vk::PhysicalDeviceFeatures2::default().push(&mut supported13);
        unsafe {
            ctx.instance
                .get_physical_device_features2(ctx.physical, &mut feature_query);
        }
        if supported13.synchronization2 == 0 {
            return Err(Error::Invalid("synchronization2 required"));
        }
        let advertised = allow_fma
            && unsafe {
                ctx.instance
                    .enumerate_device_extension_properties(ctx.physical)?
            }
            .iter()
            .any(|p| p.extension_name_as_c_str().ok() == Some(ash::khr::shader_fma::NAME));
        let mut fma = vk::PhysicalDeviceShaderFmaFeaturesKHR::default();
        if advertised {
            let mut query = vk::PhysicalDeviceFeatures2::default().push(&mut fma);
            unsafe {
                ctx.instance
                    .get_physical_device_features2(ctx.physical, &mut query);
            }
        }
        let mut controls = vk::PhysicalDeviceFloatControlsProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push(&mut controls);
        unsafe {
            ctx.instance
                .get_physical_device_properties2(ctx.physical, &mut properties);
        }
        ctx.fma32_enabled = advertised
            && fma.shader_fma_float32 != 0
            && controls.shader_rounding_mode_rte_float32 != 0;
        ctx.pipeline_creation_cache_control = supported13.pipeline_creation_cache_control != 0;
        let extensions = if ctx.fma32_enabled {
            vec![ash::khr::shader_fma::NAME.as_ptr()]
        } else {
            vec![]
        };
        let mut enabled13 = vk::PhysicalDeviceVulkan13Features::default()
            .synchronization2(true)
            .pipeline_creation_cache_control(ctx.pipeline_creation_cache_control);
        let mut enabled_fma =
            vk::PhysicalDeviceShaderFmaFeaturesKHR::default().shader_fma_float32(true);
        let queues = [queue];
        let mut device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_features(&features)
            .enabled_extension_names(&extensions)
            .push(&mut enabled13);
        if ctx.fma32_enabled {
            device_info = device_info.push(&mut enabled_fma);
        }
        ctx.device = Some(unsafe { ctx.instance.create_device(ctx.physical, &device_info, None) }?);
        ctx.check()?;
        Ok(Arc::new(ctx))
    }
    /// The optional extension/float32 feature was enabled on this exact device.
    pub fn shader_fma_enabled(&self) -> bool {
        self.fma32_enabled
    }
    pub(crate) fn dev(&self) -> &ash::Device {
        self.device.as_ref().expect("initialized device")
    }
    pub fn check(&self) -> Result<()> {
        self.permit.check()?;
        if self.errors.load(Ordering::SeqCst) > 0 {
            return Err(Error::Invalid("Vulkan validation error"));
        }
        Ok(())
    }
    pub fn capabilities(&self) -> Result<serde_json::Value> {
        self.check()?;
        let p = unsafe { self.instance.get_physical_device_properties(self.physical) };
        let features = unsafe { self.instance.get_physical_device_features(self.physical) };
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push(&mut driver);
        unsafe {
            self.instance
                .get_physical_device_properties2(self.physical, &mut properties)
        };
        let advertised = unsafe {
            self.instance
                .enumerate_device_extension_properties(self.physical)?
        }
        .iter()
        .any(|p| p.extension_name_as_c_str().ok() == Some(ash::khr::shader_fma::NAME));
        let mut fma = vk::PhysicalDeviceShaderFmaFeaturesKHR::default();
        if advertised {
            let mut query = vk::PhysicalDeviceFeatures2::default().push(&mut fma);
            unsafe {
                self.instance
                    .get_physical_device_features2(self.physical, &mut query);
            }
        }
        let mut controls = vk::PhysicalDeviceFloatControlsProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push(&mut controls);
        unsafe {
            self.instance
                .get_physical_device_properties2(self.physical, &mut properties);
        }
        let required = vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::STORAGE_IMAGE
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
            | vk::FormatFeatureFlags::TRANSFER_SRC
            | vk::FormatFeatureFlags::TRANSFER_DST;
        let formats:Vec<_>=[vk::Format::R16G16B16A16_SFLOAT,vk::Format::R32G32B32A32_SFLOAT].into_iter().map(|f|{
            let props=unsafe{self.instance.get_physical_device_format_properties(self.physical,f)};
            let usage=vk::ImageUsageFlags::STORAGE|vk::ImageUsageFlags::SAMPLED|vk::ImageUsageFlags::COLOR_ATTACHMENT|vk::ImageUsageFlags::TRANSFER_SRC|vk::ImageUsageFlags::TRANSFER_DST;
            let image=unsafe{self.instance.get_physical_device_image_format_properties(self.physical,f,vk::ImageType::TYPE_2D,vk::ImageTiling::OPTIMAL,usage,vk::ImageCreateFlags::empty())};
            serde_json::json!({"format":format!("{f:?}"),"code":f.as_raw(),"optimal_features":props.optimal_tiling_features.as_raw(),"required_features":required.as_raw(),"features_usable":props.optimal_tiling_features.contains(required),"image_usable":image.is_ok(),"max_extent":image.ok().map(|i|[i.max_extent.width,i.max_extent.height]),"linear_filter":props.optimal_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR)})
        }).collect();
        Ok(
            serde_json::json!({"device":unsafe{CStr::from_ptr(p.device_name.as_ptr())}.to_string_lossy(),"vendor_id":p.vendor_id,"device_id":p.device_id,"driver_version_raw":p.driver_version,"driver_info":driver.driver_info_as_c_str().map(|s|s.to_string_lossy().into_owned()).unwrap_or_default(),"api_version":p.api_version,"compute_family":self.family,"timestamp_period_ns":p.limits.timestamp_period,"storage_image_extended_formats":features.shader_storage_image_extended_formats!=0,"max_storage_buffer_range":p.limits.max_storage_buffer_range,"max_image_dimension_2d":p.limits.max_image_dimension2_d,"formats":formats,"validation_errors":self.errors.load(Ordering::SeqCst),"shader_fma":{"extension":advertised,"float32":fma.shader_fma_float32!=0,"enabled":self.fma32_enabled,"rte32":controls.shader_rounding_mode_rte_float32!=0},"window_created":false,"surface_created":false,"presentation_proven":false}),
        )
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            if let Some(d) = self.device.take() {
                let _ = engine::finish_wait(d.device_wait_idle(), || d.device_wait_idle());
                d.destroy_device(None);
            }
            if self.messenger != vk::DebugUtilsMessengerEXT::null() {
                self.debug
                    .destroy_debug_utils_messenger(self.messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}
unsafe extern "system" fn validation(
    _: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut std::ffi::c_void,
) -> vk::Bool32 {
    unsafe {
        (*(user as *const AtomicUsize)).fetch_add(1, Ordering::SeqCst);
        eprintln!(
            "Vulkan validation error: {}",
            CStr::from_ptr((*data).p_message).to_string_lossy()
        );
    }
    vk::FALSE
}

#[cfg(test)]
#[path = "../shader_source.rs"]
mod shader_source;

#[cfg(test)]
mod spirv_patch_tests {
    use super::*;

    #[test]
    fn patch_storage_format_rgba16_matches_native_rgba16_encode_spirv() {
        let mut words = decompress_spv(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-encode-8.spv.z"
        )))
        .unwrap();
        let want = decompress_spv(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-encode-16.spv.z"
        )))
        .unwrap();
        assert_eq!(patch_storage_format_rgba16(&mut words), 1);
        assert_eq!(words, want);
    }
}
