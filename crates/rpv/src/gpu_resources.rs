//! Transactional creation of recoverable Vulkan resources.
use super::video::Buffer;
use super::*;

pub(super) fn buffer(
    device: &ash::Device,
    size: u64,
    usage: vk::BufferUsageFlags,
    memory_type: impl FnOnce(u32) -> Res<u32>,
) -> Res<Buffer> {
    unsafe {
        let handle = device.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(size)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE),
            None,
        )?;
        let mut memory = vk::DeviceMemory::null();
        let result = (|| -> Res<()> {
            let req = device.get_buffer_memory_requirements(handle);
            memory = device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type(req.memory_type_bits)?),
                None,
            )?;
            device.bind_buffer_memory(handle, memory, 0)?;
            Ok(())
        })();
        if let Err(error) = result {
            device.destroy_buffer(handle, None);
            device.free_memory(memory, None);
            return Err(error);
        }
        Ok(Buffer {
            handle,
            memory,
            size,
        })
    }
}

pub(super) struct Shaders<'a> {
    device: &'a ash::Device,
    pub handles: Vec<vk::ShaderModule>,
}
impl<'a> Shaders<'a> {
    fn from_words(
        device: &'a ash::Device,
        modules: impl IntoIterator<Item = Res<Vec<u32>>>,
    ) -> Res<Self> {
        let mut out = Self {
            device,
            handles: vec![],
        };
        for words in modules {
            let words = words?;
            out.handles.push(unsafe {
                device.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&words),
                    None,
                )?
            });
        }
        Ok(out)
    }

    #[cfg(test)]
    pub fn new(device: &'a ash::Device, sources: &[&[u8]]) -> Res<Self> {
        Self::from_words(
            device,
            sources
                .iter()
                .map(|s| Ok(ash::util::read_spv(&mut std::io::Cursor::new(s))?)),
        )
    }

    pub fn new_compressed(device: &'a ash::Device, sources: &[&[u8]]) -> Res<Self> {
        Self::from_words(
            device,
            sources.iter().map(|s| Ok(rpv_image_vk::decompress_spv(s)?)),
        )
    }
}
impl Drop for Shaders<'_> {
    fn drop(&mut self) {
        for &handle in &self.handles {
            unsafe {
                self.device.destroy_shader_module(handle, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::ffi::{CStr, c_void};
    use vk::Handle;
    #[derive(Default)]
    struct State {
        fail: &'static str,
        live: BTreeSet<&'static str>,
        shaders: u32,
    }
    thread_local! { static STATE: RefCell<State> = RefCell::default(); }
    unsafe extern "system" fn create_buffer(
        _: vk::Device,
        _: *const vk::BufferCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::Buffer,
    ) -> vk::Result {
        STATE.with_borrow_mut(|s| {
            s.live.insert("buffer");
        });
        unsafe {
            *out = vk::Buffer::from_raw(1);
        }
        vk::Result::SUCCESS
    }
    unsafe extern "system" fn requirements(
        _: vk::Device,
        _: vk::Buffer,
        out: *mut vk::MemoryRequirements,
    ) {
        unsafe {
            *out = vk::MemoryRequirements {
                size: 4096,
                alignment: 256,
                memory_type_bits: 1,
            };
        }
    }
    unsafe extern "system" fn allocate(
        _: vk::Device,
        _: *const vk::MemoryAllocateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::DeviceMemory,
    ) -> vk::Result {
        STATE.with_borrow_mut(|s| {
            if s.fail == "allocate" {
                return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
            }
            s.live.insert("memory");
            unsafe {
                *out = vk::DeviceMemory::from_raw(2);
            }
            vk::Result::SUCCESS
        })
    }
    unsafe extern "system" fn bind(
        _: vk::Device,
        _: vk::Buffer,
        _: vk::DeviceMemory,
        _: u64,
    ) -> vk::Result {
        STATE.with_borrow(|s| {
            if s.fail == "bind" {
                vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
            } else {
                vk::Result::SUCCESS
            }
        })
    }
    unsafe extern "system" fn destroy_buffer(
        _: vk::Device,
        b: vk::Buffer,
        _: *const vk::AllocationCallbacks,
    ) {
        if b != vk::Buffer::null() {
            STATE.with_borrow_mut(|s| {
                s.live.remove("buffer");
            });
        }
    }
    unsafe extern "system" fn free(
        _: vk::Device,
        m: vk::DeviceMemory,
        _: *const vk::AllocationCallbacks,
    ) {
        if m != vk::DeviceMemory::null() {
            STATE.with_borrow_mut(|s| {
                s.live.remove("memory");
            });
        }
    }
    unsafe extern "system" fn create_shader(
        _: vk::Device,
        _: *const vk::ShaderModuleCreateInfo<'_>,
        _: *const vk::AllocationCallbacks,
        out: *mut vk::ShaderModule,
    ) -> vk::Result {
        STATE.with_borrow_mut(|s| {
            s.shaders += 1;
            if s.shaders == 2 {
                return vk::Result::ERROR_OUT_OF_HOST_MEMORY;
            }
            s.live.insert("shader");
            unsafe {
                *out = vk::ShaderModule::from_raw(3);
            }
            vk::Result::SUCCESS
        })
    }
    unsafe extern "system" fn destroy_shader(
        _: vk::Device,
        _: vk::ShaderModule,
        _: *const vk::AllocationCallbacks,
    ) {
        STATE.with_borrow_mut(|s| {
            s.live.remove("shader");
        });
    }
    fn device() -> ash::Device {
        unsafe {
            ash::Device::load_with(
                |name: &CStr| {
                    let ptr = match name.to_bytes() {
                        b"vkCreateBuffer" => create_buffer as *const (),
                        b"vkGetBufferMemoryRequirements" => requirements as *const (),
                        b"vkAllocateMemory" => allocate as *const (),
                        b"vkBindBufferMemory" => bind as *const (),
                        b"vkDestroyBuffer" => destroy_buffer as *const (),
                        b"vkFreeMemory" => free as *const (),
                        b"vkCreateShaderModule" => create_shader as *const (),
                        b"vkDestroyShaderModule" => destroy_shader as *const (),
                        _ => std::ptr::null(),
                    };
                    ptr as *const c_void
                },
                vk::Device::null(),
            )
        }
    }
    #[test]
    fn recoverable_buffer_failures_release_every_created_handle() {
        for failure in ["type", "allocate", "bind"] {
            STATE.with_borrow_mut(|s| {
                *s = State {
                    fail: failure,
                    ..Default::default()
                }
            });
            let result = buffer(&device(), 16, vk::BufferUsageFlags::TRANSFER_SRC, |_| {
                if failure == "type" {
                    Err("no compatible memory".into())
                } else {
                    Ok(0)
                }
            });
            assert!(result.is_err());
            STATE.with_borrow(|s| assert!(s.live.is_empty(), "{failure} leaked {:?}", s.live));
        }
    }
    #[test]
    fn second_shader_failure_releases_the_first_module() {
        STATE.with_borrow_mut(|s| *s = State::default());
        let source = 0x07230203u32.to_le_bytes();
        assert!(Shaders::new(&device(), &[&source, &source]).is_err());
        STATE.with_borrow(|s| assert!(s.live.is_empty(), "shader failure leaked {:?}", s.live));
    }
    #[test]
    fn compressed_shader_rejects_corrupt_stream_and_releases_first_module() {
        STATE.with_borrow_mut(|s| *s = State::default());
        let valid_z = include_bytes!(concat!(env!("OUT_DIR"), "/osd-vertex.spv.z"));
        assert!(Shaders::new_compressed(&device(), &[valid_z, b"not-deflate"]).is_err());
        STATE.with_borrow(|s| assert!(s.live.is_empty(), "shader failure leaked {:?}", s.live));
    }
}
