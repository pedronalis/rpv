//! Optional fail-fast validation for monitored developer runs.

pub(crate) struct Validation {
    api: ash::ext::debug_utils::Instance,
    handle: ash::vk::DebugUtilsMessengerEXT,
}
impl Validation {
    pub(crate) fn new(
        entry: &ash::Entry,
        instance: &ash::Instance,
    ) -> rpv_core::Result<Option<Self>> {
        if std::env::var_os("RPV_VKVIDEO_VALIDATION").is_none() {
            return Ok(None);
        }
        let api = ash::ext::debug_utils::Instance::load(entry, instance);
        let info = ash::vk::DebugUtilsMessengerCreateInfoEXT::default()
            .message_severity(ash::vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
            .message_type(
                ash::vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                    | ash::vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                    | ash::vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
            )
            .pfn_user_callback(Some(validation_error));
        let handle =
            unsafe { api.create_debug_utils_messenger(&info, None) }.map_err(crate::vk_error)?;
        Ok(Some(Self { api, handle }))
    }
}
impl Drop for Validation {
    fn drop(&mut self) {
        unsafe {
            self.api.destroy_debug_utils_messenger(self.handle, None);
        }
    }
}
unsafe extern "system" fn validation_error(
    _severity: ash::vk::DebugUtilsMessageSeverityFlagsEXT,
    _kind: ash::vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const ash::vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _user: *mut std::ffi::c_void,
) -> ash::vk::Bool32 {
    eprintln!(
        "Vulkan validation error before further GPU work: {}",
        unsafe { std::ffi::CStr::from_ptr((*data).p_message) }.to_string_lossy()
    );
    std::process::abort();
}
