//! Swapchain resources are owned immediately, including during partial creation.
use super::*;
pub(super) struct Swapchain {
    device: ash::Device,
    loader: khr::swapchain::Device,
    pub format: vk::Format,
    /// SRGB_NONLINEAR for SDR; an HDR or extended space otherwise.
    pub color_space: vk::ColorSpaceKHR,
    pub handle: vk::SwapchainKHR,
    pub extent: vk::Extent2D,
    pub images: Vec<vk::Image>,
    pub views: Vec<vk::ImageView>,
    pub render_done: Vec<vk::Semaphore>,
}
impl Swapchain {
    pub fn empty(device: &ash::Device, loader: &khr::swapchain::Device) -> Self {
        Self {
            device: device.clone(),
            loader: loader.clone(),
            format: vk::Format::UNDEFINED,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
            handle: vk::SwapchainKHR::null(),
            extent: Default::default(),
            images: vec![],
            views: vec![],
            render_done: vec![],
        }
    }
    pub fn from_handle(
        device: &ash::Device,
        loader: &khr::swapchain::Device,
        handle: vk::SwapchainKHR,
        format: vk::Format,
        extent: vk::Extent2D,
    ) -> Res<Self> {
        let mut sc = Self::empty(device, loader);
        sc.handle = handle;
        sc.format = format;
        sc.extent = extent;
        sc.images = unsafe { loader.get_swapchain_images(handle)? };
        for &image in &sc.images {
            sc.views.push(unsafe {
                device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(COLOR_RANGE),
                    None,
                )?
            });
            sc.render_done.push(unsafe {
                device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?
            });
        }
        Ok(sc)
    }
    /// Caller has established device idle. Idempotent, including partial initialization.
    pub fn release(&mut self) {
        unsafe {
            for v in self.views.drain(..) {
                self.device.destroy_image_view(v, None);
            }
            for s in self.render_done.drain(..) {
                self.device.destroy_semaphore(s, None);
            }
            if self.handle != vk::SwapchainKHR::null() {
                self.loader.destroy_swapchain(self.handle, None);
            }
        }
        self.handle = vk::SwapchainKHR::null();
        self.images.clear();
    }
    /// Device-loss path: no destructor may free resources with unknown execution state.
    pub fn abandon(&mut self) {
        self.views.clear();
        self.render_done.clear();
        self.images.clear();
        self.handle = vk::SwapchainKHR::null();
    }
}
impl Drop for Swapchain {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        collections::BTreeSet,
        ffi::{CStr, c_void},
    };
    use vk::Handle;
    #[derive(Default)]
    struct Track {
        fail: u32,
        step: u32,
        next: u64,
        live: BTreeSet<u64>,
        destroyed: BTreeSet<u64>,
    }
    thread_local! {static TRACK:RefCell<Track>=RefCell::default();}
    fn allocate() -> Result<u64, vk::Result> {
        TRACK.with_borrow_mut(|t| {
            t.step += 1;
            if t.fail == t.step {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            t.next += 1;
            t.live.insert(t.next);
            Ok(t.next)
        })
    }
    fn destroy(id: u64) {
        TRACK.with_borrow_mut(|t| {
            assert!(t.live.remove(&id), "double free or foreign handle {id}");
            assert!(t.destroyed.insert(id));
        });
    }
    unsafe extern "system" fn images(
        _: vk::Device,
        _: vk::SwapchainKHR,
        count: *mut u32,
        out: *mut vk::Image,
    ) -> vk::Result {
        if out.is_null() {
            unsafe {
                *count = 2;
            }
        } else {
            if TRACK.with_borrow(|t| t.fail == 1) {
                return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
            }
            unsafe {
                *count = 2;
                *out = vk::Image::from_raw(101);
                *out.add(1) = vk::Image::from_raw(102);
            }
        }
        vk::Result::SUCCESS
    }
    unsafe extern "system" fn view(
        _: vk::Device,
        _: *const vk::ImageViewCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::ImageView,
    ) -> vk::Result {
        match allocate() {
            Ok(v) => {
                unsafe {
                    *out = vk::ImageView::from_raw(v);
                }
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn semaphore(
        _: vk::Device,
        _: *const vk::SemaphoreCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::Semaphore,
    ) -> vk::Result {
        match allocate() {
            Ok(v) => {
                unsafe {
                    *out = vk::Semaphore::from_raw(v);
                }
                vk::Result::SUCCESS
            }
            Err(e) => e,
        }
    }
    unsafe extern "system" fn destroy_view(
        _: vk::Device,
        v: vk::ImageView,
        _: *const vk::AllocationCallbacks,
    ) {
        destroy(v.as_raw());
    }
    unsafe extern "system" fn destroy_semaphore(
        _: vk::Device,
        v: vk::Semaphore,
        _: *const vk::AllocationCallbacks,
    ) {
        destroy(v.as_raw());
    }
    unsafe extern "system" fn destroy_swapchain(
        _: vk::Device,
        v: vk::SwapchainKHR,
        _: *const vk::AllocationCallbacks,
    ) {
        destroy(v.as_raw());
    }
    fn lookup(name: &CStr) -> *const c_void {
        match name.to_bytes() {
            b"vkGetSwapchainImagesKHR" => images as *const (),
            b"vkDestroySwapchainKHR" => destroy_swapchain as *const (),
            b"vkCreateImageView" => view as *const (),
            b"vkCreateSemaphore" => semaphore as *const (),
            b"vkDestroyImageView" => destroy_view as *const (),
            b"vkDestroySemaphore" => destroy_semaphore as *const (),
            _ => std::ptr::null(),
        }
        .cast()
    }
    unsafe extern "system" fn get_proc(
        _: vk::Device,
        name: *const std::ffi::c_char,
    ) -> vk::PFN_vkVoidFunction {
        let ptr = lookup(unsafe { CStr::from_ptr(name) });
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn()>(ptr) })
        }
    }
    fn loaders() -> (ash::Device, khr::swapchain::Device) {
        let d = unsafe { ash::Device::load_with(lookup, vk::Device::null()) };
        let i = unsafe {
            ash::Instance::load_with(
                |name| {
                    if name == c"vkGetDeviceProcAddr" {
                        get_proc as *const () as *const c_void
                    } else {
                        std::ptr::null()
                    }
                },
                vk::Instance::null(),
            )
        };
        let l = khr::swapchain::Device::load(&i, &d);
        (d, l)
    }
    #[test]
    fn partial_swapchain_creation_releases_exactly_its_own_resources() {
        let (device, loader) = loaders();
        for fail in 1..=5 {
            TRACK.with_borrow_mut(|t| {
                *t = Track {
                    fail,
                    step: 1,
                    next: 10,
                    ..Default::default()
                };
                t.live.insert(10);
                t.live.insert(900);
            });
            let sc = Swapchain::from_handle(
                &device,
                &loader,
                vk::SwapchainKHR::from_raw(10),
                vk::Format::B8G8R8A8_UNORM,
                vk::Extent2D {
                    width: 20,
                    height: 20,
                },
            );
            assert!(sc.is_err(), "failure {fail} not injected");
            TRACK.with_borrow(|t| assert_eq!(t.live, BTreeSet::from([900]), "failed {fail}"));
        }
    }
    #[test]
    fn successful_release_is_idempotent_and_abandon_never_frees_pending_handles() {
        let (device, loader) = loaders();
        for abandon in [false, true] {
            TRACK.with_borrow_mut(|t| {
                *t = Track {
                    step: 1,
                    next: 10,
                    ..Default::default()
                };
                t.live.insert(10);
            });
            let mut sc = Swapchain::from_handle(
                &device,
                &loader,
                vk::SwapchainKHR::from_raw(10),
                vk::Format::B8G8R8A8_UNORM,
                Default::default(),
            )
            .unwrap();
            if abandon {
                sc.abandon();
            } else {
                sc.release();
                sc.release();
            }
            drop(sc);
            TRACK.with_borrow(|t| assert_eq!(t.live.len(), if abandon { 5 } else { 0 }));
        }
    }
}
