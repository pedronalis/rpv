//! Bounded synchronous readback harness, never used by the presentation loop.
use crate::{Context, Error, Result};
use ash::vk;
use std::sync::Arc;

pub struct Engine {
    ctx: Arc<Context>,
    layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pool: vk::DescriptorPool,
    commands: vk::CommandPool,
}
impl Engine {
    pub fn new(ctx: Arc<Context>) -> Result<Self> {
        let compressed = if ctx.fma32_enabled {
            include_bytes!(concat!(env!("OUT_DIR"), "/kernels-fma.spv.z")).as_slice()
        } else {
            include_bytes!(concat!(env!("OUT_DIR"), "/kernels.spv.z")).as_slice()
        };
        let bytes = crate::decompress_spv_bytes(compressed)?;
        Self::with_shader_for_proof(ctx, &bytes)
    }
    /// Numerical harness only: the module must use the three-buffer typed-job ABI.
    /// Context still requires a live guarded lease and Vulkan validation.
    #[doc(hidden)]
    pub fn with_shader_for_proof(ctx: Arc<Context>, bytes: &[u8]) -> Result<Self> {
        ctx.check()?;
        let mut out = Self {
            ctx,
            layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            pool: vk::DescriptorPool::null(),
            commands: vk::CommandPool::null(),
        };
        let d = out.ctx.dev();
        let bindings: Vec<_> = (0..3)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        unsafe {
            out.layout = d.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            out.pipeline_layout = d.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&[out.layout]),
                None,
            )?;
            let words = ash::util::read_spv(&mut std::io::Cursor::new(bytes)).map_err(Error::Io)?;
            let shader =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let pipeline = d.create_compute_pipelines(
                vk::PipelineCache::null(),
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(out.pipeline_layout)
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(shader)
                            .name(c"main"),
                    )],
                None,
            );
            d.destroy_shader_module(shader, None);
            out.pipeline = match pipeline {
                Ok(p) => p[0],
                Err((partial, e)) => {
                    for p in partial {
                        d.destroy_pipeline(p, None);
                    }
                    return Err(e.into());
                }
            };
            out.pool = d.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(3)]),
                None,
            )?;
            out.commands = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(out.ctx.family),
                None,
            )?;
        }
        Ok(out)
    }
    pub fn run(&mut self, job: &crate::Job) -> Result<Vec<f32>> {
        self.run_words(job)
            .map(|out| out.into_iter().map(f32::from_bits).collect())
    }
    pub fn image_roundtrip(
        &mut self,
        precision: crate::Precision,
        pixels: &[[f32; 4]],
        width: u32,
        height: u32,
    ) -> Result<Vec<f32>> {
        crate::image::roundtrip(self.ctx.clone(), precision, pixels, width, height)
    }
    pub fn run_words(&mut self, job: &crate::Job) -> Result<Vec<u32>> {
        self.dispatch(&job.params, &job.input, job.count)
    }
    /// Separate buffers and explicit host/compute barriers; parameters are packed
    /// by typed jobs, not accepted from untrusted files or callers.
    pub(crate) fn dispatch(
        &mut self,
        params: &[u32],
        input: &[u32],
        count: usize,
    ) -> Result<Vec<u32>> {
        let context = self.ctx.clone();
        let _queue = checked_queue(
            || context.queue_lock.lock().unwrap_or_else(|p| p.into_inner()),
            || context.check(),
        )?;
        if params.is_empty() || input.is_empty() || count == 0 || count > 50_331_648 {
            return Err(Error::Invalid("compute dimensions"));
        }
        let bytes = [params.len(), input.len(), count]
            .map(|n| n.checked_mul(4).ok_or(Error::Invalid("buffer overflow")));
        let sizes = [
            bytes[0].as_ref().map_err(|_| Error::Invalid("size"))?,
            bytes[1].as_ref().map_err(|_| Error::Invalid("size"))?,
            bytes[2].as_ref().map_err(|_| Error::Invalid("size"))?,
        ];
        let limit = unsafe {
            self.ctx
                .instance
                .get_physical_device_properties(self.ctx.physical)
        }
        .limits
        .max_storage_buffer_range as usize;
        if sizes.iter().any(|&&n| n > limit)
            || sizes.iter().map(|&&n| n).sum::<usize>() > 256 * 1024 * 1024
        {
            return Err(Error::Invalid("compute memory budget"));
        }
        let p = Buffer::new(self.ctx.clone(), params.len())?;
        p.write(params)?;
        let i = Buffer::new(self.ctx.clone(), input.len())?;
        i.write(input)?;
        let o = Buffer::new(self.ctx.clone(), count)?;
        o.write(&vec![0; count])?;
        let d = self.ctx.dev();
        unsafe {
            d.reset_command_pool(self.commands, vk::CommandPoolResetFlags::empty())?;
            d.reset_descriptor_pool(self.pool, vk::DescriptorPoolResetFlags::empty())?;
            let set = d.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(&[self.layout]),
            )?[0];
            let infos = [p.info(), i.info(), o.info()];
            let writes: Vec<_> = infos
                .iter()
                .enumerate()
                .map(|(binding, info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(binding as u32)
                        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                        .buffer_info(std::slice::from_ref(info))
                })
                .collect();
            d.update_descriptor_sets(&writes, &[]);
            let command = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.commands)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            d.begin_command_buffer(
                command,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            d.cmd_pipeline_barrier(
                command,
                vk::PipelineStageFlags::HOST,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::HOST_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)],
                &[],
                &[],
            );
            d.cmd_bind_pipeline(command, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(
                command,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline_layout,
                0,
                &[set],
                &[],
            );
            let groups = params[1].div_ceil(64);
            let x = groups.min(65535);
            d.cmd_dispatch(command, x, groups.div_ceil(x), 1);
            d.cmd_pipeline_barrier(
                command,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)],
                &[],
                &[],
            );
            d.end_command_buffer(command)?;
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
            let submitted = d.queue_submit(
                d.get_device_queue(self.ctx.family, 0),
                &[vk::SubmitInfo::default().command_buffers(&[command])],
                fence,
            );
            if let Err(e) = submitted {
                let confirmed = finish_wait(Err(e), || d.device_wait_idle());
                d.destroy_fence(fence, None);
                confirmed?;
            }
            // The external guardian owns a60s watchdog. Never free in-flight
            // resources on a host timeout; the scope is killed if GPU stalls.
            let waited = finish_wait(d.wait_for_fences(&[fence], true, u64::MAX), || {
                d.device_wait_idle()
            });
            d.destroy_fence(fence, None);
            d.free_command_buffers(self.commands, &[command]);
            waited?;
        }
        self.ctx.check()?;
        o.read()
    }
}
pub(crate) fn checked_queue<T>(
    acquire: impl FnOnce() -> T,
    check: impl FnOnce() -> Result<()>,
) -> Result<T> {
    let guard = acquire();
    check()?;
    Ok(guard)
}
pub(crate) fn finish_wait(
    waited: std::result::Result<(), vk::Result>,
    idle: impl FnOnce() -> std::result::Result<(), vk::Result>,
) -> std::result::Result<(), vk::Result> {
    match waited {
        Ok(()) => Ok(()),
        Err(vk::Result::ERROR_DEVICE_LOST) => waited,
        Err(error) => match idle() {
            Ok(()) => Err(error),
            Err(vk::Result::ERROR_DEVICE_LOST) => Err(vk::Result::ERROR_DEVICE_LOST),
            Err(idle_error) => {
                // No fence/buffer/RAII destruction while submission may be live.
                // The guardian observes failure and empties this private scope.
                eprintln!("unconfirmed GPU submission: wait={error:?}, idle={idle_error:?}");
                std::process::exit(1);
            }
        },
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _queue = self
            .ctx
            .queue_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        unsafe {
            let d = self.ctx.dev();
            let _ = finish_wait(d.device_wait_idle(), || d.device_wait_idle());
            d.destroy_command_pool(self.commands, None);
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.pipeline_layout, None);
            d.destroy_descriptor_set_layout(self.layout, None);
        }
    }
}
fn bounded_allocation<T>(
    bytes: u64,
    budget: u64,
    allocate: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if bytes > budget {
        return Err(Error::Invalid(
            "readback allocation exceeds remaining budget",
        ));
    }
    allocate()
}
pub(crate) struct Buffer {
    ctx: Arc<Context>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    len: usize,
}
impl Buffer {
    pub(crate) fn new(ctx: Arc<Context>, len: usize) -> Result<Self> {
        Self::new_bounded(ctx, len, u64::MAX)
    }
    pub(crate) fn new_bounded(ctx: Arc<Context>, len: usize, budget: u64) -> Result<Self> {
        let mut out = Self {
            ctx,
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            len,
        };
        let d = out.ctx.dev();
        unsafe {
            out.buffer = d.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size((len * 4) as u64)
                    .usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = d.get_buffer_memory_requirements(out.buffer);
            let props = out
                .ctx
                .instance
                .get_physical_device_memory_properties(out.ctx.physical);
            let ty = (0..props.memory_type_count)
                .find(|&n| {
                    req.memory_type_bits & (1 << n) != 0
                        && props.memory_types[n as usize].property_flags.contains(
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )
                })
                .ok_or(Error::Invalid("host coherent memory unavailable"))?;
            out.memory = bounded_allocation(req.size, budget, || {
                Ok(d.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(ty),
                    None,
                )?)
            })?;
            d.bind_buffer_memory(out.buffer, out.memory, 0)?;
        }
        Ok(out)
    }
    pub(crate) fn info(&self) -> vk::DescriptorBufferInfo {
        vk::DescriptorBufferInfo::default()
            .buffer(self.buffer)
            .range((self.len * 4) as u64)
    }
    pub(crate) fn write(&self, data: &[u32]) -> Result<()> {
        unsafe {
            let d = self.ctx.dev();
            let ptr = d.map_memory(
                self.memory,
                0,
                (self.len * 4) as u64,
                vk::MemoryMapFlags::empty(),
            )?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast(), self.len);
            d.unmap_memory(self.memory);
        }
        Ok(())
    }
    pub(crate) fn read(&self) -> Result<Vec<u32>> {
        let mut data = vec![0; self.len];
        unsafe {
            let d = self.ctx.dev();
            let ptr = d.map_memory(
                self.memory,
                0,
                (self.len * 4) as u64,
                vk::MemoryMapFlags::empty(),
            )?;
            std::ptr::copy_nonoverlapping(ptr.cast(), data.as_mut_ptr(), self.len);
            d.unmap_memory(self.memory);
        }
        Ok(data)
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            let d = self.ctx.dev();
            d.destroy_buffer(self.buffer, None);
            d.free_memory(self.memory, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oracle_refuses_real_requirements_before_any_over_budget_allocation() {
        let allocations = std::cell::Cell::new(0);
        let result = bounded_allocation(65536, 4096, || {
            allocations.set(allocations.get() + 1);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(allocations.get(), 0);
        bounded_allocation(4096, 4096, || {
            allocations.set(allocations.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(allocations.get(), 1);
    }
    #[test]
    fn lease_invalidated_while_acquiring_queue_cannot_enter_gpu() {
        let mutex = std::sync::Mutex::new(());
        let valid = std::cell::Cell::new(true);
        let result = checked_queue(
            || {
                valid.set(false);
                mutex.lock().unwrap()
            },
            || {
                if valid.get() {
                    Ok(())
                } else {
                    Err(Error::Guard("expired while waiting".into()))
                }
            },
        );
        assert!(matches!(result, Err(Error::Guard(_))));
    }
    #[test]
    fn wait_failure_requires_completion_before_cleanup() {
        let called = std::cell::Cell::new(false);
        assert_eq!(
            finish_wait(Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY), || {
                called.set(true);
                Ok(())
            }),
            Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY)
        );
        assert!(called.get());
    }
    #[test]
    fn unconfirmed_submission_exits_without_resource_destruction() {
        let path =
            std::env::temp_dir().join(format!("rpv-image-live-resource-{}", std::process::id()));
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "engine::tests::unconfirmed_child", "--nocapture"])
            .env("RPV_TEST_LIVE_RESOURCE", &path)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(
            !path.exists(),
            "resource was destroyed without confirmed completion"
        );
    }
    #[test]
    fn unconfirmed_child() {
        if let Some(path) = std::env::var_os("RPV_TEST_LIVE_RESOURCE") {
            struct Live(std::path::PathBuf);
            impl Drop for Live {
                fn drop(&mut self) {
                    std::fs::write(&self.0, "destroyed").unwrap();
                }
            }
            let _live = Live(path.into());
            let _ = finish_wait(Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY), || {
                Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
            });
        }
    }
}
