//! Handles COM initialization and cleanup.

#[cfg(feature = "asio")]
use std::{io::Error as IoError, marker::PhantomData};
#[cfg(not(feature = "asio"))]
use std::sync::OnceLock;

#[cfg(feature = "asio")]
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
};
#[cfg(not(feature = "asio"))]
use windows::Win32::System::Com::{CoIncrementMTAUsage, CoTaskMemFree, CO_MTA_USAGE_COOKIE};

#[cfg(feature = "asio")]
thread_local!(static COM_INITIALIZED: ComInitialized = {
    unsafe {
        // Try to initialize COM with STA by default to avoid compatibility issues with the ASIO
        // backend (where CoInitialize() is called by the ASIO SDK) or winit (where drag and drop
        // requires STA).
        // This call can fail with RPC_E_CHANGED_MODE if another library initialized COM with MTA.
        // That's OK though since COM ensures thread-safety/compatibility through marshalling when
        // necessary.
        let result = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if result.is_ok() || result == RPC_E_CHANGED_MODE {
            ComInitialized {
                result,
                _ptr: PhantomData,
            }
        } else {
            // COM initialization failed in another way, something is really wrong.
            panic!(
                "Failed to initialize COM: {}",
                IoError::from_raw_os_error(result.0)
            );
        }
    }
});

/// RAII object that guards the fact that COM is initialized.
///
// We store a raw pointer because it's the only way at the moment to remove `Send`/`Sync` from the
// object.
#[cfg(feature = "asio")]
struct ComInitialized {
    result: windows::core::HRESULT,
    _ptr: PhantomData<*mut ()>,
}

#[cfg(feature = "asio")]
impl Drop for ComInitialized {
    fn drop(&mut self) {
        // Need to avoid calling CoUninitialize() if CoInitializeEx failed since it may have
        // returned RPC_E_MODE_CHANGED - which is OK, see above.
        if self.result.is_ok() {
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(not(feature = "asio"))]
struct MtaCookie(#[allow(dead_code)] CO_MTA_USAGE_COOKIE);

#[cfg(not(feature = "asio"))]
unsafe impl Send for MtaCookie {}
#[cfg(not(feature = "asio"))]
unsafe impl Sync for MtaCookie {}

#[cfg(not(feature = "asio"))]
static MTA_USAGE: OnceLock<MtaCookie> = OnceLock::new();

/// RAII wrapper for COM-allocated wide strings freed with `CoTaskMemFree`.
pub(super) struct ComString(pub windows::core::PWSTR);

impl Drop for ComString {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.as_ptr() as *mut _)) }
    }
}

/// Ensures that COM is initialized.
pub fn com_initialized() {
    #[cfg(feature = "asio")]
    {
        COM_INITIALIZED.with(|_| {});
    }
    #[cfg(not(feature = "asio"))]
    {
        MTA_USAGE.get_or_init(|| {
            // Keep the process-wide MTA alive until process exit so WASAPI threads never depend
            // on per-thread STA lifetimes or race with CoUninitialize.
            let cookie = unsafe { CoIncrementMTAUsage() }
                .unwrap_or_else(|e| panic!("Failed to initialize COM MTA: {e}"));
            MtaCookie(cookie)
        });
    }
}
